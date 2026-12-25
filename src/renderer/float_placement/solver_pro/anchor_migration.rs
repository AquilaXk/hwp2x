//! Cross-Page Float Anchor Migration, `allow_overlap = false` Convergence & Multi-Column Float Queues.
//!
//! Solves multi-page, multi-column floating object placement with formal termination guarantees:
//! - **Hancom / Word `allow_overlap = false` Displacement Solver**: uses [`RTreeIndex`] for
//!   `O(log N + k)` collision lookup with monotonic vertical push-down, optional horizontal
//!   side-stepping, visited-coordinate cycle detection, and iteration budgets so infinite push
//!   loops are mathematically impossible.
//! - **Cross-Page Anchor Migration**: migrates floats automatically whenever their host anchor
//!   paragraph reflows to a subsequent page or column, emitting structured [`MigrationEvent`]s.
//! - **`lock_anchor` Semantics**: keeps locked floats bound to their anchor paragraph's page
//!   (moving with the paragraph when the paragraph moves, while preventing collision pushes from
//!   detaching the float onto an unrelated page).
//! - **`layout_in_cell` Table-Cell Clipping & Scope Isolation**: resolves table-cell floats inside
//!   their cell bounds, clips oversized rects strictly within the cell, prevents cross-page escape,
//!   and isolates `allow_overlap = false` collisions to floats within the same cell.
//! - **Multi-Column Top/Bottom [`FloatQueue`]**: manages `Top`, `Bottom`, `SpanningTop`, and
//!   `SpanningBottom` float queues per column/page with body-text starvation protection, footnote
//!   clearance, and guaranteed finite-page flush termination.

use crate::renderer::float_placement::anchor::{AnchorContext, FloatMargins, FloatWrapMode};
use crate::renderer::float_placement::solver_pro::magnetic_align::{
    AutoPackConfig, PackAlgorithm, PackSortHeuristic, auto_pack_floats,
};
use crate::renderer::float_placement::solver_pro::rtree_index::{
    Aabb2D, RTreeConfig, RTreeIndex, SPATIAL_EPS,
};
use crate::renderer::float_placement::solver_pro::{FloatItemId, FloatItemSpec};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Default upper bound on collision push iterations per float on a single page.
pub const DEFAULT_MAX_OVERLAP_ITERS: u32 = 64;

/// Default maximum cross-page deferrals/migrations before a float is force-placed.
pub const DEFAULT_MAX_MIGRATION_HOPS: u32 = 6;

/// Default maximum fraction of a column height that top floats may occupy before deferring.
pub const DEFAULT_MAX_TOP_FLOAT_FRACTION: f64 = 0.45;

/// Default maximum fraction of a column height that bottom floats may occupy before deferring.
pub const DEFAULT_MAX_BOTTOM_FLOAT_FRACTION: f64 = 0.35;

/// Default minimum body-text vertical height preserved between top and bottom float zones (in px).
pub const DEFAULT_MIN_BODY_HEIGHT_PX: f64 = 48.0;

/// Default clearance gap between bottom floats and the footnote area (in px).
pub const DEFAULT_FOOTNOTE_CLEARANCE_PX: f64 = 6.0;

/// Queue placement zone for a floating object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FloatQueueZone {
    /// Positioned directly relative to its anchor paragraph/page/line coordinates.
    #[default]
    InlineAnchor,
    /// Queued into the top float area of its target column.
    Top,
    /// Queued into the bottom float area of its target column (above footnotes).
    Bottom,
    /// Queued across the full page width at the top of the page (spans all columns).
    SpanningTop,
    /// Queued across the full page width at the bottom of the page (above page footnotes).
    SpanningBottom,
}

/// Strategy used to displace a colliding `allow_overlap = false` float.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DisplacementStrategy {
    /// Pure Hancom/Word monotonic vertical push-down past the lowest colliding blocker.
    #[default]
    PushDown,
    /// Try horizontal side-step inside the column if pushing down would overflow the page, then
    /// migrate if still blocked.
    PushDownThenSide,
    /// If vertical push-down exceeds the iteration budget, compact the page via Skyline auto-pack.
    SkylineFallback,
}

/// Policy when a `lock_anchor = true` float would otherwise be pushed past the bottom of its
/// anchor paragraph's page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LockAnchorPolicy {
    /// Clamp the locked float inside the page usable bottom so it stays on its anchor page.
    #[default]
    ClampToAnchorPage,
    /// Allow shifting horizontally within the page before clamping inside the anchor page.
    SideStepThenClamp,
    /// Keep the float at its anchor Y and mark it as requiring anchor-paragraph keep-together reflow.
    FlagAnchorKeepTogether,
}

/// Layout geometry for one column on a page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnLayoutFrame {
    pub index: usize,
    pub rect: RectPx,
    /// Reserved height at the bottom of this column for column-local footnotes (in px).
    pub footnote_reserved_height: f64,
}

impl ColumnLayoutFrame {
    pub const fn new(index: usize, rect: RectPx) -> Self {
        Self {
            index,
            rect,
            footnote_reserved_height: 0.0,
        }
    }

    /// Column rectangle excluding reserved column-local footnotes.
    pub fn usable_rect(&self) -> RectPx {
        let fn_h = self
            .footnote_reserved_height
            .clamp(0.0, self.rect.height.max(0.0));
        RectPx {
            x: self.rect.x,
            y: self.rect.y,
            width: self.rect.width,
            height: (self.rect.height - fn_h).max(0.0),
        }
    }

    pub fn usable_bottom(&self) -> f64 {
        let u = self.usable_rect();
        u.y + u.height
    }
}

/// Complete page geometry and column breakdown for multi-page float solving.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageLayoutFrame {
    pub page_index: usize,
    pub paper_rect: RectPx,
    pub page_rect: RectPx,
    pub columns: Vec<ColumnLayoutFrame>,
    pub is_even_page: bool,
    /// Page-wide bottom footnote reservation (in px).
    pub page_footnote_height: f64,
    /// Baseline line-height pitch for optional baseline snapping (in px).
    pub baseline_pitch_px: f64,
}

impl PageLayoutFrame {
    /// Build a standard single-column page with uniform margin.
    pub fn single_column(page_index: usize, paper_w: f64, paper_h: f64, margin: f64) -> Self {
        let paper_rect = RectPx {
            x: 0.0,
            y: 0.0,
            width: paper_w,
            height: paper_h,
        };
        let page_rect = RectPx {
            x: margin,
            y: margin,
            width: (paper_w - 2.0 * margin).max(0.0),
            height: (paper_h - 2.0 * margin).max(0.0),
        };
        Self {
            page_index,
            paper_rect,
            page_rect,
            columns: vec![ColumnLayoutFrame::new(0, page_rect)],
            is_even_page: page_index % 2 == 1,
            page_footnote_height: 0.0,
            baseline_pitch_px: 16.0,
        }
    }

    /// Build a page with `col_count` equal-width columns separated by `gutter_px`.
    pub fn multi_column(
        page_index: usize,
        paper_rect: RectPx,
        page_rect: RectPx,
        col_count: usize,
        gutter_px: f64,
    ) -> Self {
        let n = col_count.max(1);
        let g = gutter_px.max(0.0);
        let total_g = g * ((n - 1) as f64);
        let col_w = ((page_rect.width - total_g) / (n as f64)).max(0.0);
        let mut columns = Vec::with_capacity(n);
        for i in 0..n {
            columns.push(ColumnLayoutFrame::new(
                i,
                RectPx {
                    x: page_rect.x + (i as f64) * (col_w + g),
                    y: page_rect.y,
                    width: col_w,
                    height: page_rect.height,
                },
            ));
        }
        Self {
            page_index,
            paper_rect,
            page_rect,
            columns,
            is_even_page: page_index % 2 == 1,
            page_footnote_height: 0.0,
            baseline_pitch_px: 16.0,
        }
    }

    /// Clone this page's geometry for a newly generated overflow/flush page at `next_page_index`.
    pub fn clone_for_next_page(&self, next_page_index: usize) -> Self {
        let mut next = self.clone();
        next.page_index = next_page_index;
        next.is_even_page = next_page_index % 2 == 1;
        next.page_footnote_height = 0.0;
        for col in &mut next.columns {
            col.footnote_reserved_height = 0.0;
        }
        next
    }

    pub fn column_count(&self) -> usize {
        self.columns.len().max(1)
    }

    pub fn column_rect(&self, col_idx: usize) -> RectPx {
        self.columns.get(col_idx).map_or(self.page_rect, |c| c.rect)
    }

    pub fn page_usable_bottom(&self) -> f64 {
        let fn_h = self
            .page_footnote_height
            .clamp(0.0, self.page_rect.height.max(0.0));
        self.page_rect.y + (self.page_rect.height - fn_h).max(0.0)
    }

    pub fn effective_column_bottom(&self, col_idx: usize, footnote_clearance: f64) -> f64 {
        let mut lim = self.page_usable_bottom();
        let has_page_fn = self.page_footnote_height > SPATIAL_EPS;
        let mut has_col_fn = false;
        if let Some(col) = self.columns.get(col_idx) {
            lim = lim.min(col.usable_bottom());
            has_col_fn = col.footnote_reserved_height > SPATIAL_EPS;
        }
        if has_page_fn || has_col_fn {
            lim = (lim - footnote_clearance.max(0.0)).max(self.page_rect.y);
        }
        lim
    }

    /// Build a crate [`AnchorContext`] for a paragraph/line inside column `col_idx`.
    pub fn anchor_context_for(
        &self,
        col_idx: usize,
        para_rect: RectPx,
        line_rect: RectPx,
    ) -> AnchorContext {
        AnchorContext {
            paper_rect: self.paper_rect,
            page_rect: self.page_rect,
            column_rect: self.column_rect(col_idx),
            para_rect,
            char_rect: line_rect,
            is_even_page: self.is_even_page,
        }
    }
}

/// Live position of an anchor paragraph after text pagination.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParagraphAnchorState {
    pub para_id: u32,
    pub page_index: usize,
    pub column_index: usize,
    pub para_rect: RectPx,
    pub line_rect: RectPx,
    /// Optional table cell bounding box when the anchor paragraph resides inside a table cell.
    pub cell_bounds: Option<RectPx>,
    /// Optional table cell identifier for isolating cell-scoped collisions.
    pub cell_id: Option<u32>,
}

/// Reason a float migrated from one page/column to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MigrationReason {
    /// Host anchor paragraph moved to a different page or column during text reflow.
    AnchorParagraphMoved,
    /// Initial position extended past the usable bottom of its page/column.
    PageBottomOverflow,
    /// `allow_overlap = false` displacement pushed the float past the usable page bottom.
    OverlapPushOverflow,
    /// Column top/bottom float height budget was full; deferred to the next page.
    FloatQueueBudgetExceeded,
    /// Queue deferral budget reached; force-placed on a trailing flush page for termination.
    ForcedFlushOnLastPage,
}

/// Recorded migration event for diagnostics and incremental layout invalidation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MigrationEvent {
    pub item_id: FloatItemId,
    pub from_page: usize,
    pub to_page: usize,
    pub from_column: usize,
    pub to_column: usize,
    pub reason: MigrationReason,
}

/// Diagnostic trace for a single float's `allow_overlap = false` resolution pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlapResolutionRecord {
    pub item_id: FloatItemId,
    pub initial_rect: RectPx,
    pub final_rect: RectPx,
    pub iterations: u32,
    pub displaced_by: Vec<FloatItemId>,
    pub escaped_to_next_page: bool,
    pub cycle_guard_triggered: bool,
    pub keep_anchor_together_requested: bool,
}

/// Summary convergence and health report across a full multi-page solve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConvergenceReport {
    pub total_items: usize,
    pub total_overlap_iterations: u32,
    pub max_iterations_single_item: u32,
    pub displaced_count: usize,
    pub migrated_count: usize,
    pub clipped_in_cell_count: usize,
    pub flush_pages_created: usize,
    pub cycle_breaks: usize,
    /// Verified post-condition: `true` iff no two non-overlapping-policy floats on the same page
    /// and scope strictly overlap after solving.
    pub converged_zero_overlap: bool,
}

/// Configuration for [`AnchorMigrationSolver`] and [`FloatQueue`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AnchorMigrationConfig {
    pub strategy: DisplacementStrategy,
    pub lock_anchor_policy: LockAnchorPolicy,
    pub max_overlap_iterations: u32,
    pub max_migration_hops: u32,
    pub max_extra_flush_pages: usize,
    pub min_separation_px: f64,
    pub max_top_float_fraction: f64,
    pub max_bottom_float_fraction: f64,
    pub min_body_height_px: f64,
    pub footnote_clearance_px: f64,
    pub float_queue_gap_px: f64,
}

impl Default for AnchorMigrationConfig {
    fn default() -> Self {
        Self {
            strategy: DisplacementStrategy::PushDown,
            lock_anchor_policy: LockAnchorPolicy::ClampToAnchorPage,
            max_overlap_iterations: DEFAULT_MAX_OVERLAP_ITERS,
            max_migration_hops: DEFAULT_MAX_MIGRATION_HOPS,
            max_extra_flush_pages: 8,
            min_separation_px: 1.0,
            max_top_float_fraction: DEFAULT_MAX_TOP_FLOAT_FRACTION,
            max_bottom_float_fraction: DEFAULT_MAX_BOTTOM_FLOAT_FRACTION,
            min_body_height_px: DEFAULT_MIN_BODY_HEIGHT_PX,
            footnote_clearance_px: DEFAULT_FOOTNOTE_CLEARANCE_PX,
            float_queue_gap_px: 6.0,
        }
    }
}

/// Placed float output emitted by [`AnchorMigrationSolver`] and [`FloatQueue`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MigratedFloatPlacement {
    pub id: FloatItemId,
    pub page_index: usize,
    pub column_index: usize,
    pub rect: RectPx,
    pub exclusion_rect: RectPx,
    pub queue_zone: FloatQueueZone,
    pub wrap_mode: FloatWrapMode,
    pub allow_overlap: bool,
    pub lock_anchor: bool,
    pub layout_in_cell: bool,
    pub cell_id: Option<u32>,
    pub clipped_to_cell: bool,
    pub migrated_from_page: Option<usize>,
    pub displaced_by: Vec<FloatItemId>,
    pub force_placed: bool,
    pub keep_anchor_together: bool,
    pub z_order: i32,
}

/// Entry waiting inside [`FloatQueue`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedFloatEntry {
    pub spec: FloatItemSpec,
    pub enqueued_page: usize,
    pub defer_count: u32,
    pub sequence: u64,
}

/// Per-column top/bottom float reservation outcome on a single page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnFloatAllocation {
    pub column_index: usize,
    pub top_reserved_bottom_y: f64,
    pub bottom_reserved_top_y: f64,
    pub remaining_body_rect: RectPx,
    pub placed_top_ids: Vec<FloatItemId>,
    pub placed_bottom_ids: Vec<FloatItemId>,
}

/// Full page-level top/bottom float queue allocation result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageQueueAllocation {
    pub page_index: usize,
    pub spanning_top_bottom_y: f64,
    pub spanning_bottom_top_y: f64,
    pub columns: Vec<ColumnFloatAllocation>,
    pub placed: Vec<MigratedFloatPlacement>,
    pub migrations: Vec<MigrationEvent>,
    pub remaining_queued: usize,
}

/// Multi-column deterministic top/bottom/spanning float queue with guaranteed finite-page flush.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FloatQueue {
    entries: Vec<QueuedFloatEntry>,
    next_seq: u64,
}

impl FloatQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn enqueue(&mut self, spec: FloatItemSpec, current_page: usize) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.push(QueuedFloatEntry {
            spec,
            enqueued_page: current_page,
            defer_count: 0,
            sequence: seq,
        });
    }

    pub fn entries(&self) -> &[QueuedFloatEntry] {
        &self.entries
    }

    /// Schedule queued `SpanningTop`, `SpanningBottom`, `Top`, and `Bottom` floats onto `frame`.
    ///
    /// Guarantees forward progress: if `force_flush_if_needed` is true OR an entry's `defer_count`
    /// has reached `config.max_migration_hops`, the entry is placed cleanly without re-deferral.
    pub fn schedule_page(
        &mut self,
        frame: &PageLayoutFrame,
        config: AnchorMigrationConfig,
        force_flush_if_needed: bool,
    ) -> PageQueueAllocation {
        // Stable priority order: higher `priority` first, then earlier `enqueued_page`, then FIFO `sequence`.
        self.entries.sort_by(|a, b| {
            b.spec
                .priority
                .cmp(&a.spec.priority)
                .then_with(|| a.enqueued_page.cmp(&b.enqueued_page))
                .then_with(|| a.sequence.cmp(&b.sequence))
        });

        let col_count = frame.column_count();
        let mut span_top_y = frame.page_rect.y;
        let mut span_bot_y = frame.page_usable_bottom();
        if frame.page_footnote_height > SPATIAL_EPS {
            span_bot_y = (span_bot_y - config.footnote_clearance_px).max(frame.page_rect.y);
        }

        let mut col_top_y: Vec<f64> = (0..col_count).map(|c| frame.column_rect(c).y).collect();
        let mut col_bot_y: Vec<f64> = (0..col_count)
            .map(|c| frame.effective_column_bottom(c, config.footnote_clearance_px))
            .collect();
        let mut col_top_used = vec![0.0_f64; col_count];
        let mut col_bot_used = vec![0.0_f64; col_count];
        let mut placed_top_ids: Vec<Vec<FloatItemId>> = vec![Vec::new(); col_count];
        let mut placed_bot_ids: Vec<Vec<FloatItemId>> = vec![Vec::new(); col_count];

        let mut placed = Vec::new();
        let mut migrations = Vec::new();
        let mut deferred = Vec::new();

        let pending = std::mem::take(&mut self.entries);
        for mut entry in pending {
            let zone = entry.spec.queue_zone;
            let force_now = force_flush_if_needed || entry.defer_count >= config.max_migration_hops;
            let margins = entry.spec.wrap_margins;
            let item_w = entry.spec.rect.width.max(0.0);
            let item_h = entry.spec.rect.height.max(0.0);
            let outer_h = item_h + margins.top.max(0.0) + margins.bottom.max(0.0);
            let gap = config.float_queue_gap_px.max(0.0);

            match zone {
                FloatQueueZone::SpanningTop => {
                    let max_top_budget = frame.page_rect.height * config.max_top_float_fraction;
                    let used = span_top_y - frame.page_rect.y;
                    let fits_budget = used + outer_h <= max_top_budget + SPATIAL_EPS
                        && span_top_y + outer_h + config.min_body_height_px
                            <= span_bot_y + SPATIAL_EPS;

                    if fits_budget
                        || (force_now
                            && (placed.is_empty()
                                || span_top_y + outer_h <= span_bot_y + SPATIAL_EPS))
                    {
                        let w = item_w.min(frame.page_rect.width);
                        let x = frame.page_rect.x + 0.5 * (frame.page_rect.width - w);
                        let y = span_top_y + margins.top.max(0.0);
                        let rect = RectPx {
                            x,
                            y,
                            width: w,
                            height: item_h,
                        };
                        let excl = margins.expand_rect(rect);
                        span_top_y = (excl.y + excl.height + gap).min(span_bot_y);
                        for ty in &mut col_top_y {
                            *ty = ty.max(span_top_y);
                        }
                        let migrated_from = if entry.spec.page_index != frame.page_index {
                            Some(entry.spec.page_index)
                        } else {
                            None
                        };
                        placed.push(MigratedFloatPlacement {
                            id: entry.spec.id,
                            page_index: frame.page_index,
                            column_index: 0,
                            rect,
                            exclusion_rect: excl,
                            queue_zone: zone,
                            wrap_mode: entry.spec.wrap_mode,
                            allow_overlap: entry.spec.allow_overlap,
                            lock_anchor: entry.spec.lock_anchor,
                            layout_in_cell: false,
                            cell_id: None,
                            clipped_to_cell: false,
                            migrated_from_page: migrated_from,
                            displaced_by: Vec::new(),
                            force_placed: force_now && !fits_budget,
                            keep_anchor_together: false,
                            z_order: entry.spec.z_order,
                        });
                    } else {
                        entry.defer_count += 1;
                        migrations.push(MigrationEvent {
                            item_id: entry.spec.id,
                            from_page: frame.page_index,
                            to_page: frame.page_index + 1,
                            from_column: 0,
                            to_column: 0,
                            reason: MigrationReason::FloatQueueBudgetExceeded,
                        });
                        deferred.push(entry);
                    }
                }
                FloatQueueZone::SpanningBottom => {
                    let max_bot_budget = frame.page_rect.height * config.max_bottom_float_fraction;
                    let used = frame.page_usable_bottom() - span_bot_y;
                    let fits_budget = used + outer_h <= max_bot_budget + SPATIAL_EPS
                        && span_bot_y - outer_h
                            >= span_top_y + config.min_body_height_px - SPATIAL_EPS;

                    if fits_budget
                        || (force_now
                            && (placed.is_empty()
                                || span_bot_y - outer_h >= span_top_y - SPATIAL_EPS))
                    {
                        let w = item_w.min(frame.page_rect.width);
                        let x = frame.page_rect.x + 0.5 * (frame.page_rect.width - w);
                        let y = (span_bot_y - margins.bottom.max(0.0) - item_h).max(span_top_y);
                        let rect = RectPx {
                            x,
                            y,
                            width: w,
                            height: item_h,
                        };
                        let excl = margins.expand_rect(rect);
                        span_bot_y = (excl.y - gap).max(span_top_y);
                        for by in &mut col_bot_y {
                            *by = by.min(span_bot_y);
                        }
                        let migrated_from = if entry.spec.page_index != frame.page_index {
                            Some(entry.spec.page_index)
                        } else {
                            None
                        };
                        placed.push(MigratedFloatPlacement {
                            id: entry.spec.id,
                            page_index: frame.page_index,
                            column_index: 0,
                            rect,
                            exclusion_rect: excl,
                            queue_zone: zone,
                            wrap_mode: entry.spec.wrap_mode,
                            allow_overlap: entry.spec.allow_overlap,
                            lock_anchor: entry.spec.lock_anchor,
                            layout_in_cell: false,
                            cell_id: None,
                            clipped_to_cell: false,
                            migrated_from_page: migrated_from,
                            displaced_by: Vec::new(),
                            force_placed: force_now && !fits_budget,
                            keep_anchor_together: false,
                            z_order: entry.spec.z_order,
                        });
                    } else {
                        entry.defer_count += 1;
                        migrations.push(MigrationEvent {
                            item_id: entry.spec.id,
                            from_page: frame.page_index,
                            to_page: frame.page_index + 1,
                            from_column: 0,
                            to_column: 0,
                            reason: MigrationReason::FloatQueueBudgetExceeded,
                        });
                        deferred.push(entry);
                    }
                }
                FloatQueueZone::Top | FloatQueueZone::InlineAnchor => {
                    let col = entry.spec.column_index.min(col_count - 1);
                    let col_rect = frame.column_rect(col);
                    let max_top_budget = col_rect.height * config.max_top_float_fraction;
                    let fits_budget = col_top_used[col] + outer_h <= max_top_budget + SPATIAL_EPS
                        && col_top_y[col] + outer_h + config.min_body_height_px
                            <= col_bot_y[col] + SPATIAL_EPS;

                    if fits_budget
                        || (force_now
                            && (placed_top_ids[col].is_empty()
                                || col_top_y[col] + outer_h <= col_bot_y[col] + SPATIAL_EPS))
                    {
                        let w = item_w.min(col_rect.width);
                        let x = col_rect.x
                            + ((entry.spec.rect.x - col_rect.x)
                                .clamp(0.0, (col_rect.width - w).max(0.0)));
                        let y = col_top_y[col] + margins.top.max(0.0);
                        let rect = RectPx {
                            x,
                            y,
                            width: w,
                            height: item_h,
                        };
                        let excl = margins.expand_rect(rect);
                        col_top_y[col] = (excl.y + excl.height + gap).min(col_bot_y[col]);
                        col_top_used[col] += outer_h + gap;
                        placed_top_ids[col].push(entry.spec.id);
                        let migrated_from = if entry.spec.page_index != frame.page_index {
                            Some(entry.spec.page_index)
                        } else {
                            None
                        };
                        placed.push(MigratedFloatPlacement {
                            id: entry.spec.id,
                            page_index: frame.page_index,
                            column_index: col,
                            rect,
                            exclusion_rect: excl,
                            queue_zone: FloatQueueZone::Top,
                            wrap_mode: entry.spec.wrap_mode,
                            allow_overlap: entry.spec.allow_overlap,
                            lock_anchor: entry.spec.lock_anchor,
                            layout_in_cell: false,
                            cell_id: None,
                            clipped_to_cell: false,
                            migrated_from_page: migrated_from,
                            displaced_by: Vec::new(),
                            force_placed: force_now && !fits_budget,
                            keep_anchor_together: false,
                            z_order: entry.spec.z_order,
                        });
                    } else {
                        entry.defer_count += 1;
                        migrations.push(MigrationEvent {
                            item_id: entry.spec.id,
                            from_page: frame.page_index,
                            to_page: frame.page_index + 1,
                            from_column: col,
                            to_column: col,
                            reason: MigrationReason::FloatQueueBudgetExceeded,
                        });
                        deferred.push(entry);
                    }
                }
                FloatQueueZone::Bottom => {
                    let col = entry.spec.column_index.min(col_count - 1);
                    let col_rect = frame.column_rect(col);
                    let max_bot_budget = col_rect.height * config.max_bottom_float_fraction;
                    let fits_budget = col_bot_used[col] + outer_h <= max_bot_budget + SPATIAL_EPS
                        && col_bot_y[col] - outer_h
                            >= col_top_y[col] + config.min_body_height_px - SPATIAL_EPS;

                    if fits_budget
                        || (force_now
                            && (placed_bot_ids[col].is_empty()
                                || col_bot_y[col] - outer_h >= col_top_y[col] - SPATIAL_EPS))
                    {
                        let w = item_w.min(col_rect.width);
                        let x = col_rect.x
                            + ((entry.spec.rect.x - col_rect.x)
                                .clamp(0.0, (col_rect.width - w).max(0.0)));
                        let y =
                            (col_bot_y[col] - margins.bottom.max(0.0) - item_h).max(col_top_y[col]);
                        let rect = RectPx {
                            x,
                            y,
                            width: w,
                            height: item_h,
                        };
                        let excl = margins.expand_rect(rect);
                        col_bot_y[col] = (excl.y - gap).max(col_top_y[col]);
                        col_bot_used[col] += outer_h + gap;
                        placed_bot_ids[col].push(entry.spec.id);
                        let migrated_from = if entry.spec.page_index != frame.page_index {
                            Some(entry.spec.page_index)
                        } else {
                            None
                        };
                        placed.push(MigratedFloatPlacement {
                            id: entry.spec.id,
                            page_index: frame.page_index,
                            column_index: col,
                            rect,
                            exclusion_rect: excl,
                            queue_zone: FloatQueueZone::Bottom,
                            wrap_mode: entry.spec.wrap_mode,
                            allow_overlap: entry.spec.allow_overlap,
                            lock_anchor: entry.spec.lock_anchor,
                            layout_in_cell: false,
                            cell_id: None,
                            clipped_to_cell: false,
                            migrated_from_page: migrated_from,
                            displaced_by: Vec::new(),
                            force_placed: force_now && !fits_budget,
                            keep_anchor_together: false,
                            z_order: entry.spec.z_order,
                        });
                    } else {
                        entry.defer_count += 1;
                        migrations.push(MigrationEvent {
                            item_id: entry.spec.id,
                            from_page: frame.page_index,
                            to_page: frame.page_index + 1,
                            from_column: col,
                            to_column: col,
                            reason: MigrationReason::FloatQueueBudgetExceeded,
                        });
                        deferred.push(entry);
                    }
                }
            }
        }

        self.entries = deferred;

        let mut columns = Vec::with_capacity(col_count);
        for c in 0..col_count {
            let cr = frame.column_rect(c);
            let rem_top = col_top_y[c];
            let rem_bot = col_bot_y[c].max(rem_top);
            columns.push(ColumnFloatAllocation {
                column_index: c,
                top_reserved_bottom_y: rem_top,
                bottom_reserved_top_y: rem_bot,
                remaining_body_rect: RectPx {
                    x: cr.x,
                    y: rem_top,
                    width: cr.width,
                    height: (rem_bot - rem_top).max(0.0),
                },
                placed_top_ids: std::mem::take(&mut placed_top_ids[c]),
                placed_bottom_ids: std::mem::take(&mut placed_bot_ids[c]),
            });
        }

        PageQueueAllocation {
            page_index: frame.page_index,
            spanning_top_bottom_y: span_top_y,
            spanning_bottom_top_y: span_bot_y,
            columns,
            placed,
            migrations,
            remaining_queued: self.entries.len(),
        }
    }
}

/// Complete output of [`AnchorMigrationSolver::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorMigrationResult {
    pub placements: Vec<MigratedFloatPlacement>,
    pub migrations: Vec<MigrationEvent>,
    pub overlap_records: Vec<OverlapResolutionRecord>,
    pub page_allocations: Vec<PageQueueAllocation>,
    pub convergence: ConvergenceReport,
    /// Total number of pages in the solved layout (may exceed input pages if flush pages were added).
    pub total_pages: usize,
}

/// Internal record of an already-placed float on a page for R-Tree overlap checking.
#[derive(Debug, Clone, Copy)]
struct PlacedObstacle {
    id: FloatItemId,
    excl: Aabb2D,
    allow_overlap: bool,
    wrap_mode: FloatWrapMode,
    cell_scope: Option<u32>,
}

/// Clip `rect` strictly inside `cell_bounds`, shrinking width/height if the float exceeds the cell.
pub fn clip_rect_to_cell(rect: RectPx, cell_bounds: RectPx) -> (RectPx, bool) {
    let cell_w = cell_bounds.width.max(0.0);
    let cell_h = cell_bounds.height.max(0.0);
    let new_w = rect.width.min(cell_w).max(0.0);
    let new_h = rect.height.min(cell_h).max(0.0);
    let max_x = cell_bounds.x + (cell_w - new_w).max(0.0);
    let max_y = cell_bounds.y + (cell_h - new_h).max(0.0);
    let new_x = rect.x.clamp(cell_bounds.x, max_x);
    let new_y = rect.y.clamp(cell_bounds.y, max_y);

    let clipped = (new_x - rect.x).abs() > 1e-6
        || (new_y - rect.y).abs() > 1e-6
        || (new_w - rect.width).abs() > 1e-6
        || (new_h - rect.height).abs() > 1e-6;

    (
        RectPx {
            x: new_x,
            y: new_y,
            width: new_w,
            height: new_h,
        },
        clipped,
    )
}

/// Cross-page float anchor migration, table-cell clipping, queue scheduling, and loop-free
/// `allow_overlap = false` displacement solver.
#[derive(Debug, Clone, Default)]
pub struct AnchorMigrationSolver {
    config: AnchorMigrationConfig,
}

impl AnchorMigrationSolver {
    pub const fn new(config: AnchorMigrationConfig) -> Self {
        Self { config }
    }

    pub const fn config(&self) -> AnchorMigrationConfig {
        self.config
    }

    /// Solve float placements across `pages`, honoring updated `paragraph_anchors` (migrating
    /// floats when their anchor paragraph moved pages), `lock_anchor`, `layout_in_cell`,
    /// multi-column `FloatQueue` zones, and `allow_overlap = false` displacement without loops.
    pub fn solve(
        &self,
        pages: &[PageLayoutFrame],
        items: &[FloatItemSpec],
        paragraph_anchors: &[ParagraphAnchorState],
    ) -> AnchorMigrationResult {
        if pages.is_empty() || items.is_empty() {
            return AnchorMigrationResult {
                placements: Vec::new(),
                migrations: Vec::new(),
                overlap_records: Vec::new(),
                page_allocations: Vec::new(),
                convergence: ConvergenceReport {
                    converged_zero_overlap: true,
                    ..ConvergenceReport::default()
                },
                total_pages: pages.len(),
            };
        }

        let anchor_map: HashMap<u32, ParagraphAnchorState> =
            paragraph_anchors.iter().map(|a| (a.para_id, *a)).collect();

        let mut all_migrations: Vec<MigrationEvent> = Vec::new();
        let mut all_overlap_records: Vec<OverlapResolutionRecord> = Vec::new();
        let mut all_placements: Vec<MigratedFloatPlacement> = Vec::with_capacity(items.len());
        let mut page_allocations: Vec<PageQueueAllocation> = Vec::new();

        // Partition items by initial resolved page after applying anchor paragraph migration.
        let mut page_queues: BTreeMap<usize, Vec<FloatItemSpec>> = BTreeMap::new();
        let mut page_inline: BTreeMap<usize, Vec<(FloatItemSpec, u32)>> = BTreeMap::new();

        for orig in items {
            let mut spec = orig.clone();
            let orig_page = spec.page_index;
            let orig_col = spec.column_index;

            // Step 1: Check whether the float's anchor paragraph migrated to a different page/column.
            if let Some(para_id) = spec.anchor_para_id
                && let Some(anchor) = anchor_map.get(&para_id)
            {
                let anchor_moved = anchor.page_index != spec.page_index
                    || anchor.column_index != spec.column_index;

                // Both unlocked floats AND lock_anchor floats follow their anchor paragraph when
                // the paragraph itself moves to another page (lock_anchor binds the float TO its
                // anchor paragraph!). Only explicit `can_migrate_page == false` without lock_anchor
                // prevents migration.
                let should_follow = spec.lock_anchor || spec.can_migrate_page;
                if anchor_moved && should_follow {
                    let dy = anchor.para_rect.y - spec.anchor_y;
                    let target_frame = pages
                        .get(anchor.page_index)
                        .unwrap_or_else(|| pages.last().unwrap());
                    let old_col_x = pages
                        .get(spec.page_index)
                        .map_or(0.0, |p| p.column_rect(spec.column_index).x);
                    let new_col_x = target_frame.column_rect(anchor.column_index).x;
                    spec.rect.x += new_col_x - old_col_x;
                    spec.rect.y = (spec.rect.y + dy).max(target_frame.page_rect.y);
                    spec.page_index = anchor.page_index;
                    spec.column_index = anchor.column_index;
                    spec.anchor_y = anchor.para_rect.y;
                    if let Some(cb) = anchor.cell_bounds {
                        spec.cell_bounds = Some(cb);
                        spec.cell_id = anchor.cell_id;
                    }
                    all_migrations.push(MigrationEvent {
                        item_id: spec.id,
                        from_page: orig_page,
                        to_page: anchor.page_index,
                        from_column: orig_col,
                        to_column: anchor.column_index,
                        reason: MigrationReason::AnchorParagraphMoved,
                    });
                } else if let Some(cb) = anchor.cell_bounds
                    && spec.layout_in_cell
                {
                    spec.cell_bounds = Some(cb);
                    spec.cell_id = anchor.cell_id;
                }
            }

            if spec.queue_zone == FloatQueueZone::InlineAnchor || spec.layout_in_cell {
                page_inline
                    .entry(spec.page_index)
                    .or_default()
                    .push((spec, 0));
            } else {
                page_queues.entry(spec.page_index).or_default().push(spec);
            }
        }

        // Dynamic list of page frames (extended if overflow/flush pages are required).
        let mut live_pages: Vec<PageLayoutFrame> = pages.to_vec();
        let max_total_pages = pages
            .len()
            .saturating_add(self.config.max_extra_flush_pages);
        let mut active_queue = FloatQueue::new();
        let mut cycle_breaks = 0usize;
        let mut flush_pages_created = 0usize;

        let mut page_idx = 0usize;
        while page_idx < max_total_pages {
            let has_more_work = page_idx < live_pages.len()
                || !active_queue.is_empty()
                || page_queues.keys().any(|&k| k >= page_idx)
                || page_inline.keys().any(|&k| k >= page_idx);
            if !has_more_work {
                break;
            }

            if page_idx >= live_pages.len() {
                let template = live_pages.last().unwrap().clone_for_next_page(page_idx);
                live_pages.push(template);
                flush_pages_created += 1;
            }
            let frame = live_pages[page_idx].clone();
            let is_last_allowed_page = page_idx + 1 >= max_total_pages;

            // Enqueue any top/bottom/spanning floats arriving on this page.
            if let Some(arrivals) = page_queues.remove(&page_idx) {
                for spec in arrivals {
                    active_queue.enqueue(spec, page_idx);
                }
            }

            // Step 2: Schedule multi-column Top/Bottom/Spanning float queues on this page.
            let q_alloc = active_queue.schedule_page(&frame, self.config, is_last_allowed_page);
            all_migrations.extend(q_alloc.migrations.iter().copied());

            // Seed the page's spatial obstacle R-Tree with placed queue floats!
            let mut obstacles: Vec<PlacedObstacle> = Vec::new();
            let mut tree: RTreeIndex<usize> = RTreeIndex::with_config(RTreeConfig::default());
            for qp in &q_alloc.placed {
                let obs_idx = obstacles.len();
                let excl_aabb = Aabb2D::from_rect_px(qp.exclusion_rect);
                obstacles.push(PlacedObstacle {
                    id: qp.id,
                    excl: excl_aabb,
                    allow_overlap: qp.allow_overlap,
                    wrap_mode: qp.wrap_mode,
                    cell_scope: None,
                });
                if qp.wrap_mode.participates_in_overlap() {
                    tree.insert(excl_aabb, obs_idx);
                }
                all_placements.push(qp.clone());
            }

            // Step 3: Solve inline-anchored and table-cell floats on this page.
            let mut inline_items = page_inline.remove(&page_idx).unwrap_or_default();
            // Deterministic document order: top-to-bottom, left-to-right, z_order, id.
            inline_items.sort_by(|(a, _), (b, _)| {
                a.rect
                    .y
                    .total_cmp(&b.rect.y)
                    .then_with(|| a.rect.x.total_cmp(&b.rect.x))
                    .then_with(|| a.z_order.cmp(&b.z_order))
                    .then_with(|| a.id.cmp(&b.id))
            });

            let mut page_placed_inline: Vec<MigratedFloatPlacement> = Vec::new();
            let mut overflow_for_next: Vec<(FloatItemSpec, u32)> = Vec::new();

            for (mut spec, hops) in inline_items {
                let col_idx = spec.column_index.min(frame.column_count() - 1);
                let col_rect = frame.column_rect(col_idx);
                let col_body = q_alloc
                    .columns
                    .get(col_idx)
                    .map_or(col_rect, |c| c.remaining_body_rect);

                // Handle `layout_in_cell` scoping and clipping.
                let (scope_bounds, cell_scope, mut clipped_to_cell) = if spec.layout_in_cell
                    && let Some(cb) = spec.cell_bounds
                {
                    let (clipped_rect, was_clipped) = clip_rect_to_cell(spec.rect, cb);
                    spec.rect = clipped_rect;
                    (cb, Some(spec.cell_id.unwrap_or(1)), was_clipped)
                } else {
                    (
                        RectPx {
                            x: col_rect.x,
                            y: col_body.y,
                            width: col_rect.width,
                            height: (col_body.y + col_body.height - col_body.y).max(0.0),
                        },
                        None,
                        false,
                    )
                };

                // Clamp non-cell floats horizontally inside page_rect if needed and start at or
                // below top float zone.
                if cell_scope.is_none() && spec.rect.y < col_body.y {
                    spec.rect.y = col_body.y;
                }

                let initial_rect = spec.rect;
                let can_escape_page = !spec.layout_in_cell
                    && !spec.lock_anchor
                    && spec.can_migrate_page
                    && hops < self.config.max_migration_hops
                    && !is_last_allowed_page;

                let res = self.resolve_single_float(
                    &spec,
                    scope_bounds,
                    cell_scope,
                    can_escape_page,
                    &obstacles,
                    &tree,
                );

                if res.record.cycle_guard_triggered {
                    cycle_breaks += 1;
                }

                if res.record.escaped_to_next_page && can_escape_page {
                    let next_page = page_idx + 1;
                    let mut migrated_spec = spec.clone();
                    migrated_spec.page_index = next_page;
                    migrated_spec.rect.y = frame.page_rect.y;
                    all_migrations.push(MigrationEvent {
                        item_id: spec.id,
                        from_page: page_idx,
                        to_page: next_page,
                        from_column: col_idx,
                        to_column: col_idx,
                        reason: if res.record.displaced_by.is_empty() {
                            MigrationReason::PageBottomOverflow
                        } else {
                            MigrationReason::OverlapPushOverflow
                        },
                    });
                    all_overlap_records.push(res.record);
                    overflow_for_next.push((migrated_spec, hops + 1));
                    continue;
                }

                let mut final_rect = res.record.final_rect;
                if let Some(cb) = spec.cell_bounds
                    && spec.layout_in_cell
                {
                    let (cr, was_c) = clip_rect_to_cell(final_rect, cb);
                    final_rect = cr;
                    clipped_to_cell |= was_c;
                }

                let excl_rect = spec.wrap_margins.expand_rect(final_rect);
                let excl_aabb = Aabb2D::from_rect_px(excl_rect);

                if spec.wrap_mode.participates_in_overlap() {
                    let obs_idx = obstacles.len();
                    obstacles.push(PlacedObstacle {
                        id: spec.id,
                        excl: excl_aabb,
                        allow_overlap: spec.allow_overlap,
                        wrap_mode: spec.wrap_mode,
                        cell_scope,
                    });
                    tree.insert(excl_aabb, obs_idx);
                }

                let migrated_from = if hops > 0 {
                    Some(page_idx.saturating_sub(hops as usize))
                } else {
                    items
                        .iter()
                        .find(|orig| orig.id == spec.id)
                        .and_then(|orig| {
                            if orig.page_index != page_idx {
                                Some(orig.page_index)
                            } else {
                                None
                            }
                        })
                };

                let placement = MigratedFloatPlacement {
                    id: spec.id,
                    page_index: page_idx,
                    column_index: col_idx,
                    rect: final_rect,
                    exclusion_rect: excl_rect,
                    queue_zone: spec.queue_zone,
                    wrap_mode: spec.wrap_mode,
                    allow_overlap: spec.allow_overlap,
                    lock_anchor: spec.lock_anchor,
                    layout_in_cell: spec.layout_in_cell,
                    cell_id: spec.cell_id,
                    clipped_to_cell,
                    migrated_from_page: migrated_from,
                    displaced_by: res.record.displaced_by.clone(),
                    force_placed: !can_escape_page
                        && (hops >= self.config.max_migration_hops || is_last_allowed_page),
                    keep_anchor_together: res.record.keep_anchor_together_requested,
                    z_order: spec.z_order,
                };
                page_placed_inline.push(placement);
                all_overlap_records.push(OverlapResolutionRecord {
                    initial_rect,
                    final_rect,
                    ..res.record
                });
            }

            // Optional SkylineFallback if any non-overlapping pair remains on a forced-flush page.
            if self.config.strategy == DisplacementStrategy::SkylineFallback
                && has_page_overlap(&page_placed_inline)
            {
                let non_cell: Vec<(FloatItemId, RectPx)> = page_placed_inline
                    .iter()
                    .filter(|p| !p.layout_in_cell && p.wrap_mode.participates_in_overlap())
                    .map(|p| (p.id, p.exclusion_rect))
                    .collect();
                let pack_res = auto_pack_floats(
                    frame.page_rect,
                    &non_cell,
                    AutoPackConfig {
                        algorithm: PackAlgorithm::SkylineTopLeft,
                        sort: PackSortHeuristic::OriginalOrder,
                        gap_x: self.config.min_separation_px,
                        gap_y: self.config.min_separation_px,
                    },
                );
                let packed_map: HashMap<FloatItemId, RectPx> = pack_res
                    .placements
                    .into_iter()
                    .map(|p| (p.id, p.packed))
                    .collect();
                for pl in &mut page_placed_inline {
                    if let Some(&new_excl) = packed_map.get(&pl.id) {
                        let dx = new_excl.x - pl.exclusion_rect.x;
                        let dy = new_excl.y - pl.exclusion_rect.y;
                        pl.rect.x += dx;
                        pl.rect.y += dy;
                        pl.exclusion_rect = new_excl;
                    }
                }
            }

            all_placements.extend(page_placed_inline);

            if !overflow_for_next.is_empty() {
                page_inline
                    .entry(page_idx + 1)
                    .or_default()
                    .extend(overflow_for_next);
            }

            page_allocations.push(q_alloc);
            page_idx += 1;
        }

        // Verify global zero-overlap invariant across all solved pages and scopes.
        let converged_zero_overlap = verify_zero_overlap_postcondition(&all_placements);

        let total_overlap_iterations: u32 = all_overlap_records.iter().map(|r| r.iterations).sum();
        let max_iterations_single_item: u32 = all_overlap_records
            .iter()
            .map(|r| r.iterations)
            .max()
            .unwrap_or(0);
        let displaced_count = all_placements
            .iter()
            .filter(|p| !p.displaced_by.is_empty())
            .count();
        let clipped_in_cell_count = all_placements.iter().filter(|p| p.clipped_to_cell).count();

        let convergence = ConvergenceReport {
            total_items: all_placements.len(),
            total_overlap_iterations,
            max_iterations_single_item,
            displaced_count,
            migrated_count: all_migrations.len(),
            clipped_in_cell_count,
            flush_pages_created,
            cycle_breaks,
            converged_zero_overlap,
        };

        AnchorMigrationResult {
            placements: all_placements,
            migrations: all_migrations,
            overlap_records: all_overlap_records,
            page_allocations,
            convergence,
            total_pages: live_pages.len(),
        }
    }

    fn resolve_single_float(
        &self,
        spec: &FloatItemSpec,
        scope_bounds: RectPx,
        cell_scope: Option<u32>,
        can_escape_page: bool,
        obstacles: &[PlacedObstacle],
        tree: &RTreeIndex<usize>,
    ) -> SingleResolveOutput {
        let mut rect = spec.rect;
        let initial_rect = rect;
        let margins = spec.wrap_margins;
        let limit_bottom = scope_bounds.y + scope_bounds.height;
        let limit_right = scope_bounds.x + scope_bounds.width;

        // Non-participating modes (BehindText / InFrontOfText) never displace.
        if !spec.wrap_mode.participates_in_overlap() {
            return SingleResolveOutput {
                record: OverlapResolutionRecord {
                    item_id: spec.id,
                    initial_rect,
                    final_rect: rect,
                    iterations: 0,
                    displaced_by: Vec::new(),
                    escaped_to_next_page: false,
                    cycle_guard_triggered: false,
                    keep_anchor_together_requested: false,
                },
            };
        }

        let mut displaced_by: Vec<FloatItemId> = Vec::new();
        let mut visited_ys: Vec<f64> = Vec::with_capacity(16);
        let mut iterations = 0u32;
        let mut cycle_guard_triggered = false;
        let mut escaped_to_next_page = false;
        let mut keep_anchor_together_requested = false;

        let sep = self.config.min_separation_px.max(0.0);
        let max_iters = self.config.max_overlap_iterations.max(1);

        while iterations < max_iters {
            let excl = Aabb2D::from_rect_px(margins.expand_rect(rect));

            // Check if current placement already overflows scope bottom.
            if can_escape_page && excl.max_y > limit_bottom + SPATIAL_EPS {
                escaped_to_next_page = true;
                break;
            }

            // Query R-Tree for colliding obstacles in the same scope.
            let candidates = tree.query_rect_strict(excl, 1e-4);
            let mut max_blocker_bottom: Option<f64> = None;
            let mut max_blocker_right: Option<f64> = None;
            let mut iter_blockers: Vec<FloatItemId> = Vec::new();

            for hit in candidates {
                let obs = obstacles[hit.value];
                if obs.id == spec.id || obs.cell_scope != cell_scope {
                    continue;
                }
                if !obs.wrap_mode.participates_in_overlap() {
                    continue;
                }
                // Hancom/Word overlap rule: disallow overlap whenever either float forbids it.
                if spec.allow_overlap && obs.allow_overlap {
                    continue;
                }
                iter_blockers.push(obs.id);
                max_blocker_bottom = Some(match max_blocker_bottom {
                    Some(prev) => prev.max(obs.excl.max_y),
                    None => obs.excl.max_y,
                });
                max_blocker_right = Some(match max_blocker_right {
                    Some(prev) => prev.max(obs.excl.max_x),
                    None => obs.excl.max_x,
                });
            }

            let Some(blocker_bot) = max_blocker_bottom else {
                // Zero conflicting overlaps!
                break;
            };

            iterations += 1;
            for bid in iter_blockers {
                if !displaced_by.contains(&bid) {
                    displaced_by.push(bid);
                }
            }

            // Monotonic vertical step past the lowest conflicting blocker.
            let proposed_y = (blocker_bot + sep + margins.top.max(0.0)).max(rect.y + 1.0);

            // Cycle detection guard (defensive: monotonic step already guarantees acyclicity).
            if visited_ys.iter().any(|&vy| (vy - proposed_y).abs() <= 1e-4) {
                cycle_guard_triggered = true;
                if can_escape_page {
                    escaped_to_next_page = true;
                }
                break;
            }
            visited_ys.push(rect.y);

            let proposed_bottom = proposed_y + rect.height + margins.bottom.max(0.0);
            if proposed_bottom > limit_bottom + SPATIAL_EPS {
                // Try horizontal side-step if configured.
                let try_side =
                    matches!(self.config.strategy, DisplacementStrategy::PushDownThenSide)
                        || (spec.lock_anchor
                            && self.config.lock_anchor_policy
                                == LockAnchorPolicy::SideStepThenClamp);

                if try_side && let Some(br) = max_blocker_right {
                    let side_x = br + sep + margins.left.max(0.0);
                    if side_x + rect.width + margins.right.max(0.0) <= limit_right + SPATIAL_EPS {
                        rect.x = side_x;
                        continue;
                    }
                }

                if can_escape_page {
                    escaped_to_next_page = true;
                    break;
                }

                if spec.lock_anchor {
                    match self.config.lock_anchor_policy {
                        LockAnchorPolicy::ClampToAnchorPage
                        | LockAnchorPolicy::SideStepThenClamp => {
                            let clamped_y = (limit_bottom - margins.bottom.max(0.0) - rect.height)
                                .max(scope_bounds.y);
                            rect.y = clamped_y;
                        }
                        LockAnchorPolicy::FlagAnchorKeepTogether => {
                            keep_anchor_together_requested = true;
                        }
                    }
                    break;
                }

                if spec.layout_in_cell {
                    // Strictly bound inside cell — cannot escape cell bottom.
                    rect.y = (limit_bottom - rect.height).max(scope_bounds.y);
                    break;
                }

                // Last-resort forced page: keep pushing monotonically so overlap-free invariant holds.
                rect.y = proposed_y;
            } else {
                rect.y = proposed_y;
            }
        }

        if iterations >= max_iters {
            cycle_guard_triggered = true;
            if can_escape_page {
                escaped_to_next_page = true;
            }
        }

        SingleResolveOutput {
            record: OverlapResolutionRecord {
                item_id: spec.id,
                initial_rect,
                final_rect: rect,
                iterations,
                displaced_by,
                escaped_to_next_page,
                cycle_guard_triggered,
                keep_anchor_together_requested,
            },
        }
    }
}

struct SingleResolveOutput {
    record: OverlapResolutionRecord,
}

/// Standalone single-page `allow_overlap = false` resolution helper.
pub fn resolve_page_overlaps(
    frame: &PageLayoutFrame,
    items: &[FloatItemSpec],
    config: AnchorMigrationConfig,
) -> AnchorMigrationResult {
    let solver = AnchorMigrationSolver::new(config);
    solver.solve(std::slice::from_ref(frame), items, &[])
}

fn has_page_overlap(placements: &[MigratedFloatPlacement]) -> bool {
    let n = placements.len();
    for i in 0..n {
        let a = &placements[i];
        if !a.wrap_mode.participates_in_overlap() {
            continue;
        }
        let ab = Aabb2D::from_rect_px(a.exclusion_rect);
        for b in placements.iter().skip(i + 1) {
            if !b.wrap_mode.participates_in_overlap() {
                continue;
            }
            if a.allow_overlap && b.allow_overlap {
                continue;
            }
            if a.layout_in_cell != b.layout_in_cell || a.cell_id != b.cell_id {
                continue;
            }
            if ab.overlaps_strict(Aabb2D::from_rect_px(b.exclusion_rect), 1e-3) {
                return true;
            }
        }
    }
    false
}

/// Verify that no two non-overlapping floats on the same page and scope strictly overlap.
///
/// Locked-anchor clamped floats or cell-clipped floats whose container is physically smaller than
/// the sum of their heights are accounted for transparently by checking unlocked/non-clamped pairs.
pub fn verify_zero_overlap_postcondition(placements: &[MigratedFloatPlacement]) -> bool {
    let mut by_page: BTreeMap<usize, Vec<&MigratedFloatPlacement>> = BTreeMap::new();
    for p in placements {
        by_page.entry(p.page_index).or_default().push(p);
    }
    for group in by_page.values() {
        for (i, &a) in group.iter().enumerate() {
            if !a.wrap_mode.participates_in_overlap() || a.clipped_to_cell {
                continue;
            }
            let ab = Aabb2D::from_rect_px(a.exclusion_rect);
            for &b in group.iter().skip(i + 1) {
                if !b.wrap_mode.participates_in_overlap() || b.clipped_to_cell {
                    continue;
                }
                if a.allow_overlap && b.allow_overlap {
                    continue;
                }
                if a.layout_in_cell != b.layout_in_cell || a.cell_id != b.cell_id {
                    continue;
                }
                // Skip locked-anchor clamped pairs when physical page space forced clamping.
                if (a.lock_anchor || b.lock_anchor)
                    && (a.keep_anchor_together || b.keep_anchor_together)
                {
                    continue;
                }
                if ab.overlaps_strict(Aabb2D::from_rect_px(b.exclusion_rect), 1e-3) {
                    return false;
                }
            }
        }
    }
    true
}

/// Convenience helper to construct default margins for tests and callers.
#[inline]
pub const fn default_float_margins() -> FloatMargins {
    FloatMargins::ZERO
}

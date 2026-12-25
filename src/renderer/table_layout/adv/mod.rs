//! Advanced Multi-Level Table Layout & Split Engine (Wave 18).
//!
//! Modularized into:
//! - [`nested_solver`]: Arbitrary-depth (up to 8 levels, cycle/depth-guarded) recursive
//!   nested table min/max intrinsic width & height solver with deterministic `Fx`-style
//!   FNV-1a constraint caching, proportional width distribution, and bottom-up row height
//!   propagation.
//! - [`page_splitter`]: Cross-page & cross-column table breaker supporting `PageBreakMode`
//!   (`None`, `Cell`, `Table`), `cant_split` row preservation, orphan-header guard, 3+-page
//!   straddling `row_span` slicing with remaining content redistribution, and repeating
//!   continuation / subtotal / carry-forward rows (`계속`, `소계`, `이월`).
//! - [`float_table`]: Floating table placement, `Left`/`Right`/`Both` text-wrap exclusion
//!   zones, `SpanAllColumns` newspaper multi-column interaction, and side-by-side table
//!   collision avoidance.
//! - [`caption_solver`]: 4-side (`Top`, `Bottom`, `Left`, `Right`) Hancom table caption
//!   geometry engine with `gap`, `FullSize`/`AutoWidth`, keep-with-table pagination glue,
//!   sequential & chapter-prefixed auto-numbering (`표 1`, `Table 1-1`), and continuation
//!   suffixes (`표 1 (계속)`).

pub mod caption_solver;
pub mod float_table;
pub mod nested_solver;
pub mod page_splitter;

#[cfg(test)]
mod tests;

pub use caption_solver::{
    CaptionHorzAlign, CaptionNumberingStyle, CaptionPaginationAction, CaptionWidthMode,
    DEFAULT_SIDE_CAPTION_WIDTH_PX, FormattedTableNumber, SliceCaptionPlacement, TableCaptionInput,
    TableCaptionLayout, TableCaptionNumberer, build_slice_caption,
    evaluate_caption_pagination_glue, solve_table_caption,
};
pub use float_table::{
    CollisionAdjustment, ColumnBand, ColumnSpanPolicy, DEFAULT_MIN_WRAP_LANE_PX,
    ExternalFloatObstacle, FloatTableTracker, FloatTableWrapSide, FloatingTableSpec, LaneSide,
    MultiColumnLayout, NewspaperColumnSplit, PlacedFloatingTable, TableExclusionZone, TextWrapLane,
    subtract_1d_interval,
};
pub use nested_solver::{
    CellTextDemand, DEFAULT_CACHE_CAPACITY, DEFAULT_MIN_COL_WIDTH_PX, DepthGuardPolicy,
    FlattenedNestedTable, FnvBuildHasher, FnvHashMap, FnvHasher, IntrinsicCacheKey,
    IntrinsicSizeBounds, LayoutCacheKey, MAX_ADV_NESTED_DEPTH, NestedCacheStats, NestedCellSpec,
    NestedConstraintCache, NestedSolverConfig, NestedSolverError, NestedTableNode,
    NestedTableSolver, RowHeightDistMode, SolvedNestedCell, SolvedNestedTable,
    SolvedNestedTablePlacement, WIDTH_QUANTIZATION_SCALE, compute_axis_positions,
    distribute_column_widths, fnv_map_with_capacity, new_fnv_map, quantize_width_px,
    solve_bottom_up_row_heights, spanned_extent,
};
pub use page_splitter::{
    AdvSplitResult, AdvSplitSlice, ContinuationRowConfig, ContinuationRowKind,
    ContinuationRowSlice, DEFAULT_MAX_SPLIT_REGIONS, PageBreakMode, PageSplitConfig,
    RegionSequenceSpec, RowSpanRedistribution, SplitCellContent, SplitCellFragment,
    SplitRegionBudget, SplitRegionKind, SplitRowSpec, SplitTableInput, split_table_advanced,
};

use crate::model::shapes::CaptionSide;
use crate::model::table::{CellRotation, RichTable, Table};
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::renderer::table_layout::grid::CellPadding;
use crate::units::{Margins, RectPx};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::Range;

const ADV_EPS: f64 = 1e-6;

// ─────────────────────────────────────────────────────────────────────────────
// Core Shared Identity & Geometry Primitives
// ─────────────────────────────────────────────────────────────────────────────

/// Stable unique identifier for a table node in a nested table hierarchy.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct TableNodeId(pub u64);

impl TableNodeId {
    /// Default root sentinel ID.
    pub const ROOT: Self = Self(0);

    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Deterministically derive a collision-resistant child table ID from `(parent, cell_index, ordinal)`.
    #[inline]
    pub const fn child(self, cell_index: usize, nested_ordinal: usize) -> Self {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut h = self.0 ^ 0xcbf2_9ce4_8422_2325;
        h ^= cell_index as u64;
        h = h.wrapping_mul(PRIME);
        h ^= (nested_ordinal as u64).wrapping_add(1);
        h = h.wrapping_mul(PRIME);
        Self(h)
    }
}

impl fmt::Display for TableNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tbl#{}", self.0)
    }
}

/// Outer margins around a table in CSS pixels (`1 px = 75 HWPUNIT`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TableMarginsPx {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

impl TableMarginsPx {
    pub const ZERO: Self = Self {
        left: 0.0,
        right: 0.0,
        top: 0.0,
        bottom: 0.0,
    };

    #[inline]
    pub const fn new(left: f64, right: f64, top: f64, bottom: f64) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
        }
    }

    #[inline]
    pub const fn uniform(v: f64) -> Self {
        Self {
            left: v,
            right: v,
            top: v,
            bottom: v,
        }
    }

    pub fn from_hwp_margins(m: Margins) -> Self {
        Self {
            left: hwp_unit_to_px(m.left).max(0.0),
            right: hwp_unit_to_px(m.right).max(0.0),
            top: hwp_unit_to_px(m.top).max(0.0),
            bottom: hwp_unit_to_px(m.bottom).max(0.0),
        }
    }

    #[inline]
    pub fn horiz(self) -> f64 {
        self.left.max(0.0) + self.right.max(0.0)
    }

    #[inline]
    pub fn vert(self) -> f64 {
        self.top.max(0.0) + self.bottom.max(0.0)
    }
}

/// Construct a zero-sized [`RectPx`] at `(0.0, 0.0)`.
#[inline]
pub const fn rect_zero() -> RectPx {
    RectPx {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    }
}

/// Right edge (`x + width.max(0.0)`) of `r`.
#[inline]
pub fn rect_right(r: RectPx) -> f64 {
    r.x + r.width.max(0.0)
}

/// Bottom edge (`y + height.max(0.0)`) of `r`.
#[inline]
pub fn rect_bottom(r: RectPx) -> f64 {
    r.y + r.height.max(0.0)
}

/// Tight bounding rectangle enclosing both `a` and `b`.
#[inline]
pub fn rect_union(a: RectPx, b: RectPx) -> RectPx {
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let max_x = rect_right(a).max(rect_right(b));
    let max_y = rect_bottom(a).max(rect_bottom(b));
    RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    }
}

/// Returns `true` if `a` and `b` have strictly positive 2D interior overlap beyond `eps`.
#[inline]
pub fn rect_intersects(a: RectPx, b: RectPx, eps: f64) -> bool {
    a.x < rect_right(b) - eps
        && b.x < rect_right(a) - eps
        && a.y < rect_bottom(b) - eps
        && b.y < rect_bottom(a) - eps
}

// ─────────────────────────────────────────────────────────────────────────────
// Orchestrator Configuration, Input, Output & Diagnostics
// ─────────────────────────────────────────────────────────────────────────────

/// Unified configuration for [`AdvTableSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvTableConfig {
    pub nested: NestedSolverConfig,
    pub split: PageSplitConfig,
    pub caption_numbering: CaptionNumberingStyle,
    /// Default body font size (px) used when converting model [`Table`]/[`RichTable`] text.
    pub default_font_size_px: f64,
    /// Default minimum surviving text-wrap lane width (px) beside floating tables.
    pub default_min_wrap_lane_px: f64,
}

impl Default for AdvTableConfig {
    fn default() -> Self {
        Self {
            nested: NestedSolverConfig::default(),
            split: PageSplitConfig::default(),
            caption_numbering: CaptionNumberingStyle::korean_default(),
            default_font_size_px: 12.0,
            default_min_wrap_lane_px: DEFAULT_MIN_WRAP_LANE_PX,
        }
    }
}

/// Page & column flow context passed into [`AdvTableSolver::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvPageContext {
    pub page_rect: RectPx,
    pub start_page: usize,
    pub start_column: usize,
    pub columns_per_page: usize,
    pub column_gutter_px: f64,
    /// Remaining vertical height available in the starting page/column slot.
    pub first_region_available_height: f64,
    /// Initial Y coordinate inside the starting page/column slot.
    pub cursor_y: f64,
}

impl AdvPageContext {
    /// Standard A4-like single-column content box (`520 × 760 px`) starting at page 0.
    pub fn standard_single_column(available_height: f64) -> Self {
        let page_rect = RectPx {
            x: 0.0,
            y: 0.0,
            width: 520.0,
            height: 760.0,
        };
        Self {
            page_rect,
            start_page: 0,
            start_column: 0,
            columns_per_page: 1,
            column_gutter_px: 0.0,
            first_region_available_height: available_height.max(0.0),
            cursor_y: (page_rect.height - available_height).max(0.0),
        }
    }

    /// Multi-column newspaper page context.
    pub fn multi_column(
        page_rect: RectPx,
        columns_per_page: usize,
        gutter_px: f64,
        first_col_available_height: f64,
    ) -> Self {
        Self {
            page_rect,
            start_page: 0,
            start_column: 0,
            columns_per_page: columns_per_page.max(1),
            column_gutter_px: gutter_px.max(0.0),
            first_region_available_height: first_col_available_height.max(0.0),
            cursor_y: page_rect.y + (page_rect.height - first_col_available_height).max(0.0),
        }
    }

    /// Build a [`MultiColumnLayout`] matching this page context.
    pub fn to_multi_column_layout(&self) -> MultiColumnLayout {
        MultiColumnLayout::uniform(self.page_rect, self.columns_per_page, self.column_gutter_px)
    }

    /// Build a [`RegionSequenceSpec`] matching this page context.
    pub fn to_region_sequence(&self) -> RegionSequenceSpec {
        let layout = self.to_multi_column_layout();
        let geoms: Vec<(f64, f64)> = layout.columns.iter().map(|c| (c.x, c.width)).collect();
        RegionSequenceSpec {
            columns_per_page: layout.column_count(),
            start_page: self.start_page,
            start_column: self.start_column.min(layout.column_count() - 1),
            first_region_available_height: self.first_region_available_height.max(0.0),
            full_region_height: self.page_rect.height.max(1.0),
            column_geometries: geoms,
            top_y: self.page_rect.y,
            first_origin_y: self.cursor_y,
        }
    }
}

/// Complete input bundle for a single [`AdvTableSolver::solve`] invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvTableInput {
    pub table_tree: NestedTableNode,
    pub page_context: AdvPageContext,
    pub caption: Option<TableCaptionInput>,
    pub float_spec: Option<FloatingTableSpec>,
    pub split_override: Option<PageSplitConfig>,
}

impl AdvTableInput {
    pub fn new(table_tree: NestedTableNode, page_context: AdvPageContext) -> Self {
        Self {
            table_tree,
            page_context,
            caption: None,
            float_spec: None,
            split_override: None,
        }
    }

    pub fn with_caption(mut self, caption: TableCaptionInput) -> Self {
        self.caption = Some(caption);
        self
    }

    pub fn with_float(mut self, float_spec: FloatingTableSpec) -> Self {
        self.float_spec = Some(float_spec);
        self
    }

    pub fn with_split_config(mut self, split_cfg: PageSplitConfig) -> Self {
        self.split_override = Some(split_cfg);
        self
    }
}

/// Placement of a nested child table mapped onto a specific output [`TableSlice`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestedSlicePlacement {
    pub id: TableNodeId,
    pub depth: usize,
    pub parent_cell_index: usize,
    /// Bounding rectangle in slice-local coordinates (`y = 0` at top of slice table box).
    pub slice_local_rect: RectPx,
    pub col_count: usize,
    pub row_count: usize,
}

/// Unified single-page / single-column output slice produced by [`AdvTableSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableSlice {
    pub slice_index: usize,
    pub page_index: usize,
    pub column_index: usize,
    pub region_kind: SplitRegionKind,
    /// Composite outer placement rect on the page (table + caption for this slice).
    pub placement_rect: RectPx,
    /// Table box rect on the page (excluding caption).
    pub table_rect: RectPx,
    /// Optional caption box rect for this slice.
    pub caption_rect: Option<RectPx>,
    /// Resolved caption text for this slice (e.g. `"표 1"` or `"표 1 (계속)"`).
    pub caption_label: Option<String>,
    /// `true` when this slice's caption carries a continuation suffix.
    pub is_continuation_caption: bool,
    /// Body row range `[start..end)` covered on this slice.
    pub row_range: Range<usize>,
    pub repeated_header_rows: usize,
    pub header_height: f64,
    pub carry_forward_row: Option<ContinuationRowSlice>,
    pub body_height: f64,
    pub subtotal_row: Option<ContinuationRowSlice>,
    pub continuation_notice_row: Option<ContinuationRowSlice>,
    pub cells: Vec<SplitCellFragment>,
    pub nested_placements: Vec<NestedSlicePlacement>,
    pub exclusion_zones: Vec<TableExclusionZone>,
    pub pushed_to_next_page: bool,
    pub spans_all_columns: bool,
}

/// Structured non-fatal diagnostic emitted during advanced table layout & splitting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AdvTableDiagnostic {
    NestedDepthTruncated {
        node_id: TableNodeId,
    },
    NestedCycleBroken {
        node_id: TableNodeId,
    },
    HorizontalOverflow {
        overflow_px: f64,
    },
    OrphanHeaderPrevented,
    HeaderRepeatSuppressed,
    CaptionKeptWithTable {
        action: CaptionPaginationAction,
    },
    RowSpanRedistributed {
        cell_index: usize,
        added_height: f64,
    },
    FloatCollisionResolved {
        adjustment: CollisionAdjustment,
    },
    SpannedMultipleColumns {
        start_col: usize,
        end_col: usize,
    },
    ForcedOverflowBreak {
        count: usize,
    },
}

/// Telemetry summary returned with [`AdvTableLayoutResult`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AdvTableStats {
    pub slice_count: usize,
    pub total_nested_tables: usize,
    pub max_nesting_depth: usize,
    pub redistribution_count: usize,
    pub cache_stats: NestedCacheStats,
}

/// Complete orchestrated layout & multi-page split result produced by [`AdvTableSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvTableLayoutResult {
    pub root_id: TableNodeId,
    pub total_width: f64,
    pub total_height: f64,
    pub resolved_nested: SolvedNestedTable,
    pub caption_layout: Option<TableCaptionLayout>,
    pub float_placement: Option<PlacedFloatingTable>,
    pub newspaper_split: Option<NewspaperColumnSplit>,
    pub slices: Vec<TableSlice>,
    pub redistributions: Vec<RowSpanRedistribution>,
    pub diagnostics: Vec<AdvTableDiagnostic>,
    pub stats: AdvTableStats,
}

/// Hard error returned by [`AdvTableSolver::solve`].
#[derive(Debug, Clone, PartialEq)]
pub enum AdvTableError {
    ZeroContainerBudget { width: f64 },
    NestedSolver(NestedSolverError),
}

impl From<NestedSolverError> for AdvTableError {
    fn from(value: NestedSolverError) -> Self {
        Self::NestedSolver(value)
    }
}

impl fmt::Display for AdvTableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroContainerBudget { width } => {
                write!(f, "container width budget must be positive, got {width}")
            }
            Self::NestedSolver(e) => write!(f, "nested table solver error: {e}"),
        }
    }
}

impl std::error::Error for AdvTableError {}

// ─────────────────────────────────────────────────────────────────────────────
// High-Level Orchestrator: AdvTableSolver
// ─────────────────────────────────────────────────────────────────────────────

/// Stateful orchestrator coordinating nested intrinsic/layout solving, captions,
/// floating multi-column placement, and advanced cross-page/column splitting.
#[derive(Debug, Clone)]
pub struct AdvTableSolver {
    config: AdvTableConfig,
    cache: NestedConstraintCache,
    numberer: TableCaptionNumberer,
    float_tracker: FloatTableTracker,
}

impl Default for AdvTableSolver {
    fn default() -> Self {
        Self::new(AdvTableConfig::default())
    }
}

impl AdvTableSolver {
    pub fn new(config: AdvTableConfig) -> Self {
        let cache = NestedConstraintCache::with_capacity(config.nested.cache_capacity);
        let numberer = TableCaptionNumberer::new(config.caption_numbering.clone());
        Self {
            config,
            cache,
            numberer,
            float_tracker: FloatTableTracker::new(),
        }
    }

    pub const fn config(&self) -> &AdvTableConfig {
        &self.config
    }

    pub fn cache(&self) -> &NestedConstraintCache {
        &self.cache
    }

    pub fn cache_mut(&mut self) -> &mut NestedConstraintCache {
        &mut self.cache
    }

    pub fn numberer(&self) -> &TableCaptionNumberer {
        &self.numberer
    }

    pub fn numberer_mut(&mut self) -> &mut TableCaptionNumberer {
        &mut self.numberer
    }

    pub fn float_tracker(&self) -> &FloatTableTracker {
        &self.float_tracker
    }

    pub fn float_tracker_mut(&mut self) -> &mut FloatTableTracker {
        &mut self.float_tracker
    }

    /// Enter a new chapter/section, resetting per-chapter caption numbering if configured
    /// and clearing page-local floating table state.
    pub fn enter_chapter(&mut self, chapter: u32) {
        self.numberer.enter_chapter(chapter);
        self.float_tracker.clear();
    }

    /// Clear page-local floating table obstacles when moving to a fresh page.
    pub fn begin_new_page(&mut self) {
        self.float_tracker.clear();
    }

    /// Reset all document-level caches, numbering counters, and float state.
    pub fn reset_document(&mut self) {
        self.cache.clear();
        self.numberer.reset();
        self.float_tracker.clear();
    }

    /// Solve a complete [`AdvTableInput`] through nested layout, captioning, floating
    /// multi-column placement, keep-with-table glue, and multi-page/column splitting.
    pub fn solve(&mut self, input: &AdvTableInput) -> Result<AdvTableLayoutResult, AdvTableError> {
        let col_layout = input.page_context.to_multi_column_layout();
        let start_col = input
            .page_context
            .start_column
            .min(col_layout.column_count() - 1);

        let base_budget_w = if let Some(ref fspec) = input.float_spec {
            match fspec.column_span {
                ColumnSpanPolicy::SpanAllColumns => col_layout.page_rect.width,
                ColumnSpanPolicy::SpanRange {
                    start_col: s,
                    end_col: e,
                } => col_layout.span_rect(s..e).width,
                ColumnSpanPolicy::AutoSpanWhenWiderThanColumn => fspec
                    .width
                    .max(col_layout.columns[start_col].width)
                    .min(col_layout.page_rect.width),
                ColumnSpanPolicy::SingleColumn => {
                    let col_w = col_layout.columns[start_col].width;
                    if fspec.width > ADV_EPS {
                        fspec.width.min(col_w)
                    } else {
                        col_w
                    }
                }
            }
        } else {
            col_layout.columns[start_col].width
        };

        if !base_budget_w.is_finite() || base_budget_w <= ADV_EPS {
            return Err(AdvTableError::ZeroContainerBudget {
                width: base_budget_w,
            });
        }

        // Reserve horizontal space for Left/Right side captions if no explicit table width overrides.
        let side_caption_reserve = match &input.caption {
            Some(cap) if matches!(cap.side, CaptionSide::Left | CaptionSide::Right) => {
                let cap_w = match cap.width_mode {
                    CaptionWidthMode::Explicit(w) => w,
                    CaptionWidthMode::FullSize | CaptionWidthMode::AutoWidth => {
                        cap.max_side_width.min(base_budget_w * 0.35)
                    }
                };
                cap_w + cap.gap.max(0.0)
            }
            _ => 0.0,
        };
        let table_budget_w =
            (base_budget_w - side_caption_reserve).max(self.config.nested.min_col_width);

        // 1. Recursive nested table intrinsic & constrained layout solve.
        let nested_solver = NestedTableSolver::new(self.config.nested);
        let resolved_nested =
            nested_solver.solve(&input.table_tree, table_budget_w, &mut self.cache)?;

        let mut diagnostics = Vec::new();
        for &tid in &resolved_nested.truncated_children {
            diagnostics.push(AdvTableDiagnostic::NestedDepthTruncated { node_id: tid });
        }
        for &cid in &resolved_nested.cycles_broken {
            diagnostics.push(AdvTableDiagnostic::NestedCycleBroken { node_id: cid });
        }
        if resolved_nested.overflow_width > ADV_EPS {
            diagnostics.push(AdvTableDiagnostic::HorizontalOverflow {
                overflow_px: resolved_nested.overflow_width,
            });
        }

        // 2. Caption geometry & auto-numbering solve.
        let initial_table_rect = RectPx {
            x: col_layout.columns[start_col].x,
            y: input.page_context.cursor_y,
            width: resolved_nested.total_width,
            height: resolved_nested.total_height,
        };
        let mut caption_layout = input.caption.as_ref().map(|cap_in| {
            solve_table_caption(
                input.table_tree.id,
                initial_table_rect,
                input.table_tree.outer_margin,
                cap_in,
                &mut self.numberer,
            )
        });

        // 3. Floating table & multi-column spanning placement (when floating spec is provided).
        let mut float_placement = None;
        let mut newspaper_split = None;
        if let Some(ref raw_fspec) = input.float_spec {
            let mut fspec = raw_fspec.clone();
            let (env_w, env_h) = match &caption_layout {
                Some(cl) => (cl.combined_rect.width, cl.combined_rect.height),
                None => (resolved_nested.total_width, resolved_nested.total_height),
            };
            fspec.id = input.table_tree.id;
            fspec.width = env_w;
            fspec.height = env_h;
            if fspec.min_wrap_lane_width <= ADV_EPS {
                fspec.min_wrap_lane_width = self.config.default_min_wrap_lane_px;
            }
            let placed = self.float_tracker.place_floating_table(&fspec, &col_layout);
            for adj in &placed.collision_adjustments {
                diagnostics.push(AdvTableDiagnostic::FloatCollisionResolved {
                    adjustment: adj.clone(),
                });
            }
            if placed
                .spanned_columns
                .end
                .saturating_sub(placed.spanned_columns.start)
                > 1
            {
                diagnostics.push(AdvTableDiagnostic::SpannedMultipleColumns {
                    start_col: placed.spanned_columns.start,
                    end_col: placed.spanned_columns.end,
                });
                newspaper_split = Some(FloatTableTracker::partition_newspaper_columns_around_span(
                    &col_layout,
                    &placed,
                ));
            }
            // Align caption_layout composite box onto placed float's content rect.
            if let Some(ref mut cl) = caption_layout {
                let dx = placed.table_rect.x - cl.combined_rect.x;
                let dy = placed.table_rect.y - cl.combined_rect.y;
                cl.translate(dx, dy);
            }
            float_placement = Some(placed);
        }

        // 4. Evaluate caption keep-with-table pagination glue & build split config/regions.
        let mut split_cfg = input
            .split_override
            .clone()
            .unwrap_or_else(|| self.config.split.clone());
        let mut region_seq = input.page_context.to_region_sequence();

        if let Some(ref placed) = float_placement
            && placed.spans_all_columns
        {
            // Spanning full-width tables paginate page-by-page across the full page width.
            region_seq = RegionSequenceSpec {
                columns_per_page: 1,
                start_page: input.page_context.start_page,
                start_column: 0,
                first_region_available_height: (rect_bottom(col_layout.page_rect)
                    - placed.table_rect.y)
                    .max(0.0),
                full_region_height: col_layout.page_rect.height.max(1.0),
                column_geometries: vec![(placed.table_rect.x, placed.table_rect.width.max(1.0))],
                top_y: col_layout.page_rect.y,
                first_origin_y: placed.table_rect.y,
            };
        }

        let header_rows = input
            .table_tree
            .header_row_count
            .min(resolved_nested.row_count);
        let header_h: f64 = resolved_nested.row_heights.iter().take(header_rows).sum();
        let first_body_h = resolved_nested
            .row_heights
            .get(header_rows)
            .copied()
            .unwrap_or(0.0);
        let min_head_h =
            header_h + first_body_h.min(split_cfg.min_body_height_with_header.max(first_body_h));

        let mut caption_deferred = false;
        let mut top_cap_first_overhead = 0.0_f64;
        let mut top_cap_cont_overhead = 0.0_f64;

        if let Some(ref cl) = caption_layout {
            let glue = evaluate_caption_pagination_glue(
                cl,
                region_seq.first_region_available_height,
                region_seq.full_region_height,
                min_head_h,
                resolved_nested.total_height,
            );
            if !matches!(glue, CaptionPaginationAction::KeepInPlace) {
                diagnostics.push(AdvTableDiagnostic::CaptionKeptWithTable { action: glue });
            }
            match glue {
                CaptionPaginationAction::DeferTableAndCaptionToNextPage { .. } => {
                    caption_deferred = true;
                }
                CaptionPaginationAction::PullLastRowWithBottomCaption { reserve_height } => {
                    split_cfg.bottom_caption_reserve_height =
                        split_cfg.bottom_caption_reserve_height.max(reserve_height);
                }
                CaptionPaginationAction::KeepInPlace => {
                    let b_res = cl.bottom_reserve_height();
                    if b_res > ADV_EPS {
                        split_cfg.bottom_caption_reserve_height =
                            split_cfg.bottom_caption_reserve_height.max(b_res);
                    }
                }
            }
            if cl.side == CaptionSide::Top {
                top_cap_first_overhead = cl.top_overhead_height();
                if cl.repeat_on_continuation {
                    top_cap_cont_overhead = cl.top_overhead_height();
                }
            }
        }

        if caption_deferred {
            // Advance starting slot cleanly to the next column/page.
            let next_reg = region_seq.region_at(1);
            region_seq.start_page = next_reg.page_index;
            region_seq.start_column = next_reg.column_index;
            region_seq.first_region_available_height = region_seq.full_region_height;
            region_seq.first_origin_y = region_seq.top_y;
        }

        // Subtract Top caption overhead from region budgets passed to the table splitter.
        let mut effective_regions = region_seq.clone();
        effective_regions.first_region_available_height =
            (effective_regions.first_region_available_height - top_cap_first_overhead).max(0.0);
        effective_regions.full_region_height =
            (effective_regions.full_region_height - top_cap_cont_overhead).max(1.0);

        // 5. Run advanced cross-page & cross-column splitting.
        let split_input = SplitTableInput::from_solved_nested(
            &resolved_nested,
            &input.table_tree.cant_split_rows,
            input.table_tree.header_row_count,
        );
        let split_res = split_table_advanced(&split_input, &effective_regions, &split_cfg);

        if split_res.orphan_header_prevented {
            diagnostics.push(AdvTableDiagnostic::OrphanHeaderPrevented);
        }
        if split_res.header_repeat_suppressed {
            diagnostics.push(AdvTableDiagnostic::HeaderRepeatSuppressed);
        }
        if split_res.forced_overflow_breaks > 0 {
            diagnostics.push(AdvTableDiagnostic::ForcedOverflowBreak {
                count: split_res.forced_overflow_breaks,
            });
        }
        for r in &split_res.redistributions {
            diagnostics.push(AdvTableDiagnostic::RowSpanRedistributed {
                cell_index: r.cell_index,
                added_height: r.added_deficit_height,
            });
        }

        // 6. Assemble unified `Vec<TableSlice>` combining split geometry, captions, nested
        //    placements, and floating exclusion zones.
        let total_slices = split_res.slices.len();
        let spans_all_cols = float_placement
            .as_ref()
            .is_some_and(|fp| fp.spans_all_columns);

        let mut unified_slices = Vec::with_capacity(total_slices);
        for raw_slice in split_res.slices {
            let slot_step = raw_slice.slice_index + usize::from(raw_slice.pushed_to_next_region);
            let reg = region_seq.region_at(slot_step);

            let base_x = if raw_slice.slice_index == 0 {
                if let Some(ref fp) = float_placement {
                    if let Some(ref cl) = caption_layout {
                        cl.table_rect.x
                    } else {
                        fp.table_rect.x
                    }
                } else if let Some(ref cl) = caption_layout {
                    cl.table_rect.x
                } else {
                    reg.origin_x
                }
            } else {
                reg.origin_x
            };

            let slice_top_cap_h = match &caption_layout {
                Some(cl)
                    if cl.side == CaptionSide::Top
                        && (raw_slice.slice_index == 0 || cl.repeat_on_continuation) =>
                {
                    cl.top_overhead_height()
                }
                _ => 0.0,
            };

            let table_rect = RectPx {
                x: base_x,
                y: reg.origin_y + slice_top_cap_h,
                width: resolved_nested.total_width,
                height: raw_slice.total_height,
            };

            let slice_caption = caption_layout.as_ref().and_then(|cl| {
                build_slice_caption(cl, table_rect, raw_slice.slice_index, total_slices)
            });

            let (caption_rect, caption_label, is_continuation_caption) = match slice_caption {
                Some(sc) => (Some(sc.rect), Some(sc.label), sc.is_continuation),
                None => (None, None, false),
            };

            let placement_rect = match caption_rect {
                Some(cr) => rect_union(table_rect, cr),
                None => table_rect,
            };

            let nested_placements =
                collect_slice_nested_placements(&resolved_nested, &raw_slice.cells);

            let exclusion_zones = if raw_slice.slice_index == 0 {
                float_placement
                    .as_ref()
                    .map_or_else(Vec::new, |fp| fp.exclusion_zones.clone())
            } else {
                Vec::new()
            };

            unified_slices.push(TableSlice {
                slice_index: raw_slice.slice_index,
                page_index: raw_slice.page_index,
                column_index: raw_slice.column_index,
                region_kind: raw_slice.region_kind,
                placement_rect,
                table_rect,
                caption_rect,
                caption_label,
                is_continuation_caption,
                row_range: raw_slice.row_range,
                repeated_header_rows: raw_slice.repeated_header_rows,
                header_height: raw_slice.header_height,
                carry_forward_row: raw_slice.carry_forward_row,
                body_height: raw_slice.body_height,
                subtotal_row: raw_slice.subtotal_row,
                continuation_notice_row: raw_slice.continuation_notice_row,
                cells: raw_slice.cells,
                nested_placements,
                exclusion_zones,
                pushed_to_next_page: raw_slice.pushed_to_next_region
                    || (raw_slice.slice_index == 0 && caption_deferred),
                spans_all_columns: spans_all_cols,
            });
        }

        let (total_w, total_h) = match &caption_layout {
            Some(cl) => (cl.combined_rect.width, cl.combined_rect.height),
            None => (resolved_nested.total_width, resolved_nested.total_height),
        };

        let stats = AdvTableStats {
            slice_count: unified_slices.len(),
            total_nested_tables: resolved_nested.total_nested_table_count(),
            max_nesting_depth: resolved_nested.max_depth_reached,
            redistribution_count: split_res.redistributions.len(),
            cache_stats: self.cache.stats(),
        };

        Ok(AdvTableLayoutResult {
            root_id: input.table_tree.id,
            total_width: total_w,
            total_height: total_h,
            resolved_nested,
            caption_layout,
            float_placement,
            newspaper_split,
            slices: unified_slices,
            redistributions: split_res.redistributions,
            diagnostics,
            stats,
        })
    }

    /// Convenience adapter solving a model [`Table`] directly.
    pub fn solve_from_model_table(
        &mut self,
        table: &Table,
        page_context: AdvPageContext,
    ) -> Result<AdvTableLayoutResult, AdvTableError> {
        let tree = nested_node_from_model_table(table, self.config.default_font_size_px, 0);
        let mut split_cfg = self.config.split.clone();
        split_cfg.break_mode = PageBreakMode::from(table.page_break);
        split_cfg.repeat_header = table.repeat_header;

        let mut input = AdvTableInput::new(tree, page_context).with_split_config(split_cfg);
        if !table.treat_as_char {
            let mut fspec = FloatingTableSpec::new(
                TableNodeId::new(u64::from(table.id)),
                hwp_unit_to_px(table.width).max(1.0),
                hwp_unit_to_px(table.height).max(0.0),
            );
            fspec.outer_margin = TableMarginsPx::from_hwp_margins(table.outer_margin);
            fspec.wrap_side = FloatTableWrapSide::from_model(
                table.wrap_mode,
                crate::model::shapes::TextFlowSide::BothSides,
            );
            input = input.with_float(fspec);
        }
        self.solve(&input)
    }

    /// Convenience adapter solving a lossless model [`RichTable`] (including its caption & float attributes).
    pub fn solve_from_rich_table(
        &mut self,
        table: &RichTable,
        page_context: AdvPageContext,
    ) -> Result<AdvTableLayoutResult, AdvTableError> {
        let tree = nested_node_from_rich_table(table, self.config.default_font_size_px, 0);
        let mut split_cfg = self.config.split.clone();
        split_cfg.break_mode = PageBreakMode::from(table.break_mode);
        split_cfg.repeat_header = table.repeat_header;

        let mut input = AdvTableInput::new(tree, page_context).with_split_config(split_cfg);
        if let Some(ref cap) = table.caption {
            input = input.with_caption(TableCaptionInput::from_model_caption(
                cap,
                self.config.default_font_size_px,
            ));
        }
        if !table.common.treat_as_char {
            let mut fspec = FloatingTableSpec::new(
                TableNodeId::new(u64::from(table.id)),
                hwp_unit_to_px(table.common.width).max(1.0),
                hwp_unit_to_px(table.common.height).max(0.0),
            );
            fspec.outer_margin = TableMarginsPx::from_hwp_margins(table.outer_margin);
            fspec.wrap_side =
                FloatTableWrapSide::from_model(table.common.text_wrap, table.common.text_flow);
            fspec.horz_rel_to = table.common.horz_rel_to;
            fspec.vert_rel_to = table.common.vert_rel_to;
            fspec.horz_align = table.common.horz_align;
            fspec.vert_align = table.common.vert_align;
            fspec.horz_offset = hwp_unit_to_px(table.common.horz_offset);
            fspec.vert_offset = hwp_unit_to_px(table.common.vert_offset);
            fspec.allow_overlap = table.common.allow_overlap;
            fspec.z_order = table.common.z_order;
            input = input.with_float(fspec);
        }
        self.solve(&input)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Model Conversion & Slice Nested-Placement Helpers
// ─────────────────────────────────────────────────────────────────────────────

/// Recursively convert a legacy [`Table`] (including embedded nested `Table` controls)
/// into a [`NestedTableNode`] tree.
pub fn nested_node_from_model_table(
    table: &Table,
    font_size_px: f64,
    depth: usize,
) -> NestedTableNode {
    let row_count = (table.row_count as usize).max(table.rows.len());
    let col_count = (table.col_count as usize).max(1);
    let node_id = TableNodeId::new(u64::from(table.id));
    let mut node = NestedTableNode::new(node_id, row_count, col_count);
    node.cell_spacing = hwp_unit_to_px(table.cell_spacing).max(0.0);
    node.outer_margin = TableMarginsPx::from_hwp_margins(table.outer_margin);
    let dw = hwp_unit_to_px(table.width);
    if dw > ADV_EPS {
        node.declared_width = Some(dw);
    }

    let mut cell_index = 0usize;
    let mut contiguous_headers = 0usize;
    let mut scanning_headers = true;

    for (r_idx, row) in table.rows.iter().enumerate() {
        let mut row_all_headers = !row.cells.is_empty();
        for cell in &row.cells {
            if !cell.is_header {
                row_all_headers = false;
            }
            let text = cell.plain_text();
            let mut text_blocks = Vec::new();
            if !text.trim().is_empty() {
                text_blocks.push(CellTextDemand::from_text(&text, font_size_px));
            }
            let mut nested_tables = Vec::new();
            if depth <= MAX_ADV_NESTED_DEPTH {
                for (ord, nt) in cell.nested_tables().enumerate() {
                    let mut child = nested_node_from_model_table(nt, font_size_px, depth + 1);
                    if child.id == node_id || child.id == TableNodeId::ROOT {
                        child.id = node_id.child(cell_index, ord);
                    }
                    nested_tables.push(child);
                }
            }
            let cw = hwp_unit_to_px(cell.width);
            let ch = hwp_unit_to_px(cell.height).max(0.0);
            let numeric_value = parse_plain_numeric(&text);

            node.cells.push(NestedCellSpec {
                cell_index,
                origin_row: cell.row as usize,
                origin_col: cell.col as usize,
                row_span: (cell.row_span as usize).max(1),
                col_span: (cell.col_span as usize).max(1),
                padding: CellPadding::from_hwp_margins(cell.margin),
                declared_width: if cw > ADV_EPS { Some(cw) } else { None },
                declared_height: ch,
                is_header: cell.is_header,
                cant_split: false,
                vertical_align: cell.vertical_align,
                rotation: CellRotation::Deg0,
                text_blocks,
                nested_tables,
                numeric_value,
            });
            cell_index += 1;
        }
        if scanning_headers && row_all_headers && r_idx == contiguous_headers {
            contiguous_headers += 1;
        } else {
            scanning_headers = false;
        }
    }

    node.header_row_count = contiguous_headers;
    node
}

/// Recursively convert a lossless [`RichTable`] into a [`NestedTableNode`] tree.
pub fn nested_node_from_rich_table(
    table: &RichTable,
    font_size_px: f64,
    depth: usize,
) -> NestedTableNode {
    let row_count = (table.row_count as usize).max(table.rows.len());
    let col_count = (table.col_count as usize).max(1);
    let node_id = TableNodeId::new(u64::from(table.id));
    let mut node = NestedTableNode::new(node_id, row_count, col_count);
    node.cell_spacing = hwp_unit_to_px(table.cell_spacing).max(0.0);
    node.outer_margin = TableMarginsPx::from_hwp_margins(table.outer_margin);
    let dw = hwp_unit_to_px(table.common.width);
    if dw > ADV_EPS {
        node.declared_width = Some(dw);
    }

    let mut cell_index = 0usize;
    let mut contiguous_headers = 0usize;
    let mut scanning_headers = true;

    for (r_idx, row) in table.rows.iter().enumerate() {
        let mut row_all_headers = !row.is_empty();
        for rcell in row {
            let cell = &rcell.cell;
            if !cell.is_header {
                row_all_headers = false;
            }
            let text = cell.plain_text();
            let mut text_blocks = Vec::new();
            if !text.trim().is_empty() {
                text_blocks.push(CellTextDemand::from_text(&text, font_size_px));
            }
            let mut nested_tables = Vec::new();
            if depth <= MAX_ADV_NESTED_DEPTH {
                for (ord, nt) in cell.nested_tables().enumerate() {
                    let mut child = nested_node_from_model_table(nt, font_size_px, depth + 1);
                    if child.id == node_id || child.id == TableNodeId::ROOT {
                        child.id = node_id.child(cell_index, ord);
                    }
                    nested_tables.push(child);
                }
            }
            let cw = hwp_unit_to_px(cell.width);
            let ch = hwp_unit_to_px(cell.height).max(0.0);
            let padding = if rcell.apply_inner_margin {
                CellPadding::from_hwp_margins(cell.margin)
            } else {
                CellPadding::ZERO
            };
            let numeric_value = parse_plain_numeric(&text);

            node.cells.push(NestedCellSpec {
                cell_index,
                origin_row: cell.row as usize,
                origin_col: cell.col as usize,
                row_span: (cell.row_span as usize).max(1),
                col_span: (cell.col_span as usize).max(1),
                padding,
                declared_width: if cw > ADV_EPS { Some(cw) } else { None },
                declared_height: ch,
                is_header: cell.is_header,
                cant_split: false,
                vertical_align: cell.vertical_align,
                rotation: rcell.rotation(),
                text_blocks,
                nested_tables,
                numeric_value,
            });
            cell_index += 1;
        }
        if scanning_headers && row_all_headers && r_idx == contiguous_headers {
            contiguous_headers += 1;
        } else {
            scanning_headers = false;
        }
    }

    node.header_row_count = contiguous_headers;
    node
}

fn parse_plain_numeric(text: &str) -> Option<f64> {
    let cleaned: String = text
        .trim()
        .chars()
        .filter(|&c| c != ',' && c != ' ')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    cleaned.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn collect_slice_nested_placements(
    solved: &SolvedNestedTable,
    fragments: &[SplitCellFragment],
) -> Vec<NestedSlicePlacement> {
    let mut out = Vec::new();
    for frag in fragments {
        if frag.is_repeated_header {
            continue;
        }
        if let Some(cell) = solved
            .cells
            .iter()
            .find(|c| c.cell_index == frag.cell_index)
        {
            let dy = frag.local_rect.y - cell.rect.y;
            let dx = frag.local_rect.x - cell.rect.x;
            for np in &cell.nested_placements {
                let shifted = RectPx {
                    x: np.local_rect.x + dx,
                    y: np.local_rect.y + dy,
                    width: np.local_rect.width,
                    height: np.local_rect.height,
                };
                out.push(NestedSlicePlacement {
                    id: np.table.id,
                    depth: np.table.depth,
                    parent_cell_index: np.parent_cell_index,
                    slice_local_rect: shifted,
                    col_count: np.table.col_count,
                    row_count: np.table.row_count,
                });
                // Also include deeper nested descendants relative to this slice.
                for desc in np.table.flatten_nested_placements(shifted.x, shifted.y) {
                    out.push(NestedSlicePlacement {
                        id: desc.id,
                        depth: desc.depth,
                        parent_cell_index: desc.parent_cell_index,
                        slice_local_rect: desc.absolute_rect,
                        col_count: desc.col_count,
                        row_count: desc.row_count,
                    });
                }
            }
        }
    }
    out
}

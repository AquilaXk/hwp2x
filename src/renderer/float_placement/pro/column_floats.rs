//! Multi-column & cross-page float reflow solver (Wave 15).
//!
//! Handles:
//! - Multi-column spanning floats (`SingleColumn`, `SpanRange`, `FullPageWidth`) registered across
//!   every intersected column's [`FloatExclusionField`].
//! - Priority-ordered bottom-of-column deferred float queue ([`DeferredFloatQueue`]).
//! - `KeepWithAnchor` vs `AllowDefer` priority resolution with forward-progress guarantees.
//! - Footnote-area vs bottom-float collision avoidance (both per-column and page-wide footnote
//!   reservations, with configurable separator clearance gap).

use crate::model::shapes::{HorzObjAlign, HorzRelTo, VertObjAlign, VertRelTo};
use crate::renderer::float_placement::anchor::{
    AnchorContext, FloatBox, FloatPlacementRequest, GEOM_EPS, rects_overlap, resolve_float_rect,
};
use crate::renderer::float_placement::exclusion::FloatExclusionField;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Default vertical clearance between bottom-aligned floats and the footnote area (in px).
pub const DEFAULT_FOOTNOTE_GAP_PX: f64 = 6.0;

/// Default upper bound on deferrals before a float is force-placed to guarantee pagination progress.
pub const DEFAULT_MAX_DEFERS: u32 = 4;

/// Geometry and footnote reservation of a single body column on a page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnSpec {
    pub index: usize,
    /// Full column rectangle inside the page margins.
    pub rect: RectPx,
    /// Height reserved at the bottom of this column for column-local footnotes (in px).
    pub footnote_reserved_height: f64,
}

impl ColumnSpec {
    pub const fn new(index: usize, rect: RectPx) -> Self {
        Self {
            index,
            rect,
            footnote_reserved_height: 0.0,
        }
    }

    /// Column rectangle excluding its reserved footnote area at the bottom.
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

    /// Bottom-most Y coordinate available for body text and floats in this column.
    pub fn usable_bottom(&self) -> f64 {
        let u = self.usable_rect();
        u.y + u.height
    }

    /// Rectangle occupied by this column's reserved footnote area.
    pub fn footnote_rect(&self) -> RectPx {
        let fn_h = self
            .footnote_reserved_height
            .clamp(0.0, self.rect.height.max(0.0));
        RectPx {
            x: self.rect.x,
            y: self.rect.y + (self.rect.height - fn_h).max(0.0),
            width: self.rect.width,
            height: fn_h,
        }
    }

    /// Return `true` iff this column has a positive footnote reservation.
    pub fn has_footnotes(&self) -> bool {
        self.footnote_reserved_height > GEOM_EPS
    }
}

/// Multi-column page specification with optional per-column and page-wide footnote bands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiColumnPageSpec {
    pub page_index: usize,
    pub paper_rect: RectPx,
    pub page_rect: RectPx,
    pub columns: Vec<ColumnSpec>,
    pub is_even_page: bool,
    /// Height reserved across the bottom of the entire `page_rect` for page-wide footnotes (in px).
    pub page_footnote_height: f64,
}

impl MultiColumnPageSpec {
    /// Construct an equal-width multi-column page with `col_count >= 1` columns and `gutter_px` spacing.
    pub fn equal_columns(
        page_index: usize,
        paper_rect: RectPx,
        page_rect: RectPx,
        col_count: usize,
        gutter_px: f64,
        is_even_page: bool,
    ) -> Self {
        let n = col_count.max(1);
        let gutter = gutter_px.max(0.0);
        let total_gutter = gutter * ((n - 1) as f64);
        let col_w = ((page_rect.width - total_gutter) / (n as f64)).max(0.0);
        let mut columns = Vec::with_capacity(n);
        for i in 0..n {
            let x = page_rect.x + (i as f64) * (col_w + gutter);
            columns.push(ColumnSpec::new(
                i,
                RectPx {
                    x,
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
            is_even_page,
            page_footnote_height: 0.0,
        }
    }

    /// Reserve `height_px` at the bottom of column `col_idx` for column-local footnotes.
    pub fn set_column_footnote_height(&mut self, col_idx: usize, height_px: f64) {
        if let Some(col) = self.columns.get_mut(col_idx) {
            col.footnote_reserved_height = height_px.max(0.0);
        }
    }

    /// Reserve `height_px` across the bottom of the entire page for page-wide footnotes.
    pub fn set_page_footnote_height(&mut self, height_px: f64) {
        self.page_footnote_height = height_px.max(0.0);
    }

    /// Page-wide usable bottom Y coordinate excluding `page_footnote_height`.
    pub fn page_usable_bottom(&self) -> f64 {
        let fn_h = self
            .page_footnote_height
            .clamp(0.0, self.page_rect.height.max(0.0));
        self.page_rect.y + (self.page_rect.height - fn_h).max(0.0)
    }

    /// Effective usable bottom for column `col_idx` (minimum of column and page footnote limits).
    pub fn effective_column_bottom(&self, col_idx: usize) -> f64 {
        let page_lim = self.page_usable_bottom();
        match self.columns.get(col_idx) {
            Some(col) => col.usable_bottom().min(page_lim),
            None => page_lim,
        }
    }

    /// Return `true` if column `col_idx` is affected by either a column-local or page-wide footnote.
    pub fn column_has_footnotes(&self, col_idx: usize) -> bool {
        if self.page_footnote_height > GEOM_EPS {
            return true;
        }
        self.columns
            .get(col_idx)
            .is_some_and(ColumnSpec::has_footnotes)
    }

    /// Compute the bounding rectangle spanning columns `start_col..(start_col + count)`.
    pub fn span_rect(&self, start_col: usize, count: usize) -> RectPx {
        if self.columns.is_empty() {
            return self.page_rect;
        }
        let s = start_col.min(self.columns.len() - 1);
        let e = s.saturating_add(count.max(1)).min(self.columns.len()) - 1;
        let first = self.columns[s].rect;
        let last = self.columns[e].rect;
        let min_x = first.x.min(last.x);
        let max_x = (first.x + first.width).max(last.x + last.width);
        let min_y = first.y.min(last.y);
        let max_y = (first.y + first.height).max(last.y + last.height);
        RectPx {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        }
    }

    /// Return all column indices whose X interval strictly overlaps `rect`.
    pub fn intersecting_columns(&self, rect: RectPx) -> Vec<usize> {
        let r_left = rect.x;
        let r_right = rect.x + rect.width;
        self.columns
            .iter()
            .filter_map(|col| {
                let c_left = col.rect.x;
                let c_right = col.rect.x + col.rect.width;
                if r_left < c_right - GEOM_EPS && r_right > c_left + GEOM_EPS {
                    Some(col.index)
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Column-spanning policy for a floating object in a multi-column layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColumnSpanPolicy {
    /// Confined to its anchor column (unless `HorzRelTo::Page`/`Paper` crosses into neighbors).
    #[default]
    SingleColumn,
    /// Spans `count` contiguous columns beginning at `start_col` (clamped to page column count).
    SpanRange { start_col: usize, count: usize },
    /// Spans the entire printable page width (all columns on the page).
    FullPageWidth,
}

/// Deferral and priority resolution policy when a float cannot fit in the active column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FloatDeferPolicy {
    /// Float must stay attached to its anchor paragraph/column.
    /// If it overflows while the anchor is below column top, emits [`PlacementOutcome::RequiresAnchorPush`].
    KeepWithAnchor,
    /// Float may detach from its anchor and move into [`DeferredFloatQueue`] for the next column/page.
    /// Higher `priority` values are drained earlier; ties break by ascending `sequence_id` (FIFO).
    AllowDefer { priority: i32 },
    /// Always place on the current column regardless of overflow (e.g. decorative background objects).
    ForceOnColumn,
}

impl Default for FloatDeferPolicy {
    fn default() -> Self {
        Self::AllowDefer { priority: 0 }
    }
}

/// Reason a float was deferred or requested an anchor push.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeferReason {
    /// Float's exclusion box extended past the physical column bottom.
    ColumnBottomOverflow,
    /// Float collided with the reserved column/page footnote area (would otherwise fit in raw column).
    FootnoteCollision,
    /// Collision push-down against earlier floats pushed this float past the usable bottom.
    OverlapPushOverflow,
    /// Bottom-aligned float pushed upward above the footnote zone collided with column top or body floats.
    BottomZoneCrowded,
}

/// Complete placement request for a multi-column float solver.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnFloatRequest {
    pub request: FloatPlacementRequest,
    pub anchor_column: usize,
    pub anchor_para_y: f64,
    pub anchor_line_y: f64,
    pub anchor_char_x: f64,
    pub span_policy: ColumnSpanPolicy,
    pub defer_policy: FloatDeferPolicy,
    /// When `true` (or when `vert_rel_to == Page && vert_align == Bottom`), treat as a bottom-of-column
    /// float that stacks above the footnote area.
    pub prefer_bottom_of_column: bool,
    /// When `true`, prevent overlap with column-local and page-wide footnote reservations.
    pub avoid_footnotes: bool,
    /// Monotonic document-order tie-breaker for priority queue stability.
    pub sequence_id: u64,
}

impl ColumnFloatRequest {
    pub fn new(
        request: FloatPlacementRequest,
        anchor_column: usize,
        anchor_para_y: f64,
        sequence_id: u64,
    ) -> Self {
        let prefer_bottom =
            request.vert_rel_to == VertRelTo::Page && request.vert_align == VertObjAlign::Bottom;
        Self {
            request,
            anchor_column,
            anchor_para_y,
            anchor_line_y: anchor_para_y,
            anchor_char_x: 0.0,
            span_policy: ColumnSpanPolicy::SingleColumn,
            defer_policy: FloatDeferPolicy::default(),
            prefer_bottom_of_column: prefer_bottom,
            avoid_footnotes: true,
            sequence_id,
        }
    }

    pub fn with_span(mut self, span_policy: ColumnSpanPolicy) -> Self {
        self.span_policy = span_policy;
        self
    }

    pub fn with_defer_policy(mut self, defer_policy: FloatDeferPolicy) -> Self {
        self.defer_policy = defer_policy;
        self
    }

    pub fn with_bottom_of_column(mut self, prefer_bottom: bool) -> Self {
        self.prefer_bottom_of_column = prefer_bottom;
        self
    }

    pub fn with_avoid_footnotes(mut self, avoid: bool) -> Self {
        self.avoid_footnotes = avoid;
        self
    }

    fn is_bottom_float(&self) -> bool {
        self.prefer_bottom_of_column
            || (self.request.vert_rel_to == VertRelTo::Page
                && self.request.vert_align == VertObjAlign::Bottom)
    }
}

/// Queued entry inside [`DeferredFloatQueue`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeferredFloatEntry {
    pub request: ColumnFloatRequest,
    pub origin_page: usize,
    pub origin_column: usize,
    pub defer_count: u32,
    pub priority: i32,
    pub reason: DeferReason,
}

impl DeferredFloatEntry {
    /// Deterministic scheduling order: higher `priority` first, then smaller `defer_count`?
    /// Actually older deferred floats with higher priority go first; on equal priority, earlier
    /// document `sequence_id` goes first (strict FIFO within priority bands).
    fn cmp_schedule(&self, other: &Self) -> Ordering {
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| self.request.sequence_id.cmp(&other.request.sequence_id))
    }
}

/// Deterministic priority + FIFO queue for floats deferred past column or page bottoms.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeferredFloatQueue {
    entries: Vec<DeferredFloatEntry>,
}

impl DeferredFloatQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a deferred float and maintain deterministic priority/FIFO order.
    pub fn enqueue(&mut self, entry: DeferredFloatEntry) {
        self.entries.push(entry);
        self.entries.sort_by(DeferredFloatEntry::cmp_schedule);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn peek(&self) -> Option<&DeferredFloatEntry> {
        self.entries.first()
    }

    /// Pop the highest-priority (and earliest FIFO) deferred float.
    pub fn pop_next(&mut self) -> Option<DeferredFloatEntry> {
        if self.entries.is_empty() {
            None
        } else {
            Some(self.entries.remove(0))
        }
    }

    /// View all queued entries in scheduling order.
    pub fn entries(&self) -> &[DeferredFloatEntry] {
        &self.entries
    }

    /// Drain all entries in scheduling order.
    pub fn drain_all(&mut self) -> Vec<DeferredFloatEntry> {
        std::mem::take(&mut self.entries)
    }
}

/// A successfully placed float on a multi-column page.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedColumnFloat {
    pub float_box: FloatBox,
    pub page_index: usize,
    pub primary_column: usize,
    /// All column indices whose exclusion fields contain this float (sorted ascending, deduplicated).
    pub spanned_columns: Vec<usize>,
    /// Upward shift applied to keep a bottom float clear of the footnote area.
    pub pushed_above_footnote_by: f64,
    /// Downward shift applied by the overlap-avoidance solver.
    pub pushed_down_by: f64,
    /// `true` if this float was placed from the deferred queue rather than at its original anchor.
    pub was_deferred: bool,
}

/// Result of attempting to place a single [`ColumnFloatRequest`].
#[derive(Debug, Clone, PartialEq)]
pub enum PlacementOutcome {
    Placed(Box<PlacedColumnFloat>),
    DeferredToNextColumn {
        id: u32,
        reason: DeferReason,
    },
    RequiresAnchorPush {
        id: u32,
        min_required_height: f64,
        reason: DeferReason,
    },
}

impl PlacementOutcome {
    pub fn as_placed(&self) -> Option<&PlacedColumnFloat> {
        match self {
            Self::Placed(p) => Some(p.as_ref()),
            _ => None,
        }
    }
}

/// Multi-column & cross-page float reflow coordinator.
#[derive(Debug, Clone)]
pub struct MultiColumnFloatSolver {
    page: MultiColumnPageSpec,
    column_fields: Vec<FloatExclusionField>,
    placed: Vec<PlacedColumnFloat>,
    deferred: DeferredFloatQueue,
    footnote_gap_px: f64,
    max_defers: u32,
}

impl MultiColumnFloatSolver {
    pub fn new(page: MultiColumnPageSpec) -> Self {
        let col_count = page.columns.len().max(1);
        Self {
            page,
            column_fields: vec![FloatExclusionField::new(); col_count],
            placed: Vec::new(),
            deferred: DeferredFloatQueue::new(),
            footnote_gap_px: DEFAULT_FOOTNOTE_GAP_PX,
            max_defers: DEFAULT_MAX_DEFERS,
        }
    }

    pub fn with_footnote_gap(mut self, gap_px: f64) -> Self {
        self.footnote_gap_px = gap_px.max(0.0);
        self
    }

    pub fn with_max_defers(mut self, max_defers: u32) -> Self {
        self.max_defers = max_defers;
        self
    }

    pub fn page(&self) -> &MultiColumnPageSpec {
        &self.page
    }

    pub fn placed(&self) -> &[PlacedColumnFloat] {
        &self.placed
    }

    pub fn deferred_queue(&self) -> &DeferredFloatQueue {
        &self.deferred
    }

    pub fn deferred_queue_mut(&mut self) -> &mut DeferredFloatQueue {
        &mut self.deferred
    }

    /// Borrow the exclusion field for column `col_idx` (contains both column-local and spanning floats).
    pub fn column_field(&self, col_idx: usize) -> Option<&FloatExclusionField> {
        self.column_fields.get(col_idx)
    }

    /// Query available horizontal text segments inside column `col_idx` for a line `[y, y + line_height]`.
    pub fn available_segments_in_column(
        &self,
        col_idx: usize,
        y: f64,
        line_height: f64,
    ) -> Vec<(f64, f64)> {
        let Some(col) = self.page.columns.get(col_idx) else {
            return Vec::new();
        };
        let Some(field) = self.column_fields.get(col_idx) else {
            return Vec::new();
        };
        field.available_segments(y, line_height, col.rect.x, col.rect.x + col.rect.width)
    }

    /// Place a fresh [`ColumnFloatRequest`] on this page.
    pub fn place_float(&mut self, req: ColumnFloatRequest) -> PlacementOutcome {
        self.place_float_internal(req, 0, false)
    }

    /// Drain queued deferred floats into column `col_idx`, placing as many as fit in priority order.
    /// Any float that still does not fit remains queued for the subsequent column or page.
    pub fn drain_deferred_into_column(&mut self, col_idx: usize) -> Vec<PlacementOutcome> {
        if self.deferred.is_empty() || col_idx >= self.page.columns.len() {
            return Vec::new();
        }
        let col_rect = self.page.columns[col_idx].rect;
        let pending = self.deferred.drain_all();
        let mut outcomes = Vec::with_capacity(pending.len());
        let mut still_deferred = Vec::new();

        for entry in pending {
            let mut retried = entry.request.clone();
            retried.anchor_column = col_idx;
            retried.anchor_para_y = col_rect.y;
            retried.anchor_line_y = col_rect.y;
            retried.anchor_char_x = col_rect.x;
            if let ColumnSpanPolicy::SpanRange { count, .. } = retried.span_policy {
                // Re-anchor span starting at the new column if it fits; otherwise keep page-aligned start.
                if col_idx + count <= self.page.columns.len() {
                    retried.span_policy = ColumnSpanPolicy::SpanRange {
                        start_col: col_idx,
                        count,
                    };
                }
            }
            if !retried.is_bottom_float() {
                retried.request.vert_rel_to = VertRelTo::Page;
                retried.request.vert_align = VertObjAlign::Top;
                retried.request.vert_offset = 0.0;
            }
            let outcome = self.place_float_internal(retried, entry.defer_count, true);
            match outcome {
                PlacementOutcome::Placed(_) => outcomes.push(outcome),
                PlacementOutcome::DeferredToNextColumn { reason, .. } => {
                    // Already re-enqueued inside `place_float_internal`? No: let's handle re-enqueue cleanly
                    // by returning without duplicating. Wait: `place_float_internal` enqueues into `self.deferred`,
                    // so move newly re-enqueued entries aside until loop completes to preserve single pass!
                    outcomes.push(PlacementOutcome::DeferredToNextColumn {
                        id: entry.request.request.id,
                        reason,
                    });
                    if let Some(re) = self.deferred.pop_next() {
                        still_deferred.push(re);
                    }
                }
                PlacementOutcome::RequiresAnchorPush { .. } => outcomes.push(outcome),
            }
        }

        for entry in still_deferred {
            self.deferred.enqueue(entry);
        }

        outcomes
    }

    /// Finish the current page and carry surviving deferred floats over to `next_page`.
    pub fn advance_to_next_page(
        self,
        next_page: MultiColumnPageSpec,
    ) -> (Vec<PlacedColumnFloat>, Self) {
        let mut next = Self::new(next_page)
            .with_footnote_gap(self.footnote_gap_px)
            .with_max_defers(self.max_defers);
        next.deferred = self.deferred;
        (self.placed, next)
    }

    /// Update a column's footnote reservation dynamically (e.g. as footnotes are added to a column)
    /// and report any already-placed floats in that column that now collide with the footnote area.
    pub fn update_column_footnote_and_check_collisions(
        &mut self,
        col_idx: usize,
        new_footnote_height: f64,
    ) -> Vec<u32> {
        self.page
            .set_column_footnote_height(col_idx, new_footnote_height);
        let eff_bottom = self.effective_usable_bottom(&[col_idx], true);
        self.placed
            .iter()
            .filter(|p| {
                p.spanned_columns.contains(&col_idx) && p.float_box.wrap_mode.excludes_text() && {
                    let excl = p.float_box.exclusion_rect();
                    excl.y + excl.height > eff_bottom + GEOM_EPS
                }
            })
            .map(|p| p.float_box.id)
            .collect()
    }

    fn effective_usable_bottom(&self, cols: &[usize], avoid_footnotes: bool) -> f64 {
        let mut raw_bottom = self.page.page_rect.y + self.page.page_rect.height;
        let mut usable = raw_bottom;
        let mut any_footnote = self.page.page_footnote_height > GEOM_EPS;

        for &c in cols {
            if let Some(col) = self.page.columns.get(c) {
                raw_bottom = raw_bottom.min(col.rect.y + col.rect.height);
                usable = usable.min(self.page.effective_column_bottom(c));
                if col.has_footnotes() {
                    any_footnote = true;
                }
            }
        }

        if !avoid_footnotes {
            return raw_bottom;
        }
        if any_footnote {
            (usable - self.footnote_gap_px).max(self.page.page_rect.y)
        } else {
            raw_bottom
        }
    }

    fn raw_column_bottom(&self, cols: &[usize]) -> f64 {
        let mut raw = self.page.page_rect.y + self.page.page_rect.height;
        for &c in cols {
            if let Some(col) = self.page.columns.get(c) {
                raw = raw.min(col.rect.y + col.rect.height);
            }
        }
        raw
    }

    fn place_float_internal(
        &mut self,
        req: ColumnFloatRequest,
        defer_count: u32,
        was_deferred: bool,
    ) -> PlacementOutcome {
        let col_count = self.page.columns.len().max(1);
        let anchor_col = req.anchor_column.min(col_count - 1);

        // 1. Determine target column span box & initial spanned column set.
        let (span_box, target_cols) = match req.span_policy {
            ColumnSpanPolicy::SingleColumn => {
                let rect = self
                    .page
                    .columns
                    .get(anchor_col)
                    .map_or(self.page.page_rect, |c| c.rect);
                (rect, vec![anchor_col])
            }
            ColumnSpanPolicy::SpanRange { start_col, count } => {
                let s = start_col.min(col_count - 1);
                let e = s.saturating_add(count.max(1)).min(col_count);
                let rect = self.page.span_rect(s, e - s);
                (rect, (s..e).collect())
            }
            ColumnSpanPolicy::FullPageWidth => {
                let rect = self.page.page_rect;
                (rect, (0..col_count).collect())
            }
        };

        // 2. Build AnchorContext targeting the spanned column box.
        let para_y = req.anchor_para_y.max(span_box.y);
        let ctx = AnchorContext {
            paper_rect: self.page.paper_rect,
            page_rect: self.page.page_rect,
            column_rect: span_box,
            para_rect: RectPx {
                x: span_box.x,
                y: para_y,
                width: span_box.width,
                height: (span_box.y + span_box.height - para_y).max(0.0),
            },
            char_rect: RectPx {
                x: if req.anchor_char_x > GEOM_EPS {
                    req.anchor_char_x
                } else {
                    span_box.x
                },
                y: req.anchor_line_y.max(span_box.y),
                width: 0.0,
                height: 16.0,
            },
            is_even_page: self.page.is_even_page,
        };

        // Adjust effective request for multi-column spans so horizontal alignment uses span_box.
        let mut eff_req = req.request.clone();
        match req.span_policy {
            ColumnSpanPolicy::SpanRange { .. } => {
                if matches!(eff_req.horz_rel_to, HorzRelTo::Para | HorzRelTo::Char) {
                    eff_req.horz_rel_to = HorzRelTo::Column;
                }
            }
            ColumnSpanPolicy::FullPageWidth => {
                eff_req.horz_rel_to = HorzRelTo::Page;
                if eff_req.width <= GEOM_EPS {
                    eff_req.width = self.page.page_rect.width;
                }
                if eff_req.horz_align == HorzObjAlign::Left && eff_req.horz_offset.abs() <= GEOM_EPS
                {
                    eff_req.horz_align = HorzObjAlign::Center;
                }
            }
            ColumnSpanPolicy::SingleColumn => {}
        }

        // Gather existing floats across all target columns (deduplicated by float id + index).
        let existing_in_span = self.collect_existing_floats(&target_cols);

        // 3. Resolve geometry: handle bottom-of-column floats with upward footnote avoidance separately.
        let mut pushed_above_footnote_by = 0.0;
        let mut pushed_down_by = 0.0;
        let mut bottom_zone_crowded = false;

        let mut float_box = if req.is_bottom_float() {
            // Resolve horizontal & caption layout without collision push-down first.
            let base = resolve_float_rect(&eff_req, &ctx, &[]);
            let mut fb = base.float_box;
            let excl = fb.exclusion_rect();
            let raw_bottom = self.raw_column_bottom(&target_cols);
            let eff_bottom = self.effective_usable_bottom(&target_cols, req.avoid_footnotes);

            // Position exclusion bottom flush with effective usable bottom (above footnotes).
            let target_y_bottom = eff_bottom;
            let raw_align_dy = raw_bottom - (excl.y + excl.height);
            let actual_dy = target_y_bottom - (excl.y + excl.height);
            fb.translate(0.0, actual_dy);
            if raw_bottom - eff_bottom > GEOM_EPS {
                pushed_above_footnote_by = (raw_align_dy - actual_dy).max(0.0);
            }

            // Stack upward above any colliding existing floats when overlap is disallowed.
            if !eff_req.allow_overlap && eff_req.wrap_mode.participates_in_overlap() {
                let max_iters = existing_in_span.len().saturating_add(4);
                for _ in 0..max_iters {
                    let cand_excl = fb.exclusion_rect();
                    let mut min_blocker_top: Option<f64> = None;
                    for other in &existing_in_span {
                        if !other.wrap_mode.participates_in_overlap() {
                            continue;
                        }
                        let other_excl = other.exclusion_rect();
                        if rects_overlap(cand_excl, other_excl) {
                            min_blocker_top = Some(match min_blocker_top {
                                Some(prev) => prev.min(other_excl.y),
                                None => other_excl.y,
                            });
                        }
                    }
                    if let Some(blocker_top) = min_blocker_top {
                        let dy = blocker_top - (cand_excl.y + cand_excl.height);
                        if dy < -GEOM_EPS {
                            fb.translate(0.0, dy);
                            continue;
                        }
                    }
                    break;
                }
            }

            // Check if pushing upward exceeded the top of the column.
            let final_excl = fb.exclusion_rect();
            if final_excl.y < span_box.y - GEOM_EPS {
                bottom_zone_crowded = true;
            }
            fb
        } else {
            let resolved = resolve_float_rect(&eff_req, &ctx, &existing_in_span);
            pushed_down_by = resolved.pushed_down_by;
            resolved.float_box
        };

        // 4. Determine actual columns intersected by the resolved float exclusion rect.
        let mut actual_cols = self.page.intersecting_columns(float_box.exclusion_rect());
        for &c in &target_cols {
            if !actual_cols.contains(&c) {
                actual_cols.push(c);
            }
        }
        actual_cols.sort_unstable();
        actual_cols.dedup();

        // If the float expanded into extra columns not originally in `target_cols`, re-check overlap!
        if actual_cols != target_cols
            && !req.is_bottom_float()
            && !eff_req.allow_overlap
            && eff_req.wrap_mode.participates_in_overlap()
        {
            let expanded_existing = self.collect_existing_floats(&actual_cols);
            let resolved = resolve_float_rect(&eff_req, &ctx, &expanded_existing);
            pushed_down_by = resolved.pushed_down_by;
            float_box = resolved.float_box;
        }

        // 5. Evaluate overflow / footnote collision against all intersected columns.
        let excl = float_box.exclusion_rect();
        let raw_bottom = self.raw_column_bottom(&actual_cols);
        let eff_bottom = self.effective_usable_bottom(&actual_cols, req.avoid_footnotes);

        let overflows_usable = eff_req.flow_with_text
            && eff_req.wrap_mode.excludes_text()
            && (excl.y + excl.height > eff_bottom + GEOM_EPS || bottom_zone_crowded);

        if overflows_usable {
            let reason = if bottom_zone_crowded {
                if raw_bottom - eff_bottom > GEOM_EPS {
                    DeferReason::FootnoteCollision
                } else {
                    DeferReason::BottomZoneCrowded
                }
            } else if excl.y + excl.height <= raw_bottom + GEOM_EPS {
                DeferReason::FootnoteCollision
            } else if pushed_down_by > GEOM_EPS {
                DeferReason::OverlapPushOverflow
            } else {
                DeferReason::ColumnBottomOverflow
            };

            let force_progress = defer_count >= self.max_defers;
            let at_column_top = para_y <= span_box.y + GEOM_EPS && existing_in_span.is_empty();

            match req.defer_policy {
                FloatDeferPolicy::ForceOnColumn => {}
                FloatDeferPolicy::KeepWithAnchor => {
                    if !at_column_top && !force_progress {
                        return PlacementOutcome::RequiresAnchorPush {
                            id: req.request.id,
                            min_required_height: excl.height,
                            reason,
                        };
                    }
                    // At column top on an empty column (or max defers hit): force-place to ensure progress.
                }
                FloatDeferPolicy::AllowDefer { priority } => {
                    if !force_progress {
                        let id = req.request.id;
                        self.deferred.enqueue(DeferredFloatEntry {
                            request: req,
                            origin_page: self.page.page_index,
                            origin_column: anchor_col,
                            defer_count: defer_count.saturating_add(1),
                            priority,
                            reason,
                        });
                        return PlacementOutcome::DeferredToNextColumn { id, reason };
                    }
                }
            }
        }

        // 6. Commit placement across every intersected column's FloatExclusionField.
        for &col_idx in &actual_cols {
            if let Some(field) = self.column_fields.get_mut(col_idx) {
                field.push(float_box.clone());
            }
        }

        let placed = PlacedColumnFloat {
            float_box,
            page_index: self.page.page_index,
            primary_column: actual_cols.first().copied().unwrap_or(anchor_col),
            spanned_columns: actual_cols,
            pushed_above_footnote_by,
            pushed_down_by,
            was_deferred,
        };
        self.placed.push(placed.clone());
        PlacementOutcome::Placed(Box::new(placed))
    }

    fn collect_existing_floats(&self, cols: &[usize]) -> Vec<FloatBox> {
        let mut out = Vec::new();
        for placed in &self.placed {
            if placed.spanned_columns.iter().any(|c| cols.contains(c)) {
                out.push(placed.float_box.clone());
            }
        }
        out
    }
}

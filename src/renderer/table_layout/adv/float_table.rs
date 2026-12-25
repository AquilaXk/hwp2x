//! Floating Table Placement, Multi-Column Spanning & Exclusion-Zone Engine.
//!
//! Handles:
//! - Wrapped body text beside narrow floating tables (`Left`, `Right`, `Both`, `TopAndBottom`, `None`).
//! - Wide tables spanning multiple newspaper columns (`SpanAllColumns`, `SpanRange`,
//!   `AutoSpanWhenWiderThanColumn`) and partitioning newspaper columns into upper/lower zones.
//! - Per-column and page-wide exclusion-zone generation (`TableExclusionZone`) with exact
//!   1D interval subtraction for surviving [`TextWrapLane`]s and `next_clear_y` queries.
//! - Side-by-side floating table collision avoidance: attempts clean horizontal adjacency
//!   for narrow sibling tables before falling back to monotonic vertical push-down.

use crate::model::shapes::{HorzObjAlign, HorzRelTo, TextFlowSide, VertObjAlign, VertRelTo};
use crate::model::table::TextWrapMode;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::ops::Range;

use super::{TableMarginsPx, TableNodeId, rect_bottom, rect_intersects, rect_right};

const FLOAT_EPS: f64 = 1e-6;

/// Default minimum width (px) for a surviving text-wrap lane before collapsing to full-band exclusion.
pub const DEFAULT_MIN_WRAP_LANE_PX: f64 = 36.0;

/// Maximum collision resolution iterations to guarantee termination.
const MAX_COLLISION_ITERS: usize = 64;

/// Which side(s) of a floating table allow wrapped body text to flow alongside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FloatTableWrapSide {
    /// Text wraps strictly to the left of the table (right side blocked).
    Left,
    /// Text wraps strictly to the right of the table (left side blocked).
    Right,
    /// Text wraps on both left and right sides wherever lanes exceed `min_wrap_lane_width`.
    Both,
    /// No side wrapping; body text skips entirely above and below the table.
    #[default]
    TopAndBottom,
    /// Table sits behind or in front of text and generates zero exclusion zones.
    None,
}

impl FloatTableWrapSide {
    /// Convert Hancom [`TextWrapMode`] + [`TextFlowSide`] into a [`FloatTableWrapSide`].
    pub const fn from_model(wrap: TextWrapMode, flow: TextFlowSide) -> Self {
        match wrap {
            TextWrapMode::BehindText | TextWrapMode::InFrontOfText => Self::None,
            TextWrapMode::TopAndBottom => Self::TopAndBottom,
            TextWrapMode::Square | TextWrapMode::Tight | TextWrapMode::Through => match flow {
                TextFlowSide::LeftOnly => Self::Left,
                TextFlowSide::RightOnly => Self::Right,
                TextFlowSide::BothSides | TextFlowSide::LargestOnly => Self::Both,
            },
        }
    }

    /// Returns `true` if this wrap mode excludes body text.
    #[inline]
    pub const fn excludes_text(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Policy controlling how a floating or wide table interacts with multi-column newspaper layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColumnSpanPolicy {
    /// Constrain table to a single newspaper column (`anchor_column`).
    #[default]
    SingleColumn,
    /// Span across every column on the page (classic full-width newspaper table).
    SpanAllColumns,
    /// Span across an explicit inclusive-exclusive column range `[start_col, end_col)`.
    SpanRange { start_col: usize, end_col: usize },
    /// Automatically promote to spanning multiple/all columns when `table_width > column_width`.
    AutoSpanWhenWiderThanColumn,
}

/// Geometry of a single vertical newspaper column band on a page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnBand {
    pub index: usize,
    pub x: f64,
    pub width: f64,
    pub top_y: f64,
    pub height: f64,
}

impl ColumnBand {
    #[inline]
    pub fn right(&self) -> f64 {
        self.x + self.width.max(0.0)
    }

    #[inline]
    pub fn bottom(&self) -> f64 {
        self.top_y + self.height.max(0.0)
    }

    #[inline]
    pub fn as_rect(&self) -> RectPx {
        RectPx {
            x: self.x,
            y: self.top_y,
            width: self.width.max(0.0),
            height: self.height.max(0.0),
        }
    }
}

/// Multi-column page geometry shared by floating table placement and exclusion queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiColumnLayout {
    pub page_rect: RectPx,
    pub columns: Vec<ColumnBand>,
    pub gutter_px: f64,
}

impl MultiColumnLayout {
    /// Create a single-column page layout filling `page_rect`.
    pub fn single_column(page_rect: RectPx) -> Self {
        Self::uniform(page_rect, 1, 0.0)
    }

    /// Create a uniform `col_count`-column newspaper layout inside `page_rect` with `gutter_px`.
    pub fn uniform(page_rect: RectPx, col_count: usize, gutter_px: f64) -> Self {
        let count = col_count.max(1);
        let g = gutter_px.max(0.0);
        let total_gutters = g * (count.saturating_sub(1) as f64);
        let col_w = ((page_rect.width - total_gutters) / (count as f64)).max(1.0);
        let mut columns = Vec::with_capacity(count);
        for i in 0..count {
            columns.push(ColumnBand {
                index: i,
                x: page_rect.x + (i as f64) * (col_w + g),
                width: col_w,
                top_y: page_rect.y,
                height: page_rect.height.max(0.0),
            });
        }
        Self {
            page_rect,
            columns,
            gutter_px: g,
        }
    }

    /// Number of columns on this page (`>= 1`).
    pub fn column_count(&self) -> usize {
        self.columns.len().max(1)
    }

    /// Bounding rectangle covering columns `range.start..range.end`.
    pub fn span_rect(&self, range: Range<usize>) -> RectPx {
        if self.columns.is_empty() {
            return self.page_rect;
        }
        let s = range.start.min(self.columns.len() - 1);
        let e = range.end.max(s + 1).min(self.columns.len());
        let left = self.columns[s].x;
        let right = self.columns[e - 1].right();
        let top = self.columns[s..e]
            .iter()
            .map(|c| c.top_y)
            .fold(f64::INFINITY, f64::min);
        let bottom = self.columns[s..e]
            .iter()
            .map(ColumnBand::bottom)
            .fold(f64::NEG_INFINITY, f64::max);
        RectPx {
            x: left,
            y: if top.is_finite() {
                top
            } else {
                self.page_rect.y
            },
            width: (right - left).max(0.0),
            height: if bottom.is_finite() && top.is_finite() {
                (bottom - top).max(0.0)
            } else {
                self.page_rect.height
            },
        }
    }
}

/// Specification for placing a floating table within a single- or multi-column page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatingTableSpec {
    pub id: TableNodeId,
    pub width: f64,
    pub height: f64,
    pub outer_margin: TableMarginsPx,
    pub wrap_side: FloatTableWrapSide,
    pub column_span: ColumnSpanPolicy,
    pub horz_rel_to: HorzRelTo,
    pub vert_rel_to: VertRelTo,
    pub horz_align: HorzObjAlign,
    pub vert_align: VertObjAlign,
    pub horz_offset: f64,
    pub vert_offset: f64,
    pub anchor_column: usize,
    pub anchor_y: f64,
    pub allow_overlap: bool,
    /// When `true` and colliding with a narrow sibling floating table, try shifting
    /// horizontally side-by-side before pushing vertically down.
    pub prefer_side_by_side: bool,
    /// Minimum horizontal gap inserted between side-by-side floating tables.
    pub side_by_side_gap: f64,
    /// Surviving text lanes narrower than this threshold collapse to full-band exclusion.
    pub min_wrap_lane_width: f64,
    pub z_order: i32,
}

impl FloatingTableSpec {
    /// Construct a default column-anchored floating table specification.
    pub fn new(id: TableNodeId, width: f64, height: f64) -> Self {
        Self {
            id,
            width: width.max(1.0),
            height: height.max(0.0),
            outer_margin: TableMarginsPx::uniform(6.0),
            wrap_side: FloatTableWrapSide::Both,
            column_span: ColumnSpanPolicy::SingleColumn,
            horz_rel_to: HorzRelTo::Column,
            vert_rel_to: VertRelTo::Para,
            horz_align: HorzObjAlign::Left,
            vert_align: VertObjAlign::Top,
            horz_offset: 0.0,
            vert_offset: 0.0,
            anchor_column: 0,
            anchor_y: 0.0,
            allow_overlap: false,
            prefer_side_by_side: true,
            side_by_side_gap: 8.0,
            min_wrap_lane_width: DEFAULT_MIN_WRAP_LANE_PX,
            z_order: 0,
        }
    }
}

/// Exclusion zone generated by a floating table for a specific column (or whole page).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableExclusionZone {
    pub source_id: TableNodeId,
    /// Column index affected (`None` indicates a page-wide spanning exclusion).
    pub column_index: Option<usize>,
    /// Exclusion rectangle including outer margins, clipped to the target column horizontally.
    pub rect: RectPx,
    pub wrap_side: FloatTableWrapSide,
    /// `true` when this zone blocks the entire width of the column across `[rect.y, rect.y + rect.height]`.
    pub blocks_entire_column: bool,
}

/// Side classification of a surviving text-wrap lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaneSide {
    FullColumn,
    LeftOfTable,
    RightOfTable,
    BetweenFloats,
}

/// A horizontal interval `[x_start, x_end]` inside a column where wrapped body text may flow.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TextWrapLane {
    pub column_index: usize,
    pub x_start: f64,
    pub x_end: f64,
    pub side: LaneSide,
}

impl TextWrapLane {
    #[inline]
    pub fn width(&self) -> f64 {
        (self.x_end - self.x_start).max(0.0)
    }
}

/// Record of a collision-avoidance adjustment applied when placing a floating table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CollisionAdjustment {
    ShiftedSideBySide {
        against_id: Option<TableNodeId>,
        dx: f64,
    },
    PushedDown {
        against_id: Option<TableNodeId>,
        dy: f64,
    },
    DeferredToNextPage,
}

/// Result of partitioning newspaper columns above and below a multi-column spanning table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewspaperColumnSplit {
    pub span_top_y: f64,
    pub span_bottom_y: f64,
    /// Per-column flow rectangles situated cleanly above the spanning table.
    pub upper_columns: Vec<RectPx>,
    /// Per-column flow rectangles resuming cleanly below the spanning table.
    pub lower_columns: Vec<RectPx>,
}

/// Fully placed floating table with resolved geometry, column spans, and exclusion zones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedFloatingTable {
    pub id: TableNodeId,
    /// Content box of the table (excluding `outer_margin`).
    pub table_rect: RectPx,
    /// Expanded exclusion box (including `outer_margin`).
    pub outer_rect: RectPx,
    pub spanned_columns: Range<usize>,
    pub spans_all_columns: bool,
    pub wrap_side: FloatTableWrapSide,
    pub exclusion_zones: Vec<TableExclusionZone>,
    pub collision_adjustments: Vec<CollisionAdjustment>,
    pub overflows_page: bool,
    pub z_order: i32,
}

/// External non-table floating obstacle (e.g., an adjacent picture or shape float).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExternalFloatObstacle {
    pub rect: RectPx,
    pub wrap_side: FloatTableWrapSide,
    pub allow_overlap: bool,
}

/// Stateful page-level floating table coordinator tracking placed tables and external floats.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FloatTableTracker {
    placed_tables: Vec<PlacedFloatingTable>,
    external_obstacles: Vec<ExternalFloatObstacle>,
}

impl FloatTableTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register an external adjacent float (image/shape) that tables and text must respect.
    pub fn add_external_obstacle(&mut self, obstacle: ExternalFloatObstacle) {
        self.external_obstacles.push(obstacle);
    }

    /// Reset all tracked tables and external floats (e.g., at page boundary).
    pub fn clear(&mut self) {
        self.placed_tables.clear();
        self.external_obstacles.clear();
    }

    /// All floating tables placed on the current page.
    pub fn placed_tables(&self) -> &[PlacedFloatingTable] {
        &self.placed_tables
    }

    /// Place a floating table onto `layout`, resolving multi-column spans, side-by-side
    /// collision avoidance, vertical push-down fallback, and per-column exclusion zones.
    pub fn place_floating_table(
        &mut self,
        spec: &FloatingTableSpec,
        layout: &MultiColumnLayout,
    ) -> PlacedFloatingTable {
        let col_count = layout.column_count();
        let spanned_columns = resolve_column_span(spec, layout);
        let spans_all_columns = spanned_columns.start == 0 && spanned_columns.end >= col_count;
        let ref_rect = resolve_reference_rect(spec, layout, spanned_columns.clone());

        let m = spec.outer_margin;
        let outer_w = spec.width.max(0.0) + m.horiz();
        let outer_h = spec.height.max(0.0) + m.vert();

        // Compute initial horizontal X within `ref_rect`.
        let mut outer_x = match spec.horz_align {
            HorzObjAlign::Left | HorzObjAlign::Inside => ref_rect.x + spec.horz_offset,
            HorzObjAlign::Center => {
                ref_rect.x + (ref_rect.width - outer_w) * 0.5 + spec.horz_offset
            }
            HorzObjAlign::Right | HorzObjAlign::Outside => {
                rect_right(ref_rect) - outer_w + spec.horz_offset
            }
        };

        // Clamp horizontally inside `ref_rect`.
        let max_x = (rect_right(ref_rect) - outer_w).max(ref_rect.x);
        outer_x = outer_x.clamp(ref_rect.x, max_x);

        // Compute initial vertical Y within `ref_rect`.
        let mut outer_y = match spec.vert_rel_to {
            VertRelTo::Para | VertRelTo::Line => spec.anchor_y + spec.vert_offset,
            VertRelTo::Page | VertRelTo::Paper => match spec.vert_align {
                VertObjAlign::Top | VertObjAlign::Inside => ref_rect.y + spec.vert_offset,
                VertObjAlign::Center => {
                    ref_rect.y + (ref_rect.height - outer_h) * 0.5 + spec.vert_offset
                }
                VertObjAlign::Bottom | VertObjAlign::Outside => {
                    rect_bottom(ref_rect) - outer_h + spec.vert_offset
                }
            },
        };
        if outer_y < layout.page_rect.y {
            outer_y = layout.page_rect.y;
        }

        let mut candidate = RectPx {
            x: outer_x,
            y: outer_y,
            width: outer_w,
            height: outer_h,
        };

        let mut adjustments = Vec::new();

        // Collision avoidance against existing placed tables & external obstacles.
        if !spec.allow_overlap && spec.wrap_side.excludes_text() {
            let obstacles = self.collect_collision_obstacles();
            for _ in 0..MAX_COLLISION_ITERS {
                let Some((colliding_id, colliding_rect)) =
                    find_first_collision(candidate, &obstacles)
                else {
                    break;
                };

                // Try side-by-side horizontal placement first if enabled and room exists in `ref_rect`.
                let mut shifted_horizontally = false;
                if spec.prefer_side_by_side && !(spans_all_columns && col_count > 1) {
                    let gap = spec.side_by_side_gap.max(0.0);
                    // Candidate 1: to the right of the colliding float.
                    let right_try = RectPx {
                        x: rect_right(colliding_rect) + gap,
                        y: candidate.y,
                        width: candidate.width,
                        height: candidate.height,
                    };
                    if rect_right(right_try) <= rect_right(ref_rect) + FLOAT_EPS
                        && find_first_collision(right_try, &obstacles).is_none()
                    {
                        let dx = right_try.x - candidate.x;
                        candidate = right_try;
                        adjustments.push(CollisionAdjustment::ShiftedSideBySide {
                            against_id: colliding_id,
                            dx,
                        });
                        shifted_horizontally = true;
                    } else {
                        // Candidate 2: to the left of the colliding float.
                        let left_x = colliding_rect.x - gap - candidate.width;
                        let left_try = RectPx {
                            x: left_x,
                            y: candidate.y,
                            width: candidate.width,
                            height: candidate.height,
                        };
                        if left_try.x >= ref_rect.x - FLOAT_EPS
                            && find_first_collision(left_try, &obstacles).is_none()
                        {
                            let dx = left_try.x - candidate.x;
                            candidate = left_try;
                            adjustments.push(CollisionAdjustment::ShiftedSideBySide {
                                against_id: colliding_id,
                                dx,
                            });
                            shifted_horizontally = true;
                        }
                    }
                }

                if !shifted_horizontally {
                    // Push vertically below the colliding obstacle.
                    let target_y = rect_bottom(colliding_rect) + 0.5;
                    let dy = (target_y - candidate.y).max(1.0);
                    candidate.y += dy;
                    adjustments.push(CollisionAdjustment::PushedDown {
                        against_id: colliding_id,
                        dy,
                    });
                }
            }
        }

        let overflows_page = rect_bottom(candidate) > rect_bottom(layout.page_rect) + FLOAT_EPS;
        if overflows_page {
            adjustments.push(CollisionAdjustment::DeferredToNextPage);
        }

        let table_rect = RectPx {
            x: candidate.x + m.left,
            y: candidate.y + m.top,
            width: spec.width.max(0.0),
            height: spec.height.max(0.0),
        };

        let exclusion_zones = build_exclusion_zones(
            spec.id,
            candidate,
            spec.wrap_side,
            spec.min_wrap_lane_width.max(0.0),
            spans_all_columns,
            layout,
        );

        let placed = PlacedFloatingTable {
            id: spec.id,
            table_rect,
            outer_rect: candidate,
            spanned_columns,
            spans_all_columns,
            wrap_side: spec.wrap_side,
            exclusion_zones,
            collision_adjustments: adjustments,
            overflows_page,
            z_order: spec.z_order,
        };

        if !overflows_page {
            self.placed_tables.push(placed.clone());
        }
        placed
    }

    /// Compute surviving horizontal text lanes in `column_index` across vertical line band
    /// `[y_top, y_top + line_height]` after subtracting all active floating tables and obstacles.
    pub fn available_text_lanes(
        &self,
        layout: &MultiColumnLayout,
        column_index: usize,
        y_top: f64,
        line_height: f64,
        min_lane_width: f64,
    ) -> Vec<TextWrapLane> {
        let Some(col) = layout.columns.get(column_index) else {
            return Vec::new();
        };
        let band_bottom = y_top + line_height.max(0.0);
        let col_left = col.x;
        let col_right = col.right();
        let mut intervals = vec![(col_left, col_right)];

        // Subtract all exclusion zones affecting this column and vertical band.
        for placed in &self.placed_tables {
            for zone in &placed.exclusion_zones {
                let affects_col =
                    zone.column_index.is_none() || zone.column_index == Some(column_index);
                if !affects_col {
                    continue;
                }
                if !vertical_overlap(y_top, band_bottom, zone.rect.y, rect_bottom(zone.rect)) {
                    continue;
                }
                let blocked = effective_blocked_x_range(zone, col_left, col_right);
                intervals = subtract_1d_interval(&intervals, blocked.0, blocked.1);
                if intervals.is_empty() {
                    return Vec::new();
                }
            }
        }

        // Subtract external float obstacles as well.
        for obs in &self.external_obstacles {
            if !obs.wrap_side.excludes_text() {
                continue;
            }
            if !vertical_overlap(y_top, band_bottom, obs.rect.y, rect_bottom(obs.rect)) {
                continue;
            }
            let zone = TableExclusionZone {
                source_id: TableNodeId::ROOT,
                column_index: Some(column_index),
                rect: obs.rect,
                wrap_side: obs.wrap_side,
                blocks_entire_column: obs.wrap_side == FloatTableWrapSide::TopAndBottom,
            };
            let blocked = effective_blocked_x_range(&zone, col_left, col_right);
            intervals = subtract_1d_interval(&intervals, blocked.0, blocked.1);
            if intervals.is_empty() {
                return Vec::new();
            }
        }

        let min_w = min_lane_width.max(0.0);
        intervals
            .into_iter()
            .filter(|&(a, b)| (b - a) >= min_w - FLOAT_EPS)
            .map(|(a, b)| {
                let touches_left = (a - col_left).abs() <= FLOAT_EPS;
                let touches_right = (b - col_right).abs() <= FLOAT_EPS;
                let side = match (touches_left, touches_right) {
                    (true, true) => LaneSide::FullColumn,
                    (true, false) => LaneSide::LeftOfTable,
                    (false, true) => LaneSide::RightOfTable,
                    (false, false) => LaneSide::BetweenFloats,
                };
                TextWrapLane {
                    column_index,
                    x_start: a,
                    x_end: b,
                    side,
                }
            })
            .collect()
    }

    /// Find the earliest `y >= from_y` where a text line of `line_height` has at least one
    /// surviving lane of width `>= min_lane_width` in `column_index`.
    pub fn next_clear_y(
        &self,
        layout: &MultiColumnLayout,
        column_index: usize,
        from_y: f64,
        line_height: f64,
        min_lane_width: f64,
    ) -> f64 {
        let mut cursor = from_y;
        let lh = line_height.max(1.0);
        for _ in 0..MAX_COLLISION_ITERS {
            let lanes = self.available_text_lanes(layout, column_index, cursor, lh, min_lane_width);
            if !lanes.is_empty() {
                return cursor;
            }
            // Advance cursor to the smallest bottom edge strictly above `cursor` among blocking zones.
            let mut next_y = f64::INFINITY;
            for placed in &self.placed_tables {
                for z in &placed.exclusion_zones {
                    let affects = z.column_index.is_none() || z.column_index == Some(column_index);
                    if affects
                        && vertical_overlap(cursor, cursor + lh, z.rect.y, rect_bottom(z.rect))
                    {
                        let zb = rect_bottom(z.rect);
                        if zb > cursor + FLOAT_EPS && zb < next_y {
                            next_y = zb;
                        }
                    }
                }
            }
            for obs in &self.external_obstacles {
                if obs.wrap_side.excludes_text()
                    && vertical_overlap(cursor, cursor + lh, obs.rect.y, rect_bottom(obs.rect))
                {
                    let ob = rect_bottom(obs.rect);
                    if ob > cursor + FLOAT_EPS && ob < next_y {
                        next_y = ob;
                    }
                }
            }
            if !next_y.is_finite() {
                return cursor + lh;
            }
            cursor = next_y;
        }
        cursor
    }

    /// Partition newspaper columns cleanly into upper and lower regions around a multi-column
    /// spanning table (`SpanAllColumns` or `SpanRange`).
    pub fn partition_newspaper_columns_around_span(
        layout: &MultiColumnLayout,
        spanned: &PlacedFloatingTable,
    ) -> NewspaperColumnSplit {
        let span_top_y = spanned.outer_rect.y;
        let span_bottom_y = rect_bottom(spanned.outer_rect);
        let mut upper = Vec::with_capacity(layout.columns.len());
        let mut lower = Vec::with_capacity(layout.columns.len());

        for col in &layout.columns {
            let in_span = col.index >= spanned.spanned_columns.start
                && col.index < spanned.spanned_columns.end;
            if !in_span {
                upper.push(col.as_rect());
                continue;
            }
            let upper_h = (span_top_y - col.top_y).max(0.0);
            if upper_h > FLOAT_EPS {
                upper.push(RectPx {
                    x: col.x,
                    y: col.top_y,
                    width: col.width,
                    height: upper_h,
                });
            }
            let lower_y = span_bottom_y.max(col.top_y);
            let lower_h = (col.bottom() - lower_y).max(0.0);
            if lower_h > FLOAT_EPS {
                lower.push(RectPx {
                    x: col.x,
                    y: lower_y,
                    width: col.width,
                    height: lower_h,
                });
            }
        }

        NewspaperColumnSplit {
            span_top_y,
            span_bottom_y,
            upper_columns: upper,
            lower_columns: lower,
        }
    }

    fn collect_collision_obstacles(&self) -> Vec<(Option<TableNodeId>, RectPx)> {
        let mut out = Vec::with_capacity(self.placed_tables.len() + self.external_obstacles.len());
        for pt in &self.placed_tables {
            if pt.wrap_side.excludes_text() {
                out.push((Some(pt.id), pt.outer_rect));
            }
        }
        for obs in &self.external_obstacles {
            if !obs.allow_overlap && obs.wrap_side.excludes_text() {
                out.push((None, obs.rect));
            }
        }
        out
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Pure Geometry & Interval-Subtraction Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn resolve_column_span(spec: &FloatingTableSpec, layout: &MultiColumnLayout) -> Range<usize> {
    let n = layout.column_count();
    let anchor = spec.anchor_column.min(n - 1);
    match spec.column_span {
        ColumnSpanPolicy::SingleColumn => anchor..(anchor + 1),
        ColumnSpanPolicy::SpanAllColumns => 0..n,
        ColumnSpanPolicy::SpanRange { start_col, end_col } => {
            let s = start_col.min(n - 1);
            let e = end_col.max(s + 1).min(n);
            s..e
        }
        ColumnSpanPolicy::AutoSpanWhenWiderThanColumn => {
            let needed_w = spec.width + spec.outer_margin.horiz();
            let col_w = layout
                .columns
                .get(anchor)
                .map_or(layout.page_rect.width, |c| c.width);
            if needed_w <= col_w + FLOAT_EPS {
                anchor..(anchor + 1)
            } else {
                // Expand column span starting at `anchor` (or from col 0 if wider than remaining cols).
                let mut end = anchor + 1;
                while end < n {
                    let span_w = layout.span_rect(anchor..end).width;
                    if span_w + FLOAT_EPS >= needed_w {
                        return anchor..end;
                    }
                    end += 1;
                }
                if layout.span_rect(anchor..n).width + FLOAT_EPS >= needed_w {
                    anchor..n
                } else {
                    0..n
                }
            }
        }
    }
}

fn resolve_reference_rect(
    spec: &FloatingTableSpec,
    layout: &MultiColumnLayout,
    spanned: Range<usize>,
) -> RectPx {
    match spec.horz_rel_to {
        HorzRelTo::Page | HorzRelTo::Paper => layout.page_rect,
        HorzRelTo::Column | HorzRelTo::Para | HorzRelTo::Char => layout.span_rect(spanned),
    }
}

fn find_first_collision(
    candidate: RectPx,
    obstacles: &[(Option<TableNodeId>, RectPx)],
) -> Option<(Option<TableNodeId>, RectPx)> {
    for &(id, rect) in obstacles {
        if rect_intersects(candidate, rect, FLOAT_EPS) {
            return Some((id, rect));
        }
    }
    None
}

fn build_exclusion_zones(
    source_id: TableNodeId,
    outer_rect: RectPx,
    wrap_side: FloatTableWrapSide,
    min_wrap_lane_width: f64,
    spans_all_columns: bool,
    layout: &MultiColumnLayout,
) -> Vec<TableExclusionZone> {
    if !wrap_side.excludes_text() {
        return Vec::new();
    }

    let mut zones = Vec::new();
    if spans_all_columns && layout.columns.len() > 1 {
        // Emit one page-wide spanning exclusion zone plus per-column clipped zones.
        zones.push(TableExclusionZone {
            source_id,
            column_index: None,
            rect: outer_rect,
            wrap_side: FloatTableWrapSide::TopAndBottom,
            blocks_entire_column: true,
        });
        return zones;
    }

    for col in &layout.columns {
        let clip_left = outer_rect.x.max(col.x);
        let clip_right = rect_right(outer_rect).min(col.right());
        if clip_right <= clip_left + FLOAT_EPS {
            continue;
        }
        let clipped = RectPx {
            x: clip_left,
            y: outer_rect.y,
            width: clip_right - clip_left,
            height: outer_rect.height,
        };
        let left_rem = (clip_left - col.x).max(0.0);
        let right_rem = (col.right() - clip_right).max(0.0);
        let blocks_entire_column = match wrap_side {
            FloatTableWrapSide::TopAndBottom => true,
            FloatTableWrapSide::Left => left_rem < min_wrap_lane_width - FLOAT_EPS,
            FloatTableWrapSide::Right => right_rem < min_wrap_lane_width - FLOAT_EPS,
            FloatTableWrapSide::Both => {
                left_rem < min_wrap_lane_width - FLOAT_EPS
                    && right_rem < min_wrap_lane_width - FLOAT_EPS
            }
            FloatTableWrapSide::None => false,
        };
        zones.push(TableExclusionZone {
            source_id,
            column_index: Some(col.index),
            rect: clipped,
            wrap_side,
            blocks_entire_column,
        });
    }
    zones
}

fn effective_blocked_x_range(
    zone: &TableExclusionZone,
    col_left: f64,
    col_right: f64,
) -> (f64, f64) {
    if zone.blocks_entire_column {
        return (col_left, col_right);
    }
    let zl = zone.rect.x.clamp(col_left, col_right);
    let zr = rect_right(zone.rect).clamp(col_left, col_right);
    match zone.wrap_side {
        FloatTableWrapSide::TopAndBottom => (col_left, col_right),
        // Text allowed on LEFT only => block from zone left all the way to column right.
        FloatTableWrapSide::Left => (zl, col_right),
        // Text allowed on RIGHT only => block from column left all the way to zone right.
        FloatTableWrapSide::Right => (col_left, zr),
        // Text allowed on BOTH sides => block only the table box `[zl, zr]`.
        FloatTableWrapSide::Both => (zl, zr),
        FloatTableWrapSide::None => (col_left, col_left),
    }
}

fn vertical_overlap(a0: f64, a1: f64, b0: f64, b1: f64) -> bool {
    a0 < b1 - FLOAT_EPS && b0 < a1 - FLOAT_EPS
}

/// Exact 1D interval subtraction: removes `[cut_l, cut_r]` from a sorted list of intervals.
pub fn subtract_1d_interval(intervals: &[(f64, f64)], cut_l: f64, cut_r: f64) -> Vec<(f64, f64)> {
    if cut_r <= cut_l + FLOAT_EPS {
        return intervals.to_vec();
    }
    let mut out = Vec::with_capacity(intervals.len() + 1);
    for &(a, b) in intervals {
        if cut_r <= a + FLOAT_EPS || cut_l >= b - FLOAT_EPS {
            out.push((a, b));
        } else {
            if cut_l > a + FLOAT_EPS {
                out.push((a, cut_l));
            }
            if cut_r < b - FLOAT_EPS {
                out.push((cut_r, b));
            }
        }
    }
    out
}

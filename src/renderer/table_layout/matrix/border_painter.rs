//! Zero-allocation Structure-of-Arrays (SoA) border draw-call batcher coalescing
//! contiguous collinear equal-style horizontal & vertical cell borders across 1,000+ row
//! institutional tables into minimal Paint IR v2 [`PaintCommand`] strokes.
//!
//! On a typical `1,000 × 10` financial table:
//! - Naive per-cell/elementary emission produces `1,001 × 10 + 1,000 × 11 = 21,010` strokes.
//! - Collinear SoA batching coalesces them into `1,001` horizontal + `11` vertical = `1,012`
//!   strokes (**> 20× reduction**), drastically shrinking SVG DOM nodes & PDF content streams.
//! - Reusing [`SoaBorderBatcher`] across pages/tables performs **zero heap allocations** after
//!   initial buffer warm-up.

use crate::model::fills::{BorderLineStyle as ModelBorderStyle, RichBorderEdge, RichBorderFill};
use crate::paint::commands::{
    BorderLineStyle as PaintBorderStyle, PaintColor, PaintCommand, StrokeStyle,
};
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::renderer::table_layout::borders::{
    flip_asymmetric_style, model_style_to_paint_style, resolve_shared_edge, stroke_plan_to_commands,
};
use crate::renderer::table_layout::sizing::PositionedTable;
use serde::{Deserialize, Serialize};

const BORDER_EPS: f64 = 1e-6;
const ORIENT_VERTICAL: u8 = 0;
const ORIENT_HORIZONTAL: u8 = 1;
const ORIENT_OTHER: u8 = 2;

/// Compact `Copy` four-edge border bundle for zero-allocation cell-edge resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellBorderEdges {
    pub left: RichBorderEdge,
    pub right: RichBorderEdge,
    pub top: RichBorderEdge,
    pub bottom: RichBorderEdge,
}

impl CellBorderEdges {
    /// Construct uniform 4-sided borders from a single [`RichBorderEdge`].
    pub const fn uniform(edge: RichBorderEdge) -> Self {
        Self {
            left: edge,
            right: edge,
            top: edge,
            bottom: edge,
        }
    }
}

impl From<&RichBorderFill> for CellBorderEdges {
    fn from(bf: &RichBorderFill) -> Self {
        Self {
            left: bf.left,
            right: bf.right,
            top: bf.top,
            bottom: bf.bottom,
        }
    }
}

/// Compact equality key identifying two border runs eligible for collinear coalescing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BorderStyleKey {
    pub paint_style: PaintBorderStyle,
    /// Raw HWP unit thickness (exact integer key avoids floating-point equality drift).
    pub width_hwp_raw: i32,
    pub color: PaintColor,
}

impl BorderStyleKey {
    /// Resolve a visible [`RichBorderEdge`] into `(BorderStyleKey, width_px)`.
    /// Returns `None` for invisible (`None` or zero-width) edges.
    #[inline]
    pub fn from_edge(edge: RichBorderEdge, flip_asymmetric: bool) -> Option<(Self, f64)> {
        if edge.style == ModelBorderStyle::None || edge.width.raw() <= 0 {
            return None;
        }
        let width_px = hwp_unit_to_px(edge.width).max(0.0);
        if width_px <= BORDER_EPS {
            return None;
        }
        let mut paint_style = model_style_to_paint_style(edge.style);
        if flip_asymmetric {
            paint_style = flip_asymmetric_style(paint_style);
        }
        let key = Self {
            paint_style,
            width_hwp_raw: edge.width.raw(),
            color: PaintColor::from(edge.color),
        };
        Some((key, width_px))
    }
}

/// Configuration for [`SoaBorderBatcher::emit_paint_commands_into`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BorderBatchConfig {
    /// Extend coalesced horizontal/vertical endpoints by `width_px * 0.5` so corners join
    /// cleanly without hairline notches (default `true`).
    pub miter_extend_endpoints: bool,
    /// Coordinate tolerance (px) for merging collinear touching segments in [`SoaBorderBatcher::coalesce_in_place`].
    pub coord_tolerance_px: f64,
}

impl Default for BorderBatchConfig {
    fn default() -> Self {
        Self {
            miter_extend_endpoints: true,
            coord_tolerance_px: 1e-4,
        }
    }
}

/// Telemetry summarizing draw-call reduction achieved by [`SoaBorderBatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BorderBatchStats {
    /// Number of visible elementary cell edges before collinear coalescing.
    pub raw_elementary_edges: usize,
    /// Number of coalesced horizontal runs emitted.
    pub coalesced_horizontal_runs: usize,
    /// Number of coalesced vertical runs emitted.
    pub coalesced_vertical_runs: usize,
    /// Total coalesced runs (`horizontal + vertical + other`).
    pub coalesced_total_runs: usize,
    /// Total Paint IR v2 [`PaintCommand`]s emitted (`>= coalesced_total_runs` for multi-strand styles).
    pub emitted_paint_commands: usize,
}

impl BorderBatchStats {
    /// Draw-call reduction factor (`raw_elementary_edges / coalesced_total_runs`).
    pub fn reduction_ratio(&self) -> f64 {
        if self.coalesced_total_runs == 0 {
            return 1.0;
        }
        (self.raw_elementary_edges as f64) / (self.coalesced_total_runs as f64)
    }
}

/// Cache-line-aligned (`64`-byte) Structure-of-Arrays (SoA) border draw-call batcher.
///
/// All parallel coordinate/style arrays and internal cell-edge scratch buffers are retained across
/// [`Self::clear`] calls so batching subsequent tables or pages allocates zero heap memory.
#[repr(C, align(64))]
#[derive(Debug, Clone, Default)]
pub struct SoaBorderBatcher {
    x1: Vec<f64>,
    y1: Vec<f64>,
    x2: Vec<f64>,
    y2: Vec<f64>,
    width_px: Vec<f64>,
    style_keys: Vec<BorderStyleKey>,
    orientation: Vec<u8>,
    // Reusable scratch SoA cell-edge buffers (Copy elements, zero heap allocs on reuse).
    scratch_left: Vec<RichBorderEdge>,
    scratch_right: Vec<RichBorderEdge>,
    scratch_top: Vec<RichBorderEdge>,
    scratch_bottom: Vec<RichBorderEdge>,
    // Reusable sort index buffer for arbitrary `coalesce_in_place`.
    scratch_order: Vec<usize>,
    raw_elementary_edges: usize,
    horizontal_runs: usize,
    vertical_runs: usize,
}

impl SoaBorderBatcher {
    /// Create an empty [`SoaBorderBatcher`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-allocate all SoA buffers up front for zero-allocation steady-state batching.
    pub fn with_capacity(run_capacity: usize, cell_capacity: usize) -> Self {
        Self {
            x1: Vec::with_capacity(run_capacity),
            y1: Vec::with_capacity(run_capacity),
            x2: Vec::with_capacity(run_capacity),
            y2: Vec::with_capacity(run_capacity),
            width_px: Vec::with_capacity(run_capacity),
            style_keys: Vec::with_capacity(run_capacity),
            orientation: Vec::with_capacity(run_capacity),
            scratch_left: Vec::with_capacity(cell_capacity),
            scratch_right: Vec::with_capacity(cell_capacity),
            scratch_top: Vec::with_capacity(cell_capacity),
            scratch_bottom: Vec::with_capacity(cell_capacity),
            scratch_order: Vec::with_capacity(run_capacity),
            raw_elementary_edges: 0,
            horizontal_runs: 0,
            vertical_runs: 0,
        }
    }

    /// Clear all stored border runs while retaining every allocated buffer capacity.
    pub fn clear(&mut self) {
        self.x1.clear();
        self.y1.clear();
        self.x2.clear();
        self.y2.clear();
        self.width_px.clear();
        self.style_keys.clear();
        self.orientation.clear();
        self.scratch_left.clear();
        self.scratch_right.clear();
        self.scratch_top.clear();
        self.scratch_bottom.clear();
        self.scratch_order.clear();
        self.raw_elementary_edges = 0;
        self.horizontal_runs = 0;
        self.vertical_runs = 0;
    }

    /// Number of currently stored border runs.
    #[inline]
    pub fn len(&self) -> usize {
        self.style_keys.len()
    }

    /// Return `true` when zero border runs are stored.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.style_keys.is_empty()
    }

    /// Allocated run capacity of the primary SoA arrays (useful for verifying zero-alloc reuse).
    #[inline]
    pub fn run_capacity(&self) -> usize {
        self.style_keys.capacity()
    }

    /// Allocated scratch cell capacity (useful for verifying zero-alloc reuse).
    #[inline]
    pub fn cell_scratch_capacity(&self) -> usize {
        self.scratch_left.capacity()
    }

    /// Read-only slice access to SoA start-X coordinates.
    pub fn x1_slice(&self) -> &[f64] {
        &self.x1
    }

    /// Read-only slice access to SoA start-Y coordinates.
    pub fn y1_slice(&self) -> &[f64] {
        &self.y1
    }

    /// Read-only slice access to SoA end-X coordinates.
    pub fn x2_slice(&self) -> &[f64] {
        &self.x2
    }

    /// Read-only slice access to SoA end-Y coordinates.
    pub fn y2_slice(&self) -> &[f64] {
        &self.y2
    }

    /// Read-only slice access to SoA resolved style keys.
    pub fn style_keys_slice(&self) -> &[BorderStyleKey] {
        &self.style_keys
    }

    /// Push a single arbitrary border segment into the SoA arrays (for manual or fragment-level
    /// batching followed by [`Self::coalesce_in_place`]).
    #[inline]
    pub fn push_segment(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        edge: RichBorderEdge,
        flip_asymmetric: bool,
    ) {
        let Some((key, width_px)) = BorderStyleKey::from_edge(edge, flip_asymmetric) else {
            return;
        };
        let orient = if (y1 - y2).abs() <= BORDER_EPS {
            self.horizontal_runs += 1;
            ORIENT_HORIZONTAL
        } else if (x1 - x2).abs() <= BORDER_EPS {
            self.vertical_runs += 1;
            ORIENT_VERTICAL
        } else {
            ORIENT_OTHER
        };
        let (ax1, ay1, ax2, ay2) = match orient {
            ORIENT_HORIZONTAL if x1 > x2 => (x2, y2, x1, y1),
            ORIENT_VERTICAL if y1 > y2 => (x2, y2, x1, y1),
            _ => (x1, y1, x2, y2),
        };
        self.raw_elementary_edges += 1;
        self.push_run_raw(ax1, ay1, ax2, ay2, width_px, key, orient);
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push_run_raw(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        width_px: f64,
        key: BorderStyleKey,
        orient: u8,
    ) {
        self.x1.push(x1);
        self.y1.push(y1);
        self.x2.push(x2);
        self.y2.push(y2);
        self.width_px.push(width_px);
        self.style_keys.push(key);
        self.orientation.push(orient);
    }

    /// Stream and coalesce all horizontal & vertical borders of `table` directly into this
    /// batcher's SoA buffers using a `Copy`-returning cell-edge resolver (zero heap allocations
    /// once buffers are warmed up).
    pub fn batch_table_from_edges_into<F>(
        &mut self,
        table: &PositionedTable,
        origin_x: f64,
        origin_y: f64,
        resolve_cell_edges: F,
        table_outer_edges: Option<CellBorderEdges>,
    ) -> BorderBatchStats
    where
        F: Fn(u16) -> CellBorderEdges,
    {
        self.clear();

        let nrows = table.grid.row_count;
        let ncols = table.grid.col_count;
        if nrows == 0 || ncols == 0 {
            return BorderBatchStats::default();
        }

        // Populate reusable SoA cell-edge scratch vectors once per cell.
        let n_cells = table.grid.cells.len();
        self.scratch_left.reserve(n_cells);
        self.scratch_right.reserve(n_cells);
        self.scratch_top.reserve(n_cells);
        self.scratch_bottom.reserve(n_cells);
        for cell in &table.grid.cells {
            let e = resolve_cell_edges(cell.border_fill_id);
            self.scratch_left.push(e.left);
            self.scratch_right.push(e.right);
            self.scratch_top.push(e.top);
            self.scratch_bottom.push(e.bottom);
        }

        if table.cell_spacing > BORDER_EPS {
            self.batch_separated_table(table, origin_x, origin_y, table_outer_edges);
        } else {
            self.batch_collapsed_table(table, origin_x, origin_y, table_outer_edges);
        }

        BorderBatchStats {
            raw_elementary_edges: self.raw_elementary_edges,
            coalesced_horizontal_runs: self.horizontal_runs,
            coalesced_vertical_runs: self.vertical_runs,
            coalesced_total_runs: self.len(),
            emitted_paint_commands: 0,
        }
    }

    /// Convenience wrapper accepting a [`RichBorderFill`] resolver (same signature as
    /// [`crate::renderer::table_layout::borders::emit_table_borders`]).
    pub fn batch_table_into<F>(
        &mut self,
        table: &PositionedTable,
        origin_x: f64,
        origin_y: f64,
        resolve_border_fill: F,
        table_border_fill: Option<&RichBorderFill>,
    ) -> BorderBatchStats
    where
        F: Fn(u16) -> RichBorderFill,
    {
        let outer = table_border_fill.map(CellBorderEdges::from);
        self.batch_table_from_edges_into(
            table,
            origin_x,
            origin_y,
            |id| {
                let bf = resolve_border_fill(id);
                CellBorderEdges::from(&bf)
            },
            outer,
        )
    }

    /// Streaming zero-alloc collapsed-border scan:
    /// - Pass 1 scans horizontal gridlines `r = 0..=nrows`, extending active collinear runs across `c = 0..ncols`.
    /// - Pass 2 scans vertical gridlines `c = 0..=ncols`, extending active collinear runs across `r = 0..nrows`.
    fn batch_collapsed_table(
        &mut self,
        table: &PositionedTable,
        origin_x: f64,
        origin_y: f64,
        outer_edges: Option<CellBorderEdges>,
    ) {
        let nrows = table.grid.row_count;
        let ncols = table.grid.col_count;
        if table.col_xs.len() < ncols
            || table.col_widths.len() < ncols
            || table.row_ys.len() < nrows
            || table.row_heights.len() < nrows
        {
            return;
        }

        // Pass 1: Horizontal gridlines `r = 0..=nrows`.
        for r in 0..=nrows {
            let is_bottom = r == nrows;
            let y = origin_y
                + if r < nrows {
                    table.row_ys[r]
                } else {
                    table.total_height
                };
            let outer_fallback = if r == 0 {
                outer_edges.map(|o| o.top)
            } else if is_bottom {
                outer_edges.map(|o| o.bottom)
            } else {
                None
            };

            let mut active: Option<(f64, f64, BorderStyleKey, f64)> = None;

            for c in 0..ncols {
                let above = if r > 0 {
                    table.grid.slot_at(r - 1, c)
                } else {
                    None
                };
                let below = if r < nrows {
                    table.grid.slot_at(r, c)
                } else {
                    None
                };

                // Interior edge of a vertically merged cell (`row_span > 1`) breaks the run.
                let resolved = if let (Some(a), Some(b)) = (above, below)
                    && a.cell_index == b.cell_index
                {
                    None
                } else {
                    let edge_above = above.map(|s| self.scratch_bottom[s.cell_index]);
                    let edge_below = below.map(|s| self.scratch_top[s.cell_index]);
                    let winning = combine_shared_with_outer(edge_above, edge_below, outer_fallback);
                    BorderStyleKey::from_edge(winning, is_bottom)
                };

                let seg_x1 = origin_x + table.col_xs[c];
                let seg_x2 = seg_x1 + table.col_widths[c];

                match resolved {
                    Some((key, width_px)) => {
                        self.raw_elementary_edges += 1;
                        if let Some((rx1, rx2, rkey, rw)) = active {
                            if rkey == key && (rx2 - seg_x1).abs() <= BORDER_EPS {
                                active = Some((rx1, seg_x2, rkey, rw));
                            } else {
                                self.push_run_raw(rx1, y, rx2, y, rw, rkey, ORIENT_HORIZONTAL);
                                self.horizontal_runs += 1;
                                active = Some((seg_x1, seg_x2, key, width_px));
                            }
                        } else {
                            active = Some((seg_x1, seg_x2, key, width_px));
                        }
                    }
                    None => {
                        if let Some((rx1, rx2, rkey, rw)) = active.take() {
                            self.push_run_raw(rx1, y, rx2, y, rw, rkey, ORIENT_HORIZONTAL);
                            self.horizontal_runs += 1;
                        }
                    }
                }
            }

            if let Some((rx1, rx2, rkey, rw)) = active {
                self.push_run_raw(rx1, y, rx2, y, rw, rkey, ORIENT_HORIZONTAL);
                self.horizontal_runs += 1;
            }
        }

        // Pass 2: Vertical gridlines `c = 0..=ncols`.
        for c in 0..=ncols {
            let is_right = c == ncols;
            let x = origin_x
                + if c < ncols {
                    table.col_xs[c]
                } else {
                    table.total_width
                };
            let outer_fallback = if c == 0 {
                outer_edges.map(|o| o.left)
            } else if is_right {
                outer_edges.map(|o| o.right)
            } else {
                None
            };

            let mut active: Option<(f64, f64, BorderStyleKey, f64)> = None;

            for r in 0..nrows {
                let left = if c > 0 {
                    table.grid.slot_at(r, c - 1)
                } else {
                    None
                };
                let right = if c < ncols {
                    table.grid.slot_at(r, c)
                } else {
                    None
                };

                // Interior edge of a horizontally merged cell (`col_span > 1`) breaks the run.
                let resolved = if let (Some(l), Some(ri)) = (left, right)
                    && l.cell_index == ri.cell_index
                {
                    None
                } else {
                    let edge_left = left.map(|s| self.scratch_right[s.cell_index]);
                    let edge_right = right.map(|s| self.scratch_left[s.cell_index]);
                    let winning = combine_shared_with_outer(edge_left, edge_right, outer_fallback);
                    BorderStyleKey::from_edge(winning, is_right)
                };

                let seg_y1 = origin_y + table.row_ys[r];
                let seg_y2 = seg_y1 + table.row_heights[r];

                match resolved {
                    Some((key, width_px)) => {
                        self.raw_elementary_edges += 1;
                        if let Some((ry1, ry2, rkey, rw)) = active {
                            if rkey == key && (ry2 - seg_y1).abs() <= BORDER_EPS {
                                active = Some((ry1, seg_y2, rkey, rw));
                            } else {
                                self.push_run_raw(x, ry1, x, ry2, rw, rkey, ORIENT_VERTICAL);
                                self.vertical_runs += 1;
                                active = Some((seg_y1, seg_y2, key, width_px));
                            }
                        } else {
                            active = Some((seg_y1, seg_y2, key, width_px));
                        }
                    }
                    None => {
                        if let Some((ry1, ry2, rkey, rw)) = active.take() {
                            self.push_run_raw(x, ry1, x, ry2, rw, rkey, ORIENT_VERTICAL);
                            self.vertical_runs += 1;
                        }
                    }
                }
            }

            if let Some((ry1, ry2, rkey, rw)) = active {
                self.push_run_raw(x, ry1, x, ry2, rw, rkey, ORIENT_VERTICAL);
                self.vertical_runs += 1;
            }
        }
    }

    /// Separated (`cell_spacing > 0`) cell boxes + outer table frame.
    fn batch_separated_table(
        &mut self,
        table: &PositionedTable,
        origin_x: f64,
        origin_y: f64,
        outer_edges: Option<CellBorderEdges>,
    ) {
        if let Some(outer) = outer_edges {
            let x0 = origin_x;
            let y0 = origin_y;
            let x1 = origin_x + table.total_width;
            let y1 = origin_y + table.total_height;
            self.push_segment(x0, y0, x1, y0, outer.top, false);
            self.push_segment(x0, y1, x1, y1, outer.bottom, true);
            self.push_segment(x0, y0, x0, y1, outer.left, false);
            self.push_segment(x1, y0, x1, y1, outer.right, true);
        }

        for cell in &table.grid.cells {
            if let Some(rect) = table.cell_rects.get(cell.cell_index) {
                let x0 = origin_x + rect.x;
                let y0 = origin_y + rect.y;
                let x1 = x0 + rect.width;
                let y1 = y0 + rect.height;
                let idx = cell.cell_index;
                let top = self.scratch_top[idx];
                let bottom = self.scratch_bottom[idx];
                let left = self.scratch_left[idx];
                let right = self.scratch_right[idx];
                self.push_segment(x0, y0, x1, y0, top, false);
                self.push_segment(x0, y1, x1, y1, bottom, true);
                self.push_segment(x0, y0, x0, y1, left, false);
                self.push_segment(x1, y0, x1, y1, right, true);
            }
        }
    }

    /// Coalesce arbitrary previously pushed collinear horizontal & vertical segments in place
    /// (useful after [`Self::push_segment`] on custom page slices or zone overlays).
    pub fn coalesce_in_place(&mut self, coord_tolerance_px: f64) -> BorderBatchStats {
        let n = self.len();
        if n <= 1 {
            return BorderBatchStats {
                raw_elementary_edges: self.raw_elementary_edges,
                coalesced_horizontal_runs: self.horizontal_runs,
                coalesced_vertical_runs: self.vertical_runs,
                coalesced_total_runs: n,
                emitted_paint_commands: 0,
            };
        }

        let tol = coord_tolerance_px.max(BORDER_EPS);
        let quant = |v: f64| -> i64 { (v / tol).round() as i64 };

        self.scratch_order.clear();
        self.scratch_order.extend(0..n);
        self.scratch_order.sort_by(|&a, &b| {
            let oa = self.orientation[a];
            let ob = self.orientation[b];
            oa.cmp(&ob)
                .then_with(|| {
                    let axis_a = if oa == ORIENT_HORIZONTAL {
                        quant(self.y1[a])
                    } else if oa == ORIENT_VERTICAL {
                        quant(self.x1[a])
                    } else {
                        0
                    };
                    let axis_b = if ob == ORIENT_HORIZONTAL {
                        quant(self.y1[b])
                    } else if ob == ORIENT_VERTICAL {
                        quant(self.x1[b])
                    } else {
                        0
                    };
                    axis_a.cmp(&axis_b)
                })
                .then_with(|| {
                    let ka = self.style_keys[a];
                    let kb = self.style_keys[b];
                    (
                        paint_style_discriminant(ka.paint_style),
                        ka.width_hwp_raw,
                        ka.color.r,
                        ka.color.g,
                        ka.color.b,
                        ka.color.a,
                    )
                        .cmp(&(
                            paint_style_discriminant(kb.paint_style),
                            kb.width_hwp_raw,
                            kb.color.r,
                            kb.color.g,
                            kb.color.b,
                            kb.color.a,
                        ))
                })
                .then_with(|| {
                    let sa = if oa == ORIENT_HORIZONTAL {
                        self.x1[a]
                    } else {
                        self.y1[a]
                    };
                    let sb = if ob == ORIENT_HORIZONTAL {
                        self.x1[b]
                    } else {
                        self.y1[b]
                    };
                    sa.total_cmp(&sb)
                })
        });

        let mut new_x1: Vec<f64> = Vec::with_capacity(n);
        let mut new_y1: Vec<f64> = Vec::with_capacity(n);
        let mut new_x2: Vec<f64> = Vec::with_capacity(n);
        let mut new_y2: Vec<f64> = Vec::with_capacity(n);
        let mut new_w = Vec::with_capacity(n);
        let mut new_k = Vec::with_capacity(n);
        let mut new_o = Vec::with_capacity(n);

        let mut h_runs = 0usize;
        let mut v_runs = 0usize;

        for &idx in &self.scratch_order {
            let cx1 = self.x1[idx];
            let cy1 = self.y1[idx];
            let cx2 = self.x2[idx];
            let cy2 = self.y2[idx];
            let cw = self.width_px[idx];
            let ck = self.style_keys[idx];
            let co = self.orientation[idx];

            let merged = if let Some(last) = new_k.len().checked_sub(1)
                && new_o[last] == co
                && new_k[last] == ck
            {
                if co == ORIENT_HORIZONTAL
                    && (new_y1[last] - cy1).abs() <= tol
                    && cx1 <= new_x2[last] + tol
                {
                    new_x2[last] = new_x2[last].max(cx2);
                    true
                } else if co == ORIENT_VERTICAL
                    && (new_x1[last] - cx1).abs() <= tol
                    && cy1 <= new_y2[last] + tol
                {
                    new_y2[last] = new_y2[last].max(cy2);
                    true
                } else {
                    false
                }
            } else {
                false
            };

            if !merged {
                if co == ORIENT_HORIZONTAL {
                    h_runs += 1;
                } else if co == ORIENT_VERTICAL {
                    v_runs += 1;
                }
                new_x1.push(cx1);
                new_y1.push(cy1);
                new_x2.push(cx2);
                new_y2.push(cy2);
                new_w.push(cw);
                new_k.push(ck);
                new_o.push(co);
            }
        }

        self.x1 = new_x1;
        self.y1 = new_y1;
        self.x2 = new_x2;
        self.y2 = new_y2;
        self.width_px = new_w;
        self.style_keys = new_k;
        self.orientation = new_o;
        self.horizontal_runs = h_runs;
        self.vertical_runs = v_runs;

        BorderBatchStats {
            raw_elementary_edges: self.raw_elementary_edges,
            coalesced_horizontal_runs: self.horizontal_runs,
            coalesced_vertical_runs: self.vertical_runs,
            coalesced_total_runs: self.len(),
            emitted_paint_commands: 0,
        }
    }

    /// Emit minimal Paint IR v2 [`PaintCommand`] strokes for all coalesced SoA runs directly
    /// into `out` (zero intermediate allocations on the `Solid` border hot path).
    pub fn emit_paint_commands_into(
        &self,
        config: &BorderBatchConfig,
        out: &mut Vec<PaintCommand>,
    ) -> BorderBatchStats {
        let start_len = out.len();
        let n = self.len();
        out.reserve(n);

        for i in 0..n {
            let key = self.style_keys[i];
            let width = self.width_px[i];
            let orient = self.orientation[i];
            let ext = if config.miter_extend_endpoints {
                width * 0.5
            } else {
                0.0
            };

            let (mut x1, mut y1, mut x2, mut y2) = (self.x1[i], self.y1[i], self.x2[i], self.y2[i]);
            if ext > 0.0 {
                if orient == ORIENT_HORIZONTAL {
                    x1 -= ext;
                    x2 += ext;
                } else if orient == ORIENT_VERTICAL {
                    y1 -= ext;
                    y2 += ext;
                }
            }

            // Fast zero-alloc path for the dominant Solid border style.
            if key.paint_style == PaintBorderStyle::Solid {
                out.push(PaintCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke: StrokeStyle::solid(width),
                    color: key.color,
                    border_style: PaintBorderStyle::Solid,
                });
            } else {
                let plan = key
                    .paint_style
                    .resolve_stroke_plan(x1, y1, x2, y2, width, key.color);
                stroke_plan_to_commands(&plan, out);
            }
        }

        BorderBatchStats {
            raw_elementary_edges: self.raw_elementary_edges,
            coalesced_horizontal_runs: self.horizontal_runs,
            coalesced_vertical_runs: self.vertical_runs,
            coalesced_total_runs: n,
            emitted_paint_commands: out.len() - start_len,
        }
    }
}

/// One-shot convenience helper batching a [`PositionedTable`]'s borders into minimal
/// Paint IR v2 [`PaintCommand`] strokes and returning reduction telemetry.
pub fn emit_batched_table_borders<F>(
    table: &PositionedTable,
    origin_x: f64,
    origin_y: f64,
    resolve_border_fill: F,
    table_border_fill: Option<&RichBorderFill>,
    config: &BorderBatchConfig,
) -> (Vec<PaintCommand>, BorderBatchStats)
where
    F: Fn(u16) -> RichBorderFill,
{
    let estimated_runs = table.grid.row_count + table.grid.col_count + 16;
    let mut batcher = SoaBorderBatcher::with_capacity(estimated_runs, table.grid.cells.len());
    batcher.batch_table_into(
        table,
        origin_x,
        origin_y,
        resolve_border_fill,
        table_border_fill,
    );
    let mut out = Vec::with_capacity(batcher.len());
    let stats = batcher.emit_paint_commands_into(config, &mut out);
    (out, stats)
}

#[inline]
fn combine_shared_with_outer(
    a: Option<RichBorderEdge>,
    b: Option<RichBorderEdge>,
    outer: Option<RichBorderEdge>,
) -> RichBorderEdge {
    match (a, b) {
        (Some(ea), Some(eb)) => resolve_shared_edge(ea, eb),
        (Some(ea), None) => match outer {
            Some(of) => resolve_shared_edge(ea, of),
            None => ea,
        },
        (None, Some(eb)) => match outer {
            Some(of) => resolve_shared_edge(of, eb),
            None => eb,
        },
        (None, None) => outer.unwrap_or_default(),
    }
}

#[inline]
const fn paint_style_discriminant(style: PaintBorderStyle) -> u8 {
    match style {
        PaintBorderStyle::None => 0,
        PaintBorderStyle::Solid => 1,
        PaintBorderStyle::Dash => 2,
        PaintBorderStyle::Dot => 3,
        PaintBorderStyle::DashDot => 4,
        PaintBorderStyle::DashDotDot => 5,
        PaintBorderStyle::LongDash => 6,
        PaintBorderStyle::CircleDot => 7,
        PaintBorderStyle::DoubleSlim => 8,
        PaintBorderStyle::SlimThick => 9,
        PaintBorderStyle::ThickSlim => 10,
        PaintBorderStyle::SlimThickSlim => 11,
        PaintBorderStyle::Wave => 12,
        PaintBorderStyle::DoubleWave => 13,
        PaintBorderStyle::Thick3D => 14,
        PaintBorderStyle::Thick3DReverse => 15,
        PaintBorderStyle::Slim3D => 16,
        PaintBorderStyle::Slim3DReverse => 17,
    }
}

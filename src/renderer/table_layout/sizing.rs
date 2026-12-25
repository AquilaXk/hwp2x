//! Fixed vs auto column width solver, two-pass `row_span` height solver,
//! `90°`/`270°` rotated cell text-box transposition, and vertical alignment computation.

use crate::model::table::{CellRotation, VerticalAlign};
use crate::paint::Transform2D;
use crate::renderer::table_layout::grid::{CellPadding, GridCellEntry, TableGrid};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const SIZING_EPS: f64 = 1e-6;

/// Policy for resolving column widths against the enclosing container width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ColumnSizingMode {
    /// Preserve explicit declared column widths (used for saved Hancom geometry / print parity).
    #[default]
    Fixed,
    /// Derive missing widths from intrinsic min/max content bounds and scale proportionally if overflowing container.
    Auto,
    /// Use explicit widths where declared, auto-size missing columns, and proportionally scale down whenever total width exceeds container width.
    FitContainer,
}

/// Strategy for distributing height deficit of `row_span > 1` cells across spanned rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RowHeightDistribution {
    /// Distribute deficit proportionally to existing row heights (equal split if zero).
    #[default]
    Proportional,
    /// Add entire deficit to the last spanned row (`origin_row + row_span - 1`).
    LastSpannedRow,
}

/// Per-column intrinsic content bounds used by auto column sizing.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ColumnWidthConstraint {
    pub min_width: f64,
    pub max_width: f64,
    pub explicit_width: Option<f64>,
}

/// Measured content height for a single cell (excluding top/bottom padding unless noted).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CellContentMetrics {
    /// Measured text/block extent along the cell's stacking axis (vertical for 0°, horizontal for 90°/270°).
    pub content_height: f64,
}

/// Resolved cell text box with rotation transposition and affine transform for Paint IR v2.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CellTextBox {
    /// Inner content rectangle after subtracting cell padding.
    pub content_rect: RectPx,
    /// Wrapping axis width for paragraph typesetting (`content_rect.height` when rotated 90°/270°).
    pub measure_width: f64,
    /// Stacking axis extent for paragraph typesetting (`content_rect.width` when rotated 90°/270°).
    pub measure_height: f64,
    pub rotation: CellRotation,
    /// Affine transform mapping rotated local text coordinates `(0..measure_width, 0..measure_height)`
    /// into page/table coordinates inside `content_rect`.
    pub rotation_transform: Transform2D,
}

/// Fully positioned table geometry ready for pagination splitting, border emission, and painting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionedTable {
    pub grid: TableGrid,
    pub col_widths: Vec<f64>,
    pub col_xs: Vec<f64>,
    pub row_heights: Vec<f64>,
    pub row_ys: Vec<f64>,
    /// Outer cell rectangles indexed by `GridCellEntry::cell_index`.
    pub cell_rects: Vec<RectPx>,
    /// Inner rotated/aligned text boxes indexed by `GridCellEntry::cell_index`.
    pub cell_text_boxes: Vec<CellTextBox>,
    /// Computed vertical alignment offsets (`Top`/`Center`/`Bottom`) indexed by `cell_index`.
    pub cell_valign_offsets: Vec<f64>,
    pub total_width: f64,
    pub total_height: f64,
    pub cell_spacing: f64,
}

impl PositionedTable {
    /// Compute the vertical offset of `row` relative to table top (`0.0`).
    pub fn row_y(&self, row: usize) -> f64 {
        self.row_ys.get(row).copied().unwrap_or(self.total_height)
    }

    /// Compute the height of physical `row`.
    pub fn row_height(&self, row: usize) -> f64 {
        self.row_heights.get(row).copied().unwrap_or(0.0)
    }

    /// Total vertical height occupied by contiguous rows `start_row..end_row` (including internal spacing).
    pub fn rows_span_height(&self, start_row: usize, end_row: usize) -> f64 {
        if start_row >= end_row || start_row >= self.row_heights.len() {
            return 0.0;
        }
        let end = end_row.min(self.row_heights.len());
        let sum: f64 = self.row_heights[start_row..end].iter().sum();
        let internal_gaps = end.saturating_sub(start_row).saturating_sub(1);
        sum + (internal_gaps as f64) * 2.0 * self.cell_spacing.max(0.0)
    }

    /// Total height of the header row prefix (`0..grid.header_row_count()`), including spacing.
    pub fn header_height(&self) -> f64 {
        let h_rows = self.grid.header_row_count();
        if h_rows == 0 {
            return 0.0;
        }
        self.rows_span_height(0, h_rows)
    }

    /// Compute the inner rectangle for a nested table hosted inside `cell_index`.
    pub fn nested_container_rect(&self, cell_index: usize) -> Option<RectPx> {
        self.cell_text_boxes
            .get(cell_index)
            .map(|tb| tb.content_rect)
    }
}

/// Solve column widths for `grid` under `mode`, handling explicit single/spanned cell widths,
/// auto-sizing intrinsic bounds, cell spacing gutters, and proportional container scaling.
pub fn solve_column_widths(
    grid: &TableGrid,
    intrinsic: &[ColumnWidthConstraint],
    container_width: f64,
    cell_spacing: f64,
    mode: ColumnSizingMode,
) -> Vec<f64> {
    let ncols = grid.col_count.max(1);
    let cs = cell_spacing.max(0.0);
    // Outer spacing on left & right + 2*cs between every pair of adjacent columns = 2*cs*ncols.
    let spacing_overhead = 2.0 * cs * (ncols as f64);

    let mut widths: Vec<Option<f64>> = vec![None; ncols];

    // 1. Seed from unified irregular sub-column widths if available.
    if grid.unified_col_widths.len() == ncols {
        for (c, &w) in grid.unified_col_widths.iter().enumerate() {
            if w > SIZING_EPS {
                widths[c] = Some(w);
            }
        }
    }

    // 2. Override/fill from explicit constraints & single-column cells (`col_span == 1`).
    for (c, slot) in widths.iter_mut().enumerate() {
        if let Some(cons) = intrinsic.get(c)
            && let Some(ew) = cons.explicit_width
            && ew > SIZING_EPS
        {
            *slot = Some(ew);
        }
    }
    for cell in &grid.cells {
        if cell.col_span == 1 && cell.declared_width > SIZING_EPS && cell.origin_col < ncols {
            let entry = &mut widths[cell.origin_col];
            *entry = Some(entry.map_or(cell.declared_width, |prev| prev.max(cell.declared_width)));
        }
    }

    // 3. Fill any unresolved columns via auto-sizing from intrinsic (min_width, max_width)
    //    or equal division of remaining container width.
    let resolved_sum: f64 = widths.iter().flatten().sum();
    let unresolved: Vec<usize> = widths
        .iter()
        .enumerate()
        .filter_map(|(i, w)| w.is_none().then_some(i))
        .collect();

    if !unresolved.is_empty() {
        let avail_for_auto = (container_width - spacing_overhead - resolved_sum).max(0.0);
        let sum_min: f64 = unresolved
            .iter()
            .map(|&c| intrinsic.get(c).map_or(0.0, |i| i.min_width.max(0.0)))
            .sum();
        let sum_max: f64 = unresolved
            .iter()
            .map(|&c| {
                intrinsic
                    .get(c)
                    .map_or(0.0, |i| i.max_width.max(i.min_width).max(0.0))
            })
            .sum();

        if sum_max <= SIZING_EPS {
            let equal = if avail_for_auto > SIZING_EPS {
                avail_for_auto / (unresolved.len() as f64)
            } else {
                (container_width.max(48.0 * ncols as f64) - spacing_overhead).max(1.0)
                    / (ncols as f64)
            };
            for c in unresolved {
                widths[c] = Some(equal);
            }
        } else if avail_for_auto <= sum_min + SIZING_EPS {
            for c in unresolved {
                let mw = intrinsic.get(c).map_or(1.0, |i| i.min_width.max(1.0));
                widths[c] = Some(mw);
            }
        } else if avail_for_auto < sum_max {
            let ratio = (avail_for_auto - sum_min) / (sum_max - sum_min);
            for c in unresolved {
                let cons = intrinsic.get(c).copied().unwrap_or_default();
                let lo = cons.min_width.max(0.0);
                let hi = cons.max_width.max(lo);
                widths[c] = Some(lo + (hi - lo) * ratio);
            }
        } else {
            // Distribute available space proportionally to max_width so auto table fills cleanly.
            let scale = avail_for_auto / sum_max;
            for c in unresolved {
                let cons = intrinsic.get(c).copied().unwrap_or_default();
                let hi = cons.max_width.max(cons.min_width).max(0.0);
                widths[c] = Some(hi * scale);
            }
        }
    }

    let mut solved: Vec<f64> = widths
        .into_iter()
        .map(|w| w.unwrap_or(20.0).max(1.0))
        .collect();

    // 4. Enforce multi-column span width constraints in increasing order of col_span.
    let mut multi_col_cells: Vec<&GridCellEntry> = grid
        .cells
        .iter()
        .filter(|c| c.col_span > 1 && c.declared_width > SIZING_EPS)
        .collect();
    multi_col_cells.sort_by_key(|c| (c.col_span, c.origin_row, c.origin_col));

    for cell in multi_col_cells {
        let start = cell.origin_col;
        let end = cell.end_col().min(ncols);
        if start >= end {
            continue;
        }
        let span_n = end - start;
        let inner_spacing = 2.0 * cs * (span_n.saturating_sub(1) as f64);
        let cur_sum: f64 = solved[start..end].iter().sum();
        let cur_total = cur_sum + inner_spacing;
        if cell.declared_width > cur_total + SIZING_EPS {
            let deficit = cell.declared_width - cur_total;
            if cur_sum > SIZING_EPS {
                for w in &mut solved[start..end] {
                    *w += deficit * (*w / cur_sum);
                }
            } else {
                let add = deficit / (span_n as f64);
                for w in &mut solved[start..end] {
                    *w += add;
                }
            }
        }
    }

    // 5. Proportional scaling when total exceeds container width under FitContainer / Auto.
    let total_w: f64 = solved.iter().sum::<f64>() + spacing_overhead;
    let should_scale = matches!(
        mode,
        ColumnSizingMode::FitContainer | ColumnSizingMode::Auto
    ) && container_width > SIZING_EPS
        && total_w > container_width + SIZING_EPS;

    if should_scale {
        let target_cols_w = (container_width - spacing_overhead).max(ncols as f64);
        let sum_cols: f64 = solved.iter().sum();
        if sum_cols > SIZING_EPS {
            let scale = target_cols_w / sum_cols;
            for w in &mut solved {
                *w = (*w * scale).max(1.0);
            }
        }
    }

    solved
}

/// Compute column left X positions given `col_widths` and `cell_spacing`.
///
/// With `cell_spacing > 0`, every cell is inset by `cell_spacing` on all 4 sides, giving
/// `cell_spacing` inside the table's outer left/right border and `2 * cell_spacing` between adjacent cells.
pub fn compute_axis_offsets(sizes: &[f64], cell_spacing: f64) -> (Vec<f64>, f64) {
    let cs = cell_spacing.max(0.0);
    let mut offsets = Vec::with_capacity(sizes.len());
    let mut cursor = cs;
    for (i, &sz) in sizes.iter().enumerate() {
        if i > 0 {
            cursor += 2.0 * cs;
        }
        offsets.push(cursor);
        cursor += sz.max(0.0);
    }
    let total = if sizes.is_empty() { 0.0 } else { cursor + cs };
    (offsets, total)
}

/// Compute a cell's inner text box, transposing wrapping/stacking axes and emitting the
/// exact Paint IR v2 [`Transform2D`] for `90°` and `270°` rotated cells.
pub fn compute_cell_text_box(
    cell_rect: RectPx,
    padding: CellPadding,
    rotation: CellRotation,
) -> CellTextBox {
    let pad_l = padding.left.max(0.0);
    let pad_r = padding.right.max(0.0);
    let pad_t = padding.top.max(0.0);
    let pad_b = padding.bottom.max(0.0);

    let inner_w = (cell_rect.width - pad_l - pad_r).max(0.0);
    let inner_h = (cell_rect.height - pad_t - pad_b).max(0.0);
    let content_rect = RectPx {
        x: cell_rect.x + pad_l,
        y: cell_rect.y + pad_t,
        width: inner_w,
        height: inner_h,
    };

    match rotation {
        CellRotation::Deg0 => CellTextBox {
            content_rect,
            measure_width: inner_w,
            measure_height: inner_h,
            rotation,
            rotation_transform: Transform2D::translate(content_rect.x, content_rect.y),
        },
        CellRotation::Deg90 => {
            // 90° clockwise: local +X flows downward along cell height, local +Y flows leftward along cell width.
            let transform =
                Transform2D::translate(content_rect.x + content_rect.width, content_rect.y)
                    .compose(&Transform2D::rotate_deg(90.0));
            CellTextBox {
                content_rect,
                measure_width: inner_h,
                measure_height: inner_w,
                rotation,
                rotation_transform: transform,
            }
        }
        CellRotation::Deg270 => {
            // 270° clockwise (90° CCW): local +X flows upward along cell height, local +Y flows rightward along cell width.
            let transform =
                Transform2D::translate(content_rect.x, content_rect.y + content_rect.height)
                    .compose(&Transform2D::rotate_deg(270.0));
            CellTextBox {
                content_rect,
                measure_width: inner_h,
                measure_height: inner_w,
                rotation,
                rotation_transform: transform,
            }
        }
        CellRotation::Custom(deg) => {
            let cx = content_rect.x + content_rect.width * 0.5;
            let cy = content_rect.y + content_rect.height * 0.5;
            let rad = f64::from(deg).to_radians();
            let transform = Transform2D::rotate_around(rad, cx, cy)
                .compose(&Transform2D::translate(content_rect.x, content_rect.y));
            let swap = matches!(deg.rem_euclid(180), 46..=134);
            CellTextBox {
                content_rect,
                measure_width: if swap { inner_h } else { inner_w },
                measure_height: if swap { inner_w } else { inner_h },
                rotation,
                rotation_transform: transform,
            }
        }
    }
}

/// Compute vertical content offset inside `inner_height` for `Top`/`Center`/`Bottom` alignment.
pub fn compute_vertical_offset(
    inner_height: f64,
    content_height: f64,
    align: VerticalAlign,
) -> f64 {
    let slack = (inner_height - content_height).max(0.0);
    match align {
        VerticalAlign::Top => 0.0,
        VerticalAlign::Center => slack * 0.5,
        VerticalAlign::Bottom => slack,
    }
}

/// Two-pass row height solver:
/// - Pass 1 computes every row's baseline height from all `row_span == 1` cells.
/// - Pass 2 processes `row_span > 1` cells in increasing order of `row_span`, distributing
///   any height deficit across spanned rows according to `distribution`.
pub fn solve_row_heights(
    grid: &TableGrid,
    cell_metrics: &[CellContentMetrics],
    cell_spacing: f64,
    distribution: RowHeightDistribution,
) -> Vec<f64> {
    let nrows = grid.row_count.max(1);
    let cs = cell_spacing.max(0.0);
    let mut row_heights = vec![0.0f64; nrows];

    // Helper: required total outer height of a cell.
    let cell_required_height = |cell: &GridCellEntry| -> f64 {
        let measured = cell_metrics
            .get(cell.cell_index)
            .map_or(0.0, |m| m.content_height.max(0.0));
        let content_plus_pad = measured + cell.padding.vert();
        cell.declared_height.max(content_plus_pad).max(0.0)
    };

    // Pass 1: single-row cells (`row_span == 1`).
    for cell in &grid.cells {
        if cell.row_span == 1 && cell.origin_row < nrows {
            let req = cell_required_height(cell);
            row_heights[cell.origin_row] = row_heights[cell.origin_row].max(req);
        }
    }

    // Pass 2: multi-row spanned cells (`row_span > 1`) in increasing order of `row_span`.
    let mut spanned: Vec<&GridCellEntry> = grid.cells.iter().filter(|c| c.row_span > 1).collect();
    spanned.sort_by_key(|c| (c.row_span, c.origin_row, c.origin_col));

    for cell in spanned {
        let start = cell.origin_row;
        let end = cell.end_row().min(nrows);
        if start >= end {
            continue;
        }
        let span_n = end - start;
        let internal_spacing = 2.0 * cs * (span_n.saturating_sub(1) as f64);
        let cur_sum: f64 = row_heights[start..end].iter().sum();
        let cur_total = cur_sum + internal_spacing;
        let req = cell_required_height(cell);

        if req > cur_total + SIZING_EPS {
            let deficit = req - cur_total;
            match distribution {
                RowHeightDistribution::LastSpannedRow => {
                    row_heights[end - 1] += deficit;
                }
                RowHeightDistribution::Proportional => {
                    if cur_sum > SIZING_EPS {
                        for h in &mut row_heights[start..end] {
                            *h += deficit * (*h / cur_sum);
                        }
                    } else {
                        let share = deficit / (span_n as f64);
                        for h in &mut row_heights[start..end] {
                            *h += share;
                        }
                    }
                }
            }
        }
    }

    row_heights
}

/// Complete geometry solver producing a [`PositionedTable`] from a [`TableGrid`], column/row
/// constraints, cell spacing, and measured cell content metrics.
pub fn position_table(
    grid: TableGrid,
    intrinsic_cols: &[ColumnWidthConstraint],
    cell_metrics: &[CellContentMetrics],
    container_width: f64,
    cell_spacing: f64,
    col_mode: ColumnSizingMode,
    row_dist: RowHeightDistribution,
) -> PositionedTable {
    let cs = cell_spacing.max(0.0);
    let col_widths = solve_column_widths(&grid, intrinsic_cols, container_width, cs, col_mode);
    let row_heights = solve_row_heights(&grid, cell_metrics, cs, row_dist);

    let (col_xs, total_width) = compute_axis_offsets(&col_widths, cs);
    let (row_ys, total_height) = compute_axis_offsets(&row_heights, cs);

    let mut cell_rects = Vec::with_capacity(grid.cells.len());
    let mut cell_text_boxes = Vec::with_capacity(grid.cells.len());
    let mut cell_valign_offsets = Vec::with_capacity(grid.cells.len());

    for cell in &grid.cells {
        let c0 = cell.origin_col;
        let c1 = cell.end_col().min(col_widths.len());
        let r0 = cell.origin_row;
        let r1 = cell.end_row().min(row_heights.len());

        let x = col_xs.get(c0).copied().unwrap_or(0.0);
        let y = row_ys.get(r0).copied().unwrap_or(0.0);
        let w = if c0 < c1 {
            let sum: f64 = col_widths[c0..c1].iter().sum();
            sum + 2.0 * cs * ((c1 - c0).saturating_sub(1) as f64)
        } else {
            0.0
        };
        let h = if r0 < r1 {
            let sum: f64 = row_heights[r0..r1].iter().sum();
            sum + 2.0 * cs * ((r1 - r0).saturating_sub(1) as f64)
        } else {
            0.0
        };

        let rect = RectPx {
            x,
            y,
            width: w,
            height: h,
        };
        let text_box = compute_cell_text_box(rect, cell.padding, cell.rotation);
        let measured_h = cell_metrics
            .get(cell.cell_index)
            .map_or(0.0, |m| m.content_height.max(0.0));
        let valign_offset =
            compute_vertical_offset(text_box.measure_height, measured_h, cell.vertical_align);

        cell_rects.push(rect);
        cell_text_boxes.push(text_box);
        cell_valign_offsets.push(valign_offset);
    }

    PositionedTable {
        grid,
        col_widths,
        col_xs,
        row_heights,
        row_ys,
        cell_rects,
        cell_text_boxes,
        cell_valign_offsets,
        total_width,
        total_height,
        cell_spacing: cs,
    }
}

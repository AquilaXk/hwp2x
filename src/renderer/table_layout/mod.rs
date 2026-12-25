//! Deep table layout engine (Wave 7A + Campaign 2 v2 upgrades).
//!
//! Modularized into:
//! - [`grid`]: 2D occupancy grid solver (`TableGrid`), compact bit-packed occupancy bitmap
//!   (`BitOccupancyMask`), irregular per-row sub-column split unification, overlap-safe span
//!   clamping, and nested table depth tracking.
//! - [`sizing`]: Fixed vs auto column width solver, two-pass `row_span` height solver,
//!   `90°`/`270°` cell text-box rotation transposition, and vertical alignment.
//! - [`autofit`]: Two-pass Min-Content / Max-Content auto-fit column width solver with
//!   span-ordered constraint propagation and Hancom Fixed vs Auto-Fit priority.
//! - [`splitting`]: Full multi-page table splitter (`CellBreakMode::None`, `RowBreak`,
//!   `CellBreak`) with straddling `row_span` continuation support and 50%-guarded `repeat_header`.
//! - [`cell_split`]: Arbitrary 3+-page straddling `row_span` state machine (`ActiveStraddleState`)
//!   and recursive nested-table `CellBreak` splitting with depth and header-ratio guards.
//! - [`borders`]: Hancom shared-edge border conflict resolver, all 18 border styles in Paint IR v2,
//!   corner miter extensions, and cell diagonal / anti-diagonal / center lines.
//! - [`junctions`]: Topological L/T/Cross-junction border vertex graph & edge cache resolving
//!   clean single, double, triple, and 3D corner/T/cross miters.
//! - [`fills`]: Cell and table background renderer in Paint IR v2 for Solid + alpha,
//!   Linear/Radial/Conical/Square gradients, all 6 hatch patterns, and all 15+ `ImageFillMode`s
//!   with watermark tone detection.

pub mod adv;
pub mod autofit;
pub mod borders;
pub mod cell_split;
pub mod fills;
pub mod grid;
pub mod grid_solver;
pub mod junctions;
pub mod matrix;
pub mod pro;
pub mod sizing;
pub mod splitting;
pub mod visual_fx;

#[cfg(test)]
mod tests;

pub use autofit::{
    AutoFitColumnSummary, AutoFitConfig, CellIntrinsicDemand, DEFAULT_MIN_COL_PX, InlineWidthAtom,
    measure_cell_intrinsic_from_atoms, measure_cell_intrinsic_from_text, position_table_autofit,
    solve_autofit_columns,
};
pub use borders::{
    border_style_priority, emit_border_edge_commands, emit_cell_diagonals, emit_table_borders,
    flip_asymmetric_style, model_style_to_paint_style, resolve_shared_edge,
    stroke_plan_to_commands,
};
pub use cell_split::{
    ActiveStraddleState, CellContentAtom, CellSplitDiagnostic, DeepSplitConfig, DeepTablePageSlice,
    DeepTableSplitResult, MAX_NESTED_SPLIT_DEPTH, NestedFragmentPlacement, NestedTableSplitOptions,
    TableSplitContinuation, split_table_deep,
};
pub use fills::{
    DEFAULT_HATCH_LINE_WIDTH_PT, DEFAULT_HATCH_SPACING_PT, ResolvedImageFillAsset,
    apply_hwp5_alpha, build_gradient_brush, build_gradient_stops, build_image_effect_spec,
    compute_image_fill_placement, emit_fill_brush, emit_gradient_fill, emit_image_fill,
    emit_solid_fill, emit_table_fills, model_hatch_to_paint_hatch, model_image_effect_to_paint,
    model_image_mode_to_paint,
};
pub use grid::{
    BitOccupancyMask, CellPadding, GridCellEntry, GridSlot, IrregularCellInput,
    MAX_NESTED_TABLE_DEPTH, TableDepthError, TableGrid,
};
pub use junctions::{
    BorderEdgeCache, BorderJunctionGraph, BorderStrand, JunctionKind, ResolvedGridEdge,
    StrandEndpointTrim, classify_vertex, decompose_border_strands, emit_rect_four_borders_mitered,
    emit_table_borders_with_junctions,
};
pub use sizing::{
    CellContentMetrics, CellTextBox, ColumnSizingMode, ColumnWidthConstraint, PositionedTable,
    RowHeightDistribution, compute_axis_offsets, compute_cell_text_box, compute_vertical_offset,
    position_table, solve_column_widths, solve_row_heights,
};
pub use splitting::{
    CellLineSlice, SplitBorderFlags, SplitConfig, TableFragmentCell, TablePageSlice,
    TableSplitResult, split_table_across_pages,
};

use crate::model::fills::RichBorderFill;
use crate::model::table::{RichTable, Table};
use crate::paint::PaintCommand;
use crate::renderer::float_placement::anchor::hwp_unit_to_px;

/// High-level convenience orchestrator laying out a [`Table`] into a [`PositionedTable`].
pub fn layout_table(
    table: &Table,
    depth: usize,
    intrinsic_cols: &[ColumnWidthConstraint],
    cell_metrics: &[CellContentMetrics],
    container_width: f64,
    col_mode: ColumnSizingMode,
    row_dist: RowHeightDistribution,
) -> Result<PositionedTable, TableDepthError> {
    let grid = TableGrid::from_table(table, depth)?;
    let cs = hwp_unit_to_px(table.cell_spacing).max(0.0);
    Ok(position_table(
        grid,
        intrinsic_cols,
        cell_metrics,
        container_width,
        cs,
        col_mode,
        row_dist,
    ))
}

/// High-level convenience orchestrator laying out a lossless [`RichTable`] into a [`PositionedTable`].
pub fn layout_rich_table(
    table: &RichTable,
    depth: usize,
    intrinsic_cols: &[ColumnWidthConstraint],
    cell_metrics: &[CellContentMetrics],
    container_width: f64,
    col_mode: ColumnSizingMode,
    row_dist: RowHeightDistribution,
) -> Result<PositionedTable, TableDepthError> {
    let grid = TableGrid::from_rich_table(table, depth)?;
    let cs = hwp_unit_to_px(table.cell_spacing).max(0.0);
    Ok(position_table(
        grid,
        intrinsic_cols,
        cell_metrics,
        container_width,
        cs,
        col_mode,
        row_dist,
    ))
}

/// Emit combined Paint IR v2 commands (background fills first, then borders & diagonals on top)
/// for a [`PositionedTable`].
pub fn paint_positioned_table<FBf, FImg>(
    table: &PositionedTable,
    origin_x: f64,
    origin_y: f64,
    resolve_border_fill: FBf,
    table_border_fill: Option<&RichBorderFill>,
    resolve_image: FImg,
) -> Vec<PaintCommand>
where
    FBf: Fn(u16) -> RichBorderFill,
    FImg: Fn(u16) -> Option<ResolvedImageFillAsset>,
{
    let mut cmds = emit_table_fills(
        table,
        origin_x,
        origin_y,
        &resolve_border_fill,
        table_border_fill,
        resolve_image,
    );
    let border_cmds = emit_table_borders(
        table,
        origin_x,
        origin_y,
        &resolve_border_fill,
        table_border_fill,
    );
    cmds.extend(border_cmds);
    cmds
}

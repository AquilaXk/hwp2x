//! Advanced institutional table engine (Wave 15).
//!
//! Modularized into:
//! - [`styles`]: Full conditional Table Style & Banding cascade (`WholeTable`, `Odd/EvenRowBanding`,
//!   `Odd/EvenColBanding`, `First/LastRow`, `First/LastCol`, 4 `CornerCells`, band sizes `1..N`)
//!   plus 10 built-in Hancom / Office institutional presets.
//! - [`zones`]: Complete HWP `CELLZONELIST` rectangular region style overlay resolver with
//!   z-priority stacking and edge-only outer/inner border application.
//! - [`split_header`]: Korean government & business diagonal split-header cell renderer
//!   (`항목 \ 연도` 2-part slash/backslash and 3-part fan-diagonal triangle placement with
//!   exact polygon centroids and clip-path text fitting).
//! - [`vertical_cells`]: Full `tategaki` vertical-text table cell & `90°`/`270°` rotated
//!   column layout with intrinsic height↔width transposition and fixed-point row-height
//!   convergence when floating objects exist inside cells.
//! - [`fast_grid`]: Cache-line-aligned (`#[repr(C, align(64))]`) bit-packed Structure-of-Arrays
//!   (`FastTableGrid`) table solver with O(words) sparse occupancy and Fenwick Tree
//!   (`FenwickRowHeights`) for O(log R) incremental row-Y lookups and O(log R) page-break
//!   binary lifting on 1,000+ row × 50+ col institutional tables.

pub mod fast_grid;
pub mod split_header;
pub mod styles;
pub mod vertical_cells;
pub mod zones;

#[cfg(test)]
mod tests;

pub use fast_grid::{
    BitPackedOccupancy, CELL_FLAG_CLAMPED, CELL_FLAG_HEADER, FastCellInput, FastPageSlice,
    FastTableGrid, FenwickRowHeights,
};
pub use split_header::{
    DividerSegment, SolvedSplitHeader, SplitHeaderLayout, SplitHeaderRegionPlacement,
    SplitHeaderSpec, emit_split_header_commands, estimate_label_width_px, horizontal_span_at_y,
    parse_split_header_text, partition_split_header_rect, point_in_polygon, polygon_centroid,
    polygon_signed_area, solve_split_header,
};
pub use styles::{
    DirectCellOverride, InstitutionalTablePreset, ResolvedCellStyle, ResolvedCellTextStyle,
    TableCellTextPatch, TableStyle, TableStyleBorders, TableStyleLook, TableStylePatch,
    TableStyleRegion, cell_matches_region, resolve_cell_style, resolve_grid_styles,
};
pub use vertical_cells::{
    CellFloatObject, CellWritingOrientation, ConvergenceConfig, PositionedVerticalGlyph,
    RowHeightConvergenceResult, TransposedIntrinsicMetrics, VerticalCellInput, VerticalCellLayout,
    VerticalColumnBox, compute_transposed_intrinsic, converge_table_row_heights_with_floats,
    emit_vertical_cell_commands, layout_vertical_cell, rotated_cell_transform,
};
pub use zones::{
    CellZoneOverlay, ResolvedZoneCell, ZoneBorderScope, ZoneCellEdgeClassification,
    classify_cell_in_zone, emit_zone_overlaid_table_paint, overlays_from_model_zones,
    resolve_table_zones, resolve_table_zones_with_base,
};

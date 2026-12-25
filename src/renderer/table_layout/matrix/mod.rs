//! Institutional financial table engine (Wave 17).
//!
//! Modularized into:
//! - [`header_hierarchy`]: Multi-row nested header hierarchy resolver, height-budgeted
//!   `is_header` repetition planner, and accessible HTML `<th scope="colgroup">` /
//!   PDF/UA `/TH` header map generator.
//! - [`cross_page_merge`]: Cross-page vertically merged cell content balancer with automatic
//!   continuation markers (`"(계속)"` / `"(continued)"` / custom template), split-row height
//!   redistribution, and footnote-inside-cell bubbling to page bottom.
//! - [`cell_reflow`]: Cell overflow `shrink_to_fit` binary-search font scaling down to
//!   configurable `min_font_pt`, exact vertical distribution (`Top`/`Center`/`Bottom`/`Justify`),
//!   and decimal-aligned numeric column solver.
//! - [`border_painter`]: Zero-allocation Structure-of-Arrays (SoA) border draw-call batcher
//!   coalescing contiguous collinear equal-style horizontal & vertical cell borders across
//!   1,000+ row tables into minimal Paint IR v2 [`crate::paint::PaintCommand`] strokes.

pub mod border_painter;
pub mod cell_reflow;
pub mod cross_page_merge;
pub mod header_hierarchy;

#[cfg(test)]
mod tests;

pub use border_painter::{
    BorderBatchConfig, BorderBatchStats, BorderStyleKey, CellBorderEdges, SoaBorderBatcher,
    emit_batched_table_borders,
};
pub use cell_reflow::{
    CellVerticalDistribution, DecimalAlignConfig, DecimalCellPlacement, DecimalColumnCellInput,
    DecimalColumnSolution, NonNumericAlign, PT_TO_PX, ParsedDecimalCell, ShrinkToFitConfig,
    ShrinkToFitResult, VerticalDistributionResult, VerticalLinePlacement,
    distribute_lines_vertically, estimate_cell_text_size, measure_tabular_text_px,
    parse_decimal_cell, solve_decimal_column, solve_decimal_column_default, solve_shrink_to_fit,
    solve_shrink_to_fit_text,
};
pub use cross_page_merge::{
    BalancedCellFragment, BalancedPageSlice, BubbledPageFootnote, CellFootnote,
    ContinuationMarkerPlacement, ContinuationMarkerStyle, CrossPageMergeConfig,
    CrossPageMergeResult, HeightAdjustmentReason, MergedCellContentInput, SplitRowHeightAdjustment,
    balance_cross_page_merges, bubble_cell_footnotes_for_slice, redistribute_split_row_heights,
};
pub use header_hierarchy::{
    ColumnHeaderPath, DataCellHeaderBinding, HeaderCellNode, HeaderHierarchy, HeaderRepeatBudget,
    HeaderRepeatPlan, HeaderScope, HtmlHeaderCellAttr, PdfThEntry,
};

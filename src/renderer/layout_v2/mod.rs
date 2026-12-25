//! Unified Incremental Fixed-Point `LayoutEngineV2` (Campaign 2 — Spec §2).
//!
//! Modular architecture:
//! - [`compat`]: 20-byte Hancom `LayoutCompatibility` bitflag engine (`CompatFlags`),
//!   exact 4-mode line-height & baseline calculator (`Percent`, `Fixed`, `BetweenLines`, `AtLeast`),
//!   and `line_grid` / `char_grid` snapping.
//! - [`checkpoint`]: Deterministic `PageCheckpoint` state snapshot, FNV-1a boundary fingerprinting,
//!   dirty start-page lookup, early-termination verification, and `ParaLayoutCache`.
//! - [`lookahead`]: Exact `widow_orphan`, `keep_lines_together`, `keep_with_next` chain (with
//!   infinite-loop protection on oversized chains), and `page_break_before` lookahead solver.
//! - [`cross_ref`]: 3-pass fixed-point convergence engine resolving `TotalPage`, `PageNum`,
//!   bookmark `CrossRef` targets, live `TocEntry` page numbers, and validated `BookmarkNode` trees.
//! - [`vertical_sec`]: First-class `tategaki` vertical section page flow (right-to-left columns,
//!   top-to-bottom progression, multi-tier columns, rotated Latin & `tate-chu-yoko`, vertical
//!   footnotes at column bottom, and top-margin line numbers).
//! - [`flow`]: Unified `LayoutEngineV2` orchestrating `typeset`, `float_placement`, `table_layout`,
//!   `pagination`, `shapes`, `equation`, `ooxml_chart`, and `emf` with `MergedColumn` footnote
//!   rollback, pre-shaping `TrackChangeViewMode` filtering, and O(1) `relayout_incremental`.

pub mod book_pro;
pub mod checkpoint;
pub mod compat;
pub mod compositor;
pub mod cross_ref;
pub mod flow;
pub mod flow_pro;
pub mod grid_composer;
pub mod lookahead;
pub mod print_engine;
pub mod solver;
pub mod vertical_sec;

#[cfg(test)]
mod tests;

pub use checkpoint::{
    ColumnCheckpointState, CounterCheckpointState, FurnitureCheckpointState,
    IncrementalRelayoutStats, MAX_PARA_CACHE_ENTRIES, PageCheckpoint, ParaCacheKey,
    ParaLayoutCache, StructuralCursor, find_dirty_start_page, fingerprint_col_def,
    fingerprint_lanes, fingerprint_paragraph, quantize_px,
};
pub use compat::{
    CompatFlags, ComputedLineBox, GridContainerScope, LineMetricsInput, clamp_table_cell_margins,
    compute_line_metrics, effective_body_vertical_bounds, effective_condense_scale,
    effective_space_before_px, snap_char_grid_advance,
};
pub use cross_ref::{
    BookmarkLocation, ConvergenceReport, CrossRefTable, MAX_CONVERGENCE_PASSES,
    SubstitutedParagraph, TocEntry, build_bookmark_outline, extract_crossref_target,
    format_toc_text, is_cross_ref_field, is_toc_field, is_total_page_field,
    substitute_paragraph_fields, toc_entries_stabilized,
};
pub use flow::{
    FilteredParagraph, LayoutDiagnostic, LayoutDiagnosticCode, LayoutEngineV2, LayoutV2Options,
    LayoutV2Output, PageGeometry, TrackedMarkupSpan, filter_paragraph_runs_for_track_changes,
};
pub use lookahead::{
    BreakReason, KeepChainEvaluation, LookaheadBlockKind, LookaheadCandidate, MAX_KEEP_CHAIN,
    SplitDecision, decide_block_placement, evaluate_keep_with_next_chain, solve_paragraph_split,
};
pub use vertical_sec::{
    VerticalPageOutput, VerticalSectionConfig, VerticalSectionOutput, layout_vertical_section,
};

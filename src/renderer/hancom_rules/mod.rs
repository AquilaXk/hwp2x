//! Deep Hancom numbering, outline, field evaluation, bibliography, drop-cap, paragraph-border
//! merging & snap-to-grid layout rules (Wave 15).
//!
//! 100% WASM-safe (zero `std::time` dependencies) and modularized into:
//! - [`numbering`]: 10-level cascading outline & list numbering across all 19 Hancom
//!   `NumberFormat` scripts + extended Korean (`하나둘셋`, `괄호문자`), `^1.^2.^3.` template
//!   interpolation, auto-restart, hanging-indent marker positioning, and checkable/image bullets.
//! - [`fields_eval`]: Deterministic field evaluator (`Date`/`Time` with injectable date,
//!   `Summary`, `CrossRef` [page / `위`/`아래` / bookmark-text / para-num], `PageNum`/`TotalPage`,
//!   `ClickHere`), `TOC`/`LOT`/`LOF` automatic compiler, and Korean Choseong-grouped `Index` compiler.
//! - [`bibliography`]: Academic bibliography & in-text citation compiler (APA 7th, IEEE, KCI).
//! - [`drop_cap`]: Hancom `문단 첫 글자 장식` (2/3/4/N-line & `MarginHang`) layout engine.
//! - [`para_border`]: Consecutive identical-border paragraph merging (`connect` / `ignore_margin`).
//! - [`grid_snap`]: Hancom `char_grid` / `line_grid` snap-to-grid solver & 4-mode line-height/baseline reconciliation.

pub mod bibliography;
pub mod compat_matrix;
pub mod drop_cap;
pub mod fields_eval;
pub mod grid_snap;
pub mod numbering;
pub mod para_border;

#[cfg(test)]
mod tests;

pub use bibliography::{
    BibAuthor, BibEntry, BibEntryKind, BibliographyCompiler, CitationStyle, CompiledBibliography,
    FormattedBibItem, format_bibliography_entry,
};
pub use drop_cap::{
    DropCapLayout, DropCapLineSlot, DropCapMode, DropCapParagraphMetrics, DropCapSpec,
    compute_drop_cap_layout, split_drop_cap_prefix,
};
pub use fields_eval::{
    CalendarDateTime, CaptionEntrySource, CaptionListCompiler, CaptionListKind,
    CompiledCaptionLine, CompiledIndexEntry, CompiledIndexSection, CompiledIndexSubEntry,
    CompiledTocLine, CrossRefDisplayKind, CrossRefTarget, FieldEvalContext, FieldEvalSite,
    FieldLocale, FieldRenderProfile, IndexCompiler, IndexConfig, IndexGroup, IndexOccurrence,
    TabLeaderKind, TocCompiler, TocConfig, TocHeadingSource, classify_index_group,
};
pub use grid_snap::{
    CharGridClusterInput, CharGridLineSolution, CharGridMode, CharGridPlacement, DocumentGridSpec,
    LineGridPlacement, LineSegReconciliation, ReconciledLineMetrics, ReconciledRunBaseline,
    RunVerticalMetrics, VerticalLineRequest, is_east_asian_grid_char, reconcile_line_runs,
    reconcile_with_lineseg, solve_char_grid_line, solve_line_grid_vertical,
};
pub use numbering::{
    BulletLayoutContext, BulletVisual, ExtendedNumberingSpec, HancomNumberScript,
    LevelCounterState, MAX_NUMBERING_LEVELS, MarkerPosition, NumberingEngine, NumberingStreamKey,
    ResolvedBullet, ResolvedNumbering, compute_marker_position, format_hancom_number,
    format_hanja_number, format_native_korean, format_script_number, format_sino_korean,
    interpolate_template, preset_checkable_bullet, preset_decimal_cascading_numbering,
    resolve_bullet_layout,
};
pub use para_border::{
    MergedParaBox, PageSplitBorderPolicy, ParaBorderEdgeMask, ParaBorderInput,
    ParaBorderMergeResult, ResolvedBoxEdges, border_fill_is_visible, merge_paragraph_borders,
};

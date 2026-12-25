//! Knuth-Plass optimal line-breaking, vertical justification & multi-column balancing,
//! section transition state machine, and incremental diff-based re-pagination bridge
//! (Wave 16, 100% WASM-safe).
//!
//! Modular architecture:
//! - [`knuth_plass`]: Optimal total-fit Knuth-Plass paragraph line-breaking engine with
//!   `KpItem::{Box, Glue, Penalty}`, adjustment ratios, fitness classes `0..=3`, consecutive
//!   flagged-hyphen & fitness-delta demerits, `looseness`, variable float-wrap widths, active-node
//!   pruning, and graceful emergency-stretch / overfull fallback.
//! - [`balance`]: Multi-pass column & facing-page vertical justification (feathering) plus exact
//!   multi-column height balancing with `keep_with_next` and Hancom footnote placement constraints.
//! - [`transitions`]: Full section transition state machine (`Continuous`, `NextPage`, `EvenPage`,
//!   `OddPage`), Portrait ↔ Landscape mid-document orientation switches, transitive running
//!   header/footer `link_to_previous` chain resolution, and page-number reset/format switches.
//! - [`inc_paginate`]: Incremental diff-based re-pagination bridge connecting page-checkpoint
//!   early termination with [`crate::paint::TileMask`] / [`crate::paint::TileGrid`] 256×256 dirty rectangles.

pub mod balance;
pub mod inc_paginate;
pub mod knuth_plass;
pub mod transitions;

#[cfg(test)]
mod tests;

pub use balance::{
    BalancedColumn, ColumnBalanceConfig, ColumnBalanceItem, ColumnBalanceResult,
    FacingPageJustifyResult, JustifiedBlockPlacement, VerticalJustifyBlock, VerticalJustifyConfig,
    VerticalJustifyResult, balance_columns, justify_facing_pages, justify_vertical_column,
};
pub use inc_paginate::{
    BlockVisualRect, DocumentEditSpan, IncrementalPaginatePlan, IncrementalPaginateResult,
    PageDirtyReason, PageLayoutSnapshot, PageTileDiff, diff_page_snapshots, diff_page_tiles,
    plan_incremental_repagination, repaginate_incremental,
};
pub use knuth_plass::{
    FitnessClass, INF_PENALTY, INF_RATIO, INF_STRETCH, KnuthPlassConfig, KpItem, KpLineBreak,
    KpPassUsed, KpSolution, LineSpan, LineWidthProfile, MAX_BADNESS, NEG_INF_PENALTY,
    break_lines_greedy, compute_badness, compute_line_demerits, items_from_hyphenated_words,
    items_from_word_widths, solve_knuth_plass,
};
pub use transitions::{
    BlankFillerPage, HeaderFooterSlotContent, HeaderFooterSlotKind, HeaderFooterSlotPolicy,
    PageNumberingPolicy, PageOrientation, ParityBasis, ResolvedHeaderFooterSlot,
    ResolvedPageMetrics, ResolvedSectionFurniture, SectionBreakKind, SectionHeaderFooterSpec,
    SectionTransitionMachine, SectionTransitionOutcome, SectionTransitionSpec,
    TransitionBreakOutcome, resolve_header_footer_chain,
};

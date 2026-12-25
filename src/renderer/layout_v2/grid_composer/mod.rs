//! Multi-frame magazine/newspaper page composer, column spans, duplex master inheritance,
//! and saddle-stitch booklet spread geometry (Wave 17, 100% WASM-safe).
//!
//! Modular architecture:
//! - [`frames`]: Linked text frame threading engine (`Frame A -> Frame B -> Frame C`) across
//!   arbitrary pages/rectangles with frame inset margins, vertical alignment, orphan/widow-aware
//!   splitting, cycle detection, and editor-only overflow warning markers.
//! - [`columns_adv`]: Spanning headlines (`ColumnSpan::All` / `ColumnSpan::Count(k)`) slicing
//!   2/3/4-column newspaper flows into balanced upper/lower sub-bands, split-column callouts,
//!   and dual-rail margin-note placement (`Left`, `Right`, `Outer`, `Inner`, `AutoDual`).
//! - [`master_composer`]: Multi-master-page inheritance chains (`Base Master -> Chapter Master
//!   -> Page Override`), duplex `Odd`/`Even`/`First`/`Last` slot resolution, Hancom
//!   `PageHidingFlags` suppression, and 4-plane z-layered Paint IR v2 (`SceneLayerTree`) emission.
//! - [`booklet_spread`]: Duplex facing-page spread geometry (binding gutter offset, inside/outside
//!   mirror margins, saddle-stitch creep compensation, trim/bleed/media boxes, 4-up imposition,
//!   and prepress crop mark generation).

pub mod booklet_spread;
pub mod columns_adv;
pub mod frames;
pub mod master_composer;

#[cfg(test)]
mod tests;

pub use booklet_spread::{
    BindingDirection, BleedBoxSpec, BookletSpreadConfig, CreepMode, FacingSpread, PX_PER_MM,
    PageSide, ResolvedSpreadPage, SaddleStitchSheet, build_facing_spreads,
    build_saddle_stitch_imposition, compute_sheet_creep_px, generate_crop_mark_commands, mm_to_px,
    page_side_for_index, px_to_mm, resolve_booklet_page, saddle_stitch_sheet_index,
};
pub use columns_adv::{
    ColumnBandKind, ColumnFlowItem, ColumnRuleLine, ColumnSpan, ColumnSubBand, ColumnWidthSpec,
    ComposedColumnPage, DualRailConfig, DualRailPlacementResult, FlowItemKind, MarginNoteInput,
    MarginRailSide, NewspaperGridConfig, PartialSpanMode, PlacedColumnItem, PlacedMarginNote,
    PlacedSplitSubItem, ResolvedRailSide, SplitCalloutSide, SplitColumnSpec, SplitSubItem,
    compose_newspaper_columns, place_dual_rail_margin_notes,
};
pub use frames::{
    ComposedFrame, FrameId, FrameInsets, FrameThreadResult, FrameVerticalAlign, LinkedFrameSpec,
    OverflowMarkerKind, OverflowWarningMarker, OversetRemainder, PlacedFrameBlock, PlacedFrameLine,
    ThreadedBlock, ThreadedLine, compose_sequential_frames, compose_thread, resolve_thread_order,
};
pub use master_composer::{
    ComposedMasterScene, MAX_MASTER_INHERITANCE_DEPTH, MasterDefinition, MasterElement,
    MasterElementRole, MasterId, MasterPageContext, MasterPageSlot, MasterRegistry,
    PageMasterOverride, ResolvedInheritanceChain, ResolvedMasterElement, ResolvedMasterLayerSet,
};

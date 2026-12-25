//! Flat bytecode [`DisplayList`], structural retained scene-tree diff engine,
//! analytical 3× subpixel LCD anti-aliased rasterizer, and interactive multi-page
//! print-preview / facing-page viewport layout engine (Wave 15, 100% WASM-safe).

pub mod display_list;
pub mod preview_layout;
pub mod scene_diff;
pub mod subpixel;

#[cfg(test)]
mod tests;

pub use display_list::{
    DL_FLAG_DEGENERATE, DL_FLAG_EDITOR_ONLY, DL_FLAG_HAS_BOUNDS, DL_FLAG_STATE_OP,
    DL_FLAG_UNBOUNDED, DisplayList, DisplayListStats, DlHeader, DlOpcode,
};
pub use preview_layout::{
    BookletSheetInfo, MAX_PREVIEW_ZOOM, MIN_PREVIEW_ZOOM, PageHit, PageScrollPosition, PageSize,
    PlacedPage, PreviewConfig, PreviewLayout, PreviewMode, PreviewRow, SpreadSlotSide, VisiblePage,
    ZoomMode,
};
pub use scene_diff::{
    MerkleNode, NodePath, SceneDiff, SceneDiffError, ScenePatchOp, apply_scene_patch,
    build_merkle_node, diff_scene_trees, diff_scene_trees_with_scale, hash_scene_tree,
};
pub use subpixel::{
    LCD_FIR_WEIGHTS_5TAP, SubpixelCoverageMask, SubpixelOrder, SubpixelRasterConfig,
    SubpixelSurface, blend_subpixel_rgb, filter_subpixel_row, linear_to_srgb,
    rasterize_path_subpixel, srgb_to_linear,
};

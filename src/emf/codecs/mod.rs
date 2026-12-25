//! AutoCAD DXF importer, PDF vector-to-Paint bridge, metafile optimizer & outline cache (Wave 17).
//!
//! Modular architecture:
//! - [`dxf_import`]: Clean-room AutoCAD ASCII DXF → Paint IR v2 [`crate::paint::SceneLayerTree`] importer
//!   (ACI 256-color table, layers/linetypes, `BLOCKS`/`INSERT` affine instances, `LWPOLYLINE` bulge arcs,
//!   analytical `CIRCLE`/`ARC`/`ELLIPSE`, Cox-de Boor `SPLINE`, `SOLID`, `HATCH`, `TEXT`/`MTEXT`).
//! - [`pdf_vector`]: Direct PDF content stream vector graphics → Paint IR v2 [`crate::paint::SceneLayerTree`]
//!   bridge with Y-flip page transform, CTM/clip/color/text tracking, and Paint IR validation.
//! - [`meta_opt`]: Metafile & vector scene optimizer (iterative Ramer-Douglas-Peucker simplification,
//!   collinear segment merging, duplicate vertex removal, sub-pixel culling, shared-path deduplication).
//! - [`outline_cache`]: Bit-packed arena shared vector outline cache backed by FNV-1a geometry hashing
//!   and lock-free immutable snapshots for multi-page documents.

pub mod dxf_import;
pub mod meta_opt;
pub mod outline_cache;
pub mod pdf_vector;

#[cfg(test)]
mod tests;

pub use dxf_import::{
    DxfExtents, DxfImportOptions, DxfImportResult, DxfLayer, MAX_DXF_BLOCK_DEPTH, MAX_DXF_BYTES,
    MAX_DXF_ENTITIES, MAX_SPLINE_SAMPLES, aci_to_color, append_dxf_bulge_segment,
    evaluate_bspline_de_boor, parse_dxf_bytes_to_scene, parse_dxf_to_scene, parse_dxf_with_options,
};
pub use meta_opt::{
    MetaOptConfig, MetaOptReport, dedup_consecutive_vertices, douglas_peucker,
    douglas_peucker_closed, merge_collinear_segments, optimize_metafile_scene, optimize_path_cmds,
    optimize_scene_vector_geometry, optimize_vector_path,
};
pub use outline_cache::{
    DEFAULT_QUANTIZE_SCALE, FrozenOutlineArena, OutlineCache, OutlineCacheStats, OutlineEntryMeta,
    OutlineFlags, OutlineHandle, hash_path_cmds_fnv1a, hash_vector_path_fnv1a,
};
pub use pdf_vector::{
    MAX_PDF_GSTATE_DEPTH, MAX_PDF_VECTOR_OPS, MAX_PDF_VECTOR_STREAM_BYTES, PdfTextAdjustment,
    PdfVectorOp, PdfVectorOptions, page_y_flip_transform, parse_pdf_content_ops, pdf_ops_to_scene,
    pdf_ops_to_scene_with_options, pdf_page_to_scene, pdf_stream_to_scene,
};

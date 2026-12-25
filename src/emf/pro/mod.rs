//! Pro-grade vector & GDI engines for EMF/WMF pipelines (Wave 16):
//! - [`svg_import`]: Clean-room SVG 1.1 → Paint IR v2 (`SceneLayerTree` + `ResourceArena`) importer.
//! - [`rop_engine`]: Complete 256-opcode MS-GDI ternary ROP3 bit-parallel `u64` SWAR engine.
//! - [`gdi_regions`]: Canonical Y-X scanline-band `GdiRegion` boolean algebra & hit-testing.
//! - [`eps_subset`]: Clean-room EPS / PostScript vector path & binary DOS EPS importer.

pub mod eps_subset;
pub mod gdi_regions;
pub mod rop_engine;
pub mod svg_import;

#[cfg(test)]
mod tests;

pub use eps_subset::{
    DOS_EPS_HEADER_LEN, DOS_EPS_MAGIC, DosEpsHeader, EpsBoundingBox, EpsImportResult,
    build_dos_eps, extract_eps_postscript, import_eps_bytes, import_eps_str, is_dos_eps, is_eps,
    parse_dos_eps_header,
};
pub use gdi_regions::{
    GdiRegion, RegionBand, RegionCombineMode, RegionComplexity, RegionRect, XSpan,
};
pub use rop_engine::{
    ROP3_BLACKNESS, ROP3_DSTCOPY, ROP3_DSTINVERT, ROP3_MERGECOPY, ROP3_MERGEPAINT, ROP3_NOTSRCCOPY,
    ROP3_NOTSRCERASE, ROP3_PATCOPY, ROP3_PATINVERT, ROP3_PATPAINT, ROP3_SRCAND, ROP3_SRCCOPY,
    ROP3_SRCERASE, ROP3_SRCINVERT, ROP3_SRCPAINT, ROP3_WHITENESS, Rop3Kernel, apply_rop3_buffer,
    apply_rop3_solid_pattern_rgba, eval_rop3_u8, eval_rop3_u64, rop3_index_from_gdi_dword,
    rop3_uses_dest, rop3_uses_pattern, rop3_uses_source,
};
pub use svg_import::{
    SvgImportOptions, SvgImportResult, append_svg_elliptical_arc, import_svg_bytes, import_svg_str,
    import_svg_with_options, parse_svg_color, parse_svg_length, parse_svg_path_d,
    parse_svg_transform,
};

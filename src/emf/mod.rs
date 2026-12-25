//! Clean-room Windows Metafile (`[MS-WMF]`), Enhanced Metafile (`[MS-EMF]`),
//! and EMF+ (`[MS-EMFPLUS]`) binary graphics engines.
//!
//! Modular architecture:
//! - [`gdi`]: Shared 2D affine `Matrix2D`, `GdiDcState`/`GdiDcStack`, all 8 mapping modes,
//!   stock objects, clipping, and GDI charset text decoders.
//! - [`dib`]: Complete DIB decoder (`CORE`/`INFO`/`V4`/`V5`, 1..32-bpp, RLE8/RLE4/BITFIELDS),
//!   PNG encoder/cache, `AlphaBlend`/`TransparentBlt`, and `ROP3` `SRCAND`+`SRCPAINT` compositor.
//! - [`path`]: Stateful `PathEngine` + analytical cubic Bezier geometry builders.
//! - [`render`]: Unified `PaintSink`, structured `MetafileScene` IR, `PaintOp` emission, and SVG 1.1 exporter.
//! - [`wmf`]: Deep 16-bit MS-WMF engine (~70 opcodes).
//! - [`emf_parser`]: Deep 32-bit MS-EMF engine (~100 opcodes).
//! - [`emf_plus`]: Deep MS-EMF+ (`EMR_COMMENT` `"EMF+"`) engine with fail-closed `GetDC` fallback.

pub mod codecs;
pub mod dib;
pub mod emf_parser;
pub mod emf_plus;
pub mod gdi;
pub mod path;
pub mod pro;
pub mod render;
pub mod wmf;

#[cfg(test)]
mod tests;

pub use render::{MetafileElement, MetafileScene, SceneFill, SceneStroke, render_scene_to_svg};
pub use wmf::{build_sample_wmf, is_wmf, parse_wmf_to_ops, parse_wmf_to_scene, parse_wmf_to_svg};

use crate::emf::emf_parser::{
    EMR_CREATEBRUSHINDIRECT, EMR_ELLIPSE, EMR_EOF, EMR_HEADER, EMR_RECTANGLE, EMR_SELECTOBJECT,
};
use crate::emf::gdi::read_u32_le;
use crate::error::{Hwp2xError, Result};
use crate::paint::PaintOp;
use crate::units::ColorRef;

/// Parse an EMF (or dual-mode EMF+) binary buffer into a structured [`MetafileScene`].
pub fn parse_emf_to_scene(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<MetafileScene> {
    emf_parser::parse_emf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)
}

/// Clean-room Windows Enhanced Metafile (EMF / EMF+) binary parser converting vector and
/// raster records into `PaintOp`s.
pub fn parse_emf_to_ops(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<Vec<PaintOp>> {
    Ok(parse_emf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)?.into_paint_ops())
}

/// Parse an EMF (or dual-mode EMF+) binary buffer directly into a standalone SVG 1.1 document.
pub fn parse_emf_to_svg(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<String> {
    Ok(parse_emf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)?.to_svg())
}

/// Build a valid minimal EMF vector sample (rectangle + ellipse) for testing.
pub fn build_sample_emf() -> Vec<u8> {
    let mut out = Vec::new();
    // EMR_HEADER (88 bytes)
    let mut hdr = vec![0u8; 88];
    hdr[0..4].copy_from_slice(&EMR_HEADER.to_le_bytes());
    hdr[4..8].copy_from_slice(&88u32.to_le_bytes());
    hdr[8..12].copy_from_slice(&0i32.to_le_bytes());
    hdr[12..16].copy_from_slice(&0i32.to_le_bytes());
    hdr[16..20].copy_from_slice(&200i32.to_le_bytes());
    hdr[20..24].copy_from_slice(&100i32.to_le_bytes());
    hdr[40..44].copy_from_slice(b" EMF");
    out.extend_from_slice(&hdr);

    // EMR_CREATEBRUSHINDIRECT (handle 1, solid light blue)
    let mut br = vec![0u8; 24];
    br[0..4].copy_from_slice(&EMR_CREATEBRUSHINDIRECT.to_le_bytes());
    br[4..8].copy_from_slice(&24u32.to_le_bytes());
    br[8..12].copy_from_slice(&1u32.to_le_bytes());
    br[12..16].copy_from_slice(&0u32.to_le_bytes());
    br[16..20].copy_from_slice(&ColorRef::rgb(219, 234, 254).to_hwp_bgr().to_le_bytes());
    out.extend_from_slice(&br);

    // EMR_SELECTOBJECT (handle 1)
    let mut sel = vec![0u8; 12];
    sel[0..4].copy_from_slice(&EMR_SELECTOBJECT.to_le_bytes());
    sel[4..8].copy_from_slice(&12u32.to_le_bytes());
    sel[8..12].copy_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&sel);

    // EMR_RECTANGLE (10, 10, 190, 90)
    let mut rect = vec![0u8; 24];
    rect[0..4].copy_from_slice(&EMR_RECTANGLE.to_le_bytes());
    rect[4..8].copy_from_slice(&24u32.to_le_bytes());
    rect[8..12].copy_from_slice(&10i32.to_le_bytes());
    rect[12..16].copy_from_slice(&10i32.to_le_bytes());
    rect[16..20].copy_from_slice(&190i32.to_le_bytes());
    rect[20..24].copy_from_slice(&90i32.to_le_bytes());
    out.extend_from_slice(&rect);

    // EMR_ELLIPSE (60, 20, 140, 80)
    let mut ell = vec![0u8; 24];
    ell[0..4].copy_from_slice(&EMR_ELLIPSE.to_le_bytes());
    ell[4..8].copy_from_slice(&24u32.to_le_bytes());
    ell[8..12].copy_from_slice(&60i32.to_le_bytes());
    ell[12..16].copy_from_slice(&20i32.to_le_bytes());
    ell[16..20].copy_from_slice(&140i32.to_le_bytes());
    ell[20..24].copy_from_slice(&80i32.to_le_bytes());
    out.extend_from_slice(&ell);

    // EMR_EOF (20 bytes)
    let mut eof = vec![0u8; 20];
    eof[0..4].copy_from_slice(&EMR_EOF.to_le_bytes());
    eof[4..8].copy_from_slice(&20u32.to_le_bytes());
    eof[16..20].copy_from_slice(&20u32.to_le_bytes());
    out.extend_from_slice(&eof);
    out
}

/// Returns `true` if `bytes` looks like a Windows Enhanced Metafile (EMF).
pub fn is_emf(bytes: &[u8]) -> bool {
    bytes.len() >= 44 && read_u32_le(bytes, 0) == Some(EMR_HEADER) && &bytes[40..44] == b" EMF"
}

/// Auto-detect EMF vs WMF (Aldus Placeable or raw 16-bit header) and convert to [`MetafileScene`].
pub fn parse_metafile_to_scene(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<MetafileScene> {
    if is_emf(bytes) || (bytes.len() >= 88 && read_u32_le(bytes, 0) == Some(EMR_HEADER)) {
        parse_emf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)
    } else if wmf::is_wmf(bytes) {
        wmf::parse_wmf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)
    } else {
        Err(Hwp2xError::InvalidFormat(
            "Unrecognized metafile binary (neither EMF nor WMF)".to_string(),
        ))
    }
}

/// Auto-detect EMF vs WMF (Aldus Placeable or raw 16-bit header) and convert to `PaintOp`s.
pub fn parse_metafile_to_ops(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<Vec<PaintOp>> {
    Ok(parse_metafile_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)?.into_paint_ops())
}

/// Auto-detect EMF vs WMF and export directly to SVG 1.1.
pub fn parse_metafile_to_svg(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<String> {
    Ok(parse_metafile_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)?.to_svg())
}

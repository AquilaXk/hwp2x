//! Clean-room Windows Metafile (WMF) 16-bit binary parser (`[MS-WMF]`).
//!
//! Modular architecture:
//! - [`records`]: ~70 MS-WMF opcodes, Aldus Placeable + `META_HEADER` framing, bounds lookahead, font/region decoders.
//! - [`dc`]: Lowest-free-slot GDI object table, DC Save/Restore stack, all 8 mapping modes, clipping,
//!   drawing primitives, `TextOut`/`ExtTextOut` (`Dx` + charset), DIB/ROP3 blits, and `META_ESCAPE`.

pub mod dc;
pub mod records;

pub use records::ALDUS_PLACEABLE_MAGIC;

use crate::emf::gdi::{read_u16_le, read_u32_le};
use crate::emf::render::MetafileScene;
use crate::emf::wmf::dc::WmfPlayer;
use crate::emf::wmf::records::{
    META_CREATEBRUSHINDIRECT, META_CREATEPENINDIRECT, META_ELLIPSE, META_EOF, META_LINETO,
    META_MOVETO, META_POLYGON, META_POLYLINE, META_RECTANGLE, META_SELECTOBJECT, META_SETWINDOWEXT,
    META_SETWINDOWORG, parse_wmf_headers, scan_initial_bounds,
};
use crate::error::Result;
use crate::paint::PaintOp;
use crate::units::ColorRef;

/// Returns `true` if `bytes` begins with an Aldus Placeable WMF header or a standard WMF `META_HEADER`.
pub fn is_wmf(bytes: &[u8]) -> bool {
    if bytes.len() >= 40 && read_u32_le(bytes, 0) == Some(ALDUS_PLACEABLE_MAGIC) {
        return true;
    }
    if bytes.len() >= 18 {
        let meta_type = read_u16_le(bytes, 0).unwrap_or(0);
        let hdr_words = read_u16_le(bytes, 2).unwrap_or(0);
        let version = read_u16_le(bytes, 4).unwrap_or(0);
        return (meta_type == 1 || meta_type == 2)
            && hdr_words == 9
            && (version == 0x0100 || version == 0x0300);
    }
    false
}

/// Parse a 16-bit Windows Metafile into a structured [`MetafileScene`].
pub fn parse_wmf_to_scene(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<MetafileScene> {
    parse_wmf_to_scene_with_depth(bytes, dest_x, dest_y, dest_w, dest_h, 0)
}

pub(crate) fn parse_wmf_to_scene_with_depth(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
    recursion_depth: u8,
) -> Result<MetafileScene> {
    let hdr = parse_wmf_headers(bytes)?;

    let mut initial_bounds = None;
    let mut has_placeable = false;
    if let Some(aldus) = hdr.aldus {
        let bw = f64::from(aldus.right) - f64::from(aldus.left);
        let bh = f64::from(aldus.bottom) - f64::from(aldus.top);
        if bw.abs() > 1e-6 && bh.abs() > 1e-6 {
            initial_bounds = Some((f64::from(aldus.left), f64::from(aldus.top), bw, bh));
            has_placeable = true;
        }
    }

    if initial_bounds.is_none() {
        initial_bounds = scan_initial_bounds(bytes, hdr.records_start);
    }

    let mut player = WmfPlayer::new(
        dest_x,
        dest_y,
        dest_w,
        dest_h,
        initial_bounds,
        has_placeable,
        recursion_depth,
    );
    player.play(bytes, hdr.records_start);
    Ok(player.finish())
}

/// Parse a 16-bit Windows Metafile (Aldus Placeable or raw `META_HEADER`) into `PaintOp`s
/// mapped into `(dest_x, dest_y, dest_w, dest_h)`.
pub fn parse_wmf_to_ops(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<Vec<PaintOp>> {
    Ok(parse_wmf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)?.into_paint_ops())
}

/// Parse a 16-bit Windows Metafile directly into a standalone SVG 1.1 document.
pub fn parse_wmf_to_svg(
    bytes: &[u8],
    dest_x: f64,
    dest_y: f64,
    dest_w: f64,
    dest_h: f64,
) -> Result<String> {
    Ok(parse_wmf_to_scene(bytes, dest_x, dest_y, dest_w, dest_h)?.to_svg())
}

/// Build a valid clean-room Aldus Placeable WMF sample exercising window org/ext,
/// pen/brush creation + selection, rectangle, ellipse, line, polygon, and polyline.
pub fn build_sample_wmf() -> Vec<u8> {
    let mut records = Vec::new();
    let mut max_rec_words = 3u32;

    let push_rec = |buf: &mut Vec<u8>, max_w: &mut u32, func: u16, params: &[u8]| {
        let words = 3 + (params.len() / 2) as u32;
        if words > *max_w {
            *max_w = words;
        }
        buf.extend_from_slice(&words.to_le_bytes());
        buf.extend_from_slice(&func.to_le_bytes());
        buf.extend_from_slice(params);
    };

    // META_SETWINDOWORG (0, 0) -> (y=0, x=0)
    push_rec(
        &mut records,
        &mut max_rec_words,
        META_SETWINDOWORG,
        &[0, 0, 0, 0],
    );
    // META_SETWINDOWEXT (w=200, h=100) -> (y=100, x=200)
    let mut ext = Vec::new();
    ext.extend_from_slice(&100i16.to_le_bytes());
    ext.extend_from_slice(&200i16.to_le_bytes());
    push_rec(&mut records, &mut max_rec_words, META_SETWINDOWEXT, &ext);

    // Object 0: META_CREATEBRUSHINDIRECT (solid light blue)
    let mut br = Vec::new();
    br.extend_from_slice(&0u16.to_le_bytes()); // BS_SOLID
    br.extend_from_slice(&ColorRef::rgb(219, 234, 254).to_hwp_bgr().to_le_bytes());
    br.extend_from_slice(&0u16.to_le_bytes());
    push_rec(
        &mut records,
        &mut max_rec_words,
        META_CREATEBRUSHINDIRECT,
        &br,
    );

    // Object 1: META_CREATEPENINDIRECT (solid navy, width 2)
    let mut pen = Vec::new();
    pen.extend_from_slice(&0u16.to_le_bytes()); // PS_SOLID
    pen.extend_from_slice(&2i16.to_le_bytes()); // width x
    pen.extend_from_slice(&0i16.to_le_bytes()); // width y
    pen.extend_from_slice(&ColorRef::rgb(30, 58, 138).to_hwp_bgr().to_le_bytes());
    push_rec(
        &mut records,
        &mut max_rec_words,
        META_CREATEPENINDIRECT,
        &pen,
    );

    // META_SELECTOBJECT(0) and META_SELECTOBJECT(1)
    push_rec(
        &mut records,
        &mut max_rec_words,
        META_SELECTOBJECT,
        &0u16.to_le_bytes(),
    );
    push_rec(
        &mut records,
        &mut max_rec_words,
        META_SELECTOBJECT,
        &1u16.to_le_bytes(),
    );

    // META_RECTANGLE (left=10, top=10, right=190, bottom=90) -> bottom, right, top, left
    let mut rect = Vec::new();
    rect.extend_from_slice(&90i16.to_le_bytes());
    rect.extend_from_slice(&190i16.to_le_bytes());
    rect.extend_from_slice(&10i16.to_le_bytes());
    rect.extend_from_slice(&10i16.to_le_bytes());
    push_rec(&mut records, &mut max_rec_words, META_RECTANGLE, &rect);

    // META_ELLIPSE (left=60, top=20, right=140, bottom=80)
    let mut ell = Vec::new();
    ell.extend_from_slice(&80i16.to_le_bytes());
    ell.extend_from_slice(&140i16.to_le_bytes());
    ell.extend_from_slice(&20i16.to_le_bytes());
    ell.extend_from_slice(&60i16.to_le_bytes());
    push_rec(&mut records, &mut max_rec_words, META_ELLIPSE, &ell);

    // META_MOVETO (10, 10) + META_LINETO (190, 90)
    let mut mv = Vec::new();
    mv.extend_from_slice(&10i16.to_le_bytes()); // y
    mv.extend_from_slice(&10i16.to_le_bytes()); // x
    push_rec(&mut records, &mut max_rec_words, META_MOVETO, &mv);
    let mut ln = Vec::new();
    ln.extend_from_slice(&90i16.to_le_bytes()); // y
    ln.extend_from_slice(&190i16.to_le_bytes()); // x
    push_rec(&mut records, &mut max_rec_words, META_LINETO, &ln);

    // META_POLYGON (triangle: (20,80), (40,20), (60,80))
    let mut poly = Vec::new();
    poly.extend_from_slice(&3i16.to_le_bytes());
    for (x, y) in [(20i16, 80i16), (40, 20), (60, 80)] {
        poly.extend_from_slice(&x.to_le_bytes());
        poly.extend_from_slice(&y.to_le_bytes());
    }
    push_rec(&mut records, &mut max_rec_words, META_POLYGON, &poly);

    // META_POLYLINE ((150,20), (180,50), (150,80))
    let mut pline = Vec::new();
    pline.extend_from_slice(&3i16.to_le_bytes());
    for (x, y) in [(150i16, 20i16), (180, 50), (150, 80)] {
        pline.extend_from_slice(&x.to_le_bytes());
        pline.extend_from_slice(&y.to_le_bytes());
    }
    push_rec(&mut records, &mut max_rec_words, META_POLYLINE, &pline);

    // META_EOF
    push_rec(&mut records, &mut max_rec_words, META_EOF, &[]);

    // Standard 18-byte META_HEADER
    let total_words = 9 + (records.len() / 2) as u32;
    let mut meta_hdr = Vec::with_capacity(18);
    meta_hdr.extend_from_slice(&1u16.to_le_bytes()); // MEMORYMETAFILE
    meta_hdr.extend_from_slice(&9u16.to_le_bytes()); // HeaderSize = 9 words
    meta_hdr.extend_from_slice(&0x0300u16.to_le_bytes()); // Version 3.0
    meta_hdr.extend_from_slice(&total_words.to_le_bytes());
    meta_hdr.extend_from_slice(&2u16.to_le_bytes()); // NumberOfObjects
    meta_hdr.extend_from_slice(&max_rec_words.to_le_bytes());
    meta_hdr.extend_from_slice(&0u16.to_le_bytes());

    // 22-byte Aldus Placeable Metafile Header
    let mut aldus = Vec::with_capacity(22);
    aldus.extend_from_slice(&ALDUS_PLACEABLE_MAGIC.to_le_bytes());
    aldus.extend_from_slice(&0u16.to_le_bytes()); // hMF
    aldus.extend_from_slice(&0i16.to_le_bytes()); // left
    aldus.extend_from_slice(&0i16.to_le_bytes()); // top
    aldus.extend_from_slice(&200i16.to_le_bytes()); // right
    aldus.extend_from_slice(&100i16.to_le_bytes()); // bottom
    aldus.extend_from_slice(&1440u16.to_le_bytes()); // inch
    aldus.extend_from_slice(&0u32.to_le_bytes()); // reserved
    let mut checksum = 0u16;
    for chunk in aldus.as_chunks::<2>().0 {
        checksum ^= u16::from_le_bytes(*chunk);
    }
    aldus.extend_from_slice(&checksum.to_le_bytes());

    let mut out = Vec::with_capacity(aldus.len() + meta_hdr.len() + records.len());
    out.extend_from_slice(&aldus);
    out.extend_from_slice(&meta_hdr);
    out.extend_from_slice(&records);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_wmf_aldus_header_and_all_primitives_parse() {
        let wmf = build_sample_wmf();
        assert!(is_wmf(&wmf));
        assert_eq!(read_u32_le(&wmf, 0), Some(ALDUS_PLACEABLE_MAGIC));

        let ops = parse_wmf_to_ops(&wmf, 10.0, 20.0, 200.0, 100.0).unwrap();
        assert!(
            ops.iter().any(|op| matches!(op, PaintOp::FillRect { .. })),
            "missing FillRect from META_RECTANGLE"
        );
        assert!(
            ops.iter()
                .any(|op| matches!(op, PaintOp::DrawEllipse { .. })),
            "missing DrawEllipse from META_ELLIPSE"
        );
        assert!(
            ops.iter()
                .any(|op| matches!(op, PaintOp::StrokeLine { .. })),
            "missing StrokeLine from META_MOVETO/META_LINETO"
        );
        assert!(
            ops.iter().any(|op| matches!(op, PaintOp::FillPath { .. })),
            "missing FillPath from META_POLYGON"
        );
        let stroke_paths = ops
            .iter()
            .filter(|op| matches!(op, PaintOp::StrokePath { .. }))
            .count();
        assert!(
            stroke_paths >= 3,
            "expected rect + polygon + polyline strokes"
        );
    }

    #[test]
    fn raw_wmf_without_aldus_header_and_object_reuse() {
        let wmf = build_sample_wmf();
        let raw = &wmf[22..];
        assert!(is_wmf(raw));
        let ops = parse_wmf_to_ops(raw, 0.0, 0.0, 400.0, 200.0).unwrap();
        assert!(ops.len() >= 6);
        let ell = ops
            .iter()
            .find_map(|op| match op {
                PaintOp::DrawEllipse { cx, cy, rx, ry, .. } => Some((*cx, *cy, *rx, *ry)),
                _ => None,
            })
            .unwrap();
        assert!((ell.0 - 200.0).abs() < 1e-6);
        assert!((ell.1 - 100.0).abs() < 1e-6);
        assert!((ell.2 - 80.0).abs() < 1e-6);
        assert!((ell.3 - 60.0).abs() < 1e-6);
    }

    #[test]
    fn malformed_wmf_rejected_cleanly() {
        assert!(!is_wmf(b"not a wmf"));
        assert!(parse_wmf_to_ops(b"short", 0.0, 0.0, 100.0, 100.0).is_err());
    }
}

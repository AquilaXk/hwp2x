//! Deep E2E integration regression suite for:
//! 1. MS-WMF 16-bit metafile playback (`hwp2x::emf::wmf`)
//! 2. MS-EMF 32-bit & MS-EMF+ (`EMR_COMMENT`) graphics engines (`hwp2x::emf`)
//! 3. OOXML DrawingML & Hancom OLE chart engine (`hwp2x::ooxml_chart`)

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use hwp2x::DocumentCore;
use hwp2x::emf::dib::{
    BI_RGB, BI_RLE8, ROP3_BLACKNESS, ROP3_PATCOPY, ROP3_SRCAND, ROP3_SRCCOPY, ROP3_SRCPAINT,
    ROP3_WHITENESS, decode_dib,
};
use hwp2x::emf::emf_parser::{
    EMR_ABORTPATH, EMR_ALPHABLEND, EMR_BEGINPATH, EMR_CLOSEFIGURE, EMR_COMMENT,
    EMR_CREATEBRUSHINDIRECT, EMR_CREATEPEN, EMR_ELLIPSE, EMR_ENDPATH, EMR_EOF,
    EMR_EXTSELECTCLIPRGN, EMR_EXTTEXTOUTW, EMR_FILLPATH, EMR_FLATTENPATH, EMR_GRADIENTFILL,
    EMR_HEADER, EMR_LINETO, EMR_MODIFYWORLDTRANSFORM, EMR_MOVETOEX, EMR_POLYBEZIER,
    EMR_POLYBEZIER16, EMR_POLYBEZIERTO, EMR_POLYBEZIERTO16, EMR_POLYGON, EMR_RECTANGLE,
    EMR_RESTOREDC, EMR_SAVEDC, EMR_SELECTCLIPPATH, EMR_SELECTOBJECT, EMR_SETWORLDTRANSFORM,
    EMR_STROKEANDFILLPATH, EMR_STROKEPATH,
};
use hwp2x::emf::emf_plus::{
    EMFPLUS_BEGINCONTAINERNOPARAMS, EMFPLUS_DRAWPATH, EMFPLUS_DRAWSTRING, EMFPLUS_ENDCONTAINER,
    EMFPLUS_EOF, EMFPLUS_FILLPATH, EMFPLUS_FILLRECTS, EMFPLUS_GETDC, EMFPLUS_HEADER,
    EMFPLUS_OBJECT, EMFPLUS_RESETCLIP, EMFPLUS_RESETWORLDTRANSFORM, EMFPLUS_RESTORE,
    EMFPLUS_ROTATEWORLDTRANSFORM, EMFPLUS_SAVE, EMFPLUS_SCALEWORLDTRANSFORM, EMFPLUS_SETCLIPRECT,
    EMFPLUS_SETWORLDTRANSFORM, EMFPLUS_SIGNATURE, EMFPLUS_TRANSLATEWORLDTRANSFORM,
    try_parse_emf_plus,
};
use hwp2x::emf::gdi::PolyFillMode;
use hwp2x::emf::wmf::records::{
    ALDUS_PLACEABLE_MAGIC, ESCAPE_BEGIN_PATH, ESCAPE_END_PATH, ESCAPE_MFCOMMENT, ESCAPE_SETLINECAP,
    ESCAPE_SETLINEJOIN, ESCAPE_SETMITERLIMIT, ETO_CLIPPED, ETO_OPAQUE, META_ARC, META_BITBLT,
    META_CHORD, META_CREATEBRUSHINDIRECT, META_CREATEFONTINDIRECT, META_CREATEPALETTE,
    META_CREATEPENINDIRECT, META_CREATEREGION, META_DELETEOBJECT, META_DIBBITBLT,
    META_DIBCREATEPATTERNBRUSH, META_DIBSTRETCHBLT, META_ELLIPSE, META_EOF, META_ESCAPE,
    META_EXCLUDECLIPRECT, META_EXTTEXTOUT, META_FILLREGION, META_FRAMEREGION,
    META_INTERSECTCLIPRECT, META_INVERTREGION, META_LINETO, META_MOVETO, META_OFFSETCLIPRGN,
    META_OFFSETVIEWPORTORG, META_OFFSETWINDOWORG, META_PAINTREGION, META_PATBLT, META_PIE,
    META_POLYGON, META_POLYLINE, META_POLYPOLYGON, META_REALIZEPALETTE, META_RECTANGLE,
    META_RESIZEPALETTE, META_RESTOREDC, META_ROUNDRECT, META_SAVEDC, META_SCALEVIEWPORTEXT,
    META_SCALEWINDOWEXT, META_SELECTCLIPREGION, META_SELECTOBJECT, META_SELECTPALETTE,
    META_SETBKCOLOR, META_SETBKMODE, META_SETDIBTODEV, META_SETLAYOUT, META_SETMAPMODE,
    META_SETPALENTRIES, META_SETPIXEL, META_SETPOLYFILLMODE, META_SETROP2, META_SETSTRETCHBLTMODE,
    META_SETTEXTALIGN, META_SETTEXTCHAREXTRA, META_SETTEXTCOLOR, META_SETTEXTJUSTIFICATION,
    META_SETVIEWPORTEXT, META_SETVIEWPORTORG, META_SETWINDOWEXT, META_SETWINDOWORG,
    META_STRETCHBLT, META_STRETCHDIB, META_TEXTOUT, WMFC_COMMENT_SIGNATURE, parse_wmf_headers,
    scan_initial_bounds,
};
use hwp2x::emf::{
    MetafileElement, SceneFill, build_sample_emf, build_sample_wmf, is_emf, is_wmf,
    parse_emf_to_ops, parse_emf_to_scene, parse_metafile_to_ops, parse_wmf_to_ops,
    parse_wmf_to_scene,
};
use hwp2x::ooxml_chart::layout::resolve_axis_bindings;
use hwp2x::ooxml_chart::{
    AxisPos, AxisSpec, ChartFamily, ChartTheme, ChartXmlPatch, ColorSource, ColorSpec,
    ColorTransform, DispUnitBuiltIn, ErrorBarDir, ErrorBarSpec, ErrorBarType, ErrorBarValType,
    TrendlineKind, TrendlineSpec, apply_color_transforms, compute_chart_layout, compute_error_bars,
    extract_chart_from_ole, fit_trendline, format_excel_number, format_excel_number_with_epoch,
    hsl_to_rgb, parse_chart_model, parse_legacy_vt_chart_contents, patch_chart_xml_values,
    render_chart_model, render_chart_to_svg, rgb_to_hsl, scan_chart_xml_spans, solve_axis_scale,
};
use hwp2x::paint::{
    HatchStyle, PAINT_IR_SCHEMA_VERSION, PageLayerTree, PaintLayer, PaintOp, PathCmd, ReplayPlane,
};
use hwp2x::parser;
use hwp2x::renderer::png;
use hwp2x::units::ColorRef;

// ============================================================================
// Shared Binary Builders & Raster Verification Helpers
// ============================================================================

fn push_wmf_rec(buf: &mut Vec<u8>, func: u16, params: &[u8]) {
    let mut padded = params.to_vec();
    if padded.len() % 2 == 1 {
        padded.push(0);
    }
    let words = 3 + (padded.len() / 2) as u32;
    buf.extend_from_slice(&words.to_le_bytes());
    buf.extend_from_slice(&func.to_le_bytes());
    buf.extend_from_slice(&padded);
}

fn build_wmf_meta_header(records: &[u8], num_objects: u16) -> Vec<u8> {
    let total_words = 9 + (records.len() / 2) as u32;
    let mut hdr = Vec::with_capacity(18);
    hdr.extend_from_slice(&1u16.to_le_bytes()); // MEMORYMETAFILE
    hdr.extend_from_slice(&9u16.to_le_bytes()); // 9 words = 18 bytes
    hdr.extend_from_slice(&0x0300u16.to_le_bytes()); // Windows 3.0
    hdr.extend_from_slice(&total_words.to_le_bytes());
    hdr.extend_from_slice(&num_objects.to_le_bytes());
    hdr.extend_from_slice(&128u32.to_le_bytes()); // max record size
    hdr.extend_from_slice(&0u16.to_le_bytes());
    hdr
}

fn build_aldus_header(left: i16, top: i16, right: i16, bottom: i16, inch: u16) -> Vec<u8> {
    let mut aldus = Vec::with_capacity(22);
    aldus.extend_from_slice(&ALDUS_PLACEABLE_MAGIC.to_le_bytes());
    aldus.extend_from_slice(&0u16.to_le_bytes()); // hMF
    aldus.extend_from_slice(&left.to_le_bytes());
    aldus.extend_from_slice(&top.to_le_bytes());
    aldus.extend_from_slice(&right.to_le_bytes());
    aldus.extend_from_slice(&bottom.to_le_bytes());
    aldus.extend_from_slice(&inch.to_le_bytes());
    aldus.extend_from_slice(&0u32.to_le_bytes()); // reserved
    let mut checksum = 0u16;
    for chunk in aldus.as_chunks::<2>().0 {
        checksum ^= u16::from_le_bytes(*chunk);
    }
    aldus.extend_from_slice(&checksum.to_le_bytes());
    aldus
}

fn wrap_wmf(records: &[u8], left: i16, top: i16, right: i16, bottom: i16) -> Vec<u8> {
    let mut recs = records.to_vec();
    push_wmf_rec(&mut recs, META_EOF, &[]);
    let aldus = build_aldus_header(left, top, right, bottom, 1440);
    let meta_hdr = build_wmf_meta_header(&recs, 32);
    let mut out = Vec::with_capacity(aldus.len() + meta_hdr.len() + recs.len());
    out.extend_from_slice(&aldus);
    out.extend_from_slice(&meta_hdr);
    out.extend_from_slice(&recs);
    out
}

fn wrap_raw_wmf(records: &[u8]) -> Vec<u8> {
    let mut recs = records.to_vec();
    push_wmf_rec(&mut recs, META_EOF, &[]);
    let meta_hdr = build_wmf_meta_header(&recs, 16);
    let mut out = Vec::with_capacity(meta_hdr.len() + recs.len());
    out.extend_from_slice(&meta_hdr);
    out.extend_from_slice(&recs);
    out
}

fn wmf_brush_params(style: u16, color: ColorRef, hatch: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(8);
    b.extend_from_slice(&style.to_le_bytes());
    b.extend_from_slice(&color.to_hwp_bgr().to_le_bytes());
    b.extend_from_slice(&hatch.to_le_bytes());
    b
}

fn wmf_pen_params(style: u16, width: i16, color: ColorRef) -> Vec<u8> {
    let mut p = Vec::with_capacity(10);
    p.extend_from_slice(&style.to_le_bytes());
    p.extend_from_slice(&width.to_le_bytes());
    p.extend_from_slice(&0i16.to_le_bytes());
    p.extend_from_slice(&color.to_hwp_bgr().to_le_bytes());
    p
}

fn wmf_rect_params(left: i16, top: i16, right: i16, bottom: i16) -> Vec<u8> {
    let mut r = Vec::with_capacity(8);
    // WMF parameter order: bottom, right, top, left
    for v in [bottom, right, top, left] {
        r.extend_from_slice(&v.to_le_bytes());
    }
    r
}

fn push_emf_rec(buf: &mut Vec<u8>, rtype: u32, body: &[u8]) {
    let mut padded = body.to_vec();
    while !padded.len().is_multiple_of(4) {
        padded.push(0);
    }
    let size = (8 + padded.len()) as u32;
    buf.extend_from_slice(&rtype.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&padded);
}

fn build_emf_header(
    bounds: (i32, i32, i32, i32),
    frame: (i32, i32, i32, i32),
    dev: (i32, i32),
    mm: (i32, i32),
) -> Vec<u8> {
    let mut hdr = vec![0u8; 88];
    hdr[0..4].copy_from_slice(&EMR_HEADER.to_le_bytes());
    hdr[4..8].copy_from_slice(&88u32.to_le_bytes());
    hdr[8..12].copy_from_slice(&bounds.0.to_le_bytes());
    hdr[12..16].copy_from_slice(&bounds.1.to_le_bytes());
    hdr[16..20].copy_from_slice(&bounds.2.to_le_bytes());
    hdr[20..24].copy_from_slice(&bounds.3.to_le_bytes());
    hdr[24..28].copy_from_slice(&frame.0.to_le_bytes());
    hdr[28..32].copy_from_slice(&frame.1.to_le_bytes());
    hdr[32..36].copy_from_slice(&frame.2.to_le_bytes());
    hdr[36..40].copy_from_slice(&frame.3.to_le_bytes());
    hdr[40..44].copy_from_slice(b" EMF");
    hdr[44..48].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    hdr[72..76].copy_from_slice(&dev.0.to_le_bytes());
    hdr[76..80].copy_from_slice(&dev.1.to_le_bytes());
    hdr[80..84].copy_from_slice(&mm.0.to_le_bytes());
    hdr[84..88].copy_from_slice(&mm.1.to_le_bytes());
    hdr
}

fn push_emf_eof(buf: &mut Vec<u8>) {
    let mut body = vec![0u8; 12];
    body[8..12].copy_from_slice(&20u32.to_le_bytes());
    push_emf_rec(buf, EMR_EOF, &body);
}

fn push_emf_brush(buf: &mut Vec<u8>, handle: u32, style: u32, color: ColorRef, hatch: u32) {
    let mut b = Vec::with_capacity(16);
    b.extend_from_slice(&handle.to_le_bytes());
    b.extend_from_slice(&style.to_le_bytes());
    b.extend_from_slice(&color.to_hwp_bgr().to_le_bytes());
    b.extend_from_slice(&hatch.to_le_bytes());
    push_emf_rec(buf, EMR_CREATEBRUSHINDIRECT, &b);
}

fn push_emf_pen(buf: &mut Vec<u8>, handle: u32, style: u32, width: i32, color: ColorRef) {
    let mut p = Vec::with_capacity(20);
    p.extend_from_slice(&handle.to_le_bytes());
    p.extend_from_slice(&style.to_le_bytes());
    p.extend_from_slice(&width.to_le_bytes());
    p.extend_from_slice(&0i32.to_le_bytes());
    p.extend_from_slice(&color.to_hwp_bgr().to_le_bytes());
    push_emf_rec(buf, EMR_CREATEPEN, &p);
}

fn push_emf_rect(buf: &mut Vec<u8>, l: i32, t: i32, r: i32, b: i32) {
    let mut body = Vec::with_capacity(16);
    for v in [l, t, r, b] {
        body.extend_from_slice(&v.to_le_bytes());
    }
    push_emf_rec(buf, EMR_RECTANGLE, &body);
}

fn push_emfplus_rec(chunk: &mut Vec<u8>, rtype: u16, flags: u16, data: &[u8]) {
    let mut padded = data.to_vec();
    while !padded.len().is_multiple_of(4) {
        padded.push(0);
    }
    let size = (12 + padded.len()) as u32;
    let data_size = data.len() as u32;
    chunk.extend_from_slice(&rtype.to_le_bytes());
    chunk.extend_from_slice(&flags.to_le_bytes());
    chunk.extend_from_slice(&size.to_le_bytes());
    chunk.extend_from_slice(&data_size.to_le_bytes());
    chunk.extend_from_slice(&padded);
}

fn push_emfplus_comment(emf: &mut Vec<u8>, subrecords: &[u8]) {
    let mut body = Vec::new();
    let cb = (4 + subrecords.len()) as u32;
    body.extend_from_slice(&cb.to_le_bytes());
    body.extend_from_slice(&EMFPLUS_SIGNATURE.to_le_bytes());
    body.extend_from_slice(subrecords);
    push_emf_rec(emf, EMR_COMMENT, &body);
}

/// Build a 2x2 24-bpp bottom-up DIB (`BITMAPINFOHEADER` + stride-aligned bits).
fn make_24bpp_dib_2x2(colors_bgr: [[u8; 3]; 4]) -> (Vec<u8>, Vec<u8>) {
    let mut bmi = vec![0u8; 40];
    bmi[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi[4..8].copy_from_slice(&2i32.to_le_bytes());
    bmi[8..12].copy_from_slice(&2i32.to_le_bytes()); // bottom-up
    bmi[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi[14..16].copy_from_slice(&24u16.to_le_bytes());
    bmi[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
    let mut bits = vec![0u8; 16]; // 2*3=6 -> stride 8, 2 rows = 16
    bits[0..3].copy_from_slice(&colors_bgr[2]);
    bits[3..6].copy_from_slice(&colors_bgr[3]);
    bits[8..11].copy_from_slice(&colors_bgr[0]);
    bits[11..14].copy_from_slice(&colors_bgr[1]);
    (bmi, bits)
}

/// Build a 2x2 32-bpp top-down BGRA DIB (`biHeight = -2`).
fn make_32bpp_bgra_dib_2x2(pixels_bgra: [[u8; 4]; 4]) -> (Vec<u8>, Vec<u8>) {
    let mut bmi = vec![0u8; 40];
    bmi[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi[4..8].copy_from_slice(&2i32.to_le_bytes());
    bmi[8..12].copy_from_slice(&(-2i32).to_le_bytes()); // top-down
    bmi[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi[14..16].copy_from_slice(&32u16.to_le_bytes());
    bmi[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
    let mut bits = Vec::with_capacity(16);
    for px in pixels_bgra {
        bits.extend_from_slice(&px);
    }
    (bmi, bits)
}

/// Build a 2x2 8-bpp palettized DIB (2-entry palette, bottom-up).
fn make_8bpp_palettized_dib_2x2(
    color0_bgr: [u8; 3],
    color1_bgr: [u8; 3],
    indices_top_then_bottom: [[u8; 2]; 2],
) -> Vec<u8> {
    let mut out = vec![0u8; 40 + 8 + 8]; // header(40) + 2 RGBQUAD(8) + 2*4B rows(8)
    out[0..4].copy_from_slice(&40u32.to_le_bytes());
    out[4..8].copy_from_slice(&2i32.to_le_bytes());
    out[8..12].copy_from_slice(&2i32.to_le_bytes());
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&8u16.to_le_bytes());
    out[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
    out[32..36].copy_from_slice(&2u32.to_le_bytes()); // biClrUsed = 2
    // Palette entry 0 & 1 (RGBQUAD: B, G, R, 0)
    out[40..43].copy_from_slice(&color0_bgr);
    out[44..47].copy_from_slice(&color1_bgr);
    // Row 0 (bottom)
    out[48] = indices_top_then_bottom[1][0];
    out[49] = indices_top_then_bottom[1][1];
    // Row 1 (top)
    out[52] = indices_top_then_bottom[0][0];
    out[53] = indices_top_then_bottom[0][1];
    out
}

/// Build a 4x2 8-bpp RLE8 compressed DIB.
fn make_rle8_dib_4x2() -> Vec<u8> {
    let mut out = vec![0u8; 40 + 8];
    out[0..4].copy_from_slice(&40u32.to_le_bytes());
    out[4..8].copy_from_slice(&4i32.to_le_bytes());
    out[8..12].copy_from_slice(&2i32.to_le_bytes());
    out[12..14].copy_from_slice(&1u16.to_le_bytes());
    out[14..16].copy_from_slice(&8u16.to_le_bytes());
    out[16..20].copy_from_slice(&BI_RLE8.to_le_bytes());
    out[32..36].copy_from_slice(&2u32.to_le_bytes());
    // Entry 0: Red (BGR=0,0,255), Entry 1: Blue (BGR=255,0,0)
    out[40..43].copy_from_slice(&[0, 0, 255]);
    out[44..47].copy_from_slice(&[255, 0, 0]);
    // RLE8 payload: 4x index 0, EOL, 4x index 1, EOB
    out.extend_from_slice(&[4, 0, 0, 0, 4, 1, 0, 1]);
    out
}

/// Rasterize `PaintOp`s to PNG bytes via `PageLayerTree` and assert valid non-uniform image pixels.
fn rasterize_ops_to_png(ops: Vec<PaintOp>, width_px: f64, height_px: f64) -> Vec<u8> {
    let tree = PageLayerTree {
        schema_version: PAINT_IR_SCHEMA_VERSION,
        revision: 1,
        page_index: 0,
        width_px,
        height_px,
        layers: vec![
            PaintLayer {
                plane: ReplayPlane::Background,
                ops: vec![PaintOp::FillRect {
                    x: 0.0,
                    y: 0.0,
                    width: width_px,
                    height: height_px,
                    color: ColorRef::WHITE,
                }],
            },
            PaintLayer {
                plane: ReplayPlane::Body,
                ops,
            },
        ],
        debug_ops: Vec::new(),
        text_ir_v2: Vec::new(),
    };
    let png_bytes = png::render_page_png(&tree, 96.0).expect("render_page_png must succeed");
    assert!(
        png_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "invalid PNG signature"
    );
    png_bytes
}

/// Decode a PNG buffer and count how many pixels differ from pure white `(255, 255, 255, 255)`.
fn count_non_white_png_pixels(png_bytes: &[u8]) -> (u32, u32, usize) {
    let decoder = png_crate_decode_rgba(png_bytes);
    let non_white = decoder
        .2
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 250 || px[1] < 250 || px[2] < 250)
        .count();
    (decoder.0, decoder.1, non_white)
}

fn png_crate_decode_rgba(png_bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let mut decoder = ::png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(::png::Transformations::EXPAND | ::png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("valid PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("valid PNG frame");
    let mut rgba = Vec::with_capacity((info.width * info.height * 4) as usize);
    match info.color_type {
        ::png::ColorType::Rgba => rgba.extend_from_slice(&buf[..info.buffer_size()]),
        ::png::ColorType::Rgb => {
            for px in buf[..info.buffer_size()].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        other => panic!("unexpected PNG color type: {other:?}"),
    }
    (info.width, info.height, rgba)
}

/// Extract the first `DrawImage` PNG payload from `ops` and decode its RGBA pixels.
fn decode_first_draw_image_png(ops: &[PaintOp]) -> (u32, u32, Vec<u8>) {
    use base64::Engine as _;
    let data_b64 = ops
        .iter()
        .find_map(|op| match op {
            PaintOp::DrawImage { data_base64, .. } => Some(data_base64.as_str()),
            _ => None,
        })
        .expect("expected at least one PaintOp::DrawImage");
    let png_bytes = base64::engine::general_purpose::STANDARD
        .decode(data_b64)
        .expect("valid base64 image");
    png_crate_decode_rgba(&png_bytes)
}

// ============================================================================
// 1. MS-WMF E2E Tests
// ============================================================================

#[test]
fn wmf_aldus_placeable_checksum_validation_and_raw_fallback() {
    let mut recs = Vec::new();
    push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(10, 20, 110, 70));

    // 1. Valid Aldus Placeable header
    let valid_wmf = wrap_wmf(&recs, 0, 0, 200, 100);
    assert!(is_wmf(&valid_wmf));
    let hdr = parse_wmf_headers(&valid_wmf).expect("valid Aldus WMF header");
    let aldus = hdr.aldus.expect("Aldus header present");
    assert!(aldus.checksum_valid, "valid Aldus checksum must verify");
    assert_eq!(
        (aldus.left, aldus.top, aldus.right, aldus.bottom),
        (0, 0, 200, 100)
    );
    assert_eq!(aldus.inch, 1440);
    assert_eq!(hdr.records_start, 40);

    // 2. Corrupted Aldus checksum (flip LSB of checksum word at bytes 20..22)
    let mut bad_cksum = valid_wmf.clone();
    bad_cksum[20] ^= 0x01;
    let bad_hdr = parse_wmf_headers(&bad_cksum).expect("header still parses with invalid flag");
    assert!(
        !bad_hdr.aldus.unwrap().checksum_valid,
        "corrupted checksum must be flagged as invalid"
    );
    // Playback still works safely without panicking
    let scene = parse_wmf_to_scene(&bad_cksum, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(!scene.paint_ops.is_empty());

    // 3. Raw META_HEADER (no Aldus prefix) relying on scan_initial_bounds drawing lookahead
    let raw_wmf = wrap_raw_wmf(&recs);
    assert!(is_wmf(&raw_wmf));
    let raw_hdr = parse_wmf_headers(&raw_wmf).unwrap();
    assert!(raw_hdr.aldus.is_none());
    assert_eq!(raw_hdr.records_start, 18);
    let bounds = scan_initial_bounds(&raw_wmf, raw_hdr.records_start)
        .expect("drawing-record lookahead should infer bounds");
    assert_eq!(bounds, (10.0, 20.0, 100.0, 50.0));

    // 4. Reject invalid META_HEADER variants cleanly
    let mut bad_type = raw_wmf.clone();
    bad_type[0..2].copy_from_slice(&3u16.to_le_bytes()); // neither 1 nor 2
    assert!(parse_wmf_headers(&bad_type).is_err());

    let mut bad_hdr_words = raw_wmf.clone();
    bad_hdr_words[2..4].copy_from_slice(&5u16.to_le_bytes()); // < 9 words
    assert!(parse_wmf_headers(&bad_hdr_words).is_err());

    let mut huge_hdr_words = raw_wmf.clone();
    huge_hdr_words[2..4].copy_from_slice(&9999u16.to_le_bytes()); // exceeds buffer
    assert!(parse_wmf_headers(&huge_hdr_words).is_err());

    assert!(parse_wmf_headers(&[0u8; 10]).is_err());
}

#[test]
fn wmf_thirty_plus_opcodes_full_e2e_scene_svg_and_png() {
    let mut recs = Vec::new();

    // 1-9: Coordinate setup & viewport/window transforms (9 opcodes)
    push_wmf_rec(&mut recs, META_SETMAPMODE, &8u16.to_le_bytes()); // MM_ANISOTROPIC
    push_wmf_rec(&mut recs, META_SETWINDOWORG, &[0, 0, 0, 0]);
    let mut wext = Vec::new();
    wext.extend_from_slice(&200i16.to_le_bytes());
    wext.extend_from_slice(&400i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETWINDOWEXT, &wext);
    push_wmf_rec(&mut recs, META_OFFSETWINDOWORG, &[0, 0, 0, 0]);
    let mut s_one = Vec::new();
    for v in [1i16, 1, 1, 1] {
        s_one.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_SCALEWINDOWEXT, &s_one);
    push_wmf_rec(&mut recs, META_SETVIEWPORTORG, &[0, 0, 0, 0]);
    push_wmf_rec(&mut recs, META_SETVIEWPORTEXT, &wext);
    push_wmf_rec(&mut recs, META_OFFSETVIEWPORTORG, &[0, 0, 0, 0]);
    push_wmf_rec(&mut recs, META_SCALEVIEWPORTEXT, &s_one);

    // 10-18: Attributes (9 opcodes)
    push_wmf_rec(&mut recs, META_SETBKMODE, &2u16.to_le_bytes()); // OPAQUE
    push_wmf_rec(
        &mut recs,
        META_SETBKCOLOR,
        &ColorRef::rgb(254, 249, 195).to_hwp_bgr().to_le_bytes(),
    );
    push_wmf_rec(
        &mut recs,
        META_SETTEXTCOLOR,
        &ColorRef::rgb(15, 23, 42).to_hwp_bgr().to_le_bytes(),
    );
    push_wmf_rec(&mut recs, META_SETTEXTALIGN, &0u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETTEXTCHAREXTRA, &1i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETTEXTJUSTIFICATION, &[0, 0, 0, 0]);
    push_wmf_rec(&mut recs, META_SETPOLYFILLMODE, &2u16.to_le_bytes()); // WINDING
    push_wmf_rec(&mut recs, META_SETROP2, &13u16.to_le_bytes()); // R2_COPYPEN
    push_wmf_rec(&mut recs, META_SETSTRETCHBLTMODE, &3u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETLAYOUT, &0u32.to_le_bytes());

    // 19-28: GDI objects, palette & region lifecycle (10 opcodes)
    // Slot 0: Solid pen (width 2, navy)
    push_wmf_rec(
        &mut recs,
        META_CREATEPENINDIRECT,
        &wmf_pen_params(0, 2, ColorRef::rgb(30, 64, 175)),
    );
    // Slot 1: Solid brush (sky)
    push_wmf_rec(
        &mut recs,
        META_CREATEBRUSHINDIRECT,
        &wmf_brush_params(0, ColorRef::rgb(186, 230, 253), 0),
    );
    // Slot 2: Palette
    let mut pal = vec![0x00, 0x03, 0x01, 0x00, 255, 0, 0, 0];
    push_wmf_rec(&mut recs, META_CREATEPALETTE, &pal);
    push_wmf_rec(&mut recs, META_SELECTPALETTE, &2u16.to_le_bytes());
    pal[0..2].copy_from_slice(&0u16.to_le_bytes());
    pal[2..4].copy_from_slice(&1u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETPALENTRIES, &pal);
    push_wmf_rec(&mut recs, META_RESIZEPALETTE, &2u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_REALIZEPALETTE, &[]);
    // Slot 3: Region (1 scanline rect 10..60, 120..150)
    let mut rgn = vec![0u8; 22 + 12];
    rgn[10..12].copy_from_slice(&1u16.to_le_bytes()); // scan_count = 1
    rgn[14..16].copy_from_slice(&10i16.to_le_bytes()); // b_left
    rgn[16..18].copy_from_slice(&120i16.to_le_bytes()); // b_top
    rgn[18..20].copy_from_slice(&60i16.to_le_bytes()); // b_right
    rgn[20..22].copy_from_slice(&150i16.to_le_bytes()); // b_bottom
    rgn[22..24].copy_from_slice(&2u16.to_le_bytes()); // count = 2 coords
    rgn[24..26].copy_from_slice(&120i16.to_le_bytes()); // top
    rgn[26..28].copy_from_slice(&150i16.to_le_bytes()); // bottom
    rgn[28..30].copy_from_slice(&10i16.to_le_bytes()); // x_l
    rgn[30..32].copy_from_slice(&60i16.to_le_bytes()); // x_r
    rgn[32..34].copy_from_slice(&2u16.to_le_bytes()); // trailing count
    push_wmf_rec(&mut recs, META_CREATEREGION, &rgn);
    // Slot 4: Font ("Arial", height -14, bold 700)
    let mut font = vec![0u8; 24];
    font[0..2].copy_from_slice(&(-14i16).to_le_bytes());
    font[8..10].copy_from_slice(&700i16.to_le_bytes());
    font[18..23].copy_from_slice(b"Arial");
    push_wmf_rec(&mut recs, META_CREATEFONTINDIRECT, &font);

    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &1u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &4u16.to_le_bytes());

    // 29-36: Clipping + region painting + SaveDC/RestoreDC (8 opcodes)
    push_wmf_rec(&mut recs, META_SAVEDC, &[]);
    push_wmf_rec(
        &mut recs,
        META_INTERSECTCLIPRECT,
        &wmf_rect_params(0, 0, 390, 195),
    );
    push_wmf_rec(
        &mut recs,
        META_EXCLUDECLIPRECT,
        &wmf_rect_params(380, 185, 390, 195),
    );
    push_wmf_rec(&mut recs, META_OFFSETCLIPRGN, &[0, 0, 0, 0]);
    push_wmf_rec(&mut recs, META_FILLREGION, &[3, 0, 1, 0]);
    let mut frame_rgn = Vec::new();
    for v in [3u16, 1, 2, 2] {
        frame_rgn.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_FRAMEREGION, &frame_rgn);
    push_wmf_rec(&mut recs, META_PAINTREGION, &3u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_INVERTREGION, &3u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SELECTCLIPREGION, &3u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_RESTOREDC, &(-1i16).to_le_bytes());

    // 37-47: Vector primitives (11 opcodes)
    push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(10, 10, 90, 60));
    let mut rrect = Vec::new();
    for v in [16i16, 16, 60, 180, 10, 100] {
        rrect.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_ROUNDRECT, &rrect);
    push_wmf_rec(&mut recs, META_ELLIPSE, &wmf_rect_params(190, 10, 260, 60));
    let mut arc_p = Vec::new();
    for v in [10i16, 300, 35, 330, 60, 330, 10, 270] {
        arc_p.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_ARC, &arc_p);
    push_wmf_rec(&mut recs, META_CHORD, &arc_p);
    push_wmf_rec(&mut recs, META_PIE, &arc_p);
    push_wmf_rec(
        &mut recs,
        META_MOVETO,
        &[75i16.to_le_bytes(), 10i16.to_le_bytes()].concat(),
    );
    push_wmf_rec(
        &mut recs,
        META_LINETO,
        &[75i16.to_le_bytes(), 120i16.to_le_bytes()].concat(),
    );
    let mut poly = vec![3, 0];
    for (x, y) in [(130i16, 110i16), (160, 70), (190, 110)] {
        poly.extend_from_slice(&x.to_le_bytes());
        poly.extend_from_slice(&y.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_POLYGON, &poly);
    push_wmf_rec(&mut recs, META_POLYLINE, &poly);
    let mut ppoly = Vec::new();
    for v in [2u16, 3, 3] {
        ppoly.extend_from_slice(&v.to_le_bytes());
    }
    for (x, y) in [
        (200i16, 110i16),
        (220, 75),
        (240, 110),
        (250, 110),
        (270, 75),
        (290, 110),
    ] {
        ppoly.extend_from_slice(&x.to_le_bytes());
        ppoly.extend_from_slice(&y.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_POLYPOLYGON, &ppoly);
    let mut setpx = Vec::new();
    setpx.extend_from_slice(&ColorRef::rgb(220, 38, 38).to_hwp_bgr().to_le_bytes());
    setpx.extend_from_slice(&80i16.to_le_bytes());
    setpx.extend_from_slice(&340i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETPIXEL, &setpx);

    // 48-49: TextOut & ExtTextOut (2 opcodes)
    let mut tout = Vec::new();
    tout.extend_from_slice(&5i16.to_le_bytes());
    tout.extend_from_slice(b"Hello\0");
    tout.extend_from_slice(&140i16.to_le_bytes());
    tout.extend_from_slice(&100i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_TEXTOUT, &tout);

    let mut eto = Vec::new();
    eto.extend_from_slice(&165i16.to_le_bytes()); // y
    eto.extend_from_slice(&100i16.to_le_bytes()); // x
    eto.extend_from_slice(&3i16.to_le_bytes()); // len
    eto.extend_from_slice(&0u16.to_le_bytes()); // fwOpts
    eto.extend_from_slice(b"WMF\0");
    push_wmf_rec(&mut recs, META_EXTTEXTOUT, &eto);

    // 50-55: Raster & ROP3 ops + DIB pattern brush (6 opcodes)
    let mut patblt = Vec::new();
    patblt.extend_from_slice(&ROP3_PATCOPY.to_le_bytes());
    for v in [15i16, 25, 130, 200] {
        patblt.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_PATBLT, &patblt);

    let (bmi, bits) = make_24bpp_dib_2x2([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]);
    let mut sdib = Vec::new();
    sdib.extend_from_slice(&ROP3_SRCCOPY.to_le_bytes());
    sdib.extend_from_slice(&0u16.to_le_bytes());
    for v in [2i16, 2, 0, 0, 30, 30, 130, 240] {
        sdib.extend_from_slice(&v.to_le_bytes());
    }
    sdib.extend_from_slice(&bmi);
    sdib.extend_from_slice(&bits);
    push_wmf_rec(&mut recs, META_STRETCHDIB, &sdib);

    let mut setdev = Vec::new();
    for v in [0u16, 2, 0, 0, 0, 20, 20, 130, 280] {
        setdev.extend_from_slice(&v.to_le_bytes());
    }
    setdev.extend_from_slice(&bmi);
    setdev.extend_from_slice(&bits);
    push_wmf_rec(&mut recs, META_SETDIBTODEV, &setdev);

    // META_BITBLT (WHITENESS) & META_STRETCHBLT (BLACKNESS)
    let mut bblt = Vec::new();
    bblt.extend_from_slice(&ROP3_WHITENESS.to_le_bytes());
    for v in [0i16, 0, 10, 10, 130, 310] {
        bblt.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_BITBLT, &bblt);

    let mut sblt = Vec::new();
    sblt.extend_from_slice(&ROP3_BLACKNESS.to_le_bytes());
    for v in [2i16, 2, 0, 0, 10, 10, 130, 325] {
        sblt.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_STRETCHBLT, &sblt);

    // 56: META_ESCAPE (line cap, line join, miter limit, begin/end path, embedded WMFC EMF)
    for (esc_fn, val) in [
        (ESCAPE_SETLINECAP, 1i16),
        (ESCAPE_SETLINEJOIN, 1i16),
        (ESCAPE_SETMITERLIMIT, 8i16),
    ] {
        let mut esc = Vec::new();
        esc.extend_from_slice(&esc_fn.to_le_bytes());
        esc.extend_from_slice(&2u16.to_le_bytes());
        esc.extend_from_slice(&val.to_le_bytes());
        push_wmf_rec(&mut recs, META_ESCAPE, &esc);
    }
    push_wmf_rec(
        &mut recs,
        META_ESCAPE,
        &[ESCAPE_BEGIN_PATH.to_le_bytes(), 0u16.to_le_bytes()].concat(),
    );
    push_wmf_rec(
        &mut recs,
        META_MOVETO,
        &[170i16.to_le_bytes(), 10i16.to_le_bytes()].concat(),
    );
    push_wmf_rec(
        &mut recs,
        META_LINETO,
        &[190i16.to_le_bytes(), 80i16.to_le_bytes()].concat(),
    );
    push_wmf_rec(
        &mut recs,
        META_ESCAPE,
        &[ESCAPE_END_PATH.to_le_bytes(), 0u16.to_le_bytes()].concat(),
    );

    // Delete object 2
    push_wmf_rec(&mut recs, META_DELETEOBJECT, &2u16.to_le_bytes());

    let wmf = wrap_wmf(&recs, 0, 0, 400, 200);
    let scene = parse_wmf_to_scene(&wmf, 0.0, 0.0, 400.0, 200.0).unwrap();

    // Verify rich primitive coverage
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::FillRect { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::DrawEllipse { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::StrokeLine { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::FillPath { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::StrokePath { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::DrawImage { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::TextRun { text, .. } if text == "Hello"))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::TextRun { text, .. } if text == "WMF"))
    );

    // Balanced clip stack invariant
    let pushes = scene
        .paint_ops
        .iter()
        .filter(|o| matches!(o, PaintOp::ClipRectPush { .. }))
        .count();
    let pops = scene
        .paint_ops
        .iter()
        .filter(|o| matches!(o, PaintOp::ClipPop))
        .count();
    assert_eq!(pushes, pops, "clip push/pop stack must be balanced");
    assert!(pushes >= 1);

    // SVG export + PNG rasterization
    let svg = scene.to_svg();
    assert!(svg.starts_with("<svg ") && svg.contains("</svg>"));
    assert!(svg.contains("Hello") && svg.contains("WMF"));
    assert!(svg.contains("data:image/png;base64,"));

    let png_bytes = rasterize_ops_to_png(scene.into_paint_ops(), 400.0, 200.0);
    let (pw, ph, non_white) = count_non_white_png_pixels(&png_bytes);
    assert!(pw >= 300 && ph >= 150);
    assert!(
        non_white > 1000,
        "WMF PNG should have substantial drawn pixels, got {non_white}"
    );
}

#[test]
fn wmf_savedc_restoredc_nested_stack_and_lowest_free_slot_reuse() {
    let mut recs = Vec::new();
    let red = ColorRef::rgb(220, 38, 38);
    let green = ColorRef::rgb(22, 163, 74);
    let blue = ColorRef::rgb(37, 99, 235);
    let purple = ColorRef::rgb(147, 51, 234);

    // Slot 0 = red brush, Slot 1 = green brush, Slot 2 = blue brush
    push_wmf_rec(
        &mut recs,
        META_CREATEBRUSHINDIRECT,
        &wmf_brush_params(0, red, 0),
    );
    push_wmf_rec(
        &mut recs,
        META_CREATEBRUSHINDIRECT,
        &wmf_brush_params(0, green, 0),
    );
    push_wmf_rec(
        &mut recs,
        META_CREATEBRUSHINDIRECT,
        &wmf_brush_params(0, blue, 0),
    );
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes()); // active: red

    // Save level 1 (red, org=(0,0))
    push_wmf_rec(&mut recs, META_SAVEDC, &[]);
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &1u16.to_le_bytes()); // active: green
    push_wmf_rec(
        &mut recs,
        META_OFFSETWINDOWORG,
        &[0i16.to_le_bytes(), (-20i16).to_le_bytes()].concat(),
    );

    // Save level 2 (green, org=(-20,0))
    push_wmf_rec(&mut recs, META_SAVEDC, &[]);
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &2u16.to_le_bytes()); // active: blue
    push_wmf_rec(
        &mut recs,
        META_INTERSECTCLIPRECT,
        &wmf_rect_params(0, 0, 50, 50),
    );
    push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(0, 0, 20, 20)); // Rect 0: blue, shifted +20

    // Relative restore -1 -> back to level 2 (green, unclipped, org=(-20,0))
    push_wmf_rec(&mut recs, META_RESTOREDC, &(-1i16).to_le_bytes());
    push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(0, 30, 20, 50)); // Rect 1: green, shifted +20

    // Absolute restore 1 -> back to level 1 (red, org=(0,0))
    push_wmf_rec(&mut recs, META_RESTOREDC, &1i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(0, 60, 20, 80)); // Rect 2: red, unshifted

    // Delete slot 0 (red) and create purple brush -> MUST reuse lowest free slot 0!
    push_wmf_rec(&mut recs, META_DELETEOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(
        &mut recs,
        META_CREATEBRUSHINDIRECT,
        &wmf_brush_params(0, purple, 0),
    );
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(50, 60, 70, 80)); // Rect 3: purple

    let wmf = wrap_wmf(&recs, 0, 0, 100, 100);
    let ops = parse_wmf_to_ops(&wmf, 0.0, 0.0, 100.0, 100.0).unwrap();

    let fill_rects: Vec<(f64, f64, ColorRef)> = ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::FillRect { x, y, color, .. } => Some((*x, *y, *color)),
            _ => None,
        })
        .collect();
    assert_eq!(fill_rects.len(), 4, "expected 4 filled rectangles");
    // Rect 0: blue, x = 0 - (-20) = 20
    assert_eq!(fill_rects[0].2, blue);
    assert!((fill_rects[0].0 - 20.0).abs() < 1e-4);
    // Rect 1: green, x = 20
    assert_eq!(fill_rects[1].2, green);
    assert!((fill_rects[1].0 - 20.0).abs() < 1e-4);
    // Rect 2: red, x = 0 (org restored!)
    assert_eq!(fill_rects[2].2, red);
    assert!((fill_rects[2].0 - 0.0).abs() < 1e-4);
    // Rect 3: purple (reused slot 0!)
    assert_eq!(fill_rects[3].2, purple);
    assert!((fill_rects[3].0 - 50.0).abs() < 1e-4);
}

#[test]
fn wmf_mapping_modes_anisotropic_isotropic_and_fixed_modes() {
    let build_for_mode = |mode: u16| -> Vec<u8> {
        let mut recs = Vec::new();
        push_wmf_rec(&mut recs, META_SETMAPMODE, &mode.to_le_bytes());
        push_wmf_rec(&mut recs, META_SETWINDOWORG, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&100i16.to_le_bytes());
        ext.extend_from_slice(&100i16.to_le_bytes());
        push_wmf_rec(&mut recs, META_SETWINDOWEXT, &ext);
        push_wmf_rec(
            &mut recs,
            META_CREATEBRUSHINDIRECT,
            &wmf_brush_params(0, ColorRef::rgb(59, 130, 246), 0),
        );
        push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
        push_wmf_rec(&mut recs, META_RECTANGLE, &wmf_rect_params(10, 10, 90, 90));
        wrap_wmf(&recs, 0, 0, 100, 100)
    };

    // Anisotropic onto 400x100: stretches 4:1 -> width = 320, height = 80
    let aniso_ops = parse_wmf_to_ops(&build_for_mode(8), 0.0, 0.0, 400.0, 100.0).unwrap();
    let (_, _, aw, ah) = aniso_ops
        .iter()
        .find_map(|op| match op {
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                ..
            } => Some((*x, *y, *width, *height)),
            _ => None,
        })
        .expect("anisotropic FillRect");
    assert!((aw - 320.0).abs() < 1e-4, "expected width 320, got {aw}");
    assert!((ah - 80.0).abs() < 1e-4, "expected height 80, got {ah}");

    // Isotropic onto 400x100: preserves 1:1 aspect ratio -> width == height == 80
    let iso_ops = parse_wmf_to_ops(&build_for_mode(7), 0.0, 0.0, 400.0, 100.0).unwrap();
    let (_, _, iw, ih) = iso_ops
        .iter()
        .find_map(|op| match op {
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                ..
            } => Some((*x, *y, *width, *height)),
            _ => None,
        })
        .expect("isotropic FillRect");
    assert!(
        (iw - ih).abs() < 1e-4,
        "isotropic must preserve 1:1 aspect ratio: {iw} vs {ih}"
    );
    assert!(
        (iw - 80.0).abs() < 1e-4,
        "expected isotropic width 80, got {iw}"
    );

    // All remaining 6 GDI mapping modes (TEXT=1, LOMETRIC=2, HIMETRIC=3, LOENGLISH=4, HIENGLISH=5, TWIPS=6)
    for mode in 1u16..=6 {
        let ops = parse_wmf_to_ops(&build_for_mode(mode), 0.0, 0.0, 200.0, 200.0).unwrap();
        assert!(
            ops.iter().any(|op| matches!(op, PaintOp::FillRect { width, height, .. } if width.is_finite() && height.is_finite() && *width > 0.0 && *height > 0.0)),
            "mapping mode {mode} must emit finite positive FillRect"
        );
    }
}

#[test]
fn wmf_hatched_brushes_all_six_styles_and_opaque_vs_transparent_bkmode() {
    let mut recs = Vec::new();
    let fg = ColorRef::rgb(220, 38, 38);
    let bg = ColorRef::rgb(254, 240, 138);

    push_wmf_rec(&mut recs, META_SETBKCOLOR, &bg.to_hwp_bgr().to_le_bytes());

    let expected_styles = [
        (0u16, HatchStyle::Horizontal),
        (1, HatchStyle::Vertical),
        (2, HatchStyle::BackSlash),
        (3, HatchStyle::Slash),
        (4, HatchStyle::Cross),
        (5, HatchStyle::CrossDiagonal),
    ];

    for (idx, (hatch_code, _)) in expected_styles.iter().enumerate() {
        push_wmf_rec(
            &mut recs,
            META_CREATEBRUSHINDIRECT,
            &wmf_brush_params(2, fg, *hatch_code),
        ); // BS_HATCHED = 2
        push_wmf_rec(&mut recs, META_SELECTOBJECT, &(idx as u16).to_le_bytes());
        // Alternate OPAQUE (2) for even indices and TRANSPARENT (1) for odd indices
        let bk_mode: u16 = if idx % 2 == 0 { 2 } else { 1 };
        push_wmf_rec(&mut recs, META_SETBKMODE, &bk_mode.to_le_bytes());
        let x0 = (idx as i16) * 30;
        push_wmf_rec(
            &mut recs,
            META_RECTANGLE,
            &wmf_rect_params(x0, 10, x0 + 25, 60),
        );
    }

    let wmf = wrap_wmf(&recs, 0, 0, 200, 80);
    let scene = parse_wmf_to_scene(&wmf, 0.0, 0.0, 200.0, 80.0).unwrap();

    let hatches: Vec<(HatchStyle, ColorRef, Option<ColorRef>)> = scene
        .paint_ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::FillHatch { style, fg, bg, .. } => Some((*style, *fg, *bg)),
            _ => None,
        })
        .collect();
    assert_eq!(hatches.len(), 6, "all 6 hatch styles must emit FillHatch");
    for (i, &(_, exp_style)) in expected_styles.iter().enumerate() {
        assert_eq!(hatches[i].0, exp_style);
        assert_eq!(hatches[i].1, fg);
        if i % 2 == 0 {
            assert_eq!(hatches[i].2, Some(bg), "OPAQUE mode must preserve bk_color");
        } else {
            assert_eq!(hatches[i].2, None, "TRANSPARENT mode must have bg=None");
        }
    }

    let svg = scene.to_svg();
    assert_eq!(svg.matches("<pattern ").count(), 6);
}

#[test]
fn wmf_dib_blits_stretchdib_dibbitblt_pattern_and_rop3_mask_compositing() {
    // Part A: StretchDIB (24-bpp), DibBitBlt (8-bpp palette), DibStretchBlt (RLE8), DibCreatePatternBrush
    let mut recs = Vec::new();
    let (bmi24, bits24) =
        make_24bpp_dib_2x2([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]);
    let dib8 = make_8bpp_palettized_dib_2x2([0, 0, 255], [0, 255, 0], [[0, 1], [1, 0]]);
    let dib_rle8 = make_rle8_dib_4x2();

    // 1. META_STRETCHDIB
    let mut sdib = Vec::new();
    sdib.extend_from_slice(&ROP3_SRCCOPY.to_le_bytes());
    sdib.extend_from_slice(&0u16.to_le_bytes());
    for v in [2i16, 2, 0, 0, 30, 30, 10, 10] {
        sdib.extend_from_slice(&v.to_le_bytes());
    }
    sdib.extend_from_slice(&bmi24);
    sdib.extend_from_slice(&bits24);
    push_wmf_rec(&mut recs, META_STRETCHDIB, &sdib);

    // 2. META_DIBBITBLT (8-bpp palettized)
    let mut dbb = Vec::new();
    dbb.extend_from_slice(&ROP3_SRCCOPY.to_le_bytes());
    for v in [0i16, 0, 30, 30, 10, 50] {
        dbb.extend_from_slice(&v.to_le_bytes());
    }
    dbb.extend_from_slice(&dib8);
    push_wmf_rec(&mut recs, META_DIBBITBLT, &dbb);

    // 3. META_DIBSTRETCHBLT (RLE8)
    let mut dsb = Vec::new();
    dsb.extend_from_slice(&ROP3_SRCCOPY.to_le_bytes());
    for v in [2i16, 4, 0, 0, 30, 40, 10, 90] {
        dsb.extend_from_slice(&v.to_le_bytes());
    }
    dsb.extend_from_slice(&dib_rle8);
    push_wmf_rec(&mut recs, META_DIBSTRETCHBLT, &dsb);

    // 4. META_DIBCREATEPATTERNBRUSH + Rectangle
    let mut pat = Vec::new();
    pat.extend_from_slice(&5u16.to_le_bytes()); // BS_DIBPATTERN
    pat.extend_from_slice(&0u16.to_le_bytes());
    pat.extend_from_slice(&bmi24);
    pat.extend_from_slice(&bits24);
    push_wmf_rec(&mut recs, META_DIBCREATEPATTERNBRUSH, &pat);
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(
        &mut recs,
        META_RECTANGLE,
        &wmf_rect_params(140, 10, 180, 40),
    );

    let wmf = wrap_wmf(&recs, 0, 0, 200, 60);
    let scene = parse_wmf_to_scene(&wmf, 0.0, 0.0, 200.0, 60.0).unwrap();
    let image_count = scene
        .paint_ops
        .iter()
        .filter(|op| matches!(op, PaintOp::DrawImage { .. }))
        .count();
    assert_eq!(
        image_count, 4,
        "expected 3 DIB blits + 1 DIB pattern fill image"
    );
    assert!(scene.elements.iter().any(|e| matches!(
        e,
        MetafileElement::Path {
            fill: Some(SceneFill::Pattern { .. }),
            ..
        }
    )));

    // Part B: ROP3 SRCAND (mask) + SRCPAINT (foreground) transparency compositing
    let mut mask_recs = Vec::new();
    // Mask: top-left white (transparent), others black (opaque)
    let (m_bmi, m_bits) = make_24bpp_dib_2x2([[255, 255, 255], [0, 0, 0], [0, 0, 0], [0, 0, 0]]);
    // Foreground: solid red (BGR=0,0,255) on opaque pixels, black on transparent pixel
    let (f_bmi, f_bits) = make_24bpp_dib_2x2([[0, 0, 0], [0, 0, 255], [0, 0, 255], [0, 0, 255]]);

    for (rop, bmi, bits) in [
        (ROP3_SRCAND, &m_bmi, &m_bits),
        (ROP3_SRCPAINT, &f_bmi, &f_bits),
    ] {
        let mut s = Vec::new();
        s.extend_from_slice(&rop.to_le_bytes());
        s.extend_from_slice(&0u16.to_le_bytes());
        for v in [2i16, 2, 0, 0, 40, 40, 10, 10] {
            s.extend_from_slice(&v.to_le_bytes());
        }
        s.extend_from_slice(bmi);
        s.extend_from_slice(bits);
        push_wmf_rec(&mut mask_recs, META_STRETCHDIB, &s);
    }

    let mask_wmf = wrap_wmf(&mask_recs, 0, 0, 100, 100);
    let mask_ops = parse_wmf_to_ops(&mask_wmf, 0.0, 0.0, 100.0, 100.0).unwrap();
    let img_ops = mask_ops
        .iter()
        .filter(|op| matches!(op, PaintOp::DrawImage { .. }))
        .count();
    assert_eq!(
        img_ops, 1,
        "SRCAND+SRCPAINT pair must composite into a single RGBA image"
    );
    let (w, h, rgba) = decode_first_draw_image_png(&mask_ops);
    assert_eq!((w, h), (2, 2));
    // Top-left pixel (0,0) was white in mask => alpha == 0
    assert_eq!(rgba[3], 0, "masked pixel must be transparent (alpha=0)");
    // Top-right pixel (1,0) was black in mask + red in fg => (255, 0, 0, 255)
    assert_eq!(&rgba[4..8], &[255, 0, 0, 255]);
}

#[test]
fn wmf_exttextout_opaque_clipped_dx_advances_and_hangul_charset() {
    let mut recs = Vec::new();

    // Font 0: HANGEUL_CHARSET (0x81)
    let mut font_kr = vec![0u8; 28];
    font_kr[0..2].copy_from_slice(&(-16i16).to_le_bytes());
    font_kr[13] = 0x81; // HANGEUL_CHARSET
    font_kr[18..23].copy_from_slice(b"Gulim");
    push_wmf_rec(&mut recs, META_CREATEFONTINDIRECT, &font_kr);
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(
        &mut recs,
        META_SETBKCOLOR,
        &ColorRef::rgb(255, 255, 200).to_hwp_bgr().to_le_bytes(),
    );

    // 1. ExtTextOut with CP949 Hangul ("한글" = [0xC7, 0xD1, 0xB1, 0xDB]) + ETO_OPAQUE | ETO_CLIPPED
    let mut eto_kr = Vec::new();
    eto_kr.extend_from_slice(&20i16.to_le_bytes()); // y
    eto_kr.extend_from_slice(&10i16.to_le_bytes()); // x
    eto_kr.extend_from_slice(&4i16.to_le_bytes()); // 4 bytes
    eto_kr.extend_from_slice(&(ETO_OPAQUE | ETO_CLIPPED).to_le_bytes());
    // ETO rect: left, top, right, bottom
    for v in [8i16, 10, 120, 45] {
        eto_kr.extend_from_slice(&v.to_le_bytes());
    }
    eto_kr.extend_from_slice(&[0xC7, 0xD1, 0xB1, 0xDB]);
    push_wmf_rec(&mut recs, META_EXTTEXTOUT, &eto_kr);

    // 2. ExtTextOut with custom Dx per-glyph advance array on ASCII "ABC" (dx = [25, 35, 20])
    let mut font_en = vec![0u8; 24];
    font_en[0..2].copy_from_slice(&(-14i16).to_le_bytes());
    font_en[13] = 0x00; // ANSI_CHARSET
    font_en[18..23].copy_from_slice(b"Arial");
    push_wmf_rec(&mut recs, META_CREATEFONTINDIRECT, &font_en);
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &1u16.to_le_bytes());

    let mut eto_dx = Vec::new();
    eto_dx.extend_from_slice(&70i16.to_le_bytes()); // y
    eto_dx.extend_from_slice(&10i16.to_le_bytes()); // x
    eto_dx.extend_from_slice(&3i16.to_le_bytes()); // len = 3
    eto_dx.extend_from_slice(&0u16.to_le_bytes());
    eto_dx.extend_from_slice(b"ABC\0"); // padded to 4 bytes
    for dx in [25i16, 35, 20] {
        eto_dx.extend_from_slice(&dx.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_EXTTEXTOUT, &eto_dx);

    let wmf = wrap_wmf(&recs, 0, 0, 200, 100);
    let ops = parse_wmf_to_ops(&wmf, 0.0, 0.0, 200.0, 100.0).unwrap();

    // Verify Hangul decoded + opaque background fill + clip push/pop
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text == "한글"))
    );
    assert!(ops.iter().any(
        |op| matches!(op, PaintOp::FillRect { color, .. } if *color == ColorRef::rgb(255, 255, 200))
    ));
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::ClipRectPush { .. }))
    );

    // Verify Dx positioned glyphs: 'A' at x=10, 'B' at x=35 (10+25), 'C' at x=70 (35+35)
    let x_of = |ch: &str| -> f64 {
        ops.iter()
            .find_map(|op| match op {
                PaintOp::TextRun { x, text, .. } if text == ch => Some(*x),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing TextRun for {ch}"))
    };
    assert!((x_of("A") - 10.0).abs() < 1e-4);
    assert!((x_of("B") - 35.0).abs() < 1e-4);
    assert!((x_of("C") - 70.0).abs() < 1e-4);
}

#[test]
fn wmf_polygons_polylines_arcs_chords_pies_roundrects_geometry() {
    let mut recs = Vec::new();
    push_wmf_rec(
        &mut recs,
        META_CREATEPENINDIRECT,
        &wmf_pen_params(0, 2, ColorRef::rgb(15, 23, 42)),
    );
    push_wmf_rec(
        &mut recs,
        META_CREATEBRUSHINDIRECT,
        &wmf_brush_params(0, ColorRef::rgb(96, 165, 250), 0),
    );
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &1u16.to_le_bytes());

    // 1. META_ARC (open stroke only)
    let mut arc = Vec::new();
    for v in [10i16, 50, 50, 90, 90, 90, 10, 10] {
        arc.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_ARC, &arc);

    // 2. META_CHORD (closed fill + stroke, does not pass through center)
    let mut chord = Vec::new();
    for v in [10i16, 150, 50, 190, 90, 190, 10, 110] {
        chord.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_CHORD, &chord);

    // 3. META_PIE (closed fill + stroke passing through center (250, 50))
    let mut pie = Vec::new();
    for v in [10i16, 250, 50, 290, 90, 290, 10, 210] {
        pie.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_PIE, &pie);

    // 4. META_ROUNDRECT (4 cubic Bezier corner curves)
    let mut rr = Vec::new();
    for v in [20i16, 20, 90, 390, 10, 310] {
        rr.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_ROUNDRECT, &rr);

    // 5. META_POLYPOLYGON under ALTERNATE (1) vs WINDING (2)
    let mut ppoly = Vec::new();
    for v in [2u16, 3, 3] {
        ppoly.extend_from_slice(&v.to_le_bytes());
    }
    for (x, y) in [
        (10i16, 180i16),
        (40, 110),
        (70, 180),
        (25, 165),
        (40, 130),
        (55, 165),
    ] {
        ppoly.extend_from_slice(&x.to_le_bytes());
        ppoly.extend_from_slice(&y.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_SETPOLYFILLMODE, &1u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_POLYPOLYGON, &ppoly);
    push_wmf_rec(&mut recs, META_SETPOLYFILLMODE, &2u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_POLYPOLYGON, &ppoly);

    let wmf = wrap_wmf(&recs, 0, 0, 400, 200);
    let scene = parse_wmf_to_scene(&wmf, 0.0, 0.0, 400.0, 200.0).unwrap();

    // Extract path elements in emission order: [arc, chord, pie, roundrect, ppoly_alt, ppoly_wind]
    let paths: Vec<_> = scene
        .elements
        .iter()
        .filter_map(|e| match e {
            MetafileElement::Path {
                cmds,
                fill,
                fill_rule,
                stroke,
                ..
            } => Some((cmds, fill, *fill_rule, stroke)),
            _ => None,
        })
        .collect();
    assert_eq!(paths.len(), 6);

    // Arc: no fill, has stroke, has CurveTo, not closed
    assert!(paths[0].1.is_none(), "META_ARC must not fill");
    assert!(paths[0].3.is_some(), "META_ARC must stroke");
    assert!(
        paths[0]
            .0
            .iter()
            .any(|c| matches!(c, PathCmd::CurveTo { .. }))
    );
    assert!(!paths[0].0.iter().any(|c| matches!(c, PathCmd::Close)));

    // Chord: filled + closed
    assert!(paths[1].1.is_some());
    assert!(paths[1].0.iter().any(|c| matches!(c, PathCmd::Close)));

    // Pie: filled + closed + includes center (250, 50)
    assert!(paths[2].1.is_some());
    assert!(paths[2].0.iter().any(|c| matches!(c, PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } if (*x - 250.0).abs() < 1.0 && (*y - 50.0).abs() < 1.0)));

    // RoundRect: exactly 4 cubic corner curves
    let rr_curves = paths[3]
        .0
        .iter()
        .filter(|c| matches!(c, PathCmd::CurveTo { .. }))
        .count();
    assert_eq!(
        rr_curves, 4,
        "META_ROUNDRECT must produce 4 rounded corner cubic Beziers"
    );

    // PolyPolygon fill rules preserved
    assert_eq!(paths[4].2, PolyFillMode::Alternate);
    assert_eq!(paths[5].2, PolyFillMode::Winding);
    let svg = scene.to_svg();
    assert!(svg.contains("fill-rule=\"evenodd\""));
    assert!(svg.contains("fill-rule=\"nonzero\""));
}

#[test]
fn wmf_malformed_truncated_zip_bomb_and_oob_dimension_resilience() {
    // 1. Every prefix truncation of a rich WMF must return Err or safe bounded Ok, never panic
    let sample = build_sample_wmf();
    for cut in 0..sample.len() {
        let _ = parse_wmf_to_ops(&sample[..cut], 0.0, 0.0, 200.0, 100.0);
    }

    // 2. Zero-word and overflow-word records (infinite loop / integer overflow traps)
    for bad_words in [0u32, 1, 2, u32::MAX, 0x8000_0001] {
        let mut recs = Vec::new();
        recs.extend_from_slice(&bad_words.to_le_bytes());
        recs.extend_from_slice(&META_RECTANGLE.to_le_bytes());
        let wmf = wrap_raw_wmf(&recs);
        let ops = parse_wmf_to_ops(&wmf, 0.0, 0.0, 100.0, 100.0).unwrap();
        assert!(ops.is_empty());
    }

    // 3. Adversarial DIB bomb (50,000 x 50,000 32bpp + RLE8 bomb) embedded in META_STRETCHDIB
    let mut bomb_recs = Vec::new();
    let mut big_bmi = vec![0u8; 40];
    big_bmi[0..4].copy_from_slice(&40u32.to_le_bytes());
    big_bmi[4..8].copy_from_slice(&50_000i32.to_le_bytes());
    big_bmi[8..12].copy_from_slice(&50_000i32.to_le_bytes());
    big_bmi[12..14].copy_from_slice(&1u16.to_le_bytes());
    big_bmi[14..16].copy_from_slice(&32u16.to_le_bytes());
    let mut sdib = Vec::new();
    sdib.extend_from_slice(&ROP3_SRCCOPY.to_le_bytes());
    sdib.extend_from_slice(&0u16.to_le_bytes());
    for v in [100i16, 100, 0, 0, 100, 100, 0, 0] {
        sdib.extend_from_slice(&v.to_le_bytes());
    }
    sdib.extend_from_slice(&big_bmi);
    push_wmf_rec(&mut bomb_recs, META_STRETCHDIB, &sdib);

    // Absurd polygon/polypolygon vertex counts & deep SaveDC flood (300 > MAX_DC_STACK_DEPTH=256)
    push_wmf_rec(&mut bomb_recs, META_POLYGON, &i16::MAX.to_le_bytes());
    push_wmf_rec(&mut bomb_recs, META_POLYGON, &(-100i16).to_le_bytes());
    push_wmf_rec(&mut bomb_recs, META_POLYPOLYGON, &u16::MAX.to_le_bytes());
    for _ in 0..300 {
        push_wmf_rec(&mut bomb_recs, META_SAVEDC, &[]);
    }
    push_wmf_rec(&mut bomb_recs, META_RESTOREDC, &(-500i16).to_le_bytes());

    // Malformed WMFC escape claiming 4GB total size
    let mut bad_wmfc = Vec::new();
    bad_wmfc.extend_from_slice(&ESCAPE_MFCOMMENT.to_le_bytes());
    bad_wmfc.extend_from_slice(&34u16.to_le_bytes());
    bad_wmfc.extend_from_slice(&WMFC_COMMENT_SIGNATURE.to_le_bytes());
    bad_wmfc.extend_from_slice(&[0u8; 14]);
    bad_wmfc.extend_from_slice(&u32::MAX.to_le_bytes()); // total_size
    bad_wmfc.extend_from_slice(&u32::MAX.to_le_bytes()); // chunk_size
    bad_wmfc.extend_from_slice(&0u32.to_le_bytes()); // remaining = 0
    bad_wmfc.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    push_wmf_rec(&mut bomb_recs, META_ESCAPE, &bad_wmfc);

    let bomb_wmf = wrap_wmf(&bomb_recs, 0, 0, 100, 100);
    let ops = parse_wmf_to_ops(&bomb_wmf, 0.0, 0.0, 100.0, 100.0).unwrap();
    assert!(ops.len() < 64, "adversarial WMF must stay safely bounded");
}

// ============================================================================
// 2. MS-EMF & MS-EMF+ E2E Tests
// ============================================================================

#[test]
fn emf_world_transform_and_modify_world_transform_modes() {
    let mut emf = build_emf_header((0, 0, 200, 200), (0, 0, 0, 0), (0, 0), (0, 0));
    let c1 = ColorRef::rgb(239, 68, 68);
    let c2 = ColorRef::rgb(34, 197, 94);
    let c3 = ColorRef::rgb(59, 130, 246);
    let c4 = ColorRef::rgb(168, 85, 247);

    push_emf_brush(&mut emf, 1, 0, c1, 0);
    push_emf_brush(&mut emf, 2, 0, c2, 0);
    push_emf_brush(&mut emf, 3, 0, c3, 0);
    push_emf_brush(&mut emf, 4, 0, c4, 0);

    let push_xform = |buf: &mut Vec<u8>, m: [f32; 6]| {
        let mut xf = Vec::with_capacity(24);
        for f in m {
            xf.extend_from_slice(&f.to_le_bytes());
        }
        push_emf_rec(buf, EMR_SETWORLDTRANSFORM, &xf);
    };
    let push_mwt = |buf: &mut Vec<u8>, m: [f32; 6], mode: u32| {
        let mut body = Vec::with_capacity(28);
        for f in m {
            body.extend_from_slice(&f.to_le_bytes());
        }
        body.extend_from_slice(&mode.to_le_bytes());
        push_emf_rec(buf, EMR_MODIFYWORLDTRANSFORM, &body);
    };

    // 1. SetWorldTransform: translate(10, 20) -> rect (0,0)-(10,10) maps to (10,20)-(20,30)
    push_xform(&mut emf, [1.0, 0.0, 0.0, 1.0, 10.0, 20.0]);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &1u32.to_le_bytes());
    push_emf_rect(&mut emf, 0, 0, 10, 10);

    // 2. MWT_RIGHTMULTIPLY (3) by scale(2, 2): (x + 10) * 2 = 2x + 20 -> (20,40)-(40,60)
    push_mwt(&mut emf, [2.0, 0.0, 0.0, 2.0, 0.0, 0.0], 3);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &2u32.to_le_bytes());
    push_emf_rect(&mut emf, 0, 0, 10, 10);

    // 3. MWT_SET (4) translate(10, 20), then MWT_LEFTMULTIPLY (2) scale(2, 2): 2x + 10 -> (10,20)-(30,40)
    push_mwt(&mut emf, [1.0, 0.0, 0.0, 1.0, 10.0, 20.0], 4);
    push_mwt(&mut emf, [2.0, 0.0, 0.0, 2.0, 0.0, 0.0], 2);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &3u32.to_le_bytes());
    push_emf_rect(&mut emf, 0, 0, 10, 10);

    // 4. MWT_IDENTITY (1): resets to identity -> (0,0)-(10,10)
    push_mwt(&mut emf, [0.0; 6], 1);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &4u32.to_le_bytes());
    push_emf_rect(&mut emf, 0, 0, 10, 10);

    push_emf_eof(&mut emf);

    let ops = parse_emf_to_ops(&emf, 0.0, 0.0, 200.0, 200.0).unwrap();
    let rects: Vec<(f64, f64, f64, f64, ColorRef)> = ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => Some((*x, *y, *width, *height, *color)),
            _ => None,
        })
        .collect();
    assert_eq!(rects.len(), 4);
    // 1. translate(10,20)
    assert_eq!(rects[0].4, c1);
    assert!((rects[0].0 - 10.0).abs() < 1e-4 && (rects[0].1 - 20.0).abs() < 1e-4);
    assert!((rects[0].2 - 10.0).abs() < 1e-4);
    // 2. right-multiply scale(2,2) => translation doubled to (20,40), size (20,20)
    assert_eq!(rects[1].4, c2);
    assert!((rects[1].0 - 20.0).abs() < 1e-4 && (rects[1].1 - 40.0).abs() < 1e-4);
    assert!((rects[1].2 - 20.0).abs() < 1e-4);
    // 3. left-multiply scale(2,2) => translation stays (10,20), size (20,20)
    assert_eq!(rects[2].4, c3);
    assert!((rects[2].0 - 10.0).abs() < 1e-4 && (rects[2].1 - 20.0).abs() < 1e-4);
    assert!((rects[2].2 - 20.0).abs() < 1e-4);
    // 4. identity => (0,0), size (10,10)
    assert_eq!(rects[3].4, c4);
    assert!(rects[3].0.abs() < 1e-4 && rects[3].1.abs() < 1e-4 && (rects[3].2 - 10.0).abs() < 1e-4);
}

#[test]
fn emf_path_engine_begin_end_stroke_fill_strokeandfill_flatten_clip_and_abort() {
    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    push_emf_brush(&mut emf, 1, 0, ColorRef::rgb(56, 189, 248), 0);
    push_emf_pen(&mut emf, 2, 0, 2, ColorRef::rgb(15, 23, 42));
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &1u32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &2u32.to_le_bytes());

    let push_pt = |buf: &mut Vec<u8>, rtype: u32, x: i32, y: i32| {
        let mut b = Vec::with_capacity(8);
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
        push_emf_rec(buf, rtype, &b);
    };

    // 1. BeginPath -> MoveTo -> PolyBezierTo -> CloseFigure -> EndPath -> StrokeAndFillPath
    push_emf_rec(&mut emf, EMR_BEGINPATH, &[]);
    push_pt(&mut emf, EMR_MOVETOEX, 10, 10);
    let mut bez = vec![0u8; 20 + 3 * 8];
    bez[16..20].copy_from_slice(&3u32.to_le_bytes());
    for (i, (x, y)) in [(30i32, 0i32), (50, 40), (70, 20)].iter().enumerate() {
        bez[20 + i * 8..24 + i * 8].copy_from_slice(&x.to_le_bytes());
        bez[24 + i * 8..28 + i * 8].copy_from_slice(&y.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_POLYBEZIERTO, &bez);
    push_emf_rec(&mut emf, EMR_CLOSEFIGURE, &[]);
    push_emf_rec(&mut emf, EMR_ENDPATH, &[]);
    push_emf_rec(&mut emf, EMR_STROKEANDFILLPATH, &[0u8; 16]);

    // 2. BeginPath -> Ellipse -> EndPath -> FlattenPath -> StrokePath (must convert CurveTo into LineTo!)
    push_emf_rec(&mut emf, EMR_BEGINPATH, &[]);
    let mut ell = Vec::new();
    for v in [90i32, 10, 140, 50] {
        ell.extend_from_slice(&v.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_ELLIPSE, &ell);
    push_emf_rec(&mut emf, EMR_ENDPATH, &[]);
    push_emf_rec(&mut emf, EMR_FLATTENPATH, &[]);
    push_emf_rec(&mut emf, EMR_STROKEPATH, &[0u8; 16]);

    // 3. BeginPath -> MoveTo/LineTo -> AbortPath (must emit nothing)
    push_emf_rec(&mut emf, EMR_BEGINPATH, &[]);
    push_pt(&mut emf, EMR_MOVETOEX, 150, 10);
    push_pt(&mut emf, EMR_LINETO, 190, 90);
    push_emf_rec(&mut emf, EMR_ABORTPATH, &[]);
    push_emf_rec(&mut emf, EMR_FILLPATH, &[0u8; 16]);

    // 4. BeginPath -> Rect -> EndPath -> SelectClipPath(RGN_COPY=5) -> draw rect inside clip
    push_emf_rec(&mut emf, EMR_SAVEDC, &[]);
    push_emf_rec(&mut emf, EMR_BEGINPATH, &[]);
    push_emf_rect(&mut emf, 10, 60, 100, 95);
    push_emf_rec(&mut emf, EMR_ENDPATH, &[]);
    push_emf_rec(&mut emf, EMR_SELECTCLIPPATH, &5u32.to_le_bytes());
    push_emf_rect(&mut emf, 0, 50, 120, 100);
    push_emf_rec(&mut emf, EMR_RESTOREDC, &(-1i32).to_le_bytes());

    push_emf_eof(&mut emf);

    let scene = parse_emf_to_scene(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();

    // Path 1: StrokeAndFillPath emitted both FillPath and StrokePath with CurveTo
    assert!(scene.paint_ops.iter().any(|op| matches!(op, PaintOp::FillPath { cmds, .. } if cmds.iter().any(|c| matches!(c, PathCmd::CurveTo { .. })))));
    assert!(scene.paint_ops.iter().any(|op| matches!(op, PaintOp::StrokePath { cmds, .. } if cmds.iter().any(|c| matches!(c, PathCmd::CurveTo { .. })))));

    // Path 2: Flattened ellipse stroked with only MoveTo/LineTo/Close (no CurveTo)
    let flattened_stroke = scene.paint_ops.iter().any(|op| match op {
        PaintOp::StrokePath { cmds, .. } => {
            cmds.len() >= 8 && !cmds.iter().any(|c| matches!(c, PathCmd::CurveTo { .. }))
        }
        _ => false,
    });
    assert!(
        flattened_stroke,
        "FlattenPath must turn ellipse curves into polyline segments"
    );

    // Path 3: Aborted path must NOT have emitted (150,10)->(190,90)
    assert!(!scene.paint_ops.iter().any(|op| match op {
        PaintOp::FillPath { cmds, .. } | PaintOp::StrokePath { cmds, .. } => {
            cmds.iter().any(|c| matches!(c, PathCmd::LineTo { x, y } if (*x - 190.0).abs() < 1e-4 && (*y - 90.0).abs() < 1e-4))
        }
        _ => false,
    }));

    // Path 4: SelectClipPath pushed a clip rect at (10, 60, 90, 35)
    assert!(scene.paint_ops.iter().any(|op| matches!(op, PaintOp::ClipRectPush { x, y, width, height } if (*x - 10.0).abs() < 1e-4 && (*y - 60.0).abs() < 1e-4 && (*width - 90.0).abs() < 1e-4 && (*height - 35.0).abs() < 1e-4)));
}

#[test]
fn emf_cubic_beziers_polybezier_polybezierto_32_and_16_bit() {
    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    push_emf_pen(&mut emf, 1, 0, 2, ColorRef::rgb(30, 58, 138));
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &1u32.to_le_bytes());

    // 1. EMR_POLYBEZIER (32-bit, 7 points = MoveTo + 2 cubic Bezier segments)
    let pts32 = [
        (10i32, 50i32),
        (20, 10),
        (40, 10),
        (50, 50),
        (60, 90),
        (80, 90),
        (90, 50),
    ];
    let mut pb32 = vec![0u8; 20 + pts32.len() * 8];
    pb32[16..20].copy_from_slice(&(pts32.len() as u32).to_le_bytes());
    for (i, &(x, y)) in pts32.iter().enumerate() {
        pb32[20 + i * 8..24 + i * 8].copy_from_slice(&x.to_le_bytes());
        pb32[24 + i * 8..28 + i * 8].copy_from_slice(&y.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_POLYBEZIER, &pb32);

    // 2. MoveToEx(100, 50) + EMR_POLYBEZIERTO (32-bit, 3 points = 1 cubic segment)
    let mut mv = Vec::new();
    mv.extend_from_slice(&100i32.to_le_bytes());
    mv.extend_from_slice(&50i32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_MOVETOEX, &mv);
    let pts32_to = [(110i32, 10i32), (130, 10), (140, 50)];
    let mut pb32_to = vec![0u8; 20 + pts32_to.len() * 8];
    pb32_to[16..20].copy_from_slice(&3u32.to_le_bytes());
    for (i, &(x, y)) in pts32_to.iter().enumerate() {
        pb32_to[20 + i * 8..24 + i * 8].copy_from_slice(&x.to_le_bytes());
        pb32_to[24 + i * 8..28 + i * 8].copy_from_slice(&y.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_POLYBEZIERTO, &pb32_to);

    // 3. EMR_POLYBEZIER16 (4 points) + EMR_POLYBEZIERTO16 (3 points, continues from (140,50))
    let pts16 = [(150i16, 20i16), (160, 0), (180, 0), (190, 20)];
    let mut pb16 = vec![0u8; 20 + pts16.len() * 4];
    pb16[16..20].copy_from_slice(&4u32.to_le_bytes());
    for (i, &(x, y)) in pts16.iter().enumerate() {
        pb16[20 + i * 4..22 + i * 4].copy_from_slice(&x.to_le_bytes());
        pb16[22 + i * 4..24 + i * 4].copy_from_slice(&y.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_POLYBEZIER16, &pb16);

    let pts16_to = [(150i16, 80i16), (170, 80), (190, 50)];
    let mut pb16_to = vec![0u8; 20 + pts16_to.len() * 4];
    pb16_to[16..20].copy_from_slice(&3u32.to_le_bytes());
    for (i, &(x, y)) in pts16_to.iter().enumerate() {
        pb16_to[20 + i * 4..22 + i * 4].copy_from_slice(&x.to_le_bytes());
        pb16_to[22 + i * 4..24 + i * 4].copy_from_slice(&y.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_POLYBEZIERTO16, &pb16_to);

    push_emf_eof(&mut emf);

    let ops = parse_emf_to_ops(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
    let strokes: Vec<&Vec<PathCmd>> = ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::StrokePath { cmds, .. } => Some(cmds),
            _ => None,
        })
        .collect();
    assert_eq!(strokes.len(), 4, "expected 4 Bezier stroke paths");
    // First path: MoveTo(10,50) + 2 CurveTo segments ending at (90,50)
    assert_eq!(strokes[0].len(), 3);
    assert_eq!(strokes[0][0], PathCmd::MoveTo { x: 10.0, y: 50.0 });
    assert_eq!(
        strokes[0][2],
        PathCmd::CurveTo {
            x1: 60.0,
            y1: 90.0,
            x2: 80.0,
            y2: 90.0,
            x: 90.0,
            y: 50.0
        }
    );
    // Second path: starts from MoveToEx(100,50) and ends at (140,50)
    assert_eq!(strokes[1][0], PathCmd::MoveTo { x: 100.0, y: 50.0 });
    assert_eq!(
        strokes[1][1],
        PathCmd::CurveTo {
            x1: 110.0,
            y1: 10.0,
            x2: 130.0,
            y2: 10.0,
            x: 140.0,
            y: 50.0
        }
    );
    // Fourth path (POLYBEZIERTO16) continues from current_pos=(140,50) left by POLYBEZIERTO!
    assert_eq!(strokes[3][0], PathCmd::MoveTo { x: 140.0, y: 50.0 });
}

#[test]
fn emf_extselectcliprgn_copy_and_or_and_empty_reset() {
    let build_rgndata = |bounds: (i32, i32, i32, i32), rects: &[(i32, i32, i32, i32)]| -> Vec<u8> {
        let mut rgn = vec![0u8; 32 + rects.len() * 16];
        rgn[0..4].copy_from_slice(&32u32.to_le_bytes()); // dwSize
        rgn[4..8].copy_from_slice(&1u32.to_le_bytes()); // RDH_RECTANGLES
        rgn[8..12].copy_from_slice(&(rects.len() as u32).to_le_bytes());
        rgn[12..16].copy_from_slice(&((rects.len() * 16) as u32).to_le_bytes());
        for (i, v) in [bounds.0, bounds.1, bounds.2, bounds.3].iter().enumerate() {
            rgn[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        for (idx, &(l, t, r, b)) in rects.iter().enumerate() {
            let o = 32 + idx * 16;
            rgn[o..o + 4].copy_from_slice(&l.to_le_bytes());
            rgn[o + 4..o + 8].copy_from_slice(&t.to_le_bytes());
            rgn[o + 8..o + 12].copy_from_slice(&r.to_le_bytes());
            rgn[o + 12..o + 16].copy_from_slice(&b.to_le_bytes());
        }
        rgn
    };

    let push_ext_clip = |emf: &mut Vec<u8>, mode: u32, rgn_bytes: &[u8]| {
        let mut body = Vec::with_capacity(8 + rgn_bytes.len());
        body.extend_from_slice(&(rgn_bytes.len() as u32).to_le_bytes());
        body.extend_from_slice(&mode.to_le_bytes());
        body.extend_from_slice(rgn_bytes);
        push_emf_rec(emf, EMR_EXTSELECTCLIPRGN, &body);
    };

    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    push_emf_brush(&mut emf, 1, 0, ColorRef::rgb(16, 185, 129), 0);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &1u32.to_le_bytes());

    // 1. RGN_COPY (5): clip = (10, 10, 100, 80)
    let rgn1 = build_rgndata((10, 10, 100, 80), &[(10, 10, 100, 80)]);
    push_ext_clip(&mut emf, 5, &rgn1);
    push_emf_rect(&mut emf, 0, 0, 150, 90);

    // 2. RGN_AND (1): intersect with (40, 20, 120, 60) => (40, 20, 100, 60), w=60, h=40
    let rgn2 = build_rgndata((40, 20, 120, 60), &[(40, 20, 120, 60)]);
    push_ext_clip(&mut emf, 1, &rgn2);
    push_emf_rect(&mut emf, 0, 0, 150, 90);

    // 3. Empty RgnData + RGN_COPY (5) => resets clip to unrestricted!
    push_ext_clip(&mut emf, 5, &[]);
    push_emf_rect(&mut emf, 120, 10, 180, 90);

    push_emf_eof(&mut emf);

    let scene = parse_emf_to_scene(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
    let clip_pushes: Vec<(f64, f64, f64, f64)> = scene
        .paint_ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::ClipRectPush {
                x,
                y,
                width,
                height,
            } => Some((*x, *y, *width, *height)),
            _ => None,
        })
        .collect();
    assert_eq!(clip_pushes.len(), 2);
    assert_eq!(clip_pushes[0], (10.0, 10.0, 90.0, 70.0));
    assert_eq!(clip_pushes[1], (40.0, 20.0, 60.0, 40.0));

    let clip_pops = scene
        .paint_ops
        .iter()
        .filter(|op| matches!(op, PaintOp::ClipPop))
        .count();
    assert_eq!(clip_pops, 2, "empty RGN_COPY reset must pop active clip");

    // Final element (3rd rect) must have clip: None
    let last_el = scene.elements.last().expect("at least 3 elements");
    match last_el {
        MetafileElement::Path { clip, .. } => assert!(
            clip.is_none(),
            "clip should be cleared after empty RGN_COPY"
        ),
        other => panic!("unexpected element: {other:?}"),
    }
}

#[test]
fn emf_gradient_fill_horizontal_vertical_and_triangle_mesh() {
    let mut emf = build_emf_header((0, 0, 300, 100), (0, 0, 0, 0), (0, 0), (0, 0));

    let push_rect_grad = |buf: &mut Vec<u8>,
                          mode: u32,
                          x0: i32,
                          y0: i32,
                          x1: i32,
                          y1: i32,
                          c0: (u16, u16, u16),
                          c1: (u16, u16, u16)| {
        let mut g = vec![0u8; 28 + 2 * 16 + 8];
        g[16..20].copy_from_slice(&2u32.to_le_bytes()); // nVer
        g[20..24].copy_from_slice(&1u32.to_le_bytes()); // nTri
        g[24..28].copy_from_slice(&mode.to_le_bytes());
        for (i, (x, y, (r, gr, b))) in [(x0, y0, c0), (x1, y1, c1)].iter().enumerate() {
            let o = 28 + i * 16;
            g[o..o + 4].copy_from_slice(&x.to_le_bytes());
            g[o + 4..o + 8].copy_from_slice(&y.to_le_bytes());
            g[o + 8..o + 10].copy_from_slice(&r.to_le_bytes());
            g[o + 10..o + 12].copy_from_slice(&gr.to_le_bytes());
            g[o + 12..o + 14].copy_from_slice(&b.to_le_bytes());
        }
        g[60..64].copy_from_slice(&0u32.to_le_bytes());
        g[64..68].copy_from_slice(&1u32.to_le_bytes());
        push_emf_rec(buf, EMR_GRADIENTFILL, &g);
    };

    // 1. Horizontal gradient (mode 0)
    push_rect_grad(&mut emf, 0, 0, 0, 90, 100, (0xFF00, 0, 0), (0, 0, 0xFF00));
    // 2. Vertical gradient (mode 1)
    push_rect_grad(
        &mut emf,
        1,
        100,
        0,
        190,
        100,
        (0, 0xFF00, 0),
        (0xFF00, 0xFF00, 0),
    );

    // 3. Triangle mesh (mode 2)
    let mut gtri = vec![0u8; 28 + 3 * 16 + 12];
    gtri[16..20].copy_from_slice(&3u32.to_le_bytes());
    gtri[20..24].copy_from_slice(&1u32.to_le_bytes());
    gtri[24..28].copy_from_slice(&2u32.to_le_bytes());
    for (i, (x, y, r, gr, b)) in [
        (200i32, 10i32, 0xFF00u16, 0u16, 0u16),
        (290, 10, 0, 0xFF00, 0),
        (245, 90, 0, 0, 0xFF00),
    ]
    .iter()
    .enumerate()
    {
        let o = 28 + i * 16;
        gtri[o..o + 4].copy_from_slice(&x.to_le_bytes());
        gtri[o + 4..o + 8].copy_from_slice(&y.to_le_bytes());
        gtri[o + 8..o + 10].copy_from_slice(&r.to_le_bytes());
        gtri[o + 10..o + 12].copy_from_slice(&gr.to_le_bytes());
        gtri[o + 12..o + 14].copy_from_slice(&b.to_le_bytes());
    }
    gtri[76..80].copy_from_slice(&0u32.to_le_bytes());
    gtri[80..84].copy_from_slice(&1u32.to_le_bytes());
    gtri[84..88].copy_from_slice(&2u32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_GRADIENTFILL, &gtri);
    push_emf_eof(&mut emf);

    let scene = parse_emf_to_scene(&emf, 0.0, 0.0, 300.0, 100.0).unwrap();
    let grads: Vec<(f64, Vec<(f64, ColorRef)>)> = scene
        .paint_ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::FillGradient {
                angle_deg, stops, ..
            } => Some((*angle_deg, stops.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        grads.len(),
        3,
        "H + V + Triangle gradients must emit 3 FillGradients"
    );
    assert!(
        (grads[0].0 - 0.0).abs() < 1e-4,
        "H gradient should be 0 deg"
    );
    assert_eq!(grads[0].1[0].1, ColorRef::rgb(255, 0, 0));
    assert_eq!(grads[0].1[1].1, ColorRef::rgb(0, 0, 255));
    assert!(
        (grads[1].0 - 90.0).abs() < 1e-4,
        "V gradient should be 90 deg"
    );

    let svg = scene.to_svg();
    assert_eq!(svg.matches("<linearGradient ").count(), 3);
    let png_bytes = rasterize_ops_to_png(scene.into_paint_ops(), 300.0, 100.0);
    let (_, _, non_white) = count_non_white_png_pixels(&png_bytes);
    assert!(non_white > 10_000);
}

#[test]
fn emf_alphablend_constant_alpha_and_per_pixel_src_alpha() {
    let build_ab_emf =
        |bmi: &[u8], bits: &[u8], src_const_alpha: u8, alpha_format: u8| -> Vec<u8> {
            let mut emf = build_emf_header((0, 0, 100, 100), (0, 0, 0, 0), (0, 0), (0, 0));
            let mut ab = vec![0u8; 100];
            ab[16..20].copy_from_slice(&10i32.to_le_bytes()); // xDest
            ab[20..24].copy_from_slice(&10i32.to_le_bytes()); // yDest
            ab[24..28].copy_from_slice(&40i32.to_le_bytes()); // cxDest
            ab[28..32].copy_from_slice(&40i32.to_le_bytes()); // cyDest
            // BLENDFUNCTION at offset 32: [BlendOp=0, BlendFlags=0, SourceConstantAlpha, AlphaFormat]
            ab[34] = src_const_alpha;
            ab[35] = alpha_format;
            ab[76..80].copy_from_slice(&108u32.to_le_bytes()); // offBmiSrc = 8 + 100
            ab[80..84].copy_from_slice(&(bmi.len() as u32).to_le_bytes());
            ab[84..88].copy_from_slice(&((108 + bmi.len()) as u32).to_le_bytes());
            ab[88..92].copy_from_slice(&(bits.len() as u32).to_le_bytes());
            ab[92..96].copy_from_slice(&2i32.to_le_bytes()); // cxSrc
            ab[96..100].copy_from_slice(&2i32.to_le_bytes()); // cySrc
            ab.extend_from_slice(bmi);
            ab.extend_from_slice(bits);
            push_emf_rec(&mut emf, EMR_ALPHABLEND, &ab);
            push_emf_eof(&mut emf);
            emf
        };

    // Case 1: 24-bpp DIB with constant alpha = 128 (~50%)
    let (bmi24, bits24) = make_24bpp_dib_2x2([[0, 0, 255]; 4]);
    let emf1 = build_ab_emf(&bmi24, &bits24, 128, 0);
    let ops1 = parse_emf_to_ops(&emf1, 0.0, 0.0, 100.0, 100.0).unwrap();
    let (w1, h1, rgba1) = decode_first_draw_image_png(&ops1);
    assert_eq!((w1, h1), (2, 2));
    assert!(
        (i32::from(rgba1[3]) - 128).abs() <= 2,
        "expected constant alpha ~128, got {}",
        rgba1[3]
    );

    // Case 2: 32-bpp BGRA with AC_SRC_ALPHA = 1 and distinct per-pixel alpha (0, 64, 192, 255)
    let (bmi32, bits32) = make_32bpp_bgra_dib_2x2([
        [0, 0, 0, 0],
        [0, 0, 64, 64],
        [0, 192, 0, 192],
        [255, 0, 0, 255],
    ]);
    let emf2 = build_ab_emf(&bmi32, &bits32, 255, 1);
    let ops2 = parse_emf_to_ops(&emf2, 0.0, 0.0, 100.0, 100.0).unwrap();
    let (w2, h2, rgba2) = decode_first_draw_image_png(&ops2);
    assert_eq!((w2, h2), (2, 2));
    assert_eq!(rgba2[3], 0);
    assert_eq!(rgba2[7], 64);
    assert_eq!(rgba2[11], 192);
    assert_eq!(rgba2[15], 255);
}

#[test]
fn emf_plus_objects_brushes_pens_paths_strings_and_graphics_state() {
    let mut emf = build_emf_header((0, 0, 300, 160), (0, 0, 0, 0), (0, 0), (0, 0));
    let mut plus = Vec::new();

    // Header (96x96 DPI)
    let mut hdr_data = vec![0u8; 16];
    hdr_data[8..12].copy_from_slice(&96u32.to_le_bytes());
    hdr_data[12..16].copy_from_slice(&96u32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_HEADER, 1, &hdr_data);

    // Object 1: Solid brush (emerald, 75% alpha = 0xC010B981)
    let mut solid_br = Vec::new();
    solid_br.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    solid_br.extend_from_slice(&0u32.to_le_bytes()); // BrushTypeSolidColor
    solid_br.extend_from_slice(&0xC010_B981u32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (1 << 8) | 1, &solid_br);

    // Object 2: Hatch brush (DiagonalCross = 5)
    let mut hatch_br = Vec::new();
    hatch_br.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    hatch_br.extend_from_slice(&1u32.to_le_bytes()); // BrushTypeHatchFill
    hatch_br.extend_from_slice(&5u32.to_le_bytes()); // HatchStyleDiagonalCross
    hatch_br.extend_from_slice(&0xFFDC_2626u32.to_le_bytes()); // fg red
    hatch_br.extend_from_slice(&0xFFFE_F9C3u32.to_le_bytes()); // bg light yellow
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (1 << 8) | 2, &hatch_br);

    // Object 3: Pen (width 3.0, navy)
    let mut pen = Vec::new();
    pen.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    pen.extend_from_slice(&0u32.to_le_bytes());
    pen.extend_from_slice(&0u32.to_le_bytes());
    pen.extend_from_slice(&2u32.to_le_bytes()); // UnitPixel
    pen.extend_from_slice(&3.0f32.to_le_bytes());
    pen.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    pen.extend_from_slice(&0u32.to_le_bytes());
    pen.extend_from_slice(&0xFF1E_3A8Au32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (2 << 8) | 3, &pen);

    // Object 4: Path (Start -> Line -> Cubic Bezier -> CloseSubpath)
    // 5 float points: (0,0), (40,0), (60,20), (40,50), (0,40)
    // Types: 0=Start, 1=Line, 3=Bezier, 3=Bezier, 0x83=Bezier|CloseSubpath
    let mut path_obj = Vec::new();
    path_obj.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    path_obj.extend_from_slice(&5u32.to_le_bytes()); // PathPointCount
    path_obj.extend_from_slice(&0u32.to_le_bytes()); // float points, uncompressed
    for (x, y) in [
        (0.0f32, 0.0f32),
        (40.0, 0.0),
        (60.0, 20.0),
        (40.0, 50.0),
        (0.0, 40.0),
    ] {
        path_obj.extend_from_slice(&x.to_le_bytes());
        path_obj.extend_from_slice(&y.to_le_bytes());
    }
    path_obj.extend_from_slice(&[0x00, 0x01, 0x03, 0x03, 0x83]);
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (3 << 8) | 4, &path_obj);

    // Object 5: Font ("Noto Sans", 16px, Bold | Italic = 3)
    let mut font_obj = Vec::new();
    font_obj.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    font_obj.extend_from_slice(&16.0f32.to_le_bytes());
    font_obj.extend_from_slice(&2u32.to_le_bytes());
    font_obj.extend_from_slice(&3u32.to_le_bytes()); // Bold + Italic
    font_obj.extend_from_slice(&0u32.to_le_bytes());
    let fam: Vec<u16> = "Noto Sans".encode_utf16().collect();
    font_obj.extend_from_slice(&(fam.len() as u32).to_le_bytes());
    for u in fam {
        font_obj.extend_from_slice(&u.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (6 << 8) | 5, &font_obj);

    // Graphics state: Save(7) -> Translate(20,15) -> SetClipRect -> FillPath(slot 4, brush 1) -> DrawPath(slot 4, pen 3) -> Restore(7)
    push_emfplus_rec(&mut plus, EMFPLUS_SAVE, 0, &7u32.to_le_bytes());
    let mut tr = Vec::new();
    tr.extend_from_slice(&20.0f32.to_le_bytes());
    tr.extend_from_slice(&15.0f32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_TRANSLATEWORLDTRANSFORM, 0, &tr);
    let mut clip = Vec::new();
    for f in [0.0f32, 0.0, 120.0, 100.0] {
        clip.extend_from_slice(&f.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_SETCLIPRECT, 0, &clip);
    push_emfplus_rec(&mut plus, EMFPLUS_FILLPATH, 4, &1u32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_DRAWPATH, 4, &3u32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_RESTORE, 0, &7u32.to_le_bytes());

    // BeginContainerNoParams(9) -> Scale + Rotate + SetWorldTransform + ResetWorldTransform -> FillRects with hatch brush 2 -> EndContainer(9)
    push_emfplus_rec(
        &mut plus,
        EMFPLUS_BEGINCONTAINERNOPARAMS,
        0,
        &9u32.to_le_bytes(),
    );
    let mut sc = Vec::new();
    sc.extend_from_slice(&1.5f32.to_le_bytes());
    sc.extend_from_slice(&1.5f32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_SCALEWORLDTRANSFORM, 0, &sc);
    push_emfplus_rec(
        &mut plus,
        EMFPLUS_ROTATEWORLDTRANSFORM,
        0,
        &15.0f32.to_le_bytes(),
    );
    let mut xf = Vec::new();
    for f in [1.0f32, 0.0, 0.0, 1.0, 110.0, 20.0] {
        xf.extend_from_slice(&f.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_SETWORLDTRANSFORM, 0, &xf);
    let mut fr = Vec::new();
    fr.extend_from_slice(&2u32.to_le_bytes()); // brush 2 (hatch)
    fr.extend_from_slice(&1u32.to_le_bytes());
    for f in [0.0f32, 0.0, 70.0, 50.0] {
        fr.extend_from_slice(&f.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_FILLRECTS, 0, &fr);
    push_emfplus_rec(&mut plus, EMFPLUS_RESETWORLDTRANSFORM, 0, &[]);
    push_emfplus_rec(&mut plus, EMFPLUS_RESETCLIP, 0, &[]);
    push_emfplus_rec(&mut plus, EMFPLUS_ENDCONTAINER, 0, &9u32.to_le_bytes());

    // DrawString with Unicode text
    let mut ds = Vec::new();
    ds.extend_from_slice(&0xFF0F_172Au32.to_le_bytes()); // inline ARGB
    ds.extend_from_slice(&0u32.to_le_bytes()); // format id
    let msg: Vec<u16> = "EMF+ 벡터".encode_utf16().collect();
    ds.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    for f in [20.0f32, 100.0, 220.0, 40.0] {
        ds.extend_from_slice(&f.to_le_bytes());
    }
    for u in msg {
        ds.extend_from_slice(&u.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_DRAWSTRING, 0x8000 | 5, &ds);
    push_emfplus_rec(&mut plus, EMFPLUS_EOF, 0, &[]);

    push_emfplus_comment(&mut emf, &plus);
    push_emf_eof(&mut emf);

    // Direct try_parse_emf_plus must succeed
    let plus_scene = try_parse_emf_plus(&emf, 0.0, 0.0, 300.0, 160.0, 0)
        .expect("clean EMF+ stream must succeed");
    assert!(plus_scene.paint_ops.iter().any(|op| matches!(op, PaintOp::FillPath { cmds, .. } if cmds.iter().any(|c| matches!(c, PathCmd::CurveTo { .. })))));
    assert!(plus_scene.paint_ops.iter().any(|op| matches!(op, PaintOp::StrokePath { cmds, .. } if cmds.iter().any(|c| matches!(c, PathCmd::CurveTo { .. })))));
    assert!(
        plus_scene
            .paint_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillHatch { .. }))
    );
    assert!(plus_scene.paint_ops.iter().any(|op| matches!(op, PaintOp::TextRun { text, bold: true, italic: true, .. } if text == "EMF+ 벡터")));

    let svg = plus_scene.to_svg();
    assert!(svg.contains("<pattern "));
    assert!(svg.contains("EMF+ 벡터"));

    let png_bytes = rasterize_ops_to_png(plus_scene.into_paint_ops(), 300.0, 160.0);
    let (_, _, non_white) = count_non_white_png_pixels(&png_bytes);
    assert!(non_white > 1500);
}

#[test]
fn emf_plus_fail_closed_getdc_and_unsupported_record_fallback() {
    // Case A: GetDC followed by real GDI drawing (EMR_RECTANGLE) -> MUST fail closed to GDI EMF!
    let mut emf_interleaved = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    let mut c1 = Vec::new();
    push_emfplus_rec(&mut c1, EMFPLUS_HEADER, 1, &[0u8; 16]);
    // Pre-GetDC EMF+ FillRects (inline red)
    let mut fr = Vec::new();
    fr.extend_from_slice(&0xFFFF_0000u32.to_le_bytes());
    fr.extend_from_slice(&1u32.to_le_bytes());
    for f in [5.0f32, 5.0, 40.0, 40.0] {
        fr.extend_from_slice(&f.to_le_bytes());
    }
    push_emfplus_rec(&mut c1, EMFPLUS_FILLRECTS, 0x8000, &fr);
    push_emfplus_rec(&mut c1, EMFPLUS_GETDC, 0, &[]);
    push_emfplus_comment(&mut emf_interleaved, &c1);

    // Interleaved GDI drawing with distinct green brush
    let gdi_green = ColorRef::rgb(22, 163, 74);
    push_emf_brush(&mut emf_interleaved, 1, 0, gdi_green, 0);
    push_emf_rec(&mut emf_interleaved, EMR_SELECTOBJECT, &1u32.to_le_bytes());
    push_emf_rect(&mut emf_interleaved, 50, 10, 180, 90);

    let mut c2 = Vec::new();
    push_emfplus_rec(&mut c2, EMFPLUS_EOF, 0, &[]);
    push_emfplus_comment(&mut emf_interleaved, &c2);
    push_emf_eof(&mut emf_interleaved);

    assert!(
        try_parse_emf_plus(&emf_interleaved, 0.0, 0.0, 200.0, 100.0, 0).is_none(),
        "GetDC with interleaved GDI drawing must fail closed"
    );
    let fallback_ops = parse_emf_to_ops(&emf_interleaved, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(
        fallback_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillRect { color, .. } if *color == gdi_green)),
        "fallback GDI EMF must emit the green GDI rectangle"
    );

    // Case B: GetDC followed ONLY by benign GDI state records (no drawing) -> EMF+ succeeds!
    let mut emf_benign = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    push_emfplus_comment(&mut emf_benign, &c1);
    push_emf_rec(&mut emf_benign, EMR_SAVEDC, &[]);
    push_emf_rec(&mut emf_benign, EMR_RESTOREDC, &(-1i32).to_le_bytes());
    push_emfplus_comment(&mut emf_benign, &c2);
    push_emf_eof(&mut emf_benign);

    let benign_scene = try_parse_emf_plus(&emf_benign, 0.0, 0.0, 200.0, 100.0, 0)
        .expect("GetDC with only non-drawing GDI records should keep EMF+ playback");
    assert!(
        benign_scene
            .paint_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillPath { .. }))
    );

    // Case C: Unknown EMF+ record type (0x40FF) -> fail closed to GDI EMF!
    let mut emf_unknown = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    let mut bad_plus = Vec::new();
    push_emfplus_rec(&mut bad_plus, EMFPLUS_HEADER, 1, &[0u8; 16]);
    push_emfplus_rec(&mut bad_plus, 0x40FF, 0, &[1, 2, 3, 4]);
    push_emfplus_rec(&mut bad_plus, EMFPLUS_EOF, 0, &[]);
    push_emfplus_comment(&mut emf_unknown, &bad_plus);
    push_emf_brush(&mut emf_unknown, 1, 0, gdi_green, 0);
    push_emf_rec(&mut emf_unknown, EMR_SELECTOBJECT, &1u32.to_le_bytes());
    push_emf_rect(&mut emf_unknown, 10, 10, 90, 90);
    push_emf_eof(&mut emf_unknown);

    assert!(try_parse_emf_plus(&emf_unknown, 0.0, 0.0, 200.0, 100.0, 0).is_none());
    let unk_ops = parse_emf_to_ops(&emf_unknown, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(
        unk_ops
            .iter()
            .any(|op| matches!(op, PaintOp::FillRect { color, .. } if *color == gdi_green))
    );
}

#[test]
fn emf_and_emf_plus_malformed_truncated_and_dos_resilience() {
    // 1. Auto-detect rejects random garbage
    assert!(!is_emf(b"not an emf at all"));
    assert!(parse_metafile_to_ops(b"garbage bytes", 0.0, 0.0, 100.0, 100.0).is_err());

    // 2. Every prefix truncation of sample EMF never panics
    let sample = build_sample_emf();
    for cut in 0..sample.len() {
        let _ = parse_emf_to_ops(&sample[..cut], 0.0, 0.0, 200.0, 100.0);
    }

    // 3. Adversarial EMF: extreme i32 bounds, OOB ExtTextOutW offsets, huge Polygon count, unaligned rsize
    let mut adv = build_emf_header(
        (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        (1000, 1000),
        (254, 254),
    );
    // OOB ExtTextOutW string offset
    let mut bad_eto = vec![0u8; 72];
    bad_eto[36..40].copy_from_slice(&5000u32.to_le_bytes()); // nChars = 5000
    bad_eto[40..44].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes()); // OOB offString
    push_emf_rec(&mut adv, EMR_EXTTEXTOUTW, &bad_eto);

    // Huge polygon count
    let mut bad_poly = vec![0u8; 24];
    bad_poly[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    push_emf_rec(&mut adv, EMR_POLYGON, &bad_poly);

    // Malformed EMF+ comment with huge path point count + truncated continuation + bad record size
    let mut bad_plus = Vec::new();
    push_emfplus_rec(&mut bad_plus, EMFPLUS_HEADER, 1, &[0u8; 16]);
    let mut huge_path = Vec::new();
    huge_path.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    huge_path.extend_from_slice(&10_000_000u32.to_le_bytes()); // 10M points!
    huge_path.extend_from_slice(&0u32.to_le_bytes());
    push_emfplus_rec(&mut bad_plus, EMFPLUS_OBJECT, (3 << 8) | 1, &huge_path);
    // Continuation claiming 500MB total size
    let mut huge_cont = Vec::new();
    huge_cont.extend_from_slice(&(500u32 * 1024 * 1024).to_le_bytes());
    huge_cont.extend_from_slice(&[0u8; 16]);
    push_emfplus_rec(
        &mut bad_plus,
        EMFPLUS_OBJECT,
        0x8000 | (1 << 8) | 2,
        &huge_cont,
    );
    // Zero-size EMF+ record (loop trap)
    bad_plus.extend_from_slice(&EMFPLUS_EOF.to_le_bytes());
    bad_plus.extend_from_slice(&0u16.to_le_bytes());
    bad_plus.extend_from_slice(&0u32.to_le_bytes()); // size = 0!
    bad_plus.extend_from_slice(&0u32.to_le_bytes());
    push_emfplus_comment(&mut adv, &bad_plus);

    // Non-4-byte-aligned EMF record size
    adv.extend_from_slice(&EMR_RECTANGLE.to_le_bytes());
    adv.extend_from_slice(&13u32.to_le_bytes());
    adv.extend_from_slice(&[0u8; 16]);

    assert!(try_parse_emf_plus(&adv, 0.0, 0.0, 100.0, 100.0, 0).is_none());
    let ops = parse_emf_to_ops(&adv, 0.0, 0.0, 100.0, 100.0).unwrap();
    assert!(ops.is_empty());

    // 4. Direct DIB decoder rejects zero/overflow/huge dimensions cleanly
    let mut bad_bmi = vec![0u8; 40];
    bad_bmi[0..4].copy_from_slice(&40u32.to_le_bytes());
    bad_bmi[4..8].copy_from_slice(&i32::MIN.to_le_bytes());
    bad_bmi[8..12].copy_from_slice(&i32::MIN.to_le_bytes());
    bad_bmi[14..16].copy_from_slice(&32u16.to_le_bytes());
    assert!(decode_dib(&bad_bmi, &[0u8; 32]).is_none());
}

// ============================================================================
// 3. OOXML Chart Engine E2E Tests
// ============================================================================

fn wrap_chart_xml(title: &str, plot_body: &str, axes_xml: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{title}</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      {plot_body}
      {axes_xml}
    </c:plotArea>
    <c:legend><c:legendPos val="b"/></c:legend>
  </c:chart>
</c:chartSpace>"#
    )
}

fn cat_val_series(idx: usize, name: &str, vals: &[f64]) -> String {
    let cats = ["Q1", "Q2", "Q3", "Q4"];
    let mut cat_pts = String::new();
    for (i, c) in cats.iter().enumerate() {
        cat_pts.push_str(&format!(r#"<c:pt idx="{i}"><c:v>{c}</c:v></c:pt>"#));
    }
    let mut val_pts = String::new();
    for (i, v) in vals.iter().enumerate() {
        val_pts.push_str(&format!(r#"<c:pt idx="{i}"><c:v>{v}</c:v></c:pt>"#));
    }
    format!(
        r#"<c:ser>
  <c:idx val="{idx}"/><c:order val="{idx}"/>
  <c:tx><c:v>{name}</c:v></c:tx>
  <c:cat><c:strRef><c:strCache><c:ptCount val="4"/>{cat_pts}</c:strCache></c:strRef></c:cat>
  <c:val><c:numRef><c:numCache><c:ptCount val="{}"/>{val_pts}</c:numCache></c:numRef></c:val>
</c:ser>"#,
        vals.len()
    )
}

#[test]
fn ooxml_all_18_chart_families_parse_layout_render_ops_svg_and_png() {
    let std_axes = r#"<c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>
<c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/><c:crossAx val="1"/></c:valAx>"#;
    let bar_axes = r#"<c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="l"/><c:crossAx val="2"/></c:catAx>
<c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="b"/><c:crossAx val="1"/></c:valAx>"#;
    let xy_axes = r#"<c:valAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/><c:crossAx val="2"/></c:valAx>
<c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/><c:crossAx val="1"/></c:valAx>"#;

    let s2 = format!(
        "{}\n{}",
        cat_val_series(0, "Alpha", &[30.0, 55.0, 42.0, 75.0]),
        cat_val_series(1, "Beta", &[20.0, 35.0, 60.0, 48.0])
    );
    let s1 = cat_val_series(0, "Share", &[40.0, 30.0, 20.0, 10.0]);
    let s_stock = format!(
        "{}\n{}\n{}\n{}",
        cat_val_series(0, "Open", &[100.0, 112.0, 108.0, 120.0]),
        cat_val_series(1, "High", &[122.0, 128.0, 125.0, 138.0]),
        cat_val_series(2, "Low", &[92.0, 104.0, 99.0, 115.0]),
        cat_val_series(3, "Close", &[115.0, 108.0, 121.0, 132.0])
    );
    let s_surface = format!(
        "{}\n{}\n{}",
        cat_val_series(0, "Row1", &[10.0, 25.0, 40.0, 30.0]),
        cat_val_series(1, "Row2", &[20.0, 50.0, 70.0, 45.0]),
        cat_val_series(2, "Row3", &[15.0, 35.0, 55.0, 80.0])
    );
    let s_xy = r#"<c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>XY</c:v></c:tx>
  <c:xVal><c:numRef><c:numCache><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>3</c:v></c:pt><c:pt idx="2"><c:v>6</c:v></c:pt><c:pt idx="3"><c:v>10</c:v></c:pt></c:numCache></c:numRef></c:xVal>
  <c:yVal><c:numRef><c:numCache><c:pt idx="0"><c:v>12</c:v></c:pt><c:pt idx="1"><c:v>28</c:v></c:pt><c:pt idx="2"><c:v>22</c:v></c:pt><c:pt idx="3"><c:v>44</c:v></c:pt></c:numCache></c:numRef></c:yVal>
</c:ser>"#;
    let s_bubble = r#"<c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>Bub</c:v></c:tx>
  <c:xVal><c:numRef><c:numCache><c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>5</c:v></c:pt><c:pt idx="2"><c:v>8</c:v></c:pt></c:numCache></c:numRef></c:xVal>
  <c:yVal><c:numRef><c:numCache><c:pt idx="0"><c:v>15</c:v></c:pt><c:pt idx="1"><c:v>35</c:v></c:pt><c:pt idx="2"><c:v>25</c:v></c:pt></c:numCache></c:numRef></c:yVal>
  <c:bubbleSize><c:numRef><c:numCache><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>30</c:v></c:pt><c:pt idx="2"><c:v>20</c:v></c:pt></c:numCache></c:numRef></c:bubbleSize>
</c:ser>"#;

    let cases: Vec<(ChartFamily, String)> = vec![
        (
            ChartFamily::Column,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:barChart><c:barDir val=\"col\"/><c:grouping val=\"clustered\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:barChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Column3D,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:bar3DChart><c:barDir val=\"col\"/><c:grouping val=\"clustered\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:bar3DChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Bar,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:barChart><c:barDir val=\"bar\"/><c:grouping val=\"clustered\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:barChart>"
                ),
                bar_axes,
            ),
        ),
        (
            ChartFamily::Bar3D,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:bar3DChart><c:barDir val=\"bar\"/><c:grouping val=\"clustered\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:bar3DChart>"
                ),
                bar_axes,
            ),
        ),
        (
            ChartFamily::Line,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:lineChart><c:grouping val=\"standard\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:lineChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Line3D,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:line3DChart><c:grouping val=\"standard\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:line3DChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Area,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:areaChart><c:grouping val=\"stacked\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:areaChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Area3D,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:area3DChart><c:grouping val=\"standard\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:area3DChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Pie,
            wrap_chart_xml("Chart", &format!("<c:pieChart>{s1}</c:pieChart>"), ""),
        ),
        (
            ChartFamily::Pie3D,
            wrap_chart_xml("Chart", &format!("<c:pie3DChart>{s1}</c:pie3DChart>"), ""),
        ),
        (
            ChartFamily::Doughnut,
            wrap_chart_xml(
                "Chart",
                &format!("<c:doughnutChart><c:holeSize val=\"55\"/>{s1}</c:doughnutChart>"),
                "",
            ),
        ),
        (
            ChartFamily::OfPie,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:ofPieChart><c:ofPieType val=\"bar\"/><c:splitType val=\"pos\"/><c:splitPos val=\"2\"/>{s1}</c:ofPieChart>"
                ),
                "",
            ),
        ),
        (
            ChartFamily::Scatter,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:scatterChart><c:scatterStyle val=\"smoothMarker\"/>{s_xy}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:scatterChart>"
                ),
                xy_axes,
            ),
        ),
        (
            ChartFamily::Bubble,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:bubbleChart>{s_bubble}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:bubbleChart>"
                ),
                xy_axes,
            ),
        ),
        (
            ChartFamily::Radar,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:radarChart><c:radarStyle val=\"filled\"/>{s2}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:radarChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Stock,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:stockChart>{s_stock}<c:hiLowLines/><c:upDownBars><c:gapWidth val=\"150\"/></c:upDownBars><c:axId val=\"1\"/><c:axId val=\"2\"/></c:stockChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Surface,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:surfaceChart>{s_surface}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:surfaceChart>"
                ),
                std_axes,
            ),
        ),
        (
            ChartFamily::Surface3D,
            wrap_chart_xml(
                "Chart",
                &format!(
                    "<c:surface3DChart>{s_surface}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:surface3DChart>"
                ),
                std_axes,
            ),
        ),
    ];

    assert_eq!(cases.len(), 18, "must test all 18 ChartFamily variants");
    let mut seen_families = HashSet::new();
    let mut svg_signatures = HashSet::new();

    for (expected_family, xml) in &cases {
        let model = parse_chart_model(xml)
            .unwrap_or_else(|e| panic!("parse_chart_model failed for {expected_family:?}: {e}"));
        assert_eq!(model.primary_family(), *expected_family);
        seen_families.insert(*expected_family);

        let theme = ChartTheme::for_model(&model);
        let layout = compute_chart_layout(&model, &theme, 0.0, 0.0, 420.0, 260.0);
        assert!(
            layout.plot_rect.w > 40.0 && layout.plot_rect.h > 40.0,
            "plot_rect too small for {expected_family:?}"
        );

        let ops = render_chart_model(&model, 0.0, 0.0, 420.0, 260.0);
        let geom_ops = ops
            .iter()
            .filter(|op| {
                matches!(
                    op,
                    PaintOp::FillRect { .. }
                        | PaintOp::FillPath { .. }
                        | PaintOp::StrokePath { .. }
                        | PaintOp::StrokeLine { .. }
                        | PaintOp::DrawEllipse { .. }
                )
            })
            .count();
        assert!(
            geom_ops >= 4,
            "{expected_family:?} produced too few geometry ops: {geom_ops}"
        );

        let svg = render_chart_to_svg(&model, 420.0, 260.0);
        assert!(svg.starts_with("<svg ") && svg.contains("</svg>"));
        // All 18 families share identical title "Chart", so unique SVGs prove distinct geometry!
        svg_signatures.insert(svg);

        let png_bytes = rasterize_ops_to_png(ops, 420.0, 260.0);
        let (pw, ph, non_white) = count_non_white_png_pixels(&png_bytes);
        assert!(pw >= 300 && ph >= 200);
        assert!(
            non_white > 1500,
            "{expected_family:?} PNG had too few non-white pixels: {non_white}"
        );
    }

    assert_eq!(seen_families.len(), 18);
    assert_eq!(
        svg_signatures.len(),
        18,
        "expected all 18 chart families to produce distinct SVG geometry"
    );
}

#[test]
fn ooxml_combo_dual_axis_bar_plus_line_secondary_axis() {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>매출 vs 성장률</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/><c:grouping val="clustered"/>
        {}
        <c:axId val="10"/><c:axId val="20"/>
      </c:barChart>
      <c:lineChart>
        <c:grouping val="standard"/>
        {}
        <c:axId val="30"/><c:axId val="40"/>
      </c:lineChart>
      <c:catAx><c:axId val="10"/><c:scaling/><c:axPos val="b"/><c:crossAx val="20"/></c:catAx>
      <c:valAx>
        <c:axId val="20"/><c:scaling/><c:axPos val="l"/><c:crossAx val="10"/>
        <c:title><c:tx><c:rich><a:p><a:r><a:t>매출액</a:t></a:r></a:p></c:rich></c:tx></c:title>
      </c:valAx>
      <c:catAx><c:axId val="30"/><c:scaling/><c:delete val="1"/><c:axPos val="t"/><c:crossAx val="40"/></c:catAx>
      <c:valAx>
        <c:axId val="40"/><c:scaling><c:min val="0"/><c:max val="1"/></c:scaling><c:axPos val="r"/><c:crossAx val="30"/>
        <c:numFmt formatCode="0%" sourceLinked="0"/>
        <c:title><c:tx><c:rich><a:p><a:r><a:t>성장률</a:t></a:r></a:p></c:rich></c:tx></c:title>
      </c:valAx>
    </c:plotArea>
    <c:legend><c:legendPos val="b"/></c:legend>
  </c:chart>
</c:chartSpace>"#,
        cat_val_series(0, "매출", &[120.0, 180.0, 150.0, 210.0]),
        cat_val_series(1, "성장률", &[0.15, 0.45, 0.30, 0.80]),
    );

    let model = parse_chart_model(&xml).unwrap();
    assert_eq!(model.plots.len(), 2);
    assert_eq!(model.plots[0].family, ChartFamily::Column);
    assert_eq!(model.plots[1].family, ChartFamily::Line);

    let bindings = resolve_axis_bindings(&model);
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].axis_group, 0);
    assert_eq!(
        bindings[1].axis_group, 1,
        "plot 1 must bind to secondary right axis"
    );
    let sec_ax = model
        .axes
        .iter()
        .find(|a| a.id == 40)
        .expect("secondary valAx id=40");
    assert_eq!(sec_ax.pos, AxisPos::Right);

    let theme = ChartTheme::for_model(&model);
    let layout = compute_chart_layout(&model, &theme, 0.0, 0.0, 480.0, 280.0);
    let ops = render_chart_model(&model, 0.0, 0.0, 480.0, 280.0);

    // Bars (FillRect inside plot) + Line (StrokePath/StrokeLine) both present
    let bar_rects = ops
        .iter()
        .filter(|op| matches!(op, PaintOp::FillRect { x, width, height, .. } if *x >= layout.plot_rect.x - 1.0 && *x + *width <= layout.plot_rect.right() + 1.0 && *height > 5.0))
        .count();
    assert!(bar_rects >= 4, "expected 4 column bars, got {bar_rects}");
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. } | PaintOp::StrokeLine { .. }))
    );

    // Secondary percentage ticks positioned on the right of plot_rect
    let right_pct_ticks = ops
        .iter()
        .filter(|op| matches!(op, PaintOp::TextRun { x, text, .. } if text.ends_with('%') && *x >= layout.plot_rect.right() - 2.0))
        .count();
    assert!(
        right_pct_ticks >= 3,
        "expected secondary '%' ticks on right side, got {right_pct_ticks}"
    );

    // Both primary & secondary axis titles rendered
    let has_text = |needle: &str| {
        ops.iter().any(|op| {
            matches!(op, PaintOp::TextRun { text, .. } | PaintOp::RotatedTextRun { text, .. } if text == needle)
        })
    };
    assert!(has_text("매출액"));
    assert!(has_text("성장률"));
}

#[test]
fn ooxml_logarithmic_axis_scale_and_excel_numfmt_formatting() {
    // 1. Base-10 logarithmic scale
    let log10_spec = AxisSpec {
        log_base: Some(10.0),
        ..AxisSpec::default()
    };
    let scale = solve_axis_scale(1.0, 1000.0, Some(&log10_spec), false, false, false);
    assert_eq!(scale.log_base, Some(10.0));
    assert!((scale.min - 1.0).abs() < 1e-6);
    assert!((scale.max - 1000.0).abs() < 1e-6);
    assert_eq!(scale.ticks, vec![1.0, 10.0, 100.0, 1000.0]);
    assert!((scale.value_to_norm(10.0).unwrap() - (1.0 / 3.0)).abs() < 1e-4);
    assert!((scale.value_to_norm(100.0).unwrap() - (2.0 / 3.0)).abs() < 1e-4);
    assert!(
        scale.value_to_norm(0.0).is_none(),
        "log(0) must return None"
    );
    assert!(
        scale.value_to_norm(-10.0).is_none(),
        "log(negative) must return None"
    );

    // 2. Reversed base-2 logarithmic scale
    let log2_rev = AxisSpec {
        log_base: Some(2.0),
        orientation_reversed: true,
        ..AxisSpec::default()
    };
    let scale2 = solve_axis_scale(1.0, 16.0, Some(&log2_rev), false, false, false);
    assert!((scale2.value_to_norm(1.0).unwrap() - 1.0).abs() < 1e-4);
    assert!((scale2.value_to_norm(16.0).unwrap() - 0.0).abs() < 1e-4);
    assert!((scale2.value_to_norm(4.0).unwrap() - 0.5).abs() < 1e-4);

    // 3. Display units
    let thousands_spec = AxisSpec {
        disp_unit_builtin: Some(DispUnitBuiltIn::Thousands),
        ..AxisSpec::default()
    };
    let scale_k = solve_axis_scale(0.0, 50_000.0, Some(&thousands_spec), true, false, false);
    assert!((scale_k.disp_unit_divisor - 1000.0).abs() < 1e-6);
    assert!((scale_k.display_value(25_000.0) - 25.0).abs() < 1e-6);
    assert!(scale_k.disp_unit_caption.is_some());

    // 4. Excel numFmt formatting engine
    assert_eq!(format_excel_number(1234.5, "$#,##0.00"), "$1,234.50");
    assert_eq!(format_excel_number(9876543.0, "#,##0"), "9,876,543");
    assert_eq!(format_excel_number(0.375, "0.0%"), "37.5%");
    assert_eq!(format_excel_number(-42.0, "#,##0;(#,##0);\"-\""), "(42)");
    assert_eq!(format_excel_number(0.0, "#,##0;(#,##0);\"-\""), "-");
    let sci = format_excel_number(12345.0, "0.00E+00");
    assert!(
        sci.starts_with("1.23E+") || sci.starts_with("1.23e+"),
        "unexpected sci: {sci}"
    );
    // Excel serial dates: 45292 in 1900 epoch = 2024-01-01; 1904 epoch shifts by +4 years + 1 day
    let d1900 = format_excel_number_with_epoch(45292.0, "yyyy-mm-dd", false);
    let d1904 = format_excel_number_with_epoch(45292.0, "yyyy-mm-dd", true);
    assert_eq!(d1900, "2024-01-01");
    assert_eq!(d1904, "2028-01-02");

    // 5. E2E XML logBase + numFmt rendering
    let log_xml = wrap_chart_xml(
        "Log Scale",
        &format!(
            "<c:lineChart><c:grouping val=\"standard\"/>{}<c:axId val=\"1\"/><c:axId val=\"2\"/></c:lineChart>",
            cat_val_series(0, "Growth", &[1.0, 10.0, 100.0, 1000.0])
        ),
        r#"<c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>
<c:valAx><c:axId val="2"/><c:scaling><c:logBase val="10"/></c:scaling><c:axPos val="l"/><c:numFmt formatCode="$#,##0" sourceLinked="0"/><c:crossAx val="1"/></c:valAx>"#,
    );
    let model = parse_chart_model(&log_xml).unwrap();
    let ops = render_chart_model(&model, 0.0, 0.0, 420.0, 260.0);
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text == "$1,000"))
    );
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text == "$10"))
    );
}

#[test]
fn ooxml_all_six_trendline_types_analytical_and_rendered() {
    // 1. Linear: y = 2.5x + 10
    let lin_pts: Vec<(f64, f64)> = (1..=6)
        .map(|i| (i as f64, 2.5 * (i as f64) + 10.0))
        .collect();
    let lin = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::Linear,
            forward: 2.0,
            backward: 0.5,
            ..Default::default()
        },
        &lin_pts,
    )
    .expect("linear fit");
    assert!((lin.coefficients[0] - 10.0).abs() < 1e-6);
    assert!((lin.coefficients[1] - 2.5).abs() < 1e-6);
    assert!((lin.r_squared.unwrap() - 1.0).abs() < 1e-6);
    assert!((lin.eval_points.first().unwrap().0 - 0.5).abs() < 1e-6);
    assert!((lin.eval_points.last().unwrap().0 - 8.0).abs() < 1e-6);

    // Forced intercept = 0 on y = 3x
    let forced_pts: Vec<(f64, f64)> = (1..=5).map(|i| (i as f64, 3.0 * i as f64)).collect();
    let lin_forced = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::Linear,
            intercept: Some(0.0),
            ..Default::default()
        },
        &forced_pts,
    )
    .expect("forced-intercept linear fit");
    assert!(lin_forced.coefficients[0].abs() < 1e-9);
    assert!((lin_forced.coefficients[1] - 3.0).abs() < 1e-6);

    // 2. Exponential: y = 3 * e^(0.4x)
    let exp_pts: Vec<(f64, f64)> = (1..=6)
        .map(|i| (i as f64, 3.0 * (0.4 * i as f64).exp()))
        .collect();
    let exp_fit = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::Exponential,
            ..Default::default()
        },
        &exp_pts,
    )
    .expect("exponential fit");
    assert!((exp_fit.coefficients[0] - 3.0).abs() < 1e-4);
    assert!((exp_fit.coefficients[1] - 0.4).abs() < 1e-4);
    assert!(exp_fit.r_squared.unwrap() > 0.9999);

    // 3. Logarithmic: y = 4 * ln(x) + 2
    let log_pts: Vec<(f64, f64)> = (1..=6)
        .map(|i| (i as f64, 4.0 * (i as f64).ln() + 2.0))
        .collect();
    let log_fit = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::Logarithmic,
            ..Default::default()
        },
        &log_pts,
    )
    .expect("logarithmic fit");
    assert!((log_fit.coefficients[0] - 2.0).abs() < 1e-4);
    assert!((log_fit.coefficients[1] - 4.0).abs() < 1e-4);
    assert!(log_fit.r_squared.unwrap() > 0.9999);

    // 4. Power: y = 2 * x^1.5
    let pow_pts: Vec<(f64, f64)> = (1..=6)
        .map(|i| (i as f64, 2.0 * (i as f64).powf(1.5)))
        .collect();
    let pow_fit = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::Power,
            ..Default::default()
        },
        &pow_pts,
    )
    .expect("power fit");
    assert!((pow_fit.coefficients[0] - 2.0).abs() < 1e-4);
    assert!((pow_fit.coefficients[1] - 1.5).abs() < 1e-4);
    assert!(pow_fit.r_squared.unwrap() > 0.9999);

    // 5. Polynomial (order 2): y = 1 + 2x + 3x^2
    let poly_pts: Vec<(f64, f64)> = (0..=5)
        .map(|i| {
            let x = i as f64;
            (x, 1.0 + 2.0 * x + 3.0 * x * x)
        })
        .collect();
    let poly_fit = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::Polynomial(2),
            ..Default::default()
        },
        &poly_pts,
    )
    .expect("polynomial fit");
    assert!((poly_fit.coefficients[0] - 1.0).abs() < 1e-4);
    assert!((poly_fit.coefficients[1] - 2.0).abs() < 1e-4);
    assert!((poly_fit.coefficients[2] - 3.0).abs() < 1e-4);
    assert!(poly_fit.r_squared.unwrap() > 0.9999);

    // 6. Moving Average (period 3): [10, 20, 30, 40, 50] -> [(3,20), (4,30), (5,40)]
    let ma_pts = vec![
        (1.0, 10.0),
        (2.0, 20.0),
        (3.0, 30.0),
        (4.0, 40.0),
        (5.0, 50.0),
    ];
    let ma_fit = fit_trendline(
        &TrendlineSpec {
            kind: TrendlineKind::MovingAvg(3),
            ..Default::default()
        },
        &ma_pts,
    )
    .expect("moving avg fit");
    assert_eq!(
        ma_fit.eval_points,
        vec![(3.0, 20.0), (4.0, 30.0), (5.0, 40.0)]
    );

    // E2E OOXML XML parsing + rendering of all 6 trendlines with dispEq + dispRSqr
    let xml = wrap_chart_xml(
        "All 6 Trendlines",
        r#"<c:scatterChart><c:scatterStyle val="marker"/>
  <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>Obs</c:v></c:tx>
    <c:xVal><c:numRef><c:numCache><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt><c:pt idx="2"><c:v>3</c:v></c:pt><c:pt idx="3"><c:v>4</c:v></c:pt><c:pt idx="4"><c:v>5</c:v></c:pt></c:numCache></c:numRef></c:xVal>
    <c:yVal><c:numRef><c:numCache><c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>9</c:v></c:pt><c:pt idx="2"><c:v>16</c:v></c:pt><c:pt idx="3"><c:v>25</c:v></c:pt><c:pt idx="4"><c:v>36</c:v></c:pt></c:numCache></c:numRef></c:yVal>
    <c:trendline><c:trendlineType val="linear"/><c:dispEq val="1"/><c:dispRSqr val="1"/></c:trendline>
    <c:trendline><c:trendlineType val="exp"/></c:trendline>
    <c:trendline><c:trendlineType val="log"/></c:trendline>
    <c:trendline><c:trendlineType val="power"/></c:trendline>
    <c:trendline><c:trendlineType val="poly"/><c:order val="2"/></c:trendline>
    <c:trendline><c:trendlineType val="movingAvg"/><c:period val="3"/></c:trendline>
  </c:ser>
  <c:axId val="1"/><c:axId val="2"/>
</c:scatterChart>"#,
        r#"<c:valAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/><c:crossAx val="2"/></c:valAx>
<c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/><c:crossAx val="1"/></c:valAx>"#,
    );
    let model = parse_chart_model(&xml).unwrap();
    let tls = &model.plots[0].series[0].trendlines;
    assert_eq!(tls.len(), 6);
    assert_eq!(tls[0].kind, TrendlineKind::Linear);
    assert_eq!(tls[1].kind, TrendlineKind::Exponential);
    assert_eq!(tls[2].kind, TrendlineKind::Logarithmic);
    assert_eq!(tls[3].kind, TrendlineKind::Power);
    assert_eq!(tls[4].kind, TrendlineKind::Polynomial(2));
    assert_eq!(tls[5].kind, TrendlineKind::MovingAvg(3));

    let ops = render_chart_model(&model, 0.0, 0.0, 460.0, 280.0);
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text.starts_with("y = "))),
        "expected trendline equation text"
    );
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::TextRun { text, .. } if text.starts_with("R² = "))),
        "expected trendline R² text"
    );
}

#[test]
fn ooxml_error_bars_all_modes_and_attached_data_table() {
    let vals = [Some(10.0), Some(20.0), Some(30.0), Some(40.0)];

    // 1. FixedVal (Both)
    let eb_fixed = compute_error_bars(
        &ErrorBarSpec {
            dir: ErrorBarDir::Y,
            bar_type: ErrorBarType::Both,
            val_type: ErrorBarValType::FixedVal,
            val: 5.0,
            ..Default::default()
        },
        &vals,
    );
    assert_eq!(eb_fixed[0], Some((5.0, 5.0)));

    // 2. Percentage (10% of 20.0 => (minus=2.0, plus=2.0))
    let eb_pct = compute_error_bars(
        &ErrorBarSpec {
            dir: ErrorBarDir::Y,
            bar_type: ErrorBarType::Plus,
            val_type: ErrorBarValType::Percentage,
            val: 10.0,
            ..Default::default()
        },
        &vals,
    );
    assert_eq!(eb_pct[1], Some((2.0, 2.0)));

    // 3. StdDev & StdErr (non-zero positive spread, StdDev > StdErr)
    let eb_sd = compute_error_bars(
        &ErrorBarSpec {
            dir: ErrorBarDir::Y,
            bar_type: ErrorBarType::Both,
            val_type: ErrorBarValType::StdDev,
            val: 1.0,
            ..Default::default()
        },
        &vals,
    );
    let eb_se = compute_error_bars(
        &ErrorBarSpec {
            dir: ErrorBarDir::Y,
            bar_type: ErrorBarType::Both,
            val_type: ErrorBarValType::StdErr,
            val: 1.0,
            ..Default::default()
        },
        &vals,
    );
    assert!(eb_sd[0].unwrap().0 > eb_se[0].unwrap().0 && eb_se[0].unwrap().0 > 0.0);

    // 4. Custom asymmetric: compute_error_bars returns (minus_delta, plus_delta)
    let eb_cust = compute_error_bars(
        &ErrorBarSpec {
            dir: ErrorBarDir::Y,
            bar_type: ErrorBarType::Both,
            val_type: ErrorBarValType::Custom,
            plus: vec![1.0, 2.0, 3.0, 4.0],
            minus: vec![0.5, 1.5, 2.5, 3.5],
            ..Default::default()
        },
        &vals,
    );
    assert_eq!(eb_cust[2], Some((2.5, 3.0)));

    // 5. E2E XML with <c:errBars> and <c:dTable>
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>오차 막대 및 데이터 표</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
        <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>실험A</c:v></c:tx>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt><c:pt idx="2"><c:v>Q3</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>50</c:v></c:pt><c:pt idx="1"><c:v>80</c:v></c:pt><c:pt idx="2"><c:v>65</c:v></c:pt></c:numCache></c:numRef></c:val>
          <c:errBars><c:errDir val="y"/><c:errBarType val="both"/><c:errValType val="fixedVal"/><c:val val="10"/></c:errBars>
        </c:ser>
        <c:axId val="1"/><c:axId val="2"/>
      </c:barChart>
      <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>
      <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/><c:crossAx val="1"/></c:valAx>
      <c:dTable><c:showHorzBorder val="1"/><c:showVertBorder val="1"/><c:showOutline val="1"/><c:showKeys val="1"/></c:dTable>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#;
    let model = parse_chart_model(xml).unwrap();
    assert!(model.data_table.is_some());
    assert_eq!(model.plots[0].series[0].err_bars.len(), 1);

    let theme = ChartTheme::for_model(&model);
    let layout = compute_chart_layout(&model, &theme, 0.0, 0.0, 440.0, 300.0);
    let dt_rect = layout
        .data_table_rect
        .expect("data_table_rect must be allocated");
    assert!(
        dt_rect.y >= layout.plot_rect.bottom() - 1.0,
        "data table should sit below plot_rect"
    );

    let ops = render_chart_model(&model, 0.0, 0.0, 440.0, 300.0);
    // Data table contains series label and numeric cells below plot_rect
    assert!(ops.iter().any(
        |op| matches!(op, PaintOp::TextRun { y, text, .. } if text == "실험A" && *y >= dt_rect.y)
    ));
    assert!(ops.iter().any(
        |op| matches!(op, PaintOp::TextRun { y, text, .. } if text == "80" && *y >= dt_rect.y)
    ));
    // Error bars emit vertical stem + 2 horizontal end-cap StrokeLines per point (>= 9 lines inside plot)
    let plot_lines = ops
        .iter()
        .filter(|op| matches!(op, PaintOp::StrokeLine { x1, y1, .. } if *x1 >= layout.plot_rect.x && *x1 <= layout.plot_rect.right() && *y1 >= layout.plot_rect.y && *y1 <= layout.plot_rect.bottom()))
        .count();
    assert!(
        plot_lines >= 9,
        "expected error bar stems + caps inside plot, got {plot_lines}"
    );
}

#[test]
fn ooxml_theme_hsl_color_transforms_and_hancom_palettes() {
    // 1. RGB <-> HSL round-trip across diverse colors
    for (r, g, b) in [
        (255, 0, 0),
        (0, 180, 90),
        (68, 114, 196),
        (128, 128, 128),
        (245, 158, 11),
    ] {
        let (h, s, l) = rgb_to_hsl(
            f64::from(r) / 255.0,
            f64::from(g) / 255.0,
            f64::from(b) / 255.0,
        );
        let (r2, g2, b2) = hsl_to_rgb(h, s, l);
        assert!((r2 * 255.0 - f64::from(r)).abs() <= 1.0);
        assert!((g2 * 255.0 - f64::from(g)).abs() <= 1.0);
        assert!((b2 * 255.0 - f64::from(b)).abs() <= 1.0);
    }

    // 2. lumMod + lumOff, tint, shade, alpha
    let base = ColorRef::rgb(0x44, 0x72, 0xC4); // Office accent1
    let (lighter, a1) = apply_color_transforms(
        base,
        &[ColorTransform::LumMod(0.60), ColorTransform::LumOff(0.40)],
    );
    assert!((a1 - 1.0).abs() < 1e-6);
    assert!(
        lighter.r > base.r && lighter.g > base.g && lighter.b > base.b,
        "lumMod+lumOff should lighten"
    );

    let (tinted, _) = apply_color_transforms(base, &[ColorTransform::Tint(0.5)]);
    assert!(tinted.r > base.r && tinted.g > base.g);

    let (shaded, _) = apply_color_transforms(base, &[ColorTransform::Shade(0.5)]);
    assert!(shaded.r < base.r && shaded.g < base.g && shaded.b < base.b);

    let (same, alpha) = apply_color_transforms(base, &[ColorTransform::Alpha(0.35)]);
    assert_eq!(same, base);
    assert!((alpha - 0.35).abs() < 1e-6);

    // 3. ChartTheme schemeClr resolution + distinct Hancom palettes (0..=4)
    let theme = ChartTheme::office_default();
    let spec = ColorSpec {
        source: ColorSource::Scheme("accent1".to_string()),
        transforms: vec![ColorTransform::LumMod(0.75), ColorTransform::LumOff(0.25)],
    };
    let resolved = theme.resolve_color(&spec);
    assert_ne!(resolved, theme.accents[0]);
    assert!(resolved.r > theme.accents[0].r);

    let mut palette_firsts = HashSet::new();
    for idx in 0..=4 {
        palette_firsts.insert(ChartTheme::hancom_palette(idx).accents[0]);
    }
    assert_eq!(
        palette_firsts.len(),
        5,
        "Hancom palettes 0..=4 must have distinct primary accents"
    );

    // 4. XML parsing preserves schemeClr + lumMod/lumOff transforms
    let xml = wrap_chart_xml(
        "Theme Color",
        r#"<c:barChart><c:barDir val="col"/><c:ser><c:idx val="0"/><c:order val="0"/>
  <c:spPr><a:solidFill><a:schemeClr val="accent2"><a:lumMod val="75000"/><a:lumOff val="25000"/></a:schemeClr></a:solidFill></c:spPr>
  <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>A</c:v></c:pt></c:strCache></c:strRef></c:cat>
  <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>10</c:v></c:pt></c:numCache></c:numRef></c:val>
</c:ser></c:barChart>"#,
        "",
    );
    let model = parse_chart_model(&xml).unwrap();
    let ser_fill = model.plots[0].series[0]
        .sp_pr
        .fill
        .as_ref()
        .expect("series fill");
    let c = theme
        .resolve_fill_color(ser_fill)
        .expect("resolved fill color");
    assert!(c.r >= theme.accents[1].r && c.g > theme.accents[1].g);
}

#[test]
fn ooxml_lossless_xml_byte_span_patching() {
    let original_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:ho="http://www.hancom.co.kr/hwpml/2016/ooxmlchart">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>Original Title</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
        <c:ser><c:idx val="0"/><c:order val="0"/>
          <c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:pt idx="0"><c:v>OldSeries</c:v></c:pt></c:strCache></c:strRef></c:tx>
          <c:dPt><c:idx val="0"/><c:spPr><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></c:spPr></c:dPt>
          <c:dLbls><c:showVal val="1"/></c:dLbls>
          <c:trendline><c:trendlineType val="linear"/><c:name>KeepMe</c:name></c:trendline>
          <c:errBars><c:errBarType val="both"/><c:errValType val="fixedVal"/><c:val val="5"/></c:errBars>
          <c:cat><c:strRef><c:f>Sheet1!$A$2:$A$4</c:f><c:strCache><c:pt idx="0"><c:v>Jan</c:v></c:pt><c:pt idx="1"><c:v>Feb</c:v></c:pt><c:pt idx="2"><c:v>Mar</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:f>Sheet1!$B$2:$B$4</c:f><c:numCache><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt><c:pt idx="2"><c:v>30</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
  <c:extLst><c:ext uri="{HANCOM-TEST}"><ho:hncChartStyle colorIndex="2" styleIndex="10"/></c:ext></c:extLst>
</c:chartSpace>"#;

    let spans = scan_chart_xml_spans(original_xml).unwrap();
    assert_eq!(spans.title_spans.len(), 1);
    assert_eq!(spans.series.len(), 1);
    assert_eq!(spans.series[0].cat_spans.len(), 3);
    assert_eq!(spans.series[0].val_spans.len(), 3);

    let patched = patch_chart_xml_values(
        original_xml,
        &ChartXmlPatch {
            title: Some("Q1 & Q2 <Updated>".to_string()),
            series_names: vec![(0, "Revenue & Profit".to_string())],
            categories: Some(vec!["Apr".into(), "May".into(), "Jun".into()]),
            series_values: vec![(0, vec![111.5, 222.0, 333.25])],
            series_x_values: Vec::new(),
        },
    )
    .unwrap();

    // Preserved byte-for-byte: formulas, Hancom extLst, dPt, trendline, errBars
    assert!(patched.contains("<c:f>Sheet1!$B$1</c:f>"));
    assert!(patched.contains("<c:f>Sheet1!$A$2:$A$4</c:f>"));
    assert!(patched.contains("<c:f>Sheet1!$B$2:$B$4</c:f>"));
    assert!(patched.contains(r#"<ho:hncChartStyle colorIndex="2" styleIndex="10"/>"#));
    assert!(patched.contains(
        "<c:trendline><c:trendlineType val=\"linear\"/><c:name>KeepMe</c:name></c:trendline>"
    ));
    assert!(patched.contains("<c:errBars><c:errBarType val=\"both\"/><c:errValType val=\"fixedVal\"/><c:val val=\"5\"/></c:errBars>"));

    // XML special chars properly escaped and round-trip cleanly through parser
    assert!(patched.contains("Q1 &amp; Q2 &lt;Updated&gt;"));
    let reparsed = parse_chart_model(&patched).unwrap();
    assert_eq!(
        reparsed.effective_title().as_deref(),
        Some("Q1 & Q2 <Updated>")
    );
    assert_eq!(reparsed.plots[0].series[0].name, "Revenue & Profit");
    assert_eq!(
        reparsed.plots[0].series[0].categories,
        vec!["Apr", "May", "Jun"]
    );
    assert_eq!(
        reparsed.plots[0].series[0].values,
        vec![Some(111.5), Some(222.0), Some(333.25)]
    );

    // Fail-closed on mismatched count
    let bad_len = patch_chart_xml_values(
        original_xml,
        &ChartXmlPatch {
            series_values: vec![(0, vec![1.0, 2.0])], // expects 3
            ..Default::default()
        },
    );
    assert!(
        bad_len.is_err(),
        "mismatched series value length must fail closed"
    );
}

#[test]
fn real_hancom_chart_corpus_hwpx_and_hwp_e2e_extraction_and_rendering() {
    let Some(samples_root) = std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
    else {
        return;
    };
    let corpus_dir = samples_root.join("chart");
    if !corpus_dir.exists() {
        return;
    }

    fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    collect_files(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
    }

    let mut files = Vec::new();
    collect_files(&corpus_dir, &mut files);
    files.sort();

    let mut hwpx_charts = 0usize;
    let mut hwp_ooxml_charts = 0usize;
    let mut hwp_legacy_vt_charts = 0usize;
    let mut full_doc_png_rendered = 0usize;
    let mut family_counts: HashMap<ChartFamily, usize> = HashMap::new();

    for path in &files {
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        let path_str = path.to_string_lossy();

        if ext.eq_ignore_ascii_case("hwpx") {
            let bytes = std::fs::read(path).unwrap();
            let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
            let mut found_chart = false;
            for i in 0..archive.len() {
                let mut f = archive.by_index(i).unwrap();
                let name = f.name().unwrap().to_ascii_lowercase();
                if name.contains("chart") && name.ends_with(".xml") {
                    let mut xml = String::new();
                    f.read_to_string(&mut xml).unwrap();
                    let model = parse_chart_model(&xml).unwrap_or_else(|e| {
                        panic!("HWPX chart parse failed ({}): {e}", path.display())
                    });
                    assert!(!model.plots.is_empty(), "empty plots in {}", path.display());

                    // Verify expected ChartFamily matches folder taxonomy
                    let fam = model.primary_family();
                    *family_counts.entry(fam).or_insert(0) += 1;
                    if path_str.contains("2차원원형") || path_str.contains("쪼개진원형") {
                        assert_eq!(fam, ChartFamily::Pie, "{}", path.display());
                    } else if path_str.contains("3차원원형") {
                        assert_eq!(fam, ChartFamily::Pie3D, "{}", path.display());
                    } else if path_str.contains("원형대원형")
                        || path_str.contains("원형대가로막대형")
                    {
                        assert_eq!(fam, ChartFamily::OfPie, "{}", path.display());
                    } else if path_str.contains("/분산형/") {
                        assert_eq!(fam, ChartFamily::Scatter, "{}", path.display());
                    } else if path_str.contains("/라인/") {
                        assert_eq!(fam, ChartFamily::Line, "{}", path.display());
                    } else if path_str.contains("/기타/") {
                        assert_eq!(fam, ChartFamily::Stock, "{}", path.display());
                    }

                    // Render to PaintOp + SVG
                    let ops = render_chart_model(&model, 0.0, 0.0, 420.0, 260.0);
                    assert!(ops.len() > 8, "too few ops for {}", path.display());
                    let svg = render_chart_to_svg(&model, 420.0, 260.0);
                    assert!(svg.starts_with("<svg ") && svg.contains("</svg>"));

                    // Verify lossless byte-span scanning + title/value patch round-trip
                    let spans = scan_chart_xml_spans(&xml).unwrap();
                    assert!(
                        !spans.series.is_empty(),
                        "no spans scanned for {}",
                        path.display()
                    );
                    if !spans.series[0].val_spans.is_empty() && !spans.series[0].has_sparse_val {
                        let new_vals: Vec<f64> = (0..spans.series[0].val_spans.len())
                            .map(|k| 10.0 * (k + 1) as f64)
                            .collect();
                        let patched = patch_chart_xml_values(
                            &xml,
                            &ChartXmlPatch {
                                series_values: vec![(0, new_vals.clone())],
                                ..Default::default()
                            },
                        )
                        .unwrap_or_else(|e| panic!("patch failed on {}: {e}", path.display()));
                        let reparsed = parse_chart_model(&patched).unwrap();
                        let got: Vec<f64> = reparsed.plots[0].series[0]
                            .values
                            .iter()
                            .filter_map(|v| *v)
                            .collect();
                        assert_eq!(
                            got,
                            new_vals,
                            "patched values mismatch on {}",
                            path.display()
                        );
                    }

                    // Special case: single-series chart effective title behavior
                    if path_str.contains("단일시리즈제목") {
                        assert!(
                            model.effective_title().is_some(),
                            "single-series chart must resolve effective title"
                        );
                    }

                    hwpx_charts += 1;
                    found_chart = true;
                }
            }
            assert!(found_chart, "no Chart/*.xml found in {}", path.display());

            // Also verify full HWPX document parse + page PNG render on representative samples
            if path_str.contains("2차원원형")
                || path_str.contains("묶은세로막대형")
                || path_str.contains("꺽은선형")
                || path_str.contains("시가고가저가종가")
            {
                let doc = parser::parse_file(path).unwrap_or_else(|e| {
                    panic!("HWPX document parse failed on {}: {e}", path.display())
                });
                let core = DocumentCore::new(doc);
                let tree = core.build_page_layer_tree(0).expect("page 0 layer tree");
                let png_bytes = png::render_page_png(&tree, 96.0).unwrap();
                let (_, _, non_white) = count_non_white_png_pixels(&png_bytes);
                assert!(
                    non_white > 500,
                    "full HWPX page render looks blank for {}",
                    path.display()
                );
                full_doc_png_rendered += 1;
            }
        } else if ext.eq_ignore_ascii_case("hwp") {
            let bytes = std::fs::read(path).unwrap();
            let mut comp = cfb::CompoundFile::open(Cursor::new(&bytes)).unwrap();
            let ole_paths: Vec<String> = comp
                .walk()
                .filter_map(|e| {
                    let p = e.path().to_string_lossy().to_string();
                    p.to_ascii_uppercase().ends_with(".OLE").then_some(p)
                })
                .collect();
            assert!(
                !ole_paths.is_empty(),
                "no BinData/*.OLE in {}",
                path.display()
            );

            for ole_path in ole_paths {
                let mut raw = Vec::new();
                comp.open_stream(&ole_path)
                    .unwrap()
                    .read_to_end(&mut raw)
                    .unwrap();
                let mut dec = Vec::new();
                let mut inflater = flate2::read::DeflateDecoder::new(&raw[..]);
                if inflater.read_to_end(&mut dec).is_err() {
                    dec = raw;
                }

                // 1. Modern OOXMLChartContents extraction
                let extracted = extract_chart_from_ole(&dec)
                    .unwrap_or_else(|e| panic!("OLE extract failed on {}: {e}", path.display()));
                assert!(!extracted.model.plots.is_empty());
                assert_eq!(extracted.ir.schema, "hwp2x.oleChartIr");
                let ops = render_chart_model(&extracted.model, 0.0, 0.0, 420.0, 260.0);
                assert!(ops.len() > 8);
                hwp_ooxml_charts += 1;

                // Rasterize representative OLE chart models directly to PNG
                if path_str.contains("2차원원형") || path_str.contains("3차원묶은세로막대형")
                {
                    let png_bytes = rasterize_ops_to_png(ops, 420.0, 260.0);
                    let (_, _, non_white) = count_non_white_png_pixels(&png_bytes);
                    assert!(non_white > 1000);
                }

                // 2. Legacy VtChart 6 `Contents` stream extraction
                let ole_slice =
                    if dec.len() > 12 && &dec[4..12] == b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1" {
                        &dec[4..]
                    } else {
                        &dec[..]
                    };
                if let Ok(mut inner) = cfb::CompoundFile::open(Cursor::new(ole_slice))
                    && let Ok(mut s) = inner.open_stream("/Contents")
                {
                    let mut contents = Vec::new();
                    s.read_to_end(&mut contents).unwrap();
                    let (legacy_model, legacy_ir) = parse_legacy_vt_chart_contents(&contents)
                        .unwrap_or_else(|e| {
                            panic!("legacy VtChart failed on {}: {e}", path.display())
                        });
                    assert!(!legacy_model.plots.is_empty());
                    assert!(!legacy_ir.series.is_empty());
                    let legacy_ops = render_chart_model(&legacy_model, 0.0, 0.0, 380.0, 240.0);
                    assert!(legacy_ops.len() > 5);
                    hwp_legacy_vt_charts += 1;
                }
            }

            // Full HWP5 document parse + page PNG render on representative samples
            if path_str.contains("2차원원형")
                || path_str.contains("묶은가로막대형")
                || path_str.contains("곡선및표식이있는분산형")
            {
                let doc = parser::parse_file(path).unwrap_or_else(|e| {
                    panic!("HWP5 document parse failed on {}: {e}", path.display())
                });
                let core = DocumentCore::new(doc);
                let tree = core.build_page_layer_tree(0).expect("page 0 layer tree");
                let png_bytes = png::render_page_png(&tree, 96.0).unwrap();
                let (_, _, non_white) = count_non_white_png_pixels(&png_bytes);
                assert!(
                    non_white > 500,
                    "full HWP5 page render looks blank for {}",
                    path.display()
                );
                full_doc_png_rendered += 1;
            }
        }
    }

    assert!(
        hwpx_charts >= 25,
        "expected >=25 HWPX chart samples, got {hwpx_charts}"
    );
    assert!(
        hwp_ooxml_charts >= 25,
        "expected >=25 HWP OLE chart samples, got {hwp_ooxml_charts}"
    );
    assert!(
        hwp_legacy_vt_charts >= 25,
        "expected >=25 legacy VtChart streams, got {hwp_legacy_vt_charts}"
    );
    assert!(
        full_doc_png_rendered >= 6,
        "expected >=6 full document PNG renders, got {full_doc_png_rendered}"
    );
    assert!(
        family_counts.len() >= 6,
        "expected >=6 distinct chart families in corpus, got {:?}",
        family_counts
    );
}

//! Comprehensive unit test suite for GDI core, DIB/ROP3, PathEngine, WMF (~70 opcodes),
//! EMF (~100 opcodes), EMF+ (`EMR_COMMENT`), charset decoding, SVG output, and DoS resilience.

use super::{
    build_sample_emf, build_sample_wmf, is_emf, is_wmf, parse_emf_to_ops, parse_emf_to_scene,
    parse_metafile_to_ops, parse_wmf_to_ops, parse_wmf_to_scene,
};
use crate::emf::dib::{
    BI_BITFIELDS, BI_RGB, BI_RLE4, BI_RLE8, DibPngCache, ROP3_PATCOPY, ROP3_SRCAND, ROP3_SRCCOPY,
    ROP3_SRCPAINT, ROP3_WHITENESS, Rop3MaskPairCompositor, decode_dib, decode_dib_contiguous,
};
use crate::emf::emf_parser::{
    EMR_ALPHABLEND, EMR_BEGINPATH, EMR_CLOSEFIGURE, EMR_COMMENT, EMR_ENDPATH, EMR_EOF,
    EMR_EXTCREATEFONTINDIRECTW, EMR_EXTCREATEPEN, EMR_EXTSELECTCLIPRGN, EMR_EXTTEXTOUTW,
    EMR_GRADIENTFILL, EMR_HEADER, EMR_INTERSECTCLIPRECT, EMR_MODIFYWORLDTRANSFORM, EMR_MOVETOEX,
    EMR_POLYBEZIERTO16, EMR_POLYGON, EMR_RECTANGLE, EMR_SELECTOBJECT, EMR_SETWORLDTRANSFORM,
    EMR_STROKEANDFILLPATH,
};
use crate::emf::emf_plus::*;
use crate::emf::gdi::{
    GdiBrush, GdiCharset, GdiDcStack, GdiDcState, MapMode, Matrix2D, StockObject, TextAlign,
    decode_gdi_bytes, resolve_stock_object,
};
use crate::emf::path::{PathEngine, round_rect_to_beziers};
use crate::emf::wmf::records::*;
use crate::paint::{HatchStyle, PaintOp, PathCmd};
use crate::units::ColorRef;

// ============================================================================
// Binary Builders for Tests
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

fn wrap_wmf(records: &[u8], left: i16, top: i16, right: i16, bottom: i16) -> Vec<u8> {
    let mut recs = records.to_vec();
    push_wmf_rec(&mut recs, META_EOF, &[]);

    let total_words = 9 + (recs.len() / 2) as u32;
    let mut meta_hdr = Vec::with_capacity(18);
    meta_hdr.extend_from_slice(&1u16.to_le_bytes());
    meta_hdr.extend_from_slice(&9u16.to_le_bytes());
    meta_hdr.extend_from_slice(&0x0300u16.to_le_bytes());
    meta_hdr.extend_from_slice(&total_words.to_le_bytes());
    meta_hdr.extend_from_slice(&16u16.to_le_bytes());
    meta_hdr.extend_from_slice(&64u32.to_le_bytes());
    meta_hdr.extend_from_slice(&0u16.to_le_bytes());

    let mut aldus = Vec::with_capacity(22);
    aldus.extend_from_slice(&ALDUS_PLACEABLE_MAGIC.to_le_bytes());
    aldus.extend_from_slice(&0u16.to_le_bytes());
    aldus.extend_from_slice(&left.to_le_bytes());
    aldus.extend_from_slice(&top.to_le_bytes());
    aldus.extend_from_slice(&right.to_le_bytes());
    aldus.extend_from_slice(&bottom.to_le_bytes());
    aldus.extend_from_slice(&1440u16.to_le_bytes());
    aldus.extend_from_slice(&0u32.to_le_bytes());
    let mut cksum = 0u16;
    for chunk in aldus.as_chunks::<2>().0 {
        cksum ^= u16::from_le_bytes(*chunk);
    }
    aldus.extend_from_slice(&cksum.to_le_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&aldus);
    out.extend_from_slice(&meta_hdr);
    out.extend_from_slice(&recs);
    out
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

/// Build a 2x2 24-bpp bottom-up DIB (`BITMAPINFOHEADER` + bits).
fn make_24bpp_dib_2x2(colors_bgr: [[u8; 3]; 4]) -> (Vec<u8>, Vec<u8>) {
    let mut bmi = vec![0u8; 40];
    bmi[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi[4..8].copy_from_slice(&2i32.to_le_bytes());
    bmi[8..12].copy_from_slice(&2i32.to_le_bytes()); // bottom-up
    bmi[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi[14..16].copy_from_slice(&24u16.to_le_bytes());
    // 2px * 3B = 6B -> padded to 8B stride
    let mut bits = vec![0u8; 16];
    // Row 0 in bottom-up is bottom row (y=1): pixels [2], [3]
    bits[0..3].copy_from_slice(&colors_bgr[2]);
    bits[3..6].copy_from_slice(&colors_bgr[3]);
    // Row 1 in bottom-up is top row (y=0): pixels [0], [1]
    bits[8..11].copy_from_slice(&colors_bgr[0]);
    bits[11..14].copy_from_slice(&colors_bgr[1]);
    (bmi, bits)
}

// ============================================================================
// 1. Core GDI, Matrix2D, Save/Restore, Stock Objects & Charset Tests
// ============================================================================

#[test]
fn metafile_auto_dispatch_detects_emf_and_wmf() {
    let emf_bytes = build_sample_emf();
    let wmf_bytes = build_sample_wmf();

    assert!(is_emf(&emf_bytes));
    assert!(!is_wmf(&emf_bytes));
    assert!(is_wmf(&wmf_bytes));
    assert!(!is_emf(&wmf_bytes));

    let emf_ops = parse_metafile_to_ops(&emf_bytes, 0.0, 0.0, 200.0, 100.0).unwrap();
    let wmf_ops = parse_metafile_to_ops(&wmf_bytes, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(emf_ops.len() >= 3);
    assert!(wmf_ops.len() >= 6);
    assert!(parse_metafile_to_ops(b"invalid", 0.0, 0.0, 100.0, 100.0).is_err());
}

#[test]
fn matrix2d_multiply_invert_and_parallelogram() {
    let t = Matrix2D::translate(10.0, 20.0);
    let s = Matrix2D::scale(2.0, 3.0);
    // right_multiply: apply t first, then s => (x+10)*2, (y+20)*3
    let ts = t.right_multiply(s);
    let p = ts.transform_point(5.0, 4.0);
    assert!((p.0 - 30.0).abs() < 1e-6);
    assert!((p.1 - 72.0).abs() < 1e-6);

    // left_multiply: apply s first, then t => 2x+10, 3y+20
    let st = t.left_multiply(s);
    let p2 = st.transform_point(5.0, 4.0);
    assert!((p2.0 - 20.0).abs() < 1e-6);
    assert!((p2.1 - 32.0).abs() < 1e-6);

    // Invert roundtrip
    let inv = ts.invert().unwrap();
    let back = inv.transform_point(p.0, p.1);
    assert!((back.0 - 5.0).abs() < 1e-6);
    assert!((back.1 - 4.0).abs() < 1e-6);

    // Reject non-finite
    assert!(Matrix2D::from_xform(f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0).is_none());
    assert!(Matrix2D::scale(0.0, 1.0).invert().is_none());

    // Parallelogram solver
    let para = Matrix2D::solve_parallelogram(
        0.0,
        0.0,
        10.0,
        20.0,
        (100.0, 50.0),
        (120.0, 50.0),
        (100.0, 90.0),
    )
    .unwrap();
    assert!((para.transform_point(10.0, 20.0).0 - 120.0).abs() < 1e-6);
    assert!((para.transform_point(10.0, 20.0).1 - 90.0).abs() < 1e-6);
}

#[test]
fn dc_stack_supports_negative_relative_and_positive_absolute_restore() {
    let mut dc = GdiDcState::default();
    let mut stack = GdiDcStack::new();
    assert_eq!(dc.text_align, TextAlign(0)); // TA_LEFT | TA_TOP default!

    dc.text_color = ColorRef::rgb(10, 0, 0);
    stack.save(&dc); // level 1
    dc.text_color = ColorRef::rgb(20, 0, 0);
    stack.save(&dc); // level 2
    dc.text_color = ColorRef::rgb(30, 0, 0);
    stack.save(&dc); // level 3
    dc.text_color = ColorRef::rgb(40, 0, 0);

    // Negative relative -1 pops level 3
    assert!(stack.restore(-1, &mut dc));
    assert_eq!(dc.text_color, ColorRef::rgb(30, 0, 0));
    assert_eq!(stack.depth(), 2);

    // Positive absolute 1 restores level 1 and clears stack
    assert!(stack.restore(1, &mut dc));
    assert_eq!(dc.text_color, ColorRef::rgb(10, 0, 0));
    assert_eq!(stack.depth(), 0);

    // Out-of-range restore fails safely without panicking
    assert!(!stack.restore(-5, &mut dc));
    assert!(!stack.restore(99, &mut dc));
}

#[test]
fn mapping_modes_and_stock_objects_work() {
    let mut dc = GdiDcState::default();
    dc.set_map_mode(MapMode::HiMetric);
    assert!(dc.map_mode.is_y_up());
    let (sx, sy) = dc.page_scale();
    assert!(sx > 0.0 && sy < 0.0);

    dc.set_map_mode(MapMode::Isotropic);
    dc.window_ext = (100.0, 100.0);
    dc.viewport_ext = (200.0, 400.0);
    let (isx, isy) = dc.page_scale();
    assert!((isx - 2.0).abs() < 1e-6);
    assert!((isy - 2.0).abs() < 1e-6);

    assert!(matches!(
        resolve_stock_object(0x8000_0005),
        Some(StockObject::Brush(GdiBrush::Null))
    ));
    assert!(matches!(
        resolve_stock_object(0x8000_0008),
        Some(StockObject::Pen(p)) if p.is_null
    ));
    assert!(matches!(
        resolve_stock_object(0x8000_0012),
        Some(StockObject::Brush(GdiBrush::DcColor))
    ));
    assert!(matches!(
        resolve_stock_object(0x8000_0013),
        Some(StockObject::Pen(p)) if p.use_dc_color
    ));
}

#[test]
fn gdi_charset_decoders_handle_korean_symbol_ansi_greek_cyrillic_sjis_oem() {
    // CP1252 Euro & em-dash
    assert_eq!(decode_gdi_bytes(&[0x80, 0x97], GdiCharset::Ansi), "€—");
    // Hangul CP949 / EUC-KR ("한글")
    assert_eq!(
        decode_gdi_bytes(&[0xC7, 0xD1, 0xB1, 0xDB], GdiCharset::Hangul),
        "한글"
    );
    // Symbol font ("abp" -> αβπ, 0xB1 -> ±)
    assert_eq!(
        decode_gdi_bytes(&[b'a', b'b', b'p', 0xB1], GdiCharset::Symbol),
        "αβπ±"
    );
    // Shift-JIS ("あア")
    assert_eq!(
        decode_gdi_bytes(&[0x82, 0xA0, 0x83, 0x41], GdiCharset::ShiftJis),
        "あア"
    );
    // Greek CP1253 ("ΑΒ")
    assert_eq!(decode_gdi_bytes(&[0xC1, 0xC2], GdiCharset::Greek), "ΑΒ");
    // Cyrillic CP1251 ("АБ")
    assert_eq!(decode_gdi_bytes(&[0xC0, 0xC1], GdiCharset::Cyrillic), "АБ");
    // OEM CP437 ("π∞")
    assert_eq!(decode_gdi_bytes(&[0xE3, 0xEC], GdiCharset::Oem), "π∞");
    // GBK fullwidth 'A'
    assert_eq!(decode_gdi_bytes(&[0xA3, 0xC1], GdiCharset::Gb2312), "Ａ");
}

// ============================================================================
// 2. DIB Decoder (CORE/INFO/V4/V5, 1/4/8/16/24/32, RLE8/RLE4, Mask-Pair)
// ============================================================================

#[test]
fn dib_decodes_all_bit_depths_rle_bitfields_and_core_header() {
    // 1. BITMAPCOREHEADER (12B) 24-bpp 1x1 red pixel
    let mut core = Vec::new();
    core.extend_from_slice(&12u32.to_le_bytes());
    core.extend_from_slice(&1u16.to_le_bytes());
    core.extend_from_slice(&1i16.to_le_bytes());
    core.extend_from_slice(&1u16.to_le_bytes());
    core.extend_from_slice(&24u16.to_le_bytes());
    core.extend_from_slice(&[0x00, 0x00, 0xFF, 0x00]); // BGR + pad
    let d_core = decode_dib_contiguous(&core).unwrap();
    assert_eq!(d_core.rgba, vec![255, 0, 0, 255]);

    // 2. 1-bpp monochrome 2x1
    let mut bmi1 = vec![0u8; 40 + 8];
    bmi1[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi1[4..8].copy_from_slice(&2i32.to_le_bytes());
    bmi1[8..12].copy_from_slice(&1i32.to_le_bytes());
    bmi1[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi1[14..16].copy_from_slice(&1u16.to_le_bytes());
    bmi1[40..44].copy_from_slice(&[0, 0, 0, 0]);
    bmi1[44..48].copy_from_slice(&[255, 255, 255, 0]);
    let d1 = decode_dib(&bmi1, &[0b1000_0000, 0, 0, 0]).unwrap();
    assert_eq!(&d1.rgba[0..4], &[255, 255, 255, 255]);
    assert_eq!(&d1.rgba[4..8], &[0, 0, 0, 255]);

    // 3. 16-bpp BI_BITFIELDS 5-6-5 top-down (height = -1)
    let mut bmi16 = vec![0u8; 52];
    bmi16[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi16[4..8].copy_from_slice(&1i32.to_le_bytes());
    bmi16[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    bmi16[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi16[14..16].copy_from_slice(&16u16.to_le_bytes());
    bmi16[16..20].copy_from_slice(&BI_BITFIELDS.to_le_bytes());
    bmi16[40..44].copy_from_slice(&0xF800u32.to_le_bytes());
    bmi16[44..48].copy_from_slice(&0x07E0u32.to_le_bytes());
    bmi16[48..52].copy_from_slice(&0x001Fu32.to_le_bytes());
    let green_565 = 0x07E0u16.to_le_bytes();
    let d16 = decode_dib(&bmi16, &[green_565[0], green_565[1], 0, 0]).unwrap();
    assert_eq!(d16.rgba, vec![0, 255, 0, 255]);

    // 4. 8-bpp BI_RLE8 (2x1: run of 2 index 1 = blue)
    let mut bmi_rle8 = vec![0u8; 40 + 8];
    bmi_rle8[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi_rle8[4..8].copy_from_slice(&2i32.to_le_bytes());
    bmi_rle8[8..12].copy_from_slice(&1i32.to_le_bytes());
    bmi_rle8[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi_rle8[14..16].copy_from_slice(&8u16.to_le_bytes());
    bmi_rle8[16..20].copy_from_slice(&BI_RLE8.to_le_bytes());
    bmi_rle8[32..36].copy_from_slice(&2u32.to_le_bytes());
    bmi_rle8[44..48].copy_from_slice(&[255, 0, 0, 0]); // index 1 = BGR blue
    let d_rle8 = decode_dib(&bmi_rle8, &[2, 1, 0, 1]).unwrap();
    assert_eq!(&d_rle8.rgba[0..4], &[0, 0, 255, 255]);
    assert_eq!(&d_rle8.rgba[4..8], &[0, 0, 255, 255]);

    // 5. 4-bpp BI_RLE4 (2x1: run of 2 alternating 0/1)
    let mut bmi_rle4 = bmi_rle8.clone();
    bmi_rle4[14..16].copy_from_slice(&4u16.to_le_bytes());
    bmi_rle4[16..20].copy_from_slice(&BI_RLE4.to_le_bytes());
    let d_rle4 = decode_dib(&bmi_rle4, &[2, 0x01, 0, 1]).unwrap();
    assert_eq!(&d_rle4.rgba[0..4], &[0, 0, 0, 255]);
    assert_eq!(&d_rle4.rgba[4..8], &[0, 0, 255, 255]);

    // 6. 32-bpp BGRX (zero alpha byte -> opaque 255) & PNG caching
    let mut bmi32 = vec![0u8; 40];
    bmi32[0..4].copy_from_slice(&40u32.to_le_bytes());
    bmi32[4..8].copy_from_slice(&1i32.to_le_bytes());
    bmi32[8..12].copy_from_slice(&1i32.to_le_bytes());
    bmi32[12..14].copy_from_slice(&1u16.to_le_bytes());
    bmi32[14..16].copy_from_slice(&32u16.to_le_bytes());
    bmi32[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
    let d32 = decode_dib(&bmi32, &[10, 20, 30, 0]).unwrap();
    assert_eq!(d32.rgba, vec![30, 20, 10, 255]);

    let mut cache = DibPngCache::new();
    let b64_1 = cache.encode_base64(&d32).unwrap();
    let b64_2 = cache.encode_base64(&d32).unwrap();
    assert_eq!(b64_1, b64_2);
}

#[test]
fn rop3_mask_pair_composites_transparent_sprite() {
    let (bmi, mask_bits) = make_24bpp_dib_2x2([
        [255, 255, 255], // transparent
        [0, 0, 0],       // opaque
        [0, 0, 0],       // opaque
        [255, 255, 255], // transparent
    ]);
    let (_, fg_bits) = make_24bpp_dib_2x2([
        [0, 0, 0],
        [0, 0, 255], // red
        [0, 255, 0], // green
        [0, 0, 0],
    ]);
    let mask = decode_dib(&bmi, &mask_bits).unwrap();
    let fg = decode_dib(&bmi, &fg_bits).unwrap();

    let mut comp = Rop3MaskPairCompositor::new();
    assert!(
        comp.push_blit(10.0, 10.0, 20.0, 20.0, ROP3_SRCAND, mask)
            .is_empty()
    );
    let ready = comp.push_blit(10.0, 10.0, 20.0, 20.0, ROP3_SRCPAINT, fg);
    assert_eq!(ready.len(), 1);
    let img = &ready[0].4;
    assert_eq!(img.rgba[3], 0); // top-left transparent
    assert_eq!(&img.rgba[4..8], &[255, 0, 0, 255]); // top-right opaque red
    assert_eq!(&img.rgba[8..12], &[0, 255, 0, 255]); // bottom-left opaque green
    assert_eq!(img.rgba[15], 0); // bottom-right transparent
}

// ============================================================================
// 3. PathEngine Unit Tests
// ============================================================================

#[test]
fn path_engine_flatten_widen_and_abort() {
    let mut pe = PathEngine::new();
    pe.begin_path((0.0, 0.0));
    pe.extend_cmds(round_rect_to_beziers(0.0, 0.0, 100.0, 50.0, 10.0, 10.0));
    pe.end_path();
    assert!(pe.has_frozen());
    assert!(
        pe.commands()
            .iter()
            .any(|c| matches!(c, PathCmd::CurveTo { .. }))
    );

    pe.flatten_path(0.5);
    assert!(
        !pe.commands()
            .iter()
            .any(|c| matches!(c, PathCmd::CurveTo { .. }))
    );
    assert!(pe.commands().len() > 10);

    pe.widen_path(4.0);
    let frozen = pe.take_frozen().unwrap();
    assert!(!frozen.is_empty());
    assert!(!pe.has_frozen());

    pe.begin_path((0.0, 0.0));
    pe.line_to(10.0, 10.0);
    pe.abort_path();
    assert!(!pe.is_active());
    assert!(!pe.has_frozen());
}

// ============================================================================
// 4. Deep MS-WMF Tests (30+ Opcodes)
// ============================================================================

#[test]
fn wmf_deep_opcodes_dc_stack_hatches_clipping_arcs_text_dx_dib_regions() {
    let mut recs = Vec::new();

    // MapMode + Window/Viewport + SaveDC/RestoreDC
    push_wmf_rec(&mut recs, META_SETMAPMODE, &8u16.to_le_bytes()); // MM_ANISOTROPIC
    push_wmf_rec(&mut recs, META_SETWINDOWORG, &[0, 0, 0, 0]);
    let mut wext = Vec::new();
    wext.extend_from_slice(&200i16.to_le_bytes());
    wext.extend_from_slice(&400i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETWINDOWEXT, &wext);
    push_wmf_rec(&mut recs, META_SETPOLYFILLMODE, &2u16.to_le_bytes()); // WINDING
    push_wmf_rec(&mut recs, META_SETBKMODE, &2u16.to_le_bytes()); // OPAQUE
    push_wmf_rec(
        &mut recs,
        META_SETBKCOLOR,
        &ColorRef::rgb(255, 255, 200).to_hwp_bgr().to_le_bytes(),
    );
    push_wmf_rec(
        &mut recs,
        META_SETTEXTCOLOR,
        &ColorRef::rgb(10, 20, 30).to_hwp_bgr().to_le_bytes(),
    );

    // Object 0: Hatched Brush (BS_HATCHED = 2, HS_DIAGCROSS = 5)
    let mut hbr = Vec::new();
    hbr.extend_from_slice(&2u16.to_le_bytes());
    hbr.extend_from_slice(&ColorRef::rgb(200, 0, 0).to_hwp_bgr().to_le_bytes());
    hbr.extend_from_slice(&5u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_CREATEBRUSHINDIRECT, &hbr);

    // Object 1: Dashed Pen (PS_DASH = 1)
    let mut pen = Vec::new();
    pen.extend_from_slice(&1u16.to_le_bytes());
    pen.extend_from_slice(&2i16.to_le_bytes());
    pen.extend_from_slice(&0i16.to_le_bytes());
    pen.extend_from_slice(&ColorRef::rgb(0, 0, 180).to_hwp_bgr().to_le_bytes());
    push_wmf_rec(&mut recs, META_CREATEPENINDIRECT, &pen);

    // Object 2: Font (Hangul charset 129, bold, height -16)
    let mut font = vec![0u8; 32];
    font[0..2].copy_from_slice(&(-16i16).to_le_bytes());
    font[8..10].copy_from_slice(&700i16.to_le_bytes());
    font[13] = 129; // HANGUL_CHARSET
    font[18..24].copy_from_slice(b"Malgun");
    push_wmf_rec(&mut recs, META_CREATEFONTINDIRECT, &font);

    // Select 0, 1, 2
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &1u16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &2u16.to_le_bytes());

    // SaveDC, clip rect, draw RoundRect + Arc + Chord + Pie + PolyPolygon + SetPixel
    push_wmf_rec(&mut recs, META_SAVEDC, &[]);
    let mut clip = Vec::new();
    for v in [180i16, 380, 10, 10] {
        clip.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_INTERSECTCLIPRECT, &clip);

    // RoundRect (eh=20, ew=20, b=80, r=120, t=20, l=20)
    let mut rr = Vec::new();
    for v in [20i16, 20, 80, 120, 20, 20] {
        rr.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_ROUNDRECT, &rr);

    // Arc, Chord, Pie
    let mut arc_p = Vec::new();
    for v in [20i16, 200, 60, 240, 100, 260, 20, 180] {
        arc_p.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_ARC, &arc_p);
    push_wmf_rec(&mut recs, META_CHORD, &arc_p);
    push_wmf_rec(&mut recs, META_PIE, &arc_p);

    // PolyPolygon (2 nested squares)
    let mut pp = Vec::new();
    pp.extend_from_slice(&2u16.to_le_bytes());
    pp.extend_from_slice(&4u16.to_le_bytes());
    pp.extend_from_slice(&4u16.to_le_bytes());
    for (x, y) in [
        (280i16, 20i16),
        (360, 20),
        (360, 100),
        (280, 100),
        (300, 40),
        (340, 40),
        (340, 80),
        (300, 80),
    ] {
        pp.extend_from_slice(&x.to_le_bytes());
        pp.extend_from_slice(&y.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_POLYPOLYGON, &pp);

    // SetPixel
    let mut px = Vec::new();
    px.extend_from_slice(&ColorRef::rgb(0, 255, 0).to_hwp_bgr().to_le_bytes());
    px.extend_from_slice(&15i16.to_le_bytes());
    px.extend_from_slice(&15i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_SETPIXEL, &px);

    // RestoreDC (-1) pops clip rect!
    push_wmf_rec(&mut recs, META_RESTOREDC, &(-1i16).to_le_bytes());

    // DeleteObject(0) and allocate a Region into lowest free slot 0!
    push_wmf_rec(&mut recs, META_DELETEOBJECT, &0u16.to_le_bytes());
    let mut rgn = vec![0u8; 22];
    rgn[14..16].copy_from_slice(&20i16.to_le_bytes());
    rgn[16..18].copy_from_slice(&120i16.to_le_bytes());
    rgn[18..20].copy_from_slice(&80i16.to_le_bytes());
    rgn[20..22].copy_from_slice(&160i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_CREATEREGION, &rgn);
    push_wmf_rec(&mut recs, META_PAINTREGION, &0u16.to_le_bytes());

    // TextOut (CP949 "한글")
    let mut tout = Vec::new();
    tout.extend_from_slice(&4i16.to_le_bytes());
    tout.extend_from_slice(&[0xC7, 0xD1, 0xB1, 0xDB]);
    tout.extend_from_slice(&140i16.to_le_bytes()); // y
    tout.extend_from_slice(&20i16.to_le_bytes()); // x
    push_wmf_rec(&mut recs, META_TEXTOUT, &tout);

    // ExtTextOut with ETO_OPAQUE | ETO_CLIPPED and Dx array ("AB")
    let mut eto = Vec::new();
    eto.extend_from_slice(&160i16.to_le_bytes()); // y
    eto.extend_from_slice(&100i16.to_le_bytes()); // x
    eto.extend_from_slice(&2i16.to_le_bytes()); // len
    eto.extend_from_slice(&(ETO_OPAQUE | ETO_CLIPPED).to_le_bytes());
    for v in [95i16, 155, 160, 185] {
        eto.extend_from_slice(&v.to_le_bytes());
    }
    eto.extend_from_slice(b"AB");
    eto.extend_from_slice(&20i16.to_le_bytes()); // Dx[0]
    eto.extend_from_slice(&25i16.to_le_bytes()); // Dx[1]
    push_wmf_rec(&mut recs, META_EXTTEXTOUT, &eto);

    // StretchDIBits
    let (bmi, bits) = make_24bpp_dib_2x2([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]);
    let mut sdib = Vec::new();
    sdib.extend_from_slice(&ROP3_SRCCOPY.to_le_bytes());
    sdib.extend_from_slice(&0u16.to_le_bytes());
    for v in [2i16, 2, 0, 0, 40, 40, 120, 200] {
        sdib.extend_from_slice(&v.to_le_bytes());
    }
    sdib.extend_from_slice(&bmi);
    sdib.extend_from_slice(&bits);
    push_wmf_rec(&mut recs, META_STRETCHDIB, &sdib);

    // PatBlt (WHITENESS)
    let mut pat = Vec::new();
    pat.extend_from_slice(&ROP3_WHITENESS.to_le_bytes());
    for v in [10i16, 10, 10, 300] {
        pat.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_PATBLT, &pat);

    // META_ESCAPE MFCOMMENT (ignored cleanly)
    let mut esc = Vec::new();
    esc.extend_from_slice(&ESCAPE_MFCOMMENT.to_le_bytes());
    esc.extend_from_slice(&4u16.to_le_bytes());
    esc.extend_from_slice(b"TEST");
    push_wmf_rec(&mut recs, META_ESCAPE, &esc);

    let wmf = wrap_wmf(&recs, 0, 0, 400, 200);
    let scene = parse_wmf_to_scene(&wmf, 0.0, 0.0, 400.0, 200.0).unwrap();

    // Check PaintOps emitted
    assert!(scene.paint_ops.iter().any(|o| matches!(
        o,
        PaintOp::FillHatch {
            style: HatchStyle::CrossDiagonal,
            ..
        }
    )));
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::ClipRectPush { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::ClipPop))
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
            .any(|o| matches!(o, PaintOp::TextRun { text, .. } if text == "한글"))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::TextRun { text, .. } if text == "A"))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::TextRun { text, .. } if text == "B"))
    );

    // Balanced clip stack check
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
    assert_eq!(pushes, pops);

    // Check SVG output
    let svg = scene.to_svg();
    assert!(svg.contains("<svg "));
    assert!(svg.contains("<pattern "));
    assert!(svg.contains("fill-rule=\"nonzero\""));
    assert!(svg.contains("한글"));
    assert!(svg.contains("data:image/png;base64,"));
}

// ============================================================================
// 5. Deep MS-EMF Tests (~100 Opcodes, Path, Transform, Clip, DIB, GradientFill)
// ============================================================================

#[test]
fn emf_deep_frame_calibration_transforms_paths_beziers_clip_gradient_alphablend_text() {
    let mut emf = build_emf_header(
        (0, 0, 100, 50),
        (0, 0, 2540, 1270), // 1 in x 0.5 in
        (960, 540),
        (254, 143), // ~96 DPI
    );

    // Stock BLACK_PEN + ExtCreatePen geometric dashed pen (handle 2)
    let mut sel_stock = Vec::new();
    sel_stock.extend_from_slice(&0x8000_0007u32.to_le_bytes()); // BLACK_PEN
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &sel_stock);

    let mut ext_pen = vec![0u8; 52];
    ext_pen[0..4].copy_from_slice(&2u32.to_le_bytes());
    // PS_GEOMETRIC | PS_USERSTYLE | PS_ENDCAP_SQUARE | PS_JOIN_BEVEL
    ext_pen[20..24].copy_from_slice(&(0x0001_0000u32 | 7 | 0x0100 | 0x1000).to_le_bytes());
    ext_pen[24..28].copy_from_slice(&3u32.to_le_bytes());
    ext_pen[28..32].copy_from_slice(&0u32.to_le_bytes()); // BS_SOLID
    ext_pen[32..36].copy_from_slice(&ColorRef::rgb(20, 40, 200).to_hwp_bgr().to_le_bytes());
    ext_pen[40..44].copy_from_slice(&2u32.to_le_bytes()); // 2 dash entries
    ext_pen[44..48].copy_from_slice(&8u32.to_le_bytes());
    ext_pen[48..52].copy_from_slice(&4u32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_EXTCREATEPEN, &ext_pen);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &2u32.to_le_bytes());

    // WorldTransform translate(10, 5)
    let mut xf = Vec::new();
    for f in [1.0f32, 0.0, 0.0, 1.0, 10.0, 5.0] {
        xf.extend_from_slice(&f.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_SETWORLDTRANSFORM, &xf);

    // Path recording: BeginPath -> MoveToEx -> PolyBezierTo16 -> CloseFigure -> EndPath -> StrokeAndFillPath
    push_emf_rec(&mut emf, EMR_BEGINPATH, &[]);
    let mut mv = Vec::new();
    mv.extend_from_slice(&0i32.to_le_bytes());
    mv.extend_from_slice(&0i32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_MOVETOEX, &mv);
    let mut bez16 = vec![0u8; 20 + 3 * 4];
    bez16[16..20].copy_from_slice(&3u32.to_le_bytes());
    for (idx, (x, y)) in [(10i16, 0i16), (20, 20), (30, 10)].iter().enumerate() {
        bez16[20 + idx * 4..22 + idx * 4].copy_from_slice(&x.to_le_bytes());
        bez16[22 + idx * 4..24 + idx * 4].copy_from_slice(&y.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_POLYBEZIERTO16, &bez16);
    push_emf_rec(&mut emf, EMR_CLOSEFIGURE, &[]);
    push_emf_rec(&mut emf, EMR_ENDPATH, &[]);
    push_emf_rec(&mut emf, EMR_STROKEANDFILLPATH, &[0u8; 16]);

    // Reset WorldTransform via MWT_IDENTITY
    let mut mwt = vec![0u8; 28];
    mwt[24..28].copy_from_slice(&1u32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_MODIFYWORLDTRANSFORM, &mwt);

    // Clip via IntersectClipRect, then reset via EMR_EXTSELECTCLIPRGN(cb=0, RGN_COPY=5)
    let mut crect = Vec::new();
    for v in [0i32, 0, 50, 50] {
        crect.extend_from_slice(&v.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_INTERSECTCLIPRECT, &crect);
    let mut reset_clip = Vec::new();
    reset_clip.extend_from_slice(&0u32.to_le_bytes());
    reset_clip.extend_from_slice(&5u32.to_le_bytes()); // RGN_COPY
    push_emf_rec(&mut emf, EMR_EXTSELECTCLIPRGN, &reset_clip);

    // GradientFill (GRADIENT_FILL_RECT_H)
    let mut grad = vec![0u8; 28 + 2 * 16 + 8];
    grad[16..20].copy_from_slice(&2u32.to_le_bytes()); // nVer
    grad[20..24].copy_from_slice(&1u32.to_le_bytes()); // nTri
    grad[24..28].copy_from_slice(&0u32.to_le_bytes()); // RECT_H
    // Vertex 0: (0,0), Red
    grad[28..32].copy_from_slice(&0i32.to_le_bytes());
    grad[32..36].copy_from_slice(&0i32.to_le_bytes());
    grad[36..38].copy_from_slice(&0xFF00u16.to_le_bytes());
    // Vertex 1: (80,40), Blue
    grad[44..48].copy_from_slice(&80i32.to_le_bytes());
    grad[48..52].copy_from_slice(&40i32.to_le_bytes());
    grad[56..58].copy_from_slice(&0xFF00u16.to_le_bytes());
    // Mesh: 0 -> 1
    grad[60..64].copy_from_slice(&0u32.to_le_bytes());
    grad[64..68].copy_from_slice(&1u32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_GRADIENTFILL, &grad);

    // ExtCreateFontIndirectW (handle 3, rotated 45 deg CCW, "Arial")
    let mut font_w = vec![0u8; 96];
    font_w[0..4].copy_from_slice(&3u32.to_le_bytes());
    font_w[4..8].copy_from_slice(&(-14i32).to_le_bytes());
    font_w[12..16].copy_from_slice(&450i32.to_le_bytes()); // 45 deg CCW
    font_w[20..24].copy_from_slice(&700i32.to_le_bytes());
    for (i, u) in "Arial".encode_utf16().enumerate() {
        font_w[32 + i * 2..34 + i * 2].copy_from_slice(&u.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_EXTCREATEFONTINDIRECTW, &font_w);
    push_emf_rec(&mut emf, EMR_SELECTOBJECT, &3u32.to_le_bytes());

    // ExtTextOutW ("Hi" UTF-16LE) — offString is from record start (8 + 68 = 76)
    let mut etow = vec![0u8; 68 + 4];
    etow[28..32].copy_from_slice(&10i32.to_le_bytes());
    etow[32..36].copy_from_slice(&20i32.to_le_bytes());
    etow[36..40].copy_from_slice(&2u32.to_le_bytes());
    etow[40..44].copy_from_slice(&76u32.to_le_bytes()); // offString from rec start
    etow[68..70].copy_from_slice(&(b'H' as u16).to_le_bytes());
    etow[70..72].copy_from_slice(&(b'i' as u16).to_le_bytes());
    push_emf_rec(&mut emf, EMR_EXTTEXTOUTW, &etow);

    // AlphaBlend 2x2 DIB (offBmiSrc = 8 + 100 = 108)
    let (bmi, bits) = make_24bpp_dib_2x2([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]]);
    let mut ab = vec![0u8; 100];
    ab[16..20].copy_from_slice(&50i32.to_le_bytes());
    ab[20..24].copy_from_slice(&10i32.to_le_bytes());
    ab[24..28].copy_from_slice(&20i32.to_le_bytes());
    ab[28..32].copy_from_slice(&20i32.to_le_bytes());
    ab[34] = 128; // 50% constant alpha
    ab[76..80].copy_from_slice(&108u32.to_le_bytes());
    ab[80..84].copy_from_slice(&(bmi.len() as u32).to_le_bytes());
    ab[84..88].copy_from_slice(&((108 + bmi.len()) as u32).to_le_bytes());
    ab[88..92].copy_from_slice(&(bits.len() as u32).to_le_bytes());
    ab[92..96].copy_from_slice(&2i32.to_le_bytes());
    ab[96..100].copy_from_slice(&2i32.to_le_bytes());
    ab.extend_from_slice(&bmi);
    ab.extend_from_slice(&bits);
    push_emf_rec(&mut emf, EMR_ALPHABLEND, &ab);

    push_emf_eof(&mut emf);

    let scene = parse_emf_to_scene(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(scene.paint_ops.iter().any(|o| matches!(o, PaintOp::StrokePath { cmds, .. } if cmds.iter().any(|c| matches!(c, PathCmd::CurveTo { .. })))));
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::FillGradient { .. }))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::RotatedTextRun { text, .. } if text == "Hi"))
    );
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::DrawImage { .. }))
    );

    let svg = scene.to_svg();
    assert!(svg.contains("<linearGradient "));
    assert!(svg.contains("stroke-dasharray=\"8.00,4.00\""));
    assert!(svg.contains("transform=\"rotate("));
}

// ============================================================================
// 6. Deep MS-EMF+ Tests & GetDC Fail-Closed Dual-Mode Fallback
// ============================================================================

#[test]
fn emf_plus_objects_transforms_clipping_drawing_and_svg() {
    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));

    let mut plus = Vec::new();
    // EmfPlusHeader
    let mut hdr_data = vec![0u8; 16];
    hdr_data[8..12].copy_from_slice(&96u32.to_le_bytes());
    hdr_data[12..16].copy_from_slice(&96u32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_HEADER, 1, &hdr_data);

    // Object slot 1: Solid Brush (red, 50% alpha: 0x80FF0000)
    let mut br = Vec::new();
    br.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    br.extend_from_slice(&0u32.to_le_bytes()); // Solid
    br.extend_from_slice(&0x80FF_0000u32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (1 << 8) | 1, &br);

    // Object slot 2: Pen (width 2.0, blue)
    let mut pen = Vec::new();
    pen.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    pen.extend_from_slice(&0u32.to_le_bytes());
    pen.extend_from_slice(&0u32.to_le_bytes()); // flags
    pen.extend_from_slice(&2u32.to_le_bytes()); // UnitPixel
    pen.extend_from_slice(&2.0f32.to_le_bytes());
    // Embedded solid brush (blue)
    pen.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    pen.extend_from_slice(&0u32.to_le_bytes());
    pen.extend_from_slice(&0xFF00_00FFu32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (2 << 8) | 2, &pen);

    // Save (StackIndex = 42), Translate(10, 5), SetClipRect, FillRects, DrawEllipse, Restore(42)
    push_emfplus_rec(&mut plus, EMFPLUS_SAVE, 0, &42u32.to_le_bytes());
    let mut tr = Vec::new();
    tr.extend_from_slice(&10.0f32.to_le_bytes());
    tr.extend_from_slice(&5.0f32.to_le_bytes());
    push_emfplus_rec(&mut plus, EMFPLUS_TRANSLATEWORLDTRANSFORM, 0, &tr);

    let mut fill_rect = Vec::new();
    fill_rect.extend_from_slice(&1u32.to_le_bytes()); // brush slot 1
    fill_rect.extend_from_slice(&1u32.to_le_bytes()); // count = 1
    for f in [0.0f32, 0.0, 50.0, 40.0] {
        fill_rect.extend_from_slice(&f.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_FILLRECTS, 0, &fill_rect);

    let mut draw_ell = Vec::new();
    for f in [60.0f32, 10.0, 40.0, 30.0] {
        draw_ell.extend_from_slice(&f.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_DRAWELLIPSE, 2, &draw_ell); // pen slot 2

    push_emfplus_rec(&mut plus, EMFPLUS_RESTORE, 0, &42u32.to_le_bytes());

    // Object slot 3: Font ("Segoe UI", 14px) + DrawString
    let mut font = Vec::new();
    font.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    font.extend_from_slice(&14.0f32.to_le_bytes());
    font.extend_from_slice(&2u32.to_le_bytes()); // Pixel
    font.extend_from_slice(&1u32.to_le_bytes()); // Bold
    font.extend_from_slice(&0u32.to_le_bytes());
    let fam: Vec<u16> = "Segoe UI".encode_utf16().collect();
    font.extend_from_slice(&(fam.len() as u32).to_le_bytes());
    for u in fam {
        font.extend_from_slice(&u.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (6 << 8) | 3, &font);

    let mut ds = Vec::new();
    ds.extend_from_slice(&0xFF11_2233u32.to_le_bytes()); // inline ARGB brush (flags |= 0x8000)
    ds.extend_from_slice(&0u32.to_le_bytes());
    let msg: Vec<u16> = "EMF+".encode_utf16().collect();
    ds.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    for f in [10.0f32, 60.0, 100.0, 30.0] {
        ds.extend_from_slice(&f.to_le_bytes());
    }
    for u in msg {
        ds.extend_from_slice(&u.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_DRAWSTRING, 0x8000 | 3, &ds);

    push_emfplus_rec(&mut plus, EMFPLUS_EOF, 0, &[]);
    push_emfplus_comment(&mut emf, &plus);
    push_emf_eof(&mut emf);

    let scene = parse_emf_to_scene(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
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
            .any(|o| matches!(o, PaintOp::TextRun { text, bold: true, .. } if text == "EMF+"))
    );
    let svg = scene.to_svg();
    assert!(svg.contains("fill-opacity=\"0.502\""));
    assert!(svg.contains("EMF+"));
}

#[test]
fn emf_plus_getdc_interleaved_gdi_fails_closed_to_gdi_fallback() {
    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));

    // Comment 1: EMF+ Header + GetDC
    let mut c1 = Vec::new();
    push_emfplus_rec(&mut c1, EMFPLUS_HEADER, 1, &[0u8; 16]);
    push_emfplus_rec(&mut c1, EMFPLUS_GETDC, 0, &[]);
    push_emfplus_comment(&mut emf, &c1);

    // Interleaved GDI drawing record (EMR_RECTANGLE)
    let mut rect = Vec::new();
    for v in [10i32, 10, 150, 80] {
        rect.extend_from_slice(&v.to_le_bytes());
    }
    push_emf_rec(&mut emf, EMR_RECTANGLE, &rect);

    // Comment 2: EMF+ EOF
    let mut c2 = Vec::new();
    push_emfplus_rec(&mut c2, EMFPLUS_EOF, 0, &[]);
    push_emfplus_comment(&mut emf, &c2);
    push_emf_eof(&mut emf);

    // EMF+ player MUST return None (fail closed)
    assert!(try_parse_emf_plus(&emf, 0.0, 0.0, 200.0, 100.0, 0).is_none());

    // And full parse_emf_to_ops MUST fall back cleanly to GDI EMF and emit the rectangle!
    let ops = parse_emf_to_ops(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(ops.iter().any(|o| matches!(o, PaintOp::StrokePath { .. })));
}

// ============================================================================
// 7. Security / DoS & Malformed Input Resilience Tests
// ============================================================================

#[test]
fn malformed_and_adversarial_inputs_never_panic() {
    // 1. Crafted i32::MIN..i32::MAX EMF bounds (saturating_sub overflow defense)
    let mut huge_bounds = build_emf_header(
        (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
        (1000, 1000),
        (254, 254),
    );
    // Record with absurd polygon count (0x7FFF_FFFF)
    let mut bad_poly = vec![0u8; 24];
    bad_poly[16..20].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    push_emf_rec(&mut huge_bounds, EMR_POLYGON, &bad_poly);
    // Record with rsize = 0 (infinite loop trap if unchecked)
    huge_bounds.extend_from_slice(&EMR_RECTANGLE.to_le_bytes());
    huge_bounds.extend_from_slice(&0u32.to_le_bytes());
    let ops = parse_emf_to_ops(&huge_bounds, 0.0, 0.0, 100.0, 100.0).unwrap();
    assert!(ops.is_empty());

    // 2. WMF negative polygon count & truncated record
    let mut bad_wmf_recs = Vec::new();
    push_wmf_rec(&mut bad_wmf_recs, META_POLYGON, &(-5i16).to_le_bytes());
    push_wmf_rec(&mut bad_wmf_recs, META_PATBLT, &ROP3_PATCOPY.to_le_bytes()); // truncated
    let bad_wmf = wrap_wmf(&bad_wmf_recs, 0, 0, 100, 100);
    let wmf_ops = parse_wmf_to_ops(&bad_wmf, 0.0, 0.0, 100.0, 100.0).unwrap();
    assert!(wmf_ops.is_empty());

    // 3. Oversized DIB (> 8192) rejected cleanly
    let mut big_bmi = vec![0u8; 40];
    big_bmi[0..4].copy_from_slice(&40u32.to_le_bytes());
    big_bmi[4..8].copy_from_slice(&50_000i32.to_le_bytes());
    big_bmi[8..12].copy_from_slice(&50_000i32.to_le_bytes());
    big_bmi[14..16].copy_from_slice(&32u16.to_le_bytes());
    assert!(decode_dib(&big_bmi, &[0u8; 64]).is_none());
}

#[test]
fn emf_plus_continued_object_linear_gradient_curve_and_nested_metafile() {
    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));
    let mut plus = Vec::new();
    push_emfplus_rec(&mut plus, EMFPLUS_HEADER, 1, &[0u8; 16]);

    // Split a LinearGradient Brush object across 2 continuation records in slot 5
    let mut grad = Vec::new();
    grad.extend_from_slice(&0xDBC0_1002u32.to_le_bytes()); // version
    grad.extend_from_slice(&4u32.to_le_bytes()); // LinearGradient
    grad.extend_from_slice(&0u32.to_le_bytes()); // flags
    grad.extend_from_slice(&0u32.to_le_bytes()); // wrap mode
    for f in [0.0f32, 0.0, 100.0, 50.0] {
        grad.extend_from_slice(&f.to_le_bytes());
    }
    grad.extend_from_slice(&0xFFFF_0000u32.to_le_bytes()); // Red
    grad.extend_from_slice(&0xFF00_FF00u32.to_le_bytes()); // Green
    grad.extend_from_slice(&0u32.to_le_bytes());
    grad.extend_from_slice(&0u32.to_le_bytes());

    let mut part1 = Vec::new();
    part1.extend_from_slice(&(grad.len() as u32).to_le_bytes());
    part1.extend_from_slice(&grad[..24]);
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, 0x8000 | (1 << 8) | 5, &part1);
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (1 << 8) | 5, &grad[24..]);

    // FillClosedCurve using continued LinearGradient brush slot 5
    let mut fcc = Vec::new();
    fcc.extend_from_slice(&5u32.to_le_bytes());
    fcc.extend_from_slice(&0.5f32.to_le_bytes());
    fcc.extend_from_slice(&3u32.to_le_bytes());
    for (x, y) in [(10.0f32, 10.0f32), (90.0, 10.0), (50.0, 45.0)] {
        fcc.extend_from_slice(&x.to_le_bytes());
        fcc.extend_from_slice(&y.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_FILLCLOSEDCURVE, 0, &fcc);

    // Slot 6: Nested WMF Metafile Image
    let nested_wmf = build_sample_wmf();
    let mut img = Vec::new();
    img.extend_from_slice(&0xDBC0_1002u32.to_le_bytes());
    img.extend_from_slice(&2u32.to_le_bytes()); // ImageDataTypeMetafile
    img.extend_from_slice(&2u32.to_le_bytes()); // WmfPlaceable
    img.extend_from_slice(&(nested_wmf.len() as u32).to_le_bytes());
    img.extend_from_slice(&nested_wmf);
    push_emfplus_rec(&mut plus, EMFPLUS_OBJECT, (5 << 8) | 6, &img);

    // DrawImagePoints onto a parallelogram (slot 6)
    let mut dip = Vec::new();
    dip.extend_from_slice(&0u32.to_le_bytes()); // img attr
    dip.extend_from_slice(&2u32.to_le_bytes()); // UnitPixel
    for f in [0.0f32, 0.0, 200.0, 100.0] {
        dip.extend_from_slice(&f.to_le_bytes());
    }
    dip.extend_from_slice(&3u32.to_le_bytes());
    for (x, y) in [(100.0f32, 0.0f32), (200.0, 0.0), (100.0, 50.0)] {
        dip.extend_from_slice(&x.to_le_bytes());
        dip.extend_from_slice(&y.to_le_bytes());
    }
    push_emfplus_rec(&mut plus, EMFPLUS_DRAWIMAGEPOINTS, 6, &dip);

    push_emfplus_rec(&mut plus, EMFPLUS_EOF, 0, &[]);
    push_emfplus_comment(&mut emf, &plus);
    push_emf_eof(&mut emf);

    let scene = parse_emf_to_scene(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::FillGradient { .. }))
    );
    // Nested WMF emitted its DrawEllipse & FillRect inside the EMF+ scene!
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::DrawEllipse { .. }))
    );
}

#[test]
fn emf_polydraw16_anglearc_smalltextout_and_triangle_gradient() {
    use crate::emf::emf_parser::{EMR_ANGLEARC, EMR_POLYDRAW16, EMR_SMALLTEXTOUT};
    let mut emf = build_emf_header((0, 0, 200, 100), (0, 0, 0, 0), (0, 0), (0, 0));

    // PolyDraw16: MoveTo(10,10), LineTo(50,10), LineTo(30,40) + PT_CLOSEFIGURE
    let mut pd = vec![0u8; 20 + 3 * 4 + 3];
    pd[16..20].copy_from_slice(&3u32.to_le_bytes());
    for (i, (x, y)) in [(10i16, 10i16), (50, 10), (30, 40)].iter().enumerate() {
        pd[20 + i * 4..22 + i * 4].copy_from_slice(&x.to_le_bytes());
        pd[22 + i * 4..24 + i * 4].copy_from_slice(&y.to_le_bytes());
    }
    pd[32] = 0x06; // PT_MOVETO
    pd[33] = 0x02; // PT_LINETO
    pd[34] = 0x03; // PT_LINETO | PT_CLOSEFIGURE
    push_emf_rec(&mut emf, EMR_POLYDRAW16, &pd);

    // AngleArc
    let mut aa = Vec::new();
    aa.extend_from_slice(&100i32.to_le_bytes());
    aa.extend_from_slice(&50i32.to_le_bytes());
    aa.extend_from_slice(&20u32.to_le_bytes());
    aa.extend_from_slice(&0.0f32.to_le_bytes());
    aa.extend_from_slice(&180.0f32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_ANGLEARC, &aa);

    // SmallTextOut (8-bit ETO_SMALL_CHARS | ETO_NO_RECT)
    let mut sto = Vec::new();
    sto.extend_from_slice(&120i32.to_le_bytes());
    sto.extend_from_slice(&70i32.to_le_bytes());
    sto.extend_from_slice(&4u32.to_le_bytes());
    sto.extend_from_slice(&0x0300u32.to_le_bytes());
    sto.extend_from_slice(&1u32.to_le_bytes());
    sto.extend_from_slice(&1.0f32.to_le_bytes());
    sto.extend_from_slice(&1.0f32.to_le_bytes());
    sto.extend_from_slice(b"Demo");
    push_emf_rec(&mut emf, EMR_SMALLTEXTOUT, &sto);

    // GradientFill triangle mesh
    let mut gtri = vec![0u8; 28 + 3 * 16 + 12];
    gtri[16..20].copy_from_slice(&3u32.to_le_bytes());
    gtri[20..24].copy_from_slice(&1u32.to_le_bytes());
    gtri[24..28].copy_from_slice(&2u32.to_le_bytes()); // GRADIENT_FILL_TRIANGLE
    let verts = [
        (140i32, 10i32, 0xFF00u16, 0u16, 0u16),
        (190, 10, 0, 0xFF00, 0),
        (165, 50, 0, 0, 0xFF00),
    ];
    for (i, (x, y, r, g, b)) in verts.iter().enumerate() {
        let o = 28 + i * 16;
        gtri[o..o + 4].copy_from_slice(&x.to_le_bytes());
        gtri[o + 4..o + 8].copy_from_slice(&y.to_le_bytes());
        gtri[o + 8..o + 10].copy_from_slice(&r.to_le_bytes());
        gtri[o + 10..o + 12].copy_from_slice(&g.to_le_bytes());
        gtri[o + 12..o + 14].copy_from_slice(&b.to_le_bytes());
    }
    gtri[76..80].copy_from_slice(&0u32.to_le_bytes());
    gtri[80..84].copy_from_slice(&1u32.to_le_bytes());
    gtri[84..88].copy_from_slice(&2u32.to_le_bytes());
    push_emf_rec(&mut emf, EMR_GRADIENTFILL, &gtri);

    push_emf_eof(&mut emf);

    let ops = parse_emf_to_ops(&emf, 0.0, 0.0, 200.0, 100.0).unwrap();
    assert!(
        ops.iter()
            .any(|o| matches!(o, PaintOp::TextRun { text, .. } if text == "Demo"))
    );
    assert!(
        ops.iter()
            .any(|o| matches!(o, PaintOp::FillGradient { .. }))
    );
    assert!(
        ops.iter()
            .filter(|o| matches!(o, PaintOp::StrokePath { .. }))
            .count()
            >= 2
    );
}

#[test]
fn wmf_dib_pattern_brush_and_scale_window_ext() {
    let mut recs = Vec::new();
    let (bmi, bits) = make_24bpp_dib_2x2([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]);
    let mut pat = Vec::new();
    pat.extend_from_slice(&5u16.to_le_bytes()); // BS_DIBPATTERN
    pat.extend_from_slice(&0u16.to_le_bytes()); // DIB_RGB_COLORS
    pat.extend_from_slice(&bmi);
    pat.extend_from_slice(&bits);
    push_wmf_rec(&mut recs, META_DIBCREATEPATTERNBRUSH, &pat);
    push_wmf_rec(&mut recs, META_SELECTOBJECT, &0u16.to_le_bytes());

    // ScaleWindowExt (2/1, 2/1) & OffsetWindowOrg (10, 10)
    let mut scale = Vec::new();
    for v in [1i16, 2, 1, 2] {
        scale.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_SCALEWINDOWEXT, &scale);
    let mut off = Vec::new();
    off.extend_from_slice(&10i16.to_le_bytes());
    off.extend_from_slice(&10i16.to_le_bytes());
    push_wmf_rec(&mut recs, META_OFFSETWINDOWORG, &off);

    let mut rect = Vec::new();
    for v in [100i16, 100, 10, 10] {
        rect.extend_from_slice(&v.to_le_bytes());
    }
    push_wmf_rec(&mut recs, META_RECTANGLE, &rect);

    let wmf = wrap_wmf(&recs, 0, 0, 100, 100);
    let scene = parse_wmf_to_scene(&wmf, 0.0, 0.0, 200.0, 200.0).unwrap();
    assert!(
        scene
            .paint_ops
            .iter()
            .any(|o| matches!(o, PaintOp::DrawImage { .. }))
    );
    assert!(scene.to_svg().contains("<pattern "));
}

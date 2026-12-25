use super::*;
use crate::paint::{
    BlendMode, FillRule, GradientStop, GroupMetadata, LayerNode, PaintBrush, PaintColor,
    PaintCommand, PaintDocument, PaintPage, PaintPlane, PathVerb, RenderProfile, SemanticRole,
    SpreadMode, StrokeStyle, TextDecorations, Transform2D, VectorPath,
};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::cmap::ToUnicodeCMap;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::PdfObjectWriter;
use crate::renderer::pdf_pro::cmyk::CmykColor;
use crate::units::RectPx;
use std::collections::BTreeMap;

/// Minimal valid Type 2 CharString (`endchar` = 14) with optional unique harmless payload.
fn make_type2_charstring(seed: i32, call_local_subr: bool, call_global_subr: bool) -> Vec<u8> {
    let mut cs = Vec::new();
    // Move slightly (rmoveto = 21) so every glyph has distinct bytes
    let dx = ((seed % 40) + 10) as u8;
    cs.push(dx + 139); // Type 2 small int
    cs.push(139); // 0
    cs.push(21); // rmoveto
    if call_local_subr {
        // Call local subr #0 (bias -107 -> operand -107 = byte 32)
        cs.push(32);
        cs.push(10); // callsubr
    }
    if call_global_subr {
        // Call global subr #0 (bias -107 -> operand -107 = byte 32)
        cs.push(32);
        cs.push(29); // callgsubr
    }
    cs.push(14); // endchar
    cs
}

/// Build a 40-glyph synthetic name-keyed OpenType CFF (`OTTO`) font containing ASCII, Hangul,
/// and supplementary-plane Unicode characters.
fn build_test_name_keyed_otf() -> Vec<u8> {
    let mut glyphs = vec![SyntheticCffGlyph {
        unicode: None,
        advance_width: 500,
        charstring: vec![14], // .notdef: endchar
        fd_index: 0,
    }];
    let chars: Vec<char> = ('A'..='Z')
        .chain([
            ' ', '0', '1', '2', '3', '4', '5', '가', '나', '다', '한', '글', '😀',
        ])
        .collect();
    for (idx, ch) in chars.into_iter().enumerate() {
        let width = if ch as u32 >= 0xAC00 { 1000 } else { 600 };
        glyphs.push(SyntheticCffGlyph {
            unicode: Some(ch),
            advance_width: width,
            charstring: make_type2_charstring(idx as i32 + 1, false, false),
            fd_index: 0,
        });
    }
    let spec = SyntheticCffFontSpec {
        font_name: "CleanRoomSans".to_string(),
        units_per_em: 1000,
        ascender: 880,
        descender: -120,
        cid_keyed: false,
        num_fds: 1,
        global_subrs: Vec::new(),
        local_subrs_per_fd: Vec::new(),
        glyphs,
    };
    build_synthetic_otf_cff(&spec).expect("synthetic name-keyed OTF should build")
}

/// Build a 30-glyph synthetic CID-keyed OpenType CFF (`OTTO`) font with 3 Font DICTs,
/// Global Subrs, and per-FD Local Subrs.
fn build_test_cid_keyed_otf() -> Vec<u8> {
    let mut glyphs = vec![SyntheticCffGlyph {
        unicode: None,
        advance_width: 1000,
        charstring: vec![14],
        fd_index: 0,
    }];
    for i in 0..29usize {
        let (fd, uses_local, ch, width) = if i < 10 {
            (
                0u8,
                true,
                char::from_u32('A' as u32 + i as u32).unwrap_or('A'),
                600u16,
            )
        } else if i < 20 {
            (
                1u8,
                true,
                char::from_u32('a' as u32 + (i - 10) as u32).unwrap_or('a'),
                550u16,
            )
        } else {
            (
                2u8,
                false,
                char::from_u32(0xAC00 + (i - 20) as u32).unwrap_or('가'),
                1000u16,
            )
        };
        glyphs.push(SyntheticCffGlyph {
            unicode: Some(ch),
            advance_width: width,
            charstring: make_type2_charstring(i as i32 + 1, uses_local, false),
            fd_index: fd,
        });
    }

    let spec = SyntheticCffFontSpec {
        font_name: "CleanRoomCJK".to_string(),
        units_per_em: 1000,
        ascender: 880,
        descender: -120,
        cid_keyed: true,
        num_fds: 3,
        global_subrs: vec![vec![11]], // return (unused by any glyph)
        local_subrs_per_fd: vec![
            vec![vec![11]], // FD 0 local subr (used by glyphs 1..=10)
            vec![vec![11]], // FD 1 local subr (pruned along with FD 1)
            vec![vec![11]], // FD 2 local subr (unused by glyphs 21..=29 -> stripped)
        ],
        glyphs,
    };
    build_synthetic_otf_cff(&spec).expect("synthetic CID-keyed OTF should build")
}

// ============================================================================
// Tests 1–6: Content-Stream Optimizer (`stream_opt`)
// ============================================================================

#[test]
fn test_01_stream_opt_redundant_state_elision() {
    let raw = b"\
1.000 0.000 0.000 rg
1 0 0 rg
0 0 1 RG
0.0 0.0 1.0 RG
2.000 w
2 w
1 J
1 J
2 j
2 j
[3 2] 0 d
[3.0 2.0] 0.0 d
/gs1 gs
/gs1 gs
0 0 50 50 re B
q
1 0 0 rg
0 1 0 rg
10 10 20 20 re f
Q
1 0 0 rg
2 0 0 2 0 0 cm
20 20 10 10 re f
";

    let opt = optimize_content_stream(raw, &StreamOptOptions::default());
    assert!(
        opt.stats.elided_state_ops >= 9,
        "expected >= 9 redundant state ops elided, got {}",
        opt.stats.elided_state_ops
    );
    assert!(opt.stats.optimized_bytes < opt.stats.raw_bytes);

    let red_fill_count = opt
        .ops
        .iter()
        .filter(|op| matches!(op, PdfOp::SetFillRgb(r, g, b) if (*r - 1.0).abs() < 1e-5 && *g == 0.0 && *b == 0.0))
        .count();
    let green_fill_count = opt
        .ops
        .iter()
        .filter(|op| matches!(op, PdfOp::SetFillRgb(r, g, b) if *r == 0.0 && (*g - 1.0).abs() < 1e-5 && *b == 0.0))
        .count();
    assert_eq!(red_fill_count, 1, "red fill should only be emitted once");
    assert_eq!(
        green_fill_count, 1,
        "green fill inside q..Q must be preserved"
    );
}

#[test]
fn test_02_stream_opt_empty_q_pairs_and_dead_state() {
    let raw = b"\
q
Q
q
  q
  Q
Q
q
  1 0 0 rg
  3 w
Q
0.2 0.2 0.2 rg
0.5 0.5 0.5 rg
BT
  10 20 Td
ET
0 0 100 50 re f
";

    let opt = optimize_content_stream(raw, &StreamOptOptions::default());
    assert!(
        opt.stats.elided_empty_q_pairs >= 4,
        "expected >= 4 empty/state-only q..Q pairs removed, got {}",
        opt.stats.elided_empty_q_pairs
    );
    assert!(opt.stats.elided_dead_state_ops >= 1);
    assert_eq!(opt.stats.elided_empty_bt_et, 1);
    assert!(
        !opt.ops
            .iter()
            .any(|op| matches!(op, PdfOp::SaveState | PdfOp::RestoreState))
    );
    assert!(opt.ops.contains(&PdfOp::SetFillRgb(0.5, 0.5, 0.5)));
    assert!(!opt.ops.contains(&PdfOp::SetFillRgb(0.2, 0.2, 0.2)));
    assert!(opt.ops.contains(&PdfOp::Fill));
}

#[test]
fn test_03_stream_opt_identity_and_chained_cm_compaction() {
    let raw = b"\
1 0 0 1 0 0 cm
1 0 0 1 10 20 cm
2 0 0 2 0 0 cm
0 0 5 5 re f
";
    let opt = optimize_content_stream(raw, &StreamOptOptions::default());
    assert_eq!(opt.stats.elided_identity_cm, 1);
    assert_eq!(opt.stats.merged_cm_ops, 1);

    let cm_ops: Vec<[f64; 6]> = opt
        .ops
        .iter()
        .filter_map(|op| match op {
            PdfOp::ConcatMatrix(m) => Some(*m),
            _ => None,
        })
        .collect();
    assert_eq!(cm_ops.len(), 1);
    assert_eq!(cm_ops[0], [2.0, 0.0, 0.0, 2.0, 10.0, 20.0]);
}

#[test]
fn test_04_stream_opt_minimal_canonical_number_formatting() {
    assert_eq!(format_pdf_num(-0.0, 3), "0");
    assert_eq!(format_pdf_num(-0.0001, 3), "0");
    assert_eq!(format_pdf_num(10.000, 3), "10");
    assert_eq!(format_pdf_num(12.500, 3), "12.5");
    assert_eq!(format_pdf_num(0.2500, 4), "0.25");
    assert_eq!(format_pdf_num(0.123_456, 4), "0.1235");
    assert_eq!(format_pdf_num(-3.2500, 4), "-3.25");
    assert_eq!(format_pdf_num(f64::NAN, 3), "0");
    assert_eq!(format_pdf_num(f64::INFINITY, 3), "0");
    assert_eq!(format_pdf_num(f64::NEG_INFINITY, 3), "0");
}

#[test]
fn test_05_stream_opt_td_tj_compaction_to_tj_kerning() {
    let mut opts = StreamOptOptions::default();
    opts.font_metrics
        .insert("F1", FontAdvanceMetrics::helvetica_standard());

    // Helvetica 'A' = 667 units -> 6.67pt at 10pt; Td(6.0, 0) pulls 'V' left by 0.67pt -> +67 kern
    let raw = b"BT /F1 10 Tf 72 700 Td (A) Tj 6.0 0 Td (V) Tj 0 -14 Td (Line2) Tj ET\n";
    let opt = optimize_content_stream(raw, &opts);

    assert!(
        opt.stats.merged_tj_runs >= 1,
        "expected Td/Tj pair to merge into TJ"
    );
    let rendered = String::from_utf8_lossy(&opt.bytes);
    assert!(
        rendered.contains("[(A)67(V)] TJ"),
        "expected compact TJ kerning array, got:\n{rendered}"
    );
    // Subsequent `0 -14 Td` must compensate for absorbed horizontal `Td(6.0, 0)` -> `6 -14 Td`
    assert!(
        opt.ops.iter().any(|op| matches!(
            op,
            PdfOp::MoveText(dx, dy) if (*dx - 6.0).abs() < 1e-4 && (*dy + 14.0).abs() < 1e-4
        )),
        "expected T_lm-compensated MoveText(6, -14), got ops: {:?}",
        opt.ops
    );
}

#[test]
fn test_06_stream_opt_tj_adjacent_merge_and_simplify() {
    let raw = b"BT /F1 12 Tf 10 20 Td [(He) 0.01 (llo)] TJ ( World) Tj ET\n";
    let opt = optimize_content_stream(raw, &StreamOptOptions::default());
    assert!(opt.stats.merged_tj_runs >= 1);
    assert!(
        opt.ops
            .contains(&PdfOp::ShowText(PdfTextString::literal("Hello World"))),
        "expected coalesced single ShowText, got {:?}",
        opt.ops
    );
    let text = String::from_utf8_lossy(&opt.bytes);
    assert!(text.contains("(Hello World) Tj"));
    assert!(!text.contains("TJ"));
}

// ============================================================================
// Tests 7–10: OpenType CFF (`OTTO` / `CFF `) Subsetter & `/ToUnicode` CMap
// ============================================================================

#[test]
fn test_07_cff_index_and_dict_codec_roundtrip() {
    // Empty INDEX
    let empty_idx = encode_cff_index(&[]).expect("empty index");
    assert_eq!(empty_idx, vec![0x00, 0x00]);
    let parsed_empty = CffIndex::parse(&empty_idx, 0).expect("parse empty index");
    assert!(parsed_empty.is_empty());

    // Multi-item INDEX requiring offSize == 2 (>255 total bytes)
    let big = vec![0xABu8; 300];
    let items: Vec<&[u8]> = vec![b"alpha", big.as_slice(), b"omega"];
    let encoded = encode_cff_index(&items).expect("encode index");
    assert_eq!(encoded[2], 2, "expected offSize == 2 for >255 byte INDEX");
    let parsed = CffIndex::parse(&encoded, 0).expect("parse index");
    assert_eq!(parsed.items, items);

    // DICT codec across all 5 integer encodings + BCD real
    let test_ints = [
        -9_876_543, -20_000, -1131, -108, -107, 0, 107, 108, 1131, 20_000, 1_234_567,
    ];
    let entries = vec![
        CffDictEntry {
            op: CffDictOp::One(5),
            operands: test_ints.iter().map(|&v| CffNumber::Int(v)).collect(),
        },
        CffDictEntry {
            op: CffDictOp::Escaped(7),
            operands: vec![CffNumber::Real(0.001), CffNumber::Real(-12.5)],
        },
    ];
    let dict_bytes = encode_cff_dict(&entries);
    let decoded = parse_cff_dict(&dict_bytes).expect("parse dict");
    assert_eq!(decoded.len(), 2);
    assert_eq!(decoded[0].op, CffDictOp::One(5));
    for (got, &expected) in decoded[0].operands.iter().zip(test_ints.iter()) {
        assert_eq!(got.as_i32(), expected);
    }
    assert_eq!(decoded[1].op, CffDictOp::Escaped(7));
    assert!((decoded[1].operands[0].as_f64() - 0.001).abs() < 1e-9);
    assert!((decoded[1].operands[1].as_f64() + 12.5).abs() < 1e-9);
}

#[test]
fn test_08_cff_name_keyed_otf_subset_and_tounicode_roundtrip() {
    let otf = build_test_name_keyed_otf();
    let requested = ['A', 'B', 'C', '가', '나', '다', '😀'];
    let opts = CffSubsetOptions {
        retain_space: false,
        ..CffSubsetOptions::default()
    };
    let subset = subset_otf_cff(&otf, &requested, &opts).expect("CFF subset should succeed");

    assert_eq!(subset.glyph_count, 8, ".notdef + 7 requested glyphs");
    assert!(!subset.source_was_cid_keyed);
    assert_eq!(subset.retained_fd_count, 1);
    assert_eq!(subset.subset_tag.len(), 6);
    assert!(subset.postscript_name.starts_with(&subset.subset_tag));

    // Re-parse emitted CFF stream and verify valid CID-keyed CIDFontType0C structure
    let reparsed = ParsedCff::parse(&subset.cff_bytes).expect("subset CFF must parse cleanly");
    assert!(reparsed.top_dict.is_cid_keyed(), "output must be CID-keyed");
    assert_eq!(reparsed.num_glyphs(), 8);
    assert_eq!(reparsed.font_dicts.len(), 1);
    assert!(reparsed.fd_select.is_some());

    // Round-trip every CID through the repo's real PDF ToUnicodeCMap parser (including Hangul & emoji surrogate pairs!)
    let parsed_cmap = ToUnicodeCMap::parse(&subset.to_unicode_cmap);
    for &ch in &requested {
        let cid = *subset
            .unicode_to_cid
            .get(&(ch as u32))
            .expect("requested char must have subset CID");
        let cid_bytes = cid.to_be_bytes();
        let decoded = parsed_cmap.decode_glyphs(&cid_bytes);
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decoded[0].2,
            ch.to_string(),
            "ToUnicode round-trip mismatch for U+{:04X}",
            ch as u32
        );
    }
}

#[test]
fn test_09_cff_cid_keyed_fdarray_fdselect_pruning() {
    let otf = build_test_cid_keyed_otf();
    // Pick glyphs from FD 0 ('A', 'B') and FD 2 ('가', '각') — leaving FD 1 ('a'..='j') completely unused!
    let requested = ['A', 'B', '가', '각'];
    let opts = CffSubsetOptions {
        retain_space: false,
        prune_unused_fds: true,
        strip_unused_subrs: true,
    };
    let subset = subset_otf_cff(&otf, &requested, &opts).expect("CID CFF subset should succeed");

    assert!(subset.source_was_cid_keyed);
    assert_eq!(subset.glyph_count, 5, ".notdef + 4 chars");
    assert_eq!(subset.retained_fd_count, 2, "unused FD 1 must be pruned");

    let reparsed = ParsedCff::parse(&subset.cff_bytes).expect("re-parse CID CFF subset");
    assert_eq!(reparsed.num_glyphs(), 5);
    assert_eq!(reparsed.font_dicts.len(), 2);
    // Global Subr was unused -> stripped to empty
    assert!(reparsed.global_subrs.is_empty());
    // FD 0 had glyphs calling local subr -> retained; new FD 1 (old FD 2) had no local subr calls -> stripped
    assert!(!reparsed.font_dicts[0].local_subrs.is_empty());
    assert!(reparsed.font_dicts[1].local_subrs.is_empty());

    let fd_sel = reparsed.fd_select.as_ref().expect("FDSelect present");
    let cid_a = subset.unicode_to_cid[&('A' as u32)];
    let cid_ga = subset.unicode_to_cid[&('가' as u32)];
    assert_eq!(fd_sel.fd_for_glyph(cid_a), 0);
    assert_eq!(fd_sel.fd_for_glyph(cid_ga), 1);
}

#[test]
fn test_10_cff_width_array_dw_and_w_compression() {
    let mut widths = BTreeMap::new();
    // 10 glyphs with default width 1000 (mode)
    widths.insert(0, 1000);
    for cid in 10..20 {
        widths.insert(cid, 1000);
    }
    // Contiguous constant run: CIDs 1..=4 -> width 500
    for cid in 1..=4 {
        widths.insert(cid, 500);
    }
    // Contiguous varying run: CIDs 6, 7, 8 -> 600, 650, 700
    widths.insert(6, 600);
    widths.insert(7, 650);
    widths.insert(8, 700);

    let table = CidWidthTable::build(&widths);
    assert_eq!(table.default_width, 1000);
    assert_eq!(table.to_pdf_w_array(), "[1 4 500 6 [600 650 700]]");
    for (&cid, &expected_w) in &widths {
        assert_eq!(table.width_of(cid), expected_w);
    }
}

// ============================================================================
// Tests 11–14: `/ExtGState`, Transparency Groups, Type 2/3 `/Shading`
// ============================================================================

#[test]
fn test_11_ext_gstate_all_16_blend_modes_and_dedup() {
    assert_eq!(PdfBlendMode::ALL.len(), 16);
    let separable_count = PdfBlendMode::ALL
        .iter()
        .filter(|m| m.is_separable())
        .count();
    assert_eq!(separable_count, 12);
    for mode in PdfBlendMode::ALL {
        assert_eq!(PdfBlendMode::parse_pdf_name(mode.pdf_name()), Some(mode));
    }

    let mut reg = ExtGStateRegistry::new();
    let spec_a = ExtGStateSpec::new()
        .fill_alpha(0.5)
        .stroke_alpha(0.75)
        .blend_mode(PdfBlendMode::Multiply)
        .overprint(true, true, 1);
    let spec_dup = ExtGStateSpec::new()
        .fill_alpha(0.500_01)
        .stroke_alpha(0.75)
        .blend_mode(PdfBlendMode::Multiply)
        .overprint(true, true, 1);
    let spec_lum = ExtGStateSpec::new()
        .fill_alpha(0.8)
        .blend_mode(PdfBlendMode::Luminosity);

    let n1 = reg.register(spec_a);
    let n2 = reg.register(spec_dup);
    let n3 = reg.register(spec_lum);

    assert_eq!(n1, "gs1");
    assert_eq!(n2, "gs1", "identical ExtGState specs must deduplicate");
    assert_eq!(n3, "gs2");
    assert_eq!(reg.len(), 2);
    assert_eq!(reg.dedup_hits(), 1);
    assert!(reg.any_uses_transparency());

    let dict1 = reg.get("gs1").expect("gs1 present").to_pdf_dict();
    assert!(dict1.contains("/Type /ExtGState"));
    assert!(dict1.contains("/ca 0.5"));
    assert!(dict1.contains("/CA 0.75"));
    assert!(dict1.contains("/BM /Multiply"));
    assert!(dict1.contains("/OP true"));
    assert!(dict1.contains("/op true"));
    assert!(dict1.contains("/OPM 1"));

    let dict2 = reg.get("gs2").expect("gs2 present").to_pdf_dict();
    assert!(dict2.contains("/BM /Luminosity"));
}

#[test]
fn test_12_transparency_group_dict_and_xobject_emission() {
    let iso = TransparencyGroupSpec::srgb_isolated();
    assert_eq!(
        iso.to_pdf_dict(),
        "<< /Type /Group /S /Transparency /CS /DeviceRGB /I true /K false >>"
    );

    let ko = TransparencyGroupSpec::srgb_knockout();
    assert!(ko.to_pdf_dict().contains("/I true /K true"));

    let cmyk = TransparencyGroupSpec::cmyk_isolated();
    assert!(
        cmyk.to_pdf_dict()
            .contains("/CS /DeviceCMYK /I true /K false")
    );

    let mut writer = PdfObjectWriter::with_capacity(4);
    let grp_xobj = TransparencyGroupXObject {
        group: iso,
        bbox: [0.0, 0.0, 200.0, 100.0],
        matrix: Transform2D::identity(),
        stream_bytes: b"1 0 0 rg 0 0 200 100 re f\n".to_vec(),
        resources_inner: String::new(),
    };
    let obj_id = grp_xobj.emit(&mut writer, false);
    assert_eq!(obj_id, 1);

    // Emit minimal catalog to verify serializer output contains /Group and /Subtype /Form
    let pages_id = writer.alloc(b"<< /Type /Pages /Kids [] /Count 0 >>".to_vec());
    let cat_id = writer.alloc(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes());
    let pdf = writer.finish("1.7", cat_id, None, &BTreeMap::new(), false);
    let pdf_str = String::from_utf8_lossy(&pdf);
    assert!(pdf_str.contains("/Subtype /Form"));
    assert!(
        pdf_str
            .contains("/Group << /Type /Group /S /Transparency /CS /DeviceRGB /I true /K false >>")
    );
}

#[test]
fn test_13_type2_axial_shading_2_stop_and_multi_stop_stitched() {
    // 2-stop axial shading -> Type 2 Exponential Function
    let two_stop = AxialShadingSpec::rgb(
        0.0,
        0.0,
        200.0,
        0.0,
        vec![
            ShadingStop::rgb(0.0, 0.0, 0.0, 0.0),
            ShadingStop::rgb(1.0, 1.0, 1.0, 1.0),
        ],
    );
    let f2 = two_stop.compile_function();
    assert!(!f2.is_stitching());
    let mid = f2.eval(0.5);
    assert!((mid[0] - 0.5).abs() < 1e-6);
    let d2 = two_stop.to_pdf_dict();
    assert!(d2.contains("/ShadingType 2"));
    assert!(d2.contains("/FunctionType 2"));
    assert!(d2.contains("/Coords [0 0 200 0]"));
    assert!(d2.contains("/Extend [true true]"));

    // 4-stop axial shading -> Type 3 Stitched Function
    let four_stop = AxialShadingSpec::rgb(
        0.0,
        0.0,
        400.0,
        100.0,
        vec![
            ShadingStop::rgb(0.0, 1.0, 0.0, 0.0),
            ShadingStop::rgb(0.3, 0.0, 1.0, 0.0),
            ShadingStop::rgb(0.7, 0.0, 0.0, 1.0),
            ShadingStop::rgb(1.0, 1.0, 1.0, 1.0),
        ],
    );
    let f4 = four_stop.compile_function();
    assert!(f4.is_stitching());
    let d4 = four_stop.to_pdf_dict();
    assert!(d4.contains("/FunctionType 3"));
    assert!(d4.contains("/Bounds [0.3 0.7]"));
    assert!(d4.contains("/Encode [0 1 0 1 0 1]"));

    // Verify exact analytical evaluation at stop midpoints & boundaries
    let at_015 = f4.eval(0.15); // Halfway between red (0.0) and green (0.3)
    assert!((at_015[0] - 0.5).abs() < 1e-6);
    assert!((at_015[1] - 0.5).abs() < 1e-6);
    assert!(at_015[2].abs() < 1e-6);

    let at_050 = f4.eval(0.50); // Halfway between green (0.3) and blue (0.7)
    assert!(at_050[0].abs() < 1e-6);
    assert!((at_050[1] - 0.5).abs() < 1e-6);
    assert!((at_050[2] - 0.5).abs() < 1e-6);

    let at_100 = f4.eval(1.0);
    assert!(
        (at_100[0] - 1.0).abs() < 1e-6
            && (at_100[1] - 1.0).abs() < 1e-6
            && (at_100[2] - 1.0).abs() < 1e-6
    );
}

#[test]
fn test_14_type3_radial_shading_and_registry_dedup() {
    let mut reg = ShadingRegistry::new();
    let rad1 = RadialShadingSpec::rgb(
        50.0,
        50.0,
        0.0,
        60.0,
        60.0,
        100.0,
        vec![
            ShadingStop::rgb(0.0, 1.0, 1.0, 0.0),
            ShadingStop::rgb(0.5, 1.0, 0.5, 0.0),
            ShadingStop::rgb(1.0, 0.5, 0.0, 0.0),
        ],
    );
    let rad_cmyk = RadialShadingSpec {
        color_space: ShadingColorSpace::DeviceCMYK,
        stops: vec![
            ShadingStop::cmyk(0.0, CmykColor::CYAN),
            ShadingStop::cmyk(1.0, CmykColor::MAGENTA),
        ],
        ..rad1.clone()
    };

    let s1 = reg.register_radial(rad1.clone());
    let s1_dup = reg.register_radial(rad1);
    let s2 = reg.register_radial(rad_cmyk);

    assert_eq!(s1, "Sh1");
    assert_eq!(s1_dup, "Sh1", "identical radial shading must deduplicate");
    assert_eq!(s2, "Sh2");
    assert_eq!(reg.len(), 2);
    assert_eq!(reg.dedup_hits(), 1);

    let d1 = reg.get_dict("Sh1").expect("Sh1 present");
    assert!(d1.contains("/ShadingType 3"));
    assert!(d1.contains("/Coords [50 50 0 60 60 100]"));
    assert!(d1.contains("/FunctionType 3"));

    let d2 = reg.get_dict("Sh2").expect("Sh2 present");
    assert!(d2.contains("/ColorSpace /DeviceCMYK"));
    assert!(d2.contains("/FunctionType 2"));
}

// ============================================================================
// Tests 15–16: Form XObject Deduplicator (`xobject_dedup`)
// ============================================================================

#[test]
fn test_15_xobject_dedup_10_page_header_footer_watermark_logo() {
    let mut dedup = FormXObjectDeduplicator::new(XObjectDedupConfig::default());

    let header_stream = b"0.15 0.25 0.45 rg 0 0 450 28 re f 1 1 1 rg BT /F1 11 Tf 12 9 Td (ACME Quarterly Report - Confidential Header) Tj ET\n".to_vec();
    let footer_stream = b"0.4 0.4 0.4 RG 0.5 w 0 22 m 450 22 l S 0.3 0.3 0.3 rg BT /F1 9 Tf 10 6 Td (Copyright 2026 ACME Corp - All Rights Reserved) Tj ET\n".to_vec();
    let watermark_stream = b"/gs1 gs 0.85 0.85 0.85 rg BT /F1 48 Tf 0.7071 0.7071 -0.7071 0.7071 40 40 Tm (CONFIDENTIAL DRAFT) Tj ET\n".to_vec();
    let logo_stream =
        b"0.1 0.4 0.8 rg 0 0 48 48 re f 1 1 1 rg 8 8 32 32 re f 0.9 0.2 0.1 rg 14 14 20 20 re f\n"
            .to_vec();

    let mut logo_ids = Vec::new();
    for page in 0..10usize {
        dedup.record(
            page,
            FormTemplateCandidate::from_stream(
                header_stream.clone(),
                [0.0, 0.0, 450.0, 28.0],
                Transform2D::translate(72.0, 780.0),
                FormTemplateKind::Header,
            ),
        );
        dedup.record(
            page,
            FormTemplateCandidate::from_stream(
                footer_stream.clone(),
                [0.0, 0.0, 450.0, 24.0],
                Transform2D::translate(72.0, 36.0),
                FormTemplateKind::Footer,
            ),
        );
        dedup.record(
            page,
            FormTemplateCandidate::from_stream(
                watermark_stream.clone(),
                [0.0, 0.0, 360.0, 360.0],
                Transform2D::translate(120.0, 240.0),
                FormTemplateKind::Watermark,
            )
            .with_transparency_group(TransparencyGroupSpec::srgb_isolated()),
        );
        // Move logo horizontally on odd vs even pages (mirror margins!) — must STILL dedup!
        let logo_x = if (page & 1) == 0 { 72.0 } else { 475.0 };
        let logo_cid = dedup.record(
            page,
            FormTemplateCandidate::from_stream(
                logo_stream.clone(),
                [0.0, 0.0, 48.0, 48.0],
                Transform2D::translate(logo_x, 720.0),
                FormTemplateKind::Logo,
            ),
        );
        logo_ids.push(logo_cid);
    }

    let plan = dedup.finalize(&StreamOptOptions::default());
    assert_eq!(plan.stats.total_candidates, 40);
    assert_eq!(plan.stats.unique_fingerprints, 4);
    assert_eq!(plan.stats.hoisted_xobjects, 4);
    assert_eq!(plan.stats.hoisted_invocations, 40);
    assert_eq!(plan.stats.inline_fallbacks, 0);
    assert!(
        plan.stats.bytes_saved > 1500,
        "expected >1500 bytes saved across 10 pages, got {}",
        plan.stats.bytes_saved
    );

    // Check compact invocation syntax for odd vs even logo placements
    let inv_even = plan.format_candidate_stream(logo_ids[0]);
    let inv_odd = plan.format_candidate_stream(logo_ids[1]);
    assert_eq!(inv_even, "q 1 0 0 1 72 720 cm /Fm4 Do Q\n");
    assert_eq!(inv_odd, "q 1 0 0 1 475 720 cm /Fm4 Do Q\n");

    for page in 0..10 {
        let used = plan.xobjects_for_page(page);
        assert_eq!(used.len(), 4);
        assert!(used.contains("Fm1"));
        assert!(used.contains("Fm4"));
    }
}

#[test]
fn test_16_xobject_dedup_min_occurrences_and_inline_fallback() {
    let mut dedup = FormXObjectDeduplicator::new(XObjectDedupConfig {
        min_occurrences: 2,
        min_stream_bytes: 48,
        force_hoist_transparency_groups: true,
        ..XObjectDedupConfig::default()
    });

    // Unique large template (count == 1 < 2 -> stays inline)
    let unique_id = dedup.record(
        0,
        FormTemplateCandidate::from_stream(
            b"0.2 0.3 0.4 rg 0 0 100 100 re f 10 10 80 80 re f 20 20 60 60 re f\n".to_vec(),
            [0.0, 0.0, 100.0, 100.0],
            Transform2D::identity(),
            FormTemplateKind::Generic,
        ),
    );
    // Tiny repeated primitive (len < 48 bytes -> stays inline)
    let mut tiny_ids = Vec::new();
    for p in 0..3 {
        tiny_ids.push(dedup.record(
            p,
            FormTemplateCandidate::from_stream(
                b"0 0 5 5 re f\n".to_vec(),
                [0.0, 0.0, 5.0, 5.0],
                Transform2D::translate(10.0, 10.0),
                FormTemplateKind::VectorIcon,
            ),
        ));
    }
    // Single-use isolated transparency group -> force-hoisted!
    let grp_id = dedup.record(
        0,
        FormTemplateCandidate::from_stream(
            b"0.8 0.1 0.1 rg 0 0 80 40 re f\n".to_vec(),
            [0.0, 0.0, 80.0, 40.0],
            Transform2D::translate(50.0, 50.0),
            FormTemplateKind::TransparencyGroup,
        )
        .with_transparency_group(TransparencyGroupSpec::srgb_isolated()),
    );

    let plan = dedup.finalize(&StreamOptOptions::default());
    assert_eq!(plan.stats.hoisted_xobjects, 1);
    assert_eq!(plan.stats.hoisted_invocations, 1);
    assert_eq!(plan.stats.inline_fallbacks, 4);
    assert!(matches!(
        plan.resolve(unique_id),
        Some(FormResolution::Inline { .. })
    ));
    for tid in tiny_ids {
        assert!(matches!(
            plan.resolve(tid),
            Some(FormResolution::Inline { .. })
        ));
    }
    assert!(matches!(
        plan.resolve(grp_id),
        Some(FormResolution::Invoke { name, .. }) if name == "Fm1"
    ));
}

// ============================================================================
// Tests 17–18: End-to-End `PdfEnginePro` Integration & PDF Parser Round-Trip
// ============================================================================

#[test]
fn test_17_engine_pro_10_page_paint_document_end_to_end() {
    let mut doc = PaintDocument::new(1, RenderProfile::Print);

    let linear_grad = PaintBrush::LinearGradient {
        x0: 40.0,
        y0: 20.0,
        x1: 700.0,
        y1: 20.0,
        stops: vec![
            GradientStop::new(0.0, PaintColor::rgb(25, 60, 120)),
            GradientStop::new(0.5, PaintColor::rgb(40, 110, 180)),
            GradientStop::new(1.0, PaintColor::rgb(80, 160, 220)),
        ],
        spread: SpreadMode::Pad,
    };
    let radial_grad = PaintBrush::RadialGradient {
        cx: 400.0,
        cy: 300.0,
        r: 120.0,
        fx: 380.0,
        fy: 280.0,
        stops: vec![
            GradientStop::new(0.0, PaintColor::rgb(255, 240, 180)),
            GradientStop::new(1.0, PaintColor::rgb(220, 120, 40)),
        ],
        spread: SpreadMode::Pad,
    };

    for page_idx in 0..10usize {
        let mut page = PaintPage::new(page_idx, 794.0, 1123.0);

        // Repeated header group on MasterBackground (hoisted across all 10 pages)
        let header_group = LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata::with_role(SemanticRole::Header)),
            children: vec![LayerNode::leaf(vec![
                PaintCommand::FillRect {
                    rect: RectPx {
                        x: 40.0,
                        y: 20.0,
                        width: 714.0,
                        height: 36.0,
                    },
                    brush: linear_grad.clone(),
                },
                PaintCommand::DrawText {
                    x: 56.0,
                    y: 44.0,
                    text: "Enterprise Technical Specification".to_string(),
                    font_family: "Helvetica".to_string(),
                    font_resource_id: None,
                    font_size_px: 14.0,
                    bold: true,
                    italic: false,
                    color: PaintColor::WHITE,
                    width_px: 260.0,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                },
            ])],
        };
        page.tree
            .push_node(PaintPlane::MasterBackground, header_group);

        // Repeated footer group
        let footer_group = LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata::with_role(SemanticRole::Footer)),
            children: vec![LayerNode::leaf(vec![
                PaintCommand::StrokeLine {
                    x1: 40.0,
                    y1: 1060.0,
                    x2: 754.0,
                    y2: 1060.0,
                    stroke: StrokeStyle::solid(1.5),
                    color: PaintColor::rgb(120, 120, 120),
                    border_style: crate::paint::BorderLineStyle::Solid,
                },
                PaintCommand::DrawText {
                    x: 40.0,
                    y: 1084.0,
                    text: "Confidential - Internal Distribution Only".to_string(),
                    font_family: "Helvetica".to_string(),
                    font_resource_id: None,
                    font_size_px: 10.0,
                    bold: false,
                    italic: false,
                    color: PaintColor::rgb(90, 90, 90),
                    width_px: 240.0,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                },
            ])],
        };
        page.tree
            .push_node(PaintPlane::MasterBackground, footer_group);

        // Page-unique body content with radial gradient + vector path
        let triangle = VectorPath::from_verbs(vec![
            PathVerb::MoveTo { x: 100.0, y: 200.0 },
            PathVerb::LineTo { x: 220.0, y: 200.0 },
            PathVerb::LineTo { x: 160.0, y: 120.0 },
            PathVerb::Close,
        ]);
        page.tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::leaf(vec![
                PaintCommand::FillPath {
                    path: triangle,
                    fill_rule: FillRule::NonZero,
                    brush: radial_grad.clone(),
                },
                PaintCommand::DrawText {
                    x: 60.0,
                    y: 360.0,
                    text: format!("Section {} Body Narrative", page_idx + 1),
                    font_family: "Helvetica".to_string(),
                    font_resource_id: None,
                    font_size_px: 13.0,
                    bold: false,
                    italic: false,
                    color: PaintColor::BLACK,
                    width_px: 200.0,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                },
            ]),
        );

        // Isolated transparency overlay group on FloatOverlay
        let overlay = LayerNode::isolation_group(
            0.65,
            BlendMode::Multiply,
            vec![LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: RectPx {
                    x: 500.0,
                    y: 200.0,
                    width: 180.0,
                    height: 90.0,
                },
                brush: PaintBrush::Solid(PaintColor::rgba(230, 80, 60, 200)),
            }])],
        );
        page.tree.push_node(PaintPlane::FloatOverlay, overlay);

        doc.add_page(page);
    }

    let engine = PdfEnginePro::new(PdfEngineConfig {
        title: Some("Wave 18 Engine Test".to_string()),
        ..PdfEngineConfig::default()
    });
    let output = engine
        .build_from_paint_document(&doc)
        .expect("build_from_paint_document should succeed");

    assert_eq!(output.stats.page_count, 10);
    assert!(
        output.stats.deduped_form_xobjects >= 3,
        "expected header, footer, and overlay hoisted, got {}",
        output.stats.deduped_form_xobjects
    );
    assert!(output.stats.ext_gstate_count >= 1);
    assert!(output.stats.shading_count >= 2);
    assert!(output.stats.transparency_group_count >= 1);
    assert!(output.stats.optimized_stream_bytes < output.stats.raw_stream_bytes);
    assert!(output.stats.stream_savings_percent() > 0.0);

    // Parse the emitted PDF back with the repo's real PDF parser to validate xref & object graph!
    let parsed = PdfDocument::parse(&output.pdf_bytes, &PdfResourceProfile::default())
        .expect("emitted PDF must parse cleanly");
    let root_ref = parsed.trailer.get("Root").expect("/Root in trailer");
    let catalog = parsed
        .resolve(root_ref)
        .and_then(PdfObj::as_dict)
        .expect("catalog dict");
    assert_eq!(
        catalog.get("Type").and_then(PdfObj::as_name),
        Some("Catalog")
    );
    let pages_dict = catalog
        .get("Pages")
        .and_then(|r| parsed.resolve(r))
        .and_then(PdfObj::as_dict)
        .expect("pages dict");
    assert_eq!(pages_dict.get("Count").and_then(PdfObj::as_i64), Some(10));
}

#[test]
fn test_18_engine_pro_embedded_cff_font_and_full_pdf_roundtrip() {
    let otf = build_test_name_keyed_otf();
    let header_bytes = b"0.1 0.2 0.3 rg 0 0 460 26 re f 1 1 1 rg BT /F1 10 Tf 8 8 Td (Shared Multi-Page Header Banner) Tj ET\n".to_vec();
    let footer_bytes = b"0.5 0.5 0.5 RG 1 w 0 18 m 460 18 l S 0.2 0.2 0.2 rg BT /F1 8 Tf 8 4 Td (Generated by PdfEnginePro Wave 18) Tj ET\n".to_vec();

    let shading = PdfShadingSpec::Axial(AxialShadingSpec::rgb(
        72.0,
        500.0,
        520.0,
        500.0,
        vec![
            ShadingStop::rgb(0.0, 0.9, 0.95, 1.0),
            ShadingStop::rgb(0.5, 0.6, 0.8, 0.98),
            ShadingStop::rgb(1.0, 0.2, 0.45, 0.85),
        ],
    ));
    let gs = ExtGStateSpec::with_alpha_and_blend(0.5, PdfBlendMode::Multiply);

    let mut pages = Vec::new();
    for p in 0..5usize {
        let mut page = EnginePageInput::a4();
        page.templates.push(FormTemplateCandidate::from_stream(
            header_bytes.clone(),
            [0.0, 0.0, 460.0, 26.0],
            Transform2D::translate(67.0, 790.0),
            FormTemplateKind::Header,
        ));
        page.templates.push(FormTemplateCandidate::from_stream(
            footer_bytes.clone(),
            [0.0, 0.0, 460.0, 20.0],
            Transform2D::translate(67.0, 32.0),
            FormTemplateKind::Footer,
        ));
        page.ext_gstates.push(gs.clone());
        page.shadings.push(shading.clone());
        // Include deliberate redundant state ops + empty q Q pairs to verify optimizer runs
        page.body_stream = format!(
            "q Q\n0.1 0.1 0.1 rg\n0.1 0.1 0.1 rg\nq /gs1 gs 72 500 448 40 re W n /Sh1 sh Q\nBT /F2 14 Tf 72 680 Td <000100020003> Tj ET\nBT /F1 11 Tf 72 640 Td (Page {} Unique Body) Tj ET\n",
            p + 1
        )
        .into_bytes();
        pages.push(page);
    }

    let cff_fonts = vec![EngineCffFontInput {
        resource_name: "F2".to_string(),
        otf_bytes: otf,
        used_codepoints: vec!['A', 'B', 'C', '가', '나', '한', '글'],
    }];

    let engine = PdfEnginePro::default();
    let out = engine
        .build_from_pages(&pages, &cff_fonts)
        .expect("build_from_pages with CFF font should succeed");

    assert_eq!(out.stats.page_count, 5);
    assert_eq!(out.stats.cff_fonts_subsetted, 1);
    assert!(out.stats.cff_glyphs_retained >= 8);
    assert_eq!(out.stats.deduped_form_xobjects, 2);
    assert_eq!(out.stats.ext_gstate_count, 1);
    assert_eq!(out.stats.shading_count, 1);
    assert!(out.stats.elided_state_ops >= 5);
    assert!(out.stats.elided_empty_q_pairs >= 5);

    // Parse full PDF back and inspect the embedded Type0 / CIDFontType0 / FontFile3 / ToUnicode objects
    let parsed = PdfDocument::parse(&out.pdf_bytes, &PdfResourceProfile::default())
        .expect("PDF with embedded CFF font must parse cleanly");
    let refs = out.cff_font_refs.get("F2").expect("F2 CFF refs present");

    let type0 = parsed
        .objects
        .get(&refs.type0_font_id)
        .and_then(PdfObj::as_dict)
        .expect("Type0 font dict");
    assert_eq!(
        type0.get("Subtype").and_then(PdfObj::as_name),
        Some("Type0")
    );
    assert_eq!(
        type0.get("Encoding").and_then(PdfObj::as_name),
        Some("Identity-H")
    );

    let cid = parsed
        .objects
        .get(&refs.cid_font_id)
        .and_then(PdfObj::as_dict)
        .expect("CIDFontType0 dict");
    assert_eq!(
        cid.get("Subtype").and_then(PdfObj::as_name),
        Some("CIDFontType0")
    );
    assert!(cid.contains_key("DW"));

    let ff3 = parsed
        .objects
        .get(&refs.font_file3_id)
        .and_then(PdfObj::as_dict)
        .expect("FontFile3 stream dict");
    assert_eq!(
        ff3.get("Subtype").and_then(PdfObj::as_name),
        Some("CIDFontType0C")
    );

    assert!(parsed.objects.contains_key(&refs.to_unicode_id));
}

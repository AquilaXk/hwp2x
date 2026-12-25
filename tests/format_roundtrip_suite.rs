//! Wave 9 Deep Clean-Room Regression Suite 1: Format Parsers, Lossless Round-Trip,
//! PDF 1.4–1.7 Importer, Malformed-Input Resilience, and Cross-Format Determinism.

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::ZlibEncoder;
use hwp2x::error::Hwp2xError;
use hwp2x::model::{
    BinDataBytes, BinDataItem, BorderLineStyle, BreakNonLatinWord, CellBreakMode, CellRotation,
    CharShape, CommonObjAttr, ContainerShape, DiagonalShape, DiagonalSpec, Document,
    DocumentFormat, DocumentLossless, DrawingGeometry, EquationObject, FillBrush, FontFace,
    FontType, GradientFill, GradientKind, HatchStyle, HorzObjAlign, HorzRelTo, ImageEffect,
    ImageFill, ImageFillMode, InlineControl, LineShape, MasterPageTarget, PanoseInfo, ParaShape,
    Paragraph, ParagraphExt, ParameterItem, ParameterList, ParameterValue, PictureObject, Preview,
    RawRecord, RectShape, RichBorderEdge, RichBorderFill, RichEquationObject, RichInlineControl,
    RichMasterPage, RichShapeObject, RichTable, Run, ScriptGroup, SectionDef, ShapeComponentAttr,
    SizeRelTo, SolidFill, SubstFont, SummaryInformation, Table, TableZone, TextFlowSide,
    TextWrapMode, UnknownXmlElement, VertObjAlign, VertRelTo,
};
use hwp2x::parser::hml::{parse_hml, parse_hml_lossless, validate_hml_structure};
use hwp2x::parser::hwp3::{parse_hwp3, parse_hwp3_lossless};
use hwp2x::parser::hwp5::record::{self as hwp5_record, tags as hwp5_tags};
use hwp2x::parser::hwp5::{parse_hwp5, parse_hwp5_lossless};
use hwp2x::parser::hwpx::{parse_hwpx, parse_hwpx_lossless, parse_hwpx_with_password};
use hwp2x::parser::{detect_format, parse_bytes};
use hwp2x::pdf_import::filters as pdf_filters;
use hwp2x::pdf_import::{ImportProfile, PdfImportOptions, import_pdf_bytes};
use hwp2x::serializer::{
    Hwp3SerializeOptions, Hwp5SerializeOptions, HwpxSerializeOptions, SerializeFormat,
    SerializeOptions, preflight_hml, serialize_document, serialize_document_lossless,
    serialize_hml, serialize_hml_lossless, serialize_hwp3, serialize_hwp3_with_options,
    serialize_hwp5, serialize_hwp5_lossless, serialize_hwpx, serialize_hwpx_lossless,
};
use hwp2x::{ColorRef, DocumentCore, HwpUnit, Margins};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn sample_root() -> Option<PathBuf> {
    std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
}

fn tiny_valid_png() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 2, 2);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        writer
            .write_image_data(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0])
            .expect("png data");
    }
    out
}

fn read_cfb_stream_inflated(cfb_bytes: &[u8], stream_path: &str, compressed: bool) -> Vec<u8> {
    let mut comp = cfb::CompoundFile::open(Cursor::new(cfb_bytes)).expect("open CFB");
    let mut raw = Vec::new();
    comp.open_stream(stream_path)
        .unwrap_or_else(|e| panic!("missing CFB stream {stream_path}: {e}"))
        .read_to_end(&mut raw)
        .expect("read CFB stream");
    if compressed {
        let mut dec = DeflateDecoder::new(raw.as_slice());
        let mut inflated = Vec::new();
        dec.read_to_end(&mut inflated).expect("inflate CFB stream");
        inflated
    } else {
        raw
    }
}

fn read_zip_entry_string(zip_bytes: &[u8], path: &str) -> String {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes)).expect("open ZIP");
    let mut entry = archive
        .by_name(path)
        .unwrap_or_else(|e| panic!("missing ZIP entry {path}: {e}"));
    let mut s = String::new();
    entry.read_to_string(&mut s).expect("read ZIP utf-8");
    s
}

fn zlib_compress(raw: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).expect("zlib write");
    enc.finish().expect("zlib finish")
}

fn build_synthetic_pdf(objects: &[Vec<u8>], extra_trailer: &str) -> Vec<u8> {
    let mut pdf = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets = vec![0usize];
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n", offsets.len()).as_bytes());
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R {extra_trailer} >>\nstartxref\n{xref_pos}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    pdf
}

fn lzw_encode_msb(input: &[u8], early_change: bool) -> Vec<u8> {
    let mut bits: Vec<u8> = Vec::new();
    let mut push_code = |code: usize, width: usize| {
        for b in (0..width).rev() {
            bits.push(((code >> b) & 1) as u8);
        }
    };
    let mut dict: std::collections::HashMap<Vec<u8>, usize> = std::collections::HashMap::new();
    let reset = |d: &mut std::collections::HashMap<Vec<u8>, usize>| {
        d.clear();
        for b in 0u8..=255 {
            d.insert(vec![b], usize::from(b));
        }
    };
    reset(&mut dict);
    let mut next_code = 258usize;
    let mut code_size = 9usize;

    push_code(256, code_size);
    let mut w: Vec<u8> = Vec::new();
    for &byte in input {
        let mut wk = w.clone();
        wk.push(byte);
        if dict.contains_key(&wk) {
            w = wk;
        } else {
            if let Some(&code) = dict.get(&w) {
                push_code(code, code_size);
            }
            if next_code < 4096 {
                dict.insert(wk, next_code);
                next_code += 1;
                let threshold = (1usize << code_size) + usize::from(!early_change);
                if next_code == threshold && code_size < 12 {
                    code_size += 1;
                }
            } else {
                push_code(256, code_size);
                reset(&mut dict);
                next_code = 258;
                code_size = 9;
            }
            w = vec![byte];
        }
    }
    if !w.is_empty()
        && let Some(&code) = dict.get(&w)
    {
        push_code(code, code_size);
    }
    push_code(257, code_size);

    let mut out = Vec::with_capacity(bits.len().div_ceil(8));
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for (idx, &bit) in chunk.iter().enumerate() {
            byte |= bit << (7 - idx);
        }
        out.push(byte);
    }
    out
}

// ============================================================================
// 1. Lossless HWP 5.0 Round-Trip Suite
// ============================================================================

#[test]
fn hwp5_lossless_docinfo_seal_passthrough_invalidation_and_unknown_preservation() {
    let mut base_doc = Document::sample_demo();
    base_doc.summary.title = "Seal & Preservation Test".to_string();
    let mut lossless = DocumentLossless::from_document(base_doc);

    // Attach custom unmodeled CFB stream and unknown DocInfo raw record
    lossless.preservation.extra_streams.insert(
        "CustomVendor/AuditTrail".to_string(),
        b"AUDIT-V1-OK".to_vec(),
    );
    lossless.doc_info_ext.extra_records.push(RawRecord::new(
        0x03E0,
        0,
        vec![0xDE, 0xAD, 0xBE, 0xEF],
    ));

    let opts = Hwp5SerializeOptions {
        compress: false,
        use_seals: true,
        ..Hwp5SerializeOptions::default()
    };
    let wire1 = serialize_hwp5_lossless(&lossless, &opts).expect("serialize initial HWP5");
    let parsed1 = parse_hwp5_lossless(&wire1).expect("parse HWP5 lossless");

    // Verify DocInfoSeal & SectionSeal are both created and sealed
    let docinfo_seal = parsed1
        .doc_info_ext
        .raw_provenance
        .as_ref()
        .expect("DocInfoSeal must be populated on parse");
    assert!(docinfo_seal.stream_seal.sealed);
    assert!(
        !docinfo_seal.table_seals.is_empty(),
        "per-tag DocInfo table seals must be populated"
    );
    let sec0_seal = parsed1
        .section_defs
        .get(&0)
        .and_then(|s| s.raw_provenance.as_ref())
        .expect("Section0 seal must be populated");
    assert!(sec0_seal.stream_seal.sealed);

    // Verify extra_streams and unknown DocInfo raw record survived round-trip
    assert_eq!(
        parsed1
            .preservation
            .extra_streams
            .get("CustomVendor/AuditTrail")
            .map(Vec::as_slice),
        Some(b"AUDIT-V1-OK".as_slice())
    );
    assert!(
        parsed1
            .doc_info_ext
            .extra_records
            .iter()
            .any(|r| r.tag_id == 0x03E0 && r.data == [0xDE, 0xAD, 0xBE, 0xEF]),
        "unknown DocInfo record must survive lossless round-trip"
    );

    // Untouched re-serialization with use_seals=true must emit exact byte-identical DocInfo stream!
    let docinfo_before = read_cfb_stream_inflated(&wire1, "/DocInfo", false);
    let wire_untouched =
        serialize_hwp5_lossless(&parsed1, &opts).expect("re-serialize untouched HWP5");
    let docinfo_untouched = read_cfb_stream_inflated(&wire_untouched, "/DocInfo", false);
    assert_eq!(
        docinfo_before, docinfo_untouched,
        "untouched DocInfoSeal must passthrough verbatim bytes"
    );

    // Mutate DocInfo (add a new distinct CharShape): seal must invalidate and re-encode cleanly!
    let mut mutated = parsed1;
    let new_cs_id = mutated.document.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(23.0),
        bold: true,
        italic: true,
        text_color: ColorRef::rgb(180, 30, 90),
        ..CharShape::default()
    });
    let wire_mutated = serialize_hwp5_lossless(&mutated, &opts).expect("re-serialize mutated HWP5");
    let docinfo_mutated = read_cfb_stream_inflated(&wire_mutated, "/DocInfo", false);
    assert_ne!(
        docinfo_before, docinfo_mutated,
        "mutating DocInfo must invalidate DocInfoSeal and re-encode"
    );
    let reparsed_mutated = parse_hwp5_lossless(&wire_mutated).expect("re-parse mutated HWP5");
    let recovered_cs = reparsed_mutated.document.doc_info.char_shape(new_cs_id);
    assert_eq!(recovered_cs.base_size, HwpUnit::from_pt(23.0));
    assert!(recovered_cs.bold && recovered_cs.italic);
    assert_eq!(recovered_cs.text_color, ColorRef::rgb(180, 30, 90));
}

#[test]
fn hwp5_lossless_tags_86_87_88_and_eqedit_2b_zero_wire_contract() {
    // Verify canonical tag constants match HWP 5.0 spec errata
    assert_eq!(hwp5_tags::SHAPE_COMPONENT_CONTAINER, 86);
    assert_eq!(hwp5_tags::CTRL_DATA, 87);
    assert_eq!(hwp5_tags::EQEDIT, 88);

    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();
    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "Wire contract paragraph"));
    doc.sections[0].paragraphs.push(p);

    let mut lossless = DocumentLossless::from_document(doc);

    // 1. ContainerShape (emits tag 86 SHAPE_COMPONENT_CONTAINER)
    let child_rect = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_mm(12.0),
            height: HwpUnit::from_mm(8.0),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr::default(),
        geometry: DrawingGeometry::Rect(RectShape {
            corner_radius_ratio: 10,
            corners: [
                (0, 0),
                (HwpUnit::from_mm(12.0).raw(), 0),
                (HwpUnit::from_mm(12.0).raw(), HwpUnit::from_mm(8.0).raw()),
                (0, HwpUnit::from_mm(8.0).raw()),
            ],
        }),
    };
    let child_line = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_mm(10.0),
            height: HwpUnit::from_mm(4.0),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr::default(),
        geometry: DrawingGeometry::Line(LineShape {
            start: (0, 0),
            end: (HwpUnit::from_mm(10.0).raw(), HwpUnit::from_mm(4.0).raw()),
            started_right_or_bottom: false,
            ..LineShape::default()
        }),
    };
    let container = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_mm(35.0),
            height: HwpUnit::from_mm(20.0),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr::default(),
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![child_rect, child_line],
        }),
    };

    // 2. CTRL_DATA ParameterList (emits tag 87) + RichEquationObject (emits tag 88 EQEDIT)
    let eq_script = "INT _{0} ^{inf} e^{-x^{2}} dx = {sqrt{pi}} over {2}";
    let eq_obj = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_mm(45.0),
            height: HwpUnit::from_mm(14.0),
            treat_as_char: true,
            ..CommonObjAttr::default()
        },
        geometry: DrawingGeometry::Equation(RichEquationObject {
            properties: 0,
            script: eq_script.to_string(),
            base_size: HwpUnit::from_pt(11.0),
            color: ColorRef::rgb(10, 20, 120),
            baseline: 85,
            version: "Equation Version 60".to_string(),
            font_name: "HYhwpEQ".to_string(),
            ..RichEquationObject::default()
        }),
        ..RichShapeObject::default()
    };

    let ctrl_params = ParameterList {
        set_id: 0x000B,
        items: vec![
            ParameterItem {
                item_id: 0x4000,
                name: None,
                value: ParameterValue::BStr("CustomParamPayload".to_string()),
            },
            ParameterItem {
                item_id: 0x4001,
                name: None,
                value: ParameterValue::Int32(2026),
            },
        ],
    };

    lossless.paragraph_exts.insert(
        (0, 0),
        ParagraphExt {
            rich_controls: vec![
                RichInlineControl::Shape(Box::new(container)),
                RichInlineControl::Shape(Box::new(eq_obj)),
            ],
            ctrl_data_records: vec![ctrl_params],
            ..ParagraphExt::default()
        },
    );

    let opts = Hwp5SerializeOptions {
        compress: false,
        use_seals: false,
        ..Hwp5SerializeOptions::default()
    };
    let wire = serialize_hwp5_lossless(&lossless, &opts).expect("serialize tags 86/87/88");
    let sec0_raw = read_cfb_stream_inflated(&wire, "/BodyText/Section0", false);
    let records = hwp5_record::parse_records(&sec0_raw).expect("parse section0 wire records");

    assert!(
        records
            .iter()
            .any(|r| r.tag_id == hwp5_tags::SHAPE_COMPONENT_CONTAINER),
        "wire stream must contain tag 86 (SHAPE_COMPONENT_CONTAINER)"
    );
    assert!(
        records.iter().any(|r| r.tag_id == hwp5_tags::CTRL_DATA),
        "wire stream must contain tag 87 (CTRL_DATA)"
    );
    let eq_rec = records
        .iter()
        .find(|r| r.tag_id == hwp5_tags::EQEDIT)
        .expect("wire stream must contain tag 88 (EQEDIT)");

    // Inspect exact EQEDIT wire payload:
    // properties(4) + script_len(2) + script_utf16(2*N) + base_size(4) + color(4) + baseline(2) + ZERO(2) + version...
    let script_chars = u16::from_le_bytes([eq_rec.data[4], eq_rec.data[5]]) as usize;
    let baseline_off = 6 + script_chars * 2 + 4 + 4;
    let baseline = i16::from_le_bytes([eq_rec.data[baseline_off], eq_rec.data[baseline_off + 1]]);
    let zero_pad =
        u16::from_le_bytes([eq_rec.data[baseline_off + 2], eq_rec.data[baseline_off + 3]]);
    assert_eq!(baseline, 85);
    assert_eq!(
        zero_pad, 0,
        "EQEDIT must encode the mandatory 2-byte zero immediately after baseline"
    );

    // Re-parse lossless and confirm full structural recovery
    let reparsed = parse_hwp5_lossless(&wire).expect("re-parse tags 86/87/88");
    let pext = reparsed
        .paragraph_exts
        .get(&(0, 0))
        .expect("paragraph_ext (0,0) must exist");
    let mut found_container = false;
    let mut found_eq = false;
    for rc in &pext.rich_controls {
        if let RichInlineControl::Shape(s) = rc {
            match &s.geometry {
                DrawingGeometry::Container(c) => {
                    assert_eq!(c.children.len(), 2);
                    found_container = true;
                }
                DrawingGeometry::Equation(eq) => {
                    assert_eq!(eq.script, eq_script);
                    assert_eq!(eq.baseline, 85);
                    assert_eq!(eq.version, "Equation Version 60");
                    assert_eq!(eq.font_name, "HYhwpEQ");
                    found_eq = true;
                }
                _ => {}
            }
        }
    }
    let found_ctrl_data = pext.ctrl_data_records.iter().any(|pl| {
        pl.set_id == 0x000B
            && pl.items.iter().any(|i| {
                i.item_id == 0x4000
                    && matches!(&i.value, ParameterValue::BStr(s) if s == "CustomParamPayload")
            })
    });
    assert!(found_container, "ContainerShape (tag 86) must round-trip");
    assert!(found_eq, "RichEquationObject (tag 88) must round-trip");
    assert!(found_ctrl_data, "CTRL_DATA (tag 87) must round-trip");
}

#[test]
fn hwp5_lossless_common_obj_attr_wrap_size_flow_bits_all_6_modes() {
    let all_wraps = [
        (TextWrapMode::Square, 0u32),
        (TextWrapMode::TopAndBottom, 1u32),
        (TextWrapMode::BehindText, 2u32),
        (TextWrapMode::InFrontOfText, 3u32),
        (TextWrapMode::Tight, 4u32),
        (TextWrapMode::Through, 5u32),
    ];

    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = (0..all_wraps.len())
        .map(|i| Paragraph::from_text(format!("Wrap case {i}")))
        .collect();
    let mut lossless = DocumentLossless::from_document(doc);

    for (idx, &(wrap_mode, expected_bits)) in all_wraps.iter().enumerate() {
        let common = CommonObjAttr {
            treat_as_char: false,
            affect_line_spacing: idx % 2 == 0,
            vert_rel_to: VertRelTo::Para,
            vert_align: VertObjAlign::Top,
            horz_rel_to: HorzRelTo::Column,
            horz_align: HorzObjAlign::Inside,
            flow_with_text: idx % 2 == 1,
            allow_overlap: idx >= 3,
            width_rel_to: SizeRelTo::Absolute,
            height_rel_to: SizeRelTo::Absolute,
            text_wrap: wrap_mode,
            text_flow: TextFlowSide::LargestOnly,
            horz_offset: HwpUnit::from_mm(5.0 + idx as f64),
            vert_offset: HwpUnit::from_mm(3.0),
            width: HwpUnit::from_mm(30.0),
            height: HwpUnit::from_mm(18.0),
            z_order: 10 + idx as i32,
            out_margin: Margins {
                left: HwpUnit::from_mm(1.5),
                right: HwpUnit::from_mm(2.0),
                top: HwpUnit::from_mm(1.0),
                bottom: HwpUnit::from_mm(2.5),
            },
            instance_id: 1000 + idx as u32,
            prevent_page_break: i32::from(idx % 2 == 0),
            description: Some(format!("Obj desc {idx}")),
            ..CommonObjAttr::default()
        };

        // Direct bit-level verification of Hancom errata:
        // size basis bits (4<<15)|(2<<18), wrap bits 21..=23, flow_with_text bit 13
        let raw_attr = common.encode_hwp5_attr();
        assert_eq!((raw_attr >> 15) & 0x07, 4, "width absolute basis must be 4");
        assert_eq!(
            (raw_attr >> 18) & 0x07,
            2,
            "height absolute basis must be 2"
        );
        assert_eq!(
            (raw_attr >> 21) & 0x07,
            expected_bits,
            "wrap bits mismatch for {wrap_mode:?}"
        );
        assert_eq!(
            ((raw_attr >> 13) & 1) != 0,
            common.flow_with_text,
            "flow_with_text bit 13 mismatch"
        );

        let shape = RichShapeObject {
            common,
            component: ShapeComponentAttr::default(),
            geometry: DrawingGeometry::Rect(RectShape::default()),
        };
        lossless.paragraph_exts.insert(
            (0, idx),
            ParagraphExt {
                rich_controls: vec![RichInlineControl::Shape(Box::new(shape))],
                ..ParagraphExt::default()
            },
        );
    }

    let wire = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default())
        .expect("serialize CommonObjAttr suite");
    let reparsed = parse_hwp5_lossless(&wire).expect("re-parse CommonObjAttr suite");

    for (idx, &(wrap_mode, _)) in all_wraps.iter().enumerate() {
        let pext = reparsed
            .paragraph_exts
            .get(&(0, idx))
            .unwrap_or_else(|| panic!("missing paragraph_ext (0,{idx})"));
        let shape = pext
            .rich_controls
            .iter()
            .find_map(|c| match c {
                RichInlineControl::Shape(s) => Some(s.as_ref()),
                _ => None,
            })
            .expect("missing shape");
        assert_eq!(shape.common.text_wrap, wrap_mode);
        assert_eq!(shape.common.flow_with_text, idx % 2 == 1);
        assert_eq!(shape.common.allow_overlap, idx >= 3);
        assert_eq!(shape.common.text_flow, TextFlowSide::LargestOnly);
        assert_eq!(shape.common.width_rel_to, SizeRelTo::Absolute);
        assert_eq!(shape.common.height_rel_to, SizeRelTo::Absolute);
        assert_eq!(shape.common.z_order, 10 + idx as i32);
        assert_eq!(shape.common.prevent_page_break, i32::from(idx % 2 == 0));
    }
}

#[test]
fn hwp5_lossless_all_18_border_styles_7script_facename_panose_summary_and_prvtext() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![Paragraph::from_text("요약 및 미리보기 본문 테스트")];
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: tiny_valid_png(),
    });
    let mut lossless = DocumentLossless::from_document(doc);

    // SummaryInformation & PrvText
    lossless.summary_info = SummaryInformation {
        title: "공공문서 제목".to_string(),
        subject: "회귀 테스트 주제".to_string(),
        author: "홍길동".to_string(),
        keywords: "HWP5,PANOSE,BorderFill".to_string(),
        comments: "Clean-room lossless round-trip".to_string(),
        ..SummaryInformation::default()
    };
    lossless.preview = Some(Preview {
        text: Some("미리보기 전용 PrvText 스트림 확인".to_string()),
        image: None,
    });

    // Populate all 7 ScriptGroup buckets with distinct FaceName + 10-byte PANOSE + SubstFont
    let script_fonts = [
        (
            ScriptGroup::Hangul,
            "함초롬바탕",
            "Noto Serif KR",
            [2, 3, 6, 0, 0, 1, 1, 1, 1, 1],
        ),
        (
            ScriptGroup::Latin,
            "Times New Roman",
            "Liberation Serif",
            [2, 2, 6, 3, 5, 4, 5, 2, 3, 4],
        ),
        (
            ScriptGroup::Hanja,
            "HCR Batang",
            "Batang",
            [2, 3, 5, 2, 2, 1, 1, 1, 1, 2],
        ),
        (
            ScriptGroup::Japanese,
            "MS Mincho",
            "Noto Serif JP",
            [2, 2, 6, 9, 4, 2, 5, 8, 3, 4],
        ),
        (
            ScriptGroup::Other,
            "Arial Unicode MS",
            "DejaVu Sans",
            [2, 11, 6, 4, 2, 2, 2, 2, 2, 4],
        ),
        (
            ScriptGroup::Symbol,
            "Cambria Math",
            "STIX Two Math",
            [2, 4, 5, 3, 5, 4, 6, 3, 2, 4],
        ),
        (
            ScriptGroup::User,
            "D2Coding",
            "JetBrains Mono",
            [2, 11, 5, 9, 2, 2, 3, 2, 2, 7],
        ),
    ];
    for (script, face, subst, panose_bytes) in script_fonts {
        let mut ff = FontFace::new(0, face)
            .with_panose(PanoseInfo::from_bytes(panose_bytes))
            .with_subst_font(SubstFont {
                face: subst.to_string(),
                font_type: FontType::TrueType,
                is_embedded: false,
                bin_item_id_ref: None,
            });
        ff.default_name = Some(format!("Default-{face}"));
        lossless.doc_info_ext.fonts_by_script.buckets[script.index()] = vec![ff];
    }

    // Add 18 RichBorderFills covering ALL 18 BorderLineStyle values (0..=17)
    lossless.doc_info_ext.rich_border_fills.clear();
    for raw in 0u8..=17 {
        let style = BorderLineStyle::from_hwp5(raw);
        let fill = match raw % 4 {
            0 => FillBrush::Solid(SolidFill {
                background_color: Some(ColorRef::rgb(240, 245, 255)),
                pattern_color: Some(ColorRef::rgb(120, 130, 140)),
                hatch_style: Some(HatchStyle::CrossDiagonal),
                alpha: 210,
            }),
            1 => FillBrush::Gradient(GradientFill {
                kind: GradientKind::Radial,
                angle_deg: 45,
                center_x: 50,
                center_y: 50,
                step: 255,
                blur: 5,
                step_center: 60,
                colors: vec![ColorRef::rgb(255, 0, 0), ColorRef::rgb(0, 0, 255)],
                positions: Vec::new(),
                alpha: 190,
            }),
            2 => FillBrush::Image(ImageFill {
                mode: ImageFillMode::CenterZoom,
                brightness: 15,
                contrast: -10,
                effect: ImageEffect::GrayScale,
                bin_data_id: 1,
                alpha: 160,
            }),
            _ => FillBrush::None,
        };
        let mut rbf = RichBorderFill {
            id: u16::from(raw) + 1,
            three_d: raw % 2 == 1,
            shadow: raw % 3 == 0,
            break_cell_separate_line: raw % 5 == 0,
            slash_diagonal: DiagonalSpec {
                shape: if raw == 17 {
                    DiagonalShape::Slash
                } else {
                    DiagonalShape::None
                },
                crooked: false,
                is_counter: false,
            },
            left: RichBorderEdge {
                style,
                width: HwpUnit::from_mm(0.25),
                color: ColorRef::rgb(raw * 10, 40, 80),
            },
            right: RichBorderEdge {
                style,
                width: HwpUnit::from_mm(0.4),
                color: ColorRef::rgb(20, raw * 10, 90),
            },
            top: RichBorderEdge {
                style,
                width: HwpUnit::from_mm(0.5),
                color: ColorRef::rgb(30, 50, raw * 10),
            },
            bottom: RichBorderEdge {
                style,
                width: HwpUnit::from_mm(0.12),
                color: ColorRef::BLACK,
            },
            diagonal_edge: RichBorderEdge {
                style: BorderLineStyle::Wave,
                width: HwpUnit::from_mm(0.3),
                color: ColorRef::rgb(200, 0, 0),
            },
            fill,
            ..RichBorderFill::default()
        };
        rbf.attr = rbf.encode_hwp5_attr();
        lossless.doc_info_ext.rich_border_fills.push(rbf);
    }

    let wire = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default())
        .expect("serialize 18 borders + 7-script + summary + prvtext");
    let reparsed = parse_hwp5_lossless(&wire).expect("re-parse HWP5");

    // 1. SummaryInformation & PrvText
    assert_eq!(reparsed.summary_info.title, "공공문서 제목");
    assert_eq!(reparsed.summary_info.subject, "회귀 테스트 주제");
    assert_eq!(reparsed.summary_info.author, "홍길동");
    assert_eq!(reparsed.summary_info.keywords, "HWP5,PANOSE,BorderFill");
    assert_eq!(
        reparsed.summary_info.comments,
        "Clean-room lossless round-trip"
    );
    assert_eq!(
        reparsed.preview.as_ref().and_then(|p| p.text.as_deref()),
        Some("미리보기 전용 PrvText 스트림 확인")
    );

    // 2. All 7 ScriptGroups + PANOSE + SubstFont
    for (script, face, subst, panose_bytes) in script_fonts {
        let bucket = reparsed.doc_info_ext.fonts_by_script.bucket(script);
        assert_eq!(bucket.len(), 1, "script {script:?} must have 1 font");
        assert_eq!(bucket[0].name, face);
        assert_eq!(
            bucket[0].panose.expect("PANOSE must survive").to_bytes(),
            panose_bytes
        );
        assert_eq!(
            bucket[0]
                .subst_font
                .as_ref()
                .expect("SubstFont must survive")
                .face,
            subst
        );
    }

    // 3. All 18 BorderLineStyle values (0..=17)
    assert_eq!(reparsed.doc_info_ext.rich_border_fills.len(), 18);
    for raw in 0u8..=17 {
        let expected_style = BorderLineStyle::from_hwp5(raw);
        let bf = &reparsed.doc_info_ext.rich_border_fills[usize::from(raw)];
        assert_eq!(bf.left.style, expected_style, "left style {raw}");
        assert_eq!(bf.right.style, expected_style, "right style {raw}");
        assert_eq!(bf.top.style, expected_style, "top style {raw}");
        assert_eq!(bf.bottom.style, expected_style, "bottom style {raw}");
        assert_eq!(bf.three_d, raw % 2 == 1);
        assert_eq!(bf.shadow, raw % 3 == 0);
        assert_eq!(bf.break_cell_separate_line, raw % 5 == 0);
    }
}

#[test]
fn hwp5_lossless_nested_tables_and_all_cell_break_modes() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();
    let w = doc.sections[0].page_def.content_width();

    let modes = [
        CellBreakMode::None,
        CellBreakMode::CellBreak,
        CellBreakMode::RowBreak,
    ];
    let mut rich_tables = std::collections::BTreeMap::new();

    for (idx, &mode) in modes.iter().enumerate() {
        let mut outer = Table::new_grid((idx + 1) as u32, 2, 2, w);
        outer.page_break = mode.to_legacy();
        outer.repeat_header = idx != 0;
        outer.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text(format!("Hdr-{idx}"))];
        outer.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("ColB")];
        outer.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("BodyA")];

        if idx == 1 {
            // Embed a 2x2 nested table inside outer cell (1, 1)
            let mut inner = Table::new_grid(99, 2, 2, HwpUnit::from_mm(50.0));
            inner.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("Nested-00")];
            inner.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("Nested-11")];
            outer.cell_mut(1, 1).unwrap().paragraphs = vec![
                Paragraph::from_text("Before nested"),
                Paragraph::with_table(inner),
            ];
        } else {
            outer.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("Leaf")];
        }

        let mut rt = RichTable::from(&outer);
        rt.break_mode = mode;
        rt.zones.push(TableZone {
            start_col: 0,
            start_row: 0,
            end_col: 1,
            end_row: 0,
            border_fill_id: 1,
        });
        if let Some(first_row) = rt.rows.first_mut()
            && let Some(c) = first_row.first_mut()
        {
            c.rotation_deg = if idx == 2 {
                CellRotation::Deg90.degrees()
            } else {
                CellRotation::Deg0.degrees()
            };
        }
        rich_tables.insert(outer.id, rt.clone());
        doc.sections[0].paragraphs.push(Paragraph::default());
        let p_idx = doc.sections[0].paragraphs.len() - 1;
        // Put RichTable in ParagraphExt::rich_controls to exercise full RichTable wire encoding (zones + break_mode + nested tables)
        let _ = p_idx;
    }

    let mut lossless = DocumentLossless::from_document(doc);
    for (idx, (_, rt)) in rich_tables.iter().enumerate() {
        lossless.paragraph_exts.insert(
            (0, idx),
            ParagraphExt {
                rich_controls: vec![RichInlineControl::Table(Box::new(rt.clone()))],
                ..ParagraphExt::default()
            },
        );
    }
    lossless.rich_tables = rich_tables;

    let wire = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default())
        .expect("serialize nested tables + CellBreakMode");
    let reparsed = parse_hwp5_lossless(&wire).expect("re-parse nested tables");

    let parsed_tables: Vec<&Table> = reparsed.document.sections[0]
        .paragraphs
        .iter()
        .flat_map(Paragraph::tables)
        .collect();
    assert_eq!(parsed_tables.len(), 3);

    for (idx, &expected_mode) in modes.iter().enumerate() {
        let tbl = parsed_tables[idx];
        assert_eq!(
            CellBreakMode::from_legacy(tbl.page_break),
            expected_mode,
            "table {idx} CellBreakMode mismatch"
        );
        assert_eq!(tbl.repeat_header, idx != 0);
        let rt = reparsed
            .rich_tables
            .get(&tbl.id)
            .expect("RichTable must be populated on re-parse");
        assert_eq!(rt.break_mode, expected_mode);
        assert_eq!(rt.zones.len(), 1, "TableZone must round-trip");
        assert_eq!(rt.zones[0].end_col, 1);
    }

    // Verify nested table inside table 1 cell (1, 1)
    let nested = parsed_tables[1]
        .cell(1, 1)
        .expect("cell (1,1)")
        .nested_tables()
        .next()
        .expect("nested table must survive HWP 5.0 round-trip");
    assert_eq!(nested.row_count, 2);
    assert_eq!(nested.col_count, 2);
    assert_eq!(nested.cell(0, 0).unwrap().plain_text(), "Nested-00");
    assert_eq!(nested.cell(1, 1).unwrap().plain_text(), "Nested-11");
}

#[test]
fn hwp5_real_samples_lossless_roundtrip_and_malformed_resilience() {
    let sample_files = [
        "biz_plan.hwp",
        "inner-table-01.hwp",
        "eq-01.hwp",
        "draw-group.hwp",
        "issue5169_viewtext_changetracking.hwp",
        "HWP5-nopassword-123456.hwp",
    ];
    if let Some(root) = sample_root() {
        for rel in sample_files {
            let path = root.join(rel);
            if !path.exists() {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read real hwp5 sample");
            let parsed = parse_hwp5_lossless(&bytes)
                .unwrap_or_else(|e| panic!("parse_hwp5_lossless failed on {rel}: {e}"));
            assert!(
                parsed
                    .doc_info_ext
                    .raw_provenance
                    .as_ref()
                    .is_some_and(|s| s.stream_seal.sealed),
                "{rel}: DocInfoSeal must be sealed"
            );
            let reserialized = serialize_hwp5_lossless(&parsed, &Hwp5SerializeOptions::default())
                .unwrap_or_else(|e| panic!("serialize_hwp5_lossless failed on {rel}: {e}"));
            let reparsed = parse_hwp5_lossless(&reserialized)
                .unwrap_or_else(|e| panic!("re-parse failed on {rel}: {e}"));
            assert_eq!(
                reparsed.document.sections.len(),
                parsed.document.sections.len(),
                "{rel}: section count changed on round-trip"
            );
        }
    }

    // Malformed / truncated / garbage inputs must return Err, never panic
    for bad in [
        &b""[..],
        &b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"[..],
        &[
            0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0xFF, 0xFF, 0xFF, 0xFF,
        ],
    ] {
        assert!(parse_hwp5(bad).is_err());
    }
}

// ============================================================================
// 2. Lossless HWPX Round-Trip Suite
// ============================================================================

#[test]
fn hwpx_lossless_inverted_landscape_break_non_latin_and_secpr_placement() {
    for is_landscape in [false, true] {
        let mut doc = Document::new_blank();
        doc.sections[0].page_def.landscape = is_landscape;
        if is_landscape {
            doc.sections[0].page_def.width = HwpUnit::from_mm(297.0);
            doc.sections[0].page_def.height = HwpUnit::from_mm(210.0);
        }
        let ps_word = doc.doc_info.push_para_shape(ParaShape {
            break_non_latin_word: BreakNonLatinWord::Word,
            ..ParaShape::default()
        });
        let ps_char = doc.doc_info.push_para_shape(ParaShape {
            break_non_latin_word: BreakNonLatinWord::Char,
            ..ParaShape::default()
        });
        doc.sections[0].paragraphs = vec![
            Paragraph::styled_text(ps_word, 0, "단어 단위 줄바꿈 테스트"),
            Paragraph::styled_text(ps_char, 0, "글자 단위 줄바꿈 테스트"),
        ];

        let lossless = DocumentLossless::from_document(doc);
        let hwpx_bytes = serialize_hwpx_lossless(&lossless, &HwpxSerializeOptions::default())
            .expect("serialize hwpx");

        // Inspect actual XML wire strings inside ZIP
        let sec0_xml = read_zip_entry_string(&hwpx_bytes, "Contents/section0.xml");
        let hdr_xml = read_zip_entry_string(&hwpx_bytes, "Contents/header.xml");

        // Inverted landscape rule (KS X 6101 / OWPML): WIDELY = Portrait, NARROWLY = Landscape
        let expected_land = if is_landscape { "NARROWLY" } else { "WIDELY" };
        assert!(
            sec0_xml.contains(&format!("landscape=\"{expected_land}\"")),
            "expected landscape=\"{expected_land}\" in section0.xml:\n{sec0_xml}"
        );

        // <hp:secPr> MUST appear inside the first <hp:p>'s first <hp:run>
        let p_pos = sec0_xml.find("<hp:p ").expect("first <hp:p>");
        let run_pos = sec0_xml[p_pos..].find("<hp:run ").expect("first <hp:run>") + p_pos;
        let secpr_pos = sec0_xml.find("<hp:secPr ").expect("<hp:secPr>");
        let first_run_end = sec0_xml[run_pos..]
            .find("</hp:run>")
            .expect("closing </hp:run>")
            + run_pos;
        assert!(
            p_pos < run_pos && run_pos < secpr_pos && secpr_pos < first_run_end,
            "<hp:secPr> must be nested inside first <hp:p>'s first <hp:run>"
        );

        // Inverted breakNonLatinWord rule: KEEP_WORD = Word, BREAK_WORD = Char
        assert!(
            hdr_xml.contains("breakNonLatinWord=\"KEEP_WORD\""),
            "Word mode must emit KEEP_WORD"
        );
        assert!(
            hdr_xml.contains("breakNonLatinWord=\"BREAK_WORD\""),
            "Char mode must emit BREAK_WORD"
        );

        // Re-parse and verify exact IR recovery (no double inversion!)
        let reparsed = parse_hwpx_lossless(&hwpx_bytes, None).expect("re-parse hwpx");
        assert_eq!(
            reparsed.document.sections[0].page_def.landscape,
            is_landscape
        );
        assert_eq!(
            reparsed
                .document
                .doc_info
                .para_shape(ps_word)
                .break_non_latin_word,
            BreakNonLatinWord::Word
        );
        assert_eq!(
            reparsed
                .document
                .doc_info
                .para_shape(ps_char)
                .break_non_latin_word,
            BreakNonLatinWord::Char
        );
    }
}

#[test]
fn hwpx_odf_aes_cbc_encrypted_real_sample_decrypts_with_123456() {
    let Some(root) = sample_root() else {
        return;
    };
    let enc_path = root.join("HWP5-password-123456.hwpx");
    if !enc_path.exists() {
        return;
    }
    let enc_bytes = std::fs::read(&enc_path).expect("read encrypted hwpx sample");
    assert_eq!(detect_format(&enc_bytes), Some(DocumentFormat::Hwpx));

    // 1. Missing password -> Unsupported error
    let err_missing = parse_hwpx(&enc_bytes).unwrap_err();
    assert!(
        matches!(err_missing.root_cause(), Hwp2xError::Unsupported(_)),
        "expected Unsupported when password omitted, got {err_missing:?}"
    );

    // 2. Wrong password -> Error
    assert!(parse_hwpx_with_password(&enc_bytes, Some("wrong-999999")).is_err());

    // 3. Correct password "123456" -> Decrypted lossless Document!
    let decrypted = parse_hwpx_lossless(&enc_bytes, Some("123456"))
        .expect("decrypt HWP5-password-123456.hwpx with 123456");
    assert!(decrypted.file_header.is_encrypted());
    let plain_text = DocumentCore::new(decrypted.document.clone()).to_plain_text();
    assert!(
        !plain_text.trim().is_empty(),
        "decrypted HWPX must contain non-empty document text"
    );

    // Compare against the unencrypted sibling sample if present
    let plain_path = root.join("HWP5-nopassword-123456.hwpx");
    if plain_path.exists() {
        let plain_bytes = std::fs::read(&plain_path).expect("read plain hwpx sibling");
        let plain_doc = parse_hwpx(&plain_bytes).expect("parse plain sibling");
        assert_eq!(
            plain_text.trim(),
            DocumentCore::new(plain_doc).to_plain_text().trim(),
            "decrypted HWP5-password-123456.hwpx must match HWP5-nopassword-123456.hwpx"
        );
    }
}

#[test]
fn hwpx_lossless_string_bin_id_ref_masterpage_chart_and_unknown_preservation() {
    // 1. Construct a synthetic HWPX with non-numeric OPF string binaryItemIDRef ("heroImg"),
    //    Chart/chart1.xml, Contents/masterpage0.xml, custom aux entry, and unknown XML element.
    let mut doc = Document::new_blank();
    let png_bytes = tiny_valid_png();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "hero.png".to_string(),
        ext: "png".to_string(),
        data: png_bytes.clone(),
    });
    doc.sections[0].paragraphs = vec![Paragraph {
        runs: vec![
            Run::text(0, "HWPX Lossless Rich Test"),
            Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_mm(25.0),
                    height: HwpUnit::from_mm(15.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "hero".to_string(),
                }),
            ),
        ],
        ..Paragraph::default()
    }];

    let mut lossless = DocumentLossless::from_document(doc);
    lossless.section_defs.insert(
        0,
        SectionDef {
            master_pages: vec![RichMasterPage {
                apply_to: MasterPageTarget::Even,
                overlap: true,
                is_extension: false,
                master_front: true,
                paragraphs: vec![Paragraph::from_text("바탕쪽 머리말 워터마크")],
                ..RichMasterPage::default()
            }],
            ..SectionDef::default()
        },
    );
    let sample_chart_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart">
  <c:chart><c:plotArea><c:barChart/></c:plotArea></c:chart>
</c:chartSpace>"#;
    lossless.preservation.hwpx_aux_entries.insert(
        "Chart/chart1.xml".to_string(),
        sample_chart_xml.as_bytes().to_vec(),
    );
    lossless.preservation.hwpx_aux_entries.insert(
        "Scripts/custom.js".to_string(),
        b"// preserved script".to_vec(),
    );
    lossless
        .preservation
        .unknown_xml_elements
        .push(UnknownXmlElement {
            tag_name: "hp:vendorExt".to_string(),
            attributes: vec![("version".to_string(), "9".to_string())],
            raw_xml: "<hp:vendorExt version=\"9\">preserved-xml</hp:vendorExt>".to_string(),
        });

    let wire1 = serialize_hwpx_lossless(&lossless, &HwpxSerializeOptions::default())
        .expect("serialize rich hwpx");

    // Verify ZIP entries directly
    let mp_xml = read_zip_entry_string(&wire1, "Contents/masterpage0.xml");
    assert!(mp_xml.contains("바탕쪽 머리말 워터마크"));
    let chart_in_zip = read_zip_entry_string(&wire1, "Chart/chart1.xml");
    assert!(chart_in_zip.contains("c:chartSpace"));
    let aux_script = read_zip_entry_string(&wire1, "Scripts/custom.js");
    assert_eq!(aux_script, "// preserved script");

    // Rewrite ZIP to test arbitrary string binaryItemIDRef="heroImg" in OPF + section0.xml!
    let mut src_zip = ZipArchive::new(Cursor::new(&wire1)).unwrap();
    let mut patched_buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut patched_buf);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..src_zip.len() {
            let mut f = src_zip.by_index(i).unwrap();
            let name = f.name().to_string();
            let mut data = Vec::new();
            f.read_to_end(&mut data).unwrap();
            let opts = if name == "mimetype" { stored } else { deflated };
            if name == "Contents/content.hpf" {
                let s = String::from_utf8(data)
                    .unwrap()
                    .replace("id=\"BIN0001\"", "id=\"heroImg\"")
                    .replace("id=\"hero\"", "id=\"heroImg\"");
                zw.start_file(&name, opts).unwrap();
                zw.write_all(s.as_bytes()).unwrap();
            } else if name == "Contents/section0.xml" {
                let s = String::from_utf8(data)
                    .unwrap()
                    .replace("binaryItemIDRef=\"BIN0001\"", "binaryItemIDRef=\"heroImg\"")
                    .replace("binaryItemIDRef=\"hero\"", "binaryItemIDRef=\"heroImg\"");
                zw.start_file(&name, opts).unwrap();
                zw.write_all(s.as_bytes()).unwrap();
            } else {
                zw.start_file(&name, opts).unwrap();
                zw.write_all(&data).unwrap();
            }
        }
        zw.finish().unwrap();
    }
    let patched_hwpx = patched_buf.into_inner();

    // Parse patched HWPX and assert string binaryItemIDRef, masterpage0, Chart/*.xml, and UnknownPreservation
    let parsed = parse_hwpx_lossless(&patched_hwpx, None).expect("parse patched hwpx");
    assert_eq!(parsed.document.doc_info.bin_data.len(), 1);
    assert_eq!(parsed.document.doc_info.bin_data[0].data, png_bytes);
    let has_pic_ref_1 = parsed.document.sections[0].paragraphs[0]
        .runs
        .iter()
        .any(|r| {
            matches!(
                r.control,
                Some(InlineControl::Picture(ref pic)) if pic.bin_item_id == 1
            )
        });
    assert!(
        has_pic_ref_1,
        "string binaryItemIDRef='heroImg' must resolve to bin_item_id=1"
    );
    assert!(
        !parsed.document.sections[0].master_pages.is_empty(),
        "masterpage0.xml must be attached to section 0"
    );
    assert!(
        parsed.document.sections[0].master_pages[0]
            .paragraphs
            .iter()
            .any(|p| p.plain_text().contains("바탕쪽 머리말 워터마크"))
    );
    assert!(
        parsed
            .preservation
            .hwpx_aux_entries
            .contains_key("Chart/chart1.xml")
    );
    assert!(
        parsed
            .preservation
            .hwpx_aux_entries
            .contains_key("Scripts/custom.js")
    );
    assert!(
        parsed
            .preservation
            .unknown_xml_elements
            .iter()
            .any(|e| e.raw_xml.contains("preserved-xml"))
    );

    // Also test real master-page-section-carry.hwpx sample if present
    if let Some(mp_sample) = sample_root()
        .map(|r| r.join("master-page-section-carry.hwpx"))
        .filter(|p| p.exists())
    {
        let mp_bytes = std::fs::read(&mp_sample).expect("read master-page sample");
        let parsed_mp = parse_hwpx_lossless(&mp_bytes, None).expect("parse master-page sample");
        let re_mp = serialize_hwpx_lossless(&parsed_mp, &HwpxSerializeOptions::default())
            .expect("re-serialize master-page sample");
        let reparsed_mp = parse_hwpx_lossless(&re_mp, None).expect("re-parse master-page sample");
        assert_eq!(
            reparsed_mp.document.sections.len(),
            parsed_mp.document.sections.len()
        );
    }
}

// ============================================================================
// 3. HML 2.x Preflight + Lossless Round-Trip Suite
// ============================================================================

#[test]
fn hml_preflight_illegal_xml_chars_xxe_dtd_rejection_and_bindata_tail_roundtrip() {
    // 1. Preflight blocks illegal XML 1.0 control chars (e.g. \x0B, \x00, \x1F) when allow_lossy=false
    let mut bad_doc = Document::new_blank();
    bad_doc.sections[0].paragraphs = vec![Paragraph::from_text("Bad control \u{000B} char")];
    let issues = preflight_hml(&bad_doc);
    assert!(
        issues
            .iter()
            .any(|m| m.contains("HML_INVALID_XML_CHARACTER")),
        "preflight must flag illegal XML 1.0 char, got {issues:?}"
    );
    let err = serialize_hml(&bad_doc, false).unwrap_err();
    assert!(matches!(err.root_cause(), Hwp2xError::LossySaveBlocked(_)));

    // 2. Parser preflight rejects illegal XML control chars AND XXE/DOCTYPE declarations
    let xml_with_ctrl = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
        <HWPML Version=\"2.8\"><HEAD/><BODY><SECTION><P><TEXT><CHAR>bad\u{0007}bell</CHAR></TEXT></P></SECTION></BODY></HWPML>";
    assert!(validate_hml_structure(xml_with_ctrl).is_err());
    assert!(parse_hml(xml_with_ctrl).is_err());

    let xml_with_xxe = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE HWPML [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<HWPML Version="2.8"><HEAD/><BODY><SECTION><P><TEXT><CHAR>&xxe;</CHAR></TEXT></P></SECTION></BODY></HWPML>"#;
    let xxe_err = validate_hml_structure(xml_with_xxe).unwrap_err();
    assert!(
        xxe_err.to_string().contains("DTD") || xxe_err.to_string().contains("XXE"),
        "expected DTD/XXE rejection, got {xxe_err}"
    );
    assert!(parse_hml(xml_with_xxe).is_err());

    // 3. Full lossless HML round-trip with <TAIL><BINDATASTORAGE>
    let mut doc = Document::sample_demo();
    let png = tiny_valid_png();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: png.clone(),
    });
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_mm(18.0),
                height: HwpUnit::from_mm(12.0),
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                alt_text: "tail-img".to_string(),
            }),
        )],
        ..Paragraph::default()
    });
    let lossless = DocumentLossless::from_document(doc);
    let hml_xml = serialize_hml_lossless(&lossless, false).expect("serialize lossless HML");
    assert!(hml_xml.contains("<TAIL>"));
    assert!(hml_xml.contains("<BINDATASTORAGE>"));
    assert!(hml_xml.contains("<BINDATA "));

    validate_hml_structure(&hml_xml).expect("generated HML must pass structural preflight");
    let reparsed = parse_hml_lossless(&hml_xml).expect("re-parse HML lossless");
    assert_eq!(reparsed.document.format, DocumentFormat::Hml);
    assert_eq!(reparsed.document.doc_info.bin_data.len(), 1);
    assert_eq!(reparsed.document.doc_info.bin_data[0].data, png);
    assert!(
        DocumentCore::new(reparsed.document)
            .to_plain_text()
            .contains("공공 문서 표준 보고서")
    );
}

#[test]
fn hml_real_samples_preflight_and_lossless_roundtrip() {
    let Some(root) = sample_root() else {
        return;
    };
    let hml_samples = [
        "hml/aligns.hml",
        "hml/formatting_table.hml",
        "hml/exambank_math_equations_min.hml",
        "hml/issue_9031/issue_9031_synthetic.hml",
        "hml/issue_9031/issue_9031_synthetic_top.hml",
    ];
    for rel in hml_samples {
        let path = root.join(rel);
        if !path.exists() {
            continue;
        }
        let xml = std::fs::read_to_string(&path).expect("read real HML sample");
        validate_hml_structure(&xml)
            .unwrap_or_else(|e| panic!("validate_hml_structure failed on {rel}: {e}"));
        let parsed = parse_hml_lossless(&xml)
            .unwrap_or_else(|e| panic!("parse_hml_lossless failed on {rel}: {e}"));
        assert!(
            !parsed.document.sections.is_empty(),
            "{rel}: expected >= 1 section"
        );
        let reserialized = serialize_hml_lossless(&parsed, true)
            .unwrap_or_else(|e| panic!("serialize_hml_lossless failed on {rel}: {e}"));
        validate_hml_structure(&reserialized)
            .unwrap_or_else(|e| panic!("re-serialized {rel} failed HML preflight: {e}"));
        let reparsed = parse_hml_lossless(&reserialized)
            .unwrap_or_else(|e| panic!("re-parse HML failed on {rel}: {e}"));
        assert_eq!(
            reparsed.document.sections.len(),
            parsed.document.sections.len()
        );
    }
}

// ============================================================================
// 4. HWP 3.x Round-Trip, Real Samples & Encryption Detection Suite
// ============================================================================

#[test]
fn hwp3_roundtrip_compressed_and_uncompressed_and_real_samples() {
    let mut doc = Document::new_blank();
    doc.summary.title = "훈민정음 테스트".to_string();
    doc.summary.author = "세종대왕".to_string();
    doc.sections[0].page_def.landscape = true;
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("가나다라마바사 한글 조합형 인코딩 12345 ABC"),
        Paragraph::from_text("표와 문단 양방향 직렬화 테스트 — 완료"),
    ];
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(100.0));
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("항목")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("수치")];
    tbl.cell_mut(1, 0).unwrap().paragraphs = vec![Paragraph::from_text("사과")];
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("100")];
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    for compress in [true, false] {
        let bytes = serialize_hwp3_with_options(&doc, &Hwp3SerializeOptions { compress })
            .expect("serialize hwp3");
        assert_eq!(detect_format(&bytes), Some(DocumentFormat::Hwp3));
        let parsed = parse_hwp3(&bytes).expect("parse hwp3");
        assert_eq!(parsed.format, DocumentFormat::Hwp3);
        assert_eq!(parsed.summary.title, "훈민정음 테스트");
        assert_eq!(parsed.summary.author, "세종대왕");
        assert!(parsed.sections[0].page_def.landscape);
        let tables: Vec<&Table> = parsed.sections[0]
            .paragraphs
            .iter()
            .flat_map(Paragraph::tables)
            .collect();
        assert_eq!(
            tables.len(),
            1,
            "HWP3 round-trip (compress={compress}) must preserve serialized table"
        );
        let rt_tbl = tables[0];
        assert_eq!(rt_tbl.row_count, 2);
        assert_eq!(rt_tbl.col_count, 2);
        assert_eq!(rt_tbl.cell(0, 0).unwrap().plain_text(), "항목");
        assert_eq!(rt_tbl.cell(0, 1).unwrap().plain_text(), "수치");
        assert_eq!(rt_tbl.cell(1, 0).unwrap().plain_text(), "사과");
        assert_eq!(rt_tbl.cell(1, 1).unwrap().plain_text(), "100");
        let plain = DocumentCore::new(parsed).to_plain_text();
        assert!(plain.contains("가나다라마바사 한글 조합형 인코딩 12345 ABC"));
        assert!(plain.contains("표와 문단 양방향 직렬화 테스트"));
    }

    // Verify KSC 5601 Hanja (0x4000..=0x5317) decoding via encode_hwp3_minimal -> parse_hwp3
    let hanja_bytes = hwp2x::parser::hwp3::encode_hwp3_minimal(
        "한자문서",
        "홍길동",
        &["大韓民國 한자 변환 테스트"],
        true,
    )
    .expect("encode hwp3 with hanja");
    let parsed_hanja = parse_hwp3(&hanja_bytes).expect("parse hwp3 hanja");
    assert!(
        DocumentCore::new(parsed_hanja)
            .to_plain_text()
            .contains("大韓民國 한자 변환 테스트")
    );

    // Real HWP 3.x samples
    if let Some(root) = sample_root() {
        for rel in ["hwp3-sample.hwp", "hwp3-sample5.hwp"] {
            let path = root.join(rel);
            if !path.exists() {
                continue;
            }
            let bytes = std::fs::read(&path).expect("read hwp3 sample");
            assert_eq!(detect_format(&bytes), Some(DocumentFormat::Hwp3));
            let parsed = parse_hwp3_lossless(&bytes, None)
                .unwrap_or_else(|e| panic!("parse_hwp3_lossless failed on {rel}: {e}"));
            let text = DocumentCore::new(parsed.document.clone()).to_plain_text();
            assert!(!text.trim().is_empty(), "{rel}: expected non-empty text");

            // Re-serialize through serialize_hwp3 and re-parse cleanly
            let roundtripped = serialize_hwp3(&parsed.document)
                .unwrap_or_else(|e| panic!("serialize_hwp3 failed on {rel}: {e}"));
            let reparsed = parse_hwp3(&roundtripped)
                .unwrap_or_else(|e| panic!("re-parse hwp3 failed on {rel}: {e}"));
            assert!(!reparsed.sections[0].paragraphs.is_empty());
        }

        // Encrypted HWP 3.x detection (`HWP3-password-123456.hwp`)
        let enc_path = root.join("HWP3-password-123456.hwp");
        if enc_path.exists() {
            let enc_bytes = std::fs::read(&enc_path).expect("read encrypted hwp3 sample");
            assert_eq!(detect_format(&enc_bytes), Some(DocumentFormat::Hwp3));

            let err_none = parse_hwp3_lossless(&enc_bytes, None).unwrap_err();
            assert!(
                matches!(err_none.root_cause(), Hwp2xError::Unsupported(_)),
                "expected Unsupported for encrypted HWP3, got {err_none:?}"
            );
            assert!(
                err_none.to_string().contains("PasswordRequired"),
                "expected PasswordRequired diagnostic, got: {err_none}"
            );

            let err_pw = parse_hwp3_lossless(&enc_bytes, Some("123456")).unwrap_err();
            assert!(matches!(err_pw.root_cause(), Hwp2xError::Unsupported(_)));
        }
    }
}

// ============================================================================
// 5. PDF 1.4–1.7 Importer E2E Suite
// ============================================================================

#[test]
fn pdf_import_filters_flate_paeth_tiff_lzw_ascii85_runlength_and_limits() {
    // 1. Flate + PNG Paeth (and None/Sub/Up/Average) predictor verification
    let rows: [[u8; 6]; 5] = [
        [12, 34, 56, 78, 90, 112],
        [20, 40, 60, 90, 110, 130],
        [30, 50, 70, 100, 120, 140],
        [35, 65, 85, 115, 135, 155],
        [99, 17, 200, 44, 188, 7],
    ];
    let bpp = 3usize;
    let mut encoded = Vec::new();
    let mut prev = [0u8; 6];
    for (r_idx, row) in rows.iter().enumerate() {
        let ftype = r_idx as u8;
        encoded.push(ftype);
        for i in 0..6 {
            let left = if i >= bpp { row[i - bpp] } else { 0 };
            let up = prev[i];
            let up_left = if i >= bpp { prev[i - bpp] } else { 0 };
            let pred = match ftype {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((u16::from(left) + u16::from(up)) / 2) as u8,
                4 => {
                    let (a, b, c) = (i32::from(left), i32::from(up), i32::from(up_left));
                    let p = a + b - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        up_left
                    }
                }
                _ => 0,
            };
            encoded.push(row[i].wrapping_sub(pred));
        }
        prev = *row;
    }
    let flat_expected: Vec<u8> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    let z = zlib_compress(&encoded);
    let flated = pdf_filters::decode_flate(&z, 1024).expect("flate decode");
    let unpredicted = pdf_filters::apply_png_predictor(&flated, 2, 3, 8, 1024).expect("png paeth");
    assert_eq!(unpredicted, flat_expected);

    // 2. TIFF Predictor 2 (RGB 8-bit & Gray 4-bit)
    let tiff_rgb_diff = vec![10u8, 20, 30, 5, 5, 10, 10, 5, 10];
    assert_eq!(
        pdf_filters::apply_tiff_predictor_2(tiff_rgb_diff, 3, 3, 8, 1024).unwrap(),
        vec![10, 20, 30, 15, 25, 40, 25, 30, 50]
    );
    let tiff_4b_diff = vec![(3 << 4) | 2, (4 << 4) | 1];
    assert_eq!(
        pdf_filters::apply_tiff_predictor_2(tiff_4b_diff, 4, 1, 4, 1024).unwrap(),
        vec![(3 << 4) | 5, (9 << 4) | 10]
    );

    // 3. LZW EarlyChange=0 and EarlyChange=1 across 9->10->11-bit dictionary expansion
    let mut payload = Vec::new();
    for i in 0..1600usize {
        payload.push(((i * 41 + (i / 11) * 23) & 0xFF) as u8);
        if i % 19 == 0 {
            payload.extend_from_slice(b"HWP2X_LZW_SEQ");
        }
    }
    for early_change in [false, true] {
        let enc = lzw_encode_msb(&payload, early_change);
        let dec = pdf_filters::decode_lzw(&enc, early_change, 64 * 1024)
            .unwrap_or_else(|e| panic!("LZW decode early_change={early_change} failed: {e}"));
        assert_eq!(dec, payload);
    }

    // 4. ASCII85 (z shorthand + tail) + RunLengthDecode + E2E PDF stream with chained filters
    assert_eq!(
        pdf_filters::decode_ascii85(b"z 9jqo^ ~>", 1024).unwrap(),
        b"\x00\x00\x00\x00Man "
    );
    assert_eq!(
        pdf_filters::decode_run_length(&[2, b'X', b'Y', b'Z', 253, b'Q', 128], 1024).unwrap(),
        b"XYZQQQQ"
    );

    // Zip-bomb ceiling enforcement on Flate & LZW
    let bomb = zlib_compress(&vec![0x41u8; 8192]);
    assert!(pdf_filters::decode_flate(&bomb, 512).is_err());

    // E2E PDF stream using LZWDecode (EarlyChange=0) in content stream
    let plain_stream = b"BT /F1 12 Tf 72 720 Td (LZW EarlyChange Zero Stream OK) Tj ET";
    let lzw_stream = lzw_encode_msb(plain_stream, false);
    let mut cs_obj = format!(
        "<< /Filter /LZWDecode /DecodeParms << /EarlyChange 0 >> /Length {} >>\nstream\n",
        lzw_stream.len()
    )
    .into_bytes();
    cs_obj.extend_from_slice(&lzw_stream);
    cs_obj.extend_from_slice(b"\nendstream");

    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        cs_obj,
    ];
    let pdf_bytes = build_synthetic_pdf(&objects, "");
    let res = import_pdf_bytes(&pdf_bytes, &PdfImportOptions::default()).expect("LZW PDF import");
    assert_eq!(
        res.document.sections[0].paragraphs[0].plain_text(),
        "LZW EarlyChange Zero Stream OK"
    );
}

#[test]
fn pdf_import_xref_objstm_ruled_table_multicolumn_editable_and_fidelity() {
    // 1. PDF 1.5 with PNG-Up predicted /XRef stream + /ObjStm compressed objects
    let mut pdf15 = Vec::new();
    pdf15.extend_from_slice(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n");
    let off3 = pdf15.len();
    pdf15.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
    );
    let off5 = pdf15.len();
    let cs = b"BT /F1 12 Tf 72 720 Td (XRef Stream Plus ObjStm OK) Tj ET";
    pdf15.extend_from_slice(format!("5 0 obj\n<< /Length {} >>\nstream\n", cs.len()).as_bytes());
    pdf15.extend_from_slice(cs);
    pdf15.extend_from_slice(b"\nendstream\nendobj\n");

    let b1 = b"<< /Type /Catalog /Pages 2 0 R >>";
    let b2 = b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>";
    let b4 = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let mut bodies = Vec::new();
    let o1 = 0usize;
    bodies.extend_from_slice(b1);
    bodies.push(b' ');
    let o2 = bodies.len();
    bodies.extend_from_slice(b2);
    bodies.push(b' ');
    let o4 = bodies.len();
    bodies.extend_from_slice(b4);
    let hdr = format!("1 {o1} 2 {o2} 4 {o4} ");
    let first = hdr.len();
    let mut objstm_raw = hdr.into_bytes();
    objstm_raw.extend_from_slice(&bodies);
    let objstm_z = zlib_compress(&objstm_raw);
    let off6 = pdf15.len();
    pdf15.extend_from_slice(
        format!(
            "6 0 obj\n<< /Type /ObjStm /N 3 /First {first} /Filter /FlateDecode /Length {} >>\nstream\n",
            objstm_z.len()
        )
        .as_bytes(),
    );
    pdf15.extend_from_slice(&objstm_z);
    pdf15.extend_from_slice(b"\nendstream\nendobj\n");

    let off7 = pdf15.len();
    let xref_rows: [[u8; 4]; 8] = [
        [0, 0, 0, 255],
        [2, 0, 6, 0],
        [2, 0, 6, 1],
        [1, (off3 >> 8) as u8, (off3 & 0xFF) as u8, 0],
        [2, 0, 6, 2],
        [1, (off5 >> 8) as u8, (off5 & 0xFF) as u8, 0],
        [1, (off6 >> 8) as u8, (off6 & 0xFF) as u8, 0],
        [1, (off7 >> 8) as u8, (off7 & 0xFF) as u8, 0],
    ];
    let mut pred = Vec::new();
    let mut prev = [0u8; 4];
    for row in &xref_rows {
        pred.push(2); // PNG Up
        for i in 0..4 {
            pred.push(row[i].wrapping_sub(prev[i]));
        }
        prev = *row;
    }
    let xref_z = zlib_compress(&pred);
    pdf15.extend_from_slice(
        format!(
            "7 0 obj\n<< /Type /XRef /Size 8 /Root 1 0 R /W [1 2 1] /Index [0 8] /Filter /FlateDecode /DecodeParms << /Predictor 12 /Columns 4 >> /Length {} >>\nstream\n",
            xref_z.len()
        )
        .as_bytes(),
    );
    pdf15.extend_from_slice(&xref_z);
    pdf15.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{off7}\n%%EOF\n").as_bytes());

    let res15 = import_pdf_bytes(&pdf15, &PdfImportOptions::default()).expect("PDF 1.5 import");
    assert_eq!(
        res15.document.sections[0].paragraphs[0].plain_text(),
        "XRef Stream Plus ObjStm OK"
    );

    // 2. Ruled table + 2-column reflow (Editable) vs Fidelity TextBox mode
    let table_and_cols = b"\
BT /F1 18 Tf 72 790 Td (Quarterly Analytical Summary) Tj ET
BT /F1 10 Tf 72 745 Td (Left column paragraph line one.) Tj ET
BT /F1 10 Tf 72 730 Td (Left column paragraph line two.) Tj ET
BT /F1 10 Tf 72 715 Td (Left column paragraph line three.) Tj ET
BT /F1 10 Tf 320 745 Td (Right column paragraph line one.) Tj ET
BT /F1 10 Tf 320 730 Td (Right column paragraph line two.) Tj ET
BT /F1 10 Tf 320 715 Td (Right column paragraph line three.) Tj ET
0.88 0.92 0.98 rg
100 630 300 30 re f
0 0 0 RG 1 w
100 660 m 400 660 l
100 630 m 400 630 l
100 600 m 400 600 l
100 660 m 100 600 l
250 630 m 250 600 l
400 660 m 400 600 l
S
0 0 0 rg
BT /F1 11 Tf 200 640 Td (Span2 Header) Tj ET
BT /F1 11 Tf 130 610 Td (CellLeft) Tj ET
BT /F1 11 Tf 280 610 Td (CellRight) Tj ET";
    let mut cs_obj = format!("<< /Length {} >>\nstream\n", table_and_cols.len()).into_bytes();
    cs_obj.extend_from_slice(table_and_cols);
    cs_obj.extend_from_slice(b"\nendstream");
    let objects = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        cs_obj,
    ];
    let pdf_doc = build_synthetic_pdf(&objects, "");

    let editable = import_pdf_bytes(
        &pdf_doc,
        &PdfImportOptions {
            profile: ImportProfile::Editable,
            ..PdfImportOptions::default()
        },
    )
    .expect("Editable import");
    assert_eq!(editable.stats.detected_tables, 1);
    assert_eq!(editable.document.sections[0].column_def.count, 2);
    let tbl = editable.document.sections[0]
        .paragraphs
        .iter()
        .flat_map(Paragraph::tables)
        .next()
        .expect("reconstructed ruled table");
    assert_eq!(tbl.rows[0].cells[0].col_span, 2);
    assert!(tbl.rows[0].cells[0].plain_text().contains("Span2 Header"));

    let full_text = DocumentCore::new(editable.document.clone()).to_plain_text();
    let pos_l3 = full_text.find("Left column paragraph line three").unwrap();
    let pos_r1 = full_text.find("Right column paragraph line one").unwrap();
    assert!(pos_l3 < pos_r1, "left column must precede right column");

    let fidelity = import_pdf_bytes(
        &pdf_doc,
        &PdfImportOptions {
            profile: ImportProfile::Fidelity,
            ..PdfImportOptions::default()
        },
    )
    .expect("Fidelity import");
    assert_eq!(fidelity.stats.detected_tables, 1);
    assert!(fidelity.document.sections[0].paragraphs.iter().any(|p| {
        p.runs
            .iter()
            .any(|r| matches!(r.control, Some(InlineControl::TextBox(_))))
    }));
}

#[test]
fn pdf_import_real_sample_pdfs_editable_fidelity_and_export() {
    let Some(root) = sample_root() else {
        return;
    };
    let dir = root.join("hml");
    if !dir.exists() {
        return;
    }
    for name in [
        "aligns-hancom-viewer-macos.pdf",
        "formatting-table-hancom-viewer-macos.pdf",
        "exambank_math_equations_min-2024.pdf",
    ] {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read real pdf");
        let editable = import_pdf_bytes(&bytes, &PdfImportOptions::default())
            .unwrap_or_else(|e| panic!("Editable import failed on {name}: {e}"));
        assert!(editable.stats.imported_pages >= 1);

        let fidelity = import_pdf_bytes(
            &bytes,
            &PdfImportOptions {
                profile: ImportProfile::Fidelity,
                ..PdfImportOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("Fidelity import failed on {name}: {e}"));
        assert_eq!(fidelity.stats.imported_pages, editable.stats.imported_pages);

        // Must cleanly export into both HWP5 and HWPX
        let hwp5 = serialize_hwp5(&editable.document).expect("export imported PDF to HWP5");
        let hwpx = serialize_hwpx(&editable.document).expect("export imported PDF to HWPX");
        assert!(parse_hwp5(&hwp5).is_ok());
        assert!(parse_hwpx(&hwpx).is_ok());
    }
}

// ============================================================================
// 6. Cross-Format Deterministic Byte Reproducibility & Parity Suite
// ============================================================================

#[test]
fn cross_format_deterministic_byte_reproducibility_and_parity() {
    let mut doc = Document::sample_demo();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: tiny_valid_png(),
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::with_equation(EquationObject::new("E = mc^2")));
    let lossless = DocumentLossless::from_document(doc.clone());

    let formats = [
        SerializeFormat::Hwp5,
        SerializeFormat::Hwp5Distribution,
        SerializeFormat::Hwpx,
        SerializeFormat::Hml,
        SerializeFormat::Hwp3,
        SerializeFormat::HtmlSemantic,
        SerializeFormat::HtmlFixed,
        SerializeFormat::Markdown,
    ];

    for fmt in formats {
        let opts = SerializeOptions::for_format(fmt);
        let run1 = serialize_document_lossless(&lossless, &opts)
            .unwrap_or_else(|e| panic!("serialize {fmt:?} run 1 failed: {e}"));
        let run2 = serialize_document_lossless(&lossless, &opts)
            .unwrap_or_else(|e| panic!("serialize {fmt:?} run 2 failed: {e}"));
        assert!(!run1.is_empty(), "{fmt:?} emitted empty bytes");
        assert_eq!(
            run1, run2,
            "{fmt:?} serializer MUST be 100% deterministic byte-for-byte"
        );

        let doc_run1 = serialize_document(&doc, &opts).unwrap();
        let doc_run2 = serialize_document(&doc, &opts).unwrap();
        assert_eq!(
            doc_run1, doc_run2,
            "canonical {fmt:?} must be deterministic"
        );
    }

    // Cross-format round-trip chain: Document -> HWP5 -> HWPX -> HML -> HWP5
    let b_hwp5 = serialize_hwp5(&doc).unwrap();
    let d_hwp5 = parse_bytes(&b_hwp5).unwrap();
    let b_hwpx = serialize_hwpx(&d_hwp5).unwrap();
    let d_hwpx = parse_bytes(&b_hwpx).unwrap();
    let s_hml = serialize_hml(&d_hwpx, false).unwrap();
    let d_hml = parse_bytes(s_hml.as_bytes()).unwrap();
    let b_hwp5_final = serialize_hwp5(&d_hml).unwrap();
    let d_final = parse_bytes(&b_hwp5_final).unwrap();

    let final_text = DocumentCore::new(d_final.clone()).to_plain_text();
    assert!(final_text.contains("공공 문서 표준 보고서"));
    assert!(final_text.contains("서버 라이선스"));
    assert!(final_text.contains("기술 지원"));
    assert_eq!(DocumentCore::new(d_final).info().table_count, 1);

    // Verify HTML5 (semantic & fixed) and GFM Markdown outputs contain structured content
    let html_sem = String::from_utf8(
        serialize_document(
            &doc,
            &SerializeOptions::for_format(SerializeFormat::HtmlSemantic),
        )
        .unwrap(),
    )
    .unwrap();
    let html_fix = String::from_utf8(
        serialize_document(
            &doc,
            &SerializeOptions::for_format(SerializeFormat::HtmlFixed),
        )
        .unwrap(),
    )
    .unwrap();
    let md = String::from_utf8(
        serialize_document(
            &doc,
            &SerializeOptions::for_format(SerializeFormat::Markdown),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(html_sem.contains("<table") && html_sem.contains("공공 문서 표준 보고서"));
    assert!(html_fix.contains("<!DOCTYPE html>") && html_fix.contains("공공 문서 표준 보고서"));
    assert!(md.contains("| 항목 |") || md.contains("|항목|") || md.contains("항목"));
    assert!(md.contains("공공 문서 표준 보고서"));

    // Verify BinDataBytes::Loaded preservation in lossless round-trip
    let re_hwp5 = parse_hwp5_lossless(&b_hwp5).unwrap();
    assert!(matches!(
        re_hwp5.doc_info_ext.rich_bin_data.first().map(|b| &b.bytes),
        Some(BinDataBytes::Loaded(bytes)) if !bytes.is_empty()
    ));
}

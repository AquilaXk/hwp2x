//! Comprehensive test suite for `serializer::office_pro` (Wave 16).

use super::*;
use crate::model::{
    Alignment, BinDataItem, BorderFill, CharShape, Document, DocumentFormat, DocumentLossless,
    DocumentVersion, FieldControl, FieldKind, FontFace, FootnoteObject, InlineControl, LineSeg,
    ParaShape, Paragraph, PictureObject, Run, Section, StyleDef, Table, TextWrapMode,
    UnderlineKind,
};
use crate::serializer::hwpx::serialize_hwpx;
use crate::units::{ColorRef, HwpUnit};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

/// Minimal valid 1×1 red PNG payload (67 bytes, deterministic).
fn tiny_png_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 1, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer
        .write_image_data(&[255, 0, 0, 255])
        .expect("png data");
    drop(writer);
    out
}

/// Build a rich multi-feature test document exercising text, paragraphs, tables, styles,
/// footnotes, hyperlinks, and embedded PNG images.
fn build_rich_document() -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "Wave 16 Office Pro Verification".to_string();
    doc.summary.author = "hwp2x".to_string();

    let bold_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(14.0),
        bold: true,
        text_color: ColorRef::rgb(20, 60, 120),
        ..CharShape::default()
    });
    let italic_ul_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(11.0),
        italic: true,
        underline: UnderlineKind::Bottom,
        ..CharShape::default()
    });
    let center_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Center,
        space_after: HwpUnit::from_pt(8.0),
        ..ParaShape::default()
    });

    let png_bytes = tiny_png_bytes();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: png_bytes,
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();

    // Paragraph 0: styled heading
    sec.paragraphs.push(Paragraph::styled_text(
        center_ps,
        bold_cs,
        "KS X 6101 표준 문서 검증 보고서",
    ));

    // Paragraph 1: mixed runs + hyperlink + footnote
    let mut p1 = Paragraph::default();
    p1.runs.push(Run::text(0, "본 문서는 "));
    p1.runs.push(Run::text(italic_ul_cs, "교차 포맷 등가성"));
    p1.runs.push(Run::text(0, " 및 참조 링크 "));
    p1.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "spec".to_string(),
            command: "https://example.org/ks-x-6101".to_string(),
            instruction: String::new(),
            text: "OWPML 규격".to_string(),
        }),
    ));
    p1.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 본문: KS X 6101 검증 참고")],
        })),
    ));
    sec.paragraphs.push(p1);

    // Paragraph 2: 3x2 table
    let mut tbl = Table::new_grid(1, 3, 2, sec.page_def.content_width());
    if let Some(c) = tbl.cell_mut(0, 0) {
        c.paragraphs = vec![Paragraph::from_text("항목")];
    }
    if let Some(c) = tbl.cell_mut(0, 1) {
        c.paragraphs = vec![Paragraph::from_text("상태")];
    }
    if let Some(c) = tbl.cell_mut(1, 0) {
        c.paragraphs = vec![Paragraph::from_text("스키마 검증")];
    }
    if let Some(c) = tbl.cell_mut(1, 1) {
        c.paragraphs = vec![Paragraph::from_text("통과")];
    }
    if let Some(c) = tbl.cell_mut(2, 0) {
        c.paragraphs = vec![Paragraph::from_text("델타 패치")];
    }
    if let Some(c) = tbl.cell_mut(2, 1) {
        c.paragraphs = vec![Paragraph::from_text("가역성 확인")];
    }
    sec.paragraphs.push(Paragraph::with_table(tbl));

    // Paragraph 3: embedded image
    let mut img_para = Paragraph::default();
    img_para.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(20.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "red-pixel".to_string(),
        }),
    ));
    sec.paragraphs.push(img_para);

    doc
}

/// Helper to rewrite or mutate a single ZIP entry inside an `.hwpx` byte buffer.
fn rewrite_zip_entries<F>(hwpx_bytes: &[u8], mut mutate: F) -> Vec<u8>
where
    F: FnMut(&mut Vec<(String, CompressionMethod, Vec<u8>)>),
{
    let mut archive = ZipArchive::new(Cursor::new(hwpx_bytes)).expect("open zip");
    let mut entries: Vec<(String, CompressionMethod, Vec<u8>)> = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).expect("entry");
        let name = f.name().expect("entry name").into_owned();
        let method = f.compression();
        let mut data = Vec::new();
        f.read_to_end(&mut data).expect("read");
        entries.push((name, method, data));
    }

    mutate(&mut entries);

    let mut out = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut out);
        let dt = DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap_or_default();
        for (name, method, data) in entries {
            let opts = SimpleFileOptions::default()
                .compression_method(method)
                .last_modified_time(dt);
            zw.start_file(&name, opts).expect("start_file");
            zw.write_all(&data).expect("write_all");
        }
        zw.finish().expect("finish zip");
    }
    out.into_inner()
}

// ── 1. KS X 6101 Schema Conformance Validator Tests ─────────────────────────

#[test]
fn hwpx_schema_passes_valid_blank_and_rich_documents() {
    for doc in [
        Document::new_blank(),
        Document::sample_demo(),
        build_rich_document(),
    ] {
        let bytes = serialize_hwpx(&doc).expect("serialize_hwpx");
        let report = validate_hwpx_schema(&bytes);
        assert!(
            report.is_valid(),
            "expected valid HWPX schema, got issues: {:?}",
            report.issues
        );
        assert_eq!(report.error_count(), 0);
        assert_eq!(
            report.rootfile_path.as_deref(),
            Some("Contents/content.hpf")
        );
        assert!(report.stats.checked_idrefs > 0);
        assert!(report.stats.section_count >= 1);
    }
}

#[test]
fn hwpx_schema_rejects_broken_mimetype_variants() {
    let valid = serialize_hwpx(&Document::new_blank()).expect("hwpx");

    // 1. Not a ZIP archive at all
    let bad_zip = validate_hwpx_schema(b"not a zip archive");
    assert!(!bad_zip.is_valid());
    assert!(bad_zip.has_code(SchemaViolationCode::InvalidZip));

    // 2. Missing mimetype
    let no_mime = rewrite_zip_entries(&valid, |entries| {
        entries.retain(|(n, _, _)| n != "mimetype");
    });
    let r = validate_hwpx_schema(&no_mime);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MissingMimetype));

    // 3. Compressed mimetype
    let compressed_mime = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries.iter_mut().find(|(n, _, _)| n == "mimetype") {
            e.1 = CompressionMethod::Deflated;
        }
    });
    let r = validate_hwpx_schema(&compressed_mime);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MimetypeCompressed));

    // 4. Mimetype not first entry
    let reordered_mime = rewrite_zip_entries(&valid, |entries| {
        if entries.len() >= 2 {
            entries.swap(0, 1);
        }
    });
    let r = validate_hwpx_schema(&reordered_mime);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MimetypeNotFirst));

    // 5. Wrong mimetype string (trailing newline / wrong value)
    let wrong_mime = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries.iter_mut().find(|(n, _, _)| n == "mimetype") {
            e.2 = b"application/hwp+zip\n".to_vec();
        }
    });
    let r = validate_hwpx_schema(&wrong_mime);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MimetypeContentMismatch));
}

#[test]
fn hwpx_schema_detects_container_and_opf_integrity_errors() {
    let valid = serialize_hwpx(&Document::new_blank()).expect("hwpx");

    // Missing META-INF/container.xml
    let no_container = rewrite_zip_entries(&valid, |entries| {
        entries.retain(|(n, _, _)| n != "META-INF/container.xml");
    });
    let r = validate_hwpx_schema(&no_container);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MissingContainerXml));

    // Dangling OPF spine idref
    let bad_spine = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/content.hpf")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s.replace(
                "</opf:spine>",
                "    <opf:itemref idref=\"nonexistent_section\" linear=\"yes\"/>\n  </opf:spine>",
            );
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_spine);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::SpineDanglingIdRef));

    // Manifest pointing to missing ZIP entry
    let bad_href = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/content.hpf")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s.replace(
                "</opf:manifest>",
                "    <opf:item id=\"ghost\" href=\"BinData/GHOST.png\" media-type=\"image/png\"/>\n  </opf:manifest>",
            );
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_href);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::ManifestMissingHrefTarget));
}

#[test]
fn hwpx_schema_detects_dangling_idrefs_and_misplaced_sec_pr() {
    let valid = serialize_hwpx(&build_rich_document()).expect("hwpx");

    // 1. Dangling charPrIDRef in section0.xml
    let bad_char_pr = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/section0.xml")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s.replacen("charPrIDRef=\"0\"", "charPrIDRef=\"999\"", 1);
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_char_pr);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::DanglingCharPrIdRef));

    // 2. Dangling paraPrIDRef and borderFillIDRef in section0.xml
    let bad_para_bf = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/section0.xml")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s
                .replacen("paraPrIDRef=\"0\"", "paraPrIDRef=\"888\"", 1)
                .replacen("borderFillIDRef=\"1\"", "borderFillIDRef=\"777\"", 1);
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_para_bf);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::DanglingParaPrIdRef));
    assert!(r.has_code(SchemaViolationCode::DanglingBorderFillIdRef));

    // 3. Dangling fontRef in header.xml
    let bad_font_ref = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/header.xml")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s.replacen("hangul=\"0\"", "hangul=\"42\"", 1);
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_font_ref);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::DanglingFontRef));

    // 4. Dangling binaryItemIDRef in section0.xml
    let bad_bin_ref = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/section0.xml")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s.replacen("BIN0001", "BIN9999", 1);
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_bin_ref);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::DanglingBinaryItemIdRef));

    // 5. Missing required header.xml namespace
    let bad_ns = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/header.xml")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            let mutated = s.replace(
                "xmlns:hh=\"http://www.hancom.co.kr/hwpml/2011/head\"",
                "xmlns:hh=\"http://example.invalid/wrong\"",
            );
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&bad_ns);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MissingRequiredNamespace));

    // 6. Misplaced <hp:secPr> (placed in 2nd paragraph instead of 1st paragraph's 1st run)
    let misplaced_secpr = rewrite_zip_entries(&valid, |entries| {
        if let Some(e) = entries
            .iter_mut()
            .find(|(n, _, _)| n == "Contents/section0.xml")
        {
            let s = String::from_utf8(e.2.clone()).expect("utf8");
            // Prepend an empty paragraph before the paragraph that contains <hp:secPr>
            let mutated = s.replacen(
                "<hp:p ",
                "<hp:p id=\"999\" paraPrIDRef=\"0\" styleIDRef=\"0\"><hp:run charPrIDRef=\"0\"><hp:t>before</hp:t></hp:run></hp:p>\n<hp:p ",
                1,
            );
            e.2 = mutated.into_bytes();
        }
    });
    let r = validate_hwpx_schema(&misplaced_secpr);
    assert!(!r.is_valid());
    assert!(r.has_code(SchemaViolationCode::MisplacedSecPr));
}

// ── 2. Deterministic Canonicalizer Tests ────────────────────────────────────

#[test]
fn canonicalizer_converges_semantically_identical_documents_to_identical_hashes_and_archives() {
    let png_a = tiny_png_bytes();
    let mut png_b = tiny_png_bytes();
    png_b.push(0x00); // distinct deterministic payload

    // Document A: unused styles, duplicate CharShapes/ParaShapes, split runs, timestamps, line_segs,
    // BinData in order (A, B, duplicate A, unused), Hwp5 format, random paragraph IDs.
    let mut doc_a = Document::new_blank();
    doc_a.format = DocumentFormat::Hwp5;
    doc_a.version = DocumentVersion {
        major: 5,
        minor: 0,
        build: 5,
        revision: 0,
    };
    doc_a.summary.title = "Canonical Convergence".to_string();
    doc_a.summary.created = "2025-01-01T00:00:00Z".to_string();
    doc_a.summary.modified = "2026-12-21T10:00:00Z".to_string();
    doc_a
        .unsupported_elements
        .push("ephemeral-note".to_string());

    // Push unused + duplicate CharShapes in order [unused, bold, italic, bold_dup]
    let _unused_cs = doc_a.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(33.0),
        ..CharShape::default()
    });
    let bold_a = doc_a.doc_info.push_char_shape(CharShape {
        bold: true,
        text_color: ColorRef::rgb(10, 20, 30),
        ..CharShape::default()
    });
    let italic_a = doc_a.doc_info.push_char_shape(CharShape {
        italic: true,
        ..CharShape::default()
    });
    let bold_a_dup = doc_a.doc_info.push_char_shape(CharShape {
        bold: true,
        text_color: ColorRef::rgb(10, 20, 30),
        ..CharShape::default()
    });
    // Add an unused StyleDef and unused BorderFill
    doc_a.doc_info.styles.push(StyleDef {
        id: 1,
        name: "UnusedStyle".to_string(),
        english_name: "UnusedStyle".to_string(),
        para_shape_id: 0,
        char_shape_id: _unused_cs,
    });
    doc_a
        .doc_info
        .border_fills
        .push(BorderFill::solid_box(9, Some(ColorRef::rgb(1, 2, 3))));

    doc_a.doc_info.bin_data = vec![
        BinDataItem {
            id: 1,
            name: "first.png".to_string(),
            ext: "png".to_string(),
            data: png_a.clone(),
        },
        BinDataItem {
            id: 2,
            name: "second.png".to_string(),
            ext: "png".to_string(),
            data: png_b.clone(),
        },
        BinDataItem {
            id: 3,
            name: "dup_first.png".to_string(),
            ext: "png".to_string(),
            data: png_a.clone(),
        },
        BinDataItem {
            id: 4,
            name: "unused.png".to_string(),
            ext: "png".to_string(),
            data: vec![9, 8, 7],
        },
    ];

    doc_a.sections[0].paragraphs = vec![
        Paragraph {
            id: 4242,
            runs: vec![
                Run::text(bold_a, "Hello "),
                Run::text(bold_a_dup, "World"),
                Run::text(0, ""), // empty no-control run
                Run::text(italic_a, "!"),
            ],
            line_segs: vec![LineSeg::default()],
            ..Paragraph::default()
        },
        Paragraph {
            id: 9999,
            runs: vec![
                Run::control(
                    0,
                    InlineControl::Picture(PictureObject {
                        bin_item_id: 3, // points to duplicate of png_a
                        width: HwpUnit::from_mm(10.0),
                        height: HwpUnit::from_mm(10.0),
                        treat_as_char: true,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        alt_text: "imgA".to_string(),
                    }),
                ),
                Run::control(
                    0,
                    InlineControl::Picture(PictureObject {
                        bin_item_id: 2, // points to png_b
                        width: HwpUnit::from_mm(12.0),
                        height: HwpUnit::from_mm(12.0),
                        treat_as_char: true,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        alt_text: "imgB".to_string(),
                    }),
                ),
            ],
            ..Paragraph::default()
        },
    ];

    // Document B: semantically IDENTICAL, but reversed CharShape registration order
    // ([italic, bold]), reversed BinData order ([B, A]), merged runs, Hwpx format, different timestamps!
    let mut doc_b = Document::new_blank();
    doc_b.format = DocumentFormat::Hwpx;
    doc_b.version = DocumentVersion {
        major: 5,
        minor: 1,
        build: 0,
        revision: 9,
    };
    doc_b.summary.title = "Canonical Convergence".to_string();
    doc_b.summary.created = "2026-06-15T12:34:56Z".to_string();
    doc_b.summary.modified = "2026-06-16T01:02:03Z".to_string();

    let italic_b = doc_b.doc_info.push_char_shape(CharShape {
        italic: true,
        ..CharShape::default()
    });
    let bold_b = doc_b.doc_info.push_char_shape(CharShape {
        bold: true,
        text_color: ColorRef::rgb(10, 20, 30),
        ..CharShape::default()
    });

    doc_b.doc_info.bin_data = vec![
        BinDataItem {
            id: 1,
            name: "other_b.png".to_string(),
            ext: "png".to_string(),
            data: png_b,
        },
        BinDataItem {
            id: 2,
            name: "other_a.png".to_string(),
            ext: "png".to_string(),
            data: png_a,
        },
    ];

    doc_b.sections[0].paragraphs = vec![
        Paragraph {
            id: 1,
            runs: vec![Run::text(bold_b, "Hello World"), Run::text(italic_b, "!")],
            ..Paragraph::default()
        },
        Paragraph {
            id: 2,
            runs: vec![
                Run::control(
                    0,
                    InlineControl::Picture(PictureObject {
                        bin_item_id: 2, // png_a
                        width: HwpUnit::from_mm(10.0),
                        height: HwpUnit::from_mm(10.0),
                        treat_as_char: true,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        alt_text: "imgA".to_string(),
                    }),
                ),
                Run::control(
                    0,
                    InlineControl::Picture(PictureObject {
                        bin_item_id: 1, // png_b
                        width: HwpUnit::from_mm(12.0),
                        height: HwpUnit::from_mm(12.0),
                        treat_as_char: true,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        alt_text: "imgB".to_string(),
                    }),
                ),
            ],
            ..Paragraph::default()
        },
    ];

    // Pre-canonical hashes must differ
    assert_ne!(document_state_sha256(&doc_a), document_state_sha256(&doc_b));

    // Canonical hashes MUST converge identically!
    let hash_a = canonical_document_hash(&doc_a);
    let hash_b = canonical_document_hash(&doc_b);
    assert_eq!(hash_a, hash_b);
    assert_eq!(
        canonical_document_hash_hex(&doc_a),
        canonical_document_hash_hex(&doc_b)
    );

    // Canonical HWPX archives MUST be byte-for-byte identical and KS X 6101 valid!
    let (hwpx_a, rep_a) =
        canonicalize_to_hwpx_with_options(&doc_a, &CanonicalizeOptions::default()).expect("hwpx_a");
    let (hwpx_b, rep_b) =
        canonicalize_to_hwpx_with_options(&doc_b, &CanonicalizeOptions::default()).expect("hwpx_b");
    assert_eq!(hwpx_a, hwpx_b);
    assert_eq!(rep_a.canonical_sha256, rep_b.canonical_sha256);
    assert_eq!(rep_a.bin_data_after, 2);
    assert!(rep_a.compaction.total_removed() > 0);
    assert!(rep_a.merged_runs >= 1);
    assert!(rep_a.stripped_line_segs >= 1);

    let schema = validate_hwpx_schema(&hwpx_a);
    assert!(
        schema.is_valid(),
        "canonical HWPX must pass KS X 6101 schema validation: {:?}",
        schema.issues
    );

    // Canonical HWP5 archives MUST also be byte-for-byte identical!
    let hwp5_a = canonicalize_to_hwp5(&doc_a).expect("hwp5_a");
    let hwp5_b = canonicalize_to_hwp5(&doc_b).expect("hwp5_b");
    assert_eq!(hwp5_a, hwp5_b);

    // Lossless caret/timestamp stripping
    let mut lossless = DocumentLossless::from_document(doc_a);
    lossless.doc_properties.caret_list_id = 7;
    lossless.doc_properties.caret_para_id = 12;
    lossless.doc_properties.caret_char_pos = 5;
    lossless.summary_info.last_saved_by = "ephemeral-user".to_string();
    let (canon_l, _) = canonicalize_lossless(&lossless, &CanonicalizeOptions::default());
    assert_eq!(canon_l.doc_properties.caret_list_id, 0);
    assert_eq!(canon_l.doc_properties.caret_para_id, 0);
    assert_eq!(canon_l.doc_properties.caret_char_pos, 0);
    assert!(canon_l.summary_info.last_saved_by.is_empty());
}

// ── 3. Reversible Structural Delta Patch (`H2DP`) Tests ─────────────────────

#[test]
fn delta_patch_forward_reverse_codecs_and_precondition_rejection() {
    let old = build_rich_document();

    // Identity patch
    let id_patch = compute_delta_patch(&old, &old);
    assert!(id_patch.is_empty());
    assert_eq!(id_patch.pre_state_sha256, id_patch.post_state_sha256);
    let same = apply_delta_patch(&old, &id_patch).expect("apply identity");
    assert!(documents_exact_equal(&old, &same));

    // Construct a comprehensive edited version `new`
    let mut new = old.clone();
    new.summary.title = "Wave 16 Office Pro Verification (Rev 2)".to_string();
    new.doc_info.fonts.push(FontFace::new(2, "맑은 고딕"));
    let highlight_cs = new.doc_info.push_char_shape(CharShape {
        bold: true,
        shade_color: Some(ColorRef::rgb(255, 255, 160)),
        ..CharShape::default()
    });

    // In-place text edit inside paragraph 0 (triggers granular PatchRunText)
    new.sections[0].paragraphs[0].runs[0].text =
        "KS X 6101 표준 문서 검증 보고서 (개정판)".to_string();

    // Table cell edit inside paragraph 2 (triggers granular PatchTable)
    if let Some(InlineControl::Table(tbl)) = &mut new.sections[0].paragraphs[2].runs[0].control
        && let Some(cell) = tbl.cell_mut(2, 1)
    {
        cell.paragraphs = vec![Paragraph::from_text("가역성 및 SHA-256 검증 완료")];
    }

    // Insert a new paragraph + add a second section
    new.sections[0].paragraphs.push(Paragraph::styled_text(
        0,
        highlight_cs,
        "추가된 결론 문단입니다.",
    ));
    let mut sec2 = Section::new(1);
    sec2.paragraphs.push(Paragraph::from_text("부록 섹션 본문"));
    new.sections.push(sec2);

    // Compute forward patch
    let patch = compute_delta_patch(&old, &new);
    assert!(!patch.is_empty());
    assert_eq!(patch.pre_state_sha256, document_state_sha256(&old));
    assert_eq!(patch.post_state_sha256, document_state_sha256(&new));

    // Verify granular ops were emitted (PatchRunText & PatchTable)
    let has_run_text_patch = patch.ops.iter().any(|op| {
        matches!(
            op,
            DeltaOp::ModifyParagraph { ops, .. }
                if ops.iter().any(|p| matches!(p, ParaDeltaOp::PatchRunText { .. }))
        )
    });
    let has_table_patch = patch.ops.iter().any(|op| {
        matches!(
            op,
            DeltaOp::ModifyParagraph { ops, .. }
                if ops.iter().any(|p| matches!(p, ParaDeltaOp::PatchTable { .. }))
        )
    });
    assert!(has_run_text_patch, "expected granular PatchRunText op");
    assert!(has_table_patch, "expected granular PatchTable op");

    // Forward apply: apply(old, p) == new
    let applied = apply_delta_patch(&old, &patch).expect("apply forward");
    assert!(documents_exact_equal(&applied, &new));
    assert_eq!(document_state_sha256(&applied), patch.post_state_sha256);

    // Reverse apply: apply(new, invert(p)) == old
    let inv = invert_delta_patch(&patch);
    assert_eq!(inv.pre_state_sha256, patch.post_state_sha256);
    assert_eq!(inv.post_state_sha256, patch.pre_state_sha256);
    let restored = apply_delta_patch(&new, &inv).expect("apply inverse");
    assert!(documents_exact_equal(&restored, &old));
    assert_eq!(document_state_sha256(&restored), patch.pre_state_sha256);

    // Binary codec (`H2DP` compressed + uncompressed) + header inspection + CRC check
    for compress in [true, false] {
        let bin = encode_delta_patch_binary_with_options(&patch, &DeltaPatchOptions { compress })
            .expect("encode binary");
        assert_eq!(&bin[0..4], &H2DP_MAGIC);
        let hdr = inspect_delta_patch_binary(&bin).expect("inspect header");
        assert_eq!(hdr.is_compressed(), compress);
        assert_eq!(hdr.pre_state_sha256, patch.pre_state_sha256);
        assert_eq!(hdr.post_state_sha256, patch.post_state_sha256);

        let decoded = decode_delta_patch_binary(&bin).expect("decode binary");
        let applied_from_bin = apply_delta_patch(&old, &decoded).expect("apply decoded bin");
        assert!(documents_exact_equal(&applied_from_bin, &new));

        // Corrupt 1 byte in payload -> CRC32 must reject
        let mut corrupted = bin.clone();
        corrupted[12] ^= 0xFF;
        assert!(decode_delta_patch_binary(&corrupted).is_err());
    }

    // JSON codec roundtrip
    let json = encode_delta_patch_json(&patch).expect("encode json");
    assert!(json.contains(&patch.pre_state_hex()));
    assert!(json.contains(&patch.post_state_hex()));
    let from_json = decode_delta_patch_json(&json).expect("decode json");
    let applied_from_json = apply_delta_patch(&old, &from_json).expect("apply decoded json");
    assert!(documents_exact_equal(&applied_from_json, &new));

    // Wrong pre-state precondition MUST be rejected without mutating target!
    let mut wrong_doc = old.clone();
    wrong_doc.sections[0].paragraphs[0].runs[0].text.push('!');
    let wrong_before = document_state_sha256(&wrong_doc);
    let err = apply_delta_patch_in_place(&mut wrong_doc, &patch)
        .expect_err("wrong precondition must fail");
    assert!(
        err.to_string().contains("pre-state SHA-256"),
        "unexpected error message: {err}"
    );
    assert_eq!(
        document_state_sha256(&wrong_doc),
        wrong_before,
        "failed apply_in_place must never partially mutate target"
    );

    // Tampered post-state hash MUST fail atomically!
    let mut bad_post = patch.clone();
    bad_post.post_state_sha256[0] ^= 0xAA;
    let mut target = old.clone();
    let target_before = document_state_sha256(&target);
    assert!(apply_delta_patch_in_place(&mut target, &bad_post).is_err());
    assert_eq!(document_state_sha256(&target), target_before);
}

// ── 4. Cross-Format Equivalence & Fidelity Verifier Tests ───────────────────

#[test]
fn roundtrip_verifier_scores_identical_and_degraded_documents() {
    let reference = build_rich_document();

    // Identical comparison scores 100%
    let exact = compare_documents(&reference, &reference);
    assert!((exact.overall_score - 1.0).abs() < 1e-9);
    assert!((exact.overall_score_percent - 100.0).abs() < 1e-9);
    assert!(exact.exact_canonical_match);
    assert!(exact.passed(0.99));
    assert!(exact.tables.applicable);
    assert!(exact.footnotes.applicable);
    assert!(exact.hyperlinks.applicable);
    assert!(exact.images.applicable);
    assert!(exact.styles.applicable);

    // Degraded candidate missing table, image, footnote, hyperlink, and with altered text
    let mut degraded = Document::new_blank();
    degraded.sections[0].paragraphs = vec![Paragraph::from_text("완전히 다른 텍스트")];
    let diff = compare_documents(&reference, &degraded);
    assert!(!diff.exact_canonical_match);
    assert!(diff.overall_score < 0.35);
    assert_eq!(diff.tables.score, 0.0);
    assert_eq!(diff.footnotes.score, 0.0);
    assert_eq!(diff.hyperlinks.score, 0.0);
    assert_eq!(diff.images.score, 0.0);
    assert!(diff.text.score < 0.3);
}

#[test]
fn roundtrip_verifier_all_six_formats_matrix_and_cross_format_chain() {
    let rich = build_rich_document();

    // Full 6-format matrix: HWP5, HWPX, HML, DOCX, ODT, RTF
    let matrix = verify_all_formats_matrix(&rich);
    assert!(
        matrix.all_succeeded,
        "all 6 formats should encode+decode cleanly: {:?}",
        matrix
            .results
            .iter()
            .filter_map(|r| r.error.as_ref().map(|e| (r.format, e)))
            .collect::<Vec<_>>()
    );
    assert_eq!(matrix.results.len(), 6);

    // HWPX roundtrip must also pass KS X 6101 schema validation
    let hwpx_res = matrix
        .result_for(RoundtripFormat::Hwpx)
        .expect("hwpx result");
    assert_eq!(hwpx_res.hwpx_schema_valid, Some(true));
    let hwpx_eq = hwpx_res.equivalence.as_ref().expect("hwpx eq");
    assert!(
        hwpx_eq.overall_score >= 0.90,
        "HWPX fidelity too low: {hwpx_eq:#?}"
    );

    // HWP5 and HML native roundtrips should preserve core content at high fidelity
    let hwp5_eq = matrix
        .result_for(RoundtripFormat::Hwp5)
        .and_then(|r| r.equivalence.as_ref())
        .expect("hwp5 eq");
    assert!(
        hwp5_eq.overall_score >= 0.85,
        "HWP5 fidelity too low: {hwp5_eq:#?}"
    );

    let hml_eq = matrix
        .result_for(RoundtripFormat::Hml)
        .and_then(|r| r.equivalence.as_ref())
        .expect("hml eq");
    assert!(
        hml_eq.overall_score >= 0.85,
        "HML fidelity too low: {hml_eq:#?}"
    );

    // Cross-office formats (DOCX, ODT, RTF) should preserve text, tables, footnotes, hyperlinks, images
    for fmt in [
        RoundtripFormat::Docx,
        RoundtripFormat::Odt,
        RoundtripFormat::Rtf,
    ] {
        let eq = matrix
            .result_for(fmt)
            .and_then(|r| r.equivalence.as_ref())
            .expect("interop eq");
        assert!(
            eq.text.score >= 0.80,
            "{} text score too low: {:.2} ({:?})",
            fmt.label(),
            eq.text.score,
            eq.text.notes
        );
        assert!(
            eq.tables.score >= 0.70,
            "{} table score too low: {:.2} ({:?})",
            fmt.label(),
            eq.tables.score,
            eq.tables.notes
        );
        assert!(
            eq.overall_score >= 0.75,
            "{} overall score too low: {eq:#?}",
            fmt.label()
        );
    }

    // Multi-hop chain: HWP5 -> HWPX -> HML -> DOCX -> ODT -> RTF -> HWPX
    let chain = verify_cross_format_chain(
        &rich,
        &[
            RoundtripFormat::Hwp5,
            RoundtripFormat::Hwpx,
            RoundtripFormat::Hml,
            RoundtripFormat::Docx,
            RoundtripFormat::Odt,
            RoundtripFormat::Rtf,
            RoundtripFormat::Hwpx,
        ],
    );
    assert!(chain.error.is_none(), "chain failed: {:?}", chain.error);
    assert_eq!(chain.steps.len(), 7);
    let final_eq = chain.final_equivalence.expect("final equivalence");
    assert!(
        final_eq.text.score >= 0.75,
        "7-hop chain lost too much text: {final_eq:#?}"
    );
    assert!(
        final_eq.tables.score >= 0.65,
        "7-hop chain lost too much table structure: {final_eq:#?}"
    );
}

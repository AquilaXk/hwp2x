//! Comprehensive unit tests for Structural (`STR-xxx`), Public-Official (`GOV-xxx`),
//! and Accessibility (`A11Y-xxx` + WCAG 2.1 luminance contrast math) validation suites.

use super::*;
use crate::model::{
    BinDataItem, BinDataType, BorderFill, CharShape, ChartKind, ChartObject, ChartSeries, Document,
    DocumentLossless, EmfObject, EquationObject, FieldControl, FieldKind, FileHeader, FontFace,
    HeadingKind, InlineControl, ParaShape, Paragraph, ParagraphExt, PictureObject, RichBinDataItem,
    RichInlineControl, Run, Section, ShapeKind, ShapeObject, Table, TextBoxObject, TextWrapMode,
    TrackChange, TrackChangeKind,
};
use crate::units::{ColorRef, HwpUnit, Margins};

fn make_clean_doc() -> Document {
    let mut doc = Document::sample_demo();
    doc.summary.keywords = "lang=ko".to_string();
    doc
}

// ============================================================================
// Structural Suite Tests (`STR-xxx`)
// ============================================================================

#[test]
fn structural_clean_sample_demo_passes_with_zero_errors() {
    let doc = make_clean_doc();
    let report = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(
        report.valid,
        "Expected sample_demo to be structurally valid, got: {:?}",
        report.findings
    );
    assert_eq!(report.error_count, 0);
}

#[test]
fn structural_detects_all_dangling_references() {
    let mut doc = Document::new_blank();
    // Dangling font_id in CharShape
    doc.doc_info.char_shapes.push(CharShape {
        id: 1,
        font_ids: [99, 0, 0, 0, 0, 0, 0],
        border_fill_id: Some(77),
        ..CharShape::default()
    });
    // Dangling border_fill_id & tab_def_id in ParaShape
    doc.doc_info.para_shapes.push(ParaShape {
        id: 1,
        border_fill_id: 88,
        tab_def_id: 66,
        ..ParaShape::default()
    });

    // Dangling para_shape_id, style_id, char_shape_id, bin_data_id, textbox border_fill_id
    let mut bad_para = Paragraph {
        para_shape_id: 42,
        style_id: 55,
        ..Paragraph::default()
    };
    bad_para.runs.push(Run::text(33, "dangling char shape"));
    bad_para.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 404,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(15.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "img".to_string(),
        }),
    ));
    bad_para.runs.push(Run::control(
        0,
        InlineControl::Emf(EmfObject {
            bin_item_id: 405,
            width: HwpUnit::from_mm(10.0),
            height: HwpUnit::from_mm(10.0),
        }),
    ));
    bad_para.runs.push(Run::control(
        0,
        InlineControl::TextBox(Box::new(TextBoxObject {
            width: HwpUnit::from_mm(30.0),
            height: HwpUnit::from_mm(20.0),
            border_fill_id: 999,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: vec![Paragraph::from_text("box")],
        })),
    ));
    doc.sections[0].paragraphs.push(bad_para);

    let report = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(!report.valid);
    assert!(report.has_rule("STR-001"), "dangling char_shape_id");
    assert!(report.has_rule("STR-002"), "dangling para_shape_id");
    assert!(report.has_rule("STR-003"), "dangling style_id");
    assert!(report.has_rule("STR-004"), "dangling border_fill_id");
    assert!(report.has_rule("STR-006"), "dangling font_id");
    assert!(report.has_rule("STR-007"), "dangling tab_def_id");
    assert!(
        report.has_rule("BINDATA-001"),
        "dangling picture bin_data_id"
    );
    assert!(report.has_rule("BINDATA-002"), "dangling emf bin_data_id");
    assert!(
        report.findings.iter().all(|f| f.suggestion.is_some()),
        "all structural errors should include actionable suggestions"
    );
}

#[test]
fn structural_detects_table_occupancy_overlaps_and_span_oob() {
    let mut doc = Document::new_blank();
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(100.0));
    // Force overlap: cell (0,0) spans 2 columns, colliding with cell (0,1) at (0,1)
    tbl.rows[0].cells[0].col_span = 2;
    // Force row_span out-of-bounds on cell (1,0)
    tbl.rows[1].cells[0].row_span = 3;
    // Force col_span out-of-bounds on cell (1,1)
    tbl.rows[1].cells[1].col_span = 4;

    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    let report = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(!report.valid);
    assert!(
        report.has_rule("STR-013"),
        "expected table occupancy overlap"
    );
    assert!(report.has_rule("TABLE-002"), "expected col_span OOB");
    assert!(report.has_rule("TABLE-003"), "expected row_span OOB");
}

#[test]
fn structural_detects_invalid_page_margins_and_column_widths() {
    let mut doc = Document::new_blank();
    // Section 0: left + right >= page_width
    doc.sections[0].page_def.margins = Margins {
        left: HwpUnit::from_mm(120.0),
        right: HwpUnit::from_mm(100.0),
        top: HwpUnit::from_mm(20.0),
        bottom: HwpUnit::from_mm(20.0),
    };
    // Section 1: zero page width + zero columns + empty paragraphs
    let mut sec1 = Section::new(1);
    sec1.page_def.width = HwpUnit::ZERO;
    sec1.column_def.count = 0;
    doc.sections.push(sec1);

    // Section 2: multi-column gap exceeds content width
    let mut sec2 = Section::new(2);
    sec2.paragraphs.push(Paragraph::from_text("cols"));
    sec2.column_def.count = 4;
    sec2.column_def.gap = HwpUnit::from_mm(80.0);
    doc.sections.push(sec2);

    let report = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(!report.valid);
    assert!(report.has_rule("STR-021"), "empty section");
    assert!(report.has_rule("STR-022"), "zero page width");
    assert!(report.has_rule("STR-023"), "margin sum >= page width");
    assert!(report.has_rule("STR-024"), "invalid column gap/count");
}

#[test]
fn structural_detects_unsafe_hyperlinks_malformed_equations_and_duplicate_bookmarks() {
    let mut doc = Document::new_blank();
    let mut p = Paragraph::default();
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "xss".to_string(),
            command: "javascript:alert(1)".to_string(),
            instruction: String::new(),
            text: "Click".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "datauri".to_string(),
            command: "data:text/html,<script>alert(1)</script>".to_string(),
            instruction: String::new(),
            text: "Payload".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Equation(EquationObject::new("{a + b over {c")),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Equation(EquationObject::new("x over")),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Bookmark,
            name: "sec_intro".to_string(),
            command: String::new(),
            instruction: String::new(),
            text: String::new(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Bookmark,
            name: "sec_intro".to_string(),
            command: String::new(),
            instruction: String::new(),
            text: String::new(),
        }),
    ));
    doc.sections[0].paragraphs.push(p);

    let report = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(!report.valid);
    assert_eq!(report.findings_by_rule("STR-030").len(), 2);
    assert_eq!(report.findings_by_rule("STR-031").len(), 2);
    assert_eq!(report.findings_by_rule("STR-032").len(), 1);
}

// ============================================================================
// Public-Official Suite Tests (`GOV-xxx`)
// ============================================================================

#[test]
fn gov_profile_flags_non_a4_margins_fonts_placeholders_orphans_stubs_and_external_bindata() {
    let mut doc = Document::new_blank();
    // Missing title & author -> GOV-005
    // Non-A4 paper & tight margin -> GOV-001
    doc.sections[0].page_def.width = HwpUnit::from_mm(215.9); // US Letter
    doc.sections[0].page_def.height = HwpUnit::from_mm(279.4);
    doc.sections[0].page_def.margins.left = HwpUnit::from_mm(5.0);

    // Unapproved fonts & font sprawl -> FONT-001 & GOV-002
    doc.doc_info.fonts.push(FontFace::new(2, "Comic Sans MS"));
    doc.doc_info.fonts.push(FontFace::new(3, "Papyrus"));
    let cs_f1 = doc.doc_info.push_char_shape(CharShape {
        font_ids: [1; 7],
        ..CharShape::default()
    });
    let cs_f2 = doc.doc_info.push_char_shape(CharShape {
        font_ids: [2; 7],
        ..CharShape::default()
    });
    let cs_f3 = doc.doc_info.push_char_shape(CharShape {
        font_ids: [3; 7],
        ..CharShape::default()
    });
    // Hidden white-on-white text -> GOV-004
    let cs_hidden = doc.doc_info.push_char_shape(CharShape {
        text_color: ColorRef::WHITE,
        ..CharShape::default()
    });
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });

    // External/empty BinData -> GOV-008
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "https://example.com/logo.png".to_string(),
        ext: "png".to_string(),
        data: Vec::new(),
    });

    doc.sections[0].paragraphs.clear();
    let mut p_fonts = Paragraph::default();
    p_fonts.runs.push(Run::text(0, "가"));
    p_fonts.runs.push(Run::text(cs_f1, "나"));
    p_fonts.runs.push(Run::text(cs_f2, "다"));
    p_fonts.runs.push(Run::text(cs_f3, "라"));
    p_fonts.runs.push(Run::text(cs_hidden, "비밀 숨김 텍스트"));
    // Unresolved ClickHere placeholder -> GOV-003
    p_fonts.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::ClickHere,
            name: "결재자".to_string(),
            command: "clickhere".to_string(),
            instruction: "여기를 눌러 결재자를 입력하세요".to_string(),
            text: "여기를 눌러 결재자를 입력하세요".to_string(),
        }),
    ));
    doc.sections[0].paragraphs.push(p_fonts);

    // Empty stub table -> GOV-006
    let stub = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    doc.sections[0].paragraphs.push(Paragraph::with_table(stub));

    // Orphan heading at end of section -> GOV-007
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "끝에 혼자 있는 제목"));

    let report = validate_document(&doc, &ValidationProfile::public_official());
    assert!(!report.valid);
    assert!(report.has_rule("GOV-001"), "A4 & safe margins");
    assert!(report.has_rule("GOV-002"), "font sprawl");
    assert!(report.has_rule("GOV-003"), "unresolved ClickHere");
    assert!(report.has_rule("GOV-004"), "hidden white-on-white text");
    assert!(report.has_rule("GOV-005"), "missing title/author");
    assert!(report.has_rule("GOV-006"), "empty stub table");
    assert!(report.has_rule("GOV-007"), "orphan heading");
    assert!(report.has_rule("GOV-008"), "external BinData");
}

#[test]
fn gov_lossless_profile_detects_track_changes_hidden_comments_links_and_drm() {
    let mut lossless = DocumentLossless::from_document(make_clean_doc());
    lossless
        .file_header
        .set_flag(FileHeader::FLAG_TRACK_CHANGES, true);
    lossless.file_header.set_flag(FileHeader::FLAG_DRM, true);
    lossless
        .file_header
        .set_flag(FileHeader::FLAG_DISTRIBUTION, true);
    lossless.doc_info_ext.track_changes.push(TrackChange {
        id: 1,
        kind: TrackChangeKind::Insert,
        date: "2026-12-21".to_string(),
        author_id: 0,
        hide: false,
        char_shape_id: None,
        para_shape_id: None,
        raw_data: None,
    });
    lossless.doc_info_ext.rich_bin_data.push(RichBinDataItem {
        id: 1,
        data_type: BinDataType::Link,
        abs_path: Some("C:\\shared\\external.png".to_string()),
        ..RichBinDataItem::default()
    });
    let mut pext = ParagraphExt::default();
    pext.rich_controls
        .push(RichInlineControl::HiddenComment(Box::new(
            crate::model::HiddenComment {
                paragraphs: vec![Paragraph::from_text("internal note")],
                raw_data: None,
            },
        )));
    lossless.paragraph_exts.insert((0, 0), pext);

    let report = validate_document_lossless(&lossless, &ValidationProfile::public_official());
    assert!(!report.valid);
    assert!(report.has_rule("GOV-004"), "track changes & hidden comment");
    assert!(report.has_rule("GOV-008"), "linked RichBinDataItem");
    assert!(report.has_rule("GOV-009"), "DRM & distribution flags");
}

// ============================================================================
// Accessibility Suite Tests (`A11Y-xxx` & WCAG 2.1 Contrast Math)
// ============================================================================

#[test]
fn wcag_21_luminance_and_contrast_math_matches_w3c_reference_values() {
    // Black vs White = 21.0:1
    assert!((relative_luminance(ColorRef::BLACK) - 0.0).abs() < 1e-9);
    assert!((relative_luminance(ColorRef::WHITE) - 1.0).abs() < 1e-9);
    assert!((contrast_ratio(ColorRef::BLACK, ColorRef::WHITE) - 21.0).abs() < 1e-6);
    assert!((contrast_ratio(ColorRef::WHITE, ColorRef::BLACK) - 21.0).abs() < 1e-6);

    // Identical colors = 1.0:1
    let blue = ColorRef::rgb(22, 48, 92);
    assert!((contrast_ratio(blue, blue) - 1.0).abs() < 1e-9);

    // W3C boundary gray on white:
    // #767676 (118,118,118) on white => ~4.54:1 (PASSES WCAG AA 4.5:1)
    // #777777 (119,119,119) on white => ~4.48:1 (FAILS WCAG AA 4.5:1)
    let pass_gray = contrast_ratio(ColorRef::rgb(0x76, 0x76, 0x76), ColorRef::WHITE);
    let fail_gray = contrast_ratio(ColorRef::rgb(0x77, 0x77, 0x77), ColorRef::WHITE);
    assert!(
        pass_gray >= 4.5,
        "expected #767676 on white >= 4.5, got {pass_gray}"
    );
    assert!(
        fail_gray < 4.5,
        "expected #777777 on white < 4.5, got {fail_gray}"
    );

    // Large text thresholds: >= 18pt regular OR >= 14pt bold => 3.0:1
    assert!(!is_wcag_aa_large_text(14.0, false));
    assert!(is_wcag_aa_large_text(14.0, true));
    assert!(is_wcag_aa_large_text(18.0, false));
    assert_eq!(wcag_aa_min_contrast(12.0, false), 4.5);
    assert_eq!(wcag_aa_min_contrast(14.0, true), 3.0);
    assert_eq!(wcag_aa_min_contrast(18.0, false), 3.0);
}

#[test]
fn a11y_detects_missing_alt_skipped_headings_table_headers_contrast_microfont_title_and_links() {
    let mut doc = Document::new_blank();
    // Missing title -> A11Y-006
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "photo.png".to_string(),
        ext: "png".to_string(),
        data: vec![1, 2, 3, 4],
    });

    // Low-contrast normal text (#999999 on white ~2.85:1 < 4.5:1) -> A11Y-004
    let low_contrast_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(10.0),
        text_color: ColorRef::rgb(0x99, 0x99, 0x99),
        ..CharShape::default()
    });
    // Large bold text (#888888 on white ~3.54:1 >= 3.0:1) -> MUST PASS contrast!
    let large_ok_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(14.0),
        bold: true,
        text_color: ColorRef::rgb(0x88, 0x88, 0x88),
        ..CharShape::default()
    });
    // Micro-font 4.5pt -> A11Y-005
    let micro_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(4.5),
        text_color: ColorRef::BLACK,
        ..CharShape::default()
    });
    // Dark cell background with dark navy text -> A11Y-004 cell contrast check
    let dark_bf_id = doc.doc_info.border_fills.len() as u16;
    doc.doc_info.border_fills.push(BorderFill::solid_box(
        dark_bf_id,
        Some(ColorRef::rgb(20, 20, 40)),
    ));

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    let h3_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 3,
        ..ParaShape::default()
    });

    doc.sections[0].paragraphs.clear();
    // H1 -> H3 skipped H2 -> A11Y-002
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "1장 개요"));
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h3_ps, 0, "세부 항목 (2장 건너뜀)"));

    let mut p = Paragraph::default();
    p.runs.push(Run::text(low_contrast_cs, "저대비 본문"));
    p.runs.push(Run::text(large_ok_cs, "큰 굵은 글씨 통과"));
    p.runs.push(Run::text(micro_cs, "초소형 글꼴"));
    // Missing alt-text on Picture, Chart, Shape -> A11Y-001
    p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(30.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: String::new(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Chart(Box::new(ChartObject {
            title: String::new(),
            kind: ChartKind::Column,
            categories: vec!["Q1".to_string()],
            series: vec![ChartSeries {
                name: "S1".to_string(),
                values: vec![10.0],
                color: None,
            }],
            width: HwpUnit::from_mm(60.0),
            height: HwpUnit::from_mm(40.0),
        })),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Rectangle,
            ..ShapeObject::default()
        })),
    ));
    // Ambiguous link texts: "여기", "click here", raw URL -> A11Y-007
    for (url, label) in [
        ("https://korea.kr", "여기"),
        ("https://example.org", "click here"),
        ("https://mois.go.kr", "https://mois.go.kr"),
    ] {
        p.runs.push(Run::control(
            0,
            InlineControl::Field(FieldControl {
                kind: FieldKind::Hyperlink,
                name: "link".to_string(),
                command: url.to_string(),
                instruction: String::new(),
                text: label.to_string(),
            }),
        ));
    }
    doc.sections[0].paragraphs.push(p);

    // Table with NO marked header cells + dark cell background with black text -> A11Y-003 & A11Y-004
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    for row in &mut tbl.rows {
        for cell in &mut row.cells {
            cell.is_header = false;
        }
    }
    tbl.rows[0].cells[0].border_fill_id = dark_bf_id;
    tbl.rows[0].cells[0].paragraphs = vec![Paragraph::from_text("어두운 배경 위 검은 글자")];
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    let report = validate_document(&doc, &ValidationProfile::accessibility());
    assert!(!report.valid);
    assert_eq!(
        report.findings_by_rule("A11Y-001").len(),
        3,
        "Picture + Chart + Shape"
    );
    assert!(report.has_rule("A11Y-002"), "skipped heading H1->H3");
    assert!(report.has_rule("A11Y-003"), "table missing header cells");
    // Exactly 2 contrast failures: low_contrast_cs on white + black text on dark cell bg (NOT large_ok_cs!)
    assert_eq!(report.findings_by_rule("A11Y-004").len(), 2);
    assert!(report.has_rule("A11Y-005"), "micro-font < 6pt");
    assert!(report.has_rule("A11Y-006"), "missing document title");
    assert_eq!(
        report.findings_by_rule("A11Y-007").len(),
        3,
        "3 ambiguous links"
    );
}

#[test]
fn a11y_clean_accessible_document_passes_with_zero_errors() {
    let mut doc = make_clean_doc();
    // Add an accessible picture with alt_text and a descriptive hyperlink
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "chart.png".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G'],
    });
    let mut p = Paragraph::default();
    p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(50.0),
            height: HwpUnit::from_mm(30.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "2026년 분기별 예산 집행 추이 그래프".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "portal".to_string(),
            command: "https://www.gov.kr".to_string(),
            instruction: String::new(),
            text: "대한민국 정부24 포털 바로가기 안내 페이지".to_string(),
        }),
    ));
    doc.sections[0].paragraphs.push(p);

    let report = validate_document(&doc, &ValidationProfile::accessibility());
    assert!(
        report.valid,
        "Expected accessible document to pass with 0 errors, got: {:?}",
        report.findings
    );
    assert_eq!(report.error_count, 0);
}

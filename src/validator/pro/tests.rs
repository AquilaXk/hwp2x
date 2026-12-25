//! Comprehensive unit tests for `validator::pro`:
//! - `auto_fix`: converts failing documents into `validate_document`-passing documents.
//! - `korean_gov_rules`: A4 & official margins, 8-level `1.→가.→1)→가)→(1)→(가)→①→㉮` hierarchy
//!   (valid chains, illegal jumps, duplicates, out-of-order), Korean official dates, `끝.`, agency/title.
//! - `font_license`: 95+ font catalog classification & `panose_match` open-license replacements.
//! - `link_audit`: hyperlink safety, internal `#bookmark` integrity, ambiguous anchors, domain
//!   classification, PNG/JPEG/BMP/GIF/WebP DPI & asset bloat, and metadata completeness.

use super::*;
use crate::model::{
    BinDataItem, BorderFill, CharShape, Document, FieldControl, FieldKind, FontFace, HeadingKind,
    InlineControl, PageDef, ParaShape, Paragraph, PictureObject, Run, Table, TextBoxObject,
    TextWrapMode,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use crate::validator::{ValidationProfile, validate_document};

// ============================================================================
// Synthetic image header builders for pure-Rust DPI / bloat tests
// ============================================================================

fn make_synthetic_png(width: u32, height: u32, extra_padding: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(33 + extra_padding);
    buf.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    buf.extend_from_slice(&13u32.to_be_bytes());
    buf.extend_from_slice(b"IHDR");
    buf.extend_from_slice(&width.to_be_bytes());
    buf.extend_from_slice(&height.to_be_bytes());
    buf.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth, color type, compression, filter, interlace
    buf.extend_from_slice(&[0, 0, 0, 0]); // dummy CRC
    buf.resize(buf.len() + extra_padding, 0xAA);
    buf
}

fn make_synthetic_jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&[0xFF, 0xD8]); // SOI
    // APP0 dummy segment (len = 4)
    buf.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]);
    // SOF0 segment (len = 11: 2 len + 1 precision + 2 height + 2 width + 1 components + 3 comp info)
    buf.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
    buf.extend_from_slice(&height.to_be_bytes());
    buf.extend_from_slice(&width.to_be_bytes());
    buf.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
    buf.extend_from_slice(&[0xFF, 0xD9]); // EOI
    buf
}

fn make_synthetic_bmp(width: i32, height: i32, total_size: usize) -> Vec<u8> {
    let mut buf = vec![0u8; total_size.max(54)];
    buf[0] = b'B';
    buf[1] = b'M';
    buf[18..22].copy_from_slice(&width.to_le_bytes());
    buf[22..26].copy_from_slice(&height.to_le_bytes());
    buf
}

fn make_synthetic_gif(width: u16, height: u16) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"GIF89a");
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf.extend_from_slice(&[0, 0, 0]);
    buf
}

fn make_hyperlink(uri: &str, text: &str) -> Run {
    Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "link".to_string(),
            command: uri.to_string(),
            instruction: String::new(),
            text: text.to_string(),
        }),
    )
}

fn make_bookmark(name: &str) -> Run {
    Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Bookmark,
            name: name.to_string(),
            command: String::new(),
            instruction: String::new(),
            text: String::new(),
        }),
    )
}

fn make_official_gov_doc(body_lines: &[&str]) -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = "2026년 디지털 행정 혁신 추진 계획".to_string();
    doc.summary.author = "행정안전부".to_string();
    doc.sections[0].page_def = PageDef {
        width: HwpUnit::A4_WIDTH,
        height: HwpUnit::A4_HEIGHT,
        landscape: false,
        margins: Margins {
            top: HwpUnit::from_mm(30.0),
            bottom: HwpUnit::from_mm(15.0),
            left: HwpUnit::from_mm(20.0),
            right: HwpUnit::from_mm(15.0),
        },
        header_margin: HwpUnit::from_mm(15.0),
        footer_margin: HwpUnit::from_mm(15.0),
        gutter: HwpUnit::ZERO,
    };
    doc.sections[0].paragraphs = body_lines
        .iter()
        .map(|l| Paragraph::from_text(*l))
        .collect();
    doc
}

// ============================================================================
// 1. Auto-Fixer Tests (`auto_fix.rs`)
// ============================================================================

#[test]
fn auto_fix_repairs_broken_document_to_pass_structural_and_a11y_validation() {
    let mut doc = Document::new_blank();
    doc.summary.title = "복구 대상 공식 문서".to_string();
    doc.summary.author = "테스트팀".to_string();
    doc.summary.keywords = "lang=ko".to_string();

    // 1. Dangling DocInfo refs & unused duplicate styles
    doc.doc_info.char_shapes.push(CharShape {
        id: 1,
        font_ids: [99, 0, 0, 0, 0, 0, 0],
        border_fill_id: Some(77),
        base_size: HwpUnit::from_pt(0.0), // STR-008 non-positive
        ..CharShape::default()
    });
    // White-on-white hidden CharShape
    let hidden_cs = doc.doc_info.push_char_shape(CharShape {
        text_color: ColorRef::WHITE,
        base_size: HwpUnit::from_pt(10.0),
        ..CharShape::default()
    });
    // Micro-font (< 1pt) CharShape
    let micro_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(0.5),
        ..CharShape::default()
    });
    // Unused duplicate CharShapes & BorderFills for compaction test
    let _unused_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(12.0),
        bold: true,
        ..CharShape::default()
    });
    doc.doc_info
        .border_fills
        .push(BorderFill::solid_box(10, None));
    doc.doc_info.para_shapes.push(ParaShape {
        id: 1,
        border_fill_id: 88, // dangling
        tab_def_id: 66,     // dangling
        ..ParaShape::default()
    });
    // Skipped headings: H1 (level 1) -> H3 (level 3) -> H5 (level 5)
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
    let h5_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 5,
        ..ParaShape::default()
    });

    // 2. Invalid page margins (left + right >= width) & overflowing column gap
    doc.sections[0].page_def.margins.left = HwpUnit::from_mm(120.0);
    doc.sections[0].page_def.margins.right = HwpUnit::from_mm(110.0);
    doc.sections[0].column_def.count = 2;
    doc.sections[0].column_def.gap = HwpUnit::from_mm(250.0);

    // 3. Paragraphs with dangling refs, dangerous URIs, duplicate bookmarks, hidden & micro text
    doc.sections[0].paragraphs.clear();
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "1장 개요"));
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h3_ps, 0, "1.1 세부 내용"));
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h5_ps, 0, "1.1.1 하위 항목"));

    let mut bad_para = Paragraph {
        para_shape_id: 42, // dangling
        style_id: 55,      // dangling
        ..Paragraph::default()
    };
    bad_para.runs.push(Run::text(33, "정상 본문 텍스트")); // dangling char_shape_id=33
    bad_para.runs.push(Run::text(hidden_cs, "숨김 흰색 텍스트"));
    bad_para
        .runs
        .push(Run::text(micro_cs, "초소형 0.5pt 텍스트"));
    bad_para
        .runs
        .push(make_hyperlink("javascript:alert(1)", "악성 스크립트"));
    bad_para
        .runs
        .push(make_hyperlink("vbscript:msgbox(1)", "VB 스크립트"));
    bad_para
        .runs
        .push(make_hyperlink("data:text/html,<script>", "데이터 URI"));
    bad_para.runs.push(make_bookmark("sec_top"));
    bad_para.runs.push(make_bookmark("sec_top")); // duplicate
    bad_para.runs.push(Run::control(
        0,
        InlineControl::TextBox(Box::new(TextBoxObject {
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(20.0),
            border_fill_id: 999, // dangling
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: vec![Paragraph::from_text("텍스트 상자")],
        })),
    ));
    doc.sections[0].paragraphs.push(bad_para);

    // 4. Broken table: out-of-bounds spans, overlapping cells, missing header rows, dangling border_fill
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.border_fill_id = 777;
    tbl.row_count = 5; // mismatch (actual rows = 2)
    tbl.repeat_header = false;
    for row in &mut tbl.rows {
        for cell in &mut row.cells {
            cell.is_header = false;
        }
    }
    tbl.rows[0].cells[0].col_span = 5; // OOB + overlaps (0,1)
    tbl.rows[1].cells[0].row_span = 4; // OOB
    tbl.rows[1].cells[1].border_fill_id = 888; // dangling
    tbl.rows[0].cells[0].paragraphs = vec![Paragraph::from_text("구분")];
    tbl.rows[0].cells[1].paragraphs = vec![Paragraph::from_text("내용")];
    tbl.rows[1].cells[0].paragraphs = vec![Paragraph::from_text("항목 A")];
    tbl.rows[1].cells[1].paragraphs = vec![Paragraph::from_text("값 1")];
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    // Verify BEFORE auto-fix: structural and accessibility validation both fail!
    let pre_struct = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(
        !pre_struct.valid,
        "Expected broken doc to fail structural validation"
    );
    assert!(pre_struct.error_count >= 10);

    let pre_a11y = validate_document(&doc, &ValidationProfile::accessibility());
    assert!(!pre_a11y.valid);
    assert!(pre_a11y.has_rule("A11Y-002"));
    assert!(pre_a11y.has_rule("A11Y-003"));
    assert!(pre_a11y.has_rule("A11Y-005"));

    // Run one-click auto-fixer!
    let fix_report = auto_fix_document(&mut doc, &AutoFixOptions::default());

    assert!(fix_report.total_fixes() >= 15);
    assert!(fix_report.has_rule("STR-001"));
    assert!(fix_report.has_rule("STR-002"));
    assert!(fix_report.has_rule("STR-003"));
    assert!(fix_report.has_rule("STR-004"));
    assert!(fix_report.has_rule("STR-006"));
    assert!(fix_report.has_rule("STR-007"));
    assert!(fix_report.has_rule("STR-008"));
    assert!(fix_report.has_rule("STR-023"));
    assert!(fix_report.has_rule("STR-024"));
    assert!(fix_report.has_rule("STR-030"));
    assert!(fix_report.has_rule("STR-032"));
    assert!(fix_report.has_rule("TABLE-001"));
    assert!(fix_report.has_rule("TABLE-002"));
    assert!(fix_report.has_rule("TABLE-003"));
    assert!(fix_report.has_rule("A11Y-002"));
    assert!(fix_report.has_rule("A11Y-003"));
    assert!(fix_report.has_rule("GOV-004"));
    assert!(fix_report.has_rule("A11Y-005"));
    assert!(fix_report.styles_compacted > 0);

    // Verify hidden and micro-font text were removed while normal text & preserved link text remain.
    let full_text: String = doc.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!full_text.contains("숨김 흰색 텍스트"));
    assert!(!full_text.contains("초소형 0.5pt 텍스트"));
    assert!(full_text.contains("정상 본문 텍스트"));

    // Verify AFTER auto-fix: structural validation PASSES with 0 errors!
    let post_struct = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(
        post_struct.valid,
        "Expected auto-fixed doc to pass structural validation, remaining findings: {:?}",
        post_struct.findings
    );
    assert_eq!(post_struct.error_count, 0);

    // Verify AFTER auto-fix: accessibility validation ALSO PASSES with 0 errors!
    let post_a11y = validate_document(&doc, &ValidationProfile::accessibility());
    assert!(
        post_a11y.valid,
        "Expected auto-fixed doc to pass accessibility validation, remaining findings: {:?}",
        post_a11y.findings
    );
    assert_eq!(post_a11y.error_count, 0);

    // Verify idempotency: running auto_fix_document a second time applies 0 fixes.
    let second_pass = auto_fix_document(&mut doc, &AutoFixOptions::default());
    assert!(
        second_pass.is_clean(),
        "Expected second auto-fix pass to be idempotent, got: {:?}",
        second_pass.fixes
    );
}

#[test]
fn auto_fix_handles_empty_document_and_zero_sections() {
    let mut doc = Document::new_blank();
    doc.sections.clear();
    doc.doc_info.fonts.clear();
    doc.doc_info.char_shapes.clear();
    doc.doc_info.para_shapes.clear();
    doc.doc_info.styles.clear();

    let report = auto_fix_document(&mut doc, &AutoFixOptions::default());
    assert!(report.has_rule("STR-020"));
    assert_eq!(doc.sections.len(), 1);
    assert!(!doc.doc_info.fonts.is_empty());

    let val = validate_document(&doc, &ValidationProfile::default_structural());
    assert!(
        val.valid,
        "Expected repaired empty doc to pass: {:?}",
        val.findings
    );
}

// ============================================================================
// 2. Korean Official Public Document Ruleset Tests (`korean_gov_rules.rs`)
// ============================================================================

#[test]
fn korean_gov_valid_8_level_hierarchy_and_full_official_doc_passes() {
    let doc = make_official_gov_doc(&[
        "행정안전부",
        "수신  각 중앙행정기관장",
        "제목  2026년 디지털 행정 혁신 추진 계획",
        "1. 추진 배경",
        "가. 디지털 전환 가속화",
        "1) 클라우드 기반 업무 환경",
        "가) 문서 표준화 확대",
        "(1) 개방형 문서 형식 도입",
        "(가) HWPX 표준 준수",
        "① 행정효율성 제고",
        "㉮ 자동 검증 체계 구축",
        "㉯ 품질 관리 고도화",
        "② 대국민 접근성 강화",
        "(나) 메타데이터 정비",
        "(2) 전자서명 연계",
        "나) 보안 기준 강화",
        "2) 기관 간 협업 확대",
        "나. 추진 일정: 2026. 12. 21. 시행 예정",
        "2. 향후 계획",
        "가. 시범 적용 및 평가  끝.",
        "행정안전부장관",
        "기안자 홍길동  검토자 김철수  결재자 이영희",
        "시행 디지털정책과-1234 (2026. 12. 21.)",
    ]);

    let report = validate_korean_gov_rules(&doc, &KoreanGovConfig::default());
    assert!(
        report.compliant,
        "Expected compliant 8-level official doc, findings: {:?}",
        report.findings
    );
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);
    assert_eq!(report.items_parsed.len(), 17);
    assert!(report.end_mark.found && report.end_mark.properly_placed);
    assert_eq!(report.detected_agency_header.as_deref(), Some("행정안전부"));
    assert_eq!(
        report.detected_body_title.as_deref(),
        Some("2026년 디지털 행정 혁신 추진 계획")
    );
    assert_eq!(report.dates_audited.len(), 2);
    assert!(
        report
            .dates_audited
            .iter()
            .all(|d| d.issue == DateFormatIssue::Valid)
    );
}

#[test]
fn korean_gov_detects_illegal_level_jumps_duplicates_and_out_of_order_items() {
    // Illegal jump: `1.` -> `1)` skipping `가.`
    let doc_jump = make_official_gov_doc(&["1. 첫 번째 항목", "1) 가.를 건너뛴 불법 점프  끝."]);
    let r_jump = validate_korean_gov_rules(&doc_jump, &KoreanGovConfig::default());
    assert!(!r_jump.compliant);
    assert!(r_jump.has_rule("KGOV-003"), "Must flag 1. -> 1) level jump");

    // Illegal start at level 2 (`가.` without `1.`)
    let doc_start = make_official_gov_doc(&["가. 1. 없이 바로 시작  끝."]);
    let r_start = validate_korean_gov_rules(&doc_start, &KoreanGovConfig::default());
    assert!(r_start.has_rule("KGOV-003"));

    // Duplicate & skipped & decreasing item ordinals
    let doc_seq = make_official_gov_doc(&[
        "1. 첫째",
        "가. 하위 첫째",
        "가. 하위 중복",
        "다. 나. 건너뜀",
        "1. 중복 번호",
        "3. 2. 건너뜀",
        "2. 역순 감소  끝.",
    ]);
    let r_seq = validate_korean_gov_rules(&doc_seq, &KoreanGovConfig::default());
    assert!(!r_seq.compliant);
    let seq_errors: Vec<_> = r_seq
        .findings
        .iter()
        .filter(|f| f.rule_id == "KGOV-004")
        .collect();
    assert!(
        seq_errors.len() >= 4,
        "Expected duplicate, skipped, and decreasing item errors, got: {:?}",
        seq_errors
    );
}

#[test]
fn korean_gov_validates_dates_end_mark_margins_and_agency_consistency() {
    assert!(is_valid_official_korean_date("2026. 12. 21."));
    assert!(is_valid_official_korean_date("2026. 1. 5."));
    assert!(!is_valid_official_korean_date("2026. 12. 21")); // missing trailing dot
    assert!(!is_valid_official_korean_date("2026. 01. 05.")); // leading zero
    assert!(!is_valid_official_korean_date("2026-12-21"));
    assert!(!is_valid_official_korean_date("2026. 2. 29.")); // 2026 not leap year
    assert!(is_valid_official_korean_date("2024. 2. 29.")); // 2024 leap year

    let mut doc = make_official_gov_doc(&[
        "행정안전부",
        "제목  실제 본문 제목과 다른 제목",
        "1. 시행일: 2026. 12. 21 (마침표 누락)",
        "2. 참고일: 2026. 01. 05. 및 2026-03-15 및 2026년 4월 20일",
        "3. 중간 종료 표시  끝.",
        "4. 끝 표시 뒤에 본문이 계속 이어짐",
        "기획재정부장관",
    ]);
    // Off-spec paper & margins (Letter size + wrong margins)
    doc.sections[0].page_def.width = HwpUnit::from_mm(215.9);
    doc.sections[0].page_def.height = HwpUnit::from_mm(279.4);
    doc.sections[0].page_def.margins.top = HwpUnit::from_mm(10.0);

    let report = validate_korean_gov_rules(&doc, &KoreanGovConfig::default());
    assert!(!report.compliant);
    assert!(report.has_rule("KGOV-001"), "Non-A4 paper");
    assert!(report.has_rule("KGOV-002"), "Off-spec top margin");
    assert!(report.has_rule("KGOV-005"), "Non-compliant date formats");
    assert!(
        report.has_rule("KGOV-006"),
        "Premature 끝. before body paragraph 4"
    );
    assert!(report.has_rule("KGOV-007"), "Agency & title mismatch");
    assert!(!report.end_mark.properly_placed);

    // Missing period on `끝`
    let doc_no_dot = make_official_gov_doc(&["1. 마침표 없는 끝 표시  끝"]);
    let r_no_dot = validate_korean_gov_rules(&doc_no_dot, &KoreanGovConfig::default());
    assert!(r_no_dot.has_rule("KGOV-006"));
    assert!(r_no_dot.end_mark.missing_period);

    // Completely missing `끝.`
    let doc_missing = make_official_gov_doc(&["1. 끝 표시가 전혀 없는 본문입니다."]);
    let r_missing = validate_korean_gov_rules(&doc_missing, &KoreanGovConfig::default());
    assert!(r_missing.has_rule("KGOV-006"));
    assert!(!r_missing.end_mark.found);
}

// ============================================================================
// 3. Font License & Redistribution Auditor Tests (`font_license.rs`)
// ============================================================================

#[test]
fn font_license_catalog_covers_80_plus_fonts_and_classifies_accurately() {
    assert!(
        FONT_LICENSE_CATALOG.len() >= 80,
        "Expected 80+ classified fonts, got {}",
        FONT_LICENSE_CATALOG.len()
    );

    // Open / Free fonts
    for open_name in [
        "함초롬바탕",
        "함초롬돋움",
        "나눔고딕",
        "나눔명조",
        "본고딕",
        "Noto Sans KR",
        "Noto Serif KR",
        "프리텐다드",
        "Pretendard SemiBold",
        "D2Coding",
        "KoPub바탕",
        "KoPubWorld돋움체",
        "공공누리",
        "Liberation Sans",
        "DejaVu Sans",
        "Roboto",
        "Carlito",
    ] {
        let cls = classify_font_license(open_name);
        assert!(
            cls.tier.is_open_or_free(),
            "Expected '{open_name}' to be Open/Free, got {:?}",
            cls
        );
        assert!(cls.commercial_redistribution_ok);
    }

    // Commercial proprietary fonts
    for comm_name in [
        "윤고딕",
        "윤고딕 320",
        "윤명조 700",
        "HY견고딕",
        "HY견고딕 Bold",
        "HY헤드라인M",
        "산돌고딕",
        "산돌고딕Neo1",
        "휴먼명조",
        "신명조",
        "Helvetica",
    ] {
        let cls = classify_font_license(comm_name);
        assert_eq!(
            cls.tier,
            FontLicenseTier::CommercialProprietary,
            "Expected '{comm_name}' to be CommercialProprietary, got {:?}",
            cls
        );
        assert!(!cls.commercial_redistribution_ok);
    }

    // OS-bundled restricted fonts
    for os_name in [
        "맑은 고딕",
        "Malgun Gothic",
        "바탕",
        "돋움",
        "굴림",
        "궁서",
        "AppleSDGothicNeo",
        "AppleSDGothicNeo-SemiBold",
        "Calibri",
        "Times New Roman",
        "Arial",
    ] {
        let cls = classify_font_license(os_name);
        assert_eq!(
            cls.tier,
            FontLicenseTier::OsBundledRestricted,
            "Expected '{os_name}' to be OsBundledRestricted, got {:?}",
            cls
        );
        assert!(!cls.commercial_redistribution_ok);
    }

    // Unknown font
    let unknown = classify_font_license("MyCustomPrivateFontXYZ");
    assert_eq!(unknown.tier, FontLicenseTier::Unknown);
}

#[test]
fn font_license_auditor_recommends_panose_match_open_replacements() {
    let mut doc = Document::new_blank();
    doc.doc_info.fonts = vec![
        FontFace::new(0, "함초롬바탕"),
        FontFace::new(1, "윤고딕 320"),
        FontFace::new(2, "맑은 고딕"),
        FontFace::new(3, "Calibri"),
        FontFace::new(4, "UnknownCustomFont99"),
    ];
    let cs_comm = doc.doc_info.push_char_shape(CharShape {
        font_ids: [1; 7],
        ..CharShape::default()
    });
    let cs_os = doc.doc_info.push_char_shape(CharShape {
        font_ids: [2; 7],
        ..CharShape::default()
    });
    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(0, 0, "함초롬바탕 본문"),
        Paragraph::styled_text(0, cs_comm, "윤고딕 제목"),
        Paragraph::styled_text(0, cs_os, "맑은 고딕 본문"),
    ];

    let report = audit_document_font_licenses(&doc);
    assert!(!report.redistribution_safe);
    assert_eq!(report.total_fonts, 5);
    assert_eq!(report.free_redistributable_count, 1);
    assert_eq!(report.commercial_count, 1);
    assert_eq!(report.os_restricted_count, 2);
    assert_eq!(report.unknown_count, 1);
    assert!(report.has_rule("LIC-001"));
    assert!(report.has_rule("LIC-002"));
    assert!(report.has_rule("LIC-003"));

    // Verify metric-compatible open replacements via panose_match
    let yoon_rec = report.records[1]
        .replacement
        .as_ref()
        .expect("commercial font should have open replacement");
    assert!(
        classify_font_license(&yoon_rec.recommended_open_font)
            .tier
            .is_open_or_free(),
        "Replacement '{}' must itself be open/free",
        yoon_rec.recommended_open_font
    );
    assert!(yoon_rec.width_compensation_ratio > 0.5 && yoon_rec.width_compensation_ratio < 1.5);

    let calibri_rec = report.records[3]
        .replacement
        .as_ref()
        .expect("Calibri should recommend Carlito");
    assert_eq!(calibri_rec.recommended_open_font, "Carlito");

    // Clean open-font-only document is redistribution-safe
    let mut open_doc = Document::new_blank();
    open_doc.doc_info.fonts = vec![
        FontFace::new(0, "함초롬바탕"),
        FontFace::new(1, "Noto Sans KR"),
        FontFace::new(2, "프리텐다드"),
    ];
    open_doc.sections[0].paragraphs = vec![Paragraph::from_text("오픈 라이선스 문서")];
    let open_report = audit_document_font_licenses(&open_doc);
    assert!(open_report.redistribution_safe);
    assert!(open_report.findings.is_empty());
}

// ============================================================================
// 4. Hyperlink, Bookmark, Asset DPI & Metadata Audit Tests (`link_audit.rs`)
// ============================================================================

#[test]
fn link_audit_detects_schemes_broken_bookmarks_ambiguous_anchors_and_domains() {
    let mut doc = Document::new_blank();
    doc.summary.title = "제목 없음".to_string(); // placeholder
    doc.summary.author = "Admin".to_string(); // placeholder

    let mut p = Paragraph::default();
    p.runs.push(make_bookmark("valid_target"));
    p.runs.push(make_bookmark("orphan_bm"));
    // Valid internal bookmark link
    p.runs
        .push(make_hyperlink("#valid_target", "유효한 내부 목차 이동"));
    // Broken internal bookmark link
    p.runs
        .push(make_hyperlink("#missing_target", "존재하지 않는 책갈피"));
    // Dangerous javascript URI
    p.runs
        .push(make_hyperlink("javascript:void(0)", "위험 링크"));
    // Korean government HTTPS link with descriptive anchor
    p.runs.push(make_hyperlink(
        "https://www.mois.go.kr/frt/a01/frtMain.do",
        "행정안전부 홈페이지",
    ));
    // Korean university HTTP link with ambiguous anchor
    p.runs.push(make_hyperlink("http://www.snu.ac.kr", "여기"));
    // URL shortener + raw URL anchor
    p.runs.push(make_hyperlink(
        "https://bit.ly/abc123",
        "https://bit.ly/abc123",
    ));
    // Internal localhost link
    p.runs.push(make_hyperlink(
        "http://localhost:8080/admin",
        "내부 관리자 페이지",
    ));
    // Raw IP address link
    p.runs
        .push(make_hyperlink("https://203.0.113.10/report", "보고서 서버"));
    doc.sections[0].paragraphs = vec![p];

    let report = audit_links_and_assets(&doc, &LinkAuditConfig::default());
    assert!(!report.compliant);
    assert!(report.has_rule("LINK-001"), "Dangerous javascript: URI");
    assert!(
        report.has_rule("LINK-002"),
        "Broken #missing_target bookmark"
    );
    assert!(
        report.has_rule("LINK-003"),
        "Ambiguous '여기' / raw URL anchor"
    );
    assert!(
        report.has_rule("LINK-004"),
        "URL shortener / localhost / raw IP"
    );
    assert!(report.has_rule("LINK-005"), "Plain http:// link");
    assert!(report.has_rule("META-003"), "Placeholder title & author");

    assert_eq!(report.orphan_bookmarks, vec!["orphan_bm".to_string()]);
    assert_eq!(report.hyperlinks.len(), 8);

    // Check exact domain classifications
    assert_eq!(
        report.hyperlinks[3].domain_class,
        ExternalDomainClass::KoreanGovernment
    );
    assert_eq!(
        report.hyperlinks[4].domain_class,
        ExternalDomainClass::KoreanPublicOrEdu
    );
    assert_eq!(
        report.hyperlinks[5].domain_class,
        ExternalDomainClass::UrlShortener
    );
    assert_eq!(
        report.hyperlinks[6].domain_class,
        ExternalDomainClass::InternalOrLocal
    );
    assert_eq!(
        report.hyperlinks[7].domain_class,
        ExternalDomainClass::RawIpAddress
    );
}

#[test]
fn link_audit_probes_image_dpi_bloat_and_metadata_completeness() {
    // Verify pure-Rust image prober on PNG, JPEG, BMP, GIF
    assert_eq!(
        probe_image_dimensions(&make_synthetic_png(1200, 900, 0)),
        (ImageFormatKind::Png, Some((1200, 900)))
    );
    assert_eq!(
        probe_image_dimensions(&make_synthetic_jpeg(800, 600)),
        (ImageFormatKind::Jpeg, Some((800, 600)))
    );
    assert_eq!(
        probe_image_dimensions(&make_synthetic_bmp(640, -480, 64)),
        (ImageFormatKind::Bmp, Some((640, 480)))
    );
    assert_eq!(
        probe_image_dimensions(&make_synthetic_gif(320, 240)),
        (ImageFormatKind::Gif, Some((320, 240)))
    );

    let mut doc = Document::new_blank();
    doc.summary.title = "완전한 메타데이터 보고서".to_string();
    doc.summary.author = "품질보증팀".to_string();
    doc.summary.subject = "연간 품질 감사".to_string();
    doc.summary.keywords = "감사,품질,lang=ko".to_string();
    doc.summary.created = "2026-12-21".to_string();
    doc.summary.modified = "2026-12-21".to_string();

    // Asset 1: Low-DPI PNG (100x100 px displayed at 100mm x 100mm => ~25.4 DPI!)
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "low_res.png".to_string(),
        ext: "png".to_string(),
        data: make_synthetic_png(100, 100, 0),
    });
    // Asset 2: Oversampled huge PNG (3000x3000 px at 25.4mm x 25.4mm => 3000 DPI, 600 KiB)
    doc.doc_info.bin_data.push(BinDataItem {
        id: 2,
        name: "huge_oversampled.png".to_string(),
        ext: "png".to_string(),
        data: make_synthetic_png(3000, 3000, 600 * 1024),
    });
    // Asset 3: Unreferenced orphan BMP (300 KiB)
    doc.doc_info.bin_data.push(BinDataItem {
        id: 3,
        name: "unused.bmp".to_string(),
        ext: "bmp".to_string(),
        data: make_synthetic_bmp(200, 200, 300 * 1024),
    });

    let mut p = Paragraph::default();
    p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(100.0),
            height: HwpUnit::from_mm(100.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "저해상도 이미지".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 2,
            width: HwpUnit::from_mm(25.4),
            height: HwpUnit::from_mm(25.4),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "과해상도 이미지".to_string(),
        }),
    ));
    doc.sections[0].paragraphs = vec![p];

    let report = audit_links_and_assets(&doc, &LinkAuditConfig::default());
    assert_eq!(report.metadata.score_percent, 100);
    assert!(report.metadata.missing_fields.is_empty());
    assert!(
        report.has_rule("ASSET-001"),
        "Low DPI image must trigger ASSET-001"
    );
    assert!(
        report.has_rule("ASSET-002"),
        "Oversampled PNG / uncompressed BMP must trigger ASSET-002"
    );
    assert!(
        report.has_rule("ASSET-004"),
        "Orphan BinData id=3 must trigger ASSET-004"
    );
    assert_eq!(report.orphan_bin_data_ids, vec![3]);
    assert_eq!(report.image_assets.len(), 2);

    let low_dpi = report.image_assets[0].effective_dpi.unwrap();
    assert!(
        (low_dpi - 25.4).abs() < 0.5,
        "Expected ~25.4 DPI, got {low_dpi}"
    );
    let high_dpi = report.image_assets[1].effective_dpi.unwrap();
    assert!(
        (high_dpi - 3000.0).abs() < 5.0,
        "Expected ~3000 DPI, got {high_dpi}"
    );

    // Unified ProAuditSummary smoke check
    let pro = run_pro_audit(&doc);
    assert_eq!(pro.links_and_assets.metadata.score_percent, 100);
    assert!(pro.font_licenses.redistribution_safe);
}

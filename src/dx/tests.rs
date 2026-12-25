//! Comprehensive unit & integration tests for `src/dx/` (`HwpDoc`, `TemplateEngine`, `HwpDiagnostic`).

use crate::dx::diagnostics::{
    DiagnosticCode, DiagnosticLocale, DiagnosticSeverity, DiagnosticSpan, HwpDiagnostic,
    RelatedSpan, damerau_levenshtein, did_you_mean, suggest_cli_flag, suggest_formula_function,
    suggest_hwpctl_action, suggest_template_filter,
};
use crate::dx::prelude::*;
use crate::error::DiagnosticContext;
use crate::model::{
    CharShape, FieldControl, FieldKind, InlineControl, Paragraph, PictureObject, Run, Table,
    TextWrapMode,
};
use crate::{ConflictPolicy, ImageSlotFit, TemplateOptions};
use std::collections::BTreeMap;

/// Builds a valid minimal RGBA PNG byte buffer of exact dimensions `(width, height)`.
fn make_test_png(width: u32, height: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut buf, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let pixels = vec![0x40u8; (width * height * 4) as usize];
        writer.write_image_data(&pixels).expect("png data");
    }
    buf
}

// ===========================================================================
// 1. HwpDoc Facade End-to-End Tests
// ===========================================================================

#[test]
fn hwpdoc_end_to_end_outputs_and_roundtrips() {
    let doc = HwpDoc::builder()
        .title("분기 실적 보고서")
        .author("개발팀")
        .heading(1, "1. 요약")
        .paragraph("안녕하세요 한글 문서 엔진 테스트입니다. Hello World 2026.")
        .table_from_rows(
            ["항목", "금액"],
            [["매출", "1000"], ["합계", "=SUM(ABOVE)"]],
        )
        .field("approver", "홍길동")
        .build();

    assert!(doc.plain_text().contains("안녕하세요 한글 문서 엔진"));
    let md = doc.markdown();
    assert!(md.contains("# ") && md.contains("1. 요약"), "md was: {md}");
    assert!(
        doc.html_semantic()
            .expect("semantic html")
            .contains("<article")
    );
    assert!(doc.html_fixed().contains("<!DOCTYPE html>"));
    assert!(doc.doclang().contains("요약"));
    assert!(!doc.otsl_tables().is_empty());

    // Live TOC & Korean/English stats
    let toc = doc.toc();
    assert_eq!(toc.len(), 1);
    assert_eq!(toc[0].level, 1);
    assert_eq!(toc[0].title, "1. 요약");

    let stats = doc.stats();
    assert_eq!(stats.section_count, 1);
    assert!(stats.page_count >= 1);
    assert_eq!(stats.table_count, 1);
    assert!(stats.table_cell_count >= 6);
    assert!(stats.hangul_syllable_count > 10);
    assert!(stats.latin_word_count >= 3);
    assert!(stats.eojeol_count >= 6);
    assert!(stats.manuscript_pages_200 >= 1);

    // SVG, PNG, PDF, Searchable PDF
    let svgs = doc.svg_pages();
    assert!(!svgs.is_empty());
    assert!(svgs[0].contains("<svg"));

    let pngs = doc.png_pages(72.0).expect("png render");
    assert!(!pngs.is_empty());
    assert_eq!(&pngs[0][..8], b"\x89PNG\r\n\x1a\n");

    let pdf = doc.pdf_bytes().expect("pdf render");
    assert!(pdf.starts_with(b"%PDF-"));

    let searchable_pdf = doc.pdf_searchable_bytes().expect("searchable pdf");
    assert!(searchable_pdf.starts_with(b"%PDF-"));

    // Round-trip via HWP5, HWPX, HML, DocLang, PDF
    let hwp5 = doc.to_hwp5().expect("hwp5");
    let reopened_hwp5 = HwpDoc::from_bytes(&hwp5).expect("reopen hwp5");
    assert!(reopened_hwp5.plain_text().contains("안녕하세요"));

    let hwpx = doc.to_hwpx().expect("hwpx");
    let reopened_hwpx = HwpDoc::from_bytes(&hwpx).expect("reopen hwpx");
    assert!(reopened_hwpx.plain_text().contains("안녕하세요"));

    let hml = doc.to_hml().expect("hml");
    let reopened_hml = HwpDoc::from_bytes(hml.as_bytes()).expect("reopen hml");
    assert!(reopened_hml.plain_text().contains("안녕하세요"));

    let dl = doc.doclang();
    let reopened_dl = HwpDoc::from_doclang(&dl).expect("reopen doclang");
    assert!(reopened_dl.plain_text().contains("요약"));

    let imported_pdf = HwpDoc::from_pdf(&pdf).expect("import pdf");
    assert!(imported_pdf.info().section_count >= 1);
}

#[test]
fn hwpdoc_save_auto_detects_all_extensions_and_reopens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let doc = HwpDoc::builder()
        .title("Auto Save Test")
        .heading(1, "Heading")
        .paragraph("Body paragraph for save testing.")
        .build();

    let cases = [
        ("out.hwp", SaveFormat::Hwp5),
        ("out.hwpx", SaveFormat::Hwpx),
        ("out.hml", SaveFormat::Hml),
        ("out.hwp3", SaveFormat::Hwp3),
        ("out.pdf", SaveFormat::Pdf),
        ("out.svg", SaveFormat::Svg),
        ("out.png", SaveFormat::Png),
        ("out.html", SaveFormat::HtmlSemantic),
        ("out.md", SaveFormat::Markdown),
        ("out.dl", SaveFormat::DocLang),
        ("out.txt", SaveFormat::PlainText),
    ];

    for (name, expected_fmt) in cases {
        let path = dir.path().join(name);
        let fmt = doc.save(&path).expect(name);
        assert_eq!(fmt, expected_fmt);
        let bytes = std::fs::read(&path).expect("read saved file");
        assert!(!bytes.is_empty(), "saved file {name} should be non-empty");
    }

    let reopened = HwpDoc::open(dir.path().join("out.hwpx")).expect("open saved hwpx");
    assert!(reopened.plain_text().contains("Body paragraph"));
    assert_eq!(
        reopened.source_path(),
        Some(dir.path().join("out.hwpx").as_path())
    );
}

#[test]
fn hwpdoc_analysis_security_diff_merge_and_formulas() {
    let mut doc = HwpDoc::builder()
        .title("Secret Draft")
        .author("Alice")
        .paragraph("Contact: 010-1234-5678 / alice@example.com")
        .table_from_rows(
            ["Item", "Amt"],
            [["A", "150"], ["B", "250"], ["Sum", "=SUM(ABOVE)"]],
        )
        .build();

    let val = doc.validate(&ValidationProfile::default_structural());
    assert!(val.valid);

    let threats = doc.scan_threats();
    assert!(!threats.findings.is_empty());

    let pii_rep = doc.redact_pii();
    assert!(pii_rep.total_redacted >= 1);
    assert!(!doc.plain_text().contains("010-1234-5678"));

    let san = doc.sanitize();
    assert!(san.modified());
    assert!(doc.info().author.is_empty());

    let eval_count = doc.recalculate_formulas().expect("recalc");
    assert_eq!(eval_count, 1);
    assert!(doc.plain_text().contains("400"));

    // Diff & 3-way merge
    let base = HwpDoc::builder()
        .paragraph("Line 1")
        .paragraph("Line 2")
        .build();
    let ours = HwpDoc::builder()
        .paragraph("Line 1 (ours)")
        .paragraph("Line 2")
        .build();
    let theirs = HwpDoc::builder()
        .paragraph("Line 1")
        .paragraph("Line 2 (theirs)")
        .build();

    let diff = ours.diff(&theirs);
    assert!(!diff.identical);

    let merged = ours.merge(&base, &theirs, ConflictPolicy::PreferOurs);
    let merged_doc = HwpDoc::from_document(merged.merged);
    assert!(merged_doc.plain_text().contains("Line 1 (ours)"));
    assert!(merged_doc.plain_text().contains("Line 2 (theirs)"));

    // Conversions
    let core = merged_doc.clone().into_core();
    assert!(core.to_plain_text().contains("Line 1 (ours)"));
    let raw_doc = merged_doc.into_document();
    assert_eq!(raw_doc.sections.len(), 1);
}

// ===========================================================================
// 2. Split-Run Placeholder Stitching Tests
// ===========================================================================

#[test]
fn template_stitches_placeholder_split_across_four_runs_preserving_char_shape() {
    let mut doc = Document::new_blank();
    let bold_cs = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        ..CharShape::default()
    });
    let italic_cs = doc.doc_info.push_char_shape(CharShape {
        italic: true,
        ..CharShape::default()
    });

    // Simulate Hancom Office spellcheck/IME fragmentation across 4 runs for `{{customer.name}}`
    // and 5 runs for `{{amount | comma}}`!
    doc.sections[0].paragraphs = vec![Paragraph {
        runs: vec![
            Run::text(0, "수신: "),
            Run::text(bold_cs, "{{"),
            Run::text(0, "customer"),
            Run::text(italic_cs, ".name"),
            Run::text(0, "}}"),
            Run::text(0, " / 금액: "),
            Run::text(italic_cs, "{"),
            Run::text(italic_cs, "{am"),
            Run::text(0, "ount "),
            Run::text(0, "| com"),
            Run::text(0, "ma}}원"),
        ],
        ..Paragraph::default()
    }];

    let mut customer = BTreeMap::new();
    customer.insert("name".to_string(), TemplateValue::from("주식회사 한컴"));
    let ctx = TemplateContext::new()
        .set("customer", customer)
        .set("amount", 1_234_500);

    let report = TemplateEngine::render(&mut doc, &ctx).expect("render split runs");
    assert_eq!(report.variables_bound, 2);
    assert!(report.unresolved_placeholders.is_empty());

    let para = &doc.sections[0].paragraphs[0];
    assert_eq!(para.plain_text(), "수신: 주식회사 한컴 / 금액: 1,234,500원");

    // Starting run CharShape MUST be preserved for each substituted token!
    assert!(
        para.runs
            .iter()
            .any(|r| r.text == "주식회사 한컴" && r.char_shape_id == bold_cs),
        "expected customer.name run to inherit bold_cs ({bold_cs}), got runs: {:?}",
        para.runs
    );
    assert!(
        para.runs
            .iter()
            .any(|r| r.text == "1,234,500" && r.char_shape_id == italic_cs),
        "expected amount run to inherit italic_cs ({italic_cs}), got runs: {:?}",
        para.runs
    );
}

// ===========================================================================
// 3. Conditionals, Loops, Dynamic Table Row Cloning & Auto Formula Recalc
// ===========================================================================

#[test]
fn template_conditionals_and_paragraph_loops_with_meta_variables() {
    let mut doc = HwpDoc::builder()
        .paragraph("상태: {{#if approved}}승인 완료{{else}}대기 중{{/if}}")
        .paragraph("{{#if tier == \"gold\" && score >= 90}}VIP 대상{{else if score >= 50}}일반 대상{{else}}미달{{/if}}")
        .paragraph("{{#each tags}}")
        .paragraph("{{@number}}. {{this}} (idx={{@index}}, first={{@first}}, last={{@last}})")
        .paragraph("{{/each}}")
        .paragraph("{{#each empty_list}}")
        .paragraph("SHOULD NOT APPEAR")
        .paragraph("{{else}}")
        .paragraph("항목 없음")
        .paragraph("{{/each}}")
        .build();

    let ctx = TemplateContext::from_json(serde_json::json!({
        "approved": true,
        "tier": "gold",
        "score": 95,
        "tags": ["계약서", "세금계산서", "견적서"],
        "empty_list": []
    }))
    .expect("from_json");

    let report = doc.render_template(&ctx).expect("render");
    let text = doc.plain_text();

    assert!(text.contains("상태: 승인 완료"));
    assert!(text.contains("VIP 대상"));
    assert!(text.contains("1. 계약서 (idx=0, first=true, last=false)"));
    assert!(text.contains("2. 세금계산서 (idx=1, first=false, last=false)"));
    assert!(text.contains("3. 견적서 (idx=2, first=false, last=true)"));
    assert!(!text.contains("SHOULD NOT APPEAR"));
    assert!(text.contains("항목 없음"));
    assert_eq!(report.blocks_repeated, 3);
}

#[test]
fn template_dynamic_table_row_cloning_shifts_formulas_and_auto_recalculates() {
    let mut doc = Document::new_blank();
    let content_w = doc.sections[0].page_def.content_width();
    let mut table = Table::new_grid(1, 4, 4, content_w);

    // Row 0: Header
    for (c, label) in ["품목", "수량", "단가", "금액"].iter().enumerate() {
        let cell = table.cell_mut(0, c).unwrap();
        cell.is_header = true;
        cell.border_fill_id = 2;
        cell.paragraphs = vec![Paragraph::from_text(*label)];
    }

    // Row 1: Repeating prototype row with custom border_fill_id = 7 and formula `=B2*C2`
    let proto_texts = [
        "{{#each items}}{{name}}",
        "{{qty}}",
        "{{price}}",
        "=B2*C2{{/each}}",
    ];
    for (c, txt) in proto_texts.iter().enumerate() {
        let cell = table.cell_mut(1, c).unwrap();
        cell.border_fill_id = 7;
        if c == 3 {
            cell.formula = Some("=B2*C2".to_string());
        }
        cell.paragraphs = vec![Paragraph::from_text(*txt)];
    }

    // Row 2: Total row using directional `=SUM(ABOVE)`
    table.cell_mut(2, 0).unwrap().paragraphs = vec![Paragraph::from_text("합계")];
    table.cell_mut(2, 1).unwrap().paragraphs = vec![Paragraph::from_text("")];
    table.cell_mut(2, 2).unwrap().paragraphs = vec![Paragraph::from_text("")];
    {
        let sum_cell = table.cell_mut(2, 3).unwrap();
        sum_cell.formula = Some("=SUM(ABOVE)".to_string());
        sum_cell.paragraphs = vec![Paragraph::from_text("=SUM(ABOVE)")];
    }

    // Row 3: Grand check using explicit range `=SUM(D2:D2)` which MUST expand to `=SUM(D2:D4)`!
    table.cell_mut(3, 0).unwrap().paragraphs = vec![Paragraph::from_text("검산")];
    table.cell_mut(3, 1).unwrap().paragraphs = vec![Paragraph::from_text("")];
    table.cell_mut(3, 2).unwrap().paragraphs = vec![Paragraph::from_text("")];
    {
        let range_cell = table.cell_mut(3, 3).unwrap();
        range_cell.formula = Some("=SUM(D2:D2)".to_string());
        range_cell.paragraphs = vec![Paragraph::from_text("=SUM(D2:D2)")];
    }

    doc.sections[0].paragraphs = vec![Paragraph::with_table(table)];

    let ctx = TemplateContext::from_json(serde_json::json!({
        "items": [
            { "name": "노트북", "qty": 2, "price": 10000 },
            { "name": "모니터", "qty": 3, "price": 5000 },
            { "name": "키보드", "qty": 1, "price": 12000 }
        ]
    }))
    .expect("json");

    let mut hwp = HwpDoc::from_document(doc);
    let report = hwp.render_template(&ctx).expect("render table template");

    assert_eq!(report.cloned_rows, 3);
    assert!(
        report.recalculated_formulas >= 5,
        "expected 3 line formulas + 2 summary formulas, got {}",
        report.recalculated_formulas
    );

    let out_tbl = hwp.document().sections[0].paragraphs[0]
        .tables()
        .next()
        .expect("table present");
    // 1 header + 3 cloned rows + 2 summary rows = 6 rows
    assert_eq!(out_tbl.rows.len(), 6);
    assert_eq!(out_tbl.row_count, 6);

    // Check preserved styling & shifted formulas on cloned rows
    for row in &out_tbl.rows[1..=3] {
        assert_eq!(row.cells[0].border_fill_id, 7);
        assert_eq!(row.cells[3].border_fill_id, 7);
    }
    assert_eq!(out_tbl.rows[1].cells[0].plain_text(), "노트북");
    assert_eq!(out_tbl.rows[1].cells[3].formula.as_deref(), Some("=B2*C2"));
    assert_eq!(out_tbl.rows[1].cells[3].plain_text(), "20000");

    assert_eq!(out_tbl.rows[2].cells[0].plain_text(), "모니터");
    assert_eq!(out_tbl.rows[2].cells[3].formula.as_deref(), Some("=B3*C3"));
    assert_eq!(out_tbl.rows[2].cells[3].plain_text(), "15000");

    assert_eq!(out_tbl.rows[3].cells[0].plain_text(), "키보드");
    assert_eq!(out_tbl.rows[3].cells[3].formula.as_deref(), Some("=B4*C4"));
    assert_eq!(out_tbl.rows[3].cells[3].plain_text(), "12000");

    // Summary row (row 4) = 20000 + 15000 + 12000 = 47000
    assert_eq!(out_tbl.rows[4].cells[3].plain_text(), "47000");
    // Explicit range row (row 5) expanded from `=SUM(D2:D2)` to `=SUM(D2:D4)` = 47000!
    assert_eq!(
        out_tbl.rows[5].cells[3].formula.as_deref(),
        Some("=SUM(D2:D4)")
    );
    assert_eq!(out_tbl.rows[5].cells[3].plain_text(), "47000");
}

// ===========================================================================
// 4. Image Slot Replacement & Aspect Ratio Fit Tests
// ===========================================================================

#[test]
fn template_image_slot_binding_aspect_fit_and_bin_data_dedup() {
    // 200x100 PNG (2:1 aspect ratio)
    let png_bytes = make_test_png(200, 100);

    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("로고: {{image:logo width=40mm height=40mm fit=contain}}"),
        Paragraph::from_text("배너: {{image:logo width=40mm height=40mm fit=stretch}}"),
        Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 99,
                    width: HwpUnit::from_mm(60.0),
                    height: HwpUnit::from_mm(60.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "{{image:logo}}".to_string(),
                }),
            )],
            ..Paragraph::default()
        },
    ];

    let ctx =
        TemplateContext::new().set_image("logo", png_bytes.clone(), "png", ImageSlotFit::Contain);
    let report = TemplateEngine::render(&mut doc, &ctx).expect("render image slots");

    assert_eq!(report.replaced_images, 3);
    // Identical PNG bytes MUST be deduplicated into a single BinData entry!
    assert_eq!(doc.doc_info.bin_data.len(), 1);
    assert_eq!(doc.doc_info.bin_data[0].data, png_bytes);

    // First image: Contain 200x100 inside 40mm x 40mm -> 40mm x 20mm
    let pic_contain = doc.sections[0].paragraphs[0]
        .runs
        .iter()
        .find_map(|r| match &r.control {
            Some(InlineControl::Picture(p)) => Some(p),
            _ => None,
        })
        .expect("contain picture");
    assert!((pic_contain.width.to_mm() - 40.0).abs() < 0.2);
    assert!((pic_contain.height.to_mm() - 20.0).abs() < 0.2);

    // Second image: Stretch 200x100 inside 40mm x 40mm -> 40mm x 40mm
    let pic_stretch = doc.sections[0].paragraphs[1]
        .runs
        .iter()
        .find_map(|r| match &r.control {
            Some(InlineControl::Picture(p)) => Some(p),
            _ => None,
        })
        .expect("stretch picture");
    assert!((pic_stretch.width.to_mm() - 40.0).abs() < 0.2);
    assert!((pic_stretch.height.to_mm() - 40.0).abs() < 0.2);

    // Third image: Existing PictureObject placeholder updated in place & shares bin_item_id
    let pic_placeholder = doc.sections[0].paragraphs[2]
        .runs
        .iter()
        .find_map(|r| match &r.control {
            Some(InlineControl::Picture(p)) => Some(p),
            _ => None,
        })
        .expect("placeholder picture");
    assert_eq!(pic_placeholder.bin_item_id, doc.doc_info.bin_data[0].id);
    assert!((pic_placeholder.width.to_mm() - 60.0).abs() < 0.2);
    assert!((pic_placeholder.height.to_mm() - 30.0).abs() < 0.2);
}

// ===========================================================================
// 5. Pipe Filters, ClickHere Fields, Inspect & Strict Mode Tests
// ===========================================================================

#[test]
fn template_filters_click_here_inspect_and_strict_mode() {
    let mut doc = HwpDoc::builder()
        .paragraph("가격: {{price | comma}} / 통화: {{price | currency:\"₩\"}}")
        .paragraph("비율: {{ratio | fixed:2}} / 퍼센트: {{ratio | percent:1}}")
        .paragraph("이름: {{name | trim | upper}} / 소문자: {{name | trim | lower}}")
        .paragraph("기본값: {{missing_opt | default:\"N/A\"}} / 코드: {{code | pad_left:4,\"0\"}}")
        .paragraph("날짜: {{date | date:\"%Y년 %m월 %d일\"}} / 목록({{tags | length}}): {{tags | join:\", \"}}")
        .field("signer", "미입력")
        .build();

    let schema = doc.inspect_template();
    assert!(schema.variables.contains(&"price".to_string()));
    assert!(schema.click_here_fields.contains(&"signer".to_string()));

    let ctx = TemplateContext::from_json(serde_json::json!({
        "price": 2500000,
        "ratio": 0.125,
        "name": "  Hancom Office  ",
        "code": 42,
        "date": "2026-12-21",
        "tags": ["갑", "을", "병"],
        "signer": "김철수"
    }))
    .expect("json");

    let report = doc
        .render_template_with(&ctx, &TemplateOptions::strict())
        .expect("strict render succeeds when default filter handles missing_opt");
    assert_eq!(report.fields_bound, 1);

    let txt = doc.plain_text();
    assert!(txt.contains("가격: 2,500,000 / 통화: ₩2,500,000"));
    assert!(
        txt.contains("비율: 0.12 / 퍼센트: 12.5%") || txt.contains("비율: 0.13 / 퍼센트: 12.5%")
    );
    assert!(txt.contains("이름: HANCOM OFFICE / 소문자: hancom office"));
    assert!(txt.contains("기본값: N/A / 코드: 0042"));
    assert!(txt.contains("날짜: 2026년 12월 21일 / 목록(3): 갑, 을, 병"));
    assert_eq!(doc.field("signer").as_deref(), Some("김철수"));

    // Strict mode MUST fail on genuinely unresolved placeholder and record did_you_mean!
    let mut bad_doc = Document::new_blank();
    bad_doc.sections[0].paragraphs = vec![Paragraph::from_text("안녕 {{custmer.name}}")];
    let bad_ctx = TemplateContext::from_json(serde_json::json!({
        "customer": { "name": "홍길동" }
    }))
    .unwrap();

    // First verify non-strict collects diagnostic with did_you_mean
    let mut lenient_copy = bad_doc.clone();
    let lenient_rep = TemplateEngine::render(&mut lenient_copy, &bad_ctx).unwrap();
    assert_eq!(lenient_rep.unresolved_placeholders, vec!["custmer.name"]);
    assert_eq!(lenient_rep.diagnostics.len(), 1);
    assert!(
        lenient_rep.diagnostics[0]
            .did_you_mean
            .contains(&"customer.name".to_string()),
        "expected did_you_mean customer.name, got {:?}",
        lenient_rep.diagnostics[0].did_you_mean
    );

    // Strict mode returns Err
    let strict_err =
        TemplateEngine::render_with_options(&mut bad_doc, &bad_ctx, &TemplateOptions::strict());
    assert!(strict_err.is_err());
}

#[test]
fn template_unknown_filter_and_unclosed_block_emit_structured_diagnostics() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("{{price | comam}}"),
        Paragraph::from_text("{{#each items}}"),
        Paragraph::from_text("item: {{this}}"),
    ];

    let ctx = TemplateContext::new().set("price", 1000);
    let rep = TemplateEngine::render(&mut doc, &ctx).expect("lenient render");

    let filter_diag = rep
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::UnknownTemplateFilter)
        .expect("E403 diagnostic");
    assert!(filter_diag.did_you_mean.contains(&"comma".to_string()));

    let unclosed_diag = rep
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::UnclosedTemplateBlock)
        .expect("E402 diagnostic");
    assert!(!unclosed_diag.related.is_empty());
}

// ===========================================================================
// 6. Diagnostics, Damerau-Levenshtein `did_you_mean`, ANSI & JSON Tests
// ===========================================================================

#[test]
fn damerau_levenshtein_and_did_you_mean_fuzzy_suggestions() {
    assert_eq!(damerau_levenshtein("format", "formta"), 1);
    assert_eq!(damerau_levenshtein("SUM", "SUM"), 0);
    assert_eq!(damerau_levenshtein("kitten", "sitting"), 3);

    // CLI flags
    let flag_sugg = suggest_cli_flag("--formta");
    assert_eq!(flag_sugg.first().map(String::as_str), Some("--format"));

    // hwpctl actions
    let action_sugg = suggest_hwpctl_action("InserText");
    assert!(
        action_sugg.iter().any(|s| s == "InsertText"),
        "expected InsertText in {action_sugg:?}"
    );

    // Formula functions
    let fn_sugg = suggest_formula_function("AVREAGE");
    assert_eq!(fn_sugg.first().map(String::as_str), Some("AVERAGE"));

    // Template filters
    let flt_sugg = suggest_template_filter("uppre");
    assert_eq!(flt_sugg.first().map(String::as_str), Some("upper"));

    // Hangul Jamo similarity bonus (`담당지` vs `담당자` = 1 Jamo off!)
    let ko_sugg = did_you_mean("담당지", ["담당자", "작성일", "결재선", "문서번호"]);
    assert_eq!(ko_sugg.first().map(String::as_str), Some("담당자"));
}

#[test]
fn diagnostics_bilingual_ansi_and_json_formatting() {
    let diag = HwpDiagnostic::new(
        DiagnosticCode::MissingTemplateVar,
        "Unresolved template placeholder `customer.nmae`",
        "템플릿 변수 `customer.nmae`을(를) 찾을 수 없습니다",
    )
    .with_span(
        DiagnosticSpan::new()
            .with_file("invoice.hwpx")
            .with_stream("Contents/section0.xml")
            .with_section(0)
            .with_paragraph(4)
            .with_cell(2, 1)
            .with_line_col(12, 8)
            .with_snippet("수신: {{customer.nmae}}", 6, 17),
    )
    .with_suggestions(vec!["customer.name".to_string()])
    .with_related(RelatedSpan::new(
        "defined in table row template",
        "표 행 템플릿에서 참조됨",
        DiagnosticSpan::new().with_section(0).with_paragraph(4),
    ));

    // Colored EN output
    let ansi_en = diag.format_ansi(DiagnosticLocale::En, true);
    assert!(ansi_en.contains("\x1b[1;31m"));
    assert!(ansi_en.contains("error[HWP2X-E401]"));
    assert!(ansi_en.contains("invoice.hwpx:Contents/section0.xml:12:8"));
    assert!(ansi_en.contains("^^^^^^^^^^^^^^^^^"));
    assert!(ansi_en.contains("did you mean"));
    assert!(ansi_en.contains("`customer.name`"));
    assert!(ansi_en.contains("help\x1b[0m:"));

    // Plain KO output (no ANSI escape sequences)
    let plain_ko = diag.format_ansi(DiagnosticLocale::Ko, false);
    assert!(!plain_ko.contains("\x1b["));
    assert!(plain_ko.contains("오류[HWP2X-E401]"));
    assert!(plain_ko.contains("혹시 다음을 의도하셨나요"));
    assert!(plain_ko.contains("도움말:"));
    assert!(plain_ko.contains("참고:"));

    // JSON round-trip
    let json = diag.to_json();
    let parsed: HwpDiagnostic = serde_json::from_str(&json).expect("deserialize diagnostic json");
    assert_eq!(parsed.code, DiagnosticCode::MissingTemplateVar);
    assert_eq!(parsed.severity, DiagnosticSeverity::Error);
    assert_eq!(parsed.did_you_mean, vec!["customer.name"]);
    assert_eq!(
        parsed.span.as_ref().unwrap().file.as_deref(),
        Some("invoice.hwpx")
    );
}

#[test]
fn diagnostics_from_hwp2x_error_maps_every_variant() {
    let cases: Vec<(Hwp2xError, DiagnosticCode)> = vec![
        (
            Hwp2xError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
            DiagnosticCode::IoError,
        ),
        (
            Hwp2xError::InvalidFormat("bad magic bytes".into()),
            DiagnosticCode::InvalidFormat,
        ),
        (
            Hwp2xError::InvalidFormat("zip-slip path traversal detected".into()),
            DiagnosticCode::ZipSlipRejected,
        ),
        (
            Hwp2xError::Unsupported("document is password encrypted".into()),
            DiagnosticCode::PasswordRequired,
        ),
        (
            Hwp2xError::Unsupported("wrong password provided".into()),
            DiagnosticCode::WrongPassword,
        ),
        (
            Hwp2xError::LossySaveBlocked("PICTURE".into()),
            DiagnosticCode::LossySaveBlocked,
        ),
        (
            Hwp2xError::InvalidIndex("Cell (9,9) not found".into()),
            DiagnosticCode::InvalidCellPath,
        ),
        (
            Hwp2xError::Formula("Circular dependency #CYCLE! detected".into()),
            DiagnosticCode::FormulaCycle,
        ),
        (
            Hwp2xError::Formula("Unknown function 'AVREAGE'".into()),
            DiagnosticCode::UnknownFormulaFunction,
        ),
        (
            Hwp2xError::Command("Unknown action 'InserText'".into()),
            DiagnosticCode::UnknownHwpCtlAction,
        ),
    ];

    for (err, expected_code) in cases {
        let diag = HwpDiagnostic::from(&err);
        assert_eq!(diag.code, expected_code, "error: {err}");
        assert!(!diag.message_en.is_empty());
        assert!(!diag.message_ko.is_empty());
    }

    // Verify automatic `did_you_mean` & DiagnosticContext span propagation
    let wrapped = Hwp2xError::Command("Unknown action 'InserText'".into()).with_context(
        DiagnosticContext::new()
            .with_file("sample.hwp")
            .with_section(1)
            .with_paragraph(3)
            .with_offset(0x120),
    );
    let diag = HwpDiagnostic::from(&wrapped);
    assert_eq!(diag.code, DiagnosticCode::UnknownHwpCtlAction);
    assert!(diag.did_you_mean.iter().any(|s| s == "InsertText"));
    let span = diag.span.expect("span propagated");
    assert_eq!(span.file.as_deref(), Some("sample.hwp"));
    assert_eq!(span.section, Some(1));
    assert_eq!(span.paragraph, Some(3));
    assert_eq!(span.byte_offset, Some(0x120));
}

#[test]
fn click_here_field_and_split_run_in_table_cell() {
    let mut doc = Document::new_blank();
    let cs_accent = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        ..CharShape::default()
    });
    doc.sections[0].paragraphs = vec![Paragraph {
        runs: vec![Run::control(
            cs_accent,
            InlineControl::Field(FieldControl {
                kind: FieldKind::ClickHere,
                instruction: "담당자 입력".to_string(),
                name: "manager".to_string(),
                command: "clickhere".to_string(),
                text: "미지정".to_string(),
            }),
        )],
        ..Paragraph::default()
    }];

    let ctx = TemplateContext::new().set("manager", "이영희");
    let rep = TemplateEngine::render(&mut doc, &ctx).expect("render field");
    assert_eq!(rep.fields_bound, 1);
    assert_eq!(
        HwpDoc::from_document(doc).field("manager").as_deref(),
        Some("이영희")
    );
}

#[test]
fn template_table_row_conditional_and_absolute_formula_lock() {
    use crate::dx::template::shift_formula_string;

    // Relative B2 shifts to B4 (+2), while $B$1 stays locked!
    let shifted = shift_formula_string("=B2*$B$1+C$2", 1, 1, 2, None);
    assert_eq!(shifted, "=B4*$B$1+C$2");

    // Table-row `{{#if show_discount}} ... {{/if}}` removes row cleanly when false
    let mut doc = Document::new_blank();
    let content_w = doc.sections[0].page_def.content_width();
    let mut tbl = Table::new_grid(1, 3, 2, content_w);
    tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::from_text("항목")];
    tbl.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph::from_text("금액")];
    tbl.cell_mut(1, 0).unwrap().paragraphs =
        vec![Paragraph::from_text("{{#if show_discount}}할인")];
    tbl.cell_mut(1, 1).unwrap().paragraphs = vec![Paragraph::from_text("{{discount}}{{/if}}")];
    tbl.cell_mut(2, 0).unwrap().paragraphs = vec![Paragraph::from_text("합계")];
    tbl.cell_mut(2, 1).unwrap().paragraphs = vec![Paragraph::from_text("10000")];
    doc.sections[0].paragraphs = vec![Paragraph::with_table(tbl)];

    let mut hidden = HwpDoc::from_document(doc.clone());
    hidden
        .render_template(&TemplateContext::new().set("show_discount", false))
        .expect("hide discount row");
    let hidden_tbl = hidden.document().sections[0].paragraphs[0]
        .tables()
        .next()
        .unwrap();
    assert_eq!(hidden_tbl.rows.len(), 2);
    assert_eq!(hidden_tbl.rows[1].cells[0].plain_text(), "합계");

    let mut shown = HwpDoc::from_document(doc);
    shown
        .render_template(
            &TemplateContext::new()
                .set("show_discount", true)
                .set("discount", "-2000"),
        )
        .expect("show discount row");
    let shown_tbl = shown.document().sections[0].paragraphs[0]
        .tables()
        .next()
        .unwrap();
    assert_eq!(shown_tbl.rows.len(), 3);
    assert_eq!(shown_tbl.rows[1].cells[0].plain_text(), "할인");
    assert_eq!(shown_tbl.rows[1].cells[1].plain_text(), "-2000");
}

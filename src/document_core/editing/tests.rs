//! Comprehensive tests for Wave 14 Editing, Korean NLP, Mail-Merge & Extended Formulas.

use crate::document_core::DocumentCore;
use crate::document_core::commands::CharFormatMods;
use crate::document_core::editing::find_replace::{
    BoundedRegex, FindOptions, FindScope, MatchLocation, ReplaceSpec, StyleFilter, find_all,
    replace_all,
};
use crate::document_core::editing::formulas_ext::{
    NamedRangeMap, WorkbookContext, eval_formula_ext, eval_formula_with_context,
    recalculate_document_tables_ext, serial_to_ymd, supported_extended_functions, ymd_to_serial,
};
use crate::document_core::editing::korean_nlp::{
    BatchimKind, TypographyOptions, attach_josa, compose_hangul_nfc, convert_smart_quotes,
    detect_batchim, format_korean_currency, format_korean_currency_hanja,
    normalize_dashes_and_ellipsis, normalize_document_typography, normalize_hancom_pua_and_nfc,
    normalize_hangul_latin_spacing, normalize_typography, number_to_korean, number_to_korean_hanja,
    number_to_korean_natural, replace_josa_placeholders, select_josa,
};
use crate::document_core::editing::mail_merge::{
    MailMergeOptions, MailMergeOutputFormat, MailMergeRecordStatus, parse_csv_records,
    parse_json_records, render_template_with_korean_nlp, run_mail_merge_csv, run_mail_merge_json,
};
use crate::document_core::table_calc::{FormulaClock, FormulaError, FormulaValue};
use crate::dx::template::{TemplateContext, TemplateOptions};
use crate::model::{
    ApplyPageTarget, CharShape, Document, FootnoteObject, HeaderFooter, InlineControl, Paragraph,
    Run, Table,
};
use crate::units::{ColorRef, HwpUnit};

fn assert_num_close(val: FormulaValue, expected: f64, tol: f64, label: &str) {
    match val {
        FormulaValue::Number(n) => {
            assert!(
                (n - expected).abs() <= tol,
                "{label}: expected {expected} (±{tol}), got {n}"
            );
        }
        other => panic!("{label}: expected Number({expected}), got {other:?}"),
    }
}

fn make_grid_table(rows: &[&[&str]]) -> Table {
    let r_cnt = rows.len() as u16;
    let c_cnt = rows.first().map_or(1, |r| r.len()) as u16;
    let mut t = Table::new_grid(1, r_cnt, c_cnt, HwpUnit::from_mm(150.0));
    for (r, row_data) in rows.iter().enumerate() {
        for (c, &text) in row_data.iter().enumerate() {
            if let Some(cell) = t.cell_mut(r, c) {
                cell.paragraphs = vec![Paragraph::from_text(text)];
            }
        }
    }
    t
}

// ===========================================================================
// 1. Find & Replace Engine Tests
// ===========================================================================

#[test]
fn find_replace_split_run_regex_capture_and_single_undo_atomicity() {
    let mut doc = Document::new_blank();
    let bold_red = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        text_color: ColorRef::rgb(200, 0, 0),
        base_size: HwpUnit::from_pt(12.0),
        ..CharShape::default()
    });
    let italic_blue = doc.doc_info.push_char_shape(CharShape {
        italic: true,
        text_color: ColorRef::rgb(0, 0, 200),
        base_size: HwpUnit::from_pt(10.0),
        ..CharShape::default()
    });

    // Split a single token "INV-2026-0042" across THREE runs with distinct formatting!
    let mut p0 = Paragraph::default();
    p0.runs.push(Run::text(0, "Invoice "));
    p0.runs.push(Run::text(bold_red, "INV-20"));
    p0.runs.push(Run::text(italic_blue, "26-"));
    p0.runs.push(Run::text(0, "0042 confirmed."));

    let mut p1 = Paragraph::default();
    p1.runs.push(Run::text(0, "Backup INV-2025-9999 archived."));

    doc.sections[0].paragraphs = vec![p0, p1];

    let mut core = DocumentCore::new(doc);
    let orig_text = core.to_plain_text();
    let orig_runs_p0 = core.document().sections[0].paragraphs[0].runs.clone();

    let opts = FindOptions::regex(r"INV-(\d{4})-(\d{4})");
    let matches = find_all(core.document(), &opts).unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].matched_text, "INV-2026-0042");
    assert_eq!(matches[0].captures[1].as_deref(), Some("2026"));
    assert_eq!(matches[0].captures[2].as_deref(), Some("0042"));
    assert_eq!(matches[0].start_char_shape_id, bold_red);
    assert_eq!(matches[1].matched_text, "INV-2025-9999");

    // Replace using capture-group backreferences ($2/$1) + bold/green format override.
    let spec = ReplaceSpec::new("BILL[$2/$1]").with_format(CharFormatMods {
        bold: Some(true),
        text_color: Some(ColorRef::rgb(0, 128, 0)),
        ..CharFormatMods::default()
    });
    let report = replace_all(&mut core, &opts, &spec).unwrap();
    assert_eq!(report.matches_found, 2);
    assert_eq!(report.replacements_made, 2);
    assert_eq!(report.affected_locations.len(), 2);

    assert_eq!(
        core.document().sections[0].paragraphs[0].plain_text(),
        "Invoice BILL[0042/2026] confirmed."
    );
    assert_eq!(
        core.document().sections[0].paragraphs[1].plain_text(),
        "Backup BILL[9999/2025] archived."
    );

    // Verify formatting override applied on replaced run while surrounding runs preserved!
    let p0_runs = &core.document().sections[0].paragraphs[0].runs;
    assert_eq!(p0_runs.len(), 3);
    assert_eq!(p0_runs[0].text, "Invoice ");
    assert_eq!(p0_runs[0].char_shape_id, 0);
    assert_eq!(p0_runs[1].text, "BILL[0042/2026]");
    let replaced_cs = core
        .document()
        .doc_info
        .char_shape(p0_runs[1].char_shape_id);
    assert!(replaced_cs.bold);
    assert_eq!(replaced_cs.text_color, ColorRef::rgb(0, 128, 0));
    assert_eq!(p0_runs[2].text, " confirmed.");
    assert_eq!(p0_runs[2].char_shape_id, 0);

    // Single atomic Undo restores BOTH paragraphs and original split runs bit-for-bit!
    assert_eq!(core.undo_stack_summary().len(), 1);
    assert!(core.undo());
    assert_eq!(core.to_plain_text(), orig_text);
    assert_eq!(
        core.document().sections[0].paragraphs[0].runs.len(),
        orig_runs_p0.len()
    );
    for (a, b) in core.document().sections[0].paragraphs[0]
        .runs
        .iter()
        .zip(orig_runs_p0.iter())
    {
        assert_eq!(a.text, b.text);
        assert_eq!(a.char_shape_id, b.char_shape_id);
    }
    assert!(!core.can_undo());
}

#[test]
fn find_choseong_whole_word_style_filter_and_scopes() {
    let mut doc = Document::new_blank();
    let bold_cs = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        base_size: HwpUnit::from_pt(14.0),
        text_color: ColorRef::rgb(10, 20, 30),
        ..CharShape::default()
    });

    // Body with split-run Hangul for Choseong match + bold text for StyleFilter
    let mut p0 = Paragraph::default();
    p0.runs.push(Run::text(0, "대한민국 "));
    p0.runs.push(Run::text(bold_cs, "한"));
    p0.runs.push(Run::text(bold_cs, "글"));
    p0.runs.push(Run::text(0, " 엔진 cat catalog"));

    // Table cell
    let tbl = make_grid_table(&[&["항목", "한글표"], &["코드", "cat"]]);
    let p_tbl = Paragraph::with_table(tbl);

    // Footnote
    let mut p_fn = Paragraph::default();
    p_fn.runs.push(Run::text(0, "주석 본문"));
    p_fn.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 안의 cat 텍스트")],
        })),
    ));

    doc.sections[0].paragraphs = vec![p0, p_tbl, p_fn];
    doc.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("머리글 cat")],
    });
    doc.sections[0].footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("바닥글 cat")],
    });

    // 1. Choseong search across split runs ("ㅎㄱ" -> "한국" in 대한민국? no, 대(ㄷ)한(ㅎ)민(ㅁ)국(ㄱ),
    //    and "한글"(ㅎㄱ) in body + "한글"(ㅎㄱ) in table!)
    let cho_hits = find_all(&doc, &FindOptions::choseong("ㅎㄱ")).unwrap();
    assert_eq!(cho_hits.len(), 2);
    assert_eq!(cho_hits[0].matched_text, "한글");
    assert_eq!(cho_hits[1].matched_text, "한글");

    // 2. StyleFilter (bold + 14pt + color) matches ONLY the bold "한글" in body, not table!
    let styled_opts = FindOptions::choseong("ㅎㄱ").with_style(StyleFilter {
        bold: Some(true),
        font_size_pt: Some(14.0),
        text_color: Some(ColorRef::rgb(10, 20, 30)),
        ..StyleFilter::default()
    });
    let styled_hits = find_all(&doc, &styled_opts).unwrap();
    assert_eq!(styled_hits.len(), 1);
    assert!(matches!(
        styled_hits[0].location,
        MatchLocation::Body { .. }
    ));

    // 3. Whole-word "cat" matches body "cat" (not "catalog"), table, footnote, header, footer = 5!
    let ww_opts = FindOptions::literal("cat").whole_word().case_insensitive();
    let all_hits = find_all(&doc, &ww_opts).unwrap();
    assert_eq!(all_hits.len(), 5);

    // 4. Scope filtering: tables_only -> 1 hit
    let tbl_hits = find_all(&doc, &ww_opts.clone().with_scope(FindScope::tables_only())).unwrap();
    assert_eq!(tbl_hits.len(), 1);
    assert!(matches!(
        tbl_hits[0].location,
        MatchLocation::TableCell { .. }
    ));

    // 5. ReDoS-proof BoundedRegex completes instantaneously on evil pattern (a+)+b
    let redos = BoundedRegex::compile(r"(a+)+b", false).unwrap();
    let evil = "a".repeat(80) + "c";
    assert!(redos.find_all(&evil).is_empty());
}

// ===========================================================================
// 2. Korean NLP, Josa, Number-to-Hangul/Hanja & Typography Tests
// ===========================================================================

#[test]
fn korean_josa_hangul_rieul_numbers_and_acronyms() {
    // Standard Hangul batchim vs open syllable
    assert_eq!(attach_josa("한글", "은/는"), "한글은");
    assert_eq!(attach_josa("사과", "은/는"), "사과는");
    assert_eq!(attach_josa("책", "이/가"), "책이");
    assert_eq!(attach_josa("바다", "이/가"), "바다가");
    assert_eq!(attach_josa("문서", "을/를"), "문서를");
    assert_eq!(attach_josa("계약서", "을/를"), "계약서를");
    assert_eq!(attach_josa("파일", "을/를"), "파일을");
    assert_eq!(attach_josa("산", "과/와"), "산과");
    assert_eq!(attach_josa("강물", "과/와"), "강물과");
    assert_eq!(attach_josa("바다", "과/와"), "바다와");
    assert_eq!(attach_josa("철수", "아/야"), "철수야");
    assert_eq!(attach_josa("민준", "아/야"), "민준아");
    assert_eq!(attach_josa("커피", "이나/나"), "커피나");
    assert_eq!(attach_josa("밥", "이나/나"), "밥이나");
    assert_eq!(attach_josa("친구", "이랑/랑"), "친구랑");
    assert_eq!(attach_josa("선생님", "이랑/랑"), "선생님이랑");
    assert_eq!(attach_josa("학생", "이다/다"), "학생이다");
    assert_eq!(attach_josa("개발자", "이다/다"), "개발자다");

    // ㄹ-batchim exemption for 으로/로!
    assert_eq!(detect_batchim("서울"), BatchimKind::Rieul);
    assert_eq!(detect_batchim("부산"), BatchimKind::Consonant);
    assert_eq!(detect_batchim("대구"), BatchimKind::None);
    assert_eq!(attach_josa("서울", "으로/로"), "서울로");
    assert_eq!(attach_josa("부산", "으로/로"), "부산으로");
    assert_eq!(attach_josa("대구", "으로/로"), "대구로");
    assert_eq!(attach_josa("서울", "(으)로"), "서울로");
    assert_eq!(attach_josa("인천", "(으)로"), "인천으로");

    // Arabic numerals: 1(일=ㄹ), 2(이), 3(삼=ㅁ), 4(사), 6(육=ㄱ), 7(칠=ㄹ), 8(팔=ㄹ), 10(십=ㅂ), 0(영=ㅇ)
    assert_eq!(attach_josa("1", "을/를"), "1을");
    assert_eq!(attach_josa("1", "으로/로"), "1로");
    assert_eq!(attach_josa("2", "을/를"), "2를");
    assert_eq!(attach_josa("3", "을/를"), "3을");
    assert_eq!(attach_josa("3", "으로/로"), "3으로");
    assert_eq!(attach_josa("10", "을/를"), "10을");
    assert_eq!(attach_josa("1,000", "은/는"), "1,000은");
    assert_eq!(attach_josa("0", "은/는"), "0은");

    // English acronyms: PDF(에프->를), HWP(피->를), API(아이->를), URL(엘->을/로), LLM(엠->을), JSON(엔->을)
    assert_eq!(attach_josa("PDF", "을/를"), "PDF를");
    assert_eq!(attach_josa("HWP", "을/를"), "HWP를");
    assert_eq!(attach_josa("API", "을/를"), "API를");
    assert_eq!(attach_josa("URL", "을/를"), "URL을");
    assert_eq!(attach_josa("URL", "으로/로"), "URL로");
    assert_eq!(attach_josa("LLM", "을/를"), "LLM을");
    assert_eq!(attach_josa("LLM", "으로/로"), "LLM으로");
    assert_eq!(attach_josa("JSON", "을/를"), "JSON을");

    // Loanwords & parenthetical Hanja stems
    assert_eq!(attach_josa("Google", "으로/로"), "Google로");
    assert_eq!(attach_josa("Python", "을/를"), "Python을");
    assert_eq!(attach_josa("Rust", "을/를"), "Rust를");
    assert_eq!(
        attach_josa("대한민국(大韓民國)", "은/는"),
        "대한민국(大韓民國)은"
    );
    assert_eq!(select_josa("사과", "를/을"), "를");

    // Inline placeholder resolver
    assert_eq!(
        replace_josa_placeholders("서울(으)로 가서 부산(으)로 돌아와 PDF(을/를) 열다"),
        "서울로 가서 부산으로 돌아와 PDF를 열다"
    );
}

#[test]
fn korean_number_hangul_hanja_and_currency() {
    assert_eq!(number_to_korean(0), "영");
    assert_eq!(
        number_to_korean(12_345_678),
        "일천이백삼십사만오천육백칠십팔"
    );
    assert_eq!(number_to_korean(1_230_000), "일백이십삼만");
    assert_eq!(number_to_korean_natural(10_000), "만");
    assert_eq!(number_to_korean_natural(12_345), "만이천삼백사십오");

    assert_eq!(number_to_korean_hanja(0), "零");
    assert_eq!(number_to_korean_hanja(12_345), "壹萬貳千參百四拾五");
    assert_eq!(number_to_korean_hanja(1_230_000), "壹百貳拾參萬");

    assert_eq!(
        format_korean_currency(1_230_000),
        "금 일백이십삼만원정 (₩1,230,000)"
    );
    assert_eq!(
        format_korean_currency_hanja(1_230_000),
        "金 壹百貳拾參萬원整 (₩1,230,000)"
    );
    assert_eq!(format_korean_currency(0), "금 영원정 (₩0)");
    assert_eq!(
        format_korean_currency(-50_000),
        "금 마이너스 오만원정 (-₩50,000)"
    );
}

#[test]
fn korean_typography_normalizer_and_atomic_document_pass() {
    assert_eq!(
        convert_smart_quotes(r#""안녕" '세계' don't"#),
        "“안녕” ‘세계’ don’t"
    );
    assert_eq!(
        normalize_dashes_and_ellipsis("A -- B --- C..."),
        "A — B — C…"
    );

    // Hangul NFD (ㅎ+ㅏ+ㄴ + ㄱ+ㅡ+ㄹ) -> NFC ("한글") + Hancom PUA bullet/check
    let nfd_and_pua = "\u{F06C} \u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF} \u{F0FC}";
    assert_eq!(
        compose_hangul_nfc("\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}"),
        "한글"
    );
    assert_eq!(normalize_hancom_pua_and_nfc(nfd_and_pua), "• 한글 ✓");

    // Hangul-Latin spacing preserves attached Josa ("PDF를") while spacing nouns ("한글Rust엔진")
    assert_eq!(
        normalize_hangul_latin_spacing("한글Rust엔진은 PDF를 지원한다", true),
        "한글 Rust 엔진은 PDF를 지원한다"
    );

    // Full combined pipeline
    let combined = normalize_typography(
        "\"한글Rust엔진\" -- PDF를 지원...",
        &TypographyOptions::default(),
    );
    assert_eq!(combined, "“한글 Rust 엔진” — PDF를 지원…");

    // Atomic whole-document typography normalization with single-Undo rollback
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("\"테스트\" -- 진행..."),
        Paragraph::from_text("\u{F06C} 한글API엔진"),
    ];
    let mut core = DocumentCore::new(doc);
    let orig = core.to_plain_text();

    let rep = normalize_document_typography(&mut core, &TypographyOptions::default()).unwrap();
    assert_eq!(rep.runs_modified, 2);
    assert_eq!(rep.paragraphs_modified, 2);
    assert!(core.to_plain_text().contains("“테스트” — 진행…"));
    assert!(core.to_plain_text().contains("• 한글 API 엔진"));

    assert_eq!(core.undo_stack_summary().len(), 1);
    assert!(core.undo());
    assert_eq!(core.to_plain_text(), orig);
}

// ===========================================================================
// 3. Mail-Merge & Batch Generator Tests
// ===========================================================================

#[test]
fn rfc4180_csv_json_parsing_and_parallel_mail_merge_with_korean_filters() {
    // RFC 4180 CSV with UTF-8 BOM, quoted fields, escaped quotes, embedded comma, nested dot path
    let csv = "\u{FEFF}id,name,city,amount,note,company.title\r\n\
               001,홍길동,서울,1230000,\"VIP, \"\"우선\"\" 고객\",한컴테크\r\n\
               002,김영희,부산,500000,\"일반 고객\",러스트랩\r\n\
               003,PDF,대구,250000,\"문서 포맷\",오픈랩\r\n";

    let records = parse_csv_records(csv).unwrap();
    assert_eq!(records.len(), 3);
    // Leading-zero id preserved as String!
    assert_eq!(
        records[0].resolve_path("id").unwrap().to_display_string(),
        "001"
    );
    assert_eq!(
        records[0].resolve_path("note").unwrap().to_display_string(),
        "VIP, \"우선\" 고객"
    );
    assert_eq!(
        records[0]
            .resolve_path("company.title")
            .unwrap()
            .to_display_string(),
        "한컴테크"
    );

    // Build template with split-run josa filter + ko_currency filter
    let mut template = Document::new_blank();
    let mut p0 = Paragraph::default();
    p0.runs.push(Run::text(0, "수신: {{"));
    p0.runs.push(Run::text(0, "name | josa:\"을/를\""));
    p0.runs
        .push(Run::text(0, "}} {{city | josa:\"으로/로\"}} 초대합니다."));
    let p1 = Paragraph::from_text("계약금액: {{amount | ko_currency}} / 소속: {{company.title}}");
    template.sections[0].paragraphs = vec![p0, p1];

    let opts = MailMergeOptions {
        template_options: TemplateOptions::default(),
        output_format: MailMergeOutputFormat::Hwpx,
        max_threads: Some(2),
        filename_pattern: Some("invite_{{id}}_{{name}}.hwpx".to_string()),
        retain_documents: true,
    };

    let batch = run_mail_merge_csv(&template, csv, &opts).unwrap();
    assert_eq!(batch.report.total_records, 3);
    assert_eq!(batch.report.succeeded, 3);
    assert_eq!(batch.report.failed, 0);
    assert!(batch.report.errors.is_empty());
    assert!(batch.report.total_generated_bytes > 0);
    assert_eq!(batch.outputs.len(), 3);
    assert_eq!(batch.outputs[0].filename, "invite_001_홍길동.hwpx");
    assert!(batch.outputs[0].bytes.starts_with(b"PK")); // Valid HWPX ZIP signature!

    // Check rendered Korean Josa + Currency on every record!
    let text0 = batch.outputs[0].document.as_ref().unwrap().sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text0.contains("홍길동을 서울로 초대합니다."));
    assert!(text0.contains("금 일백이십삼만원정 (₩1,230,000)"));

    let text1 = batch.outputs[1].document.as_ref().unwrap().sections[0].paragraphs[0].plain_text();
    assert_eq!(text1, "수신: 김영희를 부산으로 초대합니다.");

    let text2 = batch.outputs[2].document.as_ref().unwrap().sections[0].paragraphs[0].plain_text();
    assert_eq!(text2, "수신: PDF를 대구로 초대합니다.");

    // JSON array mail-merge + loop-scoped Korean Josa inside {{#each}}!
    let json = r#"[
        {"user": "철수", "items": [{"title": "사과"}, {"title": "수박"}]},
        {"user": "민수", "items": [{"title": "HWP"}, {"title": "URL"}]}
    ]"#;
    let json_records = parse_json_records(json).unwrap();
    assert_eq!(json_records.len(), 2);

    let mut loop_tmpl = Document::new_blank();
    loop_tmpl.sections[0].paragraphs = vec![Paragraph::from_text(
        "{{user | josa:\"은/는\"}}: {{#each items}}{{this.title | josa:\"을/를\"}} {{/each}}",
    )];
    let json_batch = run_mail_merge_json(
        &loop_tmpl,
        json,
        &MailMergeOptions {
            output_format: MailMergeOutputFormat::PlainText,
            ..MailMergeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(json_batch.report.succeeded, 2);
    assert_eq!(
        String::from_utf8_lossy(&json_batch.outputs[0].bytes).trim(),
        "철수는: 사과를 수박을"
    );
    assert_eq!(
        String::from_utf8_lossy(&json_batch.outputs[1].bytes).trim(),
        "민수는: HWP를 URL을"
    );

    // Direct single-doc strict-mode error capture in MailMergeReport
    let mut strict_doc = Document::new_blank();
    strict_doc.sections[0].paragraphs = vec![Paragraph::from_text("Hello {{missing_key}}")];
    let err_res = render_template_with_korean_nlp(
        &mut strict_doc.clone(),
        &TemplateContext::new(),
        &TemplateOptions::strict(),
    );
    assert!(err_res.is_err());

    let strict_batch = run_mail_merge_json(
        &strict_doc,
        r#"[{"other": 1}]"#,
        &MailMergeOptions {
            template_options: TemplateOptions::strict(),
            output_format: MailMergeOutputFormat::PlainText,
            ..MailMergeOptions::default()
        },
    )
    .unwrap();
    assert_eq!(strict_batch.report.failed, 1);
    assert_eq!(strict_batch.report.errors.len(), 1);
    assert!(matches!(
        strict_batch.report.records[0].status,
        MailMergeRecordStatus::Failed(_)
    ));
}

// ===========================================================================
// 4. Extended 70+ Formula Engine Tests (Financial, Stats, Lookup, Date, Bitwise)
// ===========================================================================

#[test]
fn formulas_ext_catalog_exceeds_60_functions() {
    let fns = supported_extended_functions();
    assert!(
        fns.len() >= 60,
        "Expected >= 60 extended functions, found {}",
        fns.len()
    );
}

#[test]
fn formulas_ext_financial_functions() {
    let tbl = make_grid_table(&[
        &["-10000", "3000", "4200", "6800"],
        &["-1000", "300", "400", "500"],
    ]);

    // PMT / FV / PV / RATE / NPER round-trip (5% APR, 30-yr mortgage on $300,000)
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=PMT(5%/12, 360, 300000)"),
        -1610.46487,
        1e-3,
        "PMT",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=FV(5%/12, 360, -1610.46487, 300000)"),
        0.0,
        1e-2,
        "FV",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=PV(5%/12, 360, -1610.46487)"),
        300000.0,
        1.0,
        "PV",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=RATE(360, -1610.46487, 300000)"),
        0.05 / 12.0,
        1e-6,
        "RATE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NPER(5%/12, -1610.46487, 300000)"),
        360.0,
        1e-3,
        "NPER",
    );

    // IPMT + PPMT == PMT
    let ipmt = eval_formula_ext(&tbl, 0, 0, "=IPMT(5%/12, 1, 360, 300000)");
    let ppmt = eval_formula_ext(&tbl, 0, 0, "=PPMT(5%/12, 1, 360, 300000)");
    assert_num_close(ipmt, -1250.0, 1e-4, "IPMT");
    assert_num_close(ppmt, -360.46487, 1e-3, "PPMT");

    // NPV & IRR & MIRR
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NPV(10%, B1:D1) + A1"),
        1307.28775,
        1e-2,
        "NPV",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=IRR(A1:D1)"),
        0.1634056,
        1e-4,
        "IRR",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=MIRR(A1:D1, 10%, 12%)"),
        0.15167,
        1e-3,
        "MIRR",
    );

    // Depreciation: SLN, DB, DDB
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=SLN(30000, 7500, 10)"),
        2250.0,
        1e-6,
        "SLN",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=DB(1000000, 100000, 6, 1, 7)"),
        186083.33,
        1.0,
        "DB",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=DDB(2400, 300, 10, 1, 2)"),
        480.0,
        1e-6,
        "DDB",
    );

    // EFFECT & NOMINAL
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=EFFECT(0.12, 12)"),
        0.12682503,
        1e-6,
        "EFFECT",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NOMINAL(0.12682503, 12)"),
        0.12,
        1e-5,
        "NOMINAL",
    );
}

#[test]
fn formulas_ext_advanced_statistics_functions() {
    // X = [1, 2, 3, 4, 5], Y = [2, 4, 6, 8, 10] (exact y = 2x), Z = [10, 20, 20, 40, 50]
    let tbl = make_grid_table(&[
        &["1", "2", "10"],
        &["2", "4", "20"],
        &["3", "6", "20"],
        &["4", "8", "40"],
        &["5", "10", "50"],
    ]);

    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=PERCENTILE(A1:A5, 0.25)"),
        2.0,
        1e-9,
        "PERCENTILE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=PERCENTILE.EXC(A1:A5, 0.5)"),
        3.0,
        1e-9,
        "PERCENTILE.EXC",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=QUARTILE(A1:A5, 3)"),
        4.0,
        1e-9,
        "QUARTILE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=QUARTILE.EXC(A1:A5, 1)"),
        1.5,
        1e-9,
        "QUARTILE.EXC",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=CORREL(A1:A5, B1:B5)"),
        1.0,
        1e-9,
        "CORREL",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=COVAR(A1:A5, B1:B5)"),
        4.0,
        1e-9,
        "COVAR",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=COVARIANCE.S(A1:A5, B1:B5)"),
        5.0,
        1e-9,
        "COVARIANCE.S",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=SLOPE(B1:B5, A1:A5)"),
        2.0,
        1e-9,
        "SLOPE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=INTERCEPT(B1:B5, A1:A5)"),
        0.0,
        1e-9,
        "INTERCEPT",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=FORECAST(10, B1:B5, A1:A5)"),
        20.0,
        1e-9,
        "FORECAST",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=MODE(C1:C5)"),
        20.0,
        1e-9,
        "MODE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=GEOMEAN(4, 9)"),
        6.0,
        1e-9,
        "GEOMEAN",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=HARMEAN(4, 6)"),
        4.8,
        1e-9,
        "HARMEAN",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=SKEW(A1:A5)"),
        0.0,
        1e-9,
        "SKEW",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=KURT(A1:A5)"),
        -1.2,
        1e-6,
        "KURT",
    );

    // Normal distributions
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NORM.DIST(0, 0, 1, TRUE)"),
        0.5,
        1e-6,
        "NORM.DIST CDF",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NORMDIST(1.959964, 0, 1, TRUE)"),
        0.975,
        1e-5,
        "NORMDIST 97.5%",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NORMDIST(0, 0, 1, FALSE)"),
        0.39894228,
        1e-6,
        "NORMDIST PDF",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NORMSINV(0.975)"),
        1.95996398,
        1e-5,
        "NORMSINV",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=NORM.INV(0.5, 100, 15)"),
        100.0,
        1e-6,
        "NORM.INV",
    );

    // Combinatorics & order stats
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=COMBIN(10, 3)"),
        120.0,
        1e-9,
        "COMBIN",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=PERMUT(10, 3)"),
        720.0,
        1e-9,
        "PERMUT",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=FACT(6)"),
        720.0,
        1e-9,
        "FACT",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=FACTDOUBLE(7)"),
        105.0,
        1e-9,
        "FACTDOUBLE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=LARGE(C1:C5, 2)"),
        40.0,
        1e-9,
        "LARGE",
    );
    assert_num_close(
        eval_formula_ext(&tbl, 0, 0, "=SMALL(C1:C5, 1)"),
        10.0,
        1e-9,
        "SMALL",
    );
}

#[test]
fn formulas_ext_lookup_reference_date_and_bitwise() {
    // Lookup table (sorted ascending by col A for approx VLOOKUP too)
    let tbl = make_grid_table(&[
        &["100", "Apple", "1500"],
        &["200", "Banana", "2500"],
        &["300", "Cherry", "4000"],
    ]);

    // VLOOKUP exact & approx
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=VLOOKUP(200, A1:C3, 2, FALSE)"),
        FormulaValue::Text("Banana".to_string())
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=VLOOKUP(250, A1:C3, 3, TRUE)"),
        FormulaValue::Number(2500.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=VLOOKUP(999, A1:C3, 2, FALSE)"),
        FormulaValue::Error(FormulaError::Na)
    );

    // HLOOKUP
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=HLOOKUP(\"Apple\", A1:C3, 3, FALSE)"),
        FormulaValue::Text("Cherry".to_string())
    );

    // XLOOKUP (exact + fallback + wildcard)
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=XLOOKUP(\"Cherry\", B1:B3, C1:C3)"),
        FormulaValue::Number(4000.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=XLOOKUP(\"Mango\", B1:B3, C1:C3, \"Missing\")"),
        FormulaValue::Text("Missing".to_string())
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=XLOOKUP(\"Ban*\", B1:B3, C1:C3, 0, 2)"),
        FormulaValue::Number(2500.0)
    );

    // INDEX, MATCH, CHOOSE, TRANSPOSE, ROWS, COLUMNS
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=INDEX(A1:C3, 2, 3)"),
        FormulaValue::Number(2500.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=MATCH(\"Banana\", B1:B3, 0)"),
        FormulaValue::Number(2.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=CHOOSE(2, \"Red\", \"Green\", \"Blue\")"),
        FormulaValue::Text("Green".to_string())
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=INDEX(TRANSPOSE(A1:C3), 3, 2)"),
        FormulaValue::Number(2500.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=ROWS(A1:C3)"),
        FormulaValue::Number(3.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=COLUMNS(A1:C3)"),
        FormulaValue::Number(3.0)
    );

    // Date & Business functions
    let d1 = eval_formula_ext(&tbl, 0, 0, "=DATE(2024, 1, 31)");
    assert_eq!(d1, FormulaValue::Number(ymd_to_serial(2024, 1, 31) as f64));
    assert_eq!(serial_to_ymd(ymd_to_serial(2024, 2, 29)), (2024, 2, 29));

    assert_eq!(
        eval_formula_ext(
            &tbl,
            0,
            0,
            "=DATEDIF(\"2020-01-15\", \"2024-03-20\", \"Y\")"
        ),
        FormulaValue::Number(4.0)
    );
    assert_eq!(
        eval_formula_ext(
            &tbl,
            0,
            0,
            "=DATEDIF(\"2020-01-15\", \"2024-03-20\", \"M\")"
        ),
        FormulaValue::Number(50.0)
    );
    assert_eq!(
        eval_formula_ext(
            &tbl,
            0,
            0,
            "=DATEDIF(\"2024-01-01\", \"2024-01-11\", \"D\")"
        ),
        FormulaValue::Number(10.0)
    );
    // EDATE Jan 31 + 1 month in leap year 2024 -> Feb 29, 2024!
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=EDATE(\"2024-01-31\", 1)"),
        FormulaValue::Number(ymd_to_serial(2024, 2, 29) as f64)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=EOMONTH(\"2025-02-10\", 0)"),
        FormulaValue::Number(ymd_to_serial(2025, 2, 28) as f64)
    );
    // 2025-01-01 was Wednesday (Sun=1..Sat=7 -> 4; Mon=1..Sun=7 -> 3)
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=WEEKDAY(\"2025-01-01\", 1)"),
        FormulaValue::Number(4.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=WEEKDAY(\"2025-01-01\", 2)"),
        FormulaValue::Number(3.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=WEEKNUM(\"2025-01-08\", 1)"),
        FormulaValue::Number(2.0)
    );
    // 2025-01-01 (Wed) .. 2025-01-10 (Fri) = 8 weekdays; minus 1 holiday (2025-01-01) = 7!
    assert_eq!(
        eval_formula_ext(
            &tbl,
            0,
            0,
            "=NETWORKDAYS(\"2025-01-01\", \"2025-01-10\", \"2025-01-01\")"
        ),
        FormulaValue::Number(7.0)
    );
    // WORKDAY from 2025-01-01 + 5 business days (skipping Sat Jan 4, Sun Jan 5) -> Wed Jan 8!
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=WORKDAY(\"2025-01-01\", 5)"),
        FormulaValue::Number(ymd_to_serial(2025, 1, 8) as f64)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=DAYS360(\"2025-01-01\", \"2025-07-01\")"),
        FormulaValue::Number(180.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=ISLEAPYEAR(2024)"),
        FormulaValue::Bool(true)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=ISLEAPYEAR(2025)"),
        FormulaValue::Bool(false)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=ISLEAPYEAR(2000)"),
        FormulaValue::Bool(true)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=ISLEAPYEAR(1900)"),
        FormulaValue::Bool(false)
    );

    // Bitwise & Base Conversion
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=DEC2BIN(42, 8)"),
        FormulaValue::Text("00101010".to_string())
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=DEC2BIN(-1)"),
        FormulaValue::Text("1111111111".to_string())
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BIN2DEC(\"1111111111\")"),
        FormulaValue::Number(-1.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BIN2DEC(\"101010\")"),
        FormulaValue::Number(42.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=DEC2HEX(255, 4)"),
        FormulaValue::Text("00FF".to_string())
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=HEX2DEC(\"00FF\")"),
        FormulaValue::Number(255.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BITAND(13, 25)"),
        FormulaValue::Number(9.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BITOR(23, 10)"),
        FormulaValue::Number(31.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BITXOR(5, 3)"),
        FormulaValue::Number(6.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BITLSHIFT(4, 2)"),
        FormulaValue::Number(16.0)
    );
    assert_eq!(
        eval_formula_ext(&tbl, 0, 0, "=BITRSHIFT(16, 2)"),
        FormulaValue::Number(4.0)
    );
}

#[test]
fn formulas_ext_named_ranges_and_cross_table_evaluation() {
    let t1 = make_grid_table(&[
        &["SKU-A", "10000"],
        &["SKU-B", "25000"],
        &["SKU-C", "40000"],
    ]);
    let mut t2 = make_grid_table(&[&["SKU-B", "0"], &["Total", "0"]]);
    if let Some(c) = t2.cell_mut(0, 1) {
        c.formula = Some("=VLOOKUP(A1, Table1!A1:B3, 2, FALSE) * (1 + TaxRate)".to_string());
    }
    if let Some(c) = t2.cell_mut(1, 1) {
        c.formula = Some("=SUM(PriceCol)".to_string());
    }

    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![Paragraph::with_table(t1), Paragraph::with_table(t2)];

    let mut names = NamedRangeMap::new();
    names.define_constant("TaxRate", FormulaValue::Number(0.1));
    assert!(names.define_a1("PriceCol", "Table1!B1:B3"));

    // Direct cross-table & named range evaluation
    {
        let ctx = WorkbookContext::from_document(&doc, 1, &names).unwrap();
        assert_num_close(
            eval_formula_with_context(
                &ctx,
                0,
                1,
                "=VLOOKUP(A1, Table1!A1:B3, 2, FALSE) * (1 + TaxRate)",
            ),
            27500.0,
            1e-6,
            "Cross-table VLOOKUP + NamedRange",
        );
        assert_num_close(
            eval_formula_with_context(&ctx, 1, 1, "=SUM(PriceCol)"),
            75000.0,
            1e-6,
            "NamedRange cross-table SUM",
        );
    }

    // Whole-document recalculation updates Table2 cells from Table1 + NamedRangeMap!
    let rep =
        recalculate_document_tables_ext(&mut doc, &names, FormulaClock::new(2025, 1, 1, 0, 0, 0))
            .unwrap();
    assert_eq!(rep.tables_evaluated, 2);
    assert_eq!(rep.cells_evaluated, 2);
    assert!(rep.error_cells.is_empty());

    let Some(InlineControl::Table(updated_t2)) = &doc.sections[0].paragraphs[1].runs[0].control
    else {
        panic!("Expected Table2");
    };
    assert_eq!(updated_t2.cell(0, 1).unwrap().plain_text(), "27500");
    assert_eq!(updated_t2.cell(1, 1).unwrap().plain_text(), "75000");
}

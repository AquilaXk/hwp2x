//! Comprehensive test suite (18 tests) for `document_core::analytics_pro`:
//! - Korean 200-char manuscript paper (`원고지 매수`), eojeol, and readability metrics
//! - Korean stylometry (Sino-Korean, Hanja, loanwords, passive/double-passive, nominalization, jargon, register)
//! - English readability (Flesch-Kincaid, Coleman-Liau, ARI, Fog, SMOG, syllable counting)
//! - Bilingual reading/speaking time & vocabulary richness (TTR, MATTR, bidirectional MTLD)
//! - TextRank / LexRank extractive summary determinism, convergence, MMR diversity & lead/heading bias
//! - Bilingual keyword & noun-phrase keyphrase extraction
//! - Reference-integrity graph: broken/duplicate bookmarks, unreferenced tables/figures (`표 3이 본문에서 인용되지 않음`),
//!   numbering gaps (`표 1, 표 2, 표 4`), circular cross-references, orphaned footnotes, BinData integrity, DOT/Mermaid export
//! - Declarative compliance policy engine: PII, secrets, macros/OLE, external links, fonts, metadata,
//!   WCAG 2.1 contrast, alt-text coverage, Korean 공문서 heading hierarchy, JSON policy merge & round-trip,
//!   SARIF 2.1.0 audit export, and empty/edge-case documents.

use super::*;
use crate::model::{
    BinDataItem, CharShape, Document, DocumentLossless, EquationObject, FieldControl, FieldKind,
    FileHeader, FontFace, FootnoteObject, HeadingKind, InlineControl, ParaShape, Paragraph,
    PictureObject, Run, Table, TextWrapMode,
};
use crate::units::{ColorRef, HwpUnit};
use serde_json::Value;

fn doc_from_paragraphs(title: &str, author: &str, texts: &[&str]) -> Document {
    let mut doc = Document::new_blank();
    doc.summary.title = title.to_string();
    doc.summary.author = author.to_string();
    doc.sections[0].paragraphs = texts.iter().map(|t| Paragraph::from_text(*t)).collect();
    doc
}

fn make_picture(bin_id: u16, alt_text: &str) -> Run {
    Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: bin_id,
            width: HwpUnit::from_mm(60.0),
            height: HwpUnit::from_mm(40.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: alt_text.to_string(),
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

fn make_hyperlink(target: &str, text: &str) -> Run {
    Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "hyperlink".to_string(),
            command: target.to_string(),
            instruction: String::new(),
            text: text.to_string(),
        }),
    )
}

fn make_footnote(num: u16, is_endnote: bool, body: &str) -> Run {
    let paragraphs = if body.is_empty() {
        Vec::new()
    } else {
        vec![Paragraph::from_text(body)]
    };
    Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: num,
            is_endnote,
            paragraphs,
        })),
    )
}

// ----------------------------------------------------------------------------
// 1. Korean 200-char Manuscript Paper (`원고지 매수`) & Eojeol Metrics
// ----------------------------------------------------------------------------
#[test]
fn test_korean_manuscript_200_paper_and_eojeol_metrics() {
    let p1 = "대한민국 공공기관은 문서 표준화와 디지털 전환을 통해 행정 효율을 높이고 있습니다.";
    let p2 = "본 보고서는 순수 Rust 엔진의 2026년 운영 성과와 향후 추진 계획을 정리합니다.";
    let p3 = "모든 문서는 정확하고 간결한 우리말로 작성해야 독자가 빠르게 이해할 수 있습니다.";

    let doc = doc_from_paragraphs("공공 문서 표준 보고서", "행정안전부", &[p1, p2, p3]);
    let report = analyze_document_readability(&doc, &ReadabilityConfig::default());

    assert_eq!(report.language_profile, LanguageProfile::Korean);
    assert!(report.characters.hangul_syllables > 75);
    assert!(report.characters.hangul_ratio > 0.70);

    // 200-char manuscript paper checks: each paragraph pads to a 20-cell line boundary
    assert_eq!(report.manuscript.cells_per_page, 200);
    assert!(report.manuscript.manuscript_cells_exact >= 120);
    assert!(report.manuscript.manuscript_cells_exact.is_multiple_of(20));
    assert!(report.manuscript.manuscript_pages_200 > 0.5);
    assert!(report.manuscript.manuscript_pages_200_ceil >= 1);
    assert!(report.manuscript.eojeol_count >= 25);
    assert!(report.manuscript.estimated_korean_morphemes > report.manuscript.eojeol_count);

    // Sentence statistics & histogram populated
    assert_eq!(report.sentences.sentence_count, 3);
    assert_eq!(report.sentences.non_empty_paragraph_count, 3);
    assert!(report.sentences.mean_chars > 25.0);
    assert!(report.sentences.p95_chars >= report.sentences.median_chars);
    assert_eq!(report.sentences.length_histogram.values().sum::<usize>(), 3);

    // Verify exact 200-cell manuscript rule on a 19-char Korean line (+1 indent = 20 cells = 1 line)
    let cells_one_line =
        compute_manuscript_cells_200(&["가나다라마바사아자차카타파하가나다라마"], 20);
    assert_eq!(cells_one_line, 20);

    // Hangul syllable decomposition check (`한` = ㅎ(18), ㅏ(0), ㄴ(4); `가` = ㄱ(0), ㅏ(0), none(0))
    assert_eq!(decompose_hangul_syllable('가'), Some((0, 0, 0)));
    assert_eq!(decompose_hangul_syllable('한'), Some((18, 0, 4)));
    assert_eq!(decompose_hangul_syllable('A'), None);
}

// ----------------------------------------------------------------------------
// 2. Korean Stylometry: Passive, Double-Passive, Nominalization & Jargon
// ----------------------------------------------------------------------------
#[test]
fn test_korean_stylometry_passive_nominalization_and_jargon() {
    let clean_doc = doc_from_paragraphs(
        "쉬운 보고서",
        "김민수",
        &[
            "우리 팀은 어제 새로운 검색 기능을 열었습니다.",
            "사용자는 화면에서 원하는 자료를 바로 찾습니다.",
            "다음 달에는 속도를 두 배 빠르게 바꿉니다.",
        ],
    );

    let heavy_doc = doc_from_paragraphs(
        "공문투 보고서",
        "김민수",
        &[
            "본 사업의 효율성 및 안정성 확보에 있어서 체계적인 프로세스 고도화가 수행되어지고 있음이 사료됨.",
            "관련 지침에 의하여 세부적인 검토가 진행되었으며, 전략적 측면에서 자동화 및 표준화가 적용되어야 하는 바임.",
            "해당 시스템에 관하여 지속적인 모니터링이 요구되어지며, 합리적으로 운영되는 것이 가능하다고 판단됨.",
        ],
    );

    let cfg = ReadabilityConfig::default();
    let clean_rep = analyze_document_readability(&clean_doc, &cfg);
    let heavy_rep = analyze_document_readability(&heavy_doc, &cfg);

    assert!(heavy_rep.korean_stylometry.double_passive_count >= 2);
    assert!(heavy_rep.korean_stylometry.passive_expression_count >= 5);
    assert!(heavy_rep.korean_stylometry.nominalization_count >= 5);
    assert!(heavy_rep.korean_stylometry.bureaucratic_jargon_count >= 4);
    assert!(!heavy_rep.korean_stylometry.hits.is_empty());

    // Clean active prose must score significantly higher on clarity & Korean readability
    assert!(
        clean_rep.korean_stylometry.clarity_score
            > heavy_rep.korean_stylometry.clarity_score + 20.0,
        "expected clean clarity ({}) > heavy clarity ({})",
        clean_rep.korean_stylometry.clarity_score,
        heavy_rep.korean_stylometry.clarity_score
    );
    assert!(
        clean_rep.korean_stylometry.korean_readability_index
            > heavy_rep.korean_stylometry.korean_readability_index
    );
    assert_eq!(
        clean_rep.korean_stylometry.honorific_register,
        HonorificRegister::FormalHapsyo
    );
    assert_eq!(
        heavy_rep.korean_stylometry.honorific_register,
        HonorificRegister::ImpersonalNominal
    );
    assert!(!heavy_rep.recommendations.is_empty());
}

// ----------------------------------------------------------------------------
// 3. Sino-Korean, Hanja & Loanword Density
// ----------------------------------------------------------------------------
#[test]
fn test_sino_korean_hanja_and_loanword_density() {
    let text = "行政機關의 情報化 推進計劃에 따라 클라우드 플랫폼과 마이크로서비스 아키텍처 파이프라인을 도입하여 시스템 컴플라이언스 모니터링을 강화합니다.";
    let report = analyze_text_readability(text, &ReadabilityConfig::default());

    assert!(report.characters.hanja_chars >= 10);
    assert!(report.korean_stylometry.hanja_density > 0.12);
    assert!(report.korean_stylometry.sino_korean_ratio > 0.15);
    assert!(report.korean_stylometry.loanword_ratio > 0.25);
    assert!(
        report
            .recommendations
            .iter()
            .any(|r| r.contains("한자 비중"))
    );
}

// ----------------------------------------------------------------------------
// 4. English Readability (Flesch-Kincaid, Coleman-Liau, ARI, Fog, SMOG)
// ----------------------------------------------------------------------------
#[test]
fn test_english_readability_flesch_kincaid_cli_ari_and_syllables() {
    assert_eq!(count_english_syllables("cat"), 1);
    assert_eq!(count_english_syllables("table"), 2);
    assert_eq!(count_english_syllables("computer"), 3);
    assert_eq!(count_english_syllables("documentation"), 5);

    let simple_en = "The cat sat on the warm mat. The dog ran in the sun. Birds sing in the green trees every day. Kids play ball in the park.";
    let complex_en = "Notwithstanding constitutional jurisprudence, the multidimensional institutional restructuring necessitated comprehensive algorithmic interoperability across heterogeneous telecommunications infrastructures. Consequently, bureaucratic standardization mechanisms simultaneously exacerbated administrative reconciliation complexities.";

    let cfg = ReadabilityConfig::default();
    let simple_rep = analyze_text_readability(simple_en, &cfg);
    let complex_rep = analyze_text_readability(complex_en, &cfg);

    assert_eq!(simple_rep.language_profile, LanguageProfile::English);
    assert_eq!(complex_rep.language_profile, LanguageProfile::English);

    assert!(simple_rep.english_readability.flesch_reading_ease > 80.0);
    assert!(simple_rep.english_readability.flesch_kincaid_grade < 5.0);

    assert!(
        complex_rep.english_readability.flesch_kincaid_grade
            > simple_rep.english_readability.flesch_kincaid_grade + 10.0
    );
    assert!(
        complex_rep.english_readability.coleman_liau_index
            > simple_rep.english_readability.coleman_liau_index + 8.0
    );
    assert!(
        complex_rep.english_readability.automated_readability_index
            > simple_rep.english_readability.automated_readability_index + 10.0
    );
    assert!(
        complex_rep.english_readability.gunning_fog_index
            > simple_rep.english_readability.gunning_fog_index
    );
    assert!(complex_rep.english_readability.smog_grade > 10.0);
    assert!(simple_rep.overall_readability_score > complex_rep.overall_readability_score);
}

// ----------------------------------------------------------------------------
// 5. Bilingual Reading/Speaking Time & MTLD Vocabulary Richness
// ----------------------------------------------------------------------------
#[test]
fn test_bilingual_reading_speaking_time_and_vocabulary_mtld() {
    let repetitive: Vec<String> = (0..80)
        .map(|i| ["alpha", "beta", "gamma", "delta"][i % 4].to_string())
        .collect();
    let diverse: Vec<String> = (0..80).map(|i| format!("concept_{i}")).collect();

    let (_, _, mtld_rep) = compute_mtld(&repetitive, 0.72);
    let (_, _, mtld_div) = compute_mtld(&diverse, 0.72);
    assert!(
        mtld_div > mtld_rep * 3.0,
        "expected diverse MTLD ({mtld_div}) >> repetitive MTLD ({mtld_rep})"
    );

    let bilingual = "순수 Rust 엔진은 HWP5 및 HWPX 문서 포맷을 정밀하게 파싱하고 레이아웃을 계산합니다. \
        The deterministic layout pipeline guarantees bit-exact SVG and PDF rendering across Linux and WebAssembly targets. \
        또한 표 수식 계산기와 보안 위협 탐지 모듈을 통합하여 기업용 문서 검증 워크플로우를 지원합니다. \
        Enterprise auditing enforces WCAG contrast, metadata completeness, and SARIF reporting for continuous integration.";

    let report = analyze_text_readability(bilingual, &ReadabilityConfig::default());
    assert_eq!(report.language_profile, LanguageProfile::Bilingual);
    assert!(report.reading_time.reading_seconds_silent > 5.0);
    assert!(report.reading_time.speaking_seconds > report.reading_time.reading_seconds_silent);
    assert!(report.reading_time.skimming_seconds < report.reading_time.reading_seconds_silent);
    assert!(!report.reading_time.formatted_reading_time.is_empty());
    assert!(report.vocabulary.type_token_ratio > 0.5);
    assert!(report.vocabulary.mtld > 20.0);
    assert!(!report.vocabulary.top_terms.is_empty());
}

// ----------------------------------------------------------------------------
// 6. TextRank Extractive Summary Determinism & Power-Iteration Convergence
// ----------------------------------------------------------------------------
#[test]
fn test_textrank_extractive_summary_determinism_and_convergence() {
    let doc = doc_from_paragraphs(
        "공공기관 클라우드 보안 아키텍처 전환 전략",
        "정보보안팀",
        &[
            "공공기관 클라우드 보안 아키텍처 전환은 대국민 서비스의 안정성과 데이터 보호를 동시에 달성하기 위한 핵심 과제입니다.",
            "기존 온프레미스 환경은 물리적 망분리에 의존하여 유지보수 비용이 높고 신규 서비스 배포 속도가 느렸습니다.",
            "새로운 제로트러스트 보안 아키텍처는 모든 내부 트래픽에 상호 인증과 최소 권한 원칙을 적용합니다.",
            "클라우드 보안 관제 플랫폼은 실시간 로그 분석과 이상 행위 탐지를 통해 침해 사고 대응 시간을 단축합니다.",
            "한편 사내 구내식당의 점심 메뉴는 매주 월요일 오전에 게시판에 안내됩니다.",
            "데이터 암호화와 키 관리 체계는 국가정보원 검증 필 암호모듈 기준을 준수하여 설계되었습니다.",
            "단계별 클라우드 전환 로드맵에 따라 2026년 말까지 핵심 행정 시스템의 80%를 이전 완료할 계획입니다.",
        ],
    );

    let cfg = SummaryConfig {
        max_sentences: 3,
        ..SummaryConfig::default()
    };

    let run1 = summarize_document(&doc, &cfg);
    let run2 = summarize_document(&doc, &cfg);

    // Bit-exact determinism across repeated executions
    assert_eq!(run1, run2);
    assert_eq!(run1.selected_sentences.len(), 3);
    assert!(run1.graph_stats.converged);
    assert!(run1.graph_stats.iterations_to_converge >= 1);
    assert!(run1.graph_stats.edge_count > 0);
    assert!(run1.compression_ratio_actual > 0.0 && run1.compression_ratio_actual < 1.0);

    // Off-topic cafeteria sentence must not be picked in top-3 summary
    assert!(
        !run1.summary_text.contains("구내식당"),
        "off-topic sentence should not be selected: {}",
        run1.summary_text
    );
    // Document order preserved
    assert!(
        run1.selected_sentences
            .windows(2)
            .all(|w| w[0].sentence_id < w[1].sentence_id)
    );
}

// ----------------------------------------------------------------------------
// 7. MMR Redundancy Penalty & Heading/Position Lead Bias
// ----------------------------------------------------------------------------
#[test]
fn test_mmr_redundancy_penalty_and_heading_lead_bias() {
    // Two nearly duplicate sentences + one distinct informative sentence on another aspect
    let text = "\
# 클라우드 보안 및 비용 최적화 보고서
클라우드 보안 아키텍처는 제로트러스트 인증과 암호화로 공공 데이터를 안전하게 보호합니다.
클라우드 보안 아키텍처는 제로트러스트 인증과 암호화로 공공 데이터를 철저히 보호합니다.
자동 스케일링과 예약 인스턴스 전략은 연간 클라우드 인프라 운영 비용을 35% 절감합니다.
실시간 장애 복구 체계는 다중 가용영역 이중화를 통해 99.99% 가용성을 보장합니다.";

    let diverse_cfg = SummaryConfig {
        max_sentences: 2,
        mmr_lambda: 0.45, // strong diversity penalty
        preserve_document_order: false,
        ..SummaryConfig::default()
    };
    let report = summarize_text(text, Some("클라우드 보안 및 비용 최적화"), &diverse_cfg);

    assert_eq!(report.selected_sentences.len(), 2);
    // The two near-duplicate sentences (ids 0 and 1) must NOT both be selected!
    let ids: Vec<usize> = report
        .selected_sentences
        .iter()
        .map(|s| s.sentence_id)
        .collect();
    assert!(
        !(ids.contains(&0) && ids.contains(&1)),
        "MMR should penalize near-duplicate pair (0, 1); got {ids:?}"
    );
    // Lead/heading-aligned first sentence should have positive position & heading boosts
    let first = report
        .selected_sentences
        .iter()
        .find(|s| s.sentence_id == 0);
    if let Some(s0) = first {
        assert!(s0.position_boost > 0.5);
        assert!(s0.heading_boost > 0.2);
    }
}

// ----------------------------------------------------------------------------
// 8. Bilingual Keyword & Noun-Phrase Keyphrase Extraction
// ----------------------------------------------------------------------------
#[test]
fn test_bilingual_keyword_and_keyphrase_extraction() {
    let text = "\
HWPX document layout engine renders typography accurately. \
The HWPX document layout engine also supports Korean table pagination and equation typesetting. \
순수 Rust 문서 엔진은 한국어 가독성 분석과 공문서 컴플라이언스 검증을 지원합니다. \
한국어 가독성 분석 모듈은 원고지 매수와 어휘 다양성을 계산하며 공문서 컴플라이언스 정책을 평가합니다.";

    let cfg = SummaryConfig {
        top_k_keywords: 10,
        top_k_keyphrases: 8,
        ..SummaryConfig::default()
    };
    let report = summarize_text(text, Some("HWPX 문서 엔진 가독성 분석"), &cfg);

    assert!(!report.keywords.is_empty());
    assert!(!report.keyphrases.is_empty());
    assert!(report.keywords.iter().any(|k| k.is_korean));
    assert!(report.keywords.iter().any(|k| !k.is_korean));
    assert!(
        report.keywords.iter().any(|k| k.in_title_or_heading
            && (k.term == "가독성" || k.term == "hwpx" || k.term == "문서"))
    );
    // Keyphrases must have >= 2 tokens and sorted descending by score
    assert!(report.keyphrases.iter().all(|kp| kp.token_count >= 2));
    assert!(
        report
            .keyphrases
            .windows(2)
            .all(|w| w[0].score >= w[1].score)
    );
}

// ----------------------------------------------------------------------------
// 9. Ref Graph: Broken Internal Bookmarks & Duplicate Bookmarks
// ----------------------------------------------------------------------------
#[test]
fn test_ref_graph_broken_bookmarks_and_duplicate_bookmarks() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph {
            runs: vec![make_bookmark("sec_intro"), Run::text(0, "1. 서론")],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![
                make_bookmark("sec_intro"), // duplicate bookmark!
                Run::text(0, "중복 책갈피 테스트"),
            ],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![
                Run::text(0, "정상 링크: "),
                make_hyperlink("#sec_intro", "서론으로 이동"),
                Run::text(0, " / 깨진 링크: "),
                make_hyperlink("#nonexistent_anchor", "없는 절로 이동"),
                Run::text(0, " / 빈 링크: "),
                make_hyperlink("", "빈 링크"),
            ],
            ..Paragraph::default()
        },
    ];

    let report = analyze_reference_integrity(&doc, &RefIntegrityConfig::default());

    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::BrokenInternalBookmark)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::DuplicateBookmark)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::EmptyHyperlinkTarget)
    );
    assert!(report.broken_link_count >= 2);
    assert!(report.integrity_score < 100.0);
}

// ----------------------------------------------------------------------------
// 10. Ref Graph: Unreferenced Tables & Figures (`표 3이 본문에서 인용되지 않음`)
// ----------------------------------------------------------------------------
#[test]
fn test_ref_graph_unreferenced_tables_and_figures_korean_diagnostics() {
    let mut doc = Document::new_blank();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "chart1".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G'],
    });
    let w = doc.sections[0].page_def.content_width();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("본문에서 표 1과 표 2의 수치를 비교 분석하였다."),
        Paragraph::from_text("<표 1> 1분기 실적"),
        Paragraph::with_table(Table::new_grid(1, 2, 2, w)),
        Paragraph::from_text("<표 2> 2분기 실적"),
        Paragraph::with_table(Table::new_grid(2, 2, 2, w)),
        Paragraph::from_text("<표 3> 참고 자료"),
        Paragraph::with_table(Table::new_grid(3, 2, 2, w)),
        Paragraph {
            runs: vec![make_picture(1, "그림 1 시스템 구조도")],
            ..Paragraph::default()
        },
    ];

    let report = analyze_reference_integrity(&doc, &RefIntegrityConfig::default());

    // 표 1 and 표 2 are cited, 표 3 is unreferenced -> exact Korean diagnostic!
    let unref_tbl = report
        .issues
        .iter()
        .find(|i| i.kind == IntegrityIssueKind::UnreferencedTable)
        .expect("표 3 must be flagged as unreferenced");
    assert!(
        unref_tbl
            .message_ko
            .contains("표 3이 본문에서 인용되지 않음"),
        "unexpected Korean diagnostic: {}",
        unref_tbl.message_ko
    );

    // 그림 1 is also unreferenced
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::UnreferencedFigure)
    );
    assert_eq!(report.unreferenced_count, 2);

    // Verify DOT and Mermaid graph exports contain table & figure nodes
    let dot = report.dot_graph();
    let mmd = report.mermaid_graph();
    assert!(dot.contains("digraph DocumentRefGraph"));
    assert!(dot.contains("table:3"));
    assert!(mmd.contains("flowchart LR"));
}

// ----------------------------------------------------------------------------
// 11. Ref Graph: Numbering Gaps (`표 1, 표 2, 표 4`) & Dangling Citations
// ----------------------------------------------------------------------------
#[test]
fn test_ref_graph_numbering_gaps_and_duplicates() {
    let mut doc = Document::new_blank();
    let w = doc.sections[0].page_def.content_width();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("결과는 표 1, 표 2, 표 4 및 표 9를 참고한다."),
        Paragraph::from_text("<표 1> 기준 데이터"),
        Paragraph::with_table(Table::new_grid(1, 2, 2, w)),
        Paragraph::from_text("<표 2> 실험 결과"),
        Paragraph::with_table(Table::new_grid(2, 2, 2, w)),
        Paragraph::from_text("<표 4> 최종 요약"),
        Paragraph::with_table(Table::new_grid(3, 2, 2, w)),
    ];

    let report = analyze_reference_integrity(&doc, &RefIntegrityConfig::default());

    // Numbering gap missing 표 3
    let gap = report
        .issues
        .iter()
        .find(|i| i.kind == IntegrityIssueKind::NumberingGap)
        .expect("should detect gap between 표 2 and 표 4");
    assert!(gap.message_ko.contains("표 3"));

    let tbl_audit = report
        .sequence_audits
        .iter()
        .find(|a| a.entity_kind == "표")
        .expect("table sequence audit present");
    assert_eq!(tbl_audit.observed_numbers, vec![1, 2, 4]);
    assert_eq!(tbl_audit.missing_numbers, vec![3]);

    // Dangling citation to non-existent 표 9
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::DanglingTableCitation)
    );
}

// ----------------------------------------------------------------------------
// 12. Ref Graph: Circular Cross-Reference Detection (Tarjan SCC)
// ----------------------------------------------------------------------------
#[test]
fn test_ref_graph_circular_cross_reference_detection() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = vec![
        Paragraph {
            runs: vec![
                make_bookmark("bm_alpha"),
                Run::text(0, "Alpha 절은 "),
                make_hyperlink("#bm_beta", "Beta 절"),
                Run::text(0, "을 참조한다."),
            ],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![
                make_bookmark("bm_beta"),
                Run::text(0, "Beta 절은 "),
                make_hyperlink("#bm_gamma", "Gamma 절"),
                Run::text(0, "을 참조한다."),
            ],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![
                make_bookmark("bm_gamma"),
                Run::text(0, "Gamma 절은 다시 "),
                make_hyperlink("#bm_alpha", "Alpha 절"),
                Run::text(0, "을 참조한다."),
            ],
            ..Paragraph::default()
        },
    ];

    let report = analyze_reference_integrity(&doc, &RefIntegrityConfig::default());

    assert_eq!(report.cycle_count, 1);
    let cycle_issue = report
        .issues
        .iter()
        .find(|i| i.kind == IntegrityIssueKind::CircularCrossReference)
        .expect("3-node circular cross-reference must be detected");
    assert_eq!(cycle_issue.severity, IntegritySeverity::Error);
    assert!(cycle_issue.cycle_path.len() >= 4); // A -> B -> C -> A
    assert_eq!(
        cycle_issue.cycle_path.first(),
        cycle_issue.cycle_path.last()
    );
}

// ----------------------------------------------------------------------------
// 13. Ref Graph: Orphaned Footnotes, BinData Missing/Unused & Heading Skips
// ----------------------------------------------------------------------------
#[test]
fn test_ref_graph_orphaned_footnotes_and_bindata_integrity() {
    let mut doc = Document::new_blank();

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0, // H1
        ..ParaShape::default()
    });
    let h3_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 2, // H3 (skips H2!)
        ..ParaShape::default()
    });

    // BinData #10 is unused; Picture references missing BinData #99
    doc.doc_info.bin_data.push(BinDataItem {
        id: 10,
        name: "unused_logo".to_string(),
        ext: "png".to_string(),
        data: vec![1, 2, 3, 4],
    });

    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(h1_ps, 0, "1. 대제목"),
        Paragraph::styled_text(h3_ps, 0, "1.1.1 건너뛴 소제목"),
        Paragraph {
            runs: vec![
                Run::text(0, "본문 내용"),
                make_footnote(1, false, "정상 각주 내용입니다."),
                make_footnote(3, false, ""), // empty orphaned footnote + gap (missing #2)
            ],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![make_picture(99, "그림 1 깨진 이미지")],
            ..Paragraph::default()
        },
        Paragraph::from_text("그림 1을 참고한다."),
    ];

    let report = analyze_reference_integrity(&doc, &RefIntegrityConfig::default());

    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::OrphanedFootnote)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::MissingBinDataAsset)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::UnusedBinDataAsset)
    );
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.kind == IntegrityIssueKind::HeadingLevelSkip)
    );
    assert!(
        report
            .sequence_audits
            .iter()
            .any(|a| a.entity_kind == "각주" && a.missing_numbers == vec![2])
    );
}

// ----------------------------------------------------------------------------
// 14. Compliance Policy: PII, Secrets, Macros/OLE & External Links
// ----------------------------------------------------------------------------
#[test]
fn test_compliance_policy_pii_secrets_macros_and_external_links() {
    let mut doc = doc_from_paragraphs(
        "보안 점검 대상 문서",
        "홍길동",
        &[
            "담당자 연락처: 010-1234-5678 / 이메일: admin@example.com",
            "임시 AWS 키: AKIAIOSFODNN7EXAMPLE99 및 api_key=super_secret_token_value",
            "외부 참고 사이트: https://untrusted-vendor.example.org/download",
        ],
    );
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "payload".to_string(),
        ext: "ole".to_string(),
        data: vec![0xD0, 0xCF, 0x11, 0xE0],
    });
    doc.unsupported_elements
        .push("Embedded VBA Macro stream".to_string());

    let policy = CompliancePolicy::strict_zero_leak();
    let report = evaluate_compliance(&doc, &policy, &ComplianceAuditContext::default());

    assert!(!report.passed);
    assert!(report.error_count >= 4);
    assert!(report.weighted_score < 40.0);
    assert!(report.violations.iter().any(|v| v.rule_id == "ZLK-PII-001"));
    assert!(report.violations.iter().any(|v| v.rule_id == "ZLK-SEC-001"));
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "ZLK-MACRO-001")
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "ZLK-LINK-001")
    );
}

// ----------------------------------------------------------------------------
// 15. Compliance Policy: Forbidden Fonts, Metadata, WCAG Contrast & Alt-Text
// ----------------------------------------------------------------------------
#[test]
fn test_compliance_policy_fonts_metadata_wcag_contrast_and_alt_text() {
    let mut doc = Document::new_blank();
    // Missing title & author metadata intentionally
    doc.doc_info.fonts.push(FontFace::new(2, "윤고딕 320"));

    // Very low-contrast light gray text (#DDDDDD) on white background (~1.36:1 < 4.5:1)
    let low_contrast_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(10.0),
        text_color: ColorRef::rgb(221, 221, 221),
        ..CharShape::default()
    });
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "diagram".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G'],
    });

    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(0, low_contrast_cs, "저대비 회색 본문 텍스트"),
        Paragraph {
            runs: vec![make_picture(1, "")], // missing alt_text!
            ..Paragraph::default()
        },
        Paragraph::from_text("그림 1은 시스템 개요를 보여준다."),
    ];

    let policy = CompliancePolicy::enterprise_standard();
    let report = evaluate_compliance(&doc, &policy, &ComplianceAuditContext::default());

    assert!(!report.passed);
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "COMP-FONT-001")
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "COMP-META-001")
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "COMP-A11Y-001")
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| v.rule_id == "COMP-A11Y-002")
    );
}

// ----------------------------------------------------------------------------
// 16. Korean Public-Sector (`공문서`) Hierarchy & Policy JSON Roundtrip/Merge
// ----------------------------------------------------------------------------
#[test]
fn test_compliance_korean_public_sector_heading_hierarchy_and_json_roundtrip() {
    // Verify level parser across all 8 official Korean public-sector levels
    assert_eq!(
        detect_korean_gongmunseo_level("1. 추진 배경").map(|x| x.0),
        Some(1)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("가. 세부 목표").map(|x| x.0),
        Some(2)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("1) 항목 A").map(|x| x.0),
        Some(3)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("가) 세부 A").map(|x| x.0),
        Some(4)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("(1) 하위 항목").map(|x| x.0),
        Some(5)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("(가) 세세부").map(|x| x.0),
        Some(6)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("① 원문자 숫자").map(|x| x.0),
        Some(7)
    );
    assert_eq!(
        detect_korean_gongmunseo_level("㉮ 원문자 한글").map(|x| x.0),
        Some(8)
    );

    // Compliant Korean public-sector document
    let mut good_doc = doc_from_paragraphs(
        "2026년 전자문서 표준화 추진계획",
        "디지털정부국",
        &[
            "1. 추진 배경",
            "가. 대국민 문서 접근성 강화",
            "1) 표준 글꼴 및 명도 대비 준수",
            "가) 공공기관 공식 배포 안내: https://www.mois.go.kr/guide",
            "2. 향후 일정",
        ],
    );
    good_doc.summary.subject = "전자문서 표준화".to_string();

    // Non-compliant document skipping from `1.` straight to `(1)` (level 1 -> level 5)
    let mut bad_doc = doc_from_paragraphs(
        "계층 위반 공문서",
        "디지털정부국",
        &["1. 추진 배경", "(1) 중간 계층(가., 1), 가))을 건너뛴 항목"],
    );
    bad_doc.summary.subject = "테스트".to_string();

    let pub_policy = CompliancePolicy::korean_public_sector();
    // Declarative JSON round-trip
    let json = pub_policy.to_json_pretty().expect("serialize policy JSON");
    let parsed = CompliancePolicy::from_json(&json).expect("deserialize policy JSON");
    assert_eq!(parsed.policy_id, pub_policy.policy_id);
    assert_eq!(parsed.rules.len(), pub_policy.rules.len());

    // Composable policy merge
    let merged = pub_policy.merge(&CompliancePolicy::accessibility_wcag_aa());
    assert!(merged.rules.len() > pub_policy.rules.len());

    let good_rep = evaluate_compliance(&good_doc, &parsed, &ComplianceAuditContext::default());
    let bad_rep = evaluate_compliance(&bad_doc, &parsed, &ComplianceAuditContext::default());

    assert!(
        good_rep.passed,
        "good public-sector doc should pass; violations={:?}",
        good_rep.violations
    );
    assert!(
        bad_rep
            .violations
            .iter()
            .any(|v| v.rule_id == "PUB-STRUCT-001")
    );
    assert!(good_rep.weighted_score > bad_rep.weighted_score);
}

// ----------------------------------------------------------------------------
// 17. SARIF 2.1.0 Audit Export Schema Verification
// ----------------------------------------------------------------------------
#[test]
fn test_compliance_sarif_2_1_0_schema_export() {
    let mut doc = doc_from_paragraphs(
        "",
        "테스터",
        &["민감 정보 테스트: token ghp_1234567890abcdefghijklmno"],
    );
    doc.doc_info.fonts.push(FontFace::new(2, "산돌고딕Neo1"));

    let engine = AnalyticsProEngine::new(DocumentAnalyticsConfig::default())
        .with_document_uri("reports/audit_2026.hwpx")
        .with_raw_file_size(30 * 1024 * 1024); // exceeds 25 MiB enterprise limit

    let full_report = engine.analyze(&doc);
    let sarif_str = full_report
        .to_sarif_json()
        .expect("compliance enabled -> SARIF present");
    let sarif: Value = serde_json::from_str(&sarif_str).expect("valid SARIF JSON");

    assert_eq!(sarif["$schema"], SARIF_SCHEMA_URI);
    assert_eq!(sarif["version"], "2.1.0");
    let run = &sarif["runs"][0];
    assert_eq!(run["tool"]["driver"]["name"], "hwp2x-analytics-pro");
    assert!(
        run["tool"]["driver"]["rules"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );

    let results = run["results"].as_array().expect("SARIF results array");
    assert!(results.len() >= 3);
    assert!(results.iter().any(|r| r["ruleId"] == "COMP-SIZE-001"));
    assert!(results.iter().any(|r| r["ruleId"] == "COMP-FONT-001"));
    assert!(results.iter().any(|r| r["ruleId"] == "COMP-SEC-001"));
    assert_eq!(
        results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
        "reports/audit_2026.hwpx"
    );
    assert_eq!(run["properties"]["passed"], false);
}

// ----------------------------------------------------------------------------
// 18. Empty / Edge Documents, Sample Demo, Lossless Script Flag & Delta Report
// ----------------------------------------------------------------------------
#[test]
fn test_empty_and_edge_case_documents_and_engine_orchestration_delta() {
    // 1. Completely empty document must not panic, NaN, or divide by zero
    let empty_doc = Document::new_blank();
    let engine = AnalyticsProEngine::with_default_config();
    let empty_rep = engine.analyze(&empty_doc);

    assert_eq!(
        empty_rep.readability.language_profile,
        LanguageProfile::Empty
    );
    assert_eq!(empty_rep.readability.sentences.sentence_count, 0);
    assert_eq!(empty_rep.readability.manuscript.manuscript_cells_exact, 0);
    assert!(empty_rep.summary.selected_sentences.is_empty());
    assert!(empty_rep.dashboard.overall_health_score.is_finite());

    // 2. Sample demo document end-to-end orchestration + Markdown & JSON output
    let mut demo = Document::sample_demo();
    demo.sections[0]
        .paragraphs
        .push(Paragraph::with_equation(EquationObject::new("E = mc^2")));
    let demo_rep = engine.analyze(&demo);
    assert!(demo_rep.readability.characters.hangul_syllables > 0);
    assert!(!demo_rep.summary.selected_sentences.is_empty());
    let md = demo_rep.to_markdown_summary();
    assert!(md.contains("Document Analytics Pro Report"));
    assert!(demo_rep.to_json_pretty().is_ok());

    // 3. Lossless FileHeader::FLAG_SCRIPT detection
    let mut lossless = DocumentLossless::from_document(doc_from_paragraphs(
        "정상 문서",
        "작성자",
        &["본 문서는 정상적인 한국어 보고서입니다."],
    ));
    let before_rep = engine.analyze_lossless(&lossless);
    assert_eq!(before_rep.dashboard.compliance_passed, Some(true));

    lossless.file_header.set_flag(FileHeader::FLAG_SCRIPT, true);
    let after_rep = engine.analyze_lossless(&lossless);
    assert_eq!(after_rep.dashboard.compliance_passed, Some(false));
    assert!(after_rep.compliance.as_ref().is_some_and(|c| {
        c.violations
            .iter()
            .any(|v| v.rule_id == "COMP-HEADER-SCRIPT")
    }));

    // 4. Revision comparison delta
    let delta = AnalyticsProEngine::compare_reports(&after_rep, &before_rep);
    assert!(delta.improved);
    assert!(delta.compliance_violations_delta < 0);
}

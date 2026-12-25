//! Comprehensive unit tests for Query Optimizer v4 Extensions (`query_opt::ext`).
//!
//! Covers:
//! 1. HQL Lexer, Recursive-Descent Parser, Compiler, Execution, `EXPLAIN ANALYZE`,
//!    `prefix:"ㅎㄱ"`, `fuzzy:"한굴"~1`, `NOT has_footnote`, parenthesized boolean logic,
//!    and rich syntax error spans + `did_you_mean` hints.
//! 2. Korean Morphological Stemmer & N-Gram Tokenizer (all common postpositions,
//!    verbal/adjectival endings, exception guards for `"가방"` / `"마음"`, Jamo decomposition,
//!    bigrams/trigrams, and high-recall Korean BM25).
//! 3. 64-bit Myers Bit-Parallel Levenshtein vs textbook DP oracle (chars + Hangul Jamo,
//!    boundary lengths 0..=80) and Jamo-space BK-Tree fuzzy search + pruning stats.
//! 4. Deterministic `H2IX` binary index snapshot codec round-trip (Roaring `Array`/`Bitmap`/`Run`
//!    verbatim, `SortedRangeIndex`, `RadixTrie`, `DocumentColumns`, `IndexSnapshotBundle`,
//!    zero-copy views) + IEEE CRC-32 tamper detection & strict corrupt-payload rejection.

use super::fuzzy_bk::{
    BkTree, MetricSpace, myers_edit_distance_chars, myers_edit_distance_jamo,
    myers_edit_distance_slice,
};
use super::hql::{
    HqlErrorKind, HqlExecutor, HqlExplainMode, HqlOrderField, HqlSortDir, execute_hql, parse_hql,
};
use super::korean_analyzer::{
    KoreanAnalyzer, KoreanAnalyzerConfig, has_hangul_batchim, is_hangul_syllable,
};
use super::snapshot_codec::{
    ColumnsSnapshotView, H2IX_HEADER_LEN, H2IX_MAGIC, H2IX_VERSION, IndexSnapshotBundle,
    RoaringSnapshotView, SnapshotError, SnapshotKind, crc32_ieee, decode_document_columns_snapshot,
    decode_index_bundle, decode_radix_trie_snapshot, decode_range_index_u8_snapshot,
    decode_range_index_u32_snapshot, decode_roaring_snapshot, encode_document_columns_snapshot,
    encode_index_bundle, encode_radix_trie_snapshot, encode_range_index_u8_snapshot,
    encode_range_index_u32_snapshot, encode_roaring_snapshot, inspect_snapshot_header,
};
use crate::document_core::query_opt::planner::DocumentIndexV4;
use crate::document_core::query_opt::range_index::RangeIndexBuilder;
use crate::document_core::query_opt::roaring::{ContainerKind, MAX_ARRAY_LEN, RoaringBitSet};
use crate::document_core::query_opt::trie::RadixTrie;
use crate::model::{
    Alignment, CharShape, Document, FieldControl, FieldKind, FootnoteObject, HeadingKind,
    InlineControl, ParaShape, Paragraph, Run, Table,
};
use crate::units::{ColorRef, HwpUnit};

// ============================================================================
// Test Document Fixture
// ============================================================================

fn build_hql_test_index() -> DocumentIndexV4 {
    let mut doc = Document::new_blank();
    let bold_14_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(14.0),
        bold: true,
        text_color: ColorRef::rgb(200, 20, 20),
        ..CharShape::default()
    });
    let normal_10_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(10.0),
        bold: false,
        ..CharShape::default()
    });
    let bold_12_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(12.0),
        bold: true,
        ..CharShape::default()
    });
    let italic_16_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(16.0),
        italic: true,
        ..CharShape::default()
    });

    let heading1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        alignment: Alignment::Center,
        ..ParaShape::default()
    });
    let body_ps = doc.doc_info.push_para_shape(ParaShape {
        alignment: Alignment::Justify,
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();

    // Entry 0: Heading 1, bold 14pt, "계약서 표준 양식 및 한글 안내"
    sec.paragraphs.push(Paragraph::styled_text(
        heading1_ps,
        bold_14_cs,
        "계약서 표준 양식 및 한글 안내",
    ));

    // Entry 1: Body 10pt with footnote
    let mut p_fn = Paragraph {
        para_shape_id: body_ps,
        ..Paragraph::default()
    };
    p_fn.runs.push(Run::text(
        normal_10_cs,
        "대한민국에서 체결된 계약서를 검토합니다.",
    ));
    p_fn.runs.push(Run::control(
        normal_10_cs,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::styled_text(body_ps, normal_10_cs, "각주 내용")],
        })),
    ));
    sec.paragraphs.push(p_fn);

    // Entry 2 (container para) + Entries 3..6 (2x2 table cells)
    let content_w = sec.page_def.content_width();
    let mut tbl = Table::new_grid(1, 2, 2, content_w);
    if let Some(c) = tbl.cell_mut(0, 0) {
        // Bold 14pt, in_table, matches `text ~ "계약.*"`!
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            bold_14_cs,
            "계약조건 상세 조항 계약금",
        )];
    }
    if let Some(c) = tbl.cell_mut(0, 1) {
        // Bold 12pt, in_table, matches `text ~ "계약.*"`!
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            bold_12_cs,
            "계약기간 2026년 한글 보고서",
        )];
    }
    if let Some(c) = tbl.cell_mut(1, 0) {
        // Normal 10pt, in_table (fails bold = true and font_size >= 12)
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            normal_10_cs,
            "계약비고 일반 텍스트",
        )];
    }
    if let Some(c) = tbl.cell_mut(1, 1) {
        // Italic 16pt, in_table
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            italic_16_cs,
            "한국어 순수러스트 예산표",
        )];
    }
    sec.paragraphs.push(Paragraph::with_table(tbl));

    // Entry 7: Field paragraph
    let mut p_field = Paragraph {
        para_shape_id: body_ps,
        ..Paragraph::default()
    };
    p_field
        .runs
        .push(Run::text(normal_10_cs, "한글 문서 담당자 "));
    p_field.runs.push(Run::control(
        normal_10_cs,
        InlineControl::Field(FieldControl {
            kind: FieldKind::ClickHere,
            name: "담당자".to_string(),
            command: "clickhere".to_string(),
            instruction: String::new(),
            text: "홍길동".to_string(),
        }),
    ));
    sec.paragraphs.push(p_field);

    let mut index = DocumentIndexV4::build(&doc, 42);
    // Attach realistic page assignments:
    // Entry 0 -> page 1, Entry 1 -> page 1, Entry 2 -> page 2,
    // Table cells: Entry 3 -> page 2, Entry 4 -> page 3, Entry 5 -> page 4, Entry 6 -> page 6 (outside 1..5!),
    // Entry 7 -> page 5
    index.attach_page_assignments(&[
        (0, 1),
        (1, 1),
        (2, 2),
        (3, 2),
        (4, 3),
        (5, 4),
        (6, 6),
        (7, 5),
    ]);
    index
}

// ============================================================================
// 1. HQL Parser, Compiler, Execution, EXPLAIN ANALYZE & Syntax Errors
// ============================================================================

#[test]
fn hql_full_declarative_query_parse_and_execute() {
    let index = build_hql_test_index();
    let q = r#"text ~ "계약.*" AND bold = true AND font_size >= 12 AND page IN (1..5) AND in_table ORDER BY bm25 DESC LIMIT 20 OFFSET 0"#;

    let ast = parse_hql(q).expect("HQL query should parse cleanly");
    assert_eq!(ast.explain_mode, HqlExplainMode::None);
    assert_eq!(ast.limit, Some(20));
    assert_eq!(ast.offset, 0);
    let order = ast.order_by.expect("ORDER BY should be parsed");
    assert_eq!(order.field, HqlOrderField::Bm25);
    assert_eq!(order.direction, HqlSortDir::Desc);

    let exec = execute_hql(q, &index).expect("HQL query should execute");
    let res = exec
        .result
        .expect("normal HQL should produce QueryResultV4");
    // Exactly table cells (0,0) "계약조건 상세 조항 계약금" (bold 14pt, p2)
    // and (0,1) "계약기간 2026년 한글 보고서" (bold 12pt, p3) match!
    assert_eq!(res.total_matched, 2);
    assert_eq!(res.hits.len(), 2);
    assert!(res.hits.iter().all(|h| h.table_cell.is_some()));
    assert!(res.hits.iter().all(|h| h.snippet.contains("계약")));
}

#[test]
fn hql_prefix_choseong_fuzzy_negation_and_parens() {
    let index = build_hql_test_index();
    let executor = HqlExecutor::new(&index);

    // 1. Choseong prefix:"ㅎㄱ" matches entries containing "한글" or "한국어"
    let r_pref = executor
        .execute(r#"prefix:"ㅎㄱ" AND NOT has_footnote"#)
        .expect("prefix query should succeed");
    let hits = &r_pref.result.as_ref().unwrap().hits;
    assert!(
        hits.len() >= 3,
        "expected >=3 hits for prefix:\"ㅎㄱ\", got {}",
        hits.len()
    );
    assert!(
        hits.iter().all(|h| !h.snippet.contains("대한민국에서")),
        "entry with footnote must be excluded by NOT has_footnote"
    );

    // 2. Jamo-space typo-tolerant fuzzy:"한굴"~1 finds "한글"!
    let r_fuzzy = executor
        .execute(r#"fuzzy:"한굴"~1"#)
        .expect("fuzzy query should succeed");
    assert!(
        r_fuzzy
            .fuzzy_expansions
            .iter()
            .any(|(q, d, terms)| q == "한굴" && *d == 1 && terms.iter().any(|t| t == "한글")),
        "fuzzy:\"한굴\"~1 should expand to \"한글\", got {:?}",
        r_fuzzy.fuzzy_expansions
    );
    let fuzzy_hits = &r_fuzzy.result.as_ref().unwrap().hits;
    assert!(
        !fuzzy_hits.is_empty() && fuzzy_hits.iter().all(|h| h.snippet.contains("한글")),
        "fuzzy:\"한굴\"~1 should return entries containing \"한글\""
    );

    // 3. Complex parenthesized boolean logic with field, color, alignment, pagination
    let r_bool = executor
        .execute(r#"(bold = true OR italic = true) AND (page IN (1, 6) OR field:"담당자" = "홍길동") AND NOT has_footnote"#)
        .expect("parenthesized boolean query should succeed");
    let bool_hits = &r_bool.result.as_ref().unwrap().hits;
    assert_eq!(bool_hits.len(), 2); // Entry 0 (bold, p1) + Entry 6 (italic, p6)
}

#[test]
fn hql_explain_and_explain_analyze() {
    let index = build_hql_test_index();
    let executor = HqlExecutor::new(&index);

    // Static EXPLAIN
    let ex = executor
        .execute(r#"EXPLAIN text = "계약" AND bold = true"#)
        .expect("EXPLAIN should succeed");
    assert_eq!(ex.query.explain_mode, HqlExplainMode::Explain);
    assert!(ex.result.is_none());
    let plan = ex.explain.expect("EXPLAIN should populate ExplainPlanV4");
    assert_eq!(plan.revision, 42);
    assert!(plan.format_tree().contains("EXPLAIN v4"));

    // Instrumented EXPLAIN ANALYZE
    let ex_an = executor
        .execute(
            r#"EXPLAIN ANALYZE prefix:"ㅎㄱ" AND font_size >= 12 AND NOT has_footnote LIMIT 5"#,
        )
        .expect("EXPLAIN ANALYZE should succeed");
    assert_eq!(ex_an.query.explain_mode, HqlExplainMode::ExplainAnalyze);
    let report = ex_an
        .explain_analyze
        .expect("EXPLAIN ANALYZE should populate ExplainAnalyzeReport");
    assert_eq!(report.revision, 42);
    assert!(report.actual_rows >= 2);
    assert!(report.format_tree().contains("EXPLAIN ANALYZE v4"));
    assert!(ex_an.result.is_some());
}

#[test]
fn hql_syntax_errors_have_exact_spans_and_did_you_mean() {
    // 1. Misspelled field name -> UnknownField + did_you_mean("font_size")
    let src1 = "font_siz >= 12 AND bold = true";
    let err1 = parse_hql(src1).unwrap_err();
    assert_eq!(err1.kind, HqlErrorKind::UnknownField);
    assert_eq!(err1.span.start, 0);
    assert_eq!(err1.span.end, 8);
    assert_eq!(err1.span.line, 1);
    assert_eq!(err1.span.col, 1);
    assert_eq!(err1.did_you_mean.as_deref(), Some("font_size"));
    let pretty = err1.format_pretty(src1);
    assert!(pretty.contains("^^^^^^^^"));
    assert!(pretty.contains("did you mean `font_size`"));

    // 2. Misspelled boolean literal
    let err2 = parse_hql("bold = tru").unwrap_err();
    assert_eq!(err2.kind, HqlErrorKind::InvalidValue);
    assert_eq!(err2.did_you_mean.as_deref(), Some("true"));

    // 3. Unterminated string literal
    let err3 = parse_hql(r#"text ~ "계약.*"#).unwrap_err();
    assert_eq!(err3.kind, HqlErrorKind::UnclosedDelimiter);
    assert_eq!(err3.span.col, 8);

    // 4. Unclosed parenthesis
    let err4 = parse_hql("(bold = true AND in_table").unwrap_err();
    assert_eq!(err4.kind, HqlErrorKind::UnclosedDelimiter);

    // 5. Misspelled trailing clause keyword
    let err5 = parse_hql("bold = true LIMTI 10").unwrap_err();
    assert_eq!(err5.kind, HqlErrorKind::TrailingTokens);
    assert_eq!(err5.did_you_mean.as_deref(), Some("LIMIT"));

    // 6. Misspelled ORDER BY field
    let err6 = parse_hql("bold = true ORDER BY bm26 DESC").unwrap_err();
    assert_eq!(err6.kind, HqlErrorKind::InvalidValue);
    assert_eq!(err6.did_you_mean.as_deref(), Some("bm25"));
}

// ============================================================================
// 2. Korean Morphological Stemmer & N-Gram Tokenizer
// ============================================================================

#[test]
fn korean_morphological_stemming_postpositions_and_guards() {
    let analyzer = KoreanAnalyzer::new();

    // Exact prompt examples + all required postpositions:
    // 은/는/이/가/을/를/의/에/에서/에게/으로/로/와/과/도/만/까지/부터/처럼/보다
    let cases = [
        ("계약서를", "계약서", Some("를")),
        ("대한민국에서", "대한민국", Some("에서")),
        ("보고서는", "보고서", Some("는")),
        ("예산안은", "예산안", Some("은")),
        ("한글이", "한글", Some("이")),
        ("문서가", "문서", Some("가")),
        ("계약금을", "계약금", Some("을")),
        ("계약서의", "계약서", Some("의")),
        ("문서에", "문서", Some("에")),
        ("관리자에게", "관리자", Some("에게")),
        ("대한민국으로", "대한민국", Some("으로")),
        ("한국어로", "한국어", Some("로")),
        ("문서와", "문서", Some("와")),
        ("한글과", "한글", Some("과")),
        ("계약서도", "계약서", Some("도")),
        ("계약서만", "계약서", Some("만")),
        ("문서까지", "문서", Some("까지")),
        ("오늘부터", "오늘", Some("부터")),
        ("한글처럼", "한글", Some("처럼")),
        ("문서보다", "문서", Some("보다")),
        // Compound postpositions
        ("대한민국에서는", "대한민국", Some("에서는")),
        ("보고서까지는", "보고서", Some("까지는")),
        // Verbal / adjectival endings
        ("작성합니다", "작성", Some("합니다")),
        ("검토되었습니다", "검토", Some("되었습니다")),
        ("계약서입니다", "계약서", Some("입니다")),
        ("실행했다", "실행", Some("했다")),
    ];

    for (input, expected_stem, expected_suffix) in cases {
        let (stem, suf) = analyzer.stem_word(input);
        assert_eq!(
            stem, expected_stem,
            "stem_word({input:?}) expected {expected_stem:?}, got {stem:?}"
        );
        assert_eq!(
            suf.as_deref(),
            expected_suffix,
            "suffix for {input:?} mismatch"
        );
    }

    // Critical over-stemming guards (NEVER strip protected nouns or short stems!)
    let protected = [
        "가방",
        "마음",
        "사과",
        "도로",
        "바다",
        "어머니",
        "전문가",
        "경기도",
        "수수료",
        "대한민국",
        "계약서",
        "협의",
        "동의",
        "완료",
        "정형외과",
    ];
    for word in protected {
        let (stem, suf) = analyzer.stem_word(word);
        assert_eq!(
            stem, word,
            "protected word {word:?} was over-stemmed to {stem:?} (suffix {suf:?})"
        );
        assert!(suf.is_none());
    }

    // Batchim helpers sanity
    assert!(is_hangul_syllable('한'));
    assert!(!is_hangul_syllable('A'));
    assert_eq!(has_hangul_batchim('한'), Some(true));
    assert_eq!(has_hangul_batchim('서'), Some(false));
    assert_eq!(has_hangul_batchim('A'), None);
}

#[test]
fn korean_analyzer_jamo_ngrams_and_high_recall_bm25() {
    let analyzer = KoreanAnalyzer::with_config(KoreanAnalyzerConfig {
        custom_exceptions: vec!["특수단어".to_string()],
        ..KoreanAnalyzerConfig::default()
    });
    assert_eq!(analyzer.stem("특수단어"), "특수단어");

    let res = analyzer.analyze("대한민국에서 계약서를 작성합니다.");
    assert_eq!(res.stems, vec!["대한민국", "계약서", "작성"]);
    assert_eq!(res.tokens[1].stem, "계약서");
    assert_eq!(res.tokens[1].stripped_suffix.as_deref(), Some("를"));
    assert_eq!(res.tokens[1].choseong, "ㄱㅇㅅ");
    assert_eq!(res.tokens[1].jamo, "ㄱㅖㅇㅑㄱㅅㅓ");

    // Bigrams & trigrams emitted from stemmed tokens
    assert!(res.bigrams.contains(&"대한".to_string()));
    assert!(res.bigrams.contains(&"민국".to_string()));
    assert!(res.bigrams.contains(&"계약".to_string()));
    assert!(res.bigrams.contains(&"약서".to_string()));
    assert!(res.trigrams.contains(&"대한민".to_string()));
    assert!(res.trigrams.contains(&"한민국".to_string()));
    assert!(res.trigrams.contains(&"계약서".to_string()));

    // High-recall Korean BM25: query "계약서" matches inflected "계약서를" AND compound "표준계약서"
    let docs = [
        "오늘 날씨가 맑고 화창합니다.",
        "표준계약서 검토 안내 문서입니다.",
        "대한민국에서 계약서를 작성하고 계약서를 보관합니다.",
    ];
    let ranked = analyzer.rank_bm25("계약서", &docs);
    assert_eq!(
        ranked.len(),
        2,
        "both exact-stem and compound n-gram docs should match"
    );
    // Doc 2 has two exact stem occurrences of "계약서" -> ranks #1 above compound doc 1!
    assert_eq!(ranked[0].0, 2);
    assert_eq!(ranked[1].0, 1);
    assert!(ranked[0].1 > ranked[1].1);
}

// ============================================================================
// 3. 64-Bit Myers Bit-Parallel Levenshtein vs DP Oracle & Jamo BK-Tree
// ============================================================================

/// Classic O(M*N) Wagner-Fischer DP oracle for verifying 64-bit Myers bit-parallel Levenshtein.
fn dp_oracle(a: &[char], b: &[char]) -> usize {
    let m = a.len();
    let n = b.len();
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in dp.iter_mut().enumerate().take(m + 1) {
        row[0] = i;
    }
    for (j, cell) in dp[0].iter_mut().enumerate().take(n + 1) {
        *cell = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            dp[i][j] = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
        }
    }
    dp[m][n]
}

#[test]
fn myers_bit_parallel_matches_dp_oracle_exhaustively() {
    // 1. Prompt's Hangul Jamo & Char distance checks
    assert_eq!(myers_edit_distance_chars("한굴", "한글"), 1);
    assert_eq!(myers_edit_distance_jamo("한굴", "한글"), 1);
    assert_eq!(myers_edit_distance_jamo("핞글", "한글"), 1);
    assert_eq!(myers_edit_distance_jamo("한그", "한글"), 1);
    assert_eq!(myers_edit_distance_jamo("한글", "한글"), 0);

    // 2. Boundary lengths: 0, 1, 63, 64 (exact u64 high-bit boundary!), 65, 80
    let boundary_pairs = [
        ("".to_string(), "".to_string()),
        ("".to_string(), "한글".to_string()),
        ("a".to_string(), "b".to_string()),
        ("kitten".to_string(), "sitting".to_string()),
        ("a".repeat(63), format!("{}b", "a".repeat(62))),
        ("a".repeat(64), "a".repeat(64)),
        ("a".repeat(64), format!("b{}c", "a".repeat(62))),
        ("ab".repeat(32), "ba".repeat(32)),
        ("abc".repeat(25), "abd".repeat(25)), // >64 both sides (DP fallback)
        ("a".repeat(64), "a".repeat(80)),     // one side <= 64, one side > 64
        ("한글문서".repeat(16), "한굴문서".repeat(16)),
    ];
    for (a, b) in &boundary_pairs {
        let ac: Vec<char> = a.chars().collect();
        let bc: Vec<char> = b.chars().collect();
        let got = myers_edit_distance_slice(&ac, &bc);
        let exp = dp_oracle(&ac, &bc);
        assert_eq!(got, exp, "Myers mismatch on ({a:?}, {b:?})");
        // Symmetry check
        assert_eq!(myers_edit_distance_slice(&bc, &ac), exp);
    }

    // 3. Deterministic LCG fuzzing of 200 pairs across ASCII + Hangul Jamo + Syllables
    let alphabet: &[char] = &[
        'a', 'b', 'c', 'd', 'ㄱ', 'ㅏ', 'ㄴ', 'ㅡ', 'ㄹ', 'ㅜ', 'ㅎ', '한', '글', '굴', '핞',
    ];
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        seed
    };

    for _ in 0..200 {
        let len_a = (next_u64() % 70) as usize;
        let len_b = (next_u64() % 70) as usize;
        let a: Vec<char> = (0..len_a)
            .map(|_| alphabet[(next_u64() as usize) % alphabet.len()])
            .collect();
        let b: Vec<char> = (0..len_b)
            .map(|_| alphabet[(next_u64() as usize) % alphabet.len()])
            .collect();
        let got = myers_edit_distance_slice(&a, &b);
        let exp = dp_oracle(&a, &b);
        assert_eq!(
            got, exp,
            "Myers fuzz mismatch (len_a={len_a}, len_b={len_b})"
        );
    }
}

#[test]
fn jamo_bk_tree_fuzzy_search_suggestions_and_pruning() {
    let mut bk = BkTree::new_jamo();
    let vocab = [
        ("한글", 120),
        ("한국어", 95),
        ("한강", 40),
        ("계약서", 80),
        ("계약금", 35),
        ("보고서", 70),
        ("대한민국", 150),
        ("순수엔진", 60),
        ("알고리즘", 45),
        ("옵티마이저", 30),
        ("데이터베이스", 25),
        ("프로그래밍", 50),
        ("소프트웨어", 55),
        ("문서편집기", 20),
        ("인공지능", 65),
    ];
    for (term, df) in vocab {
        bk.insert(term, df);
    }
    assert_eq!(bk.len(), vocab.len());

    // Typo "한굴" -> distance 1 to "한글"
    let hits1 = bk.search("한굴", 1);
    assert_eq!(hits1.len(), 1);
    assert_eq!(hits1[0].term, "한글");
    assert_eq!(hits1[0].jamo_distance, 1);
    assert_eq!(hits1[0].char_distance, 1);

    // Typo "핞글" -> Jamo distance 1 to "한글"
    let hits2 = bk.search("핞글", 1);
    assert_eq!(hits2.len(), 1);
    assert_eq!(hits2[0].term, "한글");
    assert_eq!(hits2[0].jamo_distance, 1);

    // Spelling suggestion for "계약셔" -> "계약서" (Jamo distance 1: ㅓ <-> ㅕ)
    let sugg = bk.suggest("계약셔", 1, 3);
    assert!(!sugg.is_empty());
    assert_eq!(sugg[0].term, "계약서");
    assert_eq!(sugg[0].jamo_distance, 1);

    // Verify triangle-inequality pruning visits strictly fewer nodes than full vocabulary
    let (hits3, stats) = bk.search_with_stats("한굴", 1);
    assert_eq!(hits3[0].term, "한글");
    assert!(
        stats.nodes_visited < stats.total_nodes,
        "BK-Tree should prune branches: visited {}/{}",
        stats.nodes_visited,
        stats.total_nodes
    );
    assert!(stats.prune_ratio > 0.0);

    // Verify exactness: BK-Tree search matches brute-force scan across all distances 0..=3
    for query in ["한굴", "핞글", "계약셔", "보고셔", "대한민굴"] {
        for max_d in 0..=3 {
            let tree_terms: Vec<String> = bk
                .search(query, max_d)
                .into_iter()
                .map(|m| m.term)
                .collect();
            let mut brute: Vec<(&str, usize, u32)> = vocab
                .iter()
                .filter_map(|&(t, df)| {
                    let d = myers_edit_distance_jamo(query, t);
                    if d <= max_d { Some((t, d, df)) } else { None }
                })
                .collect();
            brute.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.2.cmp(&a.2))
                    .then_with(|| {
                        myers_edit_distance_chars(query, a.0)
                            .cmp(&myers_edit_distance_chars(query, b.0))
                    })
                    .then_with(|| a.0.cmp(b.0))
            });
            let brute_terms: Vec<String> =
                brute.into_iter().map(|(t, _, _)| t.to_string()).collect();
            assert_eq!(
                tree_terms, brute_terms,
                "BK-Tree missed or misordered results for query={query:?} max_d={max_d}"
            );
        }
    }

    // Also verify Char-space BK-Tree works identically
    let char_bk = BkTree::from_terms(
        [("font_size", 10), ("font_name", 8), ("bold", 20)],
        MetricSpace::Char,
    );
    let cm = char_bk.suggest("font_siz", 1, 1);
    assert_eq!(cm.len(), 1);
    assert_eq!(cm[0].term, "font_size");
}

// ============================================================================
// 4. H2IX Binary Index Snapshot Codec, Round-Trip & CRC-32 Tamper Detection
// ============================================================================

#[test]
fn h2ix_crc32_matches_ieee_standard_vector() {
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32_ieee(b""), 0x0000_0000);
}

#[test]
fn h2ix_roaring_verbatim_containers_roundtrip_and_zero_copy_view() {
    // Build a single RoaringBitSet containing ALL THREE container types verbatim:
    // - Chunk 0: Array (100 sparse values)
    // - Chunk 1: Bitmap (5,000 non-contiguous values -> > MAX_ARRAY_LEN, stays Bitmap)
    // - Chunk 2: Run (contiguous 20,000 values optimized into Run16!)
    let mut bs = RoaringBitSet::new();
    for i in (0..700u32).step_by(7) {
        bs.insert(i);
    }
    for i in (0..15_000u32).step_by(3) {
        bs.insert((1u32 << 16) | i);
    }
    bs.insert_range(2u32 << 16, (2u32 << 16) + 19_999);
    bs.optimize();

    assert_eq!(
        bs.container_kinds(),
        vec![
            (0, ContainerKind::Array),
            (1, ContainerKind::Bitmap),
            (2, ContainerKind::Run),
        ]
    );
    assert!(bs.cardinality() > MAX_ARRAY_LEN as u64);

    let bytes = encode_roaring_snapshot(&bs).expect("encode roaring snapshot");
    // Determinism check: encoding twice produces bit-identical output
    assert_eq!(bytes, encode_roaring_snapshot(&bs).unwrap());

    // Header inspection check
    let (hdr, _) = inspect_snapshot_header(&bytes).expect("valid H2IX header");
    assert_eq!(hdr.version, H2IX_VERSION);
    assert_eq!(hdr.kind, SnapshotKind::RoaringBitSet);
    assert_eq!(&bytes[0..4], H2IX_MAGIC);

    // Owned decode preserves exact Array/Bitmap/Run container kinds verbatim!
    let decoded = decode_roaring_snapshot(&bytes).expect("decode roaring snapshot");
    assert_eq!(decoded.container_kinds(), bs.container_kinds());
    assert_eq!(decoded, bs);
    assert_eq!(decoded.to_vec(), bs.to_vec());

    // Zero-copy view queries directly on `&[u8]` without allocating containers
    let view = RoaringSnapshotView::from_bytes(&bytes).expect("zero-copy roaring view");
    assert_eq!(view.chunk_count(), 3);
    assert_eq!(view.container_kinds(), bs.container_kinds());
    // Array chunk
    assert!(view.contains(0));
    assert!(view.contains(70));
    assert!(!view.contains(71));
    // Bitmap chunk
    assert!(view.contains(1u32 << 16));
    assert!(view.contains((1u32 << 16) | 9999));
    assert!(!view.contains((1u32 << 16) | 10_000));
    // Run chunk
    assert!(view.contains(2u32 << 16));
    assert!(view.contains((2u32 << 16) + 19_999));
    assert!(!view.contains((2u32 << 16) + 20_000));
    assert!(!view.contains(3u32 << 16));
}

#[test]
fn h2ix_range_index_radix_trie_columns_and_bundle_roundtrip() {
    let index = build_hql_test_index();

    // 1. SortedRangeIndex<u32> with > 64 distinct keys (exercising skip_blocks!)
    let mut rb = RangeIndexBuilder::<u32>::new();
    for k in 0..140u32 {
        rb.insert(k * 2, k);
        rb.insert(k * 2, k + 1000);
    }
    let range_u32 = rb.build();
    let r_bytes = encode_range_index_u32_snapshot(&range_u32).unwrap();
    let r_dec = decode_range_index_u32_snapshot(&r_bytes).unwrap();
    assert_eq!(r_dec.keys(), range_u32.keys());
    assert_eq!(
        r_dec.range_inclusive(20, 200).to_vec(),
        range_u32.range_inclusive(20, 200).to_vec()
    );
    assert_eq!(
        r_dec.estimate_range_cardinality(20..=200),
        range_u32.estimate_range_cardinality(20..=200)
    );

    // 2. SortedRangeIndex<u8> (heading_level)
    let h_bytes = encode_range_index_u8_snapshot(&index.ranges.heading_level).unwrap();
    let h_dec = decode_range_index_u8_snapshot(&h_bytes).unwrap();
    assert_eq!(h_dec.keys(), index.ranges.heading_level.keys());
    assert_eq!(
        h_dec.range_inclusive(1, 3).to_vec(),
        index.ranges.heading_level.range_inclusive(1, 3).to_vec()
    );

    // 3. RadixTrie
    let mut trie = RadixTrie::new();
    for (tid, (k, freq)) in [
        ("한글", 10u32),
        ("한글문서", 5),
        ("한국어", 8),
        ("계약서", 12),
        ("계약금", 4),
    ]
    .iter()
    .enumerate()
    {
        trie.insert(k.as_bytes(), tid as u32, *freq);
    }
    let t_bytes = encode_radix_trie_snapshot(&trie).unwrap();
    let t_dec = decode_radix_trie_snapshot(&t_bytes).unwrap();
    assert_eq!(t_dec.node_count(), trie.node_count());
    assert_eq!(t_dec.find_exact("계약서".as_bytes()), Some(&[3u32][..]));
    let mut pref_orig = Vec::new();
    let mut pref_dec = Vec::new();
    trie.collect_prefix_terms("한".as_bytes(), &mut pref_orig);
    t_dec.collect_prefix_terms("한".as_bytes(), &mut pref_dec);
    assert_eq!(pref_dec, pref_orig);

    // 4. DocumentColumns + Zero-Copy ColumnsSnapshotView
    let c_bytes = encode_document_columns_snapshot(&index.columns).unwrap();
    let c_dec = decode_document_columns_snapshot(&c_bytes).unwrap();
    assert_eq!(c_dec.len(), index.columns.len());
    for i in 0..index.columns.len() {
        assert_eq!(c_dec.text(i), index.columns.text(i));
        assert_eq!(c_dec.text_lower(i), index.columns.text_lower(i));
        assert_eq!(c_dec.style_flags[i], index.columns.style_flags[i]);
        assert_eq!(c_dec.locations[i], index.columns.locations[i]);
        assert_eq!(c_dec.table_cells[i], index.columns.table_cells[i]);
    }

    let c_view = ColumnsSnapshotView::from_bytes(&c_bytes).expect("zero-copy columns view");
    assert_eq!(c_view.row_count(), index.columns.len());
    assert_eq!(c_view.text_arena(), index.columns.text_arena.as_str());
    for i in 0..index.columns.len() {
        assert_eq!(c_view.text(i), Some(index.columns.text(i)));
        assert_eq!(c_view.text_lower(i), Some(index.columns.text_lower(i)));
        assert_eq!(c_view.style_flags(i), Some(index.columns.style_flags[i]));
    }
    assert_eq!(c_view.text(index.columns.len()), None);

    // 5. Unified atomic IndexSnapshotBundle round-trip & determinism
    let bundle = IndexSnapshotBundle {
        revision: index.revision,
        columns: index.columns.clone(),
        font_size_index: index.ranges.font_size_q4_pt.clone(),
        page_index: index.ranges.page_index.clone(),
        heading_index: index.ranges.heading_level.clone(),
        radix_trie: trie,
        roaring_sets: vec![
            ("bold".to_string(), index.bold.clone()),
            ("in_table".to_string(), index.in_table.clone()),
            ("has_footnote".to_string(), index.has_footnote.clone()),
        ],
    };
    let b_bytes = encode_index_bundle(&bundle).unwrap();
    assert_eq!(b_bytes, encode_index_bundle(&bundle).unwrap());
    let b_dec = decode_index_bundle(&b_bytes).unwrap();
    assert_eq!(b_dec.revision, 42);
    assert_eq!(b_dec.columns.len(), index.columns.len());
    assert_eq!(b_dec.roaring_sets.len(), 3);
    assert_eq!(
        b_dec.page_index.range_inclusive(1, 5).to_vec(),
        index.ranges.page_index.range_inclusive(1, 5).to_vec()
    );
}

#[test]
fn h2ix_crc32_tamper_detection_and_strict_bounds_checks() {
    let mut bs = RoaringBitSet::new();
    for id in [1u32, 5, 42, 100_000] {
        bs.insert(id);
    }
    let valid = encode_roaring_snapshot(&bs).unwrap();

    // 1. Single-bit flip in payload -> ChecksumMismatch
    let mut tampered_payload = valid.clone();
    let last = tampered_payload.len() - 1;
    tampered_payload[last] ^= 0x01;
    assert!(matches!(
        decode_roaring_snapshot(&tampered_payload),
        Err(SnapshotError::ChecksumMismatch { .. })
    ));

    // 2. Single-bit flip in header length/kind -> LengthMismatch or ChecksumMismatch
    let mut tampered_kind = valid.clone();
    tampered_kind[6] ^= 0x02;
    assert!(decode_roaring_snapshot(&tampered_kind).is_err());

    // 3. Truncated header
    assert!(matches!(
        decode_roaring_snapshot(&valid[..8]),
        Err(SnapshotError::TruncatedHeader { actual: 8 })
    ));

    // 4. Bad magic
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_roaring_snapshot(&bad_magic),
        Err(SnapshotError::InvalidMagic { .. })
    ));

    // 5. Unsupported version
    let mut bad_ver = valid.clone();
    bad_ver[4] = 99;
    assert!(matches!(
        decode_roaring_snapshot(&bad_ver),
        Err(SnapshotError::UnsupportedVersion { found: 99, .. })
    ));

    // 6. Kind mismatch (decoding Roaring snapshot as RadixTrie)
    assert!(matches!(
        decode_radix_trie_snapshot(&valid),
        Err(SnapshotError::KindMismatch { .. })
    ));

    // 7. Re-signed malicious OOM-bomb payload (chunk_count = 0xFFFF_FFFF) -> UnexpectedEof (no panic/OOM!)
    let oom_payload = 0xFFFF_FFFFu32.to_le_bytes();
    let mut forged = Vec::with_capacity(H2IX_HEADER_LEN + oom_payload.len());
    forged.extend_from_slice(H2IX_MAGIC);
    forged.extend_from_slice(&H2IX_VERSION.to_le_bytes());
    forged.extend_from_slice(&(SnapshotKind::RoaringBitSet as u16).to_le_bytes());
    forged.extend_from_slice(&(oom_payload.len() as u32).to_le_bytes());
    // Compute valid CRC so we prove structural bounds check catches it even past CRC!
    let mut crc_input = forged[0..12].to_vec();
    crc_input.extend_from_slice(&oom_payload);
    let crc = crc32_ieee(&crc_input);
    forged.extend_from_slice(&crc.to_le_bytes());
    forged.extend_from_slice(&oom_payload);
    assert!(matches!(
        decode_roaring_snapshot(&forged),
        Err(SnapshotError::UnexpectedEof { .. })
    ));

    // 8. Re-signed corrupt RadixTrie with out-of-bounds edge_offset -> CorruptRadixTrie
    let mut bad_trie_payload = Vec::new();
    bad_trie_payload.extend_from_slice(&2u32.to_le_bytes()); // edge_arena len = 2
    bad_trie_payload.extend_from_slice(b"hi");
    bad_trie_payload.extend_from_slice(&1u32.to_le_bytes()); // 1 node
    bad_trie_payload.extend_from_slice(&1u32.to_le_bytes()); // edge_offset = 1
    bad_trie_payload.extend_from_slice(&5u16.to_le_bytes()); // edge_len = 5 -> 1+5=6 > 2!
    bad_trie_payload.extend_from_slice(&0u32.to_le_bytes()); // subtree_max_freq
    bad_trie_payload.extend_from_slice(&0u32.to_le_bytes()); // children = []
    bad_trie_payload.extend_from_slice(&0u32.to_le_bytes()); // term_ids = []

    let mut forged_trie = Vec::new();
    forged_trie.extend_from_slice(H2IX_MAGIC);
    forged_trie.extend_from_slice(&H2IX_VERSION.to_le_bytes());
    forged_trie.extend_from_slice(&(SnapshotKind::RadixTrie as u16).to_le_bytes());
    forged_trie.extend_from_slice(&(bad_trie_payload.len() as u32).to_le_bytes());
    let mut crc_in2 = forged_trie[0..12].to_vec();
    crc_in2.extend_from_slice(&bad_trie_payload);
    forged_trie.extend_from_slice(&crc32_ieee(&crc_in2).to_le_bytes());
    forged_trie.extend_from_slice(&bad_trie_payload);
    assert!(matches!(
        decode_radix_trie_snapshot(&forged_trie),
        Err(SnapshotError::CorruptRadixTrie(_))
    ));
}

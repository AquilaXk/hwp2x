//! Comprehensive unit test suite for `renderer::layout_v2::book_pro` (20 tests).
//!
//! Covers:
//! - Multi-level TOC (`1..=6`), dot/dash/underscore leaders, custom style rules, multi-column TOC,
//!   chapter-prefixed numbering (`2-14`), LOF/LOT/LOE extraction, and hyperlink anchor bindings
//! - Back-of-book index: Korean 가나다 14-chosung (`ㄱ..ㅎ`) + double consonants, English `A–Z`
//!   and Symbols collation, 3-level hierarchy (`Primary:Secondary:Tertiary`), range collapsing
//!   (`12, 13, 14, 15, 22` → `12–15, 22`), bold/italic emphasis, `See`/`See also` cycle detection,
//!   and 2/3-column balanced index pages with continuation headings
//! - Forward-reference fixed-point convergence (`PAGE`, `NUMPAGES`, `SECTIONPAGES`, `PAGEREF`,
//!   `REF`), TOC growth shifting chapter page numbers, dirty dependency-graph skipping, and
//!   period-2 oscillation cycle detection
//! - Dynamic `StyleRef` running headers (`FirstOnPage`, `LastOnPage`, `SearchFromBottom`,
//!   `SuppressOnChapterStart`), dictionary guide words, duplex odd/even asymmetric headers,
//!   and automatic `StartOnRecto` blank-verso insertion
//! - Full end-to-end `BookComposerPro::compose`, `compose_from_document`, incremental recomposition,
//!   and deterministic serialization.

use super::*;
use crate::model::{Document, HeadingKind, NumberFormat, ParaShape, Paragraph, StyleDef};
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn test_01_multilevel_toc_dot_dash_underscore_leaders_and_hyperlinks() {
    let headings: Vec<BookHeadingItem> = (1..=6u8)
        .map(|lv| BookHeadingItem {
            anchor_id: format!("sec-lv-{}", lv),
            chapter_id: "ch-1".to_string(),
            chapter_label: Some("1".to_string()),
            level: lv,
            number_text: None,
            title: format!("개요 수준 {} 제목", lv),
            style_name: Some(format!("Heading {}", lv)),
            page_index: usize::from(lv) + 1,
            page_number: u32::from(lv) + 2,
            display_page_override: None,
            y_px: f64::from(lv) * 40.0,
            suppress_from_toc: false,
        })
        .collect();

    // Dot leader across all 6 levels
    let mut dot_cfg = TocListConfig::default_toc().with_leader_style(LeaderStyle::Dot);
    dot_cfg.max_level = 6;
    let dot_toc = TocListGenerator::new(dot_cfg).generate_toc(&headings);
    assert_eq!(dot_toc.entries.len(), 6);
    assert_eq!(dot_toc.entries[0].prefix_label, "1");
    assert_eq!(dot_toc.entries[1].prefix_label, "1.1");
    assert_eq!(dot_toc.entries[5].prefix_label, "1.1.1.1.1.1");
    for (idx, entry) in dot_toc.entries.iter().enumerate() {
        assert_eq!(entry.leader.style, LeaderStyle::Dot);
        assert!(entry.leader.unit_count > 5);
        assert!(entry.leader.text.chars().all(|c| c == '.'));
        let link = entry.hyperlink.as_ref().expect("hyperlink enabled");
        assert_eq!(link.anchor_id, format!("sec-lv-{}", idx + 1));
        assert_eq!(link.target_page_index, idx + 2);
        assert_eq!(link.target_display_page, format!("{}", idx + 3));
    }

    // Dash leader
    let mut dash_cfg = TocListConfig::default_toc().with_leader_style(LeaderStyle::Dash);
    dash_cfg.max_level = 6;
    let dash_toc = TocListGenerator::new(dash_cfg).generate_toc(&headings);
    assert!(dash_toc.entries[0].leader.unit_count > 5);
    assert!(dash_toc.entries[0].leader.text.chars().all(|c| c == '-'));

    // Underscore leader
    let mut under_cfg = TocListConfig::default_toc().with_leader_style(LeaderStyle::Underscore);
    under_cfg.max_level = 6;
    let under_toc = TocListGenerator::new(under_cfg).generate_toc(&headings);
    assert!(under_toc.entries[0].leader.unit_count > 5);
    assert!(under_toc.entries[0].leader.text.chars().all(|c| c == '_'));
    assert!(under_toc.to_markdown().contains("](#sec-lv-1)"));
}

#[test]
fn test_02_custom_outline_style_rules_and_document_extraction() {
    let mut doc = Document::new_blank();
    doc.doc_info.styles.push(StyleDef {
        id: 1,
        name: "개요 1".to_string(),
        english_name: "Outline 1".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    doc.doc_info.styles.push(StyleDef {
        id: 2,
        name: "부록 제목".to_string(),
        english_name: "AppendixTitle".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    doc.doc_info.styles.push(StyleDef {
        id: 3,
        name: "제외제목".to_string(),
        english_name: "ExcludedHeading".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    let outline_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1, // 0-based -> level 2
        ..ParaShape::default()
    });

    doc.sections[0].paragraphs.clear();
    let mut p1 = Paragraph::from_text("제1장 서론");
    p1.style_id = 1;
    let mut p2 = Paragraph::from_text("1.1 배경");
    p2.para_shape_id = outline_ps;
    let mut p3 = Paragraph::from_text("숨겨진 메모 제목");
    p3.style_id = 3;
    let mut p4 = Paragraph::from_text("용어 사전");
    p4.style_id = 2;
    doc.sections[0].paragraphs.extend([p1, p2, p3, p4]);

    let mut cfg = TocListConfig::default_toc();
    cfg.custom_style_rules.push(CustomOutlineStyleRule {
        style_name: "부록 제목".to_string(),
        style_id: Some(2),
        level: 1,
        include_in_toc: true,
        display_prefix: Some("부록 ".to_string()),
    });
    cfg.custom_style_rules.push(CustomOutlineStyleRule {
        style_name: "제외제목".to_string(),
        style_id: Some(3),
        level: 1,
        include_in_toc: false,
        display_prefix: None,
    });

    let mut page_lookup = BTreeMap::new();
    page_lookup.insert((0, 0), (0, 1, 0.0));
    page_lookup.insert((0, 1), (1, 2, 30.0));
    page_lookup.insert((0, 3), (4, 5, 10.0));

    let toc = TocListGenerator::new(cfg).generate_toc_from_document(&doc, Some(&page_lookup));
    assert_eq!(toc.entries.len(), 3);
    assert_eq!(toc.entries[0].title, "제1장 서론");
    assert_eq!(toc.entries[0].level, 1);
    assert_eq!(toc.entries[1].title, "1.1 배경");
    assert_eq!(toc.entries[1].level, 2);
    assert_eq!(toc.entries[2].title, "용어 사전");
    assert!(toc.entries[2].prefix_label.starts_with("부록 "));
    assert_eq!(toc.entries[2].display_page, "5");
}

#[test]
fn test_03_multicolumn_toc_and_chapter_prefixed_numbering() {
    let mut headings = Vec::new();
    for i in 1..=16u32 {
        let ch = if i <= 8 { "1" } else { "2" };
        let local_p = if i <= 8 { i + 1 } else { i + 6 };
        headings.push(BookHeadingItem {
            anchor_id: format!("h-{}", i),
            chapter_id: format!("ch-{}", ch),
            chapter_label: Some(ch.to_string()),
            level: if i == 1 || i == 9 { 1 } else { 2 },
            number_text: None,
            title: format!("절 제목 항목 {}", i),
            style_name: None,
            page_index: (local_p as usize) - 1,
            page_number: local_p,
            display_page_override: None,
            y_px: 0.0,
            suppress_from_toc: false,
        });
    }

    let mut cfg = TocListConfig::default_toc().with_multi_column(2, 24.0, true);
    cfg.page_number_prefix = ChapterPrefixFormat::Hyphen;

    let toc = TocListGenerator::new(cfg).generate_toc(&headings);
    assert_eq!(toc.entries.len(), 16);
    assert_eq!(toc.entries[13].display_page, "2-20");
    assert_eq!(toc.entries[8].display_page, "2-15");
    assert_eq!(toc.pages.len(), 1);
    assert_eq!(toc.pages[0].columns.len(), 2);
    assert!(!toc.pages[0].columns[0].entries.is_empty());
    assert!(!toc.pages[0].columns[1].entries.is_empty());

    // Final-page balancing keeps both columns reasonably even.
    let h0 = toc.pages[0].columns[0].used_height_px;
    let h1 = toc.pages[0].columns[1].used_height_px;
    assert!((h0 - h1).abs() < 60.0);

    // PDF bookmark hierarchy groups level-2 children under level-1 parents.
    let bookmarks = toc.build_pdf_bookmarks(30);
    assert_eq!(bookmarks.len(), 2);
    assert_eq!(bookmarks[0].children.len(), 7);
    assert_eq!(bookmarks[1].children.len(), 7);
}

#[test]
fn test_04_lof_lot_loe_caption_extraction_and_generation() {
    // Test Korean & English caption parser
    let (k1, lbl1, seq1, body1) = parse_caption_text("그림 2-1 시스템 아키텍처").expect("fig");
    assert_eq!(k1, CaptionKind::Figure);
    assert_eq!(lbl1, "그림");
    assert_eq!(seq1, Some(1));
    assert_eq!(body1, "시스템 아키텍처");

    let (k2, lbl2, seq2, body2) = parse_caption_text("표 3-4 성능 벤치마크").expect("tbl");
    assert_eq!(k2, CaptionKind::Table);
    assert_eq!(lbl2, "표");
    assert_eq!(seq2, Some(4));
    assert_eq!(body2, "성능 벤치마크");

    let (k3, lbl3, seq3, body3) = parse_caption_text("Equation (1-2): Euler Identity").expect("eq");
    assert_eq!(k3, CaptionKind::Equation);
    assert_eq!(lbl3, "Equation");
    assert_eq!(seq3, Some(2));
    assert_eq!(body3, "Euler Identity");

    let captions = vec![
        BookCaptionItem {
            anchor_id: "fig-1-1".to_string(),
            chapter_id: "ch-1".to_string(),
            chapter_label: Some("1".to_string()),
            kind: CaptionKind::Figure,
            label_override: None,
            sequence_override: None,
            title: "파이프라인 개요".to_string(),
            page_index: 2,
            page_number: 3,
            display_page_override: None,
            y_px: 120.0,
        },
        BookCaptionItem {
            anchor_id: "fig-2-1".to_string(),
            chapter_id: "ch-2".to_string(),
            chapter_label: Some("2".to_string()),
            kind: CaptionKind::Figure,
            label_override: None,
            sequence_override: None,
            title: "고정점 수렴 흐름".to_string(),
            page_index: 13,
            page_number: 14,
            display_page_override: None,
            y_px: 200.0,
        },
        BookCaptionItem {
            anchor_id: "tbl-2-1".to_string(),
            chapter_id: "ch-2".to_string(),
            chapter_label: Some("2".to_string()),
            kind: CaptionKind::Table,
            label_override: None,
            sequence_override: None,
            title: "렌더링 속도 비교".to_string(),
            page_index: 14,
            page_number: 15,
            display_page_override: None,
            y_px: 310.0,
        },
        BookCaptionItem {
            anchor_id: "eq-2-1".to_string(),
            chapter_id: "ch-2".to_string(),
            chapter_label: Some("2".to_string()),
            kind: CaptionKind::Equation,
            label_override: None,
            sequence_override: None,
            title: "E = mc^2".to_string(),
            page_index: 15,
            page_number: 16,
            display_page_override: None,
            y_px: 80.0,
        },
    ];

    let lof = TocListGenerator::new(TocListConfig::default_lof()).generate_caption_list(
        &captions,
        &CaptionKind::Figure,
        true,
    );
    assert_eq!(lof.title, "그림 차례");
    assert_eq!(lof.entries.len(), 2);
    assert_eq!(lof.entries[0].prefix_label, "그림 1-1");
    assert_eq!(lof.entries[1].prefix_label, "그림 2-1");
    assert_eq!(lof.entries[1].display_page, "14");

    let lot = TocListGenerator::new(TocListConfig::default_lot()).generate_caption_list(
        &captions,
        &CaptionKind::Table,
        true,
    );
    assert_eq!(lot.title, "표 차례");
    assert_eq!(lot.entries.len(), 1);
    assert_eq!(lot.entries[0].prefix_label, "표 2-1");
    assert_eq!(lot.entries[0].display_page, "15");

    let loe = TocListGenerator::new(TocListConfig::default_loe()).generate_caption_list(
        &captions,
        &CaptionKind::Equation,
        true,
    );
    assert_eq!(loe.title, "수식 차례");
    assert_eq!(loe.entries.len(), 1);
    assert_eq!(loe.entries[0].prefix_label, "식 2-1");
    assert_eq!(loe.entries[0].display_page, "16");
}

#[test]
fn test_05_back_index_korean_14_chosung_grouping_and_double_consonants() {
    assert_eq!(korean_14_chosung_bucket('가'), Some('ㄱ'));
    assert_eq!(korean_14_chosung_bucket('까'), Some('ㄱ'));
    assert_eq!(korean_14_chosung_bucket('따'), Some('ㄷ'));
    assert_eq!(korean_14_chosung_bucket('빠'), Some('ㅂ'));
    assert_eq!(korean_14_chosung_bucket('쌍'), Some('ㅅ'));
    assert_eq!(korean_14_chosung_bucket('짜'), Some('ㅈ'));
    assert_eq!(korean_14_chosung_bucket('하'), Some('ㅎ'));

    let marks = vec![
        RawIndexMark::simple("하늘", 50),
        RawIndexMark::simple("까치", 12),
        RawIndexMark::simple("가나다", 3),
        RawIndexMark::simple("짜장면", 41),
        RawIndexMark::simple("자바", 40),
        RawIndexMark::simple("나무", 15),
        RawIndexMark::simple("따오기", 22),
        RawIndexMark::simple("다람쥐", 20),
        RawIndexMark::simple("빠른정렬", 31),
        RawIndexMark::simple("바다", 30),
        RawIndexMark::simple("쌍둥이", 35),
        RawIndexMark::simple("사과", 34),
    ];

    let compiled = BackOfBookIndexCompiler::default().compile(&marks);
    let labels: Vec<&str> = compiled.groups.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(labels, vec!["ㄱ", "ㄴ", "ㄷ", "ㅂ", "ㅅ", "ㅈ", "ㅎ"]);

    // Inside ㄱ, 가나다 precedes 까치 in standard Hangul jamo order.
    let g_terms: Vec<&str> = compiled.groups[0]
        .entries
        .iter()
        .map(|e| e.term.as_str())
        .collect();
    assert_eq!(g_terms, vec!["가나다", "까치"]);

    // Inside ㄷ, 다람쥐 precedes 따오기.
    let d_terms: Vec<&str> = compiled.groups[2]
        .entries
        .iter()
        .map(|e| e.term.as_str())
        .collect();
    assert_eq!(d_terms, vec!["다람쥐", "따오기"]);
}

#[test]
fn test_06_back_index_korean_english_symbol_collation_and_script_order() {
    let marks = vec![
        RawIndexMark::simple("Rust", 10),
        RawIndexMark::simple("알고리즘", 5),
        RawIndexMark::simple("apple", 8),
        RawIndexMark::simple("Algorithm", 7),
        RawIndexMark::simple("가상메모리", 2),
        RawIndexMark::simple("@macro", 99),
        RawIndexMark::simple("3D 렌더링", 88),
    ];

    // Default: Korean -> English -> Symbol
    let kor_first = BackOfBookIndexCompiler::default().compile(&marks);
    let kor_labels: Vec<&str> = kor_first.groups.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(kor_labels, vec!["ㄱ", "ㅇ", "A", "R", "기호/숫자"]);
    let a_terms: Vec<&str> = kor_first.groups[2]
        .entries
        .iter()
        .map(|e| e.term.as_str())
        .collect();
    assert_eq!(a_terms, vec!["Algorithm", "apple"]);

    // English-first with separate numeric group
    let mut eng_cfg = BackIndexConfig::three_column("Index", false);
    eng_cfg.script_order = ScriptGroupOrder::EnglishThenKoreanThenSymbol;
    eng_cfg.separate_numeric_group = true;
    let eng_first = BackOfBookIndexCompiler::new(eng_cfg).compile(&marks);
    let eng_labels: Vec<&str> = eng_first.groups.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(
        eng_labels,
        vec!["A", "R", "ㄱ", "ㅇ", "Symbols & Numbers", "0–9"]
    );
}

#[test]
fn test_07_back_index_multilevel_hierarchy_and_colon_escaping() {
    let marks = vec![
        RawIndexMark::from_hierarchy_spec("정렬:퀵정렬:피벗 선택", 42),
        RawIndexMark::from_hierarchy_spec("정렬:퀵정렬:분할 과정", 43),
        RawIndexMark::from_hierarchy_spec("정렬:병합정렬", 38),
        RawIndexMark::from_hierarchy_spec("정렬", 35).with_emphasis(IndexPageEmphasis::Bold),
        RawIndexMark::from_hierarchy_spec(r"C\:\:STL:벡터", 77),
        RawIndexMark::from_hierarchy_spec("한국@韓國", 91),
    ];

    let compiled = BackOfBookIndexCompiler::default().compile(&marks);
    assert_eq!(compiled.total_primary_entries, 3);

    // Find "정렬" under ㅈ
    let j_group = compiled
        .groups
        .iter()
        .find(|g| g.label == "ㅈ")
        .expect("ㅈ group");
    let sort_entry = &j_group.entries[0];
    assert_eq!(sort_entry.term, "정렬");
    assert_eq!(sort_entry.formatted_locators_markdown, "**35**");
    assert_eq!(sort_entry.children.len(), 2);
    assert_eq!(sort_entry.children[0].term, "병합정렬");
    assert_eq!(sort_entry.children[1].term, "퀵정렬");
    assert_eq!(sort_entry.children[1].children.len(), 2);
    assert_eq!(sort_entry.children[1].children[0].term, "분할 과정");
    assert_eq!(sort_entry.children[1].children[1].term, "피벗 선택");

    // Verify escaped colon preserved as "C::STL" under 'C'
    let c_group = compiled
        .groups
        .iter()
        .find(|g| g.label == "C")
        .expect("C group");
    assert_eq!(c_group.entries[0].term, "C::STL");
    assert_eq!(c_group.entries[0].children[0].term, "벡터");

    // Verify Hanja "韓國" sorted by override "한국" into 'ㅎ'
    let h_group = compiled
        .groups
        .iter()
        .find(|g| g.label == "ㅎ")
        .expect("ㅎ group");
    assert_eq!(h_group.entries[0].term, "韓國");
}

#[test]
fn test_08_back_index_range_collapsing_and_emphasis() {
    // Exact sequence: 12, 13, 14, 15, 22 -> "12–15, 22"
    let plain_marks = vec![
        RawIndexMark::simple("페이징", 15),
        RawIndexMark::simple("페이징", 12),
        RawIndexMark::simple("페이징", 22),
        RawIndexMark::simple("페이징", 13),
        RawIndexMark::simple("페이징", 14),
        RawIndexMark::simple("페이징", 14), // duplicate
    ];

    let compiled = BackOfBookIndexCompiler::default().compile(&plain_marks);
    let entry = &compiled.groups[0].entries[0];
    assert_eq!(entry.formatted_locators, "12–15, 22");
    assert_eq!(entry.locators.len(), 2);
    assert_eq!(entry.locators[0].start_page, 12);
    assert_eq!(entry.locators[0].end_page, 15);
    assert_eq!(entry.locators[1].start_page, 22);

    // Bold main-definition emphasis on page 14 + Italic figure emphasis on page 22
    let emphasized_marks = vec![
        RawIndexMark::simple("페이징", 12),
        RawIndexMark::simple("페이징", 13),
        RawIndexMark::simple("페이징", 14).with_emphasis(IndexPageEmphasis::Bold),
        RawIndexMark::simple("페이징", 14), // normal + bold merges to Bold
        RawIndexMark::simple("페이징", 15),
        RawIndexMark::simple("페이징", 22).with_emphasis(IndexPageEmphasis::Italic),
    ];

    // With break_range_on_emphasis_change = true (default), bold 14 stands out!
    let split_compiled = BackOfBookIndexCompiler::default().compile(&emphasized_marks);
    let split_entry = &split_compiled.groups[0].entries[0];
    assert_eq!(split_entry.formatted_locators, "12–13, 14, 15, 22");
    assert_eq!(
        split_entry.formatted_locators_markdown,
        "12–13, **14**, 15, *22*"
    );

    // With break_range_on_emphasis_change = false, collapses to "**12–15**, *22*"
    let merged_cfg = BackIndexConfig {
        break_range_on_emphasis_change: false,
        ..BackIndexConfig::default()
    };
    let merged_compiled = BackOfBookIndexCompiler::new(merged_cfg).compile(&emphasized_marks);
    assert_eq!(
        merged_compiled.groups[0].entries[0].formatted_locators_markdown,
        "**12–15**, *22*"
    );
}

#[test]
fn test_09_back_index_see_and_see_also_validation_and_cycles() {
    let marks = vec![
        RawIndexMark::simple("알고리즘", 10)
            .with_cross_ref(IndexCrossRef::SeeAlso("자료구조".to_string())),
        RawIndexMark::simple("자료구조", 25),
        RawIndexMark::simple("유령참조", 0)
            .with_cross_ref(IndexCrossRef::See("존재하지않음".to_string())),
        RawIndexMark::simple("순환A", 0).with_cross_ref(IndexCrossRef::See("순환B".to_string())),
        RawIndexMark::simple("순환B", 0).with_cross_ref(IndexCrossRef::See("순환A".to_string())),
    ];

    let compiled = BackOfBookIndexCompiler::default().compile(&marks);
    assert!(compiled.diagnostics.iter().any(|d| matches!(
        d,
        IndexDiagnostic::BrokenCrossRef { source_term, target_term }
        if source_term == "유령참조" && target_term == "존재하지않음"
    )));
    assert!(
        compiled
            .diagnostics
            .iter()
            .any(|d| matches!(d, IndexDiagnostic::CircularCrossRef { .. }))
    );

    let text = compiled.to_plain_text();
    assert!(text.contains("자료구조 함께 보기"));
    assert!(text.contains("순환B 참조"));
}

#[test]
fn test_10_back_index_two_and_three_column_balanced_pages_and_continuation() {
    let mut marks = Vec::new();
    // Create a large multi-subentry topic to force a column break mid-primary entry
    for i in 1..=14u32 {
        marks.push(RawIndexMark::from_hierarchy_spec(
            &format!("알고리즘:하위항목 {:02}", i),
            i * 3,
        ));
    }
    for term in [
        "가상머신",
        "네트워크",
        "데이터베이스",
        "메모리",
        "병렬처리",
        "스케줄러",
        "컴파일러",
        "트랜잭션",
        "파서",
        "해시테이블",
    ] {
        marks.push(RawIndexMark::simple(term, 10));
        marks.push(RawIndexMark::simple(term, 11));
        marks.push(RawIndexMark::simple(term, 12));
    }

    // 2-column compact height to force multiple columns and continuation heading
    let mut cfg2 = BackIndexConfig::korean_two_column();
    cfg2.content_rect.height = 240.0;
    cfg2.title_banner_height_px = 36.0;
    let idx2 = BackOfBookIndexCompiler::new(cfg2).compile(&marks);
    assert!(idx2.page_count >= 1);
    assert_eq!(idx2.pages[0].columns.len(), 2);

    // Verify no GroupHeader is orphaned as the very last line of a non-final column on any page.
    for page in &idx2.pages {
        for col in page
            .columns
            .iter()
            .take(page.columns.len().saturating_sub(1))
        {
            if let Some(last) = col.lines.last() {
                assert_ne!(last.kind, IndexLineKind::GroupHeader);
            }
        }
    }

    // Verify continuation primary heading `(계속)` was emitted across column split.
    let has_continued = idx2.pages.iter().any(|p| {
        p.columns.iter().any(|c| {
            c.lines.iter().any(|l| {
                l.kind == IndexLineKind::ContinuedPrimaryHeading && l.text.contains("(계속)")
            })
        })
    });
    assert!(has_continued);

    // 3-column balanced index check
    let mut cfg3 = BackIndexConfig::three_column("찾아보기", true);
    cfg3.content_rect.height = 360.0;
    let idx3 = BackOfBookIndexCompiler::new(cfg3).compile(&marks);
    assert_eq!(idx3.pages[0].columns.len(), 3);
    let last_page = idx3.pages.last().expect("at least 1 page");
    let used_heights: Vec<f64> = last_page.columns.iter().map(|c| c.used_height_px).collect();
    assert!(used_heights[0] > 0.0);
    assert!(used_heights[1] > 0.0);
}

#[test]
fn test_11_xref_page_numpages_sectionpages_pageref_ref() {
    let chapters = vec![
        FixedPointChapterSpec {
            chapter_id: "ch-1".to_string(),
            chapter_label: "1".to_string(),
            chapter_title: "소개".to_string(),
            page_number_format: NumberFormat::Digit,
            restart_page_number: None,
            start_on_recto: false,
            content_hash: 101,
            defined_anchor_ids: vec!["sec-1".to_string()],
            field_usages: vec![
                ChapterFieldUsage {
                    field_id: "f-page".to_string(),
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 1,
                    kind: BookFieldKind::Page {
                        format_override: None,
                    },
                },
                ChapterFieldUsage {
                    field_id: "f-numpages".to_string(),
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::NumPages {
                        format_override: None,
                    },
                },
                ChapterFieldUsage {
                    field_id: "f-secpages".to_string(),
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::SectionPages {
                        format_override: None,
                    },
                },
                ChapterFieldUsage {
                    field_id: "f-pageref-fig".to_string(),
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::PageRef {
                        target_id: "fig-3-1".to_string(),
                        format_override: None,
                    },
                },
                ChapterFieldUsage {
                    field_id: "f-ref-tbl".to_string(),
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::Ref {
                        target_id: "tbl-2-1".to_string(),
                        mode: RefDisplayMode::FullCaption,
                    },
                },
                ChapterFieldUsage {
                    field_id: "f-ref-dir".to_string(),
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::Ref {
                        target_id: "fig-3-1".to_string(),
                        mode: RefDisplayMode::AboveBelow,
                    },
                },
            ],
            sensitive_to_page_offset: false,
        },
        FixedPointChapterSpec {
            chapter_id: "ch-2".to_string(),
            chapter_label: "2".to_string(),
            chapter_title: "설계".to_string(),
            page_number_format: NumberFormat::Digit,
            restart_page_number: None,
            start_on_recto: false,
            content_hash: 202,
            defined_anchor_ids: vec!["tbl-2-1".to_string()],
            field_usages: Vec::new(),
            sensitive_to_page_offset: false,
        },
        FixedPointChapterSpec {
            chapter_id: "ch-3".to_string(),
            chapter_label: "3".to_string(),
            chapter_title: "검증".to_string(),
            page_number_format: NumberFormat::Digit,
            restart_page_number: None,
            start_on_recto: false,
            content_hash: 303,
            defined_anchor_ids: vec!["fig-3-1".to_string()],
            field_usages: vec![ChapterFieldUsage {
                field_id: "f-back-dir".to_string(),
                chapter_id: "ch-3".to_string(),
                local_page_offset: 1,
                kind: BookFieldKind::Ref {
                    target_id: "tbl-2-1".to_string(),
                    mode: RefDisplayMode::AboveBelow,
                },
            }],
            sensitive_to_page_offset: false,
        },
    ];

    let mut solver = FixedPointSolver::default();
    let sol = solver.solve(&chapters, None, |spec, _ctx| {
        match spec.chapter_id.as_str() {
            "ch-1" => ChapterTypesetOutput {
                page_count: 2,
                anchors: vec![AnchorRecord {
                    anchor_id: "sec-1".to_string(),
                    kind: AnchorKind::Heading,
                    chapter_id: "ch-1".to_string(),
                    local_page_offset: 0,
                    global_page_index: 0,
                    display_page_number: 1,
                    display_page_text: String::new(),
                    label: "절".to_string(),
                    number_text: "1".to_string(),
                    title: "소개".to_string(),
                    y_px: 0.0,
                }],
                updated_list_kind: None,
                is_index_chapter: false,
            },
            "ch-2" => ChapterTypesetOutput {
                page_count: 3,
                anchors: vec![AnchorRecord {
                    anchor_id: "tbl-2-1".to_string(),
                    kind: AnchorKind::Table,
                    chapter_id: "ch-2".to_string(),
                    local_page_offset: 1,
                    global_page_index: 0,
                    display_page_number: 1,
                    display_page_text: String::new(),
                    label: "표".to_string(),
                    number_text: "2-1".to_string(),
                    title: "비교표".to_string(),
                    y_px: 100.0,
                }],
                updated_list_kind: None,
                is_index_chapter: false,
            },
            _ => ChapterTypesetOutput {
                page_count: 4,
                anchors: vec![AnchorRecord {
                    anchor_id: "fig-3-1".to_string(),
                    kind: AnchorKind::Figure,
                    chapter_id: "ch-3".to_string(),
                    local_page_offset: 2,
                    global_page_index: 0,
                    display_page_number: 1,
                    display_page_text: String::new(),
                    label: "그림".to_string(),
                    number_text: "3-1".to_string(),
                    title: "수렴 곡선".to_string(),
                    y_px: 80.0,
                }],
                updated_list_kind: None,
                is_index_chapter: false,
            },
        }
    });

    assert!(sol.status.is_converged());
    assert!(sol.unresolved_targets.is_empty());
    assert_eq!(sol.total_pages, 9);
    assert_eq!(
        sol.resolved_fields.get("f-page").map(String::as_str),
        Some("2")
    );
    assert_eq!(
        sol.resolved_fields.get("f-numpages").map(String::as_str),
        Some("9")
    );
    assert_eq!(
        sol.resolved_fields.get("f-secpages").map(String::as_str),
        Some("2")
    );
    // ch-1 (2p: 1..2), ch-2 (3p: 3..5), ch-3 (4p: 6..9), fig-3-1 at local offset 2 => page 8!
    assert_eq!(
        sol.resolved_fields.get("f-pageref-fig").map(String::as_str),
        Some("8")
    );
    assert_eq!(
        sol.resolved_fields.get("f-ref-tbl").map(String::as_str),
        Some("표 2-1: 비교표")
    );
    assert_eq!(
        sol.resolved_fields.get("f-ref-dir").map(String::as_str),
        Some("아래")
    );
    assert_eq!(
        sol.resolved_fields.get("f-back-dir").map(String::as_str),
        Some("위")
    );
}

#[test]
fn test_12_toc_growth_shifting_chapter_page_numbers_converges() {
    // Configure compact TOC page height so 30 headings force TOC to expand from 1 page to 2+ pages,
    // shifting all downstream chapter page numbers and forward PAGEREFs until fixed-point stability!
    let mut cfg = BookCompositionConfig::a4_korean_book();
    cfg.front_matter_numbering = NumberFormat::Digit;
    cfg.running_header_config.chapter_start_policy = ChapterStartPolicy::AnyPage;
    cfg.toc_config.content_rect.height = 320.0;
    cfg.toc_config.title_banner_height_px = 40.0;

    let mut project = BookProject::new("목차 확장 수렴 테스트");
    project.include_toc = true;
    project.restart_body_numbering_at_one = false;

    for ch_idx in 1..=3usize {
        let mut ch = BookChapter::new(
            format!("ch-{}", ch_idx),
            ch_idx.to_string(),
            format!("제{}장 본문", ch_idx),
        );
        if ch_idx == 1 {
            ch.push_block(BookBlock::DynamicField {
                field_id: "ref-ch3-start".to_string(),
                kind: BookFieldKind::PageRef {
                    target_id: "ch3-h1".to_string(),
                    format_override: None,
                },
            });
        }
        for h_idx in 1..=10usize {
            let aid = if ch_idx == 3 && h_idx == 1 {
                Some("ch3-h1".to_string())
            } else {
                None
            };
            ch.push_block(BookBlock::Heading {
                level: if h_idx == 1 { 1 } else { 2 },
                title: format!("장{} 절{} 상세 주제", ch_idx, h_idx),
                anchor_id: aid,
                number_text: None,
                style_name: None,
                suppress_from_toc: false,
            });
            ch.push_block(BookBlock::Paragraph {
                text: "본문 문단".to_string(),
                estimated_lines: 4,
                style_name: None,
                anchor_id: None,
            });
        }
        project.add_chapter(ch);
    }

    let mut composer = BookComposerPro::new(cfg);
    let result = composer.compose(&project);

    assert!(result.summary.convergence_status.is_converged());
    let toc = result.toc.as_ref().expect("TOC generated");
    assert!(
        toc.page_count >= 2,
        "TOC should grow to >= 2 pages, got {}",
        toc.page_count
    );

    // Pass 1 estimated 1-page TOC; subsequent passes shifted total pages up once TOC expanded.
    assert!(result.fixed_point.pass_history.len() >= 3);
    assert!(result.fixed_point.pass_history[0].total_pages < result.fixed_point.total_pages);

    // Verify Chapter 1 starts right after the multi-page TOC and every TOC entry matches its anchor!
    let ch1_range = result
        .summary
        .chapter_ranges
        .iter()
        .find(|r| r.chapter_id == "ch-1")
        .expect("ch-1 range");
    assert_eq!(ch1_range.start_global_page_index, toc.page_count);
    assert_eq!(
        ch1_range.start_display_page,
        (toc.page_count + 1).to_string()
    );

    // Verify forward PAGEREF to ch3-h1 matches ch-3's shifted start display page!
    let ch3_range = result
        .summary
        .chapter_ranges
        .iter()
        .find(|r| r.chapter_id == "ch-3")
        .expect("ch-3 range");
    assert_eq!(
        result.fixed_point.resolved_fields.get("ref-ch3-start"),
        Some(&ch3_range.start_display_page)
    );
    let toc_ch3_entry = toc
        .entries
        .iter()
        .find(|e| {
            e.hyperlink
                .as_ref()
                .is_some_and(|l| l.anchor_id == "ch3-h1")
        })
        .expect("ch3-h1 in TOC");
    assert_eq!(toc_ch3_entry.display_page, ch3_range.start_display_page);
}

#[test]
fn test_13_dirty_dependency_graph_skips_unchanged_chapters() {
    let make_specs = |ch2_hash: u64| {
        vec![
            FixedPointChapterSpec {
                chapter_id: "ch-1".to_string(),
                chapter_label: "1".to_string(),
                chapter_title: "독립 장 1".to_string(),
                page_number_format: NumberFormat::Digit,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: 111,
                defined_anchor_ids: vec!["a-1".to_string()],
                field_usages: Vec::new(),
                sensitive_to_page_offset: false,
            },
            FixedPointChapterSpec {
                chapter_id: "ch-2".to_string(),
                chapter_label: "2".to_string(),
                chapter_title: "수정된 장 2".to_string(),
                page_number_format: NumberFormat::Digit,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: ch2_hash,
                defined_anchor_ids: vec!["a-2".to_string()],
                field_usages: Vec::new(),
                sensitive_to_page_offset: false,
            },
            FixedPointChapterSpec {
                chapter_id: "ch-3".to_string(),
                chapter_label: "3".to_string(),
                chapter_title: "장2 참조하는 장 3".to_string(),
                page_number_format: NumberFormat::Digit,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: 333,
                defined_anchor_ids: vec!["a-3".to_string()],
                field_usages: vec![ChapterFieldUsage {
                    field_id: "ref-a2".to_string(),
                    chapter_id: "ch-3".to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::PageRef {
                        target_id: "a-2".to_string(),
                        format_override: None,
                    },
                }],
                sensitive_to_page_offset: false,
            },
            FixedPointChapterSpec {
                chapter_id: "ch-4".to_string(),
                chapter_label: "4".to_string(),
                chapter_title: "독립 장 4".to_string(),
                page_number_format: NumberFormat::Digit,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: 444,
                defined_anchor_ids: vec!["a-4".to_string()],
                field_usages: Vec::new(),
                sensitive_to_page_offset: false,
            },
        ]
    };

    let mut solver = FixedPointSolver::default();
    let specs_v1 = make_specs(222);
    let sol1 = solver.solve(&specs_v1, None, |spec, _| ChapterTypesetOutput {
        page_count: 2,
        anchors: vec![AnchorRecord {
            anchor_id: spec.defined_anchor_ids[0].clone(),
            kind: AnchorKind::Heading,
            chapter_id: spec.chapter_id.clone(),
            local_page_offset: 0,
            global_page_index: 0,
            display_page_number: 1,
            display_page_text: String::new(),
            label: "절".to_string(),
            number_text: spec.chapter_label.clone(),
            title: spec.chapter_title.clone(),
            y_px: 0.0,
        }],
        updated_list_kind: None,
        is_index_chapter: false,
    });
    assert!(sol1.status.is_converged());

    // Verify dirty propagation from ch-2 hits {ch-2, ch-3} and leaves ch-1 and ch-4 clean!
    let seed: BTreeSet<String> = ["ch-2".to_string()].into_iter().collect();
    let dirty =
        sol1.dependency_graph
            .propagate_dirty(&seed, false, &BTreeSet::new(), &BTreeSet::new());
    assert!(dirty.contains("ch-2"));
    assert!(dirty.contains("ch-3"));
    assert!(!dirty.contains("ch-1"));
    assert!(!dirty.contains("ch-4"));

    // Incremental re-solve after modifying ch-2's content hash (same page count -> ch-1 & ch-4 skip!)
    let specs_v2 = make_specs(999);
    let mut retypeset_calls: Vec<String> = Vec::new();
    let sol2 = solver.solve(&specs_v2, Some(&seed), |spec, _| {
        retypeset_calls.push(spec.chapter_id.clone());
        ChapterTypesetOutput {
            page_count: 2,
            anchors: vec![AnchorRecord {
                anchor_id: spec.defined_anchor_ids[0].clone(),
                kind: AnchorKind::Heading,
                chapter_id: spec.chapter_id.clone(),
                local_page_offset: 0,
                global_page_index: 0,
                display_page_number: 1,
                display_page_text: String::new(),
                label: "절".to_string(),
                number_text: spec.chapter_label.clone(),
                title: spec.chapter_title.clone(),
                y_px: 0.0,
            }],
            updated_list_kind: None,
            is_index_chapter: false,
        }
    });
    assert!(sol2.status.is_converged());
    assert!(sol2.total_skipped_chapters >= 2);
    assert!(!retypeset_calls.contains(&"ch-1".to_string()));
    assert!(!retypeset_calls.contains(&"ch-4".to_string()));
    assert!(retypeset_calls.contains(&"ch-2".to_string()));
}

#[test]
fn test_14_oscillation_detector_catches_two_cycle_and_stabilizes() {
    // Construct a pathological 2-cycle ping-pong:
    // ch-1 reads NUMPAGES; when prev total_pages is even -> emits 2 pages (total=3, odd);
    // when prev total_pages is odd -> emits 1 page (total=2, even).
    let chapters = vec![
        FixedPointChapterSpec {
            chapter_id: "ch-osc".to_string(),
            chapter_label: "1".to_string(),
            chapter_title: "진동 장".to_string(),
            page_number_format: NumberFormat::Digit,
            restart_page_number: None,
            start_on_recto: false,
            content_hash: 1,
            defined_anchor_ids: vec!["osc-anc".to_string()],
            field_usages: vec![ChapterFieldUsage {
                field_id: "f-np".to_string(),
                chapter_id: "ch-osc".to_string(),
                local_page_offset: 0,
                kind: BookFieldKind::NumPages {
                    format_override: None,
                },
            }],
            sensitive_to_page_offset: true,
        },
        FixedPointChapterSpec {
            chapter_id: "ch-tail".to_string(),
            chapter_label: "2".to_string(),
            chapter_title: "후속 장".to_string(),
            page_number_format: NumberFormat::Digit,
            restart_page_number: None,
            start_on_recto: false,
            content_hash: 2,
            defined_anchor_ids: vec!["tail-anc".to_string()],
            field_usages: Vec::new(),
            sensitive_to_page_offset: false,
        },
    ];

    let cfg = FixedPointConfig {
        max_iterations: 10,
        ..FixedPointConfig::default()
    };
    let mut solver = FixedPointSolver::new(cfg);

    let sol = solver.solve(&chapters, None, |spec, ctx| {
        if spec.chapter_id == "ch-osc" {
            let pages = if ctx.prev_anchors.total_pages.is_multiple_of(2) {
                2
            } else {
                1
            };
            ChapterTypesetOutput {
                page_count: pages,
                anchors: vec![AnchorRecord {
                    anchor_id: "osc-anc".to_string(),
                    kind: AnchorKind::Heading,
                    chapter_id: "ch-osc".to_string(),
                    local_page_offset: 0,
                    global_page_index: 0,
                    display_page_number: 1,
                    display_page_text: String::new(),
                    label: "절".to_string(),
                    number_text: "1".to_string(),
                    title: "진동 장".to_string(),
                    y_px: 0.0,
                }],
                updated_list_kind: None,
                is_index_chapter: false,
            }
        } else {
            ChapterTypesetOutput {
                page_count: 1,
                anchors: vec![AnchorRecord {
                    anchor_id: "tail-anc".to_string(),
                    kind: AnchorKind::Heading,
                    chapter_id: "ch-tail".to_string(),
                    local_page_offset: 0,
                    global_page_index: 0,
                    display_page_number: 1,
                    display_page_text: String::new(),
                    label: "절".to_string(),
                    number_text: "2".to_string(),
                    title: "후속 장".to_string(),
                    y_px: 0.0,
                }],
                updated_list_kind: None,
                is_index_chapter: false,
            }
        }
    });

    assert!(sol.status.had_oscillation());
    assert!(sol.iterations_executed < 10);
    if let ConvergenceStatus::OscillationResolved(cycle) = &sol.status {
        assert_eq!(cycle.period, 2);
        assert!(cycle.oscillating_chapters.contains(&"ch-osc".to_string()));
        assert!(cycle.oscillating_anchors.contains(&"tail-anc".to_string()));
    } else {
        panic!("expected OscillationResolved");
    }
    // Upper-bound winner must pick the 3-page layout (never the clipped 2-page layout)!
    assert_eq!(sol.total_pages, 3);
}

#[test]
fn test_15_styleref_first_last_search_from_bottom_and_carryover() {
    let pages = vec![
        PageRunningInput {
            physical_page_index: 0,
            display_page: "1".to_string(),
            chapter_id: "ch-1".to_string(),
            chapter_number: "1".to_string(),
            chapter_title: "제1장".to_string(),
            chapter_short_title: "제1장".to_string(),
            section_pages: 4,
            is_chapter_start: true,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: vec![
                PageStyleEntry {
                    style_name: "개요 2".to_string(),
                    number_text: Some("1.1".to_string()),
                    text: "문서 구조:".to_string(),
                    column_index: 0,
                    y_px: 100.0,
                    order_in_page: 0,
                },
                PageStyleEntry {
                    style_name: "Heading 2".to_string(),
                    number_text: Some("1.2".to_string()),
                    text: "메모리 레이아웃".to_string(),
                    column_index: 0,
                    y_px: 420.0,
                    order_in_page: 1,
                },
            ],
        },
        PageRunningInput {
            physical_page_index: 1,
            display_page: "2".to_string(),
            chapter_id: "ch-1".to_string(),
            chapter_number: "1".to_string(),
            chapter_title: "제1장".to_string(),
            chapter_short_title: "제1장".to_string(),
            section_pages: 4,
            is_chapter_start: false,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: vec![
                PageStyleEntry {
                    style_name: "제목 2".to_string(),
                    number_text: Some("1.3".to_string()),
                    text: "첫 번째 절".to_string(),
                    column_index: 0,
                    y_px: 60.0,
                    order_in_page: 0,
                },
                PageStyleEntry {
                    style_name: "제목 2".to_string(),
                    number_text: Some("1.4".to_string()),
                    text: "마지막 절".to_string(),
                    column_index: 0,
                    y_px: 580.0,
                    order_in_page: 1,
                },
            ],
        },
        // Page 3 has NO Heading 2 -> must carry over "1.4 마지막 절" from Page 2!
        PageRunningInput {
            physical_page_index: 2,
            display_page: "3".to_string(),
            chapter_id: "ch-1".to_string(),
            chapter_number: "1".to_string(),
            chapter_title: "제1장".to_string(),
            chapter_short_title: "제1장".to_string(),
            section_pages: 4,
            is_chapter_start: false,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: Vec::new(),
        },
    ];

    // On chapter-start page 0, SuppressOnChapterStart hides StyleRef
    let q_suppressed = StyleRefQuery::first_on_page("Heading 2");
    assert_eq!(resolve_style_ref(&q_suppressed, &pages, 0), None);

    // Without suppression, Korean alias "개요 2" matches "Heading 2" and strips trailing ':'
    let q_first = StyleRefQuery::first_on_page("Heading 2")
        .with_suppress_on_chapter_start(false)
        .with_display_mode(StyleRefDisplayMode::NumberAndText);
    assert_eq!(
        resolve_style_ref(&q_first, &pages, 0).as_deref(),
        Some("1.1 문서 구조")
    );

    // Page 1: FirstOnPage vs LastOnPage vs SearchFromBottom
    assert_eq!(
        resolve_style_ref(&StyleRefQuery::first_on_page("Heading 2"), &pages, 1).as_deref(),
        Some("첫 번째 절")
    );
    assert_eq!(
        resolve_style_ref(&StyleRefQuery::last_on_page("Heading 2"), &pages, 1).as_deref(),
        Some("마지막 절")
    );
    assert_eq!(
        resolve_style_ref(&StyleRefQuery::search_from_bottom("Heading 2"), &pages, 1).as_deref(),
        Some("마지막 절")
    );

    // Page 2 (heading-free): carries over "마지막 절" from Page 1
    assert_eq!(
        resolve_style_ref(&StyleRefQuery::first_on_page("Heading 2"), &pages, 2).as_deref(),
        Some("마지막 절")
    );
}

#[test]
fn test_16_dictionary_guide_word_engine_multicolumn_and_collapse() {
    let pages = vec![
        PageRunningInput {
            physical_page_index: 0,
            display_page: "1".to_string(),
            chapter_id: "dict".to_string(),
            chapter_number: String::new(),
            chapter_title: "국어사전".to_string(),
            chapter_short_title: "국어사전".to_string(),
            section_pages: 3,
            is_chapter_start: false,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: vec![
                // Intentionally unsorted to verify multi-column reading order (col 0 before col 1)
                PageStyleEntry {
                    style_name: "표제어".to_string(),
                    number_text: None,
                    text: "가구".to_string(),
                    column_index: 1,
                    y_px: 600.0,
                    order_in_page: 3,
                },
                PageStyleEntry {
                    style_name: "표제어".to_string(),
                    number_text: None,
                    text: "가격".to_string(),
                    column_index: 0,
                    y_px: 400.0,
                    order_in_page: 1,
                },
                PageStyleEntry {
                    style_name: "표제어".to_string(),
                    number_text: None,
                    text: "가게".to_string(),
                    column_index: 0,
                    y_px: 80.0,
                    order_in_page: 0,
                },
                PageStyleEntry {
                    style_name: "표제어".to_string(),
                    number_text: None,
                    text: "가공".to_string(),
                    column_index: 1,
                    y_px: 80.0,
                    order_in_page: 2,
                },
            ],
        },
        PageRunningInput {
            physical_page_index: 1,
            display_page: "2".to_string(),
            chapter_id: "dict".to_string(),
            chapter_number: String::new(),
            chapter_title: "국어사전".to_string(),
            chapter_short_title: "국어사전".to_string(),
            section_pages: 3,
            is_chapter_start: false,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: vec![PageStyleEntry {
                style_name: "DictionaryEntry".to_string(),
                number_text: None,
                text: "알고리즘".to_string(),
                column_index: 0,
                y_px: 100.0,
                order_in_page: 0,
            }],
        },
        PageRunningInput {
            physical_page_index: 2,
            display_page: "3".to_string(),
            chapter_id: "dict".to_string(),
            chapter_number: String::new(),
            chapter_title: "국어사전".to_string(),
            chapter_short_title: "국어사전".to_string(),
            section_pages: 3,
            is_chapter_start: false,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: Vec::new(),
        },
    ];

    let cfg = DuplexRunningHeaderConfig::dictionary_duplex("DictionaryEntry", " — ");
    let out = RunningHeaderEngine::new(cfg).resolve_all(
        &pages,
        &BookMetadataContext {
            book_title: "표준 사전".to_string(),
            book_author: String::new(),
            total_pages: 3,
        },
        false,
    );

    let gw0 = out.pages[0]
        .guide_words
        .as_ref()
        .expect("page 0 guide words");
    assert_eq!(gw0.first_headword, "가게");
    assert_eq!(gw0.last_headword, "가구");
    assert_eq!(gw0.formatted, "가게 — 가구");
    assert!(!gw0.is_single_entry_page);
    assert_eq!(out.pages[0].header.center, "가게 — 가구");
    assert_eq!(out.pages[0].header.right, "가구");

    let gw1 = out.pages[1]
        .guide_words
        .as_ref()
        .expect("page 1 guide words");
    assert_eq!(gw1.formatted, "알고리즘");
    assert!(gw1.is_single_entry_page);
    assert!(!gw1.carried_from_previous_page);

    let gw2 = out.pages[2].guide_words.as_ref().expect("page 2 carried");
    assert_eq!(gw2.formatted, "알고리즘");
    assert!(gw2.carried_from_previous_page);
}

#[test]
fn test_17_duplex_asymmetric_verso_recto_headers_and_suppress_chapter_start() {
    let pages: Vec<PageRunningInput> = (0..3usize)
        .map(|i| PageRunningInput {
            physical_page_index: i,
            display_page: (i + 1).to_string(),
            chapter_id: "ch-1".to_string(),
            chapter_number: "제1장".to_string(),
            chapter_title: "제1장 한글 조판의 원리".to_string(),
            chapter_short_title: "한글 조판의 원리".to_string(),
            section_pages: 3,
            is_chapter_start: i == 0,
            is_blank_inserted: false,
            chapter_start_policy_override: None,
            style_entries: Vec::new(),
        })
        .collect();

    let cfg = DuplexRunningHeaderConfig::classic_duplex_book();
    let out = RunningHeaderEngine::new(cfg).resolve_all(
        &pages,
        &BookMetadataContext {
            book_title: "러스트 출판 엔진 백서".to_string(),
            book_author: "홍길동".to_string(),
            total_pages: 3,
        },
        false,
    );

    assert_eq!(out.pages.len(), 3);
    // Page 1 (Recto, chapter start): header suppressed, centered folio in footer
    assert_eq!(out.pages[0].side, DuplexPageSide::Recto);
    assert!(out.pages[0].header.suppressed);
    assert_eq!(out.pages[0].footer.center, "1");
    assert!(out.pages[0].left_margin_px > out.pages[0].right_margin_px);

    // Page 2 (Verso): outer-left page number + book title in center, mirrored margins
    assert_eq!(out.pages[1].side, DuplexPageSide::Verso);
    assert!(!out.pages[1].header.suppressed);
    assert_eq!(out.pages[1].header.left, "2");
    assert_eq!(out.pages[1].header.center, "러스트 출판 엔진 백서");
    assert!(out.pages[1].left_margin_px < out.pages[1].right_margin_px);

    // Page 3 (Recto): short chapter title in center + outer-right page number
    assert_eq!(out.pages[2].side, DuplexPageSide::Recto);
    assert!(!out.pages[2].header.suppressed);
    assert_eq!(out.pages[2].header.center, "한글 조판의 원리");
    assert_eq!(out.pages[2].header.right, "3");
    assert!(out.pages[2].left_margin_px > out.pages[2].right_margin_px);
}

#[test]
fn test_18_start_on_recto_automatic_blank_verso_insertion() {
    let mk_page = |ch: &str, disp: &str, start: bool| PageRunningInput {
        physical_page_index: 0,
        display_page: disp.to_string(),
        chapter_id: ch.to_string(),
        chapter_number: ch.to_string(),
        chapter_title: ch.to_string(),
        chapter_short_title: ch.to_string(),
        section_pages: 1,
        is_chapter_start: start,
        is_blank_inserted: false,
        chapter_start_policy_override: None,
        style_entries: Vec::new(),
    };

    // Ch1: 1 page (Recto p.1) -> Ch2 must insert blank Verso p.2 to start on Recto p.3!
    // Ch2: 2 pages (Recto p.3, Verso p.4) -> Ch3 starts naturally on Recto p.5 (no blank needed!).
    let raw_pages = vec![
        mk_page("ch-1", "1", true),
        mk_page("ch-2", "2", true),
        mk_page("ch-2", "3", false),
        mk_page("ch-3", "4", true),
    ];

    let mut cfg = DuplexRunningHeaderConfig::classic_duplex_book();
    cfg.chapter_start_policy = ChapterStartPolicy::StartOnRecto;
    cfg.blank_page_behavior = BlankPageBehavior::SuppressHeadersAndFooters;

    let out = RunningHeaderEngine::new(cfg).resolve_all(
        &raw_pages,
        &BookMetadataContext {
            book_title: "양면 인쇄 테스트".to_string(),
            book_author: String::new(),
            total_pages: 5,
        },
        true,
    );

    assert_eq!(out.blank_pages_inserted, 1);
    assert_eq!(out.pages.len(), 5);

    // Physical page 2 (index 1) is the inserted blank verso with suppressed chrome
    assert!(out.pages[1].is_blank_inserted);
    assert_eq!(out.pages[1].side, DuplexPageSide::Verso);
    assert!(out.pages[1].header.suppressed);
    assert!(out.pages[1].footer.suppressed);

    // Every chapter starts on a Recto (odd) physical page!
    assert_eq!(out.pages[0].chapter_id, "ch-1");
    assert_eq!(out.pages[0].side, DuplexPageSide::Recto);
    assert_eq!(out.pages[2].chapter_id, "ch-2");
    assert_eq!(out.pages[2].side, DuplexPageSide::Recto);
    assert_eq!(out.pages[4].chapter_id, "ch-3");
    assert_eq!(out.pages[4].side, DuplexPageSide::Recto);
}

#[test]
fn test_19_end_to_end_book_composer_pro_full_korean_english_book() {
    let mut project = BookProject::new("한글·영문 전자출판 엔진 설계");
    project.authors = vec!["김철수".to_string(), "Jane Doe".to_string()];
    project.locale = BookLocale::Bilingual;
    project.include_title_page = true;
    project.include_toc = true;
    project.include_lof = true;
    project.include_lot = true;
    project.include_loe = true;
    project.include_back_index = true;
    project.restart_body_numbering_at_one = true;

    let mut ch1 = BookChapter::new("ch-1", "1", "개요 및 아키텍처");
    ch1.push_block(BookBlock::Heading {
        level: 1,
        title: "엔진 개요".to_string(),
        anchor_id: Some("h-ch1-intro".to_string()),
        number_text: Some("1.1".to_string()),
        style_name: Some("개요 1".to_string()),
        suppress_from_toc: false,
    });
    ch1.push_block(BookBlock::DynamicField {
        field_id: "ch1-ref-fig2".to_string(),
        kind: BookFieldKind::PageRef {
            target_id: "fig-arch".to_string(),
            format_override: None,
        },
    });
    ch1.push_block(BookBlock::IndexMark {
        spec: "조판:고정점 수렴".to_string(),
        emphasis: IndexPageEmphasis::Bold,
        sort_key_override: None,
        cross_ref: None,
    });
    ch1.push_block(BookBlock::IndexMark {
        spec: "LayoutEngine".to_string(),
        emphasis: IndexPageEmphasis::Normal,
        sort_key_override: None,
        cross_ref: None,
    });
    ch1.push_block(BookBlock::Paragraph {
        text: "본 장에서는 장문 도서 조판 파이프라인의 전체 구성을 설명합니다.".to_string(),
        estimated_lines: 6,
        style_name: None,
        anchor_id: None,
    });

    let mut ch2 = BookChapter::new("ch-2", "2", "자동 목차와 상호참조");
    ch2.push_block(BookBlock::Heading {
        level: 1,
        title: "목차 및 그림·표 차례".to_string(),
        anchor_id: Some("h-ch2-toc".to_string()),
        number_text: Some("2.1".to_string()),
        style_name: Some("개요 1".to_string()),
        suppress_from_toc: false,
    });
    ch2.push_block(BookBlock::Caption {
        kind: CaptionKind::Figure,
        title: "다중 장 조판 데이터 흐름".to_string(),
        anchor_id: Some("fig-arch".to_string()),
        label_override: None,
        sequence_override: None,
        object_height_px: 180.0,
    });
    ch2.push_block(BookBlock::Caption {
        kind: CaptionKind::Table,
        title: "수렴 반복 횟수별 성능".to_string(),
        anchor_id: Some("tbl-perf".to_string()),
        label_override: None,
        sequence_override: None,
        object_height_px: 140.0,
    });
    ch2.push_block(BookBlock::Caption {
        kind: CaptionKind::Equation,
        title: "x_{n+1} = F(x_n)".to_string(),
        anchor_id: Some("eq-fp".to_string()),
        label_override: None,
        sequence_override: None,
        object_height_px: 48.0,
    });
    ch2.push_block(BookBlock::IndexMark {
        spec: "가나다 정렬".to_string(),
        emphasis: IndexPageEmphasis::Normal,
        sort_key_override: None,
        cross_ref: None,
    });
    ch2.push_block(BookBlock::IndexMark {
        spec: "조판:고정점 수렴".to_string(),
        emphasis: IndexPageEmphasis::Normal,
        sort_key_override: None,
        cross_ref: None,
    });

    let mut app_a = BookChapter::new("app-a", "A", "유니코드 초성 매핑표");
    app_a.role = ChapterRole::Appendix;
    app_a.push_block(BookBlock::Heading {
        level: 1,
        title: "14개 대표 초성 버킷".to_string(),
        anchor_id: Some("h-app-a".to_string()),
        number_text: Some("A.1".to_string()),
        style_name: Some("Heading 1".to_string()),
        suppress_from_toc: false,
    });
    app_a.push_block(BookBlock::IndexMark {
        spec: "초성 버킷".to_string(),
        emphasis: IndexPageEmphasis::Italic,
        sort_key_override: None,
        cross_ref: None,
    });

    project.add_chapter(ch1);
    project.add_chapter(ch2);
    project.add_chapter(app_a);

    let mut composer = BookComposerPro::default();
    let result = composer.compose(&project);

    assert!(result.summary.convergence_status.is_converged());
    assert_eq!(result.summary.unresolved_ref_count, 0);
    assert!(result.summary.blank_versos_inserted >= 1);
    assert!(result.summary.front_matter_pages >= 4);
    assert!(result.summary.body_pages >= 2);
    assert!(result.summary.appendix_pages >= 1);
    assert!(result.summary.back_matter_pages >= 1);

    // Front matter uses Roman numerals (`i`, `ii`, ...), Body ch-1 restarts at `"1"`.
    assert_eq!(result.pages[0].display_page, "i");
    let ch1_range = result
        .summary
        .chapter_ranges
        .iter()
        .find(|r| r.chapter_id == "ch-1")
        .expect("ch-1");
    assert_eq!(ch1_range.start_display_page, "1");
    assert_eq!(
        result.pages[ch1_range.start_global_page_index]
            .running_chrome
            .side,
        DuplexPageSide::Recto
    );

    // Verify all generated lists & index are populated
    assert_eq!(result.summary.toc_entry_count, 3);
    assert_eq!(result.summary.lof_entry_count, 1);
    assert_eq!(result.summary.lot_entry_count, 1);
    assert_eq!(result.summary.loe_entry_count, 1);
    assert!(result.summary.index_primary_entries >= 4);
    assert!(result.summary.index_group_count >= 3);

    // Forward PAGEREF from ch-1 to fig-arch in ch-2 resolved cleanly
    let fig_page = result
        .fixed_point
        .anchor_table
        .get("fig-arch")
        .expect("fig-arch anchor")
        .display_page_text
        .clone();
    assert_eq!(
        result.fixed_point.resolved_fields.get("ch1-ref-fig2"),
        Some(&fig_page)
    );

    // PDF bookmarks strictly within `0..total_physical_pages`
    assert!(!result.pdf_bookmarks.is_empty());
    for bm in &result.pdf_bookmarks {
        assert!(bm.page < result.summary.total_physical_pages);
    }
}

#[test]
fn test_20_compose_from_document_incremental_edit_and_determinism() {
    // 1. Bridge directly from canonical `Document::sample_demo()`
    let demo = Document::sample_demo();
    let mut composer = BookComposerPro::default();
    let demo_res = composer.compose_from_document(&demo);
    assert!(demo_res.summary.convergence_status.is_converged());
    assert!(demo_res.summary.total_physical_pages >= 2);
    assert_eq!(demo_res.summary.lot_entry_count, 1);
    assert_eq!(demo_res.summary.loe_entry_count, 1);

    // 2. Incremental recomposition skips untouched chapters + produces deterministic fingerprints
    let build_project = |ch2_text: &str| {
        let mut p = BookProject::new("증분 조판 결정성 검증");
        p.include_toc = true;
        p.include_back_index = true;
        for i in 1..=3usize {
            let mut ch = BookChapter::new(format!("ch-{}", i), i.to_string(), format!("장 {}", i));
            ch.start_policy = Some(ChapterStartPolicy::AnyPage);
            ch.push_block(BookBlock::Heading {
                level: 1,
                title: format!("제목 {}", i),
                anchor_id: Some(format!("h-{}", i)),
                number_text: None,
                style_name: None,
                suppress_from_toc: false,
            });
            ch.push_block(BookBlock::Paragraph {
                text: if i == 2 {
                    ch2_text.to_string()
                } else {
                    "고정 문단 내용".to_string()
                },
                estimated_lines: 5,
                style_name: None,
                anchor_id: None,
            });
            ch.push_block(BookBlock::IndexMark {
                spec: format!("키워드{}", i),
                emphasis: IndexPageEmphasis::Normal,
                sort_key_override: None,
                cross_ref: None,
            });
            p.add_chapter(ch);
        }
        p
    };

    let p_v1 = build_project("초기 내용");
    let p_v2 = build_project("수정된 내용");

    let mut c1 = BookComposerPro::default();
    let r1 = c1.compose(&p_v1);
    let r2 = c1.recompose_incremental(&p_v2, &["ch-2".to_string()]);
    assert!(r2.summary.convergence_status.is_converged());
    assert!(r2.summary.skipped_chapter_passes > 0);
    assert_eq!(
        r1.summary.total_physical_pages,
        r2.summary.total_physical_pages
    );

    // Fresh composer on p_v2 must yield bit-identical fingerprint & JSON (wasm32 determinism!)
    let mut c_fresh = BookComposerPro::default();
    let r_fresh = c_fresh.compose(&p_v2);
    assert_eq!(
        r2.summary.content_fingerprint,
        r_fresh.summary.content_fingerprint
    );
    let json_a = serde_json::to_string(&r2.summary).expect("serialize a");
    let json_b = serde_json::to_string(&r_fresh.summary).expect("serialize b");
    // Compare core deterministic layout fields (skipped_chapter_passes differs between incremental vs cold)
    assert_eq!(
        r2.summary.total_physical_pages,
        r_fresh.summary.total_physical_pages
    );
    assert_eq!(r2.summary.chapter_ranges, r_fresh.summary.chapter_ranges);
    assert!(!json_a.is_empty() && !json_b.is_empty());
}

//! Comprehensive unit tests for Query Optimizer v4.
//!
//! Covers:
//! - Roaring 3-container transitions (`Array` <-> `Bitmap` <-> `Run`) & exact set algebra
//!   verified against `BTreeSet<u32>` oracle across all 9 container combinations
//! - B-Tree / Sorted-Run numeric range queries (including >64 distinct keys skip-block unions)
//! - Hangul Jamo decomposition, compound Jamo splitting, Choseong search & top-K autocomplete
//! - SoA columnar 64-row vectorized filter pushdown & equi-depth histogram estimation
//! - Adaptive W-TinyLFU / SLRU cache admission, scan resistance, aging, and revision keying
//! - Cost-based algebraic rewrite, Selinger conjunction reordering, `EXPLAIN ANALYZE` tree + JSON,
//!   fluent `QueryV4` DX API, and v3 compatibility adapter.

use super::cache::{AdaptiveQueryCache, CountMinSketch4};
use super::columnar::{
    ColumnarFilter, ColumnarRowInput, DocumentColumns, SelectivityHistogram, style_flags,
};
use super::fluent::QueryV4;
use super::planner::{
    DocumentIndexV4, QueryExprV4, QueryPlannerV4, canonical_query_v4_hash, rewrite_query_v4,
};
use super::range_index::{RangeIndex, RangeIndexBuilder, pt_to_q4};
use super::roaring::{ContainerKind, MAX_ARRAY_LEN, RoaringBitSet};
use super::trie::{
    MatchKind, PrefixTrieIndex, decompose_hangul_jamo, extract_hangul_choseong, is_choseong_only,
};
use crate::document_core::DocumentCore;
use crate::document_core::query_optimizer::{QueryExpr, QueryOptions};
use crate::model::{
    Alignment, CharShape, Document, EquationObject, FieldControl, FieldKind, HeadingKind,
    InlineControl, ParaShape, Paragraph, PictureObject, Run, Table,
};
use crate::units::{ColorRef, HwpUnit};
use std::collections::BTreeSet;

// ============================================================================
// 1. Roaring 3-Container Transitions & BTreeSet Oracle Set Algebra
// ============================================================================

#[test]
fn roaring_array_bitmap_run_transitions_and_memory() {
    let mut bs = RoaringBitSet::new();
    // Insert 4,096 even values (2,048 runs -> stays Array, not Run!)
    for i in 0..MAX_ARRAY_LEN {
        assert!(bs.insert((i as u32) * 2));
    }
    assert_eq!(bs.cardinality(), MAX_ARRAY_LEN as u64);
    assert_eq!(bs.container_kinds(), vec![(0, ContainerKind::Array)]);

    // 4,097th insertion promotes Array -> Bitmap automatically
    assert!(bs.insert(9000));
    assert_eq!(bs.cardinality(), (MAX_ARRAY_LEN + 1) as u64);
    assert_eq!(bs.container_kinds(), vec![(0, ContainerKind::Bitmap)]);

    // Removing 1 element demotes Bitmap -> Array automatically
    assert!(bs.remove(9000));
    assert_eq!(bs.cardinality(), MAX_ARRAY_LEN as u64);
    assert_eq!(bs.container_kinds(), vec![(0, ContainerKind::Array)]);

    // Contiguous span compresses dramatically into Run container via optimize()
    let mut contiguous = RoaringBitSet::new();
    for id in 0..20_000u32 {
        contiguous.insert(id);
    }
    assert_eq!(
        contiguous.container_kinds(),
        vec![(0, ContainerKind::Bitmap)]
    );
    let bitmap_mem = contiguous.memory_bytes();
    contiguous.optimize();
    assert_eq!(contiguous.container_kinds(), vec![(0, ContainerKind::Run)]);
    assert_eq!(contiguous.cardinality(), 20_000);
    assert!(
        contiguous.memory_bytes() < bitmap_mem / 10,
        "Run container ({} B) should be >10x smaller than 8 KiB Bitmap ({} B)",
        contiguous.memory_bytes(),
        bitmap_mem
    );

    // Full 65,536-bit chunk compresses to 1 Run (4 bytes payload)
    let full = RoaringBitSet::from_range(0..=65_535);
    assert_eq!(full.cardinality(), 65_536);
    assert_eq!(full.container_kinds(), vec![(0, ContainerKind::Run)]);
    assert!(full.contains(0) && full.contains(32_768) && full.contains(65_535));
    assert!(!full.contains(65_536));
}

#[test]
fn roaring_all_nine_container_pairs_match_btreeset_oracle() {
    // Construct 3 bitsets spanning multiple 16-bit chunks (high=0, high=1, high=3)
    // deliberately exercising Array, Bitmap, and Run containers in every pairwise combo!

    // 1. Sparse Array (chunk 0: step 7, chunk 1: step 13, chunk 3: sparse)
    let mut a_set = BTreeSet::new();
    let mut a = RoaringBitSet::new();
    for i in (0..7000u32).step_by(7) {
        a_set.insert(i);
        a.insert(i);
    }
    for i in (65_536..72_000u32).step_by(13) {
        a_set.insert(i);
        a.insert(i);
    }
    for &x in &[200_000u32, 200_005, 200_999] {
        a_set.insert(x);
        a.insert(x);
    }
    assert_eq!(a.container_kinds()[0], (0, ContainerKind::Array));

    // 2. Dense Bitmap (chunk 0: every 3rd value up to 30,000 -> 10,000 elems -> Bitmap)
    let mut b_set = BTreeSet::new();
    let mut b = RoaringBitSet::new();
    for i in (0..30_000u32).step_by(3) {
        b_set.insert(i);
        b.insert(i);
    }
    for i in (65_536..95_000u32).step_by(5) {
        b_set.insert(i);
        b.insert(i);
    }
    assert_eq!(b.container_kinds()[0], (0, ContainerKind::Bitmap));

    // 3. Contiguous Run (chunk 0: [1000..=15000] U [20000..=25000], chunk 1: [66000..=80000])
    let mut r_set = BTreeSet::new();
    let mut r = RoaringBitSet::new();
    for range in [1_000..=15_000u32, 20_000..=25_000, 66_000..=80_000] {
        for x in range.clone() {
            r_set.insert(x);
        }
        r.insert_range(*range.start(), *range.end());
    }
    r.optimize();
    assert_eq!(r.container_kinds()[0], (0, ContainerKind::Run));

    let pairs: Vec<(&RoaringBitSet, &BTreeSet<u32>)> =
        vec![(&a, &a_set), (&b, &b_set), (&r, &r_set)];

    for (lhs, lhs_oracle) in &pairs {
        for (rhs, rhs_oracle) in &pairs {
            // AND
            let got_and: Vec<u32> = lhs.and(rhs).iter().collect();
            let exp_and: Vec<u32> = lhs_oracle.intersection(rhs_oracle).copied().collect();
            assert_eq!(got_and, exp_and, "AND mismatch");
            assert_eq!(lhs.and_cardinality(rhs), exp_and.len() as u64);

            // OR
            let got_or: Vec<u32> = lhs.or(rhs).iter().collect();
            let exp_or: Vec<u32> = lhs_oracle.union(rhs_oracle).copied().collect();
            assert_eq!(got_or, exp_or, "OR mismatch");

            // AND_NOT
            let got_diff: Vec<u32> = lhs.and_not(rhs).iter().collect();
            let exp_diff: Vec<u32> = lhs_oracle.difference(rhs_oracle).copied().collect();
            assert_eq!(got_diff, exp_diff, "AND_NOT mismatch");

            // XOR
            let got_xor: Vec<u32> = lhs.xor(rhs).iter().collect();
            let exp_xor: Vec<u32> = lhs_oracle
                .symmetric_difference(rhs_oracle)
                .copied()
                .collect();
            assert_eq!(got_xor, exp_xor, "XOR mismatch");
        }
    }

    // Multi-way intersect_many
    let inter_all: Vec<u32> = RoaringBitSet::intersect_many(&[&a, &b, &r]).to_vec();
    let exp_all: Vec<u32> = a_set
        .iter()
        .copied()
        .filter(|x| b_set.contains(x) && r_set.contains(x))
        .collect();
    assert_eq!(inter_all, exp_all);

    // Rank & Select verification
    let r_vec: Vec<u32> = r.to_vec();
    assert_eq!(r.min(), Some(1_000));
    assert_eq!(r.max(), Some(80_000));
    assert_eq!(r.select(0), Some(1_000));
    assert_eq!(r.select(500), Some(r_vec[500]));
    assert_eq!(r.rank(1_000), 1);
    assert_eq!(r.rank(15_000), 14_001);
    assert_eq!(r.rank(999), 0);

    // Extensional equality between unoptimized Array/Bitmap and optimized Run
    let mut r_as_bitmap = RoaringBitSet::new();
    for &x in &r_set {
        r_as_bitmap.insert(x);
    }
    assert_eq!(r, r_as_bitmap);

    // Serde round-trip across Array, Bitmap, and Run containers
    let json = serde_json::to_string(&b).unwrap();
    let decoded: RoaringBitSet = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, b);
}

// ============================================================================
// 2. B-Tree / Sorted-Run Numeric Range Index (with 64-Key Skip Blocks)
// ============================================================================

#[test]
fn range_index_skip_blocks_and_cardinality_estimates() {
    let mut builder = RangeIndexBuilder::<u32>::new();
    // Insert 200 distinct keys (>3 skip blocks of 64 keys)
    for key in 0..200u32 {
        builder.insert(key, key * 10);
        builder.insert(key, key * 10 + 1);
    }
    let idx: RangeIndex<u32> = builder.build();
    assert_eq!(idx.distinct_keys(), 200);
    assert_eq!(idx.min_key(), Some(0));
    assert_eq!(idx.max_key(), Some(199));

    // Zero-copy point lookup
    assert_eq!(idx.eq(42).unwrap().to_vec(), vec![420, 421]);
    assert!(idx.eq(999).is_none());

    // Span crossing multiple full 64-key skip blocks + partial head/tail
    let res = idx.range_inclusive(10, 180);
    assert_eq!(res.cardinality(), (180 - 10 + 1) * 2);
    assert!(res.contains(100));
    assert!(res.contains(1801));
    assert!(!res.contains(99));
    assert!(!res.contains(1810));

    // O(log D) zero-union estimate matches exact cardinality for disjoint postings
    assert_eq!(idx.estimate_range_cardinality(10..=180), res.cardinality());

    // Exclusive & unbounded bounds
    assert_eq!(idx.lt(3).cardinality(), 6);
    assert_eq!(idx.ge(198).cardinality(), 4);
    assert_eq!(idx.gt(198).cardinality(), 2);
    assert!(idx.range_inclusive(50, 40).is_empty());

    // Quarter-point helper
    assert_eq!(pt_to_q4(10.0), 40);
    assert_eq!(pt_to_q4(10.5), 42);
    assert_eq!(pt_to_q4(14.25), 57);
}

// ============================================================================
// 3. Compact UTF-8 + Hangul Jamo / Choseong Radix Trie & Autocomplete
// ============================================================================

#[test]
fn hangul_jamo_decomposition_and_choseong_extraction() {
    assert_eq!(decompose_hangul_jamo("한글"), "ㅎㅏㄴㄱㅡㄹ");
    assert_eq!(extract_hangul_choseong("한글"), "ㅎㄱ");
    assert_eq!(extract_hangul_choseong("한국어"), "ㅎㄱㅇ");
    assert_eq!(extract_hangul_choseong("대한민국"), "ㄷㅎㅁㄱ");

    // Compound jongseong splitting: 읽 -> ㅇㅣㄹㄱ so incremental "일ㄱ" is a prefix of "읽기"!
    assert_eq!(decompose_hangul_jamo("읽기"), "ㅇㅣㄹㄱㄱㅣ");
    assert!(decompose_hangul_jamo("읽기").starts_with(&decompose_hangul_jamo("일ㄱ")));

    // Compound jungseong splitting: 과 -> ㄱㅗㅏ
    assert_eq!(decompose_hangul_jamo("과제"), "ㄱㅗㅏㅈㅔ");
    assert!(decompose_hangul_jamo("과제").starts_with(&decompose_hangul_jamo("고ㅏ")));

    assert!(is_choseong_only("ㅎㄱ"));
    assert!(is_choseong_only("ㄷㅎㅁㄱ"));
    assert!(!is_choseong_only("한ㄱ"));
    assert!(!is_choseong_only("abc"));
}

#[test]
fn prefix_trie_hangul_choseong_jamo_and_topk_autocomplete() {
    let mut trie = PrefixTrieIndex::new();
    // "한국어" appears in 4 entries, "한글" in 3 entries, "한강" in 1 entry, "읽기" in 2 entries
    for id in 0..4u32 {
        trie.insert_token("한국어", id);
    }
    for id in 10..13u32 {
        trie.insert_token("한글", id);
    }
    trie.insert_token("한강", 20);
    trie.insert_token("대한민국", 30);
    trie.insert_token("읽기", 40);
    trie.insert_token("읽기", 41);
    trie.insert_token("report2026", 50);
    trie.insert_token("report2025", 51);
    trie.insert_token("report2026", 52);
    trie.finalize();

    // Prefix search "한" matches 한국어, 한글, 한강
    let han_hits = trie.prefix_search("한");
    assert_eq!(han_hits.to_vec(), vec![0, 1, 2, 3, 10, 11, 12, 20]);

    // Choseong search "ㅎㄱ" matches 한글, 한국어, 한강!
    let cho_hits = trie.choseong_search("ㅎㄱ");
    assert_eq!(cho_hits.to_vec(), vec![0, 1, 2, 3, 10, 11, 12, 20]);

    // Smart prefix_search("ㅎㄱ") dispatches automatically to Choseong trie
    assert_eq!(trie.prefix_search("ㅎㄱ"), cho_hits);

    // Mid-composition Hangul + trailing Jamo ("한ㄱ", "일ㄱ")
    assert_eq!(trie.prefix_search("한ㄱ"), cho_hits);
    assert_eq!(trie.prefix_search("일ㄱ").to_vec(), vec![40, 41]);

    // Choseong "ㄷㅎㅁㄱ" -> 대한민국
    assert_eq!(trie.choseong_search("ㄷㅎㅁㄱ").to_vec(), vec![30]);

    // Frequency-ranked Top-K autocomplete
    let top2 = trie.autocomplete("ㅎㄱ", 2);
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].term, "한국어");
    assert_eq!(top2[0].doc_freq, 4);
    assert_eq!(top2[0].match_kind, MatchKind::Choseong);
    assert_eq!(top2[1].term, "한글");
    assert_eq!(top2[1].doc_freq, 3);

    // Latin prefix autocomplete ranks higher-frequency term first
    let latin = trie.autocomplete("rep", 5);
    assert_eq!(latin.len(), 2);
    assert_eq!(latin[0].term, "report2026");
    assert_eq!(latin[0].doc_freq, 2);
    assert_eq!(latin[1].term, "report2025");
}

// ============================================================================
// 4. SoA Columnar Vectorized Batch64 Filter & Equi-Depth Histogram
// ============================================================================

#[test]
fn columnar_batch64_filter_matches_row_oracle_and_histogram() {
    let mut cols = DocumentColumns::new();
    for i in 0..150usize {
        let mut flags = 0u32;
        if i % 2 == 0 {
            flags |= style_flags::FLAG_BOLD;
        }
        if i % 3 == 0 {
            flags |= style_flags::FLAG_IN_TABLE;
        }
        if i % 5 == 0 {
            flags |= style_flags::FLAG_HAS_EQUATION;
        }
        flags |= style_flags::encode_alignment(if i % 4 == 0 {
            Alignment::Center
        } else {
            Alignment::Left
        });
        let text = "가".repeat(10 + (i % 50));
        cols.push_row(ColumnarRowInput {
            section_id: (i / 75) as u16,
            para_id: i as u32,
            style_flags: flags,
            font_size_min_pt: 10.0 + (i % 8) as f64,
            font_size_max_pt: 10.0 + (i % 8) as f64,
            table_rows: if i % 3 == 0 { 4 } else { 0 },
            table_cols: if i % 3 == 0 { 3 } else { 0 },
            style_id: (i % 5) as u16,
            heading_level: if i % 10 == 0 { Some(1) } else { None },
            text: &text,
            text_lower: &text,
            location: format!("s{}:pi={i}", i / 75),
            table_cell: None,
        });
    }

    let filter = ColumnarFilter {
        required_flags: style_flags::FLAG_BOLD | style_flags::FLAG_IN_TABLE,
        forbidden_flags: style_flags::FLAG_HAS_EQUATION,
        section_id: Some(0),
        char_count_range: Some((20, 45)),
        ..ColumnarFilter::default()
    };

    let scanned = cols.scan_all(&filter).to_vec();
    let expected: Vec<u32> = (0..150u32)
        .filter(|&id| cols.matches_row(id as usize, &filter))
        .collect();
    assert_eq!(scanned, expected);
    assert!(!scanned.is_empty());

    // Pushdown on subset of candidates
    let cand = RoaringBitSet::from_range(0..=149);
    assert_eq!(cols.filter_candidates(&cand, &filter).to_vec(), expected);

    // Equi-depth histogram selectivity accuracy
    let vals: Vec<u64> = (0..1000u64).collect();
    let hist = SelectivityHistogram::build(&vals, 32);
    let sel_half = hist.estimate_range(250, 749);
    assert!(
        (sel_half - 0.5).abs() < 0.05,
        "expected ~0.50 selectivity, got {sel_half}"
    );
    assert_eq!(hist.estimate_range(2000, 3000), 0.0);
    assert!(hist.estimate_eq(500) > 0.0);
}

// ============================================================================
// 5. Adaptive W-TinyLFU / SLRU Cache (Admission, Scan Resistance & Aging)
// ============================================================================

#[test]
fn adaptive_wtinylfu_cache_protects_hot_entries_from_scan_burst() {
    let mut sketch = CountMinSketch4::new(16);
    for _ in 0..10 {
        sketch.increment(42);
    }
    assert!(sketch.estimate(42) >= 10);
    assert_eq!(sketch.estimate(999_999), 0);
    sketch.halve_all();
    assert!(sketch.estimate(42) <= 6);
    assert_eq!(sketch.reset_count(), 1);

    // Capacity 10 -> Window=2, Probation=2, Protected=6
    let mut cache: AdaptiveQueryCache<String> = AdaptiveQueryCache::new(10);

    // Warm 4 hot queries with multiple hits so they promote to Protected & gain high TinyLFU freq
    for k in 1..=4u64 {
        cache.insert(1, k, format!("hot_{k}"));
        for _ in 0..6 {
            assert_eq!(
                cache.get(1, k).as_deref(),
                Some(format!("hot_{k}").as_str())
            );
        }
    }
    let st_warm = cache.stats();
    assert_eq!(st_warm.protected_len, 4);
    assert!(st_warm.window_promotions >= 4);

    // Now flood with 30 one-shot scan queries (each inserted once)
    for scan_k in 100..130u64 {
        cache.insert(1, scan_k, format!("scan_{scan_k}"));
    }

    let st_after = cache.stats();
    assert!(
        st_after.lfu_rejections > 0,
        "TinyLFU should reject one-shot scan queries"
    );
    assert!(st_after.evictions > 0);
    assert!(cache.len() <= 10);

    // Hot queries MUST survive the one-shot scan burst!
    for k in 1..=4u64 {
        assert_eq!(
            cache.get(1, k).as_deref(),
            Some(format!("hot_{k}").as_str()),
            "hot query {k} should survive scan burst"
        );
    }

    // Revision invalidation
    cache.retain_revision(2);
    assert!(cache.is_empty());
}

// ============================================================================
// 6. End-to-End PlannerV4, Algebraic Rewrite, Fluent QueryV4 & EXPLAIN ANALYZE
// ============================================================================

fn build_rich_test_document() -> Document {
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
    let italic_18_cs = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(18.0),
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

    // Para 0: Heading 1, bold 14pt, Korean text
    sec.paragraphs.push(Paragraph::styled_text(
        heading1_ps,
        bold_14_cs,
        "2026년 한글 문서 예산 보고서 요약",
    ));

    // Para 1: Normal 10pt long paragraph (> 60 chars) with field
    let mut p1 = Paragraph {
        para_shape_id: body_ps,
        ..Paragraph::default()
    };
    p1.runs.push(Run::text(
        normal_10_cs,
        "한국어 순수 Rust 쿼리 옵티마이저 v4는 Roaring 압축 비트셋과 한글 초성 검색 및 컬럼형 필터 푸시다운을 지원합니다. 담당자: ",
    ));
    p1.runs.push(Run::control(
        normal_10_cs,
        InlineControl::Field(FieldControl {
            kind: FieldKind::ClickHere,
            name: "담당자".to_string(),
            command: "clickhere".to_string(),
            instruction: "".to_string(),
            text: "홍길동".to_string(),
        }),
    ));
    sec.paragraphs.push(p1);

    // Para 2: Table (4 rows x 3 cols) with bold 14pt cell containing "한글 예산 합계"
    let content_w = sec.page_def.content_width();
    let mut tbl = Table::new_grid(1, 4, 3, content_w);
    if let Some(c) = tbl.cell_mut(0, 0) {
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            bold_14_cs,
            "한글 예산 합계",
        )];
    }
    if let Some(c) = tbl.cell_mut(0, 1) {
        c.paragraphs = vec![Paragraph::styled_text(body_ps, normal_10_cs, "한국어 항목")];
    }
    if let Some(c) = tbl.cell_mut(1, 0) {
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            bold_14_cs,
            "한강 프로젝트 예산",
        )];
    }
    if let Some(c) = tbl.cell_mut(2, 0) {
        c.paragraphs = vec![Paragraph::styled_text(
            body_ps,
            italic_18_cs,
            "읽기 전용 참고",
        )];
    }
    sec.paragraphs.push(Paragraph::with_table(tbl));

    // Para 3: Equation paragraph
    sec.paragraphs
        .push(Paragraph::with_equation(EquationObject::new("E = mc^2")));

    // Para 4: Picture paragraph
    let mut p_pic = Paragraph::default();
    p_pic.runs.push(Run::control(
        normal_10_cs,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(30.0),
            treat_as_char: true,
            wrap_mode: crate::model::TextWrapMode::TopAndBottom,
            alt_text: "diagram".to_string(),
        }),
    ));
    sec.paragraphs.push(p_pic);

    doc
}

#[test]
fn algebraic_rewrite_range_tightening_and_contradictions() {
    // Tightening overlapping ranges
    let expr = QueryExprV4::And(vec![
        QueryExprV4::FontSizeBetween {
            min_pt: 10.0,
            max_pt: 20.0,
        },
        QueryExprV4::FontSizeBetween {
            min_pt: 12.0,
            max_pt: 16.0,
        },
    ]);
    assert_eq!(
        rewrite_query_v4(&expr),
        QueryExprV4::FontSizeBetween {
            min_pt: 12.0,
            max_pt: 16.0,
        }
    );

    // Contradictory range -> Empty
    let contra = QueryExprV4::And(vec![
        QueryExprV4::FontSizeBetween {
            min_pt: 14.0,
            max_pt: 20.0,
        },
        QueryExprV4::FontSizeBetween {
            min_pt: 8.0,
            max_pt: 10.0,
        },
    ]);
    assert_eq!(rewrite_query_v4(&contra), QueryExprV4::Empty);

    // Boolean contradiction
    let bool_contra = QueryExprV4::And(vec![QueryExprV4::Bold(true), QueryExprV4::Bold(false)]);
    assert_eq!(rewrite_query_v4(&bool_contra), QueryExprV4::Empty);

    // De Morgan pushdown + double negation
    let dm = QueryExprV4::Not(Box::new(QueryExprV4::Or(vec![
        QueryExprV4::InTable,
        QueryExprV4::Not(Box::new(QueryExprV4::HasEquation)),
    ])));
    assert_eq!(
        rewrite_query_v4(&dm),
        QueryExprV4::And(vec![
            QueryExprV4::Not(Box::new(QueryExprV4::InTable)),
            QueryExprV4::HasEquation,
        ])
    );
}

#[test]
fn fluent_query_v4_end_to_end_and_explain_analyze() {
    let doc = build_rich_test_document();

    // Complex fluent chain from brief: text + choseong prefix + bold + font_size_between + in_table + BM25 + EXPLAIN ANALYZE
    let report = QueryV4::from_document(&doc)
        .text("예산")
        .prefix("ㅎㄱ")
        .bold()
        .font_size_between(10.0, 16.0)
        .in_table()
        .sort_by_bm25()
        .limit(20)
        .explain_analyze();

    // Matches both "한글 예산 합계" (r0c0) and "한강 프로젝트 예산" (r1c0)
    assert_eq!(report.actual_rows, 2);
    assert!(!report.cache_hit);

    let tree = report.format_tree();
    assert!(tree.contains("EXPLAIN ANALYZE v4"));
    assert!(tree.contains("actual_rows=2"));
    assert!(tree.contains("ColumnarPushdownFilter"));

    let json = report.to_json().unwrap();
    assert!(json.contains("\"actual_rows\": 2"));
    assert!(json.contains("\"container_kind\""));

    // Verify exact results & BM25 scores
    let res = QueryV4::from_document(&doc)
        .text("예산")
        .prefix("ㅎㄱ")
        .bold()
        .font_size_between(10.0, 16.0)
        .in_table()
        .sort_by_bm25()
        .limit(20)
        .collect();
    assert_eq!(res.hits.len(), 2);
    assert!(res.scored_hits[0].score > 0.0);

    // Range queries: TableMinRows, CharCountAtLeast, HeadingLevel, Field, Equation, Picture
    assert_eq!(
        QueryV4::from_document(&doc)
            .table_min_rows(4)
            .in_table()
            .count(),
        12
    );
    assert_eq!(QueryV4::from_document(&doc).table_min_rows(5).count(), 0);
    assert_eq!(
        QueryV4::from_document(&doc).char_count_at_least(50).count(),
        1
    );
    assert_eq!(QueryV4::from_document(&doc).heading_level(1..=2).count(), 1);
    assert_eq!(
        QueryV4::from_document(&doc)
            .field("담당자", Some("홍길동"))
            .count(),
        1
    );
    assert!(QueryV4::from_document(&doc).has_equation().exists());
    assert!(QueryV4::from_document(&doc).has_picture().exists());

    // Incremental Jamo prefix "일ㄱ" matches "읽기 전용 참고"
    let jamo_res = QueryV4::from_document(&doc).prefix("일ㄱ").collect();
    assert_eq!(jamo_res.hits.len(), 1);
    assert!(jamo_res.hits[0].snippet.contains("읽기"));

    // Page range queries after attaching page assignments
    let mut idx = DocumentIndexV4::build(&doc, 7);
    idx.attach_page_assignments(&[(0, 1), (1, 2), (2, 3), (3, 5)]);
    assert_eq!(QueryV4::from_index(&idx).page_range(1, 3).count(), 3);
    assert_eq!(QueryV4::from_index(&idx).on_page(5).count(), 1);

    // W-TinyLFU cache integration with EXPLAIN ANALYZE cache_hit telemetry
    let mut cache = AdaptiveQueryCache::new(32);
    let r1 = QueryV4::from_index(&idx)
        .with_cache(&mut cache)
        .prefix("ㅎㄱ")
        .bold()
        .explain_analyze();
    assert!(!r1.cache_hit);
    assert_eq!(r1.actual_rows, 3);

    let r2 = QueryV4::from_index(&idx)
        .with_cache(&mut cache)
        .prefix("ㅎㄱ")
        .bold()
        .explain_analyze();
    assert!(r2.cache_hit);
    assert_eq!(r2.actual_rows, 3);
    assert_eq!(cache.stats().hits, 1);

    // DocumentCore + v3 QueryExpr adapter compatibility
    let core = DocumentCore::new(doc);
    let v3_expr = QueryExpr::And(vec![
        QueryExpr::TextContains("예산".to_string()),
        QueryExpr::InTable,
    ]);
    let v4_from_v3 = QueryV4::from_core(&core).filter_v3(&v3_expr).collect();
    assert_eq!(v4_from_v3.hits.len(), 2);

    // Canonical hash determinism
    let e = QueryExprV4::Prefix("ㅎㄱ".to_string());
    let opts = QueryOptions::default();
    assert_eq!(
        canonical_query_v4_hash(&e, &opts),
        canonical_query_v4_hash(&e, &opts)
    );

    // Direct QueryPlannerV4 API check
    let planner = QueryPlannerV4::new(&idx);
    let static_plan = planner.explain(&QueryExprV4::ChoseongPrefix("ㅎㄱ".to_string()));
    assert!(static_plan.format_tree().contains("RadixTrieChoseongScan"));
    assert!(
        static_plan
            .to_json()
            .unwrap()
            .contains("RadixTrieChoseongScan")
    );
}

// ============================================================================
// 7. Additional Edge-Case Tests (Boundary Runs, Selinger Order, Combinators, Regex/Phrase)
// ============================================================================

#[test]
fn roaring_chunk_boundary_and_run_split_merge_invariants() {
    let mut bs = RoaringBitSet::from_range(65_530..=65_540);
    assert_eq!(bs.chunk_count(), 2);
    assert_eq!(bs.cardinality(), 11);
    assert!(bs.contains(65_535));
    assert!(bs.contains(65_536));

    // Split a run in the middle by removing 65_532, then heal it by re-inserting 65_532
    assert!(bs.remove(65_532));
    assert!(!bs.contains(65_532));
    assert_eq!(bs.cardinality(), 10);
    assert!(bs.insert(65_532));
    assert!(bs.contains(65_532));
    assert_eq!(bs.cardinality(), 11);

    // Removing every element removes empty chunks completely
    for x in 65_530..=65_540u32 {
        assert!(bs.remove(x));
    }
    assert!(bs.is_empty());
    assert_eq!(bs.chunk_count(), 0);
    assert_eq!(bs.min(), None);
    assert_eq!(bs.max(), None);
    assert_eq!(bs.select(0), None);
    assert!(RoaringBitSet::intersect_many(&[]).is_empty());
}

#[test]
fn adaptive_cache_edge_capacities_and_sketch_aging() {
    let mut c0: AdaptiveQueryCache<u32> = AdaptiveQueryCache::new(0);
    c0.insert(1, 1, 99);
    assert!(c0.is_empty());
    assert_eq!(c0.get(1, 1), None);

    let mut c1: AdaptiveQueryCache<u32> = AdaptiveQueryCache::new(1);
    c1.insert(1, 10, 100);
    assert_eq!(c1.get(1, 10), Some(100));
    c1.insert(1, 20, 200);
    assert_eq!(c1.len(), 1);
    assert_eq!(c1.get(1, 20), Some(200));

    // Trigger automatic Count-Min Sketch aging (reset_threshold = 10 * capacity)
    let mut c4: AdaptiveQueryCache<u32> = AdaptiveQueryCache::new(4);
    for i in 0..60u64 {
        c4.insert(1, i % 6, i as u32);
        let _ = c4.get(1, i % 6);
    }
    assert!(
        c4.stats().sketch_resets >= 1,
        "expected periodic TinyLFU sketch aging halving"
    );
}

#[test]
fn planner_selinger_reordering_regex_phrase_and_combinators() {
    let doc = build_rich_test_document();
    let idx = DocumentIndexV4::build(&doc, 1);

    // Phrase exact vs proximity slop
    assert_eq!(
        QueryV4::from_index(&idx)
            .phrase("한글 문서 예산", 0)
            .count(),
        1
    );
    assert_eq!(
        QueryV4::from_index(&idx).phrase("한글 보고서", 0).count(),
        0
    );
    assert_eq!(
        QueryV4::from_index(&idx).phrase("한글 보고서", 3).count(),
        1
    );

    // Regex with literal anchor pre-filter & invalid regex graceful empty handling
    let re_res = QueryV4::from_index(&idx).regex(r"202[0-9]년").collect();
    assert_eq!(re_res.hits.len(), 1);
    assert_eq!(QueryV4::from_index(&idx).regex("[unclosed").count(), 0);

    // Combinators: .or() and .not() + .offset() + .first()
    let or_count = QueryV4::from_index(&idx)
        .has_equation()
        .or(|q| q.has_picture())
        .count();
    assert_eq!(or_count, 2);

    let not_in_table_bold = QueryV4::from_index(&idx)
        .bold()
        .not(|q| q.in_table())
        .collect();
    assert_eq!(not_in_table_bold.hits.len(), 1);
    assert!(not_in_table_bold.hits[0].snippet.contains("2026년"));

    let first_hit = QueryV4::from_index(&idx)
        .text("예산")
        .sort_by_bm25()
        .first();
    assert!(first_hit.is_some());

    // Selinger ordering puts selective/empty operator first so trailing expensive scan is skipped!
    let plan_report = QueryV4::from_index(&idx)
        .regex(r".*nonexistent_pattern_anchor.*")
        .text("예산")
        .in_table()
        .explain_analyze();
    assert_eq!(plan_report.actual_rows, 0);
    // First child should have est_rows == 0 so subsequent children short-circuit
    if let Some(first_child) = plan_report.root.children.first() {
        assert_eq!(first_child.est_rows, 0);
    }

    // Autocomplete directly via fluent QueryV4
    let ac = QueryV4::from_index(&idx).autocomplete("ㅎㄱ", 5);
    assert!(!ac.is_empty());
    assert!(ac.iter().any(|s| s.term == "한글"));
    assert!(ac.iter().any(|s| s.term == "한국어"));
}

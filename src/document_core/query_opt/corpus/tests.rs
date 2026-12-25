//! Comprehensive Clean-Room Test Suite for `document_core::query_opt::corpus` (18 Tests).

use super::*;
use crate::document_core::query_opt::corpus::bm25f_ranker::WeightedQueryTerm;
use crate::document_core::query_opt::corpus::facets_snippets::HighlightQuery;
use crate::document_core::query_opt::ext::hql::{HqlErrorKind, HqlExplainMode, HqlSortDir};
use crate::model::Document;
use std::collections::HashMap;

/// Deterministic 100-document Korean/English multi-format corpus generator.
fn build_100_doc_corpus(shard_count: usize) -> CorpusIndex {
    let mut corpus = CorpusIndex::with_shards(shard_count);
    let formats = [
        CorpusDocFormat::Hwp5,
        CorpusDocFormat::Hwpx,
        CorpusDocFormat::Hml,
        CorpusDocFormat::Hwp3,
        CorpusDocFormat::Pdf,
    ];
    let authors = ["김철수", "이영희", "박민수", "정수진", "홍길동"];
    let topics = [
        ("예산안 심의", "공공 기관 디지털 전환 예산안을 심의합니다."),
        (
            "계약서 검토",
            "표준 용역 계약서를 법률 팀에서 검토하였습니다.",
        ),
        ("보안 정책", "한글 문서 보안 정책과 매크로 차단 지침입니다."),
        (
            "연구 보고서",
            "인공지능 자연어 처리 및 대한민국 공공 데이터 분석 연구.",
        ),
        (
            "회의록 정리",
            "공공 행정 혁신 기관 협의체 정기 회의록입니다.",
        ),
    ];

    for i in 0..100u32 {
        let fmt = formats[(i as usize) % formats.len()];
        let author = authors[(i as usize) % authors.len()];
        let (topic_title, topic_body) = topics[(i as usize) % topics.len()];
        let year = 2024 + (i % 3); // 2024, 2025, 2026
        let month = (i % 12) + 1;
        let day = (i % 28) + 1;
        let date_yyyymmdd = year * 10_000 + month * 100 + day;
        let page_count = (i % 60) + 1;

        let table_count = if i % 2 == 0 { (i % 4) + 1 } else { 0 };
        let eq_count = if i % 3 == 0 { (i % 3) + 1 } else { 0 };
        let image_count = if i % 4 == 0 { (i % 5) + 1 } else { 0 };

        let mut flags = 0u32;
        if i % 10 == 0 {
            flags |= doc_flags::HAS_MACRO;
        }
        if i % 15 == 0 {
            flags |= doc_flags::HAS_THREAT;
        }
        if i % 5 == 0 {
            flags |= doc_flags::HAS_FOOTNOTE;
        }

        // Inject rich multi-sentence body with varying term density for BM25F & WAND testing
        let extra_budget = if i % 7 == 0 {
            "2026년도 추가 예산안 편성과 공공기관 예산 집행 투명성 강화 방안을 논의합니다. 예산안 집행 결과를 매 분기 공개합니다."
        } else {
            "일반 행정 업무 절차와 문서 표준화 기준을 안내합니다. 세부 일정은 별첨을 참고하세요."
        };

        let input = CorpusDocInput {
            path: format!("/corpus/2026/doc_{i:03}.{}", fmt.as_str()),
            format: fmt,
            title: format!("제{i}호 {topic_title} 문서"),
            author: author.to_string(),
            date_yyyymmdd,
            page_count,
            para_count: 10 + (i % 40),
            table_count,
            eq_count,
            image_count,
            flags,
            headings: vec![
                format!("제1장 {topic_title} 개요"),
                "제2장 세부 추진 계획".to_string(),
            ],
            body_paragraphs: vec![
                topic_body.to_string(),
                extra_budget.to_string(),
                format!("문서 일련번호 DOC{i:03} 작성자 {author} 검토 완료."),
            ],
            table_cells: if table_count > 0 {
                vec![
                    format!("항목 {i}"),
                    "예산 500억원".to_string(),
                    "공공기관".to_string(),
                ]
            } else {
                Vec::new()
            },
            footnotes: if (flags & doc_flags::HAS_FOOTNOTE) != 0 {
                vec!["각주: 본 문서는 대한민국 행정 표준 서식을 준수합니다.".to_string()]
            } else {
                Vec::new()
            },
        };
        corpus.add_document(input);
    }

    corpus
}

#[test]
fn test_01_100_doc_corpus_indexing_and_stats() {
    let corpus = build_100_doc_corpus(4);
    let stats = corpus.stats();

    assert_eq!(stats.shard_count, 4);
    assert_eq!(stats.live_docs, 100);
    assert_eq!(stats.tombstoned_docs, 0);
    assert_eq!(stats.per_shard_live_docs.iter().sum::<u64>(), 100);
    // Monotonic doc_ids 1..=100 mod 4 split evenly 25 per shard
    assert_eq!(stats.per_shard_live_docs, vec![25, 25, 25, 25]);
    assert!(stats.total_terms > 30);
    assert!(stats.total_choseong_terms > 20);
    assert!(stats.total_posting_blocks > 0);
    assert!(stats.total_posting_bytes > 0);
    assert!(stats.roaring_memory_bytes > 0);
    assert!(!stats.compaction_recommended);

    // Verify path lookup & metadata fidelity
    let id0 = corpus
        .doc_id_by_path("/corpus/2026/doc_000.hwp5")
        .expect("doc 0 exists");
    let meta0 = corpus.get_meta(id0).expect("meta 0 exists");
    assert_eq!(meta0.format, CorpusDocFormat::Hwp5);
    assert_eq!(meta0.author, "김철수");
    assert!(meta0.has_table());
    assert!(meta0.has_equation());
    assert!(meta0.has_image());
    assert!(meta0.has_macro());
    assert!(meta0.has_threat());
}

#[test]
fn test_02_exact_phrase_query() {
    let mut corpus = CorpusIndex::with_shards(2);

    let d_exact = corpus.add_document(CorpusDocInput {
        path: "exact.hwpx".to_string(),
        title: "안내서".to_string(),
        body_paragraphs: vec!["대한민국 공공 기관 표준 서식입니다.".to_string()],
        ..CorpusDocInput::default()
    });
    let d_reversed = corpus.add_document(CorpusDocInput {
        path: "reversed.hwpx".to_string(),
        title: "역순".to_string(),
        body_paragraphs: vec!["기관 공공 순서가 바뀐 문장입니다.".to_string()],
        ..CorpusDocInput::default()
    });
    let d_separated = corpus.add_document(CorpusDocInput {
        path: "separated.hwpx".to_string(),
        title: "분리".to_string(),
        body_paragraphs: vec!["공공 행정 혁신 기관 보고서입니다.".to_string()],
        ..CorpusDocInput::default()
    });
    // Cross-field boundary: "공공" at end of Title, "기관" at start of Body must NOT match exact phrase!
    let d_cross_field = corpus.add_document(CorpusDocInput {
        path: "cross.hwpx".to_string(),
        title: "공공".to_string(),
        body_paragraphs: vec!["기관 운영 규정".to_string()],
        ..CorpusDocInput::default()
    });

    let req = CorpusSearchRequest::default().with_phrase("공공 기관", 0);
    let resp = corpus.search(&req);

    let ids: Vec<CorpusDocId> = resp.hits.iter().map(|h| h.doc_id).collect();
    assert_eq!(ids, vec![d_exact]);
    assert!(!ids.contains(&d_reversed));
    assert!(!ids.contains(&d_separated));
    assert!(!ids.contains(&d_cross_field));
}

#[test]
fn test_03_proximity_phrase_query_slop() {
    let mut corpus = CorpusIndex::with_shards(2);

    let d_exact = corpus.add_document(CorpusDocInput {
        path: "p0.hwpx".to_string(),
        body_paragraphs: vec!["공공 기관 업무 매뉴얼".to_string()],
        ..CorpusDocInput::default()
    });
    let d_gap2 = corpus.add_document(CorpusDocInput {
        path: "p2.hwpx".to_string(),
        body_paragraphs: vec!["공공 행정 혁신 기관 협력 방안".to_string()],
        ..CorpusDocInput::default()
    });
    let d_gap5 = corpus.add_document(CorpusDocInput {
        path: "p5.hwpx".to_string(),
        body_paragraphs: vec!["공공 정책 수립 절차 평가 기준 위원회 기관 보고서".to_string()],
        ..CorpusDocInput::default()
    });

    // Inline quoted proximity syntax `"공공 기관"~3`
    let req = CorpusSearchRequest::for_query("\"공공 기관\"~3");
    let resp = corpus.search(&req);

    let ids: Vec<CorpusDocId> = resp.hits.iter().map(|h| h.doc_id).collect();
    assert!(ids.contains(&d_exact));
    assert!(ids.contains(&d_gap2));
    assert!(
        !ids.contains(&d_gap5),
        "gap of 6 words must not match slop ~3"
    );
    assert_eq!(resp.total_hits, 2);
}

#[test]
fn test_04_korean_morphological_stemming() {
    let mut corpus = CorpusIndex::with_shards(2);

    let d1 = corpus.add_document(CorpusDocInput {
        path: "contract.hwp5".to_string(),
        title: "표준 용역 계약서를 작성합니다".to_string(),
        body_paragraphs: vec!["본 예산안에서 주요 항목을 확정하였습니다.".to_string()],
        ..CorpusDocInput::default()
    });
    let _d2 = corpus.add_document(CorpusDocInput {
        path: "unrelated.hwp5".to_string(),
        title: "일기 예보".to_string(),
        body_paragraphs: vec!["오늘은 맑고 화창한 날씨입니다.".to_string()],
        ..CorpusDocInput::default()
    });

    for query in ["계약서", "예산안", "작성"] {
        let resp = corpus.search(&CorpusSearchRequest::for_query(query));
        assert_eq!(
            resp.total_hits, 1,
            "stem query `{query}` should match inflected Korean doc"
        );
        assert_eq!(resp.hits[0].doc_id, d1);
    }
}

#[test]
fn test_05_hangul_choseong_dual_field_search() {
    let mut corpus = CorpusIndex::with_shards(3);

    let d_single = corpus.add_document(CorpusDocInput {
        path: "single.hwpx".to_string(),
        title: "공공기관 경영평가".to_string(),
        body_paragraphs: vec!["대한민국 공공기관 혁신 지침".to_string()],
        ..CorpusDocInput::default()
    });
    let d_two_word = corpus.add_document(CorpusDocInput {
        path: "two.hwpx".to_string(),
        title: "공공 기관 협의회".to_string(),
        body_paragraphs: vec!["한글 표준 문서 체계".to_string()],
        ..CorpusDocInput::default()
    });
    let d_korean = corpus.add_document(CorpusDocInput {
        path: "kr.hwpx".to_string(),
        title: "한국어 형태소 분석".to_string(),
        body_paragraphs: vec!["자연어 처리 연구".to_string()],
        ..CorpusDocInput::default()
    });

    // "ㄱㄱㄱㄱ" matches BOTH single-word "공공기관" AND adjacent 2-word "공공 기관"
    let r_gggg = corpus.search(&CorpusSearchRequest::default().with_choseong("ㄱㄱㄱㄱ"));
    let ids_gggg: Vec<CorpusDocId> = r_gggg.hits.iter().map(|h| h.doc_id).collect();
    assert!(ids_gggg.contains(&d_single));
    assert!(ids_gggg.contains(&d_two_word));
    assert!(!ids_gggg.contains(&d_korean));

    // "ㄷㅎㅁㄱ" matches "대한민국"
    let r_dhmg = corpus.search(&CorpusSearchRequest::for_query("ㄷㅎㅁㄱ"));
    assert_eq!(r_dhmg.total_hits, 1);
    assert_eq!(r_dhmg.hits[0].doc_id, d_single);

    // Prefix Choseong "ㅎㄱ" matches both "한글" (ㅎㄱ) and "한국어" (ㅎㄱㅇ)
    let r_hg = corpus.search(&CorpusSearchRequest::default().with_choseong("ㅎㄱ"));
    let ids_hg: Vec<CorpusDocId> = r_hg.hits.iter().map(|h| h.doc_id).collect();
    assert!(ids_hg.contains(&d_two_word));
    assert!(ids_hg.contains(&d_korean));
}

#[test]
fn test_06_bm25f_field_weights_ordering() {
    let mut corpus = CorpusIndex::with_shards(1);

    // Controlled documents: identical length per field, target word "혁신" placed in ONE field each
    let make_doc = |path: &str, field: CorpusField| -> CorpusDocInput {
        let filler = "일반 문서 내용 확인 테스트".to_string();
        let with_kw = "일반 문서 혁신 확인 테스트".to_string();
        CorpusDocInput {
            path: path.to_string(),
            title: if field == CorpusField::Title {
                with_kw.clone()
            } else {
                filler.clone()
            },
            headings: vec![if field == CorpusField::Heading {
                with_kw.clone()
            } else {
                filler.clone()
            }],
            body_paragraphs: vec![if field == CorpusField::Body {
                with_kw.clone()
            } else {
                filler.clone()
            }],
            table_cells: vec![if field == CorpusField::TableCell {
                with_kw.clone()
            } else {
                filler.clone()
            }],
            footnotes: vec![if field == CorpusField::Footnote {
                with_kw
            } else {
                filler
            }],
            date_yyyymmdd: 20260101,
            ..CorpusDocInput::default()
        }
    };

    let d_footnote = corpus.add_document(make_doc("fn.hwp5", CorpusField::Footnote));
    let d_body = corpus.add_document(make_doc("body.hwp5", CorpusField::Body));
    let d_table = corpus.add_document(make_doc("tbl.hwp5", CorpusField::TableCell));
    let d_heading = corpus.add_document(make_doc("hd.hwp5", CorpusField::Heading));
    let d_title = corpus.add_document(make_doc("title.hwp5", CorpusField::Title));

    // Add background docs so IDF is well-defined
    for j in 0..10 {
        corpus.add_document(CorpusDocInput {
            path: format!("bg_{j}.hwp5"),
            title: "배경 문서 제목 자료 모음".to_string(),
            headings: vec!["배경 개요 설명 정리 목록".to_string()],
            body_paragraphs: vec!["배경 문단 내용 설명 참고".to_string()],
            table_cells: vec!["배경 표 셀 데이터 값".to_string()],
            footnotes: vec!["배경 각주 주석 설명 항목".to_string()],
            ..CorpusDocInput::default()
        });
    }

    let resp = corpus.search(&CorpusSearchRequest::for_query("혁신").with_limit(10));
    let ranked: Vec<CorpusDocId> = resp.hits.iter().map(|h| h.doc_id).collect();
    assert_eq!(
        ranked,
        vec![d_title, d_heading, d_table, d_body, d_footnote],
        "BM25F must rank Title(3.0) > Heading(2.0) > TableCell(1.2) > Body(1.0) > Footnote(0.7)"
    );
    // Verify strictly descending scores
    for w in resp.hits.windows(2) {
        assert!(w[0].score > w[1].score);
    }
}

#[test]
fn test_07_block_max_wand_exact_topk_equivalence_vs_exhaustive() {
    // Build a 240-document corpus across 2 shards (120 docs/shard = 8 posting blocks/shard!)
    // so Block-Max WAND genuinely skips multiple non-competitive blocks.
    let mut corpus = CorpusIndex::with_shards(2);
    for i in 0..240u32 {
        let is_elite = i < 6; // Early high-scoring docs raise the WAND threshold quickly!
        let title = if is_elite {
            "예산안 공공기관 디지털 혁신 핵심 보고서 예산안".to_string()
        } else {
            format!("일반 행정 문서 제{i}호")
        };
        let body = if is_elite {
            "예산안 심의와 공공기관 디지털 혁신 전략을 상세히 수립합니다. 예산안 집행과 혁신 성과를 점검합니다.".to_string()
        } else if i % 2 == 0 {
            "일반 행정 보고서 예산안 참고 자료입니다. 여러 부서의 일상 업무 내용을 길게 정리한 문서로서 기본 절차와 안내 사항을 포함합니다.".to_string()
        } else {
            "기관 내부 공지 사항 및 일정 안내입니다. 모든 부서는 디지털 문서를 표준 양식으로 제출하세요.".to_string()
        };
        corpus.add_document(CorpusDocInput {
            path: format!("/wand/doc_{i:03}.hwpx"),
            format: CorpusDocFormat::Hwpx,
            title,
            author: if i % 2 == 0 { "김철수" } else { "이영희" }.to_string(),
            date_yyyymmdd: 20250101 + (i % 360),
            page_count: (i % 30) + 1,
            body_paragraphs: vec![body],
            ..CorpusDocInput::default()
        });
    }

    let queries = [
        vec!["예산안", "디지털", "혁신"],
        vec!["예산안", "공공기관"],
        vec!["디지털", "행정", "보고서"],
    ];
    let cfg = Bm25fConfig::default();

    let mut total_blocks_skipped = 0u64;
    for q_terms in &queries {
        let terms_vec: Vec<String> = q_terms.iter().map(|&s| s.to_string()).collect();
        let global_stats = GlobalCorpusStats::collect(corpus.sharded_index(), &terms_vec, &[]);
        let weighted: Vec<WeightedQueryTerm> = terms_vec
            .iter()
            .map(|t| WeightedQueryTerm {
                key: t.clone(),
                weight: 1.0,
                idf: global_stats.term_idf(t),
                is_choseong: false,
            })
            .collect();

        for &k in &[1usize, 3, 5, 10, 25, 50] {
            let (wand_hits, wand_stats) = block_max_wand_top_k(
                corpus.sharded_index(),
                &weighted,
                &global_stats,
                &cfg,
                k,
                None,
                None,
            );
            let exact_hits = exhaustive_bm25f_top_k(
                corpus.sharded_index(),
                &weighted,
                &global_stats,
                &cfg,
                k,
                None,
                None,
            );

            assert_eq!(
                wand_hits.len(),
                exact_hits.len(),
                "Top-{k} length mismatch for {q_terms:?}"
            );
            for (rank, (wh, eh)) in wand_hits.iter().zip(exact_hits.iter()).enumerate() {
                assert_eq!(
                    wh.doc_id, eh.doc_id,
                    "Top-{k} rank {rank} doc_id mismatch for {q_terms:?}: wand={} vs exact={}",
                    wh.doc_id, eh.doc_id
                );
                assert!(
                    (wh.score - eh.score).abs() < 1e-11,
                    "Top-{k} rank {rank} score mismatch: wand={} vs exact={}",
                    wh.score,
                    eh.score
                );
            }
            if k <= 5 {
                total_blocks_skipped += wand_stats.blocks_skipped;
            }
        }
    }

    assert!(
        total_blocks_skipped > 0,
        "Block-Max WAND must skip non-competitive blocks on Top-K queries"
    );
}

#[test]
fn test_08_bm25f_tie_breaking_recency_and_doc_id() {
    let mut corpus = CorpusIndex::with_shards(2);

    let d_old = corpus.add_document(CorpusDocInput {
        path: "old.hwp5".to_string(),
        title: "동일 문서".to_string(),
        body_paragraphs: vec!["동일 본문 키워드".to_string()],
        date_yyyymmdd: 20240115,
        ..CorpusDocInput::default()
    });
    let d_mid = corpus.add_document(CorpusDocInput {
        path: "mid.hwp5".to_string(),
        title: "동일 문서".to_string(),
        body_paragraphs: vec!["동일 본문 키워드".to_string()],
        date_yyyymmdd: 20250620,
        ..CorpusDocInput::default()
    });
    let d_new_a = corpus.add_document(CorpusDocInput {
        path: "new_a.hwp5".to_string(),
        title: "동일 문서".to_string(),
        body_paragraphs: vec!["동일 본문 키워드".to_string()],
        date_yyyymmdd: 20260301,
        ..CorpusDocInput::default()
    });
    let d_new_b = corpus.add_document(CorpusDocInput {
        path: "new_b.hwp5".to_string(),
        title: "동일 문서".to_string(),
        body_paragraphs: vec!["동일 본문 키워드".to_string()],
        date_yyyymmdd: 20260301,
        ..CorpusDocInput::default()
    });

    // Default TieBreakMode::RecencyThenDocId -> newest date first, then smaller doc_id
    let resp = corpus.search(&CorpusSearchRequest::for_query("키워드").with_limit(10));
    let ids: Vec<CorpusDocId> = resp.hits.iter().map(|h| h.doc_id).collect();
    assert_eq!(ids, vec![d_new_a, d_new_b, d_mid, d_old]);

    // TieBreakMode::DocIdAsc -> ascending doc_id
    let cfg = Bm25fConfig {
        tie_breaker: TieBreakMode::DocIdAsc,
        ..Bm25fConfig::default()
    };
    let mut req = CorpusSearchRequest::for_query("키워드").with_limit(10);
    req.bm25f_override = Some(cfg);
    let resp_asc = corpus.search(&req);
    let ids_asc: Vec<CorpusDocId> = resp_asc.hits.iter().map(|h| h.doc_id).collect();
    assert_eq!(ids_asc, vec![d_old, d_mid, d_new_a, d_new_b]);
}

#[test]
fn test_09_roaring_facet_filtering_and_exact_counts() {
    let corpus = build_100_doc_corpus(4);

    let filter = FacetFilter::default()
        .with_format(CorpusDocFormat::Hwp5)
        .with_format(CorpusDocFormat::Hwpx)
        .with_date_range(20250101, 20261231)
        .with_page_range(1, 40)
        .with_has_table(true);

    let matched_bm = corpus.facet_index().evaluate_filter(&filter);
    let agg = corpus.facet_index().compute_facets(&matched_bm);

    // Brute-force ground-truth verification across all 100 docs
    let mut expected_ids = Vec::new();
    let mut fmt_counts: HashMap<String, u64> = HashMap::new();
    let mut author_counts: HashMap<String, u64> = HashMap::new();
    let mut eq_count = 0u64;
    let mut img_count = 0u64;
    let mut macro_or_threat = 0u64;

    for raw_id in 1..=100u32 {
        let meta = corpus.get_meta(CorpusDocId(raw_id)).expect("live doc");
        let ok = (meta.format == CorpusDocFormat::Hwp5 || meta.format == CorpusDocFormat::Hwpx)
            && meta.date_yyyymmdd >= 20250101
            && meta.date_yyyymmdd <= 20261231
            && meta.page_count >= 1
            && meta.page_count <= 40
            && meta.has_table();
        if ok {
            expected_ids.push(raw_id);
            *fmt_counts
                .entry(meta.format.as_str().to_string())
                .or_insert(0) += 1;
            *author_counts.entry(meta.author.clone()).or_insert(0) += 1;
            if meta.has_equation() {
                eq_count += 1;
            }
            if meta.has_image() {
                img_count += 1;
            }
            if meta.has_macro_or_threat() {
                macro_or_threat += 1;
            }
        }
    }

    assert_eq!(matched_bm.to_vec(), expected_ids);
    assert_eq!(agg.total_matched, expected_ids.len() as u64);
    assert_eq!(agg.has_table_count, expected_ids.len() as u64);
    assert_eq!(agg.has_equation_count, eq_count);
    assert_eq!(agg.has_image_count, img_count);
    assert_eq!(agg.has_macro_or_threat_count, macro_or_threat);

    for b in &agg.by_format {
        assert_eq!(fmt_counts.get(&b.key).copied().unwrap_or(0), b.count);
    }
    for b in &agg.by_author {
        assert_eq!(author_counts.get(&b.key).copied().unwrap_or(0), b.count);
    }
}

#[test]
fn test_10_snippet_highlighter_two_sentence_window_and_spans() {
    let analyzer = crate::document_core::query_opt::ext::korean_analyzer::KoreanAnalyzer::new();
    let cfg = SnippetConfig::default();
    let hl = SnippetHighlighter::new(&cfg, &analyzer);

    let stored = StoredDocText {
        title: "문서 제목".to_string(),
        heading: "서론".to_string(),
        body: "첫 번째 문장은 배경 설명입니다. 두 번째 문장은 일반 절차입니다. \
               세 번째 문장에서 <보안> 예산안을 심의합니다. 네 번째 문장은 공공기관 디지털 혁신 계획을 다룹니다. \
               다섯 번째 문장은 마무리 인사입니다."
            .to_string(),
        table_cell: String::new(),
        footnote: String::new(),
    };

    let hq = HighlightQuery {
        terms: vec!["예산안".to_string(), "혁신".to_string()],
        ..HighlightQuery::default()
    };

    let snippet = hl.extract(&stored, &hq).expect("snippet extracted");
    assert_eq!(snippet.field, CorpusField::Body);
    // Must pick the 2-sentence window covering sentences 2..4 (3rd & 4th sentences)
    assert_eq!(snippet.sentence_range, (2, 4));
    assert!(snippet.raw_text.contains("예산안을"));
    assert!(snippet.raw_text.contains("혁신"));
    assert!(snippet.highlighted_html.contains("<mark>예산안을</mark>"));
    assert!(snippet.highlighted_html.contains("<mark>혁신</mark>"));
    // HTML special characters like `<보안>` must be safely escaped outside `<mark>`
    assert!(snippet.highlighted_html.contains("&lt;보안&gt;"));

    // Verify every HighlightSpan's byte & char offsets align with `raw_text`
    assert_eq!(snippet.spans.len(), 2);
    for sp in &snippet.spans {
        let by_bytes = &snippet.raw_text[sp.byte_start..sp.byte_end];
        let by_chars: String = snippet
            .raw_text
            .chars()
            .skip(sp.char_start)
            .take(sp.char_end - sp.char_start)
            .collect();
        assert_eq!(by_bytes, by_chars);
    }
}

#[test]
fn test_11_incremental_update_tombstone_delete_and_compaction() {
    let mut corpus = CorpusIndex::with_shards(2);

    let d1 = corpus.add_document(CorpusDocInput {
        path: "/docs/a.hwpx".to_string(),
        format: CorpusDocFormat::Hwpx,
        title: "구버전 알파 보고서".to_string(),
        author: "홍길동".to_string(),
        body_paragraphs: vec!["고유키워드알파 내용입니다.".to_string()],
        table_count: 1,
        ..CorpusDocInput::default()
    });
    let d2 = corpus.add_document(CorpusDocInput {
        path: "/docs/b.hwpx".to_string(),
        format: CorpusDocFormat::Hwpx,
        title: "베타 보고서".to_string(),
        author: "김철수".to_string(),
        body_paragraphs: vec!["고유키워드베타 내용입니다.".to_string()],
        ..CorpusDocInput::default()
    });

    // Update d1 via upsert_by_path: old keyword vanishes, new keyword appears
    let d1_new = corpus.upsert_by_path(CorpusDocInput {
        path: "/docs/a.hwpx".to_string(),
        format: CorpusDocFormat::Hwpx,
        title: "신버전 감마 보고서".to_string(),
        author: "홍길동".to_string(),
        body_paragraphs: vec!["고유키워드감마 개정 내용입니다.".to_string()],
        table_count: 2,
        ..CorpusDocInput::default()
    });
    assert_ne!(d1_new, d1);
    assert_eq!(
        corpus
            .search(&CorpusSearchRequest::for_query("고유키워드알파"))
            .total_hits,
        0
    );
    let r_gamma = corpus.search(&CorpusSearchRequest::for_query("고유키워드감마"));
    assert_eq!(r_gamma.total_hits, 1);
    assert_eq!(r_gamma.hits[0].doc_id, d1_new);

    // Tombstone delete d2
    assert!(corpus.delete_document(d2));
    assert!(!corpus.delete_document(d2)); // idempotent
    assert_eq!(
        corpus
            .search(&CorpusSearchRequest::for_query("고유키워드베타"))
            .total_hits,
        0
    );
    assert_eq!(corpus.stats().live_docs, 1);
    assert_eq!(corpus.stats().tombstoned_docs, 2);

    // Synchronous background-free compaction purges all tombstones and empty terms
    let report = corpus.compact();
    assert_eq!(report.tombstones_purged, 2);
    assert!(report.postings_removed > 0);
    assert!(report.empty_terms_removed > 0);
    assert!(report.bytes_after <= report.bytes_before);
    assert_eq!(corpus.stats().tombstoned_docs, 0);
    assert_eq!(corpus.stats().live_docs, 1);

    // Remaining live doc is still fully searchable after compaction
    let after = corpus.search(&CorpusSearchRequest::for_query("고유키워드감마"));
    assert_eq!(after.total_hits, 1);
    assert_eq!(after.hits[0].doc_id, d1_new);
}

#[test]
fn test_12_h2ci_binary_roundtrip_and_zero_copy_view() {
    let corpus = build_100_doc_corpus(4);
    let bytes = corpus.to_h2ci_bytes();

    // Zero-copy header + shard directory inspection
    assert_eq!(&bytes[0..4], H2CI_MAGIC);
    let view = H2ciZeroCopyView::parse(&bytes).expect("valid H2CI view");
    let hdr = view.header();
    assert_eq!(hdr.version, H2CI_VERSION);
    assert_eq!(hdr.shard_count, 4);
    assert_eq!(hdr.live_doc_count, 100);
    assert_eq!(view.shard_count(), 4);
    for s in 0..4 {
        let entry = view.shard_entry(s).expect("shard entry");
        assert_eq!(entry.live_docs, 25);
        assert!(view.shard_payload_slice(s).is_some());
    }

    // Full decode round-trip
    let restored = CorpusIndex::from_h2ci_bytes(&bytes).expect("decode H2CI");
    assert_eq!(restored.stats().live_docs, 100);
    assert_eq!(restored.stats().shard_count, 4);

    // Search scores, phrase positions, Choseong, and facets must match 100% identically!
    let req = CorpusSearchRequest::for_query("\"공공 기관\"~3 예산안")
        .with_facets(FacetFilter::default().with_has_table(true))
        .with_limit(10);
    let orig_resp = corpus.search(&req);
    let rest_resp = restored.search(&req);

    assert_eq!(orig_resp.total_hits, rest_resp.total_hits);
    assert_eq!(orig_resp.facets, rest_resp.facets);
    assert_eq!(orig_resp.hits.len(), rest_resp.hits.len());
    for (a, b) in orig_resp.hits.iter().zip(rest_resp.hits.iter()) {
        assert_eq!(a.doc_id, b.doc_id);
        assert!((a.score - b.score).abs() < 1e-12);
    }

    // Tamper detection: flipping 1 payload byte must fail CRC-32 validation
    let mut tampered = bytes.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0x01;
    assert!(matches!(
        CorpusIndex::from_h2ci_bytes(&tampered),
        Err(CorpusCodecError::ChecksumMismatch { .. })
    ));

    // Invalid magic detection
    let mut bad_magic = bytes;
    bad_magic[0] = b'X';
    assert!(matches!(
        CorpusIndex::inspect_h2ci_header(&bad_magic),
        Err(CorpusCodecError::InvalidMagic { .. })
    ));
}

#[test]
fn test_13_federated_hql_where_facet_pushdown_and_contains() {
    let corpus = build_100_doc_corpus(4);

    let res = corpus
        .query_hql(
            r#"SELECT * FROM corpus
               WHERE format = "hwpx" AND has_table = true AND CONTAINS("예산안")
               ORDER BY bm25 DESC
               LIMIT 10"#,
        )
        .expect("federated HQL succeeds");

    assert!(res.response.total_hits > 0);
    assert!(!res.response.hits.is_empty());
    for hit in &res.response.hits {
        assert_eq!(hit.meta.format, CorpusDocFormat::Hwpx);
        assert!(hit.meta.has_table());
        assert!(hit.score > 0.0);
        assert!(hit.snippet.is_some());
    }
    // Descending BM25F score check
    for w in res.response.hits.windows(2) {
        assert!(w[0].score >= w[1].score);
    }
}

#[test]
fn test_14_federated_hql_phrase_fuzzy_choseong() {
    let mut corpus = CorpusIndex::with_shards(2);
    let d1 = corpus.add_document(CorpusDocInput {
        path: "d1.hwpx".to_string(),
        format: CorpusDocFormat::Hwpx,
        title: "한글 공공기관 안내".to_string(),
        body_paragraphs: vec!["공공 행정 혁신 기관에서 한글 문서를 배포합니다.".to_string()],
        ..CorpusDocInput::default()
    });
    let _d2 = corpus.add_document(CorpusDocInput {
        path: "d2.hwpx".to_string(),
        format: CorpusDocFormat::Hwpx,
        title: "기타 문서".to_string(),
        body_paragraphs: vec!["관련 없는 문장입니다.".to_string()],
        ..CorpusDocInput::default()
    });

    // PHRASE proximity ~3
    let r_phrase = corpus
        .query_hql(r#"WHERE PHRASE("공공 기관"~3) ORDER BY bm25 DESC"#)
        .expect("phrase HQL");
    assert_eq!(r_phrase.response.total_hits, 1);
    assert_eq!(r_phrase.response.hits[0].doc_id, d1);

    // FUZZY~1 ("한굴" -> "한글", Jamo edit distance 1!)
    let r_fuzzy1 = corpus
        .query_hql(r#"WHERE FUZZY~1("한굴")"#)
        .expect("fuzzy prefix HQL");
    assert_eq!(r_fuzzy1.response.total_hits, 1);
    assert_eq!(r_fuzzy1.response.hits[0].doc_id, d1);

    let r_fuzzy2 = corpus
        .query_hql(r#"WHERE FUZZY("한굴"~1)"#)
        .expect("fuzzy inner HQL");
    assert_eq!(r_fuzzy2.response.total_hits, 1);
    assert_eq!(r_fuzzy2.response.hits[0].doc_id, d1);

    // CHOSEONG ("ㄱㄱㄱㄱ" -> "공공기관")
    let r_cho = corpus
        .query_hql(r#"WHERE CHOSEONG("ㄱㄱㄱㄱ")"#)
        .expect("choseong HQL");
    assert_eq!(r_cho.response.total_hits, 1);
    assert_eq!(r_cho.response.hits[0].doc_id, d1);
}

#[test]
fn test_15_federated_hql_group_by_and_order_by_date_pages() {
    let corpus = build_100_doc_corpus(4);

    // GROUP BY format across all 100 docs -> 5 formats x 20 docs each
    let g_fmt = corpus
        .query_hql(r#"SELECT * FROM corpus GROUP BY format ORDER BY date DESC LIMIT 5 OFFSET 2"#)
        .expect("group by format");
    assert_eq!(g_fmt.response.total_hits, 100);
    assert_eq!(g_fmt.groups.len(), 5);
    assert_eq!(g_fmt.groups.iter().map(|b| b.count).sum::<u64>(), 100);
    for b in &g_fmt.groups {
        assert_eq!(b.count, 20);
    }
    assert_eq!(g_fmt.response.hits.len(), 5);
    for w in g_fmt.response.hits.windows(2) {
        assert!(w[0].meta.date_yyyymmdd >= w[1].meta.date_yyyymmdd);
    }

    // ORDER BY pages ASC with date BETWEEN and author IN
    let q_pages = corpus
        .query_hql(
            r#"WHERE author IN ("김철수", "이영희") AND date BETWEEN 20250101 AND 20261231
               GROUP BY author
               ORDER BY pages ASC
               LIMIT 10"#,
        )
        .expect("order by pages");
    assert!(q_pages.response.total_hits > 0);
    assert_eq!(q_pages.groups.len(), 2);
    for w in q_pages.response.hits.windows(2) {
        assert!(w[0].meta.page_count <= w[1].meta.page_count);
    }
}

#[test]
fn test_16_federated_hql_explain_and_explain_analyze() {
    let corpus = build_100_doc_corpus(4);

    let explain_res = corpus
        .query_hql(
            r#"EXPLAIN SELECT * FROM corpus
               WHERE format = "hwpx" AND has_table = true AND CONTAINS("예산안")
               GROUP BY year
               ORDER BY bm25 DESC
               LIMIT 10"#,
        )
        .expect("EXPLAIN HQL");

    assert_eq!(explain_res.ast.explain, HqlExplainMode::Explain);
    let plan = explain_res.explain.expect("explain plan populated");
    assert_eq!(plan.shard_count, 4);
    assert_eq!(plan.total_live_docs, 100);
    assert_eq!(plan.facet_pushdown_predicates, 2);
    assert!(plan.facet_pushdown_selectivity > 0.0 && plan.facet_pushdown_selectivity < 1.0);
    assert_eq!(plan.strategy, ExecutionStrategy::BlockMaxWandTopK);
    assert!(plan.actual_total_hits.is_none());

    let tree = plan.format_tree();
    assert!(tree.contains("GlobalTopKMerge"));
    assert!(tree.contains("RoaringGroupBy"));
    assert!(tree.contains("RoaringFacetPushdown"));
    assert!(tree.contains("BlockMaxWandTopK"));

    // EXPLAIN ANALYZE executes and fills actual telemetry
    let analyze_res = corpus
        .query_hql(
            r#"EXPLAIN ANALYZE WHERE format = "hwpx" AND CONTAINS("예산안") ORDER BY bm25 DESC LIMIT 5"#,
        )
        .expect("EXPLAIN ANALYZE HQL");
    let a_plan = analyze_res.explain.expect("analyze plan populated");
    assert_eq!(
        a_plan.actual_total_hits,
        Some(analyze_res.response.total_hits)
    );
    assert!(a_plan.actual_wand_stats.is_some());
    assert!(a_plan.format_tree().contains("Actual: total_hits="));
}

#[test]
fn test_17_federated_hql_error_diagnostics_and_did_you_mean() {
    // Empty query
    let err_empty = parse_corpus_hql("   ").unwrap_err();
    assert_eq!(err_empty.kind, HqlErrorKind::EmptyQuery);

    // Unknown field with typo -> Myers did_you_mean suggestion
    let err_typo = parse_corpus_hql(r#"WHERE formatt = "hwpx""#).unwrap_err();
    assert_eq!(err_typo.kind, HqlErrorKind::UnknownField);
    assert_eq!(err_typo.did_you_mean.as_deref(), Some("format"));
    assert!(
        err_typo
            .format_pretty(r#"WHERE formatt = "hwpx""#)
            .contains("format")
    );

    // Unclosed string literal
    let err_unclosed = parse_corpus_hql(r#"WHERE CONTAINS("예산안)"#).unwrap_err();
    assert_eq!(err_unclosed.kind, HqlErrorKind::UnclosedDelimiter);

    // Unknown ORDER BY field with typo
    let err_order = parse_corpus_hql(r#"WHERE has_table ORDER BY pagez DESC"#).unwrap_err();
    assert_eq!(err_order.kind, HqlErrorKind::UnknownField);
    assert_eq!(err_order.did_you_mean.as_deref(), Some("pages"));
}

#[test]
fn test_18_model_document_ingestion_and_parallel_shard_consistency() {
    // 1. Ingest a real clean-room IR Document::sample_demo()
    let demo = Document::sample_demo();
    let mut single_doc_corpus = CorpusIndex::with_shards(2);
    let demo_id = single_doc_corpus.add_model_document("/demo/sample.hwp5", &demo);
    let demo_meta = single_doc_corpus.get_meta(demo_id).expect("demo meta");
    assert_eq!(demo_meta.title, demo.summary.title);
    assert_eq!(demo_meta.author, demo.summary.author);
    assert!(demo_meta.para_count > 0);

    let demo_search = single_doc_corpus.search(&CorpusSearchRequest::for_query("데모"));
    assert_eq!(demo_search.total_hits, 1);
    assert_eq!(demo_search.hits[0].doc_id, demo_id);

    // 2. Compare 1-shard sequential vs 4-shard parallel execution over identical 100-doc corpus:
    // Global corpus IDF & global avg field lengths must yield 100% IDENTICAL Top-K & scores!
    let c1 = build_100_doc_corpus(1);
    let c4 = build_100_doc_corpus(4);

    let req = CorpusSearchRequest::for_query("예산안 공공기관 디지털")
        .with_facets(FacetFilter::default().with_date_range(20240101, 20261231))
        .with_order_by(CorpusOrderBy {
            field: CorpusOrderField::Bm25f,
            direction: HqlSortDir::Desc,
        })
        .with_limit(20);

    let r1 = c1.search(&req);
    let r4 = c4.search(&req);

    assert_eq!(r1.total_hits, r4.total_hits);
    assert_eq!(r1.facets, r4.facets);
    assert_eq!(r1.hits.len(), r4.hits.len());
    for (h1, h4) in r1.hits.iter().zip(r4.hits.iter()) {
        assert_eq!(h1.doc_id, h4.doc_id);
        assert!(
            (h1.score - h4.score).abs() < 1e-11,
            "1-shard vs 4-shard BM25F score mismatch for {}: {} vs {}",
            h1.doc_id,
            h1.score,
            h4.score
        );
    }
}

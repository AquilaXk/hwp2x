use super::*;
use crate::document_core::builder::{DocumentBuilder, ParagraphStyle};
use crate::model::{
    CharShape, Document, HeadingKind, ParaShape, Paragraph, StyleDef, Table, TableCell, TableRow,
};
use crate::units::HwpUnit;

/// Constructs a complex merged Korean budget table with:
/// - 2-row hierarchical header (`구분` rowspan=2, `세부항목` rowspan=2, `2025년` colspan=2 -> `상반기`/`하반기`, `합계` rowspan=2)
/// - Vertically merged body row-group (`인건비` rowspan=2 covering `정규직` and `계약직`)
/// - Independent body row (`운영비` / `클라우드`)
fn make_complex_merged_korean_table() -> Table {
    let col_w = HwpUnit::from_mm(30.0);
    let make_cell = |col: u16, row: u16, cs: u16, rs: u16, header: bool, text: &str| {
        let mut c = TableCell::simple(col, row, col_w, text);
        c.col_span = cs;
        c.row_span = rs;
        c.is_header = header;
        c.border_fill_id = if header { 2 } else { 1 };
        c
    };

    let row0 = TableRow {
        cells: vec![
            make_cell(0, 0, 1, 2, true, "구분"),
            make_cell(1, 0, 1, 2, true, "세부항목"),
            make_cell(2, 0, 2, 1, true, "2025년"),
            make_cell(4, 0, 1, 2, true, "합계"),
        ],
    };
    let row1 = TableRow {
        cells: vec![
            make_cell(2, 1, 1, 1, true, "상반기"),
            make_cell(3, 1, 1, 1, true, "하반기"),
        ],
    };
    let row2 = TableRow {
        cells: vec![
            make_cell(0, 2, 1, 2, false, "인건비"),
            make_cell(1, 2, 1, 1, false, "정규직"),
            make_cell(2, 2, 1, 1, false, "1200만원"),
            make_cell(3, 2, 1, 1, false, "1500만원"),
            make_cell(4, 2, 1, 1, false, "2700만원"),
        ],
    };
    let row3 = TableRow {
        cells: vec![
            make_cell(1, 3, 1, 1, false, "계약직"),
            make_cell(2, 3, 1, 1, false, "400만원"),
            make_cell(3, 3, 1, 1, false, "500만원"),
            make_cell(4, 3, 1, 1, false, "900만원"),
        ],
    };
    let row4 = TableRow {
        cells: vec![
            make_cell(0, 4, 1, 1, false, "운영비"),
            make_cell(1, 4, 1, 1, false, "클라우드"),
            make_cell(2, 4, 1, 1, false, "300만원"),
            make_cell(3, 4, 1, 1, false, "350만원"),
            make_cell(4, 4, 1, 1, false, "650만원"),
        ],
    };

    Table {
        id: 42,
        row_count: 5,
        col_count: 5,
        width: HwpUnit::from_mm(150.0),
        height: HwpUnit::from_mm(40.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::TablePageBreak::Cell,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: crate::model::TextWrapMode::TopAndBottom,
        outer_margin: crate::units::Margins::default(),
        border_fill_id: 1,
        rows: vec![row0, row1, row2, row3, row4],
    }
}

// =========================================================================
// 1. Outline Tree Tests
// =========================================================================

#[test]
fn outline_tree_detects_korean_contract_and_public_doc_hierarchy() {
    let doc = DocumentBuilder::new()
        .title("표준 용역 계약서")
        .paragraph("제1장 총칙")
        .paragraph("제1조 목적")
        .paragraph("본 계약은 소프트웨어 개발 용역에 관한 권리와 의무를 규정함을 목적으로 한다.")
        .paragraph("제2장 계약조건")
        .paragraph("제5조 대금지급")
        .paragraph("발주자는 검수 완료 후 14일 이내에 대금을 지급한다.")
        .paragraph("1. 지급 일정")
        .paragraph("가. 착수금 30% 선지급")
        .paragraph("1) 계약 체결일로부터 7일 이내")
        .paragraph("2026년 12월 21일 기준으로 1.5%의 지연이자율을 적용한다.")
        .build();

    let tree = build_outline_tree(&doc);

    // Non-heading body sentence with "2026년" and "1.5%" must NOT be misclassified.
    assert!(!tree.is_heading(0, 2));
    assert!(!tree.is_heading(0, 5));
    assert!(!tree.is_heading(0, 9));

    // Check top-level chapters & nested articles.
    assert_eq!(tree.roots.len(), 2);
    assert_eq!(tree.roots[0].title, "제1장 총칙");
    assert_eq!(tree.roots[0].level, 1);
    assert_eq!(tree.roots[0].source, HeadingSource::KoreanNumbering);
    assert_eq!(tree.roots[0].children.len(), 1);
    assert_eq!(tree.roots[0].children[0].title, "제1조 목적");
    assert_eq!(
        tree.roots[0].children[0].breadcrumb_path,
        "제1장 총칙 > 제1조 목적"
    );

    assert_eq!(tree.roots[1].title, "제2장 계약조건");
    assert_eq!(tree.roots[1].children[0].title, "제5조 대금지급");
    assert_eq!(
        tree.breadcrumb_path_for(0, 5),
        "제2장 계약조건 > 제5조 대금지급"
    );

    // Public-doc numbering `1.` -> `가.` -> `1)` nests cleanly.
    assert_eq!(
        tree.breadcrumb_path_for(0, 8),
        "제2장 계약조건 > 1. 지급 일정 > 가. 착수금 30% 선지급 > 1) 계약 체결일로부터 7일 이내"
    );

    // Stable hierarchical IDs and Markdown TOC
    assert_eq!(tree.roots[0].stable_id, "0");
    assert_eq!(tree.roots[0].children[0].stable_id, "0.0");
    assert_eq!(tree.roots[1].stable_id, "1");
    let toc = tree.to_toc_markdown();
    assert!(toc.contains("- 제2장 계약조건\n"));
    assert!(toc.contains("  - 제5조 대금지급\n"));
}

#[test]
fn outline_tree_detects_style_def_para_shape_and_font_prominence() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    // Add StyleDef heading ("개요 1")
    doc.doc_info.styles.push(StyleDef {
        id: 1,
        name: "개요 1".to_string(),
        english_name: "Outline 1".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    let mut style_para = Paragraph::from_text("스타일 기반 대제목");
    style_para.style_id = 1;
    doc.sections[0].paragraphs.push(style_para);

    // Add ParaShape outline heading (level 2 -> heading_level = 1)
    let ps_h2 = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(ps_h2, 0, "문단모양 기반 중제목"));

    // Add Font-prominence heading (16pt bold vs 10pt body)
    let cs_big = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(16.0),
        bold: true,
        ..CharShape::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(0, cs_big, "글꼴 크기 강조 제목"));

    // Add long 10pt body text so body_font_size_pt resolves to 10.0pt
    doc.sections[0].paragraphs.push(Paragraph::from_text(
        "이 문단은 본문 기준 글꼴 크기 10pt로 작성된 일반적인 설명 문장입니다. \
         본문 문자는 충분히 길어야 모달 글꼴 크기 추정에서 기준값으로 선택됩니다.",
    ));

    let tree = build_outline_tree(&doc);
    assert!((tree.body_font_size_pt - 10.0).abs() < 0.2);
    assert_eq!(tree.heading_count(), 3);
    assert_eq!(tree.flat_entries[0].source, HeadingSource::StyleDef);
    assert_eq!(tree.flat_entries[0].level, 1);
    assert_eq!(tree.flat_entries[1].source, HeadingSource::ParaShapeOutline);
    assert_eq!(tree.flat_entries[1].level, 2);
    assert_eq!(tree.flat_entries[2].source, HeadingSource::FontProminence);

    // Also verify Document::sample_demo() detects its 18pt bold title via font prominence.
    let demo = Document::sample_demo();
    let demo_tree = build_outline_tree(&demo);
    assert!(
        demo_tree.flat_entries.iter().any(
            |e| e.title == "공공 문서 표준 보고서" && e.source == HeadingSource::FontProminence
        )
    );
}

// =========================================================================
// 2. Multi-Format Merged Table Linearizer Tests (All 6 Formats)
// =========================================================================

#[test]
fn table_linearizer_all_six_formats_on_complex_merged_korean_table() {
    let table = make_complex_merged_korean_table();

    // 1) OTSL
    let otsl = linearize_table(&table, LinearizeFormat::Otsl);
    assert!(otsl.starts_with("<otsl>"));
    assert!(otsl.ends_with("<nl></otsl>"));
    assert!(
        otsl.contains("<fcel>2025년<lcel>"),
        "col_span=2 uses <lcel>: {otsl}"
    );
    assert!(otsl.contains("<ucel>"), "row_span=2 uses <ucel>: {otsl}");
    assert!(otsl.contains("<fcel>상반기<fcel>하반기"));

    // 2) Markdown
    let md = linearize_table(&table, LinearizeFormat::Markdown);
    assert!(
        md.contains("| 구분 | 세부항목 | 2025년 > 상반기 | 2025년 > 하반기 | 합계 |"),
        "hierarchical header path missing in markdown:\n{md}"
    );
    assert!(
        md.contains("| 인건비 | 계약직 | 400만원 | 500만원 | 900만원 |"),
        "vertically merged row_span label '인건비' must expand onto '계약직' row:\n{md}"
    );
    assert!(md.contains("| 운영비 | 클라우드 | 300만원 | 350만원 | 650만원 |"));

    // 3) HTML
    let html = linearize_table(&table, LinearizeFormat::Html);
    assert!(html.contains("<thead>"));
    assert!(html.contains("<tbody>"));
    assert!(html.contains("<th rowspan=\"2\">구분</th>"));
    assert!(html.contains("<th colspan=\"2\">2025년</th>"));
    assert!(html.contains("<td rowspan=\"2\">인건비</td>"));
    assert!(html.contains("<td>계약직</td>"));

    // 4) JsonRecords
    let json_str = linearize_table(&table, LinearizeFormat::JsonRecords);
    let records: Vec<serde_json::Map<String, serde_json::Value>> =
        serde_json::from_str(&json_str).expect("valid JSON records array");
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["구분"], "인건비");
    assert_eq!(records[0]["세부항목"], "정규직");
    assert_eq!(records[0]["2025년 > 상반기"], "1200만원");
    assert_eq!(records[0]["2025년 > 하반기"], "1500만원");
    assert_eq!(records[0]["합계"], "2700만원");
    // Merged row_span propagated into record 1!
    assert_eq!(records[1]["구분"], "인건비");
    assert_eq!(records[1]["세부항목"], "계약직");
    assert_eq!(records[1]["2025년 > 하반기"], "500만원");
    assert_eq!(records[2]["구분"], "운영비");
    assert_eq!(records[2]["세부항목"], "클라우드");

    // 5) KeyValueTriples
    let kv = linearize_table(&table, LinearizeFormat::KeyValueTriples);
    assert!(
        kv.contains("(인건비 / 정규직, 2025년 > 상반기, 1200만원)"),
        "expected self-contained triple:\n{kv}"
    );
    assert!(
        kv.contains("(인건비 / 계약직, 2025년 > 하반기, 500만원)"),
        "expected merged row_span triple:\n{kv}"
    );
    let triples = extract_table_triples(&table);
    assert_eq!(triples.len(), 9); // 3 rows × 3 value columns

    // 6) NaturalKorean
    let ko = linearize_table(&table, LinearizeFormat::NaturalKorean);
    let ko_lines: Vec<&str> = ko.lines().collect();
    assert_eq!(ko_lines.len(), 3);
    assert!(
        ko_lines[0].contains("구분은 인건비")
            && ko_lines[0].contains("2025년 > 상반기는 1200만원")
            && ko_lines[0].contains("합계는 2700만원입니다."),
        "natural Korean row 0:\n{}",
        ko_lines[0]
    );
    assert!(
        ko_lines[1].contains("구분은 인건비")
            && ko_lines[1].contains("세부항목은 계약직")
            && ko_lines[1].contains("2025년 > 하반기는 500만원"),
        "natural Korean merged row 1:\n{}",
        ko_lines[1]
    );
}

// =========================================================================
// 3. Token Estimation, Hierarchical Chunking, Atomic Objects & Mega-Tables
// =========================================================================

#[test]
fn token_estimator_calibrates_hangul_and_ascii_accurately() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("   \n\t  "), 0);

    // 15 Hangul syllables -> ~15 / 1.5 = 10 tokens
    let hangul_15 = "가나다라마바사아자차카타파하가";
    assert_eq!(hangul_15.chars().count(), 15);
    assert_eq!(estimate_tokens(hangul_15), 10);

    // 40 ASCII chars -> 40 / 4.0 = 10 tokens
    let ascii_40 = "abcdefghijklmnopqrstuvwxyz0123456789abcd";
    assert_eq!(ascii_40.len(), 40);
    assert_eq!(estimate_tokens(ascii_40), 10);

    // Mixed Korean + Latin
    let mixed = estimate_tokens("제5조 대금지급 (Payment Schedule)");
    assert!((10..=16).contains(&mixed), "mixed tokens={mixed}");
}

#[test]
fn chunker_injects_breadcrumbs_overlap_sentences_and_deterministic_sha256_ids() {
    let long_clause = "계약 당사자는 신의성실의 원칙에 따라 본 계약을 이행한다. \
        발주자는 최종 검수 합격 통보일로부터 14일 이내에 계약 대금을 수급인의 지정 계좌로 입금한다. \
        천재지변 또는 불가항력적인 사유가 발생한 경우 양 당사자는 서면 합의로 일정을 조정할 수 있다. \
        수급인은 용역 수행 과정에서 취득한 모든 기밀 정보를 제3자에게 누설하여서는 아니 된다. \
        본 조항의 위반으로 손해가 발생한 경우 귀책 사유가 있는 당사자가 배상 책임을 부담한다.";

    let doc = DocumentBuilder::new()
        .title("용역계약서")
        .heading(1, "제2장 계약조건")
        .heading(2, "제5조 대금지급")
        .paragraph(long_clause)
        .build();

    let opts = ChunkOptions {
        max_tokens: 95,
        overlap_sentences: 1,
        inject_breadcrumbs: true,
        ..ChunkOptions::default()
    };

    let chunks_a = chunk_document(&doc, &opts);
    let chunks_b = chunk_document(&doc, &opts);

    assert!(
        chunks_a.len() >= 2,
        "long clause should split into >=2 chunks"
    );
    assert_eq!(chunks_a.len(), chunks_b.len());

    // Deterministic SHA-256 ChunkIds (64 lowercase hex chars)
    for (a, b) in chunks_a.iter().zip(chunks_b.iter()) {
        assert_eq!(a.id, b.id);
        assert_eq!(a.id.as_str().len(), 64);
        assert!(a.id.as_str().chars().all(|c| c.is_ascii_hexdigit()));
    }

    // Breadcrumb injection verified on every content chunk
    let clause_chunks: Vec<&RagChunk> = chunks_a
        .iter()
        .filter(|c| c.breadcrumb_path == "제2장 계약조건 > 제5조 대금지급")
        .collect();
    assert!(clause_chunks.len() >= 2);
    for c in &clause_chunks {
        assert!(
            c.text.starts_with("[제2장 계약조건 > 제5조 대금지급]\n"),
            "missing injected breadcrumb: {}",
            c.text
        );
    }

    // Overlap sentence carried over into subsequent split chunks
    assert!(
        clause_chunks.iter().skip(1).any(|c| c.has_overlap),
        "expected sentence overlap on continuation chunk"
    );

    // JSONL export round-trips cleanly
    let jsonl = chunks_to_jsonl(&chunks_a);
    let lines: Vec<&str> = jsonl.lines().collect();
    assert_eq!(lines.len(), chunks_a.len());
    for (line, orig) in lines.iter().zip(chunks_a.iter()) {
        let decoded: RagChunk = serde_json::from_str(line).expect("valid JSONL line");
        assert_eq!(&decoded, orig);
    }
}

#[test]
fn chunker_preserves_atomic_table_and_equation_never_splitting_mid_object() {
    let eq_script = "x = {-b +- sqrt{b^2 - 4ac}} over {2a} + sum_{i=1}^{n} alpha_i";
    let doc = DocumentBuilder::new()
        .heading(1, "1. 핵심 산식 및 요약표")
        .paragraph(
            "아래의 표는 분기별 시스템 처리량 및 응답 지연 측정 결과를 요약한 것입니다. \
             측정 환경은 단일 코어 기준이며 모든 수치는 중앙값으로 집계되었습니다.",
        )
        .table_from_rows(
            ["항목", "수량", "금액"],
            [
                ["서버 라이선스", "2", "150000"],
                ["기술 지원", "3", "250000"],
                ["합계", "5", "400000"],
            ],
        )
        .equation(eq_script)
        .build();

    let opts = ChunkOptions {
        max_tokens: 90,
        overlap_sentences: 1,
        table_format: LinearizeFormat::Markdown,
        ..ChunkOptions::default()
    };

    let chunks = chunk_document(&doc, &opts);

    // The small table fits within `max_tokens` so it must remain 100% atomic in a single chunk.
    let table_chunks: Vec<&RagChunk> = chunks
        .iter()
        .filter(|c| c.raw_text.contains("서버 라이선스"))
        .collect();
    assert_eq!(table_chunks.len(), 1, "small table must never split");
    assert!(table_chunks[0].raw_text.contains("항목"));
    assert!(table_chunks[0].raw_text.contains("기술 지원"));
    assert!(table_chunks[0].raw_text.contains("합계"));

    // The equation must appear completely intact in exactly one chunk.
    let eq_chunks: Vec<&RagChunk> = chunks
        .iter()
        .filter(|c| c.raw_text.contains("sqrt{b^2 - 4ac}"))
        .collect();
    assert_eq!(eq_chunks.len(), 1, "equation must never split mid-equation");
    assert!(
        eq_chunks[0]
            .raw_text
            .contains(&format!("$$ {eq_script} $$"))
    );
}

#[test]
fn chunker_splits_mega_table_by_row_and_repeats_header_in_every_chunk() {
    // Build a 28-row Korean procurement table that will exceed max_tokens=110.
    let rows: Vec<[String; 4]> = (1..=28)
        .map(|i| {
            [
                format!("품목-{i:02}"),
                format!("부서-{}", (i % 4) + 1),
                format!("{}개", i * 3),
                format!("{}0000원", i * 15),
            ]
        })
        .collect();

    let doc = DocumentBuilder::new()
        .heading(1, "제3장 조달내역")
        .table_from_rows(["품목명", "요청부서", "수량", "예산금액"], rows)
        .build();

    let opts = ChunkOptions {
        max_tokens: 110,
        table_format: LinearizeFormat::Markdown,
        repeat_table_headers: true,
        inject_breadcrumbs: true,
        ..ChunkOptions::default()
    };

    let chunks = chunk_document(&doc, &opts);
    let table_parts: Vec<&RagChunk> = chunks
        .iter()
        .filter(|c| matches!(c.kind, ChunkKind::TablePart { .. }))
        .collect();

    assert!(
        table_parts.len() >= 3,
        "28-row mega-table should split into >=3 parts, got {}",
        table_parts.len()
    );

    let mut seen_items = std::collections::BTreeSet::new();
    for (idx, part) in table_parts.iter().enumerate() {
        assert_eq!(
            part.kind,
            ChunkKind::TablePart {
                part_index: idx,
                total_parts: table_parts.len(),
            }
        );
        assert!(part.table_header_repeated);
        assert!(
            part.text.starts_with("[제3장 조달내역]\n"),
            "breadcrumb missing in mega-table part {idx}"
        );
        // Header row MUST be repeated in EVERY split chunk!
        assert!(
            part.raw_text
                .contains("| 품목명 | 요청부서 | 수량 | 예산금액 |"),
            "repeated table header missing in part {idx}:\n{}",
            part.raw_text
        );
        assert!(
            part.token_estimate <= opts.max_tokens,
            "part {idx} exceeded max_tokens ({} > {})",
            part.token_estimate,
            opts.max_tokens
        );

        for i in 1..=28 {
            let tag = format!("품목-{i:02}");
            if part.raw_text.contains(&tag) {
                assert!(
                    seen_items.insert(tag),
                    "row 품목-{i:02} duplicated across split table chunks"
                );
            }
        }
    }

    assert_eq!(
        seen_items.len(),
        28,
        "all 28 mega-table rows must appear across split chunks without loss"
    );
}

// =========================================================================
// 4. Visual Citation Grounding Engine Tests
// =========================================================================

#[test]
fn citation_deep_link_uri_format_and_roundtrip_parsing() {
    let uri = format_deep_link(0, 12, 5, 24);
    assert_eq!(uri, "hwp2x://sec/0/para/12#char=5-24");

    let parsed = parse_deep_link(&uri).expect("deep link should parse");
    assert_eq!(parsed, SourceSpan::new(0, 12, 5, 24));
    assert_eq!(format_span_deep_link(&parsed), uri);

    let para_only = format_para_deep_link(2, 7);
    assert_eq!(para_only, "hwp2x://sec/2/para/7");
    let parsed_para = parse_deep_link(&para_only).expect("para-only URI should parse");
    assert_eq!(parsed_para, SourceSpan::new(2, 7, 0, 0));

    assert!(parse_deep_link("https://example.com/sec/0/para/1").is_none());
    assert!(parse_deep_link("hwp2x://sec/0/bad/1").is_none());
}

#[test]
fn citation_grounding_maps_spans_and_rag_chunks_to_exact_visual_boxes_across_pages() {
    let doc = DocumentBuilder::new()
        .title("Visual Grounding Test")
        .heading(1, "1. Introduction")
        .paragraph("Clean-room RAG grounding verifies exact visual highlight boxes.")
        .styled_paragraph(
            "두번째 문단은 한국어 하이라이트 좌표 검증을 수행합니다.",
            ParagraphStyle::new().font_size_pt(10.0),
        )
        .page_break()
        .heading(1, "2. Second Page Clause")
        .paragraph("This clause lives on page two for multi-page citation verification.")
        .build();

    let table = build_citation_table(&doc);
    assert!(!table.is_empty());

    // 1) Direct sub-paragraph span grounding: para 1, chars 11..24 ("RAG grounding")
    let span_cit = ground_span(&table, 0, 1, 11..24);
    assert_eq!(span_cit.uri, "hwp2x://sec/0/para/1#char=11-24");
    assert_eq!(span_cit.matched_text, "RAG grounding");
    assert!(!span_cit.boxes.is_empty(), "expected visual boxes for span");
    for b in &span_cit.boxes {
        assert_eq!(b.page_idx, 0);
        assert!(b.w > 0.0 && b.h > 0.0);
        assert!(b.x.is_finite() && b.y.is_finite());
    }

    // 2) Deep-link round-trip grounding returns identical boxes
    let via_uri = ground_deep_link(&table, &span_cit.uri).expect("deep link should ground");
    assert_eq!(via_uri.boxes, span_cit.boxes);
    assert_eq!(via_uri.matched_text, "RAG grounding");

    // 3) Full RagChunk grounding across both page 0 and page 1
    let chunks = chunk_document(&doc, &ChunkOptions::default());
    assert!(chunks.len() >= 2);

    let p0_chunk = chunks
        .iter()
        .find(|c| c.raw_text.contains("Clean-room RAG grounding"))
        .expect("page 0 chunk present");
    let p0_cit = ground_chunk(&table, p0_chunk);
    assert_eq!(p0_cit.chunk_id.as_ref(), Some(&p0_chunk.id));
    assert!(!p0_cit.boxes.is_empty());
    assert!(p0_cit.page_indices.contains(&0));
    assert!(p0_cit.uri.starts_with("hwp2x://sec/0/para/"));

    let p1_chunk = chunks
        .iter()
        .find(|c| c.raw_text.contains("page two for multi-page"))
        .expect("page 1 chunk present");
    let p1_cit = ground_chunk(&table, p1_chunk);
    assert_eq!(p1_cit.chunk_id.as_ref(), Some(&p1_chunk.id));
    assert!(!p1_cit.boxes.is_empty());
    assert!(
        p1_cit.page_indices.contains(&1),
        "second page chunk must ground to page_idx=1, got {:?}",
        p1_cit.page_indices
    );
}

#[test]
fn citation_box_coalescing_merges_same_line_runs_and_preserves_distinct_lines() {
    let boxes = vec![
        CitationBox {
            page_idx: 0,
            x: 50.0,
            y: 100.0,
            w: 40.0,
            h: 12.0,
        },
        CitationBox {
            page_idx: 0,
            x: 91.0,
            y: 100.5,
            w: 50.0,
            h: 12.0,
        },
        CitationBox {
            page_idx: 0,
            x: 50.0,
            y: 120.0,
            w: 60.0,
            h: 12.0,
        },
        CitationBox {
            page_idx: 1,
            x: 50.0,
            y: 100.0,
            w: 40.0,
            h: 12.0,
        },
    ];

    let merged = coalesce_citation_boxes(boxes);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0].page_idx, 0);
    assert!((merged[0].x - 50.0).abs() < 1e-6);
    assert!((merged[0].w - 91.0).abs() < 1e-6); // 50..141
    assert_eq!(merged[1].page_idx, 0);
    assert!((merged[1].y - 120.0).abs() < 1e-6);
    assert_eq!(merged[2].page_idx, 1);
}

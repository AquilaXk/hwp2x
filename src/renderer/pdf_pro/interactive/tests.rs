use super::*;
use crate::model::{
    CharShape, Document, FieldControl, FieldKind, FootnoteObject, HeadingKind, InlineControl,
    ParaShape, Paragraph, Run, Section, StyleDef, VerticalTextMode,
};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::advanced::collect_page_object_ids;
use crate::renderer::pdf_pro::{PdfObjectWriter, build_stream_object};
use crate::units::HwpUnit;
use std::collections::BTreeMap;

/// Build a deterministic multi-page uncompressed PDF 1.7 fixture with optional `/Info` metadata.
fn build_multi_page_test_pdf(page_count: usize, with_info: bool) -> Vec<u8> {
    let n = page_count.max(1);
    let mut w = PdfObjectWriter::with_capacity(n * 2 + 8);
    let catalog_id = w.reserve();
    let pages_id = w.reserve();
    let font_id = w.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );

    let mut page_ids = Vec::with_capacity(n);
    for idx in 0..n {
        let stream_text = format!(
            "BT /F1 12 Tf 72 760 Td (Interactive Test Page {}) Tj ET\n",
            idx + 1
        );
        let c_dict = format!("<< /Length {} >>", stream_text.len());
        let content_id = w.alloc(build_stream_object(&c_dict, stream_text.as_bytes()));
        let page_id = w.alloc(
            format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 595.28 841.89] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {content_id} 0 R >>"
            )
            .into_bytes(),
        );
        page_ids.push(page_id);
    }

    let kids_str: String = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    w.set(
        pages_id,
        format!("<< /Type /Pages /Kids [{kids_str}] /Count {n} >>").into_bytes(),
    );
    w.set(
        catalog_id,
        format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
    );

    let mut extra_trailer = BTreeMap::new();
    if with_info {
        let info_id = w.alloc(
            b"<< /Title (Interactive PDF Fixture) /Author (hwp2x) /Producer (hwp2x) >>".to_vec(),
        );
        extra_trailer.insert("Info".to_string(), format!("{info_id} 0 R"));
    }

    w.finish("1.7", catalog_id, None, &extra_trailer, true)
}

fn parse_pdf(bytes: &[u8]) -> PdfDocument {
    PdfDocument::parse(bytes, &PdfResourceProfile::standard())
        .expect("Generated interactive PDF must parse cleanly")
}

/// Test 1: Multi-level Korean/CJK UTF-16BE BOM `/Outlines`, exact ISO 32000-1 signed `/Count`
/// math (open positive, collapsed negative, nested open-in-closed & closed-in-closed), `/C` RGB
/// colors, `/F` bold/italic flags, and doubly-linked `/First`/`/Last`/`/Prev`/`/Next`/`/Parent`.
#[test]
fn test_01_outlines_korean_utf16be_and_signed_count_math() {
    let base_pdf = build_multi_page_test_pdf(6, true);

    // Tree layout designed to test EVERY signed /Count case:
    // Root:
    //  [0] "제1장 개요" (OPEN, bold, NAVY) -> 2 leaf children -> /Count +2, contributes 3 to root
    //      [0.0] "1.1 목적" (leaf)
    //      [0.1] "1.2 범위" (leaf, italic)
    //  [1] "제2장 상세 설계" (CLOSED, bold+italic, CRIMSON) -> 2 children:
    //      [1.0] "2.1 아키텍처" (OPEN) -> 2 leaf children -> /Count +2
    //          [1.0.0] "2.1.1 렌더러" (leaf)
    //          [1.0.1] "2.1.2 폰트" (leaf)
    //      [1.1] "2.2 부록" (CLOSED) -> 1 leaf child -> /Count -1
    //          [1.1.0] "2.2.1 표" (leaf)
    //      When [1] opens, [1.0] (open -> +2 descendants) and [1.1] (closed -> +0 descendants)
    //      appear => 1 + 2 + 1 = 4 visible items => [1] MUST have /Count -4!
    //      While [1] is closed, [1] contributes only 1 to root!
    //  [2] "결론" (leaf, FOREST) -> contributes 1 to root
    // Total root visible /Count = 3 + 1 + 1 = 5!
    let ch1 = OutlineNode::new("제1장 개요", PdfDestination::fit_h(0, Some(780.0)))
        .with_color(PdfRgbColor::NAVY)
        .with_bold(true)
        .expanded()
        .add_child(OutlineNode::new(
            "1.1 목적",
            PdfDestination::xyz(0, Some(72.0), Some(680.0), None),
        ))
        .add_child(
            OutlineNode::new(
                "1.2 범위",
                PdfDestination::xyz(1, Some(72.0), Some(720.0), Some(1.25)),
            )
            .with_italic(true),
        );

    let sec2_1 = OutlineNode::new("2.1 아키텍처", PdfDestination::fit(2))
        .expanded()
        .add_child(OutlineNode::new("2.1.1 렌더러", PdfDestination::fit_b(2)))
        .add_child(OutlineNode::new("2.1.2 폰트", PdfDestination::fit_b(3)));

    let sec2_2 = OutlineNode::new("2.2 부록", PdfDestination::fit(4))
        .collapsed()
        .add_child(OutlineNode::new("2.2.1 표", PdfDestination::fit(4)));

    let ch2 = OutlineNode::new("제2장 상세 설계", PdfDestination::fit_h(2, Some(780.0)))
        .with_color(PdfRgbColor::CRIMSON)
        .with_style(OutlineStyleFlags::BOLD_ITALIC)
        .collapsed()
        .add_child(sec2_1)
        .add_child(sec2_2);

    let ch3 = OutlineNode::new("결론", PdfDestination::fit(5)).with_color(PdfRgbColor::FOREST);

    let mut tree = OutlineTree::new();
    tree.push_root(ch1);
    tree.push_root(ch2);
    tree.push_root(ch3);

    assert_eq!(tree.total_item_count(), 10);
    assert_eq!(tree.visible_root_count(), 5);
    assert_eq!(tree.roots[0].signed_count(), Some(2));
    assert_eq!(tree.roots[1].signed_count(), Some(-4));
    assert_eq!(tree.roots[1].children[0].signed_count(), Some(2));
    assert_eq!(tree.roots[1].children[1].signed_count(), Some(-1));
    assert_eq!(tree.roots[2].signed_count(), None);

    let out_pdf = PdfInteractiveBuilder::new()
        .with_outlines(tree)
        .apply_to_pdf_bytes(&base_pdf)
        .expect("Outline injection must succeed");

    let parsed_doc = parse_pdf(&out_pdf);
    let parsed = parse_outlines_from_pdf(&parsed_doc)
        .expect("Outline parse must not error")
        .expect("PDF must contain /Outlines");

    assert!(
        parsed.link_invariants_valid,
        "diagnostics: {:?}",
        parsed.diagnostics
    );
    assert!(
        parsed.count_math_valid,
        "diagnostics: {:?}",
        parsed.diagnostics
    );
    assert_eq!(parsed.root_count, Some(5));
    assert_eq!(parsed.roots.len(), 3);

    // Verify UTF-16BE BOM prefix on Korean titles & exact decoded text.
    assert!(parsed.roots[0].raw_title_bytes.starts_with(&[0xFE, 0xFF]));
    assert_eq!(parsed.roots[0].title, "제1장 개요");
    assert_eq!(parsed.roots[0].raw_count, Some(2));
    assert_eq!(parsed.roots[0].style, OutlineStyleFlags::BOLD);
    assert_eq!(parsed.roots[0].color, Some(PdfRgbColor::NAVY));
    assert_eq!(parsed.roots[0].children[0].title, "1.1 목적");
    assert_eq!(parsed.roots[0].children[1].title, "1.2 범위");
    assert_eq!(parsed.roots[0].children[1].style, OutlineStyleFlags::ITALIC);

    assert!(parsed.roots[1].raw_title_bytes.starts_with(&[0xFE, 0xFF]));
    assert_eq!(parsed.roots[1].title, "제2장 상세 설계");
    assert_eq!(parsed.roots[1].raw_count, Some(-4));
    assert_eq!(parsed.roots[1].style, OutlineStyleFlags::BOLD_ITALIC);
    assert_eq!(parsed.roots[1].children[0].raw_count, Some(2));
    assert_eq!(parsed.roots[1].children[1].raw_count, Some(-1));
    assert_eq!(parsed.roots[1].children[1].children[0].title, "2.2.1 표");

    assert_eq!(parsed.roots[2].title, "결론");
    assert_eq!(parsed.roots[2].raw_count, None);
}

/// Test 2: Auto-extract hierarchical bookmarks and named destinations from clean-room `Document`
/// headings (`Heading1`..`Heading6`, Korean `개요 1`, `TOC 1`, `ParaShape.heading_kind = Outline`,
/// and skipped heading levels).
#[test]
fn test_02_outlines_auto_extract_from_document_headings_and_toc() {
    let mut doc = Document::new_blank();
    doc.summary.title = "공공 보고서".to_string();

    // Register styles: Heading1, Heading2, 개요 3, TOC 1, Normal
    doc.doc_info.styles.push(StyleDef {
        id: 1,
        name: "제목 1".to_string(),
        english_name: "Heading1".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    doc.doc_info.styles.push(StyleDef {
        id: 2,
        name: "제목 2".to_string(),
        english_name: "Heading 2".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    doc.doc_info.styles.push(StyleDef {
        id: 3,
        name: "개요 3".to_string(),
        english_name: "Outline 3".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });
    doc.doc_info.styles.push(StyleDef {
        id: 4,
        name: "목차 1".to_string(),
        english_name: "TOC 1".to_string(),
        para_shape_id: 0,
        char_shape_id: 0,
    });

    let outline_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1, // 0-based level 1 -> heading level 2
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();

    let mut p_toc = Paragraph::from_text("차례 요약");
    p_toc.style_id = 4;
    sec.paragraphs.push(p_toc);

    let mut p_h1 = Paragraph::from_text("1. 서론");
    p_h1.style_id = 1;
    sec.paragraphs.push(p_h1);

    // Body text (should NOT be extracted)
    sec.paragraphs
        .push(Paragraph::from_text("일반 본문 단락입니다."));

    // Skipped level H1 -> H3 directly (must nest cleanly under H1!)
    let mut p_h3 = Paragraph::from_text("1.0.1 세부 배경");
    p_h3.style_id = 3;
    sec.paragraphs.push(p_h3);

    // Heading via ParaShape.heading_kind == HeadingKind::Outline (level 2)
    let mut p_outline = Paragraph::from_text("1.1 연구 방법");
    p_outline.para_shape_id = outline_ps;
    p_outline.page_break = true;
    sec.paragraphs.push(p_outline);

    let mut p_h1_b = Paragraph::from_text("2. 실험 결과");
    p_h1_b.style_id = 1;
    p_h1_b.page_break = true;
    sec.paragraphs.push(p_h1_b);

    let mut p_h2_b = Paragraph::from_text("2.1 성능 분석");
    p_h2_b.style_id = 2;
    sec.paragraphs.push(p_h2_b);

    let cfg = OutlineExtractConfig {
        max_open_depth: 1,
        link_via_named_destinations: true,
        ..OutlineExtractConfig::default()
    };

    let mut page_map = HeadingPageMap::new();
    page_map.insert(0, 0, 0, 780.0);
    page_map.insert(0, 1, 0, 720.0);
    page_map.insert(0, 3, 0, 620.0);
    page_map.insert(0, 4, 1, 780.0);
    page_map.insert(0, 5, 2, 780.0);
    page_map.insert(0, 6, 2, 680.0);

    let (tree, dests) = extract_outlines_from_document(&doc, Some(&page_map), &cfg);
    assert_eq!(tree.roots.len(), 3, "Expected TOC1 + H1(1) + H1(2) at root");
    assert_eq!(tree.roots[0].title, "차례 요약");
    assert_eq!(tree.roots[1].title, "1. 서론");
    assert_eq!(tree.roots[1].children.len(), 2);
    assert_eq!(tree.roots[1].children[0].title, "1.0.1 세부 배경");
    assert_eq!(tree.roots[1].children[1].title, "1.1 연구 방법");
    assert_eq!(tree.roots[2].title, "2. 실험 결과");
    assert_eq!(tree.roots[2].children.len(), 1);
    assert_eq!(tree.roots[2].children[0].title, "2.1 성능 분석");
    assert_eq!(dests.len(), 6);

    // Round-trip into a 3-page PDF and verify all named destinations resolve cleanly.
    let base_pdf = build_multi_page_test_pdf(3, false);
    let bundle = PdfInteractiveBundle {
        outlines: tree,
        named_destinations: dests,
        ..PdfInteractiveBundle::new()
    };
    let out_pdf = bundle.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    let parsed_outlines = parse_outlines_from_pdf(&parsed_doc).unwrap().unwrap();
    assert!(parsed_outlines.link_invariants_valid);
    assert!(parsed_outlines.count_math_valid);
    assert_eq!(parsed_outlines.roots.len(), 3);
    let all_dests = collect_named_dests_from_pdf(&parsed_doc);
    assert_eq!(all_dests.len(), 6);
}

/// Test 3: Balanced `/Names /Dests` name tree with 48 out-of-order ASCII + Korean keys,
/// verifying multi-level `/Kids` + `/Limits` binary-search ordering invariants and O(log N) lookups.
#[test]
fn test_03_named_dests_balanced_name_tree_binary_search() {
    let base_pdf = build_multi_page_test_pdf(10, false);
    let mut builder = PdfInteractiveBuilder::new().dests_leaf_limit(5);

    // Insert 48 destinations deliberately out of alphabetical order, including Korean keys.
    let mut expected: Vec<(String, PdfDestination)> = Vec::new();
    for i in (0..40).rev() {
        let key = format!("sec_{:02}_anchor_{}", (i * 17) % 40, i);
        let dest = PdfDestination::xyz(i % 10, Some(72.0), Some(750.0 - (i as f64) * 5.0), None);
        builder = builder.add_named_destination(key.clone(), dest.clone());
        expected.push((key, dest));
    }
    let korean_keys = [
        "가나다_서론",
        "다라마_본론",
        "마바사_결론",
        "부록_표1",
        "참고문헌",
        "색인_A",
        "머리말",
        "요약문",
    ];
    for (idx, &k) in korean_keys.iter().enumerate() {
        let dest = PdfDestination::fit_h(idx % 10, Some(700.0));
        builder = builder.add_named_destination(k, dest.clone());
        expected.push((k.to_string(), dest));
    }

    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    let verification =
        verify_catalog_name_tree(&parsed_doc, "Dests").expect("Catalog must contain /Names /Dests");
    assert!(
        verification.strictly_sorted,
        "Violations: {:?}",
        verification.violations
    );
    assert!(
        verification.limits_valid,
        "Violations: {:?}",
        verification.violations
    );
    assert!(verification.violations.is_empty());
    assert_eq!(verification.total_entries, 48);
    assert!(
        verification.max_depth >= 3,
        "48 entries with leaf limit 5 must form a multi-level balanced tree (depth={})",
        verification.max_depth
    );
    assert!(verification.internal_node_count >= 2);
    assert!(verification.leaf_count >= 10);

    // Verify binary-search lookup hits every single ASCII and Korean destination accurately.
    for (key, exp_dest) in &expected {
        let found = lookup_named_dest(&parsed_doc, key)
            .unwrap_or_else(|| panic!("Binary search failed to locate key '{key}'"));
        assert_eq!(&found, exp_dest);
    }
    assert!(lookup_named_dest(&parsed_doc, "nonexistent_key_zzz").is_none());
}

/// Test 4: All `PdfDestination` variants (`XYZ`, `Fit`, `FitH`, `FitV`, `FitR`, `FitB`,
/// `FitBH`, `FitBV`, `Named`) serialize, validate, and round-trip cleanly.
#[test]
fn test_04_all_destination_variants_roundtrip() {
    let base_pdf = build_multi_page_test_pdf(4, false);
    let cases: Vec<(&str, PdfDestination)> = vec![
        (
            "d_xyz",
            PdfDestination::xyz(0, Some(72.0), Some(720.0), Some(1.5)),
        ),
        (
            "d_xyz_nulls",
            PdfDestination::xyz(1, None, Some(500.0), None),
        ),
        ("d_fit", PdfDestination::fit(1)),
        ("d_fith", PdfDestination::fit_h(2, Some(640.0))),
        ("d_fitv", PdfDestination::fit_v(2, Some(54.0))),
        (
            "d_fitr",
            PdfDestination::fit_r(3, 50.0, 100.0, 500.0, 700.0),
        ),
        ("d_fitb", PdfDestination::fit_b(0)),
        ("d_fitbh", PdfDestination::fit_bh(3, Some(800.0))),
        ("d_fitbv", PdfDestination::fit_bv(1, Some(36.0))),
    ];

    let mut builder = PdfInteractiveBuilder::new();
    for (name, dest) in &cases {
        builder = builder.add_named_destination(*name, dest.clone());
    }
    // Also attach an outline pointing to a Named destination.
    builder = builder.add_outline(OutlineNode::new(
        "Jump FitR",
        PdfDestination::named("d_fitr"),
    ));

    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    for (name, expected) in &cases {
        let got = lookup_named_dest(&parsed_doc, name).expect("dest must resolve");
        assert_eq!(&got, expected, "Mismatch for destination '{name}'");
    }

    let parsed_outlines = parse_outlines_from_pdf(&parsed_doc).unwrap().unwrap();
    assert_eq!(
        parsed_outlines.roots[0].destination,
        Some(PdfDestination::Named("d_fitr".to_string()))
    );
}

/// Test 5: Complete Link Actions (`/GoTo`, `/URI` with Korean IRI percent-encoding, `/GoToR`,
/// `/Named` navigation actions, and `/Next` action chaining) round-trip via `PdfDocument::parse`.
#[test]
fn test_05_links_goto_uri_gotor_named_actions() {
    let base_pdf = build_multi_page_test_pdf(3, false);

    let r1 = PdfRect::new(72.0, 700.0, 220.0, 716.0);
    let r2 = PdfRect::new(72.0, 670.0, 260.0, 686.0);
    let r3 = PdfRect::new(72.0, 640.0, 240.0, 656.0);
    let r4 = PdfRect::new(72.0, 610.0, 150.0, 626.0);
    let r5 = PdfRect::new(160.0, 610.0, 240.0, 626.0);
    let r6 = PdfRect::new(250.0, 610.0, 330.0, 626.0);
    let r7 = PdfRect::new(340.0, 610.0, 420.0, 626.0);
    let r8 = PdfRect::new(72.0, 570.0, 220.0, 586.0);

    let chained =
        PdfAction::goto(PdfDestination::fit(2)).then(PdfAction::named(NamedAction::PrevPage));

    let out_pdf = PdfInteractiveBuilder::new()
        .add_link(
            LinkAnnotation::goto(0, r1, PdfDestination::fit_h(2, Some(740.0)))
                .with_border(LinkBorderStyle::underline(1.0, PdfRgbColor::LINK_BLUE))
                .with_highlight(LinkHighlightMode::Outline)
                .with_contents("Go to page 3"),
        )
        .add_link(
            LinkAnnotation::uri(0, r2, "https://ko.wikipedia.org/wiki/한글?ref=pdf")
                .with_contents("Korean Wikipedia"),
        )
        .add_link(LinkAnnotation::goto_remote(
            0,
            r3,
            "appendix_2026.pdf",
            RemoteDestination::FitH {
                page_index: 4,
                top: Some(720.0),
            },
            Some(true),
        ))
        .add_link(LinkAnnotation::named(0, r4, NamedAction::NextPage))
        .add_link(LinkAnnotation::named(0, r5, NamedAction::PrevPage))
        .add_link(LinkAnnotation::named(0, r6, NamedAction::FirstPage))
        .add_link(LinkAnnotation::named(0, r7, NamedAction::LastPage))
        .add_link(LinkAnnotation::new(0, r8, chained))
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let links = parse_links_from_pdf(&parsed_doc);
    assert_eq!(links.len(), 8);

    // 0: /GoTo
    assert_eq!(
        links[0].action,
        Some(PdfAction::GoTo(PdfDestination::fit_h(2, Some(740.0))))
    );
    assert_eq!(links[0].highlight_mode, Some(LinkHighlightMode::Outline));
    assert_eq!(links[0].contents.as_deref(), Some("Go to page 3"));

    // 1: /URI with RFC 3986 percent-encoded Korean path (`한글` -> `%ED%95%9C%EA%B8%80`)
    assert_eq!(
        links[1].action,
        Some(PdfAction::Uri {
            uri: "https://ko.wikipedia.org/wiki/%ED%95%9C%EA%B8%80?ref=pdf".to_string(),
            is_map: false,
        })
    );

    // 2: /GoToR
    assert_eq!(
        links[2].action,
        Some(PdfAction::GoToRemote {
            file: "appendix_2026.pdf".to_string(),
            destination: RemoteDestination::FitH {
                page_index: 4,
                top: Some(720.0),
            },
            new_window: Some(true),
        })
    );

    // 3..=6: /Named standard 4
    assert_eq!(
        links[3].action,
        Some(PdfAction::Named(NamedAction::NextPage))
    );
    assert_eq!(
        links[4].action,
        Some(PdfAction::Named(NamedAction::PrevPage))
    );
    assert_eq!(
        links[5].action,
        Some(PdfAction::Named(NamedAction::FirstPage))
    );
    assert_eq!(
        links[6].action,
        Some(PdfAction::Named(NamedAction::LastPage))
    );

    // 7: /Next chain
    match &links[7].action {
        Some(PdfAction::NextChain { primary, next }) => {
            assert_eq!(**primary, PdfAction::GoTo(PdfDestination::fit(2)));
            assert_eq!(next, &vec![PdfAction::Named(NamedAction::PrevPage)]);
        }
        other => panic!("Expected NextChain action, got {other:?}"),
    }
}

/// Test 6: RFC 3986 URI sanitizer blocks unsafe schemes & injections, and `/Launch` safety
/// validator blocks arbitrary executables, scripts, UNC/traversal paths, and parameters.
#[test]
fn test_06_uri_sanitizer_rfc3986_and_launch_security_blocking() {
    // Valid URIs
    let u1 = sanitize_uri("  HTTPS://Example.COM:443/docs/보고서 1.pdf#page=2  ").unwrap();
    assert_eq!(u1.scheme, "https");
    assert_eq!(u1.host.as_deref(), Some("example.com"));
    assert!(u1.normalized.starts_with("https://Example.COM:443/docs/"));
    assert!(u1.normalized.contains("%20"));
    assert!(!u1.warnings.is_empty());

    let u2 = sanitize_uri("mailto:team@example.org?subject=Hello%20World").unwrap();
    assert_eq!(u2.scheme, "mailto");
    assert_eq!(u2.host.as_deref(), Some("example.org"));

    let u3 = sanitize_uri("tel:+82-2-1234-5678").unwrap();
    assert_eq!(u3.scheme, "tel");

    let u4 = sanitize_uri("http://[::1]:8080/health").unwrap();
    assert_eq!(u4.host.as_deref(), Some("[::1]"));

    // Dangerous / malformed URIs MUST be rejected
    for bad in [
        "javascript:alert(1)",
        "JAVASCRIPT:void(0)",
        "vbscript:msgbox(1)",
        "data:text/html,<script>alert(1)</script>",
        "file:///etc/passwd",
        "https://example.com/\r\nInjected: header",
        "https://example.com/bad%ZZescape",
        "https://[::1/missing-bracket",
        "mailto:not-an-email",
        "tel:abc-invalid",
        "",
    ] {
        assert!(
            sanitize_uri(bad).is_err(),
            "Unsafe/malformed URI '{bad}' should have been rejected"
        );
    }

    // Default LaunchPolicy::DenyAll blocks EVERY /Launch action!
    let base_pdf = build_multi_page_test_pdf(1, false);
    let safe_looking_launch = LaunchSpec::new("readme.pdf");
    assert!(validate_launch_spec(&safe_looking_launch, LaunchPolicy::DenyAll).is_err());

    let blocked_pdf_res = PdfInteractiveBuilder::new()
        .add_link(LinkAnnotation::new(
            0,
            PdfRect::new(72.0, 700.0, 180.0, 720.0),
            PdfAction::launch(LaunchSpec::new("cmd.exe")),
        ))
        .apply_to_pdf_bytes(&base_pdf);
    assert!(
        blocked_pdf_res.is_err(),
        "/Launch must fail under default DenyAll policy"
    );

    // SafeDocumentExtensionsOnly still blocks executables, scripts, traversal, UNC, shell chars, params!
    for dangerous in [
        LaunchSpec::new("payload.exe"),
        LaunchSpec::new("run.bat"),
        LaunchSpec::new("script.ps1"),
        LaunchSpec::new("shell.sh"),
        LaunchSpec::new("../secret.pdf"),
        LaunchSpec::new("/etc/hosts.txt"),
        LaunchSpec::new(r"\\attacker\share\doc.pdf"),
        LaunchSpec::new("C:\\Windows\\doc.pdf"),
        LaunchSpec::new("doc.pdf;rm -rf /"),
        LaunchSpec {
            target_file: "doc.pdf".to_string(),
            parameters: Some("/c calc.exe".to_string()),
            default_directory: None,
            operation: Some("open".to_string()),
            new_window: None,
        },
    ] {
        assert!(
            validate_launch_spec(&dangerous, LaunchPolicy::SafeDocumentExtensionsOnly).is_err(),
            "Dangerous launch spec {dangerous:?} must be blocked"
        );
    }

    // Explicit benign relative document is allowed ONLY when SafeDocumentExtensionsOnly is opted in.
    assert!(
        validate_launch_spec(
            &LaunchSpec::new("docs/manual.pdf"),
            LaunchPolicy::SafeDocumentExtensionsOnly
        )
        .is_ok()
    );
}

/// Test 7: Wrapped-line multi-rect `/QuadPoints` hyperlink hit regions (3 wrapped text lines)
/// verify exact enclosing `/Rect` + 24-number `/QuadPoints` array through `PdfDocument::parse`.
#[test]
fn test_07_wrapped_line_quadpoints_link_hit_regions() {
    let base_pdf = build_multi_page_test_pdf(1, false);

    // A hyperlink wrapping across 3 lines:
    // Line 1: right half of line 1 (x=360..520, y=700..714)
    // Line 2: full width of line 2 (x=72..520, y=682..696)
    // Line 3: left portion of line 3 (x=72..240, y=664..678)
    let line_rects = vec![
        PdfRect::new(360.0, 700.0, 520.0, 714.0),
        PdfRect::new(72.0, 682.0, 520.0, 696.0),
        PdfRect::new(72.0, 664.0, 240.0, 678.0),
    ];

    let link = LinkAnnotation::from_wrapped_rects(
        0,
        &line_rects,
        PdfAction::uri("https://example.org/wrapped-link"),
    )
    .with_contents("Multi-line wrapped hyperlink");

    assert_eq!(link.quad_points.len(), 3);
    assert!((link.rect.llx - 72.0).abs() < 1e-6);
    assert!((link.rect.lly - 664.0).abs() < 1e-6);
    assert!((link.rect.urx - 520.0).abs() < 1e-6);
    assert!((link.rect.ury - 714.0).abs() < 1e-6);

    // Also test top-left coordinate helper for a 2-line wrapped link.
    let (tl_rect, tl_quads) = LinkQuadBuilder::from_top_left_line_rects(
        &[(400.0, 100.0, 120.0, 14.0), (72.0, 118.0, 180.0, 14.0)],
        841.89,
    );
    assert_eq!(tl_quads.len(), 2);
    assert!((tl_rect.ury - 741.89).abs() < 1e-3);

    let out_pdf = PdfInteractiveBuilder::new()
        .add_link(link)
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let parsed_links = parse_links_from_pdf(&parsed_doc);
    assert_eq!(parsed_links.len(), 1);
    assert_eq!(parsed_links[0].quad_points.len(), 3);
    assert_eq!(
        parsed_links[0].rect,
        Some(PdfRect::new(72.0, 664.0, 520.0, 714.0))
    );
    // First quad top-left x should be 360.0 (line 1), third quad bottom-right x should be 240.0 (line 3).
    assert!((parsed_links[0].quad_points[0][0] - 360.0).abs() < 1e-6);
    assert!((parsed_links[0].quad_points[2][6] - 240.0).abs() < 1e-6);
}

/// Test 8: Bidirectional Footnote (same page) & Endnote (cross-page) ↔ Back-Reference link pairs
/// round-trip with named destinations (`fn_1_body`, `fn_1_ref`, `en_2_body`, `en_2_ref`).
#[test]
fn test_08_footnote_bidirectional_link_pairs() {
    let base_pdf = build_multi_page_test_pdf(3, false);

    let fn1 = FootnoteLinkPair::new(
        1,
        false,
        0,
        PdfRect::new(240.0, 620.0, 252.0, 632.0),
        0,
        PdfRect::new(72.0, 88.0, 92.0, 100.0),
    )
    .with_preview("ISO 32000-1 §12.5.6.5 참고");

    let en2 = FootnoteLinkPair::new(
        2,
        true,
        1,
        PdfRect::new(310.0, 540.0, 322.0, 552.0),
        2,
        PdfRect::new(72.0, 720.0, 96.0, 734.0),
    )
    .with_preview("후주 상세 설명");

    let out_pdf = PdfInteractiveBuilder::new()
        .add_footnote_pair(&fn1)
        .add_footnote_pair(&en2)
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let links = parse_links_from_pdf(&parsed_doc);
    assert_eq!(
        links.len(),
        4,
        "2 bidirectional pairs must emit 4 link annotations"
    );

    // Verify forward & back-reference targets via named destinations.
    assert_eq!(
        links[0].action,
        Some(PdfAction::GoTo(PdfDestination::Named(
            "fn_1_body".to_string()
        )))
    );
    assert_eq!(
        links[1].action,
        Some(PdfAction::GoTo(PdfDestination::Named(
            "fn_1_ref".to_string()
        )))
    );
    assert_eq!(links[2].page_index, 1);
    assert_eq!(
        links[2].action,
        Some(PdfAction::GoTo(PdfDestination::Named(
            "en_2_body".to_string()
        )))
    );
    assert_eq!(links[3].page_index, 2);
    assert_eq!(
        links[3].action,
        Some(PdfAction::GoTo(PdfDestination::Named(
            "en_2_ref".to_string()
        )))
    );

    // Verify named destinations resolve to exact pages & coordinates!
    let fn1_body = lookup_named_dest(&parsed_doc, "fn_1_body").unwrap();
    assert_eq!(fn1_body.page_index(), Some(0));
    let fn1_ref = lookup_named_dest(&parsed_doc, "fn_1_ref").unwrap();
    assert_eq!(fn1_ref.page_index(), Some(0));
    let en2_body = lookup_named_dest(&parsed_doc, "en_2_body").unwrap();
    assert_eq!(en2_body.page_index(), Some(2));
    let en2_ref = lookup_named_dest(&parsed_doc, "en_2_ref").unwrap();
    assert_eq!(en2_ref.page_index(), Some(1));
}

/// Test 9: All 8 standard OCG layers (`PrintOnly`, `ScreenOnly`, `Watermark`, `Annotations`,
/// `Redactions`, `DraftGrid`, `KoreanTranslation`, `EnglishTranslation`), `/Usage` (`/Print`,
/// `/View`, `/Export`, `/Language`), `/Locked`, `/Order`, and `/AS` usage application dicts.
#[test]
fn test_09_ocg_all_standard_layers_and_usage_print_screen() {
    let base_pdf = build_multi_page_test_pdf(2, false);

    let mut builder = PdfInteractiveBuilder::new()
        .add_standard_layer(StandardLayerKind::PrintOnly)
        .add_standard_layer(StandardLayerKind::ScreenOnly)
        .add_standard_layer(StandardLayerKind::Watermark)
        .add_standard_layer(StandardLayerKind::Annotations)
        .add_standard_layer(StandardLayerKind::Redactions)
        .add_standard_layer(StandardLayerKind::DraftGrid)
        .add_standard_layer(StandardLayerKind::KoreanTranslation)
        .add_standard_layer(StandardLayerKind::EnglishTranslation)
        .with_page_mode(PageMode::UseOC);

    builder
        .bundle_mut()
        .ocg
        .add_order_group("Output Modes", ["print_only", "screen_only", "draft_grid"])
        .add_order_group("Overlays", ["watermark", "annotations", "redactions"])
        .add_order_group(
            "Translations",
            ["korean_translation", "english_translation"],
        );

    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    let oc = parse_oc_properties_from_pdf(&parsed_doc).expect("PDF must contain /OCProperties");
    assert_eq!(oc.layers.len(), 8);
    assert_eq!(oc.base_state, Some(OcgBaseState::On));

    let find_layer = |name: &str| {
        oc.layers
            .iter()
            .find(|l| l.name == name)
            .unwrap_or_else(|| panic!("Missing layer '{name}'"))
    };

    let print_only = find_layer("Print Only");
    assert!(print_only.is_default_off);
    assert_eq!(
        print_only.usage.print.as_ref().map(|p| p.print_state),
        Some(OcgUsageState::On)
    );
    assert_eq!(print_only.usage.view, Some(OcgUsageState::Off));

    let screen_only = find_layer("Screen Only");
    assert!(screen_only.is_default_on);
    assert_eq!(
        screen_only.usage.print.as_ref().map(|p| p.print_state),
        Some(OcgUsageState::Off)
    );
    assert_eq!(screen_only.usage.view, Some(OcgUsageState::On));

    let watermark = find_layer("Watermark");
    assert_eq!(
        watermark.usage.print.as_ref().and_then(|p| p.subtype),
        Some(OcgPrintSubtype::Watermark)
    );

    let redactions = find_layer("Redactions");
    assert!(redactions.is_locked);

    let ko = find_layer("한국어 (Korean)");
    assert_eq!(
        ko.usage.language.as_ref().map(|l| l.lang.as_str()),
        Some("ko-KR")
    );
    assert!(ko.is_default_on);

    let en = find_layer("English");
    assert_eq!(
        en.usage.language.as_ref().map(|l| l.lang.as_str()),
        Some("en-US")
    );
    assert!(en.is_default_off);

    // Verify /AS Usage Application Dictionaries exist for View, Print, Export, Language.
    assert!(
        oc.usage_applications
            .iter()
            .any(|(ev, cats)| ev == "Print" && cats.contains(&"Print".to_string()))
    );
    assert!(
        oc.usage_applications
            .iter()
            .any(|(ev, cats)| ev == "View" && cats.contains(&"View".to_string()))
    );
    assert!(
        oc.usage_applications
            .iter()
            .any(|(ev, cats)| ev == "Export" && cats.contains(&"Export".to_string()))
    );
}

/// Test 10: Mutually-exclusive `/RBGroups` radio layers (with automatic single-active reconciliation)
/// and `/Type /OCMD` membership dictionaries with `/P` policy + PDF 1.6+ `/VE` boolean expressions.
#[test]
fn test_10_ocg_radio_groups_and_ocmd_visibility_expressions() {
    let base_pdf = build_multi_page_test_pdf(1, false);

    // Deliberately mark BOTH radio-group members default_on = true to test auto-reconciliation.
    let ko = OcgLayer::from_preset(StandardLayerKind::KoreanTranslation).with_default_on(true);
    let en = OcgLayer::from_preset(StandardLayerKind::EnglishTranslation).with_default_on(true);
    let wm = OcgLayer::from_preset(StandardLayerKind::Watermark).with_default_on(true);

    // OCMD: visible when Watermark is ON AND NOT EnglishTranslation!
    let ocmd = OcmdSpec::new(
        "ko_watermark",
        ["watermark", "english_translation"],
        OcmdPolicy::AllOn,
    )
    .with_visibility_expr(OcmdVisibilityExpr::And(vec![
        OcmdVisibilityExpr::Layer("watermark".to_string()),
        OcmdVisibilityExpr::Not(Box::new(OcmdVisibilityExpr::Layer(
            "english_translation".to_string(),
        ))),
    ]));

    let mut builder = PdfInteractiveBuilder::new()
        .add_ocg_layer(ko)
        .add_ocg_layer(en)
        .add_ocg_layer(wm)
        .add_ocg_radio_group(["korean_translation", "english_translation"])
        .add_ocmd(ocmd);

    // Validate reports a warning before reconciliation because both radio members were default_on.
    let warns = builder.bundle().ocg.validate();
    assert!(warns.iter().any(|w| w.contains("Radio group #0")));

    // Add an alternate config for English Print view.
    builder
        .bundle_mut()
        .ocg
        .add_alternate_config(OcgAlternateConfig {
            name: "English Only".to_string(),
            creator: Some("hwp2x".to_string()),
            base_state: OcgBaseState::Off,
            on_keys: vec!["english_translation".to_string()],
            off_keys: vec!["korean_translation".to_string()],
        });

    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    let oc = parse_oc_properties_from_pdf(&parsed_doc).unwrap();
    assert_eq!(oc.rb_groups.len(), 1);
    assert_eq!(oc.rb_groups[0].len(), 2);
    assert_eq!(oc.alternate_config_count, 1);

    // Auto-reconciliation guarantees Korean is ON and English was switched OFF.
    let ko_p = oc
        .layers
        .iter()
        .find(|l| l.name.contains("Korean"))
        .unwrap();
    let en_p = oc.layers.iter().find(|l| l.name == "English").unwrap();
    assert!(ko_p.is_default_on);
    assert!(en_p.is_default_off);

    // Verify /Type /OCMD dictionary with /P /AllOn and /VE [/And ref [/Not ref]] was emitted.
    let ocmd_obj = parsed_doc
        .objects
        .values()
        .find_map(|o| {
            let d = o.as_dict()?;
            if d.get("Type").and_then(PdfObj::as_name) == Some("OCMD") {
                Some(d)
            } else {
                None
            }
        })
        .expect("PDF must contain emitted /Type /OCMD dictionary");
    assert_eq!(ocmd_obj.get("P").and_then(PdfObj::as_name), Some("AllOn"));
    let ve = ocmd_obj
        .get("VE")
        .and_then(PdfObj::as_array)
        .expect("OCMD must contain /VE array");
    assert_eq!(ve[0].as_name(), Some("And"));
    assert_eq!(ve.len(), 3);
    let not_expr = ve[2]
        .as_array()
        .expect("Second /And operand must be [/Not ref]");
    assert_eq!(not_expr[0].as_name(), Some("Not"));
}

/// Test 11: Content stream `BDC /OC /ocN ... EMC` wrappers, nested `OcgContentBuilder`,
/// balance verification, and page `/Resources -> /Properties << /ocN id 0 R >>` injection.
#[test]
fn test_11_ocg_content_stream_bdc_emc_wrapper_and_resources() {
    let wrapped = wrap_content_stream_ocg("oc1", "q 0.9 0 0 rg 72 700 100 20 re f Q");
    assert!(wrapped.starts_with("/OC /oc1 BDC\n"));
    assert!(wrapped.ends_with("EMC\n"));
    let found = verify_ocg_bdc_balance(&wrapped).unwrap();
    assert_eq!(found, vec!["oc1".to_string()]);

    // Nested OcgContentBuilder
    let mut cb = OcgContentBuilder::new();
    cb.begin_layer("oc1")
        .write_raw("q 1 0 0 RG 10 10 m 100 10 l S Q")
        .begin_layer("oc2")
        .write_raw("BT /F1 10 Tf (Inside nested EMC text) Tj ET")
        .end_layer()
        .unwrap()
        .end_layer()
        .unwrap();
    let nested = cb.finish().unwrap();
    let nested_refs = verify_ocg_bdc_balance(&nested).unwrap();
    assert_eq!(nested_refs, vec!["oc1".to_string(), "oc2".to_string()]);

    // Unbalanced streams must be rejected!
    assert!(verify_ocg_bdc_balance("/OC /oc1 BDC\nq Q").is_err());
    assert!(verify_ocg_bdc_balance("q Q\nEMC\n").is_err());

    // Inject layer-wrapped watermark overlay onto page 0 and verify /Resources /Properties + stream.
    let base_pdf = build_multi_page_test_pdf(1, false);
    let wrap = PageContentLayerWrap::new()
        .wrap_existing("screen_only")
        .append_layer_stream(
            "watermark",
            b"q 0.8 0.8 0.8 rg BT /F1 36 Tf 180 420 Td (CONFIDENTIAL) Tj ET Q".to_vec(),
            false,
        );

    let out_pdf = PdfInteractiveBuilder::new()
        .add_standard_layer(StandardLayerKind::ScreenOnly)
        .add_standard_layer(StandardLayerKind::Watermark)
        .add_page_content_wrap(0, wrap)
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let page_ids = collect_page_object_ids(&parsed_doc);
    let page_dict = parsed_doc.get_obj(page_ids[0]).unwrap().as_dict().unwrap();
    let props = page_dict
        .get("Resources")
        .and_then(|r| parsed_doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|r| r.get("Properties"))
        .and_then(|p| parsed_doc.resolve(p))
        .and_then(PdfObj::as_dict)
        .expect("Page /Resources must contain /Properties for OCG");
    assert!(props.contains_key("oc1"));
    assert!(props.contains_key("oc2"));

    // Concatenate all page content streams and verify balanced /OC BDC..EMC!
    let mut combined = String::new();
    let contents = page_dict.get("Contents").unwrap();
    let streams: Vec<&PdfObj> = match parsed_doc.resolve(contents).unwrap() {
        PdfObj::Array(arr) => arr.iter().collect(),
        single => vec![single],
    };
    for s in streams {
        let bytes = parsed_doc.decode_stream_obj(s).unwrap();
        combined.push_str(&String::from_utf8_lossy(&bytes));
    }
    let used_layers = verify_ocg_bdc_balance(&combined).unwrap();
    assert_eq!(used_layers, vec!["oc1".to_string(), "oc2".to_string()]);
    assert!(combined.contains("(CONFIDENTIAL)"));
}

/// Test 12: `/PageLabels` roman → decimal → uppercase roman → repeated-letter alpha →
/// ASCII/Korean appendix prefix formatting, balanced number-tree emission, and round-trip.
#[test]
fn test_12_page_labels_roman_decimal_appendix_prefix_formatting() {
    // Verify ISO 32000-1 §12.4.2 alpha repeated-letter rule and Roman numerals directly.
    assert_eq!(format_roman_numeral(1, false), "i");
    assert_eq!(format_roman_numeral(4, false), "iv");
    assert_eq!(format_roman_numeral(14, true), "XIV");
    assert_eq!(format_roman_numeral(1999, true), "MCMXCIX");
    assert_eq!(format_alpha_label(1, true), "A");
    assert_eq!(format_alpha_label(26, true), "Z");
    assert_eq!(format_alpha_label(27, true), "AA");
    assert_eq!(format_alpha_label(28, true), "BB");
    assert_eq!(format_alpha_label(53, false), "aaa");

    let mut labels = PageLabelTree::new();
    labels
        .add_cover(0, "Cover")
        .add_front_matter_roman(1, 1) // pages 1,2,3 -> i, ii, iii
        .add_body_decimal(4, 1) // pages 4,5,6 -> 1, 2, 3
        .add_appendix(7, "A-", PageLabelStyle::Decimal, 1) // pages 7,8 -> A-1, A-2
        .add_appendix(9, "부록-", PageLabelStyle::UpperAlpha, 1); // pages 9,10 -> 부록-A, 부록-B

    let expected_all = vec![
        "Cover", "i", "ii", "iii", "1", "2", "3", "A-1", "A-2", "부록-A", "부록-B",
    ];
    assert_eq!(labels.format_all_labels(11), expected_all);

    // Round-trip through an 11-page PDF with small leaf limit (3) to test balanced number tree!
    labels.set_max_leaf_size(3);
    let base_pdf = build_multi_page_test_pdf(11, false);
    let out_pdf = PdfInteractiveBuilder::new()
        .with_page_labels(labels)
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let parsed_labels =
        parse_page_labels_from_pdf(&parsed_doc).expect("PDF must contain /PageLabels number tree");
    assert_eq!(parsed_labels.format_all_labels(11), expected_all);
}

/// Test 13: `/EmbeddedFiles` balanced name-tree builder with PDF 2.0 / PDF/A-3 `/AFRelationship`
/// (`/Source`, `/Data`, `/Alternative`, `/Supplement`), FlateDecode compression, MD5 `/CheckSum`
/// & `/Size` `/Params` integrity verification, and Unicode Korean filename round-trip.
#[test]
fn test_13_embedded_files_pdf20_pdfa3_flate_and_md5_integrity() {
    let base_pdf = build_multi_page_test_pdf(2, false);

    let hwpx_payload =
        b"PK\x03\x04SYNTHETIC_HWPX_ARCHIVE_PAYLOAD_REPEATED_FOR_COMPRESSION_".repeat(25);
    let json_payload = r#"{"document":"report","version":2,"korean":"한글 데이터"}"#
        .as_bytes()
        .to_vec();
    let csv_payload = b"quarter,revenue\nQ1,120000\nQ2,185000\nQ3,210000\n".to_vec();
    let ko_txt_payload = "첨부 문서 본문 — PDF 2.0 & PDF/A-3 무결성 검증"
        .as_bytes()
        .to_vec();

    let att_source = EmbeddedAttachment::new(
        "original_source.hwpx",
        AttachmentRelationship::Source,
        hwpx_payload.clone(),
    )
    .with_description("Original editable HWPX source");
    let att_data = EmbeddedAttachment::new(
        "metrics.json",
        AttachmentRelationship::Data,
        json_payload.clone(),
    )
    .with_description("Structured KPI JSON");
    let att_supp = EmbeddedAttachment::new(
        "appendix.csv",
        AttachmentRelationship::Supplement,
        csv_payload.clone(),
    )
    .with_compression(false); // Explicitly test uncompressed attachment too
    let att_alt = EmbeddedAttachment::new(
        "요약본_대체텍스트.txt",
        AttachmentRelationship::Alternative,
        ko_txt_payload.clone(),
    )
    .with_description("한국어 대체 텍스트");

    let mut builder = PdfInteractiveBuilder::new()
        .pdf_version("2.0")
        .add_attachment(att_source)
        .add_attachment(att_data)
        .add_attachment(att_supp)
        .add_attachment(att_alt);
    builder.bundle_mut().attachments.set_max_leaf_size(2); // Force multi-level balanced EmbeddedFiles tree

    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    assert!(out_pdf.starts_with(b"%PDF-2.0"));

    let parsed_doc = parse_pdf(&out_pdf);
    let ef_verify = verify_catalog_name_tree(&parsed_doc, "EmbeddedFiles")
        .expect("Catalog must contain /Names /EmbeddedFiles");
    assert!(ef_verify.strictly_sorted);
    assert!(ef_verify.limits_valid);
    assert_eq!(ef_verify.total_entries, 4);
    assert!(ef_verify.max_depth >= 2);

    let extracted = parse_embedded_files_from_pdf(&parsed_doc).unwrap();
    assert_eq!(extracted.len(), 4);

    let by_name = |name: &str| {
        extracted
            .iter()
            .find(|e| e.filename == name)
            .unwrap_or_else(|| panic!("Missing extracted attachment '{name}'"))
    };

    let src = by_name("original_source.hwpx");
    assert_eq!(src.relationship, Some(AttachmentRelationship::Source));
    assert_eq!(src.mime_type.as_deref(), Some("application/haansofthwpx"));
    assert!(src.is_compressed);
    assert!(src.integrity_verified);
    assert!(src.in_catalog_af);
    assert_eq!(src.checksum_md5, Some(md5(&hwpx_payload)));
    assert_eq!(src.size_param, Some(hwpx_payload.len()));
    assert_eq!(src.data, hwpx_payload);

    let dat = by_name("metrics.json");
    assert_eq!(dat.relationship, Some(AttachmentRelationship::Data));
    assert_eq!(dat.mime_type.as_deref(), Some("application/json"));
    assert!(dat.integrity_verified);
    assert_eq!(dat.data, json_payload);

    let sup = by_name("appendix.csv");
    assert_eq!(sup.relationship, Some(AttachmentRelationship::Supplement));
    assert!(!sup.is_compressed);
    assert!(sup.integrity_verified);
    assert_eq!(sup.data, csv_payload);

    let alt = by_name("요약본_대체텍스트.txt");
    assert_eq!(alt.relationship, Some(AttachmentRelationship::Alternative));
    assert_eq!(alt.description.as_deref(), Some("한국어 대체 텍스트"));
    assert!(alt.integrity_verified);
    assert_eq!(alt.data, ko_txt_payload);
}

/// Test 14: `/ViewerPreferences` (`Duplex`, `Direction /R2L`, `DisplayDocTitle`,
/// `NonFullScreenPageMode`, `PrintScaling`, `PrintPageRange`, `NumCopies`, `Enforce`) plus
/// Catalog `/PageMode`, `/PageLayout`, and `/OpenAction` round-trip.
#[test]
fn test_14_viewer_preferences_duplex_r2l_title_and_page_modes() {
    let base_pdf = build_multi_page_test_pdf(4, true);

    let mut vp = ViewerPreferences::vertical_cjk_r2l()
        .with_print_scaling(PrintScaling::None)
        .with_num_copies(3);
    vp.fit_window = true;
    vp.center_window = true;
    vp.pick_tray_by_pdf_size = Some(true);
    vp.view_area = Some(PageBoundaryBox::CropBox);
    vp.print_area = Some(PageBoundaryBox::TrimBox);
    vp.print_page_range = vec![(1, 2), (4, 4)];
    vp.enforce = vec!["PrintScaling".to_string()];

    let out_pdf = PdfInteractiveBuilder::new()
        .with_viewer_preferences(vp.clone())
        .with_page_mode(PageMode::UseOutlines)
        .with_page_layout(PageLayout::TwoPageRight)
        .with_open_action(OpenActionSpec::Destination(PdfDestination::fit_h(
            1,
            Some(750.0),
        )))
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let parsed_vp = parse_viewer_preferences_from_pdf(&parsed_doc)
        .expect("PDF must contain /ViewerPreferences");
    assert_eq!(parsed_vp, vp);

    let catalog = parsed_doc
        .trailer
        .get("Root")
        .and_then(|r| parsed_doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .unwrap();
    assert_eq!(
        catalog.get("PageMode").and_then(PdfObj::as_name),
        Some("UseOutlines")
    );
    assert_eq!(
        catalog.get("PageLayout").and_then(PdfObj::as_name),
        Some("TwoPageRight")
    );
    let page_map = build_page_id_to_index(&parsed_doc);
    let open_dest = catalog
        .get("OpenAction")
        .and_then(|oa| PdfDestination::parse_from_pdf_obj(&parsed_doc, oa, &page_map));
    assert_eq!(open_dest, Some(PdfDestination::fit_h(1, Some(750.0))));
}

/// Test 15: `/Trans` slide transitions across styles (`Fade`, `Dissolve`, `Wipe`, `Split`, `Fly`
/// with `/SS` + `/B`, `Push`, `Glitter`) plus per-page `/Dur` auto-advance timing.
#[test]
fn test_15_slide_transitions_all_styles_and_page_dur() {
    let base_pdf = build_multi_page_test_pdf(6, false);

    let t0 = PageTransition::fade(0.75).with_display_duration(5.0);
    let t1 = PageTransition::dissolve(1.25).with_display_duration(8.0);
    let t2 = PageTransition::wipe_left(0.5);
    let t3 = PageTransition::split_horizontal_out(1.0);
    let t4 = PageTransition::fly_in(0.8, 0.5, true).with_display_duration(4.0);
    let t5 = PageTransition::new(TransitionStyle::Glitter, 1.5)
        .with_direction(TransitionDirection::TopLeftToBottomRight);

    let out_pdf = PdfInteractiveBuilder::new()
        .with_page_mode(PageMode::FullScreen)
        .with_viewer_preferences(ViewerPreferences::presentation_kiosk())
        .add_page_transition(0, t0.clone())
        .add_page_transition(1, t1.clone())
        .add_page_transition(2, t2.clone())
        .add_page_transition(3, t3.clone())
        .add_page_transition(4, t4.clone())
        .add_page_transition(5, t5.clone())
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let parsed_doc = parse_pdf(&out_pdf);
    let page_ids = collect_page_object_ids(&parsed_doc);
    assert_eq!(page_ids.len(), 6);

    let expected = [t0, t1, t2, t3, t4, t5];
    for (idx, exp) in expected.iter().enumerate() {
        let pdict = parsed_doc
            .get_obj(page_ids[idx])
            .unwrap()
            .as_dict()
            .unwrap();
        let got = parse_transition_from_dict(&parsed_doc, pdict)
            .unwrap_or_else(|| panic!("Page {idx} missing /Trans"));
        assert_eq!(&got, exp, "Transition mismatch on page {idx}");
    }
}

/// Test 16: Full end-to-end `PdfInteractiveBundle` combining ALL interactive subsystems in a
/// single pass onto a multi-page PDF, verifying complete round-trip & `/Info` preservation.
#[test]
fn test_16_full_interactive_bundle_end_to_end_pdf_roundtrip() {
    let base_pdf = build_multi_page_test_pdf(5, true);

    let ch1 = OutlineNode::new("1. 문서 개요", PdfDestination::fit_h(0, Some(780.0)))
        .with_bold(true)
        .with_color(PdfRgbColor::NAVY)
        .add_child(OutlineNode::to_named("1.1 핵심 지표", "kpi_section"));
    let ch2 = OutlineNode::new("2. 부록", PdfDestination::fit(3))
        .collapsed()
        .add_child(OutlineNode::new("2.1 데이터 시트", PdfDestination::fit(4)));

    let fn_pair = FootnoteLinkPair::new(
        1,
        false,
        1,
        PdfRect::new(200.0, 600.0, 212.0, 612.0),
        1,
        PdfRect::new(72.0, 80.0, 90.0, 92.0),
    );

    let builder = PdfInteractiveBuilder::new()
        .add_outline(ch1)
        .add_outline(ch2)
        .add_named_destination(
            "kpi_section",
            PdfDestination::xyz(1, Some(72.0), Some(720.0), None),
        )
        .add_link(
            LinkAnnotation::uri(
                0,
                PdfRect::new(72.0, 680.0, 220.0, 696.0),
                "https://hwp2x.dev/docs",
            )
            .with_ocg("screen_only"),
        )
        .add_footnote_pair(&fn_pair)
        .add_standard_layer(StandardLayerKind::PrintOnly)
        .add_standard_layer(StandardLayerKind::ScreenOnly)
        .add_standard_layer(StandardLayerKind::Watermark)
        .add_page_content_wrap(
            0,
            PageContentLayerWrap::new().append_layer_stream(
                "watermark",
                b"BT /F1 18 Tf 200 400 Td (DRAFT) Tj ET".to_vec(),
                false,
            ),
        )
        .add_attachment(EmbeddedAttachment::new(
            "source.hwpx",
            AttachmentRelationship::Source,
            b"PK\x03\x04HWPX_DATA".to_vec(),
        ))
        .with_page_labels(PageLabelTree::standard_book(true, 1, 2, Some("A-")))
        .with_viewer_preferences(ViewerPreferences::book_duplex())
        .add_page_transition(0, PageTransition::fade(0.5));

    let validation = builder.bundle().validate(5);
    assert!(
        !validation.has_errors(),
        "Unexpected validation errors: {:?}",
        validation.issues
    );
    let stats = builder.bundle().stats();
    assert_eq!(stats.outline_item_count, 4);
    assert_eq!(stats.named_destination_count, 3);
    assert_eq!(stats.link_annotation_count, 3);
    assert_eq!(stats.ocg_layer_count, 3);
    assert_eq!(stats.embedded_file_count, 1);
    assert_eq!(stats.page_label_range_count, 4);
    assert_eq!(stats.page_transition_count, 1);
    assert!(stats.has_viewer_preferences);

    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    // Confirm existing /Info metadata was preserved.
    assert_eq!(parsed_doc.metadata().title, "Interactive PDF Fixture");

    // Confirm every interactive subsystem round-trips cleanly.
    let outlines = parse_outlines_from_pdf(&parsed_doc).unwrap().unwrap();
    assert!(outlines.link_invariants_valid && outlines.count_math_valid);
    assert_eq!(outlines.root_count, Some(3)); // ch1 (+1 child) + ch2 (collapsed) = 3

    assert_eq!(
        lookup_named_dest(&parsed_doc, "kpi_section"),
        Some(PdfDestination::xyz(1, Some(72.0), Some(720.0), None))
    );

    let links = parse_links_from_pdf(&parsed_doc);
    assert_eq!(links.len(), 3);
    assert!(
        links[0].ocg_ref.is_some(),
        "ScreenOnly link must carry /OC reference"
    );

    let oc = parse_oc_properties_from_pdf(&parsed_doc).unwrap();
    assert_eq!(oc.layers.len(), 3);

    let attachments = parse_embedded_files_from_pdf(&parsed_doc).unwrap();
    assert_eq!(attachments.len(), 1);
    assert!(attachments[0].integrity_verified);

    let labels = parse_page_labels_from_pdf(&parsed_doc).unwrap();
    assert_eq!(
        labels.format_all_labels(5),
        vec!["Cover", "i", "1", "2", "A-1"]
    );

    let vp = parse_viewer_preferences_from_pdf(&parsed_doc).unwrap();
    assert_eq!(vp.duplex, Some(DuplexMode::DuplexFlipLongEdge));
    assert!(vp.display_doc_title);
}

/// Test 17: Full `PdfInteractiveBuilder::from_document` pipeline on a vertical CJK `Document`
/// with bold title heuristic, hyperlinks, and inline footnotes.
#[test]
fn test_17_document_auto_extraction_pipeline_and_rtl_detection() {
    let mut doc = Document::new_blank();
    doc.summary.title = "세로쓰기 고전 문집".to_string();

    let big_bold = doc.doc_info.push_char_shape(CharShape {
        base_size: HwpUnit::from_pt(22.0),
        bold: true,
        ..CharShape::default()
    });

    let mut sec = Section::new(0);
    sec.vertical_mode = VerticalTextMode::VerticalUprightLatin;
    sec.paragraphs
        .push(Paragraph::styled_text(0, big_bold, "제1편 시조 선집"));

    let mut body_para = Paragraph::default();
    body_para.runs.push(Run::text(0, "참고 사이트: "));
    body_para.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "link1".to_string(),
            command: "https://example.kr/고전".to_string(),
            instruction: String::new(),
            text: "한국고전종합DB".to_string(),
        }),
    ));
    body_para.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("조선 중기 문헌 주석")],
        })),
    ));
    sec.paragraphs.push(body_para);
    doc.sections = vec![sec];

    let builder =
        PdfInteractiveBuilder::from_document(&doc, None, &InteractiveExtractOptions::default());
    let base_pdf = build_multi_page_test_pdf(2, false);
    let out_pdf = builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let parsed_doc = parse_pdf(&out_pdf);

    // Verify vertical CJK section automatically triggered /Direction /R2L + /DisplayDocTitle true!
    let vp = parse_viewer_preferences_from_pdf(&parsed_doc).unwrap();
    assert_eq!(vp.direction, Some(ReadingDirection::R2L));
    assert!(vp.display_doc_title);

    // Verify large bold heading auto-extracted into /Outlines.
    let outlines = parse_outlines_from_pdf(&parsed_doc).unwrap().unwrap();
    assert_eq!(outlines.roots.len(), 1);
    assert_eq!(outlines.roots[0].title, "제1편 시조 선집");

    // Verify hyperlink + bidirectional footnote pair (1 URI + 2 footnote links = 3 links).
    let links = parse_links_from_pdf(&parsed_doc);
    assert_eq!(links.len(), 3);
    assert!(
        links
            .iter()
            .any(|l| matches!(l.action, Some(PdfAction::Uri { .. })))
    );
    assert!(lookup_named_dest(&parsed_doc, "fn_1_body").is_some());
    assert!(lookup_named_dest(&parsed_doc, "fn_1_ref").is_some());
}

/// Test 18: Out-of-bounds validation, incremental catalog preservation (pre-existing `/Annots`,
/// `/Names`, `/AF`), empty bundle no-op safety, and 100% deterministic byte-identical output.
#[test]
fn test_18_validation_edge_cases_and_existing_catalog_preservation() {
    let base_pdf = build_multi_page_test_pdf(2, true);

    // 1. Out-of-bounds destination & transition detection via validate().
    let bad_bundle = PdfInteractiveBuilder::new()
        .add_outline(OutlineNode::new("Bad Page", PdfDestination::fit(9)))
        .add_link(LinkAnnotation::goto(
            5,
            PdfRect::new(0.0, 0.0, 10.0, 10.0),
            PdfDestination::fit(0),
        ))
        .add_page_transition(4, PageTransition::fade(1.0))
        .build();
    let report = bad_bundle.validate(2);
    assert!(report.has_errors());
    assert!(report.issues.len() >= 3);

    // 2. Empty bundle applies cleanly without corrupting the PDF.
    let noop_pdf = PdfInteractiveBuilder::new()
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();
    let noop_doc = parse_pdf(&noop_pdf);
    assert_eq!(noop_doc.total_page_count(), 2);

    // 3. Two-stage patching preserves existing /Annots, /Names /Dests, and /AF!
    let stage1 = PdfInteractiveBuilder::new()
        .add_named_destination("existing_anchor", PdfDestination::fit(0))
        .add_link(LinkAnnotation::uri(
            0,
            PdfRect::new(72.0, 700.0, 180.0, 714.0),
            "https://first.example.com",
        ))
        .add_attachment(EmbeddedAttachment::new(
            "first.txt",
            AttachmentRelationship::Supplement,
            b"first-payload".to_vec(),
        ))
        .apply_to_pdf_bytes(&base_pdf)
        .unwrap();

    let stage2 = PdfInteractiveBuilder::new()
        .add_link(LinkAnnotation::uri(
            0,
            PdfRect::new(72.0, 670.0, 180.0, 684.0),
            "https://second.example.com",
        ))
        .add_attachment(EmbeddedAttachment::new(
            "second.txt",
            AttachmentRelationship::Data,
            b"second-payload".to_vec(),
        ))
        .apply_to_pdf_bytes(&stage1)
        .unwrap();

    let parsed2 = parse_pdf(&stage2);
    // Pre-existing /Names /Dests survived adding /Names /EmbeddedFiles in stage 2!
    assert_eq!(
        lookup_named_dest(&parsed2, "existing_anchor"),
        Some(PdfDestination::fit(0))
    );
    // Both stage 1 and stage 2 links exist on page 0!
    let links = parse_links_from_pdf(&parsed2);
    assert_eq!(links.len(), 2);
    // Both stage 1 and stage 2 /AF entries exist!
    let cat = parsed2
        .trailer
        .get("Root")
        .and_then(|r| parsed2.resolve(r))
        .and_then(PdfObj::as_dict)
        .unwrap();
    let af_len = cat
        .get("AF")
        .and_then(|a| parsed2.resolve(a))
        .and_then(PdfObj::as_array)
        .map_or(0, <[PdfObj]>::len);
    assert_eq!(
        af_len, 2,
        "Pre-existing /AF entry must be preserved alongside new entry"
    );

    // 4. Determinism check: identical inputs produce bit-for-bit identical PDF bytes (wasm32-safe).
    let deterministic_builder = PdfInteractiveBuilder::new()
        .add_outline(OutlineNode::new("결정론적 북마크", PdfDestination::fit(0)))
        .add_standard_layer(StandardLayerKind::Watermark)
        .add_attachment(EmbeddedAttachment::new(
            "data.json",
            AttachmentRelationship::Data,
            br#"{"deterministic":true}"#.to_vec(),
        ))
        .with_page_labels(PageLabelTree::standard_book(false, 1, 1, None))
        .with_viewer_preferences(ViewerPreferences::accessible_pdf_ua());

    let run_a = deterministic_builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    let run_b = deterministic_builder.apply_to_pdf_bytes(&base_pdf).unwrap();
    assert_eq!(
        run_a, run_b,
        "Interactive PDF output must be 100% deterministic"
    );
}

//! Comprehensive 18-test verification suite for `renderer::html_export::epub_pro`.
//!
//! Covers:
//! - Deterministic CSS3 deduplication (`CharShape`, `ParaShape`, `BorderFill`, `StyleDef`)
//! - CSS Paged Media Level 3 (`@page`, `:first`, `:left`, `:right`, `@top-center`,
//!   `@bottom-right { content: counter(page) " / " counter(pages); }`, named `@page sec-N`)
//! - CSS Grid / `subgrid` table layout & `border-collapse`
//! - WCAG 2.1 AA dark-mode HSL luminance inversion (`contrast >= 4.5:1`)
//! - EPUB 3.3 OCF ZIP compliance (uncompressed `mimetype` at byte 0, `container.xml`,
//!   `content.opf` Dublin Core + `rendition:layout` + Schema.org `a11y`, `nav.xhtml` TOC +
//!   `page-list` + `landmarks`, embedded BinData images & `@font-face`, byte determinism)
//! - Semantic MathML 3.0 / Core serialization (`<math display="block">`, `<mfrac>`,
//!   `<msqrt>`, `<mroot>`, `<msubsup>`, `<mtable>`, `<mover>`/`<munder>`) & XML tag balance
//! - DPUB-ARIA bidirectional footnote/endnote links (`doc-noteref` <-> `doc-footnote` <-> `doc-backlink`)
//! - Accessible tables (`<th scope="col|colgroup|row|rowgroup">` + `<td headers="...">`) with `rowspan`/`colspan`
//! - `<figure>`/`<figcaption>`, Dutmal `<ruby>`/`<rt>`, zero-CDN interactive print reader shell
//!   with Korean typography defaults, and strict XSS escaping across HTML/CSS/JSON/MathML/EPUB.

use super::*;
use crate::model::{
    Alignment, ApplyPageTarget, BinDataItem, BorderEdge, BorderFill, BorderLineKind, CharShape,
    ChartKind, ChartObject, ChartSeries, ColumnDef, Document, DocumentLossless, EquationObject,
    FieldControl, FieldKind, FootnoteObject, HeaderFooter, HeadingKind, InlineControl, PageDef,
    ParaShape, Paragraph, ParagraphExt, PictureObject, RichInlineControl, RubyPosition, RubyText,
    Run, Section, ShapeKind, ShapeObject, Table, TableCell, TableRow, UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit};
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

/// Minimal valid 1x1 PNG header + bytes for BinData image tests.
fn sample_png_bytes() -> Vec<u8> {
    vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R', // IHDR chunk
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77,
        0x53, 0xDE,
    ]
}

/// Minimal JPEG magic bytes for BinData MIME detection tests.
fn sample_jpeg_bytes() -> Vec<u8> {
    vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0xFF, 0xD9,
    ]
}

/// Minimal WOFF2 header bytes for embedded `@font-face` tests.
fn sample_woff2_bytes() -> Vec<u8> {
    vec![
        b'w', b'O', b'F', b'2', 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20,
    ]
}

fn read_zip_text(archive: &mut ZipArchive<Cursor<&[u8]>>, path: &str) -> String {
    let mut f = archive
        .by_name(path)
        .unwrap_or_else(|e| panic!("Expected ZIP entry '{path}': {e}"));
    let mut out = String::new();
    f.read_to_string(&mut out).expect("valid UTF-8 ZIP entry");
    out
}

#[test]
fn test_01_css_deduplication_char_para_and_border_shapes() {
    let mut doc = Document::new_blank();

    // Push 3 identical CharShapes (distinct IDs, identical visual properties)
    let cs_template = CharShape {
        base_size: HwpUnit::from_pt(12.0),
        bold: true,
        italic: true,
        underline: UnderlineKind::Bottom,
        text_color: ColorRef::rgb(20, 60, 120),
        ..CharShape::default()
    };
    let cs_a = doc.doc_info.push_char_shape(cs_template.clone());
    let cs_b = doc.doc_info.push_char_shape(cs_template.clone());
    let cs_c = doc.doc_info.push_char_shape(cs_template);

    // Push 2 identical ParaShapes
    let ps_template = ParaShape {
        alignment: Alignment::Center,
        space_before: HwpUnit::from_pt(8.0),
        space_after: HwpUnit::from_pt(12.0),
        line_spacing_value: 175,
        ..ParaShape::default()
    };
    let ps_a = doc.doc_info.push_para_shape(ps_template.clone());
    let ps_b = doc.doc_info.push_para_shape(ps_template);

    // Push 2 identical BorderFills
    let bf_a = BorderFill::solid_box(10, Some(ColorRef::rgb(235, 240, 250)));
    let bf_b = BorderFill::solid_box(11, Some(ColorRef::rgb(235, 240, 250)));
    doc.doc_info.border_fills.push(bf_a);
    doc.doc_info.border_fills.push(bf_b);

    let compiler = CssCompiler::with_defaults();
    let compiled = compiler.compile(&doc, &[]);

    assert_eq!(compiled.char_class(cs_a), compiled.char_class(cs_b));
    assert_eq!(compiled.char_class(cs_b), compiled.char_class(cs_c));
    assert_eq!(compiled.para_class(ps_a), compiled.para_class(ps_b));
    assert_eq!(compiled.border_class(10), compiled.border_class(11));

    // At least 2 char + 1 para + 1 border duplicate rules must have been eliminated
    assert!(
        compiled.stats.rules_eliminated >= 4,
        "expected >= 4 deduplicated rules, got {}",
        compiled.stats.rules_eliminated
    );
    assert!(compiled.stats.bytes_saved_estimate > 0);
    assert!(compiled.stats.unique_char_classes < compiled.stats.input_char_shapes);
    assert!(compiled.stats.unique_para_classes < compiled.stats.input_para_shapes);

    // Byte-for-byte determinism across repeated compilations
    let compiled2 = compiler.compile(&doc, &[]);
    assert_eq!(compiled.css_text, compiled2.css_text);
}

#[test]
fn test_02_css_paged_media_margin_boxes_and_named_sections() {
    let mut doc = Document::sample_demo();
    // Add a landscape second section with 2 columns
    let mut sec2 = Section::new(1);
    sec2.page_def = PageDef {
        landscape: true,
        gutter: HwpUnit::from_mm(8.0),
        ..PageDef::default()
    };
    sec2.column_def = ColumnDef {
        count: 2,
        gap: HwpUnit::from_mm(10.0),
        same_width: true,
        separator_line: true,
    };
    sec2.headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("Appendix Landscape Header")],
    });
    sec2.paragraphs
        .push(Paragraph::from_text("Second section body."));
    doc.sections.push(sec2);

    let compiler = CssCompiler::with_defaults();
    let compiled = compiler.compile(&doc, &[]);
    let pm = &compiled.paged_media_css;

    assert!(pm.contains("@page {"));
    assert!(pm.contains("@page :first {"));
    assert!(pm.contains("@page :left {"));
    assert!(pm.contains("@page :right {"));
    assert!(pm.contains("@top-center {"));
    assert!(pm.contains("@bottom-right {"));
    assert!(pm.contains(r#"content: counter(page) " / " counter(pages);"#));
    assert!(pm.contains("@footnote {"));
    assert!(pm.contains("@page sec-0 {"));
    assert!(pm.contains("@page sec-1 {"));
    // Landscape A4 effective width = 297.00mm, height = 210.00mm
    assert!(pm.contains("297.00mm 210.00mm"));
    assert!(pm.contains("Appendix Landscape Header"));
    assert!(compiled.css_text.contains("column-count: 2;"));
    assert!(
        compiled
            .css_text
            .contains("column-rule: 1px solid var(--pub-border);")
    );
}

#[test]
fn test_03_css_grid_subgrid_table_and_border_styles() {
    let mut doc = Document::new_blank();
    let bf = BorderFill {
        id: 20,
        top: BorderEdge {
            kind: BorderLineKind::DoubleSlim,
            width: HwpUnit::from_mm(0.5),
            color: ColorRef::rgb(10, 20, 30),
        },
        right: BorderEdge {
            kind: BorderLineKind::Dash,
            width: HwpUnit::from_mm(0.3),
            color: ColorRef::rgb(40, 50, 60),
        },
        bottom: BorderEdge {
            kind: BorderLineKind::Dot,
            width: HwpUnit::from_mm(0.25),
            color: ColorRef::rgb(70, 80, 90),
        },
        left: BorderEdge {
            kind: BorderLineKind::Solid,
            width: HwpUnit::from_mm(0.4),
            color: ColorRef::BLACK,
        },
        background_color: Some(ColorRef::rgb(245, 248, 252)),
    };
    doc.doc_info.border_fills.push(bf);

    let compiled = CssCompiler::with_defaults().compile(&doc, &[]);
    assert!(
        compiled
            .table_grid_css
            .contains("border-collapse: collapse;")
    );
    assert!(
        compiled
            .table_grid_css
            .contains("grid-template-columns: subgrid;")
    );
    assert!(
        compiled
            .table_grid_css
            .contains("grid-column: span var(--cell-colspan, 1);")
    );
    assert!(
        compiled
            .table_grid_css
            .contains("grid-row: span var(--cell-rowspan, 1);")
    );
    assert!(
        compiled
            .table_grid_css
            .contains("content: attr(data-label);")
    );

    // Verify mapped border styles
    assert!(compiled.css_text.contains("double #0A141E"));
    assert!(compiled.css_text.contains("dashed #28323C"));
    assert!(compiled.css_text.contains("dotted #46505A"));
    assert!(compiled.css_text.contains("solid #000000"));
}

#[test]
fn test_04_dark_mode_hsl_luminance_inversion_wcag_aa_contrast() {
    let test_colors = [
        ColorRef::BLACK,
        ColorRef::rgb(15, 23, 42),    // Dark slate
        ColorRef::rgb(22, 48, 92),    // Deep navy
        ColorRef::rgb(140, 20, 20),   // Dark burgundy
        ColorRef::rgb(0, 100, 0),     // Forest green
        ColorRef::rgb(0, 0, 255),     // Pure saturated blue (hardest WCAG case)
        ColorRef::rgb(110, 110, 110), // Mid gray
        ColorRef::rgb(180, 140, 10),  // Ochre gold
        ColorRef::rgb(255, 255, 0),   // Bright yellow
        ColorRef::WHITE,
    ];

    for fg in test_colors {
        // Verify RGB <-> HSL round-trip stays within +/- 1 channel quantization error
        let hsl = rgb_to_hsl(fg);
        let rt = hsl_to_rgb(hsl);
        assert!((i16::from(fg.r) - i16::from(rt.r)).abs() <= 1);
        assert!((i16::from(fg.g) - i16::from(rt.g)).abs() <= 1);
        assert!((i16::from(fg.b) - i16::from(rt.b)).abs() <= 1);

        // Verify dark-mode luminance inversion strictly meets WCAG AA (>= 4.5:1)
        let dark_fg =
            invert_luminance_for_dark_mode(fg, DARK_MODE_SURFACE, WCAG_AA_NORMAL_CONTRAST);
        let ratio = wcag_contrast_ratio(dark_fg, DARK_MODE_SURFACE);
        assert!(
            ratio >= WCAG_AA_NORMAL_CONTRAST,
            "Dark-mode contrast for {:?} -> {:?} on {:?} was {:.2}:1 (< 4.5:1)",
            fg,
            dark_fg,
            DARK_MODE_SURFACE,
            ratio
        );
        assert!(meets_wcag_aa(dark_fg, DARK_MODE_SURFACE));
    }

    // Verify baseline dark ink & sepia ink also exceed WCAG AA
    assert!(wcag_contrast_ratio(DARK_MODE_INK, DARK_MODE_SURFACE) >= 12.0);
    assert!(wcag_contrast_ratio(SEPIA_MODE_INK, SEPIA_MODE_SURFACE) >= 8.0);
}

#[test]
fn test_05_dark_mode_media_query_and_theme_overrides() {
    let mut doc = Document::sample_demo();
    doc.doc_info.push_char_shape(CharShape {
        text_color: ColorRef::rgb(12, 34, 150),
        shade_color: Some(ColorRef::rgb(255, 248, 196)),
        ..CharShape::default()
    });

    let compiled = CssCompiler::with_defaults().compile(&doc, &[]);
    assert!(
        compiled
            .dark_mode_css
            .contains("@media (prefers-color-scheme: dark)")
    );
    assert!(
        compiled
            .dark_mode_css
            .contains(":root[data-theme=\"dark\"]")
    );
    assert!(compiled.css_text.contains(":root[data-theme=\"sepia\"]"));
    assert!(compiled.css_text.contains("@media print"));
    assert!(!compiled.dark_color_audit.is_empty());
    assert!(
        compiled.stats.min_dark_contrast_ratio >= WCAG_AA_NORMAL_CONTRAST,
        "min dark contrast was {:.2}",
        compiled.stats.min_dark_contrast_ratio
    );
    for entry in &compiled.dark_color_audit {
        assert!(entry.contrast_ratio >= WCAG_AA_NORMAL_CONTRAST);
    }
}

#[test]
fn test_06_epub3_zip_ocf_uncompressed_mimetype_at_byte_zero() {
    let doc = Document::sample_demo();
    let cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable);
    let publisher = WebPublisherPro::new(cfg);
    let bundle = publisher
        .publish(&doc)
        .expect("publish EPUB 3.3 reflowable");

    assert!(bundle.is_epub());
    let epub = bundle.epub_bytes.as_deref().expect("epub_bytes present");
    assert!(epub.len() > 500);

    // Strict raw byte-level OCF 3.3 check at byte offset 0
    assert_eq!(&epub[0..4], b"PK\x03\x04", "ZIP local header at byte 0");
    let comp_method = u16::from_le_bytes([epub[8], epub[9]]);
    assert_eq!(
        comp_method, 0,
        "mimetype MUST be stored uncompressed (method 0)"
    );
    let name_len = usize::from(u16::from_le_bytes([epub[26], epub[27]]));
    let extra_len = usize::from(u16::from_le_bytes([epub[28], epub[29]]));
    assert_eq!(&epub[30..30 + name_len], b"mimetype");
    let payload_start = 30 + name_len + extra_len;
    assert_eq!(
        &epub[payload_start..payload_start + EPUB_MIMETYPE.len()],
        b"application/epub+zip"
    );

    // Run full OCF compliance verifier
    let report = verify_epub3_ocf(epub).expect("verify OCF");
    assert!(
        report.is_valid,
        "OCF verification failed: {:?}",
        report.errors
    );
    assert!(report.mimetype_first_at_byte_zero);
    assert!(report.mimetype_uncompressed);
    assert!(report.mimetype_exact_payload);
    assert_eq!(report.rendition_layout, "reflowable");
}

#[test]
fn test_07_epub3_container_opf_nav_and_schema_a11y_metadata() {
    let doc = Document::sample_demo();
    let cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable)
        .with_title("표준 EPUB 3.3 전자책")
        .with_author("홍길동")
        .with_lang("ko");
    let epub = WebPublisherPro::new(cfg)
        .publish_epub(&doc)
        .expect("publish_epub");

    let mut archive = ZipArchive::new(Cursor::new(epub.as_slice())).expect("open ZIP");
    assert_eq!(archive.by_index(0).unwrap().name().unwrap(), "mimetype");
    assert_eq!(
        archive.by_index(0).unwrap().compression(),
        CompressionMethod::Stored
    );

    let container = read_zip_text(&mut archive, "META-INF/container.xml");
    assert!(container.contains("urn:oasis:names:tc:opendocument:xmlns:container"));
    assert!(container.contains("full-path=\"OEBPS/content.opf\""));

    let opf = read_zip_text(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("version=\"3.0\""));
    assert!(opf.contains("<dc:title id=\"title-main\">표준 EPUB 3.3 전자책</dc:title>"));
    assert!(opf.contains("<dc:creator id=\"creator-0\">홍길동</dc:creator>"));
    assert!(opf.contains("<dc:language>ko</dc:language>"));
    assert!(opf.contains("<meta property=\"rendition:layout\">reflowable</meta>"));
    // Schema.org + EPUB a11y metadata
    assert!(opf.contains("<meta property=\"schema:accessMode\">textual</meta>"));
    assert!(
        opf.contains("<meta property=\"schema:accessibilityFeature\">structuralNavigation</meta>")
    );
    assert!(opf.contains("<meta property=\"schema:accessibilityFeature\">MathML</meta>"));
    assert!(opf.contains("<meta property=\"schema:accessibilityFeature\">pageNavigation</meta>"));
    assert!(opf.contains("<meta property=\"schema:accessibilityHazard\">none</meta>"));
    assert!(opf.contains("<meta property=\"schema:accessibilitySummary\">"));
    assert!(opf.contains("properties=\"mathml\""));

    let nav = read_zip_text(&mut archive, "OEBPS/nav.xhtml");
    assert!(nav.contains("epub:type=\"toc\""));
    assert!(nav.contains("role=\"doc-toc\""));
    assert!(nav.contains("epub:type=\"page-list\""));
    assert!(nav.contains("role=\"doc-pagelist\""));
    assert!(nav.contains("epub:type=\"landmarks\""));
    assert!(nav.contains("epub:type=\"bodymatter\""));

    let report = verify_epub3_ocf(&epub).expect("ocf verify");
    assert!(report.is_valid, "errors: {:?}", report.errors);
    assert!(report.has_toc);
    assert!(report.has_page_list);
    assert!(report.has_landmarks);
    assert!(report.has_a11y_metadata);
}

#[test]
fn test_08_epub3_fixed_layout_pre_paginated_viewport_and_spreads() {
    let mut doc = Document::sample_demo();
    let mut p2 = Paragraph::from_text("Second fixed page content.");
    p2.page_break = true;
    doc.sections[0].paragraphs.push(p2);

    let cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3FixedLayout);
    let bundle = WebPublisherPro::new(cfg)
        .publish(&doc)
        .expect("publish EPUB 3.3 fixed layout");
    let epub = bundle.epub_bytes.as_deref().expect("epub bytes");

    let report = verify_epub3_ocf(epub).expect("verify fixed OCF");
    assert!(report.is_valid, "errors: {:?}", report.errors);
    assert_eq!(report.rendition_layout, "pre-paginated");

    let mut archive = ZipArchive::new(Cursor::new(epub)).expect("open zip");
    let opf = read_zip_text(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("<meta property=\"rendition:layout\">pre-paginated</meta>"));
    assert!(opf.contains("page-spread-right"));
    assert!(opf.contains("page-spread-left"));

    let ch1 = read_zip_text(&mut archive, "OEBPS/text/chapter-001.xhtml");
    assert!(ch1.contains("<meta name=\"viewport\" content=\"width="));
    assert!(ch1.contains(", height="));
    let ch2 = read_zip_text(&mut archive, "OEBPS/text/chapter-002.xhtml");
    assert!(ch2.contains("Second fixed page content."));
}

#[test]
fn test_09_epub3_embedded_bindata_images_and_font_face() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Media Rich EPUB".to_string();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: sample_png_bytes(),
    });
    doc.doc_info.bin_data.push(BinDataItem {
        id: 2,
        name: "BIN0002.jpg".to_string(),
        ext: "jpg".to_string(),
        data: sample_jpeg_bytes(),
    });
    // Duplicate of image 1 should deduplicate cleanly
    doc.doc_info.bin_data.push(BinDataItem {
        id: 3,
        name: "BIN0003.png".to_string(),
        ext: "png".to_string(),
        data: sample_png_bytes(),
    });

    doc.sections[0].paragraphs = vec![
        Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_px(200.0),
                    height: HwpUnit::from_px(120.0),
                    treat_as_char: true,
                    wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                    alt_text: "Architecture diagram".to_string(),
                }),
            )],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 2,
                    width: HwpUnit::from_px(160.0),
                    height: HwpUnit::from_px(90.0),
                    treat_as_char: true,
                    wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                    alt_text: "Sample photo".to_string(),
                }),
            )],
            ..Paragraph::default()
        },
    ];

    let font =
        EmbeddedFontAsset::from_bytes("Noto Serif KR", "noto-serif-kr.woff2", sample_woff2_bytes());
    let cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable).with_embedded_font(font);
    let bundle = WebPublisherPro::new(cfg)
        .publish(&doc)
        .expect("publish media EPUB");

    assert_eq!(
        bundle.stats.image_count, 2,
        "duplicate PNG should deduplicate to 2 images"
    );
    assert_eq!(bundle.stats.font_count, 1);

    let epub = bundle.epub_bytes.as_deref().expect("epub bytes");
    let report = verify_epub3_ocf(epub).expect("verify OCF");
    assert!(report.is_valid, "errors: {:?}", report.errors);

    let mut archive = ZipArchive::new(Cursor::new(epub)).expect("open zip");
    let opf = read_zip_text(&mut archive, "OEBPS/content.opf");
    assert!(opf.contains("media-type=\"image/png\""));
    assert!(opf.contains("media-type=\"image/jpeg\""));
    assert!(opf.contains("media-type=\"font/woff2\""));
    assert!(opf.contains("href=\"images/img-001.png\""));
    assert!(opf.contains("href=\"images/img-002.jpg\""));
    assert!(opf.contains("href=\"fonts/noto-serif-kr.woff2\""));

    let css = read_zip_text(&mut archive, "OEBPS/styles/stylesheet.css");
    assert!(css.contains("@font-face"));
    assert!(css.contains("font-family: \"Noto Serif KR\";"));
    assert!(css.contains("url(\"../fonts/noto-serif-kr.woff2\") format(\"woff2\")"));

    let ch1 = read_zip_text(&mut archive, "OEBPS/text/chapter-001.xhtml");
    assert!(ch1.contains("src=\"../images/img-001.png\""));
    assert!(ch1.contains("alt=\"Architecture diagram\""));
    assert!(ch1.contains("<figcaption"));
}

#[test]
fn test_10_epub3_byte_determinism_and_chapter_splitting() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Multi-Chapter Book".to_string();
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        ..ParaShape::default()
    });
    doc.sections[0].paragraphs = vec![
        Paragraph::styled_text(h1_ps, 0, "Chapter One"),
        Paragraph::from_text("First chapter body text."),
        Paragraph::styled_text(h1_ps, 0, "Chapter Two"),
        Paragraph::from_text("Second chapter body text."),
        Paragraph::styled_text(h1_ps, 0, "Chapter Three"),
        Paragraph::from_text("Third chapter body text."),
    ];

    let cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable)
        .with_chapter_split(ChapterSplitPolicy::HeadingLevel(1));
    let pub1 = WebPublisherPro::new(cfg.clone())
        .publish(&doc)
        .expect("run 1");
    let pub2 = WebPublisherPro::new(cfg).publish(&doc).expect("run 2");

    assert_eq!(pub1.stats.chapter_count, 3);
    assert_eq!(
        pub1.epub_bytes, pub2.epub_bytes,
        "EPUB output MUST be 100% byte-deterministic across runs"
    );

    let report = verify_epub3_ocf(pub1.epub_bytes.as_deref().unwrap()).expect("verify OCF");
    assert!(report.is_valid, "errors: {:?}", report.errors);
    assert_eq!(report.spine_item_count, 3);
}

#[test]
fn test_11_mathml_quadratic_formula_roots_scripts_matrices_and_balance() {
    let opts = MathMlOptions::default();

    let quad = serialize_hancom_equation_to_mathml("x = {-b +- sqrt{b^2 - 4ac}} over {2a}", &opts);
    assert!(quad.contains("<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"block\""));
    assert!(quad.contains("<mfrac>"));
    assert!(quad.contains("<msqrt>"));
    assert!(quad.contains("<msup>"));
    assert!(quad.contains("<semantics>"));
    assert!(quad.contains("<annotation encoding=\"application/x-hancom-equation\">"));
    let v_quad = validate_mathml_balance(&quad);
    assert!(
        v_quad.is_valid,
        "quadratic MathML errors: {:?}",
        v_quad.errors
    );

    let root_expr = serialize_hancom_equation_to_mathml("root 3 of {x^2 + 1}", &opts);
    assert!(root_expr.contains("<mroot>"));
    let v_root = validate_mathml_balance(&root_expr);
    assert!(v_root.is_valid, "mroot errors: {:?}", v_root.errors);

    let subsup_expr = serialize_hancom_equation_to_mathml("x_i^2 + a_{n+1}^{k}", &opts);
    assert!(subsup_expr.contains("<msubsup>"));
    let v_ss = validate_mathml_balance(&subsup_expr);
    assert!(v_ss.is_valid, "msubsup errors: {:?}", v_ss.errors);

    let mat_expr = serialize_hancom_equation_to_mathml("pmatrix { a & b # c & d }", &opts);
    assert!(mat_expr.contains("<mtable"));
    assert!(mat_expr.contains("<mtr>"));
    assert!(mat_expr.contains("<mtd>"));
    let v_mat = validate_mathml_balance(&mat_expr);
    assert!(v_mat.is_valid, "matrix errors: {:?}", v_mat.errors);
}

#[test]
fn test_12_mathml_accents_mover_munder_and_accessible_speech() {
    let opts = MathMlOptions::default();

    let accents = serialize_hancom_equation_to_mathml("hat x + bar y + vec z + underline w", &opts);
    assert!(accents.contains("<mover"));
    assert!(accents.contains("<munder"));
    let v_acc = validate_mathml_balance(&accents);
    assert!(v_acc.is_valid, "accents errors: {:?}", v_acc.errors);

    let limits = serialize_hancom_equation_to_mathml("sum from {i=1} to {n} x_i", &opts);
    assert!(limits.contains("<munderover>") || limits.contains("<msubsup>"));
    let v_lim = validate_mathml_balance(&limits);
    assert!(v_lim.is_valid, "limits errors: {:?}", v_lim.errors);

    // Accessible speech label checks
    let ast = crate::renderer::equation::parse_equation("x = {a} over {b}");
    let speech = equation_to_accessible_label(&ast);
    assert!(speech.contains("fraction"));
    assert!(speech.contains("over"));
    assert!(accents.contains("aria-label=\""));
}

#[test]
fn test_13_dpub_aria_footnote_and_endnote_roundtrip_links() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Academic Paper with Notes".to_string();

    let mut p1 = Paragraph::default();
    p1.runs
        .push(Run::text(0, "Korean legal citations use footnotes"));
    p1.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("First footnote commentary.")],
        })),
    ));
    p1.runs.push(Run::text(0, " and scholarly endnotes"));
    p1.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: true,
            paragraphs: vec![Paragraph::from_text("First endnote reference.")],
        })),
    ));
    p1.runs.push(Run::text(0, "."));

    let mut p2 = Paragraph::default();
    p2.runs.push(Run::text(0, "Second paragraph note"));
    p2.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 2,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("Second footnote detail.")],
        })),
    ));

    doc.sections[0].paragraphs = vec![p1, p2];

    let cfg =
        WebPublishConfig::for_mode(WebPublishMode::ReflowableSemantic).with_print_shell(false);
    let bundle = WebPublisherPro::new(cfg).publish(&doc).expect("publish");
    let html = bundle.primary_html.as_deref().expect("html");

    assert!(html.contains("role=\"doc-noteref\""));
    assert!(html.contains("role=\"doc-footnote\""));
    assert!(html.contains("role=\"doc-endnote\""));
    assert!(html.contains("role=\"doc-backlink\""));

    let audit = verify_footnote_roundtrip(html);
    assert!(
        audit.is_complete_roundtrip,
        "Footnote round-trip audit failed: {audit:?}"
    );
    assert_eq!(audit.noteref_count, 3);
    assert_eq!(audit.footnote_count, 3);
    assert_eq!(audit.backlink_count, 3);
}

#[test]
fn test_14_accessible_table_th_scope_and_headers_with_rowspan_colspan() {
    // 3 rows x 3 cols:
    // Row 0 (header): [ "Region" (rowspan=2), "Sales" (colspan=2) ]
    // Row 1 (header): [ "Q1", "Q2" ]
    // Row 2 (data):   [ "Seoul" (is_header=true -> scope="row"), "120", "150" ]
    let mut r0c0 = TableCell::simple(0, 0, HwpUnit::from_mm(40.0), "Region");
    r0c0.row_span = 2;
    r0c0.is_header = true;

    let mut r0c1 = TableCell::simple(1, 0, HwpUnit::from_mm(80.0), "Sales");
    r0c1.col_span = 2;
    r0c1.is_header = true;

    let mut r1c1 = TableCell::simple(1, 1, HwpUnit::from_mm(40.0), "Q1");
    r1c1.is_header = true;
    let mut r1c2 = TableCell::simple(2, 1, HwpUnit::from_mm(40.0), "Q2");
    r1c2.is_header = true;

    let mut r2c0 = TableCell::simple(0, 2, HwpUnit::from_mm(40.0), "Seoul");
    r2c0.is_header = true; // Row header
    let mut r2c1 = TableCell::simple(1, 2, HwpUnit::from_mm(40.0), "120");
    r2c1.is_header = false;
    let mut r2c2 = TableCell::simple(2, 2, HwpUnit::from_mm(40.0), "150");
    r2c2.is_header = false;

    let table = Table {
        id: 7,
        row_count: 3,
        col_count: 3,
        width: HwpUnit::from_mm(120.0),
        height: HwpUnit::from_mm(24.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::TablePageBreak::Cell,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: crate::model::TextWrapMode::TopAndBottom,
        outer_margin: crate::units::Margins::default(),
        border_fill_id: 1,
        rows: vec![
            TableRow {
                cells: vec![r0c0, r0c1],
            },
            TableRow {
                cells: vec![r1c1, r1c2],
            },
            TableRow {
                cells: vec![r2c0, r2c1, r2c2],
            },
        ],
    };

    let analysis = analyze_accessible_table(&table);
    assert_eq!(analysis.thead_row_count, 2);
    assert_eq!(analysis.row_cells[0][1].scope, Some(HeaderScope::ColGroup));
    assert_eq!(analysis.row_cells[1][0].scope, Some(HeaderScope::Col));
    assert_eq!(analysis.row_cells[2][0].scope, Some(HeaderScope::Row));

    // Data cell "120" (row 2, col 1) must reference Sales (0,1), Q1 (1,1), and Seoul (2,0)
    let c120 = &analysis.row_cells[2][1];
    assert!(!c120.is_header);
    assert!(c120.headers.contains(&"tbl-7-h-0-1".to_string()));
    assert!(c120.headers.contains(&"tbl-7-h-1-1".to_string()));
    assert!(c120.headers.contains(&"tbl-7-h-2-0".to_string()));

    let mut html = String::new();
    let opts = AccessibleTableRenderOptions {
        class_prefix: "hwp",
        caption: Some("Quarterly Regional Sales"),
        use_grid_subgrid: true,
        enable_mobile_reflow: true,
        table_border_class: None,
    };
    render_accessible_table(
        &mut html,
        &table,
        &opts,
        |buf, cell| buf.push_str(&escape_html(&cell.plain_text())),
        |_| None,
    );

    assert!(html.contains("<caption>Quarterly Regional Sales</caption>"));
    assert!(html.contains("scope=\"colgroup\""));
    assert!(html.contains("scope=\"col\""));
    assert!(html.contains("scope=\"row\""));
    assert!(html.contains("rowspan=\"2\""));
    assert!(html.contains("colspan=\"2\""));
    assert!(html.contains("headers=\"tbl-7-h-0-1 tbl-7-h-1-1 tbl-7-h-2-0\""));
    assert!(html.contains("data-label=\"Sales / Q1\""));
}

#[test]
fn test_15_figure_figcaption_chart_shape_and_dutmal_ruby_lossless() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Rich Lossless Document".to_string();

    let chart = ChartObject {
        title: "Annual Revenue".to_string(),
        kind: ChartKind::Column,
        categories: vec!["2024".to_string(), "2025".to_string()],
        series: vec![ChartSeries {
            name: "KRW".to_string(),
            values: vec![120.0, 185.0],
            color: Some(ColorRef::rgb(37, 99, 235)),
        }],
        width: HwpUnit::from_px(420.0),
        height: HwpUnit::from_px(240.0),
    };
    let shape = ShapeObject {
        kind: ShapeKind::Rectangle,
        paragraphs: vec![Paragraph::from_text("Callout Box")],
        ..ShapeObject::default()
    };

    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("Ruby paragraph: "),
        Paragraph {
            runs: vec![Run::control(0, InlineControl::Chart(Box::new(chart)))],
            ..Paragraph::default()
        },
        Paragraph {
            runs: vec![Run::control(0, InlineControl::Shape(Box::new(shape)))],
            ..Paragraph::default()
        },
    ];

    let mut lossless = DocumentLossless::from_document(doc);
    let mut p_ext = ParagraphExt::default();
    p_ext.rich_controls.push(RichInlineControl::Ruby(RubyText {
        main_text: "대한민국".to_string(),
        ruby_text: "大韓民國".to_string(),
        pos_type: RubyPosition::Top,
        ..RubyText::default()
    }));
    lossless.paragraph_exts.insert((0, 0), p_ext);

    let cfg =
        WebPublishConfig::for_mode(WebPublishMode::ReflowableSemantic).with_print_shell(false);
    let bundle = WebPublisherPro::new(cfg)
        .publish_lossless(&lossless)
        .expect("publish lossless");
    let html = bundle.primary_html.as_deref().expect("html");

    assert!(html.contains("<ruby"));
    assert!(html.contains("대한민국<rp>(</rp><rt>大韓民國</rt><rp>)</rp></ruby>"));
    assert!(html.contains("<figure"));
    assert!(html.contains("<figcaption"));
    assert!(html.contains("Annual Revenue"));
    assert!(html.contains("Callout Box"));
    assert!(html.contains("role=\"doc-pagebreak\""));
}

#[test]
fn test_16_print_shell_zero_cdn_korean_typography_and_controls() {
    let doc = Document::sample_demo();
    let cfg = WebPublishConfig::for_mode(WebPublishMode::ReflowableSemantic);
    let html = WebPublisherPro::new(cfg)
        .publish_html(&doc)
        .expect("publish with print shell");

    // Zero external CDN script/stylesheet references
    assert!(!html.contains("https://cdn."));
    assert!(!html.contains("https://fonts.googleapis.com"));
    assert!(!html.contains("<script src="));
    assert!(!html.contains("<link rel=\"stylesheet\" href=\"http"));

    // Interactive reader controls present
    assert!(html.contains("id=\"pub-sidebar\""));
    assert!(html.contains("role=\"doc-toc\""));
    assert!(html.contains("id=\"input-page-jump\""));
    assert!(html.contains("id=\"input-search-query\""));
    assert!(html.contains("createTreeWalker"));
    assert!(html.contains("data-set-theme=\"light\""));
    assert!(html.contains("data-set-theme=\"sepia\""));
    assert!(html.contains("data-set-theme=\"dark\""));
    assert!(html.contains("id=\"btn-zoom-in\""));
    assert!(html.contains("id=\"btn-layout-toggle\""));
    assert!(html.contains("id=\"btn-print-now\""));

    // Exact Korean typography CSS defaults
    assert!(html.contains("word-break: keep-all;"));
    assert!(html.contains("line-break: strict;"));
    assert!(html.contains("hanging-punctuation: allow-end last;"));
}

#[test]
fn test_17_xss_escaping_and_uri_sanitization_across_all_surfaces() {
    let mut doc = Document::new_blank();
    let payload = "</script><script>alert('xss')</script><img src=x onerror=alert(1)>";
    doc.summary.title = format!("Report {payload}");
    doc.summary.author = "\" onmouseover=\"alert(1)".to_string();

    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, payload));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "badlink".to_string(),
            command: "javascript:alert(document.cookie)".to_string(),
            instruction: String::new(),
            text: "Click me".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "goodlink".to_string(),
            command: "https://example.org/docs?a=1&b=2".to_string(),
            instruction: String::new(),
            text: "Safe Link".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Equation(EquationObject::new("x + \"<script>alert(1)</script>\"")),
    ));
    doc.sections[0].paragraphs = vec![p];

    let cfg = WebPublishConfig::for_mode(WebPublishMode::SingleFileArchive)
        .with_custom_css("body { color: red; }</style><script>alert(9)</script>");
    let html = WebPublisherPro::new(cfg)
        .publish_html(&doc)
        .expect("publish single file archive");

    // Raw injected script tags must NEVER appear unescaped anywhere in HTML, CSS, MathML, or JSON
    assert!(!html.contains("<script>alert('xss')</script>"));
    assert!(!html.contains("<script>alert(1)</script>"));
    assert!(!html.contains("<script>alert(9)</script>"));
    assert!(!html.contains("<img src=x onerror=alert(1)>"));
    assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
    assert!(!html.contains("\" onmouseover=\"alert(1)"));
    assert!(html.contains("&quot; onmouseover=&quot;alert(1)"));
    assert!(!html.contains("href=\"javascript:"));
    assert!(html.contains("href=\"https://example.org/docs?a=1&amp;b=2\""));
    // JSON island must unicode-escape </script>
    assert!(html.contains("\\u003c/script\\u003e"));
    // Sanitize URI unit checks
    assert!(sanitize_uri("javascript:alert(1)").is_none());
    assert!(sanitize_uri("vbscript:msgbox(1)").is_none());
    assert!(sanitize_uri("data:text/html,<script>alert(1)</script>").is_none());
    assert!(sanitize_uri("https://example.com/path").is_some());
    assert!(sanitize_uri("#section-1").is_some());

    // Also verify EPUB mode produces valid XML even with hostile payloads
    let epub_cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable);
    let epub = WebPublisherPro::new(epub_cfg)
        .publish_epub(&doc)
        .expect("publish hostile EPUB");
    let report = verify_epub3_ocf(&epub).expect("verify hostile EPUB OCF");
    assert!(
        report.is_valid,
        "hostile EPUB XML broken: {:?}",
        report.errors
    );
}

#[test]
fn test_18_all_five_publish_modes_end_to_end_sample_demo() {
    let mut doc = Document::sample_demo();
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: sample_png_bytes(),
    });
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_px(120.0),
                height: HwpUnit::from_px(80.0),
                treat_as_char: true,
                wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                alt_text: "Demo emblem".to_string(),
            }),
        )],
        ..Paragraph::default()
    });

    let modes = [
        WebPublishMode::ReflowableSemantic,
        WebPublishMode::FixedLayoutPrint,
        WebPublishMode::Epub3Reflowable,
        WebPublishMode::Epub3FixedLayout,
        WebPublishMode::SingleFileArchive,
    ];

    for mode in modes {
        let cfg = WebPublishConfig::for_mode(mode);
        let bundle = WebPublisherPro::new(cfg)
            .publish(&doc)
            .unwrap_or_else(|e| panic!("Mode {mode:?} failed: {e}"));

        assert_eq!(bundle.mode, mode);
        assert!(!bundle.primary_bytes().is_empty());
        assert!(!bundle.stylesheet_css.is_empty());
        assert!(bundle.stats.table_count >= 1);
        assert!(bundle.stats.equation_count >= 1);
        assert!(bundle.stats.dark_mode_min_contrast >= WCAG_AA_NORMAL_CONTRAST);

        if mode.is_epub() {
            assert!(bundle.primary_html.is_none());
            let epub = bundle.epub_bytes.as_deref().expect("epub bytes");
            let ocf = verify_epub3_ocf(epub).expect("verify OCF");
            assert!(ocf.is_valid, "mode {mode:?} OCF errors: {:?}", ocf.errors);
        } else {
            assert!(bundle.epub_bytes.is_none());
            let html = bundle.primary_html.as_deref().expect("html");
            assert!(html.contains("<!DOCTYPE html>"));
            if matches!(mode, WebPublishMode::SingleFileArchive) {
                assert!(html.contains("data:image/png;base64,"));
            }
        }
    }
}

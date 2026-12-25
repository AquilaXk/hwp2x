use super::*;
use crate::model::{
    ApplyPageTarget, BinDataItem, ChartKind, ChartObject, ChartSeries, Document, DocumentLossless,
    EquationObject, FieldControl, FieldKind, FootnoteObject, HeaderFooter, HeadingKind,
    InlineControl, PageDef, ParaShape, Paragraph, ParagraphExt, PictureObject, RichInlineControl,
    RubyText, Run, Section, Table, TableCell,
};
use crate::paint::{
    BookmarkNode, GroupMetadata, LayerNode, LinkAnnotation, LogicalPos, PaintBrush, PaintColor,
    PaintCommand, PaintDocument, PaintPage, PaintPlane, RenderProfile, ResourceArena,
    SceneLayerTree, SemanticRole, TextDecorations, TextSourceTable,
};
use crate::units::{ColorRef, HwpUnit, RectPx};

fn make_text_cmd(x: f64, y: f64, text: &str, font_size_px: f64, bold: bool) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.to_string(),
        font_family: "Noto Sans KR".to_string(),
        font_resource_id: None,
        font_size_px,
        bold,
        italic: false,
        color: PaintColor::BLACK,
        width_px: (text.chars().count() as f64 * font_size_px * 0.55).max(12.0),
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

fn make_tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
        ];
        writer.write_image_data(&pixels).expect("png data");
    }
    out
}

fn extract_viewer_json(html: &str) -> &str {
    let marker = "<script id=\"hwp-viewer-data\" type=\"application/json\">";
    let start = html.find(marker).expect("hwp-viewer-data script tag") + marker.len();
    let end = html[start..]
        .find("</script>")
        .expect("closing script tag for viewer data")
        + start;
    &html[start..end]
}

#[test]
fn accessible_svg_emits_aria_document_roles_title_desc_reading_order_and_focus_outlines() {
    let mut tree = SceneLayerTree::new(0, 793.7, 1122.52);

    // Header landmark
    tree.push_node(
        PaintPlane::PageForeground,
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: crate::paint::BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Header),
                label: Some("Quarterly Report Header".to_string()),
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(vec![make_text_cmd(
                40.0,
                28.0,
                "Running Header",
                10.0,
                false,
            )])],
        },
    );

    // Explicit H1 heading + inferred H2 heading
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: crate::paint::BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Paragraph),
                label: Some("h1".to_string()),
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(vec![make_text_cmd(
                40.0,
                80.0,
                "1. Executive Summary",
                24.0,
                true,
            )])],
        },
    );
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![make_text_cmd(
            40.0,
            120.0,
            "1.1 Key Highlights",
            19.0,
            true,
        )]),
    );

    // Semantic table with cells
    let make_cell = |x: f64, y: f64, text: &str| LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata::with_role(SemanticRole::Cell)),
        children: vec![LayerNode::leaf(vec![make_text_cmd(
            x, y, text, 12.0, false,
        )])],
    };
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: crate::paint::BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Table),
                label: Some("Financial Summary".to_string()),
                ..GroupMetadata::default()
            }),
            children: vec![
                make_cell(40.0, 200.0, "Metric"),
                make_cell(200.0, 200.0, "Value"),
                make_cell(40.0, 230.0, "Revenue"),
                make_cell(200.0, 230.0, "$4.2M"),
            ],
        },
    );

    // Semantic figure (chart)
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: crate::paint::BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Chart),
                label: Some("Annual Growth Chart".to_string()),
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(vec![
                PaintCommand::FillRect {
                    rect: RectPx {
                        x: 40.0,
                        y: 300.0,
                        width: 240.0,
                        height: 120.0,
                    },
                    brush: PaintBrush::Solid(PaintColor::rgb(37, 99, 235)),
                },
                make_text_cmd(50.0, 320.0, "YoY +28%", 12.0, false),
            ])],
        },
    );

    // Safe & unsafe links
    tree.links.push(LinkAnnotation::uri(
        RectPx {
            x: 40.0,
            y: 460.0,
            width: 120.0,
            height: 20.0,
        },
        "https://example.org/report",
    ));
    tree.links.push(LinkAnnotation::uri(
        RectPx {
            x: 40.0,
            y: 490.0,
            width: 120.0,
            height: 20.0,
        },
        "javascript:alert(1)",
    ));

    // Insert reading-order entries out of visual order to confirm strict logical sorting
    let mut text_sources = TextSourceTable::new();
    text_sources.insert_run(
        LogicalPos::new(0, 1, 0),
        0,
        40.0,
        150.0,
        180.0,
        16.0,
        164.0,
        "Second logical paragraph.",
    );
    text_sources.insert_run(
        LogicalPos::new(0, 0, 0),
        0,
        40.0,
        90.0,
        180.0,
        16.0,
        104.0,
        "First logical paragraph.",
    );

    let resources = ResourceArena::new();
    let opts = AccessibleSvgOptions {
        title: Some("Q4 Accessible Report".to_string()),
        description: Some("Vector page with full WCAG ARIA tree.".to_string()),
        svg_version: SvgA11yVersion::Svg20,
        ..AccessibleSvgOptions::default()
    };

    let svg_a = render_accessible_svg(&tree, &resources, Some(&text_sources), &opts);
    let svg_b = render_accessible_svg(&tree, &resources, Some(&text_sources), &opts);
    assert_eq!(svg_a, svg_b, "Accessible SVG export must be deterministic");

    // Root ARIA document metadata
    assert!(svg_a.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(svg_a.contains("role=\"document\""));
    assert!(svg_a.contains("data-svg-version=\"2.0\""));
    assert!(svg_a.contains("aria-labelledby=\"svg-title-p1\""));
    assert!(svg_a.contains("aria-describedby=\"svg-desc-p1\""));
    assert!(svg_a.contains("<title id=\"svg-title-p1\">Q4 Accessible Report</title>"));
    assert!(
        svg_a.contains("<desc id=\"svg-desc-p1\">Vector page with full WCAG ARIA tree.</desc>")
    );

    // Semantic groups: heading, table, figure, banner
    assert!(svg_a.contains("role=\"heading\" aria-level=\"1\""));
    assert!(svg_a.contains("role=\"heading\" aria-level=\"2\""));
    assert!(svg_a.contains("role=\"table\" aria-label=\"Financial Summary\""));
    assert!(svg_a.contains("role=\"row\""));
    assert!(svg_a.contains("role=\"columnheader\""));
    assert!(svg_a.contains("role=\"cell\""));
    assert!(svg_a.contains("role=\"figure\" aria-label=\"Annual Growth Chart\""));
    assert!(svg_a.contains("role=\"banner\""));

    // Logical reading-order verification: paragraph 0 appears before paragraph 1
    let idx_first = svg_a
        .find("First logical paragraph.")
        .expect("first logical text");
    let idx_second = svg_a
        .find("Second logical paragraph.")
        .expect("second logical text");
    assert!(
        idx_first < idx_second,
        "Reading-order groups must follow LogicalPos order"
    );

    // High-contrast focus outlines
    assert!(svg_a.contains(":focus-visible"));
    assert!(svg_a.contains("prefers-contrast: more"));
    assert!(svg_a.contains("forced-colors: active"));
    assert!(svg_a.contains("tabindex=\"0\""));

    // Safe links kept, unsafe javascript: link stripped
    assert!(svg_a.contains("href=\"https://example.org/report\""));
    assert!(!svg_a.contains("javascript:alert(1)"));

    // Verify SVG 1.1 mode emits version="1.1"
    let svg11 = render_accessible_svg(
        &tree,
        &resources,
        Some(&text_sources),
        &AccessibleSvgOptions {
            svg_version: SvgA11yVersion::Svg11,
            ..opts
        },
    );
    assert!(svg11.contains("version=\"1.1\""));
}

#[test]
fn document_accessible_svgs_export_headings_tables_and_figures() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Accessible Doc".to_string();
    doc.sections[0].paragraphs.clear();

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "Chapter One"));
    doc.sections[0]
        .paragraphs
        .push(Paragraph::with_equation(EquationObject::new("x over y")));

    let svgs = render_document_accessible_svgs(&doc, &AccessibleSvgOptions::default());
    assert!(!svgs.is_empty());
    assert!(svgs[0].contains("role=\"document\""));
    assert!(svgs[0].contains("role=\"heading\" aria-level=\"1\""));
    assert!(svgs[0].contains("Chapter One"));
    assert!(svgs[0].contains("role=\"figure\""));
    assert!(svgs[0].contains("role=\"math\""));
}

#[test]
fn paged_css_and_responsive_html_emit_running_headers_counters_footnotes_grid_tables_and_dark_mode()
{
    let mut doc = Document::new_blank();
    doc.summary.title = "Responsive Paged Report".to_string();
    doc.summary.author = "Wave 16 Team".to_string();
    doc.sections[0].paragraphs.clear();

    // Add Both, Even (:left), and Odd (:right) running headers + footer
    doc.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("Standard Running Header")],
    });
    doc.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Even,
        paragraphs: vec![Paragraph::from_text("Verso Left Header")],
    });
    doc.sections[0].headers.push(HeaderFooter {
        is_footer: false,
        target: ApplyPageTarget::Odd,
        paragraphs: vec![Paragraph::from_text("Recto Right Header")],
    });
    doc.sections[0].footers.push(HeaderFooter {
        is_footer: true,
        target: ApplyPageTarget::Both,
        paragraphs: vec![Paragraph::from_text("Confidential Footer")],
    });

    // Embed PNG
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: make_tiny_png(),
    });

    // Heading + body paragraph with footnote
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "1. Overview"));

    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "Body text with note"));
    p.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("Paged media footnote body.")],
        })),
    ));
    doc.sections[0].paragraphs.push(p);

    // Uniform 2-column table with header row -> Grid/Subgrid + data-label mobile reflow
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.rows[0].cells[0] = TableCell {
        is_header: true,
        ..TableCell::simple(0, 0, HwpUnit::from_mm(60.0), "Region")
    };
    tbl.rows[0].cells[1] = TableCell {
        is_header: true,
        ..TableCell::simple(1, 0, HwpUnit::from_mm(60.0), "Sales")
    };
    tbl.rows[1].cells[0] = TableCell::simple(0, 1, HwpUnit::from_mm(60.0), "Seoul");
    tbl.rows[1].cells[1] = TableCell::simple(1, 1, HwpUnit::from_mm(60.0), "1,250");
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    // Chart + Picture
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_mm(25.0),
                height: HwpUnit::from_mm(25.0),
                treat_as_char: true,
                wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                alt_text: "Brand Mark".to_string(),
            }),
        )],
        ..Paragraph::default()
    });
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Chart(Box::new(ChartObject {
                title: "Regional Breakdown".to_string(),
                kind: ChartKind::Column,
                categories: vec!["Seoul".to_string()],
                series: vec![ChartSeries {
                    name: "2026".to_string(),
                    values: vec![1250.0],
                    color: Some(ColorRef::rgb(37, 99, 235)),
                }],
                width: HwpUnit::from_mm(100.0),
                height: HwpUnit::from_mm(60.0),
            })),
        )],
        ..Paragraph::default()
    });

    // Add second landscape section to exercise per-section named @page rules
    let mut sec2 = Section::new(1);
    sec2.page_def = PageDef {
        landscape: true,
        ..PageDef::default()
    };
    sec2.paragraphs
        .push(Paragraph::from_text("Landscape Appendix"));
    doc.sections.push(sec2);

    // Wrap in DocumentLossless to test Dutmal <ruby>/<rt>
    let mut lossless = DocumentLossless::from_document(doc);
    let mut pext = ParagraphExt::default();
    pext.rich_controls.push(RichInlineControl::Ruby(RubyText {
        main_text: "韓國".to_string(),
        ruby_text: "한국".to_string(),
        ..RubyText::default()
    }));
    lossless.paragraph_exts.insert((0, 1), pext);

    let html =
        render_document_lossless_to_responsive_html(&lossless, &ResponsiveHtmlOptions::default())
            .expect("responsive html");

    // CSS Paged Media checks
    assert!(html.contains("@page {"));
    assert!(html.contains("@page :left {"));
    assert!(html.contains("@page :right {"));
    assert!(html.contains("@page :first {"));
    assert!(html.contains("@page section-1 {"));
    assert!(html.contains("position: running(header);"));
    assert!(html.contains("position: running(header-left);"));
    assert!(html.contains("position: running(header-right);"));
    assert!(html.contains("position: running(footer);"));
    assert!(html.contains(r#"@bottom-center { content: counter(page) " / " counter(pages);"#));
    assert!(html.contains("@footnote {"));
    assert!(html.contains("float: footnote;"));

    // Running HTML elements
    assert!(html.contains("class=\"hwp-header hwp-running-header\""));
    assert!(html.contains("class=\"hwp-header hwp-running-header-left\""));
    assert!(html.contains("class=\"hwp-header hwp-running-header-right\""));
    assert!(html.contains("class=\"hwp-footer hwp-running-footer\""));

    // Responsive CSS Grid / Subgrid tables + data-label mobile reflow
    assert!(html.contains("grid-template-columns: subgrid"));
    assert!(html.contains("td[data-label]::before"));
    assert!(html.contains("content: attr(data-label);"));
    assert!(html.contains("class=\"hwp-table hwp-responsive-table hwp-grid-table\""));
    assert!(html.contains("data-label=\"Region\""));
    assert!(html.contains("data-label=\"Sales\""));

    // Dark mode theming & print reset
    assert!(html.contains("<meta name=\"color-scheme\" content=\"light dark\">"));
    assert!(html.contains("@media (prefers-color-scheme: dark)"));
    assert!(html.contains("@media print"));

    // Semantic content & Dutmal ruby
    assert!(html.contains("<ruby>韓國<rp>(</rp><rt>한국</rt><rp>)</rp></ruby>"));
    assert!(html.contains("class=\"hwp-paged-footnote\""));
    assert!(html.contains("role=\"doc-footnote\""));
    assert!(html.contains("src=\"data:image/png;base64,"));
}

#[test]
fn standalone_viewer_bundle_is_zero_cdn_has_valid_json_and_all_interactive_controls() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Offline Viewer Spec".to_string();
    doc.sections[0].paragraphs.clear();

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    let h2_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 2,
        ..ParaShape::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "1. Architecture"));
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h2_ps, 0, "1.1 Zero-CDN Design"));
    doc.sections[0].paragraphs.push(Paragraph::from_text(
        "Instant client-side full-text search works completely offline.",
    ));

    let opts = StandaloneViewerOptions {
        default_zoom: ZoomMode::FitWidth,
        default_theme: ViewerTheme::Auto,
        ..StandaloneViewerOptions::default()
    };
    let html_a = render_standalone_viewer_html(&doc, &opts);
    let html_b = render_standalone_viewer_html(&doc, &opts);
    assert_eq!(
        html_a, html_b,
        "Standalone viewer HTML must be deterministic"
    );

    // 1. Strict Zero-CDN check: strip only the W3C SVG XML namespace and verify ZERO http:// or https:// URLs exist
    let without_svg_ns = html_a.replace("xmlns=\"http://www.w3.org/2000/svg\"", "");
    assert!(
        !without_svg_ns.contains("http://") && !without_svg_ns.contains("https://"),
        "Standalone viewer bundle must contain ZERO external http:// or https:// CDN links"
    );
    assert!(!html_a.contains("<script src="));
    assert!(!html_a.contains("<link rel=\"stylesheet\""));
    assert!(!html_a.contains("@import"));

    // 2. Validate embedded JSON manifest with serde_json
    let json_raw = extract_viewer_json(&html_a);
    let parsed: serde_json::Value =
        serde_json::from_str(json_raw).expect("embedded viewer JSON must be valid JSON");
    assert_eq!(parsed["title"], "Offline Viewer Spec");
    assert_eq!(parsed["defaultZoom"], "fit-width");
    assert_eq!(parsed["defaultTheme"], "auto");
    let pages = parsed["pages"].as_array().expect("pages array");
    assert!(!pages.is_empty());
    assert_eq!(parsed["pageCount"].as_u64(), Some(pages.len() as u64));
    let combined_text: String = pages
        .iter()
        .filter_map(|p| p["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(combined_text.contains("offline"));

    let toc = parsed["toc"].as_array().expect("toc array");
    assert_eq!(toc.len(), 2);
    assert_eq!(toc[0]["title"], "1. Architecture");
    assert_eq!(toc[0]["level"], 1);
    assert_eq!(toc[1]["title"], "1.1 Zero-CDN Design");
    assert_eq!(toc[1]["level"], 2);

    // 3. Interactive controls: TOC sidebar, instant search + highlight, zoom FitWidth/FitPage/50%-200%, dark mode toggle, print
    assert!(html_a.contains("id=\"hwp-sidebar\""));
    assert!(html_a.contains("id=\"hwp-toc-toggle\""));
    assert!(html_a.contains("id=\"hwp-search-input\""));
    assert!(html_a.contains("id=\"hwp-search-count\""));
    assert!(html_a.contains("id=\"hwp-search-prev\""));
    assert!(html_a.contains("id=\"hwp-search-next\""));
    assert!(html_a.contains("hwp-search-hit"));
    assert!(html_a.contains("id=\"hwp-zoom-select\""));
    assert!(html_a.contains("<option value=\"fit-width\" selected>FitWidth</option>"));
    assert!(html_a.contains("<option value=\"fit-page\">FitPage</option>"));
    assert!(html_a.contains("<option value=\"50\">50%</option>"));
    assert!(html_a.contains("<option value=\"200\">200%</option>"));
    assert!(html_a.contains("id=\"hwp-theme-toggle\""));
    assert!(html_a.contains("id=\"hwp-print-btn\""));
    assert!(html_a.contains("window.print()"));
}

#[test]
fn xss_escaping_neutralizes_malicious_payloads_across_svg_responsive_and_viewer() {
    let script_breakout = "</script><script>alert('xss')</script>";
    let img_onerror = "<img src=x onerror=alert(1)>";
    let attr_breakout = "\"><svg onload=alert(2)>";

    let mut doc = Document::new_blank();
    doc.summary.title = format!("Title {script_breakout}");
    doc.summary.author = img_onerror.to_string();
    doc.sections[0].paragraphs.clear();

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    doc.sections[0].paragraphs.push(Paragraph::styled_text(
        h1_ps,
        0,
        format!("Heading {script_breakout}"),
    ));

    let mut p = Paragraph::default();
    p.runs
        .push(Run::text(0, format!("Body {img_onerror} {attr_breakout}")));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "evil".to_string(),
            command: "javascript:alert('evil')".to_string(),
            instruction: String::new(),
            text: img_onerror.to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "evil2".to_string(),
            command: "data:text/html,<script>alert(3)</script>".to_string(),
            instruction: String::new(),
            text: "DataLink".to_string(),
        }),
    ));
    doc.sections[0].paragraphs.push(p);

    // Table with malicious header used in data-label attribute
    let mut tbl = Table::new_grid(1, 2, 1, HwpUnit::from_mm(100.0));
    tbl.rows[0].cells[0] = TableCell {
        is_header: true,
        ..TableCell::simple(0, 0, HwpUnit::from_mm(100.0), attr_breakout)
    };
    tbl.rows[1].cells[0] = TableCell::simple(0, 1, HwpUnit::from_mm(100.0), script_breakout);
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    // 1. Accessible SVG XSS check
    let svgs = render_document_accessible_svgs(&doc, &AccessibleSvgOptions::default());
    assert!(!svgs.is_empty());
    let svg = &svgs[0];
    assert!(!svg.contains("<script>alert('xss')</script>"));
    assert!(!svg.contains("<img src=x onerror=alert(1)>"));
    assert!(!svg.contains("<svg onload=alert(2)>"));
    assert!(svg.contains("&lt;/script&gt;&lt;script&gt;alert("));

    // 2. Responsive HTML XSS check
    let resp_html =
        render_document_to_responsive_html(&doc, &ResponsiveHtmlOptions::default()).expect("html");
    assert!(!resp_html.contains("<script>alert('xss')</script>"));
    assert!(!resp_html.contains("<img src=x onerror=alert(1)>"));
    assert!(!resp_html.contains("<svg onload=alert(2)>"));
    assert!(!resp_html.contains("javascript:alert('evil')"));
    assert!(!resp_html.contains("data:text/html,"));
    assert!(resp_html.contains("data-label=\"&quot;&gt;&lt;svg onload=alert(2)&gt;\""));

    // 3. Standalone Viewer Bundle XSS check (HTML + embedded JSON script breakout)
    let viewer_html = render_standalone_viewer_html(&doc, &StandaloneViewerOptions::default());
    assert!(
        !viewer_html.contains("<script>alert('xss')</script>"),
        "Raw script injection must never appear in standalone viewer"
    );
    assert!(!viewer_html.contains("<img src=x onerror=alert(1)>"));
    assert!(!viewer_html.contains("<svg onload=alert(2)>"));
    assert!(!viewer_html.contains("javascript:alert('evil')"));

    // Verify embedded JSON stays 100% valid and escapes `</script>` with `\u003c/script\u003e`
    let json_raw = extract_viewer_json(&viewer_html);
    assert!(
        !json_raw.contains("</script>"),
        "Embedded JSON must never contain literal </script>"
    );
    assert!(json_raw.contains("\\u003c/script\\u003e"));
    let parsed: serde_json::Value =
        serde_json::from_str(json_raw).expect("malicious payloads must still produce valid JSON");
    assert_eq!(parsed["title"], format!("Title {script_breakout}"));

    // Also test PaintDocument viewer path with malicious bookmarks & unsafe links
    let mut pdoc = PaintDocument::new(1, RenderProfile::Screen);
    let mut page = PaintPage::new(0, 793.7, 1122.52);
    page.links.push(LinkAnnotation::uri(
        RectPx {
            x: 10.0,
            y: 10.0,
            width: 50.0,
            height: 20.0,
        },
        "javascript:alert(9)",
    ));
    pdoc.add_page(page);
    pdoc.bookmarks
        .push(BookmarkNode::new(script_breakout, 0, 0.0));
    let phtml = render_paint_document_to_standalone_viewer_html(
        &pdoc,
        &StandaloneViewerOptions {
            title: Some(attr_breakout.to_string()),
            ..StandaloneViewerOptions::default()
        },
    );
    assert!(!phtml.contains("javascript:alert(9)"));
    assert!(!phtml.contains("<script>alert('xss')</script>"));
    assert!(!phtml.contains("<svg onload=alert(2)>"));
    let pjson = extract_viewer_json(&phtml);
    let pparsed: serde_json::Value =
        serde_json::from_str(pjson).expect("PaintDocument viewer JSON must be valid");
    assert_eq!(pparsed["toc"][0]["title"], script_breakout);
}

use super::*;
use crate::model::{
    BinDataItem, ChartKind, ChartObject, ChartSeries, Document, DocumentLossless, EquationObject,
    FieldControl, FieldKind, FootnoteObject, HeadingKind, InlineControl, ParaShape, Paragraph,
    ParagraphExt, PictureObject, RichInlineControl, RubyText, Run, Table, TableCell,
};
use crate::paint::{
    BookmarkNode, GradientStop, LayerNode, LinkAnnotation, LinkTarget, LogicalPos, PaintBrush,
    PaintColor, PaintCommand, PaintDocument, PaintPage, PaintPlane, RenderProfile, TextDecorations,
};
use crate::renderer::pagination::paginate_document;
use crate::units::{ColorRef, HwpUnit, RectPx};

fn make_tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        let pixels = [
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 0, 255, // yellow
        ];
        writer.write_image_data(&pixels).expect("png data");
    }
    out
}

#[test]
fn fixed_html_renders_paint_document_with_toc_text_overlay_svg_and_safe_links() {
    let mut doc = PaintDocument::new(42, RenderProfile::Screen);

    let mut page1 = PaintPage::new(0, 793.7, 1122.52);
    page1.tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 40.0,
                    y: 40.0,
                    width: 200.0,
                    height: 36.0,
                },
                brush: PaintBrush::LinearGradient {
                    x0: 40.0,
                    y0: 40.0,
                    x1: 240.0,
                    y1: 40.0,
                    stops: vec![
                        GradientStop::new(0.0, PaintColor::rgb(37, 99, 235)),
                        GradientStop::new(1.0, PaintColor::rgb(14, 165, 233)),
                    ],
                    spread: crate::paint::SpreadMode::Pad,
                },
            },
            PaintCommand::DrawText {
                x: 48.0,
                y: 64.0,
                text: "Hello Fixed HTML5".to_string(),
                font_family: "Noto Sans KR".to_string(),
                font_resource_id: None,
                font_size_px: 16.0,
                bold: true,
                italic: false,
                color: PaintColor::WHITE,
                width_px: 150.0,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            },
        ]),
    );
    page1.links.push(LinkAnnotation {
        rect: RectPx {
            x: 40.0,
            y: 40.0,
            width: 200.0,
            height: 36.0,
        },
        target: LinkTarget::Uri("https://example.org/spec".to_string()),
        title: Some("External Spec".to_string()),
    });
    page1.links.push(LinkAnnotation::internal(
        RectPx {
            x: 40.0,
            y: 90.0,
            width: 120.0,
            height: 20.0,
        },
        1,
        0.0,
        40.0,
    ));
    // Unsafe link must be stripped
    page1.links.push(LinkAnnotation::uri(
        RectPx {
            x: 40.0,
            y: 120.0,
            width: 80.0,
            height: 20.0,
        },
        "javascript:alert(1)",
    ));

    let page2 = PaintPage::new(1, 1122.52, 793.7); // Landscape page 2
    doc.add_page(page1);
    doc.add_page(page2);

    doc.text_sources.insert_run(
        LogicalPos::new(0, 0, 0),
        0,
        48.0,
        50.0,
        150.0,
        18.0,
        64.0,
        "Hello Fixed HTML5",
    );
    doc.bookmarks.push(
        BookmarkNode::new("Chapter 1", 0, 40.0).with_children(vec![BookmarkNode::new(
            "Section 1.1 (Landscape)",
            1,
            20.0,
        )]),
    );

    let opts = FixedHtmlOptions {
        title: Some("Fixed Demo <Test>".to_string()),
        ..FixedHtmlOptions::default()
    };
    let html_a = render_paint_document_to_fixed_html(&doc, &opts);
    let html_b = render_paint_document_to_fixed_html(&doc, &opts);
    assert_eq!(html_a, html_b, "Fixed HTML5 export must be deterministic");

    assert!(html_a.starts_with("<!DOCTYPE html>"));
    assert!(html_a.contains("@page { size: 210.00mm 297.00mm; margin: 0; }"));
    assert!(html_a.contains("<title>Fixed Demo &lt;Test&gt;</title>"));
    assert!(html_a.contains("class=\"hwp-toc-sidebar\""));
    assert!(html_a.contains("href=\"#page-1\""));
    assert!(html_a.contains("href=\"#page-2\""));
    assert!(html_a.contains("Section 1.1 (Landscape)"));
    assert!(html_a.contains("id=\"page-1\""));
    assert!(html_a.contains("id=\"page-2\""));
    assert!(html_a.contains("width:297.00mm;height:210.00mm;"));
    assert!(html_a.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""));
    assert!(!html_a.contains("<?xml version="));
    assert!(html_a.contains("class=\"hwp-text-layer\""));
    assert!(html_a.contains("data-source-id=\"0\""));
    assert!(html_a.contains("Hello Fixed HTML5"));
    assert!(html_a.contains("href=\"https://example.org/spec\""));
    assert!(!html_a.contains("javascript:alert(1)"));
}

#[test]
fn fixed_html_renders_from_layout_pages_and_document() {
    let doc = Document::sample_demo();
    let pages = paginate_document(&doc);
    assert!(!pages.is_empty());

    let html = render_layout_pages_to_fixed_html(&pages, &FixedHtmlOptions::default());
    assert!(html.contains("id=\"page-1\""));
    assert!(html.contains("class=\"hwp-svg-layer\""));
    assert!(html.contains("class=\"hwp-text-layer\""));
    assert!(html.contains("공공 문서 표준 보고서"));

    let doc_html = render_document_to_fixed_html(&doc, &FixedHtmlOptions::default());
    assert!(doc_html.contains("hwp2x Clean-Room 데모 문서"));
}

#[test]
fn semantic_html_renders_headings_tables_figures_ruby_footnotes_equations_charts_and_images() {
    let mut doc = Document::new_blank();
    doc.summary.title = "Semantic Report".to_string();
    doc.summary.author = "Cleanroom Author".to_string();
    doc.sections[0].paragraphs.clear();

    // Embed a real PNG into DocInfo.bin_data
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: make_tiny_png(),
    });

    // H1 heading
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..ParaShape::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "1. Introduction"));

    // Paragraph with safe hyperlink, unsafe hyperlink, and footnote
    let mut p = Paragraph::default();
    p.runs.push(Run::text(0, "Read "));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "ref".to_string(),
            command: "https://example.com/docs".to_string(),
            instruction: String::new(),
            text: "Docs".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "bad".to_string(),
            command: "javascript:evil()".to_string(),
            instruction: String::new(),
            text: "SafeLabel".to_string(),
        }),
    ));
    p.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("Footnote body text.")],
        })),
    ));
    doc.sections[0].paragraphs.push(p);

    // Table with thead + colspan + rowspan
    let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
    tbl.rows[0].cells = vec![TableCell {
        col: 0,
        row: 0,
        col_span: 2,
        row_span: 1,
        is_header: true,
        paragraphs: vec![Paragraph::from_text("Merged Header")],
        ..TableCell::simple(0, 0, HwpUnit::from_mm(120.0), "Merged Header")
    }];
    tbl.rows[1].cells[0].row_span = 2;
    tbl.rows[1].cells[0].paragraphs = vec![Paragraph::from_text("Left Span")];
    tbl.rows[1].cells[1].paragraphs = vec![Paragraph::from_text("Right Cell")];
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    // Standalone Picture figure
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Picture(PictureObject {
                bin_item_id: 1,
                width: HwpUnit::from_mm(20.0),
                height: HwpUnit::from_mm(20.0),
                treat_as_char: true,
                wrap_mode: crate::model::TextWrapMode::TopAndBottom,
                alt_text: "Sample PNG Figure".to_string(),
            }),
        )],
        ..Paragraph::default()
    });

    // Standalone Equation figure
    doc.sections[0]
        .paragraphs
        .push(Paragraph::with_equation(EquationObject::new("a over b")));

    // Standalone Chart figure
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Chart(Box::new(ChartObject {
                title: "Quarterly Sales".to_string(),
                kind: ChartKind::Column,
                categories: vec!["Q1".to_string(), "Q2".to_string()],
                series: vec![ChartSeries {
                    name: "2026".to_string(),
                    values: vec![10.0, 25.0],
                    color: Some(ColorRef::rgb(37, 99, 235)),
                }],
                width: HwpUnit::from_mm(100.0),
                height: HwpUnit::from_mm(60.0),
            })),
        )],
        ..Paragraph::default()
    });

    // Wrap in DocumentLossless to attach a Hancom Dutmal <ruby>/<rt> control on paragraph 1
    let mut lossless = DocumentLossless::from_document(doc);
    let mut pext = ParagraphExt::default();
    pext.rich_controls.push(RichInlineControl::Ruby(RubyText {
        main_text: "大韓民國".to_string(),
        ruby_text: "대한민국".to_string(),
        ..RubyText::default()
    }));
    lossless.paragraph_exts.insert((0, 1), pext);

    let opts = SemanticHtmlOptions {
        include_toc: true,
        ..SemanticHtmlOptions::default()
    };
    let html = render_document_lossless_to_semantic_html(&lossless, &opts).expect("semantic html");

    assert!(html.contains("<article class=\"hwp-semantic-doc\""));
    assert!(html.contains("<h1 id=\"heading-1\"") && html.contains(">1. Introduction</h1>"));
    assert!(html.contains("<nav class=\"hwp-toc\""));
    assert!(html.contains("<thead>"));
    assert!(html.contains("colspan=\"2\""));
    assert!(html.contains("rowspan=\"2\""));
    assert!(html.contains("<figure class=\"hwp-figure hwp-picture\">"));
    assert!(html.contains("src=\"data:image/png;base64,"));
    assert!(html.contains("<figcaption>Sample PNG Figure</figcaption>"));
    assert!(html.contains("<ruby>大韓民國<rp>(</rp><rt>대한민국</rt><rp>)</rp></ruby>"));
    assert!(html.contains("<aside id=\"fn-1\" class=\"hwp-footnote-item\" role=\"doc-footnote\">"));
    assert!(html.contains("Footnote body text."));
    assert!(html.contains("class=\"hwp-eq-svg\" role=\"math\""));
    assert!(html.contains("class=\"hwp-chart-svg\""));
    assert!(html.contains("<figcaption>Quarterly Sales</figcaption>"));
    assert!(html.contains("href=\"https://example.com/docs\""));
    assert!(!html.contains("javascript:evil()"));
    assert!(html.contains("SafeLabel"));
    assert!(html5_capabilities().is_self_consistent());
}

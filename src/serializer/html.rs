//! Semantic HTML5 & Fixed-Layout HTML5 Serializer.
//!
//! Produces clean, accessible HTML5 documents with:
//! - Semantic mode (`HtmlLayoutMode::Semantic`): headings (`<h1>..<h6>`), lists (`<ul>`/`<ol>`),
//!   styled paragraphs, `<table>` with `colspan`/`rowspan`/borders/fills/alignment, embedded base64
//!   images, inline SVG equations & charts, footnotes (`<sup><a href="#fn-...">` + `<section role="doc-endnotes">`),
//!   hyperlinks, `<ruby>`/`<rt>` dutmal, and ARIA accessibility attributes.
//! - Fixed-layout mode (`HtmlLayoutMode::FixedLayout`): `@page` CSS geometry + fixed-mm page frames
//!   matching `PageDef` width/height/margins, multi-column CSS (`column-count`/`column-gap`),
//!   headers/footers, and print-ready page breaks.

use crate::error::Result;
use crate::model::{
    Alignment, BorderEdge, BorderLineKind, CharShape, ChartKind, ChartObject, Document,
    DocumentLossless, EquationObject, FieldKind, HeadingKind, InlineControl, LineSpacingKind,
    ParaShape, Paragraph, ParagraphExt, RichInlineControl, Section, Table, UnderlineKind,
    VerticalAlign,
};
use crate::serializer::hwpx::xml_esc;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

/// HTML5 export layout strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HtmlLayoutMode {
    /// Clean responsive semantic HTML5 (`<article>`, `<h1>..<h6>`, `<table>`, `<figure>`, `<aside>`).
    #[default]
    Semantic,
    /// Fixed-layout print-faithful HTML5 (`@page` + exact mm page boxes, headers/footers, columns).
    FixedLayout,
}

/// Configuration options for HTML5 serialization.
#[derive(Debug, Clone)]
pub struct HtmlOptions {
    pub layout_mode: HtmlLayoutMode,
    pub embed_styles: bool,
    pub embed_images_base64: bool,
    pub include_metadata: bool,
    pub lang: String,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self {
            layout_mode: HtmlLayoutMode::Semantic,
            embed_styles: true,
            embed_images_base64: true,
            include_metadata: true,
            lang: "ko".to_string(),
        }
    }
}

/// Serialize a `Document` IR into semantic HTML5 using default options.
pub fn serialize_html(doc: &Document) -> Result<String> {
    serialize_html_with_options(doc, &HtmlOptions::default())
}

/// Serialize a `Document` IR into HTML5 (Semantic or Fixed-Layout) with explicit options.
pub fn serialize_html_with_options(doc: &Document, opts: &HtmlOptions) -> Result<String> {
    serialize_html_core(doc, None, opts)
}

/// Serialize a `DocumentLossless` envelope into HTML5 with explicit options.
pub fn serialize_html_lossless(lossless: &DocumentLossless, opts: &HtmlOptions) -> Result<String> {
    serialize_html_core(&lossless.document, Some(lossless), opts)
}

fn serialize_html_core(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    opts: &HtmlOptions,
) -> Result<String> {
    let mut out = String::with_capacity(8192);
    let title = if !doc.summary.title.is_empty() {
        doc.summary.title.as_str()
    } else {
        "Document"
    };

    out.push_str("<!DOCTYPE html>\n");
    out.push_str(&format!(
        "<html lang=\"{}\">\n<head>\n",
        xml_esc(&opts.lang)
    ));
    out.push_str("  <meta charset=\"UTF-8\">\n");
    out.push_str("  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    out.push_str(&format!("  <title>{}</title>\n", xml_esc(title)));
    if opts.include_metadata {
        if !doc.summary.author.is_empty() {
            out.push_str(&format!(
                "  <meta name=\"author\" content=\"{}\">\n",
                xml_esc(&doc.summary.author)
            ));
        }
        if !doc.summary.subject.is_empty() {
            out.push_str(&format!(
                "  <meta name=\"description\" content=\"{}\">\n",
                xml_esc(&doc.summary.subject)
            ));
        }
        if !doc.summary.keywords.is_empty() {
            out.push_str(&format!(
                "  <meta name=\"keywords\" content=\"{}\">\n",
                xml_esc(&doc.summary.keywords)
            ));
        }
    }
    if opts.embed_styles {
        out.push_str("  <style>\n");
        out.push_str(BASE_CSS);
        if opts.layout_mode == HtmlLayoutMode::FixedLayout {
            out.push_str(FIXED_LAYOUT_CSS);
        }
        out.push_str("  </style>\n");
    }
    out.push_str("</head>\n<body>\n");

    let mut footnotes: Vec<(u16, bool, String)> = Vec::new();
    let wrapper_class = match opts.layout_mode {
        HtmlLayoutMode::Semantic => "hwp-doc hwp-semantic",
        HtmlLayoutMode::FixedLayout => "hwp-doc hwp-fixed",
    };
    out.push_str(&format!("<main class=\"{wrapper_class}\" role=\"main\">\n"));

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        render_html_section(&mut out, doc, lossless, sec, sec_idx, opts, &mut footnotes);
    }

    if !footnotes.is_empty() {
        out.push_str("  <section class=\"hwp-footnotes\" role=\"doc-endnotes\" aria-label=\"Footnotes\">\n    <hr>\n    <ol>\n");
        for (num, is_endnote, body_html) in &footnotes {
            let prefix = if *is_endnote { "en" } else { "fn" };
            out.push_str(&format!(
                "      <li id=\"{prefix}-{num}\" role=\"doc-endnote\">{body_html} <a href=\"#ref-{prefix}-{num}\" class=\"hwp-fn-back\" aria-label=\"Back to reference\">&#8617;</a></li>\n"
            ));
        }
        out.push_str("    </ol>\n  </section>\n");
    }

    out.push_str("</main>\n</body>\n</html>\n");
    Ok(out)
}

fn render_html_section(
    out: &mut String,
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    sec: &Section,
    sec_idx: usize,
    opts: &HtmlOptions,
    footnotes: &mut Vec<(u16, bool, String)>,
) {
    let pd = &sec.page_def;
    let sec_style = if opts.layout_mode == HtmlLayoutMode::FixedLayout {
        let w_mm = pd.effective_width().to_mm();
        let h_mm = pd.effective_height().to_mm();
        let mt = pd.margins.top.to_mm();
        let mr = pd.margins.right.to_mm();
        let mb = pd.margins.bottom.to_mm();
        let ml = pd.margins.left.to_mm();
        let col_css = if sec.column_def.count > 1 {
            format!(
                "column-count:{};column-gap:{:.2}mm;",
                sec.column_def.count,
                sec.column_def.gap.to_mm()
            )
        } else {
            String::new()
        };
        format!(
            " style=\"width:{w_mm:.2}mm;min-height:{h_mm:.2}mm;padding:{mt:.2}mm {mr:.2}mm {mb:.2}mm {ml:.2}mm;{col_css}\""
        )
    } else {
        String::new()
    };

    out.push_str(&format!(
        "  <article class=\"hwp-section\" data-section=\"{sec_idx}\"{sec_style}>\n"
    ));

    if !sec.headers.is_empty() {
        out.push_str("    <header class=\"hwp-page-header\" role=\"banner\">\n");
        for h in &sec.headers {
            for p in &h.paragraphs {
                render_html_para(out, doc, p, None, opts, footnotes, 6);
            }
        }
        out.push_str("    </header>\n");
    }

    let mut active_list: Option<&'static str> = None;
    for (p_idx, p) in sec.paragraphs.iter().enumerate() {
        let ps = doc.doc_info.para_shape(p.para_shape_id);
        let pext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, p_idx)));
        let needed_list = match ps.heading_kind {
            HeadingKind::Number => Some("ol"),
            HeadingKind::Bullet => Some("ul"),
            _ => None,
        };
        if active_list != needed_list {
            if let Some(tag) = active_list {
                out.push_str(&format!("    </{tag}>\n"));
            }
            if let Some(tag) = needed_list {
                out.push_str(&format!("    <{tag} class=\"hwp-list\">\n"));
            }
            active_list = needed_list;
        }
        if needed_list.is_some() {
            out.push_str("      <li>");
            render_html_para_inner(out, doc, p, pext, opts, footnotes);
            out.push_str("</li>\n");
        } else {
            render_html_para(out, doc, p, pext, opts, footnotes, 4);
        }
    }
    if let Some(tag) = active_list {
        out.push_str(&format!("    </{tag}>\n"));
    }

    if !sec.footers.is_empty() {
        out.push_str("    <footer class=\"hwp-page-footer\" role=\"contentinfo\">\n");
        for f in &sec.footers {
            for p in &f.paragraphs {
                render_html_para(out, doc, p, None, opts, footnotes, 6);
            }
        }
        out.push_str("    </footer>\n");
    }

    out.push_str("  </article>\n");
}

fn render_html_para(
    out: &mut String,
    doc: &Document,
    p: &Paragraph,
    pext: Option<&ParagraphExt>,
    opts: &HtmlOptions,
    footnotes: &mut Vec<(u16, bool, String)>,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    if p.page_break {
        out.push_str(&format!("{pad}<div class=\"hwp-page-break\"></div>\n"));
    }

    // If paragraph consists solely of a single block Table, emit table directly without invalid <p><table> nesting
    if p.runs.len() == 1
        && p.runs[0].text.is_empty()
        && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
    {
        render_html_table(out, doc, tbl, opts, footnotes, indent);
        return;
    }

    let ps = doc.doc_info.para_shape(p.para_shape_id);
    let tag = heading_tag_for_para(doc, p, &ps);
    let style = para_css_style(&ps);
    let style_attr = if style.is_empty() {
        String::new()
    } else {
        format!(" style=\"{style}\"")
    };

    out.push_str(&format!("{pad}<{tag}{style_attr}>"));
    render_html_para_inner(out, doc, p, pext, opts, footnotes);
    out.push_str(&format!("</{tag}>\n"));
}

fn heading_tag_for_para(doc: &Document, p: &Paragraph, ps: &ParaShape) -> &'static str {
    if ps.heading_kind == HeadingKind::Outline {
        return match ps.heading_level {
            0 => "h1",
            1 => "h2",
            2 => "h3",
            3 => "h4",
            4 => "h5",
            _ => "h6",
        };
    }
    if let Some(st) = doc.doc_info.styles.iter().find(|s| s.id == p.style_id) {
        let lower = st.english_name.to_ascii_lowercase();
        if lower.contains("heading 1") || st.name.contains("개요 1") {
            return "h1";
        }
        if lower.contains("heading 2") || st.name.contains("개요 2") {
            return "h2";
        }
        if lower.contains("heading 3") || st.name.contains("개요 3") {
            return "h3";
        }
    }
    "p"
}

fn render_html_para_inner(
    out: &mut String,
    doc: &Document,
    p: &Paragraph,
    pext: Option<&ParagraphExt>,
    opts: &HtmlOptions,
    footnotes: &mut Vec<(u16, bool, String)>,
) {
    let mut emitted_any = false;
    for run in &p.runs {
        let cs = doc.doc_info.char_shape(run.char_shape_id);
        if !run.text.is_empty() {
            emitted_any = true;
            render_styled_text_span(out, doc, &cs, &run.text);
        }
        if let Some(ctrl) = &run.control {
            emitted_any = true;
            match ctrl {
                InlineControl::Table(tbl) => {
                    render_html_table(out, doc, tbl, opts, footnotes, 0);
                }
                InlineControl::Equation(eq) => {
                    out.push_str(&render_equation_svg(eq));
                }
                InlineControl::Picture(pic) => {
                    render_html_picture(
                        out,
                        doc,
                        pic.bin_item_id,
                        pic.width.to_mm(),
                        pic.height.to_mm(),
                        &pic.alt_text,
                        opts,
                    );
                }
                InlineControl::Emf(emf) => {
                    render_html_picture(
                        out,
                        doc,
                        emf.bin_item_id,
                        emf.width.to_mm(),
                        emf.height.to_mm(),
                        "Embedded Graphic",
                        opts,
                    );
                }
                InlineControl::Chart(ch) => {
                    out.push_str(&render_chart_svg(ch));
                }
                InlineControl::TextBox(tb) => {
                    out.push_str("<aside class=\"hwp-textbox\">");
                    for cp in &tb.paragraphs {
                        render_html_para(out, doc, cp, None, opts, footnotes, 0);
                    }
                    out.push_str("</aside>");
                }
                InlineControl::Shape(sh) => {
                    out.push_str(&format!(
                        "<span class=\"hwp-shape\" style=\"display:inline-block;width:{:.2}mm;height:{:.2}mm;border:{:.2}mm solid {};\">",
                        sh.width.to_mm(),
                        sh.height.to_mm(),
                        sh.stroke_width.to_mm().max(0.2),
                        sh.stroke_color.to_css_hex()
                    ));
                    for cp in &sh.paragraphs {
                        render_html_para_inner(out, doc, cp, None, opts, footnotes);
                    }
                    out.push_str("</span>");
                }
                InlineControl::Field(f) => {
                    let display = if !f.text.is_empty() {
                        &f.text
                    } else {
                        &f.instruction
                    };
                    if f.kind == FieldKind::Hyperlink {
                        let href = f.command.split(';').next().unwrap_or(&f.command);
                        out.push_str(&format!(
                            "<a href=\"{}\">{}</a>",
                            xml_esc(href),
                            xml_esc(display)
                        ));
                    } else if f.kind == FieldKind::Bookmark {
                        out.push_str(&format!(
                            "<a id=\"{}\">{}</a>",
                            xml_esc(&f.name),
                            xml_esc(display)
                        ));
                    } else {
                        out.push_str(&format!(
                            "<span class=\"hwp-field\" data-field=\"{}\">{}</span>",
                            xml_esc(&f.name),
                            xml_esc(display)
                        ));
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    let prefix = if fn_obj.is_endnote { "en" } else { "fn" };
                    let num = fn_obj.number.max((footnotes.len() + 1) as u16);
                    let mut fn_html = String::new();
                    for cp in &fn_obj.paragraphs {
                        render_html_para_inner(&mut fn_html, doc, cp, None, opts, &mut Vec::new());
                    }
                    footnotes.push((num, fn_obj.is_endnote, fn_html));
                    out.push_str(&format!(
                        "<sup><a id=\"ref-{prefix}-{num}\" href=\"#{prefix}-{num}\" role=\"doc-noteref\">[{num}]</a></sup>"
                    ));
                }
                InlineControl::Tab => out.push_str("<span class=\"hwp-tab\">&emsp;</span>"),
                InlineControl::LineBreak => out.push_str("<br>"),
                InlineControl::PageBreak | InlineControl::ColumnBreak => {}
            }
        }
    }

    if let Some(ext) = pext {
        for rc in &ext.rich_controls {
            match rc {
                RichInlineControl::Ruby(r) => {
                    emitted_any = true;
                    out.push_str(&format!(
                        "<ruby>{}<rp>(</rp><rt>{}</rt><rp>)</rp></ruby>",
                        xml_esc(&r.main_text),
                        xml_esc(&r.ruby_text)
                    ));
                }
                RichInlineControl::Hyperlink(hl) => {
                    emitted_any = true;
                    out.push_str(&format!(
                        "<a href=\"{}\">{}</a>",
                        xml_esc(&hl.url),
                        xml_esc(&hl.text)
                    ));
                }
                RichInlineControl::Bookmark(bm) => {
                    emitted_any = true;
                    out.push_str(&format!("<a id=\"{}\"></a>", xml_esc(&bm.name)));
                }
                _ => {}
            }
        }
    }

    if !emitted_any {
        out.push_str("&nbsp;");
    }
}

fn render_styled_text_span(out: &mut String, doc: &Document, cs: &CharShape, text: &str) {
    let mut styles = Vec::new();
    let pt = cs.base_size.to_pt();
    if (pt - 10.0).abs() > 0.05 {
        styles.push(format!("font-size:{pt:.1}pt"));
    }
    if cs.text_color != crate::units::ColorRef::BLACK {
        styles.push(format!("color:{}", cs.text_color.to_css_hex()));
    }
    if let Some(bg) = cs.shade_color {
        styles.push(format!("background-color:{}", bg.to_css_hex()));
    }
    if cs.font_ids[0] != 0 {
        styles.push(format!(
            "font-family:{}",
            doc.doc_info.font_css(cs.font_ids[0])
        ));
    }
    let mut decos = Vec::new();
    if cs.underline != UnderlineKind::None {
        decos.push("underline");
    }
    if cs.strikeout {
        decos.push("line-through");
    }
    if !decos.is_empty() {
        styles.push(format!("text-decoration:{}", decos.join(" ")));
    }

    let mut content = xml_esc(text);
    if cs.bold {
        content = format!("<strong>{content}</strong>");
    }
    if cs.italic {
        content = format!("<em>{content}</em>");
    }
    if cs.superscript {
        content = format!("<sup>{content}</sup>");
    }
    if cs.subscript {
        content = format!("<sub>{content}</sub>");
    }

    if styles.is_empty() {
        out.push_str(&content);
    } else {
        out.push_str(&format!(
            "<span style=\"{}\">{content}</span>",
            styles.join(";")
        ));
    }
}

fn render_html_table(
    out: &mut String,
    doc: &Document,
    tbl: &Table,
    opts: &HtmlOptions,
    footnotes: &mut Vec<(u16, bool, String)>,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    out.push_str(&format!(
        "{pad}<table class=\"hwp-table\" role=\"table\" style=\"width:{:.2}mm;border-collapse:collapse;\">\n",
        tbl.width.to_mm().max(10.0)
    ));
    for row in &tbl.rows {
        out.push_str(&format!("{pad}  <tr>\n"));
        for cell in &row.cells {
            let tag = if cell.is_header { "th" } else { "td" };
            let bf = doc.doc_info.border_fill(cell.border_fill_id);
            let mut css = Vec::new();
            if cell.width.raw() > 0 {
                css.push(format!("width:{:.2}mm", cell.width.to_mm()));
            }
            let va = match cell.vertical_align {
                VerticalAlign::Top => "top",
                VerticalAlign::Center => "middle",
                VerticalAlign::Bottom => "bottom",
            };
            css.push(format!("vertical-align:{va}"));
            css.push(format!(
                "padding:{:.2}mm {:.2}mm {:.2}mm {:.2}mm",
                cell.margin.top.to_mm(),
                cell.margin.right.to_mm(),
                cell.margin.bottom.to_mm(),
                cell.margin.left.to_mm()
            ));
            for (side, edge) in [
                ("border-left", &bf.left),
                ("border-right", &bf.right),
                ("border-top", &bf.top),
                ("border-bottom", &bf.bottom),
            ] {
                if let Some(bcss) = border_edge_css(edge) {
                    css.push(format!("{side}:{bcss}"));
                }
            }
            if let Some(bg) = bf.background_color {
                css.push(format!("background-color:{}", bg.to_css_hex()));
            }
            let mut attrs = String::new();
            if cell.col_span > 1 {
                attrs.push_str(&format!(" colspan=\"{}\"", cell.col_span));
            }
            if cell.row_span > 1 {
                attrs.push_str(&format!(" rowspan=\"{}\"", cell.row_span));
            }
            if let Some(formula) = &cell.formula {
                attrs.push_str(&format!(" data-formula=\"{}\"", xml_esc(formula)));
            }
            out.push_str(&format!(
                "{pad}    <{tag}{attrs} style=\"{}\">",
                css.join(";")
            ));
            for cp in &cell.paragraphs {
                render_html_para(out, doc, cp, None, opts, footnotes, 0);
            }
            out.push_str(&format!("</{tag}>\n"));
        }
        out.push_str(&format!("{pad}  </tr>\n"));
    }
    out.push_str(&format!("{pad}</table>\n"));
}

fn render_html_picture(
    out: &mut String,
    doc: &Document,
    bin_id: u16,
    w_mm: f64,
    h_mm: f64,
    alt: &str,
    opts: &HtmlOptions,
) {
    let item = doc.doc_info.bin_data.iter().find(|b| b.id == bin_id);
    let src = if let Some(b) = item {
        if opts.embed_images_base64 && !b.data.is_empty() {
            let mime = match b.ext.to_ascii_lowercase().as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "bmp" => "image/bmp",
                "svg" => "image/svg+xml",
                _ => "application/octet-stream",
            };
            format!("data:{mime};base64,{}", BASE64.encode(&b.data))
        } else {
            format!("BinData/{}", b.name)
        }
    } else {
        format!("BinData/BIN{bin_id:04X}.png")
    };
    let style = if w_mm > 0.0 && h_mm > 0.0 {
        format!(" style=\"width:{w_mm:.2}mm;height:{h_mm:.2}mm;\"")
    } else {
        String::new()
    };
    out.push_str(&format!(
        "<img class=\"hwp-image\" src=\"{}\" alt=\"{}\"{style}>",
        xml_esc(&src),
        xml_esc(alt)
    ));
}

fn render_equation_svg(eq: &EquationObject) -> String {
    let font_px = (eq.base_size.to_pt() * 1.333).clamp(11.0, 48.0);
    let est_w = (eq.script.chars().count().max(4) as f64 * font_px * 0.62 + 16.0).max(60.0);
    let est_h = font_px * 1.8;
    format!(
        "<svg class=\"hwp-equation\" xmlns=\"http://www.w3.org/2000/svg\" width=\"{est_w:.1}\" height=\"{est_h:.1}\" viewBox=\"0 0 {est_w:.1} {est_h:.1}\" role=\"img\" aria-label=\"Equation: {}\">\
         <text x=\"8\" y=\"{:.1}\" font-family=\"'Cambria Math','STIX Two Math',serif\" font-style=\"italic\" font-size=\"{font_px:.1}\" fill=\"{}\">{}</text></svg>",
        xml_esc(&eq.script),
        est_h * 0.72,
        eq.color.to_css_hex(),
        xml_esc(&eq.script)
    )
}

fn render_chart_svg(ch: &ChartObject) -> String {
    let w = 420.0f64;
    let h = 220.0f64;
    let max_val = ch
        .series
        .iter()
        .flat_map(|s| s.values.iter().copied())
        .fold(1.0f64, f64::max);
    let palette = ["#2563eb", "#16a34a", "#ea580c", "#9333ea", "#0891b2"];
    let mut svg = format!(
        "<figure class=\"hwp-chart\"><svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" role=\"img\" aria-label=\"{}\">",
        xml_esc(&ch.title)
    );
    svg.push_str(
        "<rect x=\"0\" y=\"0\" width=\"420\" height=\"220\" fill=\"#fafafa\" stroke=\"#e5e7eb\"/>",
    );
    if !ch.title.is_empty() {
        svg.push_str(&format!(
            "<text x=\"210\" y=\"22\" text-anchor=\"middle\" font-size=\"13\" font-weight=\"bold\" fill=\"#111827\">{}</text>",
            xml_esc(&ch.title)
        ));
    }
    let plot_x = 40.0;
    let plot_y = 36.0;
    let plot_w = 360.0;
    let plot_h = 150.0;
    match ch.kind {
        ChartKind::Line => {
            for (si, ser) in ch.series.iter().enumerate() {
                let col = ser
                    .color
                    .map(|c| c.to_css_hex())
                    .unwrap_or_else(|| palette[si % palette.len()].to_string());
                let n = ser.values.len().max(1);
                let pts: Vec<String> = ser
                    .values
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let x = plot_x + (i as f64 / (n.saturating_sub(1).max(1)) as f64) * plot_w;
                        let y = plot_y + plot_h - (v / max_val).clamp(0.0, 1.0) * plot_h;
                        format!("{x:.1},{y:.1}")
                    })
                    .collect();
                svg.push_str(&format!(
                    "<polyline fill=\"none\" stroke=\"{col}\" stroke-width=\"2\" points=\"{}\"/>",
                    pts.join(" ")
                ));
            }
        }
        _ => {
            let n_cats = ch
                .categories
                .len()
                .max(ch.series.iter().map(|s| s.values.len()).max().unwrap_or(1))
                .max(1);
            let n_ser = ch.series.len().max(1);
            let group_w = plot_w / n_cats as f64;
            let bar_w = (group_w * 0.75) / n_ser as f64;
            for (si, ser) in ch.series.iter().enumerate() {
                let col = ser
                    .color
                    .map(|c| c.to_css_hex())
                    .unwrap_or_else(|| palette[si % palette.len()].to_string());
                for (ci, &v) in ser.values.iter().enumerate() {
                    let bh = (v / max_val).clamp(0.0, 1.0) * plot_h;
                    let bx = plot_x + ci as f64 * group_w + group_w * 0.125 + si as f64 * bar_w;
                    let by = plot_y + plot_h - bh;
                    svg.push_str(&format!(
                        "<rect x=\"{bx:.1}\" y=\"{by:.1}\" width=\"{:.1}\" height=\"{bh:.1}\" fill=\"{col}\"/>",
                        (bar_w - 2.0).max(2.0)
                    ));
                }
            }
        }
    }
    svg.push_str("</svg></figure>");
    svg
}

fn border_edge_css(edge: &BorderEdge) -> Option<String> {
    let style = match edge.kind {
        BorderLineKind::None => return None,
        BorderLineKind::Dash | BorderLineKind::LongDash => "dashed",
        BorderLineKind::Dot | BorderLineKind::CircleDot => "dotted",
        BorderLineKind::DoubleSlim
        | BorderLineKind::SlimThick
        | BorderLineKind::ThickSlim
        | BorderLineKind::SlimThickSlim => "double",
        _ => "solid",
    };
    let w_pt = edge.width.to_pt().max(0.5);
    Some(format!("{w_pt:.2}pt {style} {}", edge.color.to_css_hex()))
}

fn para_css_style(ps: &ParaShape) -> String {
    let mut parts = Vec::new();
    let align = match ps.alignment {
        Alignment::Left => "left",
        Alignment::Right => "right",
        Alignment::Center => "center",
        Alignment::Justify | Alignment::Distribute | Alignment::DistributeSpace => "justify",
    };
    parts.push(format!("text-align:{align}"));
    if ps.margin_left.raw() != 0 {
        parts.push(format!("margin-left:{:.2}pt", ps.margin_left.to_pt()));
    }
    if ps.margin_right.raw() != 0 {
        parts.push(format!("margin-right:{:.2}pt", ps.margin_right.to_pt()));
    }
    if ps.indent.raw() != 0 {
        parts.push(format!("text-indent:{:.2}pt", ps.indent.to_pt()));
    }
    if ps.space_before.raw() != 0 {
        parts.push(format!("margin-top:{:.2}pt", ps.space_before.to_pt()));
    }
    if ps.space_after.raw() != 0 {
        parts.push(format!("margin-bottom:{:.2}pt", ps.space_after.to_pt()));
    }
    match ps.line_spacing_kind {
        LineSpacingKind::Percent if ps.line_spacing_value > 0 => {
            parts.push(format!(
                "line-height:{:.2}",
                f64::from(ps.line_spacing_value) / 100.0
            ));
        }
        LineSpacingKind::Fixed if ps.line_spacing_value > 0 => {
            parts.push(format!(
                "line-height:{:.2}pt",
                f64::from(ps.line_spacing_value) / 100.0
            ));
        }
        _ => {}
    }
    parts.join(";")
}

const BASE_CSS: &str = r#"    body { font-family: 'Noto Sans KR', 'Malgun Gothic', sans-serif; color: #111827; margin: 0; padding: 24px; background: #f8fafc; }
    .hwp-doc { max-width: 860px; margin: 0 auto; background: #ffffff; padding: 40px 48px; box-shadow: 0 1px 4px rgba(0,0,0,0.08); }
    p, h1, h2, h3, h4, h5, h6 { margin: 0 0 0.5em 0; }
    .hwp-table { margin: 0.75em 0; }
    .hwp-textbox { border: 1px solid #cbd5e1; padding: 8px 12px; margin: 8px 0; border-radius: 4px; background: #f8fafc; }
    .hwp-page-header, .hwp-page-footer { font-size: 9pt; color: #64748b; }
    .hwp-page-header { border-bottom: 1px solid #e2e8f0; margin-bottom: 12px; padding-bottom: 4px; }
    .hwp-page-footer { border-top: 1px solid #e2e8f0; margin-top: 16px; padding-top: 4px; }
    .hwp-footnotes { font-size: 9pt; margin-top: 24px; }
    .hwp-equation { vertical-align: middle; }
    .hwp-page-break { page-break-before: always; break-before: page; }
"#;

const FIXED_LAYOUT_CSS: &str = r#"    .hwp-fixed { max-width: none; background: transparent; box-shadow: none; padding: 0; }
    .hwp-fixed .hwp-section { box-sizing: border-box; background: #ffffff; margin: 16px auto; box-shadow: 0 2px 8px rgba(0,0,0,0.12); page-break-after: always; }
    @media print { body { background: #ffffff; padding: 0; } .hwp-fixed .hwp-section { margin: 0; box-shadow: none; } }
"#;

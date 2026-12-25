//! Responsive mobile-friendly semantic HTML5 renderer with CSS Paged Media support.
//!
//! Features:
//! - CSS Paged Media (`@page :left/:right/:first`, `position: running(header/footer)`,
//!   `@bottom-center { content: counter(page) " / " counter(pages); }`, `@footnote`)
//! - CSS Grid / Subgrid responsive tables with `data-label="..."` mobile reflow attributes
//! - Automatic `prefers-color-scheme: dark` theming and accessible skip links
//! - Semantic `<article>`, `<section>`, `<h1>..<h6>`, `<ol>`/`<ul>`, `<figure>`/`<figcaption>`,
//!   `<ruby>`/`<rt>` (Hancom Dutmal), inline SVG equations & charts, base64 images
//! - Strict XSS escaping and URI protocol allowlisting

use crate::error::Result;
use crate::model::{
    Alignment, ApplyPageTarget, BorderEdge, BorderLineKind, CharShape, ChartKind, ChartObject,
    Document, DocumentLossless, EquationObject, FieldKind, HeadingKind, InlineControl,
    LineSpacingKind, ParaShape, Paragraph, ParagraphExt, RichInlineControl, Section, ShapeKind,
    ShapeObject, Table, TableRow, UnderlineKind, VerticalAlign,
};
use crate::paint::{PaintOp, is_safe_uri_str};
use crate::renderer::equation::layout_equation;
use crate::renderer::fast_fmt::{write_f2, write_hex_color};
use crate::renderer::font_metrics;
use crate::renderer::html_export::pro::paged_css::{PagedMediaOptions, build_document_paged_css};
use crate::serializer::hwpx::xml_esc;
use crate::units::ColorRef;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use std::fmt::Write as _;

/// Configuration options for responsive semantic HTML5 + CSS Paged Media export.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponsiveHtmlOptions {
    pub lang: String,
    pub title: Option<String>,
    pub embed_styles: bool,
    pub embed_images_base64: bool,
    pub include_metadata: bool,
    pub include_toc: bool,
    pub include_skip_link: bool,
    pub render_equations_svg: bool,
    pub render_charts_svg: bool,
    pub paged_media: PagedMediaOptions,
}

impl Default for ResponsiveHtmlOptions {
    fn default() -> Self {
        Self {
            lang: "ko".to_string(),
            title: None,
            embed_styles: true,
            embed_images_base64: true,
            include_metadata: true,
            include_toc: true,
            include_skip_link: true,
            render_equations_svg: true,
            render_charts_svg: true,
            paged_media: PagedMediaOptions::default(),
        }
    }
}

/// Render a [`Document`] into responsive, mobile-friendly semantic HTML5 with CSS Paged Media.
pub fn render_document_to_responsive_html(
    doc: &Document,
    options: &ResponsiveHtmlOptions,
) -> Result<String> {
    render_responsive_core(doc, None, options)
}

/// Render a [`DocumentLossless`] (including Hancom Dutmal `<ruby>`/`<rt>` controls) into
/// responsive, mobile-friendly semantic HTML5 with CSS Paged Media.
pub fn render_document_lossless_to_responsive_html(
    lossless: &DocumentLossless,
    options: &ResponsiveHtmlOptions,
) -> Result<String> {
    render_responsive_core(&lossless.document, Some(lossless), options)
}

struct FootnoteEntry {
    num: u16,
    is_endnote: bool,
    body_html: String,
}

struct HeadingTocItem {
    id: String,
    level: u8,
    text: String,
}

fn render_responsive_core(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    options: &ResponsiveHtmlOptions,
) -> Result<String> {
    let title = options
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.title.is_empty()).then_some(doc.summary.title.as_str()))
        .unwrap_or("Document");

    let mut footnotes: Vec<FootnoteEntry> = Vec::new();
    let mut toc_items: Vec<HeadingTocItem> = Vec::new();
    let mut body_html = String::with_capacity(8192);

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        render_responsive_section(
            &mut body_html,
            doc,
            lossless,
            sec,
            sec_idx,
            options,
            &mut footnotes,
            &mut toc_items,
        );
    }

    let mut out = String::with_capacity(4096 + body_html.len());
    out.push_str("<!DOCTYPE html>\n<html lang=\"");
    out.push_str(&xml_esc(&options.lang));
    out.push_str("\">\n<head>\n  <meta charset=\"UTF-8\">\n");
    out.push_str("  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n");
    out.push_str("  <meta name=\"color-scheme\" content=\"light dark\">\n");
    out.push_str("  <title>");
    out.push_str(&xml_esc(title));
    out.push_str("</title>\n");

    if options.include_metadata {
        if !doc.summary.author.is_empty() {
            out.push_str("  <meta name=\"author\" content=\"");
            out.push_str(&xml_esc(&doc.summary.author));
            out.push_str("\">\n");
        }
        if !doc.summary.subject.is_empty() {
            out.push_str("  <meta name=\"description\" content=\"");
            out.push_str(&xml_esc(&doc.summary.subject));
            out.push_str("\">\n");
        }
        if !doc.summary.keywords.is_empty() {
            out.push_str("  <meta name=\"keywords\" content=\"");
            out.push_str(&xml_esc(&doc.summary.keywords));
            out.push_str("\">\n");
        }
    }

    if options.embed_styles {
        let paged_css = build_document_paged_css(doc, &options.paged_media);
        out.push_str("  <style>\n");
        out.push_str(&paged_css);
        out.push_str("  </style>\n");
    }

    out.push_str("</head>\n<body>\n");
    if options.include_skip_link {
        out.push_str("<a class=\"hwp-skip-link\" href=\"#hwp-main-content\">Skip to content</a>\n");
    }

    out.push_str("<main id=\"hwp-main-content\">\n");
    out.push_str("<article class=\"hwp-responsive-doc\" role=\"document\">\n");

    if options.include_toc && !toc_items.is_empty() {
        out.push_str("  <nav class=\"hwp-toc\" aria-label=\"Table of Contents\">\n    <h2>Contents</h2>\n    <ol>\n");
        for item in &toc_items {
            let _ = writeln!(
                out,
                "      <li class=\"hwp-toc-l{}\"><a href=\"#{}\">{}</a></li>",
                item.level,
                xml_esc(&item.id),
                xml_esc(&item.text)
            );
        }
        out.push_str("    </ol>\n  </nav>\n");
    }

    out.push_str(&body_html);

    if !footnotes.is_empty() {
        out.push_str(
            "  <section class=\"hwp-footnotes\" role=\"doc-endnotes\" aria-label=\"Footnotes\">\n",
        );
        for entry in &footnotes {
            let prefix = if entry.is_endnote { "en" } else { "fn" };
            let role = if entry.is_endnote {
                "doc-endnote"
            } else {
                "doc-footnote"
            };
            let _ = writeln!(
                out,
                "    <aside id=\"{prefix}-{}\" class=\"hwp-footnote-item\" role=\"{role}\"><span class=\"hwp-fn-num\">{}.</span> {} <a href=\"#ref-{prefix}-{}\" class=\"hwp-fn-back\" aria-label=\"Back to reference\">&#8617;</a></aside>",
                entry.num, entry.num, entry.body_html, entry.num
            );
        }
        out.push_str("  </section>\n");
    }

    out.push_str("</article>\n</main>\n</body>\n</html>\n");
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn render_responsive_section(
    out: &mut String,
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    sec: &Section,
    sec_idx: usize,
    options: &ResponsiveHtmlOptions,
    footnotes: &mut Vec<FootnoteEntry>,
    toc_items: &mut Vec<HeadingTocItem>,
) {
    let _ = writeln!(
        out,
        "  <section class=\"hwp-section hwp-section-{sec_idx}\" data-section=\"{sec_idx}\">"
    );

    // Emit CSS Paged Media running header elements honoring ApplyPageTarget (Both/Even/Odd).
    for h in &sec.headers {
        let running_class = match h.target {
            ApplyPageTarget::Both => "hwp-header hwp-running-header",
            ApplyPageTarget::Even => "hwp-header hwp-running-header-left",
            ApplyPageTarget::Odd => "hwp-header hwp-running-header-right",
        };
        let _ = writeln!(out, "    <header class=\"{running_class}\">");
        for p in &h.paragraphs {
            render_responsive_paragraph(out, doc, p, None, options, footnotes, toc_items, 6);
        }
        out.push_str("    </header>\n");
    }

    let mut active_list: Option<&'static str> = None;
    for (p_idx, para) in sec.paragraphs.iter().enumerate() {
        let ps = doc.doc_info.para_shape(para.para_shape_id);
        let pext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, p_idx)));
        let list_tag = match ps.heading_kind {
            HeadingKind::Number => Some("ol"),
            HeadingKind::Bullet => Some("ul"),
            _ => None,
        };
        if active_list != list_tag {
            if let Some(prev) = active_list {
                let _ = writeln!(out, "    </{prev}>");
            }
            if let Some(next) = list_tag {
                let _ = writeln!(out, "    <{next} class=\"hwp-list\">");
            }
            active_list = list_tag;
        }

        if list_tag.is_some() {
            out.push_str("      <li>");
            render_paragraph_inline(out, doc, para, pext, options, footnotes);
            out.push_str("</li>\n");
        } else {
            render_responsive_paragraph(out, doc, para, pext, options, footnotes, toc_items, 4);
        }
    }
    if let Some(prev) = active_list {
        let _ = writeln!(out, "    </{prev}>");
    }

    for f in &sec.footers {
        out.push_str("    <footer class=\"hwp-footer hwp-running-footer\">\n");
        for p in &f.paragraphs {
            render_responsive_paragraph(out, doc, p, None, options, footnotes, toc_items, 6);
        }
        out.push_str("    </footer>\n");
    }

    out.push_str("  </section>\n");
}

#[allow(clippy::too_many_arguments)]
fn render_responsive_paragraph(
    out: &mut String,
    doc: &Document,
    para: &Paragraph,
    pext: Option<&ParagraphExt>,
    options: &ResponsiveHtmlOptions,
    footnotes: &mut Vec<FootnoteEntry>,
    toc_items: &mut Vec<HeadingTocItem>,
    indent: usize,
) {
    let pad = " ".repeat(indent);

    if para.runs.len() == 1
        && para.runs[0].text.is_empty()
        && let Some(ctrl) = &para.runs[0].control
    {
        match ctrl {
            InlineControl::Table(tbl) => {
                render_responsive_table(out, doc, tbl, options, footnotes, indent);
                return;
            }
            InlineControl::Chart(chart) => {
                render_chart_figure(out, chart, options, indent);
                return;
            }
            InlineControl::Picture(pic) => {
                render_picture_figure(
                    out,
                    doc,
                    pic.bin_item_id,
                    pic.width.to_px(),
                    pic.height.to_px(),
                    &pic.alt_text,
                    options,
                    indent,
                );
                return;
            }
            InlineControl::Equation(eq) => {
                render_equation_figure(out, eq, options, indent);
                return;
            }
            InlineControl::Shape(shape) => {
                render_shape_figure(out, doc, shape, options, footnotes, indent);
                return;
            }
            _ => {}
        }
    }

    let ps = doc.doc_info.para_shape(para.para_shape_id);
    let style_attr = build_para_style_attr(&ps);

    if ps.heading_kind == HeadingKind::Outline {
        let level = ps.heading_level.clamp(1, 6);
        let hid = format!("heading-{}", toc_items.len() + 1);
        let plain = para.plain_text();
        toc_items.push(HeadingTocItem {
            id: hid.clone(),
            level,
            text: plain.trim().to_string(),
        });
        let _ = write!(out, "{pad}<h{level} id=\"{hid}\"{style_attr}>");
        render_paragraph_inline(out, doc, para, pext, options, footnotes);
        let _ = writeln!(out, "</h{level}>");
        return;
    }

    let _ = write!(out, "{pad}<p{style_attr}>");
    let before = out.len();
    render_paragraph_inline(out, doc, para, pext, options, footnotes);
    if out.len() == before {
        out.push_str("<br>");
    }
    out.push_str("</p>\n");
}

fn build_para_style_attr(ps: &ParaShape) -> String {
    let mut css = String::new();
    match ps.alignment {
        Alignment::Left => {}
        Alignment::Center => css.push_str("text-align:center;"),
        Alignment::Right => css.push_str("text-align:right;"),
        Alignment::Justify | Alignment::Distribute | Alignment::DistributeSpace => {
            css.push_str("text-align:justify;");
        }
    }
    let mt = ps.space_before.to_pt();
    let mb = ps.space_after.to_pt();
    if mt > 0.1 {
        css.push_str("margin-top:");
        write_f2(&mut css, mt);
        css.push_str("pt;");
    }
    if mb > 0.1 {
        css.push_str("margin-bottom:");
        write_f2(&mut css, mb);
        css.push_str("pt;");
    }
    if ps.line_spacing_kind == LineSpacingKind::Percent
        && ps.line_spacing_value != 160
        && ps.line_spacing_value > 0
    {
        css.push_str("line-height:");
        write_f2(&mut css, f64::from(ps.line_spacing_value) / 100.0);
        css.push(';');
    }
    if css.is_empty() {
        String::new()
    } else {
        format!(" style=\"{css}\"")
    }
}

fn render_paragraph_inline(
    out: &mut String,
    doc: &Document,
    para: &Paragraph,
    pext: Option<&ParagraphExt>,
    options: &ResponsiveHtmlOptions,
    footnotes: &mut Vec<FootnoteEntry>,
) {
    for run in &para.runs {
        let cs = doc.doc_info.char_shape(run.char_shape_id);
        if !run.text.is_empty() {
            render_styled_text(out, &run.text, &cs);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    render_responsive_table(out, doc, tbl, options, footnotes, 4);
                }
                InlineControl::Equation(eq) => {
                    if options.render_equations_svg {
                        out.push_str(&render_equation_inline_svg(eq));
                    } else {
                        out.push_str("<span class=\"hwp-equation\" role=\"math\">");
                        out.push_str(&xml_esc(&eq.script));
                        out.push_str("</span>");
                    }
                }
                InlineControl::Picture(pic) => {
                    render_picture_img_tag(
                        out,
                        doc,
                        pic.bin_item_id,
                        pic.width.to_px(),
                        pic.height.to_px(),
                        &pic.alt_text,
                        options,
                    );
                }
                InlineControl::Shape(shape) => {
                    render_shape_inline_svg(out, shape);
                }
                InlineControl::TextBox(tb) => {
                    out.push_str("<div class=\"hwp-textbox\">");
                    for p in &tb.paragraphs {
                        render_paragraph_inline(out, doc, p, None, options, footnotes);
                    }
                    out.push_str("</div>");
                }
                InlineControl::Field(field) => match field.kind {
                    FieldKind::Hyperlink => {
                        let url = field.command.trim();
                        let label = if !field.text.is_empty() {
                            field.text.as_str()
                        } else {
                            url
                        };
                        if is_safe_uri_str(url) {
                            out.push_str("<a href=\"");
                            out.push_str(&xml_esc(url));
                            out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer\">");
                            out.push_str(&xml_esc(label));
                            out.push_str("</a>");
                        } else {
                            out.push_str(&xml_esc(label));
                        }
                    }
                    FieldKind::Bookmark => {
                        let name = if !field.name.is_empty() {
                            field.name.as_str()
                        } else {
                            field.text.as_str()
                        };
                        out.push_str("<span id=\"bm-");
                        out.push_str(&xml_esc(name));
                        out.push_str("\">");
                        out.push_str(&xml_esc(&field.text));
                        out.push_str("</span>");
                    }
                    _ => {
                        let txt = if !field.text.is_empty() {
                            field.text.as_str()
                        } else {
                            field.instruction.as_str()
                        };
                        out.push_str(&xml_esc(txt));
                    }
                },
                InlineControl::Footnote(fn_obj) => {
                    let prefix = if fn_obj.is_endnote { "en" } else { "fn" };
                    let num = fn_obj.number.max((footnotes.len() + 1) as u16);
                    let mut body = String::new();
                    for p in &fn_obj.paragraphs {
                        if !body.is_empty() {
                            body.push(' ');
                        }
                        render_paragraph_inline(&mut body, doc, p, None, options, footnotes);
                    }
                    footnotes.push(FootnoteEntry {
                        num,
                        is_endnote: fn_obj.is_endnote,
                        body_html: body.clone(),
                    });
                    let _ = write!(
                        out,
                        "<sup id=\"ref-{prefix}-{num}\" class=\"hwp-fn-ref\"><a href=\"#{prefix}-{num}\" role=\"doc-noteref\">[{num}]</a></sup>"
                    );
                    // CSS Paged Media @footnote hook (visible only in print/paged engines).
                    if !fn_obj.is_endnote {
                        let _ = write!(out, "<span class=\"hwp-paged-footnote\">{body}</span>");
                    }
                }
                InlineControl::Chart(chart) => {
                    if options.render_charts_svg {
                        out.push_str(&render_chart_svg(chart));
                    } else {
                        out.push_str("<span class=\"hwp-chart-label\">");
                        out.push_str(&xml_esc(&chart.title));
                        out.push_str("</span>");
                    }
                }
                InlineControl::Emf(emf) => {
                    let _ = write!(
                        out,
                        "<span class=\"hwp-emf-ref\" data-bin-id=\"{}\">[EMF]</span>",
                        emf.bin_item_id
                    );
                }
                InlineControl::Tab => out.push_str("<span class=\"hwp-tab\">\t</span>"),
                InlineControl::LineBreak => out.push_str("<br>"),
                InlineControl::PageBreak | InlineControl::ColumnBreak => {}
            }
        }
    }

    if let Some(ext) = pext {
        for rich in &ext.rich_controls {
            match rich {
                RichInlineControl::Ruby(ruby) => {
                    out.push_str("<ruby>");
                    out.push_str(&xml_esc(&ruby.main_text));
                    out.push_str("<rp>(</rp><rt>");
                    out.push_str(&xml_esc(&ruby.ruby_text));
                    out.push_str("</rt><rp>)</rp></ruby>");
                }
                RichInlineControl::CharOverlap(ov) => {
                    out.push_str("<span class=\"hwp-char-overlap\">");
                    out.push_str(&xml_esc(&ov.chars));
                    out.push_str("</span>");
                }
                _ => {}
            }
        }
    }
}

fn render_styled_text(out: &mut String, text: &str, cs: &CharShape) {
    let mut style = String::new();
    let pt = cs.base_size.to_pt();
    if (pt - 10.0).abs() > 0.1 {
        style.push_str("font-size:");
        write_f2(&mut style, pt);
        style.push_str("pt;");
    }
    if cs.text_color != ColorRef::BLACK {
        style.push_str("color:");
        write_hex_color(&mut style, cs.text_color);
        style.push(';');
    }
    if let Some(shade) = cs.shade_color {
        style.push_str("background-color:");
        write_hex_color(&mut style, shade);
        style.push(';');
    }
    match (cs.underline != UnderlineKind::None, cs.strikeout) {
        (true, true) => style.push_str("text-decoration:underline line-through;"),
        (true, false) => style.push_str("text-decoration:underline;"),
        (false, true) => style.push_str("text-decoration:line-through;"),
        (false, false) => {}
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
    } else if cs.subscript {
        content = format!("<sub>{content}</sub>");
    }

    if style.is_empty() {
        out.push_str(&content);
    } else {
        out.push_str("<span style=\"");
        out.push_str(&style);
        out.push_str("\">");
        out.push_str(&content);
        out.push_str("</span>");
    }
}

fn render_responsive_table(
    out: &mut String,
    doc: &Document,
    table: &Table,
    options: &ResponsiveHtmlOptions,
    footnotes: &mut Vec<FootnoteEntry>,
    indent: usize,
) {
    let pad = " ".repeat(indent);

    let header_row_count = table
        .rows
        .iter()
        .take_while(|row| !row.cells.is_empty() && row.cells.iter().all(|c| c.is_header))
        .count();

    // Extract column header labels for mobile `data-label="..."` reflow.
    let col_labels = extract_column_labels(table, header_row_count);
    let col_count = table
        .rows
        .iter()
        .map(|r| {
            r.cells
                .iter()
                .map(|c| usize::from(c.col_span.max(1)))
                .sum::<usize>()
        })
        .max()
        .unwrap_or(1)
        .max(1);

    // Enable CSS Grid / Subgrid table mode when the table has a uniform, non-spanned rectangular grid.
    let has_spans = table
        .rows
        .iter()
        .flat_map(|r| r.cells.iter())
        .any(|c| c.col_span > 1 || c.row_span > 1);
    let uniform_cols = table.rows.iter().all(|r| r.cells.len() == col_count);
    let table_class = if !has_spans && uniform_cols {
        "hwp-table hwp-responsive-table hwp-grid-table"
    } else {
        "hwp-table hwp-responsive-table"
    };

    let _ = writeln!(
        out,
        "{pad}<div class=\"hwp-table-wrap\" role=\"region\" tabindex=\"0\" aria-label=\"Data table\">"
    );
    let _ = writeln!(
        out,
        "{pad}  <table class=\"{table_class}\" style=\"--hwp-cols:{col_count};\">"
    );

    if header_row_count > 0 {
        let _ = writeln!(out, "{pad}    <thead>");
        for row in &table.rows[..header_row_count] {
            render_responsive_table_row(
                out,
                doc,
                row,
                true,
                &col_labels,
                options,
                footnotes,
                indent + 6,
            );
        }
        let _ = writeln!(out, "{pad}    </thead>");
    }

    let body_rows = &table.rows[header_row_count..];
    if !body_rows.is_empty() {
        let _ = writeln!(out, "{pad}    <tbody>");
        for row in body_rows {
            render_responsive_table_row(
                out,
                doc,
                row,
                false,
                &col_labels,
                options,
                footnotes,
                indent + 6,
            );
        }
        let _ = writeln!(out, "{pad}    </tbody>");
    }

    let _ = writeln!(out, "{pad}  </table>");
    let _ = writeln!(out, "{pad}</div>");
}

fn extract_column_labels(table: &Table, header_row_count: usize) -> Vec<String> {
    let source_row = if header_row_count > 0 {
        table.rows.get(header_row_count - 1)
    } else {
        table.rows.first()
    };
    let Some(row) = source_row else {
        return Vec::new();
    };
    let mut labels = Vec::new();
    for cell in &row.cells {
        let text = cell
            .paragraphs
            .iter()
            .map(|p| p.plain_text())
            .collect::<Vec<_>>()
            .join(" ");
        let label = text.trim().to_string();
        for _ in 0..cell.col_span.max(1) {
            labels.push(label.clone());
        }
    }
    labels
}

#[allow(clippy::too_many_arguments)]
fn render_responsive_table_row(
    out: &mut String,
    doc: &Document,
    row: &TableRow,
    in_thead: bool,
    col_labels: &[String],
    options: &ResponsiveHtmlOptions,
    footnotes: &mut Vec<FootnoteEntry>,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}<tr>");
    let mut col_cursor = 0usize;
    for cell in &row.cells {
        let tag = if in_thead || cell.is_header {
            "th"
        } else {
            "td"
        };
        let mut attrs = String::new();
        if cell.col_span > 1 {
            let _ = write!(attrs, " colspan=\"{}\"", cell.col_span);
        }
        if cell.row_span > 1 {
            let _ = write!(attrs, " rowspan=\"{}\"", cell.row_span);
        }
        if in_thead {
            attrs.push_str(" scope=\"col\"");
        } else if tag == "td" {
            let label = col_labels
                .get(col_cursor)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("Column {}", col_cursor + 1));
            let _ = write!(attrs, " data-label=\"{}\"", xml_esc(&label));
        }

        let mut style = String::new();
        match cell.vertical_align {
            VerticalAlign::Top => style.push_str("vertical-align:top;"),
            VerticalAlign::Center => style.push_str("vertical-align:middle;"),
            VerticalAlign::Bottom => style.push_str("vertical-align:bottom;"),
        }
        let bf = doc.doc_info.border_fill(cell.border_fill_id);
        if let Some(bg) = bf.background_color {
            style.push_str("background-color:");
            write_hex_color(&mut style, bg);
            style.push(';');
        }
        append_css_border(&mut style, "border-left", &bf.left);
        append_css_border(&mut style, "border-right", &bf.right);
        append_css_border(&mut style, "border-top", &bf.top);
        append_css_border(&mut style, "border-bottom", &bf.bottom);
        if !style.is_empty() {
            let _ = write!(attrs, " style=\"{style}\"");
        }

        let _ = write!(out, "{pad}  <{tag}{attrs}>");
        if cell.paragraphs.len() == 1
            && cell.paragraphs[0]
                .runs
                .iter()
                .all(|r| !matches!(r.control, Some(InlineControl::Table(_))))
        {
            render_paragraph_inline(out, doc, &cell.paragraphs[0], None, options, footnotes);
        } else {
            let mut dummy_toc = Vec::new();
            out.push('\n');
            for p in &cell.paragraphs {
                render_responsive_paragraph(
                    out,
                    doc,
                    p,
                    None,
                    options,
                    footnotes,
                    &mut dummy_toc,
                    indent + 4,
                );
            }
            out.push_str(&pad);
            out.push_str("  ");
        }
        let _ = writeln!(out, "</{tag}>");
        col_cursor += usize::from(cell.col_span.max(1));
    }
    let _ = writeln!(out, "{pad}</tr>");
}

fn append_css_border(out: &mut String, prop: &str, edge: &BorderEdge) {
    if edge.kind == BorderLineKind::None {
        return;
    }
    let kind_css = match edge.kind {
        BorderLineKind::None => "none",
        BorderLineKind::Solid => "solid",
        BorderLineKind::Dash
        | BorderLineKind::LongDash
        | BorderLineKind::DashDot
        | BorderLineKind::DashDotDot => "dashed",
        BorderLineKind::Dot | BorderLineKind::CircleDot => "dotted",
        BorderLineKind::DoubleSlim
        | BorderLineKind::SlimThick
        | BorderLineKind::ThickSlim
        | BorderLineKind::SlimThickSlim => "double",
    };
    let w_pt = edge.width.to_pt().max(0.5);
    out.push_str(prop);
    out.push(':');
    write_f2(out, w_pt);
    out.push_str("pt ");
    out.push_str(kind_css);
    out.push(' ');
    write_hex_color(out, edge.color);
    out.push(';');
}

#[allow(clippy::too_many_arguments)]
fn render_picture_figure(
    out: &mut String,
    doc: &Document,
    bin_item_id: u16,
    width_px: f64,
    height_px: f64,
    alt_text: &str,
    options: &ResponsiveHtmlOptions,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}<figure class=\"hwp-figure hwp-picture\">");
    out.push_str(&pad);
    out.push_str("  ");
    render_picture_img_tag(
        out,
        doc,
        bin_item_id,
        width_px,
        height_px,
        alt_text,
        options,
    );
    out.push('\n');
    if !alt_text.is_empty() {
        let _ = writeln!(out, "{pad}  <figcaption>{}</figcaption>", xml_esc(alt_text));
    }
    let _ = writeln!(out, "{pad}</figure>");
}

fn render_picture_img_tag(
    out: &mut String,
    doc: &Document,
    bin_item_id: u16,
    width_px: f64,
    height_px: f64,
    alt_text: &str,
    options: &ResponsiveHtmlOptions,
) {
    let bin = doc.doc_info.bin_data.iter().find(|b| b.id == bin_item_id);
    if options.embed_images_base64
        && let Some(item) = bin
        && !item.data.is_empty()
    {
        let mime = detect_image_mime(&item.ext, &item.data);
        let b64 = BASE64.encode(&item.data);
        out.push_str("<img src=\"data:");
        out.push_str(mime);
        out.push_str(";base64,");
        out.push_str(&b64);
        out.push_str("\" alt=\"");
        out.push_str(&xml_esc(alt_text));
        out.push('"');
        if width_px > 1.0 {
            out.push_str(" width=\"");
            write_f2(out, width_px);
            out.push('"');
        }
        if height_px > 1.0 {
            out.push_str(" height=\"");
            write_f2(out, height_px);
            out.push('"');
        }
        out.push_str(" loading=\"lazy\">");
    } else {
        out.push_str("<span class=\"hwp-image-placeholder\" role=\"img\" aria-label=\"");
        out.push_str(&xml_esc(alt_text));
        out.push_str("\">[Image #");
        let _ = write!(out, "{bin_item_id}");
        out.push_str("]</span>");
    }
}

fn detect_image_mime(ext: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF8") {
        return "image/gif";
    }
    if bytes.starts_with(b"BM") {
        return "image/bmp";
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

fn render_equation_figure(
    out: &mut String,
    eq: &EquationObject,
    options: &ResponsiveHtmlOptions,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}<figure class=\"hwp-figure hwp-equation-block\">");
    out.push_str(&pad);
    out.push_str("  ");
    if options.render_equations_svg {
        out.push_str(&render_equation_inline_svg(eq));
    } else {
        out.push_str("<code class=\"hwp-equation-src\">");
        out.push_str(&xml_esc(&eq.script));
        out.push_str("</code>");
    }
    out.push('\n');
    let _ = writeln!(out, "{pad}</figure>");
}

fn render_equation_inline_svg(eq: &EquationObject) -> String {
    let fs_px = eq.base_size.to_px().clamp(10.0, 48.0);
    let layout = layout_equation(&eq.script, fs_px, eq.color);
    let w = layout.width.max(12.0) + 4.0;
    let h = layout.height.max(fs_px) + 4.0;
    let mut svg = String::with_capacity(256 + layout.ops.len() * 80);
    svg.push_str("<svg class=\"hwp-eq-svg\" role=\"math\" aria-label=\"");
    svg.push_str(&xml_esc(&eq.script));
    svg.push_str("\" xmlns=\"http://www.w3.org/2000/svg\" width=\"");
    write_f2(&mut svg, w);
    svg.push_str("\" height=\"");
    write_f2(&mut svg, h);
    svg.push_str("\" viewBox=\"0 0 ");
    write_f2(&mut svg, w);
    svg.push(' ');
    write_f2(&mut svg, h);
    svg.push_str("\">");
    for op in &layout.ops {
        match op {
            PaintOp::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                ..
            } => {
                svg.push_str("<line x1=\"");
                write_f2(&mut svg, x1 + 2.0);
                svg.push_str("\" y1=\"");
                write_f2(&mut svg, y1 + 2.0);
                svg.push_str("\" x2=\"");
                write_f2(&mut svg, x2 + 2.0);
                svg.push_str("\" y2=\"");
                write_f2(&mut svg, y2 + 2.0);
                svg.push_str("\" stroke=\"");
                write_hex_color(&mut svg, *color);
                svg.push_str("\" stroke-width=\"");
                write_f2(&mut svg, width.max(0.6));
                svg.push_str("\"/>");
            }
            PaintOp::FillPath { cmds, color } => {
                svg.push_str("<path transform=\"translate(2 2)\" d=\"");
                font_metrics::write_path_cmds_svg_d(&mut svg, cmds);
                svg.push_str("\" fill=\"");
                write_hex_color(&mut svg, *color);
                svg.push_str("\"/>");
            }
            PaintOp::StrokePath { cmds, width, color } => {
                svg.push_str("<path transform=\"translate(2 2)\" d=\"");
                font_metrics::write_path_cmds_svg_d(&mut svg, cmds);
                svg.push_str("\" fill=\"none\" stroke=\"");
                write_hex_color(&mut svg, *color);
                svg.push_str("\" stroke-width=\"");
                write_f2(&mut svg, width.max(0.6));
                svg.push_str("\"/>");
            }
            PaintOp::TextRun {
                x,
                y,
                text,
                font_family,
                font_size_px,
                bold,
                italic,
                color,
                ..
            } => {
                svg.push_str("<text x=\"");
                write_f2(&mut svg, x + 2.0);
                svg.push_str("\" y=\"");
                write_f2(&mut svg, y + 2.0);
                svg.push_str("\" font-family=\"");
                svg.push_str(&xml_esc(font_family));
                svg.push_str("\" font-size=\"");
                write_f2(&mut svg, *font_size_px);
                svg.push_str("\" fill=\"");
                write_hex_color(&mut svg, *color);
                svg.push('"');
                if *bold {
                    svg.push_str(" font-weight=\"bold\"");
                }
                if *italic {
                    svg.push_str(" font-style=\"italic\"");
                }
                svg.push('>');
                svg.push_str(&xml_esc(text));
                svg.push_str("</text>");
            }
            _ => {}
        }
    }
    svg.push_str("</svg>");
    svg
}

fn render_chart_figure(
    out: &mut String,
    chart: &ChartObject,
    options: &ResponsiveHtmlOptions,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}<figure class=\"hwp-figure hwp-chart\">");
    if options.render_charts_svg {
        out.push_str(&pad);
        out.push_str("  ");
        out.push_str(&render_chart_svg(chart));
        out.push('\n');
    }
    if !chart.title.is_empty() {
        let _ = writeln!(
            out,
            "{pad}  <figcaption>{}</figcaption>",
            xml_esc(&chart.title)
        );
    }
    let _ = writeln!(out, "{pad}</figure>");
}

fn render_chart_svg(chart: &ChartObject) -> String {
    let w = chart.width.to_px().clamp(160.0, 720.0);
    let h = chart.height.to_px().clamp(120.0, 480.0);
    let palette = [
        ColorRef::rgb(37, 99, 235),
        ColorRef::rgb(220, 38, 38),
        ColorRef::rgb(22, 163, 74),
        ColorRef::rgb(217, 119, 6),
        ColorRef::rgb(124, 58, 237),
    ];

    let mut svg = String::with_capacity(512);
    svg.push_str("<svg class=\"hwp-chart-svg\" role=\"img\" aria-label=\"");
    svg.push_str(&xml_esc(if chart.title.is_empty() {
        "Chart"
    } else {
        &chart.title
    }));
    svg.push_str("\" xmlns=\"http://www.w3.org/2000/svg\" width=\"");
    write_f2(&mut svg, w);
    svg.push_str("\" height=\"");
    write_f2(&mut svg, h);
    svg.push_str("\" viewBox=\"0 0 ");
    write_f2(&mut svg, w);
    svg.push(' ');
    write_f2(&mut svg, h);
    svg.push_str("\">");
    svg.push_str("<rect width=\"100%\" height=\"100%\" fill=\"#FFFFFF\" stroke=\"#E5E7EB\"/>");

    let max_val = chart
        .series
        .iter()
        .flat_map(|s| s.values.iter().copied())
        .filter(|v| v.is_finite())
        .fold(0.0f64, f64::max)
        .max(1.0);
    let plot_x = 36.0;
    let plot_y = 24.0;
    let plot_w = (w - 52.0).max(40.0);
    let plot_h = (h - 52.0).max(40.0);

    match chart.kind {
        ChartKind::Pie => {
            if let Some(first) = chart.series.first() {
                let sum: f64 = first.values.iter().filter(|v| **v > 0.0).sum();
                if sum > 0.0 {
                    let cx = w * 0.5;
                    let cy = h * 0.52;
                    let r = (plot_w.min(plot_h) * 0.42).max(16.0);
                    let mut angle = -std::f64::consts::FRAC_PI_2;
                    for (idx, &val) in first.values.iter().enumerate() {
                        if val <= 0.0 {
                            continue;
                        }
                        let sweep = (val / sum) * std::f64::consts::TAU;
                        let a1 = angle + sweep;
                        let x0 = cx + r * angle.cos();
                        let y0 = cy + r * angle.sin();
                        let x1 = cx + r * a1.cos();
                        let y1 = cy + r * a1.sin();
                        let large = usize::from(sweep > std::f64::consts::PI);
                        let col = palette[idx % palette.len()];
                        svg.push_str("<path d=\"M");
                        write_f2(&mut svg, cx);
                        svg.push(' ');
                        write_f2(&mut svg, cy);
                        svg.push_str(" L");
                        write_f2(&mut svg, x0);
                        svg.push(' ');
                        write_f2(&mut svg, y0);
                        svg.push_str(" A");
                        write_f2(&mut svg, r);
                        svg.push(' ');
                        write_f2(&mut svg, r);
                        let _ = write!(svg, " 0 {large} 1 ");
                        write_f2(&mut svg, x1);
                        svg.push(' ');
                        write_f2(&mut svg, y1);
                        svg.push_str(" Z\" fill=\"");
                        write_hex_color(&mut svg, col);
                        svg.push_str("\"/>");
                        angle = a1;
                    }
                }
            }
        }
        ChartKind::Line => {
            for (s_idx, ser) in chart.series.iter().enumerate() {
                let col = ser.color.unwrap_or(palette[s_idx % palette.len()]);
                let n = ser.values.len().max(1);
                svg.push_str("<polyline fill=\"none\" stroke=\"");
                write_hex_color(&mut svg, col);
                svg.push_str("\" stroke-width=\"2\" points=\"");
                for (i, &val) in ser.values.iter().enumerate() {
                    let px = if n == 1 {
                        plot_x + plot_w * 0.5
                    } else {
                        plot_x + (i as f64) / ((n - 1) as f64) * plot_w
                    };
                    let py = plot_y + plot_h * (1.0 - (val.max(0.0) / max_val));
                    if i > 0 {
                        svg.push(' ');
                    }
                    write_f2(&mut svg, px);
                    svg.push(',');
                    write_f2(&mut svg, py);
                }
                svg.push_str("\"/>");
            }
        }
        ChartKind::Column | ChartKind::Bar => {
            let n_cats = chart
                .categories
                .len()
                .max(
                    chart
                        .series
                        .iter()
                        .map(|s| s.values.len())
                        .max()
                        .unwrap_or(1),
                )
                .max(1);
            let n_ser = chart.series.len().max(1);
            let group_span = if chart.kind == ChartKind::Bar {
                plot_h / (n_cats as f64)
            } else {
                plot_w / (n_cats as f64)
            };
            let bar_thick = (group_span * 0.72 / (n_ser as f64)).max(2.0);
            for (s_idx, ser) in chart.series.iter().enumerate() {
                let col = ser.color.unwrap_or(palette[s_idx % palette.len()]);
                for (c_idx, &val) in ser.values.iter().enumerate() {
                    let frac = (val.max(0.0) / max_val).clamp(0.0, 1.0);
                    let (bx, by, bw, bh) = if chart.kind == ChartKind::Bar {
                        let by = plot_y
                            + (c_idx as f64) * group_span
                            + group_span * 0.14
                            + (s_idx as f64) * bar_thick;
                        (plot_x, by, plot_w * frac, bar_thick * 0.9)
                    } else {
                        let bx = plot_x
                            + (c_idx as f64) * group_span
                            + group_span * 0.14
                            + (s_idx as f64) * bar_thick;
                        let bh = plot_h * frac;
                        (bx, plot_y + plot_h - bh, bar_thick * 0.9, bh)
                    };
                    svg.push_str("<rect x=\"");
                    write_f2(&mut svg, bx);
                    svg.push_str("\" y=\"");
                    write_f2(&mut svg, by);
                    svg.push_str("\" width=\"");
                    write_f2(&mut svg, bw);
                    svg.push_str("\" height=\"");
                    write_f2(&mut svg, bh);
                    svg.push_str("\" fill=\"");
                    write_hex_color(&mut svg, col);
                    svg.push_str("\"/>");
                }
            }
        }
    }

    svg.push_str("</svg>");
    svg
}

fn render_shape_figure(
    out: &mut String,
    doc: &Document,
    shape: &ShapeObject,
    options: &ResponsiveHtmlOptions,
    footnotes: &mut Vec<FootnoteEntry>,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    let _ = writeln!(out, "{pad}<figure class=\"hwp-figure hwp-shape\">");
    out.push_str(&pad);
    out.push_str("  ");
    render_shape_inline_svg(out, shape);
    out.push('\n');
    if !shape.paragraphs.is_empty() {
        let mut caption = String::new();
        for p in &shape.paragraphs {
            if !caption.is_empty() {
                caption.push(' ');
            }
            render_paragraph_inline(&mut caption, doc, p, None, options, footnotes);
        }
        if !caption.is_empty() {
            let _ = writeln!(out, "{pad}  <figcaption>{caption}</figcaption>");
        }
    }
    let _ = writeln!(out, "{pad}</figure>");
}

fn render_shape_inline_svg(out: &mut String, shape: &ShapeObject) {
    let w = shape.width.to_px().max(16.0);
    let h = shape.height.to_px().max(16.0);
    let sw = shape.stroke_width.to_px().max(0.8);
    out.push_str("<svg class=\"hwp-shape-svg\" xmlns=\"http://www.w3.org/2000/svg\" width=\"");
    write_f2(out, w);
    out.push_str("\" height=\"");
    write_f2(out, h);
    out.push_str("\" viewBox=\"0 0 ");
    write_f2(out, w);
    out.push(' ');
    write_f2(out, h);
    out.push_str("\">");

    let mut fill_str = String::new();
    if let Some(fc) = shape.fill_color {
        write_hex_color(&mut fill_str, fc);
    } else {
        fill_str.push_str("none");
    }
    let mut stroke_str = String::new();
    write_hex_color(&mut stroke_str, shape.stroke_color);

    match shape.kind {
        ShapeKind::Ellipse | ShapeKind::Arc => {
            out.push_str("<ellipse cx=\"");
            write_f2(out, w * 0.5);
            out.push_str("\" cy=\"");
            write_f2(out, h * 0.5);
            out.push_str("\" rx=\"");
            write_f2(out, (w * 0.5 - sw).max(1.0));
            out.push_str("\" ry=\"");
            write_f2(out, (h * 0.5 - sw).max(1.0));
            let _ = write!(
                out,
                "\" fill=\"{fill_str}\" stroke=\"{stroke_str}\" stroke-width=\""
            );
            write_f2(out, sw);
            out.push_str("\"/>");
        }
        ShapeKind::Line => {
            out.push_str("<line x1=\"0\" y1=\"0\" x2=\"");
            write_f2(out, w);
            out.push_str("\" y2=\"");
            write_f2(out, h);
            let _ = write!(out, "\" stroke=\"{stroke_str}\" stroke-width=\"");
            write_f2(out, sw);
            out.push_str("\"/>");
        }
        ShapeKind::Polygon | ShapeKind::Curve if !shape.points.is_empty() => {
            out.push_str("<polygon points=\"");
            for (idx, (px, py)) in shape.points.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                write_f2(out, px.to_px());
                out.push(',');
                write_f2(out, py.to_px());
            }
            let _ = write!(
                out,
                "\" fill=\"{fill_str}\" stroke=\"{stroke_str}\" stroke-width=\""
            );
            write_f2(out, sw);
            out.push_str("\"/>");
        }
        _ => {
            out.push_str("<rect x=\"");
            write_f2(out, sw * 0.5);
            out.push_str("\" y=\"");
            write_f2(out, sw * 0.5);
            out.push_str("\" width=\"");
            write_f2(out, (w - sw).max(1.0));
            out.push_str("\" height=\"");
            write_f2(out, (h - sw).max(1.0));
            let _ = write!(
                out,
                "\" fill=\"{fill_str}\" stroke=\"{stroke_str}\" stroke-width=\""
            );
            write_f2(out, sw);
            out.push_str("\"/>");
        }
    }
    out.push_str("</svg>");
}

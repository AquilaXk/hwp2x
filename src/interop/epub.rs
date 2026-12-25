//! Clean-Room EPUB 3 E-Book Exporter.
//!
//! Emits deterministic fixed-epoch EPUB 3.0 ZIP packages (`mimetype` stored first uncompressed,
//! `META-INF/container.xml`, `OEBPS/content.opf`, `OEBPS/nav.xhtml`, `OEBPS/toc.ncx`,
//! `OEBPS/styles.css`, chapter XHTML split by Heading 1 / Sections, embedded images, and
//! inline vector SVG equations laid out by [`crate::renderer::equation::layout_equation`]).

use crate::error::Result;
use crate::interop::{
    mime_from_ext, normalized_bin_ext, xml_escape, zip_deflated_options, zip_stored_options,
};
use crate::model::{
    Alignment, BorderEdge, BorderLineKind, CharShape, Document, EquationObject, FieldKind,
    HeadingKind, InlineControl, Paragraph, Table, UnderlineKind, VerticalAlign,
};
use crate::paint::{PaintOp, PathCmd};
use crate::renderer::equation::layout_equation;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use zip::ZipWriter;

const EPUB_MIMETYPE: &str = "application/epub+zip";

/// Options controlling clean-room EPUB 3 e-book generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpubOptions {
    /// Override book title (defaults to `doc.summary.title` or `"Untitled Document"`).
    pub title: Option<String>,
    /// Override book author (defaults to `doc.summary.author` or `"Unknown"`).
    pub author: Option<String>,
    /// BCP-47 language tag (default `"ko"`).
    pub language: String,
    /// Unique book identifier URN/ISBN (default deterministic UUID URN).
    pub identifier: String,
    /// Deterministic ISO-8601 UTC timestamp for `dcterms:modified` (no wall-clock access).
    pub modified_timestamp: String,
    /// Split chapters automatically on Heading 1 (`HeadingKind::Outline` level 0) & Sections.
    pub split_on_heading1: bool,
    /// Emit legacy EPUB 2 `OEBPS/toc.ncx` alongside EPUB 3 `OEBPS/nav.xhtml`.
    pub include_ncx: bool,
}

impl Default for EpubOptions {
    fn default() -> Self {
        Self {
            title: None,
            author: None,
            language: "ko".to_string(),
            identifier: "urn:uuid:00000000-0000-4000-8000-000000000001".to_string(),
            modified_timestamp: "2026-01-01T00:00:00Z".to_string(),
            split_on_heading1: true,
            include_ncx: true,
        }
    }
}

struct ChapterSpec {
    file_name: String,
    id: String,
    title: String,
    xhtml: String,
    has_svg: bool,
    sub_headings: Vec<(String, String)>, // (anchor_id, title)
}

struct EpubBuilder<'a> {
    doc: &'a Document,
    images: BTreeMap<u16, (String, String, Vec<u8>)>, // bin_id -> (oebps_rel_path, mime, data)
    next_anchor_id: usize,
}

impl<'a> EpubBuilder<'a> {
    fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            images: BTreeMap::new(),
            next_anchor_id: 1,
        }
    }

    fn ensure_image(&mut self, bin_id: u16) -> Option<String> {
        if let Some((path, _, _)) = self.images.get(&bin_id) {
            return Some(path.clone());
        }
        let item = self.doc.doc_info.bin_data.iter().find(|b| b.id == bin_id)?;
        let ext = normalized_bin_ext(item);
        let mime = mime_from_ext(&ext).to_string();
        let rel_path = format!("images/img{bin_id}.{ext}");
        self.images
            .insert(bin_id, (rel_path.clone(), mime, item.data.clone()));
        Some(rel_path)
    }

    fn render_chapter(
        &mut self,
        chapter_num: usize,
        title: String,
        paras: &[Paragraph],
        lang: &str,
    ) -> ChapterSpec {
        let mut body = String::new();
        let mut footnotes: Vec<(u16, String)> = Vec::new();
        let mut sub_headings: Vec<(String, String)> = Vec::new();
        let mut has_svg = false;

        self.emit_blocks(
            &mut body,
            paras,
            &mut footnotes,
            &mut sub_headings,
            &mut has_svg,
        );

        if !footnotes.is_empty() {
            body.push_str("<section class=\"footnotes\" epub:type=\"footnotes\"><hr/>");
            for (num, html) in &footnotes {
                body.push_str(&format!(
                    "<aside epub:type=\"footnote\" id=\"fn-{chapter_num}-{num}\">\
                     <p><span class=\"fn-num\">[{num}]</span> {html}</p></aside>"
                ));
            }
            body.push_str("</section>");
        }

        let xhtml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE html>\n\
             <html xmlns=\"http://www.w3.org/1999/xhtml\" \
             xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{lang}\" lang=\"{lang}\">\n\
             <head>\n\
             <meta charset=\"utf-8\"/>\n\
             <title>{}</title>\n\
             <link rel=\"stylesheet\" type=\"text/css\" href=\"styles.css\"/>\n\
             </head>\n\
             <body>\n\
             <section epub:type=\"chapter\" id=\"ch-{chapter_num}\">\n\
             {body}\n\
             </section>\n\
             </body>\n\
             </html>\n",
            xml_escape(&title),
        );

        ChapterSpec {
            file_name: format!("chapter{chapter_num:03}.xhtml"),
            id: format!("ch{chapter_num:03}"),
            title,
            xhtml,
            has_svg,
            sub_headings,
        }
    }

    fn emit_blocks(
        &mut self,
        out: &mut String,
        paras: &[Paragraph],
        footnotes: &mut Vec<(u16, String)>,
        sub_headings: &mut Vec<(String, String)>,
        has_svg: &mut bool,
    ) {
        let mut open_list: Option<HeadingKind> = None;
        let close_list = |out: &mut String, open: &mut Option<HeadingKind>| {
            if let Some(kind) = open.take() {
                out.push_str(if kind == HeadingKind::Number {
                    "</ol>\n"
                } else {
                    "</ul>\n"
                });
            }
        };

        for p in paras {
            // Standalone table
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
            {
                close_list(out, &mut open_list);
                self.emit_table(out, tbl, footnotes, has_svg);
                continue;
            }

            // Standalone display equation
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(InlineControl::Equation(eq)) = &p.runs[0].control
            {
                close_list(out, &mut open_list);
                *has_svg = true;
                out.push_str("<figure class=\"equation-block\">");
                out.push_str(&render_equation_to_inline_svg(eq));
                out.push_str("</figure>\n");
                continue;
            }

            let ps = self.doc.doc_info.para_shape(p.para_shape_id);
            let align_style = match ps.alignment {
                Alignment::Center => " style=\"text-align:center\"",
                Alignment::Right => " style=\"text-align:right\"",
                Alignment::Justify => " style=\"text-align:justify\"",
                _ => "",
            };

            match ps.heading_kind {
                HeadingKind::Outline => {
                    close_list(out, &mut open_list);
                    let lvl = (usize::from(ps.heading_level) + 1).clamp(1, 6);
                    let anchor = format!("sec-{}", self.next_anchor_id);
                    self.next_anchor_id += 1;
                    let plain = p.plain_text();
                    if lvl >= 2 && !plain.trim().is_empty() {
                        sub_headings.push((anchor.clone(), plain.trim().to_string()));
                    }
                    let inner = self.emit_inline(p, footnotes, has_svg);
                    out.push_str(&format!(
                        "<h{lvl} id=\"{anchor}\"{align_style}>{inner}</h{lvl}>\n"
                    ));
                }
                HeadingKind::Bullet | HeadingKind::Number => {
                    if open_list != Some(ps.heading_kind) {
                        close_list(out, &mut open_list);
                        out.push_str(if ps.heading_kind == HeadingKind::Number {
                            "<ol>\n"
                        } else {
                            "<ul>\n"
                        });
                        open_list = Some(ps.heading_kind);
                    }
                    let inner = self.emit_inline(p, footnotes, has_svg);
                    out.push_str(&format!("<li>{inner}</li>\n"));
                }
                HeadingKind::None => {
                    close_list(out, &mut open_list);
                    let inner = self.emit_inline(p, footnotes, has_svg);
                    if !inner.is_empty() {
                        out.push_str(&format!("<p{align_style}>{inner}</p>\n"));
                    }
                    for tbl in p.tables() {
                        self.emit_table(out, tbl, footnotes, has_svg);
                    }
                }
            }
        }
        close_list(out, &mut open_list);
    }

    fn emit_inline(
        &mut self,
        p: &Paragraph,
        footnotes: &mut Vec<(u16, String)>,
        has_svg: &mut bool,
    ) -> String {
        let mut out = String::new();
        for run in &p.runs {
            let cs = self.doc.doc_info.char_shape(run.char_shape_id);
            if !run.text.is_empty() {
                out.push_str(&format_styled_span(&cs, &xml_escape(&run.text)));
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Tab => out.push_str("&#160;&#160;&#160;&#160;"),
                    InlineControl::LineBreak => out.push_str("<br/>"),
                    InlineControl::Field(f) => {
                        let display = if !f.text.is_empty() {
                            &f.text
                        } else if !f.instruction.is_empty() {
                            &f.instruction
                        } else {
                            &f.name
                        };
                        if f.kind == FieldKind::Hyperlink {
                            let url = f.command.split(';').next().unwrap_or(&f.command);
                            out.push_str(&format!(
                                "<a href=\"{}\">{}</a>",
                                xml_escape(url),
                                xml_escape(display)
                            ));
                        } else if !display.is_empty() {
                            out.push_str(&format_styled_span(&cs, &xml_escape(display)));
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        let num = if fn_obj.number > 0 {
                            fn_obj.number
                        } else {
                            (footnotes.len() + 1) as u16
                        };
                        let mut fn_html = String::new();
                        for (i, fp) in fn_obj.paragraphs.iter().enumerate() {
                            if i > 0 {
                                fn_html.push(' ');
                            }
                            fn_html.push_str(&xml_escape(&fp.plain_text()));
                        }
                        footnotes.push((num, fn_html));
                        out.push_str(&format!(
                            "<sup><a epub:type=\"noteref\" href=\"#fn-1-{num}\">[{num}]</a></sup>"
                        ));
                    }
                    InlineControl::Picture(pic) => {
                        if let Some(rel) = self.ensure_image(pic.bin_item_id) {
                            let alt = xml_escape(&pic.alt_text);
                            out.push_str(&format!(
                                "<img class=\"embedded-img\" src=\"{}\" alt=\"{alt}\"/>",
                                xml_escape(&rel)
                            ));
                        }
                    }
                    InlineControl::Equation(eq) => {
                        *has_svg = true;
                        out.push_str(&render_equation_to_inline_svg(eq));
                    }
                    InlineControl::TextBox(tb) => {
                        for tp in &tb.paragraphs {
                            out.push_str(&xml_escape(&tp.plain_text()));
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for sp in &sh.paragraphs {
                            out.push_str(&xml_escape(&sp.plain_text()));
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    fn emit_table(
        &mut self,
        out: &mut String,
        tbl: &Table,
        footnotes: &mut Vec<(u16, String)>,
        has_svg: &mut bool,
    ) {
        out.push_str("<table class=\"hwp-table\">\n");
        let mut dummy_subs = Vec::new();
        for row in &tbl.rows {
            out.push_str("<tr>");
            for cell in &row.cells {
                let tag = if cell.is_header { "th" } else { "td" };
                let bf = self.doc.doc_info.border_fill(cell.border_fill_id);
                let mut style = format!(
                    "border-left:{};border-right:{};border-top:{};border-bottom:{};",
                    edge_to_css(&bf.left),
                    edge_to_css(&bf.right),
                    edge_to_css(&bf.top),
                    edge_to_css(&bf.bottom),
                );
                if let Some(bg) = bf.background_color {
                    style.push_str(&format!("background-color:{};", bg.to_css_hex()));
                }
                let va = match cell.vertical_align {
                    VerticalAlign::Top => "top",
                    VerticalAlign::Center => "middle",
                    VerticalAlign::Bottom => "bottom",
                };
                style.push_str(&format!("vertical-align:{va};"));

                let mut attrs = format!(" style=\"{style}\"");
                if cell.col_span > 1 {
                    attrs.push_str(&format!(" colspan=\"{}\"", cell.col_span));
                }
                if cell.row_span > 1 {
                    attrs.push_str(&format!(" rowspan=\"{}\"", cell.row_span));
                }
                out.push_str(&format!("<{tag}{attrs}>"));
                if cell.paragraphs.len() == 1
                    && !cell.paragraphs[0]
                        .runs
                        .iter()
                        .any(|r| matches!(r.control, Some(InlineControl::Table(_))))
                {
                    let inner = self.emit_inline(&cell.paragraphs[0], footnotes, has_svg);
                    out.push_str(&inner);
                } else {
                    self.emit_blocks(out, &cell.paragraphs, footnotes, &mut dummy_subs, has_svg);
                }
                out.push_str(&format!("</{tag}>"));
            }
            out.push_str("</tr>\n");
        }
        out.push_str("</table>\n");
    }
}

fn format_styled_span(cs: &CharShape, escaped_text: &str) -> String {
    let mut styles = Vec::new();
    let pt = cs.base_size.to_pt();
    if (pt - 10.0).abs() > 0.5 {
        styles.push(format!("font-size:{pt:.1}pt"));
    }
    if cs.text_color != ColorRef::BLACK {
        styles.push(format!("color:{}", cs.text_color.to_css_hex()));
    }
    if let Some(bg) = cs.shade_color {
        styles.push(format!("background-color:{}", bg.to_css_hex()));
    }

    let mut s = escaped_text.to_string();
    if cs.underline != UnderlineKind::None {
        s = format!("<u>{s}</u>");
    }
    if cs.strikeout {
        s = format!("<s>{s}</s>");
    }
    if cs.italic {
        s = format!("<em>{s}</em>");
    }
    if cs.bold {
        s = format!("<strong>{s}</strong>");
    }
    if cs.superscript {
        s = format!("<sup>{s}</sup>");
    } else if cs.subscript {
        s = format!("<sub>{s}</sub>");
    }
    if !styles.is_empty() {
        s = format!("<span style=\"{}\">{s}</span>", styles.join(";"));
    }
    s
}

fn edge_to_css(edge: &BorderEdge) -> String {
    if edge.kind == BorderLineKind::None {
        return "none".to_string();
    }
    let style = match edge.kind {
        BorderLineKind::Dash | BorderLineKind::LongDash => "dashed",
        BorderLineKind::Dot | BorderLineKind::CircleDot => "dotted",
        BorderLineKind::DoubleSlim
        | BorderLineKind::SlimThick
        | BorderLineKind::ThickSlim
        | BorderLineKind::SlimThickSlim => "double",
        _ => "solid",
    };
    format!(
        "{:.2}pt {} {}",
        edge.width.to_pt().max(0.5),
        style,
        edge.color.to_css_hex()
    )
}

/// Render a Hancom `EquationObject` into a crisp, self-contained inline vector `<svg>` using
/// [`crate::renderer::equation::layout_equation`].
pub(crate) fn render_equation_to_inline_svg(eq: &EquationObject) -> String {
    let font_px = (eq.base_size.to_pt() * 1.333).clamp(11.0, 48.0);
    let laid = layout_equation(&eq.script, font_px, eq.color);
    let pad = 4.0f64;
    let w = (laid.width + pad * 2.0).max(16.0);
    let h = (laid.height + pad * 2.0).max(16.0);

    let mut svg = format!(
        "<svg class=\"hwp-equation\" xmlns=\"http://www.w3.org/2000/svg\" \
         width=\"{w:.1}\" height=\"{h:.1}\" viewBox=\"0 0 {w:.1} {h:.1}\" \
         role=\"img\" aria-label=\"{}\">",
        xml_escape(&eq.script)
    );

    for op in &laid.ops {
        match op {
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
                let weight = if *bold { " font-weight=\"bold\"" } else { "" };
                let style = if *italic {
                    " font-style=\"italic\""
                } else {
                    ""
                };
                svg.push_str(&format!(
                    "<text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{}\" font-size=\"{:.2}\"{weight}{style} fill=\"{}\">{}</text>",
                    x + pad,
                    y + pad,
                    xml_escape(font_family),
                    font_size_px,
                    color.to_css_hex(),
                    xml_escape(text)
                ));
            }
            PaintOp::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                ..
            } => {
                svg.push_str(&format!(
                    "<line x1=\"{:.2}\" y1=\"{:.2}\" x2=\"{:.2}\" y2=\"{:.2}\" stroke=\"{}\" stroke-width=\"{:.2}\"/>",
                    x1 + pad,
                    y1 + pad,
                    x2 + pad,
                    y2 + pad,
                    color.to_css_hex(),
                    width.max(0.5)
                ));
            }
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                svg.push_str(&format!(
                    "<rect x=\"{:.2}\" y=\"{:.2}\" width=\"{:.2}\" height=\"{:.2}\" fill=\"{}\"/>",
                    x + pad,
                    y + pad,
                    width,
                    height,
                    color.to_css_hex()
                ));
            }
            PaintOp::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                stroke_width,
            } => {
                let fill_attr = fill
                    .map(|c| c.to_css_hex())
                    .unwrap_or_else(|| "none".to_string());
                let stroke_attr = stroke
                    .map(|c| c.to_css_hex())
                    .unwrap_or_else(|| "none".to_string());
                svg.push_str(&format!(
                    "<ellipse cx=\"{:.2}\" cy=\"{:.2}\" rx=\"{:.2}\" ry=\"{:.2}\" fill=\"{fill_attr}\" stroke=\"{stroke_attr}\" stroke-width=\"{:.2}\"/>",
                    cx + pad,
                    cy + pad,
                    rx,
                    ry,
                    stroke_width
                ));
            }
            PaintOp::FillPath { cmds, color } => {
                let d = path_cmds_to_svg_d(cmds, pad);
                if !d.is_empty() {
                    svg.push_str(&format!(
                        "<path d=\"{d}\" fill=\"{}\"/>",
                        color.to_css_hex()
                    ));
                }
            }
            PaintOp::StrokePath { cmds, width, color } => {
                let d = path_cmds_to_svg_d(cmds, pad);
                if !d.is_empty() {
                    svg.push_str(&format!(
                        "<path d=\"{d}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>",
                        color.to_css_hex(),
                        width.max(0.5)
                    ));
                }
            }
            _ => {}
        }
    }

    svg.push_str("</svg>");
    svg
}

fn path_cmds_to_svg_d(cmds: &[PathCmd], pad: f64) -> String {
    let mut d = String::new();
    for cmd in cmds {
        if !d.is_empty() {
            d.push(' ');
        }
        match *cmd {
            PathCmd::MoveTo { x, y } => d.push_str(&format!("M{:.2} {:.2}", x + pad, y + pad)),
            PathCmd::LineTo { x, y } => d.push_str(&format!("L{:.2} {:.2}", x + pad, y + pad)),
            PathCmd::QuadTo { x1, y1, x, y } => d.push_str(&format!(
                "Q{:.2} {:.2} {:.2} {:.2}",
                x1 + pad,
                y1 + pad,
                x + pad,
                y + pad
            )),
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => d.push_str(&format!(
                "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                x1 + pad,
                y1 + pad,
                x2 + pad,
                y2 + pad,
                x + pad,
                y + pad
            )),
            PathCmd::Close => d.push('Z'),
        }
    }
    d
}

fn split_document_into_chapters(
    doc: &Document,
    book_title: &str,
    split_on_h1: bool,
) -> Vec<(String, Vec<Paragraph>)> {
    let mut chapters: Vec<(String, Vec<Paragraph>)> = Vec::new();
    let mut cur_title = book_title.to_string();
    let mut cur_paras: Vec<Paragraph> = Vec::new();

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        if sec_idx > 0 && split_on_h1 && !cur_paras.is_empty() {
            chapters.push((cur_title, std::mem::take(&mut cur_paras)));
            cur_title = format!("Section {}", sec_idx + 1);
        }
        for p in &sec.paragraphs {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            let is_h1 = ps.heading_kind == HeadingKind::Outline && ps.heading_level == 0;
            if split_on_h1 && is_h1 {
                let heading_txt = p.plain_text().trim().to_string();
                if !cur_paras.is_empty() {
                    chapters.push((cur_title, std::mem::take(&mut cur_paras)));
                }
                cur_title = if heading_txt.is_empty() {
                    format!("Chapter {}", chapters.len() + 1)
                } else {
                    heading_txt
                };
            }
            cur_paras.push(p.clone());
        }
    }

    if !cur_paras.is_empty() || chapters.is_empty() {
        chapters.push((cur_title, cur_paras));
    }
    chapters
}

/// Export an `hwp2x` [`Document`] to a deterministic, W3C EPUB 3.0 compliant `.epub` archive.
pub fn export_epub(doc: &Document, opts: &EpubOptions) -> Result<Vec<u8>> {
    let title = opts
        .title
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.title.is_empty()).then(|| doc.summary.title.clone()))
        .unwrap_or_else(|| "Untitled Document".to_string());
    let author = opts
        .author
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.author.is_empty()).then(|| doc.summary.author.clone()))
        .unwrap_or_else(|| "Unknown".to_string());
    let lang = if opts.language.trim().is_empty() {
        "ko"
    } else {
        opts.language.trim()
    };

    let raw_chapters = split_document_into_chapters(doc, &title, opts.split_on_heading1);
    let mut builder = EpubBuilder::new(doc);
    let mut chapters = Vec::with_capacity(raw_chapters.len());
    for (idx, (ch_title, paras)) in raw_chapters.into_iter().enumerate() {
        chapters.push(builder.render_chapter(idx + 1, ch_title, &paras, lang));
    }

    let container_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
        <container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\">\n\
          <rootfiles>\n\
            <rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\"/>\n\
          </rootfiles>\n\
        </container>\n";

    let styles_css = "body {\n\
        font-family: 'Noto Serif KR', 'NanumMyeongjo', Georgia, serif;\n\
        line-height: 1.65;\n\
        margin: 1.2em;\n\
        color: #111827;\n\
        word-break: keep-all;\n\
    }\n\
    h1, h2, h3, h4, h5, h6 {\n\
        font-family: 'Noto Sans KR', 'NanumGothic', sans-serif;\n\
        line-height: 1.3;\n\
        margin-top: 1.2em;\n\
        margin-bottom: 0.5em;\n\
    }\n\
    p { margin: 0.5em 0; }\n\
    table.hwp-table {\n\
        border-collapse: collapse;\n\
        width: 100%;\n\
        margin: 1em 0;\n\
    }\n\
    table.hwp-table th, table.hwp-table td {\n\
        padding: 0.35em 0.5em;\n\
    }\n\
    img.embedded-img { max-width: 100%; height: auto; }\n\
    figure.equation-block { text-align: center; margin: 1em 0; }\n\
    svg.hwp-equation { vertical-align: middle; max-width: 100%; }\n\
    section.footnotes { margin-top: 2em; font-size: 0.9em; color: #374151; }\n";

    // Build OEBPS/nav.xhtml
    let mut nav_items = String::new();
    for ch in &chapters {
        nav_items.push_str(&format!(
            "<li><a href=\"{}\">{}</a>",
            xml_escape(&ch.file_name),
            xml_escape(&ch.title)
        ));
        if !ch.sub_headings.is_empty() {
            nav_items.push_str("<ol>");
            for (aid, htitle) in &ch.sub_headings {
                nav_items.push_str(&format!(
                    "<li><a href=\"{}#{}\">{}</a></li>",
                    xml_escape(&ch.file_name),
                    xml_escape(aid),
                    xml_escape(htitle)
                ));
            }
            nav_items.push_str("</ol>");
        }
        nav_items.push_str("</li>\n");
    }

    let nav_xhtml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE html>\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\" \
         xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{lang}\" lang=\"{lang}\">\n\
         <head>\n\
         <meta charset=\"utf-8\"/>\n\
         <title>Table of Contents</title>\n\
         <link rel=\"stylesheet\" type=\"text/css\" href=\"styles.css\"/>\n\
         </head>\n\
         <body>\n\
         <nav epub:type=\"toc\" id=\"toc\">\n\
         <h1>{}</h1>\n\
         <ol>\n{nav_items}</ol>\n\
         </nav>\n\
         </body>\n\
         </html>\n",
        xml_escape(&title)
    );

    // Build OEBPS/toc.ncx (EPUB 2 compatibility)
    let mut ncx_points = String::new();
    for (idx, ch) in chapters.iter().enumerate() {
        let play = idx + 1;
        ncx_points.push_str(&format!(
            "<navPoint id=\"navPoint-{play}\" playOrder=\"{play}\">\
             <navLabel><text>{}</text></navLabel>\
             <content src=\"{}\"/></navPoint>\n",
            xml_escape(&ch.title),
            xml_escape(&ch.file_name)
        ));
    }
    let toc_ncx = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <ncx xmlns=\"http://www.daisy.org/z3986/2005/ncx/\" version=\"2005-1\">\n\
         <head>\n\
         <meta name=\"dtb:uid\" content=\"{}\"/>\n\
         <meta name=\"dtb:depth\" content=\"1\"/>\n\
         <meta name=\"dtb:totalPageCount\" content=\"0\"/>\n\
         <meta name=\"dtb:maxPageNumber\" content=\"0\"/>\n\
         </head>\n\
         <docTitle><text>{}</text></docTitle>\n\
         <navMap>\n{ncx_points}</navMap>\n\
         </ncx>\n",
        xml_escape(&opts.identifier),
        xml_escape(&title),
    );

    // Build OEBPS/content.opf
    let mut manifest = String::from(
        "<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\n\
         <item id=\"css\" href=\"styles.css\" media-type=\"text/css\"/>\n",
    );
    if opts.include_ncx {
        manifest.push_str(
            "<item id=\"ncx\" href=\"toc.ncx\" media-type=\"application/x-dtbncx+xml\"/>\n",
        );
    }
    let mut spine = String::new();
    for ch in &chapters {
        let props = if ch.has_svg {
            " properties=\"svg\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "<item id=\"{}\" href=\"{}\" media-type=\"application/xhtml+xml\"{props}/>\n",
            ch.id, ch.file_name
        ));
        spine.push_str(&format!("<itemref idref=\"{}\"/>\n", ch.id));
    }
    for (bin_id, (rel_path, mime, _)) in &builder.images {
        manifest.push_str(&format!(
            "<item id=\"img{bin_id}\" href=\"{}\" media-type=\"{}\"/>\n",
            xml_escape(rel_path),
            xml_escape(mime)
        ));
    }

    let spine_attr = if opts.include_ncx { " toc=\"ncx\"" } else { "" };
    let content_opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"bookid\">\n\
         <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n\
         <dc:identifier id=\"bookid\">{}</dc:identifier>\n\
         <dc:title>{}</dc:title>\n\
         <dc:creator>{}</dc:creator>\n\
         <dc:language>{}</dc:language>\n\
         <meta property=\"dcterms:modified\">{}</meta>\n\
         </metadata>\n\
         <manifest>\n{manifest}</manifest>\n\
         <spine{spine_attr}>\n{spine}</spine>\n\
         </package>\n",
        xml_escape(&opts.identifier),
        xml_escape(&title),
        xml_escape(&author),
        xml_escape(lang),
        xml_escape(&opts.modified_timestamp),
    );

    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);
    let stored = zip_stored_options();
    let deflated = zip_deflated_options();

    // 1. mimetype MUST be first entry, Stored uncompressed
    zip.start_file("mimetype", stored)?;
    zip.write_all(EPUB_MIMETYPE.as_bytes())?;

    // 2. META-INF/container.xml
    zip.start_file("META-INF/container.xml", deflated)?;
    zip.write_all(container_xml.as_bytes())?;

    // 3. OEBPS core files
    zip.start_file("OEBPS/content.opf", deflated)?;
    zip.write_all(content_opf.as_bytes())?;

    zip.start_file("OEBPS/nav.xhtml", deflated)?;
    zip.write_all(nav_xhtml.as_bytes())?;

    if opts.include_ncx {
        zip.start_file("OEBPS/toc.ncx", deflated)?;
        zip.write_all(toc_ncx.as_bytes())?;
    }

    zip.start_file("OEBPS/styles.css", deflated)?;
    zip.write_all(styles_css.as_bytes())?;

    // 4. Chapters
    for ch in &chapters {
        zip.start_file(format!("OEBPS/{}", ch.file_name), deflated)?;
        zip.write_all(ch.xhtml.as_bytes())?;
    }

    // 5. Embedded images
    for (rel_path, _, data) in builder.images.values() {
        zip.start_file(format!("OEBPS/{rel_path}"), deflated)?;
        zip.write_all(data)?;
    }

    let finished = zip.finish()?;
    Ok(finished.into_inner())
}

//! Rich GitHub-Flavored Markdown (GFM) Serializer.
//!
//! Emits clean Markdown with:
//! - Headings (`#`..`######` inferred from outline heading level / style names)
//! - Inline spans: `**bold**`, `*italic*`, `~~strike~~`, `` `code` ``
//! - Ordered (`1. `) and unordered (`- `) lists indented by `heading_level`
//! - GFM pipe tables (`| ... |` with separator row & pipe/newline escaping)
//! - Equations (`$...$` inline / `$$...$$` display block)
//! - Footnotes (`[^1]` inline + `[^1]: ...` definitions at document bottom)
//! - Hyperlinks (`[text](url)`), image references (`![alt](BinData/...)`), and blockquotes for textboxes.

use crate::error::Result;
use crate::model::{
    Alignment, CharShape, Document, DocumentLossless, FieldKind, HeadingKind, InlineControl,
    ParaShape, Paragraph, ParagraphExt, RichInlineControl, Table,
};

/// Options controlling GFM Markdown serialization.
#[derive(Debug, Clone)]
pub struct MarkdownOptions {
    /// Emit YAML front-matter block when document title/author metadata is present.
    pub include_front_matter: bool,
    /// Prefix prepended to image filenames (default `"BinData/"`).
    pub image_dir_prefix: String,
    /// Emit footnote definitions (`[^n]: ...`) at the end of the document.
    pub emit_footnotes: bool,
}

impl Default for MarkdownOptions {
    fn default() -> Self {
        Self {
            include_front_matter: false,
            image_dir_prefix: "BinData/".to_string(),
            emit_footnotes: true,
        }
    }
}

/// Serialize a `Document` IR into GitHub-Flavored Markdown using default options.
pub fn serialize_markdown(doc: &Document) -> Result<String> {
    serialize_markdown_with_options(doc, &MarkdownOptions::default())
}

/// Serialize a `Document` IR into GitHub-Flavored Markdown with explicit options.
pub fn serialize_markdown_with_options(doc: &Document, opts: &MarkdownOptions) -> Result<String> {
    serialize_markdown_core(doc, None, opts)
}

/// Serialize a `DocumentLossless` envelope into GitHub-Flavored Markdown.
pub fn serialize_markdown_lossless(
    lossless: &DocumentLossless,
    opts: &MarkdownOptions,
) -> Result<String> {
    serialize_markdown_core(&lossless.document, Some(lossless), opts)
}

fn serialize_markdown_core(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    opts: &MarkdownOptions,
) -> Result<String> {
    let mut out = String::with_capacity(4096);
    let mut footnotes: Vec<(u16, String)> = Vec::new();

    if opts.include_front_matter
        && (!doc.summary.title.is_empty() || !doc.summary.author.is_empty())
    {
        out.push_str("---\n");
        if !doc.summary.title.is_empty() {
            out.push_str(&format!(
                "title: \"{}\"\n",
                doc.summary.title.replace('"', "\\\"")
            ));
        }
        if !doc.summary.author.is_empty() {
            out.push_str(&format!(
                "author: \"{}\"\n",
                doc.summary.author.replace('"', "\\\"")
            ));
        }
        out.push_str("---\n\n");
    }

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        if sec_idx > 0 {
            out.push_str("\n---\n\n");
        }
        let mut ordered_counter = 0u32;
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            let pext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, p_idx)));
            if ps.heading_kind == HeadingKind::Number {
                ordered_counter += 1;
            } else {
                ordered_counter = 0;
            }
            render_md_para(
                &mut out,
                doc,
                p,
                &ps,
                pext,
                opts,
                &mut footnotes,
                ordered_counter,
            );
        }
    }

    if opts.emit_footnotes && !footnotes.is_empty() {
        out.push('\n');
        for (num, text) in &footnotes {
            out.push_str(&format!("[^{num}]: {text}\n"));
        }
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn render_md_para(
    out: &mut String,
    doc: &Document,
    p: &Paragraph,
    ps: &ParaShape,
    pext: Option<&ParagraphExt>,
    opts: &MarkdownOptions,
    footnotes: &mut Vec<(u16, String)>,
    ordered_counter: u32,
) {
    if p.page_break {
        out.push_str("\n---\n\n");
    }

    // Standalone display equation paragraph -> $$...$$
    if p.runs.len() == 1
        && p.runs[0].text.is_empty()
        && let Some(InlineControl::Equation(eq)) = &p.runs[0].control
    {
        out.push_str("$$\n");
        out.push_str(eq.script.trim());
        out.push_str("\n$$\n\n");
        return;
    }

    // Standalone block table paragraph
    if p.runs.len() == 1
        && p.runs[0].text.is_empty()
        && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
    {
        render_md_table(out, doc, tbl, opts, footnotes);
        out.push('\n');
        return;
    }

    let mut line = String::new();
    for run in &p.runs {
        let cs = doc.doc_info.char_shape(run.char_shape_id);
        if !run.text.is_empty() {
            line.push_str(&format_md_span(doc, &cs, &run.text));
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    if !line.trim().is_empty() {
                        out.push_str(line.trim_end());
                        out.push_str("\n\n");
                        line.clear();
                    }
                    render_md_table(out, doc, tbl, opts, footnotes);
                    out.push('\n');
                }
                InlineControl::Equation(eq) => {
                    line.push_str(&format!("${}$", eq.script.trim()));
                }
                InlineControl::Picture(pic) => {
                    let fname = doc
                        .doc_info
                        .bin_data
                        .iter()
                        .find(|b| b.id == pic.bin_item_id)
                        .map(|b| b.name.as_str())
                        .unwrap_or("image.png");
                    let alt = if pic.alt_text.is_empty() {
                        "image"
                    } else {
                        pic.alt_text.as_str()
                    };
                    line.push_str(&format!("![{alt}]({}{fname})", opts.image_dir_prefix));
                }
                InlineControl::Emf(emf) => {
                    let fname = doc
                        .doc_info
                        .bin_data
                        .iter()
                        .find(|b| b.id == emf.bin_item_id)
                        .map(|b| b.name.as_str())
                        .unwrap_or("graphic.emf");
                    line.push_str(&format!("![graphic]({}{fname})", opts.image_dir_prefix));
                }
                InlineControl::TextBox(tb) => {
                    if !line.trim().is_empty() {
                        out.push_str(line.trim_end());
                        out.push_str("\n\n");
                        line.clear();
                    }
                    for cp in &tb.paragraphs {
                        let pt = cp.plain_text();
                        if !pt.is_empty() {
                            out.push_str(&format!("> {pt}\n"));
                        }
                    }
                    out.push('\n');
                }
                InlineControl::Field(f) => {
                    let display = if !f.text.is_empty() {
                        &f.text
                    } else {
                        &f.instruction
                    };
                    if f.kind == FieldKind::Hyperlink {
                        let url = f.command.split(';').next().unwrap_or(&f.command);
                        line.push_str(&format!("[{display}]({url})"));
                    } else {
                        line.push_str(display);
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    let num = fn_obj.number.max((footnotes.len() + 1) as u16);
                    let body = fn_obj
                        .paragraphs
                        .iter()
                        .map(Paragraph::plain_text)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    footnotes.push((num, body));
                    line.push_str(&format!("[^{num}]"));
                }
                InlineControl::Chart(ch) => {
                    line.push_str(&format!("[Chart: {}]", ch.title));
                }
                InlineControl::Tab => line.push('\t'),
                InlineControl::LineBreak => line.push_str("  \n"),
                InlineControl::Shape(sh) => {
                    let txt = sh
                        .paragraphs
                        .iter()
                        .map(Paragraph::plain_text)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !txt.is_empty() {
                        line.push_str(&txt);
                    }
                }
                InlineControl::PageBreak | InlineControl::ColumnBreak => {}
            }
        }
    }

    if let Some(ext) = pext {
        for rc in &ext.rich_controls {
            match rc {
                RichInlineControl::Hyperlink(hl) => {
                    line.push_str(&format!("[{}]({})", hl.text, hl.url));
                }
                RichInlineControl::Ruby(r) => {
                    line.push_str(&format!("{}({})", r.main_text, r.ruby_text));
                }
                _ => {}
            }
        }
    }

    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }

    // Apply heading / list prefix
    let heading_level = detect_md_heading_level(doc, p, ps);
    if let Some(lvl) = heading_level {
        let hashes = "#".repeat(lvl.clamp(1, 6));
        out.push_str(&format!("{hashes} {trimmed}\n\n"));
        return;
    }

    match ps.heading_kind {
        HeadingKind::Bullet => {
            let indent = "  ".repeat(usize::from(ps.heading_level));
            out.push_str(&format!("{indent}- {trimmed}\n"));
        }
        HeadingKind::Number => {
            let indent = "  ".repeat(usize::from(ps.heading_level));
            out.push_str(&format!("{indent}{ordered_counter}. {trimmed}\n"));
        }
        _ => {
            out.push_str(trimmed);
            out.push_str("\n\n");
        }
    }
}

fn detect_md_heading_level(doc: &Document, p: &Paragraph, ps: &ParaShape) -> Option<usize> {
    if ps.heading_kind == HeadingKind::Outline {
        return Some((usize::from(ps.heading_level) + 1).clamp(1, 6));
    }
    if let Some(st) = doc.doc_info.styles.iter().find(|s| s.id == p.style_id) {
        let lower = st.english_name.to_ascii_lowercase();
        for lvl in 1..=6 {
            if lower.contains(&format!("heading {lvl}")) || st.name.contains(&format!("개요 {lvl}"))
            {
                return Some(lvl);
            }
        }
    }
    None
}

fn format_md_span(doc: &Document, cs: &CharShape, text: &str) -> String {
    let font_name = doc.doc_info.font_name(cs.font_ids[0]).to_ascii_lowercase();
    let is_mono = font_name.contains("mono")
        || font_name.contains("consolas")
        || font_name.contains("courier")
        || font_name.contains("d2coding");

    let mut s = if is_mono {
        format!("`{text}`")
    } else {
        text.to_string()
    };

    if cs.strikeout {
        s = format!("~~{s}~~");
    }
    if cs.bold && cs.italic {
        s = format!("***{s}***");
    } else if cs.bold {
        s = format!("**{s}**");
    } else if cs.italic {
        s = format!("*{s}*");
    }
    s
}

fn render_md_table(
    out: &mut String,
    doc: &Document,
    tbl: &Table,
    _opts: &MarkdownOptions,
    _footnotes: &mut Vec<(u16, String)>,
) {
    let cols = usize::from(tbl.col_count.max(1));
    let mut grid: Vec<Vec<String>> = Vec::with_capacity(tbl.rows.len());
    let mut col_aligns: Vec<Alignment> = vec![Alignment::Left; cols];

    for (r_idx, row) in tbl.rows.iter().enumerate() {
        let mut line = vec![String::new(); cols];
        for cell in &row.cells {
            let c_idx = usize::from(cell.col).min(cols - 1);
            let txt = cell
                .paragraphs
                .iter()
                .map(Paragraph::plain_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
                .replace('|', "\\|")
                .replace('\n', " ");
            line[c_idx] = txt;
            if r_idx == 0
                && let Some(first_p) = cell.paragraphs.first()
            {
                col_aligns[c_idx] = doc.doc_info.para_shape(first_p.para_shape_id).alignment;
            }
        }
        grid.push(line);
    }

    if grid.is_empty() {
        return;
    }

    // Header row
    out.push('|');
    for cell in &grid[0] {
        out.push_str(&format!(" {cell} |"));
    }
    out.push('\n');

    // GFM separator row with alignment
    out.push('|');
    for align in &col_aligns {
        let sep = match align {
            Alignment::Center => " :---: |",
            Alignment::Right => " ---: |",
            _ => " --- |",
        };
        out.push_str(sep);
    }
    out.push('\n');

    // Body rows
    for row in grid.iter().skip(1) {
        out.push('|');
        for cell in row {
            out.push_str(&format!(" {cell} |"));
        }
        out.push('\n');
    }
}

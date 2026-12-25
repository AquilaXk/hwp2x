//! Declarative `doclang` Document DSL Parser, Round-Trip Exporter, Semantic XML & OTSL Table Exporter.
//!
//! - [`parse_doclang`] / [`parse_doclang_with_vars`]: Compiles human/LLM-writable `doclang` markup
//!   into a styled [`Document`] IR supporting frontmatter, headings (`#..######`), rich inline spans
//!   (`**bold**`, `*italic*`, `++underline++`, `~~strike~~`, `` `code` ``, `[text]{color=... font=...}`),
//!   hyperlinks, bookmarks, fields, inline & display equations (with LaTeX → Hancom `eqedit` lowering),
//!   ordered/unordered nested lists, rich spanned/formula tables, callouts/textboxes, images, charts,
//!   footnotes/endnotes, headers/footers, page/column/section breaks, and `{{var}}` / `{{#each}}` templates.
//! - [`export_doclang`]: Exports a [`Document`] back into clean `doclang` markup.
//! - [`export_otsl_tables`]: Exports tables into semantic OTSL (`<fcel>`, `<ecel>`, `<lcel>`, `<ucel>`,
//!   `<xcel>`, `<nl>`) markup for LLM/RAG pipelines.
//! - [`export_doclang_xml`]: Exports semantic DocLang XML alongside a structured [`DocLangLossReport`].

use crate::document_core::commands::{
    intern_border_fill, intern_char_shape, intern_font, intern_para_shape,
};
use crate::document_core::table_calc;
use crate::error::Result;
use crate::model::{
    Alignment, ApplyPageTarget, BinDataItem, BorderFill, CharShape, ChartKind, ChartObject,
    ChartSeries, Document, EquationObject, FieldControl, FieldKind, FootnoteObject, HeaderFooter,
    HeadingKind, InlineControl, ParaShape, Paragraph, PictureObject, Run, Section, Table,
    TableCell, TableRow, TextBoxObject, TextWrapMode, UnderlineKind, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Loss accounting report produced by [`export_doclang_xml`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocLangLossReport {
    pub omitted_shapes: usize,
    pub omitted_emfs: usize,
    pub omitted_master_pages: usize,
    pub notes: Vec<String>,
}

/// Parse declarative `doclang` source text into a canonical [`Document`].
pub fn parse_doclang(src: &str) -> Result<Document> {
    parse_doclang_with_vars(src, &BTreeMap::new())
}

/// Parse declarative `doclang` source text with `{{var}}` and `{{#each key}}...{{/each}}`
/// template interpolation.
pub fn parse_doclang_with_vars(src: &str, vars: &BTreeMap<String, String>) -> Result<Document> {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    let (frontmatter, body_raw) = split_frontmatter(src);
    let mut merged_vars = BTreeMap::new();
    let mut default_font_id: Option<u16> = None;
    let mut default_font_size_pt: f64 = 10.0;
    let mut default_line_spacing: i32 = 160;

    if let Some(fm) = frontmatter {
        apply_frontmatter(
            &mut doc,
            fm,
            &mut merged_vars,
            &mut default_font_id,
            &mut default_font_size_pt,
            &mut default_line_spacing,
        );
    }
    for (k, v) in vars {
        merged_vars.insert(k.clone(), v.clone());
    }
    doc.summary.title = interpolate_template(&doc.summary.title, &merged_vars);
    doc.summary.author = interpolate_template(&doc.summary.author, &merged_vars);
    doc.summary.subject = interpolate_template(&doc.summary.subject, &merged_vars);
    doc.summary.keywords = interpolate_template(&doc.summary.keywords, &merged_vars);

    let expanded = interpolate_template(body_raw, &merged_vars);
    let lines: Vec<&str> = expanded.lines().collect();

    let mut ctx = ParseCtx {
        doc,
        default_font_id,
        default_font_size_pt,
        default_line_spacing,
        next_table_id: 1,
        next_footnote: 1,
        next_endnote: 1,
    };

    let mut i = 0usize;
    while i < lines.len() {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Page / Column / Section breaks
        if trimmed == "---pagebreak---" {
            let p = Paragraph {
                page_break: true,
                runs: vec![Run::control(0, InlineControl::PageBreak)],
                ..Paragraph::default()
            };
            ctx.current_section_mut().paragraphs.push(p);
            i += 1;
            continue;
        }
        if trimmed == "---columnbreak---" {
            let p = Paragraph {
                column_break: true,
                runs: vec![Run::control(0, InlineControl::ColumnBreak)],
                ..Paragraph::default()
            };
            ctx.current_section_mut().paragraphs.push(p);
            i += 1;
            continue;
        }
        if trimmed.starts_with("---sectionbreak") && trimmed.ends_with("---") {
            if ctx.current_section_mut().paragraphs.is_empty() {
                ctx.current_section_mut()
                    .paragraphs
                    .push(Paragraph::default());
            }
            let next_idx = ctx.doc.sections.len();
            let mut new_sec = Section::new(next_idx);
            new_sec.page_def = ctx.current_section_mut().page_def;
            if trimmed.contains("landscape") {
                new_sec.page_def.landscape = true;
            } else if trimmed.contains("portrait") {
                new_sec.page_def.landscape = false;
            }
            ctx.doc.sections.push(new_sec);
            i += 1;
            continue;
        }

        // Display equation block $$...$$
        if trimmed.starts_with("$$") {
            let (eq_text, next_i) = collect_display_equation(&lines, i);
            let script = latex_to_eqedit(eq_text.trim());
            ctx.current_section_mut()
                .paragraphs
                .push(Paragraph::with_equation(EquationObject::new(script)));
            i = next_i;
            continue;
        }

        // Fenced chart block ```chart ... ```
        if trimmed.starts_with("```chart") {
            let mut block = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with("```") {
                block.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            let chart = parse_chart_block(&block);
            ctx.current_section_mut().paragraphs.push(Paragraph {
                runs: vec![Run::control(0, InlineControl::Chart(Box::new(chart)))],
                ..Paragraph::default()
            });
            continue;
        }

        // Fenced ::: directives (callout, textbox, header, footer)
        if let Some(rest) = trimmed.strip_prefix(":::") {
            let header_spec = rest.trim();
            let mut block = Vec::new();
            i += 1;
            while i < lines.len() && lines[i].trim() != ":::" {
                block.push(lines[i]);
                i += 1;
            }
            if i < lines.len() {
                i += 1;
            }
            ctx.handle_fenced_block(header_spec, &block);
            continue;
        }

        // Standalone image line ![alt](src){attrs}
        if trimmed.starts_with("![")
            && let Some(pic_para) = ctx.try_parse_image_line(trimmed)
        {
            ctx.current_section_mut().paragraphs.push(pic_para);
            i += 1;
            continue;
        }

        // Headings # .. ######
        if let Some((level, text)) = parse_heading_line(trimmed) {
            ctx.push_heading(level, text);
            i += 1;
            continue;
        }

        // Pipe table block
        if trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 2 {
            let mut tbl_lines = Vec::new();
            while i < lines.len() {
                let lt = lines[i].trim();
                if lt.starts_with('|') && lt.ends_with('|') && lt.len() >= 2 {
                    tbl_lines.push(lt);
                    i += 1;
                } else {
                    break;
                }
            }
            let tbl = ctx.parse_pipe_table(&tbl_lines)?;
            ctx.current_section_mut()
                .paragraphs
                .push(Paragraph::with_table(tbl));
            continue;
        }

        // Lists (unordered `- ` / `* ` or ordered `1. `)
        if let Some((is_ordered, level, item_text)) = parse_list_line(raw_line) {
            ctx.push_list_item(is_ordered, level, item_text);
            i += 1;
            continue;
        }

        // Standard paragraph with rich inline runs
        let body_ps = ctx.default_body_para_shape();
        let para = ctx.build_rich_paragraph(trimmed, body_ps);
        ctx.current_section_mut().paragraphs.push(para);
        i += 1;
    }

    for sec in &mut ctx.doc.sections {
        if sec.paragraphs.is_empty() {
            sec.paragraphs.push(Paragraph::default());
        }
    }

    Ok(ctx.doc)
}

struct ParseCtx {
    doc: Document,
    default_font_id: Option<u16>,
    default_font_size_pt: f64,
    default_line_spacing: i32,
    next_table_id: u32,
    next_footnote: u16,
    next_endnote: u16,
}

impl ParseCtx {
    fn current_section_mut(&mut self) -> &mut Section {
        if self.doc.sections.is_empty() {
            self.doc.sections.push(Section::new(0));
        }
        let last = self.doc.sections.len() - 1;
        &mut self.doc.sections[last]
    }

    fn base_char_shape(&self) -> CharShape {
        let mut cs = CharShape {
            base_size: HwpUnit::from_pt(self.default_font_size_pt),
            ..CharShape::default()
        };
        if let Some(fid) = self.default_font_id {
            cs.font_ids = [fid; 7];
        }
        cs
    }

    fn default_body_para_shape(&mut self) -> u16 {
        let ps = ParaShape {
            alignment: Alignment::Justify,
            line_spacing_value: self.default_line_spacing,
            space_after: HwpUnit::from_pt(4.0),
            ..ParaShape::default()
        };
        intern_para_shape(&mut self.doc.doc_info, ps)
    }

    fn push_heading(&mut self, level: u8, text: &str) {
        let clamped = level.clamp(1, 6);
        let size_pt = match clamped {
            1 => 18.0,
            2 => 15.0,
            3 => 13.0,
            4 => 12.0,
            _ => 11.0,
        };
        let mut base_cs = self.base_char_shape();
        base_cs.base_size = HwpUnit::from_pt(size_pt);
        base_cs.bold = true;
        base_cs.text_color = ColorRef::rgb(22, 48, 92);
        let cs_id = intern_char_shape(&mut self.doc.doc_info, base_cs);
        let ps_id = intern_para_shape(
            &mut self.doc.doc_info,
            ParaShape {
                alignment: Alignment::Left,
                space_before: HwpUnit::from_pt(6.0),
                space_after: HwpUnit::from_pt(4.0),
                heading_kind: HeadingKind::Outline,
                heading_level: clamped - 1,
                keep_with_next: true,
                ..ParaShape::default()
            },
        );
        let mut p = self.build_rich_paragraph_with_base_cs(text, ps_id, cs_id);
        p.para_shape_id = ps_id;
        self.current_section_mut().paragraphs.push(p);
    }

    fn push_list_item(&mut self, is_ordered: bool, level: u8, text: &str) {
        let ps_id = intern_para_shape(
            &mut self.doc.doc_info,
            ParaShape {
                alignment: Alignment::Left,
                margin_left: HwpUnit::from_mm(4.0 * f64::from(level + 1)),
                heading_kind: if is_ordered {
                    HeadingKind::Number
                } else {
                    HeadingKind::Bullet
                },
                heading_id: 0,
                heading_level: level.min(9),
                line_spacing_value: self.default_line_spacing,
                ..ParaShape::default()
            },
        );
        let p = self.build_rich_paragraph(text, ps_id);
        self.current_section_mut().paragraphs.push(p);
    }

    fn handle_fenced_block(&mut self, header: &str, block: &[&str]) {
        let lower = header.to_ascii_lowercase();
        let attrs = parse_inline_attrs(header);
        let body_text = block.join("\n").trim().to_string();

        if lower.starts_with("header") || lower.starts_with("footer") {
            let is_footer = lower.starts_with("footer");
            let target = match attrs
                .get("apply")
                .map(|s| s.to_ascii_lowercase())
                .as_deref()
            {
                Some("odd") => ApplyPageTarget::Odd,
                Some("even") => ApplyPageTarget::Even,
                _ => ApplyPageTarget::Both,
            };
            let paragraphs: Vec<Paragraph> = block
                .iter()
                .filter(|l| !l.trim().is_empty())
                .map(|l| self.build_rich_paragraph(l.trim(), 0))
                .collect();
            let hf = HeaderFooter {
                is_footer,
                target,
                paragraphs: if paragraphs.is_empty() {
                    vec![Paragraph::from_text("")]
                } else {
                    paragraphs
                },
            };
            if is_footer {
                self.current_section_mut().footers.push(hf);
            } else {
                self.current_section_mut().headers.push(hf);
            }
            return;
        }

        // Callout or TextBox -> TextBoxObject
        let bg = attrs.get("bg").and_then(|s| parse_hex_color(s));
        let bf_id = intern_border_fill(
            &mut self.doc.doc_info,
            BorderFill::solid_box(0, bg.or(Some(ColorRef::rgb(244, 248, 252)))),
        );
        let width_mm = attrs
            .get("width")
            .and_then(|s| parse_mm(s))
            .unwrap_or(145.0);
        let height_mm = attrs
            .get("height")
            .and_then(|s| parse_mm(s))
            .unwrap_or(20.0);

        let mut tb_paras = Vec::new();
        if let Some(title) = attrs.get("title") {
            let mut t_cs = self.base_char_shape();
            t_cs.bold = true;
            let t_cs_id = intern_char_shape(&mut self.doc.doc_info, t_cs);
            tb_paras.push(Paragraph::styled_text(0, t_cs_id, title.clone()));
        }
        for line in block {
            if !line.trim().is_empty() {
                tb_paras.push(self.build_rich_paragraph(line.trim(), 0));
            }
        }
        if tb_paras.is_empty() {
            tb_paras.push(Paragraph::from_text(body_text));
        }

        let tb = TextBoxObject {
            width: HwpUnit::from_mm(width_mm),
            height: HwpUnit::from_mm(height_mm),
            border_fill_id: bf_id,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: tb_paras,
        };
        self.current_section_mut().paragraphs.push(Paragraph {
            runs: vec![Run::control(0, InlineControl::TextBox(Box::new(tb)))],
            ..Paragraph::default()
        });
    }

    fn try_parse_image_line(&mut self, line: &str) -> Option<Paragraph> {
        let rest = line.strip_prefix("![")?;
        let close_alt = rest.find("](")?;
        let alt = rest[..close_alt].to_string();
        let after_paren = &rest[close_alt + 2..];
        let close_src = after_paren.find(')')?;
        let src = after_paren[..close_src].trim();
        let attr_part = &after_paren[close_src + 1..];
        let attrs = parse_inline_attrs(attr_part);

        let width_mm = attrs.get("width").and_then(|s| parse_mm(s)).unwrap_or(80.0);
        let height_mm = attrs
            .get("height")
            .and_then(|s| parse_mm(s))
            .unwrap_or(50.0);
        let ext = src
            .rsplit('.')
            .next()
            .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("png")
            .to_lowercase();

        let bin_id = (self.doc.doc_info.bin_data.len() as u16) + 1;
        let data = if let Some(b64_part) = src.split("base64,").nth(1) {
            decode_simple_base64(b64_part)
        } else {
            // Minimal valid 1x1 placeholder bytes carrying source hint when external path is referenced.
            src.as_bytes().to_vec()
        };
        self.doc.doc_info.bin_data.push(BinDataItem {
            id: bin_id,
            name: format!("BIN{bin_id:04}.{ext}"),
            ext,
            data,
        });

        Some(Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: bin_id,
                    width: HwpUnit::from_mm(width_mm),
                    height: HwpUnit::from_mm(height_mm),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: alt,
                }),
            )],
            ..Paragraph::default()
        })
    }

    fn parse_pipe_table(&mut self, lines: &[&str]) -> Result<Table> {
        let mut raw_rows: Vec<Vec<String>> = Vec::new();
        let mut col_aligns: Vec<Alignment> = Vec::new();
        let mut has_header_sep = false;

        for (idx, line) in lines.iter().enumerate() {
            let cells = split_pipe_cells(line);
            if idx == 1 && cells.iter().all(|c| is_separator_cell(c)) {
                has_header_sep = true;
                col_aligns = cells
                    .iter()
                    .map(|c| {
                        let t = c.trim();
                        if t.starts_with(':') && t.ends_with(':') {
                            Alignment::Center
                        } else if t.ends_with(':') {
                            Alignment::Right
                        } else {
                            Alignment::Left
                        }
                    })
                    .collect();
                continue;
            }
            raw_rows.push(cells);
        }

        let row_count = raw_rows.len().max(1);
        let col_count = raw_rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let total_w = self.current_section_mut().page_def.content_width();
        let col_w = HwpUnit::new(total_w.raw() / (col_count as i32));

        let table_id = self.next_table_id;
        self.next_table_id += 1;

        // Track occupied coordinates for explicit rowspan/colspan or `^^`/`||` merge markers.
        let mut grid_rows: Vec<TableRow> = Vec::with_capacity(row_count);
        let mut occupied: Vec<Vec<bool>> = vec![vec![false; col_count]; row_count];

        for (r_idx, raw_row) in raw_rows.iter().enumerate() {
            let mut cells: Vec<TableCell> = Vec::new();
            for c_idx in 0..col_count {
                if occupied[r_idx][c_idx] {
                    continue;
                }
                let raw_cell = raw_row.get(c_idx).map(String::as_str).unwrap_or("").trim();

                // Horizontal merge continuation `||`: extend previous cell on this row.
                if raw_cell == "||"
                    && let Some(prev) = cells.last_mut()
                {
                    prev.col_span += 1;
                    prev.width = prev.width + col_w;
                    occupied[r_idx][c_idx] = true;
                    continue;
                }
                // Vertical merge continuation `^^`: extend anchor cell above in this column.
                if raw_cell == "^^" && r_idx > 0 {
                    let mut extended = false;
                    for prev_r in (0..r_idx).rev() {
                        if let Some(anchor) = grid_rows[prev_r]
                            .cells
                            .iter_mut()
                            .find(|c| usize::from(c.col) == c_idx)
                        {
                            anchor.row_span += 1;
                            occupied[r_idx][c_idx] = true;
                            extended = true;
                            break;
                        }
                    }
                    if extended {
                        continue;
                    }
                }

                let (text_part, attrs) = split_trailing_attrs(raw_cell);
                let col_span = attrs
                    .get("colspan")
                    .and_then(|v| v.parse::<u16>().ok())
                    .unwrap_or(1)
                    .max(1)
                    .min((col_count - c_idx) as u16);
                let row_span = attrs
                    .get("rowspan")
                    .and_then(|v| v.parse::<u16>().ok())
                    .unwrap_or(1)
                    .max(1)
                    .min((row_count - r_idx) as u16);

                for dr in 0..usize::from(row_span) {
                    for dc in 0..usize::from(col_span) {
                        if r_idx + dr < row_count && c_idx + dc < col_count {
                            occupied[r_idx + dr][c_idx + dc] = true;
                        }
                    }
                }

                let is_header = attrs
                    .get("header")
                    .map(|v| v == "true")
                    .unwrap_or(has_header_sep && r_idx == 0);
                let align = attrs
                    .get("align")
                    .map(|v| match v.to_ascii_lowercase().as_str() {
                        "center" => Alignment::Center,
                        "right" => Alignment::Right,
                        "justify" => Alignment::Justify,
                        _ => Alignment::Left,
                    })
                    .or_else(|| col_aligns.get(c_idx).copied())
                    .unwrap_or(Alignment::Left);
                let valign = attrs
                    .get("valign")
                    .map(|v| match v.to_ascii_lowercase().as_str() {
                        "top" => VerticalAlign::Top,
                        "bottom" => VerticalAlign::Bottom,
                        _ => VerticalAlign::Center,
                    })
                    .unwrap_or(VerticalAlign::Center);
                let bf_id = if let Some(bg) = attrs.get("bg").and_then(|s| parse_hex_color(s)) {
                    intern_border_fill(&mut self.doc.doc_info, BorderFill::solid_box(0, Some(bg)))
                } else if is_header {
                    2
                } else {
                    1
                };

                let ps_id = intern_para_shape(
                    &mut self.doc.doc_info,
                    ParaShape {
                        alignment: align,
                        ..ParaShape::default()
                    },
                );

                let mut cell = TableCell::simple(
                    c_idx as u16,
                    r_idx as u16,
                    HwpUnit::new(col_w.raw() * i32::from(col_span)),
                    "",
                );
                cell.col_span = col_span;
                cell.row_span = row_span;
                cell.is_header = is_header;
                cell.vertical_align = valign;
                cell.border_fill_id = bf_id;

                if text_part.starts_with('=') {
                    cell.formula = Some(text_part.to_string());
                    cell.paragraphs = vec![Paragraph::styled_text(ps_id, 0, "")];
                } else {
                    cell.paragraphs = vec![self.build_rich_paragraph(text_part, ps_id)];
                }
                cells.push(cell);
            }
            grid_rows.push(TableRow { cells });
        }

        let mut tbl = Table::new_grid(table_id, row_count as u16, col_count as u16, total_w);
        tbl.rows = grid_rows;
        tbl.row_count = row_count as u16;
        tbl.col_count = col_count as u16;
        table_calc::recalculate_table(&mut tbl)?;
        Ok(tbl)
    }

    fn build_rich_paragraph(&mut self, text: &str, para_shape_id: u16) -> Paragraph {
        let base_cs = self.base_char_shape();
        let base_cs_id = intern_char_shape(&mut self.doc.doc_info, base_cs);
        self.build_rich_paragraph_with_base_cs(text, para_shape_id, base_cs_id)
    }

    fn build_rich_paragraph_with_base_cs(
        &mut self,
        text: &str,
        para_shape_id: u16,
        base_cs_id: u16,
    ) -> Paragraph {
        let mut runs: Vec<Run> = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut buf = String::new();
        let mut i = 0usize;

        let flush_buf = |buf: &mut String, runs: &mut Vec<Run>| {
            if !buf.is_empty() {
                runs.push(Run::text(base_cs_id, std::mem::take(buf)));
            }
        };

        while i < chars.len() {
            let rem: String = chars[i..].iter().collect();

            // Field {{field:name|guide}} or {{page}} / {{total_pages}}
            if rem.starts_with("{{")
                && let Some(end_rel) = rem.find("}}")
            {
                let inner = &rem[2..end_rel];
                if let Some(fspec) = inner.strip_prefix("field:") {
                    flush_buf(&mut buf, &mut runs);
                    let (name, guide) = fspec.split_once('|').unwrap_or((fspec, ""));
                    runs.push(Run::control(
                        base_cs_id,
                        InlineControl::Field(FieldControl {
                            kind: FieldKind::ClickHere,
                            name: name.trim().to_string(),
                            command: "clickhere".to_string(),
                            instruction: guide.trim().to_string(),
                            text: String::new(),
                        }),
                    ));
                    i += rem[..end_rel + 2].chars().count();
                    continue;
                } else if inner.trim() == "page" || inner.trim() == "total_pages" {
                    flush_buf(&mut buf, &mut runs);
                    runs.push(Run::control(
                        base_cs_id,
                        InlineControl::Field(FieldControl {
                            kind: FieldKind::PageNum,
                            name: inner.trim().to_string(),
                            command: inner.trim().to_string(),
                            instruction: String::new(),
                            text: "1".to_string(),
                        }),
                    ));
                    i += rem[..end_rel + 2].chars().count();
                    continue;
                }
            }

            // Inline endnote [^^text]
            if rem.starts_with("[^^")
                && let Some(end_rel) = rem.find(']')
            {
                flush_buf(&mut buf, &mut runs);
                let note_txt = rem[3..end_rel].trim().to_string();
                let num = self.next_endnote;
                self.next_endnote += 1;
                runs.push(Run::control(
                    base_cs_id,
                    InlineControl::Footnote(Box::new(FootnoteObject {
                        number: num,
                        is_endnote: true,
                        paragraphs: vec![Paragraph::from_text(note_txt)],
                    })),
                ));
                i += rem[..end_rel + 1].chars().count();
                continue;
            }

            // Inline footnote [^text]
            if rem.starts_with("[^")
                && let Some(end_rel) = rem.find(']')
            {
                flush_buf(&mut buf, &mut runs);
                let note_txt = rem[2..end_rel].trim().to_string();
                let num = self.next_footnote;
                self.next_footnote += 1;
                runs.push(Run::control(
                    base_cs_id,
                    InlineControl::Footnote(Box::new(FootnoteObject {
                        number: num,
                        is_endnote: false,
                        paragraphs: vec![Paragraph::from_text(note_txt)],
                    })),
                ));
                i += rem[..end_rel + 1].chars().count();
                continue;
            }

            // Bookmark [#id]
            if rem.starts_with("[#")
                && let Some(end_rel) = rem.find(']')
            {
                flush_buf(&mut buf, &mut runs);
                let bm_name = rem[2..end_rel].trim().to_string();
                runs.push(Run::control(
                    base_cs_id,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::Bookmark,
                        name: bm_name.clone(),
                        command: format!("bookmark:{bm_name}"),
                        instruction: String::new(),
                        text: String::new(),
                    }),
                ));
                i += rem[..end_rel + 1].chars().count();
                continue;
            }

            // Attribute span [text]{color=... bg=... size=... font=...} or Hyperlink [label](url)
            if rem.starts_with('[')
                && let Some(close_br) = rem.find(']')
            {
                let label = &rem[1..close_br];
                let after = &rem[close_br + 1..];
                if after.starts_with('{')
                    && let Some(close_curly) = after.find('}')
                {
                    flush_buf(&mut buf, &mut runs);
                    let attrs = parse_inline_attrs(&after[..=close_curly]);
                    let mut cs = self.doc.doc_info.char_shape(base_cs_id);
                    if let Some(c) = attrs.get("color").and_then(|v| parse_hex_color(v)) {
                        cs.text_color = c;
                    }
                    if let Some(bg) = attrs.get("bg").and_then(|v| parse_hex_color(v)) {
                        cs.shade_color = Some(bg);
                    }
                    if let Some(sz) = attrs.get("size").and_then(|v| parse_pt(v)) {
                        cs.base_size = HwpUnit::from_pt(sz);
                    }
                    if let Some(font) = attrs.get("font") {
                        let fid = intern_font(&mut self.doc.doc_info, font);
                        cs.font_ids = [fid; 7];
                    }
                    let cs_id = intern_char_shape(&mut self.doc.doc_info, cs);
                    runs.push(Run::text(cs_id, label));
                    i += rem[..close_br + 1 + close_curly + 1].chars().count();
                    continue;
                } else if after.starts_with('(')
                    && let Some(close_par) = after.find(')')
                {
                    flush_buf(&mut buf, &mut runs);
                    let url = after[1..close_par].trim().to_string();
                    runs.push(Run::control(
                        base_cs_id,
                        InlineControl::Field(FieldControl {
                            kind: FieldKind::Hyperlink,
                            name: url.clone(),
                            command: url,
                            instruction: String::new(),
                            text: label.to_string(),
                        }),
                    ));
                    i += rem[..close_br + 1 + close_par + 1].chars().count();
                    continue;
                }
            }

            // Inline equation $...$
            if rem.starts_with('$')
                && !rem.starts_with("$$")
                && let Some(end_rel) = rem[1..].find('$')
            {
                flush_buf(&mut buf, &mut runs);
                let eq_raw = &rem[1..1 + end_rel];
                let script = latex_to_eqedit(eq_raw.trim());
                runs.push(Run::control(
                    base_cs_id,
                    InlineControl::Equation(EquationObject::new(script)),
                ));
                i += rem[..end_rel + 2].chars().count();
                continue;
            }

            // Delimited styled spans: **bold**, ++underline++, ~~strike~~, `code`, *italic*, ^sup^, ~sub~
            if let Some((consumed_chars, inner, mod_kind)) = match_inline_style(&rem) {
                flush_buf(&mut buf, &mut runs);
                let mut cs = self.doc.doc_info.char_shape(base_cs_id);
                match mod_kind {
                    InlineStyleKind::Bold => cs.bold = true,
                    InlineStyleKind::Italic => cs.italic = true,
                    InlineStyleKind::Underline => cs.underline = UnderlineKind::Bottom,
                    InlineStyleKind::Strike => cs.strikeout = true,
                    InlineStyleKind::Code => {
                        let fid = intern_font(&mut self.doc.doc_info, "D2Coding");
                        cs.font_ids = [fid; 7];
                        cs.shade_color = Some(ColorRef::rgb(240, 240, 240));
                    }
                    InlineStyleKind::Super => cs.superscript = true,
                    InlineStyleKind::Sub => cs.subscript = true,
                }
                let cs_id = intern_char_shape(&mut self.doc.doc_info, cs);
                runs.push(Run::text(cs_id, inner));
                i += consumed_chars;
                continue;
            }

            buf.push(chars[i]);
            i += 1;
        }

        flush_buf(&mut buf, &mut runs);
        Paragraph {
            para_shape_id,
            runs,
            ..Paragraph::default()
        }
    }
}

#[derive(Clone, Copy)]
enum InlineStyleKind {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Super,
    Sub,
}

fn match_inline_style(rem: &str) -> Option<(usize, String, InlineStyleKind)> {
    for (delim, kind) in [
        ("**", InlineStyleKind::Bold),
        ("++", InlineStyleKind::Underline),
        ("~~", InlineStyleKind::Strike),
        ("`", InlineStyleKind::Code),
        ("*", InlineStyleKind::Italic),
        ("^", InlineStyleKind::Super),
        ("~", InlineStyleKind::Sub),
    ] {
        if let Some(after_open) = rem.strip_prefix(delim)
            && !after_open.is_empty()
            && !after_open.starts_with(delim)
            && let Some(close_idx) = after_open.find(delim)
            && close_idx > 0
        {
            let inner = after_open[..close_idx].to_string();
            let total_bytes = delim.len() + close_idx + delim.len();
            let consumed_chars = rem[..total_bytes].chars().count();
            return Some((consumed_chars, inner, kind));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Export to `doclang`, OTSL Tables, and Semantic DocLang XML
// ---------------------------------------------------------------------------

/// Export a [`Document`] to clean, human-readable `doclang` declarative markup.
pub fn export_doclang(doc: &Document) -> String {
    let mut out = String::new();
    let has_fm = !doc.summary.title.is_empty()
        || !doc.summary.author.is_empty()
        || !doc.summary.subject.is_empty()
        || !doc.summary.keywords.is_empty();
    if has_fm {
        out.push_str("---\n");
        if !doc.summary.title.is_empty() {
            out.push_str(&format!("title: {}\n", doc.summary.title));
        }
        if !doc.summary.author.is_empty() {
            out.push_str(&format!("author: {}\n", doc.summary.author));
        }
        if !doc.summary.subject.is_empty() {
            out.push_str(&format!("subject: {}\n", doc.summary.subject));
        }
        if !doc.summary.keywords.is_empty() {
            out.push_str(&format!("keywords: {}\n", doc.summary.keywords));
        }
        out.push_str("---\n\n");
    }

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        if s_idx > 0 {
            if sec.page_def.landscape {
                out.push_str("---sectionbreak {orientation=landscape}---\n\n");
            } else {
                out.push_str("---sectionbreak---\n\n");
            }
        }
        for h in &sec.headers {
            let apply = match h.target {
                ApplyPageTarget::Odd => "odd",
                ApplyPageTarget::Even => "even",
                ApplyPageTarget::Both => "both",
            };
            out.push_str(&format!("::: header {{apply={apply}}}\n"));
            for p in &h.paragraphs {
                out.push_str(&export_inline_runs(doc, p));
                out.push('\n');
            }
            out.push_str(":::\n\n");
        }
        for f in &sec.footers {
            let apply = match f.target {
                ApplyPageTarget::Odd => "odd",
                ApplyPageTarget::Even => "even",
                ApplyPageTarget::Both => "both",
            };
            out.push_str(&format!("::: footer {{apply={apply}}}\n"));
            for p in &f.paragraphs {
                out.push_str(&export_inline_runs(doc, p));
                out.push('\n');
            }
            out.push_str(":::\n\n");
        }

        for p in &sec.paragraphs {
            if p.page_break && p.plain_text().is_empty() {
                out.push_str("---pagebreak---\n\n");
                continue;
            }
            if p.column_break && p.plain_text().is_empty() {
                out.push_str("---columnbreak---\n\n");
                continue;
            }

            // Standalone block controls (table, display equation, chart, textbox, picture)
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(ctrl) = &p.runs[0].control
            {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        out.push_str(&export_pipe_table(doc, tbl));
                        out.push('\n');
                        continue;
                    }
                    InlineControl::Equation(eq) => {
                        out.push_str(&format!("$$\n{}\n$$\n\n", eq.script));
                        continue;
                    }
                    InlineControl::TextBox(tb) => {
                        out.push_str("::: callout\n");
                        for cp in &tb.paragraphs {
                            out.push_str(&export_inline_runs(doc, cp));
                            out.push('\n');
                        }
                        out.push_str(":::\n\n");
                        continue;
                    }
                    InlineControl::Chart(ch) => {
                        let kind = match ch.kind {
                            ChartKind::Column => "column",
                            ChartKind::Bar => "bar",
                            ChartKind::Line => "line",
                            ChartKind::Pie => "pie",
                        };
                        out.push_str("```chart\n");
                        out.push_str(&format!("type: {kind}\n"));
                        out.push_str(&format!("title: {}\n", ch.title));
                        out.push_str(&format!("categories: {}\n", ch.categories.join(", ")));
                        for ser in &ch.series {
                            let vals: Vec<String> =
                                ser.values.iter().map(|v| format!("{v}")).collect();
                            out.push_str(&format!("series: {} | {}\n", ser.name, vals.join(", ")));
                        }
                        out.push_str("```\n\n");
                        continue;
                    }
                    InlineControl::Picture(pic) => {
                        let name = doc
                            .doc_info
                            .bin_data
                            .iter()
                            .find(|b| b.id == pic.bin_item_id)
                            .map(|b| b.name.as_str())
                            .unwrap_or("image.png");
                        out.push_str(&format!(
                            "![{}]({}){{width={:.1}mm height={:.1}mm}}\n\n",
                            pic.alt_text,
                            name,
                            pic.width.to_mm(),
                            pic.height.to_mm()
                        ));
                        continue;
                    }
                    _ => {}
                }
            }

            let ps = doc.doc_info.para_shape(p.para_shape_id);
            let is_outline = ps.heading_kind == HeadingKind::Outline;
            let inline = export_inline_runs_opts(doc, p, is_outline);
            if inline.trim().is_empty() {
                continue;
            }
            match ps.heading_kind {
                HeadingKind::Outline => {
                    let hashes = "#".repeat((ps.heading_level as usize + 1).clamp(1, 6));
                    out.push_str(&format!("{hashes} {inline}\n\n"));
                }
                HeadingKind::Bullet => {
                    let indent = "  ".repeat(ps.heading_level as usize);
                    out.push_str(&format!("{indent}- {inline}\n"));
                }
                HeadingKind::Number => {
                    let indent = "  ".repeat(ps.heading_level as usize);
                    out.push_str(&format!("{indent}1. {inline}\n"));
                }
                HeadingKind::None => {
                    out.push_str(&format!("{inline}\n\n"));
                }
            }
        }
    }

    out
}

fn export_inline_runs(doc: &Document, p: &Paragraph) -> String {
    export_inline_runs_opts(doc, p, false)
}

fn export_inline_runs_opts(doc: &Document, p: &Paragraph, suppress_bold: bool) -> String {
    let mut out = String::new();
    for run in &p.runs {
        if !run.text.is_empty() {
            let cs = doc.doc_info.char_shape(run.char_shape_id);
            let mut txt = run.text.clone();
            if cs.strikeout {
                txt = format!("~~{txt}~~");
            }
            if cs.underline != UnderlineKind::None {
                txt = format!("++{txt}++");
            }
            if cs.italic {
                txt = format!("*{txt}*");
            }
            if cs.bold && !suppress_bold {
                txt = format!("**{txt}**");
            }
            if cs.superscript {
                txt = format!("^{txt}^");
            }
            if cs.subscript {
                txt = format!("~{txt}~");
            }
            out.push_str(&txt);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Field(f) => match f.kind {
                    FieldKind::Hyperlink => {
                        out.push_str(&format!("[{}]({})", f.text, f.command));
                    }
                    FieldKind::Bookmark => {
                        out.push_str(&format!("[#{}]", f.name));
                    }
                    FieldKind::ClickHere => {
                        if !f.text.is_empty() {
                            out.push_str(&f.text);
                        } else {
                            out.push_str(&format!("{{{{field:{}|{}}}}}", f.name, f.instruction));
                        }
                    }
                    FieldKind::PageNum => {
                        out.push_str("{{page}}");
                    }
                    _ => out.push_str(&f.text),
                },
                InlineControl::Equation(eq) => {
                    out.push_str(&format!("${}$", eq.script));
                }
                InlineControl::Footnote(fn_obj) => {
                    let content = fn_obj
                        .paragraphs
                        .iter()
                        .map(Paragraph::plain_text)
                        .collect::<Vec<_>>()
                        .join(" ");
                    if fn_obj.is_endnote {
                        out.push_str(&format!("[^{content}]").replacen("[^", "[^^", 1));
                    } else {
                        out.push_str(&format!("[^{content}]"));
                    }
                }
                InlineControl::Tab => out.push('\t'),
                InlineControl::LineBreak => out.push('\n'),
                _ => {}
            }
        }
    }
    out
}

fn export_pipe_table(doc: &Document, tbl: &Table) -> String {
    let mut out = String::new();
    let cols = usize::from(tbl.col_count.max(1));
    let rows = tbl.rows.len();
    // Build a dense display matrix showing `||` for horizontal spans and `^^` for vertical spans.
    let mut grid: Vec<Vec<String>> = vec![vec![String::new(); cols]; rows];
    for (r_idx, row) in tbl.rows.iter().enumerate() {
        for cell in &row.cells {
            let c0 = usize::from(cell.col);
            if r_idx >= rows || c0 >= cols {
                continue;
            }
            let content = if let Some(formula) = &cell.formula {
                formula.clone()
            } else {
                cell.paragraphs
                    .iter()
                    .map(|p| export_inline_runs(doc, p))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            grid[r_idx][c0] = content.replace('|', "\\|");
            let rs = usize::from(cell.row_span.max(1));
            let cs = usize::from(cell.col_span.max(1));
            for dr in 0..rs {
                for dc in 0..cs {
                    if dr == 0 && dc == 0 {
                        continue;
                    }
                    if r_idx + dr < rows && c0 + dc < cols {
                        grid[r_idx + dr][c0 + dc] = if dr == 0 {
                            "||".to_string()
                        } else {
                            "^^".to_string()
                        };
                    }
                }
            }
        }
    }

    for (r_idx, row) in grid.iter().enumerate() {
        out.push('|');
        for cell_txt in row {
            out.push(' ');
            out.push_str(cell_txt);
            out.push_str(" |");
        }
        out.push('\n');
        if r_idx == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out
}

/// Export all tables in `doc` (including nested tables) into OTSL (Optimized Table Structure Language)
/// strings (`<otsl><fcel>...<ecel><lcel><ucel><xcel><nl></otsl>`) for LLM/AI document pipelines.
pub fn export_otsl_tables(doc: &Document) -> Vec<String> {
    let mut out = Vec::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            collect_otsl_in_para(p, &mut out);
        }
    }
    out
}

fn collect_otsl_in_para(p: &Paragraph, out: &mut Vec<String>) {
    for run in &p.runs {
        if let Some(InlineControl::Table(tbl)) = &run.control {
            out.push(table_to_otsl(tbl));
            for row in &tbl.rows {
                for cell in &row.cells {
                    for cp in &cell.paragraphs {
                        collect_otsl_in_para(cp, out);
                    }
                }
            }
        }
    }
}

/// Encode a single [`Table`] into OTSL markup (`<fcel>`, `<ecel>`, `<lcel>`, `<ucel>`, `<xcel>`, `<nl>`).
pub fn table_to_otsl(tbl: &Table) -> String {
    let rows = tbl.rows.len();
    let cols = usize::from(tbl.col_count.max(1));
    #[derive(Clone)]
    enum OtslCell {
        Empty,
        Filled(String),
        LeftSpan,
        UpSpan,
        CrossSpan,
    }
    let mut grid = vec![vec![OtslCell::Empty; cols]; rows];

    for (r_idx, row) in tbl.rows.iter().enumerate() {
        for cell in &row.cells {
            let c0 = usize::from(cell.col);
            if r_idx >= rows || c0 >= cols {
                continue;
            }
            let text = cell.plain_text().trim().replace('\n', " ");
            grid[r_idx][c0] = if text.is_empty() {
                OtslCell::Empty
            } else {
                OtslCell::Filled(text)
            };
            let rs = usize::from(cell.row_span.max(1));
            let cs = usize::from(cell.col_span.max(1));
            for dr in 0..rs {
                for dc in 0..cs {
                    if dr == 0 && dc == 0 {
                        continue;
                    }
                    if r_idx + dr < rows && c0 + dc < cols {
                        grid[r_idx + dr][c0 + dc] = match (dr > 0, dc > 0) {
                            (false, true) => OtslCell::LeftSpan,
                            (true, false) => OtslCell::UpSpan,
                            (true, true) => OtslCell::CrossSpan,
                            (false, false) => unreachable!(),
                        };
                    }
                }
            }
        }
    }

    let mut out = String::from("<otsl>");
    for row in &grid {
        for slot in row {
            match slot {
                OtslCell::Filled(txt) => {
                    out.push_str("<fcel>");
                    out.push_str(&xml_escape(txt));
                }
                OtslCell::Empty => out.push_str("<ecel>"),
                OtslCell::LeftSpan => out.push_str("<lcel>"),
                OtslCell::UpSpan => out.push_str("<ucel>"),
                OtslCell::CrossSpan => out.push_str("<xcel>"),
            }
        }
        out.push_str("<nl>");
    }
    out.push_str("</otsl>");
    out
}

/// Export a semantic DocLang XML representation (with embedded OTSL tables) and [`DocLangLossReport`].
pub fn export_doclang_xml(doc: &Document) -> (String, DocLangLossReport) {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<doclang>\n");
    let mut loss = DocLangLossReport::default();

    xml.push_str(&format!(
        "  <meta title=\"{}\" author=\"{}\"/>\n",
        xml_escape(&doc.summary.title),
        xml_escape(&doc.summary.author)
    ));

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        loss.omitted_master_pages += sec.master_pages.len();
        xml.push_str(&format!("  <section index=\"{s_idx}\">\n"));
        for p in &sec.paragraphs {
            for r in &p.runs {
                if let Some(ctrl) = &r.control {
                    match ctrl {
                        InlineControl::Table(tbl) => {
                            xml.push_str("    <table>");
                            xml.push_str(&table_to_otsl(tbl));
                            xml.push_str("</table>\n");
                        }
                        InlineControl::Equation(eq) => {
                            xml.push_str(&format!(
                                "    <equation>{}</equation>\n",
                                xml_escape(&eq.script)
                            ));
                        }
                        InlineControl::Shape(_) => {
                            loss.omitted_shapes += 1;
                        }
                        InlineControl::Emf(_) => {
                            loss.omitted_emfs += 1;
                        }
                        _ => {}
                    }
                }
            }
            let txt = p.plain_text();
            if !txt.trim().is_empty() {
                xml.push_str(&format!("    <p>{}</p>\n", xml_escape(&txt)));
            }
        }
        xml.push_str("  </section>\n");
    }

    xml.push_str("</doclang>\n");
    if loss.omitted_shapes > 0 {
        loss.notes
            .push(format!("Omitted {} drawing shape(s)", loss.omitted_shapes));
    }
    if loss.omitted_emfs > 0 {
        loss.notes
            .push(format!("Omitted {} EMF object(s)", loss.omitted_emfs));
    }
    (xml, loss)
}

// ---------------------------------------------------------------------------
// Parsing Utilities: Frontmatter, Templates, LaTeX->eqedit, Charts, Attributes
// ---------------------------------------------------------------------------

fn split_frontmatter(src: &str) -> (Option<&str>, &str) {
    let trimmed = src.trim_start_matches('\u{feff}');
    if let Some(after_open) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
        && let Some(end_idx) = after_open.find("\n---")
    {
        let fm = &after_open[..end_idx];
        let rest_start = end_idx + 4;
        let rest = after_open[rest_start..]
            .strip_prefix('\r')
            .unwrap_or(&after_open[rest_start..]);
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        return (Some(fm), rest);
    }
    (None, trimmed)
}

fn apply_frontmatter(
    doc: &mut Document,
    fm: &str,
    vars: &mut BTreeMap<String, String>,
    default_font_id: &mut Option<u16>,
    default_font_size_pt: &mut f64,
    default_line_spacing: &mut i32,
) {
    let mut in_vars = false;
    for line in fm.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if in_vars && (line.starts_with("  ") || line.starts_with('\t')) {
            if let Some((k, v)) = trimmed.split_once(':') {
                vars.insert(k.trim().to_string(), unquote(v.trim()));
            }
            continue;
        }
        in_vars = false;
        let Some((k, v_raw)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = unquote(v_raw.trim());
        match key.as_str() {
            "title" => doc.summary.title = val,
            "author" => doc.summary.author = val,
            "subject" => doc.summary.subject = val,
            "keywords" => doc.summary.keywords = val,
            "page" => {
                let upper = val.to_ascii_uppercase();
                if upper == "LETTER" {
                    doc.sections[0].page_def.width = HwpUnit::from_mm(215.9);
                    doc.sections[0].page_def.height = HwpUnit::from_mm(279.4);
                } else if upper == "A4" {
                    doc.sections[0].page_def.width = HwpUnit::A4_WIDTH;
                    doc.sections[0].page_def.height = HwpUnit::A4_HEIGHT;
                } else if let Some((w_s, h_s)) = upper.split_once('X')
                    && let (Some(w), Some(h)) = (parse_mm(w_s), parse_mm(h_s))
                {
                    doc.sections[0].page_def.width = HwpUnit::from_mm(w);
                    doc.sections[0].page_def.height = HwpUnit::from_mm(h);
                }
            }
            "orientation" => {
                doc.sections[0].page_def.landscape = val.eq_ignore_ascii_case("landscape");
            }
            "margins" => {
                let nums: Vec<f64> = val.split_whitespace().filter_map(parse_mm).collect();
                if nums.len() == 4 {
                    doc.sections[0].page_def.margins.top = HwpUnit::from_mm(nums[0]);
                    doc.sections[0].page_def.margins.right = HwpUnit::from_mm(nums[1]);
                    doc.sections[0].page_def.margins.bottom = HwpUnit::from_mm(nums[2]);
                    doc.sections[0].page_def.margins.left = HwpUnit::from_mm(nums[3]);
                }
            }
            "font" => {
                *default_font_id = Some(intern_font(&mut doc.doc_info, &val));
            }
            "font_size" => {
                if let Some(pt) = parse_pt(&val) {
                    *default_font_size_pt = pt;
                }
            }
            "line_spacing" => {
                if let Ok(ls) = val.trim_end_matches('%').parse::<i32>() {
                    *default_line_spacing = ls.max(80);
                }
            }
            "columns" => {
                if let Ok(c) = val.parse::<u16>() {
                    doc.sections[0].column_def.count = c.max(1);
                }
            }
            "vars" => {
                in_vars = true;
            }
            _ => {}
        }
    }
}

fn interpolate_template(src: &str, vars: &BTreeMap<String, String>) -> String {
    // Pass 1: expand {{#each key}} ... {{/each}} blocks.
    let mut after_each = String::new();
    let mut rest = src;
    while let Some(open_idx) = rest.find("{{#each ") {
        after_each.push_str(&rest[..open_idx]);
        let after_tag = &rest[open_idx + 8..];
        let Some(close_tag) = after_tag.find("}}") else {
            after_each.push_str(&rest[open_idx..]);
            rest = "";
            break;
        };
        let key = after_tag[..close_tag].trim();
        let body_start = &after_tag[close_tag + 2..];
        let Some(end_each) = body_start.find("{{/each}}") else {
            after_each.push_str(&rest[open_idx..]);
            rest = "";
            break;
        };
        let block_body = &body_start[..end_each];
        if let Some(raw_list) = vars.get(key) {
            for item in raw_list
                .split([';', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                after_each.push_str(&block_body.replace("{{this}}", item));
            }
        }
        rest = &body_start[end_each + 9..];
    }
    after_each.push_str(rest);

    // Pass 2: replace {{var}} tokens (leaving {{field:...}}, {{page}}, {{total_pages}} intact).
    let mut out = String::with_capacity(after_each.len());
    let mut cursor = after_each.as_str();
    while let Some(start) = cursor.find("{{") {
        out.push_str(&cursor[..start]);
        let tail = &cursor[start + 2..];
        let Some(end) = tail.find("}}") else {
            out.push_str(&cursor[start..]);
            cursor = "";
            break;
        };
        let token = tail[..end].trim();
        if token.starts_with("field:") || token == "page" || token == "total_pages" {
            out.push_str(&cursor[start..start + 2 + end + 2]);
        } else if let Some(val) = vars.get(token) {
            out.push_str(val);
        } else {
            out.push_str(&cursor[start..start + 2 + end + 2]);
        }
        cursor = &tail[end + 2..];
    }
    out.push_str(cursor);
    out
}

fn collect_display_equation(lines: &[&str], start: usize) -> (String, usize) {
    let first = lines[start].trim();
    if first.len() >= 4 && first.ends_with("$$") {
        return (first[2..first.len() - 2].to_string(), start + 1);
    }
    let mut eq = String::new();
    let tail = first.strip_prefix("$$").unwrap_or("").trim();
    if !tail.is_empty() {
        eq.push_str(tail);
    }
    let mut i = start + 1;
    while i < lines.len() {
        let lt = lines[i].trim();
        if let Some(before_end) = lt.strip_suffix("$$") {
            if !before_end.is_empty() {
                if !eq.is_empty() {
                    eq.push(' ');
                }
                eq.push_str(before_end.trim());
            }
            return (eq, i + 1);
        }
        if !eq.is_empty() {
            eq.push(' ');
        }
        eq.push_str(lt);
        i += 1;
    }
    (eq, i)
}

/// Lightweight LaTeX → Hancom `eqedit` translator for common math constructs.
pub fn latex_to_eqedit(input: &str) -> String {
    let mut s = input.to_string();
    // \frac{a}{b} -> {a} over {b}
    while let Some(pos) = s.find("\\frac{") {
        let after = &s[pos + 6..];
        if let Some((num, rest1)) = extract_braced(after)
            && let Some(after_open2) = rest1.strip_prefix('{')
            && let Some((den, rest2)) = extract_braced(after_open2)
        {
            s = format!("{}{{{num}}} over {{{den}}}{rest2}", &s[..pos]);
            continue;
        }
        break;
    }
    for (tex, eq) in [
        ("\\sqrt", "sqrt"),
        ("\\sum", "sum"),
        ("\\int", "int"),
        ("\\prod", "prod"),
        ("\\lim", "lim"),
        ("\\pm", "+-"),
        ("\\times", "times"),
        ("\\cdot", "cdot"),
        ("\\leq", "<="),
        ("\\geq", ">="),
        ("\\neq", "!="),
        ("\\infty", "inf"),
        ("\\alpha", "alpha"),
        ("\\beta", "beta"),
        ("\\gamma", "gamma"),
        ("\\delta", "delta"),
        ("\\theta", "theta"),
        ("\\lambda", "lambda"),
        ("\\pi", "pi"),
        ("\\sigma", "sigma"),
        ("\\omega", "omega"),
    ] {
        s = s.replace(tex, eq);
    }
    s
}

fn extract_braced(s: &str) -> Option<(String, &str)> {
    let mut depth = 1usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some((s[..idx].to_string(), &s[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_chart_block(lines: &[&str]) -> ChartObject {
    let mut title = String::new();
    let mut kind = ChartKind::Column;
    let mut categories = Vec::new();
    let mut series = Vec::new();
    let mut width_mm = 120.0;
    let mut height_mm = 70.0;

    for line in lines {
        let t = line.trim();
        if let Some((k, v)) = t.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "type" => {
                    kind = match val.to_ascii_lowercase().as_str() {
                        "bar" => ChartKind::Bar,
                        "line" => ChartKind::Line,
                        "pie" => ChartKind::Pie,
                        _ => ChartKind::Column,
                    };
                }
                "title" => title = unquote(val),
                "width" => {
                    if let Some(w) = parse_mm(val) {
                        width_mm = w;
                    }
                }
                "height" => {
                    if let Some(h) = parse_mm(val) {
                        height_mm = h;
                    }
                }
                "categories" => {
                    categories = val
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                }
                "series" => {
                    if let Some((sname, vals_str)) = val.split_once('|') {
                        let values: Vec<f64> = vals_str
                            .split(',')
                            .filter_map(|n| n.trim().parse::<f64>().ok())
                            .collect();
                        series.push(ChartSeries {
                            name: sname.trim().to_string(),
                            values,
                            color: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    ChartObject {
        title,
        kind,
        categories,
        series,
        width: HwpUnit::from_mm(width_mm),
        height: HwpUnit::from_mm(height_mm),
    }
}

fn parse_heading_line(line: &str) -> Option<(u8, &str)> {
    let hashes = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if let Some(after_sp) = rest.strip_prefix(' ') {
            return Some((hashes as u8, after_sp.trim()));
        }
    }
    None
}

fn parse_list_line(raw_line: &str) -> Option<(bool, u8, &str)> {
    let leading_spaces = raw_line.chars().take_while(|&c| c == ' ').count();
    let level = (leading_spaces / 2).min(9) as u8;
    let trimmed = raw_line.trim_start();
    if let Some(rest) = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
    {
        return Some((false, level, rest.trim()));
    }
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let after = &trimmed[digits..];
        if let Some(rest) = after.strip_prefix(". ") {
            return Some((true, level, rest.trim()));
        }
    }
    None
}

fn split_pipe_cells(line: &str) -> Vec<String> {
    let inner = line
        .trim()
        .strip_prefix('|')
        .unwrap_or(line)
        .strip_suffix('|')
        .unwrap_or(line);
    // Split on unescaped `|`, preserving `||` as a distinct merge cell token!
    let mut cells = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() && chars[i + 1] == '|' {
            cur.push('|');
            i += 2;
        } else if chars[i] == '|' {
            // If `||` appears inside a cell (i.e. `| || |`), keep it as content rather than splitting.
            if cur.trim().is_empty()
                && i + 1 < chars.len()
                && chars[i + 1] == '|'
                && (i + 2 >= chars.len() || chars[i + 2].is_whitespace())
            {
                cur.push_str("||");
                i += 2;
            } else {
                cells.push(cur.trim().to_string());
                cur.clear();
                i += 1;
            }
        } else {
            cur.push(chars[i]);
            i += 1;
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn is_separator_cell(cell: &str) -> bool {
    let t = cell.trim();
    !t.is_empty() && t.contains('-') && t.chars().all(|c| c == '-' || c == ':' || c == ' ')
}

fn split_trailing_attrs(s: &str) -> (&str, BTreeMap<String, String>) {
    if let Some(open) = s.rfind('{')
        && s.ends_with('}')
    {
        let attrs = parse_inline_attrs(&s[open..]);
        if !attrs.is_empty() {
            return (s[..open].trim(), attrs);
        }
    }
    (s, BTreeMap::new())
}

fn parse_inline_attrs(s: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(open) = s.find('{') else {
        return map;
    };
    let Some(close) = s[open..].find('}') else {
        return map;
    };
    let inner = &s[open + 1..open + close];
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let k_start = i;
        while i < chars.len() && chars[i] != '=' && !chars[i].is_whitespace() {
            i += 1;
        }
        let key: String = chars[k_start..i].iter().collect();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() || chars[i] != '=' {
            continue;
        }
        i += 1; // '='
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        let val = if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
            let quote = chars[i];
            i += 1;
            let v_start = i;
            while i < chars.len() && chars[i] != quote {
                i += 1;
            }
            let v: String = chars[v_start..i].iter().collect();
            if i < chars.len() {
                i += 1;
            }
            v
        } else {
            let v_start = i;
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            chars[v_start..i].iter().collect()
        };
        if !key.is_empty() {
            map.insert(key.to_ascii_lowercase(), val);
        }
    }
    map
}

fn parse_hex_color(s: &str) -> Option<ColorRef> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() == 6 {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(ColorRef::rgb(r, g, b))
    } else if hex.len() == 3 {
        let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
        let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
        let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
        Some(ColorRef::rgb(r, g, b))
    } else {
        None
    }
}

fn parse_mm(s: &str) -> Option<f64> {
    let lower = s.trim().to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix("mm") {
        num.trim().parse::<f64>().ok()
    } else if let Some(num) = lower.strip_suffix("cm") {
        num.trim().parse::<f64>().ok().map(|v| v * 10.0)
    } else if let Some(num) = lower.strip_suffix("pt") {
        num.trim().parse::<f64>().ok().map(|v| v * 0.352778)
    } else {
        lower.parse::<f64>().ok()
    }
}

fn parse_pt(s: &str) -> Option<f64> {
    s.trim()
        .to_ascii_lowercase()
        .trim_end_matches("pt")
        .trim()
        .parse::<f64>()
        .ok()
}

fn unquote(s: &str) -> String {
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn decode_simple_base64(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let vals: Vec<u8> = input
        .bytes()
        .filter_map(|b| match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        })
        .collect();
    for chunk in vals.chunks(4) {
        if chunk.len() >= 2 {
            out.push((chunk[0] << 2) | (chunk[1] >> 4));
        }
        if chunk.len() >= 3 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
        }
        if chunk.len() >= 4 {
            out.push((chunk[2] << 6) | chunk[3]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_doclang_full_feature_document_and_export_roundtrip() {
        let src = r#"---
title: 분기 보고서
author: {{author}}
page: A4
orientation: portrait
font: 함초롬돋움
font_size: 11pt
---

::: header {apply=both}
기밀 등급: 대외비
:::

# 1. 개요

본 문서는 **굵게**, *기울임*, ++밑줄++, ~~취소선~~, `코드`, [파란글씨]{color=#0044CC size=12pt}를 포함합니다.
참고 링크: [공식 사이트](https://example.org) [#sec1] 각주[^첫 번째 각주]

- 첫 번째 항목
  - 중첩 항목
1. 번호 항목

| 항목 | 수량 | 금액 |
| :--- | ---: | ---: |
| 서버 | 2 | 100 |
| 라이선스 | 3 | 200 |
| 합계 {header=false bg=#EEF} | =SUM(ABOVE) | =SUM(ABOVE) |

$$\frac{a + b}{2}$$

```chart
type: column
title: 분기 매출
categories: Q1, Q2, Q3
series: 매출 | 10, 20, 30
```

::: callout {title="주의" bg=#F4F8FC}
중요 안내 문구입니다.
:::

![로고](logo.png){width=40mm height=20mm}

---pagebreak---

::: footer {apply=both}
페이지 {{page}}
:::
"#;

        let mut vars = BTreeMap::new();
        vars.insert("author".to_string(), "김철수".to_string());

        let doc = parse_doclang_with_vars(src, &vars).unwrap();
        assert_eq!(doc.summary.title, "분기 보고서");
        assert_eq!(doc.summary.author, "김철수");
        assert_eq!(doc.sections[0].headers.len(), 1);
        assert_eq!(doc.sections[0].footers.len(), 1);

        // Verify formula evaluation in parsed pipe table
        let tbl = doc.sections[0]
            .paragraphs
            .iter()
            .find_map(|p| p.tables().next())
            .expect("table should exist");
        assert_eq!(tbl.cell(3, 1).unwrap().plain_text(), "5");
        assert_eq!(tbl.cell(3, 2).unwrap().plain_text(), "300");

        // Verify equation LaTeX -> eqedit conversion
        let has_eq = doc.sections[0].paragraphs.iter().any(|p| {
            p.runs.iter().any(|r| {
                matches!(&r.control, Some(InlineControl::Equation(e)) if e.script.contains("over"))
            })
        });
        assert!(has_eq);

        // Verify export_doclang round-trip & OTSL table export
        let exported = export_doclang(&doc);
        assert!(exported.contains("title: 분기 보고서"));
        assert!(exported.contains("# 1. 개요"));
        assert!(exported.contains("=SUM(ABOVE)"));

        let otsl = export_otsl_tables(&doc);
        assert_eq!(otsl.len(), 1);
        assert!(otsl[0].starts_with("<otsl><fcel>항목"));
        assert!(otsl[0].ends_with("<nl></otsl>"));

        let (xml, _loss) = export_doclang_xml(&doc);
        assert!(xml.contains("<doclang>"));
        assert!(xml.contains("<otsl>"));
    }

    #[test]
    fn otsl_encodes_colspan_and_rowspan_correctly() {
        let src = r#"
| A | || |
| --- | --- |
| B | C |
| ^^ | D |
"#;
        let doc = parse_doclang(src).unwrap();
        let otsl = export_otsl_tables(&doc);
        assert_eq!(otsl.len(), 1);
        assert_eq!(
            otsl[0],
            "<otsl><fcel>A<lcel><nl><fcel>B<fcel>C<nl><ucel><fcel>D<nl></otsl>"
        );
    }

    #[test]
    fn template_each_loop_expands_blocks() {
        let src = "목록:\n{{#each items}}- {{this}}\n{{/each}}";
        let mut vars = BTreeMap::new();
        vars.insert("items".to_string(), "사과;배;감".to_string());
        let doc = parse_doclang_with_vars(src, &vars).unwrap();
        let text = crate::document_core::queries::query_plain_text(&doc);
        assert!(text.contains("사과"));
        assert!(text.contains("배"));
        assert!(text.contains("감"));
    }
}

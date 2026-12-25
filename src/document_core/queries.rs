use crate::error::Result;
use crate::model::{Document, DocumentFormat, InlineControl, Paragraph};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentInfo {
    pub format: DocumentFormat,
    pub version: String,
    pub title: String,
    pub author: String,
    pub section_count: usize,
    pub paragraph_count: usize,
    pub table_count: usize,
    pub equation_count: usize,
    pub field_count: usize,
    pub font_names: Vec<String>,
    pub page_width_mm: f64,
    pub page_height_mm: f64,
    pub unsupported_elements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub section: usize,
    pub paragraph: usize,
    pub location: String,
    pub table_cell: Option<(usize, usize, usize)>,
    pub char_offset: usize,
    pub snippet: String,
}

pub fn query_info(doc: &Document) -> DocumentInfo {
    let mut para_count = 0usize;
    let mut tbl_count = 0usize;
    let mut eq_count = 0usize;
    let mut field_count = 0usize;

    for sec in &doc.sections {
        for p in &sec.paragraphs {
            para_count += 1;
            count_para_controls(p, &mut tbl_count, &mut eq_count, &mut field_count);
        }
    }

    let (w_mm, h_mm) = doc
        .sections
        .first()
        .map(|s| {
            (
                (s.page_def.effective_width().to_mm() * 10.0).round() / 10.0,
                (s.page_def.effective_height().to_mm() * 10.0).round() / 10.0,
            )
        })
        .unwrap_or((210.0, 297.0));

    DocumentInfo {
        format: doc.format,
        version: doc.version.to_string(),
        title: doc.summary.title.clone(),
        author: doc.summary.author.clone(),
        section_count: doc.sections.len(),
        paragraph_count: para_count,
        table_count: tbl_count,
        equation_count: eq_count,
        field_count,
        font_names: doc.doc_info.fonts.iter().map(|f| f.name.clone()).collect(),
        page_width_mm: w_mm,
        page_height_mm: h_mm,
        unsupported_elements: doc.unsupported_elements.clone(),
    }
}

fn count_para_controls(
    p: &Paragraph,
    tbl_count: &mut usize,
    eq_count: &mut usize,
    field_count: &mut usize,
) {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Table(tbl)) => {
                *tbl_count += 1;
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            count_para_controls(cp, tbl_count, eq_count, field_count);
                        }
                    }
                }
            }
            Some(InlineControl::Equation(_)) => *eq_count += 1,
            Some(InlineControl::Field(_)) => *field_count += 1,
            _ => {}
        }
    }
}

pub fn query_search(doc: &Document, needle: &str) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    if needle.is_empty() {
        return hits;
    }
    let needle_lower = needle.to_lowercase();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let txt = p.plain_text();
            if let Some(byte_pos) = txt.to_lowercase().find(&needle_lower) {
                let char_offset = txt[..byte_pos].chars().count();
                hits.push(SearchHit {
                    section: s_idx,
                    paragraph: p_idx,
                    location: format!("s{s_idx}:pi={p_idx}"),
                    table_cell: None,
                    char_offset,
                    snippet: txt.clone(),
                });
            }
            for (t_idx, tbl) in p.tables().enumerate() {
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        let ctxt = cell.plain_text();
                        if let Some(byte_pos) = ctxt.to_lowercase().find(&needle_lower) {
                            let char_offset = ctxt[..byte_pos].chars().count();
                            hits.push(SearchHit {
                                section: s_idx,
                                paragraph: p_idx,
                                location: format!(
                                    "s{s_idx}:pi={p_idx}:tbl={t_idx}:r{r_idx}c{c_idx}"
                                ),
                                table_cell: Some((t_idx, r_idx, c_idx)),
                                char_offset,
                                snippet: ctxt,
                            });
                        }
                    }
                }
            }
        }
    }
    hits
}

pub fn query_field_list(doc: &Document) -> Vec<String> {
    let mut names = Vec::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            collect_fields(p, &mut names);
        }
    }
    names
}

fn collect_fields(p: &Paragraph, out: &mut Vec<String>) {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Field(f)) => {
                if !f.name.is_empty() {
                    out.push(f.name.clone());
                } else if !f.command.is_empty() {
                    out.push(f.command.clone());
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            collect_fields(cp, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn query_field_text(doc: &Document, name: &str) -> Option<String> {
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            if let Some(val) = find_field_text(p, name) {
                return Some(val);
            }
        }
    }
    None
}

fn find_field_text(p: &Paragraph, name: &str) -> Option<String> {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Field(f)) if f.name == name || f.command == name => {
                return Some(f.text.clone());
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            if let Some(v) = find_field_text(cp, name) {
                                return Some(v);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

pub fn query_plain_text(doc: &Document) -> String {
    let mut lines = Vec::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            let t = p.plain_text();
            if !t.is_empty() {
                lines.push(t);
            }
            for tbl in p.tables() {
                for row in &tbl.rows {
                    let row_line = row
                        .cells
                        .iter()
                        .map(|c| c.plain_text().replace('\n', " "))
                        .collect::<Vec<_>>()
                        .join("\t");
                    lines.push(row_line);
                }
            }
        }
    }
    lines.join("\n")
}

pub fn query_markdown(doc: &Document) -> String {
    let mut md = String::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            let txt = p.plain_text();
            if !txt.trim().is_empty() {
                md.push_str(&txt);
                md.push_str("\n\n");
            }
            for tbl in p.tables() {
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    md.push('|');
                    for cell in &row.cells {
                        md.push(' ');
                        md.push_str(&cell.plain_text().replace('\n', " "));
                        md.push_str(" |");
                    }
                    md.push('\n');
                    if r_idx == 0 {
                        md.push('|');
                        for _ in &row.cells {
                            md.push_str(" --- |");
                        }
                        md.push('\n');
                    }
                }
                md.push('\n');
            }
        }
    }
    md
}

pub fn query_dump_ir(
    doc: &Document,
    section_filter: Option<usize>,
    para_filter: Option<usize>,
) -> Result<String> {
    if let (Some(s), Some(p)) = (section_filter, para_filter) {
        let target = doc.sections.get(s).and_then(|sec| sec.paragraphs.get(p));
        Ok(serde_json::to_string_pretty(&target)?)
    } else if let Some(s) = section_filter {
        let target = doc.sections.get(s);
        Ok(serde_json::to_string_pretty(&target)?)
    } else {
        Ok(serde_json::to_string_pretty(doc)?)
    }
}

/// Export semantic HTML representation of the document (with optional inline CSS).
pub fn query_html(doc: &Document, include_css: bool) -> String {
    let mut html = String::new();
    if include_css {
        html.push_str(
            r#"<!DOCTYPE html>
<html lang="ko">
<head>
<meta charset="UTF-8">
<style>
  body { font-family: 'Noto Serif KR', 'Noto Sans KR', serif; max-width: 820px; margin: 24px auto; padding: 24px; color: #111; line-height: 1.6; }
  table { border-collapse: collapse; width: 100%; margin: 12px 0; }
  th, td { border: 1px solid #333; padding: 6px 8px; }
  th { background: #f0f4f8; font-weight: 600; }
  .hwp2x-field { background: #fff9db; padding: 0 2px; border-bottom: 1px dotted #b08900; }
  .hwp2x-equation { font-family: 'STIX Two Math', serif; font-style: italic; text-align: center; margin: 8px 0; }
  .hwp2x-textbox { border: 1px solid #555; padding: 8px; margin: 8px 0; background: #fafafa; }
</style>
</head>
<body>
"#,
        );
    }

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        html.push_str(&format!("<section data-section=\"{s_idx}\">\n"));
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            let align = match ps.alignment {
                crate::model::Alignment::Center => "center",
                crate::model::Alignment::Right => "right",
                crate::model::Alignment::Left => "left",
                _ => "justify",
            };
            html.push_str(&format!(
                "  <p data-para=\"{p_idx}\" style=\"text-align:{align}\">"
            ));
            for run in &p.runs {
                let cs = doc.doc_info.char_shape(run.char_shape_id);
                if !run.text.is_empty() {
                    let mut style = format!(
                        "font-size:{:.1}pt;color:{};",
                        cs.base_size.to_pt(),
                        cs.text_color.to_css_hex()
                    );
                    if cs.bold {
                        style.push_str("font-weight:bold;");
                    }
                    if cs.italic {
                        style.push_str("font-style:italic;");
                    }
                    html.push_str(&format!(
                        "<span style=\"{style}\">{}</span>",
                        crate::serializer::hwpx::xml_esc(&run.text)
                    ));
                }
                if let Some(ctrl) = &run.control {
                    match ctrl {
                        InlineControl::Field(f) => {
                            html.push_str(&format!(
                                "<span class=\"hwp2x-field\" data-field=\"{}\">{}</span>",
                                crate::serializer::hwpx::xml_esc(&f.name),
                                crate::serializer::hwpx::xml_esc(&f.text)
                            ));
                        }
                        InlineControl::Equation(eq) => {
                            html.push_str(&format!(
                                "<div class=\"hwp2x-equation\">{}</div>",
                                crate::serializer::hwpx::xml_esc(&eq.script)
                            ));
                        }
                        InlineControl::TextBox(tb) => {
                            html.push_str("<div class=\"hwp2x-textbox\">");
                            for cp in &tb.paragraphs {
                                html.push_str(&format!(
                                    "<p>{}</p>",
                                    crate::serializer::hwpx::xml_esc(&cp.plain_text())
                                ));
                            }
                            html.push_str("</div>");
                        }
                        InlineControl::Table(tbl) => {
                            html.push_str("<table>");
                            for row in &tbl.rows {
                                html.push_str("<tr>");
                                for cell in &row.cells {
                                    let tag = if cell.is_header { "th" } else { "td" };
                                    html.push_str(&format!(
                                        "<{tag} colspan=\"{}\" rowspan=\"{}\">{}</{tag}>",
                                        cell.col_span,
                                        cell.row_span,
                                        crate::serializer::hwpx::xml_esc(&cell.plain_text())
                                    ));
                                }
                                html.push_str("</tr>");
                            }
                            html.push_str("</table>");
                        }
                        _ => {}
                    }
                }
            }
            html.push_str("</p>\n");
        }
        html.push_str("</section>\n");
    }

    if include_css {
        html.push_str("</body>\n</html>\n");
    }
    html
}

/// Kind of structural difference detected between two documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffKind {
    Added,
    Removed,
    Modified,
}

/// Change in top-level document summary metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataChange {
    pub field: String,
    pub before: String,
    pub after: String,
}

/// Structural difference for a paragraph at `(section, paragraph)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParagraphDiff {
    pub section: usize,
    pub paragraph: usize,
    pub kind: DiffKind,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Structural difference for a table cell at `(section, paragraph, table_index, row, col)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCellDiff {
    pub section: usize,
    pub paragraph: usize,
    pub table_index: usize,
    pub row: usize,
    pub col: usize,
    pub kind: DiffKind,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Structural difference for a named document field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDiff {
    pub name: String,
    pub kind: DiffKind,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Complete structural diff between two [`Document`] instances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentDiff {
    pub identical: bool,
    pub section_count_a: usize,
    pub section_count_b: usize,
    pub metadata_changes: Vec<MetadataChange>,
    pub paragraph_diffs: Vec<ParagraphDiff>,
    pub table_cell_diffs: Vec<TableCellDiff>,
    pub field_diffs: Vec<FieldDiff>,
    pub summary: String,
}

impl DocumentDiff {
    pub fn total_changes(&self) -> usize {
        self.metadata_changes.len()
            + self.paragraph_diffs.len()
            + self.table_cell_diffs.len()
            + self.field_diffs.len()
    }
}

/// Computes a deterministic structural diff across metadata, paragraphs, table cells, and named fields.
pub fn diff_documents(a: &Document, b: &Document) -> DocumentDiff {
    let mut metadata_changes = Vec::new();
    for (field, va, vb) in [
        ("title", &a.summary.title, &b.summary.title),
        ("author", &a.summary.author, &b.summary.author),
        ("subject", &a.summary.subject, &b.summary.subject),
        ("keywords", &a.summary.keywords, &b.summary.keywords),
    ] {
        if va != vb {
            metadata_changes.push(MetadataChange {
                field: field.to_string(),
                before: va.clone(),
                after: vb.clone(),
            });
        }
    }

    let mut paragraph_diffs = Vec::new();
    let mut table_cell_diffs = Vec::new();

    let max_sections = a.sections.len().max(b.sections.len());
    for s_idx in 0..max_sections {
        let a_paras = a
            .sections
            .get(s_idx)
            .map(|s| s.paragraphs.as_slice())
            .unwrap_or(&[]);
        let b_paras = b
            .sections
            .get(s_idx)
            .map(|s| s.paragraphs.as_slice())
            .unwrap_or(&[]);
        let max_paras = a_paras.len().max(b_paras.len());

        for p_idx in 0..max_paras {
            match (a_paras.get(p_idx), b_paras.get(p_idx)) {
                (Some(pa), Some(pb)) => {
                    let ta = pa.plain_text();
                    let tb = pb.plain_text();
                    if ta != tb {
                        paragraph_diffs.push(ParagraphDiff {
                            section: s_idx,
                            paragraph: p_idx,
                            kind: DiffKind::Modified,
                            before: Some(ta),
                            after: Some(tb),
                        });
                    }
                    let a_tables: Vec<_> = pa.tables().collect();
                    let b_tables: Vec<_> = pb.tables().collect();
                    let max_tables = a_tables.len().max(b_tables.len());
                    for t_idx in 0..max_tables {
                        match (a_tables.get(t_idx), b_tables.get(t_idx)) {
                            (Some(ta_tbl), Some(tb_tbl)) => {
                                let max_rows = ta_tbl.rows.len().max(tb_tbl.rows.len());
                                for r_idx in 0..max_rows {
                                    let a_cells = ta_tbl
                                        .rows
                                        .get(r_idx)
                                        .map(|r| r.cells.as_slice())
                                        .unwrap_or(&[]);
                                    let b_cells = tb_tbl
                                        .rows
                                        .get(r_idx)
                                        .map(|r| r.cells.as_slice())
                                        .unwrap_or(&[]);
                                    let max_cols = a_cells.len().max(b_cells.len());
                                    for c_idx in 0..max_cols {
                                        match (a_cells.get(c_idx), b_cells.get(c_idx)) {
                                            (Some(ca), Some(cb)) => {
                                                let ca_t = ca.plain_text();
                                                let cb_t = cb.plain_text();
                                                if ca_t != cb_t {
                                                    table_cell_diffs.push(TableCellDiff {
                                                        section: s_idx,
                                                        paragraph: p_idx,
                                                        table_index: t_idx,
                                                        row: r_idx,
                                                        col: c_idx,
                                                        kind: DiffKind::Modified,
                                                        before: Some(ca_t),
                                                        after: Some(cb_t),
                                                    });
                                                }
                                            }
                                            (Some(ca), None) => {
                                                table_cell_diffs.push(TableCellDiff {
                                                    section: s_idx,
                                                    paragraph: p_idx,
                                                    table_index: t_idx,
                                                    row: r_idx,
                                                    col: c_idx,
                                                    kind: DiffKind::Removed,
                                                    before: Some(ca.plain_text()),
                                                    after: None,
                                                });
                                            }
                                            (None, Some(cb)) => {
                                                table_cell_diffs.push(TableCellDiff {
                                                    section: s_idx,
                                                    paragraph: p_idx,
                                                    table_index: t_idx,
                                                    row: r_idx,
                                                    col: c_idx,
                                                    kind: DiffKind::Added,
                                                    before: None,
                                                    after: Some(cb.plain_text()),
                                                });
                                            }
                                            (None, None) => {}
                                        }
                                    }
                                }
                            }
                            (Some(ta_tbl), None) => {
                                for (r_idx, row) in ta_tbl.rows.iter().enumerate() {
                                    for (c_idx, cell) in row.cells.iter().enumerate() {
                                        table_cell_diffs.push(TableCellDiff {
                                            section: s_idx,
                                            paragraph: p_idx,
                                            table_index: t_idx,
                                            row: r_idx,
                                            col: c_idx,
                                            kind: DiffKind::Removed,
                                            before: Some(cell.plain_text()),
                                            after: None,
                                        });
                                    }
                                }
                            }
                            (None, Some(tb_tbl)) => {
                                for (r_idx, row) in tb_tbl.rows.iter().enumerate() {
                                    for (c_idx, cell) in row.cells.iter().enumerate() {
                                        table_cell_diffs.push(TableCellDiff {
                                            section: s_idx,
                                            paragraph: p_idx,
                                            table_index: t_idx,
                                            row: r_idx,
                                            col: c_idx,
                                            kind: DiffKind::Added,
                                            before: None,
                                            after: Some(cell.plain_text()),
                                        });
                                    }
                                }
                            }
                            (None, None) => {}
                        }
                    }
                }
                (Some(pa), None) => {
                    paragraph_diffs.push(ParagraphDiff {
                        section: s_idx,
                        paragraph: p_idx,
                        kind: DiffKind::Removed,
                        before: Some(pa.plain_text()),
                        after: None,
                    });
                    for (t_idx, tbl) in pa.tables().enumerate() {
                        for (r_idx, row) in tbl.rows.iter().enumerate() {
                            for (c_idx, cell) in row.cells.iter().enumerate() {
                                table_cell_diffs.push(TableCellDiff {
                                    section: s_idx,
                                    paragraph: p_idx,
                                    table_index: t_idx,
                                    row: r_idx,
                                    col: c_idx,
                                    kind: DiffKind::Removed,
                                    before: Some(cell.plain_text()),
                                    after: None,
                                });
                            }
                        }
                    }
                }
                (None, Some(pb)) => {
                    paragraph_diffs.push(ParagraphDiff {
                        section: s_idx,
                        paragraph: p_idx,
                        kind: DiffKind::Added,
                        before: None,
                        after: Some(pb.plain_text()),
                    });
                    for (t_idx, tbl) in pb.tables().enumerate() {
                        for (r_idx, row) in tbl.rows.iter().enumerate() {
                            for (c_idx, cell) in row.cells.iter().enumerate() {
                                table_cell_diffs.push(TableCellDiff {
                                    section: s_idx,
                                    paragraph: p_idx,
                                    table_index: t_idx,
                                    row: r_idx,
                                    col: c_idx,
                                    kind: DiffKind::Added,
                                    before: None,
                                    after: Some(cell.plain_text()),
                                });
                            }
                        }
                    }
                }
                (None, None) => {}
            }
        }
    }

    let fields_a = collect_field_map(a);
    let fields_b = collect_field_map(b);
    let mut field_diffs = Vec::new();
    let mut all_field_names: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for k in fields_a.keys() {
        all_field_names.insert(k.as_str());
    }
    for k in fields_b.keys() {
        all_field_names.insert(k.as_str());
    }
    for name in all_field_names {
        match (fields_a.get(name), fields_b.get(name)) {
            (Some(va), Some(vb)) if va != vb => {
                field_diffs.push(FieldDiff {
                    name: name.to_string(),
                    kind: DiffKind::Modified,
                    before: Some(va.clone()),
                    after: Some(vb.clone()),
                });
            }
            (Some(va), None) => {
                field_diffs.push(FieldDiff {
                    name: name.to_string(),
                    kind: DiffKind::Removed,
                    before: Some(va.clone()),
                    after: None,
                });
            }
            (None, Some(vb)) => {
                field_diffs.push(FieldDiff {
                    name: name.to_string(),
                    kind: DiffKind::Added,
                    before: None,
                    after: Some(vb.clone()),
                });
            }
            _ => {}
        }
    }

    let identical = a.sections.len() == b.sections.len()
        && metadata_changes.is_empty()
        && paragraph_diffs.is_empty()
        && table_cell_diffs.is_empty()
        && field_diffs.is_empty();

    let summary = if identical {
        "Documents are structurally identical".to_string()
    } else {
        format!(
            "{} metadata, {} paragraph, {} table cell, {} field change(s)",
            metadata_changes.len(),
            paragraph_diffs.len(),
            table_cell_diffs.len(),
            field_diffs.len()
        )
    };

    DocumentDiff {
        identical,
        section_count_a: a.sections.len(),
        section_count_b: b.sections.len(),
        metadata_changes,
        paragraph_diffs,
        table_cell_diffs,
        field_diffs,
        summary,
    }
}

fn collect_field_map(doc: &Document) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            collect_field_map_para(p, &mut map);
        }
    }
    map
}

fn collect_field_map_para(p: &Paragraph, map: &mut std::collections::BTreeMap<String, String>) {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Field(f)) => {
                let key = if !f.name.is_empty() {
                    f.name.clone()
                } else {
                    f.command.clone()
                };
                if !key.is_empty() {
                    map.entry(key).or_insert_with(|| f.text.clone());
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            collect_field_map_para(cp, map);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_core::builder::DocumentBuilder;

    #[test]
    fn diff_documents_detects_identical_and_structural_changes() {
        let doc_a = DocumentBuilder::new()
            .title("Contract v1")
            .author("Legal")
            .paragraph("Clause 1: Original scope.")
            .table_from_rows(["Item", "Price"], [["License", "100"]])
            .field("signer", "Hong")
            .build();

        let same = diff_documents(&doc_a, &doc_a);
        assert!(same.identical);
        assert_eq!(same.total_changes(), 0);

        let doc_b = DocumentBuilder::new()
            .title("Contract v2")
            .author("Legal")
            .paragraph("Clause 1: Expanded scope.")
            .table_from_rows(["Item", "Price"], [["License", "250"]])
            .field("signer", "Kim")
            .paragraph("Clause 2: Added addendum.")
            .build();

        let diff = diff_documents(&doc_a, &doc_b);
        assert!(!diff.identical);
        assert_eq!(diff.metadata_changes.len(), 1);
        assert_eq!(diff.metadata_changes[0].field, "title");
        assert!(
            diff.paragraph_diffs
                .iter()
                .any(|d| d.kind == DiffKind::Modified && d.paragraph == 0)
        );
        assert!(
            diff.paragraph_diffs
                .iter()
                .any(|d| d.kind == DiffKind::Added
                    && d.after.as_deref() == Some("Clause 2: Added addendum."))
        );
        assert_eq!(diff.table_cell_diffs.len(), 1);
        assert_eq!(diff.table_cell_diffs[0].before.as_deref(), Some("100"));
        assert_eq!(diff.table_cell_diffs[0].after.as_deref(), Some("250"));
        assert_eq!(diff.field_diffs.len(), 1);
        assert_eq!(diff.field_diffs[0].name, "signer");
        assert_eq!(diff.field_diffs[0].after.as_deref(), Some("Kim"));
    }
}

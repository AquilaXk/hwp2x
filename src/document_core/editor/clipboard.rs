//! 5-Format Bidirectional Rich Clipboard Codec & Foreign `DocInfo` Remapping.
//!
//! Supports lossless copy/cut/paste across:
//! 1. Internal HWPX Fragment (`hwpx_fragment`) with full foreign `DocInfo` deduplication & remapping
//! 2. HTML5 (`html`) with `<!--StartFragment-->`..`<!--EndFragment-->`, inline CSS, tables, equations, and sanitized paste
//! 3. GFM Markdown (`markdown`)
//! 4. RTF 1.9 (`rtf`) with `\ansicpg949`, `\fonttbl`, `\colortbl`, signed 16-bit `\uN?` Hangul/CJK escapes, and `\trowd` tables
//! 5. Plain Text / TSV (`plain_text`)

use crate::document_core::DocumentCore;
use crate::document_core::editor::cursor::{
    EditorPosition, NodePath, SnapDirection, TextCoordinateMap, editable_text, resolve_paragraph,
    resolve_paragraph_list_mut, resolve_paragraph_mut,
};
use crate::document_core::editor::ime::dirty_region_for_path;
use crate::document_core::editor::selection::{
    CellOwnershipGrid, EditorSelection, TableAddress, TableCellRange,
};
use crate::document_core::layout_cache::DirtyRegion;
use crate::error::{Hwp2xError, Result};
use crate::model::{
    Alignment, BinDataItem, BorderFill, CharShape, DocInfo, Document, EquationObject, FieldControl,
    FieldKind, FontFace, HeadingKind, InlineControl, ParaShape, Paragraph, PictureObject, Run,
    Table, TableCell, TableRow, TextWrapMode, UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Multi-format clipboard payload produced by [`copy_selection`] and consumed by [`paste_clipboard`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardPayload {
    pub plain_text: String,
    pub html: String,
    pub markdown: String,
    pub rtf: String,
    pub hwpx_fragment: String,
}

impl ClipboardPayload {
    pub fn is_empty(&self) -> bool {
        self.plain_text.is_empty()
            && self.html.is_empty()
            && self.markdown.is_empty()
            && self.rtf.is_empty()
            && self.hwpx_fragment.is_empty()
    }

    pub fn from_plain_text(text: impl Into<String>) -> Self {
        Self {
            plain_text: text.into(),
            ..Self::default()
        }
    }

    pub fn from_html(html: impl Into<String>) -> Self {
        Self {
            html: html.into(),
            ..Self::default()
        }
    }

    pub fn from_markdown(markdown: impl Into<String>) -> Self {
        Self {
            markdown: markdown.into(),
            ..Self::default()
        }
    }

    pub fn from_rtf(rtf: impl Into<String>) -> Self {
        Self {
            rtf: rtf.into(),
            ..Self::default()
        }
    }
}

/// Paste format & style resolution strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PasteMode {
    /// Priority order: `hwpx_fragment` > `html` > `rtf` > `markdown` > `plain_text`.
    #[default]
    Default,
    /// Strip source character/paragraph shapes and inherit destination formatting.
    MatchDestinationStyle,
    /// Paste `plain_text` only (splitting lines into paragraphs or TSV into cells).
    PlainTextOnly,
    /// Preserve source formatting faithfully via foreign `DocInfo` interning.
    KeepSourceFormatting,
    /// Transpose copied table/cell grid (`rows <-> cols`, `row_span <-> col_span`) on paste.
    TransposeTable,
}

/// Resource bounds and behavioral knobs for clipboard serialization and paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardOptions {
    /// Max byte size of an embedded image emitted as an inline `data:` URI in HTML copy.
    pub max_inline_image_bytes: usize,
    /// Max cumulative `BinData` bytes permitted during a single paste operation.
    pub max_bindata_paste_bytes: usize,
    /// Automatically append rows/columns when pasting a grid larger than remaining table slots.
    pub auto_expand_table_on_paste: bool,
}

impl Default for ClipboardOptions {
    fn default() -> Self {
        Self {
            max_inline_image_bytes: 2 * 1024 * 1024,
            max_bindata_paste_bytes: 16 * 1024 * 1024,
            auto_expand_table_on_paste: true,
        }
    }
}

/// Self-contained IR document fragment serialized inside `hwpx_fragment`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFragment {
    pub doc_info: DocInfo,
    pub paragraphs: Vec<Paragraph>,
    /// Populated when copying a rectangular [`TableCellRange`] so pasting into another table
    /// preserves exact 2D cell grid geometry, borders, formulas, and spans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_grid: Option<CopiedCellGrid>,
}

/// Rectangular 2D table-cell clipboard slice.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopiedCellGrid {
    pub rows: usize,
    pub cols: usize,
    pub cells: Vec<Vec<TableCell>>,
}

impl CopiedCellGrid {
    /// Transpose rows <-> columns and swap `row_span <-> col_span` on every cell.
    pub fn transposed(&self) -> Self {
        if self.rows == 0 || self.cols == 0 {
            return Self::default();
        }
        let new_rows = self.cols;
        let new_cols = self.rows;
        let mut out_rows: Vec<Vec<TableCell>> = vec![Vec::new(); new_rows];
        for (r_idx, row) in self.cells.iter().enumerate() {
            for (c_idx, cell) in row.iter().enumerate() {
                let nr = c_idx.min(new_rows.saturating_sub(1));
                let nc = r_idx.min(new_cols.saturating_sub(1));
                let mut cloned = cell.clone();
                cloned.row = nr as u16;
                cloned.col = nc as u16;
                std::mem::swap(&mut cloned.row_span, &mut cloned.col_span);
                out_rows[nr].push(cloned);
            }
        }
        Self {
            rows: new_rows,
            cols: new_cols,
            cells: out_rows,
        }
    }
}

/// Telemetry returned by [`merge_foreign_doc_info`] verifying zero ID collisions and deduplication.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocInfoRemapReport {
    pub fonts_reused: usize,
    pub fonts_added: usize,
    pub char_shapes_reused: usize,
    pub char_shapes_added: usize,
    pub para_shapes_reused: usize,
    pub para_shapes_added: usize,
    pub border_fills_reused: usize,
    pub border_fills_added: usize,
    pub tab_defs_reused: usize,
    pub tab_defs_added: usize,
    pub styles_reused: usize,
    pub styles_added: usize,
    pub bin_data_reused: usize,
    pub bin_data_added: usize,
    pub tables_reassigned: usize,
}

/// Summary of a completed paste operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasteResult {
    pub new_selection: EditorSelection,
    pub source_format: &'static str,
    pub paragraphs_inserted: usize,
    pub cells_written: usize,
    pub remap_report: DocInfoRemapReport,
}

// ---------------------------------------------------------------------------
// 1. Copy Serialization (IR Selection -> 5 Formats)
// ---------------------------------------------------------------------------

/// Extract `selection` from `doc` and serialize it simultaneously into all 5 clipboard formats.
pub fn copy_selection(
    doc: &Document,
    selection: &EditorSelection,
    opts: &ClipboardOptions,
) -> ClipboardPayload {
    let fragment = extract_fragment(doc, selection);
    if fragment.paragraphs.is_empty() && fragment.cell_grid.is_none() {
        return ClipboardPayload::default();
    }

    let plain_text = fragment_to_plain_text(&fragment);
    let html = fragment_to_html(&fragment, opts);
    let markdown = fragment_to_markdown(&fragment);
    let rtf = fragment_to_rtf(&fragment);
    let hwpx_fragment = serialize_hwpx_fragment(&fragment);

    ClipboardPayload {
        plain_text,
        html,
        markdown,
        rtf,
        hwpx_fragment,
    }
}

fn extract_fragment(doc: &Document, selection: &EditorSelection) -> DocumentFragment {
    let mut paragraphs = Vec::new();
    let mut cell_grid = None;

    match selection {
        EditorSelection::Caret(_) | EditorSelection::ObjectSelection(_) => {}
        EditorSelection::TextRange(range) => {
            if !range.is_collapsed() {
                let (s, e) = range.ordered();
                paragraphs = extract_paragraphs_for_range(doc, s, e);
            }
        }
        EditorSelection::MultiRange(set) => {
            for range in set.ranges() {
                if !range.is_collapsed() {
                    let (s, e) = range.ordered();
                    paragraphs.extend(extract_paragraphs_for_range(doc, s, e));
                }
            }
        }
        EditorSelection::TableCellRange(cr) => {
            if let Some(table) = cr.table_path.resolve(doc) {
                let grid = extract_cell_grid(table, cr);
                let mut tbl_copy =
                    Table::new_grid(table.id, grid.rows as u16, grid.cols as u16, table.width);
                tbl_copy.rows = grid
                    .cells
                    .iter()
                    .map(|row| TableRow { cells: row.clone() })
                    .collect();
                paragraphs.push(Paragraph::with_table(tbl_copy));
                cell_grid = Some(grid);
            }
        }
    }

    let mut frag = DocumentFragment {
        doc_info: DocInfo::default(),
        paragraphs,
        cell_grid,
    };
    frag.doc_info =
        extract_referenced_doc_info(&doc.doc_info, &frag.paragraphs, frag.cell_grid.as_ref());
    frag
}

fn extract_cell_grid(table: &Table, cr: &TableCellRange) -> CopiedCellGrid {
    let rows = cr.end_row.saturating_sub(cr.start_row) + 1;
    let cols = cr.end_col.saturating_sub(cr.start_col) + 1;
    let mut cells: Vec<Vec<TableCell>> = vec![Vec::new(); rows];

    for &(ar, ac) in &cr.covered_anchors {
        if let Some(cell) = table.cell(ar, ac) {
            let rel_r = ar.saturating_sub(cr.start_row);
            let rel_c = ac.saturating_sub(cr.start_col);
            if rel_r < rows {
                let mut cloned = cell.clone();
                cloned.row = rel_r as u16;
                cloned.col = rel_c as u16;
                cells[rel_r].push(cloned);
            }
        }
    }
    for row in &mut cells {
        row.sort_by_key(|c| c.col);
    }

    CopiedCellGrid { rows, cols, cells }
}

fn extract_paragraphs_for_range(
    doc: &Document,
    start: &EditorPosition,
    end: &EditorPosition,
) -> Vec<Paragraph> {
    if start.path == end.path {
        let Some(p) = resolve_paragraph(doc, &start.path) else {
            return Vec::new();
        };
        return vec![slice_paragraph(p, start.byte_offset, end.byte_offset)];
    }

    // Multi-paragraph selection within Body sections
    if let (
        NodePath::Body {
            section: s0,
            paragraph: p0,
        },
        NodePath::Body {
            section: s1,
            paragraph: p1,
        },
    ) = (&start.path, &end.path)
    {
        let mut out = Vec::new();
        let last_s = (*s1).min(doc.sections.len().saturating_sub(1));
        for (s_idx, sec) in doc.sections.iter().enumerate().take(last_s + 1).skip(*s0) {
            let first_p = if s_idx == *s0 { *p0 } else { 0 };
            let last_p = if s_idx == *s1 {
                (*p1).min(sec.paragraphs.len().saturating_sub(1))
            } else {
                sec.paragraphs.len().saturating_sub(1)
            };
            for (p_idx, para) in sec
                .paragraphs
                .iter()
                .enumerate()
                .take(last_p + 1)
                .skip(first_p)
            {
                let text_len = editable_text(para).len();
                let lo = if s_idx == *s0 && p_idx == *p0 {
                    start.byte_offset
                } else {
                    0
                };
                let hi = if s_idx == *s1 && p_idx == *p1 {
                    end.byte_offset
                } else {
                    text_len
                };
                out.push(slice_paragraph(para, lo, hi));
            }
        }
        return out;
    }

    // Fallback: slice start paragraph to end and end paragraph from 0
    let mut out = Vec::new();
    if let Some(p) = resolve_paragraph(doc, &start.path) {
        let len = editable_text(p).len();
        out.push(slice_paragraph(p, start.byte_offset, len));
    }
    if let Some(p) = resolve_paragraph(doc, &end.path) {
        out.push(slice_paragraph(p, 0, end.byte_offset));
    }
    out
}

/// Slice a single [`Paragraph`] to UTF-8 byte range `[start_byte, end_byte)` while preserving
/// exact `char_shape_id` runs and inline controls inside the range, stripping section-level breaks.
pub(crate) fn slice_paragraph(para: &Paragraph, start_byte: usize, end_byte: usize) -> Paragraph {
    let text = editable_text(para);
    let map = TextCoordinateMap::build(&text);
    let lo = map.snap_utf8(start_byte.min(end_byte), SnapDirection::Floor);
    let hi = map.snap_utf8(start_byte.max(end_byte), SnapDirection::Ceil);

    let mut out = Paragraph {
        id: 0,
        para_shape_id: para.para_shape_id,
        style_id: para.style_id,
        page_break: false,
        column_break: false,
        runs: Vec::new(),
        line_segs: Vec::new(),
    };

    let mut cursor = 0usize;
    for run in &para.runs {
        if !run.text.is_empty() {
            let r_start = cursor;
            let r_end = cursor + run.text.len();
            let ov_lo = lo.max(r_start);
            let ov_hi = hi.min(r_end);
            if ov_lo < ov_hi {
                let slice = &run.text[(ov_lo - r_start)..(ov_hi - r_start)];
                out.runs.push(Run::text(run.char_shape_id, slice));
            }
            cursor = r_end;
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::PageBreak | InlineControl::ColumnBreak => {
                    // Strip section/page structural controls from clipboard fragments.
                }
                InlineControl::Tab => {
                    let r_start = cursor;
                    let r_end = cursor + 1;
                    if lo <= r_start && r_end <= hi {
                        out.runs
                            .push(Run::control(run.char_shape_id, InlineControl::Tab));
                    }
                    cursor = r_end;
                }
                InlineControl::LineBreak => {
                    let r_start = cursor;
                    let r_end = cursor + 1;
                    if lo <= r_start && r_end <= hi {
                        out.runs
                            .push(Run::control(run.char_shape_id, InlineControl::LineBreak));
                    }
                    cursor = r_end;
                }
                InlineControl::Field(f) => {
                    let r_start = cursor;
                    let r_end = cursor + f.text.len();
                    if lo <= r_start && r_end <= hi {
                        out.runs.push(Run::control(
                            run.char_shape_id,
                            InlineControl::Field(f.clone()),
                        ));
                    } else if lo < r_end && r_start < hi {
                        let ov_lo = lo.max(r_start) - r_start;
                        let ov_hi = hi.min(r_end) - r_start;
                        let mut nf = f.clone();
                        nf.text = f.text[ov_lo..ov_hi].to_string();
                        out.runs
                            .push(Run::control(run.char_shape_id, InlineControl::Field(nf)));
                    }
                    cursor = r_end;
                }
                other => {
                    // Include inline objects (Table/Picture/Equation/Shape/Footnote/TextBox)
                    // when their anchor lies within [lo, hi] (or the whole paragraph is copied).
                    if (lo == 0 && hi == text.len()) || (cursor >= lo && cursor < hi) {
                        out.runs
                            .push(Run::control(run.char_shape_id, other.clone()));
                    }
                }
            }
        }
    }

    out
}

/// Build a minimal `DocInfo` containing ONLY entries referenced by `paragraphs` and `cell_grid`.
fn extract_referenced_doc_info(
    src: &DocInfo,
    paragraphs: &[Paragraph],
    cell_grid: Option<&CopiedCellGrid>,
) -> DocInfo {
    let mut cs_ids = BTreeSet::new();
    let mut ps_ids = BTreeSet::new();
    let mut bf_ids = BTreeSet::new();
    let mut style_ids = BTreeSet::new();
    let mut bin_ids = BTreeSet::new();
    cs_ids.insert(0);
    ps_ids.insert(0);
    bf_ids.insert(0);

    fn visit_para(
        p: &Paragraph,
        cs_ids: &mut BTreeSet<u16>,
        ps_ids: &mut BTreeSet<u16>,
        bf_ids: &mut BTreeSet<u16>,
        style_ids: &mut BTreeSet<u16>,
        bin_ids: &mut BTreeSet<u16>,
    ) {
        ps_ids.insert(p.para_shape_id);
        style_ids.insert(p.style_id);
        for run in &p.runs {
            cs_ids.insert(run.char_shape_id);
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Table(t) => {
                        bf_ids.insert(t.border_fill_id);
                        for row in &t.rows {
                            for cell in &row.cells {
                                bf_ids.insert(cell.border_fill_id);
                                for cp in &cell.paragraphs {
                                    visit_para(cp, cs_ids, ps_ids, bf_ids, style_ids, bin_ids);
                                }
                            }
                        }
                    }
                    InlineControl::Picture(pic) => {
                        bin_ids.insert(pic.bin_item_id);
                    }
                    InlineControl::Emf(emf) => {
                        bin_ids.insert(emf.bin_item_id);
                    }
                    InlineControl::TextBox(tb) => {
                        bf_ids.insert(tb.border_fill_id);
                        for cp in &tb.paragraphs {
                            visit_para(cp, cs_ids, ps_ids, bf_ids, style_ids, bin_ids);
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for cp in &sh.paragraphs {
                            visit_para(cp, cs_ids, ps_ids, bf_ids, style_ids, bin_ids);
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        for cp in &fn_obj.paragraphs {
                            visit_para(cp, cs_ids, ps_ids, bf_ids, style_ids, bin_ids);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    for p in paragraphs {
        visit_para(
            p,
            &mut cs_ids,
            &mut ps_ids,
            &mut bf_ids,
            &mut style_ids,
            &mut bin_ids,
        );
    }
    if let Some(grid) = cell_grid {
        for row in &grid.cells {
            for cell in row {
                bf_ids.insert(cell.border_fill_id);
                for cp in &cell.paragraphs {
                    visit_para(
                        cp,
                        &mut cs_ids,
                        &mut ps_ids,
                        &mut bf_ids,
                        &mut style_ids,
                        &mut bin_ids,
                    );
                }
            }
        }
    }

    // Pull transitively referenced font_ids, tab_def_ids, border_fill_ids, numbering/bullet ids
    let mut font_ids = BTreeSet::new();
    let mut tab_ids = BTreeSet::new();
    let mut num_ids = BTreeSet::new();
    let mut bullet_ids = BTreeSet::new();
    font_ids.insert(0);

    for &sid in &style_ids {
        if let Some(st) = src.styles.iter().find(|s| s.id == sid) {
            ps_ids.insert(st.para_shape_id);
            cs_ids.insert(st.char_shape_id);
        }
    }
    for &cid in &cs_ids {
        let cs = src.char_shape(cid);
        for fid in cs.font_ids {
            font_ids.insert(fid);
        }
        if let Some(bf) = cs.border_fill_id {
            bf_ids.insert(bf);
        }
    }
    for &pid in &ps_ids {
        let ps = src.para_shape(pid);
        tab_ids.insert(ps.tab_def_id);
        bf_ids.insert(ps.border_fill_id);
        match ps.heading_kind {
            HeadingKind::Number | HeadingKind::Outline => {
                num_ids.insert(ps.heading_id);
            }
            HeadingKind::Bullet => {
                bullet_ids.insert(ps.heading_id);
            }
            HeadingKind::None => {}
        }
    }

    DocInfo {
        fonts: src
            .fonts
            .iter()
            .filter(|f| font_ids.contains(&f.id))
            .cloned()
            .collect(),
        char_shapes: src
            .char_shapes
            .iter()
            .filter(|c| cs_ids.contains(&c.id))
            .cloned()
            .collect(),
        para_shapes: src
            .para_shapes
            .iter()
            .filter(|p| ps_ids.contains(&p.id))
            .cloned()
            .collect(),
        tab_defs: src
            .tab_defs
            .iter()
            .filter(|t| tab_ids.contains(&t.id))
            .cloned()
            .collect(),
        border_fills: src
            .border_fills
            .iter()
            .filter(|b| bf_ids.contains(&b.id))
            .cloned()
            .collect(),
        styles: src
            .styles
            .iter()
            .filter(|s| style_ids.contains(&s.id))
            .cloned()
            .collect(),
        numberings: src
            .numberings
            .iter()
            .filter(|n| num_ids.contains(&n.id))
            .cloned()
            .collect(),
        bullets: src
            .bullets
            .iter()
            .filter(|b| bullet_ids.contains(&b.id))
            .cloned()
            .collect(),
        bin_data: src
            .bin_data
            .iter()
            .filter(|b| bin_ids.contains(&b.id))
            .cloned()
            .collect(),
    }
}

// ── Format 1: Plain Text / TSV ───────────────────────────────────────────────

fn fragment_to_plain_text(frag: &DocumentFragment) -> String {
    if let Some(grid) = &frag.cell_grid {
        return grid
            .cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|c| c.plain_text().replace('\n', " "))
                    .collect::<Vec<_>>()
                    .join("\t")
            })
            .collect::<Vec<_>>()
            .join("\n");
    }

    let mut lines = Vec::new();
    for p in &frag.paragraphs {
        let mut has_table = false;
        for t in p.tables() {
            has_table = true;
            for row in &t.rows {
                let row_str = row
                    .cells
                    .iter()
                    .map(|c| c.plain_text().replace('\n', " "))
                    .collect::<Vec<_>>()
                    .join("\t");
                lines.push(row_str);
            }
        }
        let txt = p.plain_text();
        if !txt.is_empty() || !has_table {
            lines.push(txt);
        }
    }
    lines.join("\n")
}

// ── Format 2: HTML5 (`<!--StartFragment-->...<!--EndFragment-->`) ────────────

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

fn fragment_to_html(frag: &DocumentFragment, opts: &ClipboardOptions) -> String {
    let mut body = String::new();
    body.push_str("<!--StartFragment-->");
    for p in &frag.paragraphs {
        emit_para_html(p, &frag.doc_info, opts, &mut body);
    }
    body.push_str("<!--EndFragment-->");
    body
}

fn emit_para_html(p: &Paragraph, info: &DocInfo, opts: &ClipboardOptions, out: &mut String) {
    let ps = info.para_shape(p.para_shape_id);
    let align_css = match ps.alignment {
        Alignment::Left => "left",
        Alignment::Right => "right",
        Alignment::Center => "center",
        Alignment::Justify | Alignment::Distribute | Alignment::DistributeSpace => "justify",
    };

    let (tag, open_wrap, close_wrap) = match ps.heading_kind {
        HeadingKind::Outline => {
            let lvl = (ps.heading_level + 1).clamp(1, 6);
            (format!("h{lvl}"), "", "")
        }
        HeadingKind::Bullet => ("li".to_string(), "<ul>", "</ul>"),
        HeadingKind::Number => ("li".to_string(), "<ol>", "</ol>"),
        HeadingKind::None => ("p".to_string(), "", ""),
    };

    // Emit standalone tables cleanly outside `<p>` when paragraph only wraps tables.
    let only_tables = !p.runs.is_empty()
        && p.runs
            .iter()
            .all(|r| r.text.is_empty() && matches!(r.control, Some(InlineControl::Table(_))));
    if only_tables {
        for t in p.tables() {
            emit_table_html(t, info, opts, out);
        }
        return;
    }

    out.push_str(open_wrap);
    out.push_str(&format!("<{tag} style=\"text-align:{align_css}"));
    if ps.margin_left.raw() > 0 {
        out.push_str(&format!(";margin-left:{:.1}pt", ps.margin_left.to_pt()));
    }
    if ps.indent.raw() != 0 {
        out.push_str(&format!(";text-indent:{:.1}pt", ps.indent.to_pt()));
    }
    out.push_str("\">");

    for run in &p.runs {
        let cs = info.char_shape(run.char_shape_id);
        if !run.text.is_empty() {
            emit_styled_span_html(&run.text, &cs, info, out);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(t) => emit_table_html(t, info, opts, out),
                InlineControl::Equation(eq) => {
                    let esc = html_escape(&eq.script);
                    out.push_str(&format!(
                        "<span class=\"hwp-equation\" data-hwp-eq=\"{esc}\">{esc}</span>"
                    ));
                }
                InlineControl::Picture(pic) => {
                    let w_px = pic.width.to_px().round() as u32;
                    let h_px = pic.height.to_px().round() as u32;
                    let alt = html_escape(&pic.alt_text);
                    if let Some(bin) = info.bin_data.iter().find(|b| b.id == pic.bin_item_id)
                        && !bin.data.is_empty()
                        && bin.data.len() <= opts.max_inline_image_bytes
                    {
                        let mime = match bin.ext.to_ascii_lowercase().as_str() {
                            "jpg" | "jpeg" => "image/jpeg",
                            "gif" => "image/gif",
                            "webp" => "image/webp",
                            "bmp" => "image/bmp",
                            _ => "image/png",
                        };
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&bin.data);
                        out.push_str(&format!(
                            "<img src=\"data:{mime};base64,{b64}\" width=\"{w_px}\" height=\"{h_px}\" alt=\"{alt}\" />"
                        ));
                    } else {
                        out.push_str(&format!(
                            "<img width=\"{w_px}\" height=\"{h_px}\" alt=\"{alt}\" />"
                        ));
                    }
                }
                InlineControl::Field(f) => match f.kind {
                    FieldKind::Hyperlink => {
                        let href = html_escape(&f.command);
                        let label = html_escape(if f.text.is_empty() {
                            &f.command
                        } else {
                            &f.text
                        });
                        out.push_str(&format!("<a href=\"{href}\">{label}</a>"));
                    }
                    _ => {
                        let txt = if f.text.is_empty() {
                            &f.instruction
                        } else {
                            &f.text
                        };
                        emit_styled_span_html(txt, &cs, info, out);
                    }
                },
                InlineControl::Tab => out.push_str("&#9;"),
                InlineControl::LineBreak => out.push_str("<br/>"),
                _ => {}
            }
        }
    }

    out.push_str(&format!("</{tag}>"));
    out.push_str(close_wrap);
}

fn emit_styled_span_html(text: &str, cs: &CharShape, info: &DocInfo, out: &mut String) {
    let mut styles = Vec::new();
    let font_name = info.font_name(cs.font_ids[0]);
    styles.push(format!("font-family:'{}'", html_escape(font_name)));
    let pt = cs.base_size.to_pt();
    if (pt - 10.0).abs() > 0.05 {
        styles.push(format!("font-size:{pt:.1}pt"));
    }
    if cs.bold {
        styles.push("font-weight:bold".to_string());
    }
    if cs.italic {
        styles.push("font-style:italic".to_string());
    }
    let mut decos = Vec::new();
    if !matches!(cs.underline, UnderlineKind::None) {
        decos.push("underline");
    }
    if cs.strikeout {
        decos.push("line-through");
    }
    if !decos.is_empty() {
        styles.push(format!("text-decoration:{}", decos.join(" ")));
    }
    if cs.text_color != ColorRef::BLACK {
        styles.push(format!("color:{}", cs.text_color.to_css_hex()));
    }
    if let Some(bg) = cs.shade_color {
        styles.push(format!("background-color:{}", bg.to_css_hex()));
    }
    if cs.superscript {
        styles.push("vertical-align:super".to_string());
    } else if cs.subscript {
        styles.push("vertical-align:sub".to_string());
    }

    let escaped = html_escape(text);
    if styles.is_empty() {
        out.push_str(&escaped);
    } else {
        out.push_str(&format!(
            "<span style=\"{}\">{escaped}</span>",
            styles.join(";")
        ));
    }
}

fn emit_table_html(t: &Table, info: &DocInfo, opts: &ClipboardOptions, out: &mut String) {
    out.push_str("<table style=\"border-collapse:collapse\">");
    for row in &t.rows {
        out.push_str("<tr>");
        for cell in &row.cells {
            let tag = if cell.is_header { "th" } else { "td" };
            let bf = info.border_fill(cell.border_fill_id);
            let mut attrs = String::new();
            if cell.col_span > 1 {
                attrs.push_str(&format!(" colspan=\"{}\"", cell.col_span));
            }
            if cell.row_span > 1 {
                attrs.push_str(&format!(" rowspan=\"{}\"", cell.row_span));
            }
            let mut style = "border:1px solid #000".to_string();
            if let Some(bg) = bf.background_color {
                style.push_str(&format!(";background-color:{}", bg.to_css_hex()));
            }
            out.push_str(&format!("<{tag}{attrs} style=\"{style}\">"));
            for cp in &cell.paragraphs {
                emit_para_html(cp, info, opts, out);
            }
            out.push_str(&format!("</{tag}>"));
        }
        out.push_str("</tr>");
    }
    out.push_str("</table>");
}

// ── Format 3: GFM Markdown ───────────────────────────────────────────────────

fn fragment_to_markdown(frag: &DocumentFragment) -> String {
    let mut blocks = Vec::new();
    for p in &frag.paragraphs {
        let ps = frag.doc_info.para_shape(p.para_shape_id);
        let mut line = String::new();

        for run in &p.runs {
            let cs = frag.doc_info.char_shape(run.char_shape_id);
            if !run.text.is_empty() {
                let mut seg = run.text.clone();
                if cs.bold && cs.italic {
                    seg = format!("***{seg}***");
                } else if cs.bold {
                    seg = format!("**{seg}**");
                } else if cs.italic {
                    seg = format!("*{seg}*");
                }
                if cs.strikeout {
                    seg = format!("~~{seg}~~");
                }
                line.push_str(&seg);
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Table(t) => {
                        if !line.is_empty() {
                            blocks.push(std::mem::take(&mut line));
                        }
                        blocks.push(table_to_markdown(t));
                    }
                    InlineControl::Equation(eq) => {
                        line.push_str(&format!("${}$", eq.script));
                    }
                    InlineControl::Field(f) if f.kind == FieldKind::Hyperlink => {
                        let label = if f.text.is_empty() {
                            &f.command
                        } else {
                            &f.text
                        };
                        line.push_str(&format!("[{label}]({})", f.command));
                    }
                    InlineControl::Field(f) => {
                        line.push_str(&f.text);
                    }
                    InlineControl::Tab => line.push('\t'),
                    InlineControl::LineBreak => line.push_str("  \n"),
                    _ => {}
                }
            }
        }

        if !line.is_empty() {
            let prefixed = match ps.heading_kind {
                HeadingKind::Outline => {
                    let hashes = "#".repeat(usize::from(ps.heading_level + 1).clamp(1, 6));
                    format!("{hashes} {line}")
                }
                HeadingKind::Bullet => {
                    let indent = "  ".repeat(usize::from(ps.heading_level));
                    format!("{indent}- {line}")
                }
                HeadingKind::Number => {
                    let indent = "  ".repeat(usize::from(ps.heading_level));
                    format!("{indent}1. {line}")
                }
                HeadingKind::None => line,
            };
            blocks.push(prefixed);
        }
    }
    blocks.join("\n\n")
}

fn table_to_markdown(t: &Table) -> String {
    let mut out = Vec::new();
    let cols = usize::from(t.col_count.max(1));
    for (r_idx, row) in t.rows.iter().enumerate() {
        let mut cells: Vec<String> = row
            .cells
            .iter()
            .map(|c| c.plain_text().replace('\n', " ").replace('|', "\\|"))
            .collect();
        while cells.len() < cols {
            cells.push(String::new());
        }
        out.push(format!("| {} |", cells.join(" | ")));
        if r_idx == 0 {
            let sep = vec!["---"; cols].join(" | ");
            out.push(format!("| {sep} |"));
        }
    }
    out.join("\n")
}

// ── Format 4: RTF 1.9 (`\ansicpg949\uc1` + `\uN?` Hangul/CJK + `\trowd`) ────

fn fragment_to_rtf(frag: &DocumentFragment) -> String {
    let mut rtf = String::from("{\\rtf1\\ansi\\ansicpg949\\deff0\\uc1");

    // Font table
    rtf.push_str("{\\fonttbl");
    if frag.doc_info.fonts.is_empty() {
        rtf.push_str("{\\f0\\fnil Malgun Gothic;}");
    } else {
        for (idx, f) in frag.doc_info.fonts.iter().enumerate() {
            rtf.push_str(&format!("{{\\f{idx}\\fnil "));
            push_rtf_escaped_text(&f.name, &mut rtf);
            rtf.push_str(";}");
        }
    }
    rtf.push('}');

    // Color table (index 0 = auto, 1+ = RGB entries)
    let mut colors: Vec<ColorRef> = Vec::new();
    for cs in &frag.doc_info.char_shapes {
        if !colors.contains(&cs.text_color) {
            colors.push(cs.text_color);
        }
    }
    rtf.push_str("{\\colortbl;");
    for c in &colors {
        rtf.push_str(&format!("\\red{}\\green{}\\blue{};", c.r, c.g, c.b));
    }
    rtf.push('}');

    for (p_idx, p) in frag.paragraphs.iter().enumerate() {
        let ps = frag.doc_info.para_shape(p.para_shape_id);
        let align_cmd = match ps.alignment {
            Alignment::Left => "\\ql",
            Alignment::Center => "\\qc",
            Alignment::Right => "\\qr",
            Alignment::Justify | Alignment::Distribute | Alignment::DistributeSpace => "\\qj",
        };
        rtf.push_str(&format!("\\pard{align_cmd} "));

        for run in &p.runs {
            let cs = frag.doc_info.char_shape(run.char_shape_id);
            if !run.text.is_empty() {
                emit_rtf_run(&run.text, &cs, &frag.doc_info, &colors, &mut rtf);
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Table(t) => {
                        emit_rtf_table(t, &frag.doc_info, &colors, &mut rtf);
                    }
                    InlineControl::Tab => rtf.push_str("\\tab "),
                    InlineControl::LineBreak => rtf.push_str("\\line "),
                    InlineControl::Field(f) => {
                        emit_rtf_run(&f.text, &cs, &frag.doc_info, &colors, &mut rtf);
                    }
                    InlineControl::Equation(eq) => {
                        emit_rtf_run(&eq.script, &cs, &frag.doc_info, &colors, &mut rtf);
                    }
                    _ => {}
                }
            }
        }
        if p_idx + 1 < frag.paragraphs.len() {
            rtf.push_str("\\par\n");
        }
    }

    rtf.push('}');
    rtf
}

fn emit_rtf_run(text: &str, cs: &CharShape, info: &DocInfo, colors: &[ColorRef], out: &mut String) {
    let font_idx = info
        .fonts
        .iter()
        .position(|f| f.id == cs.font_ids[0])
        .unwrap_or(0);
    let half_pt = (cs.base_size.to_pt() * 2.0).round().max(2.0) as u32;
    let color_idx = colors
        .iter()
        .position(|&c| c == cs.text_color)
        .map_or(0, |i| i + 1);

    out.push('{');
    out.push_str(&format!("\\f{font_idx}\\fs{half_pt}"));
    if color_idx > 0 {
        out.push_str(&format!("\\cf{color_idx}"));
    }
    if cs.bold {
        out.push_str("\\b");
    }
    if cs.italic {
        out.push_str("\\i");
    }
    if !matches!(cs.underline, UnderlineKind::None) {
        out.push_str("\\ul");
    }
    if cs.strikeout {
        out.push_str("\\strike");
    }
    out.push(' ');
    push_rtf_escaped_text(text, out);
    out.push('}');
}

fn emit_rtf_table(t: &Table, info: &DocInfo, colors: &[ColorRef], out: &mut String) {
    for row in &t.rows {
        out.push_str("\\trowd\\trgaph108");
        let mut x_twips: i32 = 0;
        for cell in &row.cells {
            let w_twips = (cell.width.to_pt() * 20.0).round().max(400.0) as i32;
            x_twips += w_twips;
            out.push_str(&format!("\\cellx{x_twips}"));
        }
        out.push('\n');
        for cell in &row.cells {
            out.push_str("\\pard\\intbl ");
            for (idx, cp) in cell.paragraphs.iter().enumerate() {
                for run in &cp.runs {
                    let cs = info.char_shape(run.char_shape_id);
                    if !run.text.is_empty() {
                        emit_rtf_run(&run.text, &cs, info, colors, out);
                    }
                }
                if idx + 1 < cell.paragraphs.len() {
                    out.push_str("\\line ");
                }
            }
            out.push_str("\\cell ");
        }
        out.push_str("\\row\n");
    }
}

fn push_rtf_escaped_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\t' => out.push_str("\\tab "),
            '\n' => out.push_str("\\line "),
            c if (c as u32) < 0x80 => out.push(c),
            c => {
                // Encode as UTF-16 code units with signed 16-bit `\uN?` per RTF 1.9 spec.
                let mut buf = [0u16; 2];
                for &mut u in c.encode_utf16(&mut buf) {
                    let signed = u as i16;
                    out.push_str(&format!("\\u{signed}?"));
                }
            }
        }
    }
}

// ── Format 5: Internal HWPX XML Fragment ─────────────────────────────────────

const HWPX_FRAGMENT_TAG_OPEN: &str =
    "<hwp2x-fragment xmlns=\"http://hwp2x.dev/fragment/1\" version=\"1\"><payload>";
const HWPX_FRAGMENT_TAG_CLOSE: &str = "</payload></hwp2x-fragment>";

/// Serialize a [`DocumentFragment`] into a self-contained XML fragment (`application/x-hwp2x-fragment+xml`).
pub fn serialize_hwpx_fragment(frag: &DocumentFragment) -> String {
    let json = serde_json::to_vec(frag).unwrap_or_default();
    let b64 = base64::engine::general_purpose::STANDARD.encode(json);
    format!("{HWPX_FRAGMENT_TAG_OPEN}{b64}{HWPX_FRAGMENT_TAG_CLOSE}")
}

/// Deserialize an internal HWPX XML fragment produced by [`serialize_hwpx_fragment`].
pub fn parse_hwpx_fragment(xml: &str) -> Result<DocumentFragment> {
    let start = xml.find("<payload>").ok_or_else(|| {
        Hwp2xError::Command("Missing <payload> in HWPX clipboard fragment".to_string())
    })? + "<payload>".len();
    let end = xml[start..].find("</payload>").ok_or_else(|| {
        Hwp2xError::Command("Unterminated <payload> in HWPX clipboard fragment".to_string())
    })? + start;
    let b64 = xml[start..end].trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| Hwp2xError::Command(format!("Invalid base64 in HWPX fragment: {e}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| Hwp2xError::Command(format!("Invalid JSON payload in HWPX fragment: {e}")))
}

// ---------------------------------------------------------------------------
// 2. Foreign `DocInfo` Deduplication & Remapping (`merge_foreign_doc_info`)
// ---------------------------------------------------------------------------

/// Deduplicate and intern all style/font/border/binData definitions from `src` into `dest`,
/// rewriting every ID across `paragraphs` and `cell_grid` cleanly with **zero ID collisions**
/// and assigning fresh unique `Table.id`s.
pub fn merge_foreign_doc_info(
    dest: &mut DocInfo,
    src: &DocInfo,
    paragraphs: &mut [Paragraph],
    cell_grid: Option<&mut CopiedCellGrid>,
    max_existing_table_id: u32,
    max_bindata_bytes: usize,
) -> Result<DocInfoRemapReport> {
    let mut report = DocInfoRemapReport::default();

    // Enforce BinData byte budget upfront
    let total_src_bin_bytes: usize = src.bin_data.iter().map(|b| b.data.len()).sum();
    if total_src_bin_bytes > max_bindata_bytes {
        return Err(Hwp2xError::Command(format!(
            "Clipboard BinData ({total_src_bin_bytes} bytes) exceeds limit ({max_bindata_bytes} bytes)"
        )));
    }

    // 1. Fonts (dedup by name + script)
    let mut font_map: BTreeMap<u16, u16> = BTreeMap::new();
    for f in &src.fonts {
        if let Some(existing) = dest
            .fonts
            .iter()
            .find(|df| df.name == f.name && df.script == f.script)
        {
            font_map.insert(f.id, existing.id);
            report.fonts_reused += 1;
        } else {
            let new_id = dest.fonts.iter().map(|x| x.id).max().map_or(0, |m| m + 1);
            let mut cloned = f.clone();
            cloned.id = new_id;
            dest.fonts.push(cloned);
            font_map.insert(f.id, new_id);
            report.fonts_added += 1;
        }
    }

    // 2. BorderFills (dedup by structural equality ignoring `id`)
    let mut bf_map: BTreeMap<u16, u16> = BTreeMap::new();
    for bf in &src.border_fills {
        if let Some(existing) = dest.border_fills.iter().find(|dbf| border_fill_eq(dbf, bf)) {
            bf_map.insert(bf.id, existing.id);
            report.border_fills_reused += 1;
        } else {
            let new_id = dest
                .border_fills
                .iter()
                .map(|x| x.id)
                .max()
                .map_or(0, |m| m + 1);
            let mut cloned = bf.clone();
            cloned.id = new_id;
            dest.border_fills.push(cloned);
            bf_map.insert(bf.id, new_id);
            report.border_fills_added += 1;
        }
    }

    // 3. TabDefs
    let mut tab_map: BTreeMap<u16, u16> = BTreeMap::new();
    for td in &src.tab_defs {
        if let Some(existing) = dest.tab_defs.iter().find(|dtd| {
            dtd.auto_tab_left == td.auto_tab_left
                && dtd.auto_tab_right == td.auto_tab_right
                && dtd.stops == td.stops
        }) {
            tab_map.insert(td.id, existing.id);
            report.tab_defs_reused += 1;
        } else {
            let new_id = dest
                .tab_defs
                .iter()
                .map(|x| x.id)
                .max()
                .map_or(0, |m| m + 1);
            let mut cloned = td.clone();
            cloned.id = new_id;
            dest.tab_defs.push(cloned);
            tab_map.insert(td.id, new_id);
            report.tab_defs_added += 1;
        }
    }

    // 4. Numberings & Bullets
    let mut num_map: BTreeMap<u16, u16> = BTreeMap::new();
    for nd in &src.numberings {
        if let Some(existing) = dest
            .numberings
            .iter()
            .find(|dnd| dnd.start == nd.start && dnd.formats == nd.formats)
        {
            num_map.insert(nd.id, existing.id);
        } else {
            let new_id = dest
                .numberings
                .iter()
                .map(|x| x.id)
                .max()
                .map_or(0, |m| m + 1);
            let mut cloned = nd.clone();
            cloned.id = new_id;
            dest.numberings.push(cloned);
            num_map.insert(nd.id, new_id);
        }
    }

    let mut bullet_map: BTreeMap<u16, u16> = BTreeMap::new();
    for bd in &src.bullets {
        if let Some(existing) = dest.bullets.iter().find(|dbd| dbd.glyph == bd.glyph) {
            bullet_map.insert(bd.id, existing.id);
        } else {
            let new_id = dest.bullets.iter().map(|x| x.id).max().map_or(0, |m| m + 1);
            let mut cloned = bd.clone();
            cloned.id = new_id;
            dest.bullets.push(cloned);
            bullet_map.insert(bd.id, new_id);
        }
    }

    // 5. CharShapes (after remapping font_ids and border_fill_id)
    let mut cs_map: BTreeMap<u16, u16> = BTreeMap::new();
    for cs in &src.char_shapes {
        let mut remapped = cs.clone();
        for fid in &mut remapped.font_ids {
            if let Some(&mapped) = font_map.get(fid) {
                *fid = mapped;
            }
        }
        if let Some(bf) = remapped.border_fill_id
            && let Some(&mapped) = bf_map.get(&bf)
        {
            remapped.border_fill_id = Some(mapped);
        }

        if let Some(existing) = dest
            .char_shapes
            .iter()
            .find(|dcs| char_shape_eq(dcs, &remapped))
        {
            cs_map.insert(cs.id, existing.id);
            report.char_shapes_reused += 1;
        } else {
            let new_id = dest
                .char_shapes
                .iter()
                .map(|x| x.id)
                .max()
                .map_or(0, |m| m + 1);
            remapped.id = new_id;
            dest.char_shapes.push(remapped);
            cs_map.insert(cs.id, new_id);
            report.char_shapes_added += 1;
        }
    }

    // 6. ParaShapes (after remapping tab_def_id, border_fill_id, heading_id)
    let mut ps_map: BTreeMap<u16, u16> = BTreeMap::new();
    for ps in &src.para_shapes {
        let mut remapped = ps.clone();
        if let Some(&m) = tab_map.get(&remapped.tab_def_id) {
            remapped.tab_def_id = m;
        }
        if let Some(&m) = bf_map.get(&remapped.border_fill_id) {
            remapped.border_fill_id = m;
        }
        match remapped.heading_kind {
            HeadingKind::Number | HeadingKind::Outline => {
                if let Some(&m) = num_map.get(&remapped.heading_id) {
                    remapped.heading_id = m;
                }
            }
            HeadingKind::Bullet => {
                if let Some(&m) = bullet_map.get(&remapped.heading_id) {
                    remapped.heading_id = m;
                }
            }
            HeadingKind::None => {}
        }

        if let Some(existing) = dest
            .para_shapes
            .iter()
            .find(|dps| para_shape_eq(dps, &remapped))
        {
            ps_map.insert(ps.id, existing.id);
            report.para_shapes_reused += 1;
        } else {
            let new_id = dest
                .para_shapes
                .iter()
                .map(|x| x.id)
                .max()
                .map_or(0, |m| m + 1);
            remapped.id = new_id;
            dest.para_shapes.push(remapped);
            ps_map.insert(ps.id, new_id);
            report.para_shapes_added += 1;
        }
    }

    // 7. StyleDefs
    let mut style_map: BTreeMap<u16, u16> = BTreeMap::new();
    for st in &src.styles {
        let mut remapped = st.clone();
        if let Some(&m) = ps_map.get(&remapped.para_shape_id) {
            remapped.para_shape_id = m;
        }
        if let Some(&m) = cs_map.get(&remapped.char_shape_id) {
            remapped.char_shape_id = m;
        }
        if let Some(existing) = dest.styles.iter().find(|dst| {
            dst.name == remapped.name
                && dst.para_shape_id == remapped.para_shape_id
                && dst.char_shape_id == remapped.char_shape_id
        }) {
            style_map.insert(st.id, existing.id);
            report.styles_reused += 1;
        } else {
            let new_id = dest.styles.iter().map(|x| x.id).max().map_or(0, |m| m + 1);
            remapped.id = new_id;
            dest.styles.push(remapped);
            style_map.insert(st.id, new_id);
            report.styles_added += 1;
        }
    }

    // 8. BinDataItems (1-based IDs, dedup by ext + payload bytes)
    let mut bin_map: BTreeMap<u16, u16> = BTreeMap::new();
    for item in &src.bin_data {
        if let Some(existing) = dest
            .bin_data
            .iter()
            .find(|db| db.ext.eq_ignore_ascii_case(&item.ext) && db.data == item.data)
        {
            bin_map.insert(item.id, existing.id);
            report.bin_data_reused += 1;
        } else {
            let new_id = dest
                .bin_data
                .iter()
                .map(|x| x.id)
                .max()
                .map_or(1, |m| m + 1);
            let mut cloned = item.clone();
            cloned.id = new_id;
            cloned.name = format!("BIN{new_id:04X}.{}", cloned.ext);
            dest.bin_data.push(cloned);
            bin_map.insert(item.id, new_id);
            report.bin_data_added += 1;
        }
    }

    // 9. Rewrite all IDs recursively across paragraphs & cell_grid
    let mut next_table_id = max_existing_table_id.saturating_add(1);
    #[allow(clippy::too_many_arguments)]
    fn rewrite_para(
        p: &mut Paragraph,
        cs_map: &BTreeMap<u16, u16>,
        ps_map: &BTreeMap<u16, u16>,
        bf_map: &BTreeMap<u16, u16>,
        style_map: &BTreeMap<u16, u16>,
        bin_map: &BTreeMap<u16, u16>,
        next_table_id: &mut u32,
        tables_reassigned: &mut usize,
    ) {
        if let Some(&m) = ps_map.get(&p.para_shape_id) {
            p.para_shape_id = m;
        }
        if let Some(&m) = style_map.get(&p.style_id) {
            p.style_id = m;
        }
        p.page_break = false;
        p.column_break = false;
        for run in &mut p.runs {
            if let Some(&m) = cs_map.get(&run.char_shape_id) {
                run.char_shape_id = m;
            }
            if let Some(ctrl) = &mut run.control {
                match ctrl {
                    InlineControl::Table(t) => {
                        t.id = *next_table_id;
                        *next_table_id = next_table_id.saturating_add(1);
                        *tables_reassigned += 1;
                        if let Some(&m) = bf_map.get(&t.border_fill_id) {
                            t.border_fill_id = m;
                        }
                        for row in &mut t.rows {
                            for cell in &mut row.cells {
                                if let Some(&m) = bf_map.get(&cell.border_fill_id) {
                                    cell.border_fill_id = m;
                                }
                                for cp in &mut cell.paragraphs {
                                    rewrite_para(
                                        cp,
                                        cs_map,
                                        ps_map,
                                        bf_map,
                                        style_map,
                                        bin_map,
                                        next_table_id,
                                        tables_reassigned,
                                    );
                                }
                            }
                        }
                    }
                    InlineControl::Picture(pic) => {
                        if let Some(&m) = bin_map.get(&pic.bin_item_id) {
                            pic.bin_item_id = m;
                        }
                    }
                    InlineControl::Emf(emf) => {
                        if let Some(&m) = bin_map.get(&emf.bin_item_id) {
                            emf.bin_item_id = m;
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        if let Some(&m) = bf_map.get(&tb.border_fill_id) {
                            tb.border_fill_id = m;
                        }
                        for cp in &mut tb.paragraphs {
                            rewrite_para(
                                cp,
                                cs_map,
                                ps_map,
                                bf_map,
                                style_map,
                                bin_map,
                                next_table_id,
                                tables_reassigned,
                            );
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for cp in &mut sh.paragraphs {
                            rewrite_para(
                                cp,
                                cs_map,
                                ps_map,
                                bf_map,
                                style_map,
                                bin_map,
                                next_table_id,
                                tables_reassigned,
                            );
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        for cp in &mut fn_obj.paragraphs {
                            rewrite_para(
                                cp,
                                cs_map,
                                ps_map,
                                bf_map,
                                style_map,
                                bin_map,
                                next_table_id,
                                tables_reassigned,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    for p in paragraphs.iter_mut() {
        rewrite_para(
            p,
            &cs_map,
            &ps_map,
            &bf_map,
            &style_map,
            &bin_map,
            &mut next_table_id,
            &mut report.tables_reassigned,
        );
    }
    if let Some(grid) = cell_grid {
        for row in &mut grid.cells {
            for cell in row.iter_mut() {
                if let Some(&m) = bf_map.get(&cell.border_fill_id) {
                    cell.border_fill_id = m;
                }
                for cp in &mut cell.paragraphs {
                    rewrite_para(
                        cp,
                        &cs_map,
                        &ps_map,
                        &bf_map,
                        &style_map,
                        &bin_map,
                        &mut next_table_id,
                        &mut report.tables_reassigned,
                    );
                }
            }
        }
    }

    Ok(report)
}

fn border_fill_eq(a: &BorderFill, b: &BorderFill) -> bool {
    a.left == b.left
        && a.right == b.right
        && a.top == b.top
        && a.bottom == b.bottom
        && a.background_color == b.background_color
}

fn char_shape_eq(a: &CharShape, b: &CharShape) -> bool {
    a.font_ids == b.font_ids
        && a.base_size == b.base_size
        && a.bold == b.bold
        && a.italic == b.italic
        && a.underline == b.underline
        && a.strikeout == b.strikeout
        && a.outline == b.outline
        && a.shadow == b.shadow
        && a.emboss == b.emboss
        && a.engrave == b.engrave
        && a.superscript == b.superscript
        && a.subscript == b.subscript
        && a.text_color == b.text_color
        && a.shade_color == b.shade_color
        && a.ratio_percent == b.ratio_percent
        && a.spacing_percent == b.spacing_percent
        && a.border_fill_id == b.border_fill_id
}

fn para_shape_eq(a: &ParaShape, b: &ParaShape) -> bool {
    a.alignment == b.alignment
        && a.margin_left == b.margin_left
        && a.margin_right == b.margin_right
        && a.indent == b.indent
        && a.space_before == b.space_before
        && a.space_after == b.space_after
        && a.line_spacing_kind == b.line_spacing_kind
        && a.line_spacing_value == b.line_spacing_value
        && a.tab_def_id == b.tab_def_id
        && a.border_fill_id == b.border_fill_id
        && a.heading_kind == b.heading_kind
        && a.heading_id == b.heading_id
        && a.heading_level == b.heading_level
        && a.keep_with_next == b.keep_with_next
        && a.keep_lines_together == b.keep_lines_together
        && a.page_break_before == b.page_break_before
}

fn find_max_table_id(doc: &Document) -> u32 {
    fn walk_para(p: &Paragraph, max_id: &mut u32) {
        for t in p.tables() {
            *max_id = (*max_id).max(t.id);
            for r in &t.rows {
                for c in &r.cells {
                    for cp in &c.paragraphs {
                        walk_para(cp, max_id);
                    }
                }
            }
        }
    }
    let mut max_id = 0u32;
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            walk_para(p, &mut max_id);
        }
    }
    max_id
}

// ---------------------------------------------------------------------------
// 3. Paste Deserializers (HTML5, RTF 1.9, GFM Markdown, Plain Text / TSV)
// ---------------------------------------------------------------------------

/// Parse HTML5 clipboard markup (sanitizing `<script>`/`<style>`/`javascript:`) into a [`DocumentFragment`].
pub fn parse_html_to_fragment(raw_html: &str) -> DocumentFragment {
    // 1. Slice Windows/macOS StartFragment..EndFragment if present.
    let sliced = if let Some(s) = raw_html.find("<!--StartFragment-->") {
        let after = &raw_html[s + "<!--StartFragment-->".len()..];
        if let Some(e) = after.find("<!--EndFragment-->") {
            &after[..e]
        } else {
            after
        }
    } else {
        raw_html
    };

    // 2. Strip dangerous `<script>...</script>` and `<style>...</style>` blocks.
    let clean = strip_tag_block(&strip_tag_block(sliced, "script"), "style");

    let mut doc_info = DocInfo::default();
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut current_para: Option<Paragraph> = None;
    let mut style_stack: Vec<CharShape> = vec![CharShape::default()];
    let mut active_href: Option<String> = None;

    let bytes = clean.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(close_rel) = clean[i..].find('>') else {
                break;
            };
            let tag_inner = clean[i + 1..i + close_rel].trim();
            i += close_rel + 1;

            if tag_inner.starts_with("!--") || tag_inner.starts_with('!') {
                continue;
            }
            let is_closing = tag_inner.starts_with('/');
            let self_closing = tag_inner.ends_with('/');
            let body = tag_inner
                .trim_start_matches('/')
                .trim_end_matches('/')
                .trim();
            let tag_name = body
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            if !is_closing {
                match tag_name.as_str() {
                    "table" => {
                        if let Some(p) = current_para.take()
                            && !p.runs.is_empty()
                        {
                            paragraphs.push(p);
                        }
                        // Extract entire `<table>...</table>` block
                        if let Some(tbl_end) = find_closing_tag_ci(&clean[i..], "table") {
                            let tbl_inner = &clean[i..i + tbl_end];
                            let tbl = parse_html_table(tbl_inner, &mut doc_info);
                            paragraphs.push(Paragraph::with_table(tbl));
                            // Advance past `</table>`
                            if let Some(gt) = clean[i + tbl_end..].find('>') {
                                i = i + tbl_end + gt + 1;
                            } else {
                                i = clean.len();
                            }
                        }
                    }
                    "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" => {
                        if let Some(p) = current_para.take()
                            && !p.runs.is_empty()
                        {
                            paragraphs.push(p);
                        }
                        let mut ps = ParaShape::default();
                        if let Some(level) = tag_name
                            .strip_prefix('h')
                            .and_then(|d| d.parse::<u8>().ok())
                        {
                            ps.heading_kind = HeadingKind::Outline;
                            ps.heading_level = level.saturating_sub(1);
                        } else if tag_name == "li" {
                            ps.heading_kind = HeadingKind::Bullet;
                        }
                        if let Some(st_attr) = extract_html_attr(body, "style") {
                            apply_css_to_para_shape(&st_attr, &mut ps);
                        }
                        let ps_id = intern_para_shape(&mut doc_info, ps);
                        current_para = Some(Paragraph {
                            para_shape_id: ps_id,
                            ..Paragraph::default()
                        });
                    }
                    "br" => {
                        let p = current_para.get_or_insert_with(Paragraph::default);
                        let cs_id = intern_char_shape(
                            &mut doc_info,
                            style_stack.last().cloned().unwrap_or_default(),
                        );
                        p.runs.push(Run::control(cs_id, InlineControl::LineBreak));
                    }
                    "b" | "strong" => {
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        next.bold = true;
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "i" | "em" => {
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        next.italic = true;
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "u" => {
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        next.underline = UnderlineKind::Bottom;
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "s" | "del" | "strike" => {
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        next.strikeout = true;
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "sup" => {
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        next.superscript = true;
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "sub" => {
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        next.subscript = true;
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "span" => {
                        if let Some(eq_script) = extract_html_attr(body, "data-hwp-eq") {
                            let script = html_unescape(&eq_script);
                            let p = current_para.get_or_insert_with(Paragraph::default);
                            let cs_id = intern_char_shape(
                                &mut doc_info,
                                style_stack.last().cloned().unwrap_or_default(),
                            );
                            p.runs.push(Run::control(
                                cs_id,
                                InlineControl::Equation(EquationObject::new(script)),
                            ));
                            if !self_closing
                                && let Some(end_span) = find_closing_tag_ci(&clean[i..], "span")
                                && let Some(gt) = clean[i + end_span..].find('>')
                            {
                                i = i + end_span + gt + 1;
                            }
                            continue;
                        }
                        let mut next = style_stack.last().cloned().unwrap_or_default();
                        if let Some(st_attr) = extract_html_attr(body, "style") {
                            apply_css_to_char_shape(&st_attr, &mut next, &mut doc_info);
                        }
                        if !self_closing {
                            style_stack.push(next);
                        }
                    }
                    "a" => {
                        if let Some(href) = extract_html_attr(body, "href") {
                            let decoded = html_unescape(&href);
                            // Sanitize javascript: / vbscript: URLs!
                            let lower = decoded.trim().to_ascii_lowercase();
                            if !lower.starts_with("javascript:") && !lower.starts_with("vbscript:")
                            {
                                active_href = Some(decoded);
                            }
                        }
                    }
                    "img" => {
                        let alt = extract_html_attr(body, "alt")
                            .map(|s| html_unescape(&s))
                            .unwrap_or_default();
                        let w_px = extract_html_attr(body, "width")
                            .and_then(|s| s.parse::<f64>().ok())
                            .unwrap_or(120.0);
                        let h_px = extract_html_attr(body, "height")
                            .and_then(|s| s.parse::<f64>().ok())
                            .unwrap_or(80.0);
                        let mut bin_item_id = 0u16;
                        if let Some(src_attr) = extract_html_attr(body, "src")
                            && let Some((ext, data)) = decode_data_uri_image(&src_attr)
                        {
                            let id = doc_info
                                .bin_data
                                .iter()
                                .map(|b| b.id)
                                .max()
                                .map_or(1, |m| m + 1);
                            doc_info.bin_data.push(BinDataItem {
                                id,
                                name: format!("BIN{id:04X}.{ext}"),
                                ext,
                                data,
                            });
                            bin_item_id = id;
                        }
                        let p = current_para.get_or_insert_with(Paragraph::default);
                        p.runs.push(Run::control(
                            0,
                            InlineControl::Picture(PictureObject {
                                bin_item_id,
                                width: HwpUnit::from_pt(w_px * 0.75),
                                height: HwpUnit::from_pt(h_px * 0.75),
                                treat_as_char: true,
                                wrap_mode: TextWrapMode::TopAndBottom,
                                alt_text: alt,
                            }),
                        ));
                    }
                    _ => {}
                }
            } else {
                match tag_name.as_str() {
                    "p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" => {
                        if let Some(p) = current_para.take() {
                            paragraphs.push(p);
                        }
                    }
                    "b" | "strong" | "i" | "em" | "u" | "s" | "del" | "strike" | "sup" | "sub"
                    | "span" => {
                        if style_stack.len() > 1 {
                            style_stack.pop();
                        }
                    }
                    "a" => {
                        active_href = None;
                    }
                    _ => {}
                }
            }
        } else {
            let next_lt = clean[i..].find('<').map_or(clean.len(), |r| i + r);
            let raw_text = &clean[i..next_lt];
            i = next_lt;

            let unescaped = html_unescape(raw_text);
            if unescaped.trim().is_empty() && current_para.is_none() {
                continue;
            }
            if !unescaped.is_empty() {
                let p = current_para.get_or_insert_with(Paragraph::default);
                let cs_id = intern_char_shape(
                    &mut doc_info,
                    style_stack.last().cloned().unwrap_or_default(),
                );
                if let Some(ref href) = active_href {
                    p.runs.push(Run::control(
                        cs_id,
                        InlineControl::Field(FieldControl {
                            kind: FieldKind::Hyperlink,
                            name: String::new(),
                            command: href.clone(),
                            instruction: String::new(),
                            text: unescaped,
                        }),
                    ));
                } else {
                    p.runs.push(Run::text(cs_id, unescaped));
                }
            }
        }
    }

    if let Some(p) = current_para.take()
        && !p.runs.is_empty()
    {
        paragraphs.push(p);
    }

    DocumentFragment {
        doc_info,
        paragraphs,
        cell_grid: None,
    }
}

fn parse_html_table(inner_html: &str, doc_info: &mut DocInfo) -> Table {
    let mut rows_out: Vec<TableRow> = Vec::new();
    let mut max_cols = 1usize;

    let mut pos = 0usize;
    let mut r_idx = 0usize;
    while let Some(tr_start) = find_opening_tag_ci(&inner_html[pos..], "tr") {
        let abs_tr = pos + tr_start;
        let Some(gt) = inner_html[abs_tr..].find('>') else {
            break;
        };
        let content_start = abs_tr + gt + 1;
        let tr_end = find_closing_tag_ci(&inner_html[content_start..], "tr")
            .map_or(inner_html.len(), |r| content_start + r);
        let tr_body = &inner_html[content_start..tr_end];

        let mut cells = Vec::new();
        let mut c_pos = 0usize;
        let mut col_cursor = 0usize;
        while c_pos < tr_body.len() {
            let td_hit = find_opening_tag_ci(&tr_body[c_pos..], "td");
            let th_hit = find_opening_tag_ci(&tr_body[c_pos..], "th");
            let (cell_start, tag) = match (td_hit, th_hit) {
                (Some(a), Some(b)) => {
                    if a <= b {
                        (a, "td")
                    } else {
                        (b, "th")
                    }
                }
                (Some(a), None) => (a, "td"),
                (None, Some(b)) => (b, "th"),
                (None, None) => break,
            };
            let abs_cell = c_pos + cell_start;
            let Some(c_gt) = tr_body[abs_cell..].find('>') else {
                break;
            };
            let tag_header = &tr_body[abs_cell + 1..abs_cell + c_gt];
            let cell_inner_start = abs_cell + c_gt + 1;
            let cell_end = find_closing_tag_ci(&tr_body[cell_inner_start..], tag)
                .map_or(tr_body.len(), |r| cell_inner_start + r);
            let cell_inner = &tr_body[cell_inner_start..cell_end];

            let col_span = extract_html_attr(tag_header, "colspan")
                .and_then(|v| v.parse::<u16>().ok())
                .unwrap_or(1)
                .max(1);
            let row_span = extract_html_attr(tag_header, "rowspan")
                .and_then(|v| v.parse::<u16>().ok())
                .unwrap_or(1)
                .max(1);

            let sub_frag = parse_html_to_fragment(cell_inner);
            let mut sub_paras = sub_frag.paragraphs;
            let _ = merge_foreign_doc_info(
                doc_info,
                &sub_frag.doc_info,
                &mut sub_paras,
                None,
                0,
                16 * 1024 * 1024,
            );
            if sub_paras.is_empty() {
                sub_paras.push(Paragraph::default());
            }

            let mut cell =
                TableCell::simple(col_cursor as u16, r_idx as u16, HwpUnit::from_mm(35.0), "");
            cell.col_span = col_span;
            cell.row_span = row_span;
            cell.is_header = tag == "th";
            cell.paragraphs = sub_paras;
            if let Some(st) = extract_html_attr(tag_header, "style")
                && let Some(bg) =
                    extract_css_prop(&st, "background-color").and_then(parse_css_color)
            {
                let bf = BorderFill::solid_box(0, Some(bg));
                cell.border_fill_id = intern_border_fill(doc_info, bf);
            }
            cells.push(cell);
            col_cursor += usize::from(col_span);
            max_cols = max_cols.max(col_cursor);

            c_pos = if let Some(close_gt) = tr_body[cell_end..].find('>') {
                cell_end + close_gt + 1
            } else {
                tr_body.len()
            };
        }

        if !cells.is_empty() {
            rows_out.push(TableRow { cells });
            r_idx += 1;
        }
        pos = if let Some(close_gt) = inner_html[tr_end..].find('>') {
            tr_end + close_gt + 1
        } else {
            inner_html.len()
        };
    }

    let mut tbl = Table::new_grid(
        1,
        rows_out.len().max(1) as u16,
        max_cols as u16,
        HwpUnit::from_mm(150.0),
    );
    if !rows_out.is_empty() {
        tbl.rows = rows_out;
        tbl.row_count = tbl.rows.len() as u16;
        tbl.col_count = max_cols as u16;
    }
    tbl
}

/// Parse minimal/standard RTF 1.9 (`\fonttbl`, `\colortbl`, `\ucN`, `\uN`, `\'hh`, `\b`, `\i`, `\ul`,
/// `\strike`, `\fsN`, `\cfN`, `\ql`/`\qc`/`\qr`/`\qj`, `\par`, `\tab`, `\trowd` tables) into IR.
pub fn parse_rtf_to_fragment(rtf: &str) -> DocumentFragment {
    let mut doc_info = DocInfo::default();
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut current_runs: Vec<Run> = Vec::new();
    let mut current_align = Alignment::Justify;

    let mut colors: Vec<Option<ColorRef>> = Vec::new();
    let mut in_table_row = false;
    let mut table_rows: Vec<TableRow> = Vec::new();
    let mut current_row_cells: Vec<TableCell> = Vec::new();

    #[derive(Clone)]
    struct RtfState {
        cs: CharShape,
        uc_skip: usize,
        ignore_group: bool,
    }

    let mut stack = vec![RtfState {
        cs: CharShape::default(),
        uc_skip: 1,
        ignore_group: false,
    }];

    // Pre-parse \colortbl if present
    if let Some(ct_pos) = rtf.find("\\colortbl")
        && let Some(end_rel) = rtf[ct_pos..].find('}')
    {
        let ct_str = &rtf[ct_pos + "\\colortbl".len()..ct_pos + end_rel];
        for entry in ct_str.split(';') {
            let e = entry.trim();
            if e.is_empty() {
                colors.push(None);
            } else {
                let r = extract_rtf_num(e, "\\red").unwrap_or(0).clamp(0, 255) as u8;
                let g = extract_rtf_num(e, "\\green").unwrap_or(0).clamp(0, 255) as u8;
                let b = extract_rtf_num(e, "\\blue").unwrap_or(0).clamp(0, 255) as u8;
                colors.push(Some(ColorRef::rgb(r, g, b)));
            }
        }
    }

    let bytes = rtf.as_bytes();
    let mut i = 0usize;
    let mut pending_text = String::new();
    let mut pending_surrogate_hi: Option<u16> = None;

    let flush_text =
        |pending: &mut String, runs: &mut Vec<Run>, cs: &CharShape, info: &mut DocInfo| {
            if !pending.is_empty() {
                let cs_id = intern_char_shape(info, cs.clone());
                runs.push(Run::text(cs_id, std::mem::take(pending)));
            }
        };

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'{' => {
                let top = stack.last().cloned().unwrap();
                flush_text(&mut pending_text, &mut current_runs, &top.cs, &mut doc_info);
                stack.push(top);
                i += 1;
            }
            b'}' => {
                if let Some(top) = stack.last().cloned() {
                    flush_text(&mut pending_text, &mut current_runs, &top.cs, &mut doc_info);
                }
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                let next_b = bytes[i];
                if matches!(next_b, b'\\' | b'{' | b'}') {
                    if !stack.last().unwrap().ignore_group {
                        pending_text.push(next_b as char);
                    }
                    i += 1;
                    continue;
                }
                if next_b == b'*' {
                    stack.last_mut().unwrap().ignore_group = true;
                    i += 1;
                    continue;
                }
                if next_b == b'\'' {
                    // Hex escape \'hh
                    if i + 2 < bytes.len() {
                        let hex = &rtf[i + 1..i + 3];
                        if let Ok(val) = u8::from_str_radix(hex, 16)
                            && !stack.last().unwrap().ignore_group
                        {
                            pending_text.push(val as char);
                        }
                        i += 3;
                    } else {
                        i += 1;
                    }
                    continue;
                }
                if next_b == b'~' {
                    if !stack.last().unwrap().ignore_group {
                        pending_text.push('\u{00A0}');
                    }
                    i += 1;
                    continue;
                }

                // Read control word ASCII letters
                let word_start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word = &rtf[word_start..i];

                // Optional signed integer parameter
                let param_start = i;
                if i < bytes.len() && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) {
                    if bytes[i] == b'-' {
                        i += 1;
                    }
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let param: Option<i32> = if i > param_start {
                    rtf[param_start..i].parse().ok()
                } else {
                    None
                };
                // Consume single trailing delimiter space if present
                if i < bytes.len() && bytes[i] == b' ' {
                    i += 1;
                }

                if matches!(
                    word,
                    "fonttbl" | "colortbl" | "stylesheet" | "info" | "pict" | "header" | "footer"
                ) {
                    stack.last_mut().unwrap().ignore_group = true;
                    continue;
                }
                if stack.last().unwrap().ignore_group {
                    continue;
                }

                match word {
                    "uc" => {
                        if let Some(n) = param {
                            stack.last_mut().unwrap().uc_skip = n.max(0) as usize;
                        }
                    }
                    "u" => {
                        if let Some(n) = param {
                            let code_unit = (n as i16) as u16;
                            if (0xD800..=0xDBFF).contains(&code_unit) {
                                pending_surrogate_hi = Some(code_unit);
                            } else if (0xDC00..=0xDFFF).contains(&code_unit) {
                                if let Some(hi) = pending_surrogate_hi.take() {
                                    let combined = 0x10000
                                        + ((u32::from(hi - 0xD800) << 10)
                                            | u32::from(code_unit - 0xDC00));
                                    if let Some(ch) = char::from_u32(combined) {
                                        pending_text.push(ch);
                                    }
                                }
                            } else {
                                pending_surrogate_hi = None;
                                if let Some(ch) = char::from_u32(u32::from(code_unit)) {
                                    pending_text.push(ch);
                                }
                            }
                            // Skip `uc_skip` ANSI fallback chars (e.g. `?`)
                            let skip = stack.last().unwrap().uc_skip;
                            let mut skipped = 0;
                            while skipped < skip
                                && i < bytes.len()
                                && bytes[i] != b'\\'
                                && bytes[i] != b'}'
                            {
                                i += 1;
                                skipped += 1;
                            }
                        }
                    }
                    "b" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        stack.last_mut().unwrap().cs.bold = param.unwrap_or(1) != 0;
                    }
                    "i" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        stack.last_mut().unwrap().cs.italic = param.unwrap_or(1) != 0;
                    }
                    "ul" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        stack.last_mut().unwrap().cs.underline = if param.unwrap_or(1) != 0 {
                            UnderlineKind::Bottom
                        } else {
                            UnderlineKind::None
                        };
                    }
                    "ulnone" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        stack.last_mut().unwrap().cs.underline = UnderlineKind::None;
                    }
                    "strike" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        stack.last_mut().unwrap().cs.strikeout = param.unwrap_or(1) != 0;
                    }
                    "fs" => {
                        if let Some(half_pt) = param {
                            let top = stack.last().unwrap().cs.clone();
                            flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                            stack.last_mut().unwrap().cs.base_size =
                                HwpUnit::from_pt(f64::from(half_pt.max(2)) / 2.0);
                        }
                    }
                    "cf" => {
                        if let Some(idx) = param
                            && idx >= 0
                            && let Some(Some(col)) = colors.get(idx as usize).copied()
                        {
                            let top = stack.last().unwrap().cs.clone();
                            flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                            stack.last_mut().unwrap().cs.text_color = col;
                        }
                    }
                    "ql" => current_align = Alignment::Left,
                    "qc" => current_align = Alignment::Center,
                    "qr" => current_align = Alignment::Right,
                    "qj" => current_align = Alignment::Justify,
                    "tab" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        current_runs.push(Run::control(0, InlineControl::Tab));
                    }
                    "line" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        current_runs.push(Run::control(0, InlineControl::LineBreak));
                    }
                    "trowd" => {
                        in_table_row = true;
                        current_row_cells.clear();
                    }
                    "cell" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        let col = current_row_cells.len() as u16;
                        let row = table_rows.len() as u16;
                        let mut cell = TableCell::simple(col, row, HwpUnit::from_mm(35.0), "");
                        cell.paragraphs = vec![Paragraph {
                            runs: std::mem::take(&mut current_runs),
                            ..Paragraph::default()
                        }];
                        current_row_cells.push(cell);
                    }
                    "row" => {
                        if !current_row_cells.is_empty() {
                            table_rows.push(TableRow {
                                cells: std::mem::take(&mut current_row_cells),
                            });
                        }
                        in_table_row = false;
                    }
                    "par" => {
                        let top = stack.last().unwrap().cs.clone();
                        flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
                        if !in_table_row && !table_rows.is_empty() {
                            let cols =
                                table_rows.iter().map(|r| r.cells.len()).max().unwrap_or(1) as u16;
                            let mut tbl = Table::new_grid(
                                1,
                                table_rows.len() as u16,
                                cols,
                                HwpUnit::from_mm(150.0),
                            );
                            tbl.rows = std::mem::take(&mut table_rows);
                            paragraphs.push(Paragraph::with_table(tbl));
                        }
                        let ps = ParaShape {
                            alignment: current_align,
                            ..ParaShape::default()
                        };
                        let ps_id = intern_para_shape(&mut doc_info, ps);
                        paragraphs.push(Paragraph {
                            para_shape_id: ps_id,
                            runs: std::mem::take(&mut current_runs),
                            ..Paragraph::default()
                        });
                    }
                    _ => {}
                }
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            _ => {
                if !stack.last().unwrap().ignore_group {
                    if let Some(ch) = rtf[i..].chars().next() {
                        pending_text.push(ch);
                        i += ch.len_utf8();
                    } else {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
        }
    }

    let top = stack.last().unwrap().cs.clone();
    flush_text(&mut pending_text, &mut current_runs, &top, &mut doc_info);
    if !table_rows.is_empty() {
        let cols = table_rows.iter().map(|r| r.cells.len()).max().unwrap_or(1) as u16;
        let mut tbl = Table::new_grid(1, table_rows.len() as u16, cols, HwpUnit::from_mm(150.0));
        tbl.rows = table_rows;
        paragraphs.push(Paragraph::with_table(tbl));
    }
    if !current_runs.is_empty() {
        let ps = ParaShape {
            alignment: current_align,
            ..ParaShape::default()
        };
        let ps_id = intern_para_shape(&mut doc_info, ps);
        paragraphs.push(Paragraph {
            para_shape_id: ps_id,
            runs: current_runs,
            ..Paragraph::default()
        });
    }

    DocumentFragment {
        doc_info,
        paragraphs,
        cell_grid: None,
    }
}

/// Parse GFM Markdown (headings, bold/italic/strike, links, lists, pipe tables, `$...$` equations) into IR.
pub fn parse_markdown_to_fragment(md: &str) -> DocumentFragment {
    let mut doc_info = DocInfo::default();
    let mut paragraphs = Vec::new();
    let lines: Vec<&str> = md.lines().collect();
    let mut idx = 0usize;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }

        // GFM Pipe Table detection
        if trimmed.starts_with('|')
            && idx + 1 < lines.len()
            && is_gfm_table_separator(lines[idx + 1])
        {
            let mut tbl_rows: Vec<Vec<String>> = Vec::new();
            tbl_rows.push(split_gfm_row(trimmed));
            idx += 2; // skip header + separator
            while idx < lines.len() && lines[idx].trim().starts_with('|') {
                tbl_rows.push(split_gfm_row(lines[idx].trim()));
                idx += 1;
            }
            let max_cols = tbl_rows.iter().map(Vec::len).max().unwrap_or(1);
            let mut tbl = Table::new_grid(
                1,
                tbl_rows.len() as u16,
                max_cols as u16,
                HwpUnit::from_mm(150.0),
            );
            tbl.rows = tbl_rows
                .iter()
                .enumerate()
                .map(|(r, cells)| TableRow {
                    cells: (0..max_cols)
                        .map(|c| {
                            let txt = cells.get(c).map(String::as_str).unwrap_or("");
                            let mut cell =
                                TableCell::simple(c as u16, r as u16, HwpUnit::from_mm(35.0), "");
                            cell.is_header = r == 0;
                            cell.paragraphs = vec![Paragraph {
                                runs: parse_md_inline_runs(txt, &mut doc_info),
                                ..Paragraph::default()
                            }];
                            cell
                        })
                        .collect(),
                })
                .collect();
            paragraphs.push(Paragraph::with_table(tbl));
            continue;
        }

        // Display math block `$$...$$`
        if trimmed.starts_with("$$") && trimmed.ends_with("$$") && trimmed.len() >= 4 {
            let script = trimmed[2..trimmed.len() - 2].trim();
            paragraphs.push(Paragraph::with_equation(EquationObject::new(script)));
            idx += 1;
            continue;
        }

        // Headings `# .. ######`
        let hash_count = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hash_count) && trimmed.as_bytes().get(hash_count) == Some(&b' ') {
            let body = trimmed[hash_count + 1..].trim();
            let ps = ParaShape {
                heading_kind: HeadingKind::Outline,
                heading_level: (hash_count - 1) as u8,
                ..ParaShape::default()
            };
            let ps_id = intern_para_shape(&mut doc_info, ps);
            paragraphs.push(Paragraph {
                para_shape_id: ps_id,
                runs: parse_md_inline_runs(body, &mut doc_info),
                ..Paragraph::default()
            });
            idx += 1;
            continue;
        }

        // Unordered list `- ` or `* `
        let indent_spaces = line.bytes().take_while(|&b| b == b' ').count();
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let ps = ParaShape {
                heading_kind: HeadingKind::Bullet,
                heading_level: ((indent_spaces / 2) as u8).min(9),
                ..ParaShape::default()
            };
            let ps_id = intern_para_shape(&mut doc_info, ps);
            paragraphs.push(Paragraph {
                para_shape_id: ps_id,
                runs: parse_md_inline_runs(rest, &mut doc_info),
                ..Paragraph::default()
            });
            idx += 1;
            continue;
        }

        // Ordered list `1. `
        if let Some(dot_pos) = trimmed.find(". ")
            && dot_pos > 0
            && trimmed[..dot_pos].bytes().all(|b| b.is_ascii_digit())
        {
            let rest = &trimmed[dot_pos + 2..];
            let ps = ParaShape {
                heading_kind: HeadingKind::Number,
                heading_level: ((indent_spaces / 2) as u8).min(9),
                ..ParaShape::default()
            };
            let ps_id = intern_para_shape(&mut doc_info, ps);
            paragraphs.push(Paragraph {
                para_shape_id: ps_id,
                runs: parse_md_inline_runs(rest, &mut doc_info),
                ..Paragraph::default()
            });
            idx += 1;
            continue;
        }

        // Regular paragraph
        paragraphs.push(Paragraph {
            runs: parse_md_inline_runs(trimmed, &mut doc_info),
            ..Paragraph::default()
        });
        idx += 1;
    }

    DocumentFragment {
        doc_info,
        paragraphs,
        cell_grid: None,
    }
}

fn parse_md_inline_runs(input: &str, doc_info: &mut DocInfo) -> Vec<Run> {
    let mut runs = Vec::new();
    let mut buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    let flush_plain = |b: &mut String, out: &mut Vec<Run>| {
        if !b.is_empty() {
            out.push(Run::text(0, std::mem::take(b)));
        }
    };

    while i < bytes.len() {
        // Bold+Italic `***...***`
        if input[i..].starts_with("***")
            && let Some(end) = input[i + 3..].find("***")
        {
            flush_plain(&mut buf, &mut runs);
            let cs_id = intern_char_shape(
                doc_info,
                CharShape {
                    bold: true,
                    italic: true,
                    ..CharShape::default()
                },
            );
            runs.push(Run::text(cs_id, &input[i + 3..i + 3 + end]));
            i += 6 + end;
            continue;
        }
        // Bold `**...**`
        if input[i..].starts_with("**")
            && let Some(end) = input[i + 2..].find("**")
        {
            flush_plain(&mut buf, &mut runs);
            let cs_id = intern_char_shape(
                doc_info,
                CharShape {
                    bold: true,
                    ..CharShape::default()
                },
            );
            runs.push(Run::text(cs_id, &input[i + 2..i + 2 + end]));
            i += 4 + end;
            continue;
        }
        // Strike `~~...~~`
        if input[i..].starts_with("~~")
            && let Some(end) = input[i + 2..].find("~~")
        {
            flush_plain(&mut buf, &mut runs);
            let cs_id = intern_char_shape(
                doc_info,
                CharShape {
                    strikeout: true,
                    ..CharShape::default()
                },
            );
            runs.push(Run::text(cs_id, &input[i + 2..i + 2 + end]));
            i += 4 + end;
            continue;
        }
        // Italic `*...*`
        if bytes[i] == b'*'
            && let Some(end) = input[i + 1..].find('*')
            && end > 0
        {
            flush_plain(&mut buf, &mut runs);
            let cs_id = intern_char_shape(
                doc_info,
                CharShape {
                    italic: true,
                    ..CharShape::default()
                },
            );
            runs.push(Run::text(cs_id, &input[i + 1..i + 1 + end]));
            i += 2 + end;
            continue;
        }
        // Inline equation `$...$`
        if bytes[i] == b'$'
            && !input[i..].starts_with("$$")
            && let Some(end) = input[i + 1..].find('$')
            && end > 0
        {
            flush_plain(&mut buf, &mut runs);
            runs.push(Run::control(
                0,
                InlineControl::Equation(EquationObject::new(&input[i + 1..i + 1 + end])),
            ));
            i += 2 + end;
            continue;
        }
        // Inline link `[label](url)`
        if bytes[i] == b'['
            && let Some(mid) = input[i + 1..].find("](")
            && let Some(close) = input[i + 1 + mid + 2..].find(')')
        {
            let label = &input[i + 1..i + 1 + mid];
            let url = &input[i + 1 + mid + 2..i + 1 + mid + 2 + close];
            let lower = url.trim().to_ascii_lowercase();
            if !lower.starts_with("javascript:") {
                flush_plain(&mut buf, &mut runs);
                runs.push(Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::Hyperlink,
                        name: String::new(),
                        command: url.to_string(),
                        instruction: String::new(),
                        text: label.to_string(),
                    }),
                ));
                i = i + 1 + mid + 2 + close + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    flush_plain(&mut buf, &mut runs);
    runs
}

/// Parse plain text (or TSV when `as_tsv_grid` is true and tabs are present) into a [`DocumentFragment`].
pub fn parse_plain_text_to_fragment(text: &str, as_tsv_grid: bool) -> DocumentFragment {
    let normalized = text.replace("\r\n", "\n");
    if as_tsv_grid && normalized.contains('\t') {
        let rows_raw: Vec<Vec<&str>> = normalized
            .split('\n')
            .map(|l| l.split('\t').collect())
            .collect();
        let cols = rows_raw.iter().map(Vec::len).max().unwrap_or(1);
        let cells: Vec<Vec<TableCell>> = rows_raw
            .iter()
            .enumerate()
            .map(|(r, row)| {
                (0..cols)
                    .map(|c| {
                        let val = row.get(c).copied().unwrap_or("");
                        TableCell::simple(c as u16, r as u16, HwpUnit::from_mm(35.0), val)
                    })
                    .collect()
            })
            .collect();
        return DocumentFragment {
            doc_info: DocInfo::default(),
            paragraphs: Vec::new(),
            cell_grid: Some(CopiedCellGrid {
                rows: cells.len(),
                cols,
                cells,
            }),
        };
    }

    let paragraphs = normalized.split('\n').map(Paragraph::from_text).collect();
    DocumentFragment {
        doc_info: DocInfo::default(),
        paragraphs,
        cell_grid: None,
    }
}

/// Decode the highest-priority available format from `payload` according to `mode`.
pub fn decode_clipboard_payload(
    payload: &ClipboardPayload,
    mode: PasteMode,
    in_table_cell: bool,
) -> Result<(DocumentFragment, &'static str)> {
    if mode == PasteMode::PlainTextOnly {
        return Ok((
            parse_plain_text_to_fragment(&payload.plain_text, in_table_cell),
            "plain_text",
        ));
    }
    if !payload.hwpx_fragment.is_empty() {
        return Ok((
            parse_hwpx_fragment(&payload.hwpx_fragment)?,
            "hwpx_fragment",
        ));
    }
    if !payload.html.is_empty() {
        return Ok((parse_html_to_fragment(&payload.html), "html"));
    }
    if !payload.rtf.is_empty() {
        return Ok((parse_rtf_to_fragment(&payload.rtf), "rtf"));
    }
    if !payload.markdown.is_empty() {
        return Ok((parse_markdown_to_fragment(&payload.markdown), "markdown"));
    }
    Ok((
        parse_plain_text_to_fragment(&payload.plain_text, in_table_cell),
        "plain_text",
    ))
}

// ---------------------------------------------------------------------------
// 4. Atomic Paste Execution into `DocumentCore`
// ---------------------------------------------------------------------------

/// Paste `payload` into `core` at `selection` inside ONE atomic Undoable `DocumentCore` transaction,
/// automatically deduplicating/remapping foreign `DocInfo` entries and handling table-to-table & transposed paste.
pub fn paste_clipboard(
    core: &mut DocumentCore,
    selection: &EditorSelection,
    payload: &ClipboardPayload,
    mode: PasteMode,
    opts: &ClipboardOptions,
) -> Result<PasteResult> {
    let target_pos = selection
        .primary_position()
        .ok_or_else(|| Hwp2xError::Command("Cannot paste onto an object selection".to_string()))?;
    let in_table = target_pos.path.is_in_table();

    let (mut frag, source_format) = decode_clipboard_payload(payload, mode, in_table)?;
    if frag.paragraphs.is_empty() && frag.cell_grid.is_none() {
        return Ok(PasteResult {
            new_selection: selection.clone(),
            source_format,
            paragraphs_inserted: 0,
            cells_written: 0,
            remap_report: DocInfoRemapReport::default(),
        });
    }

    // If pasting a single-table fragment into a table cell, promote it to a `CopiedCellGrid`.
    if in_table
        && frag.cell_grid.is_none()
        && frag.paragraphs.len() == 1
        && let Some(tbl) = frag.paragraphs[0].tables().next()
    {
        let grid_cells: Vec<Vec<TableCell>> = tbl.rows.iter().map(|r| r.cells.clone()).collect();
        frag.cell_grid = Some(CopiedCellGrid {
            rows: tbl.rows.len(),
            cols: usize::from(tbl.col_count.max(1)),
            cells: grid_cells,
        });
    }

    if mode == PasteMode::TransposeTable
        && let Some(grid) = frag.cell_grid.take()
    {
        frag.cell_grid = Some(grid.transposed());
    }

    let dirty = if in_table {
        dirty_region_for_path(&target_pos.path)
    } else {
        DirtyRegion::Full
    };

    let auto_expand = opts.auto_expand_table_on_paste;
    let max_bindata = opts.max_bindata_paste_bytes;
    let sel_clone = selection.clone();

    super::commit_editor_mutation(core, "PasteClipboard", dirty, |doc| {
        let max_tbl_id = find_max_table_id(doc);
        let remap_report = if mode == PasteMode::MatchDestinationStyle {
            // Strip source shapes so destination paragraph/char shapes apply uniformly.
            let dest_cs = super::char_shape_at_position(doc, &target_pos);
            let dest_ps = resolve_paragraph(doc, &target_pos.path).map_or(0, |p| p.para_shape_id);
            for p in &mut frag.paragraphs {
                p.para_shape_id = dest_ps;
                p.style_id = 0;
                for r in &mut p.runs {
                    r.char_shape_id = dest_cs;
                }
            }
            DocInfoRemapReport::default()
        } else {
            merge_foreign_doc_info(
                &mut doc.doc_info,
                &frag.doc_info,
                &mut frag.paragraphs,
                frag.cell_grid.as_mut(),
                max_tbl_id,
                max_bindata,
            )?
        };

        // Case A: Table-to-table rectangular cell grid paste
        if let Some(grid) = frag.cell_grid
            && let Some((tbl_addr, dest_row, dest_col)) = match &sel_clone {
                EditorSelection::TableCellRange(cr) => {
                    Some((cr.table_path.clone(), cr.start_row, cr.start_col))
                }
                _ => TableAddress::from_cell_node_path(&target_pos.path),
            }
        {
            let tbl = tbl_addr.resolve_mut(doc).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Destination table missing for grid paste".to_string())
            })?;
            let needed_rows = dest_row + grid.rows;
            let needed_cols = dest_col + grid.cols;

            if auto_expand {
                while tbl.rows.len() < needed_rows {
                    let new_r = tbl.rows.len() as u16;
                    let cols = usize::from(tbl.col_count.max(1));
                    let col_w = HwpUnit::new(tbl.width.raw() / cols as i32);
                    let cells = (0..cols)
                        .map(|c| TableCell::simple(c as u16, new_r, col_w, ""))
                        .collect();
                    tbl.rows.push(TableRow { cells });
                    tbl.row_count = tbl.rows.len() as u16;
                }
                if needed_cols > usize::from(tbl.col_count) {
                    let old_cols = usize::from(tbl.col_count);
                    let col_w = HwpUnit::new(tbl.width.raw() / needed_cols as i32);
                    for (r_idx, row) in tbl.rows.iter_mut().enumerate() {
                        for c in old_cols..needed_cols {
                            row.cells
                                .push(TableCell::simple(c as u16, r_idx as u16, col_w, ""));
                        }
                    }
                    tbl.col_count = needed_cols as u16;
                }
            }

            let mut cells_written = 0usize;
            for (dr, src_row) in grid.cells.iter().enumerate() {
                for src_cell in src_row {
                    let tr = dest_row + dr;
                    let tc = dest_col + usize::from(src_cell.col);
                    if tr < tbl.rows.len()
                        && tc < usize::from(tbl.col_count)
                        && let Some(dst_cell) = tbl.cell_mut(tr, tc)
                    {
                        dst_cell.paragraphs = if src_cell.paragraphs.is_empty() {
                            vec![Paragraph::default()]
                        } else {
                            src_cell.paragraphs.clone()
                        };
                        dst_cell.formula = src_cell.formula.clone();
                        if mode != PasteMode::MatchDestinationStyle {
                            dst_cell.border_fill_id = src_cell.border_fill_id;
                        }
                        cells_written += 1;
                    }
                }
            }

            let end_r =
                (dest_row + grid.rows.saturating_sub(1)).min(tbl.rows.len().saturating_sub(1));
            let end_c =
                (dest_col + grid.cols.saturating_sub(1)).min(usize::from(tbl.col_count.max(1)) - 1);
            let new_range = TableCellRange::from_anchor_focus(
                tbl,
                tbl_addr,
                (dest_row, dest_col),
                (end_r, end_c),
            );
            return Ok(PasteResult {
                new_selection: EditorSelection::TableCellRange(new_range),
                source_format,
                paragraphs_inserted: 0,
                cells_written,
                remap_report,
            });
        }

        // Case B: Text / multi-paragraph paste into any container
        let insertion_pos = match &sel_clone {
            EditorSelection::TextRange(r) if !r.is_collapsed() => {
                let (s, e) = r.ordered();
                super::delete_text_range_in_document(doc, s, e)?
            }
            EditorSelection::MultiRange(set) => {
                let mut pos = target_pos.clone();
                for r in set.ranges_in_reverse_doc_order() {
                    if !r.is_collapsed() {
                        let (s, e) = r.ordered();
                        pos = super::delete_text_range_in_document(doc, s, e)?;
                    }
                }
                pos
            }
            EditorSelection::TableCellRange(cr) => {
                if let Some(tbl) = cr.table_path.resolve_mut(doc) {
                    let grid = CellOwnershipGrid::build(tbl);
                    for &(ar, ac) in &cr.covered_anchors {
                        if let Some(c) = tbl.cell_mut(ar, ac) {
                            c.paragraphs = vec![Paragraph::default()];
                        }
                    }
                    let _ = grid;
                }
                EditorPosition::new(
                    cr.table_path.cell_node_path(cr.start_row, cr.start_col, 0),
                    0,
                )
            }
            _ => target_pos.clone(),
        };

        let inserted_count = frag.paragraphs.len();
        if inserted_count == 1 {
            let pasted = frag.paragraphs.into_iter().next().unwrap();
            let pasted_len = editable_text(&pasted).len();
            let para = resolve_paragraph_mut(doc, &insertion_pos.path).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Paste target paragraph missing".to_string())
            })?;
            super::splice_runs_into_paragraph(para, insertion_pos.byte_offset, pasted.runs);
            let new_pos =
                EditorPosition::new(insertion_pos.path, insertion_pos.byte_offset + pasted_len);
            return Ok(PasteResult {
                new_selection: EditorSelection::Caret(new_pos),
                source_format,
                paragraphs_inserted: 1,
                cells_written: 0,
                remap_report,
            });
        }

        // Multi-paragraph splice inside the owning paragraph list!
        let (list, idx) =
            resolve_paragraph_list_mut(doc, &insertion_pos.path).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Paste target paragraph container missing".to_string())
            })?;
        let tail = super::split_paragraph_in_place(&mut list[idx], insertion_pos.byte_offset);
        let mut iter = frag.paragraphs.into_iter();
        if let Some(first) = iter.next() {
            list[idx].runs.extend(first.runs);
        }
        let mut insert_at = idx + 1;
        let mut last_inserted_len = 0usize;
        let rest: Vec<Paragraph> = iter.collect();
        let rest_len = rest.len();
        for (k, mut p) in rest.into_iter().enumerate() {
            if k + 1 == rest_len {
                last_inserted_len = editable_text(&p).len();
                p.runs.extend(tail.runs.clone());
            }
            list.insert(insert_at, p);
            insert_at += 1;
        }
        let final_idx = insert_at.saturating_sub(1);
        let final_path = replace_leaf_para_index(&insertion_pos.path, final_idx);
        Ok(PasteResult {
            new_selection: EditorSelection::Caret(EditorPosition::new(
                final_path,
                last_inserted_len,
            )),
            source_format,
            paragraphs_inserted: inserted_count,
            cells_written: 0,
            remap_report,
        })
    })
}

pub(crate) fn replace_leaf_para_index(path: &NodePath, new_para: usize) -> NodePath {
    match path {
        NodePath::Body { section, .. } => NodePath::Body {
            section: *section,
            paragraph: new_para,
        },
        NodePath::TableCell {
            section,
            paragraph,
            cell_path,
            ..
        } => NodePath::TableCell {
            section: *section,
            paragraph: *paragraph,
            cell_path: cell_path.clone(),
            cell_para: new_para,
        },
        NodePath::HeaderFooter {
            section,
            is_footer,
            index,
            ..
        } => NodePath::HeaderFooter {
            section: *section,
            is_footer: *is_footer,
            index: *index,
            paragraph: new_para,
        },
        NodePath::Note {
            section,
            paragraph,
            note_idx,
            is_endnote,
            ..
        } => NodePath::Note {
            section: *section,
            paragraph: *paragraph,
            note_idx: *note_idx,
            is_endnote: *is_endnote,
            note_para: new_para,
        },
        NodePath::TextBox {
            section,
            paragraph,
            textbox_idx,
            ..
        } => NodePath::TextBox {
            section: *section,
            paragraph: *paragraph,
            textbox_idx: *textbox_idx,
            sub_para: new_para,
        },
        NodePath::ShapeText {
            section,
            paragraph,
            shape_idx,
            ..
        } => NodePath::ShapeText {
            section: *section,
            paragraph: *paragraph,
            shape_idx: *shape_idx,
            sub_para: new_para,
        },
        NodePath::Caption {
            section,
            paragraph,
            control_idx,
            ..
        } => NodePath::Caption {
            section: *section,
            paragraph: *paragraph,
            control_idx: *control_idx,
            sub_para: new_para,
        },
    }
}

// ---------------------------------------------------------------------------
// Internal Parsing & Interning Helpers
// ---------------------------------------------------------------------------

fn intern_char_shape(info: &mut DocInfo, cs: CharShape) -> u16 {
    if let Some(existing) = info.char_shapes.iter().find(|e| char_shape_eq(e, &cs)) {
        return existing.id;
    }
    info.push_char_shape(cs)
}

fn intern_para_shape(info: &mut DocInfo, ps: ParaShape) -> u16 {
    if let Some(existing) = info.para_shapes.iter().find(|e| para_shape_eq(e, &ps)) {
        return existing.id;
    }
    info.push_para_shape(ps)
}

fn intern_border_fill(info: &mut DocInfo, mut bf: BorderFill) -> u16 {
    if let Some(existing) = info.border_fills.iter().find(|e| border_fill_eq(e, &bf)) {
        return existing.id;
    }
    let id = info
        .border_fills
        .iter()
        .map(|b| b.id)
        .max()
        .map_or(0, |m| m + 1);
    bf.id = id;
    info.border_fills.push(bf);
    id
}

fn strip_tag_block(html: &str, tag: &str) -> String {
    let mut out = html.to_string();
    while let Some(start) = find_opening_tag_ci(&out, tag) {
        let end = find_closing_tag_ci(&out[start..], tag)
            .and_then(|rel| out[start + rel..].find('>').map(|gt| start + rel + gt + 1))
            .unwrap_or(out.len());
        out.replace_range(start..end, "");
    }
    out
}

fn find_opening_tag_ci(s: &str, tag: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let needle = format!("<{}", tag.to_ascii_lowercase());
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&needle) {
        let abs = from + pos;
        let after = lower.as_bytes().get(abs + needle.len()).copied();
        if matches!(after, Some(b' ' | b'>' | b'/' | b'\t' | b'\n' | b'\r')) {
            return Some(abs);
        }
        from = abs + needle.len();
    }
    None
}

fn find_closing_tag_ci(s: &str, tag: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let needle = format!("</{}", tag.to_ascii_lowercase());
    lower.find(&needle)
}

fn extract_html_attr(tag_body: &str, attr_name: &str) -> Option<String> {
    let lower = tag_body.to_ascii_lowercase();
    let needle = format!("{}=", attr_name.to_ascii_lowercase());
    let mut from = 0;
    while let Some(pos) = lower[from..].find(&needle) {
        let abs = from + pos;
        if abs > 0 {
            let prev = lower.as_bytes()[abs - 1];
            if !prev.is_ascii_whitespace() {
                from = abs + needle.len();
                continue;
            }
        }
        let val_start = abs + needle.len();
        let rest = &tag_body[val_start..];
        if let Some(stripped) = rest.strip_prefix('"') {
            let end = stripped.find('"').unwrap_or(stripped.len());
            return Some(stripped[..end].to_string());
        } else if let Some(stripped) = rest.strip_prefix('\'') {
            let end = stripped.find('\'').unwrap_or(stripped.len());
            return Some(stripped[..end].to_string());
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            return Some(rest[..end].to_string());
        }
    }
    None
}

fn html_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#9;", "\t")
        .replace("&nbsp;", "\u{00A0}")
        .replace("&amp;", "&")
}

fn extract_css_prop<'a>(style: &'a str, prop: &str) -> Option<&'a str> {
    for decl in style.split(';') {
        if let Some((k, v)) = decl.split_once(':')
            && k.trim().eq_ignore_ascii_case(prop)
        {
            return Some(v.trim());
        }
    }
    None
}

fn parse_css_color(val: &str) -> Option<ColorRef> {
    let v = val.trim();
    if let Some(hex) = v.strip_prefix('#') {
        if hex.len() == 6 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some(ColorRef::rgb(r, g, b));
        } else if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            return Some(ColorRef::rgb(r, g, b));
        }
    }
    if let Some(inner) = v.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let parts: Vec<u8> = inner
            .split(',')
            .filter_map(|p| p.trim().parse::<u8>().ok())
            .collect();
        if parts.len() == 3 {
            return Some(ColorRef::rgb(parts[0], parts[1], parts[2]));
        }
    }
    None
}

fn apply_css_to_char_shape(style: &str, cs: &mut CharShape, info: &mut DocInfo) {
    if let Some(fw) = extract_css_prop(style, "font-weight")
        && (fw.eq_ignore_ascii_case("bold") || fw.parse::<u32>().is_ok_and(|w| w >= 600))
    {
        cs.bold = true;
    }
    if let Some(fs) = extract_css_prop(style, "font-style")
        && fs.eq_ignore_ascii_case("italic")
    {
        cs.italic = true;
    }
    if let Some(td) = extract_css_prop(style, "text-decoration") {
        let low = td.to_ascii_lowercase();
        if low.contains("underline") {
            cs.underline = UnderlineKind::Bottom;
        }
        if low.contains("line-through") {
            cs.strikeout = true;
        }
    }
    if let Some(sz) = extract_css_prop(style, "font-size") {
        let low = sz.to_ascii_lowercase();
        if let Some(pt_str) = low.strip_suffix("pt")
            && let Ok(pt) = pt_str.trim().parse::<f64>()
        {
            cs.base_size = HwpUnit::from_pt(pt.max(1.0));
        } else if let Some(px_str) = low.strip_suffix("px")
            && let Ok(px) = px_str.trim().parse::<f64>()
        {
            cs.base_size = HwpUnit::from_pt((px * 0.75).max(1.0));
        }
    }
    if let Some(col) = extract_css_prop(style, "color").and_then(parse_css_color) {
        cs.text_color = col;
    }
    if let Some(bg) = extract_css_prop(style, "background-color").and_then(parse_css_color) {
        cs.shade_color = Some(bg);
    }
    if let Some(va) = extract_css_prop(style, "vertical-align") {
        if va.eq_ignore_ascii_case("super") {
            cs.superscript = true;
        } else if va.eq_ignore_ascii_case("sub") {
            cs.subscript = true;
        }
    }
    if let Some(ff) = extract_css_prop(style, "font-family") {
        let primary = ff
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('\'')
            .trim_matches('"');
        if !primary.is_empty() {
            let fid = if let Some(existing) = info.fonts.iter().find(|f| f.name == primary) {
                existing.id
            } else {
                let id = info.fonts.iter().map(|f| f.id).max().map_or(0, |m| m + 1);
                info.fonts.push(FontFace::new(id, primary));
                id
            };
            cs.font_ids = [fid; 7];
        }
    }
}

fn apply_css_to_para_shape(style: &str, ps: &mut ParaShape) {
    if let Some(ta) = extract_css_prop(style, "text-align") {
        ps.alignment = match ta.to_ascii_lowercase().as_str() {
            "left" => Alignment::Left,
            "center" => Alignment::Center,
            "right" => Alignment::Right,
            "justify" => Alignment::Justify,
            _ => ps.alignment,
        };
    }
    if let Some(ml) = extract_css_prop(style, "margin-left")
        && let Some(pt) = ml
            .to_ascii_lowercase()
            .strip_suffix("pt")
            .and_then(|s| s.trim().parse::<f64>().ok())
    {
        ps.margin_left = HwpUnit::from_pt(pt.max(0.0));
    }
    if let Some(ind) = extract_css_prop(style, "text-indent")
        && let Some(pt) = ind
            .to_ascii_lowercase()
            .strip_suffix("pt")
            .and_then(|s| s.trim().parse::<f64>().ok())
    {
        ps.indent = HwpUnit::from_pt(pt);
    }
}

fn decode_data_uri_image(src: &str) -> Option<(String, Vec<u8>)> {
    let rest = src.trim().strip_prefix("data:image/")?;
    let (meta, b64) = rest.split_once(";base64,")?;
    let ext = match meta.to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" => "jpg",
        "gif" => "gif",
        "webp" => "webp",
        "bmp" => "bmp",
        _ => "png",
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .ok()?;
    Some((ext.to_string(), bytes))
}

fn extract_rtf_num(s: &str, key: &str) -> Option<i32> {
    let pos = s.find(key)? + key.len();
    let rest = &s[pos..];
    let end = rest
        .bytes()
        .take_while(|b| *b == b'-' || b.is_ascii_digit())
        .count();
    rest[..end].parse().ok()
}

fn is_gfm_table_separator(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('|')
        && t.contains('-')
        && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn split_gfm_row(line: &str) -> Vec<String> {
    let trimmed = line.trim().trim_start_matches('|').trim_end_matches('|');
    trimmed
        .split('|')
        .map(|cell| cell.trim().replace("\\|", "|"))
        .collect()
}

//! Redline Diff Generator (`redline`).
//!
//! Converts structural word-, paragraph-, and table-level differences between two
//! [`Document`] revisions (`old` -> `new`) into canonical Hancom `TrackChange` markup
//! (`TRACK_INSERT` / `TRACK_DELETE` fields + full [`DocumentLossless`] `TrackChange`,
//! `TrackChangeAuthor`, `TrackChangeConfig`, and `TrackChangeMarker` IR).
//!
//! Fundamental round-trip invariants guaranteed for text, paragraphs, sections, and tables:
//! - `review::accept_all(&mut redline)` reproduces `new`.
//! - `review::reject_all(&mut redline)` reproduces `old`.

use crate::document_core::workflow::review::{
    ChangeScope, coalesce_adjacent_text_runs, list_changes, make_track_change_run,
    sync_lossless_track_changes,
};
use crate::document_core::workflow::{LogicalClock, WorkflowClock};
use crate::model::{
    Document, DocumentLossless, InlineControl, Paragraph, Run, Table, TableRow, TrackChange,
    TrackChangeAuthor, TrackChangeKind,
};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};

/// Configuration knobs for redline generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedlineOptions {
    /// Whether to perform fine-grained word-level diffs within modified paragraphs (default: `true`).
    pub word_level_diff: bool,
    /// Whether to diff aligned tables cell-by-cell and row-by-row (default: `true`).
    pub diff_tables: bool,
    /// Starting numeric track-change ID (default: `1`).
    pub start_id: u32,
}

impl Default for RedlineOptions {
    fn default() -> Self {
        Self {
            word_level_diff: true,
            diff_tables: true,
            start_id: 1,
        }
    }
}

/// Summary statistics emitted alongside a redline document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedlineStats {
    pub total_changes: usize,
    pub word_insertions: usize,
    pub word_deletions: usize,
    pub paragraphs_inserted: usize,
    pub paragraphs_deleted: usize,
    pub paragraphs_modified: usize,
    pub table_cells_modified: usize,
    pub table_rows_inserted: usize,
    pub table_rows_deleted: usize,
}

/// Full redline output bundling the marked-up [`Document`], Hancom IR [`TrackChange`] records,
/// [`TrackChangeAuthor`] registry, and [`RedlineStats`].
#[derive(Debug, Clone)]
pub struct RedlineResult {
    pub document: Document,
    pub track_changes: Vec<TrackChange>,
    pub authors: Vec<TrackChangeAuthor>,
    pub stats: RedlineStats,
}

/// Generates a redline [`Document`] converting structural word/paragraph/table diffs
/// between `old` and `new` into real Hancom `TrackChange` markup using a deterministic
/// default [`LogicalClock`] (100% WASM-safe).
pub fn generate_redline_document(old: &Document, new: &Document, author: &str) -> Document {
    let mut clock = LogicalClock::default();
    generate_redline_document_with_clock(old, new, author, &mut clock)
}

/// Generates a redline [`Document`] using an injected [`WorkflowClock`].
pub fn generate_redline_document_with_clock(
    old: &Document,
    new: &Document,
    author: &str,
    clock: &mut dyn WorkflowClock,
) -> Document {
    generate_redline_result(old, new, author, &RedlineOptions::default(), clock).document
}

/// Generates a complete [`DocumentLossless`] redline envelope containing both inline
/// track-change fields and full Hancom `DocInfoExt.track_changes`, `track_change_authors`,
/// `track_change_config`, `ParagraphExt.track_change_markers`, and `FLAG_TRACK_CHANGES`.
pub fn generate_redline_lossless(
    old: &Document,
    new: &Document,
    author: &str,
    clock: &mut dyn WorkflowClock,
) -> DocumentLossless {
    let res = generate_redline_result(old, new, author, &RedlineOptions::default(), clock);
    let mut lossless = DocumentLossless::from_document(res.document);
    sync_lossless_track_changes(&mut lossless);
    lossless
}

/// Generates a [`RedlineResult`] with detailed statistics and Hancom IR `TrackChange` records.
pub fn generate_redline_result(
    old: &Document,
    new: &Document,
    author: &str,
    options: &RedlineOptions,
    clock: &mut dyn WorkflowClock,
) -> RedlineResult {
    let mut ctx = RedlineContext {
        author: author.to_string(),
        next_id: options.start_id.max(1),
        options: options.clone(),
        clock,
        stats: RedlineStats::default(),
    };

    let mut out = new.clone();
    out.sections.clear();

    let max_sections = old.sections.len().max(new.sections.len());
    for s_idx in 0..max_sections {
        match (old.sections.get(s_idx), new.sections.get(s_idx)) {
            (Some(old_sec), Some(new_sec)) => {
                let mut sec = new_sec.clone();
                sec.paragraphs =
                    ctx.diff_paragraph_slice(&old_sec.paragraphs, &new_sec.paragraphs, false);
                out.sections.push(sec);
            }
            (Some(old_sec), None) => {
                let mut sec = old_sec.clone();
                sec.paragraphs = old_sec
                    .paragraphs
                    .iter()
                    .map(|p| {
                        ctx.mark_whole_paragraph(p, TrackChangeKind::Delete, ChangeScope::Section)
                    })
                    .collect();
                out.sections.push(sec);
            }
            (None, Some(new_sec)) => {
                let mut sec = new_sec.clone();
                sec.paragraphs = new_sec
                    .paragraphs
                    .iter()
                    .map(|p| {
                        ctx.mark_whole_paragraph(p, TrackChangeKind::Insert, ChangeScope::Section)
                    })
                    .collect();
                out.sections.push(sec);
            }
            (None, None) => {}
        }
    }

    let entries = list_changes(&out);
    ctx.stats.total_changes = entries.len();

    let authors = if entries.is_empty() {
        Vec::new()
    } else {
        vec![TrackChangeAuthor {
            id: 0,
            name: author.to_string(),
            mark: true,
            color: Some(ColorRef::rgb(200, 35, 51)),
            raw_data: None,
        }]
    };
    let track_changes = entries.iter().map(|e| e.to_model_track_change(0)).collect();

    RedlineResult {
        document: out,
        track_changes,
        authors,
        stats: ctx.stats,
    }
}

struct RedlineContext<'a> {
    author: String,
    next_id: u32,
    options: RedlineOptions,
    clock: &'a mut dyn WorkflowClock,
    stats: RedlineStats,
}

impl RedlineContext<'_> {
    fn alloc_id_and_ts(&mut self) -> (u32, String) {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let ts = self.clock.timestamp();
        (id, ts)
    }

    fn diff_paragraph_slice(
        &mut self,
        old_paras: &[Paragraph],
        new_paras: &[Paragraph],
        in_table_cell: bool,
    ) -> Vec<Paragraph> {
        let old_sigs: Vec<String> = old_paras.iter().map(paragraph_signature).collect();
        let new_sigs: Vec<String> = new_paras.iter().map(paragraph_signature).collect();
        let ops = lcs_diff(&old_sigs, &new_sigs);

        let mut out = Vec::with_capacity(old_paras.len().max(new_paras.len()));
        let mut idx = 0;

        while idx < ops.len() {
            match ops[idx] {
                DiffOp::Equal(_, new_i) => {
                    out.push(new_paras[new_i].clone());
                    idx += 1;
                }
                DiffOp::Delete(_) | DiffOp::Insert(_) => {
                    // Gather contiguous Delete/Insert hunk to pair modified paragraphs cleanly.
                    let mut del_indices = Vec::new();
                    let mut ins_indices = Vec::new();
                    while idx < ops.len() {
                        match ops[idx] {
                            DiffOp::Delete(oi) => {
                                del_indices.push(oi);
                                idx += 1;
                            }
                            DiffOp::Insert(ni) => {
                                ins_indices.push(ni);
                                idx += 1;
                            }
                            DiffOp::Equal(_, _) => break,
                        }
                    }

                    let mut d_pos = 0usize;
                    let mut i_pos = 0usize;
                    while d_pos < del_indices.len() && i_pos < ins_indices.len() {
                        let old_p = &old_paras[del_indices[d_pos]];
                        let new_p = &new_paras[ins_indices[i_pos]];
                        let old_is_tbl = is_pure_table_paragraph(old_p);
                        let new_is_tbl = is_pure_table_paragraph(new_p);

                        if old_is_tbl == new_is_tbl {
                            self.diff_paired_paragraphs(old_p, new_p, in_table_cell, &mut out);
                            d_pos += 1;
                            i_pos += 1;
                        } else if old_is_tbl
                            && ins_indices[i_pos + 1..]
                                .iter()
                                .any(|&ni| is_pure_table_paragraph(&new_paras[ni]))
                        {
                            if !in_table_cell {
                                self.stats.paragraphs_inserted += 1;
                            }
                            out.push(self.mark_whole_paragraph(
                                new_p,
                                TrackChangeKind::Insert,
                                ChangeScope::Paragraph,
                            ));
                            i_pos += 1;
                        } else if new_is_tbl
                            && del_indices[d_pos + 1..]
                                .iter()
                                .any(|&oi| is_pure_table_paragraph(&old_paras[oi]))
                        {
                            if !in_table_cell {
                                self.stats.paragraphs_deleted += 1;
                            }
                            out.push(self.mark_whole_paragraph(
                                old_p,
                                TrackChangeKind::Delete,
                                ChangeScope::Paragraph,
                            ));
                            d_pos += 1;
                        } else {
                            self.diff_paired_paragraphs(old_p, new_p, in_table_cell, &mut out);
                            d_pos += 1;
                            i_pos += 1;
                        }
                    }
                    for &oi in &del_indices[d_pos..] {
                        if !in_table_cell {
                            self.stats.paragraphs_deleted += 1;
                        }
                        out.push(self.mark_whole_paragraph(
                            &old_paras[oi],
                            TrackChangeKind::Delete,
                            ChangeScope::Paragraph,
                        ));
                    }
                    for &ni in &ins_indices[i_pos..] {
                        if !in_table_cell {
                            self.stats.paragraphs_inserted += 1;
                        }
                        out.push(self.mark_whole_paragraph(
                            &new_paras[ni],
                            TrackChangeKind::Insert,
                            ChangeScope::Paragraph,
                        ));
                    }
                }
            }
        }

        out
    }

    fn diff_paired_paragraphs(
        &mut self,
        old_p: &Paragraph,
        new_p: &Paragraph,
        in_table_cell: bool,
        out: &mut Vec<Paragraph>,
    ) {
        // Case 1: Both are table-container paragraphs with matching column counts.
        let old_tables: Vec<&Table> = old_p.tables().collect();
        let new_tables: Vec<&Table> = new_p.tables().collect();
        if self.options.diff_tables
            && old_tables.len() == 1
            && new_tables.len() == 1
            && is_pure_table_paragraph(old_p)
            && is_pure_table_paragraph(new_p)
            && old_tables[0].col_count == new_tables[0].col_count
        {
            let diffed_table = self.diff_tables(old_tables[0], new_tables[0]);
            let mut para = new_p.clone();
            para.runs = vec![Run::control(
                0,
                InlineControl::Table(Box::new(diffed_table)),
            )];
            para.line_segs.clear();
            out.push(para);
            return;
        }

        // Case 2: Both are pure-text paragraphs (no embedded controls) -> word-level redline!
        if self.options.word_level_diff
            && is_pure_text_paragraph(old_p)
            && is_pure_text_paragraph(new_p)
        {
            if !in_table_cell {
                self.stats.paragraphs_modified += 1;
            }
            let diffed = self.diff_text_paragraph(old_p, new_p);
            out.push(diffed);
            return;
        }

        // Case 3: Incompatible control structures -> delete old paragraph, insert new paragraph
        // so accept_all yields exact `new_p` and reject_all yields exact `old_p`.
        if !in_table_cell {
            self.stats.paragraphs_deleted += 1;
            self.stats.paragraphs_inserted += 1;
        }
        out.push(self.mark_whole_paragraph(old_p, TrackChangeKind::Delete, ChangeScope::Paragraph));
        out.push(self.mark_whole_paragraph(new_p, TrackChangeKind::Insert, ChangeScope::Paragraph));
    }

    fn diff_text_paragraph(&mut self, old_p: &Paragraph, new_p: &Paragraph) -> Paragraph {
        let old_text = old_p.plain_text();
        let new_text = new_p.plain_text();
        let base_cs = new_p
            .runs
            .first()
            .or_else(|| old_p.runs.first())
            .map(|r| r.char_shape_id)
            .unwrap_or(0);

        let old_tokens = tokenize_words(&old_text);
        let new_tokens = tokenize_words(&new_text);
        let ops = lcs_diff(&old_tokens, &new_tokens);

        let mut runs: Vec<Run> = Vec::new();
        let mut idx = 0;

        while idx < ops.len() {
            match ops[idx] {
                DiffOp::Equal(_, ni) => {
                    runs.push(Run::text(base_cs, new_tokens[ni].as_str()));
                    idx += 1;
                }
                DiffOp::Delete(_) | DiffOp::Insert(_) => {
                    let mut del_buf = String::new();
                    let mut ins_buf = String::new();
                    while idx < ops.len() {
                        match ops[idx] {
                            DiffOp::Delete(oi) => {
                                del_buf.push_str(&old_tokens[oi]);
                                idx += 1;
                            }
                            DiffOp::Insert(ni) => {
                                ins_buf.push_str(&new_tokens[ni]);
                                idx += 1;
                            }
                            DiffOp::Equal(_, _) => break,
                        }
                    }
                    if !del_buf.is_empty() {
                        let (id, ts) = self.alloc_id_and_ts();
                        self.stats.word_deletions += 1;
                        runs.push(make_track_change_run(
                            base_cs,
                            id,
                            TrackChangeKind::Delete,
                            &self.author,
                            &ts,
                            ChangeScope::Inline,
                            del_buf,
                            None,
                        ));
                    }
                    if !ins_buf.is_empty() {
                        let (id, ts) = self.alloc_id_and_ts();
                        self.stats.word_insertions += 1;
                        runs.push(make_track_change_run(
                            base_cs,
                            id,
                            TrackChangeKind::Insert,
                            &self.author,
                            &ts,
                            ChangeScope::Inline,
                            ins_buf,
                            None,
                        ));
                    }
                }
            }
        }

        coalesce_adjacent_text_runs(&mut runs);
        let mut out = new_p.clone();
        out.runs = runs;
        out.line_segs.clear();
        out
    }

    fn diff_tables(&mut self, old_tbl: &Table, new_tbl: &Table) -> Table {
        let old_row_sigs: Vec<String> = old_tbl.rows.iter().map(table_row_signature).collect();
        let new_row_sigs: Vec<String> = new_tbl.rows.iter().map(table_row_signature).collect();
        let ops = lcs_diff(&old_row_sigs, &new_row_sigs);

        let mut out_rows: Vec<TableRow> =
            Vec::with_capacity(old_tbl.rows.len().max(new_tbl.rows.len()));
        let mut idx = 0;

        while idx < ops.len() {
            match ops[idx] {
                DiffOp::Equal(_, ni) => {
                    out_rows.push(new_tbl.rows[ni].clone());
                    idx += 1;
                }
                DiffOp::Delete(_) | DiffOp::Insert(_) => {
                    let mut del_rows = Vec::new();
                    let mut ins_rows = Vec::new();
                    while idx < ops.len() {
                        match ops[idx] {
                            DiffOp::Delete(oi) => {
                                del_rows.push(oi);
                                idx += 1;
                            }
                            DiffOp::Insert(ni) => {
                                ins_rows.push(ni);
                                idx += 1;
                            }
                            DiffOp::Equal(_, _) => break,
                        }
                    }

                    let pair_count = del_rows.len().min(ins_rows.len());
                    for k in 0..pair_count {
                        let old_r = &old_tbl.rows[del_rows[k]];
                        let new_r = &new_tbl.rows[ins_rows[k]];
                        if old_r.cells.len() == new_r.cells.len() {
                            let mut merged_row = new_r.clone();
                            for (c_idx, (old_c, new_c)) in
                                old_r.cells.iter().zip(new_r.cells.iter()).enumerate()
                            {
                                if old_c.plain_text() != new_c.plain_text()
                                    || old_c.paragraphs.len() != new_c.paragraphs.len()
                                {
                                    self.stats.table_cells_modified += 1;
                                    merged_row.cells[c_idx].paragraphs = self.diff_paragraph_slice(
                                        &old_c.paragraphs,
                                        &new_c.paragraphs,
                                        true,
                                    );
                                }
                            }
                            out_rows.push(merged_row);
                        } else {
                            self.stats.table_rows_deleted += 1;
                            self.stats.table_rows_inserted += 1;
                            out_rows
                                .push(self.mark_whole_table_row(old_r, TrackChangeKind::Delete));
                            out_rows
                                .push(self.mark_whole_table_row(new_r, TrackChangeKind::Insert));
                        }
                    }
                    for &oi in &del_rows[pair_count..] {
                        self.stats.table_rows_deleted += 1;
                        out_rows.push(
                            self.mark_whole_table_row(&old_tbl.rows[oi], TrackChangeKind::Delete),
                        );
                    }
                    for &ni in &ins_rows[pair_count..] {
                        self.stats.table_rows_inserted += 1;
                        out_rows.push(
                            self.mark_whole_table_row(&new_tbl.rows[ni], TrackChangeKind::Insert),
                        );
                    }
                }
            }
        }

        for (r_idx, row) in out_rows.iter_mut().enumerate() {
            for cell in &mut row.cells {
                cell.row = r_idx as u16;
            }
        }

        let mut tbl = new_tbl.clone();
        tbl.row_count = out_rows.len() as u16;
        tbl.rows = out_rows;
        tbl
    }

    fn mark_whole_table_row(&mut self, row: &TableRow, kind: TrackChangeKind) -> TableRow {
        let mut out = row.clone();
        let mut tagged_row_marker = false;

        for cell in &mut out.cells {
            if cell.paragraphs.is_empty() {
                cell.paragraphs.push(Paragraph::default());
            }
            for p in &mut cell.paragraphs {
                let scope = if !tagged_row_marker {
                    tagged_row_marker = true;
                    ChangeScope::TableRow
                } else {
                    ChangeScope::Inline
                };
                *p = self.mark_whole_paragraph(p, kind, scope);
            }
        }
        out
    }

    fn mark_whole_paragraph(
        &mut self,
        para: &Paragraph,
        kind: TrackChangeKind,
        scope: ChangeScope,
    ) -> Paragraph {
        let mut out = para.clone();
        out.line_segs.clear();

        if is_pure_text_paragraph(para) {
            let cs = para.runs.first().map(|r| r.char_shape_id).unwrap_or(0);
            let text = para.plain_text();
            let (id, ts) = self.alloc_id_and_ts();
            out.runs = vec![make_track_change_run(
                cs,
                id,
                kind,
                &self.author,
                &ts,
                scope,
                text,
                None,
            )];
            return out;
        }

        // Paragraph contains non-text controls (e.g., Table, Equation, Field):
        // wrap any plain text runs and attach a scoped marker run so accept/reject
        // either retains the intact control or drops the entire paragraph cleanly.
        let mut new_runs = Vec::with_capacity(para.runs.len() + 1);
        let mut scope_emitted = false;
        for run in &para.runs {
            if run.control.is_none() && !run.text.is_empty() {
                let (id, ts) = self.alloc_id_and_ts();
                let run_scope = if !scope_emitted {
                    scope_emitted = true;
                    scope
                } else {
                    ChangeScope::Inline
                };
                new_runs.push(make_track_change_run(
                    run.char_shape_id,
                    id,
                    kind,
                    &self.author,
                    &ts,
                    run_scope,
                    run.text.clone(),
                    None,
                ));
            } else {
                new_runs.push(run.clone());
            }
        }
        if !scope_emitted {
            let (id, ts) = self.alloc_id_and_ts();
            new_runs.push(make_track_change_run(
                0,
                id,
                kind,
                &self.author,
                &ts,
                scope,
                String::new(),
                None,
            ));
        }
        out.runs = new_runs;
        out
    }
}

fn is_pure_text_paragraph(p: &Paragraph) -> bool {
    p.runs.iter().all(|r| r.control.is_none())
}

fn is_pure_table_paragraph(p: &Paragraph) -> bool {
    p.runs.len() == 1
        && p.runs[0].text.is_empty()
        && matches!(p.runs[0].control, Some(InlineControl::Table(_)))
}

fn paragraph_signature(p: &Paragraph) -> String {
    let mut sig = String::new();
    for r in &p.runs {
        if !r.text.is_empty() {
            sig.push_str("T:");
            sig.push_str(&r.text);
            sig.push('|');
        }
        if let Some(ctrl) = &r.control {
            match ctrl {
                InlineControl::Table(t) => {
                    sig.push_str(&format!("TBL({}x{}):", t.row_count, t.col_count));
                    for row in &t.rows {
                        sig.push_str(&table_row_signature(row));
                        sig.push(';');
                    }
                }
                InlineControl::Equation(eq) => {
                    sig.push_str("EQ:");
                    sig.push_str(&eq.script);
                    sig.push('|');
                }
                InlineControl::Field(f) => {
                    sig.push_str(&format!(
                        "FLD({:?},{},{},{}):",
                        f.kind, f.name, f.command, f.text
                    ));
                }
                InlineControl::Picture(pic) => {
                    sig.push_str(&format!("PIC({},{}):", pic.bin_item_id, pic.alt_text));
                }
                InlineControl::Footnote(fn_obj) => {
                    sig.push_str(&format!("FN({},{}):", fn_obj.is_endnote, fn_obj.number));
                    for fp in &fn_obj.paragraphs {
                        sig.push_str(&fp.plain_text());
                    }
                }
                InlineControl::Tab => sig.push_str("TAB|"),
                InlineControl::LineBreak => sig.push_str("BR|"),
                InlineControl::PageBreak => sig.push_str("PB|"),
                InlineControl::ColumnBreak => sig.push_str("CB|"),
                _ => sig.push_str("CTRL|"),
            }
        }
    }
    sig
}

fn table_row_signature(row: &TableRow) -> String {
    row.cells
        .iter()
        .map(|c| format!("[{}:{}]", c.col, c.plain_text()))
        .collect::<Vec<_>>()
        .join(",")
}

/// Tokenizes text into word tokens, whitespace runs, and individual punctuation/symbol tokens.
/// Concatenating all tokens reproduces the exact input string verbatim.
pub(crate) fn tokenize_words(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut cur_kind: u8 = 0; // 0=none, 1=word, 2=space

    for ch in text.chars() {
        let kind = if ch.is_whitespace() {
            2
        } else if ch.is_alphanumeric() || ch == '_' {
            1
        } else {
            3 // punctuation/symbol: emit individually
        };

        if kind == 3 {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
                cur_kind = 0;
            }
            tokens.push(ch.to_string());
        } else if cur_kind == kind {
            cur.push(ch);
        } else {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
            cur_kind = kind;
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Deterministic LCS diff producing minimal edit operations (`Equal`, `Delete`, `Insert`).
/// Trims common prefix and suffix first for fast O(N) behavior on mostly-identical inputs.
fn lcs_diff<T: PartialEq>(a: &[T], b: &[T]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(a.len() + b.len());
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];
    let n = a_mid.len();
    let m = b_mid.len();

    if n == 0 {
        for j in 0..m {
            ops.push(DiffOp::Insert(prefix + j));
        }
    } else if m == 0 {
        for i in 0..n {
            ops.push(DiffOp::Delete(prefix + i));
        }
    } else if n * m <= 250_000 {
        // Exact DP LCS table
        let cols = m + 1;
        let mut dp = vec![0u32; (n + 1) * cols];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i * cols + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }

        let mut i = 0;
        let mut j = 0;
        while i < n && j < m {
            if a_mid[i] == b_mid[j] {
                ops.push(DiffOp::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                ops.push(DiffOp::Delete(prefix + i));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(prefix + j));
                j += 1;
            }
        }
        while i < n {
            ops.push(DiffOp::Delete(prefix + i));
            i += 1;
        }
        while j < m {
            ops.push(DiffOp::Insert(prefix + j));
            j += 1;
        }
    } else {
        // Fallback linear replace for very large divergent slices to bound memory.
        for i in 0..n {
            ops.push(DiffOp::Delete(prefix + i));
        }
        for j in 0..m {
            ops.push(DiffOp::Insert(prefix + j));
        }
    }

    let a_tail = a.len() - suffix;
    let b_tail = b.len() - suffix;
    for k in 0..suffix {
        ops.push(DiffOp::Equal(a_tail + k, b_tail + k));
    }

    ops
}

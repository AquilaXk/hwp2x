//! Structured Rich-Text & Table Operational Transform (`ot`).
//!
//! Clean-room Jupiter / Ellis-Gibbs Operational Transformation over paragraphs,
//! character formatting, and tables with full **TP1 convergence**:
//!
//! `apply(apply(doc, a), b') == apply(apply(doc, b), a')`
//! where `(a', b') = transform(&a, &b)`.

use crate::document_core::DocumentCore;
use crate::document_core::collab::crdt::{FormatAttr, ResolvedFormat, char_to_byte_index};
use crate::error::{Hwp2xError, Result};
use crate::model::{CharShape, Document, Paragraph, Run, Table, UnderlineKind};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

/// Structured document edit operation supporting rich-text paragraphs and tables.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocOp {
    /// Insert UTF-8 `text` into paragraph `para` at character offset `offset`.
    InsertText {
        para: usize,
        offset: usize,
        text: String,
    },
    /// Delete `len` characters from paragraph `para` starting at character offset `offset`.
    DeleteText {
        para: usize,
        offset: usize,
        len: usize,
    },
    /// Apply a single atomic formatting attribute over `[start .. end)` in paragraph `para`.
    FormatRange {
        para: usize,
        start: usize,
        end: usize,
        attr: FormatAttr,
    },
    /// Split paragraph `para` at character offset `offset` into `para` and `para + 1`.
    SplitPara { para: usize, offset: usize },
    /// Merge paragraph `para + 1` onto the end of paragraph `para`.
    /// `left_len` records paragraph `para`'s character length at the state where this op was created.
    MergePara { para: usize, left_len: usize },
    /// Insert an empty row into table `table` at row index `row`.
    InsertRow { table: usize, row: usize },
    /// Delete row `row` from table `table`.
    DeleteRow { table: usize, row: usize },
    /// Insert an empty column into table `table` at column index `col`.
    InsertCol { table: usize, col: usize },
    /// Delete column `col` from table `table`.
    DeleteCol { table: usize, col: usize },
    /// Replace cell `(row, col)` text in table `table`.
    SetCellText {
        table: usize,
        row: usize,
        col: usize,
        text: String,
    },
    /// Identity operation (produced when a concurrent delete cancels an operation).
    NoOp,
    /// Ordered sequence of operations (produced when a concurrent insert/split bisects a delete/format).
    Batch(Vec<DocOp>),
}

/// Character-aligned rich-text paragraph representation for exact OT semantics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtParagraph {
    pub text: String,
    /// One [`ResolvedFormat`] per Unicode scalar value in `text`.
    pub formats: Vec<ResolvedFormat>,
}

impl OtParagraph {
    pub fn from_text(text: impl Into<String>) -> Self {
        let text = text.into();
        let len = text.chars().count();
        Self {
            text,
            formats: vec![ResolvedFormat::default(); len],
        }
    }

    pub fn char_len(&self) -> usize {
        self.formats.len()
    }
}

/// Rectangular grid table representation for exact OT semantics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtTable {
    pub id: u32,
    pub rows: Vec<Vec<String>>,
}

impl OtTable {
    pub fn new(id: u32, row_count: usize, col_count: usize) -> Self {
        Self {
            id,
            rows: vec![vec![String::new(); col_count]; row_count],
        }
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn col_count(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }
}

/// Structured OT document state holding paragraphs and tables, bridging to/from [`Document`] and [`DocumentCore`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtDocument {
    pub title: String,
    pub paragraphs: Vec<OtParagraph>,
    pub tables: Vec<OtTable>,
}

impl OtDocument {
    pub fn new() -> Self {
        Self::default()
    }

    /// Constructs an [`OtDocument`] from a clean-room [`Document`].
    pub fn from_document(doc: &Document) -> Self {
        let mut out = Self {
            title: doc.summary.title.clone(),
            paragraphs: Vec::new(),
            tables: Vec::new(),
        };
        for section in &doc.sections {
            for para in &section.paragraphs {
                if let Some(tbl) = para.tables().next() {
                    let cols = tbl
                        .rows
                        .iter()
                        .map(|r| r.cells.len())
                        .max()
                        .unwrap_or(tbl.col_count as usize);
                    let mut rows = Vec::with_capacity(tbl.rows.len());
                    for row in &tbl.rows {
                        let mut cells = vec![String::new(); cols];
                        for (c_idx, cell) in row.cells.iter().enumerate() {
                            if c_idx < cols {
                                cells[c_idx] = cell.plain_text();
                            }
                        }
                        rows.push(cells);
                    }
                    out.tables.push(OtTable { id: tbl.id, rows });
                    continue;
                }

                let mut text = String::new();
                let mut formats = Vec::new();
                for run in &para.runs {
                    if run.text.is_empty() {
                        continue;
                    }
                    let fmt = doc
                        .doc_info
                        .char_shapes
                        .iter()
                        .find(|cs| cs.id == run.char_shape_id)
                        .map(char_shape_to_resolved)
                        .unwrap_or_default();
                    let count = run.text.chars().count();
                    text.push_str(&run.text);
                    formats.extend(std::iter::repeat_n(fmt, count));
                }
                out.paragraphs.push(OtParagraph { text, formats });
            }
        }
        out
    }

    pub fn from_document_core(core: &DocumentCore) -> Self {
        Self::from_document(core.document())
    }

    /// Materializes this [`OtDocument`] back into a clean-room [`Document`].
    pub fn to_document(&self) -> Document {
        let mut doc = Document::new_blank();
        doc.summary.title = self.title.clone();
        doc.sections[0].paragraphs.clear();
        let content_width = doc.sections[0].page_def.content_width();

        for para in &self.paragraphs {
            let mut runs = Vec::new();
            let chars: Vec<char> = para.text.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                let fmt = para.formats.get(i).cloned().unwrap_or_default();
                let mut seg = String::new();
                while i < chars.len() && para.formats.get(i).cloned().unwrap_or_default() == fmt {
                    seg.push(chars[i]);
                    i += 1;
                }
                let cs_id = intern_ot_format(&mut doc, &fmt);
                runs.push(Run::text(cs_id, seg));
            }
            doc.sections[0].paragraphs.push(Paragraph {
                runs,
                ..Paragraph::default()
            });
        }

        for tbl in &self.tables {
            let r_cnt = tbl.row_count().max(1) as u16;
            let c_cnt = tbl.col_count().max(1) as u16;
            let mut m_tbl = Table::new_grid(tbl.id.max(1), r_cnt, c_cnt, content_width);
            for (r_idx, row) in tbl.rows.iter().enumerate() {
                for (c_idx, val) in row.iter().enumerate() {
                    if let Some(cell) = m_tbl.cell_mut(r_idx, c_idx) {
                        cell.paragraphs = vec![Paragraph::from_text(val.clone())];
                    }
                }
            }
            doc.sections[0]
                .paragraphs
                .push(Paragraph::with_table(m_tbl));
        }

        if doc.sections[0].paragraphs.is_empty() {
            doc.sections[0].paragraphs.push(Paragraph::default());
        }
        doc
    }

    pub fn to_document_core(&self) -> DocumentCore {
        DocumentCore::new(self.to_document())
    }

    /// Convenience helper creating a valid [`DocOp::MergePara`] with the current `left_len`.
    pub fn make_merge_para(&self, para: usize) -> Result<DocOp> {
        let left = self.paragraphs.get(para).ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("ot: paragraph {para} out of bounds"))
        })?;
        if para + 1 >= self.paragraphs.len() {
            return Err(Hwp2xError::InvalidIndex(format!(
                "ot: cannot merge paragraph {para} with missing paragraph {}",
                para + 1
            )));
        }
        Ok(DocOp::MergePara {
            para,
            left_len: left.char_len(),
        })
    }

    /// Applies a [`DocOp`] directly onto `self`.
    pub fn apply(&mut self, op: &DocOp) -> Result<()> {
        apply_doc_op(self, op)
    }
}

/// Applies a [`DocOp`] to an [`OtDocument`] deterministically.
pub fn apply_doc_op(doc: &mut OtDocument, op: &DocOp) -> Result<()> {
    match op {
        DocOp::NoOp => Ok(()),
        DocOp::Batch(ops) => {
            for sub in ops {
                apply_doc_op(doc, sub)?;
            }
            Ok(())
        }
        DocOp::InsertText { para, offset, text } => {
            let p = doc.paragraphs.get_mut(*para).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: InsertText paragraph {para} out of bounds"))
            })?;
            let clamped = (*offset).min(p.char_len());
            let byte_idx = char_to_byte_index(&p.text, clamped);
            let add_len = text.chars().count();
            p.text.insert_str(byte_idx, text);
            p.formats.splice(
                clamped..clamped,
                std::iter::repeat_n(ResolvedFormat::default(), add_len),
            );
            Ok(())
        }
        DocOp::DeleteText { para, offset, len } => {
            if *len == 0 {
                return Ok(());
            }
            let p = doc.paragraphs.get_mut(*para).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: DeleteText paragraph {para} out of bounds"))
            })?;
            let start = (*offset).min(p.char_len());
            let end = start.saturating_add(*len).min(p.char_len());
            if start < end {
                let b_start = char_to_byte_index(&p.text, start);
                let b_end = char_to_byte_index(&p.text, end);
                p.text.replace_range(b_start..b_end, "");
                p.formats.drain(start..end);
            }
            Ok(())
        }
        DocOp::FormatRange {
            para,
            start,
            end,
            attr,
        } => {
            if start >= end {
                return Ok(());
            }
            let p = doc.paragraphs.get_mut(*para).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: FormatRange paragraph {para} out of bounds"))
            })?;
            let s = (*start).min(p.char_len());
            let e = (*end).min(p.char_len());
            for fmt in &mut p.formats[s..e] {
                apply_format_attr(fmt, attr);
            }
            Ok(())
        }
        DocOp::SplitPara { para, offset } => {
            let p = doc.paragraphs.get_mut(*para).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: SplitPara paragraph {para} out of bounds"))
            })?;
            let split_at = (*offset).min(p.char_len());
            let byte_idx = char_to_byte_index(&p.text, split_at);
            let right_text = p.text.split_off(byte_idx);
            let right_formats = p.formats.split_off(split_at);
            doc.paragraphs.insert(
                *para + 1,
                OtParagraph {
                    text: right_text,
                    formats: right_formats,
                },
            );
            Ok(())
        }
        DocOp::MergePara { para, .. } => {
            if *para + 1 >= doc.paragraphs.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "ot: MergePara({para}) requires at least {} paragraphs",
                    para + 2
                )));
            }
            let right = doc.paragraphs.remove(*para + 1);
            let left = &mut doc.paragraphs[*para];
            left.text.push_str(&right.text);
            left.formats.extend(right.formats);
            Ok(())
        }
        DocOp::InsertRow { table, row } => {
            let tbl = doc.tables.get_mut(*table).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: InsertRow table {table} out of bounds"))
            })?;
            let cols = tbl.col_count();
            let pos = (*row).min(tbl.rows.len());
            tbl.rows.insert(pos, vec![String::new(); cols]);
            Ok(())
        }
        DocOp::DeleteRow { table, row } => {
            let tbl = doc.tables.get_mut(*table).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: DeleteRow table {table} out of bounds"))
            })?;
            if *row < tbl.rows.len() {
                tbl.rows.remove(*row);
            }
            Ok(())
        }
        DocOp::InsertCol { table, col } => {
            let tbl = doc.tables.get_mut(*table).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: InsertCol table {table} out of bounds"))
            })?;
            for r in &mut tbl.rows {
                let pos = (*col).min(r.len());
                r.insert(pos, String::new());
            }
            Ok(())
        }
        DocOp::DeleteCol { table, col } => {
            let tbl = doc.tables.get_mut(*table).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: DeleteCol table {table} out of bounds"))
            })?;
            for r in &mut tbl.rows {
                if *col < r.len() {
                    r.remove(*col);
                }
            }
            Ok(())
        }
        DocOp::SetCellText {
            table,
            row,
            col,
            text,
        } => {
            let tbl = doc.tables.get_mut(*table).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: SetCellText table {table} out of bounds"))
            })?;
            let r = tbl.rows.get_mut(*row).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: SetCellText row {row} out of bounds"))
            })?;
            let cell = r.get_mut(*col).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("ot: SetCellText col {col} out of bounds"))
            })?;
            *cell = text.clone();
            Ok(())
        }
    }
}

/// Inclusive operational transformation `transform(op_a, op_b) -> (op_a', op_b')` satisfying
/// **TP1 convergence**:
/// `apply(apply(doc, op_a), op_b') == apply(apply(doc, op_b), op_a')`.
///
/// On symmetric conflicts (`InsertText` at identical offset, overlapping `FormatRange` on the
/// same attribute key, or `SetCellText` on the same cell), `op_a` takes priority deterministically.
pub fn transform(op_a: &DocOp, op_b: &DocOp) -> (DocOp, DocOp) {
    // Identity & batch matrix composition.
    match (op_a, op_b) {
        (DocOp::NoOp, b) => return (DocOp::NoOp, b.clone()),
        (a, DocOp::NoOp) => return (a.clone(), DocOp::NoOp),
        (DocOp::Batch(a_ops), b) => {
            let mut cur_b = b.clone();
            let mut out_a = Vec::new();
            for ai in a_ops {
                let (ai_p, next_b) = transform(ai, &cur_b);
                push_flattened(&mut out_a, ai_p);
                cur_b = next_b;
            }
            return (collapse_batch(out_a), cur_b);
        }
        (a, DocOp::Batch(b_ops)) => {
            let mut cur_a = a.clone();
            let mut out_b = Vec::new();
            for bi in b_ops {
                let (next_a, bi_p) = transform(&cur_a, bi);
                cur_a = next_a;
                push_flattened(&mut out_b, bi_p);
            }
            return (cur_a, collapse_batch(out_b));
        }
        _ => {}
    }

    use DocOp::*;
    match (op_a, op_b) {
        // --- Same-variant paragraph/text pairs (priority `op_a` wins ties) ---
        (
            InsertText {
                para: p1,
                offset: o1,
                text: t1,
            },
            InsertText {
                para: p2,
                offset: o2,
                text: t2,
            },
        ) => {
            if p1 != p2 {
                return (op_a.clone(), op_b.clone());
            }
            let l1 = t1.chars().count();
            let l2 = t2.chars().count();
            if o1 <= o2 {
                (
                    op_a.clone(),
                    InsertText {
                        para: *p2,
                        offset: o2 + l1,
                        text: t2.clone(),
                    },
                )
            } else {
                (
                    InsertText {
                        para: *p1,
                        offset: o1 + l2,
                        text: t1.clone(),
                    },
                    op_b.clone(),
                )
            }
        }

        (
            DeleteText {
                para: p1,
                offset: d1,
                len: l1,
            },
            DeleteText {
                para: p2,
                offset: d2,
                len: l2,
            },
        ) => {
            if p1 != p2 {
                return (op_a.clone(), op_b.clone());
            }
            let e1 = d1 + l1;
            let e2 = d2 + l2;
            if e1 <= *d2 {
                (
                    op_a.clone(),
                    DeleteText {
                        para: *p2,
                        offset: d2 - l1,
                        len: *l2,
                    },
                )
            } else if e2 <= *d1 {
                (
                    DeleteText {
                        para: *p1,
                        offset: d1 - l2,
                        len: *l1,
                    },
                    op_b.clone(),
                )
            } else {
                let ov_start = (*d1).max(*d2);
                let ov_end = e1.min(e2);
                let ov = ov_end.saturating_sub(ov_start);
                let new_d = (*d1).min(*d2);
                let rem1 = l1.saturating_sub(ov);
                let rem2 = l2.saturating_sub(ov);
                let a_p = if rem1 == 0 {
                    NoOp
                } else {
                    DeleteText {
                        para: *p1,
                        offset: new_d,
                        len: rem1,
                    }
                };
                let b_p = if rem2 == 0 {
                    NoOp
                } else {
                    DeleteText {
                        para: *p2,
                        offset: new_d,
                        len: rem2,
                    }
                };
                (a_p, b_p)
            }
        }

        (
            FormatRange {
                para: p1,
                start: s1,
                end: e1,
                attr: attr1,
            },
            FormatRange {
                para: p2,
                start: s2,
                end: e2,
                attr: attr2,
            },
        ) => {
            if p1 != p2 || attr1.key() != attr2.key() || e1 <= s2 || e2 <= s1 {
                return (op_a.clone(), op_b.clone());
            }
            // Overlapping same-attribute format: `op_a` takes priority on `[s1..e1)`.
            let mut b_parts = Vec::new();
            if s2 < s1 {
                b_parts.push(FormatRange {
                    para: *p2,
                    start: *s2,
                    end: *s1,
                    attr: attr2.clone(),
                });
            }
            if e2 > e1 {
                b_parts.push(FormatRange {
                    para: *p2,
                    start: *e1,
                    end: *e2,
                    attr: attr2.clone(),
                });
            }
            (op_a.clone(), collapse_batch(b_parts))
        }

        (
            SplitPara {
                para: p1,
                offset: s1,
            },
            SplitPara {
                para: p2,
                offset: s2,
            },
        ) => {
            if p1 < p2 {
                (
                    op_a.clone(),
                    SplitPara {
                        para: p2 + 1,
                        offset: *s2,
                    },
                )
            } else if p1 > p2 {
                (
                    SplitPara {
                        para: p1 + 1,
                        offset: *s1,
                    },
                    op_b.clone(),
                )
            } else if s1 < s2 {
                (
                    op_a.clone(),
                    SplitPara {
                        para: p2 + 1,
                        offset: s2 - s1,
                    },
                )
            } else if s1 > s2 {
                (
                    SplitPara {
                        para: p1 + 1,
                        offset: s1 - s2,
                    },
                    op_b.clone(),
                )
            } else {
                (NoOp, NoOp)
            }
        }

        (
            MergePara {
                para: m1,
                left_len: l1,
            },
            MergePara {
                para: m2,
                left_len: l2,
            },
        ) => {
            if m1 == m2 {
                (NoOp, NoOp)
            } else if m1 + 1 == *m2 {
                (
                    op_a.clone(),
                    MergePara {
                        para: *m1,
                        left_len: l1 + l2,
                    },
                )
            } else if m2 + 1 == *m1 {
                (
                    MergePara {
                        para: *m2,
                        left_len: l2 + l1,
                    },
                    op_b.clone(),
                )
            } else if m1 + 1 < *m2 {
                (
                    op_a.clone(),
                    MergePara {
                        para: m2 - 1,
                        left_len: *l2,
                    },
                )
            } else {
                (
                    MergePara {
                        para: m1 - 1,
                        left_len: *l1,
                    },
                    op_b.clone(),
                )
            }
        }

        // --- Cross-variant paragraph/text pairs ---
        (InsertText { .. }, DeleteText { .. }) => transform_insert_delete(op_a, op_b),
        (DeleteText { .. }, InsertText { .. }) => flip(transform_insert_delete(op_b, op_a)),

        (FormatRange { .. }, InsertText { .. }) => transform_format_insert(op_a, op_b),
        (InsertText { .. }, FormatRange { .. }) => flip(transform_format_insert(op_b, op_a)),

        (FormatRange { .. }, DeleteText { .. }) => transform_format_delete(op_a, op_b),
        (DeleteText { .. }, FormatRange { .. }) => flip(transform_format_delete(op_b, op_a)),

        (SplitPara { .. }, InsertText { .. }) => transform_split_insert(op_a, op_b),
        (InsertText { .. }, SplitPara { .. }) => flip(transform_split_insert(op_b, op_a)),

        (SplitPara { .. }, DeleteText { .. }) => transform_split_delete(op_a, op_b),
        (DeleteText { .. }, SplitPara { .. }) => flip(transform_split_delete(op_b, op_a)),

        (SplitPara { .. }, FormatRange { .. }) => transform_split_format(op_a, op_b),
        (FormatRange { .. }, SplitPara { .. }) => flip(transform_split_format(op_b, op_a)),

        (SplitPara { .. }, MergePara { .. }) => transform_split_merge(op_a, op_b),
        (MergePara { .. }, SplitPara { .. }) => flip(transform_split_merge(op_b, op_a)),

        (MergePara { .. }, InsertText { .. }) => transform_merge_insert(op_a, op_b),
        (InsertText { .. }, MergePara { .. }) => flip(transform_merge_insert(op_b, op_a)),

        (MergePara { .. }, DeleteText { .. }) => transform_merge_delete(op_a, op_b),
        (DeleteText { .. }, MergePara { .. }) => flip(transform_merge_delete(op_b, op_a)),

        (MergePara { .. }, FormatRange { .. }) => transform_merge_format(op_a, op_b),
        (FormatRange { .. }, MergePara { .. }) => flip(transform_merge_format(op_b, op_a)),

        // --- Table operation pairs ---
        (InsertRow { table: t1, row: r1 }, InsertRow { table: t2, row: r2 }) => {
            if t1 != t2 {
                return (op_a.clone(), op_b.clone());
            }
            if r1 <= r2 {
                (
                    op_a.clone(),
                    InsertRow {
                        table: *t2,
                        row: r2 + 1,
                    },
                )
            } else {
                (
                    InsertRow {
                        table: *t1,
                        row: r1 + 1,
                    },
                    op_b.clone(),
                )
            }
        }
        (DeleteRow { table: t1, row: r1 }, DeleteRow { table: t2, row: r2 }) => {
            if t1 != t2 {
                return (op_a.clone(), op_b.clone());
            }
            if r1 < r2 {
                (
                    op_a.clone(),
                    DeleteRow {
                        table: *t2,
                        row: r2 - 1,
                    },
                )
            } else if r1 > r2 {
                (
                    DeleteRow {
                        table: *t1,
                        row: r1 - 1,
                    },
                    op_b.clone(),
                )
            } else {
                (NoOp, NoOp)
            }
        }
        (InsertRow { .. }, DeleteRow { .. }) => transform_insert_delete_row(op_a, op_b),
        (DeleteRow { .. }, InsertRow { .. }) => flip(transform_insert_delete_row(op_b, op_a)),

        (InsertCol { table: t1, col: c1 }, InsertCol { table: t2, col: c2 }) => {
            if t1 != t2 {
                return (op_a.clone(), op_b.clone());
            }
            if c1 <= c2 {
                (
                    op_a.clone(),
                    InsertCol {
                        table: *t2,
                        col: c2 + 1,
                    },
                )
            } else {
                (
                    InsertCol {
                        table: *t1,
                        col: c1 + 1,
                    },
                    op_b.clone(),
                )
            }
        }
        (DeleteCol { table: t1, col: c1 }, DeleteCol { table: t2, col: c2 }) => {
            if t1 != t2 {
                return (op_a.clone(), op_b.clone());
            }
            if c1 < c2 {
                (
                    op_a.clone(),
                    DeleteCol {
                        table: *t2,
                        col: c2 - 1,
                    },
                )
            } else if c1 > c2 {
                (
                    DeleteCol {
                        table: *t1,
                        col: c1 - 1,
                    },
                    op_b.clone(),
                )
            } else {
                (NoOp, NoOp)
            }
        }
        (InsertCol { .. }, DeleteCol { .. }) => transform_insert_delete_col(op_a, op_b),
        (DeleteCol { .. }, InsertCol { .. }) => flip(transform_insert_delete_col(op_b, op_a)),

        (
            SetCellText {
                table: t1,
                row: r1,
                col: c1,
                ..
            },
            SetCellText {
                table: t2,
                row: r2,
                col: c2,
                ..
            },
        ) => {
            if t1 == t2 && r1 == r2 && c1 == c2 {
                // Priority `op_a` wins concurrent cell overwrite.
                (op_a.clone(), NoOp)
            } else {
                (op_a.clone(), op_b.clone())
            }
        }

        (SetCellText { .. }, InsertRow { .. }) => transform_cell_insert_row(op_a, op_b),
        (InsertRow { .. }, SetCellText { .. }) => flip(transform_cell_insert_row(op_b, op_a)),

        (SetCellText { .. }, DeleteRow { .. }) => transform_cell_delete_row(op_a, op_b),
        (DeleteRow { .. }, SetCellText { .. }) => flip(transform_cell_delete_row(op_b, op_a)),

        (SetCellText { .. }, InsertCol { .. }) => transform_cell_insert_col(op_a, op_b),
        (InsertCol { .. }, SetCellText { .. }) => flip(transform_cell_insert_col(op_b, op_a)),

        (SetCellText { .. }, DeleteCol { .. }) => transform_cell_delete_col(op_a, op_b),
        (DeleteCol { .. }, SetCellText { .. }) => flip(transform_cell_delete_col(op_b, op_a)),

        // Orthogonal pairs (paragraph vs table, row vs col, distinct tables): commute directly.
        _ => (op_a.clone(), op_b.clone()),
    }
}

// ============================================================================
// Pairwise OT Helpers
// ============================================================================

#[inline]
fn flip(pair: (DocOp, DocOp)) -> (DocOp, DocOp) {
    (pair.1, pair.0)
}

fn push_flattened(out: &mut Vec<DocOp>, op: DocOp) {
    match op {
        DocOp::NoOp => {}
        DocOp::Batch(inner) => {
            for sub in inner {
                push_flattened(out, sub);
            }
        }
        other => out.push(other),
    }
}

fn collapse_batch(mut ops: Vec<DocOp>) -> DocOp {
    ops.retain(|o| !matches!(o, DocOp::NoOp));
    match ops.len() {
        0 => DocOp::NoOp,
        1 => ops.remove(0),
        _ => DocOp::Batch(ops),
    }
}

fn map_pos_after_delete(pos: usize, del_off: usize, del_len: usize) -> usize {
    let del_end = del_off + del_len;
    if pos <= del_off {
        pos
    } else if pos >= del_end {
        pos - del_len
    } else {
        del_off
    }
}

fn transform_insert_delete(ins: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::InsertText {
            para: p1,
            offset: i,
            text,
        },
        DocOp::DeleteText {
            para: p2,
            offset: d,
            len: l,
        },
    ) = (ins, del)
    else {
        unreachable!()
    };
    if p1 != p2 || *l == 0 {
        return (ins.clone(), del.clone());
    }
    let tlen = text.chars().count();
    let d_end = d + l;
    if i <= d {
        (
            ins.clone(),
            DocOp::DeleteText {
                para: *p2,
                offset: d + tlen,
                len: *l,
            },
        )
    } else if *i >= d_end {
        (
            DocOp::InsertText {
                para: *p1,
                offset: i - l,
                text: text.clone(),
            },
            del.clone(),
        )
    } else {
        let left_del = i - d;
        let right_del = d_end - i;
        (
            DocOp::InsertText {
                para: *p1,
                offset: *d,
                text: text.clone(),
            },
            collapse_batch(vec![
                DocOp::DeleteText {
                    para: *p2,
                    offset: *d,
                    len: left_del,
                },
                DocOp::DeleteText {
                    para: *p2,
                    offset: d + tlen,
                    len: right_del,
                },
            ]),
        )
    }
}

fn transform_format_insert(fmt: &DocOp, ins: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::FormatRange {
            para: p1,
            start: s,
            end: e,
            attr,
        },
        DocOp::InsertText {
            para: p2,
            offset: i,
            text,
        },
    ) = (fmt, ins)
    else {
        unreachable!()
    };
    let tlen = text.chars().count();
    if p1 != p2 || s >= e || tlen == 0 {
        return (fmt.clone(), ins.clone());
    }
    if i <= s {
        (
            DocOp::FormatRange {
                para: *p1,
                start: s + tlen,
                end: e + tlen,
                attr: attr.clone(),
            },
            ins.clone(),
        )
    } else if i >= e {
        (fmt.clone(), ins.clone())
    } else {
        (
            collapse_batch(vec![
                DocOp::FormatRange {
                    para: *p1,
                    start: *s,
                    end: *i,
                    attr: attr.clone(),
                },
                DocOp::FormatRange {
                    para: *p1,
                    start: i + tlen,
                    end: e + tlen,
                    attr: attr.clone(),
                },
            ]),
            ins.clone(),
        )
    }
}

fn transform_format_delete(fmt: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::FormatRange {
            para: p1,
            start: s,
            end: e,
            attr,
        },
        DocOp::DeleteText {
            para: p2,
            offset: d,
            len: l,
        },
    ) = (fmt, del)
    else {
        unreachable!()
    };
    if p1 != p2 || *l == 0 {
        return (fmt.clone(), del.clone());
    }
    let ns = map_pos_after_delete(*s, *d, *l);
    let ne = map_pos_after_delete(*e, *d, *l);
    let fmt_p = if ns < ne {
        DocOp::FormatRange {
            para: *p1,
            start: ns,
            end: ne,
            attr: attr.clone(),
        }
    } else {
        DocOp::NoOp
    };
    (fmt_p, del.clone())
}

fn transform_split_insert(spl: &DocOp, ins: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SplitPara {
            para: sp,
            offset: s,
        },
        DocOp::InsertText {
            para: p,
            offset: i,
            text,
        },
    ) = (spl, ins)
    else {
        unreachable!()
    };
    let tlen = text.chars().count();
    if p < sp {
        (spl.clone(), ins.clone())
    } else if p > sp {
        (
            spl.clone(),
            DocOp::InsertText {
                para: p + 1,
                offset: *i,
                text: text.clone(),
            },
        )
    } else if i <= s {
        (
            DocOp::SplitPara {
                para: *sp,
                offset: s + tlen,
            },
            ins.clone(),
        )
    } else {
        (
            spl.clone(),
            DocOp::InsertText {
                para: p + 1,
                offset: i - s,
                text: text.clone(),
            },
        )
    }
}

fn transform_split_delete(spl: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SplitPara {
            para: sp,
            offset: s,
        },
        DocOp::DeleteText {
            para: p,
            offset: d,
            len: l,
        },
    ) = (spl, del)
    else {
        unreachable!()
    };
    if p < sp {
        (spl.clone(), del.clone())
    } else if p > sp {
        (
            spl.clone(),
            DocOp::DeleteText {
                para: p + 1,
                offset: *d,
                len: *l,
            },
        )
    } else if d + l <= *s {
        (
            DocOp::SplitPara {
                para: *sp,
                offset: s - l,
            },
            del.clone(),
        )
    } else if d >= s {
        (
            spl.clone(),
            DocOp::DeleteText {
                para: p + 1,
                offset: d - s,
                len: *l,
            },
        )
    } else {
        let left_del = s - d;
        let right_del = (d + l) - s;
        (
            DocOp::SplitPara {
                para: *sp,
                offset: *d,
            },
            collapse_batch(vec![
                DocOp::DeleteText {
                    para: *p,
                    offset: *d,
                    len: left_del,
                },
                DocOp::DeleteText {
                    para: p + 1,
                    offset: 0,
                    len: right_del,
                },
            ]),
        )
    }
}

fn transform_split_format(spl: &DocOp, fmt: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SplitPara {
            para: sp,
            offset: s,
        },
        DocOp::FormatRange {
            para: p,
            start: fs,
            end: fe,
            attr,
        },
    ) = (spl, fmt)
    else {
        unreachable!()
    };
    if p < sp {
        (spl.clone(), fmt.clone())
    } else if p > sp {
        (
            spl.clone(),
            DocOp::FormatRange {
                para: p + 1,
                start: *fs,
                end: *fe,
                attr: attr.clone(),
            },
        )
    } else if fe <= s {
        (spl.clone(), fmt.clone())
    } else if fs >= s {
        (
            spl.clone(),
            DocOp::FormatRange {
                para: p + 1,
                start: fs - s,
                end: fe - s,
                attr: attr.clone(),
            },
        )
    } else {
        (
            spl.clone(),
            collapse_batch(vec![
                DocOp::FormatRange {
                    para: *p,
                    start: *fs,
                    end: *s,
                    attr: attr.clone(),
                },
                DocOp::FormatRange {
                    para: p + 1,
                    start: 0,
                    end: fe - s,
                    attr: attr.clone(),
                },
            ]),
        )
    }
}

fn transform_split_merge(spl: &DocOp, mrg: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SplitPara {
            para: sp,
            offset: s,
        },
        DocOp::MergePara { para: mp, left_len },
    ) = (spl, mrg)
    else {
        unreachable!()
    };
    if sp < mp {
        (
            spl.clone(),
            DocOp::MergePara {
                para: mp + 1,
                left_len: *left_len,
            },
        )
    } else if *sp > mp + 1 {
        (
            DocOp::SplitPara {
                para: sp - 1,
                offset: *s,
            },
            mrg.clone(),
        )
    } else if sp == mp {
        (
            spl.clone(),
            DocOp::MergePara {
                para: mp + 1,
                left_len: left_len.saturating_sub(*s),
            },
        )
    } else {
        // sp == mp + 1
        (
            DocOp::SplitPara {
                para: *mp,
                offset: left_len + s,
            },
            mrg.clone(),
        )
    }
}

fn transform_merge_insert(mrg: &DocOp, ins: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::MergePara { para: mp, left_len },
        DocOp::InsertText {
            para: p,
            offset: i,
            text,
        },
    ) = (mrg, ins)
    else {
        unreachable!()
    };
    let tlen = text.chars().count();
    if p < mp {
        (mrg.clone(), ins.clone())
    } else if p == mp {
        (
            DocOp::MergePara {
                para: *mp,
                left_len: left_len + tlen,
            },
            ins.clone(),
        )
    } else if *p == mp + 1 {
        (
            mrg.clone(),
            DocOp::InsertText {
                para: *mp,
                offset: left_len + i,
                text: text.clone(),
            },
        )
    } else {
        (
            mrg.clone(),
            DocOp::InsertText {
                para: p - 1,
                offset: *i,
                text: text.clone(),
            },
        )
    }
}

fn transform_merge_delete(mrg: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::MergePara { para: mp, left_len },
        DocOp::DeleteText {
            para: p,
            offset: d,
            len: l,
        },
    ) = (mrg, del)
    else {
        unreachable!()
    };
    if p < mp {
        (mrg.clone(), del.clone())
    } else if p == mp {
        (
            DocOp::MergePara {
                para: *mp,
                left_len: left_len.saturating_sub(*l),
            },
            del.clone(),
        )
    } else if *p == mp + 1 {
        (
            mrg.clone(),
            DocOp::DeleteText {
                para: *mp,
                offset: left_len + d,
                len: *l,
            },
        )
    } else {
        (
            mrg.clone(),
            DocOp::DeleteText {
                para: p - 1,
                offset: *d,
                len: *l,
            },
        )
    }
}

fn transform_merge_format(mrg: &DocOp, fmt: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::MergePara { para: mp, left_len },
        DocOp::FormatRange {
            para: p,
            start: fs,
            end: fe,
            attr,
        },
    ) = (mrg, fmt)
    else {
        unreachable!()
    };
    if p <= mp {
        (mrg.clone(), fmt.clone())
    } else if *p == mp + 1 {
        (
            mrg.clone(),
            DocOp::FormatRange {
                para: *mp,
                start: left_len + fs,
                end: left_len + fe,
                attr: attr.clone(),
            },
        )
    } else {
        (
            mrg.clone(),
            DocOp::FormatRange {
                para: p - 1,
                start: *fs,
                end: *fe,
                attr: attr.clone(),
            },
        )
    }
}

fn transform_insert_delete_row(ins: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (DocOp::InsertRow { table: t1, row: r1 }, DocOp::DeleteRow { table: t2, row: r2 }) =
        (ins, del)
    else {
        unreachable!()
    };
    if t1 != t2 {
        return (ins.clone(), del.clone());
    }
    if r1 <= r2 {
        (
            ins.clone(),
            DocOp::DeleteRow {
                table: *t2,
                row: r2 + 1,
            },
        )
    } else {
        (
            DocOp::InsertRow {
                table: *t1,
                row: r1 - 1,
            },
            del.clone(),
        )
    }
}

fn transform_insert_delete_col(ins: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (DocOp::InsertCol { table: t1, col: c1 }, DocOp::DeleteCol { table: t2, col: c2 }) =
        (ins, del)
    else {
        unreachable!()
    };
    if t1 != t2 {
        return (ins.clone(), del.clone());
    }
    if c1 <= c2 {
        (
            ins.clone(),
            DocOp::DeleteCol {
                table: *t2,
                col: c2 + 1,
            },
        )
    } else {
        (
            DocOp::InsertCol {
                table: *t1,
                col: c1 - 1,
            },
            del.clone(),
        )
    }
}

fn transform_cell_insert_row(cell: &DocOp, ins: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SetCellText {
            table: t1,
            row,
            col,
            text,
        },
        DocOp::InsertRow {
            table: t2,
            row: ins_r,
        },
    ) = (cell, ins)
    else {
        unreachable!()
    };
    if t1 != t2 || row < ins_r {
        (cell.clone(), ins.clone())
    } else {
        (
            DocOp::SetCellText {
                table: *t1,
                row: row + 1,
                col: *col,
                text: text.clone(),
            },
            ins.clone(),
        )
    }
}

fn transform_cell_delete_row(cell: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SetCellText {
            table: t1,
            row,
            col,
            text,
        },
        DocOp::DeleteRow {
            table: t2,
            row: del_r,
        },
    ) = (cell, del)
    else {
        unreachable!()
    };
    if t1 != t2 || row < del_r {
        (cell.clone(), del.clone())
    } else if row == del_r {
        (DocOp::NoOp, del.clone())
    } else {
        (
            DocOp::SetCellText {
                table: *t1,
                row: row - 1,
                col: *col,
                text: text.clone(),
            },
            del.clone(),
        )
    }
}

fn transform_cell_insert_col(cell: &DocOp, ins: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SetCellText {
            table: t1,
            row,
            col,
            text,
        },
        DocOp::InsertCol {
            table: t2,
            col: ins_c,
        },
    ) = (cell, ins)
    else {
        unreachable!()
    };
    if t1 != t2 || col < ins_c {
        (cell.clone(), ins.clone())
    } else {
        (
            DocOp::SetCellText {
                table: *t1,
                row: *row,
                col: col + 1,
                text: text.clone(),
            },
            ins.clone(),
        )
    }
}

fn transform_cell_delete_col(cell: &DocOp, del: &DocOp) -> (DocOp, DocOp) {
    let (
        DocOp::SetCellText {
            table: t1,
            row,
            col,
            text,
        },
        DocOp::DeleteCol {
            table: t2,
            col: del_c,
        },
    ) = (cell, del)
    else {
        unreachable!()
    };
    if t1 != t2 || col < del_c {
        (cell.clone(), del.clone())
    } else if col == del_c {
        (DocOp::NoOp, del.clone())
    } else {
        (
            DocOp::SetCellText {
                table: *t1,
                row: *row,
                col: col - 1,
                text: text.clone(),
            },
            del.clone(),
        )
    }
}

// ============================================================================
// Formatting Helpers
// ============================================================================

fn apply_format_attr(fmt: &mut ResolvedFormat, attr: &FormatAttr) {
    match attr {
        FormatAttr::Bold(v) => fmt.bold = *v,
        FormatAttr::Italic(v) => fmt.italic = *v,
        FormatAttr::Underline(v) => fmt.underline = *v,
        FormatAttr::Strikeout(v) => fmt.strikeout = *v,
        FormatAttr::TextColor(rgb) => fmt.text_color = *rgb & 0x00FF_FFFF,
        FormatAttr::FontSizePt10(sz) => fmt.font_size_pt10 = *sz,
        FormatAttr::FontName(name) => {
            fmt.font_name = if name.is_empty() {
                None
            } else {
                Some(name.clone())
            };
        }
        FormatAttr::Link(url) => fmt.link = url.clone(),
    }
}

fn char_shape_to_resolved(cs: &CharShape) -> ResolvedFormat {
    ResolvedFormat {
        bold: cs.bold,
        italic: cs.italic,
        underline: cs.underline != UnderlineKind::None,
        strikeout: cs.strikeout,
        text_color: ((cs.text_color.r as u32) << 16)
            | ((cs.text_color.g as u32) << 8)
            | (cs.text_color.b as u32),
        font_size_pt10: (cs.base_size.to_pt() * 10.0).round().clamp(10.0, 2000.0) as u16,
        font_name: None,
        link: None,
    }
}

fn intern_ot_format(doc: &mut Document, fmt: &ResolvedFormat) -> u16 {
    if fmt.is_default() {
        return 0;
    }
    let size = HwpUnit::from_pt(f64::from(fmt.font_size_pt10) / 10.0);
    let color = ColorRef::rgb(
        ((fmt.text_color >> 16) & 0xFF) as u8,
        ((fmt.text_color >> 8) & 0xFF) as u8,
        (fmt.text_color & 0xFF) as u8,
    );
    let underline = if fmt.underline {
        UnderlineKind::Bottom
    } else {
        UnderlineKind::None
    };

    if let Some(existing) = doc.doc_info.char_shapes.iter().find(|cs| {
        cs.bold == fmt.bold
            && cs.italic == fmt.italic
            && cs.underline == underline
            && cs.strikeout == fmt.strikeout
            && cs.text_color == color
            && cs.base_size == size
    }) {
        return existing.id;
    }

    doc.doc_info.push_char_shape(CharShape {
        base_size: size,
        bold: fmt.bold,
        italic: fmt.italic,
        underline,
        strikeout: fmt.strikeout,
        text_color: color,
        ..CharShape::default()
    })
}

//! Universal Container Cursor, UAX #29 Extended Grapheme Cluster Segmentation,
//! O(log N) UTF-8 / UTF-16 / Grapheme Coordinate Translation, and Soft-Wrap Caret Affinity.
//!
//! Pure Rust, zero wall-clock dependencies, and 100% WASM-compatible.

use crate::model::{Document, InlineControl, Paragraph, Table};
use serde::{Deserialize, Serialize};

/// One descent step into a (possibly nested) table cell.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub struct CellStep {
    /// Paragraph index inside the parent container holding the nested table.
    /// For the outermost step inside `NodePath::TableCell`, this matches the enclosing body paragraph
    /// (or is ignored in favor of `NodePath::TableCell.paragraph`).
    pub para_idx: usize,
    /// 0-based index among `InlineControl::Table` controls in the owning paragraph.
    pub table_idx: usize,
    /// Logical 0-based row index of the target cell.
    pub row: usize,
    /// Logical 0-based column index of the target cell.
    pub col: usize,
}

impl CellStep {
    /// Creates a step into the `table_idx`-th table in paragraph `0` at `(row, col)`.
    pub const fn new(table_idx: usize, row: usize, col: usize) -> Self {
        Self {
            para_idx: 0,
            table_idx,
            row,
            col,
        }
    }

    /// Creates a step into the `table_idx`-th table inside paragraph `para_idx` at `(row, col)`.
    pub const fn at_para(para_idx: usize, table_idx: usize, row: usize, col: usize) -> Self {
        Self {
            para_idx,
            table_idx,
            row,
            col,
        }
    }
}

/// Container-universal address identifying any editable [`Paragraph`] anywhere in a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NodePath {
    /// Standard body-flow paragraph `(section, paragraph)`.
    Body { section: usize, paragraph: usize },
    /// Paragraph inside an arbitrarily nested table cell.
    /// `cell_path` must be non-empty; each subsequent step descends from the previous cell.
    TableCell {
        section: usize,
        paragraph: usize,
        cell_path: Vec<CellStep>,
        cell_para: usize,
    },
    /// Paragraph inside a section header (`is_footer = false`) or footer (`is_footer = true`).
    HeaderFooter {
        section: usize,
        is_footer: bool,
        index: usize,
        paragraph: usize,
    },
    /// Paragraph inside a footnote (`is_endnote = false`) or endnote (`is_endnote = true`).
    Note {
        section: usize,
        paragraph: usize,
        note_idx: usize,
        is_endnote: bool,
        note_para: usize,
    },
    /// Paragraph inside an inline or floating [`crate::model::TextBoxObject`].
    TextBox {
        section: usize,
        paragraph: usize,
        textbox_idx: usize,
        sub_para: usize,
    },
    /// Paragraph inside a [`crate::model::ShapeObject`]'s inner text frame.
    ShapeText {
        section: usize,
        paragraph: usize,
        shape_idx: usize,
        sub_para: usize,
    },
    /// Caption paragraph attached to a control.
    Caption {
        section: usize,
        paragraph: usize,
        control_idx: usize,
        sub_para: usize,
    },
}

/// Spec alias for [`NodePath`].
pub type EditorContainer = NodePath;

impl Default for NodePath {
    fn default() -> Self {
        Self::Body {
            section: 0,
            paragraph: 0,
        }
    }
}

impl NodePath {
    pub const fn body(section: usize, paragraph: usize) -> Self {
        Self::Body { section, paragraph }
    }

    pub fn table_cell(
        section: usize,
        paragraph: usize,
        table_idx: usize,
        row: usize,
        col: usize,
        cell_para: usize,
    ) -> Self {
        Self::TableCell {
            section,
            paragraph,
            cell_path: vec![CellStep::at_para(paragraph, table_idx, row, col)],
            cell_para,
        }
    }

    pub fn nested_table_cell(
        section: usize,
        paragraph: usize,
        cell_path: Vec<CellStep>,
        cell_para: usize,
    ) -> Self {
        Self::TableCell {
            section,
            paragraph,
            cell_path,
            cell_para,
        }
    }

    pub const fn header_footer(
        section: usize,
        is_footer: bool,
        index: usize,
        paragraph: usize,
    ) -> Self {
        Self::HeaderFooter {
            section,
            is_footer,
            index,
            paragraph,
        }
    }

    pub const fn note(
        section: usize,
        paragraph: usize,
        note_idx: usize,
        is_endnote: bool,
        note_para: usize,
    ) -> Self {
        Self::Note {
            section,
            paragraph,
            note_idx,
            is_endnote,
            note_para,
        }
    }

    pub const fn textbox(
        section: usize,
        paragraph: usize,
        textbox_idx: usize,
        sub_para: usize,
    ) -> Self {
        Self::TextBox {
            section,
            paragraph,
            textbox_idx,
            sub_para,
        }
    }

    /// Returns the owning top-level section index.
    pub const fn section_index(&self) -> usize {
        match self {
            Self::Body { section, .. }
            | Self::TableCell { section, .. }
            | Self::HeaderFooter { section, .. }
            | Self::Note { section, .. }
            | Self::TextBox { section, .. }
            | Self::ShapeText { section, .. }
            | Self::Caption { section, .. } => *section,
        }
    }

    /// Returns the owning top-level body paragraph index if anchored in a body paragraph.
    pub const fn root_paragraph_index(&self) -> Option<usize> {
        match self {
            Self::Body { paragraph, .. }
            | Self::TableCell { paragraph, .. }
            | Self::Note { paragraph, .. }
            | Self::TextBox { paragraph, .. }
            | Self::ShapeText { paragraph, .. }
            | Self::Caption { paragraph, .. } => Some(*paragraph),
            Self::HeaderFooter { .. } => None,
        }
    }

    /// Returns `true` when this path targets a paragraph inside a table cell.
    pub const fn is_in_table(&self) -> bool {
        matches!(self, Self::TableCell { .. })
    }
}

/// Caret placement affinity at a soft-wrapped line boundary.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum CaretAffinity {
    /// Downstream: associated with the character *following* `byte_offset`
    /// (placed at the start of the next visual line on a soft wrap).
    #[default]
    Leading,
    /// Upstream: associated with the character *preceding* `byte_offset`
    /// (placed at the end of the preceding visual line on a soft wrap).
    Trailing,
}

/// Canonical container-universal caret coordinate with soft-wrap affinity and sticky horizontal column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorPosition {
    pub path: NodePath,
    /// Logical UTF-8 byte offset within the target paragraph's editable text stream.
    /// Always maintained on a valid UAX #29 Extended Grapheme Cluster boundary.
    pub byte_offset: usize,
    pub affinity: CaretAffinity,
    /// Remembered horizontal coordinate (in points) preserved across consecutive vertical moves
    /// (`Up`/`Down`/`PageUp`/`PageDown`) and cleared on horizontal motion or edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_x_pt: Option<f64>,
}

/// Alias matching interactive cursor terminology.
pub type EditorCursor = EditorPosition;

impl Default for EditorPosition {
    fn default() -> Self {
        Self {
            path: NodePath::default(),
            byte_offset: 0,
            affinity: CaretAffinity::Leading,
            preferred_x_pt: None,
        }
    }
}

impl EditorPosition {
    pub fn new(path: NodePath, byte_offset: usize) -> Self {
        Self {
            path,
            byte_offset,
            affinity: CaretAffinity::Leading,
            preferred_x_pt: None,
        }
    }

    pub fn body(section: usize, paragraph: usize, byte_offset: usize) -> Self {
        Self::new(NodePath::body(section, paragraph), byte_offset)
    }

    pub fn with_affinity(mut self, affinity: CaretAffinity) -> Self {
        self.affinity = affinity;
        self
    }

    pub fn with_preferred_x(mut self, x_pt: Option<f64>) -> Self {
        self.preferred_x_pt = x_pt;
        self
    }

    /// Logical document-order comparison ignoring transient UI fields (`affinity`, `preferred_x_pt`).
    pub fn cmp_logical(&self, other: &Self) -> std::cmp::Ordering {
        self.path
            .cmp(&other.path)
            .then_with(|| self.byte_offset.cmp(&other.byte_offset))
    }

    /// Returns `true` if `self` and `other` reference the exact same paragraph and byte offset.
    pub fn same_logical(&self, other: &Self) -> bool {
        self.path == other.path && self.byte_offset == other.byte_offset
    }
}

// ---------------------------------------------------------------------------
// Universal Document Tree Resolution (`NodePath` -> `&Paragraph` / `&mut Paragraph`)
// ---------------------------------------------------------------------------

/// Resolve an immutable [`Paragraph`] reference from any [`NodePath`].
pub fn resolve_paragraph<'a>(doc: &'a Document, path: &NodePath) -> Option<&'a Paragraph> {
    match path {
        NodePath::Body { section, paragraph } => {
            doc.sections.get(*section)?.paragraphs.get(*paragraph)
        }
        NodePath::TableCell {
            section,
            paragraph,
            cell_path,
            cell_para,
        } => {
            if cell_path.is_empty() {
                return None;
            }
            let mut cur_para = doc.sections.get(*section)?.paragraphs.get(*paragraph)?;
            let last_idx = cell_path.len() - 1;
            for (depth, step) in cell_path.iter().enumerate() {
                let tbl = nth_table_in_para(cur_para, step.table_idx)?;
                let cell = tbl.cell(step.row, step.col)?;
                if depth == last_idx {
                    return cell.paragraphs.get(*cell_para);
                }
                let next_para_idx = cell_path[depth + 1].para_idx;
                cur_para = cell.paragraphs.get(next_para_idx)?;
            }
            None
        }
        NodePath::HeaderFooter {
            section,
            is_footer,
            index,
            paragraph,
        } => {
            let sec = doc.sections.get(*section)?;
            let list = if *is_footer {
                &sec.footers
            } else {
                &sec.headers
            };
            list.get(*index)?.paragraphs.get(*paragraph)
        }
        NodePath::Note {
            section,
            paragraph,
            note_idx,
            is_endnote,
            note_para,
        } => {
            let para = doc.sections.get(*section)?.paragraphs.get(*paragraph)?;
            let note = para
                .runs
                .iter()
                .filter_map(|r| match &r.control {
                    Some(InlineControl::Footnote(f)) if f.is_endnote == *is_endnote => {
                        Some(f.as_ref())
                    }
                    _ => None,
                })
                .nth(*note_idx)?;
            note.paragraphs.get(*note_para)
        }
        NodePath::TextBox {
            section,
            paragraph,
            textbox_idx,
            sub_para,
        } => {
            let para = doc.sections.get(*section)?.paragraphs.get(*paragraph)?;
            let tb = para
                .runs
                .iter()
                .filter_map(|r| match &r.control {
                    Some(InlineControl::TextBox(t)) => Some(t.as_ref()),
                    _ => None,
                })
                .nth(*textbox_idx)?;
            tb.paragraphs.get(*sub_para)
        }
        NodePath::ShapeText {
            section,
            paragraph,
            shape_idx,
            sub_para,
        } => {
            let para = doc.sections.get(*section)?.paragraphs.get(*paragraph)?;
            let sh = para
                .runs
                .iter()
                .filter_map(|r| match &r.control {
                    Some(InlineControl::Shape(s)) => Some(s.as_ref()),
                    _ => None,
                })
                .nth(*shape_idx)?;
            sh.paragraphs.get(*sub_para)
        }
        NodePath::Caption {
            section,
            paragraph,
            control_idx,
            sub_para,
        } => {
            // Look up caption paragraphs stored inside a Shape or TextBox control at `control_idx`.
            let para = doc.sections.get(*section)?.paragraphs.get(*paragraph)?;
            let run = para.runs.get(*control_idx)?;
            match &run.control {
                Some(InlineControl::TextBox(tb)) => tb.paragraphs.get(*sub_para),
                Some(InlineControl::Shape(sh)) => sh.paragraphs.get(*sub_para),
                _ => None,
            }
        }
    }
}

/// Resolve a mutable [`Paragraph`] reference from any [`NodePath`].
pub fn resolve_paragraph_mut<'a>(
    doc: &'a mut Document,
    path: &NodePath,
) -> Option<&'a mut Paragraph> {
    match path {
        NodePath::Body { section, paragraph } => doc
            .sections
            .get_mut(*section)?
            .paragraphs
            .get_mut(*paragraph),
        NodePath::TableCell {
            section,
            paragraph,
            cell_path,
            cell_para,
        } => {
            if cell_path.is_empty() {
                return None;
            }
            let mut cur_para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let last_idx = cell_path.len() - 1;
            for (depth, step) in cell_path.iter().enumerate() {
                let tbl = nth_table_in_para_mut(cur_para, step.table_idx)?;
                let cell = tbl.cell_mut(step.row, step.col)?;
                if depth == last_idx {
                    return cell.paragraphs.get_mut(*cell_para);
                }
                let next_para_idx = cell_path[depth + 1].para_idx;
                cur_para = cell.paragraphs.get_mut(next_para_idx)?;
            }
            None
        }
        NodePath::HeaderFooter {
            section,
            is_footer,
            index,
            paragraph,
        } => {
            let sec = doc.sections.get_mut(*section)?;
            let list = if *is_footer {
                &mut sec.footers
            } else {
                &mut sec.headers
            };
            list.get_mut(*index)?.paragraphs.get_mut(*paragraph)
        }
        NodePath::Note {
            section,
            paragraph,
            note_idx,
            is_endnote,
            note_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let note = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Footnote(f)) if f.is_endnote == *is_endnote => {
                        Some(f.as_mut())
                    }
                    _ => None,
                })
                .nth(*note_idx)?;
            note.paragraphs.get_mut(*note_para)
        }
        NodePath::TextBox {
            section,
            paragraph,
            textbox_idx,
            sub_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let tb = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::TextBox(t)) => Some(t.as_mut()),
                    _ => None,
                })
                .nth(*textbox_idx)?;
            tb.paragraphs.get_mut(*sub_para)
        }
        NodePath::ShapeText {
            section,
            paragraph,
            shape_idx,
            sub_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let sh = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Shape(s)) => Some(s.as_mut()),
                    _ => None,
                })
                .nth(*shape_idx)?;
            sh.paragraphs.get_mut(*sub_para)
        }
        NodePath::Caption {
            section,
            paragraph,
            control_idx,
            sub_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let run = para.runs.get_mut(*control_idx)?;
            match &mut run.control {
                Some(InlineControl::TextBox(tb)) => tb.paragraphs.get_mut(*sub_para),
                Some(InlineControl::Shape(sh)) => sh.paragraphs.get_mut(*sub_para),
                _ => None,
            }
        }
    }
}

/// Resolve the mutable paragraph vector (`Vec<Paragraph>`) that directly owns `path`,
/// along with the index of `path` within that vector.
pub fn resolve_paragraph_list_mut<'a>(
    doc: &'a mut Document,
    path: &NodePath,
) -> Option<(&'a mut Vec<Paragraph>, usize)> {
    match path {
        NodePath::Body { section, paragraph } => {
            let list = &mut doc.sections.get_mut(*section)?.paragraphs;
            if *paragraph < list.len() {
                Some((list, *paragraph))
            } else {
                None
            }
        }
        NodePath::TableCell {
            section,
            paragraph,
            cell_path,
            cell_para,
        } => {
            if cell_path.is_empty() {
                return None;
            }
            let mut cur_para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let last_idx = cell_path.len() - 1;
            for (depth, step) in cell_path.iter().enumerate() {
                let tbl = nth_table_in_para_mut(cur_para, step.table_idx)?;
                let cell = tbl.cell_mut(step.row, step.col)?;
                if depth == last_idx {
                    if *cell_para < cell.paragraphs.len() {
                        return Some((&mut cell.paragraphs, *cell_para));
                    } else {
                        return None;
                    }
                }
                let next_para_idx = cell_path[depth + 1].para_idx;
                cur_para = cell.paragraphs.get_mut(next_para_idx)?;
            }
            None
        }
        NodePath::HeaderFooter {
            section,
            is_footer,
            index,
            paragraph,
        } => {
            let sec = doc.sections.get_mut(*section)?;
            let hf = if *is_footer {
                sec.footers.get_mut(*index)?
            } else {
                sec.headers.get_mut(*index)?
            };
            if *paragraph < hf.paragraphs.len() {
                Some((&mut hf.paragraphs, *paragraph))
            } else {
                None
            }
        }
        NodePath::Note {
            section,
            paragraph,
            note_idx,
            is_endnote,
            note_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let note = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Footnote(f)) if f.is_endnote == *is_endnote => {
                        Some(f.as_mut())
                    }
                    _ => None,
                })
                .nth(*note_idx)?;
            if *note_para < note.paragraphs.len() {
                Some((&mut note.paragraphs, *note_para))
            } else {
                None
            }
        }
        NodePath::TextBox {
            section,
            paragraph,
            textbox_idx,
            sub_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let tb = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::TextBox(t)) => Some(t.as_mut()),
                    _ => None,
                })
                .nth(*textbox_idx)?;
            if *sub_para < tb.paragraphs.len() {
                Some((&mut tb.paragraphs, *sub_para))
            } else {
                None
            }
        }
        NodePath::ShapeText {
            section,
            paragraph,
            shape_idx,
            sub_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let sh = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Shape(s)) => Some(s.as_mut()),
                    _ => None,
                })
                .nth(*shape_idx)?;
            if *sub_para < sh.paragraphs.len() {
                Some((&mut sh.paragraphs, *sub_para))
            } else {
                None
            }
        }
        NodePath::Caption {
            section,
            paragraph,
            control_idx,
            sub_para,
        } => {
            let para = doc
                .sections
                .get_mut(*section)?
                .paragraphs
                .get_mut(*paragraph)?;
            let run = para.runs.get_mut(*control_idx)?;
            let list = match &mut run.control {
                Some(InlineControl::TextBox(tb)) => &mut tb.paragraphs,
                Some(InlineControl::Shape(sh)) => &mut sh.paragraphs,
                _ => return None,
            };
            if *sub_para < list.len() {
                Some((list, *sub_para))
            } else {
                None
            }
        }
    }
}

/// Resolve an immutable [`Table`] referenced by `(section, paragraph, prefix_steps, table_idx)`.
pub fn resolve_table<'a>(
    doc: &'a Document,
    section: usize,
    paragraph: usize,
    prefix_steps: &[CellStep],
    table_idx: usize,
) -> Option<&'a Table> {
    let mut cur_para = doc.sections.get(section)?.paragraphs.get(paragraph)?;
    for (depth, step) in prefix_steps.iter().enumerate() {
        let tbl = nth_table_in_para(cur_para, step.table_idx)?;
        let cell = tbl.cell(step.row, step.col)?;
        let next_para = if depth + 1 < prefix_steps.len() {
            prefix_steps[depth + 1].para_idx
        } else {
            0
        };
        cur_para = cell.paragraphs.get(next_para)?;
    }
    nth_table_in_para(cur_para, table_idx)
}

/// Resolve a mutable [`Table`] referenced by `(section, paragraph, prefix_steps, table_idx)`.
pub fn resolve_table_mut<'a>(
    doc: &'a mut Document,
    section: usize,
    paragraph: usize,
    prefix_steps: &[CellStep],
    table_idx: usize,
) -> Option<&'a mut Table> {
    let mut cur_para = doc
        .sections
        .get_mut(section)?
        .paragraphs
        .get_mut(paragraph)?;
    for (depth, step) in prefix_steps.iter().enumerate() {
        let tbl = nth_table_in_para_mut(cur_para, step.table_idx)?;
        let cell = tbl.cell_mut(step.row, step.col)?;
        let next_para = if depth + 1 < prefix_steps.len() {
            prefix_steps[depth + 1].para_idx
        } else {
            0
        };
        cur_para = cell.paragraphs.get_mut(next_para)?;
    }
    nth_table_in_para_mut(cur_para, table_idx)
}

pub(crate) fn nth_table_in_para(para: &Paragraph, table_idx: usize) -> Option<&Table> {
    para.runs
        .iter()
        .filter_map(|r| match &r.control {
            Some(InlineControl::Table(t)) => Some(t.as_ref()),
            _ => None,
        })
        .nth(table_idx)
}

pub(crate) fn nth_table_in_para_mut(para: &mut Paragraph, table_idx: usize) -> Option<&mut Table> {
    para.runs
        .iter_mut()
        .filter_map(|r| match &mut r.control {
            Some(InlineControl::Table(t)) => Some(t.as_mut()),
            _ => None,
        })
        .nth(table_idx)
}

/// Extract the canonical editable text stream of a paragraph (inline text runs + `\t`/`\n` controls).
pub fn editable_text(para: &Paragraph) -> String {
    let mut out = String::new();
    for run in &para.runs {
        if !run.text.is_empty() {
            out.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Tab => out.push('\t'),
                InlineControl::LineBreak => out.push('\n'),
                InlineControl::Field(f) if !f.text.is_empty() => {
                    out.push_str(&f.text);
                }
                _ => {}
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// UAX #29 Extended Grapheme Cluster Segmentation Engine
// ---------------------------------------------------------------------------

/// UAX #29 Grapheme_Cluster_Break property classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GcbClass {
    Other,
    Cr,
    Lf,
    Control,
    Extend,
    Zwj,
    RegionalIndicator,
    Prepend,
    SpacingMark,
    HangulL,
    HangulV,
    HangulT,
    HangulLv,
    HangulLvt,
    ExtendedPictographic,
}

#[inline]
fn classify_gcb(ch: char) -> GcbClass {
    let cp = ch as u32;
    if cp == 0x000D {
        return GcbClass::Cr;
    }
    if cp == 0x000A {
        return GcbClass::Lf;
    }
    if cp == 0x200D {
        return GcbClass::Zwj;
    }
    if (0x1F1E6..=0x1F1FF).contains(&cp) {
        return GcbClass::RegionalIndicator;
    }
    // Modern Hangul precomposed syllables (U+AC00..=U+D7A3)
    if (0xAC00..=0xD7A3).contains(&cp) {
        return if (cp - 0xAC00).is_multiple_of(28) {
            GcbClass::HangulLv
        } else {
            GcbClass::HangulLvt
        };
    }
    // Hangul Jamo L / V / T (including Extended-A and Extended-B)
    if (0x1100..=0x115F).contains(&cp) || (0xA960..=0xA97C).contains(&cp) {
        return GcbClass::HangulL;
    }
    if (0x1160..=0x11A7).contains(&cp) || (0xD7B0..=0xD7C6).contains(&cp) {
        return GcbClass::HangulV;
    }
    if (0x11A8..=0x11FF).contains(&cp) || (0xD7CB..=0xD7FB).contains(&cp) {
        return GcbClass::HangulT;
    }
    // Control characters (excluding CR/LF/ZWNJ/ZWJ)
    if cp <= 0x001F
        || (0x007F..=0x009F).contains(&cp)
        || matches!(
            cp,
            0x00AD
                | 0x061C
                | 0x180E
                | 0x200B
                | 0x200E
                | 0x200F
                | 0x2028..=0x202E
                | 0x2060..=0x206F
                | 0xFEFF
        )
    {
        return GcbClass::Control;
    }
    // Extend: combining marks, variation selectors, emoji skin-tone modifiers, ZWNJ, tag chars,
    // Hangul/CJK tone marks, keycap combining mark, Kana voiced marks.
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C
            | 0x20D0..=0x20FF
            | 0x302A..=0x302F
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x1F3FB..=0x1F3FF
            | 0xE0020..=0xE007F
            | 0xE0100..=0xE01EF
    ) {
        return GcbClass::Extend;
    }
    // SpacingMark (common Indic/Southeast Asian spacing combining marks)
    if matches!(
        cp,
        0x0903 | 0x093B | 0x093E..=0x0940 | 0x0949..=0x094C | 0x094E..=0x094F
    ) {
        return GcbClass::SpacingMark;
    }
    // Prepend (Arabic/Syriac/Brahmic prepend marks)
    if matches!(
        cp,
        0x0600..=0x0605 | 0x06DD | 0x070F | 0x08E2 | 0x110BD | 0x110CD
    ) {
        return GcbClass::Prepend;
    }
    // Extended_Pictographic (Emoji symbols & pictographs for GB11 ZWJ sequences)
    if matches!(
        cp,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x21AA
            | 0x2300..=0x23FF
            | 0x24C2
            | 0x25AA..=0x25FE
            | 0x2600..=0x27BF
            | 0x2934..=0x2935
            | 0x2B00..=0x2BFF
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1F1E5
            | 0x1F200..=0x1F3FA
            | 0x1F400..=0x1FAFF
    ) {
        return GcbClass::ExtendedPictographic;
    }
    GcbClass::Other
}

/// Compute all UAX #29 Extended Grapheme Cluster UTF-8 byte boundary offsets for `text`,
/// always beginning with `0` and ending with `text.len()`.
pub fn grapheme_boundaries_utf8(text: &str) -> Vec<usize> {
    if text.is_empty() {
        return vec![0];
    }
    let mut bounds = Vec::with_capacity(text.chars().count() + 1);
    bounds.push(0);

    let mut iter = text.char_indices();
    let Some((_, first_ch)) = iter.next() else {
        return bounds;
    };
    let mut prev = classify_gcb(first_ch);
    let mut ri_odd = prev == GcbClass::RegionalIndicator;
    // Tracks GB11 state: true when we saw Extended_Pictographic followed by zero or more Extend.
    let mut ext_pic_extend_chain = prev == GcbClass::ExtendedPictographic;
    let mut after_ext_pic_zwj = false;

    for (byte_idx, ch) in iter {
        let curr = classify_gcb(ch);

        let should_break = if prev == GcbClass::Cr && curr == GcbClass::Lf {
            // GB3: CR × LF
            false
        } else if matches!(prev, GcbClass::Control | GcbClass::Cr | GcbClass::Lf)
            || matches!(curr, GcbClass::Control | GcbClass::Cr | GcbClass::Lf)
        {
            // GB4 & GB5
            true
        } else if prev == GcbClass::HangulL
            && matches!(
                curr,
                GcbClass::HangulL | GcbClass::HangulV | GcbClass::HangulLv | GcbClass::HangulLvt
            )
        {
            // GB6
            false
        } else if matches!(prev, GcbClass::HangulLv | GcbClass::HangulV)
            && matches!(curr, GcbClass::HangulV | GcbClass::HangulT)
        {
            // GB7
            false
        } else if matches!(prev, GcbClass::HangulLvt | GcbClass::HangulT)
            && curr == GcbClass::HangulT
        {
            // GB8
            false
        } else if matches!(
            curr,
            GcbClass::Extend | GcbClass::Zwj | GcbClass::SpacingMark
        ) {
            // GB9 & GB9a
            false
        } else if prev == GcbClass::Prepend {
            // GB9b
            false
        } else if after_ext_pic_zwj && curr == GcbClass::ExtendedPictographic {
            // GB11: ExtPic Extend* ZWJ × ExtPic
            false
        } else if ri_odd && curr == GcbClass::RegionalIndicator {
            // GB12 & GB13: pair Regional Indicators
            false
        } else {
            // GB999
            true
        };

        if should_break {
            bounds.push(byte_idx);
        }

        // Update state machines for next step
        if curr == GcbClass::RegionalIndicator {
            ri_odd = if should_break { true } else { !ri_odd };
        } else {
            ri_odd = false;
        }

        if curr == GcbClass::ExtendedPictographic {
            ext_pic_extend_chain = true;
            after_ext_pic_zwj = false;
        } else if curr == GcbClass::Extend && ext_pic_extend_chain {
            // Preserve ext_pic_extend_chain across Extend*
            after_ext_pic_zwj = false;
        } else if curr == GcbClass::Zwj && ext_pic_extend_chain {
            ext_pic_extend_chain = false;
            after_ext_pic_zwj = true;
        } else {
            ext_pic_extend_chain = false;
            after_ext_pic_zwj = false;
        }

        prev = curr;
    }

    bounds.push(text.len());
    bounds
}

/// Split `text` into UAX #29 Extended Grapheme Cluster slices.
pub fn split_graphemes(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let bounds = grapheme_boundaries_utf8(text);
    bounds.windows(2).map(|w| &text[w[0]..w[1]]).collect()
}

/// Snapping direction when clamping an arbitrary byte/UTF-16 offset to a grapheme boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapDirection {
    Floor,
    Ceil,
    Nearest,
}

/// O(log N) bidirectional coordinate index between UTF-8 bytes, UTF-16 code units,
/// Unicode scalar indices (`char`), and UAX #29 Extended Grapheme Clusters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextCoordinateMap {
    /// UTF-8 byte offset of each grapheme boundary (`len == grapheme_count + 1`).
    grapheme_utf8: Vec<usize>,
    /// UTF-16 code-unit offset of each grapheme boundary (`len == grapheme_count + 1`).
    grapheme_utf16: Vec<usize>,
    /// UTF-8 byte offset of each Unicode scalar (`char`) boundary (`len == char_count + 1`).
    char_utf8: Vec<usize>,
    /// UTF-16 code-unit offset of each Unicode scalar (`char`) boundary (`len == char_count + 1`).
    char_utf16: Vec<usize>,
}

impl TextCoordinateMap {
    /// Build a coordinate index for `text` in a single O(N) pass.
    pub fn build(text: &str) -> Self {
        let grapheme_utf8 = grapheme_boundaries_utf8(text);
        let mut grapheme_utf16 = Vec::with_capacity(grapheme_utf8.len());
        let mut char_utf8 = Vec::with_capacity(text.len().min(64) + 1);
        let mut char_utf16 = Vec::with_capacity(text.len().min(64) + 1);

        let mut u16_acc = 0usize;
        let mut g_cursor = 0usize;
        for (b_idx, ch) in text.char_indices() {
            while g_cursor < grapheme_utf8.len() && grapheme_utf8[g_cursor] == b_idx {
                grapheme_utf16.push(u16_acc);
                g_cursor += 1;
            }
            char_utf8.push(b_idx);
            char_utf16.push(u16_acc);
            u16_acc += ch.len_utf16();
        }
        char_utf8.push(text.len());
        char_utf16.push(u16_acc);
        while g_cursor < grapheme_utf8.len() {
            grapheme_utf16.push(u16_acc);
            g_cursor += 1;
        }

        Self {
            grapheme_utf8,
            grapheme_utf16,
            char_utf8,
            char_utf16,
        }
    }

    #[inline]
    pub fn utf8_len(&self) -> usize {
        *self.grapheme_utf8.last().unwrap_or(&0)
    }

    #[inline]
    pub fn utf16_len(&self) -> usize {
        *self.grapheme_utf16.last().unwrap_or(&0)
    }

    #[inline]
    pub fn grapheme_count(&self) -> usize {
        self.grapheme_utf8.len().saturating_sub(1)
    }

    #[inline]
    pub fn char_count(&self) -> usize {
        self.char_utf8.len().saturating_sub(1)
    }

    #[inline]
    pub fn grapheme_utf8_boundaries(&self) -> &[usize] {
        &self.grapheme_utf8
    }

    #[inline]
    pub fn grapheme_utf16_boundaries(&self) -> &[usize] {
        &self.grapheme_utf16
    }

    /// O(log N) convert grapheme index to UTF-8 byte offset.
    #[inline]
    pub fn grapheme_to_utf8(&self, grapheme_idx: usize) -> usize {
        let clamped = grapheme_idx.min(self.grapheme_count());
        self.grapheme_utf8[clamped]
    }

    /// O(log N) convert grapheme index to UTF-16 code-unit offset.
    #[inline]
    pub fn grapheme_to_utf16(&self, grapheme_idx: usize) -> usize {
        let clamped = grapheme_idx.min(self.grapheme_count());
        self.grapheme_utf16[clamped]
    }

    /// O(log N) convert UTF-8 byte offset to grapheme index (snapping down to enclosing cluster start).
    #[inline]
    pub fn utf8_to_grapheme(&self, byte_off: usize) -> usize {
        let clamped = byte_off.min(self.utf8_len());
        match self.grapheme_utf8.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(ins) => ins.saturating_sub(1),
        }
    }

    /// O(log N) convert UTF-16 code-unit offset to grapheme index (snapping down on interior offsets).
    #[inline]
    pub fn utf16_to_grapheme(&self, utf16_off: usize) -> usize {
        let clamped = utf16_off.min(self.utf16_len());
        match self.grapheme_utf16.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(ins) => ins.saturating_sub(1),
        }
    }

    /// O(log N) convert UTF-8 byte offset to exact UTF-16 code-unit offset.
    /// Interior scalar bytes snap cleanly to the enclosing scalar start (never producing lone surrogates).
    #[inline]
    pub fn utf8_to_utf16(&self, byte_off: usize) -> usize {
        let clamped = byte_off.min(self.utf8_len());
        match self.char_utf8.binary_search(&clamped) {
            Ok(idx) => self.char_utf16[idx],
            Err(ins) => self.char_utf16[ins.saturating_sub(1)],
        }
    }

    /// O(log N) convert UTF-16 code-unit offset to UTF-8 byte offset.
    /// Interior surrogate offsets snap safely to the enclosing scalar's UTF-8 boundary.
    #[inline]
    pub fn utf16_to_utf8(&self, utf16_off: usize) -> usize {
        let clamped = utf16_off.min(self.utf16_len());
        match self.char_utf16.binary_search(&clamped) {
            Ok(idx) => self.char_utf8[idx],
            Err(ins) => self.char_utf8[ins.saturating_sub(1)],
        }
    }

    /// O(log N) convert UTF-16 code-unit offset to a safe grapheme-aligned UTF-8 byte offset.
    #[inline]
    pub fn utf16_to_grapheme_utf8(&self, utf16_off: usize) -> usize {
        self.grapheme_to_utf8(self.utf16_to_grapheme(utf16_off))
    }

    /// O(log N) convert UTF-8 byte offset to Unicode scalar (`char`) index.
    #[inline]
    pub fn utf8_to_char_index(&self, byte_off: usize) -> usize {
        let clamped = byte_off.min(self.utf8_len());
        match self.char_utf8.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(ins) => ins.saturating_sub(1),
        }
    }

    /// O(1) convert Unicode scalar (`char`) index to UTF-8 byte offset.
    #[inline]
    pub fn char_index_to_utf8(&self, char_idx: usize) -> usize {
        let clamped = char_idx.min(self.char_count());
        self.char_utf8[clamped]
    }

    /// O(log N) snap an arbitrary UTF-8 byte offset onto a valid grapheme cluster boundary.
    pub fn snap_utf8(&self, byte_off: usize, dir: SnapDirection) -> usize {
        let clamped = byte_off.min(self.utf8_len());
        match self.grapheme_utf8.binary_search(&clamped) {
            Ok(idx) => self.grapheme_utf8[idx],
            Err(ins) => {
                let lo = self.grapheme_utf8[ins.saturating_sub(1)];
                let hi = self.grapheme_utf8[ins.min(self.grapheme_count())];
                match dir {
                    SnapDirection::Floor => lo,
                    SnapDirection::Ceil => hi,
                    SnapDirection::Nearest => {
                        if clamped.saturating_sub(lo) <= hi.saturating_sub(clamped) {
                            lo
                        } else {
                            hi
                        }
                    }
                }
            }
        }
    }

    /// Returns the UTF-8 byte offset of the next grapheme boundary strictly after `byte_off`
    /// (or `utf8_len()` if already at end).
    pub fn next_grapheme_utf8(&self, byte_off: usize) -> usize {
        let clamped = byte_off.min(self.utf8_len());
        let g = self.utf8_to_grapheme(clamped);
        let next_g = (g + 1).min(self.grapheme_count());
        self.grapheme_utf8[next_g]
    }

    /// Returns the UTF-8 byte offset of the previous grapheme boundary strictly before `byte_off`
    /// (or `0` if already at start).
    pub fn prev_grapheme_utf8(&self, byte_off: usize) -> usize {
        let clamped = byte_off.min(self.utf8_len());
        match self.grapheme_utf8.binary_search(&clamped) {
            Ok(0) => 0,
            Ok(idx) => self.grapheme_utf8[idx - 1],
            Err(ins) => self.grapheme_utf8[ins.saturating_sub(1)],
        }
    }
}

// ---------------------------------------------------------------------------
// Logical Editable Stream <-> HWP 5.0 Raw `PARA_TEXT` 8-Unit Control Slot Map
// ---------------------------------------------------------------------------

/// Entry describing one contiguous segment in a paragraph's logical vs. HWP5 raw UTF-16 stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParaSlotSegment {
    pub logical_start: usize,
    pub logical_len: usize,
    pub raw_utf16_start: usize,
    pub raw_utf16_len: usize,
    pub is_control: bool,
}

/// Bijective mapping between logical caret stops (1 stop per inline object, 0 stops for anchors)
/// and HWP 5.0 raw `PARA_TEXT` UTF-16 code-unit offsets (8 units per extended/inline control).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParaSlotMap {
    segments: Vec<ParaSlotSegment>,
    total_logical: usize,
    total_raw_utf16: usize,
}

impl ParaSlotMap {
    /// Build a [`ParaSlotMap`] for a canonical IR [`Paragraph`].
    pub fn from_paragraph(para: &Paragraph) -> Self {
        let mut segments = Vec::new();
        let mut logical_cursor = 0usize;
        let mut raw_cursor = 0usize;

        for run in &para.runs {
            if !run.text.is_empty() {
                let g_count = split_graphemes(&run.text).len();
                let u16_len: usize = run.text.chars().map(char::len_utf16).sum();
                segments.push(ParaSlotSegment {
                    logical_start: logical_cursor,
                    logical_len: g_count,
                    raw_utf16_start: raw_cursor,
                    raw_utf16_len: u16_len,
                    is_control: false,
                });
                logical_cursor += g_count;
                raw_cursor += u16_len;
            }
            if let Some(ctrl) = &run.control {
                let (l_len, r_len) = match ctrl {
                    // Atomic inline objects / controls occupy 1 logical stop and 8 raw HWP5 u16 slots.
                    InlineControl::Table(_)
                    | InlineControl::Picture(_)
                    | InlineControl::Equation(_)
                    | InlineControl::Shape(_)
                    | InlineControl::TextBox(_)
                    | InlineControl::Chart(_)
                    | InlineControl::Emf(_)
                    | InlineControl::Footnote(_)
                    | InlineControl::Tab => (1, 8),
                    // LineBreak is a 1-unit char (`0x000A`) occupying 1 logical stop.
                    InlineControl::LineBreak => (1, 1),
                    // Field wrappers: field text itself is editable, begin/end markers are 8+8 raw units.
                    InlineControl::Field(f) => {
                        let g_count = split_graphemes(&f.text).len();
                        let u16_len: usize = f.text.chars().map(char::len_utf16).sum();
                        (g_count, 16 + u16_len)
                    }
                    // Zero-width structural page/column breaks occupy 0 caret stops.
                    InlineControl::PageBreak | InlineControl::ColumnBreak => (0, 8),
                };
                segments.push(ParaSlotSegment {
                    logical_start: logical_cursor,
                    logical_len: l_len,
                    raw_utf16_start: raw_cursor,
                    raw_utf16_len: r_len,
                    is_control: true,
                });
                logical_cursor += l_len;
                raw_cursor += r_len;
            }
        }

        Self {
            segments,
            total_logical: logical_cursor,
            total_raw_utf16: raw_cursor,
        }
    }

    pub fn total_logical_stops(&self) -> usize {
        self.total_logical
    }

    pub fn total_raw_utf16_units(&self) -> usize {
        self.total_raw_utf16
    }

    pub fn segments(&self) -> &[ParaSlotSegment] {
        &self.segments
    }

    /// Map a logical stop index to its HWP 5.0 raw `PARA_TEXT` UTF-16 offset.
    pub fn logical_to_raw_utf16(&self, logical_idx: usize) -> usize {
        if logical_idx >= self.total_logical {
            return self.total_raw_utf16;
        }
        for seg in &self.segments {
            if logical_idx < seg.logical_start + seg.logical_len {
                let delta = logical_idx - seg.logical_start;
                if seg.is_control && seg.logical_len <= 1 {
                    return seg.raw_utf16_start;
                }
                let scaled = (delta * seg.raw_utf16_len)
                    .checked_div(seg.logical_len)
                    .unwrap_or(0);
                return seg.raw_utf16_start + scaled;
            }
        }
        self.total_raw_utf16
    }

    /// Map an HWP 5.0 raw `PARA_TEXT` UTF-16 offset back to its logical stop index.
    pub fn raw_utf16_to_logical(&self, raw_idx: usize) -> usize {
        if raw_idx >= self.total_raw_utf16 {
            return self.total_logical;
        }
        for seg in &self.segments {
            if raw_idx < seg.raw_utf16_start + seg.raw_utf16_len {
                let delta = raw_idx - seg.raw_utf16_start;
                if seg.is_control && seg.logical_len <= 1 {
                    return seg.logical_start;
                }
                let scaled = (delta * seg.logical_len)
                    .checked_div(seg.raw_utf16_len)
                    .unwrap_or(0);
                return seg.logical_start + scaled;
            }
        }
        self.total_logical
    }
}

// ---------------------------------------------------------------------------
// Soft-Wrap Line Affinity & Vertical Navigation Geometry
// ---------------------------------------------------------------------------

/// Visual line geometry within a paragraph for soft-wrap affinity and vertical Up/Down motion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WrappedLineSpan {
    pub line_idx: usize,
    /// Inclusive start UTF-8 byte offset in the paragraph's editable text.
    pub start_byte: usize,
    /// Exclusive end UTF-8 byte offset in the paragraph's editable text.
    pub end_byte: usize,
    pub x_start_pt: f64,
    pub width_pt: f64,
    pub y_pt: f64,
    pub height_pt: f64,
    pub is_rtl: bool,
    pub is_vertical: bool,
}

impl WrappedLineSpan {
    /// Estimate horizontal X coordinate (in points) for `byte_offset` clamped to `[start_byte, end_byte]`.
    pub fn x_for_byte(&self, byte_offset: usize) -> f64 {
        let span = self.end_byte.saturating_sub(self.start_byte);
        if span == 0 || self.width_pt <= 1e-9 {
            return if self.is_rtl {
                self.x_start_pt + self.width_pt
            } else {
                self.x_start_pt
            };
        }
        let rel = byte_offset
            .clamp(self.start_byte, self.end_byte)
            .saturating_sub(self.start_byte);
        let frac = rel as f64 / span as f64;
        if self.is_rtl {
            self.x_start_pt + self.width_pt * (1.0 - frac)
        } else {
            self.x_start_pt + self.width_pt * frac
        }
    }

    /// Map a target horizontal coordinate `x_pt` back to the nearest grapheme-aligned UTF-8 byte offset
    /// within this line.
    pub fn byte_for_x(&self, text: &str, x_pt: f64) -> usize {
        let map = TextCoordinateMap::build(text);
        if self.end_byte <= self.start_byte || self.width_pt <= 1e-9 {
            return map.snap_utf8(self.start_byte, SnapDirection::Floor);
        }
        let frac = if self.is_rtl {
            ((self.x_start_pt + self.width_pt - x_pt) / self.width_pt).clamp(0.0, 1.0)
        } else {
            ((x_pt - self.x_start_pt) / self.width_pt).clamp(0.0, 1.0)
        };
        let raw_byte =
            self.start_byte + (frac * (self.end_byte - self.start_byte) as f64).round() as usize;
        map.snap_utf8(
            raw_byte.clamp(self.start_byte, self.end_byte),
            SnapDirection::Nearest,
        )
    }
}

/// Resolve which visual wrapped line hosts `(byte_offset, affinity)` and return `(line_index, caret_x_pt)`.
///
/// On a soft wrap between line `k` (`[a, b)`) and line `k+1` (`[b, c)`):
/// - `(b, CaretAffinity::Trailing)` resolves to the visual end of line `k`.
/// - `(b, CaretAffinity::Leading)` resolves to the visual start of line `k+1`.
pub fn resolve_caret_on_wrapped_lines(
    lines: &[WrappedLineSpan],
    byte_offset: usize,
    affinity: CaretAffinity,
) -> Option<(usize, f64)> {
    if lines.is_empty() {
        return None;
    }
    // Check exact soft-wrap boundary first.
    for idx in 0..lines.len().saturating_sub(1) {
        let curr = &lines[idx];
        let next = &lines[idx + 1];
        if curr.end_byte == byte_offset && next.start_byte == byte_offset {
            return match affinity {
                CaretAffinity::Trailing => Some((idx, curr.x_for_byte(curr.end_byte))),
                CaretAffinity::Leading => Some((idx + 1, next.x_for_byte(next.start_byte))),
            };
        }
    }
    for (idx, line) in lines.iter().enumerate() {
        if byte_offset >= line.start_byte && byte_offset <= line.end_byte {
            return Some((idx, line.x_for_byte(byte_offset)));
        }
    }
    let last = lines.last()?;
    Some((lines.len() - 1, last.x_for_byte(byte_offset)))
}

/// Horizontal movement direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizontalDir {
    Left,
    Right,
}

/// Vertical movement direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalDir {
    Up,
    Down,
}

/// Step an [`EditorPosition`] left or right by one UAX #29 Extended Grapheme Cluster,
/// crossing paragraph and section boundaries cleanly and clearing `preferred_x_pt`.
pub fn move_caret_horizontal(
    doc: &Document,
    pos: &EditorPosition,
    dir: HorizontalDir,
    step_into_tables: bool,
) -> EditorPosition {
    let Some(para) = resolve_paragraph(doc, &pos.path) else {
        return EditorPosition::default();
    };
    let text = editable_text(para);
    let map = TextCoordinateMap::build(&text);
    let clamped = map.snap_utf8(pos.byte_offset, SnapDirection::Floor);

    match dir {
        HorizontalDir::Left => {
            if clamped > 0 {
                let prev = map.prev_grapheme_utf8(clamped);
                return EditorPosition {
                    path: pos.path.clone(),
                    byte_offset: prev,
                    affinity: CaretAffinity::Leading,
                    preferred_x_pt: None,
                };
            }
            // Cross backward to previous paragraph in same container
            match &pos.path {
                NodePath::Body { section, paragraph } => {
                    if *paragraph > 0 {
                        let prev_path = NodePath::body(*section, paragraph - 1);
                        let prev_len = resolve_paragraph(doc, &prev_path)
                            .map(|p| editable_text(p).len())
                            .unwrap_or(0);
                        EditorPosition::new(prev_path, prev_len)
                    } else if *section > 0 {
                        let prev_sec = section - 1;
                        let last_p = doc
                            .sections
                            .get(prev_sec)
                            .map(|s| s.paragraphs.len().saturating_sub(1))
                            .unwrap_or(0);
                        let prev_path = NodePath::body(prev_sec, last_p);
                        let prev_len = resolve_paragraph(doc, &prev_path)
                            .map(|p| editable_text(p).len())
                            .unwrap_or(0);
                        EditorPosition::new(prev_path, prev_len)
                    } else {
                        EditorPosition::new(pos.path.clone(), 0)
                    }
                }
                NodePath::TableCell {
                    section,
                    paragraph,
                    cell_path,
                    cell_para,
                } => {
                    if *cell_para > 0 {
                        let prev_path = NodePath::TableCell {
                            section: *section,
                            paragraph: *paragraph,
                            cell_path: cell_path.clone(),
                            cell_para: cell_para - 1,
                        };
                        let prev_len = resolve_paragraph(doc, &prev_path)
                            .map(|p| editable_text(p).len())
                            .unwrap_or(0);
                        EditorPosition::new(prev_path, prev_len)
                    } else {
                        EditorPosition::new(pos.path.clone(), 0)
                    }
                }
                _ => EditorPosition::new(pos.path.clone(), 0),
            }
        }
        HorizontalDir::Right => {
            if clamped < map.utf8_len() {
                let next = map.next_grapheme_utf8(clamped);
                return EditorPosition {
                    path: pos.path.clone(),
                    byte_offset: next,
                    affinity: CaretAffinity::Leading,
                    preferred_x_pt: None,
                };
            }
            // At end of paragraph: optionally step into inline table if present.
            if step_into_tables
                && let NodePath::Body { section, paragraph } = &pos.path
                && para.tables().next().is_some()
            {
                let target = NodePath::table_cell(*section, *paragraph, 0, 0, 0, 0);
                if resolve_paragraph(doc, &target).is_some() {
                    return EditorPosition::new(target, 0);
                }
            }
            // Cross forward to next paragraph in same container
            match &pos.path {
                NodePath::Body { section, paragraph } => {
                    if let Some(sec) = doc.sections.get(*section)
                        && *paragraph + 1 < sec.paragraphs.len()
                    {
                        EditorPosition::body(*section, paragraph + 1, 0)
                    } else if *section + 1 < doc.sections.len() {
                        EditorPosition::body(section + 1, 0, 0)
                    } else {
                        EditorPosition::new(pos.path.clone(), map.utf8_len())
                    }
                }
                NodePath::TableCell {
                    section,
                    paragraph,
                    cell_path,
                    cell_para,
                } => {
                    let next_path = NodePath::TableCell {
                        section: *section,
                        paragraph: *paragraph,
                        cell_path: cell_path.clone(),
                        cell_para: cell_para + 1,
                    };
                    if resolve_paragraph(doc, &next_path).is_some() {
                        EditorPosition::new(next_path, 0)
                    } else {
                        EditorPosition::new(pos.path.clone(), map.utf8_len())
                    }
                }
                _ => EditorPosition::new(pos.path.clone(), map.utf8_len()),
            }
        }
    }
}

/// Move vertically (`Up` or `Down`) across soft-wrapped lines inside a paragraph,
/// or across adjacent body paragraphs / table rows, preserving sticky `preferred_x_pt`.
pub fn move_caret_vertical(
    doc: &Document,
    pos: &EditorPosition,
    dir: VerticalDir,
    wrapped_lines: Option<&[WrappedLineSpan]>,
) -> EditorPosition {
    let para_text = resolve_paragraph(doc, &pos.path)
        .map(editable_text)
        .unwrap_or_default();

    // 1. Intra-paragraph wrapped line motion when visual line spans are supplied.
    if let Some(lines) = wrapped_lines
        && lines.len() > 1
        && let Some((cur_line, current_x)) =
            resolve_caret_on_wrapped_lines(lines, pos.byte_offset, pos.affinity)
    {
        let sticky_x = pos.preferred_x_pt.unwrap_or(current_x);
        match dir {
            VerticalDir::Up if cur_line > 0 => {
                let target_line = &lines[cur_line - 1];
                let byte_off = target_line.byte_for_x(&para_text, sticky_x);
                let affinity = if byte_off == target_line.end_byte
                    && target_line.end_byte == lines[cur_line].start_byte
                {
                    CaretAffinity::Trailing
                } else {
                    CaretAffinity::Leading
                };
                return EditorPosition {
                    path: pos.path.clone(),
                    byte_offset: byte_off,
                    affinity,
                    preferred_x_pt: Some(sticky_x),
                };
            }
            VerticalDir::Down if cur_line + 1 < lines.len() => {
                let target_line = &lines[cur_line + 1];
                let byte_off = target_line.byte_for_x(&para_text, sticky_x);
                return EditorPosition {
                    path: pos.path.clone(),
                    byte_offset: byte_off,
                    affinity: CaretAffinity::Leading,
                    preferred_x_pt: Some(sticky_x),
                };
            }
            _ => {}
        }
    }

    // 2. Fallback / cross-paragraph or cross-table-row vertical navigation preserving `preferred_x_pt`.
    let char_width_pt = 6.0;
    let map = TextCoordinateMap::build(&para_text);
    let current_g = map.utf8_to_grapheme(pos.byte_offset);
    let sticky_x = pos
        .preferred_x_pt
        .unwrap_or(current_g as f64 * char_width_pt);
    let target_g = (sticky_x / char_width_pt).round().max(0.0) as usize;

    match &pos.path {
        NodePath::Body { section, paragraph } => {
            let next_path = match dir {
                VerticalDir::Up => {
                    if *paragraph > 0 {
                        Some(NodePath::body(*section, paragraph - 1))
                    } else if *section > 0 {
                        let ps = section - 1;
                        let lp = doc.sections[ps].paragraphs.len().saturating_sub(1);
                        Some(NodePath::body(ps, lp))
                    } else {
                        None
                    }
                }
                VerticalDir::Down => {
                    if let Some(sec) = doc.sections.get(*section)
                        && *paragraph + 1 < sec.paragraphs.len()
                    {
                        Some(NodePath::body(*section, paragraph + 1))
                    } else if *section + 1 < doc.sections.len() {
                        Some(NodePath::body(section + 1, 0))
                    } else {
                        None
                    }
                }
            };
            if let Some(np) = next_path
                && let Some(target_p) = resolve_paragraph(doc, &np)
            {
                let tmap = TextCoordinateMap::build(&editable_text(target_p));
                let off = tmap.grapheme_to_utf8(target_g);
                return EditorPosition {
                    path: np,
                    byte_offset: off,
                    affinity: CaretAffinity::Leading,
                    preferred_x_pt: Some(sticky_x),
                };
            }
            EditorPosition {
                preferred_x_pt: Some(sticky_x),
                ..pos.clone()
            }
        }
        NodePath::TableCell {
            section,
            paragraph,
            cell_path,
            cell_para,
        } => {
            // Move within cell paragraphs first, then across table rows!
            match dir {
                VerticalDir::Up => {
                    if *cell_para > 0 {
                        let np = NodePath::TableCell {
                            section: *section,
                            paragraph: *paragraph,
                            cell_path: cell_path.clone(),
                            cell_para: cell_para - 1,
                        };
                        if let Some(tp) = resolve_paragraph(doc, &np) {
                            let tmap = TextCoordinateMap::build(&editable_text(tp));
                            return EditorPosition {
                                path: np,
                                byte_offset: tmap.grapheme_to_utf8(target_g),
                                affinity: CaretAffinity::Leading,
                                preferred_x_pt: Some(sticky_x),
                            };
                        }
                    }
                    // Step to row above in the innermost table
                    if let Some(last) = cell_path.last() {
                        if last.row > 0 {
                            let mut next_cp = cell_path.clone();
                            let prefix = &cell_path[..cell_path.len() - 1];
                            if let Some(tbl) =
                                resolve_table(doc, *section, *paragraph, prefix, last.table_idx)
                            {
                                let (ar, ac) =
                                    resolve_cell_owner_anchor(tbl, last.row - 1, last.col);
                                if let Some(slot) = next_cp.last_mut() {
                                    slot.row = ar;
                                    slot.col = ac;
                                }
                                let last_cp = tbl
                                    .cell(ar, ac)
                                    .map(|c| c.paragraphs.len().saturating_sub(1))
                                    .unwrap_or(0);
                                let np = NodePath::TableCell {
                                    section: *section,
                                    paragraph: *paragraph,
                                    cell_path: next_cp,
                                    cell_para: last_cp,
                                };
                                if let Some(tp) = resolve_paragraph(doc, &np) {
                                    let tmap = TextCoordinateMap::build(&editable_text(tp));
                                    return EditorPosition {
                                        path: np,
                                        byte_offset: tmap.grapheme_to_utf8(target_g),
                                        affinity: CaretAffinity::Leading,
                                        preferred_x_pt: Some(sticky_x),
                                    };
                                }
                            }
                        } else if cell_path.len() == 1 && *paragraph > 0 {
                            // Leave row 0 upward into preceding body paragraph
                            let np = NodePath::body(*section, paragraph - 1);
                            if let Some(tp) = resolve_paragraph(doc, &np) {
                                let tmap = TextCoordinateMap::build(&editable_text(tp));
                                return EditorPosition {
                                    path: np,
                                    byte_offset: tmap.grapheme_to_utf8(target_g),
                                    affinity: CaretAffinity::Leading,
                                    preferred_x_pt: Some(sticky_x),
                                };
                            }
                        }
                    }
                }
                VerticalDir::Down => {
                    let next_in_cell = NodePath::TableCell {
                        section: *section,
                        paragraph: *paragraph,
                        cell_path: cell_path.clone(),
                        cell_para: cell_para + 1,
                    };
                    if let Some(tp) = resolve_paragraph(doc, &next_in_cell) {
                        let tmap = TextCoordinateMap::build(&editable_text(tp));
                        return EditorPosition {
                            path: next_in_cell,
                            byte_offset: tmap.grapheme_to_utf8(target_g),
                            affinity: CaretAffinity::Leading,
                            preferred_x_pt: Some(sticky_x),
                        };
                    }
                    // Step to row below in the innermost table
                    if let Some(last) = cell_path.last() {
                        let prefix = &cell_path[..cell_path.len() - 1];
                        if let Some(tbl) =
                            resolve_table(doc, *section, *paragraph, prefix, last.table_idx)
                        {
                            let cur_row_span = tbl
                                .cell(last.row, last.col)
                                .map(|c| usize::from(c.row_span.max(1)))
                                .unwrap_or(1);
                            let next_row = last.row + cur_row_span;
                            if next_row < tbl.rows.len() {
                                let (ar, ac) = resolve_cell_owner_anchor(tbl, next_row, last.col);
                                let mut next_cp = cell_path.clone();
                                if let Some(slot) = next_cp.last_mut() {
                                    slot.row = ar;
                                    slot.col = ac;
                                }
                                let np = NodePath::TableCell {
                                    section: *section,
                                    paragraph: *paragraph,
                                    cell_path: next_cp,
                                    cell_para: 0,
                                };
                                if let Some(tp) = resolve_paragraph(doc, &np) {
                                    let tmap = TextCoordinateMap::build(&editable_text(tp));
                                    return EditorPosition {
                                        path: np,
                                        byte_offset: tmap.grapheme_to_utf8(target_g),
                                        affinity: CaretAffinity::Leading,
                                        preferred_x_pt: Some(sticky_x),
                                    };
                                }
                            } else if cell_path.len() == 1
                                && let Some(sec) = doc.sections.get(*section)
                                && *paragraph + 1 < sec.paragraphs.len()
                            {
                                // Leave last row downward into following body paragraph
                                let np = NodePath::body(*section, paragraph + 1);
                                if let Some(tp) = resolve_paragraph(doc, &np) {
                                    let tmap = TextCoordinateMap::build(&editable_text(tp));
                                    return EditorPosition {
                                        path: np,
                                        byte_offset: tmap.grapheme_to_utf8(target_g),
                                        affinity: CaretAffinity::Leading,
                                        preferred_x_pt: Some(sticky_x),
                                    };
                                }
                            }
                        }
                    }
                }
            }
            EditorPosition {
                preferred_x_pt: Some(sticky_x),
                ..pos.clone()
            }
        }
        _ => EditorPosition {
            preferred_x_pt: Some(sticky_x),
            ..pos.clone()
        },
    }
}

/// Resolve the top-left owning anchor `(anchor_row, anchor_col)` of logical grid slot `(row, col)`
/// inside `table`, properly handling merged `row_span`/`col_span` cells.
pub fn resolve_cell_owner_anchor(table: &Table, row: usize, col: usize) -> (usize, usize) {
    for (r_idx, r) in table.rows.iter().enumerate() {
        for cell in &r.cells {
            let cr = usize::from(cell.row).min(r_idx);
            let cc = usize::from(cell.col);
            let rs = usize::from(cell.row_span.max(1));
            let cs = usize::from(cell.col_span.max(1));
            if row >= cr && row < cr + rs && col >= cc && col < cc + cs {
                return (cr, cc);
            }
        }
    }
    (
        row.min(table.rows.len().saturating_sub(1)),
        col.min(usize::from(table.col_count.max(1)) - 1),
    )
}

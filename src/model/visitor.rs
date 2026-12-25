//! Immutable & Mutable AST Document Visitor and Canonical Structural Fingerprinting (Wave 13).
//!
//! Provides:
//! - [`VisitControl`] (`Continue`, `SkipChildren`, `Stop`)
//! - [`DocumentVisitor`] & [`DocumentVisitorMut`] traits with complete traversal of:
//!   `Document`, `Section`, `HeaderFooter`, `MasterPage`, `Paragraph`, `Run`,
//!   `InlineControl`, `Table` (arbitrarily nested), `TableCell`, `TextBoxObject`,
//!   `ShapeObject`, `FootnoteObject` (footnotes & endnotes), `EquationObject`,
//!   `ChartObject`, `PictureObject`, `EmfObject`, `FieldControl`, hyperlinks,
//!   and lossless extensions (`DocumentLossless`, `RichTable`, `RichShapeObject`,
//!   `ContainerShape`, `RichInlineControl`, `HyperlinkControl`, `HiddenComment`, `MemoEntry`).
//! - Built-in visitors:
//!   - [`DocumentFingerprint`] (canonical SHA-256 + FNV-1a structural hash ignoring non-semantic ID ordering)
//!   - [`TextCollector`]
//!   - [`FontUsageCollector`]
//!   - [`BinDataRefCollector`]
//!   - [`LinkCollector`]
//!   - [`HeadingOutlineCollector`]
//!   - [`StyleRemapper`]

use crate::model::controls::{
    BookmarkControl, HiddenComment, HyperlinkControl, MemoEntry, RichFieldControl, RichFieldKind,
    RichInlineControl,
};
use crate::model::docinfo::{
    Alignment, BorderEdge, BorderFill, BorderLineKind, CharShape, DocInfo, HeadingKind,
    LineSpacingKind, ParaShape, ScriptGroup, UnderlineKind,
};
use crate::model::fills::FillBrush;
use crate::model::paragraph::{
    ChartKind, ChartObject, EmfObject, EquationObject, FieldControl, FieldKind, FootnoteObject,
    InlineControl, Paragraph, PictureObject, Run, ShapeKind, ShapeObject, TextBoxObject,
};
use crate::model::preservation::sha256_digest;
use crate::model::section::{
    ApplyPageTarget, HeaderFooter, MasterPage, RichHeaderFooter, RichMasterPage, Section,
    WatermarkSpec,
};
use crate::model::shapes::{
    ContainerShape, DrawingGeometry, OleObject, RichChartObject, RichEquationObject,
    RichPictureObject, RichShapeObject, VideoObject,
};
use crate::model::table::{
    RichTable, RichTableCell, Table, TableCell, TextWrapMode, VerticalAlign,
};
use crate::model::{Document, DocumentLossless};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Flow control returned by every visitor hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VisitControl {
    /// Continue descending into child nodes and subsequent siblings.
    #[default]
    Continue,
    /// Skip descending into the current node's children, but continue with siblings.
    SkipChildren,
    /// Immediately halt the entire traversal.
    Stop,
}

/// Immutable AST visitor covering the entire `Document` and `DocumentLossless` tree.
#[allow(unused_variables)]
pub trait DocumentVisitor {
    fn visit_document(&mut self, doc: &Document) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_document(&mut self, doc: &Document) {}

    fn visit_section(&mut self, section: &Section) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_section(&mut self, section: &Section) {}

    fn visit_header_footer(&mut self, hf: &HeaderFooter) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_header_footer(&mut self, hf: &HeaderFooter) {}

    fn visit_master_page(&mut self, mp: &MasterPage) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_master_page(&mut self, mp: &MasterPage) {}

    fn visit_paragraph(&mut self, para: &Paragraph) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_paragraph(&mut self, para: &Paragraph) {}

    fn visit_run(&mut self, run: &Run) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_run(&mut self, run: &Run) {}

    fn visit_inline_control(&mut self, ctrl: &InlineControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_table(&mut self, table: &Table) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_table(&mut self, table: &Table) {}

    fn visit_table_cell(&mut self, cell: &TableCell) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_table_cell(&mut self, cell: &TableCell) {}

    fn visit_text_box(&mut self, tb: &TextBoxObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_text_box(&mut self, tb: &TextBoxObject) {}

    fn visit_shape(&mut self, shape: &ShapeObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_shape(&mut self, shape: &ShapeObject) {}

    fn visit_footnote(&mut self, note: &FootnoteObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_footnote(&mut self, note: &FootnoteObject) {}

    fn visit_equation(&mut self, eq: &EquationObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_chart(&mut self, chart: &ChartObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_picture(&mut self, pic: &PictureObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_emf(&mut self, emf: &EmfObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_field(&mut self, field: &FieldControl) -> VisitControl {
        VisitControl::Continue
    }

    /// Invoked whenever a hyperlink is encountered (either a `FieldKind::Hyperlink` field or a `HyperlinkControl`).
    fn visit_hyperlink(&mut self, url: &str, text: &str) -> VisitControl {
        VisitControl::Continue
    }

    // ── Lossless / Rich Extension Hooks ─────────────────────────────────

    fn visit_rich_header_footer(&mut self, hf: &RichHeaderFooter) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_header_footer(&mut self, hf: &RichHeaderFooter) {}

    fn visit_rich_master_page(&mut self, mp: &RichMasterPage) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_master_page(&mut self, mp: &RichMasterPage) {}

    fn visit_rich_control(&mut self, ctrl: &RichInlineControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_table(&mut self, table: &RichTable) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_table(&mut self, table: &RichTable) {}

    fn visit_rich_table_cell(&mut self, cell: &RichTableCell) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_table_cell(&mut self, cell: &RichTableCell) {}

    fn visit_rich_shape(&mut self, shape: &RichShapeObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_shape(&mut self, shape: &RichShapeObject) {}

    fn visit_container(&mut self, container: &ContainerShape) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_container(&mut self, container: &ContainerShape) {}

    fn visit_rich_picture(&mut self, pic: &RichPictureObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_equation(&mut self, eq: &RichEquationObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_chart(&mut self, chart: &RichChartObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_ole(&mut self, ole: &OleObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_video(&mut self, video: &VideoObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_field(&mut self, field: &RichFieldControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_hyperlink_control(&mut self, link: &HyperlinkControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_bookmark_control(&mut self, bookmark: &BookmarkControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_hidden_comment(&mut self, comment: &HiddenComment) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_hidden_comment(&mut self, comment: &HiddenComment) {}

    fn visit_memo(&mut self, memo: &MemoEntry) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_memo(&mut self, memo: &MemoEntry) {}
}

/// Mutable AST visitor covering the entire `Document` and `DocumentLossless` tree.
#[allow(unused_variables)]
pub trait DocumentVisitorMut {
    fn visit_document_mut(&mut self, doc: &mut Document) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_document_mut(&mut self, doc: &mut Document) {}

    fn visit_section_mut(&mut self, section: &mut Section) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_section_mut(&mut self, section: &mut Section) {}

    fn visit_header_footer_mut(&mut self, hf: &mut HeaderFooter) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_header_footer_mut(&mut self, hf: &mut HeaderFooter) {}

    fn visit_master_page_mut(&mut self, mp: &mut MasterPage) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_master_page_mut(&mut self, mp: &mut MasterPage) {}

    fn visit_paragraph_mut(&mut self, para: &mut Paragraph) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_paragraph_mut(&mut self, para: &mut Paragraph) {}

    fn visit_run_mut(&mut self, run: &mut Run) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_run_mut(&mut self, run: &mut Run) {}

    fn visit_inline_control_mut(&mut self, ctrl: &mut InlineControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_table_mut(&mut self, table: &mut Table) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_table_mut(&mut self, table: &mut Table) {}

    fn visit_table_cell_mut(&mut self, cell: &mut TableCell) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_table_cell_mut(&mut self, cell: &mut TableCell) {}

    fn visit_text_box_mut(&mut self, tb: &mut TextBoxObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_text_box_mut(&mut self, tb: &mut TextBoxObject) {}

    fn visit_shape_mut(&mut self, shape: &mut ShapeObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_shape_mut(&mut self, shape: &mut ShapeObject) {}

    fn visit_footnote_mut(&mut self, note: &mut FootnoteObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_footnote_mut(&mut self, note: &mut FootnoteObject) {}

    fn visit_equation_mut(&mut self, eq: &mut EquationObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_chart_mut(&mut self, chart: &mut ChartObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_picture_mut(&mut self, pic: &mut PictureObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_emf_mut(&mut self, emf: &mut EmfObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_field_mut(&mut self, field: &mut FieldControl) -> VisitControl {
        VisitControl::Continue
    }

    // ── Lossless / Rich Extension Hooks ─────────────────────────────────

    fn visit_rich_header_footer_mut(&mut self, hf: &mut RichHeaderFooter) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_header_footer_mut(&mut self, hf: &mut RichHeaderFooter) {}

    fn visit_rich_master_page_mut(&mut self, mp: &mut RichMasterPage) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_master_page_mut(&mut self, mp: &mut RichMasterPage) {}

    fn visit_rich_control_mut(&mut self, ctrl: &mut RichInlineControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_table_mut(&mut self, table: &mut RichTable) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_table_mut(&mut self, table: &mut RichTable) {}

    fn visit_rich_table_cell_mut(&mut self, cell: &mut RichTableCell) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_table_cell_mut(&mut self, cell: &mut RichTableCell) {}

    fn visit_rich_shape_mut(&mut self, shape: &mut RichShapeObject) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_rich_shape_mut(&mut self, shape: &mut RichShapeObject) {}

    fn visit_container_mut(&mut self, container: &mut ContainerShape) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_container_mut(&mut self, container: &mut ContainerShape) {}

    fn visit_rich_picture_mut(&mut self, pic: &mut RichPictureObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_equation_mut(&mut self, eq: &mut RichEquationObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_chart_mut(&mut self, chart: &mut RichChartObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_ole_mut(&mut self, ole: &mut OleObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_video_mut(&mut self, video: &mut VideoObject) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_rich_field_mut(&mut self, field: &mut RichFieldControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_hyperlink_control_mut(&mut self, link: &mut HyperlinkControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_bookmark_control_mut(&mut self, bookmark: &mut BookmarkControl) -> VisitControl {
        VisitControl::Continue
    }

    fn visit_hidden_comment_mut(&mut self, comment: &mut HiddenComment) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_hidden_comment_mut(&mut self, comment: &mut HiddenComment) {}

    fn visit_memo_mut(&mut self, memo: &mut MemoEntry) -> VisitControl {
        VisitControl::Continue
    }
    fn leave_memo_mut(&mut self, memo: &mut MemoEntry) {}
}

// ── Immutable Traversal Drivers ─────────────────────────────────────────────

pub fn walk_document<V: DocumentVisitor + ?Sized>(doc: &Document, visitor: &mut V) -> VisitControl {
    match visitor.visit_document(doc) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_document(doc);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for section in &doc.sections {
        if walk_section(section, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_document(doc);
    VisitControl::Continue
}

pub fn walk_document_lossless<V: DocumentVisitor + ?Sized>(
    lossless: &DocumentLossless,
    visitor: &mut V,
) -> VisitControl {
    if walk_document(&lossless.document, visitor) == VisitControl::Stop {
        return VisitControl::Stop;
    }

    for sec_def in lossless.section_defs.values() {
        for hf in &sec_def.headers {
            if walk_rich_header_footer(hf, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
        for hf in &sec_def.footers {
            if walk_rich_header_footer(hf, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
        for mp in &sec_def.master_pages {
            if walk_rich_master_page(mp, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    for para_ext in lossless.paragraph_exts.values() {
        for fr in &para_ext.field_ranges {
            if walk_rich_field(&fr.field, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
        for rc in &para_ext.rich_controls {
            if walk_rich_control(rc, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    for rich_table in lossless.rich_tables.values() {
        if walk_rich_table(rich_table, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    VisitControl::Continue
}

pub fn walk_section<V: DocumentVisitor + ?Sized>(
    section: &Section,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_section(section) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_section(section);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for hf in &section.headers {
        if walk_header_footer(hf, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for hf in &section.footers {
        if walk_header_footer(hf, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for mp in &section.master_pages {
        if walk_master_page(mp, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for para in &section.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_section(section);
    VisitControl::Continue
}

pub fn walk_header_footer<V: DocumentVisitor + ?Sized>(
    hf: &HeaderFooter,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_header_footer(hf) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_header_footer(hf);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &hf.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_header_footer(hf);
    VisitControl::Continue
}

pub fn walk_master_page<V: DocumentVisitor + ?Sized>(
    mp: &MasterPage,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_master_page(mp) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_master_page(mp);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mp.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_master_page(mp);
    VisitControl::Continue
}

pub fn walk_paragraph<V: DocumentVisitor + ?Sized>(
    para: &Paragraph,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_paragraph(para) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_paragraph(para);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for run in &para.runs {
        if walk_run(run, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_paragraph(para);
    VisitControl::Continue
}

pub fn walk_run<V: DocumentVisitor + ?Sized>(run: &Run, visitor: &mut V) -> VisitControl {
    match visitor.visit_run(run) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_run(run);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    if let Some(ctrl) = &run.control
        && walk_inline_control(ctrl, visitor) == VisitControl::Stop
    {
        return VisitControl::Stop;
    }

    visitor.leave_run(run);
    VisitControl::Continue
}

pub fn walk_inline_control<V: DocumentVisitor + ?Sized>(
    ctrl: &InlineControl,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_inline_control(ctrl) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => return VisitControl::Continue,
        VisitControl::Continue => {}
    }

    match ctrl {
        InlineControl::Table(table) => walk_table(table, visitor),
        InlineControl::Equation(eq) => {
            if visitor.visit_equation(eq) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Picture(pic) => {
            if visitor.visit_picture(pic) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Shape(shape) => walk_shape(shape, visitor),
        InlineControl::TextBox(tb) => walk_text_box(tb, visitor),
        InlineControl::Field(field) => {
            match visitor.visit_field(field) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => return VisitControl::Continue,
                VisitControl::Continue => {}
            }
            if field.kind == FieldKind::Hyperlink {
                let url = extract_hyperlink_url(&field.command, &field.instruction);
                if visitor.visit_hyperlink(url, &field.text) == VisitControl::Stop {
                    return VisitControl::Stop;
                }
            }
            VisitControl::Continue
        }
        InlineControl::Footnote(note) => walk_footnote(note, visitor),
        InlineControl::Chart(chart) => {
            if visitor.visit_chart(chart) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Emf(emf) => {
            if visitor.visit_emf(emf) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Tab
        | InlineControl::LineBreak
        | InlineControl::PageBreak
        | InlineControl::ColumnBreak => VisitControl::Continue,
    }
}

pub fn walk_table<V: DocumentVisitor + ?Sized>(table: &Table, visitor: &mut V) -> VisitControl {
    match visitor.visit_table(table) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_table(table);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for row in &table.rows {
        for cell in &row.cells {
            if walk_table_cell(cell, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    visitor.leave_table(table);
    VisitControl::Continue
}

pub fn walk_table_cell<V: DocumentVisitor + ?Sized>(
    cell: &TableCell,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_table_cell(cell) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_table_cell(cell);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &cell.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_table_cell(cell);
    VisitControl::Continue
}

pub fn walk_text_box<V: DocumentVisitor + ?Sized>(
    tb: &TextBoxObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_text_box(tb) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_text_box(tb);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &tb.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_text_box(tb);
    VisitControl::Continue
}

pub fn walk_shape<V: DocumentVisitor + ?Sized>(
    shape: &ShapeObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_shape(shape) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_shape(shape);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &shape.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_shape(shape);
    VisitControl::Continue
}

pub fn walk_footnote<V: DocumentVisitor + ?Sized>(
    note: &FootnoteObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_footnote(note) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_footnote(note);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &note.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_footnote(note);
    VisitControl::Continue
}

pub fn walk_rich_header_footer<V: DocumentVisitor + ?Sized>(
    hf: &RichHeaderFooter,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_header_footer(hf) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_header_footer(hf);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }
    for para in &hf.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    visitor.leave_rich_header_footer(hf);
    VisitControl::Continue
}

pub fn walk_rich_master_page<V: DocumentVisitor + ?Sized>(
    mp: &RichMasterPage,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_master_page(mp) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_master_page(mp);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }
    for para in &mp.paragraphs {
        if walk_paragraph(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    visitor.leave_rich_master_page(mp);
    VisitControl::Continue
}

pub fn walk_rich_control<V: DocumentVisitor + ?Sized>(
    ctrl: &RichInlineControl,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_control(ctrl) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => return VisitControl::Continue,
        VisitControl::Continue => {}
    }
    match ctrl {
        RichInlineControl::Table(t) => walk_rich_table(t, visitor),
        RichInlineControl::Shape(s) => walk_rich_shape(s, visitor),
        RichInlineControl::Field(f) => walk_rich_field(f, visitor),
        RichInlineControl::HeaderFooter(hf) => walk_rich_header_footer(hf, visitor),
        RichInlineControl::HiddenComment(c) => {
            match visitor.visit_hidden_comment(c) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => {
                    visitor.leave_hidden_comment(c);
                    return VisitControl::Continue;
                }
                VisitControl::Continue => {}
            }
            for p in &c.paragraphs {
                if walk_paragraph(p, visitor) == VisitControl::Stop {
                    return VisitControl::Stop;
                }
            }
            visitor.leave_hidden_comment(c);
            VisitControl::Continue
        }
        RichInlineControl::Memo(m) => {
            match visitor.visit_memo(m) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => {
                    visitor.leave_memo(m);
                    return VisitControl::Continue;
                }
                VisitControl::Continue => {}
            }
            for p in &m.paragraphs {
                if walk_paragraph(p, visitor) == VisitControl::Stop {
                    return VisitControl::Stop;
                }
            }
            visitor.leave_memo(m);
            VisitControl::Continue
        }
        RichInlineControl::Bookmark(b) => {
            if visitor.visit_bookmark_control(b) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        RichInlineControl::Hyperlink(h) => {
            match visitor.visit_hyperlink_control(h) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => return VisitControl::Continue,
                VisitControl::Continue => {}
            }
            if visitor.visit_hyperlink(&h.url, &h.text) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        _ => VisitControl::Continue,
    }
}

pub fn walk_rich_field<V: DocumentVisitor + ?Sized>(
    field: &RichFieldControl,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_field(field) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => return VisitControl::Continue,
        VisitControl::Continue => {}
    }
    if field.kind == RichFieldKind::Hyperlink {
        let url = extract_hyperlink_url(&field.command, &field.instruction);
        if visitor.visit_hyperlink(url, &field.text) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for p in &field.memo_paragraphs {
        if walk_paragraph(p, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    VisitControl::Continue
}

pub fn walk_rich_table<V: DocumentVisitor + ?Sized>(
    table: &RichTable,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_table(table) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_table(table);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    if let Some(cap) = &table.caption {
        for p in &cap.paragraphs {
            if walk_paragraph(p, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }
    for row in &table.rows {
        for cell in row {
            match visitor.visit_rich_table_cell(cell) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => {
                    visitor.leave_rich_table_cell(cell);
                    continue;
                }
                VisitControl::Continue => {}
            }
            if walk_table_cell(&cell.cell, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
            visitor.leave_rich_table_cell(cell);
        }
    }

    visitor.leave_rich_table(table);
    VisitControl::Continue
}

pub fn walk_rich_shape<V: DocumentVisitor + ?Sized>(
    shape: &RichShapeObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_shape(shape) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_shape(shape);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    if let Some(cap) = &shape.common.caption {
        for p in &cap.paragraphs {
            if walk_paragraph(p, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }
    if let Some(tb) = &shape.component.text_box {
        for p in &tb.paragraphs {
            if walk_paragraph(p, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    let geom_ctrl = match &shape.geometry {
        DrawingGeometry::Container(container) => match visitor.visit_container(container) {
            VisitControl::Stop => VisitControl::Stop,
            VisitControl::SkipChildren => {
                visitor.leave_container(container);
                VisitControl::Continue
            }
            VisitControl::Continue => {
                for child in &container.children {
                    if walk_rich_shape(child, visitor) == VisitControl::Stop {
                        return VisitControl::Stop;
                    }
                }
                visitor.leave_container(container);
                VisitControl::Continue
            }
        },
        DrawingGeometry::Picture(pic) => visitor.visit_rich_picture(pic),
        DrawingGeometry::Equation(eq) => visitor.visit_rich_equation(eq),
        DrawingGeometry::Chart(ch) => visitor.visit_rich_chart(ch),
        DrawingGeometry::Ole(ole) => visitor.visit_ole(ole),
        DrawingGeometry::Video(vid) => visitor.visit_video(vid),
        _ => VisitControl::Continue,
    };
    if geom_ctrl == VisitControl::Stop {
        return VisitControl::Stop;
    }

    visitor.leave_rich_shape(shape);
    VisitControl::Continue
}

// ── Mutable Traversal Drivers ───────────────────────────────────────────────

pub fn walk_document_mut<V: DocumentVisitorMut + ?Sized>(
    doc: &mut Document,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_document_mut(doc) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_document_mut(doc);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for section in &mut doc.sections {
        if walk_section_mut(section, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_document_mut(doc);
    VisitControl::Continue
}

pub fn walk_document_lossless_mut<V: DocumentVisitorMut + ?Sized>(
    lossless: &mut DocumentLossless,
    visitor: &mut V,
) -> VisitControl {
    if walk_document_mut(&mut lossless.document, visitor) == VisitControl::Stop {
        return VisitControl::Stop;
    }

    for sec_def in lossless.section_defs.values_mut() {
        for hf in &mut sec_def.headers {
            if walk_rich_header_footer_mut(hf, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
        for hf in &mut sec_def.footers {
            if walk_rich_header_footer_mut(hf, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
        for mp in &mut sec_def.master_pages {
            if walk_rich_master_page_mut(mp, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    for para_ext in lossless.paragraph_exts.values_mut() {
        for fr in &mut para_ext.field_ranges {
            if walk_rich_field_mut(&mut fr.field, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
        for rc in &mut para_ext.rich_controls {
            if walk_rich_control_mut(rc, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    for rich_table in lossless.rich_tables.values_mut() {
        if walk_rich_table_mut(rich_table, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    VisitControl::Continue
}

pub fn walk_section_mut<V: DocumentVisitorMut + ?Sized>(
    section: &mut Section,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_section_mut(section) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_section_mut(section);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for hf in &mut section.headers {
        if walk_header_footer_mut(hf, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for hf in &mut section.footers {
        if walk_header_footer_mut(hf, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for mp in &mut section.master_pages {
        if walk_master_page_mut(mp, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    for para in &mut section.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_section_mut(section);
    VisitControl::Continue
}

pub fn walk_header_footer_mut<V: DocumentVisitorMut + ?Sized>(
    hf: &mut HeaderFooter,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_header_footer_mut(hf) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_header_footer_mut(hf);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mut hf.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_header_footer_mut(hf);
    VisitControl::Continue
}

pub fn walk_master_page_mut<V: DocumentVisitorMut + ?Sized>(
    mp: &mut MasterPage,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_master_page_mut(mp) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_master_page_mut(mp);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mut mp.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_master_page_mut(mp);
    VisitControl::Continue
}

pub fn walk_paragraph_mut<V: DocumentVisitorMut + ?Sized>(
    para: &mut Paragraph,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_paragraph_mut(para) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_paragraph_mut(para);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for run in &mut para.runs {
        if walk_run_mut(run, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_paragraph_mut(para);
    VisitControl::Continue
}

pub fn walk_run_mut<V: DocumentVisitorMut + ?Sized>(
    run: &mut Run,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_run_mut(run) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_run_mut(run);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    if let Some(ctrl) = &mut run.control
        && walk_inline_control_mut(ctrl, visitor) == VisitControl::Stop
    {
        return VisitControl::Stop;
    }

    visitor.leave_run_mut(run);
    VisitControl::Continue
}

pub fn walk_inline_control_mut<V: DocumentVisitorMut + ?Sized>(
    ctrl: &mut InlineControl,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_inline_control_mut(ctrl) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => return VisitControl::Continue,
        VisitControl::Continue => {}
    }

    match ctrl {
        InlineControl::Table(table) => walk_table_mut(table, visitor),
        InlineControl::Equation(eq) => {
            if visitor.visit_equation_mut(eq) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Picture(pic) => {
            if visitor.visit_picture_mut(pic) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Shape(shape) => walk_shape_mut(shape, visitor),
        InlineControl::TextBox(tb) => walk_text_box_mut(tb, visitor),
        InlineControl::Field(field) => {
            if visitor.visit_field_mut(field) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Footnote(note) => walk_footnote_mut(note, visitor),
        InlineControl::Chart(chart) => {
            if visitor.visit_chart_mut(chart) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Emf(emf) => {
            if visitor.visit_emf_mut(emf) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        InlineControl::Tab
        | InlineControl::LineBreak
        | InlineControl::PageBreak
        | InlineControl::ColumnBreak => VisitControl::Continue,
    }
}

pub fn walk_table_mut<V: DocumentVisitorMut + ?Sized>(
    table: &mut Table,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_table_mut(table) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_table_mut(table);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for row in &mut table.rows {
        for cell in &mut row.cells {
            if walk_table_cell_mut(cell, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    visitor.leave_table_mut(table);
    VisitControl::Continue
}

pub fn walk_table_cell_mut<V: DocumentVisitorMut + ?Sized>(
    cell: &mut TableCell,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_table_cell_mut(cell) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_table_cell_mut(cell);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mut cell.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_table_cell_mut(cell);
    VisitControl::Continue
}

pub fn walk_text_box_mut<V: DocumentVisitorMut + ?Sized>(
    tb: &mut TextBoxObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_text_box_mut(tb) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_text_box_mut(tb);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mut tb.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_text_box_mut(tb);
    VisitControl::Continue
}

pub fn walk_shape_mut<V: DocumentVisitorMut + ?Sized>(
    shape: &mut ShapeObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_shape_mut(shape) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_shape_mut(shape);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mut shape.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_shape_mut(shape);
    VisitControl::Continue
}

pub fn walk_footnote_mut<V: DocumentVisitorMut + ?Sized>(
    note: &mut FootnoteObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_footnote_mut(note) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_footnote_mut(note);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    for para in &mut note.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }

    visitor.leave_footnote_mut(note);
    VisitControl::Continue
}

pub fn walk_rich_header_footer_mut<V: DocumentVisitorMut + ?Sized>(
    hf: &mut RichHeaderFooter,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_header_footer_mut(hf) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_header_footer_mut(hf);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }
    for para in &mut hf.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    visitor.leave_rich_header_footer_mut(hf);
    VisitControl::Continue
}

pub fn walk_rich_master_page_mut<V: DocumentVisitorMut + ?Sized>(
    mp: &mut RichMasterPage,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_master_page_mut(mp) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_master_page_mut(mp);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }
    for para in &mut mp.paragraphs {
        if walk_paragraph_mut(para, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    visitor.leave_rich_master_page_mut(mp);
    VisitControl::Continue
}

pub fn walk_rich_control_mut<V: DocumentVisitorMut + ?Sized>(
    ctrl: &mut RichInlineControl,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_control_mut(ctrl) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => return VisitControl::Continue,
        VisitControl::Continue => {}
    }
    match ctrl {
        RichInlineControl::Table(t) => walk_rich_table_mut(t, visitor),
        RichInlineControl::Shape(s) => walk_rich_shape_mut(s, visitor),
        RichInlineControl::Field(f) => walk_rich_field_mut(f, visitor),
        RichInlineControl::HeaderFooter(hf) => walk_rich_header_footer_mut(hf, visitor),
        RichInlineControl::HiddenComment(c) => {
            match visitor.visit_hidden_comment_mut(c) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => {
                    visitor.leave_hidden_comment_mut(c);
                    return VisitControl::Continue;
                }
                VisitControl::Continue => {}
            }
            for p in &mut c.paragraphs {
                if walk_paragraph_mut(p, visitor) == VisitControl::Stop {
                    return VisitControl::Stop;
                }
            }
            visitor.leave_hidden_comment_mut(c);
            VisitControl::Continue
        }
        RichInlineControl::Memo(m) => {
            match visitor.visit_memo_mut(m) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => {
                    visitor.leave_memo_mut(m);
                    return VisitControl::Continue;
                }
                VisitControl::Continue => {}
            }
            for p in &mut m.paragraphs {
                if walk_paragraph_mut(p, visitor) == VisitControl::Stop {
                    return VisitControl::Stop;
                }
            }
            visitor.leave_memo_mut(m);
            VisitControl::Continue
        }
        RichInlineControl::Bookmark(b) => {
            if visitor.visit_bookmark_control_mut(b) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        RichInlineControl::Hyperlink(h) => {
            if visitor.visit_hyperlink_control_mut(h) == VisitControl::Stop {
                VisitControl::Stop
            } else {
                VisitControl::Continue
            }
        }
        _ => VisitControl::Continue,
    }
}

pub fn walk_rich_field_mut<V: DocumentVisitorMut + ?Sized>(
    field: &mut RichFieldControl,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_field_mut(field) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => return VisitControl::Continue,
        VisitControl::Continue => {}
    }
    for p in &mut field.memo_paragraphs {
        if walk_paragraph_mut(p, visitor) == VisitControl::Stop {
            return VisitControl::Stop;
        }
    }
    VisitControl::Continue
}

pub fn walk_rich_table_mut<V: DocumentVisitorMut + ?Sized>(
    table: &mut RichTable,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_table_mut(table) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_table_mut(table);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    if let Some(cap) = &mut table.caption {
        for p in &mut cap.paragraphs {
            if walk_paragraph_mut(p, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }
    for row in &mut table.rows {
        for cell in row {
            match visitor.visit_rich_table_cell_mut(cell) {
                VisitControl::Stop => return VisitControl::Stop,
                VisitControl::SkipChildren => {
                    visitor.leave_rich_table_cell_mut(cell);
                    continue;
                }
                VisitControl::Continue => {}
            }
            if walk_table_cell_mut(&mut cell.cell, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
            visitor.leave_rich_table_cell_mut(cell);
        }
    }

    visitor.leave_rich_table_mut(table);
    VisitControl::Continue
}

pub fn walk_rich_shape_mut<V: DocumentVisitorMut + ?Sized>(
    shape: &mut RichShapeObject,
    visitor: &mut V,
) -> VisitControl {
    match visitor.visit_rich_shape_mut(shape) {
        VisitControl::Stop => return VisitControl::Stop,
        VisitControl::SkipChildren => {
            visitor.leave_rich_shape_mut(shape);
            return VisitControl::Continue;
        }
        VisitControl::Continue => {}
    }

    if let Some(cap) = &mut shape.common.caption {
        for p in &mut cap.paragraphs {
            if walk_paragraph_mut(p, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }
    if let Some(tb) = &mut shape.component.text_box {
        for p in &mut tb.paragraphs {
            if walk_paragraph_mut(p, visitor) == VisitControl::Stop {
                return VisitControl::Stop;
            }
        }
    }

    let geom_ctrl = match &mut shape.geometry {
        DrawingGeometry::Container(container) => match visitor.visit_container_mut(container) {
            VisitControl::Stop => VisitControl::Stop,
            VisitControl::SkipChildren => {
                visitor.leave_container_mut(container);
                VisitControl::Continue
            }
            VisitControl::Continue => {
                for child in &mut container.children {
                    if walk_rich_shape_mut(child, visitor) == VisitControl::Stop {
                        return VisitControl::Stop;
                    }
                }
                visitor.leave_container_mut(container);
                VisitControl::Continue
            }
        },
        DrawingGeometry::Picture(pic) => visitor.visit_rich_picture_mut(pic),
        DrawingGeometry::Equation(eq) => visitor.visit_rich_equation_mut(eq),
        DrawingGeometry::Chart(ch) => visitor.visit_rich_chart_mut(ch),
        DrawingGeometry::Ole(ole) => visitor.visit_ole_mut(ole),
        DrawingGeometry::Video(vid) => visitor.visit_video_mut(vid),
        _ => VisitControl::Continue,
    };
    if geom_ctrl == VisitControl::Stop {
        return VisitControl::Stop;
    }

    visitor.leave_rich_shape_mut(shape);
    VisitControl::Continue
}

// ── 1. DocumentFingerprint (Canonical SHA-256 + FNV-1a Structural Hash) ─────

/// Deterministic canonical structural digest of a [`Document`].
///
/// Resolves all style/shape/border/font/bin-data references to their semantic
/// visual values so non-semantic ID renumbering, table reordering, or unused
/// `DocInfo` entries do not change the fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FingerprintDigest {
    pub sha256: [u8; 32],
    pub fnv1a_64: u64,
    pub canonical_bytes: usize,
}

impl FingerprintDigest {
    pub fn sha256_hex(&self) -> String {
        let mut s = String::with_capacity(64);
        for b in self.sha256 {
            use std::fmt::Write;
            let _ = write!(s, "{b:02x}");
        }
        s
    }
}

/// Built-in visitor computing [`FingerprintDigest`] (SHA-256 + FNV-1a 64-bit).
pub struct DocumentFingerprint<'a> {
    doc_info: &'a DocInfo,
    buf: Vec<u8>,
    fnv: u64,
}

impl<'a> DocumentFingerprint<'a> {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    pub fn new(doc_info: &'a DocInfo) -> Self {
        Self {
            doc_info,
            buf: Vec::with_capacity(1024),
            fnv: Self::FNV_OFFSET,
        }
    }

    /// Convenience helper: walk `doc` and return its canonical [`FingerprintDigest`].
    pub fn compute(doc: &'a Document) -> FingerprintDigest {
        let mut fp = Self::new(&doc.doc_info);
        walk_document(doc, &mut fp);
        fp.finish()
    }

    pub fn finish(&self) -> FingerprintDigest {
        FingerprintDigest {
            sha256: sha256_digest(&self.buf),
            fnv1a_64: self.fnv,
            canonical_bytes: self.buf.len(),
        }
    }

    fn feed_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        for &b in bytes {
            self.fnv ^= u64::from(b);
            self.fnv = self.fnv.wrapping_mul(Self::FNV_PRIME);
        }
    }

    fn feed_u8(&mut self, v: u8) {
        self.feed_bytes(&[v]);
    }

    fn feed_bool(&mut self, v: bool) {
        self.feed_u8(u8::from(v));
    }

    fn feed_u16(&mut self, v: u16) {
        self.feed_bytes(&v.to_le_bytes());
    }

    fn feed_i32(&mut self, v: i32) {
        self.feed_bytes(&v.to_le_bytes());
    }

    fn feed_u32(&mut self, v: u32) {
        self.feed_bytes(&v.to_le_bytes());
    }

    fn feed_f64(&mut self, v: f64) {
        // Canonicalize -0.0 and NaN so hashing is strictly deterministic
        let bits = if v == 0.0 {
            0.0f64.to_bits()
        } else if v.is_nan() {
            0x7ff8_0000_0000_0000u64
        } else {
            v.to_bits()
        };
        self.feed_bytes(&bits.to_le_bytes());
    }

    fn feed_str(&mut self, s: &str) {
        self.feed_u32(s.len() as u32);
        self.feed_bytes(s.as_bytes());
    }

    fn feed_color(&mut self, c: ColorRef) {
        self.feed_bytes(&[c.r, c.g, c.b]);
    }

    fn feed_opt_color(&mut self, c: Option<ColorRef>) {
        match c {
            Some(col) => {
                self.feed_u8(1);
                self.feed_color(col);
            }
            None => self.feed_u8(0),
        }
    }

    fn feed_border_edge(&mut self, e: BorderEdge) {
        let kind_id: u8 = match e.kind {
            BorderLineKind::None => 0,
            BorderLineKind::Solid => 1,
            BorderLineKind::Dash => 2,
            BorderLineKind::Dot => 3,
            BorderLineKind::DashDot => 4,
            BorderLineKind::DashDotDot => 5,
            BorderLineKind::LongDash => 6,
            BorderLineKind::CircleDot => 7,
            BorderLineKind::DoubleSlim => 8,
            BorderLineKind::SlimThick => 9,
            BorderLineKind::ThickSlim => 10,
            BorderLineKind::SlimThickSlim => 11,
        };
        self.feed_u8(kind_id);
        self.feed_i32(e.width.raw());
        self.feed_color(e.color);
    }

    fn feed_border_fill_by_id(&mut self, id: u16) {
        let bf: BorderFill = self.doc_info.border_fill(id);
        self.feed_border_edge(bf.left);
        self.feed_border_edge(bf.right);
        self.feed_border_edge(bf.top);
        self.feed_border_edge(bf.bottom);
        self.feed_opt_color(bf.background_color);
    }

    fn feed_para_shape_semantic(&mut self, ps: &ParaShape) {
        let align_id: u8 = match ps.alignment {
            Alignment::Justify => 0,
            Alignment::Left => 1,
            Alignment::Right => 2,
            Alignment::Center => 3,
            Alignment::Distribute => 4,
            Alignment::DistributeSpace => 5,
        };
        self.feed_u8(align_id);
        self.feed_i32(ps.margin_left.raw());
        self.feed_i32(ps.margin_right.raw());
        self.feed_i32(ps.indent.raw());
        self.feed_i32(ps.space_before.raw());
        self.feed_i32(ps.space_after.raw());
        let lsk: u8 = match ps.line_spacing_kind {
            LineSpacingKind::Percent => 0,
            LineSpacingKind::Fixed => 1,
            LineSpacingKind::BetweenLines => 2,
            LineSpacingKind::AtLeast => 3,
        };
        self.feed_u8(lsk);
        self.feed_i32(ps.line_spacing_value);
        let hk: u8 = match ps.heading_kind {
            HeadingKind::None => 0,
            HeadingKind::Outline => 1,
            HeadingKind::Number => 2,
            HeadingKind::Bullet => 3,
        };
        self.feed_u8(hk);
        self.feed_u8(ps.heading_level);
        self.feed_bool(ps.keep_with_next);
        self.feed_bool(ps.keep_lines_together);
        self.feed_bool(ps.page_break_before);
        self.feed_u8(ps.break_latin_word.to_hwp5());
        self.feed_bool(ps.break_non_latin_word.to_hwp5_bit());
        self.feed_bool(ps.widow_orphan);
        self.feed_bool(ps.auto_space_ea_en);
        self.feed_bool(ps.auto_space_ea_num);
        self.feed_u8(ps.condense);
        self.feed_bool(ps.snap_to_grid);
        self.feed_bool(ps.font_line_height);
        self.feed_bool(ps.single_line);
        self.feed_bool(ps.suppress_line_numbers);
        self.feed_u8(ps.vertical_align.to_hwp5());
        self.feed_border_fill_by_id(ps.border_fill_id);
    }

    fn feed_char_shape_semantic(&mut self, cs: &CharShape) {
        // Hash resolved font names per script bucket rather than numeric font IDs
        for &fid in &cs.font_ids {
            let name = self.doc_info.font_name(fid);
            self.feed_str(name);
        }
        self.feed_i32(cs.base_size.raw());
        self.feed_bool(cs.bold);
        self.feed_bool(cs.italic);
        let ul: u8 = match cs.underline {
            UnderlineKind::None => 0,
            UnderlineKind::Bottom => 1,
            UnderlineKind::Center => 2,
            UnderlineKind::Top => 3,
        };
        self.feed_u8(ul);
        self.feed_bool(cs.strikeout);
        self.feed_bool(cs.outline);
        self.feed_bool(cs.shadow);
        self.feed_bool(cs.emboss);
        self.feed_bool(cs.engrave);
        self.feed_bool(cs.superscript);
        self.feed_bool(cs.subscript);
        self.feed_color(cs.text_color);
        self.feed_opt_color(cs.shade_color);
        self.feed_u16(cs.ratio_percent);
        self.feed_i32(i32::from(cs.spacing_percent));
        self.feed_bytes(&cs.ratios);
        for &sp in &cs.spacings {
            self.feed_u8(sp as u8);
        }
        self.feed_bytes(&cs.rel_sizes);
        for &off in &cs.char_offsets {
            self.feed_u8(off as u8);
        }
        self.feed_u8(cs.underline_shape.to_hwp5());
        self.feed_color(cs.underline_color);
        self.feed_u8(cs.outline_type.to_hwp5());
        self.feed_u8(cs.shadow_type.to_hwp5());
        self.feed_u8(cs.sym_mark.to_hwp5());
        self.feed_bool(cs.use_font_space);
        self.feed_bool(cs.use_kerning);
        match cs.border_fill_id {
            Some(bf_id) => {
                self.feed_u8(1);
                self.feed_border_fill_by_id(bf_id);
            }
            None => self.feed_u8(0),
        }
    }

    fn feed_bin_item_semantic(&mut self, bin_id: u16) {
        if let Some(item) = self.doc_info.bin_data.iter().find(|b| b.id == bin_id) {
            self.feed_u8(1);
            self.feed_str(&item.ext.to_ascii_lowercase());
            let hash = sha256_digest(&item.data);
            self.feed_bytes(&hash);
        } else {
            self.feed_u8(0);
        }
    }
}

impl DocumentVisitor for DocumentFingerprint<'_> {
    fn visit_document(&mut self, doc: &Document) -> VisitControl {
        self.feed_bytes(b"DOC\0");
        self.feed_str(&doc.summary.title);
        self.feed_str(&doc.summary.author);
        self.feed_str(&doc.summary.subject);
        self.feed_u32(doc.sections.len() as u32);
        VisitControl::Continue
    }

    fn visit_section(&mut self, section: &Section) -> VisitControl {
        self.feed_bytes(b"SEC\0");
        self.feed_i32(section.page_def.width.raw());
        self.feed_i32(section.page_def.height.raw());
        self.feed_bool(section.page_def.landscape);
        self.feed_i32(section.page_def.margins.left.raw());
        self.feed_i32(section.page_def.margins.right.raw());
        self.feed_i32(section.page_def.margins.top.raw());
        self.feed_i32(section.page_def.margins.bottom.raw());
        self.feed_u16(section.column_def.count);
        self.feed_i32(section.column_def.gap.raw());
        self.feed_u32(section.paragraphs.len() as u32);
        VisitControl::Continue
    }

    fn leave_section(&mut self, _section: &Section) {
        self.feed_bytes(b"/SEC");
    }

    fn visit_header_footer(&mut self, hf: &HeaderFooter) -> VisitControl {
        self.feed_bytes(if hf.is_footer { b"FTR\0" } else { b"HDR\0" });
        let t: u8 = match hf.target {
            ApplyPageTarget::Both => 0,
            ApplyPageTarget::Even => 1,
            ApplyPageTarget::Odd => 2,
        };
        self.feed_u8(t);
        self.feed_u32(hf.paragraphs.len() as u32);
        VisitControl::Continue
    }

    fn leave_header_footer(&mut self, _hf: &HeaderFooter) {
        self.feed_bytes(b"/HF\0");
    }

    fn visit_master_page(&mut self, mp: &MasterPage) -> VisitControl {
        self.feed_bytes(b"MP\0\0");
        self.feed_bool(mp.overlap);
        self.feed_bool(mp.is_extension);
        self.feed_u32(mp.paragraphs.len() as u32);
        VisitControl::Continue
    }

    fn leave_master_page(&mut self, _mp: &MasterPage) {
        self.feed_bytes(b"/MP\0");
    }

    fn visit_paragraph(&mut self, para: &Paragraph) -> VisitControl {
        self.feed_bytes(b"P\0\0\0");
        // Ignore para.id and para.para_shape_id numeric values — hash semantic ParaShape!
        let ps = self.doc_info.para_shape(para.para_shape_id);
        self.feed_para_shape_semantic(&ps);
        self.feed_bool(para.page_break);
        self.feed_bool(para.column_break);
        self.feed_u32(para.runs.len() as u32);
        VisitControl::Continue
    }

    fn leave_paragraph(&mut self, _para: &Paragraph) {
        self.feed_bytes(b"/P\0\0");
    }

    fn visit_run(&mut self, run: &Run) -> VisitControl {
        self.feed_bytes(b"R\0\0\0");
        let cs = self.doc_info.char_shape(run.char_shape_id);
        self.feed_char_shape_semantic(&cs);
        self.feed_str(&run.text);
        self.feed_bool(run.control.is_some());
        VisitControl::Continue
    }

    fn leave_run(&mut self, _run: &Run) {
        self.feed_bytes(b"/R\0\0");
    }

    fn visit_inline_control(&mut self, ctrl: &InlineControl) -> VisitControl {
        match ctrl {
            InlineControl::Tab => self.feed_bytes(b"TAB\0"),
            InlineControl::LineBreak => self.feed_bytes(b"LBR\0"),
            InlineControl::PageBreak => self.feed_bytes(b"PBR\0"),
            InlineControl::ColumnBreak => self.feed_bytes(b"CBR\0"),
            _ => {}
        }
        VisitControl::Continue
    }

    fn visit_table(&mut self, table: &Table) -> VisitControl {
        self.feed_bytes(b"TBL\0");
        // Ignore table.id — hash structural dimensions & resolved BorderFill
        self.feed_u16(table.row_count);
        self.feed_u16(table.col_count);
        self.feed_i32(table.width.raw());
        self.feed_i32(table.height.raw());
        self.feed_i32(table.cell_spacing.raw());
        self.feed_bool(table.repeat_header);
        self.feed_bool(table.treat_as_char);
        self.feed_border_fill_by_id(table.border_fill_id);
        VisitControl::Continue
    }

    fn leave_table(&mut self, _table: &Table) {
        self.feed_bytes(b"/TBL");
    }

    fn visit_table_cell(&mut self, cell: &TableCell) -> VisitControl {
        self.feed_bytes(b"CELL");
        self.feed_u16(cell.col);
        self.feed_u16(cell.row);
        self.feed_u16(cell.col_span);
        self.feed_u16(cell.row_span);
        self.feed_i32(cell.width.raw());
        self.feed_i32(cell.height.raw());
        self.feed_bool(cell.is_header);
        let va: u8 = match cell.vertical_align {
            VerticalAlign::Top => 0,
            VerticalAlign::Center => 1,
            VerticalAlign::Bottom => 2,
        };
        self.feed_u8(va);
        self.feed_border_fill_by_id(cell.border_fill_id);
        match &cell.formula {
            Some(f) => {
                self.feed_u8(1);
                self.feed_str(f);
            }
            None => self.feed_u8(0),
        }
        self.feed_u32(cell.paragraphs.len() as u32);
        VisitControl::Continue
    }

    fn leave_table_cell(&mut self, _cell: &TableCell) {
        self.feed_bytes(b"/CEL");
    }

    fn visit_text_box(&mut self, tb: &TextBoxObject) -> VisitControl {
        self.feed_bytes(b"TBOX");
        self.feed_i32(tb.width.raw());
        self.feed_i32(tb.height.raw());
        self.feed_border_fill_by_id(tb.border_fill_id);
        self.feed_u32(tb.paragraphs.len() as u32);
        VisitControl::Continue
    }

    fn leave_text_box(&mut self, _tb: &TextBoxObject) {
        self.feed_bytes(b"/TBX");
    }

    fn visit_shape(&mut self, shape: &ShapeObject) -> VisitControl {
        self.feed_bytes(b"SHP\0");
        let k: u8 = match shape.kind {
            ShapeKind::Rectangle => 0,
            ShapeKind::Ellipse => 1,
            ShapeKind::Line => 2,
            ShapeKind::Polygon => 3,
            ShapeKind::Arc => 4,
            ShapeKind::Curve => 5,
        };
        self.feed_u8(k);
        self.feed_i32(shape.width.raw());
        self.feed_i32(shape.height.raw());
        self.feed_color(shape.stroke_color);
        self.feed_i32(shape.stroke_width.raw());
        self.feed_opt_color(shape.fill_color);
        self.feed_u32(shape.points.len() as u32);
        for &(x, y) in &shape.points {
            self.feed_i32(x.raw());
            self.feed_i32(y.raw());
        }
        VisitControl::Continue
    }

    fn leave_shape(&mut self, _shape: &ShapeObject) {
        self.feed_bytes(b"/SHP");
    }

    fn visit_footnote(&mut self, note: &FootnoteObject) -> VisitControl {
        self.feed_bytes(if note.is_endnote {
            b"EN\0\0"
        } else {
            b"FN\0\0"
        });
        self.feed_u16(note.number);
        self.feed_u32(note.paragraphs.len() as u32);
        VisitControl::Continue
    }

    fn leave_footnote(&mut self, _note: &FootnoteObject) {
        self.feed_bytes(b"/FN\0");
    }

    fn visit_equation(&mut self, eq: &EquationObject) -> VisitControl {
        self.feed_bytes(b"EQ\0\0");
        self.feed_str(&eq.script);
        self.feed_i32(eq.base_size.raw());
        self.feed_color(eq.color);
        VisitControl::Continue
    }

    fn visit_chart(&mut self, chart: &ChartObject) -> VisitControl {
        self.feed_bytes(b"CHT\0");
        self.feed_str(&chart.title);
        let ck: u8 = match chart.kind {
            ChartKind::Column => 0,
            ChartKind::Bar => 1,
            ChartKind::Line => 2,
            ChartKind::Pie => 3,
        };
        self.feed_u8(ck);
        self.feed_u32(chart.categories.len() as u32);
        for c in &chart.categories {
            self.feed_str(c);
        }
        self.feed_u32(chart.series.len() as u32);
        for s in &chart.series {
            self.feed_str(&s.name);
            self.feed_u32(s.values.len() as u32);
            for &v in &s.values {
                self.feed_f64(v);
            }
            self.feed_opt_color(s.color);
        }
        VisitControl::Continue
    }

    fn visit_picture(&mut self, pic: &PictureObject) -> VisitControl {
        self.feed_bytes(b"PIC\0");
        self.feed_bin_item_semantic(pic.bin_item_id);
        self.feed_i32(pic.width.raw());
        self.feed_i32(pic.height.raw());
        let wm: u8 = match pic.wrap_mode {
            TextWrapMode::Square => 0,
            TextWrapMode::Tight => 1,
            TextWrapMode::Through => 2,
            TextWrapMode::TopAndBottom => 3,
            TextWrapMode::BehindText => 4,
            TextWrapMode::InFrontOfText => 5,
        };
        self.feed_u8(wm);
        self.feed_str(&pic.alt_text);
        VisitControl::Continue
    }

    fn visit_emf(&mut self, emf: &EmfObject) -> VisitControl {
        self.feed_bytes(b"EMF\0");
        self.feed_bin_item_semantic(emf.bin_item_id);
        self.feed_i32(emf.width.raw());
        self.feed_i32(emf.height.raw());
        VisitControl::Continue
    }

    fn visit_field(&mut self, field: &FieldControl) -> VisitControl {
        self.feed_bytes(b"FLD\0");
        let fk = match &field.kind {
            FieldKind::ClickHere => "CLK",
            FieldKind::Hyperlink => "HLK",
            FieldKind::Bookmark => "BMK",
            FieldKind::Formula => "FMU",
            FieldKind::Date => "DTE",
            FieldKind::PageNum => "PGN",
            FieldKind::Unknown(s) => s.as_str(),
        };
        self.feed_str(fk);
        self.feed_str(&field.name);
        self.feed_str(&field.command);
        self.feed_str(&field.instruction);
        self.feed_str(&field.text);
        VisitControl::Continue
    }
}

// ── 2. TextCollector ────────────────────────────────────────────────────────

/// Built-in visitor extracting plain text from a [`Document`].
#[derive(Debug, Clone)]
pub struct TextCollector {
    pub include_headers_footers: bool,
    pub include_master_pages: bool,
    pub include_footnotes: bool,
    pub include_tables: bool,
    pub include_equations: bool,
    pub paragraph_separator: String,
    paragraphs: Vec<String>,
    current: String,
    depth: usize,
}

impl Default for TextCollector {
    fn default() -> Self {
        Self {
            include_headers_footers: false,
            include_master_pages: false,
            include_footnotes: true,
            include_tables: true,
            include_equations: true,
            paragraph_separator: "\n".to_string(),
            paragraphs: Vec::new(),
            current: String::new(),
            depth: 0,
        }
    }
}

impl TextCollector {
    pub fn collect(doc: &Document) -> String {
        let mut c = Self::default();
        walk_document(doc, &mut c);
        c.into_text()
    }

    pub fn into_text(self) -> String {
        self.paragraphs.join(&self.paragraph_separator)
    }

    pub fn paragraphs(&self) -> &[String] {
        &self.paragraphs
    }
}

impl DocumentVisitor for TextCollector {
    fn visit_header_footer(&mut self, _hf: &HeaderFooter) -> VisitControl {
        if self.include_headers_footers {
            VisitControl::Continue
        } else {
            VisitControl::SkipChildren
        }
    }

    fn visit_master_page(&mut self, _mp: &MasterPage) -> VisitControl {
        if self.include_master_pages {
            VisitControl::Continue
        } else {
            VisitControl::SkipChildren
        }
    }

    fn visit_table(&mut self, _table: &Table) -> VisitControl {
        if self.include_tables {
            VisitControl::Continue
        } else {
            VisitControl::SkipChildren
        }
    }

    fn visit_footnote(&mut self, _note: &FootnoteObject) -> VisitControl {
        if self.include_footnotes {
            VisitControl::Continue
        } else {
            VisitControl::SkipChildren
        }
    }

    fn visit_paragraph(&mut self, _para: &Paragraph) -> VisitControl {
        if self.depth > 0 && !self.current.is_empty() {
            let chunk = std::mem::take(&mut self.current);
            self.paragraphs.push(chunk);
        }
        self.depth += 1;
        VisitControl::Continue
    }

    fn leave_paragraph(&mut self, _para: &Paragraph) {
        self.depth = self.depth.saturating_sub(1);
        if !self.current.is_empty() {
            let chunk = std::mem::take(&mut self.current);
            self.paragraphs.push(chunk);
        }
    }

    fn visit_run(&mut self, run: &Run) -> VisitControl {
        if !run.text.is_empty() {
            self.current.push_str(&run.text);
        }
        VisitControl::Continue
    }

    fn visit_inline_control(&mut self, ctrl: &InlineControl) -> VisitControl {
        match ctrl {
            InlineControl::Tab => self.current.push('\t'),
            InlineControl::LineBreak => self.current.push('\n'),
            _ => {}
        }
        VisitControl::Continue
    }

    fn visit_field(&mut self, field: &FieldControl) -> VisitControl {
        if !field.text.is_empty() {
            self.current.push_str(&field.text);
        } else if !field.instruction.is_empty() {
            self.current.push_str(&field.instruction);
        }
        VisitControl::Continue
    }

    fn visit_equation(&mut self, eq: &EquationObject) -> VisitControl {
        if self.include_equations && !eq.script.is_empty() {
            self.current.push_str(&eq.script);
        }
        VisitControl::Continue
    }
}

// ── 3. FontUsageCollector ───────────────────────────────────────────────────

/// Built-in visitor collecting font IDs, resolved font names, and per-script usage counts.
pub struct FontUsageCollector<'a> {
    doc_info: &'a DocInfo,
    pub used_font_ids: BTreeSet<u16>,
    pub used_font_names: BTreeSet<String>,
    pub char_counts_by_font: BTreeMap<u16, usize>,
    pub char_counts_by_script: BTreeMap<u8, usize>,
}

impl<'a> FontUsageCollector<'a> {
    pub fn new(doc_info: &'a DocInfo) -> Self {
        Self {
            doc_info,
            used_font_ids: BTreeSet::new(),
            used_font_names: BTreeSet::new(),
            char_counts_by_font: BTreeMap::new(),
            char_counts_by_script: BTreeMap::new(),
        }
    }

    pub fn collect(doc: &'a Document) -> Self {
        let mut collector = Self::new(&doc.doc_info);
        walk_document(doc, &mut collector);
        collector
    }

    fn record_font(&mut self, font_id: u16, count: usize) {
        self.used_font_ids.insert(font_id);
        let name = self.doc_info.font_name(font_id);
        self.used_font_names.insert(name.to_string());
        *self.char_counts_by_font.entry(font_id).or_insert(0) += count;
    }
}

impl DocumentVisitor for FontUsageCollector<'_> {
    fn visit_run(&mut self, run: &Run) -> VisitControl {
        let cs = self.doc_info.char_shape(run.char_shape_id);
        if run.text.is_empty() {
            // Even empty/control runs reference their Hangul base font slot.
            self.record_font(cs.font_id_for_script(ScriptGroup::Hangul), 0);
        } else {
            for ch in run.text.chars() {
                let script = ScriptGroup::classify_char(ch);
                let fid = cs.font_id_for_script(script);
                self.record_font(fid, 1);
                *self.char_counts_by_script.entry(script as u8).or_insert(0) += 1;
            }
        }
        VisitControl::Continue
    }
}

// ── 4. BinDataRefCollector ──────────────────────────────────────────────────

/// Source category of a binary asset reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinDataRefKind {
    Picture,
    Emf,
    RichPicture,
    Ole,
    Video,
    VideoPoster,
    Watermark,
    ImageFill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BinDataRef {
    pub bin_item_id: u16,
    pub kind: BinDataRefKind,
}

/// Built-in visitor collecting every referenced `BinData` asset ID across a document.
#[derive(Debug, Clone, Default)]
pub struct BinDataRefCollector {
    pub referenced_ids: BTreeSet<u16>,
    pub references: Vec<BinDataRef>,
}

impl BinDataRefCollector {
    pub fn collect(doc: &Document) -> Self {
        let mut c = Self::default();
        walk_document(doc, &mut c);
        c
    }

    pub fn collect_lossless(lossless: &DocumentLossless) -> Self {
        let mut c = Self::default();
        walk_document_lossless(lossless, &mut c);
        // Also scan section watermarks, rich border fills, and image bullets
        for sec_def in lossless.section_defs.values() {
            if let Some(WatermarkSpec::Image { bin_data_id, .. }) = &sec_def.watermark {
                c.record(*bin_data_id, BinDataRefKind::Watermark);
            }
        }
        for bf in &lossless.doc_info_ext.rich_border_fills {
            match &bf.fill {
                FillBrush::Image(img) => c.record(img.bin_data_id, BinDataRefKind::ImageFill),
                FillBrush::Composite {
                    image: Some(img), ..
                } => c.record(img.bin_data_id, BinDataRefKind::ImageFill),
                _ => {}
            }
        }
        for bullet in &lossless.doc_info_ext.rich_bullets {
            if let Some(img) = &bullet.image_fill {
                c.record(img.bin_data_id, BinDataRefKind::ImageFill);
            }
        }
        c
    }

    fn record(&mut self, bin_item_id: u16, kind: BinDataRefKind) {
        self.referenced_ids.insert(bin_item_id);
        self.references.push(BinDataRef { bin_item_id, kind });
    }

    /// Return `BinDataItem.id`s present in `doc.doc_info.bin_data` that are never referenced.
    pub fn unreferenced_in(&self, doc: &Document) -> Vec<u16> {
        doc.doc_info
            .bin_data
            .iter()
            .filter(|item| !self.referenced_ids.contains(&item.id))
            .map(|item| item.id)
            .collect()
    }
}

impl DocumentVisitor for BinDataRefCollector {
    fn visit_picture(&mut self, pic: &PictureObject) -> VisitControl {
        self.record(pic.bin_item_id, BinDataRefKind::Picture);
        VisitControl::Continue
    }

    fn visit_emf(&mut self, emf: &EmfObject) -> VisitControl {
        self.record(emf.bin_item_id, BinDataRefKind::Emf);
        VisitControl::Continue
    }

    fn visit_rich_picture(&mut self, pic: &RichPictureObject) -> VisitControl {
        self.record(pic.bin_data_id, BinDataRefKind::RichPicture);
        VisitControl::Continue
    }

    fn visit_ole(&mut self, ole: &OleObject) -> VisitControl {
        self.record(ole.bin_data_id, BinDataRefKind::Ole);
        VisitControl::Continue
    }

    fn visit_video(&mut self, video: &VideoObject) -> VisitControl {
        if video.bin_data_id != 0 {
            self.record(video.bin_data_id, BinDataRefKind::Video);
        }
        if let Some(poster) = video.poster_bin_data_id {
            self.record(poster, BinDataRefKind::VideoPoster);
        }
        VisitControl::Continue
    }
}

// ── 5. LinkCollector ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinkKind {
    Hyperlink,
    Bookmark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectedLink {
    pub kind: LinkKind,
    pub target: String,
    pub display_text: String,
    pub section_index: usize,
    pub paragraph_index: usize,
}

/// Built-in visitor collecting hyperlinks and bookmarks across a document.
#[derive(Debug, Clone, Default)]
pub struct LinkCollector {
    pub links: Vec<CollectedLink>,
    current_section: usize,
    current_paragraph: usize,
    paragraph_depth: usize,
}

impl LinkCollector {
    pub fn collect(doc: &Document) -> Vec<CollectedLink> {
        let mut c = Self::default();
        walk_document(doc, &mut c);
        c.links
    }

    pub fn collect_lossless(lossless: &DocumentLossless) -> Vec<CollectedLink> {
        let mut c = Self::default();
        walk_document_lossless(lossless, &mut c);
        c.links
    }
}

impl DocumentVisitor for LinkCollector {
    fn visit_section(&mut self, section: &Section) -> VisitControl {
        self.current_section = section.index;
        self.current_paragraph = 0;
        VisitControl::Continue
    }

    fn visit_paragraph(&mut self, _para: &Paragraph) -> VisitControl {
        self.paragraph_depth += 1;
        VisitControl::Continue
    }

    fn leave_paragraph(&mut self, _para: &Paragraph) {
        self.paragraph_depth = self.paragraph_depth.saturating_sub(1);
        if self.paragraph_depth == 0 {
            self.current_paragraph += 1;
        }
    }

    fn visit_field(&mut self, field: &FieldControl) -> VisitControl {
        if field.kind == FieldKind::Bookmark {
            let target = if !field.name.is_empty() {
                field.name.clone()
            } else {
                field.command.clone()
            };
            self.links.push(CollectedLink {
                kind: LinkKind::Bookmark,
                target,
                display_text: field.text.clone(),
                section_index: self.current_section,
                paragraph_index: self.current_paragraph,
            });
        }
        VisitControl::Continue
    }

    fn visit_hyperlink(&mut self, url: &str, text: &str) -> VisitControl {
        self.links.push(CollectedLink {
            kind: LinkKind::Hyperlink,
            target: url.to_string(),
            display_text: text.to_string(),
            section_index: self.current_section,
            paragraph_index: self.current_paragraph,
        });
        VisitControl::Continue
    }

    fn visit_bookmark_control(&mut self, bookmark: &BookmarkControl) -> VisitControl {
        self.links.push(CollectedLink {
            kind: LinkKind::Bookmark,
            target: bookmark.name.clone(),
            display_text: String::new(),
            section_index: self.current_section,
            paragraph_index: self.current_paragraph,
        });
        VisitControl::Continue
    }
}

fn extract_hyperlink_url<'a>(command: &'a str, instruction: &'a str) -> &'a str {
    // HWP hyperlink commands commonly look like "https://example.com;1;0;0;" or plain URL.
    let raw = if !command.is_empty() {
        command
    } else {
        instruction
    };
    raw.split(';').next().unwrap_or(raw).trim()
}

// ── 6. HeadingOutlineCollector ──────────────────────────────────────────────

/// Flat heading outline item discovered in document order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingEntry {
    /// 1-based outline level (`1..=10`).
    pub level: u8,
    pub text: String,
    pub style_name: String,
    pub section_index: usize,
    pub paragraph_index: usize,
}

/// Nested tree node built from [`HeadingEntry`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineNode {
    pub entry: HeadingEntry,
    pub children: Vec<OutlineNode>,
}

/// Built-in visitor extracting document heading outlines from `ParaShape.heading_kind`
/// and Hancom/Word outline style naming conventions (`개요 1..10`, `Heading 1..9`, `제목 1..9`).
pub struct HeadingOutlineCollector<'a> {
    doc_info: &'a DocInfo,
    pub entries: Vec<HeadingEntry>,
    current_section: usize,
    current_paragraph: usize,
    in_body_only: bool,
    container_depth: usize,
}

impl<'a> HeadingOutlineCollector<'a> {
    pub fn new(doc_info: &'a DocInfo) -> Self {
        Self {
            doc_info,
            entries: Vec::new(),
            current_section: 0,
            current_paragraph: 0,
            in_body_only: true,
            container_depth: 0,
        }
    }

    pub fn collect(doc: &'a Document) -> Vec<HeadingEntry> {
        let mut c = Self::new(&doc.doc_info);
        walk_document(doc, &mut c);
        c.entries
    }

    /// Build a hierarchical outline tree from collected flat [`HeadingEntry`] items.
    pub fn build_tree(entries: &[HeadingEntry]) -> Vec<OutlineNode> {
        let mut roots: Vec<OutlineNode> = Vec::new();
        for entry in entries {
            insert_outline_node(
                &mut roots,
                OutlineNode {
                    entry: entry.clone(),
                    children: Vec::new(),
                },
            );
        }
        roots
    }

    fn detect_heading_level(&self, para: &Paragraph) -> Option<(u8, String)> {
        let style = self
            .doc_info
            .styles
            .iter()
            .find(|s| s.id == para.style_id)
            .or_else(|| self.doc_info.styles.get(para.style_id as usize));
        let style_name = style.map(|s| s.name.clone()).unwrap_or_default();

        let ps = self.doc_info.para_shape(para.para_shape_id);
        if ps.heading_kind == HeadingKind::Outline {
            let lvl = (ps.heading_level + 1).clamp(1, 10);
            return Some((lvl, style_name));
        }

        if let Some(st) = style
            && let Some(lvl) = parse_heading_level_from_name(&st.name)
                .or_else(|| parse_heading_level_from_name(&st.english_name))
        {
            return Some((lvl, st.name.clone()));
        }

        None
    }
}

fn insert_outline_node(siblings: &mut Vec<OutlineNode>, node: OutlineNode) {
    if let Some(last) = siblings.last_mut()
        && node.entry.level > last.entry.level
    {
        insert_outline_node(&mut last.children, node);
        return;
    }
    siblings.push(node);
}

fn parse_heading_level_from_name(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "title" || trimmed == "제목" {
        return Some(1);
    }
    for prefix in ["heading", "outline", "개요", "제목"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let num_str = rest.trim().trim_start_matches(['-', '_', ' ']);
            if let Ok(n) = num_str.parse::<u8>()
                && (1..=10).contains(&n)
            {
                return Some(n);
            }
        }
    }
    None
}

impl DocumentVisitor for HeadingOutlineCollector<'_> {
    fn visit_section(&mut self, section: &Section) -> VisitControl {
        self.current_section = section.index;
        self.current_paragraph = 0;
        VisitControl::Continue
    }

    fn visit_header_footer(&mut self, _hf: &HeaderFooter) -> VisitControl {
        if self.in_body_only {
            VisitControl::SkipChildren
        } else {
            VisitControl::Continue
        }
    }

    fn visit_master_page(&mut self, _mp: &MasterPage) -> VisitControl {
        if self.in_body_only {
            VisitControl::SkipChildren
        } else {
            VisitControl::Continue
        }
    }

    fn visit_table(&mut self, _table: &Table) -> VisitControl {
        self.container_depth += 1;
        VisitControl::Continue
    }

    fn leave_table(&mut self, _table: &Table) {
        self.container_depth = self.container_depth.saturating_sub(1);
    }

    fn visit_footnote(&mut self, _note: &FootnoteObject) -> VisitControl {
        if self.in_body_only {
            VisitControl::SkipChildren
        } else {
            VisitControl::Continue
        }
    }

    fn visit_paragraph(&mut self, para: &Paragraph) -> VisitControl {
        if self.container_depth == 0 {
            if let Some((level, style_name)) = self.detect_heading_level(para) {
                let text = para.plain_text().trim().to_string();
                if !text.is_empty() {
                    self.entries.push(HeadingEntry {
                        level,
                        text,
                        style_name,
                        section_index: self.current_section,
                        paragraph_index: self.current_paragraph,
                    });
                }
            }
            self.current_paragraph += 1;
        }
        VisitControl::Continue
    }
}

// ── 7. StyleRemapper (DocumentVisitorMut) ───────────────────────────────────

/// Mutable visitor rewriting `char_shape_id`, `para_shape_id`, `style_id`,
/// `border_fill_id`, and `bin_item_id` references across an entire document tree.
#[derive(Debug, Clone, Default)]
pub struct StyleRemapper {
    pub char_shape_map: HashMap<u16, u16>,
    pub para_shape_map: HashMap<u16, u16>,
    pub style_map: HashMap<u16, u16>,
    pub border_fill_map: HashMap<u16, u16>,
    pub bin_item_map: HashMap<u16, u16>,
    pub remapped_count: usize,
}

impl StyleRemapper {
    pub fn apply(&mut self, doc: &mut Document) -> usize {
        // Also remap references inside DocInfo tables themselves
        for st in &mut doc.doc_info.styles {
            Self::remap_u16(
                &self.para_shape_map,
                &mut st.para_shape_id,
                &mut self.remapped_count,
            );
            Self::remap_u16(
                &self.char_shape_map,
                &mut st.char_shape_id,
                &mut self.remapped_count,
            );
        }
        for ps in &mut doc.doc_info.para_shapes {
            Self::remap_u16(
                &self.border_fill_map,
                &mut ps.border_fill_id,
                &mut self.remapped_count,
            );
        }
        for cs in &mut doc.doc_info.char_shapes {
            if let Some(bf_id) = &mut cs.border_fill_id {
                Self::remap_u16(&self.border_fill_map, bf_id, &mut self.remapped_count);
            }
        }
        walk_document_mut(doc, self);
        self.remapped_count
    }

    #[inline]
    fn remap_u16(map: &HashMap<u16, u16>, slot: &mut u16, count: &mut usize) {
        if let Some(&new_id) = map.get(slot)
            && *slot != new_id
        {
            *slot = new_id;
            *count += 1;
        }
    }
}

impl DocumentVisitorMut for StyleRemapper {
    fn visit_paragraph_mut(&mut self, para: &mut Paragraph) -> VisitControl {
        Self::remap_u16(
            &self.para_shape_map,
            &mut para.para_shape_id,
            &mut self.remapped_count,
        );
        Self::remap_u16(
            &self.style_map,
            &mut para.style_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_run_mut(&mut self, run: &mut Run) -> VisitControl {
        Self::remap_u16(
            &self.char_shape_map,
            &mut run.char_shape_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_table_mut(&mut self, table: &mut Table) -> VisitControl {
        Self::remap_u16(
            &self.border_fill_map,
            &mut table.border_fill_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_table_cell_mut(&mut self, cell: &mut TableCell) -> VisitControl {
        Self::remap_u16(
            &self.border_fill_map,
            &mut cell.border_fill_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_text_box_mut(&mut self, tb: &mut TextBoxObject) -> VisitControl {
        Self::remap_u16(
            &self.border_fill_map,
            &mut tb.border_fill_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_picture_mut(&mut self, pic: &mut PictureObject) -> VisitControl {
        Self::remap_u16(
            &self.bin_item_map,
            &mut pic.bin_item_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_emf_mut(&mut self, emf: &mut EmfObject) -> VisitControl {
        Self::remap_u16(
            &self.bin_item_map,
            &mut emf.bin_item_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_rich_table_mut(&mut self, table: &mut RichTable) -> VisitControl {
        Self::remap_u16(
            &self.border_fill_map,
            &mut table.border_fill_id,
            &mut self.remapped_count,
        );
        for z in &mut table.zones {
            Self::remap_u16(
                &self.border_fill_map,
                &mut z.border_fill_id,
                &mut self.remapped_count,
            );
        }
        VisitControl::Continue
    }

    fn visit_rich_picture_mut(&mut self, pic: &mut RichPictureObject) -> VisitControl {
        Self::remap_u16(
            &self.bin_item_map,
            &mut pic.bin_data_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_ole_mut(&mut self, ole: &mut OleObject) -> VisitControl {
        Self::remap_u16(
            &self.bin_item_map,
            &mut ole.bin_data_id,
            &mut self.remapped_count,
        );
        VisitControl::Continue
    }

    fn visit_video_mut(&mut self, video: &mut VideoObject) -> VisitControl {
        Self::remap_u16(
            &self.bin_item_map,
            &mut video.bin_data_id,
            &mut self.remapped_count,
        );
        if let Some(p) = &mut video.poster_bin_data_id {
            Self::remap_u16(&self.bin_item_map, p, &mut self.remapped_count);
        }
        VisitControl::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::docinfo::{BinDataItem, StyleDef};
    use crate::model::paragraph::{ChartSeries, PictureObject};
    use crate::units::HwpUnit;

    fn build_nested_table_doc() -> Document {
        let mut doc = Document::new_blank();
        doc.doc_info.bin_data.push(BinDataItem {
            id: 1,
            name: "BIN0001.png".to_string(),
            ext: "png".to_string(),
            data: vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
        });
        doc.doc_info.bin_data.push(BinDataItem {
            id: 2,
            name: "BIN0002.png".to_string(),
            ext: "png".to_string(),
            data: vec![9, 8, 7, 6],
        });

        let h1_ps = doc.doc_info.push_para_shape(ParaShape {
            heading_kind: HeadingKind::Outline,
            heading_level: 0,
            ..ParaShape::default()
        });
        let h2_ps = doc.doc_info.push_para_shape(ParaShape {
            heading_kind: HeadingKind::Outline,
            heading_level: 1,
            ..ParaShape::default()
        });
        let bold_cs = doc.doc_info.push_char_shape(CharShape {
            bold: true,
            base_size: HwpUnit::from_pt(14.0),
            ..CharShape::default()
        });

        doc.doc_info.styles.push(StyleDef {
            id: 1,
            name: "개요 1".to_string(),
            english_name: "Outline 1".to_string(),
            para_shape_id: h1_ps,
            char_shape_id: bold_cs,
        });

        // Innermost 3rd-level table
        let mut t3 = Table::new_grid(30, 1, 1, HwpUnit::from_mm(30.0));
        t3.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph {
            runs: vec![
                Run::text(bold_cs, "Deepest Leaf"),
                Run::control(
                    0,
                    InlineControl::Field(FieldControl {
                        kind: FieldKind::Hyperlink,
                        name: "deep_link".to_string(),
                        command: "https://hancom.example/deep;1;0;0;".to_string(),
                        instruction: String::new(),
                        text: "Deep Link".to_string(),
                    }),
                ),
            ],
            ..Paragraph::default()
        }];

        // Middle 2nd-level table embedding t3 + picture
        let mut t2 = Table::new_grid(20, 1, 2, HwpUnit::from_mm(70.0));
        t2.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::with_table(t3)];
        t2.cell_mut(0, 1).unwrap().paragraphs = vec![Paragraph {
            runs: vec![Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: 1,
                    width: HwpUnit::from_mm(20.0),
                    height: HwpUnit::from_mm(10.0),
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    alt_text: "diagram".to_string(),
                }),
            )],
            ..Paragraph::default()
        }];

        // Outer 1st-level table embedding t2
        let mut t1 = Table::new_grid(10, 1, 1, HwpUnit::from_mm(120.0));
        t1.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::with_table(t2)];

        let sec = &mut doc.sections[0];
        sec.paragraphs.clear();
        sec.paragraphs.push(Paragraph {
            id: 100,
            para_shape_id: h1_ps,
            style_id: 1,
            runs: vec![Run::text(bold_cs, "1. Chapter One")],
            ..Paragraph::default()
        });
        sec.paragraphs.push(Paragraph {
            id: 101,
            para_shape_id: h2_ps,
            runs: vec![Run::text(0, "1.1 Nested Tables")],
            ..Paragraph::default()
        });
        sec.paragraphs.push(Paragraph::with_table(t1));
        sec.paragraphs.push(Paragraph {
            runs: vec![
                Run::text(0, "Note ref"),
                Run::control(
                    0,
                    InlineControl::Footnote(Box::new(FootnoteObject {
                        number: 1,
                        is_endnote: false,
                        paragraphs: vec![Paragraph::from_text("Footnote body")],
                    })),
                ),
                Run::control(
                    0,
                    InlineControl::Chart(Box::new(ChartObject {
                        title: "Sales".to_string(),
                        kind: ChartKind::Column,
                        categories: vec!["Q1".to_string()],
                        series: vec![ChartSeries {
                            name: "2026".to_string(),
                            values: vec![42.0],
                            color: None,
                        }],
                        width: HwpUnit::from_mm(80.0),
                        height: HwpUnit::from_mm(50.0),
                    })),
                ),
            ],
            ..Paragraph::default()
        });

        doc
    }

    #[test]
    fn nested_table_and_container_traversal_with_visit_control() {
        let doc = build_nested_table_doc();

        struct DepthProbe {
            cur_table_depth: usize,
            max_table_depth: usize,
            table_count: usize,
            cell_count: usize,
            chart_count: usize,
            footnote_count: usize,
        }
        impl DocumentVisitor for DepthProbe {
            fn visit_table(&mut self, _t: &Table) -> VisitControl {
                self.table_count += 1;
                self.cur_table_depth += 1;
                self.max_table_depth = self.max_table_depth.max(self.cur_table_depth);
                VisitControl::Continue
            }
            fn leave_table(&mut self, _t: &Table) {
                self.cur_table_depth -= 1;
            }
            fn visit_table_cell(&mut self, _c: &TableCell) -> VisitControl {
                self.cell_count += 1;
                VisitControl::Continue
            }
            fn visit_chart(&mut self, _c: &ChartObject) -> VisitControl {
                self.chart_count += 1;
                VisitControl::Continue
            }
            fn visit_footnote(&mut self, _n: &FootnoteObject) -> VisitControl {
                self.footnote_count += 1;
                VisitControl::Continue
            }
        }

        let mut probe = DepthProbe {
            cur_table_depth: 0,
            max_table_depth: 0,
            table_count: 0,
            cell_count: 0,
            chart_count: 0,
            footnote_count: 0,
        };
        assert_eq!(walk_document(&doc, &mut probe), VisitControl::Continue);
        assert_eq!(probe.max_table_depth, 3);
        assert_eq!(probe.table_count, 3);
        assert_eq!(probe.cell_count, 4);
        assert_eq!(probe.chart_count, 1);
        assert_eq!(probe.footnote_count, 1);

        // Verify VisitControl::SkipChildren skips nested tables while still visiting siblings
        struct SkipTables {
            tables_seen: usize,
            charts_seen: usize,
        }
        impl DocumentVisitor for SkipTables {
            fn visit_table(&mut self, _t: &Table) -> VisitControl {
                self.tables_seen += 1;
                VisitControl::SkipChildren
            }
            fn visit_chart(&mut self, _c: &ChartObject) -> VisitControl {
                self.charts_seen += 1;
                VisitControl::Continue
            }
        }
        let mut skip = SkipTables {
            tables_seen: 0,
            charts_seen: 0,
        };
        assert_eq!(walk_document(&doc, &mut skip), VisitControl::Continue);
        assert_eq!(skip.tables_seen, 1);
        assert_eq!(skip.charts_seen, 1);

        // Verify VisitControl::Stop halts traversal immediately
        struct StopOnFirstTable {
            tables_seen: usize,
            charts_seen: usize,
        }
        impl DocumentVisitor for StopOnFirstTable {
            fn visit_table(&mut self, _t: &Table) -> VisitControl {
                self.tables_seen += 1;
                VisitControl::Stop
            }
            fn visit_chart(&mut self, _c: &ChartObject) -> VisitControl {
                self.charts_seen += 1;
                VisitControl::Continue
            }
        }
        let mut stop = StopOnFirstTable {
            tables_seen: 0,
            charts_seen: 0,
        };
        assert_eq!(walk_document(&doc, &mut stop), VisitControl::Stop);
        assert_eq!(stop.tables_seen, 1);
        assert_eq!(stop.charts_seen, 0);

        // Verify recursive ContainerShape traversal in DocumentLossless
        let inner_pic = RichShapeObject {
            geometry: DrawingGeometry::Picture(RichPictureObject {
                bin_data_id: 7,
                ..RichPictureObject::default()
            }),
            ..RichShapeObject::default()
        };
        let nested_group = RichShapeObject {
            geometry: DrawingGeometry::Container(ContainerShape {
                children: vec![RichShapeObject {
                    geometry: DrawingGeometry::Container(ContainerShape {
                        children: vec![inner_pic],
                    }),
                    ..RichShapeObject::default()
                }],
            }),
            ..RichShapeObject::default()
        };
        let mut bin_probe = BinDataRefCollector::default();
        walk_rich_shape(&nested_group, &mut bin_probe);
        assert!(bin_probe.referenced_ids.contains(&7));
    }

    #[test]
    fn canonical_fingerprint_ignores_non_semantic_id_reordering() {
        let doc_a = build_nested_table_doc();
        let fp_a = DocumentFingerprint::compute(&doc_a);

        // Build doc_b with extra unused styles/shapes, renumbered IDs, and different paragraph/table IDs
        let mut doc_b = doc_a.clone();
        doc_b.sections[0].paragraphs[0].id = 9999;
        // Push decoy CharShape & duplicate bold CharShape at a higher ID, then remap to it
        let _unused = doc_b.doc_info.push_char_shape(CharShape {
            italic: true,
            ..CharShape::default()
        });
        let bold_copy = doc_b.doc_info.char_shape(1);
        let new_bold_id = doc_b.doc_info.push_char_shape(bold_copy);

        let mut remapper = StyleRemapper::default();
        remapper.char_shape_map.insert(1, new_bold_id);
        let rewritten = remapper.apply(&mut doc_b);
        assert!(rewritten >= 2);

        let fp_b = DocumentFingerprint::compute(&doc_b);
        assert_eq!(fp_a.sha256, fp_b.sha256);
        assert_eq!(fp_a.fnv1a_64, fp_b.fnv1a_64);
        assert_eq!(fp_a.sha256_hex().len(), 64);

        // Semantic text edit MUST change both SHA-256 and FNV-1a
        doc_b.sections[0].paragraphs[0].runs[0].text.push('!');
        let fp_c = DocumentFingerprint::compute(&doc_b);
        assert_ne!(fp_a.sha256, fp_c.sha256);
        assert_ne!(fp_a.fnv1a_64, fp_c.fnv1a_64);
    }

    #[test]
    fn builtin_collectors_text_fonts_bindata_links_outline() {
        let doc = build_nested_table_doc();

        let text = TextCollector::collect(&doc);
        assert!(text.contains("1. Chapter One"));
        assert!(text.contains("Deepest Leaf"));
        assert!(text.contains("Deep Link"));
        assert!(text.contains("Footnote body"));

        let fonts = FontUsageCollector::collect(&doc);
        assert!(fonts.used_font_ids.contains(&0));
        assert!(fonts.used_font_names.contains("함초롬바탕"));

        let bins = BinDataRefCollector::collect(&doc);
        assert!(bins.referenced_ids.contains(&1));
        assert!(!bins.referenced_ids.contains(&2));
        assert_eq!(bins.unreferenced_in(&doc), vec![2]);

        let links = LinkCollector::collect(&doc);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].kind, LinkKind::Hyperlink);
        assert_eq!(links[0].target, "https://hancom.example/deep");
        assert_eq!(links[0].display_text, "Deep Link");

        let outline = HeadingOutlineCollector::collect(&doc);
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].level, 1);
        assert_eq!(outline[1].level, 2);
        let tree = HeadingOutlineCollector::build_tree(&outline);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].children.len(), 1);
        assert_eq!(tree[0].children[0].entry.text, "1.1 Nested Tables");
    }
}

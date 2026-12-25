//! CQRS Write Commands (`EditCommand`) and deterministic mutators for [`Document`].
//!
//! Preserves 100% backward compatibility with all original 13 `EditCommand` variants while
//! providing rich paragraph, character-range, style, table, picture, shape, textbox, equation,
//! chart, footnote/endnote, header/footer, page-setup, hyperlink, bookmark, memo, field, and
//! track-change commands plus automatic `DocInfo` shape/border/font interning and [`DirtyRegion`]
//! classification.

use crate::document_core::layout_cache::DirtyRegion;
use crate::document_core::table_calc;
use crate::error::{Hwp2xError, Result};
use crate::model::{
    Alignment, ApplyPageTarget, BinDataItem, BorderEdge, BorderFill, BorderLineKind, CharShape,
    ChartKind, ChartObject, ChartSeries, Document, EquationObject, FieldControl, FieldKind,
    FontFace, FootnoteObject, HeaderFooter, HeadingKind, InlineControl, ParaShape, Paragraph,
    PictureObject, Run, Section, ShapeKind, ShapeObject, StyleDef, Table, TableCell,
    TablePageBreak, TableRow, TextBoxObject, TextWrapMode, UnderlineKind, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Inline control code inserted by [`EditCommand::InsertControlCode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlCodeKind {
    Tab,
    LineBreak,
    PageBreak,
    ColumnBreak,
}

/// Partial character-formatting patch applied by [`EditCommand::ApplyCharFormat`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CharFormatMods {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<UnderlineKind>,
    pub strikeout: Option<bool>,
    pub superscript: Option<bool>,
    pub subscript: Option<bool>,
    pub font_name: Option<String>,
    pub font_size_pt: Option<f64>,
    pub text_color: Option<ColorRef>,
    pub shade_color: Option<Option<ColorRef>>,
}

/// Partial paragraph-formatting patch applied by [`EditCommand::ApplyParaFormat`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ParaFormatMods {
    pub alignment: Option<Alignment>,
    pub margin_left_hu: Option<i32>,
    pub margin_right_hu: Option<i32>,
    pub indent_hu: Option<i32>,
    pub space_before_hu: Option<i32>,
    pub space_after_hu: Option<i32>,
    pub line_spacing_value: Option<i32>,
    pub heading_kind: Option<HeadingKind>,
    pub heading_id: Option<u16>,
    pub heading_level: Option<u8>,
    pub keep_with_next: Option<bool>,
    pub page_break_before: Option<bool>,
}

/// Track-change operation kind for [`EditCommand::InsertTrackChange`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackChangeOp {
    Insert,
    Delete,
}

/// CQRS write commands mutating a [`Document`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EditCommand {
    // ── Original 13 variants (preserved verbatim) ──
    InsertText {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        text: String,
    },
    DeleteText {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        char_len: usize,
    },
    InsertParagraph {
        section: usize,
        index: usize,
        text: String,
    },
    DeleteParagraph {
        section: usize,
        index: usize,
    },
    SetCharShape {
        section: usize,
        paragraph: usize,
        char_shape_id: u16,
    },
    SetParaShape {
        section: usize,
        paragraph: usize,
        para_shape_id: u16,
    },
    InsertTable {
        section: usize,
        paragraph_index: usize,
        rows: u16,
        cols: u16,
    },
    InsertTableRow {
        section: usize,
        paragraph: usize,
        table_index: usize,
        at_row: usize,
    },
    DeleteTableRow {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
    },
    SetTableCellText {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        text: String,
    },
    PutFieldText {
        name: String,
        text: String,
    },
    InsertEquation {
        section: usize,
        paragraph_index: usize,
        script: String,
    },
    RecalculateTables,

    // ── Extended Paragraph & Text Editing ──
    ReplaceText {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        char_len: usize,
        replacement: String,
    },
    ReplaceAll {
        pattern: String,
        replacement: String,
        case_sensitive: bool,
    },
    SplitParagraph {
        section: usize,
        paragraph: usize,
        char_offset: usize,
    },
    MergeParagraph {
        section: usize,
        paragraph: usize,
    },
    MoveParagraph {
        section: usize,
        from: usize,
        to: usize,
    },
    IndentParagraph {
        section: usize,
        paragraph: usize,
        delta_hu: i32,
    },
    OutdentParagraph {
        section: usize,
        paragraph: usize,
        delta_hu: i32,
    },
    SetParagraphAlignment {
        section: usize,
        paragraph: usize,
        alignment: Alignment,
    },
    ToggleList {
        section: usize,
        paragraph: usize,
        kind: HeadingKind,
        heading_id: u16,
        level: u8,
    },
    InsertControlCode {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        kind: ControlCodeKind,
    },
    SplitSection {
        section: usize,
        paragraph: usize,
    },
    MergeSection {
        section: usize,
    },

    // ── Character-Range Formatting & Styles ──
    ApplyCharFormat {
        section: usize,
        paragraph: usize,
        start_char: usize,
        end_char: usize,
        mods: CharFormatMods,
    },
    ApplyParaFormat {
        section: usize,
        paragraph: usize,
        mods: ParaFormatMods,
    },
    ApplyStyle {
        section: usize,
        paragraph: usize,
        style_id: u16,
    },
    CreateStyle {
        name: String,
        english_name: String,
        para_shape_id: u16,
        char_shape_id: u16,
    },

    // ── Rich Table Structure, Styling & Formulas ──
    InsertTableColumn {
        section: usize,
        paragraph: usize,
        table_index: usize,
        at_col: usize,
    },
    DeleteTableColumn {
        section: usize,
        paragraph: usize,
        table_index: usize,
        col: usize,
    },
    MergeTableCells {
        section: usize,
        paragraph: usize,
        table_index: usize,
        r1: usize,
        c1: usize,
        r2: usize,
        c2: usize,
    },
    SplitTableCell {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        split_rows: u16,
        split_cols: u16,
    },
    SetTableColumnWidths {
        section: usize,
        paragraph: usize,
        table_index: usize,
        widths_hu: Vec<i32>,
    },
    SetTableCellStyle {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        vertical_align: Option<VerticalAlign>,
        is_header: Option<bool>,
        margin_mm: Option<f64>,
    },
    SetTableCellBorder {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        border_kind: BorderLineKind,
        width_mm: f64,
        color: ColorRef,
    },
    SetTableCellShading {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        background_color: Option<ColorRef>,
    },
    SetTableCellFormula {
        section: usize,
        paragraph: usize,
        table_index: usize,
        row: usize,
        col: usize,
        formula: Option<String>,
    },
    SetTableProperties {
        section: usize,
        paragraph: usize,
        table_index: usize,
        repeat_header: Option<bool>,
        page_break: Option<TablePageBreak>,
        cell_spacing_hu: Option<i32>,
        treat_as_char: Option<bool>,
    },
    SplitTable {
        section: usize,
        paragraph: usize,
        table_index: usize,
        at_row: usize,
    },
    MergeTableWithNext {
        section: usize,
        paragraph: usize,
        table_index: usize,
    },
    ImportCsvToTable {
        section: usize,
        paragraph_index: usize,
        csv: String,
        has_header: bool,
    },

    // ── Pictures, Shapes, TextBoxes, Equations & Charts ──
    InsertPicture {
        section: usize,
        paragraph: usize,
        bytes: Vec<u8>,
        ext: String,
        width_mm: f64,
        height_mm: f64,
        wrap_mode: TextWrapMode,
        alt_text: String,
    },
    UpdatePicture {
        section: usize,
        paragraph: usize,
        control_index: usize,
        width_mm: Option<f64>,
        height_mm: Option<f64>,
        wrap_mode: Option<TextWrapMode>,
        alt_text: Option<String>,
    },
    DeletePicture {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    InsertShape {
        section: usize,
        paragraph: usize,
        kind: ShapeKind,
        width_mm: f64,
        height_mm: f64,
        stroke_color: ColorRef,
        fill_color: Option<ColorRef>,
        text: Option<String>,
    },
    UpdateShape {
        section: usize,
        paragraph: usize,
        control_index: usize,
        width_mm: Option<f64>,
        height_mm: Option<f64>,
        stroke_color: Option<ColorRef>,
        fill_color: Option<Option<ColorRef>>,
    },
    DeleteShape {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    InsertTextBox {
        section: usize,
        paragraph: usize,
        width_mm: f64,
        height_mm: f64,
        border_fill_id: u16,
        text: String,
    },
    UpdateTextBox {
        section: usize,
        paragraph: usize,
        control_index: usize,
        width_mm: Option<f64>,
        height_mm: Option<f64>,
        text: Option<String>,
    },
    DeleteTextBox {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    UpdateEquation {
        section: usize,
        paragraph: usize,
        control_index: usize,
        script: String,
        base_size_pt: Option<f64>,
        color: Option<ColorRef>,
    },
    DeleteEquation {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    InsertChart {
        section: usize,
        paragraph: usize,
        title: String,
        kind: ChartKind,
        categories: Vec<String>,
        series: Vec<ChartSeries>,
        width_mm: f64,
        height_mm: f64,
    },
    UpdateChart {
        section: usize,
        paragraph: usize,
        control_index: usize,
        title: Option<String>,
        categories: Option<Vec<String>>,
        series: Option<Vec<ChartSeries>>,
    },
    DeleteChart {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },

    // ── Notes, Headers/Footers & Page Setup ──
    InsertFootnote {
        section: usize,
        paragraph: usize,
        text: String,
    },
    InsertEndnote {
        section: usize,
        paragraph: usize,
        text: String,
    },
    UpdateNote {
        section: usize,
        paragraph: usize,
        control_index: usize,
        text: String,
    },
    DeleteNote {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    SetHeader {
        section: usize,
        target: ApplyPageTarget,
        text: String,
    },
    DeleteHeader {
        section: usize,
        index: usize,
    },
    SetFooter {
        section: usize,
        target: ApplyPageTarget,
        text: String,
    },
    DeleteFooter {
        section: usize,
        index: usize,
    },
    SetPageSetup {
        section: usize,
        width_mm: Option<f64>,
        height_mm: Option<f64>,
        landscape: Option<bool>,
        margin_left_mm: Option<f64>,
        margin_right_mm: Option<f64>,
        margin_top_mm: Option<f64>,
        margin_bottom_mm: Option<f64>,
        columns: Option<u16>,
    },

    // ── Fields, Hyperlinks, Bookmarks, Memos & Track Changes ──
    InsertField {
        section: usize,
        paragraph: usize,
        kind: FieldKind,
        name: String,
        command: String,
        instruction: String,
        text: String,
    },
    DeleteField {
        name: String,
    },
    FillFields {
        values: BTreeMap<String, String>,
    },
    InsertHyperlink {
        section: usize,
        paragraph: usize,
        url: String,
        display_text: String,
    },
    UpdateHyperlink {
        section: usize,
        paragraph: usize,
        control_index: usize,
        url: String,
        display_text: Option<String>,
    },
    DeleteHyperlink {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    InsertBookmark {
        section: usize,
        paragraph: usize,
        name: String,
    },
    DeleteBookmark {
        name: String,
    },
    InsertMemo {
        section: usize,
        paragraph: usize,
        author: String,
        text: String,
    },
    UpdateMemo {
        section: usize,
        paragraph: usize,
        control_index: usize,
        text: String,
    },
    DeleteMemo {
        section: usize,
        paragraph: usize,
        control_index: usize,
    },
    InsertTrackChange {
        section: usize,
        paragraph: usize,
        id: u32,
        op: TrackChangeOp,
        author: String,
        text: String,
    },
    AcceptTrackChange {
        id: Option<u32>,
    },
    RejectTrackChange {
        id: Option<u32>,
    },
}

/// Computes the tightest conservative [`DirtyRegion`] invalidated by executing `cmd`.
pub fn dirty_region_for_command(cmd: &EditCommand) -> DirtyRegion {
    match cmd {
        EditCommand::InsertText {
            section, paragraph, ..
        }
        | EditCommand::DeleteText {
            section, paragraph, ..
        }
        | EditCommand::ReplaceText {
            section, paragraph, ..
        }
        | EditCommand::SetCharShape {
            section, paragraph, ..
        }
        | EditCommand::SetParaShape {
            section, paragraph, ..
        }
        | EditCommand::IndentParagraph {
            section, paragraph, ..
        }
        | EditCommand::OutdentParagraph {
            section, paragraph, ..
        }
        | EditCommand::SetParagraphAlignment {
            section, paragraph, ..
        }
        | EditCommand::ToggleList {
            section, paragraph, ..
        }
        | EditCommand::InsertControlCode {
            section, paragraph, ..
        }
        | EditCommand::ApplyCharFormat {
            section, paragraph, ..
        }
        | EditCommand::ApplyParaFormat {
            section, paragraph, ..
        }
        | EditCommand::ApplyStyle {
            section, paragraph, ..
        }
        | EditCommand::InsertTableRow {
            section, paragraph, ..
        }
        | EditCommand::DeleteTableRow {
            section, paragraph, ..
        }
        | EditCommand::InsertTableColumn {
            section, paragraph, ..
        }
        | EditCommand::DeleteTableColumn {
            section, paragraph, ..
        }
        | EditCommand::MergeTableCells {
            section, paragraph, ..
        }
        | EditCommand::SplitTableCell {
            section, paragraph, ..
        }
        | EditCommand::SetTableColumnWidths {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellText {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellStyle {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellBorder {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellShading {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellFormula {
            section, paragraph, ..
        }
        | EditCommand::SetTableProperties {
            section, paragraph, ..
        }
        | EditCommand::InsertPicture {
            section, paragraph, ..
        }
        | EditCommand::UpdatePicture {
            section, paragraph, ..
        }
        | EditCommand::DeletePicture {
            section, paragraph, ..
        }
        | EditCommand::InsertShape {
            section, paragraph, ..
        }
        | EditCommand::UpdateShape {
            section, paragraph, ..
        }
        | EditCommand::DeleteShape {
            section, paragraph, ..
        }
        | EditCommand::InsertTextBox {
            section, paragraph, ..
        }
        | EditCommand::UpdateTextBox {
            section, paragraph, ..
        }
        | EditCommand::DeleteTextBox {
            section, paragraph, ..
        }
        | EditCommand::UpdateEquation {
            section, paragraph, ..
        }
        | EditCommand::DeleteEquation {
            section, paragraph, ..
        }
        | EditCommand::InsertChart {
            section, paragraph, ..
        }
        | EditCommand::UpdateChart {
            section, paragraph, ..
        }
        | EditCommand::DeleteChart {
            section, paragraph, ..
        }
        | EditCommand::InsertFootnote {
            section, paragraph, ..
        }
        | EditCommand::InsertEndnote {
            section, paragraph, ..
        }
        | EditCommand::UpdateNote {
            section, paragraph, ..
        }
        | EditCommand::DeleteNote {
            section, paragraph, ..
        }
        | EditCommand::InsertField {
            section, paragraph, ..
        }
        | EditCommand::InsertHyperlink {
            section, paragraph, ..
        }
        | EditCommand::UpdateHyperlink {
            section, paragraph, ..
        }
        | EditCommand::DeleteHyperlink {
            section, paragraph, ..
        }
        | EditCommand::InsertBookmark {
            section, paragraph, ..
        }
        | EditCommand::InsertMemo {
            section, paragraph, ..
        }
        | EditCommand::UpdateMemo {
            section, paragraph, ..
        }
        | EditCommand::DeleteMemo {
            section, paragraph, ..
        }
        | EditCommand::InsertTrackChange {
            section, paragraph, ..
        } => DirtyRegion::Paragraph {
            section: *section,
            paragraph: *paragraph,
        },
        EditCommand::InsertParagraph { section, .. }
        | EditCommand::DeleteParagraph { section, .. }
        | EditCommand::SplitParagraph { section, .. }
        | EditCommand::MergeParagraph { section, .. }
        | EditCommand::MoveParagraph { section, .. }
        | EditCommand::InsertTable { section, .. }
        | EditCommand::SplitTable { section, .. }
        | EditCommand::MergeTableWithNext { section, .. }
        | EditCommand::ImportCsvToTable { section, .. }
        | EditCommand::InsertEquation { section, .. }
        | EditCommand::SetHeader { section, .. }
        | EditCommand::DeleteHeader { section, .. }
        | EditCommand::SetFooter { section, .. }
        | EditCommand::DeleteFooter { section, .. }
        | EditCommand::SetPageSetup { section, .. } => DirtyRegion::Section { section: *section },
        EditCommand::PutFieldText { .. }
        | EditCommand::DeleteField { .. }
        | EditCommand::FillFields { .. }
        | EditCommand::DeleteBookmark { .. }
        | EditCommand::RecalculateTables
        | EditCommand::ReplaceAll { .. }
        | EditCommand::SplitSection { .. }
        | EditCommand::MergeSection { .. }
        | EditCommand::CreateStyle { .. }
        | EditCommand::AcceptTrackChange { .. }
        | EditCommand::RejectTrackChange { .. } => DirtyRegion::Full,
    }
}

/// Applies `cmd` to `doc` in-place.
pub fn apply_command(doc: &mut Document, cmd: &EditCommand) -> Result<()> {
    match cmd {
        // ── Original 13 commands ──
        EditCommand::InsertText {
            section,
            paragraph,
            char_offset,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            insert_text_preserving_runs(para, *char_offset, text);
            Ok(())
        }
        EditCommand::DeleteText {
            section,
            paragraph,
            char_offset,
            char_len,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            delete_text_preserving_runs(para, *char_offset, *char_len);
            Ok(())
        }
        EditCommand::InsertParagraph {
            section,
            index,
            text,
        } => {
            let sec = get_section_mut(doc, *section)?;
            let pos = (*index).min(sec.paragraphs.len());
            sec.paragraphs.insert(pos, Paragraph::from_text(text));
            Ok(())
        }
        EditCommand::DeleteParagraph { section, index } => {
            let sec = get_section_mut(doc, *section)?;
            if *index >= sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Paragraph {index} out of bounds"
                )));
            }
            sec.paragraphs.remove(*index);
            if sec.paragraphs.is_empty() {
                sec.paragraphs.push(Paragraph::default());
            }
            Ok(())
        }
        EditCommand::SetCharShape {
            section,
            paragraph,
            char_shape_id,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            for run in &mut para.runs {
                run.char_shape_id = *char_shape_id;
            }
            Ok(())
        }
        EditCommand::SetParaShape {
            section,
            paragraph,
            para_shape_id,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.para_shape_id = *para_shape_id;
            Ok(())
        }
        EditCommand::InsertTable {
            section,
            paragraph_index,
            rows,
            cols,
        } => {
            let sec = get_section_mut(doc, *section)?;
            let width = sec.page_def.content_width();
            let id = (sec.paragraphs.len() as u32) + 1;
            let tbl = Table::new_grid(id, (*rows).max(1), (*cols).max(1), width);
            let pos = (*paragraph_index).min(sec.paragraphs.len());
            sec.paragraphs.insert(pos, Paragraph::with_table(tbl));
            Ok(())
        }
        EditCommand::InsertTableRow {
            section,
            paragraph,
            table_index,
            at_row,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let pos = (*at_row).min(tbl.rows.len());
            let col_w = HwpUnit::new(tbl.width.raw() / i32::from(tbl.col_count.max(1)));
            let cells = (0..tbl.col_count)
                .map(|c| TableCell::simple(c, pos as u16, col_w, ""))
                .collect();
            tbl.rows.insert(pos, TableRow { cells });
            tbl.row_count = tbl.rows.len() as u16;
            reindex_table(tbl);
            Ok(())
        }
        EditCommand::DeleteTableRow {
            section,
            paragraph,
            table_index,
            row,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            if *row >= tbl.rows.len() || tbl.rows.len() <= 1 {
                return Err(Hwp2xError::InvalidIndex(format!("Cannot delete row {row}")));
            }
            // Adjust any straddling row_span above `row`.
            for (r_idx, r) in tbl.rows.iter_mut().enumerate() {
                if r_idx < *row {
                    for cell in &mut r.cells {
                        if r_idx + usize::from(cell.row_span) > *row && cell.row_span > 1 {
                            cell.row_span -= 1;
                        }
                    }
                }
            }
            tbl.rows.remove(*row);
            tbl.row_count = tbl.rows.len() as u16;
            reindex_table(tbl);
            Ok(())
        }
        EditCommand::SetTableCellText {
            section,
            paragraph,
            table_index,
            row,
            col,
            text,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let cell = tbl
                .cell_mut(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?;
            cell.paragraphs = vec![Paragraph::from_text(text)];
            Ok(())
        }
        EditCommand::PutFieldText { name, text } => {
            let updated = put_field_text_everywhere(doc, name, text);
            if updated == 0 {
                return Err(Hwp2xError::Command(format!(
                    "Field '{name}' not found in document"
                )));
            }
            Ok(())
        }
        EditCommand::InsertEquation {
            section,
            paragraph_index,
            script,
        } => {
            let sec = get_section_mut(doc, *section)?;
            let pos = (*paragraph_index).min(sec.paragraphs.len());
            sec.paragraphs
                .insert(pos, Paragraph::with_equation(EquationObject::new(script)));
            Ok(())
        }
        EditCommand::RecalculateTables => {
            for sec in &mut doc.sections {
                for p in &mut sec.paragraphs {
                    recalc_tables_in_para(p)?;
                }
            }
            Ok(())
        }

        // ── Extended Paragraph & Text Editing ──
        EditCommand::ReplaceText {
            section,
            paragraph,
            char_offset,
            char_len,
            replacement,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            delete_text_preserving_runs(para, *char_offset, *char_len);
            insert_text_preserving_runs(para, *char_offset, replacement);
            Ok(())
        }
        EditCommand::ReplaceAll {
            pattern,
            replacement,
            case_sensitive,
        } => {
            if pattern.is_empty() {
                return Ok(());
            }
            for sec in &mut doc.sections {
                for p in &mut sec.paragraphs {
                    replace_all_in_para(p, pattern, replacement, *case_sensitive);
                }
            }
            Ok(())
        }
        EditCommand::SplitParagraph {
            section,
            paragraph,
            char_offset,
        } => {
            let sec = get_section_mut(doc, *section)?;
            let para = sec.paragraphs.get_mut(*paragraph).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("Paragraph s{section}:p{paragraph} not found"))
            })?;
            let (left_runs, right_runs) = split_runs_at_char(&para.runs, *char_offset);
            let mut right_para = Paragraph {
                id: 0,
                para_shape_id: para.para_shape_id,
                style_id: para.style_id,
                page_break: false,
                column_break: false,
                runs: right_runs,
                line_segs: Vec::new(),
            };
            para.runs = left_runs;
            para.line_segs.clear();
            right_para.line_segs.clear();
            sec.paragraphs.insert(*paragraph + 1, right_para);
            Ok(())
        }
        EditCommand::MergeParagraph { section, paragraph } => {
            let sec = get_section_mut(doc, *section)?;
            if *paragraph + 1 >= sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Cannot merge paragraph {paragraph} with next"
                )));
            }
            let next = sec.paragraphs.remove(*paragraph + 1);
            let cur = &mut sec.paragraphs[*paragraph];
            cur.runs.extend(next.runs);
            coalesce_text_runs(&mut cur.runs);
            cur.line_segs.clear();
            Ok(())
        }
        EditCommand::MoveParagraph { section, from, to } => {
            let sec = get_section_mut(doc, *section)?;
            if *from >= sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Source paragraph {from} out of bounds"
                )));
            }
            let para = sec.paragraphs.remove(*from);
            let dest = (*to).min(sec.paragraphs.len());
            sec.paragraphs.insert(dest, para);
            Ok(())
        }
        EditCommand::IndentParagraph {
            section,
            paragraph,
            delta_hu,
        } => {
            let ps_id = get_para_mut(doc, *section, *paragraph)?.para_shape_id;
            let mut ps = doc.doc_info.para_shape(ps_id);
            ps.margin_left = HwpUnit::new((ps.margin_left.raw() + *delta_hu).max(0));
            let new_id = intern_para_shape(&mut doc.doc_info, ps);
            get_para_mut(doc, *section, *paragraph)?.para_shape_id = new_id;
            Ok(())
        }
        EditCommand::OutdentParagraph {
            section,
            paragraph,
            delta_hu,
        } => {
            let ps_id = get_para_mut(doc, *section, *paragraph)?.para_shape_id;
            let mut ps = doc.doc_info.para_shape(ps_id);
            ps.margin_left = HwpUnit::new((ps.margin_left.raw() - delta_hu.abs()).max(0));
            let new_id = intern_para_shape(&mut doc.doc_info, ps);
            get_para_mut(doc, *section, *paragraph)?.para_shape_id = new_id;
            Ok(())
        }
        EditCommand::SetParagraphAlignment {
            section,
            paragraph,
            alignment,
        } => {
            let ps_id = get_para_mut(doc, *section, *paragraph)?.para_shape_id;
            let mut ps = doc.doc_info.para_shape(ps_id);
            ps.alignment = *alignment;
            let new_id = intern_para_shape(&mut doc.doc_info, ps);
            get_para_mut(doc, *section, *paragraph)?.para_shape_id = new_id;
            Ok(())
        }
        EditCommand::ToggleList {
            section,
            paragraph,
            kind,
            heading_id,
            level,
        } => {
            let ps_id = get_para_mut(doc, *section, *paragraph)?.para_shape_id;
            let mut ps = doc.doc_info.para_shape(ps_id);
            if ps.heading_kind == *kind && *kind != HeadingKind::None {
                ps.heading_kind = HeadingKind::None;
                ps.heading_id = 0;
                ps.heading_level = 0;
            } else {
                ps.heading_kind = *kind;
                ps.heading_id = *heading_id;
                ps.heading_level = *level;
            }
            let new_id = intern_para_shape(&mut doc.doc_info, ps);
            get_para_mut(doc, *section, *paragraph)?.para_shape_id = new_id;
            Ok(())
        }
        EditCommand::InsertControlCode {
            section,
            paragraph,
            char_offset,
            kind,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let ctrl = match kind {
                ControlCodeKind::Tab => InlineControl::Tab,
                ControlCodeKind::LineBreak => InlineControl::LineBreak,
                ControlCodeKind::PageBreak => {
                    para.page_break = true;
                    InlineControl::PageBreak
                }
                ControlCodeKind::ColumnBreak => {
                    para.column_break = true;
                    InlineControl::ColumnBreak
                }
            };
            let (mut left, right) = split_runs_at_char(&para.runs, *char_offset);
            let cs = left.last().map(|r| r.char_shape_id).unwrap_or(0);
            left.push(Run::control(cs, ctrl));
            left.extend(right);
            para.runs = left;
            Ok(())
        }
        EditCommand::SplitSection { section, paragraph } => {
            if *section >= doc.sections.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Section {section} not found"
                )));
            }
            let cur = &mut doc.sections[*section];
            let split_at = (*paragraph).min(cur.paragraphs.len());
            let mut tail = cur.paragraphs.split_off(split_at);
            if cur.paragraphs.is_empty() {
                cur.paragraphs.push(Paragraph::default());
            }
            if tail.is_empty() {
                tail.push(Paragraph::default());
            }
            let mut new_sec = Section::new(*section + 1);
            new_sec.page_def = cur.page_def;
            new_sec.column_def = cur.column_def;
            new_sec.paragraphs = tail;
            doc.sections.insert(*section + 1, new_sec);
            for (i, s) in doc.sections.iter_mut().enumerate() {
                s.index = i;
            }
            Ok(())
        }
        EditCommand::MergeSection { section } => {
            if *section + 1 >= doc.sections.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Cannot merge section {section} with next"
                )));
            }
            let next = doc.sections.remove(*section + 1);
            doc.sections[*section].paragraphs.extend(next.paragraphs);
            for (i, s) in doc.sections.iter_mut().enumerate() {
                s.index = i;
            }
            Ok(())
        }

        // ── Character-Range Formatting & Styles ──
        EditCommand::ApplyCharFormat {
            section,
            paragraph,
            start_char,
            end_char,
            mods,
        } => {
            let (lo, hi) = if *start_char <= *end_char {
                (*start_char, *end_char)
            } else {
                (*end_char, *start_char)
            };
            let font_id_opt = mods
                .font_name
                .as_deref()
                .map(|name| intern_font(&mut doc.doc_info, name));
            let runs = get_para_mut(doc, *section, *paragraph)?.runs.clone();
            let (prefix, rest) = split_runs_at_char(&runs, lo);
            let (mut target, suffix) = split_runs_at_char(&rest, hi.saturating_sub(lo));
            for run in &mut target {
                let mut cs = doc.doc_info.char_shape(run.char_shape_id);
                apply_char_mods(&mut cs, mods, font_id_opt);
                run.char_shape_id = intern_char_shape(&mut doc.doc_info, cs);
            }
            let mut merged = prefix;
            merged.extend(target);
            merged.extend(suffix);
            coalesce_text_runs(&mut merged);
            get_para_mut(doc, *section, *paragraph)?.runs = merged;
            Ok(())
        }
        EditCommand::ApplyParaFormat {
            section,
            paragraph,
            mods,
        } => {
            let ps_id = get_para_mut(doc, *section, *paragraph)?.para_shape_id;
            let mut ps = doc.doc_info.para_shape(ps_id);
            if let Some(a) = mods.alignment {
                ps.alignment = a;
            }
            if let Some(ml) = mods.margin_left_hu {
                ps.margin_left = HwpUnit::new(ml);
            }
            if let Some(mr) = mods.margin_right_hu {
                ps.margin_right = HwpUnit::new(mr);
            }
            if let Some(ind) = mods.indent_hu {
                ps.indent = HwpUnit::new(ind);
            }
            if let Some(sb) = mods.space_before_hu {
                ps.space_before = HwpUnit::new(sb);
            }
            if let Some(sa) = mods.space_after_hu {
                ps.space_after = HwpUnit::new(sa);
            }
            if let Some(ls) = mods.line_spacing_value {
                ps.line_spacing_value = ls;
            }
            if let Some(hk) = mods.heading_kind {
                ps.heading_kind = hk;
            }
            if let Some(hid) = mods.heading_id {
                ps.heading_id = hid;
            }
            if let Some(hl) = mods.heading_level {
                ps.heading_level = hl;
            }
            if let Some(kwn) = mods.keep_with_next {
                ps.keep_with_next = kwn;
            }
            if let Some(pbb) = mods.page_break_before {
                ps.page_break_before = pbb;
            }
            let new_id = intern_para_shape(&mut doc.doc_info, ps);
            get_para_mut(doc, *section, *paragraph)?.para_shape_id = new_id;
            Ok(())
        }
        EditCommand::ApplyStyle {
            section,
            paragraph,
            style_id,
        } => {
            let style = doc
                .doc_info
                .styles
                .iter()
                .find(|s| s.id == *style_id)
                .cloned()
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Style {style_id} not found")))?;
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.style_id = style.id;
            para.para_shape_id = style.para_shape_id;
            for run in &mut para.runs {
                run.char_shape_id = style.char_shape_id;
            }
            Ok(())
        }
        EditCommand::CreateStyle {
            name,
            english_name,
            para_shape_id,
            char_shape_id,
        } => {
            let id = doc.doc_info.styles.len() as u16;
            doc.doc_info.styles.push(StyleDef {
                id,
                name: name.clone(),
                english_name: english_name.clone(),
                para_shape_id: *para_shape_id,
                char_shape_id: *char_shape_id,
            });
            Ok(())
        }

        // ── Rich Table Commands ──
        EditCommand::InsertTableColumn {
            section,
            paragraph,
            table_index,
            at_col,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let new_cols = tbl.col_count + 1;
            let col_w = HwpUnit::new(tbl.width.raw() / i32::from(new_cols.max(1)));
            for (ri, row) in tbl.rows.iter_mut().enumerate() {
                let pos = (*at_col).min(row.cells.len());
                row.cells
                    .insert(pos, TableCell::simple(pos as u16, ri as u16, col_w, ""));
                for c in &mut row.cells {
                    c.width = HwpUnit::new(col_w.raw() * i32::from(c.col_span.max(1)));
                }
            }
            tbl.col_count = new_cols;
            reindex_table(tbl);
            Ok(())
        }
        EditCommand::DeleteTableColumn {
            section,
            paragraph,
            table_index,
            col,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            if *col >= usize::from(tbl.col_count) || tbl.col_count <= 1 {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Cannot delete column {col}"
                )));
            }
            for row in &mut tbl.rows {
                let mut removed = false;
                if let Some(pos) = row.cells.iter().position(|c| usize::from(c.col) == *col) {
                    if row.cells[pos].col_span > 1 {
                        row.cells[pos].col_span -= 1;
                    } else {
                        row.cells.remove(pos);
                    }
                    removed = true;
                }
                if !removed {
                    // Check for a straddling cell from the left.
                    for c in &mut row.cells {
                        let start = usize::from(c.col);
                        let end = start + usize::from(c.col_span.max(1));
                        if *col > start && *col < end && c.col_span > 1 {
                            c.col_span -= 1;
                            break;
                        }
                    }
                }
            }
            tbl.col_count -= 1;
            reindex_table(tbl);
            Ok(())
        }
        EditCommand::MergeTableCells {
            section,
            paragraph,
            table_index,
            r1,
            c1,
            r2,
            c2,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let (r_lo, r_hi) = ((*r1).min(*r2), (*r1).max(*r2));
            let (c_lo, c_hi) = ((*c1).min(*c2), (*c1).max(*c2));
            if r_hi >= tbl.rows.len() || c_hi >= usize::from(tbl.col_count) {
                return Err(Hwp2xError::InvalidIndex(
                    "Merge cell range out of bounds".to_string(),
                ));
            }
            if r_lo == r_hi && c_lo == c_hi {
                return Ok(());
            }
            // Collect merged paragraphs and total horizontal width across the top row.
            let mut extra_paras: Vec<Paragraph> = Vec::new();
            let mut merged_width_raw = 0i32;
            let mut merged_height_raw = 0i32;
            for (r, row_obj) in tbl.rows.iter_mut().enumerate().take(r_hi + 1).skip(r_lo) {
                if let Some(first_c) = row_obj.cells.iter().find(|c| usize::from(c.col) == c_lo) {
                    merged_height_raw += first_c.height.raw();
                }
                let mut kept_cells = Vec::new();
                for cell in row_obj.cells.drain(..) {
                    let cc = usize::from(cell.col);
                    if cc >= c_lo && cc <= c_hi {
                        if r == r_lo {
                            merged_width_raw += cell.width.raw();
                        }
                        if r == r_lo && cc == c_lo {
                            kept_cells.push(cell);
                        } else {
                            for p in cell.paragraphs {
                                if !p.plain_text().is_empty() {
                                    extra_paras.push(p);
                                }
                            }
                        }
                    } else {
                        kept_cells.push(cell);
                    }
                }
                row_obj.cells = kept_cells;
            }
            if let Some(anchor) = tbl.rows[r_lo]
                .cells
                .iter_mut()
                .find(|c| usize::from(c.col) == c_lo)
            {
                anchor.col_span = (c_hi - c_lo + 1) as u16;
                anchor.row_span = (r_hi - r_lo + 1) as u16;
                if merged_width_raw > 0 {
                    anchor.width = HwpUnit::new(merged_width_raw);
                }
                if merged_height_raw > 0 {
                    anchor.height = HwpUnit::new(merged_height_raw);
                }
                anchor.paragraphs.extend(extra_paras);
            }
            Ok(())
        }
        EditCommand::SplitTableCell {
            section,
            paragraph,
            table_index,
            row,
            col,
            split_rows,
            split_cols,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let target_r = *row;
            if target_r >= tbl.rows.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Row {target_r} out of bounds"
                )));
            }
            let pos = tbl.rows[target_r]
                .cells
                .iter()
                .position(|c| usize::from(c.col) == *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?;

            let old_cs = tbl.rows[target_r].cells[pos].col_span.max(1);
            let old_rs = tbl.rows[target_r].cells[pos].row_span.max(1);
            let want_cols = (*split_cols).max(1);
            let want_rows = (*split_rows).max(1);

            if old_cs > 1 || old_rs > 1 {
                // Unmerge existing spanned cell back into individual grid cells.
                let start_col = tbl.rows[target_r].cells[pos].col;
                let each_w =
                    HwpUnit::new(tbl.rows[target_r].cells[pos].width.raw() / i32::from(old_cs));
                let each_h =
                    HwpUnit::new(tbl.rows[target_r].cells[pos].height.raw() / i32::from(old_rs));
                tbl.rows[target_r].cells[pos].col_span = 1;
                tbl.rows[target_r].cells[pos].row_span = 1;
                tbl.rows[target_r].cells[pos].width = each_w;
                tbl.rows[target_r].cells[pos].height = each_h;
                for k in 1..old_cs {
                    tbl.rows[target_r].cells.insert(
                        pos + usize::from(k),
                        TableCell::simple(start_col + k, target_r as u16, each_w, ""),
                    );
                }
                for dr in 1..old_rs {
                    let rr = target_r + usize::from(dr);
                    if rr < tbl.rows.len() {
                        for k in 0..old_cs {
                            let c_num = start_col + k;
                            let insert_at = tbl.rows[rr].cells.partition_point(|c| c.col < c_num);
                            tbl.rows[rr]
                                .cells
                                .insert(insert_at, TableCell::simple(c_num, rr as u16, each_w, ""));
                        }
                    }
                }
            } else {
                // Subdivide a 1x1 cell horizontally/vertically.
                if want_cols > 1 {
                    let start_col = tbl.rows[target_r].cells[pos].col;
                    let each_w = HwpUnit::new(
                        tbl.rows[target_r].cells[pos].width.raw() / i32::from(want_cols),
                    );
                    tbl.rows[target_r].cells[pos].width = each_w;
                    for k in 1..want_cols {
                        tbl.rows[target_r].cells.insert(
                            pos + usize::from(k),
                            TableCell::simple(start_col + k, target_r as u16, each_w, ""),
                        );
                    }
                    // Expand col_span on unaffected rows to keep rectangular column count consistent.
                    for (ri, r_obj) in tbl.rows.iter_mut().enumerate() {
                        if ri != target_r
                            && let Some(c) = r_obj.cells.iter_mut().find(|c| c.col == start_col)
                        {
                            c.col_span += want_cols - 1;
                        }
                    }
                    tbl.col_count += want_cols - 1;
                }
                if want_rows > 1 {
                    let each_h = HwpUnit::new(
                        tbl.rows[target_r].cells[pos].height.raw() / i32::from(want_rows),
                    );
                    tbl.rows[target_r].cells[pos].height = each_h;
                    let col_w = tbl.rows[target_r].cells[pos].width;
                    let start_col = tbl.rows[target_r].cells[pos].col;
                    for k in 1..want_rows {
                        let new_cell = TableCell::simple(
                            start_col,
                            (target_r + usize::from(k)) as u16,
                            col_w,
                            "",
                        );
                        tbl.rows.insert(
                            target_r + usize::from(k),
                            TableRow {
                                cells: vec![new_cell],
                            },
                        );
                    }
                    tbl.row_count = tbl.rows.len() as u16;
                }
            }
            reindex_table(tbl);
            Ok(())
        }
        EditCommand::SetTableColumnWidths {
            section,
            paragraph,
            table_index,
            widths_hu,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            if widths_hu.is_empty() {
                return Err(Hwp2xError::Command(
                    "Column widths cannot be empty".to_string(),
                ));
            }
            for row in &mut tbl.rows {
                for cell in &mut row.cells {
                    let c0 = usize::from(cell.col);
                    let span = usize::from(cell.col_span.max(1));
                    let sum: i32 = (c0..(c0 + span))
                        .map(|ci| widths_hu.get(ci).copied().unwrap_or(cell.width.raw()))
                        .sum();
                    if sum > 0 {
                        cell.width = HwpUnit::new(sum);
                    }
                }
            }
            let total: i32 = widths_hu.iter().copied().filter(|&w| w > 0).sum();
            if total > 0 {
                tbl.width = HwpUnit::new(total);
            }
            Ok(())
        }
        EditCommand::SetTableCellStyle {
            section,
            paragraph,
            table_index,
            row,
            col,
            vertical_align,
            is_header,
            margin_mm,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let cell = tbl
                .cell_mut(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?;
            if let Some(va) = vertical_align {
                cell.vertical_align = *va;
            }
            if let Some(hdr) = is_header {
                cell.is_header = *hdr;
            }
            if let Some(m) = margin_mm {
                let u = HwpUnit::from_mm(*m);
                cell.margin = Margins {
                    left: u,
                    right: u,
                    top: u,
                    bottom: u,
                };
            }
            Ok(())
        }
        EditCommand::SetTableCellBorder {
            section,
            paragraph,
            table_index,
            row,
            col,
            border_kind,
            width_mm,
            color,
        } => {
            let current_bf_id = get_table_mut(doc, *section, *paragraph, *table_index)?
                .cell(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?
                .border_fill_id;
            let mut bf = doc.doc_info.border_fill(current_bf_id);
            let edge = BorderEdge {
                kind: *border_kind,
                width: HwpUnit::from_mm(*width_mm),
                color: *color,
            };
            bf.left = edge;
            bf.right = edge;
            bf.top = edge;
            bf.bottom = edge;
            let new_bf_id = intern_border_fill(&mut doc.doc_info, bf);
            get_table_mut(doc, *section, *paragraph, *table_index)?
                .cell_mut(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?
                .border_fill_id = new_bf_id;
            Ok(())
        }
        EditCommand::SetTableCellShading {
            section,
            paragraph,
            table_index,
            row,
            col,
            background_color,
        } => {
            let current_bf_id = get_table_mut(doc, *section, *paragraph, *table_index)?
                .cell(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?
                .border_fill_id;
            let mut bf = doc.doc_info.border_fill(current_bf_id);
            bf.background_color = *background_color;
            let new_bf_id = intern_border_fill(&mut doc.doc_info, bf);
            get_table_mut(doc, *section, *paragraph, *table_index)?
                .cell_mut(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?
                .border_fill_id = new_bf_id;
            Ok(())
        }
        EditCommand::SetTableCellFormula {
            section,
            paragraph,
            table_index,
            row,
            col,
            formula,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            let cell = tbl
                .cell_mut(*row, *col)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Cell ({row},{col}) not found")))?;
            cell.formula = formula.clone();
            if formula.is_some() {
                table_calc::recalculate_table(tbl)?;
            }
            Ok(())
        }
        EditCommand::SetTableProperties {
            section,
            paragraph,
            table_index,
            repeat_header,
            page_break,
            cell_spacing_hu,
            treat_as_char,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            if let Some(rh) = repeat_header {
                tbl.repeat_header = *rh;
            }
            if let Some(pb) = page_break {
                tbl.page_break = *pb;
            }
            if let Some(cs) = cell_spacing_hu {
                tbl.cell_spacing = HwpUnit::new(*cs);
            }
            if let Some(tac) = treat_as_char {
                tbl.treat_as_char = *tac;
            }
            Ok(())
        }
        EditCommand::SplitTable {
            section,
            paragraph,
            table_index,
            at_row,
        } => {
            let tbl = get_table_mut(doc, *section, *paragraph, *table_index)?;
            if *at_row == 0 || *at_row >= tbl.rows.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Cannot split table at row {at_row}"
                )));
            }
            let tail_rows = tbl.rows.split_off(*at_row);
            tbl.row_count = tbl.rows.len() as u16;
            reindex_table(tbl);
            let mut second = tbl.clone();
            second.id = tbl.id.saturating_add(1000);
            second.rows = tail_rows;
            second.row_count = second.rows.len() as u16;
            reindex_table(&mut second);
            let sec = get_section_mut(doc, *section)?;
            sec.paragraphs
                .insert(*paragraph + 1, Paragraph::with_table(second));
            Ok(())
        }
        EditCommand::MergeTableWithNext {
            section,
            paragraph,
            table_index,
        } => {
            let sec = get_section_mut(doc, *section)?;
            if *paragraph + 1 >= sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidIndex(
                    "No following paragraph to merge table from".to_string(),
                ));
            }
            let next_rows: Vec<TableRow> = sec.paragraphs[*paragraph + 1]
                .tables()
                .next()
                .ok_or_else(|| {
                    Hwp2xError::Command("Next paragraph does not contain a table".to_string())
                })?
                .rows
                .clone();
            let tbl = sec.paragraphs[*paragraph]
                .tables_mut()
                .nth(*table_index)
                .ok_or_else(|| Hwp2xError::InvalidIndex("Table not found".to_string()))?;
            tbl.rows.extend(next_rows);
            tbl.row_count = tbl.rows.len() as u16;
            reindex_table(tbl);
            sec.paragraphs.remove(*paragraph + 1);
            Ok(())
        }
        EditCommand::ImportCsvToTable {
            section,
            paragraph_index,
            csv,
            has_header,
        } => {
            let parsed_rows = parse_csv_rows(csv);
            if parsed_rows.is_empty() {
                return Err(Hwp2xError::Command("CSV input is empty".to_string()));
            }
            let max_cols = parsed_rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
            let sec = get_section_mut(doc, *section)?;
            let width = sec.page_def.content_width();
            let id = (sec.paragraphs.len() as u32) + 1;
            let mut tbl = Table::new_grid(id, parsed_rows.len() as u16, max_cols as u16, width);
            for (ri, row_vals) in parsed_rows.iter().enumerate() {
                for (ci, val) in row_vals.iter().enumerate() {
                    if let Some(cell) = tbl.cell_mut(ri, ci) {
                        cell.is_header = *has_header && ri == 0;
                        if val.trim().starts_with('=') {
                            cell.formula = Some(val.trim().to_string());
                        } else {
                            cell.paragraphs = vec![Paragraph::from_text(val.trim())];
                        }
                    }
                }
            }
            table_calc::recalculate_table(&mut tbl)?;
            let pos = (*paragraph_index).min(sec.paragraphs.len());
            sec.paragraphs.insert(pos, Paragraph::with_table(tbl));
            Ok(())
        }

        // ── Pictures, Shapes, TextBoxes, Equations & Charts ──
        EditCommand::InsertPicture {
            section,
            paragraph,
            bytes,
            ext,
            width_mm,
            height_mm,
            wrap_mode,
            alt_text,
        } => {
            let bin_id = (doc.doc_info.bin_data.len() as u16) + 1;
            let clean_ext = ext.trim_start_matches('.').to_lowercase();
            doc.doc_info.bin_data.push(BinDataItem {
                id: bin_id,
                name: format!("BIN{bin_id:04}.{clean_ext}"),
                ext: clean_ext,
                data: bytes.clone(),
            });
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Picture(PictureObject {
                    bin_item_id: bin_id,
                    width: HwpUnit::from_mm(*width_mm),
                    height: HwpUnit::from_mm(*height_mm),
                    treat_as_char: matches!(wrap_mode, TextWrapMode::TopAndBottom),
                    wrap_mode: *wrap_mode,
                    alt_text: alt_text.clone(),
                }),
            ));
            Ok(())
        }
        EditCommand::UpdatePicture {
            section,
            paragraph,
            control_index,
            width_mm,
            height_mm,
            wrap_mode,
            alt_text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let pic = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Picture(p)) => Some(p),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Picture {control_index} not found"))
                })?;
            if let Some(w) = width_mm {
                pic.width = HwpUnit::from_mm(*w);
            }
            if let Some(h) = height_mm {
                pic.height = HwpUnit::from_mm(*h);
            }
            if let Some(wm) = wrap_mode {
                pic.wrap_mode = *wm;
            }
            if let Some(alt) = alt_text {
                pic.alt_text = alt.clone();
            }
            Ok(())
        }
        EditCommand::DeletePicture {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(doc, *section, *paragraph, *control_index, |c| {
            matches!(c, InlineControl::Picture(_))
        }),
        EditCommand::InsertShape {
            section,
            paragraph,
            kind,
            width_mm,
            height_mm,
            stroke_color,
            fill_color,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let shape = ShapeObject {
                kind: *kind,
                width: HwpUnit::from_mm(*width_mm),
                height: HwpUnit::from_mm(*height_mm),
                stroke_color: *stroke_color,
                fill_color: *fill_color,
                paragraphs: text
                    .as_ref()
                    .map(|t| vec![Paragraph::from_text(t)])
                    .unwrap_or_default(),
                ..ShapeObject::default()
            };
            para.runs
                .push(Run::control(0, InlineControl::Shape(Box::new(shape))));
            Ok(())
        }
        EditCommand::UpdateShape {
            section,
            paragraph,
            control_index,
            width_mm,
            height_mm,
            stroke_color,
            fill_color,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let sh = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Shape(s)) => Some(s.as_mut()),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Shape {control_index} not found"))
                })?;
            if let Some(w) = width_mm {
                sh.width = HwpUnit::from_mm(*w);
            }
            if let Some(h) = height_mm {
                sh.height = HwpUnit::from_mm(*h);
            }
            if let Some(sc) = stroke_color {
                sh.stroke_color = *sc;
            }
            if let Some(fc) = fill_color {
                sh.fill_color = *fc;
            }
            Ok(())
        }
        EditCommand::DeleteShape {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(doc, *section, *paragraph, *control_index, |c| {
            matches!(c, InlineControl::Shape(_))
        }),
        EditCommand::InsertTextBox {
            section,
            paragraph,
            width_mm,
            height_mm,
            border_fill_id,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let tb = TextBoxObject {
                width: HwpUnit::from_mm(*width_mm),
                height: HwpUnit::from_mm(*height_mm),
                border_fill_id: *border_fill_id,
                treat_as_char: true,
                wrap_mode: TextWrapMode::TopAndBottom,
                paragraphs: vec![Paragraph::from_text(text)],
            };
            para.runs
                .push(Run::control(0, InlineControl::TextBox(Box::new(tb))));
            Ok(())
        }
        EditCommand::UpdateTextBox {
            section,
            paragraph,
            control_index,
            width_mm,
            height_mm,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let tb = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::TextBox(t)) => Some(t.as_mut()),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("TextBox {control_index} not found"))
                })?;
            if let Some(w) = width_mm {
                tb.width = HwpUnit::from_mm(*w);
            }
            if let Some(h) = height_mm {
                tb.height = HwpUnit::from_mm(*h);
            }
            if let Some(t) = text {
                tb.paragraphs = vec![Paragraph::from_text(t)];
            }
            Ok(())
        }
        EditCommand::DeleteTextBox {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(doc, *section, *paragraph, *control_index, |c| {
            matches!(c, InlineControl::TextBox(_))
        }),
        EditCommand::UpdateEquation {
            section,
            paragraph,
            control_index,
            script,
            base_size_pt,
            color,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let eq = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Equation(e)) => Some(e),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Equation {control_index} not found"))
                })?;
            eq.script = script.clone();
            if let Some(pt) = base_size_pt {
                eq.base_size = HwpUnit::from_pt(*pt);
            }
            if let Some(c) = color {
                eq.color = *c;
            }
            Ok(())
        }
        EditCommand::DeleteEquation {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(doc, *section, *paragraph, *control_index, |c| {
            matches!(c, InlineControl::Equation(_))
        }),
        EditCommand::InsertChart {
            section,
            paragraph,
            title,
            kind,
            categories,
            series,
            width_mm,
            height_mm,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let ch = ChartObject {
                title: title.clone(),
                kind: *kind,
                categories: categories.clone(),
                series: series.clone(),
                width: HwpUnit::from_mm(*width_mm),
                height: HwpUnit::from_mm(*height_mm),
            };
            para.runs
                .push(Run::control(0, InlineControl::Chart(Box::new(ch))));
            Ok(())
        }
        EditCommand::UpdateChart {
            section,
            paragraph,
            control_index,
            title,
            categories,
            series,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let ch = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Chart(c)) => Some(c.as_mut()),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Chart {control_index} not found"))
                })?;
            if let Some(t) = title {
                ch.title = t.clone();
            }
            if let Some(cats) = categories {
                ch.categories = cats.clone();
            }
            if let Some(sers) = series {
                ch.series = sers.clone();
            }
            Ok(())
        }
        EditCommand::DeleteChart {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(doc, *section, *paragraph, *control_index, |c| {
            matches!(c, InlineControl::Chart(_))
        }),

        // ── Notes, Headers/Footers & Page Setup ──
        EditCommand::InsertFootnote {
            section,
            paragraph,
            text,
        } => {
            let num = next_note_number(doc, false);
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number: num,
                    is_endnote: false,
                    paragraphs: vec![Paragraph::from_text(text)],
                })),
            ));
            Ok(())
        }
        EditCommand::InsertEndnote {
            section,
            paragraph,
            text,
        } => {
            let num = next_note_number(doc, true);
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number: num,
                    is_endnote: true,
                    paragraphs: vec![Paragraph::from_text(text)],
                })),
            ));
            Ok(())
        }
        EditCommand::UpdateNote {
            section,
            paragraph,
            control_index,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let note = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Footnote(f)) => Some(f.as_mut()),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Note {control_index} not found"))
                })?;
            note.paragraphs = vec![Paragraph::from_text(text)];
            Ok(())
        }
        EditCommand::DeleteNote {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(doc, *section, *paragraph, *control_index, |c| {
            matches!(c, InlineControl::Footnote(_))
        }),
        EditCommand::SetHeader {
            section,
            target,
            text,
        } => {
            let sec = get_section_mut(doc, *section)?;
            if let Some(existing) = sec.headers.iter_mut().find(|h| h.target == *target) {
                existing.paragraphs = vec![Paragraph::from_text(text)];
            } else {
                sec.headers.push(HeaderFooter {
                    is_footer: false,
                    target: *target,
                    paragraphs: vec![Paragraph::from_text(text)],
                });
            }
            Ok(())
        }
        EditCommand::DeleteHeader { section, index } => {
            let sec = get_section_mut(doc, *section)?;
            if *index >= sec.headers.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Header {index} not found"
                )));
            }
            sec.headers.remove(*index);
            Ok(())
        }
        EditCommand::SetFooter {
            section,
            target,
            text,
        } => {
            let sec = get_section_mut(doc, *section)?;
            if let Some(existing) = sec.footers.iter_mut().find(|f| f.target == *target) {
                existing.paragraphs = vec![Paragraph::from_text(text)];
            } else {
                sec.footers.push(HeaderFooter {
                    is_footer: true,
                    target: *target,
                    paragraphs: vec![Paragraph::from_text(text)],
                });
            }
            Ok(())
        }
        EditCommand::DeleteFooter { section, index } => {
            let sec = get_section_mut(doc, *section)?;
            if *index >= sec.footers.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Footer {index} not found"
                )));
            }
            sec.footers.remove(*index);
            Ok(())
        }
        EditCommand::SetPageSetup {
            section,
            width_mm,
            height_mm,
            landscape,
            margin_left_mm,
            margin_right_mm,
            margin_top_mm,
            margin_bottom_mm,
            columns,
        } => {
            let sec = get_section_mut(doc, *section)?;
            if let Some(w) = width_mm {
                sec.page_def.width = HwpUnit::from_mm(*w);
            }
            if let Some(h) = height_mm {
                sec.page_def.height = HwpUnit::from_mm(*h);
            }
            if let Some(land) = landscape {
                sec.page_def.landscape = *land;
            }
            if let Some(l) = margin_left_mm {
                sec.page_def.margins.left = HwpUnit::from_mm(*l);
            }
            if let Some(r) = margin_right_mm {
                sec.page_def.margins.right = HwpUnit::from_mm(*r);
            }
            if let Some(t) = margin_top_mm {
                sec.page_def.margins.top = HwpUnit::from_mm(*t);
            }
            if let Some(b) = margin_bottom_mm {
                sec.page_def.margins.bottom = HwpUnit::from_mm(*b);
            }
            if let Some(cols) = columns {
                sec.column_def.count = (*cols).max(1);
            }
            Ok(())
        }

        // ── Fields, Hyperlinks, Bookmarks, Memos & Track Changes ──
        EditCommand::InsertField {
            section,
            paragraph,
            kind,
            name,
            command,
            instruction,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: kind.clone(),
                    name: name.clone(),
                    command: command.clone(),
                    instruction: instruction.clone(),
                    text: text.clone(),
                }),
            ));
            Ok(())
        }
        EditCommand::DeleteField { name } => {
            let mut removed = 0usize;
            for sec in &mut doc.sections {
                for p in &mut sec.paragraphs {
                    removed += remove_named_field_in_para(p, name);
                }
            }
            if removed == 0 {
                return Err(Hwp2xError::Command(format!("Field '{name}' not found")));
            }
            Ok(())
        }
        EditCommand::FillFields { values } => {
            for (name, val) in values {
                put_field_text_everywhere(doc, name, val);
            }
            Ok(())
        }
        EditCommand::InsertHyperlink {
            section,
            paragraph,
            url,
            display_text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::Hyperlink,
                    name: url.clone(),
                    command: url.clone(),
                    instruction: String::new(),
                    text: display_text.clone(),
                }),
            ));
            Ok(())
        }
        EditCommand::UpdateHyperlink {
            section,
            paragraph,
            control_index,
            url,
            display_text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let link = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Field(f)) if f.kind == FieldKind::Hyperlink => Some(f),
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| {
                    Hwp2xError::InvalidIndex(format!("Hyperlink {control_index} not found"))
                })?;
            link.name = url.clone();
            link.command = url.clone();
            if let Some(dt) = display_text {
                link.text = dt.clone();
            }
            Ok(())
        }
        EditCommand::DeleteHyperlink {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(
            doc,
            *section,
            *paragraph,
            *control_index,
            |c| matches!(c, InlineControl::Field(f) if f.kind == FieldKind::Hyperlink),
        ),
        EditCommand::InsertBookmark {
            section,
            paragraph,
            name,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::Bookmark,
                    name: name.clone(),
                    command: format!("bookmark:{name}"),
                    instruction: String::new(),
                    text: String::new(),
                }),
            ));
            Ok(())
        }
        EditCommand::DeleteBookmark { name } => {
            let mut removed = 0usize;
            for sec in &mut doc.sections {
                for p in &mut sec.paragraphs {
                    let before = p.runs.len();
                    p.runs.retain(|r| {
                        !matches!(
                            &r.control,
                            Some(InlineControl::Field(f))
                                if f.kind == FieldKind::Bookmark && f.name == *name
                        )
                    });
                    removed += before - p.runs.len();
                }
            }
            if removed == 0 {
                return Err(Hwp2xError::Command(format!("Bookmark '{name}' not found")));
            }
            Ok(())
        }
        EditCommand::InsertMemo {
            section,
            paragraph,
            author,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::Unknown("MEMO".to_string()),
                    name: format!("memo:{author}"),
                    command: author.clone(),
                    instruction: "memo".to_string(),
                    text: text.clone(),
                }),
            ));
            Ok(())
        }
        EditCommand::UpdateMemo {
            section,
            paragraph,
            control_index,
            text,
        } => {
            let para = get_para_mut(doc, *section, *paragraph)?;
            let memo = para
                .runs
                .iter_mut()
                .filter_map(|r| match &mut r.control {
                    Some(InlineControl::Field(f))
                        if matches!(&f.kind, FieldKind::Unknown(s) if s == "MEMO") =>
                    {
                        Some(f)
                    }
                    _ => None,
                })
                .nth(*control_index)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Memo {control_index} not found")))?;
            memo.text = text.clone();
            Ok(())
        }
        EditCommand::DeleteMemo {
            section,
            paragraph,
            control_index,
        } => remove_nth_control(
            doc,
            *section,
            *paragraph,
            *control_index,
            |c| matches!(c, InlineControl::Field(f) if matches!(&f.kind, FieldKind::Unknown(s) if s == "MEMO")),
        ),
        EditCommand::InsertTrackChange {
            section,
            paragraph,
            id,
            op,
            author,
            text,
        } => {
            let kind_tag = match op {
                TrackChangeOp::Insert => "TRACK_INSERT",
                TrackChangeOp::Delete => "TRACK_DELETE",
            };
            let para = get_para_mut(doc, *section, *paragraph)?;
            para.runs.push(Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::Unknown(kind_tag.to_string()),
                    name: format!("tc:{id}"),
                    command: author.clone(),
                    instruction: kind_tag.to_string(),
                    text: text.clone(),
                }),
            ));
            Ok(())
        }
        EditCommand::AcceptTrackChange { id } => {
            resolve_track_changes(doc, *id, true);
            Ok(())
        }
        EditCommand::RejectTrackChange { id } => {
            resolve_track_changes(doc, *id, false);
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Internal Helpers: Run Splitting, Interning, Table Reindexing, Track Changes
// ---------------------------------------------------------------------------

pub fn intern_font(doc_info: &mut crate::model::DocInfo, name: &str) -> u16 {
    if let Some(existing) = doc_info.fonts.iter().find(|f| f.name == name) {
        return existing.id;
    }
    let id = doc_info.fonts.len() as u16;
    doc_info.fonts.push(FontFace::new(id, name));
    id
}

pub fn intern_char_shape(doc_info: &mut crate::model::DocInfo, mut cs: CharShape) -> u16 {
    if let Some(existing) = doc_info.char_shapes.iter().find(|c| {
        let mut probe = (*c).clone();
        probe.id = cs.id;
        probe == cs
    }) {
        return existing.id;
    }
    let id = doc_info.char_shapes.len() as u16;
    cs.id = id;
    doc_info.char_shapes.push(cs);
    id
}

pub fn intern_para_shape(doc_info: &mut crate::model::DocInfo, mut ps: ParaShape) -> u16 {
    if let Some(existing) = doc_info.para_shapes.iter().find(|p| {
        let mut probe = (*p).clone();
        probe.id = ps.id;
        probe == ps
    }) {
        return existing.id;
    }
    let id = doc_info.para_shapes.len() as u16;
    ps.id = id;
    doc_info.para_shapes.push(ps);
    id
}

pub fn intern_border_fill(doc_info: &mut crate::model::DocInfo, mut bf: BorderFill) -> u16 {
    if let Some(existing) = doc_info.border_fills.iter().find(|b| {
        b.left == bf.left
            && b.right == bf.right
            && b.top == bf.top
            && b.bottom == bf.bottom
            && b.background_color == bf.background_color
    }) {
        return existing.id;
    }
    let id = doc_info.border_fills.len() as u16;
    bf.id = id;
    doc_info.border_fills.push(bf);
    id
}

fn apply_char_mods(cs: &mut CharShape, mods: &CharFormatMods, font_id: Option<u16>) {
    if let Some(b) = mods.bold {
        cs.bold = b;
    }
    if let Some(it) = mods.italic {
        cs.italic = it;
    }
    if let Some(u) = mods.underline {
        cs.underline = u;
    }
    if let Some(s) = mods.strikeout {
        cs.strikeout = s;
    }
    if let Some(sup) = mods.superscript {
        cs.superscript = sup;
        if sup {
            cs.subscript = false;
        }
    }
    if let Some(sub) = mods.subscript {
        cs.subscript = sub;
        if sub {
            cs.superscript = false;
        }
    }
    if let Some(fid) = font_id {
        cs.font_ids = [fid; 7];
    }
    if let Some(pt) = mods.font_size_pt {
        cs.base_size = HwpUnit::from_pt(pt.max(1.0));
    }
    if let Some(col) = mods.text_color {
        cs.text_color = col;
    }
    if let Some(sh) = mods.shade_color {
        cs.shade_color = sh;
    }
}

fn insert_text_preserving_runs(para: &mut Paragraph, char_offset: usize, text: &str) {
    if text.is_empty() {
        return;
    }
    let (mut left, right) = split_runs_at_char(&para.runs, char_offset);
    let cs = left
        .last()
        .or_else(|| right.first())
        .map(|r| r.char_shape_id)
        .unwrap_or(0);
    left.push(Run::text(cs, text));
    left.extend(right);
    coalesce_text_runs(&mut left);
    para.runs = left;
    para.line_segs.clear();
}

fn delete_text_preserving_runs(para: &mut Paragraph, char_offset: usize, char_len: usize) {
    if char_len == 0 {
        return;
    }
    let (mut left, rest) = split_runs_at_char(&para.runs, char_offset);
    let (removed, right) = split_runs_at_char(&rest, char_len);
    // Preserve any non-text control runs that were not part of text deletion.
    for r in removed {
        if r.control.is_some() {
            left.push(r);
        }
    }
    left.extend(right);
    coalesce_text_runs(&mut left);
    para.runs = left;
    para.line_segs.clear();
}

fn split_runs_at_char(runs: &[Run], char_offset: usize) -> (Vec<Run>, Vec<Run>) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut cursor = 0usize;
    let mut split_done = false;

    for run in runs {
        if split_done {
            right.push(run.clone());
            continue;
        }
        if run.control.is_some() && run.text.is_empty() {
            if cursor >= char_offset {
                split_done = true;
                right.push(run.clone());
            } else {
                left.push(run.clone());
            }
            continue;
        }
        let len = run.text.chars().count();
        if cursor + len <= char_offset {
            left.push(run.clone());
            cursor += len;
        } else if cursor >= char_offset {
            split_done = true;
            right.push(run.clone());
        } else {
            let local = char_offset - cursor;
            let byte_idx = run
                .text
                .char_indices()
                .nth(local)
                .map(|(b, _)| b)
                .unwrap_or(run.text.len());
            let l_txt = &run.text[..byte_idx];
            let r_txt = &run.text[byte_idx..];
            if !l_txt.is_empty() {
                left.push(Run::text(run.char_shape_id, l_txt));
            }
            if !r_txt.is_empty() || run.control.is_some() {
                right.push(Run {
                    char_shape_id: run.char_shape_id,
                    text: r_txt.to_string(),
                    control: run.control.clone(),
                });
            }
            split_done = true;
        }
    }

    (left, right)
}

fn coalesce_text_runs(runs: &mut Vec<Run>) {
    let mut out: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        if run.control.is_none() && run.text.is_empty() {
            continue;
        }
        if run.control.is_none()
            && let Some(prev) = out.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == run.char_shape_id
        {
            prev.text.push_str(&run.text);
            continue;
        }
        out.push(run);
    }
    *runs = out;
}

fn replace_all_in_para(p: &mut Paragraph, pattern: &str, replacement: &str, case_sensitive: bool) {
    for run in &mut p.runs {
        if !run.text.is_empty() {
            run.text = replace_string(&run.text, pattern, replacement, case_sensitive);
        }
        if let Some(ctrl) = &mut run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    for row in &mut tbl.rows {
                        for cell in &mut row.cells {
                            for cp in &mut cell.paragraphs {
                                replace_all_in_para(cp, pattern, replacement, case_sensitive);
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for cp in &mut tb.paragraphs {
                        replace_all_in_para(cp, pattern, replacement, case_sensitive);
                    }
                }
                InlineControl::Shape(sh) => {
                    for cp in &mut sh.paragraphs {
                        replace_all_in_para(cp, pattern, replacement, case_sensitive);
                    }
                }
                InlineControl::Footnote(f) => {
                    for cp in &mut f.paragraphs {
                        replace_all_in_para(cp, pattern, replacement, case_sensitive);
                    }
                }
                InlineControl::Field(f) => {
                    f.text = replace_string(&f.text, pattern, replacement, case_sensitive);
                }
                _ => {}
            }
        }
    }
}

fn replace_string(
    haystack: &str,
    pattern: &str,
    replacement: &str,
    case_sensitive: bool,
) -> String {
    if case_sensitive {
        return haystack.replace(pattern, replacement);
    }
    let hay_chars: Vec<char> = haystack.chars().collect();
    let pat_lower: Vec<char> = pattern.to_lowercase().chars().collect();
    let hay_lower: Vec<char> = haystack.to_lowercase().chars().collect();
    if pat_lower.is_empty() || hay_lower.len() != hay_chars.len() {
        return haystack.replace(pattern, replacement);
    }
    let mut out = String::new();
    let mut i = 0;
    while i < hay_chars.len() {
        if i + pat_lower.len() <= hay_lower.len()
            && hay_lower[i..i + pat_lower.len()] == pat_lower[..]
        {
            out.push_str(replacement);
            i += pat_lower.len();
        } else {
            out.push(hay_chars[i]);
            i += 1;
        }
    }
    out
}

fn recalc_tables_in_para(p: &mut Paragraph) -> Result<()> {
    for run in &mut p.runs {
        if let Some(InlineControl::Table(tbl)) = &mut run.control {
            for row in &mut tbl.rows {
                for cell in &mut row.cells {
                    for cp in &mut cell.paragraphs {
                        recalc_tables_in_para(cp)?;
                    }
                }
            }
            table_calc::recalculate_table(tbl)?;
        }
    }
    Ok(())
}

fn put_field_text_everywhere(doc: &mut Document, name: &str, text: &str) -> usize {
    let mut updated = 0usize;
    for sec in &mut doc.sections {
        for p in &mut sec.paragraphs {
            updated += fill_field_in_para(p, name, text);
        }
        for h in &mut sec.headers {
            for p in &mut h.paragraphs {
                updated += fill_field_in_para(p, name, text);
            }
        }
        for f in &mut sec.footers {
            for p in &mut f.paragraphs {
                updated += fill_field_in_para(p, name, text);
            }
        }
    }
    updated
}

fn fill_field_in_para(p: &mut Paragraph, name: &str, text: &str) -> usize {
    let mut count = 0;
    for run in &mut p.runs {
        match &mut run.control {
            Some(InlineControl::Field(f)) if f.name == name || f.command == name => {
                f.text = text.to_string();
                count += 1;
            }
            Some(InlineControl::Table(tbl)) => {
                for row in &mut tbl.rows {
                    for cell in &mut row.cells {
                        for cp in &mut cell.paragraphs {
                            count += fill_field_in_para(cp, name, text);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    count
}

fn remove_named_field_in_para(p: &mut Paragraph, name: &str) -> usize {
    let mut removed = 0usize;
    let before = p.runs.len();
    p.runs.retain(|r| {
        !matches!(
            &r.control,
            Some(InlineControl::Field(f)) if f.name == name || f.command == name
        )
    });
    removed += before - p.runs.len();
    for run in &mut p.runs {
        if let Some(InlineControl::Table(tbl)) = &mut run.control {
            for row in &mut tbl.rows {
                for cell in &mut row.cells {
                    for cp in &mut cell.paragraphs {
                        removed += remove_named_field_in_para(cp, name);
                    }
                }
            }
        }
    }
    removed
}

fn resolve_track_changes(doc: &mut Document, target_id: Option<u32>, accept: bool) {
    let target_name = target_id.map(|id| format!("tc:{id}"));
    for sec in &mut doc.sections {
        for p in &mut sec.paragraphs {
            resolve_track_changes_in_para(p, target_name.as_deref(), accept);
        }
    }
}

fn resolve_track_changes_in_para(p: &mut Paragraph, target_name: Option<&str>, accept: bool) {
    let mut new_runs = Vec::with_capacity(p.runs.len());
    for run in p.runs.drain(..) {
        match &run.control {
            Some(InlineControl::Field(f))
                if matches!(
                    &f.kind,
                    FieldKind::Unknown(tag)
                        if tag == "TRACK_INSERT" || tag == "TRACK_DELETE"
                ) =>
            {
                let matches_id = target_name.is_none_or(|tn| f.name == tn);
                if !matches_id {
                    new_runs.push(run);
                    continue;
                }
                let is_insert = matches!(&f.kind, FieldKind::Unknown(t) if t == "TRACK_INSERT");
                let keep_text = (is_insert && accept) || (!is_insert && !accept);
                if keep_text && !f.text.is_empty() {
                    new_runs.push(Run::text(run.char_shape_id, f.text.clone()));
                }
            }
            _ => new_runs.push(run),
        }
    }
    coalesce_text_runs(&mut new_runs);
    p.runs = new_runs;
}

fn next_note_number(doc: &Document, is_endnote: bool) -> u16 {
    let mut count = 0u16;
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            for r in &p.runs {
                if let Some(InlineControl::Footnote(f)) = &r.control
                    && f.is_endnote == is_endnote
                {
                    count = count.saturating_add(1);
                }
            }
        }
    }
    count + 1
}

fn remove_nth_control<F>(
    doc: &mut Document,
    section: usize,
    paragraph: usize,
    control_index: usize,
    pred: F,
) -> Result<()>
where
    F: Fn(&InlineControl) -> bool,
{
    let para = get_para_mut(doc, section, paragraph)?;
    let mut seen = 0usize;
    let mut target_run_idx = None;
    for (idx, run) in para.runs.iter().enumerate() {
        if let Some(ctrl) = &run.control
            && pred(ctrl)
        {
            if seen == control_index {
                target_run_idx = Some(idx);
                break;
            }
            seen += 1;
        }
    }
    let idx = target_run_idx
        .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Control {control_index} not found")))?;
    para.runs.remove(idx);
    Ok(())
}

fn get_section_mut(doc: &mut Document, section: usize) -> Result<&mut Section> {
    doc.sections
        .get_mut(section)
        .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Section {section} not found")))
}

fn get_para_mut(doc: &mut Document, section: usize, paragraph: usize) -> Result<&mut Paragraph> {
    doc.sections
        .get_mut(section)
        .and_then(|s| s.paragraphs.get_mut(paragraph))
        .ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("Paragraph s{section}:p{paragraph} not found"))
        })
}

fn get_table_mut(
    doc: &mut Document,
    section: usize,
    paragraph: usize,
    table_index: usize,
) -> Result<&mut Table> {
    let para = get_para_mut(doc, section, paragraph)?;
    para.tables_mut().nth(table_index).ok_or_else(|| {
        Hwp2xError::InvalidIndex(format!(
            "Table {table_index} in s{section}:p{paragraph} not found"
        ))
    })
}

fn reindex_table(tbl: &mut Table) {
    let total_cols = usize::from(tbl.col_count.max(1));
    let mut occupied: Vec<Vec<bool>> = vec![vec![false; total_cols]; tbl.rows.len()];
    for (r_idx, row) in tbl.rows.iter_mut().enumerate() {
        let mut c_cursor = 0usize;
        for cell in &mut row.cells {
            while c_cursor < total_cols && occupied[r_idx][c_cursor] {
                c_cursor += 1;
            }
            cell.row = r_idx as u16;
            cell.col = c_cursor as u16;
            let rs = usize::from(cell.row_span.max(1));
            let cs = usize::from(cell.col_span.max(1));
            for dr in 0..rs {
                for dc in 0..cs {
                    if r_idx + dr < occupied.len() && c_cursor + dc < total_cols {
                        occupied[r_idx + dr][c_cursor + dc] = true;
                    }
                }
            }
            c_cursor += cs;
        }
    }
}

fn parse_csv_rows(csv: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for line in csv.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut cells = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if in_quotes {
                if c == '"' {
                    if i + 1 < chars.len() && chars[i + 1] == '"' {
                        cur.push('"');
                        i += 2;
                    } else {
                        in_quotes = false;
                        i += 1;
                    }
                } else {
                    cur.push(c);
                    i += 1;
                }
            } else if c == '"' {
                in_quotes = true;
                i += 1;
            } else if c == ',' {
                cells.push(cur.clone());
                cur.clear();
                i += 1;
            } else {
                cur.push(c);
                i += 1;
            }
        }
        cells.push(cur);
        rows.push(cells);
    }
    rows
}

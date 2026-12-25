//! Smart Structural Editing Semantics (`SmartEnter`, `SmartBackspace`, `SmartDelete`,
//! `SmartTab`, `SmartShiftTab`) and the Stateful [`EditorSession`] Facade.
//!
//! Every persistent mutation executes as a single atomic Undoable [`DocumentCore`] transaction
//! while maintaining `EditorSelection`, [`ImeSession`], sticky `preferred_x_pt`, 256×256
//! dirty-tile bitmasks, and [`EditorEvent`] telemetry.

use crate::document_core::DocumentCore;
use crate::document_core::editor::clipboard::{
    ClipboardOptions, ClipboardPayload, PasteMode, PasteResult, copy_selection, paste_clipboard,
    replace_leaf_para_index,
};
use crate::document_core::editor::cursor::{
    EditorPosition, HorizontalDir, NodePath, SnapDirection, TextCoordinateMap, VerticalDir,
    WrappedLineSpan, editable_text, move_caret_horizontal, move_caret_vertical, resolve_paragraph,
    resolve_paragraph_list_mut, resolve_paragraph_mut,
};
use crate::document_core::editor::ime::{
    ImeCandidateRect, ImeClause, ImeCommitResult, ImePreviewOverlay, ImeSession, ImeUndoPolicy,
    dirty_region_for_path,
};
use crate::document_core::editor::render_queries::{
    DirtyTileMaskReport, ObjectBounds, ObjectHandles, SceneHitTest, ViewportState,
    VisiblePageWindow, build_dirty_tile_report, compute_object_handles, hit_test_scene,
    page_tile_grid_dims, visible_pages_with_state,
};
use crate::document_core::editor::selection::{
    CellOwnershipGrid, EditorSelection, TableAddress, TableCellRange,
};
use crate::document_core::editor::stats::{
    DocumentStats, TocEntry, detect_heading_level, query_document_stats, query_live_toc,
};
use crate::document_core::layout_cache::DirtyRegion;
use crate::document_core::table_calc;
use crate::error::{Hwp2xError, Result};
use crate::model::{
    DocInfo, Document, HeadingKind, InlineControl, ParaShape, Paragraph, Run, Table, TableCell,
    TableRow,
};
use crate::paint::tiles::TileMask;
use crate::units::{HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default horizontal indent / outdent step (40pt = 4000 HWPUNIT).
pub const DEFAULT_INDENT_STEP_HU: i32 = 4000;

/// Behavioral configuration for [`EditorSession`] and smart structural commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorConfig {
    /// Step caret into an inline table when pressing `Right` right before it.
    pub step_into_tables: bool,
    /// When pressing `Backspace` on an empty paragraph immediately after an empty table,
    /// allow deleting the empty table (non-empty tables are always boundary-protected!).
    pub allow_empty_table_delete: bool,
    /// When pressing `Shift+Tab` on a level-0 list item at offset 0, exit list mode.
    pub shift_tab_exits_list_at_zero: bool,
    /// Policy when `Undo` arrives during an active IME composition.
    pub ime_undo_policy: ImeUndoPolicy,
    /// Clipboard serialization and paste options.
    pub clipboard: ClipboardOptions,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            step_into_tables: true,
            allow_empty_table_delete: true,
            shift_tab_exits_list_at_zero: true,
            ime_undo_policy: ImeUndoPolicy::CancelPreeditOnly,
            clipboard: ClipboardOptions::default(),
        }
    }
}

/// High-level editor lifecycle & UI events emitted by [`EditorSession`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EditorEvent {
    SelectionChanged,
    DocumentMutated {
        revision: u64,
        label: String,
    },
    CompositionStarted {
        target: EditorPosition,
    },
    CompositionUpdated {
        preedit_text: String,
    },
    CompositionCommitted {
        committed_text: String,
        revision: u64,
    },
    CompositionCancelled,
    DirtyTilesUpdated {
        page_idx: usize,
        dirty_count: usize,
    },
}

// ---------------------------------------------------------------------------
// Smart Structural Editing Free Functions
// ---------------------------------------------------------------------------

/// Context-aware `Enter` (`SmartEnter`):
/// - Heading at end -> inserts Normal body paragraph (resetting heading -> body!).
/// - Heading at offset 0 -> inserts blank Normal paragraph above and preserves heading.
/// - Empty list item -> exits list mode (`HeadingKind::None`) without adding a blank bullet.
/// - Non-empty list item -> splits and continues the same list.
/// - Inside table cell / header / footer / note / textbox -> splits sub-paragraph cleanly.
/// - Splits `Run` formatting cleanly across the break point.
pub fn handle_enter(
    core: &mut DocumentCore,
    selection: &EditorSelection,
    _config: &EditorConfig,
) -> Result<EditorSelection> {
    let target = selection.primary_position().ok_or_else(|| {
        Hwp2xError::Command("Cannot press Enter on an object selection".to_string())
    })?;
    let dirty = match &target.path {
        NodePath::Body { section, .. } => DirtyRegion::Section { section: *section },
        other => dirty_region_for_path(other),
    };
    let sel_clone = selection.clone();

    super::commit_editor_mutation(core, "SmartEnter", dirty, |doc| {
        let pos = delete_active_selection_if_non_empty(doc, &sel_clone, &target)?;

        // Inspect current paragraph metadata before mutating list.
        let para_snapshot = resolve_paragraph(doc, &pos.path).ok_or_else(|| {
            Hwp2xError::InvalidIndex("SmartEnter target paragraph missing".to_string())
        })?;
        let text = editable_text(para_snapshot);
        let map = TextCoordinateMap::build(&text);
        let offset = map.snap_utf8(pos.byte_offset, SnapDirection::Floor);
        let ps = doc.doc_info.para_shape(para_snapshot.para_shape_id);
        let is_heading = detect_heading_level(doc, para_snapshot).is_some();
        let is_list = matches!(ps.heading_kind, HeadingKind::Bullet | HeadingKind::Number);
        let is_anchor_only_object = text.is_empty()
            && para_snapshot.runs.iter().any(|r| {
                matches!(
                    r.control,
                    Some(
                        InlineControl::Table(_)
                            | InlineControl::Picture(_)
                            | InlineControl::Shape(_)
                            | InlineControl::Equation(_)
                    )
                )
            });

        // Case 1: Empty list item -> exit list instead of creating a second empty bullet!
        if is_list && text.is_empty() {
            let mut body_ps = ps.clone();
            if body_ps.heading_level > 0 {
                body_ps.heading_level -= 1;
                body_ps.margin_left =
                    HwpUnit::new((body_ps.margin_left.raw() - DEFAULT_INDENT_STEP_HU).max(0));
            } else {
                body_ps.heading_kind = HeadingKind::None;
                body_ps.heading_id = 0;
                body_ps.heading_level = 0;
                body_ps.margin_left = HwpUnit::ZERO;
            }
            let new_ps_id = intern_para_shape_in_doc(&mut doc.doc_info, body_ps);
            if let Some(p) = resolve_paragraph_mut(doc, &pos.path) {
                p.para_shape_id = new_ps_id;
            }
            return Ok(EditorSelection::Caret(EditorPosition::new(pos.path, 0)));
        }

        // Case 2: Anchor paragraph holding an inline Table/Picture/Shape with no text ->
        // insert clean normal-flow empty paragraph AFTER it rather than duplicating the object.
        if is_anchor_only_object {
            let (list, idx) = resolve_paragraph_list_mut(doc, &pos.path).ok_or_else(|| {
                Hwp2xError::InvalidIndex("SmartEnter container missing".to_string())
            })?;
            list.insert(idx + 1, Paragraph::default());
            let next_path = replace_leaf_para_index(&pos.path, idx + 1);
            return Ok(EditorSelection::Caret(EditorPosition::new(next_path, 0)));
        }

        // Case 3: Body heading at offset 0 (non-empty) -> insert blank Normal paragraph ABOVE
        // and keep the heading intact on `idx + 1`.
        if is_heading
            && matches!(pos.path, NodePath::Body { .. })
            && offset == 0
            && !text.is_empty()
        {
            let (list, idx) = resolve_paragraph_list_mut(doc, &pos.path).ok_or_else(|| {
                Hwp2xError::InvalidIndex("SmartEnter container missing".to_string())
            })?;
            list.insert(idx, Paragraph::default());
            let kept_heading_path = replace_leaf_para_index(&pos.path, idx + 1);
            return Ok(EditorSelection::Caret(EditorPosition::new(
                kept_heading_path,
                0,
            )));
        }

        // Case 4: Body heading at end -> insert Normal Body paragraph (`heading_kind = None`) after!
        if is_heading
            && matches!(pos.path, NodePath::Body { .. })
            && offset == text.len()
            && !text.is_empty()
        {
            let normal_ps_id = find_or_create_normal_body_para_shape(&mut doc.doc_info);
            let (list, idx) = resolve_paragraph_list_mut(doc, &pos.path).ok_or_else(|| {
                Hwp2xError::InvalidIndex("SmartEnter container missing".to_string())
            })?;
            let new_p = Paragraph {
                para_shape_id: normal_ps_id,
                style_id: 0,
                ..Paragraph::default()
            };
            list.insert(idx + 1, new_p);
            let next_path = replace_leaf_para_index(&pos.path, idx + 1);
            return Ok(EditorSelection::Caret(EditorPosition::new(next_path, 0)));
        }

        // Case 5: Standard split (Body normal, Body middle-of-heading, List continuation,
        // TableCell paragraph, HeaderFooter, Note, TextBox, ShapeText).
        let (list, idx) = resolve_paragraph_list_mut(doc, &pos.path)
            .ok_or_else(|| Hwp2xError::InvalidIndex("SmartEnter container missing".to_string()))?;
        let mut tail = super::split_paragraph_in_place(&mut list[idx], offset);
        tail.page_break = false;
        tail.column_break = false;
        list.insert(idx + 1, tail);

        let next_path = replace_leaf_para_index(&pos.path, idx + 1);
        Ok(EditorSelection::Caret(EditorPosition::new(next_path, 0)))
    })
}

/// Context-aware `Backspace` (`SmartBackspace`):
/// - Clears active `TableCellRange` or deletes active `TextRange`/`MultiRange`.
/// - Deletes 1 UAX #29 Extended Grapheme Cluster when `byte_offset > 0`.
/// - At `byte_offset == 0`: clears `page_break` first, unindents/exits list first,
///   protects table cell boundary (`cell_para == 0`), protects preceding body table
///   (while allowing deletion of an empty table when configured), or merges into previous paragraph.
pub fn handle_backspace(
    core: &mut DocumentCore,
    selection: &EditorSelection,
    config: &EditorConfig,
) -> Result<EditorSelection> {
    // Active rectangular table cell selection -> clear all covered cells without deleting table.
    if let EditorSelection::TableCellRange(cr) = selection {
        return clear_table_cell_range(core, cr);
    }
    let target = selection.primary_position().ok_or_else(|| {
        Hwp2xError::Command("Cannot Backspace on an object selection".to_string())
    })?;

    // Non-empty text/multi-range selection -> delete selection atomically.
    if !selection.is_collapsed_caret() {
        let sel_clone = selection.clone();
        return super::commit_editor_mutation(
            core,
            "SmartBackspaceSelection",
            DirtyRegion::Full,
            |doc| {
                let pos = delete_active_selection_if_non_empty(doc, &sel_clone, &target)?;
                Ok(EditorSelection::Caret(pos))
            },
        );
    }

    let para_ref = resolve_paragraph(core.document(), &target.path).ok_or_else(|| {
        Hwp2xError::InvalidIndex("SmartBackspace target paragraph missing".to_string())
    })?;
    let text = editable_text(para_ref);
    let map = TextCoordinateMap::build(&text);
    let offset = map.snap_utf8(target.byte_offset, SnapDirection::Floor);

    // Case 1: Offset > 0 -> delete 1 Extended Grapheme Cluster before caret!
    if offset > 0 {
        let prev_off = map.prev_grapheme_utf8(offset);
        let dirty = dirty_region_for_path(&target.path);
        let path_clone = target.path.clone();
        return super::commit_editor_mutation(core, "SmartBackspaceGrapheme", dirty, |doc| {
            let p = resolve_paragraph_mut(doc, &path_clone).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Backspace target paragraph missing".to_string())
            })?;
            super::delete_byte_range_in_paragraph(p, prev_off, offset);
            Ok(EditorSelection::Caret(EditorPosition::new(
                path_clone, prev_off,
            )))
        });
    }

    // Case 2: Offset == 0
    let ps = core.document().doc_info.para_shape(para_ref.para_shape_id);

    // 2a. Clear manual page break first without merging.
    if para_ref.page_break || ps.page_break_before {
        let dirty = DirtyRegion::Section {
            section: target.path.section_index(),
        };
        let path_clone = target.path.clone();
        return super::commit_editor_mutation(core, "SmartBackspaceClearPageBreak", dirty, |doc| {
            let mut updated_ps = doc
                .doc_info
                .para_shape(resolve_paragraph(doc, &path_clone).map_or(0, |p| p.para_shape_id));
            updated_ps.page_break_before = false;
            let new_ps_id = intern_para_shape_in_doc(&mut doc.doc_info, updated_ps);
            if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                p.page_break = false;
                p.para_shape_id = new_ps_id;
            }
            Ok(EditorSelection::Caret(EditorPosition::new(path_clone, 0)))
        });
    }

    // 2b. Unindent / exit list item before merging into previous paragraph!
    if ps.heading_kind != HeadingKind::None || ps.margin_left.raw() > 0 {
        let dirty = dirty_region_for_path(&target.path);
        let path_clone = target.path.clone();
        return super::commit_editor_mutation(core, "SmartBackspaceUnindent", dirty, |doc| {
            let mut next_ps = doc
                .doc_info
                .para_shape(resolve_paragraph(doc, &path_clone).map_or(0, |p| p.para_shape_id));
            if next_ps.heading_kind != HeadingKind::None {
                if next_ps.heading_level > 0 {
                    next_ps.heading_level -= 1;
                    next_ps.margin_left =
                        HwpUnit::new((next_ps.margin_left.raw() - DEFAULT_INDENT_STEP_HU).max(0));
                } else {
                    next_ps.heading_kind = HeadingKind::None;
                    next_ps.heading_id = 0;
                    next_ps.margin_left = HwpUnit::ZERO;
                }
            } else {
                next_ps.margin_left =
                    HwpUnit::new((next_ps.margin_left.raw() - DEFAULT_INDENT_STEP_HU).max(0));
            }
            let new_ps_id = intern_para_shape_in_doc(&mut doc.doc_info, next_ps);
            if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                p.para_shape_id = new_ps_id;
            }
            Ok(EditorSelection::Caret(EditorPosition::new(path_clone, 0)))
        });
    }

    // 2c. Inside TableCell / HeaderFooter / Note / TextBox / ShapeText
    match &target.path {
        NodePath::TableCell { cell_para, .. } if *cell_para == 0 => {
            // Strictly protect table cell boundary — never destroy cell structure!
            return Ok(EditorSelection::Caret(EditorPosition::new(
                target.path.clone(),
                0,
            )));
        }
        NodePath::HeaderFooter { paragraph: 0, .. }
        | NodePath::Note { note_para: 0, .. }
        | NodePath::TextBox { sub_para: 0, .. }
        | NodePath::ShapeText { sub_para: 0, .. }
        | NodePath::Caption { sub_para: 0, .. } => {
            return Ok(EditorSelection::Caret(EditorPosition::new(
                target.path.clone(),
                0,
            )));
        }
        NodePath::Body {
            section: 0,
            paragraph: 0,
        } => {
            return Ok(EditorSelection::Caret(EditorPosition::new(
                target.path.clone(),
                0,
            )));
        }
        NodePath::Body { section, paragraph } if *paragraph > 0 => {
            // Check if preceding body paragraph contains an inline Table!
            let table_info = {
                let prev_para = &core.document().sections[*section].paragraphs[paragraph - 1];
                prev_para.tables().next().map(|tbl| {
                    let is_empty = is_table_completely_empty(tbl);
                    let grid = CellOwnershipGrid::build(tbl);
                    let (last_r, last_c) = grid
                        .reading_order_anchors()
                        .last()
                        .copied()
                        .unwrap_or((0, 0));
                    let last_cell_para = tbl
                        .cell(last_r, last_c)
                        .map(|c| c.paragraphs.len().saturating_sub(1))
                        .unwrap_or(0);
                    let last_cell_len = tbl
                        .cell(last_r, last_c)
                        .and_then(|c| c.paragraphs.get(last_cell_para))
                        .map(|p| editable_text(p).len())
                        .unwrap_or(0);
                    (is_empty, last_r, last_c, last_cell_para, last_cell_len)
                })
            };
            if let Some((table_is_empty, last_r, last_c, last_cell_para, last_cell_len)) =
                table_info
            {
                if table_is_empty && text.is_empty() && config.allow_empty_table_delete {
                    let s = *section;
                    let p_idx = *paragraph;
                    return super::commit_editor_mutation(
                        core,
                        "SmartBackspaceDeleteEmptyTable",
                        DirtyRegion::Section { section: s },
                        |doc| {
                            doc.sections[s].paragraphs.remove(p_idx - 1);
                            if doc.sections[s].paragraphs.is_empty() {
                                doc.sections[s].paragraphs.push(Paragraph::default());
                            }
                            Ok(EditorSelection::Caret(EditorPosition::body(
                                s,
                                (p_idx - 1).min(doc.sections[s].paragraphs.len() - 1),
                                0,
                            )))
                        },
                    );
                }
                // Protect non-empty table boundary: move caret into the table's last cell!
                let into_cell = NodePath::table_cell(
                    *section,
                    paragraph - 1,
                    0,
                    last_r,
                    last_c,
                    last_cell_para,
                );
                return Ok(EditorSelection::Caret(EditorPosition::new(
                    into_cell,
                    last_cell_len,
                )));
            }
        }
        _ => {}
    }

    // 2d. Merge current paragraph into previous paragraph inside the same container!
    let dirty = match &target.path {
        NodePath::Body { section, .. } => DirtyRegion::Section { section: *section },
        other => dirty_region_for_path(other),
    };
    let path_clone = target.path.clone();

    super::commit_editor_mutation(core, "SmartBackspaceMerge", dirty, |doc| {
        let (list, idx) = resolve_paragraph_list_mut(doc, &path_clone)
            .ok_or_else(|| Hwp2xError::InvalidIndex("Merge container missing".to_string()))?;
        if idx == 0 {
            return Ok(EditorSelection::Caret(EditorPosition::new(path_clone, 0)));
        }
        let curr = list.remove(idx);
        let prev = &mut list[idx - 1];
        let prev_text = editable_text(prev);
        let join_offset = prev_text.len();
        if prev_text.is_empty() && prev.runs.is_empty() {
            prev.para_shape_id = curr.para_shape_id;
            prev.style_id = curr.style_id;
        }
        prev.runs.extend(curr.runs);
        super::coalesce_adjacent_text_runs(&mut prev.runs);

        let merged_path = replace_leaf_para_index(&path_clone, idx - 1);
        Ok(EditorSelection::Caret(EditorPosition::new(
            merged_path,
            join_offset,
        )))
    })
}

/// Context-aware `Delete` (`SmartDelete`):
/// - Clears active `TableCellRange` or deletes active `TextRange`/`MultiRange`.
/// - Deletes 1 UAX #29 Extended Grapheme Cluster after caret when `byte_offset < text.len()`.
/// - At paragraph end: merges next paragraph while protecting table/cell boundaries.
pub fn handle_delete(
    core: &mut DocumentCore,
    selection: &EditorSelection,
    _config: &EditorConfig,
) -> Result<EditorSelection> {
    if let EditorSelection::TableCellRange(cr) = selection {
        return clear_table_cell_range(core, cr);
    }
    let target = selection
        .primary_position()
        .ok_or_else(|| Hwp2xError::Command("Cannot Delete on an object selection".to_string()))?;

    if !selection.is_collapsed_caret() {
        let sel_clone = selection.clone();
        return super::commit_editor_mutation(
            core,
            "SmartDeleteSelection",
            DirtyRegion::Full,
            |doc| {
                let pos = delete_active_selection_if_non_empty(doc, &sel_clone, &target)?;
                Ok(EditorSelection::Caret(pos))
            },
        );
    }

    let para_ref = resolve_paragraph(core.document(), &target.path).ok_or_else(|| {
        Hwp2xError::InvalidIndex("SmartDelete target paragraph missing".to_string())
    })?;
    let text = editable_text(para_ref);
    let map = TextCoordinateMap::build(&text);
    let offset = map.snap_utf8(target.byte_offset, SnapDirection::Floor);

    // Case 1: Delete 1 Extended Grapheme Cluster forward.
    if offset < map.utf8_len() {
        let next_off = map.next_grapheme_utf8(offset);
        let dirty = dirty_region_for_path(&target.path);
        let path_clone = target.path.clone();
        return super::commit_editor_mutation(core, "SmartDeleteGrapheme", dirty, |doc| {
            let p = resolve_paragraph_mut(doc, &path_clone).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Delete target paragraph missing".to_string())
            })?;
            super::delete_byte_range_in_paragraph(p, offset, next_off);
            Ok(EditorSelection::Caret(EditorPosition::new(
                path_clone, offset,
            )))
        });
    }

    // Case 2: At end of paragraph -> merge next paragraph inside the same container
    // (never crossing a table cell boundary or destroying a following table!).
    if let NodePath::Body { section, paragraph } = target.path {
        let sec = &core.document().sections[section];
        if paragraph + 1 >= sec.paragraphs.len() {
            return Ok(EditorSelection::Caret(EditorPosition::new(
                target.path.clone(),
                offset,
            )));
        }
        let next_has_table = sec.paragraphs[paragraph + 1].tables().next().is_some();
        if next_has_table {
            if text.is_empty() && para_ref.runs.is_empty() {
                // Empty leading paragraph before a table can be deleted cleanly.
                return super::commit_editor_mutation(
                    core,
                    "SmartDeleteEmptyBeforeTable",
                    DirtyRegion::Section { section },
                    |doc| {
                        doc.sections[section].paragraphs.remove(paragraph);
                        Ok(EditorSelection::Caret(EditorPosition::body(
                            section, paragraph, 0,
                        )))
                    },
                );
            }
            // Non-empty paragraph before table -> protect table boundary!
            return Ok(EditorSelection::Caret(EditorPosition::new(
                target.path.clone(),
                offset,
            )));
        }
    }

    let dirty = match &target.path {
        NodePath::Body { section, .. } => DirtyRegion::Section { section: *section },
        other => dirty_region_for_path(other),
    };
    let path_clone = target.path.clone();

    super::commit_editor_mutation(core, "SmartDeleteMergeNext", dirty, |doc| {
        let (list, idx) = resolve_paragraph_list_mut(doc, &path_clone).ok_or_else(|| {
            Hwp2xError::InvalidIndex("Delete merge container missing".to_string())
        })?;
        if idx + 1 >= list.len() {
            // Protects last paragraph of a TableCell / container!
            return Ok(EditorSelection::Caret(EditorPosition::new(
                path_clone, offset,
            )));
        }
        let next = list.remove(idx + 1);
        list[idx].runs.extend(next.runs);
        super::coalesce_adjacent_text_runs(&mut list[idx].runs);
        Ok(EditorSelection::Caret(EditorPosition::new(
            path_clone, offset,
        )))
    })
}

/// Context-aware `Tab` (`SmartTab`):
/// - Inside a table cell: advances to the next logical cell in reading order (skipping merged shadows),
///   and **auto-appends a cloned new row** + recalculates formulas when pressed in the bottom-right cell!
/// - At offset 0 of a list item: indents list nesting level (`0..=9`).
/// - Otherwise: inserts an `InlineControl::Tab` at the caret.
pub fn handle_tab(
    core: &mut DocumentCore,
    selection: &EditorSelection,
    _config: &EditorConfig,
) -> Result<EditorSelection> {
    let target = selection.primary_position().ok_or_else(|| {
        Hwp2xError::Command("Cannot press Tab on an object selection".to_string())
    })?;

    // Case 1: Inside a Table Cell -> navigate cells or auto-append new row at bottom-right!
    if let Some((table_addr, cur_row, cur_col)) = TableAddress::from_cell_node_path(&target.path) {
        let table = table_addr
            .resolve(core.document())
            .ok_or_else(|| Hwp2xError::InvalidIndex("Table missing for SmartTab".to_string()))?;
        let grid = CellOwnershipGrid::build(table);
        if let Some((next_r, next_c)) = grid.next_cell_in_reading_order(cur_row, cur_col) {
            let next_path = table_addr.cell_node_path(next_r, next_c, 0);
            return Ok(EditorSelection::Caret(EditorPosition::new(next_path, 0)));
        }

        // Bottom-right cell edge case: auto-append a new row cloned from last row's column layout!
        let dirty = DirtyRegion::Paragraph {
            section: table_addr.section,
            paragraph: table_addr.paragraph,
        };
        let addr_clone = table_addr.clone();
        return super::commit_editor_mutation(core, "SmartTabAppendTableRow", dirty, |doc| {
            let tbl = addr_clone.resolve_mut(doc).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Table missing during row append".to_string())
            })?;
            let new_row_idx = tbl.rows.len();
            let new_row = clone_bottom_row_structure(tbl, new_row_idx as u16);
            tbl.rows.push(new_row);
            tbl.row_count = tbl.rows.len() as u16;

            // Recalculate formulas (e.g. `=SUM(ABOVE)`) on the updated table!
            let _ = table_calc::recalculate_table(tbl);

            let new_path = addr_clone.cell_node_path(new_row_idx, 0, 0);
            Ok(EditorSelection::Caret(EditorPosition::new(new_path, 0)))
        });
    }

    // Case 2: At offset 0 of a list item -> increase list nesting level `0..=9`!
    let para_ref = resolve_paragraph(core.document(), &target.path)
        .ok_or_else(|| Hwp2xError::InvalidIndex("SmartTab target paragraph missing".to_string()))?;
    let ps = core.document().doc_info.para_shape(para_ref.para_shape_id);
    if target.byte_offset == 0 && ps.heading_kind != HeadingKind::None {
        let dirty = dirty_region_for_path(&target.path);
        let path_clone = target.path.clone();
        return super::commit_editor_mutation(core, "SmartTabIndentList", dirty, |doc| {
            let cur_ps = doc
                .doc_info
                .para_shape(resolve_paragraph(doc, &path_clone).map_or(0, |p| p.para_shape_id));
            let mut next_ps = cur_ps;
            if next_ps.heading_level < 9 {
                next_ps.heading_level += 1;
                next_ps.margin_left =
                    HwpUnit::new(next_ps.margin_left.raw() + DEFAULT_INDENT_STEP_HU);
            }
            let new_ps_id = intern_para_shape_in_doc(&mut doc.doc_info, next_ps);
            if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                p.para_shape_id = new_ps_id;
            }
            Ok(EditorSelection::Caret(EditorPosition::new(path_clone, 0)))
        });
    }

    // Case 3: Normal paragraph -> insert literal Tab control at cursor.
    let dirty = dirty_region_for_path(&target.path);
    let sel_clone = selection.clone();
    super::commit_editor_mutation(core, "SmartTabInsert", dirty, |doc| {
        let pos = delete_active_selection_if_non_empty(doc, &sel_clone, &target)?;
        let cs_id = super::char_shape_at_position(doc, &pos);
        let p = resolve_paragraph_mut(doc, &pos.path)
            .ok_or_else(|| Hwp2xError::InvalidIndex("SmartTab target missing".to_string()))?;
        super::splice_runs_into_paragraph(
            p,
            pos.byte_offset,
            vec![Run::control(cs_id, InlineControl::Tab)],
        );
        Ok(EditorSelection::Caret(EditorPosition::new(
            pos.path,
            pos.byte_offset + 1,
        )))
    })
}

/// Context-aware `Shift+Tab` (`SmartShiftTab`):
/// - Inside a table cell: moves to the previous logical cell in reading order (stays at `(0,0)` if first).
/// - At offset 0 of a list item: decreases list nesting level (`0..=9`), optionally exiting at `0`.
/// - Otherwise: outdents paragraph `margin_left` by one tab stop if indented.
pub fn handle_shift_tab(
    core: &mut DocumentCore,
    selection: &EditorSelection,
    config: &EditorConfig,
) -> Result<EditorSelection> {
    let target = selection.primary_position().ok_or_else(|| {
        Hwp2xError::Command("Cannot press Shift+Tab on an object selection".to_string())
    })?;

    // Case 1: Inside Table Cell -> move to previous cell in reading order
    if let Some((table_addr, cur_row, cur_col)) = TableAddress::from_cell_node_path(&target.path) {
        let table = table_addr.resolve(core.document()).ok_or_else(|| {
            Hwp2xError::InvalidIndex("Table missing for SmartShiftTab".to_string())
        })?;
        let grid = CellOwnershipGrid::build(table);
        if let Some((prev_r, prev_c)) = grid.prev_cell_in_reading_order(cur_row, cur_col) {
            let prev_path = table_addr.cell_node_path(prev_r, prev_c, 0);
            return Ok(EditorSelection::Caret(EditorPosition::new(prev_path, 0)));
        }
        return Ok(EditorSelection::Caret(EditorPosition::new(
            table_addr.cell_node_path(0, 0, 0),
            0,
        )));
    }

    // Case 2: List item or indented paragraph -> outdent
    let para_ref = resolve_paragraph(core.document(), &target.path).ok_or_else(|| {
        Hwp2xError::InvalidIndex("SmartShiftTab target paragraph missing".to_string())
    })?;
    let ps = core.document().doc_info.para_shape(para_ref.para_shape_id);
    if ps.heading_kind != HeadingKind::None || ps.margin_left.raw() > 0 {
        let dirty = dirty_region_for_path(&target.path);
        let path_clone = target.path.clone();
        let exit_at_zero = config.shift_tab_exits_list_at_zero;
        return super::commit_editor_mutation(core, "SmartShiftTabOutdent", dirty, |doc| {
            let mut next_ps = doc
                .doc_info
                .para_shape(resolve_paragraph(doc, &path_clone).map_or(0, |p| p.para_shape_id));
            if next_ps.heading_kind != HeadingKind::None {
                if next_ps.heading_level > 0 {
                    next_ps.heading_level -= 1;
                    next_ps.margin_left =
                        HwpUnit::new((next_ps.margin_left.raw() - DEFAULT_INDENT_STEP_HU).max(0));
                } else if exit_at_zero {
                    next_ps.heading_kind = HeadingKind::None;
                    next_ps.heading_id = 0;
                    next_ps.margin_left = HwpUnit::ZERO;
                }
            } else {
                next_ps.margin_left =
                    HwpUnit::new((next_ps.margin_left.raw() - DEFAULT_INDENT_STEP_HU).max(0));
            }
            let new_ps_id = intern_para_shape_in_doc(&mut doc.doc_info, next_ps);
            if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                p.para_shape_id = new_ps_id;
            }
            Ok(EditorSelection::Caret(EditorPosition::new(
                path_clone,
                target.byte_offset,
            )))
        });
    }

    Ok(selection.clone())
}

// ---------------------------------------------------------------------------
// Stateful `EditorSession` WYSIWYG Facade
// ---------------------------------------------------------------------------

/// Stateful WYSIWYG Editor Controller wrapping [`DocumentCore`], [`EditorSelection`],
/// [`ImeSession`], sticky `preferred_x_pt`, viewport state, 256×256 dirty-tile tracking,
/// floating scene objects, and clipboard history.
#[derive(Debug, Clone)]
pub struct EditorSession {
    pub core: DocumentCore,
    pub selection: EditorSelection,
    pub ime: ImeSession,
    pub config: EditorConfig,
    pub viewport: ViewportState,
    pub preferred_x_pt: Option<f64>,
    dirty_tiles: BTreeMap<usize, TileMask>,
    scene_objects: Vec<ObjectBounds>,
    clipboard_history: Vec<ClipboardPayload>,
    events: Vec<EditorEvent>,
    f5_tap_count: u8,
}

impl EditorSession {
    pub fn new(core: DocumentCore) -> Self {
        Self {
            core,
            selection: EditorSelection::default(),
            ime: ImeSession::new(),
            config: EditorConfig::default(),
            viewport: ViewportState::default(),
            preferred_x_pt: None,
            dirty_tiles: BTreeMap::new(),
            scene_objects: Vec::new(),
            clipboard_history: Vec::new(),
            events: Vec::new(),
            f5_tap_count: 0,
        }
    }

    pub fn from_document(doc: Document) -> Self {
        Self::new(DocumentCore::new(doc))
    }

    pub fn document(&self) -> &Document {
        self.core.document()
    }

    pub fn revision(&self) -> u64 {
        self.core.revision()
    }

    pub fn selection(&self) -> &EditorSelection {
        &self.selection
    }

    pub fn set_selection(&mut self, selection: EditorSelection) {
        self.preferred_x_pt = selection.primary_position().and_then(|p| p.preferred_x_pt);
        self.selection = selection;
        self.f5_tap_count = 0;
        self.events.push(EditorEvent::SelectionChanged);
    }

    pub fn set_caret(&mut self, pos: EditorPosition) {
        self.set_selection(EditorSelection::Caret(pos));
    }

    pub fn register_scene_objects(&mut self, objects: Vec<ObjectBounds>) {
        self.scene_objects = objects;
    }

    pub fn scene_objects(&self) -> &[ObjectBounds] {
        &self.scene_objects
    }

    pub fn clipboard_history(&self) -> &[ClipboardPayload] {
        &self.clipboard_history
    }

    pub fn drain_events(&mut self) -> Vec<EditorEvent> {
        std::mem::take(&mut self.events)
    }

    // ── Text Insertion & Structural Editing ─────────────────────────────────

    /// Auto-commit any active IME composition before executing an interrupting command.
    fn finalize_ime_before_interrupt(&mut self) -> Result<()> {
        if self.ime.is_composing()
            && let Some(committed) = self.ime.composition_commit(&mut self.core, None)?
        {
            self.selection = EditorSelection::Caret(committed.new_position);
            self.events.push(EditorEvent::CompositionCommitted {
                committed_text: committed.committed_text,
                revision: self.core.revision(),
            });
        }
        Ok(())
    }

    /// Insert text at the active selection (replacing any non-empty selection or clearing
    /// covered table cells) inside a single atomic Undoable transaction.
    pub fn insert_text(&mut self, text: &str) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        let target = self.selection.primary_position().ok_or_else(|| {
            Hwp2xError::Command("Cannot insert text on an object selection".to_string())
        })?;
        let sel_clone = self.selection.clone();
        let dirty = dirty_region_for_path(&target.path);
        let text_owned = text.to_string();

        let new_pos = super::commit_editor_mutation(&mut self.core, "InsertText", dirty, |doc| {
            let pos = delete_active_selection_if_non_empty(doc, &sel_clone, &target)?;
            let cs_id = super::char_shape_at_position(doc, &pos);
            let p = resolve_paragraph_mut(doc, &pos.path).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Insert target paragraph missing".to_string())
            })?;
            super::insert_text_in_paragraph(p, pos.byte_offset, &text_owned, cs_id);
            Ok(EditorPosition::new(
                pos.path,
                pos.byte_offset + text_owned.len(),
            ))
        })?;

        self.preferred_x_pt = None;
        self.selection = EditorSelection::Caret(new_pos);
        self.mark_active_pages_dirty();
        self.events.push(EditorEvent::DocumentMutated {
            revision: self.core.revision(),
            label: "InsertText".to_string(),
        });
        Ok(())
    }

    pub fn handle_enter(&mut self) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        self.selection = handle_enter(&mut self.core, &self.selection, &self.config)?;
        self.preferred_x_pt = None;
        self.mark_active_pages_dirty();
        self.events.push(EditorEvent::DocumentMutated {
            revision: self.core.revision(),
            label: "SmartEnter".to_string(),
        });
        Ok(())
    }

    pub fn handle_backspace(&mut self) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        self.selection = handle_backspace(&mut self.core, &self.selection, &self.config)?;
        self.preferred_x_pt = None;
        self.mark_active_pages_dirty();
        self.events.push(EditorEvent::DocumentMutated {
            revision: self.core.revision(),
            label: "SmartBackspace".to_string(),
        });
        Ok(())
    }

    pub fn handle_delete(&mut self) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        self.selection = handle_delete(&mut self.core, &self.selection, &self.config)?;
        self.preferred_x_pt = None;
        self.mark_active_pages_dirty();
        self.events.push(EditorEvent::DocumentMutated {
            revision: self.core.revision(),
            label: "SmartDelete".to_string(),
        });
        Ok(())
    }

    pub fn handle_tab(&mut self) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        self.selection = handle_tab(&mut self.core, &self.selection, &self.config)?;
        self.preferred_x_pt = None;
        self.mark_active_pages_dirty();
        Ok(())
    }

    pub fn handle_shift_tab(&mut self) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        self.selection = handle_shift_tab(&mut self.core, &self.selection, &self.config)?;
        self.preferred_x_pt = None;
        self.mark_active_pages_dirty();
        Ok(())
    }

    // ── Cursor & Selection Motion ───────────────────────────────────────────

    pub fn move_left(&mut self, extend_selection: bool) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        let Some(pos) = self.selection.primary_position() else {
            return Ok(());
        };
        let next = move_caret_horizontal(
            self.core.document(),
            &pos,
            HorizontalDir::Left,
            self.config.step_into_tables,
        );
        self.preferred_x_pt = None;
        self.selection = if extend_selection {
            self.selection.extend_text_to(next)
        } else {
            EditorSelection::Caret(next)
        };
        self.events.push(EditorEvent::SelectionChanged);
        Ok(())
    }

    pub fn move_right(&mut self, extend_selection: bool) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        let Some(pos) = self.selection.primary_position() else {
            return Ok(());
        };
        let next = move_caret_horizontal(
            self.core.document(),
            &pos,
            HorizontalDir::Right,
            self.config.step_into_tables,
        );
        self.preferred_x_pt = None;
        self.selection = if extend_selection {
            self.selection.extend_text_to(next)
        } else {
            EditorSelection::Caret(next)
        };
        self.events.push(EditorEvent::SelectionChanged);
        Ok(())
    }

    pub fn move_up(
        &mut self,
        extend_selection: bool,
        wrapped_lines: Option<&[WrappedLineSpan]>,
    ) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        let Some(mut pos) = self.selection.primary_position() else {
            return Ok(());
        };
        if pos.preferred_x_pt.is_none() {
            pos.preferred_x_pt = self.preferred_x_pt;
        }
        let next = move_caret_vertical(self.core.document(), &pos, VerticalDir::Up, wrapped_lines);
        self.preferred_x_pt = next.preferred_x_pt;
        self.selection = if extend_selection {
            self.selection.extend_text_to(next)
        } else {
            EditorSelection::Caret(next)
        };
        self.events.push(EditorEvent::SelectionChanged);
        Ok(())
    }

    pub fn move_down(
        &mut self,
        extend_selection: bool,
        wrapped_lines: Option<&[WrappedLineSpan]>,
    ) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        let Some(mut pos) = self.selection.primary_position() else {
            return Ok(());
        };
        if pos.preferred_x_pt.is_none() {
            pos.preferred_x_pt = self.preferred_x_pt;
        }
        let next =
            move_caret_vertical(self.core.document(), &pos, VerticalDir::Down, wrapped_lines);
        self.preferred_x_pt = next.preferred_x_pt;
        self.selection = if extend_selection {
            self.selection.extend_text_to(next)
        } else {
            EditorSelection::Caret(next)
        };
        self.events.push(EditorEvent::SelectionChanged);
        Ok(())
    }

    /// Select a rectangular table cell region with automatic fixed-point merged-cell expansion.
    pub fn select_table_cells(
        &mut self,
        table_path: TableAddress,
        anchor: (usize, usize),
        focus: (usize, usize),
    ) -> Result<()> {
        self.finalize_ime_before_interrupt()?;
        let table = table_path
            .resolve(self.core.document())
            .ok_or_else(|| Hwp2xError::InvalidIndex("Target table does not exist".to_string()))?;
        let cr = TableCellRange::from_anchor_focus(table, table_path, anchor, focus);
        self.selection = EditorSelection::TableCellRange(cr);
        self.events.push(EditorEvent::SelectionChanged);
        Ok(())
    }

    /// Hancom `F5` progressive table selection: 1st/2nd tap selects current cell,
    /// 3rd tap selects the entire table.
    pub fn tap_f5(&mut self) -> Result<()> {
        let Some(pos) = self.selection.primary_position() else {
            return Ok(());
        };
        let Some((addr, r, c)) = TableAddress::from_cell_node_path(&pos.path) else {
            return Ok(());
        };
        let table = addr.resolve(self.core.document()).ok_or_else(|| {
            Hwp2xError::InvalidIndex("Table missing for F5 selection".to_string())
        })?;
        self.f5_tap_count = self.f5_tap_count.saturating_add(1);
        let cr = if self.f5_tap_count >= 3 {
            self.f5_tap_count = 0;
            TableCellRange::entire_table(table, addr)
        } else {
            TableCellRange::single_cell(table, addr, r, c)
        };
        self.selection = EditorSelection::TableCellRange(cr);
        self.events.push(EditorEvent::SelectionChanged);
        Ok(())
    }

    // ── Live Korean / CJK IME Composition ───────────────────────────────────

    pub fn composition_start(&mut self, initial_text: Option<&str>) -> Result<()> {
        let prior = self
            .ime
            .composition_start(&mut self.core, &self.selection, initial_text)?;
        if let Some(c) = prior {
            self.selection = EditorSelection::Caret(c.new_position);
            self.events.push(EditorEvent::CompositionCommitted {
                committed_text: c.committed_text,
                revision: self.core.revision(),
            });
        }
        if let Some(active) = self.ime.active() {
            self.events.push(EditorEvent::CompositionStarted {
                target: active.target.clone(),
            });
        }
        Ok(())
    }

    pub fn composition_update(
        &mut self,
        preedit: impl Into<String>,
        clause_spans: Vec<ImeClause>,
        caret_in_preedit_utf16: usize,
    ) -> Option<ImePreviewOverlay> {
        let text = preedit.into();
        if !self
            .ime
            .composition_update(text.clone(), clause_spans, caret_in_preedit_utf16)
        {
            return None;
        }
        self.events
            .push(EditorEvent::CompositionUpdated { preedit_text: text });
        self.ime.preview_overlay(self.core.document())
    }

    pub fn ime_preview(&self) -> Option<ImePreviewOverlay> {
        self.ime.preview_overlay(self.core.document())
    }

    pub fn ime_candidate_rect(&self) -> Option<ImeCandidateRect> {
        self.ime.candidate_anchor_rect(&self.core)
    }

    pub fn composition_commit(
        &mut self,
        final_text: Option<&str>,
    ) -> Result<Option<ImeCommitResult>> {
        let res = self.ime.composition_commit(&mut self.core, final_text)?;
        if let Some(ref c) = res {
            self.selection = EditorSelection::Caret(c.new_position.clone());
            self.preferred_x_pt = None;
            self.mark_active_pages_dirty();
            self.events.push(EditorEvent::CompositionCommitted {
                committed_text: c.committed_text.clone(),
                revision: self.core.revision(),
            });
        }
        Ok(res)
    }

    pub fn composition_cancel(&mut self) -> bool {
        if let Some(restored) = self.ime.composition_cancel() {
            self.selection = restored;
            self.events.push(EditorEvent::CompositionCancelled);
            true
        } else {
            false
        }
    }

    // ── Rich 5-Format Clipboard ─────────────────────────────────────────────

    pub fn copy(&mut self) -> ClipboardPayload {
        let payload = copy_selection(
            self.core.document(),
            &self.selection,
            &self.config.clipboard,
        );
        if !payload.is_empty() {
            self.clipboard_history.push(payload.clone());
        }
        payload
    }

    pub fn cut(&mut self) -> Result<ClipboardPayload> {
        self.finalize_ime_before_interrupt()?;
        let payload = self.copy();
        if !payload.is_empty() {
            self.handle_delete()?;
        }
        Ok(payload)
    }

    pub fn paste(&mut self, payload: &ClipboardPayload, mode: PasteMode) -> Result<PasteResult> {
        self.finalize_ime_before_interrupt()?;
        let res = paste_clipboard(
            &mut self.core,
            &self.selection,
            payload,
            mode,
            &self.config.clipboard,
        )?;
        self.selection = res.new_selection.clone();
        self.preferred_x_pt = None;
        self.mark_active_pages_dirty();
        self.events.push(EditorEvent::DocumentMutated {
            revision: self.core.revision(),
            label: format!("Paste({})", res.source_format),
        });
        Ok(res)
    }

    // ── Undo / Redo (IME-aware) ─────────────────────────────────────────────

    pub fn undo(&mut self) -> Result<bool> {
        if self.ime.is_composing() {
            match self.config.ime_undo_policy {
                ImeUndoPolicy::CancelPreeditOnly => {
                    self.composition_cancel();
                    return Ok(true);
                }
                ImeUndoPolicy::CommitThenUndo => {
                    self.finalize_ime_before_interrupt()?;
                }
            }
        }
        let ok = self.core.undo();
        if ok {
            self.mark_active_pages_dirty();
        }
        Ok(ok)
    }

    pub fn redo(&mut self) -> Result<bool> {
        self.finalize_ime_before_interrupt()?;
        let ok = self.core.redo();
        if ok {
            self.mark_active_pages_dirty();
        }
        Ok(ok)
    }

    // ── Viewport, Dirty Tiles, Scene Hit-Test, Handles, TOC & Stats ────────

    pub fn set_viewport(&mut self, vp: ViewportState) -> VisiblePageWindow {
        self.viewport = vp;
        let pages = self.core.layout_pages_shared();
        let heights: Vec<f64> = pages.iter().map(|p| p.height_px).collect();
        visible_pages_with_state(&heights, vp)
    }

    /// Mark a CSS-pixel rectangle on `page_idx` dirty in the per-page 256×256 [`TileMask`].
    pub fn mark_page_rect_dirty(&mut self, page_idx: usize, rect_css: RectPx) {
        let pages = self.core.layout_pages_shared();
        let (pw, ph) = pages
            .get(page_idx)
            .map_or((794.0, 1123.0), |p| (p.width_px, p.height_px));
        let scale = self.viewport.zoom_scale.max(1e-4);
        let (cols, rows) = page_tile_grid_dims(pw, ph, scale);
        let entry = self
            .dirty_tiles
            .entry(page_idx)
            .or_insert_with(|| TileMask::new(cols, rows));
        if entry.cols() != cols || entry.rows() != rows {
            *entry = TileMask::new(cols, rows);
        }
        entry.mark_rect_device(RectPx {
            x: rect_css.x * scale,
            y: rect_css.y * scale,
            width: rect_css.width * scale,
            height: rect_css.height * scale,
        });
        let dirty_count = entry.count_dirty();
        self.events.push(EditorEvent::DirtyTilesUpdated {
            page_idx,
            dirty_count,
        });
    }

    /// Query the accumulated 256×256 dirty tile bitmask report for `page_idx`.
    pub fn dirty_tile_mask(&self, page_idx: usize) -> DirtyTileMaskReport {
        let pages = self.core.layout_pages_shared();
        let (pw, ph) = pages
            .get(page_idx)
            .map_or((794.0, 1123.0), |p| (p.width_px, p.height_px));
        let scale = self.viewport.zoom_scale.max(1e-4);
        let (cols, rows) = page_tile_grid_dims(pw, ph, scale);
        let mask = self
            .dirty_tiles
            .get(&page_idx)
            .cloned()
            .unwrap_or_else(|| TileMask::new(cols, rows));
        build_dirty_tile_report(page_idx, pw, ph, scale, mask)
    }

    pub fn clear_dirty_tiles(&mut self) {
        self.dirty_tiles.clear();
    }

    fn mark_active_pages_dirty(&mut self) {
        let pages = self.core.layout_pages_shared();
        let dirty_pages = self.core.dirty_pages();
        let scale = self.viewport.zoom_scale.max(1e-4);
        for p_idx in dirty_pages {
            if let Some(p) = pages.get(p_idx) {
                let (cols, rows) = page_tile_grid_dims(p.width_px, p.height_px, scale);
                let mut mask = TileMask::new(cols, rows);
                mask.mark_all();
                self.dirty_tiles.insert(p_idx, mask);
            }
        }
    }

    pub fn hit_test_scene(
        &self,
        page_idx: usize,
        x_px: f64,
        y_px: f64,
        tolerance_px: f64,
    ) -> SceneHitTest {
        let ts = self.core.text_source_table();
        hit_test_scene(
            page_idx,
            x_px,
            y_px,
            tolerance_px,
            self.viewport.zoom_scale,
            &self.selection,
            &self.scene_objects,
            Some(&ts),
        )
    }

    pub fn object_handles(&self, object_id: u32) -> Option<ObjectHandles> {
        let bounds = self
            .scene_objects
            .iter()
            .find(|o| o.object_id == object_id)?;
        Some(compute_object_handles(*bounds, self.viewport.zoom_scale))
    }

    pub fn query_live_toc(&self) -> Vec<TocEntry> {
        query_live_toc(&self.core)
    }

    pub fn query_document_stats(&self) -> DocumentStats {
        query_document_stats(&self.core)
    }
}

// ---------------------------------------------------------------------------
// Internal Smart-Edit Helpers
// ---------------------------------------------------------------------------

fn delete_active_selection_if_non_empty(
    doc: &mut Document,
    selection: &EditorSelection,
    fallback: &EditorPosition,
) -> Result<EditorPosition> {
    match selection {
        EditorSelection::Caret(p) => Ok(p.clone()),
        EditorSelection::TextRange(r) => {
            if r.is_collapsed() {
                Ok(r.focus.clone())
            } else {
                let (s, e) = r.ordered();
                super::delete_text_range_in_document(doc, s, e)
            }
        }
        EditorSelection::MultiRange(set) => {
            let mut last = fallback.clone();
            for r in set.ranges_in_reverse_doc_order() {
                if !r.is_collapsed() {
                    let (s, e) = r.ordered();
                    last = super::delete_text_range_in_document(doc, s, e)?;
                }
            }
            Ok(last)
        }
        EditorSelection::TableCellRange(cr) => {
            if let Some(tbl) = cr.table_path.resolve_mut(doc) {
                for &(ar, ac) in &cr.covered_anchors {
                    if let Some(cell) = tbl.cell_mut(ar, ac) {
                        let ps_id = cell.paragraphs.first().map_or(0, |p| p.para_shape_id);
                        cell.paragraphs = vec![Paragraph {
                            para_shape_id: ps_id,
                            ..Paragraph::default()
                        }];
                    }
                }
            }
            Ok(EditorPosition::new(
                cr.table_path.cell_node_path(cr.start_row, cr.start_col, 0),
                0,
            ))
        }
        EditorSelection::ObjectSelection(_) => Ok(fallback.clone()),
    }
}

fn clear_table_cell_range(core: &mut DocumentCore, cr: &TableCellRange) -> Result<EditorSelection> {
    let dirty = DirtyRegion::Paragraph {
        section: cr.table_path.section,
        paragraph: cr.table_path.paragraph,
    };
    let cr_clone = cr.clone();
    super::commit_editor_mutation(core, "ClearTableCellRange", dirty, |doc| {
        if let Some(tbl) = cr_clone.table_path.resolve_mut(doc) {
            for &(ar, ac) in &cr_clone.covered_anchors {
                if let Some(cell) = tbl.cell_mut(ar, ac) {
                    let ps_id = cell.paragraphs.first().map_or(0, |p| p.para_shape_id);
                    cell.paragraphs = vec![Paragraph {
                        para_shape_id: ps_id,
                        ..Paragraph::default()
                    }];
                    cell.formula = None;
                }
            }
            let _ = table_calc::recalculate_table(tbl);
        }
        let top_left =
            cr_clone
                .table_path
                .cell_node_path(cr_clone.start_row, cr_clone.start_col, 0);
        Ok(EditorSelection::Caret(EditorPosition::new(top_left, 0)))
    })
}

fn clone_bottom_row_structure(table: &Table, new_row_idx: u16) -> TableRow {
    let cols = usize::from(table.col_count.max(1));
    let default_w = HwpUnit::new(table.width.raw() / cols as i32);

    // Derive per-column width, border_fill_id, margin, vertical_align from the last row's cells
    // (splitting any col_span or row_span cleanly so the new row has 1x1 cells per column).
    let mut col_templates: Vec<Option<&TableCell>> = vec![None; cols];
    if let Some(last_row) = table.rows.last() {
        for cell in &last_row.cells {
            let start_c = usize::from(cell.col);
            let span = usize::from(cell.col_span.max(1));
            let end_c = (start_c + span).min(cols);
            if start_c < end_c {
                col_templates[start_c..end_c].fill(Some(cell));
            }
        }
    }

    let cells = (0..cols)
        .map(|c| {
            if let Some(tmpl) = col_templates[c] {
                let per_col_w = if tmpl.col_span > 1 {
                    HwpUnit::new(tmpl.width.raw() / i32::from(tmpl.col_span))
                } else {
                    tmpl.width
                };
                let ps_id = tmpl.paragraphs.first().map_or(0, |p| p.para_shape_id);
                TableCell {
                    col: c as u16,
                    row: new_row_idx,
                    col_span: 1,
                    row_span: 1,
                    width: per_col_w,
                    height: tmpl.height,
                    border_fill_id: tmpl.border_fill_id,
                    margin: tmpl.margin,
                    vertical_align: tmpl.vertical_align,
                    is_header: false,
                    formula: None,
                    paragraphs: vec![Paragraph {
                        para_shape_id: ps_id,
                        ..Paragraph::default()
                    }],
                }
            } else {
                let mut cell = TableCell::simple(c as u16, new_row_idx, default_w, "");
                cell.is_header = false;
                cell
            }
        })
        .collect();

    TableRow { cells }
}

fn is_table_completely_empty(table: &Table) -> bool {
    table.rows.iter().all(|r| {
        r.cells.iter().all(|c| {
            c.paragraphs
                .iter()
                .all(|p| p.plain_text().trim().is_empty() && p.tables().next().is_none())
        })
    })
}

fn intern_para_shape_in_doc(info: &mut DocInfo, ps: ParaShape) -> u16 {
    if let Some(existing) = info.para_shapes.iter().find(|e| {
        e.alignment == ps.alignment
            && e.margin_left == ps.margin_left
            && e.margin_right == ps.margin_right
            && e.indent == ps.indent
            && e.space_before == ps.space_before
            && e.space_after == ps.space_after
            && e.line_spacing_kind == ps.line_spacing_kind
            && e.line_spacing_value == ps.line_spacing_value
            && e.heading_kind == ps.heading_kind
            && e.heading_id == ps.heading_id
            && e.heading_level == ps.heading_level
            && e.page_break_before == ps.page_break_before
    }) {
        return existing.id;
    }
    info.push_para_shape(ps)
}

fn find_or_create_normal_body_para_shape(info: &mut DocInfo) -> u16 {
    if let Some(normal) = info
        .para_shapes
        .iter()
        .find(|p| p.id == 0 && p.heading_kind == HeadingKind::None)
    {
        return normal.id;
    }
    intern_para_shape_in_doc(info, ParaShape::default())
}

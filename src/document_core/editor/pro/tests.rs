//! 18 Comprehensive Unit & Integration Tests for `document_core::editor::pro`.
//!
//! Covers:
//! - Hancom HWP two-stroke chords (`Ctrl+N,T`, `Ctrl+N,M`), `Alt+L`, `Alt+T`, `F5` -> `M`/`S`
//! - MS Word & macOS keymap presets, custom overrides, conflict detection, chord timeout
//! - Fuzzy command palette with Korean 초성 matching (`ㅍㅅㅇ`, `ㄱㅈㅁㅇ`, `ㅁㄷㅁㅇ`, `ㅁㅊㅂ`, `ㅅㅂㅎ`)
//! - Interactive ruler first-line/hanging/left/right indent & tab-stop add/move/tear-off remove
//! - Table column/row border drag resizing with strict `MIN_CELL_WIDTH_HU`/`MIN_CELL_HEIGHT_HU` clamping
//! - Drag-and-drop paragraph & table-row reordering with `DropIndicatorLine` & vertical-merge protection
//! - Korean Orthography & Spacing Linter (`할수있다` -> `할 수 있다`, `되/돼`, `안/않`, `로서/로써`,
//!   `데/대`, `맞히다/맞추다`, `어떡해/어떻게`, counters, auxiliary verbs, punctuation, atomic batch fix)
//! - Live Find/Replace incremental paragraph invalidation, wrap-around navigation, squiggles,
//!   collaborative remote-cursor OT transforms, floating context menus, and `EditorUiSnapshot`.

use super::*;
use crate::document_core::DocumentCore;
use crate::document_core::editor::cursor::{
    EditorPosition, NodePath, editable_text, resolve_paragraph,
};
use crate::document_core::editor::render_queries::{
    ObjectBounds, ObjectZPlane, SceneHitTest, SceneObjectKind, TableBorderAxis,
};
use crate::document_core::editor::selection::{EditorSelection, TableAddress};
use crate::model::{
    Alignment, Document, EquationObject, InlineControl, Paragraph, TabAlign, Table,
};
use crate::units::ColorRef;

fn doc_with_paragraphs(lines: &[&str]) -> Document {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs = lines.iter().map(|s| Paragraph::from_text(*s)).collect();
    doc
}

fn doc_with_table(rows: u16, cols: u16) -> Document {
    let mut doc = Document::new_blank();
    let content_w = doc.sections[0].page_def.content_width();
    let mut tbl = Table::new_grid(1, rows, cols, content_w);
    for r in 0..usize::from(rows) {
        for c in 0..usize::from(cols) {
            if let Some(cell) = tbl.cell_mut(r, c) {
                cell.paragraphs = vec![Paragraph::from_text(format!("R{r}C{c}"))];
            }
        }
    }
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("표 앞 문단"),
        Paragraph::with_table(tbl),
        Paragraph::from_text("표 뒤 문단"),
    ];
    doc
}

// ---------------------------------------------------------------------------
// 1. Hancom HWP Two-Stroke Chord: `Ctrl+N,T` Inserts Table
// ---------------------------------------------------------------------------
#[test]
fn test_hancom_two_stroke_chord_insert_table() {
    let mut ctrl = EditorController::from_document(
        doc_with_paragraphs(&["첫 문단입니다."]),
        KeymapPreset::HancomHwp,
    );
    assert_eq!(ctrl.document().sections[0].paragraphs.len(), 1);

    // Stroke 1: Ctrl+N enters ChordPending state without mutating document
    let r1 = ctrl
        .dispatch_key(KeyStroke::ctrl(KeyCode::letter('N')), 100)
        .expect("ctrl+n dispatch");
    assert!(r1.handled);
    assert!(!r1.document_mutated);
    assert!(r1.chord_pending.is_some());
    assert!(ctrl.keymap.pending_prefix().is_some());

    // Stroke 2: T completes Ctrl+N,T -> InsertTable!
    let r2 = ctrl
        .dispatch_key(KeyStroke::plain(KeyCode::letter('T')), 250)
        .expect("t dispatch");
    assert!(r2.handled);
    assert!(r2.document_mutated);
    assert_eq!(r2.executed_command, Some(EditorCommandId::InsertTable));
    assert_eq!(r2.dialog_requested, Some(EditorDialogKind::InsertTable));
    assert!(ctrl.keymap.pending_prefix().is_none());

    // Verify table actually exists at paragraph 1 and caret moved inside cell (0, 0)
    let para1 = &ctrl.document().sections[0].paragraphs[1];
    let tbl = para1.tables().next().expect("inserted table present");
    assert_eq!(tbl.row_count, 3);
    assert_eq!(tbl.col_count, 3);
    assert!(
        ctrl.session
            .selection()
            .primary_position()
            .is_some_and(|p| p.path.is_in_table())
    );
}

// ---------------------------------------------------------------------------
// 2. Hancom HWP `Ctrl+N,M` Equation & `Alt+L` / `Alt+T` Dialogs
// ---------------------------------------------------------------------------
#[test]
fn test_hancom_two_stroke_chord_equation_and_char_para_dialogs() {
    let mut ctrl = EditorController::from_document(
        doc_with_paragraphs(&["수식 테스트"]),
        KeymapPreset::HancomHwp,
    );

    // Alt+L -> CharShape dialog
    let char_res = ctrl
        .dispatch_key(KeyStroke::alt(KeyCode::letter('L')), 10)
        .expect("alt+l");
    assert_eq!(
        char_res.executed_command,
        Some(EditorCommandId::OpenCharShapeDialog)
    );
    assert_eq!(char_res.dialog_requested, Some(EditorDialogKind::CharShape));

    // Alt+T -> ParaShape dialog
    let para_res = ctrl
        .dispatch_key(KeyStroke::alt(KeyCode::letter('T')), 20)
        .expect("alt+t");
    assert_eq!(
        para_res.executed_command,
        Some(EditorCommandId::OpenParaShapeDialog)
    );
    assert_eq!(para_res.dialog_requested, Some(EditorDialogKind::ParaShape));

    // Ctrl+N, M -> InsertEquation
    let p1 = ctrl
        .dispatch_key(KeyStroke::ctrl(KeyCode::letter('N')), 100)
        .expect("ctrl+n");
    assert!(p1.chord_pending.is_some());
    let p2 = ctrl
        .dispatch_key(KeyStroke::plain(KeyCode::letter('M')), 180)
        .expect("m");
    assert_eq!(p2.executed_command, Some(EditorCommandId::InsertEquation));
    assert_eq!(p2.dialog_requested, Some(EditorDialogKind::InsertEquation));
    assert!(p2.document_mutated);

    let has_eq = ctrl.document().sections[0].paragraphs.iter().any(|p| {
        p.runs
            .iter()
            .any(|r| matches!(r.control, Some(InlineControl::Equation(_))))
    });
    assert!(has_eq, "Ctrl+N,M must insert an EquationObject");
}

// ---------------------------------------------------------------------------
// 3. Hancom HWP `F5` Table Cell Select -> `M` Merge -> `S` Split
// ---------------------------------------------------------------------------
#[test]
fn test_hancom_f5_table_cell_select_merge_and_split() {
    let mut ctrl = EditorController::from_document(doc_with_table(3, 3), KeymapPreset::HancomHwp);

    // Place caret inside cell (0, 0) in normal typing mode
    ctrl.session.set_caret(EditorPosition::new(
        NodePath::table_cell(0, 1, 0, 0, 0, 0),
        0,
    ));

    // Pressing plain 'M' while typing in a cell must be Unbound so normal letters still type!
    let unbound_m = ctrl
        .dispatch_key(KeyStroke::plain(KeyCode::letter('M')), 10)
        .expect("m unbound");
    assert!(!unbound_m.handled);

    // Press F5 -> enters TableCellSelected mode (single cell)
    let f5_res = ctrl
        .dispatch_key(KeyStroke::plain(KeyCode::F5), 20)
        .expect("f5");
    assert_eq!(
        f5_res.executed_command,
        Some(EditorCommandId::TableSelectCellF5)
    );
    assert!(matches!(
        ctrl.session.selection(),
        EditorSelection::TableCellRange(_)
    ));

    // Extend cell selection to (0,0)..=(0,1)
    let addr = TableAddress::top_level(0, 1, 0);
    ctrl.session
        .select_table_cells(addr.clone(), (0, 0), (0, 1))
        .expect("select 2 cells");

    // Press plain 'M' -> TableMergeCells!
    let merge_res = ctrl
        .dispatch_key(KeyStroke::plain(KeyCode::letter('M')), 30)
        .expect("merge M");
    assert_eq!(
        merge_res.executed_command,
        Some(EditorCommandId::TableMergeCells)
    );
    assert!(merge_res.document_mutated);
    let tbl_after_merge = addr.resolve(ctrl.document()).expect("table");
    let merged_cell = tbl_after_merge.cell(0, 0).expect("merged cell");
    assert_eq!(merged_cell.col_span, 2);

    // Press plain 'S' -> TableSplitCell splits cell (0,0)!
    let split_res = ctrl
        .dispatch_key(KeyStroke::plain(KeyCode::letter('S')), 40)
        .expect("split S");
    assert_eq!(
        split_res.executed_command,
        Some(EditorCommandId::TableSplitCell)
    );
    assert!(split_res.document_mutated);
    let tbl_after_split = addr.resolve(ctrl.document()).expect("table");
    assert_eq!(tbl_after_split.cell(0, 0).expect("split cell").col_span, 1);
}

// ---------------------------------------------------------------------------
// 4. MS Word & macOS Keymap Presets, Parser, Overrides & Conflict Detection
// ---------------------------------------------------------------------------
#[test]
fn test_msword_and_macos_presets_and_custom_overrides() {
    // Parse single and two-stroke chord specs
    let parsed_chord = KeySequence::parse("Ctrl+N, T").expect("parse chord");
    assert_eq!(
        parsed_chord,
        KeySequence::chord(
            KeyStroke::ctrl(KeyCode::letter('N')),
            KeyStroke::plain(KeyCode::letter('T')),
        )
    );

    // MS Word preset: Ctrl+Shift+L toggles bullet list, Ctrl+E aligns center, Ctrl+D opens font dialog
    let mut word_km = KeymapEngine::with_preset(KeymapPreset::MsWord);
    let text_ctx = KeyContextMask::GLOBAL.union(KeyContextMask::TEXT_EDITOR);
    assert_eq!(
        word_km.handle_key(KeyStroke::ctrl_shift(KeyCode::letter('L')), text_ctx, 1),
        ChordDispatchResult::Executed {
            command: EditorCommandId::ToggleBulletList,
            matched_sequence: KeySequence::single(KeyStroke::ctrl_shift(KeyCode::letter('L'))),
        }
    );
    assert_eq!(
        word_km.handle_key(KeyStroke::ctrl(KeyCode::letter('E')), text_ctx, 2),
        ChordDispatchResult::Executed {
            command: EditorCommandId::AlignCenter,
            matched_sequence: KeySequence::single(KeyStroke::ctrl(KeyCode::letter('E'))),
        }
    );

    // macOS preset: Cmd+Shift+Z -> Redo, Cmd+K -> CommandPalette, mac glyph formatting
    let mut mac_km = KeymapEngine::with_preset(KeymapPreset::MacOs);
    assert_eq!(
        mac_km.handle_key(KeyStroke::cmd_shift(KeyCode::letter('Z')), text_ctx, 10),
        ChordDispatchResult::Executed {
            command: EditorCommandId::Redo,
            matched_sequence: KeySequence::single(KeyStroke::cmd_shift(KeyCode::letter('Z'))),
        }
    );
    let bold_label = mac_km
        .shortcut_for(EditorCommandId::ToggleBold)
        .expect("mac bold");
    assert_eq!(bold_label, "⌘B");

    // User custom override round-trip via JSON + preset switch preservation
    mac_km.bind(
        KeySequence::parse("Cmd+Shift+K").expect("seq"),
        EditorCommandId::RunKoreanLinter,
        KeyContextMask::GLOBAL,
    );
    let json = mac_km.export_overrides_json().expect("export json");
    let mut fresh = KeymapEngine::with_preset(KeymapPreset::MsWord);
    let count = fresh.import_overrides_json(&json).expect("import json");
    assert_eq!(count, 1);
    assert_eq!(
        fresh.handle_key(KeyStroke::cmd_shift(KeyCode::letter('K')), text_ctx, 20),
        ChordDispatchResult::Executed {
            command: EditorCommandId::RunKoreanLinter,
            matched_sequence: KeySequence::single(KeyStroke::cmd_shift(KeyCode::letter('K'))),
        }
    );

    // Conflict detection: binding a single stroke that collides with an existing chord prefix
    let mut hwp_km = KeymapEngine::with_preset(KeymapPreset::HancomHwp);
    hwp_km.bind(
        KeySequence::single(KeyStroke::ctrl(KeyCode::letter('N'))),
        EditorCommandId::SaveDocument,
        KeyContextMask::TEXT_EDITOR,
    );
    let conflicts = hwp_km.detect_conflicts();
    assert!(
        !conflicts.is_empty(),
        "Ctrl+N single binding must collide with Ctrl+N,* chords"
    );
}

// ---------------------------------------------------------------------------
// 5. Chord Escape Cancellation & Logical Millisecond Timeout (WASM-safe)
// ---------------------------------------------------------------------------
#[test]
fn test_chord_timeout_and_escape_cancellation() {
    let mut km = KeymapEngine::with_preset(KeymapPreset::HancomHwp);
    km.set_chord_timeout_ms(1_000);
    let ctx = KeyContextMask::GLOBAL.union(KeyContextMask::TEXT_EDITOR);

    // Start chord at t=500 -> Escape cancels it cleanly
    let r1 = km.handle_key(KeyStroke::ctrl(KeyCode::letter('N')), ctx, 500);
    assert!(matches!(r1, ChordDispatchResult::ChordPending { .. }));
    let r2 = km.handle_key(KeyStroke::plain(KeyCode::Escape), ctx, 600);
    assert!(matches!(r2, ChordDispatchResult::ChordCancelled { .. }));
    assert!(km.pending_prefix().is_none());

    // Start chord at t=1000 -> timeout at t=2500 expires before next key
    let _ = km.handle_key(KeyStroke::ctrl(KeyCode::letter('N')), ctx, 1_000);
    assert!(!km.check_chord_timeout(1_500));
    assert!(km.pending_prefix().is_some());
    assert!(km.check_chord_timeout(2_500));
    assert!(km.pending_prefix().is_none());
}

// ---------------------------------------------------------------------------
// 6. Fuzzy Command Palette with Korean 초성 (Choseong) Matching & MRU Boost
// ---------------------------------------------------------------------------
#[test]
fn test_command_palette_fuzzy_korean_choseong_search() {
    let km = KeymapEngine::with_preset(KeymapPreset::HancomHwp);
    let mut palette = CommandPalette::new();
    let ctx = KeyContextMask::GLOBAL
        .union(KeyContextMask::TEXT_EDITOR)
        .union(KeyContextMask::TABLE_CELL)
        .union(KeyContextMask::TABLE_CELL_SELECTED);

    // Choseong "ㅍㅅㅇ" -> "표 삽입" (InsertTable)
    let table_hits = palette.search("ㅍㅅㅇ", ctx, &km, 5);
    assert!(!table_hits.is_empty());
    assert_eq!(table_hits[0].command_id, EditorCommandId::InsertTable);
    assert_eq!(table_hits[0].shortcut_label.as_deref(), Some("Ctrl+N, T"));

    // Choseong "ㄱㅈㅁㅇ" -> "글자 모양" (OpenCharShapeDialog)
    let char_hits = palette.search("ㄱㅈㅁㅇ", ctx, &km, 5);
    assert_eq!(
        char_hits[0].command_id,
        EditorCommandId::OpenCharShapeDialog
    );
    assert_eq!(char_hits[0].shortcut_label.as_deref(), Some("Alt+L"));

    // Choseong "ㅁㄷㅁㅇ" -> "문단 모양" (OpenParaShapeDialog)
    let para_hits = palette.search("ㅁㄷㅁㅇ", ctx, &km, 5);
    assert_eq!(
        para_hits[0].command_id,
        EditorCommandId::OpenParaShapeDialog
    );

    // Choseong "ㅁㅊㅂ" -> "맞춤법 검사" (RunKoreanLinter)
    let lint_hits = palette.search("ㅁㅊㅂ", ctx, &km, 5);
    assert!(
        lint_hits
            .iter()
            .any(|r| r.command_id == EditorCommandId::RunKoreanLinter)
    );

    // Choseong "ㅅㅂㅎ" -> "셀 병합" (TableMergeCells)
    let merge_hits = palette.search("ㅅㅂㅎ", ctx, &km, 5);
    assert_eq!(merge_hits[0].command_id, EditorCommandId::TableMergeCells);

    // English fuzzy acronym "ins tbl" -> InsertTable
    let en_hits = palette.search("ins tbl", ctx, &km, 5);
    assert!(
        en_hits
            .iter()
            .any(|r| r.command_id == EditorCommandId::InsertTable)
    );

    // MRU execution recording boosts recent command to top on empty query
    palette.record_execution(EditorCommandId::InsertEquation);
    let recent = palette.search("", ctx, &km, 3);
    assert_eq!(recent[0].command_id, EditorCommandId::InsertEquation);
}

// ---------------------------------------------------------------------------
// 7. Ruler First-Line & Hanging Indent Drag Math with Snap-to-Grid & Undo
// ---------------------------------------------------------------------------
#[test]
fn test_ruler_first_line_and_hanging_indent_drag_with_snap() {
    let mut core = DocumentCore::new(doc_with_paragraphs(&["들여쓰기 테스트 문단입니다."]));
    let mut ruler = RulerController::new();
    let path = NodePath::body(0, 0);

    // Verify snap_hwp_unit snaps to DEFAULT_SNAP_GRID_HU and bypasses when requested
    let snapped = snap_hwp_unit(1_400, &ruler.snap, &[], false);
    assert_eq!(snapped, DEFAULT_SNAP_GRID_HU * 2);
    assert_eq!(snap_hwp_unit(1_400, &ruler.snap, &[], true), 1_400);

    // Drag FirstLineIndent rightward by +30 CSS px (~2250 HWPUNIT) at 1.0x zoom
    let geom0 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    ruler
        .begin_drag(
            core.document(),
            path.clone(),
            RulerHandleKind::FirstLineIndent,
            geom0.first_line_handle_px,
            10.0,
            1.0,
        )
        .expect("begin first-line drag");
    let preview = ruler
        .update_drag(geom0.first_line_handle_px + 30.0, 10.0, false)
        .expect("preview");
    assert!(preview.snapped_value_hu > 0);
    assert_eq!(preview.snapped_value_hu % ruler.snap.grid_step_hu, 0);

    assert!(ruler.commit_drag(&mut core).expect("commit first-line"));
    let ps_after_first = core
        .document()
        .doc_info
        .para_shape(core.document().sections[0].paragraphs[0].para_shape_id);
    assert_eq!(ps_after_first.indent.raw(), preview.snapped_value_hu);

    // Now drag HangingIndent rightward by +40px -> margin_left increases while first-line X stays fixed!
    let geom1 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    let fixed_first_x = geom1.first_line_handle_hu;
    ruler
        .begin_drag(
            core.document(),
            path.clone(),
            RulerHandleKind::HangingIndent,
            geom1.hanging_handle_px,
            10.0,
            1.0,
        )
        .expect("begin hanging drag");
    let _ = ruler
        .update_drag(geom1.hanging_handle_px + 40.0, 10.0, true)
        .expect("hanging preview");
    assert!(ruler.commit_drag(&mut core).expect("commit hanging"));

    let geom2 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    assert!(geom2.para_left_margin_hu > 0);
    assert!(
        geom2.para_indent_hu < 0,
        "hanging indent must produce negative ParaShape.indent"
    );
    assert_eq!(
        geom2.first_line_handle_hu, fixed_first_x,
        "hanging drag must keep first-line absolute position invariant"
    );

    // Undo restores previous ParaShape cleanly
    assert!(core.undo());
    let ps_undone = core
        .document()
        .doc_info
        .para_shape(core.document().sections[0].paragraphs[0].para_shape_id);
    assert_eq!(ps_undone.indent.raw(), preview.snapped_value_hu);
}

// ---------------------------------------------------------------------------
// 8. Ruler Tab-Stop Add, Reposition & Vertical Tear-Off Delete
// ---------------------------------------------------------------------------
#[test]
fn test_ruler_tab_stop_add_move_and_tear_off_remove() {
    let mut core = DocumentCore::new(doc_with_paragraphs(&["탭 정지 테스트"]));
    let mut ruler = RulerController::new();
    let path = NodePath::body(0, 0);

    let geom0 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    let initial_count = geom0.tab_stops.len();

    // Click ruler track at content_left + 120px to add a Right-aligned tab stop
    let added = ruler
        .add_tab_stop_at_px(
            &mut core,
            &path,
            geom0.content_left_px + 120.0,
            1.0,
            Some(TabAlign::Right),
            None,
            false,
        )
        .expect("add tab stop");
    assert_eq!(added.align, TabAlign::Right);

    let geom1 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    assert_eq!(geom1.tab_stops.len(), initial_count + 1);
    let new_idx = geom1
        .tab_stops
        .iter()
        .position(|t| t.align == TabAlign::Right)
        .expect("right tab stop present");

    // Drag the new tab stop +40px horizontally -> moves smoothly
    let start_x = geom1.tab_stops[new_idx].x_px;
    ruler
        .begin_drag(
            core.document(),
            path.clone(),
            RulerHandleKind::TabStop { index: new_idx },
            start_x,
            10.0,
            1.0,
        )
        .expect("begin tab drag");
    let move_preview = ruler
        .update_drag(start_x + 40.0, 12.0, false)
        .expect("move preview");
    assert!(!move_preview.marked_for_removal);
    assert!(move_preview.snapped_value_hu > added.position.raw());
    ruler.commit_drag(&mut core).expect("commit tab move");

    let geom2 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    let moved_idx = geom2
        .tab_stops
        .iter()
        .position(|t| t.align == TabAlign::Right)
        .expect("moved tab present");
    assert_eq!(
        geom2.tab_stops[moved_idx].position_hu,
        move_preview.snapped_value_hu
    );

    // Drag vertically off the ruler past DEFAULT_TAB_TEAR_OFF_PX -> removes tab stop!
    let cur_x = geom2.tab_stops[moved_idx].x_px;
    ruler
        .begin_drag(
            core.document(),
            path.clone(),
            RulerHandleKind::TabStop { index: moved_idx },
            cur_x,
            10.0,
            1.0,
        )
        .expect("begin tear-off");
    let rm_preview = ruler
        .update_drag(cur_x, 10.0 + DEFAULT_TAB_TEAR_OFF_PX + 15.0, false)
        .expect("tear-off preview");
    assert!(rm_preview.marked_for_removal);
    ruler.commit_drag(&mut core).expect("commit tear-off");

    let geom3 = ruler.horizontal_geometry(core.document(), &path, 1.0);
    assert_eq!(geom3.tab_stops.len(), initial_count);
}

// ---------------------------------------------------------------------------
// 9. Table Column Resize Proportional Split, Min-Cell Clamping & Merged Cells
// ---------------------------------------------------------------------------
#[test]
fn test_table_column_resize_proportional_and_min_cell_clamping() {
    let mut doc = doc_with_table(2, 3);
    // Merge row 0 cols 0..=1 so we verify `col_span == 2` width updates cleanly too!
    let addr = TableAddress::top_level(0, 1, 0);
    {
        let tbl = addr.resolve_mut(&mut doc).expect("table");
        let w0 = tbl.rows[0].cells[0].width;
        let w1 = tbl.rows[0].cells[1].width;
        tbl.rows[0].cells[0].col_span = 2;
        tbl.rows[0].cells[0].width = w0 + w1;
        tbl.rows[0].cells.remove(1);
    }

    let mut core = DocumentCore::new(doc);
    let mut resizer = TableResizeController::new();
    let overlay0 = resizer
        .build_overlay(core.document(), &addr, 0, 50.0, 100.0, 1.0)
        .expect("overlay");
    let orig_total_w = overlay0.total_width_hu;
    assert_eq!(overlay0.col_widths_hu.len(), 3);

    // Attempt extreme rightward drag (+2000px) on border 0 -> must clamp col 1 at MIN_CELL_WIDTH_HU!
    resizer
        .begin_resize(
            core.document(),
            addr.clone(),
            TableBorderAxis::ColEdge { col: 0 },
            TableResizeMode::ProportionalSplit,
            50.0,
            100.0,
            1.0,
        )
        .expect("begin col resize");
    let preview = resizer.update_resize(2_000.0, true).expect("preview");
    assert!(preview.clamped, "extreme drag must be clamped");
    assert_eq!(preview.col_widths_hu[1], MIN_CELL_WIDTH_HU);
    assert_eq!(
        preview.total_width_hu, orig_total_w,
        "ProportionalSplit must preserve total table width"
    );

    assert!(resizer.commit_resize(&mut core).expect("commit col resize"));
    let tbl_after = addr.resolve(core.document()).expect("table");
    // Row 1 has unmerged cells matching col_widths_hu directly
    assert_eq!(
        tbl_after.cell(1, 0).expect("r1c0").width.raw(),
        preview.col_widths_hu[0]
    );
    assert_eq!(
        tbl_after.cell(1, 1).expect("r1c1").width.raw(),
        MIN_CELL_WIDTH_HU
    );
    // Row 0 col 0 has col_span=2 -> width must equal col0 + col1
    assert_eq!(
        tbl_after.cell(0, 0).expect("r0c0").width.raw(),
        preview.col_widths_hu[0] + preview.col_widths_hu[1]
    );
}

// ---------------------------------------------------------------------------
// 10. Table Row Resize Clamping & Drag-and-Drop Paragraph / Row Reordering
// ---------------------------------------------------------------------------
#[test]
fn test_table_row_resize_and_drag_reorder_with_drop_indicator() {
    let mut core = DocumentCore::new(doc_with_table(3, 2));
    let addr = TableAddress::top_level(0, 1, 0);

    // 1. Row border resize clamped at MIN_CELL_HEIGHT_HU
    let mut resizer = TableResizeController::new();
    resizer
        .begin_resize(
            core.document(),
            addr.clone(),
            TableBorderAxis::RowEdge { row: 0 },
            TableResizeMode::ProportionalSplit,
            0.0,
            0.0,
            1.0,
        )
        .expect("begin row resize");
    let row_prev = resizer.update_resize(-500.0, true).expect("row preview");
    assert!(row_prev.clamped);
    assert_eq!(row_prev.row_heights_hu[0], MIN_CELL_HEIGHT_HU);
    resizer.commit_resize(&mut core).expect("commit row resize");
    assert_eq!(
        addr.resolve(core.document())
            .expect("tbl")
            .cell(0, 0)
            .expect("c")
            .height
            .raw(),
        MIN_CELL_HEIGHT_HU
    );

    // 2. Drag-and-drop reorder table row 2 above row 0
    let mut reorder = DragReorderController::new();
    let row_boxes = vec![
        ReorderBlockBox {
            index: 0,
            page_idx: 0,
            x_start_px: 40.0,
            x_end_px: 500.0,
            top_y_px: 100.0,
            bottom_y_px: 130.0,
        },
        ReorderBlockBox {
            index: 1,
            page_idx: 0,
            x_start_px: 40.0,
            x_end_px: 500.0,
            top_y_px: 130.0,
            bottom_y_px: 160.0,
        },
        ReorderBlockBox {
            index: 2,
            page_idx: 0,
            x_start_px: 40.0,
            x_end_px: 500.0,
            top_y_px: 160.0,
            bottom_y_px: 190.0,
        },
    ];
    reorder.begin_reorder(
        ReorderSource::TableRows {
            table_path: addr.clone(),
            start_row: 2,
            end_row: 2,
        },
        row_boxes.clone(),
    );
    let indicator = reorder
        .update_pointer(core.document(), 0, 102.0)
        .expect("drop indicator");
    assert!(indicator.is_valid);
    assert_eq!(indicator.target_index, 0);
    assert!((indicator.y_px - 100.0).abs() < 0.01);

    let new_idx = reorder.commit(&mut core).expect("commit reorder");
    assert_eq!(new_idx, Some(0));
    let tbl_reordered = addr.resolve(core.document()).expect("tbl");
    assert_eq!(tbl_reordered.cell(0, 0).expect("r0c0").plain_text(), "R2C0");
    assert_eq!(tbl_reordered.cell(0, 0).expect("r0c0").row, 0);
    assert_eq!(tbl_reordered.cell(1, 0).expect("r1c0").row, 1);

    // 3. Reject dropping into the interior of a vertically merged (`row_span == 2`) cell!
    {
        let tbl_mut = addr.resolve_mut(core.document_mut()).expect("tbl mut");
        tbl_mut.rows[0].cells[0].row_span = 2;
        tbl_mut.rows[1].cells.remove(0);
    }
    reorder.begin_reorder(
        ReorderSource::TableRows {
            table_path: addr,
            start_row: 2,
            end_row: 2,
        },
        row_boxes,
    );
    // Dropping between row 0 and row 1 (y=131 -> slot 1) splits the vertical merge!
    let bad_ind = reorder
        .update_pointer(core.document(), 0, 131.0)
        .expect("bad indicator");
    assert_eq!(bad_ind.target_index, 1);
    assert!(
        !bad_ind.is_valid,
        "must reject dropping inside a row_span > 1 vertical merge"
    );
}

// ---------------------------------------------------------------------------
// 11. Korean Linter: Dependent Nouns (`할수있다` -> `할 수 있다`) & Whitelist
// ---------------------------------------------------------------------------
#[test]
fn test_korean_linter_dependent_noun_spacing_and_quick_fix() {
    let mut core = DocumentCore::new(doc_with_paragraphs(&[
        "우리는 할수있다. 이것이 할것이다. 필요할때 연락하고 할뿐이다. 원하는대로 노력한만큼 얻는다.",
        "법대로 마음대로 함수와 점수를 계산했다.",
    ]));
    let mut linter = KoreanLinter::new();
    let diags = linter.lint_document(core.document());

    // Paragraph 0 must flag all 6 dependent noun spacing errors
    let p0_diags: Vec<&LintDiagnostic> = diags
        .iter()
        .filter(|d| d.path == NodePath::body(0, 0))
        .collect();
    let originals: Vec<&str> = p0_diags.iter().map(|d| d.original_text.as_str()).collect();
    assert!(originals.contains(&"할수있다"), "got {originals:?}");
    assert!(originals.contains(&"할것이다"), "got {originals:?}");
    assert!(originals.contains(&"필요할때"), "got {originals:?}");
    assert!(originals.contains(&"할뿐이다"), "got {originals:?}");
    assert!(originals.contains(&"원하는대로"), "got {originals:?}");
    assert!(originals.contains(&"노력한만큼"), "got {originals:?}");

    // Paragraph 1 ("법대로", "마음대로", "함수", "점수") must produce ZERO false positives!
    let p1_diags: Vec<&LintDiagnostic> = diags
        .iter()
        .filter(|d| d.path == NodePath::body(0, 1))
        .collect();
    assert!(
        p1_diags.is_empty(),
        "valid Korean particles/nouns must not trigger false positives: {p1_diags:?}"
    );

    // One-click quick-fix turns "할수있다" into "할 수 있다"
    let hal_diag = p0_diags
        .iter()
        .find(|d| d.original_text == "할수있다")
        .expect("할수있다 diag");
    assert_eq!(
        hal_diag.primary_fix().expect("fix").replacement,
        "할 수 있다"
    );
    apply_quick_fix(&mut core, hal_diag, 0).expect("apply quick fix");
    assert!(
        editable_text(&core.document().sections[0].paragraphs[0]).contains("우리는 할 수 있다.")
    );
}

// ---------------------------------------------------------------------------
// 12. Korean Linter: `되/돼` & `안/않` Frequently Confused Spellings
// ---------------------------------------------------------------------------
#[test]
fn test_korean_linter_doe_dwae_and_an_anh_spellings() {
    let mut linter = KoreanLinter::new();
    let p = NodePath::body(0, 0);

    let text =
        "이렇게 되요. 이미 됬다. 잘 되서 다행이고 하면 안되. 돼고 싶지만 하지 안았다. 않 좋다.";
    let diags = linter.lint_text(&p, text);
    let pairs: Vec<(&str, &str)> = diags
        .iter()
        .map(|d| {
            (
                d.original_text.as_str(),
                d.primary_fix().map_or("", |f| f.replacement.as_str()),
            )
        })
        .collect();

    assert!(pairs.contains(&("되요", "돼요")), "got {pairs:?}");
    assert!(pairs.contains(&("됬다", "됐다")), "got {pairs:?}");
    assert!(pairs.contains(&("되서", "돼서")), "got {pairs:?}");
    assert!(pairs.contains(&("안되", "안 돼")), "got {pairs:?}");
    assert!(pairs.contains(&("돼고", "되고")), "got {pairs:?}");
    assert!(pairs.contains(&("안았다", "않았다")), "got {pairs:?}");
    assert!(pairs.contains(&("않", "안")), "got {pairs:?}");

    // Ensure valid noun "돼지" (pig) is NOT falsely flagged as "되지"!
    let pig_diags = linter.lint_text(&NodePath::body(0, 1), "맛있는 돼지 고기를 구웠다.");
    assert!(
        pig_diags.is_empty(),
        "noun 돼지 must not be falsely flagged: {pig_diags:?}"
    );
}

// ---------------------------------------------------------------------------
// 13. Korean Linter: `로서/로써`, `데/대`, `맞히다/맞추다`, `어떡해/어떻게`
// ---------------------------------------------------------------------------
#[test]
fn test_korean_linter_roseo_rosseo_de_dae_matchida_eotteokhae() {
    let mut linter = KoreanLinter::new();
    let p = NodePath::body(0, 0);

    let text = "학생으로써 대화로서 풀어야 한다. 날씨가 좋데요. 아닌대요. 정답을 맞췄다. 시간을 맞혔다. 어떡해 해야 이제 어떻게.";
    let diags = linter.lint_text(&p, text);
    let pairs: Vec<(&str, &str)> = diags
        .iter()
        .map(|d| {
            (
                d.original_text.as_str(),
                d.primary_fix().map_or("", |f| f.replacement.as_str()),
            )
        })
        .collect();

    assert!(
        pairs.contains(&("학생으로써", "학생으로서")),
        "got {pairs:?}"
    );
    assert!(pairs.contains(&("대화로서", "대화로써")), "got {pairs:?}");
    assert!(pairs.contains(&("좋데요", "좋대요")), "got {pairs:?}");
    assert!(pairs.contains(&("아닌대요", "아닌데요")), "got {pairs:?}");
    assert!(pairs.contains(&("맞췄다", "맞혔다")), "got {pairs:?}");
    assert!(pairs.contains(&("맞혔다", "맞췄다")), "got {pairs:?}");
    assert!(pairs.contains(&("어떡해", "어떻게")), "got {pairs:?}");
    assert!(pairs.contains(&("어떻게", "어떡해")), "got {pairs:?}");
}

// ---------------------------------------------------------------------------
// 14. Korean Linter: Counters, Auxiliary Verbs, Punctuation & Atomic Batch Fix
// ---------------------------------------------------------------------------
#[test]
fn test_korean_linter_counters_aux_verbs_punctuation_and_batch_fix() {
    let original = "사과 한개와 5명이 하고있다.  먹고싶다,, 내가 할께.";
    let mut core = DocumentCore::new(doc_with_paragraphs(&[original]));
    let mut linter = KoreanLinter::new();

    let diags = linter.lint_document(core.document());
    assert!(diags.len() >= 6, "expected >= 6 diagnostics, got {diags:?}");

    let applied = apply_all_quick_fixes(&mut core, &diags).expect("batch fix");
    assert!(applied >= 6);
    let fixed = editable_text(&core.document().sections[0].paragraphs[0]);
    assert_eq!(
        fixed,
        "사과 한 개와 5 명이 하고 있다. 먹고 싶다, 내가 할게."
    );

    // Entire batch fix must be a single atomic Undo entry!
    assert!(core.undo());
    let restored = editable_text(&core.document().sections[0].paragraphs[0]);
    assert_eq!(restored, original);
}

// ---------------------------------------------------------------------------
// 15. Live Find/Replace Incremental Paragraph Invalidation & Wrap-Around
// ---------------------------------------------------------------------------
#[test]
fn test_live_find_highlight_incremental_invalidation_and_wrap_around() {
    let mut core = DocumentCore::new(doc_with_paragraphs(&[
        "한글 문서 편집기 한글",
        "두 번째 문단입니다.",
        "마지막 한글 문단",
    ]));
    let mut find_idx = FindHighlightIndex::new();
    find_idx.set_query("한글", FindOptions::default());

    let ts0 = core.text_source_table();
    find_idx.sync_with_document(core.document(), core.revision(), Some(&ts0));
    assert_eq!(find_idx.match_count(), 3);
    assert_eq!(find_idx.stats().full_rebuilds, 1);
    let rescanned_after_full = find_idx.stats().paragraphs_rescanned;

    // Wrap-around navigation: 0 -> 1 -> 2 -> 0, then prev -> 2
    assert_eq!(find_idx.current_index(), Some(0));
    assert_eq!(find_idx.next_match().map(|m| m.id), Some(1));
    assert_eq!(find_idx.next_match().map(|m| m.id), Some(2));
    assert_eq!(find_idx.next_match().map(|m| m.id), Some(0));
    assert_eq!(find_idx.prev_match().map(|m| m.id), Some(2));

    // Edit ONLY paragraph 1 to add "한글", then call incremental `invalidate_paragraph`!
    core.execute(crate::document_core::EditCommand::InsertText {
        section: 0,
        paragraph: 1,
        char_offset: 0,
        text: "한글 ".to_string(),
    })
    .expect("edit para 1");
    find_idx.invalidate_paragraph(&NodePath::body(0, 1));
    let ts1 = core.text_source_table();
    find_idx.sync_with_document(core.document(), core.revision(), Some(&ts1));

    assert_eq!(find_idx.match_count(), 4);
    assert_eq!(
        find_idx.stats().full_rebuilds,
        1,
        "must NOT trigger full rebuild"
    );
    assert_eq!(find_idx.stats().incremental_refreshes, 1);
    assert_eq!(
        find_idx.stats().paragraphs_rescanned,
        rescanned_after_full + 1,
        "incremental invalidation must rescan strictly 1 paragraph"
    );

    // Replace all "한글" -> "HWP" in a single Undoable transaction
    let replaced = find_idx.replace_all(&mut core, "HWP").expect("replace all");
    assert_eq!(replaced, 4);
    assert_eq!(find_idx.match_count(), 0);
    assert!(editable_text(&core.document().sections[0].paragraphs[0]).contains("HWP 문서"));
    assert!(core.undo());
    assert!(editable_text(&core.document().sections[0].paragraphs[0]).contains("한글 문서"));
}

// ---------------------------------------------------------------------------
// 16. Linter Squiggle Overlays & Collaborative Remote-Cursor OT Transforms
// ---------------------------------------------------------------------------
#[test]
fn test_squiggle_overlays_and_remote_cursor_ot_transform() {
    let core = DocumentCore::new(doc_with_paragraphs(&["이것은 되요 할수있다  끝."]));
    let mut linter = KoreanLinter::new();
    let diags = linter.lint_document(core.document());
    let ts = core.text_source_table();
    let squiggles = build_squiggle_overlays(&diags, Some(&ts));
    assert!(squiggles.len() >= 3);
    assert!(squiggles.iter().any(|s| s.style == SquiggleStyle::WavyRed));
    assert!(
        squiggles
            .iter()
            .any(|s| s.style == SquiggleStyle::WavyGreen)
    );
    assert!(
        squiggles
            .iter()
            .any(|s| s.style == SquiggleStyle::DottedPurple)
    );

    // Remote collaborator cursors: Alice upstream (byte 0), Bob downstream (byte 12)
    let mut mgr = RemoteCursorManager::new();
    let p0 = NodePath::body(0, 0);
    mgr.upsert(RemoteCollaborator {
        user_id: "alice".to_string(),
        display_name: "김철수".to_string(),
        color: ColorRef::rgb(33, 150, 243),
        selection: EditorSelection::Caret(EditorPosition::new(p0.clone(), 3)),
        last_active_tick: 100,
        is_typing: true,
    });
    mgr.upsert(RemoteCollaborator {
        user_id: "bob".to_string(),
        display_name: "이영희".to_string(),
        color: ColorRef::rgb(233, 30, 99),
        selection: EditorSelection::text_range(
            EditorPosition::new(p0.clone(), 12),
            EditorPosition::new(p0.clone(), 18),
        ),
        last_active_tick: 50,
        is_typing: false,
    });

    // Local edit at byte 6: delete 3 bytes, insert 9 bytes (+6 delta)
    mgr.transform_after_local_edit(&p0, 6, 3, 9);
    assert_eq!(
        mgr.get("alice")
            .expect("alice")
            .selection
            .primary_position()
            .expect("pos")
            .byte_offset,
        3,
        "upstream remote caret must stay unchanged"
    );
    match &mgr.get("bob").expect("bob").selection {
        EditorSelection::TextRange(r) => {
            assert_eq!(r.anchor.byte_offset, 18);
            assert_eq!(r.focus.byte_offset, 24);
        }
        other => panic!("expected TextRange for bob, got {other:?}"),
    }

    let overlays = mgr.compute_overlays(&core);
    assert_eq!(overlays.len(), 2);

    // Prune stale cursors at tick=120 with max_idle_ticks=50 -> Bob (tick 50) evicted, Alice kept
    let pruned = mgr.prune_stale(120, 50);
    assert_eq!(pruned, 1);
    assert!(mgr.get("alice").is_some());
    assert!(mgr.get("bob").is_none());
}

// ---------------------------------------------------------------------------
// 17. Floating Context Menu Builder: Text+Lint, TableCell, Image & Equation
// ---------------------------------------------------------------------------
#[test]
fn test_floating_context_menu_text_table_image_equation() {
    // A. Text context right-clicking over a Korean linter error injects quick-fix at top!
    let mut ctrl = EditorController::from_document(
        doc_with_paragraphs(&["할수있다"]),
        KeymapPreset::HancomHwp,
    );
    let diags = ctrl.lint_document();
    assert!(!diags.is_empty());
    let text_hit = SceneHitTest::TextCaret(EditorPosition::body(0, 0, 3));
    let text_menu =
        build_context_menu(&ctrl.session, &ctrl.keymap, &diags, &text_hit, 120.0, 200.0);
    assert!(matches!(
        text_menu.target,
        ContextMenuTarget::Text {
            has_lint_quick_fix: true,
            ..
        }
    ));
    assert!(
        text_menu.items[0].lint_quick_fix.is_some(),
        "first menu item must be the Korean linter quick-fix"
    );
    let char_item = text_menu
        .items
        .iter()
        .find(|i| i.id == "char_shape")
        .expect("char_shape item");
    assert_eq!(char_item.shortcut.as_deref(), Some("Alt+L"));

    // B. TableCell context with 2 merged-eligible cells enables Merge and disables Split
    let mut tbl_ctrl =
        EditorController::from_document(doc_with_table(3, 3), KeymapPreset::HancomHwp);
    let addr = TableAddress::top_level(0, 1, 0);
    tbl_ctrl
        .session
        .select_table_cells(addr, (0, 0), (0, 1))
        .expect("select 2 cells");
    let tbl_menu = build_context_menu(
        &tbl_ctrl.session,
        &tbl_ctrl.keymap,
        &[],
        &SceneHitTest::PageMargin,
        80.0,
        90.0,
    );
    assert!(matches!(
        tbl_menu.target,
        ContextMenuTarget::TableCell {
            can_merge: true,
            can_split: false,
            ..
        }
    ));

    // C. Image context includes Text Wrapping submenu
    tbl_ctrl.session.register_scene_objects(vec![ObjectBounds {
        object_id: 42,
        page_idx: 0,
        kind: SceneObjectKind::Picture,
        x: 10.0,
        y: 10.0,
        width: 100.0,
        height: 80.0,
        rotation_deg: 0.0,
        z_plane: ObjectZPlane::Body,
    }]);
    let img_menu = build_context_menu(
        &tbl_ctrl.session,
        &tbl_ctrl.keymap,
        &[],
        &SceneHitTest::ObjectBody {
            object_id: 42,
            object_kind: SceneObjectKind::Picture,
        },
        50.0,
        50.0,
    );
    assert!(matches!(
        img_menu.target,
        ContextMenuTarget::Image { object_id: 42, .. }
    ));
    assert!(
        img_menu
            .items
            .iter()
            .any(|i| i.id == "image_wrap" && i.submenu.len() == 4)
    );

    // D. Equation context (both via SceneObjectKind::Equation and inline Equation paragraph)
    let mut eq_doc = Document::new_blank();
    eq_doc.sections[0].paragraphs = vec![Paragraph::with_equation(EquationObject::new("E = mc^2"))];
    let eq_ctrl = EditorController::from_document(eq_doc, KeymapPreset::MacOs);
    let eq_menu = build_context_menu(
        &eq_ctrl.session,
        &eq_ctrl.keymap,
        &[],
        &SceneHitTest::PageMargin,
        10.0,
        10.0,
    );
    assert!(matches!(
        eq_menu.target,
        ContextMenuTarget::Equation { ref script, .. } if script == "E = mc^2"
    ));
}

// ---------------------------------------------------------------------------
// 18. End-to-End `EditorController` & `EditorUiSnapshot` Toolbar Bitmask + Stats
// ---------------------------------------------------------------------------
#[test]
fn test_editor_controller_ui_snapshot_toolbar_bitmask_and_status_bar() {
    let mut ctrl = EditorController::from_document(Document::new_blank(), KeymapPreset::HancomHwp);

    // Insert text containing a Korean spacing error
    let ins = ctrl
        .insert_text("우리는 할수있다. 문서 테스트")
        .expect("insert text");
    assert!(ins.document_mutated);
    assert!(ins.lint_count >= 1);

    // Select full paragraph and toggle Bold + Italic + AlignCenter via commands
    ctrl.execute_command(EditorCommandId::SelectAll)
        .expect("select all");
    ctrl.execute_command(EditorCommandId::ToggleBold)
        .expect("bold");
    ctrl.execute_command(EditorCommandId::ToggleItalic)
        .expect("italic");
    ctrl.execute_command(EditorCommandId::AlignCenter)
        .expect("center");

    // Start live Find query
    let hits = ctrl.find("문서", FindOptions::default());
    assert_eq!(hits, 1);

    // Capture full single-frame UI snapshot
    let snap = ctrl.snapshot();
    assert!(snap.toolbar.mask.contains(ToolbarStateMask::BOLD));
    assert!(snap.toolbar.mask.contains(ToolbarStateMask::ITALIC));
    assert!(snap.toolbar.mask.contains(ToolbarStateMask::ALIGN_CENTER));
    assert!(snap.toolbar.mask.contains(ToolbarStateMask::CAN_UNDO));
    assert!(snap.toolbar.mask.contains(ToolbarStateMask::FIND_ACTIVE));
    assert!(
        snap.toolbar
            .mask
            .contains(ToolbarStateMask::LINT_HAS_ISSUES)
    );
    assert!(snap.toolbar.mask.contains(ToolbarStateMask::SHOW_RULER));
    assert_eq!(snap.toolbar.alignment, Alignment::Center);
    assert_eq!(snap.find_highlights.len(), 1);
    assert_eq!(snap.find_current_index, Some(0));
    assert!(!snap.squiggles.is_empty());
    assert!(snap.horizontal_ruler.content_width_hu > 0);
    assert!(snap.vertical_ruler.page_height_hu > 0);
    assert_eq!(snap.status_bar.find_match_ordinal, Some((1, 1)));
    assert!(snap.status_bar.lint_warning_count >= 1);
    assert!(snap.status_bar.char_count_with_spaces > 10);

    // Apply all Korean linter quick-fixes via command -> zero diagnostics remain!
    let fix_res = ctrl
        .execute_command(EditorCommandId::ApplyAllLinterFixes)
        .expect("fix all");
    assert!(fix_res.document_mutated);
    let snap2 = ctrl.snapshot();
    assert!(snap2.diagnostics.is_empty());
    assert!(
        !snap2
            .toolbar
            .mask
            .contains(ToolbarStateMask::LINT_HAS_ISSUES)
    );
    let final_text = resolve_paragraph(ctrl.document(), &NodePath::body(0, 0))
        .map(editable_text)
        .unwrap_or_default();
    assert!(final_text.contains("할 수 있다"));
}

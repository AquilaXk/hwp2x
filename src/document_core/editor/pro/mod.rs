//! Rich-Editor Pro Controller (`src/document_core/editor/pro/`).
//!
//! Integrates the interactive WYSIWYG [`EditorSession`] with:
//! - [`keymap_palette`]: Configurable 3-preset keymap (`HancomHwp`, `MsWord`, `MacOs`),
//!   two-stroke chord state machine (`Ctrl+N,T`, `Ctrl+N,M`), contextual table shortcuts
//!   (`F5` -> `M`/`S`/`W`/`H`/`C`), and Korean 초성 fuzzy command palette.
//! - [`ruler_table_ui`]: Horizontal/vertical ruler indent & tab-stop drag controller with
//!   snap-to-grid, table column/row border drag resizing with minimum-cell clamping, and
//!   drag-and-drop paragraph/table-row reordering with [`DropIndicatorLine`].
//! - [`korean_linter`]: Real-time pure-Rust Korean Orthography & Spacing Linter
//!   (`한글 맞춤법/띄어쓰기 검사기`) with one-click and atomic batch quick-fixes.
//! - [`live_overlays`]: Incremental Find/Replace match highlight index, squiggle geometry ranges,
//!   collaborative remote-cursor overlays, and context-aware floating context menus.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time` (WASM-safe).

pub mod keymap_palette;
pub mod korean_linter;
pub mod live_overlays;
pub mod ruler_table_ui;

#[cfg(test)]
mod tests;

pub use keymap_palette::{
    ChordCandidate, ChordDispatchResult, CommandCategory, CommandDescriptor, CommandPalette,
    DEFAULT_CHORD_TIMEOUT_MS, EditorCommandId, HANGUL_CHOSEONG, KeyBinding, KeyCode, KeyConflict,
    KeyContextMask, KeyOverrideRecord, KeySequence, KeyStroke, KeymapEngine, KeymapPreset,
    ModifierFlags, PaletteSearchResult, decompose_hangul_syllable, extract_choseong,
    fuzzy_match_korean, is_hangul_choseong_jamo, is_pure_choseong_query, to_choseong_string,
};
pub use korean_linter::{
    KoreanLinter, LintCategory, LintDiagnostic, LintSeverity, LinterConfig, QuickFix,
    apply_all_quick_fixes, apply_quick_fix,
};
pub use live_overlays::{
    ContextMenuItem, ContextMenuTarget, FindHighlightIndex, FindIndexStats, FindMatch, FindOptions,
    FloatingContextMenu, RemoteCollaborator, RemoteCursorManager, RemoteCursorOverlay,
    SquiggleRange, SquiggleStyle, build_context_menu, build_squiggle_overlays,
    selection_for_find_match,
};
pub use ruler_table_ui::{
    DEFAULT_SNAP_GRID_HU, DEFAULT_TAB_TEAR_OFF_PX, DragReorderController, DropIndicatorLine,
    HorizontalRulerGeometry, MIN_CELL_HEIGHT_HU, MIN_CELL_WIDTH_HU, ReorderBlockBox, ReorderSource,
    RulerController, RulerDragPreview, RulerHandleKind, RulerTabStopHandle, RulerTick, RulerUnit,
    SnapConfig, TableBorderHandle, TableGeometryOverlay, TableResizeController, TableResizeMode,
    TableResizePreview, VerticalRulerGeometry, apply_grid_metrics_to_table, snap_hwp_unit,
};

use crate::document_core::DocumentCore;
use crate::document_core::commands::{CharFormatMods, ControlCodeKind, EditCommand};
use crate::document_core::editor::clipboard::{ClipboardPayload, PasteMode};
use crate::document_core::editor::commit_editor_mutation;
use crate::document_core::editor::cursor::{
    EditorPosition, NodePath, TextCoordinateMap, editable_text, resolve_paragraph,
    resolve_paragraph_mut,
};
use crate::document_core::editor::ime::{ImePreviewOverlay, dirty_region_for_path};
use crate::document_core::editor::selection::{EditorSelection, TableAddress, TableCellRange};
use crate::document_core::editor::smart_edit::EditorSession;
use crate::document_core::hit_test::{CaretPos, CaretRect};
use crate::document_core::layout_cache::DirtyRegion;
use crate::error::{Hwp2xError, Result};
use crate::model::{
    Alignment, CharShape, DocInfo, Document, HeadingKind, ParaShape, Paragraph, UnderlineKind,
};
use crate::paint::SelectionRect;
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Live Toolbar Active-State Bitmask & Format Summary
// ---------------------------------------------------------------------------

/// Compact 64-bit active-state bitmask for zero-allocation WASM/React/Desktop toolbar syncing.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ToolbarStateMask(pub u64);

impl ToolbarStateMask {
    pub const EMPTY: Self = Self(0);
    pub const BOLD: Self = Self(1 << 0);
    pub const ITALIC: Self = Self(1 << 1);
    pub const UNDERLINE: Self = Self(1 << 2);
    pub const STRIKEOUT: Self = Self(1 << 3);
    pub const SUPERSCRIPT: Self = Self(1 << 4);
    pub const SUBSCRIPT: Self = Self(1 << 5);
    pub const ALIGN_LEFT: Self = Self(1 << 6);
    pub const ALIGN_CENTER: Self = Self(1 << 7);
    pub const ALIGN_RIGHT: Self = Self(1 << 8);
    pub const ALIGN_JUSTIFY: Self = Self(1 << 9);
    pub const ALIGN_DISTRIBUTE: Self = Self(1 << 10);
    pub const LIST_BULLET: Self = Self(1 << 11);
    pub const LIST_NUMBER: Self = Self(1 << 12);
    pub const HEADING_ACTIVE: Self = Self(1 << 13);
    pub const CAN_UNDO: Self = Self(1 << 14);
    pub const CAN_REDO: Self = Self(1 << 15);
    pub const CAN_CUT: Self = Self(1 << 16);
    pub const CAN_COPY: Self = Self(1 << 17);
    pub const CAN_PASTE: Self = Self(1 << 18);
    pub const IN_TABLE: Self = Self(1 << 19);
    pub const CAN_MERGE_CELLS: Self = Self(1 << 20);
    pub const CAN_SPLIT_CELL: Self = Self(1 << 21);
    pub const HAS_SELECTION: Self = Self(1 << 22);
    pub const IME_COMPOSING: Self = Self(1 << 23);
    pub const FIND_ACTIVE: Self = Self(1 << 24);
    pub const LINT_HAS_ISSUES: Self = Self(1 << 25);
    pub const OBJECT_SELECTED: Self = Self(1 << 26);
    pub const FORMAT_PAINTER_ACTIVE: Self = Self(1 << 27);
    pub const SHOW_RULER: Self = Self(1 << 28);
    pub const SHOW_INVISIBLES: Self = Self(1 << 29);
    pub const SHOW_OUTLINE: Self = Self(1 << 30);
    pub const FOCUS_MODE: Self = Self(1 << 31);
    pub const MIXED_BOLD: Self = Self(1 << 32);
    pub const MIXED_ITALIC: Self = Self(1 << 33);
    pub const MIXED_FONT: Self = Self(1 << 34);

    #[inline]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    #[inline]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    #[inline]
    pub fn set(&mut self, flag: Self, on: bool) {
        if on {
            self.0 |= flag.0;
        } else {
            self.0 &= !flag.0;
        }
    }
}

/// Complete toolbar formatting state inspected at the active caret or selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolbarFormatSummary {
    pub mask: ToolbarStateMask,
    pub font_name: String,
    pub font_size_pt: f64,
    pub text_color: ColorRef,
    pub shade_color: Option<ColorRef>,
    pub alignment: Alignment,
    pub line_spacing_percent: i32,
    pub heading_level: Option<u8>,
    pub style_name: String,
}

/// Live status bar metrics for the editor chrome footer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusBarStats {
    pub page_current: usize,
    pub page_total: usize,
    pub section_current: usize,
    pub paragraph_current: usize,
    pub column_char: usize,
    pub char_count_with_spaces: usize,
    pub char_count_no_spaces: usize,
    pub word_count: usize,
    pub manuscript_200_pages: usize,
    pub zoom_percent: u16,
    pub keymap_preset_name: String,
    pub pending_chord: Option<String>,
    pub lint_error_count: usize,
    pub lint_warning_count: usize,
    pub lint_style_count: usize,
    pub find_match_ordinal: Option<(usize, usize)>,
    pub ime_composing: bool,
}

/// Single-frame reactive UI snapshot emitted by [`EditorController::snapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorUiSnapshot {
    pub revision: u64,
    pub toolbar: ToolbarFormatSummary,
    pub horizontal_ruler: HorizontalRulerGeometry,
    pub vertical_ruler: VerticalRulerGeometry,
    pub caret_rect: Option<CaretRect>,
    pub selection_rects: Vec<SelectionRect>,
    pub find_highlights: Vec<FindMatch>,
    pub find_current_index: Option<usize>,
    pub squiggles: Vec<SquiggleRange>,
    pub diagnostics: Vec<LintDiagnostic>,
    pub remote_cursors: Vec<RemoteCursorOverlay>,
    pub active_table_overlay: Option<TableGeometryOverlay>,
    pub drop_indicator: Option<DropIndicatorLine>,
    pub pending_chord: Option<String>,
    pub status_bar: StatusBarStats,
    pub ime_preview: Option<ImePreviewOverlay>,
}

/// Modal or floating dialog requested by an editor command (e.g. `Alt+L` -> `CharShape`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EditorDialogKind {
    CharShape,
    ParaShape,
    InsertTable,
    InsertEquation,
    InsertPicture,
    InsertShape,
    InsertTextBox,
    InsertHyperlink,
    InsertBookmark,
    InsertComment,
    TableCellBorder,
    Find,
    Replace,
    GoToPage,
    CommandPalette,
    DocumentStats,
    Print,
    ExportPdf,
}

/// Result returned from [`EditorController::dispatch_key`] or [`EditorController::execute_command`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorActionResult {
    pub handled: bool,
    pub document_mutated: bool,
    pub revision: u64,
    pub executed_command: Option<EditorCommandId>,
    pub chord_pending: Option<String>,
    pub dialog_requested: Option<EditorDialogKind>,
    pub message: Option<String>,
    pub lint_count: usize,
}

impl EditorActionResult {
    fn unhandled(revision: u64) -> Self {
        Self {
            handled: false,
            document_mutated: false,
            revision,
            executed_command: None,
            chord_pending: None,
            dialog_requested: None,
            message: None,
            lint_count: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Unified Rich-Editor Pro Controller (`EditorController`)
// ---------------------------------------------------------------------------

/// Full rich-editor controller unifying [`EditorSession`], [`KeymapEngine`], [`CommandPalette`],
/// [`RulerController`], [`TableResizeController`], [`DragReorderController`], [`KoreanLinter`],
/// [`FindHighlightIndex`], and [`RemoteCursorManager`].
#[derive(Debug, Clone)]
pub struct EditorController {
    pub session: EditorSession,
    pub keymap: KeymapEngine,
    pub palette: CommandPalette,
    pub ruler: RulerController,
    pub table_resize: TableResizeController,
    pub drag_reorder: DragReorderController,
    pub linter: KoreanLinter,
    pub find_index: FindHighlightIndex,
    pub remote_cursors: RemoteCursorManager,
    pub show_ruler: bool,
    pub show_invisibles: bool,
    pub show_outline: bool,
    pub focus_mode: bool,
    pub live_lint_enabled: bool,
    format_painter: Option<(u16, u16)>,
    last_diagnostics: Vec<LintDiagnostic>,
    last_lint_revision: u64,
}

impl EditorController {
    pub fn new(core: DocumentCore, preset: KeymapPreset) -> Self {
        Self {
            session: EditorSession::new(core),
            keymap: KeymapEngine::with_preset(preset),
            palette: CommandPalette::new(),
            ruler: RulerController::new(),
            table_resize: TableResizeController::new(),
            drag_reorder: DragReorderController::new(),
            linter: KoreanLinter::new(),
            find_index: FindHighlightIndex::new(),
            remote_cursors: RemoteCursorManager::new(),
            show_ruler: true,
            show_invisibles: false,
            show_outline: false,
            focus_mode: false,
            live_lint_enabled: true,
            format_painter: None,
            last_diagnostics: Vec::new(),
            last_lint_revision: 0,
        }
    }

    pub fn from_document(doc: Document, preset: KeymapPreset) -> Self {
        Self::new(DocumentCore::new(doc), preset)
    }

    pub fn document(&self) -> &Document {
        self.session.document()
    }

    pub fn revision(&self) -> u64 {
        self.session.revision()
    }

    pub fn switch_keymap_preset(&mut self, preset: KeymapPreset) {
        self.keymap.switch_preset(preset);
    }

    /// Compute the currently active [`KeyContextMask`] from selection and overlay state.
    pub fn active_contexts(&self) -> KeyContextMask {
        let mut ctx = KeyContextMask::GLOBAL;
        match self.session.selection() {
            EditorSelection::ObjectSelection(_) => {
                ctx = ctx.union(KeyContextMask::OBJECT_SELECTED);
            }
            EditorSelection::TableCellRange(_) => {
                ctx = ctx
                    .union(KeyContextMask::TEXT_EDITOR)
                    .union(KeyContextMask::TABLE_CELL)
                    .union(KeyContextMask::TABLE_CELL_SELECTED);
            }
            EditorSelection::Caret(pos) => {
                ctx = ctx.union(KeyContextMask::TEXT_EDITOR);
                if pos.path.is_in_table() {
                    ctx = ctx.union(KeyContextMask::TABLE_CELL);
                }
                if matches!(pos.path, NodePath::HeaderFooter { .. }) {
                    ctx = ctx.union(KeyContextMask::HEADER_FOOTER);
                }
            }
            EditorSelection::TextRange(r) => {
                ctx = ctx.union(KeyContextMask::TEXT_EDITOR);
                if r.focus.path.is_in_table() {
                    ctx = ctx.union(KeyContextMask::TABLE_CELL);
                }
            }
            EditorSelection::MultiRange(set) => {
                ctx = ctx.union(KeyContextMask::TEXT_EDITOR);
                if set.primary().focus.path.is_in_table() {
                    ctx = ctx.union(KeyContextMask::TABLE_CELL);
                }
            }
        }
        if self.find_index.is_active() {
            ctx = ctx.union(KeyContextMask::FIND_BAR_OPEN);
        }
        ctx
    }

    /// Dispatch a keyboard [`KeyStroke`] through the active [`KeymapEngine`] (handling two-stroke
    /// chords like `Ctrl+N,T`, contextual `F5`/`M`/`S`, and executing the matched command).
    pub fn dispatch_key(&mut self, stroke: KeyStroke, now_ms: u64) -> Result<EditorActionResult> {
        let ctx = self.active_contexts();
        match self.keymap.handle_key(stroke, ctx, now_ms) {
            ChordDispatchResult::Executed { command, .. } => self.execute_command(command),
            ChordDispatchResult::ChordPending { prefix, candidates } => Ok(EditorActionResult {
                handled: true,
                document_mutated: false,
                revision: self.revision(),
                executed_command: None,
                chord_pending: Some(format!(
                    "{}, ... ({} options)",
                    prefix.format_human(self.keymap.preset().uses_mac_symbols()),
                    candidates.len()
                )),
                dialog_requested: None,
                message: Some("Waiting for second chord stroke".to_string()),
                lint_count: self.last_diagnostics.len(),
            }),
            ChordDispatchResult::ChordCancelled { prefix } => Ok(EditorActionResult {
                handled: true,
                document_mutated: false,
                revision: self.revision(),
                executed_command: None,
                chord_pending: None,
                dialog_requested: None,
                message: Some(format!("Chord {prefix} cancelled")),
                lint_count: self.last_diagnostics.len(),
            }),
            ChordDispatchResult::Unbound => Ok(EditorActionResult::unhandled(self.revision())),
        }
    }

    /// Insert text through [`EditorSession`], incrementally updating Find highlights, Linter cache,
    /// and collaborative remote cursor offsets.
    pub fn insert_text(&mut self, text: &str) -> Result<EditorActionResult> {
        let rev_before = self.revision();
        let edit_pos = self.session.selection().primary_position();
        let deleted_len = match self.session.selection() {
            EditorSelection::TextRange(r) => {
                let (s, e) = r.ordered();
                if s.path == e.path {
                    e.byte_offset.saturating_sub(s.byte_offset)
                } else {
                    0
                }
            }
            _ => 0,
        };
        let start_byte = match self.session.selection() {
            EditorSelection::TextRange(r) => r.ordered().0.byte_offset,
            _ => edit_pos.as_ref().map_or(0, |p| p.byte_offset),
        };

        self.session.insert_text(text)?;

        if let Some(pos) = &edit_pos {
            self.find_index.invalidate_paragraph(&pos.path);
            self.linter.invalidate_paragraph(&pos.path);
            self.remote_cursors.transform_after_local_edit(
                &pos.path,
                start_byte,
                deleted_len,
                text.len(),
            );
        } else {
            self.find_index.invalidate_all();
        }

        if self.live_lint_enabled {
            self.refresh_lint_if_needed();
        }

        Ok(EditorActionResult {
            handled: true,
            document_mutated: self.revision() != rev_before,
            revision: self.revision(),
            executed_command: None,
            chord_pending: None,
            dialog_requested: None,
            message: None,
            lint_count: self.last_diagnostics.len(),
        })
    }

    /// Fuzzy-search the command palette using Korean 초성, Korean title, English title, and keywords.
    pub fn search_palette(&self, query: &str, limit: usize) -> Vec<PaletteSearchResult> {
        self.palette
            .search(query, self.active_contexts(), &self.keymap, limit)
    }

    /// Execute any [`EditorCommandId`] directly (from keymap, toolbar button, context menu, or palette).
    pub fn execute_command(&mut self, command: EditorCommandId) -> Result<EditorActionResult> {
        let rev_before = self.revision();
        self.palette.record_execution(command);

        let mut dialog_requested: Option<EditorDialogKind> = None;
        let mut message: Option<String> = None;

        match command {
            // ── File / Dialogs ──────────────────────────────────────────
            EditorCommandId::SaveDocument => {
                message = Some("Save requested".to_string());
            }
            EditorCommandId::ExportPdf => {
                dialog_requested = Some(EditorDialogKind::ExportPdf);
            }
            EditorCommandId::PrintDocument => {
                dialog_requested = Some(EditorDialogKind::Print);
            }
            EditorCommandId::OpenCharShapeDialog => {
                dialog_requested = Some(EditorDialogKind::CharShape);
            }
            EditorCommandId::OpenParaShapeDialog => {
                dialog_requested = Some(EditorDialogKind::ParaShape);
            }
            EditorCommandId::TableCellBorderDialog => {
                dialog_requested = Some(EditorDialogKind::TableCellBorder);
            }
            EditorCommandId::OpenFind => {
                dialog_requested = Some(EditorDialogKind::Find);
            }
            EditorCommandId::OpenReplace => {
                dialog_requested = Some(EditorDialogKind::Replace);
            }
            EditorCommandId::GoToPage => {
                dialog_requested = Some(EditorDialogKind::GoToPage);
            }
            EditorCommandId::OpenCommandPalette => {
                dialog_requested = Some(EditorDialogKind::CommandPalette);
            }
            EditorCommandId::ShowDocumentStats => {
                dialog_requested = Some(EditorDialogKind::DocumentStats);
            }
            EditorCommandId::InsertPicture => {
                dialog_requested = Some(EditorDialogKind::InsertPicture);
            }
            EditorCommandId::InsertShape => {
                dialog_requested = Some(EditorDialogKind::InsertShape);
            }
            EditorCommandId::InsertTextBox => {
                dialog_requested = Some(EditorDialogKind::InsertTextBox);
            }
            EditorCommandId::InsertHyperlink => {
                dialog_requested = Some(EditorDialogKind::InsertHyperlink);
            }
            EditorCommandId::InsertBookmark => {
                dialog_requested = Some(EditorDialogKind::InsertBookmark);
            }
            EditorCommandId::InsertComment => {
                dialog_requested = Some(EditorDialogKind::InsertComment);
            }
            EditorCommandId::InsertFootnote
            | EditorCommandId::InsertEndnote
            | EditorCommandId::InsertHeaderFooter
            | EditorCommandId::InsertPageNumber => {
                message = Some(format!("Command {command:?} ready"));
            }

            // ── Undo / Redo / Clipboard / SelectAll ─────────────────────
            EditorCommandId::Undo => {
                let undone = self.session.undo()?;
                if undone {
                    self.find_index.invalidate_all();
                    self.linter.clear_cache();
                }
            }
            EditorCommandId::Redo => {
                let redone = self.session.redo()?;
                if redone {
                    self.find_index.invalidate_all();
                    self.linter.clear_cache();
                }
            }
            EditorCommandId::Cut => {
                let _ = self.session.cut()?;
                self.find_index.invalidate_all();
            }
            EditorCommandId::Copy => {
                let _ = self.session.copy();
            }
            EditorCommandId::Paste => {
                if let Some(payload) = self.session.clipboard_history().last().cloned() {
                    let _ = self.session.paste(&payload, PasteMode::Default)?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::PastePlainText => {
                if let Some(payload) = self.session.clipboard_history().last().cloned() {
                    let plain = ClipboardPayload::from_plain_text(payload.plain_text);
                    let _ = self.session.paste(&plain, PasteMode::PlainTextOnly)?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::SelectAll => {
                let doc = self.session.document();
                if let Some(last_sec) = doc.sections.len().checked_sub(1) {
                    let last_para = doc.sections[last_sec].paragraphs.len().saturating_sub(1);
                    let end_byte = doc.sections[last_sec]
                        .paragraphs
                        .get(last_para)
                        .map_or(0, |p| editable_text(p).len());
                    self.session.set_selection(EditorSelection::text_range(
                        EditorPosition::body(0, 0, 0),
                        EditorPosition::body(last_sec, last_para, end_byte),
                    ));
                }
            }

            // ── Structural Paragraph Editing ────────────────────────────
            EditorCommandId::DuplicateParagraph => {
                if let Some(pos) = self.session.selection().primary_position()
                    && let NodePath::Body { section, paragraph } = pos.path
                {
                    let dirty = DirtyRegion::Section { section };
                    commit_editor_mutation(
                        &mut self.session.core,
                        "DuplicateParagraph",
                        dirty,
                        |doc| {
                            let sec = doc.sections.get_mut(section).ok_or_else(|| {
                                Hwp2xError::InvalidIndex("Section out of bounds".to_string())
                            })?;
                            let cloned =
                                sec.paragraphs.get(paragraph).cloned().ok_or_else(|| {
                                    Hwp2xError::InvalidIndex("Paragraph out of bounds".to_string())
                                })?;
                            sec.paragraphs.insert(paragraph + 1, cloned);
                            Ok(())
                        },
                    )?;
                    self.session
                        .set_caret(EditorPosition::body(section, paragraph + 1, 0));
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::DeleteLine => {
                if let Some(pos) = self.session.selection().primary_position()
                    && let NodePath::Body { section, paragraph } = pos.path
                {
                    let dirty = DirtyRegion::Section { section };
                    commit_editor_mutation(
                        &mut self.session.core,
                        "DeleteParagraph",
                        dirty,
                        |doc| {
                            let sec = doc.sections.get_mut(section).ok_or_else(|| {
                                Hwp2xError::InvalidIndex("Section out of bounds".to_string())
                            })?;
                            if sec.paragraphs.len() > 1 && paragraph < sec.paragraphs.len() {
                                sec.paragraphs.remove(paragraph);
                            } else if let Some(p) = sec.paragraphs.get_mut(paragraph) {
                                p.runs.clear();
                                p.line_segs.clear();
                            }
                            Ok(())
                        },
                    )?;
                    let next_p = paragraph.min(
                        self.document()
                            .sections
                            .get(section)
                            .map_or(0, |s| s.paragraphs.len().saturating_sub(1)),
                    );
                    self.session
                        .set_caret(EditorPosition::body(section, next_p, 0));
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::MoveParagraphUp => {
                if let Some(pos) = self.session.selection().primary_position()
                    && let NodePath::Body { section, paragraph } = pos.path
                    && paragraph > 0
                {
                    self.session.core.execute(EditCommand::MoveParagraph {
                        section,
                        from: paragraph,
                        to: paragraph - 1,
                    })?;
                    self.session.set_caret(EditorPosition::body(
                        section,
                        paragraph - 1,
                        pos.byte_offset,
                    ));
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::MoveParagraphDown => {
                if let Some(pos) = self.session.selection().primary_position()
                    && let NodePath::Body { section, paragraph } = pos.path
                {
                    let count = self
                        .document()
                        .sections
                        .get(section)
                        .map_or(0, |s| s.paragraphs.len());
                    if paragraph + 1 < count {
                        self.session.core.execute(EditCommand::MoveParagraph {
                            section,
                            from: paragraph,
                            to: paragraph + 1,
                        })?;
                        self.session.set_caret(EditorPosition::body(
                            section,
                            paragraph + 1,
                            pos.byte_offset,
                        ));
                        self.find_index.invalidate_all();
                    }
                }
            }
            EditorCommandId::InsertPageBreak => {
                if let Some(pos) = self.session.selection().primary_position()
                    && let NodePath::Body { section, paragraph } = pos.path
                {
                    let char_off = self.byte_to_char_offset(&pos.path, pos.byte_offset);
                    self.session.core.execute(EditCommand::InsertControlCode {
                        section,
                        paragraph,
                        char_offset: char_off,
                        kind: ControlCodeKind::PageBreak,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::InsertLineBreak => {
                if let Some(pos) = self.session.selection().primary_position()
                    && let NodePath::Body { section, paragraph } = pos.path
                {
                    let char_off = self.byte_to_char_offset(&pos.path, pos.byte_offset);
                    self.session.core.execute(EditCommand::InsertControlCode {
                        section,
                        paragraph,
                        char_offset: char_off,
                        kind: ControlCodeKind::LineBreak,
                    })?;
                    self.find_index.invalidate_paragraph(&pos.path);
                }
            }

            // ── Character Formatting Toggles ────────────────────────────
            EditorCommandId::ToggleBold => {
                let active = self.current_char_shape().bold;
                self.apply_char_format_mods(CharFormatMods {
                    bold: Some(!active),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::ToggleItalic => {
                let active = self.current_char_shape().italic;
                self.apply_char_format_mods(CharFormatMods {
                    italic: Some(!active),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::ToggleUnderline => {
                let active = self.current_char_shape().underline != UnderlineKind::None;
                self.apply_char_format_mods(CharFormatMods {
                    underline: Some(if active {
                        UnderlineKind::None
                    } else {
                        UnderlineKind::Bottom
                    }),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::ToggleStrikeout => {
                let active = self.current_char_shape().strikeout;
                self.apply_char_format_mods(CharFormatMods {
                    strikeout: Some(!active),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::ToggleSuperscript => {
                let active = self.current_char_shape().superscript;
                self.apply_char_format_mods(CharFormatMods {
                    superscript: Some(!active),
                    subscript: Some(false),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::ToggleSubscript => {
                let active = self.current_char_shape().subscript;
                self.apply_char_format_mods(CharFormatMods {
                    subscript: Some(!active),
                    superscript: Some(false),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::IncreaseFontSize => {
                let next_pt = (self.current_char_shape().base_size.to_pt() + 1.0).min(144.0);
                self.apply_char_format_mods(CharFormatMods {
                    font_size_pt: Some(next_pt),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::DecreaseFontSize => {
                let next_pt = (self.current_char_shape().base_size.to_pt() - 1.0).max(6.0);
                self.apply_char_format_mods(CharFormatMods {
                    font_size_pt: Some(next_pt),
                    ..CharFormatMods::default()
                })?;
            }
            EditorCommandId::ClearFormatting => {
                self.apply_char_format_mods(CharFormatMods {
                    bold: Some(false),
                    italic: Some(false),
                    underline: Some(UnderlineKind::None),
                    strikeout: Some(false),
                    superscript: Some(false),
                    subscript: Some(false),
                    font_size_pt: Some(10.0),
                    text_color: Some(ColorRef::BLACK),
                    shade_color: Some(None),
                    font_name: None,
                })?;
            }
            EditorCommandId::CopyFormat => {
                let (cs_id, ps_id) = self.active_shape_ids();
                self.format_painter = Some((cs_id, ps_id));
                message = Some("Format copied".to_string());
            }
            EditorCommandId::PasteFormat => {
                if let Some((cs_id, ps_id)) = self.format_painter
                    && let Some(pos) = self.session.selection().primary_position()
                {
                    let dirty = dirty_region_for_path(&pos.path);
                    let path_clone = pos.path.clone();
                    commit_editor_mutation(&mut self.session.core, "PasteFormat", dirty, |doc| {
                        if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                            p.para_shape_id = ps_id;
                            for r in &mut p.runs {
                                r.char_shape_id = cs_id;
                            }
                        }
                        Ok(())
                    })?;
                }
            }

            // ── Paragraph Formatting ────────────────────────────────────
            EditorCommandId::AlignLeft => self.mutate_active_para_shape(|ps| {
                ps.alignment = Alignment::Left;
            })?,
            EditorCommandId::AlignCenter => self.mutate_active_para_shape(|ps| {
                ps.alignment = Alignment::Center;
            })?,
            EditorCommandId::AlignRight => self.mutate_active_para_shape(|ps| {
                ps.alignment = Alignment::Right;
            })?,
            EditorCommandId::AlignJustify => self.mutate_active_para_shape(|ps| {
                ps.alignment = Alignment::Justify;
            })?,
            EditorCommandId::AlignDistribute => self.mutate_active_para_shape(|ps| {
                ps.alignment = Alignment::Distribute;
            })?,
            EditorCommandId::IncreaseIndent => self.mutate_active_para_shape(|ps| {
                ps.margin_left = HwpUnit::new(ps.margin_left.raw().saturating_add(2_000));
            })?,
            EditorCommandId::DecreaseIndent => self.mutate_active_para_shape(|ps| {
                ps.margin_left = HwpUnit::new((ps.margin_left.raw() - 2_000).max(0));
            })?,
            EditorCommandId::ToggleBulletList => self.mutate_active_para_shape(|ps| {
                if ps.heading_kind == HeadingKind::Bullet {
                    ps.heading_kind = HeadingKind::None;
                } else {
                    ps.heading_kind = HeadingKind::Bullet;
                    ps.heading_id = 0;
                }
            })?,
            EditorCommandId::ToggleNumberList => self.mutate_active_para_shape(|ps| {
                if ps.heading_kind == HeadingKind::Number {
                    ps.heading_kind = HeadingKind::None;
                } else {
                    ps.heading_kind = HeadingKind::Number;
                    ps.heading_id = 0;
                }
            })?,
            EditorCommandId::IncreaseLineSpacing => self.mutate_active_para_shape(|ps| {
                ps.line_spacing_value = (ps.line_spacing_value + 10).min(400);
            })?,
            EditorCommandId::DecreaseLineSpacing => self.mutate_active_para_shape(|ps| {
                ps.line_spacing_value = (ps.line_spacing_value - 10).max(100);
            })?,
            EditorCommandId::ApplyHeading1 => self.mutate_active_para_shape(|ps| {
                ps.heading_kind = HeadingKind::Outline;
                ps.heading_level = 0;
            })?,
            EditorCommandId::ApplyHeading2 => self.mutate_active_para_shape(|ps| {
                ps.heading_kind = HeadingKind::Outline;
                ps.heading_level = 1;
            })?,
            EditorCommandId::ApplyHeading3 => self.mutate_active_para_shape(|ps| {
                ps.heading_kind = HeadingKind::Outline;
                ps.heading_level = 2;
            })?,
            EditorCommandId::ApplyNormalStyle => self.mutate_active_para_shape(|ps| {
                ps.heading_kind = HeadingKind::None;
                ps.heading_level = 0;
            })?,

            // ── Insert Table & Equation (`Ctrl+N,T`, `Ctrl+N,M`) ────────
            EditorCommandId::InsertTable => {
                let (section, insert_idx) = match self.session.selection().primary_position() {
                    Some(pos) => (
                        pos.path.section_index(),
                        pos.path.root_paragraph_index().map_or(0, |p| p + 1),
                    ),
                    None => (0, 0),
                };
                let para_len = self
                    .document()
                    .sections
                    .get(section)
                    .map_or(0, |s| s.paragraphs.len());
                let clamped_idx = insert_idx.min(para_len);
                self.session.core.execute(EditCommand::InsertTable {
                    section,
                    paragraph_index: clamped_idx,
                    rows: 3,
                    cols: 3,
                })?;
                self.session.set_caret(EditorPosition::new(
                    NodePath::table_cell(section, clamped_idx, 0, 0, 0, 0),
                    0,
                ));
                self.find_index.invalidate_all();
                dialog_requested = Some(EditorDialogKind::InsertTable);
            }
            EditorCommandId::InsertEquation => {
                let (section, insert_idx) = match self.session.selection().primary_position() {
                    Some(pos) => (
                        pos.path.section_index(),
                        pos.path.root_paragraph_index().map_or(0, |p| p + 1),
                    ),
                    None => (0, 0),
                };
                let para_len = self
                    .document()
                    .sections
                    .get(section)
                    .map_or(0, |s| s.paragraphs.len());
                let clamped_idx = insert_idx.min(para_len);
                self.session.core.execute(EditCommand::InsertEquation {
                    section,
                    paragraph_index: clamped_idx,
                    script: "a^2 + b^2 = c^2".to_string(),
                })?;
                self.session
                    .set_caret(EditorPosition::body(section, clamped_idx, 0));
                self.find_index.invalidate_all();
                dialog_requested = Some(EditorDialogKind::InsertEquation);
            }

            // ── Table Operations (`F5`, `M`, `S`, `W`, `H`, AutoSum) ────
            EditorCommandId::TableSelectCellF5 => {
                self.session.tap_f5()?;
            }
            EditorCommandId::TableSelectAll => {
                if let Some((addr, _, _)) = self.active_table_context()
                    && let Some(tbl) = addr.resolve(self.document()).cloned()
                {
                    let cr = TableCellRange::entire_table(&tbl, addr);
                    self.session
                        .set_selection(EditorSelection::TableCellRange(cr));
                }
            }
            EditorCommandId::TableMergeCells => {
                if let EditorSelection::TableCellRange(cr) = self.session.selection().clone()
                    && cr.covered_anchors.len() >= 2
                    && cr.table_path.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::MergeTableCells {
                        section: cr.table_path.section,
                        paragraph: cr.table_path.paragraph,
                        table_index: cr.table_path.table_idx,
                        r1: cr.start_row,
                        c1: cr.start_col,
                        r2: cr.end_row,
                        c2: cr.end_col,
                    })?;
                    if let Some(tbl) = cr.table_path.resolve(self.document()).cloned() {
                        let next = TableCellRange::single_cell(
                            &tbl,
                            cr.table_path,
                            cr.start_row,
                            cr.start_col,
                        );
                        self.session
                            .set_selection(EditorSelection::TableCellRange(next));
                    }
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableSplitCell => {
                if let Some((addr, r, c)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::SplitTableCell {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        row: r,
                        col: c,
                        split_rows: 1,
                        split_cols: 2,
                    })?;
                    self.session
                        .set_caret(EditorPosition::new(addr.cell_node_path(r, c, 0), 0));
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableInsertRowAbove => {
                if let Some((addr, r, _)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::InsertTableRow {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        at_row: r,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableInsertRowBelow => {
                if let Some((addr, r, _)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::InsertTableRow {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        at_row: r + 1,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableInsertColLeft => {
                if let Some((addr, _, c)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::InsertTableColumn {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        at_col: c,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableInsertColRight => {
                if let Some((addr, _, c)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::InsertTableColumn {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        at_col: c + 1,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableDeleteRow => {
                if let Some((addr, r, _)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::DeleteTableRow {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        row: r,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableDeleteCol => {
                if let Some((addr, _, c)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session.core.execute(EditCommand::DeleteTableColumn {
                        section: addr.section,
                        paragraph: addr.paragraph,
                        table_index: addr.table_idx,
                        col: c,
                    })?;
                    self.find_index.invalidate_all();
                }
            }
            EditorCommandId::TableEqualizeColWidths => {
                if let Some((addr, _, _)) = self.active_table_context() {
                    let dirty = DirtyRegion::Paragraph {
                        section: addr.section,
                        paragraph: addr.paragraph,
                    };
                    commit_editor_mutation(
                        &mut self.session.core,
                        "TableEqualizeColWidths",
                        dirty,
                        |doc| {
                            if let Some(tbl) = addr.resolve_mut(doc) {
                                let (cols, rows) = TableResizeController::extract_grid_metrics(tbl);
                                let total_w: i32 = cols.iter().sum();
                                let n = cols.len().max(1) as i32;
                                let avg = (total_w / n).max(MIN_CELL_WIDTH_HU);
                                let equal_cols = vec![avg; cols.len()];
                                apply_grid_metrics_to_table(tbl, &equal_cols, &rows);
                            }
                            Ok(())
                        },
                    )?;
                }
            }
            EditorCommandId::TableEqualizeRowHeights => {
                if let Some((addr, _, _)) = self.active_table_context() {
                    let dirty = DirtyRegion::Paragraph {
                        section: addr.section,
                        paragraph: addr.paragraph,
                    };
                    commit_editor_mutation(
                        &mut self.session.core,
                        "TableEqualizeRowHeights",
                        dirty,
                        |doc| {
                            if let Some(tbl) = addr.resolve_mut(doc) {
                                let (cols, rows) = TableResizeController::extract_grid_metrics(tbl);
                                let total_h: i32 = rows.iter().sum();
                                let n = rows.len().max(1) as i32;
                                let avg = (total_h / n).max(MIN_CELL_HEIGHT_HU);
                                let equal_rows = vec![avg; rows.len()];
                                apply_grid_metrics_to_table(tbl, &cols, &equal_rows);
                            }
                            Ok(())
                        },
                    )?;
                }
            }
            EditorCommandId::TableAutoSum => {
                if let Some((addr, r, c)) = self.active_table_context()
                    && addr.cell_path_prefix.is_empty()
                {
                    self.session
                        .core
                        .execute(EditCommand::SetTableCellFormula {
                            section: addr.section,
                            paragraph: addr.paragraph,
                            table_index: addr.table_idx,
                            row: r,
                            col: c,
                            formula: Some("=SUM(ABOVE)".to_string()),
                        })?;
                    self.session.core.execute(EditCommand::RecalculateTables)?;
                }
            }

            // ── Find Navigation ─────────────────────────────────────────
            EditorCommandId::FindNext => {
                let ts = self.session.core.text_source_table();
                self.find_index.sync_with_document(
                    self.session.document(),
                    self.revision(),
                    Some(&ts),
                );
                if let Some(m) = self.find_index.next_match().cloned() {
                    self.session.set_selection(selection_for_find_match(&m));
                }
            }
            EditorCommandId::FindPrevious => {
                let ts = self.session.core.text_source_table();
                self.find_index.sync_with_document(
                    self.session.document(),
                    self.revision(),
                    Some(&ts),
                );
                if let Some(m) = self.find_index.prev_match().cloned() {
                    self.session.set_selection(selection_for_find_match(&m));
                }
            }

            // ── Korean Linter & View Toggles ────────────────────────────
            EditorCommandId::RunKoreanLinter => {
                let diags = self.lint_document();
                message = Some(format!("맞춤법/띄어쓰기 검사 완료: {}건 발견", diags.len()));
            }
            EditorCommandId::ApplyAllLinterFixes => {
                let fixed = self.apply_all_lint_fixes()?;
                message = Some(format!("맞춤법 일괄 수정 완료: {fixed}건 적용"));
            }
            EditorCommandId::ToggleShowInvisibles => {
                self.show_invisibles = !self.show_invisibles;
            }
            EditorCommandId::ToggleRuler => {
                self.show_ruler = !self.show_ruler;
            }
            EditorCommandId::ToggleOutlinePanel => {
                self.show_outline = !self.show_outline;
            }
            EditorCommandId::ToggleFocusMode => {
                self.focus_mode = !self.focus_mode;
            }
            EditorCommandId::ZoomIn => {
                self.session.viewport.zoom_scale =
                    (self.session.viewport.zoom_scale + 0.1).min(4.0);
            }
            EditorCommandId::ZoomOut => {
                self.session.viewport.zoom_scale =
                    (self.session.viewport.zoom_scale - 0.1).max(0.25);
            }
            EditorCommandId::ZoomReset => {
                self.session.viewport.zoom_scale = 1.0;
            }
        }

        if self.live_lint_enabled && self.revision() != rev_before {
            self.refresh_lint_if_needed();
        }

        Ok(EditorActionResult {
            handled: true,
            document_mutated: self.revision() != rev_before,
            revision: self.revision(),
            executed_command: Some(command),
            chord_pending: self.keymap.pending_chord_hint(),
            dialog_requested,
            message,
            lint_count: self.last_diagnostics.len(),
        })
    }

    /// Run a live Find query, sync highlights, and select the first match.
    pub fn find(&mut self, query: impl Into<String>, opts: FindOptions) -> usize {
        self.find_index.set_query(query, opts);
        let ts = self.session.core.text_source_table();
        self.find_index
            .sync_with_document(self.session.document(), self.revision(), Some(&ts));
        if let Some(m) = self.find_index.current_match().cloned() {
            self.session.set_selection(selection_for_find_match(&m));
        }
        self.find_index.match_count()
    }

    /// Run the Korean orthography & spacing linter incrementally across the document.
    pub fn lint_document(&mut self) -> Vec<LintDiagnostic> {
        let diags = self.linter.lint_document(self.session.document());
        self.last_diagnostics = diags.clone();
        self.last_lint_revision = self.revision();
        diags
    }

    /// Apply a specific one-click quick-fix by `(diagnostic_id, fix_index)`.
    pub fn apply_lint_fix(&mut self, diagnostic_id: u64, fix_index: usize) -> Result<bool> {
        let Some(diag) = self
            .last_diagnostics
            .iter()
            .find(|d| d.id == diagnostic_id)
            .cloned()
        else {
            return Ok(false);
        };
        let new_pos = apply_quick_fix(&mut self.session.core, &diag, fix_index)?;
        self.session.set_caret(new_pos);
        self.linter.invalidate_paragraph(&diag.path);
        self.find_index.invalidate_paragraph(&diag.path);
        self.refresh_lint_if_needed();
        Ok(true)
    }

    /// Apply all primary Korean linter quick-fixes atomically in a single Undo transaction.
    pub fn apply_all_lint_fixes(&mut self) -> Result<usize> {
        let diags = self.lint_document();
        let applied = apply_all_quick_fixes(&mut self.session.core, &diags)?;
        if applied > 0 {
            self.linter.clear_cache();
            self.find_index.invalidate_all();
            self.refresh_lint_if_needed();
        }
        Ok(applied)
    }

    /// Build a context-aware floating context menu at page coordinate `(x_px, y_px)`.
    pub fn context_menu_at(
        &mut self,
        page_idx: usize,
        x_px: f64,
        y_px: f64,
    ) -> FloatingContextMenu {
        if self.live_lint_enabled {
            self.refresh_lint_if_needed();
        }
        let hit = self.session.hit_test_scene(page_idx, x_px, y_px, 6.0);
        build_context_menu(
            &self.session,
            &self.keymap,
            &self.last_diagnostics,
            &hit,
            x_px,
            y_px,
        )
    }

    /// Produce a complete reactive [`EditorUiSnapshot`] for one frame of UI rendering.
    pub fn snapshot(&mut self) -> EditorUiSnapshot {
        let rev = self.revision();
        let ts = self.session.core.text_source_table();

        self.find_index
            .sync_with_document(self.session.document(), rev, Some(&ts));
        if self.live_lint_enabled {
            self.refresh_lint_if_needed();
        }

        let toolbar = self.compute_toolbar_summary();
        let active_path = self
            .session
            .selection()
            .primary_position()
            .map_or_else(NodePath::default, |p| p.path);
        let zoom = self.session.viewport.zoom_scale;

        let horizontal_ruler =
            self.ruler
                .horizontal_geometry(self.session.document(), &active_path, zoom);
        let vertical_ruler = self.ruler.vertical_geometry(
            self.session.document(),
            active_path.section_index(),
            zoom,
        );

        let selection_rects = self
            .session
            .selection()
            .project_selection_rects(self.session.document(), &ts);

        let caret_rect = self.session.selection().primary_position().and_then(|pos| {
            if let NodePath::Body { section, paragraph } = pos.path {
                let char_off = self.byte_to_char_offset(&pos.path, pos.byte_offset);
                self.session
                    .core
                    .caret_geometry(CaretPos::new(section, paragraph, char_off))
            } else {
                None
            }
        });

        let squiggles = build_squiggle_overlays(&self.last_diagnostics, Some(&ts));
        let remote_cursors = self.remote_cursors.compute_overlays(&self.session.core);

        let active_table_overlay = self.active_table_context().and_then(|(addr, _, _)| {
            let page_idx = caret_rect.map_or(0, |c| c.page_idx);
            self.table_resize.build_overlay(
                self.session.document(),
                &addr,
                page_idx,
                horizontal_ruler.content_left_px,
                vertical_ruler.content_top_px,
                zoom,
            )
        });

        let stats = self.session.query_document_stats();
        let mut lint_errors = 0usize;
        let mut lint_warnings = 0usize;
        let mut lint_styles = 0usize;
        for d in &self.last_diagnostics {
            match d.severity {
                LintSeverity::Error => lint_errors += 1,
                LintSeverity::Warning => lint_warnings += 1,
                LintSeverity::Style => lint_styles += 1,
            }
        }

        let pos = self
            .session
            .selection()
            .primary_position()
            .unwrap_or_default();
        let col_char = self.byte_to_char_offset(&pos.path, pos.byte_offset);

        let status_bar = StatusBarStats {
            page_current: caret_rect.map_or(1, |c| c.page_idx + 1),
            page_total: stats.page_count.max(1),
            section_current: pos.path.section_index() + 1,
            paragraph_current: pos.path.root_paragraph_index().unwrap_or(0) + 1,
            column_char: col_char + 1,
            char_count_with_spaces: stats.char_count_with_spaces,
            char_count_no_spaces: stats.char_count_no_spaces,
            word_count: stats.word_count,
            manuscript_200_pages: stats.manuscript_200_pages,
            zoom_percent: (zoom * 100.0).round().clamp(10.0, 500.0) as u16,
            keymap_preset_name: self.keymap.preset().display_name().to_string(),
            pending_chord: self.keymap.pending_chord_hint(),
            lint_error_count: lint_errors,
            lint_warning_count: lint_warnings,
            lint_style_count: lint_styles,
            find_match_ordinal: self.find_index.current_ordinal(),
            ime_composing: self.session.ime.is_composing(),
        };

        EditorUiSnapshot {
            revision: rev,
            toolbar,
            horizontal_ruler,
            vertical_ruler,
            caret_rect,
            selection_rects,
            find_highlights: self.find_index.matches().to_vec(),
            find_current_index: self.find_index.current_index(),
            squiggles,
            diagnostics: self.last_diagnostics.clone(),
            remote_cursors,
            active_table_overlay,
            drop_indicator: self.drag_reorder.current_indicator().cloned(),
            pending_chord: self.keymap.pending_chord_hint(),
            status_bar,
            ime_preview: self.session.ime_preview(),
        }
    }

    // ── Internal Helpers ────────────────────────────────────────────────────

    fn refresh_lint_if_needed(&mut self) {
        if self.last_lint_revision != self.revision() {
            let _ = self.lint_document();
        }
    }

    fn active_table_context(&self) -> Option<(TableAddress, usize, usize)> {
        match self.session.selection() {
            EditorSelection::TableCellRange(cr) => {
                Some((cr.table_path.clone(), cr.start_row, cr.start_col))
            }
            other => other
                .primary_position()
                .and_then(|p| TableAddress::from_cell_node_path(&p.path)),
        }
    }

    fn active_shape_ids(&self) -> (u16, u16) {
        let doc = self.session.document();
        let Some(pos) = self.session.selection().primary_position() else {
            return (0, 0);
        };
        let cs_id = super::char_shape_at_position(doc, &pos);
        let ps_id = resolve_paragraph(doc, &pos.path).map_or(0, |p| p.para_shape_id);
        (cs_id, ps_id)
    }

    fn current_char_shape(&self) -> CharShape {
        let (cs_id, _) = self.active_shape_ids();
        self.session.document().doc_info.char_shape(cs_id)
    }

    fn byte_to_char_offset(&self, path: &NodePath, byte_offset: usize) -> usize {
        resolve_paragraph(self.session.document(), path).map_or(0, |p| {
            TextCoordinateMap::build(&editable_text(p)).utf8_to_char_index(byte_offset)
        })
    }

    fn apply_char_format_mods(&mut self, mods: CharFormatMods) -> Result<()> {
        // Fast path: Body text selection -> delegate to CQRS `EditCommand::ApplyCharFormat`.
        if let EditorSelection::TextRange(range) = self.session.selection()
            && !range.is_collapsed()
        {
            let (s, e) = range.ordered();
            if let (
                NodePath::Body {
                    section: s0,
                    paragraph: p0,
                },
                NodePath::Body {
                    section: s1,
                    paragraph: p1,
                },
            ) = (&s.path, &e.path)
                && s0 == s1
                && p0 == p1
            {
                let start_char = self.byte_to_char_offset(&s.path, s.byte_offset);
                let end_char = self.byte_to_char_offset(&e.path, e.byte_offset);
                if start_char < end_char {
                    return self.session.core.execute(EditCommand::ApplyCharFormat {
                        section: *s0,
                        paragraph: *p0,
                        start_char,
                        end_char,
                        mods,
                    });
                }
            }
        }

        // Collapsed caret or cell paragraph -> apply across active paragraph runs atomically.
        let Some(pos) = self.session.selection().primary_position() else {
            return Ok(());
        };
        let path_clone = pos.path.clone();
        let dirty = dirty_region_for_path(&path_clone);

        commit_editor_mutation(
            &mut self.session.core,
            "ApplyCharFormatParagraph",
            dirty,
            |doc| {
                let cs_id = super::char_shape_at_position(doc, &pos);
                let mut cs = doc.doc_info.char_shape(cs_id);
                apply_mods_to_char_shape(&mut doc.doc_info, &mut cs, &mods);
                let new_cs_id = intern_char_shape(&mut doc.doc_info, cs);
                if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                    if p.runs.is_empty() {
                        p.runs.push(crate::model::Run::text(new_cs_id, ""));
                    } else {
                        for r in &mut p.runs {
                            r.char_shape_id = new_cs_id;
                        }
                    }
                    p.line_segs.clear();
                }
                Ok(())
            },
        )
    }

    fn mutate_active_para_shape(&mut self, f: impl FnOnce(&mut ParaShape)) -> Result<()> {
        let Some(pos) = self.session.selection().primary_position() else {
            return Ok(());
        };
        let path_clone = pos.path.clone();
        let dirty = dirty_region_for_path(&path_clone);

        commit_editor_mutation(&mut self.session.core, "ApplyParaFormat", dirty, |doc| {
            let ps_id = resolve_paragraph(doc, &path_clone)
                .ok_or_else(|| Hwp2xError::InvalidIndex("Target paragraph missing".to_string()))?
                .para_shape_id;
            let mut next_ps = doc.doc_info.para_shape(ps_id);
            f(&mut next_ps);
            let new_ps_id = intern_para_shape_local(&mut doc.doc_info, next_ps);
            if let Some(p) = resolve_paragraph_mut(doc, &path_clone) {
                p.para_shape_id = new_ps_id;
                p.line_segs.clear();
            }
            Ok(())
        })
    }

    fn compute_toolbar_summary(&self) -> ToolbarFormatSummary {
        let doc = self.session.document();
        let (cs_id, ps_id) = self.active_shape_ids();
        let cs = doc.doc_info.char_shape(cs_id);
        let ps = doc.doc_info.para_shape(ps_id);

        let mut mask = ToolbarStateMask::EMPTY;
        mask.set(ToolbarStateMask::BOLD, cs.bold);
        mask.set(ToolbarStateMask::ITALIC, cs.italic);
        mask.set(
            ToolbarStateMask::UNDERLINE,
            cs.underline != UnderlineKind::None,
        );
        mask.set(ToolbarStateMask::STRIKEOUT, cs.strikeout);
        mask.set(ToolbarStateMask::SUPERSCRIPT, cs.superscript);
        mask.set(ToolbarStateMask::SUBSCRIPT, cs.subscript);

        match ps.alignment {
            Alignment::Left => mask.set(ToolbarStateMask::ALIGN_LEFT, true),
            Alignment::Center => mask.set(ToolbarStateMask::ALIGN_CENTER, true),
            Alignment::Right => mask.set(ToolbarStateMask::ALIGN_RIGHT, true),
            Alignment::Justify => mask.set(ToolbarStateMask::ALIGN_JUSTIFY, true),
            Alignment::Distribute | Alignment::DistributeSpace => {
                mask.set(ToolbarStateMask::ALIGN_DISTRIBUTE, true);
            }
        }

        mask.set(
            ToolbarStateMask::LIST_BULLET,
            ps.heading_kind == HeadingKind::Bullet,
        );
        mask.set(
            ToolbarStateMask::LIST_NUMBER,
            ps.heading_kind == HeadingKind::Number,
        );

        let heading_level = self
            .session
            .selection()
            .primary_position()
            .and_then(|pos| resolve_paragraph(doc, &pos.path))
            .and_then(|p| crate::document_core::editor::stats::detect_heading_level(doc, p));
        mask.set(ToolbarStateMask::HEADING_ACTIVE, heading_level.is_some());

        let has_sel = !self.session.selection().is_collapsed_caret();
        mask.set(ToolbarStateMask::CAN_UNDO, self.session.core.can_undo());
        mask.set(ToolbarStateMask::CAN_REDO, self.session.core.can_redo());
        mask.set(ToolbarStateMask::CAN_CUT, has_sel);
        mask.set(ToolbarStateMask::CAN_COPY, has_sel);
        mask.set(ToolbarStateMask::CAN_PASTE, true);
        mask.set(ToolbarStateMask::HAS_SELECTION, has_sel);

        let in_table = self.active_table_context().is_some();
        mask.set(ToolbarStateMask::IN_TABLE, in_table);
        let (can_merge, can_split) = match self.session.selection() {
            EditorSelection::TableCellRange(cr) => {
                (cr.covered_anchors.len() >= 2, cr.covered_anchors.len() == 1)
            }
            _ => (false, in_table),
        };
        mask.set(ToolbarStateMask::CAN_MERGE_CELLS, can_merge);
        mask.set(ToolbarStateMask::CAN_SPLIT_CELL, can_split);
        mask.set(
            ToolbarStateMask::IME_COMPOSING,
            self.session.ime.is_composing(),
        );
        mask.set(ToolbarStateMask::FIND_ACTIVE, self.find_index.is_active());
        mask.set(
            ToolbarStateMask::LINT_HAS_ISSUES,
            !self.last_diagnostics.is_empty(),
        );
        mask.set(
            ToolbarStateMask::OBJECT_SELECTED,
            matches!(
                self.session.selection(),
                EditorSelection::ObjectSelection(_)
            ),
        );
        mask.set(
            ToolbarStateMask::FORMAT_PAINTER_ACTIVE,
            self.format_painter.is_some(),
        );
        mask.set(ToolbarStateMask::SHOW_RULER, self.show_ruler);
        mask.set(ToolbarStateMask::SHOW_INVISIBLES, self.show_invisibles);
        mask.set(ToolbarStateMask::SHOW_OUTLINE, self.show_outline);
        mask.set(ToolbarStateMask::FOCUS_MODE, self.focus_mode);

        // Detect mixed character formatting across runs in a single-paragraph text selection.
        if let EditorSelection::TextRange(r) = self.session.selection()
            && !r.is_collapsed()
        {
            let (s, e) = r.ordered();
            if s.path == e.path
                && let Some(para) = resolve_paragraph(doc, &s.path)
            {
                detect_mixed_run_formatting(doc, para, s.byte_offset, e.byte_offset, &mut mask);
            }
        }

        let font_name = doc.doc_info.font_name(cs.font_ids[0]).to_string();
        let style_name = self
            .session
            .selection()
            .primary_position()
            .and_then(|pos| resolve_paragraph(doc, &pos.path))
            .and_then(|p| doc.doc_info.styles.iter().find(|s| s.id == p.style_id))
            .map_or_else(|| "바탕글".to_string(), |s| s.name.clone());

        ToolbarFormatSummary {
            mask,
            font_name,
            font_size_pt: cs.base_size.to_pt(),
            text_color: cs.text_color,
            shade_color: cs.shade_color,
            alignment: ps.alignment,
            line_spacing_percent: ps.line_spacing_value,
            heading_level,
            style_name,
        }
    }
}

fn detect_mixed_run_formatting(
    doc: &Document,
    para: &Paragraph,
    start_byte: usize,
    end_byte: usize,
    mask: &mut ToolbarStateMask,
) {
    let mut cursor = 0usize;
    let mut first_bold: Option<bool> = None;
    let mut first_italic: Option<bool> = None;
    let mut first_font: Option<u16> = None;

    for run in &para.runs {
        if run.text.is_empty() {
            continue;
        }
        let r_start = cursor;
        let r_end = cursor + run.text.len();
        cursor = r_end;
        if r_end <= start_byte || r_start >= end_byte {
            continue;
        }
        let cs = doc.doc_info.char_shape(run.char_shape_id);
        match first_bold {
            None => first_bold = Some(cs.bold),
            Some(b) if b != cs.bold => mask.set(ToolbarStateMask::MIXED_BOLD, true),
            _ => {}
        }
        match first_italic {
            None => first_italic = Some(cs.italic),
            Some(i) if i != cs.italic => mask.set(ToolbarStateMask::MIXED_ITALIC, true),
            _ => {}
        }
        match first_font {
            None => first_font = Some(cs.font_ids[0]),
            Some(f) if f != cs.font_ids[0] => mask.set(ToolbarStateMask::MIXED_FONT, true),
            _ => {}
        }
    }
}

fn apply_mods_to_char_shape(info: &mut DocInfo, cs: &mut CharShape, mods: &CharFormatMods) {
    if let Some(b) = mods.bold {
        cs.bold = b;
    }
    if let Some(i) = mods.italic {
        cs.italic = i;
    }
    if let Some(u) = mods.underline {
        cs.underline = u;
    }
    if let Some(s) = mods.strikeout {
        cs.strikeout = s;
    }
    if let Some(sup) = mods.superscript {
        cs.superscript = sup;
    }
    if let Some(sub) = mods.subscript {
        cs.subscript = sub;
    }
    if let Some(pt) = mods.font_size_pt {
        cs.base_size = HwpUnit::from_pt(pt);
    }
    if let Some(color) = mods.text_color {
        cs.text_color = color;
    }
    if let Some(shade) = mods.shade_color {
        cs.shade_color = shade;
    }
    if let Some(name) = &mods.font_name {
        let font_id = if let Some(existing) = info.fonts.iter().find(|f| f.name == *name) {
            existing.id
        } else {
            let id = info.fonts.len() as u16;
            info.fonts.push(crate::model::FontFace::new(id, name));
            id
        };
        cs.font_ids = [font_id; 7];
    }
}

fn intern_char_shape(info: &mut DocInfo, cs: CharShape) -> u16 {
    if let Some(existing) = info.char_shapes.iter().find(|e| {
        e.font_ids == cs.font_ids
            && e.base_size == cs.base_size
            && e.bold == cs.bold
            && e.italic == cs.italic
            && e.underline == cs.underline
            && e.strikeout == cs.strikeout
            && e.superscript == cs.superscript
            && e.subscript == cs.subscript
            && e.text_color == cs.text_color
            && e.shade_color == cs.shade_color
    }) {
        return existing.id;
    }
    info.push_char_shape(cs)
}

fn intern_para_shape_local(info: &mut DocInfo, ps: ParaShape) -> u16 {
    if let Some(existing) = info.para_shapes.iter().find(|e| {
        e.alignment == ps.alignment
            && e.margin_left == ps.margin_left
            && e.margin_right == ps.margin_right
            && e.indent == ps.indent
            && e.space_before == ps.space_before
            && e.space_after == ps.space_after
            && e.line_spacing_kind == ps.line_spacing_kind
            && e.line_spacing_value == ps.line_spacing_value
            && e.tab_def_id == ps.tab_def_id
            && e.heading_kind == ps.heading_kind
            && e.heading_id == ps.heading_id
            && e.heading_level == ps.heading_level
            && e.page_break_before == ps.page_break_before
    }) {
        return existing.id;
    }
    info.push_para_shape(ps)
}

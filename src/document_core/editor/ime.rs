//! Live Korean / CJK IME Composition Session (`ImeSession`).
//!
//! Guarantees **zero Undo-stack pollution** and **zero `DocumentCore.revision` churn** across
//! arbitrarily many intermediate Jamo / preedit updates (`ㅎ` -> `하` -> `한` -> `한ㄱ` -> `한글`).
//! Only `composition_commit` executes a single atomic Undoable `DocumentCore` transaction.

use crate::document_core::DocumentCore;
use crate::document_core::editor::cursor::{
    EditorPosition, NodePath, SnapDirection, TextCoordinateMap, editable_text, resolve_paragraph,
    resolve_paragraph_mut,
};
use crate::document_core::editor::selection::{EditorSelection, TextSelectionRange};
use crate::document_core::hit_test::CaretPos;
use crate::document_core::layout_cache::DirtyRegion;
use crate::error::{Hwp2xError, Result};
use crate::model::Document;
use serde::{Deserialize, Serialize};

/// Visual decoration role for one clause inside an active IME preedit string.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImeClauseStyle {
    /// Unconverted input clause (thin / dotted underline).
    Raw,
    /// Active Korean syllable or focused CJK conversion clause (thick solid underline / block highlight).
    #[default]
    ActiveTarget,
    /// Already converted segment awaiting final commit (thin solid underline).
    Converted,
}

/// Clause span within `preedit_text`, addressed in UTF-16 code units to match Browser/OS IME APIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeClause {
    pub start_utf16: usize,
    pub end_utf16: usize,
    pub style: ImeClauseStyle,
}

impl ImeClause {
    pub const fn new(start_utf16: usize, end_utf16: usize, style: ImeClauseStyle) -> Self {
        Self {
            start_utf16,
            end_utf16,
            style,
        }
    }
}

/// Resolved decoration span for the renderer overlay (both UTF-8 byte & UTF-16 offsets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeDecorationSpan {
    /// UTF-8 byte range relative to `preedit_text`.
    pub preedit_byte_start: usize,
    pub preedit_byte_end: usize,
    /// UTF-8 byte range relative to the virtual spliced paragraph preview.
    pub paragraph_byte_start: usize,
    pub paragraph_byte_end: usize,
    pub style: ImeClauseStyle,
    /// Suggested underline thickness in CSS pixels (`2.0` for active target, `1.0` otherwise).
    pub underline_thickness_px: f64,
    /// `true` when renderer should draw a dashed/dotted underline (raw unconverted clause).
    pub dotted_underline: bool,
    /// `true` for Korean single-syllable block highlight preview.
    pub block_highlight: bool,
}

/// Non-destructive live preview overlay computed from an active [`ImeSession`] without mutating [`Document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImePreviewOverlay {
    pub target: EditorPosition,
    pub preedit_text: String,
    pub preedit_caret_utf16: usize,
    pub preedit_caret_utf8: usize,
    pub char_shape_id: u16,
    pub hidden_selection: Option<TextSelectionRange>,
    /// Virtual paragraph text with `hidden_selection` masked and `preedit_text` spliced at `target`.
    pub composed_paragraph_preview: String,
    /// Visual underline / block-highlight spans for every clause in `preedit_text`.
    pub decoration_spans: Vec<ImeDecorationSpan>,
}

/// Anchor rectangle for positioning the native OS / browser IME candidate popup window.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeCandidateRect {
    pub page_idx: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Policy when `Undo` (`Ctrl+Z`) arrives mid-composition.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImeUndoPolicy {
    /// Default per Campaign 2 §1.4: cancel the active uncommitted preedit without popping
    /// the previous committed frame from `DocumentCore`'s undo stack.
    #[default]
    CancelPreeditOnly,
    /// Commit the current preedit first, then immediately undo it.
    CommitThenUndo,
}

/// Active IME composition state stored exclusively inside [`ImeSession`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeComposition {
    /// Frozen insertion anchor in the committed `Document`.
    pub target: EditorPosition,
    /// Pre-existing non-empty selection active at `composition_start` (deleted atomically on commit,
    /// restored untouched on cancel).
    pub replaced_selection: Option<TextSelectionRange>,
    /// Current uncommitted UTF-8 preedit string (e.g. `"ㅎ"`, `"하"`, `"한"`, `"한ㄱ"`).
    pub preedit_text: String,
    /// Caret offset inside `preedit_text` in UTF-16 code units.
    pub preedit_caret_utf16: usize,
    /// Active clause spans in UTF-16 code units.
    pub clauses: Vec<ImeClause>,
    /// Inherited `CharShape` ID at `target` so the preview matches exact font/size/color/bold/italic.
    pub char_shape_id: u16,
    /// `DocumentCore.revision` at the moment composition started.
    pub started_revision: u64,
}

/// Result returned when an IME composition commits into [`DocumentCore`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeCommitResult {
    pub new_position: EditorPosition,
    pub committed_text: String,
    pub had_replaced_selection: bool,
}

/// Stateful, deterministic Korean/CJK IME composition controller.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImeSession {
    active: Option<ImeComposition>,
}

impl ImeSession {
    pub const fn new() -> Self {
        Self { active: None }
    }

    pub const fn is_composing(&self) -> bool {
        self.active.is_some()
    }

    pub fn active(&self) -> Option<&ImeComposition> {
        self.active.as_ref()
    }

    /// Begin a new IME composition session at `selection`.
    ///
    /// - If a composition is already active, auto-commits the previous composition first.
    /// - If a non-empty text selection is active, captures it in `replaced_selection` without
    ///   mutating `DocumentCore` or pushing an Undo frame.
    /// - Returns any auto-committed result from a prior active session if one existed.
    pub fn composition_start(
        &mut self,
        core: &mut DocumentCore,
        selection: &EditorSelection,
        initial_text: Option<&str>,
    ) -> Result<Option<ImeCommitResult>> {
        let mut prior_commit = None;
        let mut effective_selection = selection.clone();

        if self.active.is_some() {
            prior_commit = self.composition_commit(core, None)?;
            if let Some(ref committed) = prior_commit {
                effective_selection = EditorSelection::Caret(committed.new_position.clone());
            }
        }

        let (target, replaced_selection) = match &effective_selection {
            EditorSelection::Caret(pos) => (pos.clone(), None),
            EditorSelection::TextRange(range) => {
                if range.is_collapsed() {
                    (range.focus.clone(), None)
                } else {
                    let (start, _) = range.ordered();
                    (start.clone(), Some(range.clone()))
                }
            }
            EditorSelection::MultiRange(set) => {
                let primary = set.primary();
                if primary.is_collapsed() {
                    (primary.focus.clone(), None)
                } else {
                    let (start, _) = primary.ordered();
                    (start.clone(), Some(primary.clone()))
                }
            }
            EditorSelection::TableCellRange(cr) => (
                EditorPosition::new(
                    cr.table_path.cell_node_path(cr.start_row, cr.start_col, 0),
                    0,
                ),
                None,
            ),
            EditorSelection::ObjectSelection(_) => {
                return Err(Hwp2xError::Command(
                    "Cannot start IME composition while an object is selected".to_string(),
                ));
            }
        };

        // Validate target paragraph exists and snap offset onto a valid grapheme boundary.
        let para = resolve_paragraph(core.document(), &target.path).ok_or_else(|| {
            Hwp2xError::InvalidIndex("IME composition target paragraph does not exist".to_string())
        })?;
        let text = editable_text(para);
        let map = TextCoordinateMap::build(&text);
        let snapped_target = EditorPosition::new(
            target.path.clone(),
            map.snap_utf8(target.byte_offset, SnapDirection::Floor),
        );
        let char_shape_id = super::char_shape_at_position(core.document(), &snapped_target);

        let preedit_text = initial_text.unwrap_or_default().to_string();
        let preedit_u16_len = preedit_text.encode_utf16().count();
        let clauses = if preedit_u16_len > 0 {
            vec![ImeClause::new(
                0,
                preedit_u16_len,
                ImeClauseStyle::ActiveTarget,
            )]
        } else {
            Vec::new()
        };

        self.active = Some(ImeComposition {
            target: snapped_target,
            replaced_selection,
            preedit_text,
            preedit_caret_utf16: preedit_u16_len,
            clauses,
            char_shape_id,
            started_revision: core.revision(),
        });

        Ok(prior_commit)
    }

    /// Update the live preedit buffer, clause spans, and caret offset in UTF-16 code units.
    ///
    /// Performs **zero** mutations to `DocumentCore`, `revision`, or `undo_stack`.
    pub fn composition_update(
        &mut self,
        preedit: impl Into<String>,
        clause_spans: Vec<ImeClause>,
        caret_in_preedit_utf16: usize,
    ) -> bool {
        let Some(comp) = &mut self.active else {
            return false;
        };
        let text = preedit.into();
        let u16_len = text.encode_utf16().count();
        let clamped_caret = caret_in_preedit_utf16.min(u16_len);

        let clauses = if clause_spans.is_empty() && u16_len > 0 {
            vec![ImeClause::new(0, u16_len, ImeClauseStyle::ActiveTarget)]
        } else {
            clause_spans
                .into_iter()
                .map(|c| {
                    let s = c.start_utf16.min(u16_len);
                    let e = c.end_utf16.clamp(s, u16_len);
                    ImeClause::new(s, e, c.style)
                })
                .collect()
        };

        comp.preedit_text = text;
        comp.preedit_caret_utf16 = clamped_caret;
        comp.clauses = clauses;
        true
    }

    /// Compute the non-destructive visual preview overlay for rendering the active IME composition
    /// directly spliced into the owning paragraph without mutating [`Document`].
    pub fn preview_overlay(&self, doc: &Document) -> Option<ImePreviewOverlay> {
        let comp = self.active.as_ref()?;
        let para = resolve_paragraph(doc, &comp.target.path)?;
        let base_text = editable_text(para);
        let base_map = TextCoordinateMap::build(&base_text);

        // Compute virtual splice range inside the target paragraph.
        let splice_start = base_map.snap_utf8(comp.target.byte_offset, SnapDirection::Floor);
        let splice_end = match &comp.replaced_selection {
            Some(sel) => {
                let (s, e) = sel.ordered();
                if s.path == comp.target.path && e.path == comp.target.path {
                    base_map
                        .snap_utf8(e.byte_offset, SnapDirection::Floor)
                        .max(splice_start)
                } else {
                    base_text.len()
                }
            }
            None => splice_start,
        };

        let mut composed = String::with_capacity(
            base_text.len().saturating_sub(splice_end - splice_start) + comp.preedit_text.len(),
        );
        composed.push_str(&base_text[..splice_start]);
        composed.push_str(&comp.preedit_text);
        composed.push_str(&base_text[splice_end..]);

        let pre_map = TextCoordinateMap::build(&comp.preedit_text);
        let preedit_caret_utf8 = pre_map.utf16_to_utf8(comp.preedit_caret_utf16);
        let is_single_hangul_block = pre_map.grapheme_count() == 1 && comp.clauses.len() <= 1;

        let decoration_spans = comp
            .clauses
            .iter()
            .map(|cl| {
                let b_start = pre_map.utf16_to_utf8(cl.start_utf16);
                let b_end = pre_map.utf16_to_utf8(cl.end_utf16);
                let (thickness, dotted, block) = match cl.style {
                    ImeClauseStyle::ActiveTarget => (2.0, false, is_single_hangul_block),
                    ImeClauseStyle::Raw => (1.0, true, false),
                    ImeClauseStyle::Converted => (1.0, false, false),
                };
                ImeDecorationSpan {
                    preedit_byte_start: b_start,
                    preedit_byte_end: b_end,
                    paragraph_byte_start: splice_start + b_start,
                    paragraph_byte_end: splice_start + b_end,
                    style: cl.style,
                    underline_thickness_px: thickness,
                    dotted_underline: dotted,
                    block_highlight: block,
                }
            })
            .collect();

        Some(ImePreviewOverlay {
            target: comp.target.clone(),
            preedit_text: comp.preedit_text.clone(),
            preedit_caret_utf16: comp.preedit_caret_utf16,
            preedit_caret_utf8,
            char_shape_id: comp.char_shape_id,
            hidden_selection: comp.replaced_selection.clone(),
            composed_paragraph_preview: composed,
            decoration_spans,
        })
    }

    /// Atomically commit the IME composition into [`DocumentCore`] as ONE Undoable transaction.
    ///
    /// If `final_text` is `None`, commits the current `preedit_text`.
    pub fn composition_commit(
        &mut self,
        core: &mut DocumentCore,
        final_text: Option<&str>,
    ) -> Result<Option<ImeCommitResult>> {
        let Some(comp) = self.active.take() else {
            return Ok(None);
        };
        let committed = final_text
            .map(ToOwned::to_owned)
            .unwrap_or(comp.preedit_text);
        let had_replaced = comp.replaced_selection.is_some();

        // Nothing to insert and nothing to delete -> zero DocumentCore mutation / zero undo push.
        if committed.is_empty() && !had_replaced {
            return Ok(Some(ImeCommitResult {
                new_position: comp.target,
                committed_text: committed,
                had_replaced_selection: false,
            }));
        }

        let dirty = dirty_region_for_path(&comp.target.path);
        let target_path = comp.target.path.clone();
        let target_byte = comp.target.byte_offset;
        let char_shape_id = comp.char_shape_id;
        let replaced = comp.replaced_selection;
        let text_to_insert = committed.clone();

        let new_pos = super::commit_editor_mutation(core, "ImeCommit", dirty, |doc| {
            let insertion_pos = if let Some(sel) = &replaced {
                let (start, end) = sel.ordered();
                super::delete_text_range_in_document(doc, start, end)?
            } else {
                EditorPosition::new(target_path.clone(), target_byte)
            };

            if !text_to_insert.is_empty() {
                let para = resolve_paragraph_mut(doc, &insertion_pos.path).ok_or_else(|| {
                    Hwp2xError::InvalidIndex("IME commit target paragraph missing".to_string())
                })?;
                super::insert_text_in_paragraph(
                    para,
                    insertion_pos.byte_offset,
                    &text_to_insert,
                    char_shape_id,
                );
            }

            Ok(EditorPosition::new(
                insertion_pos.path,
                insertion_pos.byte_offset + text_to_insert.len(),
            ))
        })?;

        Ok(Some(ImeCommitResult {
            new_position: new_pos,
            committed_text: committed,
            had_replaced_selection: had_replaced,
        }))
    }

    /// Cancel the active IME composition cleanly with ZERO mutation to `DocumentCore`, `revision`,
    /// or `undo_stack`, returning the restored [`EditorSelection`].
    pub fn composition_cancel(&mut self) -> Option<EditorSelection> {
        let comp = self.active.take()?;
        if let Some(sel) = comp.replaced_selection {
            Some(EditorSelection::TextRange(sel))
        } else {
            Some(EditorSelection::Caret(comp.target))
        }
    }

    /// Compute the visual candidate-window anchor rectangle for OS/WASM IME popups.
    pub fn candidate_anchor_rect(&self, core: &DocumentCore) -> Option<ImeCandidateRect> {
        let comp = self.active.as_ref()?;
        if let NodePath::Body { section, paragraph } = comp.target.path {
            let char_off = resolve_paragraph(core.document(), &comp.target.path)
                .map(|p| {
                    TextCoordinateMap::build(&editable_text(p))
                        .utf8_to_char_index(comp.target.byte_offset)
                })
                .unwrap_or(0);
            if let Some(rect) = core.caret_geometry(CaretPos::new(section, paragraph, char_off)) {
                return Some(ImeCandidateRect {
                    page_idx: rect.page_idx,
                    x: rect.x,
                    y: rect.y,
                    width: rect.width.max(12.0),
                    height: rect.height,
                });
            }
        }
        None
    }
}

pub(crate) fn dirty_region_for_path(path: &NodePath) -> DirtyRegion {
    match path {
        NodePath::Body { section, paragraph }
        | NodePath::TableCell {
            section, paragraph, ..
        }
        | NodePath::Note {
            section, paragraph, ..
        }
        | NodePath::TextBox {
            section, paragraph, ..
        }
        | NodePath::ShapeText {
            section, paragraph, ..
        }
        | NodePath::Caption {
            section, paragraph, ..
        } => DirtyRegion::Paragraph {
            section: *section,
            paragraph: *paragraph,
        },
        NodePath::HeaderFooter { section, .. } => DirtyRegion::Section { section: *section },
    }
}

//! Real-Time WYSIWYG Editor Kernel (`src/document_core/editor/`).
//!
//! Modularized clean-room interactive editing controller built atop [`DocumentCore`]:
//! - [`cursor`]: Container-universal [`NodePath`], UAX #29 Extended Grapheme Cluster engine,
//!   O(log N) UTF-8/UTF-16/grapheme coordinate translation, HWP5 slot mapping, and soft-wrap caret affinity.
//! - [`selection`]: Multi-range [`SelectionSet`], fixed-point merged-cell [`TableCellRange`] expansion,
//!   [`ObjectSelection`], and unified [`EditorSelection`].
//! - [`ime`]: Live Korean/CJK [`ImeSession`] with zero Undo-stack pollution and non-destructive preview overlays.
//! - [`clipboard`]: 5-format bidirectional rich clipboard codec (`plain_text`, `html`, `markdown`, `rtf`,
//!   `hwpx_fragment`) with foreign `DocInfo` deduplication & remapping.
//! - [`smart_edit`]: Context-aware structural editing (`SmartEnter`, `SmartBackspace`, `SmartDelete`,
//!   `SmartTab`, `SmartShiftTab`) and stateful [`EditorSession`] facade.
//! - [`render_queries`]: Visible page window, 256×256 `TileMask` dirty-tile integration, floating object
//!   hit-testing, and 8-point resize + rotation handle geometry.
//! - [`stats`]: Live Table of Contents with resolved page numbers and Korean manuscript statistics.

pub mod clipboard;
pub mod cursor;
pub mod ime;
pub mod pro;
pub mod render_queries;
pub mod selection;
pub mod smart_edit;
pub mod stats;

#[cfg(test)]
mod tests;

pub use clipboard::{
    ClipboardOptions, ClipboardPayload, CopiedCellGrid, DocInfoRemapReport, DocumentFragment,
    PasteMode, PasteResult, copy_selection, decode_clipboard_payload, merge_foreign_doc_info,
    parse_html_to_fragment, parse_hwpx_fragment, parse_markdown_to_fragment,
    parse_plain_text_to_fragment, parse_rtf_to_fragment, paste_clipboard, serialize_hwpx_fragment,
};
pub use cursor::{
    CaretAffinity, CellStep, EditorContainer, EditorCursor, EditorPosition, HorizontalDir,
    NodePath, ParaSlotMap, ParaSlotSegment, SnapDirection, TextCoordinateMap, VerticalDir,
    WrappedLineSpan, editable_text, grapheme_boundaries_utf8, move_caret_horizontal,
    move_caret_vertical, resolve_caret_on_wrapped_lines, resolve_cell_owner_anchor,
    resolve_paragraph, resolve_paragraph_list_mut, resolve_paragraph_mut, resolve_table,
    resolve_table_mut, split_graphemes,
};
pub use ime::{
    ImeCandidateRect, ImeClause, ImeClauseStyle, ImeCommitResult, ImeComposition,
    ImeDecorationSpan, ImePreviewOverlay, ImeSession, ImeUndoPolicy,
};
pub use render_queries::{
    DEFAULT_HANDLE_HIT_RADIUS_PX, DEFAULT_ROTATE_STEM_PX, DirtyTileMaskReport, HandlePoint,
    ObjectBounds, ObjectHandles, ObjectZPlane, ResizeHandleKind, RotateHandlePoint, SceneHitTest,
    SceneObjectKind, TableBorderAxis, ViewportState, VisiblePageWindow,
    compute_dirty_tile_mask_for_rects, compute_object_handles, compute_resize_preview,
    compute_rotate_preview, compute_selection_diff_tile_mask, hit_test_scene, page_tile_grid_dims,
    visible_pages, visible_pages_with_state,
};
pub use selection::{
    CellOwnershipGrid, CellRange, CellSpanEntry, EditorSelection, ExpandedCellRange, GridRect,
    ObjectSelection, SelectionSet, TableAddress, TableCellRange, TextSelectionRange,
    expand_cell_range_for_spans,
};
pub use smart_edit::{
    DEFAULT_INDENT_STEP_HU, EditorConfig, EditorEvent, EditorSession, handle_backspace,
    handle_delete, handle_enter, handle_shift_tab, handle_tab,
};
pub use stats::{
    DocumentStats, TocEntry, compute_document_stats, detect_heading_level, query_document_stats,
    query_live_toc,
};

use crate::document_core::layout_cache::DirtyRegion;
use crate::document_core::{DocumentCore, DocumentEvent, UndoDelta, UndoEntry};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, InlineControl, Paragraph, Run};

// ---------------------------------------------------------------------------
// Atomic Transaction Commit Bridge into `DocumentCore`
// ---------------------------------------------------------------------------

/// Execute an editor mutation atomically against [`DocumentCore`], preserving all CQRS invariants
/// (`revision`, `undo_stack`, `redo_stack`, `active_tx` nesting, `layout_cache`, and `events`).
pub(crate) fn commit_editor_mutation<T>(
    core: &mut DocumentCore,
    label: &str,
    dirty: DirtyRegion,
    mutate: impl FnOnce(&mut Document) -> Result<T>,
) -> Result<T> {
    if core.active_tx.is_some() {
        let guard = core.document.clone();
        match mutate(&mut core.document) {
            Ok(val) => {
                if let Some(tx) = &mut core.active_tx {
                    tx.dirty = tx.dirty.merge(dirty);
                    tx.command_count += 1;
                }
                return Ok(val);
            }
            Err(err) => {
                core.document = guard;
                return Err(err);
            }
        }
    }

    let snapshot = core.document.clone();
    let result = match mutate(&mut core.document) {
        Ok(val) => val,
        Err(err) => {
            core.document = snapshot;
            return Err(err);
        }
    };

    let rev_before = core.revision;
    core.revision += 1;
    let rev_after = core.revision;
    core.push_undo_entry(UndoEntry {
        label: label.to_string(),
        revision_before: rev_before,
        revision_after: rev_after,
        command_count: 1,
        dirty,
        delta: UndoDelta::FullDocument(Box::new(snapshot)),
    });
    core.redo_stack.clear();
    core.layout_cache.borrow_mut().mark_dirty(dirty);
    core.events.push(DocumentEvent::Committed {
        label: label.to_string(),
        revision: rev_after,
        dirty,
    });
    Ok(result)
}

// ---------------------------------------------------------------------------
// Shared Run-Level Paragraph Editing Primitives
// ---------------------------------------------------------------------------

/// Determine the active `char_shape_id` inherited at `pos` inside `doc`.
pub(crate) fn char_shape_at_position(doc: &Document, pos: &EditorPosition) -> u16 {
    let Some(para) = resolve_paragraph(doc, &pos.path) else {
        return 0;
    };
    if para.runs.is_empty() {
        return 0;
    }
    let mut cursor = 0usize;
    let mut last_cs = para.runs[0].char_shape_id;
    for run in &para.runs {
        if !run.text.is_empty() {
            let end = cursor + run.text.len();
            if pos.byte_offset >= cursor && pos.byte_offset <= end {
                return run.char_shape_id;
            }
            cursor = end;
            last_cs = run.char_shape_id;
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Tab | InlineControl::LineBreak => {
                    cursor += 1;
                    last_cs = run.char_shape_id;
                }
                InlineControl::Field(f) => {
                    let end = cursor + f.text.len();
                    if pos.byte_offset >= cursor && pos.byte_offset <= end {
                        return run.char_shape_id;
                    }
                    cursor = end;
                    last_cs = run.char_shape_id;
                }
                _ => {}
            }
        }
    }
    last_cs
}

/// Insert `text` with `char_shape_id` at UTF-8 `byte_offset` inside `para`, preserving surrounding runs.
pub(crate) fn insert_text_in_paragraph(
    para: &mut Paragraph,
    byte_offset: usize,
    text: &str,
    char_shape_id: u16,
) {
    if text.is_empty() {
        return;
    }
    splice_runs_into_paragraph(para, byte_offset, vec![Run::text(char_shape_id, text)]);
}

/// Splice arbitrary [`Run`]s at UTF-8 `byte_offset` inside `para`, splitting any encompassing text run cleanly.
pub(crate) fn splice_runs_into_paragraph(
    para: &mut Paragraph,
    byte_offset: usize,
    inserted: Vec<Run>,
) {
    if inserted.is_empty() {
        return;
    }
    if para.runs.is_empty() {
        para.runs = inserted;
        coalesce_adjacent_text_runs(&mut para.runs);
        return;
    }

    let mut new_runs = Vec::with_capacity(para.runs.len() + inserted.len() + 1);
    let mut cursor = 0usize;
    let mut placed = false;

    for run in std::mem::take(&mut para.runs) {
        if !placed && !run.text.is_empty() {
            let r_start = cursor;
            let r_end = cursor + run.text.len();
            if byte_offset <= r_end {
                let rel = snap_str_boundary(&run.text, byte_offset.saturating_sub(r_start));
                let left = &run.text[..rel];
                let right = &run.text[rel..];
                if !left.is_empty() {
                    new_runs.push(Run::text(run.char_shape_id, left));
                }
                new_runs.extend(inserted.clone());
                placed = true;
                if !right.is_empty() {
                    new_runs.push(Run::text(run.char_shape_id, right));
                }
                if let Some(ctrl) = run.control {
                    new_runs.push(Run::control(run.char_shape_id, ctrl));
                }
                cursor = r_end;
                continue;
            }
            cursor = r_end;
            new_runs.push(run);
            continue;
        }

        if !placed && let Some(ref ctrl) = run.control {
            let ctrl_len = match ctrl {
                InlineControl::Tab | InlineControl::LineBreak => 1,
                InlineControl::Field(f) => f.text.len(),
                _ => 0,
            };
            if byte_offset <= cursor {
                new_runs.extend(inserted.clone());
                placed = true;
            }
            cursor += ctrl_len;
            new_runs.push(run);
            continue;
        }

        cursor += run_editable_byte_len(&run);
        new_runs.push(run);
    }

    if !placed {
        new_runs.extend(inserted);
    }

    coalesce_adjacent_text_runs(&mut new_runs);
    para.runs = new_runs;
    para.line_segs.clear();
}

/// Delete editable UTF-8 byte range `[start_byte, end_byte)` from `para`, cleanly trimming runs.
pub(crate) fn delete_byte_range_in_paragraph(
    para: &mut Paragraph,
    start_byte: usize,
    end_byte: usize,
) {
    let lo = start_byte.min(end_byte);
    let hi = start_byte.max(end_byte);
    if lo == hi {
        return;
    }

    let mut new_runs = Vec::with_capacity(para.runs.len());
    let mut cursor = 0usize;

    for mut run in std::mem::take(&mut para.runs) {
        if !run.text.is_empty() {
            let r_start = cursor;
            let r_end = cursor + run.text.len();
            if hi <= r_start || lo >= r_end {
                new_runs.push(Run {
                    char_shape_id: run.char_shape_id,
                    text: std::mem::take(&mut run.text),
                    control: None,
                });
            } else {
                let keep_left_end = snap_str_boundary(&run.text, lo.saturating_sub(r_start));
                let keep_right_start = snap_str_boundary(&run.text, hi.saturating_sub(r_start));
                let mut rebuilt = String::new();
                rebuilt.push_str(&run.text[..keep_left_end]);
                rebuilt.push_str(&run.text[keep_right_start..]);
                if !rebuilt.is_empty() {
                    new_runs.push(Run::text(run.char_shape_id, rebuilt));
                }
            }
            cursor = r_end;
        }

        if let Some(ctrl) = run.control {
            match ctrl {
                InlineControl::Tab | InlineControl::LineBreak => {
                    let r_start = cursor;
                    let r_end = cursor + 1;
                    if hi <= r_start || lo >= r_end {
                        new_runs.push(Run::control(run.char_shape_id, ctrl));
                    }
                    cursor = r_end;
                }
                InlineControl::Field(mut f) => {
                    let r_start = cursor;
                    let r_end = cursor + f.text.len();
                    if hi <= r_start || lo >= r_end {
                        new_runs.push(Run::control(run.char_shape_id, InlineControl::Field(f)));
                    } else if lo <= r_start && hi >= r_end {
                        // Entire field text deleted -> drop field cleanly (no orphan markers!)
                    } else {
                        let kl = snap_str_boundary(&f.text, lo.saturating_sub(r_start));
                        let kr = snap_str_boundary(&f.text, hi.saturating_sub(r_start));
                        let mut rebuilt = String::new();
                        rebuilt.push_str(&f.text[..kl]);
                        rebuilt.push_str(&f.text[kr..]);
                        f.text = rebuilt;
                        new_runs.push(Run::control(run.char_shape_id, InlineControl::Field(f)));
                    }
                    cursor = r_end;
                }
                other => {
                    new_runs.push(Run::control(run.char_shape_id, other));
                }
            }
        }
    }

    coalesce_adjacent_text_runs(&mut new_runs);
    para.runs = new_runs;
    para.line_segs.clear();
}

/// Split `para` in-place at `split_byte`, keeping `[0..split_byte)` in `para` and returning
/// the new tail [`Paragraph`] covering `[split_byte..len)` with preserved `para_shape_id`/`style_id`/runs.
pub(crate) fn split_paragraph_in_place(para: &mut Paragraph, split_byte: usize) -> Paragraph {
    let mut left_runs = Vec::new();
    let mut right_runs = Vec::new();
    let mut cursor = 0usize;

    for run in std::mem::take(&mut para.runs) {
        if !run.text.is_empty() {
            let r_start = cursor;
            let r_end = cursor + run.text.len();
            if r_end <= split_byte {
                left_runs.push(Run::text(run.char_shape_id, run.text));
            } else if r_start >= split_byte {
                right_runs.push(Run::text(run.char_shape_id, run.text));
            } else {
                let rel = snap_str_boundary(&run.text, split_byte - r_start);
                if rel > 0 {
                    left_runs.push(Run::text(run.char_shape_id, &run.text[..rel]));
                }
                if rel < run.text.len() {
                    right_runs.push(Run::text(run.char_shape_id, &run.text[rel..]));
                }
            }
            cursor = r_end;
        }
        if let Some(ctrl) = run.control {
            let ctrl_len = match &ctrl {
                InlineControl::Tab | InlineControl::LineBreak => 1,
                InlineControl::Field(f) => f.text.len(),
                _ => 0,
            };
            if cursor < split_byte {
                left_runs.push(Run::control(run.char_shape_id, ctrl));
            } else {
                right_runs.push(Run::control(run.char_shape_id, ctrl));
            }
            cursor += ctrl_len;
        }
    }

    coalesce_adjacent_text_runs(&mut left_runs);
    coalesce_adjacent_text_runs(&mut right_runs);
    para.runs = left_runs;
    para.line_segs.clear();

    Paragraph {
        id: 0,
        para_shape_id: para.para_shape_id,
        style_id: para.style_id,
        page_break: false,
        column_break: false,
        runs: right_runs,
        line_segs: Vec::new(),
    }
}

/// Delete a logical text range `[start, end)` from `doc`, supporting intra-paragraph,
/// multi-paragraph within Body/TableCell/HeaderFooter/Note/TextBox, and cross-section Body ranges.
pub(crate) fn delete_text_range_in_document(
    doc: &mut Document,
    start: &EditorPosition,
    end: &EditorPosition,
) -> Result<EditorPosition> {
    if start.same_logical(end) {
        return Ok(start.clone());
    }
    let (s, e) = if start.cmp_logical(end).is_le() {
        (start, end)
    } else {
        (end, start)
    };

    // Case 1: Same paragraph in any container
    if s.path == e.path {
        let p = resolve_paragraph_mut(doc, &s.path).ok_or_else(|| {
            Hwp2xError::InvalidIndex("Delete range target paragraph missing".to_string())
        })?;
        delete_byte_range_in_paragraph(p, s.byte_offset, e.byte_offset);
        return Ok(EditorPosition::new(s.path.clone(), s.byte_offset));
    }

    // Case 2: Multi-paragraph Body range (same section or cross-section)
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
    {
        if s0 == s1 {
            let sec = doc
                .sections
                .get_mut(*s0)
                .ok_or_else(|| Hwp2xError::InvalidIndex(format!("Section {s0} out of bounds")))?;
            if *p1 >= sec.paragraphs.len() {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "End paragraph {p1} out of bounds"
                )));
            }
            // Trim start paragraph tail and end paragraph head, then merge surviving runs.
            let p0_len = editable_text(&sec.paragraphs[*p0]).len();
            delete_byte_range_in_paragraph(&mut sec.paragraphs[*p0], s.byte_offset, p0_len);
            delete_byte_range_in_paragraph(&mut sec.paragraphs[*p1], 0, e.byte_offset);
            let surviving_tail_runs = std::mem::take(&mut sec.paragraphs[*p1].runs);
            sec.paragraphs.drain((*p0 + 1)..=*p1);
            sec.paragraphs[*p0].runs.extend(surviving_tail_runs);
            coalesce_adjacent_text_runs(&mut sec.paragraphs[*p0].runs);
            return Ok(EditorPosition::body(*s0, *p0, s.byte_offset));
        } else if s0 < s1 && *s1 < doc.sections.len() {
            // Cross-section delete: keep s0[p0][..s.byte] + s1[p1][e.byte..], drop everything between.
            let p0_len = editable_text(&doc.sections[*s0].paragraphs[*p0]).len();
            delete_byte_range_in_paragraph(
                &mut doc.sections[*s0].paragraphs[*p0],
                s.byte_offset,
                p0_len,
            );
            delete_byte_range_in_paragraph(
                &mut doc.sections[*s1].paragraphs[*p1],
                0,
                e.byte_offset,
            );
            let tail_runs = std::mem::take(&mut doc.sections[*s1].paragraphs[*p1].runs);
            let trailing_paras: Vec<Paragraph> =
                doc.sections[*s1].paragraphs.drain((*p1 + 1)..).collect();
            doc.sections[*s0].paragraphs.truncate(*p0 + 1);
            doc.sections[*s0].paragraphs[*p0].runs.extend(tail_runs);
            coalesce_adjacent_text_runs(&mut doc.sections[*s0].paragraphs[*p0].runs);
            doc.sections[*s0].paragraphs.extend(trailing_paras);
            doc.sections.drain((*s0 + 1)..=*s1);
            return Ok(EditorPosition::body(*s0, *p0, s.byte_offset));
        }
    }

    // Case 3: Multi-paragraph range within the same TableCell
    if let (
        NodePath::TableCell {
            section: s0,
            paragraph: p0,
            cell_path: cp0,
            cell_para: lp0,
        },
        NodePath::TableCell {
            section: s1,
            paragraph: p1,
            cell_path: cp1,
            cell_para: lp1,
        },
    ) = (&s.path, &e.path)
        && s0 == s1
        && p0 == p1
        && cp0 == cp1
    {
        let (list, idx0) = resolve_paragraph_list_mut(doc, &s.path).ok_or_else(|| {
            Hwp2xError::InvalidIndex("TableCell delete container missing".to_string())
        })?;
        let idx1 = (*lp1).min(list.len().saturating_sub(1));
        if idx0 < idx1 {
            let p0_len = editable_text(&list[idx0]).len();
            delete_byte_range_in_paragraph(&mut list[idx0], s.byte_offset, p0_len);
            delete_byte_range_in_paragraph(&mut list[idx1], 0, e.byte_offset);
            let tail_runs = std::mem::take(&mut list[idx1].runs);
            list.drain((idx0 + 1)..=idx1);
            list[idx0].runs.extend(tail_runs);
            coalesce_adjacent_text_runs(&mut list[idx0].runs);
        } else {
            let _ = lp0;
        }
        return Ok(EditorPosition::new(s.path.clone(), s.byte_offset));
    }

    // Fallback: clip start paragraph tail and end paragraph head independently.
    if let Some(p) = resolve_paragraph_mut(doc, &s.path) {
        let len = editable_text(p).len();
        delete_byte_range_in_paragraph(p, s.byte_offset, len);
    }
    if let Some(p) = resolve_paragraph_mut(doc, &e.path) {
        delete_byte_range_in_paragraph(p, 0, e.byte_offset);
    }
    Ok(EditorPosition::new(s.path.clone(), s.byte_offset))
}

/// Merge consecutive pure-text [`Run`]s sharing identical `char_shape_id` and drop empty text runs.
pub(crate) fn coalesce_adjacent_text_runs(runs: &mut Vec<Run>) {
    let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        if run.text.is_empty() && run.control.is_none() {
            continue;
        }
        if run.control.is_none()
            && let Some(prev) = merged.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == run.char_shape_id
        {
            prev.text.push_str(&run.text);
            continue;
        }
        merged.push(run);
    }
    *runs = merged;
}

fn run_editable_byte_len(run: &Run) -> usize {
    let mut len = run.text.len();
    if let Some(ctrl) = &run.control {
        len += match ctrl {
            InlineControl::Tab | InlineControl::LineBreak => 1,
            InlineControl::Field(f) => f.text.len(),
            _ => 0,
        };
    }
    len
}

fn snap_str_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

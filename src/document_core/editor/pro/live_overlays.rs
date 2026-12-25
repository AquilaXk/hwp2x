//! Live Editor Overlays: Incremental Find/Replace Match Highlight Index,
//! Korean Linter Squiggle Geometry Ranges, Collaborative Remote-Cursor Overlays,
//! and Context-Aware Floating Context-Menu Builder.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time` (WASM-safe logical tick counters).

use crate::document_core::DocumentCore;
use crate::document_core::editor::cursor::{
    EditorPosition, NodePath, TextCoordinateMap, editable_text, resolve_paragraph,
    resolve_paragraph_mut,
};
use crate::document_core::editor::ime::dirty_region_for_path;
use crate::document_core::editor::pro::keymap_palette::{EditorCommandId, KeymapEngine};
use crate::document_core::editor::pro::korean_linter::{LintDiagnostic, LintSeverity};
use crate::document_core::editor::render_queries::{SceneHitTest, SceneObjectKind};
use crate::document_core::editor::selection::{EditorSelection, TableAddress, TextSelectionRange};
use crate::document_core::editor::smart_edit::EditorSession;
use crate::document_core::editor::{
    char_shape_at_position, commit_editor_mutation, delete_byte_range_in_paragraph,
    insert_text_in_paragraph,
};
use crate::document_core::hit_test::{CaretPos, CaretRect};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, InlineControl, TextWrapMode};
use crate::paint::{LogicalPos, SelectionRect, TextSourceTable};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------
// 1. Live Find / Replace Match Highlight Index (Incremental Invalidation)
// ---------------------------------------------------------------------------

/// Search behavior options for [`FindHighlightIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub search_tables: bool,
    pub wrap_around: bool,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            search_tables: true,
            wrap_around: true,
        }
    }
}

/// Single search hit with logical offsets and projected visual highlight rectangles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindMatch {
    pub id: usize,
    pub path: NodePath,
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    pub matched_text: String,
    pub visual_rects: Vec<SelectionRect>,
}

/// Telemetry counters for verifying incremental vs full-document find-index refreshes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindIndexStats {
    pub full_rebuilds: usize,
    pub incremental_refreshes: usize,
    pub paragraphs_rescanned: usize,
    pub total_matches: usize,
}

/// Live Find/Replace highlight index with per-paragraph incremental invalidation
/// and wrap-around current-match navigation.
#[derive(Debug, Clone, Default)]
pub struct FindHighlightIndex {
    query: String,
    options: FindOptions,
    per_paragraph: BTreeMap<NodePath, Vec<FindMatch>>,
    flat_matches: Vec<FindMatch>,
    current_index: Option<usize>,
    dirty_paths: BTreeSet<NodePath>,
    needs_full_rebuild: bool,
    synced_revision: u64,
    stats: FindIndexStats,
}

impl FindHighlightIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub const fn options(&self) -> FindOptions {
        self.options
    }

    pub const fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn matches(&self) -> &[FindMatch] {
        &self.flat_matches
    }

    pub fn match_count(&self) -> usize {
        self.flat_matches.len()
    }

    pub fn is_active(&self) -> bool {
        !self.query.is_empty()
    }

    pub const fn stats(&self) -> FindIndexStats {
        self.stats
    }

    /// Returns `(1-based current ordinal, total match count)` for status bar / find bar display.
    pub fn current_ordinal(&self) -> Option<(usize, usize)> {
        if self.flat_matches.is_empty() {
            return None;
        }
        self.current_index
            .map(|idx| (idx + 1, self.flat_matches.len()))
    }

    pub fn current_match(&self) -> Option<&FindMatch> {
        self.current_index
            .and_then(|idx| self.flat_matches.get(idx))
    }

    /// Update the active search query & options (triggers full rebuild on next sync).
    pub fn set_query(&mut self, query: impl Into<String>, options: FindOptions) {
        let q = query.into();
        if q != self.query || options != self.options {
            self.query = q;
            self.options = options;
            self.per_paragraph.clear();
            self.flat_matches.clear();
            self.current_index = None;
            self.dirty_paths.clear();
            self.needs_full_rebuild = !self.query.is_empty();
            self.synced_revision = 0;
        }
    }

    /// Clear active search query and all highlights.
    pub fn clear(&mut self) {
        self.query.clear();
        self.per_paragraph.clear();
        self.flat_matches.clear();
        self.current_index = None;
        self.dirty_paths.clear();
        self.needs_full_rebuild = false;
        self.stats.total_matches = 0;
    }

    /// Mark a single paragraph dirty for O(1-paragraph) incremental re-indexing on next sync.
    pub fn invalidate_paragraph(&mut self, path: &NodePath) {
        if !self.query.is_empty() && !self.needs_full_rebuild {
            self.dirty_paths.insert(path.clone());
        }
    }

    /// Mark the entire index dirty (e.g. after structural paragraph insert/delete/reorder).
    pub fn invalidate_all(&mut self) {
        if !self.query.is_empty() {
            self.needs_full_rebuild = true;
            self.dirty_paths.clear();
        }
    }

    /// Synchronize highlights with `doc` at `doc_revision`.
    /// - If only specific paragraphs were invalidated via [`Self::invalidate_paragraph`], re-scans
    ///   strictly those paragraphs (zero wasted work on untouched paragraphs!).
    /// - Otherwise performs a full rebuild when query changed or structural edits occurred.
    pub fn sync_with_document(
        &mut self,
        doc: &Document,
        doc_revision: u64,
        text_source: Option<&TextSourceTable>,
    ) {
        if self.query.is_empty() {
            self.flat_matches.clear();
            self.current_index = None;
            self.stats.total_matches = 0;
            self.synced_revision = doc_revision;
            return;
        }

        if self.needs_full_rebuild || (self.synced_revision == 0 && self.per_paragraph.is_empty()) {
            self.full_rebuild(doc, text_source);
            self.synced_revision = doc_revision;
            return;
        }

        if !self.dirty_paths.is_empty() {
            let dirty: Vec<NodePath> = std::mem::take(&mut self.dirty_paths).into_iter().collect();
            let prev_anchor = self.current_match().map(|m| (m.path.clone(), m.byte_start));

            for path in dirty {
                self.stats.paragraphs_rescanned += 1;
                if let Some(para) = resolve_paragraph(doc, &path) {
                    let text = editable_text(para);
                    let hits = scan_paragraph_matches(
                        &path,
                        &text,
                        &self.query,
                        self.options,
                        text_source,
                    );
                    if hits.is_empty() {
                        self.per_paragraph.remove(&path);
                    } else {
                        self.per_paragraph.insert(path, hits);
                    }
                } else {
                    self.per_paragraph.remove(&path);
                }
            }

            self.rebuild_flat_list(prev_anchor.as_ref());
            self.stats.incremental_refreshes += 1;
            self.synced_revision = doc_revision;
            return;
        }

        // If revision jumped without targeted invalidation, fall back to a safe full rebuild.
        if doc_revision != self.synced_revision {
            self.full_rebuild(doc, text_source);
            self.synced_revision = doc_revision;
        }
    }

    fn full_rebuild(&mut self, doc: &Document, text_source: Option<&TextSourceTable>) {
        let prev_anchor = self.current_match().map(|m| (m.path.clone(), m.byte_start));
        self.per_paragraph.clear();
        self.dirty_paths.clear();
        self.needs_full_rebuild = false;

        for (s_idx, sec) in doc.sections.iter().enumerate() {
            for (p_idx, para) in sec.paragraphs.iter().enumerate() {
                let path = NodePath::body(s_idx, p_idx);
                self.stats.paragraphs_rescanned += 1;
                let text = editable_text(para);
                let hits =
                    scan_paragraph_matches(&path, &text, &self.query, self.options, text_source);
                if !hits.is_empty() {
                    self.per_paragraph.insert(path, hits);
                }

                if self.options.search_tables {
                    let mut table_idx = 0usize;
                    for run in &para.runs {
                        if let Some(InlineControl::Table(tbl)) = &run.control {
                            for (r_idx, row) in tbl.rows.iter().enumerate() {
                                for cell in &row.cells {
                                    let c_idx = usize::from(cell.col);
                                    for (cp_idx, cp) in cell.paragraphs.iter().enumerate() {
                                        let cpath = NodePath::table_cell(
                                            s_idx, p_idx, table_idx, r_idx, c_idx, cp_idx,
                                        );
                                        self.stats.paragraphs_rescanned += 1;
                                        let ctext = editable_text(cp);
                                        let chits = scan_paragraph_matches(
                                            &cpath,
                                            &ctext,
                                            &self.query,
                                            self.options,
                                            None,
                                        );
                                        if !chits.is_empty() {
                                            self.per_paragraph.insert(cpath, chits);
                                        }
                                    }
                                }
                            }
                            table_idx += 1;
                        }
                    }
                }
            }
        }

        self.rebuild_flat_list(prev_anchor.as_ref());
        self.stats.full_rebuilds += 1;
    }

    fn rebuild_flat_list(&mut self, prev_anchor: Option<&(NodePath, usize)>) {
        self.flat_matches.clear();
        let mut id = 0usize;
        for hits in self.per_paragraph.values() {
            for h in hits {
                let mut m = h.clone();
                m.id = id;
                id += 1;
                self.flat_matches.push(m);
            }
        }
        self.stats.total_matches = self.flat_matches.len();

        if self.flat_matches.is_empty() {
            self.current_index = None;
        } else if let Some((prev_path, prev_byte)) = prev_anchor {
            let restored = self
                .flat_matches
                .iter()
                .position(|m| &m.path == prev_path && m.byte_start >= *prev_byte)
                .or_else(|| self.flat_matches.iter().position(|m| &m.path > prev_path))
                .unwrap_or(0);
            self.current_index = Some(restored);
        } else if self
            .current_index
            .is_none_or(|i| i >= self.flat_matches.len())
        {
            self.current_index = Some(0);
        }
    }

    /// Advance to the next search match (respecting `options.wrap_around`).
    pub fn next_match(&mut self) -> Option<&FindMatch> {
        let len = self.flat_matches.len();
        if len == 0 {
            self.current_index = None;
            return None;
        }
        let next_idx = match self.current_index {
            None => 0,
            Some(i) if i + 1 < len => i + 1,
            Some(_) if self.options.wrap_around => 0,
            Some(_) => return None,
        };
        self.current_index = Some(next_idx);
        self.flat_matches.get(next_idx)
    }

    /// Move to the previous search match (respecting `options.wrap_around`).
    pub fn prev_match(&mut self) -> Option<&FindMatch> {
        let len = self.flat_matches.len();
        if len == 0 {
            self.current_index = None;
            return None;
        }
        let prev_idx = match self.current_index {
            None => len - 1,
            Some(i) if i > 0 => i - 1,
            Some(0) if self.options.wrap_around => len - 1,
            Some(_) => return None,
        };
        self.current_index = Some(prev_idx);
        self.flat_matches.get(prev_idx)
    }

    /// Jump `current_index` to the nearest match at or after `pos`.
    pub fn select_nearest(&mut self, pos: &EditorPosition) -> Option<&FindMatch> {
        if self.flat_matches.is_empty() {
            self.current_index = None;
            return None;
        }
        let found = self
            .flat_matches
            .iter()
            .position(|m| {
                m.path > pos.path || (m.path == pos.path && m.byte_start >= pos.byte_offset)
            })
            .or(if self.options.wrap_around {
                Some(0)
            } else {
                None
            });
        self.current_index = found;
        found.and_then(|i| self.flat_matches.get(i))
    }

    /// Replace the currently highlighted match in [`DocumentCore`] atomically and refresh only that paragraph.
    pub fn replace_current(
        &mut self,
        core: &mut DocumentCore,
        replacement: &str,
    ) -> Result<Option<EditorPosition>> {
        let Some(cur) = self.current_match().cloned() else {
            return Ok(None);
        };
        let dirty = dirty_region_for_path(&cur.path);
        let path_clone = cur.path.clone();
        let rep = replacement.to_string();

        let new_pos = commit_editor_mutation(core, "FindReplaceCurrent", dirty, |doc| {
            let cs_id = char_shape_at_position(
                doc,
                &EditorPosition::new(path_clone.clone(), cur.byte_start),
            );
            let p = resolve_paragraph_mut(doc, &path_clone).ok_or_else(|| {
                Hwp2xError::InvalidIndex("Find replace target paragraph missing".to_string())
            })?;
            delete_byte_range_in_paragraph(p, cur.byte_start, cur.byte_end);
            insert_text_in_paragraph(p, cur.byte_start, &rep, cs_id);
            Ok(EditorPosition::new(
                path_clone.clone(),
                cur.byte_start + rep.len(),
            ))
        })?;

        self.invalidate_paragraph(&cur.path);
        let ts = core.text_source_table();
        self.sync_with_document(core.document(), core.revision(), Some(&ts));
        Ok(Some(new_pos))
    }

    /// Replace all indexed matches in reverse document order inside a single atomic Undo transaction.
    pub fn replace_all(&mut self, core: &mut DocumentCore, replacement: &str) -> Result<usize> {
        if self.flat_matches.is_empty() {
            return Ok(0);
        }
        let mut to_replace = self.flat_matches.clone();
        to_replace.sort_by(|a, b| {
            b.path
                .cmp(&a.path)
                .then_with(|| b.byte_start.cmp(&a.byte_start))
        });

        let rep = replacement.to_string();
        core.begin_transaction("FindReplaceAll");
        let mut count = 0usize;
        let mut touched_paths = BTreeSet::new();

        for m in to_replace {
            let dirty = dirty_region_for_path(&m.path);
            let path_clone = m.path.clone();
            let rep_clone = rep.clone();
            let res = commit_editor_mutation(core, "FindReplaceItem", dirty, |doc| {
                let cs_id = char_shape_at_position(
                    doc,
                    &EditorPosition::new(path_clone.clone(), m.byte_start),
                );
                let p = resolve_paragraph_mut(doc, &path_clone).ok_or_else(|| {
                    Hwp2xError::InvalidIndex("Find replace target paragraph missing".to_string())
                })?;
                delete_byte_range_in_paragraph(p, m.byte_start, m.byte_end);
                insert_text_in_paragraph(p, m.byte_start, &rep_clone, cs_id);
                Ok(())
            });
            if res.is_ok() {
                count += 1;
                touched_paths.insert(m.path);
            }
        }
        let _ = core.commit_transaction()?;

        for p in touched_paths {
            self.invalidate_paragraph(&p);
        }
        let ts = core.text_source_table();
        self.sync_with_document(core.document(), core.revision(), Some(&ts));
        Ok(count)
    }
}

fn scan_paragraph_matches(
    path: &NodePath,
    text: &str,
    query: &str,
    opts: FindOptions,
    text_source: Option<&TextSourceTable>,
) -> Vec<FindMatch> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }

    // Build case-normalized character streams with exact original UTF-8 byte offsets
    // so case-insensitive matching works cleanly even for non-ASCII / Unicode characters.
    let hay_chars: Vec<(usize, char)> = text.char_indices().collect();
    let needle_chars: Vec<char> = if opts.case_sensitive {
        query.chars().collect()
    } else {
        query.chars().map(|c| c.to_ascii_lowercase()).collect()
    };
    let n_len = needle_chars.len();
    if n_len == 0 || hay_chars.len() < n_len {
        return Vec::new();
    }

    let coord_map = TextCoordinateMap::build(text);
    let mut out = Vec::new();
    let mut i = 0usize;

    while i + n_len <= hay_chars.len() {
        let mut matched = true;
        for k in 0..n_len {
            let hc = if opts.case_sensitive {
                hay_chars[i + k].1
            } else {
                hay_chars[i + k].1.to_ascii_lowercase()
            };
            if hc != needle_chars[k] {
                matched = false;
                break;
            }
        }
        if matched {
            let b_start = hay_chars[i].0;
            let b_end = if i + n_len < hay_chars.len() {
                hay_chars[i + n_len].0
            } else {
                text.len()
            };
            let boundary_ok = if opts.whole_word {
                let left_ok = i == 0 || !is_word_char(hay_chars[i - 1].1);
                let right_ok =
                    i + n_len >= hay_chars.len() || !is_word_char(hay_chars[i + n_len].1);
                left_ok && right_ok
            } else {
                true
            };
            if boundary_ok {
                let char_start = coord_map.utf8_to_char_index(b_start);
                let char_end = coord_map.utf8_to_char_index(b_end);
                let visual_rects =
                    project_body_range_rects(path, char_start, char_end, text_source);
                out.push(FindMatch {
                    id: 0,
                    path: path.clone(),
                    byte_start: b_start,
                    byte_end: b_end,
                    char_start,
                    char_end,
                    matched_text: text[b_start..b_end].to_string(),
                    visual_rects,
                });
                i += n_len;
                continue;
            }
        }
        i += 1;
    }

    out
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn project_body_range_rects(
    path: &NodePath,
    char_start: usize,
    char_end: usize,
    text_source: Option<&TextSourceTable>,
) -> Vec<SelectionRect> {
    let Some(table) = text_source else {
        return Vec::new();
    };
    if let NodePath::Body { section, paragraph } = path {
        table.selection_rects(
            LogicalPos::new(*section, *paragraph, char_start),
            LogicalPos::new(*section, *paragraph, char_end),
        )
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// 2. Spell / Korean Linter Squiggle Geometry Ranges
// ---------------------------------------------------------------------------

/// Visual underline decoration style for inline diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SquiggleStyle {
    /// Spelling / orthography error (`#E53935`).
    WavyRed,
    /// Korean spacing / grammar warning (`#1E88E5` / `#2E7D32`).
    WavyGreen,
    /// Typographic / optional style hint (`#8E24AA`).
    DottedPurple,
}

impl From<LintSeverity> for SquiggleStyle {
    fn from(sev: LintSeverity) -> Self {
        match sev {
            LintSeverity::Error => Self::WavyRed,
            LintSeverity::Warning => Self::WavyGreen,
            LintSeverity::Style => Self::DottedPurple,
        }
    }
}

/// Visual squiggle underline segment rendered directly beneath text runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SquiggleRange {
    pub diagnostic_id: u64,
    pub rule_code: String,
    pub style: SquiggleStyle,
    pub path: NodePath,
    pub byte_start: usize,
    pub byte_end: usize,
    pub page_idx: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub baseline_y: f64,
    pub tooltip_ko: String,
}

/// Project [`LintDiagnostic`]s onto visual [`SquiggleRange`] underline segments using `text_source`.
pub fn build_squiggle_overlays(
    diagnostics: &[LintDiagnostic],
    text_source: Option<&TextSourceTable>,
) -> Vec<SquiggleRange> {
    let mut out = Vec::with_capacity(diagnostics.len());

    for diag in diagnostics {
        let style = SquiggleStyle::from(diag.severity);
        let rects =
            project_body_range_rects(&diag.path, diag.char_start, diag.char_end, text_source);

        if rects.is_empty() {
            // Deterministic logical fallback geometry (e.g. inside table cell or before first layout).
            let est_char_w = 10.0f64;
            let char_len = diag.char_end.saturating_sub(diag.char_start).max(1) as f64;
            out.push(SquiggleRange {
                diagnostic_id: diag.id,
                rule_code: diag.rule_code.clone(),
                style,
                path: diag.path.clone(),
                byte_start: diag.byte_start,
                byte_end: diag.byte_end,
                page_idx: 0,
                x: diag.char_start as f64 * est_char_w,
                y: 0.0,
                width: char_len * est_char_w,
                baseline_y: 12.0,
                tooltip_ko: diag.message_ko.clone(),
            });
        } else {
            for r in rects {
                out.push(SquiggleRange {
                    diagnostic_id: diag.id,
                    rule_code: diag.rule_code.clone(),
                    style,
                    path: diag.path.clone(),
                    byte_start: diag.byte_start,
                    byte_end: diag.byte_end,
                    page_idx: r.page_idx,
                    x: r.x,
                    y: r.y + r.height,
                    width: r.width.max(4.0),
                    baseline_y: r.baseline_y,
                    tooltip_ko: diag.message_ko.clone(),
                });
            }
        }
    }

    out
}

// ---------------------------------------------------------------------------
// 3. Collaborative Remote-Cursor Caret Overlays
// ---------------------------------------------------------------------------

/// Presence & live selection state of one remote collaborator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCollaborator {
    pub user_id: String,
    pub display_name: String,
    pub color: ColorRef,
    pub selection: EditorSelection,
    pub last_active_tick: u64,
    pub is_typing: bool,
}

/// Rendered remote collaborator caret, selection highlight rects, and floating name badge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCursorOverlay {
    pub user_id: String,
    pub display_name: String,
    pub color: ColorRef,
    pub caret_rect: Option<CaretRect>,
    pub selection_rects: Vec<SelectionRect>,
    pub badge_x: f64,
    pub badge_y: f64,
    pub is_typing: bool,
}

/// Manages collaborative remote cursors with deterministic tick pruning and local-edit OT shifting.
#[derive(Debug, Clone, Default)]
pub struct RemoteCursorManager {
    collaborators: BTreeMap<String, RemoteCollaborator>,
}

impl RemoteCursorManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&mut self, collaborator: RemoteCollaborator) {
        self.collaborators
            .insert(collaborator.user_id.clone(), collaborator);
    }

    pub fn remove(&mut self, user_id: &str) -> bool {
        self.collaborators.remove(user_id).is_some()
    }

    pub fn get(&self, user_id: &str) -> Option<&RemoteCollaborator> {
        self.collaborators.get(user_id)
    }

    pub fn len(&self) -> usize {
        self.collaborators.len()
    }

    pub fn is_empty(&self) -> bool {
        self.collaborators.is_empty()
    }

    /// Evict remote cursors whose `last_active_tick` is older than `now_tick - max_idle_ticks`.
    pub fn prune_stale(&mut self, now_tick: u64, max_idle_ticks: u64) -> usize {
        let before = self.collaborators.len();
        self.collaborators
            .retain(|_, c| now_tick.saturating_sub(c.last_active_tick) <= max_idle_ticks);
        before.saturating_sub(self.collaborators.len())
    }

    /// Transform all remote cursor positions in `edited_path` after a local byte-range edit
    /// (`[edit_byte_offset .. edit_byte_offset + deleted_bytes)` replaced with `inserted_bytes`).
    pub fn transform_after_local_edit(
        &mut self,
        edited_path: &NodePath,
        edit_byte_offset: usize,
        deleted_bytes: usize,
        inserted_bytes: usize,
    ) {
        for collab in self.collaborators.values_mut() {
            match &mut collab.selection {
                EditorSelection::Caret(pos) => {
                    transform_pos(
                        pos,
                        edited_path,
                        edit_byte_offset,
                        deleted_bytes,
                        inserted_bytes,
                    );
                }
                EditorSelection::TextRange(range) => {
                    transform_pos(
                        &mut range.anchor,
                        edited_path,
                        edit_byte_offset,
                        deleted_bytes,
                        inserted_bytes,
                    );
                    transform_pos(
                        &mut range.focus,
                        edited_path,
                        edit_byte_offset,
                        deleted_bytes,
                        inserted_bytes,
                    );
                }
                EditorSelection::MultiRange(set) => {
                    let mut updated = Vec::with_capacity(set.len());
                    for r in set.ranges() {
                        let mut nr = r.clone();
                        transform_pos(
                            &mut nr.anchor,
                            edited_path,
                            edit_byte_offset,
                            deleted_bytes,
                            inserted_bytes,
                        );
                        transform_pos(
                            &mut nr.focus,
                            edited_path,
                            edit_byte_offset,
                            deleted_bytes,
                            inserted_bytes,
                        );
                        updated.push(nr);
                    }
                    let primary = set.primary_index();
                    collab.selection = EditorSelection::multi_range(
                        crate::document_core::editor::selection::SelectionSet::from_ranges(
                            updated, primary,
                        ),
                    );
                }
                _ => {}
            }
        }
    }

    /// Project all active remote collaborators into visual [`RemoteCursorOverlay`] geometries.
    pub fn compute_overlays(&self, core: &DocumentCore) -> Vec<RemoteCursorOverlay> {
        let doc = core.document();
        let ts = core.text_source_table();
        let mut out = Vec::with_capacity(self.collaborators.len());

        for collab in self.collaborators.values() {
            let selection_rects = collab.selection.project_selection_rects(doc, &ts);
            let caret_rect = collab.selection.primary_position().and_then(|pos| {
                if let NodePath::Body { section, paragraph } = pos.path {
                    let char_off = resolve_paragraph(doc, &pos.path).map_or(0, |p| {
                        TextCoordinateMap::build(&editable_text(p))
                            .utf8_to_char_index(pos.byte_offset)
                    });
                    core.caret_geometry(CaretPos::new(section, paragraph, char_off))
                } else {
                    None
                }
            });

            let (badge_x, badge_y) = if let Some(cr) = caret_rect {
                (cr.x, (cr.y - 18.0).max(0.0))
            } else if let Some(first_rect) = selection_rects.first() {
                (first_rect.x, (first_rect.y - 18.0).max(0.0))
            } else {
                (0.0, 0.0)
            };

            out.push(RemoteCursorOverlay {
                user_id: collab.user_id.clone(),
                display_name: collab.display_name.clone(),
                color: collab.color,
                caret_rect,
                selection_rects,
                badge_x,
                badge_y,
                is_typing: collab.is_typing,
            });
        }

        out
    }
}

fn transform_pos(
    pos: &mut EditorPosition,
    edited_path: &NodePath,
    edit_start: usize,
    deleted: usize,
    inserted: usize,
) {
    if &pos.path != edited_path {
        return;
    }
    let edit_end = edit_start.saturating_add(deleted);
    if pos.byte_offset <= edit_start {
        // Strictly before or at edit origin: unchanged.
    } else if pos.byte_offset < edit_end {
        // Inside deleted region: collapse to end of inserted replacement.
        pos.byte_offset = edit_start.saturating_add(inserted);
    } else {
        // Strictly after edit: shift by `(inserted - deleted)`.
        pos.byte_offset = pos
            .byte_offset
            .saturating_sub(deleted)
            .saturating_add(inserted);
    }
}

// ---------------------------------------------------------------------------
// 4. Context-Aware Floating Context-Menu Builder
// ---------------------------------------------------------------------------

/// Semantic target classification that governs which context menu items appear.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ContextMenuTarget {
    Text {
        has_selection: bool,
        has_lint_quick_fix: bool,
    },
    TableCell {
        can_merge: bool,
        can_split: bool,
        row_count: usize,
        col_count: usize,
    },
    Image {
        object_id: u32,
        wrap_mode: TextWrapMode,
    },
    Equation {
        object_id: Option<u32>,
        script: String,
    },
    Hyperlink {
        url: String,
    },
    Shape {
        object_id: u32,
        object_kind: SceneObjectKind,
    },
}

/// One actionable entry (or separator / submenu) in [`FloatingContextMenu`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextMenuItem {
    pub id: String,
    pub label_ko: String,
    pub label_en: String,
    pub shortcut: Option<String>,
    pub command: Option<EditorCommandId>,
    pub enabled: bool,
    pub checked: Option<bool>,
    pub is_separator: bool,
    /// When present, clicking applies `(diagnostic_id, fix_index)` from [`super::KoreanLinter`].
    pub lint_quick_fix: Option<(u64, usize)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub submenu: Vec<ContextMenuItem>,
}

impl ContextMenuItem {
    pub fn separator() -> Self {
        Self {
            id: "separator".to_string(),
            label_ko: String::new(),
            label_en: String::new(),
            shortcut: None,
            command: None,
            enabled: false,
            checked: None,
            is_separator: true,
            lint_quick_fix: None,
            submenu: Vec::new(),
        }
    }

    pub fn action(
        id: &str,
        label_ko: &str,
        label_en: &str,
        command: Option<EditorCommandId>,
        keymap: &KeymapEngine,
        enabled: bool,
    ) -> Self {
        let shortcut = command.and_then(|c| keymap.shortcut_for(c));
        Self {
            id: id.to_string(),
            label_ko: label_ko.to_string(),
            label_en: label_en.to_string(),
            shortcut,
            command,
            enabled,
            checked: None,
            is_separator: false,
            lint_quick_fix: None,
            submenu: Vec::new(),
        }
    }
}

/// Complete floating context menu ready for UI rendering at `(anchor_x_px, anchor_y_px)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatingContextMenu {
    pub target: ContextMenuTarget,
    pub anchor_x_px: f64,
    pub anchor_y_px: f64,
    pub items: Vec<ContextMenuItem>,
}

/// Build a context-aware [`FloatingContextMenu`] adapting dynamically to text, Korean linter
/// squiggles, table cells, images, equations, shapes, and hyperlinks.
pub fn build_context_menu(
    session: &EditorSession,
    keymap: &KeymapEngine,
    diagnostics: &[LintDiagnostic],
    scene_hit: &SceneHitTest,
    anchor_x_px: f64,
    anchor_y_px: f64,
) -> FloatingContextMenu {
    let doc = session.document();
    let has_clipboard = !session.clipboard_history().is_empty();

    // 1. Check scene hit first for floating/inline Objects (Picture, Equation, Shape, Hyperlink).
    match scene_hit {
        SceneHitTest::ObjectBody {
            object_id,
            object_kind: SceneObjectKind::Picture,
        }
        | SceneHitTest::ResizeHandle { object_id, .. }
            if matches!(
                scene_object_kind(session, *object_id),
                Some(SceneObjectKind::Picture)
            ) =>
        {
            return build_image_context_menu(*object_id, keymap, anchor_x_px, anchor_y_px);
        }
        SceneHitTest::ObjectBody {
            object_id,
            object_kind: SceneObjectKind::Equation,
        } => {
            return build_equation_context_menu(
                Some(*object_id),
                String::new(),
                keymap,
                anchor_x_px,
                anchor_y_px,
            );
        }
        SceneHitTest::ObjectBody {
            object_id,
            object_kind,
        } if !matches!(object_kind, SceneObjectKind::TableFrame) => {
            return build_shape_context_menu(
                *object_id,
                *object_kind,
                keymap,
                anchor_x_px,
                anchor_y_px,
            );
        }
        SceneHitTest::Hyperlink { url, .. } => {
            return build_hyperlink_context_menu(url, keymap, anchor_x_px, anchor_y_px);
        }
        _ => {}
    }

    // 2. Check if active selection is an inline Equation paragraph!
    if let Some(pos) = session.selection().primary_position()
        && let Some(para) = resolve_paragraph(doc, &pos.path)
        && editable_text(para).is_empty()
        && let Some(eq) = para.runs.iter().find_map(|r| match &r.control {
            Some(InlineControl::Equation(eq)) => Some(eq),
            _ => None,
        })
    {
        return build_equation_context_menu(
            None,
            eq.script.clone(),
            keymap,
            anchor_x_px,
            anchor_y_px,
        );
    }

    // 3. Check Table Cell context (either rectangular `TableCellRange` or caret inside `NodePath::TableCell`).
    if let EditorSelection::TableCellRange(cr) = session.selection() {
        let (rows, cols) = cr
            .table_path
            .resolve(doc)
            .map_or((0, 0), |t| (t.rows.len(), usize::from(t.col_count)));
        let can_merge = cr.covered_anchors.len() >= 2;
        let can_split = cr.covered_anchors.len() == 1;
        return build_table_context_menu(
            can_merge,
            can_split,
            rows,
            cols,
            keymap,
            has_clipboard,
            anchor_x_px,
            anchor_y_px,
        );
    }

    if let Some(pos) = session.selection().primary_position()
        && let Some((table_addr, _, _)) = TableAddress::from_cell_node_path(&pos.path)
    {
        let (rows, cols) = table_addr
            .resolve(doc)
            .map_or((0, 0), |t| (t.rows.len(), usize::from(t.col_count)));
        return build_table_context_menu(
            false,
            true,
            rows,
            cols,
            keymap,
            has_clipboard,
            anchor_x_px,
            anchor_y_px,
        );
    }

    // 4. Default: Rich Text context (with Korean linter quick-fix injection if over a diagnostic!).
    let has_selection = !session.selection().is_collapsed_caret();
    let hit_pos = match scene_hit {
        SceneHitTest::TextCaret(p) => Some(p.clone()),
        _ => session.selection().primary_position(),
    };
    let matching_diag = hit_pos.as_ref().and_then(|pos| {
        diagnostics.iter().find(|d| {
            d.path == pos.path && pos.byte_offset >= d.byte_start && pos.byte_offset <= d.byte_end
        })
    });

    let mut items = Vec::new();
    let has_lint_quick_fix = if let Some(diag) = matching_diag {
        for (fix_idx, fix) in diag.quick_fixes.iter().enumerate() {
            items.push(ContextMenuItem {
                id: format!("lint_fix_{}_{}", diag.id, fix_idx),
                label_ko: format!("맞춤법 수정: {}", fix.title),
                label_en: format!("Fix: {}", fix.replacement),
                shortcut: None,
                command: None,
                enabled: true,
                checked: None,
                is_separator: false,
                lint_quick_fix: Some((diag.id, fix_idx)),
                submenu: Vec::new(),
            });
        }
        if !diag.quick_fixes.is_empty() {
            items.push(ContextMenuItem::separator());
            true
        } else {
            false
        }
    } else {
        false
    };

    items.push(ContextMenuItem::action(
        "cut",
        "오려두기",
        "Cut",
        Some(EditorCommandId::Cut),
        keymap,
        has_selection,
    ));
    items.push(ContextMenuItem::action(
        "copy",
        "복사하기",
        "Copy",
        Some(EditorCommandId::Copy),
        keymap,
        has_selection,
    ));
    items.push(ContextMenuItem::action(
        "paste",
        "붙여넣기",
        "Paste",
        Some(EditorCommandId::Paste),
        keymap,
        true,
    ));
    items.push(ContextMenuItem::action(
        "paste_plain",
        "텍스트만 붙여넣기",
        "Paste Plain Text",
        Some(EditorCommandId::PastePlainText),
        keymap,
        true,
    ));
    items.push(ContextMenuItem::separator());
    items.push(ContextMenuItem::action(
        "char_shape",
        "글자 모양...",
        "Character Shape...",
        Some(EditorCommandId::OpenCharShapeDialog),
        keymap,
        true,
    ));
    items.push(ContextMenuItem::action(
        "para_shape",
        "문단 모양...",
        "Paragraph Shape...",
        Some(EditorCommandId::OpenParaShapeDialog),
        keymap,
        true,
    ));
    items.push(ContextMenuItem::action(
        "copy_format",
        "모양 복사",
        "Copy Format",
        Some(EditorCommandId::CopyFormat),
        keymap,
        true,
    ));
    items.push(ContextMenuItem::separator());
    items.push(ContextMenuItem::action(
        "insert_hyperlink",
        "하이퍼링크...",
        "Insert Hyperlink...",
        Some(EditorCommandId::InsertHyperlink),
        keymap,
        true,
    ));
    items.push(ContextMenuItem::action(
        "run_linter",
        "맞춤법/띄어쓰기 검사",
        "Run Korean Linter",
        Some(EditorCommandId::RunKoreanLinter),
        keymap,
        true,
    ));

    FloatingContextMenu {
        target: ContextMenuTarget::Text {
            has_selection,
            has_lint_quick_fix,
        },
        anchor_x_px,
        anchor_y_px,
        items,
    }
}

fn scene_object_kind(session: &EditorSession, object_id: u32) -> Option<SceneObjectKind> {
    session
        .scene_objects()
        .iter()
        .find(|o| o.object_id == object_id)
        .map(|o| o.kind)
}

#[allow(clippy::too_many_arguments)]
fn build_table_context_menu(
    can_merge: bool,
    can_split: bool,
    row_count: usize,
    col_count: usize,
    keymap: &KeymapEngine,
    _has_clipboard: bool,
    anchor_x_px: f64,
    anchor_y_px: f64,
) -> FloatingContextMenu {
    let items = vec![
        ContextMenuItem::action(
            "table_merge",
            "셀 합치기 (병합)",
            "Merge Cells",
            Some(EditorCommandId::TableMergeCells),
            keymap,
            can_merge,
        ),
        ContextMenuItem::action(
            "table_split",
            "셀 나누기",
            "Split Cell",
            Some(EditorCommandId::TableSplitCell),
            keymap,
            can_split,
        ),
        ContextMenuItem::separator(),
        ContextMenuItem::action(
            "table_row_above",
            "위에 줄 추가",
            "Insert Row Above",
            Some(EditorCommandId::TableInsertRowAbove),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "table_row_below",
            "아래에 줄 추가",
            "Insert Row Below",
            Some(EditorCommandId::TableInsertRowBelow),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "table_col_left",
            "왼쪽에 칸 추가",
            "Insert Column Left",
            Some(EditorCommandId::TableInsertColLeft),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "table_col_right",
            "오른쪽에 칸 추가",
            "Insert Column Right",
            Some(EditorCommandId::TableInsertColRight),
            keymap,
            true,
        ),
        ContextMenuItem::separator(),
        ContextMenuItem::action(
            "table_del_row",
            "줄 지우기",
            "Delete Row",
            Some(EditorCommandId::TableDeleteRow),
            keymap,
            row_count > 1,
        ),
        ContextMenuItem::action(
            "table_del_col",
            "칸 지우기",
            "Delete Column",
            Some(EditorCommandId::TableDeleteCol),
            keymap,
            col_count > 1,
        ),
        ContextMenuItem::separator(),
        ContextMenuItem::action(
            "table_eq_w",
            "셀 너비 같게",
            "Equalize Column Widths",
            Some(EditorCommandId::TableEqualizeColWidths),
            keymap,
            col_count > 1,
        ),
        ContextMenuItem::action(
            "table_eq_h",
            "셀 높이 같게",
            "Equalize Row Heights",
            Some(EditorCommandId::TableEqualizeRowHeights),
            keymap,
            row_count > 1,
        ),
        ContextMenuItem::action(
            "table_border",
            "셀 테두리/배경...",
            "Cell Border & Shading...",
            Some(EditorCommandId::TableCellBorderDialog),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "table_sum",
            "블록 합계 (SUM)",
            "Auto Sum",
            Some(EditorCommandId::TableAutoSum),
            keymap,
            true,
        ),
    ];

    FloatingContextMenu {
        target: ContextMenuTarget::TableCell {
            can_merge,
            can_split,
            row_count,
            col_count,
        },
        anchor_x_px,
        anchor_y_px,
        items,
    }
}

fn build_image_context_menu(
    object_id: u32,
    keymap: &KeymapEngine,
    anchor_x_px: f64,
    anchor_y_px: f64,
) -> FloatingContextMenu {
    let wrap_submenu = vec![
        ContextMenuItem::action("wrap_square", "어울림", "Square", None, keymap, true),
        ContextMenuItem::action(
            "wrap_top_bottom",
            "자리 차지",
            "Top and Bottom",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::action("wrap_behind", "글 뒤로", "Behind Text", None, keymap, true),
        ContextMenuItem::action(
            "wrap_front",
            "글 앞으로",
            "In Front of Text",
            None,
            keymap,
            true,
        ),
    ];

    let mut wrap_item = ContextMenuItem::action(
        "image_wrap",
        "본문과의 배치",
        "Text Wrapping",
        None,
        keymap,
        true,
    );
    wrap_item.submenu = wrap_submenu;

    let items = vec![
        ContextMenuItem::action(
            "image_props",
            "개체 속성...",
            "Image Properties...",
            None,
            keymap,
            true,
        ),
        wrap_item,
        ContextMenuItem::action(
            "image_alt",
            "대체 텍스트 편집...",
            "Edit Alt Text...",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "image_reset",
            "원래 크기로 복원",
            "Reset Original Size",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::separator(),
        ContextMenuItem::action(
            "cut",
            "오려두기",
            "Cut",
            Some(EditorCommandId::Cut),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "copy",
            "복사하기",
            "Copy",
            Some(EditorCommandId::Copy),
            keymap,
            true,
        ),
    ];

    FloatingContextMenu {
        target: ContextMenuTarget::Image {
            object_id,
            wrap_mode: TextWrapMode::TopAndBottom,
        },
        anchor_x_px,
        anchor_y_px,
        items,
    }
}

fn build_equation_context_menu(
    object_id: Option<u32>,
    script: String,
    keymap: &KeymapEngine,
    anchor_x_px: f64,
    anchor_y_px: f64,
) -> FloatingContextMenu {
    let items = vec![
        ContextMenuItem::action(
            "eq_edit",
            "수식 고치기...",
            "Edit Equation...",
            Some(EditorCommandId::InsertEquation),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "eq_copy_script",
            "수식 스크립트 복사",
            "Copy Equation Script",
            Some(EditorCommandId::Copy),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "eq_size",
            "수식 글자 크기...",
            "Equation Font Size...",
            Some(EditorCommandId::OpenCharShapeDialog),
            keymap,
            true,
        ),
        ContextMenuItem::separator(),
        ContextMenuItem::action(
            "cut",
            "오려두기",
            "Cut",
            Some(EditorCommandId::Cut),
            keymap,
            true,
        ),
    ];

    FloatingContextMenu {
        target: ContextMenuTarget::Equation { object_id, script },
        anchor_x_px,
        anchor_y_px,
        items,
    }
}

fn build_shape_context_menu(
    object_id: u32,
    object_kind: SceneObjectKind,
    keymap: &KeymapEngine,
    anchor_x_px: f64,
    anchor_y_px: f64,
) -> FloatingContextMenu {
    let items = vec![
        ContextMenuItem::action(
            "shape_edit_text",
            "도형 안에 글자 넣기",
            "Edit Shape Text",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "shape_front",
            "맨 앞으로 가져오기",
            "Bring to Front",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "shape_back",
            "맨 뒤로 보내기",
            "Send to Back",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::separator(),
        ContextMenuItem::action(
            "cut",
            "오려두기",
            "Cut",
            Some(EditorCommandId::Cut),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "copy",
            "복사하기",
            "Copy",
            Some(EditorCommandId::Copy),
            keymap,
            true,
        ),
    ];

    FloatingContextMenu {
        target: ContextMenuTarget::Shape {
            object_id,
            object_kind,
        },
        anchor_x_px,
        anchor_y_px,
        items,
    }
}

fn build_hyperlink_context_menu(
    url: &str,
    keymap: &KeymapEngine,
    anchor_x_px: f64,
    anchor_y_px: f64,
) -> FloatingContextMenu {
    let items = vec![
        ContextMenuItem::action(
            "link_open",
            "하이퍼링크 열기",
            "Open Hyperlink",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "link_edit",
            "하이퍼링크 고치기...",
            "Edit Hyperlink...",
            Some(EditorCommandId::InsertHyperlink),
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "link_copy",
            "링크 주소 복사",
            "Copy Link Address",
            None,
            keymap,
            true,
        ),
        ContextMenuItem::action(
            "link_remove",
            "하이퍼링크 지우기",
            "Remove Hyperlink",
            None,
            keymap,
            true,
        ),
    ];

    FloatingContextMenu {
        target: ContextMenuTarget::Hyperlink {
            url: url.to_string(),
        },
        anchor_x_px,
        anchor_y_px,
        items,
    }
}

/// Convenience helper for building a [`TextSelectionRange`] spanning a [`FindMatch`].
pub fn selection_for_find_match(m: &FindMatch) -> EditorSelection {
    EditorSelection::TextRange(TextSelectionRange::new(
        EditorPosition::new(m.path.clone(), m.byte_start),
        EditorPosition::new(m.path.clone(), m.byte_end),
    ))
}

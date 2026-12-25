//! Incremental `PageCheckpoint`, Structural FNV-1a Boundary Fingerprinting & `ParaLayoutCache`.
//!
//! Captures the exact deterministic flow state at every page entry and exit boundary so that
//! `LayoutEngineV2::relayout_incremental` can start from the latest clean checkpoint before an
//! edited paragraph and **terminate early** the instant a newly laid-out page's exit checkpoint
//! matches the cached entry checkpoint of the following page (O(1) pages re-laid-out on
//! single-paragraph edits inside 50+ page documents).

use crate::model::{ColDef, PageHidingFlags, Paragraph, ParagraphExt};
use crate::paint::fnv1a_64;
use crate::renderer::pagination::{AutoNumCounters, LineNumberState, NoteCounterState};
use crate::renderer::typeset::TypesetParagraph;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};

/// Maximum cached paragraphs in [`ParaLayoutCache`] before deterministic FIFO eviction.
pub const MAX_PARA_CACHE_ENTRIES: usize = 4096;

/// Quantize a floating-point pixel value to `1/64 px` integer units for deterministic hashing
/// and equality (eliminating `-0.0` vs `+0.0` and sub-ulp drift).
#[inline]
pub fn quantize_px(v: f64) -> i64 {
    if !v.is_finite() {
        return 0;
    }
    (v * 64.0).round() as i64
}

/// Structural cursor identifying the exact logical start/end position of a page boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct StructuralCursor {
    pub section_idx: usize,
    pub para_idx: usize,
    /// 0-based visual line index inside `para_idx` (`0` = start of paragraph).
    pub line_idx: usize,
    /// 0-based row offset for multi-page table continuation (`0` = not mid-table).
    pub table_row_offset: usize,
}

impl StructuralCursor {
    pub const fn new(section_idx: usize, para_idx: usize, line_idx: usize) -> Self {
        Self {
            section_idx,
            para_idx,
            line_idx,
            table_row_offset: 0,
        }
    }

    /// Compare structural document position lexicographically.
    #[inline]
    pub fn is_at_or_before(&self, section_idx: usize, para_idx: usize) -> bool {
        (self.section_idx, self.para_idx) <= (section_idx, para_idx)
    }
}

/// Active multi-column flow state captured at a page boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct ColumnCheckpointState {
    pub col_index: usize,
    pub cursor_y_q64: i64,
    pub band_top_y_q64: i64,
    pub active_col_def_hash: u64,
}

/// Active page furniture state (master page, header, footer, page hiding, page-num position).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FurnitureCheckpointState {
    pub page_number: u32,
    pub page_in_section: usize,
    pub active_header_hash: u64,
    pub active_footer_hash: u64,
    pub active_master_page_hash: u64,
    pub hiding_bits: u8,
    pub page_num_pos_hash: u64,
}

impl FurnitureCheckpointState {
    /// Pack [`PageHidingFlags`] into 6 deterministic bits.
    #[inline]
    pub const fn pack_hiding_flags(flags: PageHidingFlags) -> u8 {
        let mut bits = 0u8;
        if flags.hide_header {
            bits |= 1 << 0;
        }
        if flags.hide_footer {
            bits |= 1 << 1;
        }
        if flags.hide_master_page {
            bits |= 1 << 2;
        }
        if flags.hide_border {
            bits |= 1 << 3;
        }
        if flags.hide_fill {
            bits |= 1 << 4;
        }
        if flags.hide_page_num {
            bits |= 1 << 5;
        }
        bits
    }
}

/// Running numbering, note, and line-number counters at a page boundary.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CounterCheckpointState {
    pub auto_nums: AutoNumCounters,
    pub note_counters: NoteCounterState,
    pub line_number_state: LineNumberState,
    pub endnote_count: usize,
    pub numbering_state_hash: u64,
}

/// Deterministic page-boundary state snapshot powering O(1) incremental re-layout and early termination.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageCheckpoint {
    pub page_index: usize,
    pub cursor: StructuralCursor,
    pub column_state: ColumnCheckpointState,
    pub furniture: FurnitureCheckpointState,
    pub counters: CounterCheckpointState,
    pub deferred_floats_hash: u64,
    pub carryover_footnote_hash: u64,
    pub compat_hash: u64,
    /// FNV-1a 64-bit structural fingerprint of this boundary snapshot.
    pub boundary_fingerprint: u64,
}

impl PageCheckpoint {
    /// Recompute and store `self.boundary_fingerprint` using deterministic FNV-1a hashing.
    pub fn recompute_fingerprint(&mut self) -> u64 {
        let fp = self.compute_fingerprint();
        self.boundary_fingerprint = fp;
        fp
    }

    /// Compute the deterministic FNV-1a 64-bit structural fingerprint over all boundary fields.
    pub fn compute_fingerprint(&self) -> u64 {
        let mut buf = Vec::with_capacity(192);
        let push_u64 = |b: &mut Vec<u8>, v: u64| b.extend_from_slice(&v.to_le_bytes());
        let push_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        let push_i64 = |b: &mut Vec<u8>, v: i64| b.extend_from_slice(&v.to_le_bytes());

        push_u64(&mut buf, self.page_index as u64);
        push_u64(&mut buf, self.cursor.section_idx as u64);
        push_u64(&mut buf, self.cursor.para_idx as u64);
        push_u64(&mut buf, self.cursor.line_idx as u64);
        push_u64(&mut buf, self.cursor.table_row_offset as u64);

        push_u64(&mut buf, self.column_state.col_index as u64);
        push_i64(&mut buf, self.column_state.cursor_y_q64);
        push_i64(&mut buf, self.column_state.band_top_y_q64);
        push_u64(&mut buf, self.column_state.active_col_def_hash);

        push_u32(&mut buf, self.furniture.page_number);
        push_u64(&mut buf, self.furniture.page_in_section as u64);
        push_u64(&mut buf, self.furniture.active_header_hash);
        push_u64(&mut buf, self.furniture.active_footer_hash);
        push_u64(&mut buf, self.furniture.active_master_page_hash);
        buf.push(self.furniture.hiding_bits);
        push_u64(&mut buf, self.furniture.page_num_pos_hash);

        push_u32(&mut buf, self.counters.auto_nums.page);
        push_u32(&mut buf, self.counters.auto_nums.footnote);
        push_u32(&mut buf, self.counters.auto_nums.endnote);
        push_u32(&mut buf, self.counters.auto_nums.picture);
        push_u32(&mut buf, self.counters.auto_nums.table);
        push_u32(&mut buf, self.counters.auto_nums.equation);
        push_u64(&mut buf, self.counters.endnote_count as u64);
        push_u64(&mut buf, self.counters.numbering_state_hash);

        // Hash `note_counters` and `line_number_state` deterministically via JSON serialization.
        if let Ok(nc_bytes) = serde_json::to_vec(&self.counters.note_counters) {
            push_u64(&mut buf, fnv1a_64(&nc_bytes));
        }
        if let Ok(ln_bytes) = serde_json::to_vec(&self.counters.line_number_state) {
            push_u64(&mut buf, fnv1a_64(&ln_bytes));
        }

        push_u64(&mut buf, self.deferred_floats_hash);
        push_u64(&mut buf, self.carryover_footnote_hash);
        push_u64(&mut buf, self.compat_hash);

        fnv1a_64(&buf)
    }

    /// Returns `true` when this exit checkpoint matches a cached next-page entry checkpoint
    /// identically, proving that all subsequent cached pages can be reused without re-layout.
    #[inline]
    pub fn matches_for_early_termination(&self, cached_next_entry: &Self) -> bool {
        self.boundary_fingerprint == cached_next_entry.boundary_fingerprint
            && self.page_index == cached_next_entry.page_index
            && self.cursor == cached_next_entry.cursor
            && self.column_state == cached_next_entry.column_state
            && self.furniture == cached_next_entry.furniture
            && self.counters == cached_next_entry.counters
            && self.deferred_floats_hash == cached_next_entry.deferred_floats_hash
            && self.carryover_footnote_hash == cached_next_entry.carryover_footnote_hash
            && self.compat_hash == cached_next_entry.compat_hash
    }
}

/// Locate the earliest page index `p_start` that must be re-laid-out when `(dirty_section, dirty_para)`
/// is modified.
///
/// When `step_back_for_keep == true` (e.g., if the edited paragraph or its predecessor carries
/// `keep_with_next` or `widow_orphan`), steps back 1 page inside the same section so keep-chains
/// across the preceding page boundary are re-evaluated soundly.
pub fn find_dirty_start_page(
    entry_checkpoints: &[PageCheckpoint],
    dirty_section: usize,
    dirty_para: usize,
    step_back_for_keep: bool,
) -> usize {
    if entry_checkpoints.is_empty() {
        return 0;
    }

    // Find the last page whose entry cursor is `<= (dirty_section, dirty_para)`.
    let mut start_page = 0usize;
    for (idx, cp) in entry_checkpoints.iter().enumerate() {
        if cp.cursor.is_at_or_before(dirty_section, dirty_para) {
            start_page = idx;
        } else {
            break;
        }
    }

    if step_back_for_keep
        && start_page > 0
        && entry_checkpoints[start_page - 1].cursor.section_idx == dirty_section
    {
        start_page -= 1;
    }

    start_page
}

/// Deterministic fingerprint of a [`Paragraph`] and its optional [`ParagraphExt`].
pub fn fingerprint_paragraph(para: &Paragraph, p_ext: Option<&ParagraphExt>) -> u64 {
    let mut buf = Vec::with_capacity(128);
    buf.extend_from_slice(&para.para_shape_id.to_le_bytes());
    buf.extend_from_slice(&para.style_id.to_le_bytes());
    buf.push(u8::from(para.page_break));
    buf.push(u8::from(para.column_break));
    for run in &para.runs {
        buf.extend_from_slice(&run.char_shape_id.to_le_bytes());
        buf.extend_from_slice(&(run.text.len() as u32).to_le_bytes());
        buf.extend_from_slice(run.text.as_bytes());
        if let Some(ref ctrl) = run.control {
            buf.push(1);
            if let Ok(cbytes) = serde_json::to_vec(ctrl) {
                buf.extend_from_slice(&fnv1a_64(&cbytes).to_le_bytes());
            }
        } else {
            buf.push(0);
        }
    }
    if let Some(ext) = p_ext {
        buf.push(ext.column_break_mask);
        if !ext.track_change_markers.is_empty()
            && let Ok(tbytes) = serde_json::to_vec(&ext.track_change_markers)
        {
            buf.extend_from_slice(&fnv1a_64(&tbytes).to_le_bytes());
        }
        if !ext.rich_controls.is_empty()
            && let Ok(rbytes) = serde_json::to_vec(&ext.rich_controls)
        {
            buf.extend_from_slice(&fnv1a_64(&rbytes).to_le_bytes());
        }
    }
    fnv1a_64(&buf)
}

/// Deterministic fingerprint of available horizontal float lanes `&[(x, width)]`.
pub fn fingerprint_lanes(lanes: &[(f64, f64)]) -> u64 {
    let mut buf = Vec::with_capacity(lanes.len() * 16 + 4);
    buf.extend_from_slice(&(lanes.len() as u32).to_le_bytes());
    for &(x, w) in lanes {
        buf.extend_from_slice(&quantize_px(x).to_le_bytes());
        buf.extend_from_slice(&quantize_px(w).to_le_bytes());
    }
    fnv1a_64(&buf)
}

/// Deterministic fingerprint of a [`ColDef`] configuration.
pub fn fingerprint_col_def(col_def: &ColDef) -> u64 {
    match serde_json::to_vec(col_def) {
        Ok(bytes) => fnv1a_64(&bytes),
        Err(_) => u64::from(col_def.count),
    }
}

/// Zero-allocation composite cache key for [`ParaLayoutCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParaCacheKey {
    pub content_fingerprint: u64,
    pub style_epoch: u64,
    pub lanes_fingerprint: u64,
}

/// Bounded deterministic per-paragraph typeset cache eliminating redundant shaping/line-breaking.
#[derive(Debug, Clone, Default)]
pub struct ParaLayoutCache {
    entries: BTreeMap<ParaCacheKey, TypesetParagraph>,
    order: VecDeque<ParaCacheKey>,
    hits: usize,
    misses: usize,
}

impl ParaLayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&mut self, key: ParaCacheKey) -> Option<&TypesetParagraph> {
        if self.entries.contains_key(&key) {
            self.hits += 1;
            self.entries.get(&key)
        } else {
            self.misses += 1;
            None
        }
    }

    pub fn insert(&mut self, key: ParaCacheKey, value: TypesetParagraph) {
        if let std::collections::btree_map::Entry::Occupied(mut e) = self.entries.entry(key) {
            e.insert(value);
            return;
        }
        while self.entries.len() >= MAX_PARA_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(key);
        self.entries.insert(key, value);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn hits(&self) -> usize {
        self.hits
    }

    pub fn misses(&self) -> usize {
        self.misses
    }
}

/// Telemetry returned by [`crate::renderer::layout_v2::LayoutEngineV2::relayout_incremental`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IncrementalRelayoutStats {
    pub total_pages: usize,
    pub pages_reused_prefix: usize,
    pub pages_relayout: usize,
    pub pages_reused_suffix: usize,
    pub early_terminated: bool,
    pub start_page_idx: usize,
    pub converged_at_page_idx: Option<usize>,
}

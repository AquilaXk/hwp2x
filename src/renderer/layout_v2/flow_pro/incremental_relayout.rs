//! Incremental Dirty-Paragraph Relayout Engine with Versioned Content-Hash Cache
//! & Stable-Boundary Checkpoint Convergence.
//!
//! Maintains:
//! - [`BlockLayoutCache`]: versioned FNV-1a content-hash cache avoiding re-measurement of
//!   unchanged blocks across edits.
//! - [`PageBoundaryCheckpoint`] table: deterministic entry & exit fingerprints for every page.
//! - [`IncrementalRelayoutEngine`]: when paragraph `k` is edited in a 100- or 500-page document,
//!   re-flows **only** from the dirty page (with keep-chain lookback) forward and **halts
//!   immediately** the moment downstream page break boundaries re-synchronize — classifying every
//!   page into `unchanged_pages`, `shifted_pages`, `repainted_pages`, `added_pages`, or
//!   `removed_pages` inside [`FlowIncrementalDiff`].
//!
//! 100% pure Rust, zero `unsafe`, 100% `wasm32`-safe.

use crate::paint::fnv1a_64;
use crate::renderer::layout_v2::checkpoint::quantize_px;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const INC_EPS: f64 = 1e-4;
const DEFAULT_MAX_CACHE_ENTRIES: usize = 8192;

/// Deterministic 64-bit FNV-1a content hash of a single document flow block.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct BlockContentHash(pub u64);

impl BlockContentHash {
    /// Compute a canonical FNV-1a 64-bit hash over block geometry, typography constraints,
    /// footnote reservations, drop-cap span, and caller content salt.
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        section_id: u32,
        line_heights_px: &[f64],
        space_before_px: f64,
        space_after_px: f64,
        keep_with_next: bool,
        keep_lines_together: bool,
        widow_lines: usize,
        orphan_lines: usize,
        page_break_before: bool,
        footnote_heights: &[(u32, f64)],
        dropcap_lines: usize,
        content_salt: u64,
    ) -> Self {
        let mut buf =
            Vec::with_capacity(96 + line_heights_px.len() * 8 + footnote_heights.len() * 12);
        buf.extend_from_slice(&section_id.to_le_bytes());
        buf.extend_from_slice(&(line_heights_px.len() as u32).to_le_bytes());
        for &lh in line_heights_px {
            buf.extend_from_slice(&quantize_px(lh).to_le_bytes());
        }
        buf.extend_from_slice(&quantize_px(space_before_px).to_le_bytes());
        buf.extend_from_slice(&quantize_px(space_after_px).to_le_bytes());
        let flags: u8 = u8::from(keep_with_next)
            | (u8::from(keep_lines_together) << 1)
            | (u8::from(page_break_before) << 2);
        buf.push(flags);
        buf.extend_from_slice(&(widow_lines as u32).to_le_bytes());
        buf.extend_from_slice(&(orphan_lines as u32).to_le_bytes());
        buf.extend_from_slice(&(footnote_heights.len() as u32).to_le_bytes());
        for &(fid, fh) in footnote_heights {
            buf.extend_from_slice(&fid.to_le_bytes());
            buf.extend_from_slice(&quantize_px(fh).to_le_bytes());
        }
        buf.extend_from_slice(&(dropcap_lines as u32).to_le_bytes());
        buf.extend_from_slice(&content_salt.to_le_bytes());
        Self(fnv1a_64(&buf))
    }
}

/// Normalized block descriptor consumed by [`IncrementalRelayoutEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncrementalBlockInput {
    pub block_id: u64,
    pub section_id: u32,
    pub content_hash: BlockContentHash,
    pub line_heights_px: Vec<f64>,
    pub space_before_px: f64,
    pub space_after_px: f64,
    pub keep_with_next: bool,
    pub keep_lines_together: bool,
    pub widow_lines: usize,
    pub orphan_lines: usize,
    pub page_break_before: bool,
    /// `(footnote_id, footnote_body_height_px)` pairs attached to this block.
    pub footnote_heights: Vec<(u32, f64)>,
    pub dropcap_lines: usize,
}

impl IncrementalBlockInput {
    /// Construct a standard paragraph block and automatically compute its [`BlockContentHash`].
    pub fn paragraph(
        block_id: u64,
        section_id: u32,
        line_heights_px: Vec<f64>,
        space_before_px: f64,
        space_after_px: f64,
        content_salt: u64,
    ) -> Self {
        let mut block = Self {
            block_id,
            section_id,
            content_hash: BlockContentHash(0),
            line_heights_px,
            space_before_px,
            space_after_px,
            keep_with_next: false,
            keep_lines_together: false,
            widow_lines: 2,
            orphan_lines: 2,
            page_break_before: false,
            footnote_heights: Vec::new(),
            dropcap_lines: 0,
        };
        block.recompute_hash(content_salt);
        block
    }

    /// Recompute `self.content_hash` deterministically after modifying any field.
    pub fn recompute_hash(&mut self, content_salt: u64) -> BlockContentHash {
        let hash = BlockContentHash::compute(
            self.section_id,
            &self.line_heights_px,
            self.space_before_px,
            self.space_after_px,
            self.keep_with_next,
            self.keep_lines_together,
            self.widow_lines,
            self.orphan_lines,
            self.page_break_before,
            &self.footnote_heights,
            self.dropcap_lines,
            content_salt,
        );
        self.content_hash = hash;
        hash
    }

    /// Returns `true` when this block carries keep or widow/orphan pagination constraints that
    /// may interact across the preceding page boundary.
    #[inline]
    pub fn has_cross_boundary_constraints(&self) -> bool {
        self.keep_with_next
            || self.keep_lines_together
            || self.widow_lines >= 2
            || self.orphan_lines >= 2
    }
}

/// Cached measurement result for one block at a specific quantized layout width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CachedBlockLayout {
    pub block_id: u64,
    pub content_hash: BlockContentHash,
    pub version: u64,
    pub width_q64: i64,
    pub measured_height_px: f64,
    pub line_heights_px: Vec<f64>,
    pub space_before_px: f64,
    pub space_after_px: f64,
    pub total_footnote_height_px: f64,
    pub footnote_count: u32,
    pub dropcap_lines: usize,
    pub hit_count: u64,
}

/// Versioned content-hash block layout cache with bounded deterministic FIFO eviction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockLayoutCache {
    version: u64,
    max_entries: usize,
    entries: BTreeMap<(u64, i64), CachedBlockLayout>,
    eviction_order: VecDeque<(u64, i64)>,
    total_hits: u64,
    total_misses: u64,
    total_invalidations: u64,
    total_evictions: u64,
}

impl Default for BlockLayoutCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_MAX_CACHE_ENTRIES)
    }
}

impl BlockLayoutCache {
    /// Construct a cache bounded to `max_entries` cached blocks.
    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            version: 1,
            max_entries: max_entries.max(16),
            entries: BTreeMap::new(),
            eviction_order: VecDeque::new(),
            total_hits: 0,
            total_misses: 0,
            total_invalidations: 0,
            total_evictions: 0,
        }
    }

    /// Current monotonic cache version.
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Increment monotonic version counter (called on each edit batch).
    #[inline]
    pub fn bump_version(&mut self) -> u64 {
        self.version = self.version.saturating_add(1);
        self.version
    }

    /// Number of currently resident cache entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the cache holds no entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Lifetime cache hit ratio in `[0.0, 1.0]`.
    pub fn hit_rate(&self) -> f64 {
        let total = self.total_hits + self.total_misses;
        if total == 0 {
            0.0
        } else {
            (self.total_hits as f64) / (total as f64)
        }
    }

    #[inline]
    pub fn total_hits(&self) -> u64 {
        self.total_hits
    }

    #[inline]
    pub fn total_misses(&self) -> u64 {
        self.total_misses
    }

    #[inline]
    pub fn total_invalidations(&self) -> u64 {
        self.total_invalidations
    }

    #[inline]
    pub fn total_evictions(&self) -> u64 {
        self.total_evictions
    }

    /// Look up a cached measurement by `(block_id, width_px)` verifying exact `content_hash`.
    /// On miss or hash mismatch, measures the block, inserts into the cache, and returns
    /// `(layout, false)`. On hit, returns `(layout, true)`.
    pub fn get_or_measure(
        &mut self,
        block: &IncrementalBlockInput,
        width_px: f64,
    ) -> (CachedBlockLayout, bool) {
        let width_q64 = quantize_px(width_px);
        let key = (block.block_id, width_q64);

        if let Some(entry) = self.entries.get_mut(&key)
            && entry.content_hash == block.content_hash
        {
            entry.hit_count = entry.hit_count.saturating_add(1);
            self.total_hits = self.total_hits.saturating_add(1);
            return (entry.clone(), true);
        }

        // Measure fresh block metrics.
        let lines: Vec<f64> = if block.line_heights_px.is_empty() {
            vec![0.0]
        } else {
            block.line_heights_px.iter().map(|h| h.max(0.0)).collect()
        };
        let sb = block.space_before_px.max(0.0);
        let sa = block.space_after_px.max(0.0);
        let lines_sum: f64 = lines.iter().sum();
        let fn_sum: f64 = block.footnote_heights.iter().map(|(_, h)| h.max(0.0)).sum();
        let measured = CachedBlockLayout {
            block_id: block.block_id,
            content_hash: block.content_hash,
            version: self.version,
            width_q64,
            measured_height_px: sb + lines_sum + sa,
            line_heights_px: lines,
            space_before_px: sb,
            space_after_px: sa,
            total_footnote_height_px: fn_sum,
            footnote_count: block.footnote_heights.len() as u32,
            dropcap_lines: block.dropcap_lines,
            hit_count: 0,
        };

        let existed = self.entries.insert(key, measured.clone()).is_some();
        if !existed {
            self.eviction_order.push_back(key);
            while self.entries.len() > self.max_entries {
                if let Some(oldest_key) = self.eviction_order.pop_front() {
                    if self.entries.remove(&oldest_key).is_some() {
                        self.total_evictions = self.total_evictions.saturating_add(1);
                    }
                } else {
                    break;
                }
            }
        }
        self.total_misses = self.total_misses.saturating_add(1);
        (measured, false)
    }

    /// Invalidate all width variants cached for `block_id`.
    pub fn invalidate_block(&mut self, block_id: u64) -> usize {
        let keys_to_remove: Vec<(u64, i64)> = self
            .entries
            .keys()
            .copied()
            .filter(|&(bid, _)| bid == block_id)
            .collect();
        let count = keys_to_remove.len();
        for k in keys_to_remove {
            self.entries.remove(&k);
        }
        self.total_invalidations = self.total_invalidations.saturating_add(count as u64);
        count
    }

    /// Clear all cached measurements (e.g. after global page-size or stylesheet mutation).
    pub fn invalidate_all(&mut self) {
        self.total_invalidations = self
            .total_invalidations
            .saturating_add(self.entries.len() as u64);
        self.entries.clear();
        self.eviction_order.clear();
    }
}

/// Deterministic page-boundary state snapshot stored per page in the checkpoint table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageBoundaryCheckpoint {
    pub page_index: usize,
    pub version: u64,
    /// Document block index at the top of this page.
    pub start_block_idx: usize,
    /// 0-based line index inside `start_block_idx` where this page begins.
    pub start_line_idx: usize,
    /// Stable `block_id` of `start_block_idx` (`None` if page is empty).
    pub start_block_id: Option<u64>,
    /// Document block index of the first atom on the *next* page (`blocks.len()` at doc end).
    pub end_block_idx: usize,
    /// 0-based line index inside `end_block_idx` where the *next* page begins.
    pub end_line_idx: usize,
    /// Stable `block_id` of `end_block_idx` (`None` at end of document).
    pub end_next_block_id: Option<u64>,
    pub section_id: u32,
    pub exit_section_id: u32,
    pub running_footnote_entry: u32,
    pub running_footnote_exit: u32,
    pub running_page_number: u32,
    pub carryover_footnote_hash: u64,
    /// FNV-1a fingerprint over exact entry state (including page number & footnote counter).
    pub entry_fingerprint: u64,
    /// FNV-1a fingerprint over exact exit state.
    pub exit_fingerprint: u64,
    /// FNV-1a fingerprint over placed block slices & Y coordinates on this page.
    pub content_fingerprint: u64,
}

impl PageBoundaryCheckpoint {
    /// Recompute `entry_fingerprint` and `exit_fingerprint` deterministically.
    pub fn recompute_fingerprints(&mut self) {
        self.entry_fingerprint = compute_boundary_fp(
            self.start_block_idx,
            self.start_line_idx,
            self.start_block_id,
            self.section_id,
            self.running_footnote_entry,
            self.carryover_footnote_hash,
        );
        self.exit_fingerprint = compute_boundary_fp(
            self.end_block_idx,
            self.end_line_idx,
            self.end_next_block_id,
            self.exit_section_id,
            self.running_footnote_exit,
            self.carryover_footnote_hash,
        );
    }

    /// Returns `true` when this page's exit state synchronizes identically with `next_cached`'s
    /// entry state (accounting for upstream `index_shift` from insertions/deletions).
    pub fn exit_matches_cached_entry(
        &self,
        next_cached: &Self,
        index_shift: isize,
        require_same_page_index: bool,
    ) -> bool {
        if require_same_page_index && self.page_index + 1 != next_cached.page_index {
            return false;
        }
        let expected_new_idx = next_cached.start_block_idx as isize + index_shift;
        if expected_new_idx < 0 || self.end_block_idx as isize != expected_new_idx {
            return false;
        }
        self.end_line_idx == next_cached.start_line_idx
            && self.end_next_block_id == next_cached.start_block_id
            && self.exit_section_id == next_cached.section_id
            && self.running_footnote_exit == next_cached.running_footnote_entry
            && self.carryover_footnote_hash == next_cached.carryover_footnote_hash
    }
}

/// High-level edit operation submitted to [`IncrementalRelayoutEngine::relayout_after_edits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DocumentEditOp {
    /// Paragraph/block at `block_idx` was modified in place.
    ModifyBlock { block_idx: usize },
    /// A new block was inserted at `at_idx`.
    InsertBlock { at_idx: usize },
    /// Existing block at `at_idx` was deleted.
    RemoveBlock { at_idx: usize },
    /// Contiguous range `[start_idx, end_idx]` (inclusive) was modified.
    ModifyRange { start_idx: usize, end_idx: usize },
    /// Global layout/style mutation invalidating all cached blocks and pages.
    StyleChangeAll,
}

/// Why a page required full repainting during incremental relayout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RepaintReason {
    InitialLayout,
    DirtyBlockEdited,
    CascadeFromPreviousPage,
    KeepChainLookback,
    FootnoteCountChanged,
    GlobalInvalidation,
}

/// Classification of a page in [`FlowIncrementalDiff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PageDiffStatus {
    /// Page content, geometry, and page number are 100% identical to the prior layout.
    Unchanged,
    /// Page content and internal line breaks are identical, only its page index shifted by
    /// `page_delta = new_page_index - old_page_index`.
    Shifted {
        old_page_index: usize,
        new_page_index: usize,
        page_delta: isize,
    },
    /// Page was re-flowed and its content or break boundaries changed.
    Repainted { reason: RepaintReason },
    /// Newly appended page beyond the previous document page count.
    Added,
    /// Trailing page removed because the document shrank.
    Removed { old_page_index: usize },
}

/// Complete incremental relayout diff emitted by [`IncrementalRelayoutEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FlowIncrementalDiff {
    pub document_version: u64,
    pub dirty_block_indices: Vec<usize>,
    pub relayout_start_page: usize,
    pub relayout_end_page: usize,
    pub converged_early: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convergence_page_index: Option<usize>,
    /// Pages reused verbatim with zero work and unchanged page index.
    pub unchanged_pages: Vec<usize>,
    /// `(old_page_index, new_page_index)` pairs reused with shifted page indices.
    pub shifted_pages: Vec<(usize, usize)>,
    /// Pages re-laid-out and marked for repaint.
    pub repainted_pages: Vec<usize>,
    /// Newly created pages.
    pub added_pages: Vec<usize>,
    /// Removed old page indices.
    pub removed_pages: Vec<usize>,
    /// Complete per-page status ledger (new pages in ascending order, followed by removed).
    pub page_statuses: Vec<(usize, PageDiffStatus)>,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub blocks_remeasured: usize,
    pub pages_recomputed: usize,
    pub total_pages_before: usize,
    pub total_pages_after: usize,
}

impl FlowIncrementalDiff {
    /// Fraction of total output pages avoided via early-convergence reuse (`[0.0, 1.0]`).
    pub fn early_stop_savings_ratio(&self) -> f64 {
        if self.total_pages_after == 0 {
            return 1.0;
        }
        let reused = self.unchanged_pages.len() + self.shifted_pages.len();
        (reused as f64 / self.total_pages_after as f64).clamp(0.0, 1.0)
    }

    /// Returns `true` when zero pages were repainted, shifted, added, or removed.
    #[inline]
    pub fn is_noop(&self) -> bool {
        self.repainted_pages.is_empty()
            && self.shifted_pages.is_empty()
            && self.added_pages.is_empty()
            && self.removed_pages.is_empty()
    }

    /// Total count of pages that changed (repainted + shifted + added + removed).
    #[inline]
    pub fn total_affected_pages(&self) -> usize {
        self.repainted_pages.len()
            + self.shifted_pages.len()
            + self.added_pages.len()
            + self.removed_pages.len()
    }
}

/// One placed block slice on an incremental layout page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncrementalBlockSlice {
    pub block_idx: usize,
    pub block_id: u64,
    pub line_start: usize,
    pub line_end: usize,
    pub y_top_px: f64,
    pub height_px: f64,
    pub content_hash: BlockContentHash,
    pub footnote_height_px: f64,
}

/// Complete cached page record retained by [`IncrementalRelayoutEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncrementalPageRecord {
    pub page_index: usize,
    pub checkpoint: PageBoundaryCheckpoint,
    pub block_slices: Vec<IncrementalBlockSlice>,
    pub used_height_px: f64,
    pub footnote_height_px: f64,
}

impl IncrementalPageRecord {
    /// Clone this page record shifted to a new page index and block-index offset without
    /// re-measuring or re-laying out any of its blocks.
    pub fn clone_shifted(&self, new_page_index: usize, index_shift: isize, version: u64) -> Self {
        let mut cloned = self.clone();
        cloned.page_index = new_page_index;
        cloned.checkpoint.page_index = new_page_index;
        cloned.checkpoint.running_page_number = (new_page_index + 1) as u32;
        cloned.checkpoint.version = version;
        cloned.checkpoint.start_block_idx =
            (cloned.checkpoint.start_block_idx as isize + index_shift).max(0) as usize;
        cloned.checkpoint.end_block_idx =
            (cloned.checkpoint.end_block_idx as isize + index_shift).max(0) as usize;
        for slice in &mut cloned.block_slices {
            slice.block_idx = (slice.block_idx as isize + index_shift).max(0) as usize;
        }
        cloned.checkpoint.recompute_fingerprints();
        cloned
    }
}

/// Configuration for [`IncrementalRelayoutEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct IncrementalRelayoutConfig {
    pub page_height_px: f64,
    pub content_width_px: f64,
    pub footnote_separator_px: f64,
    /// Number of pages to step back within the same section when keep/widow constraints touch
    /// a dirty boundary (default `1`).
    pub lookback_pages_for_keep: usize,
    /// Maximum cached block layout entries.
    pub max_cache_entries: usize,
    /// When `true`, detect downstream page-index shifts (e.g., `+1` or `-1` page) and emit
    /// `shifted_pages` instead of repainting the entire tail of the document.
    pub enable_shift_detection: bool,
    pub collapse_space_before_at_top: bool,
}

impl Default for IncrementalRelayoutConfig {
    fn default() -> Self {
        Self {
            page_height_px: 960.0,
            content_width_px: 642.5,
            footnote_separator_px: 16.0,
            lookback_pages_for_keep: 1,
            max_cache_entries: DEFAULT_MAX_CACHE_ENTRIES,
            enable_shift_detection: true,
            collapse_space_before_at_top: true,
        }
    }
}

/// Stateful incremental dirty-paragraph relayout engine with O(1)-page stable-boundary convergence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncrementalRelayoutEngine {
    pub config: IncrementalRelayoutConfig,
    pub block_cache: BlockLayoutCache,
    checkpoints: Vec<PageBoundaryCheckpoint>,
    pages: Vec<IncrementalPageRecord>,
    last_block_ids: Vec<u64>,
    last_block_hashes: Vec<BlockContentHash>,
    version: u64,
}

impl Default for IncrementalRelayoutEngine {
    fn default() -> Self {
        Self::new(IncrementalRelayoutConfig::default())
    }
}

impl IncrementalRelayoutEngine {
    /// Create a fresh incremental relayout engine.
    pub fn new(config: IncrementalRelayoutConfig) -> Self {
        Self {
            block_cache: BlockLayoutCache::with_capacity(config.max_cache_entries),
            config,
            checkpoints: Vec::new(),
            pages: Vec::new(),
            last_block_ids: Vec::new(),
            last_block_hashes: Vec::new(),
            version: 0,
        }
    }

    /// Current document layout version.
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Read-only view of the current page records.
    #[inline]
    pub fn pages(&self) -> &[IncrementalPageRecord] {
        &self.pages
    }

    /// Read-only view of the current page-boundary checkpoint table.
    #[inline]
    pub fn checkpoints(&self) -> &[PageBoundaryCheckpoint] {
        &self.checkpoints
    }

    /// Perform a full cold layout of `blocks`, populating `block_cache` and `checkpoints`.
    pub fn layout_full(&mut self, blocks: &[IncrementalBlockInput]) -> FlowIncrementalDiff {
        self.version = self.version.saturating_add(1);
        self.block_cache.bump_version();
        let total_before = self.pages.len();

        let mut new_pages = Vec::new();
        let mut cursor_b = 0usize;
        let mut cursor_l = 0usize;
        let mut running_fn = 0u32;
        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;

        while cursor_b < blocks.len() {
            let page_idx = new_pages.len();
            let (record, next_b, next_l, next_fn, hits, misses) =
                self.layout_single_page(blocks, page_idx, cursor_b, cursor_l, running_fn);
            cache_hits += hits;
            cache_misses += misses;
            new_pages.push(record);
            if next_b == cursor_b && next_l == cursor_l {
                // Absolute safety guard for forward progress.
                cursor_b += 1;
                cursor_l = 0;
            } else {
                cursor_b = next_b;
                cursor_l = next_l;
            }
            running_fn = next_fn;
        }

        let total_after = new_pages.len();
        let repainted: Vec<usize> = (0..total_after).collect();
        let statuses: Vec<(usize, PageDiffStatus)> = (0..total_after)
            .map(|p| {
                (
                    p,
                    PageDiffStatus::Repainted {
                        reason: RepaintReason::InitialLayout,
                    },
                )
            })
            .collect();

        self.checkpoints = new_pages.iter().map(|p| p.checkpoint.clone()).collect();
        self.pages = new_pages;
        self.last_block_ids = blocks.iter().map(|b| b.block_id).collect();
        self.last_block_hashes = blocks.iter().map(|b| b.content_hash).collect();

        FlowIncrementalDiff {
            document_version: self.version,
            dirty_block_indices: (0..blocks.len()).collect(),
            relayout_start_page: 0,
            relayout_end_page: total_after,
            converged_early: false,
            convergence_page_index: None,
            unchanged_pages: Vec::new(),
            shifted_pages: Vec::new(),
            repainted_pages: repainted,
            added_pages: Vec::new(),
            removed_pages: Vec::new(),
            page_statuses: statuses,
            cache_hits,
            cache_misses,
            blocks_remeasured: cache_misses,
            pages_recomputed: total_after,
            total_pages_before: total_before,
            total_pages_after: total_after,
        }
    }

    /// Incrementally re-flow `blocks` after `edits`, reusing untouched prefix pages and halting
    /// immediately upon downstream page-boundary convergence (exact or shifted).
    pub fn relayout_after_edits(
        &mut self,
        blocks: &[IncrementalBlockInput],
        edits: &[DocumentEditOp],
    ) -> FlowIncrementalDiff {
        if self.pages.is_empty() || self.checkpoints.is_empty() {
            return self.layout_full(blocks);
        }

        let global_invalidation = edits
            .iter()
            .any(|e| matches!(e, DocumentEditOp::StyleChangeAll));
        if global_invalidation {
            self.block_cache.invalidate_all();
            let mut diff = self.layout_full(blocks);
            for (_, st) in &mut diff.page_statuses {
                *st = PageDiffStatus::Repainted {
                    reason: RepaintReason::GlobalInvalidation,
                };
            }
            return diff;
        }

        let old_pages_len = self.pages.len();
        let old_blocks_len = self.last_block_ids.len();
        let index_shift = blocks.len() as isize - old_blocks_len as isize;

        // 1. Detect all dirty block indices via explicit edits + prefix/suffix hash alignment.
        let mut dirty_set: BTreeSet<usize> = BTreeSet::new();
        for edit in edits {
            match *edit {
                DocumentEditOp::ModifyBlock { block_idx } => {
                    if block_idx < blocks.len() {
                        dirty_set.insert(block_idx);
                    }
                }
                DocumentEditOp::InsertBlock { at_idx } => {
                    dirty_set.insert(at_idx.min(blocks.len().saturating_sub(1)));
                }
                DocumentEditOp::RemoveBlock { at_idx } => {
                    if !blocks.is_empty() {
                        dirty_set.insert(at_idx.min(blocks.len() - 1));
                    }
                }
                DocumentEditOp::ModifyRange { start_idx, end_idx } => {
                    let lo = start_idx.min(blocks.len().saturating_sub(1));
                    let hi = end_idx.min(blocks.len().saturating_sub(1));
                    for idx in lo..=hi {
                        dirty_set.insert(idx);
                    }
                }
                DocumentEditOp::StyleChangeAll => {}
            }
        }

        // Prefix/suffix alignment catches any unlisted changes automatically.
        let min_len = blocks.len().min(old_blocks_len);
        let mut prefix_match = 0usize;
        while prefix_match < min_len
            && blocks[prefix_match].block_id == self.last_block_ids[prefix_match]
            && blocks[prefix_match].content_hash == self.last_block_hashes[prefix_match]
        {
            prefix_match += 1;
        }

        let mut suffix_match = 0usize;
        while suffix_match < (min_len - prefix_match) {
            let new_i = blocks.len() - 1 - suffix_match;
            let old_i = old_blocks_len - 1 - suffix_match;
            if blocks[new_i].block_id == self.last_block_ids[old_i]
                && blocks[new_i].content_hash == self.last_block_hashes[old_i]
            {
                suffix_match += 1;
            } else {
                break;
            }
        }

        let dirty_new_end = blocks.len().saturating_sub(suffix_match);
        for idx in prefix_match..dirty_new_end {
            dirty_set.insert(idx);
        }
        if index_shift != 0 && !blocks.is_empty() {
            dirty_set.insert(prefix_match.min(blocks.len() - 1));
        }

        // Fast no-op exit when nothing changed at all.
        if dirty_set.is_empty() && index_shift == 0 {
            let unchanged: Vec<usize> = (0..old_pages_len).collect();
            let statuses = (0..old_pages_len)
                .map(|p| (p, PageDiffStatus::Unchanged))
                .collect();
            return FlowIncrementalDiff {
                document_version: self.version,
                dirty_block_indices: Vec::new(),
                relayout_start_page: old_pages_len,
                relayout_end_page: old_pages_len,
                converged_early: true,
                convergence_page_index: Some(0),
                unchanged_pages: unchanged,
                shifted_pages: Vec::new(),
                repainted_pages: Vec::new(),
                added_pages: Vec::new(),
                removed_pages: Vec::new(),
                page_statuses: statuses,
                cache_hits: 0,
                cache_misses: 0,
                blocks_remeasured: 0,
                pages_recomputed: 0,
                total_pages_before: old_pages_len,
                total_pages_after: old_pages_len,
            };
        }

        self.version = self.version.saturating_add(1);
        self.block_cache.bump_version();

        // Invalidate cache entries exclusively for dirty blocks.
        for &idx in &dirty_set {
            if let Some(b) = blocks.get(idx) {
                self.block_cache.invalidate_block(b.block_id);
            }
        }

        if blocks.is_empty() {
            let removed: Vec<usize> = (0..old_pages_len).collect();
            let statuses = removed
                .iter()
                .map(|&p| (p, PageDiffStatus::Removed { old_page_index: p }))
                .collect();
            self.pages.clear();
            self.checkpoints.clear();
            self.last_block_ids.clear();
            self.last_block_hashes.clear();
            return FlowIncrementalDiff {
                document_version: self.version,
                dirty_block_indices: Vec::new(),
                relayout_start_page: 0,
                relayout_end_page: 0,
                converged_early: false,
                convergence_page_index: None,
                unchanged_pages: Vec::new(),
                shifted_pages: Vec::new(),
                repainted_pages: Vec::new(),
                added_pages: Vec::new(),
                removed_pages: removed,
                page_statuses: statuses,
                cache_hits: 0,
                cache_misses: 0,
                blocks_remeasured: 0,
                pages_recomputed: 0,
                total_pages_before: old_pages_len,
                total_pages_after: 0,
            };
        }

        let first_dirty = *dirty_set.iter().next().unwrap_or(&0);
        let max_dirty = *dirty_set.iter().next_back().unwrap_or(&first_dirty);

        // 2. Locate earliest dirty start page via binary search on old checkpoints.
        let base_start_page = find_dirty_page_index(&self.checkpoints, first_dirty);
        let needs_lookback = should_step_back_for_constraints(
            blocks,
            first_dirty,
            &self.checkpoints,
            base_start_page,
        );
        let relayout_start_page = if needs_lookback && base_start_page > 0 {
            let step = self.config.lookback_pages_for_keep.min(base_start_page);
            let candidate = base_start_page - step;
            if self.checkpoints[candidate].section_id
                == self.checkpoints[base_start_page].section_id
            {
                candidate
            } else {
                base_start_page
            }
        } else {
            base_start_page
        };

        // 3. Build O(1) lookup index of old downstream page entry checkpoints for convergence.
        // Key: (start_block_id, start_line_idx, section_id) -> old_page_index.
        let mut old_entry_lookup: BTreeMap<(u64, usize, u32), usize> = BTreeMap::new();
        for cp in self.checkpoints.iter().skip(relayout_start_page) {
            if let Some(bid) = cp.start_block_id {
                old_entry_lookup
                    .entry((bid, cp.start_line_idx, cp.section_id))
                    .or_insert(cp.page_index);
            }
        }

        // 4. Copy untouched prefix pages `0..relayout_start_page` verbatim.
        let mut new_pages: Vec<IncrementalPageRecord> = Vec::with_capacity(old_pages_len + 4);
        let mut unchanged_pages: Vec<usize> = Vec::new();
        let mut shifted_pages: Vec<(usize, usize)> = Vec::new();
        let mut repainted_pages: Vec<usize> = Vec::new();
        let mut added_pages: Vec<usize> = Vec::new();
        let mut removed_pages: Vec<usize> = Vec::new();
        let mut page_statuses: Vec<(usize, PageDiffStatus)> = Vec::new();

        for (p, page) in self.pages.iter().enumerate().take(relayout_start_page) {
            new_pages.push(page.clone());
            unchanged_pages.push(p);
            page_statuses.push((p, PageDiffStatus::Unchanged));
        }

        // 5. Re-flow from `relayout_start_page` forward until end-of-doc or boundary convergence!
        let start_cp = &self.checkpoints[relayout_start_page];
        let mut cursor_b = start_cp.start_block_idx.min(blocks.len());
        let mut cursor_l = if start_cp.start_block_id == blocks.get(cursor_b).map(|b| b.block_id) {
            start_cp.start_line_idx
        } else {
            0
        };
        let mut running_fn = start_cp.running_footnote_entry;

        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;
        let mut pages_recomputed = 0usize;
        let mut converged_early = false;
        let mut convergence_page_index: Option<usize> = None;
        let mut converged_old_q: Option<usize> = None;
        let mut relayout_end_page = relayout_start_page;

        while cursor_b < blocks.len() {
            let page_idx = new_pages.len();
            let (record, next_b, next_l, next_fn, hits, misses) =
                self.layout_single_page(blocks, page_idx, cursor_b, cursor_l, running_fn);
            cache_hits += hits;
            cache_misses += misses;
            pages_recomputed += 1;

            // Classify this newly laid-out page against the prior page at `page_idx`.
            let status = if let Some(old_page) = self.pages.get(page_idx) {
                if old_page.checkpoint.content_fingerprint == record.checkpoint.content_fingerprint
                    && old_page.checkpoint.entry_fingerprint == record.checkpoint.entry_fingerprint
                    && old_page.checkpoint.exit_fingerprint == record.checkpoint.exit_fingerprint
                {
                    unchanged_pages.push(page_idx);
                    PageDiffStatus::Unchanged
                } else {
                    let reason = if page_idx < base_start_page {
                        RepaintReason::KeepChainLookback
                    } else if record
                        .block_slices
                        .iter()
                        .any(|s| dirty_set.contains(&s.block_idx))
                    {
                        RepaintReason::DirtyBlockEdited
                    } else if old_page.checkpoint.running_footnote_entry
                        != record.checkpoint.running_footnote_entry
                    {
                        RepaintReason::FootnoteCountChanged
                    } else {
                        RepaintReason::CascadeFromPreviousPage
                    };
                    repainted_pages.push(page_idx);
                    PageDiffStatus::Repainted { reason }
                }
            } else {
                added_pages.push(page_idx);
                PageDiffStatus::Added
            };

            let exit_cp = record.checkpoint.clone();
            new_pages.push(record);
            page_statuses.push((page_idx, status));
            relayout_end_page = page_idx + 1;

            // Advance cursor safely.
            if next_b == cursor_b && next_l == cursor_l {
                cursor_b += 1;
                cursor_l = 0;
            } else {
                cursor_b = next_b;
                cursor_l = next_l;
            }
            running_fn = next_fn;

            // Attempt stable-boundary convergence once we have passed every dirty block!
            if cursor_b > max_dirty && cursor_b < blocks.len() {
                let next_block = &blocks[cursor_b];
                if let Some(&old_q) =
                    old_entry_lookup.get(&(next_block.block_id, cursor_l, next_block.section_id))
                {
                    let old_cp = &self.checkpoints[old_q];
                    let exact_same_page =
                        exit_cp.exit_matches_cached_entry(old_cp, index_shift, true);
                    let shifted_match = !exact_same_page
                        && self.config.enable_shift_detection
                        && exit_cp.exit_matches_cached_entry(old_cp, index_shift, false);

                    if exact_same_page {
                        converged_early = true;
                        convergence_page_index = Some(old_q);
                        converged_old_q = Some(old_q);
                        for old_p in old_q..old_pages_len {
                            let reused = if index_shift == 0 {
                                self.pages[old_p].clone()
                            } else {
                                self.pages[old_p].clone_shifted(old_p, index_shift, self.version)
                            };
                            new_pages.push(reused);
                            unchanged_pages.push(old_p);
                            page_statuses.push((old_p, PageDiffStatus::Unchanged));
                        }
                        break;
                    } else if shifted_match {
                        converged_early = true;
                        let first_shifted_new = new_pages.len();
                        convergence_page_index = Some(first_shifted_new);
                        converged_old_q = Some(old_q);
                        for old_p in old_q..old_pages_len {
                            let new_p = first_shifted_new + (old_p - old_q);
                            let page_delta = new_p as isize - old_p as isize;
                            let shifted_rec =
                                self.pages[old_p].clone_shifted(new_p, index_shift, self.version);
                            new_pages.push(shifted_rec);
                            shifted_pages.push((old_p, new_p));
                            page_statuses.push((
                                new_p,
                                PageDiffStatus::Shifted {
                                    old_page_index: old_p,
                                    new_page_index: new_p,
                                    page_delta,
                                },
                            ));
                        }
                        break;
                    }
                }
            }
        }

        // Record removed pages if document shrank.
        let total_after = new_pages.len();
        if let Some(old_q) = converged_old_q {
            if old_q > relayout_end_page {
                for dropped_p in relayout_end_page..old_q {
                    removed_pages.push(dropped_p);
                    page_statuses.push((
                        dropped_p,
                        PageDiffStatus::Removed {
                            old_page_index: dropped_p,
                        },
                    ));
                }
            }
        } else if total_after < old_pages_len {
            for old_p in total_after..old_pages_len {
                removed_pages.push(old_p);
                page_statuses.push((
                    old_p,
                    PageDiffStatus::Removed {
                        old_page_index: old_p,
                    },
                ));
            }
        }

        self.checkpoints = new_pages.iter().map(|p| p.checkpoint.clone()).collect();
        self.pages = new_pages;
        self.last_block_ids = blocks.iter().map(|b| b.block_id).collect();
        self.last_block_hashes = blocks.iter().map(|b| b.content_hash).collect();

        FlowIncrementalDiff {
            document_version: self.version,
            dirty_block_indices: dirty_set.into_iter().collect(),
            relayout_start_page,
            relayout_end_page,
            converged_early,
            convergence_page_index,
            unchanged_pages,
            shifted_pages,
            repainted_pages,
            added_pages,
            removed_pages,
            page_statuses,
            cache_hits,
            cache_misses,
            blocks_remeasured: cache_misses,
            pages_recomputed,
            total_pages_before: old_pages_len,
            total_pages_after: total_after,
        }
    }

    /// Lay out a single page starting at `(start_block_idx, start_line_idx)` using
    /// `self.block_cache`, honoring `page_break_before`, `keep_with_next`, `keep_lines_together`,
    /// `widow_lines` / `orphan_lines`, and exact footnote height reservation.
    fn layout_single_page(
        &mut self,
        blocks: &[IncrementalBlockInput],
        page_index: usize,
        start_block_idx: usize,
        start_line_idx: usize,
        running_fn_entry: u32,
    ) -> (IncrementalPageRecord, usize, usize, u32, usize, usize) {
        let page_h = self.config.page_height_px.max(1.0);
        let width_px = self.config.content_width_px.max(1.0);
        let collapse_sb = self.config.collapse_space_before_at_top;
        let fn_sep = self.config.footnote_separator_px.max(0.0);

        let mut slices: Vec<IncrementalBlockSlice> = Vec::new();
        let mut cursor_y = 0.0f64;
        let mut fn_height = 0.0f64;
        let mut fn_count = running_fn_entry;
        let mut b_idx = start_block_idx;
        let mut l_idx = start_line_idx;
        let mut hits = 0usize;
        let mut misses = 0usize;

        let start_section = blocks.get(start_block_idx).map_or(0, |b| b.section_id);
        let start_block_id = blocks.get(start_block_idx).map(|b| b.block_id);

        while b_idx < blocks.len() {
            let block = &blocks[b_idx];
            let at_page_top = slices.is_empty();

            // Hard page break before block (unless already at top of this page).
            if !at_page_top && l_idx == 0 && block.page_break_before {
                break;
            }
            // Section change starts a fresh page boundary in incremental checkpointing.
            if !at_page_top && l_idx == 0 && block.section_id != start_section {
                break;
            }

            let (cached, is_hit) = self.block_cache.get_or_measure(block, width_px);
            if is_hit {
                hits += 1;
            } else {
                misses += 1;
            }

            let total_lines = cached.line_heights_px.len().max(1);
            let cur_line = l_idx.min(total_lines - 1);
            let sb = if cur_line == 0 && !(at_page_top && collapse_sb) {
                cached.space_before_px
            } else {
                0.0
            };

            let block_fn_h = if cur_line == 0 {
                cached.total_footnote_height_px
            } else {
                0.0
            };
            let prospective_fn_total = fn_height + block_fn_h;
            let prospective_sep = if prospective_fn_total > INC_EPS {
                fn_sep
            } else {
                0.0
            };
            let avail_for_body =
                (page_h - prospective_fn_total - prospective_sep - cursor_y).max(0.0);

            // Compute full remaining height of this block from `cur_line..total_lines`.
            let rem_lines_h: f64 = cached.line_heights_px[cur_line..].iter().sum();
            let rem_full_h = sb + rem_lines_h + cached.space_after_px;

            // Check multi-block `keep_with_next` chain minimum height when at start of block.
            if !at_page_top && cur_line == 0 && block.keep_with_next && b_idx + 1 < blocks.len() {
                let chain_tail_min = estimate_keep_chain_min_height(blocks, b_idx + 1, 16);
                if rem_full_h + chain_tail_min > avail_for_body + INC_EPS {
                    break;
                }
            }

            if rem_full_h <= avail_for_body + INC_EPS {
                // Entire remaining block fits!
                slices.push(IncrementalBlockSlice {
                    block_idx: b_idx,
                    block_id: block.block_id,
                    line_start: cur_line,
                    line_end: total_lines,
                    y_top_px: cursor_y,
                    height_px: rem_full_h,
                    content_hash: block.content_hash,
                    footnote_height_px: block_fn_h,
                });
                cursor_y += rem_full_h;
                fn_height = prospective_fn_total;
                if cur_line == 0 {
                    fn_count = fn_count.saturating_add(cached.footnote_count);
                }
                b_idx += 1;
                l_idx = 0;
                continue;
            }

            // Block does not fit completely: check `keep_lines_together`.
            if block.keep_lines_together && !at_page_top {
                break;
            }

            // Determine how many lines `[cur_line .. cur_line + fit_k)` fit.
            let mut acc = sb;
            let mut fit_k = 0usize;
            for (offset, &lh) in cached.line_heights_px[cur_line..].iter().enumerate() {
                let trailing_sa = if cur_line + offset + 1 == total_lines {
                    cached.space_after_px
                } else {
                    0.0
                };
                if acc + lh + trailing_sa <= avail_for_body + INC_EPS {
                    acc += lh;
                    fit_k += 1;
                } else {
                    break;
                }
            }

            let rem_count = total_lines - cur_line;
            // Apply orphan & widow control guards.
            if fit_k > 0 && fit_k < rem_count {
                let orphan_min = block.orphan_lines;
                let widow_min = block.widow_lines;

                // Orphan check (when starting from line 0; at top of blank page keep progress).
                if cur_line == 0 && orphan_min > 0 && fit_k < orphan_min && !at_page_top {
                    break;
                }

                // Widow check: if leaving `< widow_min` lines for next page, pull cut back.
                let left_for_next = rem_count - fit_k;
                if widow_min > 0 && left_for_next < widow_min {
                    let needed_pull = widow_min - left_for_next;
                    if fit_k > needed_pull && (cur_line > 0 || fit_k - needed_pull >= orphan_min) {
                        fit_k -= needed_pull;
                    } else if !at_page_top {
                        break;
                    }
                }
            }

            if fit_k == 0 {
                if !at_page_top {
                    break;
                }
                // Guaranteed forward progress at top of a blank page: place at least 1 line.
                fit_k = 1;
            }

            let slice_end = (cur_line + fit_k).min(total_lines);
            let slice_lines_h: f64 = cached.line_heights_px[cur_line..slice_end].iter().sum();
            let slice_sa = if slice_end == total_lines {
                cached.space_after_px
            } else {
                0.0
            };
            let slice_h = sb + slice_lines_h + slice_sa;

            slices.push(IncrementalBlockSlice {
                block_idx: b_idx,
                block_id: block.block_id,
                line_start: cur_line,
                line_end: slice_end,
                y_top_px: cursor_y,
                height_px: slice_h,
                content_hash: block.content_hash,
                footnote_height_px: block_fn_h,
            });
            cursor_y += slice_h;
            fn_height = prospective_fn_total;
            if cur_line == 0 {
                fn_count = fn_count.saturating_add(cached.footnote_count);
            }

            if slice_end >= total_lines {
                b_idx += 1;
                l_idx = 0;
            } else {
                l_idx = slice_end;
                break;
            }
        }

        let end_next_block_id = blocks.get(b_idx).map(|b| b.block_id);
        let exit_section = blocks.get(b_idx).map_or(start_section, |b| b.section_id);
        let content_fp = compute_page_content_fp(&slices);
        let mut checkpoint = PageBoundaryCheckpoint {
            page_index,
            version: self.version,
            start_block_idx,
            start_line_idx,
            start_block_id,
            end_block_idx: b_idx,
            end_line_idx: l_idx,
            end_next_block_id,
            section_id: start_section,
            exit_section_id: exit_section,
            running_footnote_entry: running_fn_entry,
            running_footnote_exit: fn_count,
            running_page_number: (page_index + 1) as u32,
            carryover_footnote_hash: 0,
            entry_fingerprint: 0,
            exit_fingerprint: 0,
            content_fingerprint: content_fp,
        };
        checkpoint.recompute_fingerprints();

        let total_fn_area = if fn_height > INC_EPS {
            fn_height + fn_sep
        } else {
            0.0
        };
        let record = IncrementalPageRecord {
            page_index,
            checkpoint,
            block_slices: slices,
            used_height_px: cursor_y + total_fn_area,
            footnote_height_px: total_fn_area,
        };
        (record, b_idx, l_idx, fn_count, hits, misses)
    }
}

/// Binary search the checkpoint table for the page containing `dirty_block_idx`.
pub fn find_dirty_page_index(
    checkpoints: &[PageBoundaryCheckpoint],
    dirty_block_idx: usize,
) -> usize {
    if checkpoints.is_empty() {
        return 0;
    }
    let pos = checkpoints.partition_point(|cp| cp.start_block_idx <= dirty_block_idx);
    pos.saturating_sub(1)
}

fn should_step_back_for_constraints(
    blocks: &[IncrementalBlockInput],
    first_dirty: usize,
    checkpoints: &[PageBoundaryCheckpoint],
    base_page: usize,
) -> bool {
    if base_page == 0 {
        return false;
    }
    if let Some(dirty_b) = blocks.get(first_dirty)
        && dirty_b.has_cross_boundary_constraints()
    {
        return true;
    }
    if first_dirty > 0
        && let Some(prev_b) = blocks.get(first_dirty - 1)
        && prev_b.has_cross_boundary_constraints()
    {
        return true;
    }
    // Also step back if `first_dirty` sits right at the top boundary of `base_page`,
    // since shrinking it might pull lines back onto `base_page - 1`!
    if let Some(cp) = checkpoints.get(base_page)
        && cp.start_block_idx == first_dirty
    {
        return true;
    }
    false
}

fn estimate_keep_chain_min_height(
    blocks: &[IncrementalBlockInput],
    start_idx: usize,
    max_depth: usize,
) -> f64 {
    let mut total = 0.0f64;
    let limit = (start_idx + max_depth).min(blocks.len());
    for (offset, b) in blocks[start_idx..limit].iter().enumerate() {
        let is_chain_end = !b.keep_with_next || start_idx + offset + 1 == limit;
        if is_chain_end {
            total += estimate_min_first_slice_height(b);
            break;
        }
        let sum: f64 = b.line_heights_px.iter().map(|h| h.max(0.0)).sum();
        total += b.space_before_px.max(0.0) + sum + b.space_after_px.max(0.0);
    }
    total
}

fn estimate_min_first_slice_height(block: &IncrementalBlockInput) -> f64 {
    let sb = block.space_before_px.max(0.0);
    if block.line_heights_px.is_empty() {
        return sb + block.space_after_px.max(0.0);
    }
    if block.keep_lines_together {
        let sum: f64 = block.line_heights_px.iter().map(|h| h.max(0.0)).sum();
        return sb + sum + block.space_after_px.max(0.0);
    }
    let min_lines = block.orphan_lines.max(1).min(block.line_heights_px.len());
    let sum: f64 = block.line_heights_px[..min_lines]
        .iter()
        .map(|h| h.max(0.0))
        .sum();
    let sa = if min_lines == block.line_heights_px.len() {
        block.space_after_px.max(0.0)
    } else {
        0.0
    };
    sb + sum + sa
}

fn compute_boundary_fp(
    block_idx: usize,
    line_idx: usize,
    block_id: Option<u64>,
    section_id: u32,
    running_footnote: u32,
    carryover_hash: u64,
) -> u64 {
    let mut buf = [0u8; 40];
    buf[0..8].copy_from_slice(&(block_idx as u64).to_le_bytes());
    buf[8..16].copy_from_slice(&(line_idx as u64).to_le_bytes());
    buf[16..24].copy_from_slice(&block_id.unwrap_or(u64::MAX).to_le_bytes());
    buf[24..28].copy_from_slice(&section_id.to_le_bytes());
    buf[28..32].copy_from_slice(&running_footnote.to_le_bytes());
    buf[32..40].copy_from_slice(&carryover_hash.to_le_bytes());
    fnv1a_64(&buf)
}

fn compute_page_content_fp(slices: &[IncrementalBlockSlice]) -> u64 {
    let mut buf = Vec::with_capacity(slices.len() * 48 + 8);
    buf.extend_from_slice(&(slices.len() as u64).to_le_bytes());
    for s in slices {
        buf.extend_from_slice(&s.block_id.to_le_bytes());
        buf.extend_from_slice(&(s.line_start as u64).to_le_bytes());
        buf.extend_from_slice(&(s.line_end as u64).to_le_bytes());
        buf.extend_from_slice(&quantize_px(s.y_top_px).to_le_bytes());
        buf.extend_from_slice(&quantize_px(s.height_px).to_le_bytes());
        buf.extend_from_slice(&s.content_hash.0.to_le_bytes());
        buf.extend_from_slice(&quantize_px(s.footnote_height_px).to_le_bytes());
    }
    fnv1a_64(&buf)
}

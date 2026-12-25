//! BM25F Multi-Field Ranker with Global Corpus IDF and Exact Block-Max WAND
//! Early-Termination Top-K Pruning.
//!
//! Features:
//! - 5-field BM25F weighting (`Title 3.0x`, `Heading 2.0x`, `TableCell 1.2x`,
//!   `Body 1.0x`, `Footnote 0.7x`) with per-field length normalization `b_f`
//!   and saturation parameter `k1`.
//! - Global corpus IDF (`ln(1 + (N - df + 0.5) / (df + 0.5))`) and global average
//!   field lengths shared across all shards for mathematically exact cross-shard
//!   Top-K score merging.
//! - **Block-Max WAND (Ding & Suel)** upper-bound pruning over delta-varint
//!   [`PostingBlock`]s, skipping non-competitive blocks without varint decoding
//!   while preserving **100% exact Top-K equivalence** (including tie-breakers!)
//!   versus exhaustive BM25F scoring.

use crate::document_core::query_opt::corpus::sharded_index::{
    IndexShard, PostingBlock, PostingList, ShardedInvertedIndex,
};
use crate::document_core::query_opt::corpus::{CorpusDocId, CorpusField, FIELD_COUNT};
use crate::document_core::query_opt::roaring::RoaringBitSet;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

/// Safety margin for Block-Max WAND upper-bound comparisons so IEEE-754 rounding
/// or equal-score tie-breakers are NEVER mistakenly pruned out of Top-K.
const WAND_EPSILON: f64 = 1e-9;

// ============================================================================
// 1. BM25F Configuration, Tie-Breaking & Global Corpus Statistics
// ============================================================================

/// Deterministic tie-breaking policy when two documents share an identical BM25F score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TieBreakMode {
    /// Newer `date_yyyymmdd` wins; ties break by ascending `doc_id`.
    #[default]
    RecencyThenDocId,
    /// Ascending `doc_id` only.
    DocIdAsc,
    /// Higher `page_count` wins; ties break by descending `date_yyyymmdd`, then ascending `doc_id`.
    PageCountThenRecency,
}

/// Configurable BM25F multi-field ranking parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bm25fConfig {
    /// Term frequency saturation parameter (default: `1.2`).
    pub k1: f64,
    /// Per-field boost weights indexed by [`CorpusField::index`]:
    /// `[Title: 3.0, Heading: 2.0, Body: 1.0, TableCell: 1.2, Footnote: 0.7]`.
    pub field_weights: [f64; FIELD_COUNT],
    /// Per-field length normalization `b_f in [0.0, 1.0]` indexed by [`CorpusField::index`]:
    /// `[Title: 0.50, Heading: 0.60, Body: 0.75, TableCell: 0.65, Footnote: 0.70]`.
    pub field_b: [f64; FIELD_COUNT],
    /// Deterministic tie-breaking rule for equal BM25F scores.
    pub tie_breaker: TieBreakMode,
}

impl Default for Bm25fConfig {
    fn default() -> Self {
        Self {
            k1: 1.2,
            field_weights: [3.0, 2.0, 1.0, 1.2, 0.7],
            field_b: [0.50, 0.60, 0.75, 0.65, 0.70],
            tie_breaker: TieBreakMode::RecencyThenDocId,
        }
    }
}

impl Bm25fConfig {
    #[inline]
    pub fn weight(&self, field: CorpusField) -> f64 {
        self.field_weights[field.index()].max(0.0)
    }

    #[inline]
    pub fn b(&self, field: CorpusField) -> f64 {
        self.field_b[field.index()].clamp(0.0, 1.0)
    }
}

/// Global corpus-level statistics shared across all shards so every shard
/// computes identical global IDF and length-normalized BM25F scores.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalCorpusStats {
    pub total_live_docs: u64,
    pub avg_field_lens: [f64; FIELD_COUNT],
    pub term_dfs: HashMap<String, u64>,
    pub choseong_dfs: HashMap<String, u64>,
}

impl GlobalCorpusStats {
    /// Collects global live document count, global average field lengths, and
    /// global document frequencies for the requested `terms` and `choseong_keys`.
    pub fn collect(
        index: &ShardedInvertedIndex,
        terms: &[String],
        choseong_keys: &[String],
    ) -> Self {
        let total_live_docs = index.total_live_docs();
        let avg_field_lens = index.global_avg_field_lengths();

        let mut term_dfs = HashMap::with_capacity(terms.len());
        for t in terms {
            term_dfs
                .entry(t.clone())
                .or_insert_with(|| index.global_live_df(t));
        }

        let mut choseong_dfs = HashMap::with_capacity(choseong_keys.len());
        for c in choseong_keys {
            choseong_dfs
                .entry(c.clone())
                .or_insert_with(|| index.global_live_choseong_df(c));
        }

        Self {
            total_live_docs,
            avg_field_lens,
            term_dfs,
            choseong_dfs,
        }
    }

    /// Computes non-negative global Robertson/Lucene IDF for `term`.
    #[inline]
    pub fn term_idf(&self, term: &str) -> f64 {
        let df = self.term_dfs.get(term).copied().unwrap_or(0);
        compute_idf(self.total_live_docs, df)
    }

    /// Computes non-negative global IDF for a Choseong key.
    #[inline]
    pub fn choseong_idf(&self, cho: &str) -> f64 {
        let df = self.choseong_dfs.get(cho).copied().unwrap_or(0);
        compute_idf(self.total_live_docs, df)
    }
}

/// Computes non-negative BM25 IDF: `ln(1.0 + (N - df + 0.5) / (df + 0.5))`.
#[inline]
pub fn compute_idf(total_docs: u64, doc_freq: u64) -> f64 {
    if total_docs == 0 || doc_freq == 0 {
        return 0.0;
    }
    let n = total_docs as f64;
    let df = doc_freq.min(total_docs) as f64;
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
}

/// Per-field score attribution for explainability and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Bm25fFieldContribution {
    pub total_score: f64,
    pub per_field: [f64; FIELD_COUNT],
}

/// Weighted query term specification passed into BM25F / Block-Max WAND scoring.
#[derive(Debug, Clone)]
pub struct WeightedQueryTerm {
    /// Term key in either `term_postings` or `choseong_postings`.
    pub key: String,
    /// Query-side weight multiplier (e.g. `1.0` for normal stem, `0.85` for fuzzy expansion).
    pub weight: f64,
    /// Global corpus IDF precomputed via [`GlobalCorpusStats`].
    pub idf: f64,
    /// Whether to look up `key` in `choseong_postings` instead of `term_postings`.
    pub is_choseong: bool,
}

/// Scored document produced by BM25F ranking (either Block-Max WAND or exhaustive).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bm25fDocScore {
    pub doc_id: CorpusDocId,
    pub score: f64,
    pub field_scores: [f64; FIELD_COUNT],
    pub date_yyyymmdd: u32,
    pub page_count: u32,
    pub matched_terms: Vec<String>,
}

/// Pruning and decoding telemetry emitted by Block-Max WAND execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Bm25fWandStats {
    pub docs_scored: u64,
    pub blocks_decoded: u64,
    pub blocks_skipped: u64,
    pub postings_skipped: u64,
    pub threshold_final: f64,
    pub early_terminated: bool,
}

impl Bm25fWandStats {
    pub fn merge_from(&mut self, other: &Self) {
        self.docs_scored += other.docs_scored;
        self.blocks_decoded += other.blocks_decoded;
        self.blocks_skipped += other.blocks_skipped;
        self.postings_skipped += other.postings_skipped;
        if other.threshold_final > self.threshold_final {
            self.threshold_final = other.threshold_final;
        }
        self.early_terminated |= other.early_terminated;
    }
}

// ============================================================================
// 2. Core BM25F Term Scoring & Mathematically Sound Block Upper Bound
// ============================================================================

/// Computes exact BM25F score contribution (and per-field breakdown) of a single
/// weighted term for one document.
#[inline]
pub fn score_term_bm25f(
    idf: f64,
    query_weight: f64,
    field_tfs: &[u16; FIELD_COUNT],
    doc_field_lens: &[u32; FIELD_COUNT],
    avg_field_lens: &[f64; FIELD_COUNT],
    config: &Bm25fConfig,
    field_filter: Option<CorpusField>,
) -> Bm25fFieldContribution {
    if idf <= 0.0 || query_weight <= 0.0 {
        return Bm25fFieldContribution::default();
    }

    let mut weighted_tf_per_field = [0.0f64; FIELD_COUNT];
    let mut pseudo_tf = 0.0f64;

    for f in 0..FIELD_COUNT {
        if let Some(target) = field_filter
            && target.index() != f
        {
            continue;
        }
        let tf = field_tfs[f];
        if tf == 0 {
            continue;
        }
        let w = config.field_weights[f].max(0.0);
        if w == 0.0 {
            continue;
        }
        let b = config.field_b[f].clamp(0.0, 1.0);
        let dl = f64::from(doc_field_lens[f].max(1));
        let avg_dl = avg_field_lens[f].max(1.0);
        let norm = ((1.0 - b) + b * (dl / avg_dl)).max(1e-9);
        let contrib = w * (f64::from(tf) / norm);
        weighted_tf_per_field[f] = contrib;
        pseudo_tf += contrib;
    }

    if pseudo_tf <= 0.0 {
        return Bm25fFieldContribution::default();
    }

    let k1 = config.k1.max(1e-6);
    let total_score = query_weight * idf * (pseudo_tf * (k1 + 1.0)) / (pseudo_tf + k1);
    let mut per_field = [0.0f64; FIELD_COUNT];
    let inv_pseudo = total_score / pseudo_tf;
    for f in 0..FIELD_COUNT {
        if weighted_tf_per_field[f] > 0.0 {
            per_field[f] = weighted_tf_per_field[f] * inv_pseudo;
        }
    }

    Bm25fFieldContribution {
        total_score,
        per_field,
    }
}

/// Computes a **mathematically guaranteed** upper bound on `score_term_bm25f`
/// over all documents inside a [`PostingBlock`] (or across an entire [`PostingList`]).
///
/// Monotonicity proof:
/// - `tf / ((1 - b) + b * dl / avg_dl)` is non-decreasing in `tf` and non-increasing in `dl`.
/// - `x * (k1 + 1) / (x + k1)` is strictly increasing in `x >= 0`.
///
/// Therefore substituting `block_max_tf[f]` and `block_min_field_len[f]` yields a tight
/// upper bound that NEVER underestimates any document's true BM25F score.
#[inline]
pub fn compute_block_upper_bound(
    idf: f64,
    query_weight: f64,
    max_tf: &[u16; FIELD_COUNT],
    min_field_len: &[u32; FIELD_COUNT],
    avg_field_lens: &[f64; FIELD_COUNT],
    config: &Bm25fConfig,
    field_filter: Option<CorpusField>,
) -> f64 {
    if idf <= 0.0 || query_weight <= 0.0 {
        return 0.0;
    }

    let mut pseudo_tf_max = 0.0f64;
    for f in 0..FIELD_COUNT {
        if let Some(target) = field_filter
            && target.index() != f
        {
            continue;
        }
        let tf = max_tf[f];
        if tf == 0 {
            continue;
        }
        let w = config.field_weights[f].max(0.0);
        if w == 0.0 {
            continue;
        }
        let b = config.field_b[f].clamp(0.0, 1.0);
        let min_dl = if min_field_len[f] == u32::MAX {
            1.0
        } else {
            f64::from(min_field_len[f].max(1))
        };
        let avg_dl = avg_field_lens[f].max(1.0);
        let norm = ((1.0 - b) + b * (min_dl / avg_dl)).max(1e-9);
        pseudo_tf_max += w * (f64::from(tf) / norm);
    }

    if pseudo_tf_max <= 0.0 {
        return 0.0;
    }
    let k1 = config.k1.max(1e-6);
    query_weight * idf * (pseudo_tf_max * (k1 + 1.0)) / (pseudo_tf_max + k1)
}

// ============================================================================
// 3. Deterministic Ranking Comparator & Top-K Min-Heap Entry
// ============================================================================

/// Compares two [`Bm25fDocScore`] records in **best-first** order according to
/// `tie_breaker` (returns `Ordering::Less` when `a` ranks ahead of `b`).
#[inline]
pub fn compare_scored_best_first(
    a: &Bm25fDocScore,
    b: &Bm25fDocScore,
    tie_breaker: TieBreakMode,
) -> Ordering {
    // Higher BM25F score ranks first
    match b.score.total_cmp(&a.score) {
        Ordering::Equal => match tie_breaker {
            TieBreakMode::RecencyThenDocId => b
                .date_yyyymmdd
                .cmp(&a.date_yyyymmdd)
                .then_with(|| a.doc_id.cmp(&b.doc_id)),
            TieBreakMode::DocIdAsc => a.doc_id.cmp(&b.doc_id),
            TieBreakMode::PageCountThenRecency => b
                .page_count
                .cmp(&a.page_count)
                .then_with(|| b.date_yyyymmdd.cmp(&a.date_yyyymmdd))
                .then_with(|| a.doc_id.cmp(&b.doc_id)),
        },
        ord => ord,
    }
}

/// Wrapper for Rust's max-heap [`BinaryHeap`] that turns it into a **worst-on-top**
/// Top-K eviction heap (the worst currently retained hit sits at `.peek()`).
#[derive(Debug, Clone)]
struct TopKHeapEntry {
    item: Bm25fDocScore,
    tie_breaker: TieBreakMode,
}

impl PartialEq for TopKHeapEntry {
    fn eq(&self, other: &Self) -> bool {
        compare_scored_best_first(&self.item, &other.item, self.tie_breaker) == Ordering::Equal
    }
}

impl Eq for TopKHeapEntry {}

impl PartialOrd for TopKHeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TopKHeapEntry {
    /// Worst candidate compares as `Ordering::Greater` so `BinaryHeap::peek()`
    /// always yields the weakest retained document (the Top-K threshold).
    fn cmp(&self, other: &Self) -> Ordering {
        compare_scored_best_first(&self.item, &other.item, self.tie_breaker)
    }
}

// ============================================================================
// 4. Lazy Block-Skipping Posting Cursor for Block-Max WAND
// ============================================================================

struct PostingCursor<'a> {
    term_key: String,
    idf: f64,
    query_weight: f64,
    blocks: &'a [PostingBlock],
    block_max_scores: Vec<f64>,
    term_max_score: f64,
    block_idx: usize,
    block_decoded: bool,
    decoded: Vec<(u32, [u16; FIELD_COUNT])>,
    entry_idx: usize,
    cur_doc: u32,
}

impl<'a> PostingCursor<'a> {
    fn new(
        term: &WeightedQueryTerm,
        posting: &'a PostingList,
        avg_field_lens: &[f64; FIELD_COUNT],
        config: &Bm25fConfig,
        field_filter: Option<CorpusField>,
    ) -> Option<Self> {
        if posting.blocks.is_empty() || term.idf <= 0.0 || term.weight <= 0.0 {
            return None;
        }
        let mut block_max_scores = Vec::with_capacity(posting.blocks.len());
        let mut term_max_score = 0.0f64;
        for blk in &posting.blocks {
            let ub = compute_block_upper_bound(
                term.idf,
                term.weight,
                &blk.block_max_tf,
                &blk.block_min_field_len,
                avg_field_lens,
                config,
                field_filter,
            );
            if ub > term_max_score {
                term_max_score = ub;
            }
            block_max_scores.push(ub);
        }
        if term_max_score <= 0.0 {
            return None;
        }

        let first_doc = posting.blocks[0].min_doc_id;
        Some(Self {
            term_key: term.key.clone(),
            idf: term.idf,
            query_weight: term.weight,
            blocks: &posting.blocks,
            block_max_scores,
            term_max_score,
            block_idx: 0,
            block_decoded: false,
            decoded: Vec::new(),
            entry_idx: 0,
            cur_doc: first_doc,
        })
    }

    #[inline]
    fn is_exhausted(&self) -> bool {
        self.cur_doc == u32::MAX
    }

    /// Returns `(block_upper_bound_at_target, valid_until_doc_inclusive)` without
    /// decoding any varint block payload!
    fn block_max_score_at(&self, target_doc: u32) -> (f64, u32) {
        if self.cur_doc == u32::MAX || self.block_idx >= self.blocks.len() {
            return (0.0, u32::MAX);
        }
        let rel = self.blocks[self.block_idx..].partition_point(|b| b.max_doc_id < target_doc);
        let b_idx = self.block_idx + rel;
        if b_idx >= self.blocks.len() {
            return (0.0, u32::MAX);
        }
        let blk = &self.blocks[b_idx];
        if blk.min_doc_id > target_doc {
            // `target_doc` lies strictly before this block's first doc; score is 0 up to min_doc_id - 1.
            (0.0, blk.min_doc_id.saturating_sub(1))
        } else {
            (self.block_max_scores[b_idx], blk.max_doc_id)
        }
    }

    /// Ensures the current block is decoded and returns the current doc's `[u16; FIELD_COUNT]`.
    fn current_field_tfs(&mut self, stats: &mut Bm25fWandStats) -> [u16; FIELD_COUNT] {
        if !self.block_decoded {
            self.decoded = self.blocks[self.block_idx].decode_doc_ids_and_tfs();
            self.block_decoded = true;
            self.entry_idx = 0;
            stats.blocks_decoded += 1;
        }
        self.decoded
            .get(self.entry_idx)
            .map(|&(_, tfs)| tfs)
            .unwrap_or([0; FIELD_COUNT])
    }

    /// Advances this cursor to the first `doc_id >= target`, skipping entire
    /// compressed blocks without decoding their varint streams.
    fn advance_to(&mut self, target: u32, stats: &mut Bm25fWandStats) {
        if self.cur_doc >= target || self.block_idx >= self.blocks.len() {
            return;
        }

        // Fast path: still inside the currently loaded block
        let cur_blk = &self.blocks[self.block_idx];
        if target <= cur_blk.max_doc_id {
            if !self.block_decoded {
                if target <= cur_blk.min_doc_id {
                    self.cur_doc = cur_blk.min_doc_id;
                    return;
                }
                self.decoded = cur_blk.decode_doc_ids_and_tfs();
                self.block_decoded = true;
                self.entry_idx = 0;
                stats.blocks_decoded += 1;
            }
            let rel = self.decoded[self.entry_idx..].partition_point(|&(d, _)| d < target);
            self.entry_idx += rel;
            if let Some(&(doc, _)) = self.decoded.get(self.entry_idx) {
                self.cur_doc = doc;
                return;
            }
            // Fall through to next block if block somehow ended early
        }

        // Skip blocks whose `max_doc_id < target`
        let start_b = if !self.block_decoded && self.blocks[self.block_idx].max_doc_id < target {
            // Current block was never decoded and is completely skipped!
            self.block_idx
        } else {
            self.block_idx + 1
        };

        let rel = self.blocks[start_b..].partition_point(|b| b.max_doc_id < target);
        let new_b = start_b + rel;

        // Account for every untouched block we jumped completely over
        for blk in &self.blocks[start_b..new_b] {
            stats.blocks_skipped += 1;
            stats.postings_skipped += u64::from(blk.doc_count);
        }

        self.block_idx = new_b;
        self.block_decoded = false;
        self.decoded.clear();
        self.entry_idx = 0;

        if new_b >= self.blocks.len() {
            self.cur_doc = u32::MAX;
            return;
        }

        let next_blk = &self.blocks[new_b];
        if target <= next_blk.min_doc_id {
            // Zero-decode landing on block's first document!
            self.cur_doc = next_blk.min_doc_id;
        } else {
            self.decoded = next_blk.decode_doc_ids_and_tfs();
            self.block_decoded = true;
            stats.blocks_decoded += 1;
            let pos = self.decoded.partition_point(|&(d, _)| d < target);
            self.entry_idx = pos;
            if let Some(&(doc, _)) = self.decoded.get(pos) {
                self.cur_doc = doc;
            } else {
                // Defensive advance to subsequent block if malformed
                self.block_idx += 1;
                self.block_decoded = false;
                self.cur_doc = self
                    .blocks
                    .get(self.block_idx)
                    .map_or(u32::MAX, |b| b.min_doc_id);
            }
        }
    }
}

// ============================================================================
// 5. Block-Max WAND Executor & Exhaustive BM25F Reference Scorer
// ============================================================================

/// Executes Block-Max WAND early-termination Top-K BM25F scoring on a single shard.
pub struct BlockMaxWandExecutor<'a> {
    shard: &'a IndexShard,
    global_stats: &'a GlobalCorpusStats,
    config: &'a Bm25fConfig,
    field_filter: Option<CorpusField>,
}

impl<'a> BlockMaxWandExecutor<'a> {
    pub fn new(
        shard: &'a IndexShard,
        global_stats: &'a GlobalCorpusStats,
        config: &'a Bm25fConfig,
        field_filter: Option<CorpusField>,
    ) -> Self {
        Self {
            shard,
            global_stats,
            config,
            field_filter,
        }
    }

    /// Runs exact **Block-Max WAND** Top-K BM25F scoring on `self.shard`, optionally
    /// restricted to `candidate_mask` (from Roaring facet pushdown / phrase filter).
    pub fn top_k(
        &self,
        terms: &[WeightedQueryTerm],
        k: usize,
        candidate_mask: Option<&RoaringBitSet>,
    ) -> (Vec<Bm25fDocScore>, Bm25fWandStats) {
        let mut stats = Bm25fWandStats::default();
        if k == 0 || terms.is_empty() || self.shard.live_doc_count() == 0 {
            return (Vec::new(), stats);
        }
        if let Some(mask) = candidate_mask
            && mask.is_empty()
        {
            return (Vec::new(), stats);
        }

        // Build per-term lazy block-skipping cursors
        let mut cursors: Vec<PostingCursor<'a>> = Vec::with_capacity(terms.len());
        for qt in terms {
            let pl = if qt.is_choseong {
                self.shard.get_choseong_posting(&qt.key)
            } else {
                self.shard.get_term_posting(&qt.key)
            };
            if let Some(posting) = pl
                && let Some(cursor) = PostingCursor::new(
                    qt,
                    posting,
                    &self.global_stats.avg_field_lens,
                    self.config,
                    self.field_filter,
                )
            {
                cursors.push(cursor);
            }
        }
        if cursors.is_empty() {
            return (Vec::new(), stats);
        }

        let mut heap: BinaryHeap<TopKHeapEntry> = BinaryHeap::with_capacity(k + 1);
        let mut threshold = -1.0f64;

        loop {
            // 1. Sort cursors by ascending current doc_id
            cursors.sort_by_key(|c| c.cur_doc);

            // 2. Find pivot cursor where cumulative global term upper bound >= threshold
            let mut upper = 0.0f64;
            let mut pivot_opt: Option<usize> = None;
            for (i, c) in cursors.iter().enumerate() {
                if c.is_exhausted() {
                    break;
                }
                upper += c.term_max_score;
                if heap.len() < k || upper + WAND_EPSILON >= threshold {
                    pivot_opt = Some(i);
                    break;
                }
            }

            let Some(mut pivot) = pivot_opt else {
                // Remaining live cursors cannot possibly reach Top-K threshold!
                if cursors.iter().any(|c| !c.is_exhausted()) {
                    stats.early_terminated = true;
                    // Account remaining untouched blocks as skipped
                    for c in &cursors {
                        if !c.is_exhausted() {
                            let rem_start = if c.block_decoded {
                                c.block_idx + 1
                            } else {
                                c.block_idx
                            };
                            for blk in c.blocks.get(rem_start..).unwrap_or(&[]) {
                                stats.blocks_skipped += 1;
                                stats.postings_skipped += u64::from(blk.doc_count);
                            }
                        }
                    }
                }
                break;
            };

            let pivot_doc = cursors[pivot].cur_doc;
            if pivot_doc == u32::MAX {
                break;
            }

            // Include all subsequent cursors already aligned at `pivot_doc`
            while pivot + 1 < cursors.len() && cursors[pivot + 1].cur_doc == pivot_doc {
                pivot += 1;
            }

            // 3. Block-Max upper-bound check before decoding or aligning cursors
            if heap.len() >= k {
                let mut bm_upper = 0.0f64;
                let mut min_block_end = u32::MAX;
                for c in &cursors[..=pivot] {
                    let (b_score, b_end) = c.block_max_score_at(pivot_doc);
                    bm_upper += b_score;
                    if b_end < min_block_end {
                        min_block_end = b_end;
                    }
                }

                if bm_upper + WAND_EPSILON < threshold {
                    // Safe skip window: no doc in `[0 .. next_target)` can reach `threshold`!
                    let next_after_p_minus_1 = cursors
                        .get(pivot + 1)
                        .map_or(u32::MAX, |c| c.cur_doc.saturating_sub(1));
                    let safe_end = min_block_end.min(next_after_p_minus_1);
                    if safe_end == u32::MAX {
                        // Nothing past `safe_end` can beat threshold
                        stats.early_terminated = true;
                        for c in &mut cursors[..=pivot] {
                            c.advance_to(u32::MAX, &mut stats);
                        }
                        continue;
                    }
                    let next_target = safe_end.saturating_add(1).max(pivot_doc.saturating_add(1));
                    for c in &mut cursors[..=pivot] {
                        c.advance_to(next_target, &mut stats);
                    }
                    continue;
                }
            }

            // 4. If all cursors `0..=pivot` are aligned on `pivot_doc`, score `pivot_doc`!
            if cursors[0].cur_doc == pivot_doc {
                let allowed = self.shard.live_docs().contains(pivot_doc)
                    && candidate_mask.is_none_or(|m| m.contains(pivot_doc));

                if allowed && let Some(meta) = self.shard.get_meta(CorpusDocId(pivot_doc)) {
                    let doc_lens = self.shard.get_field_lengths(pivot_doc);
                    let mut total_score = 0.0f64;
                    let mut field_scores = [0.0f64; FIELD_COUNT];
                    let mut matched_terms = Vec::with_capacity(pivot + 1);

                    for c in &mut cursors[..=pivot] {
                        let tfs = c.current_field_tfs(&mut stats);
                        let contrib = score_term_bm25f(
                            c.idf,
                            c.query_weight,
                            &tfs,
                            &doc_lens,
                            &self.global_stats.avg_field_lens,
                            self.config,
                            self.field_filter,
                        );
                        if contrib.total_score > 0.0 {
                            total_score += contrib.total_score;
                            for (slot, &pf) in field_scores.iter_mut().zip(contrib.per_field.iter())
                            {
                                *slot += pf;
                            }
                            matched_terms.push(c.term_key.clone());
                        }
                    }

                    stats.docs_scored += 1;

                    if total_score > 0.0 {
                        let scored = Bm25fDocScore {
                            doc_id: CorpusDocId(pivot_doc),
                            score: total_score,
                            field_scores,
                            date_yyyymmdd: meta.date_yyyymmdd,
                            page_count: meta.page_count,
                            matched_terms,
                        };
                        push_top_k(&mut heap, scored, k, self.config.tie_breaker);
                        if heap.len() >= k
                            && let Some(worst) = heap.peek()
                        {
                            threshold = worst.item.score;
                        }
                    }
                }

                // Advance all cursors at `pivot_doc` to `pivot_doc + 1`
                let next_doc = if pivot_doc == u32::MAX {
                    u32::MAX
                } else {
                    pivot_doc + 1
                };
                for c in &mut cursors[..=pivot] {
                    c.advance_to(next_doc, &mut stats);
                }
            } else {
                // 5. Align one cursor in `0..pivot` with `cur_doc < pivot_doc` up to `pivot_doc`.
                // Pick the cursor with the highest `term_max_score` (shortest / highest-IDF list)
                // to maximize skip distance.
                let mut best_j = 0usize;
                let mut best_ub = -1.0f64;
                for (j, c) in cursors[..pivot].iter().enumerate() {
                    if c.cur_doc < pivot_doc && c.term_max_score > best_ub {
                        best_ub = c.term_max_score;
                        best_j = j;
                    }
                }
                cursors[best_j].advance_to(pivot_doc, &mut stats);
            }
        }

        stats.threshold_final = if threshold < 0.0 { 0.0 } else { threshold };
        let mut results: Vec<Bm25fDocScore> = heap.into_iter().map(|e| e.item).collect();
        results.sort_by(|a, b| compare_scored_best_first(a, b, self.config.tie_breaker));
        (results, stats)
    }
}

#[inline]
fn push_top_k(
    heap: &mut BinaryHeap<TopKHeapEntry>,
    candidate: Bm25fDocScore,
    k: usize,
    tie_breaker: TieBreakMode,
) {
    let entry = TopKHeapEntry {
        item: candidate,
        tie_breaker,
    };
    if heap.len() < k {
        heap.push(entry);
    } else if let Some(worst) = heap.peek()
        && compare_scored_best_first(&entry.item, &worst.item, tie_breaker) == Ordering::Less
    {
        heap.pop();
        heap.push(entry);
    }
}

/// Runs **Block-Max WAND** Top-K BM25F scoring across an entire [`ShardedInvertedIndex`]
/// (or across a single shard via [`BlockMaxWandExecutor`]) and merges Top-K deterministically.
pub fn block_max_wand_top_k(
    index: &ShardedInvertedIndex,
    terms: &[WeightedQueryTerm],
    global_stats: &GlobalCorpusStats,
    config: &Bm25fConfig,
    k: usize,
    field_filter: Option<CorpusField>,
    candidate_mask: Option<&RoaringBitSet>,
) -> (Vec<Bm25fDocScore>, Bm25fWandStats) {
    if k == 0 || terms.is_empty() {
        return (Vec::new(), Bm25fWandStats::default());
    }
    let mut all_hits: Vec<Bm25fDocScore> = Vec::new();
    let mut total_stats = Bm25fWandStats::default();

    for shard in index.shards() {
        let exec = BlockMaxWandExecutor::new(shard, global_stats, config, field_filter);
        let (shard_hits, shard_stats) = exec.top_k(terms, k, candidate_mask);
        all_hits.extend(shard_hits);
        total_stats.merge_from(&shard_stats);
    }

    all_hits.sort_by(|a, b| compare_scored_best_first(a, b, config.tie_breaker));
    all_hits.truncate(k);
    (all_hits, total_stats)
}

/// Exhaustive reference BM25F Top-K scorer over a [`ShardedInvertedIndex`].
///
/// Decodes every posting block of every query term and scores every matching live
/// document without pruning. Used both as a fallback when full sorted results are
/// needed (e.g. non-BM25F `ORDER BY`) and as the ground-truth oracle verifying
/// Block-Max WAND exact Top-K equivalence.
pub fn exhaustive_bm25f_top_k(
    index: &ShardedInvertedIndex,
    terms: &[WeightedQueryTerm],
    global_stats: &GlobalCorpusStats,
    config: &Bm25fConfig,
    k: usize,
    field_filter: Option<CorpusField>,
    candidate_mask: Option<&RoaringBitSet>,
) -> Vec<Bm25fDocScore> {
    if k == 0 || terms.is_empty() {
        return Vec::new();
    }

    let mut all_scored = Vec::new();
    for shard in index.shards() {
        let shard_scored = exhaustive_bm25f_shard(
            shard,
            terms,
            global_stats,
            config,
            field_filter,
            candidate_mask,
        );
        all_scored.extend(shard_scored);
    }

    all_scored.sort_by(|a, b| compare_scored_best_first(a, b, config.tie_breaker));
    all_scored.truncate(k);
    all_scored
}

/// Exhaustively scores all matching live documents within a single [`IndexShard`].
pub fn exhaustive_bm25f_shard(
    shard: &IndexShard,
    terms: &[WeightedQueryTerm],
    global_stats: &GlobalCorpusStats,
    config: &Bm25fConfig,
    field_filter: Option<CorpusField>,
    candidate_mask: Option<&RoaringBitSet>,
) -> Vec<Bm25fDocScore> {
    if terms.is_empty() || shard.live_doc_count() == 0 {
        return Vec::new();
    }
    if let Some(mask) = candidate_mask
        && mask.is_empty()
    {
        return Vec::new();
    }

    // Accumulate `(total_score, field_scores, matched_terms)` per live doc_id
    let mut acc: HashMap<u32, (f64, [f64; FIELD_COUNT], Vec<String>)> = HashMap::new();

    for qt in terms {
        if qt.idf <= 0.0 || qt.weight <= 0.0 {
            continue;
        }
        let pl = if qt.is_choseong {
            shard.get_choseong_posting(&qt.key)
        } else {
            shard.get_term_posting(&qt.key)
        };
        let Some(posting) = pl else {
            continue;
        };

        for blk in &posting.blocks {
            for (doc_id, tfs) in blk.decode_doc_ids_and_tfs() {
                if !shard.live_docs().contains(doc_id) {
                    continue;
                }
                if let Some(mask) = candidate_mask
                    && !mask.contains(doc_id)
                {
                    continue;
                }
                let doc_lens = shard.get_field_lengths(doc_id);
                let contrib = score_term_bm25f(
                    qt.idf,
                    qt.weight,
                    &tfs,
                    &doc_lens,
                    &global_stats.avg_field_lens,
                    config,
                    field_filter,
                );
                if contrib.total_score > 0.0 {
                    let entry = acc
                        .entry(doc_id)
                        .or_insert_with(|| (0.0, [0.0; FIELD_COUNT], Vec::new()));
                    entry.0 += contrib.total_score;
                    for f in 0..FIELD_COUNT {
                        entry.1[f] += contrib.per_field[f];
                    }
                    entry.2.push(qt.key.clone());
                }
            }
        }
    }

    let mut out = Vec::with_capacity(acc.len());
    for (doc_id, (score, field_scores, matched_terms)) in acc {
        if let Some(meta) = shard.get_meta(CorpusDocId(doc_id)) {
            out.push(Bm25fDocScore {
                doc_id: CorpusDocId(doc_id),
                score,
                field_scores,
                date_yyyymmdd: meta.date_yyyymmdd,
                page_count: meta.page_count,
                matched_terms,
            });
        }
    }
    out.sort_by(|a, b| compare_scored_best_first(a, b, config.tie_breaker));
    out
}

/// Computes the exact Roaring union of all live documents matching ANY of `terms`
/// within `shard`, optionally intersected with `candidate_mask`.
pub fn matched_docs_bitmap_for_shard(
    shard: &IndexShard,
    terms: &[WeightedQueryTerm],
    candidate_mask: Option<&RoaringBitSet>,
) -> RoaringBitSet {
    let mut union = RoaringBitSet::new();
    for qt in terms {
        let pl = if qt.is_choseong {
            shard.get_choseong_posting(&qt.key)
        } else {
            shard.get_term_posting(&qt.key)
        };
        if let Some(posting) = pl {
            union.or_assign(&posting.doc_bitmap);
        }
    }
    if union.is_empty() {
        return union;
    }
    let mut live = union.and(shard.live_docs());
    if let Some(mask) = candidate_mask {
        live.and_assign(mask);
    }
    live
}

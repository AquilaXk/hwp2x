//! B-Tree / Sorted-Run Numeric Range Index backed by [`RoaringBitSet`] postings.
//!
//! Freezes sorted distinct keys into a cache-friendly columnar layout:
//! - `keys: Vec<K>` (strictly ascending distinct keys)
//! - `postings: Vec<RoaringBitSet>` (compressed postings per key)
//! - `prefix_card: Vec<u64>` (cumulative cardinality prefix sums for O(log D) zero-union estimates)
//! - `skip_blocks: Vec<RoaringBitSet>` (precomputed union per 64-key block for O(log D + blocks) range queries)

use crate::document_core::query_opt::roaring::RoaringBitSet;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::{Bound, RangeBounds};

/// Number of distinct keys aggregated into each precomputed union skip block.
pub const SKIP_BLOCK_SIZE: usize = 64;

/// Converts a point size (`f64`) to quarter-point integer units (`10.0 pt -> 40`, `10.5 pt -> 42`).
#[inline]
pub fn pt_to_q4(pt: f64) -> u32 {
    if !pt.is_finite() || pt <= 0.0 {
        0
    } else {
        (pt * 4.0).round() as u32
    }
}

/// Converts a point lower bound to quarter-point units (ceiling-safe for inclusive range start).
#[inline]
pub fn pt_to_q4_floor(pt: f64) -> u32 {
    if !pt.is_finite() || pt <= 0.0 {
        0
    } else {
        (pt * 4.0).floor() as u32
    }
}

/// Converts a point upper bound to quarter-point units (ceiling-safe for inclusive range end).
#[inline]
pub fn pt_to_q4_ceil(pt: f64) -> u32 {
    if !pt.is_finite() || pt <= 0.0 {
        0
    } else {
        (pt * 4.0).ceil() as u32
    }
}

/// Incremental B-Tree builder that freezes into a compact [`RangeIndex`].
#[derive(Debug, Clone)]
pub struct RangeIndexBuilder<K: Ord + Copy> {
    map: BTreeMap<K, RoaringBitSet>,
}

impl<K: Ord + Copy> Default for RangeIndexBuilder<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Ord + Copy> RangeIndexBuilder<K> {
    pub fn new() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }

    #[inline]
    pub fn insert(&mut self, key: K, entry_id: u32) {
        self.map.entry(key).or_default().insert(entry_id);
    }

    pub fn insert_many(&mut self, key: K, ids: impl IntoIterator<Item = u32>) {
        let bs = self.map.entry(key).or_default();
        for id in ids {
            bs.insert(id);
        }
    }

    pub fn build(self) -> RangeIndex<K> {
        let n = self.map.len();
        let mut keys = Vec::with_capacity(n);
        let mut postings = Vec::with_capacity(n);
        let mut prefix_card = Vec::with_capacity(n + 1);
        prefix_card.push(0u64);
        let mut running_card = 0u64;

        for (k, mut bs) in self.map {
            bs.optimize();
            if bs.is_empty() {
                continue;
            }
            running_card = running_card.saturating_add(bs.cardinality());
            keys.push(k);
            postings.push(bs);
            prefix_card.push(running_card);
        }

        let num_blocks = keys.len().div_ceil(SKIP_BLOCK_SIZE);
        let mut skip_blocks = Vec::with_capacity(num_blocks);
        for chunk in postings.chunks(SKIP_BLOCK_SIZE) {
            let refs: Vec<&RoaringBitSet> = chunk.iter().collect();
            let mut block_union = RoaringBitSet::union_many(&refs);
            block_union.optimize();
            skip_blocks.push(block_union);
        }

        RangeIndex {
            keys,
            postings,
            prefix_card,
            skip_blocks,
        }
    }
}

/// Compact sorted-run numeric range index with O(log D) point lookups, O(log D + blocks)
/// range evaluation via 64-key skip blocks, and O(log D) zero-union cardinality estimates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RangeIndex<K: Ord + Copy> {
    keys: Vec<K>,
    postings: Vec<RoaringBitSet>,
    prefix_card: Vec<u64>,
    skip_blocks: Vec<RoaringBitSet>,
}

/// Spec alias for [`RangeIndex`].
pub type SortedRangeIndex<K> = RangeIndex<K>;

impl<K: Ord + Copy> Default for RangeIndex<K> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<K: Ord + Copy> RangeIndex<K> {
    pub fn empty() -> Self {
        Self {
            keys: Vec::new(),
            postings: Vec::new(),
            prefix_card: vec![0],
            skip_blocks: Vec::new(),
        }
    }

    pub fn from_entries(iter: impl IntoIterator<Item = (K, u32)>) -> Self {
        let mut builder = RangeIndexBuilder::new();
        for (k, id) in iter {
            builder.insert(k, id);
        }
        builder.build()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    #[inline]
    pub fn distinct_keys(&self) -> usize {
        self.keys.len()
    }

    #[inline]
    pub fn min_key(&self) -> Option<K> {
        self.keys.first().copied()
    }

    #[inline]
    pub fn max_key(&self) -> Option<K> {
        self.keys.last().copied()
    }

    #[inline]
    pub fn keys(&self) -> &[K] {
        &self.keys
    }

    /// Zero-copy O(log D) point lookup.
    #[inline]
    pub fn eq(&self, key: K) -> Option<&RoaringBitSet> {
        let idx = self.keys.binary_search(&key).ok()?;
        Some(&self.postings[idx])
    }

    /// Resolves arbitrary [`RangeBounds`] to half-open key index range `[start_idx, end_idx)`.
    fn resolve_bounds(&self, bounds: impl RangeBounds<K>) -> (usize, usize) {
        let start_idx = match bounds.start_bound() {
            Bound::Unbounded => 0,
            Bound::Included(&lo) => self.keys.partition_point(|&k| k < lo),
            Bound::Excluded(&lo) => self.keys.partition_point(|&k| k <= lo),
        };
        let end_idx = match bounds.end_bound() {
            Bound::Unbounded => self.keys.len(),
            Bound::Included(&hi) => self.keys.partition_point(|&k| k <= hi),
            Bound::Excluded(&hi) => self.keys.partition_point(|&k| k < hi),
        };
        if start_idx >= end_idx {
            (0, 0)
        } else {
            (start_idx, end_idx)
        }
    }

    /// O(log D) range cardinality estimate using precomputed cumulative prefix sums
    /// (zero bitmap unions performed during query planning).
    pub fn estimate_range_cardinality(&self, bounds: impl RangeBounds<K>) -> u64 {
        let (lo, hi) = self.resolve_bounds(bounds);
        if lo >= hi {
            return 0;
        }
        self.prefix_card[hi].saturating_sub(self.prefix_card[lo])
    }

    /// O(log D + blocks) range query using precomputed 64-key skip-block unions.
    pub fn range(&self, bounds: impl RangeBounds<K>) -> RoaringBitSet {
        let (lo, hi) = self.resolve_bounds(bounds);
        if lo >= hi {
            return RoaringBitSet::new();
        }
        if lo + 1 == hi {
            return self.postings[lo].clone();
        }

        let mut acc = RoaringBitSet::new();
        let mut cur = lo;

        // Leading partial block
        let first_block_end = ((cur / SKIP_BLOCK_SIZE) + 1) * SKIP_BLOCK_SIZE;
        let head_end = hi.min(first_block_end);
        if cur % SKIP_BLOCK_SIZE != 0 || head_end < first_block_end {
            for bs in &self.postings[cur..head_end] {
                acc.or_assign(bs);
            }
            cur = head_end;
        }

        // Full interior skip blocks (1 union per 64 distinct keys!)
        while cur + SKIP_BLOCK_SIZE <= hi {
            let block_idx = cur / SKIP_BLOCK_SIZE;
            acc.or_assign(&self.skip_blocks[block_idx]);
            cur += SKIP_BLOCK_SIZE;
        }

        // Trailing partial block
        for bs in &self.postings[cur..hi] {
            acc.or_assign(bs);
        }

        acc
    }

    /// Evaluates range query and returns both the matching [`RoaringBitSet`] and the number of
    /// Roaring containers/blocks touched (for `EXPLAIN ANALYZE` telemetry).
    pub fn range_with_metrics(&self, bounds: impl RangeBounds<K>) -> (RoaringBitSet, usize) {
        let (lo, hi) = self.resolve_bounds(bounds);
        if lo >= hi {
            return (RoaringBitSet::new(), 0);
        }
        if lo + 1 == hi {
            let bs = self.postings[lo].clone();
            let touched = bs.chunk_count();
            return (bs, touched);
        }

        let mut acc = RoaringBitSet::new();
        let mut touched = 0usize;
        let mut cur = lo;

        let first_block_end = ((cur / SKIP_BLOCK_SIZE) + 1) * SKIP_BLOCK_SIZE;
        let head_end = hi.min(first_block_end);
        if cur % SKIP_BLOCK_SIZE != 0 || head_end < first_block_end {
            for bs in &self.postings[cur..head_end] {
                touched += bs.chunk_count();
                acc.or_assign(bs);
            }
            cur = head_end;
        }

        while cur + SKIP_BLOCK_SIZE <= hi {
            let block_idx = cur / SKIP_BLOCK_SIZE;
            touched += self.skip_blocks[block_idx].chunk_count();
            acc.or_assign(&self.skip_blocks[block_idx]);
            cur += SKIP_BLOCK_SIZE;
        }

        for bs in &self.postings[cur..hi] {
            touched += bs.chunk_count();
            acc.or_assign(bs);
        }

        (acc, touched)
    }

    #[inline]
    pub fn range_inclusive(&self, lo: K, hi: K) -> RoaringBitSet {
        if lo > hi {
            return RoaringBitSet::new();
        }
        self.range(lo..=hi)
    }

    #[inline]
    pub fn ge(&self, lo: K) -> RoaringBitSet {
        self.range(lo..)
    }

    #[inline]
    pub fn gt(&self, lo: K) -> RoaringBitSet {
        self.range((Bound::Excluded(lo), Bound::Unbounded))
    }

    #[inline]
    pub fn le(&self, hi: K) -> RoaringBitSet {
        self.range(..=hi)
    }

    #[inline]
    pub fn lt(&self, hi: K) -> RoaringBitSet {
        self.range(..hi)
    }

    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.keys.capacity() * std::mem::size_of::<K>()
            + self.prefix_card.capacity() * std::mem::size_of::<u64>()
            + self
                .postings
                .iter()
                .map(RoaringBitSet::memory_bytes)
                .sum::<usize>()
            + self
                .skip_blocks
                .iter()
                .map(RoaringBitSet::memory_bytes)
                .sum::<usize>()
    }
}

/// Collection of numeric range indexes maintained per [`DocumentIndexV4`](super::planner::DocumentIndexV4).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentRangeIndexes {
    /// Font size in quarter-point units (`10.0 pt -> 40`).
    pub font_size_q4_pt: RangeIndex<u32>,
    /// 0-based page index (populated when layout / spatial table is attached).
    pub page_index: RangeIndex<u32>,
    /// Plain-text Unicode character count per entry.
    pub char_count: RangeIndex<u32>,
    /// Row count of tables owned by / enclosing the entry.
    pub table_rows: RangeIndex<u32>,
    /// Column count of tables owned by / enclosing the entry.
    pub table_cols: RangeIndex<u32>,
    /// Outline / heading level (`0..=9`).
    pub heading_level: RangeIndex<u8>,
}

impl DocumentRangeIndexes {
    pub fn font_size_between(&self, min_pt: f64, max_pt: f64) -> RoaringBitSet {
        if !min_pt.is_finite() || !max_pt.is_finite() || min_pt > max_pt {
            return RoaringBitSet::new();
        }
        let lo = pt_to_q4(min_pt);
        let hi = pt_to_q4(max_pt);
        self.font_size_q4_pt.range_inclusive(lo, hi)
    }

    pub fn page_range(&self, start_page: u32, end_page: u32) -> RoaringBitSet {
        self.page_index.range_inclusive(start_page, end_page)
    }

    pub fn table_min_rows(&self, min_rows: u32) -> RoaringBitSet {
        self.table_rows.ge(min_rows)
    }

    pub fn table_min_cols(&self, min_cols: u32) -> RoaringBitSet {
        self.table_cols.ge(min_cols)
    }

    pub fn char_count_at_least(&self, min_chars: u32) -> RoaringBitSet {
        self.char_count.ge(min_chars)
    }

    pub fn heading_level_range(&self, min_level: u8, max_level: u8) -> RoaringBitSet {
        self.heading_level.range_inclusive(min_level, max_level)
    }

    pub fn memory_bytes(&self) -> usize {
        self.font_size_q4_pt.memory_bytes()
            + self.page_index.memory_bytes()
            + self.char_count.memory_bytes()
            + self.table_rows.memory_bytes()
            + self.table_cols.memory_bytes()
            + self.heading_level.memory_bytes()
    }
}

//! Adaptive W-TinyLFU / SLRU Query Cache.
//!
//! Combines:
//! - **4-bit Count-Min Sketch** (`CountMinSketch4`) with periodic halving/aging every
//!   `10 * capacity` accesses so historical bursts decay naturally.
//! - **Segmented Window / Probation / Protected LRU** keyed by
//!   `(doc_revision: u64, canonical_query_hash: u64)`:
//!   - **Window (~20%)**: absorbs one-shot ad-hoc scans without polluting Protected.
//!   - **Probation (~16%)**: holds entries admitted from Window when their TinyLFU frequency
//!     is `>=` the Probation LRU victim (or demoted from Protected).
//!   - **Protected (~64%)**: holds recurring hot queries promoted upon cache hits.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

/// Compact 4-bit Count-Min Sketch (4 rows × packed 16-nibble `u64` words) with aging.
#[derive(Debug, Clone)]
pub struct CountMinSketch4 {
    rows: [Vec<u64>; 4],
    width_mask: usize,
    sample_count: u64,
    reset_threshold: u64,
    reset_count: u64,
}

impl CountMinSketch4 {
    const SEEDS: [u64; 4] = [
        0x9e37_79b9_7f4a_7c15,
        0xbf58_476d_1ce4_e5b9,
        0x94d0_49bb_1331_11eb,
        0xd6e8_feb8_6659_fd93,
    ];

    pub fn new(capacity: usize) -> Self {
        let width = (capacity.max(16) * 4).next_power_of_two().max(64);
        let words = width.div_ceil(16);
        Self {
            rows: [
                vec![0u64; words],
                vec![0u64; words],
                vec![0u64; words],
                vec![0u64; words],
            ],
            width_mask: width - 1,
            sample_count: 0,
            reset_threshold: (capacity.max(1) as u64).saturating_mul(10),
            reset_count: 0,
        }
    }

    #[inline]
    fn hash_row(key: u64, seed: u64) -> usize {
        let mut x = key.wrapping_add(seed);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (x ^ (x >> 31)) as usize
    }

    #[inline]
    fn get_nibble(words: &[u64], idx: usize) -> u8 {
        let w = words[idx >> 4];
        let shift = (idx & 15) * 4;
        ((w >> shift) & 0xF) as u8
    }

    #[inline]
    fn inc_nibble(words: &mut [u64], idx: usize) {
        let w = &mut words[idx >> 4];
        let shift = (idx & 15) * 4;
        let cur = (*w >> shift) & 0xF;
        if cur < 15 {
            *w = (*w & !(0xFu64 << shift)) | ((cur + 1) << shift);
        }
    }

    /// Records one access to `key`, halving all 4-bit counters periodically to decay stale bursts.
    pub fn increment(&mut self, key: u64) {
        for r in 0..4 {
            let idx = Self::hash_row(key, Self::SEEDS[r]) & self.width_mask;
            Self::inc_nibble(&mut self.rows[r], idx);
        }
        self.sample_count += 1;
        if self.sample_count >= self.reset_threshold {
            self.halve_all();
        }
    }

    /// Estimates recent access frequency of `key` in `0..=15` (minimum across 4 sketch rows).
    #[inline]
    pub fn estimate(&self, key: u64) -> u8 {
        let mut min_val = 15u8;
        for r in 0..4 {
            let idx = Self::hash_row(key, Self::SEEDS[r]) & self.width_mask;
            min_val = min_val.min(Self::get_nibble(&self.rows[r], idx));
        }
        min_val
    }

    /// Halves every 4-bit counter in O(words) using bitwise nibble mask `0x7777_7777_7777_7777`.
    pub fn halve_all(&mut self) {
        for row in &mut self.rows {
            for w in row.iter_mut() {
                *w = (*w >> 1) & 0x7777_7777_7777_7777;
            }
        }
        self.sample_count >>= 1;
        self.reset_count += 1;
    }

    pub fn clear(&mut self) {
        for row in &mut self.rows {
            row.fill(0);
        }
        self.sample_count = 0;
    }

    #[inline]
    pub fn reset_count(&self) -> u64 {
        self.reset_count
    }

    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.rows.iter().map(|r| r.capacity() * 8).sum::<usize>()
    }
}

/// Revision-scoped cache key `(doc_revision, canonical_query_hash)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CacheKey {
    pub doc_revision: u64,
    pub canonical_query_hash: u64,
}

impl CacheKey {
    #[inline]
    pub const fn new(doc_revision: u64, canonical_query_hash: u64) -> Self {
        Self {
            doc_revision,
            canonical_query_hash,
        }
    }

    #[inline]
    fn sketch_key(self) -> u64 {
        self.canonical_query_hash ^ self.doc_revision.wrapping_mul(0x9e37_79b9_7f4a_7c15)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Segment {
    Window,
    Probation,
    Protected,
}

#[derive(Debug, Clone)]
struct CacheEntry<V> {
    value: V,
    segment: Segment,
}

/// Telemetry counters for [`AdaptiveQueryCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct AdaptiveCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub window_promotions: u64,
    pub probation_promotions: u64,
    pub lfu_admissions: u64,
    pub lfu_rejections: u64,
    pub evictions: u64,
    pub sketch_resets: u64,
    pub window_len: usize,
    pub probation_len: usize,
    pub protected_len: usize,
    pub capacity: usize,
    pub hit_ratio: f64,
    pub memory_bytes_est: usize,
}

/// Adaptive W-TinyLFU / SLRU query cache keyed by `(doc_revision, canonical_query_hash)`.
#[derive(Debug, Clone)]
pub struct AdaptiveQueryCache<V> {
    capacity: usize,
    window_cap: usize,
    probation_cap: usize,
    protected_cap: usize,
    map: HashMap<CacheKey, CacheEntry<V>>,
    /// Front = LRU victim, Back = MRU.
    window_lru: VecDeque<CacheKey>,
    probation_lru: VecDeque<CacheKey>,
    protected_lru: VecDeque<CacheKey>,
    sketch: CountMinSketch4,
    hits: u64,
    misses: u64,
    insertions: u64,
    window_promotions: u64,
    probation_promotions: u64,
    lfu_admissions: u64,
    lfu_rejections: u64,
    evictions: u64,
}

impl<V: Clone> Default for AdaptiveQueryCache<V> {
    fn default() -> Self {
        Self::new(Self::DEFAULT_CAPACITY)
    }
}

impl<V: Clone> AdaptiveQueryCache<V> {
    pub const DEFAULT_CAPACITY: usize = 256;

    pub fn new(capacity: usize) -> Self {
        let (window_cap, probation_cap, protected_cap) = Self::partition_capacities(capacity);
        Self {
            capacity,
            window_cap,
            probation_cap,
            protected_cap,
            map: HashMap::with_capacity(capacity),
            window_lru: VecDeque::with_capacity(window_cap + 1),
            probation_lru: VecDeque::with_capacity(probation_cap + 1),
            protected_lru: VecDeque::with_capacity(protected_cap + 1),
            sketch: CountMinSketch4::new(capacity),
            hits: 0,
            misses: 0,
            insertions: 0,
            window_promotions: 0,
            probation_promotions: 0,
            lfu_admissions: 0,
            lfu_rejections: 0,
            evictions: 0,
        }
    }

    fn partition_capacities(capacity: usize) -> (usize, usize, usize) {
        if capacity == 0 {
            return (0, 0, 0);
        }
        if capacity == 1 {
            return (1, 0, 0);
        }
        if capacity == 2 {
            return (1, 1, 0);
        }
        // ~20% Window, ~80% Main (split ~20% Probation / ~80% Protected)
        let window_cap = ((capacity as f64) * 0.20).round().max(1.0) as usize;
        let main_cap = capacity.saturating_sub(window_cap);
        let probation_cap = ((main_cap as f64) * 0.20).round().max(1.0) as usize;
        let protected_cap = main_cap.saturating_sub(probation_cap);
        (window_cap, probation_cap, protected_cap)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    fn remove_from_deque(q: &mut VecDeque<CacheKey>, key: CacheKey) {
        if let Some(pos) = q.iter().position(|&k| k == key) {
            q.remove(pos);
        }
    }

    /// Looks up `(doc_revision, canonical_query_hash)` updating TinyLFU sketch and SLRU segments.
    pub fn get(&mut self, doc_revision: u64, canonical_query_hash: u64) -> Option<V> {
        let key = CacheKey::new(doc_revision, canonical_query_hash);
        self.sketch.increment(key.sketch_key());

        let (val, seg) = match self.map.get(&key) {
            Some(entry) => (entry.value.clone(), entry.segment),
            None => {
                self.misses += 1;
                return None;
            }
        };

        self.hits += 1;
        match seg {
            Segment::Window => {
                Self::remove_from_deque(&mut self.window_lru, key);
                if self.protected_cap > 0 {
                    self.promote_to_protected(key);
                    self.window_promotions += 1;
                } else {
                    self.window_lru.push_back(key);
                }
            }
            Segment::Probation => {
                Self::remove_from_deque(&mut self.probation_lru, key);
                if self.protected_cap > 0 {
                    self.promote_to_protected(key);
                    self.probation_promotions += 1;
                } else {
                    self.probation_lru.push_back(key);
                }
            }
            Segment::Protected => {
                Self::remove_from_deque(&mut self.protected_lru, key);
                self.protected_lru.push_back(key);
            }
        }
        Some(val)
    }

    fn promote_to_protected(&mut self, key: CacheKey) {
        if let Some(entry) = self.map.get_mut(&key) {
            entry.segment = Segment::Protected;
        }
        self.protected_lru.push_back(key);
        while self.protected_lru.len() > self.protected_cap {
            if let Some(demoted) = self.protected_lru.pop_front() {
                if self.probation_cap > 0 {
                    if let Some(entry) = self.map.get_mut(&demoted) {
                        entry.segment = Segment::Probation;
                    }
                    self.probation_lru.push_back(demoted);
                    self.trim_main();
                } else {
                    self.map.remove(&demoted);
                    self.evictions += 1;
                }
            }
        }
    }

    fn trim_main(&mut self) {
        let main_cap = self.probation_cap + self.protected_cap;
        while self.probation_lru.len() + self.protected_lru.len() > main_cap {
            if let Some(victim) = self.probation_lru.pop_front() {
                self.map.remove(&victim);
                self.evictions += 1;
            } else if let Some(victim) = self.protected_lru.pop_front() {
                self.map.remove(&victim);
                self.evictions += 1;
            } else {
                break;
            }
        }
    }

    /// Inserts `value` under `(doc_revision, canonical_query_hash)` through the Window segment,
    /// using TinyLFU admission when Window overflows into Main (Probation/Protected).
    pub fn insert(&mut self, doc_revision: u64, canonical_query_hash: u64, value: V) {
        if self.capacity == 0 {
            return;
        }
        let key = CacheKey::new(doc_revision, canonical_query_hash);
        self.sketch.increment(key.sketch_key());
        self.insertions += 1;

        if let Some(existing) = self.map.get_mut(&key) {
            existing.value = value;
            let seg = existing.segment;
            match seg {
                Segment::Window => {
                    Self::remove_from_deque(&mut self.window_lru, key);
                    self.window_lru.push_back(key);
                }
                Segment::Probation => {
                    Self::remove_from_deque(&mut self.probation_lru, key);
                    self.probation_lru.push_back(key);
                }
                Segment::Protected => {
                    Self::remove_from_deque(&mut self.protected_lru, key);
                    self.protected_lru.push_back(key);
                }
            }
            return;
        }

        // Insert new item at MRU of Window
        self.map.insert(
            key,
            CacheEntry {
                value,
                segment: Segment::Window,
            },
        );
        self.window_lru.push_back(key);

        if self.window_lru.len() <= self.window_cap {
            return;
        }

        // Window overflow: pop Window LRU candidate and run W-TinyLFU admission filter
        let Some(candidate) = self.window_lru.pop_front() else {
            return;
        };
        let main_cap = self.probation_cap + self.protected_cap;
        if main_cap == 0 {
            self.map.remove(&candidate);
            self.evictions += 1;
            return;
        }

        let main_len = self.probation_lru.len() + self.protected_lru.len();

        if main_len < main_cap {
            // Main still has spare slots -> admit directly into Probation
            if let Some(entry) = self.map.get_mut(&candidate) {
                entry.segment = Segment::Probation;
            }
            self.probation_lru.push_back(candidate);
            self.lfu_admissions += 1;
            return;
        }

        // Compare candidate frequency against Main LRU victim (Probation LRU, or Protected LRU if Probation empty)
        let victim_opt = self
            .probation_lru
            .front()
            .copied()
            .or_else(|| self.protected_lru.front().copied());

        let Some(victim) = victim_opt else {
            self.map.remove(&candidate);
            self.evictions += 1;
            return;
        };

        let cand_freq = self.sketch.estimate(candidate.sketch_key());
        let victim_freq = self.sketch.estimate(victim.sketch_key());

        if cand_freq > victim_freq {
            // Admit higher-frequency candidate, evict victim
            if self.probation_lru.front() == Some(&victim) {
                self.probation_lru.pop_front();
            } else {
                Self::remove_from_deque(&mut self.protected_lru, victim);
            }
            self.map.remove(&victim);
            if let Some(entry) = self.map.get_mut(&candidate) {
                entry.segment = Segment::Probation;
            }
            self.probation_lru.push_back(candidate);
            self.lfu_admissions += 1;
            self.evictions += 1;
        } else {
            // Reject low-frequency one-shot scan candidate -> protect hot cache entries!
            self.map.remove(&candidate);
            self.lfu_rejections += 1;
            self.evictions += 1;
        }
    }

    /// Drops all cached entries whose `doc_revision` does not match `keep_revision`.
    pub fn retain_revision(&mut self, keep_revision: u64) {
        self.map.retain(|k, _| k.doc_revision == keep_revision);
        self.window_lru.retain(|k| k.doc_revision == keep_revision);
        self.probation_lru
            .retain(|k| k.doc_revision == keep_revision);
        self.protected_lru
            .retain(|k| k.doc_revision == keep_revision);
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.window_lru.clear();
        self.probation_lru.clear();
        self.protected_lru.clear();
        self.sketch.clear();
    }

    pub fn stats(&self) -> AdaptiveCacheStats {
        let total = self.hits + self.misses;
        let hit_ratio = if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        };
        let memory_bytes_est = std::mem::size_of::<Self>()
            + self.sketch.memory_bytes()
            + self.map.capacity()
                * (std::mem::size_of::<CacheKey>() + std::mem::size_of::<CacheEntry<V>>())
            + (self.window_lru.capacity()
                + self.probation_lru.capacity()
                + self.protected_lru.capacity())
                * std::mem::size_of::<CacheKey>();

        AdaptiveCacheStats {
            hits: self.hits,
            misses: self.misses,
            insertions: self.insertions,
            window_promotions: self.window_promotions,
            probation_promotions: self.probation_promotions,
            lfu_admissions: self.lfu_admissions,
            lfu_rejections: self.lfu_rejections,
            evictions: self.evictions,
            sketch_resets: self.sketch.reset_count(),
            window_len: self.window_lru.len(),
            probation_len: self.probation_lru.len(),
            protected_len: self.protected_lru.len(),
            capacity: self.capacity,
            hit_ratio,
            memory_bytes_est,
        }
    }
}

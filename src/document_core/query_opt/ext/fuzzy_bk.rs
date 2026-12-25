//! Jamo-Space Typo-Tolerant BK-Tree & 64-Bit Myers Bit-Parallel Edit Distance.
//!
//! Provides:
//! - **64-bit Myers Bit-Parallel Levenshtein Algorithm** (`myers_edit_distance_slice`,
//!   `myers_edit_distance_chars`, `myers_edit_distance_jamo`) computing exact Levenshtein
//!   distance for patterns up to 64 units in `O(N)` bitwise operations with zero heap
//!   allocations on ASCII and Hangul Compatibility Jamo alphabets!
//!   (Transparently falls back to `O(min(M, N))`-space rolling DP when both strings exceed 64 units.)
//! - **Jamo-Space & Char-Space Edit Distance**:
//!   - `"한굴"` ↔ `"한글"`: Jamo `ㅎㅏㄴㄱㅜㄹ` ↔ `ㅎㅏㄴㄱㅡㄹ` = Jamo distance `1` (char distance `1`)
//!   - `"핞글"` ↔ `"한글"`: Jamo `ㅎㅏㄴㅎㄱㅡㄹ` ↔ `ㅎㅏㄴㄱㅡㄹ` = Jamo distance `1` (char distance `1`)
//!   - `"한글"` ↔ `"한그"`: Jamo `ㅎㅏㄴㄱㅡㄹ` ↔ `ㅎㅏㄴㄱㅡ` = Jamo distance `1`
//! - **Arena-Allocated BK-Tree (`BkTree`)** exploiting the metric triangle inequality
//!   `[d - max_dist, d + max_dist]` for sub-millisecond fuzzy search and spelling suggestions.

use crate::document_core::query_opt::planner::DocumentIndexV4;
use crate::document_core::query_opt::trie::decompose_hangul_jamo;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Hangul Compatibility Jamo block (`ㄱ..=ㅣ`, `0x3131..=0x3163`, 51 codepoints -> fits in `[u64; 64]`).
const JAMO_BLOCK_START: u32 = 0x3131;
const JAMO_BLOCK_LEN: usize = 64;

/// Zero-allocation pattern bitmask lookup table for 64-bit Myers bit-parallel Levenshtein.
struct MyersPeq {
    ascii: [u64; 128],
    jamo: [u64; JAMO_BLOCK_LEN],
    /// Overflow table for characters outside ASCII and Hangul Compatibility Jamo (at most 64 entries).
    extra: Vec<(char, u64)>,
}

impl MyersPeq {
    #[inline]
    fn build(pattern: &[char]) -> Self {
        debug_assert!(pattern.len() <= 64);
        let mut ascii = [0u64; 128];
        let mut jamo = [0u64; JAMO_BLOCK_LEN];
        let mut extra: Vec<(char, u64)> = Vec::new();

        for (i, &ch) in pattern.iter().enumerate() {
            let bit = 1u64 << i;
            let code = ch as u32;
            if code < 128 {
                ascii[code as usize] |= bit;
            } else if code >= JAMO_BLOCK_START && (code - JAMO_BLOCK_START) < JAMO_BLOCK_LEN as u32
            {
                jamo[(code - JAMO_BLOCK_START) as usize] |= bit;
            } else if let Some((_, mask)) = extra.iter_mut().find(|(c, _)| *c == ch) {
                *mask |= bit;
            } else {
                extra.push((ch, bit));
            }
        }

        Self { ascii, jamo, extra }
    }

    #[inline]
    fn get(&self, ch: char) -> u64 {
        let code = ch as u32;
        if code < 128 {
            self.ascii[code as usize]
        } else if code >= JAMO_BLOCK_START && (code - JAMO_BLOCK_START) < JAMO_BLOCK_LEN as u32 {
            self.jamo[(code - JAMO_BLOCK_START) as usize]
        } else {
            for &(c, mask) in &self.extra {
                if c == ch {
                    return mask;
                }
            }
            0
        }
    }
}

/// Core 64-bit Myers (1999) bit-parallel Levenshtein distance for `1 <= pattern.len() <= 64`.
#[inline]
fn myers_u64_core(pattern: &[char], text: &[char]) -> usize {
    let m = pattern.len();
    debug_assert!((1..=64).contains(&m));

    let peq = MyersPeq::build(pattern);
    let mut pv: u64 = !0u64;
    let mut mv: u64 = 0u64;
    let mut score: usize = m;
    let high_bit: u64 = 1u64 << (m - 1);

    for &ch in text {
        let eq = peq.get(ch);
        let xv = eq | mv;
        let xh = (((eq & pv).wrapping_add(pv)) ^ pv) | eq;

        let mut ph = mv | !(xh | pv);
        let mut mh = pv & xh;

        if (ph & high_bit) != 0 {
            score += 1;
        } else if (mh & high_bit) != 0 {
            score -= 1;
        }

        ph = (ph << 1) | 1;
        mh <<= 1;

        pv = mh | !(xv | ph);
        mv = ph & xv;
    }

    score
}

/// Space-efficient `O(min(M, N))` rolling-row Wagner-Fischer Levenshtein fallback
/// used only when BOTH slices exceed 64 units.
fn dp_levenshtein_fallback(a: &[char], b: &[char]) -> usize {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let m = short.len();
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut curr: Vec<usize> = vec![0; m + 1];

    for (j, &bc) in long.iter().enumerate() {
        curr[0] = j + 1;
        for (i, &ac) in short.iter().enumerate() {
            let cost = usize::from(ac != bc);
            let del = prev[i + 1] + 1;
            let ins = curr[i] + 1;
            let sub = prev[i] + cost;
            curr[i + 1] = del.min(ins).min(sub);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[m]
}

/// Computes exact Levenshtein edit distance between two `char` slices using
/// **64-bit Myers bit-parallel Levenshtein** whenever `min(a.len(), b.len()) <= 64`,
/// falling back seamlessly to `O(min(M, N))`-space DP for longer inputs.
pub fn myers_edit_distance_slice(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    if a == b {
        return 0;
    }
    if a.len() <= 64 {
        myers_u64_core(a, b)
    } else if b.len() <= 64 {
        myers_u64_core(b, a)
    } else {
        dp_levenshtein_fallback(a, b)
    }
}

/// Computes exact Levenshtein edit distance over Unicode scalar values (`char`s)
/// using the 64-bit Myers bit-parallel algorithm.
pub fn myers_edit_distance_chars(a: &str, b: &str) -> usize {
    if a == b {
        return 0;
    }
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    myers_edit_distance_slice(&ac, &bc)
}

/// Computes exact Levenshtein edit distance over decomposed atomic Hangul Jamo
/// (`decompose_hangul_jamo`) using the 64-bit Myers bit-parallel algorithm.
///
/// Examples:
/// - `myers_edit_distance_jamo("한굴", "한글") == 1` (`ㅜ` ↔ `ㅡ`)
/// - `myers_edit_distance_jamo("핞글", "한글") == 1` (`ㄴㅎ` ↔ `ㄴ`, 1 deletion)
/// - `myers_edit_distance_jamo("한그", "한글") == 1` (missing `ㄹ` batchim)
pub fn myers_edit_distance_jamo(a: &str, b: &str) -> usize {
    if a == b {
        return 0;
    }
    let aj: Vec<char> = decompose_hangul_jamo(a).chars().collect();
    let bj: Vec<char> = decompose_hangul_jamo(b).chars().collect();
    myers_edit_distance_slice(&aj, &bj)
}

/// Selects the metric space indexed by a [`BkTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MetricSpace {
    /// Decomposed atomic Hangul Jamo + lowercase Latin (`"한굴"` ↔ `"한글"` = 1, `"핞글"` ↔ `"한글"` = 1).
    Jamo,
    /// Lowercased Unicode scalar values (`char`).
    Char,
}

impl MetricSpace {
    /// Transforms a surface term into its metric-space key character vector.
    #[inline]
    pub fn to_key_chars(self, s: &str) -> Vec<char> {
        match self {
            Self::Jamo => decompose_hangul_jamo(s.trim()).chars().collect(),
            Self::Char => s.trim().to_lowercase().chars().collect(),
        }
    }
}

/// Vocabulary entry stored inside a [`BkTree`] node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct BkEntry {
    term: String,
    doc_freq: u32,
}

/// Arena-allocated node in a [`BkTree`].
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BkNode {
    metric_key: Vec<char>,
    entries: Vec<BkEntry>,
    /// Children sorted strictly ascending by `(edge_distance, child_idx)`.
    children: Vec<(usize, u32)>,
}

/// Ranked fuzzy match returned by [`BkTree::search`] and [`BkTree::suggest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuzzyMatch {
    /// Matched vocabulary term.
    pub term: String,
    /// Edit distance in the tree's active [`MetricSpace`].
    pub distance: usize,
    /// Exact Unicode character edit distance.
    pub char_distance: usize,
    /// Exact Hangul Jamo edit distance.
    pub jamo_distance: usize,
    /// Document frequency of `term` in the indexed corpus.
    pub doc_freq: u32,
    /// Normalized similarity score in `[0.0, 1.0]`.
    pub similarity: f64,
}

/// Telemetry returned by [`BkTree::search_with_stats`] to inspect BK-Tree triangle-inequality pruning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct BkSearchStats {
    pub nodes_visited: usize,
    pub total_nodes: usize,
    pub candidates_matched: usize,
    pub prune_ratio: f64,
}

/// Arena-allocated Burkhard-Keller Tree (`BkTree`) supporting O(log V)-pruned fuzzy search
/// and spelling suggestions over Unicode chars or decomposed Hangul Jamo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BkTree {
    space: MetricSpace,
    nodes: Vec<BkNode>,
    term_count: usize,
}

impl Default for BkTree {
    fn default() -> Self {
        Self::new_jamo()
    }
}

impl BkTree {
    /// Creates an empty [`BkTree`] in the specified [`MetricSpace`].
    pub fn new(space: MetricSpace) -> Self {
        Self {
            space,
            nodes: Vec::new(),
            term_count: 0,
        }
    }

    /// Creates an empty Hangul Jamo-space [`BkTree`] (recommended for Korean typo tolerance).
    pub fn new_jamo() -> Self {
        Self::new(MetricSpace::Jamo)
    }

    /// Creates an empty Unicode character-space [`BkTree`].
    pub fn new_char() -> Self {
        Self::new(MetricSpace::Char)
    }

    /// Builds a [`BkTree`] directly from all vocabulary terms in a [`DocumentIndexV4`].
    pub fn from_index(index: &DocumentIndexV4, space: MetricSpace) -> Self {
        let mut tree = Self::new(space);
        // Sort terms by descending doc_freq then lexicographically for deterministic,
        // well-balanced BK-Tree construction!
        let mut vocab: Vec<(&str, u32)> = index
            .token_positions
            .iter()
            .map(|(tok, postings)| (tok.as_str(), postings.len() as u32))
            .collect();
        vocab.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        for (term, df) in vocab {
            tree.insert(term, df);
        }
        tree
    }

    /// Builds a [`BkTree`] from an iterator of `(term, doc_freq)` pairs.
    pub fn from_terms<'a>(
        terms: impl IntoIterator<Item = (&'a str, u32)>,
        space: MetricSpace,
    ) -> Self {
        let mut tree = Self::new(space);
        for (term, df) in terms {
            tree.insert(term, df);
        }
        tree
    }

    #[inline]
    pub fn metric_space(&self) -> MetricSpace {
        self.space
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.term_count
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.term_count == 0
    }

    /// Inserts `term` with document frequency `doc_freq` into the BK-Tree.
    /// If `term` already exists, its `doc_freq` is updated to `max(old, doc_freq)`.
    pub fn insert(&mut self, term: &str, doc_freq: u32) {
        let norm = term.trim().to_lowercase();
        if norm.is_empty() {
            return;
        }
        let key = self.space.to_key_chars(&norm);
        if key.is_empty() {
            return;
        }

        if self.nodes.is_empty() {
            self.nodes.push(BkNode {
                metric_key: key,
                entries: vec![BkEntry {
                    term: norm,
                    doc_freq,
                }],
                children: Vec::new(),
            });
            self.term_count = 1;
            return;
        }

        let mut cur = 0usize;
        loop {
            let d = myers_edit_distance_slice(&key, &self.nodes[cur].metric_key);
            if d == 0 {
                let entries = &mut self.nodes[cur].entries;
                if let Some(existing) = entries.iter_mut().find(|e| e.term == norm) {
                    existing.doc_freq = existing.doc_freq.max(doc_freq);
                } else {
                    entries.push(BkEntry {
                        term: norm,
                        doc_freq,
                    });
                    self.term_count += 1;
                }
                return;
            }

            match self.nodes[cur]
                .children
                .binary_search_by_key(&d, |&(edge_d, _)| edge_d)
            {
                Ok(slot) => {
                    cur = self.nodes[cur].children[slot].1 as usize;
                }
                Err(insert_pos) => {
                    let new_id = self.nodes.len() as u32;
                    self.nodes.push(BkNode {
                        metric_key: key,
                        entries: vec![BkEntry {
                            term: norm,
                            doc_freq,
                        }],
                        children: Vec::new(),
                    });
                    self.nodes[cur].children.insert(insert_pos, (d, new_id));
                    self.term_count += 1;
                    return;
                }
            }
        }
    }

    /// Searches all indexed terms within edit distance `<= max_dist` of `query`,
    /// returning results sorted by `(distance ASC, doc_freq DESC, term ASC)`.
    pub fn search(&self, query: &str, max_dist: usize) -> Vec<FuzzyMatch> {
        self.search_with_stats(query, max_dist).0
    }

    /// Searches all indexed terms within edit distance `<= max_dist` and returns both
    /// ranked matches and triangle-inequality pruning telemetry.
    pub fn search_with_stats(
        &self,
        query: &str,
        max_dist: usize,
    ) -> (Vec<FuzzyMatch>, BkSearchStats) {
        let trimmed = query.trim();
        let total_nodes = self.nodes.len();
        if trimmed.is_empty() || self.nodes.is_empty() {
            return (
                Vec::new(),
                BkSearchStats {
                    nodes_visited: 0,
                    total_nodes,
                    candidates_matched: 0,
                    prune_ratio: if total_nodes == 0 { 0.0 } else { 1.0 },
                },
            );
        }

        let q_lower = trimmed.to_lowercase();
        let q_key = self.space.to_key_chars(&q_lower);
        let q_chars: Vec<char> = q_lower.chars().collect();
        let q_jamo: Vec<char> = decompose_hangul_jamo(&q_lower).chars().collect();

        let mut stack = vec![0usize];
        let mut visited = 0usize;
        let mut matches: Vec<FuzzyMatch> = Vec::new();

        while let Some(nid) = stack.pop() {
            visited += 1;
            let node = &self.nodes[nid];
            let d = myers_edit_distance_slice(&q_key, &node.metric_key);

            if d <= max_dist {
                let denom = q_key.len().max(node.metric_key.len()).max(1) as f64;
                let similarity = (1.0 - (d as f64 / denom)).clamp(0.0, 1.0);

                for entry in &node.entries {
                    let (char_distance, jamo_distance) = match self.space {
                        MetricSpace::Jamo => {
                            let tc: Vec<char> = entry.term.chars().collect();
                            (myers_edit_distance_slice(&q_chars, &tc), d)
                        }
                        MetricSpace::Char => {
                            let tj: Vec<char> =
                                decompose_hangul_jamo(&entry.term).chars().collect();
                            (d, myers_edit_distance_slice(&q_jamo, &tj))
                        }
                    };
                    matches.push(FuzzyMatch {
                        term: entry.term.clone(),
                        distance: d,
                        char_distance,
                        jamo_distance,
                        doc_freq: entry.doc_freq,
                        similarity,
                    });
                }
            }

            let lo = d.saturating_sub(max_dist);
            let hi = d.saturating_add(max_dist);
            // Children are sorted ascending by edge distance: binary-search start of [lo..=hi]!
            let start = node.children.partition_point(|&(ed, _)| ed < lo);
            for &(ed, child_idx) in &node.children[start..] {
                if ed > hi {
                    break;
                }
                stack.push(child_idx as usize);
            }
        }

        matches.sort_by(|a, b| {
            a.distance
                .cmp(&b.distance)
                .then_with(|| b.doc_freq.cmp(&a.doc_freq))
                .then_with(|| a.char_distance.cmp(&b.char_distance))
                .then_with(|| a.term.cmp(&b.term))
        });

        let prune_ratio = if total_nodes == 0 {
            0.0
        } else {
            1.0 - (visited as f64 / total_nodes as f64)
        };
        let stats = BkSearchStats {
            nodes_visited: visited,
            total_nodes,
            candidates_matched: matches.len(),
            prune_ratio,
        };
        (matches, stats)
    }

    /// Returns up to `limit` spelling suggestions for `query` within `max_dist` edits.
    pub fn suggest(&self, query: &str, max_dist: usize, limit: usize) -> Vec<FuzzyMatch> {
        if limit == 0 {
            return Vec::new();
        }
        let mut results = self.search(query, max_dist);
        results.truncate(limit);
        results
    }

    /// Builds a quick `did_you_mean` hint from a static list of candidate identifiers/keywords
    /// using 64-bit Myers bit-parallel edit distance.
    pub fn did_you_mean<'a>(
        input: &str,
        candidates: &'a [&'a str],
        max_dist: usize,
    ) -> Option<&'a str> {
        let norm = input.trim().to_lowercase();
        if norm.is_empty() {
            return None;
        }
        let in_chars: Vec<char> = norm.chars().collect();
        let mut best: Option<(usize, &'a str)> = None;
        for &cand in candidates {
            let cand_chars: Vec<char> = cand.to_lowercase().chars().collect();
            let d = myers_edit_distance_slice(&in_chars, &cand_chars);
            if d <= max_dist {
                let replace = match best {
                    None => true,
                    Some((bd, bc)) => d < bd || (d == bd && cand < bc),
                };
                if replace {
                    best = Some((d, cand));
                }
            }
        }
        best.map(|(_, c)| c)
    }

    /// Collects all `(term, doc_freq)` entries stored in this BK-Tree.
    pub fn terms_map(&self) -> HashMap<String, u32> {
        let mut out = HashMap::with_capacity(self.term_count);
        for node in &self.nodes {
            for entry in &node.entries {
                out.insert(entry.term.clone(), entry.doc_freq);
            }
        }
        out
    }
}

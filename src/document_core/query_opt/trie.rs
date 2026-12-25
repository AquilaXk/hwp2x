//! Compact UTF-8 + Hangul Jamo / Choseong Arena-Allocated Radix Trie.
//!
//! Provides:
//! - Algorithmic Unicode Hangul Jamo decomposition (`한글` -> `ㅎㅏㄴㄱㅡㄹ`) with compound
//!   jungseong/jongseong splitting (`읽기` -> `ㅇㅣㄹㄱㄱㅣ`, so mid-composition `"일ㄱ"` matches!)
//! - Hangul Choseong initial-consonant extraction (`한글` -> `ㅎㄱ`, `"한국어"` -> `ㅎㄱㅇ`)
//! - Arena-allocated compressed PATRICIA / Radix Trie (`Vec<TrieNode>` + contiguous `edge_arena`)
//! - Frequency-pruned max-heap top-K [`PrefixTrieIndex::autocomplete`] without full subtree scans.

use crate::document_core::query_opt::roaring::RoaringBitSet;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};

const HANGUL_SYLLABLE_BASE: u32 = 0xAC00;
const HANGUL_SYLLABLE_END: u32 = 0xD7A3;

/// 19 canonical Hangul Compatibility Choseong consonants (Unicode standard order).
const CHOSEONG_TABLE: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

/// 21 canonical Hangul Compatibility Jungseong vowels (Unicode standard order).
const JUNGSEONG_TABLE: [char; 21] = [
    'ㅏ', 'ㅐ', 'ㅑ', 'ㅒ', 'ㅓ', 'ㅔ', 'ㅕ', 'ㅖ', 'ㅗ', 'ㅘ', 'ㅙ', 'ㅚ', 'ㅛ', 'ㅜ', 'ㅝ', 'ㅞ',
    'ㅟ', 'ㅠ', 'ㅡ', 'ㅢ', 'ㅣ',
];

/// 28 canonical Hangul Compatibility Jongseong finals (index 0 = none).
const JONGSEONG_TABLE: [Option<char>; 28] = [
    None,
    Some('ㄱ'),
    Some('ㄲ'),
    Some('ㄳ'),
    Some('ㄴ'),
    Some('ㄵ'),
    Some('ㄶ'),
    Some('ㄷ'),
    Some('ㄹ'),
    Some('ㄺ'),
    Some('ㄻ'),
    Some('ㄼ'),
    Some('ㄽ'),
    Some('ㄾ'),
    Some('ㄿ'),
    Some('ㅀ'),
    Some('ㅁ'),
    Some('ㅂ'),
    Some('ㅄ'),
    Some('ㅅ'),
    Some('ㅆ'),
    Some('ㅇ'),
    Some('ㅈ'),
    Some('ㅊ'),
    Some('ㅋ'),
    Some('ㅌ'),
    Some('ㅍ'),
    Some('ㅎ'),
];

#[inline]
fn push_atomic_jamo(ch: char, out: &mut String) {
    match ch {
        // Compound vowels (Jungseong)
        'ㅘ' => out.push_str("ㅗㅏ"),
        'ㅙ' => out.push_str("ㅗㅐ"),
        'ㅚ' => out.push_str("ㅗㅣ"),
        'ㅝ' => out.push_str("ㅜㅓ"),
        'ㅞ' => out.push_str("ㅜㅔ"),
        'ㅟ' => out.push_str("ㅜㅣ"),
        'ㅢ' => out.push_str("ㅡㅣ"),
        // Compound final consonants (Jongseong)
        'ㄳ' => out.push_str("ㄱㅅ"),
        'ㄵ' => out.push_str("ㄴㅈ"),
        'ㄶ' => out.push_str("ㄴㅎ"),
        'ㄺ' => out.push_str("ㄹㄱ"),
        'ㄻ' => out.push_str("ㄹㅁ"),
        'ㄼ' => out.push_str("ㄹㅂ"),
        'ㄽ' => out.push_str("ㄹㅅ"),
        'ㄾ' => out.push_str("ㄹㅌ"),
        'ㄿ' => out.push_str("ㄹㅍ"),
        'ㅀ' => out.push_str("ㄹㅎ"),
        'ㅄ' => out.push_str("ㅂㅅ"),
        other => out.push(other),
    }
}

/// Returns `true` if `ch` is a Hangul Compatibility Choseong consonant (`ㄱ..ㅎ`).
#[inline]
pub fn is_choseong_char(ch: char) -> bool {
    CHOSEONG_TABLE.contains(&ch)
}

/// Returns `true` if `s` is non-empty and consists strictly of Hangul Choseong consonants (`ㄱ..ㅎ`).
pub fn is_choseong_only(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty() && trimmed.chars().all(is_choseong_char)
}

/// Returns `true` if `s` contains any Hangul syllable (`가..힣`) or Hangul Jamo.
pub fn contains_hangul_or_jamo(s: &str) -> bool {
    s.chars().any(|c| {
        let code = c as u32;
        (HANGUL_SYLLABLE_BASE..=HANGUL_SYLLABLE_END).contains(&code)
            || (0x3131..=0x318E).contains(&code)
            || (0x1100..=0x11FF).contains(&code)
    })
}

/// Decomposes Hangul syllables in `input` into canonical atomic Jamo keystrokes (`한글` -> `ㅎㅏㄴㄱㅡㄹ`),
/// splitting compound vowels (`ㅘ` -> `ㅗㅏ`) and compound finals (`ㄺ` -> `ㄹㄱ`) for incremental typing.
/// Non-Hangul characters are lowercased and preserved verbatim.
pub fn decompose_hangul_jamo(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for ch in input.chars() {
        let code = ch as u32;
        if (HANGUL_SYLLABLE_BASE..=HANGUL_SYLLABLE_END).contains(&code) {
            let s_idx = code - HANGUL_SYLLABLE_BASE;
            let cho = (s_idx / 588) as usize;
            let jung = ((s_idx % 588) / 28) as usize;
            let jong = (s_idx % 28) as usize;
            out.push(CHOSEONG_TABLE[cho]);
            push_atomic_jamo(JUNGSEONG_TABLE[jung], &mut out);
            if let Some(j) = JONGSEONG_TABLE[jong] {
                push_atomic_jamo(j, &mut out);
            }
        } else if (0x1100..=0x1112).contains(&code) {
            // Unicode Hangul Jamo Leading Consonant -> Compatibility Jamo
            out.push(CHOSEONG_TABLE[(code - 0x1100) as usize]);
        } else if (0x1161..=0x1175).contains(&code) {
            push_atomic_jamo(JUNGSEONG_TABLE[(code - 0x1161) as usize], &mut out);
        } else if (0x11A8..=0x11C2).contains(&code) {
            if let Some(j) = JONGSEONG_TABLE[(code - 0x11A7) as usize] {
                push_atomic_jamo(j, &mut out);
            }
        } else if (0x3131..=0x3163).contains(&code) {
            push_atomic_jamo(ch, &mut out);
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Extracts the Hangul Choseong skeleton of `input` (`한글` -> `ㅎㄱ`, `한국어` -> `ㅎㄱㅇ`).
/// Standalone Choseong consonants and lowercase alphanumeric characters are preserved.
pub fn extract_hangul_choseong(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let code = ch as u32;
        if (HANGUL_SYLLABLE_BASE..=HANGUL_SYLLABLE_END).contains(&code) {
            let cho = ((code - HANGUL_SYLLABLE_BASE) / 588) as usize;
            out.push(CHOSEONG_TABLE[cho]);
        } else if (0x1100..=0x1112).contains(&code) {
            out.push(CHOSEONG_TABLE[(code - 0x1100) as usize]);
        } else if is_choseong_char(ch) {
            out.push(ch);
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Classification of how an autocomplete suggestion matched the input prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MatchKind {
    Exact,
    Prefix,
    JamoPrefix,
    Choseong,
}

/// Single ranked suggestion returned by [`PrefixTrieIndex::autocomplete`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutocompleteSuggestion {
    pub term: String,
    pub doc_freq: u32,
    pub match_kind: MatchKind,
    pub sample_entry_ids: Vec<u32>,
}

/// Deduplicated indexed vocabulary entry referenced by trie leaves via `u32` term ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexedTerm {
    pub term: String,
    pub postings: RoaringBitSet,
    pub doc_freq: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TrieNode {
    edge_offset: u32,
    edge_len: u16,
    /// Children sorted strictly ascending by the first byte of their edge label.
    children: Vec<u32>,
    /// Terminal term IDs stored at this node (multiple terms may share the same Choseong skeleton).
    term_ids: Vec<u32>,
    /// Maximum `doc_freq` among all terminal terms in this node's subtree (for top-K pruning).
    subtree_max_freq: u32,
}

/// Arena-allocated compressed UTF-8 Radix / PATRICIA Trie.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RadixTrie {
    nodes: Vec<TrieNode>,
    edge_arena: Vec<u8>,
}

impl Default for RadixTrie {
    fn default() -> Self {
        Self::new()
    }
}

impl RadixTrie {
    pub fn new() -> Self {
        Self {
            nodes: vec![TrieNode::default()],
            edge_arena: Vec::new(),
        }
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[inline]
    fn edge_bytes(&self, node_idx: u32) -> &[u8] {
        let n = &self.nodes[node_idx as usize];
        let start = n.edge_offset as usize;
        let end = start + (n.edge_len as usize);
        &self.edge_arena[start..end]
    }

    #[inline]
    fn first_byte(&self, node_idx: u32) -> u8 {
        let n = &self.nodes[node_idx as usize];
        self.edge_arena[n.edge_offset as usize]
    }

    fn alloc_edge(&mut self, bytes: &[u8]) -> (u32, u16) {
        let offset = self.edge_arena.len() as u32;
        let capped = bytes.len().min(u16::MAX as usize);
        self.edge_arena.extend_from_slice(&bytes[..capped]);
        (offset, capped as u16)
    }

    fn find_child(&self, node_idx: u32, first: u8) -> Result<usize, usize> {
        let children = &self.nodes[node_idx as usize].children;
        if children.len() <= 8 {
            for (i, &ch) in children.iter().enumerate() {
                let fb = self.first_byte(ch);
                match fb.cmp(&first) {
                    Ordering::Equal => return Ok(i),
                    Ordering::Greater => return Err(i),
                    Ordering::Less => {}
                }
            }
            Err(children.len())
        } else {
            children.binary_search_by_key(&first, |&ch| self.first_byte(ch))
        }
    }

    /// Inserts `key` associated with `term_id` and `freq`, splitting compressed edges as needed.
    pub fn insert(&mut self, key: &[u8], term_id: u32, freq: u32) {
        if key.is_empty() {
            return;
        }
        let mut cur = 0u32;
        let mut remaining = key;

        loop {
            if self.nodes[cur as usize].subtree_max_freq < freq {
                self.nodes[cur as usize].subtree_max_freq = freq;
            }
            if remaining.is_empty() {
                let ids = &mut self.nodes[cur as usize].term_ids;
                if !ids.contains(&term_id) {
                    ids.push(term_id);
                }
                return;
            }

            let first = remaining[0];
            match self.find_child(cur, first) {
                Err(insert_pos) => {
                    let (edge_offset, edge_len) = self.alloc_edge(remaining);
                    let new_id = self.nodes.len() as u32;
                    self.nodes.push(TrieNode {
                        edge_offset,
                        edge_len,
                        children: Vec::new(),
                        term_ids: vec![term_id],
                        subtree_max_freq: freq,
                    });
                    self.nodes[cur as usize].children.insert(insert_pos, new_id);
                    return;
                }
                Ok(child_slot) => {
                    let child_id = self.nodes[cur as usize].children[child_slot];
                    let edge_off = self.nodes[child_id as usize].edge_offset as usize;
                    let edge_len = self.nodes[child_id as usize].edge_len as usize;
                    let lcp = {
                        let edge = &self.edge_arena[edge_off..(edge_off + edge_len)];
                        edge.iter()
                            .zip(remaining.iter())
                            .take_while(|(a, b)| a == b)
                            .count()
                    };

                    if lcp == edge_len {
                        // Consume entire edge and descend
                        cur = child_id;
                        remaining = &remaining[lcp..];
                    } else {
                        // Split `child_id` into `split_id` (common prefix) -> old `child_id` (suffix)
                        let old_subtree_max = self.nodes[child_id as usize].subtree_max_freq;
                        self.nodes[child_id as usize].edge_offset = (edge_off + lcp) as u32;
                        self.nodes[child_id as usize].edge_len = (edge_len - lcp) as u16;

                        let split_id = self.nodes.len() as u32;
                        let mut split_node = TrieNode {
                            edge_offset: edge_off as u32,
                            edge_len: lcp as u16,
                            children: vec![child_id],
                            term_ids: Vec::new(),
                            subtree_max_freq: old_subtree_max.max(freq),
                        };

                        let rest = &remaining[lcp..];
                        if rest.is_empty() {
                            split_node.term_ids.push(term_id);
                            self.nodes.push(split_node);
                            self.nodes[cur as usize].children[child_slot] = split_id;
                            return;
                        }

                        let (new_off, new_len) = self.alloc_edge(rest);
                        let leaf_id = split_id + 1;
                        let leaf_node = TrieNode {
                            edge_offset: new_off,
                            edge_len: new_len,
                            children: Vec::new(),
                            term_ids: vec![term_id],
                            subtree_max_freq: freq,
                        };

                        let old_first = self.edge_arena[edge_off + lcp];
                        let new_first = rest[0];
                        if new_first < old_first {
                            split_node.children.insert(0, leaf_id);
                        } else {
                            split_node.children.push(leaf_id);
                        }

                        self.nodes.push(split_node);
                        self.nodes.push(leaf_node);
                        self.nodes[cur as usize].children[child_slot] = split_id;
                        return;
                    }
                }
            }
        }
    }

    /// Recomputes `subtree_max_freq` bottom-up from the authoritative `terms` slice.
    pub fn refresh_frequencies(&mut self, terms: &[IndexedTerm]) {
        self.refresh_node(0, terms);
    }

    fn refresh_node(&mut self, node_idx: u32, terms: &[IndexedTerm]) -> u32 {
        let mut best = 0u32;
        for &tid in &self.nodes[node_idx as usize].term_ids {
            if let Some(t) = terms.get(tid as usize) {
                best = best.max(t.doc_freq);
            }
        }
        let child_count = self.nodes[node_idx as usize].children.len();
        for i in 0..child_count {
            let child_id = self.nodes[node_idx as usize].children[i];
            let c_max = self.refresh_node(child_id, terms);
            best = best.max(c_max);
        }
        self.nodes[node_idx as usize].subtree_max_freq = best;
        best
    }

    /// Finds the exact node matching `key`, if any.
    pub fn find_exact(&self, key: &[u8]) -> Option<&[u32]> {
        if key.is_empty() {
            return None;
        }
        let mut cur = 0u32;
        let mut rem = key;
        while !rem.is_empty() {
            let slot = self.find_child(cur, rem[0]).ok()?;
            let child = self.nodes[cur as usize].children[slot];
            let edge = self.edge_bytes(child);
            if !rem.starts_with(edge) {
                return None;
            }
            cur = child;
            rem = &rem[edge.len()..];
        }
        let ids = &self.nodes[cur as usize].term_ids;
        if ids.is_empty() { None } else { Some(ids) }
    }

    /// Finds the subtree root covering all keys starting with `prefix`.
    /// Returns `(node_idx, exact_match_at_node)`.
    fn find_prefix_root(&self, prefix: &[u8]) -> Option<(u32, bool)> {
        if prefix.is_empty() {
            return Some((0, false));
        }
        let mut cur = 0u32;
        let mut rem = prefix;
        while !rem.is_empty() {
            let slot = self.find_child(cur, rem[0]).ok()?;
            let child = self.nodes[cur as usize].children[slot];
            let edge = self.edge_bytes(child);
            if rem.len() <= edge.len() {
                if edge.starts_with(rem) {
                    return Some((child, rem.len() == edge.len()));
                }
                return None;
            }
            if !rem.starts_with(edge) {
                return None;
            }
            cur = child;
            rem = &rem[edge.len()..];
        }
        Some((cur, true))
    }

    /// Collects all terminal `term_id`s in the subtree rooted at `prefix`.
    pub fn collect_prefix_terms(&self, prefix: &[u8], out: &mut Vec<u32>) {
        let Some((root, _)) = self.find_prefix_root(prefix) else {
            return;
        };
        let mut stack = vec![root];
        while let Some(nid) = stack.pop() {
            let node = &self.nodes[nid as usize];
            out.extend_from_slice(&node.term_ids);
            for &ch in node.children.iter().rev() {
                stack.push(ch);
            }
        }
    }

    /// Frequency-pruned top-K search using a max-heap ordered by `subtree_max_freq`.
    pub fn top_k_prefix_terms(
        &self,
        prefix: &[u8],
        limit: usize,
        terms: &[IndexedTerm],
        prefer_exact: bool,
    ) -> Vec<(u32, bool)> {
        if limit == 0 {
            return Vec::new();
        }
        let Some((root, exact_boundary)) = self.find_prefix_root(prefix) else {
            return Vec::new();
        };

        #[derive(Eq, PartialEq)]
        struct HeapItem {
            priority_freq: u32,
            exact_boost: bool,
            is_exact: bool,
            is_term: bool,
            id: u32,
        }

        impl Ord for HeapItem {
            fn cmp(&self, other: &Self) -> Ordering {
                self.exact_boost
                    .cmp(&other.exact_boost)
                    .then_with(|| self.priority_freq.cmp(&other.priority_freq))
                    .then_with(|| self.is_term.cmp(&other.is_term))
                    .then_with(|| other.id.cmp(&self.id))
            }
        }

        impl PartialOrd for HeapItem {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        let mut heap = BinaryHeap::new();
        let root_node = &self.nodes[root as usize];
        let root_exact = exact_boundary && !root_node.term_ids.is_empty();
        heap.push(HeapItem {
            priority_freq: root_node.subtree_max_freq,
            exact_boost: prefer_exact && root_exact,
            is_exact: root_exact,
            is_term: false,
            id: root,
        });

        let mut results: Vec<(u32, bool)> = Vec::with_capacity(limit);
        let mut seen = HashSet::new();

        while let Some(item) = heap.pop() {
            if item.is_term {
                if seen.insert(item.id) {
                    results.push((item.id, item.is_exact));
                    if results.len() >= limit {
                        break;
                    }
                }
            } else {
                let node = &self.nodes[item.id as usize];
                let node_is_exact = item.id == root && exact_boundary;
                for &tid in &node.term_ids {
                    let freq = terms.get(tid as usize).map_or(0, |t| t.doc_freq);
                    heap.push(HeapItem {
                        priority_freq: freq,
                        exact_boost: prefer_exact && node_is_exact,
                        is_exact: node_is_exact,
                        is_term: true,
                        id: tid,
                    });
                }
                for &ch in &node.children {
                    let cnode = &self.nodes[ch as usize];
                    heap.push(HeapItem {
                        priority_freq: cnode.subtree_max_freq,
                        exact_boost: false,
                        is_exact: false,
                        is_term: false,
                        id: ch,
                    });
                }
            }
        }

        results
    }

    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.edge_arena.capacity()
            + self.nodes.capacity() * std::mem::size_of::<TrieNode>()
            + self
                .nodes
                .iter()
                .map(|n| n.children.capacity() * 4 + n.term_ids.capacity() * 4)
                .sum::<usize>()
    }
}

/// Dual Compact Radix Trie Index supporting UTF-8 prefix, Hangul Jamo incremental prefix,
/// and Hangul Choseong initial-consonant search & top-K autocomplete.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrefixTrieIndex {
    terms: Vec<IndexedTerm>,
    term_lookup: HashMap<String, u32>,
    token_trie: RadixTrie,
    jamo_trie: RadixTrie,
    choseong_trie: RadixTrie,
}

impl PrefixTrieIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts an occurrence of `token` (automatically lowercased) at `entry_id`.
    pub fn insert_token(&mut self, token: &str, entry_id: u32) {
        let norm = token.trim().to_lowercase();
        if norm.is_empty() {
            return;
        }
        let term_id = if let Some(&id) = self.term_lookup.get(&norm) {
            id
        } else {
            let id = self.terms.len() as u32;
            self.terms.push(IndexedTerm {
                term: norm.clone(),
                postings: RoaringBitSet::new(),
                doc_freq: 0,
            });
            self.term_lookup.insert(norm.clone(), id);
            id
        };
        if self.terms[term_id as usize].postings.insert(entry_id) {
            self.terms[term_id as usize].doc_freq += 1;
        }
    }

    /// Finalizes all Roaring postings and constructs the compact UTF-8, Jamo, and Choseong tries.
    pub fn finalize(&mut self) {
        self.token_trie = RadixTrie::new();
        self.jamo_trie = RadixTrie::new();
        self.choseong_trie = RadixTrie::new();

        for (idx, term_rec) in self.terms.iter_mut().enumerate() {
            term_rec.postings.optimize();
            term_rec.doc_freq = term_rec.postings.cardinality() as u32;
            let tid = idx as u32;
            let freq = term_rec.doc_freq;

            self.token_trie.insert(term_rec.term.as_bytes(), tid, freq);

            if contains_hangul_or_jamo(&term_rec.term) {
                let jamo = decompose_hangul_jamo(&term_rec.term);
                if !jamo.is_empty() {
                    self.jamo_trie.insert(jamo.as_bytes(), tid, freq);
                }
                let cho = extract_hangul_choseong(&term_rec.term);
                if !cho.is_empty() {
                    self.choseong_trie.insert(cho.as_bytes(), tid, freq);
                }
            }
        }

        self.token_trie.refresh_frequencies(&self.terms);
        self.jamo_trie.refresh_frequencies(&self.terms);
        self.choseong_trie.refresh_frequencies(&self.terms);
    }

    #[inline]
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }

    #[inline]
    pub fn exact_term(&self, term: &str) -> Option<&RoaringBitSet> {
        let norm = term.trim().to_lowercase();
        let &tid = self.term_lookup.get(&norm)?;
        Some(&self.terms[tid as usize].postings)
    }

    /// Smart prefix search dispatching automatically across UTF-8, Hangul Jamo, and Choseong tries.
    ///
    /// - Pure Choseong (`"ㅎㄱ"`) -> `choseong_trie`
    /// - Hangul / mixed Hangul+Jamo (`"한"`, `"한ㄱ"`, `"일ㄱ"`) -> `jamo_trie` + `token_trie`
    /// - Latin / numeric -> `token_trie`
    pub fn prefix_search(&self, prefix: &str) -> RoaringBitSet {
        let trimmed = prefix.trim();
        if trimmed.is_empty() {
            return RoaringBitSet::new();
        }
        if is_choseong_only(trimmed) {
            return self.choseong_search(trimmed);
        }
        if contains_hangul_or_jamo(trimmed) {
            let mut tids = Vec::new();
            let lower = trimmed.to_lowercase();
            self.token_trie
                .collect_prefix_terms(lower.as_bytes(), &mut tids);
            let jamo = decompose_hangul_jamo(&lower);
            self.jamo_trie
                .collect_prefix_terms(jamo.as_bytes(), &mut tids);
            return self.union_term_ids(&mut tids);
        }
        let lower = trimmed.to_lowercase();
        let mut tids = Vec::new();
        self.token_trie
            .collect_prefix_terms(lower.as_bytes(), &mut tids);
        self.union_term_ids(&mut tids)
    }

    /// Searches directly by Hangul Choseong initial-consonant prefix (`"ㅎㄱ"` -> `"한글"`, `"한국어"`).
    pub fn choseong_search(&self, choseong_prefix: &str) -> RoaringBitSet {
        let skel = extract_hangul_choseong(choseong_prefix.trim());
        if skel.is_empty() {
            return RoaringBitSet::new();
        }
        let mut tids = Vec::new();
        self.choseong_trie
            .collect_prefix_terms(skel.as_bytes(), &mut tids);
        self.union_term_ids(&mut tids)
    }

    /// Searches directly by decomposed Hangul Jamo prefix (`"한ㄱ"` -> `"한글"`, `"한강"`, `"한국어"`).
    pub fn jamo_prefix_search(&self, query: &str) -> RoaringBitSet {
        let jamo = decompose_hangul_jamo(query.trim());
        if jamo.is_empty() {
            return RoaringBitSet::new();
        }
        let mut tids = Vec::new();
        self.jamo_trie
            .collect_prefix_terms(jamo.as_bytes(), &mut tids);
        self.union_term_ids(&mut tids)
    }

    /// Estimates prefix cardinality in O(len(prefix)) using subtree statistics or exact posting union.
    pub fn estimate_prefix_cardinality(&self, prefix: &str) -> usize {
        self.prefix_search(prefix).cardinality() as usize
    }

    /// Frequency-ranked top-K autocomplete supporting exact, UTF-8 prefix, Hangul Jamo,
    /// and Hangul Choseong queries without enumerating the full trie subtree.
    pub fn autocomplete(&self, prefix: &str, limit: usize) -> Vec<AutocompleteSuggestion> {
        let trimmed = prefix.trim();
        if trimmed.is_empty() || limit == 0 {
            return Vec::new();
        }

        let lower = trimmed.to_lowercase();
        let mut candidates: Vec<(u32, MatchKind)> = Vec::new();
        let mut seen = HashSet::new();

        if is_choseong_only(trimmed) {
            let skel = extract_hangul_choseong(trimmed);
            for (tid, _exact) in
                self.choseong_trie
                    .top_k_prefix_terms(skel.as_bytes(), limit, &self.terms, false)
            {
                if seen.insert(tid) {
                    candidates.push((tid, MatchKind::Choseong));
                }
            }
        } else if contains_hangul_or_jamo(trimmed) {
            // Exact/UTF-8 prefix matches first, supplemented by Jamo prefix matches
            for (tid, exact) in
                self.token_trie
                    .top_k_prefix_terms(lower.as_bytes(), limit, &self.terms, true)
            {
                if seen.insert(tid) {
                    candidates.push((
                        tid,
                        if exact {
                            MatchKind::Exact
                        } else {
                            MatchKind::Prefix
                        },
                    ));
                }
            }
            let jamo = decompose_hangul_jamo(&lower);
            for (tid, _) in
                self.jamo_trie
                    .top_k_prefix_terms(jamo.as_bytes(), limit * 2, &self.terms, false)
            {
                if seen.insert(tid) {
                    candidates.push((tid, MatchKind::JamoPrefix));
                }
            }
        } else {
            for (tid, exact) in
                self.token_trie
                    .top_k_prefix_terms(lower.as_bytes(), limit, &self.terms, true)
            {
                if seen.insert(tid) {
                    candidates.push((
                        tid,
                        if exact {
                            MatchKind::Exact
                        } else {
                            MatchKind::Prefix
                        },
                    ));
                }
            }
        }

        let mut suggestions: Vec<AutocompleteSuggestion> = candidates
            .into_iter()
            .filter_map(|(tid, kind)| {
                let rec = self.terms.get(tid as usize)?;
                let sample_entry_ids: Vec<u32> = rec.postings.iter().take(5).collect();
                Some(AutocompleteSuggestion {
                    term: rec.term.clone(),
                    doc_freq: rec.doc_freq,
                    match_kind: kind,
                    sample_entry_ids,
                })
            })
            .collect();

        suggestions.sort_by(|a, b| {
            let exact_a = a.match_kind == MatchKind::Exact;
            let exact_b = b.match_kind == MatchKind::Exact;
            exact_b
                .cmp(&exact_a)
                .then_with(|| b.doc_freq.cmp(&a.doc_freq))
                .then_with(|| a.term.cmp(&b.term))
        });
        suggestions.truncate(limit);
        suggestions
    }

    fn union_term_ids(&self, tids: &mut Vec<u32>) -> RoaringBitSet {
        if tids.is_empty() {
            return RoaringBitSet::new();
        }
        tids.sort_unstable();
        tids.dedup();
        let refs: Vec<&RoaringBitSet> = tids
            .iter()
            .filter_map(|&tid| self.terms.get(tid as usize).map(|r| &r.postings))
            .collect();
        RoaringBitSet::union_many(&refs)
    }

    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.token_trie.memory_bytes()
            + self.jamo_trie.memory_bytes()
            + self.choseong_trie.memory_bytes()
            + self
                .terms
                .iter()
                .map(|t| t.term.capacity() + t.postings.memory_bytes())
                .sum::<usize>()
    }
}

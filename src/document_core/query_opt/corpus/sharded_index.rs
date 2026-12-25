//! Sharded Roaring Inverted Index with Delta-Varint Positional Postings,
//! Dual-Field Korean Morphological + Hangul Choseong Indexing, Incremental
//! Mutations with Background-Free Compaction, and Zero-Copy `H2CI` Persistence.

use crate::document_core::query_opt::corpus::{
    CorpusDocFormat, CorpusDocId, CorpusDocMeta, CorpusField, CorpusStats, FIELD_COUNT,
};
use crate::document_core::query_opt::ext::fuzzy_bk::{BkTree, FuzzyMatch, MetricSpace};
use crate::document_core::query_opt::ext::korean_analyzer::KoreanAnalyzer;
use crate::document_core::query_opt::ext::snapshot_codec::crc32_ieee;
use crate::document_core::query_opt::roaring::{BITMAP_WORDS, ContainerKind, RoaringBitSet, Run16};
use crate::document_core::query_opt::trie::{extract_hangul_choseong, is_choseong_char};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;

/// Maximum documents stored per compressed [`PostingBlock`].
/// Chosen at `16` so even medium-sized sharded corpora form multiple blocks per
/// shard, enabling Block-Max WAND early-termination pruning without excessive metadata.
pub const POSTING_BLOCK_SIZE: usize = 16;

/// 4-byte magic header identifying Corpus Index binary persistence files (`H2CI`).
pub const H2CI_MAGIC: &[u8; 4] = b"H2CI";

/// Current `H2CI` binary schema version.
pub const H2CI_VERSION: u16 = 1;

/// Fixed `H2CI` header byte length.
pub const H2CI_HEADER_LEN: usize = 32;

/// Fixed byte length of a single shard directory entry in `H2CI`.
const H2CI_SHARD_DIR_ENTRY_LEN: usize = 24;

const ROARING_TAG_ARRAY: u8 = 0;
const ROARING_TAG_BITMAP: u8 = 1;
const ROARING_TAG_RUN: u8 = 2;

// ============================================================================
// 1. LEB128 Varint & Delta-Varint Codec + Field/Position Packing
// ============================================================================

/// Encodes an unsigned 32-bit integer into compact LEB128 varint bytes (`1..=5` bytes).
#[inline]
pub fn encode_varint_u32(mut value: u32, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(((value as u8) & 0x7F) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Decodes an LEB128 varint `u32` from `bytes` starting at `*offset`.
/// Returns `None` on unexpected EOF or malformed (>5-byte) varint.
#[inline]
pub fn decode_varint_u32(bytes: &[u8], offset: &mut usize) -> Option<u32> {
    let mut result = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let &byte = bytes.get(*offset)?;
        *offset += 1;
        let low = u32::from(byte & 0x7F);
        if shift == 28 && low > 0x0F {
            return None;
        }
        result |= low << shift;
        if (byte & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
    }
    None
}

/// Encodes a non-decreasing slice of `u32` values using count-prefixed delta-varint coding.
pub fn encode_delta_u32_list(sorted_values: &[u32], out: &mut Vec<u8>) {
    encode_varint_u32(sorted_values.len() as u32, out);
    let mut prev = 0u32;
    for (idx, &val) in sorted_values.iter().enumerate() {
        let delta = if idx == 0 {
            val
        } else {
            val.saturating_sub(prev)
        };
        encode_varint_u32(delta, out);
        prev = val;
    }
}

/// Decodes a count-prefixed delta-varint list encoded by [`encode_delta_u32_list`].
pub fn decode_delta_u32_list(bytes: &[u8], offset: &mut usize) -> Option<Vec<u32>> {
    let count = decode_varint_u32(bytes, offset)? as usize;
    let mut out = Vec::with_capacity(count.min(1024));
    let mut acc = 0u32;
    for idx in 0..count {
        let delta = decode_varint_u32(bytes, offset)?;
        acc = if idx == 0 {
            delta
        } else {
            acc.checked_add(delta)?
        };
        out.push(acc);
    }
    Some(out)
}

/// Packs `(field, token_position)` into a monotonically sortable `u32`:
/// top 4 bits = `field as u32`, low 28 bits = `position` (up to 268M tokens/field).
#[inline]
pub const fn pack_field_pos(field: CorpusField, position: u32) -> u32 {
    ((field as u32) << 28) | (position & 0x0FFF_FFFF)
}

/// Unpacks a packed field/position integer created by [`pack_field_pos`].
#[inline]
pub const fn unpack_field_pos(packed: u32) -> (CorpusField, u32) {
    let field_idx = ((packed >> 28) & 0x0F) as u8;
    let field = match CorpusField::from_index(field_idx) {
        Some(f) => f,
        None => CorpusField::Body,
    };
    (field, packed & 0x0FFF_FFFF)
}

// ============================================================================
// 2. Stored Document Text & Posting Block / List Structures
// ============================================================================

/// Stored raw field text per document, retained for context-window snippet
/// generation and `<mark>` offset highlighting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredDocText {
    pub title: String,
    pub heading: String,
    pub body: String,
    pub table_cell: String,
    pub footnote: String,
}

impl StoredDocText {
    #[inline]
    pub fn field_str(&self, field: CorpusField) -> &str {
        match field {
            CorpusField::Title => &self.title,
            CorpusField::Heading => &self.heading,
            CorpusField::Body => &self.body,
            CorpusField::TableCell => &self.table_cell,
            CorpusField::Footnote => &self.footnote,
        }
    }

    pub fn memory_bytes(&self) -> usize {
        self.title.len()
            + self.heading.len()
            + self.body.len()
            + self.table_cell.len()
            + self.footnote.len()
    }
}

/// Single decoded posting entry for a `(term, doc_id)` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostingEntry {
    pub doc_id: u32,
    /// Per-field term frequency counts indexed by [`CorpusField::index`].
    pub field_tfs: [u16; FIELD_COUNT],
    /// Sorted ascending packed `(field, pos)` offsets (see [`pack_field_pos`]).
    pub packed_positions: Vec<u32>,
}

impl PostingEntry {
    #[inline]
    pub fn total_tf(&self) -> u32 {
        self.field_tfs.iter().map(|&v| u32::from(v)).sum()
    }
}

/// Block-compressed posting chunk storing up to [`POSTING_BLOCK_SIZE`] documents
/// with delta-varint `doc_id`s, bitmask-varint multi-field term frequencies,
/// delta-varint packed positions, and tight per-block BM25F upper-bound summaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostingBlock {
    pub min_doc_id: u32,
    pub max_doc_id: u32,
    pub doc_count: u16,
    /// Maximum term frequency in each field across all docs in this block.
    pub block_max_tf: [u16; FIELD_COUNT],
    /// Minimum document field length among docs in this block with `tf[f] > 0`
    /// (`u32::MAX` if no document in this block has a match in field `f`).
    pub block_min_field_len: [u32; FIELD_COUNT],
    /// Delta-varint encoded ascending doc IDs (first delta is `0` relative to `min_doc_id`).
    pub doc_ids_varint: Vec<u8>,
    /// Compact 5-bit field-presence mask + varint non-zero field TFs per doc.
    pub field_tfs_varint: Vec<u8>,
    /// Count-prefixed delta-varint packed positional lists per doc.
    pub positions_varint: Vec<u8>,
}

impl PostingBlock {
    fn new_with_entry(
        doc_id: u32,
        field_tfs: [u16; FIELD_COUNT],
        doc_field_lens: [u32; FIELD_COUNT],
        packed_positions: &[u32],
    ) -> Self {
        let mut block = Self {
            min_doc_id: doc_id,
            max_doc_id: doc_id,
            doc_count: 0,
            block_max_tf: [0; FIELD_COUNT],
            block_min_field_len: [u32::MAX; FIELD_COUNT],
            doc_ids_varint: Vec::with_capacity(POSTING_BLOCK_SIZE * 2),
            field_tfs_varint: Vec::with_capacity(POSTING_BLOCK_SIZE * 3),
            positions_varint: Vec::with_capacity(POSTING_BLOCK_SIZE * 4),
        };
        block.append_monotonic(doc_id, field_tfs, doc_field_lens, packed_positions);
        block
    }

    /// Appends an entry whose `doc_id` is strictly greater than `self.max_doc_id`
    /// (or the very first entry when `doc_count == 0`).
    fn append_monotonic(
        &mut self,
        doc_id: u32,
        field_tfs: [u16; FIELD_COUNT],
        doc_field_lens: [u32; FIELD_COUNT],
        packed_positions: &[u32],
    ) {
        if self.doc_count == 0 {
            self.min_doc_id = doc_id;
            self.max_doc_id = doc_id;
            encode_varint_u32(0, &mut self.doc_ids_varint);
        } else {
            debug_assert!(doc_id > self.max_doc_id);
            let delta = doc_id - self.max_doc_id;
            encode_varint_u32(delta, &mut self.doc_ids_varint);
            self.max_doc_id = doc_id;
        }
        self.doc_count += 1;

        // Update per-field BM25F block upper-bound summaries
        let mut field_mask = 0u8;
        for f in 0..FIELD_COUNT {
            let tf = field_tfs[f];
            if tf > 0 {
                field_mask |= 1u8 << f;
                if tf > self.block_max_tf[f] {
                    self.block_max_tf[f] = tf;
                }
                let fl = doc_field_lens[f].max(1);
                if fl < self.block_min_field_len[f] {
                    self.block_min_field_len[f] = fl;
                }
            }
        }
        self.field_tfs_varint.push(field_mask);
        for (f, &tf) in field_tfs.iter().enumerate() {
            if (field_mask & (1u8 << f)) != 0 {
                encode_varint_u32(u32::from(tf), &mut self.field_tfs_varint);
            }
        }

        encode_delta_u32_list(packed_positions, &mut self.positions_varint);
    }

    /// Returns total compressed payload byte size of this block.
    #[inline]
    pub fn compressed_bytes(&self) -> usize {
        self.doc_ids_varint.len() + self.field_tfs_varint.len() + self.positions_varint.len()
    }

    /// Decodes only `(doc_id, field_tfs)` for every doc in this block, skipping
    /// `positions_varint` completely for maximum BM25F / Block-Max WAND throughput.
    pub fn decode_doc_ids_and_tfs(&self) -> Vec<(u32, [u16; FIELD_COUNT])> {
        let count = usize::from(self.doc_count);
        let mut out = Vec::with_capacity(count);
        let mut id_off = 0usize;
        let mut tf_off = 0usize;
        let mut cur_doc = self.min_doc_id;

        for idx in 0..count {
            let Some(delta) = decode_varint_u32(&self.doc_ids_varint, &mut id_off) else {
                break;
            };
            if idx == 0 {
                cur_doc = self.min_doc_id.saturating_add(delta);
            } else {
                cur_doc = cur_doc.saturating_add(delta);
            }

            let Some(&mask) = self.field_tfs_varint.get(tf_off) else {
                break;
            };
            tf_off += 1;
            let mut tfs = [0u16; FIELD_COUNT];
            for (f, slot) in tfs.iter_mut().enumerate() {
                if (mask & (1u8 << f)) != 0 {
                    let Some(val) = decode_varint_u32(&self.field_tfs_varint, &mut tf_off) else {
                        break;
                    };
                    *slot = val.min(u32::from(u16::MAX)) as u16;
                }
            }
            out.push((cur_doc, tfs));
        }

        out
    }

    /// Decodes all entries including positional offset lists.
    pub fn decode_entries(&self) -> Vec<PostingEntry> {
        let count = usize::from(self.doc_count);
        let mut out = Vec::with_capacity(count);
        let mut id_off = 0usize;
        let mut tf_off = 0usize;
        let mut pos_off = 0usize;
        let mut cur_doc = self.min_doc_id;

        for idx in 0..count {
            let Some(delta) = decode_varint_u32(&self.doc_ids_varint, &mut id_off) else {
                break;
            };
            if idx == 0 {
                cur_doc = self.min_doc_id.saturating_add(delta);
            } else {
                cur_doc = cur_doc.saturating_add(delta);
            }

            let Some(&mask) = self.field_tfs_varint.get(tf_off) else {
                break;
            };
            tf_off += 1;
            let mut field_tfs = [0u16; FIELD_COUNT];
            for (f, slot) in field_tfs.iter_mut().enumerate() {
                if (mask & (1u8 << f)) != 0 {
                    let Some(val) = decode_varint_u32(&self.field_tfs_varint, &mut tf_off) else {
                        break;
                    };
                    *slot = val.min(u32::from(u16::MAX)) as u16;
                }
            }

            let packed_positions =
                decode_delta_u32_list(&self.positions_varint, &mut pos_off).unwrap_or_default();

            out.push(PostingEntry {
                doc_id: cur_doc,
                field_tfs,
                packed_positions,
            });
        }

        out
    }

    /// Finds the packed positional list for a specific `target_doc_id` inside this block.
    pub fn positions_for_doc(&self, target_doc_id: u32) -> Option<Vec<u32>> {
        if target_doc_id < self.min_doc_id || target_doc_id > self.max_doc_id {
            return None;
        }
        let count = usize::from(self.doc_count);
        let mut id_off = 0usize;
        let mut pos_off = 0usize;
        let mut cur_doc = self.min_doc_id;

        for idx in 0..count {
            let delta = decode_varint_u32(&self.doc_ids_varint, &mut id_off)?;
            cur_doc = if idx == 0 {
                self.min_doc_id.saturating_add(delta)
            } else {
                cur_doc.saturating_add(delta)
            };
            if cur_doc == target_doc_id {
                return decode_delta_u32_list(&self.positions_varint, &mut pos_off);
            }
            // Skip over this doc's positions without allocating
            let pos_count = decode_varint_u32(&self.positions_varint, &mut pos_off)? as usize;
            for _ in 0..pos_count {
                let _ = decode_varint_u32(&self.positions_varint, &mut pos_off)?;
            }
            if cur_doc > target_doc_id {
                return None;
            }
        }
        None
    }
}

/// Complete inverted posting list for a single indexed term (or Choseong key)
/// within one [`IndexShard`], combining a [`RoaringBitSet`] doc presence bitmap
/// with block-partitioned delta-varint positional [`PostingBlock`]s.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PostingList {
    pub doc_bitmap: RoaringBitSet,
    pub blocks: Vec<PostingBlock>,
    pub term_max_tf: [u16; FIELD_COUNT],
    pub term_min_field_len: [u32; FIELD_COUNT],
}

impl PostingList {
    pub fn new() -> Self {
        Self {
            doc_bitmap: RoaringBitSet::new(),
            blocks: Vec::new(),
            term_max_tf: [0; FIELD_COUNT],
            term_min_field_len: [u32::MAX; FIELD_COUNT],
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    #[inline]
    pub fn doc_freq(&self) -> u64 {
        self.doc_bitmap.cardinality()
    }

    #[inline]
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub fn compressed_bytes(&self) -> usize {
        self.blocks.iter().map(PostingBlock::compressed_bytes).sum()
    }

    /// Appends or inserts a posting for `doc_id`.
    /// Monotonic `doc_id` appends run in O(1) without decoding existing blocks.
    pub fn push_posting(
        &mut self,
        doc_id: u32,
        field_tfs: [u16; FIELD_COUNT],
        doc_field_lens: [u32; FIELD_COUNT],
        packed_positions: &[u32],
    ) {
        self.doc_bitmap.insert(doc_id);
        for f in 0..FIELD_COUNT {
            if field_tfs[f] > 0 {
                if field_tfs[f] > self.term_max_tf[f] {
                    self.term_max_tf[f] = field_tfs[f];
                }
                let fl = doc_field_lens[f].max(1);
                if fl < self.term_min_field_len[f] {
                    self.term_min_field_len[f] = fl;
                }
            }
        }

        // Fast monotonic append path (common case for sequential doc allocation)
        if let Some(last) = self.blocks.last_mut() {
            if doc_id > last.max_doc_id {
                if usize::from(last.doc_count) < POSTING_BLOCK_SIZE {
                    last.append_monotonic(doc_id, field_tfs, doc_field_lens, packed_positions);
                } else {
                    self.blocks.push(PostingBlock::new_with_entry(
                        doc_id,
                        field_tfs,
                        doc_field_lens,
                        packed_positions,
                    ));
                }
                return;
            }
        } else {
            self.blocks.push(PostingBlock::new_with_entry(
                doc_id,
                field_tfs,
                doc_field_lens,
                packed_positions,
            ));
            return;
        }

        // Non-monotonic insert/replace fallback: decode impacted block or all blocks and rebuild
        let mut all_entries: Vec<(PostingEntry, [u32; FIELD_COUNT])> = Vec::new();
        for blk in &self.blocks {
            for e in blk.decode_entries() {
                if e.doc_id != doc_id {
                    all_entries.push((e, blk.block_min_field_len));
                }
            }
        }
        all_entries.push((
            PostingEntry {
                doc_id,
                field_tfs,
                packed_positions: packed_positions.to_vec(),
            },
            doc_field_lens,
        ));
        all_entries.sort_by_key(|(e, _)| e.doc_id);

        self.blocks.clear();
        for (e, lens) in all_entries {
            if let Some(last) = self.blocks.last_mut()
                && usize::from(last.doc_count) < POSTING_BLOCK_SIZE
            {
                last.append_monotonic(e.doc_id, e.field_tfs, lens, &e.packed_positions);
            } else {
                self.blocks.push(PostingBlock::new_with_entry(
                    e.doc_id,
                    e.field_tfs,
                    lens,
                    &e.packed_positions,
                ));
            }
        }
    }

    /// Binary-searches the block containing `doc_id` and returns its packed positions.
    pub fn positions_for_doc(&self, doc_id: u32) -> Option<Vec<u32>> {
        if !self.doc_bitmap.contains(doc_id) {
            return None;
        }
        let idx = self.blocks.partition_point(|blk| blk.max_doc_id < doc_id);
        let blk = self.blocks.get(idx)?;
        blk.positions_for_doc(doc_id)
    }

    /// Compacts this posting list by physically removing all doc IDs present in
    /// `tombstones` and re-packing remaining entries into tight blocks.
    /// Returns `(docs_removed, bytes_before, bytes_after)`.
    pub fn compact_excluding(
        &mut self,
        tombstones: &RoaringBitSet,
        shard_field_lens: &HashMap<u32, [u32; FIELD_COUNT]>,
    ) -> (usize, usize, usize) {
        let bytes_before = self.compressed_bytes();
        let overlap = self.doc_bitmap.and_cardinality(tombstones);
        if overlap == 0 {
            return (0, bytes_before, bytes_before);
        }

        let mut kept: Vec<PostingEntry> = Vec::new();
        let mut removed = 0usize;
        for blk in &self.blocks {
            for entry in blk.decode_entries() {
                if tombstones.contains(entry.doc_id) {
                    removed += 1;
                } else {
                    kept.push(entry);
                }
            }
        }

        self.doc_bitmap.and_not_assign(tombstones);
        self.doc_bitmap.optimize();
        self.blocks.clear();
        self.term_max_tf = [0; FIELD_COUNT];
        self.term_min_field_len = [u32::MAX; FIELD_COUNT];

        for entry in kept {
            let lens = shard_field_lens
                .get(&entry.doc_id)
                .copied()
                .unwrap_or([1; FIELD_COUNT]);
            for (f, &len) in lens.iter().enumerate() {
                if entry.field_tfs[f] > 0 {
                    if entry.field_tfs[f] > self.term_max_tf[f] {
                        self.term_max_tf[f] = entry.field_tfs[f];
                    }
                    let fl = len.max(1);
                    if fl < self.term_min_field_len[f] {
                        self.term_min_field_len[f] = fl;
                    }
                }
            }
            if let Some(last) = self.blocks.last_mut()
                && usize::from(last.doc_count) < POSTING_BLOCK_SIZE
            {
                last.append_monotonic(entry.doc_id, entry.field_tfs, lens, &entry.packed_positions);
            } else {
                self.blocks.push(PostingBlock::new_with_entry(
                    entry.doc_id,
                    entry.field_tfs,
                    lens,
                    &entry.packed_positions,
                ));
            }
        }

        let bytes_after = self.compressed_bytes();
        (removed, bytes_before, bytes_after)
    }
}

// ============================================================================
// 3. Phrase & Proximity Verification over Packed Positional Lists
// ============================================================================

/// Verifies whether `term_position_lists` (one sorted packed-position list per
/// ordered query term) satisfy an exact phrase (`slop == 0`) or proximity window
/// (`slop > 0`, e.g. `"공공 기관"~3`) within a single document field.
///
/// Guarantees:
/// - Never bridges across different [`CorpusField`]s.
/// - For `slop == 0`: strictly requires consecutive tokens `p, p+1, ..., p+(m-1)` in order.
/// - For `slop > 0`: requires all `m` terms to appear at distinct positions in the same
///   field with `max_pos - min_pos <= (m - 1) + slop`.
pub fn verify_phrase_proximity(
    term_position_lists: &[Vec<u32>],
    slop: u32,
    field_filter: Option<CorpusField>,
) -> bool {
    let m = term_position_lists.len();
    if m == 0 {
        return false;
    }
    if term_position_lists.iter().any(Vec::is_empty) {
        return false;
    }
    if m == 1 {
        return match field_filter {
            None => true,
            Some(target) => term_position_lists[0]
                .iter()
                .any(|&p| unpack_field_pos(p).0 == target),
        };
    }

    let fields_to_check: &[CorpusField] = match field_filter {
        Some(f) => match f {
            CorpusField::Title => &[CorpusField::Title],
            CorpusField::Heading => &[CorpusField::Heading],
            CorpusField::Body => &[CorpusField::Body],
            CorpusField::TableCell => &[CorpusField::TableCell],
            CorpusField::Footnote => &[CorpusField::Footnote],
        },
        None => &CorpusField::ALL,
    };

    for &field in fields_to_check {
        let mut per_term: Vec<Vec<u32>> = Vec::with_capacity(m);
        let mut missing_in_field = false;
        for list in term_position_lists {
            let positions: Vec<u32> = list
                .iter()
                .filter_map(|&packed| {
                    let (f, pos) = unpack_field_pos(packed);
                    (f == field).then_some(pos)
                })
                .collect();
            if positions.is_empty() {
                missing_in_field = true;
                break;
            }
            per_term.push(positions);
        }
        if missing_in_field {
            continue;
        }

        if slop == 0 {
            if check_exact_phrase_in_field(&per_term) {
                return true;
            }
        } else if check_proximity_in_field(&per_term, slop) {
            return true;
        }
    }

    false
}

/// Checks exact consecutive positions `p0, p0 + 1, ..., p0 + (m - 1)` within one field.
fn check_exact_phrase_in_field(per_term: &[Vec<u32>]) -> bool {
    let first = &per_term[0];
    for &start_pos in first {
        let mut matched = true;
        for (offset, list) in per_term.iter().enumerate().skip(1) {
            let expected = start_pos.saturating_add(offset as u32);
            if list.binary_search(&expected).is_err() {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

/// Checks proximity span `max(p) - min(p) <= (m - 1) + slop` with distinct positions
/// using an O(sum |L_i| * m) sliding multi-cursor window.
fn check_proximity_in_field(per_term: &[Vec<u32>], slop: u32) -> bool {
    let m = per_term.len();
    let max_span = (m as u32).saturating_sub(1).saturating_add(slop);
    let mut cursors = vec![0usize; m];

    loop {
        let mut min_pos = u32::MAX;
        let mut max_pos = 0u32;
        let mut min_idx = 0usize;

        for (i, list) in per_term.iter().enumerate() {
            let p = list[cursors[i]];
            if p < min_pos {
                min_pos = p;
                min_idx = i;
            }
            if p > max_pos {
                max_pos = p;
            }
        }

        if max_pos.saturating_sub(min_pos) <= max_span {
            // Ensure distinct positions (guards repeated query terms like `"한글 한글"~2`)
            let mut cur_positions: Vec<u32> = per_term
                .iter()
                .enumerate()
                .map(|(i, l)| l[cursors[i]])
                .collect();
            cur_positions.sort_unstable();
            let all_distinct = cur_positions.windows(2).all(|w| w[0] != w[1]);
            if all_distinct {
                return true;
            }
        }

        cursors[min_idx] += 1;
        if cursors[min_idx] >= per_term[min_idx].len() {
            return false;
        }
    }
}

// ============================================================================
// 4. IndexShard & ShardedInvertedIndex
// ============================================================================

/// Summary returned by [`ShardedInvertedIndex::compact`] / [`super::CorpusIndex::compact`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionReport {
    pub shards_compacted: usize,
    pub tombstones_purged: usize,
    pub postings_removed: usize,
    pub empty_terms_removed: usize,
    pub empty_choseong_removed: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub bytes_reclaimed: usize,
}

/// Single horizontal shard of the corpus inverted index.
///
/// Owns all postings, metadata, stored text, field lengths, tombstones, and
/// Hangul Jamo [`BkTree`] for documents routed to `shard_id`.
#[derive(Debug, Clone)]
pub struct IndexShard {
    shard_id: u16,
    live_docs: RoaringBitSet,
    tombstones: RoaringBitSet,
    doc_metas: HashMap<u32, CorpusDocMeta>,
    doc_texts: HashMap<u32, StoredDocText>,
    field_lengths: HashMap<u32, [u32; FIELD_COUNT]>,
    total_field_lengths: [u64; FIELD_COUNT],
    term_postings: HashMap<String, PostingList>,
    choseong_postings: HashMap<String, PostingList>,
    bk_tree: BkTree,
}

impl IndexShard {
    pub fn new(shard_id: u16) -> Self {
        Self {
            shard_id,
            live_docs: RoaringBitSet::new(),
            tombstones: RoaringBitSet::new(),
            doc_metas: HashMap::new(),
            doc_texts: HashMap::new(),
            field_lengths: HashMap::new(),
            total_field_lengths: [0; FIELD_COUNT],
            term_postings: HashMap::new(),
            choseong_postings: HashMap::new(),
            bk_tree: BkTree::new(MetricSpace::Jamo),
        }
    }

    #[inline]
    pub const fn shard_id(&self) -> u16 {
        self.shard_id
    }

    #[inline]
    pub fn live_docs(&self) -> &RoaringBitSet {
        &self.live_docs
    }

    #[inline]
    pub fn tombstones(&self) -> &RoaringBitSet {
        &self.tombstones
    }

    #[inline]
    pub fn live_doc_count(&self) -> u64 {
        self.live_docs.cardinality()
    }

    #[inline]
    pub fn tombstone_count(&self) -> u64 {
        self.tombstones.cardinality()
    }

    #[inline]
    pub fn is_live(&self, doc_id: CorpusDocId) -> bool {
        self.live_docs.contains(doc_id.0)
    }

    #[inline]
    pub fn get_meta(&self, doc_id: CorpusDocId) -> Option<&CorpusDocMeta> {
        if self.live_docs.contains(doc_id.0) {
            self.doc_metas.get(&doc_id.0)
        } else {
            None
        }
    }

    #[inline]
    pub fn get_stored_text(&self, doc_id: CorpusDocId) -> Option<&StoredDocText> {
        if self.live_docs.contains(doc_id.0) {
            self.doc_texts.get(&doc_id.0)
        } else {
            None
        }
    }

    #[inline]
    pub fn get_field_lengths(&self, doc_id: u32) -> [u32; FIELD_COUNT] {
        self.field_lengths
            .get(&doc_id)
            .copied()
            .unwrap_or([0; FIELD_COUNT])
    }

    #[inline]
    pub fn total_field_lengths(&self) -> [u64; FIELD_COUNT] {
        self.total_field_lengths
    }

    #[inline]
    pub fn term_postings(&self) -> &HashMap<String, PostingList> {
        &self.term_postings
    }

    #[inline]
    pub fn choseong_postings(&self) -> &HashMap<String, PostingList> {
        &self.choseong_postings
    }

    #[inline]
    pub fn get_term_posting(&self, term: &str) -> Option<&PostingList> {
        self.term_postings.get(term)
    }

    #[inline]
    pub fn get_choseong_posting(&self, cho: &str) -> Option<&PostingList> {
        self.choseong_postings.get(cho)
    }

    #[inline]
    pub fn bk_tree(&self) -> &BkTree {
        &self.bk_tree
    }

    /// Returns live document frequency of `term` in this shard (excluding tombstones).
    pub fn live_df(&self, term: &str) -> u64 {
        match self.term_postings.get(term) {
            Some(pl) => {
                if self.tombstones.is_empty() {
                    pl.doc_freq()
                } else {
                    pl.doc_bitmap.and_cardinality(&self.live_docs)
                }
            }
            None => 0,
        }
    }

    /// Returns live document frequency of a Choseong key in this shard.
    pub fn live_choseong_df(&self, cho: &str) -> u64 {
        match self.choseong_postings.get(cho) {
            Some(pl) => {
                if self.tombstones.is_empty() {
                    pl.doc_freq()
                } else {
                    pl.doc_bitmap.and_cardinality(&self.live_docs)
                }
            }
            None => 0,
        }
    }

    /// Returns all live doc IDs matching a Choseong query (exact match OR prefix
    /// match over indexed Choseong tokens and 2-token Choseong compounds).
    pub fn matching_choseong_keys(&self, query_cho: &str) -> Vec<String> {
        let norm: String = extract_hangul_choseong(query_cho)
            .chars()
            .filter(|&c| is_choseong_char(c))
            .collect();
        if norm.is_empty() {
            return Vec::new();
        }
        let mut keys = Vec::new();
        if self.choseong_postings.contains_key(&norm) {
            keys.push(norm.clone());
        }
        for key in self.choseong_postings.keys() {
            if key != &norm && key.starts_with(&norm) {
                keys.push(key.clone());
            }
        }
        keys.sort();
        keys
    }

    /// Indexes a document into this shard with dual-field Korean morphological
    /// stems/surfaces + Hangul Choseong skeletons + positional offsets + BK-Tree.
    pub fn index_document(
        &mut self,
        doc_id: CorpusDocId,
        meta: CorpusDocMeta,
        stored: StoredDocText,
        analyzer: &KoreanAnalyzer,
    ) {
        let id = doc_id.0;
        let mut field_lens = [0u32; FIELD_COUNT];

        // Accumulate per-term and per-choseong field TFs and packed positions
        let mut term_acc: HashMap<String, ([u16; FIELD_COUNT], Vec<u32>)> = HashMap::new();
        let mut cho_acc: HashMap<String, ([u16; FIELD_COUNT], Vec<u32>)> = HashMap::new();

        for field in CorpusField::ALL {
            let f_idx = field.index();
            let text = stored.field_str(field);
            if text.is_empty() {
                continue;
            }
            let analysis = analyzer.analyze(text);
            let tok_len = analysis.tokens.len() as u32;
            field_lens[f_idx] = tok_len;

            let mut prev_cho: Option<(String, u32)> = None;

            for tok in &analysis.tokens {
                let packed = pack_field_pos(field, tok.position);

                if !tok.stem.is_empty() {
                    let entry = term_acc
                        .entry(tok.stem.clone())
                        .or_insert_with(|| ([0; FIELD_COUNT], Vec::new()));
                    entry.0[f_idx] = entry.0[f_idx].saturating_add(1);
                    entry.1.push(packed);
                }

                // Also index surface form when distinct from stem so exact inflected queries hit
                if !tok.surface.is_empty() && tok.surface != tok.stem {
                    let entry = term_acc
                        .entry(tok.surface.clone())
                        .or_insert_with(|| ([0; FIELD_COUNT], Vec::new()));
                    entry.0[f_idx] = entry.0[f_idx].saturating_add(1);
                    entry.1.push(packed);
                }

                // Dual-field Hangul Choseong indexing (pure Choseong skeleton of token)
                let pure_cho: String = tok
                    .choseong
                    .chars()
                    .filter(|&c| is_choseong_char(c))
                    .collect();
                if !pure_cho.is_empty() {
                    let c_entry = cho_acc
                        .entry(pure_cho.clone())
                        .or_insert_with(|| ([0; FIELD_COUNT], Vec::new()));
                    c_entry.0[f_idx] = c_entry.0[f_idx].saturating_add(1);
                    c_entry.1.push(packed);

                    // Adjacent 2-token Choseong compound (e.g. "공공" + "기관" -> "ㄱㄱㄱㄱ")
                    if let Some((ref p_cho, p_pos)) = prev_cho
                        && tok.position == p_pos.saturating_add(1)
                    {
                        let mut compound = String::with_capacity(p_cho.len() + pure_cho.len());
                        compound.push_str(p_cho);
                        compound.push_str(&pure_cho);
                        let p_packed = pack_field_pos(field, p_pos);
                        let cc_entry = cho_acc
                            .entry(compound)
                            .or_insert_with(|| ([0; FIELD_COUNT], Vec::new()));
                        cc_entry.0[f_idx] = cc_entry.0[f_idx].saturating_add(1);
                        cc_entry.1.push(p_packed);
                    }
                    prev_cho = Some((pure_cho, tok.position));
                } else {
                    prev_cho = None;
                }
            }
        }

        // Update shard live docs & field length totals
        self.tombstones.remove(id);
        self.live_docs.insert(id);
        for (total, &fl) in self.total_field_lengths.iter_mut().zip(field_lens.iter()) {
            *total += u64::from(fl);
        }
        self.field_lengths.insert(id, field_lens);
        self.doc_metas.insert(id, meta);
        self.doc_texts.insert(id, stored);

        // Commit term postings and BK-Tree vocabulary
        for (term, (tfs, mut positions)) in term_acc {
            positions.sort_unstable();
            positions.dedup();
            let pl = self.term_postings.entry(term.clone()).or_default();
            pl.push_posting(id, tfs, field_lens, &positions);
            let df = pl.doc_freq().min(u64::from(u32::MAX)) as u32;
            self.bk_tree.insert(&term, df);
        }

        // Commit Choseong postings
        for (cho, (tfs, mut positions)) in cho_acc {
            positions.sort_unstable();
            positions.dedup();
            let pl = self.choseong_postings.entry(cho).or_default();
            pl.push_posting(id, tfs, field_lens, &positions);
        }
    }

    /// Marks `doc_id` as deleted in O(1) via the tombstone Roaring bitmap.
    pub fn delete_document(&mut self, doc_id: CorpusDocId) -> bool {
        let id = doc_id.0;
        if !self.live_docs.remove(id) {
            return false;
        }
        self.tombstones.insert(id);
        if let Some(lens) = self.field_lengths.get(&id) {
            for (total, &fl) in self.total_field_lengths.iter_mut().zip(lens.iter()) {
                *total = total.saturating_sub(u64::from(fl));
            }
        }
        true
    }

    /// Verifies exact phrase (`slop == 0`) or proximity (`slop > 0`) for `terms`
    /// on a live `doc_id` in this shard.
    pub fn verify_phrase_for_doc(
        &self,
        doc_id: u32,
        terms: &[String],
        slop: u32,
        field_filter: Option<CorpusField>,
    ) -> bool {
        if !self.live_docs.contains(doc_id) || terms.is_empty() {
            return false;
        }
        let mut lists = Vec::with_capacity(terms.len());
        for term in terms {
            let Some(pl) = self.term_postings.get(term) else {
                return false;
            };
            let Some(pos) = pl.positions_for_doc(doc_id) else {
                return false;
            };
            lists.push(pos);
        }
        verify_phrase_proximity(&lists, slop, field_filter)
    }

    /// Performs synchronous, background-free compaction on this shard:
    /// removes all tombstoned doc IDs from posting lists, metadata, texts, and
    /// rebuilds compact posting blocks and the shard BK-Tree.
    pub fn compact(&mut self) -> CompactionReport {
        let tombstones_purged = self.tombstones.cardinality() as usize;
        if tombstones_purged == 0 {
            let bytes = self.posting_bytes();
            return CompactionReport {
                shards_compacted: 1,
                tombstones_purged: 0,
                postings_removed: 0,
                empty_terms_removed: 0,
                empty_choseong_removed: 0,
                bytes_before: bytes,
                bytes_after: bytes,
                bytes_reclaimed: 0,
            };
        }

        let tombstones = self.tombstones.clone();
        let mut postings_removed = 0usize;
        let mut bytes_before = 0usize;
        let mut bytes_after = 0usize;
        let mut empty_terms_removed = 0usize;
        let mut empty_choseong_removed = 0usize;

        self.term_postings.retain(|_, pl| {
            let (rem, b_before, b_after) = pl.compact_excluding(&tombstones, &self.field_lengths);
            postings_removed += rem;
            bytes_before += b_before;
            bytes_after += b_after;
            if pl.is_empty() {
                empty_terms_removed += 1;
                false
            } else {
                true
            }
        });

        self.choseong_postings.retain(|_, pl| {
            let (rem, b_before, b_after) = pl.compact_excluding(&tombstones, &self.field_lengths);
            postings_removed += rem;
            bytes_before += b_before;
            bytes_after += b_after;
            if pl.is_empty() {
                empty_choseong_removed += 1;
                false
            } else {
                true
            }
        });

        for dead_id in tombstones.iter() {
            self.doc_metas.remove(&dead_id);
            self.doc_texts.remove(&dead_id);
            self.field_lengths.remove(&dead_id);
        }
        self.tombstones = RoaringBitSet::new();
        self.live_docs.optimize();
        self.rebuild_bk_tree();

        CompactionReport {
            shards_compacted: 1,
            tombstones_purged,
            postings_removed,
            empty_terms_removed,
            empty_choseong_removed,
            bytes_before,
            bytes_after,
            bytes_reclaimed: bytes_before.saturating_sub(bytes_after),
        }
    }

    /// Rebuilds the shard's Jamo-space [`BkTree`] deterministically from live vocabulary.
    pub fn rebuild_bk_tree(&mut self) {
        let mut vocab: Vec<(&str, u32)> = self
            .term_postings
            .iter()
            .filter_map(|(term, pl)| {
                let df = if self.tombstones.is_empty() {
                    pl.doc_freq()
                } else {
                    pl.doc_bitmap.and_cardinality(&self.live_docs)
                };
                (df > 0).then_some((term.as_str(), df.min(u64::from(u32::MAX)) as u32))
            })
            .collect();
        vocab.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        let mut tree = BkTree::new(MetricSpace::Jamo);
        for (term, df) in vocab {
            tree.insert(term, df);
        }
        self.bk_tree = tree;
    }

    pub fn posting_blocks_count(&self) -> usize {
        self.term_postings
            .values()
            .map(PostingList::block_count)
            .sum::<usize>()
            + self
                .choseong_postings
                .values()
                .map(PostingList::block_count)
                .sum::<usize>()
    }

    pub fn posting_bytes(&self) -> usize {
        self.term_postings
            .values()
            .map(PostingList::compressed_bytes)
            .sum::<usize>()
            + self
                .choseong_postings
                .values()
                .map(PostingList::compressed_bytes)
                .sum::<usize>()
    }

    pub fn roaring_memory_bytes(&self) -> usize {
        self.live_docs.memory_bytes()
            + self.tombstones.memory_bytes()
            + self
                .term_postings
                .values()
                .map(|pl| pl.doc_bitmap.memory_bytes())
                .sum::<usize>()
            + self
                .choseong_postings
                .values()
                .map(|pl| pl.doc_bitmap.memory_bytes())
                .sum::<usize>()
    }
}

/// Horizontally sharded multi-document inverted index coordinating N [`IndexShard`]s.
#[derive(Debug, Clone)]
pub struct ShardedInvertedIndex {
    shards: Vec<IndexShard>,
    next_doc_id: u32,
}

impl ShardedInvertedIndex {
    pub fn new(shard_count: usize) -> Self {
        let count = shard_count.clamp(1, 64);
        let shards = (0..count).map(|i| IndexShard::new(i as u16)).collect();
        Self {
            shards,
            next_doc_id: 1,
        }
    }

    #[inline]
    pub fn shard_count(&self) -> usize {
        self.shards.len()
    }

    #[inline]
    pub fn shards(&self) -> &[IndexShard] {
        &self.shards
    }

    #[inline]
    pub fn next_doc_id(&self) -> u32 {
        self.next_doc_id
    }

    /// Allocates the next monotonically increasing [`CorpusDocId`].
    #[inline]
    pub fn allocate_doc_id(&mut self) -> CorpusDocId {
        let id = CorpusDocId(self.next_doc_id);
        self.next_doc_id = self.next_doc_id.saturating_add(1);
        id
    }

    /// Deterministic shard router: `doc_id.0 % shard_count`.
    #[inline]
    pub fn shard_index_for(&self, doc_id: CorpusDocId) -> usize {
        (doc_id.0 as usize) % self.shards.len()
    }

    #[inline]
    pub fn shard_for(&self, doc_id: CorpusDocId) -> &IndexShard {
        let idx = self.shard_index_for(doc_id);
        &self.shards[idx]
    }

    #[inline]
    pub fn shard_for_mut(&mut self, doc_id: CorpusDocId) -> &mut IndexShard {
        let idx = self.shard_index_for(doc_id);
        &mut self.shards[idx]
    }

    pub fn index_document(
        &mut self,
        doc_id: CorpusDocId,
        meta: CorpusDocMeta,
        stored: StoredDocText,
        analyzer: &KoreanAnalyzer,
    ) {
        if doc_id.0 >= self.next_doc_id {
            self.next_doc_id = doc_id.0.saturating_add(1);
        }
        self.shard_for_mut(doc_id)
            .index_document(doc_id, meta, stored, analyzer);
    }

    pub fn delete_document(&mut self, doc_id: CorpusDocId) -> bool {
        self.shard_for_mut(doc_id).delete_document(doc_id)
    }

    #[inline]
    pub fn is_live(&self, doc_id: CorpusDocId) -> bool {
        self.shard_for(doc_id).is_live(doc_id)
    }

    #[inline]
    pub fn get_meta(&self, doc_id: CorpusDocId) -> Option<&CorpusDocMeta> {
        self.shard_for(doc_id).get_meta(doc_id)
    }

    #[inline]
    pub fn get_stored_text(&self, doc_id: CorpusDocId) -> Option<&StoredDocText> {
        self.shard_for(doc_id).get_stored_text(doc_id)
    }

    /// Compacts all shards synchronously without spawning background threads.
    pub fn compact(&mut self) -> CompactionReport {
        let mut total = CompactionReport::default();
        for shard in &mut self.shards {
            let r = shard.compact();
            total.shards_compacted += r.shards_compacted;
            total.tombstones_purged += r.tombstones_purged;
            total.postings_removed += r.postings_removed;
            total.empty_terms_removed += r.empty_terms_removed;
            total.empty_choseong_removed += r.empty_choseong_removed;
            total.bytes_before += r.bytes_before;
            total.bytes_after += r.bytes_after;
            total.bytes_reclaimed += r.bytes_reclaimed;
        }
        total
    }

    /// Aggregates global live document frequency of `term` across all shards.
    pub fn global_live_df(&self, term: &str) -> u64 {
        self.shards.iter().map(|s| s.live_df(term)).sum()
    }

    /// Aggregates global live document frequency of a Choseong key across all shards.
    pub fn global_live_choseong_df(&self, cho: &str) -> u64 {
        self.shards.iter().map(|s| s.live_choseong_df(cho)).sum()
    }

    /// Total live document count across all shards.
    pub fn total_live_docs(&self) -> u64 {
        self.shards.iter().map(IndexShard::live_doc_count).sum()
    }

    /// Total tombstoned document count across all shards.
    pub fn total_tombstones(&self) -> u64 {
        self.shards.iter().map(IndexShard::tombstone_count).sum()
    }

    /// Global average token lengths per field across all live documents.
    pub fn global_avg_field_lengths(&self) -> [f64; FIELD_COUNT] {
        let live = self.total_live_docs();
        if live == 0 {
            return [1.0; FIELD_COUNT];
        }
        let mut totals = [0u64; FIELD_COUNT];
        for shard in &self.shards {
            let s_tot = shard.total_field_lengths();
            for f in 0..FIELD_COUNT {
                totals[f] += s_tot[f];
            }
        }
        let mut avgs = [1.0f64; FIELD_COUNT];
        for f in 0..FIELD_COUNT {
            let avg = totals[f] as f64 / live as f64;
            avgs[f] = if avg > 0.0 { avg } else { 1.0 };
        }
        avgs
    }

    /// Merges Hangul Jamo BK-Tree fuzzy suggestions across all shards, summing
    /// global document frequencies cleanly.
    pub fn fuzzy_suggest(&self, term: &str, max_dist: usize, limit: usize) -> Vec<FuzzyMatch> {
        if limit == 0 || term.trim().is_empty() {
            return Vec::new();
        }
        let mut merged: HashMap<String, FuzzyMatch> = HashMap::new();
        for shard in &self.shards {
            for m in shard.bk_tree().search(term, max_dist) {
                merged
                    .entry(m.term.clone())
                    .and_modify(|existing| {
                        existing.doc_freq = existing.doc_freq.saturating_add(m.doc_freq);
                    })
                    .or_insert(m);
            }
        }
        let mut out: Vec<FuzzyMatch> = merged.into_values().collect();
        out.sort_by(|a, b| {
            a.distance
                .cmp(&b.distance)
                .then_with(|| b.doc_freq.cmp(&a.doc_freq))
                .then_with(|| a.char_distance.cmp(&b.char_distance))
                .then_with(|| a.term.cmp(&b.term))
        });
        out.truncate(limit);
        out
    }

    /// Computes corpus-wide index statistics.
    pub fn stats(&self) -> CorpusStats {
        let live_docs = self.total_live_docs();
        let tombstoned_docs = self.total_tombstones();
        let mut unique_terms: HashSet<&str> = HashSet::new();
        let mut unique_cho: HashSet<&str> = HashSet::new();
        let mut total_posting_blocks = 0usize;
        let mut total_posting_bytes = 0usize;
        let mut roaring_memory_bytes = 0usize;
        let mut per_shard_live_docs = Vec::with_capacity(self.shards.len());

        for shard in &self.shards {
            per_shard_live_docs.push(shard.live_doc_count());
            for k in shard.term_postings.keys() {
                unique_terms.insert(k.as_str());
            }
            for k in shard.choseong_postings.keys() {
                unique_cho.insert(k.as_str());
            }
            total_posting_blocks += shard.posting_blocks_count();
            total_posting_bytes += shard.posting_bytes();
            roaring_memory_bytes += shard.roaring_memory_bytes();
        }

        let compaction_recommended =
            tombstoned_docs > 0 && (tombstoned_docs * 5 >= live_docs.max(1));

        CorpusStats {
            shard_count: self.shards.len(),
            live_docs,
            tombstoned_docs,
            total_terms: unique_terms.len(),
            total_choseong_terms: unique_cho.len(),
            total_posting_blocks,
            total_posting_bytes,
            roaring_memory_bytes,
            avg_field_lengths: self.global_avg_field_lengths(),
            per_shard_live_docs,
            compaction_recommended,
        }
    }
}

// ============================================================================
// 5. Zero-Copy Binary Persistence (`H2CI` Magic Header + IEEE CRC-32)
// ============================================================================

/// Validated metadata header of an `H2CI` corpus binary image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct H2ciHeader {
    pub version: u16,
    pub shard_count: u16,
    pub live_doc_count: u32,
    pub next_doc_id: u32,
    pub flags: u32,
    pub payload_len: u32,
    pub shard_dir_offset: u32,
    pub crc32: u32,
}

/// Directory entry locating one shard payload inside an `H2CI` buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct H2ciShardDirectoryEntry {
    pub shard_id: u16,
    pub offset: u32,
    pub length: u32,
    pub live_docs: u32,
    pub tombstones: u32,
    pub term_count: u32,
}

/// Errors produced when inspecting or decoding `H2CI` corpus snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorpusCodecError {
    TruncatedHeader { actual: usize },
    InvalidMagic { found: [u8; 4] },
    UnsupportedVersion { found: u16, expected: u16 },
    LengthMismatch { expected: usize, actual: usize },
    ChecksumMismatch { expected: u32, actual: u32 },
    InvalidShardDirectory(&'static str),
    UnexpectedEof { offset: usize, needed: usize },
    InvalidUtf8(&'static str),
    CorruptPayload(&'static str),
}

impl fmt::Display for CorpusCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { actual } => write!(
                f,
                "H2CI truncated header: got {actual} bytes, need {H2CI_HEADER_LEN}"
            ),
            Self::InvalidMagic { found } => {
                write!(
                    f,
                    "H2CI invalid magic: expected {:?}, got {:?}",
                    H2CI_MAGIC, found
                )
            }
            Self::UnsupportedVersion { found, expected } => {
                write!(f, "H2CI unsupported version {found} (expected {expected})")
            }
            Self::LengthMismatch { expected, actual } => {
                write!(
                    f,
                    "H2CI length mismatch: expected {expected}, actual {actual}"
                )
            }
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "H2CI CRC32 mismatch: expected 0x{expected:08X}, computed 0x{actual:08X}"
            ),
            Self::InvalidShardDirectory(msg) => write!(f, "H2CI invalid shard directory: {msg}"),
            Self::UnexpectedEof { offset, needed } => {
                write!(
                    f,
                    "H2CI unexpected EOF at offset {offset} (needed {needed} bytes)"
                )
            }
            Self::InvalidUtf8(field) => write!(f, "H2CI invalid UTF-8 in {field}"),
            Self::CorruptPayload(msg) => write!(f, "H2CI corrupt payload: {msg}"),
        }
    }
}

impl std::error::Error for CorpusCodecError {}

/// Zero-copy validated view over an `H2CI` corpus binary buffer.
/// Validates magic, version, length, shard directory bounds, and IEEE CRC-32
/// without allocating a single heap object.
#[derive(Debug, Clone, Copy)]
pub struct H2ciZeroCopyView<'a> {
    bytes: &'a [u8],
    header: H2ciHeader,
}

impl<'a> H2ciZeroCopyView<'a> {
    /// Parses and checksum-validates `bytes` with zero heap allocations.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, CorpusCodecError> {
        if bytes.len() < H2CI_HEADER_LEN {
            return Err(CorpusCodecError::TruncatedHeader {
                actual: bytes.len(),
            });
        }
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if &magic != H2CI_MAGIC {
            return Err(CorpusCodecError::InvalidMagic { found: magic });
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != H2CI_VERSION {
            return Err(CorpusCodecError::UnsupportedVersion {
                found: version,
                expected: H2CI_VERSION,
            });
        }
        let shard_count = u16::from_le_bytes([bytes[6], bytes[7]]);
        if shard_count == 0 {
            return Err(CorpusCodecError::InvalidShardDirectory(
                "shard_count must be >= 1",
            ));
        }
        let live_doc_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let next_doc_id = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let flags = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let payload_len = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let shard_dir_offset = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        let stored_crc = u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);

        let expected_total = H2CI_HEADER_LEN + payload_len as usize;
        if bytes.len() != expected_total {
            return Err(CorpusCodecError::LengthMismatch {
                expected: expected_total,
                actual: bytes.len(),
            });
        }

        // Compute IEEE CRC-32 over header[0..28] followed by payload[32..]
        let computed_crc = compute_h2ci_crc32(&bytes[0..28], &bytes[H2CI_HEADER_LEN..]);
        if computed_crc != stored_crc {
            return Err(CorpusCodecError::ChecksumMismatch {
                expected: stored_crc,
                actual: computed_crc,
            });
        }

        let dir_start = shard_dir_offset as usize;
        let dir_len = usize::from(shard_count) * H2CI_SHARD_DIR_ENTRY_LEN;
        if dir_start < H2CI_HEADER_LEN || dir_start.saturating_add(dir_len) > bytes.len() {
            return Err(CorpusCodecError::InvalidShardDirectory(
                "shard directory out of bounds",
            ));
        }

        let view = Self {
            bytes,
            header: H2ciHeader {
                version,
                shard_count,
                live_doc_count,
                next_doc_id,
                flags,
                payload_len,
                shard_dir_offset,
                crc32: stored_crc,
            },
        };

        // Validate every shard slice lies inside [H2CI_HEADER_LEN .. dir_start]
        for idx in 0..usize::from(shard_count) {
            let entry = view
                .shard_entry(idx)
                .ok_or(CorpusCodecError::InvalidShardDirectory(
                    "missing shard directory entry",
                ))?;
            let start = entry.offset as usize;
            let end = start.saturating_add(entry.length as usize);
            if start < H2CI_HEADER_LEN || end > dir_start {
                return Err(CorpusCodecError::InvalidShardDirectory(
                    "shard payload slice out of bounds",
                ));
            }
        }

        Ok(view)
    }

    #[inline]
    pub const fn header(&self) -> H2ciHeader {
        self.header
    }

    #[inline]
    pub const fn shard_count(&self) -> usize {
        self.header.shard_count as usize
    }

    /// Reads the `idx`-th shard directory entry directly from `&[u8]` without allocating.
    pub fn shard_entry(&self, idx: usize) -> Option<H2ciShardDirectoryEntry> {
        if idx >= usize::from(self.header.shard_count) {
            return None;
        }
        let off = (self.header.shard_dir_offset as usize) + idx * H2CI_SHARD_DIR_ENTRY_LEN;
        let s = self.bytes.get(off..off + H2CI_SHARD_DIR_ENTRY_LEN)?;
        Some(H2ciShardDirectoryEntry {
            shard_id: u16::from_le_bytes([s[0], s[1]]),
            offset: u32::from_le_bytes([s[4], s[5], s[6], s[7]]),
            length: u32::from_le_bytes([s[8], s[9], s[10], s[11]]),
            live_docs: u32::from_le_bytes([s[12], s[13], s[14], s[15]]),
            tombstones: u32::from_le_bytes([s[16], s[17], s[18], s[19]]),
            term_count: u32::from_le_bytes([s[20], s[21], s[22], s[23]]),
        })
    }

    /// Returns the raw zero-copy payload slice for shard `idx`.
    pub fn shard_payload_slice(&self, idx: usize) -> Option<&'a [u8]> {
        let entry = self.shard_entry(idx)?;
        let start = entry.offset as usize;
        let end = start.checked_add(entry.length as usize)?;
        self.bytes.get(start..end)
    }
}

/// Computes chained IEEE CRC-32 over header prefix `[0..28]` and payload slice.
fn compute_h2ci_crc32(header_prefix: &[u8], payload: &[u8]) -> u32 {
    // Combine deterministically using `crc32_ieee` over a single pass or chained CRC
    // Note: IEEE CRC-32 of concatenation `A || B` can be computed incrementally:
    // Here we reuse `crc32_ieee` directly via a small polynomial-exact helper.
    const fn build_table() -> [u32; 256] {
        let mut tbl = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut c = i as u32;
            let mut b = 0;
            while b < 8 {
                if (c & 1) != 0 {
                    c = (c >> 1) ^ 0xEDB8_8320;
                } else {
                    c >>= 1;
                }
                b += 1;
            }
            tbl[i] = c;
            i += 1;
        }
        tbl
    }
    const TBL: [u32; 256] = build_table();
    let seed = crc32_ieee(header_prefix);
    let mut crc = !seed;
    for &byte in payload {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ TBL[idx];
    }
    !crc
}

// --- Binary writer/reader helpers ---

fn write_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    encode_varint_u32(s.len() as u32, out);
    out.extend_from_slice(s.as_bytes());
}

fn write_bytes(out: &mut Vec<u8>, b: &[u8]) {
    encode_varint_u32(b.len() as u32, out);
    out.extend_from_slice(b);
}

fn write_roaring(out: &mut Vec<u8>, bs: &RoaringBitSet) {
    // Encode as sorted IDs or run-optimized chunks cleanly without relying on private fields
    // We leverage `RoaringBitSet::container_kinds()` + `iter()` to keep compact representation!
    let mut ids: Vec<u32> = bs.to_vec();
    ids.sort_unstable();
    ids.dedup();

    // Group into 16-bit high chunks and pick compact Array / Run / Bitmap encoding
    let mut chunks: Vec<(u16, Vec<u16>)> = Vec::new();
    for id in ids {
        let hi = (id >> 16) as u16;
        let lo = (id & 0xFFFF) as u16;
        if let Some((last_hi, lows)) = chunks.last_mut()
            && *last_hi == hi
        {
            lows.push(lo);
        } else {
            chunks.push((hi, vec![lo]));
        }
    }

    encode_varint_u32(chunks.len() as u32, out);
    for (hi, lows) in chunks {
        write_u16(out, hi);
        // Check run count
        let mut runs: Vec<Run16> = Vec::new();
        for &v in &lows {
            if let Some(last) = runs.last_mut()
                && u32::from(last.end()) + 1 == u32::from(v)
            {
                last.len_minus_1 += 1;
            } else {
                runs.push(Run16::new(v, 0));
            }
        }
        let array_cost = lows.len() * 2;
        let run_cost = runs.len() * 4;
        let bitmap_cost = BITMAP_WORDS * 8;

        if run_cost < array_cost && run_cost < bitmap_cost {
            out.push(ROARING_TAG_RUN);
            write_u16(out, runs.len() as u16);
            for r in runs {
                write_u16(out, r.start);
                write_u16(out, r.len_minus_1);
            }
        } else if array_cost <= bitmap_cost {
            out.push(ROARING_TAG_ARRAY);
            write_u16(out, lows.len() as u16);
            for v in lows {
                write_u16(out, v);
            }
        } else {
            out.push(ROARING_TAG_BITMAP);
            let mut words = [0u64; BITMAP_WORDS];
            for v in lows {
                words[(v >> 6) as usize] |= 1u64 << (v & 63);
            }
            for w in words {
                write_u64(out, w);
            }
        }
    }
}

fn write_posting_list(out: &mut Vec<u8>, pl: &PostingList) {
    write_roaring(out, &pl.doc_bitmap);
    for &tf in &pl.term_max_tf {
        write_u16(out, tf);
    }
    for &fl in &pl.term_min_field_len {
        write_u32(out, fl);
    }
    encode_varint_u32(pl.blocks.len() as u32, out);
    for blk in &pl.blocks {
        write_u32(out, blk.min_doc_id);
        write_u32(out, blk.max_doc_id);
        write_u16(out, blk.doc_count);
        for &tf in &blk.block_max_tf {
            write_u16(out, tf);
        }
        for &fl in &blk.block_min_field_len {
            write_u32(out, fl);
        }
        write_bytes(out, &blk.doc_ids_varint);
        write_bytes(out, &blk.field_tfs_varint);
        write_bytes(out, &blk.positions_varint);
    }
}

fn encode_shard_payload(shard: &IndexShard) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);
    write_u16(&mut out, shard.shard_id);
    write_roaring(&mut out, &shard.live_docs);
    write_roaring(&mut out, &shard.tombstones);
    for &tot in &shard.total_field_lengths {
        write_u64(&mut out, tot);
    }

    // Sort doc records deterministically by doc_id
    let mut doc_ids: Vec<u32> = shard.doc_metas.keys().copied().collect();
    doc_ids.sort_unstable();
    encode_varint_u32(doc_ids.len() as u32, &mut out);
    for doc_id in doc_ids {
        let meta = &shard.doc_metas[&doc_id];
        let text = shard.doc_texts.get(&doc_id).cloned().unwrap_or_default();
        let lens = shard
            .field_lengths
            .get(&doc_id)
            .copied()
            .unwrap_or([0; FIELD_COUNT]);

        write_u32(&mut out, meta.doc_id.0);
        out.push(meta.format.to_u8());
        write_u32(&mut out, meta.date_yyyymmdd);
        write_u32(&mut out, meta.page_count);
        write_u32(&mut out, meta.para_count);
        write_u32(&mut out, meta.table_count);
        write_u32(&mut out, meta.eq_count);
        write_u32(&mut out, meta.image_count);
        write_u32(&mut out, meta.flags);
        for &fl in &lens {
            write_u32(&mut out, fl);
        }
        write_str(&mut out, &meta.path);
        write_str(&mut out, &meta.title);
        write_str(&mut out, &meta.author);
        write_str(&mut out, &text.title);
        write_str(&mut out, &text.heading);
        write_str(&mut out, &text.body);
        write_str(&mut out, &text.table_cell);
        write_str(&mut out, &text.footnote);
    }

    // Term postings (sorted deterministically by term)
    let mut terms: Vec<&String> = shard.term_postings.keys().collect();
    terms.sort();
    encode_varint_u32(terms.len() as u32, &mut out);
    for term in terms {
        write_str(&mut out, term);
        write_posting_list(&mut out, &shard.term_postings[term]);
    }

    // Choseong postings (sorted deterministically by key)
    let mut chos: Vec<&String> = shard.choseong_postings.keys().collect();
    chos.sort();
    encode_varint_u32(chos.len() as u32, &mut out);
    for cho in chos {
        write_str(&mut out, cho);
        write_posting_list(&mut out, &shard.choseong_postings[cho]);
    }

    out
}

/// Encodes a [`ShardedInvertedIndex`] into a deterministic `H2CI` binary buffer
/// with shard directory and IEEE CRC-32 checksum.
pub fn encode_corpus_h2ci(index: &ShardedInvertedIndex) -> Vec<u8> {
    let shard_count = index.shard_count();
    let mut shard_blobs: Vec<Vec<u8>> = Vec::with_capacity(shard_count);
    let mut total_shard_bytes = 0usize;
    for shard in index.shards() {
        let blob = encode_shard_payload(shard);
        total_shard_bytes += blob.len();
        shard_blobs.push(blob);
    }

    let shard_dir_offset = H2CI_HEADER_LEN + total_shard_bytes;
    let dir_bytes_len = shard_count * H2CI_SHARD_DIR_ENTRY_LEN;
    let payload_len = total_shard_bytes + dir_bytes_len;

    let mut out = Vec::with_capacity(H2CI_HEADER_LEN + payload_len);
    out.extend_from_slice(H2CI_MAGIC);
    write_u16(&mut out, H2CI_VERSION);
    write_u16(&mut out, shard_count as u16);
    write_u32(
        &mut out,
        index.total_live_docs().min(u64::from(u32::MAX)) as u32,
    );
    write_u32(&mut out, index.next_doc_id());
    write_u32(&mut out, 0u32); // reserved flags
    write_u32(&mut out, payload_len as u32);
    write_u32(&mut out, shard_dir_offset as u32);
    write_u32(&mut out, 0u32); // placeholder CRC32

    // Write shard payloads and record directory offsets
    let mut dir_entries: Vec<H2ciShardDirectoryEntry> = Vec::with_capacity(shard_count);
    for (shard, blob) in index.shards().iter().zip(shard_blobs.iter()) {
        let offset = out.len() as u32;
        out.extend_from_slice(blob);
        dir_entries.push(H2ciShardDirectoryEntry {
            shard_id: shard.shard_id(),
            offset,
            length: blob.len() as u32,
            live_docs: shard.live_doc_count().min(u64::from(u32::MAX)) as u32,
            tombstones: shard.tombstone_count().min(u64::from(u32::MAX)) as u32,
            term_count: shard.term_postings.len().min(u32::MAX as usize) as u32,
        });
    }

    // Write shard directory table
    for entry in dir_entries {
        write_u16(&mut out, entry.shard_id);
        write_u16(&mut out, 0u16);
        write_u32(&mut out, entry.offset);
        write_u32(&mut out, entry.length);
        write_u32(&mut out, entry.live_docs);
        write_u32(&mut out, entry.tombstones);
        write_u32(&mut out, entry.term_count);
    }

    // Patch IEEE CRC-32 at [28..32]
    let crc = compute_h2ci_crc32(&out[0..28], &out[H2CI_HEADER_LEN..]);
    out[28..32].copy_from_slice(&crc.to_le_bytes());
    out
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], CorpusCodecError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(CorpusCodecError::UnexpectedEof {
                offset: self.pos,
                needed: n,
            })?;
        if end > self.data.len() {
            return Err(CorpusCodecError::UnexpectedEof {
                offset: self.pos,
                needed: n,
            });
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, CorpusCodecError> {
        Ok(self.take(1)?[0])
    }

    fn read_u16(&mut self) -> Result<u16, CorpusCodecError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, CorpusCodecError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, CorpusCodecError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_varint(&mut self) -> Result<u32, CorpusCodecError> {
        decode_varint_u32(self.data, &mut self.pos)
            .ok_or(CorpusCodecError::CorruptPayload("malformed varint"))
    }

    fn read_bytes(&mut self) -> Result<Vec<u8>, CorpusCodecError> {
        let len = self.read_varint()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    fn read_str(&mut self, field: &'static str) -> Result<String, CorpusCodecError> {
        let len = self.read_varint()? as usize;
        let raw = self.take(len)?;
        std::str::from_utf8(raw)
            .map(ToOwned::to_owned)
            .map_err(|_| CorpusCodecError::InvalidUtf8(field))
    }

    fn read_roaring(&mut self) -> Result<RoaringBitSet, CorpusCodecError> {
        let chunk_count = self.read_varint()? as usize;
        let mut bs = RoaringBitSet::new();
        for _ in 0..chunk_count {
            let hi = u32::from(self.read_u16()?) << 16;
            let tag = self.read_u8()?;
            match tag {
                ROARING_TAG_ARRAY => {
                    let n = usize::from(self.read_u16()?);
                    for _ in 0..n {
                        let lo = u32::from(self.read_u16()?);
                        bs.insert(hi | lo);
                    }
                }
                ROARING_TAG_RUN => {
                    let n = usize::from(self.read_u16()?);
                    for _ in 0..n {
                        let start = u32::from(self.read_u16()?);
                        let len_m1 = u32::from(self.read_u16()?);
                        let end = start.saturating_add(len_m1).min(0xFFFF);
                        bs.insert_range(hi | start, hi | end);
                    }
                }
                ROARING_TAG_BITMAP => {
                    for w_idx in 0..BITMAP_WORDS {
                        let mut word = self.read_u64()?;
                        let base = (w_idx as u32) << 6;
                        while word != 0 {
                            let tz = word.trailing_zeros();
                            bs.insert(hi | (base | tz));
                            word &= word - 1;
                        }
                    }
                }
                _ => {
                    return Err(CorpusCodecError::CorruptPayload(
                        "unknown Roaring container tag",
                    ));
                }
            }
        }
        bs.optimize();
        Ok(bs)
    }

    fn read_posting_list(&mut self) -> Result<PostingList, CorpusCodecError> {
        let doc_bitmap = self.read_roaring()?;
        let mut term_max_tf = [0u16; FIELD_COUNT];
        for slot in &mut term_max_tf {
            *slot = self.read_u16()?;
        }
        let mut term_min_field_len = [u32::MAX; FIELD_COUNT];
        for slot in &mut term_min_field_len {
            *slot = self.read_u32()?;
        }
        let block_count = self.read_varint()? as usize;
        let mut blocks = Vec::with_capacity(block_count.min(1024));
        for _ in 0..block_count {
            let min_doc_id = self.read_u32()?;
            let max_doc_id = self.read_u32()?;
            let doc_count = self.read_u16()?;
            let mut block_max_tf = [0u16; FIELD_COUNT];
            for slot in &mut block_max_tf {
                *slot = self.read_u16()?;
            }
            let mut block_min_field_len = [u32::MAX; FIELD_COUNT];
            for slot in &mut block_min_field_len {
                *slot = self.read_u32()?;
            }
            let doc_ids_varint = self.read_bytes()?;
            let field_tfs_varint = self.read_bytes()?;
            let positions_varint = self.read_bytes()?;
            blocks.push(PostingBlock {
                min_doc_id,
                max_doc_id,
                doc_count,
                block_max_tf,
                block_min_field_len,
                doc_ids_varint,
                field_tfs_varint,
                positions_varint,
            });
        }
        Ok(PostingList {
            doc_bitmap,
            blocks,
            term_max_tf,
            term_min_field_len,
        })
    }
}

fn decode_shard_payload(bytes: &[u8]) -> Result<IndexShard, CorpusCodecError> {
    let mut r = BinReader::new(bytes);
    let shard_id = r.read_u16()?;
    let live_docs = r.read_roaring()?;
    let tombstones = r.read_roaring()?;
    let mut total_field_lengths = [0u64; FIELD_COUNT];
    for slot in &mut total_field_lengths {
        *slot = r.read_u64()?;
    }

    let doc_count = r.read_varint()? as usize;
    let mut doc_metas = HashMap::with_capacity(doc_count.min(4096));
    let mut doc_texts = HashMap::with_capacity(doc_count.min(4096));
    let mut field_lengths = HashMap::with_capacity(doc_count.min(4096));

    for _ in 0..doc_count {
        let raw_id = r.read_u32()?;
        let fmt_raw = r.read_u8()?;
        let format = CorpusDocFormat::from_u8(fmt_raw)
            .ok_or(CorpusCodecError::CorruptPayload("invalid CorpusDocFormat"))?;
        let date_yyyymmdd = r.read_u32()?;
        let page_count = r.read_u32()?;
        let para_count = r.read_u32()?;
        let table_count = r.read_u32()?;
        let eq_count = r.read_u32()?;
        let image_count = r.read_u32()?;
        let flags = r.read_u32()?;
        let mut lens = [0u32; FIELD_COUNT];
        for slot in &mut lens {
            *slot = r.read_u32()?;
        }
        let path = r.read_str("meta.path")?;
        let title = r.read_str("meta.title")?;
        let author = r.read_str("meta.author")?;
        let text_title = r.read_str("text.title")?;
        let text_heading = r.read_str("text.heading")?;
        let text_body = r.read_str("text.body")?;
        let text_table = r.read_str("text.table_cell")?;
        let text_footnote = r.read_str("text.footnote")?;

        doc_metas.insert(
            raw_id,
            CorpusDocMeta {
                doc_id: CorpusDocId(raw_id),
                path,
                format,
                title,
                author,
                date_yyyymmdd,
                page_count,
                para_count,
                table_count,
                eq_count,
                image_count,
                flags,
            },
        );
        doc_texts.insert(
            raw_id,
            StoredDocText {
                title: text_title,
                heading: text_heading,
                body: text_body,
                table_cell: text_table,
                footnote: text_footnote,
            },
        );
        field_lengths.insert(raw_id, lens);
    }

    let term_count = r.read_varint()? as usize;
    let mut term_postings = HashMap::with_capacity(term_count.min(4096));
    for _ in 0..term_count {
        let term = r.read_str("term")?;
        let pl = r.read_posting_list()?;
        term_postings.insert(term, pl);
    }

    let cho_count = r.read_varint()? as usize;
    let mut choseong_postings = HashMap::with_capacity(cho_count.min(4096));
    for _ in 0..cho_count {
        let cho = r.read_str("choseong")?;
        let pl = r.read_posting_list()?;
        choseong_postings.insert(cho, pl);
    }

    let mut shard = IndexShard {
        shard_id,
        live_docs,
        tombstones,
        doc_metas,
        doc_texts,
        field_lengths,
        total_field_lengths,
        term_postings,
        choseong_postings,
        bk_tree: BkTree::new(MetricSpace::Jamo),
    };
    shard.rebuild_bk_tree();
    Ok(shard)
}

/// Decodes a validated `H2CI` binary buffer back into a [`ShardedInvertedIndex`].
pub fn decode_corpus_h2ci(bytes: &[u8]) -> Result<ShardedInvertedIndex, CorpusCodecError> {
    let view = H2ciZeroCopyView::parse(bytes)?;
    let hdr = view.header();
    let shard_count = usize::from(hdr.shard_count);
    let mut shards = Vec::with_capacity(shard_count);
    for idx in 0..shard_count {
        let slice =
            view.shard_payload_slice(idx)
                .ok_or(CorpusCodecError::InvalidShardDirectory(
                    "missing shard slice",
                ))?;
        shards.push(decode_shard_payload(slice)?);
    }

    Ok(ShardedInvertedIndex {
        shards,
        next_doc_id: hdr.next_doc_id.max(1),
    })
}

/// Summarizes the container kinds (`(arrays, bitmaps, runs)`) inside a Roaring bitset.
pub fn summarize_roaring_containers(bs: &RoaringBitSet) -> (usize, usize, usize) {
    let mut arrays = 0usize;
    let mut bitmaps = 0usize;
    let mut runs = 0usize;
    for (_, kind) in bs.container_kinds() {
        match kind {
            ContainerKind::Array => arrays += 1,
            ContainerKind::Bitmap => bitmaps += 1,
            ContainerKind::Run => runs += 1,
        }
    }
    (arrays, bitmaps, runs)
}

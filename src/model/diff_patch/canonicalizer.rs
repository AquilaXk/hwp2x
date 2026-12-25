//! Lossless Document AST Canonicalizer, Style Deduplicator, Optional Unicode NFC
//! Normalizer, Unreferenced `BinData` Pruner, and Semantic Equivalence Verifier.
//!
//! Guarantees that canonicalizing a [`Document`]:
//! 1. Deduplicates identical `BorderFill`, `ParaShape`, and `CharShape` definitions
//!    (and optionally prunes unreferenced definitions while preserving slot `0`) with
//!    complete reference remapping across `DocInfo`, sections, headers, footers, master
//!    pages, nested tables, text boxes, shapes, and footnotes.
//! 2. Strips zero-length ghost runs (`text.is_empty() && control.is_none()`).
//! 3. Merges adjacent text runs sharing the same `char_shape_id` (both `control.is_none()`).
//! 4. Optionally normalizes UTF-8 text to Unicode NFC (pure-Rust Hangul Jamo + Latin/Kana
//!    canonical composition, zero external dependencies, 100% `wasm32`-safe).
//! 5. Prunes unreferenced `BinDataItem`s (with optional dense ID remapping on `Picture`/`Emf`).
//! 6. Verifies the semantic equivalence invariant before committing, guaranteeing zero
//!    loss of visible text, controls, or resolved styling.

use crate::model::Document;
use crate::model::diff_patch::patience_myers::HashBuffer;
use crate::model::diff_patch::{
    PatchError, alignment_code, apply_target_code, border_line_kind_code, hash_to_hex,
    heading_kind_code, line_spacing_kind_code, underline_code, vertical_mode_code,
};
use crate::model::docinfo::{BinDataItem, BorderEdge, BorderFill, CharShape, DocInfo, ParaShape};
use crate::model::paragraph::{
    ChartKind, FieldKind, InlineControl, Paragraph, Run, ShapeKind, TextBoxObject,
};
use crate::model::preservation::sha256_digest;
use crate::model::section::Section;
use crate::model::table::{Table, TableCell, TextWrapMode, VerticalAlign};
use crate::model::visitor::{
    BinDataRefCollector, DocumentVisitor, DocumentVisitorMut, StyleRemapper, VisitControl,
    walk_document, walk_document_mut,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

// ── Configuration & Reports ─────────────────────────────────────────────────

/// Configuration flags governing [`canonicalize_document_with_config`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalizeConfig {
    /// Merge adjacent text runs with identical `char_shape_id` and `control.is_none()`.
    pub merge_adjacent_runs: bool,
    /// Remove empty runs (`text.is_empty() && control.is_none()`).
    pub strip_ghost_runs: bool,
    /// Deduplicate identical `BorderFill`, `ParaShape`, and `CharShape` entries with full remapping.
    pub deduplicate_styles: bool,
    /// Remove unreferenced `BorderFill`, `ParaShape`, and `CharShape` entries (slot 0 preserved).
    pub prune_unused_styles: bool,
    /// Prune `DocInfo.bin_data` entries never referenced by any `Picture` or `Emf` control.
    pub prune_unreferenced_bin_data: bool,
    /// Compact surviving `BinDataItem.id`s to `1..=N` and remap `Picture`/`Emf` references.
    pub compact_bin_data_ids: bool,
    /// Normalize text strings to Unicode NFC (Hangul Jamo composition + Latin/Kana primary composites).
    pub normalize_unicode_nfc: bool,
    /// Normalize `Section.index` to `0..sections.len()` and `Table.row_count` to `rows.len()`.
    pub normalize_structural_indices: bool,
    /// Verify semantic equivalence invariant before committing canonicalization.
    pub verify_semantic_equivalence: bool,
}

impl Default for CanonicalizeConfig {
    fn default() -> Self {
        Self {
            merge_adjacent_runs: true,
            strip_ghost_runs: true,
            deduplicate_styles: true,
            prune_unused_styles: true,
            prune_unreferenced_bin_data: true,
            compact_bin_data_ids: true,
            normalize_unicode_nfc: false,
            normalize_structural_indices: true,
            verify_semantic_equivalence: true,
        }
    }
}

/// Detailed telemetry returned by [`canonicalize_document`] and [`canonicalize_document_with_config`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalizeReport {
    pub adjacent_runs_merged: usize,
    pub ghost_runs_stripped: usize,
    pub char_shapes_before: usize,
    pub char_shapes_after: usize,
    pub para_shapes_before: usize,
    pub para_shapes_after: usize,
    pub border_fills_before: usize,
    pub border_fills_after: usize,
    pub bin_data_before: usize,
    pub bin_data_after: usize,
    pub bin_data_pruned_ids: Vec<u16>,
    pub unicode_nfc_strings_normalized: usize,
    pub references_remapped: usize,
    pub char_shape_remap: BTreeMap<u16, u16>,
    pub para_shape_remap: BTreeMap<u16, u16>,
    pub border_fill_remap: BTreeMap<u16, u16>,
    pub bin_data_remap: BTreeMap<u16, u16>,
    pub semantic_digest_before: [u8; 32],
    pub semantic_digest_after: [u8; 32],
    pub semantic_equivalent: bool,
}

impl CanonicalizeReport {
    /// Total style definitions removed via deduplication and/or unused-style pruning.
    pub fn total_styles_removed(&self) -> usize {
        self.char_shapes_before
            .saturating_sub(self.char_shapes_after)
            + self
                .para_shapes_before
                .saturating_sub(self.para_shapes_after)
            + self
                .border_fills_before
                .saturating_sub(self.border_fills_after)
    }

    /// Returns `true` if canonicalization made no mutations at all (already canonical).
    pub fn is_already_canonical(&self) -> bool {
        self.adjacent_runs_merged == 0
            && self.ghost_runs_stripped == 0
            && self.total_styles_removed() == 0
            && self.bin_data_pruned_ids.is_empty()
            && self.unicode_nfc_strings_normalized == 0
            && self.references_remapped == 0
    }
}

/// Result of [`verify_semantic_equivalence`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticEquivalenceReport {
    pub equivalent: bool,
    pub section_count_equal: bool,
    pub paragraph_counts_equal: bool,
    pub table_count_equal: bool,
    pub plain_text_equal: bool,
    pub semantic_digest_equal: bool,
    pub digest_before: [u8; 32],
    pub digest_after: [u8; 32],
    pub mismatch_details: Vec<String>,
}

// ── Public Entrypoints ──────────────────────────────────────────────────────

/// Losslessly canonicalize `doc` in-place using default [`CanonicalizeConfig`].
pub fn canonicalize_document(doc: &mut Document) -> Result<CanonicalizeReport, PatchError> {
    canonicalize_document_with_config(doc, &CanonicalizeConfig::default())
}

/// Losslessly canonicalize `doc` in-place under an explicit [`CanonicalizeConfig`].
///
/// Transactional: if `config.verify_semantic_equivalence` is enabled and any semantic drift
/// is detected, `doc` is left unmodified and `Err(PatchError::CanonicalizationInvariantFailed)` is returned.
pub fn canonicalize_document_with_config(
    doc: &mut Document,
    config: &CanonicalizeConfig,
) -> Result<CanonicalizeReport, PatchError> {
    let snapshot = if config.verify_semantic_equivalence {
        Some(doc.clone())
    } else {
        None
    };

    let semantic_digest_before = semantic_document_digest(doc, config.normalize_unicode_nfc);
    let mut work = doc.clone();

    let mut report = CanonicalizeReport {
        char_shapes_before: work.doc_info.char_shapes.len(),
        para_shapes_before: work.doc_info.para_shapes.len(),
        border_fills_before: work.doc_info.border_fills.len(),
        bin_data_before: work.doc_info.bin_data.len(),
        semantic_digest_before,
        ..CanonicalizeReport::default()
    };

    // Pass 1: Optional Unicode NFC normalization (before run merging/hashing)
    if config.normalize_unicode_nfc {
        report.unicode_nfc_strings_normalized = normalize_document_nfc(&mut work);
    }

    // Pass 2: Strip zero-length ghost runs first so dead CharShape references vanish before style GC
    if config.strip_ghost_runs {
        let mut stripper = GhostRunStripper::default();
        walk_document_mut(&mut work, &mut stripper);
        report.ghost_runs_stripped = stripper.stripped;
    }

    // Pass 3: Deduplicate / prune BorderFill, ParaShape, and CharShape with full reference remapping
    if config.deduplicate_styles || config.prune_unused_styles {
        let style_res = deduplicate_and_compact_styles(
            &mut work,
            config.deduplicate_styles,
            config.prune_unused_styles,
        );
        report.border_fill_remap = style_res.border_fill_remap;
        report.para_shape_remap = style_res.para_shape_remap;
        report.char_shape_remap = style_res.char_shape_remap;
        report.references_remapped += style_res.references_remapped;
    }

    // Pass 4: Merge adjacent text runs sharing the same (now deduplicated!) char_shape_id
    if config.merge_adjacent_runs {
        let mut merger = AdjacentRunMerger::default();
        walk_document_mut(&mut work, &mut merger);
        report.adjacent_runs_merged = merger.merged;
    }

    // Pass 5: Prune unreferenced BinData items and optionally compact BinData IDs
    if config.prune_unreferenced_bin_data {
        let bin_res = prune_unreferenced_bin_data(&mut work, config.compact_bin_data_ids);
        report.bin_data_pruned_ids = bin_res.pruned_ids;
        report.bin_data_remap = bin_res.remap;
        report.references_remapped += bin_res.references_remapped;
    }

    // Pass 6: Normalize structural indices (Section.index, Table.row_count)
    if config.normalize_structural_indices {
        normalize_structural_indices(&mut work);
    }

    report.char_shapes_after = work.doc_info.char_shapes.len();
    report.para_shapes_after = work.doc_info.para_shapes.len();
    report.border_fills_after = work.doc_info.border_fills.len();
    report.bin_data_after = work.doc_info.bin_data.len();

    let semantic_digest_after = semantic_document_digest(&work, config.normalize_unicode_nfc);
    report.semantic_digest_after = semantic_digest_after;

    if let Some(orig) = snapshot {
        let eq = verify_semantic_equivalence(&orig, &work, config.normalize_unicode_nfc);
        report.semantic_equivalent = eq.equivalent;
        if !eq.equivalent {
            return Err(PatchError::CanonicalizationInvariantFailed(
                eq.mismatch_details.join("; "),
            ));
        }
    } else {
        report.semantic_equivalent = semantic_digest_before == semantic_digest_after;
    }

    *doc = work;
    Ok(report)
}

// ── Pass 2 & Pass 4: Ghost Run Stripping & Adjacent Run Merging ─────────────

#[derive(Default)]
struct GhostRunStripper {
    stripped: usize,
}

impl DocumentVisitorMut for GhostRunStripper {
    fn visit_paragraph_mut(&mut self, para: &mut Paragraph) -> VisitControl {
        let before = para.runs.len();
        para.runs
            .retain(|r| !(r.text.is_empty() && r.control.is_none()));
        self.stripped += before.saturating_sub(para.runs.len());
        VisitControl::Continue
    }
}

#[derive(Default)]
struct AdjacentRunMerger {
    merged: usize,
}

impl DocumentVisitorMut for AdjacentRunMerger {
    fn visit_paragraph_mut(&mut self, para: &mut Paragraph) -> VisitControl {
        if para.runs.len() < 2 {
            return VisitControl::Continue;
        }
        let mut out: Vec<Run> = Vec::with_capacity(para.runs.len());
        for run in para.runs.drain(..) {
            if run.control.is_none()
                && let Some(prev) = out.last_mut()
                && prev.control.is_none()
                && prev.char_shape_id == run.char_shape_id
            {
                prev.text.push_str(&run.text);
                self.merged += 1;
                continue;
            }
            out.push(run);
        }
        para.runs = out;
        VisitControl::Continue
    }
}

// ── Pass 3: BorderFill / ParaShape / CharShape Deduplication & Remapping ────

struct StyleCompactionOutput {
    border_fill_remap: BTreeMap<u16, u16>,
    para_shape_remap: BTreeMap<u16, u16>,
    char_shape_remap: BTreeMap<u16, u16>,
    references_remapped: usize,
}

#[derive(Default)]
struct LiveRefCollector {
    para_shapes: BTreeSet<u16>,
    char_shapes: BTreeSet<u16>,
    border_fills: BTreeSet<u16>,
}

impl DocumentVisitor for LiveRefCollector {
    fn visit_paragraph(&mut self, para: &Paragraph) -> VisitControl {
        self.para_shapes.insert(para.para_shape_id);
        VisitControl::Continue
    }

    fn visit_run(&mut self, run: &Run) -> VisitControl {
        self.char_shapes.insert(run.char_shape_id);
        VisitControl::Continue
    }

    fn visit_table(&mut self, table: &Table) -> VisitControl {
        self.border_fills.insert(table.border_fill_id);
        VisitControl::Continue
    }

    fn visit_table_cell(&mut self, cell: &TableCell) -> VisitControl {
        self.border_fills.insert(cell.border_fill_id);
        VisitControl::Continue
    }

    fn visit_text_box(&mut self, tb: &TextBoxObject) -> VisitControl {
        self.border_fills.insert(tb.border_fill_id);
        VisitControl::Continue
    }
}

fn deduplicate_and_compact_styles(
    doc: &mut Document,
    deduplicate: bool,
    prune_unused: bool,
) -> StyleCompactionOutput {
    let mut live = LiveRefCollector::default();
    live.para_shapes.insert(0);
    live.char_shapes.insert(0);
    live.border_fills.insert(0);
    for st in &doc.doc_info.styles {
        live.para_shapes.insert(st.para_shape_id);
        live.char_shapes.insert(st.char_shape_id);
    }
    walk_document(doc, &mut live);

    // Transitively mark border_fills used by live ParaShapes & live CharShapes
    for ps in &doc.doc_info.para_shapes {
        if !prune_unused || live.para_shapes.contains(&ps.id) {
            live.border_fills.insert(ps.border_fill_id);
        }
    }
    for cs in &doc.doc_info.char_shapes {
        if (!prune_unused || live.char_shapes.contains(&cs.id))
            && let Some(bf_id) = cs.border_fill_id
        {
            live.border_fills.insert(bf_id);
        }
    }

    // Step 1: Compact BorderFills
    let (new_bfs, bf_remap) = compact_table_entries(
        &doc.doc_info.border_fills,
        |bf| bf.id,
        |bf, new_id| bf.id = new_id,
        |bf| {
            let mut k = bf.clone();
            k.id = 0;
            k
        },
        &live.border_fills,
        deduplicate,
        prune_unused,
    );
    doc.doc_info.border_fills = new_bfs;

    // Step 2: Remap border_fill_id inside ParaShapes & CharShapes BEFORE deduplicating them
    // so ParaShapes/CharShapes that only differed by duplicate BorderFill IDs also coalesce!
    let mut remapped = 0usize;
    for ps in &mut doc.doc_info.para_shapes {
        if let Some(&new_bf) = bf_remap.get(&ps.border_fill_id)
            && ps.border_fill_id != new_bf
        {
            ps.border_fill_id = new_bf;
            remapped += 1;
        }
    }
    for cs in &mut doc.doc_info.char_shapes {
        if let Some(bf_id) = &mut cs.border_fill_id
            && let Some(&new_bf) = bf_remap.get(bf_id)
            && *bf_id != new_bf
        {
            *bf_id = new_bf;
            remapped += 1;
        }
    }

    // Step 3: Compact ParaShapes
    let (new_ps, ps_remap) = compact_table_entries(
        &doc.doc_info.para_shapes,
        |ps| ps.id,
        |ps, new_id| ps.id = new_id,
        |ps| {
            let mut k = ps.clone();
            k.id = 0;
            k.raw_attrs = k.encode_hwp5_attrs();
            k.raw_data = None;
            k
        },
        &live.para_shapes,
        deduplicate,
        prune_unused,
    );
    doc.doc_info.para_shapes = new_ps;

    // Step 4: Compact CharShapes
    let (new_cs, cs_remap) = compact_table_entries(
        &doc.doc_info.char_shapes,
        |cs| cs.id,
        |cs, new_id| cs.id = new_id,
        |cs| {
            let mut k = cs.clone();
            k.id = 0;
            k.raw_attr = k.encode_hwp5_attr();
            k.raw_data = None;
            k
        },
        &live.char_shapes,
        deduplicate,
        prune_unused,
    );
    doc.doc_info.char_shapes = new_cs;

    // Step 5: Remap StyleDefs and the entire document AST (without double-remapping DocInfo shapes)
    for st in &mut doc.doc_info.styles {
        if let Some(&new_ps_id) = ps_remap.get(&st.para_shape_id)
            && st.para_shape_id != new_ps_id
        {
            st.para_shape_id = new_ps_id;
            remapped += 1;
        }
        if let Some(&new_cs_id) = cs_remap.get(&st.char_shape_id)
            && st.char_shape_id != new_cs_id
        {
            st.char_shape_id = new_cs_id;
            remapped += 1;
        }
    }

    let cs_hm: HashMap<u16, u16> = cs_remap.iter().map(|(&k, &v)| (k, v)).collect();
    let ps_hm: HashMap<u16, u16> = ps_remap.iter().map(|(&k, &v)| (k, v)).collect();
    let bf_hm: HashMap<u16, u16> = bf_remap.iter().map(|(&k, &v)| (k, v)).collect();

    let mut remapper = StyleRemapper {
        char_shape_map: cs_hm,
        para_shape_map: ps_hm,
        border_fill_map: bf_hm,
        ..StyleRemapper::default()
    };
    walk_document_mut(doc, &mut remapper);
    remapped += remapper.remapped_count;

    StyleCompactionOutput {
        border_fill_remap: bf_remap,
        para_shape_remap: ps_remap,
        char_shape_remap: cs_remap,
        references_remapped: remapped,
    }
}

fn compact_table_entries<T, GetId, SetId, CanonFn>(
    entries: &[T],
    get_id: GetId,
    set_id: SetId,
    canon_fn: CanonFn,
    live_ids: &BTreeSet<u16>,
    deduplicate: bool,
    prune_unused: bool,
) -> (Vec<T>, BTreeMap<u16, u16>)
where
    T: Clone + PartialEq,
    GetId: Fn(&T) -> u16,
    SetId: Fn(&mut T, u16),
    CanonFn: Fn(&T) -> T,
{
    let mut out: Vec<T> = Vec::with_capacity(entries.len());
    let mut canon: Vec<T> = Vec::with_capacity(entries.len());
    let mut remap: BTreeMap<u16, u16> = BTreeMap::new();

    for entry in entries {
        let orig_id = get_id(entry);
        if prune_unused && orig_id != 0 && !live_ids.contains(&orig_id) {
            continue;
        }
        let key = canon_fn(entry);
        if deduplicate
            && orig_id != 0
            && let Some(existing_idx) = canon.iter().position(|c| *c == key)
        {
            remap.insert(orig_id, existing_idx as u16);
            continue;
        }
        let new_id = out.len() as u16;
        let mut stored = entry.clone();
        set_id(&mut stored, new_id);
        out.push(stored);
        canon.push(key);
        remap.insert(orig_id, new_id);
    }

    (out, remap)
}

// ── Pass 5: Unreferenced BinData Pruning & ID Compaction ────────────────────

struct BinDataPruneOutput {
    pruned_ids: Vec<u16>,
    remap: BTreeMap<u16, u16>,
    references_remapped: usize,
}

fn prune_unreferenced_bin_data(doc: &mut Document, compact_ids: bool) -> BinDataPruneOutput {
    let collector = BinDataRefCollector::collect(doc);
    let pruned_ids = collector.unreferenced_in(doc);
    if pruned_ids.is_empty() && !compact_ids {
        return BinDataPruneOutput {
            pruned_ids,
            remap: BTreeMap::new(),
            references_remapped: 0,
        };
    }

    let referenced = &collector.referenced_ids;
    let mut kept: Vec<BinDataItem> = Vec::with_capacity(doc.doc_info.bin_data.len());
    let mut remap: BTreeMap<u16, u16> = BTreeMap::new();

    for item in doc.doc_info.bin_data.drain(..) {
        if !referenced.contains(&item.id) {
            continue;
        }
        let old_id = item.id;
        let new_id = if compact_ids {
            (kept.len() + 1) as u16
        } else {
            old_id
        };
        let mut stored = item;
        stored.id = new_id;
        kept.push(stored);
        remap.insert(old_id, new_id);
    }
    doc.doc_info.bin_data = kept;

    let mut references_remapped = 0usize;
    if compact_ids && remap.iter().any(|(&k, &v)| k != v) {
        let bin_hm: HashMap<u16, u16> = remap.iter().map(|(&k, &v)| (k, v)).collect();
        let mut remapper = StyleRemapper {
            bin_item_map: bin_hm,
            ..StyleRemapper::default()
        };
        walk_document_mut(doc, &mut remapper);
        references_remapped = remapper.remapped_count;
    }

    BinDataPruneOutput {
        pruned_ids,
        remap,
        references_remapped,
    }
}

// ── Pass 6: Structural Index Normalization ──────────────────────────────────

fn normalize_structural_indices(doc: &mut Document) {
    for (idx, sec) in doc.sections.iter_mut().enumerate() {
        sec.index = idx;
    }
    struct TableCountNormalizer;
    impl DocumentVisitorMut for TableCountNormalizer {
        fn visit_table_mut(&mut self, table: &mut Table) -> VisitControl {
            table.row_count = table.rows.len() as u16;
            VisitControl::Continue
        }
    }
    walk_document_mut(doc, &mut TableCountNormalizer);
}

// ── Pure-Rust Unicode NFC Normalizer (Hangul Jamo + Latin/Kana Composites) ──

/// Normalize a UTF-8 string to Unicode Normalization Form C (NFC) in pure Rust.
///
/// Covers:
/// - Algorithmic Hangul Jamo composition (`U+1100..=1112` + `U+1161..=1175` [+ `U+11A8..=11C2`]
///   -> precomposed Hangul Syllables `U+AC00..=D7A3`, per Unicode Standard §3.12)
/// - Canonical Combining Class (CCC) ordering of combining mark sequences
/// - Primary canonical composition for Latin accented letters (`U+00C0..=017F`, `U+1E00..=1EFF`)
///   and Japanese Hiragana/Katakana Dakuten (`U+3099`) & Handakuten (`U+309A`).
pub fn normalize_nfc(input: &str) -> String {
    if input.is_ascii() {
        return input.to_string();
    }

    // Step 1: Canonical combining class reordering on adjacent combining sequences
    let mut chars: Vec<char> = input.chars().collect();
    reorder_combining_marks(&mut chars);

    // Step 2: Algorithmic Hangul composition + primary starter+combining composition
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    for ch in chars {
        if let Some(last) = out.last_mut() {
            // Hangul L + V -> LV
            if let Some(lv) = compose_hangul_lv(*last, ch) {
                *last = lv;
                continue;
            }
            // Hangul LV + T -> LVT
            if let Some(lvt) = compose_hangul_lvt(*last, ch) {
                *last = lvt;
                continue;
            }
        }

        let ccc = combining_class(ch);
        if ccc > 0 {
            // Find the last starter (CCC == 0) with no blocking combining mark of >= CCC
            if let Some(starter_idx) = find_unblocked_starter(&out, ccc)
                && let Some(composed) = compose_primary(out[starter_idx], ch)
            {
                out[starter_idx] = composed;
                continue;
            }
        }

        out.push(ch);
    }

    out.into_iter().collect()
}

fn reorder_combining_marks(chars: &mut [char]) {
    let mut i = 0usize;
    while i < chars.len() {
        if combining_class(chars[i]) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && combining_class(chars[i]) > 0 {
            i += 1;
        }
        // Stable insertion sort by CCC over `chars[start..i]`
        for k in (start + 1)..i {
            let key = chars[k];
            let key_ccc = combining_class(key);
            let mut j = k;
            while j > start && combining_class(chars[j - 1]) > key_ccc {
                chars[j] = chars[j - 1];
                j -= 1;
            }
            chars[j] = key;
        }
    }
}

fn find_unblocked_starter(out: &[char], ch_ccc: u8) -> Option<usize> {
    let mut idx = out.len();
    while idx > 0 {
        idx -= 1;
        let c = combining_class(out[idx]);
        if c == 0 {
            return Some(idx);
        }
        if c >= ch_ccc {
            return None;
        }
    }
    None
}

#[inline]
fn compose_hangul_lv(l: char, v: char) -> Option<char> {
    const S_BASE: u32 = 0xAC00;
    const L_BASE: u32 = 0x1100;
    const V_BASE: u32 = 0x1161;
    const L_COUNT: u32 = 19;
    const V_COUNT: u32 = 21;
    const T_COUNT: u32 = 28;
    const N_COUNT: u32 = V_COUNT * T_COUNT; // 588

    let l_idx = (l as u32).checked_sub(L_BASE)?;
    let v_idx = (v as u32).checked_sub(V_BASE)?;
    if l_idx < L_COUNT && v_idx < V_COUNT {
        char::from_u32(S_BASE + (l_idx * N_COUNT) + (v_idx * T_COUNT))
    } else {
        None
    }
}

#[inline]
fn compose_hangul_lvt(lv: char, t: char) -> Option<char> {
    const S_BASE: u32 = 0xAC00;
    const S_COUNT: u32 = 11_172;
    const T_BASE: u32 = 0x11A7;
    const T_COUNT: u32 = 28;

    let s_idx = (lv as u32).checked_sub(S_BASE)?;
    let t_idx = (t as u32).checked_sub(T_BASE)?;
    if s_idx < S_COUNT && s_idx.is_multiple_of(T_COUNT) && (1..T_COUNT).contains(&t_idx) {
        char::from_u32((lv as u32) + t_idx)
    } else {
        None
    }
}

#[inline]
fn combining_class(ch: char) -> u8 {
    match ch as u32 {
        // Kana voiced / semi-voiced sound marks
        0x3099 | 0x309A => 8,
        // Overlay combining marks
        0x0334..=0x0338 => 1,
        // Cedilla / Ogonek
        0x0327 | 0x0328 => 202,
        // Below combining marks
        0x0316..=0x0319 | 0x031C..=0x0320 | 0x0323..=0x0326 | 0x0329..=0x0333 | 0x0339..=0x033C => {
            220
        }
        // Above combining marks (grave, acute, circumflex, tilde, macron, breve, dot, diaeresis, ring, caron, etc.)
        0x0300..=0x0314
        | 0x033D..=0x0344
        | 0x0346
        | 0x034A..=0x034C
        | 0x0350..=0x0352
        | 0x0357
        | 0x035B
        | 0x0363..=0x036F => 230,
        // Double combining marks
        0x035C | 0x0362 => 233,
        0x035D..=0x0361 => 234,
        _ => 0,
    }
}

fn compose_primary(starter: char, comb: char) -> Option<char> {
    match (starter, comb) {
        // Latin Grave (U+0300)
        ('A', '\u{0300}') => Some('\u{00C0}'),
        ('E', '\u{0300}') => Some('\u{00C8}'),
        ('I', '\u{0300}') => Some('\u{00CC}'),
        ('O', '\u{0300}') => Some('\u{00D2}'),
        ('U', '\u{0300}') => Some('\u{00D9}'),
        ('a', '\u{0300}') => Some('\u{00E0}'),
        ('e', '\u{0300}') => Some('\u{00E8}'),
        ('i', '\u{0300}') => Some('\u{00EC}'),
        ('o', '\u{0300}') => Some('\u{00F2}'),
        ('u', '\u{0300}') => Some('\u{00F9}'),
        // Latin Acute (U+0301)
        ('A', '\u{0301}') => Some('\u{00C1}'),
        ('C', '\u{0301}') => Some('\u{0106}'),
        ('E', '\u{0301}') => Some('\u{00C9}'),
        ('I', '\u{0301}') => Some('\u{00CD}'),
        ('N', '\u{0301}') => Some('\u{0143}'),
        ('O', '\u{0301}') => Some('\u{00D3}'),
        ('S', '\u{0301}') => Some('\u{015A}'),
        ('U', '\u{0301}') => Some('\u{00DA}'),
        ('Y', '\u{0301}') => Some('\u{00DD}'),
        ('Z', '\u{0301}') => Some('\u{0179}'),
        ('a', '\u{0301}') => Some('\u{00E1}'),
        ('c', '\u{0301}') => Some('\u{0107}'),
        ('e', '\u{0301}') => Some('\u{00E9}'),
        ('i', '\u{0301}') => Some('\u{00ED}'),
        ('n', '\u{0301}') => Some('\u{0144}'),
        ('o', '\u{0301}') => Some('\u{00F3}'),
        ('s', '\u{0301}') => Some('\u{015B}'),
        ('u', '\u{0301}') => Some('\u{00FA}'),
        ('y', '\u{0301}') => Some('\u{00FD}'),
        ('z', '\u{0301}') => Some('\u{017A}'),
        // Latin Circumflex (U+0302)
        ('A', '\u{0302}') => Some('\u{00C2}'),
        ('C', '\u{0302}') => Some('\u{0108}'),
        ('E', '\u{0302}') => Some('\u{00CA}'),
        ('G', '\u{0302}') => Some('\u{011C}'),
        ('H', '\u{0302}') => Some('\u{0124}'),
        ('I', '\u{0302}') => Some('\u{00CE}'),
        ('J', '\u{0302}') => Some('\u{0134}'),
        ('O', '\u{0302}') => Some('\u{00D4}'),
        ('S', '\u{0302}') => Some('\u{015C}'),
        ('U', '\u{0302}') => Some('\u{00DB}'),
        ('W', '\u{0302}') => Some('\u{0174}'),
        ('Y', '\u{0302}') => Some('\u{0176}'),
        ('a', '\u{0302}') => Some('\u{00E2}'),
        ('c', '\u{0302}') => Some('\u{0109}'),
        ('e', '\u{0302}') => Some('\u{00EA}'),
        ('g', '\u{0302}') => Some('\u{011D}'),
        ('h', '\u{0302}') => Some('\u{0125}'),
        ('i', '\u{0302}') => Some('\u{00EE}'),
        ('j', '\u{0302}') => Some('\u{0135}'),
        ('o', '\u{0302}') => Some('\u{00F4}'),
        ('s', '\u{0302}') => Some('\u{015D}'),
        ('u', '\u{0302}') => Some('\u{00FB}'),
        ('w', '\u{0302}') => Some('\u{0175}'),
        ('y', '\u{0302}') => Some('\u{0177}'),
        // Latin Tilde (U+0303)
        ('A', '\u{0303}') => Some('\u{00C3}'),
        ('I', '\u{0303}') => Some('\u{0128}'),
        ('N', '\u{0303}') => Some('\u{00D1}'),
        ('O', '\u{0303}') => Some('\u{00D5}'),
        ('U', '\u{0303}') => Some('\u{0168}'),
        ('a', '\u{0303}') => Some('\u{00E3}'),
        ('i', '\u{0303}') => Some('\u{0129}'),
        ('n', '\u{0303}') => Some('\u{00F1}'),
        ('o', '\u{0303}') => Some('\u{00F5}'),
        ('u', '\u{0303}') => Some('\u{0169}'),
        // Latin Macron (U+0304)
        ('A', '\u{0304}') => Some('\u{0100}'),
        ('E', '\u{0304}') => Some('\u{0112}'),
        ('I', '\u{0304}') => Some('\u{012A}'),
        ('O', '\u{0304}') => Some('\u{014C}'),
        ('U', '\u{0304}') => Some('\u{016A}'),
        ('a', '\u{0304}') => Some('\u{0101}'),
        ('e', '\u{0304}') => Some('\u{0113}'),
        ('i', '\u{0304}') => Some('\u{012B}'),
        ('o', '\u{0304}') => Some('\u{014D}'),
        ('u', '\u{0304}') => Some('\u{016B}'),
        // Latin Breve (U+0306)
        ('A', '\u{0306}') => Some('\u{0102}'),
        ('E', '\u{0306}') => Some('\u{0114}'),
        ('G', '\u{0306}') => Some('\u{011E}'),
        ('O', '\u{0306}') => Some('\u{014E}'),
        ('U', '\u{0306}') => Some('\u{016C}'),
        ('a', '\u{0306}') => Some('\u{0103}'),
        ('e', '\u{0306}') => Some('\u{0115}'),
        ('g', '\u{0306}') => Some('\u{011F}'),
        ('o', '\u{0306}') => Some('\u{014F}'),
        ('u', '\u{0306}') => Some('\u{016D}'),
        // Latin Diaeresis (U+0308)
        ('A', '\u{0308}') => Some('\u{00C4}'),
        ('E', '\u{0308}') => Some('\u{00CB}'),
        ('I', '\u{0308}') => Some('\u{00CF}'),
        ('O', '\u{0308}') => Some('\u{00D6}'),
        ('U', '\u{0308}') => Some('\u{00DC}'),
        ('Y', '\u{0308}') => Some('\u{0178}'),
        ('a', '\u{0308}') => Some('\u{00E4}'),
        ('e', '\u{0308}') => Some('\u{00EB}'),
        ('i', '\u{0308}') => Some('\u{00EF}'),
        ('o', '\u{0308}') => Some('\u{00F6}'),
        ('u', '\u{0308}') => Some('\u{00FC}'),
        ('y', '\u{0308}') => Some('\u{00FF}'),
        // Latin Ring Above (U+030A)
        ('A', '\u{030A}') => Some('\u{00C5}'),
        ('U', '\u{030A}') => Some('\u{016E}'),
        ('a', '\u{030A}') => Some('\u{00E5}'),
        ('u', '\u{030A}') => Some('\u{016F}'),
        // Latin Caron (U+030C)
        ('C', '\u{030C}') => Some('\u{010C}'),
        ('D', '\u{030C}') => Some('\u{010E}'),
        ('E', '\u{030C}') => Some('\u{011A}'),
        ('N', '\u{030C}') => Some('\u{0147}'),
        ('R', '\u{030C}') => Some('\u{0158}'),
        ('S', '\u{030C}') => Some('\u{0160}'),
        ('T', '\u{030C}') => Some('\u{0164}'),
        ('Z', '\u{030C}') => Some('\u{017D}'),
        ('c', '\u{030C}') => Some('\u{010D}'),
        ('d', '\u{030C}') => Some('\u{010F}'),
        ('e', '\u{030C}') => Some('\u{011B}'),
        ('n', '\u{030C}') => Some('\u{0148}'),
        ('r', '\u{030C}') => Some('\u{0159}'),
        ('s', '\u{030C}') => Some('\u{0161}'),
        ('t', '\u{030C}') => Some('\u{0165}'),
        ('z', '\u{030C}') => Some('\u{017E}'),
        // Latin Cedilla (U+0327) & Ogonek (U+0328)
        ('C', '\u{0327}') => Some('\u{00C7}'),
        ('c', '\u{0327}') => Some('\u{00E7}'),
        ('S', '\u{0327}') => Some('\u{015E}'),
        ('s', '\u{0327}') => Some('\u{015F}'),
        ('A', '\u{0328}') => Some('\u{0104}'),
        ('a', '\u{0328}') => Some('\u{0105}'),
        ('E', '\u{0328}') => Some('\u{0118}'),
        ('e', '\u{0328}') => Some('\u{0119}'),
        // Japanese Hiragana / Katakana Dakuten (U+3099) & Handakuten (U+309A)
        (ch, '\u{3099}') if is_kana_dakuten_base(ch) => char::from_u32((ch as u32) + 1),
        ('う', '\u{3099}') => Some('ゔ'),
        ('ウ', '\u{3099}') => Some('ヴ'),
        (ch, '\u{309A}') if is_kana_handakuten_base(ch) => char::from_u32((ch as u32) + 2),
        _ => None,
    }
}

#[inline]
fn is_kana_dakuten_base(ch: char) -> bool {
    matches!(
        ch,
        'か' | 'き'
            | 'く'
            | 'け'
            | 'こ'
            | 'さ'
            | 'し'
            | 'す'
            | 'せ'
            | 'そ'
            | 'た'
            | 'ち'
            | 'つ'
            | 'て'
            | 'と'
            | 'は'
            | 'ひ'
            | 'ふ'
            | 'へ'
            | 'ほ'
            | 'カ'
            | 'キ'
            | 'ク'
            | 'ケ'
            | 'コ'
            | 'サ'
            | 'シ'
            | 'ス'
            | 'セ'
            | 'ソ'
            | 'タ'
            | 'チ'
            | 'ツ'
            | 'テ'
            | 'ト'
            | 'ハ'
            | 'ヒ'
            | 'フ'
            | 'ヘ'
            | 'ホ'
    )
}

#[inline]
fn is_kana_handakuten_base(ch: char) -> bool {
    matches!(
        ch,
        'は' | 'ひ' | 'ふ' | 'へ' | 'ほ' | 'ハ' | 'ヒ' | 'フ' | 'ヘ' | 'ホ'
    )
}

fn normalize_string_in_place(s: &mut String, count: &mut usize) {
    if !s.is_ascii() {
        let norm = normalize_nfc(s);
        if norm != *s {
            *s = norm;
            *count += 1;
        }
    }
}

fn normalize_document_nfc(doc: &mut Document) -> usize {
    let mut count = 0usize;
    normalize_string_in_place(&mut doc.summary.title, &mut count);
    normalize_string_in_place(&mut doc.summary.author, &mut count);
    normalize_string_in_place(&mut doc.summary.subject, &mut count);
    normalize_string_in_place(&mut doc.summary.keywords, &mut count);

    struct NfcVisitor {
        count: usize,
    }
    impl DocumentVisitorMut for NfcVisitor {
        fn visit_run_mut(&mut self, run: &mut Run) -> VisitControl {
            normalize_string_in_place(&mut run.text, &mut self.count);
            VisitControl::Continue
        }

        fn visit_field_mut(
            &mut self,
            field: &mut crate::model::paragraph::FieldControl,
        ) -> VisitControl {
            normalize_string_in_place(&mut field.text, &mut self.count);
            normalize_string_in_place(&mut field.instruction, &mut self.count);
            VisitControl::Continue
        }

        fn visit_picture_mut(
            &mut self,
            pic: &mut crate::model::paragraph::PictureObject,
        ) -> VisitControl {
            normalize_string_in_place(&mut pic.alt_text, &mut self.count);
            VisitControl::Continue
        }

        fn visit_chart_mut(
            &mut self,
            chart: &mut crate::model::paragraph::ChartObject,
        ) -> VisitControl {
            normalize_string_in_place(&mut chart.title, &mut self.count);
            for cat in &mut chart.categories {
                normalize_string_in_place(cat, &mut self.count);
            }
            for s in &mut chart.series {
                normalize_string_in_place(&mut s.name, &mut self.count);
            }
            VisitControl::Continue
        }
    }

    let mut v = NfcVisitor { count: 0 };
    walk_document_mut(doc, &mut v);
    count + v.count
}

// ── Semantic Equivalence Verification ───────────────────────────────────────

/// Verify that two documents (`before` and `after`) are 100% semantically equivalent:
/// - Identical section count, per-section paragraph counts, and nested table counts
/// - Identical plain text (under optional NFC normalization)
/// - Identical coalesced semantic AST digest (resolving all `CharShape`, `ParaShape`,
///   `BorderFill`, `FontFace`, and `BinData` by value and coalescing adjacent identical-style
///   text runs & ignoring ghost runs so canonicalization transformations are invariant).
pub fn verify_semantic_equivalence(
    before: &Document,
    after: &Document,
    ignore_nfc_differences: bool,
) -> SemanticEquivalenceReport {
    let mut mismatches = Vec::new();

    let section_count_equal = before.sections.len() == after.sections.len();
    if !section_count_equal {
        mismatches.push(format!(
            "section count mismatch: {} vs {}",
            before.sections.len(),
            after.sections.len()
        ));
    }

    let paragraph_counts_equal = section_count_equal
        && before
            .sections
            .iter()
            .zip(after.sections.iter())
            .all(|(a, b)| a.paragraphs.len() == b.paragraphs.len());
    if !paragraph_counts_equal {
        mismatches.push("per-section paragraph counts differ".to_string());
    }

    let tables_before = count_tables(before);
    let tables_after = count_tables(after);
    let table_count_equal = tables_before == tables_after;
    if !table_count_equal {
        mismatches.push(format!(
            "table count mismatch: {tables_before} vs {tables_after}"
        ));
    }

    let text_before = collect_plain_text(before, ignore_nfc_differences);
    let text_after = collect_plain_text(after, ignore_nfc_differences);
    let plain_text_equal = text_before == text_after;
    if !plain_text_equal {
        mismatches.push(format!(
            "plain text diverged ({} bytes vs {} bytes)",
            text_before.len(),
            text_after.len()
        ));
    }

    let digest_before = semantic_document_digest(before, ignore_nfc_differences);
    let digest_after = semantic_document_digest(after, ignore_nfc_differences);
    let semantic_digest_equal = digest_before == digest_after;
    if !semantic_digest_equal {
        mismatches.push(format!(
            "semantic AST digest mismatch: {} vs {}",
            &hash_to_hex(&digest_before)[..16],
            &hash_to_hex(&digest_after)[..16]
        ));
    }

    let equivalent = section_count_equal
        && paragraph_counts_equal
        && table_count_equal
        && plain_text_equal
        && semantic_digest_equal;

    SemanticEquivalenceReport {
        equivalent,
        section_count_equal,
        paragraph_counts_equal,
        table_count_equal,
        plain_text_equal,
        semantic_digest_equal,
        digest_before,
        digest_after,
        mismatch_details: mismatches,
    }
}

fn count_tables(doc: &Document) -> usize {
    #[derive(Default)]
    struct Counter {
        tables: usize,
    }
    impl DocumentVisitor for Counter {
        fn visit_table(&mut self, _table: &Table) -> VisitControl {
            self.tables += 1;
            VisitControl::Continue
        }
    }
    let mut c = Counter::default();
    walk_document(doc, &mut c);
    c.tables
}

fn collect_plain_text(doc: &Document, apply_nfc: bool) -> String {
    let mut out = String::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            let t = p.plain_text();
            if apply_nfc {
                out.push_str(&normalize_nfc(&t));
            } else {
                out.push_str(&t);
            }
            out.push('\n');
        }
    }
    out
}

/// Compute a canonical, ID-independent, run-coalesced SHA-256 semantic digest of `doc`.
pub fn semantic_document_digest(doc: &Document, apply_nfc: bool) -> [u8; 32] {
    let mut h = HashBuffer::with_capacity(2048);
    let di = &doc.doc_info;
    h.push_bytes(b"SEM1");
    feed_sem_str(&mut h, &doc.summary.title, apply_nfc);
    feed_sem_str(&mut h, &doc.summary.author, apply_nfc);
    feed_sem_str(&mut h, &doc.summary.subject, apply_nfc);
    feed_sem_str(&mut h, &doc.summary.keywords, apply_nfc);
    h.push_u32(doc.sections.len() as u32);
    for sec in &doc.sections {
        feed_sem_section(&mut h, di, sec, apply_nfc);
    }
    h.finish_sha256()
}

fn feed_sem_str(h: &mut HashBuffer, s: &str, apply_nfc: bool) {
    if apply_nfc && !s.is_ascii() {
        let norm = normalize_nfc(s);
        h.push_str(&norm);
    } else {
        h.push_str(s);
    }
}

fn feed_sem_border_edge(h: &mut HashBuffer, e: BorderEdge) {
    h.push_u8(border_line_kind_code(e.kind));
    h.push_unit(e.width);
    h.push_color(e.color);
}

fn feed_sem_border_fill(h: &mut HashBuffer, di: &DocInfo, bf_id: u16) {
    let bf: BorderFill = di.border_fill(bf_id);
    feed_sem_border_edge(h, bf.left);
    feed_sem_border_edge(h, bf.right);
    feed_sem_border_edge(h, bf.top);
    feed_sem_border_edge(h, bf.bottom);
    h.push_opt_color(bf.background_color);
}

fn feed_sem_char_shape(h: &mut HashBuffer, di: &DocInfo, cs: &CharShape) {
    for &fid in &cs.font_ids {
        h.push_str(di.font_name(fid));
    }
    h.push_unit(cs.base_size);
    h.push_bool(cs.bold);
    h.push_bool(cs.italic);
    h.push_u8(underline_code(cs.underline));
    h.push_bool(cs.strikeout);
    h.push_bool(cs.outline);
    h.push_bool(cs.shadow);
    h.push_bool(cs.emboss);
    h.push_bool(cs.engrave);
    h.push_bool(cs.superscript);
    h.push_bool(cs.subscript);
    h.push_color(cs.text_color);
    h.push_opt_color(cs.shade_color);
    h.push_u16(cs.ratio_percent);
    h.push_i16(cs.spacing_percent);
    h.push_bytes(&cs.ratios);
    for &sp in &cs.spacings {
        h.push_u8(sp as u8);
    }
    h.push_bytes(&cs.rel_sizes);
    for &off in &cs.char_offsets {
        h.push_u8(off as u8);
    }
    h.push_u8(cs.underline_shape.to_hwp5());
    h.push_color(cs.underline_color);
    h.push_u8(cs.outline_type.to_hwp5());
    h.push_u8(cs.shadow_type.to_hwp5());
    h.push_u8(cs.shadow_offset_x as u8);
    h.push_u8(cs.shadow_offset_y as u8);
    h.push_color(cs.shadow_color);
    h.push_u8(cs.strikeout_shape.to_hwp5());
    h.push_color(cs.strikeout_color);
    h.push_u8(cs.overline_shape.to_hwp5());
    h.push_color(cs.overline_color);
    h.push_u8(cs.sym_mark.to_hwp5());
    h.push_bool(cs.use_font_space);
    h.push_bool(cs.use_kerning);
    match cs.border_fill_id {
        Some(bf_id) => {
            h.push_u8(1);
            feed_sem_border_fill(h, di, bf_id);
        }
        None => h.push_u8(0),
    }
}

fn char_shape_sem_key(di: &DocInfo, cs_id: u16) -> [u8; 32] {
    let cs = di.char_shape(cs_id);
    let mut hb = HashBuffer::with_capacity(128);
    feed_sem_char_shape(&mut hb, di, &cs);
    hb.finish_sha256()
}

fn feed_sem_para_shape(h: &mut HashBuffer, di: &DocInfo, ps: &ParaShape) {
    h.push_u8(alignment_code(ps.alignment));
    h.push_unit(ps.margin_left);
    h.push_unit(ps.margin_right);
    h.push_unit(ps.indent);
    h.push_unit(ps.space_before);
    h.push_unit(ps.space_after);
    h.push_u8(line_spacing_kind_code(ps.line_spacing_kind));
    h.push_i32(ps.line_spacing_value);
    h.push_u8(heading_kind_code(ps.heading_kind));
    h.push_u8(ps.heading_level);
    h.push_bool(ps.keep_with_next);
    h.push_bool(ps.keep_lines_together);
    h.push_bool(ps.page_break_before);
    h.push_u8(ps.break_latin_word.to_hwp5());
    h.push_bool(ps.break_non_latin_word.to_hwp5_bit());
    h.push_bool(ps.widow_orphan);
    h.push_bool(ps.auto_space_ea_en);
    h.push_bool(ps.auto_space_ea_num);
    h.push_u8(ps.condense);
    h.push_bool(ps.snap_to_grid);
    h.push_bool(ps.font_line_height);
    h.push_bool(ps.single_line);
    h.push_bool(ps.suppress_line_numbers);
    h.push_u8(ps.vertical_align.to_hwp5());
    h.push_margins(ps.border_spacing);
    h.push_bool(ps.border_connect);
    h.push_bool(ps.border_ignore_margin);
    feed_sem_border_fill(h, di, ps.border_fill_id);
}

fn feed_sem_bin_item(h: &mut HashBuffer, di: &DocInfo, bin_id: u16) {
    if let Some(item) = di.bin_data.iter().find(|b| b.id == bin_id) {
        h.push_u8(1);
        h.push_str(&item.ext.to_ascii_lowercase());
        let d = sha256_digest(&item.data);
        h.push_bytes(&d);
    } else {
        h.push_u8(0);
    }
}

fn feed_sem_section(h: &mut HashBuffer, di: &DocInfo, sec: &Section, apply_nfc: bool) {
    h.push_bytes(b"SEC");
    h.push_unit(sec.page_def.width);
    h.push_unit(sec.page_def.height);
    h.push_bool(sec.page_def.landscape);
    h.push_margins(sec.page_def.margins);
    h.push_unit(sec.page_def.header_margin);
    h.push_unit(sec.page_def.footer_margin);
    h.push_unit(sec.page_def.gutter);
    h.push_u16(sec.column_def.count);
    h.push_unit(sec.column_def.gap);
    h.push_bool(sec.column_def.same_width);
    h.push_bool(sec.column_def.separator_line);
    h.push_u8(vertical_mode_code(sec.vertical_mode));

    h.push_u32(sec.headers.len() as u32);
    for hf in &sec.headers {
        h.push_bool(hf.is_footer);
        h.push_u8(apply_target_code(hf.target));
        h.push_u32(hf.paragraphs.len() as u32);
        for p in &hf.paragraphs {
            feed_sem_paragraph(h, di, p, apply_nfc);
        }
    }
    h.push_u32(sec.footers.len() as u32);
    for hf in &sec.footers {
        h.push_bool(hf.is_footer);
        h.push_u8(apply_target_code(hf.target));
        h.push_u32(hf.paragraphs.len() as u32);
        for p in &hf.paragraphs {
            feed_sem_paragraph(h, di, p, apply_nfc);
        }
    }
    h.push_u32(sec.master_pages.len() as u32);
    for mp in &sec.master_pages {
        h.push_u8(apply_target_code(mp.target));
        h.push_bool(mp.overlap);
        h.push_bool(mp.is_extension);
        h.push_u32(mp.paragraphs.len() as u32);
        for p in &mp.paragraphs {
            feed_sem_paragraph(h, di, p, apply_nfc);
        }
    }
    h.push_u32(sec.paragraphs.len() as u32);
    for p in &sec.paragraphs {
        feed_sem_paragraph(h, di, p, apply_nfc);
    }
}

fn feed_sem_paragraph(h: &mut HashBuffer, di: &DocInfo, para: &Paragraph, apply_nfc: bool) {
    h.push_bytes(b"PAR");
    let ps = di.para_shape(para.para_shape_id);
    feed_sem_para_shape(h, di, &ps);
    h.push_bool(para.page_break);
    h.push_bool(para.column_break);

    // Coalesce adjacent non-control runs with semantically identical CharShape and skip ghost runs!
    let mut pending_text: Option<([u8; 32], String)> = None;
    let flush_text = |hb: &mut HashBuffer, slot: &mut Option<([u8; 32], String)>| {
        if let Some((cs_key, txt)) = slot.take()
            && !txt.is_empty()
        {
            hb.push_bytes(b"TXT");
            hb.push_bytes(&cs_key);
            feed_sem_str(hb, &txt, apply_nfc);
        }
    };

    for run in &para.runs {
        if run.control.is_none() {
            if run.text.is_empty() {
                continue;
            }
            let cs_key = char_shape_sem_key(di, run.char_shape_id);
            if let Some((prev_key, ref mut buf)) = pending_text {
                if prev_key == cs_key {
                    buf.push_str(&run.text);
                    continue;
                }
                flush_text(h, &mut pending_text);
            }
            pending_text = Some((cs_key, run.text.clone()));
        } else {
            flush_text(h, &mut pending_text);
            h.push_bytes(b"CTL");
            let cs_key = char_shape_sem_key(di, run.char_shape_id);
            h.push_bytes(&cs_key);
            feed_sem_str(h, &run.text, apply_nfc);
            if let Some(ctrl) = &run.control {
                feed_sem_control(h, di, ctrl, apply_nfc);
            }
        }
    }
    flush_text(h, &mut pending_text);
    h.push_bytes(b"/PAR");
}

fn feed_sem_control(h: &mut HashBuffer, di: &DocInfo, ctrl: &InlineControl, apply_nfc: bool) {
    match ctrl {
        InlineControl::Table(t) => {
            h.push_u8(1);
            h.push_u16(t.rows.len() as u16);
            h.push_u16(t.col_count);
            h.push_unit(t.width);
            h.push_unit(t.height);
            h.push_unit(t.cell_spacing);
            h.push_bool(t.repeat_header);
            h.push_bool(t.treat_as_char);
            feed_sem_border_fill(h, di, t.border_fill_id);
            for row in &t.rows {
                h.push_u32(row.cells.len() as u32);
                for cell in &row.cells {
                    h.push_u16(cell.col);
                    h.push_u16(cell.row);
                    h.push_u16(cell.col_span);
                    h.push_u16(cell.row_span);
                    h.push_unit(cell.width);
                    h.push_unit(cell.height);
                    h.push_bool(cell.is_header);
                    let va: u8 = match cell.vertical_align {
                        VerticalAlign::Top => 0,
                        VerticalAlign::Center => 1,
                        VerticalAlign::Bottom => 2,
                    };
                    h.push_u8(va);
                    feed_sem_border_fill(h, di, cell.border_fill_id);
                    match &cell.formula {
                        Some(f) => {
                            h.push_u8(1);
                            h.push_str(f);
                        }
                        None => h.push_u8(0),
                    }
                    h.push_u32(cell.paragraphs.len() as u32);
                    for p in &cell.paragraphs {
                        feed_sem_paragraph(h, di, p, apply_nfc);
                    }
                }
            }
        }
        InlineControl::Equation(eq) => {
            h.push_u8(2);
            h.push_str(&eq.script);
            h.push_unit(eq.base_size);
            h.push_color(eq.color);
        }
        InlineControl::Picture(pic) => {
            h.push_u8(3);
            feed_sem_bin_item(h, di, pic.bin_item_id);
            h.push_unit(pic.width);
            h.push_unit(pic.height);
            let wm: u8 = match pic.wrap_mode {
                TextWrapMode::Square => 0,
                TextWrapMode::Tight => 1,
                TextWrapMode::Through => 2,
                TextWrapMode::TopAndBottom => 3,
                TextWrapMode::BehindText => 4,
                TextWrapMode::InFrontOfText => 5,
            };
            h.push_u8(wm);
            feed_sem_str(h, &pic.alt_text, apply_nfc);
        }
        InlineControl::Shape(sh) => {
            h.push_u8(4);
            let k: u8 = match sh.kind {
                ShapeKind::Rectangle => 0,
                ShapeKind::Ellipse => 1,
                ShapeKind::Line => 2,
                ShapeKind::Polygon => 3,
                ShapeKind::Arc => 4,
                ShapeKind::Curve => 5,
            };
            h.push_u8(k);
            h.push_unit(sh.width);
            h.push_unit(sh.height);
            h.push_color(sh.stroke_color);
            h.push_opt_color(sh.fill_color);
            h.push_u32(sh.paragraphs.len() as u32);
            for p in &sh.paragraphs {
                feed_sem_paragraph(h, di, p, apply_nfc);
            }
        }
        InlineControl::TextBox(tb) => {
            h.push_u8(5);
            h.push_unit(tb.width);
            h.push_unit(tb.height);
            feed_sem_border_fill(h, di, tb.border_fill_id);
            h.push_u32(tb.paragraphs.len() as u32);
            for p in &tb.paragraphs {
                feed_sem_paragraph(h, di, p, apply_nfc);
            }
        }
        InlineControl::Field(f) => {
            h.push_u8(6);
            match &f.kind {
                FieldKind::ClickHere => h.push_u8(0),
                FieldKind::Hyperlink => h.push_u8(1),
                FieldKind::Bookmark => h.push_u8(2),
                FieldKind::Formula => h.push_u8(3),
                FieldKind::Date => h.push_u8(4),
                FieldKind::PageNum => h.push_u8(5),
                FieldKind::Unknown(s) => {
                    h.push_u8(6);
                    h.push_str(s);
                }
            }
            h.push_str(&f.name);
            h.push_str(&f.command);
            feed_sem_str(h, &f.instruction, apply_nfc);
            feed_sem_str(h, &f.text, apply_nfc);
        }
        InlineControl::Footnote(note) => {
            h.push_u8(7);
            h.push_u16(note.number);
            h.push_bool(note.is_endnote);
            h.push_u32(note.paragraphs.len() as u32);
            for p in &note.paragraphs {
                feed_sem_paragraph(h, di, p, apply_nfc);
            }
        }
        InlineControl::Chart(ch) => {
            h.push_u8(8);
            feed_sem_str(h, &ch.title, apply_nfc);
            let ck: u8 = match ch.kind {
                ChartKind::Column => 0,
                ChartKind::Bar => 1,
                ChartKind::Line => 2,
                ChartKind::Pie => 3,
            };
            h.push_u8(ck);
            h.push_u32(ch.categories.len() as u32);
            for cat in &ch.categories {
                feed_sem_str(h, cat, apply_nfc);
            }
            h.push_u32(ch.series.len() as u32);
            for s in &ch.series {
                feed_sem_str(h, &s.name, apply_nfc);
                h.push_u32(s.values.len() as u32);
                for &v in &s.values {
                    h.push_f64(v);
                }
                h.push_opt_color(s.color);
            }
        }
        InlineControl::Emf(emf) => {
            h.push_u8(9);
            feed_sem_bin_item(h, di, emf.bin_item_id);
            h.push_unit(emf.width);
            h.push_unit(emf.height);
        }
        InlineControl::Tab => h.push_u8(10),
        InlineControl::LineBreak => h.push_u8(11),
        InlineControl::PageBreak => h.push_u8(12),
        InlineControl::ColumnBreak => h.push_u8(13),
    }
}

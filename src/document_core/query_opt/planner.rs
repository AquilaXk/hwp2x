//! Cost-Based Query Optimizer v4, Columnar Filter Pushdown, and `EXPLAIN ANALYZE` Executor.
//!
//! Combines:
//! - [`DocumentIndexV4`]: unified Roaring-compressed inverted/structural/style index,
//!   [`DocumentRangeIndexes`], [`PrefixTrieIndex`], SoA [`DocumentColumns`], and
//!   [`ColumnarStatsCatalog`] equi-depth histograms.
//! - [`rewrite_query_v4`]: algebraic simplification (flattening, dedup, De Morgan pushdown,
//!   absorption, range bound tightening, and static contradiction/tautology folding).
//! - [`QueryPlannerV4`]: Selinger rank conjunction reordering, columnar filter pushdown,
//!   Okapi BM25 relevance scoring, [`AdaptiveQueryCache`] integration, and nanosecond
//!   WASM-safe [`ExplainAnalyzeReport`] instrumentation.

use crate::document_core::queries::SearchHit;
use crate::document_core::query_opt::cache::AdaptiveQueryCache;
use crate::document_core::query_opt::columnar::{
    ColumnarFilter, ColumnarRowInput, ColumnarStatsCatalog, DocumentColumns, style_flags,
};
use crate::document_core::query_opt::range_index::{
    DocumentRangeIndexes, RangeIndexBuilder, pt_to_q4,
};
use crate::document_core::query_opt::roaring::RoaringBitSet;
use crate::document_core::query_opt::trie::{AutocompleteSuggestion, PrefixTrieIndex};
use crate::document_core::query_optimizer::{
    BoundedRegex, ControlKindFilter, FieldIndexEntry, QueryExpr, QueryOptions, ScoredSearchHit,
    SpatialIndex, StyleFilter, tokenize_lower,
};
use crate::model::{Alignment, Document, HeadingKind, InlineControl, Paragraph, UnderlineKind};
use crate::paint::TextSourceTable;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

/// Candidate cardinality threshold at or below which eligible trailing predicates are fused
/// into a single [`ColumnarFilter`] pushdown operator over [`DocumentColumns`].
pub const PUSHDOWN_THRESHOLD: usize = 256;

/// WASM-safe nanosecond timer (`Instant::now()` on native targets, deterministic `0` on `wasm32`).
struct QueryTimerNs {
    #[cfg(not(target_arch = "wasm32"))]
    start: Instant,
}

impl QueryTimerNs {
    #[inline]
    fn start() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            start: Instant::now(),
        }
    }

    #[inline]
    fn elapsed_ns(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start.elapsed().as_nanos() as u64
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }
}

#[inline]
fn f64_eq_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0_f64.to_bits()
    } else if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

#[inline]
fn color_to_rgb_u32(c: ColorRef) -> u32 {
    (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)
}

#[inline]
fn alignment_key(a: Alignment) -> &'static str {
    match a {
        Alignment::Justify => "Justify",
        Alignment::Left => "Left",
        Alignment::Right => "Right",
        Alignment::Center => "Center",
        Alignment::Distribute => "Distribute",
        Alignment::DistributeSpace => "DistributeSpace",
    }
}

// ============================================================================
// 1. DocumentIndexV4 — Roaring + Range + Trie + SoA Columnar Unified Index
// ============================================================================

/// Complete Query Optimizer v4 document index backed by Roaring bitsets, B-Tree range
/// indexes, Hangul Jamo/Choseong radix tries, and SoA columnar metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentIndexV4 {
    pub revision: u64,
    pub columns: DocumentColumns,
    pub stats: ColumnarStatsCatalog,
    pub ranges: DocumentRangeIndexes,
    pub trie: PrefixTrieIndex,
    /// Unicode character trigram -> Roaring compressed posting set.
    pub trigrams: HashMap<String, RoaringBitSet>,
    /// Normalized lowercase token -> sorted `(entry_id, sorted_positions)` for phrase/proximity.
    pub token_positions: HashMap<String, Vec<(u32, Vec<u32>)>>,
    /// Field name -> field entries (value + entry ID + location).
    pub fields: HashMap<String, Vec<FieldIndexEntry>>,
    /// Field name -> Roaring set of entries containing that field.
    pub field_names: HashMap<String, RoaringBitSet>,
    /// Compressed structural & style Roaring bitsets.
    pub in_table: RoaringBitSet,
    pub has_table: RoaringBitSet,
    pub has_equation: RoaringBitSet,
    pub has_picture: RoaringBitSet,
    pub has_footnote: RoaringBitSet,
    pub bold: RoaringBitSet,
    pub italic: RoaringBitSet,
    pub underline: RoaringBitSet,
    pub strikeout: RoaringBitSet,
    pub by_font_name: HashMap<String, RoaringBitSet>,
    pub by_text_color: HashMap<u32, RoaringBitSet>,
    pub by_alignment: HashMap<String, RoaringBitSet>,
    pub by_style_id: HashMap<u16, RoaringBitSet>,
    pub by_control: HashMap<ControlKindFilter, RoaringBitSet>,
    /// Half-open `[start_id, end_id)` range per section.
    pub section_ranges: Vec<(u32, u32)>,
    /// Token count per entry for BM25 length normalization.
    pub entry_doc_lens: Vec<u32>,
    pub avg_doc_len: f64,
    /// Optional 2D layout spatial index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spatial: Option<SpatialIndex>,
}

struct ExtractedStyleInfo {
    flags: u32,
    font_names: Vec<String>,
    font_sizes_q4: Vec<u32>,
    font_size_min_pt: f64,
    font_size_max_pt: f64,
    text_colors: Vec<u32>,
    alignments: Vec<Alignment>,
    heading_levels: Vec<u8>,
    style_ids: Vec<u16>,
    controls: Vec<ControlKindFilter>,
}

fn push_unique<T: PartialEq>(v: &mut Vec<T>, item: T) {
    if !v.contains(&item) {
        v.push(item);
    }
}

fn collect_controls_v4(p: &Paragraph, out: &mut Vec<ControlKindFilter>) {
    for run in &p.runs {
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(_) => push_unique(out, ControlKindFilter::Table),
                InlineControl::Equation(_) => push_unique(out, ControlKindFilter::Equation),
                InlineControl::Picture(_) => push_unique(out, ControlKindFilter::Picture),
                InlineControl::Shape(sh) => {
                    push_unique(out, ControlKindFilter::Shape);
                    for cp in &sh.paragraphs {
                        collect_controls_v4(cp, out);
                    }
                }
                InlineControl::TextBox(tb) => {
                    push_unique(out, ControlKindFilter::TextBox);
                    for cp in &tb.paragraphs {
                        collect_controls_v4(cp, out);
                    }
                }
                InlineControl::Field(_) => push_unique(out, ControlKindFilter::Field),
                InlineControl::Footnote(fn_obj) => {
                    push_unique(out, ControlKindFilter::Footnote);
                    for cp in &fn_obj.paragraphs {
                        collect_controls_v4(cp, out);
                    }
                }
                InlineControl::Chart(_) => push_unique(out, ControlKindFilter::Chart),
                InlineControl::Emf(_) => push_unique(out, ControlKindFilter::Emf),
                InlineControl::Tab
                | InlineControl::LineBreak
                | InlineControl::PageBreak
                | InlineControl::ColumnBreak => {}
            }
        }
    }
}

fn para_has_eq_v4(p: &Paragraph) -> bool {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Equation(_)) => return true,
            Some(InlineControl::TextBox(tb)) if tb.paragraphs.iter().any(para_has_eq_v4) => {
                return true;
            }
            Some(InlineControl::Shape(sh)) if sh.paragraphs.iter().any(para_has_eq_v4) => {
                return true;
            }
            Some(InlineControl::Footnote(fn_obj))
                if fn_obj.paragraphs.iter().any(para_has_eq_v4) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn collect_fields_v4(p: &Paragraph, out: &mut Vec<(String, String)>) {
    for run in &p.runs {
        match &run.control {
            Some(InlineControl::Field(f)) => {
                let key = if !f.name.is_empty() {
                    f.name.clone()
                } else {
                    f.command.clone()
                };
                if !key.is_empty() {
                    out.push((key, f.text.clone()));
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for cp in &tb.paragraphs {
                    collect_fields_v4(cp, out);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for cp in &sh.paragraphs {
                    collect_fields_v4(cp, out);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for cp in &fn_obj.paragraphs {
                    collect_fields_v4(cp, out);
                }
            }
            _ => {}
        }
    }
}

fn extract_style_info(
    doc: &Document,
    paragraphs: &[Paragraph],
    in_table: bool,
) -> ExtractedStyleInfo {
    let mut info = ExtractedStyleInfo {
        flags: if in_table {
            style_flags::FLAG_IN_TABLE | style_flags::FLAG_HAS_TABLE
        } else {
            0
        },
        font_names: Vec::new(),
        font_sizes_q4: Vec::new(),
        font_size_min_pt: f64::INFINITY,
        font_size_max_pt: 0.0,
        text_colors: Vec::new(),
        alignments: Vec::new(),
        heading_levels: Vec::new(),
        style_ids: Vec::new(),
        controls: Vec::new(),
    };

    for p in paragraphs {
        let ps = doc.doc_info.para_shape(p.para_shape_id);
        push_unique(&mut info.alignments, ps.alignment);
        if ps.heading_kind == HeadingKind::Outline {
            push_unique(&mut info.heading_levels, ps.heading_level);
            info.flags |= style_flags::FLAG_IS_HEADING;
        }
        push_unique(&mut info.style_ids, p.style_id);
        collect_controls_v4(p, &mut info.controls);

        let mut apply_cs = |cs_id: u16| {
            let cs = doc.doc_info.char_shape(cs_id);
            if cs.bold {
                info.flags |= style_flags::FLAG_BOLD;
            }
            if cs.italic {
                info.flags |= style_flags::FLAG_ITALIC;
            }
            if cs.underline != UnderlineKind::None {
                info.flags |= style_flags::FLAG_UNDERLINE;
            }
            if cs.strikeout {
                info.flags |= style_flags::FLAG_STRIKEOUT;
            }
            let pt = cs.base_size.to_pt();
            info.font_size_min_pt = info.font_size_min_pt.min(pt);
            info.font_size_max_pt = info.font_size_max_pt.max(pt);
            push_unique(&mut info.font_sizes_q4, pt_to_q4(pt));
            push_unique(&mut info.text_colors, color_to_rgb_u32(cs.text_color));
            let f_ko = doc.doc_info.font_name(cs.font_ids[0]).to_lowercase();
            push_unique(&mut info.font_names, f_ko);
            if cs.font_ids[1] != cs.font_ids[0] {
                let f_en = doc.doc_info.font_name(cs.font_ids[1]).to_lowercase();
                push_unique(&mut info.font_names, f_en);
            }
        };

        if p.runs.is_empty() {
            let fallback_cs = doc
                .doc_info
                .styles
                .iter()
                .find(|s| s.id == p.style_id)
                .map_or(0, |s| s.char_shape_id);
            apply_cs(fallback_cs);
        } else {
            for run in &p.runs {
                apply_cs(run.char_shape_id);
            }
        }
    }

    if !info.font_size_min_pt.is_finite() {
        info.font_size_min_pt = 10.0;
        info.font_size_max_pt = 10.0;
    }

    if info.controls.contains(&ControlKindFilter::Table) {
        info.flags |= style_flags::FLAG_HAS_TABLE;
    }
    if info.controls.contains(&ControlKindFilter::Equation) || paragraphs.iter().any(para_has_eq_v4)
    {
        info.flags |= style_flags::FLAG_HAS_EQUATION;
    }
    if info.controls.contains(&ControlKindFilter::Picture) {
        info.flags |= style_flags::FLAG_HAS_PICTURE;
    }
    if info.controls.contains(&ControlKindFilter::Footnote) {
        info.flags |= style_flags::FLAG_HAS_FOOTNOTE;
    }
    if info.controls.contains(&ControlKindFilter::Field) {
        info.flags |= style_flags::FLAG_HAS_FIELD;
    }
    if info.controls.contains(&ControlKindFilter::Shape) {
        info.flags |= style_flags::FLAG_HAS_SHAPE;
    }
    if info.controls.contains(&ControlKindFilter::Chart) {
        info.flags |= style_flags::FLAG_HAS_CHART;
    }

    if let Some(&first_align) = info.alignments.first() {
        info.flags |= style_flags::encode_alignment(first_align);
    }
    info.flags |= style_flags::encode_heading_nibble(info.heading_levels.first().copied());

    info
}

fn unique_trigrams(chars: &[char]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in chars.windows(3) {
        let mut s = String::with_capacity(12);
        s.push(w[0]);
        s.push(w[1]);
        s.push(w[2]);
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

impl DocumentIndexV4 {
    /// Builds a complete Query Optimizer v4 index from a clean-room [`Document`].
    pub fn build(doc: &Document, revision: u64) -> Self {
        let mut columns = DocumentColumns::new();
        let mut trie = PrefixTrieIndex::new();
        let mut trigrams: HashMap<String, RoaringBitSet> = HashMap::new();
        let mut token_positions: HashMap<String, Vec<(u32, Vec<u32>)>> = HashMap::new();
        let mut fields: HashMap<String, Vec<FieldIndexEntry>> = HashMap::new();
        let mut field_names: HashMap<String, RoaringBitSet> = HashMap::new();

        let mut in_table = RoaringBitSet::new();
        let mut has_table = RoaringBitSet::new();
        let mut has_equation = RoaringBitSet::new();
        let mut has_picture = RoaringBitSet::new();
        let mut has_footnote = RoaringBitSet::new();
        let mut bold = RoaringBitSet::new();
        let mut italic = RoaringBitSet::new();
        let mut underline = RoaringBitSet::new();
        let mut strikeout = RoaringBitSet::new();

        let mut by_font_name: HashMap<String, RoaringBitSet> = HashMap::new();
        let mut by_text_color: HashMap<u32, RoaringBitSet> = HashMap::new();
        let mut by_alignment: HashMap<String, RoaringBitSet> = HashMap::new();
        let mut by_style_id: HashMap<u16, RoaringBitSet> = HashMap::new();
        let mut by_control: HashMap<ControlKindFilter, RoaringBitSet> = HashMap::new();

        let mut font_size_builder = RangeIndexBuilder::<u32>::new();
        let mut char_count_builder = RangeIndexBuilder::<u32>::new();
        let mut table_rows_builder = RangeIndexBuilder::<u32>::new();
        let mut table_cols_builder = RangeIndexBuilder::<u32>::new();
        let mut heading_builder = RangeIndexBuilder::<u8>::new();

        let mut section_ranges: Vec<(u32, u32)> = Vec::with_capacity(doc.sections.len());
        let mut entry_doc_lens: Vec<u32> = Vec::new();
        let mut total_tokens: u64 = 0;

        #[allow(clippy::too_many_arguments)]
        let mut index_entry = |entry_id: u32,
                               text_lower: &str,
                               location: &str,
                               entry_fields: &[(String, String)],
                               info: &ExtractedStyleInfo,
                               tbl_rows: u32,
                               tbl_cols: u32,
                               char_len: u32| {
            // Tokens -> PrefixTrieIndex + positional index
            let mut tok_count = 0u32;
            for (pos, tok) in tokenize_lower(text_lower).enumerate() {
                tok_count = tok_count.saturating_add(1);
                trie.insert_token(tok, entry_id);
                let pos_list = token_positions.entry(tok.to_string()).or_default();
                if let Some((last_id, positions)) = pos_list.last_mut()
                    && *last_id == entry_id
                {
                    positions.push(pos as u32);
                } else {
                    pos_list.push((entry_id, vec![pos as u32]));
                }
            }
            entry_doc_lens.push(tok_count);
            total_tokens += u64::from(tok_count);

            // Unicode character trigrams -> RoaringBitSet
            let chars: Vec<char> = text_lower.chars().collect();
            if chars.len() >= 3 {
                for tg in unique_trigrams(&chars) {
                    trigrams.entry(tg).or_default().insert(entry_id);
                }
            }

            // Fields
            for (name, value) in entry_fields {
                fields
                    .entry(name.clone())
                    .or_default()
                    .push(FieldIndexEntry {
                        entry_id,
                        value: value.clone(),
                        location: location.to_string(),
                    });
                field_names
                    .entry(name.clone())
                    .or_default()
                    .insert(entry_id);
            }

            // Structural & Style Roaring bitsets
            if (info.flags & style_flags::FLAG_IN_TABLE) != 0 {
                in_table.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_HAS_TABLE) != 0 {
                has_table.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_HAS_EQUATION) != 0 {
                has_equation.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_HAS_PICTURE) != 0 {
                has_picture.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_HAS_FOOTNOTE) != 0 {
                has_footnote.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_BOLD) != 0 {
                bold.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_ITALIC) != 0 {
                italic.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_UNDERLINE) != 0 {
                underline.insert(entry_id);
            }
            if (info.flags & style_flags::FLAG_STRIKEOUT) != 0 {
                strikeout.insert(entry_id);
            }

            for fname in &info.font_names {
                by_font_name
                    .entry(fname.clone())
                    .or_default()
                    .insert(entry_id);
            }
            for &rgb in &info.text_colors {
                by_text_color.entry(rgb).or_default().insert(entry_id);
            }
            for &al in &info.alignments {
                by_alignment
                    .entry(alignment_key(al).to_string())
                    .or_default()
                    .insert(entry_id);
            }
            for &sid in &info.style_ids {
                by_style_id.entry(sid).or_default().insert(entry_id);
            }
            for &ck in &info.controls {
                by_control.entry(ck).or_default().insert(entry_id);
            }

            // Range indexes
            for &sz_q4 in &info.font_sizes_q4 {
                font_size_builder.insert(sz_q4, entry_id);
            }
            char_count_builder.insert(char_len, entry_id);
            if tbl_rows > 0 {
                table_rows_builder.insert(tbl_rows, entry_id);
            }
            if tbl_cols > 0 {
                table_cols_builder.insert(tbl_cols, entry_id);
            }
            for &hl in &info.heading_levels {
                heading_builder.insert(hl, entry_id);
            }
        };

        for (s_idx, sec) in doc.sections.iter().enumerate() {
            let start_id = columns.len() as u32;
            for (p_idx, p) in sec.paragraphs.iter().enumerate() {
                let text = p.plain_text();
                let text_lower = text.to_lowercase();
                let location = format!("s{s_idx}:pi={p_idx}");
                let mut para_fields = Vec::new();
                collect_fields_v4(p, &mut para_fields);
                let info = extract_style_info(doc, std::slice::from_ref(p), false);

                // If paragraph owns direct tables, record max rows/cols on the paragraph too
                let mut max_rows = 0u32;
                let mut max_cols = 0u32;
                for tbl in p.tables() {
                    let r = tbl.rows.len() as u32;
                    let c = tbl
                        .rows
                        .iter()
                        .map(|row| row.cells.len())
                        .max()
                        .unwrap_or(0) as u32;
                    max_rows = max_rows.max(r);
                    max_cols = max_cols.max(c);
                }

                let char_len = text.chars().count() as u32;
                let para_id = columns.push_row(ColumnarRowInput {
                    section_id: s_idx as u16,
                    para_id: p_idx as u32,
                    style_flags: info.flags,
                    font_size_min_pt: info.font_size_min_pt,
                    font_size_max_pt: info.font_size_max_pt,
                    table_rows: max_rows.min(u16::MAX as u32) as u16,
                    table_cols: max_cols.min(u16::MAX as u32) as u16,
                    style_id: p.style_id,
                    heading_level: info.heading_levels.first().copied(),
                    text: &text,
                    text_lower: &text_lower,
                    location: location.clone(),
                    table_cell: None,
                });

                index_entry(
                    para_id,
                    &text_lower,
                    &location,
                    &para_fields,
                    &info,
                    max_rows,
                    max_cols,
                    char_len,
                );

                // Index every table cell as a first-class searchable unit
                for (t_idx, tbl) in p.tables().enumerate() {
                    let tbl_r = tbl.rows.len() as u32;
                    let tbl_c = tbl
                        .rows
                        .iter()
                        .map(|row| row.cells.len())
                        .max()
                        .unwrap_or(0) as u32;
                    for (r_idx, row) in tbl.rows.iter().enumerate() {
                        for (c_idx, cell) in row.cells.iter().enumerate() {
                            let ctext = cell.plain_text();
                            let ctext_lower = ctext.to_lowercase();
                            let cloc = format!("s{s_idx}:pi={p_idx}:tbl={t_idx}:r{r_idx}c{c_idx}");
                            let mut cell_fields = Vec::new();
                            for cp in &cell.paragraphs {
                                collect_fields_v4(cp, &mut cell_fields);
                            }
                            let cinfo = extract_style_info(doc, &cell.paragraphs, true);
                            let cstyle_id = cell.paragraphs.first().map_or(0, |cp| cp.style_id);
                            let c_char_len = ctext.chars().count() as u32;
                            let cell_id = columns.push_row(ColumnarRowInput {
                                section_id: s_idx as u16,
                                para_id: p_idx as u32,
                                style_flags: cinfo.flags,
                                font_size_min_pt: cinfo.font_size_min_pt,
                                font_size_max_pt: cinfo.font_size_max_pt,
                                table_rows: tbl_r.min(u16::MAX as u32) as u16,
                                table_cols: tbl_c.min(u16::MAX as u32) as u16,
                                style_id: cstyle_id,
                                heading_level: cinfo.heading_levels.first().copied(),
                                text: &ctext,
                                text_lower: &ctext_lower,
                                location: cloc.clone(),
                                table_cell: Some((t_idx, r_idx, c_idx)),
                            });

                            index_entry(
                                cell_id,
                                &ctext_lower,
                                &cloc,
                                &cell_fields,
                                &cinfo,
                                tbl_r,
                                tbl_c,
                                c_char_len,
                            );
                        }
                    }
                }
            }
            let end_id = columns.len() as u32;
            section_ranges.push((start_id, end_id));
        }

        // Optimize all Roaring bitsets (Array <-> Bitmap <-> Run)
        in_table.optimize();
        has_table.optimize();
        has_equation.optimize();
        has_picture.optimize();
        has_footnote.optimize();
        bold.optimize();
        italic.optimize();
        underline.optimize();
        strikeout.optimize();

        for bs in trigrams.values_mut() {
            bs.optimize();
        }
        for bs in field_names.values_mut() {
            bs.optimize();
        }
        for bs in by_font_name.values_mut() {
            bs.optimize();
        }
        for bs in by_text_color.values_mut() {
            bs.optimize();
        }
        for bs in by_alignment.values_mut() {
            bs.optimize();
        }
        for bs in by_style_id.values_mut() {
            bs.optimize();
        }
        for bs in by_control.values_mut() {
            bs.optimize();
        }

        trie.finalize();

        let ranges = DocumentRangeIndexes {
            font_size_q4_pt: font_size_builder.build(),
            page_index: RangeIndexBuilder::new().build(),
            char_count: char_count_builder.build(),
            table_rows: table_rows_builder.build(),
            table_cols: table_cols_builder.build(),
            heading_level: heading_builder.build(),
        };

        let stats = ColumnarStatsCatalog::build_from_columns(&columns);
        let total = columns.len();
        let avg_doc_len = if total == 0 {
            1.0
        } else {
            (total_tokens as f64 / total as f64).max(1.0)
        };

        Self {
            revision,
            columns,
            stats,
            ranges,
            trie,
            trigrams,
            token_positions,
            fields,
            field_names,
            in_table,
            has_table,
            has_equation,
            has_picture,
            has_footnote,
            bold,
            italic,
            underline,
            strikeout,
            by_font_name,
            by_text_color,
            by_alignment,
            by_style_id,
            by_control,
            section_ranges,
            entry_doc_lens,
            avg_doc_len,
            spatial: None,
        }
    }

    /// Attaches a layout-derived [`TextSourceTable`], populating [`SpatialIndex`],
    /// `ranges.page_index`, `columns.page_first/page_last`, and `stats.page_index_hist`.
    pub fn attach_spatial_index(&mut self, table: &TextSourceTable) {
        let mut para_lookup: HashMap<(usize, usize), u32> = HashMap::new();
        for id in 0..self.columns.len() {
            if self.columns.table_cells[id].is_none() {
                para_lookup.insert(
                    (
                        self.columns.section_ids[id] as usize,
                        self.columns.para_ids[id] as usize,
                    ),
                    id as u32,
                );
            }
        }

        let mut spatial = SpatialIndex::new(SpatialIndex::DEFAULT_CELL_SIZE);
        let mut page_assignments: Vec<(u32, u32)> = Vec::new();
        for vgb in table.entries() {
            if !vgb.is_finite() {
                continue;
            }
            let entry_id = para_lookup
                .get(&(vgb.logical_start.section_idx, vgb.logical_start.para_idx))
                .copied();
            if let Some(eid) = entry_id {
                page_assignments.push((eid, vgb.page_idx as u32));
            }
            spatial.insert_box(crate::document_core::query_optimizer::SpatialBox {
                page: vgb.page_idx,
                x: vgb.x,
                y: vgb.y,
                w: vgb.width,
                h: vgb.height,
                section: vgb.logical_start.section_idx,
                paragraph: vgb.logical_start.para_idx,
                char_offset: vgb.logical_start.char_offset,
                char_len: vgb.char_len,
                entry_id,
                source_id: Some(vgb.id),
            });
        }

        self.spatial = Some(spatial);
        self.attach_page_assignments(&page_assignments);
    }

    /// Binds `(entry_id, page_index)` pairs into the columnar store, page range index, and histogram.
    pub fn attach_page_assignments(&mut self, assignments: &[(u32, u32)]) {
        self.columns.page_first.fill(u32::MAX);
        self.columns.page_last.fill(u32::MAX);
        let mut page_builder = RangeIndexBuilder::<u32>::new();
        for &(entry_id, page_idx) in assignments {
            let idx = entry_id as usize;
            if idx >= self.columns.len() {
                continue;
            }
            page_builder.insert(page_idx, entry_id);
            if self.columns.page_first[idx] == u32::MAX {
                self.columns.page_first[idx] = page_idx;
                self.columns.page_last[idx] = page_idx;
            } else {
                self.columns.page_first[idx] = self.columns.page_first[idx].min(page_idx);
                self.columns.page_last[idx] = self.columns.page_last[idx].max(page_idx);
            }
        }
        self.ranges.page_index = page_builder.build();
        self.stats = ColumnarStatsCatalog::build_from_columns(&self.columns);
    }

    #[inline]
    pub fn total_entries(&self) -> usize {
        self.columns.len()
    }

    /// Frequency-ranked autocomplete directly over the compact UTF-8/Jamo/Choseong trie.
    pub fn autocomplete(&self, prefix: &str, limit: usize) -> Vec<AutocompleteSuggestion> {
        self.trie.autocomplete(prefix, limit)
    }

    pub fn memory_bytes(&self) -> usize {
        self.columns.memory_bytes()
            + self.ranges.memory_bytes()
            + self.trie.memory_bytes()
            + self
                .trigrams
                .values()
                .map(RoaringBitSet::memory_bytes)
                .sum::<usize>()
            + self.in_table.memory_bytes()
            + self.has_table.memory_bytes()
            + self.has_equation.memory_bytes()
            + self.has_picture.memory_bytes()
            + self.has_footnote.memory_bytes()
            + self.bold.memory_bytes()
            + self.italic.memory_bytes()
            + self.underline.memory_bytes()
            + self.strikeout.memory_bytes()
    }
}

// ============================================================================
// 2. QueryExprV4 AST, Algebraic Simplifier & Canonical Hashing
// ============================================================================

/// Composable Query Optimizer v4 boolean AST.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum QueryExprV4 {
    All,
    Empty,
    TextContains(String),
    ExactToken(String),
    Prefix(String),
    ChoseongPrefix(String),
    RegexMatch(String),
    PhraseMatch {
        terms: Vec<String>,
        slop: usize,
    },
    FieldEquals {
        name: String,
        value: Option<String>,
    },
    InSection(usize),
    InTable,
    HasTable,
    HasEquation,
    HasPicture,
    HasFootnote,
    HasControl(ControlKindFilter),
    Bold(bool),
    Italic(bool),
    Underline(bool),
    Strikeout(bool),
    FontName(String),
    TextColor(ColorRef),
    Alignment(Alignment),
    StyleId(u16),
    StyleMatches(StyleFilter),
    FontSizeBetween {
        min_pt: f64,
        max_pt: f64,
    },
    PageRange {
        start_page: u32,
        end_page: u32,
    },
    CharCountRange {
        min: u32,
        max: u32,
    },
    TableRowsRange {
        min: u32,
        max: u32,
    },
    TableColsRange {
        min: u32,
        max: u32,
    },
    HeadingLevelRange {
        min: u8,
        max: u8,
    },
    WithinRect {
        page: usize,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    And(Vec<QueryExprV4>),
    Or(Vec<QueryExprV4>),
    Not(Box<QueryExprV4>),
}

impl PartialEq for QueryExprV4 {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::All, Self::All)
            | (Self::Empty, Self::Empty)
            | (Self::InTable, Self::InTable)
            | (Self::HasTable, Self::HasTable)
            | (Self::HasEquation, Self::HasEquation)
            | (Self::HasPicture, Self::HasPicture)
            | (Self::HasFootnote, Self::HasFootnote) => true,
            (Self::TextContains(a), Self::TextContains(b))
            | (Self::ExactToken(a), Self::ExactToken(b))
            | (Self::Prefix(a), Self::Prefix(b))
            | (Self::ChoseongPrefix(a), Self::ChoseongPrefix(b))
            | (Self::RegexMatch(a), Self::RegexMatch(b))
            | (Self::FontName(a), Self::FontName(b)) => a == b,
            (
                Self::PhraseMatch {
                    terms: t1,
                    slop: s1,
                },
                Self::PhraseMatch {
                    terms: t2,
                    slop: s2,
                },
            ) => t1 == t2 && s1 == s2,
            (
                Self::FieldEquals {
                    name: n1,
                    value: v1,
                },
                Self::FieldEquals {
                    name: n2,
                    value: v2,
                },
            ) => n1 == n2 && v1 == v2,
            (Self::InSection(a), Self::InSection(b)) => a == b,
            (Self::HasControl(a), Self::HasControl(b)) => a == b,
            (Self::Bold(a), Self::Bold(b))
            | (Self::Italic(a), Self::Italic(b))
            | (Self::Underline(a), Self::Underline(b))
            | (Self::Strikeout(a), Self::Strikeout(b)) => a == b,
            (Self::TextColor(a), Self::TextColor(b)) => a == b,
            (Self::Alignment(a), Self::Alignment(b)) => a == b,
            (Self::StyleId(a), Self::StyleId(b)) => a == b,
            (Self::StyleMatches(a), Self::StyleMatches(b)) => a == b,
            (
                Self::FontSizeBetween {
                    min_pt: a1,
                    max_pt: a2,
                },
                Self::FontSizeBetween {
                    min_pt: b1,
                    max_pt: b2,
                },
            ) => f64_eq_bits(*a1) == f64_eq_bits(*b1) && f64_eq_bits(*a2) == f64_eq_bits(*b2),
            (
                Self::PageRange {
                    start_page: a1,
                    end_page: a2,
                },
                Self::PageRange {
                    start_page: b1,
                    end_page: b2,
                },
            ) => a1 == b1 && a2 == b2,
            (
                Self::CharCountRange { min: a1, max: a2 },
                Self::CharCountRange { min: b1, max: b2 },
            )
            | (
                Self::TableRowsRange { min: a1, max: a2 },
                Self::TableRowsRange { min: b1, max: b2 },
            )
            | (
                Self::TableColsRange { min: a1, max: a2 },
                Self::TableColsRange { min: b1, max: b2 },
            ) => a1 == b1 && a2 == b2,
            (
                Self::HeadingLevelRange { min: a1, max: a2 },
                Self::HeadingLevelRange { min: b1, max: b2 },
            ) => a1 == b1 && a2 == b2,
            (
                Self::WithinRect {
                    page: p1,
                    x: x1,
                    y: y1,
                    w: w1,
                    h: h1,
                },
                Self::WithinRect {
                    page: p2,
                    x: x2,
                    y: y2,
                    w: w2,
                    h: h2,
                },
            ) => {
                p1 == p2
                    && f64_eq_bits(*x1) == f64_eq_bits(*x2)
                    && f64_eq_bits(*y1) == f64_eq_bits(*y2)
                    && f64_eq_bits(*w1) == f64_eq_bits(*w2)
                    && f64_eq_bits(*h1) == f64_eq_bits(*h2)
            }
            (Self::And(a), Self::And(b)) | (Self::Or(a), Self::Or(b)) => a == b,
            (Self::Not(a), Self::Not(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for QueryExprV4 {}

impl From<&QueryExpr> for QueryExprV4 {
    fn from(expr: &QueryExpr) -> Self {
        match expr {
            QueryExpr::TextContains(s) => Self::TextContains(s.clone()),
            QueryExpr::ExactToken(s) => Self::ExactToken(s.clone()),
            QueryExpr::RegexMatch(s) => Self::RegexMatch(s.clone()),
            QueryExpr::PhraseMatch(terms) => Self::PhraseMatch {
                terms: terms.clone(),
                slop: 0,
            },
            QueryExpr::Proximity {
                terms,
                max_distance,
            } => Self::PhraseMatch {
                terms: terms.clone(),
                slop: *max_distance,
            },
            QueryExpr::FieldEquals { name, value } => Self::FieldEquals {
                name: name.clone(),
                value: Some(value.clone()),
            },
            QueryExpr::InSection(s) => Self::InSection(*s),
            QueryExpr::InTable => Self::InTable,
            QueryExpr::HasEquation => Self::HasEquation,
            QueryExpr::HasControl(c) => Self::HasControl(*c),
            QueryExpr::StyleMatches(f) => Self::StyleMatches(f.clone()),
            QueryExpr::OnPage(p) => Self::PageRange {
                start_page: *p as u32,
                end_page: *p as u32,
            },
            QueryExpr::WithinRect { page, x, y, w, h } => Self::WithinRect {
                page: *page,
                x: *x,
                y: *y,
                w: *w,
                h: *h,
            },
            QueryExpr::And(parts) => Self::And(parts.iter().map(Self::from).collect()),
            QueryExpr::Or(parts) => Self::Or(parts.iter().map(Self::from).collect()),
            QueryExpr::Not(inner) => Self::Not(Box::new(Self::from(inner.as_ref()))),
        }
    }
}

impl QueryExprV4 {
    pub fn describe(&self) -> String {
        match self {
            Self::All => "All".to_string(),
            Self::Empty => "Empty".to_string(),
            Self::TextContains(s) => format!("TextContains({s:?})"),
            Self::ExactToken(s) => format!("ExactToken({s:?})"),
            Self::Prefix(s) => format!("Prefix({s:?})"),
            Self::ChoseongPrefix(s) => format!("Choseong({s:?})"),
            Self::RegexMatch(p) => format!("Regex({p:?})"),
            Self::PhraseMatch { terms, slop } => {
                if *slop == 0 {
                    format!("Phrase({terms:?})")
                } else {
                    format!("Proximity({terms:?}, slop={slop})")
                }
            }
            Self::FieldEquals { name, value } => match value {
                Some(v) => format!("Field({name:?} == {v:?})"),
                None => format!("FieldExists({name:?})"),
            },
            Self::InSection(s) => format!("InSection({s})"),
            Self::InTable => "InTable".to_string(),
            Self::HasTable => "HasTable".to_string(),
            Self::HasEquation => "HasEquation".to_string(),
            Self::HasPicture => "HasPicture".to_string(),
            Self::HasFootnote => "HasFootnote".to_string(),
            Self::HasControl(k) => format!("HasControl({k:?})"),
            Self::Bold(b) => format!("Bold({b})"),
            Self::Italic(b) => format!("Italic({b})"),
            Self::Underline(b) => format!("Underline({b})"),
            Self::Strikeout(b) => format!("Strikeout({b})"),
            Self::FontName(f) => format!("Font({f:?})"),
            Self::TextColor(c) => format!("Color(#{:02X}{:02X}{:02X})", c.r, c.g, c.b),
            Self::Alignment(a) => format!("Align({a:?})"),
            Self::StyleId(s) => format!("StyleId({s})"),
            Self::StyleMatches(f) => format!("Style({})", f.summary()),
            Self::FontSizeBetween { min_pt, max_pt } => {
                format!("FontSize({min_pt:.1}..={max_pt:.1}pt)")
            }
            Self::PageRange {
                start_page,
                end_page,
            } => format!("PageRange({start_page}..={end_page})"),
            Self::CharCountRange { min, max } => format!("CharCount({min}..={max})"),
            Self::TableRowsRange { min, max } => format!("TableRows({min}..={max})"),
            Self::TableColsRange { min, max } => format!("TableCols({min}..={max})"),
            Self::HeadingLevelRange { min, max } => format!("HeadingLevel({min}..={max})"),
            Self::WithinRect { page, x, y, w, h } => {
                format!("WithinRect(p={page}, {x:.0},{y:.0},{w:.0}x{h:.0})")
            }
            Self::And(parts) => {
                let inner: Vec<String> = parts.iter().map(Self::describe).collect();
                format!("AND({})", inner.join(", "))
            }
            Self::Or(parts) => {
                let inner: Vec<String> = parts.iter().map(Self::describe).collect();
                format!("OR({})", inner.join(", "))
            }
            Self::Not(inner) => format!("NOT({})", inner.describe()),
        }
    }
}

/// Expands a legacy [`StyleFilter`] into normalized atomic [`QueryExprV4`] predicates so every
/// attribute can leverage Roaring bitsets, Range indexes, and Columnar pushdown uniformly.
fn expand_style_filter(f: &StyleFilter) -> QueryExprV4 {
    if f.is_contradictory() {
        return QueryExprV4::Empty;
    }
    let mut parts = Vec::new();
    if let Some(b) = f.bold {
        parts.push(QueryExprV4::Bold(b));
    }
    if let Some(b) = f.italic {
        parts.push(QueryExprV4::Italic(b));
    }
    if let Some(b) = f.underline {
        parts.push(QueryExprV4::Underline(b));
    }
    if let Some(b) = f.strikeout {
        parts.push(QueryExprV4::Strikeout(b));
    }
    if let Some(ref font) = f.font_name {
        parts.push(QueryExprV4::FontName(font.clone()));
    }
    if let Some((min_pt, max_pt)) = f.font_size_range_pt {
        parts.push(QueryExprV4::FontSizeBetween { min_pt, max_pt });
    }
    if let Some(c) = f.text_color {
        parts.push(QueryExprV4::TextColor(c));
    }
    if let Some(a) = f.alignment {
        parts.push(QueryExprV4::Alignment(a));
    }
    if let Some(h) = f.heading_level {
        parts.push(QueryExprV4::HeadingLevelRange { min: h, max: h });
    }
    if let Some(s) = f.style_id {
        parts.push(QueryExprV4::StyleId(s));
    }
    if let Some(b) = f.in_table {
        parts.push(if b {
            QueryExprV4::InTable
        } else {
            QueryExprV4::Not(Box::new(QueryExprV4::InTable))
        });
    }
    if let Some(b) = f.has_footnote {
        parts.push(if b {
            QueryExprV4::HasFootnote
        } else {
            QueryExprV4::Not(Box::new(QueryExprV4::HasFootnote))
        });
    }
    if let Some(b) = f.has_equation {
        parts.push(if b {
            QueryExprV4::HasEquation
        } else {
            QueryExprV4::Not(Box::new(QueryExprV4::HasEquation))
        });
    }
    if let Some(b) = f.has_picture {
        parts.push(if b {
            QueryExprV4::HasPicture
        } else {
            QueryExprV4::Not(Box::new(QueryExprV4::HasPicture))
        });
    }
    match parts.len() {
        0 => QueryExprV4::All,
        1 => parts.remove(0),
        _ => QueryExprV4::And(parts),
    }
}

/// Algebraic query rewriter for Query Optimizer v4.
///
/// Performs flattening, deduplication, double-negation elimination, De Morgan pushdown,
/// absorption laws, static contradiction/tautology detection, and numeric range tightening
/// (e.g. `FontSize(10..=20) & FontSize(12..=16)` -> `FontSize(12..=16)`;
/// `FontSize(14..=20) & FontSize(8..=10)` -> `Empty`).
pub fn rewrite_query_v4(expr: &QueryExprV4) -> QueryExprV4 {
    match expr {
        QueryExprV4::TextContains(s) if s.is_empty() => QueryExprV4::Empty,
        QueryExprV4::ExactToken(s) if s.trim().is_empty() => QueryExprV4::Empty,
        QueryExprV4::Prefix(s) if s.trim().is_empty() => QueryExprV4::Empty,
        QueryExprV4::ChoseongPrefix(s) if s.trim().is_empty() => QueryExprV4::Empty,
        QueryExprV4::FontName(s) if s.trim().is_empty() => QueryExprV4::Empty,
        QueryExprV4::StyleMatches(f) => rewrite_query_v4(&expand_style_filter(f)),
        QueryExprV4::FontSizeBetween { min_pt, max_pt }
            if !min_pt.is_finite() || !max_pt.is_finite() || min_pt > max_pt =>
        {
            QueryExprV4::Empty
        }
        QueryExprV4::PageRange {
            start_page,
            end_page,
        } if start_page > end_page => QueryExprV4::Empty,
        QueryExprV4::CharCountRange { min, max } if min > max => QueryExprV4::Empty,
        QueryExprV4::TableRowsRange { min, max } if min > max => QueryExprV4::Empty,
        QueryExprV4::TableColsRange { min, max } if min > max => QueryExprV4::Empty,
        QueryExprV4::HeadingLevelRange { min, max } if min > max => QueryExprV4::Empty,
        QueryExprV4::WithinRect { w, h, .. }
            if !w.is_finite() || !h.is_finite() || *w < 0.0 || *h < 0.0 =>
        {
            QueryExprV4::Empty
        }
        QueryExprV4::PhraseMatch { terms, slop } => {
            let norm: Vec<String> = terms
                .iter()
                .flat_map(|t| {
                    tokenize_lower(&t.to_lowercase())
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                })
                .collect();
            match norm.len() {
                0 => QueryExprV4::Empty,
                1 => QueryExprV4::ExactToken(norm[0].clone()),
                _ => QueryExprV4::PhraseMatch {
                    terms: norm,
                    slop: *slop,
                },
            }
        }
        QueryExprV4::Not(inner) => match rewrite_query_v4(inner) {
            QueryExprV4::Not(g) => *g,
            QueryExprV4::Empty => QueryExprV4::All,
            QueryExprV4::All => QueryExprV4::Empty,
            QueryExprV4::Bold(b) => QueryExprV4::Bold(!b),
            QueryExprV4::Italic(b) => QueryExprV4::Italic(!b),
            QueryExprV4::Underline(b) => QueryExprV4::Underline(!b),
            QueryExprV4::Strikeout(b) => QueryExprV4::Strikeout(!b),
            QueryExprV4::Or(parts) => {
                let negated = parts
                    .into_iter()
                    .map(|p| QueryExprV4::Not(Box::new(p)))
                    .collect();
                rewrite_query_v4(&QueryExprV4::And(negated))
            }
            other => QueryExprV4::Not(Box::new(other)),
        },
        QueryExprV4::And(parts) => {
            let mut flat = Vec::with_capacity(parts.len());
            for p in parts {
                match rewrite_query_v4(p) {
                    QueryExprV4::Empty => return QueryExprV4::Empty,
                    QueryExprV4::All => {}
                    QueryExprV4::And(nested) => flat.extend(nested),
                    other => flat.push(other),
                }
            }

            // Tighten numeric range bounds & detect scalar contradictions
            let mut font_range: Option<(f64, f64)> = None;
            let mut page_range: Option<(u32, u32)> = None;
            let mut char_range: Option<(u32, u32)> = None;
            let mut row_range: Option<(u32, u32)> = None;
            let mut col_range: Option<(u32, u32)> = None;
            let mut head_range: Option<(u8, u8)> = None;
            let mut seen_section: Option<usize> = None;
            let mut seen_bold: Option<bool> = None;
            let mut seen_italic: Option<bool> = None;
            let mut seen_underline: Option<bool> = None;
            let mut seen_strikeout: Option<bool> = None;
            let mut kept: Vec<QueryExprV4> = Vec::with_capacity(flat.len());

            for item in flat {
                match item {
                    QueryExprV4::FontSizeBetween { min_pt, max_pt } => {
                        let (lo, hi) = match font_range {
                            Some((a, b)) => (a.max(min_pt), b.min(max_pt)),
                            None => (min_pt, max_pt),
                        };
                        if lo > hi {
                            return QueryExprV4::Empty;
                        }
                        font_range = Some((lo, hi));
                    }
                    QueryExprV4::PageRange {
                        start_page,
                        end_page,
                    } => {
                        let (lo, hi) = match page_range {
                            Some((a, b)) => (a.max(start_page), b.min(end_page)),
                            None => (start_page, end_page),
                        };
                        if lo > hi {
                            return QueryExprV4::Empty;
                        }
                        page_range = Some((lo, hi));
                    }
                    QueryExprV4::CharCountRange { min, max } => {
                        let (lo, hi) = match char_range {
                            Some((a, b)) => (a.max(min), b.min(max)),
                            None => (min, max),
                        };
                        if lo > hi {
                            return QueryExprV4::Empty;
                        }
                        char_range = Some((lo, hi));
                    }
                    QueryExprV4::TableRowsRange { min, max } => {
                        let (lo, hi) = match row_range {
                            Some((a, b)) => (a.max(min), b.min(max)),
                            None => (min, max),
                        };
                        if lo > hi {
                            return QueryExprV4::Empty;
                        }
                        row_range = Some((lo, hi));
                    }
                    QueryExprV4::TableColsRange { min, max } => {
                        let (lo, hi) = match col_range {
                            Some((a, b)) => (a.max(min), b.min(max)),
                            None => (min, max),
                        };
                        if lo > hi {
                            return QueryExprV4::Empty;
                        }
                        col_range = Some((lo, hi));
                    }
                    QueryExprV4::HeadingLevelRange { min, max } => {
                        let (lo, hi) = match head_range {
                            Some((a, b)) => (a.max(min), b.min(max)),
                            None => (min, max),
                        };
                        if lo > hi {
                            return QueryExprV4::Empty;
                        }
                        head_range = Some((lo, hi));
                    }
                    QueryExprV4::InSection(s) => {
                        if let Some(prev) = seen_section {
                            if prev != s {
                                return QueryExprV4::Empty;
                            }
                        } else {
                            seen_section = Some(s);
                            kept.push(QueryExprV4::InSection(s));
                        }
                    }
                    QueryExprV4::Bold(b) => {
                        if let Some(prev) = seen_bold {
                            if prev != b {
                                return QueryExprV4::Empty;
                            }
                        } else {
                            seen_bold = Some(b);
                            kept.push(QueryExprV4::Bold(b));
                        }
                    }
                    QueryExprV4::Italic(b) => {
                        if let Some(prev) = seen_italic {
                            if prev != b {
                                return QueryExprV4::Empty;
                            }
                        } else {
                            seen_italic = Some(b);
                            kept.push(QueryExprV4::Italic(b));
                        }
                    }
                    QueryExprV4::Underline(b) => {
                        if let Some(prev) = seen_underline {
                            if prev != b {
                                return QueryExprV4::Empty;
                            }
                        } else {
                            seen_underline = Some(b);
                            kept.push(QueryExprV4::Underline(b));
                        }
                    }
                    QueryExprV4::Strikeout(b) => {
                        if let Some(prev) = seen_strikeout {
                            if prev != b {
                                return QueryExprV4::Empty;
                            }
                        } else {
                            seen_strikeout = Some(b);
                            kept.push(QueryExprV4::Strikeout(b));
                        }
                    }
                    other => {
                        if !kept.contains(&other) {
                            kept.push(other);
                        }
                    }
                }
            }

            if let Some((min_pt, max_pt)) = font_range {
                kept.push(QueryExprV4::FontSizeBetween { min_pt, max_pt });
            }
            if let Some((start_page, end_page)) = page_range {
                kept.push(QueryExprV4::PageRange {
                    start_page,
                    end_page,
                });
            }
            if let Some((min, max)) = char_range {
                kept.push(QueryExprV4::CharCountRange { min, max });
            }
            if let Some((min, max)) = row_range {
                kept.push(QueryExprV4::TableRowsRange { min, max });
            }
            if let Some((min, max)) = col_range {
                kept.push(QueryExprV4::TableColsRange { min, max });
            }
            if let Some((min, max)) = head_range {
                kept.push(QueryExprV4::HeadingLevelRange { min, max });
            }

            // Absorption: And([a, Or([a, b])]) -> drop redundant Or
            let snapshot = kept.clone();
            kept.retain(|item| {
                if let QueryExprV4::Or(or_parts) = item {
                    !or_parts.iter().any(|op| snapshot.contains(op))
                } else {
                    true
                }
            });

            // Contradiction: x AND Not(x)
            for item in &kept {
                if let QueryExprV4::Not(inner) = item
                    && kept.contains(inner.as_ref())
                {
                    return QueryExprV4::Empty;
                }
            }

            match kept.len() {
                0 => QueryExprV4::All,
                1 => kept.remove(0),
                _ => QueryExprV4::And(kept),
            }
        }
        QueryExprV4::Or(parts) => {
            let mut flat = Vec::with_capacity(parts.len());
            for p in parts {
                match rewrite_query_v4(p) {
                    QueryExprV4::All => return QueryExprV4::All,
                    QueryExprV4::Empty => {}
                    QueryExprV4::Or(nested) => flat.extend(nested),
                    other => flat.push(other),
                }
            }

            let mut deduped = Vec::with_capacity(flat.len());
            for item in flat {
                if !deduped.contains(&item) {
                    deduped.push(item);
                }
            }

            // Absorption: Or([a, And([a, b])]) -> drop redundant And
            let snapshot = deduped.clone();
            deduped.retain(|item| {
                if let QueryExprV4::And(and_parts) = item {
                    !and_parts.iter().any(|ap| snapshot.contains(ap))
                } else {
                    true
                }
            });

            // Tautology: x OR Not(x)
            for item in &deduped {
                if let QueryExprV4::Not(inner) = item
                    && deduped.contains(inner.as_ref())
                {
                    return QueryExprV4::All;
                }
            }

            match deduped.len() {
                0 => QueryExprV4::Empty,
                1 => deduped.remove(0),
                _ => QueryExprV4::Or(deduped),
            }
        }
        other => other.clone(),
    }
}

/// Deterministic 64-bit FNV-1a canonical hash of `(QueryExprV4, QueryOptions)` for W-TinyLFU caching.
pub fn canonical_query_v4_hash(expr: &QueryExprV4, opts: &QueryOptions) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    fn write_bytes(state: &mut u64, bytes: &[u8]) {
        for &b in bytes {
            *state ^= u64::from(b);
            *state = state.wrapping_mul(PRIME);
        }
    }

    fn write_str(state: &mut u64, s: &str) {
        write_bytes(state, &(s.len() as u64).to_le_bytes());
        write_bytes(state, s.as_bytes());
    }

    fn hash_expr(state: &mut u64, e: &QueryExprV4) {
        match e {
            QueryExprV4::All => write_bytes(state, &[0]),
            QueryExprV4::Empty => write_bytes(state, &[1]),
            QueryExprV4::TextContains(s) => {
                write_bytes(state, &[2]);
                write_str(state, s);
            }
            QueryExprV4::ExactToken(s) => {
                write_bytes(state, &[3]);
                write_str(state, s);
            }
            QueryExprV4::Prefix(s) => {
                write_bytes(state, &[4]);
                write_str(state, s);
            }
            QueryExprV4::ChoseongPrefix(s) => {
                write_bytes(state, &[5]);
                write_str(state, s);
            }
            QueryExprV4::RegexMatch(s) => {
                write_bytes(state, &[6]);
                write_str(state, s);
            }
            QueryExprV4::PhraseMatch { terms, slop } => {
                write_bytes(state, &[7]);
                write_bytes(state, &(*slop as u64).to_le_bytes());
                write_bytes(state, &(terms.len() as u64).to_le_bytes());
                for t in terms {
                    write_str(state, t);
                }
            }
            QueryExprV4::FieldEquals { name, value } => {
                write_bytes(state, &[8]);
                write_str(state, name);
                match value {
                    Some(v) => {
                        write_bytes(state, &[1]);
                        write_str(state, v);
                    }
                    None => write_bytes(state, &[0]),
                }
            }
            QueryExprV4::InSection(s) => {
                write_bytes(state, &[9]);
                write_bytes(state, &(*s as u64).to_le_bytes());
            }
            QueryExprV4::InTable => write_bytes(state, &[10]),
            QueryExprV4::HasTable => write_bytes(state, &[11]),
            QueryExprV4::HasEquation => write_bytes(state, &[12]),
            QueryExprV4::HasPicture => write_bytes(state, &[13]),
            QueryExprV4::HasFootnote => write_bytes(state, &[14]),
            QueryExprV4::HasControl(c) => write_bytes(state, &[15, *c as u8]),
            QueryExprV4::Bold(b) => write_bytes(state, &[16, u8::from(*b)]),
            QueryExprV4::Italic(b) => write_bytes(state, &[17, u8::from(*b)]),
            QueryExprV4::Underline(b) => write_bytes(state, &[18, u8::from(*b)]),
            QueryExprV4::Strikeout(b) => write_bytes(state, &[19, u8::from(*b)]),
            QueryExprV4::FontName(s) => {
                write_bytes(state, &[20]);
                write_str(state, s);
            }
            QueryExprV4::TextColor(c) => {
                write_bytes(state, &[21, c.r, c.g, c.b]);
            }
            QueryExprV4::Alignment(a) => {
                write_bytes(state, &[22]);
                write_str(state, alignment_key(*a));
            }
            QueryExprV4::StyleId(id) => {
                write_bytes(state, &[23]);
                write_bytes(state, &id.to_le_bytes());
            }
            QueryExprV4::StyleMatches(f) => {
                write_bytes(state, &[24]);
                write_str(state, &f.summary());
            }
            QueryExprV4::FontSizeBetween { min_pt, max_pt } => {
                write_bytes(state, &[25]);
                write_bytes(state, &f64_eq_bits(*min_pt).to_le_bytes());
                write_bytes(state, &f64_eq_bits(*max_pt).to_le_bytes());
            }
            QueryExprV4::PageRange {
                start_page,
                end_page,
            } => {
                write_bytes(state, &[26]);
                write_bytes(state, &start_page.to_le_bytes());
                write_bytes(state, &end_page.to_le_bytes());
            }
            QueryExprV4::CharCountRange { min, max } => {
                write_bytes(state, &[27]);
                write_bytes(state, &min.to_le_bytes());
                write_bytes(state, &max.to_le_bytes());
            }
            QueryExprV4::TableRowsRange { min, max } => {
                write_bytes(state, &[28]);
                write_bytes(state, &min.to_le_bytes());
                write_bytes(state, &max.to_le_bytes());
            }
            QueryExprV4::TableColsRange { min, max } => {
                write_bytes(state, &[29]);
                write_bytes(state, &min.to_le_bytes());
                write_bytes(state, &max.to_le_bytes());
            }
            QueryExprV4::HeadingLevelRange { min, max } => {
                write_bytes(state, &[30, *min, *max]);
            }
            QueryExprV4::WithinRect { page, x, y, w, h } => {
                write_bytes(state, &[31]);
                write_bytes(state, &(*page as u64).to_le_bytes());
                write_bytes(state, &f64_eq_bits(*x).to_le_bytes());
                write_bytes(state, &f64_eq_bits(*y).to_le_bytes());
                write_bytes(state, &f64_eq_bits(*w).to_le_bytes());
                write_bytes(state, &f64_eq_bits(*h).to_le_bytes());
            }
            QueryExprV4::And(parts) => {
                write_bytes(state, &[32]);
                write_bytes(state, &(parts.len() as u64).to_le_bytes());
                for p in parts {
                    hash_expr(state, p);
                }
            }
            QueryExprV4::Or(parts) => {
                write_bytes(state, &[33]);
                write_bytes(state, &(parts.len() as u64).to_le_bytes());
                for p in parts {
                    hash_expr(state, p);
                }
            }
            QueryExprV4::Not(inner) => {
                write_bytes(state, &[34]);
                hash_expr(state, inner);
            }
        }
    }

    let mut state = OFFSET;
    hash_expr(&mut state, expr);
    match opts.limit {
        Some(l) => {
            write_bytes(&mut state, &[1]);
            write_bytes(&mut state, &(l as u64).to_le_bytes());
        }
        None => write_bytes(&mut state, &[0]),
    }
    write_bytes(&mut state, &(opts.offset as u64).to_le_bytes());
    write_bytes(&mut state, &[u8::from(opts.sort_by_score)]);
    state
}

// ============================================================================
// 3. EXPLAIN & EXPLAIN ANALYZE Structures (JSON + Pretty ASCII Tree)
// ============================================================================

/// Per-operator runtime and cost metrics recorded during `EXPLAIN ANALYZE`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainOperatorMetrics {
    pub operator: String,
    pub predicate: String,
    pub est_rows: usize,
    pub actual_rows: usize,
    pub actual_rows_in: usize,
    pub elapsed_ns: u64,
    pub est_cost: f64,
    pub selectivity: f64,
    pub estimation_error_ratio: f64,
    pub container_kind: String,
    pub containers_touched: usize,
    pub cache_hit: bool,
    pub children: Vec<ExplainOperatorMetrics>,
}

impl ExplainOperatorMetrics {
    fn format_tree_rec(&self, prefix: &str, is_last: bool, is_root: bool, out: &mut String) {
        if !is_root {
            out.push_str(prefix);
            out.push_str(if is_last { "└─ " } else { "├─ " });
        }
        out.push_str(&format!(
            "{} [{}] (est_rows={}, actual_rows={}, elapsed_ns={}, container={}, touched={}, cache_hit={})\n",
            self.operator,
            self.predicate,
            self.est_rows,
            self.actual_rows,
            self.elapsed_ns,
            self.container_kind,
            self.containers_touched,
            self.cache_hit,
        ));
        let child_prefix = if is_root {
            String::new()
        } else {
            format!("{prefix}{}", if is_last { "   " } else { "│  " })
        };
        let count = self.children.len();
        for (i, ch) in self.children.iter().enumerate() {
            ch.format_tree_rec(&child_prefix, i + 1 == count, false, out);
        }
    }
}

/// Complete `EXPLAIN ANALYZE` report containing operator tree, timing, and cache telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainAnalyzeReport {
    pub revision: u64,
    pub total_entries: usize,
    pub cache_hit: bool,
    pub total_elapsed_ns: u64,
    pub est_rows: usize,
    pub actual_rows: usize,
    pub rewritten_query: String,
    pub root: ExplainOperatorMetrics,
}

impl ExplainAnalyzeReport {
    /// Formats a PostgreSQL-style indented ASCII tree showing per-operator estimates,
    /// actual row counts, nanosecond latency, Roaring/B-Tree/Trie container kinds, and cache status.
    pub fn format_tree(&self) -> String {
        let mut out = format!(
            "EXPLAIN ANALYZE v4 (rev={}, total_entries={}, cache_hit={}, est_rows={}, actual_rows={}, total_elapsed_ns={})\n",
            self.revision,
            self.total_entries,
            self.cache_hit,
            self.est_rows,
            self.actual_rows,
            self.total_elapsed_ns,
        );
        self.root.format_tree_rec("", true, true, &mut out);
        out
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Static cost-estimated plan produced by [`QueryPlannerV4::explain`] without executing the query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplainPlanV4 {
    pub revision: u64,
    pub total_entries: usize,
    pub est_rows: usize,
    pub est_cost: f64,
    pub rewritten_query: String,
    pub root: ExplainOperatorMetrics,
}

impl ExplainPlanV4 {
    pub fn format_tree(&self) -> String {
        let mut out = format!(
            "EXPLAIN v4 (rev={}, total_entries={}, est_rows={}, est_cost={:.2})\n",
            self.revision, self.total_entries, self.est_rows, self.est_cost,
        );
        self.root.format_tree_rec("", true, true, &mut out);
        out
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Query execution result returned by [`QueryPlannerV4`] and [`QueryV4`](super::fluent::QueryV4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResultV4 {
    pub hits: Vec<SearchHit>,
    pub scored_hits: Vec<ScoredSearchHit>,
    pub total_matched: usize,
    pub elapsed_ns: u64,
    pub cache_hit: bool,
    pub plan: ExplainPlanV4,
}

// ============================================================================
// 4. Physical Operator Plan & Cost-Based PlannerV4
// ============================================================================

#[derive(Debug, Clone)]
enum PhysicalOp {
    AllEntries,
    EmptyResult,
    RoaringTrigramScan {
        query: String,
        trigrams: Vec<String>,
    },
    LinearTextScan {
        query: String,
    },
    RoaringTokenLookup {
        token: String,
    },
    RadixTriePrefixScan {
        prefix: String,
    },
    RadixTrieChoseongScan {
        choseong: String,
    },
    RegexAnchorScan {
        pattern: String,
        trigrams: Vec<String>,
    },
    LinearRegexScan {
        pattern: String,
    },
    PhrasePositionalScan {
        terms: Vec<String>,
        slop: usize,
    },
    FieldHashLookup {
        name: String,
        value: Option<String>,
    },
    SectionRunScan {
        section: usize,
    },
    RoaringBitmaskScan {
        kind: BitmaskKind,
    },
    BTreeRangeScan {
        kind: RangeKind,
    },
    SpatialRectScan {
        page: usize,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    RoaringIntersect,
    RoaringUnion,
    RoaringComplement,
}

#[derive(Debug, Clone)]
enum BitmaskKind {
    InTable,
    HasTable,
    HasEquation,
    HasPicture,
    HasFootnote,
    Bold(bool),
    Italic(bool),
    Underline(bool),
    Strikeout(bool),
    FontName(String),
    TextColor(ColorRef),
    Alignment(Alignment),
    StyleId(u16),
    Control(ControlKindFilter),
}

#[derive(Debug, Clone)]
enum RangeKind {
    FontSize { min_pt: f64, max_pt: f64 },
    Page { start_page: u32, end_page: u32 },
    CharCount { min: u32, max: u32 },
    TableRows { min: u32, max: u32 },
    TableCols { min: u32, max: u32 },
    HeadingLevel { min: u8, max: u8 },
}

#[derive(Debug, Clone)]
struct PhysicalNode {
    op: PhysicalOp,
    operator_name: String,
    predicate: String,
    est_rows: usize,
    selectivity: f64,
    est_cost: f64,
    container_hint: String,
    children: Vec<PhysicalNode>,
    /// Optional fused columnar pushdown filter applied directly to this node's output.
    pushed_filter: Option<ColumnarFilter>,
}

/// Attempts to convert a predicate into an exact [`ColumnarFilter`] for vectorized pushdown.
fn expr_to_exact_columnar_filter(expr: &QueryExprV4) -> Option<ColumnarFilter> {
    let mut f = ColumnarFilter::default();
    match expr {
        QueryExprV4::InTable => f.required_flags |= style_flags::FLAG_IN_TABLE,
        QueryExprV4::HasTable => f.required_flags |= style_flags::FLAG_HAS_TABLE,
        QueryExprV4::HasEquation => f.required_flags |= style_flags::FLAG_HAS_EQUATION,
        QueryExprV4::HasPicture => f.required_flags |= style_flags::FLAG_HAS_PICTURE,
        QueryExprV4::HasFootnote => f.required_flags |= style_flags::FLAG_HAS_FOOTNOTE,
        QueryExprV4::Bold(true) => f.required_flags |= style_flags::FLAG_BOLD,
        QueryExprV4::Bold(false) => f.forbidden_flags |= style_flags::FLAG_BOLD,
        QueryExprV4::Italic(true) => f.required_flags |= style_flags::FLAG_ITALIC,
        QueryExprV4::Italic(false) => f.forbidden_flags |= style_flags::FLAG_ITALIC,
        QueryExprV4::Underline(true) => f.required_flags |= style_flags::FLAG_UNDERLINE,
        QueryExprV4::Underline(false) => f.forbidden_flags |= style_flags::FLAG_UNDERLINE,
        QueryExprV4::Strikeout(true) => f.required_flags |= style_flags::FLAG_STRIKEOUT,
        QueryExprV4::Strikeout(false) => f.forbidden_flags |= style_flags::FLAG_STRIKEOUT,
        QueryExprV4::InSection(s) => f.section_id = Some((*s).min(u16::MAX as usize) as u16),
        QueryExprV4::CharCountRange { min, max } => f.char_count_range = Some((*min, *max)),
        QueryExprV4::TableRowsRange { min, max } => {
            f.table_rows_range = Some((
                (*min).min(u16::MAX as u32) as u16,
                (*max).min(u16::MAX as u32) as u16,
            ));
        }
        QueryExprV4::TableColsRange { min, max } => {
            f.table_cols_range = Some((
                (*min).min(u16::MAX as u32) as u16,
                (*max).min(u16::MAX as u32) as u16,
            ));
        }
        QueryExprV4::Not(inner) => match inner.as_ref() {
            QueryExprV4::InTable => f.forbidden_flags |= style_flags::FLAG_IN_TABLE,
            QueryExprV4::HasTable => f.forbidden_flags |= style_flags::FLAG_HAS_TABLE,
            QueryExprV4::HasEquation => f.forbidden_flags |= style_flags::FLAG_HAS_EQUATION,
            QueryExprV4::HasPicture => f.forbidden_flags |= style_flags::FLAG_HAS_PICTURE,
            QueryExprV4::HasFootnote => f.forbidden_flags |= style_flags::FLAG_HAS_FOOTNOTE,
            _ => return None,
        },
        _ => return None,
    }
    Some(f)
}

/// Cost-based Query Optimizer v4 planner and executor operating on [`DocumentIndexV4`].
pub struct QueryPlannerV4<'a> {
    index: &'a DocumentIndexV4,
}

impl<'a> QueryPlannerV4<'a> {
    pub fn new(index: &'a DocumentIndexV4) -> Self {
        Self { index }
    }

    /// Produces a static cost-estimated [`ExplainPlanV4`] without executing the query.
    pub fn explain(&self, expr: &QueryExprV4) -> ExplainPlanV4 {
        let rewritten = rewrite_query_v4(expr);
        let phys = self.compile(&rewritten);
        let root = Self::physical_to_static_explain(&phys);
        ExplainPlanV4 {
            revision: self.index.revision,
            total_entries: self.index.total_entries(),
            est_rows: phys.est_rows,
            est_cost: phys.est_cost,
            rewritten_query: rewritten.describe(),
            root,
        }
    }

    /// Executes `expr` with full per-operator nanosecond instrumentation, returning [`ExplainAnalyzeReport`].
    pub fn explain_analyze(
        &self,
        expr: &QueryExprV4,
        _opts: &QueryOptions,
    ) -> ExplainAnalyzeReport {
        let total_timer = QueryTimerNs::start();
        let rewritten = rewrite_query_v4(expr);
        let phys = self.compile(&rewritten);
        let (matched, root) = self.eval_with_metrics(&phys);
        let total_elapsed_ns = total_timer.elapsed_ns();
        ExplainAnalyzeReport {
            revision: self.index.revision,
            total_entries: self.index.total_entries(),
            cache_hit: false,
            total_elapsed_ns,
            est_rows: phys.est_rows,
            actual_rows: matched.cardinality() as usize,
            rewritten_query: rewritten.describe(),
            root,
        }
    }

    /// Executes `expr` with cache lookup and returns an [`ExplainAnalyzeReport`] reflecting cache hits.
    pub fn explain_analyze_with_cache(
        &self,
        expr: &QueryExprV4,
        opts: &QueryOptions,
        cache: &mut AdaptiveQueryCache<Arc<QueryResultV4>>,
    ) -> ExplainAnalyzeReport {
        let total_timer = QueryTimerNs::start();
        let rewritten = rewrite_query_v4(expr);
        let hash = canonical_query_v4_hash(&rewritten, opts);
        if let Some(cached) = cache.get(self.index.revision, hash) {
            let elapsed = total_timer.elapsed_ns();
            let mut root = cached.plan.root.clone();
            root.actual_rows = cached.total_matched;
            root.actual_rows_in = cached.total_matched;
            root.elapsed_ns = elapsed;
            root.cache_hit = true;
            root.container_kind = "W-TinyLFU Cache".to_string();
            return ExplainAnalyzeReport {
                revision: self.index.revision,
                total_entries: self.index.total_entries(),
                cache_hit: true,
                total_elapsed_ns: elapsed,
                est_rows: cached.plan.est_rows,
                actual_rows: cached.total_matched,
                rewritten_query: rewritten.describe(),
                root,
            };
        }

        let phys = self.compile(&rewritten);
        let (matched, root) = self.eval_with_metrics(&phys);
        let total_elapsed_ns = total_timer.elapsed_ns();

        // Populate cache so subsequent identical queries hit!
        let result =
            self.materialize_result(&rewritten, &phys, &matched, opts, total_elapsed_ns, false);
        cache.insert(self.index.revision, hash, Arc::new(result));

        ExplainAnalyzeReport {
            revision: self.index.revision,
            total_entries: self.index.total_entries(),
            cache_hit: false,
            total_elapsed_ns,
            est_rows: phys.est_rows,
            actual_rows: matched.cardinality() as usize,
            rewritten_query: rewritten.describe(),
            root,
        }
    }

    /// Executes `expr` and returns exact match count via pure Roaring cardinality (zero string materialization).
    pub fn count(&self, expr: &QueryExprV4) -> usize {
        let rewritten = rewrite_query_v4(expr);
        let phys = self.compile(&rewritten);
        let (matched, _) = self.eval_with_metrics(&phys);
        matched.cardinality() as usize
    }

    /// Executes `expr` with `opts` (BM25 ranking, pagination).
    pub fn execute(&self, expr: &QueryExprV4, opts: &QueryOptions) -> QueryResultV4 {
        let timer = QueryTimerNs::start();
        let rewritten = rewrite_query_v4(expr);
        let phys = self.compile(&rewritten);
        let (matched, _) = self.eval_with_metrics(&phys);
        let elapsed_ns = timer.elapsed_ns();
        self.materialize_result(&rewritten, &phys, &matched, opts, elapsed_ns, false)
    }

    /// Executes `expr` through an [`AdaptiveQueryCache`], returning a shared `Arc<QueryResultV4>`.
    pub fn execute_with_cache(
        &self,
        expr: &QueryExprV4,
        opts: &QueryOptions,
        cache: &mut AdaptiveQueryCache<Arc<QueryResultV4>>,
    ) -> Arc<QueryResultV4> {
        let rewritten = rewrite_query_v4(expr);
        let hash = canonical_query_v4_hash(&rewritten, opts);
        if let Some(hit) = cache.get(self.index.revision, hash) {
            let mut cloned = (*hit).clone();
            cloned.cache_hit = true;
            cloned.elapsed_ns = 0;
            return Arc::new(cloned);
        }
        let timer = QueryTimerNs::start();
        let phys = self.compile(&rewritten);
        let (matched, _) = self.eval_with_metrics(&phys);
        let elapsed_ns = timer.elapsed_ns();
        let result =
            Arc::new(self.materialize_result(&rewritten, &phys, &matched, opts, elapsed_ns, false));
        cache.insert(self.index.revision, hash, Arc::clone(&result));
        result
    }

    fn materialize_result(
        &self,
        rewritten: &QueryExprV4,
        phys: &PhysicalNode,
        matched: &RoaringBitSet,
        opts: &QueryOptions,
        elapsed_ns: u64,
        cache_hit: bool,
    ) -> QueryResultV4 {
        let total_matched = matched.cardinality() as usize;
        let needle_hint = extract_primary_needle_v4(rewritten);
        let mut terms = ScoringTermsV4::default();
        extract_scoring_terms_v4(rewritten, &mut terms);

        let mut scored_pairs: Vec<(u32, ScoredSearchHit)> = if opts.sort_by_score {
            matched
                .iter()
                .filter_map(|id| {
                    let score = self.score_bm25(id, &terms, total_matched.max(1));
                    let hit = self.entry_to_hit(id, needle_hint.as_deref(), &terms.regexes)?;
                    Some((id, ScoredSearchHit { hit, score }))
                })
                .collect()
        } else {
            // Fast path when unsorted: use Roaring skip/take directly before building SearchHits!
            matched
                .iter()
                .skip(opts.offset)
                .take(opts.limit.unwrap_or(usize::MAX))
                .filter_map(|id| {
                    let score = self.score_bm25(id, &terms, total_matched.max(1));
                    let hit = self.entry_to_hit(id, needle_hint.as_deref(), &terms.regexes)?;
                    Some((id, ScoredSearchHit { hit, score }))
                })
                .collect()
        };

        if opts.sort_by_score {
            scored_pairs.sort_by(|(id_a, a), (id_b, b)| {
                b.score.total_cmp(&a.score).then_with(|| id_a.cmp(id_b))
            });
            scored_pairs = scored_pairs
                .into_iter()
                .skip(opts.offset)
                .take(opts.limit.unwrap_or(usize::MAX))
                .collect();
        }

        let mut hits = Vec::with_capacity(scored_pairs.len());
        let mut scored_hits = Vec::with_capacity(scored_pairs.len());
        for (_, sh) in scored_pairs {
            hits.push(sh.hit.clone());
            scored_hits.push(sh);
        }

        let plan = ExplainPlanV4 {
            revision: self.index.revision,
            total_entries: self.index.total_entries(),
            est_rows: phys.est_rows,
            est_cost: phys.est_cost,
            rewritten_query: rewritten.describe(),
            root: Self::physical_to_static_explain(phys),
        };

        QueryResultV4 {
            hits,
            scored_hits,
            total_matched,
            elapsed_ns,
            cache_hit,
            plan,
        }
    }

    fn entry_to_hit(
        &self,
        entry_id: u32,
        needle_lower: Option<&str>,
        regexes: &[BoundedRegex],
    ) -> Option<SearchHit> {
        let idx = entry_id as usize;
        if idx >= self.index.columns.len() {
            return None;
        }
        let text = self.index.columns.text(idx);
        let text_lower = self.index.columns.text_lower(idx);
        let char_offset = needle_lower
            .and_then(|n| {
                text_lower
                    .find(n)
                    .map(|byte_pos| text_lower[..byte_pos].chars().count())
            })
            .or_else(|| {
                regexes
                    .iter()
                    .find_map(|re| re.find(text).map(|(start, _)| start))
            })
            .unwrap_or(0);

        Some(SearchHit {
            section: self.index.columns.section_ids[idx] as usize,
            paragraph: self.index.columns.para_ids[idx] as usize,
            location: self.index.columns.locations[idx].clone(),
            table_cell: self.index.columns.table_cells[idx],
            char_offset,
            snippet: text.to_string(),
        })
    }

    fn physical_to_static_explain(node: &PhysicalNode) -> ExplainOperatorMetrics {
        let mut children: Vec<ExplainOperatorMetrics> = node
            .children
            .iter()
            .map(Self::physical_to_static_explain)
            .collect();
        if let Some(ref pf) = node.pushed_filter {
            children.push(ExplainOperatorMetrics {
                operator: "ColumnarPushdownFilter".to_string(),
                predicate: pf.summary(),
                est_rows: node.est_rows,
                actual_rows: 0,
                actual_rows_in: 0,
                elapsed_ns: 0,
                est_cost: 0.25,
                selectivity: node.selectivity,
                estimation_error_ratio: 1.0,
                container_kind: "ColumnarSoA(Batch64)".to_string(),
                containers_touched: 0,
                cache_hit: false,
                children: Vec::new(),
            });
        }
        ExplainOperatorMetrics {
            operator: node.operator_name.clone(),
            predicate: node.predicate.clone(),
            est_rows: node.est_rows,
            actual_rows: 0,
            actual_rows_in: 0,
            elapsed_ns: 0,
            est_cost: node.est_cost,
            selectivity: node.selectivity,
            estimation_error_ratio: 1.0,
            container_kind: node.container_hint.clone(),
            containers_touched: 0,
            cache_hit: false,
            children,
        }
    }

    // ------------------------------------------------------------------------
    // Compilation & Cost Estimation (Histogram + Exact Roaring Cardinality)
    // ------------------------------------------------------------------------

    fn compile(&self, expr: &QueryExprV4) -> PhysicalNode {
        let total = self.index.total_entries();
        let n = total.max(1) as f64;

        match expr {
            QueryExprV4::All => PhysicalNode {
                op: PhysicalOp::AllEntries,
                operator_name: "AllEntriesScan".to_string(),
                predicate: "All".to_string(),
                est_rows: total,
                selectivity: if total == 0 { 0.0 } else { 1.0 },
                est_cost: 0.5 + n * 0.02,
                container_hint: "Roaring(Run)".to_string(),
                children: Vec::new(),
                pushed_filter: None,
            },
            QueryExprV4::Empty => PhysicalNode {
                op: PhysicalOp::EmptyResult,
                operator_name: "EmptyResult".to_string(),
                predicate: "Empty".to_string(),
                est_rows: 0,
                selectivity: 0.0,
                est_cost: 0.0,
                container_hint: "Roaring(Empty)".to_string(),
                children: Vec::new(),
                pushed_filter: None,
            },
            QueryExprV4::TextContains(query) => {
                let lower = query.to_lowercase();
                let chars: Vec<char> = lower.chars().collect();
                if chars.len() >= 3 {
                    let tgs = unique_trigrams(&chars);
                    let (est, cost, container) = self.estimate_trigrams(&tgs, total);
                    PhysicalNode {
                        op: PhysicalOp::RoaringTrigramScan {
                            query: lower,
                            trigrams: tgs,
                        },
                        operator_name: "RoaringTrigramScan".to_string(),
                        predicate: expr.describe(),
                        est_rows: est,
                        selectivity: (est as f64 / n).min(1.0),
                        est_cost: cost,
                        container_hint: container,
                        children: Vec::new(),
                        pushed_filter: None,
                    }
                } else {
                    let est = ((n * 0.25).ceil() as usize).min(total);
                    PhysicalNode {
                        op: PhysicalOp::LinearTextScan { query: lower },
                        operator_name: "LinearTextScan".to_string(),
                        predicate: expr.describe(),
                        est_rows: est,
                        selectivity: if total == 0 { 0.0 } else { est as f64 / n },
                        est_cost: 12.0 + n * 1.5,
                        container_hint: "ColumnarSoA(TextArena)".to_string(),
                        children: Vec::new(),
                        pushed_filter: None,
                    }
                }
            }
            QueryExprV4::ExactToken(tok) => {
                let norm = tok.trim().to_lowercase();
                let (est, container) = match self.index.trie.exact_term(&norm) {
                    Some(bs) => (bs.cardinality() as usize, bs.container_summary()),
                    None => (0, "Roaring(Empty)".to_string()),
                };
                let cost = if est == 0 {
                    0.3
                } else {
                    0.8 + (est as f64) * 0.08
                };
                PhysicalNode {
                    op: PhysicalOp::RoaringTokenLookup { token: norm },
                    operator_name: "RoaringTokenLookup".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: cost,
                    container_hint: container,
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::Prefix(pref) => {
                let est = self.index.trie.estimate_prefix_cardinality(pref);
                let cost = if est == 0 {
                    0.5
                } else {
                    1.2 + (est as f64) * 0.12
                };
                PhysicalNode {
                    op: PhysicalOp::RadixTriePrefixScan {
                        prefix: pref.clone(),
                    },
                    operator_name: "RadixTriePrefixScan".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: cost,
                    container_hint: "RadixTrie(UTF8+Jamo)".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::ChoseongPrefix(cho) => {
                let est = self.index.trie.choseong_search(cho).cardinality() as usize;
                let cost = if est == 0 {
                    0.5
                } else {
                    1.1 + (est as f64) * 0.12
                };
                PhysicalNode {
                    op: PhysicalOp::RadixTrieChoseongScan {
                        choseong: cho.clone(),
                    },
                    operator_name: "RadixTrieChoseongScan".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: cost,
                    container_hint: "RadixTrie(Choseong)".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::RegexMatch(pattern) => match BoundedRegex::compile(pattern) {
                Err(_) => PhysicalNode {
                    op: PhysicalOp::EmptyResult,
                    operator_name: "EmptyResult(InvalidRegex)".to_string(),
                    predicate: expr.describe(),
                    est_rows: 0,
                    selectivity: 0.0,
                    est_cost: 0.0,
                    container_hint: "Roaring(Empty)".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                },
                Ok(re) => {
                    let anchors = re.required_literals().to_vec();
                    let mut tgs = Vec::new();
                    let mut seen = HashSet::new();
                    for anc in &anchors {
                        let chars: Vec<char> = anc.chars().collect();
                        for tg in unique_trigrams(&chars) {
                            if seen.insert(tg.clone()) {
                                tgs.push(tg);
                            }
                        }
                    }
                    if !tgs.is_empty() {
                        let (est, base_cost, container) = self.estimate_trigrams(&tgs, total);
                        PhysicalNode {
                            op: PhysicalOp::RegexAnchorScan {
                                pattern: pattern.clone(),
                                trigrams: tgs,
                            },
                            operator_name: "RegexAnchorScan".to_string(),
                            predicate: expr.describe(),
                            est_rows: est,
                            selectivity: (est as f64 / n).min(1.0),
                            est_cost: base_cost + (est as f64) * 0.5,
                            container_hint: container,
                            children: Vec::new(),
                            pushed_filter: None,
                        }
                    } else {
                        let est = ((n * 0.25).ceil() as usize).min(total);
                        PhysicalNode {
                            op: PhysicalOp::LinearRegexScan {
                                pattern: pattern.clone(),
                            },
                            operator_name: "LinearRegexScan".to_string(),
                            predicate: expr.describe(),
                            est_rows: est,
                            selectivity: if total == 0 { 0.0 } else { est as f64 / n },
                            est_cost: 15.0 + n * 2.5,
                            container_hint: "ColumnarSoA(TextArena)".to_string(),
                            children: Vec::new(),
                            pushed_filter: None,
                        }
                    }
                }
            },
            QueryExprV4::PhraseMatch { terms, slop } => {
                let mut min_df = usize::MAX;
                for t in terms {
                    let df = self
                        .index
                        .trie
                        .exact_term(t)
                        .map_or(0, |bs| bs.cardinality() as usize);
                    min_df = min_df.min(df);
                }
                let est = if min_df == usize::MAX || min_df == 0 {
                    0
                } else {
                    ((min_df as f64) * 0.55).ceil().max(1.0) as usize
                };
                let cost = if est == 0 {
                    0.4
                } else {
                    1.2 + (terms.len() as f64) * 0.25 + (min_df as f64) * 0.25
                };
                PhysicalNode {
                    op: PhysicalOp::PhrasePositionalScan {
                        terms: terms.clone(),
                        slop: *slop,
                    },
                    operator_name: if *slop == 0 {
                        "PhrasePositionalScan".to_string()
                    } else {
                        "ProximityPositionalScan".to_string()
                    },
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: cost,
                    container_hint: "PositionalIndex+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::FieldEquals { name, value } => {
                let est = match value {
                    Some(v) => self
                        .index
                        .fields
                        .get(name)
                        .map_or(0, |list| list.iter().filter(|e| e.value == *v).count()),
                    None => self
                        .index
                        .field_names
                        .get(name)
                        .map_or(0, |bs| bs.cardinality() as usize),
                };
                PhysicalNode {
                    op: PhysicalOp::FieldHashLookup {
                        name: name.clone(),
                        value: value.clone(),
                    },
                    operator_name: "FieldHashLookup".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: if est == 0 {
                        0.25
                    } else {
                        0.7 + (est as f64) * 0.1
                    },
                    container_hint: "FieldHash+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::InSection(sec) => {
                let (s, e) = self
                    .index
                    .section_ranges
                    .get(*sec)
                    .copied()
                    .unwrap_or((0, 0));
                let est = e.saturating_sub(s) as usize;
                PhysicalNode {
                    op: PhysicalOp::SectionRunScan { section: *sec },
                    operator_name: "SectionRunScan".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.3 + (est as f64) * 0.02,
                    container_hint: "Roaring(Run)".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::InTable => {
                self.compile_bitmask(BitmaskKind::InTable, &self.index.in_table, expr)
            }
            QueryExprV4::HasTable => {
                self.compile_bitmask(BitmaskKind::HasTable, &self.index.has_table, expr)
            }
            QueryExprV4::HasEquation => {
                self.compile_bitmask(BitmaskKind::HasEquation, &self.index.has_equation, expr)
            }
            QueryExprV4::HasPicture => {
                self.compile_bitmask(BitmaskKind::HasPicture, &self.index.has_picture, expr)
            }
            QueryExprV4::HasFootnote => {
                self.compile_bitmask(BitmaskKind::HasFootnote, &self.index.has_footnote, expr)
            }
            QueryExprV4::Bold(want) => {
                let est = if *want {
                    self.index.bold.cardinality() as usize
                } else {
                    total.saturating_sub(self.index.bold.cardinality() as usize)
                };
                self.compile_bitmask_with_est(
                    BitmaskKind::Bold(*want),
                    est,
                    self.index.bold.container_summary(),
                    expr,
                )
            }
            QueryExprV4::Italic(want) => {
                let est = if *want {
                    self.index.italic.cardinality() as usize
                } else {
                    total.saturating_sub(self.index.italic.cardinality() as usize)
                };
                self.compile_bitmask_with_est(
                    BitmaskKind::Italic(*want),
                    est,
                    self.index.italic.container_summary(),
                    expr,
                )
            }
            QueryExprV4::Underline(want) => {
                let est = if *want {
                    self.index.underline.cardinality() as usize
                } else {
                    total.saturating_sub(self.index.underline.cardinality() as usize)
                };
                self.compile_bitmask_with_est(
                    BitmaskKind::Underline(*want),
                    est,
                    self.index.underline.container_summary(),
                    expr,
                )
            }
            QueryExprV4::Strikeout(want) => {
                let est = if *want {
                    self.index.strikeout.cardinality() as usize
                } else {
                    total.saturating_sub(self.index.strikeout.cardinality() as usize)
                };
                self.compile_bitmask_with_est(
                    BitmaskKind::Strikeout(*want),
                    est,
                    self.index.strikeout.container_summary(),
                    expr,
                )
            }
            QueryExprV4::FontName(font) => {
                let needle = font.trim().to_lowercase();
                let (est, container) = if let Some(bs) = self.index.by_font_name.get(&needle) {
                    (bs.cardinality() as usize, bs.container_summary())
                } else {
                    let sum: u64 = self
                        .index
                        .by_font_name
                        .iter()
                        .filter(|(k, _)| k.contains(&needle))
                        .map(|(_, bs)| bs.cardinality())
                        .sum();
                    ((sum as usize).min(total), "Roaring(Multi)".to_string())
                };
                self.compile_bitmask_with_est(BitmaskKind::FontName(needle), est, container, expr)
            }
            QueryExprV4::TextColor(c) => {
                let rgb = color_to_rgb_u32(*c);
                let (est, container) = self
                    .index
                    .by_text_color
                    .get(&rgb)
                    .map_or((0, "Roaring(Empty)".to_string()), |bs| {
                        (bs.cardinality() as usize, bs.container_summary())
                    });
                self.compile_bitmask_with_est(BitmaskKind::TextColor(*c), est, container, expr)
            }
            QueryExprV4::Alignment(a) => {
                let (est, container) = self
                    .index
                    .by_alignment
                    .get(alignment_key(*a))
                    .map_or((0, "Roaring(Empty)".to_string()), |bs| {
                        (bs.cardinality() as usize, bs.container_summary())
                    });
                self.compile_bitmask_with_est(BitmaskKind::Alignment(*a), est, container, expr)
            }
            QueryExprV4::StyleId(sid) => {
                let (est, container) = self
                    .index
                    .by_style_id
                    .get(sid)
                    .map_or((0, "Roaring(Empty)".to_string()), |bs| {
                        (bs.cardinality() as usize, bs.container_summary())
                    });
                self.compile_bitmask_with_est(BitmaskKind::StyleId(*sid), est, container, expr)
            }
            QueryExprV4::HasControl(kind) => {
                let (est, container) = self
                    .index
                    .by_control
                    .get(kind)
                    .map_or((0, "Roaring(Empty)".to_string()), |bs| {
                        (bs.cardinality() as usize, bs.container_summary())
                    });
                self.compile_bitmask_with_est(BitmaskKind::Control(*kind), est, container, expr)
            }
            QueryExprV4::StyleMatches(f) => {
                self.compile(&rewrite_query_v4(&expand_style_filter(f)))
            }
            QueryExprV4::FontSizeBetween { min_pt, max_pt } => {
                let lo = pt_to_q4(*min_pt);
                let hi = pt_to_q4(*max_pt);
                let idx_est = self
                    .index
                    .ranges
                    .font_size_q4_pt
                    .estimate_range_cardinality(lo..=hi) as usize;
                let hist_est = self
                    .index
                    .stats
                    .font_size_q4_hist
                    .estimate_rows_in_range(u64::from(lo), u64::from(hi))
                    as usize;
                let est = idx_est.min(total).max(hist_est.min(idx_est));
                PhysicalNode {
                    op: PhysicalOp::BTreeRangeScan {
                        kind: RangeKind::FontSize {
                            min_pt: *min_pt,
                            max_pt: *max_pt,
                        },
                    },
                    operator_name: "BTreeRangeScan(FontSize)".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.6 + (est as f64) * 0.05,
                    container_hint: "BTreeRange+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::PageRange {
                start_page,
                end_page,
            } => {
                let est = (self
                    .index
                    .ranges
                    .page_index
                    .estimate_range_cardinality(*start_page..=*end_page)
                    as usize)
                    .min(total);
                PhysicalNode {
                    op: PhysicalOp::BTreeRangeScan {
                        kind: RangeKind::Page {
                            start_page: *start_page,
                            end_page: *end_page,
                        },
                    },
                    operator_name: "BTreeRangeScan(Page)".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.5 + (est as f64) * 0.04,
                    container_hint: "BTreeRange+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::CharCountRange { min, max } => {
                let est = (self
                    .index
                    .ranges
                    .char_count
                    .estimate_range_cardinality(*min..=*max) as usize)
                    .min(total);
                PhysicalNode {
                    op: PhysicalOp::BTreeRangeScan {
                        kind: RangeKind::CharCount {
                            min: *min,
                            max: *max,
                        },
                    },
                    operator_name: "BTreeRangeScan(CharCount)".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.6 + (est as f64) * 0.05,
                    container_hint: "BTreeRange+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::TableRowsRange { min, max } => {
                let est = (self
                    .index
                    .ranges
                    .table_rows
                    .estimate_range_cardinality(*min..=*max) as usize)
                    .min(total);
                PhysicalNode {
                    op: PhysicalOp::BTreeRangeScan {
                        kind: RangeKind::TableRows {
                            min: *min,
                            max: *max,
                        },
                    },
                    operator_name: "BTreeRangeScan(TableRows)".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.5 + (est as f64) * 0.04,
                    container_hint: "BTreeRange+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::TableColsRange { min, max } => {
                let est = (self
                    .index
                    .ranges
                    .table_cols
                    .estimate_range_cardinality(*min..=*max) as usize)
                    .min(total);
                PhysicalNode {
                    op: PhysicalOp::BTreeRangeScan {
                        kind: RangeKind::TableCols {
                            min: *min,
                            max: *max,
                        },
                    },
                    operator_name: "BTreeRangeScan(TableCols)".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.5 + (est as f64) * 0.04,
                    container_hint: "BTreeRange+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::HeadingLevelRange { min, max } => {
                let est = (self
                    .index
                    .ranges
                    .heading_level
                    .estimate_range_cardinality(*min..=*max) as usize)
                    .min(total);
                PhysicalNode {
                    op: PhysicalOp::BTreeRangeScan {
                        kind: RangeKind::HeadingLevel {
                            min: *min,
                            max: *max,
                        },
                    },
                    operator_name: "BTreeRangeScan(Heading)".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 0.4 + (est as f64) * 0.04,
                    container_hint: "BTreeRange+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::WithinRect { page, x, y, w, h } => {
                let est = self
                    .index
                    .spatial
                    .as_ref()
                    .map_or(0, |s| s.query_entry_ids(*page, *x, *y, *w, *h).len());
                PhysicalNode {
                    op: PhysicalOp::SpatialRectScan {
                        page: *page,
                        x: *x,
                        y: *y,
                        w: *w,
                        h: *h,
                    },
                    operator_name: "SpatialGridScan".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: 1.2 + (est as f64) * 0.15,
                    container_hint: "SpatialGrid2D+Roaring".to_string(),
                    children: Vec::new(),
                    pushed_filter: None,
                }
            }
            QueryExprV4::And(parts) => self.compile_and(parts),
            QueryExprV4::Or(parts) => {
                let children: Vec<PhysicalNode> = parts.iter().map(|p| self.compile(p)).collect();
                let est_sum: usize = children.iter().map(|c| c.est_rows).sum();
                let est = est_sum.min(total);
                let cost: f64 =
                    children.iter().map(|c| c.est_cost).sum::<f64>() + 0.5 + (est as f64) * 0.03;
                PhysicalNode {
                    op: PhysicalOp::RoaringUnion,
                    operator_name: "RoaringUnion".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: cost,
                    container_hint: "Roaring(Union)".to_string(),
                    children,
                    pushed_filter: None,
                }
            }
            QueryExprV4::Not(inner) => {
                let child = self.compile(inner);
                let est = total.saturating_sub(child.est_rows);
                let cost = child.est_cost + 0.4 + (total as f64) * 0.02;
                PhysicalNode {
                    op: PhysicalOp::RoaringComplement,
                    operator_name: "RoaringComplement".to_string(),
                    predicate: expr.describe(),
                    est_rows: est,
                    selectivity: (est as f64 / n).min(1.0),
                    est_cost: cost,
                    container_hint: "Roaring(AndNot)".to_string(),
                    children: vec![child],
                    pushed_filter: None,
                }
            }
        }
    }

    fn compile_and(&self, parts: &[QueryExprV4]) -> PhysicalNode {
        let total = self.index.total_entries();
        let n = total.max(1) as f64;

        // Pair each compiled child with its optional exact columnar filter representation
        let mut items: Vec<(PhysicalNode, Option<ColumnarFilter>)> = parts
            .iter()
            .map(|p| (self.compile(p), expr_to_exact_columnar_filter(p)))
            .collect();

        // Selinger rank ordering: cost / (1 - selectivity), putting 0-row short-circuits first
        items.sort_by(|(a, _), (b, _)| {
            let rank = |node: &PhysicalNode| -> f64 {
                if node.est_rows == 0 {
                    0.0
                } else {
                    node.est_cost / (1.0 - node.selectivity).max(1e-6)
                }
            };
            rank(a)
                .total_cmp(&rank(b))
                .then_with(|| a.est_rows.cmp(&b.est_rows))
        });

        // Columnar filter pushdown: if a leading selective operator narrows rows <= PUSHDOWN_THRESHOLD,
        // fuse eligible trailing low-selectivity columnar predicates into a single ColumnarFilter!
        let mut index_children: Vec<PhysicalNode> = Vec::with_capacity(items.len());
        let mut fused_columnar = ColumnarFilter::default();
        let mut running_est: f64 = n;
        let mut has_leading_driver = false;

        for (node, col_filter_opt) in items {
            let can_pushdown = has_leading_driver
                && (running_est as usize) <= PUSHDOWN_THRESHOLD
                && col_filter_opt.is_some();

            if can_pushdown && let Some(cf) = col_filter_opt {
                if !fused_columnar.merge_and(&cf) {
                    return PhysicalNode {
                        op: PhysicalOp::EmptyResult,
                        operator_name: "EmptyResult(ColumnarContradiction)".to_string(),
                        predicate: "Empty".to_string(),
                        est_rows: 0,
                        selectivity: 0.0,
                        est_cost: 0.0,
                        container_hint: "Roaring(Empty)".to_string(),
                        children: Vec::new(),
                        pushed_filter: None,
                    };
                }
                running_est = (running_est * node.selectivity).ceil();
                continue;
            }

            if !has_leading_driver {
                running_est = node.est_rows as f64;
                has_leading_driver = true;
            } else {
                running_est = (running_est * node.selectivity)
                    .min(node.est_rows as f64)
                    .ceil();
            }
            index_children.push(node);
        }

        // If every predicate was pure columnar and none required an index driver, check if we can
        // keep a single vectorized ColumnarScan when all children are columnar
        let pushed_filter = if fused_columnar.is_empty() {
            None
        } else {
            Some(fused_columnar)
        };

        if index_children.len() == 1 && pushed_filter.is_none() {
            return index_children.remove(0);
        }

        let est_rows = if index_children.iter().any(|c| c.est_rows == 0) {
            0
        } else {
            (running_est as usize).min(total)
        };
        let child_cost: f64 = index_children.iter().map(|c| c.est_cost).sum();
        let push_cost = if pushed_filter.is_some() {
            0.2 + (est_rows as f64) * 0.02
        } else {
            0.0
        };
        let predicate = if index_children.len() == 1 {
            index_children[0].predicate.clone()
        } else {
            let names: Vec<&str> = index_children
                .iter()
                .map(|c| c.predicate.as_str())
                .collect();
            format!("AND({})", names.join(", "))
        };

        PhysicalNode {
            op: PhysicalOp::RoaringIntersect,
            operator_name: if pushed_filter.is_some() {
                "RoaringIntersect+ColumnarPushdown".to_string()
            } else {
                "RoaringIntersect".to_string()
            },
            predicate,
            est_rows,
            selectivity: (est_rows as f64 / n).min(1.0),
            est_cost: child_cost + push_cost + 0.4,
            container_hint: "Roaring(Intersect)".to_string(),
            children: index_children,
            pushed_filter,
        }
    }

    fn compile_bitmask(
        &self,
        kind: BitmaskKind,
        bs: &RoaringBitSet,
        expr: &QueryExprV4,
    ) -> PhysicalNode {
        self.compile_bitmask_with_est(
            kind,
            bs.cardinality() as usize,
            bs.container_summary(),
            expr,
        )
    }

    fn compile_bitmask_with_est(
        &self,
        kind: BitmaskKind,
        est: usize,
        container_hint: String,
        expr: &QueryExprV4,
    ) -> PhysicalNode {
        let n = self.index.total_entries().max(1) as f64;
        PhysicalNode {
            op: PhysicalOp::RoaringBitmaskScan { kind },
            operator_name: "RoaringBitmaskScan".to_string(),
            predicate: expr.describe(),
            est_rows: est,
            selectivity: (est as f64 / n).min(1.0),
            est_cost: if est == 0 {
                0.2
            } else {
                0.4 + (est as f64) * 0.03
            },
            container_hint,
            children: Vec::new(),
            pushed_filter: None,
        }
    }

    fn estimate_trigrams(&self, tgs: &[String], total: usize) -> (usize, f64, String) {
        if tgs.is_empty() {
            return (0, 0.2, "Roaring(Empty)".to_string());
        }
        let mut min_card = usize::MAX;
        let mut sum_card = 0usize;
        let mut hint = "Roaring(Array)".to_string();
        for tg in tgs {
            match self.index.trigrams.get(tg) {
                Some(bs) if !bs.is_empty() => {
                    let c = bs.cardinality() as usize;
                    if c < min_card {
                        min_card = c;
                        hint = bs.container_summary();
                    }
                    sum_card += c;
                }
                _ => return (0, 0.3, "Roaring(Empty)".to_string()),
            }
        }
        let est = min_card.min(total);
        let cost = 1.0 + (tgs.len() as f64) * 0.2 + (sum_card as f64) * 0.04 + (est as f64) * 0.15;
        (est, cost, hint)
    }

    // ------------------------------------------------------------------------
    // Execution + Nanosecond Per-Operator Instrumentation
    // ------------------------------------------------------------------------

    fn eval_with_metrics(&self, node: &PhysicalNode) -> (RoaringBitSet, ExplainOperatorMetrics) {
        let timer = QueryTimerNs::start();
        let total = self.index.total_entries();
        let mut child_metrics: Vec<ExplainOperatorMetrics> = Vec::new();
        let mut containers_touched = 0usize;
        let mut actual_rows_in = total;
        let mut container_kind = node.container_hint.clone();

        let mut result = match &node.op {
            PhysicalOp::AllEntries => {
                let bs = RoaringBitSet::all_ones(total as u32);
                containers_touched = bs.chunk_count();
                container_kind = bs.container_summary();
                bs
            }
            PhysicalOp::EmptyResult => {
                actual_rows_in = 0;
                container_kind = "Roaring(Empty)".to_string();
                RoaringBitSet::new()
            }
            PhysicalOp::RoaringTrigramScan { query, trigrams } => {
                let mut sets: Vec<&RoaringBitSet> = Vec::with_capacity(trigrams.len());
                let mut missing = false;
                for tg in trigrams {
                    match self.index.trigrams.get(tg) {
                        Some(bs) if !bs.is_empty() => {
                            containers_touched += bs.chunk_count();
                            sets.push(bs);
                        }
                        _ => {
                            missing = true;
                            break;
                        }
                    }
                }
                if missing || sets.is_empty() {
                    actual_rows_in = 0;
                    RoaringBitSet::new()
                } else {
                    let candidates = RoaringBitSet::intersect_many(&sets);
                    actual_rows_in = candidates.cardinality() as usize;
                    container_kind = candidates.container_summary();
                    let mut verified = RoaringBitSet::new();
                    for id in candidates.iter() {
                        if self
                            .index
                            .columns
                            .text_lower(id as usize)
                            .contains(query.as_str())
                        {
                            verified.insert(id);
                        }
                    }
                    verified
                }
            }
            PhysicalOp::LinearTextScan { query } => {
                let mut out = RoaringBitSet::new();
                for id in 0..total {
                    if self.index.columns.text_lower(id).contains(query.as_str()) {
                        out.insert(id as u32);
                    }
                }
                containers_touched = out.chunk_count();
                out
            }
            PhysicalOp::RoaringTokenLookup { token } => match self.index.trie.exact_term(token) {
                Some(bs) => {
                    containers_touched = bs.chunk_count();
                    actual_rows_in = bs.cardinality() as usize;
                    container_kind = bs.container_summary();
                    bs.clone()
                }
                None => {
                    actual_rows_in = 0;
                    container_kind = "Roaring(Empty)".to_string();
                    RoaringBitSet::new()
                }
            },
            PhysicalOp::RadixTriePrefixScan { prefix } => {
                let bs = self.index.trie.prefix_search(prefix);
                containers_touched = bs.chunk_count();
                actual_rows_in = bs.cardinality() as usize;
                container_kind = format!("RadixTrie->{}", bs.container_summary());
                bs
            }
            PhysicalOp::RadixTrieChoseongScan { choseong } => {
                let bs = self.index.trie.choseong_search(choseong);
                containers_touched = bs.chunk_count();
                actual_rows_in = bs.cardinality() as usize;
                container_kind = format!("ChoseongTrie->{}", bs.container_summary());
                bs
            }
            PhysicalOp::RegexAnchorScan {
                pattern, trigrams, ..
            } => {
                let Ok(re) = BoundedRegex::compile(pattern) else {
                    return self.wrap_metrics(
                        node,
                        RoaringBitSet::new(),
                        0,
                        0,
                        "Roaring(Empty)".to_string(),
                        Vec::new(),
                        timer.elapsed_ns(),
                    );
                };
                let mut sets: Vec<&RoaringBitSet> = Vec::with_capacity(trigrams.len());
                let mut missing = false;
                for tg in trigrams {
                    match self.index.trigrams.get(tg) {
                        Some(bs) if !bs.is_empty() => {
                            containers_touched += bs.chunk_count();
                            sets.push(bs);
                        }
                        _ => {
                            missing = true;
                            break;
                        }
                    }
                }
                if missing || sets.is_empty() {
                    actual_rows_in = 0;
                    RoaringBitSet::new()
                } else {
                    let candidates = RoaringBitSet::intersect_many(&sets);
                    actual_rows_in = candidates.cardinality() as usize;
                    let mut verified = RoaringBitSet::new();
                    for id in candidates.iter() {
                        if re.is_match(self.index.columns.text(id as usize)) {
                            verified.insert(id);
                        }
                    }
                    verified
                }
            }
            PhysicalOp::LinearRegexScan { pattern } => {
                let Ok(re) = BoundedRegex::compile(pattern) else {
                    return self.wrap_metrics(
                        node,
                        RoaringBitSet::new(),
                        0,
                        0,
                        "Roaring(Empty)".to_string(),
                        Vec::new(),
                        timer.elapsed_ns(),
                    );
                };
                let mut out = RoaringBitSet::new();
                for id in 0..total {
                    if re.is_match(self.index.columns.text(id)) {
                        out.insert(id as u32);
                    }
                }
                containers_touched = out.chunk_count();
                out
            }
            PhysicalOp::PhrasePositionalScan { terms, slop } => {
                let (bs, touched, rows_in) = self.eval_phrase_v4(terms, *slop);
                containers_touched = touched;
                actual_rows_in = rows_in;
                bs
            }
            PhysicalOp::FieldHashLookup { name, value } => match value {
                Some(val) => {
                    let mut out = RoaringBitSet::new();
                    if let Some(entries) = self.index.fields.get(name) {
                        actual_rows_in = entries.len();
                        for e in entries {
                            if e.value == *val {
                                out.insert(e.entry_id);
                            }
                        }
                    } else {
                        actual_rows_in = 0;
                    }
                    containers_touched = out.chunk_count();
                    out
                }
                None => match self.index.field_names.get(name) {
                    Some(bs) => {
                        containers_touched = bs.chunk_count();
                        actual_rows_in = bs.cardinality() as usize;
                        container_kind = bs.container_summary();
                        bs.clone()
                    }
                    None => {
                        actual_rows_in = 0;
                        RoaringBitSet::new()
                    }
                },
            },
            PhysicalOp::SectionRunScan { section } => {
                let Some(&(start, end)) = self.index.section_ranges.get(*section) else {
                    return self.wrap_metrics(
                        node,
                        RoaringBitSet::new(),
                        0,
                        0,
                        "Roaring(Empty)".to_string(),
                        Vec::new(),
                        timer.elapsed_ns(),
                    );
                };
                let bs = if start < end {
                    RoaringBitSet::from_range(start..=(end - 1))
                } else {
                    RoaringBitSet::new()
                };
                containers_touched = bs.chunk_count();
                actual_rows_in = bs.cardinality() as usize;
                container_kind = bs.container_summary();
                bs
            }
            PhysicalOp::RoaringBitmaskScan { kind } => {
                let bs = self.eval_bitmask(kind, total);
                containers_touched = bs.chunk_count();
                actual_rows_in = bs.cardinality() as usize;
                container_kind = bs.container_summary();
                bs
            }
            PhysicalOp::BTreeRangeScan { kind } => {
                let (bs, touched) = self.eval_range(kind);
                containers_touched = touched;
                actual_rows_in = bs.cardinality() as usize;
                container_kind = format!("BTreeRange->{}", bs.container_summary());
                bs
            }
            PhysicalOp::SpatialRectScan { page, x, y, w, h } => {
                let mut out = RoaringBitSet::new();
                if let Some(ref sp) = self.index.spatial {
                    for id in sp.query_entry_ids(*page, *x, *y, *w, *h) {
                        out.insert(id);
                    }
                }
                containers_touched = out.chunk_count();
                actual_rows_in = out.cardinality() as usize;
                out
            }
            PhysicalOp::RoaringIntersect => {
                let mut acc: Option<RoaringBitSet> = None;
                let mut rows_in = 0usize;
                for ch in &node.children {
                    if let Some(ref cur) = acc
                        && cur.is_empty()
                    {
                        // Short-circuit remaining children once empty!
                        let mut skipped = Self::physical_to_static_explain(ch);
                        skipped.operator = format!("{} (Skipped)", skipped.operator);
                        child_metrics.push(skipped);
                        continue;
                    }
                    let (rhs, m) = self.eval_with_metrics(ch);
                    containers_touched += m.containers_touched;
                    child_metrics.push(m);
                    match &mut acc {
                        None => {
                            rows_in = rhs.cardinality() as usize;
                            acc = Some(rhs);
                        }
                        Some(cur) => {
                            cur.and_assign(&rhs);
                        }
                    }
                }
                actual_rows_in = rows_in;
                let out = acc.unwrap_or_else(|| RoaringBitSet::all_ones(total as u32));
                container_kind = out.container_summary();
                out
            }
            PhysicalOp::RoaringUnion => {
                let mut acc = RoaringBitSet::new();
                let mut rows_in = 0usize;
                for ch in &node.children {
                    let (rhs, m) = self.eval_with_metrics(ch);
                    rows_in += rhs.cardinality() as usize;
                    containers_touched += m.containers_touched;
                    child_metrics.push(m);
                    acc.or_assign(&rhs);
                }
                actual_rows_in = rows_in;
                container_kind = acc.container_summary();
                acc
            }
            PhysicalOp::RoaringComplement => {
                let (excluded, m) = if let Some(ch) = node.children.first() {
                    self.eval_with_metrics(ch)
                } else {
                    (
                        RoaringBitSet::new(),
                        ExplainOperatorMetrics {
                            operator: "Empty".to_string(),
                            predicate: "Empty".to_string(),
                            est_rows: 0,
                            actual_rows: 0,
                            actual_rows_in: 0,
                            elapsed_ns: 0,
                            est_cost: 0.0,
                            selectivity: 0.0,
                            estimation_error_ratio: 1.0,
                            container_kind: "Roaring(Empty)".to_string(),
                            containers_touched: 0,
                            cache_hit: false,
                            children: Vec::new(),
                        },
                    )
                };
                actual_rows_in = excluded.cardinality() as usize;
                containers_touched += m.containers_touched;
                child_metrics.push(m);
                let all = RoaringBitSet::all_ones(total as u32);
                let res = all.and_not(&excluded);
                container_kind = res.container_summary();
                res
            }
        };

        // Execute fused columnar pushdown filter if attached to this node
        if let Some(ref pf) = node.pushed_filter {
            let push_timer = QueryTimerNs::start();
            let before_rows = result.cardinality() as usize;
            result = self.index.columns.filter_candidates(&result, pf);
            let after_rows = result.cardinality() as usize;
            let push_ns = push_timer.elapsed_ns();
            child_metrics.push(ExplainOperatorMetrics {
                operator: "ColumnarPushdownFilter".to_string(),
                predicate: pf.summary(),
                est_rows: node.est_rows,
                actual_rows: after_rows,
                actual_rows_in: before_rows,
                elapsed_ns: push_ns,
                est_cost: 0.25,
                selectivity: if before_rows == 0 {
                    0.0
                } else {
                    after_rows as f64 / before_rows as f64
                },
                estimation_error_ratio: (node.est_rows.max(1) as f64) / (after_rows.max(1) as f64),
                container_kind: "ColumnarSoA(Batch64)".to_string(),
                containers_touched: result.chunk_count(),
                cache_hit: false,
                children: Vec::new(),
            });
        }

        let elapsed_ns = timer.elapsed_ns();
        self.wrap_metrics(
            node,
            result,
            actual_rows_in,
            containers_touched,
            container_kind,
            child_metrics,
            elapsed_ns,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn wrap_metrics(
        &self,
        node: &PhysicalNode,
        result: RoaringBitSet,
        actual_rows_in: usize,
        containers_touched: usize,
        container_kind: String,
        children: Vec<ExplainOperatorMetrics>,
        elapsed_ns: u64,
    ) -> (RoaringBitSet, ExplainOperatorMetrics) {
        let actual_rows = result.cardinality() as usize;
        let estimation_error_ratio = (node.est_rows.max(1) as f64) / (actual_rows.max(1) as f64);
        let metrics = ExplainOperatorMetrics {
            operator: node.operator_name.clone(),
            predicate: node.predicate.clone(),
            est_rows: node.est_rows,
            actual_rows,
            actual_rows_in,
            elapsed_ns,
            est_cost: node.est_cost,
            selectivity: node.selectivity,
            estimation_error_ratio,
            container_kind,
            containers_touched,
            cache_hit: false,
            children,
        };
        (result, metrics)
    }

    fn eval_bitmask(&self, kind: &BitmaskKind, total: usize) -> RoaringBitSet {
        let complement = |bs: &RoaringBitSet| RoaringBitSet::all_ones(total as u32).and_not(bs);
        match kind {
            BitmaskKind::InTable => self.index.in_table.clone(),
            BitmaskKind::HasTable => self.index.has_table.clone(),
            BitmaskKind::HasEquation => self.index.has_equation.clone(),
            BitmaskKind::HasPicture => self.index.has_picture.clone(),
            BitmaskKind::HasFootnote => self.index.has_footnote.clone(),
            BitmaskKind::Bold(true) => self.index.bold.clone(),
            BitmaskKind::Bold(false) => complement(&self.index.bold),
            BitmaskKind::Italic(true) => self.index.italic.clone(),
            BitmaskKind::Italic(false) => complement(&self.index.italic),
            BitmaskKind::Underline(true) => self.index.underline.clone(),
            BitmaskKind::Underline(false) => complement(&self.index.underline),
            BitmaskKind::Strikeout(true) => self.index.strikeout.clone(),
            BitmaskKind::Strikeout(false) => complement(&self.index.strikeout),
            BitmaskKind::FontName(needle) => {
                if let Some(bs) = self.index.by_font_name.get(needle) {
                    bs.clone()
                } else {
                    let refs: Vec<&RoaringBitSet> = self
                        .index
                        .by_font_name
                        .iter()
                        .filter(|(k, _)| k.contains(needle.as_str()))
                        .map(|(_, bs)| bs)
                        .collect();
                    RoaringBitSet::union_many(&refs)
                }
            }
            BitmaskKind::TextColor(c) => self
                .index
                .by_text_color
                .get(&color_to_rgb_u32(*c))
                .cloned()
                .unwrap_or_default(),
            BitmaskKind::Alignment(a) => self
                .index
                .by_alignment
                .get(alignment_key(*a))
                .cloned()
                .unwrap_or_default(),
            BitmaskKind::StyleId(sid) => {
                self.index.by_style_id.get(sid).cloned().unwrap_or_default()
            }
            BitmaskKind::Control(k) => self.index.by_control.get(k).cloned().unwrap_or_default(),
        }
    }

    fn eval_range(&self, kind: &RangeKind) -> (RoaringBitSet, usize) {
        match kind {
            RangeKind::FontSize { min_pt, max_pt } => {
                let lo = pt_to_q4(*min_pt);
                let hi = pt_to_q4(*max_pt);
                self.index
                    .ranges
                    .font_size_q4_pt
                    .range_with_metrics(lo..=hi)
            }
            RangeKind::Page {
                start_page,
                end_page,
            } => self
                .index
                .ranges
                .page_index
                .range_with_metrics(*start_page..=*end_page),
            RangeKind::CharCount { min, max } => {
                self.index.ranges.char_count.range_with_metrics(*min..=*max)
            }
            RangeKind::TableRows { min, max } => {
                self.index.ranges.table_rows.range_with_metrics(*min..=*max)
            }
            RangeKind::TableCols { min, max } => {
                self.index.ranges.table_cols.range_with_metrics(*min..=*max)
            }
            RangeKind::HeadingLevel { min, max } => self
                .index
                .ranges
                .heading_level
                .range_with_metrics(*min..=*max),
        }
    }

    fn eval_phrase_v4(&self, terms: &[String], slop: usize) -> (RoaringBitSet, usize, usize) {
        if terms.is_empty() {
            return (RoaringBitSet::new(), 0, 0);
        }
        let mut sets: Vec<&RoaringBitSet> = Vec::with_capacity(terms.len());
        let mut touched = 0usize;
        for t in terms {
            match self.index.trie.exact_term(t) {
                Some(bs) if !bs.is_empty() => {
                    touched += bs.chunk_count();
                    sets.push(bs);
                }
                _ => return (RoaringBitSet::new(), touched, 0),
            }
        }
        let candidates = RoaringBitSet::intersect_many(&sets);
        let rows_in = candidates.cardinality() as usize;
        if terms.len() == 1 {
            return (candidates, touched, rows_in);
        }

        let mut matched = RoaringBitSet::new();
        for eid in candidates.iter() {
            if self.entry_matches_phrase(eid, terms, slop) {
                matched.insert(eid);
            }
        }
        (matched, touched, rows_in)
    }

    fn entry_matches_phrase(&self, entry_id: u32, terms: &[String], slop: usize) -> bool {
        let mut pos_lists: Vec<&[u32]> = Vec::with_capacity(terms.len());
        for t in terms {
            let Some(entries) = self.index.token_positions.get(t) else {
                return false;
            };
            let Ok(idx) = entries.binary_search_by_key(&entry_id, |(id, _)| *id) else {
                return false;
            };
            if entries[idx].1.is_empty() {
                return false;
            }
            pos_lists.push(&entries[idx].1);
        }
        if slop == 0 {
            for &start_pos in pos_lists[0] {
                let mut ok = true;
                for (offset, plist) in pos_lists.iter().enumerate().skip(1) {
                    let target = start_pos.saturating_add(offset as u32);
                    if plist.binary_search(&target).is_err() {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return true;
                }
            }
            false
        } else {
            // Unordered proximity window <= (terms.len() - 1 + slop)
            let max_span = (terms.len().saturating_sub(1)).saturating_add(slop);
            min_span_across_lists(&pos_lists).is_some_and(|span| span <= max_span)
        }
    }

    // ------------------------------------------------------------------------
    // Okapi BM25 Relevance Scoring
    // ------------------------------------------------------------------------

    fn score_bm25(&self, entry_id: u32, terms: &ScoringTermsV4, matched_count: usize) -> f64 {
        if terms.is_empty() {
            return 1.0;
        }
        const K1: f64 = 1.2;
        const B: f64 = 0.75;

        let idx = entry_id as usize;
        let text_lower = self.index.columns.text_lower(idx);
        let text = self.index.columns.text(idx);

        let n_docs = self.index.total_entries().max(1) as f64;
        let doc_len = self
            .index
            .entry_doc_lens
            .get(idx)
            .copied()
            .unwrap_or(1)
            .max(1) as f64;
        let avg_dl = self.index.avg_doc_len.max(1.0);
        let len_norm = K1 * (1.0 - B + B * (doc_len / avg_dl));

        let bm25_term = |tf: f64, df: f64| -> f64 {
            let idf = (1.0 + (n_docs - df + 0.5) / (df + 0.5)).ln();
            idf * (tf * (K1 + 1.0)) / (tf + len_norm)
        };

        let mut score = 0.0_f64;

        for tok in &terms.exact_tokens {
            let tf = tokenize_lower(text_lower).filter(|w| *w == tok).count() as f64;
            if tf > 0.0 {
                let df = self
                    .index
                    .trie
                    .exact_term(tok)
                    .map_or(1, |bs| bs.cardinality().max(1)) as f64;
                score += bm25_term(tf, df);
            }
        }

        for (needle, sub_tokens) in &terms.substrings {
            let sub_tf = text_lower.matches(needle.as_str()).count() as f64;
            if sub_tokens.is_empty() {
                if sub_tf > 0.0 {
                    score += bm25_term(sub_tf, matched_count as f64);
                }
            } else {
                let mut matched_tok = false;
                for st in sub_tokens {
                    let tok_tf = tokenize_lower(text_lower).filter(|w| *w == st).count() as f64;
                    if tok_tf > 0.0 {
                        matched_tok = true;
                        let df = self
                            .index
                            .trie
                            .exact_term(st)
                            .map_or(1, |bs| bs.cardinality().max(1))
                            as f64;
                        score += bm25_term(tok_tf, df);
                    }
                }
                if !matched_tok && sub_tf > 0.0 {
                    score += bm25_term(sub_tf, matched_count as f64);
                }
            }
        }

        for prefix in &terms.prefixes {
            let tf = tokenize_lower(text_lower)
                .filter(|w| w.starts_with(prefix.as_str()))
                .count() as f64;
            score += bm25_term(tf.max(1.0), matched_count as f64);
        }

        for (phrase_terms, _slop) in &terms.phrases {
            let entry_toks: Vec<&str> = tokenize_lower(text_lower).collect();
            for tok in phrase_terms {
                let tf = entry_toks.iter().filter(|w| **w == tok).count() as f64;
                if tf > 0.0 {
                    let df =
                        self.index
                            .trie
                            .exact_term(tok)
                            .map_or(1, |bs| bs.cardinality().max(1)) as f64;
                    score += bm25_term(tf, df);
                }
            }
            if entry_toks.len() >= phrase_terms.len() {
                let phrase_tf = entry_toks
                    .windows(phrase_terms.len())
                    .filter(|w| w.iter().zip(phrase_terms.iter()).all(|(a, b)| *a == b))
                    .count() as f64;
                if phrase_tf > 0.0 {
                    score += 1.5 * bm25_term(phrase_tf, matched_count as f64);
                }
            }
        }

        for re in &terms.regexes {
            if re.is_match(text) {
                score += bm25_term(1.0, matched_count as f64);
            }
        }

        score
    }
}

#[derive(Default)]
struct ScoringTermsV4 {
    exact_tokens: Vec<String>,
    substrings: Vec<(String, Vec<String>)>,
    prefixes: Vec<String>,
    phrases: Vec<(Vec<String>, usize)>,
    regexes: Vec<BoundedRegex>,
}

impl ScoringTermsV4 {
    fn is_empty(&self) -> bool {
        self.exact_tokens.is_empty()
            && self.substrings.is_empty()
            && self.prefixes.is_empty()
            && self.phrases.is_empty()
            && self.regexes.is_empty()
    }
}

fn extract_scoring_terms_v4(expr: &QueryExprV4, out: &mut ScoringTermsV4) {
    match expr {
        QueryExprV4::TextContains(q) => {
            let lower = q.to_lowercase();
            if !lower.is_empty() {
                let toks: Vec<String> = tokenize_lower(&lower).map(ToString::to_string).collect();
                out.substrings.push((lower, toks));
            }
        }
        QueryExprV4::ExactToken(t) => {
            let norm = t.trim().to_lowercase();
            if !norm.is_empty() {
                out.exact_tokens.push(norm);
            }
        }
        QueryExprV4::Prefix(p) | QueryExprV4::ChoseongPrefix(p) => {
            let norm = p.trim().to_lowercase();
            if !norm.is_empty() {
                out.prefixes.push(norm);
            }
        }
        QueryExprV4::PhraseMatch { terms, slop } => {
            if !terms.is_empty() {
                out.phrases.push((terms.clone(), *slop));
            }
        }
        QueryExprV4::RegexMatch(pat) => {
            if let Ok(re) = BoundedRegex::compile(pat) {
                out.regexes.push(re);
            }
        }
        QueryExprV4::And(parts) | QueryExprV4::Or(parts) => {
            for p in parts {
                extract_scoring_terms_v4(p, out);
            }
        }
        _ => {}
    }
}

fn extract_primary_needle_v4(expr: &QueryExprV4) -> Option<String> {
    match expr {
        QueryExprV4::TextContains(s) if !s.is_empty() => Some(s.to_lowercase()),
        QueryExprV4::ExactToken(s) if !s.trim().is_empty() => Some(s.trim().to_lowercase()),
        QueryExprV4::Prefix(s) if !s.trim().is_empty() => Some(s.trim().to_lowercase()),
        QueryExprV4::PhraseMatch { terms, .. } => terms.first().map(|t| t.to_lowercase()),
        QueryExprV4::FieldEquals { value: Some(v), .. } if !v.is_empty() => Some(v.to_lowercase()),
        QueryExprV4::And(parts) | QueryExprV4::Or(parts) => {
            parts.iter().find_map(extract_primary_needle_v4)
        }
        _ => None,
    }
}

fn min_span_across_lists(lists: &[&[u32]]) -> Option<usize> {
    if lists.is_empty() || lists.iter().any(|l| l.is_empty()) {
        return None;
    }
    let mut ptrs = vec![0usize; lists.len()];
    let mut best = usize::MAX;
    loop {
        let mut min_val = u32::MAX;
        let mut max_val = 0u32;
        let mut min_idx = 0usize;
        for (i, list) in lists.iter().enumerate() {
            let v = list[ptrs[i]];
            if v < min_val {
                min_val = v;
                min_idx = i;
            }
            if v > max_val {
                max_val = v;
            }
        }
        best = best.min((max_val - min_val) as usize);
        if best == 0 {
            return Some(0);
        }
        ptrs[min_idx] += 1;
        if ptrs[min_idx] >= lists[min_idx].len() {
            break;
        }
    }
    Some(best)
}

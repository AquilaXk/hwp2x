//! Bit-Fast Roaring Faceted Filtering & O(popcount) Aggregation, plus
//! Best-Scoring 2-Sentence Context-Window Snippet Highlighter (`<mark>` + offset spans).

use crate::document_core::query_opt::corpus::sharded_index::StoredDocText;
use crate::document_core::query_opt::corpus::{
    CorpusDocFormat, CorpusDocMeta, CorpusField, doc_flags,
};
use crate::document_core::query_opt::ext::fuzzy_bk::myers_edit_distance_jamo;
use crate::document_core::query_opt::ext::korean_analyzer::KoreanAnalyzer;
use crate::document_core::query_opt::roaring::RoaringBitSet;
use crate::document_core::query_opt::trie::{
    extract_hangul_choseong, is_choseong_char, is_choseong_only,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Page-count bucket definitions: `(label, min_inclusive, max_inclusive)`.
pub const PAGE_BUCKETS: [(&str, u32, u32); 6] = [
    ("1", 0, 1),
    ("2-5", 2, 5),
    ("6-20", 6, 20),
    ("21-50", 21, 50),
    ("51-100", 51, 100),
    ("101+", 101, u32::MAX),
];

#[inline]
fn page_bucket_index(pages: u32) -> usize {
    match pages {
        0..=1 => 0,
        2..=5 => 1,
        6..=20 => 2,
        21..=50 => 3,
        51..=100 => 4,
        _ => 5,
    }
}

// ============================================================================
// 1. Facet Filter, Aggregations & Group-By Dimension Types
// ============================================================================

/// Multi-dimensional facet filter evaluated directly on [`RoaringBitSet`] bitmaps.
///
/// Semantics:
/// - Multiple values within `formats` or `authors` are combined with **OR**.
/// - Different dimensions are combined with **AND**.
/// - Empty vectors / `None` fields impose no restriction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacetFilter {
    pub formats: Vec<CorpusDocFormat>,
    pub authors: Vec<String>,
    /// Inclusive `YYYYMMDD..=YYYYMMDD` date filter.
    pub date_range: Option<(u32, u32)>,
    /// Inclusive `min_pages..=max_pages` page-count filter.
    pub page_range: Option<(u32, u32)>,
    pub has_table: Option<bool>,
    pub has_equation: Option<bool>,
    pub has_image: Option<bool>,
    pub has_macro: Option<bool>,
    pub has_threat: Option<bool>,
    /// Combined security filter matching `has_macro OR has_threat`.
    pub has_macro_or_threat: Option<bool>,
    pub has_footnote: Option<bool>,
    pub has_chart: Option<bool>,
    /// Bitmask of [`doc_flags`] that MUST be set.
    pub required_flags_mask: u32,
    /// Bitmask of [`doc_flags`] that MUST NOT be set.
    pub excluded_flags_mask: u32,
}

impl FacetFilter {
    pub fn is_empty(&self) -> bool {
        self.formats.is_empty()
            && self.authors.is_empty()
            && self.date_range.is_none()
            && self.page_range.is_none()
            && self.has_table.is_none()
            && self.has_equation.is_none()
            && self.has_image.is_none()
            && self.has_macro.is_none()
            && self.has_threat.is_none()
            && self.has_macro_or_threat.is_none()
            && self.has_footnote.is_none()
            && self.has_chart.is_none()
            && self.required_flags_mask == 0
            && self.excluded_flags_mask == 0
    }

    pub fn with_format(mut self, fmt: CorpusDocFormat) -> Self {
        if !self.formats.contains(&fmt) {
            self.formats.push(fmt);
        }
        self
    }

    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.authors.push(author.into());
        self
    }

    pub fn with_date_range(mut self, start_yyyymmdd: u32, end_yyyymmdd: u32) -> Self {
        self.date_range = Some((start_yyyymmdd, end_yyyymmdd));
        self
    }

    pub fn with_page_range(mut self, min_pages: u32, max_pages: u32) -> Self {
        self.page_range = Some((min_pages, max_pages));
        self
    }

    pub fn with_has_table(mut self, v: bool) -> Self {
        self.has_table = Some(v);
        self
    }

    pub fn with_has_equation(mut self, v: bool) -> Self {
        self.has_equation = Some(v);
        self
    }

    pub fn with_has_image(mut self, v: bool) -> Self {
        self.has_image = Some(v);
        self
    }

    pub fn with_has_macro_or_threat(mut self, v: bool) -> Self {
        self.has_macro_or_threat = Some(v);
        self
    }

    /// Counts active filter dimensions (useful for `EXPLAIN` plan telemetry).
    pub fn active_predicate_count(&self) -> usize {
        let mut n = 0usize;
        if !self.formats.is_empty() {
            n += 1;
        }
        if !self.authors.is_empty() {
            n += 1;
        }
        if self.date_range.is_some() {
            n += 1;
        }
        if self.page_range.is_some() {
            n += 1;
        }
        for flag in [
            self.has_table,
            self.has_equation,
            self.has_image,
            self.has_macro,
            self.has_threat,
            self.has_macro_or_threat,
            self.has_footnote,
            self.has_chart,
        ] {
            if flag.is_some() {
                n += 1;
            }
        }
        if self.required_flags_mask != 0 {
            n += 1;
        }
        if self.excluded_flags_mask != 0 {
            n += 1;
        }
        n
    }
}

/// Single `(key, count)` bucket inside a facet aggregation or `GROUP BY` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacetBucket {
    pub key: String,
    pub count: u64,
}

/// Exact facet counts across all corpus dimensions computed in O(popcount).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacetAggregations {
    pub total_matched: u64,
    pub by_format: Vec<FacetBucket>,
    pub by_author: Vec<FacetBucket>,
    pub by_year: Vec<FacetBucket>,
    pub by_page_bucket: Vec<FacetBucket>,
    pub has_table_count: u64,
    pub has_equation_count: u64,
    pub has_image_count: u64,
    pub has_macro_count: u64,
    pub has_threat_count: u64,
    pub has_macro_or_threat_count: u64,
    pub has_footnote_count: u64,
    pub has_chart_count: u64,
}

/// Dimension supported by federated HQL `GROUP BY <dimension>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GroupByDimension {
    Format,
    Author,
    Year,
    PageBucket,
    HasTable,
    HasEquation,
    HasImage,
    HasMacro,
    HasThreat,
    HasMacroOrThreat,
}

impl GroupByDimension {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "format" | "fmt" => Some(Self::Format),
            "author" => Some(Self::Author),
            "year" | "date_year" => Some(Self::Year),
            "page_bucket" | "pages" | "page_range" => Some(Self::PageBucket),
            "has_table" => Some(Self::HasTable),
            "has_equation" | "has_eq" => Some(Self::HasEquation),
            "has_image" | "has_picture" => Some(Self::HasImage),
            "has_macro" => Some(Self::HasMacro),
            "has_threat" => Some(Self::HasThreat),
            "has_macro_or_threat" | "has_security_risk" | "threat" => Some(Self::HasMacroOrThreat),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Author => "author",
            Self::Year => "year",
            Self::PageBucket => "page_bucket",
            Self::HasTable => "has_table",
            Self::HasEquation => "has_equation",
            Self::HasImage => "has_image",
            Self::HasMacro => "has_macro",
            Self::HasThreat => "has_threat",
            Self::HasMacroOrThreat => "has_macro_or_threat",
        }
    }
}

// ============================================================================
// 2. Roaring Facet Index
// ============================================================================

/// Bitmap-backed multi-dimensional facet index supporting sub-millisecond
/// Roaring set intersections and O(popcount) exact facet counts.
#[derive(Debug, Clone, Default)]
pub struct FacetIndex {
    all_live: RoaringBitSet,
    by_format: HashMap<CorpusDocFormat, RoaringBitSet>,
    by_author: HashMap<String, RoaringBitSet>,
    author_display: HashMap<String, String>,
    by_year: BTreeMap<u16, RoaringBitSet>,
    by_year_month: BTreeMap<u32, RoaringBitSet>,
    doc_dates: HashMap<u32, u32>,
    page_buckets: [RoaringBitSet; 6],
    doc_pages: HashMap<u32, u32>,
    has_table: RoaringBitSet,
    has_equation: RoaringBitSet,
    has_image: RoaringBitSet,
    has_macro: RoaringBitSet,
    has_threat: RoaringBitSet,
    has_macro_or_threat: RoaringBitSet,
    has_footnote: RoaringBitSet,
    has_chart: RoaringBitSet,
    is_encrypted: RoaringBitSet,
    is_distribution: RoaringBitSet,
    has_track_changes: RoaringBitSet,
}

impl FacetIndex {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn all_live(&self) -> &RoaringBitSet {
        &self.all_live
    }

    /// Inserts a document's metadata into every Roaring facet dimension.
    pub fn insert(&mut self, meta: &CorpusDocMeta) {
        let id = meta.doc_id.0;
        self.all_live.insert(id);
        self.by_format.entry(meta.format).or_default().insert(id);

        let author_key = normalize_author_key(&meta.author);
        if !author_key.is_empty() {
            self.author_display
                .entry(author_key.clone())
                .or_insert_with(|| meta.author.trim().to_string());
            self.by_author.entry(author_key).or_default().insert(id);
        }

        self.doc_dates.insert(id, meta.date_yyyymmdd);
        if meta.date_yyyymmdd > 0 {
            self.by_year.entry(meta.year()).or_default().insert(id);
            self.by_year_month
                .entry(meta.year_month())
                .or_default()
                .insert(id);
        }

        self.doc_pages.insert(id, meta.page_count);
        self.page_buckets[page_bucket_index(meta.page_count)].insert(id);

        if meta.has_table() {
            self.has_table.insert(id);
        }
        if meta.has_equation() {
            self.has_equation.insert(id);
        }
        if meta.has_image() {
            self.has_image.insert(id);
        }
        if meta.has_macro() {
            self.has_macro.insert(id);
        }
        if meta.has_threat() {
            self.has_threat.insert(id);
        }
        if meta.has_macro_or_threat() {
            self.has_macro_or_threat.insert(id);
        }
        if meta.has_flag(doc_flags::HAS_FOOTNOTE) {
            self.has_footnote.insert(id);
        }
        if meta.has_flag(doc_flags::HAS_CHART) {
            self.has_chart.insert(id);
        }
        if meta.has_flag(doc_flags::IS_ENCRYPTED) {
            self.is_encrypted.insert(id);
        }
        if meta.has_flag(doc_flags::IS_DISTRIBUTION) {
            self.is_distribution.insert(id);
        }
        if meta.has_flag(doc_flags::HAS_TRACK_CHANGES) {
            self.has_track_changes.insert(id);
        }
    }

    /// Removes a document from every Roaring facet dimension (on delete/update).
    pub fn remove(&mut self, meta: &CorpusDocMeta) {
        let id = meta.doc_id.0;
        self.all_live.remove(id);
        if let Some(bs) = self.by_format.get_mut(&meta.format) {
            bs.remove(id);
            if bs.is_empty() {
                self.by_format.remove(&meta.format);
            }
        }

        let author_key = normalize_author_key(&meta.author);
        if !author_key.is_empty()
            && let Some(bs) = self.by_author.get_mut(&author_key)
        {
            bs.remove(id);
            if bs.is_empty() {
                self.by_author.remove(&author_key);
                self.author_display.remove(&author_key);
            }
        }

        self.doc_dates.remove(&id);
        if meta.date_yyyymmdd > 0 {
            let y = meta.year();
            if let Some(bs) = self.by_year.get_mut(&y) {
                bs.remove(id);
                if bs.is_empty() {
                    self.by_year.remove(&y);
                }
            }
            let ym = meta.year_month();
            if let Some(bs) = self.by_year_month.get_mut(&ym) {
                bs.remove(id);
                if bs.is_empty() {
                    self.by_year_month.remove(&ym);
                }
            }
        }

        self.doc_pages.remove(&id);
        self.page_buckets[page_bucket_index(meta.page_count)].remove(id);

        self.has_table.remove(id);
        self.has_equation.remove(id);
        self.has_image.remove(id);
        self.has_macro.remove(id);
        self.has_threat.remove(id);
        self.has_macro_or_threat.remove(id);
        self.has_footnote.remove(id);
        self.has_chart.remove(id);
        self.is_encrypted.remove(id);
        self.is_distribution.remove(id);
        self.has_track_changes.remove(id);
    }

    /// Run-optimizes all internal Roaring bitmaps for minimum memory footprint.
    pub fn optimize(&mut self) {
        self.all_live.optimize();
        for bs in self.by_format.values_mut() {
            bs.optimize();
        }
        for bs in self.by_author.values_mut() {
            bs.optimize();
        }
        for bs in self.by_year.values_mut() {
            bs.optimize();
        }
        for bs in self.by_year_month.values_mut() {
            bs.optimize();
        }
        for bs in &mut self.page_buckets {
            bs.optimize();
        }
        self.has_table.optimize();
        self.has_equation.optimize();
        self.has_image.optimize();
        self.has_macro.optimize();
        self.has_threat.optimize();
        self.has_macro_or_threat.optimize();
        self.has_footnote.optimize();
        self.has_chart.optimize();
        self.is_encrypted.optimize();
        self.is_distribution.optimize();
        self.has_track_changes.optimize();
    }

    /// Returns a reference to the Roaring bitmap for a single [`doc_flags`] bit.
    pub fn flag_bitmap(&self, bit: u32) -> Option<&RoaringBitSet> {
        match bit {
            doc_flags::HAS_TABLE => Some(&self.has_table),
            doc_flags::HAS_EQUATION => Some(&self.has_equation),
            doc_flags::HAS_IMAGE => Some(&self.has_image),
            doc_flags::HAS_MACRO => Some(&self.has_macro),
            doc_flags::HAS_THREAT => Some(&self.has_threat),
            doc_flags::HAS_FOOTNOTE => Some(&self.has_footnote),
            doc_flags::IS_ENCRYPTED => Some(&self.is_encrypted),
            doc_flags::IS_DISTRIBUTION => Some(&self.is_distribution),
            doc_flags::HAS_TRACK_CHANGES => Some(&self.has_track_changes),
            doc_flags::HAS_CHART => Some(&self.has_chart),
            _ => None,
        }
    }

    /// Returns the Roaring bitmap for a single document format.
    pub fn format_bitmap(&self, fmt: CorpusDocFormat) -> Option<&RoaringBitSet> {
        self.by_format.get(&fmt)
    }

    /// Returns the Roaring bitmap for an author (case-insensitive trimmed lookup).
    pub fn author_bitmap(&self, author: &str) -> Option<&RoaringBitSet> {
        let key = normalize_author_key(author);
        self.by_author.get(&key)
    }

    /// Materializes an exact Roaring bitmap for `start_yyyymmdd..=end_yyyymmdd`,
    /// uniting full interior months in O(Roaring union) and checking only boundary months.
    pub fn date_range_bitmap(&self, start_yyyymmdd: u32, end_yyyymmdd: u32) -> RoaringBitSet {
        if start_yyyymmdd > end_yyyymmdd {
            return RoaringBitSet::new();
        }
        let start_ym = start_yyyymmdd / 100;
        let end_ym = end_yyyymmdd / 100;
        let mut out = RoaringBitSet::new();

        for (&ym, bs) in self.by_year_month.range(start_ym..=end_ym) {
            if ym > start_ym && ym < end_ym {
                out.or_assign(bs);
            } else {
                for id in bs.iter() {
                    if let Some(&d) = self.doc_dates.get(&id)
                        && d >= start_yyyymmdd
                        && d <= end_yyyymmdd
                    {
                        out.insert(id);
                    }
                }
            }
        }
        out
    }

    /// Materializes an exact Roaring bitmap for `min_pages..=max_pages`,
    /// uniting full interior page buckets directly and scanning only boundary buckets.
    pub fn page_range_bitmap(&self, min_pages: u32, max_pages: u32) -> RoaringBitSet {
        if min_pages > max_pages {
            return RoaringBitSet::new();
        }
        let mut out = RoaringBitSet::new();
        for (idx, &(_, lo, hi)) in PAGE_BUCKETS.iter().enumerate() {
            if hi < min_pages || lo > max_pages {
                continue;
            }
            let bucket = &self.page_buckets[idx];
            if bucket.is_empty() {
                continue;
            }
            if lo >= min_pages && hi <= max_pages {
                out.or_assign(bucket);
            } else {
                for id in bucket.iter() {
                    if let Some(&p) = self.doc_pages.get(&id)
                        && p >= min_pages
                        && p <= max_pages
                    {
                        out.insert(id);
                    }
                }
            }
        }
        out
    }

    /// Evaluates a [`FacetFilter`] using multi-way Roaring intersections (smallest
    /// cardinality first with immediate empty short-circuit) and set differences.
    pub fn evaluate_filter(&self, filter: &FacetFilter) -> RoaringBitSet {
        if filter.is_empty() {
            return self.all_live.clone();
        }
        if self.all_live.is_empty() {
            return RoaringBitSet::new();
        }

        let mut owned_positive: Vec<RoaringBitSet> = Vec::new();
        let mut ref_positive: Vec<&RoaringBitSet> = Vec::new();
        let mut ref_negative: Vec<&RoaringBitSet> = Vec::new();

        // Format filter (OR across listed formats)
        if !filter.formats.is_empty() {
            if filter.formats.len() == 1 {
                match self.by_format.get(&filter.formats[0]) {
                    Some(bs) => ref_positive.push(bs),
                    None => return RoaringBitSet::new(),
                }
            } else {
                let mut u = RoaringBitSet::new();
                for fmt in &filter.formats {
                    if let Some(bs) = self.by_format.get(fmt) {
                        u.or_assign(bs);
                    }
                }
                if u.is_empty() {
                    return RoaringBitSet::new();
                }
                owned_positive.push(u);
            }
        }

        // Author filter (OR across listed authors)
        if !filter.authors.is_empty() {
            if filter.authors.len() == 1 {
                let key = normalize_author_key(&filter.authors[0]);
                match self.by_author.get(&key) {
                    Some(bs) => ref_positive.push(bs),
                    None => return RoaringBitSet::new(),
                }
            } else {
                let mut u = RoaringBitSet::new();
                for author in &filter.authors {
                    let key = normalize_author_key(author);
                    if let Some(bs) = self.by_author.get(&key) {
                        u.or_assign(bs);
                    }
                }
                if u.is_empty() {
                    return RoaringBitSet::new();
                }
                owned_positive.push(u);
            }
        }

        // DateRange filter
        if let Some((start, end)) = filter.date_range {
            let bs = self.date_range_bitmap(start, end);
            if bs.is_empty() {
                return RoaringBitSet::new();
            }
            owned_positive.push(bs);
        }

        // PageCountRange filter
        if let Some((min_p, max_p)) = filter.page_range {
            let bs = self.page_range_bitmap(min_p, max_p);
            if bs.is_empty() {
                return RoaringBitSet::new();
            }
            owned_positive.push(bs);
        }

        // Boolean facet flags
        let flag_specs: [(Option<bool>, &RoaringBitSet); 8] = [
            (filter.has_table, &self.has_table),
            (filter.has_equation, &self.has_equation),
            (filter.has_image, &self.has_image),
            (filter.has_macro, &self.has_macro),
            (filter.has_threat, &self.has_threat),
            (filter.has_macro_or_threat, &self.has_macro_or_threat),
            (filter.has_footnote, &self.has_footnote),
            (filter.has_chart, &self.has_chart),
        ];
        for (cond, bs) in flag_specs {
            match cond {
                Some(true) => {
                    if bs.is_empty() {
                        return RoaringBitSet::new();
                    }
                    ref_positive.push(bs);
                }
                Some(false) if !bs.is_empty() => {
                    ref_negative.push(bs);
                }
                Some(false) | None => {}
            }
        }

        // Bitmask required/excluded flags
        let all_flag_bits = [
            doc_flags::HAS_TABLE,
            doc_flags::HAS_EQUATION,
            doc_flags::HAS_IMAGE,
            doc_flags::HAS_MACRO,
            doc_flags::HAS_THREAT,
            doc_flags::HAS_FOOTNOTE,
            doc_flags::IS_ENCRYPTED,
            doc_flags::IS_DISTRIBUTION,
            doc_flags::HAS_TRACK_CHANGES,
            doc_flags::HAS_CHART,
        ];
        for bit in all_flag_bits {
            if (filter.required_flags_mask & bit) != 0
                && let Some(bs) = self.flag_bitmap(bit)
            {
                if bs.is_empty() {
                    return RoaringBitSet::new();
                }
                ref_positive.push(bs);
            }
            if (filter.excluded_flags_mask & bit) != 0
                && let Some(bs) = self.flag_bitmap(bit)
                && !bs.is_empty()
            {
                ref_negative.push(bs);
            }
        }

        // Multi-way intersection sorted by ascending cardinality
        let mut all_pos: Vec<&RoaringBitSet> =
            Vec::with_capacity(1 + ref_positive.len() + owned_positive.len());
        all_pos.push(&self.all_live);
        all_pos.extend(ref_positive);
        for owned in &owned_positive {
            all_pos.push(owned);
        }

        let mut acc = RoaringBitSet::intersect_many(&all_pos);
        for neg in ref_negative {
            if acc.is_empty() {
                break;
            }
            acc.and_not_assign(neg);
        }
        acc
    }

    /// Computes exact facet counts across all dimensions for `matched_docs` in
    /// **O(popcount)** via allocation-free `RoaringBitSet::and_cardinality`.
    pub fn compute_facets(&self, matched_docs: &RoaringBitSet) -> FacetAggregations {
        let total_matched = matched_docs.cardinality();
        if total_matched == 0 {
            return FacetAggregations::default();
        }

        // Format counts
        let mut by_format = Vec::with_capacity(self.by_format.len());
        for &fmt in &CorpusDocFormat::ALL {
            if let Some(bs) = self.by_format.get(&fmt) {
                let count = matched_docs.and_cardinality(bs);
                if count > 0 {
                    by_format.push(FacetBucket {
                        key: fmt.as_str().to_string(),
                        count,
                    });
                }
            }
        }
        by_format.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));

        // Author counts
        let mut by_author = Vec::with_capacity(self.by_author.len());
        for (norm_key, bs) in &self.by_author {
            let count = matched_docs.and_cardinality(bs);
            if count > 0 {
                let display = self
                    .author_display
                    .get(norm_key)
                    .cloned()
                    .unwrap_or_else(|| norm_key.clone());
                by_author.push(FacetBucket {
                    key: display,
                    count,
                });
            }
        }
        by_author.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));

        // Year counts (newest year first)
        let mut by_year = Vec::with_capacity(self.by_year.len());
        for (&year, bs) in self.by_year.iter().rev() {
            let count = matched_docs.and_cardinality(bs);
            if count > 0 {
                by_year.push(FacetBucket {
                    key: year.to_string(),
                    count,
                });
            }
        }

        // Page bucket counts (canonical bucket order)
        let mut by_page_bucket = Vec::with_capacity(PAGE_BUCKETS.len());
        for (idx, &(label, _, _)) in PAGE_BUCKETS.iter().enumerate() {
            let count = matched_docs.and_cardinality(&self.page_buckets[idx]);
            if count > 0 {
                by_page_bucket.push(FacetBucket {
                    key: label.to_string(),
                    count,
                });
            }
        }

        FacetAggregations {
            total_matched,
            by_format,
            by_author,
            by_year,
            by_page_bucket,
            has_table_count: matched_docs.and_cardinality(&self.has_table),
            has_equation_count: matched_docs.and_cardinality(&self.has_equation),
            has_image_count: matched_docs.and_cardinality(&self.has_image),
            has_macro_count: matched_docs.and_cardinality(&self.has_macro),
            has_threat_count: matched_docs.and_cardinality(&self.has_threat),
            has_macro_or_threat_count: matched_docs.and_cardinality(&self.has_macro_or_threat),
            has_footnote_count: matched_docs.and_cardinality(&self.has_footnote),
            has_chart_count: matched_docs.and_cardinality(&self.has_chart),
        }
    }

    /// Computes O(popcount) `GROUP BY` bucket counts for a single [`GroupByDimension`].
    pub fn group_by(
        &self,
        matched_docs: &RoaringBitSet,
        dim: GroupByDimension,
    ) -> Vec<FacetBucket> {
        let total = matched_docs.cardinality();
        if total == 0 {
            return Vec::new();
        }
        match dim {
            GroupByDimension::Format => self.compute_facets(matched_docs).by_format,
            GroupByDimension::Author => self.compute_facets(matched_docs).by_author,
            GroupByDimension::Year => self.compute_facets(matched_docs).by_year,
            GroupByDimension::PageBucket => self.compute_facets(matched_docs).by_page_bucket,
            GroupByDimension::HasTable => {
                boolean_group_buckets(matched_docs.and_cardinality(&self.has_table), total)
            }
            GroupByDimension::HasEquation => {
                boolean_group_buckets(matched_docs.and_cardinality(&self.has_equation), total)
            }
            GroupByDimension::HasImage => {
                boolean_group_buckets(matched_docs.and_cardinality(&self.has_image), total)
            }
            GroupByDimension::HasMacro => {
                boolean_group_buckets(matched_docs.and_cardinality(&self.has_macro), total)
            }
            GroupByDimension::HasThreat => {
                boolean_group_buckets(matched_docs.and_cardinality(&self.has_threat), total)
            }
            GroupByDimension::HasMacroOrThreat => boolean_group_buckets(
                matched_docs.and_cardinality(&self.has_macro_or_threat),
                total,
            ),
        }
    }

    /// Estimated total Roaring bitmap memory footprint in bytes.
    pub fn memory_bytes(&self) -> usize {
        let mut total = self.all_live.memory_bytes()
            + self.has_table.memory_bytes()
            + self.has_equation.memory_bytes()
            + self.has_image.memory_bytes()
            + self.has_macro.memory_bytes()
            + self.has_threat.memory_bytes()
            + self.has_macro_or_threat.memory_bytes()
            + self.has_footnote.memory_bytes()
            + self.has_chart.memory_bytes()
            + self.is_encrypted.memory_bytes()
            + self.is_distribution.memory_bytes()
            + self.has_track_changes.memory_bytes();

        for bs in self.by_format.values() {
            total += bs.memory_bytes();
        }
        for bs in self.by_author.values() {
            total += bs.memory_bytes();
        }
        for bs in self.by_year.values() {
            total += bs.memory_bytes();
        }
        for bs in self.by_year_month.values() {
            total += bs.memory_bytes();
        }
        for bs in &self.page_buckets {
            total += bs.memory_bytes();
        }
        total
    }
}

fn boolean_group_buckets(true_count: u64, total: u64) -> Vec<FacetBucket> {
    let false_count = total.saturating_sub(true_count);
    let mut out = Vec::with_capacity(2);
    if true_count > 0 {
        out.push(FacetBucket {
            key: "true".to_string(),
            count: true_count,
        });
    }
    if false_count > 0 {
        out.push(FacetBucket {
            key: "false".to_string(),
            count: false_count,
        });
    }
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
    out
}

#[inline]
fn normalize_author_key(author: &str) -> String {
    author.trim().to_lowercase()
}

// ============================================================================
// 3. Context-Window 2-Sentence Snippet Highlighter (`<mark>` + Offset Spans)
// ============================================================================

/// Configuration for [`SnippetHighlighter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetConfig {
    /// Number of contiguous sentences in each candidate context window (default: `2`).
    pub window_sentences: usize,
    /// Maximum Unicode character length of the extracted snippet (default: `280`).
    pub max_chars: usize,
    /// Opening highlight tag (default: `"<mark>"`).
    pub mark_open: String,
    /// Closing highlight tag (default: `"</mark>"`).
    pub mark_close: String,
    /// Ellipsis marker inserted when a long window is trimmed (default: `"..."`).
    pub ellipsis: String,
}

impl Default for SnippetConfig {
    fn default() -> Self {
        Self {
            window_sentences: 2,
            max_chars: 280,
            mark_open: "<mark>".to_string(),
            mark_close: "</mark>".to_string(),
            ellipsis: "...".to_string(),
        }
    }
}

/// Exact highlight span inside [`Snippet::raw_text`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightSpan {
    /// UTF-8 byte start offset in `Snippet::raw_text`.
    pub byte_start: usize,
    /// UTF-8 byte end offset (exclusive) in `Snippet::raw_text`.
    pub byte_end: usize,
    /// Unicode scalar (`char`) start index in `Snippet::raw_text`.
    pub char_start: usize,
    /// Unicode scalar (`char`) end index (exclusive) in `Snippet::raw_text`.
    pub char_end: usize,
    /// Query term / stem / Choseong pattern that triggered this highlight.
    pub matched_term: String,
}

/// Highlighted 2-sentence context snippet returned with a search hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snippet {
    /// Source document field from which the snippet was extracted.
    pub field: CorpusField,
    /// Plain extracted context text (UTF-8).
    pub raw_text: String,
    /// HTML-escaped text with `<mark>...</mark>` tags around matched spans.
    pub highlighted_html: String,
    /// Non-overlapping sorted highlight offset spans inside `raw_text`.
    pub spans: Vec<HighlightSpan>,
    /// Relevance score of the selected context window.
    pub window_score: f64,
    /// Inclusive-exclusive sentence indices `(start_sent, end_sent)` within `field`.
    pub sentence_range: (usize, usize),
}

/// Highlight query specification passed to [`SnippetHighlighter::extract`].
#[derive(Debug, Clone, Default)]
pub struct HighlightQuery {
    /// Normalized query stems/terms.
    pub terms: Vec<String>,
    /// Optional ordered phrase stems for bonus scoring.
    pub phrase_terms: Vec<String>,
    /// Optional Choseong patterns (e.g. `"ㄱㄱㄱㄱ"`, `"ㅎㄱ"`).
    pub choseong_patterns: Vec<String>,
    /// Optional fuzzy targets `(term, max_jamo_dist)`.
    pub fuzzy_terms: Vec<(String, usize)>,
    /// Optional field restriction.
    pub field_filter: Option<CorpusField>,
}

/// Context-window snippet extractor selecting the highest-scoring 2-sentence
/// window around matched terms and generating `<mark>` HTML + exact byte/char spans.
pub struct SnippetHighlighter<'a> {
    config: &'a SnippetConfig,
    analyzer: &'a KoreanAnalyzer,
}

#[derive(Debug, Clone)]
struct RawMatch {
    byte_start: usize,
    byte_end: usize,
    matched_key: String,
    query_slot: usize,
}

impl<'a> SnippetHighlighter<'a> {
    pub fn new(config: &'a SnippetConfig, analyzer: &'a KoreanAnalyzer) -> Self {
        Self { config, analyzer }
    }

    /// Extracts the best-scoring 2-sentence context snippet from `stored_text`
    /// for `query`. Falls back cleanly to the leading sentences of Body/Title
    /// when no explicit full-text terms exist (e.g., pure facet-filter queries).
    pub fn extract(&self, stored_text: &StoredDocText, query: &HighlightQuery) -> Option<Snippet> {
        let fields_priority: &[CorpusField] = match query.field_filter {
            Some(CorpusField::Title) => &[CorpusField::Title],
            Some(CorpusField::Heading) => &[CorpusField::Heading],
            Some(CorpusField::Body) => &[CorpusField::Body],
            Some(CorpusField::TableCell) => &[CorpusField::TableCell],
            Some(CorpusField::Footnote) => &[CorpusField::Footnote],
            None => &[
                CorpusField::Body,
                CorpusField::Heading,
                CorpusField::TableCell,
                CorpusField::Title,
                CorpusField::Footnote,
            ],
        };

        let window_n = self.config.window_sentences.max(1);
        let mut best: Option<Snippet> = None;

        for &field in fields_priority {
            let text = stored_text.field_str(field).trim();
            if text.is_empty() {
                continue;
            }
            let sentences = split_sentences(text);
            if sentences.is_empty() {
                continue;
            }

            let matches = self.find_matches_in_text(text, query);
            let field_bonus = match field {
                CorpusField::Body => 0.5,
                CorpusField::Heading => 0.4,
                CorpusField::TableCell => 0.3,
                CorpusField::Title => 0.2,
                CorpusField::Footnote => 0.1,
            };

            let num_sents = sentences.len();
            let num_windows = if num_sents <= window_n {
                1
            } else {
                num_sents - window_n + 1
            };

            for w_start in 0..num_windows {
                let w_end = (w_start + window_n).min(num_sents);
                let byte_lo = sentences[w_start].0;
                let byte_hi = sentences[w_end - 1].1;
                let win_slice = &text[byte_lo..byte_hi];

                let win_matches: Vec<&RawMatch> = matches
                    .iter()
                    .filter(|m| m.byte_start >= byte_lo && m.byte_end <= byte_hi)
                    .collect();

                let score = score_window(&win_matches, query, field_bonus, w_start);

                let is_better = match &best {
                    None => true,
                    Some(prev) => score > prev.window_score,
                };
                if is_better {
                    let snippet = self.build_snippet(
                        field,
                        win_slice,
                        byte_lo,
                        &win_matches,
                        score,
                        (w_start, w_end),
                    );
                    best = Some(snippet);
                }
            }
        }

        best
    }

    fn find_matches_in_text(&self, text: &str, query: &HighlightQuery) -> Vec<RawMatch> {
        let mut out = Vec::new();
        if query.terms.is_empty()
            && query.phrase_terms.is_empty()
            && query.choseong_patterns.is_empty()
            && query.fuzzy_terms.is_empty()
        {
            return out;
        }

        // Build lookup sets with deterministic query slot IDs
        let mut term_slots: HashMap<String, usize> = HashMap::new();
        let mut next_slot = 0usize;
        for t in query.terms.iter().chain(query.phrase_terms.iter()) {
            let norm = t.trim().to_lowercase();
            if !norm.is_empty() && !term_slots.contains_key(&norm) {
                term_slots.insert(norm, next_slot);
                next_slot += 1;
            }
        }

        let mut cho_slots: Vec<(String, usize)> = Vec::new();
        for c in &query.choseong_patterns {
            let pure: String = extract_hangul_choseong(c)
                .chars()
                .filter(|&ch| is_choseong_char(ch))
                .collect();
            if !pure.is_empty() {
                cho_slots.push((pure, next_slot));
                next_slot += 1;
            }
        }

        let mut fuzzy_slots: Vec<(String, usize, usize)> = Vec::new();
        for (ft, dist) in &query.fuzzy_terms {
            let norm = ft.trim().to_lowercase();
            if !norm.is_empty() {
                fuzzy_slots.push((norm, *dist, next_slot));
                next_slot += 1;
            }
        }

        let surface_spans = KoreanAnalyzer::split_surface_tokens(text);
        let mut prev_tok: Option<(String, usize, usize)> = None;

        for (raw, b_start, b_end) in surface_spans {
            let surface = raw.to_lowercase();
            let (stem, _) = self.analyzer.stem_word(&surface);
            let mut matched = false;

            if let Some(&slot) = term_slots.get(&stem) {
                out.push(RawMatch {
                    byte_start: b_start,
                    byte_end: b_end,
                    matched_key: stem.clone(),
                    query_slot: slot,
                });
                matched = true;
            } else if let Some(&slot) = term_slots.get(&surface) {
                out.push(RawMatch {
                    byte_start: b_start,
                    byte_end: b_end,
                    matched_key: surface.clone(),
                    query_slot: slot,
                });
                matched = true;
            }

            // Choseong single-token and 2-token compound highlighting
            let pure_cho: String = extract_hangul_choseong(&stem)
                .chars()
                .filter(|&c| is_choseong_char(c))
                .collect();
            if !pure_cho.is_empty() && !cho_slots.is_empty() {
                for (pat, slot) in &cho_slots {
                    if pure_cho.starts_with(pat.as_str()) {
                        out.push(RawMatch {
                            byte_start: b_start,
                            byte_end: b_end,
                            matched_key: pat.clone(),
                            query_slot: *slot,
                        });
                        matched = true;
                    } else if let Some((ref prev_cho, prev_start, _)) = prev_tok {
                        let mut combined = String::with_capacity(prev_cho.len() + pure_cho.len());
                        combined.push_str(prev_cho);
                        combined.push_str(&pure_cho);
                        if combined.starts_with(pat.as_str()) {
                            out.push(RawMatch {
                                byte_start: prev_start,
                                byte_end: b_end,
                                matched_key: pat.clone(),
                                query_slot: *slot,
                            });
                            matched = true;
                        }
                    }
                }
            }

            // Also support direct Choseong terms passed inside `query.terms`
            if !matched && !pure_cho.is_empty() {
                for (q_term, &slot) in &term_slots {
                    if is_choseong_only(q_term) && pure_cho.starts_with(q_term.as_str()) {
                        out.push(RawMatch {
                            byte_start: b_start,
                            byte_end: b_end,
                            matched_key: q_term.clone(),
                            query_slot: slot,
                        });
                        matched = true;
                        break;
                    }
                }
            }

            // Fuzzy match highlighting via 64-bit Myers Jamo edit distance
            if !matched && !fuzzy_slots.is_empty() {
                for (ft, max_d, slot) in &fuzzy_slots {
                    if myers_edit_distance_jamo(&stem, ft) <= *max_d {
                        out.push(RawMatch {
                            byte_start: b_start,
                            byte_end: b_end,
                            matched_key: ft.clone(),
                            query_slot: *slot,
                        });
                        break;
                    }
                }
            }

            prev_tok = if !pure_cho.is_empty() {
                Some((pure_cho, b_start, b_end))
            } else {
                None
            };
        }

        out
    }

    fn build_snippet(
        &self,
        field: CorpusField,
        window_text: &str,
        window_byte_origin: usize,
        win_matches: &[&RawMatch],
        window_score: f64,
        sentence_range: (usize, usize),
    ) -> Snippet {
        // Convert matches to window-local byte offsets and merge overlapping intervals
        let mut local: Vec<(usize, usize, String)> = win_matches
            .iter()
            .filter_map(|m| {
                let s = m.byte_start.checked_sub(window_byte_origin)?;
                let e = m.byte_end.checked_sub(window_byte_origin)?;
                (s < e && e <= window_text.len()).then(|| (s, e, m.matched_key.clone()))
            })
            .collect();
        local.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));

        let merged = merge_overlapping_spans(local);

        // Trim gracefully to `config.max_chars` centered around matched spans
        let total_chars = window_text.chars().count();
        let max_chars = self.config.max_chars.max(20);
        let (raw_text, shifted_spans) = if total_chars <= max_chars {
            let trimmed_spans = build_highlight_spans(window_text, &merged);
            (window_text.to_string(), trimmed_spans)
        } else {
            trim_window_around_matches(window_text, &merged, max_chars, &self.config.ellipsis)
        };

        let highlighted_html = render_highlighted_html(
            &raw_text,
            &shifted_spans,
            &self.config.mark_open,
            &self.config.mark_close,
        );

        Snippet {
            field,
            raw_text,
            highlighted_html,
            spans: shifted_spans,
            window_score,
            sentence_range,
        }
    }
}

/// Splits Korean/English text into non-empty trimmed sentence byte spans `(start, end)`.
pub fn split_sentences(text: &str) -> Vec<(usize, usize)> {
    let mut sentences = Vec::new();
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return sentences;
    }

    let mut seg_start = 0usize;
    let n = chars.len();
    let mut i = 0usize;

    while i < n {
        let (byte_pos, ch) = chars[i];
        let is_newline = ch == '\n';
        let is_end_punct = matches!(ch, '.' | '!' | '?' | '。' | '！' | '？');

        if is_newline {
            push_trimmed_span(text, seg_start, byte_pos, &mut sentences);
            seg_start = byte_pos + ch.len_utf8();
            i += 1;
            continue;
        }

        if is_end_punct {
            // Avoid splitting inside decimal numbers like `3.14` or version strings `5.0`
            let prev_is_digit = i > 0 && chars[i - 1].1.is_ascii_digit();
            let next_is_digit = i + 1 < n && chars[i + 1].1.is_ascii_digit();
            if ch == '.' && prev_is_digit && next_is_digit {
                i += 1;
                continue;
            }

            // Consume trailing repeated punctuation (`...`, `?!`) and closing quotes/brackets
            let mut end_idx = i;
            while end_idx + 1 < n
                && matches!(
                    chars[end_idx + 1].1,
                    '.' | '!' | '?' | '。' | '！' | '？' | '"' | '\'' | ')' | ']' | '」' | '』'
                )
            {
                end_idx += 1;
            }
            let next_char_after = chars.get(end_idx + 1).map(|&(_, c)| c);
            // Split if at end of string, followed by whitespace, or CJK sentence ender
            let should_split = next_char_after.is_none()
                || next_char_after.is_some_and(char::is_whitespace)
                || matches!(ch, '。' | '！' | '？');

            if should_split {
                let end_byte = chars[end_idx].0 + chars[end_idx].1.len_utf8();
                push_trimmed_span(text, seg_start, end_byte, &mut sentences);
                seg_start = end_byte;
                i = end_idx + 1;
                continue;
            }
        }

        i += 1;
    }

    if seg_start < text.len() {
        push_trimmed_span(text, seg_start, text.len(), &mut sentences);
    }

    sentences
}

fn push_trimmed_span(text: &str, start: usize, end: usize, out: &mut Vec<(usize, usize)>) {
    if start >= end || end > text.len() {
        return;
    }
    let slice = &text[start..end];
    let trimmed_start_rel = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if !trimmed.is_empty() {
        let abs_start = start + trimmed_start_rel;
        let abs_end = abs_start + trimmed.len();
        out.push((abs_start, abs_end));
    }
}

fn score_window(
    win_matches: &[&RawMatch],
    query: &HighlightQuery,
    field_bonus: f64,
    window_index: usize,
) -> f64 {
    if win_matches.is_empty() {
        // Fallback score prefers earlier sentences in higher-priority fields
        return field_bonus - (window_index as f64 * 0.001);
    }

    let mut distinct_slots: HashSet<usize> = HashSet::new();
    for m in win_matches {
        distinct_slots.insert(m.query_slot);
    }

    let distinct_score = (distinct_slots.len() as f64) * 10.0;
    let total_hits_score = (win_matches.len().min(12) as f64) * 2.0;

    // Proximity density bonus when multiple matches occur close together
    let proximity_bonus = if win_matches.len() >= 2 {
        let first_pos = win_matches.first().map_or(0, |m| m.byte_start);
        let last_pos = win_matches.last().map_or(0, |m| m.byte_end);
        let span = last_pos.saturating_sub(first_pos) as f64;
        4.0 / (1.0 + span / 64.0)
    } else {
        0.0
    };

    // Phrase co-occurrence bonus
    let phrase_bonus = if query.phrase_terms.len() >= 2 {
        let matched_keys: HashSet<&str> =
            win_matches.iter().map(|m| m.matched_key.as_str()).collect();
        let all_phrase_present = query
            .phrase_terms
            .iter()
            .all(|pt| matched_keys.contains(pt.to_lowercase().as_str()));
        if all_phrase_present { 8.0 } else { 0.0 }
    } else {
        0.0
    };

    // Slight preference for earlier windows on exact ties
    let position_tiebreak = 1.0 / (1.0 + window_index as f64 * 0.05);

    distinct_score
        + total_hits_score
        + proximity_bonus
        + phrase_bonus
        + field_bonus
        + position_tiebreak
}

fn merge_overlapping_spans(sorted: Vec<(usize, usize, String)>) -> Vec<(usize, usize, String)> {
    let mut merged: Vec<(usize, usize, String)> = Vec::with_capacity(sorted.len());
    for (s, e, term) in sorted {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            if e > last.1 {
                last.1 = e;
            }
            continue;
        }
        merged.push((s, e, term));
    }
    merged
}

fn build_highlight_spans(text: &str, byte_spans: &[(usize, usize, String)]) -> Vec<HighlightSpan> {
    if byte_spans.is_empty() {
        return Vec::new();
    }
    // Precompute byte -> char index lookup in one O(N) pass
    let mut byte_to_char: HashMap<usize, usize> = HashMap::with_capacity(text.len() + 1);
    let mut char_idx = 0usize;
    for (b_idx, _) in text.char_indices() {
        byte_to_char.insert(b_idx, char_idx);
        char_idx += 1;
    }
    byte_to_char.insert(text.len(), char_idx);

    byte_spans
        .iter()
        .filter_map(|(s, e, term)| {
            let cs = *byte_to_char.get(s)?;
            let ce = *byte_to_char.get(e)?;
            Some(HighlightSpan {
                byte_start: *s,
                byte_end: *e,
                char_start: cs,
                char_end: ce,
                matched_term: term.clone(),
            })
        })
        .collect()
}

fn trim_window_around_matches(
    window_text: &str,
    spans: &[(usize, usize, String)],
    max_chars: usize,
    ellipsis: &str,
) -> (String, Vec<HighlightSpan>) {
    let char_offsets: Vec<(usize, char)> = window_text.char_indices().collect();
    let total_chars = char_offsets.len();

    // Determine center character index from first match (or start if no matches)
    let focus_char = if let Some(&(first_b, _, _)) = spans.first() {
        char_offsets
            .binary_search_by_key(&first_b, |&(b, _)| b)
            .unwrap_or(0)
    } else {
        0
    };

    let ellipsis_chars = ellipsis.chars().count();
    let budget = max_chars.saturating_sub(ellipsis_chars * 2).max(16);
    let half = budget / 3;
    let mut start_c = focus_char.saturating_sub(half);
    let end_c = (start_c + budget).min(total_chars);
    if end_c == total_chars {
        start_c = total_chars.saturating_sub(budget);
    }

    let start_b = char_offsets[start_c].0;
    let end_b = if end_c >= total_chars {
        window_text.len()
    } else {
        char_offsets[end_c].0
    };

    let prefix = if start_c > 0 { ellipsis } else { "" };
    let suffix = if end_c < total_chars { ellipsis } else { "" };

    let core = &window_text[start_b..end_b];
    let mut raw_text = String::with_capacity(prefix.len() + core.len() + suffix.len());
    raw_text.push_str(prefix);
    raw_text.push_str(core);
    raw_text.push_str(suffix);

    let prefix_bytes = prefix.len();
    let shifted_byte_spans: Vec<(usize, usize, String)> = spans
        .iter()
        .filter_map(|(s, e, term)| {
            if *e <= start_b || *s >= end_b {
                return None;
            }
            let clamped_s = (*s).max(start_b) - start_b + prefix_bytes;
            let clamped_e = (*e).min(end_b) - start_b + prefix_bytes;
            (clamped_s < clamped_e && clamped_e <= raw_text.len())
                .then(|| (clamped_s, clamped_e, term.clone()))
        })
        .collect();

    let final_spans = build_highlight_spans(&raw_text, &shifted_byte_spans);
    (raw_text, final_spans)
}

/// Renders HTML-escaped snippet text wrapping each [`HighlightSpan`] in
/// `mark_open` / `mark_close` (`<mark>...</mark>`).
pub fn render_highlighted_html(
    raw_text: &str,
    spans: &[HighlightSpan],
    mark_open: &str,
    mark_close: &str,
) -> String {
    let mut out = String::with_capacity(raw_text.len() + spans.len() * 16);
    let mut cursor = 0usize;

    for sp in spans {
        if sp.byte_start < cursor || sp.byte_end > raw_text.len() || sp.byte_start >= sp.byte_end {
            continue;
        }
        push_html_escaped(&raw_text[cursor..sp.byte_start], &mut out);
        out.push_str(mark_open);
        push_html_escaped(&raw_text[sp.byte_start..sp.byte_end], &mut out);
        out.push_str(mark_close);
        cursor = sp.byte_end;
    }

    if cursor < raw_text.len() {
        push_html_escaped(&raw_text[cursor..], &mut out);
    }
    out
}

fn push_html_escaped(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
}

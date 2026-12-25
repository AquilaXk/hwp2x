//! Multi-Document Corpus Search Engine, Sharded Roaring Inverted Index,
//! BM25F Ranker (with Block-Max WAND Early Termination), Bit-Fast Faceted
//! Filtering & Snippet Highlighting, and Federated HQL Planner.
//!
//! Architecture:
//! - [`sharded_index`]: Sharded inverted index built on [`RoaringBitSet`] doc masks
//!   and block-partitioned delta-varint positional posting lists, with dual-field
//!   Korean morphological + Hangul Choseong (`초성`) indexing, Myers Jamo BK-Trees,
//!   incremental upsert/tombstone-delete/compaction, and zero-copy `H2CI` binary
//!   persistence with IEEE CRC-32 validation.
//! - [`bm25f_ranker`]: Multi-field BM25F scorer (`Title 3.0x`, `Heading 2.0x`,
//!   `TableCell 1.2x`, `Body 1.0x`, `Footnote 0.7x`) with global corpus IDF,
//!   per-field length normalization `b_f`, saturation `k1`, and exact **Block-Max
//!   WAND** upper-bound Top-K pruning.
//! - [`facets_snippets`]: O(popcount) Roaring bitmap facet filtering & aggregation
//!   (Format, Author, DateRange, PageCountRange, HasTable, HasEquation, HasImage,
//!   HasMacro/Threat) and 2-sentence context-window `<mark>` snippet highlighter.
//! - [`federated_hql`]: Declarative federated multi-document query language with
//!   `WHERE` facet pushdown, `CONTAINS` / `PHRASE` / `FUZZY~k` / `CHOSEONG`,
//!   `GROUP BY`, `ORDER BY`, `EXPLAIN` cost plans, and parallel shard execution
//!   (`std::thread::scope` natively, sequential on `wasm32`).

pub mod bm25f_ranker;
pub mod facets_snippets;
pub mod federated_hql;
pub mod sharded_index;

#[cfg(test)]
mod tests;

pub use bm25f_ranker::{
    BlockMaxWandExecutor, Bm25fConfig, Bm25fDocScore, Bm25fFieldContribution, Bm25fWandStats,
    GlobalCorpusStats, TieBreakMode, block_max_wand_top_k, compute_idf, exhaustive_bm25f_top_k,
    score_term_bm25f,
};
pub use facets_snippets::{
    FacetAggregations, FacetBucket, FacetFilter, FacetIndex, GroupByDimension, HighlightSpan,
    Snippet, SnippetConfig, SnippetHighlighter,
};
pub use federated_hql::{
    CorpusHqlAst, CorpusHqlExpr, CorpusOrderBy, CorpusOrderField, CorpusQueryPlanner,
    ExecutionStrategy, FederatedExplainNode, FederatedExplainPlan, FederatedGroupBucket,
    FederatedQueryResult, ShardExecMode, execute_corpus_hql, parse_corpus_hql,
};
pub use sharded_index::{
    CompactionReport, CorpusCodecError, H2CI_HEADER_LEN, H2CI_MAGIC, H2CI_VERSION, H2ciHeader,
    H2ciShardDirectoryEntry, H2ciZeroCopyView, IndexShard, POSTING_BLOCK_SIZE, PostingBlock,
    PostingEntry, PostingList, ShardedInvertedIndex, StoredDocText, decode_corpus_h2ci,
    decode_delta_u32_list, decode_varint_u32, encode_corpus_h2ci, encode_delta_u32_list,
    encode_varint_u32,
};

use crate::document_core::query_opt::ext::fuzzy_bk::FuzzyMatch;
use crate::document_core::query_opt::ext::hql::HqlError;
use crate::document_core::query_opt::ext::korean_analyzer::{KoreanAnalyzer, KoreanAnalyzerConfig};
use crate::document_core::query_opt::roaring::RoaringBitSet;
use crate::model::{Document, DocumentFormat, InlineControl};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

// ============================================================================
// 1. Core Corpus Identifiers, Formats, Fields & Flags
// ============================================================================

/// Strongly-typed 32-bit corpus document identifier.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct CorpusDocId(pub u32);

impl CorpusDocId {
    #[inline]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl fmt::Display for CorpusDocId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "doc#{}", self.0)
    }
}

impl From<u32> for CorpusDocId {
    #[inline]
    fn from(value: u32) -> Self {
        Self(value)
    }
}

impl From<CorpusDocId> for u32 {
    #[inline]
    fn from(value: CorpusDocId) -> Self {
        value.0
    }
}

/// Number of indexed text fields in [`CorpusField`].
pub const FIELD_COUNT: usize = 5;

/// Indexed text field classification for BM25F multi-field weighting and
/// per-field phrase isolation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum CorpusField {
    /// Document title (`3.0x` default BM25F boost).
    Title = 0,
    /// Section / outline headings (`2.0x` default BM25F boost).
    Heading = 1,
    /// Primary body paragraphs (`1.0x` default BM25F boost).
    Body = 2,
    /// Table cell paragraphs (`1.2x` default BM25F boost).
    TableCell = 3,
    /// Footnote / endnote paragraphs (`0.7x` default BM25F boost).
    Footnote = 4,
}

impl CorpusField {
    /// All 5 fields in canonical index order `0..5`.
    pub const ALL: [Self; FIELD_COUNT] = [
        Self::Title,
        Self::Heading,
        Self::Body,
        Self::TableCell,
        Self::Footnote,
    ];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn from_index(idx: u8) -> Option<Self> {
        match idx {
            0 => Some(Self::Title),
            1 => Some(Self::Heading),
            2 => Some(Self::Body),
            3 => Some(Self::TableCell),
            4 => Some(Self::Footnote),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Heading => "heading",
            Self::Body => "body",
            Self::TableCell => "table_cell",
            Self::Footnote => "footnote",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "title" => Some(Self::Title),
            "heading" | "headings" | "header" => Some(Self::Heading),
            "body" | "text" | "content" => Some(Self::Body),
            "table" | "table_cell" | "cell" => Some(Self::TableCell),
            "footnote" | "endnote" | "note" => Some(Self::Footnote),
            _ => None,
        }
    }
}

/// Source document format indexed in the corpus.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum CorpusDocFormat {
    #[default]
    Hwp5 = 0,
    Hwp3 = 1,
    Hwpx = 2,
    Hml = 3,
    Pdf = 4,
    Synthetic = 5,
}

impl CorpusDocFormat {
    /// All supported corpus formats in canonical order.
    pub const ALL: [Self; 6] = [
        Self::Hwp5,
        Self::Hwp3,
        Self::Hwpx,
        Self::Hml,
        Self::Pdf,
        Self::Synthetic,
    ];

    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hwp5),
            1 => Some(Self::Hwp3),
            2 => Some(Self::Hwpx),
            3 => Some(Self::Hml),
            4 => Some(Self::Pdf),
            5 => Some(Self::Synthetic),
            _ => None,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hwp5 => "hwp5",
            Self::Hwp3 => "hwp3",
            Self::Hwpx => "hwpx",
            Self::Hml => "hml",
            Self::Pdf => "pdf",
            Self::Synthetic => "synthetic",
        }
    }

    pub fn parse_lossy(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "hwp" | "hwp5" | "hwp5.0" => Some(Self::Hwp5),
            "hwp3" | "hwp3.x" => Some(Self::Hwp3),
            "hwpx" | "owpml" => Some(Self::Hwpx),
            "hml" | "hwpml" => Some(Self::Hml),
            "pdf" => Some(Self::Pdf),
            "synthetic" | "synth" => Some(Self::Synthetic),
            _ => None,
        }
    }
}

impl From<DocumentFormat> for CorpusDocFormat {
    #[inline]
    fn from(fmt: DocumentFormat) -> Self {
        match fmt {
            DocumentFormat::Hwp5 => Self::Hwp5,
            DocumentFormat::Hwp3 => Self::Hwp3,
            DocumentFormat::Hwpx => Self::Hwpx,
            DocumentFormat::Hml => Self::Hml,
            DocumentFormat::Synthetic => Self::Synthetic,
        }
    }
}

impl fmt::Display for CorpusDocFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Bitmask constants for [`CorpusDocMeta::flags`].
pub mod doc_flags {
    /// Document contains at least one table.
    pub const HAS_TABLE: u32 = 1 << 0;
    /// Document contains at least one equation object.
    pub const HAS_EQUATION: u32 = 1 << 1;
    /// Document contains at least one embedded picture/image.
    pub const HAS_IMAGE: u32 = 1 << 2;
    /// Document contains script/macro controls or OLE script streams.
    pub const HAS_MACRO: u32 = 1 << 3;
    /// Document triggered security threat scanner findings.
    pub const HAS_THREAT: u32 = 1 << 4;
    /// Document contains footnotes or endnotes.
    pub const HAS_FOOTNOTE: u32 = 1 << 5;
    /// Document is encrypted / password-protected.
    pub const IS_ENCRYPTED: u32 = 1 << 6;
    /// Document is a Hancom distribution-locked document.
    pub const IS_DISTRIBUTION: u32 = 1 << 7;
    /// Document contains track-changes revisions.
    pub const HAS_TRACK_CHANGES: u32 = 1 << 8;
    /// Document contains embedded charts.
    pub const HAS_CHART: u32 = 1 << 9;
}

/// Compact per-document metadata stored in the corpus catalog and persisted in `H2CI`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusDocMeta {
    pub doc_id: CorpusDocId,
    pub path: String,
    pub format: CorpusDocFormat,
    pub title: String,
    pub author: String,
    /// Calendar date encoded as `YYYYMMDD` (e.g. `20260315`), or `0` if unknown.
    pub date_yyyymmdd: u32,
    pub page_count: u32,
    pub para_count: u32,
    pub table_count: u32,
    pub eq_count: u32,
    pub image_count: u32,
    /// Feature/security bitmask using [`doc_flags`] constants.
    pub flags: u32,
}

impl CorpusDocMeta {
    #[inline]
    pub const fn has_flag(&self, bit: u32) -> bool {
        (self.flags & bit) != 0
    }

    #[inline]
    pub const fn has_table(&self) -> bool {
        self.table_count > 0 || self.has_flag(doc_flags::HAS_TABLE)
    }

    #[inline]
    pub const fn has_equation(&self) -> bool {
        self.eq_count > 0 || self.has_flag(doc_flags::HAS_EQUATION)
    }

    #[inline]
    pub const fn has_image(&self) -> bool {
        self.image_count > 0 || self.has_flag(doc_flags::HAS_IMAGE)
    }

    #[inline]
    pub const fn has_macro(&self) -> bool {
        self.has_flag(doc_flags::HAS_MACRO)
    }

    #[inline]
    pub const fn has_threat(&self) -> bool {
        self.has_flag(doc_flags::HAS_THREAT)
    }

    #[inline]
    pub const fn has_macro_or_threat(&self) -> bool {
        self.has_macro() || self.has_threat()
    }

    #[inline]
    pub const fn year(&self) -> u16 {
        (self.date_yyyymmdd / 10_000) as u16
    }

    #[inline]
    pub const fn year_month(&self) -> u32 {
        self.date_yyyymmdd / 100
    }

    /// Synchronizes structural counts (`table_count`, `eq_count`, `image_count`)
    /// into the corresponding [`doc_flags`] bits so bitmask and count views always agree.
    pub fn normalize_flags(&mut self) {
        if self.table_count > 0 {
            self.flags |= doc_flags::HAS_TABLE;
        }
        if self.eq_count > 0 {
            self.flags |= doc_flags::HAS_EQUATION;
        }
        if self.image_count > 0 {
            self.flags |= doc_flags::HAS_IMAGE;
        }
    }
}

/// Structured input record for indexing or updating a document in [`CorpusIndex`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CorpusDocInput {
    pub path: String,
    pub format: CorpusDocFormat,
    pub title: String,
    pub author: String,
    pub date_yyyymmdd: u32,
    pub page_count: u32,
    pub para_count: u32,
    pub table_count: u32,
    pub eq_count: u32,
    pub image_count: u32,
    pub flags: u32,
    pub headings: Vec<String>,
    pub body_paragraphs: Vec<String>,
    pub table_cells: Vec<String>,
    pub footnotes: Vec<String>,
}

impl CorpusDocInput {
    /// Extracts a [`CorpusDocInput`] directly from a clean-room IR [`Document`].
    pub fn from_document(path: impl Into<String>, doc: &Document) -> Self {
        let mut headings = Vec::new();
        let mut body_paragraphs = Vec::new();
        let mut table_cells = Vec::new();
        let mut footnotes = Vec::new();
        let mut para_count = 0u32;
        let mut table_count = 0u32;
        let mut eq_count = 0u32;
        let mut image_count = 0u32;
        let mut chart_count = 0u32;
        let mut page_breaks = 0u32;

        for section in &doc.sections {
            for para in &section.paragraphs {
                para_count += 1;
                if para.page_break {
                    page_breaks += 1;
                }
                let mut para_text = String::new();
                let mut is_heading_candidate = false;

                for run in &para.runs {
                    if !run.text.is_empty() {
                        if let Some(cs) = doc.doc_info.char_shapes.get(run.char_shape_id as usize)
                            && (cs.bold || cs.base_size.to_pt() >= 13.5)
                        {
                            is_heading_candidate = true;
                        }
                        para_text.push_str(&run.text);
                    }
                    if let Some(ref ctrl) = run.control {
                        match ctrl {
                            InlineControl::Table(tbl) => {
                                table_count += 1;
                                for row in &tbl.rows {
                                    for cell in &row.cells {
                                        let mut cell_buf = String::new();
                                        for cp in &cell.paragraphs {
                                            for cr in &cp.runs {
                                                if !cr.text.is_empty() {
                                                    if !cell_buf.is_empty() {
                                                        cell_buf.push(' ');
                                                    }
                                                    cell_buf.push_str(&cr.text);
                                                }
                                            }
                                        }
                                        let trimmed = cell_buf.trim();
                                        if !trimmed.is_empty() {
                                            table_cells.push(trimmed.to_string());
                                        }
                                    }
                                }
                            }
                            InlineControl::Equation(eq) => {
                                eq_count += 1;
                                if !eq.script.trim().is_empty() {
                                    if !para_text.is_empty() {
                                        para_text.push(' ');
                                    }
                                    para_text.push_str(eq.script.trim());
                                }
                            }
                            InlineControl::Picture(pic) => {
                                image_count += 1;
                                if !pic.alt_text.trim().is_empty() {
                                    if !para_text.is_empty() {
                                        para_text.push(' ');
                                    }
                                    para_text.push_str(pic.alt_text.trim());
                                }
                            }
                            InlineControl::Emf(_) => {
                                image_count += 1;
                            }
                            InlineControl::Footnote(fn_obj) => {
                                let mut fn_buf = String::new();
                                for fp in &fn_obj.paragraphs {
                                    for fr in &fp.runs {
                                        if !fr.text.is_empty() {
                                            if !fn_buf.is_empty() {
                                                fn_buf.push(' ');
                                            }
                                            fn_buf.push_str(&fr.text);
                                        }
                                    }
                                }
                                let trimmed = fn_buf.trim();
                                if !trimmed.is_empty() {
                                    footnotes.push(trimmed.to_string());
                                }
                            }
                            InlineControl::Chart(ch) => {
                                chart_count += 1;
                                if !ch.title.trim().is_empty() {
                                    table_cells.push(ch.title.trim().to_string());
                                }
                            }
                            InlineControl::Field(fc) => {
                                if !fc.text.trim().is_empty() {
                                    if !para_text.is_empty() {
                                        para_text.push(' ');
                                    }
                                    para_text.push_str(fc.text.trim());
                                }
                            }
                            InlineControl::Shape(sh) => {
                                for sp in &sh.paragraphs {
                                    for sr in &sp.runs {
                                        if !sr.text.is_empty() {
                                            if !para_text.is_empty() {
                                                para_text.push(' ');
                                            }
                                            para_text.push_str(&sr.text);
                                        }
                                    }
                                }
                            }
                            InlineControl::TextBox(tb) => {
                                for tp in &tb.paragraphs {
                                    for tr in &tp.runs {
                                        if !tr.text.is_empty() {
                                            if !para_text.is_empty() {
                                                para_text.push(' ');
                                            }
                                            para_text.push_str(&tr.text);
                                        }
                                    }
                                }
                            }
                            InlineControl::PageBreak => {
                                page_breaks += 1;
                            }
                            InlineControl::Tab
                            | InlineControl::LineBreak
                            | InlineControl::ColumnBreak => {
                                para_text.push(' ');
                            }
                        }
                    }
                }

                let trimmed = para_text.trim();
                if !trimmed.is_empty() {
                    if is_heading_candidate && trimmed.chars().count() <= 120 {
                        headings.push(trimmed.to_string());
                    } else {
                        body_paragraphs.push(trimmed.to_string());
                    }
                }
            }
        }

        let mut flags = 0u32;
        if table_count > 0 {
            flags |= doc_flags::HAS_TABLE;
        }
        if eq_count > 0 {
            flags |= doc_flags::HAS_EQUATION;
        }
        if image_count > 0 {
            flags |= doc_flags::HAS_IMAGE;
        }
        if !footnotes.is_empty() {
            flags |= doc_flags::HAS_FOOTNOTE;
        }
        if chart_count > 0 {
            flags |= doc_flags::HAS_CHART;
        }

        let date_yyyymmdd = parse_date_yyyymmdd(&doc.summary.modified)
            .or_else(|| parse_date_yyyymmdd(&doc.summary.created))
            .unwrap_or(0);

        let est_pages = (page_breaks + 1).max(para_count.div_ceil(35).max(1));

        Self {
            path: path.into(),
            format: CorpusDocFormat::from(doc.format),
            title: doc.summary.title.clone(),
            author: doc.summary.author.clone(),
            date_yyyymmdd,
            page_count: est_pages,
            para_count,
            table_count,
            eq_count,
            image_count,
            flags,
            headings,
            body_paragraphs,
            table_cells,
            footnotes,
        }
    }

    /// Concatenates the stored text for each of the 5 indexed fields.
    pub fn to_stored_text(&self) -> StoredDocText {
        StoredDocText {
            title: self.title.clone(),
            heading: self.headings.join("\n"),
            body: self.body_paragraphs.join("\n"),
            table_cell: self.table_cells.join("\n"),
            footnote: self.footnotes.join("\n"),
        }
    }

    /// Builds normalized [`CorpusDocMeta`] for a given assigned `doc_id`.
    pub fn to_meta(&self, doc_id: CorpusDocId) -> CorpusDocMeta {
        let mut meta = CorpusDocMeta {
            doc_id,
            path: self.path.clone(),
            format: self.format,
            title: self.title.clone(),
            author: self.author.clone(),
            date_yyyymmdd: self.date_yyyymmdd,
            page_count: self.page_count.max(1),
            para_count: self.para_count.max(self.body_paragraphs.len() as u32),
            table_count: self.table_count,
            eq_count: self.eq_count,
            image_count: self.image_count,
            flags: self.flags,
        };
        if !self.footnotes.is_empty() {
            meta.flags |= doc_flags::HAS_FOOTNOTE;
        }
        meta.normalize_flags();
        meta
    }
}

/// Extracts `YYYYMMDD` from ISO-8601 (`2026-03-15...`) or compact (`20260315`) date strings.
pub fn parse_date_yyyymmdd(raw: &str) -> Option<u32> {
    let digits: String = raw.chars().filter(char::is_ascii_digit).take(8).collect();
    if digits.len() == 8 {
        let val = digits.parse::<u32>().ok()?;
        let y = val / 10_000;
        let m = (val / 100) % 100;
        let d = val % 100;
        if (1900..=2999).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(val);
        }
    }
    None
}

// ============================================================================
// 2. Search Request, Response, Stats, Config & Error Types
// ============================================================================

/// Configuration for [`CorpusIndex`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusConfig {
    /// Number of horizontal index shards (clamped to `1..=64`, default `4`).
    pub shard_count: usize,
    /// Enable `std::thread::scope` parallel shard execution on native targets (default `true`).
    pub parallel_shards: bool,
    /// BM25F scoring parameters (`k1`, per-field weights, per-field `b_f`, tie-breaking).
    pub bm25f: Bm25fConfig,
    /// Korean morphological analyzer configuration.
    pub analyzer: KoreanAnalyzerConfig,
    /// Context-window snippet highlighter configuration.
    pub snippet: SnippetConfig,
    /// Whether to use Block-Max WAND early termination for BM25F Top-K queries (default `true`).
    pub use_block_max_wand: bool,
}

impl Default for CorpusConfig {
    fn default() -> Self {
        Self {
            shard_count: 4,
            parallel_shards: true,
            bm25f: Bm25fConfig::default(),
            analyzer: KoreanAnalyzerConfig::default(),
            snippet: SnippetConfig::default(),
            use_block_max_wand: true,
        }
    }
}

/// Structured multi-document corpus search request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusSearchRequest {
    /// Free-text query (supports Korean stemming, automatic Choseong detection,
    /// and quoted phrases `"공공 기관"` / `"공공 기관"~3`).
    pub query: String,
    /// Optional explicit phrase query with slop (`0` = exact phrase, `k` = proximity).
    pub phrase: Option<(String, u32)>,
    /// Optional explicit Choseong initial-consonant query (e.g. `"ㄱㄱㄱㄱ"`).
    pub choseong: Option<String>,
    /// Optional fuzzy term + maximum Jamo edit distance (`1` or `2`).
    pub fuzzy: Option<(String, usize)>,
    /// Optional field restriction (when `Some`, only scores/matches within that field).
    pub field_filter: Option<CorpusField>,
    /// Facet filters pushed down to Roaring bitmaps before ranking.
    pub facets: FacetFilter,
    /// Whether to compute exact O(popcount) facet aggregations across all matching docs.
    pub include_facets: bool,
    /// Whether to generate highlighted 2-sentence context snippets for returned hits.
    pub include_snippets: bool,
    /// Sort order (`Bm25f`, `Date`, `PageCount`, `DocId`, `Title`).
    pub order_by: CorpusOrderBy,
    /// Maximum number of hits to return (default `20`).
    pub limit: usize,
    /// Pagination offset (default `0`).
    pub offset: usize,
    /// Override BM25F configuration for this request (optional).
    pub bm25f_override: Option<Bm25fConfig>,
    /// Override Block-Max WAND toggle (None = use `CorpusConfig::use_block_max_wand`).
    pub use_block_max_wand: Option<bool>,
}

impl Default for CorpusSearchRequest {
    fn default() -> Self {
        Self {
            query: String::new(),
            phrase: None,
            choseong: None,
            fuzzy: None,
            field_filter: None,
            facets: FacetFilter::default(),
            include_facets: true,
            include_snippets: true,
            order_by: CorpusOrderBy::default(),
            limit: 20,
            offset: 0,
            bm25f_override: None,
            use_block_max_wand: None,
        }
    }
}

impl CorpusSearchRequest {
    /// Creates a standard BM25F search request for `query`.
    pub fn for_query(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            ..Self::default()
        }
    }

    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }

    pub fn with_offset(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }

    pub fn with_facets(mut self, facets: FacetFilter) -> Self {
        self.facets = facets;
        self
    }

    pub fn with_phrase(mut self, phrase: impl Into<String>, slop: u32) -> Self {
        self.phrase = Some((phrase.into(), slop));
        self
    }

    pub fn with_choseong(mut self, choseong: impl Into<String>) -> Self {
        self.choseong = Some(choseong.into());
        self
    }

    pub fn with_fuzzy(mut self, term: impl Into<String>, max_dist: usize) -> Self {
        self.fuzzy = Some((term.into(), max_dist));
        self
    }

    pub fn with_order_by(mut self, order_by: CorpusOrderBy) -> Self {
        self.order_by = order_by;
        self
    }
}

/// Single ranked document hit in a [`CorpusSearchResponse`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusSearchHit {
    pub doc_id: CorpusDocId,
    pub score: f64,
    pub meta: CorpusDocMeta,
    pub field_scores: [f64; FIELD_COUNT],
    pub matched_terms: Vec<String>,
    pub snippet: Option<Snippet>,
}

/// Complete multi-document corpus search response with hits, exact facet counts,
/// and Block-Max WAND pruning telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CorpusSearchResponse {
    pub total_hits: u64,
    pub hits: Vec<CorpusSearchHit>,
    pub facets: Option<FacetAggregations>,
    pub wand_stats: Bm25fWandStats,
    pub shards_queried: usize,
    pub exec_mode: ShardExecMode,
}

/// Corpus-wide index statistics and memory/compression metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CorpusStats {
    pub shard_count: usize,
    pub live_docs: u64,
    pub tombstoned_docs: u64,
    pub total_terms: usize,
    pub total_choseong_terms: usize,
    pub total_posting_blocks: usize,
    pub total_posting_bytes: usize,
    pub roaring_memory_bytes: usize,
    pub avg_field_lengths: [f64; FIELD_COUNT],
    pub per_shard_live_docs: Vec<u64>,
    pub compaction_recommended: bool,
}

/// Error returned by [`CorpusIndex`] mutation operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorpusError {
    DocumentNotFound(CorpusDocId),
    Codec(CorpusCodecError),
    Hql(HqlError),
}

impl fmt::Display for CorpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DocumentNotFound(id) => write!(f, "corpus document {id} not found or deleted"),
            Self::Codec(err) => write!(f, "corpus codec error: {err}"),
            Self::Hql(err) => write!(f, "corpus HQL error: {err}"),
        }
    }
}

impl std::error::Error for CorpusError {}

impl From<CorpusCodecError> for CorpusError {
    fn from(value: CorpusCodecError) -> Self {
        Self::Codec(value)
    }
}

impl From<HqlError> for CorpusError {
    fn from(value: HqlError) -> Self {
        Self::Hql(value)
    }
}

// ============================================================================
// 3. CorpusIndex Unified Facade
// ============================================================================

/// High-level Multi-Document Corpus Search Engine uniting sharded Roaring
/// inverted indexes, BM25F + Block-Max WAND ranking, O(popcount) Roaring facets,
/// 2-sentence context snippet highlighting, `H2CI` persistence, and federated HQL.
#[derive(Debug, Clone)]
pub struct CorpusIndex {
    config: CorpusConfig,
    analyzer: KoreanAnalyzer,
    sharded: ShardedInvertedIndex,
    facets: FacetIndex,
    path_to_id: HashMap<String, CorpusDocId>,
}

impl Default for CorpusIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl CorpusIndex {
    /// Creates an empty [`CorpusIndex`] with default configuration (4 shards).
    pub fn new() -> Self {
        Self::with_config(CorpusConfig::default())
    }

    /// Creates an empty [`CorpusIndex`] with a specified shard count (`1..=64`).
    pub fn with_shards(shard_count: usize) -> Self {
        let cfg = CorpusConfig {
            shard_count: shard_count.clamp(1, 64),
            ..CorpusConfig::default()
        };
        Self::with_config(cfg)
    }

    /// Creates an empty [`CorpusIndex`] with full custom configuration.
    pub fn with_config(mut config: CorpusConfig) -> Self {
        config.shard_count = config.shard_count.clamp(1, 64);
        let analyzer = KoreanAnalyzer::with_config(config.analyzer.clone());
        let sharded = ShardedInvertedIndex::new(config.shard_count);
        let facets = FacetIndex::new();
        Self {
            config,
            analyzer,
            sharded,
            facets,
            path_to_id: HashMap::new(),
        }
    }

    #[inline]
    pub fn config(&self) -> &CorpusConfig {
        &self.config
    }

    #[inline]
    pub fn analyzer(&self) -> &KoreanAnalyzer {
        &self.analyzer
    }

    #[inline]
    pub fn sharded_index(&self) -> &ShardedInvertedIndex {
        &self.sharded
    }

    #[inline]
    pub fn facet_index(&self) -> &FacetIndex {
        &self.facets
    }

    /// Adds a new document to the corpus and returns its assigned [`CorpusDocId`].
    pub fn add_document(&mut self, input: CorpusDocInput) -> CorpusDocId {
        let doc_id = self.sharded.allocate_doc_id();
        let meta = input.to_meta(doc_id);
        let stored = input.to_stored_text();
        if !meta.path.is_empty() {
            self.path_to_id.insert(meta.path.clone(), doc_id);
        }
        self.facets.insert(&meta);
        self.sharded
            .index_document(doc_id, meta, stored, &self.analyzer);
        doc_id
    }

    /// Ingests a parsed clean-room IR [`Document`] directly into the corpus.
    pub fn add_model_document(&mut self, path: impl Into<String>, doc: &Document) -> CorpusDocId {
        let input = CorpusDocInput::from_document(path, doc);
        self.add_document(input)
    }

    /// Updates an existing document in place by tombstoning the old version and
    /// allocating a fresh internal doc ID (or replacing metadata/facets atomically),
    /// returning the new [`CorpusDocId`] if updated or [`CorpusError::DocumentNotFound`].
    pub fn update_document(
        &mut self,
        doc_id: CorpusDocId,
        input: CorpusDocInput,
    ) -> Result<CorpusDocId, CorpusError> {
        let Some(old_meta) = self.sharded.get_meta(doc_id).cloned() else {
            return Err(CorpusError::DocumentNotFound(doc_id));
        };
        if !self.sharded.is_live(doc_id) {
            return Err(CorpusError::DocumentNotFound(doc_id));
        }

        // Remove old document from facets and tombstone it in its shard.
        self.facets.remove(&old_meta);
        if !old_meta.path.is_empty() && self.path_to_id.get(&old_meta.path) == Some(&doc_id) {
            self.path_to_id.remove(&old_meta.path);
        }
        self.sharded.delete_document(doc_id);

        // Index updated version cleanly under a fresh monotonic CorpusDocId so
        // delta-varint posting lists remain strictly append-monotonic until compact().
        let new_id = self.add_document(input);
        Ok(new_id)
    }

    /// Upserts a document keyed by `input.path`: if a live document already exists
    /// at that path, tombstones it before indexing the updated document.
    pub fn upsert_by_path(&mut self, input: CorpusDocInput) -> CorpusDocId {
        if !input.path.is_empty()
            && let Some(&existing_id) = self.path_to_id.get(&input.path)
            && self.sharded.is_live(existing_id)
            && let Ok(new_id) = self.update_document(existing_id, input.clone())
        {
            return new_id;
        }
        self.add_document(input)
    }

    /// Marks `doc_id` as deleted via O(1) tombstone bitset without touching posting blocks.
    /// Returns `true` if the document was live and is now deleted.
    pub fn delete_document(&mut self, doc_id: CorpusDocId) -> bool {
        let Some(old_meta) = self.sharded.get_meta(doc_id).cloned() else {
            return false;
        };
        if !self.sharded.delete_document(doc_id) {
            return false;
        }
        self.facets.remove(&old_meta);
        if !old_meta.path.is_empty() && self.path_to_id.get(&old_meta.path) == Some(&doc_id) {
            self.path_to_id.remove(&old_meta.path);
        }
        true
    }

    /// Deletes a live document by its indexed `path`, returning its tombstoned [`CorpusDocId`].
    pub fn delete_by_path(&mut self, path: &str) -> Option<CorpusDocId> {
        let doc_id = self.path_to_id.get(path).copied()?;
        if self.delete_document(doc_id) {
            Some(doc_id)
        } else {
            None
        }
    }

    /// Runs synchronous, background-free compaction across all shards, physically
    /// purging tombstoned doc IDs from posting lists, reclaiming empty terms,
    /// and rebuilding tight delta-varint blocks and BK-Trees.
    pub fn compact(&mut self) -> CompactionReport {
        let report = self.sharded.compact();
        self.facets.optimize();
        report
    }

    /// Looks up live document metadata by [`CorpusDocId`].
    #[inline]
    pub fn get_meta(&self, doc_id: CorpusDocId) -> Option<&CorpusDocMeta> {
        self.sharded.get_meta(doc_id)
    }

    /// Looks up stored text fields by [`CorpusDocId`].
    #[inline]
    pub fn get_stored_text(&self, doc_id: CorpusDocId) -> Option<&StoredDocText> {
        self.sharded.get_stored_text(doc_id)
    }

    /// Resolves a live document ID by its indexed path.
    #[inline]
    pub fn doc_id_by_path(&self, path: &str) -> Option<CorpusDocId> {
        let id = self.path_to_id.get(path).copied()?;
        self.sharded.is_live(id).then_some(id)
    }

    /// Returns a Roaring bitmap of all currently live document IDs across all shards.
    pub fn live_docs_bitmap(&self) -> RoaringBitSet {
        self.facets.all_live().clone()
    }

    /// Computes live corpus-wide statistics (including global field averages and memory metrics).
    pub fn stats(&self) -> CorpusStats {
        let mut stats = self.sharded.stats();
        stats.roaring_memory_bytes += self.facets.memory_bytes();
        stats
    }

    /// Returns corpus-wide fuzzy spelling suggestions across all shard BK-Trees
    /// using Hangul Jamo Myers bit-parallel edit distance.
    pub fn fuzzy_suggest(&self, term: &str, max_dist: usize, limit: usize) -> Vec<FuzzyMatch> {
        self.sharded.fuzzy_suggest(term, max_dist, limit)
    }

    /// Executes a structured [`CorpusSearchRequest`] using facet pushdown,
    /// global BM25F statistics, Block-Max WAND early-termination Top-K (or exhaustive),
    /// exact O(popcount) facet aggregations, and 2-sentence `<mark>` snippets.
    pub fn search(&self, req: &CorpusSearchRequest) -> CorpusSearchResponse {
        federated_hql::execute_search_request(self, req)
    }

    /// Parses, plans, and executes a federated multi-document HQL query string.
    pub fn query_hql(&self, hql: &str) -> Result<FederatedQueryResult, HqlError> {
        execute_corpus_hql(self, hql)
    }

    /// Parses and plans a federated HQL query and returns its cost-based [`FederatedExplainPlan`].
    pub fn explain_hql(&self, hql: &str) -> Result<FederatedExplainPlan, HqlError> {
        let ast = parse_corpus_hql(hql)?;
        let planner = CorpusQueryPlanner::new(self);
        Ok(planner.explain(&ast))
    }

    /// Serializes the entire corpus index (all shards, metadata, stored texts,
    /// positional delta-varint postings, tombstones) into deterministic `H2CI`
    /// binary format protected by an IEEE CRC-32 checksum.
    pub fn to_h2ci_bytes(&self) -> Vec<u8> {
        encode_corpus_h2ci(&self.sharded)
    }

    /// Validates an `H2CI` binary buffer header & CRC-32 without allocating.
    pub fn inspect_h2ci_header(bytes: &[u8]) -> Result<H2ciHeader, CorpusCodecError> {
        let view = H2ciZeroCopyView::parse(bytes)?;
        Ok(view.header())
    }

    /// Deserializes a [`CorpusIndex`] from an `H2CI` binary buffer and rebuilds
    /// the Roaring [`FacetIndex`] and path catalog cleanly.
    pub fn from_h2ci_bytes(bytes: &[u8]) -> Result<Self, CorpusCodecError> {
        Self::from_h2ci_bytes_with_config(bytes, CorpusConfig::default())
    }

    /// Deserializes a [`CorpusIndex`] from `H2CI` bytes using a custom [`CorpusConfig`].
    pub fn from_h2ci_bytes_with_config(
        bytes: &[u8],
        mut config: CorpusConfig,
    ) -> Result<Self, CorpusCodecError> {
        let sharded = decode_corpus_h2ci(bytes)?;
        config.shard_count = sharded.shard_count();
        let analyzer = KoreanAnalyzer::with_config(config.analyzer.clone());
        let mut facets = FacetIndex::new();
        let mut path_to_id = HashMap::new();

        for shard in sharded.shards() {
            for doc_id in shard.live_docs().iter() {
                if let Some(meta) = shard.get_meta(CorpusDocId(doc_id)) {
                    facets.insert(meta);
                    if !meta.path.is_empty() {
                        path_to_id.insert(meta.path.clone(), meta.doc_id);
                    }
                }
            }
        }
        facets.optimize();

        Ok(Self {
            config,
            analyzer,
            sharded,
            facets,
            path_to_id,
        })
    }
}

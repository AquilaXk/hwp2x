//! Long-Document & Multi-Chapter Book Composition Engine (`book_pro`, Wave 20).
//!
//! Modular architecture:
//! - [`toc_lists`]: Automatic Table of Contents (`차례`), List of Figures (`그림 차례`),
//!   List of Tables (`표 차례`), and List of Equations (`수식 차례`) generator with 1..=6
//!   outline hierarchy scanning, custom style mappings, dot/dash/underscore right-aligned
//!   leader lines, multi-column balanced TOC layouts, chapter-prefixed numbering (`2-14`),
//!   and hyperlink anchor bindings.
//! - [`back_index`]: Back-of-Book Index (`찾아보기` / `색인`) compiler supporting multi-level
//!   entries (`Primary:Secondary:Tertiary`), `See` / `See also` cross-references with cycle
//!   validation, exact Korean 가나다 14-chosung (`ㄱ..ㅎ`) + English `A–Z` + Symbol collation,
//!   consecutive page-range collapsing (`12, 13, 14, 15, 22` → `12–15, 22`), bold/italic
//!   main-definition emphasis, and 2/3-column balanced index pagination.
//! - [`xref_fixed_point`]: Deferred forward-reference & page-count fixed-point convergence
//!   solver resolving `PAGE`, `NUMPAGES`, `SECTIONPAGES`, `PAGEREF`, `REF`, and `TOC`/`INDEX`
//!   page-count shifts iteratively with dirty dependency-graph chapter skipping and an
//!   oscillation cycle detector.
//! - [`running_headers`]: Dynamic `StyleRef` running header/footer & dictionary guide-word
//!   engine (`FirstOnPage`, `LastOnPage`, `SearchFromBottom`, `SuppressOnChapterStart`),
//!   duplex odd/even asymmetric running heads, mirrored binding margins, and automatic
//!   chapter-opening blank-verso insertion (`StartOnRecto`).
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero unconditional `std::time`, `wasm32`-safe.

pub mod back_index;
pub mod running_headers;
pub mod toc_lists;
pub mod xref_fixed_point;

#[cfg(test)]
mod tests;

pub use back_index::{
    BackIndexConfig, BackOfBookIndexCompiler, CompiledIndex, CompiledIndexEntry,
    DoubleConsonantCollation, IndexColumn, IndexCrossRef, IndexDiagnostic, IndexGroupHeader,
    IndexLine, IndexLineKind, IndexLocatorSpan, IndexPage, IndexPageEmphasis, IndexSectionGroup,
    KOREAN_14_CHOSUNG, ParsedIndexSpec, RawIndexMark, ScriptGroupOrder, classify_index_group,
    collapse_page_locators, compare_index_terms, decompose_hangul_syllable,
    korean_14_chosung_bucket, parse_index_entry_spec,
};
pub use running_headers::{
    BlankPageBehavior, BookMetadataContext, ChapterStartPolicy, DictionaryGuideWordConfig,
    DictionaryGuideWordPair, DuplexPageSide, DuplexRunningHeaderConfig, HeaderCaseTransform,
    HeaderFooterTemplate, HeaderFooterToken, PageRunningInput, PageStyleEntry, ResolvedChromeBand,
    ResolvedPageRunningChrome, RunningHeaderEngine, RunningHeaderOutput, StyleRefDisplayMode,
    StyleRefQuery, StyleRefSearchMode, insert_chapter_opening_blank_pages,
    resolve_dictionary_guide_words, resolve_style_ref, style_ref_name_matches,
};
pub use toc_lists::{
    BookCaptionItem, BookHeadingItem, BookListKind, CaptionKind, ChapterPrefixFormat,
    ComputedLeaderRun, CustomOutlineStyleRule, GeneratedListColumn, GeneratedListDocument,
    GeneratedListEntry, GeneratedListPage, LeaderStyle, MAX_OUTLINE_LEVEL, PlacedListEntry,
    TocColumnLayout, TocHyperlink, TocLevelStyle, TocListConfig, TocListGenerator,
    compute_leader_run, estimate_text_width_px, extract_captions_from_document,
    extract_headings_from_document, infer_outline_level_from_style_name, parse_caption_text,
};
pub use xref_fixed_point::{
    AnchorKind, AnchorRecord, AnchorTable, BookFieldKind, ChapterDependencyNode, ChapterFieldUsage,
    ChapterPassAction, ChapterTypesetContext, ChapterTypesetOutput, ConvergenceStatus,
    DEFAULT_MAX_FIXED_POINT_ITERATIONS, DependencyGraph, FixedPointChapterSpec, FixedPointConfig,
    FixedPointSolution, FixedPointSolver, OscillationCycle, PassTelemetry, RefDisplayMode,
};

use crate::model::{Document, HeadingKind, InlineControl, NumberFormat};
use crate::paint::{BookmarkNode, fnv1a_64};
use crate::renderer::layout_v2::cross_ref::CrossRefTable;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const SYNTH_TITLE_CHAPTER_ID: &str = "__front_title";
const SYNTH_TOC_CHAPTER_ID: &str = "__front_toc";
const SYNTH_LOF_CHAPTER_ID: &str = "__front_lof";
const SYNTH_LOT_CHAPTER_ID: &str = "__front_lot";
const SYNTH_LOE_CHAPTER_ID: &str = "__front_loe";
const SYNTH_INDEX_CHAPTER_ID: &str = "__back_index";

/// Primary language / publishing locale of a [`BookProject`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BookLocale {
    /// Korean publishing conventions (`차례`, `그림 차례`, `표 차례`, `찾아보기`, `ㄱ..ㅎ` first).
    #[default]
    Korean,
    /// English publishing conventions (`Table of Contents`, `List of Figures`, `Index`, `A–Z` first).
    English,
    /// Bilingual Korean + English technical publication.
    Bilingual,
}

impl BookLocale {
    /// Returns `true` when Korean labels and Korean-first collation should be preferred.
    pub const fn prefers_korean(self) -> bool {
        matches!(self, Self::Korean | Self::Bilingual)
    }
}

/// Structural division of a [`BookChapter`] within the book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChapterRole {
    /// Front matter (preface, foreword, TOC, LOF, LOT — often lowercase Roman `i, ii, iii`).
    FrontMatter,
    /// Main body chapter (`1, 2, 3, ...`).
    #[default]
    Body,
    /// Appendix (`A, B, C` or `부록 A`).
    Appendix,
    /// Back matter (bibliography, glossary, back-of-book index, colophon).
    BackMatter,
}

/// Declarative content block inside a [`BookChapter`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BookBlock {
    /// Outline heading (`level 1..=6`), registered as a TOC candidate, anchor, and `StyleRef` entry.
    Heading {
        level: u8,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style_name: Option<String>,
        #[serde(default)]
        suppress_from_toc: bool,
    },
    /// Body paragraph with text and estimated line count (`0` = auto-estimate from text length).
    Paragraph {
        text: String,
        #[serde(default)]
        estimated_lines: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_id: Option<String>,
    },
    /// Figure, Table, Equation, or Listing caption tracked for LOF/LOT/LOE and `REF`/`PAGEREF`.
    Caption {
        kind: CaptionKind,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label_override: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sequence_override: Option<u32>,
        /// Optional vertical height of the associated figure/table/equation float box (px).
        #[serde(default)]
        object_height_px: f64,
    },
    /// Dictionary headword entry for lexicon guide-word generation (`StyleRef` / `DictionaryRange`).
    DictionaryEntry {
        headword: String,
        definition: String,
        #[serde(default)]
        estimated_lines: usize,
        #[serde(default)]
        column_index: usize,
    },
    /// Inline index mark anchored to the current page position inside the chapter.
    IndexMark {
        /// Colon-delimited spec (`"Primary:Secondary:Tertiary"`) or plain primary term.
        spec: String,
        #[serde(default)]
        emphasis: IndexPageEmphasis,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sort_key_override: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cross_ref: Option<IndexCrossRef>,
    },
    /// Dynamic cross-reference or pagination field (`PAGE`, `NUMPAGES`, `PAGEREF`, `REF`).
    DynamicField {
        field_id: String,
        kind: BookFieldKind,
    },
    /// Explicit hard page break inside the chapter.
    PageBreak,
}

/// One chapter or division inside a [`BookProject`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookChapter {
    /// Stable chapter identifier (e.g., `"ch-1"`, `"app-a"`).
    pub id: String,
    /// Display chapter number prefix (e.g., `"1"`, `"2"`, `"A"`).
    pub chapter_label: String,
    /// Full chapter title.
    pub title: String,
    /// Optional concise running-header title (defaults to `title` when empty).
    #[serde(default)]
    pub short_title: String,
    /// Structural role (`FrontMatter`, `Body`, `Appendix`, `BackMatter`).
    #[serde(default)]
    pub role: ChapterRole,
    /// Optional per-chapter start parity override (`StartOnRecto`, `AnyPage`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_policy: Option<ChapterStartPolicy>,
    /// Optional page numbering format override (`LowerRoman`, `Digit`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_number_format: Option<NumberFormat>,
    /// Optional display page number restart (e.g., `Some(1)` on Chapter 1 after Roman front matter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_page_number: Option<u32>,
    /// Ordered sequence of content blocks in this chapter.
    #[serde(default)]
    pub blocks: Vec<BookBlock>,
    /// Additional chapter-level index marks with explicit local page offsets (0-based).
    #[serde(default)]
    pub extra_index_marks: Vec<(usize, RawIndexMark)>,
    /// Additional explicit dynamic field usages.
    #[serde(default)]
    pub extra_fields: Vec<ChapterFieldUsage>,
}

impl BookChapter {
    /// Construct a new body chapter with sensible defaults.
    pub fn new(
        id: impl Into<String>,
        chapter_label: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        let title_str = title.into();
        Self {
            id: id.into(),
            chapter_label: chapter_label.into(),
            short_title: title_str.clone(),
            title: title_str,
            role: ChapterRole::Body,
            start_policy: None,
            page_number_format: None,
            restart_page_number: None,
            blocks: Vec::new(),
            extra_index_marks: Vec::new(),
            extra_fields: Vec::new(),
        }
    }

    /// Push a [`BookBlock`] onto this chapter and return `&mut Self` for chaining.
    pub fn push_block(&mut self, block: BookBlock) -> &mut Self {
        self.blocks.push(block);
        self
    }

    /// Compute a deterministic 64-bit FNV-1a fingerprint over this chapter's content and metadata.
    pub fn content_fingerprint(&self) -> u64 {
        let serialized = serde_json::to_vec(self).unwrap_or_default();
        fnv1a_64(&serialized)
    }
}

/// Top-level multi-chapter book manuscript specification fed into [`BookComposerPro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookProject {
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub isbn: String,
    #[serde(default)]
    pub locale: BookLocale,
    /// Include an automatically generated opening title page (`__front_title`).
    #[serde(default)]
    pub include_title_page: bool,
    /// Generate Table of Contents (`차례`) in front matter.
    #[serde(default = "default_true")]
    pub include_toc: bool,
    /// Generate List of Figures (`그림 차례`) in front matter when figures exist.
    #[serde(default)]
    pub include_lof: bool,
    /// Generate List of Tables (`표 차례`) in front matter when tables exist.
    #[serde(default)]
    pub include_lot: bool,
    /// Generate List of Equations (`수식 차례`) in front matter when equations exist.
    #[serde(default)]
    pub include_loe: bool,
    /// Generate Back-of-Book Index (`찾아보기`) in back matter when index marks exist.
    #[serde(default)]
    pub include_back_index: bool,
    /// Restart body page numbering at `1` on the first `Body` chapter after `FrontMatter`.
    #[serde(default)]
    pub restart_body_numbering_at_one: bool,
    /// Ordered book chapters (front matter, body chapters, appendices, back matter).
    pub chapters: Vec<BookChapter>,
    /// Standalone index entries (e.g., pure `See` redirects not tied to a specific paragraph).
    #[serde(default)]
    pub standalone_index_marks: Vec<RawIndexMark>,
}

const fn default_true() -> bool {
    true
}

impl Default for BookProject {
    fn default() -> Self {
        Self::new("Untitled Book")
    }
}

impl BookProject {
    /// Create a new [`BookProject`] with the given book title.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: String::new(),
            authors: Vec::new(),
            publisher: String::new(),
            isbn: String::new(),
            locale: BookLocale::Korean,
            include_title_page: false,
            include_toc: true,
            include_lof: false,
            include_lot: false,
            include_loe: false,
            include_back_index: false,
            restart_body_numbering_at_one: false,
            chapters: Vec::new(),
            standalone_index_marks: Vec::new(),
        }
    }

    /// Add a chapter to the project.
    pub fn add_chapter(&mut self, chapter: BookChapter) -> &mut Self {
        self.chapters.push(chapter);
        self
    }

    /// Joined display author string.
    pub fn author_line(&self) -> String {
        self.authors.join(", ")
    }
}

/// Unified configuration controlling every subsystem inside [`BookComposerPro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookCompositionConfig {
    /// Physical page width in CSS pixels (A4 default: `793.7 px`).
    pub page_width_px: f64,
    /// Physical page height in CSS pixels (A4 default: `1122.5 px`).
    pub page_height_px: f64,
    /// Active content box rectangle inside each physical page.
    pub content_rect: RectPx,
    /// Default body line height (px) for estimating chapter pagination.
    pub default_line_height_px: f64,
    /// Default vertical spacing after body paragraphs (px).
    pub default_paragraph_spacing_px: f64,
    /// Default vertical height allocated per heading block (px).
    pub heading_height_px: f64,
    /// Default vertical height allocated per caption line (px).
    pub caption_height_px: f64,
    /// Average characters per body line used when `Paragraph.estimated_lines == 0`.
    pub chars_per_line_estimate: usize,
    /// Numbering format for `FrontMatter` chapters/lists (default `LowerRoman`: `i, ii, iii`).
    pub front_matter_numbering: NumberFormat,
    /// Numbering format for `Body` chapters (default `Digit`: `1, 2, 3`).
    pub body_numbering: NumberFormat,
    /// Numbering format for `Appendix` chapters (default `Digit`).
    pub appendix_numbering: NumberFormat,
    /// Table of Contents (`차례`) generator config.
    pub toc_config: TocListConfig,
    /// List of Figures (`그림 차례`) generator config.
    pub lof_config: TocListConfig,
    /// List of Tables (`표 차례`) generator config.
    pub lot_config: TocListConfig,
    /// List of Equations (`수식 차례`) generator config.
    pub loe_config: TocListConfig,
    /// Back-of-Book Index (`찾아보기`) compiler config.
    pub index_config: BackIndexConfig,
    /// Cross-reference fixed-point solver config.
    pub xref_config: FixedPointConfig,
    /// Duplex running header / `StyleRef` / blank-verso config.
    pub running_header_config: DuplexRunningHeaderConfig,
}

impl Default for BookCompositionConfig {
    fn default() -> Self {
        Self::a4_korean_book()
    }
}

impl BookCompositionConfig {
    /// Standard Hancom A4 Korean duplex technical book configuration.
    pub fn a4_korean_book() -> Self {
        Self {
            page_width_px: 793.7,
            page_height_px: 1122.5,
            content_rect: RectPx {
                x: 75.6,
                y: 75.6,
                width: 642.5,
                height: 971.3,
            },
            default_line_height_px: 20.0,
            default_paragraph_spacing_px: 8.0,
            heading_height_px: 34.0,
            caption_height_px: 22.0,
            chars_per_line_estimate: 42,
            front_matter_numbering: NumberFormat::LowerRoman,
            body_numbering: NumberFormat::Digit,
            appendix_numbering: NumberFormat::Digit,
            toc_config: TocListConfig::default_toc(),
            lof_config: TocListConfig::default_lof(),
            lot_config: TocListConfig::default_lot(),
            loe_config: TocListConfig::default_loe(),
            index_config: BackIndexConfig::korean_two_column(),
            xref_config: FixedPointConfig::default(),
            running_header_config: DuplexRunningHeaderConfig::classic_duplex_book(),
        }
    }

    /// Standard English US-Letter duplex academic book configuration.
    pub fn letter_english_book() -> Self {
        let content_rect = RectPx {
            x: 96.0,
            y: 96.0,
            width: 624.0,
            height: 864.0,
        };
        let mut toc = TocListConfig::for_kind(BookListKind::TableOfContents, "Table of Contents");
        toc.page_width_px = 816.0;
        toc.page_height_px = 1056.0;
        toc.content_rect = content_rect;
        let mut lof = TocListConfig::for_kind(BookListKind::ListOfFigures, "List of Figures");
        lof.page_width_px = 816.0;
        lof.page_height_px = 1056.0;
        lof.content_rect = content_rect;
        let mut lot = TocListConfig::for_kind(BookListKind::ListOfTables, "List of Tables");
        lot.page_width_px = 816.0;
        lot.page_height_px = 1056.0;
        lot.content_rect = content_rect;
        let mut loe = TocListConfig::for_kind(BookListKind::ListOfEquations, "List of Equations");
        loe.page_width_px = 816.0;
        loe.page_height_px = 1056.0;
        loe.content_rect = content_rect;

        let mut idx = BackIndexConfig::three_column("Index", false);
        idx.columns = 2;
        idx.page_width_px = 816.0;
        idx.page_height_px = 1056.0;
        idx.content_rect = content_rect;

        let xref = FixedPointConfig {
            korean_locale: false,
            ..FixedPointConfig::default()
        };

        Self {
            page_width_px: 816.0,
            page_height_px: 1056.0,
            content_rect,
            default_line_height_px: 18.0,
            default_paragraph_spacing_px: 6.0,
            heading_height_px: 30.0,
            caption_height_px: 20.0,
            chars_per_line_estimate: 68,
            front_matter_numbering: NumberFormat::LowerRoman,
            body_numbering: NumberFormat::Digit,
            appendix_numbering: NumberFormat::Digit,
            toc_config: toc,
            lof_config: lof,
            lot_config: lot,
            loe_config: loe,
            index_config: idx,
            xref_config: xref,
            running_header_config: DuplexRunningHeaderConfig::classic_duplex_book(),
        }
    }
}

/// Per-chapter physical & logical page range reported in [`BookLayoutSummary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterPageRange {
    pub chapter_id: String,
    pub title: String,
    pub role: ChapterRole,
    /// 0-based first physical page index of chapter content.
    pub start_global_page_index: usize,
    /// 0-based last physical page index of chapter content (inclusive).
    pub end_global_page_index: usize,
    /// Formatted first display page string.
    pub start_display_page: String,
    /// Formatted last display page string.
    pub end_display_page: String,
    /// Number of content pages in this chapter.
    pub page_count: u32,
    /// Whether an automatic blank verso page was inserted immediately before this chapter.
    pub had_leading_blank_verso: bool,
}

/// Classification of a composed physical page inside [`BookComposedResult`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ComposedPageKind {
    TitlePage,
    TableOfContents,
    ListOfFigures,
    ListOfTables,
    ListOfEquations,
    ChapterContent,
    BlankVerso,
    BackIndex,
}

/// One physical page in the final composed book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposedBookPage {
    pub physical_page_index: usize,
    pub physical_page_number: u32,
    pub display_page: String,
    pub chapter_id: String,
    pub role: ChapterRole,
    pub kind: ComposedPageKind,
    pub running_chrome: ResolvedPageRunningChrome,
    pub block_count: usize,
    pub anchor_ids: Vec<String>,
}

/// High-level telemetry & layout summary produced by [`BookComposerPro::compose`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookLayoutSummary {
    pub total_physical_pages: usize,
    pub front_matter_pages: usize,
    pub body_pages: usize,
    pub appendix_pages: usize,
    pub back_matter_pages: usize,
    pub blank_versos_inserted: usize,
    pub chapter_ranges: Vec<ChapterPageRange>,
    pub toc_entry_count: usize,
    pub toc_page_count: usize,
    pub lof_entry_count: usize,
    pub lof_page_count: usize,
    pub lot_entry_count: usize,
    pub lot_page_count: usize,
    pub loe_entry_count: usize,
    pub loe_page_count: usize,
    pub index_primary_entries: usize,
    pub index_group_count: usize,
    pub index_page_count: usize,
    pub convergence_status: ConvergenceStatus,
    pub convergence_iterations: usize,
    pub retypeset_chapter_passes: usize,
    pub skipped_chapter_passes: usize,
    pub offset_shifted_chapter_passes: usize,
    pub unresolved_ref_count: usize,
    pub suppressed_header_pages: usize,
    pub index_diagnostics_count: usize,
    pub content_fingerprint: u64,
}

/// Complete output artifact of [`BookComposerPro::compose`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookComposedResult {
    pub pages: Vec<ComposedBookPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toc: Option<GeneratedListDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lof: Option<GeneratedListDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lot: Option<GeneratedListDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loe: Option<GeneratedListDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back_index: Option<CompiledIndex>,
    pub fixed_point: FixedPointSolution,
    pub running_headers: RunningHeaderOutput,
    pub pdf_bookmarks: Vec<BookmarkNode>,
    pub legacy_cross_ref_table: CrossRefTable,
    pub summary: BookLayoutSummary,
}

/// Per-chapter simulated block pagination snapshot produced while laying out a user [`BookChapter`].
#[derive(Debug, Clone)]
struct LaidOutChapterData {
    page_count: u32,
    blocks_per_page: Vec<usize>,
    anchors_per_page: Vec<Vec<String>>,
    style_entries_per_page: Vec<Vec<PageStyleEntry>>,
    headings: Vec<BookHeadingItem>,
    captions: Vec<BookCaptionItem>,
    index_marks: Vec<RawIndexMark>,
    anchors: Vec<AnchorRecord>,
}

/// Unified Long-Document & Multi-Chapter Book Composition Engine.
#[derive(Debug, Clone)]
pub struct BookComposerPro {
    config: BookCompositionConfig,
    solver: FixedPointSolver,
    last_graph: DependencyGraph,
}

impl Default for BookComposerPro {
    fn default() -> Self {
        Self::new(BookCompositionConfig::default())
    }
}

impl BookComposerPro {
    /// Construct a new [`BookComposerPro`] with the specified [`BookCompositionConfig`].
    pub fn new(config: BookCompositionConfig) -> Self {
        let solver = FixedPointSolver::new(config.xref_config.clone());
        Self {
            config,
            solver,
            last_graph: DependencyGraph::default(),
        }
    }

    /// Borrow the active composition configuration.
    pub fn config(&self) -> &BookCompositionConfig {
        &self.config
    }

    /// Mutable access to the composition configuration (also syncs `xref_config` to the solver).
    pub fn config_mut(&mut self) -> &mut BookCompositionConfig {
        &mut self.config
    }

    /// Clear cached chapter passes so the next [`Self::compose`] runs a cold pass from scratch.
    pub fn clear_cache(&mut self) {
        self.solver.clear_cache();
    }

    /// Compose an entire multi-chapter [`BookProject`] to fixed-point convergence, generating
    /// TOC/LOF/LOT/LOE, back-of-book index, resolved cross-references, duplex `StyleRef` running
    /// headers, automatic blank versos, PDF bookmarks, and [`BookLayoutSummary`].
    pub fn compose(&mut self, project: &BookProject) -> BookComposedResult {
        self.compose_internal(project, None)
    }

    /// Incrementally re-compose `project` after editing only `edited_chapter_ids`, skipping
    /// untouched independent chapters via the dirty dependency graph.
    pub fn recompose_incremental(
        &mut self,
        project: &BookProject,
        edited_chapter_ids: &[String],
    ) -> BookComposedResult {
        self.solver
            .invalidate_chapters(edited_chapter_ids, &self.last_graph);
        let seeds: BTreeSet<String> = edited_chapter_ids.iter().cloned().collect();
        self.compose_internal(project, Some(&seeds))
    }

    /// Convert a canonical [`crate::model::Document`] into a [`BookProject`] and compose it.
    pub fn compose_from_document(&mut self, doc: &Document) -> BookComposedResult {
        let project = book_project_from_document(doc, &self.config.toc_config.custom_style_rules);
        self.compose(&project)
    }

    fn compose_internal(
        &mut self,
        project: &BookProject,
        seed_dirty: Option<&BTreeSet<String>>,
    ) -> BookComposedResult {
        let prefer_korean = project.locale.prefers_korean();
        let chapter_map: BTreeMap<String, &BookChapter> =
            project.chapters.iter().map(|c| (c.id.clone(), c)).collect();

        // Build ordered pipeline of synthetic front-matter, user chapters, and synthetic back-matter.
        let pipeline_specs = self.build_pipeline_specs(project);

        // Pre-populate per-chapter layout collectors updated dynamically during fixed-point passes.
        let mut latest_chapter_layouts: BTreeMap<String, LaidOutChapterData> = BTreeMap::new();
        let mut latest_headings_by_ch: BTreeMap<String, Vec<BookHeadingItem>> = BTreeMap::new();
        let mut latest_captions_by_ch: BTreeMap<String, Vec<BookCaptionItem>> = BTreeMap::new();
        let mut latest_marks_by_ch: BTreeMap<String, Vec<RawIndexMark>> = BTreeMap::new();
        let chapter_order_ids: Vec<String> =
            project.chapters.iter().map(|c| c.id.clone()).collect();

        let toc_gen = TocListGenerator::new(self.config.toc_config.clone());
        let lof_gen = TocListGenerator::new(self.config.lof_config.clone());
        let lot_gen = TocListGenerator::new(self.config.lot_config.clone());
        let loe_gen = TocListGenerator::new(self.config.loe_config.clone());
        let idx_compiler = BackOfBookIndexCompiler::new(self.config.index_config.clone());
        let config_snapshot = self.config.clone();
        let standalone_marks = project.standalone_index_marks.clone();

        let fp_solution = self.solver.solve(&pipeline_specs, seed_dirty, |spec, ctx| {
            match spec.chapter_id.as_str() {
                SYNTH_TITLE_CHAPTER_ID => ChapterTypesetOutput {
                    page_count: 1,
                    anchors: vec![AnchorRecord {
                        anchor_id: "book-title".to_string(),
                        kind: AnchorKind::ChapterStart,
                        chapter_id: spec.chapter_id.clone(),
                        local_page_offset: 0,
                        global_page_index: ctx.start_global_page_index,
                        display_page_number: ctx.start_display_page,
                        display_page_text: spec
                            .page_number_format
                            .format_number(ctx.start_display_page, None),
                        label: String::new(),
                        number_text: String::new(),
                        title: project.title.clone(),
                        y_px: 0.0,
                    }],
                    updated_list_kind: None,
                    is_index_chapter: false,
                },
                SYNTH_TOC_CHAPTER_ID => {
                    let all_headings =
                        collect_ordered_headings(&chapter_order_ids, &latest_headings_by_ch);
                    let pages = if all_headings.is_empty() {
                        1u32
                    } else {
                        toc_gen.generate_toc(&all_headings).page_count.max(1) as u32
                    };
                    ChapterTypesetOutput {
                        page_count: pages,
                        anchors: vec![make_list_anchor(
                            "toc-start",
                            &spec.chapter_id,
                            &config_snapshot.toc_config.title,
                            ctx,
                            spec.page_number_format,
                        )],
                        updated_list_kind: Some(BookListKind::TableOfContents),
                        is_index_chapter: false,
                    }
                }
                SYNTH_LOF_CHAPTER_ID => {
                    let all_caps =
                        collect_ordered_captions(&chapter_order_ids, &latest_captions_by_ch);
                    let doc = lof_gen.generate_caption_list(
                        &all_caps,
                        &CaptionKind::Figure,
                        prefer_korean,
                    );
                    let pages = doc.page_count as u32;
                    ChapterTypesetOutput {
                        page_count: pages,
                        anchors: if pages > 0 {
                            vec![make_list_anchor(
                                "lof-start",
                                &spec.chapter_id,
                                &config_snapshot.lof_config.title,
                                ctx,
                                spec.page_number_format,
                            )]
                        } else {
                            Vec::new()
                        },
                        updated_list_kind: Some(BookListKind::ListOfFigures),
                        is_index_chapter: false,
                    }
                }
                SYNTH_LOT_CHAPTER_ID => {
                    let all_caps =
                        collect_ordered_captions(&chapter_order_ids, &latest_captions_by_ch);
                    let doc = lot_gen.generate_caption_list(
                        &all_caps,
                        &CaptionKind::Table,
                        prefer_korean,
                    );
                    let pages = doc.page_count as u32;
                    ChapterTypesetOutput {
                        page_count: pages,
                        anchors: if pages > 0 {
                            vec![make_list_anchor(
                                "lot-start",
                                &spec.chapter_id,
                                &config_snapshot.lot_config.title,
                                ctx,
                                spec.page_number_format,
                            )]
                        } else {
                            Vec::new()
                        },
                        updated_list_kind: Some(BookListKind::ListOfTables),
                        is_index_chapter: false,
                    }
                }
                SYNTH_LOE_CHAPTER_ID => {
                    let all_caps =
                        collect_ordered_captions(&chapter_order_ids, &latest_captions_by_ch);
                    let doc = loe_gen.generate_caption_list(
                        &all_caps,
                        &CaptionKind::Equation,
                        prefer_korean,
                    );
                    let pages = doc.page_count as u32;
                    ChapterTypesetOutput {
                        page_count: pages,
                        anchors: if pages > 0 {
                            vec![make_list_anchor(
                                "loe-start",
                                &spec.chapter_id,
                                &config_snapshot.loe_config.title,
                                ctx,
                                spec.page_number_format,
                            )]
                        } else {
                            Vec::new()
                        },
                        updated_list_kind: Some(BookListKind::ListOfEquations),
                        is_index_chapter: false,
                    }
                }
                SYNTH_INDEX_CHAPTER_ID => {
                    let all_marks = collect_ordered_index_marks(
                        &chapter_order_ids,
                        &latest_marks_by_ch,
                        &standalone_marks,
                    );
                    let pages = if all_marks.is_empty() {
                        0u32
                    } else {
                        idx_compiler.compile(&all_marks).page_count as u32
                    };
                    ChapterTypesetOutput {
                        page_count: pages,
                        anchors: if pages > 0 {
                            vec![make_list_anchor(
                                "index-start",
                                &spec.chapter_id,
                                &config_snapshot.index_config.title,
                                ctx,
                                spec.page_number_format,
                            )]
                        } else {
                            Vec::new()
                        },
                        updated_list_kind: None,
                        is_index_chapter: true,
                    }
                }
                other_id => {
                    if let Some(&chapter) = chapter_map.get(other_id) {
                        let laid = layout_user_chapter(
                            chapter,
                            &config_snapshot,
                            ctx.start_global_page_index,
                            ctx.start_display_page,
                            spec.page_number_format,
                            prefer_korean,
                        );
                        let out = ChapterTypesetOutput {
                            page_count: laid.page_count,
                            anchors: laid.anchors.clone(),
                            updated_list_kind: None,
                            is_index_chapter: false,
                        };
                        latest_headings_by_ch.insert(chapter.id.clone(), laid.headings.clone());
                        latest_captions_by_ch.insert(chapter.id.clone(), laid.captions.clone());
                        latest_marks_by_ch.insert(chapter.id.clone(), laid.index_marks.clone());
                        latest_chapter_layouts.insert(chapter.id.clone(), laid);
                        out
                    } else {
                        ChapterTypesetOutput {
                            page_count: 1,
                            anchors: Vec::new(),
                            updated_list_kind: None,
                            is_index_chapter: false,
                        }
                    }
                }
            }
        });

        self.last_graph = fp_solution.dependency_graph.clone();

        // Re-stamp converged start pages onto every user chapter (important for chapters that
        // were skipped/offset-shifted on the winning pass) so TOC, LOF, LOT, LOE, and Index
        // reflect the exact converged physical & display page numbers!
        let mut converged_headings: Vec<BookHeadingItem> = Vec::new();
        let mut converged_captions: Vec<BookCaptionItem> = Vec::new();
        let mut converged_index_marks: Vec<RawIndexMark> = Vec::new();
        let mut final_chapter_layouts: BTreeMap<String, LaidOutChapterData> = BTreeMap::new();

        // Reconstruct physical starting page index per pipeline spec in the converged solution.
        let mut spec_start_global: BTreeMap<String, usize> = BTreeMap::new();
        let mut spec_start_display: BTreeMap<String, u32> = BTreeMap::new();
        let mut g_cursor = 0usize;
        let mut d_cursor = 1u32;

        for spec in &pipeline_specs {
            if fp_solution
                .blank_verso_before_chapters
                .contains(&spec.chapter_id)
            {
                g_cursor += 1;
                if spec.restart_page_number.is_none() {
                    d_cursor += 1;
                }
            }
            let start_d = spec.restart_page_number.unwrap_or(d_cursor).max(1);
            spec_start_global.insert(spec.chapter_id.clone(), g_cursor);
            spec_start_display.insert(spec.chapter_id.clone(), start_d);

            let pc = fp_solution
                .chapter_outputs
                .get(&spec.chapter_id)
                .map(|o| o.page_count)
                .unwrap_or(0);
            g_cursor += pc as usize;
            d_cursor = start_d.saturating_add(pc);
        }

        for chapter in &project.chapters {
            let start_g = spec_start_global.get(&chapter.id).copied().unwrap_or(0);
            let start_d = spec_start_display.get(&chapter.id).copied().unwrap_or(1);
            let fmt = self.effective_chapter_number_format(chapter);
            let laid =
                layout_user_chapter(chapter, &self.config, start_g, start_d, fmt, prefer_korean);
            converged_headings.extend(laid.headings.clone());
            converged_captions.extend(laid.captions.clone());
            converged_index_marks.extend(laid.index_marks.clone());
            final_chapter_layouts.insert(chapter.id.clone(), laid);
        }
        converged_index_marks.extend(project.standalone_index_marks.clone());

        // Generate finalized TOC, LOF, LOT, LOE, and Back-of-Book Index from converged pages.
        let toc = if project.include_toc {
            Some(toc_gen.generate_toc(&converged_headings))
        } else {
            None
        };
        let lof = if project.include_lof {
            let doc = lof_gen.generate_caption_list(
                &converged_captions,
                &CaptionKind::Figure,
                prefer_korean,
            );
            if doc.entries.is_empty() {
                None
            } else {
                Some(doc)
            }
        } else {
            None
        };
        let lot = if project.include_lot {
            let doc = lot_gen.generate_caption_list(
                &converged_captions,
                &CaptionKind::Table,
                prefer_korean,
            );
            if doc.entries.is_empty() {
                None
            } else {
                Some(doc)
            }
        } else {
            None
        };
        let loe = if project.include_loe {
            let doc = loe_gen.generate_caption_list(
                &converged_captions,
                &CaptionKind::Equation,
                prefer_korean,
            );
            if doc.entries.is_empty() {
                None
            } else {
                Some(doc)
            }
        } else {
            None
        };
        let back_index = if project.include_back_index && !converged_index_marks.is_empty() {
            Some(idx_compiler.compile(&converged_index_marks))
        } else {
            None
        };

        // Assemble physical pages + PageRunningInput vector (preserving blank versos).
        let mut running_inputs: Vec<PageRunningInput> = Vec::new();
        let mut page_meta: Vec<(ChapterRole, ComposedPageKind, usize, Vec<String>)> = Vec::new();
        let mut chapter_ranges: Vec<ChapterPageRange> = Vec::new();

        for spec in &pipeline_specs {
            let pc = fp_solution
                .chapter_outputs
                .get(&spec.chapter_id)
                .map(|o| o.page_count)
                .unwrap_or(0);
            if pc == 0 {
                continue;
            }

            let had_blank = fp_solution
                .blank_verso_before_chapters
                .contains(&spec.chapter_id);
            if had_blank {
                let blank_idx = running_inputs.len();
                let prev_ch = running_inputs
                    .last()
                    .map(|p| p.chapter_id.clone())
                    .unwrap_or_else(|| spec.chapter_id.clone());
                running_inputs.push(PageRunningInput {
                    physical_page_index: blank_idx,
                    display_page: String::new(),
                    chapter_id: prev_ch,
                    chapter_number: String::new(),
                    chapter_title: String::new(),
                    chapter_short_title: String::new(),
                    section_pages: 1,
                    is_chapter_start: false,
                    is_blank_inserted: true,
                    chapter_start_policy_override: None,
                    style_entries: Vec::new(),
                });
                page_meta.push((
                    ChapterRole::Body,
                    ComposedPageKind::BlankVerso,
                    0,
                    Vec::new(),
                ));
            }

            let start_g = running_inputs.len();
            let start_d = spec_start_display
                .get(&spec.chapter_id)
                .copied()
                .unwrap_or(1);
            let (role, page_kind, short_title) = classify_pipeline_chapter(spec, &chapter_map);

            let mut first_disp = String::new();
            let mut last_disp = String::new();

            for local_p in 0..(pc as usize) {
                let phys_idx = running_inputs.len();
                let disp_num = start_d.saturating_add(local_p as u32);
                let disp_str = spec.page_number_format.format_number(disp_num.max(1), None);
                if local_p == 0 {
                    first_disp = disp_str.clone();
                }
                last_disp = disp_str.clone();

                let (block_count, anchors_here, style_entries) =
                    if let Some(laid) = final_chapter_layouts.get(&spec.chapter_id) {
                        (
                            laid.blocks_per_page.get(local_p).copied().unwrap_or(0),
                            laid.anchors_per_page
                                .get(local_p)
                                .cloned()
                                .unwrap_or_default(),
                            laid.style_entries_per_page
                                .get(local_p)
                                .cloned()
                                .unwrap_or_default(),
                        )
                    } else {
                        (1, Vec::new(), Vec::new())
                    };

                running_inputs.push(PageRunningInput {
                    physical_page_index: phys_idx,
                    display_page: disp_str,
                    chapter_id: spec.chapter_id.clone(),
                    chapter_number: spec.chapter_label.clone(),
                    chapter_title: spec.chapter_title.clone(),
                    chapter_short_title: short_title.clone(),
                    section_pages: pc,
                    is_chapter_start: local_p == 0,
                    is_blank_inserted: false,
                    chapter_start_policy_override: None,
                    style_entries,
                });
                page_meta.push((role, page_kind, block_count, anchors_here));
            }

            chapter_ranges.push(ChapterPageRange {
                chapter_id: spec.chapter_id.clone(),
                title: spec.chapter_title.clone(),
                role,
                start_global_page_index: start_g,
                end_global_page_index: start_g + (pc as usize).saturating_sub(1),
                start_display_page: first_disp,
                end_display_page: last_disp,
                page_count: pc,
                had_leading_blank_verso: had_blank,
            });
        }

        // Resolve duplex StyleRef running headers & footers (blank versos already inserted above!).
        let rh_engine = RunningHeaderEngine::new(self.config.running_header_config.clone());
        let book_meta = BookMetadataContext {
            book_title: project.title.clone(),
            book_author: project.author_line(),
            total_pages: (running_inputs.len() as u32).max(1),
        };
        let running_headers = rh_engine.resolve_all(&running_inputs, &book_meta, false);

        // Assemble final ComposedBookPage sequence & tally role page counts.
        let mut pages = Vec::with_capacity(running_headers.pages.len());
        let mut front_matter_pages = 0usize;
        let mut body_pages = 0usize;
        let mut appendix_pages = 0usize;
        let mut back_matter_pages = 0usize;

        for (chrome, (role, kind, block_count, anchor_ids)) in
            running_headers.pages.iter().zip(page_meta)
        {
            match role {
                ChapterRole::FrontMatter => front_matter_pages += 1,
                ChapterRole::Body => body_pages += 1,
                ChapterRole::Appendix => appendix_pages += 1,
                ChapterRole::BackMatter => back_matter_pages += 1,
            }
            pages.push(ComposedBookPage {
                physical_page_index: chrome.physical_page_index,
                physical_page_number: chrome.physical_page_number,
                display_page: chrome.display_page.clone(),
                chapter_id: chrome.chapter_id.clone(),
                role,
                kind,
                running_chrome: chrome.clone(),
                block_count,
                anchor_ids,
            });
        }

        // Build PDF BookmarkNode outline tree & legacy CrossRefTable bridge.
        let total_physical_pages = pages.len();
        let pdf_bookmarks = toc
            .as_ref()
            .map(|t| t.build_pdf_bookmarks(total_physical_pages))
            .unwrap_or_default();
        let legacy_cross_ref_table = fp_solution
            .anchor_table
            .to_legacy_cross_ref_table(&fp_solution.resolved_fields);

        // Compute deterministic book composition fingerprint.
        let summary_fp = compute_book_fingerprint(
            total_physical_pages,
            &toc,
            &back_index,
            &running_headers,
            fp_solution
                .pass_history
                .last()
                .map(|p| p.state_hash)
                .unwrap_or(0),
        );

        let summary = BookLayoutSummary {
            total_physical_pages,
            front_matter_pages,
            body_pages,
            appendix_pages,
            back_matter_pages,
            blank_versos_inserted: running_headers.blank_pages_inserted,
            chapter_ranges,
            toc_entry_count: toc.as_ref().map(|t| t.entries.len()).unwrap_or(0),
            toc_page_count: toc.as_ref().map(|t| t.page_count).unwrap_or(0),
            lof_entry_count: lof.as_ref().map(|l| l.entries.len()).unwrap_or(0),
            lof_page_count: lof.as_ref().map(|l| l.page_count).unwrap_or(0),
            lot_entry_count: lot.as_ref().map(|l| l.entries.len()).unwrap_or(0),
            lot_page_count: lot.as_ref().map(|l| l.page_count).unwrap_or(0),
            loe_entry_count: loe.as_ref().map(|l| l.entries.len()).unwrap_or(0),
            loe_page_count: loe.as_ref().map(|l| l.page_count).unwrap_or(0),
            index_primary_entries: back_index
                .as_ref()
                .map(|i| i.total_primary_entries)
                .unwrap_or(0),
            index_group_count: back_index.as_ref().map(|i| i.groups.len()).unwrap_or(0),
            index_page_count: back_index.as_ref().map(|i| i.page_count).unwrap_or(0),
            convergence_status: fp_solution.status.clone(),
            convergence_iterations: fp_solution.iterations_executed,
            retypeset_chapter_passes: fp_solution.total_retypeset_chapters,
            skipped_chapter_passes: fp_solution.total_skipped_chapters,
            offset_shifted_chapter_passes: fp_solution.total_offset_shifted_chapters,
            unresolved_ref_count: fp_solution.unresolved_targets.len(),
            suppressed_header_pages: running_headers.suppressed_header_pages,
            index_diagnostics_count: back_index
                .as_ref()
                .map(|i| i.diagnostics.len())
                .unwrap_or(0),
            content_fingerprint: summary_fp,
        };

        BookComposedResult {
            pages,
            toc,
            lof,
            lot,
            loe,
            back_index,
            fixed_point: fp_solution,
            running_headers,
            pdf_bookmarks,
            legacy_cross_ref_table,
            summary,
        }
    }

    fn effective_chapter_number_format(&self, chapter: &BookChapter) -> NumberFormat {
        if let Some(fmt) = chapter.page_number_format {
            return fmt;
        }
        match chapter.role {
            ChapterRole::FrontMatter => self.config.front_matter_numbering,
            ChapterRole::Body | ChapterRole::BackMatter => self.config.body_numbering,
            ChapterRole::Appendix => self.config.appendix_numbering,
        }
    }

    fn effective_chapter_start_on_recto(&self, chapter: &BookChapter) -> bool {
        let policy = chapter
            .start_policy
            .unwrap_or(self.config.running_header_config.chapter_start_policy);
        policy == ChapterStartPolicy::StartOnRecto
    }

    fn build_pipeline_specs(&self, project: &BookProject) -> Vec<FixedPointChapterSpec> {
        let mut specs = Vec::new();
        let front_fmt = self.config.front_matter_numbering;
        let front_recto = self.config.running_header_config.chapter_start_policy
            == ChapterStartPolicy::StartOnRecto;

        if project.include_title_page {
            specs.push(FixedPointChapterSpec {
                chapter_id: SYNTH_TITLE_CHAPTER_ID.to_string(),
                chapter_label: String::new(),
                chapter_title: project.title.clone(),
                page_number_format: front_fmt,
                restart_page_number: Some(1),
                start_on_recto: false,
                content_hash: fnv1a_64(project.title.as_bytes()),
                defined_anchor_ids: vec!["book-title".to_string()],
                field_usages: Vec::new(),
                sensitive_to_page_offset: false,
            });
        }

        if project.include_toc {
            specs.push(FixedPointChapterSpec {
                chapter_id: SYNTH_TOC_CHAPTER_ID.to_string(),
                chapter_label: String::new(),
                chapter_title: self.config.toc_config.title.clone(),
                page_number_format: front_fmt,
                restart_page_number: None,
                start_on_recto: front_recto && !specs.is_empty(),
                content_hash: fnv1a_64(self.config.toc_config.title.as_bytes()),
                defined_anchor_ids: vec!["toc-start".to_string()],
                field_usages: vec![ChapterFieldUsage {
                    field_id: "synth-toc-block".to_string(),
                    chapter_id: SYNTH_TOC_CHAPTER_ID.to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::TocBlock {
                        list_kind: BookListKind::TableOfContents,
                    },
                }],
                sensitive_to_page_offset: true,
            });
        }

        if project.include_lof {
            specs.push(FixedPointChapterSpec {
                chapter_id: SYNTH_LOF_CHAPTER_ID.to_string(),
                chapter_label: String::new(),
                chapter_title: self.config.lof_config.title.clone(),
                page_number_format: front_fmt,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: fnv1a_64(self.config.lof_config.title.as_bytes()),
                defined_anchor_ids: vec!["lof-start".to_string()],
                field_usages: vec![ChapterFieldUsage {
                    field_id: "synth-lof-block".to_string(),
                    chapter_id: SYNTH_LOF_CHAPTER_ID.to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::TocBlock {
                        list_kind: BookListKind::ListOfFigures,
                    },
                }],
                sensitive_to_page_offset: true,
            });
        }

        if project.include_lot {
            specs.push(FixedPointChapterSpec {
                chapter_id: SYNTH_LOT_CHAPTER_ID.to_string(),
                chapter_label: String::new(),
                chapter_title: self.config.lot_config.title.clone(),
                page_number_format: front_fmt,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: fnv1a_64(self.config.lot_config.title.as_bytes()),
                defined_anchor_ids: vec!["lot-start".to_string()],
                field_usages: vec![ChapterFieldUsage {
                    field_id: "synth-lot-block".to_string(),
                    chapter_id: SYNTH_LOT_CHAPTER_ID.to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::TocBlock {
                        list_kind: BookListKind::ListOfTables,
                    },
                }],
                sensitive_to_page_offset: true,
            });
        }

        if project.include_loe {
            specs.push(FixedPointChapterSpec {
                chapter_id: SYNTH_LOE_CHAPTER_ID.to_string(),
                chapter_label: String::new(),
                chapter_title: self.config.loe_config.title.clone(),
                page_number_format: front_fmt,
                restart_page_number: None,
                start_on_recto: false,
                content_hash: fnv1a_64(self.config.loe_config.title.as_bytes()),
                defined_anchor_ids: vec!["loe-start".to_string()],
                field_usages: vec![ChapterFieldUsage {
                    field_id: "synth-loe-block".to_string(),
                    chapter_id: SYNTH_LOE_CHAPTER_ID.to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::TocBlock {
                        list_kind: BookListKind::ListOfEquations,
                    },
                }],
                sensitive_to_page_offset: true,
            });
        }

        let mut seen_first_body = false;
        for chapter in &project.chapters {
            let mut restart = chapter.restart_page_number;
            if chapter.role == ChapterRole::Body && !seen_first_body {
                seen_first_body = true;
                if restart.is_none() && project.restart_body_numbering_at_one {
                    restart = Some(1);
                }
            }

            let mut defined_anchors = vec![format!("ch-start-{}", chapter.id)];
            let mut usages = chapter.extra_fields.clone();
            for (b_idx, block) in chapter.blocks.iter().enumerate() {
                match block {
                    BookBlock::Heading { anchor_id, .. } => {
                        defined_anchors.push(
                            anchor_id
                                .clone()
                                .unwrap_or_else(|| format!("h-{}-{}", chapter.id, b_idx)),
                        );
                    }
                    BookBlock::Paragraph {
                        anchor_id: Some(aid),
                        ..
                    } => {
                        defined_anchors.push(aid.clone());
                    }
                    BookBlock::Paragraph {
                        anchor_id: None, ..
                    } => {}
                    BookBlock::Caption {
                        anchor_id, kind, ..
                    } => {
                        defined_anchors.push(anchor_id.clone().unwrap_or_else(|| {
                            format!(
                                "{}-{}-{}",
                                kind.default_english_label().to_lowercase(),
                                chapter.id,
                                b_idx
                            )
                        }));
                    }
                    BookBlock::DynamicField { field_id, kind } => {
                        usages.push(ChapterFieldUsage {
                            field_id: field_id.clone(),
                            chapter_id: chapter.id.clone(),
                            local_page_offset: 0,
                            kind: kind.clone(),
                        });
                    }
                    _ => {}
                }
            }

            let start_recto = !specs.is_empty() && self.effective_chapter_start_on_recto(chapter);
            specs.push(FixedPointChapterSpec {
                chapter_id: chapter.id.clone(),
                chapter_label: chapter.chapter_label.clone(),
                chapter_title: chapter.title.clone(),
                page_number_format: self.effective_chapter_number_format(chapter),
                restart_page_number: restart,
                start_on_recto: start_recto,
                content_hash: chapter.content_fingerprint(),
                defined_anchor_ids: defined_anchors,
                field_usages: usages,
                sensitive_to_page_offset: false,
            });
        }

        if project.include_back_index {
            specs.push(FixedPointChapterSpec {
                chapter_id: SYNTH_INDEX_CHAPTER_ID.to_string(),
                chapter_label: String::new(),
                chapter_title: self.config.index_config.title.clone(),
                page_number_format: self.config.body_numbering,
                restart_page_number: None,
                start_on_recto: front_recto && !specs.is_empty(),
                content_hash: fnv1a_64(self.config.index_config.title.as_bytes()),
                defined_anchor_ids: vec!["index-start".to_string()],
                field_usages: vec![ChapterFieldUsage {
                    field_id: "synth-index-block".to_string(),
                    chapter_id: SYNTH_INDEX_CHAPTER_ID.to_string(),
                    local_page_offset: 0,
                    kind: BookFieldKind::IndexBlock,
                }],
                sensitive_to_page_offset: true,
            });
        }

        specs
    }
}

fn make_list_anchor(
    anchor_id: &str,
    chapter_id: &str,
    title: &str,
    ctx: &ChapterTypesetContext<'_>,
    fmt: NumberFormat,
) -> AnchorRecord {
    AnchorRecord {
        anchor_id: anchor_id.to_string(),
        kind: AnchorKind::ChapterStart,
        chapter_id: chapter_id.to_string(),
        local_page_offset: 0,
        global_page_index: ctx.start_global_page_index,
        display_page_number: ctx.start_display_page,
        display_page_text: fmt.format_number(ctx.start_display_page.max(1), None),
        label: String::new(),
        number_text: String::new(),
        title: title.to_string(),
        y_px: 0.0,
    }
}

fn collect_ordered_headings(
    chapter_order: &[String],
    by_ch: &BTreeMap<String, Vec<BookHeadingItem>>,
) -> Vec<BookHeadingItem> {
    let mut out = Vec::new();
    for cid in chapter_order {
        if let Some(items) = by_ch.get(cid) {
            out.extend(items.iter().cloned());
        }
    }
    out
}

fn collect_ordered_captions(
    chapter_order: &[String],
    by_ch: &BTreeMap<String, Vec<BookCaptionItem>>,
) -> Vec<BookCaptionItem> {
    let mut out = Vec::new();
    for cid in chapter_order {
        if let Some(items) = by_ch.get(cid) {
            out.extend(items.iter().cloned());
        }
    }
    out
}

fn collect_ordered_index_marks(
    chapter_order: &[String],
    by_ch: &BTreeMap<String, Vec<RawIndexMark>>,
    standalone: &[RawIndexMark],
) -> Vec<RawIndexMark> {
    let mut out = Vec::new();
    for cid in chapter_order {
        if let Some(items) = by_ch.get(cid) {
            out.extend(items.iter().cloned());
        }
    }
    out.extend(standalone.iter().cloned());
    out
}

fn classify_pipeline_chapter(
    spec: &FixedPointChapterSpec,
    chapter_map: &BTreeMap<String, &BookChapter>,
) -> (ChapterRole, ComposedPageKind, String) {
    match spec.chapter_id.as_str() {
        SYNTH_TITLE_CHAPTER_ID => (
            ChapterRole::FrontMatter,
            ComposedPageKind::TitlePage,
            spec.chapter_title.clone(),
        ),
        SYNTH_TOC_CHAPTER_ID => (
            ChapterRole::FrontMatter,
            ComposedPageKind::TableOfContents,
            spec.chapter_title.clone(),
        ),
        SYNTH_LOF_CHAPTER_ID => (
            ChapterRole::FrontMatter,
            ComposedPageKind::ListOfFigures,
            spec.chapter_title.clone(),
        ),
        SYNTH_LOT_CHAPTER_ID => (
            ChapterRole::FrontMatter,
            ComposedPageKind::ListOfTables,
            spec.chapter_title.clone(),
        ),
        SYNTH_LOE_CHAPTER_ID => (
            ChapterRole::FrontMatter,
            ComposedPageKind::ListOfEquations,
            spec.chapter_title.clone(),
        ),
        SYNTH_INDEX_CHAPTER_ID => (
            ChapterRole::BackMatter,
            ComposedPageKind::BackIndex,
            spec.chapter_title.clone(),
        ),
        id => match chapter_map.get(id) {
            Some(ch) => (
                ch.role,
                ComposedPageKind::ChapterContent,
                if ch.short_title.trim().is_empty() {
                    ch.title.clone()
                } else {
                    ch.short_title.clone()
                },
            ),
            None => (
                ChapterRole::Body,
                ComposedPageKind::ChapterContent,
                spec.chapter_title.clone(),
            ),
        },
    }
}

fn layout_user_chapter(
    chapter: &BookChapter,
    config: &BookCompositionConfig,
    start_global_page: usize,
    start_display_page: u32,
    num_format: NumberFormat,
    prefer_korean: bool,
) -> LaidOutChapterData {
    let page_cap_h = config.content_rect.height.max(60.0);
    let mut local_page = 0usize;
    let mut cursor_y = 0.0f64;

    let mut blocks_per_page: Vec<usize> = vec![0];
    let mut anchors_per_page: Vec<Vec<String>> = vec![Vec::new()];
    let mut style_entries_per_page: Vec<Vec<PageStyleEntry>> = vec![Vec::new()];

    let mut headings: Vec<BookHeadingItem> = Vec::new();
    let mut captions: Vec<BookCaptionItem> = Vec::new();
    let mut index_marks: Vec<RawIndexMark> = Vec::new();
    let mut anchors: Vec<AnchorRecord> = Vec::new();

    // Always record a chapter-start anchor on local page 0.
    let ch_start_anchor = format!("ch-start-{}", chapter.id);
    anchors_per_page[0].push(ch_start_anchor.clone());
    anchors.push(AnchorRecord {
        anchor_id: ch_start_anchor,
        kind: AnchorKind::ChapterStart,
        chapter_id: chapter.id.clone(),
        local_page_offset: 0,
        global_page_index: start_global_page,
        display_page_number: start_display_page,
        display_page_text: num_format.format_number(start_display_page.max(1), None),
        label: if prefer_korean {
            "장".to_string()
        } else {
            "Chapter".to_string()
        },
        number_text: chapter.chapter_label.clone(),
        title: chapter.title.clone(),
        y_px: 0.0,
    });

    let mut caption_seq_by_kind: BTreeMap<CaptionKind, u32> = BTreeMap::new();
    let mut order_in_page = 0usize;

    for (b_idx, block) in chapter.blocks.iter().enumerate() {
        match block {
            BookBlock::PageBreak => {
                local_page += 1;
                cursor_y = 0.0;
                order_in_page = 0;
                blocks_per_page.push(0);
                anchors_per_page.push(Vec::new());
                style_entries_per_page.push(Vec::new());
            }
            BookBlock::Heading {
                level,
                title,
                anchor_id,
                number_text,
                style_name,
                suppress_from_toc,
            } => {
                let h = config.heading_height_px;
                if cursor_y > 0.0 && cursor_y + h > page_cap_h {
                    local_page += 1;
                    cursor_y = 0.0;
                    order_in_page = 0;
                    blocks_per_page.push(0);
                    anchors_per_page.push(Vec::new());
                    style_entries_per_page.push(Vec::new());
                }
                let aid = anchor_id
                    .clone()
                    .unwrap_or_else(|| format!("h-{}-{}", chapter.id, b_idx));
                let disp_num = start_display_page.saturating_add(local_page as u32);
                let disp_str = num_format.format_number(disp_num.max(1), None);
                let effective_style = style_name
                    .clone()
                    .unwrap_or_else(|| format!("Heading {}", (*level).clamp(1, MAX_OUTLINE_LEVEL)));

                headings.push(BookHeadingItem {
                    anchor_id: aid.clone(),
                    chapter_id: chapter.id.clone(),
                    chapter_label: if chapter.chapter_label.is_empty() {
                        None
                    } else {
                        Some(chapter.chapter_label.clone())
                    },
                    level: (*level).clamp(1, MAX_OUTLINE_LEVEL),
                    number_text: number_text.clone(),
                    title: title.clone(),
                    style_name: Some(effective_style.clone()),
                    page_index: start_global_page + local_page,
                    page_number: disp_num,
                    display_page_override: Some(disp_str.clone()),
                    y_px: cursor_y,
                    suppress_from_toc: *suppress_from_toc,
                });

                anchors.push(AnchorRecord {
                    anchor_id: aid.clone(),
                    kind: AnchorKind::Heading,
                    chapter_id: chapter.id.clone(),
                    local_page_offset: local_page,
                    global_page_index: start_global_page + local_page,
                    display_page_number: disp_num,
                    display_page_text: disp_str,
                    label: if prefer_korean {
                        "절".to_string()
                    } else {
                        "Section".to_string()
                    },
                    number_text: number_text
                        .clone()
                        .unwrap_or_else(|| chapter.chapter_label.clone()),
                    title: title.clone(),
                    y_px: cursor_y,
                });

                style_entries_per_page[local_page].push(PageStyleEntry {
                    style_name: effective_style,
                    number_text: number_text.clone(),
                    text: title.clone(),
                    column_index: 0,
                    y_px: cursor_y,
                    order_in_page,
                });
                anchors_per_page[local_page].push(aid);
                blocks_per_page[local_page] += 1;
                cursor_y += h;
                order_in_page += 1;
            }
            BookBlock::Paragraph {
                text,
                estimated_lines,
                style_name,
                anchor_id,
            } => {
                let lines = if *estimated_lines > 0 {
                    *estimated_lines
                } else {
                    let chars = text.chars().count().max(1);
                    chars.div_ceil(config.chars_per_line_estimate.max(10))
                };
                let h = (lines as f64) * config.default_line_height_px
                    + config.default_paragraph_spacing_px;
                if cursor_y > 0.0 && cursor_y + h > page_cap_h {
                    local_page += 1;
                    cursor_y = 0.0;
                    order_in_page = 0;
                    blocks_per_page.push(0);
                    anchors_per_page.push(Vec::new());
                    style_entries_per_page.push(Vec::new());
                }
                let disp_num = start_display_page.saturating_add(local_page as u32);
                if let Some(aid) = anchor_id {
                    anchors.push(AnchorRecord {
                        anchor_id: aid.clone(),
                        kind: AnchorKind::Bookmark,
                        chapter_id: chapter.id.clone(),
                        local_page_offset: local_page,
                        global_page_index: start_global_page + local_page,
                        display_page_number: disp_num,
                        display_page_text: num_format.format_number(disp_num.max(1), None),
                        label: String::new(),
                        number_text: String::new(),
                        title: text.chars().take(48).collect(),
                        y_px: cursor_y,
                    });
                    anchors_per_page[local_page].push(aid.clone());
                }
                if let Some(sname) = style_name {
                    style_entries_per_page[local_page].push(PageStyleEntry {
                        style_name: sname.clone(),
                        number_text: None,
                        text: text.clone(),
                        column_index: 0,
                        y_px: cursor_y,
                        order_in_page,
                    });
                }
                blocks_per_page[local_page] += 1;
                cursor_y += h;
                order_in_page += 1;
            }
            BookBlock::Caption {
                kind,
                title,
                anchor_id,
                label_override,
                sequence_override,
                object_height_px,
            } => {
                let h = config.caption_height_px + object_height_px.max(0.0);
                if cursor_y > 0.0 && cursor_y + h > page_cap_h {
                    local_page += 1;
                    cursor_y = 0.0;
                    order_in_page = 0;
                    blocks_per_page.push(0);
                    anchors_per_page.push(Vec::new());
                    style_entries_per_page.push(Vec::new());
                }
                let seq = if let Some(ov) = sequence_override {
                    *ov
                } else {
                    let c = caption_seq_by_kind.entry(kind.clone()).or_insert(0);
                    *c += 1;
                    *c
                };
                let aid = anchor_id.clone().unwrap_or_else(|| {
                    format!(
                        "{}-{}-{}",
                        kind.default_english_label().to_lowercase(),
                        chapter.id,
                        b_idx
                    )
                });
                let disp_num = start_display_page.saturating_add(local_page as u32);
                let disp_str = num_format.format_number(disp_num.max(1), None);
                let ch_lbl = if chapter.chapter_label.is_empty() {
                    None
                } else {
                    Some(chapter.chapter_label.clone())
                };
                let num_text = config.lof_config.caption_number_prefix.format_prefixed(
                    ch_lbl.as_deref(),
                    seq,
                    NumberFormat::Digit,
                );
                let label_word = label_override.clone().unwrap_or_else(|| {
                    if prefer_korean {
                        kind.default_korean_label().to_string()
                    } else {
                        kind.default_english_label().to_string()
                    }
                });

                captions.push(BookCaptionItem {
                    anchor_id: aid.clone(),
                    chapter_id: chapter.id.clone(),
                    chapter_label: ch_lbl,
                    kind: kind.clone(),
                    label_override: Some(label_word.clone()),
                    sequence_override: Some(seq),
                    title: title.clone(),
                    page_index: start_global_page + local_page,
                    page_number: disp_num,
                    display_page_override: Some(disp_str.clone()),
                    y_px: cursor_y,
                });

                let anc_kind = match kind {
                    CaptionKind::Figure => AnchorKind::Figure,
                    CaptionKind::Table => AnchorKind::Table,
                    CaptionKind::Equation => AnchorKind::Equation,
                    CaptionKind::Listing => AnchorKind::Listing,
                    CaptionKind::Custom(s) => AnchorKind::Custom(s.clone()),
                };
                anchors.push(AnchorRecord {
                    anchor_id: aid.clone(),
                    kind: anc_kind,
                    chapter_id: chapter.id.clone(),
                    local_page_offset: local_page,
                    global_page_index: start_global_page + local_page,
                    display_page_number: disp_num,
                    display_page_text: disp_str,
                    label: label_word,
                    number_text: num_text,
                    title: title.clone(),
                    y_px: cursor_y,
                });

                anchors_per_page[local_page].push(aid);
                blocks_per_page[local_page] += 1;
                cursor_y += h;
                order_in_page += 1;
            }
            BookBlock::DictionaryEntry {
                headword,
                definition,
                estimated_lines,
                column_index,
            } => {
                let lines = if *estimated_lines > 0 {
                    *estimated_lines
                } else {
                    let chars = (headword.chars().count() + definition.chars().count()).max(1);
                    chars.div_ceil(config.chars_per_line_estimate.max(10))
                };
                let h = (lines as f64) * config.default_line_height_px
                    + config.default_paragraph_spacing_px;
                if cursor_y > 0.0 && cursor_y + h > page_cap_h {
                    local_page += 1;
                    cursor_y = 0.0;
                    order_in_page = 0;
                    blocks_per_page.push(0);
                    anchors_per_page.push(Vec::new());
                    style_entries_per_page.push(Vec::new());
                }
                style_entries_per_page[local_page].push(PageStyleEntry {
                    style_name: "DictionaryEntry".to_string(),
                    number_text: None,
                    text: headword.clone(),
                    column_index: *column_index,
                    y_px: cursor_y,
                    order_in_page,
                });
                blocks_per_page[local_page] += 1;
                cursor_y += h;
                order_in_page += 1;
            }
            BookBlock::IndexMark {
                spec,
                emphasis,
                sort_key_override,
                cross_ref,
            } => {
                let disp_num = start_display_page.saturating_add(local_page as u32);
                let mut mark = RawIndexMark::from_hierarchy_spec(spec, disp_num);
                mark.page_index = Some(start_global_page + local_page);
                mark.emphasis = mark.emphasis.merge(*emphasis);
                if sort_key_override.is_some() {
                    mark.sort_key_override = sort_key_override.clone();
                }
                if cross_ref.is_some() {
                    mark.cross_ref = cross_ref.clone();
                }
                if !chapter.chapter_label.is_empty()
                    && config.index_config.chapter_prefix != ChapterPrefixFormat::None
                {
                    mark.chapter_label = Some(chapter.chapter_label.clone());
                }
                index_marks.push(mark);
            }
            BookBlock::DynamicField { .. } => {
                // Fields participate via `FixedPointChapterSpec.field_usages` and consume inline space.
                blocks_per_page[local_page] += 1;
            }
        }
    }

    let page_count = blocks_per_page.len().max(1) as u32;

    // Attach explicit chapter-level extra index marks with stamped live page numbers.
    for (local_off, raw) in &chapter.extra_index_marks {
        let clamped = (*local_off).min((page_count as usize).saturating_sub(1));
        let mut stamped = raw.clone();
        if stamped.page_number > 0 || stamped.cross_ref.is_none() {
            stamped.page_number = start_display_page.saturating_add(clamped as u32);
            stamped.page_index = Some(start_global_page + clamped);
        }
        index_marks.push(stamped);
    }

    LaidOutChapterData {
        page_count,
        blocks_per_page,
        anchors_per_page,
        style_entries_per_page,
        headings,
        captions,
        index_marks,
        anchors,
    }
}

/// Convert a canonical [`crate::model::Document`] into a multi-chapter [`BookProject`]
/// (mapping each `Section` into a [`BookChapter`] and scanning outline headings, captions,
/// tables, and equations).
pub fn book_project_from_document(
    doc: &Document,
    custom_style_rules: &[CustomOutlineStyleRule],
) -> BookProject {
    let title = if doc.summary.title.trim().is_empty() {
        "Untitled Document".to_string()
    } else {
        doc.summary.title.clone()
    };
    let mut project = BookProject::new(title);
    if !doc.summary.author.trim().is_empty() {
        project.authors.push(doc.summary.author.clone());
    }
    project.include_toc = true;
    project.include_lof = true;
    project.include_lot = true;
    project.include_loe = true;

    for (sec_idx, section) in doc.sections.iter().enumerate() {
        let ch_id = format!("sec-{}", sec_idx + 1);
        let ch_label = (sec_idx + 1).to_string();
        let mut ch_title = format!("Section {}", sec_idx + 1);
        let mut ch = BookChapter::new(ch_id, ch_label, ch_title.clone());
        ch.start_policy = Some(ChapterStartPolicy::AnyPage);

        for (para_idx, para) in section.paragraphs.iter().enumerate() {
            if para.page_break && para_idx > 0 {
                ch.push_block(BookBlock::PageBreak);
            }
            let plain = para.plain_text();
            let trimmed = plain.trim();

            let style_def = doc.doc_info.styles.iter().find(|s| s.id == para.style_id);
            let style_name = style_def.map(|s| {
                if !s.name.is_empty() {
                    s.name.clone()
                } else {
                    s.english_name.clone()
                }
            });

            // Check outline heading classification.
            let mut heading_level: Option<u8> = None;
            if let Some(sdef) = style_def {
                for rule in custom_style_rules {
                    if rule.style_id == Some(sdef.id)
                        || sdef.name.eq_ignore_ascii_case(&rule.style_name)
                        || sdef.english_name.eq_ignore_ascii_case(&rule.style_name)
                    {
                        if rule.include_in_toc {
                            heading_level = Some(rule.level.clamp(1, MAX_OUTLINE_LEVEL));
                        }
                        break;
                    }
                }
            }
            if heading_level.is_none() {
                let ps = doc.doc_info.para_shape(para.para_shape_id);
                if ps.heading_kind == HeadingKind::Outline {
                    heading_level = Some(
                        ps.heading_level
                            .saturating_add(1)
                            .clamp(1, MAX_OUTLINE_LEVEL),
                    );
                }
            }
            if heading_level.is_none()
                && let Some(ref sname) = style_name
            {
                heading_level = infer_outline_level_from_style_name(sname);
            }

            if let Some(lv) = heading_level
                && !trimmed.is_empty()
            {
                if lv == 1 && ch_title.starts_with("Section ") {
                    ch_title = trimmed.to_string();
                    ch.title = ch_title.clone();
                    ch.short_title = ch_title.clone();
                }
                ch.push_block(BookBlock::Heading {
                    level: lv,
                    title: trimmed.to_string(),
                    anchor_id: Some(format!("h-s{}-p{}", sec_idx + 1, para_idx + 1)),
                    number_text: None,
                    style_name,
                    suppress_from_toc: false,
                });
                continue;
            }

            if let Some((cap_kind, label, seq, body)) = parse_caption_text(trimmed) {
                ch.push_block(BookBlock::Caption {
                    kind: cap_kind,
                    title: body,
                    anchor_id: Some(format!("cap-s{}-p{}", sec_idx + 1, para_idx + 1)),
                    label_override: Some(label),
                    sequence_override: seq,
                    object_height_px: 80.0,
                });
                continue;
            }

            // Detect inline tables / equations / pictures inside the paragraph.
            let mut handled_object = false;
            for run in &para.runs {
                if let Some(ref ctrl) = run.control {
                    match ctrl {
                        InlineControl::Table(tbl) => {
                            let rows = tbl.rows.len().max(1);
                            ch.push_block(BookBlock::Caption {
                                kind: CaptionKind::Table,
                                title: format!("Table ({} rows)", rows),
                                anchor_id: Some(format!("tbl-s{}-p{}", sec_idx + 1, para_idx + 1)),
                                label_override: None,
                                sequence_override: None,
                                object_height_px: (rows as f64) * 24.0,
                            });
                            handled_object = true;
                        }
                        InlineControl::Equation(eq) => {
                            ch.push_block(BookBlock::Caption {
                                kind: CaptionKind::Equation,
                                title: eq.script.trim().to_string(),
                                anchor_id: Some(format!("eq-s{}-p{}", sec_idx + 1, para_idx + 1)),
                                label_override: None,
                                sequence_override: None,
                                object_height_px: 36.0,
                            });
                            handled_object = true;
                        }
                        InlineControl::Picture(pic) => {
                            let cap_title = if pic.alt_text.trim().is_empty() {
                                format!("Image #{}", pic.bin_item_id)
                            } else {
                                pic.alt_text.trim().to_string()
                            };
                            ch.push_block(BookBlock::Caption {
                                kind: CaptionKind::Figure,
                                title: cap_title,
                                anchor_id: Some(format!("fig-s{}-p{}", sec_idx + 1, para_idx + 1)),
                                label_override: None,
                                sequence_override: None,
                                object_height_px: 120.0,
                            });
                            handled_object = true;
                        }
                        _ => {}
                    }
                }
            }

            if !handled_object && !trimmed.is_empty() {
                ch.push_block(BookBlock::Paragraph {
                    text: trimmed.to_string(),
                    estimated_lines: 0,
                    style_name,
                    anchor_id: None,
                });
            }
        }

        project.add_chapter(ch);
    }

    project
}

fn compute_book_fingerprint(
    total_pages: usize,
    toc: &Option<GeneratedListDocument>,
    back_index: &Option<CompiledIndex>,
    running_headers: &RunningHeaderOutput,
    fp_hash: u64,
) -> u64 {
    let mut buf = Vec::with_capacity(64);
    buf.extend_from_slice(&(total_pages as u64).to_le_bytes());
    buf.extend_from_slice(&fp_hash.to_le_bytes());
    buf.extend_from_slice(&running_headers.content_fingerprint.to_le_bytes());
    if let Some(t) = toc {
        buf.extend_from_slice(&t.content_fingerprint.to_le_bytes());
    }
    if let Some(idx) = back_index {
        buf.extend_from_slice(&idx.content_fingerprint.to_le_bytes());
    }
    fnv1a_64(&buf)
}

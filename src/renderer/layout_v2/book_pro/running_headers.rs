//! Dynamic Running Header / Footer (`StyleRef`), Dictionary Guide-Word Engine,
//! Duplex Odd/Even Asymmetric Running Heads & Automatic Blank-Verso Insertion.
//!
//! Capabilities:
//! - Full `StyleRef` query engine supporting `FirstOnPage`, `LastOnPage`,
//!   `SearchFromBottom` (OOXML `STYLEREF \l`), `FirstOnSpread`, `LastOnSpread`,
//!   backward carry-over across heading-free pages, optional forward lookahead,
//!   and `SuppressOnChapterStart`.
//! - Korean/English style alias matching (`Heading 1` ↔ `개요 1` / `제목 1`,
//!   `DictionaryEntry` ↔ `표제어`).
//! - Multi-column reading-order **Dictionary Guide-Word Engine** (`가게 — 가구`,
//!   `apple – apricot`, automatic single-entry page collapse, carried-entry tracking).
//! - Duplex odd/even asymmetric running heads (e.g., book title on verso / chapter title
//!   or `StyleRef` on recto, mirrored inner/outer margins & outer folio placement).
//! - Automatic chapter-opening blank-verso insertion (`StartOnRecto` / `StartOnVerso`)
//!   with suppressed running headers/footers or customizable blank-page notices.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use crate::paint::fnv1a_64;
use serde::{Deserialize, Serialize};

/// Physical sheet side in duplex (two-sided) book printing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DuplexPageSide {
    /// Right-hand odd physical page (`1, 3, 5, ...` in 1-based physical page numbering).
    #[default]
    Recto,
    /// Left-hand even physical page (`2, 4, 6, ...` in 1-based physical page numbering).
    Verso,
}

impl DuplexPageSide {
    /// Determine page side from a 0-based physical page index (`0 -> Recto (p.1)`, `1 -> Verso (p.2)`).
    pub const fn from_zero_based_index(physical_index: usize) -> Self {
        if physical_index.is_multiple_of(2) {
            Self::Recto
        } else {
            Self::Verso
        }
    }

    /// Determine page side from a 1-based physical page number (`1 -> Recto`, `2 -> Verso`).
    pub const fn from_one_based_page(physical_page: u32) -> Self {
        if physical_page % 2 == 1 {
            Self::Recto
        } else {
            Self::Verso
        }
    }

    /// Returns `true` for odd right-hand recto pages.
    pub const fn is_recto(self) -> bool {
        matches!(self, Self::Recto)
    }

    /// Returns `true` for even left-hand verso pages.
    pub const fn is_verso(self) -> bool {
        matches!(self, Self::Verso)
    }
}

/// Policy governing which page side a new chapter must begin on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChapterStartPolicy {
    /// Chapter starts immediately on the next available page (odd or even).
    AnyPage,
    /// Classic print book convention: every chapter opens on a right-hand odd (`Recto`) page,
    /// automatically inserting an intentionally blank `Verso` page when needed.
    #[default]
    StartOnRecto,
    /// Chapter opens on a left-hand even (`Verso`) page, inserting a blank `Recto` page if needed.
    StartOnVerso,
    /// Same as [`Self::AnyPage`], explicitly starting on a new physical page.
    StartOnNextPage,
}

/// Behavior applied to automatically inserted blank verso/recto pages.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BlankPageBehavior {
    /// Suppress both running headers and footers (classic fine-book typography).
    #[default]
    SuppressHeadersAndFooters,
    /// Suppress running headers but keep the page folio in the footer.
    KeepFolioOnly,
    /// Suppress running chrome and place a centered notice (e.g., `"This page intentionally left blank"`).
    CustomNotice(String),
}

/// Search strategy used by a `StyleRef` running header/footer query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum StyleRefSearchMode {
    /// First matching paragraph on the current page; falls back backward if none on this page.
    #[default]
    FirstOnPage,
    /// Last matching paragraph on the current page; falls back backward if none on this page.
    LastOnPage,
    /// Search bottom-to-top on the current page (OOXML `STYLEREF \l`), then backward on prior pages.
    SearchFromBottom,
    /// First matching paragraph across the facing Verso+Recto spread.
    FirstOnSpread,
    /// Last matching paragraph across the facing Verso+Recto spread.
    LastOnSpread,
}

/// Formatting mode for text extracted by a `StyleRef` query.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum StyleRefDisplayMode {
    /// Heading/entry text body without its outline number.
    #[default]
    ParagraphText,
    /// Outline or heading number only (e.g., `"2.1"`).
    ParagraphNumberOnly,
    /// Combined number + text (e.g., `"2.1 정렬 알고리즘"`).
    NumberAndText,
    /// Truncated to `max_chars` Unicode scalar values with `ellipsis` appended when clipped.
    Truncated { max_chars: usize, ellipsis: String },
}

/// Case transformation applied to resolved running header text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum HeaderCaseTransform {
    #[default]
    None,
    Uppercase,
    Lowercase,
    TitleCase,
}

/// Dynamic `StyleRef` query specification embedded inside a header/footer template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleRefQuery {
    /// Target style name (e.g., `"Heading 1"`, `"개요 2"`, `"DictionaryEntry"`, `"표제어"`).
    pub target_style: String,
    /// Extraction search order (`FirstOnPage`, `LastOnPage`, `SearchFromBottom`, spread modes).
    pub search_mode: StyleRefSearchMode,
    /// Suppress this `StyleRef` output on chapter-opening pages (`SuppressOnChapterStart`).
    pub suppress_on_chapter_start: bool,
    /// How to format the matched paragraph's number and text.
    pub display_mode: StyleRefDisplayMode,
    /// If no match exists on or before the current page, optionally scan forward to the first match.
    pub search_forward_if_missing: bool,
    /// Strip trailing punctuation (`:`, `.`, `—`) from extracted headings.
    pub strip_trailing_punctuation: bool,
    /// Optional case transform (`Uppercase`, `TitleCase`, etc.).
    pub case_transform: HeaderCaseTransform,
    /// Optional fallback text when no match exists anywhere in the book.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_text: Option<String>,
}

impl StyleRefQuery {
    /// Standard `FirstOnPage` `StyleRef` query targeting `style_name`.
    pub fn first_on_page(style_name: impl Into<String>) -> Self {
        Self {
            target_style: style_name.into(),
            search_mode: StyleRefSearchMode::FirstOnPage,
            suppress_on_chapter_start: true,
            display_mode: StyleRefDisplayMode::ParagraphText,
            search_forward_if_missing: false,
            strip_trailing_punctuation: true,
            case_transform: HeaderCaseTransform::None,
            fallback_text: None,
        }
    }

    /// Standard `LastOnPage` `StyleRef` query (commonly used for right-hand dictionary guide words).
    pub fn last_on_page(style_name: impl Into<String>) -> Self {
        Self {
            search_mode: StyleRefSearchMode::LastOnPage,
            ..Self::first_on_page(style_name)
        }
    }

    /// Bottom-up `SearchFromBottom` (`STYLEREF \l`) query.
    pub fn search_from_bottom(style_name: impl Into<String>) -> Self {
        Self {
            search_mode: StyleRefSearchMode::SearchFromBottom,
            ..Self::first_on_page(style_name)
        }
    }

    /// Builder setting `suppress_on_chapter_start`.
    pub fn with_suppress_on_chapter_start(mut self, suppress: bool) -> Self {
        self.suppress_on_chapter_start = suppress;
        self
    }

    /// Builder setting `display_mode`.
    pub fn with_display_mode(mut self, mode: StyleRefDisplayMode) -> Self {
        self.display_mode = mode;
        self
    }
}

/// One token inside a header or footer zone template (`left`, `center`, or `right`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeaderFooterToken {
    /// Static literal text.
    Literal(String),
    /// Book title (`BookMetadataContext.book_title`).
    BookTitle,
    /// Book author string (`BookMetadataContext.book_author`).
    BookAuthor,
    /// Full chapter title (`PageRunningInput.chapter_title`).
    ChapterTitle,
    /// Short running chapter title (falls back to `chapter_title` if empty).
    ChapterShortTitle,
    /// Chapter number label (e.g., `"제2장"`, `"Chapter 2"`).
    ChapterNumber,
    /// Current formatted display page number (`"14"`, `"iv"`, `"2-14"`).
    PageNumber,
    /// Total book page count.
    TotalPages,
    /// Total pages in the current chapter/section.
    SectionPages,
    /// Dynamic `StyleRef` field evaluated against page paragraphs.
    StyleRef(StyleRefQuery),
    /// Dictionary guide-word range (`first — last`, collapsed to `first` if identical).
    DictionaryRange {
        style_name: String,
        separator: String,
    },
}

/// 3-zone (Left / Center / Right) template for a running header or footer band.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HeaderFooterTemplate {
    pub left: Vec<HeaderFooterToken>,
    pub center: Vec<HeaderFooterToken>,
    pub right: Vec<HeaderFooterToken>,
}

impl HeaderFooterTemplate {
    /// Returns `true` when all three zones have no tokens.
    pub fn is_empty(&self) -> bool {
        self.left.is_empty() && self.center.is_empty() && self.right.is_empty()
    }
}

/// Configuration for the dictionary guide-word extractor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictionaryGuideWordConfig {
    /// Style name marking dictionary headwords (e.g., `"DictionaryEntry"` or `"표제어"`).
    pub headword_style: String,
    /// Separator inserted between first and last guide words (e.g., `" — "` or `" – "`).
    pub separator: String,
    /// Collapse `"word — word"` into `"word"` when a page contains only one headword.
    pub collapse_identical_pair: bool,
    /// Track whether the top of the page continues an entry started on the preceding page.
    pub track_carried_entry: bool,
}

impl Default for DictionaryGuideWordConfig {
    fn default() -> Self {
        Self {
            headword_style: "DictionaryEntry".to_string(),
            separator: " — ".to_string(),
            collapse_identical_pair: true,
            track_carried_entry: true,
        }
    }
}

/// Complete duplex running header, footer, margin-mirror, and blank-verso configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuplexRunningHeaderConfig {
    /// Enable odd/even asymmetric verso/recto templates (when `false`, uses `recto_*` for all pages).
    pub duplex_odd_even: bool,
    /// Suppress running header on chapter-opening pages (`SuppressOnChapterStart`).
    pub suppress_header_on_chapter_start: bool,
    /// Suppress running footer on chapter-opening pages (default `false` so page folio still prints!).
    pub suppress_footer_on_chapter_start: bool,
    /// Chapter start parity policy (`StartOnRecto`, `AnyPage`, `StartOnVerso`).
    pub chapter_start_policy: ChapterStartPolicy,
    /// Treatment of automatically inserted blank verso/recto pages.
    pub blank_page_behavior: BlankPageBehavior,
    /// Mirror left/right margins between recto and verso pages for bound-book gutters.
    pub mirror_margins: bool,
    /// Inner (spine/binding) margin in pixels.
    pub inner_margin_px: f64,
    /// Outer (fore-edge) margin in pixels.
    pub outer_margin_px: f64,
    /// Additional binding gutter added to the inner margin (px).
    pub binding_gutter_px: f64,
    /// Horizontal hairline rule thickness beneath running header (`0.0` = no rule).
    pub header_rule_thickness_px: f64,
    /// Horizontal hairline rule thickness above running footer (`0.0` = no rule).
    pub footer_rule_thickness_px: f64,
    /// Verso (even/left-hand) running header template.
    pub verso_header: HeaderFooterTemplate,
    /// Recto (odd/right-hand) running header template.
    pub recto_header: HeaderFooterTemplate,
    /// Optional chapter-opening page header template (used when not suppressed).
    pub chapter_start_header: HeaderFooterTemplate,
    /// Verso (even/left-hand) running footer template.
    pub verso_footer: HeaderFooterTemplate,
    /// Recto (odd/right-hand) running footer template.
    pub recto_footer: HeaderFooterTemplate,
    /// Chapter-opening page footer template (typically centered folio).
    pub chapter_start_footer: HeaderFooterTemplate,
    /// Optional dictionary guide-word configuration (when active, populates `guide_words`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dictionary_guide_words: Option<DictionaryGuideWordConfig>,
}

impl Default for DuplexRunningHeaderConfig {
    fn default() -> Self {
        Self::classic_duplex_book()
    }
}

impl DuplexRunningHeaderConfig {
    /// Classic print book duplex running heads:
    /// - Verso (even/left) header: outer-left page number + book title
    /// - Recto (odd/right) header: chapter title (or `StyleRef("Heading 1")`) + outer-right page number
    /// - Chapter-opening pages: header suppressed (`SuppressOnChapterStart`), centered folio in footer
    /// - `StartOnRecto` with silent blank verso pages & mirrored binding margins.
    pub fn classic_duplex_book() -> Self {
        Self {
            duplex_odd_even: true,
            suppress_header_on_chapter_start: true,
            suppress_footer_on_chapter_start: false,
            chapter_start_policy: ChapterStartPolicy::StartOnRecto,
            blank_page_behavior: BlankPageBehavior::SuppressHeadersAndFooters,
            mirror_margins: true,
            inner_margin_px: 85.0,
            outer_margin_px: 66.0,
            binding_gutter_px: 14.0,
            header_rule_thickness_px: 0.5,
            footer_rule_thickness_px: 0.0,
            verso_header: HeaderFooterTemplate {
                left: vec![HeaderFooterToken::PageNumber],
                center: vec![HeaderFooterToken::BookTitle],
                right: Vec::new(),
            },
            recto_header: HeaderFooterTemplate {
                left: Vec::new(),
                center: vec![HeaderFooterToken::ChapterShortTitle],
                right: vec![HeaderFooterToken::PageNumber],
            },
            chapter_start_header: HeaderFooterTemplate::default(),
            verso_footer: HeaderFooterTemplate::default(),
            recto_footer: HeaderFooterTemplate::default(),
            chapter_start_footer: HeaderFooterTemplate {
                left: Vec::new(),
                center: vec![HeaderFooterToken::PageNumber],
                right: Vec::new(),
            },
            dictionary_guide_words: None,
        }
    }

    /// `StyleRef`-driven technical/academic book preset:
    /// - Verso header: book title (left) + `StyleRef("Heading 1", FirstOnPage)` (right)
    /// - Recto header: `StyleRef("Heading 2", LastOnPage)` (left) + page number (right)
    pub fn styleref_academic_duplex() -> Self {
        let mut cfg = Self::classic_duplex_book();
        cfg.verso_header = HeaderFooterTemplate {
            left: vec![HeaderFooterToken::PageNumber],
            center: vec![HeaderFooterToken::BookTitle],
            right: vec![HeaderFooterToken::StyleRef(StyleRefQuery::first_on_page(
                "Heading 1",
            ))],
        };
        cfg.recto_header = HeaderFooterTemplate {
            left: vec![HeaderFooterToken::StyleRef(StyleRefQuery::last_on_page(
                "Heading 2",
            ))],
            center: Vec::new(),
            right: vec![HeaderFooterToken::PageNumber],
        };
        cfg
    }

    /// Lexicon / dictionary duplex preset with outer-corner guide words (`FirstOnPage` on verso left,
    /// `LastOnPage` on recto right) and full range guide word metadata.
    pub fn dictionary_duplex(
        headword_style: impl Into<String>,
        separator: impl Into<String>,
    ) -> Self {
        let style_str = headword_style.into();
        let sep_str = separator.into();
        let mut cfg = Self::classic_duplex_book();
        cfg.suppress_header_on_chapter_start = false;
        cfg.chapter_start_policy = ChapterStartPolicy::AnyPage;
        cfg.verso_header = HeaderFooterTemplate {
            left: vec![HeaderFooterToken::StyleRef(
                StyleRefQuery::first_on_page(style_str.clone())
                    .with_suppress_on_chapter_start(false),
            )],
            center: vec![HeaderFooterToken::DictionaryRange {
                style_name: style_str.clone(),
                separator: sep_str.clone(),
            }],
            right: vec![HeaderFooterToken::PageNumber],
        };
        cfg.recto_header = HeaderFooterTemplate {
            left: vec![HeaderFooterToken::PageNumber],
            center: vec![HeaderFooterToken::DictionaryRange {
                style_name: style_str.clone(),
                separator: sep_str.clone(),
            }],
            right: vec![HeaderFooterToken::StyleRef(
                StyleRefQuery::last_on_page(style_str.clone())
                    .with_suppress_on_chapter_start(false),
            )],
        };
        cfg.dictionary_guide_words = Some(DictionaryGuideWordConfig {
            headword_style: style_str,
            separator: sep_str,
            collapse_identical_pair: true,
            track_carried_entry: true,
        });
        cfg
    }
}

/// One styled paragraph or headword occurrence placed on a physical page for `StyleRef` scanning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageStyleEntry {
    /// Style name (e.g., `"Heading 1"`, `"개요 2"`, `"DictionaryEntry"`, `"표제어"`).
    pub style_name: String,
    /// Optional heading/paragraph number (e.g., `"2.3"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_text: Option<String>,
    /// Paragraph or headword text.
    pub text: String,
    /// 0-based column index on the page (for multi-column dictionary reading order).
    pub column_index: usize,
    /// Vertical coordinate inside the page (px).
    pub y_px: f64,
    /// Sequential document order index within the page.
    pub order_in_page: usize,
}

/// Per-page input descriptor fed into [`RunningHeaderEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageRunningInput {
    /// 0-based physical page index (`0` = physical page 1 / Recto).
    pub physical_page_index: usize,
    /// Formatted display page string (`"1"`, `"iv"`, `"2-14"`).
    pub display_page: String,
    /// Owning chapter ID.
    pub chapter_id: String,
    /// Chapter number label (e.g., `"제2장"`, `"Chapter 2"`).
    pub chapter_number: String,
    /// Full chapter title.
    pub chapter_title: String,
    /// Short chapter title for running headers (falls back to `chapter_title` if empty).
    pub chapter_short_title: String,
    /// Total pages in this chapter (`SECTIONPAGES`).
    pub section_pages: u32,
    /// Whether this page is the first (opening) page of its chapter.
    pub is_chapter_start: bool,
    /// Whether this page is an automatically inserted blank verso/recto page.
    pub is_blank_inserted: bool,
    /// Explicit per-chapter start parity policy (if overriding the global config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_start_policy_override: Option<ChapterStartPolicy>,
    /// Styled entries occurring on this page (headings, subheadings, dictionary headwords).
    pub style_entries: Vec<PageStyleEntry>,
}

/// Book-wide static metadata referenced by header/footer tokens.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BookMetadataContext {
    pub book_title: String,
    pub book_author: String,
    pub total_pages: u32,
}

/// Resolved 3-zone header or footer band for one page.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResolvedChromeBand {
    pub left: String,
    pub center: String,
    pub right: String,
    pub suppressed: bool,
    pub rule_thickness_px_tenths: u32,
}

impl ResolvedChromeBand {
    /// Returns `true` if all three zones are empty or the band is suppressed.
    pub fn is_effectively_empty(&self) -> bool {
        self.suppressed || (self.left.is_empty() && self.center.is_empty() && self.right.is_empty())
    }
}

/// Resolved dictionary guide-word pair for a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictionaryGuideWordPair {
    pub first_headword: String,
    pub last_headword: String,
    pub formatted: String,
    pub is_single_entry_page: bool,
    pub carried_from_previous_page: bool,
}

/// Final resolved running header, footer, guide words, and mirrored margins for one physical page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPageRunningChrome {
    pub physical_page_index: usize,
    pub physical_page_number: u32,
    pub display_page: String,
    pub chapter_id: String,
    pub side: DuplexPageSide,
    pub is_chapter_start: bool,
    pub is_blank_inserted: bool,
    pub header: ResolvedChromeBand,
    pub footer: ResolvedChromeBand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide_words: Option<DictionaryGuideWordPair>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blank_page_notice: Option<String>,
    /// Effective physical left margin (px) after duplex mirroring and gutter.
    pub left_margin_px: f64,
    /// Effective physical right margin (px) after duplex mirroring and gutter.
    pub right_margin_px: f64,
}

/// Complete output of [`RunningHeaderEngine::resolve_all`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunningHeaderOutput {
    pub pages: Vec<ResolvedPageRunningChrome>,
    pub blank_pages_inserted: usize,
    pub suppressed_header_pages: usize,
    pub content_fingerprint: u64,
}

/// Insert automatic blank verso/recto pages before chapter-opening pages according to
/// `default_policy` (or per-page `chapter_start_policy_override`), returning the expanded
/// page sequence with updated `physical_page_index` values and count of inserted blank pages.
pub fn insert_chapter_opening_blank_pages(
    pages: &[PageRunningInput],
    default_policy: ChapterStartPolicy,
) -> (Vec<PageRunningInput>, usize) {
    let mut out: Vec<PageRunningInput> = Vec::with_capacity(pages.len() + 8);
    let mut inserted = 0usize;

    for page in pages {
        if page.is_chapter_start && !page.is_blank_inserted && !out.is_empty() {
            let policy = page.chapter_start_policy_override.unwrap_or(default_policy);
            let next_side = DuplexPageSide::from_zero_based_index(out.len());
            let need_blank = match policy {
                ChapterStartPolicy::StartOnRecto => next_side.is_verso(),
                ChapterStartPolicy::StartOnVerso => next_side.is_recto(),
                ChapterStartPolicy::AnyPage | ChapterStartPolicy::StartOnNextPage => false,
            };
            if need_blank {
                let blank_idx = out.len();
                let prev = out.last().cloned();
                out.push(PageRunningInput {
                    physical_page_index: blank_idx,
                    display_page: String::new(),
                    chapter_id: prev
                        .as_ref()
                        .map(|p| p.chapter_id.clone())
                        .unwrap_or_default(),
                    chapter_number: prev
                        .as_ref()
                        .map(|p| p.chapter_number.clone())
                        .unwrap_or_default(),
                    chapter_title: prev
                        .as_ref()
                        .map(|p| p.chapter_title.clone())
                        .unwrap_or_default(),
                    chapter_short_title: prev
                        .as_ref()
                        .map(|p| p.chapter_short_title.clone())
                        .unwrap_or_default(),
                    section_pages: prev.as_ref().map(|p| p.section_pages).unwrap_or(1),
                    is_chapter_start: false,
                    is_blank_inserted: true,
                    chapter_start_policy_override: None,
                    style_entries: Vec::new(),
                });
                inserted += 1;
            }
        }
        let mut cloned = page.clone();
        cloned.physical_page_index = out.len();
        out.push(cloned);
    }

    (out, inserted)
}

/// Engine resolving `StyleRef` queries, dictionary guide words, duplex odd/even templates,
/// blank-verso insertion, and mirrored binding margins across a book.
#[derive(Debug, Clone)]
pub struct RunningHeaderEngine {
    config: DuplexRunningHeaderConfig,
}

impl Default for RunningHeaderEngine {
    fn default() -> Self {
        Self::new(DuplexRunningHeaderConfig::default())
    }
}

impl RunningHeaderEngine {
    /// Construct a new [`RunningHeaderEngine`] with the given [`DuplexRunningHeaderConfig`].
    pub fn new(config: DuplexRunningHeaderConfig) -> Self {
        Self { config }
    }

    /// Borrow the active configuration.
    pub fn config(&self) -> &DuplexRunningHeaderConfig {
        &self.config
    }

    /// Resolve running headers, footers, dictionary guide words, and mirrored margins across `pages`.
    ///
    /// If `auto_insert_blanks` is `true`, automatically inserts chapter-opening blank verso/recto
    /// pages honoring [`DuplexRunningHeaderConfig::chapter_start_policy`] before resolving.
    pub fn resolve_all(
        &self,
        pages: &[PageRunningInput],
        metadata: &BookMetadataContext,
        auto_insert_blanks: bool,
    ) -> RunningHeaderOutput {
        let (effective_pages, newly_inserted) = if auto_insert_blanks {
            insert_chapter_opening_blank_pages(pages, self.config.chapter_start_policy)
        } else {
            let mut copy = pages.to_vec();
            for (idx, p) in copy.iter_mut().enumerate() {
                p.physical_page_index = idx;
            }
            (copy, 0)
        };

        let existing_blanks = effective_pages
            .iter()
            .filter(|p| p.is_blank_inserted)
            .count();
        let blank_pages_inserted = existing_blanks.max(newly_inserted);

        let effective_meta = BookMetadataContext {
            book_title: metadata.book_title.clone(),
            book_author: metadata.book_author.clone(),
            total_pages: metadata
                .total_pages
                .max(effective_pages.len() as u32)
                .max(1),
        };

        let mut resolved_pages = Vec::with_capacity(effective_pages.len());
        let mut suppressed_header_pages = 0usize;

        for (idx, page) in effective_pages.iter().enumerate() {
            let side = DuplexPageSide::from_zero_based_index(idx);
            let (left_margin_px, right_margin_px) = self.compute_margins_for_side(side);

            if page.is_blank_inserted {
                suppressed_header_pages += 1;
                let (footer, blank_notice) = match &self.config.blank_page_behavior {
                    BlankPageBehavior::SuppressHeadersAndFooters => (
                        ResolvedChromeBand {
                            suppressed: true,
                            ..ResolvedChromeBand::default()
                        },
                        None,
                    ),
                    BlankPageBehavior::KeepFolioOnly => (
                        ResolvedChromeBand {
                            left: String::new(),
                            center: if page.display_page.is_empty() {
                                (idx + 1).to_string()
                            } else {
                                page.display_page.clone()
                            },
                            right: String::new(),
                            suppressed: false,
                            rule_thickness_px_tenths: 0,
                        },
                        None,
                    ),
                    BlankPageBehavior::CustomNotice(msg) => (
                        ResolvedChromeBand {
                            suppressed: true,
                            ..ResolvedChromeBand::default()
                        },
                        Some(msg.clone()),
                    ),
                };

                resolved_pages.push(ResolvedPageRunningChrome {
                    physical_page_index: idx,
                    physical_page_number: (idx as u32) + 1,
                    display_page: page.display_page.clone(),
                    chapter_id: page.chapter_id.clone(),
                    side,
                    is_chapter_start: false,
                    is_blank_inserted: true,
                    header: ResolvedChromeBand {
                        suppressed: true,
                        ..ResolvedChromeBand::default()
                    },
                    footer,
                    guide_words: None,
                    blank_page_notice: blank_notice,
                    left_margin_px,
                    right_margin_px,
                });
                continue;
            }

            let suppress_header =
                page.is_chapter_start && self.config.suppress_header_on_chapter_start;
            let suppress_footer =
                page.is_chapter_start && self.config.suppress_footer_on_chapter_start;
            if suppress_header {
                suppressed_header_pages += 1;
            }

            let header_tmpl = if page.is_chapter_start {
                &self.config.chapter_start_header
            } else if !self.config.duplex_odd_even || side.is_recto() {
                &self.config.recto_header
            } else {
                &self.config.verso_header
            };

            let footer_tmpl = if page.is_chapter_start {
                &self.config.chapter_start_footer
            } else if !self.config.duplex_odd_even || side.is_recto() {
                &self.config.recto_footer
            } else {
                &self.config.verso_footer
            };

            let header = if suppress_header {
                ResolvedChromeBand {
                    suppressed: true,
                    ..ResolvedChromeBand::default()
                }
            } else {
                self.resolve_band(
                    header_tmpl,
                    &effective_pages,
                    idx,
                    &effective_meta,
                    self.config.header_rule_thickness_px,
                )
            };

            let footer = if suppress_footer {
                ResolvedChromeBand {
                    suppressed: true,
                    ..ResolvedChromeBand::default()
                }
            } else {
                self.resolve_band(
                    footer_tmpl,
                    &effective_pages,
                    idx,
                    &effective_meta,
                    self.config.footer_rule_thickness_px,
                )
            };

            let guide_words = self
                .config
                .dictionary_guide_words
                .as_ref()
                .and_then(|gw_cfg| resolve_dictionary_guide_words(&effective_pages, idx, gw_cfg));

            resolved_pages.push(ResolvedPageRunningChrome {
                physical_page_index: idx,
                physical_page_number: (idx as u32) + 1,
                display_page: page.display_page.clone(),
                chapter_id: page.chapter_id.clone(),
                side,
                is_chapter_start: page.is_chapter_start,
                is_blank_inserted: false,
                header,
                footer,
                guide_words,
                blank_page_notice: None,
                left_margin_px,
                right_margin_px,
            });
        }

        let fp = fingerprint_running_headers(&resolved_pages);
        RunningHeaderOutput {
            pages: resolved_pages,
            blank_pages_inserted,
            suppressed_header_pages,
            content_fingerprint: fp,
        }
    }

    fn compute_margins_for_side(&self, side: DuplexPageSide) -> (f64, f64) {
        let inner = self.config.inner_margin_px + self.config.binding_gutter_px.max(0.0);
        let outer = self.config.outer_margin_px;
        if !self.config.mirror_margins || side.is_recto() {
            // Recto (odd/right page): spine is on the LEFT, fore-edge on the RIGHT.
            (inner, outer)
        } else {
            // Verso (even/left page): fore-edge is on the LEFT, spine on the RIGHT.
            (outer, inner)
        }
    }

    fn resolve_band(
        &self,
        tmpl: &HeaderFooterTemplate,
        all_pages: &[PageRunningInput],
        page_idx: usize,
        meta: &BookMetadataContext,
        rule_px: f64,
    ) -> ResolvedChromeBand {
        let left = resolve_token_list(&tmpl.left, all_pages, page_idx, meta);
        let center = resolve_token_list(&tmpl.center, all_pages, page_idx, meta);
        let right = resolve_token_list(&tmpl.right, all_pages, page_idx, meta);
        let rule_tenths = if left.is_empty() && center.is_empty() && right.is_empty() {
            0
        } else {
            (rule_px.max(0.0) * 10.0).round() as u32
        };
        ResolvedChromeBand {
            left,
            center,
            right,
            suppressed: false,
            rule_thickness_px_tenths: rule_tenths,
        }
    }
}

/// Resolve a single [`StyleRefQuery`] at physical page index `page_idx` across `all_pages`.
pub fn resolve_style_ref(
    query: &StyleRefQuery,
    all_pages: &[PageRunningInput],
    page_idx: usize,
) -> Option<String> {
    let page = all_pages.get(page_idx)?;
    if page.is_blank_inserted {
        return None;
    }
    if query.suppress_on_chapter_start && page.is_chapter_start {
        return None;
    }

    let matched: Option<&PageStyleEntry> = match query.search_mode {
        StyleRefSearchMode::FirstOnPage => find_first_on_page(page, &query.target_style)
            .or_else(|| find_last_on_previous_pages(all_pages, page_idx, &query.target_style)),
        StyleRefSearchMode::LastOnPage | StyleRefSearchMode::SearchFromBottom => {
            find_last_on_page(page, &query.target_style)
                .or_else(|| find_last_on_previous_pages(all_pages, page_idx, &query.target_style))
        }
        StyleRefSearchMode::FirstOnSpread => {
            let (s_start, s_end) = spread_bounds(all_pages.len(), page_idx);
            let mut found = None;
            for p in &all_pages[s_start..=s_end] {
                if let Some(hit) = find_first_on_page(p, &query.target_style) {
                    found = Some(hit);
                    break;
                }
            }
            found.or_else(|| find_last_on_previous_pages(all_pages, s_start, &query.target_style))
        }
        StyleRefSearchMode::LastOnSpread => {
            let (s_start, s_end) = spread_bounds(all_pages.len(), page_idx);
            let mut found = None;
            for p in all_pages[s_start..=s_end].iter().rev() {
                if let Some(hit) = find_last_on_page(p, &query.target_style) {
                    found = Some(hit);
                    break;
                }
            }
            found.or_else(|| find_last_on_previous_pages(all_pages, s_start, &query.target_style))
        }
    };

    let matched = matched.or_else(|| {
        if query.search_forward_if_missing {
            find_first_on_following_pages(all_pages, page_idx, &query.target_style)
        } else {
            None
        }
    });

    match matched {
        Some(entry) => Some(format_style_ref_entry(entry, query)),
        None => query.fallback_text.clone(),
    }
}

/// Resolve dictionary guide words (`first — last`) for `page_idx` in multi-column reading order.
pub fn resolve_dictionary_guide_words(
    all_pages: &[PageRunningInput],
    page_idx: usize,
    cfg: &DictionaryGuideWordConfig,
) -> Option<DictionaryGuideWordPair> {
    let page = all_pages.get(page_idx)?;
    if page.is_blank_inserted {
        return None;
    }

    let on_page = sorted_matching_entries(page, &cfg.headword_style);
    if let (Some(first), Some(last)) = (on_page.first(), on_page.last()) {
        let f_txt = first.text.trim().to_string();
        let l_txt = last.text.trim().to_string();
        let same = f_txt == l_txt;
        let formatted = if same && cfg.collapse_identical_pair {
            f_txt.clone()
        } else {
            format!("{}{}{}", f_txt, cfg.separator, l_txt)
        };
        return Some(DictionaryGuideWordPair {
            first_headword: f_txt,
            last_headword: l_txt,
            formatted,
            is_single_entry_page: same,
            carried_from_previous_page: false,
        });
    }

    // No new headword starts on this page: carry the last headword from preceding pages.
    if cfg.track_carried_entry
        && let Some(prev) = find_last_on_previous_pages(all_pages, page_idx, &cfg.headword_style)
    {
        let txt = prev.text.trim().to_string();
        return Some(DictionaryGuideWordPair {
            first_headword: txt.clone(),
            last_headword: txt.clone(),
            formatted: txt,
            is_single_entry_page: true,
            carried_from_previous_page: true,
        });
    }
    None
}

fn resolve_token_list(
    tokens: &[HeaderFooterToken],
    all_pages: &[PageRunningInput],
    page_idx: usize,
    meta: &BookMetadataContext,
) -> String {
    let page = match all_pages.get(page_idx) {
        Some(p) => p,
        None => return String::new(),
    };
    let mut out = String::new();
    for tok in tokens {
        match tok {
            HeaderFooterToken::Literal(s) => out.push_str(s),
            HeaderFooterToken::BookTitle => out.push_str(&meta.book_title),
            HeaderFooterToken::BookAuthor => out.push_str(&meta.book_author),
            HeaderFooterToken::ChapterTitle => out.push_str(&page.chapter_title),
            HeaderFooterToken::ChapterShortTitle => {
                if !page.chapter_short_title.trim().is_empty() {
                    out.push_str(&page.chapter_short_title);
                } else {
                    out.push_str(&page.chapter_title);
                }
            }
            HeaderFooterToken::ChapterNumber => out.push_str(&page.chapter_number),
            HeaderFooterToken::PageNumber => out.push_str(&page.display_page),
            HeaderFooterToken::TotalPages => out.push_str(&meta.total_pages.max(1).to_string()),
            HeaderFooterToken::SectionPages => out.push_str(&page.section_pages.max(1).to_string()),
            HeaderFooterToken::StyleRef(q) => {
                if let Some(s) = resolve_style_ref(q, all_pages, page_idx) {
                    out.push_str(&s);
                }
            }
            HeaderFooterToken::DictionaryRange {
                style_name,
                separator,
            } => {
                let gw_cfg = DictionaryGuideWordConfig {
                    headword_style: style_name.clone(),
                    separator: separator.clone(),
                    collapse_identical_pair: true,
                    track_carried_entry: true,
                };
                if let Some(pair) = resolve_dictionary_guide_words(all_pages, page_idx, &gw_cfg) {
                    out.push_str(&pair.formatted);
                }
            }
        }
    }
    out.trim().to_string()
}

fn sorted_matching_entries<'a>(
    page: &'a PageRunningInput,
    target_style: &str,
) -> Vec<&'a PageStyleEntry> {
    let mut matches: Vec<&PageStyleEntry> = page
        .style_entries
        .iter()
        .filter(|e| style_ref_name_matches(&e.style_name, target_style))
        .collect();
    // Multi-column reading order: column 0 top-to-bottom, then column 1, etc.
    matches.sort_by(|a, b| {
        a.column_index
            .cmp(&b.column_index)
            .then_with(|| a.y_px.total_cmp(&b.y_px))
            .then_with(|| a.order_in_page.cmp(&b.order_in_page))
    });
    matches
}

fn find_first_on_page<'a>(
    page: &'a PageRunningInput,
    target_style: &str,
) -> Option<&'a PageStyleEntry> {
    sorted_matching_entries(page, target_style)
        .into_iter()
        .next()
}

fn find_last_on_page<'a>(
    page: &'a PageRunningInput,
    target_style: &str,
) -> Option<&'a PageStyleEntry> {
    sorted_matching_entries(page, target_style)
        .into_iter()
        .next_back()
}

fn find_last_on_previous_pages<'a>(
    all_pages: &'a [PageRunningInput],
    page_idx: usize,
    target_style: &str,
) -> Option<&'a PageStyleEntry> {
    for prev in all_pages[..page_idx].iter().rev() {
        if prev.is_blank_inserted {
            continue;
        }
        if let Some(hit) = find_last_on_page(prev, target_style) {
            return Some(hit);
        }
    }
    None
}

fn find_first_on_following_pages<'a>(
    all_pages: &'a [PageRunningInput],
    page_idx: usize,
    target_style: &str,
) -> Option<&'a PageStyleEntry> {
    if page_idx + 1 >= all_pages.len() {
        return None;
    }
    for next in &all_pages[(page_idx + 1)..] {
        if next.is_blank_inserted {
            continue;
        }
        if let Some(hit) = find_first_on_page(next, target_style) {
            return Some(hit);
        }
    }
    None
}

fn spread_bounds(total_pages: usize, page_idx: usize) -> (usize, usize) {
    if total_pages == 0 {
        return (0, 0);
    }
    // Page 0 (physical page 1, Recto) sits alone on the opening spread;
    // subsequent facing spreads are (1, 2), (3, 4), (5, 6), ...
    if page_idx == 0 {
        return (0, 0);
    }
    let verso_idx = if page_idx % 2 == 1 {
        page_idx
    } else {
        page_idx - 1
    };
    let recto_idx = (verso_idx + 1).min(total_pages - 1);
    (verso_idx, recto_idx)
}

/// Match style names supporting Korean/English HWP/OOXML canonical aliases
/// (e.g., `"Heading 1"` matches `"개요 1"`, `"제목 1"`, `"H1"`).
pub fn style_ref_name_matches(actual: &str, target: &str) -> bool {
    let a = actual.trim();
    let t = target.trim();
    if a.eq_ignore_ascii_case(t) {
        return true;
    }
    if let (Some(la), Some(lt)) = (canonical_heading_alias(a), canonical_heading_alias(t)) {
        return la == lt;
    }
    is_dictionary_style_alias(a) && is_dictionary_style_alias(t)
}

fn canonical_heading_alias(s: &str) -> Option<u8> {
    let lower = s.trim().to_ascii_lowercase();
    for prefix in ["heading ", "heading", "개요 ", "개요", "제목 ", "제목", "h"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && let Ok(n) = rest.trim().parse::<u8>()
            && (1..=6).contains(&n)
        {
            return Some(n);
        }
    }
    None
}

fn is_dictionary_style_alias(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "dictionaryentry" | "dictionary entry" | "headword" | "entry" | "표제어" | "사전표제어"
    )
}

fn format_style_ref_entry(entry: &PageStyleEntry, query: &StyleRefQuery) -> String {
    let mut text = match &query.display_mode {
        StyleRefDisplayMode::ParagraphText => entry.text.trim().to_string(),
        StyleRefDisplayMode::ParagraphNumberOnly => entry
            .number_text
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string(),
        StyleRefDisplayMode::NumberAndText => match entry.number_text.as_deref() {
            Some(num) if !num.trim().is_empty() => format!("{} {}", num.trim(), entry.text.trim()),
            _ => entry.text.trim().to_string(),
        },
        StyleRefDisplayMode::Truncated {
            max_chars,
            ellipsis,
        } => {
            let raw = entry.text.trim();
            let count = raw.chars().count();
            if count <= *max_chars || *max_chars == 0 {
                raw.to_string()
            } else {
                let prefix: String = raw.chars().take(*max_chars).collect();
                format!("{}{}", prefix.trim_end(), ellipsis)
            }
        }
    };

    if query.strip_trailing_punctuation {
        text = text
            .trim_end_matches([':', '.', ';', '—', '–', '-', ' '])
            .to_string();
    }

    match query.case_transform {
        HeaderCaseTransform::None => text,
        HeaderCaseTransform::Uppercase => text.to_uppercase(),
        HeaderCaseTransform::Lowercase => text.to_lowercase(),
        HeaderCaseTransform::TitleCase => to_title_case(&text),
    }
}

fn to_title_case(s: &str) -> String {
    s.split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(&chars.as_str().to_lowercase());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn fingerprint_running_headers(pages: &[ResolvedPageRunningChrome]) -> u64 {
    let mut buf = Vec::with_capacity(pages.len() * 48 + 32);
    buf.extend_from_slice(&(pages.len() as u64).to_le_bytes());
    for p in pages {
        buf.push(if p.side.is_recto() { 1 } else { 0 });
        buf.push(if p.is_blank_inserted { 1 } else { 0 });
        buf.extend_from_slice(p.display_page.as_bytes());
        buf.push(b'|');
        buf.extend_from_slice(p.header.left.as_bytes());
        buf.push(b'/');
        buf.extend_from_slice(p.header.center.as_bytes());
        buf.push(b'/');
        buf.extend_from_slice(p.header.right.as_bytes());
        buf.push(b'|');
        buf.extend_from_slice(p.footer.left.as_bytes());
        buf.push(b'/');
        buf.extend_from_slice(p.footer.center.as_bytes());
        buf.push(b'/');
        buf.extend_from_slice(p.footer.right.as_bytes());
        buf.push(b'\n');
    }
    fnv1a_64(&buf)
}

//! Automatic Table of Contents (`차례`), List of Figures (`그림 차례`),
//! List of Tables (`표 차례`), and List of Equations (`수식 차례`) generator.
//!
//! Capabilities:
//! - Multi-level heading hierarchy scanner (`1..=6`) with custom outline style mappings
//!   (Korean `개요 1`..`개요 6`, `제목 1`..`제목 6`, English `Heading 1`..`Heading 6`,
//!   `Chapter`, `Appendix`, plus user-defined [`CustomOutlineStyleRule`]s).
//! - Direct [`crate::model::Document`] heading and caption extraction as well as
//!   structured [`BookHeadingItem`] / [`BookCaptionItem`] book-pipeline ingestion.
//! - Right-aligned page-number leader lines (`Dot`, `SpacedDot`, `Dash`, `Underscore`,
//!   `MiddleDot`, `Custom`, `None`) with proportional CJK/Latin advance width metrics,
//!   hanging-indent multi-line wrapping, and per-level indentation.
//! - Multi-column balanced TOC layouts (`SingleColumn` and `MultiColumn`) with top-level
//!   widow/orphan keep-with-child guards and exact paginated page counts.
//! - Chapter-prefixed numbering (`2-14`, `A-3`, `2.14`) using Hancom [`NumberFormat`].
//! - Deterministic [`TocHyperlink`] anchor bindings and [`BookmarkNode`] PDF outline trees.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use crate::model::{Document, HeadingKind, InlineControl, NumberFormat, Paragraph};
use crate::paint::{BookmarkNode, fnv1a_64};
use crate::renderer::layout_v2::cross_ref::TocEntry;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default minimum visual gap (px) between the end of title text and the leader start.
pub const DEFAULT_LEADER_PRE_GAP_PX: f64 = 6.0;
/// Default minimum visual gap (px) between the leader end and the right-aligned page number.
pub const DEFAULT_LEADER_POST_GAP_PX: f64 = 6.0;
/// Maximum outline heading level supported by Hancom & book TOC generators (`1..=6`).
pub const MAX_OUTLINE_LEVEL: u8 = 6;

/// Kind of generated front-matter or back-matter list.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub enum BookListKind {
    /// Table of Contents (`차례` / `목차`).
    #[default]
    TableOfContents,
    /// List of Figures (`그림 차례`).
    ListOfFigures,
    /// List of Tables (`표 차례`).
    ListOfTables,
    /// List of Equations (`수식 차례`).
    ListOfEquations,
    /// List of Code Listings (`코드 차례`).
    ListOfListings,
}

impl BookListKind {
    /// Canonical Korean heading title for this list kind.
    pub const fn default_korean_title(self) -> &'static str {
        match self {
            Self::TableOfContents => "차례",
            Self::ListOfFigures => "그림 차례",
            Self::ListOfTables => "표 차례",
            Self::ListOfEquations => "수식 차례",
            Self::ListOfListings => "코드 차례",
        }
    }

    /// Canonical English heading title for this list kind.
    pub const fn default_english_title(self) -> &'static str {
        match self {
            Self::TableOfContents => "Table of Contents",
            Self::ListOfFigures => "List of Figures",
            Self::ListOfTables => "List of Tables",
            Self::ListOfEquations => "List of Equations",
            Self::ListOfListings => "List of Listings",
        }
    }

    /// Stable machine identifier used for anchors and dependency tracking.
    pub const fn key(self) -> &'static str {
        match self {
            Self::TableOfContents => "toc",
            Self::ListOfFigures => "lof",
            Self::ListOfTables => "lot",
            Self::ListOfEquations => "loe",
            Self::ListOfListings => "lol",
        }
    }
}

/// Caption category tracked for LOF / LOT / LOE / LOL extraction.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub enum CaptionKind {
    #[default]
    Figure,
    Table,
    Equation,
    Listing,
    Custom(String),
}

impl CaptionKind {
    /// Default Korean label prefix (`그림`, `표`, `수식`, `코드`).
    pub fn default_korean_label(&self) -> &str {
        match self {
            Self::Figure => "그림",
            Self::Table => "표",
            Self::Equation => "식",
            Self::Listing => "코드",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Default English label prefix (`Figure`, `Table`, `Equation`, `Listing`).
    pub fn default_english_label(&self) -> &str {
        match self {
            Self::Figure => "Figure",
            Self::Table => "Table",
            Self::Equation => "Equation",
            Self::Listing => "Listing",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Map this caption kind to its corresponding [`BookListKind`], if standard.
    pub fn to_list_kind(&self) -> Option<BookListKind> {
        match self {
            Self::Figure => Some(BookListKind::ListOfFigures),
            Self::Table => Some(BookListKind::ListOfTables),
            Self::Equation => Some(BookListKind::ListOfEquations),
            Self::Listing => Some(BookListKind::ListOfListings),
            Self::Custom(_) => None,
        }
    }
}

/// Visual leader character style connecting a TOC/LOF/LOT entry title to its page number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LeaderStyle {
    /// Dense dot leader (`........`).
    #[default]
    Dot,
    /// Spaced dot leader (`. . . . `).
    SpacedDot,
    /// Hyphen / dash leader (`--------`).
    Dash,
    /// Underscore baseline leader (`________`).
    Underscore,
    /// Korean / CJK middle-dot leader (`········`).
    MiddleDot,
    /// Custom repeated character.
    Custom(char),
    /// No leader glyphs (whitespace separation only).
    None,
}

impl LeaderStyle {
    /// Unit pattern string repeated to fill the leader span.
    pub fn unit_str(self) -> String {
        match self {
            Self::Dot => ".".to_string(),
            Self::SpacedDot => ". ".to_string(),
            Self::Dash => "-".to_string(),
            Self::Underscore => "_".to_string(),
            Self::MiddleDot => "·".to_string(),
            Self::Custom(ch) => ch.to_string(),
            Self::None => String::new(),
        }
    }

    /// Approximate advance width of one leader unit as a ratio of font size (`em`).
    pub const fn unit_width_em(self) -> f64 {
        match self {
            Self::Dot => 0.28,
            Self::SpacedDot => 0.56,
            Self::Dash => 0.38,
            Self::Underscore => 0.52,
            Self::MiddleDot => 0.50,
            Self::Custom(_) => 0.50,
            Self::None => 0.0,
        }
    }
}

/// Format for prefixing chapter numbers onto page numbers or caption numbers (e.g., `2-14`, `A.3`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ChapterPrefixFormat {
    /// Plain numbering with no chapter prefix (`14`).
    #[default]
    None,
    /// Hyphen separator (`2-14`, standard Korean technical books).
    Hyphen,
    /// Period separator (`2.14`).
    Dot,
    /// Colon separator (`2:14`).
    Colon,
    /// Custom separator string between chapter label and item/page number.
    Custom(String),
}

impl ChapterPrefixFormat {
    /// Separator string inserted between chapter number and local number.
    pub fn separator(&self) -> Option<&str> {
        match self {
            Self::None => None,
            Self::Hyphen => Some("-"),
            Self::Dot => Some("."),
            Self::Colon => Some(":"),
            Self::Custom(sep) => Some(sep.as_str()),
        }
    }

    /// Format a chapter-prefixed number using the given [`NumberFormat`].
    pub fn format_prefixed(
        &self,
        chapter_label: Option<&str>,
        number: u32,
        num_format: NumberFormat,
    ) -> String {
        let formatted_num = num_format.format_number(number.max(1), None);
        match (self.separator(), chapter_label) {
            (Some(sep), Some(ch)) if !ch.trim().is_empty() => {
                format!("{}{}{}", ch.trim(), sep, formatted_num)
            }
            _ => formatted_num,
        }
    }
}

/// Multi-column layout specification for generated TOC / LOF / LOT / LOE pages.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum TocColumnLayout {
    /// Traditional full-width single-column list.
    #[default]
    SingleColumn,
    /// Multi-column list with optional final-page column balancing.
    MultiColumn {
        /// Number of columns (`2..=4`).
        columns: usize,
        /// Inter-column gutter in pixels.
        gutter_px: f64,
        /// Whether to balance column heights on the final page.
        balance: bool,
    },
}

impl TocColumnLayout {
    /// Effective column count clamped to `1..=4`.
    pub fn column_count(self) -> usize {
        match self {
            Self::SingleColumn => 1,
            Self::MultiColumn { columns, .. } => columns.clamp(1, 4),
        }
    }

    /// Inter-column gutter in pixels (`0.0` for single column).
    pub fn gutter_px(self) -> f64 {
        match self {
            Self::SingleColumn => 0.0,
            Self::MultiColumn { gutter_px, .. } => gutter_px.max(0.0),
        }
    }

    /// Whether final-page column balancing is requested.
    pub fn should_balance(self) -> bool {
        match self {
            Self::SingleColumn => false,
            Self::MultiColumn { balance, .. } => balance,
        }
    }
}

/// Custom rule mapping a document style name (Korean or English) or style ID to an outline level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomOutlineStyleRule {
    /// Style name pattern matched case-insensitively (e.g., `"부록 제목"`, `"PartTitle"`).
    pub style_name: String,
    /// Optional explicit style ID match in `DocInfo.styles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id: Option<u16>,
    /// Assigned 1-based outline heading level (`1..=6`).
    pub level: u8,
    /// Whether entries matched by this style are included in the generated TOC.
    pub include_in_toc: bool,
    /// Optional prefix prepended when rendering the TOC entry (e.g., `"부록 "`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_prefix: Option<String>,
}

/// Visual styling specification for one outline level (`1..=6`) inside a TOC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TocLevelStyle {
    /// 1-based outline level (`1..=6`).
    pub level: u8,
    /// Left indentation in pixels for this level.
    pub indent_px: f64,
    /// Font size in pixels.
    pub font_size_px: f64,
    /// Line height in pixels.
    pub line_height_px: f64,
    /// Extra vertical spacing above entries at this level (px).
    pub space_before_px: f64,
    /// Extra vertical spacing below entries at this level (px).
    pub space_after_px: f64,
    /// Whether this level renders bold.
    pub bold: bool,
    /// Whether this level renders italic.
    pub italic: bool,
    /// Leader style for this level.
    pub leader: LeaderStyle,
    /// Whether to display the right-aligned page number for this level.
    pub show_page_number: bool,
}

impl TocLevelStyle {
    /// Default book typography preset for 1-based level `1..=6`.
    pub fn default_for_level(level: u8) -> Self {
        let lv = level.clamp(1, MAX_OUTLINE_LEVEL);
        match lv {
            1 => Self {
                level: 1,
                indent_px: 0.0,
                font_size_px: 13.5,
                line_height_px: 22.0,
                space_before_px: 8.0,
                space_after_px: 2.0,
                bold: true,
                italic: false,
                leader: LeaderStyle::Dot,
                show_page_number: true,
            },
            2 => Self {
                level: 2,
                indent_px: 18.0,
                font_size_px: 12.0,
                line_height_px: 19.0,
                space_before_px: 2.0,
                space_after_px: 1.0,
                bold: false,
                italic: false,
                leader: LeaderStyle::Dot,
                show_page_number: true,
            },
            3 => Self {
                level: 3,
                indent_px: 36.0,
                font_size_px: 11.0,
                line_height_px: 17.5,
                space_before_px: 0.0,
                space_after_px: 0.5,
                bold: false,
                italic: false,
                leader: LeaderStyle::Dot,
                show_page_number: true,
            },
            _ => Self {
                level: lv,
                indent_px: f64::from(lv - 1) * 16.0,
                font_size_px: 10.5,
                line_height_px: 16.5,
                space_before_px: 0.0,
                space_after_px: 0.0,
                bold: false,
                italic: lv >= 5,
                leader: LeaderStyle::Dot,
                show_page_number: true,
            },
        }
    }
}

/// Complete configuration for generating a TOC, LOF, LOT, or LOE list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TocListConfig {
    /// List kind (`TableOfContents`, `ListOfFigures`, `ListOfTables`, `ListOfEquations`).
    pub kind: BookListKind,
    /// Displayed heading title at the top of the first list page (e.g., `"차례"`, `"그림 차례"`).
    pub title: String,
    /// Minimum 1-based outline level included (`1..=6`, default `1`).
    pub min_level: u8,
    /// Maximum 1-based outline level included (`1..=6`, default `3`).
    pub max_level: u8,
    /// Page dimensions and content area used for pagination and right-aligned tab stops.
    pub page_width_px: f64,
    pub page_height_px: f64,
    pub content_rect: RectPx,
    /// Height reserved for the list heading banner on the first page (px).
    pub title_banner_height_px: f64,
    /// Column layout (`SingleColumn` or `MultiColumn`).
    pub column_layout: TocColumnLayout,
    /// Default leader style (used when a level style override is not provided or for LOF/LOT).
    pub default_leader: LeaderStyle,
    /// Chapter-prefixed page number format (`None`, `Hyphen` -> `2-14`, `Dot` -> `2.14`).
    pub page_number_prefix: ChapterPrefixFormat,
    /// Chapter-prefixed caption number format for LOF/LOT/LOE (`2-1`, `3.2`).
    pub caption_number_prefix: ChapterPrefixFormat,
    /// Page number format for display strings.
    pub page_number_format: NumberFormat,
    /// Per-level styling rules (`1..=6`).
    pub level_styles: Vec<TocLevelStyle>,
    /// Custom style-to-outline-level rules.
    pub custom_style_rules: Vec<CustomOutlineStyleRule>,
    /// Keep a level-1 entry with its immediately following child entry across page/column breaks.
    pub keep_top_level_with_child: bool,
    /// Include heading numbers (e.g. `1.2 `) before heading titles.
    pub include_heading_numbers: bool,
    /// Minimum gap between title text and leader glyphs (px).
    pub leader_pre_gap_px: f64,
    /// Minimum gap between leader glyphs and right-aligned page number (px).
    pub leader_post_gap_px: f64,
    /// Hanging indent applied to wrapped continuation lines of long titles (px).
    pub wrap_hanging_indent_px: f64,
    /// Enable hyperlink anchor generation on every list entry.
    pub enable_hyperlinks: bool,
}

impl Default for TocListConfig {
    fn default() -> Self {
        Self::default_toc()
    }
}

impl TocListConfig {
    /// Standard A4 Korean/English Table of Contents configuration (`levels 1..=3`, dot leaders).
    pub fn default_toc() -> Self {
        Self::for_kind(BookListKind::TableOfContents, "차례")
    }

    /// Standard List of Figures (`그림 차례`) configuration.
    pub fn default_lof() -> Self {
        Self::for_kind(BookListKind::ListOfFigures, "그림 차례")
    }

    /// Standard List of Tables (`표 차례`) configuration.
    pub fn default_lot() -> Self {
        Self::for_kind(BookListKind::ListOfTables, "표 차례")
    }

    /// Standard List of Equations (`수식 차례`) configuration.
    pub fn default_loe() -> Self {
        Self::for_kind(BookListKind::ListOfEquations, "수식 차례")
    }

    /// Build a default configuration for a specific [`BookListKind`] and title.
    pub fn for_kind(kind: BookListKind, title: impl Into<String>) -> Self {
        let level_styles = (1..=MAX_OUTLINE_LEVEL)
            .map(TocLevelStyle::default_for_level)
            .collect();
        Self {
            kind,
            title: title.into(),
            min_level: 1,
            max_level: 3,
            page_width_px: 793.7,
            page_height_px: 1122.5,
            content_rect: RectPx {
                x: 75.6,
                y: 75.6,
                width: 642.5,
                height: 971.3,
            },
            title_banner_height_px: 52.0,
            column_layout: TocColumnLayout::SingleColumn,
            default_leader: LeaderStyle::Dot,
            page_number_prefix: ChapterPrefixFormat::None,
            caption_number_prefix: ChapterPrefixFormat::Hyphen,
            page_number_format: NumberFormat::Digit,
            level_styles,
            custom_style_rules: Vec::new(),
            keep_top_level_with_child: true,
            include_heading_numbers: true,
            leader_pre_gap_px: DEFAULT_LEADER_PRE_GAP_PX,
            leader_post_gap_px: DEFAULT_LEADER_POST_GAP_PX,
            wrap_hanging_indent_px: 16.0,
            enable_hyperlinks: true,
        }
    }

    /// Look up the effective [`TocLevelStyle`] for a 1-based outline level.
    pub fn style_for_level(&self, level: u8) -> TocLevelStyle {
        let lv = level.clamp(1, MAX_OUTLINE_LEVEL);
        if let Some(found) = self.level_styles.iter().find(|s| s.level == lv) {
            return found.clone();
        }
        let mut fallback = TocLevelStyle::default_for_level(lv);
        fallback.leader = self.default_leader;
        fallback
    }

    /// Apply a uniform [`LeaderStyle`] across `default_leader` and all configured level styles.
    pub fn with_leader_style(mut self, leader: LeaderStyle) -> Self {
        self.default_leader = leader;
        for ls in &mut self.level_styles {
            ls.leader = leader;
        }
        self
    }

    /// Configure multi-column TOC pagination.
    pub fn with_multi_column(mut self, columns: usize, gutter_px: f64, balance: bool) -> Self {
        self.column_layout = TocColumnLayout::MultiColumn {
            columns: columns.clamp(1, 4),
            gutter_px: gutter_px.max(0.0),
            balance,
        };
        self
    }
}

/// Source heading record fed into [`TocListGenerator`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookHeadingItem {
    /// Deterministic target anchor ID (e.g., `"sec-2-1"` or `"h-ch2-p4"`).
    pub anchor_id: String,
    /// Owning chapter identifier.
    pub chapter_id: String,
    /// Optional chapter display label for chapter-prefixed numbering (`"2"`, `"A"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    /// 1-based outline heading level (`1..=6`).
    pub level: u8,
    /// Optional explicit heading number string (e.g., `"2.1.3"`). If `None`, auto-numbered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_text: Option<String>,
    /// Heading title text.
    pub title: String,
    /// Source style name if available (e.g., `"개요 1"`, `"Heading 2"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_name: Option<String>,
    /// 0-based physical page index inside the composed book.
    pub page_index: usize,
    /// 1-based logical display page number (global or chapter-local).
    pub page_number: u32,
    /// Optional pre-formatted display page string (e.g., `"iv"` for front matter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_page_override: Option<String>,
    /// Vertical offset of the heading on its target page (px).
    pub y_px: f64,
    /// Whether this heading is excluded from TOC (e.g., unnumbered epigraph).
    #[serde(default)]
    pub suppress_from_toc: bool,
}

/// Source caption record (Figure, Table, Equation, Listing) fed into [`TocListGenerator`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookCaptionItem {
    /// Deterministic target anchor ID (e.g., `"fig-2-1"`, `"tbl-3-4"`).
    pub anchor_id: String,
    /// Owning chapter identifier.
    pub chapter_id: String,
    /// Optional chapter display label for chapter-prefixed numbering (`"2"`, `"A"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    /// Caption category (`Figure`, `Table`, `Equation`, `Listing`, `Custom`).
    pub kind: CaptionKind,
    /// Optional explicit label prefix (e.g., `"그림"`, `"Table"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_override: Option<String>,
    /// Optional explicit sequence number inside the chapter or book.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_override: Option<u32>,
    /// Caption title / descriptive text.
    pub title: String,
    /// 0-based physical page index.
    pub page_index: usize,
    /// 1-based display page number.
    pub page_number: u32,
    /// Optional pre-formatted display page string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_page_override: Option<String>,
    /// Vertical offset on the target page (px).
    pub y_px: f64,
}

/// Interactive hyperlink destination bound to a generated TOC / LOF / LOT / LOE entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TocHyperlink {
    /// Target anchor ID inside the book (`#anchor_id`).
    pub anchor_id: String,
    /// Target chapter identifier.
    pub target_chapter_id: String,
    /// 0-based target physical page index.
    pub target_page_index: usize,
    /// Formatted display page string shown at the right edge of the entry.
    pub target_display_page: String,
    /// Target vertical scroll position on the destination page (px).
    pub target_y_px: f64,
    /// Clickable bounding box of the entry on its TOC page (px).
    pub link_rect: RectPx,
}

/// Computed leader geometry for a single TOC/LOF/LOT line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputedLeaderRun {
    /// Leader style applied.
    pub style: LeaderStyle,
    /// Horizontal start position of the leader run relative to the column left edge (px).
    pub start_x_px: f64,
    /// Horizontal end position of the leader run relative to the column left edge (px).
    pub end_x_px: f64,
    /// Number of repeated leader units placed.
    pub unit_count: usize,
    /// Exact materialized leader string (e.g., `"................"`).
    pub text: String,
}

/// A single laid-out TOC / LOF / LOT / LOE entry (which may wrap across 1+ visual lines).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratedListEntry {
    /// 0-based sequential entry index inside the list.
    pub entry_index: usize,
    /// 1-based outline level (`1..=6` for TOC, `1` for LOF/LOT/LOE).
    pub level: u8,
    /// Resolved number/label prefix (e.g., `"2.1"`, `"그림 2-3"`, `"표 1-1"`).
    pub prefix_label: String,
    /// Entry title text (without prefix).
    pub title: String,
    /// Wrapped visual title lines (the final line carries the leader and right-aligned page number).
    pub wrapped_lines: Vec<String>,
    /// Formatted right-aligned page number string (e.g., `"14"`, `"2-14"`, `"iv"`).
    pub display_page: String,
    /// Computed leader line run placed on the last wrapped line.
    pub leader: ComputedLeaderRun,
    /// Left indentation (px).
    pub indent_px: f64,
    /// Font size (px).
    pub font_size_px: f64,
    /// Per-line height (px).
    pub line_height_px: f64,
    /// Space before entry (px).
    pub space_before_px: f64,
    /// Space after entry (px).
    pub space_after_px: f64,
    /// Total vertical height occupied by this entry including spacing (px).
    pub total_height_px: f64,
    /// Bold flag.
    pub bold: bool,
    /// Italic flag.
    pub italic: bool,
    /// Hyperlink binding to the destination anchor (when enabled).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hyperlink: Option<TocHyperlink>,
    /// Formatted plain-text single-line representation (for previews/fields).
    pub rendered_text: String,
}

/// Positioned entry slice placed inside a specific column on a specific list page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedListEntry {
    pub entry: GeneratedListEntry,
    /// X coordinate in page space (px).
    pub x_px: f64,
    /// Y coordinate in page space (px).
    pub y_px: f64,
    /// Column width in pixels.
    pub width_px: f64,
}

/// One vertical column inside a paginated TOC/LOF/LOT/LOE page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratedListColumn {
    pub column_index: usize,
    pub bounds: RectPx,
    pub used_height_px: f64,
    pub entries: Vec<PlacedListEntry>,
}

/// One physical page of a generated TOC, LOF, LOT, or LOE.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratedListPage {
    /// 0-based page offset within this list (`0` = first page carrying the banner title).
    pub local_page_index: usize,
    /// Optional list heading title drawn on page 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner_title: Option<String>,
    /// Columns on this page (length 1 for single-column, 2..=4 for multi-column).
    pub columns: Vec<GeneratedListColumn>,
}

/// Complete output of [`TocListGenerator`] for a single list (TOC, LOF, LOT, or LOE).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeneratedListDocument {
    pub kind: BookListKind,
    pub title: String,
    pub entries: Vec<GeneratedListEntry>,
    pub pages: Vec<GeneratedListPage>,
    /// Total physical pages occupied by this list (`>= 1` if non-empty or forced, `0` if empty).
    pub page_count: usize,
    /// Deterministic 64-bit FNV-1a fingerprint over entries, display pages, and pagination.
    pub content_fingerprint: u64,
}

impl GeneratedListDocument {
    /// Export the generated list as clean aligned plain text (suitable for HWP TOC fields or CLI).
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str(&self.title);
            out.push('\n');
        }
        for entry in &self.entries {
            out.push_str(&entry.rendered_text);
            out.push('\n');
        }
        out
    }

    /// Export the generated list as GitHub-Flavored Markdown with `#anchor` hyperlinks.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str("## ");
            out.push_str(&self.title);
            out.push_str("\n\n");
        }
        for entry in &self.entries {
            let indent = "  ".repeat(usize::from(entry.level.saturating_sub(1)));
            let label = if entry.prefix_label.is_empty() {
                entry.title.clone()
            } else {
                format!("{} {}", entry.prefix_label, entry.title)
            };
            if let Some(ref link) = entry.hyperlink {
                out.push_str(&format!(
                    "{}- [{}](#{}) — {}\n",
                    indent, label, link.anchor_id, entry.display_page
                ));
            } else {
                out.push_str(&format!("{}- {} — {}\n", indent, label, entry.display_page));
            }
        }
        out
    }

    /// Convert TOC entries into legacy [`TocEntry`] items compatible with `layout_v2::cross_ref`.
    pub fn to_legacy_toc_entries(&self) -> Vec<TocEntry> {
        self.entries
            .iter()
            .enumerate()
            .map(|(idx, e)| {
                let (page_idx, y_px, bookmark_name) = match &e.hyperlink {
                    Some(link) => (
                        link.target_page_index,
                        link.target_y_px,
                        Some(link.anchor_id.clone()),
                    ),
                    None => (0, 0.0, None),
                };
                let parsed_page = e.display_page.parse::<u32>().unwrap_or(1);
                TocEntry {
                    level: e.level.saturating_sub(1),
                    title: if e.prefix_label.is_empty() {
                        e.title.clone()
                    } else {
                        format!("{} {}", e.prefix_label, e.title)
                    },
                    section_index: 0,
                    para_index: idx,
                    page_index: page_idx,
                    page_number: parsed_page,
                    y_px,
                    bookmark_name,
                }
            })
            .collect()
    }

    /// Build a hierarchical PDF [`BookmarkNode`] tree from this list's entries, clamped to `total_book_pages`.
    pub fn build_pdf_bookmarks(&self, total_book_pages: usize) -> Vec<BookmarkNode> {
        if total_book_pages == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        let max_page = total_book_pages - 1;
        let mut roots: Vec<BookmarkNode> = Vec::new();
        let mut stack: Vec<(u8, BookmarkNode)> = Vec::new();

        for entry in &self.entries {
            let (page_idx, y_px) = match &entry.hyperlink {
                Some(link) => (
                    link.target_page_index.min(max_page),
                    if link.target_y_px.is_finite() {
                        link.target_y_px.max(0.0)
                    } else {
                        0.0
                    },
                ),
                None => (0, 0.0),
            };
            let title = if entry.prefix_label.is_empty() {
                entry.title.clone()
            } else {
                format!("{} {}", entry.prefix_label, entry.title)
            };
            let node = BookmarkNode::new(title, page_idx, y_px);

            while let Some(&(top_level, _)) = stack.last() {
                if top_level >= entry.level {
                    if let Some((_, finished)) = stack.pop() {
                        if let Some((_, parent)) = stack.last_mut() {
                            parent.children.push(finished);
                        } else {
                            roots.push(finished);
                        }
                    }
                } else {
                    break;
                }
            }
            stack.push((entry.level, node));
        }

        while let Some((_, finished)) = stack.pop() {
            if let Some((_, parent)) = stack.last_mut() {
                parent.children.push(finished);
            } else {
                roots.push(finished);
            }
        }
        roots
    }
}

/// Core generator for TOC (`차례`), LOF (`그림 차례`), LOT (`표 차례`), and LOE (`수식 차례`).
#[derive(Debug, Clone)]
pub struct TocListGenerator {
    config: TocListConfig,
}

impl Default for TocListGenerator {
    fn default() -> Self {
        Self::new(TocListConfig::default_toc())
    }
}

impl TocListGenerator {
    /// Construct a new [`TocListGenerator`] with the specified [`TocListConfig`].
    pub fn new(config: TocListConfig) -> Self {
        Self { config }
    }

    /// Borrow the active configuration.
    pub fn config(&self) -> &TocListConfig {
        &self.config
    }

    /// Generate a complete paginated Table of Contents (`차례`) from book headings.
    pub fn generate_toc(&self, headings: &[BookHeadingItem]) -> GeneratedListDocument {
        let min_lv = self.config.min_level.clamp(1, MAX_OUTLINE_LEVEL);
        let max_lv = self.config.max_level.clamp(min_lv, MAX_OUTLINE_LEVEL);
        let col_width = self.column_width_px();

        let mut counters = [0u32; 6];
        let mut entries = Vec::new();

        for heading in headings {
            if heading.suppress_from_toc {
                continue;
            }
            let (effective_level, custom_prefix) =
                match self.resolve_heading_level_and_prefix(heading) {
                    Some(v) => v,
                    None => continue,
                };
            if effective_level < min_lv || effective_level > max_lv {
                continue;
            }

            let lv_idx = usize::from(effective_level - 1);
            counters[lv_idx] += 1;
            for c in &mut counters[(lv_idx + 1)..] {
                *c = 0;
            }

            let auto_num = format_hierarchical_number(&counters, effective_level);
            let prefix_label = if !self.config.include_heading_numbers {
                custom_prefix.unwrap_or_default()
            } else if let Some(ref explicit) = heading.number_text {
                match custom_prefix {
                    Some(p) => format!("{}{}", p, explicit.trim()),
                    None => explicit.trim().to_string(),
                }
            } else {
                match custom_prefix {
                    Some(p) => format!("{}{}", p, auto_num),
                    None => auto_num,
                }
            };

            let display_page = self.format_entry_page_number(
                heading.chapter_label.as_deref(),
                heading.page_number,
                heading.display_page_override.as_deref(),
            );

            let style = self.config.style_for_level(effective_level);
            let entry = self.build_entry(EntryBuildArgs {
                entry_index: entries.len(),
                level: effective_level,
                prefix_label,
                title: heading.title.trim().to_string(),
                display_page,
                anchor_id: heading.anchor_id.clone(),
                chapter_id: heading.chapter_id.clone(),
                target_page_index: heading.page_index,
                target_y_px: heading.y_px,
                style,
                column_width_px: col_width,
            });
            entries.push(entry);
        }

        self.paginate_entries(entries)
    }

    /// Generate a List of Figures (`그림 차례`), List of Tables (`표 차례`),
    /// List of Equations (`수식 차례`), or List of Listings from caption items.
    pub fn generate_caption_list(
        &self,
        captions: &[BookCaptionItem],
        filter_kind: &CaptionKind,
        prefer_korean_labels: bool,
    ) -> GeneratedListDocument {
        let col_width = self.column_width_px();
        let mut per_chapter_seq: BTreeMap<String, u32> = BTreeMap::new();
        let mut global_seq = 0u32;
        let mut entries = Vec::new();
        let style = self.config.style_for_level(2);
        let list_style = TocLevelStyle {
            level: 1,
            indent_px: 0.0,
            leader: self.config.default_leader,
            ..style
        };

        for caption in captions {
            if &caption.kind != filter_kind {
                continue;
            }
            global_seq += 1;
            let seq = if let Some(explicit) = caption.sequence_override {
                explicit
            } else if self.config.caption_number_prefix != ChapterPrefixFormat::None {
                let c = per_chapter_seq
                    .entry(caption.chapter_id.clone())
                    .or_insert(0);
                *c += 1;
                *c
            } else {
                global_seq
            };

            let label_word = caption.label_override.as_deref().unwrap_or_else(|| {
                if prefer_korean_labels {
                    caption.kind.default_korean_label()
                } else {
                    caption.kind.default_english_label()
                }
            });

            let num_str = self.config.caption_number_prefix.format_prefixed(
                caption.chapter_label.as_deref(),
                seq,
                NumberFormat::Digit,
            );
            let prefix_label = format!("{} {}", label_word.trim(), num_str);

            let display_page = self.format_entry_page_number(
                caption.chapter_label.as_deref(),
                caption.page_number,
                caption.display_page_override.as_deref(),
            );

            let entry = self.build_entry(EntryBuildArgs {
                entry_index: entries.len(),
                level: 1,
                prefix_label,
                title: caption.title.trim().to_string(),
                display_page,
                anchor_id: caption.anchor_id.clone(),
                chapter_id: caption.chapter_id.clone(),
                target_page_index: caption.page_index,
                target_y_px: caption.y_px,
                style: list_style.clone(),
                column_width_px: col_width,
            });
            entries.push(entry);
        }

        self.paginate_entries(entries)
    }

    /// Generate a TOC directly by scanning a [`crate::model::Document`]'s outline headings
    /// and style rules using caller-provided paragraph-to-page mappings (or estimated pages).
    pub fn generate_toc_from_document(
        &self,
        doc: &Document,
        page_lookup: Option<&PageLookupMap>,
    ) -> GeneratedListDocument {
        let headings =
            extract_headings_from_document(doc, &self.config.custom_style_rules, page_lookup);
        self.generate_toc(&headings)
    }

    /// Generate a LOF/LOT/LOE directly by scanning a [`crate::model::Document`].
    pub fn generate_caption_list_from_document(
        &self,
        doc: &Document,
        filter_kind: &CaptionKind,
        prefer_korean_labels: bool,
        page_lookup: Option<&PageLookupMap>,
    ) -> GeneratedListDocument {
        let captions = extract_captions_from_document(doc, page_lookup);
        self.generate_caption_list(&captions, filter_kind, prefer_korean_labels)
    }

    fn resolve_heading_level_and_prefix(
        &self,
        heading: &BookHeadingItem,
    ) -> Option<(u8, Option<String>)> {
        if let Some(ref style_name) = heading.style_name {
            for rule in &self.config.custom_style_rules {
                if style_name_matches(style_name, &rule.style_name) {
                    if !rule.include_in_toc {
                        return None;
                    }
                    return Some((
                        rule.level.clamp(1, MAX_OUTLINE_LEVEL),
                        rule.display_prefix.clone(),
                    ));
                }
            }
            if let Some(inferred) = infer_outline_level_from_style_name(style_name) {
                let lv = if heading.level > 0 {
                    heading.level.clamp(1, MAX_OUTLINE_LEVEL)
                } else {
                    inferred
                };
                return Some((lv, None));
            }
        }
        if heading.level == 0 {
            return None;
        }
        Some((heading.level.clamp(1, MAX_OUTLINE_LEVEL), None))
    }

    fn format_entry_page_number(
        &self,
        chapter_label: Option<&str>,
        page_number: u32,
        display_override: Option<&str>,
    ) -> String {
        if let Some(ov) = display_override {
            let trimmed = ov.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        self.config.page_number_prefix.format_prefixed(
            chapter_label,
            page_number,
            self.config.page_number_format,
        )
    }

    fn column_width_px(&self) -> f64 {
        let cols = self.config.column_layout.column_count();
        let gutter = self.config.column_layout.gutter_px();
        let total_gutter = gutter * (cols.saturating_sub(1) as f64);
        ((self.config.content_rect.width - total_gutter) / (cols as f64)).max(72.0)
    }

    fn build_entry(&self, args: EntryBuildArgs) -> GeneratedListEntry {
        let full_label = if args.prefix_label.is_empty() {
            args.title.clone()
        } else if args.title.is_empty() {
            args.prefix_label.clone()
        } else {
            format!("{} {}", args.prefix_label, args.title)
        };

        let page_num_width = if args.style.show_page_number {
            estimate_text_width_px(&args.display_page, args.style.font_size_px, args.style.bold)
        } else {
            0.0
        };
        let reserved_right = if args.style.show_page_number {
            page_num_width + self.config.leader_pre_gap_px + self.config.leader_post_gap_px + 12.0
        } else {
            0.0
        };

        let usable_first_line = (args.column_width_px - args.style.indent_px - reserved_right)
            .max(args.style.font_size_px * 4.0);
        let usable_cont_line = (args.column_width_px
            - args.style.indent_px
            - self.config.wrap_hanging_indent_px
            - reserved_right)
            .max(args.style.font_size_px * 4.0);

        let wrapped_lines = wrap_toc_text(
            &full_label,
            usable_first_line,
            usable_cont_line,
            args.style.font_size_px,
            args.style.bold,
        );

        let last_line_text = wrapped_lines.last().map(String::as_str).unwrap_or("");
        let last_line_indent = if wrapped_lines.len() > 1 {
            args.style.indent_px + self.config.wrap_hanging_indent_px
        } else {
            args.style.indent_px
        };
        let last_line_w =
            estimate_text_width_px(last_line_text, args.style.font_size_px, args.style.bold);

        let leader = if args.style.show_page_number {
            compute_leader_run(
                args.style.leader,
                last_line_indent + last_line_w + self.config.leader_pre_gap_px,
                (args.column_width_px - page_num_width - self.config.leader_post_gap_px).max(0.0),
                args.style.font_size_px,
            )
        } else {
            ComputedLeaderRun {
                style: LeaderStyle::None,
                start_x_px: last_line_indent + last_line_w,
                end_x_px: last_line_indent + last_line_w,
                unit_count: 0,
                text: String::new(),
            }
        };

        let line_count = wrapped_lines.len().max(1);
        let total_height_px = args.style.space_before_px
            + (line_count as f64) * args.style.line_height_px
            + args.style.space_after_px;

        let indent_spaces = "  ".repeat(usize::from(args.level.saturating_sub(1)));
        let rendered_text = if args.style.show_page_number {
            if leader.text.is_empty() {
                format!("{}{} {}", indent_spaces, full_label, args.display_page)
            } else {
                format!(
                    "{}{} {} {}",
                    indent_spaces, full_label, leader.text, args.display_page
                )
            }
        } else {
            format!("{}{}", indent_spaces, full_label)
        };

        let hyperlink = if self.config.enable_hyperlinks {
            Some(TocHyperlink {
                anchor_id: args.anchor_id,
                target_chapter_id: args.chapter_id,
                target_page_index: args.target_page_index,
                target_display_page: args.display_page.clone(),
                target_y_px: args.target_y_px,
                link_rect: RectPx {
                    x: args.style.indent_px,
                    y: 0.0,
                    width: (args.column_width_px - args.style.indent_px).max(1.0),
                    height: total_height_px,
                },
            })
        } else {
            None
        };

        GeneratedListEntry {
            entry_index: args.entry_index,
            level: args.level,
            prefix_label: args.prefix_label,
            title: args.title,
            wrapped_lines,
            display_page: args.display_page,
            leader,
            indent_px: args.style.indent_px,
            font_size_px: args.style.font_size_px,
            line_height_px: args.style.line_height_px,
            space_before_px: args.style.space_before_px,
            space_after_px: args.style.space_after_px,
            total_height_px,
            bold: args.style.bold,
            italic: args.style.italic,
            hyperlink,
            rendered_text,
        }
    }

    fn paginate_entries(&self, entries: Vec<GeneratedListEntry>) -> GeneratedListDocument {
        if entries.is_empty() {
            let fp = fingerprint_list(self.config.kind, &self.config.title, &[], 0);
            return GeneratedListDocument {
                kind: self.config.kind,
                title: self.config.title.clone(),
                entries,
                pages: Vec::new(),
                page_count: 0,
                content_fingerprint: fp,
            };
        }

        let col_count = self.config.column_layout.column_count();
        let gutter = self.config.column_layout.gutter_px();
        let col_width = self.column_width_px();
        let first_page_top = self.config.content_rect.y + self.config.title_banner_height_px;
        let first_page_col_h =
            (self.config.content_rect.height - self.config.title_banner_height_px).max(36.0);
        let cont_page_top = self.config.content_rect.y;
        let cont_page_col_h = self.config.content_rect.height.max(36.0);

        let mut pages: Vec<GeneratedListPage> = Vec::new();
        let mut cursor = 0usize;
        let total_entries = entries.len();

        while cursor < total_entries {
            let local_page_idx = pages.len();
            let top_y = if local_page_idx == 0 {
                first_page_top
            } else {
                cont_page_top
            };
            let max_col_h = if local_page_idx == 0 {
                first_page_col_h
            } else {
                cont_page_col_h
            };

            // Determine how many entries fit on this page in greedy order.
            let remaining = &entries[cursor..];
            let page_end_rel = greedy_fit_page_entries(
                remaining,
                col_count,
                max_col_h,
                self.config.keep_top_level_with_child,
            );
            let is_last_page = cursor + page_end_rel >= total_entries;
            let page_slice = &entries[cursor..(cursor + page_end_rel)];

            let columns =
                if is_last_page && col_count > 1 && self.config.column_layout.should_balance() {
                    pack_balanced_columns(
                        page_slice,
                        col_count,
                        self.config.content_rect.x,
                        top_y,
                        col_width,
                        gutter,
                        max_col_h,
                        self.config.keep_top_level_with_child,
                    )
                } else {
                    pack_sequential_columns(
                        page_slice,
                        col_count,
                        self.config.content_rect.x,
                        top_y,
                        col_width,
                        gutter,
                        max_col_h,
                        self.config.keep_top_level_with_child,
                    )
                };

            pages.push(GeneratedListPage {
                local_page_index: local_page_idx,
                banner_title: if local_page_idx == 0 {
                    Some(self.config.title.clone())
                } else {
                    None
                },
                columns,
            });
            cursor += page_end_rel;
        }

        let page_count = pages.len();
        let fp = fingerprint_list(self.config.kind, &self.config.title, &entries, page_count);
        GeneratedListDocument {
            kind: self.config.kind,
            title: self.config.title.clone(),
            entries,
            pages,
            page_count,
            content_fingerprint: fp,
        }
    }
}

struct EntryBuildArgs {
    entry_index: usize,
    level: u8,
    prefix_label: String,
    title: String,
    display_page: String,
    anchor_id: String,
    chapter_id: String,
    target_page_index: usize,
    target_y_px: f64,
    style: TocLevelStyle,
    column_width_px: f64,
}

/// Compute the leader run bridging `start_x_px` to `end_x_px`.
pub fn compute_leader_run(
    style: LeaderStyle,
    start_x_px: f64,
    end_x_px: f64,
    font_size_px: f64,
) -> ComputedLeaderRun {
    let available = (end_x_px - start_x_px).max(0.0);
    if style == LeaderStyle::None || available <= 1.0 || font_size_px <= 0.0 {
        return ComputedLeaderRun {
            style,
            start_x_px,
            end_x_px: start_x_px,
            unit_count: 0,
            text: String::new(),
        };
    }
    let unit = style.unit_str();
    let unit_w = (style.unit_width_em() * font_size_px).max(1.0);
    let count = ((available / unit_w).floor() as usize).min(240);
    let text = if count == 0 {
        String::new()
    } else {
        unit.repeat(count)
    };
    let actual_end = start_x_px + (count as f64) * unit_w;
    ComputedLeaderRun {
        style,
        start_x_px,
        end_x_px: actual_end.min(end_x_px),
        unit_count: count,
        text,
    }
}

/// Estimate visual advance width (px) of a string with CJK/Hangul full-width & Latin proportional metrics.
pub fn estimate_text_width_px(text: &str, font_size_px: f64, bold: bool) -> f64 {
    let bold_factor = if bold { 1.05 } else { 1.0 };
    let mut em_sum = 0.0f64;
    for ch in text.chars() {
        em_sum += char_advance_em(ch);
    }
    em_sum * font_size_px.max(1.0) * bold_factor
}

/// Approximate advance width of a single Unicode scalar value in `em` units.
pub fn char_advance_em(ch: char) -> f64 {
    if is_fullwidth_cjk_or_hangul(ch) {
        1.0
    } else if ch.is_whitespace()
        || matches!(
            ch,
            'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '|' | '\''
        )
    {
        0.28
    } else if matches!(ch, 'm' | 'w' | 'M' | 'W' | '@' | '%' | '—') {
        0.82
    } else if ch.is_ascii_uppercase() {
        0.66
    } else if ch.is_ascii_digit() {
        0.56
    } else if ch.is_ascii() {
        0.52
    } else {
        0.72
    }
}

/// Returns `true` for Hangul syllables, Jamo, CJK ideographs, and full-width forms.
pub fn is_fullwidth_cjk_or_hangul(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x3000..=0x30FF
            | 0x3130..=0x318F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF60
    )
}

/// Wrap TOC title text across 1 or more lines respecting CJK syllable & Latin word boundaries.
pub fn wrap_toc_text(
    text: &str,
    first_line_width_px: f64,
    cont_line_width_px: f64,
    font_size_px: f64,
    bold: bool,
) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![String::new()];
    }
    let full_w = estimate_text_width_px(trimmed, font_size_px, bold);
    if full_w <= first_line_width_px {
        return vec![trimmed.to_string()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_w = 0.0f64;
    let mut limit = first_line_width_px;

    for token in tokenize_wrappable(trimmed) {
        let tok_w = estimate_text_width_px(&token, font_size_px, bold);
        if current.is_empty() {
            current.push_str(token.trim_start());
            current_w = estimate_text_width_px(&current, font_size_px, bold);
        } else if current_w + tok_w <= limit {
            current.push_str(&token);
            current_w += tok_w;
        } else {
            lines.push(current.trim_end().to_string());
            current = token.trim_start().to_string();
            current_w = estimate_text_width_px(&current, font_size_px, bold);
            limit = cont_line_width_px;
        }
    }
    if !current.trim().is_empty() || lines.is_empty() {
        lines.push(current.trim_end().to_string());
    }
    lines
}

fn tokenize_wrappable(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut buf = String::new();
    for ch in s.chars() {
        if is_fullwidth_cjk_or_hangul(ch) {
            if !buf.is_empty() {
                tokens.push(std::mem::take(&mut buf));
            }
            tokens.push(ch.to_string());
        } else if ch.is_whitespace() {
            buf.push(ch);
            tokens.push(std::mem::take(&mut buf));
        } else {
            buf.push(ch);
        }
    }
    if !buf.is_empty() {
        tokens.push(buf);
    }
    tokens
}

fn format_hierarchical_number(counters: &[u32; 6], level: u8) -> String {
    let count = usize::from(level.clamp(1, MAX_OUTLINE_LEVEL));
    let mut parts = Vec::with_capacity(count);
    for &c in &counters[..count] {
        parts.push(c.max(1).to_string());
    }
    parts.join(".")
}

fn greedy_fit_page_entries(
    entries: &[GeneratedListEntry],
    col_count: usize,
    max_col_h: f64,
    keep_top_with_child: bool,
) -> usize {
    if entries.is_empty() {
        return 0;
    }
    let mut idx = 0usize;
    for _col in 0..col_count {
        let mut used_h = 0.0f64;
        let col_start = idx;
        while idx < entries.len() {
            let h = entries[idx].total_height_px;
            if idx > col_start && used_h + h > max_col_h {
                break;
            }
            if keep_top_with_child
                && entries[idx].level == 1
                && idx + 1 < entries.len()
                && entries[idx + 1].level > 1
                && idx > col_start
                && used_h + h + entries[idx + 1].total_height_px > max_col_h
            {
                break;
            }
            used_h += h;
            idx += 1;
        }
        if idx >= entries.len() {
            break;
        }
    }
    idx.max(1)
}

#[allow(clippy::too_many_arguments)]
fn pack_sequential_columns(
    entries: &[GeneratedListEntry],
    col_count: usize,
    origin_x: f64,
    origin_y: f64,
    col_width: f64,
    gutter: f64,
    max_col_h: f64,
    keep_top_with_child: bool,
) -> Vec<GeneratedListColumn> {
    let mut columns = Vec::with_capacity(col_count);
    let mut idx = 0usize;

    for col in 0..col_count {
        let col_x = origin_x + (col as f64) * (col_width + gutter);
        let mut used_h = 0.0f64;
        let mut placed = Vec::new();
        let col_start = idx;

        while idx < entries.len() {
            let h = entries[idx].total_height_px;
            if col + 1 < col_count && idx > col_start && used_h + h > max_col_h {
                break;
            }
            if col + 1 < col_count
                && keep_top_with_child
                && entries[idx].level == 1
                && idx + 1 < entries.len()
                && entries[idx + 1].level > 1
                && idx > col_start
                && used_h + h + entries[idx + 1].total_height_px > max_col_h
            {
                break;
            }
            let entry_y = origin_y + used_h;
            let mut item = entries[idx].clone();
            if let Some(ref mut link) = item.hyperlink {
                link.link_rect = RectPx {
                    x: col_x + item.indent_px,
                    y: entry_y,
                    width: (col_width - item.indent_px).max(1.0),
                    height: h,
                };
            }
            placed.push(PlacedListEntry {
                entry: item,
                x_px: col_x,
                y_px: entry_y,
                width_px: col_width,
            });
            used_h += h;
            idx += 1;
        }

        columns.push(GeneratedListColumn {
            column_index: col,
            bounds: RectPx {
                x: col_x,
                y: origin_y,
                width: col_width,
                height: max_col_h,
            },
            used_height_px: used_h,
            entries: placed,
        });
    }
    columns
}

#[allow(clippy::too_many_arguments)]
fn pack_balanced_columns(
    entries: &[GeneratedListEntry],
    col_count: usize,
    origin_x: f64,
    origin_y: f64,
    col_width: f64,
    gutter: f64,
    max_col_h: f64,
    keep_top_with_child: bool,
) -> Vec<GeneratedListColumn> {
    let total_h: f64 = entries.iter().map(|e| e.total_height_px).sum();
    let max_item_h: f64 = entries
        .iter()
        .map(|e| e.total_height_px)
        .fold(0.0f64, f64::max);
    let mut lo = (total_h / (col_count as f64)).max(max_item_h);
    let mut hi = max_col_h.max(lo);

    // Binary search for minimal target column height that fits all entries in `col_count` columns.
    for _ in 0..18 {
        let mid = 0.5 * (lo + hi);
        if can_fit_in_columns(entries, col_count, mid, keep_top_with_child) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let balanced_h = hi.min(max_col_h);
    pack_sequential_columns(
        entries,
        col_count,
        origin_x,
        origin_y,
        col_width,
        gutter,
        balanced_h,
        keep_top_with_child,
    )
}

fn can_fit_in_columns(
    entries: &[GeneratedListEntry],
    col_count: usize,
    cap_h: f64,
    keep_top_with_child: bool,
) -> bool {
    let mut idx = 0usize;
    for _col in 0..col_count {
        let mut used = 0.0f64;
        let col_start = idx;
        while idx < entries.len() {
            let h = entries[idx].total_height_px;
            if idx > col_start && used + h > cap_h + 1e-4 {
                break;
            }
            if keep_top_with_child
                && entries[idx].level == 1
                && idx + 1 < entries.len()
                && entries[idx + 1].level > 1
                && idx > col_start
                && used + h + entries[idx + 1].total_height_px > cap_h + 1e-4
            {
                break;
            }
            used += h;
            idx += 1;
        }
    }
    idx >= entries.len()
}

/// Mapping from `(section_index, paragraph_index)` to `(physical_page_index, display_page_number, y_px)`.
pub type PageLookupMap = BTreeMap<(usize, usize), (usize, u32, f64)>;

/// Extract structured [`BookHeadingItem`]s from a canonical [`crate::model::Document`].
pub fn extract_headings_from_document(
    doc: &Document,
    custom_rules: &[CustomOutlineStyleRule],
    page_lookup: Option<&PageLookupMap>,
) -> Vec<BookHeadingItem> {
    let mut out = Vec::new();
    for (sec_idx, section) in doc.sections.iter().enumerate() {
        let chapter_id = format!("sec-{}", sec_idx + 1);
        let chapter_label = Some((sec_idx + 1).to_string());
        for (para_idx, para) in section.paragraphs.iter().enumerate() {
            let text = para.plain_text();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let style_def = doc.doc_info.styles.iter().find(|s| s.id == para.style_id);
            let style_name = style_def.map(|s| {
                if !s.name.is_empty() {
                    s.name.clone()
                } else {
                    s.english_name.clone()
                }
            });

            // 1. Check custom style rules first.
            let mut matched_level: Option<u8> = None;
            let mut excluded = false;
            if let Some(sdef) = style_def {
                for rule in custom_rules {
                    let id_match = rule.style_id == Some(sdef.id);
                    let name_match = style_name_matches(&sdef.name, &rule.style_name)
                        || style_name_matches(&sdef.english_name, &rule.style_name);
                    if id_match || name_match {
                        if rule.include_in_toc {
                            matched_level = Some(rule.level.clamp(1, MAX_OUTLINE_LEVEL));
                        } else {
                            excluded = true;
                        }
                        break;
                    }
                }
            }
            if excluded {
                continue;
            }

            // 2. Check ParaShape outline heading level.
            if matched_level.is_none() {
                let ps = doc.doc_info.para_shape(para.para_shape_id);
                if ps.heading_kind == HeadingKind::Outline {
                    let lv = ps
                        .heading_level
                        .saturating_add(1)
                        .clamp(1, MAX_OUTLINE_LEVEL);
                    matched_level = Some(lv);
                }
            }

            // 3. Fallback: infer from Korean/English style names (`개요 1`, `제목 2`, `Heading 1`).
            if matched_level.is_none()
                && let Some(sdef) = style_def
            {
                matched_level = infer_outline_level_from_style_name(&sdef.name)
                    .or_else(|| infer_outline_level_from_style_name(&sdef.english_name));
            }

            if let Some(level) = matched_level {
                let (page_index, page_number, y_px) = page_lookup
                    .and_then(|m| m.get(&(sec_idx, para_idx)).copied())
                    .unwrap_or((sec_idx, (sec_idx as u32) + 1, (para_idx as f64) * 20.0));
                out.push(BookHeadingItem {
                    anchor_id: format!("h-s{}-p{}", sec_idx + 1, para_idx + 1),
                    chapter_id: chapter_id.clone(),
                    chapter_label: chapter_label.clone(),
                    level,
                    number_text: None,
                    title: trimmed.to_string(),
                    style_name,
                    page_index,
                    page_number,
                    display_page_override: None,
                    y_px,
                    suppress_from_toc: false,
                });
            }
        }
    }
    out
}

/// Extract [`BookCaptionItem`]s (Figures, Tables, Equations, Listings) from a [`crate::model::Document`].
pub fn extract_captions_from_document(
    doc: &Document,
    page_lookup: Option<&PageLookupMap>,
) -> Vec<BookCaptionItem> {
    let mut out = Vec::new();
    for (sec_idx, section) in doc.sections.iter().enumerate() {
        let chapter_id = format!("sec-{}", sec_idx + 1);
        let chapter_label = Some((sec_idx + 1).to_string());
        for (para_idx, para) in section.paragraphs.iter().enumerate() {
            let (page_index, page_number, y_px) = page_lookup
                .and_then(|m| m.get(&(sec_idx, para_idx)).copied())
                .unwrap_or((sec_idx, (sec_idx as u32) + 1, (para_idx as f64) * 20.0));

            let plain = para.plain_text();
            let trimmed = plain.trim();
            if let Some((kind, label, seq_num, body)) = parse_caption_text(trimmed) {
                out.push(BookCaptionItem {
                    anchor_id: format!(
                        "{}-s{}-p{}",
                        caption_anchor_prefix(&kind),
                        sec_idx + 1,
                        para_idx + 1
                    ),
                    chapter_id: chapter_id.clone(),
                    chapter_label: chapter_label.clone(),
                    kind,
                    label_override: Some(label),
                    sequence_override: seq_num,
                    title: body,
                    page_index,
                    page_number,
                    display_page_override: None,
                    y_px,
                });
                continue;
            }

            // Detect inline controls (tables, equations, pictures) without explicit caption text.
            extract_control_captions(
                para,
                sec_idx,
                para_idx,
                &chapter_id,
                &chapter_label,
                page_index,
                page_number,
                y_px,
                &mut out,
            );
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn extract_control_captions(
    para: &Paragraph,
    sec_idx: usize,
    para_idx: usize,
    chapter_id: &str,
    chapter_label: &Option<String>,
    page_index: usize,
    page_number: u32,
    y_px: f64,
    out: &mut Vec<BookCaptionItem>,
) {
    for (run_idx, run) in para.runs.iter().enumerate() {
        if let Some(ref ctrl) = run.control {
            match ctrl {
                InlineControl::Picture(pic) if !pic.alt_text.trim().is_empty() => {
                    out.push(BookCaptionItem {
                        anchor_id: format!("fig-s{}-p{}-r{}", sec_idx + 1, para_idx + 1, run_idx),
                        chapter_id: chapter_id.to_string(),
                        chapter_label: chapter_label.clone(),
                        kind: CaptionKind::Figure,
                        label_override: None,
                        sequence_override: None,
                        title: pic.alt_text.trim().to_string(),
                        page_index,
                        page_number,
                        display_page_override: None,
                        y_px,
                    });
                }
                InlineControl::Chart(chart) if !chart.title.trim().is_empty() => {
                    out.push(BookCaptionItem {
                        anchor_id: format!("fig-s{}-p{}-r{}", sec_idx + 1, para_idx + 1, run_idx),
                        chapter_id: chapter_id.to_string(),
                        chapter_label: chapter_label.clone(),
                        kind: CaptionKind::Figure,
                        label_override: None,
                        sequence_override: None,
                        title: chart.title.trim().to_string(),
                        page_index,
                        page_number,
                        display_page_override: None,
                        y_px,
                    });
                }
                InlineControl::Equation(eq) if !eq.script.trim().is_empty() => {
                    out.push(BookCaptionItem {
                        anchor_id: format!("eq-s{}-p{}-r{}", sec_idx + 1, para_idx + 1, run_idx),
                        chapter_id: chapter_id.to_string(),
                        chapter_label: chapter_label.clone(),
                        kind: CaptionKind::Equation,
                        label_override: None,
                        sequence_override: None,
                        title: eq.script.trim().to_string(),
                        page_index,
                        page_number,
                        display_page_override: None,
                        y_px,
                    });
                }
                _ => {}
            }
        }
    }
}

/// Parse Korean or English caption lines such as `"그림 2-1 시스템 구조"`, `"Figure 3.2: Pipeline"`,
/// `"표 1-2 성능 비교"`, `"Table 4: Metrics"`, `"수식 2-1 오일러 항등식"`, `"Equation (1-3) Energy"`.
pub fn parse_caption_text(text: &str) -> Option<(CaptionKind, String, Option<u32>, String)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let patterns: &[(&str, CaptionKind, &str)] = &[
        ("그림", CaptionKind::Figure, "그림"),
        ("Figure", CaptionKind::Figure, "Figure"),
        ("Fig.", CaptionKind::Figure, "Fig."),
        ("표", CaptionKind::Table, "표"),
        ("Table", CaptionKind::Table, "Table"),
        ("수식", CaptionKind::Equation, "수식"),
        ("식", CaptionKind::Equation, "식"),
        ("Equation", CaptionKind::Equation, "Equation"),
        ("Eq.", CaptionKind::Equation, "Eq."),
        ("코드", CaptionKind::Listing, "코드"),
        ("Listing", CaptionKind::Listing, "Listing"),
    ];

    for (prefix, kind, canonical_label) in patterns {
        if let Some(rest) = strip_prefix_case_aware(trimmed, prefix) {
            let after_prefix = rest.trim_start();
            // Ensure word boundary for short prefixes like `표` or `식` (next char should be digit, `(`, `<`, or `[`).
            let first_ch = after_prefix.chars().next()?;
            if !first_ch.is_ascii_digit() && !matches!(first_ch, '(' | '[' | '<') {
                continue;
            }
            let (seq_num, body) = split_caption_number_and_body(after_prefix);
            return Some((kind.clone(), (*canonical_label).to_string(), seq_num, body));
        }
    }
    None
}

fn strip_prefix_case_aware<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_ascii() {
        if s.len() >= prefix.len()
            && s.is_char_boundary(prefix.len())
            && s[..prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return Some(&s[prefix.len()..]);
        }
        None
    } else {
        s.strip_prefix(prefix)
    }
}

fn split_caption_number_and_body(s: &str) -> (Option<u32>, String) {
    let cleaned = s.trim_start();
    let mut num_end = 0usize;
    for (idx, ch) in cleaned.char_indices() {
        if ch.is_ascii_digit() || matches!(ch, '-' | '.' | ':' | '(' | ')' | '[' | ']' | '<' | '>')
        {
            num_end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let num_token = &cleaned[..num_end];
    let body = cleaned[num_end..]
        .trim_start_matches([':', '.', ' ', '\t', '—', '–', '-'])
        .trim()
        .to_string();

    // Extract the trailing integer from chapter-prefixed numbers like `"2-14"` or `"(1-3)"`.
    let last_digits: String = num_token
        .chars()
        .rev()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let seq = last_digits.parse::<u32>().ok();
    (seq, body)
}

fn caption_anchor_prefix(kind: &CaptionKind) -> &str {
    match kind {
        CaptionKind::Figure => "fig",
        CaptionKind::Table => "tbl",
        CaptionKind::Equation => "eq",
        CaptionKind::Listing => "lst",
        CaptionKind::Custom(_) => "cap",
    }
}

/// Infer a 1-based outline level (`1..=6`) from common Korean/English HWP/Word style names.
pub fn infer_outline_level_from_style_name(name: &str) -> Option<u8> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for prefix in [
        "개요 ", "개요", "제목 ", "제목", "heading ", "heading", "outline ", "outline", "h",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits = rest.trim();
            if let Ok(n) = digits.parse::<u8>()
                && (1..=MAX_OUTLINE_LEVEL).contains(&n)
            {
                return Some(n);
            }
        }
    }
    if lower == "chapter"
        || lower == "chapter title"
        || trimmed == "장 제목"
        || trimmed == "부 제목"
    {
        return Some(1);
    }
    if lower == "appendix" || trimmed == "부록" {
        return Some(1);
    }
    None
}

fn style_name_matches(actual: &str, pattern: &str) -> bool {
    actual.trim().eq_ignore_ascii_case(pattern.trim())
}

fn fingerprint_list(
    kind: BookListKind,
    title: &str,
    entries: &[GeneratedListEntry],
    page_count: usize,
) -> u64 {
    let mut buf = Vec::with_capacity(entries.len() * 32 + 64);
    buf.extend_from_slice(kind.key().as_bytes());
    buf.push(b'|');
    buf.extend_from_slice(title.as_bytes());
    buf.push(b'|');
    buf.extend_from_slice(&(page_count as u64).to_le_bytes());
    for e in entries {
        buf.push(e.level);
        buf.extend_from_slice(e.prefix_label.as_bytes());
        buf.push(b':');
        buf.extend_from_slice(e.title.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(e.display_page.as_bytes());
        buf.push(b'\n');
    }
    fnv1a_64(&buf)
}

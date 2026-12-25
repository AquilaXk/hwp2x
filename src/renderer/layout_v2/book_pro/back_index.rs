//! Complete Back-of-Book Index (`찾아보기` / `색인`) Compiler.
//!
//! Capabilities:
//! - Multi-level index hierarchy (`Primary:Secondary:Tertiary`) with colon escaping (`\:`)
//!   and HWP `idxm` / Word `XE` specifier parsing.
//! - `See` (`참조`), `See also` (`함께 보기`), and `SeeUnder` cross-references with
//!   broken-reference and circular-chain diagnostics.
//! - Exact **Korean 가나다 14-chosung 초성 bucketing** (`ㄱ, ㄴ, ㄷ, ㄹ, ㅁ, ㅂ, ㅅ, ㅇ, ㅈ, ㅊ, ㅋ, ㅌ, ㅍ, ㅎ`,
//!   folding double consonants `ㄲ→ㄱ`, `ㄸ→ㄷ`, `ㅃ→ㅂ`, `ㅆ→ㅅ`, `ㅉ→ㅈ` into their canonical
//!   buckets while preserving full Unicode Hangul Jamo sort order inside each group),
//!   combined with **English `A–Z`** and **Symbol / Numeric** section headers.
//! - Natural numeric & case-insensitive collation with configurable [`ScriptGroupOrder`].
//! - Consecutive page-range collapsing (`12, 13, 14, 15, 22` → `12–15, 22`) with
//!   **bold/italic main-definition page emphasis**, chapter-prefixed locators, and deduplication.
//! - 2-column and 3-column balanced index page pagination with orphan group-header guards
//!   and automatic `(계속)` / `(continued)` continuation headings across column breaks.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use crate::paint::fnv1a_64;
use crate::renderer::layout_v2::book_pro::toc_lists::{
    ChapterPrefixFormat, estimate_text_width_px, wrap_toc_text,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// The 14 standard Korean dictionary/index chosung section headers (`ㄱ..ㅎ`).
pub const KOREAN_14_CHOSUNG: [char; 14] = [
    'ㄱ', 'ㄴ', 'ㄷ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅅ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
];

/// Unicode Hangul Syllable base (`'가'`).
const HANGUL_SYLLABLE_BASE: u32 = 0xAC00;
/// Unicode Hangul Syllable last (`'힣'`).
const HANGUL_SYLLABLE_END: u32 = 0xD7A3;
/// Number of Hangul Jungseong (vowels).
const HANGUL_JUNG_COUNT: u32 = 21;
/// Number of Hangul Jongseong (trailing consonants, including none).
const HANGUL_JONG_COUNT: u32 = 28;
/// Syllables per Choseong (`21 * 28 = 588`).
const HANGUL_N_COUNT: u32 = HANGUL_JUNG_COUNT * HANGUL_JONG_COUNT;

/// Mapping table from the 19 Unicode Hangul Choseong indices (`0..19`) to the 14 index bucket indices (`0..14`).
///
/// Order of 19 choseong:
/// `0:ㄱ, 1:ㄲ, 2:ㄴ, 3:ㄷ, 4:ㄸ, 5:ㄹ, 6:ㅁ, 7:ㅂ, 8:ㅃ, 9:ㅅ, 10:ㅆ, 11:ㅇ, 12:ㅈ, 13:ㅉ, 14:ㅊ, 15:ㅋ, 16:ㅌ, 17:ㅍ, 18:ㅎ`.
const CHOSUNG_19_TO_14_BUCKET: [usize; 19] = [
    0,  // ㄱ -> ㄱ
    0,  // ㄲ -> ㄱ
    1,  // ㄴ -> ㄴ
    2,  // ㄷ -> ㄷ
    2,  // ㄸ -> ㄷ
    3,  // ㄹ -> ㄹ
    4,  // ㅁ -> ㅁ
    5,  // ㅂ -> ㅂ
    5,  // ㅃ -> ㅂ
    6,  // ㅅ -> ㅅ
    6,  // ㅆ -> ㅅ
    7,  // ㅇ -> ㅇ
    8,  // ㅈ -> ㅈ
    8,  // ㅉ -> ㅈ
    9,  // ㅊ -> ㅊ
    10, // ㅋ -> ㅋ
    11, // ㅌ -> ㅌ
    12, // ㅍ -> ㅍ
    13, // ㅎ -> ㅎ
];

/// Visual typographic emphasis for an index page locator (e.g., bold for main definition, italic for figure).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
pub enum IndexPageEmphasis {
    /// Standard Roman page number (`12`).
    #[default]
    Normal = 0,
    /// Underlined locator.
    Underline = 1,
    /// Italic locator (e.g., figure, chart, or illustration reference).
    Italic = 2,
    /// Bold locator (e.g., primary definition or canonical treatment).
    Bold = 3,
    /// Bold-italic locator (e.g., primary definition + figure).
    BoldItalic = 4,
}

impl IndexPageEmphasis {
    /// Merge two emphases observed on the same page number, keeping the stronger visual treatment.
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::BoldItalic, _) | (_, Self::BoldItalic) => Self::BoldItalic,
            (Self::Bold, Self::Italic) | (Self::Italic, Self::Bold) => Self::BoldItalic,
            (Self::Bold, _) | (_, Self::Bold) => Self::Bold,
            (Self::Italic, _) | (_, Self::Italic) => Self::Italic,
            (Self::Underline, _) | (_, Self::Underline) => Self::Underline,
            (Self::Normal, Self::Normal) => Self::Normal,
        }
    }

    /// Format a page token using lightweight Markdown emphasis markers (`**14**`, `*14*`, `***14***`).
    pub fn format_markdown(self, text: &str) -> String {
        match self {
            Self::Normal => text.to_string(),
            Self::Underline => format!("<u>{}</u>", text),
            Self::Italic => format!("*{}*", text),
            Self::Bold => format!("**{}**", text),
            Self::BoldItalic => format!("***{}***", text),
        }
    }
}

/// Cross-reference directive attached to an index entry.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum IndexCrossRef {
    /// Redirect reference (`See <target>` / `<target> 참조`).
    See(String),
    /// Supplementary reference (`See also <target>` / `<target> 함께 보기`).
    SeeAlso(String),
    /// Directed subentry reference (`See <subentry> under <target>`).
    SeeUnder { target: String, subentry: String },
}

impl IndexCrossRef {
    /// Primary target term referenced by this cross-reference.
    pub fn target_primary(&self) -> &str {
        match self {
            Self::See(t) | Self::SeeAlso(t) => t.as_str(),
            Self::SeeUnder { target, .. } => target.as_str(),
        }
    }

    /// Returns `true` for strict `See` / `SeeUnder` redirects (as opposed to `SeeAlso`).
    pub const fn is_redirect(&self) -> bool {
        matches!(self, Self::See(_) | Self::SeeUnder { .. })
    }
}

/// Ordering of script sections inside the compiled back-of-book index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ScriptGroupOrder {
    /// Korean (`ㄱ..ㅎ`) → English (`A..Z`) → Symbols/Numbers (standard Korean books).
    #[default]
    KoreanThenEnglishThenSymbol,
    /// English (`A..Z`) → Korean (`ㄱ..ㅎ`) → Symbols/Numbers.
    EnglishThenKoreanThenSymbol,
    /// Symbols/Numbers → Korean (`ㄱ..ㅎ`) → English (`A..Z`).
    SymbolThenKoreanThenEnglish,
    /// Symbols/Numbers → English (`A..Z`) → Korean (`ㄱ..ㅎ`).
    SymbolThenEnglishThenKorean,
}

/// Strategy for sorting Korean double consonants (`ㄲ, ㄸ, ㅃ, ㅆ, ㅉ`) inside their 14-chosung bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DoubleConsonantCollation {
    /// Standard KS X 1001 / Unicode Hangul jamo order (`가..깋` followed by `까..낗` inside `ㄱ`).
    #[default]
    StandardJamoOrder,
    /// Fold double consonant primary weight to base consonant (`ㄲ == ㄱ`), breaking ties by jamo.
    InterleavedWithBase,
}

/// Section group header bucket for the compiled back-of-book index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IndexGroupHeader {
    /// Non-alphabetic symbols and punctuation (and optionally numerals when merged).
    Symbol,
    /// Numeric entries (`0–9`) when separated from symbols.
    Numeric,
    /// One of the 14 Korean Chosung buckets (`'ㄱ'..='ㅎ'`).
    KoreanChosung(char),
    /// One of the 26 English uppercase letters (`'A'..='Z'`).
    LatinLetter(char),
}

impl IndexGroupHeader {
    /// Localized display label for this section header.
    pub fn display_label(self, korean_locale: bool) -> String {
        match self {
            Self::Symbol => {
                if korean_locale {
                    "기호/숫자".to_string()
                } else {
                    "Symbols & Numbers".to_string()
                }
            }
            Self::Numeric => "0–9".to_string(),
            Self::KoreanChosung(ch) | Self::LatinLetter(ch) => ch.to_string(),
        }
    }

    /// Canonical sort rank according to the chosen [`ScriptGroupOrder`].
    pub fn sort_rank(self, order: ScriptGroupOrder) -> (u8, u32) {
        let (kor_rank, eng_rank, sym_rank) = match order {
            ScriptGroupOrder::KoreanThenEnglishThenSymbol => (0, 1, 2),
            ScriptGroupOrder::EnglishThenKoreanThenSymbol => (1, 0, 2),
            ScriptGroupOrder::SymbolThenKoreanThenEnglish => (1, 2, 0),
            ScriptGroupOrder::SymbolThenEnglishThenKorean => (2, 1, 0),
        };
        match self {
            Self::KoreanChosung(ch) => {
                let idx = KOREAN_14_CHOSUNG
                    .iter()
                    .position(|&c| c == ch)
                    .unwrap_or(14) as u32;
                (kor_rank, idx)
            }
            Self::LatinLetter(ch) => {
                let idx = (ch.to_ascii_uppercase() as u32).saturating_sub('A' as u32);
                (eng_rank, idx)
            }
            Self::Symbol => (sym_rank, 0),
            Self::Numeric => (sym_rank, 1),
        }
    }
}

/// Raw index mark collected during document or chapter layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawIndexMark {
    /// Top-level index term (required, e.g., `"정렬"` or `"Algorithm"`).
    pub primary: String,
    /// Optional 2nd-level subentry (e.g., `"퀵정렬"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary: Option<String>,
    /// Optional 3rd-level sub-subentry (e.g., `"피벗 선택"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tertiary: Option<String>,
    /// Optional explicit collation sort key override (e.g., Hanja `"韓國"` sorted as `"한국"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_key_override: Option<String>,
    /// 1-based logical page number where this mark occurs (`0` if pure cross-reference entry).
    pub page_number: u32,
    /// Optional 0-based physical page index for hyperlink binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_index: Option<usize>,
    /// Optional chapter prefix label (e.g., `"2"` for `2-14`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    /// Optional pre-formatted display page override (e.g., `"iv"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_page_override: Option<String>,
    /// Typographic emphasis on this locator (bold main definition, italic figure, etc.).
    #[serde(default)]
    pub emphasis: IndexPageEmphasis,
    /// Optional cross-reference (`See` / `See also` / `SeeUnder`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cross_ref: Option<IndexCrossRef>,
    /// Optional anchor ID linking back to the paragraph in the book body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
}

impl RawIndexMark {
    /// Create a simple primary-term index mark on `page_number`.
    pub fn simple(primary: impl Into<String>, page_number: u32) -> Self {
        Self {
            primary: primary.into(),
            secondary: None,
            tertiary: None,
            sort_key_override: None,
            page_number,
            page_index: Some(page_number.saturating_sub(1) as usize),
            chapter_label: None,
            display_page_override: None,
            emphasis: IndexPageEmphasis::Normal,
            cross_ref: None,
            anchor_id: None,
        }
    }

    /// Parse a colon-delimited hierarchy string such as `"Primary:Secondary:Tertiary"`
    /// (honoring `\:`, `\;`, and optional `@sortkey` suffix) on `page_number`.
    pub fn from_hierarchy_spec(spec: &str, page_number: u32) -> Self {
        let parsed = parse_index_entry_spec(spec);
        Self {
            primary: parsed.primary,
            secondary: parsed.secondary,
            tertiary: parsed.tertiary,
            sort_key_override: parsed.sort_key_override,
            page_number,
            page_index: Some(page_number.saturating_sub(1) as usize),
            chapter_label: None,
            display_page_override: None,
            emphasis: parsed.emphasis,
            cross_ref: parsed.cross_ref,
            anchor_id: None,
        }
    }

    /// Builder helper setting bold main-definition emphasis.
    pub fn with_emphasis(mut self, emphasis: IndexPageEmphasis) -> Self {
        self.emphasis = emphasis;
        self
    }

    /// Builder helper attaching a cross-reference (`See` / `See also`).
    pub fn with_cross_ref(mut self, cross_ref: IndexCrossRef) -> Self {
        self.cross_ref = Some(cross_ref);
        self
    }

    /// Builder helper attaching a chapter prefix label (`"2"` -> `2-14`).
    pub fn with_chapter_label(mut self, label: impl Into<String>) -> Self {
        self.chapter_label = Some(label.into());
        self
    }

    /// Builder helper attaching an explicit collation sort key (e.g., reading for Hanja).
    pub fn with_sort_key(mut self, key: impl Into<String>) -> Self {
        self.sort_key_override = Some(key.into());
        self
    }
}

/// Parsed representation of a raw `Primary:Secondary:Tertiary` index specifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIndexSpec {
    pub primary: String,
    pub secondary: Option<String>,
    pub tertiary: Option<String>,
    pub sort_key_override: Option<String>,
    pub emphasis: IndexPageEmphasis,
    pub cross_ref: Option<IndexCrossRef>,
}

/// Parse an index entry specifier (`"Primary:Secondary:Tertiary"`, supporting `\:` escape,
/// `@sortkey` collation override, `[b]`/`[i]`/`[bi]` emphasis markers, and `|see:Target` / `|seealso:Target`).
pub fn parse_index_entry_spec(spec: &str) -> ParsedIndexSpec {
    let mut main_part = spec.trim();
    let mut cross_ref: Option<IndexCrossRef> = None;
    let mut emphasis = IndexPageEmphasis::Normal;

    // Extract optional trailing `|directive` (e.g. `|see:정렬`, `|seealso:탐색`, `|b`, `|i`, `|bi`).
    if let Some(pipe_idx) = find_unescaped(main_part, '|') {
        let directive = main_part[pipe_idx + 1..].trim();
        main_part = main_part[..pipe_idx].trim();
        let lower = directive.to_ascii_lowercase();
        if let Some(rest) = strip_prefix_ci(directive, "seealso:") {
            let t = rest.trim();
            if !t.is_empty() {
                cross_ref = Some(IndexCrossRef::SeeAlso(t.to_string()));
            }
        } else if let Some(rest) = strip_prefix_ci(directive, "see:") {
            let t = rest.trim();
            if !t.is_empty() {
                cross_ref = Some(IndexCrossRef::See(t.to_string()));
            }
        } else if lower == "b" || lower == "bold" {
            emphasis = IndexPageEmphasis::Bold;
        } else if lower == "i" || lower == "italic" {
            emphasis = IndexPageEmphasis::Italic;
        } else if lower == "bi" || lower == "bolditalic" {
            emphasis = IndexPageEmphasis::BoldItalic;
        }
    }

    let levels = split_unescaped_colons(main_part);
    let (primary, sort_key_override) =
        split_term_and_sort_key(levels.first().map(String::as_str).unwrap_or(""));
    let secondary = levels
        .get(1)
        .map(|s| split_term_and_sort_key(s).0)
        .filter(|s| !s.is_empty());
    let tertiary = levels
        .get(2)
        .map(|s| split_term_and_sort_key(s).0)
        .filter(|s| !s.is_empty());

    ParsedIndexSpec {
        primary,
        secondary,
        tertiary,
        sort_key_override,
        emphasis,
        cross_ref,
    }
}

fn find_unescaped(s: &str, needle: char) -> Option<usize> {
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == needle {
            return Some(idx);
        }
    }
    None
}

fn split_unescaped_colons(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == ':' {
            parts.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    if escaped {
        current.push('\\');
    }
    parts.push(current.trim().to_string());
    parts
}

fn split_term_and_sort_key(raw: &str) -> (String, Option<String>) {
    if let Some(at_idx) = find_unescaped(raw, '@') {
        let sort_key = raw[..at_idx].trim().to_string();
        let display = raw[at_idx + 1..].trim().to_string();
        if !display.is_empty() && !sort_key.is_empty() {
            return (display, Some(sort_key));
        }
    }
    (raw.trim().to_string(), None)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Complete configuration for [`BackOfBookIndexCompiler`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackIndexConfig {
    /// Index banner title (`"찾아보기"`, `"색인"`, or `"Index"`).
    pub title: String,
    /// Use Korean labels (`"참조"`, `"함께 보기"`, `"(계속)"`, `"기호/숫자"`).
    pub korean_locale: bool,
    /// Script section ordering (`KoreanThenEnglishThenSymbol`, etc.).
    pub script_order: ScriptGroupOrder,
    /// Double-consonant collation inside Korean chosung buckets.
    pub double_consonant_collation: DoubleConsonantCollation,
    /// Separate `0–9` into its own [`IndexGroupHeader::Numeric`] section instead of folding into `Symbol`.
    pub separate_numeric_group: bool,
    /// Minimum consecutive page run length required to collapse into a range (default `2`: `12, 13` → `12–13`).
    pub min_range_length: usize,
    /// Range dash separator (default en-dash `"–"`, U+2013).
    pub range_separator: String,
    /// Locator list separator (default `", "`).
    pub locator_separator: String,
    /// Separator between entry term and its first page locator (default `", "` or `" "`).
    pub term_locator_separator: String,
    /// Break a consecutive page range when typographic emphasis changes (so bold definitions stand out).
    pub break_range_on_emphasis_change: bool,
    /// Chapter prefix format for chapter-prefixed page locators (`None` or `Hyphen` for `2-14`).
    pub chapter_prefix: ChapterPrefixFormat,
    /// Number of columns on index pages (typically `2` or `3`, clamped to `1..=4`).
    pub columns: usize,
    /// Physical page width in pixels.
    pub page_width_px: f64,
    /// Physical page height in pixels.
    pub page_height_px: f64,
    /// Content box inside physical page.
    pub content_rect: RectPx,
    /// Gutter width between adjacent index columns (px).
    pub column_gutter_px: f64,
    /// Height reserved for the index title banner on page 0 (px).
    pub title_banner_height_px: f64,
    /// Font size of index entries (px).
    pub entry_font_size_px: f64,
    /// Line height of index entries (px).
    pub line_height_px: f64,
    /// Height of a section group header (`ㄱ`, `A`, etc.) (px).
    pub group_header_height_px: f64,
    /// Extra spacing above a section group header (px).
    pub group_space_before_px: f64,
    /// Left indent for 2nd-level (secondary) subentries (px).
    pub secondary_indent_px: f64,
    /// Left indent for 3rd-level (tertiary) sub-subentries (px).
    pub tertiary_indent_px: f64,
    /// Hanging indent for wrapped continuation lines (px).
    pub wrap_hanging_indent_px: f64,
    /// Prevent leaving a group header (`ㄱ`, `A`) orphaned at the bottom of a column.
    pub orphan_group_header_guard: bool,
    /// Re-emit primary heading with continuation suffix (`(계속)` / `(continued)`) when split across columns.
    pub emit_continued_headings: bool,
    /// Balance column heights on the final page of the index.
    pub balance_last_page: bool,
}

impl Default for BackIndexConfig {
    fn default() -> Self {
        Self::korean_two_column()
    }
}

impl BackIndexConfig {
    /// Standard Korean 2-column back-of-book index (`찾아보기`, `ㄱ..ㅎ` → `A..Z` → `기호/숫자`).
    pub fn korean_two_column() -> Self {
        Self {
            title: "찾아보기".to_string(),
            korean_locale: true,
            script_order: ScriptGroupOrder::KoreanThenEnglishThenSymbol,
            double_consonant_collation: DoubleConsonantCollation::StandardJamoOrder,
            separate_numeric_group: false,
            min_range_length: 2,
            range_separator: "–".to_string(),
            locator_separator: ", ".to_string(),
            term_locator_separator: ", ".to_string(),
            break_range_on_emphasis_change: true,
            chapter_prefix: ChapterPrefixFormat::None,
            columns: 2,
            page_width_px: 793.7,
            page_height_px: 1122.5,
            content_rect: RectPx {
                x: 75.6,
                y: 75.6,
                width: 642.5,
                height: 971.3,
            },
            column_gutter_px: 24.0,
            title_banner_height_px: 48.0,
            entry_font_size_px: 9.5,
            line_height_px: 14.5,
            group_header_height_px: 22.0,
            group_space_before_px: 8.0,
            secondary_indent_px: 14.0,
            tertiary_indent_px: 28.0,
            wrap_hanging_indent_px: 10.0,
            orphan_group_header_guard: true,
            emit_continued_headings: true,
            balance_last_page: true,
        }
    }

    /// Standard 3-column dense technical/reference index.
    pub fn three_column(title: impl Into<String>, korean_locale: bool) -> Self {
        let mut cfg = Self::korean_two_column();
        cfg.title = title.into();
        cfg.korean_locale = korean_locale;
        cfg.columns = 3;
        cfg.column_gutter_px = 18.0;
        cfg.entry_font_size_px = 8.5;
        cfg.line_height_px = 13.0;
        cfg.script_order = if korean_locale {
            ScriptGroupOrder::KoreanThenEnglishThenSymbol
        } else {
            ScriptGroupOrder::EnglishThenKoreanThenSymbol
        };
        cfg
    }
}

/// Collapsed page locator or page range inside a compiled index entry (e.g., `12–15`, `**14**`, `22`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexLocatorSpan {
    /// Start 1-based page number of this range (or single page).
    pub start_page: u32,
    /// End 1-based page number (`end_page == start_page` for a single page).
    pub end_page: u32,
    /// Optional chapter prefix label (`"2"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_label: Option<String>,
    /// Typographic emphasis applied to this span.
    pub emphasis: IndexPageEmphasis,
    /// Formatted plain-text locator string (e.g., `"12–15"` or `"22"`).
    pub display_text: String,
    /// Formatted Markdown locator string preserving bold/italic emphasis (e.g., `"**14**"`).
    pub markdown_text: String,
}

/// One compiled entry node at Primary (level 0), Secondary (level 1), or Tertiary (level 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledIndexEntry {
    /// Hierarchy depth: `0` = primary, `1` = secondary, `2` = tertiary.
    pub depth: u8,
    /// Display term text.
    pub term: String,
    /// Effective collation key text.
    pub sort_term: String,
    /// Collapsed & deduplicated page locators / ranges.
    pub locators: Vec<IndexLocatorSpan>,
    /// Formatted plain-text locator string (e.g., `"12–15, 22"`).
    pub formatted_locators: String,
    /// Formatted Markdown locator string (preserving `**bold**` / `*italic*`).
    pub formatted_locators_markdown: String,
    /// Deduplicated & sorted cross-references attached to this entry.
    pub cross_refs: Vec<IndexCrossRef>,
    /// Formatted cross-reference suffix (e.g., `"See 정렬"` / `"정렬 참조"`).
    pub formatted_cross_refs: String,
    /// Child subentries (secondary under primary, tertiary under secondary).
    pub children: Vec<CompiledIndexEntry>,
}

/// One alphabetical / Korean-chosung section group inside the compiled index (e.g., `"ㄱ"`, `"A"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexSectionGroup {
    pub header: IndexGroupHeader,
    pub label: String,
    pub entries: Vec<CompiledIndexEntry>,
}

/// Kind of visual line emitted into a paginated index column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexLineKind {
    /// Section header banner (`ㄱ`, `ㄴ`, `A`, `B`, ...).
    GroupHeader,
    /// Primary index entry (`depth = 0`).
    PrimaryEntry,
    /// Continuation primary heading re-emitted at the top of a new column (`알고리즘 (계속)`).
    ContinuedPrimaryHeading,
    /// Secondary subentry (`depth = 1`).
    SecondaryEntry,
    /// Tertiary sub-subentry (`depth = 2`).
    TertiaryEntry,
    /// Wrapped continuation line of the preceding entry.
    WrappedContinuation,
}

/// One positioned visual line inside an [`IndexColumn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexLine {
    pub kind: IndexLineKind,
    /// Primary term associated with this line (used for `(계속)` continuation headings).
    pub owning_primary: String,
    /// Visual text rendered on this line.
    pub text: String,
    /// Rich Markdown representation preserving bold/italic page locators.
    pub markdown_text: String,
    /// Left indentation inside the column (px).
    pub indent_px: f64,
    /// Vertical height of this line including any pre-spacing (px).
    pub height_px: f64,
    /// Y coordinate inside the physical page (px).
    pub y_px: f64,
}

/// One vertical column inside a paginated [`IndexPage`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexColumn {
    pub column_index: usize,
    pub bounds: RectPx,
    pub used_height_px: f64,
    pub lines: Vec<IndexLine>,
}

/// One physical page of the compiled back-of-book index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexPage {
    pub local_page_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner_title: Option<String>,
    pub columns: Vec<IndexColumn>,
}

/// Validation diagnostic produced while compiling a back-of-book index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexDiagnostic {
    /// A `See` / `See also` / `SeeUnder` cross-reference points to a primary term not present in the index.
    BrokenCrossRef {
        source_term: String,
        target_term: String,
    },
    /// A `See` chain forms a cycle (e.g., `A -> See B -> See A`).
    CircularCrossRef { cycle_terms: Vec<String> },
    /// An index mark had an empty primary term and was skipped.
    EmptyPrimaryTermSkipped { page_number: u32 },
}

/// Complete compiled & paginated back-of-book index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledIndex {
    pub title: String,
    pub groups: Vec<IndexSectionGroup>,
    pub pages: Vec<IndexPage>,
    pub page_count: usize,
    pub total_primary_entries: usize,
    pub total_all_entries: usize,
    pub total_locators: usize,
    pub diagnostics: Vec<IndexDiagnostic>,
    pub content_fingerprint: u64,
}

impl CompiledIndex {
    /// Render the full compiled index as readable multi-level plain text.
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str(&self.title);
            out.push('\n');
        }
        for group in &self.groups {
            out.push_str(&format!("\n[{}]\n", group.label));
            for entry in &group.entries {
                append_entry_text(entry, false, &mut out);
            }
        }
        out
    }

    /// Render the full compiled index as Markdown preserving `**bold**` and `*italic*` page emphasis.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str("## ");
            out.push_str(&self.title);
            out.push('\n');
        }
        for group in &self.groups {
            out.push_str(&format!("\n### {}\n\n", group.label));
            for entry in &group.entries {
                append_entry_text(entry, true, &mut out);
            }
        }
        out
    }
}

fn append_entry_text(entry: &CompiledIndexEntry, markdown: bool, out: &mut String) {
    let indent = "  ".repeat(usize::from(entry.depth));
    let locs = if markdown {
        &entry.formatted_locators_markdown
    } else {
        &entry.formatted_locators
    };
    out.push_str(&indent);
    out.push_str(&entry.term);
    if !locs.is_empty() {
        out.push_str(", ");
        out.push_str(locs);
    }
    if !entry.formatted_cross_refs.is_empty() {
        if locs.is_empty() {
            out.push_str(". ");
        } else {
            out.push_str("; ");
        }
        out.push_str(&entry.formatted_cross_refs);
    }
    out.push('\n');
    for child in &entry.children {
        append_entry_text(child, markdown, out);
    }
}

/// Classify a Unicode term into its canonical [`IndexGroupHeader`] (`ㄱ..ㅎ`, `A..Z`, `0–9`, or `Symbol`).
pub fn classify_index_group(term: &str, separate_numeric_group: bool) -> IndexGroupHeader {
    let trimmed = term.trim();
    let first = match trimmed.chars().next() {
        Some(ch) => ch,
        None => return IndexGroupHeader::Symbol,
    };

    if let Some(chosung) = korean_14_chosung_bucket(first) {
        return IndexGroupHeader::KoreanChosung(chosung);
    }
    if first.is_ascii_alphabetic() {
        return IndexGroupHeader::LatinLetter(first.to_ascii_uppercase());
    }
    if first.is_ascii_digit() {
        return if separate_numeric_group {
            IndexGroupHeader::Numeric
        } else {
            IndexGroupHeader::Symbol
        };
    }
    // Check extended Latin letters (accented Latin-1/Latin Extended) by folding common base chars.
    if let Some(ascii_letter) = fold_extended_latin_to_ascii_upper(first) {
        return IndexGroupHeader::LatinLetter(ascii_letter);
    }
    IndexGroupHeader::Symbol
}

/// Map a Hangul syllable (`가..힣`) or Compatibility/Jamo consonant (`ㄱ..ㅎ`, `ㄲ, ㄸ, ㅃ, ㅆ, ㅉ`)
/// into its exact 14-chosung Korean index bucket (`'ㄱ'..='ㅎ'`).
pub fn korean_14_chosung_bucket(ch: char) -> Option<char> {
    let cp = ch as u32;
    if (HANGUL_SYLLABLE_BASE..=HANGUL_SYLLABLE_END).contains(&cp) {
        let cho_idx = ((cp - HANGUL_SYLLABLE_BASE) / HANGUL_N_COUNT) as usize;
        if cho_idx < CHOSUNG_19_TO_14_BUCKET.len() {
            return Some(KOREAN_14_CHOSUNG[CHOSUNG_19_TO_14_BUCKET[cho_idx]]);
        }
    }
    // Modern Hangul Jamo Choseong block (`U+1100..=U+1112`).
    if (0x1100..=0x1112).contains(&cp) {
        let cho_idx = (cp - 0x1100) as usize;
        return Some(KOREAN_14_CHOSUNG[CHOSUNG_19_TO_14_BUCKET[cho_idx]]);
    }
    // Hangul Compatibility Jamo consonants (`U+3131..=U+314E`).
    match ch {
        'ㄱ' | 'ㄲ' | 'ㄳ' => Some('ㄱ'),
        'ㄴ' | 'ㄵ' | 'ㄶ' => Some('ㄴ'),
        'ㄷ' | 'ㄸ' => Some('ㄷ'),
        'ㄹ' | 'ㄺ' | 'ㄻ' | 'ㄼ' | 'ㄽ' | 'ㄾ' | 'ㄿ' | 'ㅀ' => Some('ㄹ'),
        'ㅁ' => Some('ㅁ'),
        'ㅂ' | 'ㅃ' | 'ㅄ' => Some('ㅂ'),
        'ㅅ' | 'ㅆ' => Some('ㅅ'),
        'ㅇ' => Some('ㅇ'),
        'ㅈ' | 'ㅉ' => Some('ㅈ'),
        'ㅊ' => Some('ㅊ'),
        'ㅋ' => Some('ㅋ'),
        'ㅌ' => Some('ㅌ'),
        'ㅍ' => Some('ㅍ'),
        'ㅎ' => Some('ㅎ'),
        _ => None,
    }
}

/// Decompose a Hangul syllable into `(choseong 0..19, jungseong 0..21, jongseong 0..28)`.
pub fn decompose_hangul_syllable(ch: char) -> Option<(u8, u8, u8)> {
    let cp = ch as u32;
    if !(HANGUL_SYLLABLE_BASE..=HANGUL_SYLLABLE_END).contains(&cp) {
        return None;
    }
    let s_idx = cp - HANGUL_SYLLABLE_BASE;
    let cho = (s_idx / HANGUL_N_COUNT) as u8;
    let jung = ((s_idx % HANGUL_N_COUNT) / HANGUL_JONG_COUNT) as u8;
    let jong = (s_idx % HANGUL_JONG_COUNT) as u8;
    Some((cho, jung, jong))
}

fn fold_extended_latin_to_ascii_upper(ch: char) -> Option<char> {
    match ch {
        'À'..='Å' | 'à'..='å' => Some('A'),
        'Ç' | 'ç' => Some('C'),
        'È'..='Ë' | 'è'..='ë' => Some('E'),
        'Ì'..='Ï' | 'ì'..='ï' => Some('I'),
        'Ñ' | 'ñ' => Some('N'),
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => Some('O'),
        'Ù'..='Ü' | 'ù'..='ü' => Some('U'),
        'Ý' | 'ý' | 'ÿ' => Some('Y'),
        _ => None,
    }
}

/// Compare two index terms using Korean Hangul Jamo + English case-insensitive + natural numeric collation.
pub fn compare_index_terms(
    a: &str,
    b: &str,
    script_order: ScriptGroupOrder,
    double_mode: DoubleConsonantCollation,
) -> Ordering {
    let ga = classify_index_group(a, false).sort_rank(script_order);
    let gb = classify_index_group(b, false).sort_rank(script_order);
    let grp_cmp = ga.cmp(&gb);
    if grp_cmp != Ordering::Equal {
        return grp_cmp;
    }

    let ka = build_collation_tokens(a, double_mode);
    let kb = build_collation_tokens(b, double_mode);
    let prim_cmp = ka.cmp(&kb);
    if prim_cmp != Ordering::Equal {
        return prim_cmp;
    }

    // Deterministic tie-breaker on exact raw Unicode scalar values.
    a.cmp(b)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum CollationUnit {
    /// Hangul unit: `(primary_cho_weight, exact_cho, jung, jong)`.
    Hangul(u8, u8, u8, u8),
    /// ASCII / extended Latin lowercase character + original case tie-breaker (`0` upper, `1` lower).
    Latin(char, u8),
    /// Natural numeric run (so `"Chapter 2"` precedes `"Chapter 10"`).
    Number(u64, usize),
    /// Punctuation / symbol / whitespace.
    Other(u32),
}

fn build_collation_tokens(s: &str, double_mode: DoubleConsonantCollation) -> Vec<CollationUnit> {
    let mut out = Vec::new();
    let chars: Vec<char> = s.trim().chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            // Collapse contiguous whitespace to a single low-weight separator.
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            out.push(CollationUnit::Other(0));
            continue;
        }
        if ch.is_ascii_digit() {
            let start = i;
            let mut val = 0u64;
            while i < chars.len() && chars[i].is_ascii_digit() {
                let d = (chars[i] as u64).saturating_sub('0' as u64);
                val = val.saturating_mul(10).saturating_add(d);
                i += 1;
            }
            out.push(CollationUnit::Number(val, i - start));
            continue;
        }
        if let Some((cho, jung, jong)) = decompose_hangul_syllable(ch) {
            let primary_cho = match double_mode {
                DoubleConsonantCollation::StandardJamoOrder => cho,
                DoubleConsonantCollation::InterleavedWithBase => {
                    CHOSUNG_19_TO_14_BUCKET[usize::from(cho)] as u8
                }
            };
            out.push(CollationUnit::Hangul(primary_cho, cho, jung, jong));
            i += 1;
            continue;
        }
        if ch.is_ascii_alphabetic() {
            let case_tie = if ch.is_ascii_uppercase() { 0 } else { 1 };
            out.push(CollationUnit::Latin(ch.to_ascii_lowercase(), case_tie));
            i += 1;
            continue;
        }
        if let Some(folded) = fold_extended_latin_to_ascii_upper(ch) {
            let case_tie = if ch.is_uppercase() { 0 } else { 1 };
            out.push(CollationUnit::Latin(folded.to_ascii_lowercase(), case_tie));
            i += 1;
            continue;
        }
        out.push(CollationUnit::Other(ch as u32));
        i += 1;
    }
    out
}

/// Collapse a list of `(chapter_label, page_number, display_override, emphasis)` locators
/// into deduplicated, sorted, consecutive ranges (e.g., `12, 13, 14, 15, 22` → `12–15, 22`).
pub fn collapse_page_locators(
    raw_locators: &[(Option<String>, u32, Option<String>, IndexPageEmphasis)],
    config: &BackIndexConfig,
) -> Vec<IndexLocatorSpan> {
    // Deduplicate identical `(chapter_label, page_number)` merging emphasis (`Bold` > `Italic` > `Normal`).
    let mut dedup: BTreeMap<(Option<String>, u32), (Option<String>, IndexPageEmphasis)> =
        BTreeMap::new();
    for (ch_label, page, disp_ov, emp) in raw_locators {
        if *page == 0 && disp_ov.is_none() {
            continue;
        }
        let key = (ch_label.clone(), *page);
        dedup
            .entry(key)
            .and_modify(|(existing_ov, existing_emp)| {
                *existing_emp = existing_emp.merge(*emp);
                if existing_ov.is_none() && disp_ov.is_some() {
                    *existing_ov = disp_ov.clone();
                }
            })
            .or_insert_with(|| (disp_ov.clone(), *emp));
    }

    let ordered: Vec<(Option<String>, u32, Option<String>, IndexPageEmphasis)> = dedup
        .into_iter()
        .map(|((ch, p), (ov, emp))| (ch, p, ov, emp))
        .collect();

    if ordered.is_empty() {
        return Vec::new();
    }

    let min_run = config.min_range_length.max(2);
    let mut spans = Vec::new();
    let mut i = 0usize;

    while i < ordered.len() {
        let (ref ch0, p0, ref ov0, emp0) = ordered[i];
        // Pre-formatted non-numeric overrides (like Roman numerals `"iv"`) are kept standalone.
        if let Some(ov_str) = ov0 {
            let trimmed = ov_str.trim();
            if !trimmed.is_empty() {
                spans.push(IndexLocatorSpan {
                    start_page: p0,
                    end_page: p0,
                    chapter_label: ch0.clone(),
                    emphasis: emp0,
                    display_text: trimmed.to_string(),
                    markdown_text: emp0.format_markdown(trimmed),
                });
                i += 1;
                continue;
            }
        }

        let mut j = i + 1;
        let mut run_emp = emp0;
        while j < ordered.len() {
            let (ref ch_j, p_j, ref ov_j, emp_j) = ordered[j];
            if ov_j.is_some() {
                break;
            }
            if ch_j != ch0 {
                break;
            }
            let prev_p = ordered[j - 1].1;
            if p_j != prev_p.saturating_add(1) {
                break;
            }
            if config.break_range_on_emphasis_change && emp_j != emp0 {
                break;
            }
            run_emp = run_emp.merge(emp_j);
            j += 1;
        }

        let run_len = j - i;
        if run_len >= min_run {
            let end_p = ordered[j - 1].1;
            let start_str = format_locator_page(ch0.as_deref(), p0, &config.chapter_prefix);
            let end_str = format_locator_page(ch0.as_deref(), end_p, &config.chapter_prefix);
            let disp = format!("{}{}{}", start_str, config.range_separator, end_str);
            spans.push(IndexLocatorSpan {
                start_page: p0,
                end_page: end_p,
                chapter_label: ch0.clone(),
                emphasis: run_emp,
                display_text: disp.clone(),
                markdown_text: run_emp.format_markdown(&disp),
            });
            i = j;
        } else {
            // Emit each page in the short run individually.
            for item in &ordered[i..j] {
                let disp = format_locator_page(item.0.as_deref(), item.1, &config.chapter_prefix);
                spans.push(IndexLocatorSpan {
                    start_page: item.1,
                    end_page: item.1,
                    chapter_label: item.0.clone(),
                    emphasis: item.3,
                    display_text: disp.clone(),
                    markdown_text: item.3.format_markdown(&disp),
                });
            }
            i = j;
        }
    }

    spans
}

fn format_locator_page(
    chapter_label: Option<&str>,
    page_number: u32,
    prefix_fmt: &ChapterPrefixFormat,
) -> String {
    prefix_fmt.format_prefixed(
        chapter_label,
        page_number,
        crate::model::NumberFormat::Digit,
    )
}

/// Complete Back-of-Book Index (`찾아보기` / `색인`) compiler.
#[derive(Debug, Clone)]
pub struct BackOfBookIndexCompiler {
    config: BackIndexConfig,
}

impl Default for BackOfBookIndexCompiler {
    fn default() -> Self {
        Self::new(BackIndexConfig::default())
    }
}

impl BackOfBookIndexCompiler {
    /// Construct a new compiler with the given [`BackIndexConfig`].
    pub fn new(config: BackIndexConfig) -> Self {
        Self { config }
    }

    /// Borrow the active configuration.
    pub fn config(&self) -> &BackIndexConfig {
        &self.config
    }

    /// Compile raw [`RawIndexMark`] records into grouped, sorted, range-collapsed,
    /// multi-column balanced [`CompiledIndex`] pages.
    pub fn compile(&self, marks: &[RawIndexMark]) -> CompiledIndex {
        let mut tree: BTreeMap<String, RawTreeNode> = BTreeMap::new();
        let mut diagnostics: Vec<IndexDiagnostic> = Vec::new();

        for mark in marks {
            let primary = mark.primary.trim();
            if primary.is_empty() {
                diagnostics.push(IndexDiagnostic::EmptyPrimaryTermSkipped {
                    page_number: mark.page_number,
                });
                continue;
            }
            let primary_key = normalize_merge_key(primary);
            let p_node = tree
                .entry(primary_key)
                .or_insert_with(|| RawTreeNode::new(primary, mark.sort_key_override.as_deref()));

            if p_node.sort_term_override.is_none() && mark.sort_key_override.is_some() {
                p_node.sort_term_override = mark.sort_key_override.clone();
            }

            let target_node = if let Some(ref sec_raw) = mark.secondary {
                let sec = sec_raw.trim();
                if sec.is_empty() {
                    p_node
                } else {
                    let s_node = p_node
                        .children
                        .entry(normalize_merge_key(sec))
                        .or_insert_with(|| RawTreeNode::new(sec, None));
                    if let Some(ref ter_raw) = mark.tertiary {
                        let ter = ter_raw.trim();
                        if ter.is_empty() {
                            s_node
                        } else {
                            s_node
                                .children
                                .entry(normalize_merge_key(ter))
                                .or_insert_with(|| RawTreeNode::new(ter, None))
                        }
                    } else {
                        s_node
                    }
                }
            } else {
                p_node
            };

            if mark.page_number > 0 || mark.display_page_override.is_some() {
                target_node.locators.push((
                    mark.chapter_label.clone(),
                    mark.page_number,
                    mark.display_page_override.clone(),
                    mark.emphasis,
                ));
            }
            if let Some(ref xref) = mark.cross_ref {
                target_node.cross_refs.insert(xref.clone());
            }
        }

        // Validate cross-references against known primary terms and detect `See` cycles.
        let known_primaries: BTreeSet<String> = tree.keys().cloned().collect();
        validate_cross_references(&tree, &known_primaries, &mut diagnostics);

        // Compile every primary node recursively and bucket into `IndexGroupHeader` sections.
        let mut grouped: BTreeMap<(u8, u32), (IndexGroupHeader, Vec<CompiledIndexEntry>)> =
            BTreeMap::new();
        let mut total_primary_entries = 0usize;
        let mut total_all_entries = 0usize;
        let mut total_locators = 0usize;

        for node in tree.values() {
            let compiled = self.finalize_node(node, 0, &mut total_all_entries, &mut total_locators);
            total_primary_entries += 1;
            let header =
                classify_index_group(&compiled.sort_term, self.config.separate_numeric_group);
            let rank = header.sort_rank(self.config.script_order);
            grouped
                .entry(rank)
                .or_insert_with(|| (header, Vec::new()))
                .1
                .push(compiled);
        }

        // Sort entries inside each section group using Korean 가나다 + English + numeric collation.
        let mut groups: Vec<IndexSectionGroup> = Vec::with_capacity(grouped.len());
        for (_, (header, mut entries)) in grouped {
            entries.sort_by(|a, b| {
                compare_index_terms(
                    &a.sort_term,
                    &b.sort_term,
                    self.config.script_order,
                    self.config.double_consonant_collation,
                )
            });
            groups.push(IndexSectionGroup {
                header,
                label: header.display_label(self.config.korean_locale),
                entries,
            });
        }

        // Paginate into 2/3-column balanced index pages.
        let pages = self.paginate_groups(&groups);
        let page_count = pages.len();
        let fp = fingerprint_compiled_index(&self.config.title, &groups, page_count);

        CompiledIndex {
            title: self.config.title.clone(),
            groups,
            pages,
            page_count,
            total_primary_entries,
            total_all_entries,
            total_locators,
            diagnostics,
            content_fingerprint: fp,
        }
    }

    fn finalize_node(
        &self,
        node: &RawTreeNode,
        depth: u8,
        total_all_entries: &mut usize,
        total_locators: &mut usize,
    ) -> CompiledIndexEntry {
        *total_all_entries += 1;
        let locators = collapse_page_locators(&node.locators, &self.config);
        *total_locators += locators.len();

        let formatted_locators = locators
            .iter()
            .map(|l| l.display_text.as_str())
            .collect::<Vec<_>>()
            .join(&self.config.locator_separator);
        let formatted_locators_markdown = locators
            .iter()
            .map(|l| l.markdown_text.as_str())
            .collect::<Vec<_>>()
            .join(&self.config.locator_separator);

        let cross_refs: Vec<IndexCrossRef> = node.cross_refs.iter().cloned().collect();
        let formatted_cross_refs = format_cross_refs(&cross_refs, self.config.korean_locale);

        let mut children: Vec<CompiledIndexEntry> = node
            .children
            .values()
            .map(|child| self.finalize_node(child, depth + 1, total_all_entries, total_locators))
            .collect();
        children.sort_by(|a, b| {
            compare_index_terms(
                &a.sort_term,
                &b.sort_term,
                self.config.script_order,
                self.config.double_consonant_collation,
            )
        });

        let sort_term = node
            .sort_term_override
            .clone()
            .unwrap_or_else(|| node.display_term.clone());

        CompiledIndexEntry {
            depth,
            term: node.display_term.clone(),
            sort_term,
            locators,
            formatted_locators,
            formatted_locators_markdown,
            cross_refs,
            formatted_cross_refs,
            children,
        }
    }

    fn column_width_px(&self) -> f64 {
        let cols = self.config.columns.clamp(1, 4);
        let total_gutter = self.config.column_gutter_px.max(0.0) * (cols.saturating_sub(1) as f64);
        ((self.config.content_rect.width - total_gutter) / (cols as f64)).max(72.0)
    }

    fn flatten_groups_to_lines(&self, groups: &[IndexSectionGroup]) -> Vec<IndexLine> {
        let col_w = self.column_width_px();
        let mut lines = Vec::new();
        for (g_idx, group) in groups.iter().enumerate() {
            let header_h = self.config.group_header_height_px
                + if g_idx > 0 {
                    self.config.group_space_before_px
                } else {
                    0.0
                };
            lines.push(IndexLine {
                kind: IndexLineKind::GroupHeader,
                owning_primary: String::new(),
                text: group.label.clone(),
                markdown_text: format!("**{}**", group.label),
                indent_px: 0.0,
                height_px: header_h,
                y_px: 0.0,
            });
            for entry in &group.entries {
                self.flatten_entry_recursive(entry, &entry.term, col_w, &mut lines);
            }
        }
        lines
    }

    fn flatten_entry_recursive(
        &self,
        entry: &CompiledIndexEntry,
        owning_primary: &str,
        col_w: f64,
        out: &mut Vec<IndexLine>,
    ) {
        let indent = match entry.depth {
            0 => 0.0,
            1 => self.config.secondary_indent_px,
            _ => self.config.tertiary_indent_px,
        };
        let kind = match entry.depth {
            0 => IndexLineKind::PrimaryEntry,
            1 => IndexLineKind::SecondaryEntry,
            _ => IndexLineKind::TertiaryEntry,
        };

        let plain_line = compose_entry_line(entry, &self.config.term_locator_separator, false);
        let md_line = compose_entry_line(entry, &self.config.term_locator_separator, true);

        let first_w = (col_w - indent).max(self.config.entry_font_size_px * 4.0);
        let cont_w = (col_w - indent - self.config.wrap_hanging_indent_px)
            .max(self.config.entry_font_size_px * 4.0);
        let wrapped = wrap_toc_text(
            &plain_line,
            first_w,
            cont_w,
            self.config.entry_font_size_px,
            false,
        );

        for (w_idx, seg) in wrapped.into_iter().enumerate() {
            let line_kind = if w_idx == 0 {
                kind
            } else {
                IndexLineKind::WrappedContinuation
            };
            let line_indent = if w_idx == 0 {
                indent
            } else {
                indent + self.config.wrap_hanging_indent_px
            };
            let md = if w_idx == 0
                && estimate_text_width_px(&plain_line, self.config.entry_font_size_px, false)
                    <= first_w
            {
                md_line.clone()
            } else {
                seg.clone()
            };
            out.push(IndexLine {
                kind: line_kind,
                owning_primary: owning_primary.to_string(),
                text: seg,
                markdown_text: md,
                indent_px: line_indent,
                height_px: self.config.line_height_px,
                y_px: 0.0,
            });
        }

        for child in &entry.children {
            self.flatten_entry_recursive(child, owning_primary, col_w, out);
        }
    }

    fn paginate_groups(&self, groups: &[IndexSectionGroup]) -> Vec<IndexPage> {
        let flat = self.flatten_groups_to_lines(groups);
        if flat.is_empty() {
            return Vec::new();
        }

        let col_count = self.config.columns.clamp(1, 4);
        let col_w = self.column_width_px();
        let gutter = self.config.column_gutter_px.max(0.0);
        let first_top = self.config.content_rect.y + self.config.title_banner_height_px;
        let first_col_h =
            (self.config.content_rect.height - self.config.title_banner_height_px).max(36.0);
        let cont_top = self.config.content_rect.y;
        let cont_col_h = self.config.content_rect.height.max(36.0);

        let mut pages = Vec::new();
        let mut cursor = 0usize;

        while cursor < flat.len() {
            let local_page_idx = pages.len();
            let top_y = if local_page_idx == 0 {
                first_top
            } else {
                cont_top
            };
            let max_col_h = if local_page_idx == 0 {
                first_col_h
            } else {
                cont_col_h
            };

            let remaining = &flat[cursor..];
            let page_take = greedy_index_page_take(
                remaining,
                col_count,
                max_col_h,
                self.config.orphan_group_header_guard,
            );
            let is_last_page = cursor + page_take >= flat.len();
            let slice = &flat[cursor..(cursor + page_take)];

            let target_h = if is_last_page && col_count > 1 && self.config.balance_last_page {
                compute_balanced_index_col_height(
                    slice,
                    col_count,
                    max_col_h,
                    self.config.orphan_group_header_guard,
                )
            } else {
                max_col_h
            };

            let columns = self
                .pack_index_columns(slice, col_count, top_y, col_w, gutter, max_col_h, target_h);

            pages.push(IndexPage {
                local_page_index: local_page_idx,
                banner_title: if local_page_idx == 0 {
                    Some(self.config.title.clone())
                } else {
                    None
                },
                columns,
            });
            cursor += page_take;
        }

        pages
    }

    #[allow(clippy::too_many_arguments)]
    fn pack_index_columns(
        &self,
        lines: &[IndexLine],
        col_count: usize,
        top_y: f64,
        col_w: f64,
        gutter: f64,
        max_col_h: f64,
        target_col_h: f64,
    ) -> Vec<IndexColumn> {
        let mut columns = Vec::with_capacity(col_count);
        let mut idx = 0usize;
        let cont_suffix = if self.config.korean_locale {
            "(계속)"
        } else {
            "(continued)"
        };

        for col in 0..col_count {
            let col_x = self.config.content_rect.x + (col as f64) * (col_w + gutter);
            let mut used_h = 0.0f64;
            let mut placed: Vec<IndexLine> = Vec::new();
            let col_start = idx;

            // If this column starts mid-primary entry (Secondary/Tertiary/WrappedContinuation),
            // emit a continued primary heading so the reader immediately sees context.
            if idx < lines.len()
                && self.config.emit_continued_headings
                && matches!(
                    lines[idx].kind,
                    IndexLineKind::SecondaryEntry
                        | IndexLineKind::TertiaryEntry
                        | IndexLineKind::WrappedContinuation
                )
                && !lines[idx].owning_primary.is_empty()
            {
                let cont_text = format!("{} {}", lines[idx].owning_primary, cont_suffix);
                placed.push(IndexLine {
                    kind: IndexLineKind::ContinuedPrimaryHeading,
                    owning_primary: lines[idx].owning_primary.clone(),
                    text: cont_text.clone(),
                    markdown_text: format!("*{}*", cont_text),
                    indent_px: 0.0,
                    height_px: self.config.line_height_px,
                    y_px: top_y + used_h,
                });
                used_h += self.config.line_height_px;
            }

            let cap = if col + 1 < col_count {
                target_col_h
            } else {
                max_col_h * 2.0
            };

            while idx < lines.len() {
                let h = lines[idx].height_px;
                if col + 1 < col_count && idx > col_start && used_h + h > cap + 1e-4 {
                    break;
                }
                // Orphan group-header guard: do not place a GroupHeader alone at column bottom.
                if col + 1 < col_count
                    && self.config.orphan_group_header_guard
                    && lines[idx].kind == IndexLineKind::GroupHeader
                    && idx + 1 < lines.len()
                    && idx > col_start
                    && used_h + h + lines[idx + 1].height_px > cap + 1e-4
                {
                    break;
                }
                let mut item = lines[idx].clone();
                item.y_px = top_y + used_h;
                placed.push(item);
                used_h += h;
                idx += 1;
            }

            columns.push(IndexColumn {
                column_index: col,
                bounds: RectPx {
                    x: col_x,
                    y: top_y,
                    width: col_w,
                    height: max_col_h,
                },
                used_height_px: used_h,
                lines: placed,
            });
        }

        columns
    }
}

struct RawTreeNode {
    display_term: String,
    sort_term_override: Option<String>,
    locators: Vec<(Option<String>, u32, Option<String>, IndexPageEmphasis)>,
    cross_refs: BTreeSet<IndexCrossRef>,
    children: BTreeMap<String, RawTreeNode>,
}

impl RawTreeNode {
    fn new(display_term: &str, sort_term_override: Option<&str>) -> Self {
        Self {
            display_term: display_term.to_string(),
            sort_term_override: sort_term_override.map(str::to_string),
            locators: Vec::new(),
            cross_refs: BTreeSet::new(),
            children: BTreeMap::new(),
        }
    }
}

fn normalize_merge_key(term: &str) -> String {
    term.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn compose_entry_line(entry: &CompiledIndexEntry, sep: &str, markdown: bool) -> String {
    let locs = if markdown {
        &entry.formatted_locators_markdown
    } else {
        &entry.formatted_locators
    };
    let mut out = entry.term.clone();
    if !locs.is_empty() {
        out.push_str(sep);
        out.push_str(locs);
    }
    if !entry.formatted_cross_refs.is_empty() {
        if locs.is_empty() {
            out.push_str(". ");
        } else {
            out.push_str("; ");
        }
        out.push_str(&entry.formatted_cross_refs);
    }
    out
}

fn format_cross_refs(refs: &[IndexCrossRef], korean_locale: bool) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let mut sees = Vec::new();
    let mut see_alsos = Vec::new();
    let mut see_unders = Vec::new();

    for r in refs {
        match r {
            IndexCrossRef::See(t) => sees.push(t.as_str()),
            IndexCrossRef::SeeAlso(t) => see_alsos.push(t.as_str()),
            IndexCrossRef::SeeUnder { target, subentry } => {
                if korean_locale {
                    see_unders.push(format!("{}({}) 참조", target, subentry));
                } else {
                    see_unders.push(format!("See {} under {}", subentry, target));
                }
            }
        }
    }

    let mut parts = Vec::new();
    if !sees.is_empty() {
        if korean_locale {
            parts.push(format!("{} 참조", sees.join(", ")));
        } else {
            parts.push(format!("See {}", sees.join("; ")));
        }
    }
    if !see_unders.is_empty() {
        parts.extend(see_unders);
    }
    if !see_alsos.is_empty() {
        if korean_locale {
            parts.push(format!("{} 함께 보기", see_alsos.join(", ")));
        } else {
            parts.push(format!("See also {}", see_alsos.join("; ")));
        }
    }
    parts.join("; ")
}

fn validate_cross_references(
    tree: &BTreeMap<String, RawTreeNode>,
    known_primaries: &BTreeSet<String>,
    diagnostics: &mut Vec<IndexDiagnostic>,
) {
    // Build redirect adjacency for primary `See` cycle detection.
    let mut redirect_edges: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (key, node) in tree {
        check_node_refs_recursive(node, known_primaries, diagnostics);
        for xref in &node.cross_refs {
            if xref.is_redirect() {
                let target_key = normalize_merge_key(xref.target_primary());
                redirect_edges
                    .entry(key.clone())
                    .or_default()
                    .push(target_key);
            }
        }
    }

    // Detect `See` redirect cycles deterministically via DFS.
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut reported_cycles: BTreeSet<Vec<String>> = BTreeSet::new();

    for start in redirect_edges.keys() {
        if visited.contains(start) {
            continue;
        }
        let mut path: Vec<String> = Vec::new();
        let mut in_stack: BTreeSet<String> = BTreeSet::new();
        dfs_see_cycles(
            start,
            &redirect_edges,
            &mut visited,
            &mut in_stack,
            &mut path,
            &mut reported_cycles,
        );
    }

    for cycle in reported_cycles {
        let display_cycle = cycle
            .iter()
            .map(|k| {
                tree.get(k)
                    .map(|n| n.display_term.clone())
                    .unwrap_or_else(|| k.clone())
            })
            .collect();
        diagnostics.push(IndexDiagnostic::CircularCrossRef {
            cycle_terms: display_cycle,
        });
    }
}

fn check_node_refs_recursive(
    node: &RawTreeNode,
    known_primaries: &BTreeSet<String>,
    diagnostics: &mut Vec<IndexDiagnostic>,
) {
    for xref in &node.cross_refs {
        let target_key = normalize_merge_key(xref.target_primary());
        if !known_primaries.contains(&target_key) {
            diagnostics.push(IndexDiagnostic::BrokenCrossRef {
                source_term: node.display_term.clone(),
                target_term: xref.target_primary().to_string(),
            });
        }
    }
    for child in node.children.values() {
        check_node_refs_recursive(child, known_primaries, diagnostics);
    }
}

fn dfs_see_cycles(
    curr: &str,
    edges: &BTreeMap<String, Vec<String>>,
    visited: &mut BTreeSet<String>,
    in_stack: &mut BTreeSet<String>,
    path: &mut Vec<String>,
    reported: &mut BTreeSet<Vec<String>>,
) {
    visited.insert(curr.to_string());
    in_stack.insert(curr.to_string());
    path.push(curr.to_string());

    if let Some(neighbors) = edges.get(curr) {
        for next in neighbors {
            if in_stack.contains(next) {
                if let Some(pos) = path.iter().position(|x| x == next) {
                    let mut cycle = path[pos..].to_vec();
                    cycle.push(next.clone());
                    reported.insert(cycle);
                }
            } else if !visited.contains(next) {
                dfs_see_cycles(next, edges, visited, in_stack, path, reported);
            }
        }
    }

    path.pop();
    in_stack.remove(curr);
}

fn greedy_index_page_take(
    lines: &[IndexLine],
    col_count: usize,
    max_col_h: f64,
    orphan_guard: bool,
) -> usize {
    if lines.is_empty() {
        return 0;
    }
    let mut idx = 0usize;
    for _col in 0..col_count {
        let mut used = 0.0f64;
        let col_start = idx;
        while idx < lines.len() {
            let h = lines[idx].height_px;
            if idx > col_start && used + h > max_col_h + 1e-4 {
                break;
            }
            if orphan_guard
                && lines[idx].kind == IndexLineKind::GroupHeader
                && idx + 1 < lines.len()
                && idx > col_start
                && used + h + lines[idx + 1].height_px > max_col_h + 1e-4
            {
                break;
            }
            used += h;
            idx += 1;
        }
        if idx >= lines.len() {
            break;
        }
    }
    idx.max(1)
}

fn compute_balanced_index_col_height(
    lines: &[IndexLine],
    col_count: usize,
    max_col_h: f64,
    orphan_guard: bool,
) -> f64 {
    let total_h: f64 = lines.iter().map(|l| l.height_px).sum();
    let max_single: f64 = lines.iter().map(|l| l.height_px).fold(0.0f64, f64::max);
    let mut lo = (total_h / (col_count as f64)).max(max_single);
    let mut hi = max_col_h.max(lo);

    for _ in 0..18 {
        let mid = 0.5 * (lo + hi);
        if greedy_index_page_take(lines, col_count, mid, orphan_guard) >= lines.len() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi.min(max_col_h)
}

fn fingerprint_compiled_index(title: &str, groups: &[IndexSectionGroup], page_count: usize) -> u64 {
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(title.as_bytes());
    buf.push(b'|');
    buf.extend_from_slice(&(page_count as u64).to_le_bytes());
    for g in groups {
        buf.extend_from_slice(g.label.as_bytes());
        buf.push(b':');
        for e in &g.entries {
            hash_entry_recursive(e, &mut buf);
        }
    }
    fnv1a_64(&buf)
}

fn hash_entry_recursive(e: &CompiledIndexEntry, buf: &mut Vec<u8>) {
    buf.push(e.depth);
    buf.extend_from_slice(e.term.as_bytes());
    buf.push(b'=');
    buf.extend_from_slice(e.formatted_locators_markdown.as_bytes());
    buf.push(b';');
    buf.extend_from_slice(e.formatted_cross_refs.as_bytes());
    buf.push(b'\n');
    for c in &e.children {
        hash_entry_recursive(c, buf);
    }
}

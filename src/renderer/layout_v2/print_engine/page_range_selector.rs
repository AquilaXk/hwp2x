//! Hancom/Office Page-Range Expression Parser, Section Resolver & Tray Sheet-Order Permuter.
//!
//! Provides a complete, deterministic print-range engine supporting:
//! - Full Hancom HWP / Microsoft Word / Adobe Acrobat page-range syntax:
//!   - Single pages (`"5"`), inclusive ranges (`"3-5"`), descending ranges (`"8-4"`),
//!     open-ended ranges (`"9-"`, `"-4"`, `"-"`), and stepped ranges (`"1-20:2"`, `"2-16/3"`).
//!   - Section-qualified references (`"s1p2"`, `"p2s1"`, `"s2"`, `"s1p2-s2p4"`, `"s1-s3"`,
//!     `"s2p3-"`, `"-s1p5"`), honoring Hancom `NewNumber` section page restarts.
//!   - Global & local modifiers (`"even"`, `"odd"`, `"reverse"`, `"all"`, `"current"`, `"first"`,
//!     `"last"`, `"last-2"`, plus Korean Hancom aliases `"전체"`, `"짝수"`, `"홀수"`, `"역순"`,
//!     `"현재"`, `"처음"`, `"마지막"`).
//!   - Exclusion clauses (`"!5"`, `"!10-12"`, `"all, !3, !s2p1-s2p2"`).
//! - Structured parse errors with exact byte spans and diagnostic codes.
//! - Duplicate/overlap normalization, bounds policies, and canonical expression minification.
//! - Automatic blank-sheet insertion for chapter recto starts (`StartChapterOnRecto`),
//!   section recto starts, duplex even padding, and booklet multiple padding.
//! - Deterministic physical sheet-order permutation for face-down and face-up printer trays,
//!   including two-pass manual duplex planning and a physical stack simulator verifying
//!   exact reading order.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;

/// Maximum number of tokens accepted from a single page-range expression to prevent DoS.
pub const MAX_RANGE_EXPR_TOKENS: usize = 2048;

/// Maximum number of expanded page slots allowed from a single selection evaluation.
pub const MAX_EXPANDED_PAGE_SLOTS: usize = 100_000;

/// Maximum byte length of a page-range expression string.
pub const MAX_RANGE_EXPR_BYTES: usize = 16_384;

/// Byte span `[start, end)` within the original page-range expression string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenSpan {
    pub start: usize,
    pub end: usize,
}

impl TokenSpan {
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    pub const fn merge(self, other: Self) -> Self {
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self { start, end }
    }

    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// Structured classification for page-range lexing, parsing, and evaluation failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PageRangeErrorKind {
    EmptyExpression,
    ExpressionTooLong,
    ExpressionTooComplex,
    UnexpectedCharacter,
    UnexpectedToken,
    UnexpectedEndOfInput,
    InvalidInteger,
    ZeroPageNumber,
    ZeroSectionNumber,
    InvalidStepValue,
    MalformedSectionPageRef,
    UnmatchedParenthesis,
    MissingCurrentPageContext,
    EmptyDocument,
    PageOutOfBounds,
    SectionOutOfBounds,
    SectionPageOutOfBounds,
    InvertedCrossSectionRange,
    ConflictingParityModifiers,
    ExpansionLimitExceeded,
    NoPagesSelected,
    InvalidRelativeOffset,
}

/// Detailed error produced while parsing or evaluating a page-range expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageRangeParseError {
    pub kind: PageRangeErrorKind,
    pub span: TokenSpan,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offending_text: Option<String>,
}

impl PageRangeParseError {
    pub fn new(kind: PageRangeErrorKind, span: TokenSpan, message: impl Into<String>) -> Self {
        Self {
            kind,
            span,
            message: message.into(),
            offending_text: None,
        }
    }

    pub fn with_offending(mut self, text: impl Into<String>) -> Self {
        self.offending_text = Some(text.into());
        self
    }
}

impl fmt::Display for PageRangeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "page-range error ({:?}) at {}..{}: {}",
            self.kind, self.span.start, self.span.end, self.message
        )?;
        if let Some(ref tok) = self.offending_text {
            write!(f, " [near '{tok}']")?;
        }
        Ok(())
    }
}

impl std::error::Error for PageRangeParseError {}

/// Lexical token categories emitted by [`RangeLexer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RangeTokenKind {
    Number(usize),
    SectionPage { section: usize, page: Option<usize> },
    Dash,
    Comma,
    Semicolon,
    Colon,
    Slash,
    Bang,
    Plus,
    LParen,
    RParen,
    Keyword(RangeKeyword),
}

/// Recognized keywords (English & Korean Hancom aliases).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RangeKeyword {
    All,
    Even,
    Odd,
    Reverse,
    Current,
    First,
    Last,
}

/// Single lexical token with byte span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeToken {
    pub kind: RangeTokenKind,
    pub span: TokenSpan,
    pub raw: String,
}

/// Hand-written deterministic lexer for Hancom/Office page-range expressions.
pub struct RangeLexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> RangeLexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    pub fn tokenize(mut self) -> Result<Vec<RangeToken>, PageRangeParseError> {
        if self.src.len() > MAX_RANGE_EXPR_BYTES {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::ExpressionTooLong,
                TokenSpan::new(0, self.src.len()),
                format!(
                    "page-range expression length {} exceeds maximum {}",
                    self.src.len(),
                    MAX_RANGE_EXPR_BYTES
                ),
            ));
        }

        let mut tokens = Vec::new();
        while self.pos < self.bytes.len() {
            self.skip_whitespace();
            if self.pos >= self.bytes.len() {
                break;
            }
            if tokens.len() >= MAX_RANGE_EXPR_TOKENS {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ExpressionTooComplex,
                    TokenSpan::new(self.pos, self.src.len()),
                    format!("token count exceeded limit {MAX_RANGE_EXPR_TOKENS}"),
                ));
            }
            let tok = self.next_token()?;
            tokens.push(tok);
        }
        Ok(tokens)
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.bytes.len() {
            let ch = self.peek_char();
            if ch.is_whitespace() {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
    }

    fn peek_char(&self) -> char {
        self.src[self.pos..].chars().next().unwrap_or('\0')
    }

    fn next_token(&mut self) -> Result<RangeToken, PageRangeParseError> {
        let start = self.pos;
        let ch = self.peek_char();

        // Single-character punctuation & Unicode range dashes (en-dash, em-dash, tilde).
        match ch {
            '-' | '–' | '—' | '~' => {
                self.pos += ch.len_utf8();
                return Ok(RangeToken {
                    kind: RangeTokenKind::Dash,
                    span: TokenSpan::new(start, self.pos),
                    raw: self.src[start..self.pos].to_string(),
                });
            }
            ',' | '，' => {
                self.pos += ch.len_utf8();
                return Ok(RangeToken {
                    kind: RangeTokenKind::Comma,
                    span: TokenSpan::new(start, self.pos),
                    raw: self.src[start..self.pos].to_string(),
                });
            }
            ';' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::Semicolon,
                    span: TokenSpan::new(start, self.pos),
                    raw: ";".to_string(),
                });
            }
            ':' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::Colon,
                    span: TokenSpan::new(start, self.pos),
                    raw: ":".to_string(),
                });
            }
            '/' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::Slash,
                    span: TokenSpan::new(start, self.pos),
                    raw: "/".to_string(),
                });
            }
            '!' | '^' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::Bang,
                    span: TokenSpan::new(start, self.pos),
                    raw: self.src[start..self.pos].to_string(),
                });
            }
            '+' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::Plus,
                    span: TokenSpan::new(start, self.pos),
                    raw: "+".to_string(),
                });
            }
            '(' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::LParen,
                    span: TokenSpan::new(start, self.pos),
                    raw: "(".to_string(),
                });
            }
            ')' => {
                self.pos += 1;
                return Ok(RangeToken {
                    kind: RangeTokenKind::RParen,
                    span: TokenSpan::new(start, self.pos),
                    raw: ")".to_string(),
                });
            }
            _ => {}
        }

        if ch.is_ascii_digit() {
            return self.lex_number();
        }

        if ch.is_alphabetic() || ch == '_' {
            return self.lex_identifier_or_section_ref();
        }

        self.pos += ch.len_utf8();
        let bad = &self.src[start..self.pos];
        Err(PageRangeParseError::new(
            PageRangeErrorKind::UnexpectedCharacter,
            TokenSpan::new(start, self.pos),
            format!("unexpected character '{bad}' in page-range expression"),
        )
        .with_offending(bad))
    }

    fn lex_number(&mut self) -> Result<RangeToken, PageRangeParseError> {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let raw = &self.src[start..self.pos];
        let val = raw.parse::<usize>().map_err(|_| {
            PageRangeParseError::new(
                PageRangeErrorKind::InvalidInteger,
                TokenSpan::new(start, self.pos),
                format!("integer literal '{raw}' overflows usize"),
            )
            .with_offending(raw)
        })?;
        Ok(RangeToken {
            kind: RangeTokenKind::Number(val),
            span: TokenSpan::new(start, self.pos),
            raw: raw.to_string(),
        })
    }

    fn lex_identifier_or_section_ref(&mut self) -> Result<RangeToken, PageRangeParseError> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let ch = self.peek_char();
            if ch.is_alphanumeric() || ch == '_' {
                self.pos += ch.len_utf8();
            } else {
                break;
            }
        }
        let raw = &self.src[start..self.pos];
        let span = TokenSpan::new(start, self.pos);

        // Check Korean Hancom keywords first (exact UTF-8 matches).
        match raw {
            "전체" | "모두" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::All),
                    span,
                    raw: raw.to_string(),
                });
            }
            "짝수" | "짝수쪽" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Even),
                    span,
                    raw: raw.to_string(),
                });
            }
            "홀수" | "홀수쪽" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Odd),
                    span,
                    raw: raw.to_string(),
                });
            }
            "역순" | "거꾸로" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Reverse),
                    span,
                    raw: raw.to_string(),
                });
            }
            "현재" | "현재쪽" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Current),
                    span,
                    raw: raw.to_string(),
                });
            }
            "처음" | "첫쪽" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::First),
                    span,
                    raw: raw.to_string(),
                });
            }
            "마지막" | "끝" | "끝쪽" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Last),
                    span,
                    raw: raw.to_string(),
                });
            }
            _ => {}
        }

        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "all" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::All),
                    span,
                    raw: raw.to_string(),
                });
            }
            "even" | "evens" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Even),
                    span,
                    raw: raw.to_string(),
                });
            }
            "odd" | "odds" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Odd),
                    span,
                    raw: raw.to_string(),
                });
            }
            "reverse" | "rev" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Reverse),
                    span,
                    raw: raw.to_string(),
                });
            }
            "current" | "cur" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Current),
                    span,
                    raw: raw.to_string(),
                });
            }
            "first" | "start" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::First),
                    span,
                    raw: raw.to_string(),
                });
            }
            "last" | "end" => {
                return Ok(RangeToken {
                    kind: RangeTokenKind::Keyword(RangeKeyword::Last),
                    span,
                    raw: raw.to_string(),
                });
            }
            _ => {}
        }

        // Try section-qualified forms:
        // 1. `s<sec>p<page>` (Hancom/Word standard, e.g. `s1p2`)
        // 2. `s<sec>` (entire section, e.g. `s2`)
        // 3. `p<page>s<sec>` (Microsoft Word alternate order, e.g. `p3s2`)
        // 4. `p<page>` (explicit global page shorthand, e.g. `p5`)
        if let Some(tok) = parse_section_page_ident(&lower, span, raw)? {
            return Ok(tok);
        }

        Err(PageRangeParseError::new(
            PageRangeErrorKind::UnexpectedToken,
            span,
            format!("unrecognized keyword or section/page specifier '{raw}'"),
        )
        .with_offending(raw))
    }
}

fn parse_section_page_ident(
    lower: &str,
    span: TokenSpan,
    raw: &str,
) -> Result<Option<RangeToken>, PageRangeParseError> {
    if let Some(rest) = lower.strip_prefix('s') {
        if rest.is_empty() {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::MalformedSectionPageRef,
                span,
                "expected section number after 's'",
            )
            .with_offending(raw));
        }
        if let Some((sec_str, page_str)) = rest.split_once('p') {
            if sec_str.is_empty()
                || page_str.is_empty()
                || !sec_str.bytes().all(|b| b.is_ascii_digit())
                || !page_str.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::MalformedSectionPageRef,
                    span,
                    format!("malformed section-page reference '{raw}'; expected s<N>p<M>"),
                )
                .with_offending(raw));
            }
            let section = sec_str.parse::<usize>().map_err(|_| {
                PageRangeParseError::new(
                    PageRangeErrorKind::InvalidInteger,
                    span,
                    format!("section number overflow in '{raw}'"),
                )
                .with_offending(raw)
            })?;
            let page = page_str.parse::<usize>().map_err(|_| {
                PageRangeParseError::new(
                    PageRangeErrorKind::InvalidInteger,
                    span,
                    format!("page number overflow in '{raw}'"),
                )
                .with_offending(raw)
            })?;
            if section == 0 {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ZeroSectionNumber,
                    span,
                    "section numbers are 1-based and cannot be 0",
                )
                .with_offending(raw));
            }
            if page == 0 {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ZeroPageNumber,
                    span,
                    "page numbers are 1-based and cannot be 0",
                )
                .with_offending(raw));
            }
            return Ok(Some(RangeToken {
                kind: RangeTokenKind::SectionPage {
                    section,
                    page: Some(page),
                },
                span,
                raw: raw.to_string(),
            }));
        }

        if rest.bytes().all(|b| b.is_ascii_digit()) {
            let section = rest.parse::<usize>().map_err(|_| {
                PageRangeParseError::new(
                    PageRangeErrorKind::InvalidInteger,
                    span,
                    format!("section number overflow in '{raw}'"),
                )
                .with_offending(raw)
            })?;
            if section == 0 {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ZeroSectionNumber,
                    span,
                    "section numbers are 1-based and cannot be 0",
                )
                .with_offending(raw));
            }
            return Ok(Some(RangeToken {
                kind: RangeTokenKind::SectionPage {
                    section,
                    page: None,
                },
                span,
                raw: raw.to_string(),
            }));
        }

        // Starts with 's' and has digits mixed with invalid letters (e.g. "s1x2")
        if rest.bytes().any(|b| b.is_ascii_digit()) {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::MalformedSectionPageRef,
                span,
                format!("malformed section reference '{raw}'"),
            )
            .with_offending(raw));
        }
    }

    if let Some(rest) = lower.strip_prefix('p') {
        if rest.is_empty() {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::MalformedSectionPageRef,
                span,
                "expected page number after 'p'",
            )
            .with_offending(raw));
        }
        if let Some((page_str, sec_str)) = rest.split_once('s') {
            if page_str.is_empty()
                || sec_str.is_empty()
                || !page_str.bytes().all(|b| b.is_ascii_digit())
                || !sec_str.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::MalformedSectionPageRef,
                    span,
                    format!(
                        "malformed Word-style page-section reference '{raw}'; expected p<M>s<N>"
                    ),
                )
                .with_offending(raw));
            }
            let page = page_str.parse::<usize>().map_err(|_| {
                PageRangeParseError::new(
                    PageRangeErrorKind::InvalidInteger,
                    span,
                    format!("page number overflow in '{raw}'"),
                )
                .with_offending(raw)
            })?;
            let section = sec_str.parse::<usize>().map_err(|_| {
                PageRangeParseError::new(
                    PageRangeErrorKind::InvalidInteger,
                    span,
                    format!("section number overflow in '{raw}'"),
                )
                .with_offending(raw)
            })?;
            if section == 0 {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ZeroSectionNumber,
                    span,
                    "section numbers are 1-based and cannot be 0",
                )
                .with_offending(raw));
            }
            if page == 0 {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ZeroPageNumber,
                    span,
                    "page numbers are 1-based and cannot be 0",
                )
                .with_offending(raw));
            }
            return Ok(Some(RangeToken {
                kind: RangeTokenKind::SectionPage {
                    section,
                    page: Some(page),
                },
                span,
                raw: raw.to_string(),
            }));
        }

        if rest.bytes().all(|b| b.is_ascii_digit()) {
            let page = rest.parse::<usize>().map_err(|_| {
                PageRangeParseError::new(
                    PageRangeErrorKind::InvalidInteger,
                    span,
                    format!("page number overflow in '{raw}'"),
                )
                .with_offending(raw)
            })?;
            if page == 0 {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::ZeroPageNumber,
                    span,
                    "page numbers are 1-based and cannot be 0",
                )
                .with_offending(raw));
            }
            return Ok(Some(RangeToken {
                kind: RangeTokenKind::Number(page),
                span,
                raw: raw.to_string(),
            }));
        }

        if rest.bytes().any(|b| b.is_ascii_digit()) {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::MalformedSectionPageRef,
                span,
                format!("malformed page specifier '{raw}'"),
            )
            .with_offending(raw));
        }
    }

    Ok(None)
}

/// Section-qualified page endpoint (`s1p2` or entire section `s2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionPageRef {
    /// 1-based section index.
    pub section: usize,
    /// Optional 1-based page number within that section. When `None`, refers to the whole section.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
}

/// Logical page endpoint within a page-range clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PageEndpoint {
    /// 1-based global physical page number.
    GlobalPage { page: usize },
    /// Section-qualified page or section boundary (`s1p2`, `s2`).
    SectionRef(SectionPageRef),
    /// First page of the document (`1`).
    First,
    /// Last page of the document (`total_pages`).
    Last,
    /// Relative offset backwards from the last page (`last - offset`).
    LastMinus { offset: usize },
    /// Current cursor page supplied by the caller context.
    Current,
}

/// Local modifier attached to a clause or expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RangeModifier {
    Even,
    Odd,
    Reverse,
}

/// Individual inclusion or exclusion item in a parsed [`PageRangeExpr`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeItem {
    /// When `true`, matching pages are removed from the running selection (`!5`, `!7-9`).
    pub excluded: bool,
    /// Start endpoint (`None` means open start `-4` -> starts at page 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<PageEndpoint>,
    /// End endpoint (`None` when `is_range == false`, or open end `9-` -> ends at last page).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<PageEndpoint>,
    /// True when written as a range with `-` (even if one or both endpoints are omitted).
    pub is_range: bool,
    /// Optional step stride (`1-20:2` -> step 2). Always `>= 1`.
    pub step: usize,
    /// Optional clause-local parity filter (`"1-10 odd"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_parity: Option<ParityFilter>,
    /// True when this clause is the `all` wildcard.
    pub is_all: bool,
    /// Source span for diagnostics.
    pub span: TokenSpan,
}

/// Parsed, normalized AST of a Hancom/Office page-range expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageRangeExpr {
    pub raw: String,
    pub items: Vec<RangeItem>,
    pub global_parity: ParityFilter,
    pub reverse: bool,
}

impl PageRangeExpr {
    /// Returns `true` when the expression selects every page without filtering or reversal.
    pub fn is_trivially_all(&self) -> bool {
        self.global_parity == ParityFilter::All
            && !self.reverse
            && self.items.len() == 1
            && !self.items[0].excluded
            && self.items[0].is_all
            && self.items[0].local_parity.is_none()
            && self.items[0].step == 1
    }

    /// Returns `true` if any item uses a section-qualified reference.
    pub fn has_section_refs(&self) -> bool {
        self.items.iter().any(|item| {
            matches!(item.start, Some(PageEndpoint::SectionRef(_)))
                || matches!(item.end, Some(PageEndpoint::SectionRef(_)))
        })
    }

    /// Returns `true` if any item uses an exclusion (`!`).
    pub fn has_exclusions(&self) -> bool {
        self.items.iter().any(|item| item.excluded)
    }
}

/// Parity filter applied globally or per range clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ParityFilter {
    #[default]
    All,
    OddOnly,
    EvenOnly,
}

impl ParityFilter {
    /// Returns `true` when a 1-based page number passes this parity filter.
    pub const fn matches_page(self, page_1based: usize) -> bool {
        match self {
            Self::All => true,
            Self::OddOnly => !page_1based.is_multiple_of(2),
            Self::EvenOnly => page_1based.is_multiple_of(2),
        }
    }
}

/// Recursive-descent parser turning tokenized Hancom/Office range syntax into [`PageRangeExpr`].
pub struct PageRangeParser {
    tokens: Vec<RangeToken>,
    pos: usize,
    raw: String,
}

impl PageRangeParser {
    /// Parse a page-range expression string into a structured [`PageRangeExpr`].
    pub fn parse(expr: &str) -> Result<PageRangeExpr, PageRangeParseError> {
        let trimmed = expr.trim();
        if trimmed.is_empty() {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::EmptyExpression,
                TokenSpan::new(0, expr.len()),
                "page-range expression is empty",
            ));
        }

        let tokens = RangeLexer::new(expr).tokenize()?;
        if tokens.is_empty() {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::EmptyExpression,
                TokenSpan::new(0, expr.len()),
                "page-range expression contains only whitespace",
            ));
        }

        let mut parser = Self {
            tokens,
            pos: 0,
            raw: expr.to_string(),
        };
        parser.parse_expr()
    }

    fn peek(&self) -> Option<&RangeToken> {
        self.tokens.get(self.pos)
    }

    fn peek_offset(&self, offset: usize) -> Option<&RangeToken> {
        self.tokens.get(self.pos + offset)
    }

    fn bump(&mut self) -> Option<RangeToken> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn is_separator(tok: &RangeToken) -> bool {
        matches!(tok.kind, RangeTokenKind::Comma | RangeTokenKind::Semicolon)
    }

    fn parse_expr(&mut self) -> Result<PageRangeExpr, PageRangeParseError> {
        let mut items: Vec<RangeItem> = Vec::new();
        let mut global_parity: Option<ParityFilter> = None;
        let mut reverse = false;
        let mut expect_clause = false;

        while let Some(tok) = self.peek().cloned() {
            if Self::is_separator(&tok) {
                if expect_clause || (items.is_empty() && global_parity.is_none() && !reverse) {
                    return Err(PageRangeParseError::new(
                        PageRangeErrorKind::UnexpectedToken,
                        tok.span,
                        format!("unexpected separator '{}'", tok.raw),
                    )
                    .with_offending(tok.raw));
                }
                self.bump();
                expect_clause = true;
                continue;
            }

            if matches!(tok.kind, RangeTokenKind::RParen) {
                return Err(PageRangeParseError::new(
                    PageRangeErrorKind::UnmatchedParenthesis,
                    tok.span,
                    "unmatched closing parenthesis ')'",
                )
                .with_offending(")"));
            }

            // Parenthesized sub-group, e.g. `(1-5, 8-10) odd` or `!(2-4)`
            if matches!(tok.kind, RangeTokenKind::LParen) {
                expect_clause = false;
                let group_items = self.parse_parenthesized_group(false)?;
                items.extend(group_items);
                continue;
            }

            // Standalone global modifier (`even`, `odd`, `reverse`) vs prefix modifier (`even 1-10`).
            if let RangeTokenKind::Keyword(kw) = tok.kind {
                match kw {
                    RangeKeyword::Even | RangeKeyword::Odd => {
                        let parity = if kw == RangeKeyword::Even {
                            ParityFilter::EvenOnly
                        } else {
                            ParityFilter::OddOnly
                        };
                        self.bump();
                        expect_clause = false;

                        // If immediately followed by an endpoint/dash (without separator),
                        // treat as local parity modifier on that clause, e.g. `"even 2-10"`.
                        if let Some(next) = self.peek()
                            && self.can_start_clause_atom(next)
                        {
                            let mut clause = self.parse_clause(false)?;
                            clause.local_parity = Some(parity);
                            items.push(clause);
                        } else {
                            if let Some(existing) = global_parity
                                && existing != parity
                            {
                                return Err(PageRangeParseError::new(
                                    PageRangeErrorKind::ConflictingParityModifiers,
                                    tok.span,
                                    "conflicting global parity modifiers: both 'even' and 'odd' specified",
                                )
                                .with_offending(tok.raw));
                            }
                            global_parity = Some(parity);
                        }
                        continue;
                    }
                    RangeKeyword::Reverse => {
                        self.bump();
                        expect_clause = false;
                        reverse = !reverse;
                        continue;
                    }
                    _ => {}
                }
            }

            // Negated parenthesized group `!(...)`
            if matches!(tok.kind, RangeTokenKind::Bang)
                && self
                    .peek_offset(1)
                    .is_some_and(|t| matches!(t.kind, RangeTokenKind::LParen))
            {
                self.bump(); // consume '!'
                expect_clause = false;
                let group_items = self.parse_parenthesized_group(true)?;
                items.extend(group_items);
                continue;
            }

            expect_clause = false;
            let mut clause = self.parse_clause(false)?;

            // Check for trailing clause-local modifier without separator, e.g. `"1-10 odd"`
            while let Some(next) = self.peek().cloned() {
                match next.kind {
                    RangeTokenKind::Keyword(RangeKeyword::Even) => {
                        // Only attach locally if there's no separator before it AND we don't
                        // treat trailing standalone after separator as local.
                        self.bump();
                        clause.local_parity = Some(ParityFilter::EvenOnly);
                    }
                    RangeTokenKind::Keyword(RangeKeyword::Odd) => {
                        self.bump();
                        clause.local_parity = Some(ParityFilter::OddOnly);
                    }
                    RangeTokenKind::Keyword(RangeKeyword::Reverse) => {
                        self.bump();
                        reverse = !reverse;
                    }
                    _ => break,
                }
            }

            items.push(clause);
        }

        if expect_clause {
            let end = self.raw.len();
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::UnexpectedEndOfInput,
                TokenSpan::new(end.saturating_sub(1), end),
                "trailing separator with no following page range clause",
            ));
        }

        // If only global modifiers were specified (e.g. `"even"`, `"odd"`, `"reverse"`, `"even, reverse"`),
        // implicitly operate on the entire document (`all`).
        if items.is_empty() {
            items.push(RangeItem {
                excluded: false,
                start: None,
                end: None,
                is_range: false,
                step: 1,
                local_parity: None,
                is_all: true,
                span: TokenSpan::new(0, self.raw.len()),
            });
        }

        Ok(PageRangeExpr {
            raw: self.raw.clone(),
            items,
            global_parity: global_parity.unwrap_or(ParityFilter::All),
            reverse,
        })
    }

    fn can_start_clause_atom(&self, tok: &RangeToken) -> bool {
        matches!(
            tok.kind,
            RangeTokenKind::Number(_)
                | RangeTokenKind::SectionPage { .. }
                | RangeTokenKind::Dash
                | RangeTokenKind::Bang
                | RangeTokenKind::Keyword(
                    RangeKeyword::All
                        | RangeKeyword::Current
                        | RangeKeyword::First
                        | RangeKeyword::Last
                )
        )
    }

    fn parse_parenthesized_group(
        &mut self,
        negated: bool,
    ) -> Result<Vec<RangeItem>, PageRangeParseError> {
        let lparen = self.bump().ok_or_else(|| {
            PageRangeParseError::new(
                PageRangeErrorKind::UnexpectedEndOfInput,
                TokenSpan::new(self.raw.len(), self.raw.len()),
                "expected '('",
            )
        })?;
        let mut group_items = Vec::new();
        let mut expect_item = true;
        let mut closed = false;

        while let Some(tok) = self.peek().cloned() {
            if matches!(tok.kind, RangeTokenKind::RParen) {
                self.bump();
                closed = true;
                break;
            }
            if Self::is_separator(&tok) {
                if expect_item {
                    return Err(PageRangeParseError::new(
                        PageRangeErrorKind::UnexpectedToken,
                        tok.span,
                        "unexpected separator inside parenthesized group",
                    )
                    .with_offending(tok.raw));
                }
                self.bump();
                expect_item = true;
                continue;
            }
            let clause = self.parse_clause(negated)?;
            group_items.push(clause);
            expect_item = false;
        }

        if !closed {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::UnmatchedParenthesis,
                lparen.span,
                "unclosed '(' in page-range expression",
            )
            .with_offending("("));
        }

        if group_items.is_empty() {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::UnexpectedToken,
                lparen.span,
                "empty parenthesized group '()'",
            )
            .with_offending("()"));
        }

        // Optional parity attached immediately after `)`.
        if let Some(next) = self.peek().cloned() {
            let parity = match next.kind {
                RangeTokenKind::Keyword(RangeKeyword::Even) => Some(ParityFilter::EvenOnly),
                RangeTokenKind::Keyword(RangeKeyword::Odd) => Some(ParityFilter::OddOnly),
                _ => None,
            };
            if let Some(p) = parity {
                self.bump();
                for item in &mut group_items {
                    item.local_parity = Some(p);
                }
            }
        }

        Ok(group_items)
    }

    fn parse_clause(&mut self, inherited_excluded: bool) -> Result<RangeItem, PageRangeParseError> {
        let mut excluded = inherited_excluded;
        let start_span = self
            .peek()
            .map_or(TokenSpan::new(self.raw.len(), self.raw.len()), |t| t.span);

        if let Some(tok) = self.peek()
            && matches!(tok.kind, RangeTokenKind::Bang)
        {
            self.bump();
            excluded = !excluded;
        }

        let cur = self.peek().cloned().ok_or_else(|| {
            PageRangeParseError::new(
                PageRangeErrorKind::UnexpectedEndOfInput,
                start_span,
                "expected page number or range after '!'",
            )
        })?;

        // Keyword `all`
        if matches!(cur.kind, RangeTokenKind::Keyword(RangeKeyword::All)) {
            self.bump();
            let (step, end_span) = self.parse_optional_step(cur.span)?;
            return Ok(RangeItem {
                excluded,
                start: None,
                end: None,
                is_range: false,
                step,
                local_parity: None,
                is_all: true,
                span: start_span.merge(end_span),
            });
        }

        // Open-start range: `-4`, `-s1p4`, or bare `-`
        if matches!(cur.kind, RangeTokenKind::Dash) {
            self.bump();
            let (end_ep, mut end_span) = if self.peek().is_some_and(|t| self.is_endpoint_start(t)) {
                let (ep, sp) = self.parse_endpoint()?;
                (Some(ep), sp)
            } else {
                (None, cur.span)
            };
            let (step, step_span) = self.parse_optional_step(end_span)?;
            end_span = end_span.merge(step_span);
            return Ok(RangeItem {
                excluded,
                start: None,
                end: end_ep,
                is_range: true,
                step,
                local_parity: None,
                is_all: false,
                span: start_span.merge(end_span),
            });
        }

        // Start endpoint
        let (start_ep, mut end_span) = self.parse_endpoint()?;

        // Check for range dash
        if let Some(dash_tok) = self.peek().cloned()
            && matches!(dash_tok.kind, RangeTokenKind::Dash)
        {
            self.bump();
            end_span = dash_tok.span;
            let end_ep = if self.peek().is_some_and(|t| self.is_endpoint_start(t)) {
                let (ep, sp) = self.parse_endpoint()?;
                end_span = sp;
                Some(ep)
            } else {
                None
            };
            let (step, step_span) = self.parse_optional_step(end_span)?;
            end_span = end_span.merge(step_span);
            return Ok(RangeItem {
                excluded,
                start: Some(start_ep),
                end: end_ep,
                is_range: true,
                step,
                local_parity: None,
                is_all: false,
                span: start_span.merge(end_span),
            });
        }

        // Single page or whole section (with optional step, e.g., `s2:2`)
        let (step, step_span) = self.parse_optional_step(end_span)?;
        end_span = end_span.merge(step_span);
        Ok(RangeItem {
            excluded,
            start: Some(start_ep),
            end: None,
            is_range: false,
            step,
            local_parity: None,
            is_all: false,
            span: start_span.merge(end_span),
        })
    }

    fn is_endpoint_start(&self, tok: &RangeToken) -> bool {
        matches!(
            tok.kind,
            RangeTokenKind::Number(_)
                | RangeTokenKind::SectionPage { .. }
                | RangeTokenKind::Keyword(
                    RangeKeyword::Current | RangeKeyword::First | RangeKeyword::Last
                )
        )
    }

    fn parse_endpoint(&mut self) -> Result<(PageEndpoint, TokenSpan), PageRangeParseError> {
        let tok = self.bump().ok_or_else(|| {
            PageRangeParseError::new(
                PageRangeErrorKind::UnexpectedEndOfInput,
                TokenSpan::new(self.raw.len(), self.raw.len()),
                "expected page endpoint",
            )
        })?;

        match tok.kind {
            RangeTokenKind::Number(n) => {
                if n == 0 {
                    return Err(PageRangeParseError::new(
                        PageRangeErrorKind::ZeroPageNumber,
                        tok.span,
                        "page numbers are 1-based; page 0 is invalid",
                    )
                    .with_offending(tok.raw));
                }
                Ok((PageEndpoint::GlobalPage { page: n }, tok.span))
            }
            RangeTokenKind::SectionPage { section, page } => Ok((
                PageEndpoint::SectionRef(SectionPageRef { section, page }),
                tok.span,
            )),
            RangeTokenKind::Keyword(RangeKeyword::First) => Ok((PageEndpoint::First, tok.span)),
            RangeTokenKind::Keyword(RangeKeyword::Current) => Ok((PageEndpoint::Current, tok.span)),
            RangeTokenKind::Keyword(RangeKeyword::Last) => {
                // Support `last-2` ONLY when followed by `- <num>` AND either another `-`
                // follows or this is a standalone offset (disambiguated cleanly: `last-2-last`
                // parses `last-2` as start and `last` as end; `last-3` alone means `total_pages - 3`).
                if let Some(dash) = self.peek().cloned()
                    && matches!(dash.kind, RangeTokenKind::Dash)
                    && let Some(num_tok) = self.peek_offset(1).cloned()
                    && let RangeTokenKind::Number(offset) = num_tok.kind
                {
                    let followed_by_dash = self
                        .peek_offset(2)
                        .is_some_and(|t| matches!(t.kind, RangeTokenKind::Dash));
                    let followed_by_end_or_sep = self.peek_offset(2).is_none_or(|t| {
                        Self::is_separator(t)
                            || matches!(
                                t.kind,
                                RangeTokenKind::RParen
                                    | RangeTokenKind::Colon
                                    | RangeTokenKind::Slash
                                    | RangeTokenKind::Keyword(_)
                            )
                    });
                    if followed_by_dash || followed_by_end_or_sep {
                        self.bump(); // dash
                        self.bump(); // number
                        return Ok((
                            PageEndpoint::LastMinus { offset },
                            tok.span.merge(num_tok.span),
                        ));
                    }
                }
                Ok((PageEndpoint::Last, tok.span))
            }
            _ => Err(PageRangeParseError::new(
                PageRangeErrorKind::UnexpectedToken,
                tok.span,
                format!(
                    "expected page number, section reference, or keyword; found '{}'",
                    tok.raw
                ),
            )
            .with_offending(tok.raw)),
        }
    }

    fn parse_optional_step(
        &mut self,
        prev_span: TokenSpan,
    ) -> Result<(usize, TokenSpan), PageRangeParseError> {
        if let Some(tok) = self.peek().cloned()
            && matches!(tok.kind, RangeTokenKind::Colon | RangeTokenKind::Slash)
        {
            self.bump();
            let step_tok = self.bump().ok_or_else(|| {
                PageRangeParseError::new(
                    PageRangeErrorKind::UnexpectedEndOfInput,
                    tok.span,
                    "expected positive integer step value after ':' or '/'",
                )
                .with_offending(tok.raw)
            })?;
            match step_tok.kind {
                RangeTokenKind::Number(step) => {
                    if step == 0 {
                        return Err(PageRangeParseError::new(
                            PageRangeErrorKind::InvalidStepValue,
                            step_tok.span,
                            "range step stride must be >= 1, got 0",
                        )
                        .with_offending(step_tok.raw));
                    }
                    return Ok((step, step_tok.span));
                }
                _ => {
                    return Err(PageRangeParseError::new(
                        PageRangeErrorKind::InvalidStepValue,
                        step_tok.span,
                        format!("expected integer step stride, found '{}'", step_tok.raw),
                    )
                    .with_offending(step_tok.raw));
                }
            }
        }
        Ok((1, prev_span))
    }
}

/// Convenience function to parse a Hancom/Office page-range expression string.
pub fn parse_page_range_expr(expr: &str) -> Result<PageRangeExpr, PageRangeParseError> {
    PageRangeParser::parse(expr)
}

/// Display numbering style for a document section (matching Hancom HWPX/HWP5 `PageNum`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SectionPageNumberStyle {
    #[default]
    Arabic,
    LowerRoman,
    UpperRoman,
    LowerAlpha,
    UpperAlpha,
    KoreanGanada,
    CircledArabic,
    CjkIdeographic,
}

/// Format a 1-based page number according to [`SectionPageNumberStyle`].
pub fn format_page_number_styled(number: usize, style: SectionPageNumberStyle) -> String {
    if number == 0 {
        return "0".to_string();
    }
    match style {
        SectionPageNumberStyle::Arabic => number.to_string(),
        SectionPageNumberStyle::UpperRoman => format_roman(number, true),
        SectionPageNumberStyle::LowerRoman => format_roman(number, false),
        SectionPageNumberStyle::UpperAlpha => format_alpha(number, true),
        SectionPageNumberStyle::LowerAlpha => format_alpha(number, false),
        SectionPageNumberStyle::KoreanGanada => format_korean_ganada(number),
        SectionPageNumberStyle::CircledArabic => format_circled_arabic(number),
        SectionPageNumberStyle::CjkIdeographic => format_cjk_number(number),
    }
}

fn format_roman(mut n: usize, upper: bool) -> String {
    if n >= 4000 {
        return n.to_string();
    }
    const TABLE: [(usize, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for (val, sym) in TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    if upper { out } else { out.to_ascii_lowercase() }
}

fn format_alpha(mut n: usize, upper: bool) -> String {
    let base = if upper { b'A' } else { b'a' };
    let mut chars = Vec::new();
    while n > 0 {
        n -= 1;
        chars.push((base + (n % 26) as u8) as char);
        n /= 26;
    }
    chars.reverse();
    chars.into_iter().collect()
}

fn format_korean_ganada(n: usize) -> String {
    const GANADA: [char; 14] = [
        '가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파', '하',
    ];
    let idx = (n - 1) % GANADA.len();
    let cycle = (n - 1) / GANADA.len();
    if cycle == 0 {
        GANADA[idx].to_string()
    } else {
        format!("{}{}", GANADA[idx], cycle + 1)
    }
}

fn format_circled_arabic(n: usize) -> String {
    match n {
        1..=20 => {
            char::from_u32(0x2460 + (n as u32 - 1)).map_or_else(|| n.to_string(), |c| c.to_string())
        }
        21..=35 => char::from_u32(0x3251 + (n as u32 - 21))
            .map_or_else(|| n.to_string(), |c| c.to_string()),
        36..=50 => char::from_u32(0x32B1 + (n as u32 - 36))
            .map_or_else(|| n.to_string(), |c| c.to_string()),
        _ => format!("({n})"),
    }
}

fn format_cjk_number(n: usize) -> String {
    const DIGITS: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    if n < 10 {
        return DIGITS[n].to_string();
    }
    if n < 100 {
        let tens = n / 10;
        let ones = n % 10;
        let mut s = String::new();
        if tens > 1 {
            s.push(DIGITS[tens]);
        }
        s.push('十');
        if ones > 0 {
            s.push(DIGITS[ones]);
        }
        return s;
    }
    let mut s = String::new();
    for ch in n.to_string().chars() {
        let d = (ch as u8).saturating_sub(b'0') as usize;
        s.push(DIGITS[d.min(9)]);
    }
    s
}

/// Metadata for one logical document section inside [`DocumentPageMap`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionDescriptor {
    /// 1-based section index.
    pub section_index: usize,
    /// 1-based global page number of the first page in this section.
    pub first_global_page: usize,
    /// Number of physical logical pages belonging to this section.
    pub page_count: usize,
    /// Starting displayed page number (`NewNumber`, default 1 when section restarts, or continuous).
    pub starting_page_number: usize,
    /// Formatting style of displayed page numbers in this section.
    #[serde(default)]
    pub number_style: SectionPageNumberStyle,
    /// Optional section label/title (e.g. `"Chapter 1"`, `"제1장"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// When `true`, this section should begin on a recto (odd) physical page when recto enforcement is active.
    #[serde(default)]
    pub starts_chapter_recto: bool,
}

impl SectionDescriptor {
    /// Last 1-based global page number covered by this section (inclusive).
    pub const fn last_global_page(&self) -> usize {
        if self.page_count == 0 {
            self.first_global_page
        } else {
            self.first_global_page + self.page_count - 1
        }
    }

    /// Last displayed section-local page number (inclusive).
    pub const fn last_display_page(&self) -> usize {
        if self.page_count == 0 {
            self.starting_page_number
        } else {
            self.starting_page_number + self.page_count - 1
        }
    }

    /// Convert a 1-based global page in this section to its displayed section-local number.
    pub const fn global_to_display_page(&self, global_page: usize) -> Option<usize> {
        if self.page_count == 0
            || global_page < self.first_global_page
            || global_page > self.last_global_page()
        {
            return None;
        }
        Some(self.starting_page_number + (global_page - self.first_global_page))
    }

    /// Resolve a section-local page number (either displayed number or 1-based offset) to global page.
    pub const fn resolve_section_page(&self, section_page: usize) -> Option<usize> {
        if self.page_count == 0 || section_page == 0 {
            return None;
        }
        // First match displayed number (handles Hancom `NewNumber` restarts such as starting at 1 or 10).
        if section_page >= self.starting_page_number && section_page <= self.last_display_page() {
            return Some(self.first_global_page + (section_page - self.starting_page_number));
        }
        // Fallback: 1-based positional offset inside the section when `starting_page_number > 1`.
        if section_page <= self.page_count {
            return Some(self.first_global_page + (section_page - 1));
        }
        None
    }
}

/// Complete page-level lookup result returned by [`DocumentPageMap`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageLookupInfo {
    /// 1-based global page number.
    pub global_page: usize,
    /// 1-based section index.
    pub section_index: usize,
    /// 1-based positional page within the section.
    pub section_local_index: usize,
    /// Displayed page number (honoring `starting_page_number`).
    pub display_number: usize,
    /// Formatted label according to the section's [`SectionPageNumberStyle`].
    pub formatted_label: String,
    /// Whether this page marks the start of a chapter that requests recto placement.
    pub is_chapter_start: bool,
    /// Whether the source page itself has no visible paint content.
    pub is_source_blank: bool,
}

/// Complete section-and-page index for a document used during range resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPageMap {
    pub total_pages: usize,
    pub sections: Vec<SectionDescriptor>,
    /// Explicit 1-based global page numbers flagged as chapter starts (in addition to section flags).
    #[serde(default)]
    pub chapter_start_pages: BTreeSet<usize>,
    /// Explicit 1-based global page numbers flagged as blank in the source layout.
    #[serde(default)]
    pub source_blank_pages: BTreeSet<usize>,
    /// Optional active cursor page (1-based) for `"current"` keyword resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_page: Option<usize>,
}

impl DocumentPageMap {
    /// Construct a single-section document map with `total_pages` pages numbered `1..=total_pages`.
    pub fn single_section(total_pages: usize) -> Self {
        let sections = if total_pages == 0 {
            Vec::new()
        } else {
            vec![SectionDescriptor {
                section_index: 1,
                first_global_page: 1,
                page_count: total_pages,
                starting_page_number: 1,
                number_style: SectionPageNumberStyle::Arabic,
                title: None,
                starts_chapter_recto: false,
            }]
        };
        Self {
            total_pages,
            sections,
            chapter_start_pages: BTreeSet::new(),
            source_blank_pages: BTreeSet::new(),
            current_page: (total_pages > 0).then_some(1),
        }
    }

    /// Construct a multi-section map from per-section page counts (each restarting at page 1).
    pub fn from_section_counts(counts: &[usize]) -> Self {
        let mut sections = Vec::with_capacity(counts.len());
        let mut cursor = 1usize;
        for (idx, &count) in counts.iter().enumerate() {
            sections.push(SectionDescriptor {
                section_index: idx + 1,
                first_global_page: cursor,
                page_count: count,
                starting_page_number: 1,
                number_style: SectionPageNumberStyle::Arabic,
                title: None,
                starts_chapter_recto: idx > 0,
            });
            cursor += count;
        }
        let total_pages = cursor.saturating_sub(1);
        Self {
            total_pages,
            sections,
            chapter_start_pages: BTreeSet::new(),
            source_blank_pages: BTreeSet::new(),
            current_page: (total_pages > 0).then_some(1),
        }
    }

    /// Construct from explicit [`SectionDescriptor`] definitions, validating monotonic global ranges.
    pub fn from_sections(mut sections: Vec<SectionDescriptor>) -> Self {
        sections.sort_by_key(|s| s.section_index);
        let mut total = 0usize;
        for sec in &mut sections {
            if sec.first_global_page == 0 {
                sec.first_global_page = total + 1;
            }
            if sec.page_count > 0 {
                total = total.max(sec.last_global_page());
            }
        }
        Self {
            total_pages: total,
            sections,
            chapter_start_pages: BTreeSet::new(),
            source_blank_pages: BTreeSet::new(),
            current_page: (total > 0).then_some(1),
        }
    }

    pub fn with_current_page(mut self, page_1based: usize) -> Self {
        self.current_page = Some(page_1based);
        self
    }

    pub fn mark_chapter_start(&mut self, global_page_1based: usize) {
        if global_page_1based >= 1 && global_page_1based <= self.total_pages {
            self.chapter_start_pages.insert(global_page_1based);
        }
    }

    pub fn mark_source_blank(&mut self, global_page_1based: usize) {
        if global_page_1based >= 1 && global_page_1based <= self.total_pages {
            self.source_blank_pages.insert(global_page_1based);
        }
    }

    /// Look up section descriptor by 1-based section index.
    pub fn section(&self, section_index: usize) -> Option<&SectionDescriptor> {
        self.sections
            .binary_search_by_key(&section_index, |s| s.section_index)
            .ok()
            .map(|i| &self.sections[i])
    }

    /// Look up full metadata for a 1-based global page in O(log S) time.
    pub fn lookup_global(&self, global_page: usize) -> Option<PageLookupInfo> {
        if global_page == 0 || global_page > self.total_pages {
            return None;
        }
        let sec = self.find_section_for_global(global_page);
        if let Some(sec) = sec {
            let local_idx = global_page - sec.first_global_page + 1;
            let display_number = sec.starting_page_number + (local_idx - 1);
            let is_sec_start_chapter = sec.starts_chapter_recto && local_idx == 1;
            let is_chapter_start =
                is_sec_start_chapter || self.chapter_start_pages.contains(&global_page);
            Some(PageLookupInfo {
                global_page,
                section_index: sec.section_index,
                section_local_index: local_idx,
                display_number,
                formatted_label: format_page_number_styled(display_number, sec.number_style),
                is_chapter_start,
                is_source_blank: self.source_blank_pages.contains(&global_page),
            })
        } else {
            Some(PageLookupInfo {
                global_page,
                section_index: 1,
                section_local_index: global_page,
                display_number: global_page,
                formatted_label: global_page.to_string(),
                is_chapter_start: self.chapter_start_pages.contains(&global_page),
                is_source_blank: self.source_blank_pages.contains(&global_page),
            })
        }
    }

    fn find_section_for_global(&self, global_page: usize) -> Option<&SectionDescriptor> {
        // Binary search on first_global_page (sections are sorted by section_index / page order).
        let idx = self
            .sections
            .partition_point(|s| s.first_global_page <= global_page);
        if idx == 0 {
            return None;
        }
        let cand = &self.sections[idx - 1];
        if cand.page_count > 0 && global_page <= cand.last_global_page() {
            Some(cand)
        } else {
            // Fallback linear scan in case non-contiguous descriptors were supplied.
            self.sections.iter().find(|s| {
                s.page_count > 0
                    && global_page >= s.first_global_page
                    && global_page <= s.last_global_page()
            })
        }
    }

    /// Resolve a [`SectionPageRef`] to `(start_global, end_global)` inclusive.
    pub fn resolve_section_ref(
        &self,
        sref: SectionPageRef,
        span: TokenSpan,
    ) -> Result<(usize, usize), PageRangeParseError> {
        let sec = self.section(sref.section).ok_or_else(|| {
            PageRangeParseError::new(
                PageRangeErrorKind::SectionOutOfBounds,
                span,
                format!(
                    "section s{} does not exist (document has {} sections)",
                    sref.section,
                    self.sections.len()
                ),
            )
        })?;
        if sec.page_count == 0 {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::SectionPageOutOfBounds,
                span,
                format!("section s{} contains 0 pages", sref.section),
            ));
        }
        match sref.page {
            None => Ok((sec.first_global_page, sec.last_global_page())),
            Some(p) => {
                let global = sec.resolve_section_page(p).ok_or_else(|| {
                    PageRangeParseError::new(
                        PageRangeErrorKind::SectionPageOutOfBounds,
                        span,
                        format!(
                            "page p{} out of bounds in section s{} (valid displayed {}..={})",
                            p,
                            sref.section,
                            sec.starting_page_number,
                            sec.last_display_page()
                        ),
                    )
                })?;
                Ok((global, global))
            }
        }
    }
}

/// Controls how duplicate and overlapping page references (e.g. `"1-5, 3-7, 2"`) are normalized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplicatePolicy {
    /// Remove duplicates while preserving the exact first-seen sequence order.
    #[default]
    DeduplicateKeepFirst,
    /// Preserve every duplicate occurrence and exact clause order (useful for repeated covers/forms).
    PreserveOrderAndDuplicates,
    /// Deduplicate and sort strictly ascending (`1, 2, 3, ...`).
    SortAscendingUnique,
    /// Deduplicate and sort strictly descending (`N, N-1, ...`).
    SortDescendingUnique,
}

/// Controls how out-of-bounds page numbers are treated during evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutOfBoundsPolicy {
    /// Fail immediately with [`PageRangeErrorKind::PageOutOfBounds`] / `SectionOutOfBounds`.
    #[default]
    StrictError,
    /// Clamp endpoints to `1..=total_pages` so partial ranges still succeed gracefully.
    ClampToDocument,
    /// Silently drop pages outside `1..=total_pages` (failing only if zero pages remain).
    DropOutOfRange,
}

/// Policy for injecting blank sheets to enforce recto (odd-side) starts or sheet-count alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RectoChapterPolicy {
    /// Never insert synthetic blank pages.
    #[default]
    None,
    /// Whenever a chapter-start page would land on an even (verso) slot, insert a blank verso before it.
    StartChapterOnRecto,
    /// Whenever a new section begins on an even (verso) slot, insert a blank verso before it.
    StartSectionOnRecto,
    /// Ensure total slot count is even (suitable for duplex printing) by appending a trailing blank if odd.
    PadDocumentToEven,
    /// Both enforce chapter recto starts AND pad the final document count to an even number.
    StartChapterOnRectoAndPadEven,
    /// Enforce chapter recto starts AND pad trailing blanks to a multiple of `N` (e.g. 4, 8, 16 for booklets).
    StartChapterOnRectoAndPadMultiple(usize),
}

/// Reason a synthetic blank page slot was inserted into a print stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlankInsertReason {
    /// Inserted so the following chapter starts on a recto (right-hand / odd) page.
    ChapterRectoAlignment,
    /// Inserted so the following section starts on a recto (right-hand / odd) page.
    SectionRectoAlignment,
    /// Inserted at the end of the job so duplex printing finishes on a clean back face.
    DuplexEvenPadding,
    /// Inserted at the end of the job to round up to a booklet/signature multiple.
    SignatureMultiplePadding,
}

/// Audit entry recording every synthetic blank page inserted during selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlankInsertionRecord {
    /// 0-based position in the final [`PageRangeSelection::slots`] vector.
    pub output_slot_index: usize,
    /// 1-based output page position where this blank falls.
    pub output_page_1based: usize,
    pub reason: BlankInsertReason,
    /// The 1-based global page immediately following this blank (if aligned before a chapter/section).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_global_page: Option<usize>,
    /// Section index associated with the triggered alignment rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_index: Option<usize>,
}

/// One resolved page slot in the print output stream: either a logical source page or a synthetic blank.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SelectedPageSlot {
    Logical {
        /// 1-based global page number in the source document.
        global_page: usize,
        /// 0-based index into a slice of source pages (`global_page - 1`).
        source_index: usize,
        /// 1-based section index.
        section_index: usize,
        /// 1-based positional index inside the section.
        section_local_index: usize,
        /// Displayed page number (honoring Hancom `NewNumber`).
        display_number: usize,
        /// Formatted page label (e.g. `"iv"`, `"3"`, `"가"`).
        formatted_label: String,
    },
    InsertedBlank {
        reason: BlankInsertReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before_global_page: Option<usize>,
    },
}

impl SelectedPageSlot {
    pub const fn is_blank(&self) -> bool {
        matches!(self, Self::InsertedBlank { .. })
    }

    pub const fn global_page(&self) -> Option<usize> {
        match self {
            Self::Logical { global_page, .. } => Some(*global_page),
            Self::InsertedBlank { .. } => None,
        }
    }

    pub const fn source_index(&self) -> Option<usize> {
        match self {
            Self::Logical { source_index, .. } => Some(*source_index),
            Self::InsertedBlank { .. } => None,
        }
    }
}

/// Complete configuration controlling page-range evaluation and normalization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionPolicy {
    #[serde(default)]
    pub duplicate_policy: DuplicatePolicy,
    #[serde(default)]
    pub out_of_bounds_policy: OutOfBoundsPolicy,
    /// Optional external parity override (AND-ed with any parity inside the expression string).
    #[serde(default)]
    pub external_parity: ParityFilter,
    /// When `true`, reverses the final sequence (XOR-ed with any `reverse` keyword in the expression).
    #[serde(default)]
    pub external_reverse: bool,
    /// Blank-sheet insertion policy for chapter/section recto starts and duplex/signature padding.
    #[serde(default)]
    pub recto_policy: RectoChapterPolicy,
    /// When `true`, skips pages already marked as `is_source_blank` in [`DocumentPageMap`].
    #[serde(default)]
    pub suppress_source_blank_pages: bool,
    /// When `true`, an evaluation selecting zero pages returns an error rather than an empty selection.
    #[serde(default)]
    pub error_on_empty_selection: bool,
    /// When `true`, descending numeric ranges like `"6-3"` emit `[6, 5, 4, 3]` instead of auto-swapping to `[3, 4, 5, 6]`.
    #[serde(default = "default_true")]
    pub preserve_descending_ranges: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for SelectionPolicy {
    fn default() -> Self {
        Self {
            duplicate_policy: DuplicatePolicy::DeduplicateKeepFirst,
            out_of_bounds_policy: OutOfBoundsPolicy::StrictError,
            external_parity: ParityFilter::All,
            external_reverse: false,
            recto_policy: RectoChapterPolicy::None,
            suppress_source_blank_pages: false,
            error_on_empty_selection: false,
            preserve_descending_ranges: true,
        }
    }
}

/// Evaluated page selection result containing ordered slots, blank audit trail, and summary metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageRangeSelection {
    pub expression: String,
    pub slots: Vec<SelectedPageSlot>,
    pub inserted_blanks: Vec<BlankInsertionRecord>,
    pub dropped_out_of_bounds_count: usize,
    pub deduplicated_count: usize,
    pub excluded_count: usize,
    pub suppressed_source_blanks: usize,
    pub effective_reverse: bool,
    pub canonical_summary: String,
}

impl PageRangeSelection {
    /// Return only the 1-based global page numbers of logical (non-blank) slots in output order.
    pub fn logical_global_pages(&self) -> Vec<usize> {
        self.slots
            .iter()
            .filter_map(SelectedPageSlot::global_page)
            .collect()
    }

    /// Return 0-based source indices (`Some(idx)`) and `None` for synthetic blank slots.
    pub fn slot_source_indices(&self) -> Vec<Option<usize>> {
        self.slots
            .iter()
            .map(SelectedPageSlot::source_index)
            .collect()
    }

    pub fn total_slots(&self) -> usize {
        self.slots.len()
    }

    pub fn logical_page_count(&self) -> usize {
        self.slots.iter().filter(|s| !s.is_blank()).count()
    }

    pub fn inserted_blank_count(&self) -> usize {
        self.inserted_blanks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// Evaluates parsed [`PageRangeExpr`] ASTs against a [`DocumentPageMap`] and [`SelectionPolicy`].
pub struct PageRangeSelector;

impl PageRangeSelector {
    /// Parse and evaluate `expression` in one step.
    pub fn select(
        expression: &str,
        doc_map: &DocumentPageMap,
        policy: &SelectionPolicy,
    ) -> Result<PageRangeSelection, PageRangeParseError> {
        let ast = PageRangeParser::parse(expression)?;
        Self::evaluate(&ast, doc_map, policy)
    }

    /// Evaluate a previously parsed [`PageRangeExpr`].
    pub fn evaluate(
        ast: &PageRangeExpr,
        doc_map: &DocumentPageMap,
        policy: &SelectionPolicy,
    ) -> Result<PageRangeSelection, PageRangeParseError> {
        if doc_map.total_pages == 0 {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::EmptyDocument,
                TokenSpan::new(0, ast.raw.len()),
                "cannot select pages from a 0-page document",
            ));
        }

        // Check if expression has only exclusions (e.g. `"!3, !5"`): implicitly start from `all`.
        let only_exclusions = !ast.items.is_empty() && ast.items.iter().all(|i| i.excluded);

        let mut running: Vec<usize> = if only_exclusions {
            (1..=doc_map.total_pages).collect()
        } else {
            Vec::new()
        };

        let mut dropped_oob = 0usize;
        let mut excluded_count = 0usize;

        for item in &ast.items {
            let expanded = Self::expand_item(item, doc_map, policy, &mut dropped_oob)?;
            if item.excluded {
                let exclude_set: BTreeSet<usize> = expanded.into_iter().collect();
                let before = running.len();
                running.retain(|p| !exclude_set.contains(p));
                excluded_count += before.saturating_sub(running.len());
            } else {
                if running.len().saturating_add(expanded.len()) > MAX_EXPANDED_PAGE_SLOTS {
                    return Err(PageRangeParseError::new(
                        PageRangeErrorKind::ExpansionLimitExceeded,
                        item.span,
                        format!("expanded page selection exceeds limit {MAX_EXPANDED_PAGE_SLOTS}"),
                    ));
                }
                running.extend(expanded);
            }
        }

        // Suppress source blank pages if requested.
        let mut suppressed_source_blanks = 0usize;
        if policy.suppress_source_blank_pages && !doc_map.source_blank_pages.is_empty() {
            let before = running.len();
            running.retain(|p| !doc_map.source_blank_pages.contains(p));
            suppressed_source_blanks = before.saturating_sub(running.len());
        }

        // Apply global parity filter (expression-level AND external policy).
        if ast.global_parity != ParityFilter::All {
            running.retain(|&p| ast.global_parity.matches_page(p));
        }
        if policy.external_parity != ParityFilter::All {
            running.retain(|&p| policy.external_parity.matches_page(p));
        }

        // Duplicate / overlap normalization.
        let before_dedup = running.len();
        match policy.duplicate_policy {
            DuplicatePolicy::PreserveOrderAndDuplicates => {}
            DuplicatePolicy::DeduplicateKeepFirst => {
                let mut seen = BTreeSet::new();
                running.retain(|&p| seen.insert(p));
            }
            DuplicatePolicy::SortAscendingUnique => {
                running.sort_unstable();
                running.dedup();
            }
            DuplicatePolicy::SortDescendingUnique => {
                running.sort_unstable();
                running.dedup();
                running.reverse();
            }
        }
        let deduplicated_count = before_dedup.saturating_sub(running.len());

        // Apply reversal (expression `reverse` XOR external policy reverse).
        let effective_reverse = ast.reverse ^ policy.external_reverse;
        if effective_reverse {
            running.reverse();
        }

        if running.is_empty() && policy.error_on_empty_selection {
            return Err(PageRangeParseError::new(
                PageRangeErrorKind::NoPagesSelected,
                TokenSpan::new(0, ast.raw.len()),
                "page-range expression selected zero pages",
            ));
        }

        // Build canonical summary of logical pages before blank insertion.
        let canonical_summary = format_canonical_page_range(&running);

        // Convert logical pages into SelectedPageSlots & apply recto/padding blank insertion.
        let (slots, inserted_blanks) =
            Self::apply_recto_and_padding(&running, doc_map, policy.recto_policy);

        Ok(PageRangeSelection {
            expression: ast.raw.clone(),
            slots,
            inserted_blanks,
            dropped_out_of_bounds_count: dropped_oob,
            deduplicated_count,
            excluded_count,
            suppressed_source_blanks,
            effective_reverse,
            canonical_summary,
        })
    }

    fn expand_item(
        item: &RangeItem,
        doc_map: &DocumentPageMap,
        policy: &SelectionPolicy,
        dropped_oob: &mut usize,
    ) -> Result<Vec<usize>, PageRangeParseError> {
        let total = doc_map.total_pages;
        let step = item.step.max(1);

        let raw_pages: Vec<usize> = if item.is_all {
            (1..=total).step_by(step).collect()
        } else if !item.is_range {
            // Single endpoint (could be a whole section like `s2`, or a single page like `5` or `s1p2`).
            let ep = item.start.ok_or_else(|| {
                PageRangeParseError::new(
                    PageRangeErrorKind::UnexpectedToken,
                    item.span,
                    "range item missing start endpoint",
                )
            })?;
            match ep {
                PageEndpoint::SectionRef(sref) if sref.page.is_none() => {
                    match doc_map.resolve_section_ref(sref, item.span) {
                        Ok((lo, hi)) => (lo..=hi).step_by(step).collect(),
                        Err(e) => match policy.out_of_bounds_policy {
                            OutOfBoundsPolicy::StrictError => return Err(e),
                            OutOfBoundsPolicy::ClampToDocument
                            | OutOfBoundsPolicy::DropOutOfRange => {
                                *dropped_oob += 1;
                                Vec::new()
                            }
                        },
                    }
                }
                _ => {
                    match Self::resolve_single_endpoint(
                        ep,
                        true,
                        doc_map,
                        policy,
                        item.span,
                        dropped_oob,
                    )? {
                        Some(p) => vec![p],
                        None => Vec::new(),
                    }
                }
            }
        } else {
            // Range with dash: `start - end` where either side may be open (`None`).
            let start_page = match item.start {
                None => Some(1),
                Some(ep) => Self::resolve_single_endpoint(
                    ep,
                    true,
                    doc_map,
                    policy,
                    item.span,
                    dropped_oob,
                )?,
            };
            let end_page = match item.end {
                None => {
                    // Special Hancom convenience: `"s2p3-"` without explicit end goes to end of document.
                    Some(total)
                }
                Some(ep) => Self::resolve_single_endpoint(
                    ep,
                    false,
                    doc_map,
                    policy,
                    item.span,
                    dropped_oob,
                )?,
            };

            match (start_page, end_page) {
                (Some(s), Some(e)) => {
                    if s <= e {
                        let count = (e - s) / step + 1;
                        if count > MAX_EXPANDED_PAGE_SLOTS {
                            return Err(PageRangeParseError::new(
                                PageRangeErrorKind::ExpansionLimitExceeded,
                                item.span,
                                "range expansion exceeds maximum page slot limit",
                            ));
                        }
                        (s..=e).step_by(step).collect()
                    } else {
                        // Descending range (`8-4` or `s2p4-s1p2`)
                        let both_section_refs = matches!(
                            (item.start, item.end),
                            (
                                Some(PageEndpoint::SectionRef(_)),
                                Some(PageEndpoint::SectionRef(_))
                            )
                        );
                        if both_section_refs && !policy.preserve_descending_ranges {
                            return Err(PageRangeParseError::new(
                                PageRangeErrorKind::InvertedCrossSectionRange,
                                item.span,
                                format!("inverted cross-section range resolves to {s}..={e}"),
                            ));
                        }
                        if policy.preserve_descending_ranges {
                            let count = (s - e) / step + 1;
                            if count > MAX_EXPANDED_PAGE_SLOTS {
                                return Err(PageRangeParseError::new(
                                    PageRangeErrorKind::ExpansionLimitExceeded,
                                    item.span,
                                    "descending range expansion exceeds limit",
                                ));
                            }
                            let mut out = Vec::with_capacity(count);
                            let mut cur = s;
                            loop {
                                out.push(cur);
                                if cur < e + step {
                                    break;
                                }
                                cur -= step;
                            }
                            out
                        } else {
                            (e..=s).step_by(step).collect()
                        }
                    }
                }
                _ => Vec::new(),
            }
        };

        // Apply clause-local parity filter if present.
        if let Some(local_p) = item.local_parity {
            Ok(raw_pages
                .into_iter()
                .filter(|&p| local_p.matches_page(p))
                .collect())
        } else {
            Ok(raw_pages)
        }
    }

    fn resolve_single_endpoint(
        ep: PageEndpoint,
        is_start: bool,
        doc_map: &DocumentPageMap,
        policy: &SelectionPolicy,
        span: TokenSpan,
        dropped_oob: &mut usize,
    ) -> Result<Option<usize>, PageRangeParseError> {
        let total = doc_map.total_pages;
        match ep {
            PageEndpoint::First => Ok(Some(1)),
            PageEndpoint::Last => Ok(Some(total)),
            PageEndpoint::LastMinus { offset } => {
                if offset >= total {
                    match policy.out_of_bounds_policy {
                        OutOfBoundsPolicy::StrictError => Err(PageRangeParseError::new(
                            PageRangeErrorKind::InvalidRelativeOffset,
                            span,
                            format!(
                                "relative endpoint last-{offset} underflows {total}-page document"
                            ),
                        )),
                        OutOfBoundsPolicy::ClampToDocument => Ok(Some(1)),
                        OutOfBoundsPolicy::DropOutOfRange => {
                            *dropped_oob += 1;
                            Ok(None)
                        }
                    }
                } else {
                    Ok(Some(total - offset))
                }
            }
            PageEndpoint::Current => {
                let cur = doc_map.current_page.ok_or_else(|| {
                    PageRangeParseError::new(
                        PageRangeErrorKind::MissingCurrentPageContext,
                        span,
                        "expression uses 'current', but no active cursor page was provided",
                    )
                })?;
                if cur == 0 || cur > total {
                    match policy.out_of_bounds_policy {
                        OutOfBoundsPolicy::StrictError => Err(PageRangeParseError::new(
                            PageRangeErrorKind::PageOutOfBounds,
                            span,
                            format!("current page {cur} is outside 1..={total}"),
                        )),
                        OutOfBoundsPolicy::ClampToDocument => Ok(Some(cur.clamp(1, total))),
                        OutOfBoundsPolicy::DropOutOfRange => {
                            *dropped_oob += 1;
                            Ok(None)
                        }
                    }
                } else {
                    Ok(Some(cur))
                }
            }
            PageEndpoint::GlobalPage { page } => {
                if page == 0 {
                    return Err(PageRangeParseError::new(
                        PageRangeErrorKind::ZeroPageNumber,
                        span,
                        "page 0 is invalid (1-based indexing)",
                    ));
                }
                if page > total {
                    match policy.out_of_bounds_policy {
                        OutOfBoundsPolicy::StrictError => Err(PageRangeParseError::new(
                            PageRangeErrorKind::PageOutOfBounds,
                            span,
                            format!("page {page} exceeds document page count {total}"),
                        )),
                        OutOfBoundsPolicy::ClampToDocument => Ok(Some(total)),
                        OutOfBoundsPolicy::DropOutOfRange => {
                            *dropped_oob += 1;
                            Ok(None)
                        }
                    }
                } else {
                    Ok(Some(page))
                }
            }
            PageEndpoint::SectionRef(sref) => match doc_map.resolve_section_ref(sref, span) {
                Ok((lo, hi)) => Ok(Some(if is_start { lo } else { hi })),
                Err(e) => match policy.out_of_bounds_policy {
                    OutOfBoundsPolicy::StrictError => Err(e),
                    OutOfBoundsPolicy::ClampToDocument => {
                        // Try clamping within existing section if section exists.
                        if let Some(sec) = doc_map.section(sref.section)
                            && sec.page_count > 0
                        {
                            return Ok(Some(sec.last_global_page()));
                        }
                        Ok(Some(if is_start { 1 } else { total }))
                    }
                    OutOfBoundsPolicy::DropOutOfRange => {
                        *dropped_oob += 1;
                        Ok(None)
                    }
                },
            },
        }
    }

    fn apply_recto_and_padding(
        pages: &[usize],
        doc_map: &DocumentPageMap,
        policy: RectoChapterPolicy,
    ) -> (Vec<SelectedPageSlot>, Vec<BlankInsertionRecord>) {
        let mut slots = Vec::with_capacity(pages.len() + 8);
        let mut blanks = Vec::new();
        let mut prev_section: Option<usize> = None;

        let enforce_chapter_recto = matches!(
            policy,
            RectoChapterPolicy::StartChapterOnRecto
                | RectoChapterPolicy::StartChapterOnRectoAndPadEven
                | RectoChapterPolicy::StartChapterOnRectoAndPadMultiple(_)
        );
        let enforce_section_recto = matches!(policy, RectoChapterPolicy::StartSectionOnRecto);

        for &global_page in pages {
            let info = doc_map
                .lookup_global(global_page)
                .unwrap_or(PageLookupInfo {
                    global_page,
                    section_index: 1,
                    section_local_index: global_page,
                    display_number: global_page,
                    formatted_label: global_page.to_string(),
                    is_chapter_start: false,
                    is_source_blank: false,
                });

            // 1-based position the incoming page would occupy if appended now.
            let next_output_pos_1based = slots.len() + 1;
            let would_be_verso = next_output_pos_1based.is_multiple_of(2);

            let section_changed = prev_section.is_some_and(|ps| ps != info.section_index);

            let insert_reason = if would_be_verso && enforce_chapter_recto && info.is_chapter_start
            {
                Some(BlankInsertReason::ChapterRectoAlignment)
            } else if would_be_verso && enforce_section_recto && section_changed {
                Some(BlankInsertReason::SectionRectoAlignment)
            } else {
                None
            };

            if let Some(reason) = insert_reason {
                let slot_idx = slots.len();
                slots.push(SelectedPageSlot::InsertedBlank {
                    reason,
                    before_global_page: Some(global_page),
                });
                blanks.push(BlankInsertionRecord {
                    output_slot_index: slot_idx,
                    output_page_1based: slot_idx + 1,
                    reason,
                    before_global_page: Some(global_page),
                    section_index: Some(info.section_index),
                });
            }

            slots.push(SelectedPageSlot::Logical {
                global_page: info.global_page,
                source_index: info.global_page.saturating_sub(1),
                section_index: info.section_index,
                section_local_index: info.section_local_index,
                display_number: info.display_number,
                formatted_label: info.formatted_label,
            });
            prev_section = Some(info.section_index);
        }

        // Apply trailing padding if configured.
        let pad_multiple = match policy {
            RectoChapterPolicy::PadDocumentToEven
            | RectoChapterPolicy::StartChapterOnRectoAndPadEven => {
                Some((2, BlankInsertReason::DuplexEvenPadding))
            }
            RectoChapterPolicy::StartChapterOnRectoAndPadMultiple(m) if m > 1 => {
                Some((m, BlankInsertReason::SignatureMultiplePadding))
            }
            _ => None,
        };

        if let Some((multiple, reason)) = pad_multiple
            && !slots.is_empty()
            && !slots.len().is_multiple_of(multiple)
        {
            let rem = slots.len().rem_euclid(multiple);
            let needed = multiple - rem;
            for _ in 0..needed {
                let slot_idx = slots.len();
                slots.push(SelectedPageSlot::InsertedBlank {
                    reason,
                    before_global_page: None,
                });
                blanks.push(BlankInsertionRecord {
                    output_slot_index: slot_idx,
                    output_page_1based: slot_idx + 1,
                    reason,
                    before_global_page: None,
                    section_index: prev_section,
                });
            }
        }

        (slots, blanks)
    }
}

/// Convenience function evaluating a Hancom/Office page-range string directly.
pub fn select_pages(
    expression: &str,
    doc_map: &DocumentPageMap,
    policy: &SelectionPolicy,
) -> Result<PageRangeSelection, PageRangeParseError> {
    PageRangeSelector::select(expression, doc_map, policy)
}

/// Compress an arbitrary sequence of 1-based page numbers into a minimal canonical range expression.
///
/// Preserves order and supports both ascending runs (`1, 2, 3, 4` -> `"1-4"`) and descending runs
/// (`8, 7, 6` -> `"8-6"`), while keeping 2-element runs compact (`1, 2` -> `"1-2"` or `"1, 2"`).
pub fn format_canonical_page_range(pages: &[usize]) -> String {
    if pages.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;

    while i < pages.len() {
        let start = pages[i];
        let mut end = start;

        // Try ascending contiguous run (+1).
        if i + 1 < pages.len() && pages[i + 1] == start + 1 {
            let mut j = i + 1;
            while j < pages.len() && pages[j] == end + 1 {
                end = pages[j];
                j += 1;
            }
            if j - i >= 2 {
                parts.push(format!("{start}-{end}"));
                i = j;
                continue;
            }
        }

        // Try descending contiguous run (-1) of length >= 3.
        if i + 2 < pages.len()
            && start >= 2
            && pages[i + 1] == start - 1
            && pages[i + 2] == start - 2
        {
            let mut j = i + 1;
            while j < pages.len() && end > 0 && pages[j] == end - 1 {
                end = pages[j];
                j += 1;
            }
            parts.push(format!("{start}-{end}"));
            i = j;
            continue;
        }

        parts.push(start.to_string());
        i += 1;
    }

    parts.join(", ")
}

/// Format a list of global 1-based pages using section-qualified notation (`s1p2-s1p4, s2p1`).
pub fn format_section_qualified_range(pages: &[usize], doc_map: &DocumentPageMap) -> String {
    if pages.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < pages.len() {
        let start_g = pages[i];
        let mut end_g = start_g;
        let mut j = i + 1;
        while j < pages.len() && pages[j] == end_g + 1 {
            end_g = pages[j];
            j += 1;
        }

        let fmt_one = |g: usize| -> String {
            if let Some(info) = doc_map.lookup_global(g) {
                format!("s{}p{}", info.section_index, info.display_number)
            } else {
                g.to_string()
            }
        };

        if end_g > start_g {
            parts.push(format!("{}-{}", fmt_one(start_g), fmt_one(end_g)));
        } else {
            parts.push(fmt_one(start_g));
        }
        i = j;
    }
    parts.join(", ")
}

/// Check whether two page-range expressions select the exact same page sequence on `doc_map`.
pub fn ranges_equivalent(
    expr_a: &str,
    expr_b: &str,
    doc_map: &DocumentPageMap,
    policy: &SelectionPolicy,
) -> Result<bool, PageRangeParseError> {
    let a = PageRangeSelector::select(expr_a, doc_map, policy)?;
    let b = PageRangeSelector::select(expr_b, doc_map, policy)?;
    Ok(a.slots == b.slots)
}

/// Physical output tray stacking orientation of a printer hardware mechanism.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrayOutputOrder {
    /// Standard laser/office printer: sheets exit printed-side DOWN onto the output bin,
    /// so printing sheet 1, 2, ..., N naturally leaves sheet 1 at the top when picked up.
    #[default]
    FaceDownStandard,
    /// Rear-exit / straight-path / photo inkjet tray: sheets exit printed-side UP,
    /// so printing in reverse order N, N-1, ..., 1 leaves sheet 1 on top of the stack!
    FaceUpReverse,
    /// Face-down output tray paired with explicit reverse-delivery request (N..=1).
    FaceDownReverse,
    /// Face-up output tray kept in forward order (1..=N; page N lands on top).
    FaceUpForward,
}

impl TrayOutputOrder {
    /// Returns `true` when physical sheets must be sent to the fuser/printhead in reverse order.
    pub const fn reverses_sheet_feed(self) -> bool {
        matches!(self, Self::FaceUpReverse | Self::FaceDownReverse)
    }

    /// Returns `true` when sheets land face-up in the output tray.
    pub const fn exits_face_up(self) -> bool {
        matches!(self, Self::FaceUpReverse | Self::FaceUpForward)
    }
}

/// Pass identifier for two-pass manual duplex printing on simplex-only printers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ManualDuplexPass {
    /// Single-pass job (either simplex or automatic hardware duplex).
    #[default]
    SinglePassAuto,
    /// First manual pass: prints all front faces (odd sides).
    FrontPass,
    /// Second manual pass: prints all back faces (even sides) after user reinserts the stack.
    BackPass,
}

/// Physical paper-stack handling instruction between Pass 1 (fronts) and Pass 2 (backs) of manual duplex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplexRefeedInstruction {
    /// No manual re-feed required (simplex or automatic duplexer).
    NoneRequired,
    /// Move stack from face-down output bin straight back into input tray without reordering,
    /// rotating 180° around the long (vertical) binding edge.
    FlipLongEdgeKeepOrder,
    /// Reverse stack order (already handled by software feed order) and flip around long edge.
    FlipLongEdgeReversedByDriver,
    /// Move stack back into input tray and flip top-to-bottom around the short (horizontal) edge.
    FlipShortEdgeKeepOrder,
    /// Reverse stack order in software and flip top-to-bottom around the short edge.
    FlipShortEdgeReversedByDriver,
}

/// Logical representation of one physical sheet (front + optional back) prior to tray permutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicalSheetSpec {
    /// 0-based canonical reading-order sheet index (`0` is the first physical sheet of a copy).
    pub sheet_index: usize,
    /// 0-based copy index (`0..copies`).
    pub copy_index: usize,
    /// 1-based logical page indices (or `None` for blank) placed on the front face.
    pub front_pages: Vec<Option<usize>>,
    /// 1-based logical page indices (or `None` for blank) placed on the back face (empty if simplex).
    pub back_pages: Vec<Option<usize>>,
    /// True if this sheet is a slip/separator sheet between copies.
    pub is_separator: bool,
}

impl PhysicalSheetSpec {
    pub fn is_duplex(&self) -> bool {
        !self.back_pages.is_empty()
    }

    pub fn has_front_content(&self) -> bool {
        self.front_pages.iter().any(Option::is_some)
    }

    pub fn has_back_content(&self) -> bool {
        self.back_pages.iter().any(Option::is_some)
    }
}

/// One ordered emission step sent to the physical printer engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayFeedStep {
    /// 0-based feed order step (`0` is the very first sheet pulled from the input cassette).
    pub feed_sequence_index: usize,
    /// Original index into the canonical `sheets` array.
    pub canonical_sheet_index: usize,
    /// Copy index (`0..copies`).
    pub copy_index: usize,
    /// Which pass this step belongs to.
    pub pass: ManualDuplexPass,
    /// Whether front side is imaged in this step.
    pub print_front: bool,
    /// Whether back side is imaged in this step.
    pub print_back: bool,
    /// Whether the back side requires a 180-degree software rotation for short-edge tumble.
    pub rotate_back_180: bool,
    /// Whether a blank padding sheet must be skipped or fed through during manual duplex.
    pub requires_blank_back_feed: bool,
}

/// Complete tray-delivery schedule including manual duplex split and verification proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayPermutationPlan {
    pub tray_order: TrayOutputOrder,
    pub total_physical_sheets: usize,
    pub is_manual_duplex: bool,
    pub refeed_instruction: DuplexRefeedInstruction,
    /// Ordered sequence of sheet indices (`canonical_sheet_index`) for single-pass or Pass 1.
    pub feed_order: Vec<usize>,
    /// Detailed feed steps for Pass 1 (or the full auto-duplex/simplex pass).
    pub pass1_steps: Vec<TrayFeedStep>,
    /// Detailed feed steps for Pass 2 (non-empty only for manual duplex).
    pub pass2_steps: Vec<TrayFeedStep>,
    /// Human-readable step-by-step operator note.
    pub operator_guidance: String,
}

/// Output of physically simulating the output tray stack to verify final reading order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackVerificationResult {
    /// Simulated sheet indices read from top of the finished output stack to bottom.
    pub top_to_bottom_sheets: Vec<usize>,
    /// Expected canonical order `[0, 1, ..., N-1]`.
    pub expected_order: Vec<usize>,
    /// `true` when the top-to-bottom reading order matches `expected_order` exactly.
    pub matches_reading_order: bool,
    /// True if every duplex sheet's front & back matched cleanly in simulation.
    pub duplex_alignment_ok: bool,
    /// Diagnostic explanation of the simulated stack state.
    pub summary: String,
}

/// Deterministic sheet-order permuter and physical output-stack verifier.
pub struct TrayOrderPlanner;

impl TrayOrderPlanner {
    /// Compute the deterministic sheet feed permutation for `sheet_count` canonical sheets
    /// (`0..sheet_count`) on a printer with `tray_order`.
    pub fn permute_indices(sheet_count: usize, tray_order: TrayOutputOrder) -> Vec<usize> {
        if sheet_count == 0 {
            return Vec::new();
        }
        if tray_order.reverses_sheet_feed() {
            (0..sheet_count).rev().collect()
        } else {
            (0..sheet_count).collect()
        }
    }

    /// Build a complete [`TrayPermutationPlan`] for simplex or automatic duplex printing.
    pub fn plan_single_pass(
        sheets: &[PhysicalSheetSpec],
        tray_order: TrayOutputOrder,
        short_edge_tumble: bool,
    ) -> TrayPermutationPlan {
        let feed_order = Self::permute_indices(sheets.len(), tray_order);
        let mut pass1_steps = Vec::with_capacity(feed_order.len());

        for (seq_idx, &sheet_idx) in feed_order.iter().enumerate() {
            let spec = &sheets[sheet_idx];
            let has_back = spec.is_duplex();
            pass1_steps.push(TrayFeedStep {
                feed_sequence_index: seq_idx,
                canonical_sheet_index: sheet_idx,
                copy_index: spec.copy_index,
                pass: ManualDuplexPass::SinglePassAuto,
                print_front: true,
                print_back: has_back,
                rotate_back_180: has_back && short_edge_tumble,
                requires_blank_back_feed: false,
            });
        }

        let guidance = match tray_order {
            TrayOutputOrder::FaceDownStandard => format!(
                "Send {} sheet(s) in ascending order 1..={}; face-down exit delivers sheet 1 on top.",
                sheets.len(),
                sheets.len()
            ),
            TrayOutputOrder::FaceUpReverse => format!(
                "Send {} sheet(s) in reverse order {}..=1; face-up exit stacks sheet 1 on top.",
                sheets.len(),
                sheets.len()
            ),
            TrayOutputOrder::FaceDownReverse => format!(
                "Send {} sheet(s) in reverse order {}..=1 to face-down tray (sheet {} on top).",
                sheets.len(),
                sheets.len(),
                sheets.len()
            ),
            TrayOutputOrder::FaceUpForward => format!(
                "Send {} sheet(s) in ascending order 1..={} to face-up tray (sheet {} on top).",
                sheets.len(),
                sheets.len(),
                sheets.len()
            ),
        };

        TrayPermutationPlan {
            tray_order,
            total_physical_sheets: sheets.len(),
            is_manual_duplex: false,
            refeed_instruction: DuplexRefeedInstruction::NoneRequired,
            feed_order,
            pass1_steps,
            pass2_steps: Vec::new(),
            operator_guidance: guidance,
        }
    }

    /// Build a complete two-pass manual duplex [`TrayPermutationPlan`] so a simplex printer
    /// produces perfectly paired front/back double-sided sheets in exact reading order.
    ///
    /// Mechanics:
    /// - On a **Face-Down** printer:
    ///   - Pass 1 prints fronts in ascending order `0, 1, ..., N-1`. Stack rests face-down
    ///     with sheet `0` at the BOTTOM of the pile and sheet `N-1` at the TOP.
    ///   - When flipped as a block into the input cassette (where top sheet feeds first),
    ///     sheet `0` is now at the top OR sheet `N-1` is at the top depending on the paper path.
    ///     Standard straight-transfer face-down printers feed sheet `0` first when picked up
    ///     and flipped around the binding edge, so Pass 2 prints backs in `0, 1, ..., N-1`
    ///     OR reverse `N-1..=0` for face-up trays.
    /// - On a **Face-Up** printer:
    ///   - Pass 1 prints fronts in reverse order `N-1, ..., 1, 0` (leaving sheet `0` on top).
    ///   - User flips stack into input tray: sheet `0` feeds first in Pass 2 if flipped face-down,
    ///     or `N-1` feeds first if kept straight; we emit deterministic paired order and matching
    ///     [`DuplexRefeedInstruction`] verified by [`Self::verify_stack`].
    pub fn plan_manual_duplex(
        sheets: &[PhysicalSheetSpec],
        tray_order: TrayOutputOrder,
        short_edge_tumble: bool,
    ) -> TrayPermutationPlan {
        let n = sheets.len();
        if n == 0 {
            return TrayPermutationPlan {
                tray_order,
                total_physical_sheets: 0,
                is_manual_duplex: true,
                refeed_instruction: DuplexRefeedInstruction::NoneRequired,
                feed_order: Vec::new(),
                pass1_steps: Vec::new(),
                pass2_steps: Vec::new(),
                operator_guidance: "Empty job; no sheets to feed.".to_string(),
            };
        }

        // Pass 1 order (fronts):
        // - FaceDownStandard: 0..n (sheet 0 lands first at bottom of face-down pile, so when
        //   user flips pile over keeping top-edge aligned, sheet 0 is on TOP of input tray,
        //   or if top-feed pulls last-printed sheet first, Pass 2 prints in reverse n-1..=0).
        // Let's model the standard desktop laser (FaceDownStandard):
        //   Pass 1 prints 0, 1, ..., n-1 face-down -> output bin has 0 on bottom, n-1 on top.
        //   User picks up stack, turns it printed-side-up (flipping top-to-bottom around long edge):
        //   Now sheet 0 is on TOP of the input stack! So Pass 2 feeds 0, 1, ..., n-1!
        // Standard desktop inkjet (FaceUpReverse):
        //   Pass 1 prints n-1, ..., 1, 0 face-up -> output bin has n-1 on bottom, 0 on top.
        //   User picks up stack without reversing and loads face-down into input tray:
        //   Sheet n-1 is on top when flipped over, so Pass 2 feeds n-1, ..., 1, 0!
        let (pass1_order, pass2_order, refeed_instruction) = match tray_order {
            TrayOutputOrder::FaceDownStandard => {
                let p1: Vec<usize> = (0..n).collect();
                let p2: Vec<usize> = (0..n).collect();
                let instr = if short_edge_tumble {
                    DuplexRefeedInstruction::FlipShortEdgeKeepOrder
                } else {
                    DuplexRefeedInstruction::FlipLongEdgeKeepOrder
                };
                (p1, p2, instr)
            }
            TrayOutputOrder::FaceUpReverse => {
                let p1: Vec<usize> = (0..n).rev().collect();
                let p2: Vec<usize> = (0..n).rev().collect();
                let instr = if short_edge_tumble {
                    DuplexRefeedInstruction::FlipShortEdgeReversedByDriver
                } else {
                    DuplexRefeedInstruction::FlipLongEdgeReversedByDriver
                };
                (p1, p2, instr)
            }
            TrayOutputOrder::FaceDownReverse => {
                let p1: Vec<usize> = (0..n).rev().collect();
                let p2: Vec<usize> = (0..n).rev().collect();
                let instr = if short_edge_tumble {
                    DuplexRefeedInstruction::FlipShortEdgeReversedByDriver
                } else {
                    DuplexRefeedInstruction::FlipLongEdgeReversedByDriver
                };
                (p1, p2, instr)
            }
            TrayOutputOrder::FaceUpForward => {
                let p1: Vec<usize> = (0..n).collect();
                let p2: Vec<usize> = (0..n).collect();
                let instr = if short_edge_tumble {
                    DuplexRefeedInstruction::FlipShortEdgeKeepOrder
                } else {
                    DuplexRefeedInstruction::FlipLongEdgeKeepOrder
                };
                (p1, p2, instr)
            }
        };

        let mut pass1_steps = Vec::with_capacity(n);
        for (seq_idx, &sheet_idx) in pass1_order.iter().enumerate() {
            let spec = &sheets[sheet_idx];
            pass1_steps.push(TrayFeedStep {
                feed_sequence_index: seq_idx,
                canonical_sheet_index: sheet_idx,
                copy_index: spec.copy_index,
                pass: ManualDuplexPass::FrontPass,
                print_front: true,
                print_back: false,
                rotate_back_180: false,
                requires_blank_back_feed: false,
            });
        }

        let mut pass2_steps = Vec::with_capacity(n);
        for (seq_idx, &sheet_idx) in pass2_order.iter().enumerate() {
            let spec = &sheets[sheet_idx];
            let has_back = spec.has_back_content();
            pass2_steps.push(TrayFeedStep {
                feed_sequence_index: seq_idx,
                canonical_sheet_index: sheet_idx,
                copy_index: spec.copy_index,
                pass: ManualDuplexPass::BackPass,
                print_front: false,
                print_back: true,
                rotate_back_180: short_edge_tumble,
                requires_blank_back_feed: !has_back,
            });
        }

        let guidance = format!(
            "Manual duplex ({n} sheet(s), {:?}): Pass 1 prints fronts, then {:?}, then Pass 2 prints backs{}.",
            tray_order,
            refeed_instruction,
            if short_edge_tumble {
                " (rotated 180° for short-edge binding)"
            } else {
                ""
            }
        );

        TrayPermutationPlan {
            tray_order,
            total_physical_sheets: n,
            is_manual_duplex: true,
            refeed_instruction,
            feed_order: pass1_order,
            pass1_steps,
            pass2_steps,
            operator_guidance: guidance,
        }
    }

    /// Physically simulate the printer's output tray stack to verify that the finished sheets
    /// end up in exact top-to-bottom reading order `[0, 1, ..., N-1]`.
    ///
    /// Stack physics:
    /// - Each emitted sheet is pushed onto the output bin (`bin.push(sheet)`), so the last-emitted
    ///   sheet sits physically highest in the bin (`bin.last()`).
    /// - For a **Face-Up** exit tray, the user reads directly from the top of the bin downward
    ///   (`bin.iter().rev()`).
    /// - For a **Face-Down** exit tray, the user flips the entire pile face-up as a single block,
    ///   which reverses the pile so the first-emitted sheet (`bin[0]`) is now on top!
    pub fn verify_stack(plan: &TrayPermutationPlan) -> StackVerificationResult {
        let n = plan.total_physical_sheets;
        let expected_order: Vec<usize> = (0..n).collect();

        if n == 0 {
            return StackVerificationResult {
                top_to_bottom_sheets: Vec::new(),
                expected_order,
                matches_reading_order: true,
                duplex_alignment_ok: true,
                summary: "Empty stack trivially valid.".to_string(),
            };
        }

        // Simulate Pass 1 output bin (bottom = index 0, top = last).
        let mut output_bin: Vec<usize> = Vec::with_capacity(n);
        for step in &plan.pass1_steps {
            output_bin.push(step.canonical_sheet_index);
        }

        let mut duplex_alignment_ok = true;

        if plan.is_manual_duplex {
            // Simulate re-inserting the stack into input cassette & printing Pass 2.
            // Output bin currently has `output_bin[0]` on bottom and `output_bin[n-1]` on top.
            // When user flips the stack into the input tray (where top feeds first):
            // The old bottom (`output_bin[0]`) becomes the TOP of the input stack!
            let input_feed_queue: Vec<usize> = output_bin.clone();
            let mut pass2_bin: Vec<usize> = Vec::with_capacity(n);
            for (idx, step) in plan.pass2_steps.iter().enumerate() {
                if let Some(&physical_sheet) = input_feed_queue.get(idx) {
                    if physical_sheet != step.canonical_sheet_index {
                        duplex_alignment_ok = false;
                    }
                    pass2_bin.push(physical_sheet);
                } else {
                    duplex_alignment_ok = false;
                }
            }
            output_bin = pass2_bin;
        }

        // Convert physical bin into top-to-bottom reading order after user picks up the stack.
        let top_to_bottom_sheets: Vec<usize> = if plan.tray_order.exits_face_up() {
            output_bin.into_iter().rev().collect()
        } else {
            // Face-down pile flipped upright puts bin[0] on top.
            output_bin
        };

        let matches_reading_order = top_to_bottom_sheets == expected_order;
        let summary = if matches_reading_order && duplex_alignment_ok {
            format!(
                "Verified: {} sheet(s) on {:?} stack in exact reading order 1..={n}.",
                n, plan.tray_order
            )
        } else {
            format!(
                "Order mismatch on {:?}: top-to-bottom={:?}, expected={:?}, duplex_ok={duplex_alignment_ok}.",
                plan.tray_order, top_to_bottom_sheets, expected_order
            )
        };

        StackVerificationResult {
            top_to_bottom_sheets,
            expected_order,
            matches_reading_order,
            duplex_alignment_ok,
            summary,
        }
    }
}

/// Convenience wrapper permuting `0..sheet_count` for a given [`TrayOutputOrder`].
pub fn permute_sheets_for_tray(sheet_count: usize, tray_order: TrayOutputOrder) -> Vec<usize> {
    TrayOrderPlanner::permute_indices(sheet_count, tray_order)
}

/// Convenience wrapper simulating and verifying a [`TrayPermutationPlan`].
pub fn verify_tray_stack_reading_order(plan: &TrayPermutationPlan) -> StackVerificationResult {
    TrayOrderPlanner::verify_stack(plan)
}

/// Common quick-selection presets offered in Hancom/Office print dialogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "preset", rename_all = "camelCase")]
pub enum QuickRangePreset {
    AllPages,
    CurrentPage,
    OddPagesOnly,
    EvenPagesOnly,
    ReverseAll,
    FirstAndLast,
    FirstNPages { count: usize },
    LastNPages { count: usize },
    SectionOnly { section_1based: usize },
    ChapterStartsOnly,
    NonBlankOnly,
}

/// Convert a [`QuickRangePreset`] into an executable page-range expression string for `doc_map`.
pub fn build_preset_expression(preset: QuickRangePreset, doc_map: &DocumentPageMap) -> String {
    match preset {
        QuickRangePreset::AllPages => "all".to_string(),
        QuickRangePreset::CurrentPage => "current".to_string(),
        QuickRangePreset::OddPagesOnly => "odd".to_string(),
        QuickRangePreset::EvenPagesOnly => "even".to_string(),
        QuickRangePreset::ReverseAll => "reverse".to_string(),
        QuickRangePreset::FirstAndLast => {
            if doc_map.total_pages <= 1 {
                "1".to_string()
            } else {
                "first, last".to_string()
            }
        }
        QuickRangePreset::FirstNPages { count } => {
            let n = count.clamp(1, doc_map.total_pages.max(1));
            format!("1-{n}")
        }
        QuickRangePreset::LastNPages { count } => {
            if doc_map.total_pages == 0 {
                "1".to_string()
            } else {
                let n = count.clamp(1, doc_map.total_pages);
                let start = doc_map.total_pages + 1 - n;
                format!("{start}-{}", doc_map.total_pages)
            }
        }
        QuickRangePreset::SectionOnly { section_1based } => {
            format!("s{}", section_1based.max(1))
        }
        QuickRangePreset::ChapterStartsOnly => {
            let mut starts: Vec<usize> = Vec::new();
            for p in 1..=doc_map.total_pages {
                if doc_map
                    .lookup_global(p)
                    .is_some_and(|info| info.is_chapter_start)
                {
                    starts.push(p);
                }
            }
            if starts.is_empty() && doc_map.total_pages > 0 {
                starts.push(1);
            }
            format_canonical_page_range(&starts)
        }
        QuickRangePreset::NonBlankOnly => {
            let pages: Vec<usize> = (1..=doc_map.total_pages)
                .filter(|p| !doc_map.source_blank_pages.contains(p))
                .collect();
            format_canonical_page_range(&pages)
        }
    }
}

/// Summary statistics computed over an evaluated [`PageRangeSelection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionStatistics {
    pub total_output_slots: usize,
    pub logical_pages: usize,
    pub unique_logical_pages: usize,
    pub inserted_blanks: usize,
    pub sections_touched: usize,
    pub per_section_counts: BTreeMap<usize, usize>,
    pub odd_slot_count: usize,
    pub even_slot_count: usize,
    pub is_strictly_ascending: bool,
    pub is_strictly_descending: bool,
    pub spans_multiple_sections: bool,
}

/// Compute detailed analytics for a [`PageRangeSelection`].
pub fn compute_selection_statistics(selection: &PageRangeSelection) -> SelectionStatistics {
    let mut unique = BTreeSet::new();
    let mut per_section_counts: BTreeMap<usize, usize> = BTreeMap::new();
    let mut logical_seq: Vec<usize> = Vec::new();
    let mut odd_slot_count = 0usize;
    let mut even_slot_count = 0usize;

    for (idx, slot) in selection.slots.iter().enumerate() {
        let pos_1based = idx + 1;
        if pos_1based.is_multiple_of(2) {
            even_slot_count += 1;
        } else {
            odd_slot_count += 1;
        }
        if let SelectedPageSlot::Logical {
            global_page,
            section_index,
            ..
        } = slot
        {
            unique.insert(*global_page);
            *per_section_counts.entry(*section_index).or_insert(0) += 1;
            logical_seq.push(*global_page);
        }
    }

    let is_strictly_ascending = logical_seq.windows(2).all(|w| w[0] < w[1]);
    let is_strictly_descending = logical_seq.windows(2).all(|w| w[0] > w[1]);
    let sections_touched = per_section_counts.len();

    SelectionStatistics {
        total_output_slots: selection.slots.len(),
        logical_pages: logical_seq.len(),
        unique_logical_pages: unique.len(),
        inserted_blanks: selection.inserted_blanks.len(),
        sections_touched,
        per_section_counts,
        odd_slot_count,
        even_slot_count,
        is_strictly_ascending,
        is_strictly_descending,
        spans_multiple_sections: sections_touched > 1,
    }
}

/// Structural comparison between two evaluated page selections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageSelectionDiff {
    pub added_pages: Vec<usize>,
    pub removed_pages: Vec<usize>,
    pub common_pages: Vec<usize>,
    pub order_changed: bool,
    pub blank_count_delta: isize,
}

/// Compute the set and order diff between `before` and `after` page selections.
pub fn diff_selections(
    before: &PageRangeSelection,
    after: &PageRangeSelection,
) -> PageSelectionDiff {
    let a_seq = before.logical_global_pages();
    let b_seq = after.logical_global_pages();
    let a_set: BTreeSet<usize> = a_seq.iter().copied().collect();
    let b_set: BTreeSet<usize> = b_seq.iter().copied().collect();

    let added_pages: Vec<usize> = b_set.difference(&a_set).copied().collect();
    let removed_pages: Vec<usize> = a_set.difference(&b_set).copied().collect();
    let common_pages: Vec<usize> = a_set.intersection(&b_set).copied().collect();
    let order_changed = a_seq != b_seq;
    let blank_count_delta =
        (after.inserted_blanks.len() as isize) - (before.inserted_blanks.len() as isize);

    PageSelectionDiff {
        added_pages,
        removed_pages,
        common_pages,
        order_changed,
        blank_count_delta,
    }
}

/// A chunked sub-job slice when splitting large print runs into manageable batches (e.g. 50 sheets per ream).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintBatchChunk {
    pub batch_index: usize,
    pub total_batches: usize,
    pub slot_start: usize,
    pub slot_end: usize,
    pub slots: Vec<SelectedPageSlot>,
    pub canonical_pages_label: String,
}

/// Split a [`PageRangeSelection`] into fixed-size chunks aligned to `alignment_multiple`
/// (e.g. 2 for duplex sheets, 4 for booklets, 1 for simplex) with at most `max_slots_per_batch` slots.
pub fn split_selection_into_batches(
    selection: &PageRangeSelection,
    max_slots_per_batch: usize,
    alignment_multiple: usize,
) -> Vec<PrintBatchChunk> {
    if selection.slots.is_empty() {
        return Vec::new();
    }
    let align = alignment_multiple.max(1);
    let raw_limit = max_slots_per_batch.max(align);
    let chunk_size = (raw_limit / align) * align;
    let chunk_size = chunk_size.max(align);

    let total_batches = selection.slots.len().div_ceil(chunk_size);
    let mut batches = Vec::with_capacity(total_batches);

    for (batch_index, slice) in selection.slots.chunks(chunk_size).enumerate() {
        let slot_start = batch_index * chunk_size;
        let slot_end = slot_start + slice.len();
        let logical_pages: Vec<usize> = slice
            .iter()
            .filter_map(SelectedPageSlot::global_page)
            .collect();
        let canonical_pages_label = if logical_pages.is_empty() {
            "(blank)".to_string()
        } else {
            format_canonical_page_range(&logical_pages)
        };
        batches.push(PrintBatchChunk {
            batch_index,
            total_batches,
            slot_start,
            slot_end,
            slots: slice.to_vec(),
            canonical_pages_label,
        });
    }

    batches
}

/// Produce a human-readable debug/diagnostic table of an evaluated [`PageRangeSelection`].
pub fn format_selection_audit_table(selection: &PageRangeSelection) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Expression: '{}' -> {} slot(s) ({} logical, {} inserted blank(s), reverse={})",
        selection.expression,
        selection.total_slots(),
        selection.logical_page_count(),
        selection.inserted_blank_count(),
        selection.effective_reverse
    );
    let _ = writeln!(
        out,
        "Canonical logical pages: {}",
        selection.canonical_summary
    );
    for (idx, slot) in selection.slots.iter().enumerate() {
        let side = if (idx + 1).is_multiple_of(2) {
            "Verso"
        } else {
            "Recto"
        };
        match slot {
            SelectedPageSlot::Logical {
                global_page,
                section_index,
                section_local_index,
                formatted_label,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "  [{:>3}] {:5} | Global p{:<4} | s{}p{} (label '{}')",
                    idx + 1,
                    side,
                    global_page,
                    section_index,
                    section_local_index,
                    formatted_label
                );
            }
            SelectedPageSlot::InsertedBlank {
                reason,
                before_global_page,
            } => {
                let _ = writeln!(
                    out,
                    "  [{:>3}] {:5} | <BLANK> ({:?}, before={:?})",
                    idx + 1,
                    side,
                    reason,
                    before_global_page
                );
            }
        }
    }
    out
}

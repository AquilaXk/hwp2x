//! HWP Query Language (`HQL`) — Clean-Room Recursive-Descent Lexer, Parser, Compiler & Executor.
//!
//! Supports declarative, human-friendly DX queries such as:
//! ```text
//! text ~ "계약.*" AND bold = true AND font_size >= 12 AND page IN (1..5) AND in_table ORDER BY bm25 DESC LIMIT 20 OFFSET 0
//! ```
//! As well as:
//! - Prefix & Korean Choseong queries: `prefix:"ㅎㄱ"`, `choseong:"ㅎㄱ"`
//! - Jamo-space typo-tolerant fuzzy queries: `fuzzy:"한굴"~1`, `fuzzy:"핞글"~1`
//! - Phrase & proximity queries: `phrase:"한글 예산"~2`
//! - Negation & parenthesized boolean logic: `(bold OR italic) AND NOT has_footnote`
//! - Query introspection: `EXPLAIN ...` and `EXPLAIN ANALYZE ...`
//! - Rich syntax error spans (`HqlSpan`) with caret-underlined pretty formatting and
//!   Myers edit-distance `did_you_mean` hints!

use crate::document_core::query_opt::ext::fuzzy_bk::{BkTree, MetricSpace};
use crate::document_core::query_opt::planner::{
    DocumentIndexV4, ExplainAnalyzeReport, ExplainPlanV4, QueryExprV4, QueryPlannerV4,
    QueryResultV4,
};
use crate::document_core::query_opt::trie::is_choseong_only;
use crate::document_core::query_optimizer::{ControlKindFilter, QueryOptions};
use crate::model::Alignment;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::fmt;

// ============================================================================
// 1. Source Spans & Rich Diagnostics
// ============================================================================

/// Exact byte and 1-based line/column span in an HQL query string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HqlSpan {
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub col: u32,
}

impl HqlSpan {
    #[inline]
    pub const fn new(start: usize, end: usize, line: usize, col: usize) -> Self {
        Self {
            start: start as u32,
            end: end as u32,
            line: line as u32,
            col: col as u32,
        }
    }
}

/// Classification of HQL lexing/parsing/compilation errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HqlErrorKind {
    EmptyQuery,
    LexError,
    UnclosedDelimiter,
    UnexpectedToken,
    UnknownField,
    InvalidOperator,
    InvalidValue,
    TrailingTokens,
}

/// Rich syntax/semantic error with exact span and optional `did_you_mean` suggestion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HqlError {
    pub kind: HqlErrorKind,
    pub message: String,
    pub span: HqlSpan,
    pub found: Option<String>,
    pub expected: Vec<String>,
    pub did_you_mean: Option<String>,
}

impl HqlError {
    /// Formats a compiler-style diagnostic with source snippet, caret underline, and `did_you_mean` hint.
    pub fn format_pretty(&self, source: &str) -> String {
        let mut out = format!(
            "HQL error at line {}, col {}: {}\n",
            self.span.line, self.span.col, self.message
        );
        if let Some(line_text) = source
            .lines()
            .nth((self.span.line as usize).saturating_sub(1))
        {
            out.push_str(&format!("  |\n{:>2} | {}\n", self.span.line, line_text));
            let caret_pad = (self.span.col as usize).saturating_sub(1);
            let width = (self.span.end as usize)
                .saturating_sub(self.span.start as usize)
                .max(1)
                .min(line_text.chars().count().saturating_sub(caret_pad).max(1));
            out.push_str(&format!(
                "  | {}{}\n",
                " ".repeat(caret_pad),
                "^".repeat(width)
            ));
        }
        if let Some(ref hint) = self.did_you_mean {
            out.push_str(&format!("  = help: did you mean `{hint}`?\n"));
        }
        if !self.expected.is_empty() {
            out.push_str(&format!("  = expected: {}\n", self.expected.join(", ")));
        }
        out
    }
}

impl fmt::Display for HqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "HQL error ({}:{}): {}",
            self.span.line, self.span.col, self.message
        )?;
        if let Some(ref hint) = self.did_you_mean {
            write!(f, " (did you mean `{hint}`?)")?;
        }
        Ok(())
    }
}

impl std::error::Error for HqlError {}

// ============================================================================
// 2. Known Fields & Keywords (for `did_you_mean`)
// ============================================================================

const KNOWN_FIELDS: &[&str] = &[
    "text",
    "regex",
    "token",
    "prefix",
    "choseong",
    "fuzzy",
    "phrase",
    "bold",
    "italic",
    "underline",
    "strikeout",
    "in_table",
    "has_table",
    "has_equation",
    "has_picture",
    "has_footnote",
    "has_control",
    "control",
    "font",
    "font_name",
    "font_size",
    "color",
    "text_color",
    "align",
    "alignment",
    "style_id",
    "section",
    "page",
    "char_count",
    "chars",
    "table_rows",
    "rows",
    "table_cols",
    "cols",
    "heading_level",
    "heading",
    "field",
    "rect",
];

const KNOWN_ALIGNMENTS: &[&str] = &[
    "justify",
    "left",
    "right",
    "center",
    "distribute",
    "distribute_space",
];

const KNOWN_CONTROLS: &[&str] = &[
    "table", "equation", "picture", "shape", "textbox", "field", "footnote", "chart", "emf",
];

const KNOWN_ORDER_FIELDS: &[&str] = &[
    "bm25",
    "score",
    "relevance",
    "doc_order",
    "position",
    "page",
    "font_size",
    "char_count",
];

const KNOWN_CLAUSE_KEYWORDS: &[&str] = &["AND", "OR", "ORDER", "LIMIT", "OFFSET"];

// ============================================================================
// 3. HQL Lexer
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum TokenKind {
    Ident(String),
    StringLit(String),
    Number(String),
    HexColor(String),
    LParen,
    RParen,
    Comma,
    Colon,
    Dot,
    DotDot,
    DotDotEq,
    DotDotLt,
    Tilde,
    Eq,
    Neq,
    Ge,
    Le,
    Gt,
    Lt,
    Star,
    Bang,
    AndAnd,
    OrOr,
    Eof,
}

impl TokenKind {
    fn display_name(&self) -> String {
        match self {
            Self::Ident(s) => format!("`{s}`"),
            Self::StringLit(s) => format!("{s:?}"),
            Self::Number(n) => format!("`{n}`"),
            Self::HexColor(h) => format!("`{h}`"),
            Self::LParen => "`(`".to_string(),
            Self::RParen => "`)`".to_string(),
            Self::Comma => "`,`".to_string(),
            Self::Colon => "`:`".to_string(),
            Self::Dot => "`.`".to_string(),
            Self::DotDot => "`..`".to_string(),
            Self::DotDotEq => "`..=`".to_string(),
            Self::DotDotLt => "`..<`".to_string(),
            Self::Tilde => "`~`".to_string(),
            Self::Eq => "`=`".to_string(),
            Self::Neq => "`!=`".to_string(),
            Self::Ge => "`>=`".to_string(),
            Self::Le => "`<=`".to_string(),
            Self::Gt => "`>`".to_string(),
            Self::Lt => "`<`".to_string(),
            Self::Star => "`*`".to_string(),
            Self::Bang => "`!`".to_string(),
            Self::AndAnd => "`&&`".to_string(),
            Self::OrOr => "`||`".to_string(),
            Self::Eof => "end of query".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    span: HqlSpan,
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    #[inline]
    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    #[inline]
    fn peek_byte(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn bump_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(ch) = self.peek_char() {
                if ch.is_whitespace() {
                    self.bump_char();
                } else {
                    break;
                }
            }
            if (self.peek_byte(0) == Some(b'-') && self.peek_byte(1) == Some(b'-'))
                || (self.peek_byte(0) == Some(b'/') && self.peek_byte(1) == Some(b'/'))
            {
                while let Some(ch) = self.bump_char() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn lex_all(mut self) -> Result<Vec<Token>, HqlError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let start = self.pos;
            let line = self.line;
            let col = self.col;

            let Some(ch) = self.peek_char() else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span: HqlSpan::new(start, start, line, col),
                });
                return Ok(tokens);
            };

            let kind = match ch {
                '(' => {
                    self.bump_char();
                    TokenKind::LParen
                }
                ')' => {
                    self.bump_char();
                    TokenKind::RParen
                }
                ',' => {
                    self.bump_char();
                    TokenKind::Comma
                }
                ':' => {
                    self.bump_char();
                    TokenKind::Colon
                }
                '~' => {
                    self.bump_char();
                    TokenKind::Tilde
                }
                '*' => {
                    self.bump_char();
                    TokenKind::Star
                }
                '.' => {
                    self.bump_char();
                    if self.peek_byte(0) == Some(b'.') {
                        self.bump_char();
                        if self.peek_byte(0) == Some(b'=') {
                            self.bump_char();
                            TokenKind::DotDotEq
                        } else if self.peek_byte(0) == Some(b'<') {
                            self.bump_char();
                            TokenKind::DotDotLt
                        } else {
                            TokenKind::DotDot
                        }
                    } else {
                        TokenKind::Dot
                    }
                }
                '=' => {
                    self.bump_char();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump_char();
                    }
                    TokenKind::Eq
                }
                '!' => {
                    self.bump_char();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump_char();
                        TokenKind::Neq
                    } else {
                        TokenKind::Bang
                    }
                }
                '>' => {
                    self.bump_char();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump_char();
                        TokenKind::Ge
                    } else {
                        TokenKind::Gt
                    }
                }
                '<' => {
                    self.bump_char();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump_char();
                        TokenKind::Le
                    } else if self.peek_byte(0) == Some(b'>') {
                        self.bump_char();
                        TokenKind::Neq
                    } else {
                        TokenKind::Lt
                    }
                }
                '&' if self.peek_byte(1) == Some(b'&') => {
                    self.bump_char();
                    self.bump_char();
                    TokenKind::AndAnd
                }
                '|' if self.peek_byte(1) == Some(b'|') => {
                    self.bump_char();
                    self.bump_char();
                    TokenKind::OrOr
                }
                '"' | '\'' => self.lex_string(ch, start, line, col)?,
                '#' => self.lex_hex_color(start, line, col)?,
                c if c.is_ascii_digit() => self.lex_number(),
                c if c.is_alphabetic() || c == '_' => self.lex_ident(),
                other => {
                    self.bump_char();
                    return Err(HqlError {
                        kind: HqlErrorKind::LexError,
                        message: format!("unexpected character `{other}`"),
                        span: HqlSpan::new(start, self.pos, line, col),
                        found: Some(other.to_string()),
                        expected: vec!["field name, operator, string, or number".to_string()],
                        did_you_mean: None,
                    });
                }
            };

            tokens.push(Token {
                kind,
                span: HqlSpan::new(start, self.pos, line, col),
            });
        }
    }

    fn lex_string(
        &mut self,
        quote: char,
        start: usize,
        line: usize,
        col: usize,
    ) -> Result<TokenKind, HqlError> {
        self.bump_char(); // opening quote
        let mut out = String::new();
        while let Some(ch) = self.bump_char() {
            if ch == quote {
                return Ok(TokenKind::StringLit(out));
            }
            if ch == '\\' {
                match self.bump_char() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('\'') => out.push('\''),
                    Some(other) => {
                        // Preserve regex escapes such as \d, \s, \w, \.
                        out.push('\\');
                        out.push(other);
                    }
                    None => {
                        return Err(HqlError {
                            kind: HqlErrorKind::UnclosedDelimiter,
                            message: "unterminated escape sequence in string literal".to_string(),
                            span: HqlSpan::new(start, self.pos, line, col),
                            found: None,
                            expected: vec![format!("closing `{quote}`")],
                            did_you_mean: None,
                        });
                    }
                }
            } else {
                out.push(ch);
            }
        }
        Err(HqlError {
            kind: HqlErrorKind::UnclosedDelimiter,
            message: format!("unterminated string literal starting with `{quote}`"),
            span: HqlSpan::new(start, self.pos, line, col),
            found: None,
            expected: vec![format!("closing `{quote}`")],
            did_you_mean: None,
        })
    }

    fn lex_hex_color(
        &mut self,
        start: usize,
        line: usize,
        col: usize,
    ) -> Result<TokenKind, HqlError> {
        self.bump_char(); // '#'
        let hex_start = self.pos;
        while let Some(c) = self.peek_char() {
            if c.is_ascii_hexdigit() {
                self.bump_char();
            } else {
                break;
            }
        }
        let hex = &self.src[hex_start..self.pos];
        if hex.len() != 6 {
            return Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("invalid hex color `#{hex}`: expected 6 hex digits (#RRGGBB)"),
                span: HqlSpan::new(start, self.pos, line, col),
                found: Some(format!("#{hex}")),
                expected: vec!["#RRGGBB (e.g. #FF0000)".to_string()],
                did_you_mean: None,
            });
        }
        Ok(TokenKind::HexColor(format!("#{hex}")))
    }

    fn lex_number(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(c) = self.peek_char() {
            if c.is_ascii_digit() {
                self.bump_char();
            } else {
                break;
            }
        }
        // Only consume `.` as decimal separator if followed by an ASCII digit (NOT `..` range!)
        if self.peek_byte(0) == Some(b'.') && self.peek_byte(1).is_some_and(|b| b.is_ascii_digit())
        {
            self.bump_char();
            while let Some(c) = self.peek_char() {
                if c.is_ascii_digit() {
                    self.bump_char();
                } else {
                    break;
                }
            }
        }
        TokenKind::Number(self.src[start..self.pos].to_string())
    }

    fn lex_ident(&mut self) -> TokenKind {
        let start = self.pos;
        while let Some(c) = self.peek_char() {
            if c.is_alphanumeric() || c == '_' {
                self.bump_char();
            } else {
                break;
            }
        }
        TokenKind::Ident(self.src[start..self.pos].to_string())
    }
}

// ============================================================================
// 4. HQL AST
// ============================================================================

/// Query introspection prefix (`EXPLAIN` / `EXPLAIN ANALYZE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HqlExplainMode {
    #[default]
    None,
    Explain,
    ExplainAnalyze,
}

/// Sort key in an HQL `ORDER BY` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HqlOrderField {
    Bm25,
    DocOrder,
    Page,
    FontSize,
    CharCount,
}

/// Sort direction in an HQL `ORDER BY` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HqlSortDir {
    Asc,
    Desc,
}

/// Parsed `ORDER BY` specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HqlOrderBy {
    pub field: HqlOrderField,
    pub direction: HqlSortDir,
}

/// Parsed HQL expression AST (compiled directly into [`QueryExprV4`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum HqlExpr {
    /// Any concrete `QueryExprV4` node.
    V4(QueryExprV4),
    /// Jamo-space typo-tolerant fuzzy term lookup (`fuzzy:"한굴"~1`), resolved via [`BkTree`].
    Fuzzy {
        term: String,
        max_distance: usize,
    },
    And(Vec<HqlExpr>),
    Or(Vec<HqlExpr>),
    Not(Box<HqlExpr>),
}

/// Complete parsed HQL statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HqlQuery {
    pub explain_mode: HqlExplainMode,
    pub expr: HqlExpr,
    pub order_by: Option<HqlOrderBy>,
    pub limit: Option<usize>,
    pub offset: usize,
}

impl HqlQuery {
    /// Converts HQL pagination and ranking clauses into [`QueryOptions`].
    pub fn to_query_options(&self) -> QueryOptions {
        let sort_by_score = matches!(
            self.order_by,
            Some(HqlOrderBy {
                field: HqlOrderField::Bm25,
                ..
            })
        );
        // When sorting by a non-BM25 secondary field or BM25 ASC, fetch full slice first then paginate.
        let deferred_sort = matches!(
            self.order_by,
            Some(HqlOrderBy {
                field: HqlOrderField::Bm25,
                direction: HqlSortDir::Asc
            }) | Some(HqlOrderBy {
                field: HqlOrderField::Page | HqlOrderField::FontSize | HqlOrderField::CharCount,
                ..
            })
        );
        if deferred_sort {
            QueryOptions {
                limit: None,
                offset: 0,
                sort_by_score,
            }
        } else {
            QueryOptions {
                limit: self.limit,
                offset: self.offset,
                sort_by_score,
            }
        }
    }
}

// ============================================================================
// 5. Recursive-Descent Parser
// ============================================================================

struct Parser {
    tokens: Vec<Token>,
    cursor: usize,
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, cursor: 0 }
    }

    #[inline]
    fn peek(&self) -> &Token {
        &self.tokens[self.cursor.min(self.tokens.len() - 1)]
    }

    #[inline]
    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.cursor + 1 < self.tokens.len() {
            self.cursor += 1;
        }
        tok
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_query(&mut self) -> Result<HqlQuery, HqlError> {
        if matches!(self.peek().kind, TokenKind::Eof) {
            return Err(HqlError {
                kind: HqlErrorKind::EmptyQuery,
                message: "empty HQL query".to_string(),
                span: self.peek().span,
                found: None,
                expected: vec!["predicate expression or `*`".to_string()],
                did_you_mean: None,
            });
        }

        // Optional `EXPLAIN [ANALYZE]`
        let explain_mode = if self.eat_kw("EXPLAIN") {
            if self.eat_kw("ANALYZE") || self.eat_kw("ANALYSE") {
                HqlExplainMode::ExplainAnalyze
            } else {
                HqlExplainMode::Explain
            }
        } else {
            HqlExplainMode::None
        };

        // Optional sugar `WHERE`
        self.eat_kw("WHERE");

        let expr = self.parse_or()?;

        // Optional `ORDER BY <field> [ASC|DESC]`
        let mut order_by = None;
        let mut limit = None;
        let mut offset = 0usize;

        if self.eat_kw("ORDER") {
            if !self.eat_kw("BY") {
                let tok = self.peek().clone();
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: format!(
                        "expected `BY` after `ORDER`, found {}",
                        tok.kind.display_name()
                    ),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: vec!["BY".to_string()],
                    did_you_mean: Some("BY".to_string()),
                });
            }
            order_by = Some(self.parse_order_by()?);
        }

        // Support LIMIT and OFFSET in either order (`LIMIT 20 OFFSET 0` or `OFFSET 0 LIMIT 20`)
        for _ in 0..2 {
            if self.eat_kw("LIMIT") {
                limit = Some(self.parse_usize("LIMIT")?);
            } else if self.eat_kw("OFFSET") {
                offset = self.parse_usize("OFFSET")?;
            }
        }

        if !matches!(self.peek().kind, TokenKind::Eof) {
            let tok = self.peek().clone();
            let hint = match &tok.kind {
                TokenKind::Ident(s) => {
                    BkTree::did_you_mean(s, KNOWN_CLAUSE_KEYWORDS, 2).map(ToString::to_string)
                }
                _ => None,
            };
            return Err(HqlError {
                kind: HqlErrorKind::TrailingTokens,
                message: format!("unexpected trailing token {}", tok.kind.display_name()),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec![
                    "AND".to_string(),
                    "OR".to_string(),
                    "ORDER BY".to_string(),
                    "LIMIT".to_string(),
                    "OFFSET".to_string(),
                    "end of query".to_string(),
                ],
                did_you_mean: hint,
            });
        }

        Ok(HqlQuery {
            explain_mode,
            expr,
            order_by,
            limit,
            offset,
        })
    }

    fn parse_order_by(&mut self) -> Result<HqlOrderBy, HqlError> {
        let tok = self.bump();
        let field = match &tok.kind {
            TokenKind::Ident(s) => match s.to_ascii_lowercase().as_str() {
                "bm25" | "score" | "relevance" => HqlOrderField::Bm25,
                "doc_order" | "position" | "doc" => HqlOrderField::DocOrder,
                "page" => HqlOrderField::Page,
                "font_size" => HqlOrderField::FontSize,
                "char_count" | "chars" => HqlOrderField::CharCount,
                other => {
                    return Err(HqlError {
                        kind: HqlErrorKind::InvalidValue,
                        message: format!("unknown ORDER BY field `{other}`"),
                        span: tok.span,
                        found: Some(other.to_string()),
                        expected: KNOWN_ORDER_FIELDS
                            .iter()
                            .map(|s| (*s).to_string())
                            .collect(),
                        did_you_mean: BkTree::did_you_mean(other, KNOWN_ORDER_FIELDS, 2)
                            .map(ToString::to_string),
                    });
                }
            },
            _ => {
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: format!(
                        "expected sort field after `ORDER BY`, found {}",
                        tok.kind.display_name()
                    ),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: KNOWN_ORDER_FIELDS
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                    did_you_mean: None,
                });
            }
        };

        let direction = if self.eat_kw("DESC") {
            HqlSortDir::Desc
        } else if self.eat_kw("ASC") {
            HqlSortDir::Asc
        } else if field == HqlOrderField::Bm25 {
            HqlSortDir::Desc
        } else {
            HqlSortDir::Asc
        };

        Ok(HqlOrderBy { field, direction })
    }

    fn parse_or(&mut self) -> Result<HqlExpr, HqlError> {
        let mut parts = vec![self.parse_and()?];
        while self.eat_kw("OR") || matches!(self.peek().kind, TokenKind::OrOr) {
            if matches!(self.peek().kind, TokenKind::OrOr) {
                self.bump();
            }
            parts.push(self.parse_and()?);
        }
        if parts.len() == 1 {
            Ok(parts.remove(0))
        } else {
            Ok(HqlExpr::Or(parts))
        }
    }

    fn parse_and(&mut self) -> Result<HqlExpr, HqlError> {
        let mut parts = vec![self.parse_not()?];
        while self.eat_kw("AND") || matches!(self.peek().kind, TokenKind::AndAnd) {
            if matches!(self.peek().kind, TokenKind::AndAnd) {
                self.bump();
            }
            parts.push(self.parse_not()?);
        }
        if parts.len() == 1 {
            Ok(parts.remove(0))
        } else {
            Ok(HqlExpr::And(parts))
        }
    }

    fn parse_not(&mut self) -> Result<HqlExpr, HqlError> {
        if self.eat_kw("NOT") {
            let inner = self.parse_not()?;
            return Ok(HqlExpr::Not(Box::new(inner)));
        }
        if matches!(self.peek().kind, TokenKind::Bang) {
            self.bump();
            let inner = self.parse_not()?;
            return Ok(HqlExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<HqlExpr, HqlError> {
        match self.peek().kind.clone() {
            TokenKind::LParen => {
                let open = self.bump();
                let inner = self.parse_or()?;
                if !matches!(self.peek().kind, TokenKind::RParen) {
                    let got = self.peek().clone();
                    return Err(HqlError {
                        kind: HqlErrorKind::UnclosedDelimiter,
                        message: format!(
                            "expected `)` to close `(` at line {}, col {}, found {}",
                            open.span.line,
                            open.span.col,
                            got.kind.display_name()
                        ),
                        span: got.span,
                        found: Some(got.kind.display_name()),
                        expected: vec![")".to_string()],
                        did_you_mean: None,
                    });
                }
                self.bump();
                Ok(inner)
            }
            TokenKind::Star => {
                self.bump();
                Ok(HqlExpr::V4(QueryExprV4::All))
            }
            TokenKind::StringLit(s) => {
                self.bump();
                if matches!(self.peek().kind, TokenKind::Tilde) {
                    self.bump();
                    let slop = self.parse_usize("phrase slop")?;
                    let terms: Vec<String> =
                        s.split_whitespace().map(ToString::to_string).collect();
                    Ok(HqlExpr::V4(QueryExprV4::PhraseMatch { terms, slop }))
                } else {
                    Ok(HqlExpr::V4(QueryExprV4::TextContains(s)))
                }
            }
            TokenKind::Ident(_) => self.parse_predicate(),
            _ => {
                let tok = self.peek().clone();
                Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: format!(
                        "expected predicate or `(`, found {}",
                        tok.kind.display_name()
                    ),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: vec![
                        "field predicate".to_string(),
                        "`(`".to_string(),
                        "`NOT`".to_string(),
                        "string literal".to_string(),
                    ],
                    did_you_mean: None,
                })
            }
        }
    }

    fn parse_predicate(&mut self) -> Result<HqlExpr, HqlError> {
        let ident_tok = self.bump();
        let TokenKind::Ident(raw_field) = ident_tok.kind else {
            unreachable!();
        };
        let field = raw_field.to_ascii_lowercase();

        match field.as_str() {
            // Boolean style & structural flags (bare or `= true/false` / `!= true/false`)
            "bold" | "italic" | "underline" | "strikeout" | "in_table" | "has_table"
            | "has_equation" | "has_picture" | "has_footnote" => {
                let want = match self.peek().kind {
                    TokenKind::Eq | TokenKind::Colon => {
                        self.bump();
                        self.parse_bool()?
                    }
                    TokenKind::Neq => {
                        self.bump();
                        !self.parse_bool()?
                    }
                    _ => true,
                };
                let expr = match field.as_str() {
                    "bold" => QueryExprV4::Bold(want),
                    "italic" => QueryExprV4::Italic(want),
                    "underline" => QueryExprV4::Underline(want),
                    "strikeout" => QueryExprV4::Strikeout(want),
                    "in_table" => {
                        if want {
                            QueryExprV4::InTable
                        } else {
                            QueryExprV4::Not(Box::new(QueryExprV4::InTable))
                        }
                    }
                    "has_table" => {
                        if want {
                            QueryExprV4::HasTable
                        } else {
                            QueryExprV4::Not(Box::new(QueryExprV4::HasTable))
                        }
                    }
                    "has_equation" => {
                        if want {
                            QueryExprV4::HasEquation
                        } else {
                            QueryExprV4::Not(Box::new(QueryExprV4::HasEquation))
                        }
                    }
                    "has_picture" => {
                        if want {
                            QueryExprV4::HasPicture
                        } else {
                            QueryExprV4::Not(Box::new(QueryExprV4::HasPicture))
                        }
                    }
                    "has_footnote" => {
                        if want {
                            QueryExprV4::HasFootnote
                        } else {
                            QueryExprV4::Not(Box::new(QueryExprV4::HasFootnote))
                        }
                    }
                    _ => unreachable!(),
                };
                Ok(HqlExpr::V4(expr))
            }

            // `text ~ "regex"`, `text = "substr"`, `text:"substr"`, `text CONTAINS "substr"`, `text != "substr"`
            "text" => {
                if matches!(self.peek().kind, TokenKind::Tilde) {
                    self.bump();
                    let pat = self.parse_string("regex pattern")?;
                    Ok(HqlExpr::V4(QueryExprV4::RegexMatch(pat)))
                } else if matches!(self.peek().kind, TokenKind::Eq | TokenKind::Colon)
                    || self.is_kw("CONTAINS")
                {
                    self.bump();
                    let val = self.parse_string("text query")?;
                    Ok(HqlExpr::V4(QueryExprV4::TextContains(val)))
                } else if matches!(self.peek().kind, TokenKind::Neq) {
                    self.bump();
                    let val = self.parse_string("text query")?;
                    Ok(HqlExpr::Not(Box::new(HqlExpr::V4(
                        QueryExprV4::TextContains(val),
                    ))))
                } else {
                    let tok = self.peek().clone();
                    Err(HqlError {
                        kind: HqlErrorKind::InvalidOperator,
                        message: format!(
                            "expected `~`, `=`, `:`, or `CONTAINS` after `text`, found {}",
                            tok.kind.display_name()
                        ),
                        span: tok.span,
                        found: Some(tok.kind.display_name()),
                        expected: vec!["~".into(), "=".into(), ":".into(), "CONTAINS".into()],
                        did_you_mean: None,
                    })
                }
            }

            "regex" => {
                self.expect_op_any(
                    &[TokenKind::Colon, TokenKind::Eq, TokenKind::Tilde],
                    "regex",
                )?;
                let pat = self.parse_string("regex pattern")?;
                Ok(HqlExpr::V4(QueryExprV4::RegexMatch(pat)))
            }

            "token" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "token")?;
                let val = self.parse_string("token")?;
                Ok(HqlExpr::V4(QueryExprV4::ExactToken(val)))
            }

            "prefix" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "prefix")?;
                let val = self.parse_string("prefix")?;
                if is_choseong_only(&val) {
                    Ok(HqlExpr::V4(QueryExprV4::ChoseongPrefix(val)))
                } else {
                    Ok(HqlExpr::V4(QueryExprV4::Prefix(val)))
                }
            }

            "choseong" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "choseong")?;
                let val = self.parse_string("choseong prefix")?;
                Ok(HqlExpr::V4(QueryExprV4::ChoseongPrefix(val)))
            }

            "fuzzy" => {
                self.expect_op_any(
                    &[TokenKind::Colon, TokenKind::Eq, TokenKind::Tilde],
                    "fuzzy",
                )?;
                let term = self.parse_string("fuzzy term")?;
                let max_distance = if matches!(self.peek().kind, TokenKind::Tilde) {
                    self.bump();
                    self.parse_usize("fuzzy edit distance")?
                } else {
                    1
                };
                Ok(HqlExpr::Fuzzy { term, max_distance })
            }

            "phrase" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "phrase")?;
                let text = self.parse_string("phrase text")?;
                let slop = if matches!(self.peek().kind, TokenKind::Tilde) {
                    self.bump();
                    self.parse_usize("phrase slop")?
                } else {
                    0
                };
                let terms: Vec<String> = text.split_whitespace().map(ToString::to_string).collect();
                Ok(HqlExpr::V4(QueryExprV4::PhraseMatch { terms, slop }))
            }

            "font" | "font_name" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], &raw_field)?;
                let name = self.parse_string("font name")?;
                Ok(HqlExpr::V4(QueryExprV4::FontName(name)))
            }

            "color" | "text_color" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], &raw_field)?;
                let c = self.parse_color()?;
                Ok(HqlExpr::V4(QueryExprV4::TextColor(c)))
            }

            "align" | "alignment" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], &raw_field)?;
                let align = self.parse_alignment()?;
                Ok(HqlExpr::V4(QueryExprV4::Alignment(align)))
            }

            "control" | "has_control" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], &raw_field)?;
                let ctrl = self.parse_control_kind()?;
                Ok(HqlExpr::V4(QueryExprV4::HasControl(ctrl)))
            }

            "section" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "section")?;
                let sec = self.parse_usize("section index")?;
                Ok(HqlExpr::V4(QueryExprV4::InSection(sec)))
            }

            "style_id" => {
                self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "style_id")?;
                let sid = self.parse_usize("style_id")?;
                Ok(HqlExpr::V4(QueryExprV4::StyleId(
                    sid.min(u16::MAX as usize) as u16,
                )))
            }

            "field" => self.parse_field_predicate(),

            // Numeric range fields
            "font_size" => self.parse_font_size_predicate(),
            "page" => self.parse_u32_range_predicate("page", |lo, hi| QueryExprV4::PageRange {
                start_page: lo,
                end_page: hi,
            }),
            "char_count" | "chars" => self.parse_u32_range_predicate(&raw_field, |lo, hi| {
                QueryExprV4::CharCountRange { min: lo, max: hi }
            }),
            "table_rows" | "rows" => self.parse_u32_range_predicate(&raw_field, |lo, hi| {
                QueryExprV4::TableRowsRange { min: lo, max: hi }
            }),
            "table_cols" | "cols" => self.parse_u32_range_predicate(&raw_field, |lo, hi| {
                QueryExprV4::TableColsRange { min: lo, max: hi }
            }),
            "heading_level" | "heading" => self.parse_u8_range_predicate(&raw_field),

            "rect" => self.parse_rect_predicate(),

            _ => {
                let hint = BkTree::did_you_mean(&field, KNOWN_FIELDS, 2).map(ToString::to_string);
                Err(HqlError {
                    kind: HqlErrorKind::UnknownField,
                    message: format!("unknown HQL field `{raw_field}`"),
                    span: ident_tok.span,
                    found: Some(raw_field),
                    expected: vec!["valid HQL field (e.g. text, bold, font_size, page, in_table, prefix, fuzzy)".to_string()],
                    did_you_mean: hint,
                })
            }
        }
    }

    fn parse_field_predicate(&mut self) -> Result<HqlExpr, HqlError> {
        // Supports:
        //   field.name = "val"
        //   field:"name"
        //   field:"name" = "val"
        //   field("name") = "val"
        let name = if matches!(self.peek().kind, TokenKind::Dot) {
            self.bump();
            let tok = self.bump();
            match tok.kind {
                TokenKind::Ident(s) | TokenKind::StringLit(s) => s,
                _ => {
                    return Err(HqlError {
                        kind: HqlErrorKind::UnexpectedToken,
                        message: format!(
                            "expected field name after `field.`, found {}",
                            tok.kind.display_name()
                        ),
                        span: tok.span,
                        found: Some(tok.kind.display_name()),
                        expected: vec!["field name".to_string()],
                        did_you_mean: None,
                    });
                }
            }
        } else if matches!(self.peek().kind, TokenKind::LParen) {
            self.bump();
            let s = self.parse_string("field name")?;
            self.expect_rparen()?;
            s
        } else {
            self.expect_op_any(&[TokenKind::Colon, TokenKind::Eq], "field")?;
            self.parse_string("field name")?
        };

        let value = if matches!(self.peek().kind, TokenKind::Eq) {
            self.bump();
            Some(self.parse_string("field value")?)
        } else {
            None
        };

        Ok(HqlExpr::V4(QueryExprV4::FieldEquals { name, value }))
    }

    fn parse_font_size_predicate(&mut self) -> Result<HqlExpr, HqlError> {
        if self.eat_kw("BETWEEN") {
            let lo = self.parse_f64("font_size lower bound")?;
            if !self.eat_kw("AND") {
                let tok = self.peek().clone();
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: format!(
                        "expected `AND` in `BETWEEN`, found {}",
                        tok.kind.display_name()
                    ),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: vec!["AND".to_string()],
                    did_you_mean: Some("AND".to_string()),
                });
            }
            let hi = self.parse_f64("font_size upper bound")?;
            return Ok(HqlExpr::V4(QueryExprV4::FontSizeBetween {
                min_pt: lo,
                max_pt: hi,
            }));
        }

        if self.eat_kw("IN") {
            self.expect_lparen()?;
            let mut branches = Vec::new();
            loop {
                let lo = self.parse_f64("font_size")?;
                let expr = match self.peek().kind {
                    TokenKind::DotDot | TokenKind::DotDotEq => {
                        self.bump();
                        let hi = self.parse_f64("font_size upper bound")?;
                        QueryExprV4::FontSizeBetween {
                            min_pt: lo,
                            max_pt: hi,
                        }
                    }
                    TokenKind::DotDotLt => {
                        self.bump();
                        let hi = self.parse_f64("font_size exclusive upper bound")?;
                        QueryExprV4::FontSizeBetween {
                            min_pt: lo,
                            max_pt: (hi - 0.25).max(0.0),
                        }
                    }
                    _ => QueryExprV4::FontSizeBetween {
                        min_pt: lo,
                        max_pt: lo,
                    },
                };
                branches.push(HqlExpr::V4(expr));
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.bump();
                    continue;
                }
                break;
            }
            self.expect_rparen()?;
            return Ok(if branches.len() == 1 {
                branches.remove(0)
            } else {
                HqlExpr::Or(branches)
            });
        }

        let op = self.bump();
        let val = self.parse_f64("font_size (pt)")?;
        match op.kind {
            TokenKind::Eq | TokenKind::Colon => Ok(HqlExpr::V4(QueryExprV4::FontSizeBetween {
                min_pt: val,
                max_pt: val,
            })),
            TokenKind::Neq => Ok(HqlExpr::Not(Box::new(HqlExpr::V4(
                QueryExprV4::FontSizeBetween {
                    min_pt: val,
                    max_pt: val,
                },
            )))),
            TokenKind::Ge => Ok(HqlExpr::V4(QueryExprV4::FontSizeBetween {
                min_pt: val,
                max_pt: 1000.0,
            })),
            TokenKind::Gt => Ok(HqlExpr::V4(QueryExprV4::FontSizeBetween {
                min_pt: val + 0.25,
                max_pt: 1000.0,
            })),
            TokenKind::Le => Ok(HqlExpr::V4(QueryExprV4::FontSizeBetween {
                min_pt: 0.0,
                max_pt: val,
            })),
            TokenKind::Lt => {
                if val <= 0.0 {
                    Ok(HqlExpr::V4(QueryExprV4::Empty))
                } else {
                    Ok(HqlExpr::V4(QueryExprV4::FontSizeBetween {
                        min_pt: 0.0,
                        max_pt: (val - 0.25).max(0.0),
                    }))
                }
            }
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: format!(
                    "invalid operator {} for `font_size`",
                    op.kind.display_name()
                ),
                span: op.span,
                found: Some(op.kind.display_name()),
                expected: vec![
                    "=".into(),
                    ">=".into(),
                    "<=".into(),
                    ">".into(),
                    "<".into(),
                    "BETWEEN".into(),
                    "IN".into(),
                ],
                did_you_mean: None,
            }),
        }
    }

    fn parse_u32_range_predicate<F>(&mut self, field_name: &str, mk: F) -> Result<HqlExpr, HqlError>
    where
        F: Fn(u32, u32) -> QueryExprV4,
    {
        if self.eat_kw("BETWEEN") {
            let lo = self.parse_u32(field_name)?;
            if !self.eat_kw("AND") {
                let tok = self.peek().clone();
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: format!(
                        "expected `AND` in `BETWEEN`, found {}",
                        tok.kind.display_name()
                    ),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: vec!["AND".to_string()],
                    did_you_mean: Some("AND".to_string()),
                });
            }
            let hi = self.parse_u32(field_name)?;
            return Ok(HqlExpr::V4(mk(lo, hi)));
        }

        if self.eat_kw("IN") {
            self.expect_lparen()?;
            let mut branches = Vec::new();
            loop {
                let lo = self.parse_u32(field_name)?;
                let expr = match self.peek().kind {
                    // Human-friendly HQL: both `1..5` and `1..=5` are inclusive `[1, 5]`;
                    // `1..<5` is explicitly half-open `[1, 4]`.
                    TokenKind::DotDot | TokenKind::DotDotEq => {
                        self.bump();
                        let hi = self.parse_u32(field_name)?;
                        mk(lo, hi)
                    }
                    TokenKind::DotDotLt => {
                        self.bump();
                        let hi = self.parse_u32(field_name)?;
                        if hi == 0 || lo >= hi {
                            QueryExprV4::Empty
                        } else {
                            mk(lo, hi - 1)
                        }
                    }
                    _ => mk(lo, lo),
                };
                branches.push(HqlExpr::V4(expr));
                if matches!(self.peek().kind, TokenKind::Comma) {
                    self.bump();
                    continue;
                }
                break;
            }
            self.expect_rparen()?;
            return Ok(if branches.len() == 1 {
                branches.remove(0)
            } else {
                HqlExpr::Or(branches)
            });
        }

        let op = self.bump();
        let val = self.parse_u32(field_name)?;
        match op.kind {
            TokenKind::Eq | TokenKind::Colon => Ok(HqlExpr::V4(mk(val, val))),
            TokenKind::Neq => Ok(HqlExpr::Not(Box::new(HqlExpr::V4(mk(val, val))))),
            TokenKind::Ge => Ok(HqlExpr::V4(mk(val, u32::MAX))),
            TokenKind::Gt => {
                if val == u32::MAX {
                    Ok(HqlExpr::V4(QueryExprV4::Empty))
                } else {
                    Ok(HqlExpr::V4(mk(val + 1, u32::MAX)))
                }
            }
            TokenKind::Le => Ok(HqlExpr::V4(mk(0, val))),
            TokenKind::Lt => {
                if val == 0 {
                    Ok(HqlExpr::V4(QueryExprV4::Empty))
                } else {
                    Ok(HqlExpr::V4(mk(0, val - 1)))
                }
            }
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: format!(
                    "invalid operator {} for `{field_name}`",
                    op.kind.display_name()
                ),
                span: op.span,
                found: Some(op.kind.display_name()),
                expected: vec![
                    "=".into(),
                    ">=".into(),
                    "<=".into(),
                    ">".into(),
                    "<".into(),
                    "BETWEEN".into(),
                    "IN".into(),
                ],
                did_you_mean: None,
            }),
        }
    }

    fn parse_u8_range_predicate(&mut self, field_name: &str) -> Result<HqlExpr, HqlError> {
        self.parse_u32_range_predicate(field_name, |lo, hi| QueryExprV4::HeadingLevelRange {
            min: lo.min(u8::MAX as u32) as u8,
            max: hi.min(u8::MAX as u32) as u8,
        })
    }

    fn parse_rect_predicate(&mut self) -> Result<HqlExpr, HqlError> {
        self.expect_lparen()?;
        let page = self.parse_usize("rect page")?;
        self.expect_comma()?;
        let x = self.parse_f64("rect x")?;
        self.expect_comma()?;
        let y = self.parse_f64("rect y")?;
        self.expect_comma()?;
        let w = self.parse_f64("rect w")?;
        self.expect_comma()?;
        let h = self.parse_f64("rect h")?;
        self.expect_rparen()?;
        Ok(HqlExpr::V4(QueryExprV4::WithinRect { page, x, y, w, h }))
    }

    fn expect_op_any(&mut self, allowed: &[TokenKind], field: &str) -> Result<(), HqlError> {
        if allowed.iter().any(|k| k == &self.peek().kind) {
            self.bump();
            Ok(())
        } else {
            let tok = self.peek().clone();
            Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: format!(
                    "expected operator after `{field}`, found {}",
                    tok.kind.display_name()
                ),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: allowed.iter().map(TokenKind::display_name).collect(),
                did_you_mean: None,
            })
        }
    }

    fn expect_lparen(&mut self) -> Result<(), HqlError> {
        if matches!(self.peek().kind, TokenKind::LParen) {
            self.bump();
            Ok(())
        } else {
            let tok = self.peek().clone();
            Err(HqlError {
                kind: HqlErrorKind::UnexpectedToken,
                message: format!("expected `(`, found {}", tok.kind.display_name()),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec!["(".to_string()],
                did_you_mean: None,
            })
        }
    }

    fn expect_rparen(&mut self) -> Result<(), HqlError> {
        if matches!(self.peek().kind, TokenKind::RParen) {
            self.bump();
            Ok(())
        } else {
            let tok = self.peek().clone();
            Err(HqlError {
                kind: HqlErrorKind::UnclosedDelimiter,
                message: format!("expected `)`, found {}", tok.kind.display_name()),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec![")".to_string()],
                did_you_mean: None,
            })
        }
    }

    fn expect_comma(&mut self) -> Result<(), HqlError> {
        if matches!(self.peek().kind, TokenKind::Comma) {
            self.bump();
            Ok(())
        } else {
            let tok = self.peek().clone();
            Err(HqlError {
                kind: HqlErrorKind::UnexpectedToken,
                message: format!("expected `,`, found {}", tok.kind.display_name()),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec![",".to_string()],
                did_you_mean: None,
            })
        }
    }

    fn parse_bool(&mut self) -> Result<bool, HqlError> {
        let tok = self.bump();
        match &tok.kind {
            TokenKind::Ident(s) => match s.to_ascii_lowercase().as_str() {
                "true" | "yes" | "on" => Ok(true),
                "false" | "no" | "off" => Ok(false),
                other => Err(HqlError {
                    kind: HqlErrorKind::InvalidValue,
                    message: format!("invalid boolean literal `{other}`"),
                    span: tok.span,
                    found: Some(other.to_string()),
                    expected: vec!["true".to_string(), "false".to_string()],
                    did_you_mean: BkTree::did_you_mean(other, &["true", "false"], 2)
                        .map(ToString::to_string),
                }),
            },
            TokenKind::Number(n) if n == "1" => Ok(true),
            TokenKind::Number(n) if n == "0" => Ok(false),
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!(
                    "expected boolean (`true` or `false`), found {}",
                    tok.kind.display_name()
                ),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec!["true".to_string(), "false".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn parse_string(&mut self, ctx: &str) -> Result<String, HqlError> {
        let tok = self.bump();
        match tok.kind {
            TokenKind::StringLit(s) | TokenKind::Ident(s) => Ok(s),
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!(
                    "expected string for {ctx}, found {}",
                    tok.kind.display_name()
                ),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec![format!("quoted string for {ctx}")],
                did_you_mean: None,
            }),
        }
    }

    fn parse_u32(&mut self, ctx: &str) -> Result<u32, HqlError> {
        let tok = self.bump();
        match tok.kind {
            TokenKind::Number(ref s) => s.parse::<u32>().map_err(|_| HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("expected non-negative integer for {ctx}, found `{s}`"),
                span: tok.span,
                found: Some(s.clone()),
                expected: vec!["unsigned integer".to_string()],
                did_you_mean: None,
            }),
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!(
                    "expected integer for {ctx}, found {}",
                    tok.kind.display_name()
                ),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec!["unsigned integer".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn parse_usize(&mut self, ctx: &str) -> Result<usize, HqlError> {
        self.parse_u32(ctx).map(|v| v as usize)
    }

    fn parse_f64(&mut self, ctx: &str) -> Result<f64, HqlError> {
        let tok = self.bump();
        match tok.kind {
            TokenKind::Number(ref s) => s.parse::<f64>().map_err(|_| HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("expected number for {ctx}, found `{s}`"),
                span: tok.span,
                found: Some(s.clone()),
                expected: vec!["number".to_string()],
                did_you_mean: None,
            }),
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!(
                    "expected number for {ctx}, found {}",
                    tok.kind.display_name()
                ),
                span: tok.span,
                found: Some(tok.kind.display_name()),
                expected: vec!["number".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn parse_color(&mut self) -> Result<ColorRef, HqlError> {
        let tok = self.bump();
        let raw = match tok.kind {
            TokenKind::HexColor(s) | TokenKind::StringLit(s) | TokenKind::Ident(s) => s,
            _ => {
                return Err(HqlError {
                    kind: HqlErrorKind::InvalidValue,
                    message: format!(
                        "expected hex color `#RRGGBB`, found {}",
                        tok.kind.display_name()
                    ),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: vec!["#RRGGBB".to_string()],
                    did_you_mean: None,
                });
            }
        };
        let hex = raw.trim().trim_start_matches('#');
        if hex.len() != 6 {
            return Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("invalid color `{raw}`: expected 6-digit hex `#RRGGBB`"),
                span: tok.span,
                found: Some(raw),
                expected: vec!["#RRGGBB".to_string()],
                did_you_mean: None,
            });
        }
        let r = u8::from_str_radix(&hex[0..2], 16);
        let g = u8::from_str_radix(&hex[2..4], 16);
        let b = u8::from_str_radix(&hex[4..6], 16);
        match (r, g, b) {
            (Ok(r), Ok(g), Ok(b)) => Ok(ColorRef::rgb(r, g, b)),
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("invalid hex color `{raw}`"),
                span: tok.span,
                found: Some(raw),
                expected: vec!["#RRGGBB".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn parse_alignment(&mut self) -> Result<Alignment, HqlError> {
        let tok = self.bump();
        let raw = match tok.kind {
            TokenKind::Ident(s) | TokenKind::StringLit(s) => s,
            _ => {
                return Err(HqlError {
                    kind: HqlErrorKind::InvalidValue,
                    message: format!("expected alignment name, found {}", tok.kind.display_name()),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: KNOWN_ALIGNMENTS.iter().map(|s| (*s).to_string()).collect(),
                    did_you_mean: None,
                });
            }
        };
        match raw.to_ascii_lowercase().as_str() {
            "justify" => Ok(Alignment::Justify),
            "left" => Ok(Alignment::Left),
            "right" => Ok(Alignment::Right),
            "center" => Ok(Alignment::Center),
            "distribute" => Ok(Alignment::Distribute),
            "distribute_space" | "distributespace" => Ok(Alignment::DistributeSpace),
            other => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("unknown alignment `{other}`"),
                span: tok.span,
                found: Some(other.to_string()),
                expected: KNOWN_ALIGNMENTS.iter().map(|s| (*s).to_string()).collect(),
                did_you_mean: BkTree::did_you_mean(other, KNOWN_ALIGNMENTS, 2)
                    .map(ToString::to_string),
            }),
        }
    }

    fn parse_control_kind(&mut self) -> Result<ControlKindFilter, HqlError> {
        let tok = self.bump();
        let raw = match tok.kind {
            TokenKind::Ident(s) | TokenKind::StringLit(s) => s,
            _ => {
                return Err(HqlError {
                    kind: HqlErrorKind::InvalidValue,
                    message: format!("expected control kind, found {}", tok.kind.display_name()),
                    span: tok.span,
                    found: Some(tok.kind.display_name()),
                    expected: KNOWN_CONTROLS.iter().map(|s| (*s).to_string()).collect(),
                    did_you_mean: None,
                });
            }
        };
        match raw.to_ascii_lowercase().as_str() {
            "table" => Ok(ControlKindFilter::Table),
            "equation" => Ok(ControlKindFilter::Equation),
            "picture" => Ok(ControlKindFilter::Picture),
            "shape" => Ok(ControlKindFilter::Shape),
            "textbox" | "text_box" => Ok(ControlKindFilter::TextBox),
            "field" => Ok(ControlKindFilter::Field),
            "footnote" => Ok(ControlKindFilter::Footnote),
            "chart" => Ok(ControlKindFilter::Chart),
            "emf" => Ok(ControlKindFilter::Emf),
            other => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("unknown control kind `{other}`"),
                span: tok.span,
                found: Some(other.to_string()),
                expected: KNOWN_CONTROLS.iter().map(|s| (*s).to_string()).collect(),
                did_you_mean: BkTree::did_you_mean(other, KNOWN_CONTROLS, 2)
                    .map(ToString::to_string),
            }),
        }
    }
}

// ============================================================================
// 6. Compiler & Executor
// ============================================================================

/// Result of compiling an [`HqlQuery`] into a [`QueryExprV4`].
#[derive(Debug, Clone)]
pub struct CompiledHql {
    pub query: HqlQuery,
    pub expr: QueryExprV4,
    pub options: QueryOptions,
    /// Records `(query_term, max_distance, expanded_vocabulary_terms)` for every `fuzzy:` clause.
    pub fuzzy_expansions: Vec<(String, usize, Vec<String>)>,
}

/// Unified result returned by executing an HQL statement (`SELECT`/query, `EXPLAIN`, or `EXPLAIN ANALYZE`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HqlExecutionResult {
    pub query: HqlQuery,
    pub compiled_expr: QueryExprV4,
    pub result: Option<QueryResultV4>,
    pub explain: Option<ExplainPlanV4>,
    pub explain_analyze: Option<ExplainAnalyzeReport>,
    pub fuzzy_expansions: Vec<(String, usize, Vec<String>)>,
}

/// Parses an HQL string into an [`HqlQuery`] AST, returning rich [`HqlError`] diagnostics on failure.
pub fn parse_hql(source: &str) -> Result<HqlQuery, HqlError> {
    let tokens = Lexer::new(source).lex_all()?;
    Parser::new(tokens).parse_query()
}

fn compile_expr_rec(
    expr: &HqlExpr,
    bk: Option<&BkTree>,
    expansions: &mut Vec<(String, usize, Vec<String>)>,
) -> QueryExprV4 {
    match expr {
        HqlExpr::V4(v4) => v4.clone(),
        HqlExpr::Fuzzy { term, max_distance } => {
            if let Some(tree) = bk {
                let matches = tree.search(term, *max_distance);
                let matched_terms: Vec<String> = matches.into_iter().map(|m| m.term).collect();
                expansions.push((term.clone(), *max_distance, matched_terms.clone()));
                match matched_terms.len() {
                    0 => QueryExprV4::Empty,
                    1 => QueryExprV4::ExactToken(matched_terms[0].clone()),
                    _ => QueryExprV4::Or(
                        matched_terms
                            .into_iter()
                            .map(QueryExprV4::ExactToken)
                            .collect(),
                    ),
                }
            } else {
                // Static compilation without an index falls back to exact text match
                expansions.push((term.clone(), *max_distance, vec![term.clone()]));
                QueryExprV4::TextContains(term.clone())
            }
        }
        HqlExpr::And(parts) => QueryExprV4::And(
            parts
                .iter()
                .map(|p| compile_expr_rec(p, bk, expansions))
                .collect(),
        ),
        HqlExpr::Or(parts) => QueryExprV4::Or(
            parts
                .iter()
                .map(|p| compile_expr_rec(p, bk, expansions))
                .collect(),
        ),
        HqlExpr::Not(inner) => QueryExprV4::Not(Box::new(compile_expr_rec(inner, bk, expansions))),
    }
}

fn expr_contains_fuzzy(expr: &HqlExpr) -> bool {
    match expr {
        HqlExpr::Fuzzy { .. } => true,
        HqlExpr::V4(_) => false,
        HqlExpr::And(parts) | HqlExpr::Or(parts) => parts.iter().any(expr_contains_fuzzy),
        HqlExpr::Not(inner) => expr_contains_fuzzy(inner),
    }
}

/// Compiles a parsed [`HqlQuery`] into [`QueryExprV4`] + [`QueryOptions`], resolving `fuzzy:`
/// clauses against `bk_tree` (or building a Jamo [`BkTree`] from `index` when needed).
pub fn compile_hql_for_index(
    query: &HqlQuery,
    index: &DocumentIndexV4,
    bk_tree: Option<&BkTree>,
) -> CompiledHql {
    let owned_bk = if bk_tree.is_none() && expr_contains_fuzzy(&query.expr) {
        Some(BkTree::from_index(index, MetricSpace::Jamo))
    } else {
        None
    };
    let active_bk = bk_tree.or(owned_bk.as_ref());
    let mut expansions = Vec::new();
    let expr = compile_expr_rec(&query.expr, active_bk, &mut expansions);
    let options = query.to_query_options();
    CompiledHql {
        query: query.clone(),
        expr,
        options,
        fuzzy_expansions: expansions,
    }
}

/// Compiles an HQL query string directly into [`QueryExprV4`] without executing it.
pub fn compile_hql(source: &str, index: &DocumentIndexV4) -> Result<CompiledHql, HqlError> {
    let ast = parse_hql(source)?;
    Ok(compile_hql_for_index(&ast, index, None))
}

/// Reusable HQL executor holding a borrowed [`DocumentIndexV4`] and a pre-built Jamo [`BkTree`]
/// so repeated `fuzzy:` queries run in microseconds without rebuilding the BK-Tree.
pub struct HqlExecutor<'a> {
    index: &'a DocumentIndexV4,
    bk_tree: BkTree,
}

impl<'a> HqlExecutor<'a> {
    /// Creates an [`HqlExecutor`] over `index`, constructing its Jamo-space [`BkTree`] once.
    pub fn new(index: &'a DocumentIndexV4) -> Self {
        let bk_tree = BkTree::from_index(index, MetricSpace::Jamo);
        Self { index, bk_tree }
    }

    /// Creates an [`HqlExecutor`] with a caller-supplied [`BkTree`].
    pub fn with_bk_tree(index: &'a DocumentIndexV4, bk_tree: BkTree) -> Self {
        Self { index, bk_tree }
    }

    #[inline]
    pub fn bk_tree(&self) -> &BkTree {
        &self.bk_tree
    }

    /// Parses, compiles, and executes an HQL query string.
    pub fn execute(&self, source: &str) -> Result<HqlExecutionResult, HqlError> {
        let ast = parse_hql(source)?;
        let compiled = compile_hql_for_index(&ast, self.index, Some(&self.bk_tree));
        let planner = QueryPlannerV4::new(self.index);

        match ast.explain_mode {
            HqlExplainMode::Explain => {
                let plan = planner.explain(&compiled.expr);
                Ok(HqlExecutionResult {
                    query: ast,
                    compiled_expr: compiled.expr,
                    result: None,
                    explain: Some(plan),
                    explain_analyze: None,
                    fuzzy_expansions: compiled.fuzzy_expansions,
                })
            }
            HqlExplainMode::ExplainAnalyze => {
                let report = planner.explain_analyze(&compiled.expr, &compiled.options);
                let mut res = planner.execute(&compiled.expr, &compiled.options);
                apply_post_order_and_slice(&mut res, &ast, self.index);
                Ok(HqlExecutionResult {
                    query: ast,
                    compiled_expr: compiled.expr,
                    result: Some(res),
                    explain: None,
                    explain_analyze: Some(report),
                    fuzzy_expansions: compiled.fuzzy_expansions,
                })
            }
            HqlExplainMode::None => {
                let mut res = planner.execute(&compiled.expr, &compiled.options);
                apply_post_order_and_slice(&mut res, &ast, self.index);
                Ok(HqlExecutionResult {
                    query: ast,
                    compiled_expr: compiled.expr,
                    result: Some(res),
                    explain: None,
                    explain_analyze: None,
                    fuzzy_expansions: compiled.fuzzy_expansions,
                })
            }
        }
    }
}

/// One-shot convenience function to parse, compile, and execute an HQL query against `index`.
pub fn execute_hql(source: &str, index: &DocumentIndexV4) -> Result<HqlExecutionResult, HqlError> {
    let ast = parse_hql(source)?;
    let compiled = compile_hql_for_index(&ast, index, None);
    let planner = QueryPlannerV4::new(index);

    match ast.explain_mode {
        HqlExplainMode::Explain => {
            let plan = planner.explain(&compiled.expr);
            Ok(HqlExecutionResult {
                query: ast,
                compiled_expr: compiled.expr,
                result: None,
                explain: Some(plan),
                explain_analyze: None,
                fuzzy_expansions: compiled.fuzzy_expansions,
            })
        }
        HqlExplainMode::ExplainAnalyze => {
            let report = planner.explain_analyze(&compiled.expr, &compiled.options);
            let mut res = planner.execute(&compiled.expr, &compiled.options);
            apply_post_order_and_slice(&mut res, &ast, index);
            Ok(HqlExecutionResult {
                query: ast,
                compiled_expr: compiled.expr,
                result: Some(res),
                explain: None,
                explain_analyze: Some(report),
                fuzzy_expansions: compiled.fuzzy_expansions,
            })
        }
        HqlExplainMode::None => {
            let mut res = planner.execute(&compiled.expr, &compiled.options);
            apply_post_order_and_slice(&mut res, &ast, index);
            Ok(HqlExecutionResult {
                query: ast,
                compiled_expr: compiled.expr,
                result: Some(res),
                explain: None,
                explain_analyze: None,
                fuzzy_expansions: compiled.fuzzy_expansions,
            })
        }
    }
}

fn apply_post_order_and_slice(res: &mut QueryResultV4, query: &HqlQuery, index: &DocumentIndexV4) {
    let Some(order) = query.order_by else {
        return;
    };
    let needs_post_sort = matches!(
        order,
        HqlOrderBy {
            field: HqlOrderField::Bm25,
            direction: HqlSortDir::Asc
        } | HqlOrderBy {
            field: HqlOrderField::Page | HqlOrderField::FontSize | HqlOrderField::CharCount,
            ..
        }
    );
    if !needs_post_sort {
        return;
    }

    // Build lookup from location -> row index for columnar sort keys
    let loc_to_row =
        |loc: &str| -> Option<usize> { index.columns.locations.iter().position(|l| l == loc) };

    match order.field {
        HqlOrderField::Bm25 => {
            res.scored_hits.sort_by(|a, b| {
                a.score
                    .total_cmp(&b.score)
                    .then_with(|| a.hit.location.cmp(&b.hit.location))
            });
        }
        HqlOrderField::Page => {
            res.scored_hits.sort_by(|a, b| {
                let pa =
                    loc_to_row(&a.hit.location).map_or(u32::MAX, |r| index.columns.page_first[r]);
                let pb =
                    loc_to_row(&b.hit.location).map_or(u32::MAX, |r| index.columns.page_first[r]);
                let cmp = pa.cmp(&pb);
                if order.direction == HqlSortDir::Desc {
                    cmp.reverse()
                } else {
                    cmp
                }
            });
        }
        HqlOrderField::FontSize => {
            res.scored_hits.sort_by(|a, b| {
                let fa =
                    loc_to_row(&a.hit.location).map_or(0, |r| index.columns.font_size_max_q4[r]);
                let fb =
                    loc_to_row(&b.hit.location).map_or(0, |r| index.columns.font_size_max_q4[r]);
                let cmp = fa.cmp(&fb);
                if order.direction == HqlSortDir::Desc {
                    cmp.reverse()
                } else {
                    cmp
                }
            });
        }
        HqlOrderField::CharCount => {
            res.scored_hits.sort_by(|a, b| {
                let ca = loc_to_row(&a.hit.location).map_or(0, |r| index.columns.char_counts[r]);
                let cb = loc_to_row(&b.hit.location).map_or(0, |r| index.columns.char_counts[r]);
                let cmp = ca.cmp(&cb);
                if order.direction == HqlSortDir::Desc {
                    cmp.reverse()
                } else {
                    cmp
                }
            });
        }
        HqlOrderField::DocOrder => {}
    }

    let sliced: Vec<_> = res
        .scored_hits
        .drain(..)
        .skip(query.offset)
        .take(query.limit.unwrap_or(usize::MAX))
        .collect();
    res.hits = sliced.iter().map(|sh| sh.hit.clone()).collect();
    res.scored_hits = sliced;
}

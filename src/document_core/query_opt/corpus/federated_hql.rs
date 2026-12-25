//! Federated Multi-Document HQL Lexer, Recursive-Descent Parser, Cost-Based
//! Planner (`EXPLAIN` / `EXPLAIN ANALYZE`), and Parallel Shard Executor.
//!
//! Supports declarative cross-document queries such as:
//! ```text
//! EXPLAIN SELECT * FROM corpus
//! WHERE format IN ("hwpx", "hwp5") AND has_table = true
//!   AND PHRASE("공공 기관"~3) AND CONTAINS("예산")
//! GROUP BY author
//! ORDER BY bm25 DESC
//! LIMIT 20 OFFSET 0
//! ```
//! As well as `FUZZY("한굴"~1)`, `CHOSEONG("ㄱㄱㄱㄱ")`, `date BETWEEN 20250101 AND 20261231`,
//! `pages >= 5`, `NOT has_threat`, parenthesized boolean logic, and both native
//! `std::thread::scope` parallel shard fanout and `wasm32`-safe sequential execution.

use crate::document_core::query_opt::corpus::bm25f_ranker::{
    BlockMaxWandExecutor, Bm25fConfig, Bm25fDocScore, Bm25fWandStats, GlobalCorpusStats,
    WeightedQueryTerm, compare_scored_best_first, exhaustive_bm25f_shard,
    matched_docs_bitmap_for_shard,
};
use crate::document_core::query_opt::corpus::facets_snippets::{
    FacetAggregations, FacetBucket, FacetFilter, GroupByDimension, HighlightQuery,
    SnippetHighlighter,
};
use crate::document_core::query_opt::corpus::sharded_index::IndexShard;
use crate::document_core::query_opt::corpus::{
    CorpusDocFormat, CorpusDocId, CorpusField, CorpusIndex, CorpusSearchHit, CorpusSearchRequest,
    CorpusSearchResponse, FIELD_COUNT, doc_flags,
};
use crate::document_core::query_opt::ext::fuzzy_bk::BkTree;
use crate::document_core::query_opt::ext::hql::{
    HqlError, HqlErrorKind, HqlExplainMode, HqlSortDir, HqlSpan,
};
use crate::document_core::query_opt::roaring::RoaringBitSet;
use crate::document_core::query_opt::trie::{
    extract_hangul_choseong, is_choseong_char, is_choseong_only,
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

// ============================================================================
// 1. Known Fields & Keywords for `did_you_mean` Diagnostics
// ============================================================================

const KNOWN_CORPUS_FIELDS: &[&str] = &[
    "format",
    "author",
    "date",
    "pages",
    "page_count",
    "para_count",
    "table_count",
    "eq_count",
    "image_count",
    "has_table",
    "has_equation",
    "has_image",
    "has_macro",
    "has_threat",
    "has_macro_or_threat",
    "has_footnote",
    "has_chart",
    "title",
    "heading",
    "body",
    "table_cell",
    "footnote",
    "text",
    "contains",
    "phrase",
    "fuzzy",
    "choseong",
];

const KNOWN_ORDER_FIELDS: &[&str] = &[
    "bm25",
    "bm25f",
    "score",
    "relevance",
    "date",
    "recency",
    "pages",
    "page_count",
    "doc_id",
    "title",
];

const KNOWN_GROUP_FIELDS: &[&str] = &[
    "format",
    "author",
    "year",
    "page_bucket",
    "has_table",
    "has_equation",
    "has_image",
    "has_macro",
    "has_threat",
    "has_macro_or_threat",
];

// ============================================================================
// 2. AST, Order-By, Execution Plan & Result Types
// ============================================================================

/// Sort key in a corpus search request or federated HQL `ORDER BY` clause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CorpusOrderField {
    #[default]
    Bm25f,
    Date,
    PageCount,
    DocId,
    Title,
}

impl CorpusOrderField {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bm25" | "bm25f" | "score" | "relevance" => Some(Self::Bm25f),
            "date" | "recency" | "date_yyyymmdd" => Some(Self::Date),
            "pages" | "page_count" => Some(Self::PageCount),
            "doc_id" | "id" => Some(Self::DocId),
            "title" => Some(Self::Title),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bm25f => "bm25f",
            Self::Date => "date",
            Self::PageCount => "pages",
            Self::DocId => "doc_id",
            Self::Title => "title",
        }
    }
}

/// Complete sort specification (`field` + `direction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusOrderBy {
    pub field: CorpusOrderField,
    pub direction: HqlSortDir,
}

impl Default for CorpusOrderBy {
    fn default() -> Self {
        Self {
            field: CorpusOrderField::Bm25f,
            direction: HqlSortDir::Desc,
        }
    }
}

/// Numeric metadata field for non-facet range filters (`para_count`, `table_count`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NumericMetaField {
    ParaCount,
    TableCount,
    EqCount,
    ImageCount,
}

impl NumericMetaField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ParaCount => "para_count",
            Self::TableCount => "table_count",
            Self::EqCount => "eq_count",
            Self::ImageCount => "image_count",
        }
    }
}

/// Comparison operator for numeric / date / page predicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CmpOp {
    Eq,
    Neq,
    Gt,
    Ge,
    Lt,
    Le,
}

/// Federated corpus boolean/text/facet query expression AST.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CorpusHqlExpr {
    MatchAll,
    And(Vec<CorpusHqlExpr>),
    Or(Vec<CorpusHqlExpr>),
    Not(Box<CorpusHqlExpr>),
    /// Full-text morphological match (`CONTAINS("...")` or `title CONTAINS "..."`).
    Contains {
        text: String,
        field: Option<CorpusField>,
    },
    /// Positional exact phrase (`slop == 0`) or proximity (`slop > 0`, e.g. `"공공 기관"~3`).
    Phrase {
        phrase: String,
        slop: u32,
        field: Option<CorpusField>,
    },
    /// Jamo-space typo-tolerant fuzzy lookup (`FUZZY("한굴"~1)`).
    Fuzzy {
        term: String,
        max_dist: usize,
        field: Option<CorpusField>,
    },
    /// Hangul Choseong initial-consonant lookup (`CHOSEONG("ㄱㄱㄱㄱ")`).
    Choseong {
        pattern: String,
        field: Option<CorpusField>,
    },
    /// Document format filter (`format = "hwpx"` / `format IN ("hwp5", "hwpx")`).
    FormatIn {
        formats: Vec<CorpusDocFormat>,
        negated: bool,
    },
    /// Author filter (`author = "홍길동"` / `author IN (...)`).
    AuthorIn {
        authors: Vec<String>,
        negated: bool,
    },
    /// Inclusive `YYYYMMDD` date range (`date >= 20250101`, `date BETWEEN a AND b`).
    DateRange {
        min_yyyymmdd: u32,
        max_yyyymmdd: u32,
    },
    /// Inclusive page count range (`pages >= 5`, `pages BETWEEN 2 AND 20`).
    PageRange {
        min_pages: u32,
        max_pages: u32,
    },
    /// Boolean structural/security flag (`has_table`, `has_equation`, `has_image`, `has_macro`, `has_threat`, ...).
    BoolFlag {
        flag_bit: u32,
        expected: bool,
    },
    /// Combined `has_macro OR has_threat` security predicate.
    HasMacroOrThreat(bool),
    /// Numeric metadata comparison (`para_count >= 10`, `table_count > 1`, ...).
    NumericMeta {
        field: NumericMetaField,
        op: CmpOp,
        value: u32,
    },
}

/// Complete parsed federated corpus HQL statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusHqlAst {
    pub explain: HqlExplainMode,
    pub predicate: CorpusHqlExpr,
    pub group_by: Option<GroupByDimension>,
    pub order_by: CorpusOrderBy,
    pub limit: usize,
    pub offset: usize,
}

impl Default for CorpusHqlAst {
    fn default() -> Self {
        Self {
            explain: HqlExplainMode::None,
            predicate: CorpusHqlExpr::MatchAll,
            group_by: None,
            order_by: CorpusOrderBy::default(),
            limit: 20,
            offset: 0,
        }
    }
}

/// Execution strategy selected by [`CorpusQueryPlanner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionStrategy {
    BlockMaxWandTopK,
    ExhaustiveBm25fScan,
    PhraseProximityScan,
    FuzzyBkTreeExpansion,
    ChoseongIndexScan,
    FacetBitmapScan,
    CompositeBooleanPlan,
}

impl ExecutionStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BlockMaxWandTopK => "BlockMaxWandTopK",
            Self::ExhaustiveBm25fScan => "ExhaustiveBm25fScan",
            Self::PhraseProximityScan => "PhraseProximityScan",
            Self::FuzzyBkTreeExpansion => "FuzzyBkTreeExpansion",
            Self::ChoseongIndexScan => "ChoseongIndexScan",
            Self::FacetBitmapScan => "FacetBitmapScan",
            Self::CompositeBooleanPlan => "CompositeBooleanPlan",
        }
    }
}

/// How shard execution was dispatched (native parallel vs sequential/WASM).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShardExecMode {
    ParallelThreadScope,
    #[default]
    SequentialSingleShard,
    SequentialForced,
    SequentialWasm,
}

impl ShardExecMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ParallelThreadScope => "Parallel(std::thread::scope)",
            Self::SequentialSingleShard => "Sequential(single_shard)",
            Self::SequentialForced => "Sequential(config)",
            Self::SequentialWasm => "Sequential(wasm32)",
        }
    }
}

/// Node in a hierarchical cost-based [`FederatedExplainPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FederatedExplainNode {
    pub operator: String,
    pub detail: String,
    pub estimated_rows: u64,
    pub estimated_cost: f64,
    pub children: Vec<FederatedExplainNode>,
}

/// Structured cost-based query plan emitted by `EXPLAIN` / `EXPLAIN ANALYZE`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FederatedExplainPlan {
    pub strategy: ExecutionStrategy,
    pub exec_mode: ShardExecMode,
    pub shard_count: usize,
    pub total_live_docs: u64,
    pub facet_pushdown_predicates: usize,
    pub facet_pushdown_rows: u64,
    pub facet_pushdown_selectivity: f64,
    pub estimated_rows: u64,
    pub estimated_cost: f64,
    pub root: FederatedExplainNode,
    /// Populated only for `EXPLAIN ANALYZE` runs.
    pub actual_total_hits: Option<u64>,
    pub actual_wand_stats: Option<Bm25fWandStats>,
}

impl FederatedExplainPlan {
    /// Renders a human-readable indented plan tree suitable for diagnostics & CLI output.
    pub fn format_tree(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "FederatedQueryPlan [strategy={}, exec={}, shards={}, live_docs={}, est_cost={:.2}]\n",
            self.strategy.as_str(),
            self.exec_mode.as_str(),
            self.shard_count,
            self.total_live_docs,
            self.estimated_cost
        ));
        if self.facet_pushdown_predicates > 0 {
            out.push_str(&format!(
                "  Pushdown: {} facet predicate(s) -> {} docs ({:.1}% selectivity)\n",
                self.facet_pushdown_predicates,
                self.facet_pushdown_rows,
                self.facet_pushdown_selectivity * 100.0
            ));
        }
        format_plan_node(&self.root, 0, &mut out);
        if let Some(hits) = self.actual_total_hits {
            out.push_str(&format!("  Actual: total_hits={hits}"));
            if let Some(w) = self.actual_wand_stats {
                out.push_str(&format!(
                    ", docs_scored={}, blocks_decoded={}, blocks_skipped={}, postings_skipped={}",
                    w.docs_scored, w.blocks_decoded, w.blocks_skipped, w.postings_skipped
                ));
            }
            out.push('\n');
        }
        out
    }
}

fn format_plan_node(node: &FederatedExplainNode, depth: usize, out: &mut String) {
    let indent = "  ".repeat(depth + 1);
    let prefix = if depth == 0 { "-> " } else { "|- " };
    out.push_str(&format!(
        "{indent}{prefix}{} [{}] (est_rows={}, cost={:.2})\n",
        node.operator, node.detail, node.estimated_rows, node.estimated_cost
    ));
    for child in &node.children {
        format_plan_node(child, depth + 1, out);
    }
}

/// Group-by aggregation bucket returned by federated HQL `GROUP BY`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FederatedGroupBucket {
    pub dimension: GroupByDimension,
    pub key: String,
    pub count: u64,
}

/// Complete output of executing a federated corpus HQL query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FederatedQueryResult {
    pub ast: CorpusHqlAst,
    pub response: CorpusSearchResponse,
    pub groups: Vec<FederatedGroupBucket>,
    pub explain: Option<FederatedExplainPlan>,
}

// ============================================================================
// 3. Federated Corpus HQL Lexer
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum TokKind {
    Ident(String),
    Str(String),
    Int(u64),
    LParen,
    RParen,
    Comma,
    Colon,
    Tilde,
    DotDot,
    DotDotEq,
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

#[derive(Debug, Clone)]
struct Token {
    kind: TokKind,
    span: HqlSpan,
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_byte(&self, offset: usize) -> Option<u8> {
        self.src.as_bytes().get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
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

    fn skip_ws(&mut self) {
        while let Some(ch) = self.peek_char() {
            if ch.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn lex_all(mut self) -> Result<Vec<Token>, HqlError> {
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            let start = self.pos;
            let line = self.line;
            let col = self.col;
            let Some(ch) = self.peek_char() else {
                out.push(Token {
                    kind: TokKind::Eof,
                    span: HqlSpan::new(start, start, line, col),
                });
                return Ok(out);
            };

            let kind = match ch {
                '(' => {
                    self.bump();
                    TokKind::LParen
                }
                ')' => {
                    self.bump();
                    TokKind::RParen
                }
                ',' => {
                    self.bump();
                    TokKind::Comma
                }
                ':' => {
                    self.bump();
                    TokKind::Colon
                }
                '~' => {
                    self.bump();
                    TokKind::Tilde
                }
                '*' => {
                    self.bump();
                    TokKind::Star
                }
                '=' => {
                    self.bump();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump();
                    }
                    TokKind::Eq
                }
                '!' => {
                    self.bump();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump();
                        TokKind::Neq
                    } else {
                        TokKind::Bang
                    }
                }
                '>' => {
                    self.bump();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump();
                        TokKind::Ge
                    } else {
                        TokKind::Gt
                    }
                }
                '<' => {
                    self.bump();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump();
                        TokKind::Le
                    } else if self.peek_byte(0) == Some(b'>') {
                        self.bump();
                        TokKind::Neq
                    } else {
                        TokKind::Lt
                    }
                }
                '&' if self.peek_byte(1) == Some(b'&') => {
                    self.bump();
                    self.bump();
                    TokKind::AndAnd
                }
                '|' if self.peek_byte(1) == Some(b'|') => {
                    self.bump();
                    self.bump();
                    TokKind::OrOr
                }
                '.' if self.peek_byte(1) == Some(b'.') => {
                    self.bump();
                    self.bump();
                    if self.peek_byte(0) == Some(b'=') {
                        self.bump();
                        TokKind::DotDotEq
                    } else {
                        TokKind::DotDot
                    }
                }
                '"' | '\'' => self.lex_string(ch, start, line, col)?,
                c if c.is_ascii_digit() => self.lex_int(start, line, col)?,
                c if c.is_alphanumeric() || c == '_' => self.lex_ident(),
                other => {
                    return Err(HqlError {
                        kind: HqlErrorKind::LexError,
                        message: format!("unexpected character `{other}` in corpus HQL query"),
                        span: HqlSpan::new(start, start + other.len_utf8(), line, col),
                        found: Some(other.to_string()),
                        expected: vec![
                            "identifier, string literal, operator, or parenthesis".to_string(),
                        ],
                        did_you_mean: None,
                    });
                }
            };

            out.push(Token {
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
    ) -> Result<TokKind, HqlError> {
        self.bump(); // opening quote
        let mut buf = String::new();
        while let Some(c) = self.bump() {
            if c == quote {
                return Ok(TokKind::Str(buf));
            }
            if c == '\\' {
                match self.bump() {
                    Some('n') => buf.push('\n'),
                    Some('t') => buf.push('\t'),
                    Some('r') => buf.push('\r'),
                    Some('\\') => buf.push('\\'),
                    Some('"') => buf.push('"'),
                    Some('\'') => buf.push('\''),
                    Some(other) => {
                        buf.push('\\');
                        buf.push(other);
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
                buf.push(c);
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

    fn lex_int(&mut self, start: usize, line: usize, col: usize) -> Result<TokKind, HqlError> {
        while let Some(c) = self.peek_char() {
            if c.is_ascii_digit() {
                self.bump();
            } else {
                break;
            }
        }
        let slice = &self.src[start..self.pos];
        let val = slice.parse::<u64>().map_err(|_| HqlError {
            kind: HqlErrorKind::InvalidValue,
            message: format!("integer literal `{slice}` out of u64 range"),
            span: HqlSpan::new(start, self.pos, line, col),
            found: Some(slice.to_string()),
            expected: vec!["unsigned integer".to_string()],
            did_you_mean: None,
        })?;
        Ok(TokKind::Int(val))
    }

    fn lex_ident(&mut self) -> TokKind {
        let start = self.pos;
        while let Some(c) = self.peek_char() {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                self.bump();
            } else {
                break;
            }
        }
        TokKind::Ident(self.src[start..self.pos].to_string())
    }
}

// ============================================================================
// 4. Recursive-Descent Parser (`parse_corpus_hql`)
// ============================================================================

/// Parses a federated multi-document corpus HQL string into a [`CorpusHqlAst`].
pub fn parse_corpus_hql(input: &str) -> Result<CorpusHqlAst, HqlError> {
    if input.trim().is_empty() {
        return Err(HqlError {
            kind: HqlErrorKind::EmptyQuery,
            message: "empty corpus HQL query".to_string(),
            span: HqlSpan::new(0, 0, 1, 1),
            found: None,
            expected: vec!["WHERE predicate, SELECT statement, or search expression".to_string()],
            did_you_mean: None,
        });
    }
    let tokens = Lexer::new(input).lex_all()?;
    let Some(eof) = tokens.last().cloned() else {
        return Err(HqlError {
            kind: HqlErrorKind::EmptyQuery,
            message: "empty corpus HQL query".to_string(),
            span: HqlSpan::new(0, 0, 1, 1),
            found: None,
            expected: vec!["WHERE predicate, SELECT statement, or search expression".to_string()],
            did_you_mean: None,
        });
    };
    let mut parser = Parser {
        tokens,
        idx: 0,
        eof,
    };
    parser.parse_query()
}

struct Parser {
    tokens: Vec<Token>,
    idx: usize,
    eof: Token,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens.get(self.idx).unwrap_or(&self.eof)
    }

    fn peek_next(&self) -> &Token {
        self.tokens.get(self.idx + 1).unwrap_or(&self.eof)
    }

    fn bump(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.idx + 1 < self.tokens.len() {
            self.idx += 1;
        }
        tok
    }

    fn peek_kw(&self, kw: &str) -> bool {
        matches!(&self.peek().kind, TokKind::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.peek_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect_lparen(&mut self) -> Result<HqlSpan, HqlError> {
        let tok = self.peek().clone();
        if tok.kind == TokKind::LParen {
            self.bump();
            Ok(tok.span)
        } else {
            Err(HqlError {
                kind: HqlErrorKind::UnexpectedToken,
                message: "expected `(`".to_string(),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec!["`(`".to_string()],
                did_you_mean: None,
            })
        }
    }

    fn expect_rparen(&mut self) -> Result<HqlSpan, HqlError> {
        let tok = self.peek().clone();
        if tok.kind == TokKind::RParen {
            self.bump();
            Ok(tok.span)
        } else {
            Err(HqlError {
                kind: HqlErrorKind::UnclosedDelimiter,
                message: "expected closing `)`".to_string(),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec!["`)`".to_string()],
                did_you_mean: None,
            })
        }
    }

    fn expect_string(&mut self, ctx: &str) -> Result<(String, HqlSpan), HqlError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokKind::Str(s) => {
                self.bump();
                Ok((s, tok.span))
            }
            TokKind::Ident(s) => {
                self.bump();
                Ok((s, tok.span))
            }
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("expected string literal for {ctx}"),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec!["quoted string".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn expect_u32(&mut self, ctx: &str) -> Result<(u32, HqlSpan), HqlError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokKind::Int(v) if v <= u64::from(u32::MAX) => {
                self.bump();
                Ok((v as u32, tok.span))
            }
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("expected non-negative integer for {ctx}"),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec!["integer".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn parse_query(&mut self) -> Result<CorpusHqlAst, HqlError> {
        let mut ast = CorpusHqlAst::default();

        // Optional EXPLAIN [ANALYZE]
        if self.eat_kw("EXPLAIN") {
            if self.eat_kw("ANALYZE") {
                ast.explain = HqlExplainMode::ExplainAnalyze;
            } else {
                ast.explain = HqlExplainMode::Explain;
            }
        }

        // Optional SELECT <projection> [FROM <corpus_name>]
        if self.eat_kw("SELECT") {
            // Consume projection tokens (*, field list) until FROM / WHERE / GROUP / ORDER / LIMIT / Eof
            while self.peek().kind != TokKind::Eof
                && !self.peek_kw("FROM")
                && !self.peek_kw("WHERE")
                && !self.peek_kw("GROUP")
                && !self.peek_kw("ORDER")
                && !self.peek_kw("LIMIT")
                && !self.peek_kw("OFFSET")
            {
                self.bump();
            }
            if self.eat_kw("FROM") {
                // Consume table/corpus identifier (e.g., `corpus`, `documents`, `docs`)
                if matches!(self.peek().kind, TokKind::Ident(_)) {
                    self.bump();
                }
            }
        }

        // Optional WHERE keyword (required if SELECT was used and predicate follows; optional for bare HQL)
        let had_where = self.eat_kw("WHERE");
        let at_clause_or_eof = self.peek().kind == TokKind::Eof
            || self.peek_kw("GROUP")
            || self.peek_kw("ORDER")
            || self.peek_kw("LIMIT")
            || self.peek_kw("OFFSET");

        if had_where {
            if at_clause_or_eof {
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: "expected filter expression after `WHERE`".to_string(),
                    span: self.peek().span,
                    found: Some(format!("{:?}", self.peek().kind)),
                    expected: vec!["predicate expression".to_string()],
                    did_you_mean: None,
                });
            }
            ast.predicate = self.parse_or()?;
        } else if !at_clause_or_eof {
            ast.predicate = self.parse_or()?;
        }

        // Optional trailing clauses: GROUP BY, ORDER BY, LIMIT, OFFSET (in canonical SQL order)
        if self.eat_kw("GROUP") {
            if !self.eat_kw("BY") {
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: "expected `BY` after `GROUP`".to_string(),
                    span: self.peek().span,
                    found: Some(format!("{:?}", self.peek().kind)),
                    expected: vec!["`BY`".to_string()],
                    did_you_mean: None,
                });
            }
            let (dim_name, span) = self.expect_string("GROUP BY dimension")?;
            let Some(dim) = GroupByDimension::parse(&dim_name) else {
                let hint =
                    BkTree::did_you_mean(&dim_name, KNOWN_GROUP_FIELDS, 2).map(ToOwned::to_owned);
                return Err(HqlError {
                    kind: HqlErrorKind::UnknownField,
                    message: format!("unknown GROUP BY dimension `{dim_name}`"),
                    span,
                    found: Some(dim_name),
                    expected: KNOWN_GROUP_FIELDS.iter().map(|&s| s.to_string()).collect(),
                    did_you_mean: hint,
                });
            };
            ast.group_by = Some(dim);
        }

        if self.eat_kw("ORDER") {
            if !self.eat_kw("BY") {
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: "expected `BY` after `ORDER`".to_string(),
                    span: self.peek().span,
                    found: Some(format!("{:?}", self.peek().kind)),
                    expected: vec!["`BY`".to_string()],
                    did_you_mean: None,
                });
            }
            let (field_name, span) = self.expect_string("ORDER BY field")?;
            let Some(field) = CorpusOrderField::parse(&field_name) else {
                let hint =
                    BkTree::did_you_mean(&field_name, KNOWN_ORDER_FIELDS, 2).map(ToOwned::to_owned);
                return Err(HqlError {
                    kind: HqlErrorKind::UnknownField,
                    message: format!("unknown ORDER BY field `{field_name}`"),
                    span,
                    found: Some(field_name),
                    expected: KNOWN_ORDER_FIELDS.iter().map(|&s| s.to_string()).collect(),
                    did_you_mean: hint,
                });
            };
            let direction = if self.eat_kw("ASC") {
                HqlSortDir::Asc
            } else if self.eat_kw("DESC") {
                HqlSortDir::Desc
            } else {
                match field {
                    CorpusOrderField::Bm25f
                    | CorpusOrderField::Date
                    | CorpusOrderField::PageCount => HqlSortDir::Desc,
                    CorpusOrderField::DocId | CorpusOrderField::Title => HqlSortDir::Asc,
                }
            };
            ast.order_by = CorpusOrderBy { field, direction };
        }

        if self.eat_kw("LIMIT") {
            let (lim, _) = self.expect_u32("LIMIT")?;
            ast.limit = lim as usize;
        }

        if self.eat_kw("OFFSET") {
            let (off, _) = self.expect_u32("OFFSET")?;
            ast.offset = off as usize;
        }

        if self.peek().kind != TokKind::Eof {
            let tok = self.peek().clone();
            return Err(HqlError {
                kind: HqlErrorKind::TrailingTokens,
                message: format!("unexpected trailing token `{:?}`", tok.kind),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec!["end of query".to_string()],
                did_you_mean: None,
            });
        }

        Ok(ast)
    }

    fn parse_or(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        let mut items = vec![self.parse_and()?];
        while self.eat_kw("OR") || self.eat_tok(&TokKind::OrOr) {
            items.push(self.parse_and()?);
        }
        if items.len() == 1
            && let Some(single) = items.pop()
        {
            Ok(single)
        } else {
            Ok(CorpusHqlExpr::Or(items))
        }
    }

    fn parse_and(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        let mut items = vec![self.parse_not()?];
        while self.eat_kw("AND") || self.eat_tok(&TokKind::AndAnd) {
            items.push(self.parse_not()?);
        }
        if items.len() == 1
            && let Some(single) = items.pop()
        {
            Ok(single)
        } else {
            Ok(CorpusHqlExpr::And(items))
        }
    }

    fn parse_not(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        if self.eat_kw("NOT") || self.eat_tok(&TokKind::Bang) {
            let inner = self.parse_not()?;
            Ok(CorpusHqlExpr::Not(Box::new(inner)))
        } else {
            self.parse_primary()
        }
    }

    fn eat_tok(&mut self, expected: &TokKind) -> bool {
        if &self.peek().kind == expected {
            self.bump();
            true
        } else {
            false
        }
    }

    fn parse_primary(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        if self.peek().kind == TokKind::LParen {
            self.bump();
            let inner = self.parse_or()?;
            self.expect_rparen()?;
            return Ok(inner);
        }

        if self.peek().kind == TokKind::Star {
            self.bump();
            return Ok(CorpusHqlExpr::MatchAll);
        }

        // Bare string literal treated as CONTAINS("...") or PHRASE("..."~slop)
        if let TokKind::Str(s) = self.peek().kind.clone() {
            self.bump();
            if self.eat_tok(&TokKind::Tilde) {
                let (slop, _) = self.expect_u32("phrase slop")?;
                return Ok(CorpusHqlExpr::Phrase {
                    phrase: s,
                    slop,
                    field: None,
                });
            }
            return Ok(CorpusHqlExpr::Contains {
                text: s,
                field: None,
            });
        }

        let tok = self.bump();
        let TokKind::Ident(ident) = tok.kind else {
            return Err(HqlError {
                kind: HqlErrorKind::UnexpectedToken,
                message: format!("expected field or predicate, found `{:?}`", tok.kind),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec![
                    "CONTAINS, PHRASE, FUZZY, CHOSEONG, format, author, date, pages, has_table..."
                        .to_string(),
                ],
                did_you_mean: None,
            });
        };

        let lower = ident.to_ascii_lowercase();

        // Function-style or colon-style full-text predicates
        match lower.as_str() {
            "contains" | "text" => return self.parse_contains_predicate(None),
            "phrase" => return self.parse_phrase_predicate(None),
            "fuzzy" => return self.parse_fuzzy_predicate(None),
            "choseong" => return self.parse_choseong_predicate(None),
            _ => {}
        }

        // Field-scoped full-text predicates: `title CONTAINS "..."`, `body PHRASE "..."~2`, etc.
        if let Some(corpus_field) = CorpusField::from_name(&lower) {
            if self.eat_kw("CONTAINS")
                || self.eat_tok(&TokKind::Colon)
                || self.eat_tok(&TokKind::Eq)
            {
                let (s, _) = self.expect_string("field text")?;
                if self.eat_tok(&TokKind::Tilde) {
                    let (slop, _) = self.expect_u32("phrase slop")?;
                    return Ok(CorpusHqlExpr::Phrase {
                        phrase: s,
                        slop,
                        field: Some(corpus_field),
                    });
                }
                return Ok(CorpusHqlExpr::Contains {
                    text: s,
                    field: Some(corpus_field),
                });
            }
            if self.eat_kw("PHRASE") {
                return self.parse_phrase_predicate(Some(corpus_field));
            }
            if self.eat_kw("FUZZY") {
                return self.parse_fuzzy_predicate(Some(corpus_field));
            }
            if self.eat_kw("CHOSEONG") {
                return self.parse_choseong_predicate(Some(corpus_field));
            }
        }

        // Facet & metadata predicates
        match lower.as_str() {
            "format" | "fmt" => self.parse_format_predicate(),
            "author" => self.parse_author_predicate(),
            "date" | "date_yyyymmdd" => self.parse_date_predicate(),
            "pages" | "page_count" => self.parse_page_predicate(),
            "has_table" => self.parse_bool_flag(doc_flags::HAS_TABLE),
            "has_equation" | "has_eq" => self.parse_bool_flag(doc_flags::HAS_EQUATION),
            "has_image" | "has_picture" => self.parse_bool_flag(doc_flags::HAS_IMAGE),
            "has_macro" => self.parse_bool_flag(doc_flags::HAS_MACRO),
            "has_threat" => self.parse_bool_flag(doc_flags::HAS_THREAT),
            "has_footnote" => self.parse_bool_flag(doc_flags::HAS_FOOTNOTE),
            "has_chart" => self.parse_bool_flag(doc_flags::HAS_CHART),
            "has_macro_or_threat" | "has_security_risk" => {
                let expected = self.parse_optional_bool_rhs()?;
                Ok(CorpusHqlExpr::HasMacroOrThreat(expected))
            }
            "para_count" => self.parse_numeric_meta(NumericMetaField::ParaCount),
            "table_count" => self.parse_numeric_meta(NumericMetaField::TableCount),
            "eq_count" => self.parse_numeric_meta(NumericMetaField::EqCount),
            "image_count" => self.parse_numeric_meta(NumericMetaField::ImageCount),
            _ => {
                let hint =
                    BkTree::did_you_mean(&lower, KNOWN_CORPUS_FIELDS, 2).map(ToOwned::to_owned);
                Err(HqlError {
                    kind: HqlErrorKind::UnknownField,
                    message: format!("unknown corpus query field `{ident}`"),
                    span: tok.span,
                    found: Some(ident),
                    expected: KNOWN_CORPUS_FIELDS.iter().map(|&s| s.to_string()).collect(),
                    did_you_mean: hint,
                })
            }
        }
    }

    fn parse_contains_predicate(
        &mut self,
        default_field: Option<CorpusField>,
    ) -> Result<CorpusHqlExpr, HqlError> {
        if self.eat_tok(&TokKind::LParen) {
            // Either CONTAINS("text") or CONTAINS(field, "text")
            if let TokKind::Ident(maybe_field) = self.peek().kind.clone()
                && self.peek_next().kind == TokKind::Comma
                && let Some(cf) = CorpusField::from_name(&maybe_field)
            {
                self.bump();
                self.bump();
                let (text, _) = self.expect_string("CONTAINS query")?;
                self.expect_rparen()?;
                return Ok(CorpusHqlExpr::Contains {
                    text,
                    field: Some(cf),
                });
            }
            let (text, _) = self.expect_string("CONTAINS query")?;
            self.expect_rparen()?;
            return Ok(CorpusHqlExpr::Contains {
                text,
                field: default_field,
            });
        }
        let _ = self.eat_tok(&TokKind::Colon) || self.eat_tok(&TokKind::Eq);
        let (text, _) = self.expect_string("CONTAINS query")?;
        Ok(CorpusHqlExpr::Contains {
            text,
            field: default_field,
        })
    }

    fn parse_phrase_predicate(
        &mut self,
        default_field: Option<CorpusField>,
    ) -> Result<CorpusHqlExpr, HqlError> {
        let prefix_slop = if self.eat_tok(&TokKind::Tilde) {
            Some(self.expect_u32("phrase slop")?.0)
        } else {
            None
        };
        if self.eat_tok(&TokKind::LParen) {
            let (phrase, _) = self.expect_string("PHRASE query")?;
            let slop = if self.eat_tok(&TokKind::Tilde) || self.eat_tok(&TokKind::Comma) {
                self.expect_u32("phrase slop")?.0
            } else {
                prefix_slop.unwrap_or(0)
            };
            self.expect_rparen()?;
            // Also allow trailing `~3` outside parens: `PHRASE("공공 기관")~3`
            let final_slop = if slop == 0 && self.eat_tok(&TokKind::Tilde) {
                self.expect_u32("phrase slop")?.0
            } else {
                slop
            };
            return Ok(CorpusHqlExpr::Phrase {
                phrase,
                slop: final_slop,
                field: default_field,
            });
        }
        let _ = self.eat_tok(&TokKind::Colon) || self.eat_tok(&TokKind::Eq);
        let (phrase, _) = self.expect_string("PHRASE query")?;
        let slop = if self.eat_tok(&TokKind::Tilde) {
            self.expect_u32("phrase slop")?.0
        } else {
            prefix_slop.unwrap_or(0)
        };
        Ok(CorpusHqlExpr::Phrase {
            phrase,
            slop,
            field: default_field,
        })
    }

    fn parse_fuzzy_predicate(
        &mut self,
        default_field: Option<CorpusField>,
    ) -> Result<CorpusHqlExpr, HqlError> {
        let prefix_dist = if self.eat_tok(&TokKind::Tilde) {
            Some((self.expect_u32("fuzzy edit distance")?.0 as usize).clamp(1, 3))
        } else {
            None
        };
        if self.eat_tok(&TokKind::LParen) {
            let (term, _) = self.expect_string("FUZZY term")?;
            let max_dist = if self.eat_tok(&TokKind::Tilde) || self.eat_tok(&TokKind::Comma) {
                (self.expect_u32("fuzzy edit distance")?.0 as usize).clamp(1, 3)
            } else {
                prefix_dist.unwrap_or(1)
            };
            self.expect_rparen()?;
            let final_dist = if self.eat_tok(&TokKind::Tilde) {
                (self.expect_u32("fuzzy edit distance")?.0 as usize).clamp(1, 3)
            } else {
                max_dist
            };
            return Ok(CorpusHqlExpr::Fuzzy {
                term,
                max_dist: final_dist,
                field: default_field,
            });
        }
        let _ = self.eat_tok(&TokKind::Colon) || self.eat_tok(&TokKind::Eq);
        let (term, _) = self.expect_string("FUZZY term")?;
        let max_dist = if self.eat_tok(&TokKind::Tilde) {
            (self.expect_u32("fuzzy edit distance")?.0 as usize).clamp(1, 3)
        } else {
            prefix_dist.unwrap_or(1)
        };
        Ok(CorpusHqlExpr::Fuzzy {
            term,
            max_dist,
            field: default_field,
        })
    }

    fn parse_choseong_predicate(
        &mut self,
        default_field: Option<CorpusField>,
    ) -> Result<CorpusHqlExpr, HqlError> {
        if self.eat_tok(&TokKind::LParen) {
            let (pattern, _) = self.expect_string("CHOSEONG pattern")?;
            self.expect_rparen()?;
            return Ok(CorpusHqlExpr::Choseong {
                pattern,
                field: default_field,
            });
        }
        let _ = self.eat_tok(&TokKind::Colon) || self.eat_tok(&TokKind::Eq);
        let (pattern, _) = self.expect_string("CHOSEONG pattern")?;
        Ok(CorpusHqlExpr::Choseong {
            pattern,
            field: default_field,
        })
    }

    fn parse_format_predicate(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        let mut negated = false;
        if self.eat_kw("NOT") {
            negated = true;
        }
        if self.eat_kw("IN") {
            self.expect_lparen()?;
            let mut formats = Vec::new();
            loop {
                let (raw, span) = self.expect_string("format value")?;
                let Some(fmt) = CorpusDocFormat::parse_lossy(&raw) else {
                    let did_you_mean = BkTree::did_you_mean(
                        &raw,
                        &["hwp5", "hwp3", "hwpx", "hml", "pdf", "synthetic"],
                        2,
                    )
                    .map(ToOwned::to_owned);
                    return Err(HqlError {
                        kind: HqlErrorKind::InvalidValue,
                        message: format!("unknown document format `{raw}`"),
                        span,
                        found: Some(raw),
                        expected: vec!["hwp5, hwp3, hwpx, hml, pdf, synthetic".to_string()],
                        did_you_mean,
                    });
                };
                if !formats.contains(&fmt) {
                    formats.push(fmt);
                }
                if !self.eat_tok(&TokKind::Comma) {
                    break;
                }
            }
            self.expect_rparen()?;
            return Ok(CorpusHqlExpr::FormatIn { formats, negated });
        }

        if self.eat_tok(&TokKind::Neq) {
            negated = !negated;
        } else if !self.eat_tok(&TokKind::Eq) && !self.eat_tok(&TokKind::Colon) {
            return Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: "expected `=`, `!=`, or `IN` after `format`".to_string(),
                span: self.peek().span,
                found: Some(format!("{:?}", self.peek().kind)),
                expected: vec!["`=`, `!=`, `IN (...)`".to_string()],
                did_you_mean: None,
            });
        }
        let (raw, span) = self.expect_string("format value")?;
        let Some(fmt) = CorpusDocFormat::parse_lossy(&raw) else {
            let did_you_mean = BkTree::did_you_mean(
                &raw,
                &["hwp5", "hwp3", "hwpx", "hml", "pdf", "synthetic"],
                2,
            )
            .map(ToOwned::to_owned);
            return Err(HqlError {
                kind: HqlErrorKind::InvalidValue,
                message: format!("unknown document format `{raw}`"),
                span,
                found: Some(raw),
                expected: vec!["hwp5, hwp3, hwpx, hml, pdf, synthetic".to_string()],
                did_you_mean,
            });
        };
        Ok(CorpusHqlExpr::FormatIn {
            formats: vec![fmt],
            negated,
        })
    }

    fn parse_author_predicate(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        let mut negated = false;
        if self.eat_kw("NOT") {
            negated = true;
        }
        if self.eat_kw("IN") {
            self.expect_lparen()?;
            let mut authors = Vec::new();
            loop {
                let (raw, _) = self.expect_string("author name")?;
                authors.push(raw);
                if !self.eat_tok(&TokKind::Comma) {
                    break;
                }
            }
            self.expect_rparen()?;
            return Ok(CorpusHqlExpr::AuthorIn { authors, negated });
        }
        if self.eat_tok(&TokKind::Neq) {
            negated = !negated;
        } else if !self.eat_tok(&TokKind::Eq) && !self.eat_tok(&TokKind::Colon) {
            return Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: "expected `=`, `!=`, or `IN` after `author`".to_string(),
                span: self.peek().span,
                found: Some(format!("{:?}", self.peek().kind)),
                expected: vec!["`=`, `!=`, `IN (...)`".to_string()],
                did_you_mean: None,
            });
        }
        let (raw, _) = self.expect_string("author name")?;
        Ok(CorpusHqlExpr::AuthorIn {
            authors: vec![raw],
            negated,
        })
    }

    fn parse_date_predicate(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        let (lo, hi) = self.parse_u32_range_or_cmp("date (YYYYMMDD)")?;
        Ok(CorpusHqlExpr::DateRange {
            min_yyyymmdd: lo,
            max_yyyymmdd: hi,
        })
    }

    fn parse_page_predicate(&mut self) -> Result<CorpusHqlExpr, HqlError> {
        let (lo, hi) = self.parse_u32_range_or_cmp("pages")?;
        Ok(CorpusHqlExpr::PageRange {
            min_pages: lo,
            max_pages: hi,
        })
    }

    fn parse_u32_range_or_cmp(&mut self, ctx: &str) -> Result<(u32, u32), HqlError> {
        if self.eat_kw("BETWEEN") {
            let (lo, _) = self.expect_u32(ctx)?;
            if !self.eat_kw("AND") {
                return Err(HqlError {
                    kind: HqlErrorKind::UnexpectedToken,
                    message: "expected `AND` in `BETWEEN` clause".to_string(),
                    span: self.peek().span,
                    found: Some(format!("{:?}", self.peek().kind)),
                    expected: vec!["`AND`".to_string()],
                    did_you_mean: None,
                });
            }
            let (hi, _) = self.expect_u32(ctx)?;
            return Ok((lo, hi));
        }

        if self.eat_kw("IN") {
            self.expect_lparen()?;
            let (lo, _) = self.expect_u32(ctx)?;
            let hi = if self.eat_tok(&TokKind::DotDotEq) || self.eat_tok(&TokKind::DotDot) {
                self.expect_u32(ctx)?.0
            } else {
                lo
            };
            self.expect_rparen()?;
            return Ok((lo, hi));
        }

        let op = self.expect_cmp_op(ctx)?;
        let (val, _) = self.expect_u32(ctx)?;
        match op {
            CmpOp::Eq => Ok((val, val)),
            CmpOp::Ge => Ok((val, u32::MAX)),
            CmpOp::Gt => Ok((val.saturating_add(1), u32::MAX)),
            CmpOp::Le => Ok((0, val)),
            CmpOp::Lt => Ok((0, val.saturating_sub(1))),
            CmpOp::Neq => Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: format!(
                    "use `NOT ({ctx} = {val})` instead of `!=` on range field `{ctx}`"
                ),
                span: self.peek().span,
                found: Some("!=".to_string()),
                expected: vec!["=, >=, <=, >, <, BETWEEN, IN".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn expect_cmp_op(&mut self, ctx: &str) -> Result<CmpOp, HqlError> {
        let tok = self.bump();
        match tok.kind {
            TokKind::Eq | TokKind::Colon => Ok(CmpOp::Eq),
            TokKind::Neq => Ok(CmpOp::Neq),
            TokKind::Gt => Ok(CmpOp::Gt),
            TokKind::Ge => Ok(CmpOp::Ge),
            TokKind::Lt => Ok(CmpOp::Lt),
            TokKind::Le => Ok(CmpOp::Le),
            _ => Err(HqlError {
                kind: HqlErrorKind::InvalidOperator,
                message: format!("expected comparison operator for `{ctx}`"),
                span: tok.span,
                found: Some(format!("{:?}", tok.kind)),
                expected: vec!["=, !=, >=, <=, >, <".to_string()],
                did_you_mean: None,
            }),
        }
    }

    fn parse_optional_bool_rhs(&mut self) -> Result<bool, HqlError> {
        if self.eat_tok(&TokKind::Eq) || self.eat_tok(&TokKind::Colon) {
            let (raw, span) = self.expect_string("boolean literal")?;
            match raw.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Ok(true),
                "false" | "0" | "no" => Ok(false),
                _ => Err(HqlError {
                    kind: HqlErrorKind::InvalidValue,
                    message: format!("expected `true` or `false`, found `{raw}`"),
                    span,
                    found: Some(raw),
                    expected: vec!["true".to_string(), "false".to_string()],
                    did_you_mean: None,
                }),
            }
        } else if self.eat_tok(&TokKind::Neq) {
            let (raw, span) = self.expect_string("boolean literal")?;
            match raw.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => Ok(false),
                "false" | "0" | "no" => Ok(true),
                _ => Err(HqlError {
                    kind: HqlErrorKind::InvalidValue,
                    message: format!("expected `true` or `false`, found `{raw}`"),
                    span,
                    found: Some(raw),
                    expected: vec!["true".to_string(), "false".to_string()],
                    did_you_mean: None,
                }),
            }
        } else {
            // Bare flag identifier (`has_table`) means `= true`
            Ok(true)
        }
    }

    fn parse_bool_flag(&mut self, flag_bit: u32) -> Result<CorpusHqlExpr, HqlError> {
        let expected = self.parse_optional_bool_rhs()?;
        Ok(CorpusHqlExpr::BoolFlag { flag_bit, expected })
    }

    fn parse_numeric_meta(&mut self, field: NumericMetaField) -> Result<CorpusHqlExpr, HqlError> {
        let op = self.expect_cmp_op(field.as_str())?;
        let (value, _) = self.expect_u32(field.as_str())?;
        Ok(CorpusHqlExpr::NumericMeta { field, op, value })
    }
}

// ============================================================================
// 5. Parallel / WASM-Safe Shard Execution Dispatcher
// ============================================================================

/// Dispatches `worker` across all `shards` using `std::thread::scope` natively
/// when `allow_parallel && shards.len() > 1`, or sequentially on `wasm32`.
fn execute_across_shards<T, F>(
    shards: &[IndexShard],
    allow_parallel: bool,
    worker: F,
) -> (Vec<T>, ShardExecMode)
where
    T: Send,
    F: Fn(&IndexShard) -> T + Sync,
{
    #[cfg(not(target_arch = "wasm32"))]
    {
        if allow_parallel && shards.len() > 1 {
            let results: Vec<T> = std::thread::scope(|scope| {
                let handles: Vec<_> = shards
                    .iter()
                    .map(|shard| {
                        let f = &worker;
                        scope.spawn(move || f(shard))
                    })
                    .collect();
                handles.into_iter().filter_map(|h| h.join().ok()).collect()
            });
            return (results, ShardExecMode::ParallelThreadScope);
        }
        let results = shards.iter().map(worker).collect();
        let mode = if shards.len() <= 1 {
            ShardExecMode::SequentialSingleShard
        } else {
            ShardExecMode::SequentialForced
        };
        (results, mode)
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = allow_parallel;
        let results = shards.iter().map(worker).collect();
        (results, ShardExecMode::SequentialWasm)
    }
}

fn predicted_exec_mode(shard_count: usize, allow_parallel: bool) -> ShardExecMode {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if allow_parallel && shard_count > 1 {
            ShardExecMode::ParallelThreadScope
        } else if shard_count <= 1 {
            ShardExecMode::SequentialSingleShard
        } else {
            ShardExecMode::SequentialForced
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (shard_count, allow_parallel);
        ShardExecMode::SequentialWasm
    }
}

// ============================================================================
// 6. Structured `CorpusSearchRequest` Execution Engine
// ============================================================================

/// Parses inline quoted phrases (`"공공 기관"~3`, `"공공 기관"`) out of a free-text query string,
/// returning `(remaining_terms_text, extracted_phrases)`.
fn split_inline_phrases(raw: &str) -> (String, Vec<(String, u32)>) {
    let mut rest = String::with_capacity(raw.len());
    let mut phrases = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    let mut i = 0usize;

    while i < n {
        if chars[i] == '"' {
            let mut j = i + 1;
            let mut buf = String::new();
            while j < n && chars[j] != '"' {
                buf.push(chars[j]);
                j += 1;
            }
            if j < n && chars[j] == '"' {
                j += 1;
                let mut slop = 0u32;
                if j < n && chars[j] == '~' {
                    j += 1;
                    let mut digits = String::new();
                    while j < n && chars[j].is_ascii_digit() {
                        digits.push(chars[j]);
                        j += 1;
                    }
                    if let Ok(v) = digits.parse::<u32>() {
                        slop = v;
                    }
                }
                let trimmed = buf.trim();
                if !trimmed.is_empty() {
                    phrases.push((trimmed.to_string(), slop));
                }
                i = j;
                rest.push(' ');
                continue;
            }
        }
        rest.push(chars[i]);
        i += 1;
    }

    (rest, phrases)
}

/// Executes a structured [`CorpusSearchRequest`] against `corpus` with Roaring facet
/// pushdown, global BM25F IDF, Block-Max WAND early termination, parallel shard
/// dispatch, O(popcount) facet aggregations, and lazy 2-sentence `<mark>` snippets.
pub fn execute_search_request(
    corpus: &CorpusIndex,
    req: &CorpusSearchRequest,
) -> CorpusSearchResponse {
    let shards = corpus.sharded_index().shards();
    let shard_count = shards.len();
    let bm25f_cfg = req
        .bm25f_override
        .as_ref()
        .unwrap_or(&corpus.config().bm25f);
    let use_wand = req
        .use_block_max_wand
        .unwrap_or(corpus.config().use_block_max_wand);

    // 1. Push down facet predicates directly onto Roaring bitmaps
    let facet_mask: Option<RoaringBitSet> = if req.facets.is_empty() {
        None
    } else {
        let m = corpus.facet_index().evaluate_filter(&req.facets);
        if m.is_empty() {
            return CorpusSearchResponse {
                total_hits: 0,
                hits: Vec::new(),
                facets: req.include_facets.then(FacetAggregations::default),
                wand_stats: Bm25fWandStats::default(),
                shards_queried: shard_count,
                exec_mode: predicted_exec_mode(shard_count, corpus.config().parallel_shards),
            };
        }
        Some(m)
    };

    // 2. Decompose query into stemmed terms, phrases, Choseong patterns, and fuzzy expansions
    let (free_text, mut phrases) = split_inline_phrases(&req.query);
    if let Some((ref p, slop)) = req.phrase
        && !p.trim().is_empty()
    {
        phrases.push((p.clone(), slop));
    }

    let mut term_keys: Vec<(String, f64, bool)> = Vec::new(); // (key, weight, is_choseong)
    let mut highlight_query = HighlightQuery {
        field_filter: req.field_filter,
        ..HighlightQuery::default()
    };

    // Analyze free-text terms (supporting automatic Hangul Choseong detection!)
    for (raw_tok, _, _) in
        crate::document_core::query_opt::ext::korean_analyzer::KoreanAnalyzer::split_surface_tokens(
            &free_text,
        )
    {
        if is_choseong_only(raw_tok) {
            let pure: String = extract_hangul_choseong(raw_tok)
                .chars()
                .filter(|&c| is_choseong_char(c))
                .collect();
            if !pure.is_empty() {
                highlight_query.choseong_patterns.push(pure.clone());
                for key in collect_corpus_choseong_keys(corpus, &pure) {
                    let w = if key == pure { 1.0 } else { 0.85 };
                    term_keys.push((key, w, true));
                }
            }
        } else {
            let (stem, _) = corpus.analyzer().stem_word(raw_tok);
            if !stem.is_empty() {
                highlight_query.terms.push(stem.clone());
                term_keys.push((stem, 1.0, false));
            }
        }
    }

    // Explicit Choseong predicate
    if let Some(ref cho_raw) = req.choseong {
        let pure: String = extract_hangul_choseong(cho_raw)
            .chars()
            .filter(|&c| is_choseong_char(c))
            .collect();
        if !pure.is_empty() {
            highlight_query.choseong_patterns.push(pure.clone());
            for key in collect_corpus_choseong_keys(corpus, &pure) {
                let w = if key == pure { 1.0 } else { 0.85 };
                term_keys.push((key, w, true));
            }
        }
    }

    // Explicit Fuzzy predicate (Jamo BK-Tree expansion)
    if let Some((ref fterm, max_dist)) = req.fuzzy {
        let max_d = max_dist.clamp(1, 3);
        highlight_query.fuzzy_terms.push((fterm.clone(), max_d));
        let suggestions = corpus.sharded_index().fuzzy_suggest(fterm, max_d, 16);
        for s in suggestions {
            let w = if s.distance == 0 {
                1.0
            } else {
                (0.85 / (s.distance as f64)).max(0.35)
            };
            term_keys.push((s.term, w, false));
        }
    }

    // Phrase terms (for positional verification AND BM25F scoring)
    let mut parsed_phrases: Vec<(Vec<String>, u32)> = Vec::new();
    for (p_text, slop) in &phrases {
        let stems = corpus.analyzer().tokenize_stems(p_text);
        if !stems.is_empty() {
            for s in &stems {
                highlight_query.phrase_terms.push(s.clone());
                term_keys.push((s.clone(), 1.2, false));
            }
            parsed_phrases.push((stems, *slop));
        }
    }

    let has_text_query = !free_text.trim().is_empty()
        || !phrases.is_empty()
        || req.choseong.is_some()
        || req.fuzzy.is_some();

    // Pure metadata/facet query (no full-text predicates at all)
    if !has_text_query {
        let matched = facet_mask.unwrap_or_else(|| corpus.facet_index().all_live().clone());
        return finalize_pure_metadata_response(corpus, req, &matched, &highlight_query);
    }

    // Deduplicate weighted query terms (keeping maximum query weight per `(key, is_choseong)`)
    let deduped_terms = dedup_weighted_terms(corpus, term_keys);
    if deduped_terms.0.is_empty() {
        return CorpusSearchResponse {
            total_hits: 0,
            hits: Vec::new(),
            facets: req.include_facets.then(FacetAggregations::default),
            wand_stats: Bm25fWandStats::default(),
            shards_queried: shard_count,
            exec_mode: predicted_exec_mode(shard_count, corpus.config().parallel_shards),
        };
    }

    let (weighted_terms, global_stats) = deduped_terms;
    let need_k = req.offset.saturating_add(req.limit).max(1);
    let order_is_bm25 =
        req.order_by.field == CorpusOrderField::Bm25f && req.order_by.direction == HqlSortDir::Desc;

    // 3. Parallel shard execution: verify phrase constraints, run Block-Max WAND / exhaustive BM25F
    let (shard_outputs, exec_mode) =
        execute_across_shards(shards, corpus.config().parallel_shards, |shard| {
            let mut local_mask: Option<RoaringBitSet> =
                facet_mask.as_ref().map(|m| m.and(shard.live_docs()));

            // Apply positional phrase & proximity verification on Roaring intersection candidates
            if !parsed_phrases.is_empty() {
                let mut phrase_docs = local_mask
                    .clone()
                    .unwrap_or_else(|| shard.live_docs().clone());
                for (p_terms, slop) in &parsed_phrases {
                    // Intersect Roaring bitmaps of all phrase terms first (fast!)
                    let mut cand = phrase_docs.clone();
                    for t in p_terms {
                        if let Some(pl) = shard.get_term_posting(t) {
                            cand.and_assign(&pl.doc_bitmap);
                        } else {
                            cand = RoaringBitSet::new();
                            break;
                        }
                    }
                    let mut verified = RoaringBitSet::new();
                    for doc_id in cand.iter() {
                        if shard.verify_phrase_for_doc(doc_id, p_terms, *slop, req.field_filter) {
                            verified.insert(doc_id);
                        }
                    }
                    phrase_docs = verified;
                    if phrase_docs.is_empty() {
                        break;
                    }
                }
                local_mask = Some(phrase_docs);
            }

            let matched_bm =
                matched_docs_bitmap_for_shard(shard, &weighted_terms, local_mask.as_ref());
            if matched_bm.is_empty() {
                return (Vec::new(), matched_bm, Bm25fWandStats::default());
            }

            if order_is_bm25 && use_wand {
                let exec =
                    BlockMaxWandExecutor::new(shard, &global_stats, bm25f_cfg, req.field_filter);
                let (scored, w_stats) = exec.top_k(&weighted_terms, need_k, local_mask.as_ref());
                (scored, matched_bm, w_stats)
            } else {
                let scored = exhaustive_bm25f_shard(
                    shard,
                    &weighted_terms,
                    &global_stats,
                    bm25f_cfg,
                    req.field_filter,
                    local_mask.as_ref(),
                );
                let w_stats = Bm25fWandStats {
                    docs_scored: scored.len() as u64,
                    ..Bm25fWandStats::default()
                };
                (scored, matched_bm, w_stats)
            }
        });

    // 4. Deterministic coordinator merge across shards
    let mut merged_scores: Vec<Bm25fDocScore> = Vec::new();
    let mut all_matched_docs = RoaringBitSet::new();
    let mut total_wand_stats = Bm25fWandStats::default();

    for (scores, matched_bm, w_stats) in shard_outputs {
        merged_scores.extend(scores);
        all_matched_docs.or_assign(&matched_bm);
        total_wand_stats.merge_from(&w_stats);
    }

    let total_hits = all_matched_docs.cardinality();
    let facets = req
        .include_facets
        .then(|| corpus.facet_index().compute_facets(&all_matched_docs));

    sort_scored_hits(corpus, &mut merged_scores, req.order_by, bm25f_cfg);

    let hits = materialize_top_hits(
        corpus,
        &merged_scores,
        req.offset,
        req.limit,
        req.include_snippets,
        &highlight_query,
    );

    CorpusSearchResponse {
        total_hits,
        hits,
        facets,
        wand_stats: total_wand_stats,
        shards_queried: shard_count,
        exec_mode,
    }
}

fn collect_corpus_choseong_keys(corpus: &CorpusIndex, pure_cho: &str) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    for shard in corpus.sharded_index().shards() {
        for k in shard.matching_choseong_keys(pure_cho) {
            set.insert(k);
        }
    }
    let mut out: Vec<String> = set.into_iter().collect();
    out.sort();
    out
}

fn dedup_weighted_terms(
    corpus: &CorpusIndex,
    raw: Vec<(String, f64, bool)>,
) -> (Vec<WeightedQueryTerm>, GlobalCorpusStats) {
    let mut merged: HashMap<(String, bool), f64> = HashMap::new();
    for (key, weight, is_cho) in raw {
        if key.is_empty() || weight <= 0.0 {
            continue;
        }
        merged
            .entry((key, is_cho))
            .and_modify(|w| {
                if weight > *w {
                    *w = weight;
                }
            })
            .or_insert(weight);
    }

    let mut normal_terms = Vec::new();
    let mut cho_terms = Vec::new();
    for (k, is_cho) in merged.keys() {
        if *is_cho {
            cho_terms.push(k.clone());
        } else {
            normal_terms.push(k.clone());
        }
    }

    let global_stats =
        GlobalCorpusStats::collect(corpus.sharded_index(), &normal_terms, &cho_terms);

    let mut weighted: Vec<WeightedQueryTerm> = merged
        .into_iter()
        .filter_map(|((key, is_choseong), weight)| {
            let idf = if is_choseong {
                global_stats.choseong_idf(&key)
            } else {
                global_stats.term_idf(&key)
            };
            (idf > 0.0).then_some(WeightedQueryTerm {
                key,
                weight,
                idf,
                is_choseong,
            })
        })
        .collect();
    weighted.sort_by(|a, b| {
        a.key
            .cmp(&b.key)
            .then_with(|| a.is_choseong.cmp(&b.is_choseong))
    });
    (weighted, global_stats)
}

fn finalize_pure_metadata_response(
    corpus: &CorpusIndex,
    req: &CorpusSearchRequest,
    matched: &RoaringBitSet,
    highlight_query: &HighlightQuery,
) -> CorpusSearchResponse {
    let total_hits = matched.cardinality();
    let facets = req
        .include_facets
        .then(|| corpus.facet_index().compute_facets(matched));
    let mut scored: Vec<Bm25fDocScore> = matched
        .iter()
        .filter_map(|id| {
            let meta = corpus.get_meta(CorpusDocId(id))?;
            Some(Bm25fDocScore {
                doc_id: CorpusDocId(id),
                score: 1.0,
                field_scores: [0.0; FIELD_COUNT],
                date_yyyymmdd: meta.date_yyyymmdd,
                page_count: meta.page_count,
                matched_terms: Vec::new(),
            })
        })
        .collect();

    let bm25f_cfg = req
        .bm25f_override
        .as_ref()
        .unwrap_or(&corpus.config().bm25f);
    sort_scored_hits(corpus, &mut scored, req.order_by, bm25f_cfg);

    let hits = materialize_top_hits(
        corpus,
        &scored,
        req.offset,
        req.limit,
        req.include_snippets,
        highlight_query,
    );

    CorpusSearchResponse {
        total_hits,
        hits,
        facets,
        wand_stats: Bm25fWandStats::default(),
        shards_queried: corpus.sharded_index().shard_count(),
        exec_mode: predicted_exec_mode(
            corpus.sharded_index().shard_count(),
            corpus.config().parallel_shards,
        ),
    }
}

fn sort_scored_hits(
    corpus: &CorpusIndex,
    hits: &mut [Bm25fDocScore],
    order_by: CorpusOrderBy,
    bm25f_cfg: &Bm25fConfig,
) {
    hits.sort_by(|a, b| {
        let base = match order_by.field {
            CorpusOrderField::Bm25f => compare_scored_best_first(a, b, bm25f_cfg.tie_breaker),
            CorpusOrderField::Date => a
                .date_yyyymmdd
                .cmp(&b.date_yyyymmdd)
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| a.doc_id.cmp(&b.doc_id)),
            CorpusOrderField::PageCount => a
                .page_count
                .cmp(&b.page_count)
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| a.doc_id.cmp(&b.doc_id)),
            CorpusOrderField::DocId => a.doc_id.cmp(&b.doc_id),
            CorpusOrderField::Title => {
                let ta = corpus.get_meta(a.doc_id).map_or("", |m| m.title.as_str());
                let tb = corpus.get_meta(b.doc_id).map_or("", |m| m.title.as_str());
                ta.cmp(tb).then_with(|| a.doc_id.cmp(&b.doc_id))
            }
        };
        match (order_by.field, order_by.direction) {
            // `compare_scored_best_first` is already Desc; reverse only on explicit Asc
            (CorpusOrderField::Bm25f, HqlSortDir::Desc) => base,
            (CorpusOrderField::Bm25f, HqlSortDir::Asc) => base.reverse(),
            (_, HqlSortDir::Asc) => base,
            (_, HqlSortDir::Desc) => base.reverse(),
        }
    });
}

fn materialize_top_hits(
    corpus: &CorpusIndex,
    sorted: &[Bm25fDocScore],
    offset: usize,
    limit: usize,
    include_snippets: bool,
    highlight_query: &HighlightQuery,
) -> Vec<CorpusSearchHit> {
    if offset >= sorted.len() || limit == 0 {
        return Vec::new();
    }
    let slice = &sorted[offset..sorted.len().min(offset.saturating_add(limit))];
    let highlighter = SnippetHighlighter::new(&corpus.config().snippet, corpus.analyzer());
    let mut out = Vec::with_capacity(slice.len());

    for s in slice {
        let Some(meta) = corpus.get_meta(s.doc_id).cloned() else {
            continue;
        };
        let snippet = if include_snippets {
            corpus
                .get_stored_text(s.doc_id)
                .and_then(|txt| highlighter.extract(txt, highlight_query))
        } else {
            None
        };
        out.push(CorpusSearchHit {
            doc_id: s.doc_id,
            score: s.score,
            meta,
            field_scores: s.field_scores,
            matched_terms: s.matched_terms.clone(),
            snippet,
        });
    }
    out
}

// ============================================================================
// 7. Cost-Based Federated HQL Planner & Executor (`CorpusQueryPlanner`)
// ============================================================================

/// Cost-based planner and parallel shard executor for federated multi-document HQL.
pub struct CorpusQueryPlanner<'a> {
    corpus: &'a CorpusIndex,
}

impl<'a> CorpusQueryPlanner<'a> {
    pub fn new(corpus: &'a CorpusIndex) -> Self {
        Self { corpus }
    }

    /// Generates a cost-based [`FederatedExplainPlan`] for `ast` without mutating state.
    pub fn explain(&self, ast: &CorpusHqlAst) -> FederatedExplainPlan {
        let live_docs = self.corpus.sharded_index().total_live_docs();
        let shard_count = self.corpus.sharded_index().shard_count();
        let exec_mode = predicted_exec_mode(shard_count, self.corpus.config().parallel_shards);

        let (pushdown_filter, residuals) = extract_conjunctive_facet_pushdown(&ast.predicate);
        let pushdown_predicates = pushdown_filter.active_predicate_count();
        let pushdown_rows = if pushdown_predicates > 0 {
            self.corpus
                .facet_index()
                .evaluate_filter(&pushdown_filter)
                .cardinality()
        } else {
            live_docs
        };
        let pushdown_sel = if live_docs == 0 {
            0.0
        } else {
            pushdown_rows as f64 / live_docs as f64
        };

        let strategy = classify_execution_strategy(
            &residuals,
            ast.order_by,
            self.corpus.config().use_block_max_wand,
        );

        let (leaf_node, est_rows_after_shards) =
            self.build_shard_plan_node(&residuals, strategy, pushdown_rows, pushdown_predicates);

        let shard_parallel_factor = match exec_mode {
            ShardExecMode::ParallelThreadScope => (shard_count as f64).max(1.0) * 0.75,
            _ => 1.0,
        };
        let fanout_cost =
            (leaf_node.estimated_cost / shard_parallel_factor) + (shard_count as f64 * 1.5);

        let mut children = Vec::new();
        if pushdown_predicates > 0 {
            children.push(FederatedExplainNode {
                operator: "RoaringFacetPushdown".to_string(),
                detail: format!("{pushdown_predicates} pushed predicate(s)"),
                estimated_rows: pushdown_rows,
                estimated_cost: (pushdown_predicates as f64) * 0.5,
                children: Vec::new(),
            });
        }
        children.push(leaf_node);

        let fanout_node = FederatedExplainNode {
            operator: match exec_mode {
                ShardExecMode::ParallelThreadScope => "ParallelShardFanout".to_string(),
                _ => "SequentialShardScan".to_string(),
            },
            detail: format!("shards={shard_count}, mode={}", exec_mode.as_str()),
            estimated_rows: est_rows_after_shards,
            estimated_cost: fanout_cost,
            children,
        };

        let mut current = fanout_node;
        if let Some(dim) = ast.group_by {
            let group_cost = current.estimated_cost + 1.0; // O(popcount) Roaring aggregation
            current = FederatedExplainNode {
                operator: "RoaringGroupBy".to_string(),
                detail: format!("GROUP BY {}", dim.as_str()),
                estimated_rows: current.estimated_rows,
                estimated_cost: group_cost,
                children: vec![current],
            };
        }

        let merge_rows = est_rows_after_shards.min(ast.limit.saturating_add(ast.offset) as u64);
        let merge_cost = current.estimated_cost
            + ((est_rows_after_shards as f64).max(1.0).log2() * 0.25)
            + (merge_rows as f64 * 0.1);
        let root = FederatedExplainNode {
            operator: "GlobalTopKMerge".to_string(),
            detail: format!(
                "ORDER BY {} {:?} LIMIT {} OFFSET {}",
                ast.order_by.field.as_str(),
                ast.order_by.direction,
                ast.limit,
                ast.offset
            ),
            estimated_rows: merge_rows,
            estimated_cost: merge_cost,
            children: vec![current],
        };

        FederatedExplainPlan {
            strategy,
            exec_mode,
            shard_count,
            total_live_docs: live_docs,
            facet_pushdown_predicates: pushdown_predicates,
            facet_pushdown_rows: pushdown_rows,
            facet_pushdown_selectivity: pushdown_sel,
            estimated_rows: merge_rows,
            estimated_cost: root.estimated_cost,
            root,
            actual_total_hits: None,
            actual_wand_stats: None,
        }
    }

    fn build_shard_plan_node(
        &self,
        residuals: &[CorpusHqlExpr],
        strategy: ExecutionStrategy,
        pushdown_rows: u64,
        pushdown_predicates: usize,
    ) -> (FederatedExplainNode, u64) {
        if residuals.is_empty() {
            return (
                FederatedExplainNode {
                    operator: "FacetBitmapScan".to_string(),
                    detail: format!("pushdown_predicates={pushdown_predicates}"),
                    estimated_rows: pushdown_rows,
                    estimated_cost: (pushdown_rows as f64) * 0.05 + 0.5,
                    children: Vec::new(),
                },
                pushdown_rows,
            );
        }

        let live = self.corpus.sharded_index().total_live_docs().max(1);
        let mut est_sel = 1.0f64;
        let mut details = Vec::new();
        for expr in residuals {
            let (desc, sel) = self.estimate_expr_selectivity(expr, live);
            details.push(desc);
            est_sel *= sel;
        }
        let est_rows = ((pushdown_rows as f64) * est_sel).ceil() as u64;
        let cost_per_row = match strategy {
            ExecutionStrategy::BlockMaxWandTopK => 0.18,
            ExecutionStrategy::ChoseongIndexScan => 0.25,
            ExecutionStrategy::PhraseProximityScan => 0.45,
            ExecutionStrategy::FuzzyBkTreeExpansion => 0.55,
            _ => 0.35,
        };
        let cost = (est_rows as f64) * cost_per_row + 1.0;

        (
            FederatedExplainNode {
                operator: strategy.as_str().to_string(),
                detail: details.join(" AND "),
                estimated_rows: est_rows,
                estimated_cost: cost,
                children: Vec::new(),
            },
            est_rows,
        )
    }

    fn estimate_expr_selectivity(&self, expr: &CorpusHqlExpr, live: u64) -> (String, f64) {
        match expr {
            CorpusHqlExpr::Contains { text, field } => {
                let stems = self.corpus.analyzer().tokenize_stems(text);
                let mut df_min = live;
                for s in &stems {
                    df_min = df_min.min(self.corpus.sharded_index().global_live_df(s));
                }
                let sel = (df_min as f64 / live as f64).clamp(0.01, 1.0);
                let scope = field.map_or("all", CorpusField::as_str);
                (format!("CONTAINS({scope}:{text:?})"), sel)
            }
            CorpusHqlExpr::Phrase { phrase, slop, .. } => {
                let stems = self.corpus.analyzer().tokenize_stems(phrase);
                let mut df_min = live;
                for s in &stems {
                    df_min = df_min.min(self.corpus.sharded_index().global_live_df(s));
                }
                let sel = ((df_min as f64 / live as f64) * 0.4).clamp(0.005, 1.0);
                (format!("PHRASE({phrase:?}~{slop})"), sel)
            }
            CorpusHqlExpr::Fuzzy { term, max_dist, .. } => {
                (format!("FUZZY({term:?}~{max_dist})"), 0.25)
            }
            CorpusHqlExpr::Choseong { pattern, .. } => {
                let keys = collect_corpus_choseong_keys(self.corpus, pattern);
                let df_sum: u64 = keys
                    .iter()
                    .map(|k| self.corpus.sharded_index().global_live_choseong_df(k))
                    .sum();
                let sel = (df_sum as f64 / live as f64).clamp(0.01, 1.0);
                (format!("CHOSEONG({pattern:?})"), sel)
            }
            CorpusHqlExpr::Or(items) => (format!("OR({} branches)", items.len()), 0.6),
            CorpusHqlExpr::Not(_) => ("NOT(...)".to_string(), 0.7),
            CorpusHqlExpr::NumericMeta { field, value, .. } => {
                (format!("{} ? {value}", field.as_str()), 0.4)
            }
            _ => ("ResidualPredicate".to_string(), 0.5),
        }
    }

    /// Executes a parsed [`CorpusHqlAst`] across all shards, computing BM25F scores
    /// (with Block-Max WAND when applicable), O(popcount) facet & `GROUP BY`
    /// aggregations, 2-sentence highlighted snippets, and optional `EXPLAIN` output.
    pub fn execute(&self, ast: &CorpusHqlAst) -> FederatedQueryResult {
        if ast.explain == HqlExplainMode::Explain {
            let plan = self.explain(ast);
            return FederatedQueryResult {
                ast: ast.clone(),
                response: CorpusSearchResponse {
                    shards_queried: self.corpus.sharded_index().shard_count(),
                    exec_mode: plan.exec_mode,
                    ..CorpusSearchResponse::default()
                },
                groups: Vec::new(),
                explain: Some(plan),
            };
        }

        let mut explain_plan =
            (ast.explain == HqlExplainMode::ExplainAnalyze).then(|| self.explain(ast));

        // 1. Push down top-level conjunctive facet predicates via Roaring bitmaps
        let (pushdown_filter, residuals) = extract_conjunctive_facet_pushdown(&ast.predicate);
        let pushdown_mask: Option<RoaringBitSet> = if pushdown_filter.is_empty() {
            None
        } else {
            Some(self.corpus.facet_index().evaluate_filter(&pushdown_filter))
        };

        if let Some(ref m) = pushdown_mask
            && m.is_empty()
        {
            if let Some(ref mut ep) = explain_plan {
                ep.actual_total_hits = Some(0);
                ep.actual_wand_stats = Some(Bm25fWandStats::default());
            }
            return FederatedQueryResult {
                ast: ast.clone(),
                response: CorpusSearchResponse {
                    total_hits: 0,
                    hits: Vec::new(),
                    facets: Some(FacetAggregations::default()),
                    wand_stats: Bm25fWandStats::default(),
                    shards_queried: self.corpus.sharded_index().shard_count(),
                    exec_mode: predicted_exec_mode(
                        self.corpus.sharded_index().shard_count(),
                        self.corpus.config().parallel_shards,
                    ),
                },
                groups: Vec::new(),
                explain: explain_plan,
            };
        }

        // 2. Collect scoring terms & highlight descriptors from all positive text predicates in AST
        let mut raw_terms: Vec<(String, f64, bool)> = Vec::new();
        let mut highlight_query = HighlightQuery::default();
        collect_scoring_terms_from_expr(
            self.corpus,
            &ast.predicate,
            &mut raw_terms,
            &mut highlight_query,
        );
        let (weighted_terms, global_stats) = dedup_weighted_terms(self.corpus, raw_terms);

        let bm25f_cfg = &self.corpus.config().bm25f;
        let shards = self.corpus.sharded_index().shards();
        let need_k = ast.offset.saturating_add(ast.limit).max(1);
        let can_use_wand = self.corpus.config().use_block_max_wand
            && ast.order_by.field == CorpusOrderField::Bm25f
            && ast.order_by.direction == HqlSortDir::Desc
            && !weighted_terms.is_empty();

        // Determine if there is a single uniform field filter across all text predicates
        let uniform_field = extract_uniform_field_filter(&residuals);

        // 3. Parallel shard evaluation of full residual boolean AST + BM25F scoring
        let (shard_outputs, exec_mode) =
            execute_across_shards(shards, self.corpus.config().parallel_shards, |shard| {
                let base_live = match &pushdown_mask {
                    Some(m) => m.and(shard.live_docs()),
                    None => shard.live_docs().clone(),
                };
                if base_live.is_empty() {
                    return (Vec::new(), base_live, Bm25fWandStats::default());
                }

                // Evaluate every residual predicate accurately on this shard's Roaring bitmap
                let mut matched = base_live;
                for res_expr in &residuals {
                    let sub = eval_expr_on_shard(self.corpus, shard, res_expr, &matched);
                    matched.and_assign(&sub);
                    if matched.is_empty() {
                        return (Vec::new(), matched, Bm25fWandStats::default());
                    }
                }

                if weighted_terms.is_empty() {
                    // Pure metadata / facet / negation query: uniform score 1.0
                    let scored: Vec<Bm25fDocScore> = matched
                        .iter()
                        .filter_map(|id| {
                            let meta = shard.get_meta(CorpusDocId(id))?;
                            Some(Bm25fDocScore {
                                doc_id: CorpusDocId(id),
                                score: 1.0,
                                field_scores: [0.0; FIELD_COUNT],
                                date_yyyymmdd: meta.date_yyyymmdd,
                                page_count: meta.page_count,
                                matched_terms: Vec::new(),
                            })
                        })
                        .collect();
                    return (scored, matched, Bm25fWandStats::default());
                }

                if can_use_wand {
                    let exec =
                        BlockMaxWandExecutor::new(shard, &global_stats, bm25f_cfg, uniform_field);
                    let (mut scored, w_stats) = exec.top_k(&weighted_terms, need_k, Some(&matched));
                    // If a disjunctive OR matched a pure-facet doc with 0 text score, include it with score 0.0
                    if scored.len() < need_k && (scored.len() as u64) < matched.cardinality() {
                        let scored_ids: HashSet<u32> = scored.iter().map(|s| s.doc_id.0).collect();
                        for id in matched.iter() {
                            if !scored_ids.contains(&id)
                                && let Some(meta) = shard.get_meta(CorpusDocId(id))
                            {
                                scored.push(Bm25fDocScore {
                                    doc_id: CorpusDocId(id),
                                    score: 0.0,
                                    field_scores: [0.0; FIELD_COUNT],
                                    date_yyyymmdd: meta.date_yyyymmdd,
                                    page_count: meta.page_count,
                                    matched_terms: Vec::new(),
                                });
                            }
                        }
                    }
                    (scored, matched, w_stats)
                } else {
                    let mut scored = exhaustive_bm25f_shard(
                        shard,
                        &weighted_terms,
                        &global_stats,
                        bm25f_cfg,
                        uniform_field,
                        Some(&matched),
                    );
                    if (scored.len() as u64) < matched.cardinality() {
                        let scored_ids: HashSet<u32> = scored.iter().map(|s| s.doc_id.0).collect();
                        for id in matched.iter() {
                            if !scored_ids.contains(&id)
                                && let Some(meta) = shard.get_meta(CorpusDocId(id))
                            {
                                scored.push(Bm25fDocScore {
                                    doc_id: CorpusDocId(id),
                                    score: 0.0,
                                    field_scores: [0.0; FIELD_COUNT],
                                    date_yyyymmdd: meta.date_yyyymmdd,
                                    page_count: meta.page_count,
                                    matched_terms: Vec::new(),
                                });
                            }
                        }
                    }
                    let w_stats = Bm25fWandStats {
                        docs_scored: scored.len() as u64,
                        ..Bm25fWandStats::default()
                    };
                    (scored, matched, w_stats)
                }
            });

        // 4. Coordinator merge: union matched bitsets, merge Top-K, compute O(popcount) facets & GROUP BY
        let mut merged_scores: Vec<Bm25fDocScore> = Vec::new();
        let mut all_matched = RoaringBitSet::new();
        let mut total_wand = Bm25fWandStats::default();
        for (scores, bm, w) in shard_outputs {
            merged_scores.extend(scores);
            all_matched.or_assign(&bm);
            total_wand.merge_from(&w);
        }

        let total_hits = all_matched.cardinality();
        let facets = self.corpus.facet_index().compute_facets(&all_matched);
        let groups = match ast.group_by {
            Some(dim) => self
                .corpus
                .facet_index()
                .group_by(&all_matched, dim)
                .into_iter()
                .map(|FacetBucket { key, count }| FederatedGroupBucket {
                    dimension: dim,
                    key,
                    count,
                })
                .collect(),
            None => Vec::new(),
        };

        sort_scored_hits(self.corpus, &mut merged_scores, ast.order_by, bm25f_cfg);
        let hits = materialize_top_hits(
            self.corpus,
            &merged_scores,
            ast.offset,
            ast.limit,
            true,
            &highlight_query,
        );

        if let Some(ref mut ep) = explain_plan {
            ep.actual_total_hits = Some(total_hits);
            ep.actual_wand_stats = Some(total_wand);
        }

        FederatedQueryResult {
            ast: ast.clone(),
            response: CorpusSearchResponse {
                total_hits,
                hits,
                facets: Some(facets),
                wand_stats: total_wand,
                shards_queried: shards.len(),
                exec_mode,
            },
            groups,
            explain: explain_plan,
        }
    }
}

/// Convenience entry point: parses and executes a federated corpus HQL query string.
pub fn execute_corpus_hql(
    corpus: &CorpusIndex,
    hql: &str,
) -> Result<FederatedQueryResult, HqlError> {
    let ast = parse_corpus_hql(hql)?;
    let planner = CorpusQueryPlanner::new(corpus);
    Ok(planner.execute(&ast))
}

// ============================================================================
// 8. Pushdown Decomposition & Per-Shard Boolean AST Evaluator
// ============================================================================

/// Splits a top-level conjunctive expression into a pushed-down [`FacetFilter`]
/// and any residual expressions that must be evaluated per shard.
fn extract_conjunctive_facet_pushdown(expr: &CorpusHqlExpr) -> (FacetFilter, Vec<CorpusHqlExpr>) {
    let mut filter = FacetFilter::default();
    let mut residuals = Vec::new();
    let mut flat = Vec::new();
    flatten_and(expr, &mut flat);

    for item in flat {
        match item {
            CorpusHqlExpr::MatchAll => {}
            CorpusHqlExpr::FormatIn {
                ref formats,
                negated: false,
            } if filter.formats.is_empty() => {
                filter.formats = formats.clone();
            }
            CorpusHqlExpr::AuthorIn {
                ref authors,
                negated: false,
            } if filter.authors.is_empty() => {
                filter.authors = authors.clone();
            }
            CorpusHqlExpr::DateRange {
                min_yyyymmdd,
                max_yyyymmdd,
            } => {
                filter.date_range = Some(match filter.date_range {
                    Some((lo, hi)) => (lo.max(min_yyyymmdd), hi.min(max_yyyymmdd)),
                    None => (min_yyyymmdd, max_yyyymmdd),
                });
            }
            CorpusHqlExpr::PageRange {
                min_pages,
                max_pages,
            } => {
                filter.page_range = Some(match filter.page_range {
                    Some((lo, hi)) => (lo.max(min_pages), hi.min(max_pages)),
                    None => (min_pages, max_pages),
                });
            }
            CorpusHqlExpr::BoolFlag { flag_bit, expected } => {
                if expected {
                    filter.required_flags_mask |= flag_bit;
                } else {
                    filter.excluded_flags_mask |= flag_bit;
                }
            }
            CorpusHqlExpr::HasMacroOrThreat(v) if filter.has_macro_or_threat.is_none() => {
                filter.has_macro_or_threat = Some(v);
            }
            other => residuals.push(other),
        }
    }

    (filter, residuals)
}

fn flatten_and(expr: &CorpusHqlExpr, out: &mut Vec<CorpusHqlExpr>) {
    match expr {
        CorpusHqlExpr::And(items) => {
            for item in items {
                flatten_and(item, out);
            }
        }
        other => out.push(other.clone()),
    }
}

fn classify_execution_strategy(
    residuals: &[CorpusHqlExpr],
    order_by: CorpusOrderBy,
    use_wand: bool,
) -> ExecutionStrategy {
    if residuals.is_empty() {
        return ExecutionStrategy::FacetBitmapScan;
    }
    let has_phrase = residuals
        .iter()
        .any(|e| matches!(e, CorpusHqlExpr::Phrase { .. }));
    let has_fuzzy = residuals
        .iter()
        .any(|e| matches!(e, CorpusHqlExpr::Fuzzy { .. }));
    let has_choseong = residuals
        .iter()
        .any(|e| matches!(e, CorpusHqlExpr::Choseong { .. }));
    let has_boolean_complex = residuals
        .iter()
        .any(|e| matches!(e, CorpusHqlExpr::Or(_) | CorpusHqlExpr::Not(_)));

    if has_phrase {
        ExecutionStrategy::PhraseProximityScan
    } else if has_fuzzy {
        ExecutionStrategy::FuzzyBkTreeExpansion
    } else if has_choseong && residuals.len() == 1 {
        ExecutionStrategy::ChoseongIndexScan
    } else if has_boolean_complex {
        ExecutionStrategy::CompositeBooleanPlan
    } else if use_wand
        && order_by.field == CorpusOrderField::Bm25f
        && order_by.direction == HqlSortDir::Desc
    {
        ExecutionStrategy::BlockMaxWandTopK
    } else {
        ExecutionStrategy::ExhaustiveBm25fScan
    }
}

fn extract_uniform_field_filter(residuals: &[CorpusHqlExpr]) -> Option<CorpusField> {
    let mut found: Option<Option<CorpusField>> = None;
    for expr in residuals {
        let f = match expr {
            CorpusHqlExpr::Contains { field, .. }
            | CorpusHqlExpr::Phrase { field, .. }
            | CorpusHqlExpr::Fuzzy { field, .. }
            | CorpusHqlExpr::Choseong { field, .. } => *field,
            _ => continue,
        };
        match found {
            None => found = Some(f),
            Some(prev) if prev == f => {}
            Some(_) => return None,
        }
    }
    found.flatten()
}

fn collect_scoring_terms_from_expr(
    corpus: &CorpusIndex,
    expr: &CorpusHqlExpr,
    out: &mut Vec<(String, f64, bool)>,
    hl: &mut HighlightQuery,
) {
    match expr {
        CorpusHqlExpr::And(items) | CorpusHqlExpr::Or(items) => {
            for item in items {
                collect_scoring_terms_from_expr(corpus, item, out, hl);
            }
        }
        CorpusHqlExpr::Not(_) => {
            // Do not collect negated terms as positive scoring signals
        }
        CorpusHqlExpr::Contains { text, .. } => {
            for (raw_tok, _, _) in
                crate::document_core::query_opt::ext::korean_analyzer::KoreanAnalyzer::split_surface_tokens(
                    text,
                )
            {
                if is_choseong_only(raw_tok) {
                    let pure: String = extract_hangul_choseong(raw_tok)
                        .chars()
                        .filter(|&c| is_choseong_char(c))
                        .collect();
                    if !pure.is_empty() {
                        hl.choseong_patterns.push(pure.clone());
                        for key in collect_corpus_choseong_keys(corpus, &pure) {
                            out.push((key, 1.0, true));
                        }
                    }
                } else {
                    let (stem, _) = corpus.analyzer().stem_word(raw_tok);
                    if !stem.is_empty() {
                        hl.terms.push(stem.clone());
                        out.push((stem, 1.0, false));
                    }
                }
            }
        }
        CorpusHqlExpr::Phrase { phrase, .. } => {
            let stems = corpus.analyzer().tokenize_stems(phrase);
            for s in stems {
                hl.phrase_terms.push(s.clone());
                out.push((s, 1.25, false));
            }
        }
        CorpusHqlExpr::Fuzzy { term, max_dist, .. } => {
            hl.fuzzy_terms.push((term.clone(), *max_dist));
            for m in corpus.sharded_index().fuzzy_suggest(term, *max_dist, 16) {
                let w = if m.distance == 0 {
                    1.0
                } else {
                    (0.85 / m.distance as f64).max(0.35)
                };
                out.push((m.term, w, false));
            }
        }
        CorpusHqlExpr::Choseong { pattern, .. } => {
            let pure: String = extract_hangul_choseong(pattern)
                .chars()
                .filter(|&c| is_choseong_char(c))
                .collect();
            if !pure.is_empty() {
                hl.choseong_patterns.push(pure.clone());
                for key in collect_corpus_choseong_keys(corpus, &pure) {
                    let w = if key == pure { 1.0 } else { 0.85 };
                    out.push((key, w, true));
                }
            }
        }
        _ => {}
    }
}

/// Evaluates any [`CorpusHqlExpr`] node on a single [`IndexShard`] restricted to
/// the candidate universe `universe` (which is already a subset of `shard.live_docs()`).
fn eval_expr_on_shard(
    corpus: &CorpusIndex,
    shard: &IndexShard,
    expr: &CorpusHqlExpr,
    universe: &RoaringBitSet,
) -> RoaringBitSet {
    if universe.is_empty() {
        return RoaringBitSet::new();
    }
    match expr {
        CorpusHqlExpr::MatchAll => universe.clone(),
        CorpusHqlExpr::And(items) => {
            let mut acc = universe.clone();
            for item in items {
                acc = eval_expr_on_shard(corpus, shard, item, &acc);
                if acc.is_empty() {
                    break;
                }
            }
            acc
        }
        CorpusHqlExpr::Or(items) => {
            let mut acc = RoaringBitSet::new();
            for item in items {
                let sub = eval_expr_on_shard(corpus, shard, item, universe);
                acc.or_assign(&sub);
            }
            acc
        }
        CorpusHqlExpr::Not(inner) => {
            let sub = eval_expr_on_shard(corpus, shard, inner, universe);
            universe.and_not(&sub)
        }
        CorpusHqlExpr::Contains { text, field } => {
            let tokens = crate::document_core::query_opt::ext::korean_analyzer::KoreanAnalyzer::split_surface_tokens(text);
            if tokens.is_empty() {
                return RoaringBitSet::new();
            }
            // All terms in CONTAINS("a b") must match (conjunctive term semantics)
            let mut acc = universe.clone();
            for (raw_tok, _, _) in tokens {
                let mut term_hits = RoaringBitSet::new();
                if is_choseong_only(raw_tok) {
                    for key in shard.matching_choseong_keys(raw_tok) {
                        if let Some(pl) = shard.get_choseong_posting(&key) {
                            term_hits.or_assign(&pl.doc_bitmap);
                        }
                    }
                } else {
                    let (stem, _) = corpus.analyzer().stem_word(raw_tok);
                    if let Some(pl) = shard.get_term_posting(&stem) {
                        if let Some(target_field) = field {
                            for doc_id in pl.doc_bitmap.and(&acc).iter() {
                                if let Some(pos) = pl.positions_for_doc(doc_id)
                                    && pos.iter().any(|&p| {
                                        crate::document_core::query_opt::corpus::sharded_index::unpack_field_pos(p).0
                                            == *target_field
                                    })
                                {
                                    term_hits.insert(doc_id);
                                }
                            }
                        } else {
                            term_hits.or_assign(&pl.doc_bitmap);
                        }
                    }
                }
                acc.and_assign(&term_hits);
                if acc.is_empty() {
                    break;
                }
            }
            acc
        }
        CorpusHqlExpr::Phrase {
            phrase,
            slop,
            field,
        } => {
            let stems = corpus.analyzer().tokenize_stems(phrase);
            if stems.is_empty() {
                return RoaringBitSet::new();
            }
            let mut cand = universe.clone();
            for t in &stems {
                if let Some(pl) = shard.get_term_posting(t) {
                    cand.and_assign(&pl.doc_bitmap);
                } else {
                    return RoaringBitSet::new();
                }
            }
            let mut verified = RoaringBitSet::new();
            for doc_id in cand.iter() {
                if shard.verify_phrase_for_doc(doc_id, &stems, *slop, *field) {
                    verified.insert(doc_id);
                }
            }
            verified
        }
        CorpusHqlExpr::Fuzzy {
            term,
            max_dist,
            field,
        } => {
            let matches = shard.bk_tree().search(term, *max_dist);
            let mut union = RoaringBitSet::new();
            for fm in matches {
                if let Some(pl) = shard.get_term_posting(&fm.term) {
                    if let Some(target_field) = field {
                        for doc_id in pl.doc_bitmap.and(universe).iter() {
                            if let Some(pos) = pl.positions_for_doc(doc_id)
                                && pos.iter().any(|&p| {
                                    crate::document_core::query_opt::corpus::sharded_index::unpack_field_pos(p).0
                                        == *target_field
                                })
                            {
                                union.insert(doc_id);
                            }
                        }
                    } else {
                        union.or_assign(&pl.doc_bitmap);
                    }
                }
            }
            union.and(universe)
        }
        CorpusHqlExpr::Choseong { pattern, field } => {
            let keys = shard.matching_choseong_keys(pattern);
            let mut union = RoaringBitSet::new();
            for k in keys {
                if let Some(pl) = shard.get_choseong_posting(&k) {
                    if let Some(target_field) = field {
                        for doc_id in pl.doc_bitmap.and(universe).iter() {
                            if let Some(pos) = pl.positions_for_doc(doc_id)
                                && pos.iter().any(|&p| {
                                    crate::document_core::query_opt::corpus::sharded_index::unpack_field_pos(p).0
                                        == *target_field
                                })
                            {
                                union.insert(doc_id);
                            }
                        }
                    } else {
                        union.or_assign(&pl.doc_bitmap);
                    }
                }
            }
            union.and(universe)
        }
        CorpusHqlExpr::FormatIn { formats, negated } => {
            let mut acc = RoaringBitSet::new();
            for &fmt in formats {
                if let Some(bs) = corpus.facet_index().format_bitmap(fmt) {
                    acc.or_assign(bs);
                }
            }
            if *negated {
                universe.and_not(&acc)
            } else {
                universe.and(&acc)
            }
        }
        CorpusHqlExpr::AuthorIn { authors, negated } => {
            let mut acc = RoaringBitSet::new();
            for a in authors {
                if let Some(bs) = corpus.facet_index().author_bitmap(a) {
                    acc.or_assign(bs);
                }
            }
            if *negated {
                universe.and_not(&acc)
            } else {
                universe.and(&acc)
            }
        }
        CorpusHqlExpr::DateRange {
            min_yyyymmdd,
            max_yyyymmdd,
        } => {
            let bs = corpus
                .facet_index()
                .date_range_bitmap(*min_yyyymmdd, *max_yyyymmdd);
            universe.and(&bs)
        }
        CorpusHqlExpr::PageRange {
            min_pages,
            max_pages,
        } => {
            let bs = corpus
                .facet_index()
                .page_range_bitmap(*min_pages, *max_pages);
            universe.and(&bs)
        }
        CorpusHqlExpr::BoolFlag { flag_bit, expected } => {
            let Some(bs) = corpus.facet_index().flag_bitmap(*flag_bit) else {
                return if *expected {
                    RoaringBitSet::new()
                } else {
                    universe.clone()
                };
            };
            if *expected {
                universe.and(bs)
            } else {
                universe.and_not(bs)
            }
        }
        CorpusHqlExpr::HasMacroOrThreat(expected) => {
            let f = FacetFilter::default().with_has_macro_or_threat(*expected);
            let bs = corpus.facet_index().evaluate_filter(&f);
            universe.and(&bs)
        }
        CorpusHqlExpr::NumericMeta { field, op, value } => {
            let mut out = RoaringBitSet::new();
            for doc_id in universe.iter() {
                let Some(meta) = shard.get_meta(CorpusDocId(doc_id)) else {
                    continue;
                };
                let lhs = match field {
                    NumericMetaField::ParaCount => meta.para_count,
                    NumericMetaField::TableCount => meta.table_count,
                    NumericMetaField::EqCount => meta.eq_count,
                    NumericMetaField::ImageCount => meta.image_count,
                };
                let ok = match op {
                    CmpOp::Eq => lhs == *value,
                    CmpOp::Neq => lhs != *value,
                    CmpOp::Gt => lhs > *value,
                    CmpOp::Ge => lhs >= *value,
                    CmpOp::Lt => lhs < *value,
                    CmpOp::Le => lhs <= *value,
                };
                if ok {
                    out.insert(doc_id);
                }
            }
            out
        }
    }
}

/// Ensures `Ordering` import stays clean by exposing a deterministic ordering helper for groups.
pub fn sort_group_buckets(groups: &mut [FederatedGroupBucket]) {
    groups.sort_by(|a, b| match b.count.cmp(&a.count) {
        Ordering::Equal => a.key.cmp(&b.key),
        other => other,
    });
}

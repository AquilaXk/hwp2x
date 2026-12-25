//! Fluent DX Query Builder API (`QueryV4`) for Query Optimizer v4.
//!
//! Example:
//! ```ignore
//! let report = QueryV4::from_document(&doc)
//!     .text("예산")
//!     .prefix("ㅎㄱ")
//!     .bold()
//!     .font_size_between(10.0, 16.0)
//!     .in_table()
//!     .sort_by_bm25()
//!     .limit(20)
//!     .explain_analyze();
//! ```

use crate::document_core::DocumentCore;
use crate::document_core::query_opt::cache::AdaptiveQueryCache;
use crate::document_core::query_opt::planner::{
    DocumentIndexV4, ExplainAnalyzeReport, ExplainPlanV4, QueryExprV4, QueryPlannerV4,
    QueryResultV4,
};
use crate::document_core::query_opt::trie::AutocompleteSuggestion;
use crate::document_core::query_optimizer::{
    ControlKindFilter, QueryExpr, QueryOptions, ScoredSearchHit, StyleFilter,
};
use crate::model::{Alignment, Document};
use crate::units::ColorRef;
use std::borrow::Cow;
use std::ops::RangeInclusive;
use std::sync::Arc;

/// Sub-builder used inside `.or(|q| ...)` and `.not(|q| ...)` combinator closures.
#[derive(Debug, Clone, Default)]
pub struct QueryClauseBuilder {
    predicates: Vec<QueryExprV4>,
}

impl QueryClauseBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn text(mut self, query: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::TextContains(query.into()));
        self
    }

    pub fn contains(self, query: impl Into<String>) -> Self {
        self.text(query)
    }

    pub fn exact_token(mut self, token: impl Into<String>) -> Self {
        self.predicates.push(QueryExprV4::ExactToken(token.into()));
        self
    }

    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.predicates.push(QueryExprV4::Prefix(prefix.into()));
        self
    }

    pub fn choseong(mut self, choseong: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::ChoseongPrefix(choseong.into()));
        self
    }

    pub fn regex(mut self, pattern: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::RegexMatch(pattern.into()));
        self
    }

    pub fn phrase(mut self, phrase_text: impl AsRef<str>, slop: usize) -> Self {
        let terms: Vec<String> = phrase_text
            .as_ref()
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        self.predicates
            .push(QueryExprV4::PhraseMatch { terms, slop });
        self
    }

    pub fn bold(mut self) -> Self {
        self.predicates.push(QueryExprV4::Bold(true));
        self
    }

    pub fn italic(mut self) -> Self {
        self.predicates.push(QueryExprV4::Italic(true));
        self
    }

    pub fn underline(mut self) -> Self {
        self.predicates.push(QueryExprV4::Underline(true));
        self
    }

    pub fn strikeout(mut self) -> Self {
        self.predicates.push(QueryExprV4::Strikeout(true));
        self
    }

    pub fn font(mut self, font_name: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::FontName(font_name.into()));
        self
    }

    pub fn color(mut self, rgb: u32) -> Self {
        let c = ColorRef::rgb(
            ((rgb >> 16) & 0xFF) as u8,
            ((rgb >> 8) & 0xFF) as u8,
            (rgb & 0xFF) as u8,
        );
        self.predicates.push(QueryExprV4::TextColor(c));
        self
    }

    pub fn text_color(mut self, color: ColorRef) -> Self {
        self.predicates.push(QueryExprV4::TextColor(color));
        self
    }

    pub fn alignment(mut self, align: Alignment) -> Self {
        self.predicates.push(QueryExprV4::Alignment(align));
        self
    }

    pub fn style_id(mut self, id: u16) -> Self {
        self.predicates.push(QueryExprV4::StyleId(id));
        self
    }

    pub fn font_size_between(mut self, min_pt: f64, max_pt: f64) -> Self {
        self.predicates
            .push(QueryExprV4::FontSizeBetween { min_pt, max_pt });
        self
    }

    pub fn font_size_pt(self, range: RangeInclusive<f64>) -> Self {
        self.font_size_between(*range.start(), *range.end())
    }

    pub fn font_size_ge(self, min_pt: f64) -> Self {
        self.font_size_between(min_pt, 1000.0)
    }

    pub fn on_page(mut self, page: u32) -> Self {
        self.predicates.push(QueryExprV4::PageRange {
            start_page: page,
            end_page: page,
        });
        self
    }

    pub fn page_range(mut self, start_page: u32, end_page: u32) -> Self {
        self.predicates.push(QueryExprV4::PageRange {
            start_page,
            end_page,
        });
        self
    }

    pub fn on_pages(self, range: RangeInclusive<u32>) -> Self {
        self.page_range(*range.start(), *range.end())
    }

    pub fn char_count_at_least(mut self, min: u32) -> Self {
        self.predicates
            .push(QueryExprV4::CharCountRange { min, max: u32::MAX });
        self
    }

    pub fn char_count_gt(self, n: u32) -> Self {
        self.char_count_at_least(n.saturating_add(1))
    }

    pub fn char_count_between(mut self, min: u32, max: u32) -> Self {
        self.predicates
            .push(QueryExprV4::CharCountRange { min, max });
        self
    }

    pub fn table_min_rows(mut self, min_rows: u32) -> Self {
        self.predicates.push(QueryExprV4::TableRowsRange {
            min: min_rows,
            max: u32::MAX,
        });
        self
    }

    pub fn table_rows_ge(self, min_rows: u32) -> Self {
        self.table_min_rows(min_rows)
    }

    pub fn table_cols(mut self, range: RangeInclusive<u32>) -> Self {
        self.predicates.push(QueryExprV4::TableColsRange {
            min: *range.start(),
            max: *range.end(),
        });
        self
    }

    pub fn heading_level(mut self, range: RangeInclusive<u8>) -> Self {
        self.predicates.push(QueryExprV4::HeadingLevelRange {
            min: *range.start(),
            max: *range.end(),
        });
        self
    }

    pub fn in_section(mut self, section: usize) -> Self {
        self.predicates.push(QueryExprV4::InSection(section));
        self
    }

    pub fn in_table(mut self) -> Self {
        self.predicates.push(QueryExprV4::InTable);
        self
    }

    pub fn outside_table(mut self) -> Self {
        self.predicates
            .push(QueryExprV4::Not(Box::new(QueryExprV4::InTable)));
        self
    }

    pub fn has_equation(mut self) -> Self {
        self.predicates.push(QueryExprV4::HasEquation);
        self
    }

    pub fn has_picture(mut self) -> Self {
        self.predicates.push(QueryExprV4::HasPicture);
        self
    }

    pub fn has_footnote(mut self) -> Self {
        self.predicates.push(QueryExprV4::HasFootnote);
        self
    }

    pub fn has_control(mut self, kind: ControlKindFilter) -> Self {
        self.predicates.push(QueryExprV4::HasControl(kind));
        self
    }

    pub fn field(mut self, name: impl Into<String>, value: Option<&str>) -> Self {
        self.predicates.push(QueryExprV4::FieldEquals {
            name: name.into(),
            value: value.map(ToString::to_string),
        });
        self
    }

    pub fn in_rect(mut self, page: usize, x: f64, y: f64, w: f64, h: f64) -> Self {
        self.predicates
            .push(QueryExprV4::WithinRect { page, x, y, w, h });
        self
    }

    pub fn style(mut self, filter: StyleFilter) -> Self {
        self.predicates.push(QueryExprV4::StyleMatches(filter));
        self
    }

    pub fn expr(mut self, expr: QueryExprV4) -> Self {
        self.predicates.push(expr);
        self
    }

    pub fn build(self) -> QueryExprV4 {
        let mut iter = self.predicates.into_iter();
        match iter.len() {
            0 => QueryExprV4::All,
            1 => iter.next().unwrap_or(QueryExprV4::All),
            _ => QueryExprV4::And(iter.collect()),
        }
    }
}

/// Ergonomic fluent Query Optimizer v4 builder (`doc.find()` / `QueryV4::from_document(&doc)`).
pub struct QueryV4<'a> {
    index: Cow<'a, DocumentIndexV4>,
    predicates: Vec<QueryExprV4>,
    options: QueryOptions,
    cache: Option<&'a mut AdaptiveQueryCache<Arc<QueryResultV4>>>,
}

impl<'a> QueryV4<'a> {
    /// Constructs a [`QueryV4`] directly from a [`Document`] (builds a fresh [`DocumentIndexV4`]).
    pub fn from_document(doc: &Document) -> Self {
        Self {
            index: Cow::Owned(DocumentIndexV4::build(doc, 0)),
            predicates: Vec::new(),
            options: QueryOptions::default(),
            cache: None,
        }
    }

    /// Constructs a [`QueryV4`] directly from a [`DocumentCore`], preserving its exact revision.
    pub fn from_core(core: &DocumentCore) -> Self {
        let rev = core.revision();
        Self {
            index: Cow::Owned(DocumentIndexV4::build(core.document(), rev)),
            predicates: Vec::new(),
            options: QueryOptions::default(),
            cache: None,
        }
    }

    /// Borrows a pre-built [`DocumentIndexV4`] for zero-rebuild sub-millisecond repeated queries.
    pub fn from_index(index: &'a DocumentIndexV4) -> Self {
        Self {
            index: Cow::Borrowed(index),
            predicates: Vec::new(),
            options: QueryOptions::default(),
            cache: None,
        }
    }

    /// Attaches an [`AdaptiveQueryCache`] for W-TinyLFU / SLRU result caching across queries.
    pub fn with_cache(mut self, cache: &'a mut AdaptiveQueryCache<Arc<QueryResultV4>>) -> Self {
        self.cache = Some(cache);
        self
    }

    pub fn text(mut self, query: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::TextContains(query.into()));
        self
    }

    pub fn contains(self, query: impl Into<String>) -> Self {
        self.text(query)
    }

    pub fn exact_token(mut self, token: impl Into<String>) -> Self {
        self.predicates.push(QueryExprV4::ExactToken(token.into()));
        self
    }

    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.predicates.push(QueryExprV4::Prefix(prefix.into()));
        self
    }

    pub fn choseong(mut self, choseong: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::ChoseongPrefix(choseong.into()));
        self
    }

    pub fn regex(mut self, pattern: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::RegexMatch(pattern.into()));
        self
    }

    pub fn phrase(mut self, phrase_text: impl AsRef<str>, slop: usize) -> Self {
        let terms: Vec<String> = phrase_text
            .as_ref()
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        self.predicates
            .push(QueryExprV4::PhraseMatch { terms, slop });
        self
    }

    pub fn bold(mut self) -> Self {
        self.predicates.push(QueryExprV4::Bold(true));
        self
    }

    pub fn not_bold(mut self) -> Self {
        self.predicates.push(QueryExprV4::Bold(false));
        self
    }

    pub fn italic(mut self) -> Self {
        self.predicates.push(QueryExprV4::Italic(true));
        self
    }

    pub fn underline(mut self) -> Self {
        self.predicates.push(QueryExprV4::Underline(true));
        self
    }

    pub fn strikeout(mut self) -> Self {
        self.predicates.push(QueryExprV4::Strikeout(true));
        self
    }

    pub fn font(mut self, font_name: impl Into<String>) -> Self {
        self.predicates
            .push(QueryExprV4::FontName(font_name.into()));
        self
    }

    pub fn color(mut self, rgb: u32) -> Self {
        let c = ColorRef::rgb(
            ((rgb >> 16) & 0xFF) as u8,
            ((rgb >> 8) & 0xFF) as u8,
            (rgb & 0xFF) as u8,
        );
        self.predicates.push(QueryExprV4::TextColor(c));
        self
    }

    pub fn text_color(mut self, color: ColorRef) -> Self {
        self.predicates.push(QueryExprV4::TextColor(color));
        self
    }

    pub fn alignment(mut self, align: Alignment) -> Self {
        self.predicates.push(QueryExprV4::Alignment(align));
        self
    }

    pub fn style_id(mut self, id: u16) -> Self {
        self.predicates.push(QueryExprV4::StyleId(id));
        self
    }

    pub fn style(mut self, filter: StyleFilter) -> Self {
        self.predicates.push(QueryExprV4::StyleMatches(filter));
        self
    }

    pub fn font_size_between(mut self, min_pt: f64, max_pt: f64) -> Self {
        self.predicates
            .push(QueryExprV4::FontSizeBetween { min_pt, max_pt });
        self
    }

    pub fn font_size_pt(self, range: RangeInclusive<f64>) -> Self {
        self.font_size_between(*range.start(), *range.end())
    }

    pub fn font_size_ge(self, min_pt: f64) -> Self {
        self.font_size_between(min_pt, 1000.0)
    }

    pub fn on_page(mut self, page: u32) -> Self {
        self.predicates.push(QueryExprV4::PageRange {
            start_page: page,
            end_page: page,
        });
        self
    }

    pub fn page_range(mut self, start_page: u32, end_page: u32) -> Self {
        self.predicates.push(QueryExprV4::PageRange {
            start_page,
            end_page,
        });
        self
    }

    pub fn on_pages(self, range: RangeInclusive<u32>) -> Self {
        self.page_range(*range.start(), *range.end())
    }

    pub fn char_count_at_least(mut self, min: u32) -> Self {
        self.predicates
            .push(QueryExprV4::CharCountRange { min, max: u32::MAX });
        self
    }

    pub fn char_count_gt(self, n: u32) -> Self {
        self.char_count_at_least(n.saturating_add(1))
    }

    pub fn char_count_between(mut self, min: u32, max: u32) -> Self {
        self.predicates
            .push(QueryExprV4::CharCountRange { min, max });
        self
    }

    pub fn table_min_rows(mut self, min_rows: u32) -> Self {
        self.predicates.push(QueryExprV4::TableRowsRange {
            min: min_rows,
            max: u32::MAX,
        });
        self
    }

    pub fn table_rows_ge(self, min_rows: u32) -> Self {
        self.table_min_rows(min_rows)
    }

    pub fn table_cols(mut self, range: RangeInclusive<u32>) -> Self {
        self.predicates.push(QueryExprV4::TableColsRange {
            min: *range.start(),
            max: *range.end(),
        });
        self
    }

    pub fn heading_level(mut self, range: RangeInclusive<u8>) -> Self {
        self.predicates.push(QueryExprV4::HeadingLevelRange {
            min: *range.start(),
            max: *range.end(),
        });
        self
    }

    pub fn in_section(mut self, section: usize) -> Self {
        self.predicates.push(QueryExprV4::InSection(section));
        self
    }

    pub fn in_table(mut self) -> Self {
        self.predicates.push(QueryExprV4::InTable);
        self
    }

    pub fn outside_table(mut self) -> Self {
        self.predicates
            .push(QueryExprV4::Not(Box::new(QueryExprV4::InTable)));
        self
    }

    pub fn has_equation(mut self) -> Self {
        self.predicates.push(QueryExprV4::HasEquation);
        self
    }

    pub fn has_picture(mut self) -> Self {
        self.predicates.push(QueryExprV4::HasPicture);
        self
    }

    pub fn has_footnote(mut self) -> Self {
        self.predicates.push(QueryExprV4::HasFootnote);
        self
    }

    pub fn has_control(mut self, kind: ControlKindFilter) -> Self {
        self.predicates.push(QueryExprV4::HasControl(kind));
        self
    }

    pub fn field(mut self, name: impl Into<String>, value: Option<&str>) -> Self {
        self.predicates.push(QueryExprV4::FieldEquals {
            name: name.into(),
            value: value.map(ToString::to_string),
        });
        self
    }

    pub fn in_rect(mut self, page: usize, x: f64, y: f64, w: f64, h: f64) -> Self {
        self.predicates
            .push(QueryExprV4::WithinRect { page, x, y, w, h });
        self
    }

    /// Combines the current chain with an `OR` branch built via closure.
    pub fn or<F>(mut self, f: F) -> Self
    where
        F: FnOnce(QueryClauseBuilder) -> QueryClauseBuilder,
    {
        let rhs = f(QueryClauseBuilder::new()).build();
        if self.predicates.is_empty() {
            self.predicates.push(rhs);
        } else {
            let lhs = if self.predicates.len() == 1 {
                self.predicates.remove(0)
            } else {
                QueryExprV4::And(std::mem::take(&mut self.predicates))
            };
            self.predicates.push(QueryExprV4::Or(vec![lhs, rhs]));
        }
        self
    }

    /// Adds a negated sub-clause built via closure.
    pub fn not<F>(mut self, f: F) -> Self
    where
        F: FnOnce(QueryClauseBuilder) -> QueryClauseBuilder,
    {
        let inner = f(QueryClauseBuilder::new()).build();
        self.predicates.push(QueryExprV4::Not(Box::new(inner)));
        self
    }

    pub fn filter(mut self, expr: QueryExprV4) -> Self {
        self.predicates.push(expr);
        self
    }

    /// Accepts a legacy Query Optimizer v3 [`QueryExpr`] directly.
    pub fn filter_v3(mut self, expr: &QueryExpr) -> Self {
        self.predicates.push(QueryExprV4::from(expr));
        self
    }

    pub fn sort_by_bm25(mut self) -> Self {
        self.options.sort_by_score = true;
        self
    }

    /// Spec alias for [`Self::sort_by_bm25`].
    pub fn rank_bm25(self) -> Self {
        self.sort_by_bm25()
    }

    pub fn limit(mut self, limit: usize) -> Self {
        self.options.limit = Some(limit);
        self
    }

    pub fn offset(mut self, offset: usize) -> Self {
        self.options.offset = offset;
        self
    }

    pub fn build_expr(&self) -> QueryExprV4 {
        match self.predicates.len() {
            0 => QueryExprV4::All,
            1 => self.predicates[0].clone(),
            _ => QueryExprV4::And(self.predicates.clone()),
        }
    }

    pub fn index(&self) -> &DocumentIndexV4 {
        self.index.as_ref()
    }

    /// Executes the query and returns [`QueryResultV4`].
    pub fn collect(mut self) -> QueryResultV4 {
        let expr = self.build_expr();
        let planner = QueryPlannerV4::new(self.index.as_ref());
        if let Some(cache) = self.cache.take() {
            (*planner.execute_with_cache(&expr, &self.options, cache)).clone()
        } else {
            planner.execute(&expr, &self.options)
        }
    }

    /// Alias for [`Self::collect`].
    pub fn execute(self) -> QueryResultV4 {
        self.collect()
    }

    /// Executes the query and returns the top-ranked/first matching [`ScoredSearchHit`].
    pub fn first(mut self) -> Option<ScoredSearchHit> {
        self.options.limit = Some(1);
        self.collect().scored_hits.into_iter().next()
    }

    /// Executes pure Roaring cardinality count without materializing hit strings or BM25 scores.
    pub fn count(&self) -> usize {
        let expr = self.build_expr();
        QueryPlannerV4::new(self.index.as_ref()).count(&expr)
    }

    /// Returns `true` if at least one entry matches the query.
    pub fn exists(&self) -> bool {
        self.count() > 0
    }

    /// Produces a static cost-estimated [`ExplainPlanV4`] without executing the query.
    pub fn explain(&self) -> ExplainPlanV4 {
        let expr = self.build_expr();
        QueryPlannerV4::new(self.index.as_ref()).explain(&expr)
    }

    /// Executes the query with per-operator nanosecond instrumentation, returning [`ExplainAnalyzeReport`].
    pub fn explain_analyze(mut self) -> ExplainAnalyzeReport {
        let expr = self.build_expr();
        let planner = QueryPlannerV4::new(self.index.as_ref());
        if let Some(cache) = self.cache.take() {
            planner.explain_analyze_with_cache(&expr, &self.options, cache)
        } else {
            planner.explain_analyze(&expr, &self.options)
        }
    }

    /// Runs frequency-ranked UTF-8 + Hangul Jamo / Choseong autocomplete on the underlying index.
    pub fn autocomplete(&self, prefix: &str, limit: usize) -> Vec<AutocompleteSuggestion> {
        self.index.as_ref().autocomplete(prefix, limit)
    }
}

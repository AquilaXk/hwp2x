//! Korean Locale-Aware Multi-Key Table Sorter & Auto-Filter (`tables_pro::sort_filter`).
//!
//! Features:
//! - Stable multi-key sorting (`SortKey { col, order, kind }`) preserving leading header rows
//!   (`is_header` or explicit `header_rows`) and rejecting unsafe sorts across vertically merged body cells.
//! - Clean handling of plain numbers, formatted currency (`₩`, `$`, `원`, accounting negatives),
//!   percentages (`%`), ISO & Korean dates (`YYYY년 M월 D일`), and Korean Hangul (`가나다`) collation.
//! - Rich spreadsheet-style `TableFilter` (`Equals`, `NotEquals`, `Contains`, `StartsWith`, `EndsWith`,
//!   `GreaterThan`, `GreaterOrEqual`, `LessThan`, `LessOrEqual`, `Between`, `InSet`, `TopN`, `BottomN`,
//!   `AboveAverage`, `BelowAverage`, `NonBlank`, `Blank`) returning matching row indices or a filtered HWP [`Table`].

use crate::document_core::tables_pro::{
    detect_header_rows, logical_cell_text_in_row, parse_date_serial, parse_number,
    resolve_cell_anchor,
};
use crate::error::{Hwp2xError, Result};
use crate::model::Table;
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

/// Value interpretation strategy for a sort key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortKind {
    /// Automatically detects numeric/currency/percent, then date, then Korean lexicographical order.
    #[default]
    Auto,
    /// Numeric comparison (including currency, commas, accounting negatives, and percentages).
    Numeric,
    /// Korean Hangul (`가나다` Unicode order) + locale-aware script ranking.
    KoreanLex,
    /// Calendar date comparison (`YYYY-MM-DD`, `YYYY/MM/DD`, `YYYY.MM.DD`, `YYYY년 M월 D일`).
    Date,
}

/// Single column sort specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SortKey {
    pub col: usize,
    pub order: SortOrder,
    pub kind: SortKind,
}

impl SortKey {
    pub const fn new(col: usize, order: SortOrder, kind: SortKind) -> Self {
        Self { col, order, kind }
    }

    pub const fn asc(col: usize, kind: SortKind) -> Self {
        Self {
            col,
            order: SortOrder::Asc,
            kind,
        }
    }

    pub const fn desc(col: usize, kind: SortKind) -> Self {
        Self {
            col,
            order: SortOrder::Desc,
            kind,
        }
    }
}

/// Options controlling header preservation, case sensitivity, and blank placement during sorting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortOptions {
    /// Explicit number of leading header rows to keep fixed.
    /// When `None`, auto-detects leading rows where every cell has `is_header == true`.
    pub header_rows: Option<usize>,
    /// Case sensitivity for Latin text comparisons (default `false`).
    pub case_sensitive: bool,
    /// Place blank cells after non-blank cells regardless of ascending/descending order (default `true`).
    pub blanks_last: bool,
}

impl Default for SortOptions {
    fn default() -> Self {
        Self {
            header_rows: None,
            case_sensitive: false,
            blanks_last: true,
        }
    }
}

/// Summary report returned after sorting a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortReport {
    pub header_rows_preserved: usize,
    pub sorted_row_count: usize,
    /// Mapping from new body-row offset (`0..sorted_row_count`) to original 0-based table row index.
    pub original_body_indices: Vec<usize>,
}

/// Script rank for Korean locale-aware collation:
/// punctuation/symbols (0) < ASCII digits (1) < Hangul syllables & Jamo (2) < Latin (3) < Other (4).
#[inline]
fn char_script_rank(ch: char) -> u8 {
    if ch.is_ascii_digit() {
        1
    } else if is_hangul(ch) {
        2
    } else if ch.is_ascii_alphabetic() {
        3
    } else if ch.is_whitespace() || ch.is_ascii_punctuation() {
        0
    } else {
        4
    }
}

#[inline]
fn is_hangul(ch: char) -> bool {
    matches!(
        ch as u32,
        0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xD7B0..=0xD7FF
    )
}

/// Korean locale-aware string comparator.
///
/// Within Hangul (`가`..`힣`, `U+AC00..=U+D7A3`), Unicode code point order matches
/// canonical South Korean `가나다` dictionary order exactly. Across mixed scripts,
/// Hangul sorts before Latin letters following Korean locale conventions.
pub fn compare_korean_lex(a: &str, b: &str, case_sensitive: bool) -> Ordering {
    let mut it_a = a.trim().chars();
    let mut it_b = b.trim().chars();
    let mut tie_breaker = Ordering::Equal;

    loop {
        match (it_a.next(), it_b.next()) {
            (None, None) => return tie_breaker,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                if ca == cb {
                    continue;
                }
                let ra = char_script_rank(ca);
                let rb = char_script_rank(cb);
                if ra != rb {
                    return ra.cmp(&rb);
                }
                if !case_sensitive && ra == 3 {
                    let la = ca.to_ascii_lowercase();
                    let lb = cb.to_ascii_lowercase();
                    if la != lb {
                        return la.cmp(&lb);
                    }
                    if tie_breaker == Ordering::Equal {
                        tie_breaker = ca.cmp(&cb);
                    }
                } else {
                    return (ca as u32).cmp(&(cb as u32));
                }
            }
        }
    }
}

/// Validate that sorting body rows starting at `header_count` will not split any vertical cell merge.
fn ensure_no_vertical_body_merges(table: &Table, header_count: usize) -> Result<()> {
    for (r_idx, row) in table.rows.iter().enumerate() {
        for cell in &row.cells {
            let r_span = usize::from(cell.row_span.max(1));
            if r_idx < header_count && r_idx + r_span > header_count {
                return Err(Hwp2xError::Command(format!(
                    "Cannot sort table: header cell at ({r_idx}, {}) with row_span={r_span} spans into body rows",
                    cell.col
                )));
            }
            if r_idx >= header_count && r_span > 1 {
                return Err(Hwp2xError::Command(format!(
                    "Cannot sort table: vertically merged body cell at ({r_idx}, {}) with row_span={r_span}",
                    cell.col
                )));
            }
        }
    }
    Ok(())
}

/// Compare two cell strings under the requested [`SortKind`] (always in ascending polarity).
fn compare_cell_values(a_raw: &str, b_raw: &str, kind: SortKind, case_sensitive: bool) -> Ordering {
    let a = a_raw.trim();
    let b = b_raw.trim();

    match kind {
        SortKind::KoreanLex => compare_korean_lex(a, b, case_sensitive),
        SortKind::Numeric => match (parse_number(a), parse_number(b)) {
            (Some(na), Some(nb)) => na.total_cmp(&nb),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => compare_korean_lex(a, b, case_sensitive),
        },
        SortKind::Date => match (parse_date_serial(a), parse_date_serial(b)) {
            (Some(da), Some(db)) => da.cmp(&db),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => compare_korean_lex(a, b, case_sensitive),
        },
        SortKind::Auto => match (parse_number(a), parse_number(b)) {
            (Some(na), Some(nb)) => na.total_cmp(&nb),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => match (parse_date_serial(a), parse_date_serial(b)) {
                (Some(da), Some(db)) => da.cmp(&db),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => compare_korean_lex(a, b, case_sensitive),
            },
        },
    }
}

/// Sort an HWP [`Table`] in place using default [`SortOptions`].
pub fn sort_table(table: &mut Table, keys: &[SortKey]) -> Result<SortReport> {
    sort_table_with_options(table, keys, &SortOptions::default())
}

/// Sort an HWP [`Table`] in place with explicit [`SortOptions`].
///
/// - Preserves leading header rows (`is_header` or `options.header_rows`).
/// - Rejects tables with vertically merged body cells (`row_span > 1`) with a clear error.
/// - Uses stable sorting so ties retain their original relative order.
pub fn sort_table_with_options(
    table: &mut Table,
    keys: &[SortKey],
    options: &SortOptions,
) -> Result<SortReport> {
    let col_count = usize::from(table.col_count);
    for key in keys {
        if key.col >= col_count {
            return Err(Hwp2xError::InvalidIndex(format!(
                "Sort column {} out of bounds for table with {} columns",
                key.col, col_count
            )));
        }
    }

    let header_count = detect_header_rows(table, options.header_rows);
    ensure_no_vertical_body_merges(table, header_count)?;

    if keys.is_empty() || header_count >= table.rows.len() {
        let body_len = table.rows.len().saturating_sub(header_count);
        return Ok(SortReport {
            header_rows_preserved: header_count,
            sorted_row_count: body_len,
            original_body_indices: (header_count..table.rows.len()).collect(),
        });
    }

    // Pre-extract key cell texts per body row for fast, allocation-light stable sorting
    let body_count = table.rows.len() - header_count;
    let mut keyed: Vec<(usize, Vec<String>)> = Vec::with_capacity(body_count);
    for (offset, row) in table.rows[header_count..].iter().enumerate() {
        let orig_idx = header_count + offset;
        let vals = keys
            .iter()
            .map(|k| logical_cell_text_in_row(&row.cells, k.col))
            .collect();
        keyed.push((orig_idx, vals));
    }

    keyed.sort_by(|(_, a_vals), (_, b_vals)| {
        for (idx, key) in keys.iter().enumerate() {
            let a = a_vals[idx].trim();
            let b = b_vals[idx].trim();

            if options.blanks_last {
                match (a.is_empty(), b.is_empty()) {
                    (true, true) => continue,
                    (true, false) => return Ordering::Greater,
                    (false, true) => return Ordering::Less,
                    (false, false) => {}
                }
            }

            let base_ord = compare_cell_values(a, b, key.kind, options.case_sensitive);
            if base_ord != Ordering::Equal {
                return match key.order {
                    SortOrder::Asc => base_ord,
                    SortOrder::Desc => base_ord.reverse(),
                };
            }
        }
        Ordering::Equal
    });

    let original_body_indices: Vec<usize> = keyed.iter().map(|(orig, _)| *orig).collect();

    // Reorder body rows using the computed permutation
    let mut old_body: Vec<Option<_>> = table.rows.drain(header_count..).map(Some).collect();
    for (new_offset, &orig_row_idx) in original_body_indices.iter().enumerate() {
        let body_slot = orig_row_idx - header_count;
        if let Some(mut row) = old_body[body_slot].take() {
            let new_row_num = (header_count + new_offset) as u16;
            for cell in &mut row.cells {
                cell.row = new_row_num;
            }
            table.rows.push(row);
        }
    }

    Ok(SortReport {
        header_rows_preserved: header_count,
        sorted_row_count: body_count,
        original_body_indices,
    })
}

/// Non-mutating helper returning a sorted clone of `table`.
pub fn sorted_table(table: &Table, keys: &[SortKey], options: &SortOptions) -> Result<Table> {
    let mut cloned = table.clone();
    sort_table_with_options(&mut cloned, keys, options)?;
    Ok(cloned)
}

// ---------------------------------------------------------------------------
// Auto-Filter Engine
// ---------------------------------------------------------------------------

/// Column-level filter predicate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FilterPredicate {
    Equals(String),
    NotEquals(String),
    Contains(String),
    StartsWith(String),
    EndsWith(String),
    GreaterThan(f64),
    GreaterOrEqual(f64),
    LessThan(f64),
    LessOrEqual(f64),
    /// Inclusive numeric range `[min, max]` (auto-normalizes if `a > b`).
    Between(f64, f64),
    /// Matches if the cell text equals any entry in the set.
    InSet(Vec<String>),
    /// Matches body rows whose numeric value is in the top `N` largest values (inclusive of ties at the Nth value).
    TopN(usize),
    /// Matches body rows whose numeric value is in the bottom `N` smallest values (inclusive of ties at the Nth value).
    BottomN(usize),
    /// Matches body rows whose numeric value is strictly greater than the column numeric mean.
    AboveAverage,
    /// Matches body rows whose numeric value is strictly less than the column numeric mean.
    BelowAverage,
    /// Matches rows whose trimmed cell text is non-empty.
    NonBlank,
    /// Matches rows whose trimmed cell text is empty.
    Blank,
}

/// Filter rule targeting a single column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnFilter {
    pub col: usize,
    pub predicate: FilterPredicate,
    pub case_sensitive: bool,
}

impl ColumnFilter {
    pub fn new(col: usize, predicate: FilterPredicate) -> Self {
        Self {
            col,
            predicate,
            case_sensitive: false,
        }
    }

    pub fn case_sensitive(mut self, cs: bool) -> Self {
        self.case_sensitive = cs;
        self
    }
}

/// Logical combinator joining multiple [`ColumnFilter`] clauses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FilterCombinator {
    #[default]
    And,
    Or,
}

/// Composite table auto-filter specification.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TableFilter {
    pub filters: Vec<ColumnFilter>,
    pub combinator: FilterCombinator,
    /// Explicit leading header rows excluded from filtering and preserved in [`filter_table`].
    pub header_rows: Option<usize>,
}

impl TableFilter {
    pub fn single(col: usize, predicate: FilterPredicate) -> Self {
        Self {
            filters: vec![ColumnFilter::new(col, predicate)],
            combinator: FilterCombinator::And,
            header_rows: None,
        }
    }

    pub fn and(filters: Vec<ColumnFilter>) -> Self {
        Self {
            filters,
            combinator: FilterCombinator::And,
            header_rows: None,
        }
    }

    pub fn or(filters: Vec<ColumnFilter>) -> Self {
        Self {
            filters,
            combinator: FilterCombinator::Or,
            header_rows: None,
        }
    }

    pub fn with_header_rows(mut self, header_rows: usize) -> Self {
        self.header_rows = Some(header_rows);
        self
    }

    pub fn equals(col: usize, value: impl Into<String>) -> Self {
        Self::single(col, FilterPredicate::Equals(value.into()))
    }

    pub fn not_equals(col: usize, value: impl Into<String>) -> Self {
        Self::single(col, FilterPredicate::NotEquals(value.into()))
    }

    pub fn contains(col: usize, needle: impl Into<String>) -> Self {
        Self::single(col, FilterPredicate::Contains(needle.into()))
    }

    pub fn starts_with(col: usize, prefix: impl Into<String>) -> Self {
        Self::single(col, FilterPredicate::StartsWith(prefix.into()))
    }

    pub fn greater_than(col: usize, threshold: f64) -> Self {
        Self::single(col, FilterPredicate::GreaterThan(threshold))
    }

    pub fn between(col: usize, low: f64, high: f64) -> Self {
        Self::single(col, FilterPredicate::Between(low, high))
    }

    pub fn in_set<I, S>(col: usize, items: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::single(
            col,
            FilterPredicate::InSet(items.into_iter().map(Into::into).collect()),
        )
    }

    pub fn top_n(col: usize, n: usize) -> Self {
        Self::single(col, FilterPredicate::TopN(n))
    }

    pub fn above_average(col: usize) -> Self {
        Self::single(col, FilterPredicate::AboveAverage)
    }

    pub fn non_blank(col: usize) -> Self {
        Self::single(col, FilterPredicate::NonBlank)
    }
}

/// Precomputed per-column aggregate statistics needed for `TopN`, `BottomN`, and `AboveAverage`/`BelowAverage`.
#[derive(Debug, Clone, Default)]
struct ColumnFilterStats {
    mean: Option<f64>,
    top_n_threshold: Option<f64>,
    bottom_n_threshold: Option<f64>,
}

fn compute_column_filter_stats(
    col_texts: &[String],
    predicate: &FilterPredicate,
) -> ColumnFilterStats {
    let mut stats = ColumnFilterStats::default();
    match predicate {
        FilterPredicate::AboveAverage | FilterPredicate::BelowAverage => {
            let nums: Vec<f64> = col_texts.iter().filter_map(|s| parse_number(s)).collect();
            if !nums.is_empty() {
                stats.mean = Some(nums.iter().sum::<f64>() / (nums.len() as f64));
            }
        }
        FilterPredicate::TopN(n) => {
            if *n > 0 {
                let mut nums: Vec<f64> = col_texts.iter().filter_map(|s| parse_number(s)).collect();
                nums.sort_by(|a, b| b.total_cmp(a));
                if !nums.is_empty() {
                    let idx = (*n).min(nums.len()) - 1;
                    stats.top_n_threshold = Some(nums[idx]);
                }
            }
        }
        FilterPredicate::BottomN(n) if *n > 0 => {
            let mut nums: Vec<f64> = col_texts.iter().filter_map(|s| parse_number(s)).collect();
            nums.sort_by(f64::total_cmp);
            if !nums.is_empty() {
                let idx = (*n).min(nums.len()) - 1;
                stats.bottom_n_threshold = Some(nums[idx]);
            }
        }
        _ => {}
    }
    stats
}

fn eval_predicate(
    raw: &str,
    predicate: &FilterPredicate,
    case_sensitive: bool,
    stats: &ColumnFilterStats,
) -> bool {
    let text = raw.trim();
    let cmp_eq = |a: &str, b: &str| -> bool {
        if case_sensitive {
            a == b
        } else {
            a.to_lowercase() == b.to_lowercase()
        }
    };

    match predicate {
        FilterPredicate::Equals(target) => cmp_eq(text, target.trim()),
        FilterPredicate::NotEquals(target) => !cmp_eq(text, target.trim()),
        FilterPredicate::Contains(needle) => {
            let n = needle.trim();
            if case_sensitive {
                text.contains(n)
            } else {
                text.to_lowercase().contains(&n.to_lowercase())
            }
        }
        FilterPredicate::StartsWith(prefix) => {
            let p = prefix.trim();
            if case_sensitive {
                text.starts_with(p)
            } else {
                text.to_lowercase().starts_with(&p.to_lowercase())
            }
        }
        FilterPredicate::EndsWith(suffix) => {
            let s = suffix.trim();
            if case_sensitive {
                text.ends_with(s)
            } else {
                text.to_lowercase().ends_with(&s.to_lowercase())
            }
        }
        FilterPredicate::GreaterThan(v) => parse_number(text).is_some_and(|n| n > *v),
        FilterPredicate::GreaterOrEqual(v) => parse_number(text).is_some_and(|n| n >= *v),
        FilterPredicate::LessThan(v) => parse_number(text).is_some_and(|n| n < *v),
        FilterPredicate::LessOrEqual(v) => parse_number(text).is_some_and(|n| n <= *v),
        FilterPredicate::Between(a, b) => {
            let (lo, hi) = if a <= b { (*a, *b) } else { (*b, *a) };
            parse_number(text).is_some_and(|n| n >= lo && n <= hi)
        }
        FilterPredicate::InSet(values) => values.iter().any(|v| cmp_eq(text, v.trim())),
        FilterPredicate::TopN(n) => {
            if *n == 0 {
                return false;
            }
            match (parse_number(text), stats.top_n_threshold) {
                (Some(val), Some(thresh)) => val >= thresh,
                _ => false,
            }
        }
        FilterPredicate::BottomN(n) => {
            if *n == 0 {
                return false;
            }
            match (parse_number(text), stats.bottom_n_threshold) {
                (Some(val), Some(thresh)) => val <= thresh,
                _ => false,
            }
        }
        FilterPredicate::AboveAverage => match (parse_number(text), stats.mean) {
            (Some(val), Some(avg)) => val > avg,
            _ => false,
        },
        FilterPredicate::BelowAverage => match (parse_number(text), stats.mean) {
            (Some(val), Some(avg)) => val < avg,
            _ => false,
        },
        FilterPredicate::NonBlank => !text.is_empty(),
        FilterPredicate::Blank => text.is_empty(),
    }
}

/// Evaluate a [`TableFilter`] over `table` and return the 0-based row indices (into `table.rows`)
/// of all matching body rows.
pub fn matching_row_indices(table: &Table, filter: &TableFilter) -> Result<Vec<usize>> {
    let col_count = usize::from(table.col_count);
    for cf in &filter.filters {
        if cf.col >= col_count {
            return Err(Hwp2xError::InvalidIndex(format!(
                "Filter column {} out of bounds for table with {} columns",
                cf.col, col_count
            )));
        }
    }

    let header_count = detect_header_rows(table, filter.header_rows);
    if header_count >= table.rows.len() {
        return Ok(Vec::new());
    }
    if filter.filters.is_empty() {
        return Ok((header_count..table.rows.len()).collect());
    }

    let body_rows = header_count..table.rows.len();

    // Extract column values for each filter clause (resolving merged anchors cleanly)
    let per_filter_texts: Vec<Vec<String>> = filter
        .filters
        .iter()
        .map(|cf| {
            body_rows
                .clone()
                .map(|r| {
                    resolve_cell_anchor(table, r, cf.col)
                        .and_then(|(ar, ac)| table.cell(ar, ac))
                        .map(crate::model::TableCell::plain_text)
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();

    let per_filter_stats: Vec<ColumnFilterStats> = filter
        .filters
        .iter()
        .enumerate()
        .map(|(i, cf)| compute_column_filter_stats(&per_filter_texts[i], &cf.predicate))
        .collect();

    let mut matched = Vec::new();
    for (body_offset, row_idx) in body_rows.enumerate() {
        let mut clause_results = filter.filters.iter().enumerate().map(|(i, cf)| {
            eval_predicate(
                &per_filter_texts[i][body_offset],
                &cf.predicate,
                cf.case_sensitive,
                &per_filter_stats[i],
            )
        });

        let ok = match filter.combinator {
            FilterCombinator::And => clause_results.all(|b| b),
            FilterCombinator::Or => clause_results.any(|b| b),
        };
        if ok {
            matched.push(row_idx);
        }
    }

    Ok(matched)
}

/// Return a filtered sub-table preserving leading header rows and keeping only body rows
/// that satisfy `filter`.
pub fn filter_table(table: &Table, filter: &TableFilter) -> Result<Table> {
    let header_count = detect_header_rows(table, filter.header_rows);
    ensure_no_vertical_body_merges(table, header_count)?;

    let matched = matching_row_indices(table, filter)?;

    let mut new_rows = Vec::with_capacity(header_count + matched.len());
    for (new_r, row) in table.rows.iter().take(header_count).enumerate() {
        let mut cloned = row.clone();
        for cell in &mut cloned.cells {
            cell.row = new_r as u16;
        }
        new_rows.push(cloned);
    }

    for row_idx in matched {
        let new_r = new_rows.len() as u16;
        let mut cloned = table.rows[row_idx].clone();
        for cell in &mut cloned.cells {
            cell.row = new_r;
        }
        new_rows.push(cloned);
    }

    let total_height_raw: i32 = new_rows
        .iter()
        .map(|r| r.cells.iter().map(|c| c.height.raw()).max().unwrap_or(0))
        .sum();

    let mut out = table.clone();
    out.row_count = new_rows.len() as u16;
    out.height = HwpUnit::new(total_height_raw);
    out.rows = new_rows;
    Ok(out)
}

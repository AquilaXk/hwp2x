//! Advanced Table Analytics, Pivot Engine, Korean Locale-Aware Sort/Filter,
//! Conditional Formatting & RFC 4180 CSV/TSV/JSON Codec (`tables_pro`, Wave 16).
//!
//! 100% pure-Rust and WASM-safe (no filesystem, thread, or OS clock dependencies).
//!
//! Submodules:
//! - [`pivot`]: Multi-level pivot table aggregation (`Sum`, `Count`, `Avg`, `Min`, `Max`, `StdDev`)
//!   with merged headers, group subtotals, grand totals, and numeric formatting.
//! - [`sort_filter`]: Stable Korean locale-aware multi-key table sorting (preserving header rows
//!   and rejecting unsafe vertically merged body cells) and rich spreadsheet auto-filtering.
//! - [`cond_format`]: Conditional formatting engine supporting 2-color & 3-color gradient scales,
//!   in-cell data bars, icon sets (`TrafficLights`, `Arrows`, `Stars`), and highlight rules.
//! - [`csv_tsv`]: Fast streaming RFC 4180 CSV/TSV parser & serializer with BOM handling,
//!   column type inference, and bidirectional HWP `Table` ↔ JSON records codecs.

pub mod cond_format;
pub mod csv_tsv;
pub mod pivot;
pub mod sort_filter;

#[cfg(test)]
mod tests;

pub use cond_format::{
    CellFormatEval, CellRange, CellStyleOverride, ColorScale2, ColorScale3, ConditionalFormatKind,
    ConditionalFormatReport, ConditionalFormatRule, DataBarFill, DataBarRule, HighlightCondition,
    HighlightRule, IconGlyph, IconSetKind, IconSetRule, apply_conditional_formatting,
    evaluate_conditional_formatting, interpolate_color_2, interpolate_color_3,
};
pub use csv_tsv::{
    CsvOptions, CsvStreamReader, CsvTable, InferredColumnType, csv_to_hwp_table,
    csv_to_json_string, hwp_table_to_csv, hwp_table_to_json_records, hwp_table_to_json_string,
    hwp_table_to_tsv, infer_column_types, json_records_to_hwp_table, json_to_csv_string, parse_csv,
    parse_tsv, tsv_to_hwp_table,
};
pub use pivot::{
    PivotAgg, PivotRenderOptions, PivotResult, PivotSpec, TabularDataset, build_pivot_from_dataset,
    build_pivot_table, build_pivot_table_with_options,
};
pub use sort_filter::{
    ColumnFilter, FilterCombinator, FilterPredicate, SortKey, SortKind, SortOptions, SortOrder,
    SortReport, TableFilter, compare_korean_lex, filter_table, matching_row_indices, sort_table,
    sort_table_with_options, sorted_table,
};

use crate::model::{BorderFill, CharShape, DocInfo, Paragraph, Run, Table, TableCell};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};

/// Currency unit recognized during numeric parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CurrencySymbol {
    Krw,
    Usd,
    Eur,
    Gbp,
    Jpy,
}

/// Rich numeric parse result distinguishing plain numbers, percentages, and currencies.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParsedNumber {
    pub value: f64,
    pub is_percent: bool,
    pub currency: Option<CurrencySymbol>,
    pub is_integer: bool,
}

/// Numeric formatting specification for pivot tables and formatted outputs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NumberFormatSpec {
    /// Automatic clean formatting: integers without decimals, floats up to 2 decimal places
    /// with thousands separators and trailing-zero trimming.
    #[default]
    Auto,
    /// Fixed number of decimal places with optional thousands grouping.
    Fixed {
        decimals: usize,
        thousands_sep: bool,
    },
    /// Currency formatting (e.g. `₩1,234` when `prefix == true` or `1,234원` when `prefix == false`).
    Currency {
        symbol: String,
        decimals: usize,
        prefix: bool,
    },
    /// Percentage formatting (multiplies value by 100 and appends `%`).
    Percent { decimals: usize },
}

/// Parse a formatted numeric string into [`ParsedNumber`].
///
/// Supports:
/// - Leading/trailing whitespace
/// - Thousands separators (`,`)
/// - Accounting negatives (`(1,234.50)`)
/// - Leading/trailing currency markers (`₩`, `$`, `€`, `£`, `¥`, `KRW`, `USD`, `원`)
/// - Trailing percentage (`%` divides value by `100.0`)
pub fn parse_numeric_detailed(raw: &str) -> Option<ParsedNumber> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }

    let mut negative = false;
    if s.starts_with('(') && s.ends_with(')') && s.len() >= 2 {
        negative = true;
        s = s[1..s.len() - 1].trim();
    }

    let mut is_percent = false;
    if let Some(stripped) = s.strip_suffix('%') {
        is_percent = true;
        s = stripped.trim();
    }

    let mut currency: Option<CurrencySymbol> = None;

    // Leading sign before currency (e.g. "-₩1,500", "+$20")
    if let Some(rest) = s.strip_prefix('-') {
        negative = !negative;
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest.trim();
    }

    // Leading currency symbol or code
    if let Some(rest) = s.strip_prefix('₩') {
        currency = Some(CurrencySymbol::Krw);
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix('$') {
        currency = Some(CurrencySymbol::Usd);
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix('€') {
        currency = Some(CurrencySymbol::Eur);
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix('£') {
        currency = Some(CurrencySymbol::Gbp);
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix('¥') {
        currency = Some(CurrencySymbol::Jpy);
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix("KRW") {
        currency = Some(CurrencySymbol::Krw);
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix("USD") {
        currency = Some(CurrencySymbol::Usd);
        s = rest.trim();
    }

    // Sign after currency (e.g. "₩-1,500", "$-20")
    if let Some(rest) = s.strip_prefix('-') {
        negative = !negative;
        s = rest.trim();
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest.trim();
    }

    // Trailing currency marker (e.g. "15,000원", "1,200 KRW", "100 USD")
    if currency.is_none() {
        if let Some(rest) = s.strip_suffix('원') {
            currency = Some(CurrencySymbol::Krw);
            s = rest.trim();
        } else if let Some(rest) = s.strip_suffix("KRW") {
            currency = Some(CurrencySymbol::Krw);
            s = rest.trim();
        } else if let Some(rest) = s.strip_suffix("USD") {
            currency = Some(CurrencySymbol::Usd);
            s = rest.trim();
        } else if let Some(rest) = s.strip_suffix('₩') {
            currency = Some(CurrencySymbol::Krw);
            s = rest.trim();
        } else if let Some(rest) = s.strip_suffix('$') {
            currency = Some(CurrencySymbol::Usd);
            s = rest.trim();
        } else if let Some(rest) = s.strip_suffix('€') {
            currency = Some(CurrencySymbol::Eur);
            s = rest.trim();
        }
    }

    if s.is_empty() {
        return None;
    }

    // Validate comma grouping when commas are present (reject malformed dates/IDs like "1,2")
    let cleaned = if s.contains(',') {
        let (int_part, frac_part) = match s.split_once('.') {
            Some((i, f)) => (i, Some(f)),
            None => (s, None),
        };
        if frac_part.is_some_and(|f| f.contains(',')) {
            return None;
        }
        let groups: Vec<&str> = int_part.split(',').collect();
        if groups.is_empty() || groups[0].is_empty() || groups[0].len() > 3 {
            return None;
        }
        if !groups[0].bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        for grp in &groups[1..] {
            if grp.len() != 3 || !grp.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        s.replace(',', "")
    } else {
        s.to_string()
    };

    // Reject strings containing internal spaces or non-finite values ("NaN", "inf")
    if cleaned.bytes().any(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let parsed: f64 = cleaned.parse().ok()?;
    if !parsed.is_finite() {
        return None;
    }

    let is_integer = !is_percent
        && !cleaned.contains('.')
        && !cleaned.contains('e')
        && !cleaned.contains('E')
        && parsed.fract() == 0.0;

    let mut value = if negative { -parsed } else { parsed };
    if is_percent {
        value /= 100.0;
    }
    if value == 0.0 {
        value = 0.0; // normalize -0.0
    }

    Some(ParsedNumber {
        value,
        is_percent,
        currency,
        is_integer,
    })
}

/// Parse a cell string into an `f64`, handling currency, commas, parentheses, and percentages.
pub fn parse_number(raw: &str) -> Option<f64> {
    parse_numeric_detailed(raw).map(|n| n.value)
}

/// Parse common ISO and Korean calendar date strings into days since Unix epoch (`1970-01-01`).
///
/// Supported formats:
/// - `YYYY-MM-DD`, `YYYY/MM/DD`, `YYYY.MM.DD` (with optional trailing time ` HH:MM...` or `THH:MM...`)
/// - `YYYY년 M월 D일` (with optional spaces)
pub fn parse_date_serial(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    // Korean date format: "2025년 3월 15일" or "2025년03월15일"
    if let Some((y_part, rest)) = s.split_once('년') {
        let (m_part, rest2) = rest.split_once('월')?;
        let d_part = rest2.trim().strip_suffix('일')?;
        let y: i32 = y_part.trim().parse().ok()?;
        let m: u32 = m_part.trim().parse().ok()?;
        let d: u32 = d_part.trim().parse().ok()?;
        return civil_to_days_checked(y, m, d);
    }

    // Strip optional time portion after 'T' or space
    let date_part = s
        .split_once('T')
        .or_else(|| s.split_once(' '))
        .map_or(s, |(d, _)| d)
        .trim_end_matches('.');

    for sep in ['-', '/', '.'] {
        let parts: Vec<&str> = date_part.split(sep).collect();
        if parts.len() == 3
            && parts[0].len() == 4
            && (1..=2).contains(&parts[1].len())
            && (1..=2).contains(&parts[2].len())
            && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
        {
            let y: i32 = parts[0].parse().ok()?;
            let m: u32 = parts[1].parse().ok()?;
            let d: u32 = parts[2].parse().ok()?;
            return civil_to_days_checked(y, m, d);
        }
    }

    None
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's `days_from_civil` (days since 1970-01-01) with calendar validation.
fn civil_to_days_checked(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_d = days_in_month(year, month);
    if day == 0 || day > max_d {
        return None;
    }
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + (doe as i64) - 719_468)
}

/// Format a floating-point number according to [`NumberFormatSpec`].
pub fn format_number(val: f64, spec: &NumberFormatSpec) -> String {
    if !val.is_finite() {
        return String::new();
    }
    let v = if val.abs() < 1e-12 { 0.0 } else { val };

    match spec {
        NumberFormatSpec::Auto => {
            if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
                let s = format!("{:.0}", v);
                insert_thousands_sep(&s)
            } else {
                let s = format!("{v:.2}");
                let (int_p, frac_p) = s.split_once('.').unwrap_or((&s, ""));
                let trimmed_frac = frac_p.trim_end_matches('0');
                let grouped = insert_thousands_sep(int_p);
                if trimmed_frac.is_empty() {
                    grouped
                } else {
                    format!("{grouped}.{trimmed_frac}")
                }
            }
        }
        NumberFormatSpec::Fixed {
            decimals,
            thousands_sep,
        } => {
            let s = format!("{v:.decimals$}");
            if *thousands_sep {
                if let Some((int_p, frac_p)) = s.split_once('.') {
                    format!("{}.{frac_p}", insert_thousands_sep(int_p))
                } else {
                    insert_thousands_sep(&s)
                }
            } else {
                s
            }
        }
        NumberFormatSpec::Currency {
            symbol,
            decimals,
            prefix,
        } => {
            let neg = v < 0.0;
            let abs_v = v.abs();
            let s = format!("{abs_v:.decimals$}");
            let body = if let Some((int_p, frac_p)) = s.split_once('.') {
                format!("{}.{frac_p}", insert_thousands_sep(int_p))
            } else {
                insert_thousands_sep(&s)
            };
            let sign = if neg { "-" } else { "" };
            if *prefix {
                format!("{sign}{symbol}{body}")
            } else {
                format!("{sign}{body}{symbol}")
            }
        }
        NumberFormatSpec::Percent { decimals } => {
            let pct = v * 100.0;
            format!("{pct:.decimals$}%")
        }
    }
}

/// Insert ASCII `,` thousands separators into an optional-sign integer string.
pub(crate) fn insert_thousands_sep(int_part: &str) -> String {
    let (sign, digits) = match int_part.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", int_part),
    };
    let len = digits.len();
    if len <= 3 {
        return int_part.to_string();
    }
    let mut out = String::with_capacity(int_part.len() + len / 3);
    out.push_str(sign);
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Detect the number of leading header rows in an HWP `Table`.
pub(crate) fn detect_header_rows(table: &Table, explicit: Option<usize>) -> usize {
    if let Some(n) = explicit {
        return n.min(table.rows.len());
    }
    let mut count = 0;
    for row in &table.rows {
        if !row.cells.is_empty() && row.cells.iter().all(|c| c.is_header) {
            count += 1;
        } else {
            break;
        }
    }
    count
}

/// Look up the plain text of a logical `(row, col)` cell, resolving horizontal spans within the row.
pub(crate) fn logical_cell_text_in_row(row_cells: &[TableCell], col: usize) -> String {
    for cell in row_cells {
        let c0 = usize::from(cell.col);
        let c_span = usize::from(cell.col_span.max(1));
        if col >= c0 && col < c0 + c_span {
            return cell.plain_text();
        }
    }
    row_cells
        .get(col)
        .map(TableCell::plain_text)
        .unwrap_or_default()
}

/// Resolve the anchor `(row, col)` covering logical `(row, col)` in a `Table`.
pub(crate) fn resolve_cell_anchor(table: &Table, row: usize, col: usize) -> Option<(usize, usize)> {
    if row >= table.rows.len() || col >= usize::from(table.col_count) {
        return None;
    }
    for (r_idx, r) in table.rows.iter().enumerate() {
        for cell in &r.cells {
            let c0 = usize::from(cell.col);
            let c_span = usize::from(cell.col_span.max(1));
            let r_span = usize::from(cell.row_span.max(1));
            if row >= r_idx && row < r_idx + r_span && col >= c0 && col < c0 + c_span {
                return Some((r_idx, c0));
            }
        }
    }
    None
}

/// Replace the text inside a `TableCell`, preserving paragraph and run style IDs where available.
pub(crate) fn set_cell_text(cell: &mut TableCell, text: impl Into<String>) {
    let text = text.into();
    let para_shape_id = cell.paragraphs.first().map_or(0, |p| p.para_shape_id);
    let char_shape_id = cell
        .paragraphs
        .first()
        .and_then(|p| p.runs.first())
        .map_or(0, |r| r.char_shape_id);
    let mut para = Paragraph {
        para_shape_id,
        ..Paragraph::default()
    };
    if !text.is_empty() {
        para.runs.push(Run::text(char_shape_id, text));
    }
    cell.paragraphs = vec![para];
}

/// Find or insert a `BorderFill` in `DocInfo` based on an existing template border fill
/// with a customized background color.
pub(crate) fn ensure_border_fill_with_bg(
    doc_info: &mut DocInfo,
    base_id: u16,
    bg: Option<ColorRef>,
) -> u16 {
    let mut candidate = doc_info.border_fill(base_id);
    candidate.background_color = bg;

    if let Some(existing) = doc_info.border_fills.iter().find(|bf| {
        bf.left == candidate.left
            && bf.right == candidate.right
            && bf.top == candidate.top
            && bf.bottom == candidate.bottom
            && bf.background_color == candidate.background_color
    }) {
        return existing.id;
    }

    let next_id = doc_info
        .border_fills
        .iter()
        .map(|b| b.id)
        .max()
        .map_or(1, |m| m.saturating_add(1));
    candidate.id = next_id;
    doc_info.border_fills.push(candidate);
    next_id
}

/// Find or insert a `CharShape` in `DocInfo` cloning `base_id` and applying optional style overrides.
pub(crate) fn ensure_char_shape_override(
    doc_info: &mut DocInfo,
    base_id: u16,
    text_color: Option<ColorRef>,
    bold: Option<bool>,
    italic: Option<bool>,
) -> u16 {
    let mut candidate = doc_info.char_shape(base_id);
    if let Some(c) = text_color {
        candidate.text_color = c;
    }
    if let Some(b) = bold {
        candidate.bold = b;
    }
    if let Some(i) = italic {
        candidate.italic = i;
    }

    if let Some(existing) = doc_info.char_shapes.iter().find(|cs| {
        cs.base_size == candidate.base_size
            && cs.bold == candidate.bold
            && cs.italic == candidate.italic
            && cs.text_color == candidate.text_color
            && cs.shade_color == candidate.shade_color
            && cs.font_ids == candidate.font_ids
    }) {
        return existing.id;
    }

    doc_info.push_char_shape(candidate)
}

/// Helper to create a clean solid-box border fill with background color in `DocInfo`.
pub(crate) fn ensure_solid_border_fill(doc_info: &mut DocInfo, bg: Option<ColorRef>) -> u16 {
    let template = BorderFill::solid_box(0, bg);
    if let Some(existing) = doc_info.border_fills.iter().find(|bf| {
        bf.left == template.left
            && bf.right == template.right
            && bf.top == template.top
            && bf.bottom == template.bottom
            && bf.background_color == template.background_color
    }) {
        return existing.id;
    }
    let next_id = doc_info
        .border_fills
        .iter()
        .map(|b| b.id)
        .max()
        .map_or(1, |m| m.saturating_add(1));
    doc_info
        .border_fills
        .push(BorderFill::solid_box(next_id, bg));
    next_id
}

/// Helper to create a bold `CharShape` (e.g. for headers/totals) in `DocInfo`.
pub(crate) fn ensure_bold_char_shape(doc_info: &mut DocInfo) -> u16 {
    let base = CharShape {
        bold: true,
        ..CharShape::default()
    };
    if let Some(existing) = doc_info.char_shapes.iter().find(|cs| {
        cs.bold && !cs.italic && cs.text_color == base.text_color && cs.base_size == base.base_size
    }) {
        return existing.id;
    }
    doc_info.push_char_shape(base)
}

//! Publication-grade axis tick positioning, logarithmic & date-time tick solvers,
//! and Korean / SI compact number formatters.
//!
//! Implements the **Talbot–Lin–Hanrahan (2010) Extended Wilkinson Nice-Tick Algorithm**
//! (*"An Extension of Wilkinson's Algorithm for Positioning Tick Labels on Axes"*,
//! IEEE TVCG 2010), optimizing four perceptual quality criteria — simplicity, coverage,
//! density, and legibility — using branch-and-bound pruning. Also provides:
//! - Logarithmic major & minor sub-tick solvers (base 10, base 2, or custom base > 1)
//! - Pure-Rust Gregorian calendar & Korean/ISO date-time axis tick generation (100% `wasm32`-safe)
//! - Korean compact (`1.2억`, `3,500만`, `2.4조`) and SI compact (`1.5M`, `250K`) formatters
//! - Axis label orientation & collision-aware stride planning

use crate::ooxml_chart::layout::estimate_text_width;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

// ============================================================================
// Constants & Default Nice-Number Preferences
// ============================================================================

/// Default preferred step base set `Q` from Talbot–Lin–Hanrahan (2010),
/// ordered from most aesthetically simple (`1`, `5`, `2`) to acceptable (`2.5`, `4`, `3`).
pub const DEFAULT_WILKINSON_Q: [f64; 6] = [1.0, 5.0, 2.0, 2.5, 4.0, 3.0];

/// Extended nice-number set adding `1.5` and `2.5` for tight financial & percentage axes.
pub const FINANCIAL_WILKINSON_Q: [f64; 7] = [1.0, 5.0, 2.0, 2.5, 4.0, 3.0, 1.5];

/// Epsilon used to decide whether a tick value is effectively an integer or zero.
const TICK_EPS: f64 = 1e-10;

/// Maximum outer `j` skip multiplier explored during Wilkinson branch-and-bound search.
const MAX_WILKINSON_J: usize = 32;

/// Maximum inner `k` (tick count) explored during Wilkinson branch-and-bound search.
const MAX_WILKINSON_K: usize = 40;

// ============================================================================
// Number Formatting (Korean Compact, SI Compact, Percent, Currency, General)
// ============================================================================

/// Publication-grade numeric label formatting styles.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NumberFormatStyle {
    /// Clean general number without trailing decimal noise (`1,250`, `0.25`, `-40`).
    #[default]
    General,
    /// Fixed decimal precision without thousands separators (`12.30`).
    Fixed { decimals: usize },
    /// Thousands comma grouping with fixed decimal precision (`1,234.50`).
    Comma { decimals: usize },
    /// Percentage formatting (`12.3%`). When `input_is_fraction` is `true`, `0.123` -> `"12.3%"`.
    Percent {
        decimals: usize,
        input_is_fraction: bool,
    },
    /// Scientific notation (`1.25×10⁴` or `1.25E+04`).
    Scientific { decimals: usize, unicode_exp: bool },
    /// SI compact suffixes (`1.5M`, `250K`, `3.2B`, `1.1T`).
    SiCompact { decimals: usize },
    /// Korean compact units (`1.2억`, `3,500만`, `2.5조`).
    KoreanCompact { decimals: usize },
    /// Korean Won compact currency (`₩1.2억`, `₩3,500만`).
    KoreanWonCompact { decimals: usize },
    /// Prefixed currency with comma grouping (`$1,250.00`, `₩25,000`).
    Currency { symbol: String, decimals: usize },
    /// Accounting format placing negatives in parentheses (`($1,250)`).
    Accounting { symbol: String, decimals: usize },
}

/// Format an unsigned integer with standard ASCII comma grouping (`1234567` -> `"1,234,567"`).
pub fn format_comma_u64(n: u64) -> String {
    let digits = n.to_string();
    let bytes = digits.as_bytes();
    let len = bytes.len();
    if len <= 3 {
        return digits;
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    let first_group = len % 3;
    let start = if first_group == 0 { 3 } else { first_group };
    out.push_str(&digits[..start]);
    let mut idx = start;
    while idx < len {
        out.push(',');
        out.push_str(&digits[idx..idx + 3]);
        idx += 3;
    }
    out
}

/// Normalize near-zero floats so `-0.0` never appears on an axis.
#[inline]
pub fn clean_zero(v: f64) -> f64 {
    if !v.is_finite() || v.abs() < 1e-12 {
        0.0
    } else {
        v
    }
}

/// Trim trailing decimal zeroes while keeping at least the integer part (`"1.50"` -> `"1.5"`, `"2.00"` -> `"2"`).
pub fn trim_decimal_zeros(raw: &str) -> String {
    if !raw.contains('.') {
        return raw.to_string();
    }
    let trimmed = raw.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Format a floating-point value with comma thousands grouping and exact decimal places.
pub fn format_comma_float(value: f64, decimals: usize, trim_trailing: bool) -> String {
    let v = clean_zero(value);
    if !v.is_finite() {
        return "0".to_string();
    }
    let neg = v < 0.0;
    let abs_v = v.abs();
    let dec = decimals.min(10);

    // Format at requested precision first so rounding carries into the integer part cleanly.
    let formatted = format!("{abs_v:.dec$}");
    let (int_part, frac_part) = match formatted.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (formatted.as_str(), None),
    };

    let grouped_int = if let Ok(parsed) = int_part.parse::<u64>() {
        format_comma_u64(parsed)
    } else {
        group_digit_str(int_part)
    };

    let mut out = String::with_capacity(grouped_int.len() + dec + 3);
    if neg && !(grouped_int == "0" && frac_part.is_none_or(|f| f.bytes().all(|b| b == b'0'))) {
        out.push('-');
    }
    out.push_str(&grouped_int);

    if let Some(frac) = frac_part {
        let kept = if trim_trailing {
            frac.trim_end_matches('0')
        } else {
            frac
        };
        if !kept.is_empty() {
            out.push('.');
            out.push_str(kept);
        }
    }
    out
}

/// Comma-group an arbitrary-length ASCII digit string (fallback for values > `u64::MAX`).
fn group_digit_str(digits: &str) -> String {
    let len = digits.len();
    if len <= 3 {
        return digits.to_string();
    }
    let mut out = String::with_capacity(len + (len - 1) / 3);
    let rem = len % 3;
    let first = if rem == 0 { 3 } else { rem };
    out.push_str(&digits[..first]);
    let mut pos = first;
    while pos < len {
        out.push(',');
        out.push_str(&digits[pos..pos + 3]);
        pos += 3;
    }
    out
}

/// Format a number using Korean compact magnitude units (`조` = 10¹², `억` = 10⁸, `만` = 10⁴).
///
/// Examples:
/// - `120_000_000.0` (decimals=1) -> `"1.2억"`
/// - `35_000_000.0` (decimals=1) -> `"3,500만"`
/// - `2_500_000_000_000.0` (decimals=1) -> `"2.5조"`
/// - `8_500.0` (decimals=1) -> `"8,500"`
pub fn format_korean_compact(value: f64, decimals: usize) -> String {
    let v = clean_zero(value);
    if !v.is_finite() {
        return "0".to_string();
    }
    let abs_v = v.abs();
    let sign = if v < 0.0 { "-" } else { "" };

    const JO: f64 = 1e12;
    const EOK: f64 = 1e8;
    const MAN: f64 = 1e4;

    if abs_v >= JO {
        let scaled = abs_v / JO;
        let num = format_comma_float(scaled, decimals, true);
        format!("{sign}{num}조")
    } else if abs_v >= EOK {
        let scaled = abs_v / EOK;
        let num = format_comma_float(scaled, decimals, true);
        format!("{sign}{num}억")
    } else if abs_v >= MAN {
        let scaled = abs_v / MAN;
        let num = format_comma_float(scaled, decimals, true);
        format!("{sign}{num}만")
    } else {
        let num = format_comma_float(abs_v, decimals, true);
        if num == "0" {
            "0".to_string()
        } else {
            format!("{sign}{num}")
        }
    }
}

/// Format a number using SI / financial compact suffixes (`T`, `B`, `M`, `K`, `m`, `µ`).
///
/// Examples:
/// - `1_500_000.0` (decimals=1) -> `"1.5M"`
/// - `250_000.0` (decimals=1) -> `"250K"`
/// - `3_250_000_000.0` (decimals=2) -> `"3.25B"`
/// - `0.0045` (decimals=1) -> `"4.5m"` (only when `< 0.01 && > 0`)
pub fn format_si_compact(value: f64, decimals: usize) -> String {
    let v = clean_zero(value);
    if !v.is_finite() {
        return "0".to_string();
    }
    let abs_v = v.abs();
    if abs_v == 0.0 {
        return "0".to_string();
    }
    let sign = if v < 0.0 { "-" } else { "" };

    if abs_v >= 1e12 {
        let num = format_comma_float(abs_v / 1e12, decimals, true);
        format!("{sign}{num}T")
    } else if abs_v >= 1e9 {
        let num = format_comma_float(abs_v / 1e9, decimals, true);
        format!("{sign}{num}B")
    } else if abs_v >= 1e6 {
        let num = format_comma_float(abs_v / 1e6, decimals, true);
        format!("{sign}{num}M")
    } else if abs_v >= 1e3 {
        let num = format_comma_float(abs_v / 1e3, decimals, true);
        format!("{sign}{num}K")
    } else if (1e-6..1e-3).contains(&abs_v) {
        let num = format_comma_float(abs_v * 1e6, decimals, true);
        format!("{sign}{num}µ")
    } else if (1e-3..1e-2).contains(&abs_v) {
        let num = format_comma_float(abs_v * 1e3, decimals, true);
        format!("{sign}{num}m")
    } else {
        let num = format_comma_float(abs_v, decimals, true);
        if num == "0" {
            "0".to_string()
        } else {
            format!("{sign}{num}")
        }
    }
}

/// Format a percentage value (`12.3%`).
pub fn format_percent_pro(value: f64, decimals: usize, input_is_fraction: bool) -> String {
    let v = clean_zero(if input_is_fraction {
        value * 100.0
    } else {
        value
    });
    let dec = decimals.min(6);
    let raw = format!("{v:.dec$}");
    let clean = if dec == 0 {
        raw
    } else if v == 0.0 {
        format!("{:.dec$}", 0.0)
    } else {
        raw
    };
    format!("{clean}%")
}

/// Convert an ASCII integer exponent into Unicode superscript characters (`-3` -> `"⁻³"`, `12` -> `"¹²"`).
pub fn to_unicode_superscript(exp: i32) -> String {
    let s = exp.to_string();
    let mut out = String::with_capacity(s.len() * 3);
    for ch in s.chars() {
        let mapped = match ch {
            '-' => '⁻',
            '+' => '⁺',
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// Format a scientific-notation value (`1.25×10⁴` or `1.25E+04`).
pub fn format_scientific_pro(value: f64, decimals: usize, unicode_exp: bool) -> String {
    let v = clean_zero(value);
    if !v.is_finite() || v == 0.0 {
        return "0".to_string();
    }
    let exp = v.abs().log10().floor() as i32;
    let mantissa = v / 10.0_f64.powi(exp);
    let dec = decimals.min(8);
    let m_str = trim_decimal_zeros(&format!("{mantissa:.dec$}"));
    if unicode_exp {
        if m_str == "1" {
            format!("10{}", to_unicode_superscript(exp))
        } else if m_str == "-1" {
            format!("-10{}", to_unicode_superscript(exp))
        } else {
            format!("{m_str}×10{}", to_unicode_superscript(exp))
        }
    } else {
        let sign = if exp >= 0 { "+" } else { "-" };
        format!("{m_str}E{sign}{:02}", exp.unsigned_abs())
    }
}

/// Format any numeric value using the selected [`NumberFormatStyle`].
pub fn format_number_pro(value: f64, style: &NumberFormatStyle) -> String {
    let v = clean_zero(value);
    if !v.is_finite() {
        return "0".to_string();
    }
    match style {
        NumberFormatStyle::General => {
            let abs_v = v.abs();
            if abs_v == 0.0 {
                "0".to_string()
            } else if abs_v >= 1e9 || abs_v < 1e-4 {
                format_scientific_pro(v, 2, true)
            } else if (v - v.round()).abs() < 1e-9 && abs_v < 1e12 {
                format_comma_float(v.round(), 0, true)
            } else {
                let dec = if abs_v >= 100.0 {
                    1
                } else if abs_v >= 1.0 {
                    2
                } else {
                    4
                };
                format_comma_float(v, dec, true)
            }
        }
        NumberFormatStyle::Fixed { decimals } => {
            let dec = (*decimals).min(10);
            format!("{v:.dec$}")
        }
        NumberFormatStyle::Comma { decimals } => format_comma_float(v, *decimals, false),
        NumberFormatStyle::Percent {
            decimals,
            input_is_fraction,
        } => format_percent_pro(v, *decimals, *input_is_fraction),
        NumberFormatStyle::Scientific {
            decimals,
            unicode_exp,
        } => format_scientific_pro(v, *decimals, *unicode_exp),
        NumberFormatStyle::SiCompact { decimals } => format_si_compact(v, *decimals),
        NumberFormatStyle::KoreanCompact { decimals } => format_korean_compact(v, *decimals),
        NumberFormatStyle::KoreanWonCompact { decimals } => {
            if v < 0.0 {
                format!("-₩{}", format_korean_compact(v.abs(), *decimals))
            } else {
                format!("₩{}", format_korean_compact(v, *decimals))
            }
        }
        NumberFormatStyle::Currency { symbol, decimals } => {
            if v < 0.0 {
                format!("-{symbol}{}", format_comma_float(v.abs(), *decimals, false))
            } else {
                format!("{symbol}{}", format_comma_float(v, *decimals, false))
            }
        }
        NumberFormatStyle::Accounting { symbol, decimals } => {
            if v < 0.0 {
                format!(
                    "({symbol}{})",
                    format_comma_float(v.abs(), *decimals, false)
                )
            } else if v == 0.0 {
                format!("{symbol}-")
            } else {
                format!("{symbol}{}", format_comma_float(v, *decimals, false))
            }
        }
    }
}

// ============================================================================
// Talbot–Lin–Hanrahan (2010) Extended Wilkinson Nice-Tick Algorithm
// ============================================================================

/// Scoring weights `(w_simplicity, w_coverage, w_density, w_legibility)` for
/// Talbot–Lin–Hanrahan Extended Wilkinson optimization.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WilkinsonWeights {
    pub simplicity: f64,
    pub coverage: f64,
    pub density: f64,
    pub legibility: f64,
}

impl Default for WilkinsonWeights {
    fn default() -> Self {
        // Canonical weights from Talbot, Lin, and Hanrahan (2010), Section 4.
        Self {
            simplicity: 0.25,
            coverage: 0.20,
            density: 0.50,
            legibility: 0.05,
        }
    }
}

impl WilkinsonWeights {
    /// Publication preset emphasizing clean rounded bounds and strict legibility.
    pub const fn publication() -> Self {
        Self {
            simplicity: 0.25,
            coverage: 0.20,
            density: 0.40,
            legibility: 0.15,
        }
    }

    #[inline]
    pub fn combine(&self, s: f64, c: f64, d: f64, l: f64) -> f64 {
        self.simplicity * s + self.coverage * c + self.density * d + self.legibility * l
    }
}

/// Configuration for the Extended Wilkinson Nice-Tick solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WilkinsonConfig {
    /// Target number of major ticks (`m` in Talbot et al.).
    pub target_ticks: usize,
    /// Minimum allowed major ticks (clamped >= 2).
    pub min_ticks: usize,
    /// Maximum allowed major ticks.
    pub max_ticks: usize,
    /// When `true`, strictly guarantees `axis_min <= dmin && axis_max >= dmax`.
    pub only_loose: bool,
    /// Force zero (`0.0`) inside the solved axis domain.
    pub include_zero: bool,
    /// Preferred nice-number base set `Q`.
    pub nice_numbers: Vec<f64>,
    /// Four-criterion scoring weights.
    pub weights: WilkinsonWeights,
    /// Axis length in CSS pixels used by the legibility scorer.
    pub axis_length_px: f64,
    /// Tick label font size in CSS pixels used by the legibility scorer.
    pub font_size_px: f64,
    /// Whether tick labels are laid out horizontally along the axis (X-axis = `true`, Y-axis = `false`).
    pub is_horizontal_axis: bool,
    /// Number formatter used to estimate actual tick label widths during legibility scoring.
    pub format: NumberFormatStyle,
    /// Number of minor sub-divisions per major interval (0 disables minor ticks).
    pub minor_subdivisions: usize,
}

impl Default for WilkinsonConfig {
    fn default() -> Self {
        Self {
            target_ticks: 6,
            min_ticks: 2,
            max_ticks: 12,
            only_loose: true,
            include_zero: false,
            nice_numbers: DEFAULT_WILKINSON_Q.to_vec(),
            weights: WilkinsonWeights::publication(),
            axis_length_px: 300.0,
            font_size_px: 10.0,
            is_horizontal_axis: false,
            format: NumberFormatStyle::General,
            minor_subdivisions: 0,
        }
    }
}

impl WilkinsonConfig {
    /// Preset for a vertical value axis with loose bounds and zero baseline.
    pub fn vertical_bar_axis(axis_height_px: f64, target_ticks: usize) -> Self {
        Self {
            target_ticks: target_ticks.clamp(2, 16),
            only_loose: true,
            include_zero: true,
            axis_length_px: axis_height_px.max(40.0),
            is_horizontal_axis: false,
            ..Self::default()
        }
    }

    /// Preset for a horizontal numeric axis (e.g., Scatter X-axis or Horizontal Bar value axis).
    pub fn horizontal_value_axis(axis_width_px: f64, target_ticks: usize) -> Self {
        Self {
            target_ticks: target_ticks.clamp(2, 16),
            only_loose: true,
            include_zero: false,
            axis_length_px: axis_width_px.max(60.0),
            is_horizontal_axis: true,
            ..Self::default()
        }
    }
}

/// A single resolved major tick mark with its formatted label and normalized axis position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TickMarkItem {
    pub value: f64,
    pub norm: f64,
    pub label: String,
    pub is_zero: bool,
}

/// A single resolved minor sub-tick mark between major ticks.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MinorTickItem {
    pub value: f64,
    pub norm: f64,
}

/// Complete quality score breakdown for an Extended Wilkinson solution.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WilkinsonScoreBreakdown {
    pub simplicity: f64,
    pub coverage: f64,
    pub density: f64,
    pub legibility: f64,
    pub total: f64,
}

/// Output of the Extended Wilkinson Nice-Tick solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NiceTickResult {
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub ticks: Vec<TickMarkItem>,
    pub minor_ticks: Vec<MinorTickItem>,
    pub score: WilkinsonScoreBreakdown,
    pub chosen_q: f64,
    pub chosen_j: usize,
    pub reversed: bool,
}

impl NiceTickResult {
    /// Map a data value linearly to `[0.0, 1.0]` on this solved scale.
    pub fn value_to_norm(&self, value: f64) -> f64 {
        if !value.is_finite() {
            return 0.0;
        }
        let span = self.max - self.min;
        if span.abs() < 1e-18 {
            return 0.5;
        }
        let t = (value - self.min) / span;
        if self.reversed { 1.0 - t } else { t }
    }

    /// Map a data value linearly to `[0.0, 1.0]` clamped to the plot bounds.
    pub fn value_to_norm_clamped(&self, value: f64) -> f64 {
        self.value_to_norm(value).clamp(0.0, 1.0)
    }

    /// Inverse mapping from normalized `[0.0, 1.0]` position back to data space.
    pub fn norm_to_value(&self, norm: f64) -> f64 {
        let t = if self.reversed { 1.0 - norm } else { norm };
        self.min + t * (self.max - self.min)
    }

    /// Extract raw tick values as a `Vec<f64>`.
    pub fn tick_values(&self) -> Vec<f64> {
        self.ticks.iter().map(|t| t.value).collect()
    }

    /// Normalized position of `0.0` if zero lies within `[min, max]`.
    pub fn zero_norm(&self) -> Option<f64> {
        if self.min <= 1e-12 && self.max >= -1e-12 {
            Some(self.value_to_norm_clamped(0.0))
        } else {
            None
        }
    }
}

/// Simplicity score `s(q, Q, j, lmin, lmax, lstep)` from Talbot–Lin–Hanrahan (2010).
///
/// Prefers earlier elements of `Q` (e.g. `1`, `5`, `2`), smaller skip multipliers `j`,
/// and labeling schemes that explicitly include `0` as a tick mark.
pub fn wilkinson_simplicity(
    q_idx: usize,
    q_len: usize,
    j: usize,
    lmin: f64,
    lmax: f64,
    lstep: f64,
) -> f64 {
    let eps = TICK_EPS;
    let n = q_len.max(1) as f64;
    let i = (q_idx + 1) as f64;
    let v = if (lmin % lstep).abs() < eps || (lstep - (lmin % lstep).abs()).abs() < eps {
        if lmin <= eps && lmax >= -eps {
            1.0
        } else {
            0.0
        }
    } else {
        0.0
    };
    let denom = if n > 1.0 { n - 1.0 } else { 1.0 };
    1.0 - (i - 1.0) / denom - (j as f64) + v
}

/// Upper bound `s_max(q, Q, j)` for branch-and-bound pruning.
pub fn wilkinson_simplicity_max(q_idx: usize, q_len: usize, j: usize) -> f64 {
    let n = q_len.max(1) as f64;
    let i = (q_idx + 1) as f64;
    let denom = if n > 1.0 { n - 1.0 } else { 1.0 };
    1.0 - (i - 1.0) / denom - (j as f64) + 1.0
}

/// Coverage score `c(dmin, dmax, lmin, lmax)` penalizing excessive whitespace outside `[dmin, dmax]`.
pub fn wilkinson_coverage(dmin: f64, dmax: f64, lmin: f64, lmax: f64) -> f64 {
    let range = (dmax - dmin).abs();
    if range <= 1e-18 {
        return 1.0;
    }
    let a = dmax - lmax;
    let b = dmin - lmin;
    let denom = 0.1 * range;
    1.0 - 0.5 * (a * a + b * b) / (denom * denom)
}

/// Upper bound `c_max(dmin, dmax, span)` when label span is `span = lmax - lmin`.
pub fn wilkinson_coverage_max(dmin: f64, dmax: f64, span: f64) -> f64 {
    let range = (dmax - dmin).abs();
    if range <= 1e-18 {
        return 1.0;
    }
    if span > range {
        let half = (span - range) * 0.5;
        let denom = 0.1 * range;
        1.0 - (half * half) / (denom * denom)
    } else {
        1.0
    }
}

/// Density score `d(k, m, dmin, dmax, lmin, lmax)` measuring how closely tick density matches target `m`.
pub fn wilkinson_density(k: usize, m: usize, dmin: f64, dmax: f64, lmin: f64, lmax: f64) -> f64 {
    let span = (lmax - lmin).abs();
    let range = (dmax - dmin).abs();
    if span <= 1e-18 || range <= 1e-18 || k <= 1 || m <= 1 {
        return 0.0;
    }
    let r = ((k - 1) as f64) / span;
    let rt = ((m - 1) as f64) / range;
    let ratio_a = r / rt;
    let ratio_b = rt / r;
    2.0 - ratio_a.max(ratio_b)
}

/// Upper bound `d_max(k, m)` for branch-and-bound pruning.
pub fn wilkinson_density_max(k: usize, m: usize) -> f64 {
    if k >= m && m > 1 {
        2.0 - ((k - 1) as f64) / ((m - 1) as f64)
    } else {
        1.0
    }
}

/// Legibility score `l(lmin, lmax, lstep, ...)` evaluating actual formatted label overlap and spacing.
///
/// Returns a value in `[0.0, 1.0]` where `1.0` means zero overlap with comfortable breathing room,
/// smoothly degrading toward `0.0` if adjacent labels crowd or collide.
pub fn wilkinson_legibility(
    lmin: f64,
    lmax: f64,
    lstep: f64,
    k: usize,
    config: &WilkinsonConfig,
) -> f64 {
    if k <= 1 || lstep <= 0.0 || !lstep.is_finite() {
        return 0.0;
    }
    let axis_len = config.axis_length_px.max(20.0);
    let pitch_px = axis_len / ((k - 1) as f64);

    // Estimate worst-case label extent along the axis direction.
    let mut max_extent = 0.0_f64;
    let sample_count = k.min(16);
    for idx in 0..sample_count {
        let tick_idx = if sample_count == k {
            idx
        } else {
            (idx * (k - 1)) / (sample_count - 1).max(1)
        };
        let val = clean_zero(lmin + (tick_idx as f64) * lstep);
        let label = format_number_pro(val, &config.format);
        let extent = if config.is_horizontal_axis {
            estimate_text_width(&label, config.font_size_px) + 6.0
        } else {
            config.font_size_px * 1.35 + 4.0
        };
        if extent > max_extent {
            max_extent = extent;
        }
    }

    if max_extent <= 1e-6 {
        return 1.0;
    }

    // Also inspect whether tick step has clean decimal representation (short labels beat long decimals).
    let span_ok = (lmax - lmin).is_finite();
    if !span_ok {
        return 0.0;
    }

    let ratio = pitch_px / max_extent;
    if ratio >= 1.4 {
        1.0
    } else if ratio >= 1.0 {
        0.75 + 0.25 * ((ratio - 1.0) / 0.4)
    } else if ratio >= 0.65 {
        0.15 + 0.60 * ((ratio - 0.65) / 0.35)
    } else {
        (ratio * 0.2).clamp(0.0, 0.15)
    }
}

/// Solve optimal axis ticks using the **Talbot–Lin–Hanrahan Extended Wilkinson Algorithm**.
///
/// Always returns finite, monotonically ordered ticks with at least 2 tick marks.
/// When `config.only_loose` is `true`, guarantees `result.min <= dmin && result.max >= dmax`.
pub fn solve_wilkinson_ticks(
    dmin_raw: f64,
    dmax_raw: f64,
    config: &WilkinsonConfig,
) -> NiceTickResult {
    let mut dmin = if dmin_raw.is_finite() { dmin_raw } else { 0.0 };
    let mut dmax = if dmax_raw.is_finite() { dmax_raw } else { 1.0 };
    let reversed = dmin > dmax;
    if reversed {
        std::mem::swap(&mut dmin, &mut dmax);
    }

    if config.include_zero {
        dmin = dmin.min(0.0);
        dmax = dmax.max(0.0);
    }

    // Handle degenerate zero-span domains cleanly.
    if (dmax - dmin).abs() < 1e-14 {
        if dmin.abs() < 1e-14 {
            dmin = 0.0;
            dmax = 1.0;
        } else if dmin > 0.0 {
            if config.include_zero {
                dmin = 0.0;
                dmax *= 1.2;
            } else {
                let pad = dmin.abs() * 0.2;
                dmin -= pad;
                dmax += pad;
            }
        } else if config.include_zero {
            dmin *= 1.2;
            dmax = 0.0;
        } else {
            let pad = dmin.abs() * 0.2;
            dmin -= pad;
            dmax += pad;
        }
    }

    let q_slice: &[f64] = if config.nice_numbers.is_empty() {
        &DEFAULT_WILKINSON_Q
    } else {
        &config.nice_numbers
    };
    let q_len = q_slice.len();
    let m = config.target_ticks.clamp(2, 24);
    let min_k = config.min_ticks.clamp(2, m);
    let max_k = config.max_ticks.max(m + 2).min(MAX_WILKINSON_K);
    let weights = config.weights;

    let mut best_score = f64::NEG_INFINITY;
    let mut best: Option<(f64, f64, f64, f64, usize, WilkinsonScoreBreakdown)> = None;

    // Outer loop over step skip multiplier `j = 1, 2, ...`
    for j in 1..=MAX_WILKINSON_J {
        let mut improved_or_viable_j = false;
        for (q_idx, &q) in q_slice.iter().enumerate() {
            if q <= 0.0 || !q.is_finite() {
                continue;
            }
            let sm = wilkinson_simplicity_max(q_idx, q_len, j);
            if weights.combine(sm, 1.0, 1.0, 1.0) < best_score {
                continue;
            }
            improved_or_viable_j = true;

            for k in min_k..=max_k {
                let dm = wilkinson_density_max(k, m);
                if weights.combine(sm, 1.0, dm, 1.0) < best_score {
                    continue;
                }

                let delta = (dmax - dmin) / ((k + 1) as f64) / ((j as f64) * q);
                if delta <= 0.0 || !delta.is_finite() {
                    continue;
                }
                let mut z = delta.log10().ceil() as i32;
                let z_limit = z + 16;

                while z <= z_limit {
                    let step = (j as f64) * q * 10.0_f64.powi(z);
                    if !step.is_finite() || step <= 0.0 {
                        break;
                    }
                    let span = step * ((k - 1) as f64);
                    let cm = wilkinson_coverage_max(dmin, dmax, span);
                    if weights.combine(sm, cm, dm, 1.0) < best_score {
                        // Once `span` grows larger than `dmax - dmin`, `cm` decreases monotonically with `z`.
                        if span > (dmax - dmin) {
                            break;
                        }
                        z += 1;
                        continue;
                    }

                    let min_start =
                        (dmax / step).floor() * (j as f64) - ((k - 1) as f64) * (j as f64);
                    let max_start = (dmin / step).ceil() * (j as f64);

                    if min_start > max_start + 1e-9 {
                        z += 1;
                        continue;
                    }

                    let start_lo = min_start.ceil() as i64;
                    let start_hi = max_start.floor() as i64;

                    // Guard against absurdly wide integer loops on pathological inputs.
                    if start_hi.saturating_sub(start_lo) > 512 {
                        z += 1;
                        continue;
                    }

                    for start in start_lo..=start_hi {
                        let lmin = (start as f64) * (step / (j as f64));
                        let lmax = lmin + step * ((k - 1) as f64);

                        // Loose bound check: must completely cover `[dmin, dmax]`.
                        let tol = step * 1e-7;
                        if config.only_loose && (lmin > dmin + tol || lmax < dmax - tol) {
                            continue;
                        }

                        let s = wilkinson_simplicity(q_idx, q_len, j, lmin, lmax, step);
                        let c = wilkinson_coverage(dmin, dmax, lmin, lmax);
                        let d = wilkinson_density(k, m, dmin, dmax, lmin, lmax);

                        // Prune before legibility evaluation if even legibility == 1.0 cannot beat best.
                        if weights.combine(s, c, d, 1.0) < best_score {
                            continue;
                        }

                        let l = wilkinson_legibility(lmin, lmax, step, k, config);
                        let total = weights.combine(s, c, d, l);
                        if total > best_score {
                            best_score = total;
                            best = Some((
                                clean_zero(lmin),
                                clean_zero(lmax),
                                step,
                                q,
                                j,
                                WilkinsonScoreBreakdown {
                                    simplicity: s,
                                    coverage: c,
                                    density: d,
                                    legibility: l,
                                    total,
                                },
                            ));
                        }
                    }

                    z += 1;
                }
            }
        }
        if !improved_or_viable_j && best.is_some() {
            break;
        }
    }

    // Fallback: classic nice-number loose ceiling/floor if branch-and-bound found nothing
    // (for instance when `max_ticks` is very tight).
    let (lmin, lmax, step, chosen_q, chosen_j, score) = best.unwrap_or_else(|| {
        let raw_step = (dmax - dmin) / ((m - 1).max(1) as f64);
        let mag = 10.0_f64.powf(raw_step.log10().floor());
        let norm = raw_step / mag;
        let q = if norm <= 1.0 {
            1.0
        } else if norm <= 2.0 {
            2.0
        } else if norm <= 2.5 {
            2.5
        } else if norm <= 5.0 {
            5.0
        } else {
            10.0
        };
        let step = q * mag;
        let lmin = clean_zero((dmin / step).floor() * step);
        let lmax = clean_zero((dmax / step).ceil() * step);
        let k = (((lmax - lmin) / step).round() as usize + 1).max(2);
        let s = wilkinson_simplicity(0, q_len, 1, lmin, lmax, step);
        let c = wilkinson_coverage(dmin, dmax, lmin, lmax);
        let d = wilkinson_density(k, m, dmin, dmax, lmin, lmax);
        let l = wilkinson_legibility(lmin, lmax, step, k, config);
        let total = weights.combine(s, c, d, l);
        (
            lmin,
            lmax,
            step,
            q,
            1,
            WilkinsonScoreBreakdown {
                simplicity: s,
                coverage: c,
                density: d,
                legibility: l,
                total,
            },
        )
    });

    build_nice_tick_result(
        lmin, lmax, step, chosen_q, chosen_j, score, reversed, config,
    )
}

/// Build a [`NiceTickResult`] with formatted major ticks and optional minor sub-ticks.
#[allow(clippy::too_many_arguments)]
pub fn build_nice_tick_result(
    min: f64,
    max: f64,
    step: f64,
    chosen_q: f64,
    chosen_j: usize,
    score: WilkinsonScoreBreakdown,
    reversed: bool,
    config: &WilkinsonConfig,
) -> NiceTickResult {
    let safe_step = if step.is_finite() && step > 0.0 {
        step
    } else {
        ((max - min).abs() / 4.0).max(1.0)
    };
    let span = (max - min).max(safe_step);
    let count = ((span / safe_step).round() as usize + 1).clamp(2, 64);

    let mut ticks = Vec::with_capacity(count);
    for i in 0..count {
        let raw_val = if i + 1 == count {
            max
        } else {
            min + (i as f64) * safe_step
        };
        let val = clean_zero(raw_val);
        let t = (val - min) / span;
        let norm = if reversed { 1.0 - t } else { t };
        ticks.push(TickMarkItem {
            value: val,
            norm: norm.clamp(0.0, 1.0),
            label: format_number_pro(val, &config.format),
            is_zero: val.abs() <= safe_step * 1e-7,
        });
    }

    let minor_ticks = if config.minor_subdivisions >= 2 {
        generate_linear_minor_ticks(min, max, safe_step, config.minor_subdivisions, reversed)
    } else {
        Vec::new()
    };

    NiceTickResult {
        min: clean_zero(min),
        max: clean_zero(max),
        step: safe_step,
        ticks,
        minor_ticks,
        score,
        chosen_q,
        chosen_j,
        reversed,
    }
}

/// Generate evenly spaced minor sub-ticks between major tick intervals.
pub fn generate_linear_minor_ticks(
    min: f64,
    max: f64,
    major_step: f64,
    subdivisions: usize,
    reversed: bool,
) -> Vec<MinorTickItem> {
    if subdivisions < 2 || major_step <= 0.0 || !major_step.is_finite() {
        return Vec::new();
    }
    let span = max - min;
    if span <= 1e-18 || !span.is_finite() {
        return Vec::new();
    }
    let major_intervals = (span / major_step).round().max(1.0) as usize;
    let minor_step = major_step / (subdivisions as f64);
    let mut out = Vec::with_capacity(major_intervals * (subdivisions - 1));

    for maj in 0..major_intervals {
        let base = min + (maj as f64) * major_step;
        for sub in 1..subdivisions {
            let val = clean_zero(base + (sub as f64) * minor_step);
            if val <= min + 1e-12 || val >= max - 1e-12 {
                continue;
            }
            let t = ((val - min) / span).clamp(0.0, 1.0);
            out.push(MinorTickItem {
                value: val,
                norm: if reversed { 1.0 - t } else { t },
            });
        }
    }
    out
}

// ============================================================================
// Logarithmic Axis Ticks (Base 10, Base 2, or Custom Base with Minor Sub-Ticks)
// ============================================================================

/// Logarithmic axis base selector.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogBase {
    #[default]
    Base10,
    Base2,
    Custom(f64),
}

impl LogBase {
    /// Numeric base value guaranteed `> 1.0`.
    pub fn as_f64(self) -> f64 {
        match self {
            Self::Base10 => 10.0,
            Self::Base2 => 2.0,
            Self::Custom(b) if b.is_finite() && b > 1.0001 => b,
            Self::Custom(_) => 10.0,
        }
    }
}

/// Formatting mode for logarithmic major tick labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLabelStyle {
    /// Powers with Unicode superscripts (`10⁰`, `10¹`, `10²`, `2⁴`).
    SuperscriptPower,
    /// Clean plain numbers for moderate exponents, falling back to superscripts for extreme scales.
    #[default]
    AutoCompact,
    /// Delegate to a [`NumberFormatStyle`].
    Formatted,
}

/// Axis scale mode selectable on primary or secondary axes.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AxisScaleMode {
    #[default]
    Linear,
    Logarithmic(LogBase),
}

/// Configuration for logarithmic axis tick solving.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogTickConfig {
    pub base: LogBase,
    pub max_major_ticks: usize,
    pub include_minor_ticks: bool,
    pub label_style: LogLabelStyle,
    pub number_format: NumberFormatStyle,
    pub reversed: bool,
}

impl Default for LogTickConfig {
    fn default() -> Self {
        Self {
            base: LogBase::Base10,
            max_major_ticks: 10,
            include_minor_ticks: true,
            label_style: LogLabelStyle::AutoCompact,
            number_format: NumberFormatStyle::General,
            reversed: false,
        }
    }
}

/// Output of the logarithmic axis tick solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogTickResult {
    pub base: f64,
    pub min_exp: i32,
    pub max_exp: i32,
    pub min_value: f64,
    pub max_value: f64,
    pub exp_stride: i32,
    pub major_ticks: Vec<TickMarkItem>,
    pub minor_ticks: Vec<MinorTickItem>,
    pub reversed: bool,
}

impl LogTickResult {
    /// Map a strictly positive value to `[0.0, 1.0]` in log space; returns `None` for `<= 0` or non-finite.
    pub fn value_to_norm(&self, value: f64) -> Option<f64> {
        if !value.is_finite() || value <= 0.0 {
            return None;
        }
        let log_min = f64::from(self.min_exp);
        let log_max = f64::from(self.max_exp);
        let span = log_max - log_min;
        if span.abs() < 1e-12 {
            return Some(0.5);
        }
        let lv = value.log(self.base);
        let t = (lv - log_min) / span;
        Some(if self.reversed { 1.0 - t } else { t })
    }

    /// Map a normalized `[0.0, 1.0]` coordinate back into positive data space.
    pub fn norm_to_value(&self, norm: f64) -> f64 {
        let t = if self.reversed { 1.0 - norm } else { norm };
        let exp = f64::from(self.min_exp) + t * f64::from(self.max_exp - self.min_exp);
        self.base.powf(exp)
    }
}

/// Format a logarithmic major tick at `base^exp`.
pub fn format_log_tick_label(base: LogBase, exp: i32, config: &LogTickConfig) -> String {
    let b = base.as_f64();
    let val = b.powi(exp);
    match config.label_style {
        LogLabelStyle::SuperscriptPower => {
            let base_str = if (b - b.round()).abs() < 1e-9 {
                format!("{}", b.round() as i64)
            } else {
                trim_decimal_zeros(&format!("{b:.2}"))
            };
            format!("{base_str}{}", to_unicode_superscript(exp))
        }
        LogLabelStyle::AutoCompact => match base {
            LogBase::Base10 => {
                if (-2..=4).contains(&exp) {
                    format_number_pro(val, &NumberFormatStyle::General)
                } else {
                    format!("10{}", to_unicode_superscript(exp))
                }
            }
            LogBase::Base2 => {
                if (0..=10).contains(&exp) {
                    format_comma_u64(1u64 << (exp as u32))
                } else {
                    format!("2{}", to_unicode_superscript(exp))
                }
            }
            LogBase::Custom(_) => {
                if val.abs() >= 0.01 && val.abs() <= 1e5 {
                    format_number_pro(val, &NumberFormatStyle::General)
                } else {
                    format!(
                        "{}{}",
                        trim_decimal_zeros(&format!("{b:.2}")),
                        to_unicode_superscript(exp)
                    )
                }
            }
        },
        LogLabelStyle::Formatted => format_number_pro(val, &config.number_format),
    }
}

/// Solve logarithmic major ticks and minor sub-ticks covering positive data range `[dmin, dmax]`.
pub fn solve_log_ticks(dmin_raw: f64, dmax_raw: f64, config: &LogTickConfig) -> LogTickResult {
    let base = config.base.as_f64();
    let mut lo = if dmin_raw.is_finite() && dmin_raw > 0.0 {
        dmin_raw
    } else {
        1.0
    };
    let mut hi = if dmax_raw.is_finite() && dmax_raw > 0.0 {
        dmax_raw
    } else {
        lo * base
    };
    if lo > hi {
        std::mem::swap(&mut lo, &mut hi);
    }

    let min_exp = lo.log(base).floor() as i32;
    let mut max_exp = hi.log(base).ceil() as i32;
    if max_exp <= min_exp {
        max_exp = min_exp + 1;
    }

    let raw_span_exps = (max_exp - min_exp).max(1);
    let max_major = config.max_major_ticks.max(2) as i32;
    let exp_stride = if raw_span_exps < max_major {
        1
    } else {
        ((raw_span_exps + max_major - 2) / (max_major - 1)).max(1)
    };

    // Align max_exp upward to a clean multiple of exp_stride from min_exp.
    let remainder = (max_exp - min_exp) % exp_stride;
    if remainder != 0 {
        max_exp += exp_stride - remainder;
    }

    let total_span = f64::from(max_exp - min_exp);
    let mut major_ticks = Vec::new();
    let mut e = min_exp;
    while e <= max_exp {
        let val = base.powi(e);
        let t = (f64::from(e - min_exp) / total_span).clamp(0.0, 1.0);
        let norm = if config.reversed { 1.0 - t } else { t };
        major_ticks.push(TickMarkItem {
            value: val,
            norm,
            label: format_log_tick_label(config.base, e, config),
            is_zero: false,
        });
        e += exp_stride;
    }

    // Generate minor logarithmic sub-ticks when requested.
    let mut minor_ticks = Vec::new();
    if config.include_minor_ticks {
        if exp_stride == 1 {
            // Classic logarithmic sub-ticks inside each decade/octave.
            let sub_multipliers: Vec<f64> = match config.base {
                LogBase::Base10 => vec![2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0],
                LogBase::Base2 => vec![1.25, 1.5, 1.75],
                LogBase::Custom(b) => {
                    let count = (b.floor() as usize).clamp(2, 10);
                    (2..count).map(|k| k as f64).collect()
                }
            };
            for decade in min_exp..max_exp {
                let decade_val = base.powi(decade);
                for &m in &sub_multipliers {
                    if m >= base {
                        continue;
                    }
                    let val = decade_val * m;
                    let lv = val.log(base);
                    let t = ((lv - f64::from(min_exp)) / total_span).clamp(0.0, 1.0);
                    minor_ticks.push(MinorTickItem {
                        value: val,
                        norm: if config.reversed { 1.0 - t } else { t },
                    });
                }
            }
        } else {
            // When major ticks skip exponents, place minor ticks at skipped integer powers.
            for exp_i in min_exp..=max_exp {
                if (exp_i - min_exp) % exp_stride == 0 {
                    continue;
                }
                let val = base.powi(exp_i);
                let t = (f64::from(exp_i - min_exp) / total_span).clamp(0.0, 1.0);
                minor_ticks.push(MinorTickItem {
                    value: val,
                    norm: if config.reversed { 1.0 - t } else { t },
                });
            }
        }
    }

    LogTickResult {
        base,
        min_exp,
        max_exp,
        min_value: base.powi(min_exp),
        max_value: base.powi(max_exp),
        exp_stride,
        major_ticks,
        minor_ticks,
        reversed: config.reversed,
    }
}

// ============================================================================
// Pure-Rust Gregorian Calendar & Korean/ISO Date-Time Axis Ticks (wasm32-safe)
// ============================================================================

/// Civil Gregorian date (year, month 1..=12, day 1..=31) implemented with zero OS/time calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalendarDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl CalendarDate {
    pub const fn new(year: i32, month: u8, day: u8) -> Self {
        Self { year, month, day }
    }

    /// True if `year` is a Gregorian leap year.
    pub const fn is_leap_year(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
    }

    /// Number of days in `(year, month)`.
    pub const fn days_in_month(year: i32, month: u8) -> u8 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if Self::is_leap_year(year) {
                    29
                } else {
                    28
                }
            }
            _ => 30,
        }
    }

    /// Calendar quarter `1..=4`.
    pub const fn quarter(self) -> u8 {
        ((self.month.saturating_sub(1)) / 3) + 1
    }

    /// Convert Gregorian civil date to days since Unix epoch `1970-01-01`
    /// using Howard Hinnant's branchless proleptic Gregorian algorithm.
    pub const fn to_unix_days(self) -> i64 {
        let y = self.year as i64 - if self.month <= 2 { 1 } else { 0 };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64; // [0, 399]
        let m = self.month as u64;
        let d = self.day as u64;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
        era * 146_097 + (doe as i64) - 719_468
    }

    /// Convert days since Unix epoch `1970-01-01` back to civil Gregorian date.
    pub const fn from_unix_days(z: i64) -> Self {
        let z = z + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = (z - era * 146_097) as u64; // [0, 146096]
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
        let mp = (5 * doy + 2) / 153; // [0, 11]
        let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
        let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
        let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
        Self {
            year,
            month: m as u8,
            day: d as u8,
        }
    }

    /// Convert Excel 1900-epoch serial date (accounting for Lotus 1-2-3 leap-year bug at serial 60).
    pub fn from_excel_serial_1900(serial: f64) -> Self {
        let whole = serial.floor() as i64;
        // 1900-01-01 is serial 1 -> Unix day -25567. Serial >= 61 shifts by 1 for fake 1900-02-29.
        let unix_days = if whole >= 61 {
            whole - 25_569
        } else {
            whole - 25_568
        };
        Self::from_unix_days(unix_days)
    }

    /// Convert to Excel 1900-epoch serial date.
    pub fn to_excel_serial_1900(self) -> f64 {
        let u = self.to_unix_days();
        if u >= -25_508 {
            (u + 25_569) as f64
        } else {
            (u + 25_568) as f64
        }
    }

    /// Parse ISO date `"YYYY-MM-DD"` or `"YYYY-MM"`.
    pub fn parse_iso(s: &str) -> Option<Self> {
        let parts: Vec<&str> = s.trim().split('-').collect();
        match parts.as_slice() {
            [y, m, d] => {
                let year: i32 = y.parse().ok()?;
                let month: u8 = m.parse().ok()?;
                let day: u8 = d.parse().ok()?;
                if !(1..=12).contains(&month) || day < 1 || day > Self::days_in_month(year, month) {
                    return None;
                }
                Some(Self { year, month, day })
            }
            [y, m] => {
                let year: i32 = y.parse().ok()?;
                let month: u8 = m.parse().ok()?;
                if !(1..=12).contains(&month) {
                    return None;
                }
                Some(Self {
                    year,
                    month,
                    day: 1,
                })
            }
            _ => None,
        }
    }

    /// Advance by `delta_months` months, clamping day to month length.
    pub fn add_months(self, delta_months: i32) -> Self {
        let total = self.year * 12 + i32::from(self.month - 1) + delta_months;
        let year = total.div_euclid(12);
        let month = (total.rem_euclid(12) + 1) as u8;
        let max_d = Self::days_in_month(year, month);
        Self {
            year,
            month,
            day: self.day.min(max_d),
        }
    }

    /// Day of week where `0 = Monday, ..., 6 = Sunday`.
    pub const fn weekday_monday_zero(self) -> u8 {
        // 1970-01-01 was Thursday (index 3 in Mon=0..Sun=6).
        (self.to_unix_days() + 3).rem_euclid(7) as u8
    }
}

/// Calendar-aligned step unit chosen for a date-time axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DateTickStep {
    Days(u32),
    Weeks(u32),
    Months(u32),
    Quarter,
    HalfYear,
    Years(u32),
}

/// Korean & ISO date-time tick label formatting styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DateLabelFormat {
    /// Automatic ISO formatting adapting to the selected calendar step (`YYYY-MM`, `MM/DD`, `YYYY`).
    #[default]
    AutoIso,
    /// Automatic Korean formatting adapting to the selected calendar step (`YYYY년 Q1`, `YYYY년 M월`, `M월 D일`).
    AutoKorean,
    /// Strict `YYYY-MM` (`2026-03`).
    IsoYearMonth,
    /// Strict `YYYY-MM-DD` (`2026-03-15`).
    IsoDate,
    /// Strict `MM/DD` (`03/15`).
    SlashMonthDay,
    /// Korean quarter notation (`2026년 Q1`).
    KoreanQuarter,
    /// ISO quarter notation (`2026-Q1`).
    IsoQuarter,
    /// Korean year-month (`2026년 3월`).
    KoreanYearMonth,
    /// Korean month-day (`3월 15일`).
    KoreanMonthDay,
    /// Year only (`2026` or `2026년`).
    YearOnly { korean: bool },
}

/// Format a [`CalendarDate`] according to [`DateLabelFormat`] and active [`DateTickStep`].
pub fn format_calendar_date(
    date: CalendarDate,
    format: DateLabelFormat,
    step: DateTickStep,
) -> String {
    match format {
        DateLabelFormat::IsoYearMonth => format!("{:04}-{:02}", date.year, date.month),
        DateLabelFormat::IsoDate => format!("{:04}-{:02}-{:02}", date.year, date.month, date.day),
        DateLabelFormat::SlashMonthDay => format!("{:02}/{:02}", date.month, date.day),
        DateLabelFormat::KoreanQuarter => format!("{}년 Q{}", date.year, date.quarter()),
        DateLabelFormat::IsoQuarter => format!("{:04}-Q{}", date.year, date.quarter()),
        DateLabelFormat::KoreanYearMonth => format!("{}년 {}월", date.year, date.month),
        DateLabelFormat::KoreanMonthDay => format!("{}월 {}일", date.month, date.day),
        DateLabelFormat::YearOnly { korean } => {
            if korean {
                format!("{}년", date.year)
            } else {
                format!("{:04}", date.year)
            }
        }
        DateLabelFormat::AutoIso => match step {
            DateTickStep::Days(_) | DateTickStep::Weeks(_) => {
                format!("{:02}/{:02}", date.month, date.day)
            }
            DateTickStep::Months(_) => format!("{:04}-{:02}", date.year, date.month),
            DateTickStep::Quarter => format!("{:04}-Q{}", date.year, date.quarter()),
            DateTickStep::HalfYear => format!("{:04}-{:02}", date.year, date.month),
            DateTickStep::Years(_) => format!("{:04}", date.year),
        },
        DateLabelFormat::AutoKorean => match step {
            DateTickStep::Days(_) | DateTickStep::Weeks(_) => {
                format!("{}월 {}일", date.month, date.day)
            }
            DateTickStep::Months(_) => format!("{}년 {}월", date.year, date.month),
            DateTickStep::Quarter => format!("{}년 Q{}", date.year, date.quarter()),
            DateTickStep::HalfYear => {
                let half = if date.month <= 6 {
                    "상반기"
                } else {
                    "하반기"
                };
                format!("{}년 {half}", date.year)
            }
            DateTickStep::Years(_) => format!("{}년", date.year),
        },
    }
}

/// Resolved date-time tick mark on a calendar axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateTickItem {
    pub date: CalendarDate,
    pub unix_days: i64,
    pub norm: f64,
    pub label: String,
}

/// Output of the calendar-aligned date-time axis tick solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DateTickResult {
    pub start_date: CalendarDate,
    pub end_date: CalendarDate,
    pub start_unix_days: i64,
    pub end_unix_days: i64,
    pub step: DateTickStep,
    pub ticks: Vec<DateTickItem>,
}

impl DateTickResult {
    /// Map a civil date into `[0.0, 1.0]` along the solved axis range.
    pub fn date_to_norm(&self, date: CalendarDate) -> f64 {
        let span = (self.end_unix_days - self.start_unix_days).max(1) as f64;
        ((date.to_unix_days() - self.start_unix_days) as f64 / span).clamp(0.0, 1.0)
    }
}

/// Choose the cleanest calendar-aligned [`DateTickStep`] for a span of `span_days` and `target_ticks`.
pub fn select_date_tick_step(span_days: i64, target_ticks: usize) -> DateTickStep {
    let target = target_ticks.clamp(2, 20) as f64;
    let approx_step_days = (span_days.max(1) as f64) / (target - 1.0).max(1.0);

    // Candidate calendar steps in approximate day equivalents.
    const CANDIDATES: &[(f64, DateTickStep)] = &[
        (1.0, DateTickStep::Days(1)),
        (2.0, DateTickStep::Days(2)),
        (3.0, DateTickStep::Days(3)),
        (5.0, DateTickStep::Days(5)),
        (7.0, DateTickStep::Weeks(1)),
        (14.0, DateTickStep::Weeks(2)),
        (30.4375, DateTickStep::Months(1)),
        (60.875, DateTickStep::Months(2)),
        (91.3125, DateTickStep::Quarter),
        (182.625, DateTickStep::HalfYear),
        (365.25, DateTickStep::Years(1)),
        (730.5, DateTickStep::Years(2)),
        (1826.25, DateTickStep::Years(5)),
        (3652.5, DateTickStep::Years(10)),
        (7305.0, DateTickStep::Years(20)),
        (18262.5, DateTickStep::Years(50)),
    ];

    let mut best = DateTickStep::Months(1);
    let mut best_ratio = f64::INFINITY;
    for &(days, step) in CANDIDATES {
        let ratio = (approx_step_days / days).max(days / approx_step_days);
        if ratio < best_ratio {
            best_ratio = ratio;
            best = step;
        }
    }
    best
}

/// Solve calendar-aligned Korean/ISO date-time ticks between `start` and `end`.
pub fn solve_datetime_ticks(
    start: CalendarDate,
    end: CalendarDate,
    target_ticks: usize,
    format: DateLabelFormat,
) -> DateTickResult {
    let (mut lo_days, mut hi_days) = (start.to_unix_days(), end.to_unix_days());
    if lo_days > hi_days {
        std::mem::swap(&mut lo_days, &mut hi_days);
    }
    if lo_days == hi_days {
        hi_days += 30;
    }

    let start_date = CalendarDate::from_unix_days(lo_days);
    let end_date = CalendarDate::from_unix_days(hi_days);
    let step = select_date_tick_step(hi_days - lo_days, target_ticks);

    let mut tick_dates: Vec<CalendarDate> = Vec::new();
    match step {
        DateTickStep::Days(d) => {
            let stride = i64::from(d.max(1));
            let mut cur = lo_days;
            while cur <= hi_days && tick_dates.len() < 64 {
                tick_dates.push(CalendarDate::from_unix_days(cur));
                cur += stride;
            }
        }
        DateTickStep::Weeks(w) => {
            let stride = i64::from(w.max(1)) * 7;
            // Align first tick to Monday >= start_date.
            let wd = i64::from(start_date.weekday_monday_zero());
            let mut cur = if wd == 0 { lo_days } else { lo_days + (7 - wd) };
            while cur <= hi_days && tick_dates.len() < 64 {
                tick_dates.push(CalendarDate::from_unix_days(cur));
                cur += stride;
            }
        }
        DateTickStep::Months(m) => {
            let m_step = m.max(1) as i32;
            let mut cur = CalendarDate::new(start_date.year, start_date.month, 1);
            if cur.to_unix_days() < lo_days {
                cur = cur.add_months(1);
            }
            // Align month index when m_step > 1 (e.g., Jan, Mar, May...).
            if m_step > 1 {
                let offset = i32::from(cur.month - 1) % m_step;
                if offset != 0 {
                    cur = cur.add_months(m_step - offset);
                }
            }
            while cur.to_unix_days() <= hi_days && tick_dates.len() < 64 {
                tick_dates.push(cur);
                cur = cur.add_months(m_step);
            }
        }
        DateTickStep::Quarter => {
            let q_start_month = ((start_date.quarter() - 1) * 3) + 1;
            let mut cur = CalendarDate::new(start_date.year, q_start_month, 1);
            if cur.to_unix_days() < lo_days {
                cur = cur.add_months(3);
            }
            while cur.to_unix_days() <= hi_days && tick_dates.len() < 64 {
                tick_dates.push(cur);
                cur = cur.add_months(3);
            }
        }
        DateTickStep::HalfYear => {
            let h_month = if start_date.month <= 6 { 1 } else { 7 };
            let mut cur = CalendarDate::new(start_date.year, h_month, 1);
            if cur.to_unix_days() < lo_days {
                cur = cur.add_months(6);
            }
            while cur.to_unix_days() <= hi_days && tick_dates.len() < 64 {
                tick_dates.push(cur);
                cur = cur.add_months(6);
            }
        }
        DateTickStep::Years(y) => {
            let y_step = y.max(1) as i32;
            let mut year = start_date.year;
            if CalendarDate::new(year, 1, 1).to_unix_days() < lo_days {
                year += 1;
            }
            if y_step > 1 {
                let rem = year.rem_euclid(y_step);
                if rem != 0 {
                    year += y_step - rem;
                }
            }
            while CalendarDate::new(year, 1, 1).to_unix_days() <= hi_days && tick_dates.len() < 64 {
                tick_dates.push(CalendarDate::new(year, 1, 1));
                year += y_step;
            }
        }
    }

    // Guarantee at least start and end ticks when range is narrower than step boundary.
    if tick_dates.len() < 2 {
        tick_dates.clear();
        tick_dates.push(start_date);
        tick_dates.push(end_date);
    }

    let span = (hi_days - lo_days).max(1) as f64;
    let ticks = tick_dates
        .into_iter()
        .map(|d| {
            let u = d.to_unix_days();
            let norm = ((u - lo_days) as f64 / span).clamp(0.0, 1.0);
            DateTickItem {
                date: d,
                unix_days: u,
                norm,
                label: format_calendar_date(d, format, step),
            }
        })
        .collect();

    DateTickResult {
        start_date,
        end_date,
        start_unix_days: lo_days,
        end_unix_days: hi_days,
        step,
        ticks,
    }
}

// ============================================================================
// Category / Tick Label Rotation & Stride Planner
// ============================================================================

/// Recommended horizontal axis label layout to prevent adjacent category label collision.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryLabelPlan {
    /// Suggested label rotation angle in degrees (`0.0`, `-30.0`, `-45.0`, or `-90.0`).
    pub rotation_deg: f64,
    /// Show every `skip_stride`-th category (`1` = show all).
    pub skip_stride: usize,
    /// Vertical space in CSS pixels required below the X-axis to fit the labels.
    pub required_height_px: f64,
    /// Maximum single label width before rotation.
    pub max_label_width_px: f64,
}

/// Plan rotation angle, vertical height reservation, and thinning stride for category labels.
pub fn plan_category_axis_labels(
    categories: &[String],
    axis_width_px: f64,
    font_size_px: f64,
) -> CategoryLabelPlan {
    if categories.is_empty() {
        return CategoryLabelPlan {
            rotation_deg: 0.0,
            skip_stride: 1,
            required_height_px: font_size_px * 1.4 + 6.0,
            max_label_width_px: 0.0,
        };
    }

    let n = categories.len();
    let slot_width = (axis_width_px.max(24.0)) / (n as f64);
    let max_label_width_px = categories
        .iter()
        .map(|c| estimate_text_width(c, font_size_px))
        .fold(0.0_f64, f64::max);

    let line_h = font_size_px * 1.3;
    let gap = 5.0;

    if max_label_width_px + gap <= slot_width {
        return CategoryLabelPlan {
            rotation_deg: 0.0,
            skip_stride: 1,
            required_height_px: line_h + 8.0,
            max_label_width_px,
        };
    }

    // Try -30° tilt.
    let cos30 = 30.0_f64.to_radians().cos();
    let sin30 = 30.0_f64.to_radians().sin();
    let needed_pitch_30 = line_h / sin30.max(0.1);
    if needed_pitch_30 <= slot_width * 1.25 && max_label_width_px * cos30 <= slot_width * 2.2 {
        let req_h = (max_label_width_px * sin30 + line_h * cos30 + 8.0).min(80.0);
        return CategoryLabelPlan {
            rotation_deg: -30.0,
            skip_stride: 1,
            required_height_px: req_h,
            max_label_width_px,
        };
    }

    // Try -45° tilt.
    let s45 = std::f64::consts::FRAC_1_SQRT_2;
    let needed_pitch_45 = line_h / s45;
    if needed_pitch_45 <= slot_width * 1.1 {
        let req_h = (max_label_width_px * s45 + line_h * s45 + 8.0).min(96.0);
        return CategoryLabelPlan {
            rotation_deg: -45.0,
            skip_stride: 1,
            required_height_px: req_h,
            max_label_width_px,
        };
    }

    // Dense categories: use -45° with stride thinning so labels remain crisp and readable.
    let stride = ((needed_pitch_45 / slot_width.max(1.0)).ceil() as usize).max(1);
    let req_h = (max_label_width_px * s45 + line_h * s45 + 8.0).min(96.0);
    CategoryLabelPlan {
        rotation_deg: -45.0,
        skip_stride: stride,
        required_height_px: req_h,
        max_label_width_px,
    }
}

/// Format a summary string describing the solved tick range (for diagnostics / accessibility labels).
pub fn describe_nice_ticks(result: &NiceTickResult) -> String {
    let mut s = String::new();
    let _ = write!(
        s,
        "[{}, {}] step={} ({} ticks, score={:.3})",
        result.min,
        result.max,
        result.step,
        result.ticks.len(),
        result.score.total
    );
    s
}

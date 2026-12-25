//! Cell content reflow engine:
//! - Binary-search `shrink_to_fit` font scaling preserving legibility down to `min_font_pt`
//!   (with optional Hancom horizontal character-ratio squeeze fallback).
//! - Exact vertical line distribution (`Top`, `Center`, `Bottom`, and `Justify`).
//! - Decimal-aligned numeric column solver aligning `.` (or custom decimal separator) across
//!   every financial cell in a column, including currency prefixes, accounting parentheses,
//!   trailing `%`, and implicit decimal points on integers.

use crate::model::table::VerticalAlign;
use serde::{Deserialize, Serialize};

const REFLOW_EPS: f64 = 1e-6;
/// Standard CSS / Hancom point-to-pixel ratio (`96 dpi / 72 pt = 4/3`).
pub const PT_TO_PX: f64 = 96.0 / 72.0;

// ---------------------------------------------------------------------------
// 1. Binary-Search Shrink-to-Fit Font Scaling
// ---------------------------------------------------------------------------

/// Configuration for binary-search cell overflow `shrink_to_fit` font scaling.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShrinkToFitConfig {
    /// Minimum legible font size in typographic points (clamped `>= 1.0`, default `5.0`).
    pub min_font_pt: f64,
    /// Maximum binary-search iterations (default `24`, yields `< 1e-6` precision).
    pub max_iterations: usize,
    /// Stop binary search once `hi - lo <= tolerance_pt` (default `0.05` pt).
    pub tolerance_pt: f64,
    /// Scale line height proportionally alongside font size (default `true`).
    pub scale_line_height: bool,
    /// If even `min_font_pt` overflows horizontally, allow Hancom `ratio_percent` horizontal
    /// squeeze down to `min_ratio_percent` (default `false`).
    pub allow_horizontal_squeeze: bool,
    /// Minimum Hancom horizontal width ratio percentage (`50..=100`, default `70`).
    pub min_ratio_percent: u16,
}

impl Default for ShrinkToFitConfig {
    fn default() -> Self {
        Self {
            min_font_pt: 5.0,
            max_iterations: 24,
            tolerance_pt: 0.05,
            scale_line_height: true,
            allow_horizontal_squeeze: false,
            min_ratio_percent: 70,
        }
    }
}

/// Solution returned by [`solve_shrink_to_fit`] and [`solve_shrink_to_fit_text`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ShrinkToFitResult {
    pub original_font_pt: f64,
    pub solved_font_pt: f64,
    /// Uniform font scaling ratio (`solved_font_pt / original_font_pt`, in `(0.0..=1.0]`).
    pub scale_factor: f64,
    /// Hancom horizontal character width ratio (`100` when un-squeezed).
    pub ratio_percent: u16,
    /// `true` iff the fitted content dimensions satisfy `width <= box_w && height <= box_h`.
    pub fits_within_box: bool,
    /// `true` iff even `config.min_font_pt` could not fit cleanly without hitting the floor.
    pub clamped_to_min_font: bool,
    pub fitted_width_px: f64,
    pub fitted_height_px: f64,
    pub iterations: usize,
}

/// Binary-search the largest font size in `[config.min_font_pt, initial_font_pt]` at which
/// `measure_at_pt(font_pt) -> (width_px, height_px)` fits inside `(box_width_px, box_height_px)`.
///
/// Assumes `measure_at_pt` is monotonically non-decreasing with `font_pt`.
pub fn solve_shrink_to_fit<F>(
    initial_font_pt: f64,
    box_width_px: f64,
    box_height_px: f64,
    config: &ShrinkToFitConfig,
    measure_at_pt: F,
) -> ShrinkToFitResult
where
    F: Fn(f64) -> (f64, f64),
{
    let orig_pt = initial_font_pt.max(1.0);
    let min_pt = config.min_font_pt.clamp(1.0, orig_pt);
    let max_w = box_width_px.max(0.0);
    let max_h = box_height_px.max(0.0);

    let fits = |w: f64, h: f64| w <= max_w + REFLOW_EPS && h <= max_h + REFLOW_EPS;

    // Fast path: already fits at original font size.
    let (init_w, init_h) = measure_at_pt(orig_pt);
    if fits(init_w, init_h) {
        return ShrinkToFitResult {
            original_font_pt: orig_pt,
            solved_font_pt: orig_pt,
            scale_factor: 1.0,
            ratio_percent: 100,
            fits_within_box: true,
            clamped_to_min_font: false,
            fitted_width_px: init_w,
            fitted_height_px: init_h,
            iterations: 0,
        };
    }

    // Check lower bound `min_pt` first so we never drop below the legibility floor.
    let (min_w, min_h) = measure_at_pt(min_pt);
    if !fits(min_w, min_h) {
        let mut ratio_percent = 100u16;
        let mut adj_w = min_w;
        let mut fits_after_squeeze = false;
        if config.allow_horizontal_squeeze && min_w > REFLOW_EPS && min_h <= max_h + REFLOW_EPS {
            let needed_ratio = ((max_w / min_w) * 100.0).floor() as i32;
            let min_r = config.min_ratio_percent.clamp(50, 100);
            ratio_percent = (needed_ratio.clamp(i32::from(min_r), 100)) as u16;
            adj_w = min_w * (f64::from(ratio_percent) / 100.0);
            fits_after_squeeze = fits(adj_w, min_h);
        }
        return ShrinkToFitResult {
            original_font_pt: orig_pt,
            solved_font_pt: min_pt,
            scale_factor: min_pt / orig_pt,
            ratio_percent,
            fits_within_box: fits_after_squeeze,
            clamped_to_min_font: true,
            fitted_width_px: adj_w,
            fitted_height_px: min_h,
            iterations: 1,
        };
    }

    // Invariant: `lo` always fits, `hi` overflows.
    let mut lo = min_pt;
    let mut hi = orig_pt;
    let mut best_w = min_w;
    let mut best_h = min_h;
    let tol = config.tolerance_pt.max(1e-4);
    let max_iters = config.max_iterations.max(1);
    let mut iterations = 0usize;

    while iterations < max_iters && (hi - lo) > tol {
        iterations += 1;
        let mid = 0.5 * (lo + hi);
        let (w, h) = measure_at_pt(mid);
        if fits(w, h) {
            lo = mid;
            best_w = w;
            best_h = h;
        } else {
            hi = mid;
        }
    }

    ShrinkToFitResult {
        original_font_pt: orig_pt,
        solved_font_pt: lo,
        scale_factor: lo / orig_pt,
        ratio_percent: 100,
        fits_within_box: true,
        clamped_to_min_font: false,
        fitted_width_px: best_w,
        fitted_height_px: best_h,
        iterations,
    }
}

/// Deterministic CJK/Latin wrapped text size estimator `(max_line_width_px, total_height_px)`
/// at `font_pt` inside a wrapping measure of `wrap_width_px`.
pub fn estimate_cell_text_size(
    text: &str,
    font_pt: f64,
    line_height_ratio: f64,
    wrap_width_px: f64,
) -> (f64, f64) {
    let font_px = font_pt.max(0.5) * PT_TO_PX;
    let line_h = font_px * line_height_ratio.max(1.0);
    if text.is_empty() {
        return (0.0, 0.0);
    }

    let limit = wrap_width_px.max(0.0);
    let mut max_line_w = 0.0f64;
    let mut line_count = 0usize;

    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            line_count += 1;
            continue;
        }
        let mut cur_w = 0.0f64;
        let mut has_chars_on_line = false;

        for ch in paragraph.chars() {
            let adv = char_advance_factor(ch) * font_px;
            if limit > REFLOW_EPS && has_chars_on_line && cur_w + adv > limit + REFLOW_EPS {
                max_line_w = max_line_w.max(cur_w);
                line_count += 1;
                cur_w = adv;
            } else {
                cur_w += adv;
                has_chars_on_line = true;
            }
        }
        max_line_w = max_line_w.max(cur_w);
        line_count += 1;
    }

    (max_line_w, (line_count as f64) * line_h)
}

/// Convenience text-aware `shrink_to_fit` solver using [`estimate_cell_text_size`].
pub fn solve_shrink_to_fit_text(
    text: &str,
    initial_font_pt: f64,
    line_height_ratio: f64,
    box_width_px: f64,
    box_height_px: f64,
    config: &ShrinkToFitConfig,
) -> ShrinkToFitResult {
    let fixed_line_h = initial_font_pt.max(1.0) * PT_TO_PX * line_height_ratio.max(1.0);
    solve_shrink_to_fit(
        initial_font_pt,
        box_width_px,
        box_height_px,
        config,
        |cand_pt| {
            let effective_ratio = if config.scale_line_height {
                line_height_ratio
            } else {
                fixed_line_h / (cand_pt.max(0.5) * PT_TO_PX)
            };
            estimate_cell_text_size(text, cand_pt, effective_ratio, box_width_px)
        },
    )
}

// ---------------------------------------------------------------------------
// 2. Exact Vertical Distribution (Top / Center / Bottom / Justify)
// ---------------------------------------------------------------------------

/// Vertical alignment & exact distribution mode for lines inside a table cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CellVerticalDistribution {
    Top,
    #[default]
    Center,
    Bottom,
    /// Pin the first line to the top edge and the last line to the bottom edge,
    /// distributing remaining vertical slack equally across all inter-line gaps.
    Justify,
}

impl From<VerticalAlign> for CellVerticalDistribution {
    fn from(align: VerticalAlign) -> Self {
        match align {
            VerticalAlign::Top => Self::Top,
            VerticalAlign::Center => Self::Center,
            VerticalAlign::Bottom => Self::Bottom,
        }
    }
}

/// Exact vertical placement of a single visual line inside a cell's inner content box.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VerticalLinePlacement {
    pub line_index: usize,
    /// Top Y coordinate relative to the cell's inner content box top (`0.0`).
    pub y_offset: f64,
    pub height: f64,
}

/// Result of [`distribute_lines_vertically`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalDistributionResult {
    pub mode: CellVerticalDistribution,
    pub placements: Vec<VerticalLinePlacement>,
    /// Extra vertical spacing inserted between consecutive lines (`> 0` for `Justify` with slack).
    pub inter_line_extra_gap: f64,
    /// Positive overflow in pixels when total line heights exceed `inner_height`.
    pub overflow_px: f64,
}

/// Compute exact per-line vertical offsets inside `inner_height` for `Top`, `Center`, `Bottom`,
/// or `Justify` distribution.
pub fn distribute_lines_vertically(
    inner_height: f64,
    line_heights: &[f64],
    mode: CellVerticalDistribution,
) -> VerticalDistributionResult {
    let inner_h = inner_height.max(0.0);
    if line_heights.is_empty() {
        return VerticalDistributionResult {
            mode,
            placements: Vec::new(),
            inter_line_extra_gap: 0.0,
            overflow_px: 0.0,
        };
    }

    let sanitized: Vec<f64> = line_heights.iter().map(|h| h.max(0.0)).collect();
    let total_lines_h: f64 = sanitized.iter().sum();
    let slack = (inner_h - total_lines_h).max(0.0);
    let overflow_px = (total_lines_h - inner_h).max(0.0);

    let (start_y, extra_gap) = match mode {
        CellVerticalDistribution::Top => (0.0, 0.0),
        CellVerticalDistribution::Center => (slack * 0.5, 0.0),
        CellVerticalDistribution::Bottom => (slack, 0.0),
        CellVerticalDistribution::Justify => {
            if sanitized.len() <= 1 || slack <= REFLOW_EPS {
                (0.0, 0.0)
            } else {
                (0.0, slack / ((sanitized.len() - 1) as f64))
            }
        }
    };

    let mut placements = Vec::with_capacity(sanitized.len());
    let mut cursor_y = start_y;
    for (idx, h) in sanitized.into_iter().enumerate() {
        placements.push(VerticalLinePlacement {
            line_index: idx,
            y_offset: cursor_y,
            height: h,
        });
        cursor_y += h + extra_gap;
    }

    VerticalDistributionResult {
        mode,
        placements,
        inter_line_extra_gap: extra_gap,
        overflow_px,
    }
}

// ---------------------------------------------------------------------------
// 3. Decimal-Aligned Numeric Column Solver
// ---------------------------------------------------------------------------

/// Horizontal fallback alignment for non-numeric cells (e.g. `"-"`, `"N/A"`) inside a
/// decimal-aligned financial column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum NonNumericAlign {
    Left,
    Center,
    #[default]
    Right,
}

/// Configuration for [`solve_decimal_column`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DecimalAlignConfig {
    /// Decimal point character (default `'.'`, or `','` for European financial formatting).
    pub decimal_char: char,
    /// Inner left cell padding (px).
    pub padding_left_px: f64,
    /// Inner right cell padding (px).
    pub padding_right_px: f64,
    /// When `false` (accounting standard), right-anchor the aligned numeric block against
    /// `column_width_px - padding_right_px`. When `true`, center the combined
    /// `(max_integer_width + max_decimal_width)` block horizontally inside the padded column.
    pub center_column_block: bool,
    /// Alignment applied to non-numeric cells sharing the same column.
    pub non_numeric_fallback: NonNumericAlign,
}

impl Default for DecimalAlignConfig {
    fn default() -> Self {
        Self {
            decimal_char: '.',
            padding_left_px: 4.0,
            padding_right_px: 4.0,
            center_column_block: false,
            non_numeric_fallback: NonNumericAlign::Right,
        }
    }
}

/// Parsed financial/numeric cell split cleanly at its explicit or implicit decimal axis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDecimalCell {
    pub is_numeric: bool,
    /// Everything strictly to the left of the decimal axis (sign, currency, opening `(`, integer digits).
    pub integer_part: String,
    /// Decimal separator (if explicit), fractional digits, and trailing suffix (`%`, `)`, unit).
    pub decimal_and_suffix: String,
    pub has_explicit_decimal: bool,
}

/// Parse a cell string into its pre-decimal and post-decimal segments for financial alignment.
///
/// Handles currency symbols (`₩`, `$`, `€`, `£`, `¥`), leading signs (`+`, `-`, `−`, `△`),
/// accounting negative parentheses `(1,234.50)`, thousands grouping separators, trailing `%`,
/// and integers with an implicit decimal axis right after the final digit.
pub fn parse_decimal_cell(text: &str, decimal_char: char) -> ParsedDecimalCell {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ParsedDecimalCell {
            is_numeric: false,
            integer_part: String::new(),
            decimal_and_suffix: String::new(),
            has_explicit_decimal: false,
        };
    }

    let group_char = if decimal_char == ',' { '.' } else { ',' };
    let chars: Vec<(usize, char)> = trimmed.char_indices().collect();

    let first_digit_pos = chars.iter().position(|(_, c)| c.is_ascii_digit());
    let last_digit_pos = chars.iter().rposition(|(_, c)| c.is_ascii_digit());

    let (Some(first_d), Some(last_d)) = (first_digit_pos, last_digit_pos) else {
        return ParsedDecimalCell {
            is_numeric: false,
            integer_part: trimmed.to_string(),
            decimal_and_suffix: String::new(),
            has_explicit_decimal: false,
        };
    };

    // Prefix before first digit must contain only valid financial lead symbols (or a leading decimal point).
    let prefix_ok = chars[..first_d].iter().all(|(_, c)| {
        matches!(
            c,
            '+' | '-'
                | '−'
                | '△'
                | '▲'
                | '▼'
                | '('
                | '$'
                | '₩'
                | '€'
                | '£'
                | '¥'
                | ' '
                | '\u{00A0}'
        ) || *c == decimal_char
    });
    // Suffix after last digit must contain only valid financial trailing symbols.
    let suffix_ok = chars[last_d + 1..].iter().all(|(_, c)| {
        matches!(
            c,
            ')' | '%' | '‰' | '₩' | '$' | '€' | '£' | '¥' | '원' | ' ' | '\u{00A0}' | '*'
        ) || *c == decimal_char
    });

    if !prefix_ok || !suffix_ok {
        return ParsedDecimalCell {
            is_numeric: false,
            integer_part: trimmed.to_string(),
            decimal_and_suffix: String::new(),
            has_explicit_decimal: false,
        };
    }

    // Core span `[first_d..=last_d]` may contain only digits, grouping separators, and at most
    // one `decimal_char` (rejecting dates like `2025-12-31` or version numbers `1.2.3`).
    let mut decimal_byte_idx: Option<usize> = None;
    let mut decimal_count = 0usize;
    for &(byte_idx, c) in &chars[..first_d] {
        if c == decimal_char {
            decimal_count += 1;
            decimal_byte_idx = Some(byte_idx);
        }
    }
    for &(byte_idx, c) in &chars[first_d..=last_d] {
        if c.is_ascii_digit() || c == group_char {
            continue;
        }
        if c == decimal_char {
            decimal_count += 1;
            decimal_byte_idx = Some(byte_idx);
        } else {
            return ParsedDecimalCell {
                is_numeric: false,
                integer_part: trimmed.to_string(),
                decimal_and_suffix: String::new(),
                has_explicit_decimal: false,
            };
        }
    }
    for &(byte_idx, c) in &chars[last_d + 1..] {
        if c == decimal_char {
            decimal_count += 1;
            decimal_byte_idx = Some(byte_idx);
        }
    }

    if decimal_count > 1 {
        return ParsedDecimalCell {
            is_numeric: false,
            integer_part: trimmed.to_string(),
            decimal_and_suffix: String::new(),
            has_explicit_decimal: false,
        };
    }

    if let Some(split_byte) = decimal_byte_idx {
        ParsedDecimalCell {
            is_numeric: true,
            integer_part: trimmed[..split_byte].to_string(),
            decimal_and_suffix: trimmed[split_byte..].to_string(),
            has_explicit_decimal: true,
        }
    } else {
        // Integer with implicit decimal axis directly after the last digit so `1,000` and `(1,000)`
        // align their ones digit cleanly with `1,000.50` and `(1,000.50)`.
        let after_last_digit = chars[last_d].0 + chars[last_d].1.len_utf8();
        ParsedDecimalCell {
            is_numeric: true,
            integer_part: trimmed[..after_last_digit].to_string(),
            decimal_and_suffix: trimmed[after_last_digit..].to_string(),
            has_explicit_decimal: false,
        }
    }
}

/// Input cell record for [`solve_decimal_column`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecimalColumnCellInput {
    pub row: usize,
    pub cell_index: usize,
    pub text: String,
    pub font_size_px: f64,
}

/// Computed horizontal text & decimal-axis placement for one cell in a financial column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecimalCellPlacement {
    pub row: usize,
    pub cell_index: usize,
    pub is_numeric: bool,
    /// Horizontal start coordinate (px from column left edge) for rendering this cell's text.
    pub text_x_px: f64,
    /// Exact column-local X coordinate of the decimal axis (`Some(decimal_axis_x_px)` for all
    /// numeric cells, guaranteeing vertical alignment of `.` across the entire column).
    pub decimal_x_px: Option<f64>,
    pub integer_width_px: f64,
    pub decimal_width_px: f64,
    pub total_width_px: f64,
    pub overflows_column: bool,
}

/// Solved horizontal alignment layout for a decimal-aligned financial column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecimalColumnSolution {
    pub column_width_px: f64,
    /// Shared vertical axis X coordinate (from column left edge) where every `.` aligns.
    pub decimal_axis_x_px: f64,
    pub max_integer_width_px: f64,
    pub max_decimal_width_px: f64,
    /// Minimum total column width (including padding) needed to display all cells without overflow.
    pub min_required_column_width_px: f64,
    pub placements: Vec<DecimalCellPlacement>,
}

/// Deterministic tabular-figure string width estimator in pixels (digits use uniform `0.56 * em`
/// tabular advance so financial columns align with crisp typographic fidelity).
pub fn measure_tabular_text_px(text: &str, font_size_px: f64) -> f64 {
    let em = font_size_px.max(0.5);
    text.chars().map(|ch| char_advance_factor(ch) * em).sum()
}

/// Solve exact decimal-axis alignment for every cell in a financial column using a caller-supplied
/// string width measurement function `measure_str(text, font_size_px) -> width_px`.
pub fn solve_decimal_column<F>(
    cells: &[DecimalColumnCellInput],
    column_width_px: f64,
    config: &DecimalAlignConfig,
    measure_str: F,
) -> DecimalColumnSolution
where
    F: Fn(&str, f64) -> f64,
{
    let col_w = column_width_px.max(0.0);
    let pad_l = config.padding_left_px.max(0.0);
    let pad_r = config.padding_right_px.max(0.0);
    let inner_w = (col_w - pad_l - pad_r).max(0.0);

    let mut parsed_rows = Vec::with_capacity(cells.len());
    let mut max_int_w = 0.0f64;
    let mut max_dec_w = 0.0f64;

    for cell in cells {
        let parsed = parse_decimal_cell(&cell.text, config.decimal_char);
        if parsed.is_numeric {
            let int_w = measure_str(&parsed.integer_part, cell.font_size_px).max(0.0);
            let dec_w = measure_str(&parsed.decimal_and_suffix, cell.font_size_px).max(0.0);
            max_int_w = max_int_w.max(int_w);
            max_dec_w = max_dec_w.max(dec_w);
            parsed_rows.push((true, int_w, dec_w, int_w + dec_w));
        } else {
            let total_w = measure_str(cell.text.trim(), cell.font_size_px).max(0.0);
            parsed_rows.push((false, 0.0, 0.0, total_w));
        }
    }

    let combined_num_w = max_int_w + max_dec_w;
    let min_required_column_width_px = pad_l + combined_num_w + pad_r;

    // Position the shared decimal axis inside `[pad_l, col_w - pad_r]`.
    let decimal_axis_x_px = if combined_num_w <= inner_w + REFLOW_EPS {
        if config.center_column_block {
            let block_left = pad_l + (inner_w - combined_num_w) * 0.5;
            block_left + max_int_w
        } else {
            // Financial right-anchored alignment: rightmost fractional digit/suffix sits at `col_w - pad_r`.
            (col_w - pad_r) - max_dec_w
        }
    } else {
        // Overflowing column: pin integer block start at `pad_l` so leading digits stay anchored.
        pad_l + max_int_w
    };

    let mut placements = Vec::with_capacity(cells.len());
    for (cell, (is_numeric, int_w, dec_w, total_w)) in cells.iter().zip(parsed_rows) {
        if is_numeric {
            let text_x_px = decimal_axis_x_px - int_w;
            let overflows =
                text_x_px < pad_l - REFLOW_EPS || text_x_px + total_w > col_w - pad_r + REFLOW_EPS;
            placements.push(DecimalCellPlacement {
                row: cell.row,
                cell_index: cell.cell_index,
                is_numeric: true,
                text_x_px,
                decimal_x_px: Some(decimal_axis_x_px),
                integer_width_px: int_w,
                decimal_width_px: dec_w,
                total_width_px: total_w,
                overflows_column: overflows,
            });
        } else {
            let text_x_px = match config.non_numeric_fallback {
                NonNumericAlign::Left => pad_l,
                NonNumericAlign::Center => pad_l + ((inner_w - total_w) * 0.5).max(0.0),
                NonNumericAlign::Right => (col_w - pad_r - total_w).max(pad_l),
            };
            let overflows = total_w > inner_w + REFLOW_EPS;
            placements.push(DecimalCellPlacement {
                row: cell.row,
                cell_index: cell.cell_index,
                is_numeric: false,
                text_x_px,
                decimal_x_px: None,
                integer_width_px: 0.0,
                decimal_width_px: 0.0,
                total_width_px: total_w,
                overflows_column: overflows,
            });
        }
    }

    DecimalColumnSolution {
        column_width_px: col_w,
        decimal_axis_x_px,
        max_integer_width_px: max_int_w,
        max_decimal_width_px: max_dec_w,
        min_required_column_width_px,
        placements,
    }
}

/// Convenience decimal-column solver using built-in tabular-figure metrics ([`measure_tabular_text_px`]).
pub fn solve_decimal_column_default(
    cells: &[DecimalColumnCellInput],
    column_width_px: f64,
    config: &DecimalAlignConfig,
) -> DecimalColumnSolution {
    solve_decimal_column(cells, column_width_px, config, measure_tabular_text_px)
}

#[inline]
fn char_advance_factor(ch: char) -> f64 {
    if ch.is_ascii_digit() {
        0.56
    } else if matches!(ch, '.' | ',' | ':' | ';' | '!' | '|' | '\'' | ' ') {
        0.28
    } else if matches!(ch, '(' | ')' | '[' | ']' | '-' | '+' | '−') {
        0.36
    } else if ch.is_ascii() {
        0.55
    } else if is_cjk_wide(ch) {
        1.0
    } else {
        0.65
    }
}

#[inline]
fn is_cjk_wide(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x2E80..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF01..=0xFF60
            | 0x20000..=0x2FA1F
    )
}

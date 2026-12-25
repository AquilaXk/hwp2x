//! Axis scaling, Wilkinson/Heckbert nice-tick solver, logarithmic scale, display units,
//! and Excel/OOXML `numFmt` number & serial-date formatting engine.

use crate::ooxml_chart::types::AxisSpec;

/// Solved numeric axis scale ready for coordinate mapping and tick/gridline rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisScale {
    pub min: f64,
    pub max: f64,
    pub major_step: f64,
    pub minor_step: Option<f64>,
    pub ticks: Vec<f64>,
    pub minor_ticks: Vec<f64>,
    pub log_base: Option<f64>,
    pub reversed: bool,
    pub disp_unit_divisor: f64,
    pub disp_unit_caption: Option<String>,
}

impl AxisScale {
    /// Map a data value to a normalized `[0.0, 1.0]` axis fraction (honoring `log_base` and
    /// `reversed` orientation). Returns `None` for non-positive values on a logarithmic axis
    /// or non-finite inputs.
    pub fn value_to_norm(&self, v: f64) -> Option<f64> {
        if !v.is_finite() {
            return None;
        }
        let raw_t = if let Some(base) = self.log_base {
            if v <= 0.0 || self.min <= 0.0 || self.max <= 0.0 {
                return None;
            }
            let ln_b = base.ln();
            let lo = self.min.ln() / ln_b;
            let hi = self.max.ln() / ln_b;
            let span = (hi - lo).max(1e-9);
            ((v.ln() / ln_b) - lo) / span
        } else {
            let span = (self.max - self.min).max(1e-9);
            (v - self.min) / span
        };
        let t = raw_t.clamp(-0.05, 1.05);
        Some(if self.reversed { 1.0 - t } else { t })
    }

    /// Map a data value to a clamped `[0.0, 1.0]` coordinate fraction.
    pub fn value_to_norm_clamped(&self, v: f64) -> Option<f64> {
        self.value_to_norm(v).map(|t| t.clamp(0.0, 1.0))
    }

    /// Display value divided by any configured `dispUnits` factor.
    pub fn display_value(&self, v: f64) -> f64 {
        if self.disp_unit_divisor > 0.0 && self.disp_unit_divisor.is_finite() {
            v / self.disp_unit_divisor
        } else {
            v
        }
    }
}

/// Solve an axis scale given observed data `[data_min, data_max]` and optional [`AxisSpec`].
pub fn solve_axis_scale(
    data_min: f64,
    data_max: f64,
    axis: Option<&AxisSpec>,
    include_zero: bool,
    is_percent_stacked: bool,
    is_3d_clustered: bool,
) -> AxisScale {
    let reversed = axis.is_some_and(|a| a.orientation_reversed);
    let log_base = axis
        .and_then(|a| a.log_base)
        .filter(|&b| b >= 2.0 && b.is_finite());

    let (disp_unit_divisor, disp_unit_caption) = if let Some(ax) = axis {
        if let Some(cust) = ax.disp_unit_custom.filter(|&v| v > 0.0 && v.is_finite()) {
            let cap = ax
                .disp_unit_label
                .clone()
                .unwrap_or_else(|| format!("×{}", format_general(cust)));
            (cust, Some(cap))
        } else if let Some(bi) = ax.disp_unit_builtin {
            let cap = ax
                .disp_unit_label
                .clone()
                .unwrap_or_else(|| bi.default_caption().to_string());
            (bi.divisor(), Some(cap))
        } else {
            (1.0, None)
        }
    } else {
        (1.0, None)
    };

    if let Some(base) = log_base {
        return solve_log_scale(
            data_min,
            data_max,
            base,
            axis,
            reversed,
            disp_unit_divisor,
            disp_unit_caption,
        );
    }

    if is_percent_stacked {
        let explicit_min = axis.and_then(|a| a.min);
        let explicit_max = axis.and_then(|a| a.max);
        let lo = explicit_min.unwrap_or(if data_min < -1e-9 { -100.0 } else { 0.0 });
        let hi = explicit_max.unwrap_or(100.0);
        let step = axis
            .and_then(|a| a.major_unit)
            .filter(|&s| s > 0.0 && s.is_finite())
            .unwrap_or(if lo < 0.0 { 50.0 } else { 20.0 });
        let ticks = build_linear_ticks(lo, hi, step);
        let minor_step = axis
            .and_then(|a| a.minor_unit)
            .filter(|&s| s > 0.0 && s.is_finite())
            .or(Some(step / 2.0));
        let minor_ticks = minor_step
            .map(|ms| build_linear_ticks(lo, hi, ms))
            .unwrap_or_default();
        return AxisScale {
            min: lo,
            max: hi,
            major_step: step,
            minor_step,
            ticks,
            minor_ticks,
            log_base: None,
            reversed,
            disp_unit_divisor,
            disp_unit_caption,
        };
    }

    let mut d_min = if data_min.is_finite() { data_min } else { 0.0 };
    let mut d_max = if data_max.is_finite() { data_max } else { 1.0 };
    if d_min > d_max {
        std::mem::swap(&mut d_min, &mut d_max);
    }
    if include_zero {
        d_min = d_min.min(0.0);
        d_max = d_max.max(0.0);
    }
    if (d_max - d_min).abs() < 1e-12 {
        if d_max.abs() < 1e-12 {
            d_min = 0.0;
            d_max = 1.0;
        } else if d_max > 0.0 {
            d_min = 0.0;
            d_max *= 1.2;
        } else {
            d_min *= 1.2;
            d_max = 0.0;
        }
    }

    let explicit_min = axis.and_then(|a| a.min).filter(|v| v.is_finite());
    let explicit_max = axis.and_then(|a| a.max).filter(|v| v.is_finite());
    let explicit_major = axis
        .and_then(|a| a.major_unit)
        .filter(|&v| v > 0.0 && v.is_finite());

    let raw_span = (explicit_max.unwrap_or(d_max) - explicit_min.unwrap_or(d_min))
        .abs()
        .max(1e-9);
    let major_step = explicit_major.unwrap_or_else(|| nice_step(raw_span, 5));

    let mut lo = match explicit_min {
        Some(m) => m,
        None => {
            let floored = (d_min / major_step).floor() * major_step;
            if d_min < 0.0 && (floored - d_min).abs() < major_step * 1e-6 && !is_3d_clustered {
                floored - major_step
            } else {
                floored
            }
        }
    };
    let mut hi = match explicit_max {
        Some(m) => m,
        None => {
            let ceiled = (d_max / major_step).ceil() * major_step;
            // Add one tick headroom when positive data lands directly on a tick boundary
            // (unless 3D clustered chart policy suppresses extra headroom).
            if d_max > 0.0 && (ceiled - d_max).abs() < major_step * 1e-6 && !is_3d_clustered {
                ceiled + major_step
            } else {
                ceiled
            }
        }
    };

    if hi <= lo {
        hi = lo + major_step.max(1.0);
    }

    // Re-tune major step if auto-scaled range produced too many ticks (> 10).
    let final_step = if explicit_major.is_none() && ((hi - lo) / major_step).round() > 10.0 {
        let s2 = nice_step(hi - lo, 6);
        if explicit_min.is_none() {
            lo = (lo / s2).floor() * s2;
        }
        if explicit_max.is_none() {
            hi = (hi / s2).ceil() * s2;
        }
        s2
    } else {
        major_step
    };

    let ticks = build_linear_ticks(lo, hi, final_step);
    let minor_step = axis
        .and_then(|a| a.minor_unit)
        .filter(|&v| v > 0.0 && v.is_finite())
        .or_else(|| {
            if axis.is_some_and(|a| a.minor_gridlines.is_some()) {
                Some(final_step / 5.0)
            } else {
                None
            }
        });
    let minor_ticks = minor_step
        .map(|ms| build_linear_ticks(lo, hi, ms))
        .unwrap_or_default();

    AxisScale {
        min: lo,
        max: hi,
        major_step: final_step,
        minor_step,
        ticks,
        minor_ticks,
        log_base: None,
        reversed,
        disp_unit_divisor,
        disp_unit_caption,
    }
}

fn solve_log_scale(
    data_min: f64,
    data_max: f64,
    base: f64,
    axis: Option<&AxisSpec>,
    reversed: bool,
    disp_unit_divisor: f64,
    disp_unit_caption: Option<String>,
) -> AxisScale {
    let ln_b = base.ln();
    let safe_min = if data_min > 0.0 && data_min.is_finite() {
        data_min
    } else {
        1.0
    };
    let safe_max = if data_max > safe_min && data_max.is_finite() {
        data_max
    } else {
        safe_min * base
    };

    let min_exp = axis
        .and_then(|a| a.min)
        .filter(|&v| v > 0.0 && v.is_finite())
        .map(|v| (v.ln() / ln_b).floor())
        .unwrap_or_else(|| (safe_min.ln() / ln_b).floor());
    let mut max_exp = axis
        .and_then(|a| a.max)
        .filter(|&v| v > 0.0 && v.is_finite())
        .map(|v| (v.ln() / ln_b).ceil())
        .unwrap_or_else(|| (safe_max.ln() / ln_b).ceil());

    if max_exp <= min_exp {
        max_exp = min_exp + 1.0;
    }

    let lo = axis
        .and_then(|a| a.min)
        .filter(|&v| v > 0.0 && v.is_finite())
        .unwrap_or_else(|| base.powf(min_exp));
    let hi = axis
        .and_then(|a| a.max)
        .filter(|&v| v > 0.0 && v.is_finite())
        .unwrap_or_else(|| base.powf(max_exp));

    let mut ticks = Vec::new();
    let mut minor_ticks = Vec::new();
    let e_start = min_exp as i32;
    let e_end = (max_exp as i32).min(e_start + 24);
    let base_int = base.round() as i32;

    for e in e_start..=e_end {
        let major = base.powi(e);
        if major >= lo * (1.0 - 1e-9) && major <= hi * (1.0 + 1e-9) {
            ticks.push(major);
        }
        if (2..=16).contains(&base_int) && e < e_end {
            for m in 2..base_int {
                let mv = major * f64::from(m);
                if mv > lo && mv < hi {
                    minor_ticks.push(mv);
                }
            }
        }
    }
    if ticks.is_empty() {
        ticks.push(lo);
        ticks.push(hi);
    }

    AxisScale {
        min: lo,
        max: hi,
        major_step: base,
        minor_step: None,
        ticks,
        minor_ticks,
        log_base: Some(base),
        reversed,
        disp_unit_divisor,
        disp_unit_caption,
    }
}

/// Wilkinson/Heckbert nice number step selector choosing from `{1, 2, 2.5, 5} × 10^k`.
pub fn nice_step(span: f64, target_ticks: usize) -> f64 {
    let safe_span = span.abs().max(1e-12);
    let raw = safe_span / (target_ticks.max(2) as f64);
    let exp = raw.log10().floor();
    let mag = 10f64.powf(exp);
    let norm = raw / mag;
    let nice = if norm <= 1.0 {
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
    nice * mag
}

fn build_linear_ticks(lo: f64, hi: f64, step: f64) -> Vec<f64> {
    if !step.is_finite() || step <= 0.0 || hi < lo {
        return vec![lo, hi];
    }
    let count = (((hi - lo) / step).floor() as usize).min(64);
    let mut ticks = Vec::with_capacity(count + 2);
    for i in 0..=count {
        let mut v = lo + (i as f64) * step;
        if v.abs() < step * 1e-9 {
            v = 0.0;
        }
        if v <= hi + step * 1e-6 {
            ticks.push(v);
        }
    }
    if ticks
        .last()
        .is_none_or(|&last| (hi - last).abs() > step * 0.05)
        && ticks.len() < 66
    {
        ticks.push(hi);
    }
    ticks
}

/// Format a number cleanly under Excel `General` rules.
pub fn format_general(v: f64) -> String {
    if !v.is_finite() {
        return String::new();
    }
    let v = if v.abs() < 1e-12 { 0.0 } else { v };
    if (v - v.round()).abs() < 1e-7 && v.abs() < 1e12 {
        format!("{:.0}", v.round())
    } else if v.abs() >= 1e11 || (v.abs() > 0.0 && v.abs() < 1e-4) {
        format!("{v:.2E}")
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Format a numeric value using an Excel/OOXML `numFmt@formatCode` string.
///
/// Supports:
/// - `General`
/// - 1-to-4 `;`-separated sections (`positive;negative;zero;text`)
/// - `[Color]` and `[$₩-412]` / `[$-409]` bracketed metadata
/// - Quoted string literals `"..."` and backslash-escaped chars
/// - `#`, `0`, `?` digit placeholders, `,` thousands grouping, trailing `,` scaling (`/ 1000^k`)
/// - `%` percentage (`× 100`)
/// - `E+00` / `E-00` scientific notation
/// - Currency symbols (`$`, `₩`, `€`, `¥`)
/// - Excel serial date codes (`yyyy`, `yy`, `mmm`, `mm`, `m`, `dd`, `d`)
pub fn format_excel_number(val: f64, format_code: &str) -> String {
    format_excel_number_with_epoch(val, format_code, false)
}

/// Format a numeric value using an Excel/OOXML `numFmt@formatCode` string with `date1904` option.
pub fn format_excel_number_with_epoch(val: f64, format_code: &str, date_1904: bool) -> String {
    if !val.is_finite() {
        return String::new();
    }
    let trimmed = format_code.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("general") {
        return format_general(val);
    }

    let sections = split_format_sections(trimmed);
    let (section, force_sign) = if val > 1e-12 {
        (sections.first().copied().unwrap_or(trimmed), false)
    } else if val < -1e-12 {
        if sections.len() >= 2 {
            (sections[1], false)
        } else {
            (sections[0], true)
        }
    } else if sections.len() >= 3 {
        (sections[2], false)
    } else {
        (sections[0], false)
    };

    let cleaned = strip_brackets_and_extract_currency(section);
    if is_date_format(&cleaned) {
        return format_excel_date(val, &cleaned, date_1904);
    }

    format_numeric_section(val, &cleaned, force_sign)
}

fn split_format_sections(code: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quote = false;
    let mut prev_bs = false;
    for (i, ch) in code.char_indices() {
        if prev_bs {
            prev_bs = false;
            continue;
        }
        match ch {
            '\\' if !in_quote => prev_bs = true,
            '"' => in_quote = !in_quote,
            ';' if !in_quote => {
                parts.push(&code[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&code[start..]);
    parts
}

/// Strip `[Color]`, `[$-409]`, and `[$₩-412]` tokens while retaining currency symbols from `[$sym-...]`.
fn strip_brackets_and_extract_currency(section: &str) -> String {
    let mut out = String::with_capacity(section.len());
    let chars: Vec<char> = section.chars().collect();
    let mut i = 0;
    let mut in_quote = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            in_quote = !in_quote;
            out.push(ch);
            i += 1;
            continue;
        }
        if !in_quote && ch == '[' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ']' {
                j += 1;
            }
            let inner: String = chars[i + 1..j].iter().collect();
            if let Some(rest) = inner.strip_prefix('$') {
                let sym = rest.split('-').next().unwrap_or("");
                if !sym.is_empty() {
                    out.push('"');
                    out.push_str(sym);
                    out.push('"');
                }
            }
            i = (j + 1).min(chars.len());
            continue;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn is_date_format(section: &str) -> bool {
    let mut in_quote = false;
    let mut prev_bs = false;
    let mut has_date_token = false;
    let mut has_num_placeholder = false;
    for ch in section.chars() {
        if prev_bs {
            prev_bs = false;
            continue;
        }
        match ch {
            '\\' if !in_quote => prev_bs = true,
            '"' => in_quote = !in_quote,
            '#' | '0' | '?' | '%' if !in_quote => has_num_placeholder = true,
            'y' | 'Y' | 'm' | 'M' | 'd' | 'D' if !in_quote => has_date_token = true,
            _ => {}
        }
    }
    has_date_token && !has_num_placeholder
}

/// Convert an Excel serial date number (1900 or 1904 epoch) to `(year, month, day)`.
fn excel_serial_to_ymd(serial: f64, date_1904: bool) -> (i32, u32, u32) {
    let days = serial.floor() as i64;
    // Unix epoch (1970-01-01) is serial 25569 in 1900 system (accounting for Lotus 1900 leap bug)
    // and 24107 in 1904 system.
    let unix_days = if date_1904 {
        days - 24_107
    } else {
        days - 25_569
    };
    civil_from_days(unix_days)
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> Y, M, D).
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

fn format_excel_date(val: f64, section: &str, date_1904: bool) -> String {
    const MONTHS_SHORT: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day) = excel_serial_to_ymd(val, date_1904);
    let chars: Vec<char> = section.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut in_quote = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if !in_quote && ch == '\\' && i + 1 < chars.len() {
            out.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if in_quote {
            out.push(ch);
            i += 1;
            continue;
        }
        let lower = ch.to_ascii_lowercase();
        if matches!(lower, 'y' | 'm' | 'd') {
            let mut count = 1usize;
            while i + count < chars.len() && chars[i + count].to_ascii_lowercase() == lower {
                count += 1;
            }
            match lower {
                'y' => {
                    if count <= 2 {
                        out.push_str(&format!("{:02}", year.rem_euclid(100)));
                    } else {
                        out.push_str(&format!("{year:04}"));
                    }
                }
                'm' => {
                    if count == 1 {
                        out.push_str(&format!("{month}"));
                    } else if count == 2 {
                        out.push_str(&format!("{month:02}"));
                    } else {
                        let idx = (month.saturating_sub(1) as usize).min(11);
                        out.push_str(MONTHS_SHORT[idx]);
                    }
                }
                'd' => {
                    if count == 1 {
                        out.push_str(&format!("{day}"));
                    } else {
                        out.push_str(&format!("{day:02}"));
                    }
                }
                _ => {}
            }
            i += count;
        } else if ch == '_' {
            // Skip spacing character (`_)`)
            i = (i + 2).min(chars.len());
        } else if ch == '*' {
            i = (i + 2).min(chars.len());
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

fn format_numeric_section(val: f64, section: &str, force_neg_sign: bool) -> String {
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut num_part = String::new();
    let mut saw_num = false;
    let mut in_num = false;
    let mut is_percent = false;
    let mut is_sci = false;
    let mut sci_plus = true;
    let mut sci_digits = 2usize;

    let chars: Vec<char> = section.chars().collect();
    let mut i = 0;
    let mut in_quote = false;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if !in_quote && ch == '\\' && i + 1 < chars.len() {
            let target = if saw_num { &mut suffix } else { &mut prefix };
            target.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if !in_quote && (ch == '_' || ch == '*') {
            // Layout padding directives `_)` or `* `
            i = (i + 2).min(chars.len());
            continue;
        }
        if in_quote {
            let target = if saw_num { &mut suffix } else { &mut prefix };
            target.push(ch);
            i += 1;
            continue;
        }

        if matches!(ch, '#' | '0' | '?' | '.' | ',') {
            saw_num = true;
            in_num = true;
            num_part.push(ch);
            i += 1;
            continue;
        }

        if (ch == 'E' || ch == 'e')
            && in_num
            && i + 1 < chars.len()
            && (chars[i + 1] == '+' || chars[i + 1] == '-')
        {
            is_sci = true;
            sci_plus = chars[i + 1] == '+';
            i += 2;
            let mut d = 0usize;
            while i < chars.len() && (chars[i] == '0' || chars[i] == '#') {
                d += 1;
                i += 1;
            }
            sci_digits = d.max(1);
            in_num = false;
            continue;
        }

        if ch == '%' {
            is_percent = true;
            let target = if saw_num { &mut suffix } else { &mut prefix };
            target.push('%');
            in_num = false;
            i += 1;
            continue;
        }

        in_num = false;
        let target = if saw_num { &mut suffix } else { &mut prefix };
        target.push(ch);
        i += 1;
    }

    if !saw_num {
        if prefix.eq_ignore_ascii_case("general") {
            return format_general(val);
        }
        return format!("{prefix}{suffix}");
    }

    // Count trailing commas for thousands scaling (each trailing comma divides by 1000).
    let mut scale_commas = 0u32;
    let mut core = num_part.as_str();
    while let Some(stripped) = core.strip_suffix(',') {
        scale_commas += 1;
        core = stripped;
    }

    let mut scaled = val.abs();
    if is_percent {
        scaled *= 100.0;
    }
    if scale_commas > 0 {
        scaled /= 1000f64.powi(scale_commas as i32);
    }

    let (int_pat, frac_pat) = match core.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (core, None),
    };
    let use_thousands = int_pat.contains(',');
    let min_int_zeros = int_pat.chars().filter(|&c| c == '0').count();
    let frac_required = frac_pat
        .map(|f| f.chars().filter(|&c| c == '0').count())
        .unwrap_or(0);
    let frac_total = frac_pat
        .map(|f| f.chars().filter(|&c| matches!(c, '0' | '#' | '?')).count())
        .unwrap_or(0);

    let formatted_num = if is_sci {
        if scaled == 0.0 {
            let mantissa = format!("{:.*}", frac_total, 0.0);
            let exp_sign = if sci_plus { "+" } else { "" };
            format!("{mantissa}E{exp_sign}{:0width$}", 0, width = sci_digits)
        } else {
            let exp = scaled.log10().floor() as i32;
            let mant = scaled / 10f64.powi(exp);
            let mant_str = format!("{mant:.frac_total$}");
            let exp_sign = if exp < 0 {
                "-"
            } else if sci_plus {
                "+"
            } else {
                ""
            };
            format!(
                "{mant_str}E{exp_sign}{:0width$}",
                exp.abs(),
                width = sci_digits
            )
        }
    } else {
        let raw = format!("{scaled:.frac_total$}");
        let (int_str, frac_str) = match raw.split_once('.') {
            Some((a, b)) => (a.to_string(), Some(b.to_string())),
            None => (raw, None),
        };
        let mut int_padded = if int_str.len() < min_int_zeros {
            format!("{}{}", "0".repeat(min_int_zeros - int_str.len()), int_str)
        } else if min_int_zeros == 0 && int_str == "0" && frac_total > 0 {
            String::new()
        } else {
            int_str
        };
        if use_thousands && int_padded.len() > 3 {
            int_padded = insert_thousands_commas(&int_padded);
        }
        if let Some(mut f) = frac_str {
            while f.len() > frac_required && f.ends_with('0') {
                f.pop();
            }
            if f.is_empty() {
                if int_padded.is_empty() {
                    "0".to_string()
                } else {
                    int_padded
                }
            } else {
                format!("{int_padded}.{f}")
            }
        } else {
            int_padded
        }
    };

    let sign = if force_neg_sign && val < -1e-12 {
        "-"
    } else {
        ""
    };
    format!("{sign}{prefix}{formatted_num}{suffix}")
}

fn insert_thousands_commas(digits: &str) -> String {
    let bytes = digits.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

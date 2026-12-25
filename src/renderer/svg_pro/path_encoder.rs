//! Bit-fast compact SVG 2.0 path `d` serializer, fixed-precision number formatter,
//! XML 1.0 escaper, and streaming chunked writer (`SvgChunkWriter`).
//!
//! Designed for zero-`unsafe`, 100% `wasm32`-safe deterministic serialization:
//! - Quantizes coordinates once before relative-delta calculation so relative commands
//!   never accumulate floating-point drift across long contours.
//! - Canonicalizes `-0.0`, sub-epsilon negative values, `NaN`, and `±Inf` to `0`, and
//!   strips redundant trailing decimal zeros (`12.50` -> `12.5`, `12.00` -> `12`).
//! - Detects horizontal (`H`/`h`), vertical (`V`/`v`), smooth cubic (`S`/`s`), and
//!   smooth quadratic (`T`/`t`) commands, selecting the shorter byte representation
//!   between absolute and relative forms while leveraging implicit SVG command repeat
//!   and space elision before `-`.

use crate::paint::{PathCmd, PathVerb, Transform2D, VectorPath, fnv1a_64};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;

/// Maximum supported fractional decimal precision for compact SVG number formatting.
pub const MAX_PRECISION: u8 = 6;

/// Powers of 10 indexed by precision `0..=6`.
const POW10_U64: [u64; 7] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000];

/// Powers of 10 as `f64` indexed by precision `0..=6`.
const POW10_F64: [f64; 7] = [1.0, 10.0, 100.0, 1_000.0, 10_000.0, 100_000.0, 1_000_000.0];

/// Two-digit ASCII decimal lookup table for stack-only integer formatting.
const DEC_LUT: &[u8; 200] = b"\
00010203040506070809\
10111213141516171819\
20212223242526272829\
30313233343536373839\
40414243444546474849\
50515253545556575859\
60616263646566676869\
70717273747576777879\
80818283848586878889\
90919293949596979899";

/// Uppercase hexadecimal nibble table for `#RRGGBB` formatting.
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// Quantize a floating-point value to `precision` decimal digits (clamped to `0..=6`)
/// and return the scaled integer (`(val * 10^precision).round() as i64`) when representable,
/// or `None` for non-finite or overflow values.
#[inline]
pub fn quantize_scaled(val: f64, precision: u8) -> Option<i64> {
    if !val.is_finite() {
        return Some(0);
    }
    let p = precision.min(MAX_PRECISION) as usize;
    let scaled_f = (val * POW10_F64[p]).round();
    if scaled_f.abs() >= 4.5e15 {
        return None;
    }
    let scaled = scaled_f as i64;
    Some(scaled)
}

/// Quantize a floating-point value to `precision` decimal digits, canonicalizing `-0.0`,
/// `NaN`, and `±Inf` to `+0.0`.
#[inline]
pub fn quantize_f64(val: f64, precision: u8) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let p = precision.min(MAX_PRECISION) as usize;
    let scale = POW10_F64[p];
    // Adding +0.0 turns IEEE-754 -0.0 into +0.0 without a float comparison.
    (val * scale).round() / scale + 0.0
}

/// Write a scaled integer representing `scaled / 10^precision` with zero heap allocation
/// and trimmed trailing zeros (`1250` @ p=2 -> `"12.5"`, `1200` @ p=2 -> `"12"`, `0` -> `"0"`).
#[inline]
pub fn write_scaled_compact(out: &mut String, scaled: i64, precision: u8) {
    if scaled == 0 {
        out.push('0');
        return;
    }
    let p = precision.min(MAX_PRECISION) as usize;
    let neg = scaled < 0;
    let abs = scaled.unsigned_abs();
    let div = POW10_U64[p];
    let mut int_part = abs / div;
    let mut frac_part = abs % div;

    let mut buf = [0u8; 32];
    let mut pos = buf.len();

    if p > 0 && frac_part > 0 {
        let mut digits_left = p;
        while digits_left > 0 && frac_part.is_multiple_of(10) {
            frac_part /= 10;
            digits_left -= 1;
        }
        while digits_left > 0 {
            pos -= 1;
            buf[pos] = b'0' + (frac_part % 10) as u8;
            frac_part /= 10;
            digits_left -= 1;
        }
        pos -= 1;
        buf[pos] = b'.';
    }

    if int_part == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while int_part >= 100 {
            let rem = (int_part % 100) as usize;
            int_part /= 100;
            let idx = rem * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        }
        if int_part >= 10 {
            let idx = (int_part as usize) * 2;
            pos -= 2;
            buf[pos] = DEC_LUT[idx];
            buf[pos + 1] = DEC_LUT[idx + 1];
        } else {
            pos -= 1;
            buf[pos] = b'0' + (int_part as u8);
        }
    }

    if neg {
        pos -= 1;
        buf[pos] = b'-';
    }

    if let Ok(s) = std::str::from_utf8(&buf[pos..]) {
        out.push_str(s);
    }
}

/// Format a floating-point number into `out` at `precision` decimals (`0..=6`),
/// stripping trailing decimal zeros and canonicalizing `-0.0` / `NaN` / `±Inf` to `"0"`.
#[inline]
pub fn write_compact_number(out: &mut String, val: f64, precision: u8) {
    let p = precision.min(MAX_PRECISION);
    if let Some(scaled) = quantize_scaled(val, p) {
        write_scaled_compact(out, scaled, p);
        return;
    }
    if !val.is_finite() {
        out.push('0');
        return;
    }
    // Large finite fallback: format with std and trim trailing zeros cleanly.
    use std::fmt::Write as _;
    let mut tmp = String::with_capacity(32);
    let _ = write!(tmp, "{val:.*}", p as usize);
    let trimmed = if tmp.contains('.') {
        tmp.trim_end_matches('0').trim_end_matches('.')
    } else {
        tmp.as_str()
    };
    if trimmed.is_empty() || trimmed == "-0" {
        out.push('0');
    } else {
        out.push_str(trimmed);
    }
}

/// Format a floating-point value as a compact SVG decimal string (`12.50` -> `"12.5"`, `-0.0` -> `"0"`).
#[inline]
pub fn format_compact_number(val: f64, precision: u8) -> String {
    let mut s = String::with_capacity(16);
    write_compact_number(&mut s, val, precision);
    s
}

/// Write a `#RRGGBB` or short `#RGB` hex color when `minify` is enabled and nibbles pair cleanly.
#[inline]
pub fn write_compact_hex_rgb(out: &mut String, r: u8, g: u8, b: u8, minify: bool) {
    let r_hi = r >> 4;
    let r_lo = r & 0x0F;
    let g_hi = g >> 4;
    let g_lo = g & 0x0F;
    let b_hi = b >> 4;
    let b_lo = b & 0x0F;
    if minify && r_hi == r_lo && g_hi == g_lo && b_hi == b_lo {
        let bytes = [
            b'#',
            HEX_UPPER[r_hi as usize],
            HEX_UPPER[g_hi as usize],
            HEX_UPPER[b_hi as usize],
        ];
        if let Ok(s) = std::str::from_utf8(&bytes) {
            out.push_str(s);
        }
    } else {
        let bytes = [
            b'#',
            HEX_UPPER[r_hi as usize],
            HEX_UPPER[r_lo as usize],
            HEX_UPPER[g_hi as usize],
            HEX_UPPER[g_lo as usize],
            HEX_UPPER[b_hi as usize],
            HEX_UPPER[b_lo as usize],
        ];
        if let Ok(s) = std::str::from_utf8(&bytes) {
            out.push_str(s);
        }
    }
}

/// Format an SVG `transform` attribute value using the most compact equivalent representation
/// (`translate(...)`, `scale(...)`, or `matrix(...)`), returning `None` for identity matrices.
pub fn format_compact_transform(m: &Transform2D, precision: u8) -> Option<String> {
    if !m.is_finite() || m.is_identity() {
        return None;
    }
    let mut out = String::with_capacity(48);
    write_compact_transform(&mut out, m, precision);
    if out.is_empty() { None } else { Some(out) }
}

/// Write a compact SVG transform (`translate`, `scale`, or `matrix`) into `out`.
/// Writes nothing if `m` is identity or non-finite.
pub fn write_compact_transform(out: &mut String, m: &Transform2D, precision: u8) {
    if !m.is_finite() || m.is_identity() {
        return;
    }
    let p_mat = precision.clamp(4, MAX_PRECISION);
    let p_pos = precision.min(MAX_PRECISION);
    let is_pure_translate = (m.a - 1.0).abs() < 1e-6
        && m.b.abs() < 1e-6
        && m.c.abs() < 1e-6
        && (m.d - 1.0).abs() < 1e-6;
    if is_pure_translate {
        let ex = quantize_f64(m.e, p_pos);
        let ey = quantize_f64(m.f, p_pos);
        if ex.abs() < 1e-12 && ey.abs() < 1e-12 {
            return;
        }
        out.push_str("translate(");
        write_compact_number(out, ex, p_pos);
        if ey.abs() >= 1e-12 {
            out.push(' ');
            write_compact_number(out, ey, p_pos);
        }
        out.push(')');
        return;
    }
    let is_pure_scale =
        m.b.abs() < 1e-6 && m.c.abs() < 1e-6 && m.e.abs() < 1e-6 && m.f.abs() < 1e-6;
    if is_pure_scale {
        let sx = quantize_f64(m.a, p_mat);
        let sy = quantize_f64(m.d, p_mat);
        if (sx - 1.0).abs() < 1e-6 && (sy - 1.0).abs() < 1e-6 {
            return;
        }
        out.push_str("scale(");
        write_compact_number(out, sx, p_mat);
        if (sx - sy).abs() >= 1e-6 {
            out.push(' ');
            write_compact_number(out, sy, p_mat);
        }
        out.push(')');
        return;
    }
    out.push_str("matrix(");
    write_compact_number(out, m.a, p_mat);
    out.push(' ');
    write_compact_number(out, m.b, p_mat);
    out.push(' ');
    write_compact_number(out, m.c, p_mat);
    out.push(' ');
    write_compact_number(out, m.d, p_mat);
    out.push(' ');
    write_compact_number(out, m.e, p_pos);
    out.push(' ');
    write_compact_number(out, m.f, p_pos);
    out.push(')');
}

/// Returns `true` if `ch` is a legal XML 1.0 character (W3C XML 1.0 Fifth Edition §2.2).
#[inline]
pub const fn is_valid_xml_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

/// Escape text content for XML element bodies (`&`, `<`, `>`), stripping illegal XML 1.0
/// control characters while preserving `\t`, `\n`, and `\r`.
pub fn write_xml_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if is_valid_xml_char(c) => out.push(c),
            _ => {}
        }
    }
}

/// Escape text content for double-quoted XML attributes (`&`, `<`, `>`, `"`, `'`, control chars).
pub fn write_xml_attr(out: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c if is_valid_xml_char(c) => out.push(c),
            _ => {}
        }
    }
}

/// Return an XML-escaped copy of element text content.
pub fn escape_xml_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    write_xml_text(&mut out, text);
    out
}

/// Return an XML-escaped copy of an attribute value.
pub fn escape_xml_attr(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    write_xml_attr(&mut out, value);
    out
}

/// Sanitize an arbitrary string into a valid SVG/XML `id` NCName token (`[A-Za-z_][A-Za-z0-9._-]*`).
pub fn sanitize_xml_id(raw: &str, fallback_prefix: &str) -> String {
    let mut out = String::with_capacity(raw.len() + fallback_prefix.len() + 1);
    for (idx, ch) in raw.chars().enumerate() {
        let ok = if idx == 0 {
            ch.is_ascii_alphabetic() || ch == '_'
        } else {
            ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.'
        };
        if ok {
            out.push(ch);
        } else if idx == 0 && (ch.is_ascii_digit() || ch == '-') {
            out.push_str(fallback_prefix);
            out.push('_');
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str(fallback_prefix);
    }
    out
}

/// Configuration knobs for [`CompactPathEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathEncoderOptions {
    /// Fractional decimal digits (`0..=6`, default `2`).
    pub precision: u8,
    /// Pick the shorter byte representation between relative and absolute commands.
    pub use_relative_heuristic: bool,
    /// Emit `H`/`h` for horizontal segments and `V`/`v` for vertical segments.
    pub emit_shorthand_hv: bool,
    /// Emit `S`/`s` for reflected cubic curves and `T`/`t` for reflected quadratic curves.
    pub emit_smooth_curves: bool,
    /// Omit redundant whitespace after command letters and before negative numbers.
    pub omit_redundant_spaces: bool,
    /// Collapse zero-length `LineTo` segments that stay on the current quantized point.
    pub collapse_zero_length_segments: bool,
}

impl Default for PathEncoderOptions {
    fn default() -> Self {
        Self {
            precision: 2,
            use_relative_heuristic: true,
            emit_shorthand_hv: true,
            emit_smooth_curves: true,
            omit_redundant_spaces: true,
            collapse_zero_length_segments: true,
        }
    }
}

impl PathEncoderOptions {
    /// Construct options tuned for a specific decimal precision.
    pub fn with_precision(precision: u8) -> Self {
        Self {
            precision: precision.min(MAX_PRECISION),
            ..Self::default()
        }
    }

    /// Construct conservative readable options (keeps spaces between tokens, uses absolute/relative).
    pub fn readable(precision: u8) -> Self {
        Self {
            precision: precision.min(MAX_PRECISION),
            use_relative_heuristic: true,
            emit_shorthand_hv: true,
            emit_smooth_curves: true,
            omit_redundant_spaces: false,
            collapse_zero_length_segments: true,
        }
    }
}

/// Telemetry counters gathered while encoding a path with [`CompactPathEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathEncodeMetrics {
    pub verb_count: usize,
    pub compact_bytes: usize,
    pub verbose_bytes: usize,
    pub h_count: usize,
    pub v_count: usize,
    pub s_count: usize,
    pub t_count: usize,
    pub relative_count: usize,
    pub absolute_count: usize,
    pub collapsed_segments: usize,
}

impl PathEncodeMetrics {
    /// Compression ratio (`verbose_bytes / compact_bytes`), or `1.0` for empty paths.
    pub fn compression_ratio(&self) -> f64 {
        if self.compact_bytes == 0 {
            1.0
        } else {
            self.verbose_bytes as f64 / self.compact_bytes as f64
        }
    }
}

/// Scaled integer 2D point in quantized coordinate space (`value * 10^precision`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct QPoint {
    x: i64,
    y: i64,
}

impl QPoint {
    #[inline]
    fn quantize(x: f64, y: f64, precision: u8) -> Option<Self> {
        Some(Self {
            x: quantize_scaled(x, precision)?,
            y: quantize_scaled(y, precision)?,
        })
    }

    #[inline]
    const fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x.saturating_sub(rhs.x),
            y: self.y.saturating_sub(rhs.y),
        }
    }
}

/// High-efficiency compact SVG `d` path encoder supporting shortest-byte relative vs absolute
/// command selection, `H`/`h`/`V`/`v` shorthands, `S`/`s`/`T`/`t` smooth curve reflection,
/// implicit command repetition, and zero-drift quantized deltas.
#[derive(Debug, Clone)]
pub struct CompactPathEncoder {
    options: PathEncoderOptions,
}

impl Default for CompactPathEncoder {
    fn default() -> Self {
        Self::new(PathEncoderOptions::default())
    }
}

impl CompactPathEncoder {
    /// Create a new path encoder with explicit options.
    pub fn new(options: PathEncoderOptions) -> Self {
        Self {
            options: PathEncoderOptions {
                precision: options.precision.min(MAX_PRECISION),
                ..options
            },
        }
    }

    /// Return active encoder options.
    pub const fn options(&self) -> PathEncoderOptions {
        self.options
    }

    /// Encode a Paint IR v2 [`VectorPath`] into a compact SVG `d` string.
    pub fn encode_vector_path(&self, path: &VectorPath) -> String {
        self.encode_verbs(&path.verbs)
    }

    /// Encode a Paint IR v2 [`VectorPath`] into `out`, returning encoding metrics.
    pub fn encode_vector_path_into(
        &self,
        path: &VectorPath,
        out: &mut String,
    ) -> PathEncodeMetrics {
        self.encode_verbs_into(&path.verbs, out)
    }

    /// Encode a legacy v1 [`PathCmd`] slice into a compact SVG `d` string.
    pub fn encode_path_cmds(&self, cmds: &[PathCmd]) -> String {
        let verbs: Vec<PathVerb> = cmds.iter().copied().map(PathVerb::from).collect();
        self.encode_verbs(&verbs)
    }

    /// Encode a [`PathVerb`] slice into a compact SVG `d` string.
    pub fn encode_verbs(&self, verbs: &[PathVerb]) -> String {
        let mut out = String::with_capacity(verbs.len() * 14);
        let _ = self.encode_verbs_into(verbs, &mut out);
        out
    }

    /// Encode a [`PathVerb`] slice into `out` and return detailed [`PathEncodeMetrics`].
    pub fn encode_verbs_into(&self, verbs: &[PathVerb], out: &mut String) -> PathEncodeMetrics {
        let start_len = out.len();
        let mut metrics = PathEncodeMetrics {
            verb_count: verbs.len(),
            ..PathEncodeMetrics::default()
        };
        if verbs.is_empty() {
            return metrics;
        }

        let p = self.options.precision;
        let mut cur = QPoint::default();
        let mut subpath_start = QPoint::default();
        let mut has_started = false;
        let mut last_cmd: Option<u8> = None;
        let mut prev_cubic_cp2: Option<QPoint> = None;
        let mut prev_quad_cp1: Option<QPoint> = None;

        // Reusable scratch buffers for candidate comparison (zero per-verb heap growth).
        let mut abs_buf = String::with_capacity(64);
        let mut rel_buf = String::with_capacity(64);

        for &verb in verbs {
            match verb {
                PathVerb::MoveTo { x, y } => {
                    let Some(pt) = QPoint::quantize(x, y, p) else {
                        self.encode_unquantized_fallback(verb, out);
                        last_cmd = Some(b'M');
                        prev_cubic_cp2 = None;
                        prev_quad_cp1 = None;
                        has_started = true;
                        continue;
                    };
                    if !has_started {
                        // First command in SVG path MUST be absolute `M`.
                        self.write_candidate(&mut abs_buf, b'M', None, &[pt.x, pt.y]);
                        out.push_str(&abs_buf);
                        last_cmd = Some(b'M');
                        metrics.absolute_count += 1;
                    } else {
                        let d = pt.sub(cur);
                        self.write_candidate(&mut abs_buf, b'M', None, &[pt.x, pt.y]);
                        if self.options.use_relative_heuristic {
                            self.write_candidate(&mut rel_buf, b'm', None, &[d.x, d.y]);
                            if rel_buf.len() < abs_buf.len() {
                                self.push_sep_if_needed(out, &rel_buf);
                                out.push_str(&rel_buf);
                                last_cmd = Some(b'm');
                                metrics.relative_count += 1;
                            } else {
                                self.push_sep_if_needed(out, &abs_buf);
                                out.push_str(&abs_buf);
                                last_cmd = Some(b'M');
                                metrics.absolute_count += 1;
                            }
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'M');
                            metrics.absolute_count += 1;
                        }
                    }
                    cur = pt;
                    subpath_start = pt;
                    has_started = true;
                    prev_cubic_cp2 = None;
                    prev_quad_cp1 = None;
                }
                PathVerb::LineTo { x, y } => {
                    let Some(pt) = QPoint::quantize(x, y, p) else {
                        self.encode_unquantized_fallback(verb, out);
                        last_cmd = Some(b'L');
                        prev_cubic_cp2 = None;
                        prev_quad_cp1 = None;
                        continue;
                    };
                    let d = pt.sub(cur);
                    if self.options.collapse_zero_length_segments && d.x == 0 && d.y == 0 {
                        metrics.collapsed_segments += 1;
                        prev_cubic_cp2 = None;
                        prev_quad_cp1 = None;
                        continue;
                    }

                    if self.options.emit_shorthand_hv && d.y == 0 {
                        let abs_imp = if last_cmd == Some(b'H') {
                            Some(b'H')
                        } else {
                            None
                        };
                        let rel_imp = if last_cmd == Some(b'h') {
                            Some(b'h')
                        } else {
                            None
                        };
                        self.write_candidate(&mut abs_buf, b'H', abs_imp, &[pt.x]);
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(&mut rel_buf, b'h', rel_imp, &[d.x]);
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b'h');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'H');
                            metrics.absolute_count += 1;
                        }
                        metrics.h_count += 1;
                    } else if self.options.emit_shorthand_hv && d.x == 0 {
                        let abs_imp = if last_cmd == Some(b'V') {
                            Some(b'V')
                        } else {
                            None
                        };
                        let rel_imp = if last_cmd == Some(b'v') {
                            Some(b'v')
                        } else {
                            None
                        };
                        self.write_candidate(&mut abs_buf, b'V', abs_imp, &[pt.y]);
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(&mut rel_buf, b'v', rel_imp, &[d.y]);
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b'v');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'V');
                            metrics.absolute_count += 1;
                        }
                        metrics.v_count += 1;
                    } else {
                        // In SVG, extra coordinate pairs after `M` are implicit `L`, and after `m` are implicit `l`.
                        let abs_imp = if matches!(last_cmd, Some(b'L') | Some(b'M')) {
                            Some(b'L')
                        } else {
                            None
                        };
                        let rel_imp = if matches!(last_cmd, Some(b'l') | Some(b'm')) {
                            Some(b'l')
                        } else {
                            None
                        };
                        self.write_candidate(&mut abs_buf, b'L', abs_imp, &[pt.x, pt.y]);
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(&mut rel_buf, b'l', rel_imp, &[d.x, d.y]);
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b'l');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'L');
                            metrics.absolute_count += 1;
                        }
                    }

                    cur = pt;
                    prev_cubic_cp2 = None;
                    prev_quad_cp1 = None;
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    let (Some(cp1), Some(pt)) =
                        (QPoint::quantize(x1, y1, p), QPoint::quantize(x, y, p))
                    else {
                        self.encode_unquantized_fallback(verb, out);
                        last_cmd = Some(b'Q');
                        prev_cubic_cp2 = None;
                        prev_quad_cp1 = None;
                        continue;
                    };
                    let is_smooth = self.options.emit_smooth_curves
                        && prev_quad_cp1.is_some_and(|prev| {
                            let refl_x = cur.x.saturating_mul(2).saturating_sub(prev.x);
                            let refl_y = cur.y.saturating_mul(2).saturating_sub(prev.y);
                            refl_x == cp1.x && refl_y == cp1.y
                        });
                    let d = pt.sub(cur);
                    if is_smooth {
                        let abs_imp = if last_cmd == Some(b'T') {
                            Some(b'T')
                        } else {
                            None
                        };
                        let rel_imp = if last_cmd == Some(b't') {
                            Some(b't')
                        } else {
                            None
                        };
                        self.write_candidate(&mut abs_buf, b'T', abs_imp, &[pt.x, pt.y]);
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(&mut rel_buf, b't', rel_imp, &[d.x, d.y]);
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b't');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'T');
                            metrics.absolute_count += 1;
                        }
                        metrics.t_count += 1;
                    } else {
                        let d1 = cp1.sub(cur);
                        let abs_imp = if last_cmd == Some(b'Q') {
                            Some(b'Q')
                        } else {
                            None
                        };
                        let rel_imp = if last_cmd == Some(b'q') {
                            Some(b'q')
                        } else {
                            None
                        };
                        self.write_candidate(
                            &mut abs_buf,
                            b'Q',
                            abs_imp,
                            &[cp1.x, cp1.y, pt.x, pt.y],
                        );
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(
                                &mut rel_buf,
                                b'q',
                                rel_imp,
                                &[d1.x, d1.y, d.x, d.y],
                            );
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b'q');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'Q');
                            metrics.absolute_count += 1;
                        }
                    }
                    cur = pt;
                    prev_quad_cp1 = Some(cp1);
                    prev_cubic_cp2 = None;
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let (Some(cp1), Some(cp2), Some(pt)) = (
                        QPoint::quantize(x1, y1, p),
                        QPoint::quantize(x2, y2, p),
                        QPoint::quantize(x, y, p),
                    ) else {
                        self.encode_unquantized_fallback(verb, out);
                        last_cmd = Some(b'C');
                        prev_cubic_cp2 = None;
                        prev_quad_cp1 = None;
                        continue;
                    };
                    let is_smooth = self.options.emit_smooth_curves
                        && prev_cubic_cp2.is_some_and(|prev| {
                            let refl_x = cur.x.saturating_mul(2).saturating_sub(prev.x);
                            let refl_y = cur.y.saturating_mul(2).saturating_sub(prev.y);
                            refl_x == cp1.x && refl_y == cp1.y
                        });
                    let d2 = cp2.sub(cur);
                    let d = pt.sub(cur);
                    if is_smooth {
                        let abs_imp = if last_cmd == Some(b'S') {
                            Some(b'S')
                        } else {
                            None
                        };
                        let rel_imp = if last_cmd == Some(b's') {
                            Some(b's')
                        } else {
                            None
                        };
                        self.write_candidate(
                            &mut abs_buf,
                            b'S',
                            abs_imp,
                            &[cp2.x, cp2.y, pt.x, pt.y],
                        );
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(
                                &mut rel_buf,
                                b's',
                                rel_imp,
                                &[d2.x, d2.y, d.x, d.y],
                            );
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b's');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'S');
                            metrics.absolute_count += 1;
                        }
                        metrics.s_count += 1;
                    } else {
                        let d1 = cp1.sub(cur);
                        let abs_imp = if last_cmd == Some(b'C') {
                            Some(b'C')
                        } else {
                            None
                        };
                        let rel_imp = if last_cmd == Some(b'c') {
                            Some(b'c')
                        } else {
                            None
                        };
                        self.write_candidate(
                            &mut abs_buf,
                            b'C',
                            abs_imp,
                            &[cp1.x, cp1.y, cp2.x, cp2.y, pt.x, pt.y],
                        );
                        let chose_rel = if self.options.use_relative_heuristic {
                            self.write_candidate(
                                &mut rel_buf,
                                b'c',
                                rel_imp,
                                &[d1.x, d1.y, d2.x, d2.y, d.x, d.y],
                            );
                            rel_buf.len() < abs_buf.len()
                        } else {
                            false
                        };
                        if chose_rel {
                            self.push_sep_if_needed(out, &rel_buf);
                            out.push_str(&rel_buf);
                            last_cmd = Some(b'c');
                            metrics.relative_count += 1;
                        } else {
                            self.push_sep_if_needed(out, &abs_buf);
                            out.push_str(&abs_buf);
                            last_cmd = Some(b'C');
                            metrics.absolute_count += 1;
                        }
                    }
                    cur = pt;
                    prev_cubic_cp2 = Some(cp2);
                    prev_quad_cp1 = None;
                }
                PathVerb::Close => {
                    if last_cmd != Some(b'z') && last_cmd != Some(b'Z') {
                        if !self.options.omit_redundant_spaces && !out.is_empty() {
                            out.push(' ');
                        }
                        out.push('z');
                        last_cmd = Some(b'z');
                    }
                    cur = subpath_start;
                    prev_cubic_cp2 = None;
                    prev_quad_cp1 = None;
                }
            }
        }

        metrics.compact_bytes = out.len().saturating_sub(start_len);
        metrics.verbose_bytes = estimate_verbose_verbs_bytes(verbs, p);
        metrics
    }

    /// Format a candidate command segment into `buf`. If `implicit_cmd == Some(cmd)`,
    /// omits the command letter so repeated commands chain directly.
    fn write_candidate(&self, buf: &mut String, cmd: u8, implicit_cmd: Option<u8>, coords: &[i64]) {
        buf.clear();
        let omit_cmd = implicit_cmd == Some(cmd);
        if !omit_cmd {
            buf.push(cmd as char);
        }
        let p = self.options.precision;
        for (idx, &val) in coords.iter().enumerate() {
            if idx == 0 {
                if omit_cmd && (!self.options.omit_redundant_spaces || val >= 0) {
                    buf.push(' ');
                }
            } else if !self.options.omit_redundant_spaces || val >= 0 {
                buf.push(' ');
            }
            write_scaled_compact(buf, val, p);
        }
    }

    /// Insert a single space separator before `segment` when required by readable mode
    /// or when two numeric tokens would otherwise touch (implicit repeated command).
    #[inline]
    fn push_sep_if_needed(&self, out: &mut String, segment: &str) {
        if out.is_empty() || segment.is_empty() {
            return;
        }
        let first = segment.as_bytes()[0];
        if first == b' ' {
            return;
        }
        if !self.options.omit_redundant_spaces {
            out.push(' ');
            return;
        }
        // If segment begins with a command letter or `-`, SVG grammar separates cleanly without space.
        if first.is_ascii_alphabetic() || first == b'-' {
            return;
        }
        let last = out.as_bytes()[out.len() - 1];
        if last.is_ascii_digit() || last == b'.' {
            out.push(' ');
        }
    }

    fn encode_unquantized_fallback(&self, verb: PathVerb, out: &mut String) {
        let p = self.options.precision;
        if !out.is_empty() {
            out.push(' ');
        }
        match verb {
            PathVerb::MoveTo { x, y } => {
                out.push('M');
                write_compact_number(out, x, p);
                out.push(' ');
                write_compact_number(out, y, p);
            }
            PathVerb::LineTo { x, y } => {
                out.push('L');
                write_compact_number(out, x, p);
                out.push(' ');
                write_compact_number(out, y, p);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                out.push('Q');
                write_compact_number(out, x1, p);
                out.push(' ');
                write_compact_number(out, y1, p);
                out.push(' ');
                write_compact_number(out, x, p);
                out.push(' ');
                write_compact_number(out, y, p);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                out.push('C');
                write_compact_number(out, x1, p);
                out.push(' ');
                write_compact_number(out, y1, p);
                out.push(' ');
                write_compact_number(out, x2, p);
                out.push(' ');
                write_compact_number(out, y2, p);
                out.push(' ');
                write_compact_number(out, x, p);
                out.push(' ');
                write_compact_number(out, y, p);
            }
            PathVerb::Close => {
                out.push('Z');
            }
        }
    }
}

/// Serialize a path verb slice in naive verbose fixed-precision absolute syntax
/// (baseline comparator for raw-vs-deduped / compact size stats).
pub fn encode_verbose_path_d(path: &VectorPath, precision: u8) -> String {
    let mut out = String::with_capacity(path.verbs.len() * 24);
    let p = precision.min(MAX_PRECISION) as usize;
    use std::fmt::Write as _;
    for (idx, &verb) in path.verbs.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        match verb {
            PathVerb::MoveTo { x, y } => {
                let _ = write!(out, "M {x:.p$} {y:.p$}");
            }
            PathVerb::LineTo { x, y } => {
                let _ = write!(out, "L {x:.p$} {y:.p$}");
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let _ = write!(out, "Q {x1:.p$} {y1:.p$} {x:.p$} {y:.p$}");
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let _ = write!(out, "C {x1:.p$} {y1:.p$} {x2:.p$} {y2:.p$} {x:.p$} {y:.p$}");
            }
            PathVerb::Close => {
                out.push('Z');
            }
        }
    }
    out
}

/// Fast byte-length estimate for naive verbose absolute SVG path encoding without allocating.
pub fn estimate_verbose_verbs_bytes(verbs: &[PathVerb], precision: u8) -> usize {
    let per_num = 4 + precision.min(MAX_PRECISION) as usize;
    let mut total = 0usize;
    for (idx, verb) in verbs.iter().enumerate() {
        if idx > 0 {
            total += 1;
        }
        total += match verb {
            PathVerb::MoveTo { .. } | PathVerb::LineTo { .. } => 2 + 2 * (per_num + 1),
            PathVerb::QuadTo { .. } => 2 + 4 * (per_num + 1),
            PathVerb::CubicTo { .. } => 2 + 6 * (per_num + 1),
            PathVerb::Close => 1,
        };
    }
    total
}

/// Normalize a positioned [`VectorPath`] by subtracting `(origin_x, origin_y)` from every point,
/// returning the origin-shifted path suitable for `<symbol>` reuse.
pub fn translate_path(path: &VectorPath, dx: f64, dy: f64) -> VectorPath {
    if dx.abs() < 1e-12 && dy.abs() < 1e-12 {
        return path.clone();
    }
    let verbs = path
        .verbs
        .iter()
        .map(|&v| match v {
            PathVerb::MoveTo { x, y } => PathVerb::MoveTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::LineTo { x, y } => PathVerb::LineTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::QuadTo { x1, y1, x, y } => PathVerb::QuadTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathVerb::CubicTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x2: x2 + dx,
                y2: y2 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::Close => PathVerb::Close,
        })
        .collect();
    VectorPath { verbs }
}

/// Shift a positioned [`VectorPath`] so its tight bounding-box top-left corner sits at `(0, 0)`,
/// returning `(normalized_path, origin_x, origin_y, local_bounds)`.
pub fn normalize_path_to_origin(path: &VectorPath) -> Option<(VectorPath, f64, f64, RectPx)> {
    let bb = path.bounding_box()?;
    let ox = if bb.x.is_finite() { bb.x } else { 0.0 };
    let oy = if bb.y.is_finite() { bb.y } else { 0.0 };
    let shifted = translate_path(path, -ox, -oy);
    let local_bounds = RectPx {
        x: 0.0,
        y: 0.0,
        width: bb.width,
        height: bb.height,
    };
    Some((shifted, ox, oy, local_bounds))
}

/// Deterministic FNV-1a hash of a compact encoded SVG `d` string.
#[inline]
pub fn hash_path_d(compact_d: &str) -> u64 {
    fnv1a_64(compact_d.as_bytes())
}

// ============================================================================
// Streaming Chunked Emission (`SvgChunkWriter` / `SvgChunkSink`)
// ============================================================================

/// Error returned by streaming SVG chunk sinks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgStreamError {
    /// Underlying I/O or sink write error.
    SinkFailed(String),
}

impl fmt::Display for SvgStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SinkFailed(msg) => write!(f, "SVG stream sink error: {msg}"),
        }
    }
}

impl std::error::Error for SvgStreamError {}

impl From<io::Error> for SvgStreamError {
    fn from(err: io::Error) -> Self {
        Self::SinkFailed(err.to_string())
    }
}

/// Consumer interface for streaming chunked SVG output (compatible with files, HTTP streams,
/// WASM JS callbacks, and in-memory buffers).
pub trait SvgChunkSink {
    /// Receive the next UTF-8 SVG chunk.
    fn write_chunk(&mut self, chunk: &str) -> Result<(), SvgStreamError>;

    /// Flush any buffered downstream state.
    fn flush(&mut self) -> Result<(), SvgStreamError> {
        Ok(())
    }
}

/// In-memory chunk sink recording individual chunks for streaming verification and inspection.
#[derive(Debug, Clone, Default)]
pub struct VecChunkSink {
    chunks: Vec<String>,
    total_bytes: usize,
    flush_count: usize,
}

impl VecChunkSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn chunks(&self) -> &[String] {
        &self.chunks
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn flush_count(&self) -> usize {
        self.flush_count
    }

    /// Concatenate all collected chunks into a single SVG string.
    pub fn concat(&self) -> String {
        let mut out = String::with_capacity(self.total_bytes);
        for chunk in &self.chunks {
            out.push_str(chunk);
        }
        out
    }
}

impl SvgChunkSink for VecChunkSink {
    fn write_chunk(&mut self, chunk: &str) -> Result<(), SvgStreamError> {
        if !chunk.is_empty() {
            self.total_bytes += chunk.len();
            self.chunks.push(chunk.to_string());
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SvgStreamError> {
        self.flush_count += 1;
        Ok(())
    }
}

/// Zero-overhead single-`String` sink for non-streaming callers reusing the streaming pipeline.
#[derive(Debug, Clone, Default)]
pub struct StringChunkSink {
    buf: String,
}

impl StringChunkSink {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: String::with_capacity(cap),
        }
    }

    pub fn into_string(self) -> String {
        self.buf
    }

    pub fn as_str(&self) -> &str {
        &self.buf
    }
}

impl SvgChunkSink for StringChunkSink {
    fn write_chunk(&mut self, chunk: &str) -> Result<(), SvgStreamError> {
        self.buf.push_str(chunk);
        Ok(())
    }
}

/// Adapter streaming UTF-8 SVG chunks into any `std::io::Write` target.
pub struct IoWriteChunkSink<W: io::Write> {
    writer: W,
    bytes_written: usize,
}

impl<W: io::Write> IoWriteChunkSink<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            bytes_written: 0,
        }
    }

    pub fn bytes_written(&self) -> usize {
        self.bytes_written
    }

    pub fn into_inner(self) -> W {
        self.writer
    }
}

impl<W: io::Write> SvgChunkSink for IoWriteChunkSink<W> {
    fn write_chunk(&mut self, chunk: &str) -> Result<(), SvgStreamError> {
        self.writer.write_all(chunk.as_bytes())?;
        self.bytes_written += chunk.len();
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SvgStreamError> {
        self.writer.flush()?;
        Ok(())
    }
}

/// Buffered streaming writer that batches SVG fragments into bounded UTF-8 chunks before
/// emitting them to an [`SvgChunkSink`], keeping peak memory flat on huge multi-page documents.
pub struct SvgChunkWriter<'a, S: SvgChunkSink + ?Sized> {
    sink: &'a mut S,
    buf: String,
    chunk_limit: usize,
    total_bytes: usize,
    chunks_emitted: usize,
    precision: u8,
}

impl<'a, S: SvgChunkSink + ?Sized> SvgChunkWriter<'a, S> {
    /// Minimum chunk buffer size (256 bytes) to avoid pathological per-character flushes.
    pub const MIN_CHUNK_SIZE: usize = 256;

    /// Default streaming chunk size (16 KiB).
    pub const DEFAULT_CHUNK_SIZE: usize = 16 * 1024;

    /// Create a new streaming chunk writer with target `chunk_limit` bytes per flush.
    pub fn new(sink: &'a mut S, chunk_limit: usize, precision: u8) -> Self {
        let limit = chunk_limit.max(Self::MIN_CHUNK_SIZE);
        Self {
            sink,
            buf: String::with_capacity(limit.min(64 * 1024)),
            chunk_limit: limit,
            total_bytes: 0,
            chunks_emitted: 0,
            precision: precision.min(MAX_PRECISION),
        }
    }

    /// Active decimal precision for number formatting helpers.
    pub const fn precision(&self) -> u8 {
        self.precision
    }

    /// Total UTF-8 bytes pushed through this writer (including currently buffered bytes).
    pub fn total_bytes(&self) -> usize {
        self.total_bytes + self.buf.len()
    }

    /// Number of non-empty chunks emitted to the sink so far.
    pub const fn chunks_emitted(&self) -> usize {
        self.chunks_emitted
    }

    /// Push a string slice, flushing completed chunks whenever the buffer exceeds `chunk_limit`.
    pub fn push_str(&mut self, s: &str) -> Result<(), SvgStreamError> {
        if s.is_empty() {
            return Ok(());
        }
        // If `s` itself is larger than `chunk_limit`, flush current buffer and emit `s` in UTF-8-safe slices.
        if s.len() >= self.chunk_limit {
            self.flush_buffer()?;
            let mut rest = s;
            while rest.len() > self.chunk_limit {
                let mut split = self.chunk_limit;
                while split > 0 && !rest.is_char_boundary(split) {
                    split -= 1;
                }
                if split == 0 {
                    // Single char wider than chunk_limit (impossible since MIN_CHUNK_SIZE=256), guard anyway.
                    break;
                }
                let (head, tail) = rest.split_at(split);
                self.sink.write_chunk(head)?;
                self.total_bytes += head.len();
                self.chunks_emitted += 1;
                rest = tail;
            }
            if !rest.is_empty() {
                self.buf.push_str(rest);
                if self.buf.len() >= self.chunk_limit {
                    self.flush_buffer()?;
                }
            }
            return Ok(());
        }

        if self.buf.len() + s.len() > self.chunk_limit && !self.buf.is_empty() {
            self.flush_buffer()?;
        }
        self.buf.push_str(s);
        if self.buf.len() >= self.chunk_limit {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Push a single character into the stream buffer.
    pub fn push_char(&mut self, ch: char) -> Result<(), SvgStreamError> {
        self.buf.push(ch);
        if self.buf.len() >= self.chunk_limit {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Push a compact decimal number formatted at the writer's precision.
    pub fn push_num(&mut self, val: f64) -> Result<(), SvgStreamError> {
        write_compact_number(&mut self.buf, val, self.precision);
        if self.buf.len() >= self.chunk_limit {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Push an unsigned integer into the stream buffer.
    pub fn push_usize(&mut self, val: usize) -> Result<(), SvgStreamError> {
        use std::fmt::Write as _;
        let _ = write!(self.buf, "{val}");
        if self.buf.len() >= self.chunk_limit {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Push XML-escaped element text.
    pub fn push_escaped_text(&mut self, text: &str) -> Result<(), SvgStreamError> {
        write_xml_text(&mut self.buf, text);
        if self.buf.len() >= self.chunk_limit {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Push XML-escaped attribute value.
    pub fn push_escaped_attr(&mut self, value: &str) -> Result<(), SvgStreamError> {
        write_xml_attr(&mut self.buf, value);
        if self.buf.len() >= self.chunk_limit {
            self.flush_buffer()?;
        }
        Ok(())
    }

    /// Flush any currently buffered bytes to the sink without calling `sink.flush()`.
    pub fn flush_buffer(&mut self) -> Result<(), SvgStreamError> {
        if !self.buf.is_empty() {
            self.sink.write_chunk(&self.buf)?;
            self.total_bytes += self.buf.len();
            self.chunks_emitted += 1;
            self.buf.clear();
        }
        Ok(())
    }

    /// Flush remaining buffered bytes and invoke `sink.flush()`, returning total bytes emitted.
    pub fn finish(mut self) -> Result<usize, SvgStreamError> {
        self.flush_buffer()?;
        self.sink.flush()?;
        Ok(self.total_bytes)
    }
}

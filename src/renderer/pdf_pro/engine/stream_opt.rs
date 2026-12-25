//! State-tracking PDF Content-Stream Compiler & Optimizer (ISO 32000-1 §8.4–§8.5, §9.3–§9.4).
//!
//! Pure-Rust, deterministic, zero-`unsafe`, `wasm32`-safe content-stream optimization pipeline:
//! - Minimal canonical numeric formatting (`-0.0` → `0`, trailing fractional zero & dot stripping)
//! - Full PDF graphics-state stack tracking (`q`/`Q`, fill & stroke Gray/RGB/CMYK/Named colors,
//!   line width/cap/join/miter-limit/dash/flatness, CTM, `/ExtGState` `/gsN`, and text state)
//! - Redundant state-setting operator elision & straight-line dead-store elimination
//! - Identity `cm` elision and consecutive `cm` matrix composition
//! - Fixed-point elimination of empty `q Q` pairs, state-only `q ... Q` blocks, and empty `BT ET`
//! - Exact `Td`/`Tj` → compact `TJ` kerning array compaction with text-line-matrix (`T_lm`)
//!   compensation, adjacent `TJ` coalescing, and single-string `[(s)] TJ` → `(s) Tj` simplification
//! - Dual interface: raw content-stream parser/optimizer ([`optimize_content_stream`]) and
//!   ergonomic programmatic builder ([`PdfStreamCompiler`]).

use crate::paint::{LineCap, LineJoin, PaintColor, Transform2D};
use crate::renderer::pdf_pro::cmyk::CmykColor;
use crate::renderer::pdf_pro::{pdf_escape_name, pdf_hex_string};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Maximum supported graphics-state nesting depth (guards against malformed input streams).
pub const MAX_GSTATE_STACK_DEPTH: usize = 256;

/// Default floating-point equality epsilon for graphics-state deduplication.
pub const DEFAULT_STATE_EPSILON: f64 = 1e-5;

/// Format a PDF real/integer with minimal canonical precision (no `-0`, no trailing fractional
/// zeros, no trailing decimal point, non-finite clamped to `0`).
pub fn format_pdf_num(value: f64, max_decimals: u8) -> String {
    let mut out = String::with_capacity(16);
    write_pdf_num(&mut out, value, max_decimals);
    out
}

/// Append a minimally formatted canonical PDF number to `out`.
pub fn write_pdf_num(out: &mut String, value: f64, max_decimals: u8) {
    if !value.is_finite() {
        out.push('0');
        return;
    }
    let decimals = max_decimals.min(6);
    let scale = match decimals {
        0 => 1.0,
        1 => 10.0,
        2 => 100.0,
        3 => 1_000.0,
        4 => 10_000.0,
        5 => 100_000.0,
        _ => 1_000_000.0,
    };
    let scaled = (value * scale).round();
    if scaled == 0.0 || !scaled.is_finite() {
        out.push('0');
        return;
    }
    // Fast integer path when within exact i64 range
    if scaled.abs() < 9.0e15 {
        let neg = scaled < 0.0;
        let abs = scaled.abs() as u64;
        let div = scale as u64;
        let int_part = abs / div;
        let frac_part = abs % div;
        if neg {
            out.push('-');
        }
        let _ = write!(out, "{int_part}");
        if frac_part > 0 && decimals > 0 {
            let mut frac_buf = [b'0'; 6];
            let mut rem = frac_part;
            for i in (0..usize::from(decimals)).rev() {
                frac_buf[i] = b'0' + (rem % 10) as u8;
                rem /= 10;
            }
            let mut end = usize::from(decimals);
            while end > 0 && frac_buf[end - 1] == b'0' {
                end -= 1;
            }
            if end > 0 {
                out.push('.');
                if let Ok(s) = std::str::from_utf8(&frac_buf[..end]) {
                    out.push_str(s);
                }
            }
        }
        return;
    }

    // Fallback for very large magnitudes
    let rounded = scaled / scale;
    let raw = match decimals {
        0 => format!("{rounded:.0}"),
        1 => format!("{rounded:.1}"),
        2 => format!("{rounded:.2}"),
        3 => format!("{rounded:.3}"),
        4 => format!("{rounded:.4}"),
        5 => format!("{rounded:.5}"),
        _ => format!("{rounded:.6}"),
    };
    let trimmed = if decimals > 0 {
        raw.trim_end_matches('0').trim_end_matches('.')
    } else {
        raw.as_str()
    };
    if trimmed.is_empty() || trimmed == "-0" {
        out.push('0');
    } else {
        out.push_str(trimmed);
    }
}

/// PDF line cap style (ISO 32000-1 Table 54).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PdfLineCap {
    #[default]
    Butt = 0,
    Round = 1,
    ProjectingSquare = 2,
}

impl PdfLineCap {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_pdf_int(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Butt),
            1 => Some(Self::Round),
            2 => Some(Self::ProjectingSquare),
            _ => None,
        }
    }
}

impl From<LineCap> for PdfLineCap {
    fn from(cap: LineCap) -> Self {
        match cap {
            LineCap::Butt => Self::Butt,
            LineCap::Round => Self::Round,
            LineCap::Square => Self::ProjectingSquare,
        }
    }
}

/// PDF line join style (ISO 32000-1 Table 55).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PdfLineJoin {
    #[default]
    Miter = 0,
    Round = 1,
    Bevel = 2,
}

impl PdfLineJoin {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_pdf_int(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Miter),
            1 => Some(Self::Round),
            2 => Some(Self::Bevel),
            _ => None,
        }
    }
}

impl From<LineJoin> for PdfLineJoin {
    fn from(join: LineJoin) -> Self {
        match join {
            LineJoin::Miter => Self::Miter,
            LineJoin::Round => Self::Round,
            LineJoin::Bevel => Self::Bevel,
        }
    }
}

/// PDF dash pattern `[dash_array] phase d`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PdfDashPattern {
    pub array: Vec<f64>,
    pub phase: f64,
}

impl PdfDashPattern {
    pub fn solid() -> Self {
        Self {
            array: Vec::new(),
            phase: 0.0,
        }
    }

    pub fn new(array: Vec<f64>, phase: f64) -> Self {
        Self { array, phase }
    }

    pub fn approx_eq(&self, other: &Self, eps: f64) -> bool {
        if self.array.len() != other.array.len() {
            return false;
        }
        if (self.phase - other.phase).abs() > eps {
            return false;
        }
        self.array
            .iter()
            .zip(other.array.iter())
            .all(|(a, b)| (a - b).abs() <= eps)
    }
}

/// Active PDF color state for either non-stroking (fill) or stroking operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfColorState {
    Gray(f64),
    Rgb(f64, f64, f64),
    Cmyk(f64, f64, f64, f64),
    Named {
        space: String,
        components: Vec<f64>,
        pattern: Option<String>,
    },
}

impl Default for PdfColorState {
    fn default() -> Self {
        // ISO 32000-1 Table 52: initial color space is DeviceGray with value 0.0 (black).
        Self::Gray(0.0)
    }
}

impl PdfColorState {
    pub fn from_paint_color(c: PaintColor) -> Self {
        Self::Rgb(
            f64::from(c.r) / 255.0,
            f64::from(c.g) / 255.0,
            f64::from(c.b) / 255.0,
        )
    }

    pub fn from_cmyk(c: CmykColor) -> Self {
        Self::Cmyk(c.c, c.m, c.y, c.k)
    }

    pub fn approx_eq(&self, other: &Self, eps: f64) -> bool {
        match (self, other) {
            (Self::Gray(a), Self::Gray(b)) => (a - b).abs() <= eps,
            (Self::Rgb(r1, g1, b1), Self::Rgb(r2, g2, b2)) => {
                (r1 - r2).abs() <= eps && (g1 - g2).abs() <= eps && (b1 - b2).abs() <= eps
            }
            (Self::Cmyk(c1, m1, y1, k1), Self::Cmyk(c2, m2, y2, k2)) => {
                (c1 - c2).abs() <= eps
                    && (m1 - m2).abs() <= eps
                    && (y1 - y2).abs() <= eps
                    && (k1 - k2).abs() <= eps
            }
            (
                Self::Named {
                    space: s1,
                    components: c1,
                    pattern: p1,
                },
                Self::Named {
                    space: s2,
                    components: c2,
                    pattern: p2,
                },
            ) => {
                s1 == s2
                    && p1 == p2
                    && c1.len() == c2.len()
                    && c1.iter().zip(c2.iter()).all(|(a, b)| (a - b).abs() <= eps)
            }
            _ => false,
        }
    }
}

/// Active PDF text state parameters (ISO 32000-1 §9.3 Table 104).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfTextState {
    pub font_name: Option<String>,
    pub font_size: f64,
    pub char_spacing: f64,
    pub word_spacing: f64,
    pub horiz_scale: f64,
    pub leading: f64,
    pub render_mode: u8,
    pub rise: f64,
    pub text_matrix: Transform2D,
    pub line_matrix: Transform2D,
    pub in_text_object: bool,
}

impl Default for PdfTextState {
    fn default() -> Self {
        Self {
            font_name: None,
            font_size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            horiz_scale: 100.0,
            leading: 0.0,
            render_mode: 0,
            rise: 0.0,
            text_matrix: Transform2D::identity(),
            line_matrix: Transform2D::identity(),
            in_text_object: false,
        }
    }
}

/// Complete tracked PDF graphics state frame pushed/popped by `q` and `Q` (ISO 32000-1 Table 52).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfGraphicsState {
    pub ctm: Transform2D,
    pub fill_color: PdfColorState,
    pub stroke_color: PdfColorState,
    pub fill_color_space: Option<String>,
    pub stroke_color_space: Option<String>,
    pub line_width: f64,
    pub line_cap: PdfLineCap,
    pub line_join: PdfLineJoin,
    pub miter_limit: f64,
    pub dash: PdfDashPattern,
    pub flatness: f64,
    pub ext_gstate: Option<String>,
    pub text: PdfTextState,
}

impl Default for PdfGraphicsState {
    fn default() -> Self {
        Self {
            ctm: Transform2D::identity(),
            fill_color: PdfColorState::Gray(0.0),
            stroke_color: PdfColorState::Gray(0.0),
            fill_color_space: None,
            stroke_color_space: None,
            line_width: 1.0,
            line_cap: PdfLineCap::Butt,
            line_join: PdfLineJoin::Miter,
            miter_limit: 10.0,
            dash: PdfDashPattern::solid(),
            flatness: 1.0,
            ext_gstate: None,
            text: PdfTextState::default(),
        }
    }
}

/// Encoded PDF string payload inside `Tj` / `TJ` / `'` operators.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PdfTextString {
    /// Literal PDF string `(...)` storing unescaped raw bytes.
    Literal(Vec<u8>),
    /// Hexadecimal PDF string `<AABB...>` storing raw bytes (e.g. 2-byte Identity-H CIDs).
    Hex(Vec<u8>),
}

impl PdfTextString {
    pub fn literal(s: &str) -> Self {
        Self::Literal(s.as_bytes().to_vec())
    }

    pub fn hex(bytes: Vec<u8>) -> Self {
        Self::Hex(bytes)
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Literal(b) | Self::Hex(b) => b.is_empty(),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Literal(b) | Self::Hex(b) => b.as_slice(),
        }
    }

    pub fn same_encoding(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Literal(_), Self::Literal(_)) | (Self::Hex(_), Self::Hex(_))
        )
    }

    /// Format into valid PDF content-stream string syntax.
    pub fn write_pdf(&self, out: &mut String) {
        match self {
            Self::Literal(bytes) => {
                out.push('(');
                for &b in bytes {
                    match b {
                        b'\\' => out.push_str("\\\\"),
                        b'(' => out.push_str("\\("),
                        b')' => out.push_str("\\)"),
                        b'\r' => out.push_str("\\r"),
                        b'\n' => out.push_str("\\n"),
                        b'\t' => out.push_str("\\t"),
                        0x20..=0x7E => out.push(b as char),
                        other => {
                            let _ = write!(out, "\\{other:03o}");
                        }
                    }
                }
                out.push(')');
            }
            Self::Hex(bytes) => {
                out.push_str(&pdf_hex_string(bytes));
            }
        }
    }
}

/// Element inside a PDF `TJ` kerning array `[ (A) -120 (V) ] TJ`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TjElement {
    Text(PdfTextString),
    /// Horizontal adjustment in thousandths of a text space unit (negative moves right, positive left).
    Kern(f64),
}

/// Structured PDF content-stream operator IR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfOp {
    // Graphics state
    SaveState,
    RestoreState,
    ConcatMatrix([f64; 6]),
    SetLineWidth(f64),
    SetLineCap(PdfLineCap),
    SetLineJoin(PdfLineJoin),
    SetMiterLimit(f64),
    SetDash(Vec<f64>, f64),
    SetFlatness(f64),
    SetExtGState(String),

    // Color
    SetFillGray(f64),
    SetStrokeGray(f64),
    SetFillRgb(f64, f64, f64),
    SetStrokeRgb(f64, f64, f64),
    SetFillCmyk(f64, f64, f64, f64),
    SetStrokeCmyk(f64, f64, f64, f64),
    SetFillColorSpace(String),
    SetStrokeColorSpace(String),
    SetFillColorN(Vec<f64>, Option<String>),
    SetStrokeColorN(Vec<f64>, Option<String>),

    // Path construction & painting
    MoveTo(f64, f64),
    LineTo(f64, f64),
    CurveTo(f64, f64, f64, f64, f64, f64),
    CurveToV(f64, f64, f64, f64),
    CurveToY(f64, f64, f64, f64),
    ClosePath,
    Rect(f64, f64, f64, f64),
    Stroke,
    CloseAndStroke,
    Fill,
    FillEvenOdd,
    FillAndStroke,
    FillEvenOddAndStroke,
    CloseFillAndStroke,
    CloseFillEvenOddAndStroke,
    EndPath,
    Clip,
    ClipEvenOdd,

    // Text
    BeginText,
    EndText,
    SetCharSpacing(f64),
    SetWordSpacing(f64),
    SetHorizScale(f64),
    SetTextLeading(f64),
    SetFont(String, f64),
    SetTextRenderMode(u8),
    SetTextRise(f64),
    MoveText(f64, f64),
    MoveTextSetLeading(f64, f64),
    SetTextMatrix([f64; 6]),
    NextLine,
    ShowText(PdfTextString),
    ShowTextArray(Vec<TjElement>),
    ShowTextNextLine(PdfTextString),

    // XObjects, Shadings, Marked Content
    DrawXObject(String),
    PaintShading(String),
    BeginMarkedContent(String),
    BeginMarkedContentProps(String, String),
    EndMarkedContent,

    // Passthrough for custom/unrecognized operators
    Raw(String),
}

impl PdfOp {
    /// Returns `true` if this operator produces observable visual output, invokes an external
    /// object, or emits marked-content structure.
    pub fn has_visual_side_effect(&self) -> bool {
        matches!(
            self,
            Self::Stroke
                | Self::CloseAndStroke
                | Self::Fill
                | Self::FillEvenOdd
                | Self::FillAndStroke
                | Self::FillEvenOddAndStroke
                | Self::CloseFillAndStroke
                | Self::CloseFillEvenOddAndStroke
                | Self::ShowText(_)
                | Self::ShowTextArray(_)
                | Self::ShowTextNextLine(_)
                | Self::DrawXObject(_)
                | Self::PaintShading(_)
                | Self::BeginMarkedContent(_)
                | Self::BeginMarkedContentProps(_, _)
                | Self::EndMarkedContent
                | Self::Raw(_)
        )
    }

    /// Returns `true` if this operator mutates path or clipping state.
    pub fn is_path_or_clip_op(&self) -> bool {
        matches!(
            self,
            Self::MoveTo(_, _)
                | Self::LineTo(_, _)
                | Self::CurveTo(_, _, _, _, _, _)
                | Self::CurveToV(_, _, _, _)
                | Self::CurveToY(_, _, _, _)
                | Self::ClosePath
                | Self::Rect(_, _, _, _)
                | Self::EndPath
                | Self::Clip
                | Self::ClipEvenOdd
        )
    }

    /// Returns `true` if this operator modifies text state that persists outside `BT..ET`.
    pub fn is_persistent_text_state_op(&self) -> bool {
        matches!(
            self,
            Self::SetCharSpacing(_)
                | Self::SetWordSpacing(_)
                | Self::SetHorizScale(_)
                | Self::SetTextLeading(_)
                | Self::SetFont(_, _)
                | Self::SetTextRenderMode(_)
                | Self::SetTextRise(_)
        )
    }

    /// Serialize this operator using the precision settings in `opts`.
    pub fn write_pdf(&self, out: &mut String, opts: &StreamOptOptions) {
        let cp = opts.coord_precision;
        let col = opts.color_precision;
        let mp = opts.matrix_precision;
        match self {
            Self::SaveState => out.push('q'),
            Self::RestoreState => out.push('Q'),
            Self::ConcatMatrix(m) => {
                write_num_slice(out, m, mp);
                out.push_str(" cm");
            }
            Self::SetLineWidth(w) => {
                write_pdf_num(out, *w, cp);
                out.push_str(" w");
            }
            Self::SetLineCap(cap) => {
                let _ = write!(out, "{} J", cap.as_u8());
            }
            Self::SetLineJoin(join) => {
                let _ = write!(out, "{} j", join.as_u8());
            }
            Self::SetMiterLimit(lim) => {
                write_pdf_num(out, *lim, cp);
                out.push_str(" M");
            }
            Self::SetDash(arr, phase) => {
                out.push('[');
                for (idx, &v) in arr.iter().enumerate() {
                    if idx > 0 {
                        out.push(' ');
                    }
                    write_pdf_num(out, v, cp);
                }
                out.push_str("] ");
                write_pdf_num(out, *phase, cp);
                out.push_str(" d");
            }
            Self::SetFlatness(f) => {
                write_pdf_num(out, *f, cp);
                out.push_str(" i");
            }
            Self::SetExtGState(name) => {
                out.push('/');
                out.push_str(&pdf_escape_name(name));
                out.push_str(" gs");
            }
            Self::SetFillGray(g) => {
                write_pdf_num(out, *g, col);
                out.push_str(" g");
            }
            Self::SetStrokeGray(g) => {
                write_pdf_num(out, *g, col);
                out.push_str(" G");
            }
            Self::SetFillRgb(r, g, b) => {
                write_num_slice(out, &[*r, *g, *b], col);
                out.push_str(" rg");
            }
            Self::SetStrokeRgb(r, g, b) => {
                write_num_slice(out, &[*r, *g, *b], col);
                out.push_str(" RG");
            }
            Self::SetFillCmyk(c, m, y, k) => {
                write_num_slice(out, &[*c, *m, *y, *k], col);
                out.push_str(" k");
            }
            Self::SetStrokeCmyk(c, m, y, k) => {
                write_num_slice(out, &[*c, *m, *y, *k], col);
                out.push_str(" K");
            }
            Self::SetFillColorSpace(cs) => {
                out.push('/');
                out.push_str(&pdf_escape_name(cs));
                out.push_str(" cs");
            }
            Self::SetStrokeColorSpace(cs) => {
                out.push('/');
                out.push_str(&pdf_escape_name(cs));
                out.push_str(" CS");
            }
            Self::SetFillColorN(vals, pat) => {
                if !vals.is_empty() {
                    write_num_slice(out, vals, col);
                    out.push(' ');
                }
                if let Some(p) = pat {
                    out.push('/');
                    out.push_str(&pdf_escape_name(p));
                    out.push(' ');
                }
                out.push_str("scn");
            }
            Self::SetStrokeColorN(vals, pat) => {
                if !vals.is_empty() {
                    write_num_slice(out, vals, col);
                    out.push(' ');
                }
                if let Some(p) = pat {
                    out.push('/');
                    out.push_str(&pdf_escape_name(p));
                    out.push(' ');
                }
                out.push_str("SCN");
            }
            Self::MoveTo(x, y) => {
                write_num_slice(out, &[*x, *y], cp);
                out.push_str(" m");
            }
            Self::LineTo(x, y) => {
                write_num_slice(out, &[*x, *y], cp);
                out.push_str(" l");
            }
            Self::CurveTo(x1, y1, x2, y2, x3, y3) => {
                write_num_slice(out, &[*x1, *y1, *x2, *y2, *x3, *y3], cp);
                out.push_str(" c");
            }
            Self::CurveToV(x2, y2, x3, y3) => {
                write_num_slice(out, &[*x2, *y2, *x3, *y3], cp);
                out.push_str(" v");
            }
            Self::CurveToY(x1, y1, x3, y3) => {
                write_num_slice(out, &[*x1, *y1, *x3, *y3], cp);
                out.push_str(" y");
            }
            Self::ClosePath => out.push('h'),
            Self::Rect(x, y, w, h) => {
                write_num_slice(out, &[*x, *y, *w, *h], cp);
                out.push_str(" re");
            }
            Self::Stroke => out.push('S'),
            Self::CloseAndStroke => out.push('s'),
            Self::Fill => out.push('f'),
            Self::FillEvenOdd => out.push_str("f*"),
            Self::FillAndStroke => out.push('B'),
            Self::FillEvenOddAndStroke => out.push_str("B*"),
            Self::CloseFillAndStroke => out.push('b'),
            Self::CloseFillEvenOddAndStroke => out.push_str("b*"),
            Self::EndPath => out.push('n'),
            Self::Clip => out.push('W'),
            Self::ClipEvenOdd => out.push_str("W*"),
            Self::BeginText => out.push_str("BT"),
            Self::EndText => out.push_str("ET"),
            Self::SetCharSpacing(v) => {
                write_pdf_num(out, *v, cp);
                out.push_str(" Tc");
            }
            Self::SetWordSpacing(v) => {
                write_pdf_num(out, *v, cp);
                out.push_str(" Tw");
            }
            Self::SetHorizScale(v) => {
                write_pdf_num(out, *v, cp);
                out.push_str(" Tz");
            }
            Self::SetTextLeading(v) => {
                write_pdf_num(out, *v, cp);
                out.push_str(" TL");
            }
            Self::SetFont(name, size) => {
                out.push('/');
                out.push_str(&pdf_escape_name(name));
                out.push(' ');
                write_pdf_num(out, *size, cp);
                out.push_str(" Tf");
            }
            Self::SetTextRenderMode(mode) => {
                let _ = write!(out, "{mode} Tr");
            }
            Self::SetTextRise(v) => {
                write_pdf_num(out, *v, cp);
                out.push_str(" Ts");
            }
            Self::MoveText(tx, ty) => {
                write_num_slice(out, &[*tx, *ty], cp);
                out.push_str(" Td");
            }
            Self::MoveTextSetLeading(tx, ty) => {
                write_num_slice(out, &[*tx, *ty], cp);
                out.push_str(" TD");
            }
            Self::SetTextMatrix(m) => {
                write_num_slice(out, m, mp);
                out.push_str(" Tm");
            }
            Self::NextLine => out.push_str("T*"),
            Self::ShowText(s) => {
                s.write_pdf(out);
                out.push_str(" Tj");
            }
            Self::ShowTextArray(elems) => {
                out.push('[');
                let mut prev_was_num = false;
                for elem in elems {
                    match elem {
                        TjElement::Text(s) => {
                            s.write_pdf(out);
                            prev_was_num = false;
                        }
                        TjElement::Kern(k) => {
                            if prev_was_num {
                                out.push(' ');
                            }
                            write_pdf_num(out, *k, opts.kern_precision);
                            prev_was_num = true;
                        }
                    }
                }
                out.push_str("] TJ");
            }
            Self::ShowTextNextLine(s) => {
                s.write_pdf(out);
                out.push_str(" '");
            }
            Self::DrawXObject(name) => {
                out.push('/');
                out.push_str(&pdf_escape_name(name));
                out.push_str(" Do");
            }
            Self::PaintShading(name) => {
                out.push('/');
                out.push_str(&pdf_escape_name(name));
                out.push_str(" sh");
            }
            Self::BeginMarkedContent(tag) => {
                out.push('/');
                out.push_str(&pdf_escape_name(tag));
                out.push_str(" BMC");
            }
            Self::BeginMarkedContentProps(tag, props) => {
                out.push('/');
                out.push_str(&pdf_escape_name(tag));
                out.push(' ');
                out.push_str(props);
                out.push_str(" BDC");
            }
            Self::EndMarkedContent => out.push_str("EMC"),
            Self::Raw(raw) => out.push_str(raw.trim()),
        }
    }
}

fn write_num_slice(out: &mut String, vals: &[f64], decimals: u8) {
    for (idx, &v) in vals.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        write_pdf_num(out, v, decimals);
    }
}

/// Per-font advance width metrics (in 1/1000 em PDF glyph-space units) used to accurately
/// convert consecutive `Td` + `Tj` runs into compact `TJ` kerning arrays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontAdvanceMetrics {
    /// Default glyph advance width in 1000-unit glyph space (e.g. `600.0` for monospace, `1000.0` for CJK).
    pub default_width_1000: f64,
    /// Explicit per-character-code advance widths in 1000-unit glyph space.
    pub widths: BTreeMap<u16, f64>,
    /// True if font encoding uses 2-byte big-endian character codes (e.g. `Identity-H`).
    pub two_byte_codes: bool,
}

impl Default for FontAdvanceMetrics {
    fn default() -> Self {
        Self::monospace(600.0, false)
    }
}

impl FontAdvanceMetrics {
    pub fn monospace(width_1000: f64, two_byte_codes: bool) -> Self {
        Self {
            default_width_1000: width_1000,
            widths: BTreeMap::new(),
            two_byte_codes,
        }
    }

    /// Standard-14 Helvetica approximate ASCII advance widths (1000-unit glyph space).
    pub fn helvetica_standard() -> Self {
        let mut widths = BTreeMap::new();
        let pairs: &[(u8, f64)] = &[
            (b' ', 278.0),
            (b'!', 278.0),
            (b'"', 355.0),
            (b'#', 556.0),
            (b'$', 556.0),
            (b'%', 889.0),
            (b'&', 667.0),
            (b'\'', 191.0),
            (b'(', 333.0),
            (b')', 333.0),
            (b'*', 389.0),
            (b'+', 584.0),
            (b',', 278.0),
            (b'-', 333.0),
            (b'.', 278.0),
            (b'/', 278.0),
            (b'0', 556.0),
            (b'1', 556.0),
            (b'2', 556.0),
            (b'3', 556.0),
            (b'4', 556.0),
            (b'5', 556.0),
            (b'6', 556.0),
            (b'7', 556.0),
            (b'8', 556.0),
            (b'9', 556.0),
            (b':', 278.0),
            (b';', 278.0),
            (b'A', 667.0),
            (b'B', 667.0),
            (b'C', 722.0),
            (b'D', 722.0),
            (b'E', 667.0),
            (b'F', 611.0),
            (b'G', 778.0),
            (b'H', 722.0),
            (b'I', 278.0),
            (b'J', 500.0),
            (b'K', 667.0),
            (b'L', 556.0),
            (b'M', 833.0),
            (b'N', 722.0),
            (b'O', 778.0),
            (b'P', 667.0),
            (b'Q', 778.0),
            (b'R', 722.0),
            (b'S', 667.0),
            (b'T', 611.0),
            (b'U', 722.0),
            (b'V', 667.0),
            (b'W', 944.0),
            (b'X', 667.0),
            (b'Y', 667.0),
            (b'Z', 611.0),
            (b'a', 556.0),
            (b'b', 556.0),
            (b'c', 500.0),
            (b'd', 556.0),
            (b'e', 556.0),
            (b'f', 278.0),
            (b'g', 556.0),
            (b'h', 556.0),
            (b'i', 222.0),
            (b'j', 222.0),
            (b'k', 500.0),
            (b'l', 222.0),
            (b'm', 833.0),
            (b'n', 556.0),
            (b'o', 556.0),
            (b'p', 556.0),
            (b'q', 556.0),
            (b'r', 333.0),
            (b's', 500.0),
            (b't', 278.0),
            (b'u', 556.0),
            (b'v', 500.0),
            (b'w', 722.0),
            (b'x', 500.0),
            (b'y', 500.0),
            (b'z', 500.0),
        ];
        for &(ch, w) in pairs {
            widths.insert(u16::from(ch), w);
        }
        Self {
            default_width_1000: 556.0,
            widths,
            two_byte_codes: false,
        }
    }

    /// Compute total advance width in unscaled text-space units (points at `font_size`, with
    /// `char_spacing`, `word_spacing`, and `horiz_scale`).
    pub fn measure_text_string(&self, text: &PdfTextString, state: &PdfTextState) -> f64 {
        let bytes = text.as_bytes();
        let h_scale = state.horiz_scale / 100.0;
        let mut total = 0.0;
        if self.two_byte_codes {
            for pair in bytes.as_chunks::<2>().0 {
                let code = u16::from_be_bytes(*pair);
                let w = self
                    .widths
                    .get(&code)
                    .copied()
                    .unwrap_or(self.default_width_1000);
                total += ((w / 1000.0) * state.font_size + state.char_spacing) * h_scale;
            }
        } else {
            for &b in bytes {
                let code = u16::from(b);
                let w = self
                    .widths
                    .get(&code)
                    .copied()
                    .unwrap_or(self.default_width_1000);
                let ws = if b == b' ' { state.word_spacing } else { 0.0 };
                total += ((w / 1000.0) * state.font_size + state.char_spacing + ws) * h_scale;
            }
        }
        total
    }

    /// Compute total horizontal advance of a `TJ` array in text-space units.
    pub fn measure_tj_array(&self, elems: &[TjElement], state: &PdfTextState) -> f64 {
        let h_scale = state.horiz_scale / 1000.0 / 100.0; // scale factor per kern unit * font_size
        let mut total = 0.0;
        for elem in elems {
            match elem {
                TjElement::Text(s) => total += self.measure_text_string(s, state),
                TjElement::Kern(k) => {
                    total -= k * state.font_size * h_scale;
                }
            }
        }
        total
    }
}

/// Registry of font advance metrics keyed by PDF font resource name (without leading `/`, e.g. `"F1"`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FontMetricsTable {
    pub fonts: BTreeMap<String, FontAdvanceMetrics>,
}

impl FontMetricsTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, font_name: impl Into<String>, metrics: FontAdvanceMetrics) {
        self.fonts.insert(font_name.into(), metrics);
    }

    pub fn get(&self, font_name: &str) -> Option<&FontAdvanceMetrics> {
        self.fonts.get(font_name)
    }
}

/// Configuration for the PDF content-stream optimizer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamOptOptions {
    /// Decimal places for coordinates and stroke widths (default `3`).
    pub coord_precision: u8,
    /// Decimal places for color components `0..=1` (default `4`).
    pub color_precision: u8,
    /// Decimal places for affine matrix entries `cm`/`Tm` (default `5`).
    pub matrix_precision: u8,
    /// Decimal places for `TJ` kerning adjustments in 1/1000 em (default `1`).
    pub kern_precision: u8,
    /// Floating-point equality tolerance for redundant state elision (default `1e-5`).
    pub epsilon: f64,
    /// Elide redundant graphics-state operators (`rg`, `RG`, `w`, `J`, `j`, `M`, `d`, `gs`, `Tf`, ...).
    pub elide_redundant_state: bool,
    /// Eliminate dead state stores overwritten before any visual/path/XObject op.
    pub elide_dead_state: bool,
    /// Eliminate empty `q Q` pairs and state-only `q ... Q` wrappers.
    pub elide_empty_q_pairs: bool,
    /// Elide identity `cm` and compose consecutive `cm` transforms.
    pub optimize_transforms: bool,
    /// Compact consecutive `Td(dx, 0)` + `Tj` runs into `TJ` kerning arrays.
    pub merge_td_tj_to_tj: bool,
    /// Threshold (in thousandths of em) below which a `TJ` kern value is treated as zero and omitted.
    pub kern_zero_threshold: f64,
    /// Optional per-font advance width metrics for exact `Td`/`Tj` → `TJ` kerning calculation.
    pub font_metrics: FontMetricsTable,
    /// Separator between serialized operators (`"\n"` for readable/diffable, `" "` for ultra-compact).
    pub compact_whitespace: bool,
}

impl Default for StreamOptOptions {
    fn default() -> Self {
        Self {
            coord_precision: 3,
            color_precision: 4,
            matrix_precision: 5,
            kern_precision: 1,
            epsilon: DEFAULT_STATE_EPSILON,
            elide_redundant_state: true,
            elide_dead_state: true,
            elide_empty_q_pairs: true,
            optimize_transforms: true,
            merge_td_tj_to_tj: true,
            kern_zero_threshold: 0.05,
            font_metrics: FontMetricsTable::new(),
            compact_whitespace: false,
        }
    }
}

/// Quantitative optimization metrics produced by [`optimize_content_stream`] and [`PdfStreamCompiler`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamOptStats {
    pub raw_bytes: usize,
    pub optimized_bytes: usize,
    pub raw_ops: usize,
    pub optimized_ops: usize,
    pub elided_state_ops: usize,
    pub elided_dead_state_ops: usize,
    pub elided_empty_q_pairs: usize,
    pub elided_empty_bt_et: usize,
    pub elided_identity_cm: usize,
    pub merged_cm_ops: usize,
    pub merged_tj_runs: usize,
}

impl StreamOptStats {
    pub fn bytes_saved(&self) -> usize {
        self.raw_bytes.saturating_sub(self.optimized_bytes)
    }

    pub fn savings_percent(&self) -> f64 {
        if self.raw_bytes == 0 {
            0.0
        } else {
            (self.bytes_saved() as f64 / self.raw_bytes as f64) * 100.0
        }
    }

    pub fn accumulate(&mut self, other: &Self) {
        self.raw_bytes += other.raw_bytes;
        self.optimized_bytes += other.optimized_bytes;
        self.raw_ops += other.raw_ops;
        self.optimized_ops += other.optimized_ops;
        self.elided_state_ops += other.elided_state_ops;
        self.elided_dead_state_ops += other.elided_dead_state_ops;
        self.elided_empty_q_pairs += other.elided_empty_q_pairs;
        self.elided_empty_bt_et += other.elided_empty_bt_et;
        self.elided_identity_cm += other.elided_identity_cm;
        self.merged_cm_ops += other.merged_cm_ops;
        self.merged_tj_runs += other.merged_tj_runs;
    }
}

/// Output of content-stream compilation/optimization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizedStream {
    pub bytes: Vec<u8>,
    pub ops: Vec<PdfOp>,
    pub stats: StreamOptStats,
}

/// Parse a raw PDF content stream and run all enabled optimization passes.
pub fn optimize_content_stream(raw: &[u8], opts: &StreamOptOptions) -> OptimizedStream {
    let parsed = parse_content_stream(raw);
    optimize_ops(&parsed, Some(raw.len()), opts)
}

/// Optimize a sequence of structured [`PdfOp`]s and serialize into canonical minimal PDF syntax.
pub fn optimize_ops(
    ops: &[PdfOp],
    raw_byte_len: Option<usize>,
    opts: &StreamOptOptions,
) -> OptimizedStream {
    let mut stats = StreamOptStats {
        raw_bytes: raw_byte_len.unwrap_or_else(|| serialize_ops(ops, opts).len()),
        raw_ops: ops.len(),
        ..StreamOptStats::default()
    };

    let mut current: Vec<PdfOp> = ops.to_vec();

    // Pass 1: Identity `cm` elision and consecutive `cm` merging
    if opts.optimize_transforms {
        current = pass_optimize_transforms(&current, opts.epsilon, &mut stats);
    }

    // Pass 2: Graphics-state tracking & redundant state-setting elision
    if opts.elide_redundant_state {
        current = pass_elide_redundant_state(&current, opts.epsilon, &mut stats);
    }

    // Pass 3: Straight-line dead-store elimination for overwritten state ops
    if opts.elide_dead_state {
        current = pass_elide_dead_state(&current, &mut stats);
    }

    // Pass 4: Merge consecutive Td/Tj into compact TJ kerning arrays & normalize TJ
    if opts.merge_td_tj_to_tj {
        current = pass_compact_text_runs(&current, opts, &mut stats);
    }

    // Pass 5: Fixed-point elimination of empty/state-only `q ... Q` and empty `BT ... ET`
    if opts.elide_empty_q_pairs {
        current = pass_elide_empty_wrappers(current, &mut stats);
    }

    // Pass 6: Final redundant-state sweep (empty wrapper removal may expose newly adjacent duplicates)
    if opts.elide_redundant_state {
        current = pass_elide_redundant_state(&current, opts.epsilon, &mut stats);
    }

    let bytes = serialize_ops(&current, opts);
    stats.optimized_ops = current.len();
    stats.optimized_bytes = bytes.len();

    OptimizedStream {
        bytes,
        ops: current,
        stats,
    }
}

/// Serialize structured [`PdfOp`]s into canonical PDF content-stream bytes.
pub fn serialize_ops(ops: &[PdfOp], opts: &StreamOptOptions) -> Vec<u8> {
    let mut out = String::with_capacity(ops.len() * 16);
    let sep = if opts.compact_whitespace { ' ' } else { '\n' };
    for (idx, op) in ops.iter().enumerate() {
        if idx > 0 {
            out.push(sep);
        }
        op.write_pdf(&mut out, opts);
    }
    if !out.is_empty() && !opts.compact_whitespace {
        out.push('\n');
    }
    out.into_bytes()
}

fn is_identity_matrix(m: &[f64; 6], eps: f64) -> bool {
    (m[0] - 1.0).abs() <= eps
        && m[1].abs() <= eps
        && m[2].abs() <= eps
        && (m[3] - 1.0).abs() <= eps
        && m[4].abs() <= eps
        && m[5].abs() <= eps
}

fn compose_pdf_matrix(a: &[f64; 6], b: &[f64; 6]) -> [f64; 6] {
    // In PDF, applying `a cm` then `b cm` sets CTM' = b * (a * CTM) = (b * a) * CTM
    // Wait: PDF spec ISO 32000-1 §8.3.3: `CTM_new = M * CTM_old` (row-vector convention: [x' y' 1] = [x y 1] * M).
    // Applying `M1 cm` then `M2 cm` gives p_dev = p * M2 * M1, so combined matrix is `M2 * M1`.
    // In row-vector multiplication:
    // [a2 b2 0]   [a1 b1 0]   [a2*a1 + b2*c1,  a2*b1 + b2*d1, 0]
    // [c2 d2 0] * [c1 d1 0] = [c2*a1 + d2*c1,  c2*b1 + d2*d1, 0]
    // [e2 f2 1]   [e1 f1 1]   [e2*a1 + f2*c1 + e1, e2*b1 + f2*d1 + f1, 1]
    [
        b[0] * a[0] + b[1] * a[2],
        b[0] * a[1] + b[1] * a[3],
        b[2] * a[0] + b[3] * a[2],
        b[2] * a[1] + b[3] * a[3],
        b[4] * a[0] + b[5] * a[2] + a[4],
        b[4] * a[1] + b[5] * a[3] + a[5],
    ]
}

fn pass_optimize_transforms(ops: &[PdfOp], eps: f64, stats: &mut StreamOptStats) -> Vec<PdfOp> {
    let mut out: Vec<PdfOp> = Vec::with_capacity(ops.len());
    for op in ops {
        if let PdfOp::ConcatMatrix(m) = op {
            if is_identity_matrix(m, eps) {
                stats.elided_identity_cm += 1;
                continue;
            }
            if let Some(PdfOp::ConcatMatrix(prev)) = out.last_mut() {
                let merged = compose_pdf_matrix(prev, m);
                stats.merged_cm_ops += 1;
                if is_identity_matrix(&merged, eps) {
                    out.pop();
                    stats.elided_identity_cm += 1;
                } else {
                    *prev = merged;
                }
                continue;
            }
        }
        out.push(op.clone());
    }
    out
}

fn pass_elide_redundant_state(ops: &[PdfOp], eps: f64, stats: &mut StreamOptStats) -> Vec<PdfOp> {
    let mut out = Vec::with_capacity(ops.len());
    let mut stack: Vec<PdfGraphicsState> = Vec::with_capacity(16);
    let mut state = PdfGraphicsState::default();

    for op in ops {
        match op {
            PdfOp::SaveState => {
                if stack.len() < MAX_GSTATE_STACK_DEPTH {
                    stack.push(state.clone());
                }
                out.push(op.clone());
            }
            PdfOp::RestoreState => {
                if let Some(prev) = stack.pop() {
                    state = prev;
                } else {
                    state = PdfGraphicsState::default();
                }
                out.push(op.clone());
            }
            PdfOp::ConcatMatrix(m) => {
                let cur_arr = state.ctm.as_array();
                let next = compose_pdf_matrix(&cur_arr, m);
                state.ctm = Transform2D::from_array(next);
                out.push(op.clone());
            }
            PdfOp::SetLineWidth(w) => {
                if (state.line_width - *w).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.line_width = *w;
                    out.push(op.clone());
                }
            }
            PdfOp::SetLineCap(cap) => {
                if state.line_cap == *cap {
                    stats.elided_state_ops += 1;
                } else {
                    state.line_cap = *cap;
                    out.push(op.clone());
                }
            }
            PdfOp::SetLineJoin(join) => {
                if state.line_join == *join {
                    stats.elided_state_ops += 1;
                } else {
                    state.line_join = *join;
                    out.push(op.clone());
                }
            }
            PdfOp::SetMiterLimit(lim) => {
                if (state.miter_limit - *lim).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.miter_limit = *lim;
                    out.push(op.clone());
                }
            }
            PdfOp::SetDash(arr, phase) => {
                let candidate = PdfDashPattern::new(arr.clone(), *phase);
                if state.dash.approx_eq(&candidate, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.dash = candidate;
                    out.push(op.clone());
                }
            }
            PdfOp::SetFlatness(f) => {
                if (state.flatness - *f).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.flatness = *f;
                    out.push(op.clone());
                }
            }
            PdfOp::SetExtGState(name) => {
                if state.ext_gstate.as_deref() == Some(name.as_str()) {
                    stats.elided_state_ops += 1;
                } else {
                    state.ext_gstate = Some(name.clone());
                    out.push(op.clone());
                }
            }
            PdfOp::SetFillGray(g) => {
                let cand = PdfColorState::Gray(*g);
                if state.fill_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.fill_color = cand;
                    state.fill_color_space = Some("DeviceGray".to_string());
                    out.push(op.clone());
                }
            }
            PdfOp::SetStrokeGray(g) => {
                let cand = PdfColorState::Gray(*g);
                if state.stroke_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.stroke_color = cand;
                    state.stroke_color_space = Some("DeviceGray".to_string());
                    out.push(op.clone());
                }
            }
            PdfOp::SetFillRgb(r, g, b) => {
                let cand = PdfColorState::Rgb(*r, *g, *b);
                if state.fill_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.fill_color = cand;
                    state.fill_color_space = Some("DeviceRGB".to_string());
                    out.push(op.clone());
                }
            }
            PdfOp::SetStrokeRgb(r, g, b) => {
                let cand = PdfColorState::Rgb(*r, *g, *b);
                if state.stroke_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.stroke_color = cand;
                    state.stroke_color_space = Some("DeviceRGB".to_string());
                    out.push(op.clone());
                }
            }
            PdfOp::SetFillCmyk(c, m, y, k) => {
                let cand = PdfColorState::Cmyk(*c, *m, *y, *k);
                if state.fill_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.fill_color = cand;
                    state.fill_color_space = Some("DeviceCMYK".to_string());
                    out.push(op.clone());
                }
            }
            PdfOp::SetStrokeCmyk(c, m, y, k) => {
                let cand = PdfColorState::Cmyk(*c, *m, *y, *k);
                if state.stroke_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.stroke_color = cand;
                    state.stroke_color_space = Some("DeviceCMYK".to_string());
                    out.push(op.clone());
                }
            }
            PdfOp::SetFillColorSpace(cs) => {
                if state.fill_color_space.as_deref() == Some(cs.as_str()) {
                    stats.elided_state_ops += 1;
                } else {
                    state.fill_color_space = Some(cs.clone());
                    // Setting a color space resets the active color in that space per PDF spec.
                    state.fill_color = PdfColorState::Named {
                        space: cs.clone(),
                        components: Vec::new(),
                        pattern: None,
                    };
                    out.push(op.clone());
                }
            }
            PdfOp::SetStrokeColorSpace(cs) => {
                if state.stroke_color_space.as_deref() == Some(cs.as_str()) {
                    stats.elided_state_ops += 1;
                } else {
                    state.stroke_color_space = Some(cs.clone());
                    state.stroke_color = PdfColorState::Named {
                        space: cs.clone(),
                        components: Vec::new(),
                        pattern: None,
                    };
                    out.push(op.clone());
                }
            }
            PdfOp::SetFillColorN(vals, pat) => {
                let space = state
                    .fill_color_space
                    .clone()
                    .unwrap_or_else(|| "DeviceRGB".to_string());
                let cand = PdfColorState::Named {
                    space,
                    components: vals.clone(),
                    pattern: pat.clone(),
                };
                if state.fill_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.fill_color = cand;
                    out.push(op.clone());
                }
            }
            PdfOp::SetStrokeColorN(vals, pat) => {
                let space = state
                    .stroke_color_space
                    .clone()
                    .unwrap_or_else(|| "DeviceRGB".to_string());
                let cand = PdfColorState::Named {
                    space,
                    components: vals.clone(),
                    pattern: pat.clone(),
                };
                if state.stroke_color.approx_eq(&cand, eps) {
                    stats.elided_state_ops += 1;
                } else {
                    state.stroke_color = cand;
                    out.push(op.clone());
                }
            }
            PdfOp::SetCharSpacing(v) => {
                if (state.text.char_spacing - *v).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.char_spacing = *v;
                    out.push(op.clone());
                }
            }
            PdfOp::SetWordSpacing(v) => {
                if (state.text.word_spacing - *v).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.word_spacing = *v;
                    out.push(op.clone());
                }
            }
            PdfOp::SetHorizScale(v) => {
                if (state.text.horiz_scale - *v).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.horiz_scale = *v;
                    out.push(op.clone());
                }
            }
            PdfOp::SetTextLeading(v) => {
                if (state.text.leading - *v).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.leading = *v;
                    out.push(op.clone());
                }
            }
            PdfOp::SetFont(name, size) => {
                if state.text.font_name.as_deref() == Some(name.as_str())
                    && (state.text.font_size - *size).abs() <= eps
                {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.font_name = Some(name.clone());
                    state.text.font_size = *size;
                    out.push(op.clone());
                }
            }
            PdfOp::SetTextRenderMode(mode) => {
                if state.text.render_mode == *mode {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.render_mode = *mode;
                    out.push(op.clone());
                }
            }
            PdfOp::SetTextRise(v) => {
                if (state.text.rise - *v).abs() <= eps {
                    stats.elided_state_ops += 1;
                } else {
                    state.text.rise = *v;
                    out.push(op.clone());
                }
            }
            PdfOp::BeginText => {
                state.text.in_text_object = true;
                state.text.text_matrix = Transform2D::identity();
                state.text.line_matrix = Transform2D::identity();
                out.push(op.clone());
            }
            PdfOp::EndText => {
                state.text.in_text_object = false;
                out.push(op.clone());
            }
            PdfOp::MoveTextSetLeading(tx, ty) => {
                state.text.leading = -*ty;
                let shift = Transform2D::translate(*tx, *ty);
                state.text.line_matrix = state.text.line_matrix.compose(&shift);
                state.text.text_matrix = state.text.line_matrix;
                out.push(op.clone());
            }
            PdfOp::MoveText(tx, ty) => {
                let shift = Transform2D::translate(*tx, *ty);
                state.text.line_matrix = state.text.line_matrix.compose(&shift);
                state.text.text_matrix = state.text.line_matrix;
                out.push(op.clone());
            }
            PdfOp::SetTextMatrix(m) => {
                let tm = Transform2D::from_array(*m);
                state.text.text_matrix = tm;
                state.text.line_matrix = tm;
                out.push(op.clone());
            }
            _ => {
                out.push(op.clone());
            }
        }
    }

    out
}

/// Graphics-state slot classification for straight-line dead-store elimination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum StateSlot {
    FillColor,
    StrokeColor,
    LineWidth,
    LineCap,
    LineJoin,
    MiterLimit,
    Dash,
    Flatness,
    Font,
    CharSpacing,
    WordSpacing,
    HorizScale,
    TextLeading,
    TextRenderMode,
    TextRise,
}

fn state_slot_of(op: &PdfOp) -> Option<StateSlot> {
    match op {
        PdfOp::SetFillGray(_) | PdfOp::SetFillRgb(_, _, _) | PdfOp::SetFillCmyk(_, _, _, _) => {
            Some(StateSlot::FillColor)
        }
        PdfOp::SetStrokeGray(_)
        | PdfOp::SetStrokeRgb(_, _, _)
        | PdfOp::SetStrokeCmyk(_, _, _, _) => Some(StateSlot::StrokeColor),
        PdfOp::SetLineWidth(_) => Some(StateSlot::LineWidth),
        PdfOp::SetLineCap(_) => Some(StateSlot::LineCap),
        PdfOp::SetLineJoin(_) => Some(StateSlot::LineJoin),
        PdfOp::SetMiterLimit(_) => Some(StateSlot::MiterLimit),
        PdfOp::SetDash(_, _) => Some(StateSlot::Dash),
        PdfOp::SetFlatness(_) => Some(StateSlot::Flatness),
        PdfOp::SetFont(_, _) => Some(StateSlot::Font),
        PdfOp::SetCharSpacing(_) => Some(StateSlot::CharSpacing),
        PdfOp::SetWordSpacing(_) => Some(StateSlot::WordSpacing),
        PdfOp::SetHorizScale(_) => Some(StateSlot::HorizScale),
        PdfOp::SetTextLeading(_) => Some(StateSlot::TextLeading),
        PdfOp::SetTextRenderMode(_) => Some(StateSlot::TextRenderMode),
        PdfOp::SetTextRise(_) => Some(StateSlot::TextRise),
        _ => None,
    }
}

fn is_dead_store_barrier(op: &PdfOp) -> bool {
    op.has_visual_side_effect()
        || matches!(
            op,
            PdfOp::SaveState
                | PdfOp::RestoreState
                | PdfOp::SetExtGState(_)
                | PdfOp::SetFillColorSpace(_)
                | PdfOp::SetStrokeColorSpace(_)
                | PdfOp::SetFillColorN(_, _)
                | PdfOp::SetStrokeColorN(_, _)
                | PdfOp::MoveTextSetLeading(_, _)
                | PdfOp::NextLine
        )
}

/// Backward liveness sweep within straight-line segments (between visual/state barriers) to
/// eliminate immediately overwritten state mutations (e.g. `1 0 0 rg` followed by `0 0 1 rg`
/// with no intervening paint or `q`/`Q`).
fn pass_elide_dead_state(ops: &[PdfOp], stats: &mut StreamOptStats) -> Vec<PdfOp> {
    let mut keep = vec![true; ops.len()];
    let mut overwritten: Vec<StateSlot> = Vec::with_capacity(16);

    for idx in (0..ops.len()).rev() {
        let op = &ops[idx];
        if is_dead_store_barrier(op) {
            overwritten.clear();
            continue;
        }
        if let Some(slot) = state_slot_of(op) {
            if overwritten.contains(&slot) {
                keep[idx] = false;
                stats.elided_dead_state_ops += 1;
            } else {
                overwritten.push(slot);
            }
        }
    }

    ops.iter()
        .zip(keep.iter())
        .filter(|&(_, &k)| k)
        .map(|(op, _)| op.clone())
        .collect()
}

/// Normalize a `TJ` array: coalesce adjacent strings of identical encoding, coalesce adjacent
/// kerns, drop near-zero kerns, and simplify single-string `[(abc)] TJ` to `(abc) Tj`.
fn normalize_tj_elements(elems: Vec<TjElement>, opts: &StreamOptOptions) -> Option<PdfOp> {
    let mut out: Vec<TjElement> = Vec::with_capacity(elems.len());
    for elem in elems {
        match elem {
            TjElement::Kern(k) => {
                if !k.is_finite() || k.abs() < opts.kern_zero_threshold {
                    continue;
                }
                if let Some(TjElement::Kern(prev)) = out.last_mut() {
                    *prev += k;
                    if prev.abs() < opts.kern_zero_threshold {
                        out.pop();
                    }
                } else {
                    out.push(TjElement::Kern(k));
                }
            }
            TjElement::Text(s) => {
                if s.is_empty() {
                    continue;
                }
                if let Some(TjElement::Text(prev)) = out.last_mut()
                    && prev.same_encoding(&s)
                {
                    match (prev, s) {
                        (PdfTextString::Literal(a), PdfTextString::Literal(b))
                        | (PdfTextString::Hex(a), PdfTextString::Hex(b)) => a.extend_from_slice(&b),
                        _ => {}
                    }
                    continue;
                }
                out.push(TjElement::Text(s));
            }
        }
    }

    // Strip leading/trailing zero-effect? Keep leading kerns (they offset glyph placement),
    // strip trailing kerns only if nothing follows — actually inside a single TJ a trailing kern
    // affects subsequent TJ if any, so keep if non-zero, or drop if the array has ONLY kerns.
    if out.is_empty() {
        return None;
    }
    if out.len() == 1
        && matches!(out.first(), Some(TjElement::Text(_)))
        && let Some(TjElement::Text(s)) = out.pop()
    {
        return Some(PdfOp::ShowText(s));
    }
    Some(PdfOp::ShowTextArray(out))
}

/// Compact consecutive `Td(dx, 0)` + `Tj`/`TJ` runs inside `BT..ET` into single `TJ` kerning
/// arrays with exact `T_lm` compensation for subsequent `Td`/`TD`/`T*` operators.
fn pass_compact_text_runs(
    ops: &[PdfOp],
    opts: &StreamOptOptions,
    stats: &mut StreamOptStats,
) -> Vec<PdfOp> {
    let mut out: Vec<PdfOp> = Vec::with_capacity(ops.len());
    let mut stack: Vec<PdfTextState> = Vec::with_capacity(16);
    let mut text_state = PdfTextState::default();

    let mut i = 0usize;
    while i < ops.len() {
        // Track state outside BT..ET
        match &ops[i] {
            PdfOp::SaveState => {
                if stack.len() < MAX_GSTATE_STACK_DEPTH {
                    stack.push(text_state.clone());
                }
                out.push(ops[i].clone());
                i += 1;
                continue;
            }
            PdfOp::RestoreState => {
                text_state = stack.pop().unwrap_or_default();
                out.push(ops[i].clone());
                i += 1;
                continue;
            }
            PdfOp::BeginText => {
                text_state.in_text_object = true;
                text_state.text_matrix = Transform2D::identity();
                text_state.line_matrix = Transform2D::identity();
                out.push(PdfOp::BeginText);
                i += 1;

                // Accumulate horizontal displacement absorbed from merged `Td(dx, 0)` ops
                // so any subsequent `Td`/`TD` inside this `BT..ET` compensates `T_lm` accurately!
                let mut absorbed_tlm_dx = 0.0f64;

                while i < ops.len() {
                    if matches!(ops[i], PdfOp::EndText) {
                        text_state.in_text_object = false;
                        out.push(PdfOp::EndText);
                        i += 1;
                        break;
                    }

                    // Update persistent text state ops inside BT..ET
                    match &ops[i] {
                        PdfOp::SetFont(name, size) => {
                            text_state.font_name = Some(name.clone());
                            text_state.font_size = *size;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetCharSpacing(v) => {
                            text_state.char_spacing = *v;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetWordSpacing(v) => {
                            text_state.word_spacing = *v;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetHorizScale(v) => {
                            text_state.horiz_scale = *v;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetTextLeading(v) => {
                            text_state.leading = *v;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetTextRenderMode(m) => {
                            text_state.render_mode = *m;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetTextRise(v) => {
                            text_state.rise = *v;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::SetTextMatrix(m) => {
                            absorbed_tlm_dx = 0.0;
                            let tm = Transform2D::from_array(*m);
                            text_state.text_matrix = tm;
                            text_state.line_matrix = tm;
                            out.push(ops[i].clone());
                            i += 1;
                            continue;
                        }
                        PdfOp::MoveText(tx, ty) => {
                            let adj_tx = *tx + absorbed_tlm_dx;
                            absorbed_tlm_dx = 0.0;
                            out.push(PdfOp::MoveText(adj_tx, *ty));
                            i += 1;
                            continue;
                        }
                        PdfOp::MoveTextSetLeading(tx, ty) => {
                            let adj_tx = *tx + absorbed_tlm_dx;
                            absorbed_tlm_dx = 0.0;
                            text_state.leading = -*ty;
                            out.push(PdfOp::MoveTextSetLeading(adj_tx, *ty));
                            i += 1;
                            continue;
                        }
                        PdfOp::NextLine => {
                            if absorbed_tlm_dx.abs() > opts.epsilon {
                                let adj_tx = absorbed_tlm_dx;
                                absorbed_tlm_dx = 0.0;
                                out.push(PdfOp::MoveText(adj_tx, -text_state.leading));
                            } else {
                                out.push(PdfOp::NextLine);
                            }
                            i += 1;
                            continue;
                        }
                        PdfOp::ShowTextNextLine(s) => {
                            if absorbed_tlm_dx.abs() > opts.epsilon {
                                let adj_tx = absorbed_tlm_dx;
                                absorbed_tlm_dx = 0.0;
                                out.push(PdfOp::MoveText(adj_tx, -text_state.leading));
                                out.push(PdfOp::ShowText(s.clone()));
                            } else {
                                out.push(PdfOp::ShowTextNextLine(s.clone()));
                            }
                            i += 1;
                            continue;
                        }
                        PdfOp::ShowText(_) | PdfOp::ShowTextArray(_) => {
                            // Start a mergeable text run!
                            let mut combined: Vec<TjElement> = match &ops[i] {
                                PdfOp::ShowText(s) => vec![TjElement::Text(s.clone())],
                                PdfOp::ShowTextArray(a) => a.clone(),
                                _ => Vec::new(),
                            };

                            let metrics_opt = text_state
                                .font_name
                                .as_deref()
                                .and_then(|f| opts.font_metrics.get(f));
                            let denom = text_state.font_size * (text_state.horiz_scale / 100.0);
                            let mut merged_count = 0usize;

                            // Track horizontal pen position relative to the start of this merged run
                            // (which is anchored at the T_lm established before ops[i]).
                            let mut run_pen_x = metrics_opt
                                .map(|m| m.measure_tj_array(&combined, &text_state))
                                .unwrap_or(0.0);
                            let mut run_tlm_x = 0.0f64;

                            i += 1;
                            while i < ops.len() {
                                match &ops[i] {
                                    // Adjacent Tj / TJ directly without any Td in between
                                    PdfOp::ShowText(next_s) => {
                                        if let Some(m) = metrics_opt {
                                            run_pen_x += m.measure_text_string(next_s, &text_state);
                                        }
                                        combined.push(TjElement::Text(next_s.clone()));
                                        merged_count += 1;
                                        i += 1;
                                    }
                                    PdfOp::ShowTextArray(next_arr) => {
                                        if let Some(m) = metrics_opt {
                                            run_pen_x += m.measure_tj_array(next_arr, &text_state);
                                        }
                                        combined.extend(next_arr.iter().cloned());
                                        merged_count += 1;
                                        i += 1;
                                    }
                                    // Horizontal Td(dx, 0) immediately followed by Tj or TJ
                                    PdfOp::MoveText(dx, dy)
                                        if dy.abs() <= opts.epsilon
                                            && i + 1 < ops.len()
                                            && matches!(
                                                ops[i + 1],
                                                PdfOp::ShowText(_) | PdfOp::ShowTextArray(_)
                                            )
                                            && denom.abs() > 1e-6 =>
                                    {
                                        let Some(m) = metrics_opt else {
                                            break;
                                        };
                                        let target_x = run_tlm_x + *dx;
                                        let gap_pts = target_x - run_pen_x;
                                        let kern_units = -(gap_pts * 1000.0) / denom;
                                        if kern_units.is_finite() && kern_units.abs() < 1e7 {
                                            combined.push(TjElement::Kern(kern_units));
                                            match &ops[i + 1] {
                                                PdfOp::ShowText(next_s) => {
                                                    let adv =
                                                        m.measure_text_string(next_s, &text_state);
                                                    combined.push(TjElement::Text(next_s.clone()));
                                                    run_pen_x = target_x + adv;
                                                }
                                                PdfOp::ShowTextArray(next_arr) => {
                                                    let adv =
                                                        m.measure_tj_array(next_arr, &text_state);
                                                    combined.extend(next_arr.iter().cloned());
                                                    run_pen_x = target_x + adv;
                                                }
                                                _ => {}
                                            }
                                            run_tlm_x = target_x;
                                            absorbed_tlm_dx += *dx;
                                            merged_count += 1;
                                            i += 2;
                                        } else {
                                            break;
                                        }
                                    }
                                    _ => break,
                                }
                            }

                            if merged_count > 0 {
                                stats.merged_tj_runs += merged_count;
                            }
                            if let Some(normalized) = normalize_tj_elements(combined, opts) {
                                out.push(normalized);
                            }
                            continue;
                        }
                        _ => {
                            out.push(ops[i].clone());
                            i += 1;
                        }
                    }
                }
                continue;
            }
            PdfOp::SetFont(name, size) => {
                text_state.font_name = Some(name.clone());
                text_state.font_size = *size;
            }
            PdfOp::SetCharSpacing(v) => text_state.char_spacing = *v,
            PdfOp::SetWordSpacing(v) => text_state.word_spacing = *v,
            PdfOp::SetHorizScale(v) => text_state.horiz_scale = *v,
            PdfOp::SetTextLeading(v) => text_state.leading = *v,
            PdfOp::SetTextRenderMode(m) => text_state.render_mode = *m,
            PdfOp::SetTextRise(v) => text_state.rise = *v,
            _ => {}
        }
        out.push(ops[i].clone());
        i += 1;
    }

    out
}

/// Fixed-point elimination of empty `q Q` pairs, state-only `q ... Q` wrappers (containing no
/// visual ops and no nested `q`), and empty `BT ... ET` text objects containing no show ops
/// and no persistent text-state ops.
fn pass_elide_empty_wrappers(mut ops: Vec<PdfOp>, stats: &mut StreamOptStats) -> Vec<PdfOp> {
    loop {
        let mut changed = false;
        let mut next: Vec<PdfOp> = Vec::with_capacity(ops.len());
        let mut i = 0usize;

        while i < ops.len() {
            // Check for an innermost `q ... Q` with no visual side effects
            if matches!(ops[i], PdfOp::SaveState) {
                let mut j = i + 1;
                let mut can_elide = false;
                while j < ops.len() {
                    match &ops[j] {
                        PdfOp::RestoreState => {
                            can_elide = true;
                            break;
                        }
                        PdfOp::SaveState => {
                            // Not innermost; let inner pass collapse first
                            break;
                        }
                        other if other.has_visual_side_effect() => {
                            break;
                        }
                        _ => {
                            j += 1;
                        }
                    }
                }
                if can_elide {
                    stats.elided_empty_q_pairs += 1;
                    i = j + 1;
                    changed = true;
                    continue;
                }
            }

            // Check for an empty `BT ... ET` with no show ops and no persistent text-state ops
            if matches!(ops[i], PdfOp::BeginText) {
                let mut j = i + 1;
                let mut can_elide = false;
                while j < ops.len() {
                    match &ops[j] {
                        PdfOp::EndText => {
                            can_elide = true;
                            break;
                        }
                        PdfOp::BeginText => break,
                        other
                            if other.has_visual_side_effect()
                                || other.is_persistent_text_state_op()
                                || matches!(other, PdfOp::MoveTextSetLeading(_, _)) =>
                        {
                            break;
                        }
                        _ => {
                            j += 1;
                        }
                    }
                }
                if can_elide {
                    stats.elided_empty_bt_et += 1;
                    i = j + 1;
                    changed = true;
                    continue;
                }
            }

            next.push(ops[i].clone());
            i += 1;
        }

        ops = next;
        if !changed {
            break;
        }
    }
    ops
}

// ============================================================================
// Programmatic State-Tracking Content-Stream Compiler
// ============================================================================

/// Ergonomic state-tracking PDF content-stream builder.
///
/// Records operators into a structured [`PdfOp`] buffer and compiles them via [`optimize_ops`]
/// to produce minimal, deduplicated, canonical PDF content streams.
#[derive(Debug, Clone)]
pub struct PdfStreamCompiler {
    opts: StreamOptOptions,
    ops: Vec<PdfOp>,
}

impl Default for PdfStreamCompiler {
    fn default() -> Self {
        Self::new(StreamOptOptions::default())
    }
}

impl PdfStreamCompiler {
    pub fn new(opts: StreamOptOptions) -> Self {
        Self {
            opts,
            ops: Vec::with_capacity(64),
        }
    }

    pub fn ops(&self) -> &[PdfOp] {
        &self.ops
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn push_op(&mut self, op: PdfOp) {
        self.ops.push(op);
    }

    pub fn extend_ops(&mut self, ops: impl IntoIterator<Item = PdfOp>) {
        self.ops.extend(ops);
    }

    pub fn save(&mut self) -> &mut Self {
        self.ops.push(PdfOp::SaveState);
        self
    }

    pub fn restore(&mut self) -> &mut Self {
        self.ops.push(PdfOp::RestoreState);
        self
    }

    pub fn concat_matrix(&mut self, m: Transform2D) -> &mut Self {
        self.ops.push(PdfOp::ConcatMatrix(m.as_array()));
        self
    }

    pub fn set_ext_gstate(&mut self, name: impl Into<String>) -> &mut Self {
        self.ops.push(PdfOp::SetExtGState(name.into()));
        self
    }

    pub fn set_fill_rgb(&mut self, r: f64, g: f64, b: f64) -> &mut Self {
        self.ops.push(PdfOp::SetFillRgb(r, g, b));
        self
    }

    pub fn set_stroke_rgb(&mut self, r: f64, g: f64, b: f64) -> &mut Self {
        self.ops.push(PdfOp::SetStrokeRgb(r, g, b));
        self
    }

    pub fn set_fill_color(&mut self, c: PaintColor) -> &mut Self {
        self.set_fill_rgb(
            f64::from(c.r) / 255.0,
            f64::from(c.g) / 255.0,
            f64::from(c.b) / 255.0,
        )
    }

    pub fn set_stroke_color(&mut self, c: PaintColor) -> &mut Self {
        self.set_stroke_rgb(
            f64::from(c.r) / 255.0,
            f64::from(c.g) / 255.0,
            f64::from(c.b) / 255.0,
        )
    }

    pub fn set_fill_cmyk(&mut self, c: CmykColor) -> &mut Self {
        self.ops.push(PdfOp::SetFillCmyk(c.c, c.m, c.y, c.k));
        self
    }

    pub fn set_stroke_cmyk(&mut self, c: CmykColor) -> &mut Self {
        self.ops.push(PdfOp::SetStrokeCmyk(c.c, c.m, c.y, c.k));
        self
    }

    pub fn set_fill_gray(&mut self, g: f64) -> &mut Self {
        self.ops.push(PdfOp::SetFillGray(g));
        self
    }

    pub fn set_stroke_gray(&mut self, g: f64) -> &mut Self {
        self.ops.push(PdfOp::SetStrokeGray(g));
        self
    }

    pub fn set_line_width(&mut self, width: f64) -> &mut Self {
        self.ops.push(PdfOp::SetLineWidth(width));
        self
    }

    pub fn set_line_cap(&mut self, cap: PdfLineCap) -> &mut Self {
        self.ops.push(PdfOp::SetLineCap(cap));
        self
    }

    pub fn set_line_join(&mut self, join: PdfLineJoin) -> &mut Self {
        self.ops.push(PdfOp::SetLineJoin(join));
        self
    }

    pub fn set_miter_limit(&mut self, limit: f64) -> &mut Self {
        self.ops.push(PdfOp::SetMiterLimit(limit));
        self
    }

    pub fn set_dash(&mut self, array: Vec<f64>, phase: f64) -> &mut Self {
        self.ops.push(PdfOp::SetDash(array, phase));
        self
    }

    pub fn move_to(&mut self, x: f64, y: f64) -> &mut Self {
        self.ops.push(PdfOp::MoveTo(x, y));
        self
    }

    pub fn line_to(&mut self, x: f64, y: f64) -> &mut Self {
        self.ops.push(PdfOp::LineTo(x, y));
        self
    }

    pub fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x3: f64, y3: f64) -> &mut Self {
        self.ops.push(PdfOp::CurveTo(x1, y1, x2, y2, x3, y3));
        self
    }

    pub fn close_path(&mut self) -> &mut Self {
        self.ops.push(PdfOp::ClosePath);
        self
    }

    pub fn rect(&mut self, x: f64, y: f64, w: f64, h: f64) -> &mut Self {
        self.ops.push(PdfOp::Rect(x, y, w, h));
        self
    }

    pub fn fill(&mut self) -> &mut Self {
        self.ops.push(PdfOp::Fill);
        self
    }

    pub fn fill_even_odd(&mut self) -> &mut Self {
        self.ops.push(PdfOp::FillEvenOdd);
        self
    }

    pub fn stroke(&mut self) -> &mut Self {
        self.ops.push(PdfOp::Stroke);
        self
    }

    pub fn clip(&mut self) -> &mut Self {
        self.ops.push(PdfOp::Clip);
        self.ops.push(PdfOp::EndPath);
        self
    }

    pub fn clip_even_odd(&mut self) -> &mut Self {
        self.ops.push(PdfOp::ClipEvenOdd);
        self.ops.push(PdfOp::EndPath);
        self
    }

    pub fn paint_shading(&mut self, name: impl Into<String>) -> &mut Self {
        self.ops.push(PdfOp::PaintShading(name.into()));
        self
    }

    pub fn draw_xobject(&mut self, name: impl Into<String>) -> &mut Self {
        self.ops.push(PdfOp::DrawXObject(name.into()));
        self
    }

    pub fn begin_text(&mut self) -> &mut Self {
        self.ops.push(PdfOp::BeginText);
        self
    }

    pub fn end_text(&mut self) -> &mut Self {
        self.ops.push(PdfOp::EndText);
        self
    }

    pub fn set_font(&mut self, font_name: impl Into<String>, size: f64) -> &mut Self {
        self.ops.push(PdfOp::SetFont(font_name.into(), size));
        self
    }

    pub fn move_text(&mut self, tx: f64, ty: f64) -> &mut Self {
        self.ops.push(PdfOp::MoveText(tx, ty));
        self
    }

    pub fn set_text_matrix(&mut self, m: Transform2D) -> &mut Self {
        self.ops.push(PdfOp::SetTextMatrix(m.as_array()));
        self
    }

    pub fn show_text(&mut self, text: PdfTextString) -> &mut Self {
        self.ops.push(PdfOp::ShowText(text));
        self
    }

    pub fn show_text_array(&mut self, elems: Vec<TjElement>) -> &mut Self {
        self.ops.push(PdfOp::ShowTextArray(elems));
        self
    }

    /// Emit raw unoptimized bytes (useful for comparing raw vs optimized stream size).
    pub fn to_unoptimized_bytes(&self) -> Vec<u8> {
        serialize_ops(&self.ops, &self.opts)
    }

    /// Compile and run all configured optimization passes.
    pub fn finish(&self) -> OptimizedStream {
        let raw_len = serialize_ops(&self.ops, &self.opts).len();
        optimize_ops(&self.ops, Some(raw_len), &self.opts)
    }
}

// ============================================================================
// PDF Content-Stream Lexer & Operator Parser
// ============================================================================

#[derive(Debug, Clone)]
enum StreamToken {
    Number(f64),
    Name(String),
    Text(PdfTextString),
    Array(Vec<StreamToken>),
    DictRaw(String),
    Operator(String),
}

impl StreamToken {
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(v) => Some(*v),
            _ => None,
        }
    }

    fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn to_raw_pdf(&self) -> String {
        match self {
            Self::Number(v) => format_pdf_num(*v, 5),
            Self::Name(s) => format!("/{}", pdf_escape_name(s)),
            Self::Text(t) => {
                let mut s = String::new();
                t.write_pdf(&mut s);
                s
            }
            Self::Array(items) => {
                let mut s = String::from("[");
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        s.push(' ');
                    }
                    s.push_str(&item.to_raw_pdf());
                }
                s.push(']');
                s
            }
            Self::DictRaw(d) => d.clone(),
            Self::Operator(op) => op.clone(),
        }
    }
}

/// Parse a raw PDF content stream into a sequence of structured [`PdfOp`] operators.
pub fn parse_content_stream(raw: &[u8]) -> Vec<PdfOp> {
    let tokens = tokenize_stream(raw);
    let mut ops = Vec::with_capacity(tokens.len() / 3 + 4);
    let mut operands: Vec<StreamToken> = Vec::with_capacity(16);

    for tok in tokens {
        match tok {
            StreamToken::Operator(op_name) => {
                let parsed = decode_operator(&op_name, &operands);
                ops.push(parsed);
                operands.clear();
            }
            operand => operands.push(operand),
        }
    }
    ops
}

fn decode_operator(name: &str, args: &[StreamToken]) -> PdfOp {
    let n = args.len();
    let f = |idx: usize| args.get(idx).and_then(StreamToken::as_f64);
    match name {
        "q" => PdfOp::SaveState,
        "Q" => PdfOp::RestoreState,
        "cm" if n >= 6 => {
            if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(ff)) =
                (f(0), f(1), f(2), f(3), f(4), f(5))
            {
                return PdfOp::ConcatMatrix([a, b, c, d, e, ff]);
            }
            fallback_raw(name, args)
        }
        "w" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetLineWidth),
        "J" if n >= 1 => f(0)
            .and_then(|v| PdfLineCap::from_pdf_int(v.round() as i64))
            .map_or_else(|| fallback_raw(name, args), PdfOp::SetLineCap),
        "j" if n >= 1 => f(0)
            .and_then(|v| PdfLineJoin::from_pdf_int(v.round() as i64))
            .map_or_else(|| fallback_raw(name, args), PdfOp::SetLineJoin),
        "M" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetMiterLimit),
        "d" if n >= 2 => {
            if let (Some(StreamToken::Array(arr)), Some(phase)) = (args.first(), f(1)) {
                let dash: Vec<f64> = arr.iter().filter_map(StreamToken::as_f64).collect();
                return PdfOp::SetDash(dash, phase);
            }
            fallback_raw(name, args)
        }
        "i" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetFlatness),
        "gs" if n >= 1 => args[0].as_name().map_or_else(
            || fallback_raw(name, args),
            |s| PdfOp::SetExtGState(s.to_string()),
        ),
        "g" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetFillGray),
        "G" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetStrokeGray),
        "rg" if n >= 3 => {
            if let (Some(r), Some(g), Some(b)) = (f(0), f(1), f(2)) {
                return PdfOp::SetFillRgb(r, g, b);
            }
            fallback_raw(name, args)
        }
        "RG" if n >= 3 => {
            if let (Some(r), Some(g), Some(b)) = (f(0), f(1), f(2)) {
                return PdfOp::SetStrokeRgb(r, g, b);
            }
            fallback_raw(name, args)
        }
        "k" if n >= 4 => {
            if let (Some(c), Some(m), Some(y), Some(k)) = (f(0), f(1), f(2), f(3)) {
                return PdfOp::SetFillCmyk(c, m, y, k);
            }
            fallback_raw(name, args)
        }
        "K" if n >= 4 => {
            if let (Some(c), Some(m), Some(y), Some(k)) = (f(0), f(1), f(2), f(3)) {
                return PdfOp::SetStrokeCmyk(c, m, y, k);
            }
            fallback_raw(name, args)
        }
        "cs" if n >= 1 => args[0].as_name().map_or_else(
            || fallback_raw(name, args),
            |s| PdfOp::SetFillColorSpace(s.to_string()),
        ),
        "CS" if n >= 1 => args[0].as_name().map_or_else(
            || fallback_raw(name, args),
            |s| PdfOp::SetStrokeColorSpace(s.to_string()),
        ),
        "scn" | "sc" => {
            let mut vals = Vec::new();
            let mut pat = None;
            for arg in args {
                if let Some(v) = arg.as_f64() {
                    vals.push(v);
                } else if let Some(p) = arg.as_name() {
                    pat = Some(p.to_string());
                }
            }
            PdfOp::SetFillColorN(vals, pat)
        }
        "SCN" | "SC" => {
            let mut vals = Vec::new();
            let mut pat = None;
            for arg in args {
                if let Some(v) = arg.as_f64() {
                    vals.push(v);
                } else if let Some(p) = arg.as_name() {
                    pat = Some(p.to_string());
                }
            }
            PdfOp::SetStrokeColorN(vals, pat)
        }
        "m" if n >= 2 => {
            if let (Some(x), Some(y)) = (f(0), f(1)) {
                return PdfOp::MoveTo(x, y);
            }
            fallback_raw(name, args)
        }
        "l" if n >= 2 => {
            if let (Some(x), Some(y)) = (f(0), f(1)) {
                return PdfOp::LineTo(x, y);
            }
            fallback_raw(name, args)
        }
        "c" if n >= 6 => {
            if let (Some(x1), Some(y1), Some(x2), Some(y2), Some(x3), Some(y3)) =
                (f(0), f(1), f(2), f(3), f(4), f(5))
            {
                return PdfOp::CurveTo(x1, y1, x2, y2, x3, y3);
            }
            fallback_raw(name, args)
        }
        "v" if n >= 4 => {
            if let (Some(x2), Some(y2), Some(x3), Some(y3)) = (f(0), f(1), f(2), f(3)) {
                return PdfOp::CurveToV(x2, y2, x3, y3);
            }
            fallback_raw(name, args)
        }
        "y" if n >= 4 => {
            if let (Some(x1), Some(y1), Some(x3), Some(y3)) = (f(0), f(1), f(2), f(3)) {
                return PdfOp::CurveToY(x1, y1, x3, y3);
            }
            fallback_raw(name, args)
        }
        "h" => PdfOp::ClosePath,
        "re" if n >= 4 => {
            if let (Some(x), Some(y), Some(w), Some(h)) = (f(0), f(1), f(2), f(3)) {
                return PdfOp::Rect(x, y, w, h);
            }
            fallback_raw(name, args)
        }
        "S" => PdfOp::Stroke,
        "s" => PdfOp::CloseAndStroke,
        "f" | "F" => PdfOp::Fill,
        "f*" => PdfOp::FillEvenOdd,
        "B" => PdfOp::FillAndStroke,
        "B*" => PdfOp::FillEvenOddAndStroke,
        "b" => PdfOp::CloseFillAndStroke,
        "b*" => PdfOp::CloseFillEvenOddAndStroke,
        "n" => PdfOp::EndPath,
        "W" => PdfOp::Clip,
        "W*" => PdfOp::ClipEvenOdd,
        "BT" => PdfOp::BeginText,
        "ET" => PdfOp::EndText,
        "Tc" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetCharSpacing),
        "Tw" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetWordSpacing),
        "Tz" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetHorizScale),
        "TL" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetTextLeading),
        "Tf" if n >= 2 => {
            if let (Some(font), Some(size)) = (args[0].as_name(), f(1)) {
                return PdfOp::SetFont(font.to_string(), size);
            }
            fallback_raw(name, args)
        }
        "Tr" if n >= 1 => f(0).map_or_else(
            || fallback_raw(name, args),
            |v| PdfOp::SetTextRenderMode(v.round().clamp(0.0, 7.0) as u8),
        ),
        "Ts" if n >= 1 => f(0).map_or_else(|| fallback_raw(name, args), PdfOp::SetTextRise),
        "Td" if n >= 2 => {
            if let (Some(tx), Some(ty)) = (f(0), f(1)) {
                return PdfOp::MoveText(tx, ty);
            }
            fallback_raw(name, args)
        }
        "TD" if n >= 2 => {
            if let (Some(tx), Some(ty)) = (f(0), f(1)) {
                return PdfOp::MoveTextSetLeading(tx, ty);
            }
            fallback_raw(name, args)
        }
        "Tm" if n >= 6 => {
            if let (Some(a), Some(b), Some(c), Some(d), Some(e), Some(ff)) =
                (f(0), f(1), f(2), f(3), f(4), f(5))
            {
                return PdfOp::SetTextMatrix([a, b, c, d, e, ff]);
            }
            fallback_raw(name, args)
        }
        "T*" => PdfOp::NextLine,
        "Tj" if n >= 1 => {
            if let StreamToken::Text(t) = &args[0] {
                return PdfOp::ShowText(t.clone());
            }
            fallback_raw(name, args)
        }
        "TJ" if n >= 1 => {
            if let StreamToken::Array(arr) = &args[0] {
                let mut elems = Vec::with_capacity(arr.len());
                for item in arr {
                    match item {
                        StreamToken::Text(t) => elems.push(TjElement::Text(t.clone())),
                        StreamToken::Number(k) => elems.push(TjElement::Kern(*k)),
                        _ => {}
                    }
                }
                return PdfOp::ShowTextArray(elems);
            }
            fallback_raw(name, args)
        }
        "'" if n >= 1 => {
            if let StreamToken::Text(t) = &args[0] {
                return PdfOp::ShowTextNextLine(t.clone());
            }
            fallback_raw(name, args)
        }
        "Do" if n >= 1 => args[0].as_name().map_or_else(
            || fallback_raw(name, args),
            |s| PdfOp::DrawXObject(s.to_string()),
        ),
        "sh" if n >= 1 => args[0].as_name().map_or_else(
            || fallback_raw(name, args),
            |s| PdfOp::PaintShading(s.to_string()),
        ),
        "BMC" if n >= 1 => args[0].as_name().map_or_else(
            || fallback_raw(name, args),
            |s| PdfOp::BeginMarkedContent(s.to_string()),
        ),
        "BDC" if n >= 2 => {
            if let Some(tag) = args[0].as_name() {
                return PdfOp::BeginMarkedContentProps(tag.to_string(), args[1].to_raw_pdf());
            }
            fallback_raw(name, args)
        }
        "EMC" => PdfOp::EndMarkedContent,
        _ => fallback_raw(name, args),
    }
}

fn fallback_raw(name: &str, args: &[StreamToken]) -> PdfOp {
    let mut s = String::new();
    for arg in args {
        s.push_str(&arg.to_raw_pdf());
        s.push(' ');
    }
    s.push_str(name);
    PdfOp::Raw(s)
}

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn tokenize_stream(raw: &[u8]) -> Vec<StreamToken> {
    let mut pos = 0usize;
    let mut out = Vec::new();
    while let Some(tok) = next_token(raw, &mut pos) {
        out.push(tok);
    }
    out
}

fn skip_ws_and_comments(raw: &[u8], pos: &mut usize) {
    while *pos < raw.len() {
        let b = raw[*pos];
        if is_pdf_ws(b) {
            *pos += 1;
        } else if b == b'%' {
            *pos += 1;
            while *pos < raw.len() && raw[*pos] != b'\n' && raw[*pos] != b'\r' {
                *pos += 1;
            }
        } else {
            break;
        }
    }
}

fn next_token(raw: &[u8], pos: &mut usize) -> Option<StreamToken> {
    skip_ws_and_comments(raw, pos);
    if *pos >= raw.len() {
        return None;
    }

    let b = raw[*pos];
    match b {
        b'(' => Some(StreamToken::Text(PdfTextString::Literal(
            parse_literal_string(raw, pos),
        ))),
        b'<' => {
            if *pos + 1 < raw.len() && raw[*pos + 1] == b'<' {
                Some(StreamToken::DictRaw(parse_raw_dict(raw, pos)))
            } else {
                Some(StreamToken::Text(PdfTextString::Hex(parse_hex_string(
                    raw, pos,
                ))))
            }
        }
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws_and_comments(raw, pos);
                if *pos >= raw.len() {
                    break;
                }
                if raw[*pos] == b']' {
                    *pos += 1;
                    break;
                }
                if let Some(tok) = next_token(raw, pos) {
                    items.push(tok);
                } else {
                    break;
                }
            }
            Some(StreamToken::Array(items))
        }
        b']' => {
            *pos += 1;
            next_token(raw, pos)
        }
        b'/' => {
            *pos += 1;
            let start = *pos;
            while *pos < raw.len() && !is_pdf_ws(raw[*pos]) && !is_pdf_delim(raw[*pos]) {
                *pos += 1;
            }
            let raw_name = &raw[start..*pos];
            Some(StreamToken::Name(unescape_pdf_name(raw_name)))
        }
        _ => {
            let start = *pos;
            while *pos < raw.len() && !is_pdf_ws(raw[*pos]) && !is_pdf_delim(raw[*pos]) {
                *pos += 1;
            }
            if *pos == start {
                *pos += 1;
                return next_token(raw, pos);
            }
            let word = std::str::from_utf8(&raw[start..*pos]).unwrap_or("");
            if is_number_word(word)
                && let Ok(val) = word.parse::<f64>()
                && val.is_finite()
            {
                return Some(StreamToken::Number(val));
            }
            Some(StreamToken::Operator(word.to_string()))
        }
    }
}

fn is_number_word(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    if bytes[0] == b'+' || bytes[0] == b'-' {
        i = 1;
        if i >= bytes.len() {
            return false;
        }
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => saw_digit = true,
            b'.' if !saw_dot => saw_dot = true,
            _ => return false,
        }
        i += 1;
    }
    saw_digit
}

fn parse_literal_string(raw: &[u8], pos: &mut usize) -> Vec<u8> {
    *pos += 1; // skip '('
    let mut out = Vec::new();
    let mut depth = 1usize;
    while *pos < raw.len() && depth > 0 {
        let b = raw[*pos];
        *pos += 1;
        match b {
            b'(' => {
                depth += 1;
                out.push(b'(');
            }
            b')' => {
                depth -= 1;
                if depth > 0 {
                    out.push(b')');
                }
            }
            b'\\' => {
                if *pos >= raw.len() {
                    break;
                }
                let esc = raw[*pos];
                *pos += 1;
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0C),
                    b'(' | b')' | b'\\' => out.push(esc),
                    b'\r' => {
                        if *pos < raw.len() && raw[*pos] == b'\n' {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut val = u32::from(esc - b'0');
                        for _ in 0..2 {
                            if *pos < raw.len() && (b'0'..=b'7').contains(&raw[*pos]) {
                                val = val * 8 + u32::from(raw[*pos] - b'0');
                                *pos += 1;
                            } else {
                                break;
                            }
                        }
                        out.push((val & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn parse_hex_string(raw: &[u8], pos: &mut usize) -> Vec<u8> {
    *pos += 1; // skip '<'
    let mut nibbles = Vec::new();
    while *pos < raw.len() {
        let b = raw[*pos];
        *pos += 1;
        if b == b'>' {
            break;
        }
        if let Some(v) = hex_val(b) {
            nibbles.push(v);
        }
    }
    if (nibbles.len() & 1) == 1 {
        nibbles.push(0);
    }
    let mut out = Vec::with_capacity(nibbles.len() / 2);
    for pair in nibbles.as_chunks::<2>().0 {
        out.push((pair[0] << 4) | pair[1]);
    }
    out
}

fn parse_raw_dict(raw: &[u8], pos: &mut usize) -> String {
    let start = *pos;
    let mut depth = 0usize;
    while *pos < raw.len() {
        if *pos + 1 < raw.len() && raw[*pos] == b'<' && raw[*pos + 1] == b'<' {
            depth += 1;
            *pos += 2;
        } else if *pos + 1 < raw.len() && raw[*pos] == b'>' && raw[*pos + 1] == b'>' {
            depth = depth.saturating_sub(1);
            *pos += 2;
            if depth == 0 {
                break;
            }
        } else if raw[*pos] == b'(' {
            let _ = parse_literal_string(raw, pos);
        } else {
            *pos += 1;
        }
    }
    String::from_utf8_lossy(&raw[start..*pos]).into_owned()
}

fn unescape_pdf_name(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

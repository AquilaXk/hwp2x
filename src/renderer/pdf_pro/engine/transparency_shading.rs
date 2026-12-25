//! PDF 1.4+ `/ExtGState` Registry, Transparency Groups (`/Group`), and Type 2 Axial &
//! Type 3 Radial `/Shading` + Stitched Type 3 `/Function` Engine
//! (ISO 32000-1 §7.10, §8.4.5, §8.7.4, §11.3–§11.6).
//!
//! Pure-Rust, deterministic, zero-`unsafe`, `wasm32`-safe graphics-state & shading registry:
//! - Complete 16-mode PDF blend mode enumeration (`Normal`..`Luminosity`)
//! - Deduplicating `/ExtGState` registry supporting `/ca`, `/CA`, `/BM`, `/OP`, `/op`, `/OPM`,
//!   `/AIS`, `/TK`, `/SA`, `/SM`, and `/SMask`
//! - Isolated and knockout `/Group << /Type /Group /S /Transparency /CS ... /I ... /K ... >>`
//!   dictionaries and Form XObject wrappers
//! - PDF Type 2 Axial and Type 3 Radial `/Shading` builders with automatic Type 2 Exponential
//!   (2-stop) and Type 3 Stitching (multi-stop) `/Function` compilation & analytical evaluation.

use crate::paint::{BlendMode, GradientStop, PaintBrush, PaintColor, Transform2D};
use crate::renderer::pdf_pro::cmyk::CmykColor;
use crate::renderer::pdf_pro::engine::stream_opt::{format_pdf_num, write_pdf_num};
use crate::renderer::pdf_pro::{PdfObjectWriter, build_stream_object, zlib_compress};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Alpha/numeric quantization factor for deterministic `/ExtGState` and `/Shading` deduplication.
const QUANT_10000: f64 = 10_000.0;

// ============================================================================
// All 16 PDF 1.4+ Blend Modes (ISO 32000-1 §11.3.5 Tables 136 & 137)
// ============================================================================

/// Complete set of 16 standard PDF blend modes (12 separable + 4 non-separable).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum PdfBlendMode {
    // 12 separable blend modes (ISO 32000-1 Table 136)
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    // 4 non-separable blend modes (ISO 32000-1 Table 137)
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl PdfBlendMode {
    /// All 16 standard PDF blend modes in ISO 32000-1 specification order.
    pub const ALL: [Self; 16] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Difference,
        Self::Exclusion,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
    ];

    /// Canonical PDF Name token (without leading `/`).
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
            Self::ColorDodge => "ColorDodge",
            Self::ColorBurn => "ColorBurn",
            Self::HardLight => "HardLight",
            Self::SoftLight => "SoftLight",
            Self::Difference => "Difference",
            Self::Exclusion => "Exclusion",
            Self::Hue => "Hue",
            Self::Saturation => "Saturation",
            Self::Color => "Color",
            Self::Luminosity => "Luminosity",
        }
    }

    /// Parse a PDF `/BM` name (with or without leading `/`).
    pub fn parse_pdf_name(name: &str) -> Option<Self> {
        let stripped = name.strip_prefix('/').unwrap_or(name);
        match stripped {
            "Normal" | "Compatible" => Some(Self::Normal),
            "Multiply" => Some(Self::Multiply),
            "Screen" => Some(Self::Screen),
            "Overlay" => Some(Self::Overlay),
            "Darken" => Some(Self::Darken),
            "Lighten" => Some(Self::Lighten),
            "ColorDodge" => Some(Self::ColorDodge),
            "ColorBurn" => Some(Self::ColorBurn),
            "HardLight" => Some(Self::HardLight),
            "SoftLight" => Some(Self::SoftLight),
            "Difference" => Some(Self::Difference),
            "Exclusion" => Some(Self::Exclusion),
            "Hue" => Some(Self::Hue),
            "Saturation" => Some(Self::Saturation),
            "Color" => Some(Self::Color),
            "Luminosity" => Some(Self::Luminosity),
            _ => None,
        }
    }

    /// Returns `true` for the 12 separable modes and `false` for Hue/Saturation/Color/Luminosity.
    pub const fn is_separable(self) -> bool {
        !matches!(
            self,
            Self::Hue | Self::Saturation | Self::Color | Self::Luminosity
        )
    }
}

impl From<BlendMode> for PdfBlendMode {
    fn from(mode: BlendMode) -> Self {
        match mode {
            BlendMode::Normal => Self::Normal,
            BlendMode::Multiply => Self::Multiply,
            BlendMode::Screen => Self::Screen,
            BlendMode::Overlay => Self::Overlay,
            BlendMode::Darken => Self::Darken,
            BlendMode::Lighten => Self::Lighten,
            BlendMode::ColorDodge => Self::ColorDodge,
            BlendMode::ColorBurn => Self::ColorBurn,
            BlendMode::HardLight => Self::HardLight,
            BlendMode::SoftLight => Self::SoftLight,
            BlendMode::Difference => Self::Difference,
            BlendMode::Exclusion => Self::Exclusion,
        }
    }
}

// ============================================================================
// PDF 1.4+ /ExtGState Registry (ISO 32000-1 §8.4.5 Table 58)
// ============================================================================

/// `/SMask` soft mask entry inside an `/ExtGState` dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SoftMaskSetting {
    /// Explicitly reset soft mask to `/None`.
    None,
    /// Indirect object reference `<obj_id> 0 R` to a `/Type /Mask` dictionary.
    IndirectRef(u32),
}

/// Specification of a PDF Extended Graphics State (`/Type /ExtGState`) dictionary.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ExtGStateSpec {
    /// Non-stroking (fill) constant opacity `/ca` in `0.0..=1.0`.
    pub fill_alpha: Option<f64>,
    /// Stroking constant opacity `/CA` in `0.0..=1.0`.
    pub stroke_alpha: Option<f64>,
    /// Blend mode `/BM`.
    pub blend_mode: Option<PdfBlendMode>,
    /// Stroking overprint flag `/OP`.
    pub overprint_stroke: Option<bool>,
    /// Non-stroking overprint flag `/op`.
    pub overprint_fill: Option<bool>,
    /// Overprint mode `/OPM` (`0` = standard, `1` = Illustrator non-zero overprint).
    pub overprint_mode: Option<u8>,
    /// Alpha source flag `/AIS` (`false` = opacity, `true` = shape).
    pub alpha_is_shape: Option<bool>,
    /// Text knockout flag `/TK`.
    pub text_knockout: Option<bool>,
    /// Automatic stroke adjustment `/SA`.
    pub stroke_adjustment: Option<bool>,
    /// Smoothness tolerance `/SM` in `0.0..=1.0`.
    pub smoothness: Option<f64>,
    /// Optional soft mask `/SMask`.
    pub soft_mask: Option<SoftMaskSetting>,
}

impl ExtGStateSpec {
    pub fn new() -> Self {
        Self::default()
    }

    /// Uniform fill & stroke opacity (`/ca` and `/CA`).
    pub fn with_alpha(alpha: f64) -> Self {
        let clamped = clamp01(alpha);
        Self {
            fill_alpha: Some(clamped),
            stroke_alpha: Some(clamped),
            ..Self::default()
        }
    }

    /// Opacity + blend mode convenience constructor.
    pub fn with_alpha_and_blend(alpha: f64, blend_mode: PdfBlendMode) -> Self {
        let clamped = clamp01(alpha);
        Self {
            fill_alpha: Some(clamped),
            stroke_alpha: Some(clamped),
            blend_mode: Some(blend_mode),
            ..Self::default()
        }
    }

    /// Prepress overprint configuration (`/OP`, `/op`, `/OPM`).
    pub fn with_overprint(stroke: bool, fill: bool, mode: u8) -> Self {
        Self {
            overprint_stroke: Some(stroke),
            overprint_fill: Some(fill),
            overprint_mode: Some(if mode == 0 { 0 } else { 1 }),
            ..Self::default()
        }
    }

    pub fn fill_alpha(mut self, alpha: f64) -> Self {
        self.fill_alpha = Some(clamp01(alpha));
        self
    }

    pub fn stroke_alpha(mut self, alpha: f64) -> Self {
        self.stroke_alpha = Some(clamp01(alpha));
        self
    }

    pub fn blend_mode(mut self, mode: PdfBlendMode) -> Self {
        self.blend_mode = Some(mode);
        self
    }

    pub fn overprint(mut self, stroke: bool, fill: bool, mode: u8) -> Self {
        self.overprint_stroke = Some(stroke);
        self.overprint_fill = Some(fill);
        self.overprint_mode = Some(if mode == 0 { 0 } else { 1 });
        self
    }

    pub fn alpha_is_shape(mut self, ais: bool) -> Self {
        self.alpha_is_shape = Some(ais);
        self
    }

    pub fn text_knockout(mut self, tk: bool) -> Self {
        self.text_knockout = Some(tk);
        self
    }

    pub fn stroke_adjustment(mut self, sa: bool) -> Self {
        self.stroke_adjustment = Some(sa);
        self
    }

    pub fn smoothness(mut self, sm: f64) -> Self {
        self.smoothness = Some(clamp01(sm));
        self
    }

    pub fn soft_mask(mut self, smask: SoftMaskSetting) -> Self {
        self.soft_mask = Some(smask);
        self
    }

    /// Returns `true` if this state triggers PDF 1.4+ transparency compositing.
    pub fn uses_transparency(&self) -> bool {
        self.fill_alpha.is_some_and(|a| a < 1.0 - 1e-5)
            || self.stroke_alpha.is_some_and(|a| a < 1.0 - 1e-5)
            || self.blend_mode.is_some_and(|m| m != PdfBlendMode::Normal)
            || matches!(self.soft_mask, Some(SoftMaskSetting::IndirectRef(_)))
    }

    /// Canonical quantized key for exact deduplication.
    fn canonical_key(&self) -> ExtGStateKey {
        ExtGStateKey {
            fill_alpha_q: self.fill_alpha.map(quantize_unit),
            stroke_alpha_q: self.stroke_alpha.map(quantize_unit),
            blend_mode: self.blend_mode,
            overprint_stroke: self.overprint_stroke,
            overprint_fill: self.overprint_fill,
            overprint_mode: self.overprint_mode.map(|m| u8::from(m != 0)),
            alpha_is_shape: self.alpha_is_shape,
            text_knockout: self.text_knockout,
            stroke_adjustment: self.stroke_adjustment,
            smoothness_q: self.smoothness.map(quantize_unit),
            soft_mask: self.soft_mask,
        }
    }

    /// Serialize to canonical PDF `/ExtGState` dictionary syntax.
    pub fn to_pdf_dict(&self) -> String {
        let mut out = String::from("<< /Type /ExtGState");
        if let Some(ca) = self.fill_alpha {
            out.push_str(" /ca ");
            write_pdf_num(&mut out, clamp01(ca), 4);
        }
        if let Some(cap_ca) = self.stroke_alpha {
            out.push_str(" /CA ");
            write_pdf_num(&mut out, clamp01(cap_ca), 4);
        }
        if let Some(bm) = self.blend_mode {
            let _ = write!(out, " /BM /{}", bm.pdf_name());
        }
        if let Some(op_s) = self.overprint_stroke {
            let _ = write!(out, " /OP {}", pdf_bool(op_s));
        }
        if let Some(op_f) = self.overprint_fill {
            let _ = write!(out, " /op {}", pdf_bool(op_f));
        }
        if let Some(opm) = self.overprint_mode {
            let _ = write!(out, " /OPM {}", u8::from(opm != 0));
        }
        if let Some(ais) = self.alpha_is_shape {
            let _ = write!(out, " /AIS {}", pdf_bool(ais));
        }
        if let Some(tk) = self.text_knockout {
            let _ = write!(out, " /TK {}", pdf_bool(tk));
        }
        if let Some(sa) = self.stroke_adjustment {
            let _ = write!(out, " /SA {}", pdf_bool(sa));
        }
        if let Some(sm) = self.smoothness {
            out.push_str(" /SM ");
            write_pdf_num(&mut out, clamp01(sm), 4);
        }
        if let Some(smask) = self.soft_mask {
            match smask {
                SoftMaskSetting::None => out.push_str(" /SMask /None"),
                SoftMaskSetting::IndirectRef(id) => {
                    let _ = write!(out, " /SMask {id} 0 R");
                }
            }
        }
        out.push_str(" >>");
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct ExtGStateKey {
    fill_alpha_q: Option<i32>,
    stroke_alpha_q: Option<i32>,
    blend_mode: Option<PdfBlendMode>,
    overprint_stroke: Option<bool>,
    overprint_fill: Option<bool>,
    overprint_mode: Option<u8>,
    alpha_is_shape: Option<bool>,
    text_knockout: Option<bool>,
    stroke_adjustment: Option<bool>,
    smoothness_q: Option<i32>,
    soft_mask: Option<SoftMaskSetting>,
}

/// Deterministic, deduplicating registry for PDF `/ExtGState` resources (`/gs1`, `/gs2`, ...).
#[derive(Debug, Clone, Default)]
pub struct ExtGStateRegistry {
    key_to_name: BTreeMap<ExtGStateKey, String>,
    entries: Vec<(String, ExtGStateSpec)>,
    total_registrations: usize,
}

impl ExtGStateRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `spec` and return its deduplicated resource name (e.g. `"gs1"`, without leading `/`).
    pub fn register(&mut self, spec: ExtGStateSpec) -> String {
        self.total_registrations += 1;
        let key = spec.canonical_key();
        if let Some(existing) = self.key_to_name.get(&key) {
            return existing.clone();
        }
        let name = format!("gs{}", self.entries.len() + 1);
        self.key_to_name.insert(key, name.clone());
        self.entries.push((name.clone(), spec));
        name
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_registrations(&self) -> usize {
        self.total_registrations
    }

    pub fn dedup_hits(&self) -> usize {
        self.total_registrations.saturating_sub(self.entries.len())
    }

    pub fn entries(&self) -> &[(String, ExtGStateSpec)] {
        &self.entries
    }

    pub fn get(&self, name: &str) -> Option<&ExtGStateSpec> {
        self.entries.iter().find(|(n, _)| n == name).map(|(_, s)| s)
    }

    pub fn any_uses_transparency(&self) -> bool {
        self.entries.iter().any(|(_, s)| s.uses_transparency())
    }

    /// Emit all registered `/ExtGState` dictionaries into `writer` and return `(name -> obj_id)`.
    pub fn emit_all(&self, writer: &mut PdfObjectWriter) -> BTreeMap<String, u32> {
        let mut ids = BTreeMap::new();
        for (name, spec) in &self.entries {
            let obj_id = writer.alloc(spec.to_pdf_dict().into_bytes());
            ids.insert(name.clone(), obj_id);
        }
        ids
    }

    /// Format a `/ExtGState << /gs1 5 0 R ... >>` resource dictionary fragment.
    pub fn format_resource_dict(ids: &BTreeMap<String, u32>) -> String {
        if ids.is_empty() {
            return String::new();
        }
        let mut out = String::from("/ExtGState <<");
        for (name, id) in ids {
            let _ = write!(out, " /{name} {id} 0 R");
        }
        out.push_str(" >>");
        out
    }
}

// ============================================================================
// PDF 1.4+ Transparency Groups (/Group << /Type /Group /S /Transparency ... >>)
// ============================================================================

/// Blending color space (`/CS`) for a PDF Transparency Group (ISO 32000-1 §11.6.6 Table 147).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum TransparencyColorSpace {
    #[default]
    DeviceRGB,
    DeviceCMYK,
    DeviceGray,
    /// Indirect reference to an `[/ICCBased <obj_id> 0 R]` color space object.
    IccBased(u32),
}

impl TransparencyColorSpace {
    pub fn to_pdf_value(self) -> String {
        match self {
            Self::DeviceRGB => "/DeviceRGB".to_string(),
            Self::DeviceCMYK => "/DeviceCMYK".to_string(),
            Self::DeviceGray => "/DeviceGray".to_string(),
            Self::IccBased(id) => format!("[/ICCBased {id} 0 R]"),
        }
    }
}

/// PDF Transparency Group attributes dictionary (ISO 32000-1 §11.6.6 Table 147).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TransparencyGroupSpec {
    pub color_space: TransparencyColorSpace,
    /// Isolated group flag `/I` (`true` = starts with fully transparent backdrop).
    pub isolated: bool,
    /// Knockout group flag `/K` (`true` = children composite against group's initial backdrop).
    pub knockout: bool,
}

impl Default for TransparencyGroupSpec {
    fn default() -> Self {
        Self::srgb_isolated()
    }
}

impl TransparencyGroupSpec {
    /// Standard isolated non-knockout sRGB transparency group:
    /// `<< /Type /Group /S /Transparency /CS /DeviceRGB /I true /K false >>`.
    pub const fn srgb_isolated() -> Self {
        Self {
            color_space: TransparencyColorSpace::DeviceRGB,
            isolated: true,
            knockout: false,
        }
    }

    /// Non-isolated sRGB transparency group (`/I false /K false`).
    pub const fn srgb_non_isolated() -> Self {
        Self {
            color_space: TransparencyColorSpace::DeviceRGB,
            isolated: false,
            knockout: false,
        }
    }

    /// Isolated knockout transparency group (`/I true /K true`).
    pub const fn srgb_knockout() -> Self {
        Self {
            color_space: TransparencyColorSpace::DeviceRGB,
            isolated: true,
            knockout: true,
        }
    }

    /// Isolated CMYK prepress transparency group (`/CS /DeviceCMYK /I true /K false`).
    pub const fn cmyk_isolated() -> Self {
        Self {
            color_space: TransparencyColorSpace::DeviceCMYK,
            isolated: true,
            knockout: false,
        }
    }

    /// Serialize exact ISO 32000-1 §11.6.6 `/Group` dictionary.
    pub fn to_pdf_dict(&self) -> String {
        format!(
            "<< /Type /Group /S /Transparency /CS {} /I {} /K {} >>",
            self.color_space.to_pdf_value(),
            pdf_bool(self.isolated),
            pdf_bool(self.knockout),
        )
    }
}

/// Self-contained Transparency Group Form XObject ready for indirect object emission.
#[derive(Debug, Clone)]
pub struct TransparencyGroupXObject {
    pub group: TransparencyGroupSpec,
    pub bbox: [f64; 4],
    pub matrix: Transform2D,
    pub stream_bytes: Vec<u8>,
    /// Pre-formatted `/Resources << ... >>` inner entries (without outer `<< >>`).
    pub resources_inner: String,
}

impl TransparencyGroupXObject {
    /// Emit this Transparency Group Form XObject into `writer` and return its indirect object ID.
    pub fn emit(&self, writer: &mut PdfObjectWriter, compress: bool) -> u32 {
        let (payload, filter) = if compress {
            (zlib_compress(&self.stream_bytes), " /Filter /FlateDecode")
        } else {
            (self.stream_bytes.clone(), "")
        };
        let m = self.matrix.as_array();
        let dict = format!(
            "<< /Type /XObject /Subtype /Form /FormType 1 /BBox [{} {} {} {}] /Matrix [{} {} {} {} {} {}] /Group {} /Resources << {} >> /Length {}{filter} >>",
            format_pdf_num(self.bbox[0], 3),
            format_pdf_num(self.bbox[1], 3),
            format_pdf_num(self.bbox[2], 3),
            format_pdf_num(self.bbox[3], 3),
            format_pdf_num(m[0], 5),
            format_pdf_num(m[1], 5),
            format_pdf_num(m[2], 5),
            format_pdf_num(m[3], 5),
            format_pdf_num(m[4], 5),
            format_pdf_num(m[5], 5),
            self.group.to_pdf_dict(),
            self.resources_inner.trim(),
            payload.len(),
        );
        writer.alloc(build_stream_object(&dict, &payload))
    }
}

// ============================================================================
// PDF Type 2 Axial & Type 3 Radial /Shading + Stitched Type 3 /Function
// ============================================================================

/// Color space used by a PDF `/Shading` dictionary and its color `/Function`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum ShadingColorSpace {
    #[default]
    DeviceRGB,
    DeviceCMYK,
    DeviceGray,
}

impl ShadingColorSpace {
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::DeviceRGB => "DeviceRGB",
            Self::DeviceCMYK => "DeviceCMYK",
            Self::DeviceGray => "DeviceGray",
        }
    }

    pub const fn num_components(self) -> usize {
        match self {
            Self::DeviceRGB => 3,
            Self::DeviceCMYK => 4,
            Self::DeviceGray => 1,
        }
    }
}

/// Normalized color stop `(offset in 0.0..=1.0, color_components)` for PDF shadings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadingStop {
    pub offset: f64,
    pub components: Vec<f64>,
}

impl ShadingStop {
    pub fn rgb(offset: f64, r: f64, g: f64, b: f64) -> Self {
        Self {
            offset: clamp01(offset),
            components: vec![clamp01(r), clamp01(g), clamp01(b)],
        }
    }

    pub fn from_paint_color(offset: f64, color: PaintColor) -> Self {
        Self::rgb(
            offset,
            f64::from(color.r) / 255.0,
            f64::from(color.g) / 255.0,
            f64::from(color.b) / 255.0,
        )
    }

    pub fn from_gradient_stop(stop: GradientStop) -> Self {
        Self::from_paint_color(stop.offset, stop.color)
    }

    pub fn cmyk(offset: f64, c: CmykColor) -> Self {
        Self {
            offset: clamp01(offset),
            components: vec![clamp01(c.c), clamp01(c.m), clamp01(c.y), clamp01(c.k)],
        }
    }

    pub fn gray(offset: f64, g: f64) -> Self {
        Self {
            offset: clamp01(offset),
            components: vec![clamp01(g)],
        }
    }
}

/// PDF `/Extend [start end]` flags controlling whether shading extends beyond its boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ShadingExtend {
    pub start: bool,
    pub end: bool,
}

impl Default for ShadingExtend {
    fn default() -> Self {
        Self {
            start: true,
            end: true,
        }
    }
}

impl ShadingExtend {
    pub const BOTH: Self = Self {
        start: true,
        end: true,
    };
    pub const NONE: Self = Self {
        start: false,
        end: false,
    };
}

/// PDF Type 2 Exponential Interpolation Function (ISO 32000-1 §7.10.2).
/// `f(x) = C0 + x^N * (C1 - C0)` for `x` in `Domain`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Type2ExpFunction {
    pub domain: [f64; 2],
    pub c0: Vec<f64>,
    pub c1: Vec<f64>,
    pub exponent: f64,
}

impl Type2ExpFunction {
    pub fn linear(c0: Vec<f64>, c1: Vec<f64>) -> Self {
        Self {
            domain: [0.0, 1.0],
            c0,
            c1,
            exponent: 1.0,
        }
    }

    pub fn eval(&self, x: f64) -> Vec<f64> {
        let clamped = x.clamp(self.domain[0], self.domain[1]);
        let span = self.domain[1] - self.domain[0];
        let u = if span.abs() > 1e-12 {
            (clamped - self.domain[0]) / span
        } else {
            0.0
        };
        let factor = if (self.exponent - 1.0).abs() < 1e-12 {
            u
        } else {
            u.powf(self.exponent)
        };
        self.c0
            .iter()
            .zip(self.c1.iter())
            .map(|(&a, &b)| clamp01(a + factor * (b - a)))
            .collect()
    }

    pub fn to_pdf_dict(&self) -> String {
        let mut out = String::with_capacity(96);
        out.push_str("<< /FunctionType 2 /Domain [");
        write_pdf_num(&mut out, self.domain[0], 4);
        out.push(' ');
        write_pdf_num(&mut out, self.domain[1], 4);
        out.push_str("] /C0 [");
        write_comp_vec(&mut out, &self.c0);
        out.push_str("] /C1 [");
        write_comp_vec(&mut out, &self.c1);
        out.push_str("] /N ");
        write_pdf_num(&mut out, self.exponent, 4);
        out.push_str(" >>");
        out
    }
}

/// PDF Type 3 Stitching Function combining `k` Type 2 sub-functions over `[0, 1]`
/// (ISO 32000-1 §7.10.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Type3StitchFunction {
    pub domain: [f64; 2],
    pub functions: Vec<Type2ExpFunction>,
    /// Strictly ascending interior split points (`bounds.len() == functions.len() - 1`).
    pub bounds: Vec<f64>,
    /// Pair of `[0.0, 1.0]` encode intervals per sub-function (`encode.len() == functions.len() * 2`).
    pub encode: Vec<f64>,
}

impl Type3StitchFunction {
    /// Evaluate the stitched function at `t` in `[domain[0], domain[1]]` per ISO 32000-1 §7.10.4.
    pub fn eval(&self, t: f64) -> Vec<f64> {
        if self.functions.is_empty() {
            return Vec::new();
        }
        let x = t.clamp(self.domain[0], self.domain[1]);
        let k = self.functions.len();
        let mut seg_idx = k - 1;
        for (i, &bound) in self.bounds.iter().enumerate() {
            if x < bound {
                seg_idx = i;
                break;
            }
        }
        let seg_lo = if seg_idx == 0 {
            self.domain[0]
        } else {
            self.bounds[seg_idx - 1]
        };
        let seg_hi = if seg_idx + 1 < k {
            self.bounds[seg_idx]
        } else {
            self.domain[1]
        };
        let enc_lo = self.encode.get(seg_idx * 2).copied().unwrap_or(0.0);
        let enc_hi = self.encode.get(seg_idx * 2 + 1).copied().unwrap_or(1.0);
        let span = seg_hi - seg_lo;
        let mapped = if span.abs() > 1e-12 {
            enc_lo + ((x - seg_lo) / span) * (enc_hi - enc_lo)
        } else {
            enc_lo
        };
        self.functions[seg_idx].eval(mapped)
    }

    pub fn to_pdf_dict(&self) -> String {
        let mut out = String::with_capacity(128 + self.functions.len() * 96);
        out.push_str("<< /FunctionType 3 /Domain [");
        write_pdf_num(&mut out, self.domain[0], 4);
        out.push(' ');
        write_pdf_num(&mut out, self.domain[1], 4);
        out.push_str("] /Functions [");
        for (idx, func) in self.functions.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            out.push_str(&func.to_pdf_dict());
        }
        out.push_str("] /Bounds [");
        for (idx, &b) in self.bounds.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            write_pdf_num(&mut out, b, 5);
        }
        out.push_str("] /Encode [");
        for (idx, &e) in self.encode.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            write_pdf_num(&mut out, e, 4);
        }
        out.push_str("] >>");
        out
    }
}

/// Compiled PDF color interpolation function: Type 2 for 2 stops, Type 3 Stitching for 3+ stops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfColorFunction {
    Exponential(Type2ExpFunction),
    Stitching(Type3StitchFunction),
}

impl PdfColorFunction {
    /// Compile an arbitrary (possibly unsorted, partial, or duplicate-offset) list of
    /// [`ShadingStop`]s into a spec-valid Type 2 or Type 3 PDF color function.
    pub fn from_stops(stops: &[ShadingStop], color_space: ShadingColorSpace) -> Self {
        let n_comp = color_space.num_components();
        let norm_comp = |v: &[f64]| -> Vec<f64> {
            let mut out = vec![0.0; n_comp];
            for (i, slot) in out.iter_mut().enumerate() {
                if let Some(&c) = v.get(i) {
                    *slot = clamp01(c);
                }
            }
            out
        };

        if stops.is_empty() {
            let zero = vec![0.0; n_comp];
            return Self::Exponential(Type2ExpFunction::linear(zero.clone(), zero));
        }

        let mut ordered: Vec<ShadingStop> = stops
            .iter()
            .map(|s| ShadingStop {
                offset: clamp01(s.offset),
                components: norm_comp(&s.components),
            })
            .collect();
        ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));

        // Ensure coverage of 0.0 and 1.0 endpoints
        if ordered[0].offset > 1e-6 {
            let first_c = ordered[0].components.clone();
            ordered.insert(
                0,
                ShadingStop {
                    offset: 0.0,
                    components: first_c,
                },
            );
        } else {
            ordered[0].offset = 0.0;
        }
        if let Some(last) = ordered.last() {
            if last.offset < 1.0 - 1e-6 {
                let last_c = last.components.clone();
                ordered.push(ShadingStop {
                    offset: 1.0,
                    components: last_c,
                });
            } else if let Some(last_mut) = ordered.last_mut() {
                last_mut.offset = 1.0;
            }
        }

        // Collapse zero-width interior segments so `/Bounds` is strictly ascending (ISO 32000-1 §7.10.4)
        let mut segments: Vec<(f64, f64, Vec<f64>, Vec<f64>)> = Vec::new();
        for pair in ordered.windows(2) {
            let a = &pair[0];
            let b = &pair[1];
            if (b.offset - a.offset) <= 1e-6 {
                continue;
            }
            segments.push((
                a.offset,
                b.offset,
                a.components.clone(),
                b.components.clone(),
            ));
        }

        if segments.is_empty() {
            let c0 = ordered[0].components.clone();
            let c1 = ordered
                .last()
                .map_or_else(|| c0.clone(), |s| s.components.clone());
            return Self::Exponential(Type2ExpFunction::linear(c0, c1));
        }

        if segments.len() == 1 {
            let (_, _, c0, c1) = segments.into_iter().next().expect("checked len == 1");
            return Self::Exponential(Type2ExpFunction::linear(c0, c1));
        }

        let mut functions = Vec::with_capacity(segments.len());
        let mut bounds = Vec::with_capacity(segments.len() - 1);
        let mut encode = Vec::with_capacity(segments.len() * 2);
        let seg_count = segments.len();

        for (idx, (_, hi, c0, c1)) in segments.into_iter().enumerate() {
            functions.push(Type2ExpFunction::linear(c0, c1));
            if idx + 1 < seg_count {
                bounds.push(hi);
            }
            encode.push(0.0);
            encode.push(1.0);
        }

        Self::Stitching(Type3StitchFunction {
            domain: [0.0, 1.0],
            functions,
            bounds,
            encode,
        })
    }

    pub fn eval(&self, t: f64) -> Vec<f64> {
        match self {
            Self::Exponential(f) => f.eval(t),
            Self::Stitching(f) => f.eval(t),
        }
    }

    pub fn to_pdf_dict(&self) -> String {
        match self {
            Self::Exponential(f) => f.to_pdf_dict(),
            Self::Stitching(f) => f.to_pdf_dict(),
        }
    }

    pub fn is_stitching(&self) -> bool {
        matches!(self, Self::Stitching(_))
    }
}

/// PDF Type 2 Axial (Linear) Shading specification (ISO 32000-1 §8.7.4.5.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxialShadingSpec {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub domain: [f64; 2],
    pub stops: Vec<ShadingStop>,
    pub extend: ShadingExtend,
    pub color_space: ShadingColorSpace,
    pub anti_alias: bool,
    pub background: Option<Vec<f64>>,
    pub bbox: Option<[f64; 4]>,
}

impl AxialShadingSpec {
    pub fn rgb(x0: f64, y0: f64, x1: f64, y1: f64, stops: Vec<ShadingStop>) -> Self {
        Self {
            x0,
            y0,
            x1,
            y1,
            domain: [0.0, 1.0],
            stops,
            extend: ShadingExtend::BOTH,
            color_space: ShadingColorSpace::DeviceRGB,
            anti_alias: true,
            background: None,
            bbox: None,
        }
    }

    pub fn compile_function(&self) -> PdfColorFunction {
        PdfColorFunction::from_stops(&self.stops, self.color_space)
    }

    pub fn to_pdf_dict(&self) -> String {
        let func = self.compile_function();
        let mut out = String::with_capacity(256);
        let _ = write!(
            out,
            "<< /ShadingType 2 /ColorSpace /{} /Coords [",
            self.color_space.pdf_name()
        );
        write_coords(&mut out, &[self.x0, self.y0, self.x1, self.y1]);
        out.push_str("] /Domain [");
        write_pdf_num(&mut out, self.domain[0], 4);
        out.push(' ');
        write_pdf_num(&mut out, self.domain[1], 4);
        let _ = write!(
            out,
            "] /Extend [{} {}] /Function {}",
            pdf_bool(self.extend.start),
            pdf_bool(self.extend.end),
            func.to_pdf_dict()
        );
        if self.anti_alias {
            out.push_str(" /AntiAlias true");
        }
        if let Some(bg) = &self.background {
            out.push_str(" /Background [");
            write_comp_vec(&mut out, bg);
            out.push(']');
        }
        if let Some(bb) = self.bbox {
            out.push_str(" /BBox [");
            write_coords(&mut out, &bb);
            out.push(']');
        }
        out.push_str(" >>");
        out
    }
}

/// PDF Type 3 Radial Shading specification (ISO 32000-1 §8.7.4.5.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RadialShadingSpec {
    pub x0: f64,
    pub y0: f64,
    pub r0: f64,
    pub x1: f64,
    pub y1: f64,
    pub r1: f64,
    pub domain: [f64; 2],
    pub stops: Vec<ShadingStop>,
    pub extend: ShadingExtend,
    pub color_space: ShadingColorSpace,
    pub anti_alias: bool,
    pub background: Option<Vec<f64>>,
    pub bbox: Option<[f64; 4]>,
}

impl RadialShadingSpec {
    pub fn rgb(
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
        stops: Vec<ShadingStop>,
    ) -> Self {
        Self {
            x0,
            y0,
            r0: r0.max(0.0),
            x1,
            y1,
            r1: r1.max(0.0),
            domain: [0.0, 1.0],
            stops,
            extend: ShadingExtend::BOTH,
            color_space: ShadingColorSpace::DeviceRGB,
            anti_alias: true,
            background: None,
            bbox: None,
        }
    }

    pub fn compile_function(&self) -> PdfColorFunction {
        PdfColorFunction::from_stops(&self.stops, self.color_space)
    }

    pub fn to_pdf_dict(&self) -> String {
        let func = self.compile_function();
        let mut out = String::with_capacity(256);
        let _ = write!(
            out,
            "<< /ShadingType 3 /ColorSpace /{} /Coords [",
            self.color_space.pdf_name()
        );
        write_coords(
            &mut out,
            &[
                self.x0,
                self.y0,
                self.r0.max(0.0),
                self.x1,
                self.y1,
                self.r1.max(0.0),
            ],
        );
        out.push_str("] /Domain [");
        write_pdf_num(&mut out, self.domain[0], 4);
        out.push(' ');
        write_pdf_num(&mut out, self.domain[1], 4);
        let _ = write!(
            out,
            "] /Extend [{} {}] /Function {}",
            pdf_bool(self.extend.start),
            pdf_bool(self.extend.end),
            func.to_pdf_dict()
        );
        if self.anti_alias {
            out.push_str(" /AntiAlias true");
        }
        if let Some(bg) = &self.background {
            out.push_str(" /Background [");
            write_comp_vec(&mut out, bg);
            out.push(']');
        }
        if let Some(bb) = self.bbox {
            out.push_str(" /BBox [");
            write_coords(&mut out, &bb);
            out.push(']');
        }
        out.push_str(" >>");
        out
    }
}

/// Unified PDF shading definition stored in [`ShadingRegistry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfShadingSpec {
    Axial(AxialShadingSpec),
    Radial(RadialShadingSpec),
}

impl PdfShadingSpec {
    pub fn to_pdf_dict(&self) -> String {
        match self {
            Self::Axial(s) => s.to_pdf_dict(),
            Self::Radial(s) => s.to_pdf_dict(),
        }
    }

    pub fn compile_function(&self) -> PdfColorFunction {
        match self {
            Self::Axial(s) => s.compile_function(),
            Self::Radial(s) => s.compile_function(),
        }
    }
}

/// Content-addressed deduplicating registry for PDF `/Shading` dictionaries (`/Sh1`, `/Sh2`, ...).
#[derive(Debug, Clone, Default)]
pub struct ShadingRegistry {
    dict_to_name: BTreeMap<String, String>,
    entries: Vec<(String, PdfShadingSpec, String)>,
    total_registrations: usize,
}

impl ShadingRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a shading spec and return its deduplicated resource name (e.g. `"Sh1"`).
    pub fn register(&mut self, spec: PdfShadingSpec) -> String {
        self.total_registrations += 1;
        let canonical = spec.to_pdf_dict();
        if let Some(existing) = self.dict_to_name.get(&canonical) {
            return existing.clone();
        }
        let name = format!("Sh{}", self.entries.len() + 1);
        self.dict_to_name.insert(canonical.clone(), name.clone());
        self.entries.push((name.clone(), spec, canonical));
        name
    }

    pub fn register_axial(&mut self, spec: AxialShadingSpec) -> String {
        self.register(PdfShadingSpec::Axial(spec))
    }

    pub fn register_radial(&mut self, spec: RadialShadingSpec) -> String {
        self.register(PdfShadingSpec::Radial(spec))
    }

    /// Convert a Paint IR [`PaintBrush::LinearGradient`] or [`PaintBrush::RadialGradient`]
    /// from top-down pixel coordinates into bottom-up PDF user-space points and register it.
    pub fn register_paint_brush(
        &mut self,
        brush: &PaintBrush,
        page_height_pt: f64,
        px_to_pt: f64,
    ) -> Option<String> {
        let to_pdf_y = |y_px: f64| page_height_pt - y_px * px_to_pt;
        match brush {
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                ..
            } => {
                let pdf_stops: Vec<ShadingStop> = stops
                    .iter()
                    .copied()
                    .map(ShadingStop::from_gradient_stop)
                    .collect();
                let spec = AxialShadingSpec::rgb(
                    x0 * px_to_pt,
                    to_pdf_y(*y0),
                    x1 * px_to_pt,
                    to_pdf_y(*y1),
                    pdf_stops,
                );
                Some(self.register_axial(spec))
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                ..
            } => {
                let pdf_stops: Vec<ShadingStop> = stops
                    .iter()
                    .copied()
                    .map(ShadingStop::from_gradient_stop)
                    .collect();
                let spec = RadialShadingSpec::rgb(
                    fx * px_to_pt,
                    to_pdf_y(*fy),
                    0.0,
                    cx * px_to_pt,
                    to_pdf_y(*cy),
                    (r * px_to_pt).max(0.0),
                    pdf_stops,
                );
                Some(self.register_radial(spec))
            }
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_registrations(&self) -> usize {
        self.total_registrations
    }

    pub fn dedup_hits(&self) -> usize {
        self.total_registrations.saturating_sub(self.entries.len())
    }

    pub fn get_dict(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(n, _, _)| n == name)
            .map(|(_, _, d)| d.as_str())
    }

    /// Emit all registered `/Shading` dictionaries into `writer` and return `(name -> obj_id)`.
    pub fn emit_all(&self, writer: &mut PdfObjectWriter) -> BTreeMap<String, u32> {
        let mut ids = BTreeMap::new();
        for (name, _, dict) in &self.entries {
            let obj_id = writer.alloc(dict.as_bytes().to_vec());
            ids.insert(name.clone(), obj_id);
        }
        ids
    }

    /// Format a `/Shading << /Sh1 10 0 R ... >>` resource dictionary fragment.
    pub fn format_resource_dict(ids: &BTreeMap<String, u32>) -> String {
        if ids.is_empty() {
            return String::new();
        }
        let mut out = String::from("/Shading <<");
        for (name, id) in ids {
            let _ = write!(out, " /{name} {id} 0 R");
        }
        out.push_str(" >>");
        out
    }
}

#[inline]
fn clamp01(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn quantize_unit(v: f64) -> i32 {
    (clamp01(v) * QUANT_10000).round() as i32
}

#[inline]
fn pdf_bool(v: bool) -> &'static str {
    if v { "true" } else { "false" }
}

fn write_comp_vec(out: &mut String, comps: &[f64]) {
    for (idx, &c) in comps.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        write_pdf_num(out, clamp01(c), 4);
    }
}

fn write_coords(out: &mut String, coords: &[f64]) {
    for (idx, &v) in coords.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        write_pdf_num(out, v, 3);
    }
}

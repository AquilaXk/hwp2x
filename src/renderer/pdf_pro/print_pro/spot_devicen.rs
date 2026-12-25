//! Print-Production Spot (`/Separation`), Multi-Ink `/DeviceN` (`NChannel`), `/OutputIntents`
//! ICC Profile Embedding, and Overprint / TrapNet Validation Engine.
//!
//! Pure-Rust, zero-`unsafe`, 100% deterministic and `wasm32`-safe implementation covering:
//! - ISO 32000-1 §8.6.6.4 `/Separation` spot color spaces (Pantone, KS Korean Standard, Metallic,
//!   Fluorescent, Spot Varnish, Opaque White Underprint, DieCut, and `/All` Registration plate)
//! - ISO 32000-1 §8.6.6.5 `/DeviceN` & PDF 1.6+ `/NChannel` multi-ink color spaces with
//!   `/Attributes << /Subtype /NChannel /Colorants ... /Process ... /MixingHints ... >>`
//! - ISO 32000-1 §7.10.3 Type 2 Exponential Interpolation tint-transform functions &
//!   ISO 32000-1 §7.10.5 Type 4 PostScript Calculator tint-transform compiler + clean-room
//!   PostScript Type 4 stack virtual machine ([`PsType4Vm`]) for exact numerical verification
//! - ISO 15930-7 (PDF/X-4) & ISO 19005 (PDF/A-2b/3b) `/OutputIntents` (`GTS_PDFX`, `GTS_PDFA1`,
//!   `ISO_PDFE1`) embedding validated ICC v2/v4 `/DestOutputProfile` streams integrated with
//!   [`crate::renderer::raster_2d::color_mgmt::icc_parser::IccProfile`]
//! - PDF/X Overprint (`/OP`, `/op`, `/OPM 1`) hazard analyzer & `/Trapped` / TrapNet metadata builder

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::crypto::md5;
use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::pdf_pro::cmyk::CmykColor;
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, pdf_escape_name, pdf_hex_string,
    pdf_text_string, zlib_compress,
};
use crate::renderer::raster_2d::color_mgmt::icc_parser::{
    IccColorSpace, IccHeader, IccProfile, IccProfileClass,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

// ============================================================================
// 1. Spot Ink & Separation Specifications (ISO 32000-1 §8.6.6.4)
// ============================================================================

/// Classification of a print-production spot colorant ink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SpotInkKind {
    /// Pantone Matching System (PMS) coated/uncoated spot ink.
    #[default]
    Pantone,
    /// Korean Industrial Standard (KS A 0062 / KS Standard Color) ink.
    KsStandard,
    /// Metallic ink (gold, silver, bronze — opaque / semi-opaque flake pigment).
    Metallic,
    /// Fluorescent / neon spot ink.
    Fluorescent,
    /// Spot gloss/matte/UV varnish or clear lacquer (always overprints, zero process fallback).
    Varnish,
    /// Opaque white underprint ink for dark/transparent substrates (always overprints).
    WhiteUnderprint,
    /// Non-printing technical plate (die-cut, crease, perforation, foil mask — overprints).
    DieCut,
    /// PDF `/All` registration colorant (applies equally to every press separation plate).
    RegistrationAll,
    /// User-defined custom spot ink.
    Custom,
}

impl SpotInkKind {
    /// Whether this ink class normally requires overprinting (`/OP true /op true`) on press.
    #[inline]
    pub const fn requires_overprint(self) -> bool {
        matches!(
            self,
            Self::Varnish | Self::WhiteUnderprint | Self::DieCut | Self::RegistrationAll
        )
    }

    /// Whether this ink represents a technical/non-process surface finish rather than colored ink.
    #[inline]
    pub const fn is_technical_or_finish(self) -> bool {
        matches!(self, Self::Varnish | Self::WhiteUnderprint | Self::DieCut)
    }

    /// Default physical ink solidity in `0.0..=1.0` for PDF 1.6 `/MixingHints /Solidities`.
    #[inline]
    pub const fn default_solidity(self) -> f64 {
        match self {
            Self::Varnish | Self::DieCut => 0.0,
            Self::WhiteUnderprint => 1.0,
            Self::Metallic => 0.92,
            Self::Fluorescent => 0.55,
            Self::RegistrationAll => 1.0,
            Self::Pantone | Self::KsStandard | Self::Custom => 0.65,
        }
    }
}

/// Alternate color space targeted by a `/Separation` or `/DeviceN` tint transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AlternateColorSpace {
    /// Standard 4-channel `/DeviceCMYK` (required for PDF/X-1a and standard CMYK PDF/X-4).
    #[default]
    DeviceCmyk,
    /// 3-channel `/DeviceRGB` (permitted in PDF/A and RGB-intent PDF/X-4).
    DeviceRgb,
    /// 3-channel CIE `[/Lab << /WhitePoint [0.9642 1.0 0.8249] /Range [-128 127 -128 127] >>]`
    /// (D50 illuminant, high-accuracy spot-color appearance).
    CieLabD50,
    /// 4-channel ICCBased CMYK color space referencing an embedded ICC profile stream object.
    IccBasedCmyk(u32),
}

impl AlternateColorSpace {
    /// Number of output color components produced by the tint transform function.
    #[inline]
    pub const fn output_channels(self) -> usize {
        match self {
            Self::DeviceCmyk | Self::IccBasedCmyk(_) => 4,
            Self::DeviceRgb | Self::CieLabD50 => 3,
        }
    }

    /// Format the PDF `/Range` array corresponding to this alternate color space.
    pub fn pdf_range_array(self) -> String {
        match self {
            Self::DeviceCmyk | Self::IccBasedCmyk(_) => "[0 1 0 1 0 1 0 1]".to_string(),
            Self::DeviceRgb => "[0 1 0 1 0 1]".to_string(),
            Self::CieLabD50 => "[0 100 -128 127 -128 127]".to_string(),
        }
    }

    /// Format the PDF alternate color space token/array expression.
    pub fn pdf_space_expr(self) -> String {
        match self {
            Self::DeviceCmyk => "/DeviceCMYK".to_string(),
            Self::DeviceRgb => "/DeviceRGB".to_string(),
            Self::CieLabD50 => {
                "[/Lab << /WhitePoint [0.9642 1 0.8249] /Range [-128 127 -128 127] >>]".to_string()
            }
            Self::IccBasedCmyk(icc_obj_id) => format!("[/ICCBased {icc_obj_id} 0 R]"),
        }
    }
}

/// PDF tint-transform function encoding strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TintTransformKind {
    /// ISO 32000-1 §7.10.3 Type 2 Exponential Interpolation (`/FunctionType 2`).
    /// Compact and exact for single-ink `/Separation` spaces with power-law tint gamma.
    #[default]
    ExponentialType2,
    /// ISO 32000-1 §7.10.5 Type 4 PostScript Calculator (`/FunctionType 4` stream `{ ... }`).
    /// Required for multi-ink `/DeviceN` spaces and custom dot-gain/subtractive curves.
    PostScriptType4,
}

/// Complete specification for a single print-production spot colorant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpotColorSpec {
    /// Exact PDF colorant name (e.g. `"PANTONE 485 C"`, `"KS R 101"`, `"Spot Varnish"`, `"All"`).
    pub name: String,
    /// Ink classification controlling mixing hints, solidity, and overprint checks.
    pub kind: SpotInkKind,
    /// Calibrated DeviceCMYK fallback color at 100% solid tint (`tint = 1.0`).
    pub alternate_cmyk: CmykColor,
    /// Optional CIE L*a*b* (D50) measurement `[L*, a*, b*]` at 100% solid tint (`L*` in `0..=100`).
    pub alternate_lab: Option<[f64; 3]>,
    /// Exponential tint response curve exponent `N` (default `1.0` = linear; `> 1.0` = dot gain).
    pub tint_gamma: f64,
    /// Physical ink solidity in `0.0..=1.0` for PDF 1.6 `/NChannel` `/MixingHints /Solidities`.
    pub solidity: f64,
    /// Midtone (50%) dot gain delta in `-0.25..=0.35` (e.g. `0.14` = 14% coated offset dot gain).
    pub midtone_dot_gain: f64,
    /// Preferred tint transform kind when compiled as a standalone `/Separation` space.
    pub transform_kind: TintTransformKind,
    /// Whether this spot ink should default to overprint (`/OP true /op true`).
    pub overprint_default: bool,
}

impl SpotColorSpec {
    /// Create a calibrated spot color specification with linear CMYK fallback.
    pub fn new(name: impl Into<String>, kind: SpotInkKind, alternate_cmyk: CmykColor) -> Self {
        Self {
            name: name.into(),
            kind,
            alternate_cmyk,
            alternate_lab: None,
            tint_gamma: 1.0,
            solidity: kind.default_solidity(),
            midtone_dot_gain: 0.0,
            transform_kind: TintTransformKind::ExponentialType2,
            overprint_default: kind.requires_overprint(),
        }
    }

    /// Attach a measured CIE D50 `L*a*b*` fallback triplet.
    pub fn with_lab(mut self, l: f64, a: f64, b: f64) -> Self {
        self.alternate_lab = Some([
            l.clamp(0.0, 100.0),
            a.clamp(-128.0, 127.0),
            b.clamp(-128.0, 127.0),
        ]);
        self
    }

    /// Configure non-linear exponential tint gamma (`N > 0.0`).
    pub fn with_tint_gamma(mut self, gamma: f64) -> Self {
        self.tint_gamma = if gamma.is_finite() && gamma > 0.01 {
            gamma.clamp(0.05, 10.0)
        } else {
            1.0
        };
        self
    }

    /// Configure coated/uncoated midtone dot gain (`0.0..=0.35`) and switch to Type 4 calculator.
    pub fn with_dot_gain(mut self, gain: f64) -> Self {
        self.midtone_dot_gain = gain.clamp(-0.25, 0.35);
        if self.midtone_dot_gain.abs() > 1e-6 {
            self.transform_kind = TintTransformKind::PostScriptType4;
        }
        self
    }

    /// Override preferred tint transform type.
    pub fn with_transform_kind(mut self, kind: TintTransformKind) -> Self {
        self.transform_kind = kind;
        self
    }

    /// Override overprint default.
    pub fn with_overprint(mut self, overprint: bool) -> Self {
        self.overprint_default = overprint;
        self
    }

    /// Built-in `/All` Registration colorant (100% on every press separation plate).
    pub fn registration_all() -> Self {
        Self::new("All", SpotInkKind::RegistrationAll, CmykColor::REGISTRATION).with_overprint(true)
    }

    /// Built-in Pantone 485 C (vivid red).
    pub fn pantone_485_c() -> Self {
        Self::new(
            "PANTONE 485 C",
            SpotInkKind::Pantone,
            CmykColor::new(0.0, 0.95, 1.0, 0.0),
        )
        .with_lab(47.0, 68.0, 56.0)
    }

    /// Built-in Pantone Reflex Blue C.
    pub fn pantone_reflex_blue_c() -> Self {
        Self::new(
            "PANTONE Reflex Blue C",
            SpotInkKind::Pantone,
            CmykColor::new(1.0, 0.89, 0.0, 0.0),
        )
        .with_lab(18.0, 29.0, -76.0)
    }

    /// Built-in Pantone Warm Gray 7 C.
    pub fn pantone_warm_gray_7_c() -> Self {
        Self::new(
            "PANTONE Warm Gray 7 C",
            SpotInkKind::Pantone,
            CmykColor::new(0.16, 0.23, 0.28, 0.35),
        )
        .with_lab(61.0, 3.0, 5.0)
    }

    /// Built-in Metallic Gold 871 C.
    pub fn metallic_gold_871_c() -> Self {
        Self::new(
            "PANTONE 871 C",
            SpotInkKind::Metallic,
            CmykColor::new(0.26, 0.36, 0.65, 0.28),
        )
        .with_lab(55.0, 4.0, 24.0)
    }

    /// Built-in Metallic Silver 877 C.
    pub fn metallic_silver_877_c() -> Self {
        Self::new(
            "PANTONE 877 C",
            SpotInkKind::Metallic,
            CmykColor::new(0.24, 0.17, 0.16, 0.29),
        )
        .with_lab(60.0, 0.0, -1.0)
    }

    /// Built-in Korean Standard KS Taegeuk Red (KS A 0062).
    pub fn ks_taegeuk_red() -> Self {
        Self::new(
            "KS Taegeuk Red",
            SpotInkKind::KsStandard,
            CmykColor::new(0.0, 0.92, 0.78, 0.12),
        )
        .with_lab(43.0, 61.0, 37.0)
    }

    /// Built-in Korean Standard KS Taegeuk Blue (KS A 0062).
    pub fn ks_taegeuk_blue() -> Self {
        Self::new(
            "KS Taegeuk Blue",
            SpotInkKind::KsStandard,
            CmykColor::new(1.0, 0.68, 0.0, 0.22),
        )
        .with_lab(27.0, 5.0, -49.0)
    }

    /// Built-in Spot Gloss UV Varnish (clear finish — preview tint in light cyan/yellow, overprints).
    pub fn spot_gloss_varnish() -> Self {
        Self::new(
            "Spot Gloss Varnish",
            SpotInkKind::Varnish,
            CmykColor::new(0.0, 0.0, 0.08, 0.0),
        )
        .with_overprint(true)
    }

    /// Built-in Opaque White Underprint plate (for metallic/dark/clear packaging substrates).
    pub fn white_underprint() -> Self {
        Self::new(
            "White Underprint",
            SpotInkKind::WhiteUnderprint,
            CmykColor::new(0.12, 0.0, 0.0, 0.0),
        )
        .with_overprint(true)
    }

    /// Built-in Technical DieCut crease/cut contour plate (magenta preview hairline, overprints).
    pub fn die_cut_plate() -> Self {
        Self::new(
            "DieCut",
            SpotInkKind::DieCut,
            CmykColor::new(0.0, 1.0, 0.0, 0.0),
        )
        .with_overprint(true)
    }

    /// Evaluate the exact expected DeviceCMYK alternate color for a given `tint` in `0.0..=1.0`.
    pub fn evaluate_cmyk(&self, tint: f64) -> CmykColor {
        let t = tint.clamp(0.0, 1.0);
        let eff = if self.midtone_dot_gain.abs() > 1e-9 {
            // Murray-Davies style parabolic dot gain: t_eff = t + 4*g*t*(1 - t)
            (t + 4.0 * self.midtone_dot_gain * t * (1.0 - t)).clamp(0.0, 1.0)
        } else if (self.tint_gamma - 1.0).abs() > 1e-9 {
            t.powf(self.tint_gamma).clamp(0.0, 1.0)
        } else {
            t
        };
        CmykColor::new(
            self.alternate_cmyk.c * eff,
            self.alternate_cmyk.m * eff,
            self.alternate_cmyk.y * eff,
            self.alternate_cmyk.k * eff,
        )
    }

    /// Evaluate the exact expected CIE D50 L*a*b* alternate color for `tint` in `0.0..=1.0`.
    pub fn evaluate_lab(&self, tint: f64) -> [f64; 3] {
        let t = tint.clamp(0.0, 1.0).powf(self.tint_gamma);
        let target = self.alternate_lab.unwrap_or_else(|| {
            // Approximate Lab from CMYK when no explicit Lab measurement is given.
            let rgb = self.alternate_cmyk.to_rgb_approx();
            let r = f64::from(rgb.r) / 255.0;
            let g = f64::from(rgb.g) / 255.0;
            let b = f64::from(rgb.b) / 255.0;
            let l = (0.2126 * r + 0.7152 * g + 0.0722 * b) * 100.0;
            let a = (r - g) * 80.0;
            let b_ch = (g - b) * 80.0;
            [l, a, b_ch]
        });
        // Paper white at tint=0 is [100.0, 0.0, 0.0].
        [
            100.0 + (target[0] - 100.0) * t,
            target[1] * t,
            target[2] * t,
        ]
    }
}

/// Curated lookup library of calibrated Pantone, KS, Metallic, Varnish, and Technical spot inks.
#[derive(Debug, Clone)]
pub struct SpotColorLibrary {
    entries: BTreeMap<String, SpotColorSpec>,
}

impl Default for SpotColorLibrary {
    fn default() -> Self {
        Self::standard_prepress()
    }
}

impl SpotColorLibrary {
    /// Construct the default prepress library pre-populated with Pantone, KS, Metallic,
    /// Varnish, White Underprint, DieCut, and `/All` Registration plates.
    pub fn standard_prepress() -> Self {
        let mut lib = Self {
            entries: BTreeMap::new(),
        };
        for spec in [
            SpotColorSpec::registration_all(),
            SpotColorSpec::pantone_485_c(),
            SpotColorSpec::pantone_reflex_blue_c(),
            SpotColorSpec::pantone_warm_gray_7_c(),
            SpotColorSpec::metallic_gold_871_c(),
            SpotColorSpec::metallic_silver_877_c(),
            SpotColorSpec::ks_taegeuk_red(),
            SpotColorSpec::ks_taegeuk_blue(),
            SpotColorSpec::spot_gloss_varnish(),
            SpotColorSpec::white_underprint(),
            SpotColorSpec::die_cut_plate(),
        ] {
            lib.register(spec);
        }
        lib
    }

    /// Insert or replace a spot colorant in the library.
    pub fn register(&mut self, spec: SpotColorSpec) {
        self.entries.insert(spec.name.clone(), spec);
    }

    /// Look up a spot colorant by exact name.
    pub fn get(&self, name: &str) -> Option<&SpotColorSpec> {
        self.entries.get(name)
    }

    /// Number of registered spot colorants.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the library is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate over all registered spot colorants in deterministic sorted order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &SpotColorSpec)> {
        self.entries.iter()
    }
}

// ============================================================================
// 2. Multi-Ink DeviceN & NChannel Specifications (ISO 32000-1 §8.6.6.5)
// ============================================================================

/// Subtype of a `/DeviceN` color space attributes dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DeviceNSubtype {
    /// Classic PDF 1.3 `/DeviceN` without `/NChannel` mixing hints.
    DeviceN,
    /// PDF 1.6+ `/NChannel` with full `/Colorants`, `/Process`, and `/MixingHints`.
    #[default]
    NChannel,
}

impl DeviceNSubtype {
    #[inline]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::DeviceN => "DeviceN",
            Self::NChannel => "NChannel",
        }
    }
}

/// Specification for a multi-ink `/DeviceN` or `/NChannel` PDF color space
/// (e.g., Duotone, Hexachrome, CMYK + Pantone Spot + Metallic + Varnish + White Underprint).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceNSpec {
    /// Resource identifier stem (e.g. `"CS_DN_CMYK_Gold"`).
    pub resource_name: String,
    /// Ordered list of colorants (1..=16 channels). Process names (`Cyan`, `Magenta`,
    /// `Yellow`, `Black`) may be combined with custom spot inks.
    pub colorants: Vec<SpotColorSpec>,
    /// Alternate color space (typically `/DeviceCMYK` for PDF/X-4).
    pub alternate_space: AlternateColorSpace,
    /// `/DeviceN` or PDF 1.6+ `/NChannel`.
    pub subtype: DeviceNSubtype,
    /// Whether to emit `/Attributes` dictionary (mandatory for `/NChannel`).
    pub emit_attributes: bool,
    /// Whether to include `/Process << /ColorSpace /DeviceCMYK /Components [...] >>` in `/Attributes`
    /// when process CMYK plates are present in `colorants`.
    pub emit_process_dict: bool,
    /// Optional explicit press printing order (ink names from substrate up to topcoat).
    /// Defaults to `WhiteUnderprint` first, then process CMYK, then spots, then `Varnish`/`DieCut`.
    pub printing_order: Vec<String>,
}

impl DeviceNSpec {
    /// Construct a new `/NChannel` DeviceN color space targeting `/DeviceCMYK`.
    pub fn new(resource_name: impl Into<String>, colorants: Vec<SpotColorSpec>) -> Self {
        Self {
            resource_name: resource_name.into(),
            colorants,
            alternate_space: AlternateColorSpace::DeviceCmyk,
            subtype: DeviceNSubtype::NChannel,
            emit_attributes: true,
            emit_process_dict: true,
            printing_order: Vec::new(),
        }
    }

    /// Convenience preset: 5-ink CMYK + single Pantone/Metallic spot ink.
    pub fn cmyk_plus_spot(resource_name: impl Into<String>, spot: SpotColorSpec) -> Self {
        let colorants = vec![
            SpotColorSpec::new("Cyan", SpotInkKind::Custom, CmykColor::CYAN),
            SpotColorSpec::new("Magenta", SpotInkKind::Custom, CmykColor::MAGENTA),
            SpotColorSpec::new("Yellow", SpotInkKind::Custom, CmykColor::YELLOW),
            SpotColorSpec::new("Black", SpotInkKind::Custom, CmykColor::BLACK),
            spot,
        ];
        Self::new(resource_name, colorants)
    }

    /// Convenience preset: 6-ink Packaging (White Underprint + CMYK + Spot Gloss Varnish).
    pub fn packaging_white_cmyk_varnish(resource_name: impl Into<String>) -> Self {
        let colorants = vec![
            SpotColorSpec::white_underprint(),
            SpotColorSpec::new("Cyan", SpotInkKind::Custom, CmykColor::CYAN),
            SpotColorSpec::new("Magenta", SpotInkKind::Custom, CmykColor::MAGENTA),
            SpotColorSpec::new("Yellow", SpotInkKind::Custom, CmykColor::YELLOW),
            SpotColorSpec::new("Black", SpotInkKind::Custom, CmykColor::BLACK),
            SpotColorSpec::spot_gloss_varnish(),
        ];
        Self::new(resource_name, colorants)
    }

    /// Compute deterministic press printing order (substrate → underprint → process → spot → varnish).
    pub fn resolved_printing_order(&self) -> Vec<String> {
        if !self.printing_order.is_empty() {
            return self.printing_order.clone();
        }
        let mut keyed: Vec<(u8, usize, String)> = self
            .colorants
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let rank = match c.kind {
                    SpotInkKind::WhiteUnderprint => 0,
                    _ if is_process_cmyk_name(&c.name) => 1,
                    SpotInkKind::Pantone | SpotInkKind::KsStandard | SpotInkKind::Custom => 2,
                    SpotInkKind::Metallic | SpotInkKind::Fluorescent => 3,
                    SpotInkKind::Varnish => 4,
                    SpotInkKind::DieCut | SpotInkKind::RegistrationAll => 5,
                };
                (rank, idx, c.name.clone())
            })
            .collect();
        keyed.sort_by_key(|(rank, idx, _)| (*rank, *idx));
        keyed.into_iter().map(|(_, _, name)| name).collect()
    }

    /// Evaluate the exact subtractive Neugebauer-style CMYK alternate mix for an array of ink tints.
    ///
    /// For each process channel `ch ∈ {C, M, Y, K}`:
    /// `out_ch = 1.0 - ∏_i (1.0 - clamp(tint_i, 0, 1) * ink_i.ch)`
    /// This guarantees:
    /// - All-zero tints map to exact paper white `(0, 0, 0, 0)`
    /// - Single active ink at tint `t` maps to exact `t * ink_i.cmyk`
    /// - Multiple overlapping inks combine smoothly in `[0, 1]` without hard-clipping artifacts.
    pub fn evaluate_subtractive_cmyk(&self, tints: &[f64]) -> CmykColor {
        let mut rem_c = 1.0_f64;
        let mut rem_m = 1.0_f64;
        let mut rem_y = 1.0_f64;
        let mut rem_k = 1.0_f64;
        for (ink, &raw_t) in self.colorants.iter().zip(tints.iter()) {
            let t = raw_t.clamp(0.0, 1.0);
            rem_c *= 1.0 - t * ink.alternate_cmyk.c;
            rem_m *= 1.0 - t * ink.alternate_cmyk.m;
            rem_y *= 1.0 - t * ink.alternate_cmyk.y;
            rem_k *= 1.0 - t * ink.alternate_cmyk.k;
        }
        CmykColor::new(1.0 - rem_c, 1.0 - rem_m, 1.0 - rem_y, 1.0 - rem_k)
    }
}

fn is_process_cmyk_name(name: &str) -> bool {
    matches!(name, "Cyan" | "Magenta" | "Yellow" | "Black")
}

// ============================================================================
// 3. PostScript Type 4 Calculator Compiler & Stack VM (ISO 32000-1 §7.10.5)
// ============================================================================

/// Error returned when compiling or evaluating a PDF Type 4 PostScript calculator function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PsCalcError {
    SyntaxError(String),
    StackUnderflow {
        op: String,
        needed: usize,
        available: usize,
    },
    StackOverflow(usize),
    DivisionByZero,
    UnsupportedOperator(String),
    InvalidOperand(String),
}

impl std::fmt::Display for PsCalcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SyntaxError(msg) => write!(f, "PostScript Type 4 syntax error: {msg}"),
            Self::StackUnderflow {
                op,
                needed,
                available,
            } => write!(
                f,
                "PostScript Type 4 stack underflow on '{op}': needed {needed}, got {available}"
            ),
            Self::StackOverflow(max) => {
                write!(f, "PostScript Type 4 stack overflow (limit {max})")
            }
            Self::DivisionByZero => write!(f, "PostScript Type 4 division by zero"),
            Self::UnsupportedOperator(op) => {
                write!(f, "PostScript Type 4 unsupported operator '{op}'")
            }
            Self::InvalidOperand(msg) => write!(f, "PostScript Type 4 invalid operand: {msg}"),
        }
    }
}

impl std::error::Error for PsCalcError {}

/// Single token inside a parsed ISO 32000-1 §7.10.5 Type 4 PostScript calculator function.
#[derive(Debug, Clone, PartialEq)]
enum PsToken {
    Number(f64),
    Bool(bool),
    Op(String),
    Proc(Vec<PsToken>),
}

/// Clean-room ISO 32000-1 §7.10.5 PostScript Type 4 Calculator Virtual Machine.
///
/// Supports the complete PDF Type 4 operator subset (Table 42):
/// - Arithmetic: `abs`, `add`, `atan`, `ceiling`, `cos`, `cvi`, `cvr`, `div`, `exp`, `floor`,
///   `idiv`, `ln`, `log`, `mod`, `mul`, `neg`, `round`, `sin`, `sqrt`, `sub`, `truncate`
/// - Relational / bitwise / boolean: `and`, `bitshift`, `eq`, `false`, `ge`, `gt`, `le`, `lt`,
///   `ne`, `not`, `or`, `true`, `xor`
/// - Conditional: `if`, `ifelse`
/// - Stack: `copy`, `dup`, `exch`, `index`, `pop`, `roll`
/// - Convenience guards: clamps output values to `range` if provided.
#[derive(Debug, Clone)]
pub struct PsType4Vm {
    max_stack: usize,
    max_steps: usize,
}

impl Default for PsType4Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl PsType4Vm {
    /// Create a bounded deterministic Type 4 PostScript VM (stack cap 256, step cap 65_536).
    pub const fn new() -> Self {
        Self {
            max_stack: 256,
            max_steps: 65_536,
        }
    }

    /// Evaluate a Type 4 PostScript calculator program `{ ... }` on `inputs`, returning the
    /// final operand stack as `Vec<f64>` (optionally clamped to paired `[min_i, max_i]` `range`).
    pub fn evaluate(
        &self,
        program: &str,
        inputs: &[f64],
        range: Option<&[(f64, f64)]>,
    ) -> std::result::Result<Vec<f64>, PsCalcError> {
        let tokens = parse_ps_program(program)?;
        let mut stack: Vec<PsVal> = Vec::with_capacity(inputs.len() + 16);
        for &v in inputs {
            stack.push(PsVal::Num(v));
        }
        let mut steps = 0usize;
        self.exec_tokens(&tokens, &mut stack, &mut steps)?;

        let mut out = Vec::with_capacity(stack.len());
        for (idx, val) in stack.into_iter().enumerate() {
            let mut num = match val {
                PsVal::Num(n) => n,
                PsVal::Bool(b) => {
                    if b {
                        1.0
                    } else {
                        0.0
                    }
                }
                PsVal::Proc(_) => {
                    return Err(PsCalcError::InvalidOperand(
                        "unexecuted procedure left on stack".to_string(),
                    ));
                }
            };
            if let Some(ranges) = range
                && let Some(&(lo, hi)) = ranges.get(idx)
            {
                num = num.clamp(lo, hi);
            }
            out.push(num);
        }
        Ok(out)
    }

    fn exec_tokens(
        &self,
        tokens: &[PsToken],
        stack: &mut Vec<PsVal>,
        steps: &mut usize,
    ) -> std::result::Result<(), PsCalcError> {
        for tok in tokens {
            *steps += 1;
            if *steps > self.max_steps {
                return Err(PsCalcError::SyntaxError(
                    "execution step limit exceeded".to_string(),
                ));
            }
            match tok {
                PsToken::Number(n) => self.push(stack, PsVal::Num(*n))?,
                PsToken::Bool(b) => self.push(stack, PsVal::Bool(*b))?,
                PsToken::Proc(body) => self.push(stack, PsVal::Proc(body.clone()))?,
                PsToken::Op(op) => self.exec_op(op, stack, steps)?,
            }
        }
        Ok(())
    }

    fn push(&self, stack: &mut Vec<PsVal>, v: PsVal) -> std::result::Result<(), PsCalcError> {
        if stack.len() >= self.max_stack {
            return Err(PsCalcError::StackOverflow(self.max_stack));
        }
        stack.push(v);
        Ok(())
    }

    fn pop_num(&self, stack: &mut Vec<PsVal>, op: &str) -> std::result::Result<f64, PsCalcError> {
        match stack.pop() {
            Some(PsVal::Num(n)) => Ok(n),
            Some(_) => Err(PsCalcError::InvalidOperand(format!(
                "'{op}' expected numeric operand"
            ))),
            None => Err(PsCalcError::StackUnderflow {
                op: op.to_string(),
                needed: 1,
                available: 0,
            }),
        }
    }

    fn pop_bool(&self, stack: &mut Vec<PsVal>, op: &str) -> std::result::Result<bool, PsCalcError> {
        match stack.pop() {
            Some(PsVal::Bool(b)) => Ok(b),
            Some(PsVal::Num(n)) => Ok(n != 0.0),
            Some(_) => Err(PsCalcError::InvalidOperand(format!(
                "'{op}' expected boolean operand"
            ))),
            None => Err(PsCalcError::StackUnderflow {
                op: op.to_string(),
                needed: 1,
                available: 0,
            }),
        }
    }

    fn pop_proc(
        &self,
        stack: &mut Vec<PsVal>,
        op: &str,
    ) -> std::result::Result<Vec<PsToken>, PsCalcError> {
        match stack.pop() {
            Some(PsVal::Proc(p)) => Ok(p),
            Some(_) => Err(PsCalcError::InvalidOperand(format!(
                "'{op}' expected procedure operand"
            ))),
            None => Err(PsCalcError::StackUnderflow {
                op: op.to_string(),
                needed: 1,
                available: 0,
            }),
        }
    }

    fn exec_op(
        &self,
        op: &str,
        stack: &mut Vec<PsVal>,
        steps: &mut usize,
    ) -> std::result::Result<(), PsCalcError> {
        match op {
            // Arithmetic
            "add" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a + b))
            }
            "sub" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a - b))
            }
            "mul" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a * b))
            }
            "div" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                if b == 0.0 {
                    return Err(PsCalcError::DivisionByZero);
                }
                self.push(stack, PsVal::Num(a / b))
            }
            "idiv" => {
                let b = self.pop_num(stack, op)? as i64;
                let a = self.pop_num(stack, op)? as i64;
                if b == 0 {
                    return Err(PsCalcError::DivisionByZero);
                }
                self.push(stack, PsVal::Num((a / b) as f64))
            }
            "mod" => {
                let b = self.pop_num(stack, op)? as i64;
                let a = self.pop_num(stack, op)? as i64;
                if b == 0 {
                    return Err(PsCalcError::DivisionByZero);
                }
                self.push(stack, PsVal::Num((a % b) as f64))
            }
            "neg" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(-a))
            }
            "abs" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a.abs()))
            }
            "ceiling" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a.ceil()))
            }
            "floor" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a.floor()))
            }
            "round" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num((a + 0.5).floor()))
            }
            "truncate" | "cvi" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a.trunc()))
            }
            "cvr" => {
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(a))
            }
            "sqrt" => {
                let a = self.pop_num(stack, op)?;
                if a < 0.0 {
                    return Err(PsCalcError::InvalidOperand("sqrt of negative".to_string()));
                }
                self.push(stack, PsVal::Num(a.sqrt()))
            }
            "exp" => {
                let exponent = self.pop_num(stack, op)?;
                let base = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(base.powf(exponent)))
            }
            "ln" => {
                let a = self.pop_num(stack, op)?;
                if a <= 0.0 {
                    return Err(PsCalcError::InvalidOperand(
                        "ln of non-positive".to_string(),
                    ));
                }
                self.push(stack, PsVal::Num(a.ln()))
            }
            "log" => {
                let a = self.pop_num(stack, op)?;
                if a <= 0.0 {
                    return Err(PsCalcError::InvalidOperand(
                        "log of non-positive".to_string(),
                    ));
                }
                self.push(stack, PsVal::Num(a.log10()))
            }
            "sin" => {
                let deg = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(deg.to_radians().sin()))
            }
            "cos" => {
                let deg = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Num(deg.to_radians().cos()))
            }
            "atan" => {
                let den = self.pop_num(stack, op)?;
                let num = self.pop_num(stack, op)?;
                let mut deg = num.atan2(den).to_degrees();
                if deg < 0.0 {
                    deg += 360.0;
                }
                self.push(stack, PsVal::Num(deg))
            }
            // Relational & boolean
            "eq" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Bool((a - b).abs() <= 1e-12))
            }
            "ne" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Bool((a - b).abs() > 1e-12))
            }
            "gt" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Bool(a > b))
            }
            "ge" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Bool(a >= b))
            }
            "lt" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Bool(a < b))
            }
            "le" => {
                let b = self.pop_num(stack, op)?;
                let a = self.pop_num(stack, op)?;
                self.push(stack, PsVal::Bool(a <= b))
            }
            "and" => {
                let b = self.pop_bool(stack, op)?;
                let a = self.pop_bool(stack, op)?;
                self.push(stack, PsVal::Bool(a && b))
            }
            "or" => {
                let b = self.pop_bool(stack, op)?;
                let a = self.pop_bool(stack, op)?;
                self.push(stack, PsVal::Bool(a || b))
            }
            "xor" => {
                let b = self.pop_bool(stack, op)?;
                let a = self.pop_bool(stack, op)?;
                self.push(stack, PsVal::Bool(a ^ b))
            }
            "not" => {
                let a = self.pop_bool(stack, op)?;
                self.push(stack, PsVal::Bool(!a))
            }
            "bitshift" => {
                let shift = self.pop_num(stack, op)? as i32;
                let int1 = self.pop_num(stack, op)? as i64 as u32;
                let res = if shift >= 0 {
                    int1.checked_shl(shift as u32).unwrap_or(0)
                } else {
                    int1.checked_shr(shift.unsigned_abs()).unwrap_or(0)
                };
                self.push(stack, PsVal::Num(f64::from(res as i32)))
            }
            // Control flow
            "if" => {
                let proc_body = self.pop_proc(stack, op)?;
                let cond = self.pop_bool(stack, op)?;
                if cond {
                    self.exec_tokens(&proc_body, stack, steps)?;
                }
                Ok(())
            }
            "ifelse" => {
                let false_proc = self.pop_proc(stack, op)?;
                let true_proc = self.pop_proc(stack, op)?;
                let cond = self.pop_bool(stack, op)?;
                if cond {
                    self.exec_tokens(&true_proc, stack, steps)?;
                } else {
                    self.exec_tokens(&false_proc, stack, steps)?;
                }
                Ok(())
            }
            // Stack manipulation
            "pop" => {
                if stack.pop().is_none() {
                    return Err(PsCalcError::StackUnderflow {
                        op: op.to_string(),
                        needed: 1,
                        available: 0,
                    });
                }
                Ok(())
            }
            "dup" => {
                let top = stack
                    .last()
                    .cloned()
                    .ok_or_else(|| PsCalcError::StackUnderflow {
                        op: op.to_string(),
                        needed: 1,
                        available: 0,
                    })?;
                self.push(stack, top)
            }
            "exch" => {
                let len = stack.len();
                if len < 2 {
                    return Err(PsCalcError::StackUnderflow {
                        op: op.to_string(),
                        needed: 2,
                        available: len,
                    });
                }
                stack.swap(len - 2, len - 1);
                Ok(())
            }
            "index" => {
                let n = self.pop_num(stack, op)?;
                if n < 0.0 || !n.is_finite() {
                    return Err(PsCalcError::InvalidOperand("negative index".to_string()));
                }
                let idx = n as usize;
                let len = stack.len();
                if idx >= len {
                    return Err(PsCalcError::StackUnderflow {
                        op: op.to_string(),
                        needed: idx + 1,
                        available: len,
                    });
                }
                let val = stack[len - 1 - idx].clone();
                self.push(stack, val)
            }
            "copy" => {
                let n = self.pop_num(stack, op)?;
                if n < 0.0 || !n.is_finite() {
                    return Err(PsCalcError::InvalidOperand(
                        "negative copy count".to_string(),
                    ));
                }
                let count = n as usize;
                let len = stack.len();
                if count > len {
                    return Err(PsCalcError::StackUnderflow {
                        op: op.to_string(),
                        needed: count,
                        available: len,
                    });
                }
                let start = len - count;
                let slice = stack[start..].to_vec();
                for v in slice {
                    self.push(stack, v)?;
                }
                Ok(())
            }
            "roll" => {
                let j = self.pop_num(stack, op)? as i64;
                let n_raw = self.pop_num(stack, op)?;
                if n_raw < 0.0 || !n_raw.is_finite() {
                    return Err(PsCalcError::InvalidOperand(
                        "negative roll count".to_string(),
                    ));
                }
                let n = n_raw as usize;
                let len = stack.len();
                if n > len {
                    return Err(PsCalcError::StackUnderflow {
                        op: op.to_string(),
                        needed: n,
                        available: len,
                    });
                }
                if n > 1 {
                    let shift = j.rem_euclid(n as i64) as usize;
                    let tail = &mut stack[len - n..];
                    tail.rotate_right(shift);
                }
                Ok(())
            }
            other => Err(PsCalcError::UnsupportedOperator(other.to_string())),
        }
    }
}

#[derive(Debug, Clone)]
enum PsVal {
    Num(f64),
    Bool(bool),
    Proc(Vec<PsToken>),
}

fn parse_ps_program(src: &str) -> std::result::Result<Vec<PsToken>, PsCalcError> {
    let trimmed = src.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return Err(PsCalcError::SyntaxError(
            "Type 4 calculator program must be enclosed in '{ ... }'".to_string(),
        ));
    }
    let bytes = trimmed.as_bytes();
    let mut pos = 1usize; // skip outer '{'
    let end = bytes.len() - 1; // exclude outer '}'
    parse_ps_block(bytes, &mut pos, end, false)
}

fn parse_ps_block(
    bytes: &[u8],
    pos: &mut usize,
    limit: usize,
    expect_close_brace: bool,
) -> std::result::Result<Vec<PsToken>, PsCalcError> {
    let mut out = Vec::new();
    while *pos < limit {
        // Skip whitespace and PostScript `%` comments.
        while *pos < limit {
            let b = bytes[*pos];
            if b.is_ascii_whitespace() {
                *pos += 1;
            } else if b == b'%' {
                while *pos < limit && bytes[*pos] != b'\n' && bytes[*pos] != b'\r' {
                    *pos += 1;
                }
            } else {
                break;
            }
        }
        if *pos >= limit {
            break;
        }
        let b = bytes[*pos];
        if b == b'{' {
            *pos += 1;
            let proc_tokens = parse_ps_block(bytes, pos, limit, true)?;
            out.push(PsToken::Proc(proc_tokens));
        } else if b == b'}' {
            if expect_close_brace {
                *pos += 1;
                return Ok(out);
            }
            return Err(PsCalcError::SyntaxError("unexpected '}'".to_string()));
        } else {
            let start = *pos;
            while *pos < limit
                && !bytes[*pos].is_ascii_whitespace()
                && bytes[*pos] != b'{'
                && bytes[*pos] != b'}'
                && bytes[*pos] != b'%'
            {
                *pos += 1;
            }
            let word = std::str::from_utf8(&bytes[start..*pos])
                .map_err(|_| PsCalcError::SyntaxError("non-UTF8 token".to_string()))?;
            if word == "true" {
                out.push(PsToken::Bool(true));
            } else if word == "false" {
                out.push(PsToken::Bool(false));
            } else if let Ok(num) = word.parse::<f64>() {
                out.push(PsToken::Number(num));
            } else {
                out.push(PsToken::Op(word.to_string()));
            }
        }
    }
    if expect_close_brace {
        return Err(PsCalcError::SyntaxError(
            "unterminated '{' procedure".to_string(),
        ));
    }
    Ok(out)
}

/// Compile a Type 4 PostScript calculator function `{ ... }` for a single-ink `/Separation`
/// colorant targeting `/DeviceCMYK` (supporting optional Murray-Davies midtone dot gain or gamma).
pub fn compile_separation_type4_ps(spec: &SpotColorSpec) -> String {
    let mut ps = String::with_capacity(256);
    ps.push_str("{ ");
    // Input stack: [t]
    if spec.midtone_dot_gain.abs() > 1e-9 {
        // Compute t_eff = t + 4*g*t*(1 - t), clamped to [0, 1]
        // Stack: t -> t dup 1 exch sub mul (4*g) mul add
        ps.push_str("dup dup 1 exch sub mul ");
        write_ps_f4(&mut ps, 4.0 * spec.midtone_dot_gain);
        ps.push_str(" mul add ");
        // Clamp to [0, 1] using valid ISO 32000-1 Table 42 ops:
        // dup 0 lt { pop 0 } if dup 1 gt { pop 1 } if
        ps.push_str("dup 0 lt { pop 0 } if dup 1 gt { pop 1 } if ");
    } else if (spec.tint_gamma - 1.0).abs() > 1e-9 {
        write_ps_f4(&mut ps, spec.tint_gamma);
        ps.push_str(" exp ");
    }

    // Stack: [t_eff] -> produce [C M Y K]
    // dup c mul exch dup m mul exch dup y mul exch k mul
    let c = spec.alternate_cmyk;
    ps.push_str("dup ");
    write_ps_f4(&mut ps, c.c);
    ps.push_str(" mul exch dup ");
    write_ps_f4(&mut ps, c.m);
    ps.push_str(" mul exch dup ");
    write_ps_f4(&mut ps, c.y);
    ps.push_str(" mul exch ");
    write_ps_f4(&mut ps, c.k);
    ps.push_str(" mul }");
    ps
}

/// Compile a Type 4 PostScript calculator function `{ ... }` for a multi-ink `/DeviceN` space
/// targeting `/DeviceCMYK` using exact subtractive ink mixing:
/// `out_ch = 1 - ∏_{i=0..N-1} (1 - t_i * ink_i.ch)` for each `ch ∈ {C, M, Y, K}`.
///
/// Uses strictly ISO 32000-1 Table 42 PostScript operators (`index`, `mul`, `sub`, `pop`, `roll`)
/// so every compliant PDF RIP and our [`PsType4Vm`] evaluate it identically.
pub fn compile_devicen_type4_ps(spec: &DeviceNSpec) -> Result<String> {
    let n = spec.colorants.len();
    if n == 0 || n > 16 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "DeviceN colorant count must be in 1..=16, got {n}"
        )));
    }
    let mut ps = String::with_capacity(128 + n * 96);
    ps.push_str("{ ");

    // Initial stack has N input tints: [t_0, t_1, ..., t_{N-1}] (t_{N-1} is at index 0).
    // We compute each of the 4 output channels (C, M, Y, K) in turn, pushing them on top of
    // the N inputs. After channel k (0..4) is pushed, stack depth is N + k + 1.
    // To access t_i when `pushed` values sit above the N inputs:
    //   index = (N - 1 - i) + pushed
    for ch_idx in 0..4usize {
        // Push initial remaining reflectance `1.0` for this channel.
        ps.push_str("1 ");
        // Now `ch_idx + 1` values sit above the N input tints (previous outputs + accumulator).
        let above_inputs = ch_idx + 1;
        for (ink_idx, ink) in spec.colorants.iter().enumerate() {
            let weight = match ch_idx {
                0 => ink.alternate_cmyk.c,
                1 => ink.alternate_cmyk.m,
                2 => ink.alternate_cmyk.y,
                _ => ink.alternate_cmyk.k,
            };
            if weight <= 1e-9 {
                continue;
            }
            let stack_idx = (n - 1 - ink_idx) + above_inputs;
            let _ = write!(ps, "{stack_idx} index ");
            if (weight - 1.0).abs() > 1e-9 {
                write_ps_f4(&mut ps, weight);
                ps.push_str(" mul ");
            }
            // Stack: [..., acc, t_i * w] -> 1 exch sub mul -> [..., acc * (1 - t_i * w)]
            ps.push_str("1 exch sub mul ");
        }
        // Convert remaining reflectance to ink coverage: `1 exch sub`
        ps.push_str("1 exch sub ");
    }

    // Stack now has: [t_0, ..., t_{N-1}, C, M, Y, K] (total N + 4 items).
    // Roll the 4 outputs to the bottom (`N+4 4 roll`) and pop all N original inputs!
    let _ = write!(ps, "{} 4 roll ", n + 4);
    for _ in 0..n {
        ps.push_str("pop ");
    }
    ps.push('}');
    Ok(ps)
}

fn write_ps_f4(out: &mut String, val: f64) {
    let clamped = if val.is_finite() { val } else { 0.0 };
    let s = format!("{clamped:.4}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        out.push('0');
    } else {
        out.push_str(trimmed);
    }
}

// ============================================================================
// 4. Spot & DeviceN PDF Object Compiler
// ============================================================================

/// Result of compiling a `/Separation` or `/DeviceN` color space into a [`PdfObjectWriter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledColorSpace {
    /// Resource dictionary key name (without leading `/`, e.g. `"CS_Spot_0"`).
    pub resource_name: String,
    /// Indirect object ID of the color space array (`[/Separation ...]` or `[/DeviceN ...]`).
    pub color_space_obj_id: u32,
    /// Indirect object ID of the tint-transform function (Type 2 dict or Type 4 stream).
    pub tint_function_obj_id: u32,
    /// Optional indirect object ID of `/DeviceN` `/Attributes` dictionary.
    pub attributes_obj_id: Option<u32>,
    /// Component `/Separation` indirect object IDs emitted inside `/Attributes /Colorants`.
    pub component_separation_ids: BTreeMap<String, u32>,
    /// Exact PostScript Type 4 source if a Type 4 tint transform was emitted.
    pub type4_postscript_source: Option<String>,
    /// Colorant names included in this color space.
    pub colorant_names: Vec<String>,
}

/// Emit a PDF Type 2 Exponential Interpolation tint-transform function object (ISO 32000-1 §7.10.3)
/// for a single-ink `/Separation` colorant.
pub fn emit_separation_type2_function(
    writer: &mut PdfObjectWriter,
    spec: &SpotColorSpec,
    alternate: AlternateColorSpace,
) -> u32 {
    let mut dict = String::with_capacity(160);
    dict.push_str("<< /FunctionType 2 /Domain [0 1] ");
    match alternate {
        AlternateColorSpace::DeviceCmyk | AlternateColorSpace::IccBasedCmyk(_) => {
            let c = spec.alternate_cmyk;
            dict.push_str("/Range [0 1 0 1 0 1 0 1] /C0 [0 0 0 0] /C1 [");
            write_f3(&mut dict, c.c);
            dict.push(' ');
            write_f3(&mut dict, c.m);
            dict.push(' ');
            write_f3(&mut dict, c.y);
            dict.push(' ');
            write_f3(&mut dict, c.k);
            dict.push_str("] /N ");
            write_f3(&mut dict, spec.tint_gamma);
        }
        AlternateColorSpace::DeviceRgb => {
            let rgb = spec.alternate_cmyk.to_rgb_approx();
            dict.push_str("/Range [0 1 0 1 0 1] /C0 [1 1 1] /C1 [");
            write_f3(&mut dict, f64::from(rgb.r) / 255.0);
            dict.push(' ');
            write_f3(&mut dict, f64::from(rgb.g) / 255.0);
            dict.push(' ');
            write_f3(&mut dict, f64::from(rgb.b) / 255.0);
            dict.push_str("] /N ");
            write_f3(&mut dict, spec.tint_gamma);
        }
        AlternateColorSpace::CieLabD50 => {
            let lab = spec.evaluate_lab(1.0);
            dict.push_str("/Range [0 100 -128 127 -128 127] /C0 [100 0 0] /C1 [");
            write_f2(&mut dict, lab[0]);
            dict.push(' ');
            write_f2(&mut dict, lab[1]);
            dict.push(' ');
            write_f2(&mut dict, lab[2]);
            dict.push_str("] /N ");
            write_f3(&mut dict, spec.tint_gamma);
        }
    }
    dict.push_str(" >>");
    writer.alloc(dict.into_bytes())
}

/// Emit a PDF Type 4 PostScript Calculator tint-transform stream object (ISO 32000-1 §7.10.5).
pub fn emit_type4_ps_function(
    writer: &mut PdfObjectWriter,
    input_channels: usize,
    alternate: AlternateColorSpace,
    ps_source: &str,
    compress: bool,
) -> u32 {
    let mut domain = String::with_capacity(input_channels * 4 + 2);
    domain.push('[');
    for i in 0..input_channels {
        if i > 0 {
            domain.push(' ');
        }
        domain.push_str("0 1");
    }
    domain.push(']');

    let range = alternate.pdf_range_array();
    let raw = ps_source.as_bytes();
    let (stream_data, filter_part) = if compress {
        (zlib_compress(raw), " /Filter /FlateDecode")
    } else {
        (raw.to_vec(), "")
    };
    let dict = format!(
        "<< /FunctionType 4 /Domain {domain} /Range {range} /Length {}{filter_part} >>",
        stream_data.len()
    );
    writer.alloc(build_stream_object(&dict, &stream_data))
}

/// Compile a standalone `/Separation` spot color space into `writer`.
pub fn compile_separation_color_space(
    writer: &mut PdfObjectWriter,
    resource_name: impl Into<String>,
    spec: &SpotColorSpec,
    alternate: AlternateColorSpace,
    compress_streams: bool,
) -> CompiledColorSpace {
    let (fn_id, ps_src) = match spec.transform_kind {
        TintTransformKind::ExponentialType2 => (
            emit_separation_type2_function(writer, spec, alternate),
            None,
        ),
        TintTransformKind::PostScriptType4 => {
            let ps = compile_separation_type4_ps(spec);
            let id = emit_type4_ps_function(writer, 1, alternate, &ps, compress_streams);
            (id, Some(ps))
        }
    };

    let escaped_name = pdf_escape_name(&spec.name);
    let alt_expr = alternate.pdf_space_expr();
    let cs_body = format!("[/Separation /{escaped_name} {alt_expr} {fn_id} 0 R]");
    let cs_id = writer.alloc(cs_body.into_bytes());

    CompiledColorSpace {
        resource_name: resource_name.into(),
        color_space_obj_id: cs_id,
        tint_function_obj_id: fn_id,
        attributes_obj_id: None,
        component_separation_ids: BTreeMap::new(),
        type4_postscript_source: ps_src,
        colorant_names: vec![spec.name.clone()],
    }
}

/// Compile a multi-ink `/DeviceN` or `/NChannel` color space into `writer`, including:
/// - Type 4 PostScript calculator tint transform stream
/// - Optional `/Attributes` dictionary with `/Subtype /NChannel`, component `/Colorants`
///   (`/Separation` references for each non-process spot ink), `/Process` dictionary, and
///   `/MixingHints << /Solidities ... /PrintingOrder [...] /DotGain ... >>`.
pub fn compile_devicen_color_space(
    writer: &mut PdfObjectWriter,
    spec: &DeviceNSpec,
    compress_streams: bool,
) -> Result<CompiledColorSpace> {
    if spec.colorants.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "DeviceN color space requires at least 1 colorant".to_string(),
        ));
    }

    let ps_source = compile_devicen_type4_ps(spec)?;
    let fn_id = emit_type4_ps_function(
        writer,
        spec.colorants.len(),
        spec.alternate_space,
        &ps_source,
        compress_streams,
    );

    let mut component_sep_ids = BTreeMap::new();
    let attributes_obj_id = if spec.emit_attributes || spec.subtype == DeviceNSubtype::NChannel {
        // Emit individual /Separation spaces for each non-process colorant (required for /Colorants).
        for ink in &spec.colorants {
            if !is_process_cmyk_name(&ink.name) {
                let compiled = compile_separation_color_space(
                    writer,
                    format!("Sep_{}", ink.name),
                    ink,
                    spec.alternate_space,
                    compress_streams,
                );
                component_sep_ids.insert(ink.name.clone(), compiled.color_space_obj_id);
            }
        }

        let mut attr = String::with_capacity(512);
        let _ = write!(attr, "<< /Subtype /{}", spec.subtype.pdf_name());

        // /Colorants dictionary
        if !component_sep_ids.is_empty() {
            attr.push_str(" /Colorants <<");
            for (name, sep_id) in &component_sep_ids {
                let _ = write!(attr, " /{} {sep_id} 0 R", pdf_escape_name(name));
            }
            attr.push_str(" >>");
        }

        // /Process dictionary (if any process CMYK components are present)
        if spec.emit_process_dict {
            let process_comps: Vec<&str> = spec
                .colorants
                .iter()
                .map(|c| c.name.as_str())
                .filter(|n| is_process_cmyk_name(n))
                .collect();
            if !process_comps.is_empty() {
                attr.push_str(" /Process << /ColorSpace /DeviceCMYK /Components [");
                for (i, comp) in process_comps.iter().enumerate() {
                    if i > 0 {
                        attr.push(' ');
                    }
                    let _ = write!(attr, "/{}", pdf_escape_name(comp));
                }
                attr.push_str("] >>");
            }
        }

        // /MixingHints (/Solidities & /PrintingOrder) for NChannel
        if spec.subtype == DeviceNSubtype::NChannel {
            attr.push_str(" /MixingHints << /Solidities <<");
            for ink in &spec.colorants {
                if !is_process_cmyk_name(&ink.name) {
                    let _ = write!(attr, " /{} ", pdf_escape_name(&ink.name));
                    write_f3(&mut attr, ink.solidity.clamp(0.0, 1.0));
                }
            }
            attr.push_str(" >> /PrintingOrder [");
            let order = spec.resolved_printing_order();
            for (i, name) in order.iter().enumerate() {
                if i > 0 {
                    attr.push(' ');
                }
                let _ = write!(attr, "/{}", pdf_escape_name(name));
            }
            attr.push_str("] >>");
        }

        attr.push_str(" >>");
        Some(writer.alloc(attr.into_bytes()))
    } else {
        None
    };

    // Build [/DeviceN [/Name1 /Name2 ...] AlternateSpace TintTransformObj AttributesObj?]
    let mut cs = String::with_capacity(256);
    cs.push_str("[/DeviceN [");
    for (i, ink) in spec.colorants.iter().enumerate() {
        if i > 0 {
            cs.push(' ');
        }
        let _ = write!(cs, "/{}", pdf_escape_name(&ink.name));
    }
    let _ = write!(
        cs,
        "] {} {fn_id} 0 R",
        spec.alternate_space.pdf_space_expr()
    );
    if let Some(attr_id) = attributes_obj_id {
        let _ = write!(cs, " {attr_id} 0 R");
    }
    cs.push(']');
    let cs_id = writer.alloc(cs.into_bytes());

    Ok(CompiledColorSpace {
        resource_name: spec.resource_name.clone(),
        color_space_obj_id: cs_id,
        tint_function_obj_id: fn_id,
        attributes_obj_id,
        component_separation_ids: component_sep_ids,
        type4_postscript_source: Some(ps_source),
        colorant_names: spec.colorants.iter().map(|c| c.name.clone()).collect(),
    })
}

// ============================================================================
// 5. OutputIntents & ICC Profile Embedding (PDF/X-4 & PDF/A-2b/3b)
// ============================================================================

/// PDF `/OutputIntent` subtype (`/S`) per ISO 32000-1 Table 368.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OutputIntentSubtype {
    /// Print production output intent (ISO 15930 PDF/X-1a, PDF/X-3, PDF/X-4).
    #[default]
    GtsPdfX,
    /// Archival output intent (ISO 19005 PDF/A-1, PDF/A-2, PDF/A-3).
    GtsPdfA1,
    /// Engineering output intent (ISO 24517 PDF/E-1).
    IsoPdfE1,
}

impl OutputIntentSubtype {
    #[inline]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::GtsPdfX => "GTS_PDFX",
            Self::GtsPdfA1 => "GTS_PDFA1",
            Self::IsoPdfE1 => "ISO_PDFE1",
        }
    }
}

/// Standard ICC Registry characterization presets for `/OutputConditionIdentifier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OutputConditionPreset {
    /// ISO 12647-2 Coated Sheetfed Offset (Europe/Global) — `FOGRA39`.
    #[default]
    Fogra39Coated,
    /// ISO 12647-2:2013 Coated Premium — `FOGRA51` (PSO Coated v3).
    Fogra51CoatedV3,
    /// North American Web Offset Coated — `CGATS TR 001` (SWOP v2).
    SwopV2,
    /// North American Sheetfed Coated — `CGATS TR 006` (GRACoL 2006).
    Gracol2006,
    /// Japan Color 2001 Coated — `JC200103`.
    JapanColor2001Coated,
    /// IEC 61966-2.1 sRGB Display / Archival — `sRGB IEC61966-2.1`.
    SrgbIec61966,
    /// Custom user-defined output condition.
    Custom,
}

impl OutputConditionPreset {
    /// ICC Characterization Registry identifier string.
    pub const fn identifier(self) -> &'static str {
        match self {
            Self::Fogra39Coated => "FOGRA39",
            Self::Fogra51CoatedV3 => "FOGRA51",
            Self::SwopV2 => "CGATS TR 001",
            Self::Gracol2006 => "CGATS TR 006",
            Self::JapanColor2001Coated => "JC200103",
            Self::SrgbIec61966 => "sRGB IEC61966-2.1",
            Self::Custom => "Custom",
        }
    }

    /// Human-readable `/OutputCondition` description.
    pub const fn condition_description(self) -> &'static str {
        match self {
            Self::Fogra39Coated => "ISO Coated v2 (ECI) / ISO 12647-2:2004",
            Self::Fogra51CoatedV3 => "PSO Coated v3 (FOGRA51) / ISO 12647-2:2013",
            Self::SwopV2 => "U.S. Web Coated (SWOP) v2 / CGATS TR 001",
            Self::Gracol2006 => "GRACoL 2006 Coated #1 / CGATS TR 006",
            Self::JapanColor2001Coated => "Japan Color 2001 Coated / ISO 12647-2",
            Self::SrgbIec61966 => "sRGB IEC61966-2.1 (Display / PDF/A Archival)",
            Self::Custom => "Custom Output Characterization",
        }
    }

    /// Registry URL string (`/RegistryName`).
    pub const fn registry_name(self) -> &'static str {
        match self {
            Self::SrgbIec61966 => "http://www.iec.ch",
            _ => "http://www.color.org",
        }
    }

    /// Expected ICC data color space for this characterization preset.
    pub const fn expected_color_space(self) -> IccColorSpace {
        match self {
            Self::SrgbIec61966 => IccColorSpace::Rgb,
            _ => IccColorSpace::Cmyk,
        }
    }

    /// Build the matching clean-room [`IccProfile`] from `raster_2d::color_mgmt::icc_parser`.
    pub fn build_builtin_icc_profile(self) -> IccProfile {
        match self {
            Self::SrgbIec61966 => IccProfile::srgb(),
            _ => IccProfile::fogra39_cmyk(),
        }
    }
}

/// Complete specification for a PDF `/OutputIntent` dictionary + embedded ICC stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputIntentSpec {
    pub subtype: OutputIntentSubtype,
    pub preset: OutputConditionPreset,
    pub output_condition_identifier: String,
    pub output_condition: String,
    pub registry_name: String,
    pub info: String,
    /// Optional raw ICC profile bytes; when `None`, the preset's built-in clean-room
    /// [`IccProfile`] is serialized automatically.
    pub custom_icc_bytes: Option<Vec<u8>>,
    /// Whether to Flate-compress the `/DestOutputProfile` ICC stream.
    pub compress_profile: bool,
}

impl OutputIntentSpec {
    /// Construct a standard PDF/X-4 CMYK FOGRA39 OutputIntent.
    pub fn pdfx4_fogra39() -> Self {
        Self::from_preset(
            OutputIntentSubtype::GtsPdfX,
            OutputConditionPreset::Fogra39Coated,
        )
    }

    /// Construct a standard PDF/A-2b/3b sRGB OutputIntent.
    pub fn pdfa_srgb() -> Self {
        Self::from_preset(
            OutputIntentSubtype::GtsPdfA1,
            OutputConditionPreset::SrgbIec61966,
        )
    }

    /// Construct an OutputIntent from a standard preset and subtype.
    pub fn from_preset(subtype: OutputIntentSubtype, preset: OutputConditionPreset) -> Self {
        Self {
            subtype,
            preset,
            output_condition_identifier: preset.identifier().to_string(),
            output_condition: preset.condition_description().to_string(),
            registry_name: preset.registry_name().to_string(),
            info: preset.condition_description().to_string(),
            custom_icc_bytes: None,
            compress_profile: true,
        }
    }

    /// Attach explicit ICC binary bytes (e.g. from an external or serialized [`IccProfile`]).
    pub fn with_icc_bytes(mut self, bytes: Vec<u8>) -> Self {
        self.custom_icc_bytes = Some(bytes);
        self
    }

    /// Resolve raw ICC profile bytes (either custom or built-in preset).
    pub fn resolve_icc_bytes(&self) -> Vec<u8> {
        if let Some(bytes) = &self.custom_icc_bytes {
            return bytes.clone();
        }
        self.preset.build_builtin_icc_profile().to_bytes()
    }
}

/// Validation result and emitted object IDs for an embedded `/OutputIntent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputIntentEmission {
    /// Indirect object ID of the `/OutputIntent` dictionary.
    pub output_intent_obj_id: u32,
    /// Indirect object ID of the `/DestOutputProfile` ICC stream.
    pub icc_profile_obj_id: u32,
    /// Channel count `/N` written to the ICC stream dictionary (1, 3, or 4).
    pub channel_count: usize,
    /// ICC major.minor version parsed from the profile header.
    pub icc_version: (u8, u8),
    /// ICC data color space signature parsed from header.
    pub data_color_space: IccColorSpace,
    /// ICC profile class parsed from header.
    pub profile_class: IccProfileClass,
    /// Uncompressed ICC profile byte length.
    pub raw_icc_len: usize,
    /// Stored stream byte length (after optional Flate compression).
    pub stored_icc_len: usize,
    /// MD5 digest of uncompressed ICC bytes.
    pub icc_md5: [u8; 16],
    /// Non-fatal compliance warnings detected during ICC validation.
    pub warnings: Vec<String>,
}

/// Validate ICC profile bytes against PDF/X and PDF/A `/OutputIntent` rules using [`IccProfile::parse`].
pub fn validate_output_intent_icc(
    spec: &OutputIntentSpec,
    icc_bytes: &[u8],
) -> Result<(IccHeader, Vec<String>)> {
    let profile = IccProfile::parse(icc_bytes)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid OutputIntent ICC profile: {e}")))?;
    let hdr = profile.header;
    let mut warnings = Vec::new();

    let n = hdr.data_color_space.channel_count();
    if !matches!(n, 1 | 3 | 4) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "OutputIntent ICC color space must have 1, 3, or 4 channels, got {n}"
        )));
    }

    if spec.preset != OutputConditionPreset::Custom
        && hdr.data_color_space != spec.preset.expected_color_space()
    {
        warnings.push(format!(
            "ICC color space {:?} does not match preset {:?} expected space {:?}",
            hdr.data_color_space,
            spec.preset,
            spec.preset.expected_color_space()
        ));
    }

    if spec.subtype == OutputIntentSubtype::GtsPdfX
        && hdr.data_color_space != IccColorSpace::Cmyk
        && hdr.data_color_space != IccColorSpace::Gray
        && hdr.data_color_space != IccColorSpace::Rgb
    {
        warnings.push(format!(
            "PDF/X OutputIntent uses unusual data color space {:?}",
            hdr.data_color_space
        ));
    }

    // PDF/X-4 (ISO 15930-7) allows ICC up to v4.2/v4.3; PDF/A-1 only allows v2 (<= 2.4).
    if hdr.version_major > 4 {
        warnings.push(format!(
            "ICC version {}.{} exceeds ISO 15076-1 v4 supported by PDF/X-4 and PDF/A-2",
            hdr.version_major, hdr.version_minor
        ));
    }

    if spec.subtype == OutputIntentSubtype::GtsPdfX && hdr.profile_class != IccProfileClass::Output
    {
        warnings.push(format!(
            "PDF/X GTS_PDFX OutputIntent normally expects Output ('prtr') profile class, found {:?}",
            hdr.profile_class
        ));
    }

    if spec.output_condition_identifier.trim().is_empty() {
        warnings.push("OutputConditionIdentifier is empty (required by ISO 15930-7)".to_string());
    }

    Ok((hdr, warnings))
}

/// Validate and emit `/DestOutputProfile` ICC stream + `/OutputIntent` dictionary into `writer`.
pub fn emit_output_intent(
    writer: &mut PdfObjectWriter,
    spec: &OutputIntentSpec,
) -> Result<OutputIntentEmission> {
    let raw_icc = spec.resolve_icc_bytes();
    let (hdr, warnings) = validate_output_intent_icc(spec, &raw_icc)?;
    let n = hdr.data_color_space.channel_count();
    let alternate_name = match n {
        1 => "/DeviceGray",
        3 => "/DeviceRGB",
        _ => "/DeviceCMYK",
    };
    let digest = md5(&raw_icc);

    let (stored_bytes, filter_clause) = if spec.compress_profile {
        (zlib_compress(&raw_icc), " /Filter /FlateDecode")
    } else {
        (raw_icc.clone(), "")
    };

    let icc_dict = format!(
        "<< /N {n} /Alternate {alternate_name} /Length {}{filter_clause} >>",
        stored_bytes.len()
    );
    let icc_obj_id = writer.alloc(build_stream_object(&icc_dict, &stored_bytes));

    let oi_dict = format!(
        "<< /Type /OutputIntent /S /{} /OutputConditionIdentifier {} /OutputCondition {} /RegistryName {} /Info {} /DestOutputProfile {icc_obj_id} 0 R >>",
        spec.subtype.pdf_name(),
        pdf_text_string(&spec.output_condition_identifier),
        pdf_text_string(&spec.output_condition),
        pdf_text_string(&spec.registry_name),
        pdf_text_string(&spec.info),
    );
    let oi_obj_id = writer.alloc(oi_dict.into_bytes());

    Ok(OutputIntentEmission {
        output_intent_obj_id: oi_obj_id,
        icc_profile_obj_id: icc_obj_id,
        channel_count: n,
        icc_version: (hdr.version_major, hdr.version_minor),
        data_color_space: hdr.data_color_space,
        profile_class: hdr.profile_class,
        raw_icc_len: raw_icc.len(),
        stored_icc_len: stored_bytes.len(),
        icc_md5: digest,
        warnings,
    })
}

// ============================================================================
// 6. Overprint (/OP, /op, /OPM) & TrapNet Metadata Validator
// ============================================================================

/// Graphics-state overprint settings corresponding to PDF `/ExtGState` keys `/OP`, `/op`, `/OPM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct OverprintState {
    /// Stroking overprint (`/OP`).
    pub stroke_overprint: bool,
    /// Non-stroking (fill) overprint (`/op`).
    pub fill_overprint: bool,
    /// Overprint mode (`/OPM`): `0` = standard opaque zero-component knockout,
    /// `1` = nonzero overprint mode (Illustrator OPM 1 — 0% CMYK components do not erase underlying plates).
    pub overprint_mode: u8,
}

impl OverprintState {
    /// Knockout on both stroke and fill (`OP false, op false, OPM 0`).
    pub const KNOCKOUT: Self = Self {
        stroke_overprint: false,
        fill_overprint: false,
        overprint_mode: 0,
    };

    /// Standard press overprint with nonzero overprint mode (`OP true, op true, OPM 1`).
    pub const OVERPRINT_OPM1: Self = Self {
        stroke_overprint: true,
        fill_overprint: true,
        overprint_mode: 1,
    };

    /// Pure-K black text overprint (`OP false, op true, OPM 1`).
    pub const BLACK_TEXT_FILL_OVERPRINT: Self = Self {
        stroke_overprint: false,
        fill_overprint: true,
        overprint_mode: 1,
    };

    /// Emit a PDF `/ExtGState` indirect object for this overprint configuration.
    pub fn emit_ext_gstate(&self, writer: &mut PdfObjectWriter) -> u32 {
        let op_upper = if self.stroke_overprint {
            "true"
        } else {
            "false"
        };
        let op_lower = if self.fill_overprint { "true" } else { "false" };
        let opm = if self.overprint_mode > 0 { 1 } else { 0 };
        let dict = format!("<< /Type /ExtGState /OP {op_upper} /op {op_lower} /OPM {opm} >>");
        writer.alloc(dict.into_bytes())
    }
}

/// PDF `/Trapped` document info / XMP status (ISO 15930-7 requires `/True` or `/False`, never `/Unknown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TrapNetStatus {
    /// Document has already been trapped.
    True,
    /// Document has not been trapped (explicitly declared for press RIP trapping).
    #[default]
    False,
    /// Trapping state unknown — FORBIDDEN in PDF/X-1a and PDF/X-4!
    Unknown,
}

impl TrapNetStatus {
    #[inline]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::True => "True",
            Self::False => "False",
            Self::Unknown => "Unknown",
        }
    }

    #[inline]
    pub const fn xmp_value(self) -> &'static str {
        match self {
            Self::True => "True",
            Self::False => "False",
            Self::Unknown => "Unknown",
        }
    }

    #[inline]
    pub const fn is_pdfx_valid(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

/// TrapNet & PDF/X trapping parameter configuration (ISO 32000-1 §14.11.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrapNetConfig {
    /// Document-level `/Trapped` status (`/True` or `/False` required by PDF/X).
    pub trapped: TrapNetStatus,
    /// Normal trap width in points (typical offset: `0.144`–`0.25` pt).
    pub trap_width_pt: f64,
    /// Black trap width in points (typical offset: `0.288`–`0.5` pt).
    pub black_width_pt: f64,
    /// Color step threshold triggering trapping (`0.05..=0.5`, default `0.10` = 10%).
    pub step_limit: f64,
    /// Sliding trap density ratio limit (`0.5..=1.0`, default `0.70`).
    pub sliding_trap_limit: f64,
    /// Trap color scaling factor (`0.5..=1.0`, default `1.0`).
    pub trap_color_scaling: f64,
    /// Whether to emit an explicit `/TrapNet` annotation dictionary on trapped pages.
    pub emit_trapnet_annot: bool,
}

impl Default for TrapNetConfig {
    fn default() -> Self {
        Self {
            trapped: TrapNetStatus::False,
            trap_width_pt: 0.25,
            black_width_pt: 0.50,
            step_limit: 0.10,
            sliding_trap_limit: 0.70,
            trap_color_scaling: 1.0,
            emit_trapnet_annot: false,
        }
    }
}

impl TrapNetConfig {
    /// Emit a PDF `/Annot /Subtype /TrapNet` dictionary object when `trapped == True`.
    pub fn emit_trapnet_annotation(
        &self,
        writer: &mut PdfObjectWriter,
        media_box: [f64; 4],
        version_checksum: &[u8; 16],
    ) -> u32 {
        let mut s = String::with_capacity(256);
        s.push_str("<< /Type /Annot /Subtype /TrapNet /Rect [");
        write_f2(&mut s, media_box[0]);
        s.push(' ');
        write_f2(&mut s, media_box[1]);
        s.push(' ');
        write_f2(&mut s, media_box[2]);
        s.push(' ');
        write_f2(&mut s, media_box[3]);
        s.push_str("] /F 68 /LastModified ");
        s.push_str(&pdf_escape_literal("D:20260101000000Z"));
        let _ = write!(s, " /Version [{}]", pdf_hex_string(version_checksum));
        s.push_str(" /AnnotStates [] >>");
        writer.alloc(s.into_bytes())
    }
}

/// Severity of an overprint / TrapNet validation finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OverprintSeverity {
    Error,
    Warning,
}

/// Specific press hazard or PDF/X violation found during overprint & TrapNet validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverprintViolation {
    pub code: String,
    pub severity: OverprintSeverity,
    pub message: String,
}

/// A single painted color usage record passed to [`OverprintValidator::validate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaintedColorUsage {
    /// Logical label or page/object description.
    pub label: String,
    /// Whether this operation is a stroke (`true`) or fill (`false`).
    pub is_stroke: bool,
    /// Active overprint state for this draw operation.
    pub overprint: OverprintState,
    /// Color space category (`DeviceCMYK`, `DeviceRGB`, `DeviceGray`, `Separation`, `DeviceN`).
    pub color_space_kind: String,
    /// Optional CMYK values when painted in `DeviceCMYK`.
    pub cmyk: Option<CmykColor>,
    /// Optional spot color kind when painted in `Separation` or `DeviceN`.
    pub spot_kind: Option<SpotInkKind>,
    /// Optional transparency fill/stroke alpha (`ca`/`CA`, default `1.0`).
    pub alpha: f64,
}

/// Validation report produced by [`OverprintValidator`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverprintValidationReport {
    pub passed: bool,
    pub checked_usages: usize,
    pub violations: Vec<OverprintViolation>,
}

/// Validates PDF/X Overprint (`/OP`, `/op`, `/OPM 1`), white-overprint press hazards,
/// spot varnish/diecut overprint rules, and TrapNet metadata compliance.
#[derive(Debug, Clone)]
pub struct OverprintValidator {
    /// Enforce PDF/X-1a/4 strict `/Trapped` requirement (must be `/True` or `/False`, never `/Unknown`).
    pub require_explicit_trapped: bool,
    /// Disallow transparency (`alpha < 1.0`, as required by PDF/X-1a:2001).
    pub forbid_transparency: bool,
    /// Flag white (`C=0 M=0 Y=0 K=0`) painted with overprint enabled (vanishes on press!).
    pub forbid_white_overprint: bool,
    /// Flag technical/varnish/white-underprint plates painted with knockout (`overprint == false`).
    pub require_technical_spot_overprint: bool,
}

impl Default for OverprintValidator {
    fn default() -> Self {
        Self::pdfx4()
    }
}

impl OverprintValidator {
    /// Preset ruleset for PDF/X-4 (ISO 15930-7): allows live transparency, enforces explicit
    /// `/Trapped`, checks white-overprint and OPM=1 misuse.
    pub const fn pdfx4() -> Self {
        Self {
            require_explicit_trapped: true,
            forbid_transparency: false,
            forbid_white_overprint: true,
            require_technical_spot_overprint: true,
        }
    }

    /// Preset ruleset for PDF/X-1a:2001 (ISO 15930-1): forbids live transparency and RGB.
    pub const fn pdfx1a() -> Self {
        Self {
            require_explicit_trapped: true,
            forbid_transparency: true,
            forbid_white_overprint: true,
            require_technical_spot_overprint: true,
        }
    }

    /// Validate a set of painted color usages together with the document's [`TrapNetConfig`].
    pub fn validate(
        &self,
        usages: &[PaintedColorUsage],
        trapnet: &TrapNetConfig,
    ) -> OverprintValidationReport {
        let mut violations = Vec::new();

        // 1. TrapNet /Trapped validation
        if self.require_explicit_trapped && !trapnet.trapped.is_pdfx_valid() {
            violations.push(OverprintViolation {
                code: "PDFX-TRAP-001".to_string(),
                severity: OverprintSeverity::Error,
                message: "PDF/X requires /Trapped to be /True or /False; /Unknown is forbidden"
                    .to_string(),
            });
        }
        if trapnet.trap_width_pt < 0.0 || !trapnet.trap_width_pt.is_finite() {
            violations.push(OverprintViolation {
                code: "PDFX-TRAP-002".to_string(),
                severity: OverprintSeverity::Error,
                message: format!("Invalid trap_width_pt: {}", trapnet.trap_width_pt),
            });
        }
        if !(0.01..=1.0).contains(&trapnet.step_limit) {
            violations.push(OverprintViolation {
                code: "PDFX-TRAP-003".to_string(),
                severity: OverprintSeverity::Warning,
                message: format!(
                    "TrapNet step_limit {} outside recommended 0.01..=1.0 range",
                    trapnet.step_limit
                ),
            });
        }

        // 2. Per-draw-operation overprint checks
        for usage in usages {
            let active_op = if usage.is_stroke {
                usage.overprint.stroke_overprint
            } else {
                usage.overprint.fill_overprint
            };

            if usage.overprint.overprint_mode > 1 {
                violations.push(OverprintViolation {
                    code: "PDFX-OP-001".to_string(),
                    severity: OverprintSeverity::Error,
                    message: format!(
                        "'{}': invalid /OPM value {} (ISO 32000-1 allows only 0 or 1)",
                        usage.label, usage.overprint.overprint_mode
                    ),
                });
            }

            // OPM=1 with non-CMYK color space is ignored or causes unpredictable RIP behavior.
            if active_op
                && usage.overprint.overprint_mode == 1
                && usage.color_space_kind != "DeviceCMYK"
                && usage.color_space_kind != "DeviceN"
                && usage.color_space_kind != "Separation"
            {
                violations.push(OverprintViolation {
                    code: "PDFX-OP-002".to_string(),
                    severity: OverprintSeverity::Warning,
                    message: format!(
                        "'{}': /OPM 1 has no effect on {} color space (applies to DeviceCMYK/DeviceN)",
                        usage.label, usage.color_space_kind
                    ),
                });
            }

            // White CMYK (0,0,0,0) with overprint ON becomes invisible on press!
            if self.forbid_white_overprint
                && active_op
                && let Some(cmyk) = usage.cmyk
                && cmyk.c <= 1e-6
                && cmyk.m <= 1e-6
                && cmyk.y <= 1e-6
                && cmyk.k <= 1e-6
            {
                violations.push(OverprintViolation {
                    code: "PDFX-OP-003".to_string(),
                    severity: OverprintSeverity::Error,
                    message: format!(
                        "'{}': white DeviceCMYK (0,0,0,0) painted with overprint enabled will disappear on press",
                        usage.label
                    ),
                });
            }

            // Technical / Varnish / WhiteUnderprint / DieCut / All plates must overprint!
            if self.require_technical_spot_overprint
                && let Some(spot_kind) = usage.spot_kind
                && spot_kind.requires_overprint()
                && !active_op
            {
                violations.push(OverprintViolation {
                    code: "PDFX-OP-004".to_string(),
                    severity: OverprintSeverity::Error,
                    message: format!(
                        "'{}': {:?} plate must enable overprint (/OP or /op true) so it does not knock out underlying artwork",
                        usage.label, spot_kind
                    ),
                });
            }

            // Transparency forbidden in PDF/X-1a
            if self.forbid_transparency && usage.alpha < 0.999_999 {
                violations.push(OverprintViolation {
                    code: "PDFX-TR-001".to_string(),
                    severity: OverprintSeverity::Error,
                    message: format!(
                        "'{}': live transparency alpha={:.3} is forbidden in PDF/X-1a:2001",
                        usage.label, usage.alpha
                    ),
                });
            }
        }

        let has_error = violations
            .iter()
            .any(|v| v.severity == OverprintSeverity::Error);
        OverprintValidationReport {
            passed: !has_error,
            checked_usages: usages.len(),
            violations,
        }
    }

    /// Scan a raw PDF content stream and its ExtGState overprint table to detect press hazards
    /// (white overprint `0 0 0 0 k` / `0 0 0 0 K` while `OP`/`op` is active, or missing `OPM`).
    pub fn scan_content_stream(
        &self,
        stream: &[u8],
        ext_gstates: &BTreeMap<String, OverprintState>,
        trapnet: &TrapNetConfig,
    ) -> OverprintValidationReport {
        let text = String::from_utf8_lossy(stream);
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let mut state_stack: Vec<OverprintState> = Vec::new();
        let mut cur_op = OverprintState::KNOCKOUT;
        let mut cur_fill_cs = "DeviceGray".to_string();
        let mut cur_stroke_cs = "DeviceGray".to_string();
        let mut usages = Vec::new();
        let mut operands: Vec<&str> = Vec::new();
        let mut op_index = 0usize;

        for tok in tokens {
            match tok {
                "q" => {
                    state_stack.push(cur_op);
                    operands.clear();
                }
                "Q" => {
                    if let Some(prev) = state_stack.pop() {
                        cur_op = prev;
                    }
                    operands.clear();
                }
                "gs" => {
                    if let Some(name) = operands.last().and_then(|s| s.strip_prefix('/'))
                        && let Some(&gs_op) = ext_gstates.get(name)
                    {
                        cur_op = gs_op;
                    }
                    operands.clear();
                }
                "cs" => {
                    if let Some(name) = operands.last().and_then(|s| s.strip_prefix('/')) {
                        cur_fill_cs = name.to_string();
                    }
                    operands.clear();
                }
                "CS" => {
                    if let Some(name) = operands.last().and_then(|s| s.strip_prefix('/')) {
                        cur_stroke_cs = name.to_string();
                    }
                    operands.clear();
                }
                "k" | "K" => {
                    if operands.len() >= 4 {
                        let n = operands.len();
                        let c = operands[n - 4].parse::<f64>().unwrap_or(0.0);
                        let m = operands[n - 3].parse::<f64>().unwrap_or(0.0);
                        let y = operands[n - 2].parse::<f64>().unwrap_or(0.0);
                        let k = operands[n - 1].parse::<f64>().unwrap_or(0.0);
                        let is_stroke = tok == "K";
                        if is_stroke {
                            cur_stroke_cs = "DeviceCMYK".to_string();
                        } else {
                            cur_fill_cs = "DeviceCMYK".to_string();
                        }
                        op_index += 1;
                        usages.push(PaintedColorUsage {
                            label: format!("stream_op_{op_index}({tok})"),
                            is_stroke,
                            overprint: cur_op,
                            color_space_kind: "DeviceCMYK".to_string(),
                            cmyk: Some(CmykColor::new(c, m, y, k)),
                            spot_kind: None,
                            alpha: 1.0,
                        });
                    }
                    operands.clear();
                }
                "rg" | "RG" => {
                    let is_stroke = tok == "RG";
                    if is_stroke {
                        cur_stroke_cs = "DeviceRGB".to_string();
                    } else {
                        cur_fill_cs = "DeviceRGB".to_string();
                    }
                    op_index += 1;
                    usages.push(PaintedColorUsage {
                        label: format!("stream_op_{op_index}({tok})"),
                        is_stroke,
                        overprint: cur_op,
                        color_space_kind: "DeviceRGB".to_string(),
                        cmyk: None,
                        spot_kind: None,
                        alpha: 1.0,
                    });
                    operands.clear();
                }
                "scn" | "SCN" => {
                    let is_stroke = tok == "SCN";
                    let cs = if is_stroke {
                        cur_stroke_cs.clone()
                    } else {
                        cur_fill_cs.clone()
                    };
                    op_index += 1;
                    usages.push(PaintedColorUsage {
                        label: format!("stream_op_{op_index}({tok}:{cs})"),
                        is_stroke,
                        overprint: cur_op,
                        color_space_kind: if cs.starts_with("CS_DN") {
                            "DeviceN".to_string()
                        } else {
                            "Separation".to_string()
                        },
                        cmyk: None,
                        spot_kind: None,
                        alpha: 1.0,
                    });
                    operands.clear();
                }
                // Any non-operand PDF operator clears accumulated operands.
                _ if is_pdf_operator_word(tok) => {
                    operands.clear();
                }
                _ => {
                    operands.push(tok);
                }
            }
        }

        self.validate(&usages, trapnet)
    }
}

fn is_pdf_operator_word(tok: &str) -> bool {
    if tok.starts_with('/') || tok.starts_with('(') || tok.starts_with('<') || tok.starts_with('[')
    {
        return false;
    }
    if tok.parse::<f64>().is_ok() {
        return false;
    }
    matches!(
        tok,
        "m" | "l"
            | "c"
            | "v"
            | "y"
            | "h"
            | "re"
            | "S"
            | "s"
            | "f"
            | "F"
            | "f*"
            | "B"
            | "B*"
            | "b"
            | "b*"
            | "n"
            | "W"
            | "W*"
            | "BT"
            | "ET"
            | "Tf"
            | "Td"
            | "TD"
            | "Tm"
            | "Tj"
            | "TJ"
            | "cm"
            | "w"
            | "J"
            | "j"
            | "M"
            | "d"
            | "ri"
            | "Do"
            | "sh"
            | "BDC"
            | "BMC"
            | "EMC"
            | "g"
            | "G"
    )
}

/// Collect unique plate names required for separation preview/prepress job ticket reporting.
pub fn collect_plate_names(
    spots: &[SpotColorSpec],
    devicen_spaces: &[DeviceNSpec],
    include_cmyk_process: bool,
) -> Vec<String> {
    let mut plates = Vec::new();
    let mut seen = BTreeSet::new();
    if include_cmyk_process {
        for p in ["Cyan", "Magenta", "Yellow", "Black"] {
            if seen.insert(p.to_string()) {
                plates.push(p.to_string());
            }
        }
    }
    for s in spots {
        if s.name != "All" && seen.insert(s.name.clone()) {
            plates.push(s.name.clone());
        }
    }
    for dn in devicen_spaces {
        for c in &dn.colorants {
            if c.name != "All" && seen.insert(c.name.clone()) {
                plates.push(c.name.clone());
            }
        }
    }
    plates
}

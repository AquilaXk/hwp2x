//! Office / Hancom Theme Color, HSL Transform & Style Matrix Engine.
//!
//! Implements ECMA-376 DrawingML `<a:clrScheme>` / `<a:fmtScheme>` and Hancom HWP/HWPX
//! theme palettes:
//! - 12 canonical theme color slots (`dk1`, `lt1`, `dk2`, `lt2`, `accent1`..`accent6`,
//!   `hlink`, `folHlink`)
//! - Exact sRGB ↔ HSL / linear-RGB conversion and WCAG 2.1 contrast analysis
//! - Full DrawingML color transform pipeline (`tint`, `shade`, `lumMod`, `lumOff`, `satMod`,
//!   `satOff`, `hueMod`, `hueOff`, `alpha`, `alphaMod`, `alphaOff`, `comp`, `inv`, `gray`,
//!   `gamma`, `invGamma`, and per-channel RGB modulation/offset)
//! - 10 curated built-in palettes (Hancom Classic, Korean Gov Blue, Modern Slate, Warm
//!   Editorial, Office 2013, Emerald Finance, Academic Serif, Tech Neon Dark, Nordic Minimal,
//!   High-Contrast Accessible)
//! - DrawingML style matrix (`fillStyleLst`, `bgFillStyleLst`, `lnStyleLst`, `effectStyleLst`)
//!   plus SmartArt node and Chart series coordinated style lookup.

use crate::paint::{GradientStop, PaintColor};
use serde::{Deserialize, Serialize};

/// All 12 canonical DrawingML / Hancom theme color slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemeColorSlot {
    /// Primary dark color (typically body text / dark background).
    Dk1,
    /// Primary light color (typically page background / light text).
    Lt1,
    /// Secondary dark color (subheadings / dark chrome).
    Dk2,
    /// Secondary light color (subtle fills / panel surfaces).
    Lt2,
    /// Accent color 1 (primary brand / focal emphasis).
    Accent1,
    /// Accent color 2 (secondary highlight / contrasting series).
    Accent2,
    /// Accent color 3.
    Accent3,
    /// Accent color 4.
    Accent4,
    /// Accent color 5.
    Accent5,
    /// Accent color 6.
    Accent6,
    /// Unvisited hyperlink color.
    Hlink,
    /// Visited (followed) hyperlink color.
    FolHlink,
}

impl ThemeColorSlot {
    /// All 12 theme slots in specification order.
    pub const ALL: [Self; 12] = [
        Self::Dk1,
        Self::Lt1,
        Self::Dk2,
        Self::Lt2,
        Self::Accent1,
        Self::Accent2,
        Self::Accent3,
        Self::Accent4,
        Self::Accent5,
        Self::Accent6,
        Self::Hlink,
        Self::FolHlink,
    ];

    /// The six accent slots in order (`Accent1..=Accent6`).
    pub const ACCENTS: [Self; 6] = [
        Self::Accent1,
        Self::Accent2,
        Self::Accent3,
        Self::Accent4,
        Self::Accent5,
        Self::Accent6,
    ];

    /// Canonical DrawingML XML attribute token (`ST_SchemeColorVal`).
    pub const fn xml_name(self) -> &'static str {
        match self {
            Self::Dk1 => "dk1",
            Self::Lt1 => "lt1",
            Self::Dk2 => "dk2",
            Self::Lt2 => "lt2",
            Self::Accent1 => "accent1",
            Self::Accent2 => "accent2",
            Self::Accent3 => "accent3",
            Self::Accent4 => "accent4",
            Self::Accent5 => "accent5",
            Self::Accent6 => "accent6",
            Self::Hlink => "hlink",
            Self::FolHlink => "folHlink",
        }
    }

    /// Parse a DrawingML / HWPX theme slot token (including `tx1`/`bg1`/`tx2`/`bg2` aliases).
    pub fn from_xml_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "dk1" | "tx1" | "dark1" | "text1" => Some(Self::Dk1),
            "lt1" | "bg1" | "light1" | "background1" => Some(Self::Lt1),
            "dk2" | "tx2" | "dark2" | "text2" => Some(Self::Dk2),
            "lt2" | "bg2" | "light2" | "background2" => Some(Self::Lt2),
            "accent1" => Some(Self::Accent1),
            "accent2" => Some(Self::Accent2),
            "accent3" => Some(Self::Accent3),
            "accent4" => Some(Self::Accent4),
            "accent5" => Some(Self::Accent5),
            "accent6" => Some(Self::Accent6),
            "hlink" | "hyperlink" => Some(Self::Hlink),
            "folhlink" | "followedhyperlink" => Some(Self::FolHlink),
            _ => None,
        }
    }

    /// Zero-based index into the 12-slot palette table.
    pub const fn index(self) -> usize {
        match self {
            Self::Dk1 => 0,
            Self::Lt1 => 1,
            Self::Dk2 => 2,
            Self::Lt2 => 3,
            Self::Accent1 => 4,
            Self::Accent2 => 5,
            Self::Accent3 => 6,
            Self::Accent4 => 7,
            Self::Accent5 => 8,
            Self::Accent6 => 9,
            Self::Hlink => 10,
            Self::FolHlink => 11,
        }
    }

    /// Return the cycling accent slot for a zero-based series or node index.
    pub const fn accent_for_index(idx: usize) -> Self {
        Self::ACCENTS[idx % 6]
    }
}

/// HSL color representation (`h` in `[0, 360)`, `s` in `[0, 1]`, `l` in `[0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HslColor {
    pub h: f64,
    pub s: f64,
    pub l: f64,
    pub a: f64,
}

impl HslColor {
    /// Construct a normalized HSL color with hue wrapped to `[0, 360)` and `s/l/a` clamped to `[0, 1]`.
    pub fn new(h: f64, s: f64, l: f64, a: f64) -> Self {
        let hue = if h.is_finite() {
            h.rem_euclid(360.0)
        } else {
            0.0
        };
        Self {
            h: hue,
            s: if s.is_finite() {
                s.clamp(0.0, 1.0)
            } else {
                0.0
            },
            l: if l.is_finite() {
                l.clamp(0.0, 1.0)
            } else {
                0.0
            },
            a: if a.is_finite() {
                a.clamp(0.0, 1.0)
            } else {
                1.0
            },
        }
    }

    /// Convert back to 8-bit sRGB [`PaintColor`].
    pub fn to_paint_color(self) -> PaintColor {
        hsl_to_rgb(self)
    }
}

/// Convert an 8-bit sRGB [`PaintColor`] into [`HslColor`].
pub fn rgb_to_hsl(color: PaintColor) -> HslColor {
    let r = f64::from(color.r) / 255.0;
    let g = f64::from(color.g) / 255.0;
    let b = f64::from(color.b) / 255.0;
    let a = f64::from(color.a) / 255.0;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = 0.5 * (max + min);
    let delta = max - min;

    if delta <= 1e-12 {
        return HslColor {
            h: 0.0,
            s: 0.0,
            l,
            a,
        };
    }

    let denom = 1.0 - (2.0 * l - 1.0).abs();
    let s = if denom > 1e-12 {
        (delta / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let raw_h = if (max - r).abs() <= 1e-12 {
        60.0 * (((g - b) / delta).rem_euclid(6.0))
    } else if (max - g).abs() <= 1e-12 {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };

    HslColor::new(raw_h, s, l, a)
}

/// Convert [`HslColor`] into an 8-bit sRGB [`PaintColor`].
pub fn hsl_to_rgb(hsl: HslColor) -> PaintColor {
    let h = if hsl.h.is_finite() {
        hsl.h.rem_euclid(360.0)
    } else {
        0.0
    };
    let s = if hsl.s.is_finite() {
        hsl.s.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let l = if hsl.l.is_finite() {
        hsl.l.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let a = if hsl.a.is_finite() {
        hsl.a.clamp(0.0, 1.0)
    } else {
        1.0
    };

    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h_prime = h / 60.0;
    let x = c * (1.0 - (h_prime.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = if h_prime < 1.0 {
        (c, x, 0.0)
    } else if h_prime < 2.0 {
        (x, c, 0.0)
    } else if h_prime < 3.0 {
        (0.0, c, x)
    } else if h_prime < 4.0 {
        (0.0, x, c)
    } else if h_prime < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };

    let m = l - 0.5 * c;
    PaintColor::rgba(
        unit_to_u8(r1 + m),
        unit_to_u8(g1 + m),
        unit_to_u8(b1 + m),
        unit_to_u8(a),
    )
}

/// Convert a single normalized sRGB channel `[0, 1]` to linear light `[0, 1]` (IEC 61966-2-1).
pub fn srgb_to_linear(c: f64) -> f64 {
    let v = c.clamp(0.0, 1.0);
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a single linear light channel `[0, 1]` back to sRGB `[0, 1]`.
pub fn linear_to_srgb(c: f64) -> f64 {
    let v = c.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

/// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
pub fn relative_luminance(color: PaintColor) -> f64 {
    let r = srgb_to_linear(f64::from(color.r) / 255.0);
    let g = srgb_to_linear(f64::from(color.g) / 255.0);
    let b = srgb_to_linear(f64::from(color.b) / 255.0);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2.1 contrast ratio in `[1.0, 21.0]`.
pub fn contrast_ratio(a: PaintColor, b: PaintColor) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[inline]
fn unit_to_u8(v: f64) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8
}

/// DrawingML / Hancom color transform operation applied sequentially to a resolved color.
///
/// Ratios follow normalized floating-point units (`1.0` = 100%, matching DrawingML `100_000`
/// fixed-point percentage values divided by `100_000.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "val", rename_all = "camelCase")]
pub enum ColorTransform {
    /// Blend color toward white: `c' = c * f + (1 - f)` (`f = 1.0` unchanged, `0.0` pure white).
    Tint(f64),
    /// Blend color toward black: `c' = c * f` (`f = 1.0` unchanged, `0.0` pure black).
    Shade(f64),
    /// Multiply HSL luminance by factor `f` (e.g. `0.75` = 75% luminance).
    LumMod(f64),
    /// Add delta `d` to HSL luminance (e.g. `0.25` = +25% luminance).
    LumOff(f64),
    /// Multiply HSL saturation by factor `f`.
    SatMod(f64),
    /// Add delta `d` to HSL saturation.
    SatOff(f64),
    /// Multiply HSL hue by factor `f`.
    HueMod(f64),
    /// Shift HSL hue by `deg` degrees.
    HueOff(f64),
    /// Replace alpha channel with normalized opacity in `[0.0, 1.0]`.
    Alpha(f64),
    /// Multiply existing alpha channel by factor `f`.
    AlphaMod(f64),
    /// Add delta `d` to existing normalized alpha channel.
    AlphaOff(f64),
    /// Rotate hue by 180 degrees to its RGB complement.
    Complement,
    /// Invert RGB channels (`255 - c`) while keeping alpha unchanged.
    Inverse,
    /// Convert to perceptual BT.709 grayscale while keeping alpha unchanged.
    Gray,
    /// Apply sRGB gamma encoding (linear → sRGB).
    Gamma,
    /// Apply inverse sRGB gamma decoding (sRGB → linear).
    InvGamma,
    /// Multiply red channel by factor `f`.
    RedMod(f64),
    /// Add delta `d` to normalized red channel.
    RedOff(f64),
    /// Multiply green channel by factor `f`.
    GreenMod(f64),
    /// Add delta `d` to normalized green channel.
    GreenOff(f64),
    /// Multiply blue channel by factor `f`.
    BlueMod(f64),
    /// Add delta `d` to normalized blue channel.
    BlueOff(f64),
}

impl ColorTransform {
    /// Apply this single transform to `color`.
    pub fn apply(self, color: PaintColor) -> PaintColor {
        match self {
            Self::Tint(factor) => {
                // DrawingML <a:tint>: blends in linear RGB space so mid-tones stay vivid.
                let f = sanitize_ratio(factor, 1.0).clamp(0.0, 1.0);
                let tint_ch = |c: u8| -> u8 {
                    let lin = srgb_to_linear(f64::from(c) / 255.0);
                    let blended = lin * f + (1.0 - f);
                    unit_to_u8(linear_to_srgb(blended))
                };
                PaintColor::rgba(
                    tint_ch(color.r),
                    tint_ch(color.g),
                    tint_ch(color.b),
                    color.a,
                )
            }
            Self::Shade(factor) => {
                // DrawingML <a:shade>: scales in linear RGB space toward black.
                let f = sanitize_ratio(factor, 1.0).clamp(0.0, 1.0);
                let shade_ch = |c: u8| -> u8 {
                    let lin = srgb_to_linear(f64::from(c) / 255.0);
                    unit_to_u8(linear_to_srgb(lin * f))
                };
                PaintColor::rgba(
                    shade_ch(color.r),
                    shade_ch(color.g),
                    shade_ch(color.b),
                    color.a,
                )
            }
            Self::LumMod(factor) => {
                let mut hsl = rgb_to_hsl(color);
                hsl.l = (hsl.l * sanitize_ratio(factor, 1.0)).clamp(0.0, 1.0);
                hsl_to_rgb(hsl)
            }
            Self::LumOff(delta) => {
                let mut hsl = rgb_to_hsl(color);
                hsl.l = (hsl.l + sanitize_ratio(delta, 0.0)).clamp(0.0, 1.0);
                hsl_to_rgb(hsl)
            }
            Self::SatMod(factor) => {
                let mut hsl = rgb_to_hsl(color);
                hsl.s = (hsl.s * sanitize_ratio(factor, 1.0)).clamp(0.0, 1.0);
                hsl_to_rgb(hsl)
            }
            Self::SatOff(delta) => {
                let mut hsl = rgb_to_hsl(color);
                hsl.s = (hsl.s + sanitize_ratio(delta, 0.0)).clamp(0.0, 1.0);
                hsl_to_rgb(hsl)
            }
            Self::HueMod(factor) => {
                let mut hsl = rgb_to_hsl(color);
                hsl.h = (hsl.h * sanitize_ratio(factor, 1.0)).rem_euclid(360.0);
                hsl_to_rgb(hsl)
            }
            Self::HueOff(deg) => {
                let mut hsl = rgb_to_hsl(color);
                hsl.h = (hsl.h + sanitize_ratio(deg, 0.0)).rem_euclid(360.0);
                hsl_to_rgb(hsl)
            }
            Self::Alpha(alpha) => {
                let a = sanitize_ratio(alpha, 1.0).clamp(0.0, 1.0);
                color.with_alpha(unit_to_u8(a))
            }
            Self::AlphaMod(factor) => {
                let a = (f64::from(color.a) / 255.0) * sanitize_ratio(factor, 1.0);
                color.with_alpha(unit_to_u8(a))
            }
            Self::AlphaOff(delta) => {
                let a = (f64::from(color.a) / 255.0) + sanitize_ratio(delta, 0.0);
                color.with_alpha(unit_to_u8(a))
            }
            Self::Complement => {
                let mut hsl = rgb_to_hsl(color);
                hsl.h = (hsl.h + 180.0).rem_euclid(360.0);
                hsl_to_rgb(hsl)
            }
            Self::Inverse => PaintColor::rgba(
                255u8.saturating_sub(color.r),
                255u8.saturating_sub(color.g),
                255u8.saturating_sub(color.b),
                color.a,
            ),
            Self::Gray => {
                let lum = 0.2126 * f64::from(color.r)
                    + 0.7152 * f64::from(color.g)
                    + 0.0722 * f64::from(color.b);
                let g = lum.round().clamp(0.0, 255.0) as u8;
                PaintColor::rgba(g, g, g, color.a)
            }
            Self::Gamma => PaintColor::rgba(
                unit_to_u8(linear_to_srgb(f64::from(color.r) / 255.0)),
                unit_to_u8(linear_to_srgb(f64::from(color.g) / 255.0)),
                unit_to_u8(linear_to_srgb(f64::from(color.b) / 255.0)),
                color.a,
            ),
            Self::InvGamma => PaintColor::rgba(
                unit_to_u8(srgb_to_linear(f64::from(color.r) / 255.0)),
                unit_to_u8(srgb_to_linear(f64::from(color.g) / 255.0)),
                unit_to_u8(srgb_to_linear(f64::from(color.b) / 255.0)),
                color.a,
            ),
            Self::RedMod(f) => PaintColor::rgba(
                unit_to_u8((f64::from(color.r) / 255.0) * sanitize_ratio(f, 1.0)),
                color.g,
                color.b,
                color.a,
            ),
            Self::RedOff(d) => PaintColor::rgba(
                unit_to_u8((f64::from(color.r) / 255.0) + sanitize_ratio(d, 0.0)),
                color.g,
                color.b,
                color.a,
            ),
            Self::GreenMod(f) => PaintColor::rgba(
                color.r,
                unit_to_u8((f64::from(color.g) / 255.0) * sanitize_ratio(f, 1.0)),
                color.b,
                color.a,
            ),
            Self::GreenOff(d) => PaintColor::rgba(
                color.r,
                unit_to_u8((f64::from(color.g) / 255.0) + sanitize_ratio(d, 0.0)),
                color.b,
                color.a,
            ),
            Self::BlueMod(f) => PaintColor::rgba(
                color.r,
                color.g,
                unit_to_u8((f64::from(color.b) / 255.0) * sanitize_ratio(f, 1.0)),
                color.a,
            ),
            Self::BlueOff(d) => PaintColor::rgba(
                color.r,
                color.g,
                unit_to_u8((f64::from(color.b) / 255.0) + sanitize_ratio(d, 0.0)),
                color.a,
            ),
        }
    }
}

/// Apply an ordered pipeline of [`ColorTransform`]s to `base`.
pub fn apply_color_transforms(base: PaintColor, transforms: &[ColorTransform]) -> PaintColor {
    transforms
        .iter()
        .copied()
        .fold(base, |acc, xform| xform.apply(acc))
}

#[inline]
fn sanitize_ratio(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

/// Theme-aware color reference that resolves against a [`ThemePalette`] and optional
/// placeholder color (`phClr` in DrawingML style matrices).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ThemeColorRef {
    /// Direct literal RGBA color with optional transforms.
    Direct {
        color: PaintColor,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        transforms: Vec<ColorTransform>,
    },
    /// Reference to one of the 12 [`ThemeColorSlot`] entries with optional transforms.
    Scheme {
        slot: ThemeColorSlot,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        transforms: Vec<ColorTransform>,
    },
    /// Style-matrix placeholder color (`phClr`), substituted at evaluation time.
    Placeholder {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        transforms: Vec<ColorTransform>,
    },
}

impl ThemeColorRef {
    pub fn direct(color: PaintColor) -> Self {
        Self::Direct {
            color,
            transforms: Vec::new(),
        }
    }

    pub fn scheme(slot: ThemeColorSlot) -> Self {
        Self::Scheme {
            slot,
            transforms: Vec::new(),
        }
    }

    pub fn scheme_with(slot: ThemeColorSlot, transforms: Vec<ColorTransform>) -> Self {
        Self::Scheme { slot, transforms }
    }

    pub fn placeholder(transforms: Vec<ColorTransform>) -> Self {
        Self::Placeholder { transforms }
    }

    /// Resolve this color reference against `palette` and optional placeholder color `ph_color`.
    pub fn resolve(&self, palette: &ThemePalette, ph_color: Option<PaintColor>) -> PaintColor {
        match self {
            Self::Direct { color, transforms } => apply_color_transforms(*color, transforms),
            Self::Scheme { slot, transforms } => {
                apply_color_transforms(palette.color(*slot), transforms)
            }
            Self::Placeholder { transforms } => {
                let base = ph_color.unwrap_or(palette.accent1);
                apply_color_transforms(base, transforms)
            }
        }
    }
}

/// Ten curated built-in theme palettes covering Hancom, Korean public-sector, editorial,
/// office, finance, academic, dark-slide, Nordic, and WCAG AAA high-contrast designs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThemePalettePreset {
    HancomClassic,
    KoreanGovBlue,
    ModernSlate,
    WarmEditorial,
    Office2013,
    EmeraldFinance,
    AcademicSerif,
    TechNeonDark,
    NordicMinimal,
    HighContrastAccessible,
}

impl ThemePalettePreset {
    /// Complete catalog of all 10 curated built-in palettes.
    pub const ALL: [Self; 10] = [
        Self::HancomClassic,
        Self::KoreanGovBlue,
        Self::ModernSlate,
        Self::WarmEditorial,
        Self::Office2013,
        Self::EmeraldFinance,
        Self::AcademicSerif,
        Self::TechNeonDark,
        Self::NordicMinimal,
        Self::HighContrastAccessible,
    ];

    /// Build the [`ThemePalette`] corresponding to this preset.
    pub fn to_palette(self) -> ThemePalette {
        match self {
            Self::HancomClassic => ThemePalette {
                name: "Hancom Classic".to_string(),
                korean_name: "한컴 클래식".to_string(),
                dk1: PaintColor::rgb(20, 24, 31),
                lt1: PaintColor::rgb(255, 255, 255),
                dk2: PaintColor::rgb(31, 61, 108),
                lt2: PaintColor::rgb(241, 244, 249),
                accent1: PaintColor::rgb(30, 115, 190),
                accent2: PaintColor::rgb(230, 92, 61),
                accent3: PaintColor::rgb(46, 158, 107),
                accent4: PaintColor::rgb(240, 173, 46),
                accent5: PaintColor::rgb(112, 86, 178),
                accent6: PaintColor::rgb(38, 169, 189),
                hlink: PaintColor::rgb(18, 94, 179),
                fol_hlink: PaintColor::rgb(122, 62, 148),
            },
            Self::KoreanGovBlue => ThemePalette {
                name: "Korean Gov Blue".to_string(),
                korean_name: "대한민국 공공 블루".to_string(),
                dk1: PaintColor::rgb(17, 24, 39),
                lt1: PaintColor::rgb(255, 255, 255),
                dk2: PaintColor::rgb(15, 45, 92),
                lt2: PaintColor::rgb(238, 242, 248),
                accent1: PaintColor::rgb(0, 78, 162),
                accent2: PaintColor::rgb(205, 46, 58),
                accent3: PaintColor::rgb(36, 116, 181),
                accent4: PaintColor::rgb(71, 95, 123),
                accent5: PaintColor::rgb(198, 146, 20),
                accent6: PaintColor::rgb(34, 134, 108),
                hlink: PaintColor::rgb(0, 88, 184),
                fol_hlink: PaintColor::rgb(96, 62, 138),
            },
            Self::ModernSlate => ThemePalette {
                name: "Modern Slate".to_string(),
                korean_name: "모던 슬레이트".to_string(),
                dk1: PaintColor::rgb(15, 23, 42),
                lt1: PaintColor::rgb(255, 255, 255),
                dk2: PaintColor::rgb(51, 65, 85),
                lt2: PaintColor::rgb(241, 245, 249),
                accent1: PaintColor::rgb(79, 70, 229),
                accent2: PaintColor::rgb(14, 165, 233),
                accent3: PaintColor::rgb(16, 185, 129),
                accent4: PaintColor::rgb(245, 158, 11),
                accent5: PaintColor::rgb(244, 63, 94),
                accent6: PaintColor::rgb(139, 92, 246),
                hlink: PaintColor::rgb(59, 130, 246),
                fol_hlink: PaintColor::rgb(124, 58, 237),
            },
            Self::WarmEditorial => ThemePalette {
                name: "Warm Editorial".to_string(),
                korean_name: "따뜻한 편집".to_string(),
                dk1: PaintColor::rgb(41, 37, 36),
                lt1: PaintColor::rgb(253, 251, 247),
                dk2: PaintColor::rgb(87, 73, 64),
                lt2: PaintColor::rgb(244, 238, 229),
                accent1: PaintColor::rgb(194, 78, 49),
                accent2: PaintColor::rgb(212, 148, 42),
                accent3: PaintColor::rgb(107, 134, 83),
                accent4: PaintColor::rgb(63, 108, 125),
                accent5: PaintColor::rgb(154, 92, 108),
                accent6: PaintColor::rgb(168, 121, 78),
                hlink: PaintColor::rgb(166, 63, 38),
                fol_hlink: PaintColor::rgb(112, 68, 79),
            },
            Self::Office2013 => ThemePalette {
                name: "Office 2013".to_string(),
                korean_name: "오피스 기본".to_string(),
                dk1: PaintColor::rgb(0, 0, 0),
                lt1: PaintColor::rgb(255, 255, 255),
                dk2: PaintColor::rgb(68, 84, 106),
                lt2: PaintColor::rgb(231, 230, 230),
                accent1: PaintColor::rgb(68, 114, 196),
                accent2: PaintColor::rgb(237, 125, 49),
                accent3: PaintColor::rgb(165, 165, 165),
                accent4: PaintColor::rgb(255, 192, 0),
                accent5: PaintColor::rgb(91, 155, 213),
                accent6: PaintColor::rgb(112, 173, 71),
                hlink: PaintColor::rgb(5, 99, 193),
                fol_hlink: PaintColor::rgb(149, 79, 114),
            },
            Self::EmeraldFinance => ThemePalette {
                name: "Emerald Finance".to_string(),
                korean_name: "에메랄드 금융".to_string(),
                dk1: PaintColor::rgb(16, 32, 28),
                lt1: PaintColor::rgb(255, 255, 255),
                dk2: PaintColor::rgb(20, 68, 56),
                lt2: PaintColor::rgb(238, 246, 243),
                accent1: PaintColor::rgb(16, 122, 92),
                accent2: PaintColor::rgb(189, 146, 52),
                accent3: PaintColor::rgb(27, 79, 114),
                accent4: PaintColor::rgb(96, 152, 132),
                accent5: PaintColor::rgb(184, 74, 57),
                accent6: PaintColor::rgb(78, 106, 122),
                hlink: PaintColor::rgb(13, 104, 78),
                fol_hlink: PaintColor::rgb(82, 72, 120),
            },
            Self::AcademicSerif => ThemePalette {
                name: "Academic Serif".to_string(),
                korean_name: "학술 논문".to_string(),
                dk1: PaintColor::rgb(28, 25, 23),
                lt1: PaintColor::rgb(255, 254, 251),
                dk2: PaintColor::rgb(52, 42, 62),
                lt2: PaintColor::rgb(245, 241, 235),
                accent1: PaintColor::rgb(136, 28, 46),
                accent2: PaintColor::rgb(28, 62, 104),
                accent3: PaintColor::rgb(46, 107, 82),
                accent4: PaintColor::rgb(168, 116, 36),
                accent5: PaintColor::rgb(102, 78, 128),
                accent6: PaintColor::rgb(98, 108, 116),
                hlink: PaintColor::rgb(24, 74, 134),
                fol_hlink: PaintColor::rgb(112, 34, 62),
            },
            Self::TechNeonDark => ThemePalette {
                name: "Tech Neon Dark".to_string(),
                korean_name: "테크 네온 다크".to_string(),
                dk1: PaintColor::rgb(11, 15, 26),
                lt1: PaintColor::rgb(244, 247, 252),
                dk2: PaintColor::rgb(30, 38, 61),
                lt2: PaintColor::rgb(198, 210, 232),
                accent1: PaintColor::rgb(6, 182, 212),
                accent2: PaintColor::rgb(217, 70, 239),
                accent3: PaintColor::rgb(132, 204, 22),
                accent4: PaintColor::rgb(251, 146, 60),
                accent5: PaintColor::rgb(99, 102, 241),
                accent6: PaintColor::rgb(45, 212, 191),
                hlink: PaintColor::rgb(56, 189, 248),
                fol_hlink: PaintColor::rgb(192, 132, 252),
            },
            Self::NordicMinimal => ThemePalette {
                name: "Nordic Minimal".to_string(),
                korean_name: "노르딕 미니멀".to_string(),
                dk1: PaintColor::rgb(46, 52, 64),
                lt1: PaintColor::rgb(250, 251, 252),
                dk2: PaintColor::rgb(67, 76, 94),
                lt2: PaintColor::rgb(236, 239, 244),
                accent1: PaintColor::rgb(94, 129, 172),
                accent2: PaintColor::rgb(136, 192, 208),
                accent3: PaintColor::rgb(163, 190, 140),
                accent4: PaintColor::rgb(235, 203, 139),
                accent5: PaintColor::rgb(191, 97, 106),
                accent6: PaintColor::rgb(180, 142, 173),
                hlink: PaintColor::rgb(76, 114, 160),
                fol_hlink: PaintColor::rgb(142, 106, 138),
            },
            Self::HighContrastAccessible => ThemePalette {
                name: "High Contrast Accessible".to_string(),
                korean_name: "고대비 접근성".to_string(),
                dk1: PaintColor::rgb(0, 0, 0),
                lt1: PaintColor::rgb(255, 255, 255),
                dk2: PaintColor::rgb(24, 24, 27),
                lt2: PaintColor::rgb(244, 244, 245),
                accent1: PaintColor::rgb(0, 68, 170),
                accent2: PaintColor::rgb(179, 0, 27),
                accent3: PaintColor::rgb(0, 102, 51),
                accent4: PaintColor::rgb(148, 82, 0),
                accent5: PaintColor::rgb(102, 0, 153),
                accent6: PaintColor::rgb(0, 102, 119),
                hlink: PaintColor::rgb(0, 51, 153),
                fol_hlink: PaintColor::rgb(85, 0, 119),
            },
        }
    }
}

/// Complete 12-slot Office / Hancom theme color palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemePalette {
    pub name: String,
    pub korean_name: String,
    pub dk1: PaintColor,
    pub lt1: PaintColor,
    pub dk2: PaintColor,
    pub lt2: PaintColor,
    pub accent1: PaintColor,
    pub accent2: PaintColor,
    pub accent3: PaintColor,
    pub accent4: PaintColor,
    pub accent5: PaintColor,
    pub accent6: PaintColor,
    pub hlink: PaintColor,
    pub fol_hlink: PaintColor,
}

impl Default for ThemePalette {
    fn default() -> Self {
        ThemePalettePreset::HancomClassic.to_palette()
    }
}

impl ThemePalette {
    /// Construct a palette from one of the 10 curated built-in presets.
    pub fn from_preset(preset: ThemePalettePreset) -> Self {
        preset.to_palette()
    }

    /// Retrieve the resolved color for a [`ThemeColorSlot`].
    pub const fn color(&self, slot: ThemeColorSlot) -> PaintColor {
        match slot {
            ThemeColorSlot::Dk1 => self.dk1,
            ThemeColorSlot::Lt1 => self.lt1,
            ThemeColorSlot::Dk2 => self.dk2,
            ThemeColorSlot::Lt2 => self.lt2,
            ThemeColorSlot::Accent1 => self.accent1,
            ThemeColorSlot::Accent2 => self.accent2,
            ThemeColorSlot::Accent3 => self.accent3,
            ThemeColorSlot::Accent4 => self.accent4,
            ThemeColorSlot::Accent5 => self.accent5,
            ThemeColorSlot::Accent6 => self.accent6,
            ThemeColorSlot::Hlink => self.hlink,
            ThemeColorSlot::FolHlink => self.fol_hlink,
        }
    }

    /// Update a single [`ThemeColorSlot`] color in-place.
    pub fn set_color(&mut self, slot: ThemeColorSlot, color: PaintColor) {
        match slot {
            ThemeColorSlot::Dk1 => self.dk1 = color,
            ThemeColorSlot::Lt1 => self.lt1 = color,
            ThemeColorSlot::Dk2 => self.dk2 = color,
            ThemeColorSlot::Lt2 => self.lt2 = color,
            ThemeColorSlot::Accent1 => self.accent1 = color,
            ThemeColorSlot::Accent2 => self.accent2 = color,
            ThemeColorSlot::Accent3 => self.accent3 = color,
            ThemeColorSlot::Accent4 => self.accent4 = color,
            ThemeColorSlot::Accent5 => self.accent5 = color,
            ThemeColorSlot::Accent6 => self.accent6 = color,
            ThemeColorSlot::Hlink => self.hlink = color,
            ThemeColorSlot::FolHlink => self.fol_hlink = color,
        }
    }

    /// Resolve a slot by its DrawingML XML token (e.g. `"accent1"`, `"dk2"`, `"tx1"`).
    pub fn color_by_name(&self, name: &str) -> Option<PaintColor> {
        ThemeColorSlot::from_xml_name(name).map(|slot| self.color(slot))
    }

    /// Resolve a [`ThemeColorSlot`] with an ordered list of [`ColorTransform`]s.
    pub fn resolve_transformed(
        &self,
        slot: ThemeColorSlot,
        transforms: &[ColorTransform],
    ) -> PaintColor {
        apply_color_transforms(self.color(slot), transforms)
    }

    /// Return all 12 slot colors as a fixed array in [`ThemeColorSlot::ALL`] order.
    pub const fn as_array(&self) -> [PaintColor; 12] {
        [
            self.dk1,
            self.lt1,
            self.dk2,
            self.lt2,
            self.accent1,
            self.accent2,
            self.accent3,
            self.accent4,
            self.accent5,
            self.accent6,
            self.hlink,
            self.fol_hlink,
        ]
    }

    /// Pick whichever of `dk1` or `lt1` yields the higher WCAG 2.1 contrast ratio against `bg`.
    pub fn contrasting_text_color(&self, bg: PaintColor) -> PaintColor {
        let c_dark = contrast_ratio(bg, self.dk1);
        let c_light = contrast_ratio(bg, self.lt1);
        if c_light >= c_dark {
            self.lt1
        } else {
            self.dk1
        }
    }

    /// Generate the 5 standard Office theme tint/shade variations for a slot
    /// (lighter 80%, lighter 60%, lighter 40%, darker 25%, darker 50%).
    pub fn slot_shade_ramp(&self, slot: ThemeColorSlot) -> [PaintColor; 6] {
        let base = self.color(slot);
        [
            base,
            ColorTransform::Tint(0.20).apply(base),
            ColorTransform::Tint(0.40).apply(base),
            ColorTransform::Tint(0.60).apply(base),
            ColorTransform::Shade(0.75).apply(base),
            ColorTransform::Shade(0.50).apply(base),
        ]
    }
}

/// Theme font scheme pairing major (heading) and minor (body) typography across Latin & Hangul.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeFontScheme {
    pub major_latin: String,
    pub major_hangul: String,
    pub minor_latin: String,
    pub minor_hangul: String,
}

impl Default for ThemeFontScheme {
    fn default() -> Self {
        Self {
            major_latin: "Noto Sans".to_string(),
            major_hangul: "함초롬돋움".to_string(),
            minor_latin: "Noto Serif".to_string(),
            minor_hangul: "함초롬바탕".to_string(),
        }
    }
}

/// Resolved fill descriptor returned by a [`ThemeStyleMatrix`] entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MatrixFillEntry {
    None,
    Solid(PaintColor),
    LinearGradient {
        angle_deg: f64,
        stops: Vec<GradientStop>,
    },
    RadialGradient {
        focus_x: f64,
        focus_y: f64,
        stops: Vec<GradientStop>,
    },
}

/// Resolved stroke descriptor returned by a [`ThemeStyleMatrix`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixLineEntry {
    pub width_px: f64,
    pub color: PaintColor,
    pub dashed: bool,
}

/// Resolved effect intensity returned by a [`ThemeStyleMatrix`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixEffectEntry {
    pub shadow_offset_px: f64,
    pub shadow_blur_px: f64,
    pub shadow_alpha: u8,
    pub bevel_width_px: f64,
    pub bevel_height_px: f64,
    pub glossy_reflection: bool,
}

/// DrawingML `<a:fmtScheme>` style matrix indices (`idx = 0` means none; `1..=3` regular;
/// `1001..=1003` background fill styles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleMatrixRef {
    /// Fill style index (`0` = none, `1..=3` = `fillStyleLst`, `1001..=1003` = `bgFillStyleLst`).
    pub fill_idx: u16,
    /// Line style index (`0` = none, `1..=3` = `lnStyleLst`).
    pub line_idx: u16,
    /// Effect style index (`0` = none, `1..=3` = `effectStyleLst`).
    pub effect_idx: u16,
    /// Theme color slot supplying the placeholder color `phClr`.
    pub accent_slot: ThemeColorSlot,
}

impl Default for StyleMatrixRef {
    fn default() -> Self {
        Self {
            fill_idx: 1,
            line_idx: 1,
            effect_idx: 0,
            accent_slot: ThemeColorSlot::Accent1,
        }
    }
}

/// Complete resolved theme style bundle for a shape, SmartArt node, or chart element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedMatrixStyle {
    pub fill: MatrixFillEntry,
    pub line: Option<MatrixLineEntry>,
    pub effect: Option<MatrixEffectEntry>,
    pub text_color: PaintColor,
    pub primary_color: PaintColor,
}

/// DrawingML / Hancom Format Scheme (`<a:fmtScheme>`) style matrix resolver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeStyleMatrix {
    pub name: String,
    pub fonts: ThemeFontScheme,
}

impl Default for ThemeStyleMatrix {
    fn default() -> Self {
        Self {
            name: "Standard Matrix".to_string(),
            fonts: ThemeFontScheme::default(),
        }
    }
}

impl ThemeStyleMatrix {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            fonts: ThemeFontScheme::default(),
        }
    }

    /// Resolve a fill style index (`0` = none, `1..=3` = regular, `1001..=1003` = background)
    /// against `palette` and placeholder color `ph_color`.
    pub fn resolve_fill(
        &self,
        fill_idx: u16,
        palette: &ThemePalette,
        ph_color: PaintColor,
    ) -> MatrixFillEntry {
        match fill_idx {
            0 => MatrixFillEntry::None,
            1 => MatrixFillEntry::Solid(ph_color),
            2 => {
                // Moderate vertical sheen gradient (DrawingML fillStyleLst[2])
                let top = apply_color_transforms(
                    ph_color,
                    &[
                        ColorTransform::LumMod(1.10),
                        ColorTransform::SatMod(1.05),
                        ColorTransform::Tint(0.67),
                    ],
                );
                let mid = apply_color_transforms(
                    ph_color,
                    &[
                        ColorTransform::LumMod(1.05),
                        ColorTransform::SatMod(1.03),
                        ColorTransform::Tint(0.88),
                    ],
                );
                let bot = apply_color_transforms(
                    ph_color,
                    &[ColorTransform::LumMod(0.95), ColorTransform::Shade(0.85)],
                );
                MatrixFillEntry::LinearGradient {
                    angle_deg: 90.0,
                    stops: vec![
                        GradientStop::new(0.0, top),
                        GradientStop::new(0.5, mid),
                        GradientStop::new(1.0, bot),
                    ],
                }
            }
            3 => {
                // Intense glossy 3-stop gradient (DrawingML fillStyleLst[3])
                let hi = apply_color_transforms(
                    ph_color,
                    &[ColorTransform::Tint(0.45), ColorTransform::SatMod(1.15)],
                );
                let core = ph_color;
                let deep = apply_color_transforms(
                    ph_color,
                    &[ColorTransform::Shade(0.68), ColorTransform::SatMod(1.10)],
                );
                MatrixFillEntry::LinearGradient {
                    angle_deg: 90.0,
                    stops: vec![
                        GradientStop::new(0.0, hi),
                        GradientStop::new(0.45, core),
                        GradientStop::new(1.0, deep),
                    ],
                }
            }
            1001 => {
                // Subtle background fill (bgFillStyleLst[1])
                MatrixFillEntry::Solid(apply_color_transforms(
                    palette.lt1,
                    &[ColorTransform::Tint(0.98)],
                ))
            }
            1002 => {
                // Radial spotlight background fill (bgFillStyleLst[2])
                let center = ColorTransform::Tint(0.35).apply(ph_color);
                let mid = ColorTransform::Tint(0.60).apply(ph_color);
                let edge = ColorTransform::Shade(0.85).apply(ph_color);
                MatrixFillEntry::RadialGradient {
                    focus_x: 0.5,
                    focus_y: 0.25,
                    stops: vec![
                        GradientStop::new(0.0, center),
                        GradientStop::new(0.55, mid),
                        GradientStop::new(1.0, edge),
                    ],
                }
            }
            1003 => {
                // Intense radial canvas background fill (bgFillStyleLst[3])
                let center = ColorTransform::Tint(0.25).apply(ph_color);
                let edge = ColorTransform::Shade(0.55).apply(ph_color);
                MatrixFillEntry::RadialGradient {
                    focus_x: 0.5,
                    focus_y: 0.5,
                    stops: vec![GradientStop::new(0.0, center), GradientStop::new(1.0, edge)],
                }
            }
            _ => {
                // Higher custom indices cycle smoothly through subtle tint/shade variants.
                let step = usize::from(fill_idx % 3);
                match step {
                    0 => MatrixFillEntry::Solid(ColorTransform::Tint(0.75).apply(ph_color)),
                    1 => MatrixFillEntry::Solid(ph_color),
                    _ => MatrixFillEntry::Solid(ColorTransform::Shade(0.75).apply(ph_color)),
                }
            }
        }
    }

    /// Resolve a line style index (`0` = none, `1` = subtle, `2` = standard, `3` = bold).
    pub fn resolve_line(&self, line_idx: u16, ph_color: PaintColor) -> Option<MatrixLineEntry> {
        match line_idx {
            0 => None,
            1 => Some(MatrixLineEntry {
                width_px: 0.75,
                color: ColorTransform::Shade(0.85).apply(ph_color),
                dashed: false,
            }),
            2 => Some(MatrixLineEntry {
                width_px: 1.5,
                color: ColorTransform::Shade(0.75).apply(ph_color),
                dashed: false,
            }),
            3 => Some(MatrixLineEntry {
                width_px: 2.5,
                color: ColorTransform::Shade(0.65).apply(ph_color),
                dashed: false,
            }),
            _ => Some(MatrixLineEntry {
                width_px: 1.25,
                color: ph_color,
                dashed: line_idx.is_multiple_of(2),
            }),
        }
    }

    /// Resolve an effect style index (`0` = flat, `1` = subtle shadow, `2` = moderate shadow,
    /// `3` = intense shadow + 3D bevel + reflection).
    pub fn resolve_effect(&self, effect_idx: u16) -> Option<MatrixEffectEntry> {
        match effect_idx {
            0 => None,
            1 => Some(MatrixEffectEntry {
                shadow_offset_px: 2.0,
                shadow_blur_px: 4.0,
                shadow_alpha: 64,
                bevel_width_px: 0.0,
                bevel_height_px: 0.0,
                glossy_reflection: false,
            }),
            2 => Some(MatrixEffectEntry {
                shadow_offset_px: 3.5,
                shadow_blur_px: 7.0,
                shadow_alpha: 96,
                bevel_width_px: 4.0,
                bevel_height_px: 2.5,
                glossy_reflection: false,
            }),
            _ => Some(MatrixEffectEntry {
                shadow_offset_px: 5.0,
                shadow_blur_px: 10.0,
                shadow_alpha: 120,
                bevel_width_px: 7.0,
                bevel_height_px: 4.5,
                glossy_reflection: true,
            }),
        }
    }

    /// Resolve a complete [`StyleMatrixRef`] against `palette`.
    pub fn resolve_style(
        &self,
        style_ref: StyleMatrixRef,
        palette: &ThemePalette,
    ) -> ResolvedMatrixStyle {
        let ph_color = palette.color(style_ref.accent_slot);
        let fill = self.resolve_fill(style_ref.fill_idx, palette, ph_color);
        let line = self.resolve_line(style_ref.line_idx, ph_color);
        let effect = self.resolve_effect(style_ref.effect_idx);
        let sample_bg = match &fill {
            MatrixFillEntry::None => palette.lt1,
            MatrixFillEntry::Solid(c) => *c,
            MatrixFillEntry::LinearGradient { stops, .. }
            | MatrixFillEntry::RadialGradient { stops, .. } => {
                stops.get(stops.len() / 2).map_or(ph_color, |s| s.color)
            }
        };
        let text_color = palette.contrasting_text_color(sample_bg);
        ResolvedMatrixStyle {
            fill,
            line,
            effect,
            text_color,
            primary_color: ph_color,
        }
    }

    /// SmartArt color & style-matrix lookup for a diagram node at `(node_index, depth)` under
    /// `style_variant` (`0` = subtle outline, `1` = flat accent, `2` = gradient sheen, `3` = 3D glossy).
    pub fn resolve_smartart_node_style(
        &self,
        palette: &ThemePalette,
        node_index: usize,
        depth: usize,
        style_variant: u8,
    ) -> ResolvedMatrixStyle {
        let slot = ThemeColorSlot::accent_for_index(node_index);
        let base = palette.color(slot);
        // Deep nested SmartArt nodes softly lighten along the hierarchy for legibility.
        let depth_adjusted = match depth {
            0 => base,
            1 => ColorTransform::Tint(0.82).apply(base),
            2 => ColorTransform::Tint(0.64).apply(base),
            _ => ColorTransform::Tint(0.48).apply(base),
        };

        let (fill_idx, line_idx, effect_idx) = match style_variant {
            0 => (0, 2, 0),
            1 => (1, 1, 1),
            2 => (2, 1, 2),
            _ => (3, 2, 3),
        };

        let fill = if fill_idx == 0 {
            MatrixFillEntry::Solid(ColorTransform::Tint(0.16).apply(depth_adjusted))
        } else {
            self.resolve_fill(fill_idx, palette, depth_adjusted)
        };
        let line = self.resolve_line(line_idx, depth_adjusted);
        let effect = self.resolve_effect(effect_idx);
        let sample_bg = match &fill {
            MatrixFillEntry::None => palette.lt1,
            MatrixFillEntry::Solid(c) => *c,
            MatrixFillEntry::LinearGradient { stops, .. }
            | MatrixFillEntry::RadialGradient { stops, .. } => stops
                .get(stops.len() / 2)
                .map_or(depth_adjusted, |s| s.color),
        };

        ResolvedMatrixStyle {
            fill,
            line,
            effect,
            text_color: palette.contrasting_text_color(sample_bg),
            primary_color: depth_adjusted,
        }
    }

    /// Chart style-matrix lookup (`chart_style_id` in `1..=48`, `series_index` 0-based).
    ///
    /// - Styles `1..=8`: colorful multi-accent palette cycling through `accent1..accent6`
    /// - Styles `9..=16`: monochromatic shades of `accent1`
    /// - Styles `17..=24`: monochromatic shades of `accent2`
    /// - Styles `25..=32`: gradient-filled multi-accent bars/areas
    /// - Styles `33..=48`: dark-backdrop / high-gloss presentation chart styles
    pub fn resolve_chart_series_style(
        &self,
        palette: &ThemePalette,
        chart_style_id: u8,
        series_index: usize,
    ) -> ResolvedMatrixStyle {
        let clamped_id = chart_style_id.clamp(1, 48);
        let tier = (clamped_id - 1) / 8;
        let sub = (clamped_id - 1) % 8;

        let base_color = match tier {
            0 | 3 | 4 | 5 => {
                let slot = ThemeColorSlot::accent_for_index(series_index);
                let cycle = series_index / 6;
                let c = palette.color(slot);
                match cycle % 3 {
                    0 => c,
                    1 => ColorTransform::Shade(0.76).apply(c),
                    _ => ColorTransform::Tint(0.62).apply(c),
                }
            }
            1 => {
                let factor = (1.0 - (series_index % 6) as f64 * 0.14).clamp(0.25, 1.0);
                ColorTransform::Tint(factor).apply(palette.accent1)
            }
            _ => {
                let factor = (1.0 - (series_index % 6) as f64 * 0.14).clamp(0.25, 1.0);
                ColorTransform::Tint(factor).apply(palette.accent2)
            }
        };

        let fill_idx = match tier {
            0..=2 => {
                if sub >= 5 {
                    2
                } else {
                    1
                }
            }
            3 => 2,
            _ => 3,
        };
        let line_idx = if sub.is_multiple_of(2) { 1 } else { 2 };
        let effect_idx = match tier {
            0..=2 => u16::from(sub >= 6),
            3 => 1,
            4 => 2,
            _ => 3,
        };

        let fill = self.resolve_fill(fill_idx, palette, base_color);
        let line = self.resolve_line(line_idx, base_color);
        let effect = self.resolve_effect(effect_idx);
        let text_color = if tier >= 4 {
            palette.lt1
        } else {
            palette.contrasting_text_color(base_color)
        };

        ResolvedMatrixStyle {
            fill,
            line,
            effect,
            text_color,
            primary_color: base_color,
        }
    }
}

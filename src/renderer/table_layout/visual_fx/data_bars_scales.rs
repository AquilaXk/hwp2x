//! In-cell Data Bars and 2-Color / 3-Color Scales painter (`visual_fx::data_bars_scales`).
//!
//! Provides:
//! - Perceptual color interpolation in **sRGB**, **Linear sRGB**, **Oklab** (Björn Ottosson),
//!   and **Oklch** cylindrical space with smooth gamut clamping.
//! - **WCAG 2.1** relative luminance, contrast ratio calculation, AA/AAA classification, and
//!   automatic dark/light text color flipping over saturated heatmap / scale backgrounds.
//! - **In-Cell Data Bars**: solid & linear-gradient fills, automatic positive/negative zero-axis
//!   split, midpoint or fixed zero-axis positioning, distinct negative red-fill & border, dashed
//!   or solid zero-axis divider line, LTR/RTL direction, and `show_value` text visibility toggle.
//! - **2-Color & 3-Color Scales**: `AutoMin`/`AutoMax`, fixed `Number`, `Percent`, and linear
//!   R-7 `Percentile` threshold resolution with seamless Paint IR v2 emission and lossless bridge
//!   adapters from `document_core::tables_pro::cond_format`.

use crate::document_core::tables_pro::cond_format::{
    ColorScale2, ColorScale3, DataBarFill, DataBarRule,
};
use crate::paint::{
    BorderLineStyle, FillRule, GradientStop, LineCap, LineJoin, PaintBrush, PaintColor,
    PaintCommand, SpreadMode, StrokeStyle, VectorPath,
};
use crate::units::{ColorRef, RectPx};
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

const EPS: f64 = 1e-9;

// ---------------------------------------------------------------------------
// Perceptual Color Spaces (sRGB, Linear sRGB, Oklab, Oklch)
// ---------------------------------------------------------------------------

/// Color space used when interpolating between scale or gradient stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColorInterpolationSpace {
    /// Component-wise 8-bit sRGB linear interpolation (matches Excel / Hancom legacy behavior).
    Srgb,
    /// Physically linear light sRGB interpolation (gamma-decoded before mixing).
    LinearSrgb,
    /// Perceptually uniform Oklab Cartesian interpolation (prevents muddy midtones).
    #[default]
    Oklab,
    /// Perceptually uniform Oklch polar interpolation along the shortest hue arc.
    Oklch,
}

/// Color represented in Björn Ottosson's perceptual Oklab space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OklabColor {
    pub l: f64,
    pub a: f64,
    pub b: f64,
    pub alpha: f64,
}

/// Color represented in polar Oklch space (`h_rad` in `[-PI, PI]`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OklchColor {
    pub l: f64,
    pub c: f64,
    pub h_rad: f64,
    pub alpha: f64,
}

/// Convert an 8-bit sRGB channel `[0..=255]` into linear light `[0.0..=1.0]` per IEC 61966-2-1.
#[inline]
pub fn srgb_u8_to_linear(channel: u8) -> f64 {
    let s = f64::from(channel) / 255.0;
    if s <= 0.040_45 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a linear light channel `[0.0..=1.0]` back to 8-bit sRGB `[0..=255]`.
#[inline]
pub fn linear_to_srgb_u8(linear: f64) -> u8 {
    let c = if linear.is_finite() {
        linear.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let s = if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Convert a [`PaintColor`] to [`OklabColor`] via exact linear-sRGB -> LMS -> Oklab matrices.
pub fn paint_color_to_oklab(color: PaintColor) -> OklabColor {
    let r = srgb_u8_to_linear(color.r);
    let g = srgb_u8_to_linear(color.g);
    let b = srgb_u8_to_linear(color.b);

    let l_cone = 0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b;
    let m_cone = 0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b;
    let s_cone = 0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b;

    let l_ = l_cone.max(0.0).cbrt();
    let m_ = m_cone.max(0.0).cbrt();
    let s_ = s_cone.max(0.0).cbrt();

    OklabColor {
        l: 0.210_454_255_3 * l_ + 0.793_617_785_0 * m_ - 0.004_072_046_8 * s_,
        a: 1.977_998_495_1 * l_ - 2.428_592_205_0 * m_ + 0.450_593_709_9 * s_,
        b: 0.025_904_037_1 * l_ + 0.782_771_766_2 * m_ - 0.808_675_766_0 * s_,
        alpha: f64::from(color.a) / 255.0,
    }
}

/// Convert an [`OklabColor`] back into [`PaintColor`] with sRGB gamut clamping.
pub fn oklab_to_paint_color(lab: OklabColor) -> PaintColor {
    let l_ = lab.l + 0.396_337_777_4 * lab.a + 0.215_803_757_3 * lab.b;
    let m_ = lab.l - 0.105_561_345_8 * lab.a - 0.063_854_172_8 * lab.b;
    let s_ = lab.l - 0.089_484_177_5 * lab.a - 1.291_485_548_0 * lab.b;

    let l_cone = l_ * l_ * l_;
    let m_cone = m_ * m_ * m_;
    let s_cone = s_ * s_ * s_;

    let r = 4.076_741_662_1 * l_cone - 3.307_711_591_3 * m_cone + 0.230_969_929_2 * s_cone;
    let g = -1.268_438_004_6 * l_cone + 2.609_757_401_1 * m_cone - 0.341_319_396_5 * s_cone;
    let b = -0.004_196_086_3 * l_cone - 0.703_418_614_7 * m_cone + 1.707_614_701_0 * s_cone;

    let alpha = if lab.alpha.is_finite() {
        (lab.alpha * 255.0).round().clamp(0.0, 255.0) as u8
    } else {
        255
    };

    PaintColor::rgba(
        linear_to_srgb_u8(r),
        linear_to_srgb_u8(g),
        linear_to_srgb_u8(b),
        alpha,
    )
}

/// Convert [`OklabColor`] to polar [`OklchColor`].
pub fn oklab_to_oklch(lab: OklabColor) -> OklchColor {
    let c = lab.a.hypot(lab.b);
    let h_rad = if c < 1e-7 { 0.0 } else { lab.b.atan2(lab.a) };
    OklchColor {
        l: lab.l,
        c,
        h_rad,
        alpha: lab.alpha,
    }
}

/// Convert polar [`OklchColor`] back to Cartesian [`OklabColor`].
pub fn oklch_to_oklab(lch: OklchColor) -> OklabColor {
    let (sin_h, cos_h) = lch.h_rad.sin_cos();
    OklabColor {
        l: lch.l,
        a: lch.c * cos_h,
        b: lch.c * sin_h,
        alpha: lch.alpha,
    }
}

/// Interpolate between two [`PaintColor`] values in the requested [`ColorInterpolationSpace`].
pub fn interpolate_paint_color(
    c0: PaintColor,
    c1: PaintColor,
    t: f64,
    space: ColorInterpolationSpace,
) -> PaintColor {
    let k = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if k <= 0.0 {
        return c0;
    }
    if k >= 1.0 {
        return c1;
    }

    match space {
        ColorInterpolationSpace::Srgb => c0.lerp(c1, k),
        ColorInterpolationSpace::LinearSrgb => {
            let r0 = srgb_u8_to_linear(c0.r);
            let g0 = srgb_u8_to_linear(c0.g);
            let b0 = srgb_u8_to_linear(c0.b);
            let r1 = srgb_u8_to_linear(c1.r);
            let g1 = srgb_u8_to_linear(c1.g);
            let b1 = srgb_u8_to_linear(c1.b);
            let a = (f64::from(c0.a) + (f64::from(c1.a) - f64::from(c0.a)) * k)
                .round()
                .clamp(0.0, 255.0) as u8;
            PaintColor::rgba(
                linear_to_srgb_u8(r0 + (r1 - r0) * k),
                linear_to_srgb_u8(g0 + (g1 - g0) * k),
                linear_to_srgb_u8(b0 + (b1 - b0) * k),
                a,
            )
        }
        ColorInterpolationSpace::Oklab => {
            let lab0 = paint_color_to_oklab(c0);
            let lab1 = paint_color_to_oklab(c1);
            let mixed = OklabColor {
                l: lab0.l + (lab1.l - lab0.l) * k,
                a: lab0.a + (lab1.a - lab0.a) * k,
                b: lab0.b + (lab1.b - lab0.b) * k,
                alpha: lab0.alpha + (lab1.alpha - lab0.alpha) * k,
            };
            oklab_to_paint_color(mixed)
        }
        ColorInterpolationSpace::Oklch => {
            let lch0 = oklab_to_oklch(paint_color_to_oklab(c0));
            let lch1 = oklab_to_oklch(paint_color_to_oklab(c1));
            // When either endpoint is nearly achromatic, hold the chromatic endpoint's hue.
            let h = if lch0.c < 1e-4 {
                lch1.h_rad
            } else if lch1.c < 1e-4 {
                lch0.h_rad
            } else {
                let mut delta = lch1.h_rad - lch0.h_rad;
                if delta > PI {
                    delta -= TAU;
                } else if delta < -PI {
                    delta += TAU;
                }
                lch0.h_rad + delta * k
            };
            let mixed = OklchColor {
                l: lch0.l + (lch1.l - lch0.l) * k,
                c: lch0.c + (lch1.c - lch0.c) * k,
                h_rad: h,
                alpha: lch0.alpha + (lch1.alpha - lch0.alpha) * k,
            };
            oklab_to_paint_color(oklch_to_oklab(mixed))
        }
    }
}

/// Interpolate a 3-stop color scale (`min_color` -> `mid_color` -> `max_color`).
#[allow(clippy::too_many_arguments)]
pub fn interpolate_paint_color_3(
    value: f64,
    min_val: f64,
    mid_val: f64,
    max_val: f64,
    min_color: PaintColor,
    mid_color: PaintColor,
    max_color: PaintColor,
    space: ColorInterpolationSpace,
) -> (PaintColor, f64) {
    if !value.is_finite() || !min_val.is_finite() || !max_val.is_finite() {
        return (mid_color, 0.5);
    }
    let (lo, hi) = if min_val <= max_val {
        (min_val, max_val)
    } else {
        (max_val, min_val)
    };
    let total_span = hi - lo;
    if total_span.abs() <= EPS {
        return (mid_color, 0.5);
    }
    let normalized = ((value - lo) / total_span).clamp(0.0, 1.0);
    if value <= lo {
        return (min_color, 0.0);
    }
    if value >= hi {
        return (max_color, 1.0);
    }
    let clamped_mid = if mid_val.is_finite() {
        mid_val.clamp(lo, hi)
    } else {
        (lo + hi) * 0.5
    };
    if value <= clamped_mid {
        let low_span = clamped_mid - lo;
        if low_span.abs() <= EPS {
            (mid_color, normalized)
        } else {
            let local_t = ((value - lo) / low_span).clamp(0.0, 1.0);
            (
                interpolate_paint_color(min_color, mid_color, local_t, space),
                normalized,
            )
        }
    } else {
        let high_span = hi - clamped_mid;
        if high_span.abs() <= EPS {
            (max_color, normalized)
        } else {
            let local_t = ((value - clamped_mid) / high_span).clamp(0.0, 1.0);
            (
                interpolate_paint_color(mid_color, max_color, local_t, space),
                normalized,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// WCAG 2.1 Relative Luminance & Automatic Contrast Text Flip
// ---------------------------------------------------------------------------

/// WCAG 2.1 contrast conformance tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WcagContrastLevel {
    /// Contrast ratio below 3.0:1.
    Fail,
    /// Meets WCAG AA for large text (>= 3.0:1).
    AaLarge,
    /// Meets WCAG AA for normal body text (>= 4.5:1).
    Aa,
    /// Meets WCAG AAA for normal body text (>= 7.0:1).
    Aaa,
}

impl WcagContrastLevel {
    pub fn from_ratio(ratio: f64) -> Self {
        if ratio >= 7.0 {
            Self::Aaa
        } else if ratio >= 4.5 {
            Self::Aa
        } else if ratio >= 3.0 {
            Self::AaLarge
        } else {
            Self::Fail
        }
    }
}

/// Compute WCAG 2.1 relative luminance in `[0.0, 1.0]`.
pub fn relative_luminance(color: PaintColor) -> f64 {
    let r = srgb_u8_to_linear(color.r);
    let g = srgb_u8_to_linear(color.g);
    let b = srgb_u8_to_linear(color.b);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Alpha-composite a foreground color onto an opaque backdrop color (`src-over`).
pub fn composite_over(fg: PaintColor, backdrop: PaintColor) -> PaintColor {
    if fg.a == 255 {
        return fg;
    }
    if fg.a == 0 {
        return backdrop;
    }
    let a = f64::from(fg.a) / 255.0;
    let inv = 1.0 - a;
    let mix = |f: u8, b: u8| -> u8 {
        (f64::from(f) * a + f64::from(b) * inv)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    PaintColor::rgb(
        mix(fg.r, backdrop.r),
        mix(fg.g, backdrop.g),
        mix(fg.b, backdrop.b),
    )
}

/// Compute WCAG 2.1 contrast ratio in `[1.0, 21.0]` between `fg` and `bg`.
///
/// Semi-transparent `bg` is composited over white before luminance calculation, and
/// semi-transparent `fg` is composited over the resolved `bg`.
pub fn wcag_contrast_ratio(fg: PaintColor, bg: PaintColor) -> f64 {
    let resolved_bg = composite_over(bg, PaintColor::WHITE);
    let resolved_fg = composite_over(fg, resolved_bg);
    let l1 = relative_luminance(resolved_fg);
    let l2 = relative_luminance(resolved_bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

/// Policy controlling how cell text color adapts to color-scale or data-bar fills.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ContrastTextPolicy {
    /// Leave the cell's original text color untouched.
    KeepOriginal,
    /// Flip to pure black or pure white when original text fails `min_ratio` (default 4.5:1).
    AutoBlackOrWhite { min_ratio: f64 },
    /// Choose between custom `dark_text` and `light_text` candidates to maximize WCAG contrast
    /// whenever the existing text falls below `min_ratio`.
    PreferCustom {
        dark_text: PaintColor,
        light_text: PaintColor,
        min_ratio: f64,
    },
}

impl Default for ContrastTextPolicy {
    fn default() -> Self {
        Self::AutoBlackOrWhite { min_ratio: 4.5 }
    }
}

/// Outcome of automatic WCAG contrast resolution for a cell background.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContrastTextResolution {
    pub text_color: PaintColor,
    pub flipped: bool,
    pub contrast_ratio: f64,
    pub level: WcagContrastLevel,
}

/// Resolve the optimal readable text color over `bg_color` under `policy`.
pub fn choose_contrasting_text_color(
    bg_color: PaintColor,
    original_text: PaintColor,
    policy: ContrastTextPolicy,
) -> ContrastTextResolution {
    let orig_ratio = wcag_contrast_ratio(original_text, bg_color);
    match policy {
        ContrastTextPolicy::KeepOriginal => ContrastTextResolution {
            text_color: original_text,
            flipped: false,
            contrast_ratio: orig_ratio,
            level: WcagContrastLevel::from_ratio(orig_ratio),
        },
        ContrastTextPolicy::AutoBlackOrWhite { min_ratio } => {
            let threshold = if min_ratio.is_finite() && min_ratio >= 1.0 {
                min_ratio
            } else {
                4.5
            };
            if orig_ratio >= threshold {
                return ContrastTextResolution {
                    text_color: original_text,
                    flipped: false,
                    contrast_ratio: orig_ratio,
                    level: WcagContrastLevel::from_ratio(orig_ratio),
                };
            }
            let dark = PaintColor::rgb(17, 24, 39);
            let light = PaintColor::WHITE;
            let dark_ratio = wcag_contrast_ratio(dark, bg_color);
            let light_ratio = wcag_contrast_ratio(light, bg_color);
            let (chosen, ratio) = if light_ratio > dark_ratio {
                (light, light_ratio)
            } else {
                (dark, dark_ratio)
            };
            ContrastTextResolution {
                text_color: chosen,
                flipped: chosen != original_text,
                contrast_ratio: ratio,
                level: WcagContrastLevel::from_ratio(ratio),
            }
        }
        ContrastTextPolicy::PreferCustom {
            dark_text,
            light_text,
            min_ratio,
        } => {
            let threshold = if min_ratio.is_finite() && min_ratio >= 1.0 {
                min_ratio
            } else {
                4.5
            };
            if orig_ratio >= threshold {
                return ContrastTextResolution {
                    text_color: original_text,
                    flipped: false,
                    contrast_ratio: orig_ratio,
                    level: WcagContrastLevel::from_ratio(orig_ratio),
                };
            }
            let dark_ratio = wcag_contrast_ratio(dark_text, bg_color);
            let light_ratio = wcag_contrast_ratio(light_text, bg_color);
            let (chosen, ratio) = if light_ratio > dark_ratio {
                (light_text, light_ratio)
            } else {
                (dark_text, dark_ratio)
            };
            ContrastTextResolution {
                text_color: chosen,
                flipped: chosen != original_text,
                contrast_ratio: ratio,
                level: WcagContrastLevel::from_ratio(ratio),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Statistical Bounds & Percentile Resolution
// ---------------------------------------------------------------------------

/// Threshold specification for Data Bar endpoints and Color Scale stops.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ScaleBound {
    /// Minimum observed finite value in the target range.
    AutoMin,
    /// Maximum observed finite value in the target range.
    AutoMax,
    /// Explicit numeric constant.
    Number(f64),
    /// Linear fraction `p` in `[0.0, 100.0]` between observed `min` and `max`:
    /// `min + (max - min) * (p / 100.0)`.
    Percent(f64),
    /// Linearly interpolated R-7 sample percentile `p` in `[0.0, 100.0]`.
    Percentile(f64),
}

/// Compute the R-7 linearly interpolated sample percentile (`p` in `[0.0, 100.0]`)
/// from an already-sorted slice of finite values.
pub fn compute_percentile_sorted(sorted: &[f64], p_0_to_100: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    if sorted.len() == 1 {
        return Some(sorted[0]);
    }
    let p = if p_0_to_100.is_finite() {
        p_0_to_100.clamp(0.0, 100.0) / 100.0
    } else {
        0.5
    };
    let idx = p * ((sorted.len() - 1) as f64);
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    let frac = idx - (lo as f64);
    if lo == hi || hi >= sorted.len() {
        Some(sorted[lo.min(sorted.len() - 1)])
    } else {
        Some(sorted[lo] + (sorted[hi] - sorted[lo]) * frac)
    }
}

/// Collect and sort finite values from a slice.
pub fn sorted_finite_values(values: &[f64]) -> Vec<f64> {
    let mut out: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    out.sort_by(f64::total_cmp);
    out
}

/// Resolve a [`ScaleBound`] against the sorted finite values of a range.
pub fn resolve_scale_bound(bound: ScaleBound, sorted_values: &[f64]) -> Option<f64> {
    match bound {
        ScaleBound::Number(v) => v.is_finite().then_some(v),
        ScaleBound::AutoMin => sorted_values.first().copied(),
        ScaleBound::AutoMax => sorted_values.last().copied(),
        ScaleBound::Percent(p) => {
            let (&lo, &hi) = (sorted_values.first()?, sorted_values.last()?);
            let frac = if p.is_finite() {
                p.clamp(0.0, 100.0) / 100.0
            } else {
                0.5
            };
            Some(lo + (hi - lo) * frac)
        }
        ScaleBound::Percentile(p) => compute_percentile_sorted(sorted_values, p),
    }
}

// ---------------------------------------------------------------------------
// 2-Color & 3-Color Scale Specifications & Evaluation
// ---------------------------------------------------------------------------

/// Specification for a 2-color conditional gradient scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorScale2Spec {
    pub min_bound: ScaleBound,
    pub max_bound: ScaleBound,
    pub min_color: PaintColor,
    pub max_color: PaintColor,
    #[serde(default)]
    pub space: ColorInterpolationSpace,
    #[serde(default)]
    pub contrast_policy: ContrastTextPolicy,
    #[serde(default = "default_one_f32")]
    pub opacity: f32,
    #[serde(default)]
    pub corner_radius_px: f64,
}

fn default_one_f32() -> f32 {
    1.0
}

impl ColorScale2Spec {
    pub fn new(min_color: PaintColor, max_color: PaintColor) -> Self {
        Self {
            min_bound: ScaleBound::AutoMin,
            max_bound: ScaleBound::AutoMax,
            min_color,
            max_color,
            space: ColorInterpolationSpace::Oklab,
            contrast_policy: ContrastTextPolicy::default(),
            opacity: 1.0,
            corner_radius_px: 0.0,
        }
    }

    /// Clean white-to-blue corporate intensity heatmap.
    pub fn white_to_blue() -> Self {
        Self::new(PaintColor::rgb(245, 249, 255), PaintColor::rgb(29, 78, 216))
    }

    /// Clean white-to-emerald intensity heatmap.
    pub fn white_to_emerald() -> Self {
        Self::new(PaintColor::rgb(240, 253, 244), PaintColor::rgb(21, 128, 61))
    }

    /// Convert from `document_core::tables_pro::cond_format::ColorScale2`.
    pub fn from_cond_format(rule: &ColorScale2) -> Self {
        Self {
            min_bound: rule
                .min_value
                .map_or(ScaleBound::AutoMin, ScaleBound::Number),
            max_bound: rule
                .max_value
                .map_or(ScaleBound::AutoMax, ScaleBound::Number),
            min_color: PaintColor::from(rule.min_color),
            max_color: PaintColor::from(rule.max_color),
            space: ColorInterpolationSpace::Srgb,
            contrast_policy: ContrastTextPolicy::default(),
            opacity: 1.0,
            corner_radius_px: 0.0,
        }
    }
}

/// Specification for a 3-color conditional gradient scale (min -> mid -> max).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorScale3Spec {
    pub min_bound: ScaleBound,
    pub mid_bound: ScaleBound,
    pub max_bound: ScaleBound,
    pub min_color: PaintColor,
    pub mid_color: PaintColor,
    pub max_color: PaintColor,
    #[serde(default)]
    pub space: ColorInterpolationSpace,
    #[serde(default)]
    pub contrast_policy: ContrastTextPolicy,
    #[serde(default = "default_one_f32")]
    pub opacity: f32,
    #[serde(default)]
    pub corner_radius_px: f64,
}

impl ColorScale3Spec {
    pub fn new(min_color: PaintColor, mid_color: PaintColor, max_color: PaintColor) -> Self {
        Self {
            min_bound: ScaleBound::AutoMin,
            mid_bound: ScaleBound::Percentile(50.0),
            max_bound: ScaleBound::AutoMax,
            min_color,
            mid_color,
            max_color,
            space: ColorInterpolationSpace::Oklab,
            contrast_policy: ContrastTextPolicy::default(),
            opacity: 1.0,
            corner_radius_px: 0.0,
        }
    }

    /// Classic Excel/Hancom Red -> Yellow -> Green heatmap.
    pub fn red_yellow_green() -> Self {
        Self::new(
            PaintColor::rgb(248, 105, 107),
            PaintColor::rgb(255, 235, 132),
            PaintColor::rgb(99, 190, 123),
        )
    }

    /// Reversed Green -> Yellow -> Red risk/cost heatmap.
    pub fn green_yellow_red() -> Self {
        Self::new(
            PaintColor::rgb(99, 190, 123),
            PaintColor::rgb(255, 235, 132),
            PaintColor::rgb(248, 105, 107),
        )
    }

    /// Diverging Blue -> White -> Red delta scale (ideal for variance / YoY tables).
    pub fn blue_white_red() -> Self {
        Self::new(
            PaintColor::rgb(37, 99, 235),
            PaintColor::rgb(255, 255, 255),
            PaintColor::rgb(220, 38, 38),
        )
    }

    /// Perceptually uniform deep-indigo -> teal -> gold heatmap.
    pub fn viridis_like() -> Self {
        Self::new(
            PaintColor::rgb(68, 1, 84),
            PaintColor::rgb(33, 145, 140),
            PaintColor::rgb(253, 231, 37),
        )
    }

    /// Convert from `document_core::tables_pro::cond_format::ColorScale3`.
    pub fn from_cond_format(rule: &ColorScale3) -> Self {
        Self {
            min_bound: rule
                .min_value
                .map_or(ScaleBound::AutoMin, ScaleBound::Number),
            mid_bound: rule
                .mid_value
                .map_or(ScaleBound::Percent(50.0), ScaleBound::Number),
            max_bound: rule
                .max_value
                .map_or(ScaleBound::AutoMax, ScaleBound::Number),
            min_color: PaintColor::from(rule.min_color),
            mid_color: PaintColor::from(rule.mid_color),
            max_color: PaintColor::from(rule.max_color),
            space: ColorInterpolationSpace::Srgb,
            contrast_policy: ContrastTextPolicy::default(),
            opacity: 1.0,
            corner_radius_px: 0.0,
        }
    }
}

/// Unified 2-color or 3-color scale specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "stops", rename_all = "camelCase")]
pub enum ColorScaleSpec {
    Two(ColorScale2Spec),
    Three(ColorScale3Spec),
}

impl ColorScaleSpec {
    pub fn opacity(&self) -> f32 {
        match self {
            Self::Two(s) => s.opacity,
            Self::Three(s) => s.opacity,
        }
    }

    pub fn corner_radius_px(&self) -> f64 {
        match self {
            Self::Two(s) => s.corner_radius_px,
            Self::Three(s) => s.corner_radius_px,
        }
    }
}

/// Resolved color-scale evaluation for a single cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedColorScaleCell {
    pub row: usize,
    pub col: usize,
    pub value: f64,
    pub normalized_t: f64,
    pub fill_color: PaintColor,
    pub text_resolution: ContrastTextResolution,
}

/// Evaluate a [`ColorScaleSpec`] over a batch of `(row, col, value)` samples.
pub fn evaluate_color_scale_range(
    spec: &ColorScaleSpec,
    samples: &[(usize, usize, f64)],
    default_text_color: PaintColor,
) -> Vec<ResolvedColorScaleCell> {
    let raw_vals: Vec<f64> = samples.iter().map(|&(_, _, v)| v).collect();
    let sorted = sorted_finite_values(&raw_vals);
    if sorted.is_empty() {
        return Vec::new();
    }

    match spec {
        ColorScaleSpec::Two(s) => {
            let min_v = resolve_scale_bound(s.min_bound, &sorted).unwrap_or(sorted[0]);
            let max_v =
                resolve_scale_bound(s.max_bound, &sorted).unwrap_or(sorted[sorted.len() - 1]);
            let (lo, hi) = if min_v <= max_v {
                (min_v, max_v)
            } else {
                (max_v, min_v)
            };
            let span = hi - lo;
            let mut out = Vec::with_capacity(samples.len());
            for &(row, col, value) in samples {
                if !value.is_finite() {
                    continue;
                }
                let t = if span.abs() <= EPS {
                    0.5
                } else {
                    ((value - lo) / span).clamp(0.0, 1.0)
                };
                let fill_color = interpolate_paint_color(s.min_color, s.max_color, t, s.space);
                let fill_with_alpha = apply_opacity_to_color(fill_color, s.opacity);
                let text_resolution = choose_contrasting_text_color(
                    fill_with_alpha,
                    default_text_color,
                    s.contrast_policy,
                );
                out.push(ResolvedColorScaleCell {
                    row,
                    col,
                    value,
                    normalized_t: t,
                    fill_color: fill_with_alpha,
                    text_resolution,
                });
            }
            out
        }
        ColorScaleSpec::Three(s) => {
            let min_v = resolve_scale_bound(s.min_bound, &sorted).unwrap_or(sorted[0]);
            let max_v =
                resolve_scale_bound(s.max_bound, &sorted).unwrap_or(sorted[sorted.len() - 1]);
            let (lo, hi) = if min_v <= max_v {
                (min_v, max_v)
            } else {
                (max_v, min_v)
            };
            let mid_v = resolve_scale_bound(s.mid_bound, &sorted)
                .unwrap_or((lo + hi) * 0.5)
                .clamp(lo, hi);

            let mut out = Vec::with_capacity(samples.len());
            for &(row, col, value) in samples {
                if !value.is_finite() {
                    continue;
                }
                let (fill_color, normalized_t) = interpolate_paint_color_3(
                    value,
                    lo,
                    mid_v,
                    hi,
                    s.min_color,
                    s.mid_color,
                    s.max_color,
                    s.space,
                );
                let fill_with_alpha = apply_opacity_to_color(fill_color, s.opacity);
                let text_resolution = choose_contrasting_text_color(
                    fill_with_alpha,
                    default_text_color,
                    s.contrast_policy,
                );
                out.push(ResolvedColorScaleCell {
                    row,
                    col,
                    value,
                    normalized_t,
                    fill_color: fill_with_alpha,
                    text_resolution,
                });
            }
            out
        }
    }
}

/// Emit Paint IR v2 commands painting a color-scale background fill inside `cell_rect`.
pub fn emit_color_scale_commands(
    cell_rect: RectPx,
    fill_color: PaintColor,
    corner_radius_px: f64,
) -> Vec<PaintCommand> {
    if !is_valid_positive_rect(cell_rect) || fill_color.a == 0 {
        return Vec::new();
    }
    let radius = if corner_radius_px.is_finite() && corner_radius_px > 0.0 {
        corner_radius_px
            .min(cell_rect.width * 0.5)
            .min(cell_rect.height * 0.5)
    } else {
        0.0
    };
    if radius > 0.25 {
        let path = VectorPath::from_rounded_rect(
            cell_rect.x,
            cell_rect.y,
            cell_rect.width,
            cell_rect.height,
            radius,
            radius,
        );
        vec![PaintCommand::FillPath {
            path,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(fill_color),
        }]
    } else {
        vec![PaintCommand::FillRect {
            rect: cell_rect,
            brush: PaintBrush::solid(fill_color),
        }]
    }
}

// ---------------------------------------------------------------------------
// In-Cell Data Bars
// ---------------------------------------------------------------------------

/// Visual fill style for an in-cell Data Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DataBarFillMode {
    Solid,
    #[default]
    Gradient,
}

/// How the zero axis is positioned when a range contains negative and/or positive values.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "value", rename_all = "camelCase")]
pub enum DataBarAxisMode {
    /// Automatic proportional split: `0.0` if all non-negative, `1.0` if all non-positive,
    /// otherwise `|min| / (max - min)`.
    #[default]
    Automatic,
    /// Center zero axis at 50% of the cell width; positive and negative halves each scale
    /// against `max(|min|, |max|)`.
    Midpoint,
    /// Suppress axis line and map `[min, max]` monotonically from left to right.
    None,
    /// Pin axis position to a fixed normalized fraction in `[0.0, 1.0]`.
    Fixed(f64),
}

/// Growth direction for positive data bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DataBarDirection {
    #[default]
    LeftToRight,
    RightToLeft,
}

/// Complete visual and scaling specification for an in-cell Data Bar rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBarSpec {
    pub fill_mode: DataBarFillMode,
    pub positive_color: PaintColor,
    /// Optional explicit gradient tip color for positive bars. When `None`, automatically
    /// lightens `positive_color` toward white for crisp Excel/Hancom gradient shading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positive_gradient_end: Option<PaintColor>,
    pub negative_color: PaintColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative_gradient_end: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positive_border: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub negative_border: Option<PaintColor>,
    pub border_width_px: f64,
    pub axis_mode: DataBarAxisMode,
    pub axis_color: PaintColor,
    pub axis_width_px: f64,
    pub axis_dashed: bool,
    pub min_bound: ScaleBound,
    pub max_bound: ScaleBound,
    pub direction: DataBarDirection,
    /// When `false`, cell value text should be hidden so only the bar is rendered.
    pub show_value: bool,
    /// Horizontal inner margin inside the cell rectangle (px).
    pub inset_x_px: f64,
    /// Vertical inner margin inside the cell rectangle (px).
    pub inset_y_px: f64,
    /// Fraction of available inner height occupied by the bar in `(0.0, 1.0]`.
    pub height_ratio: f64,
    pub corner_radius_px: f64,
    /// Minimum visible pixel width for non-zero values so tiny non-zero entries remain legible.
    pub min_nonzero_bar_px: f64,
    #[serde(default)]
    pub contrast_policy: ContrastTextPolicy,
}

impl Default for DataBarSpec {
    fn default() -> Self {
        Self::blue_gradient()
    }
}

impl DataBarSpec {
    /// Classic Excel/Hancom blue gradient bar with crimson negative split & dashed zero axis.
    pub fn blue_gradient() -> Self {
        Self {
            fill_mode: DataBarFillMode::Gradient,
            positive_color: PaintColor::rgb(99, 142, 198),
            positive_gradient_end: None,
            negative_color: PaintColor::rgb(220, 68, 68),
            negative_gradient_end: None,
            positive_border: Some(PaintColor::rgb(59, 102, 158)),
            negative_border: Some(PaintColor::rgb(180, 40, 40)),
            border_width_px: 0.75,
            axis_mode: DataBarAxisMode::Automatic,
            axis_color: PaintColor::rgb(55, 65, 81),
            axis_width_px: 1.0,
            axis_dashed: true,
            min_bound: ScaleBound::AutoMin,
            max_bound: ScaleBound::AutoMax,
            direction: DataBarDirection::LeftToRight,
            show_value: true,
            inset_x_px: 2.0,
            inset_y_px: 2.0,
            height_ratio: 0.82,
            corner_radius_px: 1.5,
            min_nonzero_bar_px: 1.0,
            contrast_policy: ContrastTextPolicy::KeepOriginal,
        }
    }

    /// Solid emerald bar preset (clean flat corporate aesthetic).
    pub fn emerald_solid() -> Self {
        Self {
            fill_mode: DataBarFillMode::Solid,
            positive_color: PaintColor::rgb(34, 160, 107),
            positive_border: None,
            negative_color: PaintColor::rgb(225, 65, 65),
            negative_border: None,
            ..Self::blue_gradient()
        }
    }

    /// Construct from `document_core::tables_pro::cond_format::DataBarRule`.
    pub fn from_cond_format_rule(rule: &DataBarRule) -> Self {
        let pos = PaintColor::from(rule.fill_color);
        let neg = rule
            .negative_color
            .map_or(PaintColor::rgb(220, 68, 68), PaintColor::from);
        let border = rule.border_color.map(PaintColor::from);
        Self {
            fill_mode: if rule.gradient {
                DataBarFillMode::Gradient
            } else {
                DataBarFillMode::Solid
            },
            positive_color: pos,
            positive_gradient_end: None,
            negative_color: neg,
            negative_gradient_end: None,
            positive_border: border,
            negative_border: border.map(|_| neg.darken(0.2)),
            border_width_px: 0.75,
            axis_mode: DataBarAxisMode::Automatic,
            axis_color: PaintColor::rgb(55, 65, 81),
            axis_width_px: 1.0,
            axis_dashed: true,
            min_bound: rule
                .min_value
                .map_or(ScaleBound::AutoMin, ScaleBound::Number),
            max_bound: rule
                .max_value
                .map_or(ScaleBound::AutoMax, ScaleBound::Number),
            direction: DataBarDirection::LeftToRight,
            show_value: rule.show_value,
            inset_x_px: 2.0,
            inset_y_px: 2.0,
            height_ratio: 0.82,
            corner_radius_px: 1.5,
            min_nonzero_bar_px: 1.0,
            contrast_policy: ContrastTextPolicy::KeepOriginal,
        }
    }
}

/// Resolved geometry for the zero-baseline vertical axis line inside a Data Bar cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBarAxisGeometry {
    pub x: f64,
    pub y1: f64,
    pub y2: f64,
    /// Normalized axis position in `[0.0, 1.0]` relative to the inner track width.
    pub normalized_position: f64,
    pub visible: bool,
}

/// Fully resolved geometric and color plan for a single in-cell Data Bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBarGeometry {
    pub cell_rect: RectPx,
    pub track_rect: RectPx,
    pub bar_rect: RectPx,
    pub axis: DataBarAxisGeometry,
    pub value: f64,
    /// Bar width as a fraction of the total track width in `[0.0, 1.0]`.
    pub ratio: f64,
    pub negative: bool,
    pub fill_color: PaintColor,
    pub gradient_end_color: PaintColor,
    pub border_color: Option<PaintColor>,
    pub fill_mode: DataBarFillMode,
    pub direction: DataBarDirection,
    pub show_value: bool,
    pub suppress_value_text: bool,
    pub text_resolution: Option<ContrastTextResolution>,
}

/// Resolved data-bar evaluation entry for a specific `(row, col)` cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedDataBarCell {
    pub row: usize,
    pub col: usize,
    pub geometry: DataBarGeometry,
}

/// Compute the inner track rectangle for a Data Bar after applying clamped cell insets.
pub fn compute_data_bar_track_rect(cell_rect: RectPx, spec: &DataBarSpec) -> RectPx {
    let w = if cell_rect.width.is_finite() {
        cell_rect.width.max(0.0)
    } else {
        0.0
    };
    let h = if cell_rect.height.is_finite() {
        cell_rect.height.max(0.0)
    } else {
        0.0
    };
    let x = if cell_rect.x.is_finite() {
        cell_rect.x
    } else {
        0.0
    };
    let y = if cell_rect.y.is_finite() {
        cell_rect.y
    } else {
        0.0
    };

    let ix = if spec.inset_x_px.is_finite() {
        spec.inset_x_px.max(0.0).min(w * 0.45)
    } else {
        0.0
    };
    let iy = if spec.inset_y_px.is_finite() {
        spec.inset_y_px.max(0.0).min(h * 0.45)
    } else {
        0.0
    };
    let inner_w = (w - 2.0 * ix).max(0.0);
    let avail_h = (h - 2.0 * iy).max(0.0);
    let h_ratio = if spec.height_ratio.is_finite() {
        spec.height_ratio.clamp(0.15, 1.0)
    } else {
        0.82
    };
    let bar_h = avail_h * h_ratio;
    let bar_y = y + iy + (avail_h - bar_h) * 0.5;
    RectPx {
        x: x + ix,
        y: bar_y,
        width: inner_w,
        height: bar_h,
    }
}

/// Compute exact axis and bar geometry for a single numeric `value` given resolved `(min_val, max_val)`.
pub fn compute_data_bar_geometry(
    cell_rect: RectPx,
    value: f64,
    min_val: f64,
    max_val: f64,
    spec: &DataBarSpec,
    default_text_color: PaintColor,
) -> DataBarGeometry {
    let track = compute_data_bar_track_rect(cell_rect, spec);
    let safe_val = if value.is_finite() { value } else { 0.0 };
    let lo_raw = if min_val.is_finite() { min_val } else { 0.0 };
    let hi_raw = if max_val.is_finite() { max_val } else { 0.0 };
    let (lo_in, hi_in) = if lo_raw <= hi_raw {
        (lo_raw, hi_raw)
    } else {
        (hi_raw, lo_raw)
    };

    // Standard Excel/Hancom automatic axis includes 0 when computing positive/negative spans.
    let (eff_min, eff_max) = match spec.axis_mode {
        DataBarAxisMode::None => (lo_in, hi_in),
        DataBarAxisMode::Automatic | DataBarAxisMode::Midpoint | DataBarAxisMode::Fixed(_) => {
            (lo_in.min(0.0), hi_in.max(0.0))
        }
    };

    let span = (eff_max - eff_min).abs();
    let clamped = safe_val.clamp(eff_min, eff_max);

    // Compute normalized axis position in LTR coordinates `[0.0, 1.0]`.
    let (axis_pos_ltr, axis_visible, is_negative, ratio) = match spec.axis_mode {
        DataBarAxisMode::None => {
            let r = if span <= EPS {
                0.0
            } else {
                ((clamped - eff_min) / span).clamp(0.0, 1.0)
            };
            (0.0, false, safe_val < 0.0, r)
        }
        DataBarAxisMode::Automatic => {
            if eff_min >= 0.0 {
                let r = if span <= EPS {
                    0.0
                } else {
                    (clamped / span).clamp(0.0, 1.0)
                };
                (0.0, false, false, r)
            } else if eff_max <= 0.0 {
                let r = if span <= EPS {
                    0.0
                } else {
                    (clamped.abs() / span).clamp(0.0, 1.0)
                };
                (1.0, true, clamped < 0.0, r)
            } else {
                let zero_frac = (-eff_min / span).clamp(0.0, 1.0);
                let r = (clamped.abs() / span).clamp(0.0, 1.0);
                (zero_frac, true, clamped < 0.0, r)
            }
        }
        DataBarAxisMode::Midpoint => {
            let half_max = eff_min.abs().max(eff_max.abs());
            let r = if half_max <= EPS {
                0.0
            } else {
                (clamped.abs() / half_max).clamp(0.0, 1.0) * 0.5
            };
            (0.5, true, clamped < 0.0, r)
        }
        DataBarAxisMode::Fixed(pos) => {
            let axis_p = if pos.is_finite() {
                pos.clamp(0.0, 1.0)
            } else {
                0.5
            };
            if clamped < 0.0 {
                let neg_span = eff_min.abs();
                let r = if neg_span <= EPS {
                    0.0
                } else {
                    (clamped.abs() / neg_span).clamp(0.0, 1.0) * axis_p
                };
                (axis_p, true, true, r)
            } else {
                let pos_span = eff_max.abs();
                let r = if pos_span <= EPS {
                    0.0
                } else {
                    (clamped / pos_span).clamp(0.0, 1.0) * (1.0 - axis_p)
                };
                (axis_p, true, false, r)
            }
        }
    };

    // Flip axis horizontally when RightToLeft is active.
    let axis_pos = match spec.direction {
        DataBarDirection::LeftToRight => axis_pos_ltr,
        DataBarDirection::RightToLeft => 1.0 - axis_pos_ltr,
    };

    let axis_x = track.x + track.width * axis_pos;
    let raw_bar_w = track.width * ratio;
    let min_px = if spec.min_nonzero_bar_px.is_finite() && spec.min_nonzero_bar_px > 0.0 {
        spec.min_nonzero_bar_px
    } else {
        0.0
    };
    let bar_w_prelim = if ratio > EPS {
        raw_bar_w.max(min_px)
    } else {
        0.0
    };

    // Positive extends rightward in LTR (leftward in RTL); negative extends opposite.
    let extends_right = match spec.direction {
        DataBarDirection::LeftToRight => !is_negative,
        DataBarDirection::RightToLeft => is_negative,
    };

    let (bar_x, bar_w) = if extends_right {
        let max_avail = (track.x + track.width - axis_x).max(0.0);
        (axis_x, bar_w_prelim.min(max_avail))
    } else {
        let max_avail = (axis_x - track.x).max(0.0);
        let w = bar_w_prelim.min(max_avail);
        ((axis_x - w).max(track.x), w)
    };

    let fill_color = if is_negative {
        spec.negative_color
    } else {
        spec.positive_color
    };
    let gradient_end_color = if is_negative {
        spec.negative_gradient_end
            .unwrap_or_else(|| fill_color.lighten(0.72))
    } else {
        spec.positive_gradient_end
            .unwrap_or_else(|| fill_color.lighten(0.72))
    };
    let border_color = if is_negative {
        spec.negative_border
    } else {
        spec.positive_border
    };

    let bar_rect = RectPx {
        x: bar_x,
        y: track.y,
        width: bar_w.max(0.0),
        height: track.height.max(0.0),
    };

    let text_resolution = if spec.show_value {
        // Only apply contrast flip if bar covers a substantial part of the cell width.
        if ratio >= 0.45 {
            Some(choose_contrasting_text_color(
                fill_color,
                default_text_color,
                spec.contrast_policy,
            ))
        } else {
            None
        }
    } else {
        None
    };

    let axis_y1 = if cell_rect.y.is_finite() {
        (cell_rect.y + 1.0).min(track.y)
    } else {
        track.y
    };
    let axis_y2 = if cell_rect.y.is_finite() && cell_rect.height.is_finite() {
        (cell_rect.y + cell_rect.height - 1.0).max(track.y + track.height)
    } else {
        track.y + track.height
    };

    DataBarGeometry {
        cell_rect,
        track_rect: track,
        bar_rect,
        axis: DataBarAxisGeometry {
            x: axis_x,
            y1: axis_y1.min(axis_y2),
            y2: axis_y1.max(axis_y2),
            normalized_position: axis_pos,
            visible: axis_visible && track.width > EPS && track.height > EPS,
        },
        value: safe_val,
        ratio,
        negative: is_negative,
        fill_color,
        gradient_end_color,
        border_color,
        fill_mode: spec.fill_mode,
        direction: spec.direction,
        show_value: spec.show_value,
        suppress_value_text: !spec.show_value,
        text_resolution,
    }
}

/// Construct a [`DataBarGeometry`] directly from a pre-evaluated
/// `document_core::tables_pro::cond_format::DataBarFill`.
pub fn compute_data_bar_geometry_from_fill(
    cell_rect: RectPx,
    fill: &DataBarFill,
) -> DataBarGeometry {
    let mut spec = DataBarSpec::blue_gradient();
    spec.fill_mode = if fill.gradient {
        DataBarFillMode::Gradient
    } else {
        DataBarFillMode::Solid
    };
    spec.show_value = fill.show_value;
    let color = PaintColor::from(fill.fill_color);
    if fill.negative {
        spec.negative_color = color;
        spec.negative_border = fill.border_color.map(PaintColor::from);
    } else {
        spec.positive_color = color;
        spec.positive_border = fill.border_color.map(PaintColor::from);
    }

    let track = compute_data_bar_track_rect(cell_rect, &spec);
    let axis_pos = if fill.axis_position.is_finite() {
        fill.axis_position.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let ratio = if fill.ratio.is_finite() {
        fill.ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let axis_x = track.x + track.width * axis_pos;
    let bar_w_raw = track.width * ratio;

    let (bar_x, bar_w) = if fill.negative {
        let max_avail = (axis_x - track.x).max(0.0);
        let w = bar_w_raw.min(max_avail);
        ((axis_x - w).max(track.x), w)
    } else {
        let max_avail = (track.x + track.width - axis_x).max(0.0);
        (axis_x, bar_w_raw.min(max_avail))
    };

    let bar_rect = RectPx {
        x: bar_x,
        y: track.y,
        width: bar_w.max(0.0),
        height: track.height.max(0.0),
    };
    let axis_visible = axis_pos > 1e-4 && axis_pos < 1.0 - 1e-4 || fill.negative;

    DataBarGeometry {
        cell_rect,
        track_rect: track,
        bar_rect,
        axis: DataBarAxisGeometry {
            x: axis_x,
            y1: track.y,
            y2: track.y + track.height,
            normalized_position: axis_pos,
            visible: axis_visible && track.width > EPS && track.height > EPS,
        },
        value: if fill.negative { -ratio } else { ratio },
        ratio,
        negative: fill.negative,
        fill_color: color,
        gradient_end_color: color.lighten(0.72),
        border_color: fill.border_color.map(PaintColor::from),
        fill_mode: spec.fill_mode,
        direction: DataBarDirection::LeftToRight,
        show_value: fill.show_value,
        suppress_value_text: !fill.show_value,
        text_resolution: None,
    }
}

/// Evaluate a [`DataBarSpec`] across a batch of `(row, col, cell_rect, value)` cells.
pub fn evaluate_data_bar_range(
    spec: &DataBarSpec,
    cells: &[(usize, usize, RectPx, f64)],
    default_text_color: PaintColor,
) -> Vec<ResolvedDataBarCell> {
    let raw_vals: Vec<f64> = cells.iter().map(|&(_, _, _, v)| v).collect();
    let sorted = sorted_finite_values(&raw_vals);
    if sorted.is_empty() {
        return Vec::new();
    }
    let min_v = resolve_scale_bound(spec.min_bound, &sorted).unwrap_or(sorted[0]);
    let max_v = resolve_scale_bound(spec.max_bound, &sorted).unwrap_or(sorted[sorted.len() - 1]);

    let mut out = Vec::with_capacity(cells.len());
    for &(row, col, rect, value) in cells {
        if !value.is_finite() {
            continue;
        }
        let geometry =
            compute_data_bar_geometry(rect, value, min_v, max_v, spec, default_text_color);
        out.push(ResolvedDataBarCell { row, col, geometry });
    }
    out
}

/// Emit crisp Paint IR v2 commands for a resolved [`DataBarGeometry`]:
/// 1. Solid or directional linear-gradient bar fill (rounded or sharp rect).
/// 2. Optional crisp outline stroke matching the positive/negative border color.
/// 3. Optional zero-axis divider line (dashed or solid) when negative split is active.
pub fn emit_data_bar_commands(geom: &DataBarGeometry, spec: &DataBarSpec) -> Vec<PaintCommand> {
    let mut cmds = Vec::with_capacity(3);

    if is_valid_positive_rect(geom.bar_rect) {
        let extends_right = match geom.direction {
            DataBarDirection::LeftToRight => !geom.negative,
            DataBarDirection::RightToLeft => geom.negative,
        };
        let brush = match geom.fill_mode {
            DataBarFillMode::Solid => PaintBrush::solid(geom.fill_color),
            DataBarFillMode::Gradient => {
                let (x0, x1) = if extends_right {
                    (geom.bar_rect.x, geom.bar_rect.x + geom.bar_rect.width)
                } else {
                    (geom.bar_rect.x + geom.bar_rect.width, geom.bar_rect.x)
                };
                let cy = geom.bar_rect.y + geom.bar_rect.height * 0.5;
                PaintBrush::LinearGradient {
                    x0,
                    y0: cy,
                    x1,
                    y1: cy,
                    stops: vec![
                        GradientStop::new(0.0, geom.fill_color),
                        GradientStop::new(1.0, geom.gradient_end_color),
                    ],
                    spread: SpreadMode::Pad,
                }
            }
        };

        let radius = if spec.corner_radius_px.is_finite() && spec.corner_radius_px > 0.0 {
            spec.corner_radius_px
                .min(geom.bar_rect.width * 0.45)
                .min(geom.bar_rect.height * 0.45)
        } else {
            0.0
        };

        if radius > 0.25 {
            let path = VectorPath::from_rounded_rect(
                geom.bar_rect.x,
                geom.bar_rect.y,
                geom.bar_rect.width,
                geom.bar_rect.height,
                radius,
                radius,
            );
            cmds.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            });
            if let Some(border_color) = geom.border_color {
                let bw = if spec.border_width_px.is_finite() && spec.border_width_px > 0.0 {
                    spec.border_width_px
                } else {
                    0.75
                };
                cmds.push(PaintCommand::StrokePath {
                    path,
                    stroke: StrokeStyle {
                        width: bw,
                        dash_array: Vec::new(),
                        dash_offset: 0.0,
                        cap: LineCap::Butt,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    color: border_color,
                });
            }
        } else {
            cmds.push(PaintCommand::FillRect {
                rect: geom.bar_rect,
                brush,
            });
            if let Some(border_color) = geom.border_color {
                let bw = if spec.border_width_px.is_finite() && spec.border_width_px > 0.0 {
                    spec.border_width_px
                } else {
                    0.75
                };
                cmds.push(PaintCommand::StrokeRect {
                    rect: geom.bar_rect,
                    stroke: StrokeStyle::solid(bw),
                    color: border_color,
                });
            }
        }
    }

    if geom.axis.visible
        && geom.axis.x.is_finite()
        && geom.axis.y1.is_finite()
        && geom.axis.y2.is_finite()
        && (geom.axis.y2 - geom.axis.y1) > EPS
    {
        let aw = if spec.axis_width_px.is_finite() && spec.axis_width_px > 0.0 {
            spec.axis_width_px
        } else {
            1.0
        };
        let (stroke, border_style) = if spec.axis_dashed {
            (
                StrokeStyle::dashed(aw, vec![2.0, 1.5]),
                BorderLineStyle::Dot,
            )
        } else {
            (StrokeStyle::solid(aw), BorderLineStyle::Solid)
        };
        cmds.push(PaintCommand::StrokeLine {
            x1: geom.axis.x,
            y1: geom.axis.y1,
            x2: geom.axis.x,
            y2: geom.axis.y2,
            stroke,
            color: spec.axis_color,
            border_style,
        });
    }

    cmds
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

#[inline]
fn apply_opacity_to_color(color: PaintColor, opacity: f32) -> PaintColor {
    let op = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let a = ((f32::from(color.a) * op).round().clamp(0.0, 255.0)) as u8;
    color.with_alpha(a)
}

#[inline]
fn is_valid_positive_rect(r: RectPx) -> bool {
    r.x.is_finite()
        && r.y.is_finite()
        && r.width.is_finite()
        && r.height.is_finite()
        && r.width > EPS
        && r.height > EPS
}

/// Convert a [`ColorRef`] to [`PaintColor`] with explicit alpha.
#[inline]
pub const fn color_ref_with_alpha(c: ColorRef, alpha: u8) -> PaintColor {
    PaintColor::rgba(c.r, c.g, c.b, alpha)
}

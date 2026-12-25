//! Full color space, Office/Hancom theme, Porter-Duff compositing, and WCAG 2.1 contrast engine (Wave 13).
//!
//! Provides:
//! - Packed [`Color32`] (`0xAARRGGBB`, zero-cost `Copy`) with lossless [`ColorRef`] and
//!   HWP/Windows BGR `COLORREF` (`0x00BBGGRR`) conversions
//! - Exact IEC 61966-2-1 sRGB ↔ [`LinearRgb`] transfer functions
//! - [`Hsl`], [`Hsv`], [`Cmyk`] (PDF print workflow), CIE 1931 D65 [`Xyz`], and [`CieLab`]
//! - Perceptual color difference: CIE76 (`delta_e76`) and CIEDE2000 (`delta_e2000`, Sharma-Wu-Dalal 2005)
//! - Office / Hancom DrawingML transforms (`tint`, `shade`, `lum_mod`, `lum_off`, `sat_mod`, `sat_off`, `alpha`)
//!   and [`ThemePalette`] resolution
//! - Porter-Duff `src_over` alpha compositing
//! - WCAG 2.1 relative luminance, contrast ratio, conformance levels, and automatic high-contrast foreground solver

use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Packed 32-bit sRGB color stored as `0xAARRGGBB` (zero-cost `Copy`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[repr(transparent)]
pub struct Color32(pub u32);

impl Color32 {
    pub const TRANSPARENT: Self = Self(0x0000_0000);
    pub const BLACK: Self = Self(0xFF00_0000);
    pub const WHITE: Self = Self(0xFFFF_FFFF);
    pub const RED: Self = Self(0xFFFF_0000);
    pub const GREEN: Self = Self(0xFF00_FF00);
    pub const BLUE: Self = Self(0xFF00_00FF);
    pub const CYAN: Self = Self(0xFF00_FFFF);
    pub const MAGENTA: Self = Self(0xFFFF_00FF);
    pub const YELLOW: Self = Self(0xFFFF_FF00);
    pub const GRAY: Self = Self(0xFF80_8080);

    /// HWP / Windows sentinel meaning transparent / unset color.
    pub const HWP_TRANSPARENT_SENTINEL: u32 = ColorRef::TRANSPARENT_SENTINEL;

    /// Construct from explicit `(a, r, g, b)` channels (`0xAARRGGBB`).
    #[inline]
    pub const fn from_argb(a: u8, r: u8, g: u8, b: u8) -> Self {
        Self(((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
    }

    /// Construct an opaque color (`a = 255`) from `(r, g, b)`.
    #[inline]
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self::from_argb(0xFF, r, g, b)
    }

    /// Construct from `(r, g, b, a)` order.
    #[inline]
    pub const fn from_rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self::from_argb(a, r, g, b)
    }

    /// Wrap raw `0xAARRGGBB` word.
    #[inline]
    pub const fn from_u32(argb: u32) -> Self {
        Self(argb)
    }

    /// Return raw `0xAARRGGBB` word.
    #[inline]
    pub const fn to_u32(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn a(self) -> u8 {
        ((self.0 >> 24) & 0xFF) as u8
    }

    #[inline]
    pub const fn r(self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }

    #[inline]
    pub const fn g(self) -> u8 {
        ((self.0 >> 8) & 0xFF) as u8
    }

    #[inline]
    pub const fn b(self) -> u8 {
        (self.0 & 0xFF) as u8
    }

    #[inline]
    pub const fn with_alpha(self, a: u8) -> Self {
        Self((self.0 & 0x00FF_FFFF) | ((a as u32) << 24))
    }

    #[inline]
    pub fn with_opacity(self, opacity: f64) -> Self {
        self.with_alpha(f64_to_u8(opacity))
    }

    #[inline]
    pub const fn is_opaque(self) -> bool {
        self.a() == 0xFF
    }

    #[inline]
    pub const fn is_transparent(self) -> bool {
        self.a() == 0
    }

    /// Normalized `(r, g, b, a)` in `[0.0, 1.0]`.
    #[inline]
    pub fn to_rgba_f64(self) -> (f64, f64, f64, f64) {
        (
            f64::from(self.r()) / 255.0,
            f64::from(self.g()) / 255.0,
            f64::from(self.b()) / 255.0,
            f64::from(self.a()) / 255.0,
        )
    }

    /// Construct from normalized `(r, g, b, a)` in `[0.0, 1.0]`.
    #[inline]
    pub fn from_rgba_f64(r: f64, g: f64, b: f64, a: f64) -> Self {
        Self::from_argb(f64_to_u8(a), f64_to_u8(r), f64_to_u8(g), f64_to_u8(b))
    }

    /// Lossless conversion from [`ColorRef`] (opaque).
    #[inline]
    pub const fn from_color_ref(c: ColorRef) -> Self {
        Self::from_rgb(c.r, c.g, c.b)
    }

    /// Convert to [`ColorRef`] (dropping alpha).
    #[inline]
    pub const fn to_color_ref(self) -> ColorRef {
        ColorRef::rgb(self.r(), self.g(), self.b())
    }

    /// Lossless decode from HWP / Windows `COLORREF` (`0x00BBGGRR`) as opaque sRGB.
    ///
    /// If `raw == 0xFFFF_FFFF` (Hancom transparent sentinel), returns [`Color32::TRANSPARENT`].
    #[inline]
    pub const fn from_hwp_bgr(raw: u32) -> Self {
        if raw == Self::HWP_TRANSPARENT_SENTINEL {
            return Self::TRANSPARENT;
        }
        let r = (raw & 0xFF) as u8;
        let g = ((raw >> 8) & 0xFF) as u8;
        let b = ((raw >> 16) & 0xFF) as u8;
        Self::from_rgb(r, g, b)
    }

    /// Decode HWP / Windows `COLORREF` (`0x00BBGGRR`), returning `None` for the `0xFFFF_FFFF` sentinel.
    #[inline]
    pub const fn from_hwp_bgr_opt(raw: u32) -> Option<Self> {
        if raw == Self::HWP_TRANSPARENT_SENTINEL {
            None
        } else {
            Some(Self::from_hwp_bgr(raw))
        }
    }

    /// Encode to HWP / Windows `COLORREF` (`0x00BBGGRR`).
    ///
    /// Fully transparent (`a == 0`) encodes to `0xFFFF_FFFF` (`TRANSPARENT_SENTINEL`).
    #[inline]
    pub const fn to_hwp_bgr(self) -> u32 {
        if self.a() == 0 {
            Self::HWP_TRANSPARENT_SENTINEL
        } else {
            (self.r() as u32) | ((self.g() as u32) << 8) | ((self.b() as u32) << 16)
        }
    }

    /// Encode strictly to `0x00BBGGRR` ignoring alpha.
    #[inline]
    pub const fn to_hwp_bgr_opaque(self) -> u32 {
        (self.r() as u32) | ((self.g() as u32) << 8) | ((self.b() as u32) << 16)
    }

    /// Parse CSS hex strings (`#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`, with or without `#`).
    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().trim_start_matches('#');
        match s.len() {
            3 => {
                let r = u8::from_str_radix(&s[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&s[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&s[2..3], 16).ok()? * 17;
                Some(Self::from_rgb(r, g, b))
            }
            4 => {
                let r = u8::from_str_radix(&s[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&s[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&s[2..3], 16).ok()? * 17;
                let a = u8::from_str_radix(&s[3..4], 16).ok()? * 17;
                Some(Self::from_argb(a, r, g, b))
            }
            6 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self::from_rgb(r, g, b))
            }
            8 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                let a = u8::from_str_radix(&s[6..8], 16).ok()?;
                Some(Self::from_argb(a, r, g, b))
            }
            _ => None,
        }
    }

    /// Format as `#RRGGBB`.
    pub fn to_hex_rgb(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r(), self.g(), self.b())
    }

    /// Format as `#RRGGBBAA`.
    pub fn to_hex_rgba(self) -> String {
        format!(
            "#{:02X}{:02X}{:02X}{:02X}",
            self.r(),
            self.g(),
            self.b(),
            self.a()
        )
    }

    /// Format as CSS `rgba(r, g, b, a)` or `#RRGGBB` when opaque.
    pub fn to_css(self) -> String {
        if self.is_opaque() {
            self.to_hex_rgb()
        } else {
            format!(
                "rgba({}, {}, {}, {:.4})",
                self.r(),
                self.g(),
                self.b(),
                f64::from(self.a()) / 255.0
            )
        }
    }

    // ── Color Space Conversions ─────────────────────────────────────────

    /// Convert sRGB to [`LinearRgb`] via the IEC 61966-2-1 electro-optical transfer function.
    #[inline]
    pub fn to_linear(self) -> LinearRgb {
        LinearRgb::from_srgb(self)
    }

    /// Construct from [`LinearRgb`] via the inverse IEC 61966-2-1 transfer function.
    #[inline]
    pub fn from_linear(lin: LinearRgb) -> Self {
        lin.to_srgb()
    }

    /// Convert sRGB to [`Hsl`].
    #[inline]
    pub fn to_hsl(self) -> Hsl {
        Hsl::from_srgb(self)
    }

    /// Construct from [`Hsl`].
    #[inline]
    pub fn from_hsl(hsl: Hsl) -> Self {
        hsl.to_srgb()
    }

    /// Convert sRGB to [`Hsv`].
    #[inline]
    pub fn to_hsv(self) -> Hsv {
        Hsv::from_srgb(self)
    }

    /// Construct from [`Hsv`].
    #[inline]
    pub fn from_hsv(hsv: Hsv) -> Self {
        hsv.to_srgb()
    }

    /// Convert sRGB to CIE 1931 [`Xyz`] (D65 2° standard observer).
    #[inline]
    pub fn to_xyz(self) -> Xyz {
        Xyz::from_linear(self.to_linear())
    }

    /// Construct from CIE 1931 [`Xyz`] (D65 2°).
    #[inline]
    pub fn from_xyz(xyz: Xyz) -> Self {
        xyz.to_linear(1.0).to_srgb()
    }

    /// Convert sRGB to perceptual [`CieLab`] (D65).
    #[inline]
    pub fn to_lab(self) -> CieLab {
        CieLab::from_xyz(self.to_xyz())
    }

    /// Construct from [`CieLab`] (D65, opaque).
    #[inline]
    pub fn from_lab(lab: CieLab) -> Self {
        lab.to_xyz().to_linear(1.0).to_srgb()
    }

    /// Convert sRGB to device [`Cmyk`] (for PDF print workflows).
    #[inline]
    pub fn to_cmyk(self) -> Cmyk {
        Cmyk::from_srgb(self)
    }

    /// Construct opaque sRGB from [`Cmyk`].
    #[inline]
    pub fn from_cmyk(cmyk: Cmyk) -> Self {
        cmyk.to_srgb()
    }

    // ── Office / Hancom Color Transforms ────────────────────────────────

    /// Office/Hancom `tint` transform: blends toward white in linear RGB.
    ///
    /// Follows OOXML `a:tint` convention: `factor = 1.0` leaves the color unchanged,
    /// `factor = 0.0` yields pure white (preserving alpha).
    pub fn tint(self, factor: f64) -> Self {
        let f = factor.clamp(0.0, 1.0);
        let lin = self.to_linear();
        LinearRgb {
            r: lin.r * f + (1.0 - f),
            g: lin.g * f + (1.0 - f),
            b: lin.b * f + (1.0 - f),
            a: lin.a,
        }
        .to_srgb()
    }

    /// Office/Hancom `shade` transform: blends toward black in linear RGB.
    ///
    /// Follows OOXML `a:shade` convention: `factor = 1.0` leaves the color unchanged,
    /// `factor = 0.0` yields pure black (preserving alpha).
    pub fn shade(self, factor: f64) -> Self {
        let f = factor.clamp(0.0, 1.0);
        let lin = self.to_linear();
        LinearRgb {
            r: lin.r * f,
            g: lin.g * f,
            b: lin.b * f,
            a: lin.a,
        }
        .to_srgb()
    }

    /// Office/Hancom `lumMod`: multiplies HSL lightness by `factor` (e.g., `0.75` = 75%).
    pub fn lum_mod(self, factor: f64) -> Self {
        let mut hsl = self.to_hsl();
        hsl.l = (hsl.l * factor).clamp(0.0, 1.0);
        hsl.to_srgb()
    }

    /// Office/Hancom `lumOff`: offsets HSL lightness by `offset` (e.g., `0.25` = +25%).
    pub fn lum_off(self, offset: f64) -> Self {
        let mut hsl = self.to_hsl();
        hsl.l = (hsl.l + offset).clamp(0.0, 1.0);
        hsl.to_srgb()
    }

    /// Office/Hancom `satMod`: multiplies HSL saturation by `factor`.
    pub fn sat_mod(self, factor: f64) -> Self {
        let mut hsl = self.to_hsl();
        hsl.s = (hsl.s * factor).clamp(0.0, 1.0);
        hsl.to_srgb()
    }

    /// Office/Hancom `satOff`: offsets HSL saturation by `offset`.
    pub fn sat_off(self, offset: f64) -> Self {
        let mut hsl = self.to_hsl();
        hsl.s = (hsl.s + offset).clamp(0.0, 1.0);
        hsl.to_srgb()
    }

    /// Office/Hancom `hueMod`: multiplies HSL hue by `factor` (wrapped to `[0, 360)`).
    pub fn hue_mod(self, factor: f64) -> Self {
        let mut hsl = self.to_hsl();
        hsl.h = (hsl.h * factor).rem_euclid(360.0);
        hsl.to_srgb()
    }

    /// Office/Hancom `hueOff`: shifts HSL hue by `degrees` (wrapped to `[0, 360)`).
    pub fn hue_off(self, degrees: f64) -> Self {
        let mut hsl = self.to_hsl();
        hsl.h = (hsl.h + degrees).rem_euclid(360.0);
        hsl.to_srgb()
    }

    /// Office/Hancom `alpha`: sets opacity directly (`0.0..=1.0`).
    #[inline]
    pub fn alpha_set(self, opacity: f64) -> Self {
        self.with_opacity(opacity)
    }

    /// Office/Hancom `alphaMod`: multiplies existing opacity by `factor`.
    #[inline]
    pub fn alpha_mod(self, factor: f64) -> Self {
        let cur = f64::from(self.a()) / 255.0;
        self.with_opacity(cur * factor)
    }

    /// Office/Hancom `alphaOff`: adds `offset` to existing opacity.
    #[inline]
    pub fn alpha_off(self, offset: f64) -> Self {
        let cur = f64::from(self.a()) / 255.0;
        self.with_opacity(cur + offset)
    }

    /// Apply a single [`ColorTransform`].
    pub fn apply_transform(self, tf: ColorTransform) -> Self {
        match tf {
            ColorTransform::Tint(v) => self.tint(v),
            ColorTransform::Shade(v) => self.shade(v),
            ColorTransform::LumMod(v) => self.lum_mod(v),
            ColorTransform::LumOff(v) => self.lum_off(v),
            ColorTransform::SatMod(v) => self.sat_mod(v),
            ColorTransform::SatOff(v) => self.sat_off(v),
            ColorTransform::HueMod(v) => self.hue_mod(v),
            ColorTransform::HueOff(deg) => self.hue_off(deg),
            ColorTransform::Alpha(v) => self.alpha_set(v),
            ColorTransform::AlphaMod(v) => self.alpha_mod(v),
            ColorTransform::AlphaOff(v) => self.alpha_off(v),
        }
    }

    /// Apply an ordered slice of [`ColorTransform`]s (matching DrawingML / Hancom modifier order).
    pub fn apply_transforms(mut self, transforms: &[ColorTransform]) -> Self {
        for &tf in transforms {
            self = self.apply_transform(tf);
        }
        self
    }

    // ── Porter-Duff Alpha Compositing & Interpolation ───────────────────

    /// Porter-Duff `source-over` compositing: paints `self` (source) over `dst` (destination).
    pub fn src_over(self, dst: Self) -> Self {
        if self.is_opaque() {
            return self;
        }
        if self.is_transparent() {
            return dst;
        }
        let (sr, sg, sb, sa) = self.to_rgba_f64();
        let (dr, dg, db, da) = dst.to_rgba_f64();
        let inv_sa = 1.0 - sa;
        let out_a = sa + da * inv_sa;
        if out_a <= 1e-12 {
            return Self::TRANSPARENT;
        }
        let out_r = (sr * sa + dr * da * inv_sa) / out_a;
        let out_g = (sg * sa + dg * da * inv_sa) / out_a;
        let out_b = (sb * sa + db * da * inv_sa) / out_a;
        Self::from_rgba_f64(out_r, out_g, out_b, out_a)
    }

    /// Porter-Duff `destination-over` compositing: paints `dst` over `self`.
    #[inline]
    pub fn dst_over(self, dst: Self) -> Self {
        dst.src_over(self)
    }

    /// Linearly interpolate between `self` (`t = 0.0`) and `other` (`t = 1.0`) in linear RGB space.
    pub fn lerp_linear(self, other: Self, t: f64) -> Self {
        let u = t.clamp(0.0, 1.0);
        let a = self.to_linear();
        let b = other.to_linear();
        LinearRgb {
            r: a.r + (b.r - a.r) * u,
            g: a.g + (b.g - a.g) * u,
            b: a.b + (b.b - a.b) * u,
            a: a.a + (b.a - a.a) * u,
        }
        .to_srgb()
    }

    // ── WCAG 2.1 Luminance, Contrast Ratio & High-Contrast Solver ───────

    /// WCAG 2.1 relative luminance in `[0.0, 1.0]`.
    #[inline]
    pub fn relative_luminance(self) -> f64 {
        let lin = self.to_linear();
        0.2126 * lin.r + 0.7152 * lin.g + 0.0722 * lin.b
    }

    /// WCAG 2.1 contrast ratio between `self` (foreground) and `background` in `[1.0, 21.0]`.
    ///
    /// If `self` is semi-transparent, it is first composited over `background` using `src_over`.
    pub fn contrast_ratio(self, background: Self) -> f64 {
        let effective_fg = if self.is_opaque() {
            self
        } else {
            self.src_over(background)
        };
        let l1 = effective_fg.relative_luminance();
        let l2 = background.relative_luminance();
        let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (lighter + 0.05) / (darker + 0.05)
    }

    /// Classify the WCAG 2.1 conformance tier of `self` over `background`.
    #[inline]
    pub fn wcag_level(self, background: Self) -> WcagLevel {
        WcagLevel::from_ratio(self.contrast_ratio(background))
    }

    /// Choose pure `BLACK` or `WHITE` for highest contrast on top of `self` as background.
    #[inline]
    pub fn auto_foreground(self) -> Self {
        let on_white = Self::WHITE.contrast_ratio(self);
        let on_black = Self::BLACK.contrast_ratio(self);
        if on_white >= on_black {
            Self::WHITE
        } else {
            Self::BLACK
        }
    }

    /// Pick whichever candidate color achieves the highest WCAG contrast ratio against `self`.
    pub fn best_contrast_candidate(self, candidates: &[Self]) -> Self {
        candidates
            .iter()
            .copied()
            .max_by(|&a, &b| a.contrast_ratio(self).total_cmp(&b.contrast_ratio(self)))
            .unwrap_or_else(|| self.auto_foreground())
    }

    /// Automatic high-contrast foreground solver.
    ///
    /// Given a preferred foreground `self` and a `background`, returns `self` unchanged if it
    /// already meets `min_ratio`. Otherwise, binary-searches HSL lightness toward either lighter
    /// or darker (choosing the direction that achieves `min_ratio` with minimum perceptual shift,
    /// or the maximum contrast direction if only one side can reach `min_ratio`), preserving hue
    /// and saturation as closely as possible. Falls back to [`Self::auto_foreground`] if `min_ratio`
    /// exceeds what is achievable.
    pub fn solve_high_contrast(self, background: Self, min_ratio: f64) -> Self {
        let target = min_ratio.clamp(1.0, 21.0);
        if self.contrast_ratio(background) >= target {
            return self;
        }
        let base_hsl = self.to_hsl();

        // Search upward (toward white: L in [base.l, 1.0]) and downward (toward black: L in [0.0, base.l]).
        let light_sol = search_lightness_for_contrast(base_hsl, background, target, true);
        let dark_sol = search_lightness_for_contrast(base_hsl, background, target, false);

        match (light_sol, dark_sol) {
            (Some((c_l, dist_l)), Some((c_d, dist_d))) => {
                if dist_l <= dist_d {
                    c_l
                } else {
                    c_d
                }
            }
            (Some((c_l, _)), None) => c_l,
            (None, Some((c_d, _))) => c_d,
            (None, None) => background.auto_foreground().with_alpha(self.a()),
        }
    }
}

fn search_lightness_for_contrast(
    base: Hsl,
    bg: Color32,
    target: f64,
    go_lighter: bool,
) -> Option<(Color32, f64)> {
    let extreme = Hsl {
        h: base.h,
        s: base.s,
        l: if go_lighter { 1.0 } else { 0.0 },
        a: base.a,
    }
    .to_srgb();
    if extreme.contrast_ratio(bg) < target {
        return None;
    }

    let mut lo = if go_lighter { base.l } else { 0.0 };
    let mut hi = if go_lighter { 1.0 } else { base.l };
    let mut best = extreme;

    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        let cand = Hsl {
            h: base.h,
            s: base.s,
            l: mid,
            a: base.a,
        }
        .to_srgb();
        if cand.contrast_ratio(bg) >= target {
            best = cand;
            if go_lighter {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if go_lighter {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    let dist = (best.to_hsl().l - base.l).abs();
    Some((best, dist))
}

impl From<ColorRef> for Color32 {
    #[inline]
    fn from(c: ColorRef) -> Self {
        Self::from_color_ref(c)
    }
}

impl From<Color32> for ColorRef {
    #[inline]
    fn from(c: Color32) -> Self {
        c.to_color_ref()
    }
}

impl fmt::Display for Color32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_css())
    }
}

// ── Linear RGB (IEC 61966-2-1) ──────────────────────────────────────────────

/// Linear-light sRGB color with channels in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LinearRgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

/// Convert a single normalized sRGB channel (`0..=1`) to linear light (IEC 61966-2-1).
#[inline]
pub fn srgb_to_linear_channel(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a single linear-light channel (`0..=1`) back to sRGB (IEC 61966-2-1).
#[inline]
pub fn linear_to_srgb_channel(l: f64) -> f64 {
    let l = l.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

impl LinearRgb {
    #[inline]
    pub fn from_srgb(c: Color32) -> Self {
        let (r, g, b, a) = c.to_rgba_f64();
        Self {
            r: srgb_to_linear_channel(r),
            g: srgb_to_linear_channel(g),
            b: srgb_to_linear_channel(b),
            a,
        }
    }

    #[inline]
    pub fn to_srgb(self) -> Color32 {
        Color32::from_rgba_f64(
            linear_to_srgb_channel(self.r),
            linear_to_srgb_channel(self.g),
            linear_to_srgb_channel(self.b),
            self.a,
        )
    }
}

// ── HSL ─────────────────────────────────────────────────────────────────────

/// Cylindrical Hue-Saturation-Lightness color (`h` in `[0, 360)`, `s, l, a` in `[0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Hsl {
    pub h: f64,
    pub s: f64,
    pub l: f64,
    pub a: f64,
}

impl Hsl {
    pub fn from_srgb(c: Color32) -> Self {
        let (r, g, b, a) = c.to_rgba_f64();
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = 0.5 * (max + min);
        let d = max - min;
        if d <= 1e-12 {
            return Self {
                h: 0.0,
                s: 0.0,
                l,
                a,
            };
        }
        let s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        let mut h = if (max - r).abs() <= 1e-12 {
            ((g - b) / d) + if g < b { 6.0 } else { 0.0 }
        } else if (max - g).abs() <= 1e-12 {
            ((b - r) / d) + 2.0
        } else {
            ((r - g) / d) + 4.0
        };
        h *= 60.0;
        Self {
            h: h.rem_euclid(360.0),
            s: s.clamp(0.0, 1.0),
            l: l.clamp(0.0, 1.0),
            a,
        }
    }

    pub fn to_srgb(self) -> Color32 {
        let h = self.h.rem_euclid(360.0) / 360.0;
        let s = self.s.clamp(0.0, 1.0);
        let l = self.l.clamp(0.0, 1.0);
        if s <= 1e-12 {
            return Color32::from_rgba_f64(l, l, l, self.a);
        }
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        let hue2rgb = |mut t: f64| -> f64 {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            }
        };
        Color32::from_rgba_f64(
            hue2rgb(h + 1.0 / 3.0),
            hue2rgb(h),
            hue2rgb(h - 1.0 / 3.0),
            self.a,
        )
    }
}

// ── HSV ─────────────────────────────────────────────────────────────────────

/// Cylindrical Hue-Saturation-Value color (`h` in `[0, 360)`, `s, v, a` in `[0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Hsv {
    pub h: f64,
    pub s: f64,
    pub v: f64,
    pub a: f64,
}

impl Hsv {
    pub fn from_srgb(c: Color32) -> Self {
        let (r, g, b, a) = c.to_rgba_f64();
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        let v = max;
        let s = if max <= 1e-12 { 0.0 } else { d / max };
        let h = if d <= 1e-12 {
            0.0
        } else if (max - r).abs() <= 1e-12 {
            60.0 * (((g - b) / d).rem_euclid(6.0))
        } else if (max - g).abs() <= 1e-12 {
            60.0 * (((b - r) / d) + 2.0)
        } else {
            60.0 * (((r - g) / d) + 4.0)
        };
        Self {
            h: h.rem_euclid(360.0),
            s: s.clamp(0.0, 1.0),
            v: v.clamp(0.0, 1.0),
            a,
        }
    }

    pub fn to_srgb(self) -> Color32 {
        let h = self.h.rem_euclid(360.0);
        let s = self.s.clamp(0.0, 1.0);
        let v = self.v.clamp(0.0, 1.0);
        let c = v * s;
        let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
        let m = v - c;
        let (r1, g1, b1) = match (h / 60.0).floor() as i32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        Color32::from_rgba_f64(r1 + m, g1 + m, b1 + m, self.a)
    }
}

// ── CMYK (PDF Print Workflows) ──────────────────────────────────────────────

/// Subtractive Cyan-Magenta-Yellow-Key(Black) color (`0.0..=1.0`) for PDF DeviceCMYK workflows.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Cmyk {
    pub c: f64,
    pub m: f64,
    pub y: f64,
    pub k: f64,
}

impl Cmyk {
    #[inline]
    pub fn new(c: f64, m: f64, y: f64, k: f64) -> Self {
        Self {
            c: c.clamp(0.0, 1.0),
            m: m.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            k: k.clamp(0.0, 1.0),
        }
    }

    pub fn from_srgb(col: Color32) -> Self {
        let (r, g, b, _) = col.to_rgba_f64();
        let k = 1.0 - r.max(g).max(b);
        if (1.0 - k) <= 1e-12 {
            return Self {
                c: 0.0,
                m: 0.0,
                y: 0.0,
                k: 1.0,
            };
        }
        let inv = 1.0 - k;
        Self {
            c: ((1.0 - r - k) / inv).clamp(0.0, 1.0),
            m: ((1.0 - g - k) / inv).clamp(0.0, 1.0),
            y: ((1.0 - b - k) / inv).clamp(0.0, 1.0),
            k: k.clamp(0.0, 1.0),
        }
    }

    pub fn to_srgb(self) -> Color32 {
        let inv = 1.0 - self.k.clamp(0.0, 1.0);
        let r = (1.0 - self.c.clamp(0.0, 1.0)) * inv;
        let g = (1.0 - self.m.clamp(0.0, 1.0)) * inv;
        let b = (1.0 - self.y.clamp(0.0, 1.0)) * inv;
        Color32::from_rgba_f64(r, g, b, 1.0)
    }

    /// Format PDF non-stroking (`k`) or stroking (`K`) DeviceCMYK operator.
    pub fn to_pdf_operator(self, stroking: bool) -> String {
        let op = if stroking { 'K' } else { 'k' };
        format!(
            "{:.4} {:.4} {:.4} {:.4} {}",
            self.c, self.m, self.y, self.k, op
        )
    }
}

// ── CIE 1931 XYZ (D65) & CIE L*a*b* + ΔE76 / ΔE2000 ─────────────────────────

/// CIE 1931 XYZ tristimulus values (D65 2° standard observer, Y normalized to `1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Xyz {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Xyz {
    /// D65 2° reference white point (`[0.95047, 1.00000, 1.08883]`).
    pub const D65_WHITE: Self = Self {
        x: 0.95047,
        y: 1.00000,
        z: 1.08883,
    };

    /// Convert [`LinearRgb`] to CIE XYZ (sRGB D65 matrix).
    pub fn from_linear(lin: LinearRgb) -> Self {
        Self {
            x: 0.412_456_4 * lin.r + 0.357_576_1 * lin.g + 0.180_437_5 * lin.b,
            y: 0.212_672_9 * lin.r + 0.715_152_2 * lin.g + 0.072_175_0 * lin.b,
            z: 0.019_333_9 * lin.r + 0.119_192_0 * lin.g + 0.950_304_1 * lin.b,
        }
    }

    /// Convert CIE XYZ back to [`LinearRgb`] (inverse sRGB D65 matrix).
    pub fn to_linear(self, alpha: f64) -> LinearRgb {
        LinearRgb {
            r: (3.240_454_2 * self.x - 1.537_138_5 * self.y - 0.498_531_4 * self.z).clamp(0.0, 1.0),
            g: (-0.969_266_0 * self.x + 1.876_010_8 * self.y + 0.041_556_0 * self.z)
                .clamp(0.0, 1.0),
            b: (0.055_643_4 * self.x - 0.204_025_9 * self.y + 1.057_225_2 * self.z).clamp(0.0, 1.0),
            a: alpha.clamp(0.0, 1.0),
        }
    }
}

/// Perceptually uniform CIE 1976 `L*a*b*` color (D65 reference white).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CieLab {
    /// Lightness (`0.0..=100.0`).
    pub l: f64,
    /// Green–Red axis (`~ -128..=127`).
    pub a: f64,
    /// Blue–Yellow axis (`~ -128..=127`).
    pub b: f64,
}

impl CieLab {
    const EPSILON: f64 = 216.0 / 24389.0; // (6/29)^3 = 0.008856451679...
    const KAPPA: f64 = 24389.0 / 27.0; // (29/3)^3 = 903.296296...

    #[inline]
    pub const fn new(l: f64, a: f64, b: f64) -> Self {
        Self { l, a, b }
    }

    /// Convert CIE XYZ (D65) to `L*a*b*`.
    pub fn from_xyz(xyz: Xyz) -> Self {
        let f = |t: f64| -> f64 {
            if t > Self::EPSILON {
                t.cbrt()
            } else {
                (Self::KAPPA * t + 16.0) / 116.0
            }
        };
        let fx = f(xyz.x / Xyz::D65_WHITE.x);
        let fy = f(xyz.y / Xyz::D65_WHITE.y);
        let fz = f(xyz.z / Xyz::D65_WHITE.z);
        Self {
            l: 116.0 * fy - 16.0,
            a: 500.0 * (fx - fy),
            b: 200.0 * (fy - fz),
        }
    }

    /// Convert `L*a*b*` back to CIE XYZ (D65).
    pub fn to_xyz(self) -> Xyz {
        let fy = (self.l + 16.0) / 116.0;
        let fx = self.a / 500.0 + fy;
        let fz = fy - self.b / 200.0;

        let xr = {
            let fx3 = fx * fx * fx;
            if fx3 > Self::EPSILON {
                fx3
            } else {
                (116.0 * fx - 16.0) / Self::KAPPA
            }
        };
        let yr = if self.l > Self::KAPPA * Self::EPSILON {
            fy * fy * fy
        } else {
            self.l / Self::KAPPA
        };
        let zr = {
            let fz3 = fz * fz * fz;
            if fz3 > Self::EPSILON {
                fz3
            } else {
                (116.0 * fz - 16.0) / Self::KAPPA
            }
        };

        Xyz {
            x: xr * Xyz::D65_WHITE.x,
            y: yr * Xyz::D65_WHITE.y,
            z: zr * Xyz::D65_WHITE.z,
        }
    }

    /// CIE76 Euclidean color difference (`ΔE*ab`).
    #[inline]
    pub fn delta_e76(self, other: Self) -> f64 {
        let dl = self.l - other.l;
        let da = self.a - other.a;
        let db = self.b - other.b;
        (dl * dl + da * da + db * db).sqrt()
    }

    /// CIEDE2000 perceptual color difference (`ΔE00`) per Sharma, Wu & Dalal (2005)
    /// with standard parametric factors `kL = kC = kH = 1.0`.
    pub fn delta_e2000(self, other: Self) -> f64 {
        let (l1, a1, b1) = (self.l, self.a, self.b);
        let (l2, a2, b2) = (other.l, other.a, other.b);

        let c1 = a1.hypot(b1);
        let c2 = a2.hypot(b2);
        let c_bar = 0.5 * (c1 + c2);
        let c_bar7 = c_bar.powi(7);
        let pow25_7: f64 = 25.0_f64.powi(7);
        let g = 0.5 * (1.0 - (c_bar7 / (c_bar7 + pow25_7)).sqrt());

        let a1p = (1.0 + g) * a1;
        let a2p = (1.0 + g) * a2;
        let c1p = a1p.hypot(b1);
        let c2p = a2p.hypot(b2);

        let h1p = if b1 == 0.0 && a1p == 0.0 {
            0.0
        } else {
            b1.atan2(a1p).to_degrees().rem_euclid(360.0)
        };
        let h2p = if b2 == 0.0 && a2p == 0.0 {
            0.0
        } else {
            b2.atan2(a2p).to_degrees().rem_euclid(360.0)
        };

        let delta_lp = l2 - l1;
        let delta_cp = c2p - c1p;

        let c_prod = c1p * c2p;
        let delta_hp_deg = if c_prod == 0.0 {
            0.0
        } else {
            let dh = h2p - h1p;
            if dh.abs() <= 180.0 {
                dh
            } else if dh > 180.0 {
                dh - 360.0
            } else {
                dh + 360.0
            }
        };
        let delta_cap_hp = 2.0 * c_prod.sqrt() * (0.5 * delta_hp_deg).to_radians().sin();

        let l_bar_p = 0.5 * (l1 + l2);
        let c_bar_p = 0.5 * (c1p + c2p);

        let h_bar_p = if c_prod == 0.0 {
            h1p + h2p
        } else if (h1p - h2p).abs() <= 180.0 {
            0.5 * (h1p + h2p)
        } else if (h1p + h2p) < 360.0 {
            0.5 * (h1p + h2p + 360.0)
        } else {
            0.5 * (h1p + h2p - 360.0)
        };

        let t = 1.0 - 0.17 * (h_bar_p - 30.0).to_radians().cos()
            + 0.24 * (2.0 * h_bar_p).to_radians().cos()
            + 0.32 * (3.0 * h_bar_p + 6.0).to_radians().cos()
            - 0.20 * (4.0 * h_bar_p - 63.0).to_radians().cos();

        let delta_theta = 30.0 * (-((h_bar_p - 275.0) / 25.0).powi(2)).exp();
        let c_bar_p7 = c_bar_p.powi(7);
        let r_c = 2.0 * (c_bar_p7 / (c_bar_p7 + pow25_7)).sqrt();

        let l_bar_m50_sq = (l_bar_p - 50.0).powi(2);
        let s_l = 1.0 + (0.015 * l_bar_m50_sq) / (20.0 + l_bar_m50_sq).sqrt();
        let s_c = 1.0 + 0.045 * c_bar_p;
        let s_h = 1.0 + 0.015 * c_bar_p * t;
        let r_t = -(2.0 * delta_theta).to_radians().sin() * r_c;

        let term_l = delta_lp / s_l;
        let term_c = delta_cp / s_c;
        let term_h = delta_cap_hp / s_h;

        (term_l * term_l + term_c * term_c + term_h * term_h + r_t * term_c * term_h)
            .max(0.0)
            .sqrt()
    }
}

// ── Office / Hancom Theme Engine ────────────────────────────────────────────

/// Composable Office / Hancom color modifier operation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ColorTransform {
    Tint(f64),
    Shade(f64),
    LumMod(f64),
    LumOff(f64),
    SatMod(f64),
    SatOff(f64),
    HueMod(f64),
    HueOff(f64),
    Alpha(f64),
    AlphaMod(f64),
    AlphaOff(f64),
}

/// Twelve standard Office / Hancom document theme color slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ThemeColorSlot {
    Dk1,
    Lt1,
    Dk2,
    Lt2,
    Accent1,
    Accent2,
    Accent3,
    Accent4,
    Accent5,
    Accent6,
    Hyperlink,
    FollowedHyperlink,
}

/// Complete 12-slot Office / Hancom theme color palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemePalette {
    pub dk1: Color32,
    pub lt1: Color32,
    pub dk2: Color32,
    pub lt2: Color32,
    pub accent1: Color32,
    pub accent2: Color32,
    pub accent3: Color32,
    pub accent4: Color32,
    pub accent5: Color32,
    pub accent6: Color32,
    pub hyperlink: Color32,
    pub followed_hyperlink: Color32,
}

impl Default for ThemePalette {
    fn default() -> Self {
        Self::hancom_default()
    }
}

impl ThemePalette {
    /// Clean Hancom Office default theme palette.
    pub const fn hancom_default() -> Self {
        Self {
            dk1: Color32::BLACK,
            lt1: Color32::WHITE,
            dk2: Color32::from_rgb(0x2F, 0x3B, 0x4C),
            lt2: Color32::from_rgb(0xEE, 0xF1, 0xF5),
            accent1: Color32::from_rgb(0x2B, 0x6C, 0xB0),
            accent2: Color32::from_rgb(0xD9, 0x53, 0x4F),
            accent3: Color32::from_rgb(0x5C, 0xB8, 0x5C),
            accent4: Color32::from_rgb(0x7B, 0x5C, 0xA8),
            accent5: Color32::from_rgb(0x31, 0xB0, 0xD5),
            accent6: Color32::from_rgb(0xF0, 0xAD, 0x4E),
            hyperlink: Color32::from_rgb(0x05, 0x63, 0xC1),
            followed_hyperlink: Color32::from_rgb(0x95, 0x4F, 0x72),
        }
    }

    /// Standard Office 2013+ ("Office") theme palette.
    pub const fn office_default() -> Self {
        Self {
            dk1: Color32::BLACK,
            lt1: Color32::WHITE,
            dk2: Color32::from_rgb(0x44, 0x54, 0x6A),
            lt2: Color32::from_rgb(0xE7, 0xE6, 0xE6),
            accent1: Color32::from_rgb(0x44, 0x72, 0xC4),
            accent2: Color32::from_rgb(0xED, 0x7D, 0x31),
            accent3: Color32::from_rgb(0xA5, 0xA5, 0xA5),
            accent4: Color32::from_rgb(0xFF, 0xC0, 0x00),
            accent5: Color32::from_rgb(0x5B, 0x9B, 0xD5),
            accent6: Color32::from_rgb(0x70, 0xAD, 0x47),
            hyperlink: Color32::from_rgb(0x05, 0x63, 0xC1),
            followed_hyperlink: Color32::from_rgb(0x95, 0x4F, 0x72),
        }
    }

    #[inline]
    pub const fn get(&self, slot: ThemeColorSlot) -> Color32 {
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
            ThemeColorSlot::Hyperlink => self.hyperlink,
            ThemeColorSlot::FollowedHyperlink => self.followed_hyperlink,
        }
    }

    #[inline]
    pub fn resolve(&self, slot: ThemeColorSlot, transforms: &[ColorTransform]) -> Color32 {
        self.get(slot).apply_transforms(transforms)
    }
}

// ── WCAG 2.1 Conformance Tier ───────────────────────────────────────────────

/// WCAG 2.1 contrast conformance levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum WcagLevel {
    /// Contrast ratio `< 3.0` (fails WCAG 2.1 AA for all text).
    Fail,
    /// Contrast ratio `>= 3.0` and `< 4.5` (passes AA for large text ≥ 18pt / 14pt bold & UI components).
    AaLarge,
    /// Contrast ratio `>= 4.5` and `< 7.0` (passes AA for normal text & AAA for large text).
    Aa,
    /// Contrast ratio `>= 7.0` (passes AAA for normal text).
    Aaa,
}

impl WcagLevel {
    pub const AA_LARGE_MIN: f64 = 3.0;
    pub const AA_NORMAL_MIN: f64 = 4.5;
    pub const AAA_NORMAL_MIN: f64 = 7.0;

    #[inline]
    pub fn from_ratio(ratio: f64) -> Self {
        if ratio >= Self::AAA_NORMAL_MIN {
            Self::Aaa
        } else if ratio >= Self::AA_NORMAL_MIN {
            Self::Aa
        } else if ratio >= Self::AA_LARGE_MIN {
            Self::AaLarge
        } else {
            Self::Fail
        }
    }
}

#[inline]
fn f64_to_u8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_color32_hwp_bgr_and_hex_roundtrips() {
        let c = Color32::from_rgb(0x12, 0x34, 0x56);
        assert_eq!(c.to_u32(), 0xFF12_3456);
        assert_eq!((c.a(), c.r(), c.g(), c.b()), (0xFF, 0x12, 0x34, 0x56));

        // HWP BGR 0x00BBGGRR lossless roundtrip
        let bgr = c.to_hwp_bgr();
        assert_eq!(bgr, 0x0056_3412);
        assert_eq!(Color32::from_hwp_bgr(bgr), c);
        assert_eq!(Color32::from_hwp_bgr_opt(bgr), Some(c));

        // Transparent sentinel
        assert_eq!(
            Color32::from_hwp_bgr(Color32::HWP_TRANSPARENT_SENTINEL),
            Color32::TRANSPARENT
        );
        assert_eq!(
            Color32::from_hwp_bgr_opt(Color32::HWP_TRANSPARENT_SENTINEL),
            None
        );
        assert_eq!(
            Color32::TRANSPARENT.to_hwp_bgr(),
            Color32::HWP_TRANSPARENT_SENTINEL
        );

        // Hex parsing (#RGB, #RGBA, #RRGGBB, #RRGGBBAA)
        assert_eq!(
            Color32::from_hex("#0F8"),
            Some(Color32::from_rgb(0, 255, 136))
        );
        assert_eq!(
            Color32::from_hex("#12345680"),
            Some(Color32::from_argb(0x80, 0x12, 0x34, 0x56))
        );
        assert_eq!(c.to_hex_rgb(), "#123456");
    }

    #[test]
    fn srgb_linear_hsl_hsv_cmyk_lab_roundtrips() {
        let samples = [
            Color32::BLACK,
            Color32::WHITE,
            Color32::RED,
            Color32::GREEN,
            Color32::BLUE,
            Color32::CYAN,
            Color32::MAGENTA,
            Color32::YELLOW,
            Color32::from_rgb(22, 48, 92),
            Color32::from_rgb(217, 119, 6),
            Color32::from_rgb(128, 128, 128),
            Color32::from_argb(180, 64, 192, 128),
        ];

        for c in samples {
            // Linear RGB exact roundtrip
            assert_eq!(Color32::from_linear(c.to_linear()), c);

            // HSL roundtrip (within ±1 channel rounding)
            let back_hsl = Color32::from_hsl(c.to_hsl());
            assert_eq!(back_hsl.a(), c.a());
            assert!(back_hsl.r().abs_diff(c.r()) <= 1);
            assert!(back_hsl.g().abs_diff(c.g()) <= 1);
            assert!(back_hsl.b().abs_diff(c.b()) <= 1);

            // HSV roundtrip
            let back_hsv = Color32::from_hsv(c.to_hsv());
            assert_eq!(back_hsv.a(), c.a());
            assert!(back_hsv.r().abs_diff(c.r()) <= 1);
            assert!(back_hsv.g().abs_diff(c.g()) <= 1);
            assert!(back_hsv.b().abs_diff(c.b()) <= 1);

            // CMYK roundtrip (opaque channels)
            let back_cmyk = Color32::from_cmyk(c.to_cmyk());
            assert!(back_cmyk.r().abs_diff(c.r()) <= 1);
            assert!(back_cmyk.g().abs_diff(c.g()) <= 1);
            assert!(back_cmyk.b().abs_diff(c.b()) <= 1);

            // CIE Lab roundtrip (opaque channels)
            let back_lab = Color32::from_lab(c.to_lab());
            assert!(back_lab.r().abs_diff(c.r()) <= 1);
            assert!(back_lab.g().abs_diff(c.g()) <= 1);
            assert!(back_lab.b().abs_diff(c.b()) <= 1);
        }

        // Verify CMYK pure black & PDF operator
        let black_cmyk = Color32::BLACK.to_cmyk();
        assert_eq!(black_cmyk, Cmyk::new(0.0, 0.0, 0.0, 1.0));
        assert_eq!(
            black_cmyk.to_pdf_operator(false),
            "0.0000 0.0000 0.0000 1.0000 k"
        );
    }

    #[test]
    fn ciede2000_sharma_wu_dalal_reference_vectors() {
        // Published Sharma, Wu & Dalal (2005) Table 1 reference pairs:
        let p1_a = CieLab::new(50.0, 2.6772, -79.7751);
        let p1_b = CieLab::new(50.0, 0.0, -82.7485);
        assert!((p1_a.delta_e2000(p1_b) - 2.0425).abs() < 1e-4);

        let p2_a = CieLab::new(50.0, 3.1571, -77.2803);
        let p2_b = CieLab::new(50.0, 0.0, -82.7485);
        assert!((p2_a.delta_e2000(p2_b) - 2.8615).abs() < 1e-4);

        let p3_a = CieLab::new(50.0, 2.5, 0.0);
        let p3_b = CieLab::new(73.0, 25.0, -18.0);
        assert!((p3_a.delta_e2000(p3_b) - 27.1492).abs() < 1e-4);

        // Identity & symmetry
        assert!((p3_a.delta_e2000(p3_a)).abs() < 1e-12);
        assert!((p3_a.delta_e2000(p3_b) - p3_b.delta_e2000(p3_a)).abs() < 1e-12);

        // CIE76 exact Euclidean check
        let a = CieLab::new(10.0, 20.0, 30.0);
        let b = CieLab::new(13.0, 24.0, 30.0);
        assert!((a.delta_e76(b) - 5.0).abs() < 1e-12);
    }

    #[test]
    fn office_hancom_transforms_and_porter_duff_compositing() {
        let theme = ThemePalette::office_default();
        let accent = theme.get(ThemeColorSlot::Accent1);

        // Tint & shade boundary identities
        assert_eq!(accent.tint(1.0), accent);
        assert_eq!(accent.tint(0.0), Color32::WHITE);
        assert_eq!(accent.shade(1.0), accent);
        assert_eq!(accent.shade(0.0), Color32::BLACK);

        // Monotonic luminance change
        assert!(accent.tint(0.5).relative_luminance() > accent.relative_luminance());
        assert!(accent.shade(0.5).relative_luminance() < accent.relative_luminance());

        // lumMod + lumOff theme resolution (Office Accent1 40% lighter: lumMod=0.6, lumOff=0.4)
        let lighter = theme.resolve(
            ThemeColorSlot::Accent1,
            &[
                ColorTransform::LumMod(0.6),
                ColorTransform::LumOff(0.4),
                ColorTransform::SatMod(1.1),
                ColorTransform::Alpha(0.5),
            ],
        );
        assert!(lighter.relative_luminance() > accent.relative_luminance());
        assert!(lighter.a().abs_diff(128) <= 1);

        // Porter-Duff src_over: 50% red over opaque white ≈ pink (255, 128, 128, 255)
        let half_red = Color32::RED.with_alpha(128);
        let comp = half_red.src_over(Color32::WHITE);
        assert_eq!(comp.a(), 255);
        assert_eq!(comp.r(), 255);
        assert!(comp.g().abs_diff(127) <= 1);
        assert!(comp.b().abs_diff(127) <= 1);
        assert_eq!(Color32::TRANSPARENT.src_over(accent), accent);
        assert_eq!(accent.src_over(Color32::WHITE), accent);
    }

    #[test]
    fn wcag_contrast_and_automatic_foreground_solver() {
        // Black on white == 21.0 (AAA)
        let bw = Color32::BLACK.contrast_ratio(Color32::WHITE);
        assert!((bw - 21.0).abs() < 1e-9);
        assert_eq!(Color32::BLACK.wcag_level(Color32::WHITE), WcagLevel::Aaa);
        assert_eq!(Color32::WHITE.wcag_level(Color32::WHITE), WcagLevel::Fail);

        // Auto foreground picks dark text on bright yellow, light text on dark navy
        assert_eq!(Color32::YELLOW.auto_foreground(), Color32::BLACK);
        assert_eq!(
            Color32::from_rgb(22, 48, 92).auto_foreground(),
            Color32::WHITE
        );

        // Automatic high-contrast solver lifts low-contrast pastel blue on white to >= 4.5 (AA)
        let pale_blue = Color32::from_rgb(160, 195, 240);
        assert!(pale_blue.contrast_ratio(Color32::WHITE) < 4.5);
        let solved = pale_blue.solve_high_contrast(Color32::WHITE, WcagLevel::AA_NORMAL_MIN);
        assert!(solved.contrast_ratio(Color32::WHITE) >= 4.5);
        // Preserves blue hue family
        let hue_diff = (solved.to_hsl().h - pale_blue.to_hsl().h).abs();
        assert!(hue_diff < 5.0);

        // Solver on dark background lightens dark red to >= 7.0 (AAA)
        let dark_red = Color32::from_rgb(120, 20, 20);
        let dark_bg = Color32::from_rgb(20, 20, 25);
        let solved_dark = dark_red.solve_high_contrast(dark_bg, WcagLevel::AAA_NORMAL_MIN);
        assert!(solved_dark.contrast_ratio(dark_bg) >= 7.0);
    }
}

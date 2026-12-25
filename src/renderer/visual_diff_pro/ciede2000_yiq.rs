//! Exact CIEDE2000 (ΔE00) Perceptual Color Difference & YIQ Anti-Aliasing-Aware Pixelmatch.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! ## Standards & Mathematical References
//! - **IEC 61966-2-1** exact sRGB piecewise transfer function (with precomputed 256-entry LUT).
//! - **CIE 1931 2° Standard Observer / D65** (`Xn = 0.95047, Yn = 1.00000, Zn = 1.08883`) for
//!   `sRGB <-> XYZ D65 <-> CIE L*a*b*`.
//! - **Sharma, Wu & Dalal (2005)**, *"The CIEDE2000 Color-Difference Formula: Implementation
//!   Notes, Supplementary Test Data, and Mathematical Observations"*, Color Research & Application
//!   30(1):21-30 — exact `SL`, `SC`, `SH`, and `RT` blue-region rotation term verified to `< 1e-4`.
//! - **Kotsarenko & Ramos (2010)** YIQ perceptual NTSC color-difference metric combined with
//!   **Vysniauskas (2009)** 3×3 luminance gradient extremum anti-aliasing detector so 1px subpixel
//!   anti-aliasing shifts are cleanly separated from real layout, glyph, and fill regressions.

use crate::paint::PaintColor;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::sync::OnceLock;

/// CIE 1931 2° D65 reference white point `Xn` (normalized so `Yn = 1.0`).
pub const CIE_D65_XN: f64 = 0.950_47;
/// CIE 1931 2° D65 reference white point `Yn`.
pub const CIE_D65_YN: f64 = 1.000_00;
/// CIE 1931 2° D65 reference white point `Zn`.
pub const CIE_D65_ZN: f64 = 1.088_83;

/// Exact CIE L*a*b* piecewise threshold `epsilon = (6/29)^3 = 216 / 24389`.
pub const CIE_LAB_EPSILON: f64 = 216.0 / 24_389.0;
/// Exact CIE L*a*b* linear slope constant `kappa = (29/3)^3 = 24389 / 27`.
pub const CIE_LAB_KAPPA: f64 = 24_389.0 / 27.0;
/// Exact CIE L*a*b* linear slope `1 / (3 * (6/29)^2) = 841 / 108` for `f(t)` below `epsilon`.
const CIE_LAB_LINEAR_SLOPE: f64 = 841.0 / 108.0;
/// Exact CIE L*a*b* linear intercept `4 / 29`.
const CIE_LAB_LINEAR_OFFSET: f64 = 4.0 / 29.0;

/// Maximum possible squared YIQ perceptual distance between black `(0, 0, 0)` and white `(255, 255, 255)`.
pub const YIQ_MAX_DELTA: f64 = 35_215.0;

/// Just-Noticeable Difference (JND) threshold in CIEDE2000 units (`1.0 ΔE00`).
pub const DELTA_E_JND: f64 = 1.0;
/// Clearly noticeable color difference threshold (`2.3 ΔE00`).
pub const DELTA_E_NOTICEABLE: f64 = 2.3;
/// Strong/severe visual regression color difference threshold (`10.0 ΔE00`).
pub const DELTA_E_SEVERE: f64 = 10.0;

/// 25^7 precomputed constant used in CIEDE2000 `G` and `R_C` weighting factors.
const POW_25_7: f64 = 6_103_515_625.0;

/// Global lazily initialized 256-entry exact IEC 61966-2-1 sRGB-to-linear LUT.
static SRGB_TO_LINEAR_LUT: OnceLock<[f64; 256]> = OnceLock::new();

/// Returns a reference to the 256-entry exact IEC 61966-2-1 `u8 sRGB -> f64 linear` LUT.
#[inline]
pub fn srgb_u8_to_linear_lut() -> &'static [f64; 256] {
    SRGB_TO_LINEAR_LUT.get_or_init(|| {
        let mut lut = [0.0f64; 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = srgb_channel_to_linear(i as f64 / 255.0);
        }
        lut
    })
}

/// Convert a normalized sRGB channel value in `[0.0, 1.0]` to linear light per IEC 61966-2-1.
#[inline]
pub fn srgb_channel_to_linear(c: f64) -> f64 {
    let clamped = c.clamp(0.0, 1.0);
    if clamped <= 0.04045 {
        clamped / 12.92
    } else {
        ((clamped + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a normalized linear-light channel value in `[0.0, 1.0]` back to sRGB per IEC 61966-2-1.
#[inline]
pub fn linear_to_srgb_channel(lin: f64) -> f64 {
    let clamped = lin.clamp(0.0, 1.0);
    if clamped <= 0.003_130_8 {
        clamped * 12.92
    } else {
        1.055 * clamped.powf(1.0 / 2.4) - 0.055
    }
}

/// Linear-light RGB triplet in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LinearRgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl LinearRgb {
    #[inline]
    pub const fn new(r: f64, g: f64, b: f64) -> Self {
        Self { r, g, b }
    }

    /// Relative luminance `Y` in linear Rec. 709 / sRGB primaries.
    #[inline]
    pub fn relative_luminance(self) -> f64 {
        0.212_672_9 * self.r + 0.715_152_2 * self.g + 0.072_175_0 * self.b
    }
}

/// CIE 1931 XYZ tristimulus coordinates relative to D65 (`Y = 1.0` for reference white).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct XyzD65 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl XyzD65 {
    pub const D65_WHITE: Self = Self {
        x: CIE_D65_XN,
        y: CIE_D65_YN,
        z: CIE_D65_ZN,
    };

    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }
}

/// CIE 1976 `L*a*b*` perceptual color coordinates (D65 reference white).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CieLab {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

impl CieLab {
    #[inline]
    pub const fn new(l: f64, a: f64, b: f64) -> Self {
        Self { l, a, b }
    }

    /// Metric chroma `C*ab = sqrt(a*^2 + b*^2)`.
    #[inline]
    pub fn chroma(self) -> f64 {
        self.a.hypot(self.b)
    }

    /// Metric hue angle `hab` in degrees `[0.0, 360.0)` (`0.0` for achromatic colors).
    #[inline]
    pub fn hue_deg(self) -> f64 {
        if self.a == 0.0 && self.b == 0.0 {
            return 0.0;
        }
        let h = self.b.atan2(self.a).to_degrees();
        if h < 0.0 { h + 360.0 } else { h }
    }

    /// Convert to cylindrical CIE `L*C*h°` representation.
    #[inline]
    pub fn to_lch(self) -> CieLch {
        CieLch {
            l: self.l,
            c: self.chroma(),
            h_deg: self.hue_deg(),
        }
    }
}

/// Cylindrical CIE `L*C*h°` perceptual coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CieLch {
    pub l: f64,
    pub c: f64,
    pub h_deg: f64,
}

impl CieLch {
    #[inline]
    pub const fn new(l: f64, c: f64, h_deg: f64) -> Self {
        Self { l, c, h_deg }
    }

    /// Convert cylindrical `L*C*h°` back to Cartesian `L*a*b*`.
    #[inline]
    pub fn to_lab(self) -> CieLab {
        let rad = self.h_deg.to_radians();
        let (sin_h, cos_h) = rad.sin_cos();
        CieLab {
            l: self.l,
            a: self.c * cos_h,
            b: self.c * sin_h,
        }
    }
}

/// NTSC YIQ perceptual color triplet computed on `[0.0, 255.0]` sRGB channels.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct YiqColor {
    pub y: f64,
    pub i: f64,
    pub q: f64,
}

impl YiqColor {
    #[inline]
    pub const fn new(y: f64, i: f64, q: f64) -> Self {
        Self { y, i, q }
    }
}

/// Björn Ottosson's Oklab perceptual color coordinates for fast secondary color telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct OklabColor {
    pub l: f64,
    pub a: f64,
    pub b: f64,
}

impl OklabColor {
    #[inline]
    pub const fn new(l: f64, a: f64, b: f64) -> Self {
        Self { l, a, b }
    }

    /// Euclidean perceptual distance in Oklab space.
    #[inline]
    pub fn distance(self, other: Self) -> f64 {
        let dl = self.l - other.l;
        let da = self.a - other.a;
        let db = self.b - other.b;
        (dl * dl + da * da + db * db).sqrt()
    }
}

/// Alpha-composite straight RGBA8 pixel over an opaque RGB8 backdrop (standard Porter-Duff `SrcOver`).
///
/// For fully opaque pixels (`a == 255`) this returns `[r, g, b]` with zero floating-point overhead.
#[inline]
pub fn composite_rgba_over_backdrop(rgba: [u8; 4], backdrop: [u8; 3]) -> [u8; 3] {
    let a = rgba[3];
    if a == 255 {
        return [rgba[0], rgba[1], rgba[2]];
    }
    if a == 0 {
        return backdrop;
    }
    let af = u32::from(a);
    let inv = 255 - af;
    let blend =
        |fg: u8, bg: u8| -> u8 { ((u32::from(fg) * af + u32::from(bg) * inv + 127) / 255) as u8 };
    [
        blend(rgba[0], backdrop[0]),
        blend(rgba[1], backdrop[1]),
        blend(rgba[2], backdrop[2]),
    ]
}

/// Blend straight RGBA8 pixel over an opaque RGB8 backdrop returning floating-point `[0.0, 255.0]` RGB.
///
/// Preserves exact fractional alpha blending matching `pixelmatch` YIQ evaluation.
#[inline]
pub fn blend_rgba_over_backdrop_f64(rgba: [u8; 4], backdrop: [u8; 3]) -> [f64; 3] {
    let a = rgba[3];
    if a == 255 {
        return [f64::from(rgba[0]), f64::from(rgba[1]), f64::from(rgba[2])];
    }
    if a == 0 {
        return [
            f64::from(backdrop[0]),
            f64::from(backdrop[1]),
            f64::from(backdrop[2]),
        ];
    }
    let alpha = f64::from(a) / 255.0;
    let inv = 1.0 - alpha;
    [
        f64::from(rgba[0]) * alpha + f64::from(backdrop[0]) * inv,
        f64::from(rgba[1]) * alpha + f64::from(backdrop[1]) * inv,
        f64::from(rgba[2]) * alpha + f64::from(backdrop[2]) * inv,
    ]
}

/// Convert an 8-bit sRGB triplet to linear-light RGB using the precomputed 256-entry LUT.
#[inline]
pub fn srgb8_to_linear(rgb: [u8; 3]) -> LinearRgb {
    let lut = srgb_u8_to_linear_lut();
    LinearRgb {
        r: lut[usize::from(rgb[0])],
        g: lut[usize::from(rgb[1])],
        b: lut[usize::from(rgb[2])],
    }
}

/// Convert linear-light RGB in `[0.0, 1.0]` back to 8-bit sRGB with round-to-nearest clamping.
#[inline]
pub fn linear_to_srgb8(lin: LinearRgb) -> [u8; 3] {
    let enc = |v: f64| -> u8 {
        (linear_to_srgb_channel(v) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [enc(lin.r), enc(lin.g), enc(lin.b)]
}

/// Convert linear-light sRGB to CIE 1931 XYZ (D65 reference white, IEC 61966-2-1 exact matrix).
#[inline]
pub fn linear_rgb_to_xyz_d65(lin: LinearRgb) -> XyzD65 {
    XyzD65 {
        x: 0.412_456_4 * lin.r + 0.357_576_1 * lin.g + 0.180_437_5 * lin.b,
        y: 0.212_672_9 * lin.r + 0.715_152_2 * lin.g + 0.072_175_0 * lin.b,
        z: 0.019_333_9 * lin.r + 0.119_192_0 * lin.g + 0.950_304_1 * lin.b,
    }
}

/// Convert CIE 1931 XYZ (D65) back to linear-light sRGB.
#[inline]
pub fn xyz_d65_to_linear_rgb(xyz: XyzD65) -> LinearRgb {
    LinearRgb {
        r: 3.240_454_2 * xyz.x - 1.537_138_5 * xyz.y - 0.498_531_4 * xyz.z,
        g: -0.969_266_0 * xyz.x + 1.876_010_8 * xyz.y + 0.041_556_0 * xyz.z,
        b: 0.055_643_4 * xyz.x - 0.204_025_9 * xyz.y + 1.057_225_2 * xyz.z,
    }
}

/// Convert 8-bit sRGB directly to CIE 1931 XYZ (D65).
#[inline]
pub fn srgb8_to_xyz_d65(rgb: [u8; 3]) -> XyzD65 {
    linear_rgb_to_xyz_d65(srgb8_to_linear(rgb))
}

/// Convert CIE 1931 XYZ (D65) directly to clamped 8-bit sRGB.
#[inline]
pub fn xyz_d65_to_srgb8(xyz: XyzD65) -> [u8; 3] {
    linear_to_srgb8(xyz_d65_to_linear_rgb(xyz))
}

/// CIE L*a*b* cube-root transfer function `f(t)`.
#[inline]
fn lab_forward_f(t: f64) -> f64 {
    if t > CIE_LAB_EPSILON {
        t.cbrt()
    } else {
        CIE_LAB_LINEAR_SLOPE * t + CIE_LAB_LINEAR_OFFSET
    }
}

/// Inverse CIE L*a*b* transfer function `f^-1(v)`.
#[inline]
fn lab_inverse_f(v: f64) -> f64 {
    let v3 = v * v * v;
    if v3 > CIE_LAB_EPSILON {
        v3
    } else {
        (116.0 * v - 16.0) / CIE_LAB_KAPPA
    }
}

/// Convert CIE 1931 XYZ (D65) to CIE 1976 `L*a*b*`.
#[inline]
pub fn xyz_d65_to_lab(xyz: XyzD65) -> CieLab {
    let fx = lab_forward_f(xyz.x / CIE_D65_XN);
    let fy = lab_forward_f(xyz.y / CIE_D65_YN);
    let fz = lab_forward_f(xyz.z / CIE_D65_ZN);
    CieLab {
        l: 116.0 * fy - 16.0,
        a: 500.0 * (fx - fy),
        b: 200.0 * (fy - fz),
    }
}

/// Convert CIE 1976 `L*a*b*` back to CIE 1931 XYZ (D65).
#[inline]
pub fn lab_to_xyz_d65(lab: CieLab) -> XyzD65 {
    let fy = (lab.l + 16.0) / 116.0;
    let fx = fy + lab.a / 500.0;
    let fz = fy - lab.b / 200.0;
    let xr = lab_inverse_f(fx);
    let yr = if lab.l > CIE_LAB_KAPPA * CIE_LAB_EPSILON {
        fy * fy * fy
    } else {
        lab.l / CIE_LAB_KAPPA
    };
    let zr = lab_inverse_f(fz);
    XyzD65 {
        x: xr * CIE_D65_XN,
        y: yr * CIE_D65_YN,
        z: zr * CIE_D65_ZN,
    }
}

/// Convert 8-bit sRGB to CIE 1976 `L*a*b*` (D65).
#[inline]
pub fn srgb8_to_lab(rgb: [u8; 3]) -> CieLab {
    xyz_d65_to_lab(srgb8_to_xyz_d65(rgb))
}

/// Convert RGBA8 (alpha-blended over `backdrop`) to CIE 1976 `L*a*b*` (D65).
#[inline]
pub fn rgba8_to_lab(rgba: [u8; 4], backdrop: [u8; 3]) -> CieLab {
    if rgba[3] == 255 {
        return srgb8_to_lab([rgba[0], rgba[1], rgba[2]]);
    }
    let blended = blend_rgba_over_backdrop_f64(rgba, backdrop);
    let lin = LinearRgb {
        r: srgb_channel_to_linear(blended[0] / 255.0),
        g: srgb_channel_to_linear(blended[1] / 255.0),
        b: srgb_channel_to_linear(blended[2] / 255.0),
    };
    xyz_d65_to_lab(linear_rgb_to_xyz_d65(lin))
}

/// Convert CIE 1976 `L*a*b*` (D65) back to 8-bit sRGB (clamped to sRGB gamut).
#[inline]
pub fn lab_to_srgb8(lab: CieLab) -> [u8; 3] {
    xyz_d65_to_srgb8(lab_to_xyz_d65(lab))
}

/// Convert 8-bit sRGB to Oklab perceptual space.
#[inline]
pub fn srgb8_to_oklab(rgb: [u8; 3]) -> OklabColor {
    let lin = srgb8_to_linear(rgb);
    let l = 0.412_221_470_8 * lin.r + 0.536_332_536_3 * lin.g + 0.051_445_992_9 * lin.b;
    let m = 0.211_903_498_2 * lin.r + 0.680_699_545_1 * lin.g + 0.107_396_956_6 * lin.b;
    let s = 0.088_302_461_9 * lin.r + 0.281_718_837_6 * lin.g + 0.629_978_700_5 * lin.b;

    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();

    OklabColor {
        l: 0.210_454_255_3 * l_ + 0.793_617_785_0 * m_ - 0.004_072_046_8 * s_,
        a: 1.977_998_495_1 * l_ - 2.428_592_205_0 * m_ + 0.450_593_709_9 * s_,
        b: 0.025_904_037_1 * l_ + 0.782_771_766_2 * m_ - 0.808_675_766_0 * s_,
    }
}

/// Convert `[0.0, 255.0]` RGB triplet to Kotsarenko-Ramos NTSC YIQ coordinates.
#[inline]
pub fn rgb_f64_to_yiq(r: f64, g: f64, b: f64) -> YiqColor {
    YiqColor {
        y: 0.298_895_31 * r + 0.586_622_47 * g + 0.114_482_23 * b,
        i: 0.595_977_99 * r - 0.274_176_10 * g - 0.321_801_89 * b,
        q: 0.211_470_17 * r - 0.522_617_11 * g + 0.311_146_94 * b,
    }
}

/// Convert 8-bit sRGB triplet to Kotsarenko-Ramos NTSC YIQ coordinates.
#[inline]
pub fn srgb8_to_yiq(rgb: [u8; 3]) -> YiqColor {
    rgb_f64_to_yiq(f64::from(rgb[0]), f64::from(rgb[1]), f64::from(rgb[2]))
}

// ============================================================================
// Exact CIEDE2000 (ΔE00) — Sharma, Wu & Dalal (2005)
// ============================================================================

/// Parametric weighting factors `(kL, kC, kH)` for CIEDE2000 (`ΔE00`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ciede2000Weights {
    /// Lightness parametric weighting factor (`1.0` for graphic arts / displays, `2.0` for textiles).
    pub kl: f64,
    /// Chroma parametric weighting factor (canonical `1.0`).
    pub kc: f64,
    /// Hue parametric weighting factor (canonical `1.0`).
    pub kh: f64,
}

impl Ciede2000Weights {
    /// Standard CIE reference conditions (`kL = 1, kC = 1, kH = 1`).
    pub const STANDARD: Self = Self {
        kl: 1.0,
        kc: 1.0,
        kh: 1.0,
    };

    /// Graphic-arts / screen rendering preset (`1, 1, 1`).
    pub const GRAPHIC_ARTS: Self = Self::STANDARD;

    /// Textile industry preset (`kL = 2, kC = 1, kH = 1`).
    pub const TEXTILE: Self = Self {
        kl: 2.0,
        kc: 1.0,
        kh: 1.0,
    };

    #[inline]
    pub const fn new(kl: f64, kc: f64, kh: f64) -> Self {
        Self { kl, kc, kh }
    }

    #[inline]
    fn sanitized(self) -> Self {
        Self {
            kl: if self.kl.is_finite() && self.kl > 0.0 {
                self.kl
            } else {
                1.0
            },
            kc: if self.kc.is_finite() && self.kc > 0.0 {
                self.kc
            } else {
                1.0
            },
            kh: if self.kh.is_finite() && self.kh > 0.0 {
                self.kh
            } else {
                1.0
            },
        }
    }
}

impl Default for Ciede2000Weights {
    fn default() -> Self {
        Self::STANDARD
    }
}

/// Complete intermediate and final terms of a CIEDE2000 (`ΔE00`) evaluation.
///
/// Useful for both numerical verification against Sharma-Wu-Dalal (2005) Table 1
/// and diagnosing whether a color difference is driven by lightness, chroma, or hue.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ciede2000Components {
    /// Final CIEDE2000 perceptual difference `ΔE00 >= 0.0`.
    pub delta_e: f64,
    /// Lightness difference `ΔL' = L2* - L1*`.
    pub delta_l_prime: f64,
    /// Chroma difference `ΔC' = C2' - C1'`.
    pub delta_c_prime: f64,
    /// Metric hue difference `ΔH' = 2 * sqrt(C1' * C2') * sin(Δh' / 2)`.
    pub delta_h_prime: f64,
    /// Lightness weighting function `SL`.
    pub sl: f64,
    /// Chroma weighting function `SC`.
    pub sc: f64,
    /// Hue weighting function `SH`.
    pub sh: f64,
    /// Blue-region chroma-hue interaction rotation term `RT`.
    pub rt: f64,
    /// Mean lightness `L_bar'`.
    pub l_bar_prime: f64,
    /// Mean modified chroma `C_bar'`.
    pub c_bar_prime: f64,
    /// Mean modified hue angle `h_bar'` in degrees `[0, 360)`.
    pub h_bar_prime_deg: f64,
    /// Chroma rescaling factor `G`.
    pub g_factor: f64,
    /// Hue angle harmonic modulation factor `T`.
    pub t_factor: f64,
    /// Rotation angle `Δθ` in degrees.
    pub delta_theta_deg: f64,
}

/// Compute modified hue angle `h'` in degrees `[0.0, 360.0)` per Sharma-Wu-Dalal Eq. (7).
#[inline]
fn ciede2000_hue_prime_deg(a_prime: f64, b: f64) -> f64 {
    if a_prime == 0.0 && b == 0.0 {
        return 0.0;
    }
    let h = b.atan2(a_prime) * (180.0 / PI);
    if h < 0.0 { h + 360.0 } else { h }
}

/// Compute full Sharma-Wu-Dalal (2005) CIEDE2000 (`ΔE00`) decomposition between two CIE `L*a*b*` colors.
pub fn ciede2000_lab_components(
    lab1: CieLab,
    lab2: CieLab,
    weights: Ciede2000Weights,
) -> Ciede2000Components {
    let w = weights.sanitized();

    // Step 1: Calculate C'i and h'i — Equations (2)-(7)
    let c1 = lab1.a.hypot(lab1.b);
    let c2 = lab2.a.hypot(lab2.b);
    let c_bar = 0.5 * (c1 + c2);
    let c_bar_7 = c_bar.powi(7);
    let g_factor = 0.5 * (1.0 - (c_bar_7 / (c_bar_7 + POW_25_7)).sqrt());

    let a1_prime = (1.0 + g_factor) * lab1.a;
    let a2_prime = (1.0 + g_factor) * lab2.a;
    let c1_prime = a1_prime.hypot(lab1.b);
    let c2_prime = a2_prime.hypot(lab2.b);
    let h1_prime = ciede2000_hue_prime_deg(a1_prime, lab1.b);
    let h2_prime = ciede2000_hue_prime_deg(a2_prime, lab2.b);

    // Step 2: Calculate ΔL', ΔC', ΔH' — Equations (8)-(11)
    let delta_l_prime = lab2.l - lab1.l;
    let delta_c_prime = c2_prime - c1_prime;

    let c_prod = c1_prime * c2_prime;
    let delta_h_deg = if c_prod == 0.0 {
        0.0
    } else {
        let diff = h2_prime - h1_prime;
        if diff.abs() <= 180.0 {
            diff
        } else if diff > 180.0 {
            diff - 360.0
        } else {
            diff + 360.0
        }
    };
    let delta_h_prime = 2.0 * c_prod.sqrt() * (delta_h_deg * 0.5).to_radians().sin();

    // Step 3: Calculate CIEDE2000 Color-Difference ΔE00 — Equations (12)-(22)
    let l_bar_prime = 0.5 * (lab1.l + lab2.l);
    let c_bar_prime = 0.5 * (c1_prime + c2_prime);

    let h_bar_prime_deg = if c_prod == 0.0 {
        h1_prime + h2_prime
    } else if (h1_prime - h2_prime).abs() <= 180.0 {
        0.5 * (h1_prime + h2_prime)
    } else if (h1_prime + h2_prime) < 360.0 {
        0.5 * (h1_prime + h2_prime + 360.0)
    } else {
        0.5 * (h1_prime + h2_prime - 360.0)
    };

    let t_factor = 1.0 - 0.17 * (h_bar_prime_deg - 30.0).to_radians().cos()
        + 0.24 * (2.0 * h_bar_prime_deg).to_radians().cos()
        + 0.32 * (3.0 * h_bar_prime_deg + 6.0).to_radians().cos()
        - 0.20 * (4.0 * h_bar_prime_deg - 63.0).to_radians().cos();

    let theta_ratio = (h_bar_prime_deg - 275.0) / 25.0;
    let delta_theta_deg = 30.0 * (-(theta_ratio * theta_ratio)).exp();

    let c_bar_prime_7 = c_bar_prime.powi(7);
    let r_c = 2.0 * (c_bar_prime_7 / (c_bar_prime_7 + POW_25_7)).sqrt();

    let l_minus_50_sq = (l_bar_prime - 50.0) * (l_bar_prime - 50.0);
    let sl = 1.0 + (0.015 * l_minus_50_sq) / (20.0 + l_minus_50_sq).sqrt();
    let sc = 1.0 + 0.045 * c_bar_prime;
    let sh = 1.0 + 0.015 * c_bar_prime * t_factor;
    let rt = -(2.0 * delta_theta_deg).to_radians().sin() * r_c;

    let term_l = delta_l_prime / (w.kl * sl);
    let term_c = delta_c_prime / (w.kc * sc);
    let term_h = delta_h_prime / (w.kh * sh);

    let sum_sq =
        (term_l * term_l + term_c * term_c + term_h * term_h + rt * term_c * term_h).max(0.0);
    let delta_e = sum_sq.sqrt();

    Ciede2000Components {
        delta_e,
        delta_l_prime,
        delta_c_prime,
        delta_h_prime,
        sl,
        sc,
        sh,
        rt,
        l_bar_prime,
        c_bar_prime,
        h_bar_prime_deg,
        g_factor,
        t_factor,
        delta_theta_deg,
    }
}

/// Compute exact CIEDE2000 (`ΔE00`) with standard weights `(1, 1, 1)` between two `CieLab` values.
#[inline]
pub fn ciede2000_lab(lab1: CieLab, lab2: CieLab) -> f64 {
    ciede2000_lab_components(lab1, lab2, Ciede2000Weights::STANDARD).delta_e
}

/// Compute exact CIEDE2000 (`ΔE00`) with custom parametric weights `(kL, kC, kH)`.
#[inline]
pub fn ciede2000_lab_weighted(lab1: CieLab, lab2: CieLab, weights: Ciede2000Weights) -> f64 {
    ciede2000_lab_components(lab1, lab2, weights).delta_e
}

/// Compute exact CIEDE2000 (`ΔE00`) between two opaque 8-bit sRGB colors.
#[inline]
pub fn ciede2000_srgb8(rgb1: [u8; 3], rgb2: [u8; 3]) -> f64 {
    if rgb1 == rgb2 {
        return 0.0;
    }
    ciede2000_lab(srgb8_to_lab(rgb1), srgb8_to_lab(rgb2))
}

/// Compute exact CIEDE2000 (`ΔE00`) between two straight RGBA8 pixels composited over `backdrop`.
#[inline]
pub fn ciede2000_rgba8(
    rgba1: [u8; 4],
    rgba2: [u8; 4],
    backdrop: [u8; 3],
    weights: Ciede2000Weights,
) -> f64 {
    if rgba1 == rgba2 {
        return 0.0;
    }
    ciede2000_lab_weighted(
        rgba8_to_lab(rgba1, backdrop),
        rgba8_to_lab(rgba2, backdrop),
        weights,
    )
}

/// Compute exact CIEDE2000 (`ΔE00`) between two hwp2x [`PaintColor`] values over a white backdrop.
#[inline]
pub fn ciede2000_paint_color(a: PaintColor, b: PaintColor) -> f64 {
    ciede2000_rgba8(
        [a.r, a.g, a.b, a.a],
        [b.r, b.g, b.b, b.a],
        [255, 255, 255],
        Ciede2000Weights::STANDARD,
    )
}

/// Compute exact CIEDE2000 (`ΔE00`) between two hwp2x [`ColorRef`] values.
#[inline]
pub fn ciede2000_color_ref(a: ColorRef, b: ColorRef) -> f64 {
    ciede2000_srgb8([a.r, a.g, a.b], [b.r, b.g, b.b])
}

/// Classic CIE76 Euclidean `ΔE*ab` distance in `L*a*b*` space (for cross-metric reference).
#[inline]
pub fn cie76_lab(lab1: CieLab, lab2: CieLab) -> f64 {
    let dl = lab2.l - lab1.l;
    let da = lab2.a - lab1.a;
    let db = lab2.b - lab1.b;
    (dl * dl + da * da + db * db).sqrt()
}

/// CIE94 perceptual color difference (`ΔE*94`, graphic arts defaults `kL=1, K1=0.045, K2=0.015`).
pub fn cie94_lab(lab1: CieLab, lab2: CieLab) -> f64 {
    let dl = lab1.l - lab2.l;
    let da = lab1.a - lab2.a;
    let db = lab1.b - lab2.b;
    let c1 = lab1.chroma();
    let c2 = lab2.chroma();
    let dc = c1 - c2;
    let dh_sq = (da * da + db * db - dc * dc).max(0.0);
    let sc = 1.0 + 0.045 * c1;
    let sh = 1.0 + 0.015 * c1;
    (dl * dl + (dc / sc).powi(2) + dh_sq / (sh * sh)).sqrt()
}

/// Perceptual severity classification of a single `ΔE00` measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeltaESeverityTier {
    /// `ΔE00 == 0.0` (exact colorimetric match).
    Exact,
    /// `0.0 < ΔE00 <= 1.0` (imperceptible to human observers).
    Imperceptible,
    /// `1.0 < ΔE00 <= 2.3` (barely perceptible on close side-by-side inspection).
    BarelyNoticeable,
    /// `2.3 < ΔE00 <= 5.0` (noticeable difference at normal viewing distance).
    Noticeable,
    /// `5.0 < ΔE00 <= 10.0` (clearly different shade/color).
    Strong,
    /// `ΔE00 > 10.0` (dramatic color mismatch / wrong ink or fill).
    Severe,
}

impl DeltaESeverityTier {
    #[inline]
    pub fn from_delta_e(de: f64) -> Self {
        if de <= 0.0 {
            Self::Exact
        } else if de <= DELTA_E_JND {
            Self::Imperceptible
        } else if de <= DELTA_E_NOTICEABLE {
            Self::BarelyNoticeable
        } else if de <= 5.0 {
            Self::Noticeable
        } else if de <= DELTA_E_SEVERE {
            Self::Strong
        } else {
            Self::Severe
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Exact => "Exact Match",
            Self::Imperceptible => "Imperceptible (<= 1.0 dE)",
            Self::BarelyNoticeable => "Barely Noticeable (1.0 - 2.3 dE)",
            Self::Noticeable => "Noticeable (2.3 - 5.0 dE)",
            Self::Strong => "Strong Drift (5.0 - 10.0 dE)",
            Self::Severe => "Severe Mismatch (> 10.0 dE)",
        }
    }

    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::Exact => "완전 일치",
            Self::Imperceptible => "인지 불가 (<= 1.0 dE)",
            Self::BarelyNoticeable => "미세 차이 (1.0 - 2.3 dE)",
            Self::Noticeable => "인지 가능 차이 (2.3 - 5.0 dE)",
            Self::Strong => "뚜렷한 색상 편차 (5.0 - 10.0 dE)",
            Self::Severe => "심각한 색상 불일치 (> 10.0 dE)",
        }
    }
}

/// 9-bin histogram of per-pixel CIEDE2000 values for regression triage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeltaEHistogram {
    /// `ΔE00 == 0.0`
    pub exact_zero: usize,
    /// `0.0 < ΔE00 <= 0.5`
    pub le_0_5: usize,
    /// `0.5 < ΔE00 <= 1.0`
    pub le_1_0: usize,
    /// `1.0 < ΔE00 <= 2.3`
    pub le_2_3: usize,
    /// `2.3 < ΔE00 <= 5.0`
    pub le_5_0: usize,
    /// `5.0 < ΔE00 <= 10.0`
    pub le_10_0: usize,
    /// `10.0 < ΔE00 <= 25.0`
    pub le_25_0: usize,
    /// `25.0 < ΔE00 <= 50.0`
    pub le_50_0: usize,
    /// `ΔE00 > 50.0`
    pub gt_50_0: usize,
}

impl DeltaEHistogram {
    #[inline]
    pub fn record(&mut self, de: f64) {
        if de <= 0.0 {
            self.exact_zero += 1;
        } else if de <= 0.5 {
            self.le_0_5 += 1;
        } else if de <= 1.0 {
            self.le_1_0 += 1;
        } else if de <= 2.3 {
            self.le_2_3 += 1;
        } else if de <= 5.0 {
            self.le_5_0 += 1;
        } else if de <= 10.0 {
            self.le_10_0 += 1;
        } else if de <= 25.0 {
            self.le_25_0 += 1;
        } else if de <= 50.0 {
            self.le_50_0 += 1;
        } else {
            self.gt_50_0 += 1;
        }
    }

    /// Total count of all recorded pixels.
    #[inline]
    pub const fn total(&self) -> usize {
        self.exact_zero
            + self.le_0_5
            + self.le_1_0
            + self.le_2_3
            + self.le_5_0
            + self.le_10_0
            + self.le_25_0
            + self.le_50_0
            + self.gt_50_0
    }

    /// Count of pixels exceeding the JND (`ΔE00 > 1.0`).
    #[inline]
    pub const fn above_jnd(&self) -> usize {
        self.le_2_3 + self.le_5_0 + self.le_10_0 + self.le_25_0 + self.le_50_0 + self.gt_50_0
    }

    /// Count of pixels with clearly noticeable differences (`ΔE00 > 2.3`).
    #[inline]
    pub const fn above_noticeable(&self) -> usize {
        self.le_5_0 + self.le_10_0 + self.le_25_0 + self.le_50_0 + self.gt_50_0
    }

    /// Count of pixels with severe color mismatches (`ΔE00 > 10.0`).
    #[inline]
    pub const fn above_severe(&self) -> usize {
        self.le_25_0 + self.le_50_0 + self.gt_50_0
    }
}

/// Complete per-pixel CIEDE2000 (`ΔE00`) analysis result over a pair of RGBA8 images.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ciede2000MapResult {
    pub width: u32,
    pub height: u32,
    pub evaluated_pixels: usize,
    pub mean_delta_e: f64,
    pub mean_nonzero_delta_e: f64,
    pub median_delta_e: f64,
    pub p90_delta_e: f64,
    pub p95_delta_e: f64,
    pub p99_delta_e: f64,
    pub max_delta_e: f64,
    pub std_dev_delta_e: f64,
    pub max_location: Option<(u32, u32)>,
    pub jnd_exceeded_count: usize,
    pub noticeable_count: usize,
    pub severe_count: usize,
    pub histogram: DeltaEHistogram,
    /// Per-pixel `ΔE00` map (`len == width * height`; `0.0` for masked or identical pixels).
    #[serde(skip)]
    pub delta_e_map: Vec<f32>,
}

/// Compute a quantile (`q` in `[0.0, 1.0]`) on a sorted non-empty slice of `f32` values.
fn sorted_quantile_f32(sorted: &[f32], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let clamped = q.clamp(0.0, 1.0);
    let pos = clamped * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        f64::from(sorted[lo])
    } else {
        let frac = pos - lo as f64;
        f64::from(sorted[lo]) * (1.0 - frac) + f64::from(sorted[hi]) * frac
    }
}

/// Compute exact per-pixel CIEDE2000 (`ΔE00`) map and summary percentiles across two RGBA8 images.
///
/// Optional `ignore_mask` (length `width * height`, `true` = skip pixel) excludes dynamic areas.
pub fn compute_ciede2000_map(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    backdrop: [u8; 3],
    weights: Ciede2000Weights,
    ignore_mask: Option<&[bool]>,
) -> Ciede2000MapResult {
    let pixel_count = width as usize * height as usize;
    let mut delta_e_map = vec![0.0f32; pixel_count];
    let mut histogram = DeltaEHistogram::default();

    if pixel_count == 0 || rgba_a.len() < pixel_count * 4 || rgba_b.len() < pixel_count * 4 {
        return Ciede2000MapResult {
            width,
            height,
            evaluated_pixels: 0,
            mean_delta_e: 0.0,
            mean_nonzero_delta_e: 0.0,
            median_delta_e: 0.0,
            p90_delta_e: 0.0,
            p95_delta_e: 0.0,
            p99_delta_e: 0.0,
            max_delta_e: 0.0,
            std_dev_delta_e: 0.0,
            max_location: None,
            jnd_exceeded_count: 0,
            noticeable_count: 0,
            severe_count: 0,
            histogram,
            delta_e_map,
        };
    }

    let w_sanitized = weights.sanitized();
    let mut evaluated_pixels = 0usize;
    let mut nonzero_count = 0usize;
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut max_de = 0.0f64;
    let mut max_loc: Option<(u32, u32)> = None;
    let mut samples_for_percentiles = Vec::with_capacity(pixel_count);

    for (idx, de_slot) in delta_e_map.iter_mut().enumerate().take(pixel_count) {
        if let Some(mask) = ignore_mask
            && mask.get(idx).copied().unwrap_or(false)
        {
            continue;
        }
        evaluated_pixels += 1;
        let off = idx * 4;
        let pa = [
            rgba_a[off],
            rgba_a[off + 1],
            rgba_a[off + 2],
            rgba_a[off + 3],
        ];
        let pb = [
            rgba_b[off],
            rgba_b[off + 1],
            rgba_b[off + 2],
            rgba_b[off + 3],
        ];

        let de = if pa == pb {
            0.0
        } else {
            ciede2000_rgba8(pa, pb, backdrop, w_sanitized)
        };

        *de_slot = de as f32;
        histogram.record(de);
        samples_for_percentiles.push(de as f32);

        if de > 0.0 {
            nonzero_count += 1;
            sum += de;
            sum_sq += de * de;
            if de > max_de {
                max_de = de;
                let x = (idx % width as usize) as u32;
                let y = (idx / width as usize) as u32;
                max_loc = Some((x, y));
            }
        }
    }

    let mean_delta_e = if evaluated_pixels > 0 {
        sum / evaluated_pixels as f64
    } else {
        0.0
    };
    let mean_nonzero_delta_e = if nonzero_count > 0 {
        sum / nonzero_count as f64
    } else {
        0.0
    };
    let variance = if evaluated_pixels > 0 {
        (sum_sq / evaluated_pixels as f64 - mean_delta_e * mean_delta_e).max(0.0)
    } else {
        0.0
    };

    samples_for_percentiles.sort_unstable_by(f32::total_cmp);
    let median_delta_e = sorted_quantile_f32(&samples_for_percentiles, 0.50);
    let p90_delta_e = sorted_quantile_f32(&samples_for_percentiles, 0.90);
    let p95_delta_e = sorted_quantile_f32(&samples_for_percentiles, 0.95);
    let p99_delta_e = sorted_quantile_f32(&samples_for_percentiles, 0.99);

    Ciede2000MapResult {
        width,
        height,
        evaluated_pixels,
        mean_delta_e,
        mean_nonzero_delta_e,
        median_delta_e,
        p90_delta_e,
        p95_delta_e,
        p99_delta_e,
        max_delta_e: max_de,
        std_dev_delta_e: variance.sqrt(),
        max_location: max_loc,
        jnd_exceeded_count: histogram.above_jnd(),
        noticeable_count: histogram.above_noticeable(),
        severe_count: histogram.above_severe(),
        histogram,
        delta_e_map,
    }
}

/// Evaluate CIEDE2000 statistics strictly within a rectangular pixel region of interest `[x, y, w, h]`.
pub fn compute_ciede2000_roi(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    roi: [u32; 4],
    backdrop: [u8; 3],
) -> (f64, f64, Option<(u32, u32)>) {
    let [roi_x, roi_y, roi_w, roi_h] = roi;
    if width == 0 || height == 0 || roi_w == 0 || roi_h == 0 || roi_x >= width || roi_y >= height {
        return (0.0, 0.0, None);
    }
    let x_end = (roi_x.saturating_add(roi_w)).min(width);
    let y_end = (roi_y.saturating_add(roi_h)).min(height);
    let mut sum = 0.0f64;
    let mut count = 0usize;
    let mut max_de = 0.0f64;
    let mut peak = None;

    for y in roi_y..y_end {
        for x in roi_x..x_end {
            let off = (y as usize * width as usize + x as usize) * 4;
            if off + 4 > rgba_a.len() || off + 4 > rgba_b.len() {
                continue;
            }
            let pa = [
                rgba_a[off],
                rgba_a[off + 1],
                rgba_a[off + 2],
                rgba_a[off + 3],
            ];
            let pb = [
                rgba_b[off],
                rgba_b[off + 1],
                rgba_b[off + 2],
                rgba_b[off + 3],
            ];
            let de = ciede2000_rgba8(pa, pb, backdrop, Ciede2000Weights::STANDARD);
            sum += de;
            count += 1;
            if de > max_de {
                max_de = de;
                peak = Some((x, y));
            }
        }
    }
    let mean = if count > 0 { sum / count as f64 } else { 0.0 };
    (mean, max_de, peak)
}

// ============================================================================
// YIQ Anti-Aliasing-Aware Pixelmatch (Kotsarenko-Ramos 2010 + Vysniauskas 2009)
// ============================================================================

/// Configuration for the YIQ Anti-Aliasing-Aware Pixelmatch engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YiqPixelmatchConfig {
    /// Matching threshold in `[0.0, 1.0]` (`0.0` = strict byte parity, `0.1` = standard visual match).
    /// Converted internally to `max_delta = YIQ_MAX_DELTA * threshold^2`.
    pub threshold: f64,
    /// When `true`, anti-aliased edge pixels are counted as diffs rather than filtered out.
    pub include_aa: bool,
    /// Opaque RGB8 backdrop used to blend translucent pixels during YIQ comparison.
    pub backdrop: [u8; 3],
    /// Minimum alpha difference (0..=255) to flag `AlphaOnlyDiff` when composited RGB matches.
    pub alpha_diff_threshold: u8,
    /// Whether to populate the per-pixel `yiq_delta_map` vector (`len == width * height`).
    pub produce_delta_map: bool,
}

impl Default for YiqPixelmatchConfig {
    fn default() -> Self {
        Self {
            threshold: 0.1,
            include_aa: false,
            backdrop: [255, 255, 255],
            alpha_diff_threshold: 2,
            produce_delta_map: true,
        }
    }
}

impl YiqPixelmatchConfig {
    /// Strict near-exact preset (`threshold = 0.02`, AA filtering enabled).
    pub fn strict() -> Self {
        Self {
            threshold: 0.02,
            include_aa: false,
            ..Self::default()
        }
    }

    /// Subpixel/font-rendering tolerant preset (`threshold = 0.12`, AA filtering enabled).
    pub fn font_tolerant() -> Self {
        Self {
            threshold: 0.12,
            include_aa: false,
            ..Self::default()
        }
    }

    #[inline]
    pub fn effective_max_delta(&self) -> f64 {
        let t = if self.threshold.is_finite() {
            self.threshold.clamp(0.0, 1.0)
        } else {
            0.1
        };
        YIQ_MAX_DELTA * t * t
    }
}

/// Per-pixel classification emitted by the YIQ anti-aliasing-aware matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PixelDiffClass {
    /// Exact RGBA8 match (or excluded by ignore mask).
    Identical,
    /// Differing RGBA bytes, but within YIQ perceptual threshold.
    SubThreshold,
    /// Exceeds YIQ threshold, but classified as a 1px anti-aliasing edge pixel via 3×3 gradient test.
    AntiAliasedEdge,
    /// Genuine perceptual regression (exceeds YIQ threshold and is not an AA edge pixel).
    PerceptualDiff,
    /// RGB matches after backdrop compositing, but raw alpha channel differs significantly.
    AlphaOnlyDiff,
}

impl PixelDiffClass {
    /// Returns `true` if this pixel is counted as a raw difference (above perceptual threshold).
    #[inline]
    pub const fn is_raw_diff(self) -> bool {
        matches!(
            self,
            Self::AntiAliasedEdge | Self::PerceptualDiff | Self::AlphaOnlyDiff
        )
    }

    /// Returns `true` if this pixel is counted as a real (non-AA) visual regression.
    #[inline]
    pub const fn is_real_regression(self) -> bool {
        matches!(self, Self::PerceptualDiff | Self::AlphaOnlyDiff)
    }
}

/// Compute signed Kotsarenko-Ramos YIQ perceptual color difference between two RGBA8 pixels.
///
/// - When `y_only` is `true`, returns only signed luminance difference `ΔY = Y(a) - Y(b)`
///   (used by the 3×3 anti-aliasing slope detector).
/// - When `y_only` is `false`, returns signed weighted squared YIQ distance
///   `sign(ΔY) * (0.5053*ΔY^2 + 0.299*ΔI^2 + 0.1957*ΔQ^2)`.
#[inline]
pub fn yiq_color_delta_rgba_signed(
    rgba_a: [u8; 4],
    rgba_b: [u8; 4],
    backdrop: [u8; 3],
    y_only: bool,
) -> f64 {
    if rgba_a == rgba_b {
        return 0.0;
    }

    let [r1, g1, b1] = blend_rgba_over_backdrop_f64(rgba_a, backdrop);
    let [r2, g2, b2] = blend_rgba_over_backdrop_f64(rgba_b, backdrop);

    let dr = r1 - r2;
    let dg = g1 - g2;
    let db = b1 - b2;

    if dr == 0.0 && dg == 0.0 && db == 0.0 {
        return 0.0;
    }

    let dy = 0.298_895_31 * dr + 0.586_622_47 * dg + 0.114_482_23 * db;
    if y_only {
        return dy;
    }

    let di = 0.595_977_99 * dr - 0.274_176_10 * dg - 0.321_801_89 * db;
    let dq = 0.211_470_17 * dr - 0.522_617_11 * dg + 0.311_146_94 * db;
    let delta = 0.5053 * dy * dy + 0.299 * di * di + 0.1957 * dq * dq;

    if dy > 0.0 { -delta } else { delta }
}

/// Compute unsigned (non-negative) Kotsarenko-Ramos YIQ squared perceptual distance (`0.0..=35215.0`).
#[inline]
pub fn yiq_color_delta_unsigned(rgba_a: [u8; 4], rgba_b: [u8; 4], backdrop: [u8; 3]) -> f64 {
    yiq_color_delta_rgba_signed(rgba_a, rgba_b, backdrop, false).abs()
}

/// Helper reading an RGBA8 pixel from a flat slice at `(x, y)`.
#[inline]
fn read_rgba(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let off = (y as usize * width as usize + x as usize) * 4;
    [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
}

/// Returns `true` if pixel `(x1, y1)` has at least 3 identical pixels (including itself, i.e. > 2)
/// in its 3×3 neighborhood in `img`, indicating a flat/solid interior region rather than a 1px edge.
fn has_many_siblings(img: &[u8], x1: u32, y1: u32, width: u32, height: u32) -> bool {
    let x0 = x1.saturating_sub(1);
    let y0 = y1.saturating_sub(1);
    let x2 = (x1 + 1).min(width - 1);
    let y2 = (y1 + 1).min(height - 1);
    let center = read_rgba(img, width, x1, y1);

    // Boundary pixels are treated as having an implicit matching neighbor outside the frame.
    let mut zeroes: u32 = if x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2 {
        1
    } else {
        0
    };

    for y in y0..=y2 {
        for x in x0..=x2 {
            if x == x1 && y == y1 {
                continue;
            }
            if read_rgba(img, width, x, y) == center {
                zeroes += 1;
                if zeroes > 2 {
                    return true;
                }
            }
        }
    }
    false
}

/// Vysniauskas (2009) 3×3 luminance gradient extremum anti-aliasing edge detector.
///
/// Determines whether pixel `(x1, y1)` in `img_a` sits on a 1-pixel anti-aliased edge transition
/// between two uniform regions (confirmed in both `img_a` and optional counterpart `img_b`).
///
/// Crucially:
/// - Pixels inside a flat/solid changed block have `zeroes > 2` (flat 3×3 neighborhood) -> `false`.
/// - Pixels on a 1px crisp high-contrast step without intermediate gray slope lack either a
///   strictly darker (`min < 0`) or strictly brighter (`max > 0`) neighbor -> `false`.
/// - Only pixels exhibiting a monotonic intensity slope flanked on both sides by solid sibling
///   pixels in both images return `true`.
pub fn is_antialiased_pixel(
    img_a: &[u8],
    x1: u32,
    y1: u32,
    width: u32,
    height: u32,
    img_b: Option<&[u8]>,
    backdrop: [u8; 3],
) -> bool {
    if width < 3 || height < 3 || x1 >= width || y1 >= height {
        return false;
    }

    let x0 = x1.saturating_sub(1);
    let y0 = y1.saturating_sub(1);
    let x2 = (x1 + 1).min(width - 1);
    let y2 = (y1 + 1).min(height - 1);

    let center = read_rgba(img_a, width, x1, y1);
    let mut zeroes: u32 = if x1 == x0 || x1 == x2 || y1 == y0 || y1 == y2 {
        1
    } else {
        0
    };
    let mut min_delta = 0.0f64;
    let mut max_delta = 0.0f64;
    let mut min_x = x1;
    let mut min_y = y1;
    let mut max_x = x1;
    let mut max_y = y1;

    for y in y0..=y2 {
        for x in x0..=x2 {
            if x == x1 && y == y1 {
                continue;
            }
            let neighbor = read_rgba(img_a, width, x, y);
            let delta = yiq_color_delta_rgba_signed(center, neighbor, backdrop, true);
            if delta == 0.0 {
                zeroes += 1;
                if zeroes > 2 {
                    return false;
                }
            } else if delta < min_delta {
                min_delta = delta;
                min_x = x;
                min_y = y;
            } else if delta > max_delta {
                max_delta = delta;
                max_x = x;
                max_y = y;
            }
        }
    }

    // Must have BOTH a strictly darker and a strictly brighter neighbor to be an AA slope pixel.
    if min_delta == 0.0 || max_delta == 0.0 {
        return false;
    }

    // Confirm that either the darkest or brightest adjacent extremum belongs to a solid region
    // (has > 2 matching siblings) in BOTH images.
    let darkest_solid = has_many_siblings(img_a, min_x, min_y, width, height)
        && img_b
            .map(|b| has_many_siblings(b, min_x, min_y, width, height))
            .unwrap_or(true);

    let brightest_solid = has_many_siblings(img_a, max_x, max_y, width, height)
        && img_b
            .map(|b| has_many_siblings(b, max_x, max_y, width, height))
            .unwrap_or(true);

    darkest_solid || brightest_solid
}

/// Complete output of the YIQ Anti-Aliasing-Aware Pixelmatch comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct YiqPixelmatchResult {
    pub width: u32,
    pub height: u32,
    pub evaluated_pixels: usize,
    pub identical_pixels: usize,
    pub sub_threshold_pixels: usize,
    pub aa_pixels: usize,
    pub alpha_only_pixels: usize,
    /// Total differing pixels exceeding YIQ threshold (including AA edge pixels).
    pub raw_diff_pixels: usize,
    /// Real regression pixels after filtering out 1px AA edge transitions.
    pub aa_filtered_diff_pixels: usize,
    /// Percentage (`0.0..=100.0`) of evaluated pixels that differ before AA filtering.
    pub raw_diff_percent: f64,
    /// Percentage (`0.0..=100.0`) of evaluated pixels that differ after AA filtering.
    pub aa_filtered_diff_percent: f64,
    /// Percentage (`0.0..=100.0`) of evaluated pixels classified as anti-aliasing edge shifts.
    pub aa_percent: f64,
    /// Mean unsigned YIQ squared distance across evaluated pixels (`0.0..=35215.0`).
    pub mean_yiq_delta: f64,
    /// Maximum unsigned YIQ squared distance observed across evaluated pixels.
    pub max_yiq_delta: f64,
    /// Normalized perceptual YIQ score (`sqrt(delta / YIQ_MAX_DELTA)` averaged, `0.0..=1.0`).
    pub mean_yiq_normalized: f64,
    /// Per-pixel classification map (`len == width * height`).
    #[serde(skip)]
    pub classification_map: Vec<PixelDiffClass>,
    /// Optional per-pixel signed YIQ delta (`len == width * height` when `produce_delta_map`).
    #[serde(skip)]
    pub yiq_delta_map: Vec<f32>,
}

/// Run the full Kotsarenko-Ramos YIQ + Vysniauskas 3×3 AA-aware pixel matcher over two RGBA8 images.
pub fn compute_yiq_pixelmatch(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    config: &YiqPixelmatchConfig,
    ignore_mask: Option<&[bool]>,
) -> YiqPixelmatchResult {
    let pixel_count = width as usize * height as usize;
    let mut classification_map = vec![PixelDiffClass::Identical; pixel_count];
    let mut yiq_delta_map = if config.produce_delta_map {
        vec![0.0f32; pixel_count]
    } else {
        Vec::new()
    };

    if pixel_count == 0 || rgba_a.len() < pixel_count * 4 || rgba_b.len() < pixel_count * 4 {
        return YiqPixelmatchResult {
            width,
            height,
            evaluated_pixels: 0,
            identical_pixels: 0,
            sub_threshold_pixels: 0,
            aa_pixels: 0,
            alpha_only_pixels: 0,
            raw_diff_pixels: 0,
            aa_filtered_diff_pixels: 0,
            raw_diff_percent: 0.0,
            aa_filtered_diff_percent: 0.0,
            aa_percent: 0.0,
            mean_yiq_delta: 0.0,
            max_yiq_delta: 0.0,
            mean_yiq_normalized: 0.0,
            classification_map,
            yiq_delta_map,
        };
    }

    let max_delta = config.effective_max_delta();
    let backdrop = config.backdrop;

    let mut evaluated_pixels = 0usize;
    let mut identical_pixels = 0usize;
    let mut sub_threshold_pixels = 0usize;
    let mut aa_pixels = 0usize;
    let mut alpha_only_pixels = 0usize;
    let mut perceptual_diff_pixels = 0usize;
    let mut sum_delta = 0.0f64;
    let mut sum_norm = 0.0f64;
    let mut max_observed = 0.0f64;

    for y in 0..height {
        let row_base = y as usize * width as usize;
        for x in 0..width {
            let idx = row_base + x as usize;
            if let Some(mask) = ignore_mask
                && mask.get(idx).copied().unwrap_or(false)
            {
                continue;
            }
            evaluated_pixels += 1;

            let off = idx * 4;
            let pa = [
                rgba_a[off],
                rgba_a[off + 1],
                rgba_a[off + 2],
                rgba_a[off + 3],
            ];
            let pb = [
                rgba_b[off],
                rgba_b[off + 1],
                rgba_b[off + 2],
                rgba_b[off + 3],
            ];

            if pa == pb {
                identical_pixels += 1;
                continue;
            }

            let signed_delta = yiq_color_delta_rgba_signed(pa, pb, backdrop, false);
            let abs_delta = signed_delta.abs();
            if config.produce_delta_map {
                yiq_delta_map[idx] = signed_delta as f32;
            }
            sum_delta += abs_delta;
            sum_norm += (abs_delta / YIQ_MAX_DELTA).sqrt();
            if abs_delta > max_observed {
                max_observed = abs_delta;
            }

            if abs_delta > max_delta {
                // Check whether pixel sits on a 1px anti-aliasing slope in either image.
                let is_aa = !config.include_aa
                    && (is_antialiased_pixel(rgba_a, x, y, width, height, Some(rgba_b), backdrop)
                        || is_antialiased_pixel(
                            rgba_b,
                            x,
                            y,
                            width,
                            height,
                            Some(rgba_a),
                            backdrop,
                        ));

                if is_aa {
                    aa_pixels += 1;
                    classification_map[idx] = PixelDiffClass::AntiAliasedEdge;
                } else {
                    perceptual_diff_pixels += 1;
                    classification_map[idx] = PixelDiffClass::PerceptualDiff;
                }
            } else if abs_delta == 0.0
                && pa[3].abs_diff(pb[3]) >= config.alpha_diff_threshold
                && config.alpha_diff_threshold > 0
            {
                alpha_only_pixels += 1;
                classification_map[idx] = PixelDiffClass::AlphaOnlyDiff;
            } else {
                sub_threshold_pixels += 1;
                classification_map[idx] = PixelDiffClass::SubThreshold;
            }
        }
    }

    let raw_diff_pixels = aa_pixels + perceptual_diff_pixels + alpha_only_pixels;
    let aa_filtered_diff_pixels = if config.include_aa {
        raw_diff_pixels
    } else {
        perceptual_diff_pixels + alpha_only_pixels
    };

    let denom = evaluated_pixels.max(1) as f64;
    let raw_diff_percent = (raw_diff_pixels as f64 / denom) * 100.0;
    let aa_filtered_diff_percent = (aa_filtered_diff_pixels as f64 / denom) * 100.0;
    let aa_percent = (aa_pixels as f64 / denom) * 100.0;
    let mean_yiq_delta = if evaluated_pixels > 0 {
        sum_delta / denom
    } else {
        0.0
    };
    let mean_yiq_normalized = if evaluated_pixels > 0 {
        sum_norm / denom
    } else {
        0.0
    };

    YiqPixelmatchResult {
        width,
        height,
        evaluated_pixels,
        identical_pixels,
        sub_threshold_pixels,
        aa_pixels,
        alpha_only_pixels,
        raw_diff_pixels,
        aa_filtered_diff_pixels,
        raw_diff_percent,
        aa_filtered_diff_percent,
        aa_percent,
        mean_yiq_delta,
        max_yiq_delta: max_observed,
        mean_yiq_normalized,
        classification_map,
        yiq_delta_map,
    }
}

/// Summary of dominant color-palette drift between two RGBA8 images (e.g. theme/ink shift).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColorDriftSummary {
    pub mean_lab_ref: CieLab,
    pub mean_lab_cand: CieLab,
    pub mean_lab_delta_e2000: f64,
    pub mean_l_shift: f64,
    pub mean_a_shift: f64,
    pub mean_b_shift: f64,
    pub dominant_shift_direction_en: String,
    pub dominant_shift_direction_ko: String,
}

/// Compute global mean CIE L*a*b* color shift across two RGBA8 images to detect global gamma,
/// white-balance, or background tint regressions.
pub fn compute_global_color_drift(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    backdrop: [u8; 3],
) -> ColorDriftSummary {
    let pixel_count = width as usize * height as usize;
    if pixel_count == 0 || rgba_a.len() < pixel_count * 4 || rgba_b.len() < pixel_count * 4 {
        return ColorDriftSummary {
            mean_lab_ref: CieLab::default(),
            mean_lab_cand: CieLab::default(),
            mean_lab_delta_e2000: 0.0,
            mean_l_shift: 0.0,
            mean_a_shift: 0.0,
            mean_b_shift: 0.0,
            dominant_shift_direction_en: "None".to_string(),
            dominant_shift_direction_ko: "변화 없음".to_string(),
        };
    }

    let mut sum_l1 = 0.0;
    let mut sum_a1 = 0.0;
    let mut sum_b1 = 0.0;
    let mut sum_l2 = 0.0;
    let mut sum_a2 = 0.0;
    let mut sum_b2 = 0.0;

    for idx in 0..pixel_count {
        let off = idx * 4;
        let la = rgba8_to_lab(
            [
                rgba_a[off],
                rgba_a[off + 1],
                rgba_a[off + 2],
                rgba_a[off + 3],
            ],
            backdrop,
        );
        let lb = rgba8_to_lab(
            [
                rgba_b[off],
                rgba_b[off + 1],
                rgba_b[off + 2],
                rgba_b[off + 3],
            ],
            backdrop,
        );
        sum_l1 += la.l;
        sum_a1 += la.a;
        sum_b1 += la.b;
        sum_l2 += lb.l;
        sum_a2 += lb.a;
        sum_b2 += lb.b;
    }

    let n = pixel_count as f64;
    let mean_ref = CieLab::new(sum_l1 / n, sum_a1 / n, sum_b1 / n);
    let mean_cand = CieLab::new(sum_l2 / n, sum_a2 / n, sum_b2 / n);
    let dl = mean_cand.l - mean_ref.l;
    let da = mean_cand.a - mean_ref.a;
    let db = mean_cand.b - mean_ref.b;
    let de = ciede2000_lab(mean_ref, mean_cand);

    let (dir_en, dir_ko) = if de < 0.05 {
        ("Negligible global color shift", "전역 색상 편차 없음")
    } else if dl.abs() >= da.abs() && dl.abs() >= db.abs() {
        if dl > 0.0 {
            ("Global brightening (+L*)", "전역 밝기 증가 (+L*)")
        } else {
            ("Global darkening (-L*)", "전역 밝기 감소 (-L*)")
        }
    } else if da.abs() >= db.abs() {
        if da > 0.0 {
            (
                "Red/magenta tint shift (+a*)",
                "적색/마젠타 색조 편향 (+a*)",
            )
        } else {
            ("Green tint shift (-a*)", "녹색 색조 편향 (-a*)")
        }
    } else if db > 0.0 {
        (
            "Warm/yellow tint shift (+b*)",
            "황색/따뜻한 색조 편향 (+b*)",
        )
    } else {
        ("Cool/blue tint shift (-b*)", "청색/차가운 색조 편향 (-b*)")
    };

    ColorDriftSummary {
        mean_lab_ref: mean_ref,
        mean_lab_cand: mean_cand,
        mean_lab_delta_e2000: de,
        mean_l_shift: dl,
        mean_a_shift: da,
        mean_b_shift: db,
        dominant_shift_direction_en: dir_en.to_string(),
        dominant_shift_direction_ko: dir_ko.to_string(),
    }
}

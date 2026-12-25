//! Full 5×4 `feColorMatrix` processor, `feComponentTransfer` 256-entry LUT engine,
//! and histogram / auto-tone utilities.
//!
//! All primitives follow the SVG 1.1 Sections 15.10 (`feColorMatrix`) and 15.11
//! (`feComponentTransfer`) specifications, operating on straight (unpremultiplied) RGBA
//! channels in either `sRGB` or `linearRGB` color interpolation space and returning the
//! output in the input buffer's original [`super::AlphaMode`].

use super::{
    ColorInterpolation, RgbaImageBuf, build_srgb_to_linear_lut, clamp_u8_unit, linear_to_srgb_u8,
};

/// Channel index selector for [`ColorMatrix5x4::channel_swap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorChannel {
    R = 0,
    G = 1,
    B = 2,
    A = 3,
}

/// 5×4 affine color matrix matching SVG 1.1 `feColorMatrix`.
///
/// Stored in row-major order (`[R_row, G_row, B_row, A_row]`, 5 coefficients per row):
/// ```text
/// R' = m[0]*R  + m[1]*G  + m[2]*B  + m[3]*A  + m[4]
/// G' = m[5]*R  + m[6]*G  + m[7]*B  + m[8]*A  + m[9]
/// B' = m[10]*R + m[11]*G + m[12]*B + m[13]*A + m[14]
/// A' = m[15]*R + m[16]*G + m[17]*B + m[18]*A + m[19]
/// ```
/// where `R, G, B, A` and the bias column (`m[4], m[9], m[14], m[19]`) are normalized in `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatrix5x4 {
    pub m: [f32; 20],
}

impl Default for ColorMatrix5x4 {
    fn default() -> Self {
        Self::identity()
    }
}

impl ColorMatrix5x4 {
    /// Construct from an explicit 20-element row-major array.
    #[inline]
    pub const fn new(m: [f32; 20]) -> Self {
        Self { m }
    }

    /// Identity 5×4 color matrix (no-op).
    #[inline]
    pub const fn identity() -> Self {
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, 0.0, //
                0.0, 1.0, 0.0, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// Check whether this matrix equals [`Self::identity`] within tolerance `eps`.
    pub fn is_identity(&self, eps: f32) -> bool {
        let id = Self::identity().m;
        for (a, b) in self.m.iter().zip(id.iter()) {
            if (*a - *b).abs() > eps {
                return false;
            }
        }
        true
    }

    /// Linearly interpolate between `self` (`t = 0`) and `other` (`t = 1`).
    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let inv = 1.0 - t;
        let mut out = [0.0_f32; 20];
        for (dst, (&a, &b)) in out.iter_mut().zip(self.m.iter().zip(other.m.iter())) {
            *dst = a * inv + b * t;
        }
        Self { m: out }
    }

    /// Compose two color matrices (`self` applied AFTER `rhs`, i.e., `M_out * v = self * (rhs * v)`).
    ///
    /// Treats both 5×4 matrices as 5×5 homogeneous matrices with implicit bottom row
    /// `[0, 0, 0, 0, 1]` so chains of color transforms fuse into a single matrix pass.
    pub fn multiply(&self, rhs: &Self) -> Self {
        let a = &self.m;
        let b = &rhs.m;
        let mut out = [0.0_f32; 20];
        for row in 0..4 {
            let ar = row * 5;
            for col in 0..4 {
                out[ar + col] = a[ar] * b[col]
                    + a[ar + 1] * b[5 + col]
                    + a[ar + 2] * b[10 + col]
                    + a[ar + 3] * b[15 + col];
            }
            // Bias column `col == 4` includes the implicit `1` in homogeneous row 4 of `rhs`.
            out[ar + 4] =
                a[ar] * b[4] + a[ar + 1] * b[9] + a[ar + 2] * b[14] + a[ar + 3] * b[19] + a[ar + 4];
        }
        Self { m: out }
    }

    /// Chain `next` AFTER `self` (`next.multiply(self)`).
    #[inline]
    pub fn then(&self, next: &Self) -> Self {
        next.multiply(self)
    }

    /// Exact SVG 1.1 `feColorMatrix type="saturate"`.
    ///
    /// - `s = 0.0`: grayscale
    /// - `s = 1.0`: identity
    /// - `s > 1.0`: boosted saturation
    pub fn saturate(s: f32) -> Self {
        let s = if s.is_finite() { s } else { 1.0 };
        let r_lum = 0.213;
        let g_lum = 0.715;
        let b_lum = 0.072;
        Self {
            m: [
                r_lum + (1.0 - r_lum) * s,
                g_lum - g_lum * s,
                b_lum - b_lum * s,
                0.0,
                0.0,
                r_lum - r_lum * s,
                g_lum + (1.0 - g_lum) * s,
                b_lum - b_lum * s,
                0.0,
                0.0,
                r_lum - r_lum * s,
                g_lum - g_lum * s,
                b_lum + (1.0 - b_lum) * s,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ],
        }
    }

    /// Exact SVG 1.1 `feColorMatrix type="hueRotate"` in degrees.
    ///
    /// Normalizes multiples of `360°` so `hue_rotate(0.0)` and `hue_rotate(360.0)` yield exact
    /// [`Self::identity`].
    pub fn hue_rotate(degrees: f32) -> Self {
        if !degrees.is_finite() {
            return Self::identity();
        }
        let norm_deg = degrees.rem_euclid(360.0);
        if norm_deg.abs() <= 1e-6 || (360.0 - norm_deg).abs() <= 1e-6 {
            return Self::identity();
        }
        const WR: f64 = 0.213;
        const WG: f64 = 0.715;
        const WB: f64 = 0.072;
        // Exact chroma-plane rotation generator S satisfying L*S = S*L = 0 and S^2 = -(I - L),
        // matching SVG 1.1 feColorMatrix hueRotate to 3 decimals while preserving exact group
        // composition: hue_rotate(a) * hue_rotate(b) == hue_rotate(a + b).
        const S10: f64 = (WR * WR + WB * (1.0 - WR)) / WG;
        const S11: f64 = WR - WB;
        const S12: f64 = -(S10 + S11);

        let rad = f64::from(norm_deg).to_radians();
        let c = rad.cos();
        let s = rad.sin();

        Self {
            m: [
                (WR + (1.0 - WR) * c - WR * s) as f32,
                (WG - WG * c - WG * s) as f32,
                (WB - WB * c + (1.0 - WB) * s) as f32,
                0.0,
                0.0,
                (WR - WR * c + S10 * s) as f32,
                (WG + (1.0 - WG) * c + S11 * s) as f32,
                (WB - WB * c + S12 * s) as f32,
                0.0,
                0.0,
                (WR - WR * c - (1.0 - WR) * s) as f32,
                (WG - WG * c + WG * s) as f32,
                (WB + (1.0 - WB) * c + WB * s) as f32,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ],
        }
    }

    /// Exact SVG 1.1 `feColorMatrix type="luminanceToAlpha"`.
    ///
    /// Sets `R' = G' = B' = 0` and `A' = 0.2126*R + 0.7152*G + 0.0722*B`.
    pub const fn luminance_to_alpha() -> Self {
        Self {
            m: [
                0.0, 0.0, 0.0, 0.0, 0.0, //
                0.0, 0.0, 0.0, 0.0, 0.0, //
                0.0, 0.0, 0.0, 0.0, 0.0, //
                0.2126, 0.7152, 0.0722, 0.0, 0.0,
            ],
        }
    }

    /// W3C Filter Effects Level 1 `sepia(amount)` matrix (`amount` in `[0.0, 1.0]`).
    pub fn sepia(amount: f32) -> Self {
        let a = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let full = Self {
            m: [
                0.393, 0.769, 0.189, 0.0, 0.0, //
                0.349, 0.686, 0.168, 0.0, 0.0, //
                0.272, 0.534, 0.131, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        };
        Self::identity().lerp(&full, a)
    }

    /// Grayscale filter matrix (`amount = 1.0` matches `saturate(0.0)`).
    pub fn grayscale(amount: f32) -> Self {
        let a = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Self::saturate(1.0 - a)
    }

    /// Exact ITU-R BT.709 luminance grayscale matrix (`0.2126, 0.7152, 0.0722`).
    pub fn grayscale_bt709(amount: f32) -> Self {
        let a = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let full = Self {
            m: [
                0.2126, 0.7152, 0.0722, 0.0, 0.0, //
                0.2126, 0.7152, 0.0722, 0.0, 0.0, //
                0.2126, 0.7152, 0.0722, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        };
        Self::identity().lerp(&full, a)
    }

    /// Duotone color-mapping matrix: maps pixel BT.709 luminance `[0.0, 1.0]` linearly from
    /// `shadow` RGB (`Y = 0`) to `highlight` RGB (`Y = 1`), preserving alpha.
    pub fn duotone(shadow: [u8; 3], highlight: [u8; 3]) -> Self {
        let inv255 = 1.0_f32 / 255.0;
        let sr = f32::from(shadow[0]) * inv255;
        let sg = f32::from(shadow[1]) * inv255;
        let sb = f32::from(shadow[2]) * inv255;

        let dr = f32::from(highlight[0]) * inv255 - sr;
        let dg = f32::from(highlight[1]) * inv255 - sg;
        let db = f32::from(highlight[2]) * inv255 - sb;

        const LR: f32 = 0.2126;
        const LG: f32 = 0.7152;
        const LB: f32 = 0.0722;

        Self {
            m: [
                dr * LR,
                dr * LG,
                dr * LB,
                0.0,
                sr,
                dg * LR,
                dg * LG,
                dg * LB,
                0.0,
                sg,
                db * LR,
                db * LG,
                db * LB,
                0.0,
                sb,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ],
        }
    }

    /// W3C `invert(amount)` matrix (`amount` in `[0.0, 1.0]`, `1.0` = full negative).
    pub fn invert(amount: f32) -> Self {
        let a = if amount.is_finite() {
            amount.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let scale = 1.0 - 2.0 * a;
        Self {
            m: [
                scale, 0.0, 0.0, 0.0, a, //
                0.0, scale, 0.0, 0.0, a, //
                0.0, 0.0, scale, 0.0, a, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// Photographic brightness & contrast matrix.
    ///
    /// - `brightness`: additive lift in `[-1.0, 1.0]` (`0.0` = unchanged).
    /// - `contrast`: multiplicative slope around `0.5` (`1.0` = unchanged, `0.0` = flat gray).
    pub fn brightness_contrast(brightness: f32, contrast: f32) -> Self {
        let b = if brightness.is_finite() {
            brightness.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let c = if contrast.is_finite() {
            contrast.clamp(0.0, 8.0)
        } else {
            1.0
        };
        let offset = 0.5 * (1.0 - c) + b;
        Self {
            m: [
                c, 0.0, 0.0, 0.0, offset, //
                0.0, c, 0.0, 0.0, offset, //
                0.0, 0.0, c, 0.0, offset, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// Multiplicative CSS/SVG `brightness(factor)` matrix (`1.0` = unchanged).
    pub fn brightness_scale(factor: f32) -> Self {
        let f = if factor.is_finite() {
            factor.max(0.0)
        } else {
            1.0
        };
        Self {
            m: [
                f, 0.0, 0.0, 0.0, 0.0, //
                0.0, f, 0.0, 0.0, 0.0, //
                0.0, 0.0, f, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// White-balance temperature & tint matrix.
    ///
    /// - `temperature` in `[-1.0, 1.0]`: positive warms (boosts red, reduces blue), negative cools.
    /// - `tint` in `[-1.0, 1.0]`: positive shifts toward magenta, negative shifts toward green.
    pub fn temperature_tint(temperature: f32, tint: f32) -> Self {
        let temp = if temperature.is_finite() {
            temperature.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let tnt = if tint.is_finite() {
            tint.clamp(-1.0, 1.0)
        } else {
            0.0
        };

        let r_scale = 1.0 + 0.30 * temp + 0.12 * tnt;
        let g_scale = 1.0 - 0.24 * tnt;
        let b_scale = 1.0 - 0.30 * temp + 0.12 * tnt;

        // Normalize diagonal so neutral white luminance stays balanced.
        let luma = (0.2126 * r_scale + 0.7152 * g_scale + 0.0722 * b_scale).max(0.25);
        let inv = 1.0 / luma;

        Self {
            m: [
                r_scale * inv,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                g_scale * inv,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                b_scale * inv,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ],
        }
    }

    /// Exposure adjustment in EV stops (`scale = 2^stops`).
    pub fn exposure(stops: f32) -> Self {
        let s = if stops.is_finite() {
            stops.clamp(-8.0, 8.0)
        } else {
            0.0
        };
        Self::brightness_scale(2.0_f32.powf(s))
    }

    /// Uniform alpha opacity multiplier (`alpha` in `[0.0, 1.0]`).
    pub fn opacity(alpha: f32) -> Self {
        let a = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            1.0
        };
        Self {
            m: [
                1.0, 0.0, 0.0, 0.0, 0.0, //
                0.0, 1.0, 0.0, 0.0, 0.0, //
                0.0, 0.0, 1.0, 0.0, 0.0, //
                0.0, 0.0, 0.0, a, 0.0,
            ],
        }
    }

    /// Blend every pixel toward a solid tint RGB color by `strength` in `[0.0, 1.0]`.
    pub fn tint_color(rgb: [u8; 3], strength: f32) -> Self {
        let s = if strength.is_finite() {
            strength.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let keep = 1.0 - s;
        let inv255 = 1.0_f32 / 255.0;
        Self {
            m: [
                keep,
                0.0,
                0.0,
                0.0,
                f32::from(rgb[0]) * inv255 * s,
                0.0,
                keep,
                0.0,
                0.0,
                f32::from(rgb[1]) * inv255 * s,
                0.0,
                0.0,
                keep,
                0.0,
                f32::from(rgb[2]) * inv255 * s,
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
            ],
        }
    }

    /// DrawingML / Office washout watermark preset (reduces contrast and lifts toward white).
    pub fn watermark_washout() -> Self {
        Self::brightness_contrast(0.35, 0.30)
    }

    /// Permute RGBA channels (`r_src`, `g_src`, `b_src`, `a_src`).
    pub const fn channel_swap(
        r_src: ColorChannel,
        g_src: ColorChannel,
        b_src: ColorChannel,
        a_src: ColorChannel,
    ) -> Self {
        let mut m = [0.0_f32; 20];
        m[r_src as usize] = 1.0;
        m[5 + g_src as usize] = 1.0;
        m[10 + b_src as usize] = 1.0;
        m[15 + a_src as usize] = 1.0;
        Self { m }
    }

    /// Protanopia (red-blindness) simulation matrix (Viénot 1999 approximation).
    pub const fn protanopia() -> Self {
        Self {
            m: [
                0.567, 0.433, 0.000, 0.0, 0.0, //
                0.558, 0.442, 0.000, 0.0, 0.0, //
                0.000, 0.242, 0.758, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// Deuteranopia (green-blindness) simulation matrix (Viénot 1999 approximation).
    pub const fn deuteranopia() -> Self {
        Self {
            m: [
                0.625, 0.375, 0.000, 0.0, 0.0, //
                0.700, 0.300, 0.000, 0.0, 0.0, //
                0.000, 0.300, 0.700, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// Tritanopia (blue-blindness) simulation matrix.
    pub const fn tritanopia() -> Self {
        Self {
            m: [
                0.950, 0.050, 0.000, 0.0, 0.0, //
                0.000, 0.433, 0.567, 0.0, 0.0, //
                0.000, 0.475, 0.525, 0.0, 0.0, //
                0.0, 0.0, 0.0, 1.0, 0.0,
            ],
        }
    }

    /// Transform a single normalized straight RGBA tuple `[r, g, b, a]` in `[0.0, 1.0]`.
    #[inline]
    pub fn transform_rgba_f32(&self, rgba: [f32; 4]) -> [f32; 4] {
        let [r, g, b, a] = rgba;
        let m = &self.m;
        [
            (m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4]).clamp(0.0, 1.0),
            (m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9]).clamp(0.0, 1.0),
            (m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14]).clamp(0.0, 1.0),
            (m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19]).clamp(0.0, 1.0),
        ]
    }
}

/// Apply `feColorMatrix` to `src` in the requested [`ColorInterpolation`] space, returning an
/// [`RgbaImageBuf`] with the same [`super::AlphaMode`] as `src`.
pub fn apply_color_matrix(
    src: &RgbaImageBuf,
    matrix: &ColorMatrix5x4,
    color_space: ColorInterpolation,
) -> RgbaImageBuf {
    let mut out = src.clone();
    apply_color_matrix_in_place(&mut out, matrix, color_space);
    out
}

/// Apply `feColorMatrix` in place on `buf` (converting straight ↔ premultiplied as needed per SVG 1.1).
pub fn apply_color_matrix_in_place(
    buf: &mut RgbaImageBuf,
    matrix: &ColorMatrix5x4,
    color_space: ColorInterpolation,
) {
    if matrix.is_identity(1e-7) {
        return;
    }
    let orig_mode = buf.alpha_mode;
    buf.unpremultiply_in_place();

    let inv255 = 1.0_f32 / 255.0;
    match color_space {
        ColorInterpolation::SRgb => {
            for px in buf.data.as_chunks_mut::<4>().0 {
                let res = matrix.transform_rgba_f32([
                    f32::from(px[0]) * inv255,
                    f32::from(px[1]) * inv255,
                    f32::from(px[2]) * inv255,
                    f32::from(px[3]) * inv255,
                ]);
                px[0] = clamp_u8_unit(res[0]);
                px[1] = clamp_u8_unit(res[1]);
                px[2] = clamp_u8_unit(res[2]);
                px[3] = clamp_u8_unit(res[3]);
            }
        }
        ColorInterpolation::LinearRgb => {
            let srgb_lut = build_srgb_to_linear_lut();
            for px in buf.data.as_chunks_mut::<4>().0 {
                let res = matrix.transform_rgba_f32([
                    srgb_lut[px[0] as usize],
                    srgb_lut[px[1] as usize],
                    srgb_lut[px[2] as usize],
                    f32::from(px[3]) * inv255,
                ]);
                px[0] = linear_to_srgb_u8(res[0]);
                px[1] = linear_to_srgb_u8(res[1]);
                px[2] = linear_to_srgb_u8(res[2]);
                px[3] = clamp_u8_unit(res[3]);
            }
        }
    }

    buf.convert_alpha_mode_in_place(orig_mode);
}

/// SVG 1.1 Section 15.11 per-channel transfer function for `feComponentTransfer`.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum TransferFunction {
    /// `C' = C`.
    #[default]
    Identity,
    /// Piecewise-linear lookup across `table_values` (`type="table"`).
    Table(Vec<f32>),
    /// Stepwise-constant lookup across `table_values` (`type="discrete"`).
    Discrete(Vec<f32>),
    /// Affine curve `C' = slope * C + intercept` (`type="linear"`).
    Linear { slope: f32, intercept: f32 },
    /// Power-law curve `C' = amplitude * C^exponent + offset` (`type="gamma"`).
    Gamma {
        amplitude: f32,
        exponent: f32,
        offset: f32,
    },
}

impl TransferFunction {
    /// Evaluate this transfer function analytically for normalized input `c` in `[0.0, 1.0]`.
    pub fn eval(&self, c: f32) -> f32 {
        let c = if c.is_finite() {
            c.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::Identity => c,
            Self::Table(values) => {
                if values.is_empty() {
                    return c;
                }
                if values.len() == 1 {
                    return values[0].clamp(0.0, 1.0);
                }
                let n_minus_1 = (values.len() - 1) as f32;
                if c >= 1.0 {
                    return values[values.len() - 1].clamp(0.0, 1.0);
                }
                let scaled = c * n_minus_1;
                let k = (scaled.floor() as usize).min(values.len() - 2);
                let frac = scaled - k as f32;
                let v0 = values[k];
                let v1 = values[k + 1];
                (v0 + frac * (v1 - v0)).clamp(0.0, 1.0)
            }
            Self::Discrete(values) => {
                if values.is_empty() {
                    return c;
                }
                if c >= 1.0 {
                    return values[values.len() - 1].clamp(0.0, 1.0);
                }
                let k = ((c * values.len() as f32).floor() as usize).min(values.len() - 1);
                values[k].clamp(0.0, 1.0)
            }
            Self::Linear { slope, intercept } => (slope * c + intercept).clamp(0.0, 1.0),
            Self::Gamma {
                amplitude,
                exponent,
                offset,
            } => {
                let p = if c == 0.0 && *exponent <= 0.0 {
                    if *exponent == 0.0 { 1.0 } else { 0.0 }
                } else {
                    c.powf(*exponent)
                };
                (amplitude * p + offset).clamp(0.0, 1.0)
            }
        }
    }

    /// True if this transfer function is [`Self::Identity`].
    #[inline]
    pub const fn is_identity(&self) -> bool {
        matches!(self, Self::Identity)
    }

    /// Build a `Discrete` posterization transfer function with `levels >= 2` uniform steps.
    pub fn posterize(levels: u8) -> Self {
        let n = levels.max(2) as usize;
        let mut vals = Vec::with_capacity(n);
        let denom = (n - 1) as f32;
        for i in 0..n {
            vals.push(i as f32 / denom);
        }
        Self::Discrete(vals)
    }

    /// Build a `Table` S-curve contrast booster (`strength` in `[0.0, 1.0]`).
    pub fn s_curve(strength: f32) -> Self {
        let s = strength.clamp(0.0, 1.0);
        let samples = 17usize;
        let mut vals = Vec::with_capacity(samples);
        for i in 0..samples {
            let x = i as f32 / (samples - 1) as f32;
            let smooth = x * x * (3.0 - 2.0 * x);
            vals.push(x * (1.0 - s) + smooth * s);
        }
        Self::Table(vals)
    }

    /// Build a classic levels adjustment (`in_black`, `in_white`, `gamma`, `out_black`, `out_white`)
    /// sampled cleanly into a 33-point piecewise-linear `Table`.
    pub fn levels(
        in_black: f32,
        in_white: f32,
        gamma: f32,
        out_black: f32,
        out_white: f32,
    ) -> Self {
        let ib = in_black.clamp(0.0, 0.99);
        let iw = in_white.clamp(ib + 0.01, 1.0);
        let ob = out_black.clamp(0.0, 1.0);
        let ow = out_white.clamp(0.0, 1.0);
        let inv_gamma = 1.0 / gamma.clamp(0.05, 20.0);
        let samples = 33usize;
        let mut vals = Vec::with_capacity(samples);
        for i in 0..samples {
            let x = i as f32 / (samples - 1) as f32;
            let norm = ((x - ib) / (iw - ib)).clamp(0.0, 1.0);
            let curved = norm.powf(inv_gamma);
            vals.push((ob + curved * (ow - ob)).clamp(0.0, 1.0));
        }
        Self::Table(vals)
    }
}

/// Precomputed 256-entry `u8 -> u8` channel lookup table for `O(1)` `feComponentTransfer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelLut {
    pub table: [u8; 256],
}

impl Default for ChannelLut {
    fn default() -> Self {
        Self::identity()
    }
}

impl ChannelLut {
    /// Identity lookup table (`table[i] == i`).
    pub const fn identity() -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = i as u8;
            i += 1;
        }
        Self { table }
    }

    /// Compile any [`TransferFunction`] into a 256-entry `u8` LUT.
    pub fn from_transfer(func: &TransferFunction) -> Self {
        if func.is_identity() {
            return Self::identity();
        }
        let mut table = [0u8; 256];
        let inv255 = 1.0_f32 / 255.0;
        for (i, slot) in table.iter_mut().enumerate() {
            let c = i as f32 * inv255;
            *slot = clamp_u8_unit(func.eval(c));
        }
        Self { table }
    }

    /// Map a single 8-bit channel value in `O(1)`.
    #[inline(always)]
    pub const fn map(&self, v: u8) -> u8 {
        self.table[v as usize]
    }

    /// Compose two LUTs (`outer(self(x))`) into a single 256-entry LUT.
    pub const fn compose(&self, outer: &Self) -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = outer.table[self.table[i] as usize];
            i += 1;
        }
        Self { table }
    }

    /// Photographic negative LUT (`255 - x`).
    pub const fn invert() -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = (255 - i) as u8;
            i += 1;
        }
        Self { table }
    }

    /// Binary threshold LUT (`v >= cutoff ? 255 : 0`).
    pub const fn threshold(cutoff: u8) -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = if i >= cutoff as usize { 255 } else { 0 };
            i += 1;
        }
        Self { table }
    }

    /// Sabattier / solarize LUT: values above `threshold` are inverted (`255 - v`).
    pub const fn solarize(threshold: u8) -> Self {
        let mut table = [0u8; 256];
        let mut i = 0usize;
        while i < 256 {
            table[i] = if i >= threshold as usize {
                (255 - i) as u8
            } else {
                i as u8
            };
            i += 1;
        }
        Self { table }
    }

    /// S-curve contrast LUT compiled directly from [`TransferFunction::s_curve`].
    pub fn s_curve(strength: f32) -> Self {
        Self::from_transfer(&TransferFunction::s_curve(strength))
    }

    /// Posterization LUT compiled directly from [`TransferFunction::posterize`].
    pub fn posterize(levels: u8) -> Self {
        Self::from_transfer(&TransferFunction::posterize(levels))
    }

    /// True if every entry satisfies `table[i] == i`.
    pub fn is_identity(&self) -> bool {
        self.table.iter().enumerate().all(|(i, &v)| v as usize == i)
    }
}

/// Precomputed 256-entry `u8 -> u8` LUT operating in linear-light space (decode sRGB → apply
/// transfer function → encode sRGB) for `ColorInterpolation::LinearRgb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelLutF32 {
    pub srgb_encoded: [u8; 256],
}

impl ChannelLutF32 {
    /// Compile a [`TransferFunction`] for sRGB-stored 8-bit pixels evaluated in linear-light space.
    pub fn from_transfer_linear_rgb(func: &TransferFunction) -> Self {
        let decode_lut = build_srgb_to_linear_lut();
        let mut srgb_encoded = [0u8; 256];
        for (i, slot) in srgb_encoded.iter_mut().enumerate() {
            let lin = decode_lut[i];
            let mapped = func.eval(lin);
            *slot = linear_to_srgb_u8(mapped);
        }
        Self { srgb_encoded }
    }

    /// Map an 8-bit sRGB channel value through the linear-light transfer LUT in `O(1)`.
    #[inline(always)]
    pub const fn map(&self, v: u8) -> u8 {
        self.srgb_encoded[v as usize]
    }
}

/// Four-channel configuration for `feComponentTransfer` (`feFuncR`, `feFuncG`, `feFuncB`, `feFuncA`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComponentTransferParams {
    pub r: TransferFunction,
    pub g: TransferFunction,
    pub b: TransferFunction,
    pub a: TransferFunction,
}

impl ComponentTransferParams {
    /// Apply the same [`TransferFunction`] to `R`, `G`, and `B` while leaving `A` as `Identity`.
    pub fn uniform_rgb(func: TransferFunction) -> Self {
        Self {
            r: func.clone(),
            g: func.clone(),
            b: func,
            a: TransferFunction::Identity,
        }
    }

    /// Apply the same [`TransferFunction`] to all four RGBA channels.
    pub fn all(func: TransferFunction) -> Self {
        Self {
            r: func.clone(),
            g: func.clone(),
            b: func.clone(),
            a: func,
        }
    }

    /// Override the alpha transfer function.
    pub fn with_alpha(mut self, a: TransferFunction) -> Self {
        self.a = a;
        self
    }

    /// Compile all four channels into 256-entry `u8` LUTs `[lut_r, lut_g, lut_b, lut_a]`.
    pub fn compile_luts(&self) -> [ChannelLut; 4] {
        [
            ChannelLut::from_transfer(&self.r),
            ChannelLut::from_transfer(&self.g),
            ChannelLut::from_transfer(&self.b),
            ChannelLut::from_transfer(&self.a),
        ]
    }

    /// True if all four channels are `TransferFunction::Identity`.
    pub const fn is_identity(&self) -> bool {
        self.r.is_identity() && self.g.is_identity() && self.b.is_identity() && self.a.is_identity()
    }
}

/// Apply `feComponentTransfer` using precomputed 256-entry LUTs in `sRGB` space (`O(1)` per channel).
pub fn apply_component_transfer(
    src: &RgbaImageBuf,
    params: &ComponentTransferParams,
) -> RgbaImageBuf {
    apply_component_transfer_with_space(src, params, ColorInterpolation::SRgb)
}

/// Apply `feComponentTransfer` using 256-entry LUTs in either `SRgb` or `LinearRgb` color space.
pub fn apply_component_transfer_with_space(
    src: &RgbaImageBuf,
    params: &ComponentTransferParams,
    color_space: ColorInterpolation,
) -> RgbaImageBuf {
    if params.is_identity() {
        return src.clone();
    }

    let orig_mode = src.alpha_mode;
    let mut out = src.to_straight();

    match color_space {
        ColorInterpolation::SRgb => {
            let [lr, lg, lb, la] = params.compile_luts();
            for px in out.data.as_chunks_mut::<4>().0 {
                px[0] = lr.map(px[0]);
                px[1] = lg.map(px[1]);
                px[2] = lb.map(px[2]);
                px[3] = la.map(px[3]);
            }
        }
        ColorInterpolation::LinearRgb => {
            let lr = ChannelLutF32::from_transfer_linear_rgb(&params.r);
            let lg = ChannelLutF32::from_transfer_linear_rgb(&params.g);
            let lb = ChannelLutF32::from_transfer_linear_rgb(&params.b);
            let la = ChannelLut::from_transfer(&params.a);
            for px in out.data.as_chunks_mut::<4>().0 {
                px[0] = lr.map(px[0]);
                px[1] = lg.map(px[1]);
                px[2] = lb.map(px[2]);
                px[3] = la.map(px[3]);
            }
        }
    }

    out.convert_alpha_mode_in_place(orig_mode);
    out
}

/// Apply 4 precompiled [`ChannelLut`]s directly to `src` in straight RGBA space.
pub fn apply_channel_luts(src: &RgbaImageBuf, luts: &[ChannelLut; 4]) -> RgbaImageBuf {
    let orig_mode = src.alpha_mode;
    let mut out = src.to_straight();
    for px in out.data.as_chunks_mut::<4>().0 {
        px[0] = luts[0].map(px[0]);
        px[1] = luts[1].map(px[1]);
        px[2] = luts[2].map(px[2]);
        px[3] = luts[3].map(px[3]);
    }
    out.convert_alpha_mode_in_place(orig_mode);
    out
}

/// 256-bin per-channel and luminance histogram of an [`RgbaImageBuf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelHistogram {
    pub r: [u32; 256],
    pub g: [u32; 256],
    pub b: [u32; 256],
    pub luma: [u32; 256],
    /// Number of non-transparent (`alpha > 0`) pixels tallied.
    pub pixel_count: u64,
}

impl Default for ChannelHistogram {
    fn default() -> Self {
        Self {
            r: [0; 256],
            g: [0; 256],
            b: [0; 256],
            luma: [0; 256],
            pixel_count: 0,
        }
    }
}

impl ChannelHistogram {
    /// Find the quantile bin `0..=255` for a 256-bin channel histogram at fraction `q` in `[0.0, 1.0]`.
    pub fn quantile(bins: &[u32; 256], total: u64, q: f32) -> u8 {
        if total == 0 {
            return 0;
        }
        let target = ((total as f64 * f64::from(q.clamp(0.0, 1.0))).round() as u64).max(1);
        let mut acc = 0u64;
        for (i, &count) in bins.iter().enumerate() {
            acc += u64::from(count);
            if acc >= target {
                return i as u8;
            }
        }
        255
    }
}

/// Compute the 256-bin RGB + BT.709 luminance histogram over all pixels with `alpha > 0`.
pub fn compute_histogram(src: &RgbaImageBuf) -> ChannelHistogram {
    let straight = src.to_straight();
    let mut hist = ChannelHistogram::default();
    for px in straight.data.as_chunks::<4>().0 {
        if px[3] == 0 {
            continue;
        }
        let r = px[0];
        let g = px[1];
        let b = px[2];
        hist.r[r as usize] += 1;
        hist.g[g as usize] += 1;
        hist.b[b as usize] += 1;
        let y = ((54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b) + 128) >> 8).min(255)
            as usize;
        hist.luma[y] += 1;
        hist.pixel_count += 1;
    }
    hist
}

/// Build an auto-levels [`ComponentTransferParams`] stretching each RGB channel's `[clip, 1 - clip]`
/// quantile range cleanly to `[0.0, 1.0]`.
pub fn auto_levels_transfer(
    hist: &ChannelHistogram,
    clip_fraction: f32,
) -> ComponentTransferParams {
    if hist.pixel_count == 0 {
        return ComponentTransferParams::default();
    }
    let clip = clip_fraction.clamp(0.0, 0.25);
    let build_linear = |bins: &[u32; 256]| -> TransferFunction {
        let lo = f32::from(ChannelHistogram::quantile(bins, hist.pixel_count, clip)) / 255.0;
        let hi = f32::from(ChannelHistogram::quantile(
            bins,
            hist.pixel_count,
            1.0 - clip,
        )) / 255.0;
        let span = hi - lo;
        if span <= 1.0 / 255.0 {
            TransferFunction::Identity
        } else {
            let slope = 1.0 / span;
            TransferFunction::Linear {
                slope,
                intercept: -lo * slope,
            }
        }
    };
    ComponentTransferParams {
        r: build_linear(&hist.r),
        g: build_linear(&hist.g),
        b: build_linear(&hist.b),
        a: TransferFunction::Identity,
    }
}

/// Build cumulative-distribution histogram equalization LUTs for `[R, G, B, IdentityA]`.
pub fn histogram_equalization_luts(hist: &ChannelHistogram) -> [ChannelLut; 4] {
    if hist.pixel_count == 0 {
        return [
            ChannelLut::identity(),
            ChannelLut::identity(),
            ChannelLut::identity(),
            ChannelLut::identity(),
        ];
    }
    let build_cdf = |bins: &[u32; 256]| -> ChannelLut {
        let mut cdf = [0u64; 256];
        let mut acc = 0u64;
        let mut min_cdf = 0u64;
        for (i, &c) in bins.iter().enumerate() {
            acc += u64::from(c);
            cdf[i] = acc;
            if min_cdf == 0 && acc > 0 {
                min_cdf = acc;
            }
        }
        let denom = hist.pixel_count.saturating_sub(min_cdf);
        let mut table = [0u8; 256];
        if denom == 0 {
            return ChannelLut::identity();
        }
        for (slot, &cdf_val) in table.iter_mut().zip(cdf.iter()) {
            let num = cdf_val.saturating_sub(min_cdf);
            let mapped = ((num as f64 / denom as f64) * 255.0 + 0.5) as u32;
            *slot = mapped.min(255) as u8;
        }
        ChannelLut { table }
    };

    [
        build_cdf(&hist.r),
        build_cdf(&hist.g),
        build_cdf(&hist.b),
        ChannelLut::identity(),
    ]
}

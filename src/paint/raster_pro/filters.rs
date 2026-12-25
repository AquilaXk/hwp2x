//! Pure-Rust image processing, color correction, halftoning, and RGBA compositing suite.
//!
//! Includes premultiplied separable Gaussian blur, unsharp mask sharpening,
//! brightness/contrast/gamma/exposure adjustments, HSL shifts, BT.709 perceptual
//! grayscale, sepia, Hancom Watermark washout (`brightness +0.35, contrast -0.55`),
//! B&W threshold + Floyd-Steinberg error-diffusion dithering, duotone mapping,
//! 4×5 RGBA color-matrix transforms, all 12 Porter-Duff alpha compositing operators,
//! and all 12 CSS/PDF/PaintIR separable blend modes.

use crate::paint::commands::{ImageEffectKind, ImageEffectSpec};
use crate::paint::raster_pro::resample::RgbaImage;
use crate::paint::tree::BlendMode;

/// Maximum Gaussian kernel radius (pixels) to protect against pathological `sigma` values.
const MAX_GAUSSIAN_RADIUS: usize = 256;

/// Clamp a normalized `[0.0, 1.0]` float into an 8-bit channel value `0..=255`.
#[inline]
fn f32_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Convert an 8-bit channel value into normalized `[0.0, 1.0]`.
#[inline]
fn u8_to_f32(v: u8) -> f32 {
    f32::from(v) * (1.0 / 255.0)
}

/// Compute BT.709 perceptual luma in `[0.0, 1.0]` from RGB8.
#[inline]
fn bt709_luma_f32(r: u8, g: u8, b: u8) -> f32 {
    0.2126 * u8_to_f32(r) + 0.7152 * u8_to_f32(g) + 0.0722 * u8_to_f32(b)
}

/// Build a normalized 1D symmetric Gaussian kernel of half-width `radius`.
fn build_gaussian_kernel(sigma: f32) -> (usize, Vec<f32>) {
    let radius = ((sigma * 3.0).ceil() as usize).clamp(1, MAX_GAUSSIAN_RADIUS);
    let len = radius * 2 + 1;
    let mut kernel = Vec::with_capacity(len);
    let inv_two_sigma_sq = 1.0 / (2.0 * sigma * sigma);
    let mut sum = 0.0f64;

    for i in 0..len {
        let x = (i as isize - radius as isize) as f32;
        let w = (-(x * x) * inv_two_sigma_sq).exp();
        kernel.push(w);
        sum += f64::from(w);
    }

    let inv_sum = (1.0 / sum) as f32;
    for w in &mut kernel {
        *w *= inv_sum;
    }
    (radius, kernel)
}

/// Separable premultiplied-alpha Gaussian blur with standard deviation `sigma` (in pixels).
///
/// Uses clamp-to-edge boundary extension and premultiplied alpha so transparent borders
/// never bleed dark fringes into blurred shapes.
pub fn gaussian_blur(img: &RgbaImage, sigma: f32) -> RgbaImage {
    if !sigma.is_finite() || sigma <= 1e-4 {
        return img.clone();
    }
    let w = img.width as usize;
    let h = img.height as usize;
    let (radius, kernel) = build_gaussian_kernel(sigma);
    let src = img.to_premultiplied_f32();

    // Horizontal pass.
    let mut horiz = vec![[0.0f32; 4]; w * h];
    let max_x = (w as isize) - 1;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            let xi = x as isize;
            for (k, &kw) in kernel.iter().enumerate() {
                let sx = (xi + (k as isize) - (radius as isize)).clamp(0, max_x) as usize;
                let p = src[row + sx];
                acc[0] += p[0] * kw;
                acc[1] += p[1] * kw;
                acc[2] += p[2] * kw;
                acc[3] += p[3] * kw;
            }
            horiz[row + x] = acc;
        }
    }

    // Vertical pass.
    let mut dst = vec![[0.0f32; 4]; w * h];
    let max_y = (h as isize) - 1;
    for y in 0..h {
        let yi = y as isize;
        let drow = y * w;
        for (k, &kw) in kernel.iter().enumerate() {
            let sy = (yi + (k as isize) - (radius as isize)).clamp(0, max_y) as usize;
            let hrow = sy * w;
            for x in 0..w {
                let p = horiz[hrow + x];
                let out = &mut dst[drow + x];
                out[0] += p[0] * kw;
                out[1] += p[1] * kw;
                out[2] += p[2] * kw;
                out[3] += p[3] * kw;
            }
        }
    }

    match RgbaImage::from_premultiplied_f32(img.width, img.height, &dst) {
        Ok(blurred) => blurred,
        Err(_) => img.clone(),
    }
}

/// Unsharp mask sharpening: `out = orig + amount * (orig - gaussian_blur(orig, sigma))`
/// applied to RGB channels whenever `|orig - blur| >= threshold`. Alpha is preserved.
pub fn unsharp_mask(img: &RgbaImage, sigma: f32, amount: f32, threshold: u8) -> RgbaImage {
    if !amount.is_finite() || amount.abs() <= 1e-6 || !sigma.is_finite() || sigma <= 1e-4 {
        return img.clone();
    }
    let blurred = gaussian_blur(img, sigma);
    let mut out = img.clone();
    let thresh = i32::from(threshold);

    for (dst_px, blur_px) in out
        .data
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(blurred.data.as_chunks::<4>().0)
    {
        for c in 0..3 {
            let diff = i32::from(dst_px[c]) - i32::from(blur_px[c]);
            if diff.abs() >= thresh {
                let sharpened = f32::from(dst_px[c]) + amount * (diff as f32);
                dst_px[c] = sharpened.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Combined tone/exposure curve parameters for [`apply_tone_adjustments`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToneAdjustments {
    /// Additive brightness offset in `[-1.0, 1.0]` (`0.0` = identity).
    pub brightness: f32,
    /// Linear contrast shift in `[-1.0, 1.0]` (`0.0` = identity, `-0.55` = Hancom watermark).
    pub contrast: f32,
    /// Gamma exponent (`> 0.0`, `1.0` = identity; `> 1.0` brightens midtones).
    pub gamma: f32,
    /// Photographic exposure shift in EV stops (`0.0` = identity, `+1.0` = 2× linear gain).
    pub exposure: f32,
}

impl Default for ToneAdjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            gamma: 1.0,
            exposure: 0.0,
        }
    }
}

/// Apply a precomputed 256-entry RGB lookup table to `img`, preserving alpha.
fn apply_rgb_lut(img: &RgbaImage, lut: &[u8; 256]) -> RgbaImage {
    let mut out = img.clone();
    for px in out.data.as_chunks_mut::<4>().0 {
        px[0] = lut[px[0] as usize];
        px[1] = lut[px[1] as usize];
        px[2] = lut[px[2] as usize];
    }
    out
}

/// Adjust brightness by additive offset `delta` in `[-1.0, 1.0]`.
pub fn adjust_brightness(img: &RgbaImage, delta: f32) -> RgbaImage {
    if !delta.is_finite() || delta.abs() <= 1e-6 {
        return img.clone();
    }
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let v = u8_to_f32(i as u8) + delta;
        *slot = f32_to_u8(v);
    }
    apply_rgb_lut(img, &lut)
}

/// Adjust linear contrast around midpoint `0.5` with `contrast` in `[-1.0, 1.0]`.
///
/// Uses `out = (c - 0.5) * (1.0 + contrast).max(0.0) + 0.5`.
pub fn adjust_contrast(img: &RgbaImage, contrast: f32) -> RgbaImage {
    if !contrast.is_finite() || contrast.abs() <= 1e-6 {
        return img.clone();
    }
    let factor = (1.0 + contrast).max(0.0);
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let c = u8_to_f32(i as u8);
        *slot = f32_to_u8((c - 0.5) * factor + 0.5);
    }
    apply_rgb_lut(img, &lut)
}

/// Apply power-law gamma correction (`c^(1/gamma)` for `gamma > 0`).
pub fn adjust_gamma(img: &RgbaImage, gamma: f32) -> RgbaImage {
    if !gamma.is_finite() || gamma <= 0.0 || (gamma - 1.0).abs() <= 1e-6 {
        return img.clone();
    }
    let inv_gamma = 1.0 / gamma;
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let c = u8_to_f32(i as u8);
        *slot = f32_to_u8(c.powf(inv_gamma));
    }
    apply_rgb_lut(img, &lut)
}

/// Adjust photographic exposure by `stops` EV (`out = c * 2^stops`).
pub fn adjust_exposure(img: &RgbaImage, stops: f32) -> RgbaImage {
    if !stops.is_finite() || stops.abs() <= 1e-6 {
        return img.clone();
    }
    let gain = 2.0f32.powf(stops);
    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let c = u8_to_f32(i as u8);
        *slot = f32_to_u8(c * gain);
    }
    apply_rgb_lut(img, &lut)
}

/// Apply exposure → gamma → contrast → brightness in a single fused 256-entry LUT pass.
pub fn apply_tone_adjustments(img: &RgbaImage, tone: &ToneAdjustments) -> RgbaImage {
    let gain = if tone.exposure.is_finite() {
        2.0f32.powf(tone.exposure)
    } else {
        1.0
    };
    let inv_gamma = if tone.gamma.is_finite() && tone.gamma > 0.0 {
        1.0 / tone.gamma
    } else {
        1.0
    };
    let contrast_factor = if tone.contrast.is_finite() {
        (1.0 + tone.contrast).max(0.0)
    } else {
        1.0
    };
    let brightness = if tone.brightness.is_finite() {
        tone.brightness
    } else {
        0.0
    };

    let mut lut = [0u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let mut c = (u8_to_f32(i as u8) * gain).clamp(0.0, 1.0);
        if (inv_gamma - 1.0).abs() > 1e-6 {
            c = c.powf(inv_gamma);
        }
        c = (c - 0.5) * contrast_factor + 0.5 + brightness;
        *slot = f32_to_u8(c);
    }
    apply_rgb_lut(img, &lut)
}

/// Convert normalized RGB `[0.0, 1.0]` to HSL `(h_deg in [0, 360), s in [0, 1], l in [0, 1])`.
pub fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = 0.5 * (max + min);
    let d = max - min;

    if d <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() <= 1e-6 {
        ((g - b) / d) + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() <= 1e-6 {
        ((b - r) / d) + 2.0
    } else {
        ((r - g) / d) + 4.0
    };
    h *= 60.0;
    if h >= 360.0 {
        h -= 360.0;
    }
    (h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

/// Convert HSL `(h_deg, s, l)` back to normalized RGB `[0.0, 1.0]`.
pub fn hsl_to_rgb(h_deg: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    if s <= 1e-6 {
        return (l, l, l);
    }
    let h = h_deg.rem_euclid(360.0) / 360.0;
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;

    let hue_to_rgb = |t: f32| -> f32 {
        let t = t.rem_euclid(1.0);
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

    (
        hue_to_rgb(h + 1.0 / 3.0),
        hue_to_rgb(h),
        hue_to_rgb(h - 1.0 / 3.0),
    )
}

/// Shift hue (degrees), saturation (`[-1.0, 1.0]`), and lightness (`[-1.0, 1.0]`) in HSL space.
pub fn adjust_hsl(
    img: &RgbaImage,
    hue_deg: f32,
    saturation_delta: f32,
    lightness_delta: f32,
) -> RgbaImage {
    let mut out = img.clone();
    let dh = if hue_deg.is_finite() { hue_deg } else { 0.0 };
    let ds = if saturation_delta.is_finite() {
        saturation_delta
    } else {
        0.0
    };
    let dl = if lightness_delta.is_finite() {
        lightness_delta
    } else {
        0.0
    };

    for px in out.data.as_chunks_mut::<4>().0 {
        let (h, s, l) = rgb_to_hsl(u8_to_f32(px[0]), u8_to_f32(px[1]), u8_to_f32(px[2]));
        let (r, g, b) = hsl_to_rgb(
            (h + dh).rem_euclid(360.0),
            (s + ds).clamp(0.0, 1.0),
            (l + dl).clamp(0.0, 1.0),
        );
        px[0] = f32_to_u8(r);
        px[1] = f32_to_u8(g);
        px[2] = f32_to_u8(b);
    }
    out
}

/// Convert to perceptual Rec. BT.709 grayscale (`Y = 0.2126 R + 0.7152 G + 0.0722 B`).
pub fn grayscale_bt709(img: &RgbaImage) -> RgbaImage {
    let mut out = img.clone();
    for px in out.data.as_chunks_mut::<4>().0 {
        let y = f32_to_u8(bt709_luma_f32(px[0], px[1], px[2]));
        px[0] = y;
        px[1] = y;
        px[2] = y;
    }
    out
}

/// Apply W3C/SVG sepia tone blended by `intensity` in `[0.0, 1.0]`.
pub fn sepia(img: &RgbaImage, intensity: f32) -> RgbaImage {
    let t = intensity.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let m = ColorMatrix([
        inv + 0.393 * t,
        0.769 * t,
        0.189 * t,
        0.0,
        0.0,
        0.349 * t,
        inv + 0.686 * t,
        0.168 * t,
        0.0,
        0.0,
        0.272 * t,
        0.534 * t,
        inv + 0.131 * t,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        1.0,
        0.0,
    ]);
    apply_color_matrix(img, &m)
}

/// Hancom HWP/HWPX Watermark washout filter (`brightness = +0.35`, `contrast = -0.55`).
///
/// Compresses dynamic range by 55% around mid-gray and lifts brightness by +35%,
/// producing soft background watermark imagery while preserving pure white.
pub fn watermark_washout(img: &RgbaImage) -> RgbaImage {
    apply_tone_adjustments(
        img,
        &ToneAdjustments {
            brightness: 0.35,
            contrast: -0.55,
            gamma: 1.0,
            exposure: 0.0,
        },
    )
}

/// Hard black-and-white luminance threshold (`luma >= threshold` -> 255, else 0).
pub fn threshold_bw(img: &RgbaImage, threshold: u8) -> RgbaImage {
    let mut out = img.clone();
    let t = u8_to_f32(threshold);
    for px in out.data.as_chunks_mut::<4>().0 {
        let v = if bt709_luma_f32(px[0], px[1], px[2]) >= t {
            255
        } else {
            0
        };
        px[0] = v;
        px[1] = v;
        px[2] = v;
    }
    out
}

/// Black-and-white halftoning using classic Floyd-Steinberg error diffusion (`7/16, 3/16, 5/16, 1/16`).
pub fn floyd_steinberg_dither(img: &RgbaImage, threshold: u8) -> RgbaImage {
    let w = img.width as usize;
    let h = img.height as usize;
    let thresh = f32::from(threshold);
    let mut luma = vec![0.0f32; w * h];

    for (i, px) in img.data.as_chunks::<4>().0.iter().enumerate() {
        luma[i] = bt709_luma_f32(px[0], px[1], px[2]) * 255.0;
    }

    let mut out = img.clone();
    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let old = luma[idx];
            let new_val = if old >= thresh { 255.0 } else { 0.0 };
            let err = old - new_val;

            let v = new_val as u8;
            let off = idx * 4;
            out.data[off] = v;
            out.data[off + 1] = v;
            out.data[off + 2] = v;

            if x + 1 < w {
                luma[idx + 1] += err * (7.0 / 16.0);
            }
            if y + 1 < h {
                let next_row = (y + 1) * w;
                if x > 0 {
                    luma[next_row + x - 1] += err * (3.0 / 16.0);
                }
                luma[next_row + x] += err * (5.0 / 16.0);
                if x + 1 < w {
                    luma[next_row + x + 1] += err * (1.0 / 16.0);
                }
            }
        }
    }
    out
}

/// Map perceptual BT.709 luminance smoothly between `shadow` RGB and `highlight` RGB.
pub fn duotone(img: &RgbaImage, shadow: [u8; 3], highlight: [u8; 3]) -> RgbaImage {
    let mut out = img.clone();
    let s = [
        f32::from(shadow[0]),
        f32::from(shadow[1]),
        f32::from(shadow[2]),
    ];
    let h = [
        f32::from(highlight[0]),
        f32::from(highlight[1]),
        f32::from(highlight[2]),
    ];
    for px in out.data.as_chunks_mut::<4>().0 {
        let t = bt709_luma_f32(px[0], px[1], px[2]);
        for c in 0..3 {
            px[c] = (s[c] + (h[c] - s[c]) * t).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Apply a Hancom [`ImageEffectSpec`] (RealPic / GrayScale / BlackWhite / Pattern8x8,
/// brightness `-100..=100`, contrast `-100..=100`, watermark flag, and alpha modulation).
pub fn apply_image_effect_spec(img: &RgbaImage, spec: &ImageEffectSpec) -> RgbaImage {
    let mut current = match spec.kind {
        ImageEffectKind::RealPic => img.clone(),
        ImageEffectKind::GrayScale => grayscale_bt709(img),
        ImageEffectKind::BlackWhite => threshold_bw(img, 128),
        ImageEffectKind::Pattern8x8 => floyd_steinberg_dither(img, 128),
    };

    if spec.watermark {
        current = watermark_washout(&current);
    }

    if spec.brightness != 0 || spec.contrast != 0 {
        current = apply_tone_adjustments(
            &current,
            &ToneAdjustments {
                brightness: f32::from(spec.brightness) / 100.0,
                contrast: f32::from(spec.contrast) / 100.0,
                gamma: 1.0,
                exposure: 0.0,
            },
        );
    }

    if spec.alpha < 255 {
        let alpha_scale = u8_to_f32(spec.alpha);
        for px in current.data.as_chunks_mut::<4>().0 {
            px[3] = (f32::from(px[3]) * alpha_scale).round().clamp(0.0, 255.0) as u8;
        }
    }
    current
}

/// Standard 4×5 affine RGBA color matrix (row-major, normalized `[0.0, 1.0]` channel domain).
///
/// ```text
/// R' = m[0]*R + m[1]*G + m[2]*B + m[3]*A + m[4]
/// G' = m[5]*R + m[6]*G + m[7]*B + m[8]*A + m[9]
/// B' = m[10]*R + m[11]*G + m[12]*B + m[13]*A + m[14]
/// A' = m[15]*R + m[16]*G + m[17]*B + m[18]*A + m[19]
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatrix(pub [f32; 20]);

impl Default for ColorMatrix {
    fn default() -> Self {
        Self::identity()
    }
}

impl ColorMatrix {
    pub const fn identity() -> Self {
        Self([
            1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0,
        ])
    }

    pub const fn grayscale_bt709() -> Self {
        Self([
            0.2126, 0.7152, 0.0722, 0.0, 0.0, 0.2126, 0.7152, 0.0722, 0.0, 0.0, 0.2126, 0.7152,
            0.0722, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    pub const fn invert_rgb() -> Self {
        Self([
            -1.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0, 0.0,
            0.0, 1.0, 0.0,
        ])
    }

    /// Compose two 4×5 color matrices (`self` applied after `other`).
    pub fn concat(&self, other: &Self) -> Self {
        let a = &self.0;
        let b = &other.0;
        let mut out = [0.0f32; 20];
        for row in 0..4 {
            let r = row * 5;
            for col in 0..4 {
                out[r + col] = a[r] * b[col]
                    + a[r + 1] * b[5 + col]
                    + a[r + 2] * b[10 + col]
                    + a[r + 3] * b[15 + col];
            }
            out[r + 4] =
                a[r] * b[4] + a[r + 1] * b[9] + a[r + 2] * b[14] + a[r + 3] * b[19] + a[r + 4];
        }
        Self(out)
    }
}

/// Apply a 4×5 [`ColorMatrix`] transform to every RGBA pixel.
pub fn apply_color_matrix(img: &RgbaImage, matrix: &ColorMatrix) -> RgbaImage {
    let m = &matrix.0;
    let mut out = img.clone();
    for px in out.data.as_chunks_mut::<4>().0 {
        let r = u8_to_f32(px[0]);
        let g = u8_to_f32(px[1]);
        let b = u8_to_f32(px[2]);
        let a = u8_to_f32(px[3]);

        let nr = m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4];
        let ng = m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9];
        let nb = m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14];
        let na = m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19];

        px[0] = f32_to_u8(nr);
        px[1] = f32_to_u8(ng);
        px[2] = f32_to_u8(nb);
        px[3] = f32_to_u8(na);
    }
    out
}

/// All 12 canonical Porter-Duff (1984) alpha compositing operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PorterDuffOp {
    Clear,
    Src,
    Dst,
    SrcOver,
    DstOver,
    SrcIn,
    DstIn,
    SrcOut,
    DstOut,
    SrcAtop,
    DstAtop,
    Xor,
}

impl PorterDuffOp {
    pub const ALL: [Self; 12] = [
        Self::Clear,
        Self::Src,
        Self::Dst,
        Self::SrcOver,
        Self::DstOver,
        Self::SrcIn,
        Self::DstIn,
        Self::SrcOut,
        Self::DstOut,
        Self::SrcAtop,
        Self::DstAtop,
        Self::Xor,
    ];

    /// Return `(Fa, Fb)` blending factors for premultiplied Porter-Duff equation
    /// `Out = Fa * Src + Fb * Dst`.
    #[inline]
    fn factors(self, sa: f32, da: f32) -> (f32, f32) {
        match self {
            Self::Clear => (0.0, 0.0),
            Self::Src => (1.0, 0.0),
            Self::Dst => (0.0, 1.0),
            Self::SrcOver => (1.0, 1.0 - sa),
            Self::DstOver => (1.0 - da, 1.0),
            Self::SrcIn => (da, 0.0),
            Self::DstIn => (0.0, sa),
            Self::SrcOut => (1.0 - da, 0.0),
            Self::DstOut => (0.0, 1.0 - sa),
            Self::SrcAtop => (da, 1.0 - sa),
            Self::DstAtop => (1.0 - da, sa),
            Self::Xor => (1.0 - da, 1.0 - sa),
        }
    }
}

/// Evaluate a single separable channel under the W3C Compositing & Blending Level 1 formula.
#[inline]
fn blend_channel(mode: BlendMode, cb: f32, cs: f32) -> f32 {
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb * cs,
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode::HardLight => {
            if cs <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
    }
}

/// Compute overlapping `(rx0, ry0, rx1, ry1)` in `dst` coordinates for blitting `src` at `(dst_x, dst_y)`.
fn overlap_rect(
    dst_w: u32,
    dst_h: u32,
    src_w: u32,
    src_h: u32,
    dst_x: i32,
    dst_y: i32,
) -> Option<(i32, i32, i32, i32)> {
    let x0 = dst_x.max(0);
    let y0 = dst_y.max(0);
    let x1 = dst_x.saturating_add(src_w as i32).min(dst_w as i32);
    let y1 = dst_y.saturating_add(src_h as i32).min(dst_h as i32);
    if x1 > x0 && y1 > y0 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

/// Composite `src` onto `dst` at `(dst_x, dst_y)` with `opacity` in `[0.0, 1.0]` and any of the
/// 12 CSS/PDF/PaintIR separable [`BlendMode`]s using exact W3C SrcOver alpha compositing.
pub fn composite_rgba(
    dst: &mut RgbaImage,
    src: &RgbaImage,
    dst_x: i32,
    dst_y: i32,
    opacity: f32,
    blend_mode: BlendMode,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return;
    }
    let Some((x0, y0, x1, y1)) =
        overlap_rect(dst.width, dst.height, src.width, src.height, dst_x, dst_y)
    else {
        return;
    };

    let dst_w = dst.width as usize;
    let src_w = src.width as usize;

    for dy in y0..y1 {
        let sy = (dy - dst_y) as usize;
        let d_row = (dy as usize) * dst_w;
        let s_row = sy * src_w;
        for dx in x0..x1 {
            let sx = (dx - dst_x) as usize;
            let s_off = (s_row + sx) * 4;
            let d_off = (d_row + dx as usize) * 4;

            let sa = u8_to_f32(src.data[s_off + 3]) * opacity;
            if sa <= 1e-6 {
                continue;
            }
            let sr = u8_to_f32(src.data[s_off]);
            let sg = u8_to_f32(src.data[s_off + 1]);
            let sb = u8_to_f32(src.data[s_off + 2]);

            let da = u8_to_f32(dst.data[d_off + 3]);
            let dr = u8_to_f32(dst.data[d_off]);
            let dg = u8_to_f32(dst.data[d_off + 1]);
            let db = u8_to_f32(dst.data[d_off + 2]);

            let out_a = sa + da * (1.0 - sa);
            if out_a <= 1e-6 {
                dst.data[d_off..d_off + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let inv_out_a = 1.0 / out_a;
            let w_src = sa * (1.0 - da);
            let w_both = sa * da;
            let w_dst = da * (1.0 - sa);

            let br = blend_channel(blend_mode, dr, sr);
            let bg = blend_channel(blend_mode, dg, sg);
            let bb = blend_channel(blend_mode, db, sb);

            let or = (w_src * sr + w_both * br + w_dst * dr) * inv_out_a;
            let og = (w_src * sg + w_both * bg + w_dst * dg) * inv_out_a;
            let ob = (w_src * sb + w_both * bb + w_dst * db) * inv_out_a;

            dst.data[d_off] = f32_to_u8(or);
            dst.data[d_off + 1] = f32_to_u8(og);
            dst.data[d_off + 2] = f32_to_u8(ob);
            dst.data[d_off + 3] = f32_to_u8(out_a);
        }
    }
}

/// Composite `src` onto `dst` at `(dst_x, dst_y)` using any of the 12 Porter-Duff operators.
pub fn composite_porter_duff(
    dst: &mut RgbaImage,
    src: &RgbaImage,
    dst_x: i32,
    dst_y: i32,
    opacity: f32,
    op: PorterDuffOp,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    let Some((x0, y0, x1, y1)) =
        overlap_rect(dst.width, dst.height, src.width, src.height, dst_x, dst_y)
    else {
        return;
    };

    let dst_w = dst.width as usize;
    let src_w = src.width as usize;

    for dy in y0..y1 {
        let sy = (dy - dst_y) as usize;
        let d_row = (dy as usize) * dst_w;
        let s_row = sy * src_w;
        for dx in x0..x1 {
            let sx = (dx - dst_x) as usize;
            let s_off = (s_row + sx) * 4;
            let d_off = (d_row + dx as usize) * 4;

            let sa = u8_to_f32(src.data[s_off + 3]) * opacity;
            let da = u8_to_f32(dst.data[d_off + 3]);

            let (fa, fb) = op.factors(sa, da);
            let out_a = (fa * sa + fb * da).clamp(0.0, 1.0);
            if out_a <= 1e-6 {
                dst.data[d_off..d_off + 4].copy_from_slice(&[0, 0, 0, 0]);
                continue;
            }

            let spr = u8_to_f32(src.data[s_off]) * sa;
            let spg = u8_to_f32(src.data[s_off + 1]) * sa;
            let spb = u8_to_f32(src.data[s_off + 2]) * sa;

            let dpr = u8_to_f32(dst.data[d_off]) * da;
            let dpg = u8_to_f32(dst.data[d_off + 1]) * da;
            let dpb = u8_to_f32(dst.data[d_off + 2]) * da;

            let inv_a = 1.0 / out_a;
            dst.data[d_off] = f32_to_u8((fa * spr + fb * dpr) * inv_a);
            dst.data[d_off + 1] = f32_to_u8((fa * spg + fb * dpg) * inv_a);
            dst.data[d_off + 2] = f32_to_u8((fa * spb + fb * dpb) * inv_a);
            dst.data[d_off + 3] = f32_to_u8(out_a);
        }
    }
}

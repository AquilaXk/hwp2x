//! Hierarchical Isolated / Knockout Compositing Stack, Tight-Bounds Surface Pool, Soft-Mask
//! Blending, and 16-Bit Linear-Light Backdrop-Filter Engine (CSS/DrawingML `backdrop-filter`).
//!
//! Allocates offscreen render targets strictly to the clipped tight bounding box of each layer
//! (zero full-page temporary buffer waste), supports frosted-glass blur/saturate/tint backdrop
//! chains directly in 16-bit linear light, PDF 1.7 / DrawingML knockout groups, and reusable
//! [`SurfacePool16`] buffer recycling.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.

use std::f32::consts::PI as PI_F32;

use crate::renderer::raster_2d::spans::{AlphaMask, ScissorRect};

use super::linear_blend16::{
    CompositeMode16, MaskMode, SoftMask16, apply_soft_mask_in_place, composite_pixel_16,
    composite_span_solid_16, composite_surface_offset_16, f32_to_linear16, lerp_premul_16,
    modulate_premul_16, mul_norm_u16, premultiply_u16, src_over_premul_16, unpremultiply_u16,
};
use super::{
    CompositorError, CompositorResult, LinearSurface16, MAX_LAYER_STACK_DEPTH, Rgba16Premul,
    Rgba16Straight,
};

// ============================================================================
// 16-Bit Linear-Light Separable Gaussian Blur & Color Matrix Filters
// ============================================================================

/// Compute Kovesi's exact 3-pass odd box widths matching a Gaussian of standard deviation `sigma`.
fn boxes_for_gauss_3(sigma: f32) -> [usize; 3] {
    let w_ideal = ((12.0 * sigma * sigma) / 3.0 + 1.0).sqrt();
    let mut wl = w_ideal.floor() as usize;
    if (wl & 1) == 0 && wl > 1 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma - 3.0 * (wl * wl) as f32 - 12.0 * wl as f32 - 9.0)
        / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round().clamp(0.0, 3.0) as usize;
    [
        if m > 0 { wl } else { wu },
        if m > 1 { wl } else { wu },
        if m > 2 { wl } else { wu },
    ]
}

/// Build a normalized 1D symmetric Gaussian kernel for `sigma > 0` (`radius = ceil(3 * sigma)`).
fn build_gaussian_kernel(sigma: f32) -> (usize, Vec<f32>) {
    let radius = (sigma * 3.0).ceil().clamp(1.0, 64.0) as usize;
    let len = radius * 2 + 1;
    let inv_2s2 = 1.0 / (2.0 * sigma * sigma);
    let mut kernel = Vec::with_capacity(len);
    let mut sum = 0.0_f32;
    for i in 0..len {
        let d = (i as isize - radius as isize) as f32;
        let w = (-d * d * inv_2s2).exp();
        kernel.push(w);
        sum += w;
    }
    if sum > 0.0 {
        let inv = 1.0 / sum;
        for w in &mut kernel {
            *w *= inv;
        }
    }
    (radius, kernel)
}

/// Single 1D horizontal sliding-sum box blur pass on `LinearSurface16` (clamped boundary).
fn box_blur_h_16(src: &LinearSurface16, dst: &mut LinearSurface16, radius: usize) {
    if radius == 0 {
        dst.pixels_mut().copy_from_slice(src.pixels());
        return;
    }
    let w = src.width() as usize;
    let h = src.height();
    let diam = (radius * 2 + 1) as f64;
    let inv_d = 1.0 / diam;
    let last = w - 1;

    for y in 0..h {
        let srow = src.row(y);
        let drow = dst.row_mut(y);
        let first_px = srow[0];
        let mut acc_r = f64::from(first_px.r) * (radius + 1) as f64;
        let mut acc_g = f64::from(first_px.g) * (radius + 1) as f64;
        let mut acc_b = f64::from(first_px.b) * (radius + 1) as f64;
        let mut acc_a = f64::from(first_px.a) * (radius + 1) as f64;

        for i in 1..=radius {
            let p = srow[i.min(last)];
            acc_r += f64::from(p.r);
            acc_g += f64::from(p.g);
            acc_b += f64::from(p.b);
            acc_a += f64::from(p.a);
        }

        for (x, slot) in drow.iter_mut().enumerate() {
            let au = (acc_a * inv_d + 0.5).clamp(0.0, 65_535.0) as u16;
            *slot = Rgba16Premul::new_clamped(
                (acc_r * inv_d + 0.5).clamp(0.0, 65_535.0) as u16,
                (acc_g * inv_d + 0.5).clamp(0.0, 65_535.0) as u16,
                (acc_b * inv_d + 0.5).clamp(0.0, 65_535.0) as u16,
                au,
            );
            let add_idx = (x + radius + 1).min(last);
            let sub_idx = x.saturating_sub(radius);
            let pa = srow[add_idx];
            let ps = srow[sub_idx];
            acc_r += f64::from(pa.r) - f64::from(ps.r);
            acc_g += f64::from(pa.g) - f64::from(ps.g);
            acc_b += f64::from(pa.b) - f64::from(ps.b);
            acc_a += f64::from(pa.a) - f64::from(ps.a);
        }
    }
}

/// Single 1D vertical sliding-sum box blur pass on `LinearSurface16` (clamped boundary).
fn box_blur_v_16(src: &LinearSurface16, dst: &mut LinearSurface16, radius: usize) {
    if radius == 0 {
        dst.pixels_mut().copy_from_slice(src.pixels());
        return;
    }
    let w = src.width() as usize;
    let h = src.height() as usize;
    let diam = (radius * 2 + 1) as f64;
    let inv_d = 1.0 / diam;
    let last = h - 1;
    let spix = src.pixels();
    let dpix = dst.pixels_mut();

    for x in 0..w {
        let first_px = spix[x];
        let mut acc_r = f64::from(first_px.r) * (radius + 1) as f64;
        let mut acc_g = f64::from(first_px.g) * (radius + 1) as f64;
        let mut acc_b = f64::from(first_px.b) * (radius + 1) as f64;
        let mut acc_a = f64::from(first_px.a) * (radius + 1) as f64;

        for i in 1..=radius {
            let p = spix[i.min(last) * w + x];
            acc_r += f64::from(p.r);
            acc_g += f64::from(p.g);
            acc_b += f64::from(p.b);
            acc_a += f64::from(p.a);
        }

        for y in 0..h {
            let au = (acc_a * inv_d + 0.5).clamp(0.0, 65_535.0) as u16;
            dpix[y * w + x] = Rgba16Premul::new_clamped(
                (acc_r * inv_d + 0.5).clamp(0.0, 65_535.0) as u16,
                (acc_g * inv_d + 0.5).clamp(0.0, 65_535.0) as u16,
                (acc_b * inv_d + 0.5).clamp(0.0, 65_535.0) as u16,
                au,
            );
            let add_y = (y + radius + 1).min(last);
            let sub_y = y.saturating_sub(radius);
            let pa = spix[add_y * w + x];
            let ps = spix[sub_y * w + x];
            acc_r += f64::from(pa.r) - f64::from(ps.r);
            acc_g += f64::from(pa.g) - f64::from(ps.g);
            acc_b += f64::from(pa.b) - f64::from(ps.b);
            acc_a += f64::from(pa.a) - f64::from(ps.a);
        }
    }
}

/// Exact 1D horizontal Gaussian convolution on `LinearSurface16` (clamped boundary).
fn gauss_convolve_h_16(src: &LinearSurface16, dst: &mut LinearSurface16, sigma: f32) {
    let (radius, kernel) = build_gaussian_kernel(sigma);
    let w = src.width() as i32;
    let h = src.height();
    let rad_i = radius as i32;

    for y in 0..h {
        let srow = src.row(y);
        let drow = dst.row_mut(y);
        for (x, slot) in drow.iter_mut().enumerate() {
            let xi = x as i32;
            let mut r = 0.0_f32;
            let mut g = 0.0_f32;
            let mut b = 0.0_f32;
            let mut a = 0.0_f32;
            for (k, &wk) in kernel.iter().enumerate() {
                let sx = (xi + k as i32 - rad_i).clamp(0, w - 1) as usize;
                let p = srow[sx];
                r += f32::from(p.r) * wk;
                g += f32::from(p.g) * wk;
                b += f32::from(p.b) * wk;
                a += f32::from(p.a) * wk;
            }
            let au = (a + 0.5).clamp(0.0, 65_535.0) as u16;
            *slot = Rgba16Premul::new_clamped(
                (r + 0.5).clamp(0.0, 65_535.0) as u16,
                (g + 0.5).clamp(0.0, 65_535.0) as u16,
                (b + 0.5).clamp(0.0, 65_535.0) as u16,
                au,
            );
        }
    }
}

/// Exact 1D vertical Gaussian convolution on `LinearSurface16` (clamped boundary).
fn gauss_convolve_v_16(src: &LinearSurface16, dst: &mut LinearSurface16, sigma: f32) {
    let (radius, kernel) = build_gaussian_kernel(sigma);
    let w = src.width() as usize;
    let h = src.height() as i32;
    let rad_i = radius as i32;
    let spix = src.pixels();
    let dpix = dst.pixels_mut();

    for y in 0..h {
        let row_off = y as usize * w;
        for x in 0..w {
            let mut r = 0.0_f32;
            let mut g = 0.0_f32;
            let mut b = 0.0_f32;
            let mut a = 0.0_f32;
            for (k, &wk) in kernel.iter().enumerate() {
                let sy = (y + k as i32 - rad_i).clamp(0, h - 1) as usize;
                let p = spix[sy * w + x];
                r += f32::from(p.r) * wk;
                g += f32::from(p.g) * wk;
                b += f32::from(p.b) * wk;
                a += f32::from(p.a) * wk;
            }
            let au = (a + 0.5).clamp(0.0, 65_535.0) as u16;
            dpix[row_off + x] = Rgba16Premul::new_clamped(
                (r + 0.5).clamp(0.0, 65_535.0) as u16,
                (g + 0.5).clamp(0.0, 65_535.0) as u16,
                (b + 0.5).clamp(0.0, 65_535.0) as u16,
                au,
            );
        }
    }
}

/// Apply a high-precision 16-bit linear-light separable Gaussian blur to `surface` in-place.
///
/// Uses exact separable Gaussian convolution for `sigma <= 4.0` and Kovesi's `O(1)`-per-pixel
/// 3-pass sliding-sum box blur approximation for `sigma > 4.0`.
pub fn gaussian_blur_linear16_in_place(
    surface: &mut LinearSurface16,
    sigma_x: f32,
    sigma_y: f32,
) -> CompositorResult<()> {
    let sx = if sigma_x.is_finite() {
        sigma_x.max(0.0)
    } else {
        0.0
    };
    let sy = if sigma_y.is_finite() {
        sigma_y.max(0.0)
    } else {
        0.0
    };
    if sx <= 1e-4 && sy <= 1e-4 {
        return Ok(());
    }

    let mut scratch = LinearSurface16::new(surface.width(), surface.height())?;

    if sx > 1e-4 {
        if sx <= 4.0 {
            gauss_convolve_h_16(surface, &mut scratch, sx);
            std::mem::swap(surface, &mut scratch);
        } else {
            let widths = boxes_for_gauss_3(sx);
            for w in widths {
                box_blur_h_16(surface, &mut scratch, w / 2);
                std::mem::swap(surface, &mut scratch);
            }
        }
    }

    if sy > 1e-4 {
        if sy <= 4.0 {
            gauss_convolve_v_16(surface, &mut scratch, sy);
            std::mem::swap(surface, &mut scratch);
        } else {
            let widths = boxes_for_gauss_3(sy);
            for w in widths {
                box_blur_v_16(surface, &mut scratch, w / 2);
                std::mem::swap(surface, &mut scratch);
            }
        }
    }
    Ok(())
}

/// Apply a 4×5 linear-light RGBA color matrix (unpremultiplying before matrix multiplication and
/// re-premultiplying afterwards) in-place on `surface`.
///
/// Matrix layout: `m[row][col]` with `col 0..4` multiplying `[R, G, B, A]` and `col 4` as offset.
pub fn apply_color_matrix_linear16(surface: &mut LinearSurface16, m: &[[f32; 5]; 4]) {
    const INV: f32 = 1.0 / 65_535.0;
    for px in surface.pixels_mut() {
        if px.a == 0 && m[3][4] <= 0.0 {
            continue;
        }
        let st = unpremultiply_u16(*px);
        let r = f32::from(st.r) * INV;
        let g = f32::from(st.g) * INV;
        let b = f32::from(st.b) * INV;
        let a = f32::from(st.a) * INV;

        let nr = m[0][0] * r + m[0][1] * g + m[0][2] * b + m[0][3] * a + m[0][4];
        let ng = m[1][0] * r + m[1][1] * g + m[1][2] * b + m[1][3] * a + m[1][4];
        let nb = m[2][0] * r + m[2][1] * g + m[2][2] * b + m[2][3] * a + m[2][4];
        let na = m[3][0] * r + m[3][1] * g + m[3][2] * b + m[3][3] * a + m[3][4];

        let out_st = Rgba16Straight {
            r: f32_to_linear16(nr),
            g: f32_to_linear16(ng),
            b: f32_to_linear16(nb),
            a: f32_to_linear16(na),
        };
        *px = premultiply_u16(out_st);
    }
}

/// Build a Rec. 709 linear-light saturation matrix (`s = 0` grayscale, `s = 1` identity, `s > 1` boost).
fn saturation_matrix(s: f32) -> [[f32; 5]; 4] {
    let lr = 0.2126_f32;
    let lg = 0.7152_f32;
    let lb = 0.0722_f32;
    let inv = 1.0 - s;
    [
        [lr * inv + s, lg * inv, lb * inv, 0.0, 0.0],
        [lr * inv, lg * inv + s, lb * inv, 0.0, 0.0],
        [lr * inv, lg * inv, lb * inv + s, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0, 0.0],
    ]
}

/// Build a CSS/SVG hue-rotation matrix for `degrees`.
fn hue_rotate_matrix(degrees: f32) -> [[f32; 5]; 4] {
    let rad = degrees * (PI_F32 / 180.0);
    let (s, c) = rad.sin_cos();
    [
        [
            0.213 + c * 0.787 - s * 0.213,
            0.715 - c * 0.715 - s * 0.715,
            0.072 - c * 0.072 + s * 0.928,
            0.0,
            0.0,
        ],
        [
            0.213 - c * 0.213 + s * 0.143,
            0.715 + c * 0.285 + s * 0.140,
            0.072 - c * 0.072 - s * 0.283,
            0.0,
            0.0,
        ],
        [
            0.213 - c * 0.213 - s * 0.787,
            0.715 - c * 0.715 + s * 0.715,
            0.072 + c * 0.928 + s * 0.072,
            0.0,
            0.0,
        ],
        [0.0, 0.0, 0.0, 1.0, 0.0],
    ]
}

/// Build a CSS `sepia(amount)` matrix (`amount in [0, 1]`).
fn sepia_matrix(amount: f32) -> [[f32; 5]; 4] {
    let t = amount.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    [
        [0.393 * t + inv, 0.769 * t, 0.189 * t, 0.0, 0.0],
        [0.349 * t, 0.686 * t + inv, 0.168 * t, 0.0, 0.0],
        [0.272 * t, 0.534 * t, 0.131 * t + inv, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0, 0.0],
    ]
}

// ============================================================================
// Backdrop Filter Operations & Chains
// ============================================================================

/// Individual CSS Filter Effects Level 2 / DrawingML `backdrop-filter` operation evaluated
/// in 16-bit linear-light precision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BackdropFilterOp {
    /// Separable linear-light Gaussian blur with independent `(sigma_x, sigma_y)` in pixels.
    GaussianBlur { sigma_x: f32, sigma_y: f32 },
    /// Saturation multiplier (`0.0` grayscale, `1.0` unchanged, `> 1.0` vibrant frosted glass).
    Saturate(f32),
    /// Linear brightness / exposure multiplier (`1.0` unchanged).
    Brightness(f32),
    /// Contrast adjustment pivoted around linear mid-tone (`1.0` unchanged).
    Contrast(f32),
    /// Hue rotation in degrees.
    HueRotate(f32),
    /// Grayscale blend amount in `[0.0, 1.0]`.
    Grayscale(f32),
    /// Sepia tone blend amount in `[0.0, 1.0]`.
    Sepia(f32),
    /// Channel inversion amount in `[0.0, 1.0]`.
    Invert(f32),
    /// Opacity multiplier in `[0.0, 1.0]`.
    Opacity(f32),
    /// Frosted-glass tint overlay composited over the filtered backdrop.
    Tint { color: Rgba16Premul, amount: f32 },
}

/// Ordered chain of [`BackdropFilterOp`]s applied to the canvas backdrop behind a translucent layer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BackdropFilterChain {
    pub ops: Vec<BackdropFilterOp>,
}

impl BackdropFilterChain {
    /// Create an empty backdrop-filter chain.
    pub fn new() -> Self {
        Self { ops: Vec::new() }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Append an isotropic Gaussian blur (`sigma_x = sigma_y = sigma`).
    pub fn blur(mut self, sigma: f32) -> Self {
        self.ops.push(BackdropFilterOp::GaussianBlur {
            sigma_x: sigma,
            sigma_y: sigma,
        });
        self
    }

    /// Append an anisotropic Gaussian blur.
    pub fn blur_xy(mut self, sigma_x: f32, sigma_y: f32) -> Self {
        self.ops
            .push(BackdropFilterOp::GaussianBlur { sigma_x, sigma_y });
        self
    }

    /// Append a saturation adjustment (`1.0` = unchanged, `1.8` = rich acrylic glass).
    pub fn saturate(mut self, amount: f32) -> Self {
        self.ops.push(BackdropFilterOp::Saturate(amount));
        self
    }

    /// Append a brightness adjustment (`1.0` = unchanged).
    pub fn brightness(mut self, factor: f32) -> Self {
        self.ops.push(BackdropFilterOp::Brightness(factor));
        self
    }

    /// Append a contrast adjustment (`1.0` = unchanged).
    pub fn contrast(mut self, factor: f32) -> Self {
        self.ops.push(BackdropFilterOp::Contrast(factor));
        self
    }

    /// Append a hue rotation in degrees.
    pub fn hue_rotate(mut self, degrees: f32) -> Self {
        self.ops.push(BackdropFilterOp::HueRotate(degrees));
        self
    }

    /// Append a grayscale conversion (`0.0..=1.0`).
    pub fn grayscale(mut self, amount: f32) -> Self {
        self.ops.push(BackdropFilterOp::Grayscale(amount));
        self
    }

    /// Append a sepia tone (`0.0..=1.0`).
    pub fn sepia(mut self, amount: f32) -> Self {
        self.ops.push(BackdropFilterOp::Sepia(amount));
        self
    }

    /// Append a color inversion (`0.0..=1.0`).
    pub fn invert(mut self, amount: f32) -> Self {
        self.ops.push(BackdropFilterOp::Invert(amount));
        self
    }

    /// Append an opacity modulation (`0.0..=1.0`).
    pub fn opacity(mut self, alpha: f32) -> Self {
        self.ops.push(BackdropFilterOp::Opacity(alpha));
        self
    }

    /// Append a frosted-glass tint overlay.
    pub fn tint(mut self, color: Rgba16Premul, amount: f32) -> Self {
        self.ops.push(BackdropFilterOp::Tint { color, amount });
        self
    }

    /// Preset for modern frosted-glass / acrylic card headers:
    /// `blur(blur_sigma)` → `saturate(saturate)` → `tint(tint_color, tint_amount)`.
    pub fn frosted_glass(
        blur_sigma: f32,
        saturate: f32,
        tint_color: Rgba16Premul,
        tint_amount: f32,
    ) -> Self {
        Self::new()
            .blur(blur_sigma)
            .saturate(saturate)
            .tint(tint_color, tint_amount)
    }

    /// Compute the `(pad_x, pad_y)` border halo in pixels needed around tight layer bounds
    /// so backdrop blurs sample genuine surrounding canvas pixels instead of hard edges.
    pub fn expansion_margin(&self) -> (u32, u32) {
        let mut sx_sq = 0.0_f32;
        let mut sy_sq = 0.0_f32;
        for op in &self.ops {
            if let BackdropFilterOp::GaussianBlur { sigma_x, sigma_y } = *op {
                if sigma_x.is_finite() && sigma_x > 0.0 {
                    sx_sq += sigma_x * sigma_x;
                }
                if sigma_y.is_finite() && sigma_y > 0.0 {
                    sy_sq += sigma_y * sigma_y;
                }
            }
        }
        let pad_x = (sx_sq.sqrt() * 3.0).ceil().clamp(0.0, 96.0) as u32;
        let pad_y = (sy_sq.sqrt() * 3.0).ceil().clamp(0.0, 96.0) as u32;
        (pad_x, pad_y)
    }

    /// Execute every filter operation in this chain on `surface` in 16-bit linear-light space.
    pub fn apply_in_place(&self, surface: &mut LinearSurface16) -> CompositorResult<()> {
        for &op in &self.ops {
            match op {
                BackdropFilterOp::GaussianBlur { sigma_x, sigma_y } => {
                    gaussian_blur_linear16_in_place(surface, sigma_x, sigma_y)?;
                }
                BackdropFilterOp::Saturate(amount) => {
                    let s = if amount.is_finite() {
                        amount.max(0.0)
                    } else {
                        1.0
                    };
                    if (s - 1.0).abs() > 1e-6 {
                        let mat = saturation_matrix(s);
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::Brightness(factor) => {
                    let f = if factor.is_finite() {
                        factor.max(0.0)
                    } else {
                        1.0
                    };
                    if (f - 1.0).abs() > 1e-6 {
                        let mat = [
                            [f, 0.0, 0.0, 0.0, 0.0],
                            [0.0, f, 0.0, 0.0, 0.0],
                            [0.0, 0.0, f, 0.0, 0.0],
                            [0.0, 0.0, 0.0, 1.0, 0.0],
                        ];
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::Contrast(factor) => {
                    let f = if factor.is_finite() {
                        factor.max(0.0)
                    } else {
                        1.0
                    };
                    if (f - 1.0).abs() > 1e-6 {
                        let offset = 0.5 * (1.0 - f);
                        let mat = [
                            [f, 0.0, 0.0, 0.0, offset],
                            [0.0, f, 0.0, 0.0, offset],
                            [0.0, 0.0, f, 0.0, offset],
                            [0.0, 0.0, 0.0, 1.0, 0.0],
                        ];
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::HueRotate(degrees) => {
                    if degrees.is_finite() && degrees.abs() > 1e-5 {
                        let mat = hue_rotate_matrix(degrees);
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::Grayscale(amount) => {
                    let g = amount.clamp(0.0, 1.0);
                    if g > 1e-6 {
                        let mat = saturation_matrix(1.0 - g);
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::Sepia(amount) => {
                    let s = amount.clamp(0.0, 1.0);
                    if s > 1e-6 {
                        let mat = sepia_matrix(s);
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::Invert(amount) => {
                    let t = amount.clamp(0.0, 1.0);
                    if t > 1e-6 {
                        let slope = 1.0 - 2.0 * t;
                        let mat = [
                            [slope, 0.0, 0.0, 0.0, t],
                            [0.0, slope, 0.0, 0.0, t],
                            [0.0, 0.0, slope, 0.0, t],
                            [0.0, 0.0, 0.0, 1.0, 0.0],
                        ];
                        apply_color_matrix_linear16(surface, &mat);
                    }
                }
                BackdropFilterOp::Opacity(alpha) => {
                    let f = f32_to_linear16(alpha);
                    if f < u16::MAX {
                        for px in surface.pixels_mut() {
                            *px = modulate_premul_16(*px, f);
                        }
                    }
                }
                BackdropFilterOp::Tint { color, amount } => {
                    let a16 = f32_to_linear16(amount);
                    if a16 > 0 {
                        let tint = modulate_premul_16(color, a16);
                        for px in surface.pixels_mut() {
                            *px = src_over_premul_16(tint, *px);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

// ============================================================================
// Tight-Bounds Surface Pool
// ============================================================================

/// Reusable tight-bounds [`LinearSurface16`] pool avoiding repeated heap allocation/deallocation
/// when pushing and popping nested compositing layers.
#[derive(Debug, Default)]
pub struct SurfacePool16 {
    buffers: Vec<LinearSurface16>,
    max_capacity: usize,
    hits: u64,
    misses: u64,
}

impl SurfacePool16 {
    /// Create a pool retaining up to `max_capacity` temporary surfaces.
    pub fn new(max_capacity: usize) -> Self {
        Self {
            buffers: Vec::with_capacity(max_capacity.min(64)),
            max_capacity,
            hits: 0,
            misses: 0,
        }
    }

    /// Acquire a zero-cleared tight-bounds surface of size `width × height`.
    pub fn acquire(&mut self, width: u32, height: u32) -> CompositorResult<LinearSurface16> {
        let needed = (width as usize) * (height as usize);
        // Find the smallest pooled buffer with capacity >= needed (within 4× to avoid bloat).
        let mut best_idx = None;
        let mut best_cap = usize::MAX;
        let max_acceptable = needed.saturating_mul(4).max(1024);

        for (i, surf) in self.buffers.iter().enumerate() {
            let cap = surf.pixels().len();
            if cap >= needed && cap <= max_acceptable && cap < best_cap {
                best_cap = cap;
                best_idx = Some(i);
            }
        }

        if let Some(idx) = best_idx {
            let mut surf = self.buffers.swap_remove(idx);
            surf.reinit_for_pool(width, height)?;
            self.hits += 1;
            return Ok(surf);
        }

        self.misses += 1;
        LinearSurface16::new(width, height)
    }

    /// Return a finished tight-bounds surface to the pool for future reuse.
    pub fn release(&mut self, surface: LinearSurface16) {
        if self.max_capacity == 0 {
            return;
        }
        if self.buffers.len() >= self.max_capacity {
            // Evict the smallest surface so moderately sized layers stay warm.
            if let Some((min_i, _)) = self
                .buffers
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.pixel_count())
            {
                self.buffers.swap_remove(min_i);
            }
        }
        self.buffers.push(surface);
    }

    #[inline]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    #[inline]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    #[inline]
    pub fn pooled_count(&self) -> usize {
        self.buffers.len()
    }

    #[inline]
    pub fn pooled_bytes(&self) -> usize {
        self.buffers.iter().map(LinearSurface16::byte_len).sum()
    }
}

// ============================================================================
// Layer Isolation Semantics, Soft-Mask Attachment & Layer Stack
// ============================================================================

/// Compositing group isolation mode (SVG / CSS / PDF 1.7 / DrawingML).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IsolationMode {
    /// Isolated group: starts from a transparent backdrop; children blend only with each other
    /// before the group composites as a single atomic unit onto its parent.
    #[default]
    Isolated,
    /// Non-isolated group: inherits the parent's backdrop pixels so inner blend modes (such as
    /// Multiply or Screen) interact directly with underlying page elements.
    NonIsolated,
    /// PDF 1.7 / DrawingML Knockout group: overlapping children inside the group knock out
    /// earlier siblings and composite against the group's initial backdrop instead of stacking
    /// alpha on top of each other.
    Knockout,
}

/// Soft mask attached to a compositing layer, positioned in canvas coordinates.
#[derive(Debug, Clone)]
pub struct SoftMaskAttachment {
    /// Dense 16-bit mask values (pre-derived via [`MaskMode::Alpha`] or [`MaskMode::Luminance`]).
    pub mask: SoftMask16,
    /// Records the [`MaskMode`] used to derive `mask`.
    pub mode: MaskMode,
    /// Horizontal offset of the mask's `(0, 0)` origin in canvas coordinates.
    pub offset_x: i32,
    /// Vertical offset of the mask's `(0, 0)` origin in canvas coordinates.
    pub offset_y: i32,
}

impl SoftMaskAttachment {
    /// Derive a [`SoftMaskAttachment`] directly from a [`LinearSurface16`] using `mode`.
    pub fn from_surface(
        surface: &LinearSurface16,
        mode: MaskMode,
        offset_x: i32,
        offset_y: i32,
    ) -> Self {
        Self {
            mask: SoftMask16::from_surface(surface, mode),
            mode,
            offset_x,
            offset_y,
        }
    }

    /// Wrap an existing [`SoftMask16`] at `(offset_x, offset_y)`.
    pub fn new(mask: SoftMask16, mode: MaskMode, offset_x: i32, offset_y: i32) -> Self {
        Self {
            mask,
            mode,
            offset_x,
            offset_y,
        }
    }
}

/// Low-level descriptor passed to [`BackdropLayerStack::push_layer`].
#[derive(Debug, Clone)]
pub struct LayerDescriptor {
    /// Requested tight bounding box in root canvas coordinates (automatically intersected with
    /// active parent bounds to guarantee zero wasted out-of-bounds memory).
    pub bounds: ScissorRect,
    /// Group opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Compositing operator applied when this layer pops onto its parent.
    pub composite_mode: CompositeMode16,
    /// Group isolation / knockout semantics.
    pub isolation: IsolationMode,
    /// Optional 16-bit linear-light backdrop filter chain (e.g., frosted glass).
    pub backdrop_filter: Option<BackdropFilterChain>,
    /// Optional 16-bit soft mask modulating the popped layer.
    pub soft_mask: Option<SoftMaskAttachment>,
    /// Optional 8-bit clip mask intersecting the popped layer (canvas-sized).
    pub clip_mask: Option<AlphaMask>,
    /// Optional diagnostic label.
    pub label: Option<String>,
}

impl LayerDescriptor {
    /// Construct a default isolated layer over `bounds`.
    pub fn new(bounds: ScissorRect) -> Self {
        Self {
            bounds,
            opacity: 1.0,
            composite_mode: CompositeMode16::default(),
            isolation: IsolationMode::Isolated,
            backdrop_filter: None,
            soft_mask: None,
            clip_mask: None,
            label: None,
        }
    }
}

/// Memory efficiency and usage statistics for [`BackdropLayerStack`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayerStackStats {
    pub layers_pushed: u64,
    pub peak_depth: usize,
    /// Cumulative tight-bounds surface bytes allocated across all pushed layers.
    pub tight_bytes_allocated: u64,
    /// Cumulative bytes that naive full-canvas allocation would have required.
    pub naive_full_page_bytes: u64,
    pub pool_hits: u64,
    pub pool_misses: u64,
}

impl LayerStackStats {
    /// Fraction of temporary layer buffer memory saved by tight-bounds allocation (`0.0..=1.0`).
    pub fn memory_savings_ratio(&self) -> f64 {
        if self.naive_full_page_bytes == 0 {
            return 0.0;
        }
        let saved = self
            .naive_full_page_bytes
            .saturating_sub(self.tight_bytes_allocated);
        (saved as f64) / (self.naive_full_page_bytes as f64)
    }
}

struct ActiveLayerFrame {
    /// Tight bounds in root canvas coordinates (`origin = (bounds.x, bounds.y)`).
    bounds: ScissorRect,
    /// Tight-allocated 16-bit linear render target for this layer (`bounds.width × bounds.height`).
    /// `None` only when `bounds.is_empty()` (empty-clip fast path allocates 0 bytes!).
    surface: Option<LinearSurface16>,
    /// Optional filtered backdrop region (exact size `bounds.width × bounds.height`), used for
    /// `Isolated` and `Knockout` layers.
    filtered_backdrop: Option<LinearSurface16>,
    opacity: f32,
    composite_mode: CompositeMode16,
    isolation: IsolationMode,
    soft_mask: Option<SoftMaskAttachment>,
    clip_mask: Option<AlphaMask>,
}

/// Hierarchical tight-bounds isolated, non-isolated, knockout, and backdrop-filter compositing stack.
pub struct BackdropLayerStack {
    root: LinearSurface16,
    frames: Vec<ActiveLayerFrame>,
    pool: SurfacePool16,
    max_depth: usize,
    layers_pushed: u64,
    peak_depth: usize,
    tight_bytes_allocated: u64,
    naive_full_page_bytes: u64,
}

impl BackdropLayerStack {
    /// Create a new compositing stack owning the root [`LinearSurface16`] canvas.
    pub fn new(root: LinearSurface16) -> Self {
        Self::with_pool_capacity(root, 16)
    }

    /// Create a new compositing stack with an explicit [`SurfacePool16`] capacity.
    pub fn with_pool_capacity(root: LinearSurface16, pool_capacity: usize) -> Self {
        Self {
            root,
            frames: Vec::new(),
            pool: SurfacePool16::new(pool_capacity),
            max_depth: MAX_LAYER_STACK_DEPTH,
            layers_pushed: 0,
            peak_depth: 0,
            tight_bytes_allocated: 0,
            naive_full_page_bytes: 0,
        }
    }

    /// Configure the maximum permitted layer nesting depth (clamped to [`MAX_LAYER_STACK_DEPTH`]).
    pub fn set_max_depth(&mut self, max_depth: usize) {
        self.max_depth = max_depth.clamp(1, MAX_LAYER_STACK_DEPTH);
    }

    #[inline]
    pub fn canvas_width(&self) -> u32 {
        self.root.width()
    }

    #[inline]
    pub fn canvas_height(&self) -> u32 {
        self.root.height()
    }

    /// Current number of open layers above the root canvas (`0` when drawing directly on root).
    #[inline]
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    /// Active tight bounding box in root canvas coordinates.
    #[inline]
    pub fn active_bounds(&self) -> ScissorRect {
        match self.frames.last() {
            Some(frame) => frame.bounds,
            None => self.root.full_bounds(),
        }
    }

    /// Origin `(x, y)` of the active surface in root canvas coordinates (`(0, 0)` on root).
    #[inline]
    pub fn active_origin(&self) -> (u32, u32) {
        let b = self.active_bounds();
        (b.x, b.y)
    }

    /// True if the active layer is in [`IsolationMode::Knockout`].
    #[inline]
    pub fn is_active_knockout(&self) -> bool {
        self.frames
            .last()
            .is_some_and(|f| f.isolation == IsolationMode::Knockout)
    }

    /// Immutable reference to the currently active render target (tight layer surface or root).
    pub fn active_surface(&self) -> &LinearSurface16 {
        for frame in self.frames.iter().rev() {
            if let Some(surf) = &frame.surface {
                return surf;
            }
        }
        &self.root
    }

    /// Mutable reference to the currently active render target (tight layer surface or root).
    pub fn active_surface_mut(&mut self) -> &mut LinearSurface16 {
        for frame in self.frames.iter_mut().rev() {
            if let Some(surf) = &mut frame.surface {
                return surf;
            }
        }
        &mut self.root
    }

    /// Immutable reference to the root canvas.
    #[inline]
    pub fn root_surface(&self) -> &LinearSurface16 {
        &self.root
    }

    /// Return current layer-stack telemetry and tight-bounds memory savings statistics.
    pub fn stats(&self) -> LayerStackStats {
        LayerStackStats {
            layers_pushed: self.layers_pushed,
            peak_depth: self.peak_depth,
            tight_bytes_allocated: self.tight_bytes_allocated,
            naive_full_page_bytes: self.naive_full_page_bytes,
            pool_hits: self.pool.hits(),
            pool_misses: self.pool.misses(),
        }
    }

    /// Push a new compositing layer with tight-bounds allocation and optional backdrop filter.
    ///
    /// Returns the actual clamped tight [`ScissorRect`] allocated for this layer. If the
    /// requested bounds do not intersect the active parent bounds, an empty frame is pushed with
    /// **zero** heap bytes allocated.
    pub fn push_layer(&mut self, desc: LayerDescriptor) -> CompositorResult<ScissorRect> {
        if self.frames.len() >= self.max_depth {
            return Err(CompositorError::LayerStackOverflow {
                max_depth: self.max_depth,
            });
        }

        let parent_bounds = self.active_bounds();
        let tight = desc.bounds.intersect(&parent_bounds);

        self.layers_pushed += 1;
        let new_depth = self.frames.len() + 1;
        if new_depth > self.peak_depth {
            self.peak_depth = new_depth;
        }
        self.naive_full_page_bytes += self.root.byte_len() as u64;

        if tight.is_empty() {
            self.frames.push(ActiveLayerFrame {
                bounds: tight,
                surface: None,
                filtered_backdrop: None,
                opacity: desc.opacity.clamp(0.0, 1.0),
                composite_mode: desc.composite_mode,
                isolation: desc.isolation,
                soft_mask: desc.soft_mask,
                clip_mask: desc.clip_mask,
            });
            return Ok(tight);
        }

        // Compute parent-local coordinates of `tight`.
        let local_x = (tight.x - parent_bounds.x) as i32;
        let local_y = (tight.y - parent_bounds.y) as i32;

        // 1. If a backdrop filter chain is present, snapshot the expanded backdrop region from
        //    the current active parent surface, apply the 16-bit linear-light filter chain, and
        //    crop back to exact tight bounds.
        let mut filtered_backdrop = if let Some(chain) = &desc.backdrop_filter
            && !chain.is_empty()
        {
            let (pad_x, pad_y) = chain.expansion_margin();
            let exp_w = tight.width.saturating_add(pad_x.saturating_mul(2));
            let exp_h = tight.height.saturating_add(pad_y.saturating_mul(2));
            let mut expanded = self.active_surface().extract_subregion(
                local_x - pad_x as i32,
                local_y - pad_y as i32,
                exp_w,
                exp_h,
                true,
            )?;
            chain.apply_in_place(&mut expanded)?;
            let cropped = expanded.extract_subregion(
                pad_x as i32,
                pad_y as i32,
                tight.width,
                tight.height,
                false,
            )?;
            Some(cropped)
        } else {
            None
        };

        // 2. Allocate ONLY the tight-bounds surface from the surface pool.
        let mut layer_surf = self.pool.acquire(tight.width, tight.height)?;
        self.tight_bytes_allocated += layer_surf.byte_len() as u64;

        // 3. For NonIsolated groups, seed `layer_surf` directly with the filtered backdrop (if
        //    present) or the parent backdrop snapshot, so children blend directly against it.
        if desc.isolation == IsolationMode::NonIsolated {
            if let Some(fb) = filtered_backdrop.take() {
                layer_surf.pixels_mut().copy_from_slice(fb.pixels());
                self.pool.release(fb);
            } else {
                let snap = self.active_surface().extract_subregion(
                    local_x,
                    local_y,
                    tight.width,
                    tight.height,
                    false,
                )?;
                layer_surf.pixels_mut().copy_from_slice(snap.pixels());
            }
        }

        self.frames.push(ActiveLayerFrame {
            bounds: tight,
            surface: Some(layer_surf),
            filtered_backdrop,
            opacity: desc.opacity.clamp(0.0, 1.0),
            composite_mode: desc.composite_mode,
            isolation: desc.isolation,
            soft_mask: desc.soft_mask,
            clip_mask: desc.clip_mask,
        });

        Ok(tight)
    }

    /// Pop the active layer, resolving its optional backdrop filter, soft mask, clip mask,
    /// opacity, and blend mode back onto the parent target, then returning the tight buffer
    /// to [`SurfacePool16`].
    pub fn pop_layer(&mut self) -> CompositorResult<()> {
        let Some(frame) = self.frames.pop() else {
            return Err(CompositorError::LayerStackUnderflow);
        };

        let Some(mut layer_surf) = frame.surface else {
            // Empty-bounds frame: nothing to composite.
            return Ok(());
        };

        let parent_bounds = self.active_bounds();
        let rel_x = (frame.bounds.x - parent_bounds.x) as i32;
        let rel_y = (frame.bounds.y - parent_bounds.y) as i32;

        let layer_w = frame.bounds.width;
        let layer_h = frame.bounds.height;

        // Step A: Apply filtered backdrop onto parent (for Isolated / Knockout layers).
        if let Some(mut fb) = frame.filtered_backdrop {
            let parent = self.active_surface_mut();
            let op16 = f32_to_linear16(frame.opacity);
            for ly in 0..layer_h {
                let py = (rel_y + ly as i32) as u32;
                let cy = frame.bounds.y + ly;
                let fb_row = fb.row(ly);
                let dst_row = parent.row_mut(py);
                for lx in 0..layer_w {
                    let px = (rel_x + lx as i32) as usize;
                    let cx = frame.bounds.x + lx;
                    let mut eff = op16;
                    if let Some(sm) = &frame.soft_mask {
                        let m = sm
                            .mask
                            .sample_signed(cx as i32 - sm.offset_x, cy as i32 - sm.offset_y);
                        eff = mul_norm_u16(eff, m);
                    }
                    if let Some(cm) = &frame.clip_mask {
                        let m8 = cm.coverage_at(cx, cy);
                        eff = mul_norm_u16(eff, u16::from(m8) * 257);
                    }
                    if eff > 0 {
                        dst_row[px] = lerp_premul_16(dst_row[px], fb_row[lx as usize], eff);
                    }
                }
            }
            fb.clear();
            self.pool.release(fb);
        }

        // Step B: Composite the layer's own content onto the parent target.
        match frame.isolation {
            IsolationMode::Isolated | IsolationMode::Knockout => {
                // Apply soft mask in layer-local coordinates before compositing.
                if let Some(sm) = &frame.soft_mask {
                    let local_ox = sm.offset_x - frame.bounds.x as i32;
                    let local_oy = sm.offset_y - frame.bounds.y as i32;
                    apply_soft_mask_in_place(&mut layer_surf, &sm.mask, local_ox, local_oy);
                }

                // Apply canvas-space clip mask in layer-local coordinates if present.
                if let Some(cm) = &frame.clip_mask {
                    for ly in 0..layer_h {
                        let cy = frame.bounds.y + ly;
                        let row = layer_surf.row_mut(ly);
                        for (lx, px) in row.iter_mut().enumerate() {
                            let m8 = cm.coverage_at(frame.bounds.x + lx as u32, cy);
                            if m8 < 255 {
                                *px = modulate_premul_16(*px, u16::from(m8) * 257);
                            }
                        }
                    }
                }

                let parent = self.active_surface_mut();
                let parent_full = parent.full_bounds();
                composite_surface_offset_16(
                    parent,
                    &layer_surf,
                    rel_x,
                    rel_y,
                    frame.opacity,
                    frame.composite_mode,
                    parent_full,
                    None,
                    None,
                );
            }
            IsolationMode::NonIsolated => {
                // For a non-isolated group, `layer_surf` already starts from the parent (or
                // filtered) backdrop and holds all blended children; interpolate onto parent by
                // effective group opacity × masks.
                let op16 = f32_to_linear16(frame.opacity);
                let parent = self.active_surface_mut();
                for ly in 0..layer_h {
                    let py = (rel_y + ly as i32) as u32;
                    let cy = frame.bounds.y + ly;
                    let src_row = layer_surf.row(ly);
                    let dst_row = parent.row_mut(py);
                    for lx in 0..layer_w {
                        let px = (rel_x + lx as i32) as usize;
                        let cx = frame.bounds.x + lx;
                        let mut eff = op16;
                        if let Some(sm) = &frame.soft_mask {
                            let m = sm
                                .mask
                                .sample_signed(cx as i32 - sm.offset_x, cy as i32 - sm.offset_y);
                            eff = mul_norm_u16(eff, m);
                        }
                        if let Some(cm) = &frame.clip_mask {
                            let m8 = cm.coverage_at(cx, cy);
                            eff = mul_norm_u16(eff, u16::from(m8) * 257);
                        }
                        if eff > 0 {
                            dst_row[px] = lerp_premul_16(dst_row[px], src_row[lx as usize], eff);
                        }
                    }
                }
            }
        }

        // Return the tight layer surface to the pool for reuse.
        self.pool.release(layer_surf);
        Ok(())
    }

    /// Pop all open layers back onto the root canvas.
    pub fn pop_all(&mut self) -> CompositorResult<()> {
        while !self.frames.is_empty() {
            self.pop_layer()?;
        }
        Ok(())
    }

    /// Consume the stack and return the final root [`LinearSurface16`], failing if layers remain open.
    pub fn into_root_surface(self) -> CompositorResult<LinearSurface16> {
        if !self.frames.is_empty() {
            return Err(CompositorError::UnclosedLayers {
                depth: self.frames.len(),
            });
        }
        Ok(self.root)
    }

    // ========================================================================
    // Canvas-Space Drawing Primitives (Tight-Origin & Knockout Aware)
    // ========================================================================

    /// Draw a single pixel at canvas coordinates `(x, y)` into the active layer.
    pub fn draw_pixel_canvas(&mut self, x: u32, y: u32, src: Rgba16Premul, mode: CompositeMode16) {
        let bounds = self.active_bounds();
        if !bounds.contains_point(x, y) {
            return;
        }
        let lx = x - bounds.x;
        let ly = y - bounds.y;
        let is_knockout = self.is_active_knockout();
        let surf = self.active_surface_mut();
        let row = surf.row_mut(ly);
        let idx = lx as usize;
        if is_knockout {
            // Knockout group: child replaces earlier siblings by compositing against initial
            // group backdrop (transparent for isolated knockout).
            row[idx] = composite_pixel_16(src, Rgba16Premul::TRANSPARENT, u16::MAX, mode);
        } else {
            row[idx] = composite_pixel_16(src, row[idx], u16::MAX, mode);
        }
    }

    /// Fill a canvas-space rectangle into the active layer, automatically translating into tight
    /// local coordinates and honoring [`IsolationMode::Knockout`] semantics.
    pub fn fill_rect_canvas(
        &mut self,
        rect: ScissorRect,
        color: Rgba16Premul,
        mode: CompositeMode16,
    ) {
        let bounds = self.active_bounds();
        let clipped = rect.intersect(&bounds);
        if clipped.is_empty() {
            return;
        }
        let lx = clipped.x - bounds.x;
        let ly0 = clipped.y - bounds.y;
        let ly1 = clipped.bottom() - bounds.y;
        let is_knockout = self.is_active_knockout();
        let surf = self.active_surface_mut();

        if is_knockout {
            // In a knockout group, a solid geometric shape covers 100% of `clipped`, knocking out
            // any prior sibling pixels and compositing `color` directly against the initial backdrop.
            let knocked = composite_pixel_16(color, Rgba16Premul::TRANSPARENT, u16::MAX, mode);
            for y in ly0..ly1 {
                let row = surf.row_mut(y);
                row[lx as usize..(lx + clipped.width) as usize].fill(knocked);
            }
        } else {
            for y in ly0..ly1 {
                let row = surf.row_mut(y);
                composite_span_solid_16(row, lx, clipped.width, color, u16::MAX, mode, None);
            }
        }
    }

    /// Composite a pre-rendered surface `src` at canvas origin `(dst_x, dst_y)` into the active
    /// layer, honoring tight bounds and [`IsolationMode::Knockout`] anti-aliased shape knockouts.
    pub fn draw_surface_canvas(
        &mut self,
        src: &LinearSurface16,
        dst_x: i32,
        dst_y: i32,
        opacity: f32,
        mode: CompositeMode16,
    ) {
        let bounds = self.active_bounds();
        if bounds.is_empty() {
            return;
        }
        let rel_x = dst_x - bounds.x as i32;
        let rel_y = dst_y - bounds.y as i32;
        let is_knockout = self.is_active_knockout();
        let surf = self.active_surface_mut();

        if !is_knockout {
            let full = surf.full_bounds();
            composite_surface_offset_16(surf, src, rel_x, rel_y, opacity, mode, full, None, None);
            return;
        }

        // Knockout surface compositing: `src.a` represents the child's geometric shape coverage,
        // while `opacity` modulates its paint opacity. Each pixel blends between prior siblings
        // and the knocked-out child result proportionally to shape `src.a`.
        let op16 = f32_to_linear16(opacity);
        let x0 = i64::from(rel_x).max(0);
        let y0 = i64::from(rel_y).max(0);
        let x1 = (i64::from(rel_x) + i64::from(src.width())).min(i64::from(surf.width()));
        let y1 = (i64::from(rel_y) + i64::from(src.height())).min(i64::from(surf.height()));
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        for dy in y0..y1 {
            let sy = (dy - i64::from(rel_y)) as u32;
            let src_row = src.row(sy);
            let dst_row = surf.row_mut(dy as u32);
            for dx in x0..x1 {
                let sx = (dx - i64::from(rel_x)) as usize;
                let sp = src_row[sx];
                if sp.a == 0 {
                    continue;
                }
                let shape_cov = sp.a;
                let knocked = composite_pixel_16(sp, Rgba16Premul::TRANSPARENT, op16, mode);
                let dxi = dx as usize;
                dst_row[dxi] = lerp_premul_16(dst_row[dxi], knocked, shape_cov);
            }
        }
    }

    /// Convenience helper: composite a solid-color child shape with explicit geometric `shape_mask`
    /// inside a knockout (or normal) layer, matching PDF 1.7 Section 11.4.6 exact shape/opacity separation.
    pub fn draw_masked_solid_canvas(
        &mut self,
        color: Rgba16Premul,
        shape_mask: &SoftMask16,
        mask_offset_x: i32,
        mask_offset_y: i32,
        mode: CompositeMode16,
    ) {
        let bounds = self.active_bounds();
        if bounds.is_empty() {
            return;
        }
        let is_knockout = self.is_active_knockout();
        let surf = self.active_surface_mut();
        let knocked_color = composite_pixel_16(color, Rgba16Premul::TRANSPARENT, u16::MAX, mode);

        for ly in 0..bounds.height {
            let cy = bounds.y + ly;
            let my = cy as i32 - mask_offset_y;
            if my < 0 || my >= shape_mask.height() as i32 {
                continue;
            }
            let row = surf.row_mut(ly);
            for (lx, dst) in row.iter_mut().enumerate() {
                let cx = bounds.x + lx as u32;
                let mx = cx as i32 - mask_offset_x;
                let shape_cov = shape_mask.sample_signed(mx, my);
                if shape_cov == 0 {
                    continue;
                }
                if is_knockout {
                    *dst = lerp_premul_16(*dst, knocked_color, shape_cov);
                } else {
                    *dst = composite_pixel_16(color, *dst, shape_cov, mode);
                }
            }
        }
    }
}

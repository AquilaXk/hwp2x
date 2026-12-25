//! Spatial blur, convolution, offset, shadow, and glow primitives.
//!
//! Implements:
//! - Exact separable 1D Gaussian blur (`feGaussianBlur`) with energy-conserving normalized kernels.
//! - 3-pass `O(1)`-per-pixel sliding-sum box blur approximation (Peter Kovesi variance-matched box
//!   widths + W3C SVG `feGaussianBlur` spec width helper), automatically selected for `sigma > 4px`.
//! - Dual-Kawase fast multi-level pyramid blur (5-tap downsample / 8-tap upsample).
//! - General `N×M` `feConvolveMatrix` with `Duplicate`, `Wrap`, `None`, and `Mirror` edge modes,
//!   `preserve_alpha`, custom divisor/bias/target, and built-in Sobel, Scharr, Prewitt, Laplacian,
//!   Emboss, Sharpen, and Ridge kernels.
//! - Photographic Unsharp Mask with threshold gating.
//! - `feOffset` (integer & subpixel bilinear), SVG `feDropShadow`, DrawingML inner shadow,
//!   outer glow, and soft-edge feathering.

use std::f32::consts::PI;

use super::{
    AlphaMode, FilterError, FilterResult, RgbaImageBuf, clamp_u8_255, clamp_u8_unit,
    premultiply_pixel,
};

/// Boundary sampling policy for spatial filter primitives (SVG `edgeMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EdgeMode {
    /// Clamp out-of-bounds coordinates to the nearest border pixel (SVG `duplicate`).
    #[default]
    Duplicate,
    /// Wrap out-of-bounds coordinates modulo image dimension (SVG `wrap`).
    Wrap,
    /// Treat out-of-bounds pixels as transparent black `[0, 0, 0, 0]` (SVG `none`).
    None,
    /// Reflect out-of-bounds coordinates symmetrically across the image border.
    Mirror,
}

/// Resolve a signed pixel coordinate `coord` along an axis of length `len > 0` according to `mode`.
///
/// Returns `None` only when `mode == EdgeMode::None` and `coord` is outside `[0, len)`.
#[inline]
pub fn resolve_coord(coord: i32, len: i32, mode: EdgeMode) -> Option<usize> {
    if len <= 0 {
        return None;
    }
    if coord >= 0 && coord < len {
        return Some(coord as usize);
    }
    match mode {
        EdgeMode::Duplicate => Some(coord.clamp(0, len - 1) as usize),
        EdgeMode::Wrap => Some(coord.rem_euclid(len) as usize),
        EdgeMode::None => None,
        EdgeMode::Mirror => {
            if len == 1 {
                return Some(0);
            }
            let period = 2 * (len - 1);
            let m = coord.rem_euclid(period);
            let reflected = if m < len { m } else { period - m };
            Some(reflected as usize)
        }
    }
}

/// Algorithm selection policy for [`gaussian_blur`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GaussianBlurMethod {
    /// Automatically choose exact 1D Gaussian kernel for `sigma <= 4.0` and 3-pass `O(1)`
    /// sliding-sum box blur for `sigma > 4.0`.
    #[default]
    Auto,
    /// Always evaluate exact separable 1D Gaussian convolution.
    ExactKernel,
    /// Always evaluate 3-pass `O(1)` sliding-sum box blur approximation.
    ThreePassBox,
}

/// Parameters for `feGaussianBlur`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GaussianBlurParams {
    pub sigma_x: f32,
    pub sigma_y: f32,
    pub edge_mode: EdgeMode,
    pub method: GaussianBlurMethod,
}

impl Default for GaussianBlurParams {
    fn default() -> Self {
        Self {
            sigma_x: 1.0,
            sigma_y: 1.0,
            edge_mode: EdgeMode::Duplicate,
            method: GaussianBlurMethod::Auto,
        }
    }
}

impl GaussianBlurParams {
    /// Construct an isotropic Gaussian blur (`sigma_x == sigma_y == sigma`).
    #[inline]
    pub const fn uniform(sigma: f32) -> Self {
        Self {
            sigma_x: sigma,
            sigma_y: sigma,
            edge_mode: EdgeMode::Duplicate,
            method: GaussianBlurMethod::Auto,
        }
    }

    /// Construct an anisotropic Gaussian blur with independent `sigma_x` and `sigma_y`.
    #[inline]
    pub const fn new(sigma_x: f32, sigma_y: f32) -> Self {
        Self {
            sigma_x,
            sigma_y,
            edge_mode: EdgeMode::Duplicate,
            method: GaussianBlurMethod::Auto,
        }
    }

    /// Override the boundary [`EdgeMode`].
    #[inline]
    pub const fn with_edge_mode(mut self, edge_mode: EdgeMode) -> Self {
        self.edge_mode = edge_mode;
        self
    }

    /// Override the [`GaussianBlurMethod`].
    #[inline]
    pub const fn with_method(mut self, method: GaussianBlurMethod) -> Self {
        self.method = method;
        self
    }
}

/// Threshold above which [`GaussianBlurMethod::Auto`] switches to the 3-pass `O(1)` box blur.
pub const AUTO_BOX_BLUR_SIGMA_THRESHOLD: f32 = 4.0;

/// Build an exact normalized 1D Gaussian kernel of length `2 * radius + 1` where
/// `radius = ceil(3.0 * sigma).clamp(1, 256)`.
///
/// The returned weights are strictly positive, symmetric, and sum to `1.0`.
pub fn build_gaussian_kernel_1d(sigma: f32) -> Vec<f32> {
    if !sigma.is_finite() || sigma <= 1e-4 {
        return vec![1.0];
    }
    let radius = (sigma * 3.0).ceil().clamp(1.0, 256.0) as usize;
    let len = radius * 2 + 1;
    let mut kernel = vec![0.0_f32; len];
    let inv_two_sigma_sq = 0.5 / (f64::from(sigma) * f64::from(sigma));
    let mut sum = 0.0_f64;

    for i in 0..=radius {
        let d = i as f64;
        let w = (-d * d * inv_two_sigma_sq).exp();
        kernel[radius + i] = w as f32;
        kernel[radius - i] = w as f32;
        sum += if i == 0 { w } else { 2.0 * w };
    }

    if sum > 0.0 {
        let inv_sum = (1.0 / sum) as f32;
        for w in &mut kernel {
            *w *= inv_sum;
        }
    } else {
        kernel[radius] = 1.0;
    }
    kernel
}

/// Compute exact W3C SVG 1.1 Section 15.17 box width `d = floor(s * 3 * sqrt(2*pi) / 4 + 0.5)`.
pub fn svg_box_width_for_sigma(sigma: f32) -> usize {
    if !sigma.is_finite() || sigma <= 0.0 {
        return 1;
    }
    let factor = 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0;
    let d = (f64::from(sigma) * factor + 0.5).floor();
    (d.max(1.0) as usize).min(1025)
}

/// Compute `passes` odd box widths whose iterated convolution matches Gaussian variance `sigma^2`
/// (Peter Kovesi, *Fast Almost-Gaussian Filtering*, DICTA 2010).
///
/// For `passes == 3`, each returned width is an odd integer `>= 1`, so each pass has an exact
/// symmetric integer radius `r = (w - 1) / 2` with zero phase shift.
pub fn boxes_for_gauss(sigma: f32, passes: usize) -> Vec<usize> {
    let n_passes = passes.max(1);
    if !sigma.is_finite() || sigma <= 1e-4 {
        return vec![1; n_passes];
    }
    let n = n_passes as f64;
    let s = f64::from(sigma);
    let w_ideal = ((12.0 * s * s / n) + 1.0).sqrt();
    let mut wl = w_ideal.floor() as usize;
    if wl.is_multiple_of(2) {
        wl = wl.saturating_sub(1);
    }
    let wl = wl.max(1);
    let wu = wl + 2;

    let wl_f = wl as f64;
    let m_ideal = (12.0 * s * s - n * wl_f * wl_f - 4.0 * n * wl_f - 3.0 * n) / (-4.0 * wl_f - 4.0);
    let m = m_ideal.round().clamp(0.0, n) as usize;

    let mut sizes = Vec::with_capacity(n_passes);
    for i in 0..n_passes {
        sizes.push(if i < m { wl } else { wu });
    }
    sizes
}

/// Convert a premultiplied [`RgbaImageBuf`] into a flat `Vec<[f32; 4]>` plane in `[0.0, 255.0]`.
fn to_premul_plane(src: &RgbaImageBuf) -> Vec<[f32; 4]> {
    let pm = src.to_premultiplied();
    let mut plane = Vec::with_capacity(pm.pixel_count());
    for px in pm.data.as_chunks::<4>().0 {
        plane.push([
            f32::from(px[0]),
            f32::from(px[1]),
            f32::from(px[2]),
            f32::from(px[3]),
        ]);
    }
    plane
}

/// Pack a premultiplied `[0.0, 255.0]` float plane back into an [`RgbaImageBuf`] in `target_mode`.
fn from_premul_plane(
    width: u32,
    height: u32,
    plane: &[[f32; 4]],
    target_mode: AlphaMode,
) -> RgbaImageBuf {
    let mut data = Vec::with_capacity(plane.len() * 4);
    for p in plane {
        let a = clamp_u8_255(p[3]);
        // Maintain premultiplied invariant `c <= a`.
        let r = clamp_u8_255(p[0]).min(a);
        let g = clamp_u8_255(p[1]).min(a);
        let b = clamp_u8_255(p[2]).min(a);
        data.push(r);
        data.push(g);
        data.push(b);
        data.push(a);
    }
    let mut out = RgbaImageBuf {
        width,
        height,
        data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(target_mode);
    out
}

/// Apply an exact 1D horizontal convolution with `kernel` (odd length `2*r + 1`).
fn convolve_1d_horizontal(
    src: &[[f32; 4]],
    dst: &mut [[f32; 4]],
    width: usize,
    height: usize,
    kernel: &[f32],
    edge: EdgeMode,
) {
    let radius = (kernel.len() / 2) as i32;
    let w_i32 = width as i32;

    for y in 0..height {
        let row_off = y * width;
        for x in 0..width {
            let x_i32 = x as i32;
            let mut acc = [0.0_f32; 4];
            for (k_idx, &weight) in kernel.iter().enumerate() {
                let offset = k_idx as i32 - radius;
                if let Some(sx) = resolve_coord(x_i32 + offset, w_i32, edge) {
                    let p = src[row_off + sx];
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                    acc[3] += p[3] * weight;
                }
            }
            dst[row_off + x] = acc;
        }
    }
}

/// Apply an exact 1D vertical convolution with `kernel` (odd length `2*r + 1`).
fn convolve_1d_vertical(
    src: &[[f32; 4]],
    dst: &mut [[f32; 4]],
    width: usize,
    height: usize,
    kernel: &[f32],
    edge: EdgeMode,
) {
    let radius = (kernel.len() / 2) as i32;
    let h_i32 = height as i32;

    for y in 0..height {
        let y_i32 = y as i32;
        let dst_row = y * width;
        // Zero destination row then accumulate weighted source rows for cache locality.
        for p in &mut dst[dst_row..dst_row + width] {
            *p = [0.0; 4];
        }
        for (k_idx, &weight) in kernel.iter().enumerate() {
            let offset = k_idx as i32 - radius;
            if let Some(sy) = resolve_coord(y_i32 + offset, h_i32, edge) {
                let src_row = sy * width;
                for (dp, sp) in dst[dst_row..dst_row + width]
                    .iter_mut()
                    .zip(&src[src_row..src_row + width])
                {
                    dp[0] += sp[0] * weight;
                    dp[1] += sp[1] * weight;
                    dp[2] += sp[2] * weight;
                    dp[3] += sp[3] * weight;
                }
            }
        }
    }
}

/// `O(1)`-per-pixel horizontal sliding-sum box blur of odd width `2 * radius + 1`.
fn box_blur_horizontal_o1(
    src: &[[f32; 4]],
    dst: &mut [[f32; 4]],
    width: usize,
    height: usize,
    radius: usize,
    edge: EdgeMode,
) {
    if radius == 0 || width == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let w_i32 = width as i32;
    let r_i32 = radius as i32;
    let inv_win = 1.0_f64 / (2 * radius + 1) as f64;

    for y in 0..height {
        let row_off = y * width;
        let mut sum = [0.0_f64; 4];
        for k in -r_i32..=r_i32 {
            if let Some(sx) = resolve_coord(k, w_i32, edge) {
                let p = src[row_off + sx];
                sum[0] += f64::from(p[0]);
                sum[1] += f64::from(p[1]);
                sum[2] += f64::from(p[2]);
                sum[3] += f64::from(p[3]);
            }
        }

        for x in 0..width {
            dst[row_off + x] = [
                (sum[0] * inv_win) as f32,
                (sum[1] * inv_win) as f32,
                (sum[2] * inv_win) as f32,
                (sum[3] * inv_win) as f32,
            ];

            let leave_x = x as i32 - r_i32;
            let enter_x = x as i32 + r_i32 + 1;
            if let Some(sx) = resolve_coord(leave_x, w_i32, edge) {
                let p = src[row_off + sx];
                sum[0] -= f64::from(p[0]);
                sum[1] -= f64::from(p[1]);
                sum[2] -= f64::from(p[2]);
                sum[3] -= f64::from(p[3]);
            }
            if let Some(sx) = resolve_coord(enter_x, w_i32, edge) {
                let p = src[row_off + sx];
                sum[0] += f64::from(p[0]);
                sum[1] += f64::from(p[1]);
                sum[2] += f64::from(p[2]);
                sum[3] += f64::from(p[3]);
            }
        }
    }
}

/// `O(1)`-per-pixel vertical sliding-sum box blur of odd width `2 * radius + 1`.
fn box_blur_vertical_o1(
    src: &[[f32; 4]],
    dst: &mut [[f32; 4]],
    width: usize,
    height: usize,
    radius: usize,
    edge: EdgeMode,
) {
    if radius == 0 || height == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let h_i32 = height as i32;
    let r_i32 = radius as i32;
    let inv_win = 1.0_f64 / (2 * radius + 1) as f64;

    // Maintain a running column sum vector across `width` so we stream row-by-row in cache order.
    let mut col_sums = vec![[0.0_f64; 4]; width];
    for k in -r_i32..=r_i32 {
        if let Some(sy) = resolve_coord(k, h_i32, edge) {
            let src_row = sy * width;
            for (acc, p) in col_sums.iter_mut().zip(&src[src_row..src_row + width]) {
                acc[0] += f64::from(p[0]);
                acc[1] += f64::from(p[1]);
                acc[2] += f64::from(p[2]);
                acc[3] += f64::from(p[3]);
            }
        }
    }

    for y in 0..height {
        let dst_row = y * width;
        for (dp, s) in dst[dst_row..dst_row + width].iter_mut().zip(&col_sums) {
            *dp = [
                (s[0] * inv_win) as f32,
                (s[1] * inv_win) as f32,
                (s[2] * inv_win) as f32,
                (s[3] * inv_win) as f32,
            ];
        }

        let leave_y = y as i32 - r_i32;
        let enter_y = y as i32 + r_i32 + 1;
        if let Some(sy) = resolve_coord(leave_y, h_i32, edge) {
            let src_row = sy * width;
            for (acc, p) in col_sums.iter_mut().zip(&src[src_row..src_row + width]) {
                acc[0] -= f64::from(p[0]);
                acc[1] -= f64::from(p[1]);
                acc[2] -= f64::from(p[2]);
                acc[3] -= f64::from(p[3]);
            }
        }
        if let Some(sy) = resolve_coord(enter_y, h_i32, edge) {
            let src_row = sy * width;
            for (acc, p) in col_sums.iter_mut().zip(&src[src_row..src_row + width]) {
                acc[0] += f64::from(p[0]);
                acc[1] += f64::from(p[1]);
                acc[2] += f64::from(p[2]);
                acc[3] += f64::from(p[3]);
            }
        }
    }
}

/// Apply an exact separable 1D Gaussian blur in premultiplied space.
pub fn gaussian_blur_exact(
    src: &RgbaImageBuf,
    sigma_x: f32,
    sigma_y: f32,
    edge: EdgeMode,
) -> RgbaImageBuf {
    let sx = if sigma_x.is_finite() && sigma_x > 1e-4 {
        sigma_x
    } else {
        0.0
    };
    let sy = if sigma_y.is_finite() && sigma_y > 1e-4 {
        sigma_y
    } else {
        0.0
    };
    if sx == 0.0 && sy == 0.0 {
        return src.clone();
    }

    let w = src.width as usize;
    let h = src.height as usize;
    let mut a = to_premul_plane(src);
    let mut b = vec![[0.0_f32; 4]; w * h];

    if sx > 0.0 {
        let kx = build_gaussian_kernel_1d(sx);
        convolve_1d_horizontal(&a, &mut b, w, h, &kx, edge);
        std::mem::swap(&mut a, &mut b);
    }
    if sy > 0.0 {
        let ky = build_gaussian_kernel_1d(sy);
        convolve_1d_vertical(&a, &mut b, w, h, &ky, edge);
        std::mem::swap(&mut a, &mut b);
    }

    from_premul_plane(src.width, src.height, &a, src.alpha_mode)
}

/// Apply a 3-pass `O(1)`-per-pixel sliding-sum box blur approximating a Gaussian of `(sigma_x, sigma_y)`.
pub fn gaussian_blur_box_3pass(
    src: &RgbaImageBuf,
    sigma_x: f32,
    sigma_y: f32,
    edge: EdgeMode,
) -> RgbaImageBuf {
    let sx = if sigma_x.is_finite() && sigma_x > 1e-4 {
        sigma_x
    } else {
        0.0
    };
    let sy = if sigma_y.is_finite() && sigma_y > 1e-4 {
        sigma_y
    } else {
        0.0
    };
    if sx == 0.0 && sy == 0.0 {
        return src.clone();
    }

    let w = src.width as usize;
    let h = src.height as usize;
    let mut a = to_premul_plane(src);
    let mut b = vec![[0.0_f32; 4]; w * h];

    if sx > 0.0 {
        for box_w in boxes_for_gauss(sx, 3) {
            let r = box_w / 2;
            if r > 0 {
                box_blur_horizontal_o1(&a, &mut b, w, h, r, edge);
                std::mem::swap(&mut a, &mut b);
            }
        }
    }
    if sy > 0.0 {
        for box_w in boxes_for_gauss(sy, 3) {
            let r = box_w / 2;
            if r > 0 {
                box_blur_vertical_o1(&a, &mut b, w, h, r, edge);
                std::mem::swap(&mut a, &mut b);
            }
        }
    }

    from_premul_plane(src.width, src.height, &a, src.alpha_mode)
}

/// Apply `feGaussianBlur` according to [`GaussianBlurParams`].
///
/// With [`GaussianBlurMethod::Auto`], each axis independently uses the exact 1D Gaussian kernel
/// when `sigma <= 4.0` and switches to the 3-pass `O(1)` sliding-sum box blur when `sigma > 4.0`.
pub fn gaussian_blur(src: &RgbaImageBuf, params: &GaussianBlurParams) -> RgbaImageBuf {
    let sx = if params.sigma_x.is_finite() && params.sigma_x > 1e-4 {
        params.sigma_x
    } else {
        0.0
    };
    let sy = if params.sigma_y.is_finite() && params.sigma_y > 1e-4 {
        params.sigma_y
    } else {
        0.0
    };
    if sx == 0.0 && sy == 0.0 {
        return src.clone();
    }

    let w = src.width as usize;
    let h = src.height as usize;
    let mut a = to_premul_plane(src);
    let mut b = vec![[0.0_f32; 4]; w * h];

    let use_box_x = match params.method {
        GaussianBlurMethod::Auto => sx > AUTO_BOX_BLUR_SIGMA_THRESHOLD,
        GaussianBlurMethod::ExactKernel => false,
        GaussianBlurMethod::ThreePassBox => true,
    };
    let use_box_y = match params.method {
        GaussianBlurMethod::Auto => sy > AUTO_BOX_BLUR_SIGMA_THRESHOLD,
        GaussianBlurMethod::ExactKernel => false,
        GaussianBlurMethod::ThreePassBox => true,
    };

    if sx > 0.0 {
        if use_box_x {
            for box_w in boxes_for_gauss(sx, 3) {
                let r = box_w / 2;
                if r > 0 {
                    box_blur_horizontal_o1(&a, &mut b, w, h, r, params.edge_mode);
                    std::mem::swap(&mut a, &mut b);
                }
            }
        } else {
            let kx = build_gaussian_kernel_1d(sx);
            convolve_1d_horizontal(&a, &mut b, w, h, &kx, params.edge_mode);
            std::mem::swap(&mut a, &mut b);
        }
    }

    if sy > 0.0 {
        if use_box_y {
            for box_w in boxes_for_gauss(sy, 3) {
                let r = box_w / 2;
                if r > 0 {
                    box_blur_vertical_o1(&a, &mut b, w, h, r, params.edge_mode);
                    std::mem::swap(&mut a, &mut b);
                }
            }
        } else {
            let ky = build_gaussian_kernel_1d(sy);
            convolve_1d_vertical(&a, &mut b, w, h, &ky, params.edge_mode);
            std::mem::swap(&mut a, &mut b);
        }
    }

    from_premul_plane(src.width, src.height, &a, src.alpha_mode)
}

/// Parameters for Dual-Kawase fast pyramid blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DualKawaseParams {
    /// Number of downsample/upsample pyramid octaves (`1..=8`).
    pub iterations: u32,
    /// Subpixel tap offset in source texels (typically `0.5..=3.0`).
    pub offset: f32,
    /// Boundary sampling mode.
    pub edge_mode: EdgeMode,
}

impl Default for DualKawaseParams {
    fn default() -> Self {
        Self {
            iterations: 3,
            offset: 1.0,
            edge_mode: EdgeMode::Duplicate,
        }
    }
}

impl DualKawaseParams {
    /// Construct Dual-Kawase blur parameters with `iterations` pyramid levels and `offset` texels.
    #[inline]
    pub const fn new(iterations: u32, offset: f32) -> Self {
        Self {
            iterations,
            offset,
            edge_mode: EdgeMode::Duplicate,
        }
    }
}

/// Bilinearly sample an `[f32; 4]` float plane at pixel-center coordinates `(x, y)`.
#[inline]
fn sample_plane_bilinear(
    plane: &[[f32; 4]],
    width: usize,
    height: usize,
    x: f32,
    y: f32,
    edge: EdgeMode,
) -> [f32; 4] {
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let w_i32 = width as i32;
    let h_i32 = height as i32;

    let tap = |tx: i32, ty: i32| -> [f32; 4] {
        match (
            resolve_coord(tx, w_i32, edge),
            resolve_coord(ty, h_i32, edge),
        ) {
            (Some(rx), Some(ry)) => plane[ry * width + rx],
            _ => [0.0; 4],
        }
    };

    let p00 = tap(x0, y0);
    let p10 = tap(x0 + 1, y0);
    let p01 = tap(x0, y0 + 1);
    let p11 = tap(x0 + 1, y0 + 1);

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    [
        p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11,
        p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11,
        p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11,
        p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11,
    ]
}

/// Dual-Kawase 5-tap bilinear downsample pass (`(4*center + 4*diagonals) / 8`).
fn kawase_downsample(
    src: &[[f32; 4]],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    offset: f32,
    edge: EdgeMode,
) -> Vec<[f32; 4]> {
    let mut dst = vec![[0.0_f32; 4]; dst_w * dst_h];
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;
    let dx_off = offset * 0.5 * scale_x;
    let dy_off = offset * 0.5 * scale_y;

    for dy in 0..dst_h {
        let sy = (dy as f32 + 0.5) * scale_y - 0.5;
        let row_off = dy * dst_w;
        for dx in 0..dst_w {
            let sx = (dx as f32 + 0.5) * scale_x - 0.5;
            let c = sample_plane_bilinear(src, src_w, src_h, sx, sy, edge);
            let tl = sample_plane_bilinear(src, src_w, src_h, sx - dx_off, sy - dy_off, edge);
            let tr = sample_plane_bilinear(src, src_w, src_h, sx + dx_off, sy - dy_off, edge);
            let bl = sample_plane_bilinear(src, src_w, src_h, sx - dx_off, sy + dy_off, edge);
            let br = sample_plane_bilinear(src, src_w, src_h, sx + dx_off, sy + dy_off, edge);

            dst[row_off + dx] = [
                (c[0] * 4.0 + tl[0] + tr[0] + bl[0] + br[0]) * 0.125,
                (c[1] * 4.0 + tl[1] + tr[1] + bl[1] + br[1]) * 0.125,
                (c[2] * 4.0 + tl[2] + tr[2] + bl[2] + br[2]) * 0.125,
                (c[3] * 4.0 + tl[3] + tr[3] + bl[3] + br[3]) * 0.125,
            ];
        }
    }
    dst
}

/// Dual-Kawase 8-tap bilinear upsample pass (`(cardinals + 2*diagonals) / 12`).
fn kawase_upsample(
    src: &[[f32; 4]],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    offset: f32,
    edge: EdgeMode,
) -> Vec<[f32; 4]> {
    let mut dst = vec![[0.0_f32; 4]; dst_w * dst_h];
    let scale_x = src_w as f32 / dst_w as f32;
    let scale_y = src_h as f32 / dst_h as f32;
    let ox = offset * scale_x;
    let oy = offset * scale_y;
    let inv12 = 1.0_f32 / 12.0;

    for dy in 0..dst_h {
        let sy = (dy as f32 + 0.5) * scale_y - 0.5;
        let row_off = dy * dst_w;
        for dx in 0..dst_w {
            let sx = (dx as f32 + 0.5) * scale_x - 0.5;
            let l = sample_plane_bilinear(src, src_w, src_h, sx - 2.0 * ox, sy, edge);
            let r = sample_plane_bilinear(src, src_w, src_h, sx + 2.0 * ox, sy, edge);
            let t = sample_plane_bilinear(src, src_w, src_h, sx, sy - 2.0 * oy, edge);
            let b = sample_plane_bilinear(src, src_w, src_h, sx, sy + 2.0 * oy, edge);

            let tl = sample_plane_bilinear(src, src_w, src_h, sx - ox, sy - oy, edge);
            let tr = sample_plane_bilinear(src, src_w, src_h, sx + ox, sy - oy, edge);
            let bl = sample_plane_bilinear(src, src_w, src_h, sx - ox, sy + oy, edge);
            let br = sample_plane_bilinear(src, src_w, src_h, sx + ox, sy + oy, edge);

            dst[row_off + dx] = [
                (l[0] + r[0] + t[0] + b[0] + 2.0 * (tl[0] + tr[0] + bl[0] + br[0])) * inv12,
                (l[1] + r[1] + t[1] + b[1] + 2.0 * (tl[1] + tr[1] + bl[1] + br[1])) * inv12,
                (l[2] + r[2] + t[2] + b[2] + 2.0 * (tl[2] + tr[2] + bl[2] + br[2])) * inv12,
                (l[3] + r[3] + t[3] + b[3] + 2.0 * (tl[3] + tr[3] + bl[3] + br[3])) * inv12,
            ];
        }
    }
    dst
}

/// Apply Dual-Kawase pyramid blur (fast multi-scale blur ideal for wide glows and backdrop blur).
pub fn dual_kawase_blur(src: &RgbaImageBuf, params: &DualKawaseParams) -> RgbaImageBuf {
    let iters = params.iterations.clamp(0, 8) as usize;
    if iters == 0 {
        return src.clone();
    }
    let offset = if params.offset.is_finite() {
        params.offset.clamp(0.0, 16.0)
    } else {
        1.0
    };

    let mut dims = Vec::with_capacity(iters + 1);
    let mut cur_w = src.width as usize;
    let mut cur_h = src.height as usize;
    dims.push((cur_w, cur_h));

    let mut cur_plane = to_premul_plane(src);
    for _ in 0..iters {
        let next_w = (cur_w / 2).max(1);
        let next_h = (cur_h / 2).max(1);
        cur_plane = kawase_downsample(
            &cur_plane,
            cur_w,
            cur_h,
            next_w,
            next_h,
            offset,
            params.edge_mode,
        );
        cur_w = next_w;
        cur_h = next_h;
        dims.push((cur_w, cur_h));
    }

    for level in (0..iters).rev() {
        let (dst_w, dst_h) = dims[level];
        cur_plane = kawase_upsample(
            &cur_plane,
            cur_w,
            cur_h,
            dst_w,
            dst_h,
            offset,
            params.edge_mode,
        );
        cur_w = dst_w;
        cur_h = dst_h;
    }

    from_premul_plane(src.width, src.height, &cur_plane, src.alpha_mode)
}

/// Parameters for general `N×M` spatial convolution (`feConvolveMatrix`).
#[derive(Debug, Clone, PartialEq)]
pub struct ConvolveMatrixParams {
    /// Kernel width (`orderX >= 1`).
    pub order_x: usize,
    /// Kernel height (`orderY >= 1`).
    pub order_y: usize,
    /// Row-major kernel weights (`len == order_x * order_y`).
    pub kernel: Vec<f32>,
    /// Optional normalization divisor (SVG default: sum of kernel weights, or `1.0` if sum == 0).
    pub divisor: Option<f32>,
    /// Bias added to every convolved channel in `[0.0, 1.0]` normalized space (SVG `bias`).
    pub bias: f32,
    /// Horizontal kernel anchor index (`0..order_x`, SVG default `floor(order_x / 2)`).
    pub target_x: usize,
    /// Vertical kernel anchor index (`0..order_y`, SVG default `floor(order_y / 2)`).
    pub target_y: usize,
    /// Boundary handling mode.
    pub edge_mode: EdgeMode,
    /// If `true`, convolve only straight RGB channels and preserve original alpha unchanged.
    /// If `false`, convolve all four premultiplied RGBA channels (SVG default).
    pub preserve_alpha: bool,
}

impl ConvolveMatrixParams {
    /// Construct a convolution configuration with SVG defaults for `divisor`, `bias`, and `target`.
    pub fn new(order_x: usize, order_y: usize, kernel: Vec<f32>) -> Self {
        Self {
            order_x,
            order_y,
            kernel,
            divisor: None,
            bias: 0.0,
            target_x: order_x / 2,
            target_y: order_y / 2,
            edge_mode: EdgeMode::Duplicate,
            preserve_alpha: false,
        }
    }

    /// Set an explicit non-zero divisor.
    pub const fn with_divisor(mut self, divisor: f32) -> Self {
        self.divisor = Some(divisor);
        self
    }

    /// Set normalized channel bias (`0.5` is common for emboss/edge visualizations).
    pub const fn with_bias(mut self, bias: f32) -> Self {
        self.bias = bias;
        self
    }

    /// Set the boundary [`EdgeMode`].
    pub const fn with_edge_mode(mut self, edge_mode: EdgeMode) -> Self {
        self.edge_mode = edge_mode;
        self
    }

    /// Toggle SVG `preserveAlpha`.
    pub const fn with_preserve_alpha(mut self, preserve: bool) -> Self {
        self.preserve_alpha = preserve;
        self
    }

    /// Set explicit kernel anchor `(target_x, target_y)`.
    pub const fn with_target(mut self, target_x: usize, target_y: usize) -> Self {
        self.target_x = target_x;
        self.target_y = target_y;
        self
    }

    /// 3×3 identity kernel.
    pub fn identity() -> Self {
        Self::new(3, 3, vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0])
    }

    /// 3×3 horizontal Sobel derivative kernel `Gx` (`[-1 0 1; -2 0 2; -1 0 1]`).
    pub fn sobel_x() -> Self {
        Self::new(3, 3, vec![-1.0, 0.0, 1.0, -2.0, 0.0, 2.0, -1.0, 0.0, 1.0])
            .with_divisor(1.0)
            .with_preserve_alpha(true)
    }

    /// 3×3 vertical Sobel derivative kernel `Gy` (`[-1 -2 -1; 0 0 0; 1 2 1]`).
    pub fn sobel_y() -> Self {
        Self::new(3, 3, vec![-1.0, -2.0, -1.0, 0.0, 0.0, 0.0, 1.0, 2.0, 1.0])
            .with_divisor(1.0)
            .with_preserve_alpha(true)
    }

    /// 3×3 horizontal Scharr rotationally accurate gradient kernel.
    pub fn scharr_x() -> Self {
        Self::new(3, 3, vec![-3.0, 0.0, 3.0, -10.0, 0.0, 10.0, -3.0, 0.0, 3.0])
            .with_divisor(16.0)
            .with_preserve_alpha(true)
    }

    /// 3×3 vertical Scharr rotationally accurate gradient kernel.
    pub fn scharr_y() -> Self {
        Self::new(3, 3, vec![-3.0, -10.0, -3.0, 0.0, 0.0, 0.0, 3.0, 10.0, 3.0])
            .with_divisor(16.0)
            .with_preserve_alpha(true)
    }

    /// 3×3 horizontal Prewitt gradient kernel.
    pub fn prewitt_x() -> Self {
        Self::new(3, 3, vec![-1.0, 0.0, 1.0, -1.0, 0.0, 1.0, -1.0, 0.0, 1.0])
            .with_divisor(1.0)
            .with_preserve_alpha(true)
    }

    /// 3×3 vertical Prewitt gradient kernel.
    pub fn prewitt_y() -> Self {
        Self::new(3, 3, vec![-1.0, -1.0, -1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0])
            .with_divisor(1.0)
            .with_preserve_alpha(true)
    }

    /// 4-connected discrete Laplacian edge detector (`[0 -1 0; -1 4 -1; 0 -1 0]`).
    pub fn laplacian_4() -> Self {
        Self::new(3, 3, vec![0.0, -1.0, 0.0, -1.0, 4.0, -1.0, 0.0, -1.0, 0.0])
            .with_divisor(1.0)
            .with_preserve_alpha(true)
    }

    /// 8-connected discrete Laplacian edge detector (`[-1 -1 -1; -1 8 -1; -1 -1 -1]`).
    pub fn laplacian_8() -> Self {
        Self::new(
            3,
            3,
            vec![-1.0, -1.0, -1.0, -1.0, 8.0, -1.0, -1.0, -1.0, -1.0],
        )
        .with_divisor(1.0)
        .with_preserve_alpha(true)
    }

    /// 3×3 Laplacian sharpen kernel (`identity + strength * laplacian_4`, sum == 1.0).
    pub fn laplacian_sharpen(strength: f32) -> Self {
        let s = if strength.is_finite() {
            strength.max(0.0)
        } else {
            1.0
        };
        Self::new(
            3,
            3,
            vec![0.0, -s, 0.0, -s, 1.0 + 4.0 * s, -s, 0.0, -s, 0.0],
        )
        .with_divisor(1.0)
        .with_preserve_alpha(true)
    }

    /// 3×3 directional emboss filter with bias `0.5` centered on mid-gray.
    pub fn emboss(angle_deg: f32, strength: f32) -> Self {
        let rad = angle_deg.to_radians();
        let dx = rad.cos();
        let dy = rad.sin();
        let s = if strength.is_finite() {
            strength.clamp(0.0, 8.0)
        } else {
            1.0
        };
        // Directional derivative projected onto the 8 neighbors around center.
        let mut k = vec![0.0_f32; 9];
        for ky in 0..3usize {
            for kx in 0..3usize {
                if kx == 1 && ky == 1 {
                    k[4] = 1.0;
                    continue;
                }
                let vx = kx as f32 - 1.0;
                let vy = ky as f32 - 1.0;
                let len = (vx * vx + vy * vy).sqrt();
                k[ky * 3 + kx] = s * ((vx * dx + vy * dy) / len);
            }
        }
        Self::new(3, 3, k)
            .with_divisor(1.0)
            .with_bias(0.0)
            .with_preserve_alpha(true)
    }

    /// Classic diagonal emboss kernel (`[-2 -1 0; -1 1 1; 0 1 2]`).
    pub fn emboss_classic() -> Self {
        Self::new(3, 3, vec![-2.0, -1.0, 0.0, -1.0, 1.0, 1.0, 0.0, 1.0, 2.0])
            .with_divisor(1.0)
            .with_preserve_alpha(true)
    }

    /// Uniform `(2*rx + 1) × (2*ry + 1)` box blur kernel.
    pub fn box_blur(rx: usize, ry: usize) -> Self {
        let ox = rx * 2 + 1;
        let oy = ry * 2 + 1;
        let count = ox * oy;
        Self::new(ox, oy, vec![1.0; count]).with_divisor(count as f32)
    }

    /// Validate dimensions, target anchor, and resolve effective divisor per SVG 1.1 Section 15.13.
    pub fn validate_and_divisor(&self) -> FilterResult<f32> {
        if self.order_x == 0
            || self.order_y == 0
            || self.kernel.len() != self.order_x.saturating_mul(self.order_y)
        {
            return Err(FilterError::InvalidKernel {
                width: self.order_x,
                height: self.order_y,
                len: self.kernel.len(),
            });
        }
        if self.target_x >= self.order_x || self.target_y >= self.order_y {
            return Err(FilterError::InvalidParameter(format!(
                "target ({}, {}) out of kernel bounds {}x{}",
                self.target_x, self.target_y, self.order_x, self.order_y
            )));
        }
        let div = match self.divisor {
            Some(d) => {
                if !d.is_finite() || d.abs() <= 1e-12 {
                    return Err(FilterError::InvalidParameter(
                        "convolution divisor must be finite and non-zero".to_string(),
                    ));
                }
                d
            }
            None => {
                let sum: f32 = self.kernel.iter().copied().sum();
                if sum.abs() <= 1e-6 { 1.0 } else { sum }
            }
        };
        Ok(div)
    }
}

/// Apply a general `N×M` spatial convolution (`feConvolveMatrix`) to `src`.
///
/// Follows the SVG 1.1 `feConvolveMatrix` formula:
/// `C_out(x, y) = (sum_{i,j} C_in(x - target_x + i, y - target_y + j) * K[order_y - 1 - j, order_x - 1 - i]) / divisor + bias`
/// Note: SVG 1.1 defines kernel indexing with reversed offset `(x - targetX + orderX - 1 - i)` or
/// equivalently direct spatial correlation when the kernel is given in standard image-processing
/// orientation (`K[j, i]` applied at `(x + i - target_x, y + j - target_y)`). We use standard
/// spatial correlation matching Canvas/OpenCV/DrawingML conventions, which agrees identically on
/// all symmetric kernels (Gaussian, Laplacian, Box, Sharpen) and gives intuitive positive response
/// on rising edges for `sobel_x = [-1, 0, 1]`.
pub fn convolve_matrix(
    src: &RgbaImageBuf,
    params: &ConvolveMatrixParams,
) -> FilterResult<RgbaImageBuf> {
    let divisor = params.validate_and_divisor()?;
    let inv_div = 1.0_f32 / divisor;
    let bias_255 = if params.bias.is_finite() {
        params.bias * 255.0
    } else {
        0.0
    };

    let w = src.width as usize;
    let h = src.height as usize;
    let w_i32 = src.width as i32;
    let h_i32 = src.height as i32;
    let tx = params.target_x as i32;
    let ty = params.target_y as i32;

    if params.preserve_alpha {
        // Operate on straight RGB channels and copy original alpha unchanged.
        let straight = src.to_straight();
        let mut out_data = vec![0u8; straight.data.len()];

        for y in 0..h {
            let y_i32 = y as i32;
            for x in 0..w {
                let x_i32 = x as i32;
                let mut acc = [0.0_f32; 3];
                for ky in 0..params.order_y {
                    let sy_opt = resolve_coord(y_i32 + ky as i32 - ty, h_i32, params.edge_mode);
                    let k_row = ky * params.order_x;
                    for kx in 0..params.order_x {
                        let weight = params.kernel[k_row + kx];
                        if weight == 0.0 {
                            continue;
                        }
                        if let (Some(rx), Some(ry)) = (
                            resolve_coord(x_i32 + kx as i32 - tx, w_i32, params.edge_mode),
                            sy_opt,
                        ) {
                            let off = (ry * w + rx) * 4;
                            acc[0] += f32::from(straight.data[off]) * weight;
                            acc[1] += f32::from(straight.data[off + 1]) * weight;
                            acc[2] += f32::from(straight.data[off + 2]) * weight;
                        }
                    }
                }
                let dst_off = (y * w + x) * 4;
                out_data[dst_off] = clamp_u8_255(acc[0] * inv_div + bias_255);
                out_data[dst_off + 1] = clamp_u8_255(acc[1] * inv_div + bias_255);
                out_data[dst_off + 2] = clamp_u8_255(acc[2] * inv_div + bias_255);
                out_data[dst_off + 3] = straight.data[dst_off + 3];
            }
        }

        let mut out = RgbaImageBuf {
            width: src.width,
            height: src.height,
            data: out_data,
            alpha_mode: AlphaMode::Straight,
        };
        out.convert_alpha_mode_in_place(src.alpha_mode);
        return Ok(out);
    }

    // `preserve_alpha == false`: convolve all 4 premultiplied RGBA channels per SVG 1.1.
    let pm = src.to_premultiplied();
    let mut out_data = vec![0u8; pm.data.len()];

    for y in 0..h {
        let y_i32 = y as i32;
        for x in 0..w {
            let x_i32 = x as i32;
            let mut acc = [0.0_f32; 4];
            for ky in 0..params.order_y {
                let sy_opt = resolve_coord(y_i32 + ky as i32 - ty, h_i32, params.edge_mode);
                let k_row = ky * params.order_x;
                for kx in 0..params.order_x {
                    let weight = params.kernel[k_row + kx];
                    if weight == 0.0 {
                        continue;
                    }
                    if let (Some(rx), Some(ry)) = (
                        resolve_coord(x_i32 + kx as i32 - tx, w_i32, params.edge_mode),
                        sy_opt,
                    ) {
                        let off = (ry * w + rx) * 4;
                        acc[0] += f32::from(pm.data[off]) * weight;
                        acc[1] += f32::from(pm.data[off + 1]) * weight;
                        acc[2] += f32::from(pm.data[off + 2]) * weight;
                        acc[3] += f32::from(pm.data[off + 3]) * weight;
                    }
                }
            }
            let dst_off = (y * w + x) * 4;
            let a = clamp_u8_255(acc[3] * inv_div + bias_255);
            out_data[dst_off] = clamp_u8_255(acc[0] * inv_div + bias_255).min(a);
            out_data[dst_off + 1] = clamp_u8_255(acc[1] * inv_div + bias_255).min(a);
            out_data[dst_off + 2] = clamp_u8_255(acc[2] * inv_div + bias_255).min(a);
            out_data[dst_off + 3] = a;
        }
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    Ok(out)
}

/// Compute full 2D Sobel edge magnitude `sqrt(Gx^2 + Gy^2)` on per-channel RGB, preserving alpha.
pub fn sobel_gradient_magnitude(src: &RgbaImageBuf, edge_mode: EdgeMode) -> RgbaImageBuf {
    let straight = src.to_straight();
    let w = src.width as usize;
    let h = src.height as usize;
    let w_i32 = src.width as i32;
    let h_i32 = src.height as i32;
    let mut out_data = vec![0u8; straight.data.len()];

    let sample = |x: i32, y: i32| -> [f32; 3] {
        match (
            resolve_coord(x, w_i32, edge_mode),
            resolve_coord(y, h_i32, edge_mode),
        ) {
            (Some(rx), Some(ry)) => {
                let off = (ry * w + rx) * 4;
                [
                    f32::from(straight.data[off]),
                    f32::from(straight.data[off + 1]),
                    f32::from(straight.data[off + 2]),
                ]
            }
            _ => [0.0; 3],
        }
    };

    for y in 0..h {
        let yi = y as i32;
        for x in 0..w {
            let xi = x as i32;
            let tl = sample(xi - 1, yi - 1);
            let tc = sample(xi, yi - 1);
            let tr = sample(xi + 1, yi - 1);
            let ml = sample(xi - 1, yi);
            let mr = sample(xi + 1, yi);
            let bl = sample(xi - 1, yi + 1);
            let bc = sample(xi, yi + 1);
            let br = sample(xi + 1, yi + 1);

            let dst_off = (y * w + x) * 4;
            for c in 0..3 {
                let gx = -tl[c] + tr[c] - 2.0 * ml[c] + 2.0 * mr[c] - bl[c] + br[c];
                let gy = -tl[c] - 2.0 * tc[c] - tr[c] + bl[c] + 2.0 * bc[c] + br[c];
                // Normalize by 4 so a full 0..255 step maps cleanly into [0, 255].
                let mag = (gx * gx + gy * gy).sqrt() * 0.25;
                out_data[dst_off + c] = clamp_u8_255(mag);
            }
            out_data[dst_off + 3] = straight.data[dst_off + 3];
        }
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Parameters for photographic Unsharp Masking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnsharpMaskParams {
    /// Gaussian blur radius `sigma` for the low-pass mask.
    pub sigma: f32,
    /// Sharpening strength (e.g. `0.5`..`2.0`).
    pub amount: f32,
    /// Minimum absolute channel difference (`0..=255`) required before sharpening applies.
    pub threshold: u8,
}

impl Default for UnsharpMaskParams {
    fn default() -> Self {
        Self {
            sigma: 1.5,
            amount: 1.0,
            threshold: 0,
        }
    }
}

/// Apply Unsharp Masking: `out = orig + amount * (orig - blur)` wherever `|orig - blur| >= threshold`.
pub fn unsharp_mask(src: &RgbaImageBuf, params: &UnsharpMaskParams) -> RgbaImageBuf {
    if !params.amount.is_finite() || params.amount <= 0.0 {
        return src.clone();
    }
    let straight = src.to_straight();
    let blurred =
        gaussian_blur(&straight, &GaussianBlurParams::uniform(params.sigma)).into_straight();
    let thresh = f32::from(params.threshold);
    let mut out_data = vec![0u8; straight.data.len()];

    for ((s_px, b_px), d_px) in straight
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(blurred.data.as_chunks::<4>().0.iter())
        .zip(out_data.as_chunks_mut::<4>().0.iter_mut())
    {
        for c in 0..3 {
            let orig = f32::from(s_px[c]);
            let diff = orig - f32::from(b_px[c]);
            let val = if diff.abs() >= thresh {
                orig + params.amount * diff
            } else {
                orig
            };
            d_px[c] = clamp_u8_255(val);
        }
        d_px[3] = s_px[3];
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Translate `src` by integer pixel offset `(dx, dy)` (`feOffset`).
///
/// Positive `dx` shifts content right; positive `dy` shifts content down.
pub fn fe_offset(src: &RgbaImageBuf, dx: i32, dy: i32, edge_mode: EdgeMode) -> RgbaImageBuf {
    if dx == 0 && dy == 0 {
        return src.clone();
    }
    let w = src.width as usize;
    let h = src.height as usize;
    let w_i32 = src.width as i32;
    let h_i32 = src.height as i32;
    let mut out_data = vec![0u8; src.data.len()];

    for y in 0..h {
        let Some(sy) = resolve_coord(y as i32 - dy, h_i32, edge_mode) else {
            continue;
        };
        let src_row = sy * w;
        let dst_row = y * w;
        for x in 0..w {
            if let Some(sx) = resolve_coord(x as i32 - dx, w_i32, edge_mode) {
                let s_off = (src_row + sx) * 4;
                let d_off = (dst_row + x) * 4;
                out_data[d_off..d_off + 4].copy_from_slice(&src.data[s_off..s_off + 4]);
            }
        }
    }

    RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: src.alpha_mode,
    }
}

/// Translate `src` by arbitrary subpixel floating-point offset `(dx, dy)` using premultiplied
/// bilinear interpolation (used by fractional `feDropShadow` and DrawingML effects).
pub fn fe_offset_subpixel(
    src: &RgbaImageBuf,
    dx: f32,
    dy: f32,
    edge_mode: EdgeMode,
) -> RgbaImageBuf {
    if !dx.is_finite() || !dy.is_finite() {
        return src.clone();
    }
    if (dx - dx.round()).abs() <= 1e-5 && (dy - dy.round()).abs() <= 1e-5 {
        return fe_offset(src, dx.round() as i32, dy.round() as i32, edge_mode);
    }

    let pm = src.to_premultiplied();
    let w = pm.width as usize;
    let h = pm.height as usize;
    let mut out_data = vec![0u8; pm.data.len()];

    for y in 0..h {
        let sy = y as f32 - dy;
        let row_off = y * w;
        for x in 0..w {
            let sx = x as f32 - dx;
            let s = pm.sample_bilinear_f32(sx, sy, edge_mode);
            let off = (row_off + x) * 4;
            let a = clamp_u8_255(s[3]);
            out_data[off] = clamp_u8_255(s[0]).min(a);
            out_data[off + 1] = clamp_u8_255(s[1]).min(a);
            out_data[off + 2] = clamp_u8_255(s[2]).min(a);
            out_data[off + 3] = a;
        }
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Parameters for SVG Filter Effects Level 1 `feDropShadow`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropShadowParams {
    pub dx: f32,
    pub dy: f32,
    pub std_deviation_x: f32,
    pub std_deviation_y: f32,
    /// Straight RGBA color of the shadow (`flood-color`).
    pub flood_color: [u8; 4],
    /// Additional opacity multiplier in `[0.0, 1.0]` (`flood-opacity`).
    pub flood_opacity: f32,
    /// If `true`, return only the shadow layer without compositing `src` on top.
    pub shadow_only: bool,
}

impl Default for DropShadowParams {
    fn default() -> Self {
        Self {
            dx: 2.0,
            dy: 2.0,
            std_deviation_x: 2.0,
            std_deviation_y: 2.0,
            flood_color: [0, 0, 0, 255],
            flood_opacity: 0.5,
            shadow_only: false,
        }
    }
}

/// Porter-Duff `SrcOver` for two premultiplied RGBA8 pixels.
#[inline(always)]
fn src_over_premul_px(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = src[3];
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let inv_sa = (255 - sa) as u32;
    let r = (src[0] as u32 + super::div255_u32(dst[0] as u32 * inv_sa)).min(255) as u8;
    let g = (src[1] as u32 + super::div255_u32(dst[1] as u32 * inv_sa)).min(255) as u8;
    let b = (src[2] as u32 + super::div255_u32(dst[2] as u32 * inv_sa)).min(255) as u8;
    let a = (sa as u32 + super::div255_u32(dst[3] as u32 * inv_sa)).min(255) as u8;
    [r, g, b, a]
}

/// Apply SVG `feDropShadow`: extract alpha → offset → Gaussian blur → flood colorize → composite
/// source graphic over shadow.
pub fn fe_drop_shadow(src: &RgbaImageBuf, params: &DropShadowParams) -> RgbaImageBuf {
    let src_pm = src.to_premultiplied();
    let alpha = src_pm.extract_alpha_buf();
    let shifted = fe_offset_subpixel(&alpha, params.dx, params.dy, EdgeMode::None);
    let blurred = gaussian_blur(
        &shifted,
        &GaussianBlurParams::new(params.std_deviation_x, params.std_deviation_y)
            .with_edge_mode(EdgeMode::None),
    );

    let eff_opacity =
        (f32::from(params.flood_color[3]) / 255.0) * params.flood_opacity.clamp(0.0, 1.0);
    let fc_r = f32::from(params.flood_color[0]) / 255.0;
    let fc_g = f32::from(params.flood_color[1]) / 255.0;
    let fc_b = f32::from(params.flood_color[2]) / 255.0;

    let mut out_data = vec![0u8; src_pm.data.len()];
    for ((b_px, s_px), d_px) in blurred
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(src_pm.data.as_chunks::<4>().0.iter())
        .zip(out_data.as_chunks_mut::<4>().0.iter_mut())
    {
        let sa_f = (f32::from(b_px[3]) / 255.0) * eff_opacity;
        let shadow_pm = [
            clamp_u8_unit(fc_r * sa_f),
            clamp_u8_unit(fc_g * sa_f),
            clamp_u8_unit(fc_b * sa_f),
            clamp_u8_unit(sa_f),
        ];
        let final_px = if params.shadow_only {
            shadow_pm
        } else {
            src_over_premul_px([s_px[0], s_px[1], s_px[2], s_px[3]], shadow_pm)
        };
        d_px.copy_from_slice(&final_px);
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Parameters for DrawingML `<a:innerShdw>` inner shadow effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InnerShadowParams {
    pub dx: f32,
    pub dy: f32,
    pub blur_sigma: f32,
    pub color: [u8; 4],
    pub opacity: f32,
}

impl Default for InnerShadowParams {
    fn default() -> Self {
        Self {
            dx: 2.0,
            dy: 2.0,
            blur_sigma: 2.0,
            color: [0, 0, 0, 255],
            opacity: 0.5,
        }
    }
}

/// Apply a DrawingML-compatible inner shadow clipped inside `src`'s alpha silhouette.
pub fn apply_inner_shadow(src: &RgbaImageBuf, params: &InnerShadowParams) -> RgbaImageBuf {
    let src_pm = src.to_premultiplied();
    // Construct inverted alpha mask: `(255 - src.a)`.
    let mut inv_alpha = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: vec![0u8; src_pm.data.len()],
        alpha_mode: AlphaMode::Premultiplied,
    };
    for (s_px, i_px) in src_pm
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(inv_alpha.data.as_chunks_mut::<4>().0.iter_mut())
    {
        i_px[3] = 255 - s_px[3];
    }

    let shifted = fe_offset_subpixel(&inv_alpha, params.dx, params.dy, EdgeMode::Duplicate);
    let blurred = gaussian_blur(
        &shifted,
        &GaussianBlurParams::uniform(params.blur_sigma).with_edge_mode(EdgeMode::Duplicate),
    );

    let eff_op = (f32::from(params.color[3]) / 255.0) * params.opacity.clamp(0.0, 1.0);
    let mut out_data = vec![0u8; src_pm.data.len()];

    for ((b_px, s_px), d_px) in blurred
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(src_pm.data.as_chunks::<4>().0.iter())
        .zip(out_data.as_chunks_mut::<4>().0.iter_mut())
    {
        let src_a = f32::from(s_px[3]) / 255.0;
        let inner_a = (f32::from(b_px[3]) / 255.0) * eff_op * src_a;
        let shadow_pm = premultiply_pixel([
            params.color[0],
            params.color[1],
            params.color[2],
            clamp_u8_unit(inner_a),
        ]);
        // Composite inner shadow ON TOP of source graphic, masked by source alpha.
        let blended = src_over_premul_px(shadow_pm, [s_px[0], s_px[1], s_px[2], s_px[3]]);
        d_px.copy_from_slice(&blended);
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Parameters for DrawingML `<a:glow>` outer glow effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowParams {
    pub radius: f32,
    pub color: [u8; 4],
    pub opacity: f32,
    pub intensity: f32,
}

impl Default for GlowParams {
    fn default() -> Self {
        Self {
            radius: 4.0,
            color: [255, 220, 64, 255],
            opacity: 0.85,
            intensity: 1.5,
        }
    }
}

/// Apply a DrawingML-compatible outer halo glow behind `src`.
pub fn apply_outer_glow(src: &RgbaImageBuf, params: &GlowParams) -> RgbaImageBuf {
    let src_pm = src.to_premultiplied();
    let alpha = src_pm.extract_alpha_buf();
    let sigma = (params.radius * 0.5).max(0.0);
    let blurred = gaussian_blur(
        &alpha,
        &GaussianBlurParams::uniform(sigma).with_edge_mode(EdgeMode::None),
    );

    let eff_op = (f32::from(params.color[3]) / 255.0) * params.opacity.clamp(0.0, 1.0);
    let boost = params.intensity.max(0.0);
    let mut out_data = vec![0u8; src_pm.data.len()];

    for ((b_px, s_px), d_px) in blurred
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(src_pm.data.as_chunks::<4>().0.iter())
        .zip(out_data.as_chunks_mut::<4>().0.iter_mut())
    {
        let glow_a = ((f32::from(b_px[3]) / 255.0) * boost * eff_op).clamp(0.0, 1.0);
        let glow_pm = premultiply_pixel([
            params.color[0],
            params.color[1],
            params.color[2],
            clamp_u8_unit(glow_a),
        ]);
        let merged = src_over_premul_px([s_px[0], s_px[1], s_px[2], s_px[3]], glow_pm);
        d_px.copy_from_slice(&merged);
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Premultiplied,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

/// Apply DrawingML `<a:softEdge>` feathered alpha falloff around non-transparent boundaries.
///
/// Blurs the alpha channel with `sigma = radius * 0.5` and attenuates the original alpha by the
/// blurred mask (`new_alpha = min(orig_alpha, blurred_alpha)`), softly dissolving hard edges while
/// preserving interior RGB fidelity.
pub fn apply_soft_edge(src: &RgbaImageBuf, radius: f32) -> RgbaImageBuf {
    if !radius.is_finite() || radius <= 0.0 {
        return src.clone();
    }
    let straight = src.to_straight();
    let alpha = straight.extract_alpha_buf();
    let sigma = radius * 0.5;
    let blurred = gaussian_blur(
        &alpha,
        &GaussianBlurParams::uniform(sigma).with_edge_mode(EdgeMode::None),
    );

    let mut out_data = straight.data.clone();
    for (dst_px, b_px) in out_data
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(blurred.data.as_chunks::<4>().0.iter())
    {
        // Smooth cosine rolloff weighted by blurred alpha to keep interior solid and feather border.
        let a_orig = f32::from(dst_px[3]) / 255.0;
        let a_blur = f32::from(b_px[3]) / 255.0;
        let smooth = 0.5 - 0.5 * (a_blur.clamp(0.0, 1.0) * PI).cos();
        dst_px[3] = clamp_u8_unit(a_orig.min(smooth));
    }

    let mut out = RgbaImageBuf {
        width: src.width,
        height: src.height,
        data: out_data,
        alpha_mode: AlphaMode::Straight,
    };
    out.convert_alpha_mode_in_place(src.alpha_mode);
    out
}

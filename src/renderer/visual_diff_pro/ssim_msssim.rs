//! Exact Wang-Bovik SSIM, 5-Scale MS-SSIM (Multi-Scale Structural Similarity),
//! and Xue-Zhang-Mou-Bovik GMSD (Gradient Magnitude Similarity Deviation).
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! ## Mathematical References
//! - **Wang, Bovik, Sheikh & Simoncelli (2004)**, *"Image Quality Assessment: From Error
//!   Visibility to Structural Similarity"*, IEEE TIP 13(4):600-612:
//!   - 11×11 Gaussian-weighted separable sliding window (`σ = 1.5`),
//!   - `C1 = (K1 * L)^2`, `C2 = (K2 * L)^2`, `C3 = C2 / 2`, `K1 = 0.01`, `K2 = 0.03`, `L = 255`,
//!   - Exact luminance `l(x,y)`, contrast `c(x,y)`, and structure `s(x,y)` maps.
//! - **Wang, Simoncelli & Bovik (2003)**, *"Multiscale Structural Similarity for Image Quality
//!   Assessment"*, IEEE Asilomar Conference on Signals, Systems and Computers:
//!   - 5-scale 2×2 low-pass downsampling pyramid with canonical psychophysical exponents
//!     `[0.0448, 0.2856, 0.3001, 0.2363, 0.1333]`.
//! - **Xue, Zhang, Mou & Bovik (2014)**, *"Gradient Magnitude Similarity Deviation: A Highly
//!   Efficient Perceptual Image Quality Index"*, IEEE TIP 23(2):684-695.

use crate::renderer::visual_diff_pro::ciede2000_yiq::{blend_rgba_over_backdrop_f64, rgba8_to_lab};
use serde::{Deserialize, Serialize};

/// Default Wang-Bovik Gaussian window diameter (`11×11`).
pub const DEFAULT_SSIM_WINDOW_SIZE: usize = 11;
/// Default Wang-Bovik Gaussian standard deviation (`σ = 1.5`).
pub const DEFAULT_SSIM_SIGMA: f64 = 1.5;
/// Default Wang-Bovik luminance stability constant `K1 = 0.01`.
pub const DEFAULT_SSIM_K1: f64 = 0.01;
/// Default Wang-Bovik contrast stability constant `K2 = 0.03`.
pub const DEFAULT_SSIM_K2: f64 = 0.03;
/// Default 8-bit dynamic range `L = 255.0`.
pub const DEFAULT_SSIM_DYNAMIC_RANGE: f64 = 255.0;

/// Canonical Wang-Simoncelli-Bovik (2003) 5-scale MS-SSIM exponents (fine -> coarse).
pub const MS_SSIM_CANONICAL_WEIGHTS: [f64; 5] = [0.0448, 0.2856, 0.3001, 0.2363, 0.1333];

/// Default GMSD stability constant `T = 170.0` (Xue et al. 2014 on `[0, 255]` dynamic range).
pub const DEFAULT_GMSD_T: f64 = 170.0;

/// Boundary extension policy for the separable 11×11 Gaussian sliding window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BoundaryMode {
    /// Symmetric mirror reflection across image borders (`c b | a b c | b a`).
    #[default]
    Reflect,
    /// Clamp coordinates to the nearest edge pixel (`a a | a b c | c c`).
    Clamp,
    /// Reflect for full-resolution map generation, but compute mean scores strictly over the
    /// valid interior `[radius..w-radius, radius..h-radius]` (matching MATLAB `filter2('valid')`).
    ValidOnly,
}

/// Channel projection used to feed single- or multi-plane scalar luminance into SSIM / MS-SSIM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SsimChannelMode {
    /// ITU-R BT.709 luma (`0.2126 R + 0.7152 G + 0.0722 B`) in `[0.0, 255.0]`.
    #[default]
    Rec709Luma,
    /// ITU-R BT.601 luma (`0.299 R + 0.587 G + 0.114 B`) in `[0.0, 255.0]` (MATLAB `rgb2gray`).
    Rec601Luma,
    /// Evaluate SSIM / MS-SSIM independently on R, G, B planes and average (captures chroma edges).
    RgbMean,
    /// CIE `L*` perceptual lightness scaled to `[0.0, 255.0]`.
    LabLightness,
}

/// Configuration for the Wang-Bovik SSIM & 5-Scale MS-SSIM engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SsimConfig {
    /// Odd Gaussian window diameter (`>= 3`, default `11`).
    pub window_size: usize,
    /// Gaussian kernel standard deviation `σ` (default `1.5`).
    pub sigma: f64,
    /// Stability constant `K1` (default `0.01`).
    pub k1: f64,
    /// Stability constant `K2` (default `0.03`).
    pub k2: f64,
    /// Signal dynamic range `L` (default `255.0` for 8-bit imagery).
    pub dynamic_range: f64,
    /// Luminance exponent `α` (default `1.0`).
    pub alpha: f64,
    /// Contrast exponent `β` (default `1.0`).
    pub beta: f64,
    /// Structure exponent `γ` (default `1.0`).
    pub gamma: f64,
    /// Convolution boundary handling policy (default: `Reflect`).
    pub boundary_mode: BoundaryMode,
    /// Channel extraction mode (default: `Rec709Luma`).
    pub channel_mode: SsimChannelMode,
    /// Opaque RGB8 backdrop for compositing translucent RGBA pixels.
    pub backdrop: [u8; 3],
    /// Canonical 5-scale MS-SSIM weights (default `[0.0448, 0.2856, 0.3001, 0.2363, 0.1333]`).
    pub ms_ssim_weights: [f64; 5],
    /// Produce full-resolution `ssim_map` and `error_map` vectors (`len == width * height`).
    pub produce_maps: bool,
}

impl Default for SsimConfig {
    fn default() -> Self {
        Self {
            window_size: DEFAULT_SSIM_WINDOW_SIZE,
            sigma: DEFAULT_SSIM_SIGMA,
            k1: DEFAULT_SSIM_K1,
            k2: DEFAULT_SSIM_K2,
            dynamic_range: DEFAULT_SSIM_DYNAMIC_RANGE,
            alpha: 1.0,
            beta: 1.0,
            gamma: 1.0,
            boundary_mode: BoundaryMode::Reflect,
            channel_mode: SsimChannelMode::Rec709Luma,
            backdrop: [255, 255, 255],
            ms_ssim_weights: MS_SSIM_CANONICAL_WEIGHTS,
            produce_maps: true,
        }
    }
}

impl SsimConfig {
    /// Validate and return an odd window size `>= 3` capped to `<= 31`.
    #[inline]
    pub fn effective_window_size(&self) -> usize {
        let clamped = self.window_size.clamp(3, 31);
        if clamped.is_multiple_of(2) {
            clamped + 1
        } else {
            clamped
        }
    }

    /// Return sanitized positive Gaussian `sigma`.
    #[inline]
    pub fn effective_sigma(&self) -> f64 {
        if self.sigma.is_finite() && self.sigma > 0.0 {
            self.sigma
        } else {
            DEFAULT_SSIM_SIGMA
        }
    }

    /// Compute `(C1, C2, C3)` stability constants.
    #[inline]
    pub fn stability_constants(&self) -> (f64, f64, f64) {
        let l = if self.dynamic_range.is_finite() && self.dynamic_range > 0.0 {
            self.dynamic_range
        } else {
            DEFAULT_SSIM_DYNAMIC_RANGE
        };
        let k1 = if self.k1.is_finite() && self.k1 >= 0.0 {
            self.k1
        } else {
            DEFAULT_SSIM_K1
        };
        let k2 = if self.k2.is_finite() && self.k2 >= 0.0 {
            self.k2
        } else {
            DEFAULT_SSIM_K2
        };
        let c1 = (k1 * l) * (k1 * l);
        let c2 = (k2 * l) * (k2 * l);
        let c3 = 0.5 * c2;
        (c1, c2, c3)
    }

    #[inline]
    fn has_unit_exponents(&self) -> bool {
        (self.alpha - 1.0).abs() <= 1e-12
            && (self.beta - 1.0).abs() <= 1e-12
            && (self.gamma - 1.0).abs() <= 1e-12
    }
}

/// Normalized 1D separable Gaussian kernel (`sum(weights) == 1.0`).
#[derive(Debug, Clone, PartialEq)]
pub struct GaussianKernel1D {
    pub radius: usize,
    pub weights: Vec<f64>,
}

impl GaussianKernel1D {
    /// Construct an exact normalized 1D Gaussian kernel of diameter `window_size` (odd `>= 3`)
    /// and standard deviation `sigma`.
    pub fn new(window_size: usize, sigma: f64) -> Self {
        let size = {
            let c = window_size.clamp(3, 31);
            if c.is_multiple_of(2) { c + 1 } else { c }
        };
        let sig = if sigma.is_finite() && sigma > 0.0 {
            sigma
        } else {
            DEFAULT_SSIM_SIGMA
        };
        let radius = size / 2;
        let denom = 2.0 * sig * sig;
        let mut weights = Vec::with_capacity(size);
        let mut sum = 0.0f64;

        for i in 0..size {
            let d = i as f64 - radius as f64;
            let w = (-(d * d) / denom).exp();
            weights.push(w);
            sum += w;
        }
        if sum > 0.0 {
            for w in &mut weights {
                *w /= sum;
            }
        }
        Self { radius, weights }
    }

    /// Canonical Wang-Bovik 11-tap `σ = 1.5` Gaussian kernel.
    pub fn wang_bovik_default() -> Self {
        Self::new(DEFAULT_SSIM_WINDOW_SIZE, DEFAULT_SSIM_SIGMA)
    }

    #[inline]
    pub fn size(&self) -> usize {
        self.weights.len()
    }
}

/// Map a signed coordinate `idx` into `[0, len)` according to `BoundaryMode`.
#[inline]
fn resolve_coord(idx: isize, len: usize, mode: BoundaryMode) -> usize {
    if len <= 1 {
        return 0;
    }
    let n = len as isize;
    match mode {
        BoundaryMode::Clamp => idx.clamp(0, n - 1) as usize,
        BoundaryMode::Reflect | BoundaryMode::ValidOnly => {
            let mut v = idx;
            while v < 0 || v >= n {
                if v < 0 {
                    v = -v - 1;
                } else {
                    v = 2 * n - 1 - v;
                }
            }
            v as usize
        }
    }
}

/// Apply separable 2D Gaussian convolution (`G * src`) to a `width × height` scalar plane.
///
/// Runs in `O(W * H * window_size)` with a single reusable scratch buffer (`tmp`).
pub fn convolve_separable_2d(
    src: &[f64],
    width: usize,
    height: usize,
    kernel: &GaussianKernel1D,
    mode: BoundaryMode,
    tmp: &mut Vec<f64>,
    dst: &mut Vec<f64>,
) {
    let len = width * height;
    tmp.resize(len, 0.0);
    dst.resize(len, 0.0);
    if len == 0 {
        return;
    }

    let r = kernel.radius as isize;
    let weights = &kernel.weights;

    // Horizontal pass: src -> tmp
    for y in 0..height {
        let row_off = y * width;
        let src_row = &src[row_off..row_off + width];
        let tmp_row = &mut tmp[row_off..row_off + width];

        // Fast interior path without boundary branching when width > 2 * radius
        if width > kernel.radius * 2 {
            let rad = kernel.radius;
            for (x, slot) in tmp_row[..rad].iter_mut().enumerate() {
                let mut acc = 0.0f64;
                for (k, &w) in weights.iter().enumerate() {
                    let sx = resolve_coord(x as isize + k as isize - r, width, mode);
                    acc += src_row[sx] * w;
                }
                *slot = acc;
            }
            for (base, slot) in tmp_row[rad..(width - rad)].iter_mut().enumerate() {
                let mut acc = 0.0f64;
                for (k, &w) in weights.iter().enumerate() {
                    acc += src_row[base + k] * w;
                }
                *slot = acc;
            }
            let tail_start = width - rad;
            for (offset, slot) in tmp_row[tail_start..width].iter_mut().enumerate() {
                let x = tail_start + offset;
                let mut acc = 0.0f64;
                for (k, &w) in weights.iter().enumerate() {
                    let sx = resolve_coord(x as isize + k as isize - r, width, mode);
                    acc += src_row[sx] * w;
                }
                *slot = acc;
            }
        } else {
            for (x, slot) in tmp_row.iter_mut().enumerate() {
                let mut acc = 0.0f64;
                for (k, &w) in weights.iter().enumerate() {
                    let sx = resolve_coord(x as isize + k as isize - r, width, mode);
                    acc += src_row[sx] * w;
                }
                *slot = acc;
            }
        }
    }

    // Vertical pass: tmp -> dst
    for y in 0..height {
        let dst_row = &mut dst[y * width..(y + 1) * width];
        dst_row.fill(0.0);
        for (k, &w) in weights.iter().enumerate() {
            let sy = resolve_coord(y as isize + k as isize - r, height, mode);
            let tmp_row = &tmp[sy * width..(sy + 1) * width];
            for (d, &t) in dst_row.iter_mut().zip(tmp_row.iter()) {
                *d += t * w;
            }
        }
    }
}

/// Exact 2×2 low-pass box downsampling used between consecutive MS-SSIM pyramid scales.
///
/// Output dimensions are `(width / 2, height / 2)` (rounding down per Wang-Simoncelli-Bovik 2003).
pub fn downsample_2x2_lowpass(
    src: &[f64],
    width: usize,
    height: usize,
) -> (usize, usize, Vec<f64>) {
    let dw = width / 2;
    let dh = height / 2;
    if dw == 0 || dh == 0 {
        return (0, 0, Vec::new());
    }
    let mut out = vec![0.0f64; dw * dh];
    for y in 0..dh {
        let r0 = (y * 2) * width;
        let r1 = (y * 2 + 1) * width;
        let dst_row = &mut out[y * dw..(y + 1) * dw];
        for (x, slot) in dst_row.iter_mut().enumerate() {
            let c0 = x * 2;
            let c1 = c0 + 1;
            *slot = 0.25 * (src[r0 + c0] + src[r0 + c1] + src[r1 + c0] + src[r1 + c1]);
        }
    }
    (dw, dh, out)
}

/// Aggregate Wang-Bovik SSIM decomposition for a single scale or image pair.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SsimComponents {
    /// Mean luminance similarity `l(x, y)` in `[0.0, 1.0]`.
    pub luminance: f64,
    /// Mean contrast similarity `c(x, y)` in `[0.0, 1.0]`.
    pub contrast: f64,
    /// Mean structure correlation `s(x, y)` in `[-1.0, 1.0]`.
    pub structure: f64,
    /// Mean contrast-structure product `c(x, y) * s(x, y)` used by MS-SSIM scales `1..M-1`.
    pub contrast_structure: f64,
    /// Overall mean SSIM index in `[-1.0, 1.0]` (`1.0` for identical signals).
    pub ssim: f64,
    /// Minimum local SSIM value across evaluated pixels (pinpoints localized worst distortion).
    pub min_ssim: f64,
    /// Maximum local SSIM value across evaluated pixels.
    pub max_ssim: f64,
    /// Standard deviation of local SSIM values (measures spatial non-uniformity of error).
    pub std_dev_ssim: f64,
}

impl SsimComponents {
    pub const PERFECT: Self = Self {
        luminance: 1.0,
        contrast: 1.0,
        structure: 1.0,
        contrast_structure: 1.0,
        ssim: 1.0,
        min_ssim: 1.0,
        max_ssim: 1.0,
        std_dev_ssim: 0.0,
    };
}

/// Complete single-scale SSIM evaluation result including optional per-pixel SSIM and error maps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SsimResult {
    pub width: u32,
    pub height: u32,
    pub components: SsimComponents,
    pub worst_location: Option<(u32, u32)>,
    /// Per-pixel local SSIM map in `[-1.0, 1.0]` (`len == width * height` when `produce_maps`).
    #[serde(skip)]
    pub ssim_map: Vec<f32>,
    /// Per-pixel structural error map `(1.0 - ssim.clamp(0.0, 1.0))` in `[0.0, 1.0]`.
    #[serde(skip)]
    pub error_map: Vec<f32>,
}

/// Per-scale metrics recorded across the 5-scale MS-SSIM downsampling pyramid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsSsimScaleMetrics {
    /// 1-based scale index (`1` = full resolution, `5` = 1/16 coarsest scale).
    pub scale_index: usize,
    pub width: u32,
    pub height: u32,
    /// Effective MS-SSIM exponent applied to this scale.
    pub weight: f64,
    pub mean_luminance: f64,
    pub mean_contrast: f64,
    pub mean_structure: f64,
    pub mean_cs: f64,
    pub mean_ssim: f64,
    pub min_ssim: f64,
}

/// Complete 5-scale MS-SSIM result plus full-resolution scale-1 SSIM maps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MsSsimResult {
    /// Combined Multi-Scale Structural Similarity index in `[0.0, 1.0]` (`1.0` = identical).
    pub ms_ssim: f64,
    /// Scale-1 (full resolution) single-scale SSIM summary.
    pub scale1_ssim: SsimComponents,
    /// Number of pyramid scales evaluated (`5` for images `>= 32×32`, fewer for tiny images).
    pub scales_evaluated: usize,
    /// Per-scale diagnostic metrics from finest (`scale 1`) to coarsest (`scale M`).
    pub scales: Vec<MsSsimScaleMetrics>,
    /// Pixel location `(x, y)` of the lowest local SSIM at full resolution.
    pub worst_location: Option<(u32, u32)>,
    /// Full-resolution per-pixel SSIM map (`len == width * height` when `produce_maps`).
    #[serde(skip)]
    pub ssim_map: Vec<f32>,
    /// Full-resolution per-pixel structural error map (`0.0` = identical, `1.0` = max error).
    #[serde(skip)]
    pub error_map: Vec<f32>,
}

/// Extract scalar channel plane(s) in `[0.0, 255.0]` from an RGBA8 buffer per `SsimChannelMode`.
fn extract_scalar_planes(
    rgba: &[u8],
    width: usize,
    height: usize,
    mode: SsimChannelMode,
    backdrop: [u8; 3],
) -> Vec<Vec<f64>> {
    let n = width * height;
    match mode {
        SsimChannelMode::Rec709Luma => {
            let mut plane = Vec::with_capacity(n);
            for i in 0..n {
                let off = i * 4;
                let [r, g, b] = blend_rgba_over_backdrop_f64(
                    [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]],
                    backdrop,
                );
                plane.push(0.2126 * r + 0.7152 * g + 0.0722 * b);
            }
            vec![plane]
        }
        SsimChannelMode::Rec601Luma => {
            let mut plane = Vec::with_capacity(n);
            for i in 0..n {
                let off = i * 4;
                let [r, g, b] = blend_rgba_over_backdrop_f64(
                    [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]],
                    backdrop,
                );
                plane.push(0.299 * r + 0.587 * g + 0.114 * b);
            }
            vec![plane]
        }
        SsimChannelMode::RgbMean => {
            let mut pr = Vec::with_capacity(n);
            let mut pg = Vec::with_capacity(n);
            let mut pb = Vec::with_capacity(n);
            for i in 0..n {
                let off = i * 4;
                let [r, g, b] = blend_rgba_over_backdrop_f64(
                    [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]],
                    backdrop,
                );
                pr.push(r);
                pg.push(g);
                pb.push(b);
            }
            vec![pr, pg, pb]
        }
        SsimChannelMode::LabLightness => {
            let mut plane = Vec::with_capacity(n);
            for i in 0..n {
                let off = i * 4;
                let lab = rgba8_to_lab(
                    [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]],
                    backdrop,
                );
                // Scale CIE L* from [0, 100] to [0, 255] to match dynamic_range = 255.
                plane.push((lab.l * 2.55).clamp(0.0, 255.0));
            }
            vec![plane]
        }
    }
}

/// Result tuple returned by [`compute_ssim_plane`]: `(components, min_loc, ssim_map, contrast_structure_map)`.
pub type SsimPlaneEval = (SsimComponents, Option<(u32, u32)>, Vec<f32>, Vec<f32>);

/// Evaluate exact Wang-Bovik SSIM on two single-channel `width × height` `f64` planes.
pub fn compute_ssim_plane(
    plane_a: &[f64],
    plane_b: &[f64],
    width: usize,
    height: usize,
    config: &SsimConfig,
    produce_maps: bool,
) -> SsimPlaneEval {
    let n = width * height;
    if n == 0 || plane_a.len() < n || plane_b.len() < n {
        return (SsimComponents::PERFECT, None, Vec::new(), Vec::new());
    }

    // Exact identity fast path guarantees SSIM == 1.0 with zero floating-point drift.
    let exact_match = plane_a[..n]
        .iter()
        .zip(plane_b[..n].iter())
        .all(|(&a, &b)| (a - b).abs() == 0.0);
    if exact_match {
        let ssim_map = if produce_maps {
            vec![1.0f32; n]
        } else {
            Vec::new()
        };
        let error_map = if produce_maps {
            vec![0.0f32; n]
        } else {
            Vec::new()
        };
        return (SsimComponents::PERFECT, None, ssim_map, error_map);
    }

    let kernel = GaussianKernel1D::new(config.effective_window_size(), config.effective_sigma());
    let (c1, c2, c3) = config.stability_constants();
    let unit_exp = config.has_unit_exponents();

    let mut tmp = Vec::with_capacity(n);
    let mut mu_x = Vec::with_capacity(n);
    let mut mu_y = Vec::with_capacity(n);
    let mut sigma_x_sq = Vec::with_capacity(n);
    let mut sigma_y_sq = Vec::with_capacity(n);
    let mut sigma_xy = Vec::with_capacity(n);

    // Local means μ_x, μ_y
    convolve_separable_2d(
        &plane_a[..n],
        width,
        height,
        &kernel,
        config.boundary_mode,
        &mut tmp,
        &mut mu_x,
    );
    convolve_separable_2d(
        &plane_b[..n],
        width,
        height,
        &kernel,
        config.boundary_mode,
        &mut tmp,
        &mut mu_y,
    );

    // Precompute x^2, y^2, x*y planes for separable local variance & covariance
    let mut xx = vec![0.0f64; n];
    let mut yy = vec![0.0f64; n];
    let mut xy = vec![0.0f64; n];
    for i in 0..n {
        let a = plane_a[i];
        let b = plane_b[i];
        xx[i] = a * a;
        yy[i] = b * b;
        xy[i] = a * b;
    }

    convolve_separable_2d(
        &xx,
        width,
        height,
        &kernel,
        config.boundary_mode,
        &mut tmp,
        &mut sigma_x_sq,
    );
    convolve_separable_2d(
        &yy,
        width,
        height,
        &kernel,
        config.boundary_mode,
        &mut tmp,
        &mut sigma_y_sq,
    );
    convolve_separable_2d(
        &xy,
        width,
        height,
        &kernel,
        config.boundary_mode,
        &mut tmp,
        &mut sigma_xy,
    );

    // Determine averaging region (full frame vs valid interior crop)
    let use_valid = config.boundary_mode == BoundaryMode::ValidOnly
        && width > kernel.radius * 2
        && height > kernel.radius * 2;
    let (x_lo, x_hi, y_lo, y_hi) = if use_valid {
        (
            kernel.radius,
            width - kernel.radius,
            kernel.radius,
            height - kernel.radius,
        )
    } else {
        (0, width, 0, height)
    };

    let mut ssim_map = if produce_maps {
        vec![1.0f32; n]
    } else {
        Vec::new()
    };
    let mut error_map = if produce_maps {
        vec![0.0f32; n]
    } else {
        Vec::new()
    };

    let mut sum_l = 0.0f64;
    let mut sum_c = 0.0f64;
    let mut sum_s = 0.0f64;
    let mut sum_cs = 0.0f64;
    let mut sum_ssim = 0.0f64;
    let mut sum_ssim_sq = 0.0f64;
    let mut min_ssim = f64::INFINITY;
    let mut max_ssim = f64::NEG_INFINITY;
    let mut worst_loc: Option<(u32, u32)> = None;
    let mut eval_count = 0usize;

    for y in 0..height {
        let row_off = y * width;
        let in_y = y >= y_lo && y < y_hi;
        for x in 0..width {
            let idx = row_off + x;
            let in_roi = in_y && x >= x_lo && x < x_hi;
            if !in_roi && !produce_maps {
                continue;
            }

            let mx = mu_x[idx];
            let my = mu_y[idx];
            let mx2 = mx * mx;
            let my2 = my * my;
            let mxy = mx * my;

            let vx = (sigma_x_sq[idx] - mx2).max(0.0);
            let vy = (sigma_y_sq[idx] - my2).max(0.0);
            let vxy = sigma_xy[idx] - mxy;

            let sx = vx.sqrt();
            let sy = vy.sqrt();

            let l_val = (2.0 * mxy + c1) / (mx2 + my2 + c1);
            let c_val = (2.0 * sx * sy + c2) / (vx + vy + c2);
            let s_val = (vxy + c3) / (sx * sy + c3);
            let cs_val = (2.0 * vxy + c2) / (vx + vy + c2);

            let ssim_val = if unit_exp {
                (l_val * cs_val).clamp(-1.0, 1.0)
            } else {
                let lp = l_val.max(0.0).powf(config.alpha);
                let cp = c_val.max(0.0).powf(config.beta);
                let sp = s_val.abs().powf(config.gamma) * s_val.signum();
                (lp * cp * sp).clamp(-1.0, 1.0)
            };

            if produce_maps {
                ssim_map[idx] = ssim_val as f32;
                error_map[idx] = (1.0 - ssim_val.clamp(0.0, 1.0)) as f32;
            }

            if in_roi {
                eval_count += 1;
                sum_l += l_val;
                sum_c += c_val;
                sum_s += s_val;
                sum_cs += cs_val;
                sum_ssim += ssim_val;
                sum_ssim_sq += ssim_val * ssim_val;
                if ssim_val < min_ssim {
                    min_ssim = ssim_val;
                    worst_loc = Some((x as u32, y as u32));
                }
                if ssim_val > max_ssim {
                    max_ssim = ssim_val;
                }
            }
        }
    }

    if eval_count == 0 {
        return (SsimComponents::PERFECT, None, ssim_map, error_map);
    }

    let inv = 1.0 / eval_count as f64;
    let mean_ssim = sum_ssim * inv;
    let var_ssim = (sum_ssim_sq * inv - mean_ssim * mean_ssim).max(0.0);

    let components = SsimComponents {
        luminance: sum_l * inv,
        contrast: sum_c * inv,
        structure: sum_s * inv,
        contrast_structure: sum_cs * inv,
        ssim: mean_ssim,
        min_ssim,
        max_ssim,
        std_dev_ssim: var_ssim.sqrt(),
    };

    (components, worst_loc, ssim_map, error_map)
}

/// Evaluate single-scale Wang-Bovik SSIM on two straight RGBA8 buffers.
pub fn compute_ssim_rgba8(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    config: &SsimConfig,
) -> SsimResult {
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if n == 0 || rgba_a.len() < n * 4 || rgba_b.len() < n * 4 {
        return SsimResult {
            width,
            height,
            components: SsimComponents::PERFECT,
            worst_location: None,
            ssim_map: Vec::new(),
            error_map: Vec::new(),
        };
    }

    // Fast byte-exact identity shortcut
    if rgba_a[..n * 4] == rgba_b[..n * 4] {
        return SsimResult {
            width,
            height,
            components: SsimComponents::PERFECT,
            worst_location: None,
            ssim_map: if config.produce_maps {
                vec![1.0f32; n]
            } else {
                Vec::new()
            },
            error_map: if config.produce_maps {
                vec![0.0f32; n]
            } else {
                Vec::new()
            },
        };
    }

    let planes_a = extract_scalar_planes(rgba_a, w, h, config.channel_mode, config.backdrop);
    let planes_b = extract_scalar_planes(rgba_b, w, h, config.channel_mode, config.backdrop);
    let num_planes = planes_a.len();

    if num_planes == 1 {
        let (components, worst_location, ssim_map, error_map) = compute_ssim_plane(
            &planes_a[0],
            &planes_b[0],
            w,
            h,
            config,
            config.produce_maps,
        );
        return SsimResult {
            width,
            height,
            components,
            worst_location,
            ssim_map,
            error_map,
        };
    }

    // Multi-channel average (RgbMean)
    let mut sum_l = 0.0;
    let mut sum_c = 0.0;
    let mut sum_s = 0.0;
    let mut sum_cs = 0.0;
    let mut sum_ssim = 0.0;
    let mut sum_std = 0.0;
    let mut min_ssim = f64::INFINITY;
    let mut max_ssim = f64::NEG_INFINITY;
    let mut worst_loc = None;
    let mut acc_map = if config.produce_maps {
        vec![0.0f64; n]
    } else {
        Vec::new()
    };

    for (pa, pb) in planes_a.iter().zip(planes_b.iter()) {
        let (comp, loc, smap, _emap) =
            compute_ssim_plane(pa, pb, w, h, config, config.produce_maps);
        sum_l += comp.luminance;
        sum_c += comp.contrast;
        sum_s += comp.structure;
        sum_cs += comp.contrast_structure;
        sum_ssim += comp.ssim;
        sum_std += comp.std_dev_ssim;
        if comp.min_ssim < min_ssim {
            min_ssim = comp.min_ssim;
            worst_loc = loc;
        }
        if comp.max_ssim > max_ssim {
            max_ssim = comp.max_ssim;
        }
        if config.produce_maps {
            for (acc, &v) in acc_map.iter_mut().zip(smap.iter()) {
                *acc += f64::from(v);
            }
        }
    }

    let inv = 1.0 / num_planes as f64;
    let (ssim_map, error_map) = if config.produce_maps {
        let mut sm = Vec::with_capacity(n);
        let mut em = Vec::with_capacity(n);
        for &v in &acc_map {
            let avg = v * inv;
            sm.push(avg as f32);
            em.push((1.0 - avg.clamp(0.0, 1.0)) as f32);
        }
        (sm, em)
    } else {
        (Vec::new(), Vec::new())
    };

    SsimResult {
        width,
        height,
        components: SsimComponents {
            luminance: sum_l * inv,
            contrast: sum_c * inv,
            structure: sum_s * inv,
            contrast_structure: sum_cs * inv,
            ssim: sum_ssim * inv,
            min_ssim,
            max_ssim,
            std_dev_ssim: sum_std * inv,
        },
        worst_location: worst_loc,
        ssim_map,
        error_map,
    }
}

/// Evaluate 5-scale MS-SSIM on a single `width × height` `f64` plane pair.
fn compute_ms_ssim_single_plane(
    plane_a: &[f64],
    plane_b: &[f64],
    width: usize,
    height: usize,
    config: &SsimConfig,
    produce_maps: bool,
) -> MsSsimResult {
    let n = width * height;
    if n == 0 {
        return MsSsimResult {
            ms_ssim: 1.0,
            scale1_ssim: SsimComponents::PERFECT,
            scales_evaluated: 0,
            scales: Vec::new(),
            worst_location: None,
            ssim_map: Vec::new(),
            error_map: Vec::new(),
        };
    }

    let mut cur_a = plane_a[..n].to_vec();
    let mut cur_b = plane_b[..n].to_vec();
    let mut cur_w = width;
    let mut cur_h = height;

    let mut raw_scales: Vec<(usize, usize, SsimComponents)> = Vec::with_capacity(5);
    let mut scale1_worst = None;
    let mut scale1_ssim_map = Vec::new();
    let mut scale1_error_map = Vec::new();

    for level in 0..5 {
        let want_maps = level == 0 && produce_maps;
        let (comp, worst, smap, emap) =
            compute_ssim_plane(&cur_a, &cur_b, cur_w, cur_h, config, want_maps);
        if level == 0 {
            scale1_worst = worst;
            scale1_ssim_map = smap;
            scale1_error_map = emap;
        }
        raw_scales.push((cur_w, cur_h, comp));

        if level == 4 {
            break;
        }
        // Only descend to next 2×2 downsampled scale if both dimensions stay >= 2 pixels.
        if cur_w / 2 < 2 || cur_h / 2 < 2 {
            break;
        }
        let (nw, nh, next_a) = downsample_2x2_lowpass(&cur_a, cur_w, cur_h);
        let (_, _, next_b) = downsample_2x2_lowpass(&cur_b, cur_w, cur_h);
        cur_w = nw;
        cur_h = nh;
        cur_a = next_a;
        cur_b = next_b;
    }

    let m = raw_scales.len();
    let effective_weights: Vec<f64> = if m == 5 {
        config.ms_ssim_weights.to_vec()
    } else {
        let slice = &config.ms_ssim_weights[..m];
        let sum: f64 = slice.iter().sum();
        if sum > 0.0 {
            slice.iter().map(|&w| w / sum).collect()
        } else {
            vec![1.0 / m as f64; m]
        }
    };

    // Wang-Simoncelli-Bovik (2003) Eq. (7):
    // MS-SSIM = (prod_{j=1..M-1} mean(cs_j)^{w_j}) * (mean(ssim_M)^{w_M})
    let mut product = 1.0f64;
    let mut scale_metrics = Vec::with_capacity(m);
    for (idx, ((sw, sh, comp), &weight)) in
        raw_scales.iter().zip(effective_weights.iter()).enumerate()
    {
        if idx + 1 < m {
            product *= comp.contrast_structure.max(0.0).powf(weight);
        } else {
            product *= comp.ssim.max(0.0).powf(weight);
        }
        scale_metrics.push(MsSsimScaleMetrics {
            scale_index: idx + 1,
            width: *sw as u32,
            height: *sh as u32,
            weight,
            mean_luminance: comp.luminance,
            mean_contrast: comp.contrast,
            mean_structure: comp.structure,
            mean_cs: comp.contrast_structure,
            mean_ssim: comp.ssim,
            min_ssim: comp.min_ssim,
        });
    }

    let scale1_ssim = raw_scales[0].2;

    MsSsimResult {
        ms_ssim: product.clamp(0.0, 1.0),
        scale1_ssim,
        scales_evaluated: m,
        scales: scale_metrics,
        worst_location: scale1_worst,
        ssim_map: scale1_ssim_map,
        error_map: scale1_error_map,
    }
}

/// Evaluate exact Wang-Bovik SSIM & 5-Scale MS-SSIM on two straight RGBA8 buffers.
pub fn compute_ms_ssim_rgba8(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    config: &SsimConfig,
) -> MsSsimResult {
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if n == 0 || rgba_a.len() < n * 4 || rgba_b.len() < n * 4 {
        return MsSsimResult {
            ms_ssim: 1.0,
            scale1_ssim: SsimComponents::PERFECT,
            scales_evaluated: 0,
            scales: Vec::new(),
            worst_location: None,
            ssim_map: Vec::new(),
            error_map: Vec::new(),
        };
    }

    // Fast exact-equality short-circuit guarantees SSIM == 1.0 and MS-SSIM == 1.0
    if rgba_a[..n * 4] == rgba_b[..n * 4] {
        let mut scales = Vec::with_capacity(5);
        let mut cw = w;
        let mut ch = h;
        let mut dims = Vec::with_capacity(5);
        for level in 0..5 {
            dims.push((cw, ch));
            if level == 4 || cw / 2 < 2 || ch / 2 < 2 {
                break;
            }
            cw /= 2;
            ch /= 2;
        }
        let m = dims.len();
        let weight_sum: f64 = config.ms_ssim_weights[..m].iter().sum();
        for (idx, &(sw, sh)) in dims.iter().enumerate() {
            let weight = if m == 5 {
                config.ms_ssim_weights[idx]
            } else if weight_sum > 0.0 {
                config.ms_ssim_weights[idx] / weight_sum
            } else {
                1.0 / m as f64
            };
            scales.push(MsSsimScaleMetrics {
                scale_index: idx + 1,
                width: sw as u32,
                height: sh as u32,
                weight,
                mean_luminance: 1.0,
                mean_contrast: 1.0,
                mean_structure: 1.0,
                mean_cs: 1.0,
                mean_ssim: 1.0,
                min_ssim: 1.0,
            });
        }
        return MsSsimResult {
            ms_ssim: 1.0,
            scale1_ssim: SsimComponents::PERFECT,
            scales_evaluated: m,
            scales,
            worst_location: None,
            ssim_map: if config.produce_maps {
                vec![1.0f32; n]
            } else {
                Vec::new()
            },
            error_map: if config.produce_maps {
                vec![0.0f32; n]
            } else {
                Vec::new()
            },
        };
    }

    let planes_a = extract_scalar_planes(rgba_a, w, h, config.channel_mode, config.backdrop);
    let planes_b = extract_scalar_planes(rgba_b, w, h, config.channel_mode, config.backdrop);
    let num_planes = planes_a.len();

    if num_planes == 1 {
        return compute_ms_ssim_single_plane(
            &planes_a[0],
            &planes_b[0],
            w,
            h,
            config,
            config.produce_maps,
        );
    }

    // Multi-channel average (RgbMean)
    let mut results = Vec::with_capacity(num_planes);
    for (pa, pb) in planes_a.iter().zip(planes_b.iter()) {
        results.push(compute_ms_ssim_single_plane(
            pa,
            pb,
            w,
            h,
            config,
            config.produce_maps,
        ));
    }

    let inv = 1.0 / num_planes as f64;
    let ms_ssim = results.iter().map(|r| r.ms_ssim).sum::<f64>() * inv;
    let m = results[0].scales_evaluated;

    let mut scales = Vec::with_capacity(m);
    for s_idx in 0..m {
        let base = &results[0].scales[s_idx];
        scales.push(MsSsimScaleMetrics {
            scale_index: base.scale_index,
            width: base.width,
            height: base.height,
            weight: base.weight,
            mean_luminance: results
                .iter()
                .map(|r| r.scales[s_idx].mean_luminance)
                .sum::<f64>()
                * inv,
            mean_contrast: results
                .iter()
                .map(|r| r.scales[s_idx].mean_contrast)
                .sum::<f64>()
                * inv,
            mean_structure: results
                .iter()
                .map(|r| r.scales[s_idx].mean_structure)
                .sum::<f64>()
                * inv,
            mean_cs: results.iter().map(|r| r.scales[s_idx].mean_cs).sum::<f64>() * inv,
            mean_ssim: results
                .iter()
                .map(|r| r.scales[s_idx].mean_ssim)
                .sum::<f64>()
                * inv,
            min_ssim: results
                .iter()
                .map(|r| r.scales[s_idx].min_ssim)
                .fold(f64::INFINITY, f64::min),
        });
    }

    let mut min_s1 = f64::INFINITY;
    let mut worst_loc = None;
    for r in &results {
        if r.scale1_ssim.min_ssim < min_s1 {
            min_s1 = r.scale1_ssim.min_ssim;
            worst_loc = r.worst_location;
        }
    }

    let scale1_ssim = SsimComponents {
        luminance: results.iter().map(|r| r.scale1_ssim.luminance).sum::<f64>() * inv,
        contrast: results.iter().map(|r| r.scale1_ssim.contrast).sum::<f64>() * inv,
        structure: results.iter().map(|r| r.scale1_ssim.structure).sum::<f64>() * inv,
        contrast_structure: results
            .iter()
            .map(|r| r.scale1_ssim.contrast_structure)
            .sum::<f64>()
            * inv,
        ssim: results.iter().map(|r| r.scale1_ssim.ssim).sum::<f64>() * inv,
        min_ssim: min_s1,
        max_ssim: results
            .iter()
            .map(|r| r.scale1_ssim.max_ssim)
            .fold(f64::NEG_INFINITY, f64::max),
        std_dev_ssim: results
            .iter()
            .map(|r| r.scale1_ssim.std_dev_ssim)
            .sum::<f64>()
            * inv,
    };

    let (ssim_map, error_map) = if config.produce_maps {
        let mut sm = Vec::with_capacity(n);
        let mut em = Vec::with_capacity(n);
        for i in 0..n {
            let avg = results
                .iter()
                .map(|r| f64::from(r.ssim_map[i]))
                .sum::<f64>()
                * inv;
            sm.push(avg as f32);
            em.push((1.0 - avg.clamp(0.0, 1.0)) as f32);
        }
        (sm, em)
    } else {
        (Vec::new(), Vec::new())
    };

    MsSsimResult {
        ms_ssim: ms_ssim.clamp(0.0, 1.0),
        scale1_ssim,
        scales_evaluated: m,
        scales,
        worst_location: worst_loc,
        ssim_map,
        error_map,
    }
}

// ============================================================================
// GMSD (Gradient Magnitude Similarity Deviation — Xue et al. 2014)
// ============================================================================

/// Result of Gradient Magnitude Similarity Deviation (GMSD) edge-sharpness analysis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GmsdResult {
    /// Mean Gradient Magnitude Similarity in `[0.0, 1.0]` (`1.0` = identical edge structure).
    pub gms_mean: f64,
    /// Gradient Magnitude Similarity Deviation (`0.0` = identical; higher = sharper localized edge distortion).
    pub gmsd: f64,
    /// Minimum local gradient similarity across the image.
    pub gms_min: f64,
}

impl GmsdResult {
    pub const PERFECT: Self = Self {
        gms_mean: 1.0,
        gmsd: 0.0,
        gms_min: 1.0,
    };
}

/// Compute 3×3 Prewitt gradient magnitude `sqrt(Gx^2 + Gy^2)` at `(x, y)` on a luminance plane.
#[inline]
fn prewitt_grad_mag(plane: &[f64], w: usize, h: usize, x: usize, y: usize) -> f64 {
    let xm = x.saturating_sub(1);
    let xp = (x + 1).min(w - 1);
    let ym = y.saturating_sub(1);
    let yp = (y + 1).min(h - 1);

    let p00 = plane[ym * w + xm];
    let p01 = plane[ym * w + x];
    let p02 = plane[ym * w + xp];
    let p10 = plane[y * w + xm];
    let p12 = plane[y * w + xp];
    let p20 = plane[yp * w + xm];
    let p21 = plane[yp * w + x];
    let p22 = plane[yp * w + xp];

    let gx = (p02 + p12 + p22 - p00 - p10 - p20) / 3.0;
    let gy = (p20 + p21 + p22 - p00 - p01 - p02) / 3.0;
    gx.hypot(gy)
}

/// Compute Xue-Zhang-Mou-Bovik (2014) GMSD over two RGBA8 images (Rec. 709 luma, `T = 170.0`).
pub fn compute_gmsd_rgba8(
    rgba_a: &[u8],
    rgba_b: &[u8],
    width: u32,
    height: u32,
    backdrop: [u8; 3],
) -> GmsdResult {
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if w < 3 || h < 3 || rgba_a.len() < n * 4 || rgba_b.len() < n * 4 {
        return GmsdResult::PERFECT;
    }
    if rgba_a[..n * 4] == rgba_b[..n * 4] {
        return GmsdResult::PERFECT;
    }

    let planes_a = extract_scalar_planes(rgba_a, w, h, SsimChannelMode::Rec709Luma, backdrop);
    let planes_b = extract_scalar_planes(rgba_b, w, h, SsimChannelMode::Rec709Luma, backdrop);
    let la = &planes_a[0];
    let lb = &planes_b[0];

    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut min_gms = f64::INFINITY;
    let count = n as f64;

    for y in 0..h {
        for x in 0..w {
            let ma = prewitt_grad_mag(la, w, h, x, y);
            let mb = prewitt_grad_mag(lb, w, h, x, y);
            let gms = (2.0 * ma * mb + DEFAULT_GMSD_T) / (ma * ma + mb * mb + DEFAULT_GMSD_T);
            sum += gms;
            sum_sq += gms * gms;
            if gms < min_gms {
                min_gms = gms;
            }
        }
    }

    let mean = sum / count;
    let var = (sum_sq / count - mean * mean).max(0.0);
    GmsdResult {
        gms_mean: mean,
        gmsd: var.sqrt(),
        gms_min: min_gms,
    }
}

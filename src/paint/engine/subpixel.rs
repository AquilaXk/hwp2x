//! Analytical 3× horizontal subpixel coverage rasterizer, 5-tap FIR LCD color-fringe filter,
//! and gamma-corrected sRGB alpha blending for crisp small Korean/CJK and Latin text rendering.
//!
//! 100% pure-Rust and WASM-safe with zero unsafe code and deterministic analytical trapezoid
//! integration (no stochastic jitter).

use crate::paint::commands::{FillRule, PaintColor, VectorPath};
use serde::{Deserialize, Serialize};

/// Balanced 5-tap symmetric FIR LCD subpixel filter `[1/16, 4/16, 6/16, 4/16, 1/16]`.
///
/// Suppresses horizontal color fringing on RGB/BGR LCD stripes while strictly conserving total
/// luminance energy (`sum == 1.0` exact in IEEE 754).
pub const LCD_FIR_WEIGHTS_5TAP: [f32; 5] =
    [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];

/// Physical LCD subpixel stripe layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubpixelOrder {
    /// Standard horizontal Red-Green-Blue stripe (most desktop & laptop displays).
    #[default]
    Rgb,
    /// Reversed horizontal Blue-Green-Red stripe.
    Bgr,
    /// Uniform grayscale anti-aliasing (averages 3× horizontal subpixels; ideal for HiDPI or rotated panels).
    Grayscale,
}

/// Configuration for the analytical subpixel LCD rasterizer and gamma-corrected blender.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubpixelRasterConfig {
    pub order: SubpixelOrder,
    /// 5-tap FIR filter kernel applied horizontally in 3× subpixel space.
    pub filter_weights: [f32; 5],
    /// When `true`, uses the exact IEC 61966-2-1 piecewise sRGB EOTF/OETF transfer curve.
    /// When `false`, uses a pure power-law `gamma` exponent (e.g., `1.8` or `2.2`).
    pub use_srgb_transfer: bool,
    /// Power-law gamma exponent used when `use_srgb_transfer` is `false` (default `2.2`).
    pub gamma: f32,
    /// Adaptive Bezier flattening tolerance in CSS/device pixels (default `0.08`).
    pub flatten_tolerance: f64,
}

impl Default for SubpixelRasterConfig {
    fn default() -> Self {
        Self {
            order: SubpixelOrder::Rgb,
            filter_weights: LCD_FIR_WEIGHTS_5TAP,
            use_srgb_transfer: true,
            gamma: 2.2,
            flatten_tolerance: 0.08,
        }
    }
}

impl SubpixelRasterConfig {
    pub fn rgb() -> Self {
        Self::default()
    }

    pub fn bgr() -> Self {
        Self {
            order: SubpixelOrder::Bgr,
            ..Self::default()
        }
    }

    pub fn grayscale() -> Self {
        Self {
            order: SubpixelOrder::Grayscale,
            ..Self::default()
        }
    }

    pub fn with_power_gamma(mut self, gamma: f32) -> Self {
        self.use_srgb_transfer = false;
        self.gamma = if gamma.is_finite() && gamma > 0.05 {
            gamma
        } else {
            2.2
        };
        self
    }

    /// Sum of the 5-tap FIR filter weights (equals `1.0` for energy-conserving kernels).
    pub fn filter_weight_sum(&self) -> f32 {
        self.filter_weights.iter().copied().sum()
    }
}

/// Result of analytical 3× horizontal subpixel rasterization and 5-tap FIR filtering.
#[derive(Debug, Clone, PartialEq)]
pub struct SubpixelCoverageMask {
    pub width: u32,
    pub height: u32,
    /// Raw analytical area coverage on the `(width * 3) × height` subpixel grid (`[0.0, 1.0]`).
    pub raw_subpixels: Vec<f32>,
    /// Filtered per-pixel `[R, G, B]` subpixel coverages (`width * height` entries, each in `[0.0, 1.0]`).
    pub filtered_rgb: Vec<[f32; 3]>,
}

impl SubpixelCoverageMask {
    #[inline]
    pub fn pixel_coverage(&self, x: u32, y: u32) -> [f32; 3] {
        if x < self.width && y < self.height {
            self.filtered_rgb[(y as usize) * (self.width as usize) + (x as usize)]
        } else {
            [0.0, 0.0, 0.0]
        }
    }

    /// Sum of all raw subpixel coverage values (total geometric ink area in subpixels).
    pub fn total_raw_energy(&self) -> f64 {
        self.raw_subpixels.iter().map(|&v| f64::from(v)).sum()
    }

    /// Sum of all filtered `[R, G, B]` subpixel coverages across the mask.
    pub fn total_filtered_energy(&self) -> f64 {
        self.filtered_rgb
            .iter()
            .map(|c| f64::from(c[0]) + f64::from(c[1]) + f64::from(c[2]))
            .sum()
    }
}

/// Simple RGBA8 framebuffer for subpixel LCD compositing and verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubpixelSurface {
    pub width: u32,
    pub height: u32,
    /// Row-major tightly packed `[R, G, B, A]` pixels (`len == width * height * 4`).
    pub pixels: Vec<u8>,
}

impl SubpixelSurface {
    pub fn new(width: u32, height: u32, background: PaintColor) -> Self {
        let count = (width as usize).saturating_mul(height as usize);
        let mut pixels = Vec::with_capacity(count.saturating_mul(4));
        for _ in 0..count {
            pixels.extend_from_slice(&[background.r, background.g, background.b, background.a]);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[off],
            self.pixels[off + 1],
            self.pixels[off + 2],
            self.pixels[off + 3],
        ]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.pixels[off..off + 4].copy_from_slice(&rgba);
    }

    /// Composite a [`SubpixelCoverageMask`] onto this surface at `(origin_x, origin_y)` using
    /// gamma-corrected per-channel sRGB alpha blending.
    pub fn blend_mask(
        &mut self,
        origin_x: i32,
        origin_y: i32,
        mask: &SubpixelCoverageMask,
        color: PaintColor,
        config: &SubpixelRasterConfig,
    ) {
        if color.a == 0 || mask.width == 0 || mask.height == 0 {
            return;
        }
        for my in 0..mask.height {
            let dy = origin_y.saturating_add(my as i32);
            if dy < 0 || dy >= self.height as i32 {
                continue;
            }
            let row_src = (my as usize) * (mask.width as usize);
            let row_dst = (dy as usize) * (self.width as usize);
            for mx in 0..mask.width {
                let dx = origin_x.saturating_add(mx as i32);
                if dx < 0 || dx >= self.width as i32 {
                    continue;
                }
                let cov = mask.filtered_rgb[row_src + mx as usize];
                if cov[0] <= 0.0 && cov[1] <= 0.0 && cov[2] <= 0.0 {
                    continue;
                }
                let off = (row_dst + dx as usize) * 4;
                let dst = [
                    self.pixels[off],
                    self.pixels[off + 1],
                    self.pixels[off + 2],
                    self.pixels[off + 3],
                ];
                let out = blend_subpixel_rgb(dst, color, cov, config);
                self.pixels[off..off + 4].copy_from_slice(&out);
            }
        }
    }

    /// Rasterize `path` analytically at 3× horizontal subpixel resolution and blend onto this surface.
    pub fn rasterize_and_blend_path(
        &mut self,
        path: &VectorPath,
        fill_rule: FillRule,
        color: PaintColor,
        config: &SubpixelRasterConfig,
    ) -> SubpixelCoverageMask {
        let mask = rasterize_path_subpixel(path, fill_rule, self.width, self.height, config);
        self.blend_mask(0, 0, &mask, color, config);
        mask
    }
}

/// Exact IEC 61966-2-1 sRGB EOTF (sRGB `[0, 1]` -> linear light `[0, 1]`).
#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact IEC 61966-2-1 sRGB OETF (linear light `[0, 1]` -> sRGB `[0, 1]`).
#[inline]
pub fn linear_to_srgb(l: f32) -> f32 {
    let l = l.clamp(0.0, 1.0);
    if l <= 0.003_130_8 {
        12.92 * l
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn to_linear_channel(u: u8, config: &SubpixelRasterConfig) -> f32 {
    let norm = f32::from(u) / 255.0;
    if config.use_srgb_transfer {
        srgb_to_linear(norm)
    } else {
        norm.clamp(0.0, 1.0).powf(config.gamma)
    }
}

#[inline]
fn from_linear_channel(lin: f32, config: &SubpixelRasterConfig) -> u8 {
    let encoded = if config.use_srgb_transfer {
        linear_to_srgb(lin)
    } else {
        lin.clamp(0.0, 1.0).powf(1.0 / config.gamma)
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Gamma-corrected per-channel LCD RGB alpha blend of `fg` with subpixel coverages `cov_rgb`
/// over destination `dst_rgba`.
#[inline]
pub fn blend_subpixel_rgb(
    dst_rgba: [u8; 4],
    fg: PaintColor,
    cov_rgb: [f32; 3],
    config: &SubpixelRasterConfig,
) -> [u8; 4] {
    let fg_a = f32::from(fg.a) / 255.0;
    let ar = (cov_rgb[0].clamp(0.0, 1.0) * fg_a).clamp(0.0, 1.0);
    let ag = (cov_rgb[1].clamp(0.0, 1.0) * fg_a).clamp(0.0, 1.0);
    let ab = (cov_rgb[2].clamp(0.0, 1.0) * fg_a).clamp(0.0, 1.0);

    let fg_lin = [
        to_linear_channel(fg.r, config),
        to_linear_channel(fg.g, config),
        to_linear_channel(fg.b, config),
    ];
    let dst_lin = [
        to_linear_channel(dst_rgba[0], config),
        to_linear_channel(dst_rgba[1], config),
        to_linear_channel(dst_rgba[2], config),
    ];

    let out_r = from_linear_channel(fg_lin[0] * ar + dst_lin[0] * (1.0 - ar), config);
    let out_g = from_linear_channel(fg_lin[1] * ag + dst_lin[1] * (1.0 - ag), config);
    let out_b = from_linear_channel(fg_lin[2] * ab + dst_lin[2] * (1.0 - ab), config);

    let dst_a = f32::from(dst_rgba[3]) / 255.0;
    let avg_a = (ar + ag + ab) / 3.0;
    let out_a = ((avg_a + dst_a * (1.0 - avg_a)) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8;

    [out_r, out_g, out_b, out_a]
}

/// Apply a 5-tap symmetric FIR LCD filter horizontally across a single row of 3× subpixel samples.
///
/// Out-of-bounds subpixels beyond `[0, raw.len())` are zero-padded so glyph edges never acquire
/// spurious border halos.
pub fn filter_subpixel_row(raw: &[f32], weights: &[f32; 5], out: &mut [f32]) {
    let n = raw.len().min(out.len());
    for (i, slot) in out.iter_mut().enumerate().take(n) {
        let mut acc = 0.0f32;
        for (tap, &w) in weights.iter().enumerate() {
            let offset = tap as isize - 2;
            let src_idx = i as isize + offset;
            if src_idx >= 0 && (src_idx as usize) < raw.len() {
                acc += raw[src_idx as usize] * w;
            }
        }
        *slot = acc.clamp(0.0, 1.0);
    }
}

/// Directed edge segment in 3× horizontally oversampled subpixel coordinates (`y0 < y1`).
#[derive(Debug, Clone, Copy)]
struct SubEdge {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    /// Winding direction: `+1.0` for downward edges (`orig_y1 > orig_y0`), `-1.0` for upward.
    dir: f64,
}

/// Analytically rasterize `path` onto a `(width * 3) × height` subpixel coverage grid and apply
/// the configured 5-tap FIR LCD filter.
pub fn rasterize_path_subpixel(
    path: &VectorPath,
    fill_rule: FillRule,
    width: u32,
    height: u32,
    config: &SubpixelRasterConfig,
) -> SubpixelCoverageMask {
    let w = width as usize;
    let h = height as usize;
    let sub_w = w.saturating_mul(3);
    if w == 0 || h == 0 || path.is_empty() {
        return SubpixelCoverageMask {
            width,
            height,
            raw_subpixels: vec![0.0; sub_w.saturating_mul(h)],
            filtered_rgb: vec![[0.0; 3]; w.saturating_mul(h)],
        };
    }

    let tol = if config.flatten_tolerance.is_finite() && config.flatten_tolerance > 1e-4 {
        config.flatten_tolerance
    } else {
        0.08
    };
    let contours = path.flatten(tol);
    let mut edges: Vec<SubEdge> = Vec::new();
    let h_f64 = h as f64;

    for contour in contours {
        if contour.len() < 2 {
            continue;
        }
        let n = contour.len();
        for i in 0..n {
            let a = contour[i];
            let b = contour[(i + 1) % n];
            if !a.0.is_finite() || !a.1.is_finite() || !b.0.is_finite() || !b.1.is_finite() {
                continue;
            }
            let dy = b.1 - a.1;
            if dy.abs() <= 1e-12 {
                continue;
            }
            let (x0, y0, x1, y1, dir) = if dy > 0.0 {
                (a.0 * 3.0, a.1, b.0 * 3.0, b.1, 1.0)
            } else {
                (b.0 * 3.0, b.1, a.0 * 3.0, a.1, -1.0)
            };
            if y1 <= 0.0 || y0 >= h_f64 {
                continue;
            }
            edges.push(SubEdge {
                x0,
                y0,
                x1,
                y1,
                dir,
            });
        }
    }

    let mut raw_subpixels = vec![0.0f32; sub_w * h];
    let mut area = vec![0.0f64; sub_w];
    let mut cover = vec![0.0f64; sub_w + 1];
    let mut splits: Vec<f64> = Vec::with_capacity(16);
    let sub_w_f64 = sub_w as f64;

    for row in 0..h {
        let ry0 = row as f64;
        let ry1 = ry0 + 1.0;

        area.fill(0.0);
        cover.fill(0.0);

        for edge in &edges {
            if edge.y1 <= ry0 || edge.y0 >= ry1 {
                continue;
            }
            let cy0 = edge.y0.max(ry0);
            let cy1 = edge.y1.min(ry1);
            let seg_dy = cy1 - cy0;
            if seg_dy <= 1e-12 {
                continue;
            }
            let inv_dy = 1.0 / (edge.y1 - edge.y0);
            let cx0 = edge.x0 + (edge.x1 - edge.x0) * ((cy0 - edge.y0) * inv_dy);
            let cx1 = edge.x0 + (edge.x1 - edge.x0) * ((cy1 - edge.y0) * inv_dy);
            let signed_dy = edge.dir * seg_dy;
            let dx = cx1 - cx0;

            if dx.abs() <= 1e-12 {
                accumulate_cell(cx0, signed_dy, sub_w, &mut area, &mut cover);
            } else {
                splits.clear();
                splits.push(0.0);
                splits.push(1.0);
                let x_lo = cx0.min(cx1);
                let x_hi = cx0.max(cx1);
                let k_start = (x_lo.floor() as i64 + 1).max(0);
                let k_end = (x_hi.ceil() as i64 - 1).min(sub_w as i64);
                for k in k_start..=k_end {
                    let t = (k as f64 - cx0) / dx;
                    if t > 1e-12 && t < 1.0 - 1e-12 {
                        splits.push(t);
                    }
                }
                splits.sort_by(f64::total_cmp);
                for pair in splits.windows(2) {
                    let t0 = pair[0];
                    let t1 = pair[1];
                    let dt = t1 - t0;
                    if dt <= 1e-12 {
                        continue;
                    }
                    let sx0 = cx0 + dx * t0;
                    let sx1 = cx0 + dx * t1;
                    let mid_x = 0.5 * (sx0 + sx1);
                    accumulate_cell(mid_x, signed_dy * dt, sub_w, &mut area, &mut cover);
                }
            }
        }

        let row_out = &mut raw_subpixels[row * sub_w..(row + 1) * sub_w];
        let mut winding = 0.0f64;
        for sx in 0..sub_w {
            winding += cover[sx];
            let cell_w = winding + area[sx];
            let cov = match fill_rule {
                FillRule::NonZero => cell_w.abs().clamp(0.0, 1.0),
                FillRule::EvenOdd => {
                    let m = cell_w.abs() % 2.0;
                    let folded = if m > 1.0 { 2.0 - m } else { m };
                    folded.clamp(0.0, 1.0)
                }
            };
            row_out[sx] = cov as f32;
        }
    }

    let mut filtered_rgb = vec![[0.0f32; 3]; w * h];
    let mut row_filtered = vec![0.0f32; sub_w];
    for row in 0..h {
        let raw_row = &raw_subpixels[row * sub_w..(row + 1) * sub_w];
        let dst_row = &mut filtered_rgb[row * w..(row + 1) * w];
        match config.order {
            SubpixelOrder::Rgb => {
                filter_subpixel_row(raw_row, &config.filter_weights, &mut row_filtered);
                for x in 0..w {
                    dst_row[x] = [
                        row_filtered[x * 3],
                        row_filtered[x * 3 + 1],
                        row_filtered[x * 3 + 2],
                    ];
                }
            }
            SubpixelOrder::Bgr => {
                filter_subpixel_row(raw_row, &config.filter_weights, &mut row_filtered);
                for x in 0..w {
                    dst_row[x] = [
                        row_filtered[x * 3 + 2],
                        row_filtered[x * 3 + 1],
                        row_filtered[x * 3],
                    ];
                }
            }
            SubpixelOrder::Grayscale => {
                for x in 0..w {
                    let avg = (raw_row[x * 3] + raw_row[x * 3 + 1] + raw_row[x * 3 + 2]) / 3.0;
                    dst_row[x] = [avg, avg, avg];
                }
            }
        }
    }

    // Keep unused sub_w_f64 warning away if optimized out.
    let _ = sub_w_f64;

    SubpixelCoverageMask {
        width,
        height,
        raw_subpixels,
        filtered_rgb,
    }
}

#[inline]
fn accumulate_cell(mid_x: f64, signed_dy: f64, sub_w: usize, area: &mut [f64], cover: &mut [f64]) {
    if mid_x < 0.0 {
        cover[0] += signed_dy;
    } else if mid_x < sub_w as f64 {
        let ix = mid_x.floor() as usize;
        let local_x = mid_x - ix as f64;
        area[ix] += signed_dy * (1.0 - local_x);
        cover[ix + 1] += signed_dy;
    }
}

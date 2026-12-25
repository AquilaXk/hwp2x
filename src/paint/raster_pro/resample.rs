//! High-precision premultiplied-alpha-aware image resampling engine.
//!
//! All interpolation kernels operate on premultiplied linear-weight RGBA tuples
//! (`[R*A, G*A, B*A, A]`) during separable horizontal and vertical passes, then
//! unpremultiply back to straight RGBA8 so transparent PNG/GIF edges never develop
//! dark fringes or halos.

use crate::paint::raster_pro::{RasterError, RasterResult};
use std::f32::consts::PI;

/// Maximum pixel count permitted for a single raster image (`64,000,000` px = 256 MiB RGBA8).
pub const MAX_IMAGE_PIXELS: usize = 64_000_000;

/// Maximum width or height along a single axis to guard against degenerate allocations.
pub const MAX_IMAGE_DIM: u32 = 32_768;

/// Validate `(width, height)` against zero, `MAX_IMAGE_DIM`, and `MAX_IMAGE_PIXELS`.
/// Returns total pixel count (`width * height`) on success.
pub fn validate_image_dimensions(width: u32, height: u32) -> RasterResult<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return Err(RasterError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_IMAGE_PIXELS,
        });
    }
    let pixels =
        (width as usize)
            .checked_mul(height as usize)
            .ok_or(RasterError::InvalidDimensions {
                width,
                height,
                max_pixels: MAX_IMAGE_PIXELS,
            })?;
    if pixels > MAX_IMAGE_PIXELS {
        return Err(RasterError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_IMAGE_PIXELS,
        });
    }
    Ok(pixels)
}

/// Straight-alpha 8-bit-per-channel RGBA raster image (`[R, G, B, A]` row-major).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaImage {
    /// Allocate a transparent black (`[0, 0, 0, 0]`) RGBA image after validating dimensions.
    pub fn new(width: u32, height: u32) -> RasterResult<Self> {
        let pixels = validate_image_dimensions(width, height)?;
        let byte_len = pixels
            .checked_mul(4)
            .ok_or(RasterError::InvalidDimensions {
                width,
                height,
                max_pixels: MAX_IMAGE_PIXELS,
            })?;
        Ok(Self {
            width,
            height,
            data: vec![0u8; byte_len],
        })
    }

    /// Construct an image from an existing RGBA8 buffer, validating bounds and exact length.
    pub fn from_rgba(width: u32, height: u32, data: Vec<u8>) -> RasterResult<Self> {
        let pixels = validate_image_dimensions(width, height)?;
        let expected = pixels
            .checked_mul(4)
            .ok_or(RasterError::InvalidDimensions {
                width,
                height,
                max_pixels: MAX_IMAGE_PIXELS,
            })?;
        if data.len() != expected {
            return Err(RasterError::BufferLengthMismatch {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Create a uniform solid-color image of dimensions `(width, height)`.
    pub fn from_solid(width: u32, height: u32, rgba: [u8; 4]) -> RasterResult<Self> {
        let pixels = validate_image_dimensions(width, height)?;
        let mut data = Vec::with_capacity(pixels * 4);
        for _ in 0..pixels {
            data.extend_from_slice(&rgba);
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Read a pixel at `(x, y)`, returning `None` if out of bounds.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some([
            self.data[off],
            self.data[off + 1],
            self.data[off + 2],
            self.data[off + 3],
        ])
    }

    /// Write a pixel at `(x, y)` if in bounds.
    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let off = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
            self.data[off..off + 4].copy_from_slice(&rgba);
        }
    }

    /// Total number of pixels (`width * height`).
    #[inline]
    pub fn pixel_count(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// Convert straight RGBA8 pixels to normalized premultiplied `f32` tuples `[R*A, G*A, B*A, A]`.
    pub(crate) fn to_premultiplied_f32(&self) -> Vec<[f32; 4]> {
        let mut out = Vec::with_capacity(self.pixel_count());
        const INV_255: f32 = 1.0 / 255.0;
        for px in self.data.as_chunks::<4>().0 {
            let a = f32::from(px[3]) * INV_255;
            if a == 0.0 {
                out.push([0.0, 0.0, 0.0, 0.0]);
            } else {
                let scale = a * INV_255;
                out.push([
                    f32::from(px[0]) * scale,
                    f32::from(px[1]) * scale,
                    f32::from(px[2]) * scale,
                    a,
                ]);
            }
        }
        out
    }

    /// Convert normalized premultiplied `f32` tuples back to straight RGBA8 without dark halos.
    pub(crate) fn from_premultiplied_f32(
        width: u32,
        height: u32,
        premul: &[[f32; 4]],
    ) -> RasterResult<Self> {
        let pixels = validate_image_dimensions(width, height)?;
        if premul.len() != pixels {
            return Err(RasterError::BufferLengthMismatch {
                expected: pixels * 4,
                actual: premul.len() * 4,
            });
        }
        let mut data = Vec::with_capacity(pixels * 4);
        for &[pr, pg, pb, pa] in premul {
            let a = pa.clamp(0.0, 1.0);
            let a_u8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
            if a_u8 == 0 || a <= 1e-6 {
                data.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let inv_a = 255.0 / a;
                let r = (pr * inv_a).round().clamp(0.0, 255.0) as u8;
                let g = (pg * inv_a).round().clamp(0.0, 255.0) as u8;
                let b = (pb * inv_a).round().clamp(0.0, 255.0) as u8;
                data.extend_from_slice(&[r, g, b, a_u8]);
            }
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }
}

/// Resampling kernel selection for [`resample_image`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResampleFilter {
    /// Nearest-neighbor point sampling (pixel-art / crisp magnification).
    Nearest,
    /// Separable bilinear (triangle, radius 1) interpolation.
    Bilinear,
    /// Iterative 2× premultiplied box mipmap pyramid + final bilinear pass for alias-free downscaling.
    BoxMipmap,
    /// Catmull-Rom bicubic spline (`B = 0, C = 0.5`, radius 2) — sharp photographic scaling.
    CatmullRom,
    /// Mitchell-Netravali bicubic filter (`B = 1/3, C = 1/3`, radius 2) — balanced ringing/blur.
    MitchellNetravali,
    /// Lanczos-3 windowed sinc (`a = 3`, radius 3) — highest-precision print/document resampling.
    Lanczos3,
}

/// Resample `src` to `(dst_width, dst_height)` using premultiplied-alpha separable filtering.
pub fn resample_image(
    src: &RgbaImage,
    dst_width: u32,
    dst_height: u32,
    filter: ResampleFilter,
) -> RasterResult<RgbaImage> {
    validate_image_dimensions(src.width, src.height)?;
    validate_image_dimensions(dst_width, dst_height)?;

    if src.width == dst_width && src.height == dst_height {
        return Ok(src.clone());
    }

    match filter {
        ResampleFilter::Nearest => resample_nearest(src, dst_width, dst_height),
        ResampleFilter::BoxMipmap => resample_box_mipmap(src, dst_width, dst_height),
        ResampleFilter::Bilinear => {
            resample_separable_premul(src, dst_width, dst_height, 1.0, kernel_triangle)
        }
        ResampleFilter::CatmullRom => {
            resample_separable_premul(src, dst_width, dst_height, 2.0, kernel_catmull_rom)
        }
        ResampleFilter::MitchellNetravali => {
            resample_separable_premul(src, dst_width, dst_height, 2.0, kernel_mitchell_netravali)
        }
        ResampleFilter::Lanczos3 => {
            resample_separable_premul(src, dst_width, dst_height, 3.0, kernel_lanczos3)
        }
    }
}

/// Fast nearest-neighbor resampling directly on straight RGBA8 pixels.
fn resample_nearest(src: &RgbaImage, dst_width: u32, dst_height: u32) -> RasterResult<RgbaImage> {
    let mut dst = RgbaImage::new(dst_width, dst_height)?;
    let sw = src.width as usize;
    let sh = src.height as usize;
    let dw = dst_width as usize;
    let dh = dst_height as usize;

    let mut x_map = Vec::with_capacity(dw);
    for dx in 0..dw {
        let sx = (((dx as f64 + 0.5) * (sw as f64) / (dw as f64)).floor() as usize).min(sw - 1);
        x_map.push(sx * 4);
    }

    for dy in 0..dh {
        let sy = (((dy as f64 + 0.5) * (sh as f64) / (dh as f64)).floor() as usize).min(sh - 1);
        let src_row = sy * sw * 4;
        let dst_row = dy * dw * 4;
        for (dx, &sx_off) in x_map.iter().enumerate() {
            let s = src_row + sx_off;
            let d = dst_row + dx * 4;
            dst.data[d..d + 4].copy_from_slice(&src.data[s..s + 4]);
        }
    }
    Ok(dst)
}

/// Iterative 2× premultiplied box mipmap pyramid reduction followed by separable bilinear finish.
///
/// Repeatedly halves any axis that exceeds `2 * dst_dim` using area-exact premultiplied box
/// averaging (including odd trailing texels with exact fractional coverage weights), eliminating
/// high-frequency Moiré aliasing on steep downscales (e.g. 4000 px photo → 120 px thumbnail).
fn resample_box_mipmap(
    src: &RgbaImage,
    dst_width: u32,
    dst_height: u32,
) -> RasterResult<RgbaImage> {
    let mut cur_w = src.width as usize;
    let mut cur_h = src.height as usize;
    let dw = dst_width as usize;
    let dh = dst_height as usize;

    let mut buf = src.to_premultiplied_f32();

    // Iteratively halve along whichever axes are >= 2× larger than the target.
    while cur_w / 2 >= dw || cur_h / 2 >= dh {
        let next_w = if cur_w / 2 >= dw {
            (cur_w / 2).max(1)
        } else {
            cur_w
        };
        let next_h = if cur_h / 2 >= dh {
            (cur_h / 2).max(1)
        } else {
            cur_h
        };

        if next_w != cur_w {
            buf = halve_horizontal_box(&buf, cur_w, cur_h, next_w);
            cur_w = next_w;
        }
        if next_h != cur_h {
            buf = halve_vertical_box(&buf, cur_w, cur_h, next_h);
            cur_h = next_h;
        }
    }

    if cur_w == dw && cur_h == dh {
        return RgbaImage::from_premultiplied_f32(dst_width, dst_height, &buf);
    }

    // Final separable bilinear pass from the closest mip level to exact `(dst_width, dst_height)`.
    let final_buf = resample_premul_buffer(&buf, cur_w, cur_h, dw, dh, 1.0, kernel_triangle);
    RgbaImage::from_premultiplied_f32(dst_width, dst_height, &final_buf)
}

/// Halve width by 2× (handling odd source widths with exact polyphase 3-tap area weights).
fn halve_horizontal_box(
    src: &[[f32; 4]],
    src_w: usize,
    height: usize,
    dst_w: usize,
) -> Vec<[f32; 4]> {
    let mut out = vec![[0.0f32; 4]; dst_w * height];
    let odd = (src_w & 1) == 1;
    let inv_src_w = 1.0 / (src_w as f32);

    for y in 0..height {
        let srow = y * src_w;
        let drow = y * dst_w;
        if !odd {
            for dx in 0..dst_w {
                let p0 = src[srow + dx * 2];
                let p1 = src[srow + dx * 2 + 1];
                out[drow + dx] = [
                    0.5 * (p0[0] + p1[0]),
                    0.5 * (p0[1] + p1[1]),
                    0.5 * (p0[2] + p1[2]),
                    0.5 * (p0[3] + p1[3]),
                ];
            }
        } else {
            // Exact polyphase box filter mapping `2*dst_w + 1` texels onto `dst_w` output texels.
            for dx in 0..dst_w {
                let w0 = (dst_w - dx) as f32 * inv_src_w;
                let w1 = (dst_w as f32) * inv_src_w;
                let w2 = (dx + 1) as f32 * inv_src_w;
                let p0 = src[srow + dx * 2];
                let p1 = src[srow + dx * 2 + 1];
                let p2 = src[srow + dx * 2 + 2];
                out[drow + dx] = [
                    p0[0] * w0 + p1[0] * w1 + p2[0] * w2,
                    p0[1] * w0 + p1[1] * w1 + p2[1] * w2,
                    p0[2] * w0 + p1[2] * w1 + p2[2] * w2,
                    p0[3] * w0 + p1[3] * w1 + p2[3] * w2,
                ];
            }
        }
    }
    out
}

/// Halve height by 2× (handling odd source heights with exact polyphase 3-tap area weights).
fn halve_vertical_box(src: &[[f32; 4]], width: usize, src_h: usize, dst_h: usize) -> Vec<[f32; 4]> {
    let mut out = vec![[0.0f32; 4]; width * dst_h];
    let odd = (src_h & 1) == 1;
    let inv_src_h = 1.0 / (src_h as f32);

    for dy in 0..dst_h {
        let drow = dy * width;
        if !odd {
            let r0 = (dy * 2) * width;
            let r1 = (dy * 2 + 1) * width;
            for x in 0..width {
                let p0 = src[r0 + x];
                let p1 = src[r1 + x];
                out[drow + x] = [
                    0.5 * (p0[0] + p1[0]),
                    0.5 * (p0[1] + p1[1]),
                    0.5 * (p0[2] + p1[2]),
                    0.5 * (p0[3] + p1[3]),
                ];
            }
        } else {
            let w0 = (dst_h - dy) as f32 * inv_src_h;
            let w1 = (dst_h as f32) * inv_src_h;
            let w2 = (dy + 1) as f32 * inv_src_h;
            let r0 = (dy * 2) * width;
            let r1 = (dy * 2 + 1) * width;
            let r2 = (dy * 2 + 2) * width;
            for x in 0..width {
                let p0 = src[r0 + x];
                let p1 = src[r1 + x];
                let p2 = src[r2 + x];
                out[drow + x] = [
                    p0[0] * w0 + p1[0] * w1 + p2[0] * w2,
                    p0[1] * w0 + p1[1] * w1 + p2[1] * w2,
                    p0[2] * w0 + p1[2] * w1 + p2[2] * w2,
                    p0[3] * w0 + p1[3] * w1 + p2[3] * w2,
                ];
            }
        }
    }
    out
}

/// Precomputed 1D normalized convolution taps for a single output coordinate.
struct FilterTapRow {
    start_idx: usize,
    weights: Vec<f32>,
}

/// Build a 1D separable filter weight table mapping `src_len` → `dst_len`.
///
/// Automatically widens support by `src_len / dst_len` when downscaling for anti-aliasing,
/// and normalizes every tap row to sum strictly to `1.0` for exact uniform-color invariance.
fn build_weight_table(
    src_len: usize,
    dst_len: usize,
    base_radius: f32,
    kernel: fn(f32) -> f32,
) -> Vec<FilterTapRow> {
    let ratio = (src_len as f64) / (dst_len as f64);
    let filter_scale = ratio.max(1.0);
    let support = (f64::from(base_radius) * filter_scale).max(0.5);
    let inv_filter_scale = 1.0 / filter_scale;

    let mut table = Vec::with_capacity(dst_len);
    for dst_i in 0..dst_len {
        let center = (dst_i as f64 + 0.5) * ratio - 0.5;
        let left = (center - support).ceil().max(0.0) as isize;
        let right = (center + support).floor().min((src_len as f64) - 1.0) as isize;

        if right < left {
            let clamped = center.round().clamp(0.0, (src_len - 1) as f64) as usize;
            table.push(FilterTapRow {
                start_idx: clamped,
                weights: vec![1.0],
            });
            continue;
        }

        let start = left as usize;
        let count = (right - left + 1) as usize;
        let mut weights = Vec::with_capacity(count);
        let mut sum = 0.0f64;

        for k in 0..count {
            let src_i = start + k;
            let dist = ((src_i as f64) - center) * inv_filter_scale;
            let w = f64::from(kernel(dist as f32));
            weights.push(w);
            sum += w;
        }

        let norm_weights: Vec<f32> = if sum.abs() > 1e-12 {
            let inv_sum = 1.0 / sum;
            weights.into_iter().map(|w| (w * inv_sum) as f32).collect()
        } else {
            let mut fallback = vec![0.0f32; count];
            let nearest = (center.round() as isize - left).clamp(0, (count - 1) as isize) as usize;
            fallback[nearest] = 1.0;
            fallback
        };

        table.push(FilterTapRow {
            start_idx: start,
            weights: norm_weights,
        });
    }
    table
}

/// Separable horizontal + vertical resampling on a premultiplied `f32` image buffer.
fn resample_premul_buffer(
    src: &[[f32; 4]],
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    base_radius: f32,
    kernel: fn(f32) -> f32,
) -> Vec<[f32; 4]> {
    let h_table = build_weight_table(src_w, dst_w, base_radius, kernel);
    let v_table = build_weight_table(src_h, dst_h, base_radius, kernel);

    // Pass 1: Horizontal (`src_w × src_h` -> `dst_w × src_h`)
    let mut horiz = vec![[0.0f32; 4]; dst_w * src_h];
    if src_w == dst_w {
        horiz.copy_from_slice(src);
    } else {
        for y in 0..src_h {
            let srow = y * src_w;
            let hrow = y * dst_w;
            for (dx, tap) in h_table.iter().enumerate() {
                let mut acc = [0.0f32; 4];
                let base = srow + tap.start_idx;
                for (k, &w) in tap.weights.iter().enumerate() {
                    let p = src[base + k];
                    acc[0] += p[0] * w;
                    acc[1] += p[1] * w;
                    acc[2] += p[2] * w;
                    acc[3] += p[3] * w;
                }
                horiz[hrow + dx] = acc;
            }
        }
    }

    if src_h == dst_h {
        return horiz;
    }

    // Pass 2: Vertical (`dst_w × src_h` -> `dst_w × dst_h`)
    let mut dst = vec![[0.0f32; 4]; dst_w * dst_h];
    for (dy, tap) in v_table.iter().enumerate() {
        let drow = dy * dst_w;
        for (k, &w) in tap.weights.iter().enumerate() {
            let hrow = (tap.start_idx + k) * dst_w;
            for dx in 0..dst_w {
                let p = horiz[hrow + dx];
                let out = &mut dst[drow + dx];
                out[0] += p[0] * w;
                out[1] += p[1] * w;
                out[2] += p[2] * w;
                out[3] += p[3] * w;
            }
        }
    }
    dst
}

fn resample_separable_premul(
    src: &RgbaImage,
    dst_width: u32,
    dst_height: u32,
    base_radius: f32,
    kernel: fn(f32) -> f32,
) -> RasterResult<RgbaImage> {
    let premul = src.to_premultiplied_f32();
    let resampled = resample_premul_buffer(
        &premul,
        src.width as usize,
        src.height as usize,
        dst_width as usize,
        dst_height as usize,
        base_radius,
        kernel,
    );
    RgbaImage::from_premultiplied_f32(dst_width, dst_height, &resampled)
}

/// Bilinear triangle kernel (support `|x| < 1`).
#[inline]
fn kernel_triangle(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1.0 { 1.0 - ax } else { 0.0 }
}

/// Cubic B-C family kernel (Mitchell & Netravali, SIGGRAPH 1988, support `|x| < 2`).
#[inline]
fn cubic_bc(x: f32, b: f32, c: f32) -> f32 {
    let ax = x.abs();
    if ax < 1.0 {
        ((12.0 - 9.0 * b - 6.0 * c) * ax * ax * ax
            + (-18.0 + 12.0 * b + 6.0 * c) * ax * ax
            + (6.0 - 2.0 * b))
            / 6.0
    } else if ax < 2.0 {
        ((-b - 6.0 * c) * ax * ax * ax
            + (6.0 * b + 30.0 * c) * ax * ax
            + (-12.0 * b - 48.0 * c) * ax
            + (8.0 * b + 24.0 * c))
            / 6.0
    } else {
        0.0
    }
}

/// Catmull-Rom bicubic spline (`B = 0, C = 0.5`).
#[inline]
fn kernel_catmull_rom(x: f32) -> f32 {
    cubic_bc(x, 0.0, 0.5)
}

/// Mitchell-Netravali bicubic filter (`B = 1/3, C = 1/3`).
#[inline]
fn kernel_mitchell_netravali(x: f32) -> f32 {
    cubic_bc(x, 1.0 / 3.0, 1.0 / 3.0)
}

/// Normalized sinc function `sin(pi * x) / (pi * x)`.
#[inline]
fn sinc(x: f32) -> f32 {
    if x.abs() < 1e-6 {
        1.0
    } else {
        let px = PI * x;
        px.sin() / px
    }
}

/// Lanczos-3 windowed sinc kernel (`a = 3`, support `|x| < 3`).
#[inline]
fn kernel_lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 3.0 {
        sinc(ax) * sinc(ax / 3.0)
    } else {
        0.0
    }
}

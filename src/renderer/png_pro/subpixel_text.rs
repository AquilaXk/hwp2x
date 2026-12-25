//! HiDPI LCD subpixel text glyph rasterizer, 5-tap FIR color-fringe filter,
//! gamma-corrected linear-light premultiplied compositing, and 2×/4× supersample downsampling.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! - **IEC 61966-2-1 sRGB ↔ Linear LUTs**: Precomputed 256-entry `sRGB -> 12-bit linear` (`0..=4095`)
//!   and 4096-entry `12-bit linear -> sRGB` (`0..=255`) tables initialized lazily via [`OnceLock`].
//! - **LCD Subpixel Geometry**: Supports horizontal RGB/BGR (3× horizontal subpixel rasterization),
//!   vertical V-RGB/V-BGR (3× vertical subpixel rasterization), and grayscale AA.
//! - **5-Tap Color-Fringe FIR Filter**: Balanced Gibson/FreeType-style integer kernel
//!   `[0x10, 0x40, 0x60, 0x40, 0x10] / 256` (sum = 256) with light and legacy presets.
//! - **Supersample Downsampler**: 2× and 4× Box and separable Mitchell-Netravali (`B = 1/3, C = 1/3`)
//!   downsampling in either linear-light or sRGB premultiplied RGBA space.

use crate::paint::{FillRule, PaintColor, Transform2D, VectorPath};
use crate::renderer::raster_2d::{
    EdgeRasterizer, ScissorRect, SpanBuffer, div255, pack_premul, premultiply_rgba, unpack_premul,
    unpremultiply_to_rgba,
};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Maximum 12-bit linear-light integer value (`4095`).
pub const LINEAR_LUT_MAX: u16 = 4095;

/// Number of entries in the linear-to-sRGB inverse lookup table (`4096`).
pub const LINEAR_LUT_LEN: usize = 4096;

/// Canonical 5-tap balanced LCD color-fringe FIR kernel weights: `[16, 64, 96, 64, 16]` (sum = 256).
pub const LCD_FIR5_DEFAULT_WEIGHTS: [u16; 5] = [0x10, 0x40, 0x60, 0x40, 0x10];

/// Light 3-tap-equivalent LCD FIR kernel weights: `[0, 85, 86, 85, 0]` (sum = 256).
pub const LCD_FIR5_LIGHT_WEIGHTS: [u16; 5] = [0x00, 0x55, 0x56, 0x55, 0x00];

/// Legacy intra-pixel weighted LCD FIR kernel: `[8, 77, 86, 77, 8]` (sum = 256).
pub const LCD_FIR5_LEGACY_WEIGHTS: [u16; 5] = [0x08, 0x4D, 0x56, 0x4D, 0x08];

/// Identity bypass kernel: `[0, 0, 256, 0, 0]` (sum = 256).
pub const LCD_FIR5_IDENTITY_WEIGHTS: [u16; 5] = [0x00, 0x00, 0x100, 0x00, 0x00];

/// Physical subpixel stripe orientation for LCD text rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SubpixelLayout {
    /// Standard grayscale anti-aliasing (no LCD color subpixel filtering).
    #[default]
    None,
    /// Horizontal Red-Green-Blue stripe order (most desktop LCD monitors).
    RgbHorizontal,
    /// Horizontal Blue-Green-Red stripe order.
    BgrHorizontal,
    /// Vertical Red-Green-Blue stripe order (rotated 90° panels).
    RgbVertical,
    /// Vertical Blue-Green-Red stripe order.
    BgrVertical,
}

impl SubpixelLayout {
    /// Returns `true` when LCD subpixel rendering is active.
    #[inline]
    pub const fn is_lcd(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Returns `true` for horizontal 3× subpixel layouts (`RgbHorizontal` / `BgrHorizontal`).
    #[inline]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::RgbHorizontal | Self::BgrHorizontal)
    }

    /// Returns `true` for vertical 3× subpixel layouts (`RgbVertical` / `BgrVertical`).
    #[inline]
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::RgbVertical | Self::BgrVertical)
    }

    /// Returns `true` when subpixel stripes are ordered Blue-Green-Red instead of Red-Green-Blue.
    #[inline]
    pub const fn is_bgr(self) -> bool {
        matches!(self, Self::BgrHorizontal | Self::BgrVertical)
    }

    /// Subpixel oversampling factors `(scale_x, scale_y)` along horizontal and vertical axes.
    #[inline]
    pub const fn subpixel_scale(self) -> (u32, u32) {
        match self {
            Self::None => (1, 1),
            Self::RgbHorizontal | Self::BgrHorizontal => (3, 1),
            Self::RgbVertical | Self::BgrVertical => (1, 3),
        }
    }
}

/// 5-tap FIR filter kernel used to attenuate LCD subpixel color fringing.
///
/// Weights are normalized in fixed-point `/ 256` (or arbitrary positive sum via [`Self::custom`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LcdFilterKernel {
    pub weights: [u16; 5],
    pub denom: u32,
}

impl Default for LcdFilterKernel {
    fn default() -> Self {
        Self::default_balanced()
    }
}

impl LcdFilterKernel {
    /// Standard balanced 5-tap kernel `[0x10, 0x40, 0x60, 0x40, 0x10] / 256`.
    #[inline]
    pub const fn default_balanced() -> Self {
        Self {
            weights: LCD_FIR5_DEFAULT_WEIGHTS,
            denom: 256,
        }
    }

    /// Light 3-tap-equivalent kernel `[0x00, 0x55, 0x56, 0x55, 0x00] / 256`.
    #[inline]
    pub const fn light() -> Self {
        Self {
            weights: LCD_FIR5_LIGHT_WEIGHTS,
            denom: 256,
        }
    }

    /// Legacy kernel `[0x08, 0x4D, 0x56, 0x4D, 0x08] / 256`.
    #[inline]
    pub const fn legacy() -> Self {
        Self {
            weights: LCD_FIR5_LEGACY_WEIGHTS,
            denom: 256,
        }
    }

    /// Identity (unfiltered) kernel `[0, 0, 256, 0, 0] / 256`.
    #[inline]
    pub const fn identity() -> Self {
        Self {
            weights: LCD_FIR5_IDENTITY_WEIGHTS,
            denom: 256,
        }
    }

    /// Construct a custom 5-tap kernel; denominator defaults to the exact sum of weights (min 1).
    pub const fn custom(weights: [u16; 5]) -> Self {
        let sum = weights[0] as u32
            + weights[1] as u32
            + weights[2] as u32
            + weights[3] as u32
            + weights[4] as u32;
        Self {
            weights,
            denom: if sum == 0 { 1 } else { sum },
        }
    }

    /// Returns `true` when the kernel has denominator 256 and can use bit-shift division.
    #[inline]
    pub const fn is_pow2_256(self) -> bool {
        self.denom == 256
    }

    /// Evaluate the 5-tap convolution for 5 consecutive coverage samples `[s0, s1, s2, s3, s4]`.
    #[inline(always)]
    pub const fn convolve5(self, s0: u8, s1: u8, s2: u8, s3: u8, s4: u8) -> u8 {
        let acc = (s0 as u32) * (self.weights[0] as u32)
            + (s1 as u32) * (self.weights[1] as u32)
            + (s2 as u32) * (self.weights[2] as u32)
            + (s3 as u32) * (self.weights[3] as u32)
            + (s4 as u32) * (self.weights[4] as u32);
        let rounded = if self.denom == 256 {
            (acc + 128) >> 8
        } else {
            (acc + (self.denom >> 1)) / self.denom
        };
        if rounded > 255 { 255 } else { rounded as u8 }
    }
}

/// Exact IEC 61966-2-1 sRGB (`[0.0, 1.0]`) to linear-light (`[0.0, 1.0]`) transfer function.
#[inline]
pub fn srgb_to_linear_f64(c: f64) -> f64 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Exact IEC 61966-2-1 linear-light (`[0.0, 1.0]`) to sRGB (`[0.0, 1.0]`) transfer function.
#[inline]
pub fn linear_to_srgb_f64(c: f64) -> f64 {
    let x = c.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

/// Fast integer lookup tables for gamma-corrected linear-light compositing and downsampling.
///
/// - `srgb_to_linear_256`: 256-entry table mapping 8-bit sRGB (`0..=255`) → 12-bit linear (`0..=4095`).
/// - `linear_to_srgb_4096`: 4096-entry table mapping 12-bit linear (`0..=4095`) → 8-bit sRGB (`0..=255`).
/// - `srgb_to_linear_f32`: 256-entry `f32` table for floating-point resampling kernels.
#[derive(Debug, Clone)]
pub struct SrgbLinearLuts {
    pub srgb_to_linear_256: [u16; 256],
    pub linear_to_srgb_4096: [u8; LINEAR_LUT_LEN],
    pub srgb_to_linear_f32: [f32; 256],
}

impl SrgbLinearLuts {
    /// Build exact IEC 61966-2-1 256-entry + 4096-entry lookup tables.
    pub fn build() -> Self {
        let mut srgb_to_linear_256 = [0u16; 256];
        let mut srgb_to_linear_f32 = [0.0f32; 256];
        let mut i = 0usize;
        while i < 256 {
            let lin = srgb_to_linear_f64(i as f64 / 255.0);
            srgb_to_linear_f32[i] = lin as f32;
            srgb_to_linear_256[i] = (lin * f64::from(LINEAR_LUT_MAX))
                .round()
                .clamp(0.0, f64::from(LINEAR_LUT_MAX)) as u16;
            i += 1;
        }
        srgb_to_linear_256[0] = 0;
        srgb_to_linear_256[255] = LINEAR_LUT_MAX;

        let mut linear_to_srgb_4096 = [0u8; LINEAR_LUT_LEN];
        let mut j = 0usize;
        while j < LINEAR_LUT_LEN {
            let srgb = linear_to_srgb_f64(j as f64 / f64::from(LINEAR_LUT_MAX));
            linear_to_srgb_4096[j] = (srgb * 255.0).round().clamp(0.0, 255.0) as u8;
            j += 1;
        }
        linear_to_srgb_4096[0] = 0;
        linear_to_srgb_4096[LINEAR_LUT_LEN - 1] = 255;

        Self {
            srgb_to_linear_256,
            linear_to_srgb_4096,
            srgb_to_linear_f32,
        }
    }

    /// Convert an 8-bit sRGB channel to 12-bit linear-light (`0..=4095`).
    #[inline(always)]
    pub fn srgb_to_lin(&self, v: u8) -> u16 {
        self.srgb_to_linear_256[v as usize]
    }

    /// Convert a 12-bit linear-light channel (`0..=4095`) back to 8-bit sRGB (`0..=255`).
    #[inline(always)]
    pub fn lin_to_srgb(&self, v: u16) -> u8 {
        let idx = (v as usize).min(LINEAR_LUT_LEN - 1);
        self.linear_to_srgb_4096[idx]
    }

    /// Convert an 8-bit sRGB channel to linear `f32` in `[0.0, 1.0]`.
    #[inline(always)]
    pub fn srgb_to_lin_f32(&self, v: u8) -> f32 {
        self.srgb_to_linear_f32[v as usize]
    }

    /// Convert a linear `f32` in `[0.0, 1.0]` back to 8-bit sRGB via the 4096-entry LUT.
    #[inline(always)]
    pub fn lin_f32_to_srgb(&self, v: f32) -> u8 {
        if !v.is_finite() || v <= 0.0 {
            return 0;
        }
        if v >= 1.0 {
            return 255;
        }
        let idx = ((v * f32::from(LINEAR_LUT_MAX) + 0.5) as usize).min(LINEAR_LUT_LEN - 1);
        self.linear_to_srgb_4096[idx]
    }
}

static GLOBAL_SRGB_LINEAR_LUTS: OnceLock<SrgbLinearLuts> = OnceLock::new();

/// Access the process-wide cached [`SrgbLinearLuts`] singleton.
#[inline]
pub fn srgb_linear_luts() -> &'static SrgbLinearLuts {
    GLOBAL_SRGB_LINEAR_LUTS.get_or_init(SrgbLinearLuts::build)
}

/// Apply a 5-tap horizontal FIR filter to a subpixel coverage plane of size `width_subpx × height`.
///
/// Out-of-bounds samples outside `[0, width_subpx)` are treated as `0` (transparent padding),
/// matching standard glyph boundary behavior so color fringes decay cleanly to zero at edges.
pub fn apply_fir5_horizontal(
    src: &[u8],
    width_subpx: u32,
    height: u32,
    kernel: LcdFilterKernel,
) -> Vec<u8> {
    let w = width_subpx as usize;
    let h = height as usize;
    let total = w.saturating_mul(h);
    if total == 0 || src.len() < total {
        return Vec::new();
    }
    if kernel == LcdFilterKernel::identity() {
        return src[..total].to_vec();
    }
    let mut dst = vec![0u8; total];
    for y in 0..h {
        let row_off = y * w;
        let row_in = &src[row_off..row_off + w];
        let row_out = &mut dst[row_off..row_off + w];
        for x in 0..w {
            let s0 = if x >= 2 { row_in[x - 2] } else { 0 };
            let s1 = if x >= 1 { row_in[x - 1] } else { 0 };
            let s2 = row_in[x];
            let s3 = if x + 1 < w { row_in[x + 1] } else { 0 };
            let s4 = if x + 2 < w { row_in[x + 2] } else { 0 };
            row_out[x] = kernel.convolve5(s0, s1, s2, s3, s4);
        }
    }
    dst
}

/// Apply a 5-tap vertical FIR filter to a subpixel coverage plane of size `width × height_subpx`.
///
/// Out-of-bounds samples outside `[0, height_subpx)` are treated as `0`.
pub fn apply_fir5_vertical(
    src: &[u8],
    width: u32,
    height_subpx: u32,
    kernel: LcdFilterKernel,
) -> Vec<u8> {
    let w = width as usize;
    let h = height_subpx as usize;
    let total = w.saturating_mul(h);
    if total == 0 || src.len() < total {
        return Vec::new();
    }
    if kernel == LcdFilterKernel::identity() {
        return src[..total].to_vec();
    }
    let mut dst = vec![0u8; total];
    for y in 0..h {
        let row_out_off = y * w;
        for x in 0..w {
            let s0 = if y >= 2 { src[(y - 2) * w + x] } else { 0 };
            let s1 = if y >= 1 { src[(y - 1) * w + x] } else { 0 };
            let s2 = src[y * w + x];
            let s3 = if y + 1 < h { src[(y + 1) * w + x] } else { 0 };
            let s4 = if y + 2 < h { src[(y + 2) * w + x] } else { 0 };
            dst[row_out_off + x] = kernel.convolve5(s0, s1, s2, s3, s4);
        }
    }
    dst
}

/// Rasterized per-pixel RGB coverage mask produced by [`SubpixelGlyphRasterizer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubpixelGlyphBitmap {
    /// Device-pixel X origin of the bitmap top-left corner.
    pub origin_x: i32,
    /// Device-pixel Y origin of the bitmap top-left corner.
    pub origin_y: i32,
    /// Width in whole device pixels.
    pub width: u32,
    /// Height in whole device pixels.
    pub height: u32,
    /// LCD subpixel stripe geometry used during rasterization.
    pub layout: SubpixelLayout,
    /// Per-pixel `[cov_r, cov_g, cov_b]` coverage triplets (`len == width * height`).
    pub rgb_coverage: Vec<[u8; 3]>,
}

impl SubpixelGlyphBitmap {
    /// Returns an empty zero-area glyph bitmap.
    pub fn empty(layout: SubpixelLayout) -> Self {
        Self {
            origin_x: 0,
            origin_y: 0,
            width: 0,
            height: 0,
            layout,
            rgb_coverage: Vec::new(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0 || self.rgb_coverage.is_empty()
    }

    /// Query the `[cov_r, cov_g, cov_b]` coverage triplet at local `(x, y)`.
    #[inline]
    pub fn coverage_at(&self, x: u32, y: u32) -> [u8; 3] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0];
        }
        self.rgb_coverage[y as usize * self.width as usize + x as usize]
    }
}

/// HiDPI LCD subpixel text glyph rasterizer built on top of [`EdgeRasterizer`].
///
/// Rasterizes arbitrary glyph outlines ([`VectorPath`]) at 3× horizontal (RGB/BGR) or 3× vertical
/// (V-RGB/V-BGR) subpixel resolution, filters the resulting coverage plane with a 5-tap FIR
/// color-fringe filter, and composites with gamma-corrected linear-light premultiplied blending.
#[derive(Debug, Clone)]
pub struct SubpixelGlyphRasterizer {
    layout: SubpixelLayout,
    kernel: LcdFilterKernel,
    edge_rasterizer: EdgeRasterizer,
}

impl Default for SubpixelGlyphRasterizer {
    fn default() -> Self {
        Self::new(SubpixelLayout::RgbHorizontal, LcdFilterKernel::default())
    }
}

impl SubpixelGlyphRasterizer {
    /// Create a new subpixel glyph rasterizer for the given LCD stripe layout and 5-tap FIR kernel.
    pub fn new(layout: SubpixelLayout, kernel: LcdFilterKernel) -> Self {
        Self {
            layout,
            kernel,
            edge_rasterizer: EdgeRasterizer::new().with_tolerance(0.05),
        }
    }

    #[inline]
    pub const fn layout(&self) -> SubpixelLayout {
        self.layout
    }

    #[inline]
    pub const fn kernel(&self) -> LcdFilterKernel {
        self.kernel
    }

    /// Rasterize a glyph outline `path` transformed by `transform` into a [`SubpixelGlyphBitmap`].
    ///
    /// Automatically expands the bitmap bounding box by 1 device pixel along the filter axis so
    /// 5-tap FIR tails are never clipped.
    pub fn rasterize_glyph(
        &mut self,
        path: &VectorPath,
        fill_rule: FillRule,
        transform: &Transform2D,
        max_bounds: Option<ScissorRect>,
    ) -> SubpixelGlyphBitmap {
        if path.is_empty() {
            return SubpixelGlyphBitmap::empty(self.layout);
        }
        let Some(local_bb) = path.bounding_box() else {
            return SubpixelGlyphBitmap::empty(self.layout);
        };
        let world_bb = transform.transform_rect(local_bb);
        if !world_bb.x.is_finite()
            || !world_bb.y.is_finite()
            || !world_bb.width.is_finite()
            || !world_bb.height.is_finite()
        {
            return SubpixelGlyphBitmap::empty(self.layout);
        }

        // Pad 1 pixel on the subpixel filtering axis for the ±2 subpixel FIR apron, plus 1 px AA guard.
        let pad_x: f64 = if self.layout.is_horizontal() {
            2.0
        } else {
            1.0
        };
        let pad_y: f64 = if self.layout.is_vertical() { 2.0 } else { 1.0 };

        let mut min_x = (world_bb.x - pad_x).floor() as i64;
        let mut min_y = (world_bb.y - pad_y).floor() as i64;
        let mut max_x = (world_bb.x + world_bb.width + pad_x).ceil() as i64;
        let mut max_y = (world_bb.y + world_bb.height + pad_y).ceil() as i64;

        if let Some(clip) = max_bounds {
            if clip.is_empty() {
                return SubpixelGlyphBitmap::empty(self.layout);
            }
            min_x = min_x.max(i64::from(clip.x));
            min_y = min_y.max(i64::from(clip.y));
            max_x = max_x.min(i64::from(clip.right()));
            max_y = max_y.min(i64::from(clip.bottom()));
        }

        if max_x <= min_x || max_y <= min_y {
            return SubpixelGlyphBitmap::empty(self.layout);
        }

        // Cap extreme single-glyph raster dimensions to prevent pathological memory allocation.
        let width = (max_x - min_x).min(8192) as u32;
        let height = (max_y - min_y).min(8192) as u32;
        let origin_x = min_x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let origin_y = min_y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;

        let (sx, sy) = self.layout.subpixel_scale();
        let sub_w = width.saturating_mul(sx);
        let sub_h = height.saturating_mul(sy);

        // Map world pixel coordinates into local subpixel raster coordinates:
        // sub_x = (world_x - origin_x) * sx, sub_y = (world_y - origin_y) * sy.
        let sub_xform = Transform2D::scale(f64::from(sx), f64::from(sy))
            .compose(&Transform2D::translate(
                -f64::from(origin_x),
                -f64::from(origin_y),
            ))
            .compose(transform);

        let spans = self.edge_rasterizer.rasterize_path(
            path,
            sub_w,
            sub_h,
            fill_rule,
            Some(&sub_xform),
            None,
        );
        if spans.is_empty() {
            return SubpixelGlyphBitmap::empty(self.layout);
        }

        let dense = materialize_span_buffer(&spans);
        let pixel_count = width as usize * height as usize;
        let mut rgb_coverage = vec![[0u8; 3]; pixel_count];

        match self.layout {
            SubpixelLayout::None => {
                for (dst, &cov) in rgb_coverage.iter_mut().zip(dense.iter()) {
                    *dst = [cov, cov, cov];
                }
            }
            SubpixelLayout::RgbHorizontal | SubpixelLayout::BgrHorizontal => {
                let filtered = apply_fir5_horizontal(&dense, sub_w, sub_h, self.kernel);
                let is_bgr = self.layout.is_bgr();
                let w_usize = width as usize;
                let sw_usize = sub_w as usize;
                for y in 0..(height as usize) {
                    let src_row = &filtered[y * sw_usize..(y + 1) * sw_usize];
                    let dst_row = &mut rgb_coverage[y * w_usize..(y + 1) * w_usize];
                    for (x, dst_px) in dst_row.iter_mut().enumerate() {
                        let base = x * 3;
                        let c0 = src_row[base];
                        let c1 = src_row[base + 1];
                        let c2 = src_row[base + 2];
                        *dst_px = if is_bgr { [c2, c1, c0] } else { [c0, c1, c2] };
                    }
                }
            }
            SubpixelLayout::RgbVertical | SubpixelLayout::BgrVertical => {
                let filtered = apply_fir5_vertical(&dense, sub_w, sub_h, self.kernel);
                let is_bgr = self.layout.is_bgr();
                let w_usize = width as usize;
                for y in 0..(height as usize) {
                    let r0 = (y * 3) * w_usize;
                    let r1 = (y * 3 + 1) * w_usize;
                    let r2 = (y * 3 + 2) * w_usize;
                    let dst_row = &mut rgb_coverage[y * w_usize..(y + 1) * w_usize];
                    for (x, dst_px) in dst_row.iter_mut().enumerate() {
                        let c0 = filtered[r0 + x];
                        let c1 = filtered[r1 + x];
                        let c2 = filtered[r2 + x];
                        *dst_px = if is_bgr { [c2, c1, c0] } else { [c0, c1, c2] };
                    }
                }
            }
        }

        SubpixelGlyphBitmap {
            origin_x,
            origin_y,
            width,
            height,
            layout: self.layout,
            rgb_coverage,
        }
    }

    /// Rasterize a glyph outline and immediately composite it onto a premultiplied RGBA `u32` buffer
    /// using gamma-corrected linear-light subpixel blending.
    ///
    /// Returns the number of pixels modified.
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize_and_composite(
        &mut self,
        pixels: &mut [u32],
        buf_width: u32,
        buf_height: u32,
        path: &VectorPath,
        fill_rule: FillRule,
        transform: &Transform2D,
        color: PaintColor,
        scissor: ScissorRect,
        alpha_mask: Option<&crate::renderer::raster_2d::AlphaMask>,
    ) -> usize {
        if color.a == 0 || scissor.is_empty() || path.is_empty() {
            return 0;
        }
        let bitmap = self.rasterize_glyph(path, fill_rule, transform, Some(scissor));
        if bitmap.is_empty() {
            return 0;
        }
        composite_subpixel_glyph_linear(
            pixels,
            buf_width,
            buf_height,
            &bitmap,
            color,
            scissor,
            alpha_mask,
            srgb_linear_luts(),
        )
    }
}

/// Convert an RLE [`SpanBuffer`] into a dense 8-bit coverage plane (`width * height`).
pub fn materialize_span_buffer(spans: &SpanBuffer) -> Vec<u8> {
    let w = spans.width() as usize;
    let h = spans.height() as usize;
    let mut out = vec![0u8; w.saturating_mul(h)];
    for (y, row) in spans.non_empty_rows() {
        let base = y as usize * w;
        for span in row {
            let x0 = (span.x as usize).min(w);
            let x1 = (span.x_end() as usize).min(w);
            if x1 > x0 {
                out[base + x0..base + x1].fill(span.coverage);
            }
        }
    }
    out
}

/// Gamma-corrected linear-light per-channel LCD subpixel compositing onto a premultiplied `u32` pixel.
///
/// - Converts destination and foreground sRGB channels to 12-bit linear light (`0..=4095`).
/// - Blends R, G, and B independently using their per-subpixel coverages `cov = [cov_r, cov_g, cov_b]`
///   modulated by `fg.a`.
/// - Preserves strict premultiplied alpha invariants (`out_r <= out_a`, `out_g <= out_a`, `out_b <= out_a`).
#[inline]
pub fn composite_subpixel_pixel_linear(
    dst_premul: u32,
    fg: PaintColor,
    cov: [u8; 3],
    luts: &SrgbLinearLuts,
) -> u32 {
    if fg.a == 0 || (cov[0] == 0 && cov[1] == 0 && cov[2] == 0) {
        return dst_premul;
    }

    let ar = div255(u32::from(fg.a) * u32::from(cov[0])) as u8;
    let ag = div255(u32::from(fg.a) * u32::from(cov[1])) as u8;
    let ab = div255(u32::from(fg.a) * u32::from(cov[2])) as u8;
    let a_max = ar.max(ag).max(ab);
    if a_max == 0 {
        return dst_premul;
    }

    let (dr_p, dg_p, db_p, da) = unpack_premul(dst_premul);

    // Fast path for opaque destination (the 99% document-on-paper case):
    // out_a = 255, and each channel blends directly in linear light.
    if da == 255 {
        let blend_opaque = |dst_c: u8, src_c: u8, alpha_c: u8| -> u8 {
            if alpha_c == 0 {
                return dst_c;
            }
            if alpha_c == 255 {
                return src_c;
            }
            let d_lin = u32::from(luts.srgb_to_lin(dst_c));
            let s_lin = u32::from(luts.srgb_to_lin(src_c));
            let a = u32::from(alpha_c);
            let out_lin = (s_lin * a + d_lin * (255 - a) + 127) / 255;
            luts.lin_to_srgb(out_lin as u16)
        };
        let r = blend_opaque(dr_p, fg.r, ar);
        let g = blend_opaque(dg_p, fg.g, ag);
        let b = blend_opaque(db_p, fg.b, ab);
        return pack_premul(r, g, b, 255);
    }

    // Transparent or semi-transparent destination: unpremultiply dst, blend per channel in
    // linear light using Porter-Duff SrcOver, convert back to sRGB, and premultiply by `out_a`.
    let out_a_u32 = u32::from(a_max) + div255(u32::from(da) * u32::from(255 - a_max));
    let out_a = out_a_u32.min(255) as u8;
    if out_a == 0 {
        return 0;
    }

    let dst_straight = unpremultiply_to_rgba(dst_premul);
    let blend_translucent = |dst_c: u8, src_c: u8, alpha_c: u8| -> u8 {
        let s_lin = u32::from(luts.srgb_to_lin(src_c));
        let d_lin = u32::from(luts.srgb_to_lin(dst_c));
        let sa = u32::from(alpha_c);
        let inv_sa = 255 - sa;
        let da_eff = div255(u32::from(da) * inv_sa);
        let denom = sa + da_eff;
        if denom == 0 {
            return 0;
        }
        let straight_lin = (s_lin * sa + d_lin * da_eff + (denom >> 1)) / denom;
        let straight_srgb = luts.lin_to_srgb(straight_lin.min(u32::from(LINEAR_LUT_MAX)) as u16);
        let premul = div255(u32::from(straight_srgb) * u32::from(out_a)) as u8;
        premul.min(out_a)
    };

    let r = blend_translucent(dst_straight[0], fg.r, ar);
    let g = blend_translucent(dst_straight[1], fg.g, ag);
    let b = blend_translucent(dst_straight[2], fg.b, ab);
    pack_premul(r, g, b, out_a)
}

/// Gamma-corrected linear-light premultiplied `SrcOver` for two packed RGBA pixels.
#[inline]
pub fn linear_src_over_premul(src_premul: u32, dst_premul: u32, luts: &SrgbLinearLuts) -> u32 {
    let sa = (src_premul >> 24) as u8;
    if sa == 0 {
        return dst_premul;
    }
    if sa == 255 {
        return src_premul;
    }
    let src_rgba = unpremultiply_to_rgba(src_premul);
    let fg = PaintColor::rgba(src_rgba[0], src_rgba[1], src_rgba[2], src_rgba[3]);
    composite_subpixel_pixel_linear(dst_premul, fg, [255, 255, 255], luts)
}

/// Composite a [`SubpixelGlyphBitmap`] onto a premultiplied `u32` buffer using linear-light blending.
///
/// Respects both `scissor` and an optional dense [`AlphaMask`](crate::renderer::raster_2d::AlphaMask).
/// Returns the number of pixels updated.
#[allow(clippy::too_many_arguments)]
pub fn composite_subpixel_glyph_linear(
    pixels: &mut [u32],
    buf_width: u32,
    buf_height: u32,
    bitmap: &SubpixelGlyphBitmap,
    color: PaintColor,
    scissor: ScissorRect,
    alpha_mask: Option<&crate::renderer::raster_2d::AlphaMask>,
    luts: &SrgbLinearLuts,
) -> usize {
    if bitmap.is_empty() || color.a == 0 || scissor.is_empty() {
        return 0;
    }
    let clip = scissor.intersect(&ScissorRect::full(buf_width, buf_height));
    if clip.is_empty() {
        return 0;
    }

    let bmp_x0 = i64::from(bitmap.origin_x);
    let bmp_y0 = i64::from(bitmap.origin_y);
    let bmp_x1 = bmp_x0 + i64::from(bitmap.width);
    let bmp_y1 = bmp_y0 + i64::from(bitmap.height);

    let x_start = bmp_x0.max(i64::from(clip.x));
    let y_start = bmp_y0.max(i64::from(clip.y));
    let x_end = bmp_x1.min(i64::from(clip.right()));
    let y_end = bmp_y1.min(i64::from(clip.bottom()));
    if x_end <= x_start || y_end <= y_start {
        return 0;
    }

    let buf_w = buf_width as usize;
    let bmp_w = bitmap.width as usize;
    let mut touched = 0usize;

    for dy in y_start..y_end {
        let sy = (dy - bmp_y0) as usize;
        let dst_row_off = (dy as usize) * buf_w;
        let bmp_row_off = sy * bmp_w;
        for dx in x_start..x_end {
            let sx = (dx - bmp_x0) as usize;
            let mut cov = bitmap.rgb_coverage[bmp_row_off + sx];
            if cov[0] == 0 && cov[1] == 0 && cov[2] == 0 {
                continue;
            }
            if let Some(mask) = alpha_mask {
                let ma = mask.coverage_at(dx as u32, dy as u32);
                if ma == 0 {
                    continue;
                }
                if ma < 255 {
                    cov[0] = div255(u32::from(cov[0]) * u32::from(ma)) as u8;
                    cov[1] = div255(u32::from(cov[1]) * u32::from(ma)) as u8;
                    cov[2] = div255(u32::from(cov[2]) * u32::from(ma)) as u8;
                }
            }
            let idx = dst_row_off + dx as usize;
            pixels[idx] = composite_subpixel_pixel_linear(pixels[idx], color, cov, luts);
            touched += 1;
        }
    }

    touched
}

/// Supersampling factor for HiDPI anti-aliased rasterization (`1×`, `2×`, or `4×`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SupersampleFactor {
    /// Native resolution (1×1 samples per output pixel).
    #[default]
    X1 = 1,
    /// 2× supersampling (4 samples per output pixel).
    X2 = 2,
    /// 4× supersampling (16 samples per output pixel).
    X4 = 4,
}

impl SupersampleFactor {
    #[inline]
    pub const fn factor(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn factor_f64(self) -> f64 {
        match self {
            Self::X1 => 1.0,
            Self::X2 => 2.0,
            Self::X4 => 4.0,
        }
    }
}

/// Resampling filter used when downsampling 2×/4× supersampled surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DownsampleFilter {
    /// Fast exact `N×N` area box average.
    Box,
    /// Separable Mitchell-Netravali cubic (`B = 1/3, C = 1/3`, radius 2.0) — crisp with minimal ringing.
    #[default]
    Mitchell,
}

/// Evaluate the Mitchell-Netravali cubic filter kernel (`B = 1/3, C = 1/3`) at distance `x`.
#[inline]
pub fn mitchell_weight(x: f64) -> f64 {
    let ax = x.abs();
    if ax >= 2.0 {
        return 0.0;
    }
    const B: f64 = 1.0 / 3.0;
    const C: f64 = 1.0 / 3.0;
    if ax < 1.0 {
        let ax2 = ax * ax;
        let ax3 = ax2 * ax;
        ((12.0 - 9.0 * B - 6.0 * C) * ax3 + (-18.0 + 12.0 * B + 6.0 * C) * ax2 + (6.0 - 2.0 * B))
            / 6.0
    } else {
        let ax2 = ax * ax;
        let ax3 = ax2 * ax;
        ((-B - 6.0 * C) * ax3
            + (6.0 * B + 30.0 * C) * ax2
            + (-12.0 * B - 48.0 * C) * ax
            + (8.0 * B + 24.0 * C))
            / 6.0
    }
}

/// Downsample a premultiplied RGBA `u32` surface by `factor` (`1×`, `2×`, or `4×`) using either
/// [`DownsampleFilter::Box`] or [`DownsampleFilter::Mitchell`], optionally in linear light.
///
/// Returns `(dst_width, dst_height, dst_pixels_premul)`.
pub fn downsample_premul_buffer(
    src: &[u32],
    src_w: u32,
    src_h: u32,
    factor: SupersampleFactor,
    filter: DownsampleFilter,
    linear_light: bool,
) -> (u32, u32, Vec<u32>) {
    let f = factor.factor();
    if src_w == 0 || src_h == 0 || src.len() < (src_w as usize) * (src_h as usize) {
        return (0, 0, Vec::new());
    }
    if f <= 1 {
        let count = src_w as usize * src_h as usize;
        return (src_w, src_h, src[..count].to_vec());
    }

    let dst_w = src_w.div_ceil(f).max(1);
    let dst_h = src_h.div_ceil(f).max(1);
    let luts = srgb_linear_luts();

    match filter {
        DownsampleFilter::Box => {
            let out = downsample_box(src, src_w, src_h, dst_w, dst_h, f, linear_light, luts);
            (dst_w, dst_h, out)
        }
        DownsampleFilter::Mitchell => {
            let out = downsample_mitchell(src, src_w, src_h, dst_w, dst_h, f, linear_light, luts);
            (dst_w, dst_h, out)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn downsample_box(
    src: &[u32],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    factor: u32,
    linear_light: bool,
    luts: &SrgbLinearLuts,
) -> Vec<u32> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let f = factor as usize;
    let mut dst = vec![0u32; dw * dh];

    for dy in 0..dh {
        let sy0 = dy * f;
        let sy1 = (sy0 + f).min(sh);
        for dx in 0..dw {
            let sx0 = dx * f;
            let sx1 = (sx0 + f).min(sw);
            let mut count = 0u32;
            if !linear_light {
                let mut sum_r = 0u32;
                let mut sum_g = 0u32;
                let mut sum_b = 0u32;
                let mut sum_a = 0u32;
                for sy in sy0..sy1 {
                    let row = sy * sw;
                    for sx in sx0..sx1 {
                        let (r, g, b, a) = unpack_premul(src[row + sx]);
                        sum_r += u32::from(r);
                        sum_g += u32::from(g);
                        sum_b += u32::from(b);
                        sum_a += u32::from(a);
                        count += 1;
                    }
                }
                if count > 0 {
                    let half = count >> 1;
                    let a = ((sum_a + half) / count).min(255) as u8;
                    let r = (((sum_r + half) / count).min(255) as u8).min(a);
                    let g = (((sum_g + half) / count).min(255) as u8).min(a);
                    let b = (((sum_b + half) / count).min(255) as u8).min(a);
                    dst[dy * dw + dx] = pack_premul(r, g, b, a);
                }
            } else {
                // Linear-light premultiplied box average:
                // unpremultiply each sample -> convert RGB to linear -> premultiply by alpha -> average -> convert back.
                let mut acc_r = 0.0f64;
                let mut acc_g = 0.0f64;
                let mut acc_b = 0.0f64;
                let mut acc_a = 0.0f64;
                for sy in sy0..sy1 {
                    let row = sy * sw;
                    for sx in sx0..sx1 {
                        let p = src[row + sx];
                        let rgba = unpremultiply_to_rgba(p);
                        let af = f64::from(rgba[3]) / 255.0;
                        acc_r += f64::from(luts.srgb_to_lin_f32(rgba[0])) * af;
                        acc_g += f64::from(luts.srgb_to_lin_f32(rgba[1])) * af;
                        acc_b += f64::from(luts.srgb_to_lin_f32(rgba[2])) * af;
                        acc_a += af;
                        count += 1;
                    }
                }
                if count > 0 {
                    let inv = 1.0 / f64::from(count);
                    let avg_a = (acc_a * inv).clamp(0.0, 1.0);
                    let out_a = (avg_a * 255.0).round().clamp(0.0, 255.0) as u8;
                    if out_a == 0 {
                        dst[dy * dw + dx] = 0;
                    } else {
                        let inv_a = 1.0 / avg_a;
                        let sr = luts.lin_f32_to_srgb((acc_r * inv * inv_a) as f32);
                        let sg = luts.lin_f32_to_srgb((acc_g * inv * inv_a) as f32);
                        let sb = luts.lin_f32_to_srgb((acc_b * inv * inv_a) as f32);
                        dst[dy * dw + dx] = premultiply_rgba(sr, sg, sb, out_a);
                    }
                }
            }
        }
    }

    dst
}

#[derive(Debug, Clone)]
struct ResampleTapRow {
    start: usize,
    weights: Vec<f32>,
}

fn build_mitchell_taps(src_len: usize, dst_len: usize, factor: u32) -> Vec<ResampleTapRow> {
    let scale = f64::from(factor);
    let support = 2.0 * scale;
    let mut rows = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f64 + 0.5) * scale - 0.5;
        let lo = ((center - support).floor() as isize).max(0) as usize;
        let hi = ((center + support).ceil() as isize).min(src_len as isize - 1) as usize;
        let mut weights = Vec::with_capacity(hi.saturating_sub(lo) + 1);
        let mut sum = 0.0f64;
        for s in lo..=hi {
            let w = mitchell_weight((s as f64 - center) / scale);
            weights.push(w);
            sum += w;
        }
        let inv = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
        let norm: Vec<f32> = weights.into_iter().map(|w| (w * inv) as f32).collect();
        rows.push(ResampleTapRow {
            start: lo,
            weights: norm,
        });
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn downsample_mitchell(
    src: &[u32],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    factor: u32,
    linear_light: bool,
    luts: &SrgbLinearLuts,
) -> Vec<u32> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    let x_taps = build_mitchell_taps(sw, dw, factor);
    let y_taps = build_mitchell_taps(sh, dh, factor);

    // Convert source to premultiplied f32 RGBA (linear or sRGB) in one pass.
    let mut src_f = vec![[0.0f32; 4]; sw * sh];
    for (out_px, &p) in src_f.iter_mut().zip(src.iter()) {
        if linear_light {
            let rgba = unpremultiply_to_rgba(p);
            let af = f32::from(rgba[3]) * (1.0 / 255.0);
            *out_px = [
                luts.srgb_to_lin_f32(rgba[0]) * af,
                luts.srgb_to_lin_f32(rgba[1]) * af,
                luts.srgb_to_lin_f32(rgba[2]) * af,
                af,
            ];
        } else {
            let (r, g, b, a) = unpack_premul(p);
            *out_px = [
                f32::from(r) * (1.0 / 255.0),
                f32::from(g) * (1.0 / 255.0),
                f32::from(b) * (1.0 / 255.0),
                f32::from(a) * (1.0 / 255.0),
            ];
        }
    }

    // Pass 1: horizontal resample `sw × sh -> dw × sh`.
    let mut tmp = vec![[0.0f32; 4]; dw * sh];
    for y in 0..sh {
        let src_row = &src_f[y * sw..(y + 1) * sw];
        let tmp_row = &mut tmp[y * dw..(y + 1) * dw];
        for (dx, tap) in x_taps.iter().enumerate() {
            let mut acc = [0.0f32; 4];
            for (k, &w) in tap.weights.iter().enumerate() {
                let p = src_row[tap.start + k];
                acc[0] += p[0] * w;
                acc[1] += p[1] * w;
                acc[2] += p[2] * w;
                acc[3] += p[3] * w;
            }
            tmp_row[dx] = acc;
        }
    }

    // Pass 2: vertical resample `dw × sh -> dw × dh` and pack back to premul u32.
    let mut dst = vec![0u32; dw * dh];
    for (dy, tap) in y_taps.iter().enumerate() {
        let dst_row = &mut dst[dy * dw..(dy + 1) * dw];
        for (dx, out_px) in dst_row.iter_mut().enumerate() {
            let mut acc = [0.0f32; 4];
            for (k, &w) in tap.weights.iter().enumerate() {
                let p = tmp[(tap.start + k) * dw + dx];
                acc[0] += p[0] * w;
                acc[1] += p[1] * w;
                acc[2] += p[2] * w;
                acc[3] += p[3] * w;
            }
            let a_clamped = acc[3].clamp(0.0, 1.0);
            let out_a = (a_clamped * 255.0).round().clamp(0.0, 255.0) as u8;
            if out_a == 0 {
                *out_px = 0;
            } else if linear_light {
                let inv_a = 1.0 / a_clamped;
                let sr = luts.lin_f32_to_srgb((acc[0] * inv_a).clamp(0.0, 1.0));
                let sg = luts.lin_f32_to_srgb((acc[1] * inv_a).clamp(0.0, 1.0));
                let sb = luts.lin_f32_to_srgb((acc[2] * inv_a).clamp(0.0, 1.0));
                *out_px = premultiply_rgba(sr, sg, sb, out_a);
            } else {
                let r = ((acc[0].clamp(0.0, a_clamped) * 255.0).round() as u8).min(out_a);
                let g = ((acc[1].clamp(0.0, a_clamped) * 255.0).round() as u8).min(out_a);
                let b = ((acc[2].clamp(0.0, a_clamped) * 255.0).round() as u8).min(out_a);
                *out_px = pack_premul(r, g, b, out_a);
            }
        }
    }

    dst
}

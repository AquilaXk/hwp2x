//! Complete SVG 1.1 / Filter Effects Level 1 / DrawingML Image Filter Graph & Procedural Texture Engine.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! # Architecture
//! - [`RgbaImageBuf`]: Straight and premultiplied RGBA8 image buffer with exact sRGB ↔ linear-light
//!   conversions, bilinear sampling, and zero-copy/exact interoperability with both
//!   [`crate::paint::raster_pro::RgbaImage`] and [`crate::renderer::raster_2d::SoftwareRasterizer`].
//! - [`FilterGraph`] & [`FilterGraphExecutor`]: Directed Acyclic Graph (DAG) filter pipeline with
//!   Kahn topological scheduling, cycle detection, named result resolution, subregion masking, and
//!   reference-counted intermediate [`BufferPool`] recycling.
//! - [`blur_convolve`]: Exact separable 1D Gaussian blur, 3-pass `O(1)`-per-pixel sliding-sum box
//!   blur approximation for large `sigma > 4px`, Dual-Kawase pyramid blur, general `N×M`
//!   `feConvolveMatrix` (Sobel, Scharr, Laplacian, Emboss, Sharpen), Unsharp Mask, `feOffset`,
//!   `feDropShadow`, DrawingML inner shadow, and outer glow.
//! - [`color_transfer`]: Full 5×4 `feColorMatrix` processor with exact SVG 1.1 and DrawingML
//!   presets (`Saturate`, `HueRotate`, `LuminanceToAlpha`, `Sepia`, `Grayscale`, `Duotone`,
//!   `Invert`, `BrightnessContrast`, `TemperatureTint`, color-blindness simulation) plus
//!   `feComponentTransfer` (`Identity`, `Table`, `Discrete`, `Linear`, `Gamma`) compiled to
//!   256-entry LUTs for `O(1)` per-channel throughput.
//! - [`morphology_light`]: Separable Van Herk / Gil-Werman `O(1)`-per-pixel `feMorphology`
//!   (`Dilate` / `Erode` with independent `rx`/`ry`), compound morphological operators, SVG 1.1
//!   `feDiffuseLighting` & `feSpecularLighting` alpha height-field bump-map lighting
//!   (`DistantLight`, `PointLight`, `SpotLight`), full 16-mode `feBlend`, `feComposite`
//!   (`Over`/`In`/`Out`/`Atop`/`Xor`/`Lighter`/`Arithmetic`), and `feMerge`.
//! - [`noise_displace`]: Deterministic SVG 1.1 `feTurbulence` (Perlin `fractalNoise` and
//!   `turbulence` with exact `stitchTiles` periodic wrapping), 2D OpenSimplex-style value/gradient
//!   noise for procedural paper/watermark grain textures, bilinear `feDisplacementMap`, and
//!   `feTile` pattern repeater.

pub mod blur_convolve;
pub mod color_transfer;
pub mod morphology_light;
pub mod noise_displace;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use thiserror::Error;

use crate::paint::raster_pro::RgbaImage;
use crate::renderer::raster_2d::compositor::{
    pack_premul, premultiply_rgba, unpack_premul, unpremultiply_to_rgba,
};

pub use blur_convolve::{
    ConvolveMatrixParams, DropShadowParams, DualKawaseParams, EdgeMode, GaussianBlurMethod,
    GaussianBlurParams, GlowParams, InnerShadowParams, UnsharpMaskParams, apply_inner_shadow,
    apply_outer_glow, apply_soft_edge, boxes_for_gauss, build_gaussian_kernel_1d, convolve_matrix,
    dual_kawase_blur, fe_drop_shadow, fe_offset, fe_offset_subpixel, gaussian_blur,
    gaussian_blur_box_3pass, gaussian_blur_exact, sobel_gradient_magnitude,
    svg_box_width_for_sigma, unsharp_mask,
};
pub use color_transfer::{
    ChannelHistogram, ChannelLut, ChannelLutF32, ColorMatrix5x4, ComponentTransferParams,
    TransferFunction, apply_color_matrix, apply_color_matrix_in_place, apply_component_transfer,
    apply_component_transfer_with_space, auto_levels_transfer, compute_histogram,
    histogram_equalization_luts,
};
pub use morphology_light::{
    DiffuseLightingParams, FeBlendMode, FeCompositeOp, LightSource, MorphologyOperator,
    MorphologyParams, SpecularLightingParams, extract_normal_map, fe_blend, fe_composite,
    fe_diffuse_lighting, fe_merge, fe_morphology, fe_specular_lighting, morphological_black_hat,
    morphological_close, morphological_gradient, morphological_open, morphological_top_hat,
    morphology_brute_force,
};
pub use noise_displace::{
    ChannelSelector, DisplacementMapParams, GrainNoiseParams, GrainPreset, OpenSimplex2D,
    StitchTiles, TileMode, TileParams, TurbulenceParams, TurbulenceType, apply_paper_grain_overlay,
    fe_displacement_map, fe_tile, fe_turbulence, generate_grain_texture,
};

/// Maximum single-axis dimension permitted for filter image buffers (`16,384` px).
pub const MAX_FILTER_DIM: u32 = 16_384;

/// Maximum total pixel count permitted for a single filter buffer (`64,000,000` px).
pub const MAX_FILTER_PIXELS: usize = 64_000_000;

/// Unified error type for `renderer::raster_2d::filters_pro`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum FilterError {
    #[error("invalid filter buffer dimensions {width}x{height} (max {max_pixels} pixels)")]
    InvalidDimensions {
        width: u32,
        height: u32,
        max_pixels: usize,
    },

    #[error("buffer length mismatch: expected {expected} bytes, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error("dimension mismatch: expected {expected_w}x{expected_h}, got {actual_w}x{actual_h}")]
    DimensionMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },

    #[error("invalid filter node id {0}")]
    InvalidNodeId(FilterNodeId),

    #[error("filter graph cycle detected involving node {0}")]
    CycleDetected(FilterNodeId),

    #[error("filter graph contains no nodes")]
    EmptyGraph,

    #[error("invalid convolution kernel {width}x{height} (provided {len} elements)")]
    InvalidKernel {
        width: usize,
        height: usize,
        len: usize,
    },

    #[error("invalid filter parameter: {0}")]
    InvalidParameter(String),
}

impl From<FilterError> for crate::error::Hwp2xError {
    fn from(err: FilterError) -> Self {
        Self::InvalidFormat(err.to_string())
    }
}

/// Result alias for `filters_pro` operations.
pub type FilterResult<T> = Result<T, FilterError>;

/// Validate `(width, height)` against zero, [`MAX_FILTER_DIM`], and [`MAX_FILTER_PIXELS`].
pub fn validate_filter_dimensions(width: u32, height: u32) -> FilterResult<usize> {
    if width == 0 || height == 0 || width > MAX_FILTER_DIM || height > MAX_FILTER_DIM {
        return Err(FilterError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_FILTER_PIXELS,
        });
    }
    let pixels =
        (width as usize)
            .checked_mul(height as usize)
            .ok_or(FilterError::InvalidDimensions {
                width,
                height,
                max_pixels: MAX_FILTER_PIXELS,
            })?;
    if pixels > MAX_FILTER_PIXELS {
        return Err(FilterError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_FILTER_PIXELS,
        });
    }
    Ok(pixels)
}

/// Exact round-to-nearest integer division by `255` for `v` in `0..=65_025`.
#[inline(always)]
pub const fn div255_u32(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

/// Quantize a normalized `[0.0, 1.0]` float channel to `[0, 255]` with round-to-nearest.
#[inline(always)]
pub fn clamp_u8_unit(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= 1.0 {
        255
    } else {
        (v * 255.0 + 0.5) as u8
    }
}

/// Quantize a `[0.0, 255.0]` float channel to `u8` with round-to-nearest.
#[inline(always)]
pub fn clamp_u8_255(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        0
    } else if v >= 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

/// Convert a single straight RGBA8 pixel to premultiplied RGBA8.
#[inline(always)]
pub const fn premultiply_pixel(rgba: [u8; 4]) -> [u8; 4] {
    let a = rgba[3];
    if a == 255 {
        return rgba;
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    let a32 = a as u32;
    [
        div255_u32(rgba[0] as u32 * a32) as u8,
        div255_u32(rgba[1] as u32 * a32) as u8,
        div255_u32(rgba[2] as u32 * a32) as u8,
        a,
    ]
}

/// Convert a single premultiplied RGBA8 pixel back to straight RGBA8.
#[inline(always)]
pub const fn unpremultiply_pixel(rgba: [u8; 4]) -> [u8; 4] {
    let a = rgba[3];
    if a == 0 {
        return [0, 0, 0, 0];
    }
    if a == 255 {
        return rgba;
    }
    let a32 = a as u32;
    let half = a32 >> 1;
    let r = (rgba[0] as u32 * 255 + half) / a32;
    let g = (rgba[1] as u32 * 255 + half) / a32;
    let b = (rgba[2] as u32 * 255 + half) / a32;
    [
        if r > 255 { 255 } else { r as u8 },
        if g > 255 { 255 } else { g as u8 },
        if b > 255 { 255 } else { b as u8 },
        a,
    ]
}

/// IEC 61966-2-1 sRGB `[0.0, 1.0]` to linear-light `[0.0, 1.0]` conversion.
#[inline]
pub fn srgb_f32_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// IEC 61966-2-1 linear-light `[0.0, 1.0]` to sRGB `[0.0, 1.0]` conversion.
#[inline]
pub fn linear_f32_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Convert an 8-bit sRGB channel value to linear-light `f32` in `[0.0, 1.0]`.
#[inline]
pub fn srgb_u8_to_linear(v: u8) -> f32 {
    srgb_f32_to_linear(f32::from(v) * (1.0 / 255.0))
}

/// Convert a linear-light `f32` in `[0.0, 1.0]` to an 8-bit sRGB channel value.
#[inline]
pub fn linear_to_srgb_u8(v: f32) -> u8 {
    clamp_u8_unit(linear_f32_to_srgb(v))
}

/// Build a 256-entry `u8 -> linear f32` lookup table for fast sRGB decoding.
pub fn build_srgb_to_linear_lut() -> [f32; 256] {
    let mut lut = [0.0_f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = srgb_u8_to_linear(i as u8);
    }
    lut
}

/// Alpha representation stored in an [`RgbaImageBuf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AlphaMode {
    /// Non-premultiplied (straight) RGBA channels: `[R, G, B, A]`.
    #[default]
    Straight,
    /// Alpha-premultiplied RGBA channels: `[R*A, G*A, B*A, A]`.
    Premultiplied,
}

/// Working color space for filter primitives (SVG `color-interpolation-filters`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorInterpolation {
    /// sRGB gamma-encoded color channels (standard Canvas2D / CSS default).
    #[default]
    SRgb,
    /// Physically linear-light RGB color channels (SVG 1.1 `linearRGB`).
    LinearRgb,
}

/// Axis-aligned integer filter region (SVG `x`, `y`, `width`, `height` subregion).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FilterRegion {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl FilterRegion {
    /// Construct a region covering the full image `[0, 0, width, height]`.
    #[inline]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    /// Construct a region from explicit origin and dimensions.
    #[inline]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// True if the region has zero area.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Exclusive right coordinate (`x + width`).
    #[inline]
    pub const fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    /// Exclusive bottom coordinate (`y + height`).
    #[inline]
    pub const fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// Test whether integer pixel coordinate `(px, py)` lies inside this region.
    #[inline]
    pub const fn contains(&self, px: u32, py: u32) -> bool {
        let px64 = px as i64;
        let py64 = py as i64;
        px64 >= self.x as i64
            && px64 < self.right()
            && py64 >= self.y as i64
            && py64 < self.bottom()
    }

    /// Clamp this region to image bounds `[0, width) × [0, height)`.
    pub fn clamp_to_bounds(&self, width: u32, height: u32) -> Self {
        let x0 = (self.x as i64).clamp(0, width as i64);
        let y0 = (self.y as i64).clamp(0, height as i64);
        let x1 = self.right().clamp(x0, width as i64);
        let y1 = self.bottom().clamp(y0, height as i64);
        Self {
            x: x0 as i32,
            y: y0 as i32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        }
    }

    /// Compute the intersection of two regions.
    pub fn intersect(&self, other: &Self) -> Self {
        let x0 = (self.x as i64).max(other.x as i64);
        let y0 = (self.y as i64).max(other.y as i64);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            return Self::new(x0 as i32, y0 as i32, 0, 0);
        }
        Self {
            x: x0 as i32,
            y: y0 as i32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        }
    }

    /// Expand this region symmetrically by `(pad_x, pad_y)` pixels.
    pub fn expand(&self, pad_x: u32, pad_y: u32) -> Self {
        Self {
            x: self.x.saturating_sub(pad_x as i32),
            y: self.y.saturating_sub(pad_y as i32),
            width: self.width.saturating_add(pad_x.saturating_mul(2)),
            height: self.height.saturating_add(pad_y.saturating_mul(2)),
        }
    }
}

/// 8-bit-per-channel RGBA raster image buffer tracking [`AlphaMode`] (`Straight` vs `Premultiplied`).
///
/// Matches the row-major `[R, G, B, A]` layout of [`crate::paint::raster_pro::RgbaImage`] and
/// provides exact lossless conversions to/from the bit-packed premultiplied `u32` buffer of
/// [`crate::renderer::raster_2d::SoftwareRasterizer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImageBuf {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    pub alpha_mode: AlphaMode,
}

impl RgbaImageBuf {
    /// Allocate a zero-initialized straight-alpha RGBA8 buffer.
    pub fn new(width: u32, height: u32) -> FilterResult<Self> {
        Self::new_with_mode(width, height, AlphaMode::Straight)
    }

    /// Allocate a zero-initialized premultiplied-alpha RGBA8 buffer.
    pub fn new_premultiplied(width: u32, height: u32) -> FilterResult<Self> {
        Self::new_with_mode(width, height, AlphaMode::Premultiplied)
    }

    /// Allocate a zero-initialized RGBA8 buffer with an explicit [`AlphaMode`].
    pub fn new_with_mode(width: u32, height: u32, alpha_mode: AlphaMode) -> FilterResult<Self> {
        let pixels = validate_filter_dimensions(width, height)?;
        let byte_len = pixels
            .checked_mul(4)
            .ok_or(FilterError::InvalidDimensions {
                width,
                height,
                max_pixels: MAX_FILTER_PIXELS,
            })?;
        Ok(Self {
            width,
            height,
            data: vec![0u8; byte_len],
            alpha_mode,
        })
    }

    /// Construct from an existing straight-alpha RGBA8 byte vector.
    pub fn from_straight_rgba(width: u32, height: u32, data: Vec<u8>) -> FilterResult<Self> {
        Self::from_raw(width, height, data, AlphaMode::Straight)
    }

    /// Construct from an existing premultiplied-alpha RGBA8 byte vector.
    pub fn from_premul_rgba(width: u32, height: u32, data: Vec<u8>) -> FilterResult<Self> {
        Self::from_raw(width, height, data, AlphaMode::Premultiplied)
    }

    /// Construct from an existing byte buffer with an explicit [`AlphaMode`].
    pub fn from_raw(
        width: u32,
        height: u32,
        data: Vec<u8>,
        alpha_mode: AlphaMode,
    ) -> FilterResult<Self> {
        let pixels = validate_filter_dimensions(width, height)?;
        let expected = pixels
            .checked_mul(4)
            .ok_or(FilterError::InvalidDimensions {
                width,
                height,
                max_pixels: MAX_FILTER_PIXELS,
            })?;
        if data.len() != expected {
            return Err(FilterError::BufferLengthMismatch {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
            alpha_mode,
        })
    }

    /// Create a uniform solid-color straight-alpha image.
    pub fn from_solid(width: u32, height: u32, rgba: [u8; 4]) -> FilterResult<Self> {
        let pixels = validate_filter_dimensions(width, height)?;
        let mut data = Vec::with_capacity(pixels * 4);
        for _ in 0..pixels {
            data.extend_from_slice(&rgba);
        }
        Ok(Self {
            width,
            height,
            data,
            alpha_mode: AlphaMode::Straight,
        })
    }

    /// Create a uniform solid-color premultiplied-alpha image from a straight color.
    pub fn from_solid_premul(
        width: u32,
        height: u32,
        straight_rgba: [u8; 4],
    ) -> FilterResult<Self> {
        let pm = premultiply_pixel(straight_rgba);
        let pixels = validate_filter_dimensions(width, height)?;
        let mut data = Vec::with_capacity(pixels * 4);
        for _ in 0..pixels {
            data.extend_from_slice(&pm);
        }
        Ok(Self {
            width,
            height,
            data,
            alpha_mode: AlphaMode::Premultiplied,
        })
    }

    /// Create an [`RgbaImageBuf`] from a [`crate::paint::raster_pro::RgbaImage`] (straight RGBA8).
    pub fn from_rgba_image(img: &RgbaImage) -> FilterResult<Self> {
        Self::from_straight_rgba(img.width, img.height, img.data.clone())
    }

    /// Export this buffer as a straight-alpha [`crate::paint::raster_pro::RgbaImage`].
    pub fn to_rgba_image(&self) -> RgbaImage {
        let straight = self.to_straight();
        RgbaImage {
            width: straight.width,
            height: straight.height,
            data: straight.data,
        }
    }

    /// Construct a premultiplied [`RgbaImageBuf`] from [`crate::renderer::raster_2d::SoftwareRasterizer::pixels_premul`].
    pub fn from_packed_premul(width: u32, height: u32, packed: &[u32]) -> FilterResult<Self> {
        let pixels = validate_filter_dimensions(width, height)?;
        if packed.len() != pixels {
            return Err(FilterError::BufferLengthMismatch {
                expected: pixels * 4,
                actual: packed.len() * 4,
            });
        }
        let mut data = Vec::with_capacity(pixels * 4);
        for &p in packed {
            let (r, g, b, a) = unpack_premul(p);
            data.extend_from_slice(&[r, g, b, a]);
        }
        Ok(Self {
            width,
            height,
            data,
            alpha_mode: AlphaMode::Premultiplied,
        })
    }

    /// Export this buffer as bit-packed premultiplied `u32` pixels (`0xAABBGGRR`) matching
    /// [`crate::renderer::raster_2d::SoftwareRasterizer`].
    pub fn to_packed_premul(&self) -> Vec<u32> {
        let pixels = self.pixel_count();
        let mut out = Vec::with_capacity(pixels);
        match self.alpha_mode {
            AlphaMode::Premultiplied => {
                for px in self.data.as_chunks::<4>().0 {
                    out.push(pack_premul(px[0], px[1], px[2], px[3]));
                }
            }
            AlphaMode::Straight => {
                for px in self.data.as_chunks::<4>().0 {
                    out.push(premultiply_rgba(px[0], px[1], px[2], px[3]));
                }
            }
        }
        out
    }

    /// Export directly to straight RGBA8 from packed premultiplied `u32` pixels.
    pub fn from_packed_premul_to_straight(
        width: u32,
        height: u32,
        packed: &[u32],
    ) -> FilterResult<Self> {
        let pixels = validate_filter_dimensions(width, height)?;
        if packed.len() != pixels {
            return Err(FilterError::BufferLengthMismatch {
                expected: pixels * 4,
                actual: packed.len() * 4,
            });
        }
        let mut data = Vec::with_capacity(pixels * 4);
        for &p in packed {
            data.extend_from_slice(&unpremultiply_to_rgba(p));
        }
        Ok(Self {
            width,
            height,
            data,
            alpha_mode: AlphaMode::Straight,
        })
    }

    /// Total number of pixels (`width * height`).
    #[inline]
    pub fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    /// Byte stride per scanline (`width * 4`).
    #[inline]
    pub fn stride(&self) -> usize {
        self.width as usize * 4
    }

    /// True if stored in premultiplied alpha format.
    #[inline]
    pub const fn is_premultiplied(&self) -> bool {
        matches!(self.alpha_mode, AlphaMode::Premultiplied)
    }

    /// Convert to premultiplied alpha in place.
    pub fn premultiply_in_place(&mut self) {
        if self.alpha_mode == AlphaMode::Premultiplied {
            return;
        }
        for px in self.data.as_chunks_mut::<4>().0 {
            let pm = premultiply_pixel([px[0], px[1], px[2], px[3]]);
            px.copy_from_slice(&pm);
        }
        self.alpha_mode = AlphaMode::Premultiplied;
    }

    /// Convert to straight (unpremultiplied) alpha in place.
    pub fn unpremultiply_in_place(&mut self) {
        if self.alpha_mode == AlphaMode::Straight {
            return;
        }
        for px in self.data.as_chunks_mut::<4>().0 {
            let st = unpremultiply_pixel([px[0], px[1], px[2], px[3]]);
            px.copy_from_slice(&st);
        }
        self.alpha_mode = AlphaMode::Straight;
    }

    /// Return a premultiplied copy (or clone if already premultiplied).
    pub fn to_premultiplied(&self) -> Self {
        let mut copy = self.clone();
        copy.premultiply_in_place();
        copy
    }

    /// Consume `self` and return a premultiplied buffer.
    pub fn into_premultiplied(mut self) -> Self {
        self.premultiply_in_place();
        self
    }

    /// Return a straight-alpha copy (or clone if already straight).
    pub fn to_straight(&self) -> Self {
        let mut copy = self.clone();
        copy.unpremultiply_in_place();
        copy
    }

    /// Consume `self` and return a straight-alpha buffer.
    pub fn into_straight(mut self) -> Self {
        self.unpremultiply_in_place();
        self
    }

    /// Convert to the target [`AlphaMode`] in place.
    pub fn convert_alpha_mode_in_place(&mut self, target: AlphaMode) {
        match target {
            AlphaMode::Straight => self.unpremultiply_in_place(),
            AlphaMode::Premultiplied => self.premultiply_in_place(),
        }
    }

    /// Extract SVG `SourceAlpha`: `[0, 0, 0, A]` for every pixel.
    ///
    /// Because `0 * A == 0`, `SourceAlpha` is identical in straight and premultiplied space.
    pub fn extract_alpha_buf(&self) -> Self {
        let mut data = vec![0u8; self.data.len()];
        for (src_px, dst_px) in self
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(data.as_chunks_mut::<4>().0.iter_mut())
        {
            dst_px[3] = src_px[3];
        }
        Self {
            width: self.width,
            height: self.height,
            data,
            alpha_mode: self.alpha_mode,
        }
    }

    /// Fill every pixel with `rgba` (interpreted in the buffer's current [`AlphaMode`]).
    pub fn fill(&mut self, rgba: [u8; 4]) {
        for px in self.data.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&rgba);
        }
    }

    /// Clear every pixel to transparent black `[0, 0, 0, 0]`.
    pub fn clear(&mut self) {
        self.data.fill(0);
    }

    /// Read a pixel at `(x, y)` or `None` if out of bounds.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let off = (y as usize * self.width as usize + x as usize) * 4;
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
        if x >= self.width || y >= self.height {
            return;
        }
        let off = (y as usize * self.width as usize + x as usize) * 4;
        self.data[off..off + 4].copy_from_slice(&rgba);
    }

    /// Read a pixel using signed coordinates and an [`EdgeMode`] boundary policy.
    #[inline]
    pub fn sample_edge(&self, x: i32, y: i32, mode: EdgeMode) -> [u8; 4] {
        let Some(rx) = blur_convolve::resolve_coord(x, self.width as i32, mode) else {
            return [0, 0, 0, 0];
        };
        let Some(ry) = blur_convolve::resolve_coord(y, self.height as i32, mode) else {
            return [0, 0, 0, 0];
        };
        let off = (ry * self.width as usize + rx) * 4;
        [
            self.data[off],
            self.data[off + 1],
            self.data[off + 2],
            self.data[off + 3],
        ]
    }

    /// Bilinearly sample this buffer at floating-point pixel coordinates `(x, y)` returning
    /// `[r, g, b, a]` in `[0.0, 255.0]` using `mode` for out-of-bounds taps.
    #[inline]
    pub fn sample_bilinear_f32(&self, x: f32, y: f32, mode: EdgeMode) -> [f32; 4] {
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;

        let p00 = self.sample_edge(x0, y0, mode);
        let p10 = self.sample_edge(x0 + 1, y0, mode);
        let p01 = self.sample_edge(x0, y0 + 1, mode);
        let p11 = self.sample_edge(x0 + 1, y0 + 1, mode);

        let w00 = (1.0 - fx) * (1.0 - fy);
        let w10 = fx * (1.0 - fy);
        let w01 = (1.0 - fx) * fy;
        let w11 = fx * fy;

        let mut out = [0.0_f32; 4];
        for c in 0..4 {
            out[c] = f32::from(p00[c]) * w00
                + f32::from(p10[c]) * w10
                + f32::from(p01[c]) * w01
                + f32::from(p11[c]) * w11;
        }
        out
    }

    /// Zero out all pixels outside `region`.
    pub fn clear_outside_region(&mut self, region: FilterRegion) {
        let clipped = region.clamp_to_bounds(self.width, self.height);
        let w = self.width as usize;
        let rx0 = clipped.x as usize;
        let ry0 = clipped.y as usize;
        let rx1 = rx0 + clipped.width as usize;
        let ry1 = ry0 + clipped.height as usize;

        for y in 0..self.height as usize {
            let row_off = y * w * 4;
            if y < ry0 || y >= ry1 || clipped.is_empty() {
                self.data[row_off..row_off + w * 4].fill(0);
            } else {
                if rx0 > 0 {
                    self.data[row_off..row_off + rx0 * 4].fill(0);
                }
                if rx1 < w {
                    self.data[row_off + rx1 * 4..row_off + w * 4].fill(0);
                }
            }
        }
    }

    /// Convert this buffer into normalized `[0.0, 1.0]` floating-point RGBA pixels in the specified
    /// [`ColorInterpolation`] space (preserving `alpha_mode` semantics).
    pub fn to_f32_pixels(&self, color_space: ColorInterpolation) -> Vec<[f32; 4]> {
        let inv255 = 1.0_f32 / 255.0;
        let mut out = Vec::with_capacity(self.pixel_count());
        match color_space {
            ColorInterpolation::SRgb => {
                for px in self.data.as_chunks::<4>().0 {
                    out.push([
                        f32::from(px[0]) * inv255,
                        f32::from(px[1]) * inv255,
                        f32::from(px[2]) * inv255,
                        f32::from(px[3]) * inv255,
                    ]);
                }
            }
            ColorInterpolation::LinearRgb => {
                let lut = build_srgb_to_linear_lut();
                match self.alpha_mode {
                    AlphaMode::Straight => {
                        for px in self.data.as_chunks::<4>().0 {
                            out.push([
                                lut[px[0] as usize],
                                lut[px[1] as usize],
                                lut[px[2] as usize],
                                f32::from(px[3]) * inv255,
                            ]);
                        }
                    }
                    AlphaMode::Premultiplied => {
                        for px in self.data.as_chunks::<4>().0 {
                            let st = unpremultiply_pixel([px[0], px[1], px[2], px[3]]);
                            let a = f32::from(st[3]) * inv255;
                            out.push([
                                lut[st[0] as usize] * a,
                                lut[st[1] as usize] * a,
                                lut[st[2] as usize] * a,
                                a,
                            ]);
                        }
                    }
                }
            }
        }
        out
    }

    /// Reconstruct an [`RgbaImageBuf`] from normalized `[0.0, 1.0]` floating-point pixels.
    pub fn from_f32_pixels(
        width: u32,
        height: u32,
        pixels: &[[f32; 4]],
        alpha_mode: AlphaMode,
        color_space: ColorInterpolation,
    ) -> FilterResult<Self> {
        let expected_px = validate_filter_dimensions(width, height)?;
        if pixels.len() != expected_px {
            return Err(FilterError::BufferLengthMismatch {
                expected: expected_px * 4,
                actual: pixels.len() * 4,
            });
        }
        let mut data = Vec::with_capacity(expected_px * 4);
        match color_space {
            ColorInterpolation::SRgb => {
                for p in pixels {
                    data.push(clamp_u8_unit(p[0]));
                    data.push(clamp_u8_unit(p[1]));
                    data.push(clamp_u8_unit(p[2]));
                    data.push(clamp_u8_unit(p[3]));
                }
            }
            ColorInterpolation::LinearRgb => match alpha_mode {
                AlphaMode::Straight => {
                    for p in pixels {
                        data.push(linear_to_srgb_u8(p[0]));
                        data.push(linear_to_srgb_u8(p[1]));
                        data.push(linear_to_srgb_u8(p[2]));
                        data.push(clamp_u8_unit(p[3]));
                    }
                }
                AlphaMode::Premultiplied => {
                    for p in pixels {
                        let a = p[3].clamp(0.0, 1.0);
                        if a <= 1e-6 {
                            data.extend_from_slice(&[0, 0, 0, 0]);
                        } else {
                            let inv_a = 1.0 / a;
                            let r = linear_f32_to_srgb(p[0] * inv_a) * a;
                            let g = linear_f32_to_srgb(p[1] * inv_a) * a;
                            let b = linear_f32_to_srgb(p[2] * inv_a) * a;
                            data.push(clamp_u8_unit(r));
                            data.push(clamp_u8_unit(g));
                            data.push(clamp_u8_unit(b));
                            data.push(clamp_u8_unit(a));
                        }
                    }
                }
            },
        }
        Ok(Self {
            width,
            height,
            data,
            alpha_mode,
        })
    }

    /// Sum of each channel `[R, G, B, A]` across all pixels (in `f64` for conservation checks).
    pub fn channel_sums(&self) -> [f64; 4] {
        let mut sums = [0.0_f64; 4];
        for px in self.data.as_chunks::<4>().0 {
            sums[0] += f64::from(px[0]);
            sums[1] += f64::from(px[1]);
            sums[2] += f64::from(px[2]);
            sums[3] += f64::from(px[3]);
        }
        sums
    }

    /// Compute the maximum per-channel absolute difference against another equal-sized buffer.
    pub fn max_channel_diff(&self, other: &Self) -> FilterResult<u8> {
        if self.width != other.width || self.height != other.height {
            return Err(FilterError::DimensionMismatch {
                expected_w: self.width,
                expected_h: self.height,
                actual_w: other.width,
                actual_h: other.height,
            });
        }
        let mut max_d = 0u8;
        for (&a, &b) in self.data.iter().zip(other.data.iter()) {
            let d = a.abs_diff(b);
            if d > max_d {
                max_d = d;
            }
        }
        Ok(max_d)
    }

    /// Compute root-mean-square (RMS) channel difference in `[0.0, 255.0]` against another buffer.
    pub fn rms_diff(&self, other: &Self) -> FilterResult<f64> {
        if self.width != other.width || self.height != other.height {
            return Err(FilterError::DimensionMismatch {
                expected_w: self.width,
                expected_h: self.height,
                actual_w: other.width,
                actual_h: other.height,
            });
        }
        if self.data.is_empty() {
            return Ok(0.0);
        }
        let mut sq_sum = 0.0_f64;
        for (&a, &b) in self.data.iter().zip(other.data.iter()) {
            let d = f64::from(a) - f64::from(b);
            sq_sum += d * d;
        }
        Ok((sq_sum / self.data.len() as f64).sqrt())
    }
}

/// Unique identifier for a node in a [`FilterGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FilterNodeId(pub usize);

impl fmt::Display for FilterNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node#{}", self.0)
    }
}

/// Input selector for a filter primitive in a [`FilterGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterInput {
    /// Original input graphic passed to the filter graph.
    SourceGraphic,
    /// Alpha channel of the original input graphic (`[0, 0, 0, A]`).
    SourceAlpha,
    /// Backdrop image behind the filtered element (falls back to transparent black if absent).
    BackgroundImage,
    /// Alpha channel of the backdrop image (`[0, 0, 0, A]`).
    BackgroundAlpha,
    /// Active fill paint buffer (falls back to transparent black if absent).
    FillPaint,
    /// Active stroke paint buffer (falls back to transparent black if absent).
    StrokePaint,
    /// Output produced by another node in the same [`FilterGraph`] by index.
    Node(usize),
}

impl FilterInput {
    /// Convenience constructor from a [`FilterNodeId`].
    #[inline]
    pub const fn from_id(id: FilterNodeId) -> Self {
        Self::Node(id.0)
    }
}

/// Complete SVG 1.1 / Filter Effects Level 1 / DrawingML filter primitive catalog.
#[derive(Debug, Clone)]
pub enum FilterPrimitive {
    /// Separable Gaussian blur (`feGaussianBlur`), auto-selecting exact 1D kernel (`sigma <= 4`)
    /// or 3-pass `O(1)` sliding-sum box blur (`sigma > 4`).
    GaussianBlur {
        input: FilterInput,
        params: GaussianBlurParams,
    },
    /// Dual-Kawase fast multi-level pyramid blur.
    DualKawaseBlur {
        input: FilterInput,
        params: DualKawaseParams,
    },
    /// General `N×M` spatial convolution (`feConvolveMatrix`).
    ConvolveMatrix {
        input: FilterInput,
        params: Box<ConvolveMatrixParams>,
    },
    /// Photographic unsharp masking (`orig + amount * (orig - blur)`).
    UnsharpMask {
        input: FilterInput,
        params: UnsharpMaskParams,
    },
    /// Integer pixel translation (`feOffset`).
    Offset {
        input: FilterInput,
        dx: i32,
        dy: i32,
        edge_mode: EdgeMode,
    },
    /// SVG Filter Effects Level 1 `feDropShadow`.
    DropShadow {
        input: FilterInput,
        params: DropShadowParams,
    },
    /// DrawingML `<a:innerShdw>` inner shadow effect.
    InnerShadow {
        input: FilterInput,
        params: InnerShadowParams,
    },
    /// DrawingML `<a:glow>` outer halo glow effect.
    OuterGlow {
        input: FilterInput,
        params: GlowParams,
    },
    /// DrawingML `<a:softEdge>` feathered alpha edge effect.
    SoftEdge { input: FilterInput, radius: f32 },
    /// Full 5×4 affine color matrix (`feColorMatrix`).
    ColorMatrix {
        input: FilterInput,
        matrix: ColorMatrix5x4,
    },
    /// Per-channel transfer function (`feComponentTransfer`) compiled to 256-entry LUTs.
    ComponentTransfer {
        input: FilterInput,
        params: Box<ComponentTransferParams>,
    },
    /// Fast separable Van Herk / Gil-Werman `O(1)` `feMorphology` (`Dilate` / `Erode`).
    Morphology {
        input: FilterInput,
        params: MorphologyParams,
    },
    /// Alpha height-field Lambertian diffuse lighting (`feDiffuseLighting`).
    DiffuseLighting {
        input: FilterInput,
        params: Box<DiffuseLightingParams>,
    },
    /// Alpha height-field Blinn-Phong specular lighting (`feSpecularLighting`).
    SpecularLighting {
        input: FilterInput,
        params: Box<SpecularLightingParams>,
    },
    /// W3C 16-mode pixel blending (`feBlend`).
    Blend {
        input: FilterInput,
        input2: FilterInput,
        mode: FeBlendMode,
    },
    /// Porter-Duff and arithmetic compositing (`feComposite`).
    Composite {
        input: FilterInput,
        input2: FilterInput,
        op: FeCompositeOp,
    },
    /// Ordered painter's `Over` merge stack (`feMerge`).
    Merge { inputs: Vec<FilterInput> },
    /// Constant solid RGBA flood fill (`feFlood`).
    Flood { color: [u8; 4], opacity: f32 },
    /// Deterministic SVG 1.1 Perlin noise generator (`feTurbulence`).
    Turbulence { params: TurbulenceParams },
    /// Procedural OpenSimplex-style paper/watermark grain texture generator.
    GrainNoise { params: GrainNoiseParams },
    /// Bilinear channel-driven pixel displacement (`feDisplacementMap`).
    DisplacementMap {
        input: FilterInput,
        map: FilterInput,
        params: DisplacementMapParams,
    },
    /// Periodic pattern tiler (`feTile`).
    Tile {
        input: FilterInput,
        params: TileParams,
    },
}

impl FilterPrimitive {
    /// Collect all [`FilterInput`] dependencies referenced by this primitive.
    pub fn collect_inputs(&self, out: &mut Vec<FilterInput>) {
        match self {
            Self::GaussianBlur { input, .. }
            | Self::DualKawaseBlur { input, .. }
            | Self::ConvolveMatrix { input, .. }
            | Self::UnsharpMask { input, .. }
            | Self::Offset { input, .. }
            | Self::DropShadow { input, .. }
            | Self::InnerShadow { input, .. }
            | Self::OuterGlow { input, .. }
            | Self::SoftEdge { input, .. }
            | Self::ColorMatrix { input, .. }
            | Self::ComponentTransfer { input, .. }
            | Self::Morphology { input, .. }
            | Self::DiffuseLighting { input, .. }
            | Self::SpecularLighting { input, .. }
            | Self::Tile { input, .. } => out.push(*input),
            Self::Blend { input, input2, .. } | Self::Composite { input, input2, .. } => {
                out.push(*input);
                out.push(*input2);
            }
            Self::DisplacementMap { input, map, .. } => {
                out.push(*input);
                out.push(*map);
            }
            Self::Merge { inputs } => out.extend_from_slice(inputs),
            Self::Flood { .. } | Self::Turbulence { .. } | Self::GrainNoise { .. } => {}
        }
    }
}

/// A single node in a [`FilterGraph`].
#[derive(Debug, Clone)]
pub struct FilterNode {
    pub id: FilterNodeId,
    pub name: Option<String>,
    pub primitive: FilterPrimitive,
    pub subregion: Option<FilterRegion>,
    pub color_interpolation: ColorInterpolation,
}

/// Directed Acyclic Graph (DAG) of SVG / DrawingML filter primitives.
#[derive(Debug, Clone, Default)]
pub struct FilterGraph {
    nodes: Vec<FilterNode>,
    named_results: HashMap<String, FilterNodeId>,
    output: Option<FilterNodeId>,
}

impl FilterGraph {
    /// Create an empty [`FilterGraph`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a primitive node to the graph and return its [`FilterNodeId`].
    ///
    /// By default, the most recently added node becomes the graph output unless overridden by
    /// [`Self::set_output`].
    pub fn add_node(&mut self, primitive: FilterPrimitive) -> FilterNodeId {
        self.add_node_full(None, primitive, None, ColorInterpolation::SRgb)
    }

    /// Append a named primitive node (corresponding to SVG `result="name"`).
    pub fn add_named_node(
        &mut self,
        name: impl Into<String>,
        primitive: FilterPrimitive,
    ) -> FilterNodeId {
        self.add_node_full(Some(name.into()), primitive, None, ColorInterpolation::SRgb)
    }

    /// Append a primitive node with full options (optional name, subregion, and color space).
    pub fn add_node_full(
        &mut self,
        name: Option<String>,
        primitive: FilterPrimitive,
        subregion: Option<FilterRegion>,
        color_interpolation: ColorInterpolation,
    ) -> FilterNodeId {
        let id = FilterNodeId(self.nodes.len());
        if let Some(ref n) = name {
            self.named_results.insert(n.clone(), id);
        }
        self.nodes.push(FilterNode {
            id,
            name,
            primitive,
            subregion,
            color_interpolation,
        });
        self.output = Some(id);
        id
    }

    /// Look up a node by its SVG `result` name.
    pub fn resolve_name(&self, name: &str) -> Option<FilterNodeId> {
        self.named_results.get(name).copied()
    }

    /// Explicitly choose which node produces the final graph output.
    pub fn set_output(&mut self, id: FilterNodeId) -> FilterResult<()> {
        if id.0 >= self.nodes.len() {
            return Err(FilterError::InvalidNodeId(id));
        }
        self.output = Some(id);
        Ok(())
    }

    /// Return the configured output node, if any.
    #[inline]
    pub const fn output_node(&self) -> Option<FilterNodeId> {
        self.output
    }

    /// Slice of all nodes in insertion order.
    #[inline]
    pub fn nodes(&self) -> &[FilterNode] {
        &self.nodes
    }

    /// Mutably access a node (for example to attach a subregion or alter color interpolation).
    pub fn node_mut(&mut self, id: FilterNodeId) -> Option<&mut FilterNode> {
        self.nodes.get_mut(id.0)
    }

    /// Number of nodes in the graph.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// True if the graph has no nodes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Validate all edges and compute a deterministic Kahn topological execution order for all
    /// nodes reachable from [`Self::output_node`].
    pub fn topological_order(&self) -> FilterResult<Vec<usize>> {
        if self.nodes.is_empty() {
            return Err(FilterError::EmptyGraph);
        }
        let output_id = self.output.unwrap_or(FilterNodeId(self.nodes.len() - 1));
        if output_id.0 >= self.nodes.len() {
            return Err(FilterError::InvalidNodeId(output_id));
        }

        let n = self.nodes.len();
        let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut input_buf = Vec::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            input_buf.clear();
            node.primitive.collect_inputs(&mut input_buf);
            for inp in &input_buf {
                if let FilterInput::Node(dep) = *inp {
                    if dep >= n {
                        return Err(FilterError::InvalidNodeId(FilterNodeId(dep)));
                    }
                    if dep == idx {
                        return Err(FilterError::CycleDetected(FilterNodeId(idx)));
                    }
                    if !deps[idx].contains(&dep) {
                        deps[idx].push(dep);
                    }
                }
            }
        }

        // Restrict execution to nodes reachable backward from `output_id` (dead-node elimination).
        let mut reachable = vec![false; n];
        let mut stack = vec![output_id.0];
        reachable[output_id.0] = true;
        while let Some(u) = stack.pop() {
            for &d in &deps[u] {
                if !reachable[d] {
                    reachable[d] = true;
                    stack.push(d);
                }
            }
        }

        let mut in_degree = vec![0usize; n];
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut reachable_count = 0usize;
        for u in 0..n {
            if !reachable[u] {
                continue;
            }
            reachable_count += 1;
            for &d in &deps[u] {
                dependents[d].push(u);
                in_degree[u] += 1;
            }
        }

        let mut ready = VecDeque::new();
        for (u, &deg) in in_degree.iter().enumerate() {
            if reachable[u] && deg == 0 {
                ready.push_back(u);
            }
        }

        let mut order = Vec::with_capacity(reachable_count);
        while let Some(u) = ready.pop_front() {
            order.push(u);
            for &v in &dependents[u] {
                in_degree[v] -= 1;
                if in_degree[v] == 0 {
                    ready.push_back(v);
                }
            }
        }

        if order.len() != reachable_count {
            let cyclic = (0..n)
                .find(|&u| reachable[u] && in_degree[u] > 0)
                .unwrap_or(output_id.0);
            return Err(FilterError::CycleDetected(FilterNodeId(cyclic)));
        }

        Ok(order)
    }

    /// Build a standard SVG drop-shadow filter graph (`feDropShadow`).
    pub fn drop_shadow(params: DropShadowParams) -> Self {
        let mut g = Self::new();
        g.add_node(FilterPrimitive::DropShadow {
            input: FilterInput::SourceGraphic,
            params,
        });
        g
    }

    /// Build a DrawingML inner-shadow filter graph.
    pub fn inner_shadow(params: InnerShadowParams) -> Self {
        let mut g = Self::new();
        g.add_node(FilterPrimitive::InnerShadow {
            input: FilterInput::SourceGraphic,
            params,
        });
        g
    }

    /// Build a DrawingML outer-glow filter graph.
    pub fn outer_glow(params: GlowParams) -> Self {
        let mut g = Self::new();
        g.add_node(FilterPrimitive::OuterGlow {
            input: FilterInput::SourceGraphic,
            params,
        });
        g
    }

    /// Build a classic SVG 3D bevel-and-emboss graph using Gaussian blur on `SourceAlpha`,
    /// `feSpecularLighting`, `feComposite(In)` masked to `SourceAlpha`, and `feComposite(Arithmetic)`
    /// merged over `SourceGraphic`.
    pub fn bevel_emboss(blur_sigma: f32, surface_scale: f32, specular_exponent: f32) -> Self {
        let mut g = Self::new();
        let blurred = g.add_named_node(
            "blur",
            FilterPrimitive::GaussianBlur {
                input: FilterInput::SourceAlpha,
                params: GaussianBlurParams::uniform(blur_sigma),
            },
        );
        let spec = g.add_named_node(
            "specOut",
            FilterPrimitive::SpecularLighting {
                input: FilterInput::from_id(blurred),
                params: Box::new(SpecularLightingParams {
                    surface_scale,
                    specular_constant: 0.75,
                    specular_exponent,
                    light_color: [255, 255, 255],
                    light: LightSource::PointLight {
                        x: -50.0,
                        y: -100.0,
                        z: 200.0,
                    },
                    kernel_unit_length: None,
                }),
            },
        );
        let masked_spec = g.add_named_node(
            "specMasked",
            FilterPrimitive::Composite {
                input: FilterInput::from_id(spec),
                input2: FilterInput::SourceAlpha,
                op: FeCompositeOp::In,
            },
        );
        g.add_named_node(
            "lit",
            FilterPrimitive::Composite {
                input: FilterInput::SourceGraphic,
                input2: FilterInput::from_id(masked_spec),
                op: FeCompositeOp::Arithmetic {
                    k1: 0.0,
                    k2: 1.0,
                    k3: 1.0,
                    k4: 0.0,
                },
            },
        );
        g
    }

    /// Build a procedural frosted-glass effect graph (`feTurbulence` -> `feDisplacementMap` ->
    /// `feGaussianBlur`).
    pub fn frosted_glass(
        seed: i32,
        frequency: f64,
        displacement_scale: f32,
        blur_sigma: f32,
    ) -> Self {
        let mut g = Self::new();
        let turb = g.add_named_node(
            "noise",
            FilterPrimitive::Turbulence {
                params: TurbulenceParams {
                    base_frequency_x: frequency,
                    base_frequency_y: frequency,
                    num_octaves: 3,
                    seed,
                    stitch_tiles: StitchTiles::Stitch,
                    kind: TurbulenceType::FractalNoise,
                    tile_width: None,
                    tile_height: None,
                },
            },
        );
        let disp = g.add_named_node(
            "displaced",
            FilterPrimitive::DisplacementMap {
                input: FilterInput::SourceGraphic,
                map: FilterInput::from_id(turb),
                params: DisplacementMapParams {
                    scale: displacement_scale,
                    x_channel: ChannelSelector::R,
                    y_channel: ChannelSelector::G,
                    edge_mode: EdgeMode::Duplicate,
                    interpolate_bilinear: true,
                },
            },
        );
        g.add_named_node(
            "frosted",
            FilterPrimitive::GaussianBlur {
                input: FilterInput::from_id(disp),
                params: GaussianBlurParams::uniform(blur_sigma),
            },
        );
        g
    }

    /// Build a paper/watermark grain overlay filter graph blending procedural grain over
    /// `SourceGraphic` using `Multiply`.
    pub fn paper_watermark_texture(preset: GrainPreset, seed: u64, intensity: f32) -> Self {
        let mut g = Self::new();
        let grain = g.add_named_node(
            "grain",
            FilterPrimitive::GrainNoise {
                params: GrainNoiseParams::from_preset(preset, seed).with_intensity(intensity),
            },
        );
        g.add_named_node(
            "textured",
            FilterPrimitive::Blend {
                input: FilterInput::from_id(grain),
                input2: FilterInput::SourceGraphic,
                mode: FeBlendMode::Multiply,
            },
        );
        g
    }
}

/// Statistics collected by [`BufferPool`] during filter graph evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PoolStats {
    /// Number of brand-new heap buffer allocations performed.
    pub allocations: usize,
    /// Number of intermediate buffer requests satisfied by recycling a pooled buffer.
    pub reuses: usize,
    /// Maximum number of simultaneously live intermediate buffers.
    pub peak_live_buffers: usize,
    /// Number of buffers currently sitting idle in the pool.
    pub current_pooled: usize,
}

/// Reusable pool of [`RgbaImageBuf`] allocations for zero-thrash multi-stage filter DAGs.
#[derive(Debug, Default)]
pub struct BufferPool {
    free: Vec<RgbaImageBuf>,
    max_cached: usize,
    live_count: usize,
    stats: PoolStats,
}

impl BufferPool {
    /// Create a pool retaining up to `max_cached` idle buffers between evaluations.
    pub fn new(max_cached: usize) -> Self {
        Self {
            free: Vec::with_capacity(max_cached.min(16)),
            max_cached,
            live_count: 0,
            stats: PoolStats::default(),
        }
    }

    /// Acquire a cleared buffer of size `(width, height)` in `alpha_mode`, reusing a matching
    /// pooled allocation whenever possible.
    pub fn acquire(
        &mut self,
        width: u32,
        height: u32,
        alpha_mode: AlphaMode,
    ) -> FilterResult<RgbaImageBuf> {
        let pixels = validate_filter_dimensions(width, height)?;
        let expected_bytes = pixels * 4;
        self.live_count += 1;
        if self.live_count > self.stats.peak_live_buffers {
            self.stats.peak_live_buffers = self.live_count;
        }

        if let Some(pos) = self
            .free
            .iter()
            .position(|b| b.data.len() == expected_bytes)
        {
            let mut buf = self.free.swap_remove(pos);
            buf.width = width;
            buf.height = height;
            buf.alpha_mode = alpha_mode;
            buf.clear();
            self.stats.reuses += 1;
            self.stats.current_pooled = self.free.len();
            return Ok(buf);
        }

        self.stats.allocations += 1;
        RgbaImageBuf::new_with_mode(width, height, alpha_mode)
    }

    /// Return a finished intermediate buffer to the pool for reuse by downstream nodes.
    pub fn release(&mut self, buf: RgbaImageBuf) {
        self.live_count = self.live_count.saturating_sub(1);
        if self.free.len() < self.max_cached {
            self.free.push(buf);
            self.stats.current_pooled = self.free.len();
        }
    }

    /// Borrow a pooled buffer, write `src`'s data into it, and return the pooled copy.
    pub fn clone_into_pooled(&mut self, src: &RgbaImageBuf) -> FilterResult<RgbaImageBuf> {
        let mut buf = self.acquire(src.width, src.height, src.alpha_mode)?;
        buf.data.copy_from_slice(&src.data);
        Ok(buf)
    }

    /// Current pool allocation/reuse telemetry.
    #[inline]
    pub const fn stats(&self) -> PoolStats {
        self.stats
    }

    /// Reset telemetry counters while keeping pooled capacity warm.
    pub fn reset_stats(&mut self) {
        self.stats = PoolStats {
            allocations: 0,
            reuses: 0,
            peak_live_buffers: self.live_count,
            current_pooled: self.free.len(),
        };
    }

    /// Drop all cached buffers to reclaim memory.
    pub fn clear(&mut self) {
        self.free.clear();
        self.stats.current_pooled = 0;
    }
}

/// External image inputs supplied when evaluating a [`FilterGraph`].
#[derive(Debug, Clone)]
pub struct FilterContext {
    pub source_graphic: RgbaImageBuf,
    pub background_image: Option<RgbaImageBuf>,
    pub fill_paint: Option<RgbaImageBuf>,
    pub stroke_paint: Option<RgbaImageBuf>,
}

impl FilterContext {
    /// Construct a context with only `SourceGraphic`.
    pub fn new(source_graphic: RgbaImageBuf) -> Self {
        Self {
            source_graphic,
            background_image: None,
            fill_paint: None,
            stroke_paint: None,
        }
    }

    /// Attach a `BackgroundImage` buffer.
    pub fn with_background(mut self, bg: RgbaImageBuf) -> Self {
        self.background_image = Some(bg);
        self
    }

    /// Attach a `FillPaint` buffer.
    pub fn with_fill_paint(mut self, fill: RgbaImageBuf) -> Self {
        self.fill_paint = Some(fill);
        self
    }

    /// Attach a `StrokePaint` buffer.
    pub fn with_stroke_paint(mut self, stroke: RgbaImageBuf) -> Self {
        self.stroke_paint = Some(stroke);
        self
    }
}

/// Diagnostic report returned by [`FilterGraphExecutor::execute_with_context`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionReport {
    /// Topological sequence of evaluated node indices.
    pub execution_order: Vec<usize>,
    /// Final output node index.
    pub output_node: usize,
    /// Intermediate buffer pool metrics observed across this run.
    pub pool_stats: PoolStats,
}

/// Topological DAG evaluator for [`FilterGraph`] with reference-counted [`BufferPool`] recycling.
#[derive(Debug)]
pub struct FilterGraphExecutor {
    pool: BufferPool,
}

impl Default for FilterGraphExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl FilterGraphExecutor {
    /// Create a new executor with a default pool capacity of 16 intermediate buffers.
    pub fn new() -> Self {
        Self {
            pool: BufferPool::new(16),
        }
    }

    /// Create an executor with an explicit maximum intermediate buffer pool size.
    pub fn with_pool_capacity(max_cached: usize) -> Self {
        Self {
            pool: BufferPool::new(max_cached),
        }
    }

    /// Inspect accumulated [`BufferPool`] statistics.
    #[inline]
    pub const fn pool_stats(&self) -> PoolStats {
        self.pool.stats()
    }

    /// Release all cached intermediate buffers held by the internal pool.
    pub fn clear_pool(&mut self) {
        self.pool.clear();
    }

    /// Execute `graph` against `source` and return the resulting [`RgbaImageBuf`] in `source`'s
    /// [`AlphaMode`].
    pub fn execute(
        &mut self,
        graph: &FilterGraph,
        source: &RgbaImageBuf,
    ) -> FilterResult<RgbaImageBuf> {
        let ctx = FilterContext::new(source.clone());
        let (out, _) = self.execute_with_context(graph, &ctx)?;
        Ok(out)
    }

    /// Execute `graph` with full [`FilterContext`] inputs and return both the final image and an
    /// [`ExecutionReport`].
    pub fn execute_with_context(
        &mut self,
        graph: &FilterGraph,
        ctx: &FilterContext,
    ) -> FilterResult<(RgbaImageBuf, ExecutionReport)> {
        let order = graph.topological_order()?;
        let output_idx = graph
            .output_node()
            .map(|id| id.0)
            .unwrap_or_else(|| *order.last().unwrap_or(&0));
        let width = ctx.source_graphic.width;
        let height = ctx.source_graphic.height;
        let original_alpha_mode = ctx.source_graphic.alpha_mode;

        validate_filter_dimensions(width, height)?;

        // Compute exact consumer reference counts for every reachable node so buffers can be
        // immediately returned to the pool once their last consumer finishes.
        let mut ref_counts = vec![0usize; graph.len()];
        let mut tmp_inputs = Vec::new();
        for &node_idx in &order {
            tmp_inputs.clear();
            graph.nodes[node_idx]
                .primitive
                .collect_inputs(&mut tmp_inputs);
            for inp in &tmp_inputs {
                if let FilterInput::Node(dep) = *inp {
                    ref_counts[dep] += 1;
                }
            }
        }
        // Keep the designated output node alive until the end.
        ref_counts[output_idx] += 1;

        // Pre-prepare lazily-allocated builtin buffers only if referenced.
        let source_premul = ctx.source_graphic.to_premultiplied();
        let mut source_alpha: Option<RgbaImageBuf> = None;
        let mut bg_premul: Option<RgbaImageBuf> = None;
        let mut bg_alpha: Option<RgbaImageBuf> = None;
        let mut fill_premul: Option<RgbaImageBuf> = None;
        let mut stroke_premul: Option<RgbaImageBuf> = None;
        let transparent_fallback = RgbaImageBuf::new_premultiplied(width, height)?;

        let mut results: Vec<Option<RgbaImageBuf>> = vec![None; graph.len()];

        for &node_idx in &order {
            let node = &graph.nodes[node_idx];

            // Lazily materialize builtin inputs referenced by this node.
            tmp_inputs.clear();
            node.primitive.collect_inputs(&mut tmp_inputs);
            for inp in &tmp_inputs {
                match inp {
                    FilterInput::SourceAlpha if source_alpha.is_none() => {
                        source_alpha = Some(source_premul.extract_alpha_buf());
                    }
                    FilterInput::BackgroundImage if bg_premul.is_none() => {
                        if let Some(ref bg) = ctx.background_image
                            && bg.width == width
                            && bg.height == height
                        {
                            bg_premul = Some(bg.to_premultiplied());
                        }
                    }
                    FilterInput::BackgroundAlpha if bg_alpha.is_none() => {
                        if bg_premul.is_none()
                            && let Some(ref bg) = ctx.background_image
                            && bg.width == width
                            && bg.height == height
                        {
                            bg_premul = Some(bg.to_premultiplied());
                        }
                        if let Some(ref bgp) = bg_premul {
                            bg_alpha = Some(bgp.extract_alpha_buf());
                        }
                    }
                    FilterInput::FillPaint if fill_premul.is_none() => {
                        if let Some(ref fp) = ctx.fill_paint
                            && fp.width == width
                            && fp.height == height
                        {
                            fill_premul = Some(fp.to_premultiplied());
                        }
                    }
                    FilterInput::StrokePaint if stroke_premul.is_none() => {
                        if let Some(ref sp) = ctx.stroke_paint
                            && sp.width == width
                            && sp.height == height
                        {
                            stroke_premul = Some(sp.to_premultiplied());
                        }
                    }
                    _ => {}
                }
            }

            let resolve = |inp: FilterInput| -> FilterResult<&RgbaImageBuf> {
                match inp {
                    FilterInput::SourceGraphic => Ok(&source_premul),
                    FilterInput::SourceAlpha => {
                        Ok(source_alpha.as_ref().unwrap_or(&transparent_fallback))
                    }
                    FilterInput::BackgroundImage => {
                        Ok(bg_premul.as_ref().unwrap_or(&transparent_fallback))
                    }
                    FilterInput::BackgroundAlpha => {
                        Ok(bg_alpha.as_ref().unwrap_or(&transparent_fallback))
                    }
                    FilterInput::FillPaint => {
                        Ok(fill_premul.as_ref().unwrap_or(&transparent_fallback))
                    }
                    FilterInput::StrokePaint => {
                        Ok(stroke_premul.as_ref().unwrap_or(&transparent_fallback))
                    }
                    FilterInput::Node(dep) => results
                        .get(dep)
                        .and_then(|opt| opt.as_ref())
                        .ok_or(FilterError::InvalidNodeId(FilterNodeId(dep))),
                }
            };

            // Evaluate the primitive into a pooled buffer so pool hit/reuse tracking captures
            // every intermediate stage cleanly.
            let mut computed = self.eval_primitive(
                &node.primitive,
                node.color_interpolation,
                width,
                height,
                &resolve,
            )?;

            // Ensure all inter-node graph edges consistently use Premultiplied alpha.
            computed.premultiply_in_place();

            // Apply optional SVG primitive subregion mask.
            if let Some(region) = node.subregion {
                computed.clear_outside_region(region);
            }

            // Copy into a pooled buffer slot if needed (or keep acquired pooled buffer).
            let pooled_out = if computed.data.len() == width as usize * height as usize * 4 {
                let mut slot = self.pool.acquire(width, height, AlphaMode::Premultiplied)?;
                slot.data.copy_from_slice(&computed.data);
                slot
            } else {
                computed
            };

            // Release any upstream intermediate node buffers whose last consumer was this node.
            for inp in &tmp_inputs {
                if let FilterInput::Node(dep) = *inp {
                    ref_counts[dep] = ref_counts[dep].saturating_sub(1);
                    if ref_counts[dep] == 0
                        && let Some(done_buf) = results[dep].take()
                    {
                        self.pool.release(done_buf);
                    }
                }
            }

            results[node_idx] = Some(pooled_out);
        }

        let mut final_buf = results[output_idx]
            .take()
            .ok_or(FilterError::InvalidNodeId(FilterNodeId(output_idx)))?;

        // Recycle any stray buffers (should be none since we ran dead-node elimination).
        for slot in &mut results {
            if let Some(buf) = slot.take() {
                self.pool.release(buf);
            }
        }

        // Convert final result back to the caller's original alpha mode.
        final_buf.convert_alpha_mode_in_place(original_alpha_mode);

        let report = ExecutionReport {
            execution_order: order,
            output_node: output_idx,
            pool_stats: self.pool.stats(),
        };

        Ok((final_buf, report))
    }

    fn eval_primitive<'a, F>(
        &self,
        primitive: &FilterPrimitive,
        color_space: ColorInterpolation,
        width: u32,
        height: u32,
        resolve: &F,
    ) -> FilterResult<RgbaImageBuf>
    where
        F: Fn(FilterInput) -> FilterResult<&'a RgbaImageBuf>,
    {
        match primitive {
            FilterPrimitive::GaussianBlur { input, params } => {
                let src = resolve(*input)?;
                Ok(gaussian_blur(src, params))
            }
            FilterPrimitive::DualKawaseBlur { input, params } => {
                let src = resolve(*input)?;
                Ok(dual_kawase_blur(src, params))
            }
            FilterPrimitive::ConvolveMatrix { input, params } => {
                let src = resolve(*input)?;
                convolve_matrix(src, params)
            }
            FilterPrimitive::UnsharpMask { input, params } => {
                let src = resolve(*input)?;
                Ok(unsharp_mask(src, params))
            }
            FilterPrimitive::Offset {
                input,
                dx,
                dy,
                edge_mode,
            } => {
                let src = resolve(*input)?;
                Ok(fe_offset(src, *dx, *dy, *edge_mode))
            }
            FilterPrimitive::DropShadow { input, params } => {
                let src = resolve(*input)?;
                Ok(fe_drop_shadow(src, params))
            }
            FilterPrimitive::InnerShadow { input, params } => {
                let src = resolve(*input)?;
                Ok(apply_inner_shadow(src, params))
            }
            FilterPrimitive::OuterGlow { input, params } => {
                let src = resolve(*input)?;
                Ok(apply_outer_glow(src, params))
            }
            FilterPrimitive::SoftEdge { input, radius } => {
                let src = resolve(*input)?;
                Ok(apply_soft_edge(src, *radius))
            }
            FilterPrimitive::ColorMatrix { input, matrix } => {
                let src = resolve(*input)?;
                Ok(apply_color_matrix(src, matrix, color_space))
            }
            FilterPrimitive::ComponentTransfer { input, params } => {
                let src = resolve(*input)?;
                Ok(apply_component_transfer_with_space(
                    src,
                    params,
                    color_space,
                ))
            }
            FilterPrimitive::Morphology { input, params } => {
                let src = resolve(*input)?;
                Ok(fe_morphology(src, params))
            }
            FilterPrimitive::DiffuseLighting { input, params } => {
                let src = resolve(*input)?;
                Ok(fe_diffuse_lighting(src, params))
            }
            FilterPrimitive::SpecularLighting { input, params } => {
                let src = resolve(*input)?;
                Ok(fe_specular_lighting(src, params))
            }
            FilterPrimitive::Blend {
                input,
                input2,
                mode,
            } => {
                let a = resolve(*input)?;
                let b = resolve(*input2)?;
                fe_blend(a, b, *mode)
            }
            FilterPrimitive::Composite { input, input2, op } => {
                let a = resolve(*input)?;
                let b = resolve(*input2)?;
                fe_composite(a, b, *op)
            }
            FilterPrimitive::Merge { inputs } => {
                if inputs.is_empty() {
                    return RgbaImageBuf::new_premultiplied(width, height);
                }
                let mut refs = Vec::with_capacity(inputs.len());
                for &inp in inputs {
                    refs.push(resolve(inp)?);
                }
                fe_merge(&refs)
            }
            FilterPrimitive::Flood { color, opacity } => {
                let a = clamp_u8_unit((f32::from(color[3]) / 255.0) * opacity.clamp(0.0, 1.0));
                RgbaImageBuf::from_solid_premul(width, height, [color[0], color[1], color[2], a])
            }
            FilterPrimitive::Turbulence { params } => fe_turbulence(width, height, params),
            FilterPrimitive::GrainNoise { params } => generate_grain_texture(width, height, params),
            FilterPrimitive::DisplacementMap { input, map, params } => {
                let src = resolve(*input)?;
                let disp_map = resolve(*map)?;
                fe_displacement_map(src, disp_map, params)
            }
            FilterPrimitive::Tile { input, params } => {
                let src = resolve(*input)?;
                fe_tile(src, width, height, params)
            }
        }
    }
}

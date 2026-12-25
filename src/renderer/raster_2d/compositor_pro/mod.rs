//! 16-Bit Linear-Light HDR Software Compositor, Blue-Noise/TPDF Ditherer, EWA Homography
//! Image Warper, and Tight-Bounds Backdrop-Filter Isolation Layer Engine.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! # Architecture
//! - [`LinearSurface16`]: Premultiplied RGBA16 (`u16` per channel, `0..=65535`) linear-light
//!   surface eliminating 8-bit banding on smooth gradients, soft shadows, and multi-pass alpha
//!   compositing, with seamless interoperability with [`crate::paint::raster_pro::RgbaImage`],
//!   [`crate::renderer::raster_2d::filters_pro::RgbaImageBuf`], and
//!   [`crate::renderer::raster_2d::SoftwareRasterizer`].
//! - [`linear_blend16`]: Exact 16-bit integer Q16 fixed-point Porter-Duff (13 operators), all
//!   16 W3C Compositing & Blending Level 1 blend modes (12 separable + 4 non-separable HSL),
//!   65536-entry/4096-entry sRGB ↔ Linear16 LUTs, and exact [`MaskMode::Alpha`] /
//!   [`MaskMode::Luminance`] soft-mask compositing.
//! - [`dither_quantize`]: Banding-free Linear16 → sRGB8 dithering (TPDF noise, deterministic
//!   64×64 Void-and-Cluster Blue-Noise mask, Bayer ordered, serpentine Floyd-Steinberg,
//!   Atkinson, Stucki, and Jarvis-Judice-Ninke error diffusion) plus Xiaolin Wu and perceptual
//!   CIE Lab Median-Cut 256-color palette quantization with CIE DE2000 distance.
//! - [`ewa_homography`]: Exact 3×3 projective [`Homography3x3`] solver with analytical Jacobian
//!   and Heckbert Elliptical Weighted Average (EWA) footprint evaluation using radially
//!   symmetric Jinc/Lanczos-3, Lanczos-3, Robidoux-Sharp, Mitchell-Netravali, Catmull-Rom,
//!   and Gaussian kernels, alongside fast separable bicubic and bilinear resampling.
//! - [`backdrop_layers`]: Hierarchical isolated and PDF/DrawingML knockout compositing stack
//!   with tight-bounds allocation (eliminating full-page temporary buffer overhead), reusable
//!   [`SurfacePool16`], soft-masking, and 16-bit linear-light [`BackdropFilterChain`]
//!   (frosted-glass blur, saturation, brightness, contrast, hue rotation, tint).

pub mod backdrop_layers;
pub mod dither_quantize;
pub mod ewa_homography;
pub mod linear_blend16;

#[cfg(test)]
mod tests;

use std::fmt;
use thiserror::Error;

use crate::paint::raster_pro::RgbaImage;
use crate::paint::{PaintColor, Transform2D};
use crate::renderer::raster_2d::SoftwareRasterizer;
use crate::renderer::raster_2d::compositor::{pack_premul, unpack_premul};
use crate::renderer::raster_2d::filters_pro::{AlphaMode, RgbaImageBuf};
use crate::renderer::raster_2d::spans::{AlphaMask, ScissorRect, SpanBuffer};

pub use backdrop_layers::{
    BackdropFilterChain, BackdropFilterOp, BackdropLayerStack, IsolationMode, LayerDescriptor,
    LayerStackStats, SoftMaskAttachment, SurfacePool16, apply_color_matrix_linear16,
    gaussian_blur_linear16_in_place,
};
pub use dither_quantize::{
    BlueNoiseMask64, DitherConfig, DitherMethod, IndexedImage, IndexedPalette, LabColor,
    PaletteEntry, QuantizationConfig, QuantizationReport, QuantizeMethod, delta_e76, delta_e2000,
    dither_surface_to_packed_premul, dither_surface_to_rgba_image, dither_surface_to_rgba8_premul,
    dither_surface_to_rgba8_straight, generate_blue_noise_64, global_blue_noise_64, lab_to_srgb_u8,
    linear_f32_to_lab, quantize_median_cut, quantize_surface_to_indexed, quantize_wu,
    srgb_u8_to_lab, tpdf_noise,
};
pub use ewa_homography::{
    EdgeAddressMode, EwaEllipse, EwaFilterLut, EwaKernel, Homography3x3, ProjectiveSample,
    WarpConfig, WarpFilterMode, bessel_j1, cubic_bc, jinc, resize_surface_ewa,
    resize_surface_separable_bicubic, sample_bicubic_16, sample_bilinear_16, sample_ewa_16,
    sample_nearest_16, sinc, warp_surface_forward, warp_surface_homography, warp_surface_quad,
};
pub use linear_blend16::{
    BlendMode16, CompositeMode16, LinearSrgbLuts, MaskMode, PorterDuffOp16, Q16_HALF, Q16_ONE,
    SoftMask16, apply_blend_mode_16, apply_porter_duff_16, apply_soft_mask_in_place,
    blend_channel_separable_q16, blend_nonseparable_q16, composite_pixel_16,
    composite_pixel_masked_16, composite_span_slice_16, composite_span_solid_16,
    composite_surface_16, composite_surface_offset_16, div65535, div65535_u64, f32_to_linear16,
    global_luts, inv_u16, isqrt_q16, lerp_premul_16, linear16_premul_to_srgb_premul_rgba8,
    linear16_premul_to_srgb_straight_rgba8, linear16_to_f32, linear16_to_srgb_f32,
    linear16_to_srgb_u8, linear16_to_srgb16_fast, modulate_premul_16, mul_norm_u16,
    premultiply_u16, saturating_add_premul_16, src_over_premul_16, srgb_f32_to_linear16,
    srgb_premul_rgba8_to_linear16_premul, srgb_straight_rgba8_to_linear16_premul,
    srgb_u8_to_linear16, srgb16_to_linear16_fast, unpremultiply_u16,
};

/// Maximum single-axis dimension permitted for a 16-bit linear surface (`16,384` px).
pub const MAX_SURFACE_DIM: u32 = 16_384;

/// Maximum total pixel count permitted for a single 16-bit linear surface (`64,000,000` px).
pub const MAX_SURFACE_PIXELS: usize = 64_000_000;

/// Maximum nesting depth permitted for the hierarchical compositing layer stack.
pub const MAX_LAYER_STACK_DEPTH: usize = 64;

/// Unified error type for `renderer::raster_2d::compositor_pro`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CompositorError {
    #[error("invalid surface dimensions {width}x{height} (max {max_pixels} pixels)")]
    InvalidDimensions {
        width: u32,
        height: u32,
        max_pixels: usize,
    },

    #[error("buffer length mismatch: expected {expected} elements, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error("dimension mismatch: expected {expected_w}x{expected_h}, got {actual_w}x{actual_h}")]
    DimensionMismatch {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },

    #[error("singular or non-invertible 3x3 homography matrix")]
    SingularHomography,

    #[error("degenerate quadrilateral cannot define a projective homography")]
    DegenerateQuad,

    #[error("layer stack underflow: attempted to pop root canvas")]
    LayerStackUnderflow,

    #[error("layer stack overflow: exceeded maximum nesting depth of {max_depth}")]
    LayerStackOverflow { max_depth: usize },

    #[error("unclosed layers remaining on stack ({depth} open)")]
    UnclosedLayers { depth: usize },

    #[error("invalid palette size {requested}: must be in 1..=256")]
    InvalidPaletteSize { requested: usize },

    #[error("invalid parameter: {0}")]
    InvalidParameter(String),
}

impl From<CompositorError> for crate::error::Hwp2xError {
    fn from(err: CompositorError) -> Self {
        Self::InvalidFormat(err.to_string())
    }
}

/// Result alias for `compositor_pro` operations.
pub type CompositorResult<T> = Result<T, CompositorError>;

/// Validate surface `(width, height)` against zero, [`MAX_SURFACE_DIM`], and [`MAX_SURFACE_PIXELS`].
pub fn validate_surface_dimensions(width: u32, height: u32) -> CompositorResult<usize> {
    if width == 0 || height == 0 || width > MAX_SURFACE_DIM || height > MAX_SURFACE_DIM {
        return Err(CompositorError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_SURFACE_PIXELS,
        });
    }
    let pixels = (width as usize).checked_mul(height as usize).ok_or(
        CompositorError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_SURFACE_PIXELS,
        },
    )?;
    if pixels > MAX_SURFACE_PIXELS {
        return Err(CompositorError::InvalidDimensions {
            width,
            height,
            max_pixels: MAX_SURFACE_PIXELS,
        });
    }
    Ok(pixels)
}

/// Premultiplied 16-bit linear-light RGBA pixel (`0..=65535` per channel).
///
/// Invariant: for valid premultiplied pixels, `r <= a`, `g <= a`, and `b <= a`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba16Premul {
    pub r: u16,
    pub g: u16,
    pub b: u16,
    pub a: u16,
}

impl Rgba16Premul {
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: u16::MAX,
    };

    pub const WHITE: Self = Self {
        r: u16::MAX,
        g: u16::MAX,
        b: u16::MAX,
        a: u16::MAX,
    };

    /// Construct a premultiplied pixel directly from linear-light `u16` components.
    #[inline(always)]
    pub const fn new(r: u16, g: u16, b: u16, a: u16) -> Self {
        Self { r, g, b, a }
    }

    /// Construct a premultiplied pixel clamping `r, g, b` to `<= a`.
    #[inline(always)]
    pub const fn new_clamped(r: u16, g: u16, b: u16, a: u16) -> Self {
        Self {
            r: if r > a { a } else { r },
            g: if g > a { a } else { g },
            b: if b > a { a } else { b },
            a,
        }
    }

    /// Construct an opaque linear-light pixel (`a = 65535`).
    #[inline(always)]
    pub const fn opaque(r: u16, g: u16, b: u16) -> Self {
        Self {
            r,
            g,
            b,
            a: u16::MAX,
        }
    }

    /// Construct from a straight 16-bit linear pixel by premultiplying RGB by alpha.
    #[inline(always)]
    pub const fn from_straight(straight: Rgba16Straight) -> Self {
        premultiply_u16(straight)
    }

    /// Convert to straight (unpremultiplied) 16-bit linear RGBA.
    #[inline(always)]
    pub const fn to_straight(self) -> Rgba16Straight {
        unpremultiply_u16(self)
    }

    /// Decode an sRGB straight [`PaintColor`] into linear-light premultiplied RGBA16.
    #[inline]
    pub fn from_paint_color(c: PaintColor) -> Self {
        srgb_straight_rgba8_to_linear16_premul([c.r, c.g, c.b, c.a])
    }

    /// Decode a straight sRGB8 `[r, g, b, a]` tuple into linear-light premultiplied RGBA16.
    #[inline]
    pub fn from_srgb_straight_u8(rgba: [u8; 4]) -> Self {
        srgb_straight_rgba8_to_linear16_premul(rgba)
    }

    /// Decode a premultiplied sRGB8 `[r, g, b, a]` tuple into linear-light premultiplied RGBA16.
    #[inline]
    pub fn from_srgb_premul_u8(rgba: [u8; 4]) -> Self {
        srgb_premul_rgba8_to_linear16_premul(rgba)
    }

    /// Encode this linear-light premultiplied pixel to straight sRGB8 `[r, g, b, a]`.
    #[inline]
    pub fn to_srgb_straight_u8(self) -> [u8; 4] {
        linear16_premul_to_srgb_straight_rgba8(self)
    }

    /// Encode this linear-light premultiplied pixel to premultiplied sRGB8 `[r, g, b, a]`.
    #[inline]
    pub fn to_srgb_premul_u8(self) -> [u8; 4] {
        linear16_premul_to_srgb_premul_rgba8(self)
    }

    /// Construct from normalized linear-light `[r, g, b, a]` floats in `[0.0, 1.0]` (straight).
    #[inline]
    pub fn from_linear_straight_f32(rgba: [f32; 4]) -> Self {
        let a = f32_to_linear16(rgba[3]);
        if a == 0 {
            return Self::TRANSPARENT;
        }
        let straight = Rgba16Straight {
            r: f32_to_linear16(rgba[0]),
            g: f32_to_linear16(rgba[1]),
            b: f32_to_linear16(rgba[2]),
            a,
        };
        premultiply_u16(straight)
    }

    /// Construct from normalized linear-light premultiplied `[r, g, b, a]` floats in `[0.0, 1.0]`.
    #[inline]
    pub fn from_linear_premul_f32(rgba: [f32; 4]) -> Self {
        let a = f32_to_linear16(rgba[3]);
        Self::new_clamped(
            f32_to_linear16(rgba[0]),
            f32_to_linear16(rgba[1]),
            f32_to_linear16(rgba[2]),
            a,
        )
    }

    /// Convert to normalized linear-light premultiplied `[r, g, b, a]` floats in `[0.0, 1.0]`.
    #[inline]
    pub fn to_linear_premul_f32(self) -> [f32; 4] {
        [
            linear16_to_f32(self.r),
            linear16_to_f32(self.g),
            linear16_to_f32(self.b),
            linear16_to_f32(self.a),
        ]
    }

    /// Return `[r, g, b, a]` array representation.
    #[inline(always)]
    pub const fn to_array(self) -> [u16; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Construct from `[r, g, b, a]` array representation.
    #[inline(always)]
    pub const fn from_array(v: [u16; 4]) -> Self {
        Self {
            r: v[0],
            g: v[1],
            b: v[2],
            a: v[3],
        }
    }

    /// Scale all 4 channels by a normalized `u16` factor (`0..=65535`).
    #[inline(always)]
    pub const fn modulate(self, factor: u16) -> Self {
        modulate_premul_16(self, factor)
    }

    /// True if completely transparent (`a == 0`).
    #[inline(always)]
    pub const fn is_transparent(self) -> bool {
        self.a == 0
    }

    /// True if completely opaque (`a == 65535`).
    #[inline(always)]
    pub const fn is_opaque(self) -> bool {
        self.a == u16::MAX
    }

    /// True if the premultiplied invariant `r <= a && g <= a && b <= a` holds.
    #[inline(always)]
    pub const fn is_valid_premul(self) -> bool {
        self.r <= self.a && self.g <= self.a && self.b <= self.a
    }

    /// Rec. 709 linear-light luminance in `0..=65535` (premultiplied by alpha).
    #[inline(always)]
    pub const fn linear_luminance(self) -> u16 {
        // 0.2126 * 65536 = 13933, 0.7152 * 65536 = 46871, 0.0722 * 65536 = 4732 (sum = 65536)
        let l = (self.r as u64 * 13_933 + self.g as u64 * 46_871 + self.b as u64 * 4_732 + 32_768)
            >> 16;
        if l > 65_535 { 65_535 } else { l as u16 }
    }
}

/// Straight (non-premultiplied) 16-bit linear-light RGBA pixel (`0..=65535` per channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rgba16Straight {
    pub r: u16,
    pub g: u16,
    pub b: u16,
    pub a: u16,
}

impl Rgba16Straight {
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };

    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: u16::MAX,
    };

    pub const WHITE: Self = Self {
        r: u16::MAX,
        g: u16::MAX,
        b: u16::MAX,
        a: u16::MAX,
    };

    #[inline(always)]
    pub const fn new(r: u16, g: u16, b: u16, a: u16) -> Self {
        Self { r, g, b, a }
    }

    #[inline(always)]
    pub const fn opaque(r: u16, g: u16, b: u16) -> Self {
        Self {
            r,
            g,
            b,
            a: u16::MAX,
        }
    }

    #[inline(always)]
    pub const fn to_premul(self) -> Rgba16Premul {
        premultiply_u16(self)
    }

    /// Decode an sRGB8 straight pixel `[r, g, b, a]` to linear-light straight RGBA16.
    #[inline]
    pub fn from_srgb_u8(rgba: [u8; 4]) -> Self {
        let a16 = u16::from(rgba[3]) * 257;
        Self {
            r: srgb_u8_to_linear16(rgba[0]),
            g: srgb_u8_to_linear16(rgba[1]),
            b: srgb_u8_to_linear16(rgba[2]),
            a: a16,
        }
    }

    /// Encode this straight linear-light RGBA16 pixel to straight sRGB8 `[r, g, b, a]`.
    #[inline]
    pub fn to_srgb_u8(self) -> [u8; 4] {
        [
            linear16_to_srgb_u8(self.r),
            linear16_to_srgb_u8(self.g),
            linear16_to_srgb_u8(self.b),
            ((u32::from(self.a) * 255 + 32_768) / 65_535) as u8,
        ]
    }

    /// Rec. 709 linear-light luminance in `0..=65535` (ignoring alpha).
    #[inline(always)]
    pub const fn linear_luminance(self) -> u16 {
        let l = (self.r as u64 * 13_933 + self.g as u64 * 46_871 + self.b as u64 * 4_732 + 32_768)
            >> 16;
        if l > 65_535 { 65_535 } else { l as u16 }
    }
}

/// Summary statistics computed over a [`LinearSurface16`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceStats {
    pub width: u32,
    pub height: u32,
    pub pixel_count: usize,
    pub mean_linear_rgba: [f64; 4],
    pub min_linear_luma: u16,
    pub max_linear_luma: u16,
    pub unique_luma_levels: usize,
    pub non_transparent_pixels: usize,
}

/// A 16-bit-per-channel premultiplied linear-light RGBA software surface.
///
/// Storing linear-light `u16` values (65,536 discrete steps per channel vs 256 in 8-bit)
/// completely eliminates gamma-space dark-fringing artifacts and 8-bit quantization banding
/// during smooth gradient rendering, multi-pass shadow blurring, EWA projective resampling,
/// and stacked alpha compositing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinearSurface16 {
    width: u32,
    height: u32,
    pixels: Vec<Rgba16Premul>,
}

impl LinearSurface16 {
    /// Allocate a transparent `(0, 0, 0, 0)` 16-bit linear-light surface of size `width × height`.
    pub fn new(width: u32, height: u32) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: vec![Rgba16Premul::TRANSPARENT; count],
        })
    }

    /// Allocate a 16-bit linear-light surface filled with a uniform premultiplied pixel.
    pub fn from_solid(width: u32, height: u32, color: Rgba16Premul) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: vec![color; count],
        })
    }

    /// Allocate a 16-bit linear-light surface filled with an sRGB [`PaintColor`].
    pub fn from_paint_color(width: u32, height: u32, color: PaintColor) -> CompositorResult<Self> {
        Self::from_solid(width, height, Rgba16Premul::from_paint_color(color))
    }

    /// Construct from an existing pixel vector, validating dimensions and exact length.
    pub fn from_pixels(
        width: u32,
        height: u32,
        pixels: Vec<Rgba16Premul>,
    ) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        if pixels.len() != count {
            return Err(CompositorError::BufferLengthMismatch {
                expected: count,
                actual: pixels.len(),
            });
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Decode a straight-alpha sRGB8 byte slice (`width * height * 4`) into linear-light RGBA16.
    pub fn from_srgb_straight_u8(width: u32, height: u32, rgba: &[u8]) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        let expected_bytes = count * 4;
        if rgba.len() != expected_bytes {
            return Err(CompositorError::BufferLengthMismatch {
                expected: expected_bytes,
                actual: rgba.len(),
            });
        }
        let mut pixels = Vec::with_capacity(count);
        for &chunk in rgba.as_chunks::<4>().0 {
            pixels.push(srgb_straight_rgba8_to_linear16_premul(chunk));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Decode a premultiplied sRGB8 byte slice (`width * height * 4`) into linear-light RGBA16.
    pub fn from_srgb_premul_u8(width: u32, height: u32, rgba: &[u8]) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        let expected_bytes = count * 4;
        if rgba.len() != expected_bytes {
            return Err(CompositorError::BufferLengthMismatch {
                expected: expected_bytes,
                actual: rgba.len(),
            });
        }
        let mut pixels = Vec::with_capacity(count);
        for &chunk in rgba.as_chunks::<4>().0 {
            pixels.push(srgb_premul_rgba8_to_linear16_premul(chunk));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Import from a straight-alpha [`crate::paint::raster_pro::RgbaImage`].
    pub fn from_rgba_image(img: &RgbaImage) -> CompositorResult<Self> {
        Self::from_srgb_straight_u8(img.width, img.height, &img.data)
    }

    /// Import from an [`RgbaImageBuf`] honoring its [`AlphaMode`].
    pub fn from_rgba_image_buf(buf: &RgbaImageBuf) -> CompositorResult<Self> {
        match buf.alpha_mode {
            AlphaMode::Straight => Self::from_srgb_straight_u8(buf.width, buf.height, &buf.data),
            AlphaMode::Premultiplied => Self::from_srgb_premul_u8(buf.width, buf.height, &buf.data),
        }
    }

    /// Import from bit-packed premultiplied `u32` pixels (`0xAABBGGRR`) of [`SoftwareRasterizer`].
    pub fn from_packed_premul(width: u32, height: u32, packed: &[u32]) -> CompositorResult<Self> {
        let count = validate_surface_dimensions(width, height)?;
        if packed.len() != count {
            return Err(CompositorError::BufferLengthMismatch {
                expected: count,
                actual: packed.len(),
            });
        }
        let mut pixels = Vec::with_capacity(count);
        for &p in packed {
            let (r, g, b, a) = unpack_premul(p);
            pixels.push(srgb_premul_rgba8_to_linear16_premul([r, g, b, a]));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Import directly from a [`SoftwareRasterizer`] canvas.
    pub fn from_software_rasterizer(raster: &SoftwareRasterizer) -> CompositorResult<Self> {
        Self::from_packed_premul(raster.width(), raster.height(), raster.pixels_premul())
    }

    /// Export directly to straight sRGB8 bytes without dithering (fast LUT rounding).
    pub fn to_srgb_straight_u8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &px in &self.pixels {
            out.extend_from_slice(&linear16_premul_to_srgb_straight_rgba8(px));
        }
        out
    }

    /// Export directly to premultiplied sRGB8 bytes without dithering (fast LUT rounding).
    pub fn to_srgb_premul_u8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &px in &self.pixels {
            out.extend_from_slice(&linear16_premul_to_srgb_premul_rgba8(px));
        }
        out
    }

    /// Export to straight sRGB8 [`RgbaImage`] without dithering.
    pub fn to_rgba_image(&self) -> RgbaImage {
        RgbaImage {
            width: self.width,
            height: self.height,
            data: self.to_srgb_straight_u8(),
        }
    }

    /// Export to straight sRGB8 [`RgbaImage`] using the supplied [`DitherConfig`].
    pub fn to_rgba_image_dithered(&self, config: &DitherConfig) -> RgbaImage {
        dither_surface_to_rgba_image(self, config)
    }

    /// Export to an [`RgbaImageBuf`] in the requested [`AlphaMode`] without dithering.
    pub fn to_rgba_image_buf(&self, alpha_mode: AlphaMode) -> RgbaImageBuf {
        let data = match alpha_mode {
            AlphaMode::Straight => self.to_srgb_straight_u8(),
            AlphaMode::Premultiplied => self.to_srgb_premul_u8(),
        };
        RgbaImageBuf {
            width: self.width,
            height: self.height,
            data,
            alpha_mode,
        }
    }

    /// Export to an [`RgbaImageBuf`] using the supplied [`DitherConfig`].
    pub fn to_rgba_image_buf_dithered(
        &self,
        alpha_mode: AlphaMode,
        config: &DitherConfig,
    ) -> RgbaImageBuf {
        let data = match alpha_mode {
            AlphaMode::Straight => dither_surface_to_rgba8_straight(self, config),
            AlphaMode::Premultiplied => dither_surface_to_rgba8_premul(self, config),
        };
        RgbaImageBuf {
            width: self.width,
            height: self.height,
            data,
            alpha_mode,
        }
    }

    /// Export to bit-packed premultiplied `u32` pixels (`0xAABBGGRR`) matching [`SoftwareRasterizer`].
    pub fn to_packed_premul(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.pixels.len());
        for &px in &self.pixels {
            let [r, g, b, a] = linear16_premul_to_srgb_premul_rgba8(px);
            out.push(pack_premul(r, g, b, a));
        }
        out
    }

    /// Export to bit-packed premultiplied `u32` pixels using [`DitherConfig`].
    pub fn to_packed_premul_dithered(&self, config: &DitherConfig) -> Vec<u32> {
        dither_surface_to_packed_premul(self, config)
    }

    /// Surface width in pixels.
    #[inline(always)]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Surface height in pixels.
    #[inline(always)]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Total number of pixels (`width * height`).
    #[inline(always)]
    pub fn pixel_count(&self) -> usize {
        self.pixels.len()
    }

    /// Heap byte size of the pixel storage (`width * height * 8` bytes).
    #[inline(always)]
    pub fn byte_len(&self) -> usize {
        self.pixels.len() * std::mem::size_of::<Rgba16Premul>()
    }

    /// Full scissor rectangle covering `[0, 0, width, height]`.
    #[inline(always)]
    pub const fn full_bounds(&self) -> ScissorRect {
        ScissorRect::full(self.width, self.height)
    }

    /// Immutable access to the row-major premultiplied linear-light pixel slice.
    #[inline(always)]
    pub fn pixels(&self) -> &[Rgba16Premul] {
        &self.pixels
    }

    /// Mutable access to the row-major premultiplied linear-light pixel slice.
    #[inline(always)]
    pub fn pixels_mut(&mut self) -> &mut [Rgba16Premul] {
        &mut self.pixels
    }

    /// Immutable scanline slice for row `y`.
    #[inline]
    pub fn row(&self, y: u32) -> &[Rgba16Premul] {
        let w = self.width as usize;
        let start = y as usize * w;
        &self.pixels[start..start + w]
    }

    /// Mutable scanline slice for row `y`.
    #[inline]
    pub fn row_mut(&mut self, y: u32) -> &mut [Rgba16Premul] {
        let w = self.width as usize;
        let start = y as usize * w;
        &mut self.pixels[start..start + w]
    }

    /// Read a pixel at `(x, y)` or `None` if out of bounds.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> Option<Rgba16Premul> {
        if x >= self.width || y >= self.height {
            return None;
        }
        Some(self.pixels[y as usize * self.width as usize + x as usize])
    }

    /// Read a pixel at `(x, y)` returning `Rgba16Premul::TRANSPARENT` if out of bounds.
    #[inline]
    pub fn pixel_or_transparent(&self, x: u32, y: u32) -> Rgba16Premul {
        self.pixel(x, y).unwrap_or(Rgba16Premul::TRANSPARENT)
    }

    /// Write a pixel at `(x, y)` if in bounds.
    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, px: Rgba16Premul) {
        if x < self.width && y < self.height {
            let idx = y as usize * self.width as usize + x as usize;
            self.pixels[idx] = px;
        }
    }

    /// Clear the entire surface to transparent black `(0, 0, 0, 0)`.
    pub fn clear(&mut self) {
        self.pixels.fill(Rgba16Premul::TRANSPARENT);
    }

    /// Fill the entire surface with `color`.
    pub fn fill(&mut self, color: Rgba16Premul) {
        self.pixels.fill(color);
    }

    /// Fill the entire surface with an sRGB [`PaintColor`].
    pub fn fill_paint_color(&mut self, color: PaintColor) {
        self.fill(Rgba16Premul::from_paint_color(color));
    }

    /// Composite a solid-color rectangle `[rect]` onto this surface using `mode`.
    pub fn fill_rect_blended(
        &mut self,
        rect: ScissorRect,
        color: Rgba16Premul,
        mode: CompositeMode16,
    ) {
        let clip = rect.intersect(&self.full_bounds());
        if clip.is_empty() {
            return;
        }
        let w = self.width as usize;
        for y in clip.y..clip.bottom() {
            let row_start = y as usize * w;
            let row = &mut self.pixels[row_start..row_start + w];
            composite_span_solid_16(row, clip.x, clip.width, color, u16::MAX, mode, None);
        }
    }

    /// Fill a rectangle with a smooth 16-bit linear-light horizontal/angled linear gradient
    /// interpolated directly in linear-light space with zero 8-bit quantization.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_linear_gradient(
        &mut self,
        rect: ScissorRect,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        start_color: Rgba16Premul,
        end_color: Rgba16Premul,
        mode: CompositeMode16,
    ) {
        let clip = rect.intersect(&self.full_bounds());
        if clip.is_empty() {
            return;
        }
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx * dx + dy * dy;
        let s = start_color.to_linear_premul_f32();
        let e = end_color.to_linear_premul_f32();

        let w = self.width as usize;
        for y in clip.y..clip.bottom() {
            let py = f64::from(y) + 0.5;
            let row_start = y as usize * w;
            let row = &mut self.pixels[row_start..row_start + w];
            for x in clip.x..clip.right() {
                let px = f64::from(x) + 0.5;
                let t = if len_sq <= 1e-12 {
                    0.0_f32
                } else {
                    (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0) as f32
                };
                let inv_t = 1.0 - t;
                let src = Rgba16Premul::from_linear_premul_f32([
                    s[0] * inv_t + e[0] * t,
                    s[1] * inv_t + e[1] * t,
                    s[2] * inv_t + e[2] * t,
                    s[3] * inv_t + e[3] * t,
                ]);
                let xi = x as usize;
                row[xi] = composite_pixel_16(src, row[xi], u16::MAX, mode);
            }
        }
    }

    /// Fill a rectangle with a smooth 16-bit linear-light radial gradient.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_radial_gradient(
        &mut self,
        rect: ScissorRect,
        cx: f64,
        cy: f64,
        radius: f64,
        inner_color: Rgba16Premul,
        outer_color: Rgba16Premul,
        mode: CompositeMode16,
    ) {
        let clip = rect.intersect(&self.full_bounds());
        if clip.is_empty() {
            return;
        }
        let inv_r = if radius > 1e-9 { 1.0 / radius } else { 0.0 };
        let s = inner_color.to_linear_premul_f32();
        let e = outer_color.to_linear_premul_f32();
        let w = self.width as usize;

        for y in clip.y..clip.bottom() {
            let dy = f64::from(y) + 0.5 - cy;
            let row_start = y as usize * w;
            let row = &mut self.pixels[row_start..row_start + w];
            for x in clip.x..clip.right() {
                let dx = f64::from(x) + 0.5 - cx;
                let t = if inv_r == 0.0 {
                    1.0_f32
                } else {
                    ((dx * dx + dy * dy).sqrt() * inv_r).clamp(0.0, 1.0) as f32
                };
                let inv_t = 1.0 - t;
                let src = Rgba16Premul::from_linear_premul_f32([
                    s[0] * inv_t + e[0] * t,
                    s[1] * inv_t + e[1] * t,
                    s[2] * inv_t + e[2] * t,
                    s[3] * inv_t + e[3] * t,
                ]);
                let xi = x as usize;
                row[xi] = composite_pixel_16(src, row[xi], u16::MAX, mode);
            }
        }
    }

    /// Composite a [`SpanBuffer`] with a solid 16-bit linear color, honoring scissor and optional soft mask.
    pub fn fill_spans_solid(
        &mut self,
        spans: &SpanBuffer,
        color: Rgba16Premul,
        mode: CompositeMode16,
        scissor: ScissorRect,
        mask: Option<&SoftMask16>,
    ) {
        let clip = scissor.intersect(&self.full_bounds());
        if clip.is_empty() || spans.is_empty() {
            return;
        }
        let w = self.width as usize;
        for y in clip.y..clip.bottom() {
            let row_spans = spans.row_spans(y);
            if row_spans.is_empty() {
                continue;
            }
            let row_start = y as usize * w;
            let dst_row = &mut self.pixels[row_start..row_start + w];
            let mask_row = mask.and_then(|m| m.row(y));
            for span in row_spans {
                let Some((cx, clen)) = clip.clip_horizontal(span.x, span.len) else {
                    continue;
                };
                let cov16 = u16::from(span.coverage) * 257;
                composite_span_solid_16(dst_row, cx, clen, color, cov16, mode, mask_row);
            }
        }
    }

    /// Extract a cropped subregion `region` into a newly allocated [`LinearSurface16`].
    /// Out-of-bounds pixels are filled with transparent black (or clamped if `clamp_edge` is true).
    pub fn extract_subregion(
        &self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        clamp_edge: bool,
    ) -> CompositorResult<Self> {
        let mut out = Self::new(width, height)?;
        let src_w = self.width as i32;
        let src_h = self.height as i32;

        for y in 0..height {
            let sy = origin_y + y as i32;
            let resolved_y = if sy >= 0 && sy < src_h {
                Some(sy as u32)
            } else if clamp_edge {
                Some(sy.clamp(0, src_h - 1) as u32)
            } else {
                None
            };
            let Some(ry) = resolved_y else {
                continue;
            };
            let src_row = self.row(ry);
            let dst_row = out.row_mut(y);

            // Fast contiguous copy path when the entire row lies inside source bounds.
            if origin_x >= 0 && (origin_x as i64 + i64::from(width)) <= i64::from(self.width) {
                let sx0 = origin_x as usize;
                dst_row.copy_from_slice(&src_row[sx0..sx0 + width as usize]);
            } else {
                for (x, slot) in dst_row.iter_mut().enumerate() {
                    let sx = origin_x + x as i32;
                    if sx >= 0 && sx < src_w {
                        *slot = src_row[sx as usize];
                    } else if clamp_edge {
                        *slot = src_row[sx.clamp(0, src_w - 1) as usize];
                    }
                }
            }
        }
        Ok(out)
    }

    /// Copy pixels from `src` directly onto `self` at `(dst_x, dst_y)` overwriting destination pixels.
    pub fn copy_from_offset(&mut self, src: &Self, dst_x: i32, dst_y: i32) {
        let dst_w = self.width as i64;
        let dst_h = self.height as i64;
        let src_w = src.width as i64;
        let src_h = src.height as i64;

        let x0 = i64::from(dst_x).max(0);
        let y0 = i64::from(dst_y).max(0);
        let x1 = (i64::from(dst_x) + src_w).min(dst_w);
        let y1 = (i64::from(dst_y) + src_h).min(dst_h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let copy_w = (x1 - x0) as usize;
        let src_x0 = (x0 - i64::from(dst_x)) as usize;
        let dst_x0 = x0 as usize;

        for dy in y0..y1 {
            let sy = (dy - i64::from(dst_y)) as u32;
            let src_row = src.row(sy);
            let dst_row = self.row_mut(dy as u32);
            dst_row[dst_x0..dst_x0 + copy_w].copy_from_slice(&src_row[src_x0..src_x0 + copy_w]);
        }
    }

    /// Resize the internal buffer in-place for reuse in a surface pool, clearing contents.
    pub(crate) fn reinit_for_pool(&mut self, width: u32, height: u32) -> CompositorResult<()> {
        let count = validate_surface_dimensions(width, height)?;
        self.width = width;
        self.height = height;
        self.pixels.clear();
        self.pixels.resize(count, Rgba16Premul::TRANSPARENT);
        Ok(())
    }

    /// Compute statistical metrics (mean linear channels, luminance range, distinct luma levels).
    pub fn compute_stats(&self) -> SurfaceStats {
        let mut sum_r = 0.0_f64;
        let mut sum_g = 0.0_f64;
        let mut sum_b = 0.0_f64;
        let mut sum_a = 0.0_f64;
        let mut min_l = u16::MAX;
        let mut max_l = 0_u16;
        let mut non_transparent = 0_usize;
        let mut seen_luma = vec![false; 65_536];

        let inv = 1.0 / 65_535.0;
        for &px in &self.pixels {
            sum_r += f64::from(px.r) * inv;
            sum_g += f64::from(px.g) * inv;
            sum_b += f64::from(px.b) * inv;
            sum_a += f64::from(px.a) * inv;
            if px.a > 0 {
                non_transparent += 1;
            }
            let l = px.linear_luminance();
            if l < min_l {
                min_l = l;
            }
            if l > max_l {
                max_l = l;
            }
            seen_luma[usize::from(l)] = true;
        }
        let n = self.pixels.len().max(1) as f64;
        let unique_luma_levels = seen_luma.iter().filter(|&&b| b).count();
        SurfaceStats {
            width: self.width,
            height: self.height,
            pixel_count: self.pixels.len(),
            mean_linear_rgba: [sum_r / n, sum_g / n, sum_b / n, sum_a / n],
            min_linear_luma: if self.pixels.is_empty() { 0 } else { min_l },
            max_linear_luma: max_l,
            unique_luma_levels,
            non_transparent_pixels: non_transparent,
        }
    }

    /// Compute normalized root-mean-square error (`[0.0, 1.0]`) against another same-sized surface.
    pub fn rmse_vs(&self, other: &Self) -> CompositorResult<f64> {
        if self.width != other.width || self.height != other.height {
            return Err(CompositorError::DimensionMismatch {
                expected_w: self.width,
                expected_h: self.height,
                actual_w: other.width,
                actual_h: other.height,
            });
        }
        let inv = 1.0 / 65_535.0;
        let mut sum_sq = 0.0_f64;
        for (a, b) in self.pixels.iter().zip(other.pixels.iter()) {
            let dr = (f64::from(a.r) - f64::from(b.r)) * inv;
            let dg = (f64::from(a.g) - f64::from(b.g)) * inv;
            let db = (f64::from(a.b) - f64::from(b.b)) * inv;
            let da = (f64::from(a.a) - f64::from(b.a)) * inv;
            sum_sq += dr * dr + dg * dg + db * db + da * da;
        }
        let denom = (self.pixels.len() * 4).max(1) as f64;
        Ok((sum_sq / denom).sqrt())
    }
}

/// High-level quality presets for [`CompositorProConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum QualityPreset {
    /// Fast bilinear resampling and Bayer ordered dithering.
    Draft,
    /// Robidoux-Sharp EWA resampling and TPDF noise dithering.
    #[default]
    Balanced,
    /// Jinc/Lanczos-3 EWA resampling with anti-ringing and 64×64 Blue-Noise dithering.
    PrintQuality,
    /// Maximum precision Jinc/Lanczos-3 EWA with high anisotropy and Blue-Noise dithering.
    Archival16,
}

/// Configuration for [`CompositorProEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct CompositorProConfig {
    /// Default dithering configuration when exporting 16-bit linear surfaces to sRGB8.
    pub dither: DitherConfig,
    /// Default EWA/resampling configuration for warped/scaled image layers.
    pub warp: WarpConfig,
    /// Maximum number of reusable tight-bounds surfaces retained in [`SurfacePool16`].
    pub pool_capacity: usize,
    /// Default soft-mask interpretation (`Alpha` or `Luminance`).
    pub default_mask_mode: MaskMode,
    /// Default maximum layer stack nesting depth (clamped to [`MAX_LAYER_STACK_DEPTH`]).
    pub max_layer_depth: usize,
}

impl Default for CompositorProConfig {
    fn default() -> Self {
        Self::from_preset(QualityPreset::Balanced)
    }
}

impl CompositorProConfig {
    /// Build a configuration from a [`QualityPreset`].
    pub fn from_preset(preset: QualityPreset) -> Self {
        match preset {
            QualityPreset::Draft => Self {
                dither: DitherConfig {
                    method: DitherMethod::OrderedBayer4x4,
                    ..DitherConfig::default()
                },
                warp: WarpConfig {
                    filter: WarpFilterMode::Bilinear,
                    max_anisotropy: 4.0,
                    anti_ringing: false,
                    ..WarpConfig::default()
                },
                pool_capacity: 8,
                default_mask_mode: MaskMode::Alpha,
                max_layer_depth: MAX_LAYER_STACK_DEPTH,
            },
            QualityPreset::Balanced => Self {
                dither: DitherConfig {
                    method: DitherMethod::Tpdf,
                    ..DitherConfig::default()
                },
                warp: WarpConfig {
                    filter: WarpFilterMode::Ewa(EwaKernel::RobidouxSharp),
                    max_anisotropy: 12.0,
                    anti_ringing: true,
                    ..WarpConfig::default()
                },
                pool_capacity: 16,
                default_mask_mode: MaskMode::Alpha,
                max_layer_depth: MAX_LAYER_STACK_DEPTH,
            },
            QualityPreset::PrintQuality => Self {
                dither: DitherConfig {
                    method: DitherMethod::BlueNoise64,
                    ..DitherConfig::default()
                },
                warp: WarpConfig {
                    filter: WarpFilterMode::Ewa(EwaKernel::JincLanczos3),
                    max_anisotropy: 16.0,
                    anti_ringing: true,
                    ..WarpConfig::default()
                },
                pool_capacity: 24,
                default_mask_mode: MaskMode::Alpha,
                max_layer_depth: MAX_LAYER_STACK_DEPTH,
            },
            QualityPreset::Archival16 => Self {
                dither: DitherConfig {
                    method: DitherMethod::BlueNoise64,
                    decorrelate_channels: true,
                    ..DitherConfig::default()
                },
                warp: WarpConfig {
                    filter: WarpFilterMode::Ewa(EwaKernel::JincLanczos3),
                    max_anisotropy: 24.0,
                    anti_ringing: true,
                    ..WarpConfig::default()
                },
                pool_capacity: 32,
                default_mask_mode: MaskMode::Alpha,
                max_layer_depth: MAX_LAYER_STACK_DEPTH,
            },
        }
    }
}

/// Declarative compositing layer specification for [`CompositorProEngine::composite_layer_spec`].
#[derive(Debug, Clone)]
pub struct CompositorLayer {
    /// Human-readable diagnostic name.
    pub name: Option<String>,
    /// Target tight bounds in root canvas coordinates.
    pub bounds: ScissorRect,
    /// Group opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Compositing operator (Porter-Duff or W3C blend mode).
    pub composite_mode: CompositeMode16,
    /// Isolation/knockout grouping semantics.
    pub isolation: IsolationMode,
    /// Optional backdrop filter applied to the underlying canvas behind this layer.
    pub backdrop_filter: Option<BackdropFilterChain>,
    /// Optional soft mask modulating the layer's output alpha.
    pub soft_mask: Option<SoftMaskAttachment>,
    /// Optional 8-bit clip mask intersecting the layer's output.
    pub clip_mask: Option<AlphaMask>,
    /// Optional 2D affine transform or full 3×3 projective homography applied to layer content.
    pub homography: Option<Homography3x3>,
    /// Whether the layer is visible (invisible layers are skipped in O(1)).
    pub visible: bool,
}

impl CompositorLayer {
    /// Create a default isolated layer over `bounds`.
    pub fn new(bounds: ScissorRect) -> Self {
        Self {
            name: None,
            bounds,
            opacity: 1.0,
            composite_mode: CompositeMode16::default(),
            isolation: IsolationMode::Isolated,
            backdrop_filter: None,
            soft_mask: None,
            clip_mask: None,
            homography: None,
            visible: true,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn with_mode(mut self, mode: impl Into<CompositeMode16>) -> Self {
        self.composite_mode = mode.into();
        self
    }

    pub fn with_isolation(mut self, isolation: IsolationMode) -> Self {
        self.isolation = isolation;
        self
    }

    pub fn with_backdrop_filter(mut self, chain: BackdropFilterChain) -> Self {
        self.backdrop_filter = Some(chain);
        self
    }

    pub fn with_soft_mask(mut self, attachment: SoftMaskAttachment) -> Self {
        self.soft_mask = Some(attachment);
        self
    }

    pub fn with_clip_mask(mut self, mask: AlphaMask) -> Self {
        self.clip_mask = Some(mask);
        self
    }

    pub fn with_transform(mut self, transform: Transform2D) -> Self {
        self.homography = Some(Homography3x3::from_transform_2d(transform));
        self
    }

    pub fn with_homography(mut self, homography: Homography3x3) -> Self {
        self.homography = Some(homography);
        self
    }

    /// Convert into a low-level [`LayerDescriptor`] for [`BackdropLayerStack`].
    pub fn to_descriptor(&self) -> LayerDescriptor {
        LayerDescriptor {
            bounds: self.bounds,
            opacity: self.opacity,
            composite_mode: self.composite_mode,
            isolation: self.isolation,
            backdrop_filter: self.backdrop_filter.clone(),
            soft_mask: self.soft_mask.clone(),
            clip_mask: self.clip_mask.clone(),
            label: self.name.clone(),
        }
    }
}

/// Telemetry counters collected by [`CompositorProEngine`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CompositorMetrics {
    pub draw_calls: u64,
    pub warp_calls: u64,
    pub gradient_calls: u64,
    pub layer_stats: LayerStackStats,
}

impl fmt::Display for CompositorMetrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "draws={} warps={} gradients={} layers={} peak_depth={} mem_saved={:.1}%",
            self.draw_calls,
            self.warp_calls,
            self.gradient_calls,
            self.layer_stats.layers_pushed,
            self.layer_stats.peak_depth,
            self.layer_stats.memory_savings_ratio() * 100.0
        )
    }
}

/// High-level 16-bit linear-light HDR software compositing engine.
///
/// Unifies [`LinearSurface16`], 16-bit Q16 Porter-Duff & W3C blending, EWA homography image
/// warping, tight-bounds isolated/knockout [`BackdropLayerStack`], and banding-free dithering
/// & perceptual palette export behind an ergonomic stateful API.
pub struct CompositorProEngine {
    stack: BackdropLayerStack,
    config: CompositorProConfig,
    draw_calls: u64,
    warp_calls: u64,
    gradient_calls: u64,
}

impl CompositorProEngine {
    /// Allocate a new transparent 16-bit linear-light compositing engine of size `width × height`.
    pub fn new(width: u32, height: u32, config: CompositorProConfig) -> CompositorResult<Self> {
        let root = LinearSurface16::new(width, height)?;
        let mut stack = BackdropLayerStack::with_pool_capacity(root, config.pool_capacity);
        stack.set_max_depth(config.max_layer_depth);
        Ok(Self {
            stack,
            config,
            draw_calls: 0,
            warp_calls: 0,
            gradient_calls: 0,
        })
    }

    /// Construct an engine wrapping an existing [`LinearSurface16`] root canvas.
    pub fn from_surface(surface: LinearSurface16, config: CompositorProConfig) -> Self {
        let mut stack = BackdropLayerStack::with_pool_capacity(surface, config.pool_capacity);
        stack.set_max_depth(config.max_layer_depth);
        Self {
            stack,
            config,
            draw_calls: 0,
            warp_calls: 0,
            gradient_calls: 0,
        }
    }

    /// Construct an engine initialized from a straight sRGB8 [`RgbaImage`].
    pub fn from_rgba_image(img: &RgbaImage, config: CompositorProConfig) -> CompositorResult<Self> {
        let surface = LinearSurface16::from_rgba_image(img)?;
        Ok(Self::from_surface(surface, config))
    }

    /// Construct an engine initialized from a [`SoftwareRasterizer`].
    pub fn from_software_rasterizer(
        raster: &SoftwareRasterizer,
        config: CompositorProConfig,
    ) -> CompositorResult<Self> {
        let surface = LinearSurface16::from_software_rasterizer(raster)?;
        Ok(Self::from_surface(surface, config))
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.stack.canvas_width()
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.stack.canvas_height()
    }

    #[inline]
    pub fn config(&self) -> &CompositorProConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: CompositorProConfig) {
        self.stack.set_max_depth(config.max_layer_depth);
        self.config = config;
    }

    #[inline]
    pub fn layer_depth(&self) -> usize {
        self.stack.depth()
    }

    #[inline]
    pub fn active_bounds(&self) -> ScissorRect {
        self.stack.active_bounds()
    }

    #[inline]
    pub fn active_surface(&self) -> &LinearSurface16 {
        self.stack.active_surface()
    }

    #[inline]
    pub fn active_surface_mut(&mut self) -> &mut LinearSurface16 {
        self.stack.active_surface_mut()
    }

    /// Clear the active layer/root surface to `color`.
    pub fn clear(&mut self, color: Rgba16Premul) {
        self.stack.active_surface_mut().fill(color);
        self.draw_calls += 1;
    }

    /// Push a new isolated, non-isolated, knockout, or backdrop-filtered layer with tight bounds.
    pub fn push_layer(&mut self, layer: &CompositorLayer) -> CompositorResult<ScissorRect> {
        self.stack.push_layer(layer.to_descriptor())
    }

    /// Push a layer directly from a [`LayerDescriptor`].
    pub fn push_layer_descriptor(
        &mut self,
        desc: LayerDescriptor,
    ) -> CompositorResult<ScissorRect> {
        self.stack.push_layer(desc)
    }

    /// Pop the active layer, compositing it (plus any backdrop filter and soft mask) onto its parent.
    pub fn pop_layer(&mut self) -> CompositorResult<()> {
        self.stack.pop_layer()
    }

    /// Pop all open layers back to the root canvas.
    pub fn pop_all_layers(&mut self) -> CompositorResult<()> {
        self.stack.pop_all()
    }

    /// Fill a canvas-space rectangle in the active layer (honoring tight origin and knockout mode).
    pub fn fill_rect(&mut self, rect: ScissorRect, color: Rgba16Premul, mode: CompositeMode16) {
        self.stack.fill_rect_canvas(rect, color, mode);
        self.draw_calls += 1;
    }

    /// Fill a canvas-space rectangle with an sRGB [`PaintColor`].
    pub fn fill_rect_srgb(&mut self, rect: ScissorRect, color: PaintColor, mode: CompositeMode16) {
        self.fill_rect(rect, Rgba16Premul::from_paint_color(color), mode);
    }

    /// Fill a canvas-space rectangle with a smooth 16-bit linear-light gradient.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_linear_gradient(
        &mut self,
        rect: ScissorRect,
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        start_color: Rgba16Premul,
        end_color: Rgba16Premul,
        mode: CompositeMode16,
    ) {
        let (ox, oy) = self.stack.active_origin();
        let active_bounds = self.stack.active_bounds();
        let clipped = rect.intersect(&active_bounds);
        if clipped.is_empty() {
            return;
        }
        let local_rect = ScissorRect::new(
            clipped.x - ox,
            clipped.y - oy,
            clipped.width,
            clipped.height,
        );
        self.stack.active_surface_mut().fill_linear_gradient(
            local_rect,
            x0 - f64::from(ox),
            y0 - f64::from(oy),
            x1 - f64::from(ox),
            y1 - f64::from(oy),
            start_color,
            end_color,
            mode,
        );
        self.gradient_calls += 1;
    }

    /// Composite a pre-rendered [`LinearSurface16`] onto the active layer at canvas coordinates `(x, y)`.
    pub fn draw_surface(
        &mut self,
        src: &LinearSurface16,
        dst_x: i32,
        dst_y: i32,
        opacity: f32,
        mode: CompositeMode16,
    ) {
        self.stack
            .draw_surface_canvas(src, dst_x, dst_y, opacity, mode);
        self.draw_calls += 1;
    }

    /// Warp `src` through a destination quadrilateral in canvas coordinates using EWA / configured filter.
    pub fn draw_image_quad(
        &mut self,
        src: &LinearSurface16,
        dst_quad: [(f64, f64); 4],
        override_warp: Option<&WarpConfig>,
    ) -> CompositorResult<()> {
        let (ox, oy) = self.stack.active_origin();
        let local_quad = [
            (dst_quad[0].0 - f64::from(ox), dst_quad[0].1 - f64::from(oy)),
            (dst_quad[1].0 - f64::from(ox), dst_quad[1].1 - f64::from(oy)),
            (dst_quad[2].0 - f64::from(ox), dst_quad[2].1 - f64::from(oy)),
            (dst_quad[3].0 - f64::from(ox), dst_quad[3].1 - f64::from(oy)),
        ];
        let warp_cfg = override_warp.unwrap_or(&self.config.warp);
        warp_surface_quad(src, self.stack.active_surface_mut(), local_quad, warp_cfg)?;
        self.warp_calls += 1;
        Ok(())
    }

    /// Warp `src` via a forward (source → canvas destination) 3×3 [`Homography3x3`].
    pub fn draw_image_homography(
        &mut self,
        src: &LinearSurface16,
        src_to_canvas: &Homography3x3,
        override_warp: Option<&WarpConfig>,
    ) -> CompositorResult<()> {
        let (ox, oy) = self.stack.active_origin();
        let shift = Homography3x3::translate(-f64::from(ox), -f64::from(oy));
        let src_to_local = shift.mul(src_to_canvas);
        let warp_cfg = override_warp.unwrap_or(&self.config.warp);
        warp_surface_forward(
            src,
            self.stack.active_surface_mut(),
            &src_to_local,
            warp_cfg,
        )?;
        self.warp_calls += 1;
        Ok(())
    }

    /// Composite a complete [`CompositorLayer`] holding an input surface onto the active target.
    pub fn composite_layer_surface(
        &mut self,
        layer: &CompositorLayer,
        content: &LinearSurface16,
    ) -> CompositorResult<()> {
        if !layer.visible || layer.bounds.is_empty() {
            return Ok(());
        }
        let tight = self.push_layer(layer)?;
        if !tight.is_empty() {
            if let Some(h) = &layer.homography {
                self.draw_image_homography(content, h, None)?;
            } else {
                self.draw_surface(
                    content,
                    layer.bounds.x as i32,
                    layer.bounds.y as i32,
                    1.0,
                    CompositeMode16::default(),
                );
            }
        }
        self.pop_layer()
    }

    /// Collect current engine telemetry and layer-stack memory statistics.
    pub fn metrics(&self) -> CompositorMetrics {
        CompositorMetrics {
            draw_calls: self.draw_calls,
            warp_calls: self.warp_calls,
            gradient_calls: self.gradient_calls,
            layer_stats: self.stack.stats(),
        }
    }

    /// Access the underlying root surface (fails if layers are still open).
    pub fn root_surface(&self) -> CompositorResult<&LinearSurface16> {
        if self.stack.depth() > 0 {
            return Err(CompositorError::UnclosedLayers {
                depth: self.stack.depth(),
            });
        }
        Ok(self.stack.root_surface())
    }

    /// Consume the engine and return the final 16-bit linear-light root surface.
    pub fn into_surface(self) -> CompositorResult<LinearSurface16> {
        self.stack.into_root_surface()
    }

    /// Finalize the root surface to a banding-free straight sRGB8 [`RgbaImage`] using `config.dither`.
    pub fn finalize_rgba_image(&self) -> CompositorResult<RgbaImage> {
        let root = self.root_surface()?;
        Ok(root.to_rgba_image_dithered(&self.config.dither))
    }

    /// Finalize the root surface to an [`RgbaImageBuf`] in `alpha_mode` using `config.dither`.
    pub fn finalize_rgba_image_buf(&self, alpha_mode: AlphaMode) -> CompositorResult<RgbaImageBuf> {
        let root = self.root_surface()?;
        Ok(root.to_rgba_image_buf_dithered(alpha_mode, &self.config.dither))
    }

    /// Finalize the root surface to bit-packed premultiplied `u32` pixels (`SoftwareRasterizer` format).
    pub fn finalize_packed_premul(&self) -> CompositorResult<Vec<u32>> {
        let root = self.root_surface()?;
        Ok(root.to_packed_premul_dithered(&self.config.dither))
    }

    /// Quantize the finalized root surface into an optimal indexed palette image (up to 256 colors).
    pub fn finalize_indexed_palette(
        &self,
        quant_cfg: &QuantizationConfig,
    ) -> CompositorResult<(IndexedImage, QuantizationReport)> {
        let root = self.root_surface()?;
        quantize_surface_to_indexed(root, quant_cfg)
    }
}

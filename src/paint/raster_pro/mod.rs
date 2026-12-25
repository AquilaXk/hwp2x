//! High-precision image resampling, pure-Rust image processing filters, supplementary
//! image format decoders (BMP/GIF/TIFF/ICO/PNG/JPEG), and ultra-compact zero-JSON binary
//! Canvas2D command stream (`H2C1`) for 100% WASM-safe raster and GPU/Canvas2D pipelines.

pub mod canvas_stream;
pub mod decoders;
pub mod filters;
pub mod resample;

#[cfg(test)]
mod tests;

use thiserror::Error;

/// Unified error type for `paint::raster_pro` operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum RasterError {
    #[error("invalid image dimensions {width}x{height} (max {max_pixels} pixels)")]
    InvalidDimensions {
        width: u32,
        height: u32,
        max_pixels: usize,
    },

    #[error("buffer length mismatch: expected {expected} bytes, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error("unsupported or unrecognized image format: {0}")]
    UnsupportedFormat(String),

    #[error("malformed image data: {0}")]
    MalformedImage(String),

    #[error("decompression error: {0}")]
    Decompression(String),

    #[error("malformed binary canvas stream: {0}")]
    MalformedStream(String),
}

impl From<RasterError> for crate::error::Hwp2xError {
    fn from(err: RasterError) -> Self {
        Self::InvalidFormat(err.to_string())
    }
}

/// Result alias for `paint::raster_pro` operations.
pub type RasterResult<T> = Result<T, RasterError>;

pub use canvas_stream::{
    CANVAS_STREAM_MAGIC, CANVAS_STREAM_VERSION, CanvasOpcode, CanvasStreamStats,
    DecodedCanvasStream, EncodedCanvasStream, GlyphUploadDelta, apply_glyph_atlas_deltas,
    decode_binary_stream, encode_dirty_tiles_to_binary_stream, encode_scene_to_binary_stream,
    encode_scene_with_glyph_deltas, extract_glyph_atlas_deltas,
};
pub use decoders::{
    ImageFormat, decode_bmp, decode_gif, decode_ico, decode_image_rgba, decode_jpeg, decode_png,
    decode_tiff, sniff_image_format,
};
pub use filters::{
    ColorMatrix, PorterDuffOp, ToneAdjustments, adjust_brightness, adjust_contrast,
    adjust_exposure, adjust_gamma, adjust_hsl, apply_color_matrix, apply_image_effect_spec,
    apply_tone_adjustments, composite_porter_duff, composite_rgba, duotone, floyd_steinberg_dither,
    gaussian_blur, grayscale_bt709, hsl_to_rgb, rgb_to_hsl, sepia, threshold_bw, unsharp_mask,
    watermark_washout,
};
pub use resample::{
    MAX_IMAGE_DIM, MAX_IMAGE_PIXELS, ResampleFilter, RgbaImage, resample_image,
    validate_image_dimensions,
};

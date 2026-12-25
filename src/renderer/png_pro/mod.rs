//! Tile-Parallel HiDPI Rasterizer, Adaptive RFC 2083 PNG Encoder & Pure-Rust Lossless Image Codec Suite.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! - [`tile_scheduler`]: 256×256 AABB-bitmask tile-binning rasterizer, [`IncrementalTileCache`]
//!   dirty-tile re-renderer, and lock-free [`AtomicUsize`](std::sync::atomic::AtomicUsize) parallel
//!   work queue (`std::thread::scope` on native, deterministic sequential on `wasm32`).
//! - [`subpixel_text`]: HiDPI LCD subpixel (3× horizontal RGB/BGR + 3× vertical V-RGB/V-BGR) glyph
//!   outline rasterizer, 5-tap FIR color-fringe filter (`[0x10, 0x40, 0x60, 0x40, 0x10] / 256`),
//!   gamma-corrected linear-light premultiplied compositing (`256`-entry + `4096`-entry IEC 61966-2-1
//!   sRGB ↔ linear LUTs), and 2×/4× Box & Mitchell-Netravali downsampling.
//! - [`png_encoder`]: Pure-Rust spec-compliant RFC 2083 PNG encoder with all 5 adaptive scanline
//!   filters (min-SAD heuristic), Adam7 7-pass progressive interlacing, `pHYs` DPI chunk, `sRGB`,
//!   `gAMA`, `tEXt`/`iTXt` metadata, auto-PLTE (`<= 256` colors) + median-cut palette quantization,
//!   `flate2` zlib framing, IEEE 802.3 CRC32, and built-in PNG chunk verifier/decoder.
//! - [`webp_lossless`]: Pure-Rust WebP Lossless (`VP8L`) bitstream encoder & decoder subset
//!   (RIFF `WEBP`/`VP8L`, Subtract-Green, 14-mode Predictor, Cross-Color, Color-Indexing,
//!   Color Cache, LZ77 + 2D distance map, length-limited canonical Huffman) plus PNM/PPM/PGM/PAM
//!   fast debug exporter & parser.

pub mod png_encoder;
pub mod subpixel_text;
pub mod tile_scheduler;
pub mod webp_lossless;

#[cfg(test)]
mod tests;

pub use png_encoder::{
    ADAM7_PASSES, Crc32, DEFAULT_IDAT_CHUNK_SIZE, DecodedPngPro, METERS_PER_INCH, PNG_SIGNATURE,
    PNG_SRGB_GAMMA_X100000, ParsedPngChunk, PngCodecError, PngColorMode, PngColorType,
    PngCompressionLevel, PngEncodeOptions, PngEncodeReport, PngFilterStrategy, PngFilterType,
    PngTextChunk, SrgbIntent, adam7_pass_dims, crc32, decode_png_pro, dpi_to_pixels_per_meter,
    encode_png_pro, filter_scanline, paeth_predictor, parse_png_chunks, pixels_per_meter_to_dpi,
    scanline_sad_score, unfilter_scanline, write_png_chunk,
};
pub use subpixel_text::{
    DownsampleFilter, LCD_FIR5_DEFAULT_WEIGHTS, LCD_FIR5_IDENTITY_WEIGHTS, LCD_FIR5_LEGACY_WEIGHTS,
    LCD_FIR5_LIGHT_WEIGHTS, LINEAR_LUT_LEN, LINEAR_LUT_MAX, LcdFilterKernel, SrgbLinearLuts,
    SubpixelGlyphBitmap, SubpixelGlyphRasterizer, SubpixelLayout, SupersampleFactor,
    apply_fir5_horizontal, apply_fir5_vertical, composite_subpixel_glyph_linear,
    composite_subpixel_pixel_linear, downsample_premul_buffer, linear_src_over_premul,
    linear_to_srgb_f64, materialize_span_buffer, mitchell_weight, srgb_linear_luts,
    srgb_to_linear_f64,
};
pub use tile_scheduler::{
    DEFAULT_TILE_SIZE, IncrementalTileCache, IncrementalUpdateReport, TileBin, TileBinnedScene,
    TileBuffer, TileOp, TileRasterConfig, TileScheduleStats, blit_tiles_into_frame,
    compose_tiles_to_frame, execute_tile_jobs, rasterize_scene_tiled,
};
pub use webp_lossless::{
    DecodedPnm, DecodedWebpLossless, PnmFormat, VP8L_MAX_DIM, VP8L_MAX_HUFFMAN_BITS,
    VP8L_SIGNATURE, WebpCodecError, WebpEncodeReport, WebpLosslessConfig, decode_pnm,
    decode_webp_lossless, encode_pnm, encode_webp_lossless, vp8l_predict,
};

use crate::error::Hwp2xError;
use crate::paint::tiles::{TILE_SIZE_PX, TileGrid};
use crate::paint::{PaintColor, ResourceArena, SceneLayerTree};
use crate::renderer::raster_2d::{
    premultiply_color, premultiply_rgba, unpack_premul, unpremultiply_to_rgba,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum pixel budget for a single `png_pro` raster surface (`256M` pixels = 1 GiB premul).
pub const MAX_SURFACE_PIXELS: usize = 256 * 1024 * 1024;

/// Unified error type for the `renderer::png_pro` pipeline.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PngProError {
    #[error("invalid raster dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("raster surface exceeds maximum pixel budget ({pixels} > {MAX_SURFACE_PIXELS})")]
    SurfaceTooLarge { pixels: usize },

    #[error("buffer length mismatch: expected {expected}, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error("PNG codec error: {0}")]
    Png(#[from] PngCodecError),

    #[error("WebP/PNM codec error: {0}")]
    Webp(#[from] WebpCodecError),
}

impl From<PngProError> for Hwp2xError {
    fn from(err: PngProError) -> Self {
        Self::InvalidFormat(err.to_string())
    }
}

/// Complete HiDPI rasterization and PNG encoding configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PngProConfig {
    /// Output resolution in dots per inch (CSS reference = `96.0`, HiDPI 2× = `192.0`, print = `300.0`).
    pub dpi: f64,
    /// Supersampling factor (`1×`, `2×`, or `4×`) rasterized prior to downsampling.
    pub supersample: SupersampleFactor,
    /// Downsampling filter applied when `supersample != X1`.
    pub downsample_filter: DownsampleFilter,
    /// Perform supersample downsampling in gamma-corrected linear light.
    pub linear_light_downsampling: bool,
    /// Physical LCD subpixel stripe layout for text glyph outlines.
    pub subpixel_layout: SubpixelLayout,
    /// 5-tap FIR color-fringe filter kernel for LCD subpixel text.
    pub lcd_filter: LcdFilterKernel,
    /// Canvas background color before painting scene planes.
    pub background: PaintColor,
    /// PNG scanline filtering strategy (default: adaptive min-SAD over all 5 RFC 2083 filters).
    pub filter_strategy: PngFilterStrategy,
    /// Zlib compression level preset for `IDAT` encoding.
    pub compression: PngCompressionLevel,
    /// PNG output color-type selection mode (default: `Auto` with auto-PLTE `<= 256` colors).
    pub color_mode: PngColorMode,
    /// Emit 7-pass **Adam7** progressive interlaced PNG stream.
    pub interlace_adam7: bool,
    /// Emit `sRGB` color-space chunk.
    pub emit_srgb: bool,
    /// Rendering intent stored in `sRGB` chunk.
    pub srgb_intent: SrgbIntent,
    /// Emit `gAMA` gamma chunk (`45455` = `1/2.2` sRGB).
    pub emit_gamma: bool,
    /// Fixed-point gamma (`gamma * 100_000`) written to `gAMA`.
    pub gamma_x100000: u32,
    /// Emit `pHYs` physical pixel dimensions chunk derived from `dpi`.
    pub emit_phys: bool,
    /// Optional `tEXt` / `iTXt` metadata chunks embedded in the PNG stream.
    pub text_metadata: Vec<PngTextChunk>,
    /// Tile edge length in device pixels (default: `256`).
    pub tile_size: u32,
    /// Optional worker thread cap on native targets (`None` = auto-detect).
    pub max_threads: Option<usize>,
    /// Enable multi-threaded tile scheduling on native targets.
    pub enable_tile_parallel: bool,
    /// Use bilinear interpolation when sampling embedded raster images.
    pub bilinear_images: bool,
}

impl Default for PngProConfig {
    fn default() -> Self {
        Self {
            dpi: 150.0,
            supersample: SupersampleFactor::X1,
            downsample_filter: DownsampleFilter::Mitchell,
            linear_light_downsampling: true,
            subpixel_layout: SubpixelLayout::None,
            lcd_filter: LcdFilterKernel::default(),
            background: PaintColor::WHITE,
            filter_strategy: PngFilterStrategy::Adaptive,
            compression: PngCompressionLevel::Default,
            color_mode: PngColorMode::Auto,
            interlace_adam7: false,
            emit_srgb: true,
            srgb_intent: SrgbIntent::Perceptual,
            emit_gamma: true,
            gamma_x100000: PNG_SRGB_GAMMA_X100000,
            emit_phys: true,
            text_metadata: Vec::new(),
            tile_size: TILE_SIZE_PX,
            max_threads: None,
            enable_tile_parallel: true,
            bilinear_images: true,
        }
    }
}

impl PngProConfig {
    /// 96 DPI standard desktop preset with horizontal RGB LCD subpixel text.
    pub fn screen_96() -> Self {
        Self {
            dpi: 96.0,
            subpixel_layout: SubpixelLayout::RgbHorizontal,
            ..Self::default()
        }
    }

    /// 192 DPI (2× Retina/HiDPI) preset with 2× supersampling and Mitchell downsampling.
    pub fn hidpi_192() -> Self {
        Self {
            dpi: 192.0,
            supersample: SupersampleFactor::X2,
            downsample_filter: DownsampleFilter::Mitchell,
            ..Self::default()
        }
    }

    /// 300 DPI publication print preset.
    pub fn print_300() -> Self {
        Self {
            dpi: 300.0,
            supersample: SupersampleFactor::X1,
            compression: PngCompressionLevel::High,
            ..Self::default()
        }
    }

    /// 600 DPI archival/prepress preset.
    pub fn print_600() -> Self {
        Self {
            dpi: 600.0,
            supersample: SupersampleFactor::X1,
            compression: PngCompressionLevel::Best,
            ..Self::default()
        }
    }

    #[inline]
    pub fn with_dpi(mut self, dpi: f64) -> Self {
        self.dpi = dpi;
        self
    }

    #[inline]
    pub fn with_supersample(mut self, factor: SupersampleFactor) -> Self {
        self.supersample = factor;
        self
    }

    #[inline]
    pub fn with_downsample_filter(mut self, filter: DownsampleFilter) -> Self {
        self.downsample_filter = filter;
        self
    }

    #[inline]
    pub fn with_subpixel_layout(mut self, layout: SubpixelLayout) -> Self {
        self.subpixel_layout = layout;
        self
    }

    #[inline]
    pub fn with_lcd_filter(mut self, kernel: LcdFilterKernel) -> Self {
        self.lcd_filter = kernel;
        self
    }

    #[inline]
    pub fn with_background(mut self, color: PaintColor) -> Self {
        self.background = color;
        self
    }

    #[inline]
    pub fn with_filter_strategy(mut self, strategy: PngFilterStrategy) -> Self {
        self.filter_strategy = strategy;
        self
    }

    #[inline]
    pub fn with_compression(mut self, level: PngCompressionLevel) -> Self {
        self.compression = level;
        self
    }

    #[inline]
    pub fn with_color_mode(mut self, mode: PngColorMode) -> Self {
        self.color_mode = mode;
        self
    }

    #[inline]
    pub fn with_adam7(mut self, interlaced: bool) -> Self {
        self.interlace_adam7 = interlaced;
        self
    }

    #[inline]
    pub fn with_text_metadata(mut self, chunk: PngTextChunk) -> Self {
        self.text_metadata.push(chunk);
        self
    }

    #[inline]
    pub fn with_max_threads(mut self, max_threads: Option<usize>) -> Self {
        self.max_threads = max_threads;
        self
    }

    /// Return sanitized finite DPI (`> 0.0`, defaulting to `96.0`).
    #[inline]
    pub fn effective_dpi(&self) -> f64 {
        if self.dpi.is_finite() && self.dpi > 0.0 {
            self.dpi
        } else {
            96.0
        }
    }

    /// Convert this configuration into [`PngEncodeOptions`].
    pub fn to_png_encode_options(&self) -> PngEncodeOptions {
        let dpi = self.effective_dpi();
        PngEncodeOptions {
            color_mode: self.color_mode,
            filter_strategy: self.filter_strategy,
            compression: self.compression,
            interlace_adam7: self.interlace_adam7,
            emit_srgb: self.emit_srgb,
            srgb_intent: self.srgb_intent,
            emit_gamma: self.emit_gamma,
            gamma_x100000: self.gamma_x100000,
            dpi_x: self.emit_phys.then_some(dpi),
            dpi_y: self.emit_phys.then_some(dpi),
            text_chunks: self.text_metadata.clone(),
            max_idat_chunk_size: DEFAULT_IDAT_CHUNK_SIZE,
        }
    }
}

/// Premultiplied RGBA8 raster surface produced by `png_pro` with conversion, diffing, and codec export helpers.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterSurface {
    pub width: u32,
    pub height: u32,
    pub dpi: f64,
    /// Bit-packed premultiplied RGBA pixels (`0xAABBGGRR`, `len == width * height`).
    pub pixels_premul: Vec<u32>,
}

impl RasterSurface {
    /// Allocate a transparent surface of size `width × height`.
    pub fn new(width: u32, height: u32, dpi: f64) -> Result<Self, PngProError> {
        Self::new_with_color(width, height, dpi, PaintColor::TRANSPARENT)
    }

    /// Allocate a surface cleared to `color`.
    pub fn new_with_color(
        width: u32,
        height: u32,
        dpi: f64,
        color: PaintColor,
    ) -> Result<Self, PngProError> {
        if width == 0 || height == 0 {
            return Err(PngProError::InvalidDimensions { width, height });
        }
        let pixels = (width as usize)
            .checked_mul(height as usize)
            .ok_or(PngProError::InvalidDimensions { width, height })?;
        if pixels > MAX_SURFACE_PIXELS {
            return Err(PngProError::SurfaceTooLarge { pixels });
        }
        Ok(Self {
            width,
            height,
            dpi: if dpi.is_finite() && dpi > 0.0 {
                dpi
            } else {
                96.0
            },
            pixels_premul: vec![premultiply_color(color); pixels],
        })
    }

    /// Wrap an existing premultiplied `u32` buffer into a [`RasterSurface`].
    pub fn from_premul(
        width: u32,
        height: u32,
        dpi: f64,
        pixels_premul: Vec<u32>,
    ) -> Result<Self, PngProError> {
        if width == 0 || height == 0 {
            return Err(PngProError::InvalidDimensions { width, height });
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .ok_or(PngProError::InvalidDimensions { width, height })?;
        if pixels_premul.len() != expected {
            return Err(PngProError::BufferLengthMismatch {
                expected,
                actual: pixels_premul.len(),
            });
        }
        Ok(Self {
            width,
            height,
            dpi: if dpi.is_finite() && dpi > 0.0 {
                dpi
            } else {
                96.0
            },
            pixels_premul,
        })
    }

    /// Construct a premultiplied [`RasterSurface`] from a straight RGBA8 byte slice (`width * height * 4`).
    pub fn from_rgba8(
        width: u32,
        height: u32,
        dpi: f64,
        rgba8: &[u8],
    ) -> Result<Self, PngProError> {
        if width == 0 || height == 0 {
            return Err(PngProError::InvalidDimensions { width, height });
        }
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(PngProError::InvalidDimensions { width, height })?;
        let expected = pixel_count
            .checked_mul(4)
            .ok_or(PngProError::InvalidDimensions { width, height })?;
        if rgba8.len() != expected {
            return Err(PngProError::BufferLengthMismatch {
                expected,
                actual: rgba8.len(),
            });
        }
        let mut pixels_premul = Vec::with_capacity(pixel_count);
        for px in rgba8.as_chunks::<4>().0 {
            pixels_premul.push(premultiply_rgba(px[0], px[1], px[2], px[3]));
        }
        Ok(Self {
            width,
            height,
            dpi: if dpi.is_finite() && dpi > 0.0 {
                dpi
            } else {
                96.0
            },
            pixels_premul,
        })
    }

    #[inline]
    pub const fn pixel_count(&self) -> usize {
        self.width as usize * self.height as usize
    }

    #[inline]
    pub fn pixel_premul(&self, x: u32, y: u32) -> u32 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.pixels_premul[y as usize * self.width as usize + x as usize]
    }

    #[inline]
    pub fn set_pixel_premul(&mut self, x: u32, y: u32, premul: u32) {
        if x < self.width && y < self.height {
            self.pixels_premul[y as usize * self.width as usize + x as usize] = premul;
        }
    }

    #[inline]
    pub fn pixel_rgba(&self, x: u32, y: u32) -> [u8; 4] {
        unpremultiply_to_rgba(self.pixel_premul(x, y))
    }

    /// Export straight (unpremultiplied) RGBA8 bytes (`width * height * 4`).
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels_premul.len() * 4);
        for &p in &self.pixels_premul {
            out.extend_from_slice(&unpremultiply_to_rgba(p));
        }
        out
    }

    /// Export opaque RGB8 bytes (`width * height * 3`), dropping alpha after unpremultiplying.
    pub fn to_rgb8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels_premul.len() * 3);
        for &p in &self.pixels_premul {
            let rgba = unpremultiply_to_rgba(p);
            out.extend_from_slice(&[rgba[0], rgba[1], rgba[2]]);
        }
        out
    }

    /// Export 8-bit Rec. 709 grayscale luma bytes (`width * height`).
    pub fn to_grayscale8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels_premul.len());
        for &p in &self.pixels_premul {
            let rgba = unpremultiply_to_rgba(p);
            let y = ((54 * u32::from(rgba[0])
                + 183 * u32::from(rgba[1])
                + 19 * u32::from(rgba[2])
                + 128)
                >> 8) as u8;
            out.push(y);
        }
        out
    }

    /// Blit a slice of [`TileBuffer`]s into this surface in place.
    pub fn blit_tiles(&mut self, tiles: &[TileBuffer]) {
        blit_tiles_into_frame(&mut self.pixels_premul, self.width, self.height, tiles);
    }

    /// Crop a sub-rectangle `[x, x + w) × [y, y + h)` into a new [`RasterSurface`].
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Result<Self, PngProError> {
        if w == 0 || h == 0 || x >= self.width || y >= self.height {
            return Err(PngProError::InvalidDimensions {
                width: w,
                height: h,
            });
        }
        let cw = w.min(self.width - x);
        let ch = h.min(self.height - y);
        let mut out = vec![0u32; cw as usize * ch as usize];
        let src_w = self.width as usize;
        let dst_w = cw as usize;
        for row in 0..(ch as usize) {
            let src_off = (y as usize + row) * src_w + x as usize;
            let dst_off = row * dst_w;
            out[dst_off..dst_off + dst_w]
                .copy_from_slice(&self.pixels_premul[src_off..src_off + dst_w]);
        }
        Self::from_premul(cw, ch, self.dpi, out)
    }

    /// Compute the maximum absolute per-channel difference (0..=255) against another surface.
    pub fn max_channel_diff(&self, other: &Self) -> Option<u8> {
        if self.width != other.width || self.height != other.height {
            return None;
        }
        let mut max_d = 0u8;
        for (&a, &b) in self.pixels_premul.iter().zip(other.pixels_premul.iter()) {
            if a == b {
                continue;
            }
            let (ar, ag, ab, aa) = unpack_premul(a);
            let (br, bg, bb, ba) = unpack_premul(b);
            max_d = max_d
                .max(ar.abs_diff(br))
                .max(ag.abs_diff(bg))
                .max(ab.abs_diff(bb))
                .max(aa.abs_diff(ba));
        }
        Some(max_d)
    }

    /// Compute Peak Signal-to-Noise Ratio (PSNR in dB) against another surface (`f64::INFINITY` if exact).
    pub fn psnr_vs(&self, other: &Self) -> Option<f64> {
        if self.width != other.width || self.height != other.height || self.pixels_premul.is_empty()
        {
            return None;
        }
        let mut sq_err = 0.0f64;
        for (&a, &b) in self.pixels_premul.iter().zip(other.pixels_premul.iter()) {
            if a == b {
                continue;
            }
            let (ar, ag, ab, aa) = unpack_premul(a);
            let (br, bg, bb, ba) = unpack_premul(b);
            let dr = f64::from(ar) - f64::from(br);
            let dg = f64::from(ag) - f64::from(bg);
            let db = f64::from(ab) - f64::from(bb);
            let da = f64::from(aa) - f64::from(ba);
            sq_err += dr * dr + dg * dg + db * db + da * da;
        }
        if sq_err == 0.0 {
            return Some(f64::INFINITY);
        }
        let mse = sq_err / (self.pixels_premul.len() as f64 * 4.0);
        Some(10.0 * (255.0 * 255.0 / mse).log10())
    }

    /// Deterministic 64-bit FNV-1a hash of the premultiplied framebuffer pixels.
    pub fn fnv1a_hash(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &p in &self.pixels_premul {
            for b in p.to_le_bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
        h
    }

    /// Encode this surface as a spec-compliant RFC 2083 PNG byte stream.
    pub fn encode_png(
        &self,
        options: &PngEncodeOptions,
    ) -> Result<(Vec<u8>, PngEncodeReport), PngProError> {
        let rgba = self.to_rgba8();
        Ok(encode_png_pro(&rgba, self.width, self.height, options)?)
    }

    /// Encode this surface as a lossless WebP (`VP8L`) RIFF stream.
    pub fn encode_webp_lossless(
        &self,
        config: &WebpLosslessConfig,
    ) -> Result<(Vec<u8>, WebpEncodeReport), PngProError> {
        let rgba = self.to_rgba8();
        Ok(encode_webp_lossless(
            &rgba,
            self.width,
            self.height,
            config,
        )?)
    }

    /// Export this surface in fast Netpbm (`P5`/`P6`/`P7`/`P3`) debug format.
    pub fn encode_pnm(&self, format: PnmFormat) -> Result<Vec<u8>, PngProError> {
        let rgba = self.to_rgba8();
        Ok(encode_pnm(&rgba, self.width, self.height, format)?)
    }
}

/// Comprehensive end-to-end rasterization & PNG encoding telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PngProStats {
    pub logical_width_px: f64,
    pub logical_height_px: f64,
    pub raster_width_px: u32,
    pub raster_height_px: u32,
    pub output_width_px: u32,
    pub output_height_px: u32,
    pub dpi: f64,
    pub supersample_factor: u32,
    pub tile_cols: u32,
    pub tile_rows: u32,
    pub total_tiles: usize,
    pub tiles_rendered: usize,
    pub tiles_reused: usize,
    pub tiles_skipped_empty: usize,
    pub worker_threads_used: usize,
    pub commands_binned: usize,
    pub glyphs_subpixel_rasterized: usize,
    pub png_color_type: PngColorType,
    pub palette_entries: usize,
    pub adam7_interlaced: bool,
    pub filter_counts: [usize; 5],
    pub raw_bytes: usize,
    pub encoded_bytes: usize,
    pub compression_ratio: f64,
    pub phys_ppu_x: Option<u32>,
    pub phys_ppu_y: Option<u32>,
}

/// Complete output bundle returned by [`render_scene_to_png_pro`] and [`PngProSession::render_frame`].
#[derive(Debug, Clone)]
pub struct PngProOutput {
    pub png_bytes: Vec<u8>,
    pub surface: RasterSurface,
    pub stats: PngProStats,
    pub tile_grid: TileGrid,
}

fn compute_render_dimensions(
    tree: &SceneLayerTree,
    config: &PngProConfig,
) -> Result<(u32, u32, u32, u32, f64, f64), PngProError> {
    let dpi = config.effective_dpi();
    let dpi_scale = dpi / 96.0;
    let logical_w = if tree.width_px.is_finite() && tree.width_px > 0.0 {
        tree.width_px
    } else {
        1.0
    };
    let logical_h = if tree.height_px.is_finite() && tree.height_px > 0.0 {
        tree.height_px
    } else {
        1.0
    };
    let out_w = (logical_w * dpi_scale).ceil().max(1.0) as u32;
    let out_h = (logical_h * dpi_scale).ceil().max(1.0) as u32;
    let ss = config.supersample.factor();
    let raster_w = out_w
        .checked_mul(ss)
        .ok_or(PngProError::InvalidDimensions {
            width: out_w,
            height: out_h,
        })?;
    let raster_h = out_h
        .checked_mul(ss)
        .ok_or(PngProError::InvalidDimensions {
            width: out_w,
            height: out_h,
        })?;
    let total_px = (raster_w as usize).checked_mul(raster_h as usize).ok_or(
        PngProError::InvalidDimensions {
            width: raster_w,
            height: raster_h,
        },
    )?;
    if total_px > MAX_SURFACE_PIXELS {
        return Err(PngProError::SurfaceTooLarge { pixels: total_px });
    }
    let raster_scale = dpi_scale * f64::from(ss);
    Ok((out_w, out_h, raster_w, raster_h, dpi, raster_scale))
}

fn build_tile_raster_config(
    raster_w: u32,
    raster_h: u32,
    raster_scale: f64,
    config: &PngProConfig,
) -> TileRasterConfig {
    TileRasterConfig {
        width: raster_w,
        height: raster_h,
        scale: raster_scale,
        tile_size: config.tile_size,
        background: config.background,
        subpixel_layout: config.subpixel_layout,
        lcd_filter: config.lcd_filter,
        max_threads: config.max_threads,
        enable_parallel: config.enable_tile_parallel,
        bilinear_images: config.bilinear_images,
    }
}

/// Rasterize a [`SceneLayerTree`] using the tile-parallel HiDPI rasterizer (plus optional
/// 2×/4× Box/Mitchell downsampling) into a [`RasterSurface`].
pub fn render_scene_to_surface(
    tree: &SceneLayerTree,
    resources: Option<&ResourceArena>,
    config: &PngProConfig,
) -> Result<(RasterSurface, TileScheduleStats, TileBinnedScene, TileGrid), PngProError> {
    let (_out_w, _out_h, raster_w, raster_h, dpi, raster_scale) =
        compute_render_dimensions(tree, config)?;
    let tile_cfg = build_tile_raster_config(raster_w, raster_h, raster_scale, config);

    let (raw_pixels, sched_stats, binned) = rasterize_scene_tiled(tree, resources, &tile_cfg);
    let tile_grid = TileGrid::from_scene_tree_with_scale(tree, raster_scale);

    let (final_w, final_h, final_pixels) = if config.supersample != SupersampleFactor::X1 {
        downsample_premul_buffer(
            &raw_pixels,
            raster_w,
            raster_h,
            config.supersample,
            config.downsample_filter,
            config.linear_light_downsampling,
        )
    } else {
        (raster_w, raster_h, raw_pixels)
    };

    let surface = RasterSurface::from_premul(final_w, final_h, dpi, final_pixels)?;
    Ok((surface, sched_stats, binned, tile_grid))
}

/// Render a [`SceneLayerTree`] through the full tile-parallel HiDPI rasterizer and pure-Rust
/// RFC 2083 adaptive PNG encoder, returning the PNG bytes, final [`RasterSurface`], telemetry
/// [`PngProStats`], and spatial [`TileGrid`].
pub fn render_scene_to_png_pro(
    tree: &SceneLayerTree,
    resources: Option<&ResourceArena>,
    config: &PngProConfig,
) -> Result<PngProOutput, PngProError> {
    let (surface, sched_stats, binned, tile_grid) =
        render_scene_to_surface(tree, resources, config)?;
    let png_opts = config.to_png_encode_options();
    let (png_bytes, png_report) = surface.encode_png(&png_opts)?;

    let stats = PngProStats {
        logical_width_px: tree.width_px,
        logical_height_px: tree.height_px,
        raster_width_px: binned.width,
        raster_height_px: binned.height,
        output_width_px: surface.width,
        output_height_px: surface.height,
        dpi: surface.dpi,
        supersample_factor: config.supersample.factor(),
        tile_cols: binned.cols,
        tile_rows: binned.rows,
        total_tiles: binned.tile_count(),
        tiles_rendered: sched_stats.tiles_executed + sched_stats.tiles_skipped_empty,
        tiles_reused: 0,
        tiles_skipped_empty: sched_stats.tiles_skipped_empty,
        worker_threads_used: sched_stats.worker_threads_used,
        commands_binned: binned.total_draw_commands,
        glyphs_subpixel_rasterized: sched_stats.glyphs_subpixel_rasterized,
        png_color_type: png_report.color_type,
        palette_entries: png_report.palette_entries,
        adam7_interlaced: png_report.adam7_interlaced,
        filter_counts: png_report.filter_counts,
        raw_bytes: png_report.raw_image_bytes,
        encoded_bytes: png_report.encoded_png_bytes,
        compression_ratio: png_report.compression_ratio,
        phys_ppu_x: png_report.phys_ppu_x,
        phys_ppu_y: png_report.phys_ppu_y,
    };

    Ok(PngProOutput {
        png_bytes,
        surface,
        stats,
        tile_grid,
    })
}

/// Render a [`SceneLayerTree`] directly to lossless WebP (`VP8L`).
pub fn render_scene_to_webp_lossless(
    tree: &SceneLayerTree,
    resources: Option<&ResourceArena>,
    config: &PngProConfig,
    webp_config: &WebpLosslessConfig,
) -> Result<(Vec<u8>, RasterSurface, WebpEncodeReport), PngProError> {
    let (surface, _sched, _binned, _grid) = render_scene_to_surface(tree, resources, config)?;
    let (webp_bytes, report) = surface.encode_webp_lossless(webp_config)?;
    Ok((webp_bytes, surface, report))
}

/// Render a [`SceneLayerTree`] directly to a fast PNM/PPM/PGM/PAM debug buffer.
pub fn render_scene_to_pnm(
    tree: &SceneLayerTree,
    resources: Option<&ResourceArena>,
    config: &PngProConfig,
    format: PnmFormat,
) -> Result<(Vec<u8>, RasterSurface), PngProError> {
    let (surface, _sched, _binned, _grid) = render_scene_to_surface(tree, resources, config)?;
    let pnm_bytes = surface.encode_pnm(format)?;
    Ok((pnm_bytes, surface))
}

/// Stateful incremental rendering session retaining a 256×256 [`IncrementalTileCache`] across frames.
///
/// Only changed tiles are re-rasterized when editing a page, while clean tiles are reused verbatim.
#[derive(Debug, Clone)]
pub struct PngProSession {
    config: PngProConfig,
    cache: IncrementalTileCache,
}

impl PngProSession {
    pub fn new(config: PngProConfig) -> Self {
        Self {
            config,
            cache: IncrementalTileCache::new(),
        }
    }

    #[inline]
    pub fn config(&self) -> &PngProConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: PngProConfig) {
        self.config = config;
    }

    #[inline]
    pub fn cache(&self) -> &IncrementalTileCache {
        &self.cache
    }

    pub fn invalidate(&mut self) {
        self.cache.invalidate_all();
    }

    /// Incrementally update dirty tiles for `tree` and return the updated [`RasterSurface`]
    /// along with the [`IncrementalUpdateReport`].
    pub fn update_surface(
        &mut self,
        tree: &SceneLayerTree,
        resources: Option<&ResourceArena>,
    ) -> Result<(RasterSurface, IncrementalUpdateReport), PngProError> {
        let (_out_w, _out_h, raster_w, raster_h, dpi, raster_scale) =
            compute_render_dimensions(tree, &self.config)?;
        let tile_cfg = build_tile_raster_config(raster_w, raster_h, raster_scale, &self.config);
        let report = self.cache.update(tree, resources, &tile_cfg);
        let raw_frame = self.cache.compose_full_frame();

        let (final_w, final_h, final_pixels) = if self.config.supersample != SupersampleFactor::X1 {
            downsample_premul_buffer(
                &raw_frame,
                raster_w,
                raster_h,
                self.config.supersample,
                self.config.downsample_filter,
                self.config.linear_light_downsampling,
            )
        } else {
            (raster_w, raster_h, raw_frame)
        };

        let surface = RasterSurface::from_premul(final_w, final_h, dpi, final_pixels)?;
        Ok((surface, report))
    }

    /// Incrementally update dirty tiles for `tree` and encode the resulting frame to PNG.
    pub fn render_frame(
        &mut self,
        tree: &SceneLayerTree,
        resources: Option<&ResourceArena>,
    ) -> Result<PngProOutput, PngProError> {
        let (surface, inc_report) = self.update_surface(tree, resources)?;
        let png_opts = self.config.to_png_encode_options();
        let (png_bytes, png_report) = surface.encode_png(&png_opts)?;
        let tile_grid = self
            .cache
            .tile_grid()
            .cloned()
            .unwrap_or_else(|| TileGrid::from_scene_tree_with_scale(tree, 1.0));

        let stats = PngProStats {
            logical_width_px: tree.width_px,
            logical_height_px: tree.height_px,
            raster_width_px: self.cache.width(),
            raster_height_px: self.cache.height(),
            output_width_px: surface.width,
            output_height_px: surface.height,
            dpi: surface.dpi,
            supersample_factor: self.config.supersample.factor(),
            tile_cols: self.cache.cols(),
            tile_rows: self.cache.rows(),
            total_tiles: inc_report.total_tiles,
            tiles_rendered: inc_report.dirty_tiles,
            tiles_reused: inc_report.reused_tiles,
            tiles_skipped_empty: inc_report.schedule_stats.tiles_skipped_empty,
            worker_threads_used: inc_report.schedule_stats.worker_threads_used,
            commands_binned: inc_report.schedule_stats.commands_executed,
            glyphs_subpixel_rasterized: inc_report.schedule_stats.glyphs_subpixel_rasterized,
            png_color_type: png_report.color_type,
            palette_entries: png_report.palette_entries,
            adam7_interlaced: png_report.adam7_interlaced,
            filter_counts: png_report.filter_counts,
            raw_bytes: png_report.raw_image_bytes,
            encoded_bytes: png_report.encoded_png_bytes,
            compression_ratio: png_report.compression_ratio,
            phys_ppu_x: png_report.phys_ppu_x,
            phys_ppu_y: png_report.phys_ppu_y,
        };

        Ok(PngProOutput {
            png_bytes,
            surface,
            stats,
            tile_grid,
        })
    }
}

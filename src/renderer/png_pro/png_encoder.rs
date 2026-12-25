//! Pure-Rust RFC 2083 spec-compliant PNG encoder, adaptive scanline filter engine,
//! Adam7 7-pass progressive interlacer, palette quantizer, and PNG chunk inspector/decoder.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! Features:
//! - All 5 RFC 2083 scanline filters (`None`, `Sub`, `Up`, `Average`, `Paeth`) with per-scanline
//!   minimum-sum-of-absolute-differences (min-SAD) adaptive selection.
//! - Full **Adam7** 7-pass progressive interlacing & deinterlacing (including empty-pass elision
//!   for sub-8×8 images).
//! - Ancillary color & print metadata chunks: `sRGB`, `gAMA`, `pHYs` (exact DPI ↔ pixels/meter),
//!   `tEXt` (Latin-1), and `iTXt` (UTF-8).
//! - Automatic optimal color-type selection including **auto-PLTE** (`<= 256` unique colors with
//!   compact truncated `tRNS`) plus median-cut quantization when forced indexed mode exceeds 256 colors.
//! - `flate2` zlib framing, bounded multi-`IDAT` chunk splitting, and compile-time IEEE 802.3 CRC32.

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use thiserror::Error;

/// Canonical 8-byte PNG file signature (RFC 2083 §3.1).
pub const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// Standard sRGB gamma stored in the `gAMA` chunk (`1 / 2.2 * 100_000 = 45455`).
pub const PNG_SRGB_GAMMA_X100000: u32 = 45_455;

/// Default maximum payload size per `IDAT` chunk (`64 KiB`).
pub const DEFAULT_IDAT_CHUNK_SIZE: usize = 65_536;

/// Inches per meter constant (`1.0 / 0.0254`).
pub const METERS_PER_INCH: f64 = 0.0254;

/// Adam7 7-pass interlacing schedule: `(x0, y0, x_step, y_step)`.
pub const ADAM7_PASSES: [(u32, u32, u32, u32); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

/// Compile-time IEEE 802.3 CRC-32 lookup table (reflected polynomial `0xEDB8_8320`).
const CRC32_TABLE: [u32; 256] = build_crc32_table();

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0usize;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}

/// Compute the IEEE 802.3 CRC-32 checksum over `data`.
#[inline]
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(data);
    c.finalize()
}

/// Streaming IEEE 802.3 CRC-32 hasher for PNG chunk integrity.
#[derive(Debug, Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    #[inline]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut c = self.state;
        for &b in bytes {
            let idx = ((c ^ u32::from(b)) & 0xFF) as usize;
            c = CRC32_TABLE[idx] ^ (c >> 8);
        }
        self.state = c;
    }

    #[inline]
    pub const fn finalize(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }
}

/// Errors produced during PNG encoding, chunk parsing, or decoding.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PngCodecError {
    #[error("invalid PNG dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("RGBA buffer length mismatch: expected {expected} bytes, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error("invalid PNG keyword `{0}` (must be 1..=79 printable Latin-1 bytes without NUL)")]
    InvalidKeyword(String),

    #[error("zlib compression/decompression error: {0}")]
    Zlib(String),

    #[error("invalid PNG signature")]
    InvalidSignature,

    #[error("truncated PNG stream at offset {0}")]
    Truncated(usize),

    #[error(
        "PNG chunk CRC mismatch for `{chunk_type}`: expected 0x{expected:08x}, computed 0x{computed:08x}"
    )]
    CrcMismatch {
        chunk_type: String,
        expected: u32,
        computed: u32,
    },

    #[error("malformed PNG chunk `{chunk_type}`: {detail}")]
    MalformedChunk { chunk_type: String, detail: String },

    #[error("unsupported PNG feature: {0}")]
    Unsupported(String),
}

/// RFC 2083 PNG color type tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "camelCase")]
pub enum PngColorType {
    Grayscale = 0,
    Rgb = 2,
    Indexed = 3,
    GrayscaleAlpha = 4,
    Rgba = 6,
}

impl PngColorType {
    /// Bytes per pixel at 8-bit sample depth.
    #[inline]
    pub const fn bytes_per_pixel_8bit(self) -> usize {
        match self {
            Self::Grayscale | Self::Indexed => 1,
            Self::GrayscaleAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Grayscale),
            2 => Some(Self::Rgb),
            3 => Some(Self::Indexed),
            4 => Some(Self::GrayscaleAlpha),
            6 => Some(Self::Rgba),
            _ => None,
        }
    }
}

/// Policy controlling how the encoder selects the output [`PngColorType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PngColorMode {
    /// Automatically pick the smallest lossless representation (Grayscale, Auto-PLTE `<= 256` colors,
    /// GrayscaleAlpha, RGB, or RGBA).
    #[default]
    Auto,
    /// Always emit 32-bit RGBA (color type 6).
    ForceRgba,
    /// Always emit 24-bit opaque RGB (color type 2, dropping alpha).
    ForceRgb,
    /// Always emit 8-bit grayscale (color type 0, using Rec. 709 luma).
    ForceGrayscale,
    /// Always emit 8-bit indexed palette (color type 3, applying median-cut quantization if > 256 colors).
    ForceIndexed,
}

/// RFC 2083 scanline filter type (`0..=4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "camelCase")]
pub enum PngFilterType {
    None = 0,
    Sub = 1,
    Up = 2,
    Average = 3,
    Paeth = 4,
}

impl PngFilterType {
    pub const ALL: [Self; 5] = [Self::None, Self::Sub, Self::Up, Self::Average, Self::Paeth];

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Sub),
            2 => Some(Self::Up),
            3 => Some(Self::Average),
            4 => Some(Self::Paeth),
            _ => None,
        }
    }
}

/// Strategy for selecting per-scanline PNG filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PngFilterStrategy {
    /// Evaluate all 5 RFC 2083 filters per scanline and select minimum sum of absolute signed bytes.
    #[default]
    Adaptive,
    /// Use `None` for indexed palettes and `Adaptive` for continuous-tone color types.
    AutoHeuristic,
    /// Force a single fixed filter on every scanline.
    Fixed(PngFilterType),
}

/// Zlib/DEFLATE compression level preset for PNG `IDAT` encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PngCompressionLevel {
    /// Stored uncompressed zlib blocks (level 0).
    None,
    /// Fast compression (level 1).
    Fast,
    /// Balanced default compression (level 6).
    #[default]
    Default,
    /// High compression (level 8).
    High,
    /// Maximum compression (level 9).
    Best,
    /// Explicit numeric level `0..=9`.
    Custom(u32),
}

impl PngCompressionLevel {
    #[inline]
    pub fn to_flate2(self) -> Compression {
        match self {
            Self::None => Compression::none(),
            Self::Fast => Compression::fast(),
            Self::Default => Compression::default(),
            Self::High => Compression::new(8),
            Self::Best => Compression::best(),
            Self::Custom(lvl) => Compression::new(lvl.min(9)),
        }
    }
}

/// Rendering intent byte stored in the PNG `sRGB` chunk (RFC 2083 §4.2.2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
#[serde(rename_all = "camelCase")]
pub enum SrgbIntent {
    #[default]
    Perceptual = 0,
    RelativeColorimetric = 1,
    Saturation = 2,
    AbsoluteColorimetric = 3,
}

impl SrgbIntent {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Perceptual),
            1 => Some(Self::RelativeColorimetric),
            2 => Some(Self::Saturation),
            3 => Some(Self::AbsoluteColorimetric),
            _ => None,
        }
    }
}

/// Textual metadata chunk (`tEXt` Latin-1 or `iTXt` UTF-8) embedded in a PNG stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PngTextChunk {
    /// Uncompressed ISO-8859-1 `tEXt` chunk (`keyword\0text`).
    Text { keyword: String, text: String },
    /// Uncompressed UTF-8 `iTXt` chunk with optional BCP-47 language tag and translated keyword.
    InternationalText {
        keyword: String,
        language_tag: String,
        translated_keyword: String,
        text: String,
    },
}

impl PngTextChunk {
    pub fn text(keyword: impl Into<String>, text: impl Into<String>) -> Self {
        Self::Text {
            keyword: keyword.into(),
            text: text.into(),
        }
    }

    pub fn utf8(keyword: impl Into<String>, text: impl Into<String>) -> Self {
        Self::InternationalText {
            keyword: keyword.into(),
            language_tag: String::new(),
            translated_keyword: String::new(),
            text: text.into(),
        }
    }

    pub fn utf8_localized(
        keyword: impl Into<String>,
        language_tag: impl Into<String>,
        translated_keyword: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self::InternationalText {
            keyword: keyword.into(),
            language_tag: language_tag.into(),
            translated_keyword: translated_keyword.into(),
            text: text.into(),
        }
    }
}

/// Complete encoding options for [`encode_png_pro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PngEncodeOptions {
    pub color_mode: PngColorMode,
    pub filter_strategy: PngFilterStrategy,
    pub compression: PngCompressionLevel,
    pub interlace_adam7: bool,
    pub emit_srgb: bool,
    pub srgb_intent: SrgbIntent,
    pub emit_gamma: bool,
    pub gamma_x100000: u32,
    pub dpi_x: Option<f64>,
    pub dpi_y: Option<f64>,
    pub text_chunks: Vec<PngTextChunk>,
    pub max_idat_chunk_size: usize,
}

impl Default for PngEncodeOptions {
    fn default() -> Self {
        Self {
            color_mode: PngColorMode::Auto,
            filter_strategy: PngFilterStrategy::Adaptive,
            compression: PngCompressionLevel::Default,
            interlace_adam7: false,
            emit_srgb: true,
            srgb_intent: SrgbIntent::Perceptual,
            emit_gamma: true,
            gamma_x100000: PNG_SRGB_GAMMA_X100000,
            dpi_x: Some(96.0),
            dpi_y: Some(96.0),
            text_chunks: Vec::new(),
            max_idat_chunk_size: DEFAULT_IDAT_CHUNK_SIZE,
        }
    }
}

/// Detailed telemetry returned by [`encode_png_pro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PngEncodeReport {
    pub width: u32,
    pub height: u32,
    pub color_type: PngColorType,
    pub palette_entries: usize,
    pub has_trns: bool,
    pub adam7_interlaced: bool,
    pub filter_counts: [usize; 5],
    pub idat_chunks: usize,
    pub total_chunks: usize,
    pub raw_image_bytes: usize,
    pub filtered_bytes: usize,
    pub compressed_idat_bytes: usize,
    pub encoded_png_bytes: usize,
    pub compression_ratio: f64,
    pub phys_ppu_x: Option<u32>,
    pub phys_ppu_y: Option<u32>,
}

/// Convert dots-per-inch (`DPI`) to exact PNG `pHYs` pixels-per-meter (`round(dpi / 0.0254)`).
#[inline]
pub fn dpi_to_pixels_per_meter(dpi: f64) -> u32 {
    if !dpi.is_finite() || dpi <= 0.0 {
        return 0;
    }
    (dpi / METERS_PER_INCH)
        .round()
        .clamp(1.0, f64::from(u32::MAX)) as u32
}

/// Convert PNG `pHYs` pixels-per-meter back to dots-per-inch (`ppm * 0.0254`).
#[inline]
pub fn pixels_per_meter_to_dpi(ppm: u32) -> f64 {
    f64::from(ppm) * METERS_PER_INCH
}

/// RFC 2083 Paeth predictor (`a` = left, `b` = above, `c` = upper-left).
#[inline(always)]
pub const fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a32 = a as i32;
    let b32 = b as i32;
    let c32 = c as i32;
    let p = a32 + b32 - c32;
    let pa = (p - a32).abs();
    let pb = (p - b32).abs();
    let pc = (p - c32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Apply one RFC 2083 scanline filter (`filter`) to `cur` using `prev` (above row) and `bpp`.
pub fn filter_scanline(filter: PngFilterType, cur: &[u8], prev: &[u8], bpp: usize, out: &mut [u8]) {
    debug_assert_eq!(cur.len(), out.len());
    debug_assert_eq!(cur.len(), prev.len());
    match filter {
        PngFilterType::None => {
            out.copy_from_slice(cur);
        }
        PngFilterType::Sub => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] } else { 0 };
                out[i] = cur[i].wrapping_sub(a);
            }
        }
        PngFilterType::Up => {
            for ((o, &c), &p) in out.iter_mut().zip(cur.iter()).zip(prev.iter()) {
                *o = c.wrapping_sub(p);
            }
        }
        PngFilterType::Average => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] } else { 0 };
                let b = prev[i];
                let avg = ((u16::from(a) + u16::from(b)) >> 1) as u8;
                out[i] = cur[i].wrapping_sub(avg);
            }
        }
        PngFilterType::Paeth => {
            for i in 0..cur.len() {
                let a = if i >= bpp { cur[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                out[i] = cur[i].wrapping_sub(paeth_predictor(a, b, c));
            }
        }
    }
}

/// Invert one RFC 2083 scanline filter (`filter`) from `filtered` into `out` given reconstructed `prev`.
pub fn unfilter_scanline(
    filter: PngFilterType,
    filtered: &[u8],
    prev: &[u8],
    bpp: usize,
    out: &mut [u8],
) {
    debug_assert_eq!(filtered.len(), out.len());
    debug_assert_eq!(filtered.len(), prev.len());
    match filter {
        PngFilterType::None => {
            out.copy_from_slice(filtered);
        }
        PngFilterType::Sub => {
            for i in 0..filtered.len() {
                let a = if i >= bpp { out[i - bpp] } else { 0 };
                out[i] = filtered[i].wrapping_add(a);
            }
        }
        PngFilterType::Up => {
            for ((o, &f), &p) in out.iter_mut().zip(filtered.iter()).zip(prev.iter()) {
                *o = f.wrapping_add(p);
            }
        }
        PngFilterType::Average => {
            for i in 0..filtered.len() {
                let a = if i >= bpp { out[i - bpp] } else { 0 };
                let b = prev[i];
                let avg = ((u16::from(a) + u16::from(b)) >> 1) as u8;
                out[i] = filtered[i].wrapping_add(avg);
            }
        }
        PngFilterType::Paeth => {
            for i in 0..filtered.len() {
                let a = if i >= bpp { out[i - bpp] } else { 0 };
                let b = prev[i];
                let c = if i >= bpp { prev[i - bpp] } else { 0 };
                out[i] = filtered[i].wrapping_add(paeth_predictor(a, b, c));
            }
        }
    }
}

/// Minimum-sum-of-absolute-signed-differences heuristic score for a filtered scanline.
#[inline]
pub fn scanline_sad_score(filtered: &[u8]) -> u64 {
    filtered
        .iter()
        .map(|&b| u64::from((b as i8).unsigned_abs()))
        .sum()
}

/// Compute dimensions `(pass_w, pass_h)` for an Adam7 pass `pass_idx` in `0..7`.
#[inline]
pub const fn adam7_pass_dims(width: u32, height: u32, pass_idx: usize) -> (u32, u32) {
    let (x0, y0, dx, dy) = ADAM7_PASSES[pass_idx];
    let pw = if width > x0 {
        (width - x0 - 1) / dx + 1
    } else {
        0
    };
    let ph = if height > y0 {
        (height - y0 - 1) / dy + 1
    } else {
        0
    };
    (pw, ph)
}

/// Append a single RFC 2083 PNG chunk (`len || type || payload || crc32`) to `out`.
pub fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], payload: &[u8]) {
    let len = payload.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(payload);
    let mut crc = Crc32::new();
    crc.update(&chunk_type);
    crc.update(payload);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

/// Encode a straight (unpremultiplied) RGBA8 buffer (`width * height * 4` bytes) into a
/// spec-compliant RFC 2083 PNG byte stream with full telemetry.
pub fn encode_png_pro(
    rgba: &[u8],
    width: u32,
    height: u32,
    options: &PngEncodeOptions,
) -> Result<(Vec<u8>, PngEncodeReport), PngCodecError> {
    if width == 0 || height == 0 {
        return Err(PngCodecError::InvalidDimensions { width, height });
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or(PngCodecError::InvalidDimensions { width, height })?;
    let expected_len = pixel_count
        .checked_mul(4)
        .ok_or(PngCodecError::InvalidDimensions { width, height })?;
    if rgba.len() != expected_len {
        return Err(PngCodecError::BufferLengthMismatch {
            expected: expected_len,
            actual: rgba.len(),
        });
    }

    // 1. Convert input RGBA8 into optimal (or requested) PNG sample layout + optional palette.
    let prepared = prepare_pixel_data(rgba, pixel_count, options.color_mode);
    let color_type = prepared.color_type;
    let bpp = color_type.bytes_per_pixel_8bit();

    // 2. Apply adaptive or fixed RFC 2083 scanline filtering (progressive Adam7 or sequential).
    let effective_strategy = match options.filter_strategy {
        PngFilterStrategy::AutoHeuristic => {
            if color_type == PngColorType::Indexed {
                PngFilterStrategy::Fixed(PngFilterType::None)
            } else {
                PngFilterStrategy::Adaptive
            }
        }
        other => other,
    };

    let mut filter_counts = [0usize; 5];
    let filtered_stream = if options.interlace_adam7 {
        build_adam7_filtered_stream(
            &prepared.samples,
            width,
            height,
            bpp,
            effective_strategy,
            &mut filter_counts,
        )
    } else {
        build_linear_filtered_stream(
            &prepared.samples,
            width,
            height,
            bpp,
            effective_strategy,
            &mut filter_counts,
        )
    };

    // 3. Compress filtered scanline stream with zlib framing via flate2.
    let mut encoder = ZlibEncoder::new(Vec::new(), options.compression.to_flate2());
    encoder
        .write_all(&filtered_stream)
        .map_err(|e| PngCodecError::Zlib(e.to_string()))?;
    let compressed_idat = encoder
        .finish()
        .map_err(|e| PngCodecError::Zlib(e.to_string()))?;

    // 4. Assemble RFC 2083 chunk stream in strict canonical chunk order.
    let mut out = Vec::with_capacity(compressed_idat.len() + 256);
    out.extend_from_slice(&PNG_SIGNATURE);
    let mut total_chunks = 0usize;

    // IHDR
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth = 8
    ihdr[9] = color_type as u8;
    ihdr[10] = 0; // compression = deflate
    ihdr[11] = 0; // filter method = adaptive 5-filter
    ihdr[12] = u8::from(options.interlace_adam7);
    write_png_chunk(&mut out, *b"IHDR", &ihdr);
    total_chunks += 1;

    // sRGB
    if options.emit_srgb {
        write_png_chunk(&mut out, *b"sRGB", &[options.srgb_intent as u8]);
        total_chunks += 1;
    }

    // gAMA
    if options.emit_gamma && options.gamma_x100000 > 0 {
        write_png_chunk(&mut out, *b"gAMA", &options.gamma_x100000.to_be_bytes());
        total_chunks += 1;
    }

    // pHYs
    let mut phys_ppu_x = None;
    let mut phys_ppu_y = None;
    if let (Some(dx), Some(dy)) = (options.dpi_x, options.dpi_y) {
        let px_m = dpi_to_pixels_per_meter(dx);
        let py_m = dpi_to_pixels_per_meter(dy);
        if px_m > 0 && py_m > 0 {
            let mut phys = [0u8; 9];
            phys[0..4].copy_from_slice(&px_m.to_be_bytes());
            phys[4..8].copy_from_slice(&py_m.to_be_bytes());
            phys[8] = 1; // unit specifier = meter
            write_png_chunk(&mut out, *b"pHYs", &phys);
            total_chunks += 1;
            phys_ppu_x = Some(px_m);
            phys_ppu_y = Some(py_m);
        }
    }

    // PLTE + optional tRNS (for Indexed color type)
    let mut palette_entries = 0usize;
    let mut has_trns = false;
    if let Some(plte) = &prepared.palette {
        palette_entries = plte.rgb_entries.len();
        let mut plte_bytes = Vec::with_capacity(palette_entries * 3);
        for &[r, g, b] in &plte.rgb_entries {
            plte_bytes.push(r);
            plte_bytes.push(g);
            plte_bytes.push(b);
        }
        write_png_chunk(&mut out, *b"PLTE", &plte_bytes);
        total_chunks += 1;

        if !plte.trns_alphas.is_empty() {
            write_png_chunk(&mut out, *b"tRNS", &plte.trns_alphas);
            total_chunks += 1;
            has_trns = true;
        }
    }

    // tEXt / iTXt metadata chunks
    for tc in &options.text_chunks {
        match tc {
            PngTextChunk::Text { keyword, text } => {
                validate_png_keyword(keyword)?;
                let mut payload = Vec::with_capacity(keyword.len() + 1 + text.len());
                payload.extend_from_slice(keyword.as_bytes());
                payload.push(0);
                // RFC 2083 tEXt is Latin-1; map non-Latin-1 codepoints safely to '?'.
                for ch in text.chars() {
                    let code = ch as u32;
                    if code <= 0xFF && code != 0 {
                        payload.push(code as u8);
                    } else if code != 0 {
                        payload.push(b'?');
                    }
                }
                write_png_chunk(&mut out, *b"tEXt", &payload);
                total_chunks += 1;
            }
            PngTextChunk::InternationalText {
                keyword,
                language_tag,
                translated_keyword,
                text,
            } => {
                validate_png_keyword(keyword)?;
                let mut payload = Vec::with_capacity(
                    keyword.len() + language_tag.len() + translated_keyword.len() + text.len() + 5,
                );
                payload.extend_from_slice(keyword.as_bytes());
                payload.push(0); // NUL after keyword
                payload.push(0); // compression flag = 0 (uncompressed)
                payload.push(0); // compression method = 0
                payload.extend_from_slice(language_tag.as_bytes());
                payload.push(0); // NUL after language tag
                payload.extend_from_slice(translated_keyword.as_bytes());
                payload.push(0); // NUL after translated keyword
                payload.extend_from_slice(text.as_bytes());
                write_png_chunk(&mut out, *b"iTXt", &payload);
                total_chunks += 1;
            }
        }
    }

    // IDAT (split into bounded chunks)
    let chunk_limit = options.max_idat_chunk_size.max(1024);
    let mut idat_chunks = 0usize;
    if compressed_idat.is_empty() {
        write_png_chunk(&mut out, *b"IDAT", &[]);
        idat_chunks = 1;
        total_chunks += 1;
    } else {
        for slice in compressed_idat.chunks(chunk_limit) {
            write_png_chunk(&mut out, *b"IDAT", slice);
            idat_chunks += 1;
            total_chunks += 1;
        }
    }

    // IEND
    write_png_chunk(&mut out, *b"IEND", &[]);
    total_chunks += 1;

    let raw_image_bytes = expected_len;
    let encoded_png_bytes = out.len();
    let compression_ratio = if raw_image_bytes > 0 {
        encoded_png_bytes as f64 / raw_image_bytes as f64
    } else {
        1.0
    };

    let report = PngEncodeReport {
        width,
        height,
        color_type,
        palette_entries,
        has_trns,
        adam7_interlaced: options.interlace_adam7,
        filter_counts,
        idat_chunks,
        total_chunks,
        raw_image_bytes,
        filtered_bytes: filtered_stream.len(),
        compressed_idat_bytes: compressed_idat.len(),
        encoded_png_bytes,
        compression_ratio,
        phys_ppu_x,
        phys_ppu_y,
    };

    Ok((out, report))
}

fn validate_png_keyword(keyword: &str) -> Result<(), PngCodecError> {
    let bytes = keyword.as_bytes();
    if bytes.is_empty() || bytes.len() > 79 {
        return Err(PngCodecError::InvalidKeyword(keyword.to_string()));
    }
    if bytes.first() == Some(&b' ') || bytes.last() == Some(&b' ') {
        return Err(PngCodecError::InvalidKeyword(keyword.to_string()));
    }
    let mut prev_space = false;
    for &b in bytes {
        let valid = (32..=126).contains(&b) || (161..=255).contains(&b);
        if !valid || (b == b' ' && prev_space) {
            return Err(PngCodecError::InvalidKeyword(keyword.to_string()));
        }
        prev_space = b == b' ';
    }
    Ok(())
}

// ============================================================================
// Color-Type Analysis, Auto-PLTE & Median-Cut Quantization
// ============================================================================

struct PaletteData {
    rgb_entries: Vec<[u8; 3]>,
    trns_alphas: Vec<u8>,
}

struct PreparedPixels {
    color_type: PngColorType,
    samples: Vec<u8>,
    palette: Option<PaletteData>,
}

fn prepare_pixel_data(rgba: &[u8], pixel_count: usize, mode: PngColorMode) -> PreparedPixels {
    match mode {
        PngColorMode::ForceRgba => PreparedPixels {
            color_type: PngColorType::Rgba,
            samples: rgba.to_vec(),
            palette: None,
        },
        PngColorMode::ForceRgb => {
            let mut out = Vec::with_capacity(pixel_count * 3);
            for px in rgba.as_chunks::<4>().0 {
                out.push(px[0]);
                out.push(px[1]);
                out.push(px[2]);
            }
            PreparedPixels {
                color_type: PngColorType::Rgb,
                samples: out,
                palette: None,
            }
        }
        PngColorMode::ForceGrayscale => {
            let mut out = Vec::with_capacity(pixel_count);
            for px in rgba.as_chunks::<4>().0 {
                // Rec. 709 integer luma approximation: (54*R + 183*G + 19*B + 128) >> 8.
                let y =
                    ((54 * u32::from(px[0]) + 183 * u32::from(px[1]) + 19 * u32::from(px[2]) + 128)
                        >> 8) as u8;
                out.push(y);
            }
            PreparedPixels {
                color_type: PngColorType::Grayscale,
                samples: out,
                palette: None,
            }
        }
        PngColorMode::ForceIndexed => build_indexed_pixels(rgba, pixel_count, true),
        PngColorMode::Auto => {
            let mut all_opaque = true;
            let mut all_gray = true;
            let mut unique: HashMap<[u8; 4], ()> = HashMap::new();
            let mut palette_possible = true;

            for &c in rgba.as_chunks::<4>().0 {
                if c[3] != 255 {
                    all_opaque = false;
                }
                if c[0] != c[1] || c[1] != c[2] {
                    all_gray = false;
                }
                if palette_possible {
                    unique.entry(c).or_insert(());
                    if unique.len() > 256 {
                        palette_possible = false;
                    }
                }
            }

            if all_gray && all_opaque {
                let mut out = Vec::with_capacity(pixel_count);
                for px in rgba.as_chunks::<4>().0 {
                    out.push(px[0]);
                }
                PreparedPixels {
                    color_type: PngColorType::Grayscale,
                    samples: out,
                    palette: None,
                }
            } else if palette_possible && !unique.is_empty() {
                build_exact_palette_pixels(rgba, pixel_count, unique.into_keys().collect())
            } else if all_gray {
                let mut out = Vec::with_capacity(pixel_count * 2);
                for px in rgba.as_chunks::<4>().0 {
                    out.push(px[0]);
                    out.push(px[3]);
                }
                PreparedPixels {
                    color_type: PngColorType::GrayscaleAlpha,
                    samples: out,
                    palette: None,
                }
            } else if all_opaque {
                let mut out = Vec::with_capacity(pixel_count * 3);
                for px in rgba.as_chunks::<4>().0 {
                    out.push(px[0]);
                    out.push(px[1]);
                    out.push(px[2]);
                }
                PreparedPixels {
                    color_type: PngColorType::Rgb,
                    samples: out,
                    palette: None,
                }
            } else {
                PreparedPixels {
                    color_type: PngColorType::Rgba,
                    samples: rgba.to_vec(),
                    palette: None,
                }
            }
        }
    }
}

fn build_exact_palette_pixels(
    rgba: &[u8],
    pixel_count: usize,
    mut colors: Vec<[u8; 4]>,
) -> PreparedPixels {
    // Sort translucent entries first so `tRNS` is maximally compact, then deterministic RGB order.
    colors.sort_by_key(|&[r, g, b, a]| (a, r, g, b));
    let mut index_map: HashMap<[u8; 4], u8> = HashMap::with_capacity(colors.len());
    let mut rgb_entries = Vec::with_capacity(colors.len());
    let mut last_non_opaque = None;

    for (idx, &[r, g, b, a]) in colors.iter().enumerate() {
        index_map.insert([r, g, b, a], idx as u8);
        rgb_entries.push([r, g, b]);
        if a < 255 {
            last_non_opaque = Some(idx);
        }
    }

    let trns_alphas = match last_non_opaque {
        Some(last_idx) => colors[..=last_idx].iter().map(|c| c[3]).collect(),
        None => Vec::new(),
    };

    let mut samples = Vec::with_capacity(pixel_count);
    for &key in rgba.as_chunks::<4>().0 {
        let idx = index_map.get(&key).copied().unwrap_or(0);
        samples.push(idx);
    }

    PreparedPixels {
        color_type: PngColorType::Indexed,
        samples,
        palette: Some(PaletteData {
            rgb_entries,
            trns_alphas,
        }),
    }
}

fn build_indexed_pixels(
    rgba: &[u8],
    pixel_count: usize,
    allow_lossy_quant: bool,
) -> PreparedPixels {
    let mut hist: BTreeMap<[u8; 4], u64> = BTreeMap::new();
    for &px in rgba.as_chunks::<4>().0 {
        *hist.entry(px).or_insert(0) += 1;
    }
    if hist.len() <= 256 || !allow_lossy_quant {
        let colors: Vec<[u8; 4]> = hist.into_keys().take(256).collect();
        return build_exact_palette_pixels(rgba, pixel_count, colors);
    }

    // Median-cut quantization in RGBA space down to <= 256 representative palette colors.
    let entries: Vec<([u8; 4], u64)> = hist.into_iter().collect();
    let palette_rgba = median_cut_quantize(entries, 256);

    let mut rgb_entries = Vec::with_capacity(palette_rgba.len());
    let mut last_non_opaque = None;
    for (idx, &[r, g, b, a]) in palette_rgba.iter().enumerate() {
        rgb_entries.push([r, g, b]);
        if a < 255 {
            last_non_opaque = Some(idx);
        }
    }
    let trns_alphas = match last_non_opaque {
        Some(last_idx) => palette_rgba[..=last_idx].iter().map(|c| c[3]).collect(),
        None => Vec::new(),
    };

    let mut nearest_cache: HashMap<[u8; 4], u8> = HashMap::new();
    let mut samples = Vec::with_capacity(pixel_count);
    for &key in rgba.as_chunks::<4>().0 {
        let idx = *nearest_cache
            .entry(key)
            .or_insert_with(|| find_nearest_palette_entry(key, &palette_rgba));
        samples.push(idx);
    }

    PreparedPixels {
        color_type: PngColorType::Indexed,
        samples,
        palette: Some(PaletteData {
            rgb_entries,
            trns_alphas,
        }),
    }
}

fn median_cut_quantize(initial: Vec<([u8; 4], u64)>, max_colors: usize) -> Vec<[u8; 4]> {
    let mut buckets: Vec<Vec<([u8; 4], u64)>> = vec![initial];

    while buckets.len() < max_colors {
        let mut best_bucket_idx = None;
        let mut best_range = 0u8;
        let mut best_axis = 0usize;

        for (idx, bucket) in buckets.iter().enumerate() {
            if bucket.len() <= 1 {
                continue;
            }
            let (axis, range) = widest_channel_range(bucket);
            if range > best_range {
                best_range = range;
                best_axis = axis;
                best_bucket_idx = Some(idx);
            }
        }

        let Some(split_idx) = best_bucket_idx else {
            break;
        };

        let mut bucket = buckets.swap_remove(split_idx);
        bucket.sort_by_key(|(c, _)| c[best_axis]);
        let total_weight: u64 = bucket.iter().map(|(_, w)| *w).sum();
        let half = total_weight / 2;
        let mut acc = 0u64;
        let mut split_at = 1usize;
        for (i, (_, w)) in bucket.iter().enumerate() {
            acc += *w;
            if acc >= half && i + 1 < bucket.len() {
                split_at = (i + 1).max(1);
                break;
            }
        }
        let right = bucket.split_off(split_at);
        buckets.push(bucket);
        buckets.push(right);
    }

    let mut palette: Vec<[u8; 4]> = buckets
        .into_iter()
        .filter(|b| !b.is_empty())
        .map(|b| weighted_bucket_mean(&b))
        .collect();
    palette.sort_by_key(|&[r, g, b, a]| (a, r, g, b));
    palette.dedup();
    if palette.is_empty() {
        palette.push([0, 0, 0, 255]);
    }
    palette
}

fn widest_channel_range(bucket: &[([u8; 4], u64)]) -> (usize, u8) {
    let mut mins = [255u8; 4];
    let mut maxs = [0u8; 4];
    for (c, _) in bucket {
        for ch in 0..4 {
            mins[ch] = mins[ch].min(c[ch]);
            maxs[ch] = maxs[ch].max(c[ch]);
        }
    }
    let mut best_axis = 0usize;
    let mut best_range = 0u8;
    for ch in 0..4 {
        let r = maxs[ch].saturating_sub(mins[ch]);
        if r > best_range {
            best_range = r;
            best_axis = ch;
        }
    }
    (best_axis, best_range)
}

fn weighted_bucket_mean(bucket: &[([u8; 4], u64)]) -> [u8; 4] {
    let mut sums = [0u128; 4];
    let mut total = 0u128;
    for &(c, w) in bucket {
        let w128 = u128::from(w);
        sums[0] += u128::from(c[0]) * w128;
        sums[1] += u128::from(c[1]) * w128;
        sums[2] += u128::from(c[2]) * w128;
        sums[3] += u128::from(c[3]) * w128;
        total += w128;
    }
    if total == 0 {
        return [0, 0, 0, 255];
    }
    let half = total >> 1;
    [
        ((sums[0] + half) / total).min(255) as u8,
        ((sums[1] + half) / total).min(255) as u8,
        ((sums[2] + half) / total).min(255) as u8,
        ((sums[3] + half) / total).min(255) as u8,
    ]
}

fn find_nearest_palette_entry(px: [u8; 4], palette: &[[u8; 4]]) -> u8 {
    let mut best_idx = 0usize;
    let mut best_dist = u32::MAX;
    for (idx, &cand) in palette.iter().enumerate() {
        let dr = i32::from(px[0]) - i32::from(cand[0]);
        let dg = i32::from(px[1]) - i32::from(cand[1]);
        let db = i32::from(px[2]) - i32::from(cand[2]);
        let da = i32::from(px[3]) - i32::from(cand[3]);
        let dist = (dr * dr + dg * dg + db * db + da * da) as u32;
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
            if dist == 0 {
                break;
            }
        }
    }
    best_idx as u8
}

// ============================================================================
// Scanline Filtering (Sequential & Adam7 Progressive Interlacing)
// ============================================================================

fn filter_row_adaptive(
    cur: &[u8],
    prev: &[u8],
    bpp: usize,
    strategy: PngFilterStrategy,
    scratch: &mut [Vec<u8>; 5],
    out: &mut Vec<u8>,
    filter_counts: &mut [usize; 5],
) {
    let row_bytes = cur.len();
    match strategy {
        PngFilterStrategy::Fixed(ft) => {
            let buf = &mut scratch[ft.index()];
            buf.resize(row_bytes, 0);
            filter_scanline(ft, cur, prev, bpp, buf);
            out.push(ft as u8);
            out.extend_from_slice(buf);
            filter_counts[ft.index()] += 1;
        }
        PngFilterStrategy::Adaptive | PngFilterStrategy::AutoHeuristic => {
            let mut best_ft = PngFilterType::None;
            let mut best_score = u64::MAX;
            for ft in PngFilterType::ALL {
                let buf = &mut scratch[ft.index()];
                buf.resize(row_bytes, 0);
                filter_scanline(ft, cur, prev, bpp, buf);
                let score = scanline_sad_score(buf);
                if score < best_score {
                    best_score = score;
                    best_ft = ft;
                    if score == 0 {
                        break;
                    }
                }
            }
            out.push(best_ft as u8);
            out.extend_from_slice(&scratch[best_ft.index()]);
            filter_counts[best_ft.index()] += 1;
        }
    }
}

fn build_linear_filtered_stream(
    samples: &[u8],
    width: u32,
    height: u32,
    bpp: usize,
    strategy: PngFilterStrategy,
    filter_counts: &mut [usize; 5],
) -> Vec<u8> {
    let row_bytes = width as usize * bpp;
    let h = height as usize;
    let mut out = Vec::with_capacity(h * (row_bytes + 1));
    let zero_row = vec![0u8; row_bytes];
    let mut scratch: [Vec<u8>; 5] = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    for y in 0..h {
        let cur = &samples[y * row_bytes..(y + 1) * row_bytes];
        let prev = if y == 0 {
            &zero_row[..]
        } else {
            &samples[(y - 1) * row_bytes..y * row_bytes]
        };
        filter_row_adaptive(
            cur,
            prev,
            bpp,
            strategy,
            &mut scratch,
            &mut out,
            filter_counts,
        );
    }

    out
}

fn build_adam7_filtered_stream(
    samples: &[u8],
    width: u32,
    height: u32,
    bpp: usize,
    strategy: PngFilterStrategy,
    filter_counts: &mut [usize; 5],
) -> Vec<u8> {
    let full_stride = width as usize * bpp;
    let mut out =
        Vec::with_capacity((width as usize * height as usize * bpp) + height as usize * 7);
    let mut scratch: [Vec<u8>; 5] = [Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()];

    for (pass_idx, &(x0, y0, dx, dy)) in ADAM7_PASSES.iter().enumerate() {
        let (pw, ph) = adam7_pass_dims(width, height, pass_idx);
        if pw == 0 || ph == 0 {
            continue;
        }
        let pass_row_bytes = pw as usize * bpp;
        let mut prev_row = vec![0u8; pass_row_bytes];
        let mut cur_row = vec![0u8; pass_row_bytes];

        for py in 0..ph {
            let src_y = (y0 + py * dy) as usize;
            let src_row_off = src_y * full_stride;
            for px in 0..pw {
                let src_x = (x0 + px * dx) as usize;
                let s_off = src_row_off + src_x * bpp;
                let d_off = px as usize * bpp;
                cur_row[d_off..d_off + bpp].copy_from_slice(&samples[s_off..s_off + bpp]);
            }
            filter_row_adaptive(
                &cur_row,
                &prev_row,
                bpp,
                strategy,
                &mut scratch,
                &mut out,
                filter_counts,
            );
            std::mem::swap(&mut prev_row, &mut cur_row);
        }
    }

    out
}

// ============================================================================
// Pure-Rust PNG Chunk Inspector & Full RFC 2083 Decoder (for Verification)
// ============================================================================

/// Parsed raw PNG chunk verified against its IEEE 802.3 CRC32.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPngChunk {
    pub chunk_type: [u8; 4],
    pub data: Vec<u8>,
    pub crc: u32,
}

impl ParsedPngChunk {
    pub fn type_str(&self) -> String {
        String::from_utf8_lossy(&self.chunk_type).into_owned()
    }
}

/// Decoded PNG image and parsed metadata chunks produced by [`decode_png_pro`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPngPro {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color_type: PngColorType,
    pub interlaced_adam7: bool,
    pub rgba8: Vec<u8>,
    pub srgb_intent: Option<SrgbIntent>,
    pub gamma_x100000: Option<u32>,
    pub phys_ppu_x: Option<u32>,
    pub phys_ppu_y: Option<u32>,
    pub phys_unit: Option<u8>,
    pub palette_entries: usize,
    pub text_chunks: Vec<PngTextChunk>,
    pub chunk_types: Vec<[u8; 4]>,
}

/// Parse and CRC-verify all PNG chunks from `bytes`.
pub fn parse_png_chunks(bytes: &[u8]) -> Result<Vec<ParsedPngChunk>, PngCodecError> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIGNATURE {
        return Err(PngCodecError::InvalidSignature);
    }
    let mut pos = 8usize;
    let mut chunks = Vec::new();
    while pos < bytes.len() {
        if pos + 12 > bytes.len() {
            return Err(PngCodecError::Truncated(pos));
        }
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let chunk_type = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or(PngCodecError::Truncated(pos))?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or(PngCodecError::Truncated(pos))?;
        if crc_end > bytes.len() {
            return Err(PngCodecError::Truncated(pos));
        }
        let data = &bytes[data_start..data_end];
        let expected_crc = u32::from_be_bytes([
            bytes[data_end],
            bytes[data_end + 1],
            bytes[data_end + 2],
            bytes[data_end + 3],
        ]);
        let mut crc = Crc32::new();
        crc.update(&chunk_type);
        crc.update(data);
        let computed = crc.finalize();
        if computed != expected_crc {
            return Err(PngCodecError::CrcMismatch {
                chunk_type: String::from_utf8_lossy(&chunk_type).into_owned(),
                expected: expected_crc,
                computed,
            });
        }
        chunks.push(ParsedPngChunk {
            chunk_type,
            data: data.to_vec(),
            crc: expected_crc,
        });
        pos = crc_end;
        if chunk_type == *b"IEND" {
            break;
        }
    }
    Ok(chunks)
}

/// Pure-Rust RFC 2083 PNG decoder supporting 8-bit Grayscale, RGB, Indexed (`PLTE`/`tRNS`),
/// GrayscaleAlpha, RGBA, all 5 scanline filters, and Adam7 progressive interlacing.
pub fn decode_png_pro(bytes: &[u8]) -> Result<DecodedPngPro, PngCodecError> {
    let chunks = parse_png_chunks(bytes)?;
    let first = chunks.first().ok_or(PngCodecError::Truncated(8))?;
    if first.chunk_type != *b"IHDR" || first.data.len() != 13 {
        return Err(PngCodecError::MalformedChunk {
            chunk_type: "IHDR".into(),
            detail: "missing or invalid 13-byte IHDR".into(),
        });
    }

    let width = u32::from_be_bytes([first.data[0], first.data[1], first.data[2], first.data[3]]);
    let height = u32::from_be_bytes([first.data[4], first.data[5], first.data[6], first.data[7]]);
    let bit_depth = first.data[8];
    let color_type = PngColorType::from_u8(first.data[9]).ok_or_else(|| {
        PngCodecError::Unsupported(format!("unsupported color type {}", first.data[9]))
    })?;
    let compression = first.data[10];
    let filter_method = first.data[11];
    let interlace = first.data[12];

    if width == 0 || height == 0 {
        return Err(PngCodecError::InvalidDimensions { width, height });
    }
    if bit_depth != 8 {
        return Err(PngCodecError::Unsupported(format!(
            "bit depth {bit_depth} (only 8-bit supported by decode_png_pro)"
        )));
    }
    if compression != 0 || filter_method != 0 || interlace > 1 {
        return Err(PngCodecError::MalformedChunk {
            chunk_type: "IHDR".into(),
            detail: format!("invalid flags ({compression}, {filter_method}, {interlace})"),
        });
    }

    let interlaced_adam7 = interlace == 1;
    let mut srgb_intent = None;
    let mut gamma_x100000 = None;
    let mut phys_ppu_x = None;
    let mut phys_ppu_y = None;
    let mut phys_unit = None;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut text_chunks = Vec::new();
    let mut idat_stream = Vec::new();
    let mut chunk_types = Vec::with_capacity(chunks.len());

    for ch in &chunks {
        chunk_types.push(ch.chunk_type);
        match &ch.chunk_type {
            b"sRGB" => {
                if ch.data.len() == 1 {
                    srgb_intent = SrgbIntent::from_u8(ch.data[0]);
                }
            }
            b"gAMA" => {
                if ch.data.len() == 4 {
                    gamma_x100000 = Some(u32::from_be_bytes([
                        ch.data[0], ch.data[1], ch.data[2], ch.data[3],
                    ]));
                }
            }
            b"pHYs" => {
                if ch.data.len() == 9 {
                    phys_ppu_x = Some(u32::from_be_bytes([
                        ch.data[0], ch.data[1], ch.data[2], ch.data[3],
                    ]));
                    phys_ppu_y = Some(u32::from_be_bytes([
                        ch.data[4], ch.data[5], ch.data[6], ch.data[7],
                    ]));
                    phys_unit = Some(ch.data[8]);
                }
            }
            b"PLTE" => {
                if !ch.data.len().is_multiple_of(3) || ch.data.is_empty() || ch.data.len() > 256 * 3
                {
                    return Err(PngCodecError::MalformedChunk {
                        chunk_type: "PLTE".into(),
                        detail: format!("invalid PLTE length {}", ch.data.len()),
                    });
                }
                palette = ch.data.as_chunks::<3>().0.to_vec();
            }
            b"tRNS" => {
                trns = ch.data.clone();
            }
            b"tEXt" => {
                if let Some(nul) = ch.data.iter().position(|&b| b == 0) {
                    let kw = String::from_utf8_lossy(&ch.data[..nul]).into_owned();
                    let val = ch.data[nul + 1..]
                        .iter()
                        .map(|&b| char::from(b))
                        .collect::<String>();
                    text_chunks.push(PngTextChunk::Text {
                        keyword: kw,
                        text: val,
                    });
                }
            }
            b"iTXt" => {
                if let Some(parsed) = parse_itxt_payload(&ch.data) {
                    text_chunks.push(parsed);
                }
            }
            b"IDAT" => {
                idat_stream.extend_from_slice(&ch.data);
            }
            _ => {}
        }
    }

    let mut decoder = ZlibDecoder::new(idat_stream.as_slice());
    let mut inflated = Vec::new();
    decoder
        .read_to_end(&mut inflated)
        .map_err(|e| PngCodecError::Zlib(e.to_string()))?;

    let bpp = color_type.bytes_per_pixel_8bit();
    let raw_samples = if interlaced_adam7 {
        deinterlace_adam7(&inflated, width, height, bpp)?
    } else {
        unfilter_linear(&inflated, width, height, bpp)?
    };

    let rgba8 = expand_samples_to_rgba8(&raw_samples, color_type, &palette, &trns)?;

    Ok(DecodedPngPro {
        width,
        height,
        bit_depth,
        color_type,
        interlaced_adam7,
        rgba8,
        srgb_intent,
        gamma_x100000,
        phys_ppu_x,
        phys_ppu_y,
        phys_unit,
        palette_entries: palette.len(),
        text_chunks,
        chunk_types,
    })
}

fn parse_itxt_payload(data: &[u8]) -> Option<PngTextChunk> {
    let k_end = data.iter().position(|&b| b == 0)?;
    let keyword = String::from_utf8_lossy(&data[..k_end]).into_owned();
    if k_end + 3 > data.len() {
        return None;
    }
    let comp_flag = data[k_end + 1];
    let rest = &data[k_end + 3..];
    let lang_end = rest.iter().position(|&b| b == 0)?;
    let language_tag = String::from_utf8_lossy(&rest[..lang_end]).into_owned();
    let rest2 = &rest[lang_end + 1..];
    let tk_end = rest2.iter().position(|&b| b == 0)?;
    let translated_keyword = String::from_utf8_lossy(&rest2[..tk_end]).into_owned();
    let text_bytes = &rest2[tk_end + 1..];
    let text = if comp_flag == 1 {
        let mut z = ZlibDecoder::new(text_bytes);
        let mut out = Vec::new();
        z.read_to_end(&mut out).ok()?;
        String::from_utf8_lossy(&out).into_owned()
    } else {
        String::from_utf8_lossy(text_bytes).into_owned()
    };
    Some(PngTextChunk::InternationalText {
        keyword,
        language_tag,
        translated_keyword,
        text,
    })
}

fn unfilter_linear(
    inflated: &[u8],
    width: u32,
    height: u32,
    bpp: usize,
) -> Result<Vec<u8>, PngCodecError> {
    let row_bytes = width as usize * bpp;
    let expected = height as usize * (row_bytes + 1);
    if inflated.len() < expected {
        return Err(PngCodecError::MalformedChunk {
            chunk_type: "IDAT".into(),
            detail: format!("inflated stream too short: {} < {expected}", inflated.len()),
        });
    }
    let mut out = vec![0u8; height as usize * row_bytes];
    let zero_row = vec![0u8; row_bytes];
    let mut pos = 0usize;

    for y in 0..(height as usize) {
        let ft =
            PngFilterType::from_u8(inflated[pos]).ok_or_else(|| PngCodecError::MalformedChunk {
                chunk_type: "IDAT".into(),
                detail: format!("invalid scanline filter byte {}", inflated[pos]),
            })?;
        pos += 1;
        let filtered_row = &inflated[pos..pos + row_bytes];
        pos += row_bytes;

        let cur_start = y * row_bytes;
        if y == 0 {
            unfilter_scanline(
                ft,
                filtered_row,
                &zero_row,
                bpp,
                &mut out[cur_start..cur_start + row_bytes],
            );
        } else {
            let (before, after) = out.split_at_mut(cur_start);
            let prev_row = &before[cur_start - row_bytes..cur_start];
            let cur_row = &mut after[..row_bytes];
            unfilter_scanline(ft, filtered_row, prev_row, bpp, cur_row);
        }
    }

    Ok(out)
}

fn deinterlace_adam7(
    inflated: &[u8],
    width: u32,
    height: u32,
    bpp: usize,
) -> Result<Vec<u8>, PngCodecError> {
    let full_stride = width as usize * bpp;
    let mut out = vec![0u8; height as usize * full_stride];
    let mut pos = 0usize;

    for (pass_idx, &(x0, y0, dx, dy)) in ADAM7_PASSES.iter().enumerate() {
        let (pw, ph) = adam7_pass_dims(width, height, pass_idx);
        if pw == 0 || ph == 0 {
            continue;
        }
        let pass_row_bytes = pw as usize * bpp;
        let mut prev_row = vec![0u8; pass_row_bytes];
        let mut cur_row = vec![0u8; pass_row_bytes];

        for py in 0..ph {
            if pos + 1 + pass_row_bytes > inflated.len() {
                return Err(PngCodecError::MalformedChunk {
                    chunk_type: "IDAT".into(),
                    detail: format!("truncated Adam7 pass {pass_idx} row {py}"),
                });
            }
            let ft = PngFilterType::from_u8(inflated[pos]).ok_or_else(|| {
                PngCodecError::MalformedChunk {
                    chunk_type: "IDAT".into(),
                    detail: format!("invalid Adam7 filter byte {}", inflated[pos]),
                }
            })?;
            pos += 1;
            let filtered = &inflated[pos..pos + pass_row_bytes];
            pos += pass_row_bytes;

            unfilter_scanline(ft, filtered, &prev_row, bpp, &mut cur_row);

            let dst_y = (y0 + py * dy) as usize;
            let dst_row_off = dst_y * full_stride;
            for px in 0..pw {
                let dst_x = (x0 + px * dx) as usize;
                let s_off = px as usize * bpp;
                let d_off = dst_row_off + dst_x * bpp;
                out[d_off..d_off + bpp].copy_from_slice(&cur_row[s_off..s_off + bpp]);
            }

            std::mem::swap(&mut prev_row, &mut cur_row);
        }
    }

    Ok(out)
}

fn expand_samples_to_rgba8(
    samples: &[u8],
    color_type: PngColorType,
    palette: &[[u8; 3]],
    trns: &[u8],
) -> Result<Vec<u8>, PngCodecError> {
    match color_type {
        PngColorType::Rgba => Ok(samples.to_vec()),
        PngColorType::Rgb => {
            let mut out = Vec::with_capacity((samples.len() / 3) * 4);
            for px in samples.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            Ok(out)
        }
        PngColorType::Grayscale => {
            let mut out = Vec::with_capacity(samples.len() * 4);
            for &g in samples {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            Ok(out)
        }
        PngColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((samples.len() / 2) * 4);
            for px in samples.as_chunks::<2>().0 {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            Ok(out)
        }
        PngColorType::Indexed => {
            if palette.is_empty() {
                return Err(PngCodecError::MalformedChunk {
                    chunk_type: "PLTE".into(),
                    detail: "indexed PNG missing PLTE chunk".into(),
                });
            }
            let mut out = Vec::with_capacity(samples.len() * 4);
            for &idx in samples {
                let i = idx as usize;
                let &[r, g, b] = palette
                    .get(i)
                    .ok_or_else(|| PngCodecError::MalformedChunk {
                        chunk_type: "IDAT".into(),
                        detail: format!("palette index {i} out of bounds ({})", palette.len()),
                    })?;
                let a = trns.get(i).copied().unwrap_or(255);
                out.extend_from_slice(&[r, g, b, a]);
            }
            Ok(out)
        }
    }
}

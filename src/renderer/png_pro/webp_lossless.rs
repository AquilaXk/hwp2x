//! Pure-Rust WebP Lossless (`VP8L`) bitstream encoder & decoder subset plus
//! PNM/PPM/PGM/PAM fast debug exporter & parser.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! Implements the WebP Lossless (`VP8L`) specification:
//! - RIFF `WEBP` / `VP8L` container framing (including even-byte RIFF padding).
//! - LSB-first bit writer/reader with bit-reversed canonical Huffman prefix codes
//!   (both 1/2-symbol Simple codes and length-limited <= 15-bit Normal codes with
//!   Kraft-exact RLE code-length encoding).
//! - VP8L image transforms:
//!   - **Subtract-Green** (`type = 2`) forward & inverse.
//!   - **Predictor** (`type = 0`, all 14 spatial predictors `0..=13` with subsampled block mode map)
//!     forward & inverse.
//!   - **Cross-Color** (`type = 1`) and **Color-Indexing** (`type = 3`) inverse support in decoder.
//! - **Color Cache** (`1..=11` hash bits using multiplier `0x1e35_a7bd`) and **LZ77** backward
//!   references with 2D distance map (`DISTANCE_MAP[120]`).
//! - Fast **PNM** (`P5` PGM, `P6` PPM, `P7` PAM RGBA, `P3` ASCII PPM) debug exporter & parser.

use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use thiserror::Error;

/// WebP Lossless (`VP8L`) bitstream signature byte (`0x2F`).
pub const VP8L_SIGNATURE: u8 = 0x2F;

/// Maximum image dimension supported by the 14-bit VP8L header (`16384`).
pub const VP8L_MAX_DIM: u32 = 16_384;

/// Maximum canonical Huffman code length permitted in VP8L (`15` bits).
pub const VP8L_MAX_HUFFMAN_BITS: usize = 15;

/// Number of literal symbols per channel (`256`).
const NUM_LITERAL_CODES: usize = 256;

/// Number of LZ77 length prefix codes (`24`).
const NUM_LENGTH_CODES: usize = 24;

/// Number of LZ77 distance prefix codes (`40`).
const NUM_DISTANCE_CODES: usize = 40;

/// Multiplier constant for the VP8L ARGB color cache hash.
const COLOR_CACHE_HASH_MUL: u32 = 0x1e35_a7bd;

/// Canonical VP8L code-length-code permutation order (19 entries).
const CODE_LENGTH_CODE_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// VP8L 2D distance mapping table for distance codes `1..=120`: `(xi, yi)` offsets
/// where `dist = yi * width + xi` (clamped to `>= 1`).
const DISTANCE_MAP: [(i8, i8); 120] = [
    (0, 1),
    (1, 0),
    (1, 1),
    (-1, 1),
    (0, 2),
    (2, 0),
    (1, 2),
    (-1, 2),
    (2, 1),
    (-2, 1),
    (2, 2),
    (-2, 2),
    (0, 3),
    (3, 0),
    (1, 3),
    (-1, 3),
    (3, 1),
    (-3, 1),
    (2, 3),
    (-2, 3),
    (3, 2),
    (-3, 2),
    (0, 4),
    (4, 0),
    (1, 4),
    (-1, 4),
    (4, 1),
    (-4, 1),
    (3, 3),
    (-3, 3),
    (2, 4),
    (-2, 4),
    (4, 2),
    (-4, 2),
    (0, 5),
    (3, 4),
    (-3, 4),
    (4, 3),
    (-4, 3),
    (5, 0),
    (1, 5),
    (-1, 5),
    (5, 1),
    (-5, 1),
    (2, 5),
    (-2, 5),
    (5, 2),
    (-5, 2),
    (4, 4),
    (-4, 4),
    (3, 5),
    (-3, 5),
    (5, 3),
    (-5, 3),
    (0, 6),
    (6, 0),
    (1, 6),
    (-1, 6),
    (6, 1),
    (-6, 1),
    (2, 6),
    (-2, 6),
    (6, 2),
    (-6, 2),
    (4, 5),
    (-4, 5),
    (5, 4),
    (-5, 4),
    (3, 6),
    (-3, 6),
    (6, 3),
    (-6, 3),
    (0, 7),
    (7, 0),
    (1, 7),
    (-1, 7),
    (5, 5),
    (-5, 5),
    (7, 1),
    (-7, 1),
    (4, 6),
    (-4, 6),
    (6, 4),
    (-6, 4),
    (2, 7),
    (-2, 7),
    (7, 2),
    (-7, 2),
    (3, 7),
    (-3, 7),
    (7, 3),
    (-7, 3),
    (5, 6),
    (-5, 6),
    (6, 5),
    (-6, 5),
    (8, 0),
    (4, 7),
    (-4, 7),
    (7, 4),
    (-7, 4),
    (8, 1),
    (8, 2),
    (6, 6),
    (-6, 6),
    (8, 3),
    (5, 7),
    (-5, 7),
    (7, 5),
    (-7, 5),
    (8, 4),
    (6, 7),
    (-6, 7),
    (7, 6),
    (-7, 6),
    (8, 5),
    (7, 7),
    (-7, 7),
    (8, 6),
    (8, 7),
];

/// Errors produced by WebP Lossless (`VP8L`) or PNM encoding/decoding.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum WebpCodecError {
    #[error("invalid image dimensions {width}x{height} (must be 1..={VP8L_MAX_DIM})")]
    InvalidDimensions { width: u32, height: u32 },

    #[error("RGBA buffer length mismatch: expected {expected} bytes, got {actual}")]
    BufferLengthMismatch { expected: usize, actual: usize },

    #[error("invalid RIFF/WEBP/VP8L container: {0}")]
    InvalidContainer(String),

    #[error("malformed VP8L bitstream: {0}")]
    MalformedBitstream(String),

    #[error("unexpected end of bitstream")]
    UnexpectedEof,

    #[error("malformed PNM stream: {0}")]
    MalformedPnm(String),
}

/// Configuration for [`encode_webp_lossless`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebpLosslessConfig {
    /// Apply Subtract-Green transform (`r -= g`, `b -= g`) before entropy coding.
    pub subtract_green: bool,
    /// Apply spatial Predictor transform (all 14 modes per block) before entropy coding.
    pub use_predictor: bool,
    /// Block size exponent for Predictor transform (`2..=9`, e.g., `3` → 8×8 blocks).
    pub predictor_size_bits: u8,
    /// Color cache hash bits (`0` disables cache, `1..=11` enables `2^bits` ARGB cache entries).
    pub color_cache_bits: u8,
    /// Enable LZ77 backward-reference matching for repeated runs and 2D patterns.
    pub enable_lz77: bool,
}

impl Default for WebpLosslessConfig {
    fn default() -> Self {
        Self {
            subtract_green: true,
            use_predictor: true,
            predictor_size_bits: 3,
            color_cache_bits: 6,
            enable_lz77: true,
        }
    }
}

/// Telemetry returned by [`encode_webp_lossless`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebpEncodeReport {
    pub width: u32,
    pub height: u32,
    pub alpha_used: bool,
    pub subtract_green: bool,
    pub predictor_used: bool,
    pub color_cache_bits: u8,
    pub lz77_matches: usize,
    pub cache_hits: usize,
    pub literal_pixels: usize,
    pub raw_rgba_bytes: usize,
    pub encoded_webp_bytes: usize,
    pub compression_ratio: f64,
}

/// Decoded WebP Lossless (`VP8L`) image returned by [`decode_webp_lossless`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedWebpLossless {
    pub width: u32,
    pub height: u32,
    pub alpha_used: bool,
    pub rgba8: Vec<u8>,
}

// ============================================================================
// LSB-First Bitstream Writer & Reader
// ============================================================================

#[derive(Debug, Default)]
struct BitWriterLsb {
    bytes: Vec<u8>,
    bit_buf: u64,
    bit_count: u32,
}

impl BitWriterLsb {
    fn with_capacity(cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, value: u32, nbits: u32) {
        if nbits == 0 {
            return;
        }
        debug_assert!(nbits <= 32);
        let mask = if nbits == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << nbits) - 1
        };
        self.bit_buf |= (u64::from(value) & mask) << self.bit_count;
        self.bit_count += nbits;
        while self.bit_count >= 8 {
            self.bytes.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_count > 0 {
            self.bytes.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf = 0;
            self.bit_count = 0;
        }
        self.bytes
    }
}

#[derive(Debug)]
struct BitReaderLsb<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_count: u32,
}

impl<'a> BitReaderLsb<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        while self.bit_count <= 56 && self.byte_pos < self.data.len() {
            self.bit_buf |= u64::from(self.data[self.byte_pos]) << self.bit_count;
            self.byte_pos += 1;
            self.bit_count += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, nbits: u32) -> Result<u32, WebpCodecError> {
        if nbits == 0 {
            return Ok(0);
        }
        if self.bit_count < nbits {
            self.refill();
            if self.bit_count < nbits {
                return Err(WebpCodecError::UnexpectedEof);
            }
        }
        let mask = if nbits == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << nbits) - 1
        };
        let val = (self.bit_buf & mask) as u32;
        self.bit_buf >>= nbits;
        self.bit_count -= nbits;
        Ok(val)
    }

    #[inline]
    fn peek_bits(&mut self, nbits: u32) -> u32 {
        if self.bit_count < nbits {
            self.refill();
        }
        let mask = if nbits == 32 {
            u64::from(u32::MAX)
        } else {
            (1u64 << nbits) - 1
        };
        (self.bit_buf & mask) as u32
    }

    #[inline]
    fn consume_bits(&mut self, nbits: u32) -> Result<(), WebpCodecError> {
        if self.bit_count < nbits {
            self.refill();
            if self.bit_count < nbits {
                return Err(WebpCodecError::UnexpectedEof);
            }
        }
        self.bit_buf >>= nbits;
        self.bit_count -= nbits;
        Ok(())
    }
}

// ============================================================================
// ARGB Pixel Packing, Color Cache & VP8L Predictors
// ============================================================================

/// Pack `[r, g, b, a]` into WebP internal `0xAARRGGBB` `u32`.
#[inline(always)]
const fn pack_argb(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline(always)]
const fn unpack_argb(argb: u32) -> (u8, u8, u8, u8) {
    (
        ((argb >> 16) & 0xFF) as u8,
        ((argb >> 8) & 0xFF) as u8,
        (argb & 0xFF) as u8,
        ((argb >> 24) & 0xFF) as u8,
    )
}

#[inline(always)]
const fn add_pixels(a: u32, b: u32) -> u32 {
    let alpha_and_green = (a & 0xFF00_FF00).wrapping_add(b & 0xFF00_FF00) & 0xFF00_FF00;
    let red_and_blue = (a & 0x00FF_00FF).wrapping_add(b & 0x00FF_00FF) & 0x00FF_00FF;
    alpha_and_green | red_and_blue
}

#[inline(always)]
const fn sub_pixels(a: u32, b: u32) -> u32 {
    let (ar, ag, ab, aa) = unpack_argb(a);
    let (br, bg, bb, ba) = unpack_argb(b);
    pack_argb(
        ar.wrapping_sub(br),
        ag.wrapping_sub(bg),
        ab.wrapping_sub(bb),
        aa.wrapping_sub(ba),
    )
}

#[inline(always)]
const fn average2_argb(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xFEFE_FEFE) >> 1) + (a & b)
}

#[inline(always)]
const fn clamp_i32_u8(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

#[inline(always)]
const fn clamp_add_subtract_full(a: u32, b: u32, c: u32) -> u32 {
    let (ar, ag, ab, aa) = unpack_argb(a);
    let (br, bg, bb, ba) = unpack_argb(b);
    let (cr, cg, cb, ca) = unpack_argb(c);
    pack_argb(
        clamp_i32_u8(ar as i32 + br as i32 - cr as i32),
        clamp_i32_u8(ag as i32 + bg as i32 - cg as i32),
        clamp_i32_u8(ab as i32 + bb as i32 - cb as i32),
        clamp_i32_u8(aa as i32 + ba as i32 - ca as i32),
    )
}

#[inline(always)]
const fn clamp_add_subtract_half(a: u32, b: u32) -> u32 {
    let (ar, ag, ab, aa) = unpack_argb(a);
    let (br, bg, bb, ba) = unpack_argb(b);
    pack_argb(
        clamp_i32_u8(ar as i32 + ((ar as i32 - br as i32) / 2)),
        clamp_i32_u8(ag as i32 + ((ag as i32 - bg as i32) / 2)),
        clamp_i32_u8(ab as i32 + ((ab as i32 - bb as i32) / 2)),
        clamp_i32_u8(aa as i32 + ((aa as i32 - ba as i32) / 2)),
    )
}

#[inline(always)]
const fn select_predictor(l: u32, t: u32, tl: u32) -> u32 {
    let (lr, lg, lb, la) = unpack_argb(l);
    let (tr, tg, tb, ta) = unpack_argb(t);
    let (tlr, tlg, tlb, tla) = unpack_argb(tl);
    let p_a = la as i32 + ta as i32 - tla as i32;
    let p_r = lr as i32 + tr as i32 - tlr as i32;
    let p_g = lg as i32 + tg as i32 - tlg as i32;
    let p_b = lb as i32 + tb as i32 - tlb as i32;
    let dl = (p_a - la as i32).abs()
        + (p_r - lr as i32).abs()
        + (p_g - lg as i32).abs()
        + (p_b - lb as i32).abs();
    let dt = (p_a - ta as i32).abs()
        + (p_r - tr as i32).abs()
        + (p_g - tg as i32).abs()
        + (p_b - tb as i32).abs();
    if dl < dt { l } else { t }
}

/// Evaluate one of the 14 VP8L spatial predictors (`mode` in `0..=13`).
#[inline]
pub const fn vp8l_predict(mode: u8, l: u32, t: u32, tl: u32, tr: u32) -> u32 {
    match mode {
        0 => 0xFF00_0000,
        1 => l,
        2 => t,
        3 => tr,
        4 => tl,
        5 => average2_argb(average2_argb(l, tr), t),
        6 => average2_argb(l, tl),
        7 => average2_argb(l, t),
        8 => average2_argb(tl, t),
        9 => average2_argb(t, tr),
        10 => average2_argb(average2_argb(l, tl), average2_argb(t, tr)),
        11 => select_predictor(l, t, tl),
        12 => clamp_add_subtract_full(l, t, tl),
        13 => clamp_add_subtract_half(average2_argb(l, t), tl),
        _ => 0xFF00_0000,
    }
}

#[inline(always)]
const fn color_cache_hash(argb: u32, bits: u8) -> usize {
    (argb.wrapping_mul(COLOR_CACHE_HASH_MUL) >> (32 - bits as u32)) as usize
}

#[inline(always)]
const fn sub_sample_size(dim: u32, bits: u8) -> u32 {
    let shift = bits as u32;
    (dim + (1u32 << shift) - 1) >> shift
}

#[inline(always)]
const fn color_transform_delta(t: i8, c: u8) -> u8 {
    (((t as i32) * ((c as i8) as i32)) >> 5) as u8
}

fn apply_subtract_green_forward(pixels: &mut [u32]) {
    for px in pixels.iter_mut() {
        let (r, g, b, a) = unpack_argb(*px);
        *px = pack_argb(r.wrapping_sub(g), g, b.wrapping_sub(g), a);
    }
}

fn apply_subtract_green_inverse(pixels: &mut [u32]) {
    for px in pixels.iter_mut() {
        let (r, g, b, a) = unpack_argb(*px);
        *px = pack_argb(r.wrapping_add(g), g, b.wrapping_add(g), a);
    }
}

/// Choose per-block predictor modes (`0..=13`) minimizing L1 residual energy and apply forward predictor.
fn apply_predictor_forward(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    size_bits: u8,
) -> (u32, u32, Vec<u32>) {
    let w = width as usize;
    let h = height as usize;
    let orig = pixels.to_vec();
    let bw = sub_sample_size(width, size_bits);
    let bh = sub_sample_size(height, size_bits);
    let block_size = 1usize << size_bits;
    let mut mode_img = vec![pack_argb(0, 0, 0, 255); bw as usize * bh as usize];

    for by in 0..(bh as usize) {
        let y0 = by * block_size;
        let y1 = (y0 + block_size).min(h);
        for bx in 0..(bw as usize) {
            let x0 = bx * block_size;
            let x1 = (x0 + block_size).min(w);

            // Evaluate candidate predictors on interior pixels of this block.
            let mut best_mode = 1u8;
            let mut best_cost = u64::MAX;
            for mode in 0u8..14u8 {
                let mut cost = 0u64;
                for y in y0.max(1)..y1 {
                    let row = y * w;
                    let prev_row = (y - 1) * w;
                    for x in x0.max(1)..x1 {
                        let l = orig[row + x - 1];
                        let t = orig[prev_row + x];
                        let tl = orig[prev_row + x - 1];
                        let tr = orig[prev_row + x + 1];
                        let pred = vp8l_predict(mode, l, t, tl, tr);
                        let res = sub_pixels(orig[row + x], pred);
                        let (rr, rg, rb, ra) = unpack_argb(res);
                        cost += u64::from((rr as i8).unsigned_abs())
                            + u64::from((rg as i8).unsigned_abs())
                            + u64::from((rb as i8).unsigned_abs())
                            + u64::from((ra as i8).unsigned_abs());
                    }
                }
                if cost < best_cost {
                    best_cost = cost;
                    best_mode = mode;
                    if cost == 0 {
                        break;
                    }
                }
            }

            mode_img[by * bw as usize + bx] = pack_argb(0, best_mode, 0, 255);
        }
    }

    // Apply exact VP8L forward prediction from `orig` into `pixels`.
    if !pixels.is_empty() {
        pixels[0] = sub_pixels(orig[0], 0xFF00_0000);
    }
    for x in 1..w {
        pixels[x] = sub_pixels(orig[x], orig[x - 1]);
    }
    for y in 1..h {
        let row = y * w;
        let prev_row = (y - 1) * w;
        pixels[row] = sub_pixels(orig[row], orig[prev_row]);
        let by = y >> size_bits;
        for x in 1..w {
            let bx = x >> size_bits;
            let mode = ((mode_img[by * bw as usize + bx] >> 8) & 0x0F) as u8;
            let l = orig[row + x - 1];
            let t = orig[prev_row + x];
            let tl = orig[prev_row + x - 1];
            let tr = orig[prev_row + x + 1];
            let pred = vp8l_predict(mode, l, t, tl, tr);
            pixels[row + x] = sub_pixels(orig[row + x], pred);
        }
    }

    (bw, bh, mode_img)
}

fn apply_predictor_inverse(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    size_bits: u8,
    mode_img: &[u32],
) {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || pixels.is_empty() {
        return;
    }
    let bw = sub_sample_size(width, size_bits) as usize;

    pixels[0] = add_pixels(pixels[0], 0xFF00_0000);
    for x in 1..w {
        pixels[x] = add_pixels(pixels[x], pixels[x - 1]);
    }
    for y in 1..h {
        let row = y * w;
        let prev_row = (y - 1) * w;
        pixels[row] = add_pixels(pixels[row], pixels[prev_row]);
        let by = y >> size_bits;
        for x in 1..w {
            let bx = x >> size_bits;
            let mode = ((mode_img[by * bw + bx] >> 8) & 0x0F) as u8;
            let l = pixels[row + x - 1];
            let t = pixels[prev_row + x];
            let tl = pixels[prev_row + x - 1];
            let tr = pixels[prev_row + x + 1];
            let pred = vp8l_predict(mode, l, t, tl, tr);
            pixels[row + x] = add_pixels(pixels[row + x], pred);
        }
    }
}

fn apply_cross_color_inverse(
    pixels: &mut [u32],
    width: u32,
    height: u32,
    size_bits: u8,
    transform_img: &[u32],
) {
    let w = width as usize;
    let h = height as usize;
    let bw = sub_sample_size(width, size_bits) as usize;
    for y in 0..h {
        let by = y >> size_bits;
        let row = y * w;
        for x in 0..w {
            let bx = x >> size_bits;
            let elem = transform_img[by * bw + bx];
            let g2r = (elem & 0xFF) as i8;
            let g2b = ((elem >> 8) & 0xFF) as i8;
            let r2b = ((elem >> 16) & 0xFF) as i8;
            let (r, g, b, a) = unpack_argb(pixels[row + x]);
            let nr = r.wrapping_add(color_transform_delta(g2r, g));
            let nb = b
                .wrapping_add(color_transform_delta(g2b, g))
                .wrapping_add(color_transform_delta(r2b, nr));
            pixels[row + x] = pack_argb(nr, g, nb, a);
        }
    }
}

fn apply_color_indexing_inverse(
    packed: &[u32],
    orig_width: u32,
    packed_width: u32,
    height: u32,
    width_bits: u8,
    palette: &[u32],
) -> Vec<u32> {
    let ow = orig_width as usize;
    let pw = packed_width as usize;
    let h = height as usize;
    let mut out = vec![0u32; ow * h];
    let bits_per_pixel = 8u32 >> width_bits;
    let mask = (1u32 << bits_per_pixel) - 1;
    let pixels_per_entry = 1usize << width_bits;

    for y in 0..h {
        let src_row = y * pw;
        let dst_row = y * ow;
        for x in 0..ow {
            let packed_idx = src_row + (x >> width_bits);
            let sub = x & (pixels_per_entry - 1);
            let g = (packed[packed_idx] >> 8) & 0xFF;
            let pal_idx = ((g >> (sub as u32 * bits_per_pixel)) & mask) as usize;
            out[dst_row + x] = palette.get(pal_idx).copied().unwrap_or(0);
        }
    }
    out
}

// ============================================================================
// LZ77 Prefix Coding & 2D Distance Mapping
// ============================================================================

/// Encode positive integer `value >= 1` into VP8L prefix `(code, extra_bits, extra_val)`.
#[inline]
fn vp8l_prefix_encode(value: usize) -> (usize, u32, u32) {
    debug_assert!(value >= 1);
    let val = (value - 1) as u32;
    if val < 4 {
        return (val as usize, 0, 0);
    }
    let highest_bit = 31 - val.leading_zeros();
    let extra_bits = highest_bit - 1;
    let second_bit = (val >> extra_bits) & 1;
    let code = (2 * highest_bit + second_bit) as usize;
    let extra_val = val & ((1u32 << extra_bits) - 1);
    (code, extra_bits, extra_val)
}

#[inline]
fn vp8l_prefix_decode(code: usize, reader: &mut BitReaderLsb<'_>) -> Result<usize, WebpCodecError> {
    if code < 4 {
        return Ok(code + 1);
    }
    let extra_bits = ((code - 2) >> 1) as u32;
    let offset = (2 + (code & 1)) << extra_bits;
    let extra = reader.read_bits(extra_bits)? as usize;
    Ok(offset + extra + 1)
}

#[inline]
fn decode_distance(dist_code: usize, width: usize) -> usize {
    if dist_code > 120 {
        dist_code - 120
    } else if dist_code >= 1 {
        let (xi, yi) = DISTANCE_MAP[dist_code - 1];
        let d = i32::from(yi) * (width as i32) + i32::from(xi);
        d.max(1) as usize
    } else {
        1
    }
}

#[inline]
fn encode_distance_code(dist: usize, width: usize) -> usize {
    // Check common 2D short distance codes (1..=6) first for extra compression.
    if dist == 1 {
        return 2; // DISTANCE_MAP[1] = (1, 0) -> dist = 1
    }
    if dist == width && width >= 1 {
        return 1; // DISTANCE_MAP[0] = (0, 1) -> dist = width
    }
    if width >= 2 && dist == width + 1 {
        return 3; // (1, 1)
    }
    if width >= 2 && dist == width - 1 {
        return 4; // (-1, 1)
    }
    if dist == 2 {
        return 6; // (2, 0)
    }
    if width >= 1 && dist == 2 * width {
        return 5; // (0, 2)
    }
    dist + 120
}

// ============================================================================
// Canonical Length-Limited Huffman Encoder & Decoder (VP8L LSB-First)
// ============================================================================

#[inline]
const fn reverse_bits(mut v: u32, nbits: u32) -> u32 {
    let mut rev = 0u32;
    let mut i = 0;
    while i < nbits {
        rev = (rev << 1) | (v & 1);
        v >>= 1;
        i += 1;
    }
    rev
}

/// Build Kraft-exact length-limited Huffman code lengths (`<= max_bits`) for `freqs`.
fn build_length_limited_code_lengths(freqs: &[u64], max_bits: usize) -> Vec<u8> {
    let n = freqs.len();
    let mut lengths = vec![0u8; n];
    let active: Vec<(usize, u64)> = freqs
        .iter()
        .enumerate()
        .filter_map(|(sym, &f)| (f > 0).then_some((sym, f)))
        .collect();

    if active.is_empty() {
        return lengths;
    }
    if active.len() == 1 {
        lengths[active[0].0] = 1;
        return lengths;
    }
    if active.len() == 2 {
        lengths[active[0].0] = 1;
        lengths[active[1].0] = 1;
        return lengths;
    }

    // Build standard binary Huffman tree using a deterministic min-heap.
    // Nodes 0..n are leaves; internal nodes are n..
    let mut parents: Vec<Option<usize>> = vec![None; n];
    let mut heap: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::with_capacity(active.len());
    for &(sym, f) in &active {
        heap.push(Reverse((f, sym)));
    }

    while heap.len() > 1 {
        let Reverse((f1, n1)) = heap.pop().expect("heap has >= 2");
        let Reverse((f2, n2)) = heap.pop().expect("heap has >= 1");
        let parent_id = parents.len();
        parents.push(None);
        parents[n1] = Some(parent_id);
        parents[n2] = Some(parent_id);
        heap.push(Reverse((f1.saturating_add(f2), parent_id)));
    }

    let mut depth_list: Vec<(usize, usize, u64)> = Vec::with_capacity(active.len());
    for &(sym, f) in &active {
        let mut d = 0usize;
        let mut cur = sym;
        while let Some(p) = parents[cur] {
            d += 1;
            cur = p;
        }
        depth_list.push((sym, d.clamp(1, max_bits), f));
    }

    // Enforce exact Kraft equality: sum(1 << (max_bits - d)) == 1 << max_bits.
    let target = 1u64 << max_bits;
    let mut kraft: u64 = depth_list
        .iter()
        .map(|&(_, d, _)| 1u64 << (max_bits - d))
        .sum();

    // Sort descending by (depth, reverse_freq, sym) so adjustments prioritize least-frequent symbols.
    depth_list.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    while kraft > target {
        // Increase length of a symbol with d < max_bits (preferring deepest / least frequent).
        let mut adjusted = false;
        for item in &mut depth_list {
            if item.1 < max_bits {
                kraft -= 1u64 << (max_bits - item.1 - 1);
                item.1 += 1;
                adjusted = true;
                break;
            }
        }
        if !adjusted {
            break;
        }
    }

    // Sort ascending by (depth, reverse_freq) so shortening rewards highest-frequency symbols first.
    depth_list.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    while kraft < target {
        let mut adjusted = false;
        for item in &mut depth_list {
            if item.1 > 1 {
                let delta = 1u64 << (max_bits - item.1);
                if kraft + delta <= target {
                    kraft += delta;
                    item.1 -= 1;
                    adjusted = true;
                    break;
                }
            }
        }
        if !adjusted {
            break;
        }
    }

    for (sym, d, _) in depth_list {
        lengths[sym] = d as u8;
    }

    lengths
}

/// Canonical Huffman encoding table storing `(reversed_bits, bit_len)` per symbol.
#[derive(Debug, Clone)]
struct HuffmanEncoderTable {
    codes: Vec<(u32, u8)>,
    lengths: Vec<u8>,
    simple_symbols: Option<Vec<usize>>,
}

impl HuffmanEncoderTable {
    fn from_freqs(freqs: &[u64], max_bits: usize) -> Self {
        let alphabet_size = freqs.len();
        let active: Vec<usize> = freqs
            .iter()
            .enumerate()
            .filter_map(|(s, &f)| (f > 0).then_some(s))
            .collect();

        // Use Simple prefix code when 0, 1, or 2 symbols are active and all fit in 8 bits (<= 255).
        if active.is_empty() {
            let mut codes = vec![(0u32, 0u8); alphabet_size];
            if !codes.is_empty() {
                codes[0] = (0, 0);
            }
            return Self {
                codes,
                lengths: vec![0u8; alphabet_size],
                simple_symbols: Some(vec![0]),
            };
        }
        if active.len() == 1 && active[0] <= 255 {
            let sym = active[0];
            let codes = vec![(0u32, 0u8); alphabet_size];
            return Self {
                codes,
                lengths: vec![0u8; alphabet_size],
                simple_symbols: Some(vec![sym]),
            };
        }
        if active.len() == 2 && active[0] <= 255 && active[1] <= 255 {
            let mut codes = vec![(0u32, 0u8); alphabet_size];
            let mut lengths = vec![0u8; alphabet_size];
            codes[active[0]] = (0, 1);
            codes[active[1]] = (1, 1);
            lengths[active[0]] = 1;
            lengths[active[1]] = 1;
            return Self {
                codes,
                lengths,
                simple_symbols: Some(vec![active[0], active[1]]),
            };
        }

        // Normal canonical Huffman code.
        // If only 1 symbol >= 256 is active, pair it with symbol 0 so Kraft sum == 1.0 exactly.
        let mut eff_freqs = freqs.to_vec();
        if active.len() == 1 {
            eff_freqs[0] = 1;
        }
        let lengths = build_length_limited_code_lengths(&eff_freqs, max_bits);
        let codes = canonical_codes_from_lengths(&lengths);
        Self {
            codes,
            lengths,
            simple_symbols: None,
        }
    }

    #[inline]
    fn write_symbol(&self, sym: usize, writer: &mut BitWriterLsb) {
        let (bits, len) = self.codes[sym];
        if len > 0 {
            writer.write_bits(bits, u32::from(len));
        }
    }

    fn write_tree(&self, writer: &mut BitWriterLsb) {
        if let Some(syms) = &self.simple_symbols {
            writer.write_bits(1, 1); // is_simple = 1
            if syms.len() == 1 {
                writer.write_bits(0, 1); // num_symbols - 1 = 0
                let s0 = syms[0] as u32;
                if s0 <= 1 {
                    writer.write_bits(0, 1); // is_first_8bits = 0
                    writer.write_bits(s0, 1);
                } else {
                    writer.write_bits(1, 1); // is_first_8bits = 1
                    writer.write_bits(s0, 8);
                }
            } else {
                writer.write_bits(1, 1); // num_symbols - 1 = 1
                let s0 = syms[0] as u32;
                let s1 = syms[1] as u32;
                if s0 <= 1 {
                    writer.write_bits(0, 1);
                    writer.write_bits(s0, 1);
                } else {
                    writer.write_bits(1, 1);
                    writer.write_bits(s0, 8);
                }
                writer.write_bits(s1, 8);
            }
            return;
        }

        // Normal prefix code: RLE-encode `self.lengths` using symbols 0..=18.
        writer.write_bits(0, 1); // is_simple = 0
        let rle_tokens = rle_encode_code_lengths(&self.lengths);
        let mut cl_freqs = [0u64; 19];
        for &(sym, _, _) in &rle_tokens {
            cl_freqs[sym] += 1;
        }
        let mut cl_lengths = build_length_limited_code_lengths(&cl_freqs, 7);
        // Ensure at least 2 symbols if only 1 distinct RLE symbol occurred (so Kraft == 1.0).
        let non_zero_cl = cl_lengths.iter().filter(|&&l| l > 0).count();
        if non_zero_cl == 1 {
            let only_sym = cl_lengths.iter().position(|&l| l > 0).unwrap_or(0);
            let dummy = if only_sym == 0 { 1 } else { 0 };
            cl_lengths[only_sym] = 1;
            cl_lengths[dummy] = 1;
        } else if non_zero_cl == 0 {
            cl_lengths[0] = 1;
            cl_lengths[1] = 1;
        }
        let cl_codes = canonical_codes_from_lengths(&cl_lengths);

        let mut num_cl = 19usize;
        while num_cl > 4 && cl_lengths[CODE_LENGTH_CODE_ORDER[num_cl - 1]] == 0 {
            num_cl -= 1;
        }
        writer.write_bits((num_cl - 4) as u32, 4);
        for &sym in CODE_LENGTH_CODE_ORDER.iter().take(num_cl) {
            writer.write_bits(u32::from(cl_lengths[sym]), 3);
        }

        // use_max_symbol = 0 (decode full alphabet).
        writer.write_bits(0, 1);

        for &(sym, extra_bits, extra_val) in &rle_tokens {
            let (bits, len) = cl_codes[sym];
            writer.write_bits(bits, u32::from(len));
            if extra_bits > 0 {
                writer.write_bits(extra_val, extra_bits);
            }
        }
    }
}

fn canonical_codes_from_lengths(lengths: &[u8]) -> Vec<(u32, u8)> {
    let mut codes = vec![(0u32, 0u8); lengths.len()];
    let mut max_len = 0u8;
    let mut bl_count = [0u32; VP8L_MAX_HUFFMAN_BITS + 1];
    for &l in lengths {
        if l > 0 {
            bl_count[l as usize] += 1;
            max_len = max_len.max(l);
        }
    }
    if max_len == 0 {
        return codes;
    }
    let mut next_code = [0u32; VP8L_MAX_HUFFMAN_BITS + 1];
    let mut code = 0u32;
    for bits in 1..=(max_len as usize) {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    for (sym, &l) in lengths.iter().enumerate() {
        if l > 0 {
            let c = next_code[l as usize];
            next_code[l as usize] += 1;
            codes[sym] = (reverse_bits(c, u32::from(l)), l);
        }
    }
    codes
}

fn rle_encode_code_lengths(lengths: &[u8]) -> Vec<(usize, u32, u32)> {
    let mut tokens = Vec::new();
    let n = lengths.len();
    let mut i = 0usize;
    let mut prev_nonzero = 8u8;

    while i < n {
        let cur = lengths[i];
        let mut run = 1usize;
        while i + run < n && lengths[i + run] == cur {
            run += 1;
        }
        if cur == 0 {
            let mut rem = run;
            while rem >= 11 {
                let take = rem.min(138);
                tokens.push((18, 7, (take - 11) as u32));
                rem -= take;
            }
            if rem >= 3 {
                tokens.push((17, 3, (rem - 3) as u32));
                rem = 0;
            }
            for _ in 0..rem {
                tokens.push((0, 0, 0));
            }
        } else {
            let mut rem = run;
            if cur != prev_nonzero {
                tokens.push((cur as usize, 0, 0));
                prev_nonzero = cur;
                rem -= 1;
            }
            while rem >= 3 {
                let take = rem.min(6);
                tokens.push((16, 2, (take - 3) as u32));
                rem -= take;
            }
            for _ in 0..rem {
                tokens.push((cur as usize, 0, 0));
            }
        }
        i += run;
    }
    tokens
}

/// Fast canonical Huffman decoder for VP8L LSB-first bitstreams.
#[derive(Debug, Clone)]
struct HuffmanDecoderTable {
    /// When `Some(sym)`, zero-bit constant tree always returning `sym`.
    single_symbol: Option<u16>,
    /// Lookup table indexed by `peek_bits(table_bits)` storing `(symbol, bit_len)`.
    /// Since VP8L max code length is 15, we use a direct `<= 15`-bit table sized to `1 << max_len`
    /// (at most 32K entries = 128 KiB, O(1) per symbol with zero branching!).
    table_bits: u32,
    entries: Vec<(u16, u8)>,
}

impl HuffmanDecoderTable {
    fn from_single(sym: u16) -> Self {
        Self {
            single_symbol: Some(sym),
            table_bits: 0,
            entries: Vec::new(),
        }
    }

    fn from_lengths(lengths: &[u8]) -> Result<Self, WebpCodecError> {
        let mut max_len = 0u8;
        let mut active_count = 0usize;
        let mut only_sym = 0u16;
        for (sym, &l) in lengths.iter().enumerate() {
            if l > VP8L_MAX_HUFFMAN_BITS as u8 {
                return Err(WebpCodecError::MalformedBitstream(format!(
                    "Huffman code length {l} exceeds 15"
                )));
            }
            if l > 0 {
                max_len = max_len.max(l);
                active_count += 1;
                only_sym = sym as u16;
            }
        }
        if active_count == 0 {
            return Ok(Self::from_single(0));
        }
        if active_count == 1 && max_len == 0 {
            return Ok(Self::from_single(only_sym));
        }

        let codes = canonical_codes_from_lengths(lengths);
        let table_bits = u32::from(max_len);
        let table_size = 1usize << table_bits;
        let mut entries = vec![(0u16, 0u8); table_size];

        for (sym, &(rev_code, len)) in codes.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let step = 1usize << len;
            let mut idx = rev_code as usize;
            while idx < table_size {
                entries[idx] = (sym as u16, len);
                idx += step;
            }
        }

        Ok(Self {
            single_symbol: None,
            table_bits,
            entries,
        })
    }

    #[inline]
    fn read_symbol(&self, reader: &mut BitReaderLsb<'_>) -> Result<usize, WebpCodecError> {
        if let Some(s) = self.single_symbol {
            return Ok(usize::from(s));
        }
        let peek = reader.peek_bits(self.table_bits) as usize;
        let (sym, len) = self.entries[peek];
        if len == 0 {
            return Err(WebpCodecError::MalformedBitstream(
                "invalid Huffman code in bitstream".into(),
            ));
        }
        reader.consume_bits(u32::from(len))?;
        Ok(usize::from(sym))
    }

    fn read_from_stream(
        reader: &mut BitReaderLsb<'_>,
        alphabet_size: usize,
    ) -> Result<Self, WebpCodecError> {
        let is_simple = reader.read_bits(1)?;
        if is_simple == 1 {
            let num_syms_minus_1 = reader.read_bits(1)?;
            let is_first_8bits = reader.read_bits(1)?;
            let s0 = if is_first_8bits == 1 {
                reader.read_bits(8)?
            } else {
                reader.read_bits(1)?
            } as usize;
            if s0 >= alphabet_size {
                return Err(WebpCodecError::MalformedBitstream(format!(
                    "simple symbol {s0} >= alphabet {alphabet_size}"
                )));
            }
            if num_syms_minus_1 == 0 {
                return Ok(Self::from_single(s0 as u16));
            }
            let s1 = reader.read_bits(8)? as usize;
            if s1 >= alphabet_size {
                return Err(WebpCodecError::MalformedBitstream(format!(
                    "simple symbol2 {s1} >= alphabet {alphabet_size}"
                )));
            }
            // Bit 0 -> s0, bit 1 -> s1.
            return Ok(Self {
                single_symbol: None,
                table_bits: 1,
                entries: vec![(s0 as u16, 1), (s1 as u16, 1)],
            });
        }

        // Normal prefix code.
        let num_cl = (reader.read_bits(4)? + 4) as usize;
        let mut cl_lengths = [0u8; 19];
        for &sym in CODE_LENGTH_CODE_ORDER.iter().take(num_cl) {
            cl_lengths[sym] = reader.read_bits(3)? as u8;
        }
        let cl_decoder = Self::from_lengths(&cl_lengths)?;

        let use_max_sym = reader.read_bits(1)?;
        let max_symbol = if use_max_sym == 1 {
            let len_nbits = 2 + 2 * reader.read_bits(3)?;
            let ms = 2 + reader.read_bits(len_nbits)? as usize;
            if ms > alphabet_size {
                return Err(WebpCodecError::MalformedBitstream(format!(
                    "max_symbol {ms} exceeds alphabet {alphabet_size}"
                )));
            }
            ms
        } else {
            alphabet_size
        };

        let mut code_lengths = vec![0u8; alphabet_size];
        let mut prev_nonzero = 8u8;
        let mut sym = 0usize;
        let mut remaining_reads = max_symbol;

        while sym < alphabet_size {
            if remaining_reads == 0 {
                break;
            }
            remaining_reads -= 1;
            let cl = cl_decoder.read_symbol(reader)?;
            if cl < 16 {
                code_lengths[sym] = cl as u8;
                if cl != 0 {
                    prev_nonzero = cl as u8;
                }
                sym += 1;
            } else {
                let (repeat_val, repeat_count) = match cl {
                    16 => (prev_nonzero, 3 + reader.read_bits(2)? as usize),
                    17 => (0u8, 3 + reader.read_bits(3)? as usize),
                    18 => (0u8, 11 + reader.read_bits(7)? as usize),
                    _ => {
                        return Err(WebpCodecError::MalformedBitstream(format!(
                            "unexpected code-length symbol {cl}"
                        )));
                    }
                };
                if sym + repeat_count > alphabet_size {
                    return Err(WebpCodecError::MalformedBitstream(
                        "code-length repeat exceeds alphabet size".into(),
                    ));
                }
                code_lengths[sym..sym + repeat_count].fill(repeat_val);
                sym += repeat_count;
            }
        }

        Self::from_lengths(&code_lengths)
    }
}

// ============================================================================
// VP8L Tokenization & Image Data Encode / Decode
// ============================================================================

#[derive(Debug, Clone, Copy)]
enum Vp8lToken {
    Literal { r: u8, g: u8, b: u8, a: u8 },
    ColorCache(usize),
    Copy { length: usize, distance: usize },
}

fn tokenize_image(
    pixels: &[u32],
    width: usize,
    color_cache_bits: u8,
    enable_lz77: bool,
) -> (Vec<Vp8lToken>, usize, usize, usize) {
    let n = pixels.len();
    let cache_size = if color_cache_bits > 0 {
        1usize << color_cache_bits
    } else {
        0
    };
    let mut cache = vec![0u32; cache_size];
    let mut cache_valid = vec![false; cache_size];
    let mut tokens = Vec::with_capacity(n);

    // 2-pixel hash chain for fast O(1) LZ77 match finding.
    let mut hash_pos: HashMap<u64, usize> = if enable_lz77 && n >= 4 {
        HashMap::with_capacity(n.min(16_384))
    } else {
        HashMap::new()
    };

    let mut lz77_matches = 0usize;
    let mut cache_hits = 0usize;
    let mut literal_pixels = 0usize;

    let mut i = 0usize;
    while i < n {
        let cur = pixels[i];

        // 1. Try LZ77 match (minimum length 3, prioritizing RLE dist=1, above row dist=width, or hash hit).
        if enable_lz77 && i > 0 && i + 2 < n {
            let mut best_len = 0usize;
            let mut best_dist = 0usize;

            // Candidate A: horizontal run (dist = 1)
            if pixels[i - 1] == cur {
                let max_l = (n - i).min(4096);
                let mut l = 1usize;
                while l < max_l && pixels[i + l] == cur {
                    l += 1;
                }
                if l >= 3 {
                    best_len = l;
                    best_dist = 1;
                }
            }

            // Candidate B: vertical copy from previous scanline (dist = width)
            if (1..=1_048_000).contains(&width)
                && i >= width
                && best_len < 4096
                && pixels[i - width] == cur
            {
                let max_l = (n - i).min(4096);
                let mut l = 1usize;
                while l < max_l && pixels[i + l] == pixels[i - width + l] {
                    l += 1;
                }
                if l >= 3 && l > best_len {
                    best_len = l;
                    best_dist = width;
                }
            }

            // Candidate C: 2-pixel hash table match
            let key = (u64::from(cur) << 32) | u64::from(pixels[i + 1]);
            if let Some(&prev_idx) = hash_pos.get(&key) {
                let dist = i - prev_idx;
                if (1..=1_048_000).contains(&dist) && best_len < 4096 {
                    let max_l = (n - i).min(4096);
                    let mut l = 2usize;
                    while l < max_l && pixels[i + l] == pixels[prev_idx + l] {
                        l += 1;
                    }
                    if l >= 3 && l > best_len {
                        best_len = l;
                        best_dist = dist;
                    }
                }
            }
            hash_pos.insert(key, i);

            if best_len >= 3 {
                tokens.push(Vp8lToken::Copy {
                    length: best_len,
                    distance: best_dist,
                });
                lz77_matches += 1;
                for k in 0..best_len {
                    let px = pixels[i + k];
                    if color_cache_bits > 0 {
                        let h = color_cache_hash(px, color_cache_bits);
                        cache[h] = px;
                        cache_valid[h] = true;
                    }
                    if k > 0 && k < 8 && i + k + 1 < n {
                        let k2 = (u64::from(px) << 32) | u64::from(pixels[i + k + 1]);
                        hash_pos.insert(k2, i + k);
                    }
                }
                i += best_len;
                continue;
            }
        }

        // 2. Try Color Cache lookup.
        if color_cache_bits > 0 {
            let h = color_cache_hash(cur, color_cache_bits);
            if cache_valid[h] && cache[h] == cur {
                tokens.push(Vp8lToken::ColorCache(h));
                cache_hits += 1;
                i += 1;
                continue;
            }
            cache[h] = cur;
            cache_valid[h] = true;
        }

        // 3. Emit literal ARGB pixel.
        let (r, g, b, a) = unpack_argb(cur);
        tokens.push(Vp8lToken::Literal { r, g, b, a });
        literal_pixels += 1;
        i += 1;
    }

    (tokens, lz77_matches, cache_hits, literal_pixels)
}

fn encode_image_data(
    pixels: &[u32],
    width: u32,
    is_recursive: bool,
    color_cache_bits: u8,
    enable_lz77: bool,
    writer: &mut BitWriterLsb,
) -> (usize, usize, usize) {
    let eff_cache_bits = if is_recursive {
        0
    } else {
        color_cache_bits.min(11)
    };
    let cache_size = if eff_cache_bits > 0 {
        1usize << eff_cache_bits
    } else {
        0
    };

    // Write color cache header.
    if eff_cache_bits > 0 {
        writer.write_bits(1, 1);
        writer.write_bits(u32::from(eff_cache_bits), 4);
    } else {
        writer.write_bits(0, 1);
    }

    // Main image writes `use_meta_prefix = 0` (single prefix code group).
    if !is_recursive {
        writer.write_bits(0, 1);
    }

    let (tokens, lz77_matches, cache_hits, literal_pixels) = tokenize_image(
        pixels,
        width as usize,
        eff_cache_bits,
        enable_lz77 && !is_recursive,
    );

    // Collect symbol frequency histograms for all 5 Huffman trees.
    let green_alpha_size = NUM_LITERAL_CODES + NUM_LENGTH_CODES + cache_size;
    let mut green_freqs = vec![0u64; green_alpha_size];
    let mut red_freqs = vec![0u64; NUM_LITERAL_CODES];
    let mut blue_freqs = vec![0u64; NUM_LITERAL_CODES];
    let mut alpha_freqs = vec![0u64; NUM_LITERAL_CODES];
    let mut dist_freqs = vec![0u64; NUM_DISTANCE_CODES];

    for &tok in &tokens {
        match tok {
            Vp8lToken::Literal { r, g, b, a } => {
                green_freqs[g as usize] += 1;
                red_freqs[r as usize] += 1;
                blue_freqs[b as usize] += 1;
                alpha_freqs[a as usize] += 1;
            }
            Vp8lToken::ColorCache(idx) => {
                green_freqs[NUM_LITERAL_CODES + NUM_LENGTH_CODES + idx] += 1;
            }
            Vp8lToken::Copy { length, distance } => {
                let (len_code, _, _) = vp8l_prefix_encode(length);
                let dist_code = encode_distance_code(distance, width as usize);
                let (dist_sym, _, _) = vp8l_prefix_encode(dist_code);
                green_freqs[NUM_LITERAL_CODES + len_code] += 1;
                dist_freqs[dist_sym] += 1;
            }
        }
    }

    let t_green = HuffmanEncoderTable::from_freqs(&green_freqs, VP8L_MAX_HUFFMAN_BITS);
    let t_red = HuffmanEncoderTable::from_freqs(&red_freqs, VP8L_MAX_HUFFMAN_BITS);
    let t_blue = HuffmanEncoderTable::from_freqs(&blue_freqs, VP8L_MAX_HUFFMAN_BITS);
    let t_alpha = HuffmanEncoderTable::from_freqs(&alpha_freqs, VP8L_MAX_HUFFMAN_BITS);
    let t_dist = HuffmanEncoderTable::from_freqs(&dist_freqs, VP8L_MAX_HUFFMAN_BITS);

    t_green.write_tree(writer);
    t_red.write_tree(writer);
    t_blue.write_tree(writer);
    t_alpha.write_tree(writer);
    t_dist.write_tree(writer);

    // Emit entropy-coded pixel stream.
    for tok in tokens {
        match tok {
            Vp8lToken::Literal { r, g, b, a } => {
                t_green.write_symbol(g as usize, writer);
                t_red.write_symbol(r as usize, writer);
                t_blue.write_symbol(b as usize, writer);
                t_alpha.write_symbol(a as usize, writer);
            }
            Vp8lToken::ColorCache(idx) => {
                t_green.write_symbol(NUM_LITERAL_CODES + NUM_LENGTH_CODES + idx, writer);
            }
            Vp8lToken::Copy { length, distance } => {
                let (len_code, len_eb, len_ev) = vp8l_prefix_encode(length);
                t_green.write_symbol(NUM_LITERAL_CODES + len_code, writer);
                if len_eb > 0 {
                    writer.write_bits(len_ev, len_eb);
                }
                let dist_code = encode_distance_code(distance, width as usize);
                let (dist_sym, dist_eb, dist_ev) = vp8l_prefix_encode(dist_code);
                t_dist.write_symbol(dist_sym, writer);
                if dist_eb > 0 {
                    writer.write_bits(dist_ev, dist_eb);
                }
            }
        }
    }

    (lz77_matches, cache_hits, literal_pixels)
}

struct PrefixCodeGroup {
    green: HuffmanDecoderTable,
    red: HuffmanDecoderTable,
    blue: HuffmanDecoderTable,
    alpha: HuffmanDecoderTable,
    dist: HuffmanDecoderTable,
}

fn read_prefix_code_group(
    reader: &mut BitReaderLsb<'_>,
    color_cache_size: usize,
) -> Result<PrefixCodeGroup, WebpCodecError> {
    let green = HuffmanDecoderTable::read_from_stream(
        reader,
        NUM_LITERAL_CODES + NUM_LENGTH_CODES + color_cache_size,
    )?;
    let red = HuffmanDecoderTable::read_from_stream(reader, NUM_LITERAL_CODES)?;
    let blue = HuffmanDecoderTable::read_from_stream(reader, NUM_LITERAL_CODES)?;
    let alpha = HuffmanDecoderTable::read_from_stream(reader, NUM_LITERAL_CODES)?;
    let dist = HuffmanDecoderTable::read_from_stream(reader, NUM_DISTANCE_CODES)?;
    Ok(PrefixCodeGroup {
        green,
        red,
        blue,
        alpha,
        dist,
    })
}

fn decode_image_data(
    reader: &mut BitReaderLsb<'_>,
    width: u32,
    height: u32,
    is_recursive: bool,
) -> Result<Vec<u32>, WebpCodecError> {
    let use_cache = reader.read_bits(1)?;
    let color_cache_bits = if use_cache == 1 {
        let b = reader.read_bits(4)? as u8;
        if b == 0 || b > 11 {
            return Err(WebpCodecError::MalformedBitstream(format!(
                "invalid color_cache_bits {b}"
            )));
        }
        b
    } else {
        0
    };
    let cache_size = if color_cache_bits > 0 {
        1usize << color_cache_bits
    } else {
        0
    };

    let (meta_bits, meta_bw, meta_img, num_groups) = if !is_recursive {
        let use_meta = reader.read_bits(1)?;
        if use_meta == 1 {
            let hb = (reader.read_bits(3)? + 2) as u8;
            let hbw = sub_sample_size(width, hb);
            let hbh = sub_sample_size(height, hb);
            let himg = decode_image_data(reader, hbw, hbh, true)?;
            let mut max_g = 0usize;
            for &px in &himg {
                let gid = ((px >> 8) & 0xFFFF) as usize;
                max_g = max_g.max(gid);
            }
            (hb, hbw as usize, Some(himg), max_g + 1)
        } else {
            (0u8, 0usize, None, 1usize)
        }
    } else {
        (0u8, 0usize, None, 1usize)
    };

    let mut groups = Vec::with_capacity(num_groups);
    for _ in 0..num_groups {
        groups.push(read_prefix_code_group(reader, cache_size)?);
    }

    let w = width as usize;
    let total = w
        .checked_mul(height as usize)
        .ok_or(WebpCodecError::InvalidDimensions { width, height })?;
    let mut pixels = vec![0u32; total];
    let mut cache = vec![0u32; cache_size];

    let mut idx = 0usize;
    while idx < total {
        let group_idx = if let Some(ref mimg) = meta_img {
            let x = idx % w;
            let y = idx / w;
            let midx = (y >> meta_bits) * meta_bw + (x >> meta_bits);
            ((mimg[midx] >> 8) & 0xFFFF) as usize
        } else {
            0
        };
        let grp = groups.get(group_idx).ok_or_else(|| {
            WebpCodecError::MalformedBitstream(format!("invalid prefix group {group_idx}"))
        })?;

        let g_sym = grp.green.read_symbol(reader)?;
        if g_sym < NUM_LITERAL_CODES {
            let r = grp.red.read_symbol(reader)? as u8;
            let b = grp.blue.read_symbol(reader)? as u8;
            let a = grp.alpha.read_symbol(reader)? as u8;
            let px = pack_argb(r, g_sym as u8, b, a);
            pixels[idx] = px;
            if color_cache_bits > 0 {
                cache[color_cache_hash(px, color_cache_bits)] = px;
            }
            idx += 1;
        } else if g_sym < NUM_LITERAL_CODES + NUM_LENGTH_CODES {
            let len_code = g_sym - NUM_LITERAL_CODES;
            let length = vp8l_prefix_decode(len_code, reader)?;
            let dist_sym = grp.dist.read_symbol(reader)?;
            let dist_code = vp8l_prefix_decode(dist_sym, reader)?;
            let dist = decode_distance(dist_code, w);
            if dist > idx || idx + length > total {
                return Err(WebpCodecError::MalformedBitstream(format!(
                    "LZ77 out-of-bounds copy (idx={idx}, dist={dist}, len={length}, total={total})"
                )));
            }
            for _ in 0..length {
                let px = pixels[idx - dist];
                pixels[idx] = px;
                if color_cache_bits > 0 {
                    cache[color_cache_hash(px, color_cache_bits)] = px;
                }
                idx += 1;
            }
        } else {
            let cache_idx = g_sym - NUM_LITERAL_CODES - NUM_LENGTH_CODES;
            if cache_idx >= cache.len() {
                return Err(WebpCodecError::MalformedBitstream(format!(
                    "color cache index {cache_idx} out of bounds"
                )));
            }
            let px = cache[cache_idx];
            pixels[idx] = px;
            idx += 1;
        }
    }

    Ok(pixels)
}

// ============================================================================
// Public WebP Lossless (`VP8L`) Encoder & Decoder Entry Points
// ============================================================================

/// Encode a straight RGBA8 image (`width * height * 4`) into a spec-compliant RIFF WebP Lossless
/// (`VP8L`) container with Subtract-Green, spatial Predictor, Color Cache, and LZ77 compression.
pub fn encode_webp_lossless(
    rgba: &[u8],
    width: u32,
    height: u32,
    config: &WebpLosslessConfig,
) -> Result<(Vec<u8>, WebpEncodeReport), WebpCodecError> {
    if width == 0 || height == 0 || width > VP8L_MAX_DIM || height > VP8L_MAX_DIM {
        return Err(WebpCodecError::InvalidDimensions { width, height });
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or(WebpCodecError::InvalidDimensions { width, height })?;
    let expected = pixel_count * 4;
    if rgba.len() != expected {
        return Err(WebpCodecError::BufferLengthMismatch {
            expected,
            actual: rgba.len(),
        });
    }

    let mut pixels = Vec::with_capacity(pixel_count);
    let mut alpha_used = false;
    for px in rgba.as_chunks::<4>().0 {
        if px[3] != 255 {
            alpha_used = true;
        }
        pixels.push(pack_argb(px[0], px[1], px[2], px[3]));
    }

    let mut writer = BitWriterLsb::with_capacity(expected / 2 + 64);

    // VP8L 5-byte header.
    writer.write_bits(u32::from(VP8L_SIGNATURE), 8);
    writer.write_bits(width - 1, 14);
    writer.write_bits(height - 1, 14);
    writer.write_bits(u32::from(alpha_used), 1);
    writer.write_bits(0, 3); // version = 0

    // Optional Transform 1: Subtract-Green (type = 2).
    if config.subtract_green {
        writer.write_bits(1, 1); // transform present
        writer.write_bits(2, 2); // SubtractGreen
        apply_subtract_green_forward(&mut pixels);
    }

    // Optional Transform 2: Spatial Predictor (type = 0).
    let use_predictor = config.use_predictor && width >= 4 && height >= 4;
    if use_predictor {
        let size_bits = config.predictor_size_bits.clamp(2, 9);
        let (bw, _bh, mode_img) = apply_predictor_forward(&mut pixels, width, height, size_bits);
        writer.write_bits(1, 1); // transform present
        writer.write_bits(0, 2); // Predictor
        writer.write_bits(u32::from(size_bits - 2), 3);
        let _ = encode_image_data(&mode_img, bw, true, 0, false, &mut writer);
    }

    // End of transforms.
    writer.write_bits(0, 1);

    // Main entropy-coded image stream.
    let cache_bits = config.color_cache_bits.min(11);
    let (lz77_matches, cache_hits, literal_pixels) = encode_image_data(
        &pixels,
        width,
        false,
        cache_bits,
        config.enable_lz77,
        &mut writer,
    );

    let vp8l_payload = writer.finish();
    let vp8l_len = vp8l_payload.len() as u32;
    let pad = usize::from(!vp8l_payload.len().is_multiple_of(2));
    let riff_size = 4u32 + 8u32 + vp8l_len + (pad as u32);

    let mut out = Vec::with_capacity(12 + 8 + vp8l_payload.len() + pad);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&vp8l_len.to_le_bytes());
    out.extend_from_slice(&vp8l_payload);
    if pad == 1 {
        out.push(0);
    }

    let report = WebpEncodeReport {
        width,
        height,
        alpha_used,
        subtract_green: config.subtract_green,
        predictor_used: use_predictor,
        color_cache_bits: cache_bits,
        lz77_matches,
        cache_hits,
        literal_pixels,
        raw_rgba_bytes: expected,
        encoded_webp_bytes: out.len(),
        compression_ratio: out.len() as f64 / expected.max(1) as f64,
    };

    Ok((out, report))
}

enum DecodedTransform {
    SubtractGreen,
    Predictor {
        size_bits: u8,
        mode_img: Vec<u32>,
    },
    CrossColor {
        size_bits: u8,
        transform_img: Vec<u32>,
    },
    ColorIndexing {
        orig_width: u32,
        packed_width: u32,
        width_bits: u8,
        palette: Vec<u32>,
    },
}

/// Decode a RIFF WebP Lossless (`VP8L`) byte stream back into exact straight RGBA8 pixels.
pub fn decode_webp_lossless(bytes: &[u8]) -> Result<DecodedWebpLossless, WebpCodecError> {
    if bytes.len() < 21 {
        return Err(WebpCodecError::InvalidContainer(
            "buffer shorter than 21-byte RIFF/WEBP/VP8L header".into(),
        ));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(WebpCodecError::InvalidContainer(
            "missing RIFF/WEBP magic bytes".into(),
        ));
    }

    // Scan RIFF chunks to locate `VP8L`.
    let mut pos = 12usize;
    let mut vp8l_slice: Option<&[u8]> = None;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(chunk_len)
            .ok_or_else(|| WebpCodecError::InvalidContainer("chunk length overflow".into()))?;
        if data_end > bytes.len() {
            return Err(WebpCodecError::InvalidContainer(
                "truncated RIFF chunk payload".into(),
            ));
        }
        if fourcc == b"VP8L" {
            vp8l_slice = Some(&bytes[data_start..data_end]);
            break;
        }
        let pad = usize::from(!chunk_len.is_multiple_of(2));
        pos = data_end + pad;
    }

    let payload = vp8l_slice.ok_or_else(|| {
        WebpCodecError::InvalidContainer("no VP8L chunk found in WEBP container".into())
    })?;

    let mut reader = BitReaderLsb::new(payload);
    let sig = reader.read_bits(8)? as u8;
    if sig != VP8L_SIGNATURE {
        return Err(WebpCodecError::MalformedBitstream(format!(
            "expected VP8L signature 0x2F, got 0x{sig:02X}"
        )));
    }

    let orig_width = reader.read_bits(14)? + 1;
    let orig_height = reader.read_bits(14)? + 1;
    let alpha_used = reader.read_bits(1)? == 1;
    let version = reader.read_bits(3)?;
    if version != 0 {
        return Err(WebpCodecError::MalformedBitstream(format!(
            "unsupported VP8L version {version}"
        )));
    }

    let mut cur_width = orig_width;
    let cur_height = orig_height;
    let mut transforms = Vec::new();
    let mut seen = [false; 4];

    while reader.read_bits(1)? == 1 {
        let t_type = reader.read_bits(2)? as usize;
        if seen[t_type] {
            return Err(WebpCodecError::MalformedBitstream(format!(
                "duplicate VP8L transform type {t_type}"
            )));
        }
        seen[t_type] = true;

        match t_type {
            0 => {
                let size_bits = (reader.read_bits(3)? + 2) as u8;
                let bw = sub_sample_size(cur_width, size_bits);
                let bh = sub_sample_size(cur_height, size_bits);
                let mode_img = decode_image_data(&mut reader, bw, bh, true)?;
                transforms.push(DecodedTransform::Predictor {
                    size_bits,
                    mode_img,
                });
            }
            1 => {
                let size_bits = (reader.read_bits(3)? + 2) as u8;
                let bw = sub_sample_size(cur_width, size_bits);
                let bh = sub_sample_size(cur_height, size_bits);
                let transform_img = decode_image_data(&mut reader, bw, bh, true)?;
                transforms.push(DecodedTransform::CrossColor {
                    size_bits,
                    transform_img,
                });
            }
            2 => {
                transforms.push(DecodedTransform::SubtractGreen);
            }
            3 => {
                let table_size = reader.read_bits(8)? + 1;
                let mut palette = decode_image_data(&mut reader, table_size, 1, true)?;
                for i in 1..palette.len() {
                    palette[i] = add_pixels(palette[i - 1], palette[i]);
                }
                let width_bits: u8 = if table_size <= 2 {
                    3
                } else if table_size <= 4 {
                    2
                } else if table_size <= 16 {
                    1
                } else {
                    0
                };
                let prev_w = cur_width;
                cur_width = sub_sample_size(cur_width, width_bits);
                transforms.push(DecodedTransform::ColorIndexing {
                    orig_width: prev_w,
                    packed_width: cur_width,
                    width_bits,
                    palette,
                });
            }
            _ => unreachable!(),
        }
    }

    let mut pixels = decode_image_data(&mut reader, cur_width, cur_height, false)?;
    let mut active_w = cur_width;

    // Apply inverse transforms in reverse order.
    for transform in transforms.into_iter().rev() {
        match transform {
            DecodedTransform::SubtractGreen => {
                apply_subtract_green_inverse(&mut pixels);
            }
            DecodedTransform::Predictor {
                size_bits,
                mode_img,
            } => {
                apply_predictor_inverse(&mut pixels, active_w, cur_height, size_bits, &mode_img);
            }
            DecodedTransform::CrossColor {
                size_bits,
                transform_img,
            } => {
                apply_cross_color_inverse(
                    &mut pixels,
                    active_w,
                    cur_height,
                    size_bits,
                    &transform_img,
                );
            }
            DecodedTransform::ColorIndexing {
                orig_width: ow,
                packed_width: pw,
                width_bits,
                palette,
            } => {
                pixels =
                    apply_color_indexing_inverse(&pixels, ow, pw, cur_height, width_bits, &palette);
                active_w = ow;
            }
        }
    }

    let mut rgba8 = Vec::with_capacity(pixels.len() * 4);
    for px in pixels {
        let (r, g, b, a) = unpack_argb(px);
        rgba8.extend_from_slice(&[r, g, b, a]);
    }

    Ok(DecodedWebpLossless {
        width: orig_width,
        height: orig_height,
        alpha_used,
        rgba8,
    })
}

// ============================================================================
// PNM / PPM / PGM / PAM Fast Debug Exporter & Parser
// ============================================================================

/// Netpbm image format for fast zero-compression debugging & golden-image export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PnmFormat {
    /// Binary RGB Portable PixMap (`P6`).
    PpmBinary,
    /// Binary Grayscale Portable GrayMap (`P5`, Rec. 709 luma).
    PgmBinary,
    /// Binary RGBA Portable Arbitrary Map (`P7`, `TUPLTYPE RGB_ALPHA`).
    PamRgba,
    /// ASCII RGB Portable PixMap (`P3`, human-readable).
    PpmAscii,
}

/// Decoded PNM/PPM/PGM/PAM image returned by [`decode_pnm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPnm {
    pub format: PnmFormat,
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

/// Export straight RGBA8 pixels to PNM (`P5` PGM, `P6` PPM, `P7` PAM RGBA, or `P3` ASCII PPM).
pub fn encode_pnm(
    rgba: &[u8],
    width: u32,
    height: u32,
    format: PnmFormat,
) -> Result<Vec<u8>, WebpCodecError> {
    if width == 0 || height == 0 {
        return Err(WebpCodecError::InvalidDimensions { width, height });
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or(WebpCodecError::InvalidDimensions { width, height })?;
    let expected = pixel_count * 4;
    if rgba.len() != expected {
        return Err(WebpCodecError::BufferLengthMismatch {
            expected,
            actual: rgba.len(),
        });
    }

    match format {
        PnmFormat::PpmBinary => {
            let header = format!("P6\n{width} {height}\n255\n");
            let mut out = Vec::with_capacity(header.len() + pixel_count * 3);
            out.extend_from_slice(header.as_bytes());
            for px in rgba.as_chunks::<4>().0 {
                out.push(px[0]);
                out.push(px[1]);
                out.push(px[2]);
            }
            Ok(out)
        }
        PnmFormat::PgmBinary => {
            let header = format!("P5\n{width} {height}\n255\n");
            let mut out = Vec::with_capacity(header.len() + pixel_count);
            out.extend_from_slice(header.as_bytes());
            for px in rgba.as_chunks::<4>().0 {
                let y =
                    ((54 * u32::from(px[0]) + 183 * u32::from(px[1]) + 19 * u32::from(px[2]) + 128)
                        >> 8) as u8;
                out.push(y);
            }
            Ok(out)
        }
        PnmFormat::PamRgba => {
            let header = format!(
                "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n"
            );
            let mut out = Vec::with_capacity(header.len() + expected);
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(rgba);
            Ok(out)
        }
        PnmFormat::PpmAscii => {
            use std::fmt::Write as _;
            let mut s = format!("P3\n{width} {height}\n255\n");
            for (idx, px) in rgba.as_chunks::<4>().0.iter().enumerate() {
                if idx > 0 {
                    if idx.is_multiple_of(width as usize) {
                        s.push('\n');
                    } else {
                        s.push(' ');
                    }
                }
                let _ = write!(s, "{} {} {}", px[0], px[1], px[2]);
            }
            s.push('\n');
            Ok(s.into_bytes())
        }
    }
}

/// Parse a `P5` (PGM), `P6` (PPM), `P7` (PAM RGBA), or `P3` (ASCII PPM) image into RGBA8.
pub fn decode_pnm(bytes: &[u8]) -> Result<DecodedPnm, WebpCodecError> {
    if bytes.len() < 3 || bytes[0] != b'P' {
        return Err(WebpCodecError::MalformedPnm("missing PNM magic".into()));
    }
    match bytes[1] {
        b'7' => decode_pam_p7(bytes),
        b'5' | b'6' | b'3' => {
            let kind = bytes[1];
            let mut pos = 2usize;
            let width: u32 = next_pnm_token(bytes, &mut pos)?
                .parse()
                .map_err(|_| WebpCodecError::MalformedPnm("invalid PNM width".into()))?;
            let height: u32 = next_pnm_token(bytes, &mut pos)?
                .parse()
                .map_err(|_| WebpCodecError::MalformedPnm("invalid PNM height".into()))?;
            let maxval: u32 = next_pnm_token(bytes, &mut pos)?
                .parse()
                .map_err(|_| WebpCodecError::MalformedPnm("invalid PNM maxval".into()))?;
            if width == 0 || height == 0 || maxval != 255 {
                return Err(WebpCodecError::MalformedPnm(format!(
                    "unsupported PNM header {width}x{height} maxval={maxval}"
                )));
            }
            let pixel_count = (width as usize) * (height as usize);
            match kind {
                b'5' => {
                    // Skip single whitespace byte separating maxval from binary raster.
                    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
                        return Err(WebpCodecError::MalformedPnm("missing P5 delimiter".into()));
                    }
                    pos += 1;
                    let data = bytes.get(pos..pos + pixel_count).ok_or_else(|| {
                        WebpCodecError::MalformedPnm("truncated P5 pixel payload".into())
                    })?;
                    let mut rgba8 = Vec::with_capacity(pixel_count * 4);
                    for &g in data {
                        rgba8.extend_from_slice(&[g, g, g, 255]);
                    }
                    Ok(DecodedPnm {
                        format: PnmFormat::PgmBinary,
                        width,
                        height,
                        rgba8,
                    })
                }
                b'6' => {
                    if pos >= bytes.len() || !bytes[pos].is_ascii_whitespace() {
                        return Err(WebpCodecError::MalformedPnm("missing P6 delimiter".into()));
                    }
                    pos += 1;
                    let data = bytes.get(pos..pos + pixel_count * 3).ok_or_else(|| {
                        WebpCodecError::MalformedPnm("truncated P6 pixel payload".into())
                    })?;
                    let mut rgba8 = Vec::with_capacity(pixel_count * 4);
                    for px in data.as_chunks::<3>().0 {
                        rgba8.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                    Ok(DecodedPnm {
                        format: PnmFormat::PpmBinary,
                        width,
                        height,
                        rgba8,
                    })
                }
                b'3' => {
                    let mut rgba8 = Vec::with_capacity(pixel_count * 4);
                    for _ in 0..pixel_count {
                        let r: u8 = next_pnm_token(bytes, &mut pos)?
                            .parse()
                            .map_err(|_| WebpCodecError::MalformedPnm("invalid P3 R".into()))?;
                        let g: u8 = next_pnm_token(bytes, &mut pos)?
                            .parse()
                            .map_err(|_| WebpCodecError::MalformedPnm("invalid P3 G".into()))?;
                        let b: u8 = next_pnm_token(bytes, &mut pos)?
                            .parse()
                            .map_err(|_| WebpCodecError::MalformedPnm("invalid P3 B".into()))?;
                        rgba8.extend_from_slice(&[r, g, b, 255]);
                    }
                    Ok(DecodedPnm {
                        format: PnmFormat::PpmAscii,
                        width,
                        height,
                        rgba8,
                    })
                }
                _ => unreachable!(),
            }
        }
        other => Err(WebpCodecError::MalformedPnm(format!(
            "unsupported PNM magic P{}",
            char::from(other)
        ))),
    }
}

fn next_pnm_token<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a str, WebpCodecError> {
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
        } else if b.is_ascii_whitespace() {
            *pos += 1;
        } else {
            break;
        }
    }
    let start = *pos;
    while *pos < bytes.len() && !bytes[*pos].is_ascii_whitespace() && bytes[*pos] != b'#' {
        *pos += 1;
    }
    if *pos == start {
        return Err(WebpCodecError::MalformedPnm(
            "unexpected EOF in PNM header".into(),
        ));
    }
    std::str::from_utf8(&bytes[start..*pos])
        .map_err(|_| WebpCodecError::MalformedPnm("non-UTF8 PNM token".into()))
}

fn decode_pam_p7(bytes: &[u8]) -> Result<DecodedPnm, WebpCodecError> {
    let mut pos = 2usize;
    if pos < bytes.len() && bytes[pos] == b'\r' {
        pos += 1;
    }
    if pos < bytes.len() && bytes[pos] == b'\n' {
        pos += 1;
    }

    let mut width = 0u32;
    let mut height = 0u32;
    let mut depth = 0u32;
    let mut maxval = 0u32;
    let mut saw_endhdr = false;

    while pos < bytes.len() {
        let line_start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' {
            pos += 1;
        }
        let line = std::str::from_utf8(&bytes[line_start..pos])
            .map_err(|_| WebpCodecError::MalformedPnm("non-UTF8 PAM header".into()))?
            .trim();
        if pos < bytes.len() && bytes[pos] == b'\n' {
            pos += 1;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "ENDHDR" {
            saw_endhdr = true;
            break;
        }
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val = parts.next().unwrap_or("");
        match key {
            "WIDTH" => {
                width = val
                    .parse()
                    .map_err(|_| WebpCodecError::MalformedPnm("invalid PAM WIDTH".into()))?;
            }
            "HEIGHT" => {
                height = val
                    .parse()
                    .map_err(|_| WebpCodecError::MalformedPnm("invalid PAM HEIGHT".into()))?;
            }
            "DEPTH" => {
                depth = val
                    .parse()
                    .map_err(|_| WebpCodecError::MalformedPnm("invalid PAM DEPTH".into()))?;
            }
            "MAXVAL" => {
                maxval = val
                    .parse()
                    .map_err(|_| WebpCodecError::MalformedPnm("invalid PAM MAXVAL".into()))?;
            }
            _ => {}
        }
    }

    if !saw_endhdr || width == 0 || height == 0 || maxval != 255 || (depth != 3 && depth != 4) {
        return Err(WebpCodecError::MalformedPnm(format!(
            "unsupported PAM header {width}x{height} depth={depth} maxval={maxval}"
        )));
    }

    let pixel_count = (width as usize) * (height as usize);
    let data = bytes
        .get(pos..pos + pixel_count * depth as usize)
        .ok_or_else(|| WebpCodecError::MalformedPnm("truncated PAM pixel payload".into()))?;

    let rgba8 = if depth == 4 {
        data.to_vec()
    } else {
        let mut out = Vec::with_capacity(pixel_count * 4);
        for px in data.as_chunks::<3>().0 {
            out.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        out
    };

    Ok(DecodedPnm {
        format: PnmFormat::PamRgba,
        width,
        height,
        rgba8,
    })
}

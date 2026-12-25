//! Clean-room Windows Device-Independent Bitmap (DIB) decoder, PNG encoder/cache,
//! and ternary Raster Operation (`ROP3`) mask-pair compositor.
//!
//! Supports `BITMAPCOREHEADER` (12B), `BITMAPINFOHEADER` (40B), `BITMAPV4HEADER` (108B),
//! and `BITMAPV5HEADER` (124B) across 1/4/8/16/24/32-bpp, `BI_RGB`, `BI_RLE8`, `BI_RLE4`,
//! and `BI_BITFIELDS` compressions, bottom-up and top-down scanlines, cropping,
//! `AlphaBlend`, `TransparentBlt`, and `SRCAND` + `SRCPAINT` transparent sprite compositing.

use crate::emf::gdi::{RgbaBitmap, read_i16_le, read_i32_le, read_u16_le, read_u32_le};
use crate::units::ColorRef;
use base64::Engine as _;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

/// Maximum single DIB width or height accepted (DoS guard).
pub const MAX_DIB_DIM: u32 = 8192;
/// Maximum total pixels in a single decoded DIB (16M pixels = 64 MiB RGBA).
pub const MAX_DIB_PIXELS: usize = 16_777_216;
/// Maximum encoded PNG cache entries per playback.
pub const MAX_PNG_CACHE_ENTRIES: usize = 256;

// DIB Compression constants
pub const BI_RGB: u32 = 0;
pub const BI_RLE8: u32 = 1;
pub const BI_RLE4: u32 = 2;
pub const BI_BITFIELDS: u32 = 3;

// Standard Windows ROP3 raster operation codes
pub const ROP3_BLACKNESS: u32 = 0x0000_0042;
pub const ROP3_NOTSRCERASE: u32 = 0x0011_00A6;
pub const ROP3_NOTSRCCOPY: u32 = 0x0033_0008;
pub const ROP3_SRCERASE: u32 = 0x0044_0328;
pub const ROP3_DSTINVERT: u32 = 0x0055_0009;
pub const ROP3_PATINVERT: u32 = 0x005A_0049;
pub const ROP3_SRCINVERT: u32 = 0x0066_0046;
pub const ROP3_SRCAND: u32 = 0x0088_00C6;
pub const ROP3_MERGEPAINT: u32 = 0x00BB_0226;
pub const ROP3_MERGECOPY: u32 = 0x00C0_00CA;
pub const ROP3_SRCCOPY: u32 = 0x00CC_0020;
pub const ROP3_SRCPAINT: u32 = 0x00EE_0086;
pub const ROP3_PATCOPY: u32 = 0x00F0_0021;
pub const ROP3_PATPAINT: u32 = 0x00FB_0A09;
pub const ROP3_WHITENESS: u32 = 0x00FF_0062;

/// Decoded RGBA bitmap image with helper transforms and PNG serialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedDib {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl DecodedDib {
    pub fn into_rgba_bitmap(self) -> RgbaBitmap {
        RgbaBitmap {
            width: self.width,
            height: self.height,
            rgba: self.rgba,
        }
    }

    pub fn from_rgba_bitmap(bm: &RgbaBitmap) -> Self {
        Self {
            width: bm.width,
            height: bm.height,
            rgba: bm.rgba.clone(),
        }
    }

    /// Crop a sub-rectangle `(sx, sy, sw, sh)` in top-down pixel coordinates.
    pub fn crop(&self, sx: i32, sy: i32, sw: i32, sh: i32) -> Self {
        let w = self.width as i32;
        let h = self.height as i32;
        if w <= 0 || h <= 0 {
            return self.clone();
        }
        let x0 = sx.clamp(0, w);
        let y0 = sy.clamp(0, h);
        let req_w = if sw <= 0 { w - x0 } else { sw };
        let req_h = if sh <= 0 { h - y0 } else { sh };
        let x1 = (x0.saturating_add(req_w)).clamp(x0, w);
        let y1 = (y0.saturating_add(req_h)).clamp(y0, h);
        let out_w = (x1 - x0) as u32;
        let out_h = (y1 - y0) as u32;
        if out_w == 0
            || out_h == 0
            || (x0 == 0 && y0 == 0 && out_w == self.width && out_h == self.height)
        {
            return self.clone();
        }
        let mut rgba = Vec::with_capacity((out_w as usize) * (out_h as usize) * 4);
        for row in y0..y1 {
            let start = ((row as usize) * (self.width as usize) + (x0 as usize)) * 4;
            let end = start + (out_w as usize) * 4;
            if end <= self.rgba.len() {
                rgba.extend_from_slice(&self.rgba[start..end]);
            }
        }
        Self {
            width: out_w,
            height: out_h,
            rgba,
        }
    }

    /// Apply Windows `BLENDFUNCTION` (`SourceConstantAlpha` + optional `AC_SRC_ALPHA`).
    pub fn apply_alpha_blend(&mut self, src_const_alpha: u8, use_per_pixel_alpha: bool) {
        let sca = u32::from(src_const_alpha);
        for px in self.rgba.as_chunks_mut::<4>().0 {
            if use_per_pixel_alpha {
                // Source pixels are premultiplied BGRA in GDI AlphaBlend; un-premultiply RGB
                // for standard straight-alpha PNG output and modulate alpha by SCA.
                let a = u32::from(px[3]);
                if a > 0 && a < 255 {
                    px[0] = ((u32::from(px[0]) * 255) / a).min(255) as u8;
                    px[1] = ((u32::from(px[1]) * 255) / a).min(255) as u8;
                    px[2] = ((u32::from(px[2]) * 255) / a).min(255) as u8;
                }
                px[3] = ((a * sca + 127) / 255) as u8;
            } else {
                px[3] = ((u32::from(px[3]) * sca + 127) / 255) as u8;
            }
        }
    }

    /// Apply `EMR_TRANSPARENTBLT` color-key transparency.
    pub fn apply_color_key(&mut self, key: ColorRef) {
        for px in self.rgba.as_chunks_mut::<4>().0 {
            if px[0] == key.r && px[1] == key.g && px[2] == key.b {
                px[3] = 0;
            }
        }
    }

    /// Invert RGB channels (for `NOTSRCCOPY` / `DSTINVERT`).
    pub fn invert_rgb(&mut self) {
        for px in self.rgba.as_chunks_mut::<4>().0 {
            px[0] = 255 - px[0];
            px[1] = 255 - px[1];
            px[2] = 255 - px[2];
        }
    }

    /// Encode this RGBA bitmap into PNG bytes.
    pub fn to_png_bytes(&self) -> Option<Vec<u8>> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if self.rgba.len() != expected {
            return None;
        }
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().ok()?;
            writer.write_image_data(&self.rgba).ok()?;
        }
        Some(buf)
    }

    /// Encode to standard base64 PNG string.
    pub fn to_png_base64(&self) -> Option<String> {
        let png = self.to_png_bytes()?;
        Some(base64::engine::general_purpose::STANDARD.encode(png))
    }

    /// Compute a fast content hash for caching encoded PNGs.
    pub fn content_hash(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.width.hash(&mut hasher);
        self.height.hash(&mut hasher);
        self.rgba.hash(&mut hasher);
        hasher.finish()
    }
}

/// Cache of encoded base64 PNG strings keyed by DIB content hash.
#[derive(Debug, Default)]
pub struct DibPngCache {
    entries: HashMap<u64, String>,
}

impl DibPngCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn encode_base64(&mut self, dib: &DecodedDib) -> Option<String> {
        let key = dib.content_hash();
        if let Some(cached) = self.entries.get(&key) {
            return Some(cached.clone());
        }
        let b64 = dib.to_png_base64()?;
        if self.entries.len() < MAX_PNG_CACHE_ENTRIES {
            self.entries.insert(key, b64.clone());
        }
        Some(b64)
    }
}

#[derive(Debug, Clone, Copy)]
struct BitMaskSpec {
    mask: u32,
    shift: u32,
    bits: u32,
}

impl BitMaskSpec {
    fn from_mask(mask: u32) -> Self {
        if mask == 0 {
            return Self {
                mask: 0,
                shift: 0,
                bits: 0,
            };
        }
        let shift = mask.trailing_zeros();
        let shifted = mask >> shift;
        let bits = shifted.trailing_ones();
        Self { mask, shift, bits }
    }

    #[inline]
    fn extract(self, val: u32) -> u8 {
        if self.bits == 0 {
            return 0;
        }
        let raw = (val & self.mask) >> self.shift;
        if self.bits >= 8 {
            (raw >> (self.bits - 8)).min(255) as u8
        } else {
            let max_v = (1u32 << self.bits) - 1;
            ((raw * 255 + max_v / 2) / max_v).min(255) as u8
        }
    }
}

#[derive(Debug)]
struct ParsedDibHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bit_count: u16,
    compression: u32,
    palette: Vec<[u8; 4]>,
    masks: [BitMaskSpec; 4], // R, G, B, A
    has_alpha_mask: bool,
    bits_offset_in_bmi: usize,
}

fn parse_dib_header(bmi: &[u8]) -> Option<ParsedDibHeader> {
    if bmi.len() < 12 {
        return None;
    }
    let hdr_size = read_u32_le(bmi, 0)? as usize;

    // 1. BITMAPCOREHEADER (12 bytes)
    if hdr_size == 12 {
        let w = read_u16_le(bmi, 4)? as u32;
        let h_raw = read_i16_le(bmi, 6)?;
        let top_down = h_raw < 0;
        let h = h_raw.unsigned_abs() as u32;
        let _planes = read_u16_le(bmi, 8)?;
        let bit_count = read_u16_le(bmi, 10)?;
        if w == 0 || h == 0 || w > MAX_DIB_DIM || h > MAX_DIB_DIM {
            return None;
        }
        if (w as usize).checked_mul(h as usize)? > MAX_DIB_PIXELS {
            return None;
        }
        let mut palette = Vec::new();
        let mut pos = 12usize;
        if bit_count <= 8 {
            let num_colors = 1usize << bit_count;
            palette.reserve(num_colors);
            for _ in 0..num_colors {
                if pos + 3 > bmi.len() {
                    break;
                }
                // RGBTRIPLE: B, G, R
                palette.push([bmi[pos + 2], bmi[pos + 1], bmi[pos], 255]);
                pos += 3;
            }
        }
        return Some(ParsedDibHeader {
            width: w,
            height: h,
            top_down,
            bit_count,
            compression: BI_RGB,
            palette,
            masks: default_masks(bit_count),
            has_alpha_mask: false,
            bits_offset_in_bmi: pos,
        });
    }

    // 2. BITMAPINFOHEADER (40B) / BITMAPV4HEADER (108B) / BITMAPV5HEADER (124B)
    if hdr_size < 40 || bmi.len() < 40 {
        return None;
    }
    let w_raw = read_i32_le(bmi, 4)?;
    let h_raw = read_i32_le(bmi, 8)?;
    if w_raw <= 0 || h_raw == 0 {
        return None;
    }
    let w = w_raw as u32;
    let top_down = h_raw < 0;
    let h = h_raw.unsigned_abs();
    if w > MAX_DIB_DIM || h > MAX_DIB_DIM {
        return None;
    }
    if (w as usize).checked_mul(h as usize)? > MAX_DIB_PIXELS {
        return None;
    }
    let bit_count = read_u16_le(bmi, 14)?;
    let compression = read_u32_le(bmi, 16)?;
    let clr_used = read_u32_le(bmi, 32)? as usize;

    let mut masks = default_masks(bit_count);
    let mut has_alpha_mask = false;
    let mut pos = hdr_size.min(bmi.len());

    if hdr_size >= 56 && bmi.len() >= 56 && (compression == BI_BITFIELDS || hdr_size >= 108) {
        let rm = read_u32_le(bmi, 40)?;
        let gm = read_u32_le(bmi, 44)?;
        let bm = read_u32_le(bmi, 48)?;
        let am = read_u32_le(bmi, 52)?;
        if rm != 0 || gm != 0 || bm != 0 {
            masks = [
                BitMaskSpec::from_mask(rm),
                BitMaskSpec::from_mask(gm),
                BitMaskSpec::from_mask(bm),
                BitMaskSpec::from_mask(am),
            ];
            has_alpha_mask = am != 0;
        }
    } else if compression == BI_BITFIELDS && hdr_size == 40 && bmi.len() >= 52 {
        let rm = read_u32_le(bmi, 40)?;
        let gm = read_u32_le(bmi, 44)?;
        let bm = read_u32_le(bmi, 48)?;
        masks = [
            BitMaskSpec::from_mask(rm),
            BitMaskSpec::from_mask(gm),
            BitMaskSpec::from_mask(bm),
            BitMaskSpec::from_mask(0),
        ];
        pos = 52;
    }

    let mut palette = Vec::new();
    if bit_count <= 8 {
        let default_colors = 1usize << bit_count;
        let count = if clr_used == 0 {
            default_colors
        } else {
            clr_used.min(256)
        };
        palette.reserve(count);
        for _ in 0..count {
            if pos + 4 > bmi.len() {
                break;
            }
            // RGBQUAD: B, G, R, Reserved
            palette.push([bmi[pos + 2], bmi[pos + 1], bmi[pos], 255]);
            pos += 4;
        }
    } else if clr_used > 0 {
        let skip = clr_used.min(256).saturating_mul(4);
        pos = pos.saturating_add(skip).min(bmi.len());
    }

    Some(ParsedDibHeader {
        width: w,
        height: h,
        top_down,
        bit_count,
        compression,
        palette,
        masks,
        has_alpha_mask,
        bits_offset_in_bmi: pos,
    })
}

fn default_masks(bit_count: u16) -> [BitMaskSpec; 4] {
    match bit_count {
        16 => [
            BitMaskSpec::from_mask(0x7C00),
            BitMaskSpec::from_mask(0x03E0),
            BitMaskSpec::from_mask(0x001F),
            BitMaskSpec::from_mask(0),
        ],
        32 => [
            BitMaskSpec::from_mask(0x00FF_0000),
            BitMaskSpec::from_mask(0x0000_FF00),
            BitMaskSpec::from_mask(0x0000_00FF),
            BitMaskSpec::from_mask(0xFF00_0000),
        ],
        _ => [BitMaskSpec::from_mask(0); 4],
    }
}

/// Decode a DIB where `BITMAPINFO` (`bmi`) and pixel bits (`bits`) are separate slices
/// (as in EMF `EMR_STRETCHDIBITS` / `EMR_BITBLT` / `EMR_ALPHABLEND`).
pub fn decode_dib(bmi: &[u8], bits: &[u8]) -> Option<DecodedDib> {
    let hdr = parse_dib_header(bmi)?;
    decode_dib_pixels(&hdr, bits)
}

/// Decode a contiguous DIB buffer (`BITMAPINFO` immediately followed by pixel bits,
/// as in WMF `META_STRETCHDIB` / `META_DIBSTRETCHBLT` / `META_DIBCREATEPATTERNBRUSH`).
pub fn decode_dib_contiguous(data: &[u8]) -> Option<DecodedDib> {
    let hdr = parse_dib_header(data)?;
    let bits = data.get(hdr.bits_offset_in_bmi..)?;
    decode_dib_pixels(&hdr, bits)
}

fn decode_dib_pixels(hdr: &ParsedDibHeader, bits: &[u8]) -> Option<DecodedDib> {
    let w = hdr.width as usize;
    let h = hdr.height as usize;
    let total_bytes = w.checked_mul(h)?.checked_mul(4)?;
    let mut rgba = vec![0u8; total_bytes];

    // Fill default opaque alpha for indexed/RLE decoding
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    match hdr.compression {
        BI_RLE8 if hdr.bit_count == 8 => {
            decode_rle8(hdr, bits, &mut rgba);
            return Some(DecodedDib {
                width: hdr.width,
                height: hdr.height,
                rgba,
            });
        }
        BI_RLE4 if hdr.bit_count == 4 => {
            decode_rle4(hdr, bits, &mut rgba);
            return Some(DecodedDib {
                width: hdr.width,
                height: hdr.height,
                rgba,
            });
        }
        BI_RGB | BI_BITFIELDS => {}
        _ => return None,
    }

    let bpp = usize::from(hdr.bit_count);
    if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return None;
    }
    let row_bits = w.checked_mul(bpp)?;
    let stride = row_bits.div_ceil(32).checked_mul(4)?;

    // Track if 32-bpp BI_RGB carries any non-zero alpha byte (distinguish BGRX vs BGRA).
    let mut saw_nonzero_alpha = false;

    for src_row in 0..h {
        let row_off = src_row.checked_mul(stride)?;
        if row_off >= bits.len() {
            break;
        }
        let row_slice = &bits[row_off..bits.len().min(row_off + stride)];
        let dst_row = if hdr.top_down {
            src_row
        } else {
            h - 1 - src_row
        };
        let dst_row_off = dst_row * w * 4;

        match bpp {
            1 => {
                for x in 0..w {
                    let byte = *row_slice.get(x / 8).unwrap_or(&0);
                    let idx = ((byte >> (7 - (x % 8))) & 1) as usize;
                    let c = hdr.palette.get(idx).copied().unwrap_or(if idx == 0 {
                        [0, 0, 0, 255]
                    } else {
                        [255, 255, 255, 255]
                    });
                    rgba[dst_row_off + x * 4..dst_row_off + x * 4 + 4].copy_from_slice(&c);
                }
            }
            4 => {
                for x in 0..w {
                    let byte = *row_slice.get(x / 2).unwrap_or(&0);
                    let idx = if x % 2 == 0 {
                        (byte >> 4) & 0x0F
                    } else {
                        byte & 0x0F
                    } as usize;
                    let c = hdr.palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                    rgba[dst_row_off + x * 4..dst_row_off + x * 4 + 4].copy_from_slice(&c);
                }
            }
            8 => {
                for x in 0..w {
                    let idx = *row_slice.get(x).unwrap_or(&0) as usize;
                    let c = hdr
                        .palette
                        .get(idx)
                        .copied()
                        .unwrap_or([idx as u8, idx as u8, idx as u8, 255]);
                    rgba[dst_row_off + x * 4..dst_row_off + x * 4 + 4].copy_from_slice(&c);
                }
            }
            16 => {
                for x in 0..w {
                    let off = x * 2;
                    if off + 2 > row_slice.len() {
                        break;
                    }
                    let val = u32::from(u16::from_le_bytes([row_slice[off], row_slice[off + 1]]));
                    let r = hdr.masks[0].extract(val);
                    let g = hdr.masks[1].extract(val);
                    let b = hdr.masks[2].extract(val);
                    let a = if hdr.has_alpha_mask {
                        hdr.masks[3].extract(val)
                    } else {
                        255
                    };
                    rgba[dst_row_off + x * 4..dst_row_off + x * 4 + 4]
                        .copy_from_slice(&[r, g, b, a]);
                }
            }
            24 => {
                for x in 0..w {
                    let off = x * 3;
                    if off + 3 > row_slice.len() {
                        break;
                    }
                    let b = row_slice[off];
                    let g = row_slice[off + 1];
                    let r = row_slice[off + 2];
                    rgba[dst_row_off + x * 4..dst_row_off + x * 4 + 4]
                        .copy_from_slice(&[r, g, b, 255]);
                }
            }
            32 => {
                for x in 0..w {
                    let off = x * 4;
                    if off + 4 > row_slice.len() {
                        break;
                    }
                    let (r, g, b, a) = if hdr.compression == BI_BITFIELDS {
                        let val = u32::from_le_bytes([
                            row_slice[off],
                            row_slice[off + 1],
                            row_slice[off + 2],
                            row_slice[off + 3],
                        ]);
                        (
                            hdr.masks[0].extract(val),
                            hdr.masks[1].extract(val),
                            hdr.masks[2].extract(val),
                            if hdr.has_alpha_mask {
                                hdr.masks[3].extract(val)
                            } else {
                                255
                            },
                        )
                    } else {
                        let a_raw = row_slice[off + 3];
                        if a_raw != 0 {
                            saw_nonzero_alpha = true;
                        }
                        (
                            row_slice[off + 2],
                            row_slice[off + 1],
                            row_slice[off],
                            a_raw,
                        )
                    };
                    rgba[dst_row_off + x * 4..dst_row_off + x * 4 + 4]
                        .copy_from_slice(&[r, g, b, a]);
                }
            }
            _ => unreachable!(),
        }
    }

    // Standard 32-bpp BGRX DIBs leave the 4th byte as 0 for every pixel; make them opaque.
    if bpp == 32 && hdr.compression == BI_RGB && !saw_nonzero_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    Some(DecodedDib {
        width: hdr.width,
        height: hdr.height,
        rgba,
    })
}

fn set_indexed_pixel(hdr: &ParsedDibHeader, rgba: &mut [u8], x: usize, y: usize, idx: usize) {
    let w = hdr.width as usize;
    let h = hdr.height as usize;
    if x >= w || y >= h {
        return;
    }
    let dst_row = if hdr.top_down { y } else { h - 1 - y };
    let off = (dst_row * w + x) * 4;
    if off + 4 <= rgba.len() {
        let c = hdr
            .palette
            .get(idx)
            .copied()
            .unwrap_or([idx as u8, idx as u8, idx as u8, 255]);
        rgba[off..off + 4].copy_from_slice(&c);
    }
}

fn decode_rle8(hdr: &ParsedDibHeader, bits: &[u8], rgba: &mut [u8]) {
    let mut x = 0usize;
    let mut y = 0usize;
    let mut i = 0usize;
    let h = hdr.height as usize;
    while i + 1 < bits.len() && y < h {
        let count = bits[i] as usize;
        let val = bits[i + 1];
        i += 2;
        if count > 0 {
            for _ in 0..count {
                set_indexed_pixel(hdr, rgba, x, y, val as usize);
                x += 1;
            }
        } else {
            match val {
                0 => {
                    // End of line
                    x = 0;
                    y += 1;
                }
                1 => break, // End of bitmap
                2 => {
                    // Delta
                    if i + 1 >= bits.len() {
                        break;
                    }
                    x = x.saturating_add(bits[i] as usize);
                    y = y.saturating_add(bits[i + 1] as usize);
                    i += 2;
                }
                abs_cnt => {
                    let n = abs_cnt as usize;
                    for _ in 0..n {
                        if i >= bits.len() {
                            break;
                        }
                        set_indexed_pixel(hdr, rgba, x, y, bits[i] as usize);
                        x += 1;
                        i += 1;
                    }
                    // Absolute runs are padded to 16-bit word boundary
                    if n % 2 == 1 {
                        i = i.saturating_add(1);
                    }
                }
            }
        }
    }
}

fn decode_rle4(hdr: &ParsedDibHeader, bits: &[u8], rgba: &mut [u8]) {
    let mut x = 0usize;
    let mut y = 0usize;
    let mut i = 0usize;
    let h = hdr.height as usize;
    while i + 1 < bits.len() && y < h {
        let count = bits[i] as usize;
        let val = bits[i + 1];
        i += 2;
        if count > 0 {
            let hi = ((val >> 4) & 0x0F) as usize;
            let lo = (val & 0x0F) as usize;
            for k in 0..count {
                set_indexed_pixel(hdr, rgba, x, y, if k % 2 == 0 { hi } else { lo });
                x += 1;
            }
        } else {
            match val {
                0 => {
                    x = 0;
                    y += 1;
                }
                1 => break,
                2 => {
                    if i + 1 >= bits.len() {
                        break;
                    }
                    x = x.saturating_add(bits[i] as usize);
                    y = y.saturating_add(bits[i + 1] as usize);
                    i += 2;
                }
                abs_cnt => {
                    let n = abs_cnt as usize;
                    let byte_len = n.div_ceil(2);
                    for k in 0..n {
                        let byte_idx = i + k / 2;
                        if byte_idx >= bits.len() {
                            break;
                        }
                        let b = bits[byte_idx];
                        let idx = if k % 2 == 0 {
                            (b >> 4) & 0x0F
                        } else {
                            b & 0x0F
                        } as usize;
                        set_indexed_pixel(hdr, rgba, x, y, idx);
                        x += 1;
                    }
                    i = i.saturating_add(byte_len);
                    if byte_len % 2 == 1 {
                        i = i.saturating_add(1);
                    }
                }
            }
        }
    }
}

/// Pending `SRCAND` mask blit awaiting a matching `SRCPAINT` / `SRCINVERT` foreground blit
/// to compose a transparent RGBA sprite.
#[derive(Debug, Clone)]
pub struct PendingMaskBlit {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub mask: DecodedDib,
}

/// Composites consecutive `SRCAND` (mask) + `SRCPAINT`/`SRCINVERT` (foreground) DIB blits
/// targeting the same destination rectangle into a single transparent RGBA image.
#[derive(Debug, Default)]
pub struct Rop3MaskPairCompositor {
    pending: Option<PendingMaskBlit>,
}

impl Rop3MaskPairCompositor {
    pub fn new() -> Self {
        Self { pending: None }
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Take any unpaired pending mask blit (e.g., before non-blit drawing or EOF).
    pub fn take_pending(&mut self) -> Option<PendingMaskBlit> {
        self.pending.take()
    }

    /// Submit a DIB blit with its ROP3 code.
    /// Returns zero, one, or two `(x, y, width, height, DecodedDib)` images ready to emit.
    pub fn push_blit(
        &mut self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        rop3: u32,
        dib: DecodedDib,
    ) -> Vec<(f64, f64, f64, f64, DecodedDib)> {
        let mut out = Vec::new();
        match rop3 {
            ROP3_SRCAND => {
                if let Some(prev) = self.pending.take() {
                    out.push((prev.x, prev.y, prev.width, prev.height, prev.mask));
                }
                self.pending = Some(PendingMaskBlit {
                    x,
                    y,
                    width,
                    height,
                    mask: dib,
                });
            }
            ROP3_SRCPAINT | ROP3_SRCINVERT => {
                if let Some(prev) = self.pending.take() {
                    let same_rect = (prev.x - x).abs() < 1.5
                        && (prev.y - y).abs() < 1.5
                        && (prev.width - width).abs() < 1.5
                        && (prev.height - height).abs() < 1.5;
                    if same_rect {
                        let composed = compose_mask_and_foreground(&prev.mask, &dib);
                        out.push((x, y, width, height, composed));
                    } else {
                        out.push((prev.x, prev.y, prev.width, prev.height, prev.mask));
                        out.push((x, y, width, height, dib));
                    }
                } else {
                    out.push((x, y, width, height, dib));
                }
            }
            ROP3_NOTSRCCOPY => {
                if let Some(prev) = self.pending.take() {
                    out.push((prev.x, prev.y, prev.width, prev.height, prev.mask));
                }
                let mut inv = dib;
                inv.invert_rgb();
                out.push((x, y, width, height, inv));
            }
            _ => {
                if let Some(prev) = self.pending.take() {
                    out.push((prev.x, prev.y, prev.width, prev.height, prev.mask));
                }
                out.push((x, y, width, height, dib));
            }
        }
        out
    }
}

/// Combine an `SRCAND` mask image (white = transparent background, black = opaque foreground)
/// with an `SRCPAINT` foreground image into a single RGBA image with proper alpha transparency.
pub fn compose_mask_and_foreground(mask: &DecodedDib, fg: &DecodedDib) -> DecodedDib {
    let w = fg.width.max(1);
    let h = fg.height.max(1);
    let mut out = fg.rgba.clone();
    let mw = mask.width.max(1);
    let mh = mask.height.max(1);

    for y in 0..h {
        let my = ((u64::from(y) * u64::from(mh)) / u64::from(h)) as u32;
        for x in 0..w {
            let mx = ((u64::from(x) * u64::from(mw)) / u64::from(w)) as u32;
            let m_off = ((my as usize) * (mw as usize) + (mx as usize)) * 4;
            let f_off = ((y as usize) * (w as usize) + (x as usize)) * 4;
            if m_off + 3 < mask.rgba.len() && f_off + 3 < out.len() {
                let lum = (u16::from(mask.rgba[m_off])
                    + u16::from(mask.rgba[m_off + 1])
                    + u16::from(mask.rgba[m_off + 2]))
                    / 3;
                if lum >= 128 {
                    // Transparent mask pixel (destination preserved under SRCAND; white in mask)
                    out[f_off + 3] = 0;
                } else {
                    out[f_off + 3] = 255;
                }
            }
        }
    }

    DecodedDib {
        width: fg.width,
        height: fg.height,
        rgba: out,
    }
}

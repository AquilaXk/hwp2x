//! Clean-room pure-Rust image format decoders (BMP, GIF87a/89a, TIFF, ICO/CUR, PNG, baseline JPEG)
//! with strict dimension/memory DoS-bomb guards (`MAX_IMAGE_PIXELS = 64M`).

use crate::paint::raster_pro::resample::{RgbaImage, validate_image_dimensions};
use crate::paint::raster_pro::{RasterError, RasterResult};
use flate2::read::ZlibDecoder;
use std::io::{Cursor, Read};

/// Maximum number of TIFF IFD entries accepted in a single directory.
const MAX_TIFF_IFD_ENTRIES: usize = 4096;
/// Maximum number of ICO/CUR directory entries accepted.
const MAX_ICO_ENTRIES: usize = 256;
/// Maximum decompressed strip/image byte budget (4 bytes × MAX_IMAGE_PIXELS).
const MAX_DECOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

/// Detected raster image container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Bmp,
    Gif,
    Tiff,
    Ico,
    Cur,
}

/// Sniff image format purely from leading magic bytes.
pub fn sniff_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() >= 8 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(ImageFormat::Png);
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.len() >= 2 && bytes[0] == b'B' && bytes[1] == b'M' {
        return Some(ImageFormat::Bmp);
    }
    if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 4
        && ((bytes[0] == b'I' && bytes[1] == b'I' && bytes[2] == 42 && bytes[3] == 0)
            || (bytes[0] == b'M' && bytes[1] == b'M' && bytes[2] == 0 && bytes[3] == 42))
    {
        return Some(ImageFormat::Tiff);
    }
    if bytes.len() >= 6 && bytes[0] == 0 && bytes[1] == 0 && bytes[3] == 0 {
        if bytes[2] == 1 {
            return Some(ImageFormat::Ico);
        }
        if bytes[2] == 2 {
            return Some(ImageFormat::Cur);
        }
    }
    None
}

/// Unified magic-byte-sniffing image decoder returning straight RGBA8 [`RgbaImage`].
///
/// Supports PNG, baseline JPEG, BMP, GIF87a/89a, TIFF, and ICO/CUR.
pub fn decode_image_rgba(bytes: &[u8]) -> RasterResult<RgbaImage> {
    match sniff_image_format(bytes) {
        Some(ImageFormat::Png) => decode_png(bytes),
        Some(ImageFormat::Jpeg) => decode_jpeg(bytes),
        Some(ImageFormat::Bmp) => decode_bmp(bytes),
        Some(ImageFormat::Gif) => decode_gif(bytes),
        Some(ImageFormat::Tiff) => decode_tiff(bytes),
        Some(ImageFormat::Ico | ImageFormat::Cur) => decode_ico(bytes),
        None => Err(RasterError::UnsupportedFormat(
            "unrecognized image magic bytes".to_string(),
        )),
    }
}

// ============================================================================
// 1. PNG Decoder (bounds-checked wrapper around `png` crate)
// ============================================================================

/// Decode PNG bytes into straight RGBA8 [`RgbaImage`], validating dimensions before allocation.
pub fn decode_png(bytes: &[u8]) -> RasterResult<RgbaImage> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| RasterError::MalformedImage(format!("PNG header error: {e}")))?;

    let info = reader.info();
    let width = info.width;
    let height = info.height;
    let pixels = validate_image_dimensions(width, height)?;

    let out_buf_size = reader.output_buffer_size();
    if out_buf_size as u64 > MAX_DECOMPRESSED_BYTES {
        return Err(RasterError::InvalidDimensions {
            width,
            height,
            max_pixels: crate::paint::raster_pro::MAX_IMAGE_PIXELS,
        });
    }

    let mut raw = vec![0u8; out_buf_size];
    let frame = reader
        .next_frame(&mut raw)
        .map_err(|e| RasterError::MalformedImage(format!("PNG decode error: {e}")))?;
    let src = &raw[..frame.buffer_size()];

    let mut rgba = Vec::with_capacity(pixels * 4);
    match frame.color_type {
        png::ColorType::Rgba => {
            if src.len() < pixels * 4 {
                return Err(RasterError::MalformedImage(
                    "truncated PNG RGBA data".into(),
                ));
            }
            rgba.extend_from_slice(&src[..pixels * 4]);
        }
        png::ColorType::Rgb => {
            if src.len() < pixels * 3 {
                return Err(RasterError::MalformedImage("truncated PNG RGB data".into()));
            }
            for px in src[..pixels * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            if src.len() < pixels * 2 {
                return Err(RasterError::MalformedImage("truncated PNG GA data".into()));
            }
            for px in src[..pixels * 2].as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            if src.len() < pixels {
                return Err(RasterError::MalformedImage(
                    "truncated PNG Gray data".into(),
                ));
            }
            for &g in &src[..pixels] {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => {
            return Err(RasterError::MalformedImage(
                "unexpected unexpanded indexed PNG".into(),
            ));
        }
    }

    RgbaImage::from_rgba(width, height, rgba)
}

// ============================================================================
// 2. Clean-Room BMP Decoder (1/4/8/16/24/32-bpp, RLE8/RLE4, BITFIELDS, +/-H)
// ============================================================================

const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;

fn read_u16_le(b: &[u8], off: usize) -> RasterResult<u16> {
    let slice = b
        .get(off..off + 2)
        .ok_or_else(|| RasterError::MalformedImage("unexpected EOF reading u16 LE".into()))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> RasterResult<u32> {
    let slice = b
        .get(off..off + 4)
        .ok_or_else(|| RasterError::MalformedImage("unexpected EOF reading u32 LE".into()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(b: &[u8], off: usize) -> RasterResult<i32> {
    let slice = b
        .get(off..off + 4)
        .ok_or_else(|| RasterError::MalformedImage("unexpected EOF reading i32 LE".into()))?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Extract an 8-bit normalized channel from a masked bitfield pixel value.
#[inline]
fn extract_bitfield(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else {
        ((u64::from(val) * 255 + u64::from(max_val) / 2) / u64::from(max_val)).min(255) as u8
    }
}

/// Decode a Windows/OS2 BMP file (`BM` header + DIB) into straight RGBA8 [`RgbaImage`].
pub fn decode_bmp(bytes: &[u8]) -> RasterResult<RgbaImage> {
    if bytes.len() < 26 || bytes[0] != b'B' || bytes[1] != b'M' {
        return Err(RasterError::MalformedImage(
            "invalid BMP magic or too short".into(),
        ));
    }
    let pixel_offset = read_u32_le(bytes, 10)? as usize;
    if pixel_offset >= bytes.len() {
        return Err(RasterError::MalformedImage(
            "BMP pixel offset past EOF".into(),
        ));
    }
    decode_bmp_dib(&bytes[14..], Some(pixel_offset.saturating_sub(14)), false)
}

/// Internal DIB decoder shared by [`decode_bmp`] and [`decode_ico`].
fn decode_bmp_dib(
    dib: &[u8],
    pixel_offset_override: Option<usize>,
    is_ico_xor_and: bool,
) -> RasterResult<RgbaImage> {
    if dib.len() < 12 {
        return Err(RasterError::MalformedImage(
            "truncated BMP DIB header".into(),
        ));
    }
    let header_size = read_u32_le(dib, 0)? as usize;
    if header_size > dib.len() {
        return Err(RasterError::MalformedImage(
            "BMP DIB header exceeds data".into(),
        ));
    }

    let (
        width,
        height,
        top_down,
        bpp,
        compression,
        colors_used,
        mut r_mask,
        mut g_mask,
        mut b_mask,
        mut a_mask,
        palette_entry_size,
    ) = if header_size == 12 {
        // BITMAPCOREHEADER (OS/2)
        let w = u32::from(read_u16_le(dib, 4)?);
        let h = u32::from(read_u16_le(dib, 6)?);
        let bpp = read_u16_le(dib, 10)?;
        (
            w, h, false, bpp, BI_RGB, 0u32, 0u32, 0u32, 0u32, 0u32, 3usize,
        )
    } else if header_size >= 40 {
        let raw_w = read_i32_le(dib, 4)?;
        let raw_h = read_i32_le(dib, 8)?;
        if raw_w <= 0 || raw_h == 0 || raw_h == i32::MIN {
            return Err(RasterError::InvalidDimensions {
                width: raw_w.max(0) as u32,
                height: 0,
                max_pixels: crate::paint::raster_pro::MAX_IMAGE_PIXELS,
            });
        }
        let top_down = raw_h < 0;
        let mut h = raw_h.unsigned_abs();
        if is_ico_xor_and {
            h /= 2;
        }
        let bpp = read_u16_le(dib, 14)?;
        let comp = read_u32_le(dib, 16)?;
        let clr_used = read_u32_le(dib, 32)?;
        let mut rm = 0u32;
        let mut gm = 0u32;
        let mut bm = 0u32;
        let mut am = 0u32;
        if header_size >= 52 {
            rm = read_u32_le(dib, 40)?;
            gm = read_u32_le(dib, 44)?;
            bm = read_u32_le(dib, 48)?;
        }
        if header_size >= 56 {
            am = read_u32_le(dib, 52)?;
        }
        (
            raw_w as u32,
            h,
            top_down,
            bpp,
            comp,
            clr_used,
            rm,
            gm,
            bm,
            am,
            4usize,
        )
    } else {
        return Err(RasterError::MalformedImage(format!(
            "unsupported BMP DIB header size {header_size}"
        )));
    };

    validate_image_dimensions(width, height)?;

    if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(RasterError::MalformedImage(format!(
            "unsupported BMP bpp {bpp}"
        )));
    }

    // Read explicit BITFIELDS masks after a 40-byte BITMAPINFOHEADER if needed.
    let mut cursor = header_size;
    if header_size == 40 && (compression == BI_BITFIELDS || compression == BI_ALPHABITFIELDS) {
        r_mask = read_u32_le(dib, cursor)?;
        g_mask = read_u32_le(dib, cursor + 4)?;
        b_mask = read_u32_le(dib, cursor + 8)?;
        cursor += 12;
        if compression == BI_ALPHABITFIELDS {
            a_mask = read_u32_le(dib, cursor)?;
            cursor += 4;
        }
    }

    // Default masks for 16-bpp and 32-bpp when BI_RGB.
    if compression == BI_RGB && bpp == 16 {
        r_mask = 0x7C00;
        g_mask = 0x03E0;
        b_mask = 0x001F;
        a_mask = 0;
    } else if compression == BI_RGB && bpp == 32 {
        r_mask = 0x00FF_0000;
        g_mask = 0x0000_FF00;
        b_mask = 0x0000_00FF;
        a_mask = 0xFF00_0000;
    }

    // Palette for <= 8 bpp.
    let mut palette: Vec<[u8; 4]> = Vec::new();
    if bpp <= 8 {
        let max_entries = 1usize << bpp;
        let count = if colors_used == 0 {
            max_entries
        } else {
            (colors_used as usize).min(max_entries)
        };
        let pal_bytes = count * palette_entry_size;
        if cursor + pal_bytes > dib.len() {
            return Err(RasterError::MalformedImage(
                "truncated BMP color palette".into(),
            ));
        }
        palette.reserve(count);
        for i in 0..count {
            let p = cursor + i * palette_entry_size;
            palette.push([dib[p + 2], dib[p + 1], dib[p], 255]);
        }
        cursor += pal_bytes;
    }

    let pixel_start = pixel_offset_override.unwrap_or(cursor);
    if pixel_start > dib.len() {
        return Err(RasterError::MalformedImage(
            "BMP pixel start out of bounds".into(),
        ));
    }
    let pixels = &dib[pixel_start..];
    let mut img = RgbaImage::new(width, height)?;
    let w = width as usize;
    let h = height as usize;

    let row_y = |row: usize| -> usize { if top_down { row } else { h - 1 - row } };

    match compression {
        BI_RLE8 => {
            if bpp != 8 {
                return Err(RasterError::MalformedImage(
                    "RLE8 requires 8-bpp BMP".into(),
                ));
            }
            decode_bmp_rle8(pixels, w, h, top_down, &palette, &mut img)?;
            return Ok(img);
        }
        BI_RLE4 => {
            if bpp != 4 {
                return Err(RasterError::MalformedImage(
                    "RLE4 requires 4-bpp BMP".into(),
                ));
            }
            decode_bmp_rle4(pixels, w, h, top_down, &palette, &mut img)?;
            return Ok(img);
        }
        BI_RGB | BI_BITFIELDS | BI_ALPHABITFIELDS => {}
        other => {
            return Err(RasterError::UnsupportedFormat(format!(
                "unsupported BMP compression {other}"
            )));
        }
    }

    let row_stride = (w * (bpp as usize)).div_ceil(32) * 4;
    let xor_bytes = row_stride
        .checked_mul(h)
        .ok_or_else(|| RasterError::MalformedImage("BMP row stride overflow".into()))?;
    if pixels.len() < xor_bytes {
        return Err(RasterError::MalformedImage(
            "truncated BMP pixel array".into(),
        ));
    }

    let mut any_nonzero_alpha = false;
    for row in 0..h {
        let src = &pixels[row * row_stride..(row + 1) * row_stride];
        let dy = row_y(row);
        let dst_row = dy * w * 4;
        match bpp {
            1 => {
                for x in 0..w {
                    let bit = (src[x / 8] >> (7 - (x & 7))) & 1;
                    let c = palette.get(bit as usize).copied().unwrap_or([0, 0, 0, 255]);
                    img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&c);
                }
            }
            4 => {
                for x in 0..w {
                    let byte = src[x / 2];
                    let idx = if (x & 1) == 0 { byte >> 4 } else { byte & 0x0F };
                    let c = palette.get(idx as usize).copied().unwrap_or([0, 0, 0, 255]);
                    img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&c);
                }
            }
            8 => {
                for x in 0..w {
                    let c = palette
                        .get(src[x] as usize)
                        .copied()
                        .unwrap_or([0, 0, 0, 255]);
                    img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&c);
                }
            }
            16 => {
                for x in 0..w {
                    let raw = u32::from(u16::from_le_bytes([src[x * 2], src[x * 2 + 1]]));
                    let r = extract_bitfield(raw, r_mask);
                    let g = extract_bitfield(raw, g_mask);
                    let b = extract_bitfield(raw, b_mask);
                    let a = if a_mask != 0 {
                        extract_bitfield(raw, a_mask)
                    } else {
                        255
                    };
                    img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
            24 => {
                for x in 0..w {
                    let p = x * 3;
                    img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&[
                        src[p + 2],
                        src[p + 1],
                        src[p],
                        255,
                    ]);
                }
            }
            32 => {
                for x in 0..w {
                    let p = x * 4;
                    let raw = u32::from_le_bytes([src[p], src[p + 1], src[p + 2], src[p + 3]]);
                    let r = extract_bitfield(raw, r_mask);
                    let g = extract_bitfield(raw, g_mask);
                    let b = extract_bitfield(raw, b_mask);
                    let a = if a_mask != 0 {
                        extract_bitfield(raw, a_mask)
                    } else {
                        255
                    };
                    if a != 0 {
                        any_nonzero_alpha = true;
                    }
                    img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
            _ => unreachable!(),
        }
    }

    // Standard Windows 32-bpp BI_RGB BMPs often leave the unused 4th byte as 0x00.
    // Treat all-zero alpha in BI_RGB 32-bpp as opaque unless an explicit alpha mask was given.
    if bpp == 32 && compression == BI_RGB && !any_nonzero_alpha {
        for px in img.data.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    // For ICO embedded DIBs without real 32-bit alpha, apply the trailing 1-bpp AND mask.
    if is_ico_xor_and && (bpp < 32 || !any_nonzero_alpha) {
        let and_stride = w.div_ceil(32) * 4;
        if let Some(and_mask) = pixels.get(xor_bytes..xor_bytes + and_stride * h) {
            for row in 0..h {
                let dy = row_y(row);
                let mask_row = &and_mask[row * and_stride..(row + 1) * and_stride];
                let dst_row = dy * w * 4;
                for x in 0..w {
                    let transparent = ((mask_row[x / 8] >> (7 - (x & 7))) & 1) != 0;
                    if transparent {
                        img.data[dst_row + x * 4 + 3] = 0;
                    }
                }
            }
        }
    }

    Ok(img)
}

fn decode_bmp_rle8(
    src: &[u8],
    w: usize,
    h: usize,
    top_down: bool,
    palette: &[[u8; 4]],
    img: &mut RgbaImage,
) -> RasterResult<()> {
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut row = 0usize;

    while pos + 1 < src.len() {
        let count = src[pos] as usize;
        let val = src[pos + 1];
        pos += 2;

        if count > 0 {
            let color = palette.get(val as usize).copied().unwrap_or([0, 0, 0, 255]);
            if row < h {
                let dy = if top_down { row } else { h - 1 - row };
                for _ in 0..count {
                    if x < w {
                        img.set_pixel(x as u32, dy as u32, color);
                    }
                    x += 1;
                }
            }
        } else {
            match val {
                0 => {
                    x = 0;
                    row += 1;
                }
                1 => break,
                2 => {
                    if pos + 1 >= src.len() {
                        break;
                    }
                    x = x.saturating_add(src[pos] as usize);
                    row = row.saturating_add(src[pos + 1] as usize);
                    pos += 2;
                }
                abs_count => {
                    let n = abs_count as usize;
                    if pos + n > src.len() {
                        return Err(RasterError::MalformedImage("truncated BMP RLE8 run".into()));
                    }
                    if row < h {
                        let dy = if top_down { row } else { h - 1 - row };
                        for i in 0..n {
                            let idx = src[pos + i] as usize;
                            let c = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
                            if x < w {
                                img.set_pixel(x as u32, dy as u32, c);
                            }
                            x += 1;
                        }
                    }
                    pos += n;
                    if (n & 1) == 1 && pos < src.len() {
                        pos += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

fn decode_bmp_rle4(
    src: &[u8],
    w: usize,
    h: usize,
    top_down: bool,
    palette: &[[u8; 4]],
    img: &mut RgbaImage,
) -> RasterResult<()> {
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut row = 0usize;

    while pos + 1 < src.len() {
        let count = src[pos] as usize;
        let val = src[pos + 1];
        pos += 2;

        if count > 0 {
            let hi = palette
                .get((val >> 4) as usize)
                .copied()
                .unwrap_or([0, 0, 0, 255]);
            let lo = palette
                .get((val & 0x0F) as usize)
                .copied()
                .unwrap_or([0, 0, 0, 255]);
            if row < h {
                let dy = if top_down { row } else { h - 1 - row };
                for i in 0..count {
                    if x < w {
                        img.set_pixel(x as u32, dy as u32, if (i & 1) == 0 { hi } else { lo });
                    }
                    x += 1;
                }
            }
        } else {
            match val {
                0 => {
                    x = 0;
                    row += 1;
                }
                1 => break,
                2 => {
                    if pos + 1 >= src.len() {
                        break;
                    }
                    x = x.saturating_add(src[pos] as usize);
                    row = row.saturating_add(src[pos + 1] as usize);
                    pos += 2;
                }
                abs_count => {
                    let n = abs_count as usize;
                    let byte_len = n.div_ceil(2);
                    if pos + byte_len > src.len() {
                        return Err(RasterError::MalformedImage("truncated BMP RLE4 run".into()));
                    }
                    if row < h {
                        let dy = if top_down { row } else { h - 1 - row };
                        for i in 0..n {
                            let b = src[pos + i / 2];
                            let idx = if (i & 1) == 0 { b >> 4 } else { b & 0x0F };
                            let c = palette.get(idx as usize).copied().unwrap_or([0, 0, 0, 255]);
                            if x < w {
                                img.set_pixel(x as u32, dy as u32, c);
                            }
                            x += 1;
                        }
                    }
                    pos += byte_len;
                    if (byte_len & 1) == 1 && pos < src.len() {
                        pos += 1;
                    }
                }
            }
        }
    }
    Ok(())
}

// ============================================================================
// 3. Clean-Room GIF87a / GIF89a Decoder (LZW, GCE Transparency, Interlace)
// ============================================================================

/// Decode the first frame of a GIF87a / GIF89a image into straight RGBA8 [`RgbaImage`].
pub fn decode_gif(bytes: &[u8]) -> RasterResult<RgbaImage> {
    if bytes.len() < 13 || (!bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a")) {
        return Err(RasterError::MalformedImage("invalid GIF signature".into()));
    }

    let screen_w = u32::from(read_u16_le(bytes, 6)?);
    let screen_h = u32::from(read_u16_le(bytes, 8)?);
    validate_image_dimensions(screen_w, screen_h)?;

    let packed = bytes[10];
    let has_gct = (packed & 0x80) != 0;
    let gct_count = 1usize << ((packed & 0x07) + 1);
    let mut pos = 13usize;

    let global_ct = if has_gct {
        let ct_bytes = gct_count * 3;
        if pos + ct_bytes > bytes.len() {
            return Err(RasterError::MalformedImage(
                "truncated GIF global color table".into(),
            ));
        }
        let mut ct = Vec::with_capacity(gct_count);
        for c in bytes[pos..pos + ct_bytes].as_chunks::<3>().0 {
            ct.push([c[0], c[1], c[2], 255]);
        }
        pos += ct_bytes;
        Some(ct)
    } else {
        None
    };

    let mut transparent_idx: Option<u8> = None;

    while pos < bytes.len() {
        let block = bytes[pos];
        pos += 1;
        match block {
            0x21 => {
                // Extension block
                if pos >= bytes.len() {
                    return Err(RasterError::MalformedImage(
                        "truncated GIF extension".into(),
                    ));
                }
                let label = bytes[pos];
                pos += 1;
                if label == 0xF9 {
                    // Graphic Control Extension
                    if pos >= bytes.len() {
                        return Err(RasterError::MalformedImage("truncated GIF GCE".into()));
                    }
                    let blk_size = bytes[pos] as usize;
                    pos += 1;
                    if blk_size >= 4 && pos + blk_size <= bytes.len() {
                        let gce_packed = bytes[pos];
                        let t_idx = bytes[pos + 3];
                        transparent_idx = if (gce_packed & 0x01) != 0 {
                            Some(t_idx)
                        } else {
                            None
                        };
                    }
                    pos = pos.saturating_add(blk_size);
                    // Skip remaining sub-blocks until 0 terminator
                    pos = skip_gif_sub_blocks(bytes, pos)?;
                } else {
                    pos = skip_gif_sub_blocks(bytes, pos)?;
                }
            }
            0x2C => {
                // Image Descriptor (extract first frame)
                if pos + 9 > bytes.len() {
                    return Err(RasterError::MalformedImage(
                        "truncated GIF image descriptor".into(),
                    ));
                }
                let left = u32::from(read_u16_le(bytes, pos)?);
                let top = u32::from(read_u16_le(bytes, pos + 2)?);
                let img_w = u32::from(read_u16_le(bytes, pos + 4)?);
                let img_h = u32::from(read_u16_le(bytes, pos + 6)?);
                let img_packed = bytes[pos + 8];
                pos += 9;

                let frame_pixels = validate_image_dimensions(img_w, img_h)?;
                let has_lct = (img_packed & 0x80) != 0;
                let interlaced = (img_packed & 0x40) != 0;
                let lct_count = 1usize << ((img_packed & 0x07) + 1);

                let local_ct = if has_lct {
                    let ct_bytes = lct_count * 3;
                    if pos + ct_bytes > bytes.len() {
                        return Err(RasterError::MalformedImage(
                            "truncated GIF local color table".into(),
                        ));
                    }
                    let mut ct = Vec::with_capacity(lct_count);
                    for c in bytes[pos..pos + ct_bytes].as_chunks::<3>().0 {
                        ct.push([c[0], c[1], c[2], 255]);
                    }
                    pos += ct_bytes;
                    Some(ct)
                } else {
                    None
                };

                let color_table =
                    local_ct
                        .as_deref()
                        .or(global_ct.as_deref())
                        .ok_or_else(|| {
                            RasterError::MalformedImage("GIF frame has no color table".into())
                        })?;

                if pos >= bytes.len() {
                    return Err(RasterError::MalformedImage(
                        "missing GIF LZW min code size".into(),
                    ));
                }
                let min_code_size = bytes[pos];
                pos += 1;
                if !(2..=8).contains(&min_code_size) {
                    return Err(RasterError::MalformedImage(format!(
                        "invalid GIF LZW min code size {min_code_size}"
                    )));
                }

                // Collect concatenated LZW sub-blocks
                let mut lzw_data = Vec::new();
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    if pos + sub_len > bytes.len() {
                        return Err(RasterError::MalformedImage(
                            "truncated GIF LZW sub-block".into(),
                        ));
                    }
                    lzw_data.extend_from_slice(&bytes[pos..pos + sub_len]);
                    pos += sub_len;
                }

                let indices = decode_gif_lzw(&lzw_data, min_code_size, frame_pixels)?;
                let mut canvas = RgbaImage::new(screen_w, screen_h)?;
                let fw = img_w as usize;
                let fh = img_h as usize;

                // Map decoded sequential rows to output frame rows (handling 4-pass interlacing).
                let row_order = if interlaced {
                    gif_interlace_row_map(fh)
                } else {
                    (0..fh).collect()
                };

                for (src_row, &dst_frame_row) in row_order.iter().enumerate() {
                    let dy = top.saturating_add(dst_frame_row as u32);
                    if dy >= screen_h {
                        continue;
                    }
                    let row_start = src_row * fw;
                    for fx in 0..fw {
                        let idx_pos = row_start + fx;
                        if idx_pos >= indices.len() {
                            break;
                        }
                        let c_idx = indices[idx_pos];
                        if transparent_idx == Some(c_idx) {
                            continue;
                        }
                        let dx = left.saturating_add(fx as u32);
                        if dx >= screen_w {
                            continue;
                        }
                        let rgba = color_table
                            .get(c_idx as usize)
                            .copied()
                            .unwrap_or([0, 0, 0, 255]);
                        canvas.set_pixel(dx, dy, rgba);
                    }
                }
                return Ok(canvas);
            }
            0x3B => break, // Trailer
            _ => {
                return Err(RasterError::MalformedImage(format!(
                    "unexpected GIF block marker 0x{block:02X}"
                )));
            }
        }
    }

    Err(RasterError::MalformedImage(
        "GIF contained no image frames".into(),
    ))
}

fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> RasterResult<usize> {
    while pos < bytes.len() {
        let len = bytes[pos] as usize;
        pos += 1;
        if len == 0 {
            return Ok(pos);
        }
        if pos + len > bytes.len() {
            return Err(RasterError::MalformedImage(
                "truncated GIF sub-block".into(),
            ));
        }
        pos += len;
    }
    Err(RasterError::MalformedImage(
        "unterminated GIF sub-block".into(),
    ))
}

fn gif_interlace_row_map(height: usize) -> Vec<usize> {
    let mut rows = Vec::with_capacity(height);
    for &(start, step) in &[(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
        let mut y = start;
        while y < height {
            rows.push(y);
            y += step;
        }
    }
    rows
}

/// Clean-room GIF variable-width LSB-first LZW decompressor (up to 12-bit / 4096 entries).
fn decode_gif_lzw(data: &[u8], min_code_size: u8, max_pixels: usize) -> RasterResult<Vec<u8>> {
    const MAX_TABLE: usize = 4096;
    let clear_code: u16 = 1u16 << min_code_size;
    let eoi_code: u16 = clear_code + 1;

    let mut prefix = [0u16; MAX_TABLE];
    let mut suffix = [0u8; MAX_TABLE];
    let mut stack = [0u8; MAX_TABLE];

    for (i, slot) in suffix.iter_mut().enumerate().take(clear_code as usize) {
        *slot = i as u8;
    }

    let mut code_size: u32 = u32::from(min_code_size) + 1;
    let mut next_code: u16 = eoi_code + 1;
    let mut prev_code: Option<u16> = None;
    let mut first_char: u8 = 0;

    let mut out = Vec::with_capacity(max_pixels.min(65_536));
    let mut bit_buf: u32 = 0;
    let mut bit_count: u32 = 0;
    let mut byte_pos: usize = 0;

    let mut read_code = |bits: u32| -> Option<u16> {
        while bit_count < bits {
            if byte_pos >= data.len() {
                return None;
            }
            bit_buf |= u32::from(data[byte_pos]) << bit_count;
            byte_pos += 1;
            bit_count += 8;
        }
        let mask = (1u32 << bits) - 1;
        let code = (bit_buf & mask) as u16;
        bit_buf >>= bits;
        bit_count -= bits;
        Some(code)
    };

    while let Some(code) = read_code(code_size) {
        if code == clear_code {
            code_size = u32::from(min_code_size) + 1;
            next_code = eoi_code + 1;
            prev_code = None;
            continue;
        }
        if code == eoi_code {
            break;
        }

        let mut stack_len = 0usize;
        let mut cur = code;

        if cur >= next_code {
            if cur > next_code {
                return Err(RasterError::Decompression(format!(
                    "GIF LZW code {cur} exceeds table size {next_code}"
                )));
            }
            let Some(prev) = prev_code else {
                return Err(RasterError::Decompression(
                    "GIF LZW KwKwK code without previous code".into(),
                ));
            };
            if stack_len >= MAX_TABLE {
                return Err(RasterError::Decompression("GIF LZW stack overflow".into()));
            }
            stack[stack_len] = first_char;
            stack_len += 1;
            cur = prev;
        }

        while cur >= clear_code {
            if stack_len >= MAX_TABLE {
                return Err(RasterError::Decompression("GIF LZW cycle detected".into()));
            }
            stack[stack_len] = suffix[cur as usize];
            stack_len += 1;
            cur = prefix[cur as usize];
        }

        first_char = cur as u8;
        if stack_len >= MAX_TABLE {
            return Err(RasterError::Decompression("GIF LZW stack overflow".into()));
        }
        stack[stack_len] = first_char;
        stack_len += 1;

        while stack_len > 0 && out.len() < max_pixels {
            stack_len -= 1;
            out.push(stack[stack_len]);
        }

        if let Some(prev) = prev_code
            && (next_code as usize) < MAX_TABLE
        {
            prefix[next_code as usize] = prev;
            suffix[next_code as usize] = first_char;
            next_code += 1;
            if (next_code as u32) == (1u32 << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        prev_code = Some(code);

        if out.len() >= max_pixels {
            break;
        }
    }

    Ok(out)
}

// ============================================================================
// 4. Clean-Room TIFF Decoder (II/MM, Uncompressed/PackBits/Deflate, Gray/RGB/RGBA/Palette/CMYK)
// ============================================================================

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, b: &[u8], off: usize) -> RasterResult<u16> {
        let s = b
            .get(off..off + 2)
            .ok_or_else(|| RasterError::MalformedImage("TIFF unexpected EOF (u16)".into()))?;
        Ok(match self {
            Self::Little => u16::from_le_bytes([s[0], s[1]]),
            Self::Big => u16::from_be_bytes([s[0], s[1]]),
        })
    }

    fn u32(self, b: &[u8], off: usize) -> RasterResult<u32> {
        let s = b
            .get(off..off + 4)
            .ok_or_else(|| RasterError::MalformedImage("TIFF unexpected EOF (u32)".into()))?;
        Ok(match self {
            Self::Little => u32::from_le_bytes([s[0], s[1], s[2], s[3]]),
            Self::Big => u32::from_be_bytes([s[0], s[1], s[2], s[3]]),
        })
    }
}

fn read_tiff_tag_values(
    bytes: &[u8],
    endian: Endian,
    field_type: u16,
    count: u32,
    val_off_pos: usize,
) -> RasterResult<Vec<u32>> {
    let elem_size: usize = match field_type {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        _ => return Ok(Vec::new()),
    };
    let count_us = count as usize;
    if count_us > 1_048_576 {
        return Err(RasterError::MalformedImage(
            "TIFF tag count too large".into(),
        ));
    }
    let total_bytes = count_us
        .checked_mul(elem_size)
        .ok_or_else(|| RasterError::MalformedImage("TIFF tag size overflow".into()))?;
    let data_pos = if total_bytes <= 4 {
        val_off_pos
    } else {
        endian.u32(bytes, val_off_pos)? as usize
    };
    if data_pos + total_bytes > bytes.len() {
        return Err(RasterError::MalformedImage(
            "TIFF tag payload out of bounds".into(),
        ));
    }

    let mut out = Vec::with_capacity(count_us);
    for i in 0..count_us {
        let p = data_pos + i * elem_size;
        let v = match elem_size {
            1 => u32::from(bytes[p]),
            2 => u32::from(endian.u16(bytes, p)?),
            4 => endian.u32(bytes, p)?,
            _ => 0,
        };
        out.push(v);
    }
    Ok(out)
}

/// Decode a baseline TIFF (`II` little-endian or `MM` big-endian) into straight RGBA8 [`RgbaImage`].
///
/// Supports Uncompressed (1), PackBits (32773), and Deflate (8 / 32946), horizontal differencing
/// predictor (2), and Grayscale / RGB / RGBA / Palette / CMYK color spaces.
pub fn decode_tiff(bytes: &[u8]) -> RasterResult<RgbaImage> {
    if bytes.len() < 8 {
        return Err(RasterError::MalformedImage("TIFF header too short".into()));
    }
    let endian = match (bytes[0], bytes[1]) {
        (b'I', b'I') => Endian::Little,
        (b'M', b'M') => Endian::Big,
        _ => {
            return Err(RasterError::MalformedImage(
                "invalid TIFF byte-order mark".into(),
            ));
        }
    };
    if endian.u16(bytes, 2)? != 42 {
        return Err(RasterError::MalformedImage("invalid TIFF magic 42".into()));
    }
    let ifd_offset = endian.u32(bytes, 4)? as usize;
    if ifd_offset + 2 > bytes.len() {
        return Err(RasterError::MalformedImage(
            "TIFF IFD offset out of bounds".into(),
        ));
    }

    let entry_count = endian.u16(bytes, ifd_offset)? as usize;
    if entry_count == 0 || entry_count > MAX_TIFF_IFD_ENTRIES {
        return Err(RasterError::MalformedImage(format!(
            "invalid TIFF IFD entry count {entry_count}"
        )));
    }

    let mut width = 0u32;
    let mut height = 0u32;
    let mut bits_per_sample: Vec<u32> = Vec::new();
    let mut compression = 1u32;
    let mut photometric = 1u32;
    let mut strip_offsets: Vec<u32> = Vec::new();
    let mut samples_per_pixel = 1u32;
    let mut rows_per_strip = u32::MAX;
    let mut strip_byte_counts: Vec<u32> = Vec::new();
    let mut planar_config = 1u32;
    let mut predictor = 1u32;
    let mut color_map: Vec<u32> = Vec::new();
    let mut extra_samples: Vec<u32> = Vec::new();

    for i in 0..entry_count {
        let entry_pos = ifd_offset + 2 + i * 12;
        if entry_pos + 12 > bytes.len() {
            return Err(RasterError::MalformedImage(
                "truncated TIFF IFD entry".into(),
            ));
        }
        let tag = endian.u16(bytes, entry_pos)?;
        let ftype = endian.u16(bytes, entry_pos + 2)?;
        let count = endian.u32(bytes, entry_pos + 4)?;
        let val_pos = entry_pos + 8;

        match tag {
            256 => {
                width = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(0)
            }
            257 => {
                height = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(0)
            }
            258 => bits_per_sample = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?,
            259 => {
                compression = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(1)
            }
            262 => {
                photometric = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(1)
            }
            273 => strip_offsets = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?,
            277 => {
                samples_per_pixel = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(1)
            }
            278 => {
                rows_per_strip = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(u32::MAX)
            }
            279 => strip_byte_counts = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?,
            284 => {
                planar_config = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(1)
            }
            317 => {
                predictor = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?
                    .first()
                    .copied()
                    .unwrap_or(1)
            }
            320 => color_map = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?,
            338 => extra_samples = read_tiff_tag_values(bytes, endian, ftype, count, val_pos)?,
            _ => {}
        }
    }

    validate_image_dimensions(width, height)?;
    if samples_per_pixel == 0 || samples_per_pixel > 8 {
        return Err(RasterError::MalformedImage(format!(
            "unsupported TIFF SamplesPerPixel {samples_per_pixel}"
        )));
    }
    let bps = bits_per_sample.first().copied().unwrap_or(8);
    if !matches!(bps, 1 | 4 | 8 | 16) {
        return Err(RasterError::UnsupportedFormat(format!(
            "unsupported TIFF BitsPerSample {bps}"
        )));
    }
    if strip_offsets.is_empty() {
        return Err(RasterError::MalformedImage(
            "TIFF missing StripOffsets".into(),
        ));
    }
    if rows_per_strip == 0 || rows_per_strip > height {
        rows_per_strip = height;
    }

    let w = width as usize;
    let h = height as usize;
    let spp = samples_per_pixel as usize;
    let rps = rows_per_strip as usize;

    let samples_per_row_in_strip = if planar_config == 2 { 1 } else { spp };
    let row_bytes = (w * samples_per_row_in_strip * (bps as usize)).div_ceil(8);
    let expected_total_bytes = row_bytes
        .checked_mul(h)
        .and_then(|v| {
            if planar_config == 2 {
                v.checked_mul(spp)
            } else {
                Some(v)
            }
        })
        .ok_or_else(|| RasterError::MalformedImage("TIFF buffer size overflow".into()))?;
    if expected_total_bytes as u64 > MAX_DECOMPRESSED_BYTES {
        return Err(RasterError::InvalidDimensions {
            width,
            height,
            max_pixels: crate::paint::raster_pro::MAX_IMAGE_PIXELS,
        });
    }

    let strips_per_plane = h.div_ceil(rps);
    let mut raw_bytes = Vec::with_capacity(expected_total_bytes);

    for (strip_idx, &offset) in strip_offsets.iter().enumerate() {
        let start = offset as usize;
        if start >= bytes.len() {
            return Err(RasterError::MalformedImage(
                "TIFF strip offset out of bounds".into(),
            ));
        }
        let strip_len = strip_byte_counts
            .get(strip_idx)
            .map(|&c| c as usize)
            .unwrap_or_else(|| bytes.len().saturating_sub(start));
        let end = start
            .checked_add(strip_len)
            .ok_or_else(|| RasterError::MalformedImage("TIFF strip length overflow".into()))?;
        if end > bytes.len() {
            return Err(RasterError::MalformedImage(
                "truncated TIFF strip data".into(),
            ));
        }
        let strip_slice = &bytes[start..end];

        let strip_row_idx = (strip_idx % strips_per_plane) * rps;
        let strip_rows = rps.min(h.saturating_sub(strip_row_idx));
        let expected_strip_bytes = strip_rows * row_bytes;

        let mut decoded_strip = match compression {
            1 => strip_slice[..strip_slice.len().min(expected_strip_bytes)].to_vec(),
            32773 => decode_packbits(strip_slice, expected_strip_bytes)?,
            8 | 32946 => decode_zlib_bounded(strip_slice, expected_strip_bytes as u64)?,
            other => {
                return Err(RasterError::UnsupportedFormat(format!(
                    "unsupported TIFF compression {other}"
                )));
            }
        };

        if predictor == 2 && bps == 8 {
            for r in 0..strip_rows {
                let r_start = r * row_bytes;
                let r_end = (r_start + row_bytes).min(decoded_strip.len());
                let row_buf = &mut decoded_strip[r_start..r_end];
                for i in samples_per_row_in_strip..row_buf.len() {
                    row_buf[i] = row_buf[i].wrapping_add(row_buf[i - samples_per_row_in_strip]);
                }
            }
        }

        raw_bytes.extend_from_slice(&decoded_strip);
    }

    if raw_bytes.len() < expected_total_bytes {
        return Err(RasterError::MalformedImage(
            "insufficient decoded TIFF scanline bytes".into(),
        ));
    }

    let associated_alpha = extra_samples.first().copied() == Some(1);
    let mut img = RgbaImage::new(width, height)?;

    // Helper to extract 8-bit sample for `(x, y, c)` from either chunky or planar layout.
    let plane_bytes = row_bytes * h;
    let get_sample_u8 = |x: usize, y: usize, c: usize| -> u8 {
        let (base_off, sample_idx) = if planar_config == 2 {
            (c * plane_bytes + y * row_bytes, x)
        } else {
            (y * row_bytes, x * spp + c)
        };
        match bps {
            8 => raw_bytes[base_off + sample_idx],
            16 => {
                let p = base_off + sample_idx * 2;
                let v = match endian {
                    Endian::Little => u16::from_le_bytes([raw_bytes[p], raw_bytes[p + 1]]),
                    Endian::Big => u16::from_be_bytes([raw_bytes[p], raw_bytes[p + 1]]),
                };
                (v >> 8) as u8
            }
            4 => {
                let b = raw_bytes[base_off + sample_idx / 2];
                let nib = if (sample_idx & 1) == 0 {
                    b >> 4
                } else {
                    b & 0x0F
                };
                if photometric == 3 { nib } else { nib * 17 }
            }
            1 => {
                let bit = (raw_bytes[base_off + sample_idx / 8] >> (7 - (sample_idx & 7))) & 1;
                if photometric == 3 { bit } else { bit * 255 }
            }
            _ => 0,
        }
    };

    for y in 0..h {
        let dst_row = y * w * 4;
        for x in 0..w {
            let rgba = match photometric {
                0 => {
                    // WhiteIsZero Grayscale
                    let g = 255 - get_sample_u8(x, y, 0);
                    let a = if spp >= 2 {
                        get_sample_u8(x, y, 1)
                    } else {
                        255
                    };
                    [g, g, g, a]
                }
                1 => {
                    // BlackIsZero Grayscale
                    let g = get_sample_u8(x, y, 0);
                    let a = if spp >= 2 {
                        get_sample_u8(x, y, 1)
                    } else {
                        255
                    };
                    [g, g, g, a]
                }
                2 => {
                    // RGB / RGBA
                    let r = get_sample_u8(x, y, 0);
                    let g = if spp >= 2 { get_sample_u8(x, y, 1) } else { r };
                    let b = if spp >= 3 { get_sample_u8(x, y, 2) } else { r };
                    let a = if spp >= 4 {
                        get_sample_u8(x, y, 3)
                    } else {
                        255
                    };
                    if associated_alpha && a > 0 && a < 255 {
                        let unpremul = |ch: u8| -> u8 {
                            ((u32::from(ch) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8
                        };
                        [unpremul(r), unpremul(g), unpremul(b), a]
                    } else {
                        [r, g, b, a]
                    }
                }
                3 => {
                    // Palette ColorMap (3 * 2^bps 16-bit entries: R plane, G plane, B plane)
                    let idx = get_sample_u8(x, y, 0) as usize;
                    let pal_len = 1usize << bps.min(8);
                    let r = color_map.get(idx).map(|&v| (v >> 8) as u8).unwrap_or(0);
                    let g = color_map
                        .get(pal_len + idx)
                        .map(|&v| (v >> 8) as u8)
                        .unwrap_or(0);
                    let b = color_map
                        .get(pal_len * 2 + idx)
                        .map(|&v| (v >> 8) as u8)
                        .unwrap_or(0);
                    [r, g, b, 255]
                }
                5 => {
                    // CMYK
                    let c = u32::from(get_sample_u8(x, y, 0));
                    let m = u32::from(if spp >= 2 { get_sample_u8(x, y, 1) } else { 0 });
                    let y_ch = u32::from(if spp >= 3 { get_sample_u8(x, y, 2) } else { 0 });
                    let k = u32::from(if spp >= 4 { get_sample_u8(x, y, 3) } else { 0 });
                    let r = ((255 - c) * (255 - k) + 127) / 255;
                    let g = ((255 - m) * (255 - k) + 127) / 255;
                    let b = ((255 - y_ch) * (255 - k) + 127) / 255;
                    [r as u8, g as u8, b as u8, 255]
                }
                other => {
                    return Err(RasterError::UnsupportedFormat(format!(
                        "unsupported TIFF PhotometricInterpretation {other}"
                    )));
                }
            };
            img.data[dst_row + x * 4..dst_row + x * 4 + 4].copy_from_slice(&rgba);
        }
    }

    Ok(img)
}

/// Clean-room TIFF PackBits decompressor bounded to `max_out` bytes.
fn decode_packbits(src: &[u8], max_out: usize) -> RasterResult<Vec<u8>> {
    let mut out = Vec::with_capacity(max_out.min(65_536));
    let mut i = 0usize;
    while i < src.len() && out.len() < max_out {
        let n = src[i] as i8;
        i += 1;
        if n >= 0 {
            let count = (n as usize) + 1;
            if i + count > src.len() {
                return Err(RasterError::Decompression(
                    "truncated PackBits literal run".into(),
                ));
            }
            let take = count.min(max_out - out.len());
            out.extend_from_slice(&src[i..i + take]);
            i += count;
        } else if n != -128 {
            let count = (1 - i32::from(n)) as usize;
            if i >= src.len() {
                return Err(RasterError::Decompression(
                    "truncated PackBits repeat run".into(),
                ));
            }
            let val = src[i];
            i += 1;
            let take = count.min(max_out - out.len());
            out.resize(out.len() + take, val);
        }
    }
    Ok(out)
}

fn decode_zlib_bounded(src: &[u8], max_bytes: u64) -> RasterResult<Vec<u8>> {
    let decoder = ZlibDecoder::new(Cursor::new(src));
    let mut limited = decoder.take(max_bytes.saturating_add(1));
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|e| RasterError::Decompression(format!("TIFF Deflate error: {e}")))?;
    if out.len() as u64 > max_bytes {
        return Err(RasterError::Decompression(
            "TIFF Deflate strip exceeded expected uncompressed bound".into(),
        ));
    }
    Ok(out)
}

// ============================================================================
// 5. Clean-Room ICO / CUR Decoder (highest-res BMP DIB or embedded PNG entry)
// ============================================================================

/// Decode an ICO or CUR container by selecting the highest-resolution entry (tie-breaking on
/// highest bit depth) and decoding either its embedded PNG or DIB+AND-mask payload.
pub fn decode_ico(bytes: &[u8]) -> RasterResult<RgbaImage> {
    if bytes.len() < 6 {
        return Err(RasterError::MalformedImage("ICO header too short".into()));
    }
    let reserved = read_u16_le(bytes, 0)?;
    let kind = read_u16_le(bytes, 2)?;
    let count = read_u16_le(bytes, 4)? as usize;
    if reserved != 0 || (kind != 1 && kind != 2) || count == 0 || count > MAX_ICO_ENTRIES {
        return Err(RasterError::MalformedImage(
            "invalid ICO/CUR directory header".into(),
        ));
    }
    let dir_end = 6 + count * 16;
    if dir_end > bytes.len() {
        return Err(RasterError::MalformedImage(
            "truncated ICO/CUR directory entries".into(),
        ));
    }

    let mut best_entry: Option<(u64, u16, usize, usize)> = None; // (area, bpp, offset, size)
    for i in 0..count {
        let pos = 6 + i * 16;
        let w = if bytes[pos] == 0 {
            256u64
        } else {
            u64::from(bytes[pos])
        };
        let h = if bytes[pos + 1] == 0 {
            256u64
        } else {
            u64::from(bytes[pos + 1])
        };
        let bpp = read_u16_le(bytes, pos + 6)?;
        let size = read_u32_le(bytes, pos + 8)? as usize;
        let offset = read_u32_le(bytes, pos + 12)? as usize;
        if size == 0 || offset.checked_add(size).is_none_or(|end| end > bytes.len()) {
            continue;
        }
        let area = w * h;
        let is_better = match best_entry {
            None => true,
            Some((best_area, best_bpp, _, _)) => {
                area > best_area || (area == best_area && bpp > best_bpp)
            }
        };
        if is_better {
            best_entry = Some((area, bpp, offset, size));
        }
    }

    let (_, _, offset, size) = best_entry
        .ok_or_else(|| RasterError::MalformedImage("ICO has no valid image entries".into()))?;
    let payload = &bytes[offset..offset + size];

    if payload.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        decode_png(payload)
    } else {
        decode_bmp_dib(payload, None, true)
    }
}

// ============================================================================
// 6. Clean-Room Baseline Sequential JPEG Decoder (ITU-T T.81 SOF0 / SOF1)
// ============================================================================

const JPEG_ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Clone, Default)]
struct HuffmanTable {
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    symbols: Vec<u8>,
}

impl HuffmanTable {
    fn from_counts_and_symbols(counts: &[u8; 16], symbols: Vec<u8>) -> Self {
        let mut table = Self {
            min_code: [0; 17],
            max_code: [-1; 17],
            val_ptr: [0; 17],
            symbols,
        };
        let mut code = 0i32;
        let mut ptr = 0usize;
        for bits in 1..=16 {
            let cnt = counts[bits - 1] as usize;
            if cnt > 0 {
                table.val_ptr[bits] = ptr;
                table.min_code[bits] = code;
                code += cnt as i32;
                table.max_code[bits] = code - 1;
                ptr += cnt;
            }
            code <<= 1;
        }
        table
    }
}

#[derive(Clone, Copy, Default)]
struct JpegComponent {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    qt_id: u8,
    dc_id: u8,
    ac_id: u8,
}

struct JpegBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_count: u8,
}

impl<'a> JpegBitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn next_byte(&mut self) -> RasterResult<u8> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                self.pos += 1;
                return Ok(0xFF);
            }
            // Marker encountered inside entropy stream — backtrack and pad with zeros.
            self.pos -= 1;
            return Ok(0);
        }
        Ok(b)
    }

    fn read_bit(&mut self) -> RasterResult<u32> {
        if self.bit_count == 0 {
            let b = self.next_byte()?;
            self.bit_buf = u32::from(b);
            self.bit_count = 8;
        }
        self.bit_count -= 1;
        Ok((self.bit_buf >> self.bit_count) & 1)
    }

    fn read_bits(&mut self, n: u8) -> RasterResult<u32> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | self.read_bit()?;
        }
        Ok(val)
    }

    fn decode_huffman(&mut self, table: &HuffmanTable) -> RasterResult<u8> {
        let mut code = 0i32;
        for bits in 1..=16 {
            code = (code << 1) | (self.read_bit()? as i32);
            if code <= table.max_code[bits] {
                let idx = table.val_ptr[bits] + (code - table.min_code[bits]) as usize;
                return table.symbols.get(idx).copied().ok_or_else(|| {
                    RasterError::Decompression("JPEG Huffman index out of range".into())
                });
            }
        }
        Err(RasterError::Decompression(
            "invalid JPEG Huffman code".into(),
        ))
    }

    fn skip_restart_marker(&mut self) {
        self.bit_buf = 0;
        self.bit_count = 0;
        while self.pos + 1 < self.data.len() && self.data[self.pos] == 0xFF {
            let m = self.data[self.pos + 1];
            if (0xD0..=0xD7).contains(&m) {
                self.pos += 2;
                break;
            } else if m == 0xFF {
                self.pos += 1;
            } else {
                break;
            }
        }
    }
}

#[inline]
fn jpeg_extend(val: u32, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let threshold = 1u32 << (bits - 1);
    if val < threshold {
        (val as i32) - ((1i32 << bits) - 1)
    } else {
        val as i32
    }
}

/// Exact separable 8×8 Inverse Discrete Cosine Transform (ITU-T T.81 §A.3.3).
fn idct_8x8(block: &[i32; 64]) -> [u8; 64] {
    use std::f32::consts::PI;

    // Precompute cosine table on stack (64 floats).
    let mut cos_tab = [[0.0f32; 8]; 8];
    for (u, row) in cos_tab.iter_mut().enumerate() {
        let cu = if u == 0 {
            std::f32::consts::FRAC_1_SQRT_2
        } else {
            1.0
        };
        for (x, slot) in row.iter_mut().enumerate() {
            *slot = cu * (((2 * x + 1) * u) as f32 * PI / 16.0).cos();
        }
    }

    // 1D horizontal pass
    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for u in 0..8 {
                let coeff = block[y * 8 + u] as f32;
                if coeff != 0.0 {
                    sum += coeff * cos_tab[u][x];
                }
            }
            tmp[y * 8 + x] = sum * 0.5;
        }
    }

    // 1D vertical pass + level shift (+128)
    let mut out = [0u8; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for v in 0..8 {
                sum += tmp[v * 8 + x] * cos_tab[v][y];
            }
            out[y * 8 + x] = (sum * 0.5 + 128.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Clean-room baseline/extended sequential JPEG (`SOF0` / `SOF1`) decoder returning [`RgbaImage`].
pub fn decode_jpeg(bytes: &[u8]) -> RasterResult<RgbaImage> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(RasterError::MalformedImage(
            "invalid JPEG SOI marker".into(),
        ));
    }

    let mut qtables: [Option<[u16; 64]>; 4] = [None, None, None, None];
    let mut dc_tables: [Option<HuffmanTable>; 4] = [None, None, None, None];
    let mut ac_tables: [Option<HuffmanTable>; 4] = [None, None, None, None];
    let mut width = 0u32;
    let mut height = 0u32;
    let mut components: Vec<JpegComponent> = Vec::new();
    let mut restart_interval = 0u16;
    let mut pos = 2usize;

    while pos + 1 < bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        if marker == 0xD9 {
            break; // EOI
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            return Err(RasterError::MalformedImage(
                "truncated JPEG marker length".into(),
            ));
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err(RasterError::MalformedImage(
                "invalid JPEG segment length".into(),
            ));
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                // DQT
                let mut p = 0usize;
                while p < seg.len() {
                    let info = seg[p];
                    p += 1;
                    let prec = info >> 4;
                    let id = (info & 0x0F) as usize;
                    if id >= 4 {
                        return Err(RasterError::MalformedImage("invalid JPEG DQT id".into()));
                    }
                    let mut qt = [0u16; 64];
                    if prec == 0 {
                        if p + 64 > seg.len() {
                            return Err(RasterError::MalformedImage(
                                "truncated JPEG 8-bit DQT".into(),
                            ));
                        }
                        for k in 0..64 {
                            qt[k] = u16::from(seg[p + k]);
                        }
                        p += 64;
                    } else {
                        if p + 128 > seg.len() {
                            return Err(RasterError::MalformedImage(
                                "truncated JPEG 16-bit DQT".into(),
                            ));
                        }
                        for k in 0..64 {
                            qt[k] = u16::from_be_bytes([seg[p + k * 2], seg[p + k * 2 + 1]]);
                        }
                        p += 128;
                    }
                    qtables[id] = Some(qt);
                }
            }
            0xC4 => {
                // DHT
                let mut p = 0usize;
                while p < seg.len() {
                    if p + 17 > seg.len() {
                        return Err(RasterError::MalformedImage(
                            "truncated JPEG DHT header".into(),
                        ));
                    }
                    let info = seg[p];
                    let tc = info >> 4;
                    let th = (info & 0x0F) as usize;
                    if th >= 4 || tc > 1 {
                        return Err(RasterError::MalformedImage(
                            "invalid JPEG DHT class/id".into(),
                        ));
                    }
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[p + 1..p + 17]);
                    p += 17;
                    let sym_count: usize = counts.iter().map(|&c| c as usize).sum();
                    if p + sym_count > seg.len() {
                        return Err(RasterError::MalformedImage(
                            "truncated JPEG DHT symbols".into(),
                        ));
                    }
                    let table = HuffmanTable::from_counts_and_symbols(
                        &counts,
                        seg[p..p + sym_count].to_vec(),
                    );
                    p += sym_count;
                    if tc == 0 {
                        dc_tables[th] = Some(table);
                    } else {
                        ac_tables[th] = Some(table);
                    }
                }
            }
            0xDD => {
                // DRI
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]);
                }
            }
            0xC0 | 0xC1 => {
                // SOF0 / SOF1 (Baseline / Extended Sequential)
                if seg.len() < 6 {
                    return Err(RasterError::MalformedImage("truncated JPEG SOF".into()));
                }
                let precision = seg[0];
                if precision != 8 {
                    return Err(RasterError::UnsupportedFormat(format!(
                        "unsupported JPEG precision {precision}"
                    )));
                }
                height = u32::from(u16::from_be_bytes([seg[1], seg[2]]));
                width = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
                validate_image_dimensions(width, height)?;
                let nf = seg[5] as usize;
                if (nf != 1 && nf != 3) || seg.len() < 6 + nf * 3 {
                    return Err(RasterError::UnsupportedFormat(format!(
                        "unsupported JPEG component count {nf}"
                    )));
                }
                components.clear();
                for i in 0..nf {
                    let c = 6 + i * 3;
                    let hv = seg[c + 1];
                    let h_samp = (hv >> 4).clamp(1, 2);
                    let v_samp = (hv & 0x0F).clamp(1, 2);
                    components.push(JpegComponent {
                        id: seg[c],
                        h_samp,
                        v_samp,
                        qt_id: seg[c + 2] & 0x03,
                        dc_id: 0,
                        ac_id: 0,
                    });
                }
            }
            0xC2 => {
                return Err(RasterError::UnsupportedFormat(
                    "progressive JPEG (SOF2) not supported in clean-room baseline decoder".into(),
                ));
            }
            0xDA => {
                // SOS
                if width == 0 || height == 0 || components.is_empty() {
                    return Err(RasterError::MalformedImage("JPEG SOS before SOF".into()));
                }
                if seg.is_empty() {
                    return Err(RasterError::MalformedImage("empty JPEG SOS".into()));
                }
                let ns = seg[0] as usize;
                if ns != components.len() || seg.len() < 1 + ns * 2 + 3 {
                    return Err(RasterError::MalformedImage(
                        "invalid JPEG SOS component table".into(),
                    ));
                }
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let td_ta = seg[2 + i * 2];
                    if let Some(comp) = components.iter_mut().find(|c| c.id == cid) {
                        comp.dc_id = (td_ta >> 4) & 0x03;
                        comp.ac_id = td_ta & 0x03;
                    }
                }

                let max_h = components
                    .iter()
                    .map(|c| c.h_samp as usize)
                    .max()
                    .unwrap_or(1);
                let max_v = components
                    .iter()
                    .map(|c| c.v_samp as usize)
                    .max()
                    .unwrap_or(1);
                let mcu_w = max_h * 8;
                let mcu_h = max_v * 8;
                let mcus_x = (width as usize).div_ceil(mcu_w);
                let mcus_y = (height as usize).div_ceil(mcu_h);

                let mut planes: Vec<Vec<u8>> = components
                    .iter()
                    .map(|c| {
                        let pw = mcus_x * (c.h_samp as usize) * 8;
                        let ph = mcus_y * (c.v_samp as usize) * 8;
                        vec![128u8; pw * ph]
                    })
                    .collect();

                let mut reader = JpegBitReader::new(bytes, pos);
                let mut dc_pred = [0i32; 4];
                let mut mcu_counter = 0u32;

                for my in 0..mcus_y {
                    for mx in 0..mcus_x {
                        if restart_interval > 0
                            && mcu_counter > 0
                            && mcu_counter.is_multiple_of(u32::from(restart_interval))
                        {
                            reader.skip_restart_marker();
                            dc_pred = [0; 4];
                        }
                        for (ci, comp) in components.iter().enumerate() {
                            let qt = qtables[comp.qt_id as usize].ok_or_else(|| {
                                RasterError::MalformedImage(
                                    "missing JPEG quantization table".into(),
                                )
                            })?;
                            let dc_ht =
                                dc_tables[comp.dc_id as usize].as_ref().ok_or_else(|| {
                                    RasterError::MalformedImage(
                                        "missing JPEG DC Huffman table".into(),
                                    )
                                })?;
                            let ac_ht =
                                ac_tables[comp.ac_id as usize].as_ref().ok_or_else(|| {
                                    RasterError::MalformedImage(
                                        "missing JPEG AC Huffman table".into(),
                                    )
                                })?;

                            let plane_w = mcus_x * (comp.h_samp as usize) * 8;
                            for vy in 0..(comp.v_samp as usize) {
                                for hx in 0..(comp.h_samp as usize) {
                                    let mut coeffs = [0i32; 64];
                                    let dc_cat = reader.decode_huffman(dc_ht)?;
                                    if dc_cat > 15 {
                                        return Err(RasterError::Decompression(
                                            "invalid JPEG DC category".into(),
                                        ));
                                    }
                                    let dc_diff = jpeg_extend(reader.read_bits(dc_cat)?, dc_cat);
                                    dc_pred[ci] += dc_diff;
                                    coeffs[0] = dc_pred[ci] * i32::from(qt[0]);

                                    let mut k = 1usize;
                                    while k < 64 {
                                        let sym = reader.decode_huffman(ac_ht)?;
                                        if sym == 0x00 {
                                            break; // EOB
                                        }
                                        let run = (sym >> 4) as usize;
                                        let size = sym & 0x0F;
                                        if sym == 0xF0 {
                                            k += 16;
                                            continue;
                                        }
                                        k += run;
                                        if k >= 64 {
                                            break;
                                        }
                                        let ac_val = jpeg_extend(reader.read_bits(size)?, size);
                                        coeffs[JPEG_ZIGZAG[k]] = ac_val * i32::from(qt[k]);
                                        k += 1;
                                    }

                                    let pixels8 = idct_8x8(&coeffs);
                                    let bx = (mx * (comp.h_samp as usize) + hx) * 8;
                                    let by = (my * (comp.v_samp as usize) + vy) * 8;
                                    for py in 0..8 {
                                        let dst_off = (by + py) * plane_w + bx;
                                        planes[ci][dst_off..dst_off + 8]
                                            .copy_from_slice(&pixels8[py * 8..py * 8 + 8]);
                                    }
                                }
                            }
                        }
                        mcu_counter += 1;
                    }
                }

                // Assemble RGBA8 output with chroma upsampling & BT.601 YCbCr -> RGB.
                let mut img = RgbaImage::new(width, height)?;
                let w = width as usize;
                let h = height as usize;
                if components.len() == 1 {
                    let pw = mcus_x * (components[0].h_samp as usize) * 8;
                    for y in 0..h {
                        let drow = y * w * 4;
                        let srow = y * pw;
                        for x in 0..w {
                            let g = planes[0][srow + x];
                            img.data[drow + x * 4..drow + x * 4 + 4]
                                .copy_from_slice(&[g, g, g, 255]);
                        }
                    }
                } else {
                    let p0w = mcus_x * (components[0].h_samp as usize) * 8;
                    let p1w = mcus_x * (components[1].h_samp as usize) * 8;
                    let p2w = mcus_x * (components[2].h_samp as usize) * 8;
                    let h1_div = max_h / (components[1].h_samp as usize);
                    let v1_div = max_v / (components[1].v_samp as usize);
                    let h2_div = max_h / (components[2].h_samp as usize);
                    let v2_div = max_v / (components[2].v_samp as usize);

                    for y in 0..h {
                        let drow = y * w * 4;
                        for x in 0..w {
                            let y_val = f32::from(planes[0][y * p0w + x]);
                            let cb =
                                f32::from(planes[1][(y / v1_div) * p1w + (x / h1_div)]) - 128.0;
                            let cr =
                                f32::from(planes[2][(y / v2_div) * p2w + (x / h2_div)]) - 128.0;
                            let r = (y_val + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
                            let g = (y_val - 0.344_136 * cb - 0.714_136 * cr)
                                .round()
                                .clamp(0.0, 255.0) as u8;
                            let b = (y_val + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
                            img.data[drow + x * 4..drow + x * 4 + 4]
                                .copy_from_slice(&[r, g, b, 255]);
                        }
                    }
                }
                return Ok(img);
            }
            _ => {}
        }
    }

    Err(RasterError::MalformedImage(
        "JPEG missing SOS scan data".into(),
    ))
}

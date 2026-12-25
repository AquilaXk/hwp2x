//! Pure-Rust OpenType color bitmap strike extractors:
//! - `sbix`: Apple Standard Bitmap Graphics table (PNG / JPEG / TIFF / PDF / `dupe` strike selector by ppem)
//! - `CBLC` / `CBDT`: Google Color Bitmap Location & Data tables (IndexSubTable Formats 1–5 + CBDT Formats 17/18/19 embedded PNG emoji strikes)
//! - Pure-Rust PNG -> RGBA8 decoding (`DecodedRgbaBitmap`) with strict dimension/memory guards.

use super::{extract_sfnt_tables, read_i8, read_i16, read_tag, read_u8, read_u16, read_u32};
use std::io::Cursor;

/// Maximum `sbix` `dupe` indirection hops before aborting (cycle guard).
const MAX_SBIX_DUPE_HOPS: usize = 8;

/// Maximum decoded bitmap dimensions allowed for a single color emoji strike (2048x2048 = 16 MiB RGBA).
const MAX_BITMAP_DIM: u32 = 2048;

/// Image payload encoding stored inside an `sbix` or `CBDT` strike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BitmapFormat {
    Png,
    Jpeg,
    Tiff,
    Pdf,
    Mask,
    Unknown([u8; 4]),
}

impl BitmapFormat {
    pub const fn from_sbix_tag(tag: [u8; 4]) -> Self {
        match &tag {
            b"png " => Self::Png,
            b"jpg " | b"jpeg" => Self::Jpeg,
            b"tiff" => Self::Tiff,
            b"pdf " => Self::Pdf,
            b"mask" => Self::Mask,
            _ => Self::Unknown(tag),
        }
    }
}

/// Metrics accompanying an extracted bitmap glyph strike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BitmapGlyphMetrics {
    pub width: u16,
    pub height: u16,
    pub bearing_x: i16,
    pub bearing_y: i16,
    pub advance: u16,
    pub origin_offset_x: i16,
    pub origin_offset_y: i16,
}

/// Tightly packed 8-bit straight RGBA bitmap decoded from a PNG strike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRgbaBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Extracted color bitmap glyph strike from `sbix` or `CBLC`/`CBDT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitmapStrike {
    pub glyph_id: u16,
    pub ppem_x: u16,
    pub ppem_y: u16,
    pub format: BitmapFormat,
    pub metrics: BitmapGlyphMetrics,
    /// Raw encoded strike bytes (e.g. PNG or JPEG payload).
    pub data: Vec<u8>,
}

impl BitmapStrike {
    /// Decode embedded PNG bytes into tightly packed RGBA8 pixels.
    /// Returns `None` if the strike format is not PNG or the payload is malformed.
    pub fn decode_rgba(&self) -> Option<DecodedRgbaBitmap> {
        if self.format != BitmapFormat::Png || self.data.is_empty() {
            return None;
        }
        decode_png_to_rgba(&self.data)
    }
}

/// Pure-Rust PNG -> RGBA8 decoder backed by the workspace `png` crate.
pub fn decode_png_to_rgba(bytes: &[u8]) -> Option<DecodedRgbaBitmap> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    if width == 0 || height == 0 || width > MAX_BITMAP_DIM || height > MAX_BITMAP_DIM {
        return None;
    }
    let pixels = (width as usize).checked_mul(height as usize)?;
    let out_size = reader.output_buffer_size();
    let max_bytes = (MAX_BITMAP_DIM as usize) * (MAX_BITMAP_DIM as usize) * 4;
    if out_size > max_bytes {
        return None;
    }

    let mut raw = vec![0u8; out_size];
    let frame = reader.next_frame(&mut raw).ok()?;
    let src = &raw[..frame.buffer_size()];

    let mut rgba = Vec::with_capacity(pixels * 4);
    match frame.color_type {
        png::ColorType::Rgba => {
            if src.len() < pixels * 4 {
                return None;
            }
            rgba.extend_from_slice(&src[..pixels * 4]);
        }
        png::ColorType::Rgb => {
            if src.len() < pixels * 3 {
                return None;
            }
            for px in src[..pixels * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            if src.len() < pixels * 2 {
                return None;
            }
            for px in src[..pixels * 2].as_chunks::<2>().0 {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            if src.len() < pixels {
                return None;
            }
            for &g in &src[..pixels] {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => return None,
    }

    Some(DecodedRgbaBitmap {
        width,
        height,
        rgba,
    })
}

/// Select the best strike index for `target_ppem` from a list of available ppems:
/// prefers exact match, then smallest strike `>= target_ppem` (avoiding upscaling),
/// then largest strike `< target_ppem`.
fn select_best_ppem_index(ppems: &[u16], target_ppem: u16) -> Option<usize> {
    if ppems.is_empty() {
        return None;
    }
    let mut best_ge: Option<(usize, u16)> = None;
    let mut best_lt: Option<(usize, u16)> = None;
    for (idx, &ppem) in ppems.iter().enumerate() {
        if ppem == target_ppem {
            return Some(idx);
        }
        if ppem > target_ppem {
            if best_ge.is_none_or(|(_, cur)| ppem < cur) {
                best_ge = Some((idx, ppem));
            }
        } else if best_lt.is_none_or(|(_, cur)| ppem > cur) {
            best_lt = Some((idx, ppem));
        }
    }
    best_ge.or(best_lt).map(|(idx, _)| idx)
}

// ============================================================================
// 1. `sbix` — Standard Bitmap Graphics Table
// ============================================================================

/// Summary metadata for one strike table inside `sbix`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SbixStrikeInfo {
    pub ppem: u16,
    pub ppi: u16,
    pub offset: usize,
}

/// Zero-copy OpenType `sbix` table parser.
#[derive(Debug, Clone)]
pub struct SbixTable<'a> {
    data: &'a [u8],
    num_glyphs: u16,
    strikes: Vec<SbixStrikeInfo>,
}

impl<'a> SbixTable<'a> {
    /// Parse an OpenType `sbix` table using `num_glyphs` (from `maxp`).
    pub fn parse(data: &'a [u8], num_glyphs: u16) -> Option<Self> {
        if data.len() < 8 || num_glyphs == 0 {
            return None;
        }
        let version = read_u16(data, 0)?;
        if version != 1 {
            return None;
        }
        let num_strikes = read_u32(data, 4)? as usize;
        if num_strikes == 0 || num_strikes > 256 {
            return None;
        }
        let header_end = 8usize.checked_add(num_strikes.checked_mul(4)?)?;
        if header_end > data.len() {
            return None;
        }

        let min_strike_header =
            4usize.checked_add((usize::from(num_glyphs) + 1).checked_mul(4)?)?;
        let mut strikes = Vec::with_capacity(num_strikes);
        for i in 0..num_strikes {
            let offset = read_u32(data, 8 + i * 4)? as usize;
            if offset.checked_add(min_strike_header)? > data.len() {
                continue;
            }
            let ppem = read_u16(data, offset)?;
            let ppi = read_u16(data, offset + 2)?;
            strikes.push(SbixStrikeInfo { ppem, ppi, offset });
        }
        if strikes.is_empty() {
            return None;
        }

        Some(Self {
            data,
            num_glyphs,
            strikes,
        })
    }

    /// List all parsed strikes (`ppem`, `ppi`).
    #[inline]
    pub fn strikes(&self) -> &[SbixStrikeInfo] {
        &self.strikes
    }

    /// Select the optimal strike for `target_ppem` and extract the bitmap payload for `glyph_id`.
    pub fn glyph_bitmap(&self, glyph_id: u16, target_ppem: u16) -> Option<BitmapStrike> {
        if glyph_id >= self.num_glyphs {
            return None;
        }
        let ppems: Vec<u16> = self.strikes.iter().map(|s| s.ppem).collect();
        let best_idx = select_best_ppem_index(&ppems, target_ppem)?;
        if let Some(hit) = self.extract_from_strike(self.strikes[best_idx], glyph_id, 0) {
            return Some(hit);
        }
        // Fallback: if chosen strike has an empty slot for this glyph, check other strikes by closeness.
        let mut order: Vec<usize> = (0..self.strikes.len()).collect();
        order.sort_by_key(|&i| self.strikes[i].ppem.abs_diff(target_ppem));
        for idx in order {
            if idx == best_idx {
                continue;
            }
            if let Some(hit) = self.extract_from_strike(self.strikes[idx], glyph_id, 0) {
                return Some(hit);
            }
        }
        None
    }

    fn extract_from_strike(
        &self,
        strike: SbixStrikeInfo,
        glyph_id: u16,
        depth: usize,
    ) -> Option<BitmapStrike> {
        if depth > MAX_SBIX_DUPE_HOPS || glyph_id >= self.num_glyphs {
            return None;
        }
        let g = usize::from(glyph_id);
        let rel_start = read_u32(self.data, strike.offset + 4 + g * 4)? as usize;
        let rel_end = read_u32(self.data, strike.offset + 4 + (g + 1) * 4)? as usize;
        if rel_end <= rel_start {
            return None;
        }
        let len = rel_end - rel_start;
        if len < 8 {
            return None;
        }
        let abs_start = strike.offset.checked_add(rel_start)?;
        let abs_end = strike.offset.checked_add(rel_end)?;
        let glyph_data = self.data.get(abs_start..abs_end)?;

        let origin_offset_x = read_i16(glyph_data, 0)?;
        let origin_offset_y = read_i16(glyph_data, 2)?;
        let graphic_type = read_tag(glyph_data, 4)?;
        let payload = &glyph_data[8..];

        if &graphic_type == b"dupe" {
            let ref_gid = read_u16(payload, 0)?;
            return self.extract_from_strike(strike, ref_gid, depth + 1);
        }

        let format = BitmapFormat::from_sbix_tag(graphic_type);
        let (width, height) = if format == BitmapFormat::Png {
            png_dimensions(payload).unwrap_or((0, 0))
        } else {
            (0, 0)
        };

        Some(BitmapStrike {
            glyph_id,
            ppem_x: strike.ppem,
            ppem_y: strike.ppem,
            format,
            metrics: BitmapGlyphMetrics {
                width,
                height,
                bearing_x: origin_offset_x,
                bearing_y: origin_offset_y,
                advance: strike.ppem,
                origin_offset_x,
                origin_offset_y,
            },
            data: payload.to_vec(),
        })
    }
}

/// Fast PNG IHDR width/height peek (offset 16..24 after 8-byte signature + 8-byte IHDR header).
fn png_dimensions(bytes: &[u8]) -> Option<(u16, u16)> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 24 || bytes[..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = read_u32(bytes, 16)?;
    let h = read_u32(bytes, 20)?;
    Some((
        w.min(u32::from(u16::MAX)) as u16,
        h.min(u32::from(u16::MAX)) as u16,
    ))
}

// ============================================================================
// 2. `CBLC` / `CBDT` — Color Bitmap Location & Data Tables (Formats 17/18/19)
// ============================================================================

/// Parsed `BitmapSize` record (48 bytes) from `CBLC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CblcBitmapSize {
    pub index_subtable_array_offset: usize,
    pub index_tables_size: u32,
    pub number_of_index_subtables: u32,
    pub start_glyph_index: u16,
    pub end_glyph_index: u16,
    pub ppem_x: u8,
    pub ppem_y: u8,
    pub bit_depth: u8,
    pub flags: i8,
}

/// Zero-copy OpenType `CBLC` table parser (version 3.0).
#[derive(Debug, Clone)]
pub struct CblcTable<'a> {
    data: &'a [u8],
    sizes: Vec<CblcBitmapSize>,
}

/// Zero-copy OpenType `CBDT` table parser (version 3.0).
#[derive(Debug, Clone, Copy)]
pub struct CbdtTable<'a> {
    data: &'a [u8],
}

impl<'a> CbdtTable<'a> {
    /// Parse a `CBDT` table header (version 3.0).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 3 || minor != 0 {
            return None;
        }
        Some(Self { data })
    }
}

#[derive(Debug, Clone, Copy)]
struct GlyphLocation {
    image_format: u16,
    cbdt_offset: usize,
    cbdt_len: usize,
    shared_metrics: Option<BitmapGlyphMetrics>,
}

impl<'a> CblcTable<'a> {
    /// Parse a `CBLC` table (version 3.0).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 8 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 3 || minor != 0 {
            return None;
        }
        let num_sizes = read_u32(data, 4)? as usize;
        if num_sizes == 0 || num_sizes > 256 {
            return None;
        }
        let needed = 8usize.checked_add(num_sizes.checked_mul(48)?)?;
        if needed > data.len() {
            return None;
        }

        let mut sizes = Vec::with_capacity(num_sizes);
        for i in 0..num_sizes {
            let off = 8 + i * 48;
            let index_subtable_array_offset = read_u32(data, off)? as usize;
            let index_tables_size = read_u32(data, off + 4)?;
            let number_of_index_subtables = read_u32(data, off + 8)?;
            let start_glyph_index = read_u16(data, off + 40)?;
            let end_glyph_index = read_u16(data, off + 42)?;
            let ppem_x = read_u8(data, off + 44)?;
            let ppem_y = read_u8(data, off + 45)?;
            let bit_depth = read_u8(data, off + 46)?;
            let flags = read_i8(data, off + 47)?;
            sizes.push(CblcBitmapSize {
                index_subtable_array_offset,
                index_tables_size,
                number_of_index_subtables,
                start_glyph_index,
                end_glyph_index,
                ppem_x,
                ppem_y,
                bit_depth,
                flags,
            });
        }

        Some(Self { data, sizes })
    }

    #[inline]
    pub fn sizes(&self) -> &[CblcBitmapSize] {
        &self.sizes
    }

    /// Extract a PNG bitmap strike for `glyph_id` closest to `target_ppem` from `CBLC` + `CBDT`
    /// (supporting CBDT Formats 17, 18, and 19).
    pub fn glyph_bitmap(
        &self,
        cbdt: &CbdtTable<'_>,
        glyph_id: u16,
        target_ppem: u16,
    ) -> Option<BitmapStrike> {
        let candidates: Vec<(usize, u16)> = self
            .sizes
            .iter()
            .enumerate()
            .filter(|(_, s)| glyph_id >= s.start_glyph_index && glyph_id <= s.end_glyph_index)
            .map(|(i, s)| (i, u16::from(s.ppem_y.max(s.ppem_x))))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let ppems: Vec<u16> = candidates.iter().map(|&(_, p)| p).collect();
        let best_pos = select_best_ppem_index(&ppems, target_ppem)?;
        let size = self.sizes[candidates[best_pos].0];
        self.extract_glyph_in_size(size, cbdt, glyph_id)
    }

    fn extract_glyph_in_size(
        &self,
        size: CblcBitmapSize,
        cbdt: &CbdtTable<'_>,
        glyph_id: u16,
    ) -> Option<BitmapStrike> {
        let loc = self.locate_glyph(size, glyph_id)?;
        let slice = cbdt
            .data
            .get(loc.cbdt_offset..loc.cbdt_offset.checked_add(loc.cbdt_len)?)?;

        match loc.image_format {
            // Format 17: SmallGlyphMetrics (5 bytes) + uint32 dataLen + PNG bytes
            17 => {
                if slice.len() < 9 {
                    return None;
                }
                let height = u16::from(read_u8(slice, 0)?);
                let width = u16::from(read_u8(slice, 1)?);
                let bearing_x = i16::from(read_i8(slice, 2)?);
                let bearing_y = i16::from(read_i8(slice, 3)?);
                let advance = u16::from(read_u8(slice, 4)?);
                let data_len = read_u32(slice, 5)? as usize;
                let png_bytes = slice.get(9..9usize.checked_add(data_len)?)?;
                Some(BitmapStrike {
                    glyph_id,
                    ppem_x: u16::from(size.ppem_x),
                    ppem_y: u16::from(size.ppem_y),
                    format: BitmapFormat::Png,
                    metrics: BitmapGlyphMetrics {
                        width,
                        height,
                        bearing_x,
                        bearing_y,
                        advance,
                        origin_offset_x: bearing_x,
                        origin_offset_y: bearing_y,
                    },
                    data: png_bytes.to_vec(),
                })
            }
            // Format 18: BigGlyphMetrics (8 bytes) + uint32 dataLen + PNG bytes
            18 => {
                if slice.len() < 12 {
                    return None;
                }
                let metrics = parse_big_glyph_metrics(slice, 0)?;
                let data_len = read_u32(slice, 8)? as usize;
                let png_bytes = slice.get(12..12usize.checked_add(data_len)?)?;
                Some(BitmapStrike {
                    glyph_id,
                    ppem_x: u16::from(size.ppem_x),
                    ppem_y: u16::from(size.ppem_y),
                    format: BitmapFormat::Png,
                    metrics,
                    data: png_bytes.to_vec(),
                })
            }
            // Format 19: metrics in CBLC IndexSubTable Format 2/5 + uint32 dataLen + PNG bytes
            19 => {
                if slice.len() < 4 {
                    return None;
                }
                let data_len = read_u32(slice, 0)? as usize;
                let png_bytes = slice.get(4..4usize.checked_add(data_len)?)?;
                let mut metrics = loc.shared_metrics.unwrap_or_default();
                if (metrics.width == 0 || metrics.height == 0)
                    && let Some((w, h)) = png_dimensions(png_bytes)
                {
                    metrics.width = w;
                    metrics.height = h;
                }
                Some(BitmapStrike {
                    glyph_id,
                    ppem_x: u16::from(size.ppem_x),
                    ppem_y: u16::from(size.ppem_y),
                    format: BitmapFormat::Png,
                    metrics,
                    data: png_bytes.to_vec(),
                })
            }
            _ => None,
        }
    }

    fn locate_glyph(&self, size: CblcBitmapSize, glyph_id: u16) -> Option<GlyphLocation> {
        let array_off = size.index_subtable_array_offset;
        let count = size.number_of_index_subtables as usize;
        let array_end = array_off.checked_add(count.checked_mul(8)?)?;
        if array_end > self.data.len() {
            return None;
        }

        for i in 0..count {
            let rec_off = array_off + i * 8;
            let first = read_u16(self.data, rec_off)?;
            let last = read_u16(self.data, rec_off + 2)?;
            if glyph_id < first || glyph_id > last {
                continue;
            }
            let add_off = read_u32(self.data, rec_off + 4)? as usize;
            let sub_off = array_off.checked_add(add_off)?;
            let sub = self.data.get(sub_off..)?;

            let index_format = read_u16(sub, 0)?;
            let image_format = read_u16(sub, 2)?;
            let image_data_off = read_u32(sub, 4)? as usize;

            return match index_format {
                // Format 1: variable metrics, 4-byte offsets
                1 => {
                    let g_idx = usize::from(glyph_id - first);
                    let start = read_u32(sub, 8 + g_idx * 4)? as usize;
                    let end = read_u32(sub, 8 + (g_idx + 1) * 4)? as usize;
                    if end <= start {
                        return None;
                    }
                    Some(GlyphLocation {
                        image_format,
                        cbdt_offset: image_data_off.checked_add(start)?,
                        cbdt_len: end - start,
                        shared_metrics: None,
                    })
                }
                // Format 2: constant metrics (BigGlyphMetrics) & constant image size
                2 => {
                    let image_size = read_u32(sub, 8)? as usize;
                    if image_size == 0 {
                        return None;
                    }
                    let shared_metrics = parse_big_glyph_metrics(sub, 12);
                    let g_idx = usize::from(glyph_id - first);
                    let offset = image_data_off.checked_add(g_idx.checked_mul(image_size)?)?;
                    Some(GlyphLocation {
                        image_format,
                        cbdt_offset: offset,
                        cbdt_len: image_size,
                        shared_metrics,
                    })
                }
                // Format 3: variable metrics, 2-byte offsets
                3 => {
                    let g_idx = usize::from(glyph_id - first);
                    let start = usize::from(read_u16(sub, 8 + g_idx * 2)?);
                    let end = usize::from(read_u16(sub, 8 + (g_idx + 1) * 2)?);
                    if end <= start {
                        return None;
                    }
                    Some(GlyphLocation {
                        image_format,
                        cbdt_offset: image_data_off.checked_add(start)?,
                        cbdt_len: end - start,
                        shared_metrics: None,
                    })
                }
                // Format 4: sparse glyph ID + 2-byte offset pairs
                4 => {
                    let num_glyphs = read_u32(sub, 8)? as usize;
                    let table_end = 12usize.checked_add((num_glyphs + 1).checked_mul(4)?)?;
                    if table_end > sub.len() {
                        return None;
                    }
                    let mut lo = 0usize;
                    let mut hi = num_glyphs;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let gid = read_u16(sub, 12 + mid * 4)?;
                        match gid.cmp(&glyph_id) {
                            std::cmp::Ordering::Less => lo = mid + 1,
                            std::cmp::Ordering::Greater => hi = mid,
                            std::cmp::Ordering::Equal => {
                                let start = usize::from(read_u16(sub, 12 + mid * 4 + 2)?);
                                let end = usize::from(read_u16(sub, 12 + (mid + 1) * 4 + 2)?);
                                if end <= start {
                                    return None;
                                }
                                return Some(GlyphLocation {
                                    image_format,
                                    cbdt_offset: image_data_off.checked_add(start)?,
                                    cbdt_len: end - start,
                                    shared_metrics: None,
                                });
                            }
                        }
                    }
                    None
                }
                // Format 5: constant metrics (BigGlyphMetrics) + sparse sorted glyphIdArray
                5 => {
                    let image_size = read_u32(sub, 8)? as usize;
                    if image_size == 0 {
                        return None;
                    }
                    let shared_metrics = parse_big_glyph_metrics(sub, 12);
                    let num_glyphs = read_u32(sub, 20)? as usize;
                    let table_end = 24usize.checked_add(num_glyphs.checked_mul(2)?)?;
                    if table_end > sub.len() {
                        return None;
                    }
                    let mut lo = 0usize;
                    let mut hi = num_glyphs;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let gid = read_u16(sub, 24 + mid * 2)?;
                        match gid.cmp(&glyph_id) {
                            std::cmp::Ordering::Less => lo = mid + 1,
                            std::cmp::Ordering::Greater => hi = mid,
                            std::cmp::Ordering::Equal => {
                                let offset =
                                    image_data_off.checked_add(mid.checked_mul(image_size)?)?;
                                return Some(GlyphLocation {
                                    image_format,
                                    cbdt_offset: offset,
                                    cbdt_len: image_size,
                                    shared_metrics,
                                });
                            }
                        }
                    }
                    None
                }
                _ => None,
            };
        }
        None
    }
}

fn parse_big_glyph_metrics(buf: &[u8], off: usize) -> Option<BitmapGlyphMetrics> {
    let height = u16::from(read_u8(buf, off)?);
    let width = u16::from(read_u8(buf, off + 1)?);
    let bearing_x = i16::from(read_i8(buf, off + 2)?);
    let bearing_y = i16::from(read_i8(buf, off + 3)?);
    let advance = u16::from(read_u8(buf, off + 4)?);
    Some(BitmapGlyphMetrics {
        width,
        height,
        bearing_x,
        bearing_y,
        advance,
        origin_offset_x: bearing_x,
        origin_offset_y: bearing_y,
    })
}

// ============================================================================
// 3. Unified `ColorBitmapFont` Facade
// ============================================================================

/// Unified color bitmap strike accessor supporting both Apple `sbix` and Google `CBLC`/`CBDT`.
#[derive(Debug, Clone)]
pub struct ColorBitmapFont<'a> {
    pub sbix: Option<SbixTable<'a>>,
    pub cblc: Option<CblcTable<'a>>,
    pub cbdt: Option<CbdtTable<'a>>,
}

impl<'a> ColorBitmapFont<'a> {
    /// Parse `sbix` and/or `CBLC`/`CBDT` directly from an SFNT/TTC font buffer.
    pub fn parse_sfnt(font_bytes: &'a [u8], face_index: u32) -> Option<Self> {
        let tables = extract_sfnt_tables(font_bytes, face_index)?;
        let num_glyphs = tables
            .get(b"maxp")
            .and_then(|m| read_u16(m, 4))
            .unwrap_or(0);
        let sbix = tables
            .get(b"sbix")
            .copied()
            .and_then(|s| SbixTable::parse(s, num_glyphs));
        let cblc = tables.get(b"CBLC").copied().and_then(CblcTable::parse);
        let cbdt = tables.get(b"CBDT").copied().and_then(CbdtTable::parse);
        if sbix.is_none() && (cblc.is_none() || cbdt.is_none()) {
            return None;
        }
        Some(Self { sbix, cblc, cbdt })
    }

    /// Retrieve the best color bitmap strike for `(glyph_id, target_ppem)`, checking `sbix` first
    /// and then `CBLC`/`CBDT`.
    pub fn glyph_bitmap(&self, glyph_id: u16, target_ppem: u16) -> Option<BitmapStrike> {
        if let Some(sbix) = &self.sbix
            && let Some(strike) = sbix.glyph_bitmap(glyph_id, target_ppem)
        {
            return Some(strike);
        }
        if let (Some(cblc), Some(cbdt)) = (&self.cblc, &self.cbdt) {
            return cblc.glyph_bitmap(cbdt, glyph_id, target_ppem);
        }
        None
    }
}

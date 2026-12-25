//! Clean-room PDF 1.4–1.7 stream filter pipeline (ISO 32000-1 §7.4).
//!
//! Supports chained `/Filter` arrays with matching `/DecodeParms`, strict bounded
//! decompression ceilings to guard against zip-bombs, and TIFF/PNG predictors.

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use std::collections::BTreeMap;
use std::io::Read;

/// Default maximum decompressed stream size (64 MiB).
pub const DEFAULT_MAX_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// Apply the full PDF `/Filter` pipeline (single name or ordered array) with matching `/DecodeParms`.
pub fn decode_stream_bytes(
    dict: &BTreeMap<String, PdfObj>,
    raw: &[u8],
    doc: &PdfDocument,
    max_stream_bytes: usize,
) -> Result<Vec<u8>> {
    let filter_entry = dict
        .get("Filter")
        .or_else(|| dict.get("F"))
        .and_then(|v| doc.resolve(v));

    let mut filters: Vec<String> = Vec::new();
    if let Some(f_obj) = filter_entry {
        match f_obj {
            PdfObj::Name(name) => filters.push(name.clone()),
            PdfObj::Array(arr) => {
                for item in arr {
                    if let Some(name) = doc.resolve(item).and_then(PdfObj::as_name) {
                        filters.push(name.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    if filters.is_empty() {
        if raw.len() > max_stream_bytes {
            return Err(Hwp2xError::InvalidFormat(format!(
                "PDF stream exceeds max_stream_bytes ({max_stream_bytes})"
            )));
        }
        return Ok(raw.to_vec());
    }

    let parms_entry = dict
        .get("DecodeParms")
        .or_else(|| dict.get("DP"))
        .and_then(|v| doc.resolve(v));

    let decode_parms: Vec<Option<BTreeMap<String, PdfObj>>> = match parms_entry {
        Some(PdfObj::Dict(d)) => vec![Some(d.clone())],
        Some(PdfObj::Array(arr)) => arr
            .iter()
            .map(|item| doc.resolve(item).and_then(PdfObj::as_dict).cloned())
            .collect(),
        _ => Vec::new(),
    };

    let mut current = raw.to_vec();
    for (idx, filter) in filters.iter().enumerate() {
        let parms = decode_parms.get(idx).and_then(|p| p.as_ref());
        current = apply_single_filter(filter, &current, parms, doc, max_stream_bytes)?;
    }
    Ok(current)
}

/// Apply a single named filter stage with optional `/DecodeParms` dictionary.
pub fn apply_single_filter(
    filter: &str,
    data: &[u8],
    parms: Option<&BTreeMap<String, PdfObj>>,
    doc: &PdfDocument,
    max_stream_bytes: usize,
) -> Result<Vec<u8>> {
    match filter {
        "FlateDecode" | "Fl" => {
            let decompressed = decode_flate(data, max_stream_bytes)?;
            apply_predictor(decompressed, parms, doc, max_stream_bytes)
        }
        "LZWDecode" | "LZW" => {
            let early_change = parms
                .and_then(|p| p.get("EarlyChange"))
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_i64)
                .unwrap_or(1);
            let decompressed = decode_lzw(data, early_change != 0, max_stream_bytes)?;
            apply_predictor(decompressed, parms, doc, max_stream_bytes)
        }
        "ASCIIHexDecode" | "AHx" => decode_ascii_hex(data, max_stream_bytes),
        "ASCII85Decode" | "A85" => decode_ascii85(data, max_stream_bytes),
        "RunLengthDecode" | "RL" => decode_run_length(data, max_stream_bytes),
        // Pass-through compressed image & identity codecs
        "DCTDecode" | "DCT" | "JPXDecode" | "JPX" | "Crypt" => {
            if data.len() > max_stream_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "PDF {filter} stream exceeds max_stream_bytes ({max_stream_bytes})"
                )));
            }
            Ok(data.to_vec())
        }
        _ => {
            if data.len() > max_stream_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "PDF stream exceeds max_stream_bytes ({max_stream_bytes})"
                )));
            }
            Ok(data.to_vec())
        }
    }
}

/// Decode `/FlateDecode` (zlib with raw deflate fallback), bounded to `max_bytes`.
pub fn decode_flate(data: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let limit = (max_bytes as u64).saturating_add(1);
    let mut out = Vec::new();
    let zlib_ok = {
        let mut dec = ZlibDecoder::new(data).take(limit);
        dec.read_to_end(&mut out).is_ok()
    };
    if !zlib_ok {
        // Check if zlib decoded meaningful data before a truncated checksum/trailer
        let zlib_partial = if !out.is_empty() && out.len() <= max_bytes {
            Some(std::mem::take(&mut out))
        } else {
            None
        };
        out.clear();
        let mut dec = DeflateDecoder::new(data).take(limit);
        if let Err(e) = dec.read_to_end(&mut out) {
            if let Some(partial) = zlib_partial {
                return Ok(partial);
            }
            return Err(Hwp2xError::InvalidFormat(format!(
                "PDF FlateDecode decompression failed: {e}"
            )));
        }
    }
    if out.len() > max_bytes {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Decompressed PDF FlateDecode stream exceeds max_stream_bytes ({max_bytes})"
        )));
    }
    Ok(out)
}

/// Apply TIFF Predictor 2 or PNG Predictors 10–15 per ISO 32000-1 §7.4.4.4.
pub fn apply_predictor(
    data: Vec<u8>,
    parms: Option<&BTreeMap<String, PdfObj>>,
    doc: &PdfDocument,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let Some(p) = parms else {
        return Ok(data);
    };
    let get_i64 = |key: &str, default: i64| -> i64 {
        p.get(key)
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64)
            .unwrap_or(default)
    };
    let predictor = get_i64("Predictor", 1);
    if predictor <= 1 {
        return Ok(data);
    }
    let columns = get_i64("Columns", 1).max(1) as usize;
    let colors = get_i64("Colors", 1).clamp(1, 16) as usize;
    let bpc = get_i64("BitsPerComponent", 8).clamp(1, 16) as usize;

    if predictor == 2 {
        return apply_tiff_predictor_2(data, columns, colors, bpc, max_bytes);
    }
    if (10..=15).contains(&predictor) {
        return apply_png_predictor(&data, columns, colors, bpc, max_bytes);
    }
    Ok(data)
}

/// Reverse TIFF Predictor 2 (horizontal differencing) per ISO 32000-1 §7.4.4.4.
pub fn apply_tiff_predictor_2(
    mut data: Vec<u8>,
    columns: usize,
    colors: usize,
    bpc: usize,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    if data.len() > max_bytes {
        return Err(Hwp2xError::InvalidFormat(format!(
            "TIFF predictor buffer exceeds max_stream_bytes ({max_bytes})"
        )));
    }
    let samples_per_row = columns.saturating_mul(colors);
    let row_bytes = samples_per_row.saturating_mul(bpc).div_ceil(8);
    if row_bytes == 0 {
        return Ok(data);
    }

    match bpc {
        8 => {
            for row in data.chunks_mut(row_bytes) {
                for i in colors..row.len() {
                    row[i] = row[i].wrapping_add(row[i - colors]);
                }
            }
        }
        16 => {
            let step = colors * 2;
            for row in data.chunks_mut(row_bytes) {
                let mut i = step;
                while i + 1 < row.len() {
                    let prev = u16::from_be_bytes([row[i - step], row[i - step + 1]]);
                    let cur = u16::from_be_bytes([row[i], row[i + 1]]);
                    let sum = cur.wrapping_add(prev).to_be_bytes();
                    row[i] = sum[0];
                    row[i + 1] = sum[1];
                    i += 2;
                }
            }
        }
        1 | 2 | 4 => {
            let mask = (1u8 << bpc) - 1;
            let samples_per_byte = 8 / bpc;
            let mut prev_comp = vec![0u8; colors];
            for row in data.chunks_mut(row_bytes) {
                prev_comp.fill(0);
                let mut sample_idx = 0usize;
                for byte in row.iter_mut() {
                    let src = *byte;
                    let mut dst = 0u8;
                    for s in 0..samples_per_byte {
                        let shift = 8 - (s + 1) * bpc;
                        let val = (src >> shift) & mask;
                        if sample_idx < samples_per_row {
                            let c = sample_idx % colors;
                            let out_val = val.wrapping_add(prev_comp[c]) & mask;
                            prev_comp[c] = out_val;
                            dst |= out_val << shift;
                            sample_idx += 1;
                        }
                    }
                    *byte = dst;
                }
            }
        }
        _ => {}
    }
    Ok(data)
}

/// Reverse PNG Predictors 10–15 (None=0, Sub=1, Up=2, Average=3, Paeth=4) per RFC 2083 & ISO 32000-1.
pub fn apply_png_predictor(
    data: &[u8],
    columns: usize,
    colors: usize,
    bpc: usize,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    let bpp = colors.saturating_mul(bpc).div_ceil(8).max(1);
    let row_bytes = columns
        .saturating_mul(colors)
        .saturating_mul(bpc)
        .div_ceil(8);
    let stride = row_bytes.saturating_add(1);
    if row_bytes == 0 || data.len() < 2 {
        return Ok(data.to_vec());
    }

    let mut out = Vec::with_capacity(data.len().min(max_bytes));
    let mut prev_row = vec![0u8; row_bytes];
    for chunk in data.chunks(stride) {
        if chunk.len() < 2 {
            break;
        }
        let filter_type = chunk[0];
        let src = &chunk[1..];
        let len = src.len().min(row_bytes);
        let mut cur = vec![0u8; len];
        for i in 0..len {
            let left = if i >= bpp { cur[i - bpp] } else { 0 };
            let up = prev_row[i];
            let up_left = if i >= bpp { prev_row[i - bpp] } else { 0 };
            cur[i] = match filter_type {
                0 => src[i],
                1 => src[i].wrapping_add(left),
                2 => src[i].wrapping_add(up),
                3 => src[i].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => src[i].wrapping_add(paeth_predictor(left, up, up_left)),
                _ => src[i],
            };
        }
        if out.len().saturating_add(cur.len()) > max_bytes {
            return Err(Hwp2xError::InvalidFormat(format!(
                "PNG-predicted PDF stream exceeds max_stream_bytes ({max_bytes})"
            )));
        }
        out.extend_from_slice(&cur);
        prev_row[..len].copy_from_slice(&cur);
    }
    Ok(out)
}

#[inline]
fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = i32::from(a);
    let b = i32::from(b);
    let c = i32::from(c);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Decode `/ASCIIHexDecode` stream bytes per ISO 32000-1 §7.4.2.
pub fn decode_ascii_hex(data: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity((data.len() / 2).min(max_bytes));
    let mut high: Option<u8> = None;
    for &b in data {
        if b == b'>' {
            break;
        }
        if is_pdf_ws(b) {
            continue;
        }
        if let Some(n) = hex_nibble(b) {
            if let Some(h) = high.take() {
                if out.len() >= max_bytes {
                    return Err(Hwp2xError::InvalidFormat(
                        "ASCIIHexDecode stream exceeds max_stream_bytes".to_string(),
                    ));
                }
                out.push((h << 4) | n);
            } else {
                high = Some(n);
            }
        }
    }
    if let Some(h) = high {
        if out.len() >= max_bytes {
            return Err(Hwp2xError::InvalidFormat(
                "ASCIIHexDecode stream exceeds max_stream_bytes".to_string(),
            ));
        }
        out.push(h << 4);
    }
    Ok(out)
}

/// Decode `/ASCII85Decode` stream bytes per ISO 32000-1 §7.4.3.
pub fn decode_ascii85(data: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len().min(max_bytes));
    let mut group = [0u32; 5];
    let mut count = 0usize;
    let mut i = 0usize;

    while i < data.len() {
        let b = data[i];
        i += 1;
        if is_pdf_ws(b) {
            continue;
        }
        if b == b'~' {
            break;
        }
        if b == b'z' && count == 0 {
            if out.len().saturating_add(4) > max_bytes {
                return Err(Hwp2xError::InvalidFormat(
                    "ASCII85Decode stream exceeds max_stream_bytes".to_string(),
                ));
            }
            out.extend_from_slice(&[0, 0, 0, 0]);
            continue;
        }
        if (b'!'..=b'u').contains(&b) {
            group[count] = u32::from(b - b'!');
            count += 1;
            if count == 5 {
                let mut val = 0u64;
                for &d in &group {
                    val = val * 85 + u64::from(d);
                }
                if val > u64::from(u32::MAX) {
                    return Err(Hwp2xError::InvalidFormat(
                        "ASCII85Decode 5-tuple overflow".to_string(),
                    ));
                }
                if out.len().saturating_add(4) > max_bytes {
                    return Err(Hwp2xError::InvalidFormat(
                        "ASCII85Decode stream exceeds max_stream_bytes".to_string(),
                    ));
                }
                out.extend_from_slice(&(val as u32).to_be_bytes());
                count = 0;
            }
        }
    }

    if count >= 2 {
        for slot in &mut group[count..5] {
            *slot = 84;
        }
        let mut val = 0u64;
        for &d in &group {
            val = val * 85 + u64::from(d);
        }
        let word = val.min(u64::from(u32::MAX)) as u32;
        let bytes = word.to_be_bytes();
        let emit = count - 1;
        if out.len().saturating_add(emit) > max_bytes {
            return Err(Hwp2xError::InvalidFormat(
                "ASCII85Decode stream exceeds max_stream_bytes".to_string(),
            ));
        }
        out.extend_from_slice(&bytes[..emit]);
    }

    Ok(out)
}

/// Decode `/LZWDecode` stream bytes (MSB-first variable 9–12-bit codes) per ISO 32000-1 §7.4.4.2.
///
/// - Code `256`: Clear table (reset to 9 bits and initial 256 single-byte entries)
/// - Code `257`: End-of-data (EOD)
/// - `early_change = true` (PDF default `/EarlyChange 1`): increase code width one code early
/// - `early_change = false` (`/EarlyChange 0`): increase code width at exact power-of-two boundary
pub fn decode_lzw(data: &[u8], early_change: bool, max_bytes: usize) -> Result<Vec<u8>> {
    const CLEAR_CODE: usize = 256;
    const EOD_CODE: usize = 257;
    const MAX_TABLE: usize = 4096;

    let mut out = Vec::with_capacity(data.len().saturating_mul(2).min(max_bytes));
    let mut reader = MsbBitReader::new(data);

    let mut table: Vec<Vec<u8>> = Vec::with_capacity(MAX_TABLE);
    let reset_table = |tbl: &mut Vec<Vec<u8>>| {
        tbl.clear();
        for b in 0u8..=255 {
            tbl.push(vec![b]);
        }
        tbl.push(Vec::new()); // 256 = Clear
        tbl.push(Vec::new()); // 257 = EOD
    };
    reset_table(&mut table);

    let mut code_size: usize = 9;
    let mut prev_entry: Option<Vec<u8>> = None;

    while let Some(code) = reader.read_bits(code_size) {
        if code == EOD_CODE {
            break;
        }
        if code == CLEAR_CODE {
            reset_table(&mut table);
            code_size = 9;
            prev_entry = None;
            continue;
        }

        let entry = if code < table.len() {
            table[code].clone()
        } else if code == table.len()
            && let Some(prev) = &prev_entry
            && !prev.is_empty()
        {
            // KwKwK special case
            let mut kw = prev.clone();
            kw.push(prev[0]);
            kw
        } else {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Invalid LZW code {code} (table len {})",
                table.len()
            )));
        };

        if out.len().saturating_add(entry.len()) > max_bytes {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZWDecode stream exceeds max_stream_bytes ({max_bytes})"
            )));
        }
        out.extend_from_slice(&entry);

        if let Some(prev) = &prev_entry
            && table.len() < MAX_TABLE
            && !entry.is_empty()
        {
            let mut next = prev.clone();
            next.push(entry[0]);
            table.push(next);

            let threshold = (1usize << code_size) - usize::from(early_change);
            if table.len() >= threshold && code_size < 12 {
                code_size += 1;
            }
        }
        prev_entry = Some(entry);
    }

    Ok(out)
}

struct MsbBitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> MsbBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, count: usize) -> Option<usize> {
        let total_bits = self.data.len().saturating_mul(8);
        if self.bit_pos.saturating_add(count) > total_bits {
            return None;
        }
        let mut val = 0usize;
        for _ in 0..count {
            let byte_idx = self.bit_pos >> 3;
            let bit_in_byte = 7 - (self.bit_pos & 7);
            let bit = usize::from((self.data[byte_idx] >> bit_in_byte) & 1);
            val = (val << 1) | bit;
            self.bit_pos += 1;
        }
        Some(val)
    }
}

/// Decode `/RunLengthDecode` stream bytes per ISO 32000-1 §7.4.5.
///
/// - `0..=127`: copy next `n + 1` literal bytes
/// - `128`: EOD
/// - `129..=255`: repeat the following single byte `257 - n` times
pub fn decode_run_length(data: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len().min(max_bytes));
    let mut i = 0usize;

    while i < data.len() {
        let ctrl = data[i];
        i += 1;
        if ctrl == 128 {
            break;
        } else if ctrl < 128 {
            let count = usize::from(ctrl) + 1;
            let avail = (data.len() - i).min(count);
            if out.len().saturating_add(avail) > max_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "RunLengthDecode stream exceeds max_stream_bytes ({max_bytes})"
                )));
            }
            out.extend_from_slice(&data[i..i + avail]);
            i += avail;
        } else {
            let repeat = 257usize - usize::from(ctrl);
            let Some(&val) = data.get(i) else {
                break;
            };
            i += 1;
            if out.len().saturating_add(repeat) > max_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "RunLengthDecode stream exceeds max_stream_bytes ({max_bytes})"
                )));
            }
            out.resize(out.len() + repeat, val);
        }
    }

    Ok(out)
}

#[inline]
fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | 0x09 | 0x0A | 0x0C | 0x0D | 0x20)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

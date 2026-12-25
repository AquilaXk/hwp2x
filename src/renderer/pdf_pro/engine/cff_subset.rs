//! OpenType CFF (`OTTO` / `CFF ` table) CIDFontType0 Subsetter & `/ToUnicode` CMap Generator
//! (Adobe Technical Note #5176, Adobe Technical Note #5411, ISO 32000-1 §9.7–§9.10).
//!
//! Pure-Rust, zero-`unsafe`, `wasm32`-safe implementation providing:
//! - Complete CFF v1.0 binary parser: Header, Name INDEX, Top DICT INDEX, String INDEX,
//!   Global Subr INDEX, CharStrings INDEX, Charset (Format 0/1/2), Private DICT + Local Subrs,
//!   and CID-keyed `FDArray` / `FDSelect` (Format 0 & Format 3)
//! - Full CFF DICT integer (all 5 encodings) & BCD nibble real codec
//! - Dense subsetting preserving `.notdef` at GID/CID `0`, automatic FD pruning & remapping,
//!   and transparent upgrade of name-keyed CFF fonts to CID-keyed `/Subtype /CIDFontType0C`
//! - Optimal `/DW` mode computation & `/W` compressed width array builder (range + array runs)
//! - Spec-compliant UTF-16BE `/ToUnicode` CMap generator supporting BMP, surrogate pairs,
//!   and multi-scalar ligatures with 100-entry block chunking and high-byte boundary safety
//! - Complete PDF Type0 / CIDFontType0 / FontDescriptor / FontFile3 indirect object emitter.

use crate::renderer::font_subset::closure::resolve_codepoints_from_cmap;
use crate::renderer::font_subset::sfnt::{
    SfntFace, SfntFlavor, compute_sfnt_checksum, compute_subset_tag, read_i16_be, read_u16_be,
};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_name, zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// First custom String ID (SID) in CFF String INDEX (SIDs `0..=390` are Adobe Standard Strings).
pub const CFF_FIRST_CUSTOM_SID: u16 = 391;

/// Maximum entries per `beginbfchar` / `beginbfrange` section per Adobe Technical Note #5411.
pub const MAX_CMAP_BLOCK_ENTRIES: usize = 100;

/// Errors raised during OpenType CFF parsing or subsetting.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CffSubsetError {
    #[error("input is not an OpenType CFF (OTTO) font: flavor 0x{0:08X}")]
    NotOpenTypeCff(u32),
    #[error("missing required OpenType table '{0}'")]
    MissingTable(&'static str),
    #[error("malformed or truncated OpenType/CFF structure: {0}")]
    Malformed(&'static str),
    #[error("unsupported CFF version {major}.{minor} (expected 1.0)")]
    UnsupportedVersion { major: u8, minor: u8 },
    #[error("CFF table contains zero fonts or zero glyphs")]
    EmptyFont,
    #[error("subset glyph count exceeds 65,535")]
    TooManyGlyphs,
    #[error("CFF offset convergence failed after {0} passes")]
    OffsetConvergenceFailed(usize),
}

// ============================================================================
// CFF Low-Level Binary Primitives (Header, INDEX, DICT, Operands)
// ============================================================================

/// Parsed 4+ byte CFF Header (Adobe Tech Note #5176 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CffHeader {
    pub major: u8,
    pub minor: u8,
    pub hdr_size: u8,
    pub off_size: u8,
}

impl CffHeader {
    pub fn parse(data: &[u8]) -> Result<Self, CffSubsetError> {
        if data.len() < 4 {
            return Err(CffSubsetError::Malformed("CFF header truncated"));
        }
        let major = data[0];
        let minor = data[1];
        let hdr_size = data[2];
        let off_size = data[3];
        if major != 1 {
            return Err(CffSubsetError::UnsupportedVersion { major, minor });
        }
        if hdr_size < 4 || usize::from(hdr_size) > data.len() {
            return Err(CffSubsetError::Malformed("invalid CFF hdrSize"));
        }
        if !(1..=4).contains(&off_size) {
            return Err(CffSubsetError::Malformed("invalid CFF header offSize"));
        }
        Ok(Self {
            major,
            minor,
            hdr_size,
            off_size,
        })
    }
}

/// Zero-copy view of a parsed CFF INDEX structure (Adobe Tech Note #5176 §5).
#[derive(Debug, Clone)]
pub struct CffIndex<'a> {
    pub items: Vec<&'a [u8]>,
    /// Byte offset immediately following this INDEX inside the parent CFF slice.
    pub end_offset: usize,
}

impl<'a> CffIndex<'a> {
    pub fn parse(data: &'a [u8], offset: usize) -> Result<Self, CffSubsetError> {
        let count_bytes = data
            .get(offset..offset + 2)
            .ok_or(CffSubsetError::Malformed("CFF INDEX count truncated"))?;
        let count = usize::from(u16::from_be_bytes([count_bytes[0], count_bytes[1]]));
        if count == 0 {
            return Ok(Self {
                items: Vec::new(),
                end_offset: offset + 2,
            });
        }

        let off_size = *data
            .get(offset + 2)
            .ok_or(CffSubsetError::Malformed("CFF INDEX offSize truncated"))?;
        if !(1..=4).contains(&off_size) {
            return Err(CffSubsetError::Malformed("CFF INDEX offSize out of 1..=4"));
        }
        let off_sz = usize::from(off_size);
        let offsets_start = offset + 3;
        let offsets_count = count + 1;
        let offsets_bytes = offsets_count
            .checked_mul(off_sz)
            .ok_or(CffSubsetError::Malformed("CFF INDEX offset table overflow"))?;
        let data_base = offsets_start
            .checked_add(offsets_bytes)
            .ok_or(CffSubsetError::Malformed("CFF INDEX data_base overflow"))?;
        if data_base > data.len() {
            return Err(CffSubsetError::Malformed(
                "CFF INDEX offset array truncated",
            ));
        }

        let mut offsets = Vec::with_capacity(offsets_count);
        for i in 0..offsets_count {
            let pos = offsets_start + i * off_sz;
            let raw = read_cff_offset(&data[pos..pos + off_sz]);
            if raw == 0 {
                return Err(CffSubsetError::Malformed(
                    "CFF INDEX offsets must be 1-based",
                ));
            }
            offsets.push(raw - 1);
        }

        let mut items = Vec::with_capacity(count);
        for pair in offsets.windows(2) {
            let rel_start = pair[0];
            let rel_end = pair[1];
            if rel_start > rel_end {
                return Err(CffSubsetError::Malformed("CFF INDEX offsets non-monotonic"));
            }
            let abs_start = data_base
                .checked_add(rel_start)
                .ok_or(CffSubsetError::Malformed("CFF INDEX item start overflow"))?;
            let abs_end = data_base
                .checked_add(rel_end)
                .ok_or(CffSubsetError::Malformed("CFF INDEX item end overflow"))?;
            let slice = data
                .get(abs_start..abs_end)
                .ok_or(CffSubsetError::Malformed("CFF INDEX item out of bounds"))?;
            items.push(slice);
        }

        let last_rel = *offsets.last().unwrap_or(&0);
        let end_offset = data_base
            .checked_add(last_rel)
            .ok_or(CffSubsetError::Malformed("CFF INDEX end overflow"))?;
        if end_offset > data.len() {
            return Err(CffSubsetError::Malformed(
                "CFF INDEX extends past CFF table",
            ));
        }

        Ok(Self { items, end_offset })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn read_cff_offset(bytes: &[u8]) -> usize {
    let mut val = 0usize;
    for &b in bytes {
        val = (val << 8) | usize::from(b);
    }
    val
}

/// Encode a slice of byte payloads as a minimal CFF INDEX with auto-selected `offSize` (1..=4).
pub fn encode_cff_index(items: &[&[u8]]) -> Result<Vec<u8>, CffSubsetError> {
    if items.is_empty() {
        return Ok(vec![0x00, 0x00]);
    }
    if items.len() > usize::from(u16::MAX) {
        return Err(CffSubsetError::TooManyGlyphs);
    }

    let total_data: usize = items.iter().map(|s| s.len()).sum();
    let max_offset = total_data + 1; // 1-based sentinel offset
    let off_size: u8 = if max_offset <= 0xFF {
        1
    } else if max_offset <= 0xFFFF {
        2
    } else if max_offset <= 0x00FF_FFFF {
        3
    } else {
        4
    };

    let mut out = Vec::with_capacity(3 + (items.len() + 1) * usize::from(off_size) + total_data);
    out.extend_from_slice(&(items.len() as u16).to_be_bytes());
    out.push(off_size);

    let mut cur = 1usize;
    write_cff_offset(&mut out, cur, off_size);
    for item in items {
        cur += item.len();
        write_cff_offset(&mut out, cur, off_size);
    }
    for item in items {
        out.extend_from_slice(item);
    }
    Ok(out)
}

fn write_cff_offset(out: &mut Vec<u8>, value: usize, off_size: u8) {
    let bytes = (value as u32).to_be_bytes();
    let start = 4 - usize::from(off_size);
    out.extend_from_slice(&bytes[start..4]);
}

/// CFF DICT operand value (integer or BCD-encoded real).
#[derive(Debug, Clone, PartialEq)]
pub enum CffNumber {
    Int(i32),
    Real(f64),
}

impl CffNumber {
    pub fn as_i32(&self) -> i32 {
        match *self {
            Self::Int(v) => v,
            Self::Real(v) => v.round() as i32,
        }
    }

    pub fn as_f64(&self) -> f64 {
        match *self {
            Self::Int(v) => f64::from(v),
            Self::Real(v) => v,
        }
    }
}

/// CFF DICT operator identifier (1-byte `0..=21` or 2-byte escaped `12 <b1>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CffDictOp {
    One(u8),
    Escaped(u8),
}

/// Single decoded CFF DICT entry `(operator, operands)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CffDictEntry {
    pub op: CffDictOp,
    pub operands: Vec<CffNumber>,
}

/// Parse a CFF DICT byte slice into ordered `(operator, operands)` entries.
pub fn parse_cff_dict(data: &[u8]) -> Result<Vec<CffDictEntry>, CffSubsetError> {
    let mut entries = Vec::new();
    let mut stack: Vec<CffNumber> = Vec::with_capacity(8);
    let mut pos = 0usize;

    while pos < data.len() {
        let b0 = data[pos];
        match b0 {
            0..=11 | 13..=21 => {
                pos += 1;
                entries.push(CffDictEntry {
                    op: CffDictOp::One(b0),
                    operands: std::mem::take(&mut stack),
                });
            }
            12 => {
                let b1 = *data
                    .get(pos + 1)
                    .ok_or(CffSubsetError::Malformed("truncated escaped CFF DICT op"))?;
                pos += 2;
                entries.push(CffDictEntry {
                    op: CffDictOp::Escaped(b1),
                    operands: std::mem::take(&mut stack),
                });
            }
            28 => {
                let bytes = data
                    .get(pos + 1..pos + 3)
                    .ok_or(CffSubsetError::Malformed("truncated CFF i16 operand"))?;
                let val = i16::from_be_bytes([bytes[0], bytes[1]]);
                stack.push(CffNumber::Int(i32::from(val)));
                pos += 3;
            }
            29 => {
                let bytes = data
                    .get(pos + 1..pos + 5)
                    .ok_or(CffSubsetError::Malformed("truncated CFF i32 operand"))?;
                let val = i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                stack.push(CffNumber::Int(val));
                pos += 5;
            }
            30 => {
                pos += 1;
                let real = decode_cff_bcd_real(data, &mut pos)?;
                stack.push(CffNumber::Real(real));
            }
            32..=246 => {
                pos += 1;
                stack.push(CffNumber::Int(i32::from(b0) - 139));
            }
            247..=250 => {
                let b1 = *data
                    .get(pos + 1)
                    .ok_or(CffSubsetError::Malformed("truncated CFF +2-byte int"))?;
                pos += 2;
                let val = (i32::from(b0) - 247) * 256 + i32::from(b1) + 108;
                stack.push(CffNumber::Int(val));
            }
            251..=254 => {
                let b1 = *data
                    .get(pos + 1)
                    .ok_or(CffSubsetError::Malformed("truncated CFF -2-byte int"))?;
                pos += 2;
                let val = -(i32::from(b0) - 251) * 256 - i32::from(b1) - 108;
                stack.push(CffNumber::Int(val));
            }
            _ => {
                return Err(CffSubsetError::Malformed("reserved byte in CFF DICT"));
            }
        }
    }

    Ok(entries)
}

fn decode_cff_bcd_real(data: &[u8], pos: &mut usize) -> Result<f64, CffSubsetError> {
    let mut s = String::with_capacity(24);
    loop {
        let byte = *data
            .get(*pos)
            .ok_or(CffSubsetError::Malformed("unterminated CFF BCD real"))?;
        *pos += 1;
        for nibble in [byte >> 4, byte & 0x0F] {
            match nibble {
                0x0..=0x9 => s.push((b'0' + nibble) as char),
                0xA => s.push('.'),
                0xB => s.push('E'),
                0xC => s.push_str("E-"),
                0xD => {}
                0xE => s.push('-'),
                0xF => {
                    return s
                        .parse::<f64>()
                        .map_err(|_| CffSubsetError::Malformed("invalid CFF BCD real syntax"));
                }
                _ => {}
            }
        }
    }
}

/// Encode a CFF DICT integer using the shortest valid Adobe Tech Note #5176 representation.
pub fn encode_cff_int(out: &mut Vec<u8>, value: i32) {
    if (-107..=107).contains(&value) {
        out.push((value + 139) as u8);
    } else if (108..=1131).contains(&value) {
        let v = value - 108;
        out.push(((v >> 8) + 247) as u8);
        out.push((v & 0xFF) as u8);
    } else if (-1131..=-108).contains(&value) {
        let v = -value - 108;
        out.push(((v >> 8) + 251) as u8);
        out.push((v & 0xFF) as u8);
    } else if (i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&value) {
        out.push(28);
        out.extend_from_slice(&(value as i16).to_be_bytes());
    } else {
        out.push(29);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// Encode a CFF DICT real using opcode `30` + packed BCD nibbles terminated by `0xF`.
pub fn encode_cff_real(out: &mut Vec<u8>, value: f64) {
    if !value.is_finite() {
        encode_cff_int(out, 0);
        return;
    }
    let rounded_int = value.round();
    if (value - rounded_int).abs() < 1e-12
        && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded_int)
    {
        encode_cff_int(out, rounded_int as i32);
        return;
    }

    let formatted = format!("{value}");
    let mut nibbles: Vec<u8> = Vec::with_capacity(formatted.len() + 2);
    let bytes = formatted.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => nibbles.push(bytes[i] - b'0'),
            b'.' => nibbles.push(0xA),
            b'-' => nibbles.push(0xE),
            b'e' | b'E' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'-' {
                    nibbles.push(0xC);
                    i += 1;
                } else {
                    nibbles.push(0xB);
                    if i + 1 < bytes.len() && bytes[i + 1] == b'+' {
                        i += 1;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    nibbles.push(0xF);
    if (nibbles.len() & 1) == 1 {
        nibbles.push(0xF);
    }

    out.push(30);
    for pair in nibbles.as_chunks::<2>().0 {
        out.push((pair[0] << 4) | pair[1]);
    }
}

/// Encode a list of [`CffDictEntry`] items into a binary CFF DICT payload.
pub fn encode_cff_dict(entries: &[CffDictEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 8);
    for entry in entries {
        for num in &entry.operands {
            match *num {
                CffNumber::Int(v) => encode_cff_int(&mut out, v),
                CffNumber::Real(v) => encode_cff_real(&mut out, v),
            }
        }
        match entry.op {
            CffDictOp::One(b0) => out.push(b0),
            CffDictOp::Escaped(b1) => {
                out.push(12);
                out.push(b1);
            }
        }
    }
    out
}

// ============================================================================
// Parsed High-Level CFF Font Model (Top DICT, FDArray, FDSelect, Private DICT)
// ============================================================================

/// Parsed CFF Top DICT key fields.
#[derive(Debug, Clone, Default)]
pub struct CffTopDict {
    pub ros: Option<(u16, u16, i32)>,
    pub font_bbox: [i32; 4],
    pub font_matrix: Option<[f64; 6]>,
    pub charset_offset: usize,
    pub encoding_offset: usize,
    pub charstrings_offset: usize,
    pub private: Option<(usize, usize)>, // (size, offset)
    pub fd_array_offset: Option<usize>,
    pub fd_select_offset: Option<usize>,
    pub cid_count: Option<u32>,
    pub italic_angle: f64,
    pub is_fixed_pitch: bool,
}

impl CffTopDict {
    pub fn parse(dict_bytes: &[u8]) -> Result<Self, CffSubsetError> {
        let entries = parse_cff_dict(dict_bytes)?;
        let mut td = Self::default();
        for e in entries {
            match e.op {
                CffDictOp::Escaped(30) if e.operands.len() >= 3 => {
                    td.ros = Some((
                        e.operands[0].as_i32().max(0) as u16,
                        e.operands[1].as_i32().max(0) as u16,
                        e.operands[2].as_i32(),
                    ));
                }
                CffDictOp::One(5) if e.operands.len() >= 4 => {
                    td.font_bbox = [
                        e.operands[0].as_i32(),
                        e.operands[1].as_i32(),
                        e.operands[2].as_i32(),
                        e.operands[3].as_i32(),
                    ];
                }
                CffDictOp::Escaped(7) if e.operands.len() >= 6 => {
                    td.font_matrix = Some([
                        e.operands[0].as_f64(),
                        e.operands[1].as_f64(),
                        e.operands[2].as_f64(),
                        e.operands[3].as_f64(),
                        e.operands[4].as_f64(),
                        e.operands[5].as_f64(),
                    ]);
                }
                CffDictOp::One(15) if !e.operands.is_empty() => {
                    td.charset_offset = e.operands[0].as_i32().max(0) as usize;
                }
                CffDictOp::One(16) if !e.operands.is_empty() => {
                    td.encoding_offset = e.operands[0].as_i32().max(0) as usize;
                }
                CffDictOp::One(17) if !e.operands.is_empty() => {
                    td.charstrings_offset = e.operands[0].as_i32().max(0) as usize;
                }
                CffDictOp::One(18) if e.operands.len() >= 2 => {
                    td.private = Some((
                        e.operands[0].as_i32().max(0) as usize,
                        e.operands[1].as_i32().max(0) as usize,
                    ));
                }
                CffDictOp::Escaped(36) if !e.operands.is_empty() => {
                    td.fd_array_offset = Some(e.operands[0].as_i32().max(0) as usize);
                }
                CffDictOp::Escaped(37) if !e.operands.is_empty() => {
                    td.fd_select_offset = Some(e.operands[0].as_i32().max(0) as usize);
                }
                CffDictOp::Escaped(34) if !e.operands.is_empty() => {
                    td.cid_count = Some(e.operands[0].as_i32().max(0) as u32);
                }
                CffDictOp::Escaped(2) if !e.operands.is_empty() => {
                    td.italic_angle = e.operands[0].as_f64();
                }
                CffDictOp::Escaped(1) if !e.operands.is_empty() => {
                    td.is_fixed_pitch = e.operands[0].as_i32() != 0;
                }
                _ => {}
            }
        }
        Ok(td)
    }

    pub fn is_cid_keyed(&self) -> bool {
        self.ros.is_some()
    }
}

/// Parsed CFF Private DICT metadata (preserving all non-Subrs entries verbatim plus parsed widths).
#[derive(Debug, Clone, Default)]
pub struct ParsedPrivateDict {
    /// All DICT entries except `Subrs` (op 19).
    pub base_entries: Vec<CffDictEntry>,
    /// Optional Local Subr INDEX offset relative to the start of the Private DICT.
    pub local_subrs_rel_offset: Option<usize>,
    pub default_width_x: i32,
    pub nominal_width_x: i32,
}

impl ParsedPrivateDict {
    pub fn parse(data: &[u8]) -> Result<Self, CffSubsetError> {
        let entries = parse_cff_dict(data)?;
        let mut out = Self::default();
        for e in entries {
            match e.op {
                CffDictOp::One(19) if !e.operands.is_empty() => {
                    out.local_subrs_rel_offset = Some(e.operands[0].as_i32().max(0) as usize);
                }
                CffDictOp::One(20) if !e.operands.is_empty() => {
                    out.default_width_x = e.operands[0].as_i32();
                    out.base_entries.push(e);
                }
                CffDictOp::One(21) if !e.operands.is_empty() => {
                    out.nominal_width_x = e.operands[0].as_i32();
                    out.base_entries.push(e);
                }
                _ => out.base_entries.push(e),
            }
        }
        Ok(out)
    }
}

/// Parsed Font DICT inside a CID-keyed CFF `FDArray`.
#[derive(Debug, Clone)]
pub struct ParsedFontDict<'a> {
    pub font_name: Option<String>,
    pub private_dict: ParsedPrivateDict,
    pub local_subrs: Vec<&'a [u8]>,
}

/// Parsed `FDSelect` table assigning each glyph GID `0..num_glyphs` to a Font DICT index.
#[derive(Debug, Clone)]
pub struct ParsedFdSelect {
    pub glyph_to_fd: Vec<u8>,
}

impl ParsedFdSelect {
    pub fn parse(data: &[u8], offset: usize, num_glyphs: usize) -> Result<Self, CffSubsetError> {
        let format = *data
            .get(offset)
            .ok_or(CffSubsetError::Malformed("FDSelect format byte truncated"))?;
        match format {
            0 => {
                let slice = data
                    .get(offset + 1..offset + 1 + num_glyphs)
                    .ok_or(CffSubsetError::Malformed("FDSelect Format 0 truncated"))?;
                Ok(Self {
                    glyph_to_fd: slice.to_vec(),
                })
            }
            3 => {
                let n_ranges = usize::from(
                    read_u16_be(data, offset + 1)
                        .ok_or(CffSubsetError::Malformed("FDSelect Format 3 nRanges"))?,
                );
                let mut glyph_to_fd = vec![0u8; num_glyphs];
                let ranges_start = offset + 3;
                let sentinel_pos = ranges_start + n_ranges * 3;
                let sentinel = usize::from(
                    read_u16_be(data, sentinel_pos)
                        .ok_or(CffSubsetError::Malformed("FDSelect Format 3 sentinel"))?,
                );
                for i in 0..n_ranges {
                    let rec = ranges_start + i * 3;
                    let first = usize::from(
                        read_u16_be(data, rec)
                            .ok_or(CffSubsetError::Malformed("FDSelect Format 3 range"))?,
                    );
                    let fd = data[rec + 2];
                    let next_first = if i + 1 < n_ranges {
                        usize::from(
                            read_u16_be(data, rec + 3)
                                .ok_or(CffSubsetError::Malformed("FDSelect Format 3 next"))?,
                        )
                    } else {
                        sentinel
                    };
                    let end = next_first.min(num_glyphs);
                    if first < end {
                        glyph_to_fd[first..end].fill(fd);
                    }
                }
                Ok(Self { glyph_to_fd })
            }
            _ => Err(CffSubsetError::Malformed("unsupported FDSelect format")),
        }
    }

    pub fn fd_for_glyph(&self, gid: u16) -> u8 {
        self.glyph_to_fd.get(usize::from(gid)).copied().unwrap_or(0)
    }
}

/// Complete parsed CFF v1.0 font structure extracted from a `CFF ` table.
#[derive(Debug, Clone)]
pub struct ParsedCff<'a> {
    pub header: CffHeader,
    pub font_name: String,
    pub top_dict: CffTopDict,
    pub strings: Vec<&'a [u8]>,
    pub global_subrs: Vec<&'a [u8]>,
    pub charstrings: Vec<&'a [u8]>,
    pub font_dicts: Vec<ParsedFontDict<'a>>,
    pub fd_select: Option<ParsedFdSelect>,
}

impl<'a> ParsedCff<'a> {
    pub fn parse(cff_data: &'a [u8]) -> Result<Self, CffSubsetError> {
        let header = CffHeader::parse(cff_data)?;
        let name_idx = CffIndex::parse(cff_data, usize::from(header.hdr_size))?;
        if name_idx.is_empty() {
            return Err(CffSubsetError::EmptyFont);
        }
        let font_name = String::from_utf8_lossy(name_idx.items[0]).into_owned();

        let top_dict_idx = CffIndex::parse(cff_data, name_idx.end_offset)?;
        if top_dict_idx.is_empty() {
            return Err(CffSubsetError::EmptyFont);
        }
        let top_dict = CffTopDict::parse(top_dict_idx.items[0])?;

        let string_idx = CffIndex::parse(cff_data, top_dict_idx.end_offset)?;
        let global_subr_idx = CffIndex::parse(cff_data, string_idx.end_offset)?;

        if top_dict.charstrings_offset == 0 || top_dict.charstrings_offset >= cff_data.len() {
            return Err(CffSubsetError::Malformed(
                "missing or invalid CharStrings offset",
            ));
        }
        let charstrings_idx = CffIndex::parse(cff_data, top_dict.charstrings_offset)?;
        if charstrings_idx.is_empty() {
            return Err(CffSubsetError::EmptyFont);
        }

        let num_glyphs = charstrings_idx.len();
        let mut font_dicts: Vec<ParsedFontDict<'a>> = Vec::new();
        let mut fd_select: Option<ParsedFdSelect> = None;

        if let Some(fd_array_off) = top_dict.fd_array_offset {
            let fd_idx = CffIndex::parse(cff_data, fd_array_off)?;
            for fd_bytes in &fd_idx.items {
                let fd_entries = parse_cff_dict(fd_bytes)?;
                let mut fd_name = None;
                let mut priv_spec: Option<(usize, usize)> = None;
                for entry in fd_entries {
                    match entry.op {
                        CffDictOp::Escaped(38) if !entry.operands.is_empty() => {
                            let sid = entry.operands[0].as_i32().max(0) as u16;
                            fd_name = resolve_sid_string(&string_idx.items, sid);
                        }
                        CffDictOp::One(18) if entry.operands.len() >= 2 => {
                            priv_spec = Some((
                                entry.operands[0].as_i32().max(0) as usize,
                                entry.operands[1].as_i32().max(0) as usize,
                            ));
                        }
                        _ => {}
                    }
                }
                let (private_dict, local_subrs) =
                    parse_private_and_local_subrs(cff_data, priv_spec)?;
                font_dicts.push(ParsedFontDict {
                    font_name: fd_name,
                    private_dict,
                    local_subrs,
                });
            }
            if let Some(fd_sel_off) = top_dict.fd_select_offset {
                fd_select = Some(ParsedFdSelect::parse(cff_data, fd_sel_off, num_glyphs)?);
            }
        } else {
            // Name-keyed CFF: single implicit Font DICT backed by Top DICT's Private DICT
            let (private_dict, local_subrs) =
                parse_private_and_local_subrs(cff_data, top_dict.private)?;
            font_dicts.push(ParsedFontDict {
                font_name: Some(font_name.clone()),
                private_dict,
                local_subrs,
            });
        }

        Ok(Self {
            header,
            font_name,
            top_dict,
            strings: string_idx.items,
            global_subrs: global_subr_idx.items,
            charstrings: charstrings_idx.items,
            font_dicts,
            fd_select,
        })
    }

    pub fn num_glyphs(&self) -> usize {
        self.charstrings.len()
    }

    pub fn resolve_sid(&self, sid: u16) -> Option<String> {
        resolve_sid_string(&self.strings, sid)
    }
}

fn parse_private_and_local_subrs(
    cff_data: &[u8],
    priv_spec: Option<(usize, usize)>,
) -> Result<(ParsedPrivateDict, Vec<&[u8]>), CffSubsetError> {
    let Some((size, offset)) = priv_spec else {
        return Ok((ParsedPrivateDict::default(), Vec::new()));
    };
    if size == 0 {
        return Ok((ParsedPrivateDict::default(), Vec::new()));
    }
    let end = offset
        .checked_add(size)
        .ok_or(CffSubsetError::Malformed("Private DICT offset overflow"))?;
    let priv_slice = cff_data
        .get(offset..end)
        .ok_or(CffSubsetError::Malformed("Private DICT out of bounds"))?;
    let private_dict = ParsedPrivateDict::parse(priv_slice)?;
    let local_subrs = if let Some(rel) = private_dict.local_subrs_rel_offset {
        let abs = offset
            .checked_add(rel)
            .ok_or(CffSubsetError::Malformed("Local Subrs offset overflow"))?;
        if abs < cff_data.len() {
            CffIndex::parse(cff_data, abs)?.items
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    Ok((private_dict, local_subrs))
}

fn resolve_sid_string(custom_strings: &[&[u8]], sid: u16) -> Option<String> {
    if sid >= CFF_FIRST_CUSTOM_SID {
        let idx = usize::from(sid - CFF_FIRST_CUSTOM_SID);
        custom_strings
            .get(idx)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    } else {
        // Common standard strings frequently encountered in ROS / metadata
        match sid {
            0 => Some(".notdef".to_string()),
            366 => Some("Adobe".to_string()),
            _ => None,
        }
    }
}

/// Scan Type 2 CharString bytecode to detect whether `callsubr` (10) or `callgsubr` (29) is used.
fn scan_charstring_subr_usage(cs: &[u8]) -> (bool, bool) {
    let mut uses_local = false;
    let mut uses_global = false;
    let mut pos = 0usize;
    while pos < cs.len() {
        let b = cs[pos];
        match b {
            10 => {
                uses_local = true;
                pos += 1;
            }
            29 => {
                uses_global = true;
                pos += 1;
            }
            12 => {
                pos += 2;
            }
            28 => {
                pos += 3;
            }
            255 => {
                // Type 2 16.16 fixed-point number (5 bytes total)
                pos += 5;
            }
            32..=246 => {
                pos += 1;
            }
            247..=254 => {
                pos += 2;
            }
            _ => {
                // Other 1-byte operators (19/20 hintmask/cntrmask carry stem mask bytes;
                // conservative single-byte advance is safe because we only need a sound
                // over-approximation for subr retention).
                pos += 1;
            }
        }
    }
    (uses_local, uses_global)
}

// ============================================================================
// Width Array (/DW & /W) Compression & UTF-16BE /ToUnicode CMap Generator
// ============================================================================

/// Single compressed entry inside a PDF CIDFont `/W` width array (ISO 32000-1 §9.7.4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CidWidthEntry {
    /// Range form `c_first c_last w` (consecutive CIDs sharing identical width `w`).
    Range { first: u16, last: u16, width: i32 },
    /// Array form `c_first [w1 w2 ... wn]` (consecutive CIDs with distinct widths).
    Array { first: u16, widths: Vec<i32> },
}

/// Complete compressed CID width specification (`/DW` default width + `/W` array).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CidWidthTable {
    pub default_width: i32,
    pub entries: Vec<CidWidthEntry>,
}

impl CidWidthTable {
    /// Compress a `(cid -> width_1000)` map into optimal `/DW` (mode width) and `/W` runs.
    pub fn build(cid_widths: &BTreeMap<u16, i32>) -> Self {
        if cid_widths.is_empty() {
            return Self {
                default_width: 1000,
                entries: Vec::new(),
            };
        }

        // Compute mode width for /DW (deterministic tie-break: smaller width wins)
        let mut freq: BTreeMap<i32, usize> = BTreeMap::new();
        for &w in cid_widths.values() {
            *freq.entry(w).or_insert(0) += 1;
        }
        let default_width = freq
            .into_iter()
            .max_by(|(w1, c1), (w2, c2)| c1.cmp(c2).then_with(|| w2.cmp(w1)))
            .map_or(1000, |(w, _)| w);

        let non_default: Vec<(u16, i32)> = cid_widths
            .iter()
            .filter_map(|(&cid, &w)| (w != default_width).then_some((cid, w)))
            .collect();

        let mut entries = Vec::new();
        let mut i = 0usize;
        while i < non_default.len() {
            // Check for a constant-width contiguous run (`len >= 2` -> Range form)
            let start_cid = non_default[i].0;
            let start_w = non_default[i].1;
            let mut run_end = i + 1;
            while run_end < non_default.len()
                && non_default[run_end].0 == non_default[run_end - 1].0.saturating_add(1)
                && non_default[run_end].1 == start_w
            {
                run_end += 1;
            }
            if run_end - i >= 2 {
                entries.push(CidWidthEntry::Range {
                    first: start_cid,
                    last: non_default[run_end - 1].0,
                    width: start_w,
                });
                i = run_end;
                continue;
            }

            // Otherwise group consecutive CIDs into an Array form until a gap or >=2 equal run starts
            let mut arr = vec![start_w];
            let mut j = i + 1;
            while j < non_default.len()
                && non_default[j].0 == non_default[j - 1].0.saturating_add(1)
            {
                // Peek if a >= 2 constant run starts at `j`
                if j + 1 < non_default.len()
                    && non_default[j + 1].0 == non_default[j].0.saturating_add(1)
                    && non_default[j + 1].1 == non_default[j].1
                {
                    break;
                }
                arr.push(non_default[j].1);
                j += 1;
            }
            entries.push(CidWidthEntry::Array {
                first: start_cid,
                widths: arr,
            });
            i = j;
        }

        Self {
            default_width,
            entries,
        }
    }

    /// Look up the effective width for `cid` after `/DW` + `/W` reconstruction.
    pub fn width_of(&self, cid: u16) -> i32 {
        for entry in &self.entries {
            match entry {
                CidWidthEntry::Range { first, last, width } => {
                    if (*first..=*last).contains(&cid) {
                        return *width;
                    }
                }
                CidWidthEntry::Array { first, widths } => {
                    if cid >= *first {
                        let off = usize::from(cid - *first);
                        if let Some(&w) = widths.get(off) {
                            return w;
                        }
                    }
                }
            }
        }
        self.default_width
    }

    /// Format `/W [...]` PDF array string (returns `"[]"` if all widths match `/DW`).
    pub fn to_pdf_w_array(&self) -> String {
        let mut out = String::from("[");
        for (idx, entry) in self.entries.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            match entry {
                CidWidthEntry::Range { first, last, width } => {
                    let _ = write!(out, "{first} {last} {width}");
                }
                CidWidthEntry::Array { first, widths } => {
                    let _ = write!(out, "{first} [");
                    for (wi, &w) in widths.iter().enumerate() {
                        if wi > 0 {
                            out.push(' ');
                        }
                        let _ = write!(out, "{w}");
                    }
                    out.push(']');
                }
            }
        }
        out.push(']');
        out
    }
}

/// Build a valid UTF-16BE `/ToUnicode` CMap stream for 2-byte Identity-H CIDs
/// (ISO 32000-1 §9.10.3, Adobe Tech Note #5411).
///
/// Automatically emits compact `beginbfrange` entries for contiguous ascending single-BMP
/// sequences (never crossing `0xXXFF` high-byte boundaries) and `beginbfchar` entries for
/// singletons, supplementary-plane UTF-16BE surrogate pairs, and multi-character ligatures.
pub fn build_tounicode_cmap(cid_to_unicode: &BTreeMap<u16, String>, cmap_name: &str) -> Vec<u8> {
    let mut out = String::with_capacity(512 + cid_to_unicode.len() * 20);
    let safe_name = pdf_escape_name(cmap_name);
    let _ = writeln!(out, "/CIDInit /ProcSet findresource begin");
    let _ = writeln!(out, "12 dict begin");
    let _ = writeln!(out, "begincmap");
    let _ = writeln!(
        out,
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def"
    );
    let _ = writeln!(out, "/CMapName /{safe_name} def");
    let _ = writeln!(out, "/CMapType 2 def");
    let _ = writeln!(out, "1 begincodespacerange");
    let _ = writeln!(out, "<0000> <FFFF>");
    let _ = writeln!(out, "endcodespacerange");

    // Partition into compact BMP ranges (`len >= 2`) and individual bfchar mappings
    let entries: Vec<(u16, &str)> = cid_to_unicode
        .iter()
        .filter(|(_, s)| !s.is_empty())
        .map(|(&cid, s)| (cid, s.as_str()))
        .collect();

    let mut ranges: Vec<(u16, u16, u16)> = Vec::new(); // (start_cid, end_cid, start_bmp_u16)
    let mut chars: Vec<(u16, String)> = Vec::new();

    let mut i = 0usize;
    while i < entries.len() {
        let (start_cid, text) = entries[i];
        if let Some(start_u16) = single_bmp_code_unit(text) {
            let mut end_idx = i;
            let mut cur_cid = start_cid;
            let mut cur_u16 = start_u16;
            while end_idx + 1 < entries.len() {
                let (next_cid, next_text) = entries[end_idx + 1];
                // Adobe Tech Note #5411: bfrange must not wrap low byte across 0xXXFF -> 0x(XX+1)00
                if (cur_cid & 0x00FF) == 0x00FF || (cur_u16 & 0x00FF) == 0x00FF {
                    break;
                }
                if next_cid == cur_cid + 1 && single_bmp_code_unit(next_text) == Some(cur_u16 + 1) {
                    cur_cid = next_cid;
                    cur_u16 += 1;
                    end_idx += 1;
                } else {
                    break;
                }
            }
            if end_idx > i {
                ranges.push((start_cid, cur_cid, start_u16));
                i = end_idx + 1;
                continue;
            }
        }
        chars.push((start_cid, encode_utf16be_hex(text)));
        i += 1;
    }

    for chunk in ranges.chunks(MAX_CMAP_BLOCK_ENTRIES) {
        let _ = writeln!(out, "{} beginbfrange", chunk.len());
        for &(start_cid, end_cid, start_u16) in chunk {
            let _ = writeln!(out, "<{start_cid:04X}> <{end_cid:04X}> <{start_u16:04X}>");
        }
        let _ = writeln!(out, "endbfrange");
    }

    for chunk in chars.chunks(MAX_CMAP_BLOCK_ENTRIES) {
        let _ = writeln!(out, "{} beginbfchar", chunk.len());
        for (cid, hex_dst) in chunk {
            let _ = writeln!(out, "<{cid:04X}> <{hex_dst}>");
        }
        let _ = writeln!(out, "endbfchar");
    }

    let _ = writeln!(out, "endcmap");
    let _ = writeln!(out, "CMapName currentdict /CMap defineresource pop");
    let _ = writeln!(out, "end");
    let _ = writeln!(out, "end");
    out.into_bytes()
}

fn single_bmp_code_unit(s: &str) -> Option<u16> {
    let mut it = s.chars();
    let ch = it.next()?;
    if it.next().is_some() {
        return None;
    }
    let cp = ch as u32;
    if cp <= 0xFFFF && !(0xD800..=0xDFFF).contains(&cp) {
        Some(cp as u16)
    } else {
        None
    }
}

fn encode_utf16be_hex(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 4);
    for unit in s.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out
}

// ============================================================================
// CFF Subsetter Engine (OTTO SFNT & Standalone CFF Table)
// ============================================================================

/// Options controlling OpenType CFF subsetting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CffSubsetOptions {
    /// Always include space (`U+0020`) when mapped in `cmap`.
    pub retain_space: bool,
    /// Prune unused Font DICTs in `FDArray` and densely remap `FDSelect` indices.
    pub prune_unused_fds: bool,
    /// Strip Global/Local Subr INDEXes when no retained CharString invokes `callgsubr`/`callsubr`.
    pub strip_unused_subrs: bool,
}

impl Default for CffSubsetOptions {
    fn default() -> Self {
        Self {
            retain_space: true,
            prune_unused_fds: true,
            strip_unused_subrs: true,
        }
    }
}

/// Complete subsetted OpenType CFF artifact ready for PDF `/Subtype /CIDFontType0C` embedding.
#[derive(Debug, Clone)]
pub struct CffSubsetResult {
    /// Valid standalone CID-keyed CFF v1.0 stream for `/FontFile3` (`/Subtype /CIDFontType0C`).
    pub cff_bytes: Vec<u8>,
    /// Valid UTF-16BE `/ToUnicode` CMap stream bytes.
    pub to_unicode_cmap: Vec<u8>,
    /// Compressed `/DW` + `/W` width specification (1000-unit PDF glyph space).
    pub widths: CidWidthTable,
    /// Mapping from original source GID -> new dense subset GID/CID (`0 -> 0` always preserved).
    pub gid_map: BTreeMap<u16, u16>,
    /// Mapping from Unicode scalar -> new dense subset CID.
    pub unicode_to_cid: BTreeMap<u32, u16>,
    /// Mapping from new dense subset CID -> Unicode string (for `/ToUnicode` CMap).
    pub cid_to_unicode: BTreeMap<u16, String>,
    /// Number of retained glyphs in the subset (`K`, including `.notdef` at `0`).
    pub glyph_count: u16,
    /// Number of original glyphs in the source CFF table.
    pub source_glyph_count: u16,
    /// Number of retained Font DICTs in `FDArray`.
    pub retained_fd_count: usize,
    /// Font units per em (`head.unitsPerEm`, or `1000` for raw CFF).
    pub units_per_em: u16,
    /// Typographic ascender in 1000-unit PDF glyph space.
    pub ascender_1000: i32,
    /// Typographic descender in 1000-unit PDF glyph space.
    pub descender_1000: i32,
    /// Font bounding box `[llx, lly, urx, ury]` in 1000-unit PDF glyph space.
    pub bbox_1000: [i32; 4],
    /// Italic angle in degrees.
    pub italic_angle: f64,
    /// Deterministic 6-letter uppercase PDF subset tag (`A..=Z`).
    pub subset_tag: String,
    /// Subset-tagged PostScript font name (`<TAG>+<BaseName>`).
    pub postscript_name: String,
    /// Whether the source font was originally CID-keyed (`ROS` present).
    pub source_was_cid_keyed: bool,
}

/// Subset an OpenType CFF (`.otf` / `OTTO`) font binary for the requested Unicode `codepoints`.
pub fn subset_otf_cff(
    otf_bytes: &[u8],
    codepoints: &[char],
    options: &CffSubsetOptions,
) -> Result<CffSubsetResult, CffSubsetError> {
    let face = SfntFace::parse(otf_bytes, 0)
        .map_err(|_| CffSubsetError::Malformed("failed to parse SFNT container"))?;
    match face.flavor {
        SfntFlavor::OpenTypeCff => {}
        SfntFlavor::TrueType => return Err(CffSubsetError::NotOpenTypeCff(0x0001_0000)),
        SfntFlavor::Unknown(v) => return Err(CffSubsetError::NotOpenTypeCff(v)),
    }

    let cff_table = face
        .table(b"CFF ")
        .ok_or(CffSubsetError::MissingTable("CFF "))?;
    let cmap_table = face
        .table(b"cmap")
        .ok_or(CffSubsetError::MissingTable("cmap"))?;
    let head_table = face
        .table(b"head")
        .ok_or(CffSubsetError::MissingTable("head"))?;
    let hhea_table = face
        .table(b"hhea")
        .ok_or(CffSubsetError::MissingTable("hhea"))?;
    let hmtx_table = face
        .table(b"hmtx")
        .ok_or(CffSubsetError::MissingTable("hmtx"))?;

    let units_per_em = read_u16_be(head_table, 18)
        .filter(|&v| v > 0)
        .unwrap_or(1000);
    let ascender_raw = read_i16_be(hhea_table, 4).unwrap_or(800);
    let descender_raw = read_i16_be(hhea_table, 6).unwrap_or(-200);
    let num_h_metrics = usize::from(read_u16_be(hhea_table, 34).unwrap_or(1));
    let head_bbox = [
        i32::from(read_i16_be(head_table, 36).unwrap_or(0)),
        i32::from(read_i16_be(head_table, 38).unwrap_or(-200)),
        i32::from(read_i16_be(head_table, 40).unwrap_or(1000)),
        i32::from(read_i16_be(head_table, 42).unwrap_or(800)),
    ];

    let mut query_chars: Vec<char> = codepoints.to_vec();
    if options.retain_space {
        query_chars.push(' ');
    }
    let unicode_to_old_gid = resolve_codepoints_from_cmap(cmap_table, &query_chars);
    let seed_gids: Vec<u16> = unicode_to_old_gid.values().copied().collect();

    let scale = 1000.0 / f64::from(units_per_em);
    let parsed_cff = ParsedCff::parse(cff_table)?;

    // Build per-old-GID advance width table from `hmtx` scaled to 1000-unit PDF space
    let mut old_gid_widths_1000: BTreeMap<u16, i32> = BTreeMap::new();
    let last_metric_width = if num_h_metrics > 0 {
        let last_off = (num_h_metrics - 1) * 4;
        read_u16_be(hmtx_table, last_off).unwrap_or(units_per_em)
    } else {
        units_per_em
    };
    for old_gid in 0..parsed_cff.num_glyphs().min(usize::from(u16::MAX)) {
        let adv = if old_gid < num_h_metrics {
            read_u16_be(hmtx_table, old_gid * 4).unwrap_or(last_metric_width)
        } else {
            last_metric_width
        };
        old_gid_widths_1000.insert(old_gid as u16, (f64::from(adv) * scale).round() as i32);
    }

    let mut result = subset_parsed_cff(
        &parsed_cff,
        otf_bytes,
        &seed_gids,
        &unicode_to_old_gid,
        Some(&old_gid_widths_1000),
        options,
    )?;

    result.units_per_em = units_per_em;
    result.ascender_1000 = (f64::from(ascender_raw) * scale).round() as i32;
    result.descender_1000 = (f64::from(descender_raw) * scale).round() as i32;
    result.bbox_1000 = [
        (f64::from(head_bbox[0]) * scale).round() as i32,
        (f64::from(head_bbox[1]) * scale).round() as i32,
        (f64::from(head_bbox[2]) * scale).round() as i32,
        (f64::from(head_bbox[3]) * scale).round() as i32,
    ];
    Ok(result)
}

/// Subset a standalone raw `CFF ` table using explicit GIDs and optional `(unicode -> old_gid)` map.
pub fn subset_cff_table(
    cff_bytes: &[u8],
    seed_gids: &[u16],
    unicode_to_old_gid: &BTreeMap<u32, u16>,
    old_gid_widths_1000: Option<&BTreeMap<u16, i32>>,
    options: &CffSubsetOptions,
) -> Result<CffSubsetResult, CffSubsetError> {
    let parsed = ParsedCff::parse(cff_bytes)?;
    subset_parsed_cff(
        &parsed,
        cff_bytes,
        seed_gids,
        unicode_to_old_gid,
        old_gid_widths_1000,
        options,
    )
}

fn subset_parsed_cff(
    parsed: &ParsedCff<'_>,
    tag_seed_bytes: &[u8],
    seed_gids: &[u16],
    unicode_to_old_gid: &BTreeMap<u32, u16>,
    old_gid_widths_1000: Option<&BTreeMap<u16, i32>>,
    options: &CffSubsetOptions,
) -> Result<CffSubsetResult, CffSubsetError> {
    let source_glyph_count = parsed.num_glyphs();
    if source_glyph_count == 0 {
        return Err(CffSubsetError::EmptyFont);
    }

    // 1. Determine sorted unique retained GIDs (always keeping GID 0 = .notdef)
    let mut retained: BTreeSet<u16> = BTreeSet::new();
    retained.insert(0);
    for &gid in seed_gids {
        if usize::from(gid) < source_glyph_count {
            retained.insert(gid);
        }
    }
    for &gid in unicode_to_old_gid.values() {
        if usize::from(gid) < source_glyph_count {
            retained.insert(gid);
        }
    }
    if retained.len() > usize::from(u16::MAX) {
        return Err(CffSubsetError::TooManyGlyphs);
    }

    let new_to_old: Vec<u16> = retained.into_iter().collect();
    let mut gid_map: BTreeMap<u16, u16> = BTreeMap::new();
    for (new_idx, &old_gid) in new_to_old.iter().enumerate() {
        gid_map.insert(old_gid, new_idx as u16);
    }
    let glyph_count = new_to_old.len() as u16;

    // 2. Build Unicode <-> new CID mappings
    let mut unicode_to_cid: BTreeMap<u32, u16> = BTreeMap::new();
    let mut cid_to_unicode: BTreeMap<u16, String> = BTreeMap::new();
    for (&cp, &old_gid) in unicode_to_old_gid {
        if let Some(&new_cid) = gid_map.get(&old_gid) {
            unicode_to_cid.insert(cp, new_cid);
            if new_cid != 0
                && !cid_to_unicode.contains_key(&new_cid)
                && let Some(ch) = char::from_u32(cp)
            {
                cid_to_unicode.insert(new_cid, ch.to_string());
            }
        }
    }

    // 3. Collect retained CharStrings, scan subr usage, and remap FDArray / FDSelect
    let mut subset_charstrings: Vec<&[u8]> = Vec::with_capacity(new_to_old.len());
    let mut any_global_subr = false;
    let mut used_old_fds: BTreeSet<u8> = BTreeSet::new();
    let mut per_old_fd_uses_local: BTreeMap<u8, bool> = BTreeMap::new();
    let mut new_gid_old_fd: Vec<u8> = Vec::with_capacity(new_to_old.len());

    for &old_gid in &new_to_old {
        let cs = parsed.charstrings[usize::from(old_gid)];
        subset_charstrings.push(cs);
        let (uses_local, uses_global) = scan_charstring_subr_usage(cs);
        if uses_global {
            any_global_subr = true;
        }
        let old_fd = parsed
            .fd_select
            .as_ref()
            .map_or(0, |sel| sel.fd_for_glyph(old_gid));
        let clamped_fd = if usize::from(old_fd) < parsed.font_dicts.len() {
            old_fd
        } else {
            0
        };
        used_old_fds.insert(clamped_fd);
        if uses_local {
            per_old_fd_uses_local.insert(clamped_fd, true);
        }
        new_gid_old_fd.push(clamped_fd);
    }

    let kept_old_fds: Vec<u8> = if options.prune_unused_fds {
        used_old_fds.into_iter().collect()
    } else {
        (0..parsed.font_dicts.len().min(256) as u8).collect()
    };
    let mut old_fd_to_new: BTreeMap<u8, u8> = BTreeMap::new();
    for (new_fd, &old_fd) in kept_old_fds.iter().enumerate() {
        old_fd_to_new.insert(old_fd, new_fd as u8);
    }
    let subset_fd_select_vec: Vec<u8> = new_gid_old_fd
        .iter()
        .map(|old_fd| old_fd_to_new.get(old_fd).copied().unwrap_or(0))
        .collect();

    // 4. Build subset tag and tagged PostScript font name
    let subset_tag = compute_subset_tag(tag_seed_bytes, &new_to_old);
    let clean_base = sanitize_ps_name(&parsed.font_name);
    let postscript_name = format!("{subset_tag}+{clean_base}");

    // 5. Assemble standalone CID-keyed CFF v1.0 binary (`CIDFontType0C`)
    let retain_global_subrs = !options.strip_unused_subrs || any_global_subr;
    let cff_bytes = assemble_cid_cff_binary(
        parsed,
        &postscript_name,
        &subset_charstrings,
        &kept_old_fds,
        &per_old_fd_uses_local,
        &subset_fd_select_vec,
        retain_global_subrs,
        options.strip_unused_subrs,
    )?;

    // 6. Build compressed `/DW` & `/W` width table
    let mut cid_widths: BTreeMap<u16, i32> = BTreeMap::new();
    for (new_cid_idx, &old_gid) in new_to_old.iter().enumerate() {
        let new_cid = new_cid_idx as u16;
        let width = if let Some(w_map) = old_gid_widths_1000
            && let Some(&w) = w_map.get(&old_gid)
        {
            w
        } else {
            let old_fd = new_gid_old_fd[new_cid_idx];
            let def_w = parsed
                .font_dicts
                .get(usize::from(old_fd))
                .map_or(1000, |fd| fd.private_dict.default_width_x);
            if def_w > 0 { def_w } else { 1000 }
        };
        cid_widths.insert(new_cid, width);
    }
    let widths = CidWidthTable::build(&cid_widths);

    // 7. Build UTF-16BE `/ToUnicode` CMap
    let cmap_name = format!("{subset_tag}+UCS");
    let to_unicode_cmap = build_tounicode_cmap(&cid_to_unicode, &cmap_name);

    Ok(CffSubsetResult {
        cff_bytes,
        to_unicode_cmap,
        widths,
        gid_map,
        unicode_to_cid,
        cid_to_unicode,
        glyph_count,
        source_glyph_count: source_glyph_count.min(usize::from(u16::MAX)) as u16,
        retained_fd_count: kept_old_fds.len(),
        units_per_em: 1000,
        ascender_1000: parsed.top_dict.font_bbox[3].max(800),
        descender_1000: parsed.top_dict.font_bbox[1].min(-200),
        bbox_1000: parsed.top_dict.font_bbox,
        italic_angle: parsed.top_dict.italic_angle,
        subset_tag,
        postscript_name,
        source_was_cid_keyed: parsed.top_dict.is_cid_keyed(),
    })
}

fn sanitize_ps_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "CffSubset".to_string()
    } else {
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn assemble_cid_cff_binary(
    parsed: &ParsedCff<'_>,
    postscript_name: &str,
    charstrings: &[&[u8]],
    kept_old_fds: &[u8],
    per_old_fd_uses_local: &BTreeMap<u8, bool>,
    fd_select_vec: &[u8],
    retain_global_subrs: bool,
    strip_unused_subrs: bool,
) -> Result<Vec<u8>, CffSubsetError> {
    // Build custom String INDEX:
    // SID 391: Registry ("Adobe")
    // SID 392: Ordering ("Identity")
    // SID 393+: Optional per-FD FontNames
    let mut custom_strings: Vec<Vec<u8>> = vec![b"Adobe".to_vec(), b"Identity".to_vec()];
    let registry_sid = i32::from(CFF_FIRST_CUSTOM_SID);
    let ordering_sid = i32::from(CFF_FIRST_CUSTOM_SID + 1);
    let mut fd_name_sids: Vec<i32> = Vec::with_capacity(kept_old_fds.len());
    for (idx, &old_fd) in kept_old_fds.iter().enumerate() {
        let sid = i32::from(CFF_FIRST_CUSTOM_SID) + custom_strings.len() as i32;
        let label = parsed
            .font_dicts
            .get(usize::from(old_fd))
            .and_then(|fd| fd.font_name.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{postscript_name}-FD{idx}"));
        custom_strings.push(label.into_bytes());
        fd_name_sids.push(sid);
    }

    let name_bytes = postscript_name.as_bytes();
    let name_index = encode_cff_index(&[name_bytes])?;
    let string_slices: Vec<&[u8]> = custom_strings.iter().map(Vec::as_slice).collect();
    let string_index = encode_cff_index(&string_slices)?;
    let global_subr_index = if retain_global_subrs && !parsed.global_subrs.is_empty() {
        encode_cff_index(&parsed.global_subrs)?
    } else {
        encode_cff_index(&[])?
    };

    // Build Charset (Format 2 compact CID identity range: GID 1..K-1 -> CID 1..K-1)
    let charset_bytes = encode_cid_charset(charstrings.len());
    // Build FDSelect (choose smaller of Format 0 vs Format 3)
    let fd_select_bytes = encode_compact_fd_select(fd_select_vec);
    // Build CharStrings INDEX
    let charstrings_index = encode_cff_index(charstrings)?;

    // Build each retained Private DICT + optional Local Subr INDEX payload
    let mut private_blobs: Vec<(Vec<u8>, usize)> = Vec::with_capacity(kept_old_fds.len());
    for &old_fd in kept_old_fds {
        let fd = parsed
            .font_dicts
            .get(usize::from(old_fd))
            .ok_or(CffSubsetError::Malformed("FD index out of bounds"))?;
        let keep_local = !fd.local_subrs.is_empty()
            && (!strip_unused_subrs
                || per_old_fd_uses_local.get(&old_fd).copied().unwrap_or(false));
        let (priv_bytes, priv_dict_size) =
            encode_private_with_optional_subrs(&fd.private_dict, &fd.local_subrs, keep_local)?;
        private_blobs.push((priv_bytes, priv_dict_size));
    }

    // Iterative offset convergence for Top DICT + FDArray offsets
    // Layout after 4-byte Header:
    //   1. Name INDEX
    //   2. Top DICT INDEX
    //   3. String INDEX
    //   4. Global Subr INDEX
    //   5. Charset (if glyph_count > 1)
    //   6. FDSelect
    //   7. CharStrings INDEX
    //   8. FDArray INDEX
    //   9. Private DICT + Local Subr blobs
    let mut charset_off: usize = 0;
    let mut fd_select_off: usize = 0;
    let mut charstrings_off: usize = 0;
    let mut fd_array_off: usize = 0;
    let mut private_offs: Vec<usize> = vec![0; private_blobs.len()];

    for pass in 0..8 {
        // Encode FDArray Font DICTs using current `private_offs`
        let mut fd_dict_payloads: Vec<Vec<u8>> = Vec::with_capacity(private_blobs.len());
        for (idx, (_, priv_dict_size)) in private_blobs.iter().enumerate() {
            let entries = vec![
                CffDictEntry {
                    op: CffDictOp::Escaped(38), // FontName
                    operands: vec![CffNumber::Int(fd_name_sids[idx])],
                },
                CffDictEntry {
                    op: CffDictOp::One(18), // Private (size, offset)
                    operands: vec![
                        CffNumber::Int(*priv_dict_size as i32),
                        CffNumber::Int(private_offs[idx] as i32),
                    ],
                },
            ];
            fd_dict_payloads.push(encode_cff_dict(&entries));
        }
        let fd_slices: Vec<&[u8]> = fd_dict_payloads.iter().map(Vec::as_slice).collect();
        let fd_array_index = encode_cff_index(&fd_slices)?;

        // Encode Top DICT (ROS MUST be first operator for CIDFontType0C!)
        let mut top_entries = vec![CffDictEntry {
            op: CffDictOp::Escaped(30), // ROS
            operands: vec![
                CffNumber::Int(registry_sid),
                CffNumber::Int(ordering_sid),
                CffNumber::Int(0),
            ],
        }];
        if parsed.top_dict.font_bbox != [0, 0, 0, 0] {
            top_entries.push(CffDictEntry {
                op: CffDictOp::One(5), // FontBBox
                operands: parsed
                    .top_dict
                    .font_bbox
                    .iter()
                    .map(|&v| CffNumber::Int(v))
                    .collect(),
            });
        }
        if let Some(mat) = parsed.top_dict.font_matrix {
            top_entries.push(CffDictEntry {
                op: CffDictOp::Escaped(7), // FontMatrix
                operands: mat.iter().map(|&v| CffNumber::Real(v)).collect(),
            });
        }
        top_entries.push(CffDictEntry {
            op: CffDictOp::Escaped(34), // CIDCount
            operands: vec![CffNumber::Int(charstrings.len() as i32)],
        });
        top_entries.push(CffDictEntry {
            op: CffDictOp::One(15), // charset
            operands: vec![CffNumber::Int(charset_off as i32)],
        });
        top_entries.push(CffDictEntry {
            op: CffDictOp::One(17), // CharStrings
            operands: vec![CffNumber::Int(charstrings_off as i32)],
        });
        top_entries.push(CffDictEntry {
            op: CffDictOp::Escaped(36), // FDArray
            operands: vec![CffNumber::Int(fd_array_off as i32)],
        });
        top_entries.push(CffDictEntry {
            op: CffDictOp::Escaped(37), // FDSelect
            operands: vec![CffNumber::Int(fd_select_off as i32)],
        });

        let top_dict_bytes = encode_cff_dict(&top_entries);
        let top_dict_index = encode_cff_index(&[top_dict_bytes.as_slice()])?;

        // Compute exact new offsets from this pass's serialized section sizes
        let mut cursor = 4usize; // Header
        cursor += name_index.len();
        cursor += top_dict_index.len();
        cursor += string_index.len();
        cursor += global_subr_index.len();

        let next_charset_off = if charset_bytes.is_empty() { 0 } else { cursor };
        cursor += charset_bytes.len();
        let next_fd_select_off = cursor;
        cursor += fd_select_bytes.len();
        let next_charstrings_off = cursor;
        cursor += charstrings_index.len();
        let next_fd_array_off = cursor;
        cursor += fd_array_index.len();

        let mut next_private_offs = Vec::with_capacity(private_blobs.len());
        for (blob, _) in &private_blobs {
            next_private_offs.push(cursor);
            cursor += blob.len();
        }

        if pass > 0
            && next_charset_off == charset_off
            && next_fd_select_off == fd_select_off
            && next_charstrings_off == charstrings_off
            && next_fd_array_off == fd_array_off
            && next_private_offs == private_offs
        {
            let mut out = Vec::with_capacity(cursor);
            // 4-byte CFF v1.0 Header (offSize=4 for header field)
            out.extend_from_slice(&[1, 0, 4, 4]);
            out.extend_from_slice(&name_index);
            out.extend_from_slice(&top_dict_index);
            out.extend_from_slice(&string_index);
            out.extend_from_slice(&global_subr_index);
            out.extend_from_slice(&charset_bytes);
            out.extend_from_slice(&fd_select_bytes);
            out.extend_from_slice(&charstrings_index);
            out.extend_from_slice(&fd_array_index);
            for (blob, _) in &private_blobs {
                out.extend_from_slice(blob);
            }
            return Ok(out);
        }

        charset_off = next_charset_off;
        fd_select_off = next_fd_select_off;
        charstrings_off = next_charstrings_off;
        fd_array_off = next_fd_array_off;
        private_offs = next_private_offs;
    }

    Err(CffSubsetError::OffsetConvergenceFailed(8))
}

fn encode_cid_charset(glyph_count: usize) -> Vec<u8> {
    if glyph_count <= 1 {
        return Vec::new();
    }
    // Format 2: 1-byte format (2), 2-byte first CID (1), 2-byte nLeft (glyph_count - 2)
    let n_left = (glyph_count - 2) as u16;
    let mut out = Vec::with_capacity(5);
    out.push(2);
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&n_left.to_be_bytes());
    out
}

fn encode_compact_fd_select(fd_vec: &[u8]) -> Vec<u8> {
    // Build Format 3 ranges
    let mut ranges: Vec<(u16, u8)> = Vec::new();
    for (gid, &fd) in fd_vec.iter().enumerate() {
        if ranges.last().is_none_or(|&(_, prev_fd)| prev_fd != fd) {
            ranges.push((gid as u16, fd));
        }
    }
    let fmt0_len = 1 + fd_vec.len();
    let fmt3_len = 1 + 2 + ranges.len() * 3 + 2;

    if fmt3_len <= fmt0_len {
        let mut out = Vec::with_capacity(fmt3_len);
        out.push(3);
        out.extend_from_slice(&(ranges.len() as u16).to_be_bytes());
        for (first, fd) in ranges {
            out.extend_from_slice(&first.to_be_bytes());
            out.push(fd);
        }
        out.extend_from_slice(&(fd_vec.len() as u16).to_be_bytes());
        out
    } else {
        let mut out = Vec::with_capacity(fmt0_len);
        out.push(0);
        out.extend_from_slice(fd_vec);
        out
    }
}

fn encode_private_with_optional_subrs(
    priv_dict: &ParsedPrivateDict,
    local_subrs: &[&[u8]],
    keep_local_subrs: bool,
) -> Result<(Vec<u8>, usize), CffSubsetError> {
    if !keep_local_subrs || local_subrs.is_empty() {
        let dict_bytes = encode_cff_dict(&priv_dict.base_entries);
        let len = dict_bytes.len();
        return Ok((dict_bytes, len));
    }

    let local_subr_index = encode_cff_index(local_subrs)?;
    let mut rel_off = encode_cff_dict(&priv_dict.base_entries).len() + 2;
    for _ in 0..6 {
        let mut entries = priv_dict.base_entries.clone();
        entries.push(CffDictEntry {
            op: CffDictOp::One(19), // Subrs (offset relative to Private DICT start)
            operands: vec![CffNumber::Int(rel_off as i32)],
        });
        let dict_bytes = encode_cff_dict(&entries);
        if dict_bytes.len() == rel_off {
            let dict_len = dict_bytes.len();
            let mut blob = Vec::with_capacity(dict_len + local_subr_index.len());
            blob.extend_from_slice(&dict_bytes);
            blob.extend_from_slice(&local_subr_index);
            return Ok((blob, dict_len));
        }
        rel_off = dict_bytes.len();
    }
    Err(CffSubsetError::OffsetConvergenceFailed(6))
}

// ============================================================================
// PDF Indirect Object Emitter for Subsetted CIDFontType0C Fonts
// ============================================================================

/// Indirect object IDs emitted into a [`PdfObjectWriter`] for a subsetted CFF CIDFontType0 font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CffPdfFontRefs {
    pub type0_font_id: u32,
    pub cid_font_id: u32,
    pub descriptor_id: u32,
    pub font_file3_id: u32,
    pub to_unicode_id: u32,
}

/// Emit all 5 PDF indirect objects for a subsetted OpenType CFF font (`/Subtype /Type0`,
/// descendant `/Subtype /CIDFontType0`, `/FontDescriptor`, `/FontFile3 /Subtype /CIDFontType0C`,
/// and `/ToUnicode` CMap stream).
pub fn emit_cff_font_objects(
    writer: &mut PdfObjectWriter,
    subset: &CffSubsetResult,
    compress: bool,
) -> CffPdfFontRefs {
    // 1. /FontFile3 stream (/Subtype /CIDFontType0C)
    let (cff_payload, cff_filter) = if compress {
        (zlib_compress(&subset.cff_bytes), " /Filter /FlateDecode")
    } else {
        (subset.cff_bytes.clone(), "")
    };
    let ff3_dict = format!(
        "<< /Subtype /CIDFontType0C /Length {}{cff_filter} >>",
        cff_payload.len()
    );
    let font_file3_id = writer.alloc(build_stream_object(&ff3_dict, &cff_payload));

    // 2. /ToUnicode CMap stream
    let (cmap_payload, cmap_filter) = if compress {
        (
            zlib_compress(&subset.to_unicode_cmap),
            " /Filter /FlateDecode",
        )
    } else {
        (subset.to_unicode_cmap.clone(), "")
    };
    let cmap_dict = format!("<< /Length {}{cmap_filter} >>", cmap_payload.len());
    let to_unicode_id = writer.alloc(build_stream_object(&cmap_dict, &cmap_payload));

    // 3. /FontDescriptor
    let ps_escaped = pdf_escape_name(&subset.postscript_name);
    let [llx, lly, urx, ury] = subset.bbox_1000;
    let cap_height = (subset.ascender_1000 * 7 / 10).max(500);
    let flags: u32 = 4; // Symbolic bit (standard for subsetted Identity-H CIDFonts)
    let italic_str = super::stream_opt::format_pdf_num(subset.italic_angle, 2);
    let descriptor = format!(
        "<< /Type /FontDescriptor /FontName /{ps_escaped} /Flags {flags} /FontBBox [{llx} {lly} {urx} {ury}] /ItalicAngle {italic_str} /Ascent {} /Descent {} /CapHeight {cap_height} /StemV 80 /FontFile3 {font_file3_id} 0 R >>",
        subset.ascender_1000, subset.descender_1000,
    );
    let descriptor_id = writer.alloc(descriptor.into_bytes());

    // 4. Descendant /CIDFontType0 dictionary
    let w_array = subset.widths.to_pdf_w_array();
    let w_clause = if subset.widths.entries.is_empty() {
        String::new()
    } else {
        format!(" /W {w_array}")
    };
    let cid_font = format!(
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /{ps_escaped} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {descriptor_id} 0 R /DW {}{w_clause} >>",
        subset.widths.default_width
    );
    let cid_font_id = writer.alloc(cid_font.into_bytes());

    // 5. Top-level /Type0 composite font dictionary
    let type0_font = format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /{ps_escaped} /Encoding /Identity-H /DescendantFonts [{cid_font_id} 0 R] /ToUnicode {to_unicode_id} 0 R >>"
    );
    let type0_font_id = writer.alloc(type0_font.into_bytes());

    CffPdfFontRefs {
        type0_font_id,
        cid_font_id,
        descriptor_id,
        font_file3_id,
        to_unicode_id,
    }
}

// ============================================================================
// Clean-Room Synthetic OpenType CFF (`OTTO`) Builder (for Testing & Synthesis)
// ============================================================================

/// Glyph specification used by [`build_synthetic_otf_cff`] to synthesize valid `OTTO` CFF fonts.
#[derive(Debug, Clone)]
pub struct SyntheticCffGlyph {
    pub unicode: Option<char>,
    pub advance_width: u16,
    pub charstring: Vec<u8>,
    pub fd_index: u8,
}

/// Parameters for [`build_synthetic_otf_cff`].
#[derive(Debug, Clone)]
pub struct SyntheticCffFontSpec {
    pub font_name: String,
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub cid_keyed: bool,
    pub num_fds: usize,
    pub global_subrs: Vec<Vec<u8>>,
    pub local_subrs_per_fd: Vec<Vec<Vec<u8>>>,
    /// Glyphs starting at GID `0` (`.notdef`).
    pub glyphs: Vec<SyntheticCffGlyph>,
}

/// Construct a complete, spec-valid OpenType CFF (`OTTO`) SFNT binary containing `CFF `,
/// `cmap` (Format 12), `head`, `hhea`, `hmtx`, and `maxp` tables.
pub fn build_synthetic_otf_cff(spec: &SyntheticCffFontSpec) -> Result<Vec<u8>, CffSubsetError> {
    if spec.glyphs.is_empty() {
        return Err(CffSubsetError::EmptyFont);
    }

    let cff_table = build_synthetic_cff_table(spec)?;
    let upm = spec.units_per_em.max(1);
    let num_glyphs = spec.glyphs.len() as u16;

    // `head` (54 bytes)
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head[18..20].copy_from_slice(&upm.to_be_bytes());
    head[36..38].copy_from_slice(&0i16.to_be_bytes());
    head[38..40].copy_from_slice(&spec.descender.to_be_bytes());
    head[40..42].copy_from_slice(&(upm as i16).to_be_bytes());
    head[42..44].copy_from_slice(&spec.ascender.to_be_bytes());

    // `hhea` (36 bytes)
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&spec.ascender.to_be_bytes());
    hhea[6..8].copy_from_slice(&spec.descender.to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());

    // `hmtx` (4 * num_glyphs bytes)
    let mut hmtx = Vec::with_capacity(spec.glyphs.len() * 4);
    for g in &spec.glyphs {
        hmtx.extend_from_slice(&g.advance_width.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }

    // `maxp` v0.5 for CFF (6 bytes)
    let mut maxp = Vec::with_capacity(6);
    maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp.extend_from_slice(&num_glyphs.to_be_bytes());

    // `cmap` with Format 12 subtable (platform 3, encoding 10)
    let mut cp_pairs: Vec<(u32, u16)> = spec
        .glyphs
        .iter()
        .enumerate()
        .filter_map(|(gid, g)| g.unicode.map(|ch| (ch as u32, gid as u16)))
        .collect();
    cp_pairs.sort_by_key(|&(cp, _)| cp);
    cp_pairs.dedup_by_key(|p| p.0);

    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for (cp, gid) in cp_pairs {
        let gid32 = u32::from(gid);
        if let Some(last) = groups.last_mut()
            && cp == last.1 + 1
            && gid32 == last.2 + (last.1 - last.0) + 1
        {
            last.1 = cp;
        } else {
            groups.push((cp, cp, gid32));
        }
    }
    let fmt12_len = 16 + groups.len() * 12;
    let mut cmap = Vec::with_capacity(12 + fmt12_len);
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID (Windows)
    cmap.extend_from_slice(&10u16.to_be_bytes()); // encodingID (UCS-4)
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset
    cmap.extend_from_slice(&12u16.to_be_bytes()); // format 12
    cmap.extend_from_slice(&0u16.to_be_bytes()); // reserved
    cmap.extend_from_slice(&(fmt12_len as u32).to_be_bytes());
    cmap.extend_from_slice(&0u32.to_be_bytes()); // language
    cmap.extend_from_slice(&(groups.len() as u32).to_be_bytes());
    for (start_cp, end_cp, start_gid) in groups {
        cmap.extend_from_slice(&start_cp.to_be_bytes());
        cmap.extend_from_slice(&end_cp.to_be_bytes());
        cmap.extend_from_slice(&start_gid.to_be_bytes());
    }

    let mut tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    tables.insert(*b"CFF ", cff_table);
    tables.insert(*b"cmap", cmap);
    tables.insert(*b"head", head);
    tables.insert(*b"hhea", hhea);
    tables.insert(*b"hmtx", hmtx);
    tables.insert(*b"maxp", maxp);

    assemble_otto_sfnt(&tables)
}

fn build_synthetic_cff_table(spec: &SyntheticCffFontSpec) -> Result<Vec<u8>, CffSubsetError> {
    let cs_slices: Vec<&[u8]> = spec
        .glyphs
        .iter()
        .map(|g| g.charstring.as_slice())
        .collect();
    let global_slices: Vec<&[u8]> = spec.global_subrs.iter().map(Vec::as_slice).collect();

    if !spec.cid_keyed {
        // Name-keyed CFF v1.0
        let name_index = encode_cff_index(&[spec.font_name.as_bytes()])?;
        let string_index = encode_cff_index(&[])?;
        let global_index = encode_cff_index(&global_slices)?;
        let charstrings_index = encode_cff_index(&cs_slices)?;
        let charset = encode_cid_charset(spec.glyphs.len());

        let base_priv = ParsedPrivateDict {
            base_entries: vec![CffDictEntry {
                op: CffDictOp::One(20),
                operands: vec![CffNumber::Int(600)],
            }],
            local_subrs_rel_offset: None,
            default_width_x: 600,
            nominal_width_x: 0,
        };
        let local_slices: Vec<&[u8]> = spec
            .local_subrs_per_fd
            .first()
            .map(|v| v.iter().map(Vec::as_slice).collect())
            .unwrap_or_default();
        let (priv_blob, priv_size) = encode_private_with_optional_subrs(
            &base_priv,
            &local_slices,
            !local_slices.is_empty(),
        )?;

        let mut charset_off = 0usize;
        let mut cs_off = 0usize;
        let mut priv_off = 0usize;
        for pass in 0..8 {
            let entries = vec![
                CffDictEntry {
                    op: CffDictOp::One(5),
                    operands: vec![
                        CffNumber::Int(0),
                        CffNumber::Int(i32::from(spec.descender)),
                        CffNumber::Int(i32::from(spec.units_per_em)),
                        CffNumber::Int(i32::from(spec.ascender)),
                    ],
                },
                CffDictEntry {
                    op: CffDictOp::One(15),
                    operands: vec![CffNumber::Int(charset_off as i32)],
                },
                CffDictEntry {
                    op: CffDictOp::One(17),
                    operands: vec![CffNumber::Int(cs_off as i32)],
                },
                CffDictEntry {
                    op: CffDictOp::One(18),
                    operands: vec![
                        CffNumber::Int(priv_size as i32),
                        CffNumber::Int(priv_off as i32),
                    ],
                },
            ];
            let td_bytes = encode_cff_dict(&entries);
            let td_index = encode_cff_index(&[td_bytes.as_slice()])?;
            let mut cur =
                4 + name_index.len() + td_index.len() + string_index.len() + global_index.len();
            let n_charset = if charset.is_empty() { 0 } else { cur };
            cur += charset.len();
            let n_cs = cur;
            cur += charstrings_index.len();
            let n_priv = cur;
            cur += priv_blob.len();

            if pass > 0 && n_charset == charset_off && n_cs == cs_off && n_priv == priv_off {
                let mut out = Vec::with_capacity(cur);
                out.extend_from_slice(&[1, 0, 4, 4]);
                out.extend_from_slice(&name_index);
                out.extend_from_slice(&td_index);
                out.extend_from_slice(&string_index);
                out.extend_from_slice(&global_index);
                out.extend_from_slice(&charset);
                out.extend_from_slice(&charstrings_index);
                out.extend_from_slice(&priv_blob);
                return Ok(out);
            }
            charset_off = n_charset;
            cs_off = n_cs;
            priv_off = n_priv;
        }
        return Err(CffSubsetError::OffsetConvergenceFailed(8));
    }

    // CID-keyed CFF v1.0 with FDArray & FDSelect
    let num_fds = spec.num_fds.max(1);
    let mut font_dicts = Vec::with_capacity(num_fds);
    for fd_idx in 0..num_fds {
        let local: Vec<&[u8]> = spec
            .local_subrs_per_fd
            .get(fd_idx)
            .map(|v| v.iter().map(Vec::as_slice).collect())
            .unwrap_or_default();
        font_dicts.push(ParsedFontDict {
            font_name: Some(format!("{}-Sub{fd_idx}", spec.font_name)),
            private_dict: ParsedPrivateDict {
                base_entries: vec![CffDictEntry {
                    op: CffDictOp::One(20),
                    operands: vec![CffNumber::Int(500 + (fd_idx as i32) * 100)],
                }],
                local_subrs_rel_offset: None,
                default_width_x: 500 + (fd_idx as i32) * 100,
                nominal_width_x: 0,
            },
            local_subrs: local,
        });
    }

    let parsed_stub = ParsedCff {
        header: CffHeader {
            major: 1,
            minor: 0,
            hdr_size: 4,
            off_size: 4,
        },
        font_name: spec.font_name.clone(),
        top_dict: CffTopDict {
            ros: Some((CFF_FIRST_CUSTOM_SID, CFF_FIRST_CUSTOM_SID + 1, 0)),
            font_bbox: [
                0,
                i32::from(spec.descender),
                i32::from(spec.units_per_em),
                i32::from(spec.ascender),
            ],
            ..CffTopDict::default()
        },
        strings: Vec::new(),
        global_subrs: global_slices,
        charstrings: cs_slices.clone(),
        font_dicts,
        fd_select: None,
    };

    let kept_fds: Vec<u8> = (0..num_fds as u8).collect();
    let fd_select_vec: Vec<u8> = spec
        .glyphs
        .iter()
        .map(|g| (usize::from(g.fd_index) % num_fds) as u8)
        .collect();
    let mut all_local = BTreeMap::new();
    for &fd in &kept_fds {
        all_local.insert(fd, true);
    }

    assemble_cid_cff_binary(
        &parsed_stub,
        &spec.font_name,
        &cs_slices,
        &kept_fds,
        &all_local,
        &fd_select_vec,
        true,
        false,
    )
}

fn assemble_otto_sfnt(tables: &BTreeMap<[u8; 4], Vec<u8>>) -> Result<Vec<u8>, CffSubsetError> {
    let num_tables = tables.len() as u16;
    let entry_selector = (u16::BITS - 1 - num_tables.leading_zeros()) as u16;
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;

    let dir_size = 12 + usize::from(num_tables) * 16;
    let total_payload: usize = tables.values().map(|v| (v.len() + 3) & !3).sum();
    let mut out = Vec::with_capacity(dir_size + total_payload);

    // SFNT `OTTO` tag
    out.extend_from_slice(b"OTTO");
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let records_start = out.len();
    out.resize(dir_size, 0);

    let mut head_off: Option<usize> = None;
    for (idx, (tag, data)) in tables.iter().enumerate() {
        let offset = out.len();
        let length = data.len();
        if tag == b"head" {
            head_off = Some(offset);
        }
        out.extend_from_slice(data);
        if tag == b"head" && length >= 12 {
            out[offset + 8..offset + 12].copy_from_slice(&0u32.to_be_bytes());
        }
        let pad = (4 - (length & 3)) & 3;
        out.resize(out.len() + pad, 0);

        let checksum = compute_sfnt_checksum(&out[offset..offset + length + pad]);
        let rec = records_start + idx * 16;
        out[rec..rec + 4].copy_from_slice(tag);
        out[rec + 4..rec + 8].copy_from_slice(&checksum.to_be_bytes());
        out[rec + 8..rec + 12].copy_from_slice(&(offset as u32).to_be_bytes());
        out[rec + 12..rec + 16].copy_from_slice(&(length as u32).to_be_bytes());
    }

    if let Some(ho) = head_off {
        let whole = compute_sfnt_checksum(&out);
        let adj = 0xB1B0_AFBAu32.wrapping_sub(whole);
        out[ho + 8..ho + 12].copy_from_slice(&adj.to_be_bytes());
    }
    Ok(out)
}

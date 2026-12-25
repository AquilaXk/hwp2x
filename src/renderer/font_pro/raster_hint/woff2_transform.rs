//! Pure-Rust W3C WOFF 2.0 Header/Directory Parser, Variable-Length Integer Codecs
//! (`UIntBase128` + `255UInt16`), and Transformed `glyf`/`loca` Reconstructor.
//!
//! Implements W3C Web Open Font Format 2.0:
//! - 48-byte big-endian WOFF2 header (`wOF2` = `0x774F4632`), SFNT flavor validation,
//!   and optional TrueType Collection (`ttcf`) directory header parsing.
//! - Complete 63-entry WOFF2 known-tag table (plus sentinel `63` for arbitrary 4-byte tags)
//!   with exact `glyf`/`loca` version-0 transform flag semantics and `hmtx` transform flags.
//! - Strict spec-compliant `UIntBase128` (rejecting leading `0x80` and 32-bit overflow)
//!   and `255UInt16` codecs (both decode and encode).
//! - Complete 7-substream transformed `glyf` & `loca` reconstructor:
//!   `nContour`, `nPoints`, `flag`, `glyph` (all 128 Table 6 triplet classes), `composite`,
//!   `bbox` (`bboxBitmap` + explicit bounding boxes), and `instruction` substreams,
//!   plus optional `OVERLAP_SIMPLE` bitmap (`optionFlags & 0x0001`).
//! - Inverse transformed `glyf` encoder (`encode_transformed_glyf`) and SFNT container
//!   assembler (`assemble_sfnt_from_tables`) with exact table & `head.checkSumAdjustment`
//!   checksum computation.

use std::collections::BTreeMap;

use super::super::woff::{sfnt_search_params, sfnt_table_checksum};

/// WOFF 2.0 magic signature (`"wOF2"` = `0x774F4632`).
pub const WOFF2_SIGNATURE: u32 = 0x774F_4632;
/// Fixed size of the WOFF 2.0 file header in bytes.
pub const WOFF2_HEADER_SIZE: usize = 48;
/// Fixed size of the transformed `glyf` table header in bytes.
pub const TRANSFORMED_GLYF_HEADER_SIZE: usize = 36;
/// SFNT TrueType Collection flavor (`"ttcf"`).
pub const SFNT_FLAVOR_TTCF: u32 = 0x7474_6366;
/// Maximum WOFF2 table entries accepted.
const MAX_WOFF2_TABLES: u16 = 256;

/// Complete 63-entry W3C WOFF 2.0 Known Table Tags table (indices `0..=62`; index `63`
/// indicates an arbitrary 4-byte tag immediately follows the `flags` byte).
pub const WOFF2_KNOWN_TAGS: [[u8; 4]; 63] = [
    *b"cmap", *b"head", *b"hhea", *b"hmtx", *b"maxp", *b"name", *b"OS/2", *b"post", *b"cvt ",
    *b"fpgm", *b"glyf", *b"loca", *b"prep", *b"CFF ", *b"VORG", *b"EBDT", *b"EBLC", *b"gasp",
    *b"hdmx", *b"kern", *b"LTSH", *b"PCLT", *b"VDMX", *b"vhea", *b"vmtx", *b"BASE", *b"GDEF",
    *b"GPOS", *b"GSUB", *b"EBSC", *b"JSTF", *b"MATH", *b"CBDT", *b"CBLC", *b"COLR", *b"CPAL",
    *b"SVG ", *b"sbix", *b"acnt", *b"avar", *b"bdat", *b"bloc", *b"bsln", *b"cvar", *b"fdsc",
    *b"feat", *b"fmtx", *b"fvar", *b"gvar", *b"hsty", *b"just", *b"lcar", *b"mort", *b"morx",
    *b"opbd", *b"prop", *b"trak", *b"Zapf", *b"Silf", *b"Glat", *b"Gloc", *b"Feat", *b"Sill",
];

/// TrueType simple glyph point flag: point is on the curve.
const TT_ON_CURVE_POINT: u8 = 0x01;
/// TrueType simple glyph point flag: x-coordinate delta is 1 byte unsigned.
const TT_X_SHORT_VECTOR: u8 = 0x02;
/// TrueType simple glyph point flag: y-coordinate delta is 1 byte unsigned.
const TT_Y_SHORT_VECTOR: u8 = 0x04;
/// TrueType simple glyph point flag: next byte is repeat count.
const TT_REPEAT_FLAG: u8 = 0x08;
/// TrueType simple glyph point flag: x is same (long) or positive (short).
const TT_X_IS_SAME_OR_POS: u8 = 0x10;
/// TrueType simple glyph point flag: y is same (long) or positive (short).
const TT_Y_IS_SAME_OR_POS: u8 = 0x20;
/// TrueType simple glyph point flag: contours may overlap (`OVERLAP_SIMPLE`).
const TT_OVERLAP_SIMPLE: u8 = 0x40;

/// TrueType composite glyph component flags.
const COMP_ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const COMP_WE_HAVE_A_SCALE: u16 = 0x0008;
const COMP_MORE_COMPONENTS: u16 = 0x0020;
const COMP_WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const COMP_WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const COMP_WE_HAVE_INSTRUCTIONS: u16 = 0x0100;

/// `255UInt16` special code bytes (W3C WOFF 2.0 §5.1).
const CODE_WORD: u8 = 253;
const CODE_ONE_MORE_BYTE_2: u8 = 254;
const CODE_ONE_MORE_BYTE_1: u8 = 255;
const LOWEST_UCODE: u16 = 253;

// ============================================================================
// 1. Error Types
// ============================================================================

/// Errors returned during WOFF 2.0 parsing or transformed `glyf`/`loca` reconstruction.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Woff2Error {
    #[error("truncated WOFF2 input at offset {0}")]
    Truncated(usize),
    #[error("invalid WOFF2 signature 0x{0:08X} (expected 0x774F4632 'wOF2')")]
    InvalidSignature(u32),
    #[error("non-zero reserved field in WOFF2 header ({0})")]
    NonZeroReserved(u16),
    #[error("invalid WOFF2 table count {0}")]
    InvalidTableCount(u16),
    #[error("WOFF2 UIntBase128 leading zero byte (0x80) at offset {0}")]
    InvalidBase128LeadingZero(usize),
    #[error("WOFF2 UIntBase128 exceeds 5 bytes or overflows u32 at offset {0}")]
    Base128Overflow(usize),
    #[error("invalid WOFF2 transform version {version} for table '{tag}'")]
    InvalidTransformVersion { tag: String, version: u8 },
    #[error("transformed 'loca' table must have transformLength == 0 (got {0})")]
    NonZeroLocaTransformLength(u32),
    #[error("invalid transformed glyf version {0} (expected 0)")]
    InvalidGlyfTransformVersion(u16),
    #[error("invalid transformed glyf indexFormat {0} (expected 0 or 1)")]
    InvalidIndexFormat(u16),
    #[error("transformed glyf substreams total {declared} bytes exceed payload {actual} bytes")]
    SubstreamBoundsMismatch { declared: usize, actual: usize },
    #[error("invalid nContour value {0} (expected >= -1)")]
    InvalidContourCount(i16),
    #[error("composite glyph {gid} is missing mandatory explicit bbox bit")]
    MissingCompositeBbox { gid: u16 },
    #[error("empty glyph {gid} cannot have explicit bbox bit set")]
    UnexpectedEmptyGlyphBbox { gid: u16 },
    #[error("substream '{stream}' exhausted unexpectedly while decoding glyph {gid}")]
    SubstreamExhausted { stream: &'static str, gid: u16 },
    #[error("short loca format overflow: glyf offset {0} exceeds 131070 bytes")]
    ShortLocaOverflow(usize),
    #[error("composite glyph {gid} component count exceeds safety limit")]
    TooManyCompositeComponents { gid: u16 },
}

// ============================================================================
// 2. Variable-Length Integer Codecs (`UIntBase128` & `255UInt16`)
// ============================================================================

/// Decode a W3C WOFF 2.0 `UIntBase128` unsigned 32-bit integer, advancing `*cursor`.
///
/// Strictly enforces the WOFF 2.0 specification:
/// - Rejects leading zeros (`0x80` as first byte).
/// - Rejects encodings longer than 5 bytes or overflowing `u32`.
pub fn read_uint_base128(data: &[u8], cursor: &mut usize) -> Result<u32, Woff2Error> {
    let start = *cursor;
    let mut accum = 0u32;
    for i in 0..5 {
        let byte = *data.get(*cursor).ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 1;
        if i == 0 && byte == 0x80 {
            return Err(Woff2Error::InvalidBase128LeadingZero(start));
        }
        if (accum & 0xFE00_0000) != 0 {
            return Err(Woff2Error::Base128Overflow(start));
        }
        accum = (accum << 7) | u32::from(byte & 0x7F);
        if (byte & 0x80) == 0 {
            return Ok(accum);
        }
    }
    Err(Woff2Error::Base128Overflow(start))
}

/// Encode `value` in canonical minimal WOFF 2.0 `UIntBase128` format.
pub fn write_uint_base128(value: u32, out: &mut Vec<u8>) {
    let mut buf = [0u8; 5];
    let mut len = 1usize;
    buf[0] = (value & 0x7F) as u8;
    let mut v = value >> 7;
    while v > 0 {
        buf[len] = ((v & 0x7F) as u8) | 0x80;
        v >>= 7;
        len += 1;
    }
    for &b in buf[..len].iter().rev() {
        out.push(b);
    }
}

/// Decode a W3C WOFF 2.0 `255UInt16` unsigned 16-bit integer, advancing `*cursor`.
pub fn read_255_uint16(data: &[u8], cursor: &mut usize) -> Result<u16, Woff2Error> {
    let code = *data.get(*cursor).ok_or(Woff2Error::Truncated(*cursor))?;
    *cursor += 1;
    match code {
        CODE_WORD => {
            let s = data
                .get(*cursor..*cursor + 2)
                .ok_or(Woff2Error::Truncated(*cursor))?;
            *cursor += 2;
            Ok(u16::from_be_bytes([s[0], s[1]]))
        }
        CODE_ONE_MORE_BYTE_1 => {
            let b = *data.get(*cursor).ok_or(Woff2Error::Truncated(*cursor))?;
            *cursor += 1;
            Ok(u16::from(b) + LOWEST_UCODE)
        }
        CODE_ONE_MORE_BYTE_2 => {
            let b = *data.get(*cursor).ok_or(Woff2Error::Truncated(*cursor))?;
            *cursor += 1;
            Ok(u16::from(b) + LOWEST_UCODE * 2)
        }
        literal => Ok(u16::from(literal)),
    }
}

/// Encode `value` in canonical minimal WOFF 2.0 `255UInt16` format.
pub fn write_255_uint16(value: u16, out: &mut Vec<u8>) {
    if value < LOWEST_UCODE {
        out.push(value as u8);
    } else if value < LOWEST_UCODE + 256 {
        out.push(CODE_ONE_MORE_BYTE_1);
        out.push((value - LOWEST_UCODE) as u8);
    } else if value < LOWEST_UCODE * 2 + 256 {
        out.push(CODE_ONE_MORE_BYTE_2);
        out.push((value - LOWEST_UCODE * 2) as u8);
    } else {
        out.push(CODE_WORD);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

// ============================================================================
// 3. WOFF 2.0 Header & Table Directory Parser / Encoder
// ============================================================================

/// Parsed 48-byte WOFF 2.0 file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Woff2Header {
    pub signature: u32,
    pub flavor: u32,
    pub length: u32,
    pub num_tables: u16,
    pub reserved: u16,
    pub total_sfnt_size: u32,
    pub total_compressed_size: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub meta_offset: u32,
    pub meta_length: u32,
    pub meta_orig_length: u32,
    pub priv_offset: u32,
    pub priv_length: u32,
}

impl Woff2Header {
    /// Returns `true` if this WOFF2 container encodes a TrueType Collection (`ttcf`).
    #[inline]
    pub const fn is_collection(&self) -> bool {
        self.flavor == SFNT_FLAVOR_TTCF
    }
}

/// Parsed WOFF 2.0 table directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Woff2TableEntry {
    pub tag: [u8; 4],
    pub flags: u8,
    pub known_tag_index: u8,
    pub transform_version: u8,
    pub is_transformed: bool,
    pub orig_length: u32,
    pub transform_length: Option<u32>,
}

impl Woff2TableEntry {
    /// Byte length of this table inside the decompressed WOFF2 table data stream.
    #[inline]
    pub const fn stream_length(&self) -> u32 {
        match self.transform_length {
            Some(tlen) => tlen,
            None => self.orig_length,
        }
    }
}

/// Single font entry inside a WOFF 2.0 Collection (`ttcf`) directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Woff2CollectionFontEntry {
    pub flavor: u32,
    pub table_indices: Vec<u16>,
}

/// Optional WOFF 2.0 Collection directory present when `header.flavor == b"ttcf"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Woff2CollectionDirectory {
    pub version: u32,
    pub fonts: Vec<Woff2CollectionFontEntry>,
}

/// Parsed WOFF 2.0 header, table directory, optional collection directory, and compressed payload offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Woff2Directory {
    pub header: Woff2Header,
    pub tables: Vec<Woff2TableEntry>,
    pub collection: Option<Woff2CollectionDirectory>,
    /// Byte offset inside the WOFF2 file where the Brotli-compressed table data stream begins.
    pub compressed_data_offset: usize,
}

impl Woff2Directory {
    /// Find a table directory entry by its 4-byte OpenType tag.
    pub fn find_table(&self, tag: &[u8; 4]) -> Option<&Woff2TableEntry> {
        self.tables.iter().find(|e| &e.tag == tag)
    }

    /// Total uncompressed stream size expected after decompressing the WOFF2 payload.
    pub fn expected_uncompressed_stream_size(&self) -> u64 {
        self.tables
            .iter()
            .map(|t| u64::from(t.stream_length()))
            .sum()
    }
}

/// Look up the 0..=62 known-tag index for an OpenType 4-byte tag, or `None` if arbitrary (`63`).
pub fn lookup_known_tag_index(tag: &[u8; 4]) -> Option<u8> {
    WOFF2_KNOWN_TAGS
        .iter()
        .position(|t| t == tag)
        .map(|i| i as u8)
}

/// Parse and validate the 48-byte WOFF 2.0 file header.
pub fn parse_woff2_header(data: &[u8]) -> Result<Woff2Header, Woff2Error> {
    if data.len() < WOFF2_HEADER_SIZE {
        return Err(Woff2Error::Truncated(data.len()));
    }
    let signature = read_u32_be(data, 0)?;
    if signature != WOFF2_SIGNATURE {
        return Err(Woff2Error::InvalidSignature(signature));
    }
    let flavor = read_u32_be(data, 4)?;
    let length = read_u32_be(data, 8)?;
    let num_tables = read_u16_be(data, 12)?;
    if num_tables == 0 || num_tables > MAX_WOFF2_TABLES {
        return Err(Woff2Error::InvalidTableCount(num_tables));
    }
    let reserved = read_u16_be(data, 14)?;
    if reserved != 0 {
        return Err(Woff2Error::NonZeroReserved(reserved));
    }
    let total_sfnt_size = read_u32_be(data, 16)?;
    let total_compressed_size = read_u32_be(data, 20)?;
    let major_version = read_u16_be(data, 24)?;
    let minor_version = read_u16_be(data, 26)?;
    let meta_offset = read_u32_be(data, 28)?;
    let meta_length = read_u32_be(data, 32)?;
    let meta_orig_length = read_u32_be(data, 36)?;
    let priv_offset = read_u32_be(data, 40)?;
    let priv_length = read_u32_be(data, 44)?;

    Ok(Woff2Header {
        signature,
        flavor,
        length,
        num_tables,
        reserved,
        total_sfnt_size,
        total_compressed_size,
        major_version,
        minor_version,
        meta_offset,
        meta_length,
        meta_orig_length,
        priv_offset,
        priv_length,
    })
}

/// Parse a complete WOFF 2.0 header, 64-known-tag table directory, and optional collection directory.
pub fn parse_woff2_directory(data: &[u8]) -> Result<Woff2Directory, Woff2Error> {
    let header = parse_woff2_header(data)?;
    let mut cursor = WOFF2_HEADER_SIZE;
    let mut tables = Vec::with_capacity(usize::from(header.num_tables));

    for _ in 0..header.num_tables {
        let flags = *data.get(cursor).ok_or(Woff2Error::Truncated(cursor))?;
        cursor += 1;
        let known_idx = flags & 0x3F;
        let transform_version = (flags >> 6) & 0x03;

        let tag = if known_idx == 63 {
            let s = data
                .get(cursor..cursor + 4)
                .ok_or(Woff2Error::Truncated(cursor))?;
            cursor += 4;
            [s[0], s[1], s[2], s[3]]
        } else {
            WOFF2_KNOWN_TAGS[usize::from(known_idx)]
        };

        let is_glyf_or_loca = tag == *b"glyf" || tag == *b"loca";
        let is_hmtx = tag == *b"hmtx";

        let is_transformed = if is_glyf_or_loca {
            match transform_version {
                0 => true,
                3 => false,
                other => {
                    return Err(Woff2Error::InvalidTransformVersion {
                        tag: String::from_utf8_lossy(&tag).into_owned(),
                        version: other,
                    });
                }
            }
        } else if is_hmtx {
            match transform_version {
                0 => false,
                1 => true,
                other => {
                    return Err(Woff2Error::InvalidTransformVersion {
                        tag: String::from_utf8_lossy(&tag).into_owned(),
                        version: other,
                    });
                }
            }
        } else {
            transform_version != 0
        };

        let orig_length = read_uint_base128(data, &mut cursor)?;
        let transform_length = if is_transformed {
            let tlen = read_uint_base128(data, &mut cursor)?;
            if tag == *b"loca" && tlen != 0 {
                return Err(Woff2Error::NonZeroLocaTransformLength(tlen));
            }
            Some(tlen)
        } else {
            None
        };

        tables.push(Woff2TableEntry {
            tag,
            flags,
            known_tag_index: known_idx,
            transform_version,
            is_transformed,
            orig_length,
            transform_length,
        });
    }

    let collection = if header.is_collection() {
        let version = read_u32_be(data, cursor)?;
        cursor += 4;
        let num_fonts = read_255_uint16(data, &mut cursor)?;
        let mut fonts = Vec::with_capacity(usize::from(num_fonts));
        for _ in 0..num_fonts {
            let font_table_count = read_255_uint16(data, &mut cursor)?;
            let flavor = read_u32_be(data, cursor)?;
            cursor += 4;
            let mut table_indices = Vec::with_capacity(usize::from(font_table_count));
            for _ in 0..font_table_count {
                table_indices.push(read_255_uint16(data, &mut cursor)?);
            }
            fonts.push(Woff2CollectionFontEntry {
                flavor,
                table_indices,
            });
        }
        Some(Woff2CollectionDirectory { version, fonts })
    } else {
        None
    };

    Ok(Woff2Directory {
        header,
        tables,
        collection,
        compressed_data_offset: cursor,
    })
}

/// Encode a WOFF 2.0 header and table directory followed by an arbitrary payload slice.
pub fn encode_woff2_header_and_directory(
    flavor: u32,
    total_sfnt_size: u32,
    entries: &[Woff2TableEntry],
    compressed_payload: &[u8],
) -> Vec<u8> {
    let mut dir_bytes = Vec::new();
    for entry in entries {
        let known_idx = lookup_known_tag_index(&entry.tag).unwrap_or(63);
        let flags = (entry.transform_version << 6) | (known_idx & 0x3F);
        dir_bytes.push(flags);
        if known_idx == 63 {
            dir_bytes.extend_from_slice(&entry.tag);
        }
        write_uint_base128(entry.orig_length, &mut dir_bytes);
        if entry.is_transformed {
            write_uint_base128(entry.transform_length.unwrap_or(0), &mut dir_bytes);
        }
    }

    let total_len = (WOFF2_HEADER_SIZE + dir_bytes.len() + compressed_payload.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&WOFF2_SIGNATURE.to_be_bytes());
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&total_len.to_be_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&total_sfnt_size.to_be_bytes());
    out.extend_from_slice(&(compressed_payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    out.extend_from_slice(&0u16.to_be_bytes()); // minorVersion
    out.extend_from_slice(&0u32.to_be_bytes()); // metaOffset
    out.extend_from_slice(&0u32.to_be_bytes()); // metaLength
    out.extend_from_slice(&0u32.to_be_bytes()); // metaOrigLength
    out.extend_from_slice(&0u32.to_be_bytes()); // privOffset
    out.extend_from_slice(&0u32.to_be_bytes()); // privLength
    out.extend_from_slice(&dir_bytes);
    out.extend_from_slice(compressed_payload);
    out
}

// ============================================================================
// 4. WOFF 2.0 Table 6 Triplet Coordinate Codec (All 128 Classes)
// ============================================================================

/// Decode one WOFF 2.0 glyph coordinate triplet `(dx, dy, on_curve)` from `flag` and
/// `glyph_stream`, advancing `*cursor` by the exact number of coordinate bytes (`1..=4`).
///
/// Implements all 128 classes of W3C WOFF 2.0 Table 6 with `on_curve = (flag & 0x80) == 0`.
pub fn decode_triplet(
    flag: u8,
    glyph_stream: &[u8],
    cursor: &mut usize,
) -> Result<(i16, i16, bool), Woff2Error> {
    let on_curve = (flag & 0x80) == 0;
    let code = flag & 0x7F;

    let (dx, dy): (i32, i32) = if code < 10 {
        let b0 = *glyph_stream
            .get(*cursor)
            .ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 1;
        let mag = (i32::from(code >> 1) << 8) + i32::from(b0);
        let y = if (code & 1) != 0 { mag } else { -mag };
        (0, y)
    } else if code < 20 {
        let b0 = *glyph_stream
            .get(*cursor)
            .ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 1;
        let mag = (i32::from((code - 10) >> 1) << 8) + i32::from(b0);
        let x = if (code & 1) != 0 { mag } else { -mag };
        (x, 0)
    } else if code < 84 {
        let b0 = *glyph_stream
            .get(*cursor)
            .ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 1;
        let c = code - 20;
        let x_base = 1 + i32::from(c >> 4) * 16;
        let y_base = 1 + i32::from((c >> 2) & 0x03) * 16;
        let dx_mag = x_base + i32::from(b0 >> 4);
        let dy_mag = y_base + i32::from(b0 & 0x0F);
        let x = if (c & 1) != 0 { dx_mag } else { -dx_mag };
        let y = if (c & 2) != 0 { dy_mag } else { -dy_mag };
        (x, y)
    } else if code < 120 {
        let s = glyph_stream
            .get(*cursor..*cursor + 2)
            .ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 2;
        let c = code - 84;
        let quad = c / 4;
        let x_base = 1 + i32::from(quad / 3) * 256;
        let y_base = 1 + i32::from(quad % 3) * 256;
        let dx_mag = x_base + i32::from(s[0]);
        let dy_mag = y_base + i32::from(s[1]);
        let x = if (c & 1) != 0 { dx_mag } else { -dx_mag };
        let y = if (c & 2) != 0 { dy_mag } else { -dy_mag };
        (x, y)
    } else if code < 124 {
        let s = glyph_stream
            .get(*cursor..*cursor + 3)
            .ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 3;
        let c = code - 120;
        let dx_mag = (i32::from(s[0]) << 4) | (i32::from(s[1]) >> 4);
        let dy_mag = ((i32::from(s[1]) & 0x0F) << 8) | i32::from(s[2]);
        let x = if (c & 1) != 0 { dx_mag } else { -dx_mag };
        let y = if (c & 2) != 0 { dy_mag } else { -dy_mag };
        (x, y)
    } else {
        let s = glyph_stream
            .get(*cursor..*cursor + 4)
            .ok_or(Woff2Error::Truncated(*cursor))?;
        *cursor += 4;
        let c = code - 124;
        let dx_mag = (i32::from(s[0]) << 8) | i32::from(s[1]);
        let dy_mag = (i32::from(s[2]) << 8) | i32::from(s[3]);
        let x = if (c & 1) != 0 { dx_mag } else { -dx_mag };
        let y = if (c & 2) != 0 { dy_mag } else { -dy_mag };
        (x, y)
    };

    Ok((dx as i16, dy as i16, on_curve))
}

/// Encode a single `(dx, dy, on_curve)` glyph delta into its most compact WOFF 2.0 Table 6
/// `flag` byte and `glyph` substream payload (`1..=4` bytes).
pub fn encode_triplet(
    dx: i16,
    dy: i16,
    on_curve: bool,
    flag_out: &mut Vec<u8>,
    glyph_out: &mut Vec<u8>,
) {
    let off_bit: u8 = if on_curve { 0x00 } else { 0x80 };
    let dx_i = i32::from(dx);
    let dy_i = i32::from(dy);
    let ax = dx_i.abs();
    let ay = dy_i.abs();
    let x_pos: u8 = u8::from(dx_i >= 0);
    let y_pos: u8 = u8::from(dy_i >= 0);

    if dx_i == 0 && ay < 1280 {
        let hi = (ay >> 8) as u8;
        let lo = (ay & 0xFF) as u8;
        let code = (hi << 1) | y_pos;
        flag_out.push(off_bit | code);
        glyph_out.push(lo);
    } else if dy_i == 0 && ax < 1280 {
        let hi = (ax >> 8) as u8;
        let lo = (ax & 0xFF) as u8;
        let code = 10 + ((hi << 1) | x_pos);
        flag_out.push(off_bit | code);
        glyph_out.push(lo);
    } else if (1..=64).contains(&ax) && (1..=64).contains(&ay) {
        let xb = ((ax - 1) >> 4) as u8;
        let xl = ((ax - 1) & 0x0F) as u8;
        let yb = ((ay - 1) >> 4) as u8;
        let yl = ((ay - 1) & 0x0F) as u8;
        let c = (xb << 4) | (yb << 2) | (y_pos << 1) | x_pos;
        flag_out.push(off_bit | (20 + c));
        glyph_out.push((xl << 4) | yl);
    } else if (1..=768).contains(&ax) && (1..=768).contains(&ay) {
        let xb = ((ax - 1) / 256) as u8;
        let xl = ((ax - 1) % 256) as u8;
        let yb = ((ay - 1) / 256) as u8;
        let yl = ((ay - 1) % 256) as u8;
        let quad = xb * 3 + yb;
        let c = (quad << 2) | (y_pos << 1) | x_pos;
        flag_out.push(off_bit | (84 + c));
        glyph_out.push(xl);
        glyph_out.push(yl);
    } else if ax < 4096 && ay < 4096 {
        let c = (y_pos << 1) | x_pos;
        flag_out.push(off_bit | (120 + c));
        glyph_out.push((ax >> 4) as u8);
        glyph_out.push((((ax & 0x0F) << 4) | (ay >> 8)) as u8);
        glyph_out.push((ay & 0xFF) as u8);
    } else {
        let c = (y_pos << 1) | x_pos;
        flag_out.push(off_bit | (124 + c));
        glyph_out.push(((ax >> 8) & 0xFF) as u8);
        glyph_out.push((ax & 0xFF) as u8);
        glyph_out.push(((ay >> 8) & 0xFF) as u8);
        glyph_out.push((ay & 0xFF) as u8);
    }
}

// ============================================================================
// 5. Transformed `glyf` & `loca` Reconstructor (W3C WOFF 2.0 §5.1)
// ============================================================================

/// Parsed 36-byte header of a WOFF 2.0 transformed `glyf` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformedGlyfHeader {
    pub version: u16,
    pub option_flags: u16,
    pub num_glyphs: u16,
    pub index_format: u16,
    pub n_contour_stream_size: u32,
    pub n_points_stream_size: u32,
    pub flag_stream_size: u32,
    pub glyph_stream_size: u32,
    pub composite_stream_size: u32,
    pub bbox_stream_size: u32,
    pub instruction_stream_size: u32,
}

impl TransformedGlyfHeader {
    /// Returns `true` if the optional `overlapSimpleBitmap` follows the 7 substreams.
    #[inline]
    pub const fn has_overlap_simple_bitmap(&self) -> bool {
        (self.option_flags & 0x0001) != 0
    }
}

/// Decoded TrueType composite glyph component record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositeComponent {
    pub flags: u16,
    pub glyph_index: u16,
    pub arg1: i16,
    pub arg2: i16,
    /// Optional affine matrix entries in `F2DOT14`: `[]`, `[scale]`, `[sx, sy]`, or `[a, b, c, d]`.
    pub transform_len: u8,
    pub transform_raw: [i16; 4],
}

/// Classification of a reconstructed glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconstructedGlyphKind {
    Empty,
    Simple {
        contour_count: u16,
        point_count: usize,
        instruction_len: u16,
        overlap_simple: bool,
    },
    Composite {
        component_count: usize,
        instruction_len: u16,
    },
}

/// Per-glyph metadata collected during WOFF2 `glyf`/`loca` reconstruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconstructedGlyphInfo {
    pub glyph_id: u16,
    pub kind: ReconstructedGlyphKind,
    pub bbox: [i16; 4],
    pub glyf_offset: u32,
    pub glyf_length: u32,
}

/// Output of reconstructing standard SFNT `glyf` and `loca` tables from a WOFF2 transformed `glyf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconstructedGlyfLoca {
    pub glyf: Vec<u8>,
    pub loca: Vec<u8>,
    pub num_glyphs: u16,
    pub index_format: u16,
    pub glyphs: Vec<ReconstructedGlyphInfo>,
    pub simple_glyph_count: usize,
    pub composite_glyph_count: usize,
    pub empty_glyph_count: usize,
}

impl ReconstructedGlyfLoca {
    /// Extract the reconstructed SFNT `glyf` record slice for `gid` using the reconstructed `loca` table.
    pub fn glyph_slice(&self, gid: u16) -> Option<&[u8]> {
        if gid >= self.num_glyphs {
            return None;
        }
        let idx = usize::from(gid);
        let (start, end) = if self.index_format == 0 {
            let s = usize::from(u16::from_be_bytes([
                *self.loca.get(idx * 2)?,
                *self.loca.get(idx * 2 + 1)?,
            ])) * 2;
            let e = usize::from(u16::from_be_bytes([
                *self.loca.get((idx + 1) * 2)?,
                *self.loca.get((idx + 1) * 2 + 1)?,
            ])) * 2;
            (s, e)
        } else {
            let s = u32::from_be_bytes([
                *self.loca.get(idx * 4)?,
                *self.loca.get(idx * 4 + 1)?,
                *self.loca.get(idx * 4 + 2)?,
                *self.loca.get(idx * 4 + 3)?,
            ]) as usize;
            let e = u32::from_be_bytes([
                *self.loca.get((idx + 1) * 4)?,
                *self.loca.get((idx + 1) * 4 + 1)?,
                *self.loca.get((idx + 1) * 4 + 2)?,
                *self.loca.get((idx + 1) * 4 + 3)?,
            ]) as usize;
            (s, e)
        };
        if end < start || end > self.glyf.len() {
            return None;
        }
        Some(&self.glyf[start..end])
    }
}

/// Parse and validate the 36-byte transformed `glyf` header.
pub fn parse_transformed_glyf_header(data: &[u8]) -> Result<TransformedGlyfHeader, Woff2Error> {
    if data.len() < TRANSFORMED_GLYF_HEADER_SIZE {
        return Err(Woff2Error::Truncated(data.len()));
    }
    let version = read_u16_be(data, 0)?;
    if version != 0 {
        return Err(Woff2Error::InvalidGlyfTransformVersion(version));
    }
    let option_flags = read_u16_be(data, 2)?;
    let num_glyphs = read_u16_be(data, 4)?;
    let index_format = read_u16_be(data, 6)?;
    if index_format > 1 {
        return Err(Woff2Error::InvalidIndexFormat(index_format));
    }
    let n_contour_stream_size = read_u32_be(data, 8)?;
    let n_points_stream_size = read_u32_be(data, 12)?;
    let flag_stream_size = read_u32_be(data, 16)?;
    let glyph_stream_size = read_u32_be(data, 20)?;
    let composite_stream_size = read_u32_be(data, 24)?;
    let bbox_stream_size = read_u32_be(data, 28)?;
    let instruction_stream_size = read_u32_be(data, 32)?;

    Ok(TransformedGlyfHeader {
        version,
        option_flags,
        num_glyphs,
        index_format,
        n_contour_stream_size,
        n_points_stream_size,
        flag_stream_size,
        glyph_stream_size,
        composite_stream_size,
        bbox_stream_size,
        instruction_stream_size,
    })
}

/// Reconstruct standard SFNT `glyf` and `loca` tables from a decompressed WOFF 2.0
/// transformed `glyf` payload (36-byte header + 7 substreams + optional overlap bitmap).
pub fn reconstruct_woff2_glyf_loca(data: &[u8]) -> Result<ReconstructedGlyfLoca, Woff2Error> {
    let hdr = parse_transformed_glyf_header(data)?;

    let mut off = TRANSFORMED_GLYF_HEADER_SIZE;
    let take_sub = |base: &mut usize, len_u32: u32| -> Result<&[u8], Woff2Error> {
        let len = len_u32 as usize;
        let end = base
            .checked_add(len)
            .ok_or(Woff2Error::SubstreamBoundsMismatch {
                declared: usize::MAX,
                actual: data.len(),
            })?;
        if end > data.len() {
            return Err(Woff2Error::SubstreamBoundsMismatch {
                declared: end,
                actual: data.len(),
            });
        }
        let s = &data[*base..end];
        *base = end;
        Ok(s)
    };

    let n_contour_stream = take_sub(&mut off, hdr.n_contour_stream_size)?;
    let n_points_stream = take_sub(&mut off, hdr.n_points_stream_size)?;
    let flag_stream = take_sub(&mut off, hdr.flag_stream_size)?;
    let glyph_stream = take_sub(&mut off, hdr.glyph_stream_size)?;
    let composite_stream = take_sub(&mut off, hdr.composite_stream_size)?;
    let bbox_stream = take_sub(&mut off, hdr.bbox_stream_size)?;
    let instruction_stream = take_sub(&mut off, hdr.instruction_stream_size)?;

    let overlap_bitmap_len = usize::from(hdr.num_glyphs).div_ceil(8);
    let overlap_bitmap: Option<&[u8]> = if hdr.has_overlap_simple_bitmap() {
        let end = off
            .checked_add(overlap_bitmap_len)
            .ok_or(Woff2Error::Truncated(data.len()))?;
        let slice = data.get(off..end).ok_or(Woff2Error::Truncated(end))?;
        Some(slice)
    } else {
        None
    };

    let bbox_bitmap_len = (usize::from(hdr.num_glyphs).div_ceil(32)) * 4;
    if bbox_bitmap_len > bbox_stream.len() {
        return Err(Woff2Error::SubstreamExhausted {
            stream: "bboxBitmap",
            gid: 0,
        });
    }
    let bbox_bitmap = &bbox_stream[..bbox_bitmap_len];
    let mut bbox_cursor = bbox_bitmap_len;

    let mut nc_cursor = 0usize;
    let mut np_cursor = 0usize;
    let mut fl_cursor = 0usize;
    let mut gl_cursor = 0usize;
    let mut cp_cursor = 0usize;
    let mut in_cursor = 0usize;

    let mut glyf_out = Vec::new();
    let mut loca_offsets: Vec<usize> = Vec::with_capacity(usize::from(hdr.num_glyphs) + 1);
    let mut glyph_infos = Vec::with_capacity(usize::from(hdr.num_glyphs));
    let mut simple_count = 0usize;
    let mut composite_count = 0usize;
    let mut empty_count = 0usize;

    for gid in 0..hdr.num_glyphs {
        loca_offsets.push(glyf_out.len());

        let nc_bytes = n_contour_stream.get(nc_cursor..nc_cursor + 2).ok_or(
            Woff2Error::SubstreamExhausted {
                stream: "nContour",
                gid,
            },
        )?;
        nc_cursor += 2;
        let n_contour = i16::from_be_bytes([nc_bytes[0], nc_bytes[1]]);
        if n_contour < -1 {
            return Err(Woff2Error::InvalidContourCount(n_contour));
        }

        let has_bbox = bitmap_bit_msb(bbox_bitmap, usize::from(gid));
        let glyph_start = glyf_out.len();

        if n_contour == 0 {
            if has_bbox {
                return Err(Woff2Error::UnexpectedEmptyGlyphBbox { gid });
            }
            empty_count += 1;
            glyph_infos.push(ReconstructedGlyphInfo {
                glyph_id: gid,
                kind: ReconstructedGlyphKind::Empty,
                bbox: [0, 0, 0, 0],
                glyf_offset: glyph_start as u32,
                glyf_length: 0,
            });
            continue;
        }

        if n_contour > 0 {
            // Simple glyph reconstruction
            let contour_count = n_contour as u16;
            let mut contour_lengths = Vec::with_capacity(usize::from(contour_count));
            let mut total_points = 0usize;
            for _ in 0..contour_count {
                let n_pts = read_255_uint16(n_points_stream, &mut np_cursor).map_err(|_| {
                    Woff2Error::SubstreamExhausted {
                        stream: "nPoints",
                        gid,
                    }
                })?;
                contour_lengths.push(n_pts);
                total_points += usize::from(n_pts);
            }

            let mut points_x = Vec::with_capacity(total_points);
            let mut points_y = Vec::with_capacity(total_points);
            let mut points_on_curve = Vec::with_capacity(total_points);
            let mut cur_x: i32 = 0;
            let mut cur_y: i32 = 0;
            let mut min_x = i16::MAX;
            let mut min_y = i16::MAX;
            let mut max_x = i16::MIN;
            let mut max_y = i16::MIN;

            for _ in 0..total_points {
                let flag = *flag_stream
                    .get(fl_cursor)
                    .ok_or(Woff2Error::SubstreamExhausted {
                        stream: "flag",
                        gid,
                    })?;
                fl_cursor += 1;
                let (dx, dy, on_curve) = decode_triplet(flag, glyph_stream, &mut gl_cursor)
                    .map_err(|_| Woff2Error::SubstreamExhausted {
                        stream: "glyph",
                        gid,
                    })?;
                cur_x += i32::from(dx);
                cur_y += i32::from(dy);
                let x16 = cur_x as i16;
                let y16 = cur_y as i16;
                if x16 < min_x {
                    min_x = x16;
                }
                if y16 < min_y {
                    min_y = y16;
                }
                if x16 > max_x {
                    max_x = x16;
                }
                if y16 > max_y {
                    max_y = y16;
                }
                points_x.push(x16);
                points_y.push(y16);
                points_on_curve.push(on_curve);
            }

            let bbox = if has_bbox {
                read_bbox_be(bbox_stream, &mut bbox_cursor, gid)?
            } else if total_points > 0 {
                [min_x, min_y, max_x, max_y]
            } else {
                [0, 0, 0, 0]
            };

            let instr_len = read_255_uint16(glyph_stream, &mut gl_cursor).map_err(|_| {
                Woff2Error::SubstreamExhausted {
                    stream: "glyph(instrLen)",
                    gid,
                }
            })?;
            let instr_end = in_cursor + usize::from(instr_len);
            let instructions = instruction_stream.get(in_cursor..instr_end).ok_or(
                Woff2Error::SubstreamExhausted {
                    stream: "instruction",
                    gid,
                },
            )?;
            in_cursor = instr_end;

            let overlap_simple = overlap_bitmap
                .map(|bm| bitmap_bit_msb(bm, usize::from(gid)))
                .unwrap_or(false);

            write_sfnt_simple_glyph(
                contour_count,
                bbox,
                &contour_lengths,
                instructions,
                &points_x,
                &points_y,
                &points_on_curve,
                overlap_simple,
                &mut glyf_out,
            );
            pad_to_4_bytes(&mut glyf_out);

            simple_count += 1;
            let glyph_len = (glyf_out.len() - glyph_start) as u32;
            glyph_infos.push(ReconstructedGlyphInfo {
                glyph_id: gid,
                kind: ReconstructedGlyphKind::Simple {
                    contour_count,
                    point_count: total_points,
                    instruction_len: instr_len,
                    overlap_simple,
                },
                bbox,
                glyf_offset: glyph_start as u32,
                glyf_length: glyph_len,
            });
        } else {
            // Composite glyph reconstruction (`n_contour == -1`).
            if !has_bbox {
                return Err(Woff2Error::MissingCompositeBbox { gid });
            }
            let bbox = read_bbox_be(bbox_stream, &mut bbox_cursor, gid)?;

            let comp_start = cp_cursor;
            let mut have_instructions = false;
            let mut component_count = 0usize;

            loop {
                component_count += 1;
                if component_count > 1024 {
                    return Err(Woff2Error::TooManyCompositeComponents { gid });
                }
                let hdr_bytes = composite_stream.get(cp_cursor..cp_cursor + 4).ok_or(
                    Woff2Error::SubstreamExhausted {
                        stream: "composite",
                        gid,
                    },
                )?;
                let flags = u16::from_be_bytes([hdr_bytes[0], hdr_bytes[1]]);
                cp_cursor += 4;

                let arg_bytes = if (flags & COMP_ARG_1_AND_2_ARE_WORDS) != 0 {
                    4usize
                } else {
                    2usize
                };
                let matrix_bytes = if (flags & COMP_WE_HAVE_A_SCALE) != 0 {
                    2usize
                } else if (flags & COMP_WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                    4usize
                } else if (flags & COMP_WE_HAVE_A_TWO_BY_TWO) != 0 {
                    8usize
                } else {
                    0usize
                };

                let skip = arg_bytes + matrix_bytes;
                if cp_cursor + skip > composite_stream.len() {
                    return Err(Woff2Error::SubstreamExhausted {
                        stream: "composite",
                        gid,
                    });
                }
                cp_cursor += skip;

                if (flags & COMP_WE_HAVE_INSTRUCTIONS) != 0 {
                    have_instructions = true;
                }
                if (flags & COMP_MORE_COMPONENTS) == 0 {
                    break;
                }
            }

            let raw_components = &composite_stream[comp_start..cp_cursor];
            let (instr_len, instructions) = if have_instructions {
                let len = read_255_uint16(glyph_stream, &mut gl_cursor).map_err(|_| {
                    Woff2Error::SubstreamExhausted {
                        stream: "glyph(compositeInstrLen)",
                        gid,
                    }
                })?;
                let end = in_cursor + usize::from(len);
                let slice = instruction_stream.get(in_cursor..end).ok_or(
                    Woff2Error::SubstreamExhausted {
                        stream: "instruction",
                        gid,
                    },
                )?;
                in_cursor = end;
                (len, slice)
            } else {
                (0u16, &[][..])
            };

            // Emit canonical SFNT composite glyph record.
            glyf_out.extend_from_slice(&(-1i16).to_be_bytes());
            for &coord in &bbox {
                glyf_out.extend_from_slice(&coord.to_be_bytes());
            }
            glyf_out.extend_from_slice(raw_components);
            if have_instructions {
                glyf_out.extend_from_slice(&instr_len.to_be_bytes());
                glyf_out.extend_from_slice(instructions);
            }
            pad_to_4_bytes(&mut glyf_out);

            composite_count += 1;
            let glyph_len = (glyf_out.len() - glyph_start) as u32;
            glyph_infos.push(ReconstructedGlyphInfo {
                glyph_id: gid,
                kind: ReconstructedGlyphKind::Composite {
                    component_count,
                    instruction_len: instr_len,
                },
                bbox,
                glyf_offset: glyph_start as u32,
                glyf_length: glyph_len,
            });
        }
    }
    loca_offsets.push(glyf_out.len());

    // Build standard SFNT `loca` table (`index_format == 0` -> u16 / 2, `1` -> u32).
    let mut loca_out =
        Vec::with_capacity(loca_offsets.len() * if hdr.index_format == 0 { 2 } else { 4 });
    if hdr.index_format == 0 {
        for &offset in &loca_offsets {
            if offset > 0x1_FFFE {
                return Err(Woff2Error::ShortLocaOverflow(offset));
            }
            loca_out.extend_from_slice(&((offset / 2) as u16).to_be_bytes());
        }
    } else {
        for &offset in &loca_offsets {
            loca_out.extend_from_slice(&(offset as u32).to_be_bytes());
        }
    }

    Ok(ReconstructedGlyfLoca {
        glyf: glyf_out,
        loca: loca_out,
        num_glyphs: hdr.num_glyphs,
        index_format: hdr.index_format,
        glyphs: glyph_infos,
        simple_glyph_count: simple_count,
        composite_glyph_count: composite_count,
        empty_glyph_count: empty_count,
    })
}

/// Write a canonical TrueType simple glyph record with compact short-vector/repeat-flag encoding.
#[allow(clippy::too_many_arguments)]
fn write_sfnt_simple_glyph(
    contour_count: u16,
    bbox: [i16; 4],
    contour_lengths: &[u16],
    instructions: &[u8],
    xs: &[i16],
    ys: &[i16],
    on_curve: &[bool],
    overlap_simple: bool,
    out: &mut Vec<u8>,
) {
    // 10-byte glyph header
    out.extend_from_slice(&(contour_count as i16).to_be_bytes());
    for &c in &bbox {
        out.extend_from_slice(&c.to_be_bytes());
    }

    // endPtsOfContours
    let mut running_end = 0u16;
    for &len in contour_lengths {
        running_end = running_end.wrapping_add(len);
        let ep = running_end.wrapping_sub(1);
        out.extend_from_slice(&ep.to_be_bytes());
    }

    // Instructions
    out.extend_from_slice(&(instructions.len() as u16).to_be_bytes());
    out.extend_from_slice(instructions);

    let n = xs.len();
    let mut raw_flags = Vec::with_capacity(n);
    let mut x_bytes = Vec::with_capacity(n * 2);
    let mut y_bytes = Vec::with_capacity(n * 2);

    let mut prev_x: i32 = 0;
    let mut prev_y: i32 = 0;
    for i in 0..n {
        let mut f = if on_curve[i] { TT_ON_CURVE_POINT } else { 0 };
        if i == 0 && overlap_simple {
            f |= TT_OVERLAP_SIMPLE;
        }

        let dx = i32::from(xs[i]) - prev_x;
        let dy = i32::from(ys[i]) - prev_y;
        prev_x = i32::from(xs[i]);
        prev_y = i32::from(ys[i]);

        if dx == 0 {
            f |= TT_X_IS_SAME_OR_POS;
        } else if (-255..=255).contains(&dx) {
            f |= TT_X_SHORT_VECTOR;
            if dx > 0 {
                f |= TT_X_IS_SAME_OR_POS;
                x_bytes.push(dx as u8);
            } else {
                x_bytes.push((-dx) as u8);
            }
        } else {
            x_bytes.extend_from_slice(&(dx as i16).to_be_bytes());
        }

        if dy == 0 {
            f |= TT_Y_IS_SAME_OR_POS;
        } else if (-255..=255).contains(&dy) {
            f |= TT_Y_SHORT_VECTOR;
            if dy > 0 {
                f |= TT_Y_IS_SAME_OR_POS;
                y_bytes.push(dy as u8);
            } else {
                y_bytes.push((-dy) as u8);
            }
        } else {
            y_bytes.extend_from_slice(&(dy as i16).to_be_bytes());
        }

        raw_flags.push(f);
    }

    // Compress repeated consecutive flags with TT_REPEAT_FLAG.
    let mut i = 0usize;
    while i < raw_flags.len() {
        let fl = raw_flags[i];
        let mut run = 1usize;
        while i + run < raw_flags.len() && run < 256 && raw_flags[i + run] == fl {
            run += 1;
        }
        if run >= 3 {
            out.push(fl | TT_REPEAT_FLAG);
            out.push((run - 1) as u8);
        } else {
            for _ in 0..run {
                out.push(fl);
            }
        }
        i += run;
    }

    out.extend_from_slice(&x_bytes);
    out.extend_from_slice(&y_bytes);
}

// ============================================================================
// 6. Inverse WOFF 2.0 Transformed `glyf` Encoder & SFNT Assembler
// ============================================================================

/// Simple glyph input definition for [`encode_transformed_glyf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleGlyphInput {
    /// Contours as vectors of `(x, y, on_curve)` integer font-unit points.
    pub contours: Vec<Vec<(i16, i16, bool)>>,
    pub instructions: Vec<u8>,
    /// Optional explicit bounding box override; when `None`, computed implicitly by decoder.
    pub explicit_bbox: Option<[i16; 4]>,
    pub overlap_simple: bool,
}

/// Composite glyph input definition for [`encode_transformed_glyf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositeGlyphInput {
    pub bbox: [i16; 4],
    pub components: Vec<CompositeComponent>,
    pub instructions: Vec<u8>,
}

/// Single glyph input for [`encode_transformed_glyf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlyphTransformInput {
    Empty,
    Simple(SimpleGlyphInput),
    Composite(CompositeGlyphInput),
}

/// Encode a sequence of glyph definitions into a W3C WOFF 2.0 transformed `glyf` payload
/// (36-byte header + all 7 substreams + optional overlap bitmap).
pub fn encode_transformed_glyf(glyphs: &[GlyphTransformInput], index_format: u16) -> Vec<u8> {
    let num_glyphs = glyphs.len() as u16;
    let has_any_overlap = glyphs.iter().any(|g| {
        matches!(
            g,
            GlyphTransformInput::Simple(SimpleGlyphInput {
                overlap_simple: true,
                ..
            })
        )
    });

    let mut n_contour_stream = Vec::new();
    let mut n_points_stream = Vec::new();
    let mut flag_stream = Vec::new();
    let mut glyph_stream = Vec::new();
    let mut composite_stream = Vec::new();
    let mut bbox_values = Vec::new();
    let mut instruction_stream = Vec::new();

    let bbox_bitmap_len = (glyphs.len().div_ceil(32)) * 4;
    let mut bbox_bitmap = vec![0u8; bbox_bitmap_len];
    let mut overlap_bitmap = vec![0u8; glyphs.len().div_ceil(8)];

    for (gid, glyph) in glyphs.iter().enumerate() {
        match glyph {
            GlyphTransformInput::Empty => {
                n_contour_stream.extend_from_slice(&0i16.to_be_bytes());
            }
            GlyphTransformInput::Simple(simple) => {
                let nc = simple.contours.len() as i16;
                n_contour_stream.extend_from_slice(&nc.to_be_bytes());

                if simple.overlap_simple {
                    set_bitmap_bit_msb(&mut overlap_bitmap, gid);
                }
                if let Some(bbox) = simple.explicit_bbox {
                    set_bitmap_bit_msb(&mut bbox_bitmap, gid);
                    for c in bbox {
                        bbox_values.extend_from_slice(&c.to_be_bytes());
                    }
                }

                let mut prev_x: i32 = 0;
                let mut prev_y: i32 = 0;
                for contour in &simple.contours {
                    write_255_uint16(contour.len() as u16, &mut n_points_stream);
                    for &(x, y, on_curve) in contour {
                        let dx = (i32::from(x) - prev_x) as i16;
                        let dy = (i32::from(y) - prev_y) as i16;
                        prev_x = i32::from(x);
                        prev_y = i32::from(y);
                        encode_triplet(dx, dy, on_curve, &mut flag_stream, &mut glyph_stream);
                    }
                }

                write_255_uint16(simple.instructions.len() as u16, &mut glyph_stream);
                instruction_stream.extend_from_slice(&simple.instructions);
            }
            GlyphTransformInput::Composite(comp) => {
                n_contour_stream.extend_from_slice(&(-1i16).to_be_bytes());
                set_bitmap_bit_msb(&mut bbox_bitmap, gid);
                for c in comp.bbox {
                    bbox_values.extend_from_slice(&c.to_be_bytes());
                }

                let has_instr = !comp.instructions.is_empty();
                let last_idx = comp.components.len().saturating_sub(1);
                for (ci, c) in comp.components.iter().enumerate() {
                    let mut flags = c.flags & !(COMP_MORE_COMPONENTS | COMP_WE_HAVE_INSTRUCTIONS);
                    if ci < last_idx {
                        flags |= COMP_MORE_COMPONENTS;
                    } else if has_instr {
                        flags |= COMP_WE_HAVE_INSTRUCTIONS;
                    }
                    composite_stream.extend_from_slice(&flags.to_be_bytes());
                    composite_stream.extend_from_slice(&c.glyph_index.to_be_bytes());
                    if (flags & COMP_ARG_1_AND_2_ARE_WORDS) != 0 {
                        composite_stream.extend_from_slice(&c.arg1.to_be_bytes());
                        composite_stream.extend_from_slice(&c.arg2.to_be_bytes());
                    } else {
                        composite_stream.push((c.arg1 as i8) as u8);
                        composite_stream.push((c.arg2 as i8) as u8);
                    }
                    let count = usize::from(c.transform_len).min(4);
                    for &val in &c.transform_raw[..count] {
                        composite_stream.extend_from_slice(&val.to_be_bytes());
                    }
                }

                if has_instr {
                    write_255_uint16(comp.instructions.len() as u16, &mut glyph_stream);
                    instruction_stream.extend_from_slice(&comp.instructions);
                }
            }
        }
    }

    let mut bbox_stream = bbox_bitmap;
    bbox_stream.extend_from_slice(&bbox_values);

    let option_flags: u16 = u16::from(has_any_overlap);
    let mut out = Vec::with_capacity(
        TRANSFORMED_GLYF_HEADER_SIZE
            + n_contour_stream.len()
            + n_points_stream.len()
            + flag_stream.len()
            + glyph_stream.len()
            + composite_stream.len()
            + bbox_stream.len()
            + instruction_stream.len()
            + if has_any_overlap {
                overlap_bitmap.len()
            } else {
                0
            },
    );

    out.extend_from_slice(&0u16.to_be_bytes()); // version
    out.extend_from_slice(&option_flags.to_be_bytes());
    out.extend_from_slice(&num_glyphs.to_be_bytes());
    out.extend_from_slice(&index_format.to_be_bytes());
    out.extend_from_slice(&(n_contour_stream.len() as u32).to_be_bytes());
    out.extend_from_slice(&(n_points_stream.len() as u32).to_be_bytes());
    out.extend_from_slice(&(flag_stream.len() as u32).to_be_bytes());
    out.extend_from_slice(&(glyph_stream.len() as u32).to_be_bytes());
    out.extend_from_slice(&(composite_stream.len() as u32).to_be_bytes());
    out.extend_from_slice(&(bbox_stream.len() as u32).to_be_bytes());
    out.extend_from_slice(&(instruction_stream.len() as u32).to_be_bytes());

    out.extend_from_slice(&n_contour_stream);
    out.extend_from_slice(&n_points_stream);
    out.extend_from_slice(&flag_stream);
    out.extend_from_slice(&glyph_stream);
    out.extend_from_slice(&composite_stream);
    out.extend_from_slice(&bbox_stream);
    out.extend_from_slice(&instruction_stream);
    if has_any_overlap {
        out.extend_from_slice(&overlap_bitmap);
    }
    out
}

/// Assemble a canonical, 4-byte-aligned, checksum-valid SFNT (`.ttf`/`.otf`) font file
/// from a map of `tag -> table_bytes`, updating `head.checkSumAdjustment` automatically.
pub fn assemble_sfnt_from_tables(flavor: u32, tables: &BTreeMap<[u8; 4], Vec<u8>>) -> Vec<u8> {
    let num_tables = tables.len() as u16;
    let (search_range, entry_selector, range_shift) = sfnt_search_params(num_tables);
    let header_and_dir = 12 + usize::from(num_tables) * 16;

    let mut out = Vec::with_capacity(header_and_dir + 1024);
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut cur_offset = header_and_dir;
    let mut head_file_offset: Option<usize> = None;

    for (tag, payload) in tables {
        let is_head = tag == b"head";
        if is_head {
            head_file_offset = Some(cur_offset);
        }
        let checksum = sfnt_table_checksum(payload, is_head);
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&(cur_offset as u32).to_be_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        cur_offset += (payload.len() + 3) & !3;
    }

    for payload in tables.values() {
        out.extend_from_slice(payload);
        pad_to_4_bytes(&mut out);
    }

    // Zero head.checkSumAdjustment before computing full-font checksum, then patch it.
    if let Some(head_off) = head_file_offset
        && head_off + 12 <= out.len()
    {
        out[head_off + 8..head_off + 12].copy_from_slice(&0u32.to_be_bytes());
        let font_checksum = sfnt_table_checksum(&out, false);
        let adjustment = 0xB1B0_AFBAu32.wrapping_sub(font_checksum);
        out[head_off + 8..head_off + 12].copy_from_slice(&adjustment.to_be_bytes());
    }

    out
}

// ============================================================================
// 7. Binary & Bitmap Helpers
// ============================================================================

#[inline]
fn bitmap_bit_msb(bitmap: &[u8], bit_index: usize) -> bool {
    let byte_idx = bit_index >> 3;
    let bit_mask = 1u8 << (7 - (bit_index & 7));
    bitmap
        .get(byte_idx)
        .map(|&b| (b & bit_mask) != 0)
        .unwrap_or(false)
}

#[inline]
fn set_bitmap_bit_msb(bitmap: &mut [u8], bit_index: usize) {
    let byte_idx = bit_index >> 3;
    let bit_mask = 1u8 << (7 - (bit_index & 7));
    if let Some(slot) = bitmap.get_mut(byte_idx) {
        *slot |= bit_mask;
    }
}

#[inline]
fn pad_to_4_bytes(buf: &mut Vec<u8>) {
    let rem = buf.len() & 3;
    if rem != 0 {
        buf.resize(buf.len() + (4 - rem), 0);
    }
}

#[inline]
fn read_bbox_be(stream: &[u8], cursor: &mut usize, gid: u16) -> Result<[i16; 4], Woff2Error> {
    let s = stream
        .get(*cursor..*cursor + 8)
        .ok_or(Woff2Error::SubstreamExhausted {
            stream: "bbox",
            gid,
        })?;
    *cursor += 8;
    Ok([
        i16::from_be_bytes([s[0], s[1]]),
        i16::from_be_bytes([s[2], s[3]]),
        i16::from_be_bytes([s[4], s[5]]),
        i16::from_be_bytes([s[6], s[7]]),
    ])
}

#[inline]
fn read_u16_be(data: &[u8], offset: usize) -> Result<u16, Woff2Error> {
    let s = data
        .get(offset..offset + 2)
        .ok_or(Woff2Error::Truncated(offset + 2))?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_u32_be(data: &[u8], offset: usize) -> Result<u32, Woff2Error> {
    let s = data
        .get(offset..offset + 4)
        .ok_or(Woff2Error::Truncated(offset + 4))?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

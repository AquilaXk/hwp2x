//! Pure-Rust W3C WOFF 1.0 Encoder & Decoder (`sfnt_to_woff`, `woff_to_sfnt`).
//!
//! Implements the W3C Web Open Font Format (WOFF) File Format 1.0 specification:
//! - 44-byte big-endian WOFF header with `wOFF` signature, original SFNT `flavor`,
//!   exact 4-byte-aligned `totalSfntSize`, font version, and optional metadata/private blocks.
//! - Per-table RFC 1950 zlib compression via `flate2`, storing compressed bytes strictly when
//!   `compLength < origLength` and falling back to raw bytes otherwise.
//! - Preserves table payload ordering via WOFF offset ordering so canonical SFNT fonts
//!   round-trip byte-for-byte (`woff_to_sfnt(sfnt_to_woff(sfnt)) == sfnt`) and validate cleanly
//!   with `ttf_parser`.
//!
//! 100% pure Rust, zero `unsafe`, and fully WASM-safe.

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use std::io::{Read, Write};

/// WOFF 1.0 magic signature (`"wOFF"` = `0x774F4646`).
pub const WOFF_SIGNATURE: u32 = 0x774F_4646;
/// Fixed size of the WOFF 1.0 file header in bytes.
pub const WOFF_HEADER_SIZE: usize = 44;
/// Fixed size of each WOFF 1.0 table directory entry in bytes.
pub const WOFF_TABLE_ENTRY_SIZE: usize = 20;
/// Fixed size of the SFNT offset table header in bytes.
pub const SFNT_HEADER_SIZE: usize = 12;
/// Fixed size of each SFNT table directory record in bytes.
pub const SFNT_TABLE_ENTRY_SIZE: usize = 16;
/// Maximum allowed decompressed font size (128 MiB zip-bomb guard).
pub const MAX_DECOMPRESSED_SFNT_BYTES: usize = 128 * 1024 * 1024;
/// Maximum number of SFNT/WOFF tables accepted.
pub const MAX_WOFF_TABLES: u16 = 256;

/// Errors produced during WOFF 1.0 encoding or decoding.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WoffError {
    #[error("truncated or malformed SFNT input")]
    MalformedSfnt,
    #[error("unsupported SFNT flavor 0x{0:08X}")]
    UnsupportedSfntFlavor(u32),
    #[error("invalid table count {0}")]
    InvalidTableCount(u16),
    #[error("table '{tag}' extends beyond input buffer")]
    TableOutOfBounds { tag: String },
    #[error("truncated or malformed WOFF header")]
    MalformedWoffHeader,
    #[error("invalid WOFF signature 0x{0:08X} (expected 0x774F4646 'wOFF')")]
    InvalidWoffSignature(u32),
    #[error("non-zero reserved field in WOFF header ({0})")]
    NonZeroReserved(u16),
    #[error("WOFF declared length {declared} does not match input length {actual}")]
    LengthMismatch { declared: usize, actual: usize },
    #[error("WOFF table '{tag}' offset {offset} is not 4-byte aligned")]
    UnalignedTableOffset { tag: String, offset: u32 },
    #[error("WOFF table '{tag}' compLength ({comp_len}) exceeds origLength ({orig_len})")]
    InvalidCompressedLength {
        tag: String,
        comp_len: u32,
        orig_len: u32,
    },
    #[error("zlib compression failed for table '{tag}': {reason}")]
    CompressionFailed { tag: String, reason: String },
    #[error("zlib decompression failed for table '{tag}': {reason}")]
    DecompressionFailed { tag: String, reason: String },
    #[error("decompressed length mismatch for table '{tag}': expected {expected}, got {actual}")]
    DecompressedLengthMismatch {
        tag: String,
        expected: usize,
        actual: usize,
    },
    #[error("checksum mismatch for table '{tag}': expected 0x{expected:08X}, got 0x{actual:08X}")]
    ChecksumMismatch {
        tag: String,
        expected: u32,
        actual: u32,
    },
    #[error(
        "WOFF totalSfntSize ({declared}) exceeds safety limit or mismatches reconstructed size ({actual})"
    )]
    TotalSfntSizeMismatch { declared: usize, actual: usize },
    #[error("malformed WOFF metadata or private data block")]
    MalformedAuxiliaryBlock,
}

/// Parsed WOFF 1.0 44-byte file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WoffHeader {
    pub signature: u32,
    pub flavor: u32,
    pub length: u32,
    pub num_tables: u16,
    pub reserved: u16,
    pub total_sfnt_size: u32,
    pub major_version: u16,
    pub minor_version: u16,
    pub meta_offset: u32,
    pub meta_length: u32,
    pub meta_orig_length: u32,
    pub priv_offset: u32,
    pub priv_length: u32,
}

/// Parsed WOFF 1.0 20-byte table directory entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WoffTableEntry {
    pub tag: [u8; 4],
    pub offset: u32,
    pub comp_length: u32,
    pub orig_length: u32,
    pub orig_checksum: u32,
}

/// Optional settings when encoding SFNT bytes into WOFF 1.0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoffEncodeOptions<'a> {
    /// Zlib compression level (`0..=9`, default `6`).
    pub compression_level: u32,
    /// Optional UTF-8 XML extended metadata block (automatically zlib-compressed per WOFF 1.0 §6).
    pub metadata_xml: Option<&'a [u8]>,
    /// Optional private binary data block appended at the end of the WOFF file (WOFF 1.0 §7).
    pub private_data: Option<&'a [u8]>,
    /// Override WOFF header `(majorVersion, minorVersion)`. When `None`, derived from `head.fontRevision`.
    pub version_override: Option<(u16, u16)>,
}

impl Default for WoffEncodeOptions<'_> {
    fn default() -> Self {
        Self {
            compression_level: 6,
            metadata_xml: None,
            private_data: None,
            version_override: None,
        }
    }
}

/// Complete decoded WOFF 1.0 payload including reconstructed SFNT, header, and auxiliary blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WoffDecoded {
    pub header: WoffHeader,
    pub entries: Vec<WoffTableEntry>,
    pub sfnt_bytes: Vec<u8>,
    pub metadata_xml: Option<Vec<u8>>,
    pub private_data: Option<Vec<u8>>,
}

/// Summary statistics from inspecting or encoding a WOFF 1.0 file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WoffStats {
    pub num_tables: u16,
    pub compressed_tables: u16,
    pub raw_tables: u16,
    pub woff_bytes: usize,
    pub total_sfnt_bytes: usize,
    pub compression_ratio: f64,
}

/// Encode an OpenType / TrueType SFNT binary into a W3C WOFF 1.0 binary using default options.
pub fn sfnt_to_woff(sfnt: &[u8]) -> Result<Vec<u8>, WoffError> {
    sfnt_to_woff_with_options(sfnt, &WoffEncodeOptions::default())
}

/// Encode an OpenType / TrueType SFNT binary into a W3C WOFF 1.0 binary with explicit options.
pub fn sfnt_to_woff_with_options(
    sfnt: &[u8],
    options: &WoffEncodeOptions<'_>,
) -> Result<Vec<u8>, WoffError> {
    if sfnt.len() < SFNT_HEADER_SIZE {
        return Err(WoffError::MalformedSfnt);
    }

    let flavor = read_u32_be(sfnt, 0)?;
    if !is_supported_sfnt_flavor(flavor) {
        return Err(WoffError::UnsupportedSfntFlavor(flavor));
    }

    let num_tables = read_u16_be(sfnt, 4)?;
    if num_tables == 0 || num_tables > MAX_WOFF_TABLES {
        return Err(WoffError::InvalidTableCount(num_tables));
    }

    let dir_end = SFNT_HEADER_SIZE + usize::from(num_tables) * SFNT_TABLE_ENTRY_SIZE;
    if dir_end > sfnt.len() {
        return Err(WoffError::MalformedSfnt);
    }

    #[derive(Clone)]
    struct SrcTable<'a> {
        tag: [u8; 4],
        checksum: u32,
        sfnt_offset: u32,
        orig_len: u32,
        raw: &'a [u8],
    }

    let mut tables = Vec::with_capacity(usize::from(num_tables));
    let mut head_version: Option<(u16, u16)> = None;

    for i in 0..usize::from(num_tables) {
        let rec = SFNT_HEADER_SIZE + i * SFNT_TABLE_ENTRY_SIZE;
        let tag = [sfnt[rec], sfnt[rec + 1], sfnt[rec + 2], sfnt[rec + 3]];
        let checksum = read_u32_be(sfnt, rec + 4)?;
        let offset = read_u32_be(sfnt, rec + 8)?;
        let length = read_u32_be(sfnt, rec + 12)?;

        let start = offset as usize;
        let end =
            start
                .checked_add(length as usize)
                .ok_or_else(|| WoffError::TableOutOfBounds {
                    tag: tag_to_string(tag),
                })?;
        let raw = sfnt
            .get(start..end)
            .ok_or_else(|| WoffError::TableOutOfBounds {
                tag: tag_to_string(tag),
            })?;

        if tag == *b"head" && raw.len() >= 8 {
            let major = read_u16_be(raw, 4)?;
            let minor = read_u16_be(raw, 6)?;
            head_version = Some((major, minor));
        }

        tables.push(SrcTable {
            tag,
            checksum,
            sfnt_offset: offset,
            orig_len: length,
            raw,
        });
    }

    // WOFF 1.0 directory entries MUST be sorted in ascending alphabetical tag order.
    tables.sort_by_key(|t| t.tag);

    // Compute exact totalSfntSize per W3C WOFF 1.0 §4.
    let mut total_sfnt_size: usize =
        SFNT_HEADER_SIZE + usize::from(num_tables) * SFNT_TABLE_ENTRY_SIZE;
    for t in &tables {
        total_sfnt_size = total_sfnt_size
            .checked_add(align4(t.orig_len as usize))
            .ok_or(WoffError::MalformedSfnt)?;
    }

    // Compress each table; store compressed only if strictly smaller than raw.
    let compression = Compression::new(options.compression_level.min(9));
    let mut payloads: Vec<Vec<u8>> = Vec::with_capacity(tables.len());
    for t in &tables {
        let compressed = zlib_compress(t.raw, compression, t.tag)?;
        if compressed.len() < t.raw.len() {
            payloads.push(compressed);
        } else {
            payloads.push(t.raw.to_vec());
        }
    }

    // Write table data blocks in original SFNT offset order so decoding reproduces
    // the exact original SFNT table layout byte-for-byte.
    let mut write_order: Vec<usize> = (0..tables.len()).collect();
    write_order.sort_by_key(|&idx| (tables[idx].sfnt_offset, tables[idx].tag));

    let data_start = WOFF_HEADER_SIZE + usize::from(num_tables) * WOFF_TABLE_ENTRY_SIZE;
    let mut cursor = data_start;
    let mut woff_entries = vec![
        WoffTableEntry {
            tag: [0; 4],
            offset: 0,
            comp_length: 0,
            orig_length: 0,
            orig_checksum: 0,
        };
        tables.len()
    ];

    for &idx in &write_order {
        let comp_len = payloads[idx].len();
        woff_entries[idx] = WoffTableEntry {
            tag: tables[idx].tag,
            offset: cursor as u32,
            comp_length: comp_len as u32,
            orig_length: tables[idx].orig_len,
            orig_checksum: tables[idx].checksum,
        };
        cursor += align4(comp_len);
    }

    // Optional metadata block (zlib-compressed XML, 4-byte aligned)
    let (meta_offset, meta_length, meta_orig_length, meta_compressed) =
        if let Some(meta_raw) = options.metadata_xml {
            if meta_raw.is_empty() {
                (0u32, 0u32, 0u32, Vec::new())
            } else {
                let comp = zlib_compress(meta_raw, compression, *b"meta")?;
                let off = cursor as u32;
                let comp_len = comp.len() as u32;
                let orig_len = meta_raw.len() as u32;
                cursor += align4(comp.len());
                (off, comp_len, orig_len, comp)
            }
        } else {
            (0u32, 0u32, 0u32, Vec::new())
        };

    // Optional private data block (uncompressed, starts on 4-byte boundary)
    let (priv_offset, priv_length, priv_bytes) = if let Some(priv_raw) = options.private_data {
        if priv_raw.is_empty() {
            (0u32, 0u32, Vec::new())
        } else {
            let off = cursor as u32;
            let len = priv_raw.len() as u32;
            cursor += priv_raw.len();
            (off, len, priv_raw.to_vec())
        }
    } else {
        (0u32, 0u32, Vec::new())
    };

    let total_woff_len = cursor;
    let (major_version, minor_version) =
        options.version_override.or(head_version).unwrap_or((1, 0));

    let mut out = Vec::with_capacity(total_woff_len);

    // 44-byte WOFF 1.0 header
    out.extend_from_slice(&WOFF_SIGNATURE.to_be_bytes());
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(total_woff_len as u32).to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved = 0
    out.extend_from_slice(&(total_sfnt_size as u32).to_be_bytes());
    out.extend_from_slice(&major_version.to_be_bytes());
    out.extend_from_slice(&minor_version.to_be_bytes());
    out.extend_from_slice(&meta_offset.to_be_bytes());
    out.extend_from_slice(&meta_length.to_be_bytes());
    out.extend_from_slice(&meta_orig_length.to_be_bytes());
    out.extend_from_slice(&priv_offset.to_be_bytes());
    out.extend_from_slice(&priv_length.to_be_bytes());
    debug_assert_eq!(out.len(), WOFF_HEADER_SIZE);

    // 20-byte WOFF table directory entries (tag-sorted)
    for entry in &woff_entries {
        out.extend_from_slice(&entry.tag);
        out.extend_from_slice(&entry.offset.to_be_bytes());
        out.extend_from_slice(&entry.comp_length.to_be_bytes());
        out.extend_from_slice(&entry.orig_length.to_be_bytes());
        out.extend_from_slice(&entry.orig_checksum.to_be_bytes());
    }
    debug_assert_eq!(out.len(), data_start);

    // Table payloads in original SFNT offset order, each padded to 4 bytes with 0x00
    for &idx in &write_order {
        out.extend_from_slice(&payloads[idx]);
        pad_to_4(&mut out);
    }

    // Metadata block
    if !meta_compressed.is_empty() {
        out.extend_from_slice(&meta_compressed);
        pad_to_4(&mut out);
    }

    // Private data block
    if !priv_bytes.is_empty() {
        out.extend_from_slice(&priv_bytes);
    }

    debug_assert_eq!(out.len(), total_woff_len);
    Ok(out)
}

/// Decode a W3C WOFF 1.0 binary back into a valid OpenType / TrueType SFNT binary.
pub fn woff_to_sfnt(woff: &[u8]) -> Result<Vec<u8>, WoffError> {
    decode_woff(woff).map(|decoded| decoded.sfnt_bytes)
}

/// Parse only the 44-byte WOFF 1.0 header and table directory without decompressing tables.
pub fn parse_woff_header(woff: &[u8]) -> Result<(WoffHeader, Vec<WoffTableEntry>), WoffError> {
    if woff.len() < WOFF_HEADER_SIZE {
        return Err(WoffError::MalformedWoffHeader);
    }

    let signature = read_u32_be(woff, 0)?;
    if signature != WOFF_SIGNATURE {
        return Err(WoffError::InvalidWoffSignature(signature));
    }

    let flavor = read_u32_be(woff, 4)?;
    let length = read_u32_be(woff, 8)?;
    let num_tables = read_u16_be(woff, 12)?;
    let reserved = read_u16_be(woff, 14)?;
    let total_sfnt_size = read_u32_be(woff, 16)?;
    let major_version = read_u16_be(woff, 20)?;
    let minor_version = read_u16_be(woff, 22)?;
    let meta_offset = read_u32_be(woff, 24)?;
    let meta_length = read_u32_be(woff, 28)?;
    let meta_orig_length = read_u32_be(woff, 32)?;
    let priv_offset = read_u32_be(woff, 36)?;
    let priv_length = read_u32_be(woff, 40)?;

    if reserved != 0 {
        return Err(WoffError::NonZeroReserved(reserved));
    }
    if num_tables == 0 || num_tables > MAX_WOFF_TABLES {
        return Err(WoffError::InvalidTableCount(num_tables));
    }
    if (length as usize) != woff.len() {
        return Err(WoffError::LengthMismatch {
            declared: length as usize,
            actual: woff.len(),
        });
    }
    if (total_sfnt_size as usize) > MAX_DECOMPRESSED_SFNT_BYTES {
        return Err(WoffError::TotalSfntSizeMismatch {
            declared: total_sfnt_size as usize,
            actual: 0,
        });
    }

    let dir_end = WOFF_HEADER_SIZE + usize::from(num_tables) * WOFF_TABLE_ENTRY_SIZE;
    if dir_end > woff.len() {
        return Err(WoffError::MalformedWoffHeader);
    }

    let mut entries = Vec::with_capacity(usize::from(num_tables));
    for i in 0..usize::from(num_tables) {
        let rec = WOFF_HEADER_SIZE + i * WOFF_TABLE_ENTRY_SIZE;
        let tag = [woff[rec], woff[rec + 1], woff[rec + 2], woff[rec + 3]];
        let offset = read_u32_be(woff, rec + 4)?;
        let comp_length = read_u32_be(woff, rec + 8)?;
        let orig_length = read_u32_be(woff, rec + 12)?;
        let orig_checksum = read_u32_be(woff, rec + 16)?;

        if offset % 4 != 0 {
            return Err(WoffError::UnalignedTableOffset {
                tag: tag_to_string(tag),
                offset,
            });
        }
        if comp_length > orig_length {
            return Err(WoffError::InvalidCompressedLength {
                tag: tag_to_string(tag),
                comp_len: comp_length,
                orig_len: orig_length,
            });
        }
        let end = (offset as usize)
            .checked_add(comp_length as usize)
            .ok_or_else(|| WoffError::TableOutOfBounds {
                tag: tag_to_string(tag),
            })?;
        if (offset as usize) < dir_end || end > woff.len() {
            return Err(WoffError::TableOutOfBounds {
                tag: tag_to_string(tag),
            });
        }

        entries.push(WoffTableEntry {
            tag,
            offset,
            comp_length,
            orig_length,
            orig_checksum,
        });
    }

    let header = WoffHeader {
        signature,
        flavor,
        length,
        num_tables,
        reserved,
        total_sfnt_size,
        major_version,
        minor_version,
        meta_offset,
        meta_length,
        meta_orig_length,
        priv_offset,
        priv_length,
    };

    Ok((header, entries))
}

/// Compute compression summary statistics for an encoded WOFF 1.0 binary.
pub fn inspect_woff_stats(woff: &[u8]) -> Result<WoffStats, WoffError> {
    let (header, entries) = parse_woff_header(woff)?;
    let mut compressed_tables = 0u16;
    let mut raw_tables = 0u16;
    for e in &entries {
        if e.comp_length < e.orig_length {
            compressed_tables += 1;
        } else {
            raw_tables += 1;
        }
    }
    let total_sfnt_bytes = header.total_sfnt_size as usize;
    let compression_ratio = if total_sfnt_bytes > 0 {
        (woff.len() as f64) / (total_sfnt_bytes as f64)
    } else {
        1.0
    };
    Ok(WoffStats {
        num_tables: header.num_tables,
        compressed_tables,
        raw_tables,
        woff_bytes: woff.len(),
        total_sfnt_bytes,
        compression_ratio,
    })
}

/// Full WOFF 1.0 decoder returning SFNT bytes, parsed header, directory, metadata XML, and private data.
pub fn decode_woff(woff: &[u8]) -> Result<WoffDecoded, WoffError> {
    let (header, entries) = parse_woff_header(woff)?;

    // Decompress and verify checksum for every table.
    let mut raw_tables: Vec<Vec<u8>> = Vec::with_capacity(entries.len());
    let mut expected_sfnt_size =
        SFNT_HEADER_SIZE + usize::from(header.num_tables) * SFNT_TABLE_ENTRY_SIZE;

    for e in &entries {
        let start = e.offset as usize;
        let end = start + e.comp_length as usize;
        let slice = &woff[start..end];

        let table_data = if e.comp_length < e.orig_length {
            zlib_decompress(slice, e.orig_length as usize, e.tag)?
        } else {
            slice.to_vec()
        };

        let actual_csum = sfnt_table_checksum(&table_data, e.tag == *b"head");
        if actual_csum != e.orig_checksum {
            return Err(WoffError::ChecksumMismatch {
                tag: tag_to_string(e.tag),
                expected: e.orig_checksum,
                actual: actual_csum,
            });
        }

        expected_sfnt_size = expected_sfnt_size
            .checked_add(align4(table_data.len()))
            .ok_or(WoffError::MalformedWoffHeader)?;
        raw_tables.push(table_data);
    }

    if expected_sfnt_size != header.total_sfnt_size as usize {
        return Err(WoffError::TotalSfntSizeMismatch {
            declared: header.total_sfnt_size as usize,
            actual: expected_sfnt_size,
        });
    }

    // Place table payloads in ascending WOFF offset order to preserve exact SFNT layout.
    let mut payload_order: Vec<usize> = (0..entries.len()).collect();
    payload_order.sort_by_key(|&idx| (entries[idx].offset, entries[idx].tag));

    let sfnt_data_start = SFNT_HEADER_SIZE + usize::from(header.num_tables) * SFNT_TABLE_ENTRY_SIZE;
    let mut sfnt_offsets = vec![0u32; entries.len()];
    let mut cursor = sfnt_data_start;
    for &idx in &payload_order {
        sfnt_offsets[idx] = cursor as u32;
        cursor += align4(raw_tables[idx].len());
    }

    // SFNT table directory MUST be sorted ascending by tag.
    let mut dir_order: Vec<usize> = (0..entries.len()).collect();
    dir_order.sort_by_key(|&idx| entries[idx].tag);

    let (search_range, entry_selector, range_shift) = sfnt_search_params(header.num_tables);
    let mut sfnt = Vec::with_capacity(expected_sfnt_size);

    // 12-byte SFNT offset table
    sfnt.extend_from_slice(&header.flavor.to_be_bytes());
    sfnt.extend_from_slice(&header.num_tables.to_be_bytes());
    sfnt.extend_from_slice(&search_range.to_be_bytes());
    sfnt.extend_from_slice(&entry_selector.to_be_bytes());
    sfnt.extend_from_slice(&range_shift.to_be_bytes());

    // 16-byte SFNT table directory entries
    for &idx in &dir_order {
        let e = &entries[idx];
        sfnt.extend_from_slice(&e.tag);
        sfnt.extend_from_slice(&e.orig_checksum.to_be_bytes());
        sfnt.extend_from_slice(&sfnt_offsets[idx].to_be_bytes());
        sfnt.extend_from_slice(&e.orig_length.to_be_bytes());
    }
    debug_assert_eq!(sfnt.len(), sfnt_data_start);

    // 4-byte padded table payloads
    for &idx in &payload_order {
        sfnt.extend_from_slice(&raw_tables[idx]);
        pad_to_4(&mut sfnt);
    }
    debug_assert_eq!(sfnt.len(), expected_sfnt_size);

    // Optional metadata block
    let metadata_xml = if header.meta_offset != 0 || header.meta_length != 0 {
        if header.meta_offset == 0 || header.meta_length == 0 || header.meta_orig_length == 0 {
            return Err(WoffError::MalformedAuxiliaryBlock);
        }
        let m_start = header.meta_offset as usize;
        let m_end = m_start
            .checked_add(header.meta_length as usize)
            .ok_or(WoffError::MalformedAuxiliaryBlock)?;
        let meta_slice = woff
            .get(m_start..m_end)
            .ok_or(WoffError::MalformedAuxiliaryBlock)?;
        Some(zlib_decompress(
            meta_slice,
            header.meta_orig_length as usize,
            *b"meta",
        )?)
    } else {
        None
    };

    // Optional private data block
    let private_data = if header.priv_offset != 0 || header.priv_length != 0 {
        if header.priv_offset == 0 || header.priv_length == 0 {
            return Err(WoffError::MalformedAuxiliaryBlock);
        }
        let p_start = header.priv_offset as usize;
        let p_end = p_start
            .checked_add(header.priv_length as usize)
            .ok_or(WoffError::MalformedAuxiliaryBlock)?;
        let priv_slice = woff
            .get(p_start..p_end)
            .ok_or(WoffError::MalformedAuxiliaryBlock)?;
        Some(priv_slice.to_vec())
    } else {
        None
    };

    Ok(WoffDecoded {
        header,
        entries,
        sfnt_bytes: sfnt,
        metadata_xml,
        private_data,
    })
}

/// Compute OpenType / TrueType big-endian `u32` table checksum.
///
/// For the `head` table (`is_head_table == true`), bytes `8..12` (`checkSumAdjustment`)
/// are zeroed during summation per the OpenType specification.
pub fn sfnt_table_checksum(data: &[u8], is_head_table: bool) -> u32 {
    let mut sum = 0u32;
    let mut i = 0;
    while i < data.len() {
        let mut word = [0u8; 4];
        for (j, slot) in word.iter_mut().enumerate() {
            let idx = i + j;
            if idx < data.len() {
                if is_head_table && (8..12).contains(&idx) {
                    *slot = 0;
                } else {
                    *slot = data[idx];
                }
            }
        }
        sum = sum.wrapping_add(u32::from_be_bytes(word));
        i += 4;
    }
    sum
}

/// Compute standard SFNT `(searchRange, entrySelector, rangeShift)` from `num_tables`.
#[inline]
pub const fn sfnt_search_params(num_tables: u16) -> (u16, u16, u16) {
    if num_tables == 0 {
        return (0, 0, 0);
    }
    let entry_selector = 15 - num_tables.leading_zeros() as u16;
    let max_pow2 = 1u16 << entry_selector;
    let search_range = max_pow2 * 16;
    let range_shift = num_tables * 16 - search_range;
    (search_range, entry_selector, range_shift)
}

#[inline]
const fn align4(n: usize) -> usize {
    (n + 3) & !3
}

#[inline]
fn pad_to_4(buf: &mut Vec<u8>) {
    let rem = buf.len() & 3;
    if rem != 0 {
        buf.resize(buf.len() + (4 - rem), 0);
    }
}

#[inline]
const fn is_supported_sfnt_flavor(flavor: u32) -> bool {
    matches!(
        flavor,
        0x0001_0000 | 0x4F54_544F | 0x7472_7565 | 0x7479_7031
    )
}

fn zlib_compress(input: &[u8], level: Compression, tag: [u8; 4]) -> Result<Vec<u8>, WoffError> {
    let mut encoder = ZlibEncoder::new(Vec::with_capacity(input.len() / 2 + 16), level);
    encoder
        .write_all(input)
        .map_err(|e| WoffError::CompressionFailed {
            tag: tag_to_string(tag),
            reason: e.to_string(),
        })?;
    encoder.finish().map_err(|e| WoffError::CompressionFailed {
        tag: tag_to_string(tag),
        reason: e.to_string(),
    })
}

fn zlib_decompress(input: &[u8], expected_len: usize, tag: [u8; 4]) -> Result<Vec<u8>, WoffError> {
    if expected_len > MAX_DECOMPRESSED_SFNT_BYTES {
        return Err(WoffError::TotalSfntSizeMismatch {
            declared: expected_len,
            actual: 0,
        });
    }
    let mut decoder = ZlibDecoder::new(input);
    let mut out = Vec::with_capacity(expected_len);
    let mut limited = decoder.by_ref().take((expected_len as u64) + 1);
    limited
        .read_to_end(&mut out)
        .map_err(|e| WoffError::DecompressionFailed {
            tag: tag_to_string(tag),
            reason: e.to_string(),
        })?;
    if out.len() != expected_len {
        return Err(WoffError::DecompressedLengthMismatch {
            tag: tag_to_string(tag),
            expected: expected_len,
            actual: out.len(),
        });
    }
    Ok(out)
}

#[inline]
fn read_u16_be(data: &[u8], offset: usize) -> Result<u16, WoffError> {
    let s = data
        .get(offset..offset + 2)
        .ok_or(WoffError::MalformedSfnt)?;
    Ok(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
fn read_u32_be(data: &[u8], offset: usize) -> Result<u32, WoffError> {
    let s = data
        .get(offset..offset + 4)
        .ok_or(WoffError::MalformedSfnt)?;
    Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn tag_to_string(tag: [u8; 4]) -> String {
    String::from_utf8_lossy(&tag).into_owned()
}

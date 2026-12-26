//! Deterministic pure-Rust ZIP reader/writer and fail-closed archive security validator.
//!
//! Operates strictly with `zip = { version = "9", default-features = false }` so `zip`'s
//! optional `deflate` feature is never enabled workspace-wide. All DEFLATE compression and
//! decompression goes directly through `flate2`, producing deterministic PKZIP 2.0 output
//! with fixed DOS epoch `1980-01-01 00:00:00` and UTF-8 entry names.

use crate::error::{Hwp2xError, Result};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::collections::HashSet;
use std::io::{Cursor, Read, Seek, Write};
use zip::{CompressionMethod, ZipArchive};

/// Fixed deterministic DOS modification time: `00:00:00`.
pub const DETERMINISTIC_DOS_TIME: u16 = 0x0000;
/// Fixed deterministic DOS modification date: `1980-01-01`.
pub const DETERMINISTIC_DOS_DATE: u16 = 0x0021;

/// Default fail-closed maximum decompression ratio (`uncompressed / compressed`).
pub const DEFAULT_MAX_DECOMPRESSION_RATIO: u64 = 100;
/// Minimum uncompressed entry size before enforcing the decompression ratio ceiling (16 KiB).
const RATIO_CHECK_MIN_UNCOMPRESSED_BYTES: u64 = 16 * 1024;

const SIG_LOCAL_FILE_HEADER: u32 = 0x0403_4B50;
const SIG_CENTRAL_DIR_HEADER: u32 = 0x0201_4B50;
const SIG_EOCD: u32 = 0x0605_4B50;
const FLAG_DATA_DESCRIPTOR: u16 = 1 << 3;
const FLAG_UTF8: u16 = 1 << 11;
const VERSION_DEFLATE: u16 = 20;
const VERSION_MADE_BY_UNIX_20: u16 = (3 << 8) | VERSION_DEFLATE;
const UNIX_FILE_ATTR_0644: u32 = 0o100_644 << 16;

/// Compute IEEE 802.3 CRC-32 using `flate2::Crc`.
#[inline]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = Crc::new();
    crc.update(data);
    crc.sum()
}

/// Compression method choice for [`DeterministicZipWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZipWriteMethod {
    Stored,
    Deflated,
}

/// Resolve an XML `Event::GeneralRef` (numeric character reference or standard XML entity).
pub fn resolve_xml_general_ref(e: &quick_xml::events::BytesRef<'_>) -> Option<String> {
    if let Ok(Some(ch)) = e.resolve_char_ref() {
        return Some(ch.to_string());
    }
    match e.as_ref() {
        "amp" => Some("&".to_string()),
        "lt" => Some("<".to_string()),
        "gt" => Some(">".to_string()),
        "quot" => Some("\"".to_string()),
        "apos" => Some("'".to_string()),
        _ => None,
    }
}

/// Deterministic in-memory PKZIP 2.0 writer supporting `Stored` (0) and `Deflated` (8)
/// via `flate2` without enabling `zip/deflate` or emitting Data Descriptors.
pub struct DeterministicZipWriter {
    buf: Vec<u8>,
    entries: Vec<WrittenEntry>,
}

struct WrittenEntry {
    name: Vec<u8>,
    method: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_header_offset: u32,
}

impl Default for DeterministicZipWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl DeterministicZipWriter {
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            entries: Vec::new(),
        }
    }

    /// Write an entry stored uncompressed (method `0`, ideal for OCF `mimetype` or encrypted streams).
    pub fn write_stored(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let crc = crc32_ieee(data);
        self.write_raw_entry(name, 0, crc, data.len(), data)
    }

    /// Write an entry compressed with raw DEFLATE (method `8`) via `flate2`.
    pub fn write_deflated(&mut self, name: &str, data: &[u8]) -> Result<()> {
        let crc = crc32_ieee(data);
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(data)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP deflate write failed: {e}")))?;
        let compressed = encoder
            .finish()
            .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP deflate finish failed: {e}")))?;
        self.write_raw_entry(name, 8, crc, data.len(), &compressed)
    }

    /// Write an entry using either [`ZipWriteMethod::Stored`] or [`ZipWriteMethod::Deflated`].
    pub fn write_entry(&mut self, name: &str, data: &[u8], method: ZipWriteMethod) -> Result<()> {
        match method {
            ZipWriteMethod::Stored => self.write_stored(name, data),
            ZipWriteMethod::Deflated => self.write_deflated(name, data),
        }
    }

    /// Write an already-compressed (or stored) raw entry verbatim with known CRC32 and sizes.
    pub fn write_raw_entry(
        &mut self,
        name: &str,
        method: u16,
        crc32: u32,
        uncompressed_size: usize,
        compressed_bytes: &[u8],
    ) -> Result<()> {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
            Hwp2xError::InvalidFormat(format!("ZIP entry name too long ({} bytes)", name.len()))
        })?;
        let local_header_offset = u32::try_from(self.buf.len()).map_err(|_| {
            Hwp2xError::LimitExceeded("ZIP archive offset exceeds 4 GiB PKZIP 2.0 limit".into())
        })?;
        let comp_len = u32::try_from(compressed_bytes.len()).map_err(|_| {
            Hwp2xError::LimitExceeded("ZIP compressed entry exceeds 4 GiB limit".into())
        })?;
        let uncomp_len = u32::try_from(uncompressed_size).map_err(|_| {
            Hwp2xError::LimitExceeded("ZIP uncompressed entry exceeds 4 GiB limit".into())
        })?;

        // Local File Header (30 bytes + name)
        self.buf
            .extend_from_slice(&SIG_LOCAL_FILE_HEADER.to_le_bytes());
        self.buf.extend_from_slice(&VERSION_DEFLATE.to_le_bytes());
        self.buf.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        self.buf.extend_from_slice(&method.to_le_bytes());
        self.buf
            .extend_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
        self.buf
            .extend_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
        self.buf.extend_from_slice(&crc32.to_le_bytes());
        self.buf.extend_from_slice(&comp_len.to_le_bytes());
        self.buf.extend_from_slice(&uncomp_len.to_le_bytes());
        self.buf.extend_from_slice(&name_len.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        self.buf.extend_from_slice(name_bytes);
        self.buf.extend_from_slice(compressed_bytes);

        self.entries.push(WrittenEntry {
            name: name_bytes.to_vec(),
            method,
            crc32,
            compressed_size: comp_len,
            uncompressed_size: uncomp_len,
            local_header_offset,
        });
        Ok(())
    }

    /// Copy an entry verbatim from an open [`ZipArchive`] without decompressing or recompressing.
    pub fn copy_raw_entry<R: Read + Seek>(
        &mut self,
        archive: &mut ZipArchive<R>,
        index: usize,
    ) -> Result<String> {
        let mut raw = archive.by_index_raw(index)?;
        let name = raw.name()?.into_owned();
        let method = compression_method_id(raw.compression())?;
        let crc32 = raw.crc32();
        let uncomp_size = usize::try_from(raw.size())
            .map_err(|_| Hwp2xError::LimitExceeded(format!("ZIP entry '{name}' size overflow")))?;
        let mut compressed = Vec::with_capacity(raw.compressed_size().min(1024 * 1024) as usize);
        raw.read_to_end(&mut compressed)?;
        self.write_raw_entry(&name, method, crc32, uncomp_size, &compressed)?;
        Ok(name)
    }

    /// Finalize the Central Directory + EOCD and return the finished ZIP bytes.
    pub fn finish(mut self) -> Result<Vec<u8>> {
        let cd_offset = u32::try_from(self.buf.len()).map_err(|_| {
            Hwp2xError::LimitExceeded("ZIP central directory offset exceeds 4 GiB limit".into())
        })?;
        let entry_count = u16::try_from(self.entries.len()).map_err(|_| {
            Hwp2xError::LimitExceeded("ZIP entry count exceeds 65535 PKZIP 2.0 limit".into())
        })?;

        for entry in &self.entries {
            let name_len = entry.name.len() as u16;
            self.buf
                .extend_from_slice(&SIG_CENTRAL_DIR_HEADER.to_le_bytes());
            self.buf
                .extend_from_slice(&VERSION_MADE_BY_UNIX_20.to_le_bytes());
            self.buf.extend_from_slice(&VERSION_DEFLATE.to_le_bytes());
            self.buf.extend_from_slice(&FLAG_UTF8.to_le_bytes());
            self.buf.extend_from_slice(&entry.method.to_le_bytes());
            self.buf
                .extend_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
            self.buf
                .extend_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
            self.buf.extend_from_slice(&entry.crc32.to_le_bytes());
            self.buf
                .extend_from_slice(&entry.compressed_size.to_le_bytes());
            self.buf
                .extend_from_slice(&entry.uncompressed_size.to_le_bytes());
            self.buf.extend_from_slice(&name_len.to_le_bytes());
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // disk number
            self.buf.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            self.buf
                .extend_from_slice(&UNIX_FILE_ATTR_0644.to_le_bytes()); // external attrs
            self.buf
                .extend_from_slice(&entry.local_header_offset.to_le_bytes());
            self.buf.extend_from_slice(&entry.name);
        }

        let cd_size = u32::try_from(self.buf.len() - cd_offset as usize).map_err(|_| {
            Hwp2xError::LimitExceeded("ZIP central directory size exceeds 4 GiB limit".into())
        })?;

        // End of Central Directory (22 bytes)
        self.buf.extend_from_slice(&SIG_EOCD.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // disk number
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        self.buf.extend_from_slice(&entry_count.to_le_bytes());
        self.buf.extend_from_slice(&entry_count.to_le_bytes());
        self.buf.extend_from_slice(&cd_size.to_le_bytes());
        self.buf.extend_from_slice(&cd_offset.to_le_bytes());
        self.buf.extend_from_slice(&0u16.to_le_bytes()); // comment len

        Ok(self.buf)
    }
}

fn compression_method_id(method: CompressionMethod) -> Result<u16> {
    match method {
        CompressionMethod::Stored => Ok(0),
        CompressionMethod::DEFLATE => Ok(8),
        other => Err(Hwp2xError::Unsupported(format!(
            "Unsupported ZIP compression method: {other:?}"
        ))),
    }
}

/// Validate a ZIP entry path against path traversal (`..`), absolute paths, Windows drive
/// letters, NUL bytes, and ASCII control characters.
pub fn validate_zip_entry_path(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "ZIP entry path must not be empty".to_string(),
        ));
    }
    if name.bytes().any(|b| b == 0 || b < 0x20) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "ZIP entry path contains NUL or control byte: '{name}'"
        )));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(Hwp2xError::InvalidFormat(format!(
            "ZIP entry path must not be absolute: '{name}'"
        )));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(Hwp2xError::InvalidFormat(format!(
            "ZIP entry path must not contain a drive letter: '{name}'"
        )));
    }
    for segment in name.split(['/', '\\']) {
        if segment == ".." {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP entry path contains parent traversal ('..'): '{name}'"
            )));
        }
    }
    Ok(())
}

/// Validate ZIP container structural security invariants on raw archive bytes:
/// - rejects entry path traversal (`..`, absolute paths, drive letters, NUL/control chars)
/// - rejects ASCII case-insensitive duplicate file entries
/// - verifies Local File Header (LFH) vs Central Directory (CD) consistency
/// - rejects overlapping local entry byte ranges (ZIP overlap / polyglot smuggling)
pub fn validate_zip_archive_security(
    archive_bytes: &[u8],
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    max_entries: usize,
) -> Result<()> {
    if archive.len() > max_entries {
        return Err(Hwp2xError::LimitExceeded(format!(
            "ZIP archive contains {} entries, exceeding limit of {max_entries}",
            archive.len()
        )));
    }

    let mut seen_lower: HashSet<String> = HashSet::with_capacity(archive.len());
    let mut ranges: Vec<(u64, u64, String)> = Vec::with_capacity(archive.len());

    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        let name = entry.name()?.into_owned();
        let is_dir = entry.is_dir();
        validate_zip_entry_path(&name)?;

        let normalized_lower = name.replace('\\', "/").to_ascii_lowercase();
        if !is_dir && !seen_lower.insert(normalized_lower) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP archive contains duplicate entry (case-insensitive collision): '{name}'"
            )));
        }

        let lfh_start = entry.header_start();
        let lfh_idx = usize::try_from(lfh_start).map_err(|_| {
            Hwp2xError::InvalidFormat(format!("ZIP LFH offset overflow for '{name}'"))
        })?;
        if lfh_idx.saturating_add(30) > archive_bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP LFH out of bounds for '{name}'"
            )));
        }
        let lfh = &archive_bytes[lfh_idx..];
        let sig = u32::from_le_bytes([lfh[0], lfh[1], lfh[2], lfh[3]]);
        if sig != SIG_LOCAL_FILE_HEADER {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP LFH signature mismatch for '{name}'"
            )));
        }
        let lfh_flags = u16::from_le_bytes([lfh[6], lfh[7]]);
        let lfh_method = u16::from_le_bytes([lfh[8], lfh[9]]);
        let lfh_crc = u32::from_le_bytes([lfh[14], lfh[15], lfh[16], lfh[17]]);
        let lfh_comp = u32::from_le_bytes([lfh[18], lfh[19], lfh[20], lfh[21]]);
        let lfh_uncomp = u32::from_le_bytes([lfh[22], lfh[23], lfh[24], lfh[25]]);
        let lfh_name_len = usize::from(u16::from_le_bytes([lfh[26], lfh[27]]));
        let lfh_extra_len = usize::from(u16::from_le_bytes([lfh[28], lfh[29]]));

        let name_end = lfh_idx
            .checked_add(30)
            .and_then(|v| v.checked_add(lfh_name_len))
            .ok_or_else(|| Hwp2xError::InvalidFormat(format!("ZIP LFH overflow for '{name}'")))?;
        if name_end > archive_bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP LFH filename truncated for '{name}'"
            )));
        }
        let lfh_name_bytes = &archive_bytes[lfh_idx + 30..name_end];
        if lfh_name_bytes != name.as_bytes() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP LFH/CD filename mismatch for '{name}'"
            )));
        }

        let cd_method = compression_method_id(entry.compression())?;
        if lfh_method != cd_method {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP LFH/CD compression method mismatch for '{name}' (LFH={lfh_method}, CD={cd_method})"
            )));
        }

        let has_dd = (lfh_flags & FLAG_DATA_DESCRIPTOR) != 0;
        if !has_dd {
            if lfh_crc != entry.crc32() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "ZIP LFH/CD CRC-32 mismatch for '{name}'"
                )));
            }
            if lfh_comp != 0xFFFF_FFFF && u64::from(lfh_comp) != entry.compressed_size() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "ZIP LFH/CD compressed size mismatch for '{name}'"
                )));
            }
            if lfh_uncomp != 0xFFFF_FFFF && u64::from(lfh_uncomp) != entry.size() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "ZIP LFH/CD uncompressed size mismatch for '{name}'"
                )));
            }
        }

        let computed_data_start = lfh_start
            .checked_add(30)
            .and_then(|v| v.checked_add(lfh_name_len as u64))
            .and_then(|v| v.checked_add(lfh_extra_len as u64))
            .ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("ZIP data_start overflow for '{name}'"))
            })?;
        let data_end = computed_data_start
            .checked_add(entry.compressed_size())
            .ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("ZIP data_end overflow for '{name}'"))
            })?;
        if data_end > archive_bytes.len() as u64 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP entry '{name}' payload extends past end of archive"
            )));
        }

        ranges.push((lfh_start, data_end, name));
    }

    ranges.sort_unstable_by_key(|(start, end, _)| (*start, *end));
    for pair in ranges.windows(2) {
        let (_, prev_end, ref prev_name) = pair[0];
        let (next_start, _, ref next_name) = pair[1];
        if prev_end > next_start {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP archive contains overlapping local entry ranges between '{prev_name}' and '{next_name}'"
            )));
        }
    }

    Ok(())
}

/// Read and decompress a ZIP entry from an open [`ZipArchive`] using `by_index_raw` + `flate2`,
/// enforcing maximum uncompressed bytes, maximum decompression ratio, and CRC-32 verification.
pub fn read_zip_index_bounded<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    max_entry_bytes: u64,
    max_ratio: u64,
) -> Result<(String, Vec<u8>)> {
    let raw_file = archive.by_index_raw(index)?;
    let name = raw_file.name()?.into_owned();
    let bytes = decompress_raw_zip_file(raw_file, &name, max_entry_bytes, max_ratio)?;
    Ok((name, bytes))
}

/// Read and decompress a named ZIP entry from an open [`ZipArchive`] using `by_name_raw` + `flate2`,
/// returning `Ok(None)` when the entry is absent.
pub fn read_zip_name_opt_bounded<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    max_entry_bytes: u64,
    max_ratio: u64,
) -> Result<Option<Vec<u8>>> {
    let raw_file = match archive.by_name_raw(name.as_bytes()) {
        Ok(f) => f,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(e) => return Err(Hwp2xError::Zip(e)),
    };
    let bytes = decompress_raw_zip_file(raw_file, name, max_entry_bytes, max_ratio)?;
    Ok(Some(bytes))
}

/// Read and decompress a named ZIP entry from an open [`ZipArchive`] using `by_name_raw` + `flate2`.
pub fn read_zip_name_bounded<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    max_entry_bytes: u64,
    max_ratio: u64,
) -> Result<Vec<u8>> {
    let raw_file = archive.by_name_raw(name.as_bytes())?;
    decompress_raw_zip_file(raw_file, name, max_entry_bytes, max_ratio)
}

/// Convenience helper: read an entry by index using default 64 MiB and 100:1 bounds.
pub fn read_zip_index_bytes<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
) -> Result<(String, Vec<u8>)> {
    read_zip_index_bounded(
        archive,
        index,
        crate::parser::DEFAULT_MAX_ENTRY_BYTES as u64,
        DEFAULT_MAX_DECOMPRESSION_RATIO,
    )
}

/// Convenience helper: read a named entry using default 64 MiB and 100:1 bounds.
pub fn read_zip_name_bytes<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
) -> Result<Vec<u8>> {
    read_zip_name_bounded(
        archive,
        name,
        crate::parser::DEFAULT_MAX_ENTRY_BYTES as u64,
        DEFAULT_MAX_DECOMPRESSION_RATIO,
    )
}

/// Convenience helper: read a named entry as UTF-8 string using default bounds.
pub fn read_zip_name_string<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
) -> Result<String> {
    let bytes = read_zip_name_bytes(archive, name)?;
    String::from_utf8(bytes).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("ZIP entry '{name}' is not valid UTF-8: {e}"))
    })
}

fn decompress_raw_zip_file<R: Read>(
    raw_file: zip::read::ZipFile<'_, R>,
    name: &str,
    max_entry_bytes: u64,
    max_ratio: u64,
) -> Result<Vec<u8>> {
    let method_id = compression_method_id(raw_file.compression())?;
    let expected_crc = raw_file.crc32();
    let declared_comp = raw_file.compressed_size();
    let declared_uncomp = raw_file.size();

    if declared_uncomp > max_entry_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "ZIP entry '{name}' declared size ({declared_uncomp} bytes) exceeds {max_entry_bytes} byte security ceiling"
        )));
    }

    match method_id {
        0 => {
            let mut out = Vec::new();
            raw_file
                .take(max_entry_bytes.saturating_add(1))
                .read_to_end(&mut out)?;
            if out.len() as u64 > max_entry_bytes {
                return Err(Hwp2xError::LimitExceeded(format!(
                    "ZIP entry '{name}' exceeds {max_entry_bytes} byte security ceiling"
                )));
            }
            verify_entry_crc(name, &out, expected_crc)?;
            Ok(out)
        }
        8 => {
            if max_ratio > 0 && declared_uncomp >= RATIO_CHECK_MIN_UNCOMPRESSED_BYTES {
                let comp_floor = declared_comp.max(1);
                if declared_uncomp > comp_floor.saturating_mul(max_ratio) {
                    return Err(Hwp2xError::LimitExceeded(format!(
                        "ZIP entry '{name}' declared decompression ratio ({declared_uncomp}/{comp_floor}) exceeds {max_ratio}:1 security ceiling"
                    )));
                }
            }

            let raw_cap = max_entry_bytes.saturating_add(1024);
            let mut compressed = Vec::new();
            raw_file
                .take(raw_cap.saturating_add(1))
                .read_to_end(&mut compressed)?;
            if compressed.len() as u64 > raw_cap {
                return Err(Hwp2xError::LimitExceeded(format!(
                    "ZIP compressed entry '{name}' exceeds {raw_cap} byte security ceiling"
                )));
            }

            let actual_comp = (compressed.len() as u64).max(1);
            let ratio_cap = if max_ratio > 0 {
                actual_comp
                    .saturating_mul(max_ratio)
                    .max(RATIO_CHECK_MIN_UNCOMPRESSED_BYTES)
            } else {
                u64::MAX
            };
            let effective_cap = max_entry_bytes.min(ratio_cap);

            let decoder = DeflateDecoder::new(Cursor::new(&compressed));
            let mut out = Vec::new();
            decoder
                .take(effective_cap.saturating_add(1))
                .read_to_end(&mut out)
                .map_err(|e| {
                    Hwp2xError::InvalidFormat(format!(
                        "ZIP deflate decompression failed for '{name}': {e}"
                    ))
                })?;

            let out_len = out.len() as u64;
            if out_len > max_entry_bytes {
                return Err(Hwp2xError::LimitExceeded(format!(
                    "ZIP entry '{name}' exceeds {max_entry_bytes} byte security ceiling"
                )));
            }
            if max_ratio > 0
                && out_len >= RATIO_CHECK_MIN_UNCOMPRESSED_BYTES
                && out_len > actual_comp.saturating_mul(max_ratio)
            {
                return Err(Hwp2xError::LimitExceeded(format!(
                    "ZIP entry '{name}' decompression ratio ({out_len}/{actual_comp}) exceeds {max_ratio}:1 security ceiling"
                )));
            }

            verify_entry_crc(name, &out, expected_crc)?;
            Ok(out)
        }
        other => Err(Hwp2xError::Unsupported(format!(
            "Unsupported ZIP compression method for '{name}': {other:?}"
        ))),
    }
}

fn verify_entry_crc(name: &str, data: &[u8], expected_crc: u32) -> Result<()> {
    let actual_crc = crc32_ieee(data);
    if actual_crc != expected_crc {
        return Err(Hwp2xError::InvalidFormat(format!(
            "ZIP CRC-32 mismatch for '{name}' (expected 0x{expected_crc:08X}, got 0x{actual_crc:08X})"
        )));
    }
    Ok(())
}

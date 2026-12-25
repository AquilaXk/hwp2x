//! Low-Memory Deterministic Streaming ZIP Writer (`StreamingZipWriter<W: Write>`).
//!
//! Features:
//! - Pure-Rust, 100% WASM-safe, and byte-deterministic: fixed DOS timestamp
//!   `1980-01-01 00:00:00` (`time = 0x0000`, `date = 0x0021`), UTF-8 EFS flag (`0x0800`),
//!   canonical Unix file permissions (`0o100644`).
//! - `Stored` (compression method 0, no Data Descriptor for `write_stored_entry` — ideal for
//!   OCF/HWPX `mimetype` at exact offset 30) and streaming `Deflate` (method 8 via `flate2`
//!   streaming directly to `W` with live IEEE CRC32 + Data Descriptors, O(1) RAM per entry!).
//! - Full ZIP64 support (Local File Header ZIP64 extra field, 24-byte ZIP64 Data Descriptors,
//!   Central Directory ZIP64 extra fields, ZIP64 EOCD Record + ZIP64 EOCD Locator) for archives
//!   exceeding 4 GiB or 65,535 entries (or when `force_zip64` is enabled).

use crate::error::{Hwp2xError, Result};
use crate::serializer::pro::{Crc32Hasher, crc32_ieee};
use flate2::Compression;
use flate2::write::DeflateEncoder;
use std::collections::HashSet;
use std::io::{self, Read, Write};

/// Fixed deterministic DOS modification time: `00:00:00`.
pub const DETERMINISTIC_DOS_TIME: u16 = 0x0000;

/// Fixed deterministic DOS modification date: `1980-01-01` (`(0 << 9) | (1 << 5) | 1`).
pub const DETERMINISTIC_DOS_DATE: u16 = 0x0021;

const SIG_LOCAL_FILE_HEADER: u32 = 0x0403_4B50;
const SIG_DATA_DESCRIPTOR: u32 = 0x0807_4B50;
const SIG_CENTRAL_DIR_HEADER: u32 = 0x0201_4B50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4B50;
const SIG_ZIP64_EOCD_LOCATOR: u32 = 0x0706_4B50;
const SIG_EOCD: u32 = 0x0605_4B50;

const FLAG_DATA_DESCRIPTOR: u16 = 1 << 3;
const FLAG_UTF8: u16 = 1 << 11;

const ZIP64_EXTRA_TAG: u16 = 0x0001;
const VERSION_DEFLATE: u16 = 20;
const VERSION_ZIP64: u16 = 45;
const VERSION_MADE_BY_UNIX_SHIFT: u16 = 3 << 8;
const UNIX_FILE_ATTR_0644: u32 = 0o100644 << 16;

const ZIP64_LIMIT_U16: usize = 0xFFFF;
const ZIP64_LIMIT_U32: u64 = 0xFFFF_FFFF;

/// Compression method for a ZIP entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZipCompression {
    /// No compression (method `0`, e.g. `mimetype` or pre-compressed PNG/JPEG).
    Stored,
    /// Raw Deflate compression (method `8`).
    #[default]
    Deflate,
}

impl ZipCompression {
    #[inline]
    pub const fn method_id(self) -> u16 {
        match self {
            Self::Stored => 0,
            Self::Deflate => 8,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Deflate => "deflate",
        }
    }
}

/// Configuration for [`StreamingZipWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamingZipOptions {
    /// Deflate compression level (`0..=9`, default `6`).
    pub compression_level: u32,
    /// Force ZIP64 local headers, 8-byte Data Descriptors, and ZIP64 EOCD structures even for
    /// small archives (required when streaming a single entry that may exceed 4 GiB).
    pub force_zip64: bool,
}

impl Default for StreamingZipOptions {
    fn default() -> Self {
        Self {
            compression_level: 6,
            force_zip64: false,
        }
    }
}

/// Metadata returned when a ZIP entry finishes writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntryStats {
    pub name: String,
    pub method: ZipCompression,
    pub crc32: u32,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub local_header_offset: u64,
    pub used_zip64: bool,
}

/// Summary returned when [`StreamingZipWriter::finish`] completes the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipArchiveSummary {
    pub entry_count: usize,
    pub total_bytes_written: u64,
    pub central_directory_offset: u64,
    pub central_directory_size: u64,
    pub used_zip64: bool,
}

#[derive(Debug, Clone)]
struct CentralDirEntry {
    name: String,
    method: ZipCompression,
    flags: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    lfh_used_zip64: bool,
}

/// Byte-counting wrapper over `W: Write` (does not require `Seek`!).
struct CountingWriter<W: Write> {
    inner: W,
    written: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    fn write_all_counted(&mut self, buf: &[u8]) -> Result<()> {
        self.inner
            .write_all(buf)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Streaming ZIP write failed: {e}")))?;
        self.written = self.written.checked_add(buf.len() as u64).ok_or_else(|| {
            Hwp2xError::InvalidFormat("Streaming ZIP offset overflow".to_string())
        })?;
        Ok(())
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written = self.written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Sub-stream byte counter feeding directly into `CountingWriter<W>` so `DeflateEncoder`
/// tracks exact per-entry compressed bytes with zero extra buffering.
struct EntrySubCounter<'a, W: Write> {
    out: &'a mut CountingWriter<W>,
    compressed_bytes: u64,
}

impl<W: Write> Write for EntrySubCounter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.compressed_bytes = self.compressed_bytes.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Low-memory deterministic streaming ZIP writer (`W: Write`, no `Seek` required!).
pub struct StreamingZipWriter<W: Write> {
    out: CountingWriter<W>,
    opts: StreamingZipOptions,
    entries: Vec<CentralDirEntry>,
    seen_names: HashSet<String>,
    aborted_entry: bool,
}

impl<W: Write> StreamingZipWriter<W> {
    /// Create a streaming ZIP writer with default options (Deflate level 6, automatic ZIP64).
    pub fn new(inner: W) -> Self {
        Self::with_options(inner, StreamingZipOptions::default())
    }

    /// Create a streaming ZIP writer with explicit options.
    pub fn with_options(inner: W, opts: StreamingZipOptions) -> Self {
        Self {
            out: CountingWriter::new(inner),
            opts: StreamingZipOptions {
                compression_level: opts.compression_level.min(9),
                force_zip64: opts.force_zip64,
            },
            entries: Vec::new(),
            seen_names: HashSet::new(),
            aborted_entry: false,
        }
    }

    /// Current total bytes written to the underlying sink.
    #[inline]
    pub const fn bytes_written(&self) -> u64 {
        self.out.written
    }

    /// Number of finalized entries written so far.
    #[inline]
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    fn validate_and_reserve_name(&mut self, name: &str) -> Result<()> {
        if self.aborted_entry {
            return Err(Hwp2xError::InvalidFormat(
                "Streaming ZIP writer cannot continue after an unfinished entry was dropped"
                    .to_string(),
            ));
        }
        if name.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "ZIP entry name cannot be empty".to_string(),
            ));
        }
        if name.len() > u16::MAX as usize {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP entry name too long ({} bytes > 65535)",
                name.len()
            )));
        }
        if name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP entry name must be a relative forward-slash path: '{name}'"
            )));
        }
        if name.split('/').any(|seg| seg == "..") {
            return Err(Hwp2xError::InvalidFormat(format!(
                "ZIP entry name contains illegal parent traversal: '{name}'"
            )));
        }
        if self.seen_names.contains(name) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Duplicate ZIP entry name: '{name}'"
            )));
        }
        Ok(())
    }

    /// Write a `Stored` (uncompressed, level 0) entry with exact upfront CRC32 and sizes
    /// and **no Data Descriptor** (required for OCF/HWPX `mimetype` first entry at offset 30).
    pub fn write_stored_entry(&mut self, name: &str, data: &[u8]) -> Result<ZipEntryStats> {
        self.validate_and_reserve_name(name)?;
        let local_header_offset = self.out.written;
        let len = data.len() as u64;
        let crc = crc32_ieee(data);
        let use_zip64_lfh = self.opts.force_zip64 || len >= ZIP64_LIMIT_U32;
        let version_needed = if use_zip64_lfh {
            VERSION_ZIP64
        } else {
            VERSION_DEFLATE
        };
        let flags = FLAG_UTF8;

        let mut extra = Vec::new();
        let (comp_field, uncomp_field) = if use_zip64_lfh {
            extra.extend_from_slice(&ZIP64_EXTRA_TAG.to_le_bytes());
            extra.extend_from_slice(&16u16.to_le_bytes());
            extra.extend_from_slice(&len.to_le_bytes());
            extra.extend_from_slice(&len.to_le_bytes());
            (ZIP64_LIMIT_U32 as u32, ZIP64_LIMIT_U32 as u32)
        } else {
            (len as u32, len as u32)
        };

        write_local_file_header(
            &mut self.out,
            version_needed,
            flags,
            ZipCompression::Stored,
            crc,
            comp_field,
            uncomp_field,
            name.as_bytes(),
            &extra,
        )?;
        self.out.write_all_counted(data)?;

        self.seen_names.insert(name.to_owned());
        self.entries.push(CentralDirEntry {
            name: name.to_owned(),
            method: ZipCompression::Stored,
            flags,
            crc32: crc,
            compressed_size: len,
            uncompressed_size: len,
            local_header_offset,
            lfh_used_zip64: use_zip64_lfh,
        });

        Ok(ZipEntryStats {
            name: name.to_owned(),
            method: ZipCompression::Stored,
            crc32: crc,
            compressed_size: len,
            uncompressed_size: len,
            local_header_offset,
            used_zip64: use_zip64_lfh || local_header_offset >= ZIP64_LIMIT_U32,
        })
    }

    /// Write a `Deflate`-compressed entry by streaming `data` through `flate2` directly to `W`
    /// with a Data Descriptor (never holding a duplicate full compressed copy in RAM).
    pub fn write_deflate_entry(&mut self, name: &str, data: &[u8]) -> Result<ZipEntryStats> {
        let mut entry = self.start_entry(name, ZipCompression::Deflate)?;
        entry
            .write_all(data)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP deflate write failed: {e}")))?;
        entry.finish()
    }

    /// Stream an entry directly from any `std::io::Read` source in fixed 16 KiB chunks.
    pub fn write_entry_from_reader<R: Read>(
        &mut self,
        name: &str,
        method: ZipCompression,
        reader: &mut R,
    ) -> Result<ZipEntryStats> {
        let mut entry = self.start_entry(name, method)?;
        let mut buf = [0u8; 16 * 1024];
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP source read failed: {e}")))?;
            if n == 0 {
                break;
            }
            entry
                .write_all(&buf[..n])
                .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP stream write failed: {e}")))?;
        }
        entry.finish()
    }

    /// Start a streaming entry using a Data Descriptor (`0x0008`), returning a [`ZipEntryWriter`]
    /// implementing `std::io::Write`. Call [`ZipEntryWriter::finish`] when done.
    pub fn start_entry(
        &mut self,
        name: &str,
        method: ZipCompression,
    ) -> Result<ZipEntryWriter<'_, W>> {
        self.start_entry_with_zip64(name, method, self.opts.force_zip64)
    }

    /// Start a streaming entry with explicit ZIP64 Data Descriptor mode (8-byte sizes in DD),
    /// enabling single streaming entries larger than 4 GiB.
    pub fn start_entry_with_zip64(
        &mut self,
        name: &str,
        method: ZipCompression,
        use_zip64: bool,
    ) -> Result<ZipEntryWriter<'_, W>> {
        self.validate_and_reserve_name(name)?;
        let local_header_offset = self.out.written;
        let use_zip64_lfh = use_zip64 || self.opts.force_zip64;
        let version_needed = if use_zip64_lfh {
            VERSION_ZIP64
        } else {
            VERSION_DEFLATE
        };
        let flags = FLAG_DATA_DESCRIPTOR | FLAG_UTF8;

        let mut extra = Vec::new();
        if use_zip64_lfh {
            // APPNOTE 4.3.9.2: ZIP64 extra field present in LFH signals 8-byte Data Descriptor sizes.
            extra.extend_from_slice(&ZIP64_EXTRA_TAG.to_le_bytes());
            extra.extend_from_slice(&16u16.to_le_bytes());
            extra.extend_from_slice(&0u64.to_le_bytes());
            extra.extend_from_slice(&0u64.to_le_bytes());
        }

        write_local_file_header(
            &mut self.out,
            version_needed,
            flags,
            method,
            0,
            0,
            0,
            name.as_bytes(),
            &extra,
        )?;

        let level = Compression::new(self.opts.compression_level);
        // Mark aborted until finish() cleanly completes the entry.
        self.aborted_entry = true;
        let sink = match method {
            ZipCompression::Stored => EntrySink::Stored(EntrySubCounter {
                out: &mut self.out,
                compressed_bytes: 0,
            }),
            ZipCompression::Deflate => EntrySink::Deflate(DeflateEncoder::new(
                EntrySubCounter {
                    out: &mut self.out,
                    compressed_bytes: 0,
                },
                level,
            )),
        };

        Ok(ZipEntryWriter {
            sink: Some(sink),
            entries: &mut self.entries,
            seen_names: &mut self.seen_names,
            aborted_flag: &mut self.aborted_entry,
            name: name.to_owned(),
            method,
            flags,
            local_header_offset,
            use_zip64_dd: use_zip64_lfh,
            crc: Crc32Hasher::new(),
            uncompressed_size: 0,
        })
    }

    /// Finalize the ZIP archive by emitting the Central Directory, optional ZIP64 EOCD +
    /// ZIP64 EOCD Locator, and standard EOCD, then flushing and returning `(W, summary)`.
    pub fn finish(mut self) -> Result<(W, ZipArchiveSummary)> {
        if self.aborted_entry {
            return Err(Hwp2xError::InvalidFormat(
                "Cannot finish StreamingZipWriter: an entry was dropped without calling finish()"
                    .to_string(),
            ));
        }

        let cd_offset = self.out.written;
        let mut any_entry_zip64 = self.opts.force_zip64;

        for entry in &self.entries {
            let need_uncomp64 = self.opts.force_zip64 || entry.uncompressed_size >= ZIP64_LIMIT_U32;
            let need_comp64 = self.opts.force_zip64 || entry.compressed_size >= ZIP64_LIMIT_U32;
            let need_off64 = self.opts.force_zip64 || entry.local_header_offset >= ZIP64_LIMIT_U32;
            let entry_zip64 = entry.lfh_used_zip64 || need_uncomp64 || need_comp64 || need_off64;
            if entry_zip64 {
                any_entry_zip64 = true;
            }

            let mut extra = Vec::new();
            if need_uncomp64 || need_comp64 || need_off64 {
                let payload_len = (usize::from(need_uncomp64)
                    + usize::from(need_comp64)
                    + usize::from(need_off64))
                    * 8;
                extra.extend_from_slice(&ZIP64_EXTRA_TAG.to_le_bytes());
                extra.extend_from_slice(&(payload_len as u16).to_le_bytes());
                if need_uncomp64 {
                    extra.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
                }
                if need_comp64 {
                    extra.extend_from_slice(&entry.compressed_size.to_le_bytes());
                }
                if need_off64 {
                    extra.extend_from_slice(&entry.local_header_offset.to_le_bytes());
                }
            }

            let ver_needed = if entry_zip64 {
                VERSION_ZIP64
            } else {
                VERSION_DEFLATE
            };
            let ver_made_by = VERSION_MADE_BY_UNIX_SHIFT | ver_needed;
            let comp32 = if need_comp64 {
                ZIP64_LIMIT_U32 as u32
            } else {
                entry.compressed_size as u32
            };
            let uncomp32 = if need_uncomp64 {
                ZIP64_LIMIT_U32 as u32
            } else {
                entry.uncompressed_size as u32
            };
            let off32 = if need_off64 {
                ZIP64_LIMIT_U32 as u32
            } else {
                entry.local_header_offset as u32
            };

            let name_bytes = entry.name.as_bytes();
            let mut hdr = [0u8; 46];
            hdr[0..4].copy_from_slice(&SIG_CENTRAL_DIR_HEADER.to_le_bytes());
            hdr[4..6].copy_from_slice(&ver_made_by.to_le_bytes());
            hdr[6..8].copy_from_slice(&ver_needed.to_le_bytes());
            hdr[8..10].copy_from_slice(&entry.flags.to_le_bytes());
            hdr[10..12].copy_from_slice(&entry.method.method_id().to_le_bytes());
            hdr[12..14].copy_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
            hdr[14..16].copy_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
            hdr[16..20].copy_from_slice(&entry.crc32.to_le_bytes());
            hdr[20..24].copy_from_slice(&comp32.to_le_bytes());
            hdr[24..28].copy_from_slice(&uncomp32.to_le_bytes());
            hdr[28..30].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            hdr[30..32].copy_from_slice(&(extra.len() as u16).to_le_bytes());
            // comment_len (32..34), disk_start (34..36), internal_attr (36..38) = 0
            hdr[38..42].copy_from_slice(&UNIX_FILE_ATTR_0644.to_le_bytes());
            hdr[42..46].copy_from_slice(&off32.to_le_bytes());

            self.out.write_all_counted(&hdr)?;
            self.out.write_all_counted(name_bytes)?;
            if !extra.is_empty() {
                self.out.write_all_counted(&extra)?;
            }
        }

        let cd_size = self.out.written - cd_offset;
        let entry_count = self.entries.len();
        let need_zip64_eocd = self.opts.force_zip64
            || entry_count >= ZIP64_LIMIT_U16
            || cd_size >= ZIP64_LIMIT_U32
            || cd_offset >= ZIP64_LIMIT_U32;

        if need_zip64_eocd {
            let zip64_eocd_offset = self.out.written;

            // ZIP64 End of Central Directory Record (56 bytes)
            let mut z64 = [0u8; 56];
            z64[0..4].copy_from_slice(&SIG_ZIP64_EOCD.to_le_bytes());
            z64[4..12].copy_from_slice(&44u64.to_le_bytes());
            z64[12..14]
                .copy_from_slice(&(VERSION_MADE_BY_UNIX_SHIFT | VERSION_ZIP64).to_le_bytes());
            z64[14..16].copy_from_slice(&VERSION_ZIP64.to_le_bytes());
            // disk numbers (16..24) = 0
            z64[24..32].copy_from_slice(&(entry_count as u64).to_le_bytes());
            z64[32..40].copy_from_slice(&(entry_count as u64).to_le_bytes());
            z64[40..48].copy_from_slice(&cd_size.to_le_bytes());
            z64[48..56].copy_from_slice(&cd_offset.to_le_bytes());
            self.out.write_all_counted(&z64)?;

            // ZIP64 End of Central Directory Locator (20 bytes)
            let mut loc = [0u8; 20];
            loc[0..4].copy_from_slice(&SIG_ZIP64_EOCD_LOCATOR.to_le_bytes());
            // disk with start of ZIP64 EOCD (4..8) = 0
            loc[8..16].copy_from_slice(&zip64_eocd_offset.to_le_bytes());
            loc[16..20].copy_from_slice(&1u32.to_le_bytes());
            self.out.write_all_counted(&loc)?;
        }

        // Standard End of Central Directory Record (22 bytes)
        let eocd_entries = entry_count.min(ZIP64_LIMIT_U16) as u16;
        let eocd_cd_size = cd_size.min(ZIP64_LIMIT_U32) as u32;
        let eocd_cd_offset = cd_offset.min(ZIP64_LIMIT_U32) as u32;
        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&SIG_EOCD.to_le_bytes());
        // disk_num (4..6), cd_disk (6..8) = 0
        eocd[8..10].copy_from_slice(&eocd_entries.to_le_bytes());
        eocd[10..12].copy_from_slice(&eocd_entries.to_le_bytes());
        eocd[12..16].copy_from_slice(&eocd_cd_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&eocd_cd_offset.to_le_bytes());
        // comment_len (20..22) = 0
        self.out.write_all_counted(&eocd)?;

        self.out
            .flush()
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Streaming ZIP flush failed: {e}")))?;

        let summary = ZipArchiveSummary {
            entry_count,
            total_bytes_written: self.out.written,
            central_directory_offset: cd_offset,
            central_directory_size: cd_size,
            used_zip64: any_entry_zip64 || need_zip64_eocd,
        };
        Ok((self.out.inner, summary))
    }
}

#[allow(clippy::too_many_arguments)]
fn write_local_file_header<W: Write>(
    out: &mut CountingWriter<W>,
    version_needed: u16,
    flags: u16,
    method: ZipCompression,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    name_bytes: &[u8],
    extra: &[u8],
) -> Result<()> {
    let mut hdr = [0u8; 30];
    hdr[0..4].copy_from_slice(&SIG_LOCAL_FILE_HEADER.to_le_bytes());
    hdr[4..6].copy_from_slice(&version_needed.to_le_bytes());
    hdr[6..8].copy_from_slice(&flags.to_le_bytes());
    hdr[8..10].copy_from_slice(&method.method_id().to_le_bytes());
    hdr[10..12].copy_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
    hdr[12..14].copy_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
    hdr[14..18].copy_from_slice(&crc32.to_le_bytes());
    hdr[18..22].copy_from_slice(&compressed_size.to_le_bytes());
    hdr[22..26].copy_from_slice(&uncompressed_size.to_le_bytes());
    hdr[26..28].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    hdr[28..30].copy_from_slice(&(extra.len() as u16).to_le_bytes());

    out.write_all_counted(&hdr)?;
    out.write_all_counted(name_bytes)?;
    if !extra.is_empty() {
        out.write_all_counted(extra)?;
    }
    Ok(())
}

enum EntrySink<'a, W: Write> {
    Stored(EntrySubCounter<'a, W>),
    Deflate(DeflateEncoder<EntrySubCounter<'a, W>>),
}

/// Active streaming entry writer implementing `std::io::Write`.
///
/// Streams data directly to the underlying writer while updating a live IEEE CRC32 and
/// exact compressed/uncompressed byte counters. Call [`Self::finish`] to emit the Data
/// Descriptor and commit the entry to the Central Directory.
pub struct ZipEntryWriter<'a, W: Write> {
    sink: Option<EntrySink<'a, W>>,
    entries: &'a mut Vec<CentralDirEntry>,
    seen_names: &'a mut HashSet<String>,
    aborted_flag: &'a mut bool,
    name: String,
    method: ZipCompression,
    flags: u16,
    local_header_offset: u64,
    use_zip64_dd: bool,
    crc: Crc32Hasher,
    uncompressed_size: u64,
}

impl<W: Write> Write for ZipEntryWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let sink = self
            .sink
            .as_mut()
            .ok_or_else(|| io::Error::other("ZIP entry already finished"))?;
        let n = match sink {
            EntrySink::Stored(counter) => counter.write(buf)?,
            EntrySink::Deflate(encoder) => encoder.write(buf)?,
        };
        self.crc.update(&buf[..n]);
        self.uncompressed_size = self.uncompressed_size.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        match self.sink.as_mut() {
            Some(EntrySink::Stored(counter)) => counter.flush(),
            Some(EntrySink::Deflate(encoder)) => encoder.flush(),
            None => Ok(()),
        }
    }
}

impl<W: Write> ZipEntryWriter<'_, W> {
    /// Finalize this entry, flushing compressed streams, writing the Data Descriptor, and
    /// registering the entry in the Central Directory.
    pub fn finish(mut self) -> Result<ZipEntryStats> {
        let sink = self
            .sink
            .take()
            .ok_or_else(|| Hwp2xError::InvalidFormat("ZIP entry already finished".to_string()))?;

        let (out, compressed_size) = match sink {
            EntrySink::Stored(counter) => (counter.out, counter.compressed_bytes),
            EntrySink::Deflate(encoder) => {
                let counter = encoder.finish().map_err(|e| {
                    Hwp2xError::InvalidFormat(format!("ZIP deflate finish failed: {e}"))
                })?;
                (counter.out, counter.compressed_bytes)
            }
        };

        let crc32 = self.crc.finalize();
        let uncompressed_size = self.uncompressed_size;

        if !self.use_zip64_dd
            && (compressed_size >= ZIP64_LIMIT_U32 || uncompressed_size >= ZIP64_LIMIT_U32)
        {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Streaming ZIP entry '{}' exceeded 4 GiB without ZIP64 enabled; use start_entry_with_zip64 or StreamingZipOptions::force_zip64",
                self.name
            )));
        }

        // Write Data Descriptor (16 bytes for standard ZIP, 24 bytes for ZIP64).
        if self.use_zip64_dd {
            let mut dd = [0u8; 24];
            dd[0..4].copy_from_slice(&SIG_DATA_DESCRIPTOR.to_le_bytes());
            dd[4..8].copy_from_slice(&crc32.to_le_bytes());
            dd[8..16].copy_from_slice(&compressed_size.to_le_bytes());
            dd[16..24].copy_from_slice(&uncompressed_size.to_le_bytes());
            out.write_all_counted(&dd)?;
        } else {
            let mut dd = [0u8; 16];
            dd[0..4].copy_from_slice(&SIG_DATA_DESCRIPTOR.to_le_bytes());
            dd[4..8].copy_from_slice(&crc32.to_le_bytes());
            dd[8..12].copy_from_slice(&(compressed_size as u32).to_le_bytes());
            dd[12..16].copy_from_slice(&(uncompressed_size as u32).to_le_bytes());
            out.write_all_counted(&dd)?;
        }

        self.seen_names.insert(self.name.clone());
        self.entries.push(CentralDirEntry {
            name: self.name.clone(),
            method: self.method,
            flags: self.flags,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset: self.local_header_offset,
            lfh_used_zip64: self.use_zip64_dd,
        });
        *self.aborted_flag = false;

        Ok(ZipEntryStats {
            name: self.name,
            method: self.method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset: self.local_header_offset,
            used_zip64: self.use_zip64_dd || self.local_header_offset >= ZIP64_LIMIT_U32,
        })
    }
}

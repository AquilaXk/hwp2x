//! Corrupt & truncated container recovery engine for HWP 5.0 (CFB), HWPX (ZIP), and HML (XML).
//!
//! Recovers readable sections, paragraphs, and tables when standard container parsing fails due to:
//! - Truncated HWP 5.0 CFB files (broken FAT / MiniFAT chains, missing directory sectors)
//! - Partial or truncated raw-deflate / zlib streams (streaming inflate prefix capture)
//! - Missing or corrupted HWP 5.0 `DocInfo` / HWPX `Contents/header.xml` (graceful default style fallback)
//! - Truncated or damaged-Central-Directory HWPX ZIP archives (Local File Header `PK\x03\x04` signature scan)
//! - Truncated or malformed HML XML files (unclosed tags, illegal XML 1.0 control characters)

use crate::error::{Hwp2xError, Result};
use crate::model::{
    DocInfo, Document, DocumentFormat, DocumentSummary, DocumentVersion, Paragraph, Run, Section,
    Table, TableCell, TableRow,
};
use crate::parser::compat::fingerprint::{DetectedFormat, find_subslice, fingerprint_bytes};
use crate::parser::hwp5::crypto::decrypt_distribution_stream;
use crate::parser::hwp5::docinfo::parse_doc_info_lossless;
use crate::parser::hwp5::header::{HWP5_SIGNATURE, parse_model_file_header};
use crate::parser::hwp5::lenient_cfb::LenientCfb;
use crate::parser::hwp5::record::{
    MAX_DECOMPRESSED_STREAM_BYTES, RecordCursor, decode_utf16le, decode_utf16le_into,
    find_next_ctrl_utf16le_bytes, looks_like_record_stream, read_u16_le, read_u32_le, tags,
};
use crate::parser::hwp5::section::parse_section_with_bin_data;
use crate::parser::hwpx::header::parse_header_xml;
use crate::parser::hwpx::section::parse_section_xml;
use crate::parser::parse_bytes;
use crate::units::HwpUnit;
use flate2::{Decompress, FlushDecompress, Status};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const ZIP_LOCAL_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const MAX_REG_SECT: u32 = 0xFFFF_FFFA;
const END_OF_CHAIN: u32 = 0xFFFF_FFFE;

/// Options controlling bounds and behavior of [`recover_document_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryOptions {
    /// Maximum decompressed bytes per recovered stream (default 32 MiB).
    pub max_stream_bytes: usize,
    /// Whether to try normal strict parsing first before invoking salvage scanners.
    pub try_normal_parse_first: bool,
    /// Whether to salvage `PrvText` as a fallback section if no body sections can be recovered.
    pub allow_prvtext_fallback: bool,
}

impl Default for RecoveryOptions {
    fn default() -> Self {
        Self {
            max_stream_bytes: 32 * 1024 * 1024,
            try_normal_parse_first: true,
            allow_prvtext_fallback: true,
        }
    }
}

/// Strategy used to recover the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RecoveryStrategy {
    NormalParse,
    Hwp5TruncatedCfb,
    Hwp5SectorScan,
    HwpxLocalHeaderScan,
    HmlSalvageXml,
    PrvTextFallback,
}

/// Structured warning emitted during container or stream recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryWarning {
    pub code: String,
    pub stream: Option<String>,
    pub message: String,
    pub offset: Option<usize>,
}

/// Structured report describing everything recovered, skipped, or repaired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub detected_format: DetectedFormat,
    pub strategy: RecoveryStrategy,
    pub recovered_sections: usize,
    pub recovered_paragraphs: usize,
    pub docinfo_fallback_used: bool,
    pub skipped_corrupt_streams: Vec<String>,
    pub partial_deflate_streams: Vec<String>,
    pub warnings: Vec<RecoveryWarning>,
}

impl RecoveryReport {
    pub fn new(detected_format: DetectedFormat, strategy: RecoveryStrategy) -> Self {
        Self {
            detected_format,
            strategy,
            recovered_sections: 0,
            recovered_paragraphs: 0,
            docinfo_fallback_used: false,
            skipped_corrupt_streams: Vec::new(),
            partial_deflate_streams: Vec::new(),
            warnings: Vec::new(),
        }
    }

    pub fn is_clean(&self) -> bool {
        self.strategy == RecoveryStrategy::NormalParse
            && !self.docinfo_fallback_used
            && self.skipped_corrupt_streams.is_empty()
            && self.partial_deflate_streams.is_empty()
            && self.warnings.is_empty()
    }

    fn warn(
        &mut self,
        code: impl Into<String>,
        stream: Option<String>,
        message: impl Into<String>,
        offset: Option<usize>,
    ) {
        self.warnings.push(RecoveryWarning {
            code: code.into(),
            stream,
            message: message.into(),
            offset,
        });
    }
}

/// Attempt to recover a readable [`Document`] and [`RecoveryReport`] from a valid, truncated,
/// or partially corrupted HWP 5.0, HWPX, or HML byte buffer.
pub fn recover_document(bytes: &[u8]) -> Result<(Document, RecoveryReport)> {
    recover_document_with_options(bytes, &RecoveryOptions::default())
}

/// Configurable variant of [`recover_document`].
pub fn recover_document_with_options(
    bytes: &[u8],
    options: &RecoveryOptions,
) -> Result<(Document, RecoveryReport)> {
    if bytes.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Cannot recover document from empty byte slice".to_string(),
        ));
    }

    let fp = fingerprint_bytes(bytes);

    if options.try_normal_parse_first
        && let Ok(doc) = parse_bytes(bytes)
    {
        let mut report = RecoveryReport::new(fp.format, RecoveryStrategy::NormalParse);
        report.recovered_sections = doc.sections.len();
        report.recovered_paragraphs = doc.sections.iter().map(|s| s.paragraphs.len()).sum();
        return Ok((doc, report));
    }

    // Dispatch recovery by detected format or container magic.
    if fp.format == DetectedFormat::Hwp5
        || (bytes.len() >= 8 && bytes[..8] == OLE2_MAGIC)
        || find_subslice(&bytes[..bytes.len().min(4096)], HWP5_SIGNATURE).is_some()
    {
        return recover_hwp5(bytes, options);
    }

    if fp.format == DetectedFormat::Hwpx
        || fp.format == DetectedFormat::ZipArchive
        || (bytes.len() >= 4 && bytes[..4] == ZIP_LOCAL_MAGIC)
        || find_subslice(&bytes[..bytes.len().min(1024)], &ZIP_LOCAL_MAGIC).is_some()
    {
        return recover_hwpx(bytes, options);
    }

    if fp.format == DetectedFormat::Hml
        || fp.format == DetectedFormat::XmlOther
        || looks_like_truncated_hml(bytes)
    {
        return recover_hml(bytes);
    }

    Err(Hwp2xError::InvalidFormat(format!(
        "Recovery unsupported for unrecognized container format {:?}",
        fp.format
    )))
}

// ── Streaming Inflate Prefix Capture ────────────────────────────────────────

/// Low-level streaming inflate that captures EVERY valid uncompressed prefix byte from a
/// truncated or mid-stream-corrupted raw-deflate or zlib stream.
///
/// Returns `(decompressed_bytes, was_partial_or_truncated)`.
pub fn inflate_prefix_salvage(raw: &[u8], max_bytes: usize) -> (Vec<u8>, bool) {
    if raw.is_empty() {
        return (Vec::new(), false);
    }
    let raw_attempt = run_streaming_decompress(raw, false, max_bytes);
    if !raw_attempt.0.is_empty() && !raw_attempt.1 {
        return raw_attempt;
    }
    let zlib_attempt = run_streaming_decompress(raw, true, max_bytes);
    if !zlib_attempt.0.is_empty() && !zlib_attempt.1 {
        return zlib_attempt;
    }
    if raw_attempt.0.len() >= zlib_attempt.0.len() && !raw_attempt.0.is_empty() {
        raw_attempt
    } else if !zlib_attempt.0.is_empty() {
        zlib_attempt
    } else {
        (Vec::new(), true)
    }
}

fn run_streaming_decompress(raw: &[u8], zlib_header: bool, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut dec = Decompress::new(zlib_header);
    let mut out = Vec::with_capacity(raw.len().saturating_mul(2).min(max_bytes).min(65_536));
    let mut in_pos = 0usize;
    let mut chunk = [0u8; 4096];
    let mut partial = false;

    loop {
        if out.len() >= max_bytes {
            partial = true;
            break;
        }
        let before_in = dec.total_in();
        let before_out = dec.total_out();
        let avail_out = chunk.len().min(max_bytes - out.len());
        let res = dec.decompress(
            &raw[in_pos..],
            &mut chunk[..avail_out],
            FlushDecompress::Sync,
        );
        let consumed = (dec.total_in() - before_in) as usize;
        let produced = (dec.total_out() - before_out) as usize;
        if produced > 0 {
            out.extend_from_slice(&chunk[..produced]);
        }
        in_pos = in_pos.saturating_add(consumed).min(raw.len());

        match res {
            Ok(Status::StreamEnd) => break,
            Ok(Status::Ok) | Ok(Status::BufError) => {
                if consumed == 0 && produced == 0 {
                    // Input ended before deflate end-of-stream marker -> truncated prefix captured!
                    partial = true;
                    break;
                }
            }
            Err(_) => {
                partial = true;
                break;
            }
        }
    }

    (out, partial)
}

// ── HWP 5.0 Corrupt / Truncated CFB Recovery ────────────────────────────────

/// Salvage an HWP 5.0 document from a truncated or structurally damaged CFB container.
pub fn recover_hwp5(bytes: &[u8], options: &RecoveryOptions) -> Result<(Document, RecoveryReport)> {
    let mut report = RecoveryReport::new(DetectedFormat::Hwp5, RecoveryStrategy::Hwp5TruncatedCfb);
    let max_stream = options.max_stream_bytes.min(MAX_DECOMPRESSED_STREAM_BYTES);

    // 1. Collect candidate streams from `LenientCfb` AND/OR our deep sector-level CFB salvager.
    let mut salvaged_streams: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut used_sector_scan = false;

    if let Ok(lcfb) = LenientCfb::parse(bytes) {
        for path in lcfb.stream_paths() {
            if let Some(data) = lcfb.read_stream(&path) {
                salvaged_streams.insert(path.trim_start_matches('/').to_string(), data);
            }
        }
    }

    // If LenientCfb failed or missed BodyText sections (e.g. broken FAT/MiniFAT chain),
    // run our deep sector-level directory scanner with contiguous-sector fallback!
    let has_any_section = salvaged_streams.keys().any(|k| {
        let l = k.to_ascii_lowercase();
        l.contains("section")
    });
    if salvaged_streams.is_empty() || !has_any_section {
        used_sector_scan = true;
        let deep = salvage_cfb_streams_deep(bytes, max_stream, &mut report);
        for (k, v) in deep {
            salvaged_streams
                .entry(k)
                .and_modify(|existing| {
                    if v.len() > existing.len() {
                        *existing = v.clone();
                    }
                })
                .or_insert(v);
        }
    }

    if used_sector_scan {
        report.strategy = RecoveryStrategy::Hwp5SectorScan;
    }

    // 2. Parse FileHeader (or fallback to defaults if missing/truncated).
    let mut compressed = true;
    let mut is_distribution = false;
    let mut version = DocumentVersion::default();

    let fh_bytes = find_stream_ci(&salvaged_streams, "fileheader")
        .map(|(_, d)| d.as_slice())
        .or_else(|| {
            let scan_end = bytes.len().min(32 * 1024);
            find_subslice(&bytes[..scan_end], HWP5_SIGNATURE)
                .map(|off| &bytes[off..bytes.len().min(off + 256)])
        });

    if let Some(raw_fh) = fh_bytes
        && let Ok(fh) = parse_model_file_header(raw_fh)
    {
        compressed = fh.is_compressed();
        is_distribution = fh.is_distribution();
        version = fh.version;
        if fh.is_encrypted() {
            return Err(Hwp2xError::Unsupported(
                "PasswordRequired: Cannot recover encrypted HWP 5.0 document without password"
                    .to_string(),
            ));
        }
    } else {
        report.warn(
            "HWP5_MISSING_FILEHEADER",
            Some("FileHeader".to_string()),
            "FileHeader stream missing or truncated; assuming compressed HWP 5.0",
            None,
        );
    }

    // 3. Parse DocInfo (fallback to `DocInfo::default()` if missing or corrupted!).
    let doc_info = if let Some((name, raw_di)) = find_stream_ci(&salvaged_streams, "docinfo") {
        let (di_bytes, was_partial) = decode_hwp5_stream_salvage(raw_di, compressed, max_stream);
        if was_partial {
            report.partial_deflate_streams.push(name.to_string());
            report.warn(
                "HWP5_PARTIAL_DOCINFO",
                Some(name.to_string()),
                format!(
                    "DocInfo stream truncated; recovered {} bytes prefix",
                    di_bytes.len()
                ),
                None,
            );
        }
        if di_bytes.is_empty() {
            report.docinfo_fallback_used = true;
            report.skipped_corrupt_streams.push(name.to_string());
            report.warn(
                "HWP5_DOCINFO_FALLBACK",
                Some(name.to_string()),
                "Corrupted DocInfo produced zero decompressed bytes; fell back to default styles",
                None,
            );
            DocInfo::default()
        } else {
            match parse_doc_info_lossless(&di_bytes) {
                Ok(parsed) => parsed.doc_info,
                Err(e) => {
                    report.docinfo_fallback_used = true;
                    report.skipped_corrupt_streams.push(name.to_string());
                    report.warn(
                        "HWP5_DOCINFO_FALLBACK",
                        Some(name.to_string()),
                        format!("Corrupted DocInfo ({e}); fell back to default styles"),
                        None,
                    );
                    DocInfo::default()
                }
            }
        }
    } else {
        report.docinfo_fallback_used = true;
        report.warn(
            "HWP5_DOCINFO_MISSING",
            Some("DocInfo".to_string()),
            "DocInfo stream missing; fell back to default styles",
            None,
        );
        DocInfo::default()
    };

    // 4. Locate & sort all candidate section streams (`BodyText/Section*`, `ViewText/Section*`, or orphan `Section*`).
    let mut section_candidates: Vec<(usize, String, bool, &Vec<u8>)> = Vec::new();
    for (name, data) in &salvaged_streams {
        let lower = name.to_ascii_lowercase();
        let is_view = lower.starts_with("viewtext/section");
        let is_body = lower.starts_with("bodytext/section");
        let is_orphan = !is_view && !is_body && lower.starts_with("section");
        if (is_distribution && is_view) || (!is_distribution && is_body) || is_orphan {
            let idx = extract_trailing_index(&lower).unwrap_or(section_candidates.len());
            section_candidates.push((idx, name.clone(), is_view, data));
        }
    }
    // If distribution flag wasn't set in a missing FileHeader, still try ViewText if BodyText is absent.
    if section_candidates.is_empty() {
        for (name, data) in &salvaged_streams {
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("viewtext/section") {
                let idx = extract_trailing_index(&lower).unwrap_or(section_candidates.len());
                section_candidates.push((idx, name.clone(), true, data));
            }
        }
    }
    section_candidates.sort_by_key(|(idx, name, _, _)| (*idx, name.clone()));

    let mut sections: Vec<Section> = Vec::new();
    for (seq_idx, (_parsed_idx, name, is_view, raw_sec)) in
        section_candidates.into_iter().enumerate()
    {
        let decrypted: Vec<u8> = if is_view {
            match decrypt_distribution_stream(raw_sec) {
                Ok(d) => d,
                Err(e) => {
                    report.skipped_corrupt_streams.push(name.clone());
                    report.warn(
                        "HWP5_VIEWTEXT_DECRYPT_FAILED",
                        Some(name),
                        format!("Failed to decrypt ViewText stream: {e}"),
                        None,
                    );
                    continue;
                }
            }
        } else {
            raw_sec.clone()
        };

        let (plain, was_partial) = decode_hwp5_stream_salvage(&decrypted, compressed, max_stream);
        if was_partial {
            report.partial_deflate_streams.push(name.clone());
            report.warn(
                "HWP5_PARTIAL_SECTION_DEFLATE",
                Some(name.clone()),
                format!(
                    "Truncated deflate stream in {name}; recovered {} uncompressed bytes",
                    plain.len()
                ),
                None,
            );
        }

        if plain.is_empty() {
            report.skipped_corrupt_streams.push(name.clone());
            report.warn(
                "HWP5_EMPTY_SECTION_STREAM",
                Some(name),
                "Section stream could not be decompressed",
                None,
            );
            continue;
        }

        // First try full section parser; if it yields no text (e.g. broken tree nesting)
        // fall back to linear record-level paragraph salvage!
        let section = match parse_section_with_bin_data(seq_idx, &plain, &doc_info.bin_data) {
            Ok(sec) if section_has_non_empty_text(&sec) => sec,
            _ => {
                let salvaged = salvage_hwp5_records_linear(seq_idx, &plain);
                if section_has_non_empty_text(&salvaged) {
                    report.warn(
                        "HWP5_LINEAR_RECORD_SALVAGE",
                        Some(name),
                        "Used linear PARA_TEXT record scanner after structural section parse failure",
                        None,
                    );
                    salvaged
                } else {
                    report.skipped_corrupt_streams.push(name.clone());
                    report.warn(
                        "HWP5_SECTION_UNREADABLE",
                        Some(name),
                        "No readable paragraphs recovered from section stream",
                        None,
                    );
                    continue;
                }
            }
        };
        sections.push(section);
    }

    // 5. Fallback: if no sections recovered from CFB directory, try PrvText or raw sector scan!
    if sections.is_empty()
        && options.allow_prvtext_fallback
        && let Some((name, prv_raw)) = find_stream_ci(&salvaged_streams, "prvtext")
    {
        let text = decode_utf16le(prv_raw).trim_matches('\0').to_string();
        if !text.trim().is_empty() {
            let mut sec = Section::new(0);
            for line in text.lines() {
                sec.paragraphs.push(Paragraph::from_text(line));
            }
            sections.push(sec);
            report.strategy = RecoveryStrategy::PrvTextFallback;
            report.warn(
                "HWP5_PRVTEXT_FALLBACK",
                Some(name.to_string()),
                "Body sections unrecoverable; salvaged text from PrvText preview stream",
                None,
            );
        }
    }

    if sections.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Unable to recover any readable sections from corrupt HWP 5.0 container".to_string(),
        ));
    }

    report.recovered_sections = sections.len();
    report.recovered_paragraphs = sections.iter().map(|s| s.paragraphs.len()).sum();

    let doc = Document {
        format: DocumentFormat::Hwp5,
        version,
        summary: DocumentSummary::default(),
        doc_info,
        sections,
        unsupported_elements: Vec::new(),
    };
    Ok((doc, report))
}

fn decode_hwp5_stream_salvage(raw: &[u8], compressed: bool, max_bytes: usize) -> (Vec<u8>, bool) {
    if !compressed {
        return (raw[..raw.len().min(max_bytes)].to_vec(), false);
    }
    let (inflated, partial) = inflate_prefix_salvage(raw, max_bytes);
    if !inflated.is_empty() {
        return (inflated, partial);
    }
    if looks_like_record_stream(raw) {
        return (raw[..raw.len().min(max_bytes)].to_vec(), false);
    }
    (Vec::new(), true)
}

/// Deep sector-level CFB salvager that handles broken FAT chains, truncated MiniFATs,
/// and corrupted directory entry links by scanning all 512B/4096B sectors for valid
/// 128-byte CFB directory entries and reading their payloads with contiguous fallback.
fn salvage_cfb_streams_deep(
    bytes: &[u8],
    max_stream_bytes: usize,
    report: &mut RecoveryReport,
) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    if bytes.len() < 512 {
        return out;
    }

    let major_version = read_u16_le(bytes, 26).unwrap_or(3);
    let raw_shift = read_u16_le(bytes, 30).unwrap_or(9);
    let sector_shift = if (6..=16).contains(&raw_shift) {
        raw_shift
    } else if major_version == 4 {
        12
    } else {
        9
    };
    let sector_size = 1usize << sector_shift;
    let header_size = sector_size.max(512);
    let raw_mini_shift = read_u16_le(bytes, 32).unwrap_or(6);
    let mini_shift = if (3..=sector_shift).contains(&raw_mini_shift) {
        raw_mini_shift
    } else {
        6
    };
    let mini_sector_size = 1usize << mini_shift;
    let mini_cutoff = u64::from(read_u32_le(bytes, 56).unwrap_or(4096));
    let first_minifat_sector = read_u32_le(bytes, 60).unwrap_or(END_OF_CHAIN);

    // Best-effort FAT assembly from header DIFAT (tolerating missing/truncated FAT sectors).
    let entries_per_sector = sector_size / 4;
    let mut fat: Vec<u32> = Vec::new();
    for i in 0..109 {
        let sid = read_u32_le(bytes, 76 + i * 4).unwrap_or(0xFFFF_FFFF);
        if sid > MAX_REG_SECT {
            continue;
        }
        let Some(sec) = sector_slice_opt(bytes, header_size, sector_size, sid) else {
            continue;
        };
        for j in 0..entries_per_sector {
            fat.push(read_u32_le(sec, j * 4).unwrap_or(END_OF_CHAIN));
        }
    }

    // Scan every 128-byte aligned slot after the header for plausible CFB directory entries.
    #[derive(Clone)]
    struct SalvagedDirEnt {
        name: String,
        start_sector: u32,
        stream_size: u64,
    }

    let mut found_entries: Vec<SalvagedDirEnt> = Vec::new();
    let mut root_ent: Option<SalvagedDirEnt> = None;

    let mut pos = header_size;
    while pos + 128 <= bytes.len() {
        let e = &bytes[pos..pos + 128];
        let obj_type = e[66];
        let color = e[67];
        let name_len = usize::from(read_u16_le(e, 64).unwrap_or(0));
        if matches!(obj_type, 2 | 5)
            && (color == 0 || color == 1)
            && (4..=64).contains(&name_len)
            && (name_len & 1) == 0
        {
            // Last UTF-16 unit of directory name must be NUL (0x0000).
            let last_u = read_u16_le(e, name_len - 2).unwrap_or(1);
            if last_u == 0 {
                let decoded = decode_utf16le(&e[..name_len - 2]);
                if !decoded.is_empty() && is_plausible_hwp_stream_name(&decoded) {
                    let start_sector = read_u32_le(e, 116).unwrap_or(END_OF_CHAIN);
                    let size_lo = u64::from(read_u32_le(e, 120).unwrap_or(0));
                    let size_hi = u64::from(read_u32_le(e, 124).unwrap_or(0));
                    let stream_size = if major_version == 3 {
                        size_lo
                    } else {
                        size_lo | (size_hi << 32)
                    };
                    let ent = SalvagedDirEnt {
                        name: decoded,
                        start_sector,
                        stream_size,
                    };
                    if obj_type == 5 && root_ent.is_none() {
                        root_ent = Some(ent);
                    } else if obj_type == 2 {
                        found_entries.push(ent);
                    }
                }
            }
        }
        pos += 128;
    }

    // Build best-effort mini-stream and mini-FAT.
    let minifat_bytes = if first_minifat_sector <= MAX_REG_SECT {
        read_fat_with_contiguous_fallback(
            bytes,
            header_size,
            sector_size,
            &fat,
            first_minifat_sector,
            sector_size * 8,
        )
    } else {
        Vec::new()
    };
    let mut minifat: Vec<u32> = Vec::with_capacity(minifat_bytes.len() / 4);
    for chunk in minifat_bytes.as_chunks::<4>().0 {
        minifat.push(u32::from_le_bytes(*chunk));
    }

    let mini_stream = if let Some(ref root) = root_ent
        && root.start_sector <= MAX_REG_SECT
        && root.stream_size > 0
    {
        let cap = (root.stream_size as usize).min(max_stream_bytes);
        read_fat_with_contiguous_fallback(
            bytes,
            header_size,
            sector_size,
            &fat,
            root.start_sector,
            cap,
        )
    } else {
        Vec::new()
    };

    for ent in found_entries {
        if ent.stream_size == 0 || ent.start_sector > MAX_REG_SECT {
            continue;
        }
        let target_len = (ent.stream_size as usize).min(max_stream_bytes);
        let data = if ent.stream_size < mini_cutoff && !mini_stream.is_empty() {
            read_mini_with_contiguous_fallback(
                &mini_stream,
                mini_sector_size,
                &minifat,
                ent.start_sector,
                target_len,
            )
        } else {
            read_fat_with_contiguous_fallback(
                bytes,
                header_size,
                sector_size,
                &fat,
                ent.start_sector,
                target_len,
            )
        };
        if !data.is_empty() {
            let key = if ent.name.to_ascii_lowercase().starts_with("section") {
                format!("BodyText/{}", ent.name)
            } else {
                ent.name.clone()
            };
            if data.len() < target_len {
                report.warn(
                    "CFB_STREAM_TRUNCATED",
                    Some(key.clone()),
                    format!(
                        "Stream {} truncated ({} of {} declared bytes salvaged)",
                        key,
                        data.len(),
                        target_len
                    ),
                    None,
                );
            }
            out.entry(key)
                .and_modify(|existing: &mut Vec<u8>| {
                    if data.len() > existing.len() {
                        *existing = data.clone();
                    }
                })
                .or_insert(data);
        }
    }

    out
}

fn is_plausible_hwp_stream_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower == "root entry"
        || lower == "fileheader"
        || lower == "docinfo"
        || lower == "prvtext"
        || lower == "prvimage"
        || lower.starts_with("section")
    {
        return true;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ' | '\u{0005}'))
}

#[inline]
fn sector_slice_opt(
    bytes: &[u8],
    header_size: usize,
    sector_size: usize,
    sid: u32,
) -> Option<&[u8]> {
    let start = header_size.checked_add((sid as usize).checked_mul(sector_size)?)?;
    if start >= bytes.len() {
        return None;
    }
    let end = start.saturating_add(sector_size).min(bytes.len());
    Some(&bytes[start..end])
}

/// Follow FAT chain when valid; if the FAT entry is missing/corrupted before `expected_len`
/// is reached, continue sequentially across adjacent sectors until `expected_len` or EOF.
fn read_fat_with_contiguous_fallback(
    bytes: &[u8],
    header_size: usize,
    sector_size: usize,
    fat: &[u32],
    start_sector: u32,
    expected_len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(expected_len.min(65_536));
    let mut visited = HashSet::new();
    let mut cur = start_sector;

    while cur <= MAX_REG_SECT && visited.insert(cur) && out.len() < expected_len {
        let Some(sec) = sector_slice_opt(bytes, header_size, sector_size, cur) else {
            break;
        };
        let take = sec.len().min(expected_len - out.len());
        out.extend_from_slice(&sec[..take]);
        if out.len() >= expected_len {
            break;
        }
        let next = fat.get(cur as usize).copied().unwrap_or(0xFFFF_FFFF);
        if next <= MAX_REG_SECT && !visited.contains(&next) {
            cur = next;
        } else if next == END_OF_CHAIN {
            // If the chain ended early well short of expected_len due to a damaged FAT,
            // fall back to sequential sector reading only when FAT was clearly incomplete.
            if (cur as usize) >= fat.len() {
                cur = cur.saturating_add(1);
            } else {
                break;
            }
        } else {
            // Unallocated / corrupt FAT slot (0xFFFFFFFF / 0xFFFFFFFD / cycle): try contiguous sector.
            cur = cur.saturating_add(1);
        }
    }
    out
}

fn read_mini_with_contiguous_fallback(
    mini_stream: &[u8],
    mini_sector_size: usize,
    minifat: &[u32],
    start_sector: u32,
    expected_len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(expected_len.min(4096));
    let mut visited = HashSet::new();
    let mut cur = start_sector;

    while cur <= MAX_REG_SECT && visited.insert(cur) && out.len() < expected_len {
        let Some(start) = (cur as usize).checked_mul(mini_sector_size) else {
            break;
        };
        if start >= mini_stream.len() {
            break;
        }
        let end = start
            .saturating_add(mini_sector_size)
            .min(mini_stream.len());
        let take = (end - start).min(expected_len - out.len());
        out.extend_from_slice(&mini_stream[start..start + take]);
        if out.len() >= expected_len {
            break;
        }
        let next = minifat.get(cur as usize).copied().unwrap_or(0xFFFF_FFFF);
        if next <= MAX_REG_SECT && !visited.contains(&next) {
            cur = next;
        } else if next == END_OF_CHAIN && (cur as usize) < minifat.len() {
            break;
        } else {
            cur = cur.saturating_add(1);
        }
    }
    out
}

/// Linear HWP 5.0 record-stream salvager extracting every readable `PARA_TEXT` (`0x43`) record.
fn salvage_hwp5_records_linear(index: usize, stream: &[u8]) -> Section {
    let mut sec = Section::new(index);
    for rec in RecordCursor::new(stream) {
        if rec.tag_id == tags::PARA_TEXT && !rec.data.is_empty() {
            let text = decode_hwp5_para_text_plain(rec.data);
            if !text.is_empty() {
                sec.paragraphs.push(Paragraph::from_text(text));
            }
        }
    }
    sec
}

/// Decode plain text from an HWP 5.0 `PARA_TEXT` payload using fast SWAR control scanning.
pub(crate) fn decode_hwp5_para_text_plain(raw: &[u8]) -> String {
    let total_units = raw.len() / 2;
    let mut out = String::with_capacity(total_units);
    let mut idx = 0usize;
    while idx < total_units {
        let ch = read_u16_le(raw, idx * 2).unwrap_or(0);
        if ch >= 32 {
            let next_ctrl = find_next_ctrl_utf16le_bytes(raw, idx);
            decode_utf16le_into(&raw[idx * 2..next_ctrl * 2], &mut out);
            idx = next_ctrl;
            continue;
        }
        match ch {
            // 8-unit (16-byte) extended & inline controls
            1..=8 | 11 | 12 | 14..=23 => {
                idx = idx.saturating_add(8);
            }
            9 => {
                out.push('\t');
                idx = idx.saturating_add(8);
            }
            10 => {
                out.push('\n');
                idx += 1;
            }
            24 => {
                out.push('-');
                idx += 1;
            }
            30 => {
                out.push('\u{00A0}');
                idx += 1;
            }
            31 => {
                out.push(' ');
                idx += 1;
            }
            _ => {
                idx += 1;
            }
        }
    }
    out
}

// ── HWPX Damaged / Truncated ZIP Recovery (Local File Header `PK\x03\x04` Scan) ─

/// Salvage an HWPX document by scanning Local File Header (`PK\x03\x04`) signatures
/// directly, bypassing damaged or missing Central Directory / EOCD records.
pub fn recover_hwpx(bytes: &[u8], options: &RecoveryOptions) -> Result<(Document, RecoveryReport)> {
    let mut report =
        RecoveryReport::new(DetectedFormat::Hwpx, RecoveryStrategy::HwpxLocalHeaderScan);
    let max_stream = options.max_stream_bytes.min(MAX_DECOMPRESSED_STREAM_BYTES);

    let entries = scan_zip_local_headers_salvage(bytes, max_stream, &mut report);
    if entries.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "No valid ZIP Local File Headers (PK\\x03\\x04) found in HWPX buffer".to_string(),
        ));
    }

    // 1. Header XML (`Contents/header.xml`) with default fallback.
    let doc_info = if let Some((name, raw_hdr)) = find_stream_ci(&entries, "contents/header.xml") {
        let xml = String::from_utf8_lossy(raw_hdr);
        match parse_header_xml(&xml) {
            Ok(info) => info,
            Err(e) => {
                report.docinfo_fallback_used = true;
                report.skipped_corrupt_streams.push(name.to_string());
                report.warn(
                    "HWPX_HEADER_FALLBACK",
                    Some(name.to_string()),
                    format!("Corrupt HWPX header.xml ({e}); fell back to default DocInfo"),
                    None,
                );
                DocInfo::default()
            }
        }
    } else {
        report.docinfo_fallback_used = true;
        report.warn(
            "HWPX_HEADER_MISSING",
            Some("Contents/header.xml".to_string()),
            "Contents/header.xml missing; fell back to default DocInfo",
            None,
        );
        DocInfo::default()
    };

    // 2. Section XML files (`Contents/section*.xml`), sorted naturally by numeric index.
    let mut section_entries: Vec<(usize, String, &Vec<u8>)> = entries
        .iter()
        .filter_map(|(name, data)| {
            let lower = name.trim_start_matches('/').to_ascii_lowercase();
            if lower.starts_with("contents/section") && lower.ends_with(".xml") {
                let stem = lower.trim_end_matches(".xml");
                let idx = extract_trailing_index(stem).unwrap_or(usize::MAX);
                Some((idx, name.clone(), data))
            } else {
                None
            }
        })
        .collect();
    section_entries.sort_by_key(|(idx, name, _)| (*idx, name.clone()));

    let mut sections: Vec<Section> = Vec::new();
    for (seq_idx, (_, name, raw_sec)) in section_entries.into_iter().enumerate() {
        let xml = String::from_utf8_lossy(raw_sec);
        match parse_section_xml(seq_idx, &xml) {
            Ok(sec) if section_has_non_empty_text(&sec) => {
                sections.push(sec);
            }
            _ => {
                let salvaged = salvage_hwpx_section_xml_lenient(seq_idx, &xml);
                if section_has_non_empty_text(&salvaged) {
                    report.warn(
                        "HWPX_LENIENT_SECTION_XML_SALVAGE",
                        Some(name),
                        "Recovered paragraphs from truncated/malformed HWPX section XML",
                        None,
                    );
                    sections.push(salvaged);
                } else {
                    report.skipped_corrupt_streams.push(name.clone());
                    report.warn(
                        "HWPX_SECTION_UNREADABLE",
                        Some(name),
                        "No readable paragraphs recovered from HWPX section XML",
                        None,
                    );
                }
            }
        }
    }

    // 3. Fallback to `Preview/PrvText.txt` if no sections recovered.
    if sections.is_empty()
        && options.allow_prvtext_fallback
        && let Some((name, prv_raw)) = find_stream_ci(&entries, "preview/prvtext.txt")
    {
        let text = String::from_utf8_lossy(prv_raw);
        if !text.trim().is_empty() {
            let mut sec = Section::new(0);
            for line in text.lines() {
                sec.paragraphs.push(Paragraph::from_text(line));
            }
            sections.push(sec);
            report.strategy = RecoveryStrategy::PrvTextFallback;
            report.warn(
                "HWPX_PRVTEXT_FALLBACK",
                Some(name.to_string()),
                "Body sections unrecoverable; salvaged text from Preview/PrvText.txt",
                None,
            );
        }
    }

    if sections.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Unable to recover any readable sections from damaged HWPX archive".to_string(),
        ));
    }

    report.recovered_sections = sections.len();
    report.recovered_paragraphs = sections.iter().map(|s| s.paragraphs.len()).sum();

    let doc = Document {
        format: DocumentFormat::Hwpx,
        version: DocumentVersion {
            major: 1,
            minor: 2,
            build: 0,
            revision: 0,
        },
        summary: DocumentSummary::default(),
        doc_info,
        sections,
        unsupported_elements: Vec::new(),
    };
    Ok((doc, report))
}

/// Scan `bytes` for every ZIP Local File Header (`PK\x03\x04`) and extract Stored/Deflated entries
/// using streaming inflate prefix capture for truncated entries.
fn scan_zip_local_headers_salvage(
    bytes: &[u8],
    max_entry_bytes: usize,
    report: &mut RecoveryReport,
) -> BTreeMap<String, Vec<u8>> {
    let mut entries = BTreeMap::new();
    let mut pos = 0usize;

    while pos + 30 <= bytes.len() {
        if bytes[pos..pos + 4] != ZIP_LOCAL_MAGIC {
            let Some(rel) = find_subslice(&bytes[pos + 1..], &ZIP_LOCAL_MAGIC) else {
                break;
            };
            pos = pos + 1 + rel;
            continue;
        }

        let header_off = pos;
        let flags = read_u16_le(bytes, pos + 6).unwrap_or(0);
        let method = read_u16_le(bytes, pos + 8).unwrap_or(0);
        let comp_size = read_u32_le(bytes, pos + 18).unwrap_or(0) as usize;
        let name_len = usize::from(read_u16_le(bytes, pos + 26).unwrap_or(0));
        let extra_len = usize::from(read_u16_le(bytes, pos + 28).unwrap_or(0));
        let name_start = pos + 30;
        let name_end = name_start.saturating_add(name_len);
        let payload_start = name_end.saturating_add(extra_len);

        if name_len == 0 || name_len > 1024 || payload_start > bytes.len() {
            pos += 4;
            continue;
        }

        let Ok(name_raw) = std::str::from_utf8(&bytes[name_start..name_end]) else {
            pos += 4;
            continue;
        };
        let name = name_raw.trim_start_matches('/').to_string();
        if name.ends_with('/') {
            pos = payload_start;
            continue;
        }

        // Determine payload slice: explicit `comp_size` or scan up to next `PK` header if Data Descriptor bit 3 is set.
        let has_data_descriptor = (flags & 0x08) != 0 || comp_size == 0;
        let (payload_slice, next_pos) = if !has_data_descriptor {
            let end = payload_start.saturating_add(comp_size).min(bytes.len());
            (&bytes[payload_start..end], end)
        } else {
            let next_sig = find_next_zip_signature(&bytes[payload_start..])
                .map(|rel| payload_start + rel)
                .unwrap_or(bytes.len());
            (&bytes[payload_start..next_sig], next_sig)
        };

        match method {
            0 => {
                // Stored
                let data = payload_slice[..payload_slice.len().min(max_entry_bytes)].to_vec();
                if !has_data_descriptor && payload_slice.len() < comp_size {
                    report.warn(
                        "ZIP_STORED_TRUNCATED",
                        Some(name.clone()),
                        format!(
                            "Stored ZIP entry {name} truncated ({} of {comp_size} bytes)",
                            data.len()
                        ),
                        Some(header_off),
                    );
                }
                entries.insert(name, data);
            }
            8 => {
                // Deflate (streaming salvage!)
                let (inflated, partial) = inflate_prefix_salvage(payload_slice, max_entry_bytes);
                if partial {
                    report.partial_deflate_streams.push(name.clone());
                    report.warn(
                        "ZIP_PARTIAL_DEFLATE",
                        Some(name.clone()),
                        format!(
                            "Truncated/damaged deflate entry {name}; salvaged {} uncompressed bytes",
                            inflated.len()
                        ),
                        Some(header_off),
                    );
                }
                if !inflated.is_empty() {
                    entries.insert(name, inflated);
                } else if !payload_slice.is_empty() {
                    report.skipped_corrupt_streams.push(name.clone());
                    report.warn(
                        "ZIP_CORRUPT_DEFLATE",
                        Some(name),
                        "Deflate entry produced zero recoverable bytes",
                        Some(header_off),
                    );
                }
            }
            other => {
                report.skipped_corrupt_streams.push(name.clone());
                report.warn(
                    "ZIP_UNSUPPORTED_METHOD",
                    Some(name),
                    format!("Unsupported ZIP compression method {other}"),
                    Some(header_off),
                );
            }
        }

        pos = next_pos.max(header_off + 4);
    }

    entries
}

fn find_next_zip_signature(slice: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i + 4 <= slice.len() {
        if slice[i] == 0x50
            && slice[i + 1] == 0x4B
            && matches!(
                (slice[i + 2], slice[i + 3]),
                (0x03, 0x04) | (0x01, 0x02) | (0x05, 0x06) | (0x07, 0x08)
            )
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Lenient `quick_xml` salvager for truncated/malformed HWPX `Contents/section*.xml`.
fn salvage_hwpx_section_xml_lenient(index: usize, xml: &str) -> Section {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut sec = Section::new(index);
    let mut cur_text = String::new();
    let mut in_p = false;
    let mut in_t = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let qname = e.name();
                let local = local_name_bytes(qname.as_ref().as_bytes());
                if local == b"p" {
                    if in_p && !cur_text.is_empty() {
                        sec.paragraphs
                            .push(Paragraph::from_text(std::mem::take(&mut cur_text)));
                    }
                    in_p = true;
                } else if local == b"t" {
                    in_t = true;
                }
            }
            Ok(Event::Empty(e)) => {
                let qname = e.name();
                let local = local_name_bytes(qname.as_ref().as_bytes());
                if in_t || in_p {
                    match local {
                        b"tab" => cur_text.push('\t'),
                        b"lineBreak" => cur_text.push('\n'),
                        b"nbSpace" => cur_text.push('\u{00A0}'),
                        b"fwSpace" => cur_text.push(' '),
                        b"hyphen" => cur_text.push('-'),
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if in_t {
                    cur_text.push_str(t.as_ref());
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_t && let Some(unesc) = crate::zip_util::resolve_xml_general_ref(&r) {
                    cur_text.push_str(&unesc);
                }
            }
            Ok(Event::CData(c)) => {
                if in_t {
                    cur_text.push_str(c.as_ref());
                }
            }
            Ok(Event::End(e)) => {
                let qname = e.name();
                let local = local_name_bytes(qname.as_ref().as_bytes());
                if local == b"t" {
                    in_t = false;
                } else if local == b"p" {
                    if !cur_text.is_empty() {
                        sec.paragraphs
                            .push(Paragraph::from_text(std::mem::take(&mut cur_text)));
                    }
                    in_p = false;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if !cur_text.is_empty() {
        sec.paragraphs.push(Paragraph::from_text(cur_text));
    }
    sec
}

// ── HML Truncated / Malformed XML Recovery ──────────────────────────────────

/// Recover readable paragraphs and tables from truncated or malformed HML (HWPML 2.x) XML.
pub fn recover_hml(bytes: &[u8]) -> Result<(Document, RecoveryReport)> {
    let mut report = RecoveryReport::new(DetectedFormat::Hml, RecoveryStrategy::HmlSalvageXml);

    let raw_str = String::from_utf8_lossy(bytes);
    let stripped = raw_str.strip_prefix('\u{FEFF}').unwrap_or(&raw_str);

    // Strip illegal XML 1.0 control characters (common in real-world broken HML exports).
    let mut illegal_count = 0usize;
    let sanitized: String = stripped
        .chars()
        .filter(|&ch| {
            let cp = ch as u32;
            let legal = matches!(
                cp,
                0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
            );
            if !legal {
                illegal_count += 1;
            }
            legal
        })
        .collect();
    if illegal_count > 0 {
        report.warn(
            "HML_ILLEGAL_XML_CHARS_STRIPPED",
            None,
            format!("Stripped {illegal_count} illegal XML 1.0 control character(s)"),
            None,
        );
    }

    let mut reader = Reader::from_str(&sanitized);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut summary = DocumentSummary::default();
    let mut sections: Vec<Section> = Vec::new();
    let mut cur_sec = Section::new(0);
    let mut cur_para_text = String::new();
    let mut in_section = false;
    let mut in_p = false;
    let mut in_char = false;
    let mut in_table = false;
    let mut cur_table_rows: Vec<TableRow> = Vec::new();
    let mut cur_row_cells: Vec<TableCell> = Vec::new();
    let mut in_cell = false;
    let mut cur_cell_paras: Vec<Paragraph> = Vec::new();
    let mut summary_field: Option<&'static str> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = e.name().as_ref().to_ascii_uppercase();
                match tag.as_str() {
                    "TITLE" => summary_field = Some("TITLE"),
                    "AUTHOR" => summary_field = Some("AUTHOR"),
                    "SUBJECT" => summary_field = Some("SUBJECT"),
                    "SECTION" => {
                        if in_section && !cur_sec.paragraphs.is_empty() {
                            sections.push(std::mem::replace(
                                &mut cur_sec,
                                Section::new(sections.len() + 1),
                            ));
                        }
                        in_section = true;
                    }
                    "TABLE" => {
                        in_table = true;
                        cur_table_rows.clear();
                    }
                    "ROW" if in_table => {
                        cur_row_cells.clear();
                    }
                    "CELL" if in_table => {
                        in_cell = true;
                        cur_cell_paras.clear();
                    }
                    "P" => {
                        if in_p && !cur_para_text.is_empty() {
                            push_salvaged_para(
                                std::mem::take(&mut cur_para_text),
                                in_cell,
                                &mut cur_cell_paras,
                                &mut cur_sec,
                            );
                        }
                        in_p = true;
                    }
                    "CHAR" => {
                        in_char = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = e.name().as_ref().to_ascii_uppercase();
                if in_char || in_p {
                    match tag.as_str() {
                        "TAB" => cur_para_text.push('\t'),
                        "LINEBREAK" => cur_para_text.push('\n'),
                        "HYPHEN" => cur_para_text.push('-'),
                        "NBSPACE" => cur_para_text.push('\u{00A0}'),
                        "FWSPACE" => cur_para_text.push(' '),
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(t)) => {
                let unesc: &str = t.as_ref();
                if let Some(field) = summary_field {
                    match field {
                        "TITLE" => summary.title.push_str(unesc),
                        "AUTHOR" => summary.author.push_str(unesc),
                        "SUBJECT" => summary.subject.push_str(unesc),
                        _ => {}
                    }
                } else if in_char {
                    cur_para_text.push_str(unesc);
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if let Some(unesc) = crate::zip_util::resolve_xml_general_ref(&r) {
                    if let Some(field) = summary_field {
                        match field {
                            "TITLE" => summary.title.push_str(&unesc),
                            "AUTHOR" => summary.author.push_str(&unesc),
                            "SUBJECT" => summary.subject.push_str(&unesc),
                            _ => {}
                        }
                    } else if in_char {
                        cur_para_text.push_str(&unesc);
                    }
                }
            }
            Ok(Event::CData(c)) => {
                if in_char {
                    cur_para_text.push_str(c.as_ref());
                }
            }
            Ok(Event::End(e)) => {
                let tag = e.name().as_ref().to_ascii_uppercase();
                match tag.as_str() {
                    "TITLE" | "AUTHOR" | "SUBJECT" => summary_field = None,
                    "CHAR" => in_char = false,
                    "P" => {
                        if !cur_para_text.is_empty() {
                            push_salvaged_para(
                                std::mem::take(&mut cur_para_text),
                                in_cell,
                                &mut cur_cell_paras,
                                &mut cur_sec,
                            );
                        }
                        in_p = false;
                    }
                    "CELL" if in_cell => {
                        if !cur_para_text.is_empty() {
                            cur_cell_paras
                                .push(Paragraph::from_text(std::mem::take(&mut cur_para_text)));
                        }
                        let col = cur_row_cells.len() as u16;
                        let row = cur_table_rows.len() as u16;
                        let mut cell = TableCell::simple(col, row, HwpUnit::from_mm(40.0), "");
                        cell.paragraphs = if cur_cell_paras.is_empty() {
                            vec![Paragraph::default()]
                        } else {
                            std::mem::take(&mut cur_cell_paras)
                        };
                        cur_row_cells.push(cell);
                        in_cell = false;
                    }
                    "ROW" if in_table => {
                        if !cur_row_cells.is_empty() {
                            cur_table_rows.push(TableRow {
                                cells: std::mem::take(&mut cur_row_cells),
                            });
                        }
                    }
                    "TABLE" if in_table => {
                        flush_salvaged_table(&mut cur_table_rows, &mut cur_sec);
                        in_table = false;
                    }
                    "SECTION" => {
                        if !cur_sec.paragraphs.is_empty() {
                            sections.push(std::mem::replace(
                                &mut cur_sec,
                                Section::new(sections.len() + 1),
                            ));
                        }
                        in_section = false;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                report.warn(
                    "HML_XML_TRUNCATED",
                    None,
                    format!(
                        "XML stream ended prematurely or malformed at byte {}: {e}",
                        reader.error_position()
                    ),
                    Some(reader.error_position() as usize),
                );
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    // Flush any pending paragraph / table / section opened before truncation!
    if !cur_para_text.is_empty() {
        push_salvaged_para(cur_para_text, in_cell, &mut cur_cell_paras, &mut cur_sec);
    }
    if in_cell && !cur_cell_paras.is_empty() {
        let col = cur_row_cells.len() as u16;
        let row = cur_table_rows.len() as u16;
        let mut cell = TableCell::simple(col, row, HwpUnit::from_mm(40.0), "");
        cell.paragraphs = cur_cell_paras;
        cur_row_cells.push(cell);
    }
    if !cur_row_cells.is_empty() {
        cur_table_rows.push(TableRow {
            cells: cur_row_cells,
        });
    }
    if in_table && !cur_table_rows.is_empty() {
        flush_salvaged_table(&mut cur_table_rows, &mut cur_sec);
    }
    if !cur_sec.paragraphs.is_empty() {
        cur_sec.index = sections.len();
        sections.push(cur_sec);
    }

    if sections.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Unable to salvage any paragraphs from truncated/malformed HML XML".to_string(),
        ));
    }

    report.docinfo_fallback_used = true;
    report.recovered_sections = sections.len();
    report.recovered_paragraphs = sections.iter().map(|s| s.paragraphs.len()).sum();

    let doc = Document {
        format: DocumentFormat::Hml,
        version: DocumentVersion {
            major: 2,
            minor: 91,
            build: 0,
            revision: 0,
        },
        summary,
        doc_info: DocInfo::default(),
        sections,
        unsupported_elements: Vec::new(),
    };
    Ok((doc, report))
}

fn push_salvaged_para(
    text: String,
    in_cell: bool,
    cell_paras: &mut Vec<Paragraph>,
    section: &mut Section,
) {
    let p = Paragraph {
        runs: vec![Run::text(0, text)],
        ..Paragraph::default()
    };
    if in_cell {
        cell_paras.push(p);
    } else {
        section.paragraphs.push(p);
    }
}

fn flush_salvaged_table(rows: &mut Vec<TableRow>, section: &mut Section) {
    if rows.is_empty() {
        return;
    }
    let row_count = rows.len() as u16;
    let col_count = rows
        .iter()
        .map(|r| r.cells.len() as u16)
        .max()
        .unwrap_or(1)
        .max(1);
    let mut tbl = Table::new_grid(
        (section.paragraphs.len() + 1) as u32,
        row_count,
        col_count,
        section.page_def.content_width(),
    );
    tbl.rows = std::mem::take(rows);
    section.paragraphs.push(Paragraph::with_table(tbl));
}

fn looks_like_truncated_hml(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    let s = String::from_utf8_lossy(head).to_ascii_uppercase();
    s.contains("<HWPML") || (s.contains("<BODY") && s.contains("<CHAR"))
}

fn section_has_non_empty_text(sec: &Section) -> bool {
    sec.paragraphs.iter().any(|p| {
        if !p.plain_text().trim().is_empty() {
            return true;
        }
        p.tables().any(|t| {
            t.rows
                .iter()
                .any(|r| r.cells.iter().any(|c| !c.plain_text().trim().is_empty()))
        })
    })
}

fn find_stream_ci<'a>(
    map: &'a BTreeMap<String, Vec<u8>>,
    target_lower: &str,
) -> Option<(&'a str, &'a Vec<u8>)> {
    map.iter()
        .find(|(k, _)| k.trim_start_matches('/').eq_ignore_ascii_case(target_lower))
        .map(|(k, v)| (k.as_str(), v))
}

fn extract_trailing_index(s: &str) -> Option<usize> {
    let digits_start = s
        .rfind(|c: char| !c.is_ascii_digit())
        .map(|i| i + 1)
        .unwrap_or(0);
    s[digits_start..].parse::<usize>().ok()
}

#[inline]
fn local_name_bytes(raw: &[u8]) -> &[u8] {
    match raw.iter().rposition(|&b| b == b':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

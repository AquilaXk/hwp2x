//! Low-memory streaming section, paragraph, plain-text, and table-cell iterator
//! for giant 50 MB – 500 MB HWP 5.0, HWPX, and HML documents.
//!
//! Avoids materializing the full DOM and completely skips all `BinData/*` image/media
//! streams in RAM. Uses 64-bit SWAR UTF-16LE and UTF-8 scanning for high-throughput
//! text extraction with exact parity against full document parsing.

use crate::error::{Hwp2xError, Result};
use crate::model::{DocumentFormat, DocumentVersion, Section};
use crate::parser::compat::fingerprint::{DetectedFormat, fingerprint_bytes};
use crate::parser::hwp5::controls::decode_ctrl_id;
use crate::parser::hwp5::crypto::decrypt_distribution_stream;
use crate::parser::hwp5::header::parse_model_file_header;
use crate::parser::hwp5::lenient_cfb::LenientCfb;
use crate::parser::hwp5::record::{
    RecordCursor, RecordRef, decompress_stream, looks_like_record_stream, read_u16_le, tags,
};
use crate::parser::hwp5::section::parse_section;
use crate::parser::hwp5::summary::parse_summary_information;
use crate::parser::hwpx::crypto::is_manifest_encrypted;
use crate::parser::hwpx::manifest::{parse_content_hpf, parse_version_xml};
use crate::parser::hwpx::section::parse_section_xml;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use zip::ZipArchive;

/// Lightweight document metadata extracted without reading `BinData/*` or parsing body sections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingMetadata {
    pub format: DocumentFormat,
    pub version: DocumentVersion,
    pub title: String,
    pub author: String,
    pub section_count: usize,
    pub section_names: Vec<String>,
    pub is_compressed: bool,
    pub is_distribution: bool,
    /// Number of `BinData/*` entries skipped (never loaded into RAM).
    pub bin_data_entries_skipped: usize,
    /// Total compressed/raw bytes of `BinData/*` skipped.
    pub bin_data_bytes_skipped: u64,
}

/// Lightweight streamed paragraph yielded lazily without allocating full style/layout DOM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamedParagraph {
    pub section_index: usize,
    pub paragraph_index: usize,
    pub para_shape_id: u16,
    pub style_id: u16,
    pub text: String,
}

/// Lightweight streamed table cell yielded lazily.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamedTableCell {
    pub section_index: usize,
    pub table_index: usize,
    pub row: u16,
    pub col: u16,
    pub text: String,
}

/// Lightweight streamed section containing body paragraphs and extracted table cells.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamedSection {
    pub index: usize,
    pub paragraphs: Vec<StreamedParagraph>,
    pub table_cells: Vec<StreamedTableCell>,
}

enum StreamingBackend<'a> {
    Hwp5 {
        cfb: Box<LenientCfb<'a>>,
        compressed: bool,
        is_distribution: bool,
        section_paths: Vec<String>,
    },
    Hwpx {
        bytes: &'a [u8],
        section_paths: Vec<String>,
    },
    Hml {
        xml: &'a str,
    },
}

/// Low-memory streaming reader for giant HWP 5.0, HWPX, and HML documents.
pub struct StreamingReader<'a> {
    metadata: StreamingMetadata,
    backend: StreamingBackend<'a>,
}

impl<'a> StreamingReader<'a> {
    /// Open a streaming reader over `bytes`, inspecting only container catalogs & metadata
    /// while skipping all `BinData/*` binary payloads.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self> {
        let fp = fingerprint_bytes(bytes);
        match fp.format {
            DetectedFormat::Hwp5 => Self::open_hwp5(bytes),
            DetectedFormat::Hwpx => Self::open_hwpx(bytes),
            DetectedFormat::Hml => Self::open_hml(bytes),
            other => Err(Hwp2xError::InvalidFormat(format!(
                "StreamingReader supports HWP 5.0, HWPX, and HML (detected {other:?})"
            ))),
        }
    }

    fn open_hwp5(bytes: &'a [u8]) -> Result<Self> {
        let cfb = LenientCfb::parse(bytes)?;
        let fh_raw = cfb
            .read_stream("/FileHeader")
            .ok_or_else(|| Hwp2xError::InvalidFormat("Missing HWP 5.0 FileHeader".to_string()))?;
        let fh = parse_model_file_header(&fh_raw)?;
        if fh.is_encrypted() {
            return Err(Hwp2xError::Unsupported(
                "PasswordRequired: StreamingReader cannot stream encrypted HWP 5.0 without decryption"
                    .to_string(),
            ));
        }

        let summary = cfb
            .read_stream("/\u{0005}HwpSummaryInformation")
            .or_else(|| cfb.read_stream("/\u{0005}SummaryInformation"))
            .and_then(|raw| parse_summary_information(&raw))
            .unwrap_or_default();

        let all_paths = cfb.stream_paths();
        let mut section_paths: Vec<(usize, String)> = Vec::new();
        let mut bin_count = 0usize;

        for p in all_paths {
            let lower = p.trim_start_matches('/').to_ascii_lowercase();
            if lower.starts_with("bindata/") {
                bin_count += 1;
            } else if (fh.is_distribution() && lower.starts_with("viewtext/section"))
                || (!fh.is_distribution() && lower.starts_with("bodytext/section"))
            {
                let idx = parse_section_number(&lower).unwrap_or(section_paths.len());
                section_paths.push((idx, p));
            }
        }
        section_paths.sort_by_key(|(idx, p)| (*idx, p.clone()));
        let ordered: Vec<String> = section_paths.into_iter().map(|(_, p)| p).collect();

        let metadata = StreamingMetadata {
            format: DocumentFormat::Hwp5,
            version: fh.version,
            title: summary.title,
            author: summary.author,
            section_count: ordered.len(),
            section_names: ordered.clone(),
            is_compressed: fh.is_compressed(),
            is_distribution: fh.is_distribution(),
            bin_data_entries_skipped: bin_count,
            bin_data_bytes_skipped: 0,
        };

        Ok(Self {
            metadata,
            backend: StreamingBackend::Hwp5 {
                cfb: Box::new(cfb),
                compressed: fh.is_compressed(),
                is_distribution: fh.is_distribution(),
                section_paths: ordered,
            },
        })
    }

    fn open_hwpx(bytes: &'a [u8]) -> Result<Self> {
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;
        let mut lower_to_exact: HashMap<String, String> = HashMap::new();
        let mut scan_sections: Vec<(usize, String)> = Vec::new();
        let mut manifest_path: Option<String> = None;
        let mut version_path: Option<String> = None;
        let mut hpf_path: Option<String> = None;
        let mut bin_count = 0usize;
        let mut bin_bytes = 0u64;

        for i in 0..archive.len() {
            let entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name()?.into_owned();
            let lower = name.trim_start_matches('/').to_ascii_lowercase();
            lower_to_exact.insert(lower.clone(), name.clone());

            if lower.starts_with("bindata/") {
                bin_count += 1;
                bin_bytes = bin_bytes.saturating_add(entry.size());
            } else if lower == "meta-inf/manifest.xml" {
                manifest_path = Some(name);
            } else if lower == "version.xml" {
                version_path = Some(name);
            } else if lower == "contents/content.hpf" {
                hpf_path = Some(name);
            } else if lower.starts_with("contents/section") && lower.ends_with(".xml") {
                let stem = lower.trim_end_matches(".xml");
                let idx = parse_section_number(stem).unwrap_or(scan_sections.len());
                scan_sections.push((idx, name));
            }
        }

        if let Some(ref mp) = manifest_path {
            let mut mxml = String::new();
            if let Ok(mut f) = archive.by_name(mp)
                && f.read_to_string(&mut mxml).is_ok()
                && is_manifest_encrypted(&mxml)
            {
                return Err(Hwp2xError::Unsupported(
                    "PasswordRequired: StreamingReader cannot stream encrypted HWPX without password"
                        .to_string(),
                ));
            }
        }

        let mut version = DocumentVersion {
            major: 1,
            minor: 2,
            build: 0,
            revision: 0,
        };
        if let Some(ref vp) = version_path {
            let mut vxml = String::new();
            if let Ok(mut f) = archive.by_name(vp)
                && f.read_to_string(&mut vxml).is_ok()
                && let Ok(vinfo) = parse_version_xml(&vxml)
            {
                version = vinfo.to_document_version();
            }
        }

        let mut title = String::new();
        let mut author = String::new();
        let mut spine_sections: Vec<String> = Vec::new();
        if let Some(ref hp) = hpf_path {
            let mut hxml = String::new();
            if let Ok(mut f) = archive.by_name(hp)
                && f.read_to_string(&mut hxml).is_ok()
                && let Ok(pkg) = parse_content_hpf(&hxml)
            {
                title = pkg.summary.title.clone();
                author = pkg.summary.author.clone();
                for sref in pkg.section_paths() {
                    let norm = sref.trim_start_matches('/').to_ascii_lowercase();
                    if let Some(exact) = lower_to_exact.get(&norm) {
                        spine_sections.push(exact.clone());
                    }
                }
            }
        }

        let ordered = if !spine_sections.is_empty() {
            spine_sections
        } else {
            scan_sections.sort_by_key(|(idx, p)| (*idx, p.clone()));
            scan_sections.into_iter().map(|(_, p)| p).collect()
        };

        let metadata = StreamingMetadata {
            format: DocumentFormat::Hwpx,
            version,
            title,
            author,
            section_count: ordered.len(),
            section_names: ordered.clone(),
            is_compressed: true,
            is_distribution: false,
            bin_data_entries_skipped: bin_count,
            bin_data_bytes_skipped: bin_bytes,
        };

        Ok(Self {
            metadata,
            backend: StreamingBackend::Hwpx {
                bytes,
                section_paths: ordered,
            },
        })
    }

    fn open_hml(bytes: &'a [u8]) -> Result<Self> {
        let xml = std::str::from_utf8(bytes)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("HML is not valid UTF-8: {e}")))?;
        let xml = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);

        // Quick bounded metadata & section count scan (stops at `<TAIL>` so `<BINDATASTORAGE>` is skipped!).
        let body_limit = xml
            .find("<TAIL")
            .or_else(|| xml.find("<tail"))
            .unwrap_or(xml.len());
        let scan_slice = &xml[..body_limit];
        let sec_count =
            scan_slice.matches("<SECTION").count() + scan_slice.matches("<section").count();
        let bin_skipped_bytes = xml.len().saturating_sub(body_limit) as u64;

        let metadata = StreamingMetadata {
            format: DocumentFormat::Hml,
            version: DocumentVersion {
                major: 2,
                minor: 91,
                build: 0,
                revision: 0,
            },
            title: String::new(),
            author: String::new(),
            section_count: sec_count.max(1),
            section_names: (0..sec_count.max(1))
                .map(|i| format!("SECTION{i}"))
                .collect(),
            is_compressed: false,
            is_distribution: false,
            bin_data_entries_skipped: usize::from(bin_skipped_bytes > 0),
            bin_data_bytes_skipped: bin_skipped_bytes,
        };

        Ok(Self {
            metadata,
            backend: StreamingBackend::Hml { xml },
        })
    }

    /// Lightweight document metadata (with skipped `BinData` counters).
    pub fn metadata(&self) -> &StreamingMetadata {
        &self.metadata
    }

    /// Lazily stream one lightweight [`StreamedSection`] at a time without loading `BinData`.
    pub fn sections(&self) -> StreamingSectionIter<'_, 'a> {
        StreamingSectionIter {
            reader: self,
            next_idx: 0,
        }
    }

    /// Lazily stream body [`StreamedParagraph`]s across all sections, keeping only one section buffered.
    pub fn paragraphs(&self) -> StreamingParagraphIter<'_, 'a> {
        StreamingParagraphIter {
            section_iter: self.sections(),
            current_paras: std::vec::IntoIter::default(),
        }
    }

    /// Lazily parse one full canonical [`Section`] IR at a time without loading `BinData/*`.
    pub fn iter_parsed_sections(&self) -> ParsedSectionIter<'_, 'a> {
        ParsedSectionIter {
            reader: self,
            next_idx: 0,
        }
    }

    /// Stream plain body text across all sections (matching `doc.sections[*].paragraphs[*].plain_text()`).
    pub fn extract_plain_text(&self) -> Result<String> {
        let mut out = String::new();
        let mut first = true;
        for sec_res in self.sections() {
            let sec = sec_res?;
            for p in sec.paragraphs {
                if !first {
                    out.push('\n');
                }
                first = false;
                out.push_str(&p.text);
            }
        }
        Ok(out)
    }

    /// Stream all table cells across all sections without loading full DOM or `BinData`.
    pub fn extract_table_cells(&self) -> Result<Vec<StreamedTableCell>> {
        let mut all = Vec::new();
        for sec_res in self.sections() {
            let sec = sec_res?;
            all.extend(sec.table_cells);
        }
        Ok(all)
    }

    fn read_streamed_section(&self, sec_idx: usize) -> Option<Result<StreamedSection>> {
        match &self.backend {
            StreamingBackend::Hwp5 {
                cfb,
                compressed,
                is_distribution,
                section_paths,
            } => {
                let path = section_paths.get(sec_idx)?;
                let raw = match cfb.read_stream(path) {
                    Some(b) => b,
                    None => {
                        return Some(Err(Hwp2xError::InvalidFormat(format!(
                            "Missing HWP 5.0 section stream {path}"
                        ))));
                    }
                };
                let plain_res = decode_hwp5_section_bytes(&raw, *compressed, *is_distribution);
                Some(plain_res.map(|plain| stream_hwp5_section_records(sec_idx, &plain)))
            }
            StreamingBackend::Hwpx {
                bytes,
                section_paths,
            } => {
                let path = section_paths.get(sec_idx)?;
                Some(stream_hwpx_section_from_zip(bytes, path, sec_idx))
            }
            StreamingBackend::Hml { xml } => {
                let sections = stream_hml_sections(xml);
                sections.into_iter().nth(sec_idx).map(Ok)
            }
        }
    }

    fn read_parsed_section(&self, sec_idx: usize) -> Option<Result<Section>> {
        match &self.backend {
            StreamingBackend::Hwp5 {
                cfb,
                compressed,
                is_distribution,
                section_paths,
            } => {
                let path = section_paths.get(sec_idx)?;
                let raw = match cfb.read_stream(path) {
                    Some(b) => b,
                    None => {
                        return Some(Err(Hwp2xError::InvalidFormat(format!(
                            "Missing HWP 5.0 section stream {path}"
                        ))));
                    }
                };
                Some(
                    decode_hwp5_section_bytes(&raw, *compressed, *is_distribution)
                        .and_then(|plain| parse_section(sec_idx, &plain)),
                )
            }
            StreamingBackend::Hwpx {
                bytes,
                section_paths,
            } => {
                let path = section_paths.get(sec_idx)?;
                let mut archive = match ZipArchive::new(Cursor::new(*bytes)) {
                    Ok(a) => a,
                    Err(e) => return Some(Err(e.into())),
                };
                let mut entry = match archive.by_name(path) {
                    Ok(e) => e,
                    Err(e) => return Some(Err(e.into())),
                };
                let mut xml = String::new();
                if let Err(e) = entry.read_to_string(&mut xml) {
                    return Some(Err(e.into()));
                }
                Some(parse_section_xml(sec_idx, &xml))
            }
            StreamingBackend::Hml { xml } => {
                let sections = stream_hml_sections(xml);
                sections.into_iter().nth(sec_idx).map(|ss| {
                    let mut s = Section::new(ss.index);
                    s.paragraphs = ss
                        .paragraphs
                        .into_iter()
                        .map(|p| crate::model::Paragraph::from_text(p.text))
                        .collect();
                    Ok(s)
                })
            }
        }
    }
}

/// Lazy iterator yielding one [`StreamedSection`] at a time.
pub struct StreamingSectionIter<'r, 'a> {
    reader: &'r StreamingReader<'a>,
    next_idx: usize,
}

impl<'r, 'a> Iterator for StreamingSectionIter<'r, 'a> {
    type Item = Result<StreamedSection>;

    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.next_idx;
        let item = self.reader.read_streamed_section(idx)?;
        self.next_idx += 1;
        Some(item)
    }
}

/// Lazy iterator yielding one [`StreamedParagraph`] at a time across all sections.
pub struct StreamingParagraphIter<'r, 'a> {
    section_iter: StreamingSectionIter<'r, 'a>,
    current_paras: std::vec::IntoIter<StreamedParagraph>,
}

impl<'r, 'a> Iterator for StreamingParagraphIter<'r, 'a> {
    type Item = Result<StreamedParagraph>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(p) = self.current_paras.next() {
                return Some(Ok(p));
            }
            match self.section_iter.next()? {
                Ok(sec) => {
                    self.current_paras = sec.paragraphs.into_iter();
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

/// Lazy iterator yielding one full IR [`Section`] at a time without loading `BinData/*`.
pub struct ParsedSectionIter<'r, 'a> {
    reader: &'r StreamingReader<'a>,
    next_idx: usize,
}

impl<'r, 'a> Iterator for ParsedSectionIter<'r, 'a> {
    type Item = Result<Section>;

    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.next_idx;
        let item = self.reader.read_parsed_section(idx)?;
        self.next_idx += 1;
        Some(item)
    }
}

// ── SWAR UTF-16LE & UTF-8 High-Throughput Scanners ──────────────────────────

/// High-throughput SWAR UTF-16LE scanner & decoder for HWP 5.0 `PARA_TEXT` payloads.
///
/// Processes 4 UTF-16LE code units (8 bytes) per loop iteration:
/// - Fast-paths pure printable ASCII runs (`0x0020..=0x007F`) directly into UTF-8 bytes
///   without calling `char::decode_utf16`!
/// - Falls back to bulk UTF-16LE decoding for Hangul/CJK/non-ASCII spans up to the next
///   control code unit (`< 32`).
/// - Accurately handles all 32 HWP 5.0 control codes (8-unit extended/inline controls,
///   `\t`, `\n`, hyphen, NBSP, fixed-width space).
pub fn swar_decode_hwp5_utf16le(raw: &[u8], out: &mut String) {
    let total_units = raw.len() / 2;
    let mut unit = 0usize;

    while unit < total_units {
        // SWAR fast-path: 4 printable ASCII UTF-16LE code units at once (high bytes all 0, low bytes in 0x20..=0x7E).
        if unit + 4 <= total_units {
            let off = unit * 2;
            let w = u64::from_le_bytes([
                raw[off],
                raw[off + 1],
                raw[off + 2],
                raw[off + 3],
                raw[off + 4],
                raw[off + 5],
                raw[off + 6],
                raw[off + 7],
            ]);
            // Check all 4 lanes have high byte == 0 and bit 7 == 0 (i.e. < 0x80) AND >= 0x20:
            // mask_high_or_non_ascii = 0xFF80_FF80_FF80_FF80
            if (w & 0xFF80_FF80_FF80_FF80) == 0 {
                // Every lane is 0x0000..=0x007F. Check none is < 0x20 using SWAR lane subtraction!
                // Subtract 0x0020 from each 16-bit lane (borrow sets bit 15 since lane <= 0x007F).
                let sub = w.wrapping_sub(0x0020_0020_0020_0020);
                if (sub & 0x8000_8000_8000_8000) == 0 {
                    let ascii = [
                        (w & 0xFF) as u8,
                        ((w >> 16) & 0xFF) as u8,
                        ((w >> 32) & 0xFF) as u8,
                        ((w >> 48) & 0xFF) as u8,
                    ];
                    // SAFETY: all 4 bytes are verified 0x20..=0x7F (valid ASCII/UTF-8).
                    if let Ok(s) = std::str::from_utf8(&ascii) {
                        out.push_str(s);
                    }
                    unit += 4;
                    continue;
                }
            }
        }

        let ch = u16::from_le_bytes([raw[unit * 2], raw[unit * 2 + 1]]);
        if ch >= 32 {
            // Scan non-ASCII / mixed printable span using 4-unit SWAR control check.
            let span_end = swar_find_next_utf16le_ctrl(raw, unit);
            let slice = &raw[unit * 2..span_end * 2];
            let iter = slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c));
            for decoded in char::decode_utf16(iter) {
                match decoded {
                    Ok(c) => out.push(c),
                    Err(_) => out.push('\u{FFFD}'),
                }
            }
            unit = span_end;
            continue;
        }

        match ch {
            1..=8 | 11 | 12 | 14..=23 => {
                unit = unit.saturating_add(8);
            }
            9 => {
                out.push('\t');
                unit = unit.saturating_add(8);
            }
            10 => {
                out.push('\n');
                unit += 1;
            }
            24 => {
                out.push('-');
                unit += 1;
            }
            30 => {
                out.push('\u{00A0}');
                unit += 1;
            }
            31 => {
                out.push(' ');
                unit += 1;
            }
            _ => {
                unit += 1;
            }
        }
    }
}

/// 64-bit SWAR scanner finding the next UTF-16LE control code unit (`< 32`), 4 units per cycle.
#[inline]
pub fn swar_find_next_utf16le_ctrl(bytes: &[u8], start_unit: usize) -> usize {
    let total = bytes.len() / 2;
    let mut u = start_unit.min(total);
    while u + 4 <= total {
        let off = u * 2;
        let word = u64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        // A 16-bit lane is < 32 iff `(lane & 0xFFE0) == 0`.
        let masked = word & 0xFFE0_FFE0_FFE0_FFE0;
        let has_zero_lane =
            ((masked.wrapping_sub(0x0001_0001_0001_0001)) & !masked & 0x8000_8000_8000_8000) != 0;
        if has_zero_lane {
            for lane in 0..4 {
                if ((word >> (lane * 16)) & 0xFFFF) < 32 {
                    return u + lane;
                }
            }
        }
        u += 4;
    }
    while u < total {
        let c = u16::from_le_bytes([bytes[u * 2], bytes[u * 2 + 1]]);
        if c < 32 {
            return u;
        }
        u += 1;
    }
    total
}

/// 64-bit SWAR UTF-8 scanner finding the next XML delimiter byte (`<` or `&`) 8 bytes at a time.
#[inline]
pub fn swar_find_xml_special(bytes: &[u8], start: usize) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const LT_MASK: u64 = 0x3C3C_3C3C_3C3C_3C3C; // '<' = 0x3C
    const AMP_MASK: u64 = 0x2626_2626_2626_2626; // '&' = 0x26

    let mut i = start.min(bytes.len());
    while i + 8 <= bytes.len() {
        let w = u64::from_le_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]);
        let eq_lt = w ^ LT_MASK;
        let eq_amp = w ^ AMP_MASK;
        let has_lt = eq_lt.wrapping_sub(LO) & !eq_lt & HI;
        let has_amp = eq_amp.wrapping_sub(LO) & !eq_amp & HI;
        let hit = has_lt | has_amp;
        if hit != 0 {
            return i + (hit.trailing_zeros() as usize / 8);
        }
        i += 8;
    }
    while i < bytes.len() {
        if bytes[i] == b'<' || bytes[i] == b'&' {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

// ── HWP 5.0 Single-Section Record Streamer ──────────────────────────────────

fn decode_hwp5_section_bytes(
    raw: &[u8],
    compressed: bool,
    is_distribution: bool,
) -> Result<Vec<u8>> {
    let decrypted = if is_distribution {
        decrypt_distribution_stream(raw)?
    } else {
        raw.to_vec()
    };
    if compressed {
        match decompress_stream(&decrypted) {
            Ok(d) => Ok(d),
            Err(_) if looks_like_record_stream(&decrypted) => Ok(decrypted),
            Err(e) => Err(e),
        }
    } else {
        Ok(decrypted)
    }
}

/// Stream a single decompressed HWP 5.0 section record stream into lightweight body paragraphs
/// and table cells, matching `parse_section` paragraph text parity (including inline equations,
/// footnotes, textboxes, and shapes!).
fn stream_hwp5_section_records(sec_idx: usize, stream: &[u8]) -> StreamedSection {
    let records: Vec<RecordRef<'_>> = RecordCursor::new(stream).collect();
    let mut paragraphs: Vec<StreamedParagraph> = Vec::new();
    let mut table_cells: Vec<StreamedTableCell> = Vec::new();
    let mut table_counter = 0usize;

    let mut i = 0usize;
    while i < records.len() {
        let rec = records[i];
        if rec.tag_id == tags::PARA_HEADER && rec.level == 0 {
            let para_shape_id = read_u16_le(rec.data, 8).unwrap_or(0);
            let style_id = rec.data.get(10).copied().map(u16::from).unwrap_or(0);
            let p_idx = paragraphs.len();

            // Collect body paragraph text + inline controls belonging to this level-0 paragraph.
            let mut text = String::new();
            let mut inline_extras: Vec<(u16, String)> = Vec::new();
            let mut raw_para_text: &[u8] = &[];
            let mut j = i + 1;
            while j < records.len() && records[j].level > 0 {
                let child = records[j];
                if child.level == 1 && child.tag_id == tags::PARA_TEXT {
                    raw_para_text = child.data;
                    j += 1;
                    continue;
                }
                if child.level == 1 && child.tag_id == tags::CTRL_HEADER && child.data.len() >= 4 {
                    let cid = decode_ctrl_id(&child.data[..4]);
                    let ctrl_end = find_subtree_end(&records, j, child.level);
                    match &cid {
                        b"tbl " => {
                            let tid = table_counter;
                            table_counter += 1;
                            extract_hwp5_table_cells(
                                sec_idx,
                                tid,
                                &records[j..ctrl_end],
                                &mut table_cells,
                            );
                        }
                        b"eqed" => {
                            if let Some(script) = extract_hwp5_eqedit_script(&records[j..ctrl_end])
                            {
                                inline_extras.push((11, script));
                            }
                        }
                        b"gso " => {
                            let inner_text = extract_hwp5_nested_list_text(&records[j..ctrl_end]);
                            if !inner_text.is_empty() {
                                inline_extras.push((11, inner_text));
                            }
                        }
                        b"fn  " | b"en  " => {
                            let num = read_u16_le(child.data, 4).unwrap_or(1);
                            inline_extras.push((17, format!("[{num}]")));
                        }
                        _ => {}
                    }
                    j = ctrl_end;
                    continue;
                }
                j += 1;
            }

            if !raw_para_text.is_empty() {
                swar_decode_hwp5_with_extras(raw_para_text, &inline_extras, &mut text);
            } else if !inline_extras.is_empty() {
                for (_, s) in inline_extras {
                    text.push_str(&s);
                }
            }

            paragraphs.push(StreamedParagraph {
                section_index: sec_idx,
                paragraph_index: p_idx,
                para_shape_id,
                style_id,
                text,
            });
            i = j;
            continue;
        }
        i += 1;
    }

    if paragraphs.is_empty() {
        paragraphs.push(StreamedParagraph {
            section_index: sec_idx,
            paragraph_index: 0,
            para_shape_id: 0,
            style_id: 0,
            text: String::new(),
        });
    }

    StreamedSection {
        index: sec_idx,
        paragraphs,
        table_cells,
    }
}

fn swar_decode_hwp5_with_extras(raw: &[u8], extras: &[(u16, String)], out: &mut String) {
    if extras.is_empty() {
        swar_decode_hwp5_utf16le(raw, out);
        return;
    }
    let total_units = raw.len() / 2;
    let mut unit = 0usize;
    let mut extra_idx = 0usize;
    while unit < total_units {
        let ch = read_u16_le(raw, unit * 2).unwrap_or(0);
        if ch >= 32 {
            let next_ctrl = swar_find_next_utf16le_ctrl(raw, unit);
            swar_decode_hwp5_utf16le(&raw[unit * 2..next_ctrl * 2], out);
            unit = next_ctrl;
            continue;
        }
        match ch {
            11 | 17 => {
                if let Some((kind, s)) = extras.get(extra_idx)
                    && *kind == ch
                {
                    if ch == 11 && !out.is_empty() && !s.is_empty() && !out.ends_with(' ') {
                        // Shape/TextBox separator parity when preceded by text
                    }
                    out.push_str(s);
                    extra_idx += 1;
                }
                unit = unit.saturating_add(8);
            }
            1..=8 | 12 | 14..=16 | 18..=23 => {
                unit = unit.saturating_add(8);
            }
            9 => {
                out.push('\t');
                unit = unit.saturating_add(8);
            }
            10 => {
                out.push('\n');
                unit += 1;
            }
            24 => {
                out.push('-');
                unit += 1;
            }
            30 => {
                out.push('\u{00A0}');
                unit += 1;
            }
            31 => {
                out.push(' ');
                unit += 1;
            }
            _ => {
                unit += 1;
            }
        }
    }
}

fn find_subtree_end(records: &[RecordRef<'_>], start: usize, root_level: u16) -> usize {
    let mut k = start + 1;
    while k < records.len() && records[k].level > root_level {
        k += 1;
    }
    k
}

fn extract_hwp5_eqedit_script(subtree: &[RecordRef<'_>]) -> Option<String> {
    for rec in subtree {
        if rec.tag_id == tags::EQEDIT && rec.data.len() >= 6 {
            let char_len = usize::from(read_u16_le(rec.data, 4)?);
            let end = 6usize.saturating_add(char_len * 2).min(rec.data.len());
            let mut s = String::with_capacity(char_len);
            swar_decode_hwp5_utf16le(&rec.data[6..end], &mut s);
            return Some(s);
        }
    }
    None
}

fn extract_hwp5_nested_list_text(subtree: &[RecordRef<'_>]) -> String {
    let mut parts = Vec::new();
    for rec in subtree {
        if rec.tag_id == tags::PARA_TEXT && !rec.data.is_empty() {
            let mut s = String::new();
            swar_decode_hwp5_utf16le(rec.data, &mut s);
            if !s.is_empty() {
                parts.push(s);
            }
        }
    }
    parts.join(" ")
}

fn extract_hwp5_table_cells(
    sec_idx: usize,
    table_index: usize,
    subtree: &[RecordRef<'_>],
    out: &mut Vec<StreamedTableCell>,
) {
    let mut i = 0usize;
    while i < subtree.len() {
        let rec = subtree[i];
        // Cell LIST_HEADER at level 2 (under CTRL_HEADER at level 1)
        if rec.tag_id == tags::LIST_HEADER && rec.level == 2 && rec.data.len() >= 12 {
            // Standard HWP5 cell LIST_HEADER: para_count(2) + attr(4) + col(2) + row(2) + ...
            let col = read_u16_le(rec.data, 6).unwrap_or(0);
            let row = read_u16_le(rec.data, 8).unwrap_or(0);
            let cell_end = find_subtree_end(subtree, i, rec.level);
            let mut cell_lines = Vec::new();
            let mut k = i + 1;
            while k < cell_end {
                if subtree[k].tag_id == tags::PARA_HEADER && subtree[k].level == 3 {
                    let p_end = find_subtree_end(subtree, k, 3);
                    let mut p_text = String::new();
                    for sub in &subtree[k + 1..p_end] {
                        if sub.tag_id == tags::PARA_TEXT && sub.level == 4 {
                            swar_decode_hwp5_utf16le(sub.data, &mut p_text);
                        }
                    }
                    cell_lines.push(p_text);
                    k = p_end;
                    continue;
                }
                k += 1;
            }
            out.push(StreamedTableCell {
                section_index: sec_idx,
                table_index,
                row,
                col,
                text: cell_lines.join("\n"),
            });
            i = cell_end;
            continue;
        }
        i += 1;
    }
}

// ── HWPX Single-Section Streaming Reader ────────────────────────────────────

fn stream_hwpx_section_from_zip(
    bytes: &[u8],
    entry_path: &str,
    sec_idx: usize,
) -> Result<StreamedSection> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut file = archive.by_name(entry_path)?;
    let mut xml = String::new();
    file.read_to_string(&mut xml)?;
    Ok(stream_hwpx_section_xml(sec_idx, &xml))
}

/// Low-memory event-streaming HWPX section parser using SWAR XML scanning for text spans.
pub(crate) fn stream_hwpx_section_xml(sec_idx: usize, xml: &str) -> StreamedSection {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut paragraphs: Vec<StreamedParagraph> = Vec::new();
    let mut table_cells: Vec<StreamedTableCell> = Vec::new();
    let mut buf = Vec::new();

    // Container nesting stack to separate top-level section paragraphs from headers/footers/tables/footnotes.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scope {
        Body,
        Table(usize),
        TableCell {
            table_idx: usize,
            row: u16,
            col: u16,
        },
        SubContainer, // header, footer, footnote, endnote, hiddenComment, memo, caption
    }

    struct ParaBuf {
        scope: Scope,
        para_shape_id: u16,
        style_id: u16,
        text: String,
    }

    let mut scope_stack: Vec<Scope> = vec![Scope::Body];
    let mut para_stack: Vec<ParaBuf> = Vec::new();
    let mut table_counter = 0usize;
    let mut in_t = false;
    let mut in_eq_script = false;
    let mut cell_paras: Vec<String> = Vec::new();
    // Track `<hp:switch>` skipping (`<hp:default>` skipped when `<hp:case>` matched).
    let mut switch_stack: Vec<(bool, bool, usize)> = Vec::new(); // (matched, skipping, skip_depth)

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if let Some(top) = switch_stack.last_mut()
                    && top.1
                {
                    top.2 += 1;
                    buf.clear();
                    continue;
                }
                let qname = e.name();
                let local = xml_local_name(qname.as_ref());
                match local {
                    b"switch" => {
                        switch_stack.push((false, false, 0));
                    }
                    b"case" => {
                        if let Some(top) = switch_stack.last_mut() {
                            if !top.0 {
                                top.0 = true;
                                top.1 = false;
                            } else {
                                top.1 = true;
                                top.2 = 1;
                            }
                        }
                    }
                    b"default" => {
                        if let Some(top) = switch_stack.last_mut() {
                            if top.0 {
                                top.1 = true;
                                top.2 = 1;
                            } else {
                                top.0 = true;
                                top.1 = false;
                            }
                        }
                    }
                    b"header" | b"footer" | b"footNote" | b"endNote" | b"hiddenComment"
                    | b"memo" | b"caption" | b"masterPage" => {
                        scope_stack.push(Scope::SubContainer);
                    }
                    b"tbl" => {
                        let tid = table_counter;
                        table_counter += 1;
                        scope_stack.push(Scope::Table(tid));
                    }
                    b"tc" => {
                        let tid = scope_stack
                            .iter()
                            .rev()
                            .find_map(|s| match *s {
                                Scope::Table(id) => Some(id),
                                _ => None,
                            })
                            .unwrap_or(0);
                        cell_paras.clear();
                        scope_stack.push(Scope::TableCell {
                            table_idx: tid,
                            row: 0,
                            col: 0,
                        });
                    }
                    b"p" => {
                        let cur_scope = *scope_stack.last().unwrap_or(&Scope::Body);
                        para_stack.push(ParaBuf {
                            scope: cur_scope,
                            para_shape_id: xml_attr_u16(&e, b"paraPrIDRef").unwrap_or(0),
                            style_id: xml_attr_u16(&e, b"styleIDRef").unwrap_or(0),
                            text: String::new(),
                        });
                    }
                    b"t" => {
                        in_t = true;
                    }
                    b"script" => {
                        in_eq_script = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if switch_stack.last().is_some_and(|s| s.1) {
                    buf.clear();
                    continue;
                }
                let qname = e.name();
                let local = xml_local_name(qname.as_ref());
                match local {
                    b"cellAddr" => {
                        let col_val = xml_attr_u16(&e, b"colAddr").unwrap_or(0);
                        let row_val = xml_attr_u16(&e, b"rowAddr").unwrap_or(0);
                        if let Some(Scope::TableCell { row, col, .. }) = scope_stack.last_mut() {
                            *row = row_val;
                            *col = col_val;
                        }
                    }
                    b"tab" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push('\t');
                        }
                    }
                    b"lineBreak" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push('\n');
                        }
                    }
                    b"nbSpace" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push('\u{00A0}');
                        }
                    }
                    b"fwSpace" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push(' ');
                        }
                    }
                    b"hyphen" => {
                        if let Some(p) = para_stack.last_mut() {
                            p.text.push('-');
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(t)) => {
                if switch_stack.last().is_some_and(|s| s.1) {
                    buf.clear();
                    continue;
                }
                if (in_t || in_eq_script)
                    && let Some(p) = para_stack.last_mut()
                    && matches!(p.scope, Scope::Body | Scope::TableCell { .. })
                {
                    let raw = t.as_ref();
                    // Fast SWAR check: if zero `&` or `<` bytes exist in raw text, copy directly without entity unescaping!
                    if swar_find_xml_special(raw, 0) == raw.len() {
                        if let Ok(s) = std::str::from_utf8(raw) {
                            p.text.push_str(s);
                        }
                    } else if let Ok(unesc) = t.unescape() {
                        p.text.push_str(&unesc);
                    }
                }
            }
            Ok(Event::End(e)) => {
                if let Some(top) = switch_stack.last_mut()
                    && top.1
                {
                    if top.2 > 0 {
                        top.2 -= 1;
                    }
                    if top.2 == 0 {
                        top.1 = false;
                    }
                    buf.clear();
                    continue;
                }
                let qname = e.name();
                let local = xml_local_name(qname.as_ref());
                match local {
                    b"switch" => {
                        switch_stack.pop();
                    }
                    b"t" => in_t = false,
                    b"script" => in_eq_script = false,
                    b"p" => {
                        if let Some(finished) = para_stack.pop() {
                            match finished.scope {
                                Scope::Body => {
                                    let p_idx = paragraphs.len();
                                    paragraphs.push(StreamedParagraph {
                                        section_index: sec_idx,
                                        paragraph_index: p_idx,
                                        para_shape_id: finished.para_shape_id,
                                        style_id: finished.style_id,
                                        text: finished.text,
                                    });
                                }
                                Scope::TableCell { .. } => {
                                    cell_paras.push(finished.text);
                                }
                                _ => {}
                            }
                        }
                    }
                    b"tc" => {
                        if let Some(Scope::TableCell {
                            table_idx,
                            row,
                            col,
                        }) = scope_stack.pop()
                        {
                            table_cells.push(StreamedTableCell {
                                section_index: sec_idx,
                                table_index: table_idx,
                                row,
                                col,
                                text: cell_paras.join("\n"),
                            });
                            cell_paras.clear();
                        }
                    }
                    b"tbl" => {
                        if matches!(scope_stack.last(), Some(Scope::Table(_))) {
                            scope_stack.pop();
                        }
                    }
                    b"header" | b"footer" | b"footNote" | b"endNote" | b"hiddenComment"
                    | b"memo" | b"caption" | b"masterPage" => {
                        if matches!(scope_stack.last(), Some(Scope::SubContainer)) {
                            scope_stack.pop();
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if paragraphs.is_empty() {
        paragraphs.push(StreamedParagraph {
            section_index: sec_idx,
            paragraph_index: 0,
            para_shape_id: 0,
            style_id: 0,
            text: String::new(),
        });
    }

    StreamedSection {
        index: sec_idx,
        paragraphs,
        table_cells,
    }
}

// ── HML Single-Pass Streamer ────────────────────────────────────────────────

fn stream_hml_sections(xml: &str) -> Vec<StreamedSection> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut sections: Vec<StreamedSection> = Vec::new();
    let mut cur_paras: Vec<StreamedParagraph> = Vec::new();
    let mut cur_cells: Vec<StreamedTableCell> = Vec::new();
    let mut cur_text = String::new();
    let mut in_body = false;
    let mut in_char = false;
    let mut in_p = false;
    let mut in_table = false;
    let mut in_cell = false;
    let mut table_idx = 0usize;
    let mut cell_row = 0u16;
    let mut cell_col = 0u16;
    let mut cell_lines: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_uppercase();
                match tag.as_str() {
                    "TAIL" => break, // Skip `<TAIL><BINDATASTORAGE>` completely!
                    "BODY" => in_body = true,
                    "SECTION" if in_body => {
                        cur_paras.clear();
                        cur_cells.clear();
                    }
                    "TABLE" if in_body => {
                        in_table = true;
                        cell_row = 0;
                    }
                    "ROW" if in_table => {
                        cell_col = 0;
                    }
                    "CELL" if in_table => {
                        in_cell = true;
                        cell_lines.clear();
                    }
                    "P" if in_body => {
                        in_p = true;
                        cur_text.clear();
                    }
                    "CHAR" if in_p => in_char = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_uppercase();
                if in_p {
                    match tag.as_str() {
                        "TAB" => cur_text.push('\t'),
                        "LINEBREAK" => cur_text.push('\n'),
                        "HYPHEN" => cur_text.push('-'),
                        "NBSPACE" => cur_text.push('\u{00A0}'),
                        "FWSPACE" => cur_text.push(' '),
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if in_char {
                    let raw = t.as_ref();
                    if swar_find_xml_special(raw, 0) == raw.len() {
                        if let Ok(s) = std::str::from_utf8(raw) {
                            cur_text.push_str(s);
                        }
                    } else if let Ok(unesc) = t.unescape() {
                        cur_text.push_str(&unesc);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_uppercase();
                match tag.as_str() {
                    "CHAR" => in_char = false,
                    "P" if in_p => {
                        if in_cell {
                            cell_lines.push(std::mem::take(&mut cur_text));
                        } else {
                            let p_idx = cur_paras.len();
                            cur_paras.push(StreamedParagraph {
                                section_index: sections.len(),
                                paragraph_index: p_idx,
                                para_shape_id: 0,
                                style_id: 0,
                                text: std::mem::take(&mut cur_text),
                            });
                        }
                        in_p = false;
                    }
                    "CELL" if in_cell => {
                        cur_cells.push(StreamedTableCell {
                            section_index: sections.len(),
                            table_index: table_idx,
                            row: cell_row,
                            col: cell_col,
                            text: cell_lines.join("\n"),
                        });
                        cell_col = cell_col.saturating_add(1);
                        in_cell = false;
                    }
                    "ROW" if in_table => {
                        cell_row = cell_row.saturating_add(1);
                    }
                    "TABLE" if in_table => {
                        table_idx += 1;
                        in_table = false;
                    }
                    "SECTION" if in_body => {
                        sections.push(StreamedSection {
                            index: sections.len(),
                            paragraphs: std::mem::take(&mut cur_paras),
                            table_cells: std::mem::take(&mut cur_cells),
                        });
                    }
                    "BODY" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    sections
}

#[inline]
fn xml_local_name(raw: &[u8]) -> &[u8] {
    match raw.iter().rposition(|&b| b == b':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

fn xml_attr_u16(e: &quick_xml::events::BytesStart<'_>, target: &[u8]) -> Option<u16> {
    for attr in e.attributes().flatten() {
        if xml_local_name(attr.key.as_ref()) == target
            && let Ok(v) = attr.unescape_value()
        {
            return v.trim().parse::<u16>().ok();
        }
    }
    None
}

fn parse_section_number(s: &str) -> Option<usize> {
    let idx = s
        .rfind(|c: char| !c.is_ascii_digit())
        .map(|i| i + 1)
        .unwrap_or(0);
    s[idx..].parse::<usize>().ok()
}

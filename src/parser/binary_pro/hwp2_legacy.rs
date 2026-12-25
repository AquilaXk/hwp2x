//! Clean-room Legacy HWP 2.x (`V2.00` / `V2.10`) & HWP 1.5x KSSM / Johab Importer.
//!
//! Decodes 1990s Hancom HWP binary archives (`HWP Document File V2.10`, `V2.00`, `V1.5x`)
//! into the canonical [`crate::model::Document`] IR so historical Korean archives migrate
//! cleanly to HWPX / Markdown / PDF.
//!
//! Features:
//! - Exact 30-byte signature & version detection (`V1.5x`, `V2.00`, `V2.10`)
//! - 128-byte fixed Document Information header (paper size, orientation, margins, flags)
//! - 1008-byte Document Summary block decoding via [`crate::parser::hwp3::johab`]
//! - Bounded raw-deflate body decompression (for compressed V2.x files) with zip-bomb guard
//! - Dual body decoder: 16-bit LE `hnchar` stream (V2.00/V2.10) & mixed 8-bit ASCII / 16-bit BE
//!   KSSM Johab stream (V1.5x DOS)
//! - Legacy special-code filtering (`0x0000..=0x001F`), tab & page-break preservation
//! - Clean-room HWP 2.x & 1.5x binary encoders for testing and round-trip verification
//!
//! 100% safe Rust, WASM-compatible.

use crate::error::{DiagnosticContext, Hwp2xError, Result};
use crate::model::{
    DocInfo, Document, DocumentFormat, DocumentSummary, DocumentVersion, InlineControl, PageDef,
    Paragraph, Run, Section,
};
use crate::parser::hwp3::johab::{
    decode_hnchar_field, encode_hnchar_string, push_hnchar, write_hnchar_field,
};
use crate::units::{HwpUnit, Margins};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// Standard 30-byte HWP 2.10 signature.
pub const HWP21_SIGNATURE: &[u8; 30] = b"HWP Document File V2.10 \x1A\x01\x02\x03\x04\x05";
/// Standard 30-byte HWP 2.00 signature.
pub const HWP20_SIGNATURE: &[u8; 30] = b"HWP Document File V2.00 \x1A\x01\x02\x03\x04\x05";
/// Standard 30-byte HWP 1.52 signature.
pub const HWP15_SIGNATURE: &[u8; 30] = b"HWP Document File V1.52 \x1A\x01\x02\x03\x04\x05";

/// Fixed 128-byte legacy Document Information header length.
pub const HWP2_DOC_INFO_LEN: usize = 128;
/// Fixed 1008-byte legacy Document Summary length (9 fields × 56 `hnchar` units).
pub const HWP2_SUMMARY_LEN: usize = 1008;

const MAX_HWP2_BODY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_HWP2_INFLATE_RATIO: u64 = 256;

/// Recognized legacy HWP 1.5x / 2.x format revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Hwp2Version {
    /// HWP 1.5x (e.g. 1.50, 1.51, 1.52, 1.53); stores the minor digit `0..=9`.
    V1_5(u8),
    /// HWP 2.00.
    V2_00,
    /// HWP 2.10.
    V2_10,
}

impl Hwp2Version {
    /// Convert to canonical [`DocumentVersion`].
    pub const fn to_document_version(self, sub_revision: u8) -> DocumentVersion {
        match self {
            Self::V1_5(patch) => DocumentVersion {
                major: 1,
                minor: 5,
                build: patch,
                revision: sub_revision,
            },
            Self::V2_00 => DocumentVersion {
                major: 2,
                minor: 0,
                build: 0,
                revision: sub_revision,
            },
            Self::V2_10 => DocumentVersion {
                major: 2,
                minor: 1,
                build: 0,
                revision: sub_revision,
            },
        }
    }

    /// Canonical 30-byte file signature for this version.
    pub const fn signature(self) -> [u8; 30] {
        match self {
            Self::V2_10 => *HWP21_SIGNATURE,
            Self::V2_00 => *HWP20_SIGNATURE,
            Self::V1_5(patch) => {
                let mut sig = *HWP15_SIGNATURE;
                sig[22] = b'0' + (patch % 10);
                sig
            }
        }
    }
}

/// Detect whether `bytes` begins with an HWP 1.5x, 2.00, or 2.10 file signature.
pub fn detect_hwp2_version(bytes: &[u8]) -> Option<Hwp2Version> {
    if bytes.len() < 30 {
        return None;
    }
    if &bytes[..19] != b"HWP Document File V" {
        return None;
    }
    match &bytes[19..23] {
        b"2.10" => Some(Hwp2Version::V2_10),
        b"2.00" => Some(Hwp2Version::V2_00),
        [b'1', b'.', b'5', patch] if patch.is_ascii_digit() => {
            Some(Hwp2Version::V1_5(patch - b'0'))
        }
        _ => None,
    }
}

/// Text stream encoding detected for the legacy body payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LegacyTextEncoding {
    /// 16-bit little-endian `hnchar` units (standard in HWP 2.00 / 2.10).
    Hnchar16Le,
    /// Mixed 8-bit ASCII (`< 0x80`) + 16-bit big-endian KSSM Johab (`>= 0x80`, HWP 1.5x DOS).
    KssmMixedByte,
}

/// Parsed legacy HWP 1.5x / 2.x fixed header metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hwp2Header {
    pub version: Hwp2Version,
    pub paper_kind: u8,
    pub landscape: bool,
    pub page_def: PageDef,
    pub encryption_mode: u16,
    pub compressed: bool,
    pub sub_revision: u8,
    pub info_block_len: usize,
    pub has_summary_block: bool,
    pub summary: DocumentSummary,
}

/// Diagnostic statistics emitted while importing a legacy HWP 2.x / 1.5x binary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hwp2ParseStats {
    pub encoding: Option<LegacyTextEncoding>,
    pub paragraph_count: usize,
    pub page_count: usize,
    pub decoded_chars: usize,
    pub filtered_special_codes: usize,
    pub decompressed_body_bytes: usize,
}

/// Full result of importing a legacy HWP 2.x / 1.5x document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hwp2ParseResult {
    pub document: Document,
    pub header: Hwp2Header,
    pub stats: Hwp2ParseStats,
}

#[inline]
fn rd_u16(b: &[u8], off: usize) -> u16 {
    b.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .unwrap_or(0)
}

/// Convert legacy Hancom 1/1800-inch unit (`hunit` in HWP 2.x/3.x) into canonical `HwpUnit` (1/7200 inch).
#[inline]
fn legacy_unit_to_hwpunit(raw: u16) -> HwpUnit {
    HwpUnit::new(i32::from(raw) * 4)
}

fn parse_doc_info_block(version: Hwp2Version, raw: &[u8]) -> Hwp2Header {
    let paper_kind = raw[4];
    let landscape = raw[5] != 0;
    let raw_height = rd_u16(raw, 6);
    let raw_width = rd_u16(raw, 8);
    let raw_top = rd_u16(raw, 10);
    let raw_bottom = rd_u16(raw, 12);
    let raw_left = rd_u16(raw, 14);
    let raw_right = rd_u16(raw, 16);
    let raw_header = rd_u16(raw, 18);
    let raw_footer = rd_u16(raw, 20);

    let mut page_def = PageDef {
        landscape,
        ..PageDef::default()
    };
    if raw_width >= 2000 && raw_height >= 2000 {
        page_def.width = legacy_unit_to_hwpunit(raw_width);
        page_def.height = legacy_unit_to_hwpunit(raw_height);
    }
    if raw_left > 0 || raw_right > 0 || raw_top > 0 || raw_bottom > 0 {
        page_def.margins = Margins {
            left: if raw_left > 0 {
                legacy_unit_to_hwpunit(raw_left)
            } else {
                page_def.margins.left
            },
            right: if raw_right > 0 {
                legacy_unit_to_hwpunit(raw_right)
            } else {
                page_def.margins.right
            },
            top: if raw_top > 0 {
                legacy_unit_to_hwpunit(raw_top)
            } else {
                page_def.margins.top
            },
            bottom: if raw_bottom > 0 {
                legacy_unit_to_hwpunit(raw_bottom)
            } else {
                page_def.margins.bottom
            },
        };
    }
    if raw_header > 0 {
        page_def.header_margin = legacy_unit_to_hwpunit(raw_header);
    }
    if raw_footer > 0 {
        page_def.footer_margin = legacy_unit_to_hwpunit(raw_footer);
    }

    let encryption_mode = rd_u16(raw, 96);
    let compressed = !matches!(version, Hwp2Version::V1_5(_)) && raw[124] != 0;
    let sub_revision = raw[125];
    let info_block_len = if matches!(version, Hwp2Version::V1_5(_)) {
        0
    } else {
        usize::from(rd_u16(raw, 126))
    };

    Hwp2Header {
        version,
        paper_kind,
        landscape,
        page_def,
        encryption_mode,
        compressed,
        sub_revision,
        info_block_len,
        has_summary_block: false,
        summary: DocumentSummary::default(),
    }
}

fn parse_summary_block(raw: &[u8]) -> DocumentSummary {
    let field = |idx: usize| -> String {
        let start = idx * 112;
        let end = start + 112;
        if end <= raw.len() {
            decode_hnchar_field(&raw[start..end])
        } else {
            String::new()
        }
    };
    let title = field(0);
    let subject = field(1);
    let author = field(2);
    let date = field(3);
    let kw1 = field(4);
    let kw2 = field(5);
    let keywords = match (kw1.is_empty(), kw2.is_empty()) {
        (true, true) => String::new(),
        (false, true) => kw1,
        (true, false) => kw2,
        (false, false) => format!("{kw1}, {kw2}"),
    };
    DocumentSummary {
        title,
        author,
        subject,
        keywords,
        created: date,
        modified: String::new(),
    }
}

/// Parse a legacy HWP 2.10, 2.00, or 1.5x binary into a canonical [`Document`].
pub fn parse_hwp2_legacy(bytes: &[u8]) -> Result<Document> {
    parse_hwp2_legacy_detailed(bytes).map(|r| r.document)
}

/// Parse a legacy HWP 2.10, 2.00, or 1.5x binary returning full header metadata and parse statistics.
pub fn parse_hwp2_legacy_detailed(bytes: &[u8]) -> Result<Hwp2ParseResult> {
    let version = detect_hwp2_version(bytes).ok_or_else(|| {
        Hwp2xError::InvalidFormat(
            "Unrecognized legacy HWP 2.x/1.5x signature (expected 'HWP Document File V2.10/V2.00/V1.5x')"
                .to_string(),
        )
    })?;

    if bytes.len() < 30 + HWP2_DOC_INFO_LEN {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Truncated legacy HWP {:?} header: {} bytes (need at least {})",
            version,
            bytes.len(),
            30 + HWP2_DOC_INFO_LEN
        )));
    }

    let mut header = parse_doc_info_block(version, &bytes[30..30 + HWP2_DOC_INFO_LEN]);
    let mut pos = 30 + HWP2_DOC_INFO_LEN;

    // 1008-byte Document Summary block (present in V2.10/V2.00, optional in V1.5x if large enough & header flag)
    let expects_summary = !matches!(version, Hwp2Version::V1_5(_))
        || (bytes[30 + 123] == 1 && pos + HWP2_SUMMARY_LEN <= bytes.len());
    if expects_summary && pos + HWP2_SUMMARY_LEN <= bytes.len() {
        header.summary = parse_summary_block(&bytes[pos..pos + HWP2_SUMMARY_LEN]);
        header.has_summary_block = true;
        pos += HWP2_SUMMARY_LEN;
    }

    // Optional pre-body info block
    if header.info_block_len > 0 {
        if pos.saturating_add(header.info_block_len) > bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Truncated legacy HWP pre-body info block ({} bytes at offset 0x{pos:x})",
                header.info_block_len
            ))
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        pos += header.info_block_len;
    }

    if header.encryption_mode != 0 {
        return Err(Hwp2xError::Unsupported(format!(
            "PasswordRequired: Legacy HWP {:?} document is password-protected (mode={})",
            version, header.encryption_mode
        ))
        .with_context(DiagnosticContext::new().with_offset(30 + 96).with_hint(
            "Decrypt or re-save the legacy HWP 2.x file without password before migrating.",
        )));
    }

    // Decompress body stream if compressed flag is set
    let body_raw = if header.compressed {
        if pos >= bytes.len() {
            return Err(Hwp2xError::InvalidFormat(
                "Truncated compressed legacy HWP 2.x body stream".to_string(),
            )
            .with_context(DiagnosticContext::new().with_offset(pos)));
        }
        let compressed_slice = &bytes[pos..];
        let dec = DeflateDecoder::new(compressed_slice);
        let mut limited = dec.take(MAX_HWP2_BODY_BYTES + 1);
        let mut out = Vec::new();
        limited.read_to_end(&mut out).map_err(|e| {
            Hwp2xError::InvalidFormat(format!("Failed to inflate legacy HWP 2.x body stream: {e}"))
                .with_context(DiagnosticContext::new().with_offset(pos))
        })?;
        if (out.len() as u64) > MAX_HWP2_BODY_BYTES {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Inflated legacy HWP 2.x body exceeds {MAX_HWP2_BODY_BYTES}-byte safety limit"
            )));
        }
        let comp_len = (compressed_slice.len() as u64).max(1);
        if out.len() > 1024 * 1024 && (out.len() as u64) / comp_len > MAX_HWP2_INFLATE_RATIO {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Inflated legacy HWP 2.x body exceeds maximum ratio ({MAX_HWP2_INFLATE_RATIO}x)"
            )));
        }
        out
    } else if pos < bytes.len() {
        bytes[pos..].to_vec()
    } else {
        Vec::new()
    };

    let mut stats = Hwp2ParseStats {
        decompressed_body_bytes: body_raw.len(),
        page_count: 1,
        ..Hwp2ParseStats::default()
    };

    let encoding = select_legacy_encoding(version, &body_raw);
    stats.encoding = Some(encoding);

    let paragraphs = match encoding {
        LegacyTextEncoding::Hnchar16Le => decode_hnchar16_body(&body_raw, &mut stats),
        LegacyTextEncoding::KssmMixedByte => decode_kssm_mixed_body(&body_raw, &mut stats),
    };

    let mut section = Section::new(0);
    section.page_def = header.page_def;
    section.paragraphs = if paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        paragraphs
    };
    stats.paragraph_count = section.paragraphs.len();

    let doc = Document {
        format: DocumentFormat::Hwp3,
        version: header.version.to_document_version(header.sub_revision),
        summary: header.summary.clone(),
        doc_info: DocInfo::default(),
        sections: vec![section],
        unsupported_elements: Vec::new(),
    };

    Ok(Hwp2ParseResult {
        document: doc,
        header,
        stats,
    })
}

/// Heuristic to distinguish 16-bit LE `hnchar` (HWP 2.00/2.10) vs mixed 8-bit ASCII / 16-bit BE KSSM (HWP 1.5x).
fn select_legacy_encoding(version: Hwp2Version, body: &[u8]) -> LegacyTextEncoding {
    if matches!(version, Hwp2Version::V1_5(_)) {
        // Check if body looks unmistakably like 16-bit LE ASCII (`[ascii, 0x00]` pairs).
        if body.len() >= 4 && body.len().is_multiple_of(2) {
            let pairs = body.len() / 2;
            let le_ascii_pairs = body
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|c| (0x20..=0x7E).contains(&c[0]) && c[1] == 0x00)
                .count();
            let le_cr_pairs = body
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|c| c[0] == 0x0D && c[1] == 0x00)
                .count();
            if le_ascii_pairs * 2 > pairs || (le_cr_pairs > 0 && body.contains(&0x00)) {
                return LegacyTextEncoding::Hnchar16Le;
            }
        }
        return LegacyTextEncoding::KssmMixedByte;
    }
    LegacyTextEncoding::Hnchar16Le
}

/// Number of extra `u16` sentinel/trailer words following legacy HWP 2.x inline special codes
/// when encoded in HWP 2.x / 3.x inline special-char format (0 for standalone control codes).
fn legacy_special_code_extra_u16s(code: u16, remaining_u16s: &[u16]) -> usize {
    // In HWP 2.x/3.x inline special-code format, codes 5..=28 may carry a short fixed header
    // bracketed by a repeated sentinel `code` word (e.g. `[code, payload..., code]`).
    // If a matching closing sentinel appears within 16 words, skip the bracketed control payload cleanly.
    if (5..=28).contains(&code)
        && code != 9
        && code != 12
        && code != 13
        && code != 26
        && let Some(close_idx) = remaining_u16s.iter().take(16).position(|&w| w == code)
    {
        return close_idx + 1;
    }
    0
}

fn flush_paragraph(
    paragraphs: &mut Vec<Paragraph>,
    runs: &mut Vec<Run>,
    text_buf: &mut String,
    pending_page_break: &mut bool,
) {
    if !text_buf.is_empty() {
        runs.push(Run::text(0, std::mem::take(text_buf)));
    }
    let para = Paragraph {
        id: paragraphs.len() as u32,
        page_break: *pending_page_break,
        runs: std::mem::take(runs),
        ..Paragraph::default()
    };
    *pending_page_break = false;
    paragraphs.push(para);
}

fn decode_hnchar16_body(body: &[u8], stats: &mut Hwp2ParseStats) -> Vec<Paragraph> {
    let units: Vec<u16> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();

    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut runs: Vec<Run> = Vec::new();
    let mut text_buf = String::new();
    let mut pending_page_break = false;

    let mut i = 0usize;
    while i < units.len() {
        let code = units[i];
        i += 1;

        match code {
            0x0000 => {
                // NUL padding / end-of-record marker
                stats.filtered_special_codes += 1;
            }
            0x0009 => {
                if !text_buf.is_empty() {
                    runs.push(Run::text(0, std::mem::take(&mut text_buf)));
                }
                runs.push(Run::control(0, InlineControl::Tab));
            }
            0x000C | 0x001A => {
                // Form Feed or explicit HWP 2.x Page Break control
                stats.filtered_special_codes += 1;
                if !text_buf.is_empty() || !runs.is_empty() {
                    flush_paragraph(
                        &mut paragraphs,
                        &mut runs,
                        &mut text_buf,
                        &mut pending_page_break,
                    );
                }
                pending_page_break = true;
                stats.page_count += 1;
            }
            0x000D => {
                flush_paragraph(
                    &mut paragraphs,
                    &mut runs,
                    &mut text_buf,
                    &mut pending_page_break,
                );
            }
            0x001E => {
                text_buf.push('-');
                stats.decoded_chars += 1;
            }
            0x001F => {
                text_buf.push('\u{00A0}');
                stats.decoded_chars += 1;
            }
            c if c < 0x0020 => {
                stats.filtered_special_codes += 1;
                let skip = legacy_special_code_extra_u16s(c, &units[i..]);
                i = i.saturating_add(skip).min(units.len());
            }
            other => {
                let before = text_buf.len();
                push_hnchar(&mut text_buf, other);
                if text_buf.len() > before {
                    stats.decoded_chars += 1;
                }
            }
        }
    }

    if !text_buf.is_empty() || !runs.is_empty() {
        flush_paragraph(
            &mut paragraphs,
            &mut runs,
            &mut text_buf,
            &mut pending_page_break,
        );
    }

    paragraphs
}

fn decode_kssm_mixed_body(body: &[u8], stats: &mut Hwp2ParseStats) -> Vec<Paragraph> {
    let mut paragraphs: Vec<Paragraph> = Vec::new();
    let mut runs: Vec<Run> = Vec::new();
    let mut text_buf = String::new();
    let mut pending_page_break = false;

    let mut i = 0usize;
    while i < body.len() {
        let b0 = body[i];
        i += 1;

        if b0 < 0x80 {
            match b0 {
                0x00 => {
                    stats.filtered_special_codes += 1;
                }
                0x09 => {
                    if !text_buf.is_empty() {
                        runs.push(Run::text(0, std::mem::take(&mut text_buf)));
                    }
                    runs.push(Run::control(0, InlineControl::Tab));
                }
                0x0C => {
                    // Form Feed -> page break
                    stats.filtered_special_codes += 1;
                    if !text_buf.is_empty() || !runs.is_empty() {
                        flush_paragraph(
                            &mut paragraphs,
                            &mut runs,
                            &mut text_buf,
                            &mut pending_page_break,
                        );
                    }
                    pending_page_break = true;
                    stats.page_count += 1;
                }
                0x1A => {
                    // DOS EOF if at tail, otherwise legacy page break marker
                    stats.filtered_special_codes += 1;
                    if i >= body.len() {
                        break;
                    }
                    if !text_buf.is_empty() || !runs.is_empty() {
                        flush_paragraph(
                            &mut paragraphs,
                            &mut runs,
                            &mut text_buf,
                            &mut pending_page_break,
                        );
                    }
                    pending_page_break = true;
                    stats.page_count += 1;
                }
                0x0D => {
                    if i < body.len() && body[i] == 0x0A {
                        i += 1;
                    }
                    flush_paragraph(
                        &mut paragraphs,
                        &mut runs,
                        &mut text_buf,
                        &mut pending_page_break,
                    );
                }
                0x0A => {
                    flush_paragraph(
                        &mut paragraphs,
                        &mut runs,
                        &mut text_buf,
                        &mut pending_page_break,
                    );
                }
                0x1E => {
                    text_buf.push('-');
                    stats.decoded_chars += 1;
                }
                0x1F => {
                    text_buf.push('\u{00A0}');
                    stats.decoded_chars += 1;
                }
                c if c < 0x20 => {
                    // Legacy HWP 1.5x attribute/special escape codes: filter cleanly
                    stats.filtered_special_codes += 1;
                }
                ascii => {
                    text_buf.push(char::from(ascii));
                    stats.decoded_chars += 1;
                }
            }
        } else if i < body.len() {
            let b1 = body[i];
            i += 1;
            let johab_u16 = u16::from_be_bytes([b0, b1]);
            let before = text_buf.len();
            push_hnchar(&mut text_buf, johab_u16);
            if text_buf.len() > before {
                stats.decoded_chars += 1;
            }
        }
    }

    if !text_buf.is_empty() || !runs.is_empty() {
        flush_paragraph(
            &mut paragraphs,
            &mut runs,
            &mut text_buf,
            &mut pending_page_break,
        );
    }

    paragraphs
}

// ---------------------------------------------------------------------------
// Clean-Room Legacy HWP 2.x / 1.5x Binary Encoders (for tests & archival tools)
// ---------------------------------------------------------------------------

/// Build a clean-room legacy HWP 2.00 or 2.10 binary with 128-byte DocInfo, 1008-byte Summary,
/// KSSM/Johab `hnchar` paragraphs, optional page breaks (by 0-based paragraph index), and optional deflate compression.
pub fn encode_hwp2_legacy(
    version: Hwp2Version,
    title: &str,
    author: &str,
    paragraphs: &[&str],
    page_breaks_before: &[usize],
    compress: bool,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(&version.signature());

    // 128-byte DocInfo block (A4 defaults in 1/1800-inch units)
    let mut doc_info = [0u8; HWP2_DOC_INFO_LEN];
    doc_info[4] = 3; // A4
    doc_info[5] = 0; // Portrait
    doc_info[6..8].copy_from_slice(&21_047u16.to_le_bytes()); // 297 mm
    doc_info[8..10].copy_from_slice(&14_882u16.to_le_bytes()); // 210 mm
    doc_info[10..12].copy_from_slice(&1_417u16.to_le_bytes()); // top 20 mm
    doc_info[12..14].copy_from_slice(&1_063u16.to_le_bytes()); // bottom 15 mm
    doc_info[14..16].copy_from_slice(&2_126u16.to_le_bytes()); // left 30 mm
    doc_info[16..18].copy_from_slice(&2_126u16.to_le_bytes()); // right 30 mm
    doc_info[18..20].copy_from_slice(&1_063u16.to_le_bytes()); // header 15 mm
    doc_info[20..22].copy_from_slice(&1_063u16.to_le_bytes()); // footer 15 mm
    doc_info[123] = 1; // summary present flag
    doc_info[124] = u8::from(compress && !matches!(version, Hwp2Version::V1_5(_)));
    out.extend_from_slice(&doc_info);

    // 1008-byte Summary block
    let mut summary = vec![0u8; HWP2_SUMMARY_LEN];
    write_hnchar_field(&mut summary[0..112], title);
    write_hnchar_field(&mut summary[224..336], author);
    out.extend_from_slice(&summary);

    // Body stream (16-bit LE hnchar)
    let mut body = Vec::new();
    for (idx, para) in paragraphs.iter().enumerate() {
        if page_breaks_before.contains(&idx) {
            body.extend_from_slice(&0x000Cu16.to_le_bytes());
        }
        for unit in encode_hnchar_string(para) {
            body.extend_from_slice(&unit.to_le_bytes());
        }
        body.extend_from_slice(&0x000Du16.to_le_bytes());
    }

    if compress && !matches!(version, Hwp2Version::V1_5(_)) {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&body)?;
        let compressed_body = enc.finish()?;
        out.extend_from_slice(&compressed_body);
    } else {
        out.extend_from_slice(&body);
    }

    Ok(out)
}

/// Build a clean-room legacy HWP 1.5x binary using mixed 8-bit ASCII + 16-bit BE KSSM Johab bytes.
pub fn encode_hwp15_kssm(
    patch: u8,
    title: &str,
    author: &str,
    paragraphs: &[&str],
    page_breaks_before: &[usize],
) -> Result<Vec<u8>> {
    let version = Hwp2Version::V1_5(patch);
    let mut out = Vec::new();
    out.extend_from_slice(&version.signature());

    let mut doc_info = [0u8; HWP2_DOC_INFO_LEN];
    doc_info[4] = 3; // A4
    doc_info[123] = 1; // summary present
    out.extend_from_slice(&doc_info);

    let mut summary = vec![0u8; HWP2_SUMMARY_LEN];
    write_hnchar_field(&mut summary[0..112], title);
    write_hnchar_field(&mut summary[224..336], author);
    out.extend_from_slice(&summary);

    for (idx, para) in paragraphs.iter().enumerate() {
        if page_breaks_before.contains(&idx) {
            out.push(0x0C);
        }
        for unit in encode_hnchar_string(para) {
            if unit < 0x0080 {
                out.push(unit as u8);
            } else {
                out.extend_from_slice(&unit.to_be_bytes());
            }
        }
        out.push(0x0D);
    }

    Ok(out)
}

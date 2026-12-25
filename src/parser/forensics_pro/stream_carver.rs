//! Best-Effort Damaged / Truncated Document Carver & Recovery Engine.
//!
//! Salvages readable text, tables, XML entries, and embedded images from corrupted or
//! truncated containers without requiring intact headers or directories:
//! - Raw sector-level Zlib / Deflate stream signature scanner ([`scan_deflate_streams`])
//!   with prefix-salvaging bounded inflation.
//! - HWP 5.0 TLV record resynchronization engine ([`resync_hwp5_records`]) with 2-record
//!   lookahead verification across corrupted/zeroed holes and table/paragraph reconstruction.
//! - Embedded image carver ([`carve_embedded_images`]) for PNG, JPEG, BMP, GIF, WebP, and EMF
//!   with structural trailer parsing and header/CRC validation.
//! - EOCD-less broken HWPX / ZIP Local File Header (`PK\x03\x04`) carver
//!   ([`carve_zip_local_headers`]) supporting both declared sizes and bit-3 Data Descriptors
//!   (`compressed_size == 0`) with IEEE 802.3 CRC-32 verification ([`crc32_ieee`]).
//! - Truncated UTF-16LE ([`repair_truncated_utf16le`]) and XML fragment
//!   ([`repair_truncated_xml`]) repairers.
//!
//! 100% pure safe Rust, zero `unsafe`, WASM32-safe.

use super::polyglot_security::{is_hwp5_extended_or_inline_ctrl, is_zlib_header};
use super::{ForensicsConfig, ZIP_LFH_MAGIC, find_subslice};
use crate::model::{
    Document, DocumentFormat, InlineControl, Paragraph, Run, Section, Table, TableCell, TableRow,
};
use crate::parser::hwp5::record::{tags, unpack_record_header};
use crate::units::HwpUnit;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use serde::{Deserialize, Serialize};
use std::io::Read;

const ZIP_DATA_DESC_MAGIC: [u8; 4] = [0x50, 0x4B, 0x07, 0x08];
const ZIP_CD_MAGIC: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
const CARVE_CHUNK_BYTES: usize = 4096;

/// Precomputed IEEE 802.3 CRC-32 table (polynomial `0xEDB8_8320`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0usize;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute standard IEEE 802.3 CRC-32 checksum (used by ZIP and PNG).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

// ============================================================================
// Core Carving Data Structures
// ============================================================================

/// Semantic classification of a carved compressed stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CarvedStreamKind {
    Hwp5DocInfo,
    Hwp5BodyTextSection,
    Hwp5ViewText,
    XmlPayload,
    ImageAsset,
    UnknownBinary,
}

/// A decompressed stream salvaged by scanning raw sectors/offsets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarvedDeflateStream {
    pub raw_offset: usize,
    pub compressed_consumed: usize,
    pub decompressed_len: usize,
    pub codec: String,
    pub truncated: bool,
    pub kind: CarvedStreamKind,
    pub confidence_score: u32,
    #[serde(skip)]
    pub payload: Vec<u8>,
}

/// A single HWP 5.0 TLV record recovered during normal or resynchronized parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarvedRecord {
    pub offset: usize,
    pub tag_id: u16,
    pub level: u16,
    pub declared_size: usize,
    pub truncated: bool,
    pub after_resync: bool,
    #[serde(skip)]
    pub data: Vec<u8>,
}

/// Diagnostic record emitted whenever the HWP 5.0 TLV parser loses sync and resynchronizes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResyncEvent {
    pub lost_offset: usize,
    pub resumed_offset: usize,
    pub skipped_bytes: usize,
    pub recovered_tag_id: u16,
    pub confidence: u8,
}

/// Reconstructed paragraph text salvaged from HWP5 or HWPX/XML fragments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarvedParagraph {
    pub source_offset: usize,
    pub text: String,
    pub was_repaired: bool,
    pub after_resync: bool,
}

/// Reconstructed table salvaged from damaged HWP5 TLV records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarvedTable {
    pub source_offset: usize,
    pub row_count: u16,
    pub col_count: u16,
    pub cells: Vec<String>,
}

/// Recognized embedded raster/vector image format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Bmp,
    Gif,
    WebP,
    Emf,
}

impl ImageFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Bmp => "bmp",
            Self::Gif => "gif",
            Self::WebP => "webp",
            Self::Emf => "emf",
        }
    }
}

/// Embedded image salvaged directly from container sectors or streams.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarvedImage {
    pub format: ImageFormat,
    pub offset: usize,
    pub length: usize,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub complete: bool,
    pub crc_valid: Option<bool>,
    #[serde(skip)]
    pub data: Vec<u8>,
}

/// Single ZIP entry salvaged via Local File Header (`PK\x03\x04`) scanning without EOCD.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CarvedZipEntry {
    pub name: String,
    pub local_header_offset: usize,
    pub data_offset: usize,
    pub compression_method: u16,
    pub data_descriptor_used: bool,
    pub declared_crc32: u32,
    pub computed_crc32: u32,
    pub crc_valid: bool,
    pub compressed_size: usize,
    pub uncompressed_size: usize,
    pub truncated: bool,
    #[serde(skip)]
    pub payload: Vec<u8>,
}

/// Summary of EOCD-less ZIP carving.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZipCarveReport {
    pub local_headers_found: usize,
    pub entries_recovered: usize,
    pub crc_valid_count: usize,
    pub truncated_count: usize,
    pub data_descriptor_count: usize,
    pub entries: Vec<CarvedZipEntry>,
}

/// Result of repairing a truncated/corrupted UTF-16LE HWP5 text buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Utf16RepairResult {
    pub text: String,
    pub dropped_trailing_byte: bool,
    pub repaired_surrogates: usize,
    pub stripped_control_codes: usize,
    pub truncated_control_span: bool,
}

/// Individual repair action performed while fixing a truncated XML fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum XmlRepairAction {
    TrimmedIncompleteUtf8,
    ClosedComment,
    ClosedCdata,
    ClosedProcessingInstruction,
    DroppedTruncatedOpenTag(String),
    DroppedIncompleteEntity(String),
    AutoClosedMismatchedTag(String),
    AppendedClosingTag(String),
}

/// Result of repairing a truncated XML fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XmlRepairResult {
    pub repaired_xml: String,
    pub was_modified: bool,
    pub actions: Vec<XmlRepairAction>,
    pub unclosed_tags_repaired: Vec<String>,
}

/// Unified carving report returned by [`carve_damaged_document`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CarveReport {
    pub deflate_streams: Vec<CarvedDeflateStream>,
    pub records: Vec<CarvedRecord>,
    pub resync_events: Vec<ResyncEvent>,
    pub paragraphs: Vec<CarvedParagraph>,
    pub tables: Vec<CarvedTable>,
    pub images: Vec<CarvedImage>,
    pub zip_entries: Vec<CarvedZipEntry>,
    pub repaired_xml_fragments: Vec<(String, XmlRepairResult)>,
}

impl CarveReport {
    /// Convert salvaged paragraphs and tables into a best-effort canonical [`Document`].
    pub fn to_recovered_document(&self) -> Document {
        let mut doc = Document::new_blank();
        doc.format = if !self.zip_entries.is_empty() {
            DocumentFormat::Hwpx
        } else {
            DocumentFormat::Hwp5
        };

        let mut sec = Section::new(0);
        for cp in &self.paragraphs {
            if !cp.text.trim().is_empty() {
                sec.paragraphs.push(Paragraph::from_text(cp.text.clone()));
            }
        }
        for (t_idx, ct) in self.tables.iter().enumerate() {
            let cols = ct.col_count.max(1);
            let rows = ct
                .row_count
                .max((ct.cells.len().div_ceil(usize::from(cols))) as u16)
                .max(1);
            let total_w = HwpUnit::from_mm(150.0);
            let col_w = HwpUnit::new(total_w.raw() / i32::from(cols));
            let mut table = Table::new_grid((t_idx + 1) as u32, rows, cols, total_w);
            table.rows.clear();
            let mut cell_iter = ct.cells.iter();
            for r in 0..rows {
                let mut row_cells = Vec::with_capacity(usize::from(cols));
                for c in 0..cols {
                    let txt = cell_iter.next().cloned().unwrap_or_default();
                    row_cells.push(TableCell::simple(c, r, col_w, txt));
                }
                table.rows.push(TableRow { cells: row_cells });
            }
            let mut p = Paragraph::default();
            p.runs
                .push(Run::control(0, InlineControl::Table(Box::new(table))));
            sec.paragraphs.push(p);
        }

        if sec.paragraphs.is_empty() {
            sec.paragraphs.push(Paragraph::default());
        }
        doc.sections = vec![sec];
        doc
    }
}

// ============================================================================
// 1. Truncated UTF-16LE Fragment Repairer
// ============================================================================

/// Repair and decode a potentially truncated UTF-16LE buffer (including HWP 5.0 inline/extended
/// 16-byte control spans and split surrogate pairs).
pub fn repair_truncated_utf16le(bytes: &[u8], strip_hwp5_controls: bool) -> Utf16RepairResult {
    let dropped_trailing_byte = !bytes.len().is_multiple_of(2);
    let unit_count = bytes.len() / 2;

    let mut text = String::with_capacity(unit_count);
    let mut repaired_surrogates = 0usize;
    let mut stripped_control_codes = 0usize;
    let mut truncated_control_span = false;

    let mut i = 0usize;
    while i < unit_count {
        let code = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);

        if strip_hwp5_controls {
            match code {
                0x0000 => {
                    i += 1;
                    continue;
                }
                0x0009 => {
                    // HWP5 TAB is an 8-unit inline control (code + 12B data + code)
                    if i + 8 <= unit_count {
                        let closing =
                            u16::from_le_bytes([bytes[(i + 7) * 2], bytes[(i + 7) * 2 + 1]]);
                        if closing == 0x0009 {
                            text.push('\t');
                            stripped_control_codes += 1;
                            i += 8;
                            continue;
                        }
                    }
                    text.push('\t');
                    i += 1;
                    continue;
                }
                0x000A => {
                    text.push('\n');
                    i += 1;
                    continue;
                }
                0x000D => {
                    // Paragraph terminator
                    i += 1;
                    continue;
                }
                0x001E => {
                    text.push('-');
                    i += 1;
                    continue;
                }
                0x001F => {
                    text.push('\u{00A0}');
                    i += 1;
                    continue;
                }
                c if is_hwp5_extended_or_inline_ctrl(c) => {
                    stripped_control_codes += 1;
                    if i + 8 <= unit_count {
                        i += 8;
                    } else {
                        truncated_control_span = true;
                        break;
                    }
                    continue;
                }
                _ => {}
            }
        }

        // UTF-16 surrogate pair handling
        if (0xD800..=0xDBFF).contains(&code) {
            if i + 1 < unit_count {
                let low = u16::from_le_bytes([bytes[(i + 1) * 2], bytes[(i + 1) * 2 + 1]]);
                if (0xDC00..=0xDFFF).contains(&low) {
                    let scalar =
                        0x10000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    if let Some(ch) = char::from_u32(scalar) {
                        text.push(ch);
                    }
                    i += 2;
                    continue;
                }
            }
            // Dangling or unpaired high surrogate
            text.push('\u{FFFD}');
            repaired_surrogates += 1;
            i += 1;
            continue;
        }
        if (0xDC00..=0xDFFF).contains(&code) {
            // Unpaired low surrogate
            text.push('\u{FFFD}');
            repaired_surrogates += 1;
            i += 1;
            continue;
        }

        if let Some(ch) = char::from_u32(u32::from(code))
            && (!ch.is_control() || matches!(ch, '\t' | '\n'))
        {
            text.push(ch);
        }
        i += 1;
    }

    Utf16RepairResult {
        text,
        dropped_trailing_byte,
        repaired_surrogates,
        stripped_control_codes,
        truncated_control_span,
    }
}

// ============================================================================
// 2. Truncated XML Fragment Repairer
// ============================================================================

/// Repair a truncated or malformed UTF-8 XML fragment into syntactically well-formed XML
/// by closing unclosed comments/CDATA/PIs, dropping incomplete trailing tags/entities,
/// and appending matching closing tags for all open elements.
pub fn repair_truncated_xml(bytes: &[u8]) -> XmlRepairResult {
    let mut actions = Vec::new();

    // Trim incomplete trailing UTF-8 multibyte sequence cleanly
    let clean_str: String = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(err) => {
            let valid_up_to = err.valid_up_to();
            if err.error_len().is_none() {
                actions.push(XmlRepairAction::TrimmedIncompleteUtf8);
                String::from_utf8_lossy(&bytes[..valid_up_to]).into_owned()
            } else {
                actions.push(XmlRepairAction::TrimmedIncompleteUtf8);
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    };

    let src = clean_str.as_bytes();
    let mut out = String::with_capacity(src.len() + 64);
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0usize;

    while i < src.len() {
        if src[i] == b'<' {
            // Comment `<!-- ... -->`
            if src[i..].starts_with(b"<!--") {
                if let Some(rel) = find_subslice(&src[i + 4..], b"-->") {
                    let end = i + 4 + rel + 3;
                    out.push_str(&clean_str[i..end]);
                    i = end;
                    continue;
                }
                out.push_str(&clean_str[i..]);
                out.push_str("-->");
                actions.push(XmlRepairAction::ClosedComment);
                break;
            }
            // CDATA `<![CDATA[ ... ]]>`
            if src[i..].starts_with(b"<![CDATA[") {
                if let Some(rel) = find_subslice(&src[i + 9..], b"]]>") {
                    let end = i + 9 + rel + 3;
                    out.push_str(&clean_str[i..end]);
                    i = end;
                    continue;
                }
                out.push_str(&clean_str[i..]);
                out.push_str("]]>");
                actions.push(XmlRepairAction::ClosedCdata);
                break;
            }
            // Processing instruction `<? ... ?>`
            if src[i..].starts_with(b"<?") {
                if let Some(rel) = find_subslice(&src[i + 2..], b"?>") {
                    let end = i + 2 + rel + 2;
                    out.push_str(&clean_str[i..end]);
                    i = end;
                    continue;
                }
                out.push_str(&clean_str[i..]);
                out.push_str("?>");
                actions.push(XmlRepairAction::ClosedProcessingInstruction);
                break;
            }
            // DOCTYPE or other `<!...>`
            if src[i..].starts_with(b"<!") {
                if let Some(rel) = find_subslice(&src[i + 2..], b">") {
                    let end = i + 2 + rel + 1;
                    out.push_str(&clean_str[i..end]);
                    i = end;
                    continue;
                }
                actions.push(XmlRepairAction::DroppedTruncatedOpenTag(
                    clean_str[i..].to_string(),
                ));
                break;
            }

            // Regular open / close / self-closing tag
            let mut j = i + 1;
            let mut quote: Option<u8> = None;
            while j < src.len() {
                let b = src[j];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'>' {
                    break;
                }
                j += 1;
            }

            if j >= src.len() {
                // Truncated opening or closing tag at EOF
                actions.push(XmlRepairAction::DroppedTruncatedOpenTag(
                    clean_str[i..].to_string(),
                ));
                break;
            }

            let tag_slice = &clean_str[i..=j];
            let inner = &clean_str[i + 1..j];
            let trimmed_inner = inner.trim();

            if let Some(close_rest) = trimmed_inner.strip_prefix('/') {
                let close_name = close_rest
                    .split(|c: char| c.is_whitespace())
                    .next()
                    .unwrap_or("")
                    .trim();
                if let Some(pos) = stack.iter().rposition(|t| t == close_name) {
                    // Auto-close any unclosed inner elements before this closing tag
                    while stack.len() > pos + 1 {
                        if let Some(unclosed) = stack.pop() {
                            out.push_str(&format!("</{unclosed}>"));
                            actions.push(XmlRepairAction::AutoClosedMismatchedTag(unclosed));
                        }
                    }
                    stack.pop();
                    out.push_str(tag_slice);
                } else {
                    // Stray unmatched closing tag — drop it cleanly
                    actions.push(XmlRepairAction::DroppedTruncatedOpenTag(
                        tag_slice.to_string(),
                    ));
                }
            } else {
                let self_closing = trimmed_inner.ends_with('/');
                let name = trimmed_inner
                    .trim_end_matches('/')
                    .split(|c: char| c.is_whitespace())
                    .next()
                    .unwrap_or("")
                    .trim();
                if !name.is_empty() && !self_closing {
                    stack.push(name.to_string());
                }
                out.push_str(tag_slice);
            }
            i = j + 1;
        } else {
            // Text node up to next '<'
            let next_lt = find_subslice(&src[i..], b"<")
                .map(|rel| i + rel)
                .unwrap_or(src.len());
            let mut text_chunk = &clean_str[i..next_lt];

            // If this chunk reaches EOF, check for truncated entity like `&amp` or `&#x12`
            if next_lt == src.len()
                && let Some(amp_pos) = text_chunk.rfind('&')
            {
                let tail = &text_chunk[amp_pos..];
                if !tail.contains(';') && tail.len() <= 16 {
                    actions.push(XmlRepairAction::DroppedIncompleteEntity(tail.to_string()));
                    text_chunk = &text_chunk[..amp_pos];
                }
            }
            out.push_str(text_chunk);
            i = next_lt;
        }
    }

    // Close all remaining open tags in LIFO order
    let mut unclosed_tags_repaired = Vec::new();
    while let Some(tag) = stack.pop() {
        out.push_str(&format!("</{tag}>"));
        unclosed_tags_repaired.push(tag.clone());
        actions.push(XmlRepairAction::AppendedClosingTag(tag));
    }

    let was_modified = !actions.is_empty();
    XmlRepairResult {
        repaired_xml: out,
        was_modified,
        actions,
        unclosed_tags_repaired,
    }
}

/// Extract readable text paragraphs from repaired HWPX / HML XML text elements (`<hp:t>`, `<CHAR>`, `<t>`).
fn extract_paragraphs_from_xml(xml: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut cur_para = String::new();
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let mut inside_text_tag = false;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(end_rel) = find_subslice(&bytes[i + 1..], b">") else {
                break;
            };
            let tag_inner = xml[i + 1..i + 1 + end_rel].trim();
            let is_close = tag_inner.starts_with('/');
            let name_raw = tag_inner
                .trim_start_matches('/')
                .trim_end_matches('/')
                .split(|c: char| c.is_whitespace())
                .next()
                .unwrap_or("");
            let local_name = name_raw
                .rsplit(':')
                .next()
                .unwrap_or(name_raw)
                .to_ascii_lowercase();

            if !is_close && !tag_inner.ends_with('/') {
                if matches!(local_name.as_str(), "t" | "char") {
                    inside_text_tag = true;
                }
            } else if is_close {
                if matches!(local_name.as_str(), "t" | "char") {
                    inside_text_tag = false;
                } else if local_name == "p" && !cur_para.trim().is_empty() {
                    paragraphs.push(std::mem::take(&mut cur_para));
                }
            }
            i = i + 1 + end_rel + 1;
        } else {
            let next_lt = find_subslice(&bytes[i..], b"<")
                .map(|r| i + r)
                .unwrap_or(bytes.len());
            if inside_text_tag {
                let raw = &xml[i..next_lt];
                let unescaped = raw
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'")
                    .replace("&amp;", "&");
                cur_para.push_str(&unescaped);
            }
            i = next_lt;
        }
    }

    if !cur_para.trim().is_empty() {
        paragraphs.push(cur_para);
    }
    paragraphs
}

// ============================================================================
// 3. HWP 5.0 TLV Record Resynchronization Engine
// ============================================================================

/// Returns true if `tag_id` is a documented HWP 5.0 DocInfo or BodyText record tag.
#[inline]
fn is_known_hwp5_tag(tag_id: u16) -> bool {
    (16..=41).contains(&tag_id)
        || (66..=111).contains(&tag_id)
        || matches!(tag_id, 92 | 94 | 96 | 97)
}

/// Returns true if `tag_id` is a high-confidence structural anchor for TLV resynchronization.
#[inline]
fn is_high_confidence_anchor_tag(tag_id: u16) -> bool {
    matches!(
        tag_id,
        tags::DOCUMENT_PROPERTIES
            | tags::ID_MAPPINGS
            | tags::BIN_DATA
            | tags::FACE_NAME
            | tags::BORDER_FILL
            | tags::CHAR_SHAPE
            | tags::PARA_SHAPE
            | tags::STYLE
            | tags::PARA_HEADER
            | tags::PARA_TEXT
            | tags::PARA_CHAR_SHAPE
            | tags::PARA_LINE_SEG
            | tags::CTRL_HEADER
            | tags::LIST_HEADER
            | tags::PAGE_DEF
            | tags::TABLE
            | tags::SHAPE_COMPONENT
            | tags::SHAPE_COMPONENT_PICTURE
            | tags::EQEDIT
    )
}

/// Attempt to read one HWP 5.0 record header at `off`, returning `(tag_id, level, payload_start, payload_len)`.
fn try_read_record_header(bytes: &[u8], off: usize) -> Option<(u16, u16, usize, usize)> {
    if off.saturating_add(4) > bytes.len() {
        return None;
    }
    let hdr = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    let (tag_id, level, raw_size) = unpack_record_header(hdr);
    if raw_size == 0xFFF {
        if off.saturating_add(8) > bytes.len() {
            return None;
        }
        let ext = u32::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]) as usize;
        Some((tag_id, level, off + 8, ext))
    } else {
        Some((tag_id, level, off + 4, raw_size))
    }
}

/// Validate if `off` is a plausible HWP 5.0 TLV record start with 2-record lookahead verification.
fn score_resync_candidate(bytes: &[u8], off: usize, max_record_size: usize) -> Option<(u16, u8)> {
    let (tag_id, level, pay_start, pay_len) = try_read_record_header(bytes, off)?;
    if !is_known_hwp5_tag(tag_id) || level > 32 || pay_len > max_record_size {
        return None;
    }
    let next_off = pay_start.checked_add(pay_len)?;
    if next_off > bytes.len() {
        return None;
    }

    // Additional semantic sanity checks on common record payloads
    if tag_id == tags::PARA_HEADER && !(18..=64).contains(&pay_len) {
        return None;
    }
    if tag_id == tags::PARA_TEXT && (pay_len == 0 || !pay_len.is_multiple_of(2)) {
        return None;
    }
    if tag_id == tags::PARA_CHAR_SHAPE && (pay_len == 0 || !pay_len.is_multiple_of(8)) {
        return None;
    }
    if tag_id == tags::PARA_LINE_SEG && (pay_len == 0 || !pay_len.is_multiple_of(36)) {
        return None;
    }

    // 2-record lookahead check
    if next_off == bytes.len() {
        if is_high_confidence_anchor_tag(tag_id) && pay_len >= 2 {
            return Some((tag_id, 70));
        }
        return None;
    }

    let (next_tag, next_level, next_pay_start, next_pay_len) =
        try_read_record_header(bytes, next_off)?;
    if !is_known_hwp5_tag(next_tag) || next_level > 32 || next_pay_len > max_record_size {
        return None;
    }
    let next_end = next_pay_start.checked_add(next_pay_len)?;
    if next_end > bytes.len() {
        return None;
    }

    let mut score = 60u8;
    if is_high_confidence_anchor_tag(tag_id) {
        score = score.saturating_add(15);
    }
    if is_high_confidence_anchor_tag(next_tag) {
        score = score.saturating_add(15);
    }
    // Bonus for canonical adjacent HWP5 pairs (PARA_HEADER -> PARA_TEXT, CTRL_HEADER -> TABLE, etc.)
    if (tag_id == tags::PARA_HEADER && next_tag == tags::PARA_TEXT)
        || (tag_id == tags::PARA_TEXT && next_tag == tags::PARA_CHAR_SHAPE)
        || (tag_id == tags::CTRL_HEADER && matches!(next_tag, tags::TABLE | tags::LIST_HEADER))
        || (tag_id == tags::TABLE && next_tag == tags::LIST_HEADER)
    {
        score = 98;
    }
    Some((tag_id, score))
}

/// Parse an HWP 5.0 TLV record stream with automatic 2-record lookahead resynchronization
/// across corrupted bytes or zeroed sector holes, extracting records, paragraphs, and tables.
pub fn resync_hwp5_records(
    bytes: &[u8],
    base_offset: usize,
    config: &ForensicsConfig,
) -> (
    Vec<CarvedRecord>,
    Vec<ResyncEvent>,
    Vec<CarvedParagraph>,
    Vec<CarvedTable>,
) {
    let mut records = Vec::new();
    let mut resync_events = Vec::new();
    let mut pos = 0usize;
    let mut synced = true;
    let max_resync_window = 65_536usize;

    while pos < bytes.len() && records.len() < config.max_record_count {
        let valid_here =
            if let Some((tag_id, level, pay_start, pay_len)) = try_read_record_header(bytes, pos) {
                is_known_hwp5_tag(tag_id)
                    && level <= config.max_record_level
                    && pay_len <= config.max_record_size
                    && pay_start.checked_add(pay_len).is_some()
            } else {
                false
            };

        if valid_here {
            let (tag_id, level, pay_start, pay_len) =
                try_read_record_header(bytes, pos).expect("validated header");
            let end = pay_start.saturating_add(pay_len);
            if end <= bytes.len() {
                records.push(CarvedRecord {
                    offset: base_offset + pos,
                    tag_id,
                    level,
                    declared_size: pay_len,
                    truncated: false,
                    after_resync: !synced,
                    data: bytes[pay_start..end].to_vec(),
                });
                pos = end;
                continue;
            }
            // Record overruns EOF: if it's PARA_TEXT, salvage its truncated UTF-16LE prefix,
            // otherwise try to resync inside the remaining buffer in case the header size was corrupted.
            if tag_id == tags::PARA_TEXT && bytes.len() > pay_start {
                // Check if there is a high-confidence resync point soon (meaning corrupted size)
                let look_end = (pos + 1 + 4096).min(bytes.len());
                let mut found_resync = None;
                for cand in (pos + 4)..look_end {
                    if let Some((rtag, conf)) =
                        score_resync_candidate(bytes, cand, config.max_record_size)
                        && conf >= 85
                    {
                        found_resync = Some((cand, rtag, conf));
                        break;
                    }
                }
                if let Some((cand, rtag, conf)) = found_resync {
                    resync_events.push(ResyncEvent {
                        lost_offset: base_offset + pos,
                        resumed_offset: base_offset + cand,
                        skipped_bytes: cand - pos,
                        recovered_tag_id: rtag,
                        confidence: conf,
                    });
                    synced = false;
                    pos = cand;
                    continue;
                }
                // Genuine EOF truncation of PARA_TEXT: salvage prefix and stop
                records.push(CarvedRecord {
                    offset: base_offset + pos,
                    tag_id,
                    level,
                    declared_size: pay_len,
                    truncated: true,
                    after_resync: !synced,
                    data: bytes[pay_start..].to_vec(),
                });
                break;
            }
        }

        // Lost sync: scan forward for next 2-record lookahead anchor
        let lost_at = pos;
        let scan_end = (pos + 1 + max_resync_window).min(bytes.len());
        let mut best_cand: Option<(usize, u16, u8)> = None;
        for cand in (pos + 1)..scan_end {
            if let Some((rtag, conf)) = score_resync_candidate(bytes, cand, config.max_record_size)
            {
                best_cand = Some((cand, rtag, conf));
                break;
            }
        }

        if let Some((cand, rtag, conf)) = best_cand {
            resync_events.push(ResyncEvent {
                lost_offset: base_offset + lost_at,
                resumed_offset: base_offset + cand,
                skipped_bytes: cand - lost_at,
                recovered_tag_id: rtag,
                confidence: conf,
            });
            synced = false;
            pos = cand;
        } else {
            break;
        }
    }

    // Reconstruct readable paragraphs & tables from salvaged records
    let mut paragraphs = Vec::new();
    let mut tables = Vec::new();
    let mut in_table: Option<(usize, u16, u16, u16, Vec<String>)> = None; // (offset, rows, cols, table_level, cells)
    let mut expecting_table = false;

    for rec in &records {
        // Close active table when level drops back to or below the table's CTRL_HEADER level
        if let Some((t_off, rows, cols, t_level, ref cells)) = in_table
            && rec.level <= t_level
            && rec.tag_id != tags::TABLE
            && rec.tag_id != tags::LIST_HEADER
        {
            tables.push(CarvedTable {
                source_offset: t_off,
                row_count: rows,
                col_count: cols,
                cells: cells.clone(),
            });
            in_table = None;
        }

        match rec.tag_id {
            tags::CTRL_HEADER => {
                // HWP5 Table CtrlID is `tbl ` stored in little-endian as `b" lbt"`
                if rec.data.len() >= 4 && (&rec.data[..4] == b" lbt" || &rec.data[..4] == b"tbl ") {
                    expecting_table = true;
                }
            }
            tags::TABLE => {
                if (expecting_table || rec.data.len() >= 8) && rec.data.len() >= 8 {
                    let rows = u16::from_le_bytes([rec.data[4], rec.data[5]]);
                    let cols = u16::from_le_bytes([rec.data[6], rec.data[7]]);
                    if (1..=512).contains(&rows) && (1..=128).contains(&cols) {
                        in_table = Some((
                            rec.offset,
                            rows,
                            cols,
                            rec.level.saturating_sub(1),
                            Vec::new(),
                        ));
                    }
                }
                expecting_table = false;
            }
            tags::PARA_TEXT => {
                let rep = repair_truncated_utf16le(&rec.data, true);
                let cleaned = rep.text.trim().to_string();
                if !cleaned.is_empty() {
                    if let Some((_, _, _, _, ref mut cells)) = in_table {
                        cells.push(cleaned);
                    } else {
                        paragraphs.push(CarvedParagraph {
                            source_offset: rec.offset,
                            text: cleaned,
                            was_repaired: rec.truncated
                                || rep.dropped_trailing_byte
                                || rep.repaired_surrogates > 0
                                || rep.truncated_control_span,
                            after_resync: rec.after_resync,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    if let Some((t_off, rows, cols, _, cells)) = in_table {
        tables.push(CarvedTable {
            source_offset: t_off,
            row_count: rows,
            col_count: cols,
            cells,
        });
    }

    (records, resync_events, paragraphs, tables)
}

// ============================================================================
// 4. Raw Sector-Level Zlib / Deflate Stream Signature Scanner
// ============================================================================

/// Attempt bounded prefix-salvaging inflation (raw deflate or zlib), returning
/// `(decompressed_bytes, compressed_consumed, truncated)`.
fn inflate_prefix_bounded(
    input: &[u8],
    use_zlib: bool,
    max_bytes: usize,
    max_ratio: f64,
    grace_bytes: usize,
) -> Option<(Vec<u8>, usize, bool)> {
    let mut out = Vec::new();
    let mut buf = [0u8; CARVE_CHUNK_BYTES];

    if use_zlib {
        let mut dec = ZlibDecoder::new(input);
        let mut truncated = false;
        loop {
            match dec.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let next_len = out.len().saturating_add(n);
                    let comp = (dec.total_in() as usize).max(1);
                    if next_len > max_bytes
                        || (next_len >= grace_bytes && (next_len as f64 / comp as f64) > max_ratio)
                    {
                        return None;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                Err(_) => {
                    truncated = true;
                    break;
                }
            }
        }
        if out.len() >= 12 {
            Some((out, dec.total_in() as usize, truncated))
        } else {
            None
        }
    } else {
        let mut dec = DeflateDecoder::new(input);
        let mut truncated = false;
        loop {
            match dec.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let next_len = out.len().saturating_add(n);
                    let comp = (dec.total_in() as usize).max(1);
                    if next_len > max_bytes
                        || (next_len >= grace_bytes && (next_len as f64 / comp as f64) > max_ratio)
                    {
                        return None;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                Err(_) => {
                    truncated = true;
                    break;
                }
            }
        }
        if out.len() >= 12 {
            Some((out, dec.total_in() as usize, truncated))
        } else {
            None
        }
    }
}

/// Classify a decompressed stream and return `(CarvedStreamKind, confidence_score)`.
fn classify_decompressed_stream(payload: &[u8]) -> (CarvedStreamKind, u32) {
    if payload.len() < 8 {
        return (CarvedStreamKind::UnknownBinary, 0);
    }

    // Check XML payload
    let trimmed = super::trim_ascii_leading_whitespace(payload);
    if trimmed.starts_with(b"<?xml")
        || trimmed.starts_with(b"<hs:")
        || trimmed.starts_with(b"<hh:")
        || trimmed.starts_with(b"<HWPML")
    {
        return (CarvedStreamKind::XmlPayload, 95);
    }

    // Check embedded image
    if payload.starts_with(b"\x89PNG\r\n\x1A\n")
        || payload.starts_with(&[0xFF, 0xD8, 0xFF])
        || payload.starts_with(b"GIF87a")
        || payload.starts_with(b"GIF89a")
        || (payload.starts_with(b"BM") && payload.len() >= 54)
    {
        return (CarvedStreamKind::ImageAsset, 90);
    }

    // Score HWP 5.0 TLV header sequence coherence from offset 0
    let mut pos = 0usize;
    let mut valid_records = 0u32;
    let mut docinfo_tags = 0u32;
    let mut body_tags = 0u32;
    let mut viewtext_tags = 0u32;

    while pos + 4 <= payload.len() && valid_records < 32 {
        let Some((tag_id, level, pay_start, pay_len)) = try_read_record_header(payload, pos) else {
            break;
        };
        if !is_known_hwp5_tag(tag_id) || level > 32 {
            break;
        }
        let Some(end) = pay_start.checked_add(pay_len) else {
            break;
        };
        if end > payload.len() {
            // Allow last record to be truncated if we already validated >= 1 prior record or it's PARA_TEXT
            if valid_records >= 1 || tag_id == tags::PARA_TEXT {
                valid_records += 1;
                if tag_id == tags::PARA_TEXT {
                    body_tags += 1;
                }
            }
            break;
        }
        valid_records += 1;
        if tag_id == tags::DISTRIBUTE_DOC_DATA {
            viewtext_tags += 1;
        } else if (16..=41).contains(&tag_id) {
            docinfo_tags += 1;
        } else if (66..=111).contains(&tag_id) {
            body_tags += 1;
        }
        pos = end;
    }

    if valid_records >= 1 {
        let score = (valid_records * 25).min(100);
        if viewtext_tags > 0 {
            return (CarvedStreamKind::Hwp5ViewText, score);
        }
        if body_tags >= docinfo_tags && body_tags > 0 {
            return (CarvedStreamKind::Hwp5BodyTextSection, score);
        }
        if docinfo_tags > 0 {
            return (CarvedStreamKind::Hwp5DocInfo, score);
        }
    }

    (CarvedStreamKind::UnknownBinary, 10)
}

/// Fast pre-filter for raw RFC 1951 deflate block headers (bits 1..=2 `BTYPE != 11`).
#[inline]
fn plausible_raw_deflate_start(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let b0 = bytes[0];
    let btype = (b0 >> 1) & 0x03;
    // BTYPE 01 (fixed Huffman) or 10 (dynamic Huffman) are standard in zlib/flate2 HWP5 streams
    btype == 1 || btype == 2
}

/// Scan raw damaged/truncated HWP5 container bytes at sector boundaries (512B) and zlib headers
/// to carve compressed `DocInfo` / `BodyText` / `BinData` streams without relying on FAT/Directory.
pub fn scan_deflate_streams(data: &[u8], config: &ForensicsConfig) -> Vec<CarvedDeflateStream> {
    let scan_len = data.len().min(config.max_carve_scan_bytes);
    let slice = &data[..scan_len];
    let mut candidates = Vec::new();

    // Pass 1: 512-byte sector boundaries + 64-byte mini-sector boundaries for raw deflate & zlib
    let mut off = 0usize;
    while off + 8 <= slice.len() {
        let use_zlib = is_zlib_header(&slice[off..]);
        let try_raw = !use_zlib && plausible_raw_deflate_start(&slice[off..]);
        if use_zlib || try_raw {
            let max_window = (slice.len() - off).min(2 * 1024 * 1024);
            if let Some((payload, consumed, truncated)) = inflate_prefix_bounded(
                &slice[off..off + max_window],
                use_zlib,
                config.max_inflate_bytes,
                config.max_inflate_ratio,
                config.ratio_grace_bytes,
            ) {
                let (kind, score) = classify_decompressed_stream(&payload);
                if score >= 25 && consumed >= 4 {
                    candidates.push(CarvedDeflateStream {
                        raw_offset: off,
                        compressed_consumed: consumed,
                        decompressed_len: payload.len(),
                        codec: if use_zlib { "zlib" } else { "deflate" }.to_string(),
                        truncated,
                        kind,
                        confidence_score: score,
                        payload,
                    });
                }
            }
        }
        off += 64;
    }

    // Pass 2: byte-level scan specifically for explicit zlib headers (`78 01`, `78 9C`, `78 DA`)
    // that may sit at non-64-byte-aligned offsets (e.g., inside damaged structures)
    let mut pos = 0usize;
    while pos + 8 <= slice.len() {
        if !pos.is_multiple_of(64)
            && slice[pos] == 0x78
            && matches!(slice[pos + 1], 0x01 | 0x5E | 0x9C | 0xDA)
            && is_zlib_header(&slice[pos..])
        {
            let max_window = (slice.len() - pos).min(2 * 1024 * 1024);
            if let Some((payload, consumed, truncated)) = inflate_prefix_bounded(
                &slice[pos..pos + max_window],
                true,
                config.max_inflate_bytes,
                config.max_inflate_ratio,
                config.ratio_grace_bytes,
            ) {
                let (kind, score) = classify_decompressed_stream(&payload);
                if score >= 25 && consumed >= 6 {
                    candidates.push(CarvedDeflateStream {
                        raw_offset: pos,
                        compressed_consumed: consumed,
                        decompressed_len: payload.len(),
                        codec: "zlib".to_string(),
                        truncated,
                        kind,
                        confidence_score: score,
                        payload,
                    });
                }
            }
        }
        pos += 1;
    }

    // Deduplicate overlapping carved spans, preferring higher confidence & longer decompressed output
    candidates.sort_by(|a, b| {
        a.raw_offset
            .cmp(&b.raw_offset)
            .then_with(|| b.confidence_score.cmp(&a.confidence_score))
            .then_with(|| b.decompressed_len.cmp(&a.decompressed_len))
    });

    let mut deduped: Vec<CarvedDeflateStream> = Vec::new();
    for cand in candidates {
        let overlaps = deduped.iter().any(|existing| {
            let ex_end = existing
                .raw_offset
                .saturating_add(existing.compressed_consumed);
            cand.raw_offset >= existing.raw_offset && cand.raw_offset < ex_end
        });
        if !overlaps {
            deduped.push(cand);
        }
    }

    deduped
}

// ============================================================================
// 5. Embedded Image & Binary Asset Carver (PNG, JPEG, BMP, GIF, WebP, EMF)
// ============================================================================

/// Carve embedded PNG, JPEG, BMP, GIF, WebP, and EMF images from raw container bytes.
pub fn carve_embedded_images(data: &[u8], max_images: usize) -> Vec<CarvedImage> {
    let mut images = Vec::new();
    let mut pos = 0usize;

    while pos + 8 <= data.len() && images.len() < max_images {
        // PNG: 89 50 4E 47 0D 0A 1A 0A
        if data[pos..].starts_with(b"\x89PNG\r\n\x1A\n")
            && let Some(img) = carve_png_at(data, pos)
        {
            let step = img.length.max(8);
            images.push(img);
            pos += step;
            continue;
        }
        // JPEG: FF D8 FF (followed by valid marker byte E0..EF or DB/C0/C4)
        if data[pos..].starts_with(&[0xFF, 0xD8, 0xFF])
            && pos + 4 <= data.len()
            && matches!(
                data[pos + 3],
                0xE0..=0xEF | 0xDB | 0xC0 | 0xC2 | 0xC4 | 0xFE
            )
            && let Some(img) = carve_jpeg_at(data, pos)
        {
            let step = img.length.max(4);
            images.push(img);
            pos += step;
            continue;
        }
        // GIF: GIF87a / GIF89a
        if (data[pos..].starts_with(b"GIF87a") || data[pos..].starts_with(b"GIF89a"))
            && let Some(img) = carve_gif_at(data, pos)
        {
            let step = img.length.max(6);
            images.push(img);
            pos += step;
            continue;
        }
        // BMP: BM + valid size + DIB header (40/108/124)
        if data[pos..].starts_with(b"BM")
            && pos + 54 <= data.len()
            && let Some(img) = carve_bmp_at(data, pos)
        {
            let step = img.length.max(54);
            images.push(img);
            pos += step;
            continue;
        }
        // WebP: RIFF .... WEBP
        if data[pos..].starts_with(b"RIFF")
            && pos + 12 <= data.len()
            && &data[pos + 8..pos + 12] == b"WEBP"
        {
            let riff_size =
                u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                    as usize;
            let total = riff_size.saturating_add(8);
            if (16..=32 * 1024 * 1024).contains(&total) {
                let end = pos.saturating_add(total).min(data.len());
                let complete = pos.saturating_add(total) <= data.len();
                images.push(CarvedImage {
                    format: ImageFormat::WebP,
                    offset: pos,
                    length: end - pos,
                    width: None,
                    height: None,
                    complete,
                    crc_valid: None,
                    data: data[pos..end].to_vec(),
                });
                pos = end;
                continue;
            }
        }
        // EMF: record_type=1 (`01 00 00 00`) + `" EMF"` (`20 45 4D 46`) at +40
        if pos + 88 <= data.len()
            && data[pos..pos + 4] == [0x01, 0x00, 0x00, 0x00]
            && data[pos + 40..pos + 44] == [0x20, 0x45, 0x4D, 0x46]
        {
            let n_bytes = u32::from_le_bytes([
                data[pos + 48],
                data[pos + 49],
                data[pos + 50],
                data[pos + 51],
            ]) as usize;
            if (88..=32 * 1024 * 1024).contains(&n_bytes) {
                let end = pos.saturating_add(n_bytes).min(data.len());
                let complete = pos.saturating_add(n_bytes) <= data.len();
                images.push(CarvedImage {
                    format: ImageFormat::Emf,
                    offset: pos,
                    length: end - pos,
                    width: None,
                    height: None,
                    complete,
                    crc_valid: None,
                    data: data[pos..end].to_vec(),
                });
                pos = end;
                continue;
            }
        }

        pos += 1;
    }

    images
}

fn carve_png_at(data: &[u8], start: usize) -> Option<CarvedImage> {
    let mut cur = start + 8;
    let mut width = None;
    let mut height = None;
    let mut crc_valid = None;
    let mut complete = false;

    while cur + 12 <= data.len() {
        let chunk_len =
            u32::from_be_bytes([data[cur], data[cur + 1], data[cur + 2], data[cur + 3]]) as usize;
        let ctype = &data[cur + 4..cur + 8];
        if !ctype.iter().all(|b| b.is_ascii_alphabetic()) {
            break;
        }
        let next = cur.checked_add(12)?.checked_add(chunk_len)?;
        if next > data.len() {
            // Truncated PNG chunk
            break;
        }
        if ctype == b"IHDR" && chunk_len == 13 {
            let body = &data[cur + 8..cur + 21];
            width = Some(u32::from_be_bytes([body[0], body[1], body[2], body[3]]));
            height = Some(u32::from_be_bytes([body[4], body[5], body[6], body[7]]));
            let expected_crc = u32::from_be_bytes([
                data[cur + 21],
                data[cur + 22],
                data[cur + 23],
                data[cur + 24],
            ]);
            let computed = crc32_ieee(&data[cur + 4..cur + 21]);
            crc_valid = Some(expected_crc == computed);
        }
        cur = next;
        if ctype == b"IEND" {
            complete = true;
            break;
        }
    }

    if width.is_none() && cur == start + 8 {
        return None;
    }
    let end = if complete {
        cur
    } else {
        cur.max((start + 33).min(data.len()))
    };
    Some(CarvedImage {
        format: ImageFormat::Png,
        offset: start,
        length: end - start,
        width,
        height,
        complete,
        crc_valid,
        data: data[start..end].to_vec(),
    })
}

fn carve_jpeg_at(data: &[u8], start: usize) -> Option<CarvedImage> {
    let mut cur = start + 2;
    let mut width = None;
    let mut height = None;
    let mut complete = false;
    let limit = (start + 32 * 1024 * 1024).min(data.len());

    while cur + 2 <= limit {
        if data[cur] != 0xFF {
            cur += 1;
            continue;
        }
        // Skip fill 0xFF bytes
        while cur + 1 < limit && data[cur + 1] == 0xFF {
            cur += 1;
        }
        if cur + 1 >= limit {
            break;
        }
        let marker = data[cur + 1];
        cur += 2;
        if marker == 0xD9 {
            // EOI
            complete = true;
            break;
        }
        if marker == 0x00 || (0xD0..=0xD8).contains(&marker) || marker == 0x01 {
            continue;
        }
        if cur + 2 > limit {
            break;
        }
        let seg_len = u16::from_be_bytes([data[cur], data[cur + 1]]) as usize;
        if seg_len < 2 || cur + seg_len > limit {
            break;
        }
        // SOF0 / SOF2 frame dimensions
        if matches!(marker, 0xC0 | 0xC2) && seg_len >= 7 {
            height = Some(u32::from(u16::from_be_bytes([
                data[cur + 3],
                data[cur + 4],
            ])));
            width = Some(u32::from(u16::from_be_bytes([
                data[cur + 5],
                data[cur + 6],
            ])));
        }
        cur += seg_len;

        // After SOS (`0xDA`), scan entropy-coded data until non-stuffed `0xFF 0xD9`
        if marker == 0xDA {
            while cur + 1 < limit {
                if data[cur] == 0xFF {
                    let next = data[cur + 1];
                    if next == 0xD9 {
                        cur += 2;
                        complete = true;
                        break;
                    }
                    if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                        cur += 2;
                        continue;
                    }
                }
                cur += 1;
            }
            break;
        }
    }

    if cur <= start + 4 {
        return None;
    }
    Some(CarvedImage {
        format: ImageFormat::Jpeg,
        offset: start,
        length: cur - start,
        width,
        height,
        complete,
        crc_valid: None,
        data: data[start..cur].to_vec(),
    })
}

fn carve_bmp_at(data: &[u8], start: usize) -> Option<CarvedImage> {
    if start + 54 > data.len() {
        return None;
    }
    let file_size = u32::from_le_bytes([
        data[start + 2],
        data[start + 3],
        data[start + 4],
        data[start + 5],
    ]) as usize;
    let dib_size = u32::from_le_bytes([
        data[start + 14],
        data[start + 15],
        data[start + 16],
        data[start + 17],
    ]);
    if !matches!(dib_size, 40 | 52 | 56 | 108 | 124)
        || !(54..=32 * 1024 * 1024).contains(&file_size)
    {
        return None;
    }
    let w = i32::from_le_bytes([
        data[start + 18],
        data[start + 19],
        data[start + 20],
        data[start + 21],
    ]);
    let h = i32::from_le_bytes([
        data[start + 22],
        data[start + 23],
        data[start + 24],
        data[start + 25],
    ]);
    if w <= 0 || w > 65_535 || h == 0 || h.unsigned_abs() > 65_535 {
        return None;
    }
    let end = start.saturating_add(file_size).min(data.len());
    let complete = start.saturating_add(file_size) <= data.len();
    Some(CarvedImage {
        format: ImageFormat::Bmp,
        offset: start,
        length: end - start,
        width: Some(w as u32),
        height: Some(h.unsigned_abs()),
        complete,
        crc_valid: None,
        data: data[start..end].to_vec(),
    })
}

fn carve_gif_at(data: &[u8], start: usize) -> Option<CarvedImage> {
    if start + 14 > data.len() {
        return None;
    }
    let width = u32::from(u16::from_le_bytes([data[start + 6], data[start + 7]]));
    let height = u32::from(u16::from_le_bytes([data[start + 8], data[start + 9]]));
    if width == 0 || height == 0 {
        return None;
    }
    let limit = (start + 16 * 1024 * 1024).min(data.len());
    let trailer = data[start + 13..limit]
        .iter()
        .position(|&b| b == 0x3B)
        .map(|rel| start + 13 + rel + 1);
    let (end, complete) = match trailer {
        Some(e) => (e, true),
        None => (limit, false),
    };
    Some(CarvedImage {
        format: ImageFormat::Gif,
        offset: start,
        length: end - start,
        width: Some(width),
        height: Some(height),
        complete,
        crc_valid: None,
        data: data[start..end].to_vec(),
    })
}

// ============================================================================
// 6. EOCD-less / Broken HWPX ZIP Local File Header Carver
// ============================================================================

/// Recover entries from a broken/truncated HWPX or ZIP archive missing its
/// End-of-Central-Directory (`EOCD`) by scanning Local File Headers (`PK\x03\x04`).
///
/// Handles both normal entries and bit-3 Data Descriptor entries (`compressed_size == 0`)
/// using streaming bounded deflation and IEEE 802.3 CRC-32 validation.
pub fn carve_zip_local_headers(data: &[u8], config: &ForensicsConfig) -> ZipCarveReport {
    let mut report = ZipCarveReport::default();
    let mut pos = 0usize;

    while pos + 30 <= data.len() && report.entries.len() < config.max_zip_entries {
        let Some(rel) = find_subslice(&data[pos..], &ZIP_LFH_MAGIC) else {
            break;
        };
        let lfh = pos + rel;
        if lfh + 30 > data.len() {
            break;
        }
        report.local_headers_found += 1;

        let flags = u16::from_le_bytes([data[lfh + 6], data[lfh + 7]]);
        let method = u16::from_le_bytes([data[lfh + 8], data[lfh + 9]]);
        let mut declared_crc = u32::from_le_bytes([
            data[lfh + 14],
            data[lfh + 15],
            data[lfh + 16],
            data[lfh + 17],
        ]);
        let declared_comp = u32::from_le_bytes([
            data[lfh + 18],
            data[lfh + 19],
            data[lfh + 20],
            data[lfh + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[lfh + 26], data[lfh + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[lfh + 28], data[lfh + 29]]) as usize;

        if name_len == 0 || name_len > 1024 || lfh + 30 + name_len > data.len() {
            pos = lfh + 4;
            continue;
        }
        let name_bytes = &data[lfh + 30..lfh + 30 + name_len];
        let name = String::from_utf8_lossy(name_bytes).into_owned();
        let data_offset = lfh
            .saturating_add(30)
            .saturating_add(name_len)
            .saturating_add(extra_len);
        if data_offset > data.len() {
            pos = lfh + 4;
            continue;
        }

        let data_descriptor_used = (flags & 0x0008) != 0;
        if data_descriptor_used {
            report.data_descriptor_count += 1;
        }

        let (payload, comp_consumed, truncated) = match method {
            0 => {
                // Stored (uncompressed)
                if declared_comp > 0 {
                    let end = data_offset.saturating_add(declared_comp).min(data.len());
                    let trunc = data_offset.saturating_add(declared_comp) > data.len();
                    (data[data_offset..end].to_vec(), end - data_offset, trunc)
                } else if data_descriptor_used {
                    // Find next PK\x07\x08 or PK\x03\x04 or PK\x01\x02
                    let next_bound = find_next_zip_boundary(&data[data_offset..])
                        .map(|r| data_offset + r)
                        .unwrap_or(data.len());
                    (
                        data[data_offset..next_bound].to_vec(),
                        next_bound - data_offset,
                        false,
                    )
                } else {
                    (Vec::new(), 0, false)
                }
            }
            8 => {
                // Deflate (RFC 1951): works even when declared_comp == 0 (Data Descriptor mode)
                let slice = if declared_comp > 0 && !data_descriptor_used {
                    let end = data_offset.saturating_add(declared_comp).min(data.len());
                    &data[data_offset..end]
                } else {
                    &data[data_offset..]
                };
                match inflate_prefix_bounded(
                    slice,
                    false,
                    config.max_inflate_bytes,
                    config.max_inflate_ratio,
                    config.ratio_grace_bytes,
                ) {
                    Some((out, consumed, trunc)) => (out, consumed, trunc),
                    None => {
                        // Retry small streams (< 12 bytes) directly without length floor
                        let mut dec = DeflateDecoder::new(slice);
                        let mut small = Vec::new();
                        let mut buf = [0u8; 512];
                        let mut trunc = false;
                        loop {
                            match dec.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    if small.len() + n > config.max_inflate_bytes {
                                        trunc = true;
                                        break;
                                    }
                                    small.extend_from_slice(&buf[..n]);
                                }
                                Err(_) => {
                                    trunc = true;
                                    break;
                                }
                            }
                        }
                        (small, dec.total_in() as usize, trunc)
                    }
                }
            }
            _ => {
                // Unsupported compression method: skip past declared size
                pos = data_offset.saturating_add(declared_comp).max(lfh + 4);
                continue;
            }
        };

        // If Data Descriptor (bit 3) was set, check immediately following bytes for `PK\x07\x08` + CRC32
        let after_data = data_offset.saturating_add(comp_consumed);
        let mut advance_to = after_data;
        if data_descriptor_used && after_data + 12 <= data.len() {
            if data[after_data..after_data + 4] == ZIP_DATA_DESC_MAGIC
                && after_data + 16 <= data.len()
            {
                declared_crc = u32::from_le_bytes([
                    data[after_data + 4],
                    data[after_data + 5],
                    data[after_data + 6],
                    data[after_data + 7],
                ]);
                advance_to = after_data + 16;
            } else {
                // Headerless 12-byte data descriptor (crc32, comp_size, uncomp_size)
                let cand_crc = u32::from_le_bytes([
                    data[after_data],
                    data[after_data + 1],
                    data[after_data + 2],
                    data[after_data + 3],
                ]);
                let cand_comp = u32::from_le_bytes([
                    data[after_data + 4],
                    data[after_data + 5],
                    data[after_data + 6],
                    data[after_data + 7],
                ]) as usize;
                if cand_comp == comp_consumed {
                    declared_crc = cand_crc;
                    advance_to = after_data + 12;
                }
            }
        }

        let computed_crc32 = crc32_ieee(&payload);
        let crc_valid = declared_crc == computed_crc32;
        if crc_valid {
            report.crc_valid_count += 1;
        }
        if truncated {
            report.truncated_count += 1;
        }
        report.entries_recovered += 1;

        report.entries.push(CarvedZipEntry {
            name,
            local_header_offset: lfh,
            data_offset,
            compression_method: method,
            data_descriptor_used,
            declared_crc32: declared_crc,
            computed_crc32,
            crc_valid,
            compressed_size: comp_consumed,
            uncompressed_size: payload.len(),
            truncated,
            payload,
        });

        pos = advance_to.max(lfh + 4);
    }

    report
}

fn find_next_zip_boundary(slice: &[u8]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for sig in [&ZIP_DATA_DESC_MAGIC, &ZIP_LFH_MAGIC, &ZIP_CD_MAGIC] {
        if let Some(off) = find_subslice(slice, sig) {
            best = Some(best.map_or(off, |b| b.min(off)));
        }
    }
    best
}

// ============================================================================
// 7. Top-Level Damaged Document Carving Pipeline
// ============================================================================

/// Run best-effort carving across damaged HWP5 CFB, EOCD-less HWPX ZIP, or truncated XML/HML.
pub fn carve_damaged_document(data: &[u8], config: &ForensicsConfig) -> CarveReport {
    let mut report = CarveReport::default();
    if data.is_empty() {
        return report;
    }

    // 1. Check if input contains ZIP Local File Headers (broken/truncated HWPX or ZIP)
    if find_subslice(data, &ZIP_LFH_MAGIC).is_some() {
        let zip_rep = carve_zip_local_headers(data, config);
        for entry in &zip_rep.entries {
            let lower = entry.name.to_ascii_lowercase();
            if lower.ends_with(".xml") || lower.ends_with(".hpf") || lower.ends_with(".hml") {
                let repaired = repair_truncated_xml(&entry.payload);
                for text in extract_paragraphs_from_xml(&repaired.repaired_xml) {
                    report.paragraphs.push(CarvedParagraph {
                        source_offset: entry.local_header_offset,
                        text,
                        was_repaired: entry.truncated || repaired.was_modified,
                        after_resync: false,
                    });
                }
                if repaired.was_modified {
                    report
                        .repaired_xml_fragments
                        .push((entry.name.clone(), repaired));
                }
            }
            // Carve embedded images inside binary ZIP entries
            if lower.starts_with("bindata/")
                || lower.ends_with(".png")
                || lower.ends_with(".jpg")
                || lower.ends_with(".jpeg")
                || lower.ends_with(".bmp")
                || lower.ends_with(".gif")
            {
                let imgs = carve_embedded_images(&entry.payload, 8);
                report.images.extend(imgs);
            }
        }
        report.zip_entries = zip_rep.entries;
    }

    // 2. Check if input is raw truncated XML/HML
    let trimmed = super::trim_ascii_leading_whitespace(data);
    if trimmed.starts_with(b"<?xml")
        || trimmed.starts_with(b"<HWPML")
        || trimmed.starts_with(b"<hwpml")
    {
        let repaired = repair_truncated_xml(data);
        for text in extract_paragraphs_from_xml(&repaired.repaired_xml) {
            report.paragraphs.push(CarvedParagraph {
                source_offset: 0,
                text,
                was_repaired: repaired.was_modified,
                after_resync: false,
            });
        }
        report
            .repaired_xml_fragments
            .push(("raw_xml".to_string(), repaired));
    }

    // 3. Sector-level deflate/zlib stream carving + HWP 5.0 TLV resynchronization
    if report.zip_entries.is_empty() && !trimmed.starts_with(b"<?xml") {
        let streams = scan_deflate_streams(data, config);
        for stream in &streams {
            if matches!(
                stream.kind,
                CarvedStreamKind::Hwp5BodyTextSection | CarvedStreamKind::Hwp5DocInfo
            ) {
                let (recs, events, paras, tbls) =
                    resync_hwp5_records(&stream.payload, stream.raw_offset, config);
                report.records.extend(recs);
                report.resync_events.extend(events);
                report.paragraphs.extend(paras);
                report.tables.extend(tbls);
            } else if stream.kind == CarvedStreamKind::XmlPayload {
                let repaired = repair_truncated_xml(&stream.payload);
                for text in extract_paragraphs_from_xml(&repaired.repaired_xml) {
                    report.paragraphs.push(CarvedParagraph {
                        source_offset: stream.raw_offset,
                        text,
                        was_repaired: stream.truncated || repaired.was_modified,
                        after_resync: false,
                    });
                }
                report
                    .repaired_xml_fragments
                    .push((format!("stream@{:#x}", stream.raw_offset), repaired));
            } else if stream.kind == CarvedStreamKind::ImageAsset {
                report
                    .images
                    .extend(carve_embedded_images(&stream.payload, 4));
            }
        }
        report.deflate_streams = streams;
    }

    // 4. Direct embedded image carving from raw container bytes (uncompressed BinData / PrvImage / slack)
    let raw_images = carve_embedded_images(data, 64);
    report.images.extend(raw_images);

    report
}

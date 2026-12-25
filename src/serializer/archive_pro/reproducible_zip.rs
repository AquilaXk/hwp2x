//! Bit-for-Bit Reproducible HWPX/ZIP Archive Engine & Byte-Level Determinism Verifier.
//!
//! Enforces strict KS X 6101 / OWPML & Reproducible-Builds invariants:
//! - Canonical HWPX entry sort order:
//!   1. `mimetype` (uncompressed `Stored` at local header offset 0, zero extra fields)
//!   2. `version.xml`
//!   3. `META-INF/*` (`container.xml`, `manifest.xml`, then lexicographical)
//!   4. `Contents/header.xml`
//!   5. `Contents/section*.xml` (numerically ordered: `section0.xml`, `section2.xml`, `section10.xml`)
//!   6. `Contents/masterpage*.xml` (numerically ordered)
//!   7. Remaining `Contents/*` (`Contents/content.hpf`, then lexicographical)
//!   8. `BinData/*` (lexicographical)
//!   9. `Preview/*` (`PrvText.txt`, `PrvImage.*`, then lexicographical)
//!   10. `Chart/*`, `Scripts/*`, and auxiliary entries (lexicographical)
//! - Fixed DOS modification timestamp (`1980-01-01 00:00:00`: `time = 0x0000`, `date = 0x0021`)
//!   in both Local File Headers and Central Directory Headers.
//! - Complete stripping of host-leaking extra fields (`0x5455` UT, `0x7875` ux UID/GID,
//!   `0x7855` Ux, `0x5855` UX, `0x000D` PKWARE Unix, `0x000A` NTFS timestamps).
//! - Canonical Unix `version_made_by` (`host = 3`) and permissions (`0o100644`).
//! - Canonical XML attribute ordering, LF line endings, and BOM stripping across all XML entries.
//! - Raw binary ZIP parser & verifier ([`verify_reproducible_hwpx`]) checking every LFH, CDH,
//!   extra-field tag, timestamp, permission bit, CRC32, entry order, XML attribute order, and
//!   repack idempotency.

use crate::error::{Hwp2xError, Result};
use crate::serializer::crypto_pro::hashes::{hex_encode, sha256_digest};
use crate::serializer::pro::crc32_ieee;
use crate::serializer::pro::streaming_zip::{DETERMINISTIC_DOS_DATE, DETERMINISTIC_DOS_TIME};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};
use zip::ZipArchive;

/// Standard OCF / KS X 6101 HWPX MIME type payload.
pub const HWPX_MIMETYPE_BYTES: &[u8] = b"application/hwp+zip";

/// Canonical deterministic DOS modification time (`00:00:00`).
pub const CANONICAL_DOS_TIME: u16 = DETERMINISTIC_DOS_TIME;

/// Canonical deterministic DOS modification date (`1980-01-01`).
pub const CANONICAL_DOS_DATE: u16 = DETERMINISTIC_DOS_DATE;

/// Canonical Unix file mode (`0o644`, `-rw-r--r--`).
pub const CANONICAL_UNIX_PERMS: u32 = 0o644;

/// Unix regular file type bitmask (`S_IFREG = 0o100000`).
const UNIX_REGULAR_FILE_TYPE: u32 = 0o100_000;

/// ZIP `version_made_by` host OS code for Unix (`3`).
const ZIP_HOST_UNIX: u16 = 3;

const SIG_LOCAL_FILE_HEADER: u32 = 0x0403_4B50;
const SIG_CENTRAL_DIR_HEADER: u32 = 0x0201_4B50;
const SIG_EOCD: u32 = 0x0605_4B50;
const SIG_ZIP64_EOCD: u32 = 0x0606_4B50;
const SIG_ZIP64_EOCD_LOCATOR: u32 = 0x0706_4B50;

const FLAG_DATA_DESCRIPTOR: u16 = 1 << 3;
const FLAG_UTF8: u16 = 1 << 11;

const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

const VERSION_DEFLATE: u16 = 20;
const VERSION_ZIP64: u16 = 45;

const EXTRA_TAG_ZIP64: u16 = 0x0001;
const EXTRA_TAG_NTFS: u16 = 0x000A;
const EXTRA_TAG_PKWARE_UNIX: u16 = 0x000D;
const EXTRA_TAG_EXTENDED_TIMESTAMP: u16 = 0x5455; // "UT"
const EXTRA_TAG_INFOZIP_UX_OLD: u16 = 0x5855; // "UX"
const EXTRA_TAG_INFOZIP_UX2: u16 = 0x7855; // "Ux"
const EXTRA_TAG_INFOZIP_UID_GID: u16 = 0x7875; // "ux"

const ZIP64_LIMIT_U16: usize = 0xFFFF;
const ZIP64_LIMIT_U32: u64 = 0xFFFF_FFFF;

// ── Canonical HWPX Entry Classification & Ordering ──────────────────────────

/// Logical category rank enforcing canonical HWPX ZIP archive entry order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HwpxEntryCategory {
    /// `mimetype` — MUST be entry #0, uncompressed (`Stored`).
    Mimetype = 0,
    /// `version.xml`
    VersionXml = 1,
    /// `META-INF/*` (`container.xml`, `manifest.xml`, etc.)
    MetaInf = 2,
    /// `Contents/header.xml`
    ContentsHeader = 3,
    /// `Contents/section<N>.xml` (sorted numerically by `<N>`)
    ContentsSection = 4,
    /// `Contents/masterpage<N>.xml` (sorted numerically by `<N>`)
    ContentsMasterPage = 5,
    /// Remaining `Contents/*` (`Contents/content.hpf`, etc.)
    ContentsOther = 6,
    /// `BinData/*`
    BinData = 7,
    /// `Preview/*` (`PrvText.txt`, `PrvImage.*`)
    Preview = 8,
    /// `Chart/*`
    Chart = 9,
    /// `Scripts/*`
    Scripts = 10,
    /// Any other auxiliary package entry (`settings.xml`, etc.)
    Auxiliary = 11,
}

/// Normalize a ZIP entry path (convert `\` to `/`, strip leading `/` and `./`).
pub fn normalize_zip_entry_path(path: &str) -> Result<String> {
    let replaced = path.replace('\\', "/");
    let trimmed = replaced.trim_start_matches('/');
    let mut segments: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Illegal parent directory traversal in ZIP path: '{path}'"
            )));
        }
        segments.push(seg);
    }
    if segments.is_empty() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Empty normalized ZIP entry path from '{path}'"
        )));
    }
    let normalized = segments.join("/");
    if normalized.len() > u16::MAX as usize {
        return Err(Hwp2xError::InvalidFormat(format!(
            "ZIP entry path exceeds 65535 bytes: '{}'",
            &normalized[..64.min(normalized.len())]
        )));
    }
    Ok(normalized)
}

/// Classify a normalized HWPX entry path into its [`HwpxEntryCategory`].
pub fn classify_hwpx_entry(path: &str) -> HwpxEntryCategory {
    if path == "mimetype" {
        return HwpxEntryCategory::Mimetype;
    }
    if path == "version.xml" {
        return HwpxEntryCategory::VersionXml;
    }
    if path.starts_with("META-INF/") {
        return HwpxEntryCategory::MetaInf;
    }
    if path == "Contents/header.xml" {
        return HwpxEntryCategory::ContentsHeader;
    }
    if parse_numbered_xml_stem(path, "Contents/section").is_some() {
        return HwpxEntryCategory::ContentsSection;
    }
    if parse_numbered_xml_stem(path, "Contents/masterpage").is_some() {
        return HwpxEntryCategory::ContentsMasterPage;
    }
    if path.starts_with("Contents/") {
        return HwpxEntryCategory::ContentsOther;
    }
    if path.starts_with("BinData/") {
        return HwpxEntryCategory::BinData;
    }
    if path.starts_with("Preview/") {
        return HwpxEntryCategory::Preview;
    }
    if path.starts_with("Chart/") {
        return HwpxEntryCategory::Chart;
    }
    if path.starts_with("Scripts/") {
        return HwpxEntryCategory::Scripts;
    }
    HwpxEntryCategory::Auxiliary
}

/// Parse `<prefix><u32>.xml` (e.g. `Contents/section10.xml` → `Some(10)`).
fn parse_numbered_xml_stem(path: &str, prefix: &str) -> Option<u32> {
    let rest = path.strip_prefix(prefix)?;
    let digits = rest.strip_suffix(".xml")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

/// Deterministic total ordering for HWPX archive entries.
pub fn canonical_hwpx_entry_cmp(a: &str, b: &str) -> Ordering {
    let cat_a = classify_hwpx_entry(a);
    let cat_b = classify_hwpx_entry(b);
    cat_a.cmp(&cat_b).then_with(|| match cat_a {
        HwpxEntryCategory::MetaInf => {
            let sub_a = meta_inf_subrank(a);
            let sub_b = meta_inf_subrank(b);
            sub_a.cmp(&sub_b).then_with(|| a.cmp(b))
        }
        HwpxEntryCategory::ContentsSection => {
            let na = parse_numbered_xml_stem(a, "Contents/section").unwrap_or(u32::MAX);
            let nb = parse_numbered_xml_stem(b, "Contents/section").unwrap_or(u32::MAX);
            na.cmp(&nb).then_with(|| a.cmp(b))
        }
        HwpxEntryCategory::ContentsMasterPage => {
            let na = parse_numbered_xml_stem(a, "Contents/masterpage").unwrap_or(u32::MAX);
            let nb = parse_numbered_xml_stem(b, "Contents/masterpage").unwrap_or(u32::MAX);
            na.cmp(&nb).then_with(|| a.cmp(b))
        }
        HwpxEntryCategory::ContentsOther => {
            let sub_a = if a == "Contents/content.hpf" {
                0u8
            } else {
                1u8
            };
            let sub_b = if b == "Contents/content.hpf" {
                0u8
            } else {
                1u8
            };
            sub_a.cmp(&sub_b).then_with(|| a.cmp(b))
        }
        HwpxEntryCategory::Preview => {
            let sub_a = preview_subrank(a);
            let sub_b = preview_subrank(b);
            sub_a.cmp(&sub_b).then_with(|| a.cmp(b))
        }
        _ => a.cmp(b),
    })
}

fn meta_inf_subrank(path: &str) -> u8 {
    match path {
        "META-INF/container.xml" => 0,
        "META-INF/manifest.xml" => 1,
        _ => 2,
    }
}

fn preview_subrank(path: &str) -> u8 {
    if path == "Preview/PrvText.txt" {
        0
    } else if path.starts_with("Preview/PrvImage.") {
        1
    } else {
        2
    }
}

/// Returns `true` if `path` is an XML or OPF package file eligible for XML attribute normalization.
pub fn is_xml_entry_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".xml") || lower.ends_with(".hpf") || lower.ends_with(".rels")
}

/// Returns `true` if `path` denotes an already-compressed media asset where Deflate rarely helps.
pub fn is_precompressed_media_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    for ext in [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".mp4", ".mp3", ".m4a", ".ogg", ".zip", ".woff2",
        ".gz", ".zst", ".lz4",
    ] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

// ── Normalized XML Attribute Ordering ───────────────────────────────────────

/// Options controlling deterministic HWPX XML attribute and line-ending normalization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XmlNormalizeOptions {
    /// Preserve a canonical UTF-8 XML declaration when present in input (`<?xml version="1.0" encoding="UTF-8" standalone="yes"?>`).
    pub preserve_xml_decl: bool,
    /// Strip XML comments (`<!-- ... -->`). Defaults to `false` to preserve round-trip metadata.
    pub strip_comments: bool,
    /// Normalize `\r\n` and standalone `\r` line endings to `\n`.
    pub normalize_line_endings: bool,
}

impl Default for XmlNormalizeOptions {
    fn default() -> Self {
        Self {
            preserve_xml_decl: true,
            strip_comments: false,
            normalize_line_endings: true,
        }
    }
}

/// Diagnostics collected while normalizing an XML document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XmlNormalizationStats {
    pub elements_processed: usize,
    pub attributes_sorted_elements: usize,
    pub bom_stripped: bool,
    pub line_endings_normalized: usize,
    pub comments_stripped: usize,
    pub input_bytes: usize,
    pub output_bytes: usize,
}

/// Normalize an HWPX XML string to canonical attribute order, double-quoted attribute escaping,
/// UTF-8 (no BOM), and LF line endings while preserving element structure and self-closing tags.
pub fn normalize_hwpx_xml(xml: &str) -> Result<(String, XmlNormalizationStats)> {
    normalize_hwpx_xml_with_options(xml, &XmlNormalizeOptions::default())
}

/// Normalize UTF-8 XML bytes using [`XmlNormalizeOptions`].
pub fn normalize_hwpx_xml_bytes(
    xml_bytes: &[u8],
    opts: &XmlNormalizeOptions,
) -> Result<(Vec<u8>, XmlNormalizationStats)> {
    let xml = std::str::from_utf8(xml_bytes)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("XML entry is not valid UTF-8: {e}")))?;
    let (normalized, stats) = normalize_hwpx_xml_with_options(xml, opts)?;
    Ok((normalized.into_bytes(), stats))
}

/// Normalize an HWPX XML string with explicit [`XmlNormalizeOptions`].
pub fn normalize_hwpx_xml_with_options(
    xml: &str,
    opts: &XmlNormalizeOptions,
) -> Result<(String, XmlNormalizationStats)> {
    let mut stats = XmlNormalizationStats {
        input_bytes: xml.len(),
        ..XmlNormalizationStats::default()
    };

    let (without_bom, had_bom) = match xml.strip_prefix('\u{FEFF}') {
        Some(rest) => (rest, true),
        None => (xml, false),
    };
    stats.bom_stripped = had_bom;

    let clean_input = if opts.normalize_line_endings {
        let (norm, count) = normalize_newlines_lf(without_bom);
        stats.line_endings_normalized = count;
        norm
    } else {
        without_bom.to_string()
    };

    let mut reader = Reader::from_str(&clean_input);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut out = String::with_capacity(clean_input.len());
    let mut tag_stack: Vec<String> = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Decl(ref decl)) => {
                if opts.preserve_xml_decl {
                    let raw_decl = std::str::from_utf8(decl.as_ref()).unwrap_or("");
                    let version = extract_decl_attr(raw_decl, "version").unwrap_or("1.0");
                    let standalone = extract_decl_attr(raw_decl, "standalone");
                    out.push_str("<?xml version=\"");
                    out.push_str(version);
                    out.push_str("\" encoding=\"UTF-8\"");
                    if let Some(sa) = standalone {
                        out.push_str(" standalone=\"");
                        out.push_str(sa);
                        out.push('"');
                    }
                    out.push_str("?>");
                }
            }
            Ok(Event::Start(ref e)) => {
                let qname = render_normalized_tag(e, false, &mut out, &mut stats)?;
                tag_stack.push(qname);
            }
            Ok(Event::Empty(ref e)) => {
                let _ = render_normalized_tag(e, true, &mut out, &mut stats)?;
            }
            Ok(Event::End(ref e)) => {
                let name = e.name();
                let qname = std::str::from_utf8(name.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 end tag: {err}"))
                })?;
                let Some(expected) = tag_stack.pop() else {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "XML normalization failed: unexpected closing tag '</{qname}>'"
                    )));
                };
                if expected != qname {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "XML normalization failed: mismatched closing tag '</{qname}>', expected '</{expected}>'"
                    )));
                }
                out.push_str("</");
                out.push_str(qname);
                out.push('>');
            }
            Ok(Event::Text(ref e)) => {
                let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML text: {err}"))
                })?;
                let unescaped = unescape_xml_str(raw)?;
                escape_xml_text(&unescaped, &mut out);
            }
            Ok(Event::CData(ref e)) => {
                let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML CDATA: {err}"))
                })?;
                out.push_str("<![CDATA[");
                out.push_str(raw);
                out.push_str("]]>");
            }
            Ok(Event::Comment(ref e)) => {
                if opts.strip_comments {
                    stats.comments_stripped += 1;
                } else {
                    let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                        Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML comment: {err}"))
                    })?;
                    out.push_str("<!--");
                    out.push_str(raw);
                    out.push_str("-->");
                }
            }
            Ok(Event::PI(ref e)) => {
                let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML PI: {err}"))
                })?;
                out.push_str("<?");
                out.push_str(raw);
                out.push_str("?>");
            }
            Ok(Event::DocType(ref e)) => {
                let raw = std::str::from_utf8(e.as_ref()).map_err(|err| {
                    Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML DOCTYPE: {err}"))
                })?;
                out.push_str("<!DOCTYPE");
                out.push_str(raw);
                out.push('>');
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Malformed XML during normalization: {err}"
                )));
            }
        }
        buf.clear();
    }

    if !tag_stack.is_empty() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Unclosed XML element '<{}>'",
            tag_stack.last().map(String::as_str).unwrap_or("")
        )));
    }

    stats.output_bytes = out.len();
    Ok((out, stats))
}

fn normalize_newlines_lf(input: &str) -> (String, usize) {
    let mut out = String::with_capacity(input.len());
    let mut normalized_count = 0usize;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
            normalized_count += 1;
        } else {
            out.push(c);
        }
    }
    (out, normalized_count)
}

fn extract_decl_attr<'a>(decl: &'a str, key: &str) -> Option<&'a str> {
    let idx = decl.find(key)?;
    let rest = decl[idx + key.len()..].trim_start();
    let after_eq = rest.strip_prefix('=')?.trim_start();
    let quote = after_eq.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &after_eq[1..];
    let end = inner.find(quote)?;
    Some(&inner[..end])
}

/// Sort key placing `xmlns` first, `xmlns:<prefix>` second (by prefix), then normal attributes by name.
fn attr_canonical_sort_key(key: &str) -> (u8, &str) {
    if key == "xmlns" {
        (0, "")
    } else if let Some(prefix) = key.strip_prefix("xmlns:") {
        (1, prefix)
    } else {
        (2, key)
    }
}

fn render_normalized_tag(
    e: &BytesStart<'_>,
    self_closing: bool,
    out: &mut String,
    stats: &mut XmlNormalizationStats,
) -> Result<String> {
    let qname = std::str::from_utf8(e.name().as_ref())
        .map_err(|err| Hwp2xError::InvalidFormat(format!("Invalid UTF-8 XML tag name: {err}")))?
        .to_string();
    stats.elements_processed += 1;

    let mut attrs: Vec<(String, String)> = Vec::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();

    for attr_res in e.attributes() {
        let attr = attr_res.map_err(|err| {
            Hwp2xError::InvalidFormat(format!("Malformed XML attribute on '<{qname}>': {err}"))
        })?;
        let key = std::str::from_utf8(attr.key.as_ref()).map_err(|err| {
            Hwp2xError::InvalidFormat(format!(
                "Invalid UTF-8 attribute name on '<{qname}>': {err}"
            ))
        })?;
        let raw_val = std::str::from_utf8(attr.value.as_ref()).map_err(|err| {
            Hwp2xError::InvalidFormat(format!(
                "Invalid UTF-8 attribute value for '{key}' on '<{qname}>': {err}"
            ))
        })?;
        let unescaped = unescape_xml_str(raw_val)?;
        if !seen_keys.insert(key.to_string()) {
            // Preserve last occurrence deterministically if duplicate attribute slipped in.
            if let Some(slot) = attrs.iter_mut().find(|(k, _)| k == key) {
                slot.1 = unescaped;
            }
        } else {
            attrs.push((key.to_string(), unescaped));
        }
    }

    // Detect if sorting changes the order of attributes on this element.
    let was_sorted = attrs
        .windows(2)
        .all(|w| attr_canonical_sort_key(&w[0].0) <= attr_canonical_sort_key(&w[1].0));
    if !was_sorted {
        attrs.sort_by(|a, b| attr_canonical_sort_key(&a.0).cmp(&attr_canonical_sort_key(&b.0)));
        stats.attributes_sorted_elements += 1;
    }

    out.push('<');
    out.push_str(&qname);
    for (k, v) in &attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        escape_xml_attr(v, out);
        out.push('"');
    }
    if self_closing {
        out.push_str("/>");
    } else {
        out.push('>');
    }

    Ok(qname)
}

fn unescape_xml_str(raw: &str) -> Result<String> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err(Hwp2xError::InvalidFormat(
                "Unterminated XML entity reference".to_string(),
            ));
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with('#') => {
                let code = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16)
                } else {
                    entity[1..].parse::<u32>()
                }
                .map_err(|_| {
                    Hwp2xError::InvalidFormat(format!("Invalid numeric XML entity '&{entity};'"))
                })?;
                let ch = char::from_u32(code).ok_or_else(|| {
                    Hwp2xError::InvalidFormat(format!(
                        "Invalid Unicode scalar U+{code:04X} in XML entity"
                    ))
                })?;
                out.push(ch);
            }
            _ => {
                // Preserve unknown custom entity reference verbatim.
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn escape_xml_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(ch),
        }
    }
}

fn escape_xml_attr(val: &str, out: &mut String) {
    for ch in val.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(ch),
        }
    }
}

// ── Reproducible ZIP Builder & Repacker ─────────────────────────────────────

/// Compression policy for a single ZIP entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReproducibleCompression {
    Stored,
    Deflate,
}

impl ReproducibleCompression {
    pub const fn method_id(self) -> u16 {
        match self {
            Self::Stored => METHOD_STORED,
            Self::Deflate => METHOD_DEFLATE,
        }
    }
}

/// Input entry fed to [`ReproducibleZipBuilder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReproducibleZipEntry {
    pub path: String,
    pub data: Vec<u8>,
    /// Optional explicit compression override (`mimetype` always forces `Stored`).
    pub force_compression: Option<ReproducibleCompression>,
}

impl ReproducibleZipEntry {
    pub fn new(path: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            data,
            force_compression: None,
        }
    }

    pub fn stored(path: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            path: path.into(),
            data,
            force_compression: Some(ReproducibleCompression::Stored),
        }
    }
}

/// Options governing bit-for-bit reproducible HWPX/ZIP packaging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducibleZipOptions {
    /// Deflate compression level (`0..=9`, default `6`).
    pub deflate_level: u32,
    /// Normalize XML attribute order, BOM, and LF line endings on `*.xml` / `*.hpf` entries.
    pub normalize_xml: bool,
    /// Detailed XML normalization configuration.
    pub xml_options: XmlNormalizeOptions,
    /// Store pre-compressed media entries uncompressed when Deflate does not shrink them.
    pub store_incompressible_media: bool,
    /// Canonical DOS modification date (`0x0021` = `1980-01-01`).
    pub dos_date: u16,
    /// Canonical DOS modification time (`0x0000` = `00:00:00`).
    pub dos_time: u16,
    /// Canonical Unix file mode (`0o644`).
    pub unix_permissions: u32,
    /// Require `mimetype` to be present (injecting `application/hwp+zip` if missing when `auto_inject_mimetype` is true).
    pub enforce_mimetype_first: bool,
    /// Automatically inject `mimetype` (`application/hwp+zip`) if absent from input entries.
    pub auto_inject_mimetype: bool,
}

impl Default for ReproducibleZipOptions {
    fn default() -> Self {
        Self {
            deflate_level: 6,
            normalize_xml: true,
            xml_options: XmlNormalizeOptions::default(),
            store_incompressible_media: true,
            dos_date: CANONICAL_DOS_DATE,
            dos_time: CANONICAL_DOS_TIME,
            unix_permissions: CANONICAL_UNIX_PERMS,
            enforce_mimetype_first: true,
            auto_inject_mimetype: false,
        }
    }
}

/// Per-entry report emitted by [`build_reproducible_hwpx`] / [`repack_hwpx_reproducible`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducibleEntryReport {
    pub path: String,
    pub category: HwpxEntryCategory,
    pub compression: ReproducibleCompression,
    pub crc32: u32,
    pub uncompressed_size: u64,
    pub compressed_size: u64,
    pub local_header_offset: u64,
    pub xml_normalized: bool,
    pub xml_attributes_reordered: usize,
    pub payload_sha256: String,
}

/// Aggregate build report for a reproducible HWPX archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducibleZipReport {
    pub entry_count: usize,
    pub total_uncompressed_bytes: u64,
    pub total_archive_bytes: u64,
    pub xml_entries_normalized: usize,
    pub xml_elements_reordered: usize,
    pub stored_entries: usize,
    pub deflated_entries: usize,
    pub dos_date: u16,
    pub dos_time: u16,
    pub unix_permissions: u32,
    pub archive_sha256: String,
    pub entries: Vec<ReproducibleEntryReport>,
}

/// Output bytes and report from reproducible HWPX construction.
#[derive(Debug, Clone)]
pub struct ReproducibleZipOutput {
    pub bytes: Vec<u8>,
    pub report: ReproducibleZipReport,
}

/// Accumulating builder that accepts entries in ANY order and emits a 100% bit-identical
/// canonical HWPX/ZIP archive on [`ReproducibleZipBuilder::build`].
#[derive(Debug, Clone)]
pub struct ReproducibleZipBuilder {
    opts: ReproducibleZipOptions,
    entries: BTreeMap<String, ReproducibleZipEntry>,
}

impl Default for ReproducibleZipBuilder {
    fn default() -> Self {
        Self::new(ReproducibleZipOptions::default())
    }
}

impl ReproducibleZipBuilder {
    pub fn new(opts: ReproducibleZipOptions) -> Self {
        Self {
            opts,
            entries: BTreeMap::new(),
        }
    }

    /// Add or replace an entry (path is normalized to relative forward-slash form).
    pub fn add_entry(&mut self, mut entry: ReproducibleZipEntry) -> Result<&mut Self> {
        let norm = normalize_zip_entry_path(&entry.path)?;
        entry.path = norm.clone();
        self.entries.insert(norm, entry);
        Ok(self)
    }

    /// Convenience helper to add raw bytes under `path`.
    pub fn add_bytes(&mut self, path: impl Into<String>, data: Vec<u8>) -> Result<&mut Self> {
        self.add_entry(ReproducibleZipEntry::new(path, data))
    }

    /// Number of queued unique entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries have been added yet.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Sort entries into canonical HWPX order, normalize XML entries, strip all extra fields,
    /// and emit a deterministic ZIP byte stream.
    pub fn build(mut self) -> Result<ReproducibleZipOutput> {
        if self.opts.auto_inject_mimetype && !self.entries.contains_key("mimetype") {
            self.entries.insert(
                "mimetype".to_string(),
                ReproducibleZipEntry::stored("mimetype", HWPX_MIMETYPE_BYTES.to_vec()),
            );
        }

        let mut ordered: Vec<ReproducibleZipEntry> = self.entries.into_values().collect();
        ordered.sort_by(|a, b| canonical_hwpx_entry_cmp(&a.path, &b.path));

        if self.opts.enforce_mimetype_first {
            match ordered.first() {
                Some(first) if first.path == "mimetype" => {}
                _ => {
                    return Err(Hwp2xError::InvalidFormat(
                        "Reproducible HWPX requires a 'mimetype' entry as the first archive entry"
                            .to_string(),
                    ));
                }
            }
        }

        build_canonical_zip_bytes(ordered, &self.opts)
    }
}

/// Build a bit-for-bit reproducible HWPX archive from an arbitrarily ordered list of entries.
pub fn build_reproducible_hwpx(
    entries: Vec<ReproducibleZipEntry>,
    opts: &ReproducibleZipOptions,
) -> Result<ReproducibleZipOutput> {
    let mut builder = ReproducibleZipBuilder::new(opts.clone());
    for entry in entries {
        builder.add_entry(entry)?;
    }
    builder.build()
}

/// Repack an existing HWPX/ZIP archive into a bit-for-bit reproducible canonical HWPX archive,
/// stripping all non-deterministic timestamps, UID/GID/UX extra fields, host comments, and
/// normalizing entry order & XML attribute order.
pub fn repack_hwpx_reproducible(raw_zip: &[u8]) -> Result<ReproducibleZipOutput> {
    repack_hwpx_reproducible_with_options(raw_zip, &ReproducibleZipOptions::default())
}

/// Repack an existing HWPX/ZIP archive using explicit [`ReproducibleZipOptions`].
pub fn repack_hwpx_reproducible_with_options(
    raw_zip: &[u8],
    opts: &ReproducibleZipOptions,
) -> Result<ReproducibleZipOutput> {
    let mut archive = ZipArchive::new(Cursor::new(raw_zip))?;
    let mut builder = ReproducibleZipBuilder::new(opts.clone());

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        if file.is_dir() {
            continue;
        }
        let name = file.name()?.into_owned();
        let mut data = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut data)?;
        builder.add_bytes(name, data)?;
    }

    builder.build()
}

struct PreparedEntry {
    path: String,
    category: HwpxEntryCategory,
    method: ReproducibleCompression,
    crc32: u32,
    uncompressed_size: u64,
    compressed_bytes: Vec<u8>,
    local_header_offset: u64,
    xml_normalized: bool,
    xml_attributes_reordered: usize,
    payload_sha256: String,
}

fn build_canonical_zip_bytes(
    ordered: Vec<ReproducibleZipEntry>,
    opts: &ReproducibleZipOptions,
) -> Result<ReproducibleZipOutput> {
    let level = Compression::new(opts.deflate_level.min(9));
    let mut out = Vec::new();
    let mut prepared: Vec<PreparedEntry> = Vec::with_capacity(ordered.len());

    let mut total_uncompressed = 0u64;
    let mut xml_entries_normalized = 0usize;
    let mut xml_elements_reordered = 0usize;
    let mut stored_entries = 0usize;
    let mut deflated_entries = 0usize;

    let unix_mode_attr = (UNIX_REGULAR_FILE_TYPE | (opts.unix_permissions & 0o7777)) << 16;

    for entry in ordered {
        let category = classify_hwpx_entry(&entry.path);
        let mut xml_normalized = false;
        let mut xml_reordered = 0usize;

        let payload = if opts.normalize_xml && is_xml_entry_path(&entry.path) {
            match normalize_hwpx_xml_bytes(&entry.data, &opts.xml_options) {
                Ok((norm_bytes, xml_stats)) => {
                    xml_normalized = true;
                    xml_reordered = xml_stats.attributes_sorted_elements;
                    xml_entries_normalized += 1;
                    xml_elements_reordered += xml_reordered;
                    norm_bytes
                }
                Err(_) => {
                    // Fallback gracefully if an auxiliary XML file has non-UTF8 or custom syntax.
                    entry.data
                }
            }
        } else {
            entry.data
        };

        let uncomp_len = payload.len() as u64;
        total_uncompressed = total_uncompressed.saturating_add(uncomp_len);
        let crc = crc32_ieee(&payload);
        let payload_sha256 = hex_encode(&sha256_digest(&payload));

        let (method, compressed_bytes) = if category == HwpxEntryCategory::Mimetype
            || entry.force_compression == Some(ReproducibleCompression::Stored)
        {
            (ReproducibleCompression::Stored, payload)
        } else if entry.force_compression == Some(ReproducibleCompression::Deflate) {
            let deflated = deflate_bytes(&payload, level)?;
            (ReproducibleCompression::Deflate, deflated)
        } else if opts.deflate_level == 0 {
            (ReproducibleCompression::Stored, payload)
        } else {
            let deflated = deflate_bytes(&payload, level)?;
            if opts.store_incompressible_media
                && is_precompressed_media_path(&entry.path)
                && deflated.len() >= payload.len()
            {
                (ReproducibleCompression::Stored, payload)
            } else {
                (ReproducibleCompression::Deflate, deflated)
            }
        };

        match method {
            ReproducibleCompression::Stored => stored_entries += 1,
            ReproducibleCompression::Deflate => deflated_entries += 1,
        }

        let local_header_offset = out.len() as u64;
        let comp_len = compressed_bytes.len() as u64;
        let need_zip64_lfh = uncomp_len >= ZIP64_LIMIT_U32 || comp_len >= ZIP64_LIMIT_U32;
        let version_needed = if need_zip64_lfh {
            VERSION_ZIP64
        } else {
            VERSION_DEFLATE
        };
        let flags = FLAG_UTF8;

        let mut extra = Vec::new();
        let (lfh_comp, lfh_uncomp) = if need_zip64_lfh {
            extra.extend_from_slice(&EXTRA_TAG_ZIP64.to_le_bytes());
            extra.extend_from_slice(&16u16.to_le_bytes());
            extra.extend_from_slice(&uncomp_len.to_le_bytes());
            extra.extend_from_slice(&comp_len.to_le_bytes());
            (u32::MAX, u32::MAX)
        } else {
            (comp_len as u32, uncomp_len as u32)
        };

        // Emit 30-byte Local File Header (zero extra fields except ZIP64, zero Data Descriptor).
        out.extend_from_slice(&SIG_LOCAL_FILE_HEADER.to_le_bytes());
        out.extend_from_slice(&version_needed.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&method.method_id().to_le_bytes());
        out.extend_from_slice(&opts.dos_time.to_le_bytes());
        out.extend_from_slice(&opts.dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&lfh_comp.to_le_bytes());
        out.extend_from_slice(&lfh_uncomp.to_le_bytes());
        out.extend_from_slice(&(entry.path.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(entry.path.as_bytes());
        out.extend_from_slice(&extra);
        out.extend_from_slice(&compressed_bytes);

        prepared.push(PreparedEntry {
            path: entry.path,
            category,
            method,
            crc32: crc,
            uncompressed_size: uncomp_len,
            compressed_bytes,
            local_header_offset,
            xml_normalized,
            xml_attributes_reordered: xml_reordered,
            payload_sha256,
        });
    }

    // Emit Central Directory in exact canonical order.
    let cd_offset = out.len() as u64;
    let mut any_zip64 = false;

    for item in &prepared {
        let comp_len = item.compressed_bytes.len() as u64;
        let need_uncomp64 = item.uncompressed_size >= ZIP64_LIMIT_U32;
        let need_comp64 = comp_len >= ZIP64_LIMIT_U32;
        let need_off64 = item.local_header_offset >= ZIP64_LIMIT_U32;
        let entry_zip64 = need_uncomp64 || need_comp64 || need_off64;
        if entry_zip64 {
            any_zip64 = true;
        }

        let version_needed = if entry_zip64 {
            VERSION_ZIP64
        } else {
            VERSION_DEFLATE
        };
        let version_made_by = (ZIP_HOST_UNIX << 8) | version_needed;

        let mut extra = Vec::new();
        if entry_zip64 {
            let mut z64_fields = Vec::new();
            if need_uncomp64 {
                z64_fields.extend_from_slice(&item.uncompressed_size.to_le_bytes());
            }
            if need_comp64 {
                z64_fields.extend_from_slice(&comp_len.to_le_bytes());
            }
            if need_off64 {
                z64_fields.extend_from_slice(&item.local_header_offset.to_le_bytes());
            }
            extra.extend_from_slice(&EXTRA_TAG_ZIP64.to_le_bytes());
            extra.extend_from_slice(&(z64_fields.len() as u16).to_le_bytes());
            extra.extend_from_slice(&z64_fields);
        }

        let cd_comp = if need_comp64 {
            u32::MAX
        } else {
            comp_len as u32
        };
        let cd_uncomp = if need_uncomp64 {
            u32::MAX
        } else {
            item.uncompressed_size as u32
        };
        let cd_off = if need_off64 {
            u32::MAX
        } else {
            item.local_header_offset as u32
        };

        out.extend_from_slice(&SIG_CENTRAL_DIR_HEADER.to_le_bytes());
        out.extend_from_slice(&version_made_by.to_le_bytes());
        out.extend_from_slice(&version_needed.to_le_bytes());
        out.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        out.extend_from_slice(&item.method.method_id().to_le_bytes());
        out.extend_from_slice(&opts.dos_time.to_le_bytes());
        out.extend_from_slice(&opts.dos_date.to_le_bytes());
        out.extend_from_slice(&item.crc32.to_le_bytes());
        out.extend_from_slice(&cd_comp.to_le_bytes());
        out.extend_from_slice(&cd_uncomp.to_le_bytes());
        out.extend_from_slice(&(item.path.len() as u16).to_le_bytes());
        out.extend_from_slice(&(extra.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // file comment length = 0
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number start = 0
        out.extend_from_slice(&0u16.to_le_bytes()); // internal file attributes = 0
        out.extend_from_slice(&unix_mode_attr.to_le_bytes()); // external file attributes (0o100644)
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(item.path.as_bytes());
        out.extend_from_slice(&extra);
    }

    let cd_size = (out.len() as u64) - cd_offset;
    let entry_count = prepared.len();

    let need_z64_eocd = any_zip64
        || entry_count >= ZIP64_LIMIT_U16
        || cd_size >= ZIP64_LIMIT_U32
        || cd_offset >= ZIP64_LIMIT_U32;

    if need_z64_eocd {
        let z64_eocd_offset = out.len() as u64;
        out.extend_from_slice(&SIG_ZIP64_EOCD.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes());
        out.extend_from_slice(&((ZIP_HOST_UNIX << 8) | VERSION_ZIP64).to_le_bytes());
        out.extend_from_slice(&VERSION_ZIP64.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(entry_count as u64).to_le_bytes());
        out.extend_from_slice(&(entry_count as u64).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());

        // ZIP64 EOCD Locator (20 bytes)
        out.extend_from_slice(&SIG_ZIP64_EOCD_LOCATOR.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&z64_eocd_offset.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
    }

    let eocd_count = if entry_count >= ZIP64_LIMIT_U16 {
        u16::MAX
    } else {
        entry_count as u16
    };
    let eocd_cd_size = if cd_size >= ZIP64_LIMIT_U32 {
        u32::MAX
    } else {
        cd_size as u32
    };
    let eocd_cd_offset = if cd_offset >= ZIP64_LIMIT_U32 {
        u32::MAX
    } else {
        cd_offset as u32
    };

    // Standard EOCD (22 bytes, zero archive comment).
    out.extend_from_slice(&SIG_EOCD.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&eocd_count.to_le_bytes());
    out.extend_from_slice(&eocd_count.to_le_bytes());
    out.extend_from_slice(&eocd_cd_size.to_le_bytes());
    out.extend_from_slice(&eocd_cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length = 0

    let archive_sha256 = hex_encode(&sha256_digest(&out));
    let total_archive_bytes = out.len() as u64;

    let entry_reports: Vec<ReproducibleEntryReport> = prepared
        .into_iter()
        .map(|p| ReproducibleEntryReport {
            path: p.path,
            category: p.category,
            compression: p.method,
            crc32: p.crc32,
            uncompressed_size: p.uncompressed_size,
            compressed_size: p.compressed_bytes.len() as u64,
            local_header_offset: p.local_header_offset,
            xml_normalized: p.xml_normalized,
            xml_attributes_reordered: p.xml_attributes_reordered,
            payload_sha256: p.payload_sha256,
        })
        .collect();

    let report = ReproducibleZipReport {
        entry_count,
        total_uncompressed_bytes: total_uncompressed,
        total_archive_bytes,
        xml_entries_normalized,
        xml_elements_reordered,
        stored_entries,
        deflated_entries,
        dos_date: opts.dos_date,
        dos_time: opts.dos_time,
        unix_permissions: opts.unix_permissions,
        archive_sha256,
        entries: entry_reports,
    };

    Ok(ReproducibleZipOutput { bytes: out, report })
}

fn deflate_bytes(data: &[u8], level: Compression) -> Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(data.len() / 2), level);
    encoder
        .write_all(data)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP Deflate encode failed: {e}")))?;
    encoder
        .finish()
        .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP Deflate finish failed: {e}")))
}

// ── Byte-Level Determinism & Hygiene Verifier ───────────────────────────────

/// Taxonomy of determinism or OCF/HWPX hygiene violations detected in a raw ZIP binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeterminismViolationKind {
    MimetypeNotFirst,
    MimetypeCompressed,
    MimetypeWrongPayload,
    MimetypeNonZeroOffset,
    NonCanonicalEntryOrder,
    NonCanonicalTimestamp,
    ForbiddenExtraField,
    NonCanonicalPermissions,
    NonCanonicalHostOs,
    NonEmptyComment,
    DataDescriptorFlagPresent,
    Crc32Mismatch,
    XmlAttributesNotNormalized,
    RepackNotBitIdentical,
    StructuralMismatch,
}

/// A single determinism violation pinpointing the offending entry and detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterminismViolation {
    pub kind: DeterminismViolationKind,
    pub entry: Option<String>,
    pub detail: String,
}

/// Raw low-level header summary extracted during verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedZipEntryInfo {
    pub path: String,
    pub local_header_offset: u64,
    pub compression_method: u16,
    pub lfh_dos_time: u16,
    pub lfh_dos_date: u16,
    pub cd_dos_time: u16,
    pub cd_dos_date: u16,
    pub unix_mode: u32,
    pub lfh_extra_tags: Vec<u16>,
    pub cd_extra_tags: Vec<u16>,
    pub crc32: u32,
    pub uncompressed_size: u64,
    pub compressed_size: u64,
}

/// Complete verification report produced by [`verify_reproducible_hwpx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducibilityCheckReport {
    pub is_reproducible: bool,
    pub archive_sha256: String,
    pub entry_count: usize,
    pub checks_passed: usize,
    pub repack_bit_identical: bool,
    pub violations: Vec<DeterminismViolation>,
    pub entries: Vec<VerifiedZipEntryInfo>,
}

/// Options controlling [`verify_reproducible_hwpx_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReproducibilityVerifyOptions {
    pub expected_dos_date: u16,
    pub expected_dos_time: u16,
    pub expected_unix_permissions: u32,
    pub require_mimetype_first: bool,
    pub check_xml_normalization: bool,
    pub check_repack_idempotency: bool,
    pub deflate_level_for_idempotency: u32,
}

impl Default for ReproducibilityVerifyOptions {
    fn default() -> Self {
        Self {
            expected_dos_date: CANONICAL_DOS_DATE,
            expected_dos_time: CANONICAL_DOS_TIME,
            expected_unix_permissions: CANONICAL_UNIX_PERMS,
            require_mimetype_first: true,
            check_xml_normalization: true,
            check_repack_idempotency: true,
            deflate_level_for_idempotency: 6,
        }
    }
}

/// Verify that `zip_bytes` satisfies every bit-for-bit reproducible HWPX invariant:
/// canonical entry order, `mimetype` uncompressed first at offset 0, fixed DOS timestamp
/// (`1980-01-01 00:00:00`), stripped UID/GID/UX/UT extra fields, canonical Unix `0644`
/// permissions, normalized XML attributes, valid CRC32s, and bit-identical repack idempotency.
pub fn verify_reproducible_hwpx(zip_bytes: &[u8]) -> Result<ReproducibilityCheckReport> {
    verify_reproducible_hwpx_with_options(zip_bytes, &ReproducibilityVerifyOptions::default())
}

/// Verify reproducible HWPX invariants with explicit [`ReproducibilityVerifyOptions`].
pub fn verify_reproducible_hwpx_with_options(
    zip_bytes: &[u8],
    opts: &ReproducibilityVerifyOptions,
) -> Result<ReproducibilityCheckReport> {
    let archive_sha256 = hex_encode(&sha256_digest(zip_bytes));
    let mut violations: Vec<DeterminismViolation> = Vec::new();
    let mut checks_passed = 0usize;

    let eocd_pos = find_eocd_offset(zip_bytes).ok_or_else(|| {
        Hwp2xError::InvalidFormat("ZIP archive missing End of Central Directory (EOCD)".to_string())
    })?;

    let eocd_comment_len = read_u16_le(zip_bytes, eocd_pos + 20) as usize;
    if eocd_comment_len != 0 {
        violations.push(DeterminismViolation {
            kind: DeterminismViolationKind::NonEmptyComment,
            entry: None,
            detail: format!("Archive EOCD comment must be empty (found {eocd_comment_len} bytes)"),
        });
    } else {
        checks_passed += 1;
    }

    let (cd_count, cd_size, cd_offset) = resolve_cd_bounds(zip_bytes, eocd_pos)?;
    let cd_end = cd_offset.checked_add(cd_size).ok_or_else(|| {
        Hwp2xError::InvalidFormat("ZIP Central Directory range overflow".to_string())
    })?;
    if cd_end as usize > zip_bytes.len() {
        return Err(Hwp2xError::InvalidFormat(
            "ZIP Central Directory extends past end of archive".to_string(),
        ));
    }

    let mut pos = cd_offset as usize;
    let mut entries: Vec<VerifiedZipEntryInfo> = Vec::with_capacity(cd_count as usize);
    let mut names_in_order: Vec<String> = Vec::with_capacity(cd_count as usize);
    let mut prev_lfh_offset: Option<u64> = None;

    for idx in 0..cd_count {
        if pos + 46 > cd_end as usize {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Truncated Central Directory header at entry {idx}"
            )));
        }
        let sig = read_u32_le(zip_bytes, pos);
        if sig != SIG_CENTRAL_DIR_HEADER {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Invalid Central Directory signature 0x{sig:08X} at entry {idx}"
            )));
        }

        let version_made_by = read_u16_le(zip_bytes, pos + 4);
        let cd_flags = read_u16_le(zip_bytes, pos + 8);
        let cd_method = read_u16_le(zip_bytes, pos + 10);
        let cd_time = read_u16_le(zip_bytes, pos + 12);
        let cd_date = read_u16_le(zip_bytes, pos + 14);
        let cd_crc = read_u32_le(zip_bytes, pos + 16);
        let cd_comp32 = read_u32_le(zip_bytes, pos + 20);
        let cd_uncomp32 = read_u32_le(zip_bytes, pos + 24);
        let name_len = read_u16_le(zip_bytes, pos + 28) as usize;
        let extra_len = read_u16_le(zip_bytes, pos + 30) as usize;
        let comment_len = read_u16_le(zip_bytes, pos + 32) as usize;
        let ext_attr = read_u32_le(zip_bytes, pos + 38);
        let lfh_off32 = read_u32_le(zip_bytes, pos + 42);

        let name_start = pos + 46;
        let extra_start = name_start + name_len;
        let comment_start = extra_start + extra_len;
        let next_pos = comment_start + comment_len;
        if next_pos > cd_end as usize {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Truncated Central Directory variable fields at entry {idx}"
            )));
        }

        let path = std::str::from_utf8(&zip_bytes[name_start..extra_start])
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Non-UTF8 ZIP entry name: {e}")))?
            .to_string();
        let cd_extra = &zip_bytes[extra_start..comment_start];
        let cd_extra_tags = parse_extra_field_tags(cd_extra);
        let (uncomp_size, comp_size, lfh_offset) =
            resolve_zip64_sizes(cd_extra, cd_uncomp32, cd_comp32, lfh_off32);

        // 1. Check host OS & Unix permissions.
        let host_os = version_made_by >> 8;
        if host_os != ZIP_HOST_UNIX {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::NonCanonicalHostOs,
                entry: Some(path.clone()),
                detail: format!("CD version_made_by host OS is {host_os}, expected Unix (3)"),
            });
        } else {
            checks_passed += 1;
        }

        let unix_mode = (ext_attr >> 16) & 0o7777;
        if unix_mode != (opts.expected_unix_permissions & 0o7777) {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::NonCanonicalPermissions,
                entry: Some(path.clone()),
                detail: format!(
                    "Unix mode is 0o{unix_mode:04o}, expected 0o{:04o}",
                    opts.expected_unix_permissions & 0o7777
                ),
            });
        } else {
            checks_passed += 1;
        }

        // 2. Check CD comment.
        if comment_len != 0 {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::NonEmptyComment,
                entry: Some(path.clone()),
                detail: format!("Entry comment must be empty (found {comment_len} bytes)"),
            });
        } else {
            checks_passed += 1;
        }

        // 3. Check CD timestamps & extra fields.
        if cd_time != opts.expected_dos_time || cd_date != opts.expected_dos_date {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::NonCanonicalTimestamp,
                entry: Some(path.clone()),
                detail: format!(
                    "CD DOS timestamp is date=0x{cd_date:04X} time=0x{cd_time:04X}, expected date=0x{:04X} time=0x{:04X}",
                    opts.expected_dos_date, opts.expected_dos_time
                ),
            });
        } else {
            checks_passed += 1;
        }

        check_forbidden_extra_tags(
            &cd_extra_tags,
            "CDH",
            &path,
            &mut violations,
            &mut checks_passed,
        );

        // 4. Inspect corresponding Local File Header.
        let lfh_pos = lfh_offset as usize;
        if lfh_pos + 30 > zip_bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Local File Header offset {lfh_offset} out of bounds for '{path}'"
            )));
        }
        let lfh_sig = read_u32_le(zip_bytes, lfh_pos);
        if lfh_sig != SIG_LOCAL_FILE_HEADER {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Invalid LFH signature 0x{lfh_sig:08X} for '{path}'"
            )));
        }

        if let Some(prev) = prev_lfh_offset
            && lfh_offset <= prev
        {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::StructuralMismatch,
                entry: Some(path.clone()),
                detail: format!(
                    "LFH offset {lfh_offset} is not strictly greater than previous LFH offset {prev}"
                ),
            });
        }
        prev_lfh_offset = Some(lfh_offset);

        let lfh_flags = read_u16_le(zip_bytes, lfh_pos + 6);
        let lfh_method = read_u16_le(zip_bytes, lfh_pos + 8);
        let lfh_time = read_u16_le(zip_bytes, lfh_pos + 10);
        let lfh_date = read_u16_le(zip_bytes, lfh_pos + 12);
        let lfh_crc = read_u32_le(zip_bytes, lfh_pos + 14);
        let lfh_name_len = read_u16_le(zip_bytes, lfh_pos + 26) as usize;
        let lfh_extra_len = read_u16_le(zip_bytes, lfh_pos + 28) as usize;

        if lfh_time != opts.expected_dos_time || lfh_date != opts.expected_dos_date {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::NonCanonicalTimestamp,
                entry: Some(path.clone()),
                detail: format!(
                    "LFH DOS timestamp is date=0x{lfh_date:04X} time=0x{lfh_time:04X}, expected date=0x{:04X} time=0x{:04X}",
                    opts.expected_dos_date, opts.expected_dos_time
                ),
            });
        } else {
            checks_passed += 1;
        }

        if (lfh_flags & FLAG_DATA_DESCRIPTOR) != 0 || (cd_flags & FLAG_DATA_DESCRIPTOR) != 0 {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::DataDescriptorFlagPresent,
                entry: Some(path.clone()),
                detail: "Bit 3 (Data Descriptor) flag is set; deterministic HWPX writes exact LFH sizes upfront".to_string(),
            });
        } else {
            checks_passed += 1;
        }

        let lfh_extra_start = lfh_pos + 30 + lfh_name_len;
        let lfh_data_start = lfh_extra_start + lfh_extra_len;
        let lfh_data_end = lfh_data_start + comp_size as usize;
        if lfh_data_end > zip_bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Compressed payload out of bounds for '{path}'"
            )));
        }

        let lfh_extra = &zip_bytes[lfh_extra_start..lfh_data_start];
        let lfh_extra_tags = parse_extra_field_tags(lfh_extra);
        check_forbidden_extra_tags(
            &lfh_extra_tags,
            "LFH",
            &path,
            &mut violations,
            &mut checks_passed,
        );

        // 5. Decompress payload & verify CRC32.
        let raw_comp = &zip_bytes[lfh_data_start..lfh_data_end];
        let decompressed = match cd_method {
            METHOD_STORED => raw_comp.to_vec(),
            METHOD_DEFLATE => {
                let mut dec = DeflateDecoder::new(raw_comp);
                let mut buf = Vec::with_capacity(uncomp_size as usize);
                dec.read_to_end(&mut buf).map_err(|e| {
                    Hwp2xError::InvalidFormat(format!("Deflate decode failed for '{path}': {e}"))
                })?;
                buf
            }
            other => {
                return Err(Hwp2xError::Unsupported(format!(
                    "Unsupported ZIP compression method {other} for '{path}'"
                )));
            }
        };

        let actual_crc = crc32_ieee(&decompressed);
        let lfh_crc_ok = (lfh_flags & FLAG_DATA_DESCRIPTOR) != 0 || lfh_crc == actual_crc;
        if actual_crc != cd_crc || !lfh_crc_ok || lfh_method != cd_method {
            violations.push(DeterminismViolation {
                kind: DeterminismViolationKind::Crc32Mismatch,
                entry: Some(path.clone()),
                detail: format!(
                    "CRC32/method mismatch: actual=0x{actual_crc:08X} cd=0x{cd_crc:08X} lfh=0x{lfh_crc:08X}"
                ),
            });
        } else {
            checks_passed += 1;
        }

        // 6. Verify mimetype invariants if entry #0.
        if idx == 0 && opts.require_mimetype_first {
            if path != "mimetype" {
                violations.push(DeterminismViolation {
                    kind: DeterminismViolationKind::MimetypeNotFirst,
                    entry: Some(path.clone()),
                    detail: format!("First archive entry is '{path}', expected 'mimetype'"),
                });
            } else {
                checks_passed += 1;
                if cd_method != METHOD_STORED {
                    violations.push(DeterminismViolation {
                        kind: DeterminismViolationKind::MimetypeCompressed,
                        entry: Some(path.clone()),
                        detail: format!("'mimetype' must be Stored (0), found method {cd_method}"),
                    });
                } else {
                    checks_passed += 1;
                }
                if lfh_offset != 0 {
                    violations.push(DeterminismViolation {
                        kind: DeterminismViolationKind::MimetypeNonZeroOffset,
                        entry: Some(path.clone()),
                        detail: format!("'mimetype' LFH offset is {lfh_offset}, expected 0"),
                    });
                } else {
                    checks_passed += 1;
                }
                if decompressed.as_slice() != HWPX_MIMETYPE_BYTES {
                    violations.push(DeterminismViolation {
                        kind: DeterminismViolationKind::MimetypeWrongPayload,
                        entry: Some(path.clone()),
                        detail: format!(
                            "'mimetype' payload mismatch (got {} bytes)",
                            decompressed.len()
                        ),
                    });
                } else {
                    checks_passed += 1;
                }
            }
        }

        // 7. Verify XML attribute normalization on XML entries.
        if opts.check_xml_normalization
            && is_xml_entry_path(&path)
            && let Ok(xml_str) = std::str::from_utf8(&decompressed)
            && let Ok((norm, _)) = normalize_hwpx_xml(xml_str)
        {
            if norm != xml_str {
                violations.push(DeterminismViolation {
                    kind: DeterminismViolationKind::XmlAttributesNotNormalized,
                    entry: Some(path.clone()),
                    detail: "XML entry differs from canonical normalized attribute/LF form"
                        .to_string(),
                });
            } else {
                checks_passed += 1;
            }
        }

        names_in_order.push(path.clone());
        entries.push(VerifiedZipEntryInfo {
            path,
            local_header_offset: lfh_offset,
            compression_method: cd_method,
            lfh_dos_time: lfh_time,
            lfh_dos_date: lfh_date,
            cd_dos_time: cd_time,
            cd_dos_date: cd_date,
            unix_mode,
            lfh_extra_tags,
            cd_extra_tags,
            crc32: cd_crc,
            uncompressed_size: uncomp_size,
            compressed_size: comp_size,
        });

        pos = next_pos;
    }

    // 8. Check canonical HWPX entry sort order across entire archive.
    let mut expected_order = names_in_order.clone();
    expected_order.sort_by(|a, b| canonical_hwpx_entry_cmp(a, b));
    if names_in_order != expected_order {
        violations.push(DeterminismViolation {
            kind: DeterminismViolationKind::NonCanonicalEntryOrder,
            entry: None,
            detail: format!(
                "Archive entries are not in canonical HWPX order (first mismatch among {} entries)",
                names_in_order.len()
            ),
        });
    } else {
        checks_passed += 1;
    }

    // 9. Repack idempotency verification.
    let mut repack_bit_identical = true;
    if opts.check_repack_idempotency {
        let repack_opts = ReproducibleZipOptions {
            deflate_level: opts.deflate_level_for_idempotency,
            normalize_xml: opts.check_xml_normalization,
            dos_date: opts.expected_dos_date,
            dos_time: opts.expected_dos_time,
            unix_permissions: opts.expected_unix_permissions,
            enforce_mimetype_first: opts.require_mimetype_first,
            ..ReproducibleZipOptions::default()
        };
        match repack_hwpx_reproducible_with_options(zip_bytes, &repack_opts) {
            Ok(repacked) => {
                if repacked.bytes != zip_bytes {
                    repack_bit_identical = false;
                    violations.push(DeterminismViolation {
                        kind: DeterminismViolationKind::RepackNotBitIdentical,
                        entry: None,
                        detail: format!(
                            "Re-packed archive differs from input ({} vs {} bytes, sha256 {} vs {})",
                            repacked.bytes.len(),
                            zip_bytes.len(),
                            repacked.report.archive_sha256,
                            archive_sha256
                        ),
                    });
                } else {
                    checks_passed += 1;
                }
            }
            Err(err) => {
                repack_bit_identical = false;
                violations.push(DeterminismViolation {
                    kind: DeterminismViolationKind::RepackNotBitIdentical,
                    entry: None,
                    detail: format!("Repack idempotency check failed: {err}"),
                });
            }
        }
    }

    Ok(ReproducibilityCheckReport {
        is_reproducible: violations.is_empty(),
        archive_sha256,
        entry_count: entries.len(),
        checks_passed,
        repack_bit_identical,
        violations,
        entries,
    })
}

fn check_forbidden_extra_tags(
    tags: &[u16],
    where_label: &str,
    entry_path: &str,
    violations: &mut Vec<DeterminismViolation>,
    checks_passed: &mut usize,
) {
    let mut found_bad = false;
    for &tag in tags {
        if tag == EXTRA_TAG_ZIP64 {
            continue;
        }
        found_bad = true;
        let tag_desc = match tag {
            EXTRA_TAG_EXTENDED_TIMESTAMP => "Extended Timestamp (UT 0x5455)",
            EXTRA_TAG_INFOZIP_UID_GID => "Info-ZIP Unix UID/GID (ux 0x7875)",
            EXTRA_TAG_INFOZIP_UX2 => "Info-ZIP Unix2 (Ux 0x7855)",
            EXTRA_TAG_INFOZIP_UX_OLD => "Info-ZIP Unix (UX 0x5855)",
            EXTRA_TAG_PKWARE_UNIX => "PKWARE Unix (0x000D)",
            EXTRA_TAG_NTFS => "NTFS Timestamps (0x000A)",
            _ => "Non-canonical extra field",
        };
        violations.push(DeterminismViolation {
            kind: DeterminismViolationKind::ForbiddenExtraField,
            entry: Some(entry_path.to_string()),
            detail: format!(
                "{where_label} contains forbidden extra field {tag_desc} (0x{tag:04X})"
            ),
        });
    }
    if !found_bad {
        *checks_passed += 1;
    }
}

fn parse_extra_field_tags(extra: &[u8]) -> Vec<u16> {
    let mut tags = Vec::new();
    let mut i = 0usize;
    while i + 4 <= extra.len() {
        let tag = read_u16_le(extra, i);
        let len = read_u16_le(extra, i + 2) as usize;
        tags.push(tag);
        i = i.saturating_add(4).saturating_add(len);
    }
    tags
}

fn resolve_zip64_sizes(extra: &[u8], uncomp32: u32, comp32: u32, off32: u32) -> (u64, u64, u64) {
    let mut uncomp = u64::from(uncomp32);
    let mut comp = u64::from(comp32);
    let mut off = u64::from(off32);

    let mut i = 0usize;
    while i + 4 <= extra.len() {
        let tag = read_u16_le(extra, i);
        let len = read_u16_le(extra, i + 2) as usize;
        let data_start = i + 4;
        let data_end = (data_start + len).min(extra.len());
        if tag == EXTRA_TAG_ZIP64 {
            let mut p = data_start;
            if uncomp32 == u32::MAX && p + 8 <= data_end {
                uncomp = read_u64_le(extra, p);
                p += 8;
            }
            if comp32 == u32::MAX && p + 8 <= data_end {
                comp = read_u64_le(extra, p);
                p += 8;
            }
            if off32 == u32::MAX && p + 8 <= data_end {
                off = read_u64_le(extra, p);
            }
            break;
        }
        i = data_end;
    }
    (uncomp, comp, off)
}

fn find_eocd_offset(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 22 {
        return None;
    }
    let min_pos = bytes.len().saturating_sub(22 + 65_535);
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32_le(bytes, pos) == SIG_EOCD {
            let comment_len = read_u16_le(bytes, pos + 20) as usize;
            if pos + 22 + comment_len == bytes.len() {
                return Some(pos);
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    None
}

fn resolve_cd_bounds(bytes: &[u8], eocd_pos: usize) -> Result<(u64, u64, u64)> {
    let count16 = read_u16_le(bytes, eocd_pos + 10);
    let size32 = read_u32_le(bytes, eocd_pos + 12);
    let off32 = read_u32_le(bytes, eocd_pos + 16);

    if count16 == u16::MAX || size32 == u32::MAX || off32 == u32::MAX {
        if eocd_pos < 20 {
            return Err(Hwp2xError::InvalidFormat(
                "Missing ZIP64 EOCD Locator before EOCD".to_string(),
            ));
        }
        let loc_pos = eocd_pos - 20;
        if read_u32_le(bytes, loc_pos) != SIG_ZIP64_EOCD_LOCATOR {
            return Err(Hwp2xError::InvalidFormat(
                "Invalid ZIP64 EOCD Locator signature".to_string(),
            ));
        }
        let z64_off = read_u64_le(bytes, loc_pos + 8) as usize;
        if z64_off + 56 > bytes.len() || read_u32_le(bytes, z64_off) != SIG_ZIP64_EOCD {
            return Err(Hwp2xError::InvalidFormat(
                "Invalid ZIP64 EOCD record".to_string(),
            ));
        }
        let count64 = read_u64_le(bytes, z64_off + 32);
        let size64 = read_u64_le(bytes, z64_off + 40);
        let off64 = read_u64_le(bytes, z64_off + 48);
        return Ok((count64, size64, off64));
    }

    Ok((u64::from(count16), u64::from(size32), u64::from(off32)))
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

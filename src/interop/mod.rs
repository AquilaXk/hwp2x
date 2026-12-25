//! Cross-office interoperability: DOCX, ODT, RTF 1.9 Korean, EPUB 3 & XeLaTeX (Wave 14).
//!
//! 100% deterministic and WASM-safe (zero `SystemTime::now()` / `Instant::now()` calls, fixed
//! DOS epoch `1980-01-01 00:00:00` for all ZIP-packaged formats).

#[allow(dead_code, unused_imports)]
pub(crate) mod docx;
#[allow(dead_code, unused_imports)]
pub(crate) mod epub;
#[allow(dead_code, unused_imports)]
pub(crate) mod latex_doc;
#[allow(dead_code, unused_imports)]
pub(crate) mod odt;
#[allow(dead_code, unused_imports)]
pub(crate) mod rtf;

#[cfg(test)]
mod tests;

pub use docx::{export_docx, parse_docx};
pub use epub::{EpubOptions, export_epub};
pub use latex_doc::{LatexOptions, export_latex};
pub use odt::{export_odt, parse_odt};
pub use rtf::{export_rtf, parse_rtf};

use crate::error::{Hwp2xError, Result};
use crate::model::{BinDataItem, BorderFill, CharShape, DocInfo, FontFace, ParaShape};
use crate::units::HwpUnit;
use std::io::{Cursor, Read};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive};

/// Maximum ZIP entries accepted when parsing DOCX / ODT interop containers.
pub(crate) const MAX_INTEROP_ZIP_ENTRIES: usize = 10_000;
/// Maximum uncompressed size of any single DOCX / ODT ZIP entry (64 MiB).
pub(crate) const MAX_INTEROP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum cumulative uncompressed bytes read across a DOCX / ODT ZIP container (256 MiB).
pub(crate) const MAX_INTEROP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Fail-closed ZIP decompression budget shared by DOCX and ODT importers.
pub(crate) struct InteropZipBudget {
    total_read: u64,
}

impl InteropZipBudget {
    pub(crate) fn open_checked<'a>(
        bytes: &'a [u8],
        format_label: &str,
    ) -> Result<(ZipArchive<Cursor<&'a [u8]>>, Self)> {
        if bytes.len() as u64 > MAX_INTEROP_TOTAL_BYTES {
            return Err(Hwp2xError::LimitExceeded(format!(
                "{format_label} input ({} bytes) exceeds maximum allowed limit ({MAX_INTEROP_TOTAL_BYTES} bytes)",
                bytes.len()
            )));
        }
        let archive = ZipArchive::new(Cursor::new(bytes))?;
        if archive.len() > MAX_INTEROP_ZIP_ENTRIES {
            return Err(Hwp2xError::LimitExceeded(format!(
                "{format_label} archive contains {} entries, exceeding limit of {MAX_INTEROP_ZIP_ENTRIES}",
                archive.len()
            )));
        }
        Ok((archive, Self { total_read: 0 }))
    }

    pub(crate) fn read_bytes(
        &mut self,
        archive: &mut ZipArchive<Cursor<&[u8]>>,
        name: &str,
    ) -> Result<Option<Vec<u8>>> {
        let entry = match archive.by_name(name) {
            Ok(f) => f,
            Err(zip::result::ZipError::FileNotFound) => return Ok(None),
            Err(e) => return Err(Hwp2xError::Zip(e)),
        };
        let mut out = Vec::new();
        entry
            .take(MAX_INTEROP_ENTRY_BYTES.saturating_add(1))
            .read_to_end(&mut out)?;
        if out.len() as u64 > MAX_INTEROP_ENTRY_BYTES {
            return Err(Hwp2xError::LimitExceeded(format!(
                "Archive entry '{name}' exceeds {MAX_INTEROP_ENTRY_BYTES} byte security ceiling"
            )));
        }
        self.total_read = self.total_read.saturating_add(out.len() as u64);
        if self.total_read > MAX_INTEROP_TOTAL_BYTES {
            return Err(Hwp2xError::LimitExceeded(format!(
                "Archive cumulative uncompressed size ({} bytes) exceeds {MAX_INTEROP_TOTAL_BYTES} byte security ceiling at '{name}'",
                self.total_read
            )));
        }
        Ok(Some(out))
    }

    pub(crate) fn read_text(
        &mut self,
        archive: &mut ZipArchive<Cursor<&[u8]>>,
        name: &str,
    ) -> Result<Option<String>> {
        match self.read_bytes(archive, name)? {
            Some(raw) => Ok(String::from_utf8(raw).ok()),
            None => Ok(None),
        }
    }
}

/// Fixed deterministic DOS epoch (`1980-01-01 00:00:00`) for reproducible ZIP packages.
pub(crate) fn fixed_zip_time() -> DateTime {
    DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap_or_default()
}

/// ZIP entry options for uncompressed (`Stored`) entries (e.g. ODT/EPUB `mimetype`).
pub(crate) fn zip_stored_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(fixed_zip_time())
}

/// ZIP entry options for compressed (`Deflated`) entries with fixed deterministic epoch.
pub(crate) fn zip_deflated_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(fixed_zip_time())
}

/// Escape text or attribute values for XML 1.0 / XHTML.
pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Strip illegal XML 1.0 control characters while preserving tab/LF/CR
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

/// Map a file extension (case-insensitive, with or without leading dot) to an image MIME type.
pub(crate) fn mime_from_ext(ext: &str) -> &'static str {
    match ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "tif" | "tiff" => "image/tiff",
        "emf" => "image/x-emf",
        "wmf" => "image/x-wmf",
        _ => "application/octet-stream",
    }
}

/// Detect image extension from magic bytes, falling back to `"bin"`.
pub(crate) fn detect_image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "gif"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        "svg"
    } else {
        "bin"
    }
}

/// Extract normalized image extension for a [`BinDataItem`].
pub(crate) fn normalized_bin_ext(item: &BinDataItem) -> String {
    let raw = item.ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if !raw.is_empty() && raw != "bin" {
        if raw == "jpg" {
            "jpeg".to_string()
        } else {
            raw
        }
    } else {
        let detected = detect_image_ext(&item.data);
        if detected != "bin" {
            detected.to_string()
        } else if !raw.is_empty() {
            raw
        } else {
            "png".to_string()
        }
    }
}

/// Read intrinsic pixel dimensions `(width, height)` from PNG, JPEG, GIF, or BMP headers.
pub(crate) fn detect_image_dimensions_px(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG IHDR: bytes 16..24
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // GIF logical screen descriptor: bytes 6..10
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // BMP DIB header: bytes 18..26
    if bytes.len() >= 26 && bytes.starts_with(b"BM") {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // JPEG SOF0/SOF1/SOF2
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 4 <= bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(marker, 0xC0..=0xC2) && seg_len >= 7 {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            i += seg_len;
        }
    }
    None
}

/// Ensure a font face exists in `DocInfo`, returning its ID.
pub(crate) fn ensure_font(doc_info: &mut DocInfo, name: &str) -> u16 {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Some(existing) = doc_info.fonts.iter().find(|f| f.name == trimmed) {
        return existing.id;
    }
    let id = doc_info.fonts.len() as u16;
    doc_info.fonts.push(FontFace::new(id, trimmed));
    id
}

/// Deduplicate or insert a `CharShape` in `DocInfo` based on visual formatting attributes.
pub(crate) fn ensure_char_shape(doc_info: &mut DocInfo, cs: CharShape) -> u16 {
    if let Some(existing) = doc_info.char_shapes.iter().find(|c| {
        c.font_ids == cs.font_ids
            && c.base_size == cs.base_size
            && c.bold == cs.bold
            && c.italic == cs.italic
            && c.underline == cs.underline
            && c.strikeout == cs.strikeout
            && c.superscript == cs.superscript
            && c.subscript == cs.subscript
            && c.text_color == cs.text_color
            && c.shade_color == cs.shade_color
    }) {
        return existing.id;
    }
    doc_info.push_char_shape(cs)
}

/// Deduplicate or insert a `ParaShape` in `DocInfo` based on layout/list/heading attributes.
pub(crate) fn ensure_para_shape(doc_info: &mut DocInfo, ps: ParaShape) -> u16 {
    if let Some(existing) = doc_info.para_shapes.iter().find(|p| {
        p.alignment == ps.alignment
            && p.margin_left == ps.margin_left
            && p.margin_right == ps.margin_right
            && p.indent == ps.indent
            && p.space_before == ps.space_before
            && p.space_after == ps.space_after
            && p.line_spacing_kind == ps.line_spacing_kind
            && p.line_spacing_value == ps.line_spacing_value
            && p.heading_kind == ps.heading_kind
            && p.heading_id == ps.heading_id
            && p.heading_level == ps.heading_level
            && p.page_break_before == ps.page_break_before
            && p.keep_with_next == ps.keep_with_next
            && p.keep_lines_together == ps.keep_lines_together
    }) {
        return existing.id;
    }
    doc_info.push_para_shape(ps)
}

/// Deduplicate or insert a `BorderFill` in `DocInfo`, returning its ID.
pub(crate) fn ensure_border_fill(doc_info: &mut DocInfo, mut bf: BorderFill) -> u16 {
    if let Some(existing) = doc_info.border_fills.iter().find(|b| {
        b.left == bf.left
            && b.right == bf.right
            && b.top == bf.top
            && b.bottom == bf.bottom
            && b.background_color == bf.background_color
    }) {
        return existing.id;
    }
    let id = doc_info
        .border_fills
        .iter()
        .map(|b| b.id)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    bf.id = id;
    doc_info.border_fills.push(bf);
    id
}

/// Append a binary payload to `DocInfo.bin_data` with a unique 1-based ID.
pub(crate) fn push_bin_data(
    doc_info: &mut DocInfo,
    name: String,
    ext: String,
    data: Vec<u8>,
) -> u16 {
    let next_id = doc_info
        .bin_data
        .iter()
        .map(|b| b.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    doc_info.bin_data.push(BinDataItem {
        id: next_id,
        name,
        ext,
        data,
    });
    next_id
}

/// Parse a CSS / XSL-FO / ODF length string (`"12pt"`, `"25.4mm"`, `"2.5cm"`, `"1in"`, `"96px"`)
/// into [`HwpUnit`].
pub(crate) fn parse_length_to_hwp(raw: &str) -> Option<HwpUnit> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Some(v) = s.strip_suffix("mm") {
        v.trim().parse::<f64>().ok().map(HwpUnit::from_mm)
    } else if let Some(v) = s.strip_suffix("cm") {
        v.trim()
            .parse::<f64>()
            .ok()
            .map(|cm| HwpUnit::from_mm(cm * 10.0))
    } else if let Some(v) = s.strip_suffix("in") {
        v.trim().parse::<f64>().ok().map(HwpUnit::from_inches)
    } else if let Some(v) = s.strip_suffix("pt") {
        v.trim().parse::<f64>().ok().map(HwpUnit::from_pt)
    } else if let Some(v) = s.strip_suffix("px") {
        v.trim().parse::<f64>().ok().map(HwpUnit::from_px)
    } else if let Some(v) = s.strip_suffix("pc") {
        v.trim()
            .parse::<f64>()
            .ok()
            .map(|pc| HwpUnit::from_pt(pc * 12.0))
    } else {
        s.parse::<f64>().ok().map(HwpUnit::from_pt)
    }
}

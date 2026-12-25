//! Advanced PDF 1.5–1.7 / PDF/A-3b / PAdES / Preflight Suite (Wave 17).
//!
//! Pure-Rust, 100% deterministic, WASM-safe professional PDF capabilities:
//! - [`annotations`]: Full PDF 1.7 annotation builder (`Text` sticky notes from HWP memos/comments,
//!   `Highlight`/`Underline`/`Squiggly`/`StrikeOut` with exact `/QuadPoints` from `TextSourceTable`,
//!   `FreeText` callouts, `Ink` freehand strokes, `Stamp` (`Confidential`/`Draft`/`Approved`),
//!   and `FileAttachment` annotations)
//! - [`hybrid_pdfa3`]: **PDF/A-3b Hybrid Archival Exporter** ([`export_pdfa3_hybrid`]) embedding the
//!   original `.hwpx`/`.hwp`/`.hml` source inside `/Names << /EmbeddedFiles >>` + `/AF`
//!   (`/AFRelationship /Source`, `/Subtype /application#2Fhaansofthwpx`, `/Params << /CheckSum /Size >>`)
//!   with PDF/A-3 XMP metadata and verbatim source extraction ([`extract_hybrid_source`])
//! - [`signature_prep`]: **PAdES Digital Signature Placeholder & `/ByteRange` Digest Engine**
//!   ([`prepare_pades_signature`], [`inject_cms_signature`], [`verify_byterange_integrity`])
//! - [`object_streams`]: **PDF 1.5 Compressed `/ObjStm` & `/XRef` Stream Writer**
//!   ([`compress_pdf_with_object_streams`], [`Pdf15ObjectStreamWriter`])
//! - [`preflight`]: Automated **PDF/A-1b / PDF/A-3b / PDF/UA-1 Preflight Compliance Checker**
//!   ([`preflight_pdf`])

pub mod annotations;
pub mod hybrid_pdfa3;
pub mod object_streams;
pub mod preflight;
pub mod signature_prep;

#[cfg(test)]
mod tests;

pub use annotations::{
    AnnotColor, AnnotationBuilder, AnnotationKind, DEFAULT_ANNOT_DATE, FileAttachmentIcon,
    FreeTextCallout, FreeTextIntent, PX_TO_PT, PdfAnnotation, StampName, TextMarkupKind,
    TextNoteIcon, annot_flags, bounding_rect_from_quads, bounding_rect_from_strokes,
    inject_annotations_into_pdf, rect_from_top_left_px, rect_from_top_left_scaled,
    selection_rect_to_quad_points, selection_rect_to_quad_points_scaled,
};
pub use hybrid_pdfa3::{
    AfRelationship, ExtractedEmbeddedFile, HybridAttachment, HybridSourceFormat, MIME_HML,
    MIME_HWP5, MIME_HWPX, PdfA3HybridOptions, export_pdfa3_hybrid, export_pdfa3_hybrid_from_pdf,
    extract_embedded_files, extract_hybrid_source,
};
pub use object_streams::{
    CompressedPdfOutput, ObjectStreamOptions, ObjectStreamStats, Pdf15ObjectStreamWriter,
    compress_pdf_with_object_streams,
};
pub use preflight::{
    PreflightFinding, PreflightProfile, PreflightReport, PreflightSeverity, PreflightSummary,
    STANDARD_14_FONTS, is_standard_14_font, preflight_pdf,
};
pub use signature_prep::{
    ByteRangeVerification, DEFAULT_CONTENTS_RESERVE_BYTES, MIN_CONTENTS_RESERVE_BYTES,
    MdpPermission, PadesSignatureOptions, PadesSubFilter, PreparedSignaturePdf,
    compute_byterange_sha256, inject_cms_signature, prepare_pades_signature,
    verify_byterange_integrity,
};

use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{PdfObjectWriter, serialize_pdf_obj};
use std::collections::HashSet;

/// Traverse `/Catalog -> /Pages -> /Kids` in page order and return every leaf `/Type /Page`
/// indirect object ID.
pub(crate) fn collect_page_object_ids(doc: &PdfDocument) -> Vec<u32> {
    let Some(pages_ref) = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("Pages"))
    else {
        return Vec::new();
    };
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    collect_page_ids_recursive(doc, pages_ref, &mut visited, &mut out);
    out
}

fn collect_page_ids_recursive(
    doc: &PdfDocument,
    node_ref: &PdfObj,
    visited: &mut HashSet<u32>,
    out: &mut Vec<u32>,
) {
    let ref_id = node_ref.as_ref().map(|(n, _)| n);
    if let Some(id) = ref_id
        && !visited.insert(id)
    {
        return;
    }
    let Some(dict) = doc.resolve(node_ref).and_then(PdfObj::as_dict) else {
        return;
    };
    let node_type = dict.get("Type").and_then(PdfObj::as_name);
    let has_kids = dict.contains_key("Kids");

    if node_type == Some("Pages") || (node_type != Some("Page") && has_kids) {
        if let Some(kids) = dict
            .get("Kids")
            .and_then(|k| doc.resolve(k))
            .and_then(PdfObj::as_array)
        {
            for kid in kids {
                collect_page_ids_recursive(doc, kid, visited, out);
            }
        }
    } else if let Some(id) = ref_id {
        out.push(id);
    }
}

/// Copy all non-XRef / non-ObjStm indirect objects from a parsed [`PdfDocument`] into a
/// fresh [`PdfObjectWriter`] preserving exact original object IDs.
pub(crate) fn populate_writer_from_doc(doc: &PdfDocument) -> PdfObjectWriter {
    let max_id = doc.objects.keys().copied().max().unwrap_or(0);
    let mut writer = PdfObjectWriter::with_capacity(max_id as usize + 16);
    for id in 1..=max_id {
        if let Some(obj) = doc.objects.get(&id) {
            if let PdfObj::Stream { dict, .. } = obj
                && matches!(
                    dict.get("Type").and_then(PdfObj::as_name),
                    Some("XRef" | "ObjStm")
                )
            {
                writer.set_free_slot(id);
            } else {
                writer.set_slot(id, serialize_pdf_obj(obj));
            }
        } else {
            writer.set_free_slot(id);
        }
    }
    writer
}

/// Convert an ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into a PDF Date string
/// (`D:YYYYMMDDHHMMSSZ`), falling back deterministically to `D:20260101000000Z`.
pub(crate) fn iso8601_to_pdf_date(iso: &str) -> String {
    if iso.starts_with("D:") {
        return iso.to_string();
    }
    let digits: String = iso.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 14 {
        format!("D:{}Z", &digits[..14])
    } else {
        "D:20260101000000Z".to_string()
    }
}

/// Locate the first occurrence of `needle` in `haystack`.
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Format raw bytes as lowercase hexadecimal.
pub(crate) fn bytes_to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

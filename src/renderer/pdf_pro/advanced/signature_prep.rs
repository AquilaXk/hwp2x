//! PAdES (ETSI EN 319 142-1) Digital Signature Placeholder, `/ByteRange` Digest Engine,
//! CMS DER Injection & Structural Integrity Verifier (ISO 32000-1 §12.8).
//!
//! Pure-Rust, 100% deterministic, WASM-safe implementation:
//! - [`prepare_pades_signature`]: inserts a `/Type /Sig` dictionary (`/Filter /Adobe.PPKLite`,
//!   `/SubFilter /ETSI.CAdES.detached`, space-padded `/ByteRange [0 a b c]`, zero-padded
//!   `/Contents <0000...>`) + `/Subtype /Widget /FT /Sig` field registered in `/AcroForm`
//!   (`/SigFlags 3`), patches exact `/ByteRange` byte offsets in-place without disturbing xref
//!   offsets, and computes the exact SHA-256 digest over the two signed byte slices.
//! - [`inject_cms_signature`]: hex-encodes an externally produced CMS/CAdES `SignedData` DER
//!   payload into the reserved `/Contents <...>` hex slot without altering a single byte inside
//!   the signed `/ByteRange` slices.
//! - [`verify_byterange_integrity`]: parses a prepared or signed PDF, verifies `/Filter`,
//!   `/SubFilter`, `/ByteRange` bounds, full-document coverage, hex framing of `/Contents`,
//!   and recomputes the exact SHA-256 digest.

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::crypto::sha256;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::fast_fmt::write_f2;
use crate::renderer::pdf_pro::advanced::{
    bytes_to_hex_lower, collect_page_object_ids, find_subslice, populate_writer_from_doc,
};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, pdf_text_string, serialize_pdf_obj,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Fixed-width `/ByteRange` placeholder patched in-place after PDF finalization so all xref
/// offsets remain byte-exact.
const BYTERANGE_PLACEHOLDER: &[u8] = b"/ByteRange [0 0000000000 0000000000 0000000000]";
const BYTERANGE_PREFIX: &[u8] = b"/ByteRange [";

/// Default reserved raw DER byte capacity for `/Contents <...>` (8 KiB DER = 16,384 hex chars).
pub const DEFAULT_CONTENTS_RESERVE_BYTES: usize = 8192;

/// Minimum reserved raw DER byte capacity for `/Contents <...>`.
pub const MIN_CONTENTS_RESERVE_BYTES: usize = 256;

/// PAdES / ISO 32000-1 signature `/SubFilter` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PadesSubFilter {
    /// PAdES B-B / B-T / B-LT / B-LTA detached CAdES signature (`/ETSI.CAdES.detached`).
    #[default]
    EtsiCadesDetached,
    /// Traditional PKCS#7 / CMS detached signature (`/adbe.pkcs7.detached`).
    AdbePkcs7Detached,
    /// PAdES document timestamp (`/ETSI.RFC3161`).
    EtsiRfc3161,
}

impl PadesSubFilter {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::EtsiCadesDetached => "ETSI.CAdES.detached",
            Self::AdbePkcs7Detached => "adbe.pkcs7.detached",
            Self::EtsiRfc3161 => "ETSI.RFC3161",
        }
    }
}

/// Optional DocMDP certification permission level (`/TransformParams << /P ... >>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MdpPermission {
    /// `/P 1`: No changes to the document are permitted.
    NoChanges = 1,
    /// `/P 2`: Permitted changes: filling in forms, instantiating page templates, and signing.
    FormFillAndSign = 2,
    /// `/P 3`: Permitted changes: same as 2 plus annotation creation, deletion, and modification.
    AnnotateFormFillAndSign = 3,
}

/// Configuration options for [`prepare_pades_signature`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PadesSignatureOptions {
    /// AcroForm signature field name (`/T`, default `"Signature1"`).
    pub field_name: String,
    /// Signer display name (`/Name`).
    pub signer_name: String,
    /// Signing reason (`/Reason`).
    pub reason: String,
    /// Signing geographic location (`/Location`).
    pub location: String,
    /// Optional signer contact information (`/ContactInfo`).
    pub contact_info: Option<String>,
    /// Deterministic PDF date string (`/M`, default `"D:20260101000000Z"`).
    pub signing_time: String,
    /// Signature sub-filter (default [`PadesSubFilter::EtsiCadesDetached`]).
    pub sub_filter: PadesSubFilter,
    /// 0-based page index for the signature widget annotation (default `0`).
    pub page_index: usize,
    /// Signature widget rectangle `[llx, lly, urx, ury]` in PDF points (`[0,0,0,0]` for invisible).
    pub rect: [f64; 4],
    /// Reserved raw DER byte size for `/Contents <...>` (default `8192` bytes = 16,384 hex chars).
    pub contents_reserve_bytes: usize,
    /// Optional DocMDP certification `/Reference` entry.
    pub certify_mdp: Option<MdpPermission>,
}

impl Default for PadesSignatureOptions {
    fn default() -> Self {
        Self {
            field_name: "Signature1".to_string(),
            signer_name: "hwp2x Signer".to_string(),
            reason: "Document integrity & archival approval".to_string(),
            location: "Seoul, KR".to_string(),
            contact_info: None,
            signing_time: "D:20260101000000Z".to_string(),
            sub_filter: PadesSubFilter::EtsiCadesDetached,
            page_index: 0,
            rect: [0.0, 0.0, 0.0, 0.0],
            contents_reserve_bytes: DEFAULT_CONTENTS_RESERVE_BYTES,
            certify_mdp: None,
        }
    }
}

/// Output of [`prepare_pades_signature`] ready for external HSM / KMS / CMS signing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedSignaturePdf {
    /// Complete valid PDF bytes with exact patched `/ByteRange` and zero-filled `/Contents <...>`.
    pub pdf_bytes: Vec<u8>,
    /// Exact `/ByteRange [off1, len1, off2, len2]` covering everything outside `/Contents <...>`.
    pub byte_range: [usize; 4],
    /// Byte offset of the opening `<` of `/Contents <...>`.
    pub contents_hex_offset: usize,
    /// Number of hex characters between `<` and `>` (`2 * reserved_der_bytes`).
    pub contents_hex_len: usize,
    /// Exact SHA-256 digest over `pdf_bytes[0..len1] || pdf_bytes[off2..off2 + len2]`.
    pub sha256_digest: [u8; 32],
    /// Lowercase 64-character hex encoding of `sha256_digest`.
    pub sha256_hex: String,
    /// Allocated indirect object ID of the `/Type /Sig` dictionary.
    pub sig_obj_id: u32,
    /// Allocated indirect object ID of the `/Subtype /Widget /FT /Sig` annotation.
    pub widget_obj_id: u32,
}

/// Result of [`verify_byterange_integrity`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRangeVerification {
    /// `true` iff `/ByteRange` bounds, whole-document coverage, `/Contents` hex framing, and
    /// `/Filter` + `/SubFilter` structural requirements all pass with zero issues.
    pub valid: bool,
    pub byte_range: [usize; 4],
    /// `true` iff `byte_range[0] == 0` and `byte_range[2] + byte_range[3] == pdf.len()`.
    pub covers_whole_document: bool,
    /// `true` iff `/Contents <...>` contains non-zero CMS bytes (i.e. signed, not placeholder).
    pub signature_present: bool,
    /// Total raw byte capacity of the `/Contents <...>` hex slot.
    pub contents_byte_len: usize,
    /// Byte length of the non-zero prefix (trailing `0x00` padding stripped).
    pub non_zero_cms_len: usize,
    /// Recomputed SHA-256 digest over the two `/ByteRange` slices.
    pub sha256_digest: [u8; 32],
    /// Lowercase 64-character hex encoding of `sha256_digest`.
    pub sha256_hex: String,
    pub filter: Option<String>,
    pub sub_filter: Option<String>,
    pub signer_name: Option<String>,
    pub reason: Option<String>,
    pub issues: Vec<String>,
}

/// Insert a properly padded PAdES `/Sig` dictionary and `/AcroForm` signature widget into
/// `pdf_bytes`, patch exact `/ByteRange [0 a b c]` offsets in-place, and compute the exact
/// SHA-256 digest over the two signed byte slices.
pub fn prepare_pades_signature(
    pdf_bytes: &[u8],
    opts: &PadesSignatureOptions,
) -> Result<PreparedSignaturePdf> {
    let mut doc = PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard())?;
    let root_ref = doc
        .trailer
        .get("Root")
        .and_then(PdfObj::as_ref)
        .ok_or_else(|| Hwp2xError::InvalidFormat("PDF missing /Root catalog".to_string()))?;
    let info_ref = doc.trailer.get("Info").and_then(PdfObj::as_ref);
    let page_ids = collect_page_object_ids(&doc);
    if page_ids.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "PDF contains no /Page objects for signature widget".to_string(),
        ));
    }
    let page_idx = opts.page_index.min(page_ids.len() - 1);
    let target_page_id = page_ids[page_idx];

    let mut writer = populate_writer_from_doc(&doc);

    let reserve_bytes = opts.contents_reserve_bytes.max(MIN_CONTENTS_RESERVE_BYTES);
    let hex_len = reserve_bytes * 2;

    // 1. Build `/Type /Sig` dictionary with fixed-width `/ByteRange` placeholder and zero-padded `/Contents`
    let placeholder_str = std::str::from_utf8(BYTERANGE_PLACEHOLDER).unwrap_or("");
    let mut sig_body = String::with_capacity(512 + hex_len);
    let _ = write!(
        sig_body,
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /{} {placeholder_str} /Contents <",
        opts.sub_filter.as_pdf_name()
    );
    for _ in 0..hex_len {
        sig_body.push('0');
    }
    sig_body.push_str("> ");
    if !opts.signer_name.is_empty() {
        let _ = write!(sig_body, "/Name {} ", pdf_text_string(&opts.signer_name));
    }
    if !opts.signing_time.is_empty() {
        let _ = write!(sig_body, "/M {} ", pdf_escape_literal(&opts.signing_time));
    }
    if !opts.reason.is_empty() {
        let _ = write!(sig_body, "/Reason {} ", pdf_text_string(&opts.reason));
    }
    if !opts.location.is_empty() {
        let _ = write!(sig_body, "/Location {} ", pdf_text_string(&opts.location));
    }
    if let Some(contact) = &opts.contact_info
        && !contact.is_empty()
    {
        let _ = write!(sig_body, "/ContactInfo {} ", pdf_text_string(contact));
    }
    if let Some(mdp) = opts.certify_mdp {
        let p_val = mdp as u8;
        let _ = write!(
            sig_body,
            "/Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P {p_val} /V /1.2 >> /Data {} 0 R >>] ",
            root_ref.0
        );
    }
    sig_body.push_str(">>");
    let sig_obj_id = writer.alloc(sig_body.into_bytes());

    // 2. Build optional visible appearance stream for non-zero signature widget rectangle
    let [x0, y0, x1, y1] = [
        opts.rect[0].min(opts.rect[2]),
        opts.rect[1].min(opts.rect[3]),
        opts.rect[0].max(opts.rect[2]),
        opts.rect[1].max(opts.rect[3]),
    ];
    let is_visible = (x1 - x0) >= 10.0 && (y1 - y0) >= 10.0;
    let ap_id = if is_visible {
        let font_id = writer.alloc(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );
        Some(emit_signature_appearance(
            &mut writer,
            [x0, y0, x1, y1],
            &opts.signer_name,
            &opts.reason,
            &opts.signing_time,
            font_id,
        ))
    } else {
        None
    };

    // 3. Build `/Subtype /Widget /FT /Sig` annotation linked to `/V <sig_obj_id> 0 R`
    let field_name = if opts.field_name.is_empty() {
        "Signature1"
    } else {
        opts.field_name.as_str()
    };
    let mut widget = String::with_capacity(256);
    let _ = write!(
        widget,
        "<< /Type /Annot /Subtype /Widget /FT /Sig /T {} /V {sig_obj_id} 0 R /P {target_page_id} 0 R /F 132 /Rect [",
        pdf_text_string(field_name)
    );
    write_f2(&mut widget, x0);
    widget.push(' ');
    write_f2(&mut widget, y0);
    widget.push(' ');
    write_f2(&mut widget, x1);
    widget.push(' ');
    write_f2(&mut widget, y1);
    widget.push(']');
    if let Some(aid) = ap_id {
        let _ = write!(widget, " /AP << /N {aid} 0 R >>");
    }
    widget.push_str(" >>");
    let widget_obj_id = writer.alloc(widget.into_bytes());

    // 4. Attach widget to target page's `/Annots` array
    let mut existing_annots: Vec<PdfObj> = doc
        .objects
        .get(&target_page_id)
        .and_then(PdfObj::as_dict)
        .and_then(|d| d.get("Annots"))
        .and_then(|a| doc.resolve(a))
        .and_then(PdfObj::as_array)
        .map(ToOwned::to_owned)
        .unwrap_or_default();
    existing_annots.push(PdfObj::Ref(widget_obj_id, 0));
    if let Some(PdfObj::Dict(page_dict)) = doc.objects.get_mut(&target_page_id) {
        page_dict.insert("Annots".to_string(), PdfObj::Array(existing_annots));
        writer.set_slot(
            target_page_id,
            serialize_pdf_obj(&PdfObj::Dict(page_dict.clone())),
        );
    }

    // 5. Register signature field in `/Catalog -> /AcroForm` with `/SigFlags 3` (SignaturesExist | AppendOnly)
    let mut existing_fields: Vec<PdfObj> = doc
        .objects
        .get(&root_ref.0)
        .and_then(PdfObj::as_dict)
        .and_then(|c| c.get("AcroForm"))
        .and_then(|af| doc.resolve(af))
        .and_then(PdfObj::as_dict)
        .and_then(|af| af.get("Fields"))
        .and_then(|f| doc.resolve(f))
        .and_then(PdfObj::as_array)
        .map(|a| a.to_vec())
        .unwrap_or_default();
    existing_fields.push(PdfObj::Ref(widget_obj_id, 0));

    let mut acroform_dict = doc
        .objects
        .get(&root_ref.0)
        .and_then(PdfObj::as_dict)
        .and_then(|c| c.get("AcroForm"))
        .and_then(|af| doc.resolve(af))
        .and_then(PdfObj::as_dict)
        .cloned()
        .unwrap_or_default();
    acroform_dict.insert("Fields".to_string(), PdfObj::Array(existing_fields));
    acroform_dict.insert("SigFlags".to_string(), PdfObj::Int(3));
    let acroform_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(acroform_dict)));

    if let Some(PdfObj::Dict(catalog)) = doc.objects.get_mut(&root_ref.0) {
        catalog.insert("AcroForm".to_string(), PdfObj::Ref(acroform_id, 0));
        if opts.certify_mdp.is_some() {
            let mut perms = BTreeMap::new();
            perms.insert("DocMDP".to_string(), PdfObj::Ref(sig_obj_id, 0));
            catalog.insert("Perms".to_string(), PdfObj::Dict(perms));
        }
        writer.set_slot(
            root_ref.0,
            serialize_pdf_obj(&PdfObj::Dict(catalog.clone())),
        );
    }

    // 6. Finalize PDF bytes
    let mut extra_trailer = BTreeMap::new();
    if let Some((iid, igen)) = info_ref {
        extra_trailer.insert("Info".to_string(), format!("{iid} {igen} R"));
    }
    let mut pdf = writer.finish("1.7", root_ref.0, None, &extra_trailer, true);

    // 7. Locate exact `/ByteRange` placeholder and `/Contents <...>` offsets
    let br_pos = find_subslice(&pdf, BYTERANGE_PLACEHOLDER).ok_or_else(|| {
        Hwp2xError::InvalidFormat("Internal error: missing /ByteRange placeholder".to_string())
    })?;
    let search_after = br_pos + BYTERANGE_PLACEHOLDER.len();
    let rel_contents = find_subslice(&pdf[search_after..], b"/Contents <").ok_or_else(|| {
        Hwp2xError::InvalidFormat("Internal error: missing /Contents placeholder".to_string())
    })?;
    let lt_pos = search_after + rel_contents + b"/Contents ".len();
    let gt_pos = lt_pos + 1 + hex_len;
    if pdf.get(lt_pos) != Some(&b'<') || pdf.get(gt_pos) != Some(&b'>') {
        return Err(Hwp2xError::InvalidFormat(
            "Internal error: /Contents hex framing mismatch".to_string(),
        ));
    }

    let off1 = 0usize;
    let len1 = lt_pos;
    let off2 = gt_pos + 1;
    let len2 = pdf.len().saturating_sub(off2);
    let byte_range = [off1, len1, off2, len2];

    // 8. Patch `/ByteRange [0 a b c   ]` in-place preserving exact byte length
    let inner_cap = BYTERANGE_PLACEHOLDER.len() - BYTERANGE_PREFIX.len() - 1;
    let inner = format!("{off1} {len1} {off2} {len2}");
    if inner.len() > inner_cap {
        return Err(Hwp2xError::InvalidFormat(format!(
            "PDF too large for fixed /ByteRange slot ({inner})"
        )));
    }
    let mut patched = Vec::with_capacity(BYTERANGE_PLACEHOLDER.len());
    patched.extend_from_slice(BYTERANGE_PREFIX);
    patched.extend_from_slice(inner.as_bytes());
    patched.resize(BYTERANGE_PLACEHOLDER.len() - 1, b' ');
    patched.push(b']');
    pdf[br_pos..br_pos + BYTERANGE_PLACEHOLDER.len()].copy_from_slice(&patched);

    // 9. Compute exact SHA-256 digest over `pdf[0..len1] || pdf[off2..off2 + len2]`
    let sha256_digest = compute_byterange_sha256(&pdf, byte_range)?;
    let sha256_hex = bytes_to_hex_lower(&sha256_digest);

    Ok(PreparedSignaturePdf {
        pdf_bytes: pdf,
        byte_range,
        contents_hex_offset: lt_pos,
        contents_hex_len: hex_len,
        sha256_digest,
        sha256_hex,
        sig_obj_id,
        widget_obj_id,
    })
}

/// Inject an externally generated CMS / CAdES DER signature (`cms_der`) into the reserved
/// `/Contents <...>` hex slot of a PDF prepared by [`prepare_pades_signature`].
///
/// Never modifies a single byte outside the `<...>` hex payload, guaranteeing that the
/// `/ByteRange` offsets and SHA-256 digest remain bit-for-bit identical.
pub fn inject_cms_signature(prepared_pdf: &[u8], cms_der: &[u8]) -> Result<Vec<u8>> {
    if cms_der.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "CMS DER signature payload must not be empty".to_string(),
        ));
    }

    let info = verify_byterange_integrity(prepared_pdf)?;
    if !info.valid {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Prepared PDF failed /ByteRange integrity check: {}",
            info.issues.join("; ")
        )));
    }

    let [_off1, len1, off2, _len2] = info.byte_range;
    let hex_start = len1 + 1;
    let hex_end = off2 - 1;
    let hex_cap = hex_end.saturating_sub(hex_start);
    let required_hex = cms_der.len() * 2;
    if required_hex > hex_cap {
        return Err(Hwp2xError::InvalidFormat(format!(
            "CMS DER signature ({} bytes = {required_hex} hex chars) exceeds reserved /Contents capacity ({} bytes = {hex_cap} hex chars)",
            cms_der.len(),
            hex_cap / 2
        )));
    }

    const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let mut signed = prepared_pdf.to_vec();
    let slot = &mut signed[hex_start..hex_end];
    for (idx, &byte) in cms_der.iter().enumerate() {
        slot[idx * 2] = HEX_UPPER[(byte >> 4) as usize];
        slot[idx * 2 + 1] = HEX_UPPER[(byte & 0x0F) as usize];
    }
    for pad in &mut slot[required_hex..] {
        *pad = b'0';
    }
    Ok(signed)
}

/// Verify structural `/ByteRange` integrity, full-document coverage, `/Contents` hex framing,
/// and recompute the exact SHA-256 digest over the signed byte slices of a prepared or signed PDF.
pub fn verify_byterange_integrity(pdf: &[u8]) -> Result<ByteRangeVerification> {
    let doc = PdfDocument::parse(pdf, &PdfResourceProfile::standard())?;
    let sig_dict = find_signature_dict(&doc).ok_or_else(|| {
        Hwp2xError::InvalidFormat("PDF contains no /Type /Sig signature dictionary".to_string())
    })?;

    let filter = sig_dict
        .get("Filter")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .map(str::to_string);
    let sub_filter = sig_dict
        .get("SubFilter")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .map(str::to_string);
    let signer_name = sig_dict
        .get("Name")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_bytes)
        .map(decode_pdf_text_string);
    let reason = sig_dict
        .get("Reason")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_bytes)
        .map(decode_pdf_text_string);

    let mut issues = Vec::new();
    if filter.is_none() {
        issues.push("Signature dictionary missing /Filter".to_string());
    }
    if sub_filter.is_none() {
        issues.push("Signature dictionary missing /SubFilter".to_string());
    }

    let br_arr = sig_dict
        .get("ByteRange")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .ok_or_else(|| {
            Hwp2xError::InvalidFormat("Signature dictionary missing /ByteRange array".to_string())
        })?;
    if br_arr.len() != 4 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Signature /ByteRange must have exactly 4 entries, got {}",
            br_arr.len()
        )));
    }

    let mut byte_range = [0usize; 4];
    for (i, item) in br_arr.iter().enumerate() {
        let v = doc.resolve(item).and_then(PdfObj::as_i64).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!("/ByteRange[{i}] is not an integer"))
        })?;
        if v < 0 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "/ByteRange[{i}] is negative ({v})"
            )));
        }
        byte_range[i] = v as usize;
    }

    let [off1, len1, off2, len2] = byte_range;
    if off1 != 0 {
        issues.push(format!("/ByteRange[0] must be 0, got {off1}"));
    }
    let end1 = off1.saturating_add(len1);
    let end2 = off2.saturating_add(len2);
    if end1 >= off2 {
        issues.push(format!(
            "/ByteRange slices overlap or touch ({end1} >= {off2})"
        ));
    }
    if end2 > pdf.len() {
        issues.push(format!(
            "/ByteRange extends past EOF ({end2} > {})",
            pdf.len()
        ));
    }
    let covers_whole_document = off1 == 0 && end2 == pdf.len();
    if !covers_whole_document && end2 <= pdf.len() {
        issues.push(format!(
            "/ByteRange does not cover entire PDF ({end2} != {} bytes)",
            pdf.len()
        ));
    }

    let mut contents_byte_len = 0usize;
    let mut non_zero_cms_len = 0usize;
    let mut signature_present = false;

    if end1 < off2 && off2 <= pdf.len() {
        let gap = &pdf[end1..off2];
        if gap.len() < 2 || gap.first() != Some(&b'<') || gap.last() != Some(&b'>') {
            issues.push(
                "Gap between /ByteRange slices is not framed as a PDF hex string <...>".to_string(),
            );
        } else {
            let hex_body = &gap[1..gap.len() - 1];
            let mut decoded = Vec::with_capacity(hex_body.len() / 2);
            let mut hi: Option<u8> = None;
            let mut bad_hex = false;
            for &b in hex_body {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    continue;
                }
                let Some(nib) = hex_val(b) else {
                    bad_hex = true;
                    break;
                };
                if let Some(h) = hi.take() {
                    decoded.push((h << 4) | nib);
                } else {
                    hi = Some(nib);
                }
            }
            if bad_hex || hi.is_some() {
                issues.push(
                    "Invalid or odd-length hexadecimal data inside /Contents <...>".to_string(),
                );
            } else {
                contents_byte_len = decoded.len();
                non_zero_cms_len = decoded
                    .iter()
                    .rposition(|&b| b != 0)
                    .map_or(0, |last| last + 1);
                signature_present = non_zero_cms_len > 0;
            }
        }
    }

    let sha256_digest = if end1 <= pdf.len() && end2 <= pdf.len() && end1 <= off2 {
        compute_byterange_sha256(pdf, byte_range)?
    } else {
        [0u8; 32]
    };
    let sha256_hex = bytes_to_hex_lower(&sha256_digest);

    Ok(ByteRangeVerification {
        valid: issues.is_empty(),
        byte_range,
        covers_whole_document,
        signature_present,
        contents_byte_len,
        non_zero_cms_len,
        sha256_digest,
        sha256_hex,
        filter,
        sub_filter,
        signer_name,
        reason,
        issues,
    })
}

/// Compute exact SHA-256 over the concatenation of the two `/ByteRange` slices
/// `pdf[off1..off1 + len1] || pdf[off2..off2 + len2]`.
pub fn compute_byterange_sha256(pdf: &[u8], byte_range: [usize; 4]) -> Result<[u8; 32]> {
    let [off1, len1, off2, len2] = byte_range;
    let end1 = off1
        .checked_add(len1)
        .ok_or_else(|| Hwp2xError::InvalidFormat("/ByteRange first slice overflow".to_string()))?;
    let end2 = off2
        .checked_add(len2)
        .ok_or_else(|| Hwp2xError::InvalidFormat("/ByteRange second slice overflow".to_string()))?;
    if end1 > pdf.len() || end2 > pdf.len() || end1 > off2 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid /ByteRange [{off1} {len1} {off2} {len2}] for PDF of length {}",
            pdf.len()
        )));
    }
    let mut combined = Vec::with_capacity(len1 + len2);
    combined.extend_from_slice(&pdf[off1..end1]);
    combined.extend_from_slice(&pdf[off2..end2]);
    Ok(sha256(&combined))
}

fn find_signature_dict(doc: &PdfDocument) -> Option<&BTreeMap<String, PdfObj>> {
    // Prefer signature referenced by `/Catalog -> /AcroForm -> /Fields -> /V`
    if let Some(fields) = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("AcroForm"))
        .and_then(|af| doc.resolve(af))
        .and_then(PdfObj::as_dict)
        .and_then(|af| af.get("Fields"))
        .and_then(|f| doc.resolve(f))
        .and_then(PdfObj::as_array)
    {
        for field in fields {
            if let Some(sig) = doc
                .resolve(field)
                .and_then(PdfObj::as_dict)
                .and_then(|fd| fd.get("V"))
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_dict)
                && sig.get("Type").and_then(PdfObj::as_name) == Some("Sig")
            {
                return Some(sig);
            }
        }
    }

    // Fallback: any `/Type /Sig` object in the document
    doc.objects.values().find_map(|obj| {
        let d = obj.as_dict()?;
        (d.get("Type").and_then(PdfObj::as_name) == Some("Sig")).then_some(d)
    })
}

fn emit_signature_appearance(
    writer: &mut PdfObjectWriter,
    rect: [f64; 4],
    signer: &str,
    reason: &str,
    signing_time: &str,
    font_id: u32,
) -> u32 {
    let w = (rect[2] - rect[0]).max(40.0);
    let h = (rect[3] - rect[1]).max(24.0);
    let line1 = format!("Digitally signed by {}", sanitize_ascii(signer));
    let line2 = if reason.is_empty() {
        format!("Date: {}", sanitize_ascii(signing_time))
    } else {
        format!("Reason: {}", sanitize_ascii(reason))
    };

    let mut s = String::with_capacity(256);
    s.push_str("q 0.96 0.98 1.00 rg 0.14 0.35 0.68 RG 1.00 w 0.50 0.50 ");
    write_f2(&mut s, (w - 1.0).max(2.0));
    s.push(' ');
    write_f2(&mut s, (h - 1.0).max(2.0));
    s.push_str(" re B BT 0.10 0.22 0.45 rg /F1 8.50 Tf 6.00 ");
    write_f2(&mut s, (h - 14.0).max(12.0));
    s.push_str(" Td ");
    s.push_str(&pdf_escape_literal(&line1));
    s.push_str(" Tj 0 -11.00 Td ");
    s.push_str(&pdf_escape_literal(&line2));
    s.push_str(" Tj ET Q");

    let mut dict = String::with_capacity(192);
    dict.push_str("<< /Type /XObject /Subtype /Form /BBox [0 0 ");
    write_f2(&mut dict, w);
    dict.push(' ');
    write_f2(&mut dict, h);
    let _ = write!(
        dict,
        "] /Resources << /Font << /F1 {font_id} 0 R >> >> /Length {} >>",
        s.len()
    );
    writer.alloc(build_stream_object(&dict, s.as_bytes()))
}

fn sanitize_ascii(s: &str) -> String {
    s.chars()
        .map(|c| {
            if (0x20..=0x7E).contains(&(c as u32)) {
                c
            } else {
                '?'
            }
        })
        .collect()
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

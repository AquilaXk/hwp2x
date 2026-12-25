//! PDF/A-1b, PDF/UA-1 tagged accessibility, AcroForm, PDF R4/R6 encryption & imposition (Wave 14).
//!
//! Pure-Rust, 100% deterministic, WASM-safe professional PDF standards & prepress suite:
//! - [`pdfa_ua`]: PDF/A-1b (ISO 19005-1) & PDF/UA-1 (ISO 14289-1) XMP metadata, IEC 61966-2.1
//!   sRGB ICC v2 profile + `/OutputIntents`, full `/StructTreeRoot` / `/ParentTree` / `/RoleMap`
//!   / `/StructElem` + `BDC`/`EMC` marked-content builder, and [`export_tagged_pdf`]
//! - [`acroform`]: Interactive PDF `/AcroForm` exporter converting all 7 Hancom `FormObject`
//!   controls (`Button`, `CheckBox`, `RadioButton`, `ComboBox`, `ListBox`, `Edit`, `ScrollBar`)
//!   into `/FT /Btn`/`/Tx`/`/Ch` widgets with deterministic `/AP << /N ... >>` appearance streams
//! - [`security`]: Clean-room ISO 32000-1 R4 (AES-128-CBC) & ISO 32000-2 R6 (AES-256-CBC,
//!   Algorithm 2.A/2.B) Standard Security encryptor with [`PdfPermissions`]
//! - [`imposition`]: N-Up (`2-up`/`4-up`/`6-up`/`9-up`), Saddle-Stitch Booklet signature
//!   imposition with blank padding to multiples of 4, `/MediaBox`/`/BleedBox`/`/TrimBox`/`/CropBox`,
//!   and prepress crop/bleed/registration marks + CMYK color calibration bars
//! - [`cmyk`]: ICC-style RGB → CMYK Under-Color Removal (UCR) / Gray Component Replacement (GCR)
//!   with Total Area Coverage (TAC) enforcement and PDF `k`/`K` DeviceCMYK emitter

pub mod acroform;
pub mod advanced;
pub mod cmyk;
pub mod engine;
pub mod imposition;
pub mod interactive;
pub mod pdfa_ua;
pub mod print_pro;
pub mod security;

#[cfg(test)]
mod tests;

pub use acroform::{
    AcroFieldType, AcroFormFieldSpec, AcroFormOptions, AcroFormPlacement, AppearanceNormal,
    FF_COMBO, FF_EDIT, FF_MULTI_SELECT, FF_MULTILINE, FF_NO_TOGGLE_TO_OFF, FF_PASSWORD,
    FF_PUSHBUTTON, FF_RADIO, FF_READ_ONLY, FF_REQUIRED, build_acroform_field_spec,
    export_acroform_pdf, export_forms_to_acroform_pdf, export_lossless_acroform_pdf,
};
pub use cmyk::{
    BlackGenerationMode, CmykColor, CmykProfile, convert_pdf_to_cmyk,
    convert_rgb_content_stream_to_cmyk, write_pdf_cmyk_fill, write_pdf_cmyk_stroke,
    write_pdf_rgb_as_cmyk_fill, write_pdf_rgb_as_cmyk_stroke,
};
pub use imposition::{
    BookletSheet, ImpositionMode, ImpositionOptions, ImpositionResult, NUpLayout, PageBoxes,
    PrintMarksOptions, ReadingOrder, compute_booklet_sheets, compute_nup_sheets,
    emit_print_marks_stream, impose_paint_document_to_pdf, impose_pdf_bytes,
};
pub use pdfa_ua::{
    StructAttributes, StructNodeId, StructRole, StructTreeBuilder, StructTreeEmission,
    TableHeaderScope, TaggedPdfOptions, XmpMetadata, build_srgb_icc_v2_profile, build_xmp_packet,
    emit_srgb_output_intent, export_tagged_pdf,
};
pub use security::{
    PdfEncryptionOptions, PdfEncryptionRevision, PdfEncryptor, PdfPermissions, encrypt_pdf_bytes,
};

use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::PdfObj;
use flate2::{Compression, write::ZlibEncoder};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;

/// Deterministic 1-based indirect object container & classic PDF xref/trailer writer.
#[derive(Debug, Default)]
pub struct PdfObjectWriter {
    /// `Some(bytes)` for active in-use objects, `None` for free/unallocated slots.
    slots: Vec<Option<Vec<u8>>>,
}

impl PdfObjectWriter {
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
        }
    }

    /// Reserve the next 1-based object ID with an empty placeholder body.
    pub fn reserve(&mut self) -> u32 {
        self.slots.push(Some(Vec::new()));
        self.slots.len() as u32
    }

    /// Allocate a new 1-based indirect object with `body`.
    pub fn alloc(&mut self, body: Vec<u8>) -> u32 {
        self.slots.push(Some(body));
        self.slots.len() as u32
    }

    /// Overwrite the body of an existing reserved 1-based object ID.
    pub fn set(&mut self, id: u32, body: Vec<u8>) {
        if let Some(slot) = self.slots.get_mut((id as usize).saturating_sub(1)) {
            *slot = Some(body);
        }
    }

    /// Set or extend up to a specific 1-based object ID slot.
    pub fn set_slot(&mut self, id: u32, body: Vec<u8>) {
        if id == 0 {
            return;
        }
        let idx = (id - 1) as usize;
        if self.slots.len() <= idx {
            self.slots.resize(idx + 1, None);
        }
        self.slots[idx] = Some(body);
    }

    /// Ensure slot `id` exists and is marked free (`None`).
    pub fn set_free_slot(&mut self, id: u32) {
        if id == 0 {
            return;
        }
        let idx = (id - 1) as usize;
        if self.slots.len() <= idx {
            self.slots.resize(idx + 1, None);
        }
        self.slots[idx] = None;
    }

    /// Serialize the complete PDF byte stream with binary header comment, indirect objects,
    /// classic 20-byte-per-entry `xref` table, trailer (`/Size`, `/Root`, optional `/ID`,
    /// extra trailer entries), `startxref`, and `%%EOF`.
    pub fn finish(
        &self,
        version: &str,
        root_id: u32,
        explicit_file_id: Option<[u8; 16]>,
        extra_trailer: &BTreeMap<String, String>,
        include_file_id: bool,
    ) -> Vec<u8> {
        let body_bytes: usize = self
            .slots
            .iter()
            .filter_map(|s| s.as_ref().map(Vec::len))
            .sum();
        let mut pdf = Vec::with_capacity(body_bytes + 512 + self.slots.len() * 40);
        // Header + 4 high-bit binary comment bytes (mandatory for PDF/A-1b §6.1.2)
        let _ = writeln!(pdf, "%PDF-{version}");
        pdf.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");

        let mut offsets: Vec<Option<usize>> = Vec::with_capacity(self.slots.len() + 1);
        offsets.push(None);

        let mut hdr = String::with_capacity(32);
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(body) = slot {
                offsets.push(Some(pdf.len()));
                hdr.clear();
                let _ = writeln!(hdr, "{} 0 obj", idx + 1);
                pdf.extend_from_slice(hdr.as_bytes());
                pdf.extend_from_slice(body);
                pdf.extend_from_slice(b"\nendobj\n");
            } else {
                offsets.push(None);
            }
        }

        let file_id = if include_file_id {
            Some(explicit_file_id.unwrap_or_else(|| md5(&pdf)))
        } else {
            explicit_file_id
        };

        let xref_pos = pdf.len();
        let _ = writeln!(pdf, "xref\n0 {}", offsets.len());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets.iter().skip(1) {
            hdr.clear();
            if let Some(pos) = off {
                let _ = writeln!(hdr, "{pos:010} 00000 n ");
            } else {
                hdr.push_str("0000000000 65535 f \n");
            }
            pdf.extend_from_slice(hdr.as_bytes());
        }

        let mut trailer = format!("trailer\n<< /Size {} /Root {root_id} 0 R", offsets.len());
        for (k, v) in extra_trailer {
            let _ = write!(trailer, " /{k} {v}");
        }
        if let Some(fid) = file_id {
            let hex = pdf_hex_string(&fid);
            let _ = write!(trailer, " /ID [{hex} {hex}]");
        }
        let _ = writeln!(trailer, " >>\nstartxref\n{xref_pos}\n%%EOF");
        pdf.extend_from_slice(trailer.as_bytes());
        pdf
    }
}

/// Build a PDF stream indirect object body: `<dict_header>\nstream\n<data>\nendstream`.
pub fn build_stream_object(dict_header: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(dict_header.len() + data.len() + 24);
    out.extend_from_slice(dict_header.as_bytes());
    out.extend_from_slice(b"\nstream\n");
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

/// Deterministic zlib (FlateDecode) compression helper.
pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(
        Vec::with_capacity(data.len() / 2 + 32),
        Compression::default(),
    );
    let _ = enc.write_all(data);
    enc.finish().unwrap_or_else(|_| data.to_vec())
}

/// Escape an ASCII string as a PDF literal string `(...)`.
pub fn pdf_escape_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('(');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            _ => out.push('?'),
        }
    }
    out.push(')');
    out
}

/// Encode a text string per ISO 32000-1 §7.9.2.2: PDFDocEncoding literal `(...)` if pure
/// printable ASCII, or UTF-16BE hex string `<FEFF...>` for Unicode / Korean / CJK text.
pub fn pdf_text_string(s: &str) -> String {
    if s.chars().all(|c| (0x20..=0x7E).contains(&(c as u32))) {
        return pdf_escape_literal(s);
    }
    let mut out = String::with_capacity(s.len() * 4 + 8);
    out.push_str("<FEFF");
    for unit in s.encode_utf16() {
        let _ = write!(out, "{unit:04X}");
    }
    out.push('>');
    out
}

/// Format raw bytes as an uppercase PDF hex string `<AABB...>`.
pub fn pdf_hex_string(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2 + 2);
    out.push('<');
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out.push('>');
    out
}

/// Escape a PDF Name token (without the leading `/`) using `#XX` hex escapes per ISO 32000-1 §7.3.5.
pub fn pdf_escape_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for &b in name.as_bytes() {
        if (0x21..=0x7E).contains(&b)
            && !matches!(
                b,
                b'#' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
            )
        {
            out.push(b as char);
        } else {
            let _ = write!(out, "#{b:02X}");
        }
    }
    out
}

/// Serialize a parsed [`PdfObj`] back into valid, canonical PDF byte syntax (lossless for binary
/// strings and encrypted streams).
pub fn serialize_pdf_obj(obj: &PdfObj) -> Vec<u8> {
    let mut out = Vec::with_capacity(128);
    write_pdf_obj_bytes(&mut out, obj);
    out
}

fn write_pdf_obj_bytes(out: &mut Vec<u8>, obj: &PdfObj) {
    match obj {
        PdfObj::Null => out.extend_from_slice(b"null"),
        PdfObj::Bool(true) => out.extend_from_slice(b"true"),
        PdfObj::Bool(false) => out.extend_from_slice(b"false"),
        PdfObj::Int(v) => {
            let _ = write!(out, "{v}");
        }
        PdfObj::Real(v) => {
            if !v.is_finite() {
                out.extend_from_slice(b"0");
            } else {
                let s = format!("{v:.6}");
                let trimmed = s.trim_end_matches('0').trim_end_matches('.');
                if trimmed.is_empty() || trimmed == "-0" {
                    out.extend_from_slice(b"0");
                } else {
                    out.extend_from_slice(trimmed.as_bytes());
                }
            }
        }
        PdfObj::Name(name) => {
            out.push(b'/');
            out.extend_from_slice(pdf_escape_name(name).as_bytes());
        }
        PdfObj::String(bytes) => {
            // Hex strings preserve arbitrary binary/encrypted bytes with zero ambiguity.
            out.extend_from_slice(pdf_hex_string(bytes).as_bytes());
        }
        PdfObj::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b' ');
                }
                write_pdf_obj_bytes(out, item);
            }
            out.push(b']');
        }
        PdfObj::Dict(map) => {
            out.extend_from_slice(b"<<");
            for (k, v) in map {
                out.push(b' ');
                out.push(b'/');
                out.extend_from_slice(pdf_escape_name(k).as_bytes());
                out.push(b' ');
                write_pdf_obj_bytes(out, v);
            }
            out.extend_from_slice(b" >>");
        }
        PdfObj::Stream { dict, data } => {
            out.extend_from_slice(b"<<");
            for (k, v) in dict {
                out.push(b' ');
                out.push(b'/');
                out.extend_from_slice(pdf_escape_name(k).as_bytes());
                out.push(b' ');
                if k == "Length" {
                    let _ = write!(out, "{}", data.len());
                } else {
                    write_pdf_obj_bytes(out, v);
                }
            }
            if !dict.contains_key("Length") {
                let _ = write!(out, " /Length {}", data.len());
            }
            out.extend_from_slice(b" >>\nstream\n");
            out.extend_from_slice(data);
            out.extend_from_slice(b"\nendstream");
        }
        PdfObj::Ref(n, g) => {
            let _ = write!(out, "{n} {g} R");
        }
    }
}

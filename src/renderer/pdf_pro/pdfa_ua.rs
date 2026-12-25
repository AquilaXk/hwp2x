//! PDF/A-1b (ISO 19005-1) & PDF/UA-1 (ISO 14289-1) Tagged Accessibility Engine.
//!
//! Pure-Rust, deterministic, WASM-safe implementation providing:
//! - Deterministic XMP Metadata Packet builder (`<?xpacket?>`, `dc:title`/`creator`/`description`,
//!   `pdf:Producer="hwp2x"`, `pdfaid:part=1`, `pdfaid:conformance=B`, `pdfuaid:part=1`, plus
//!   `pdfaExtension` schema for PDF/A + PDF/UA dual conformance)
//! - Minimal valid IEC 61966-2.1 sRGB ICC v2.1.0 profile generator + `/OutputIntents` (`/S /GTS_PDFA1`)
//! - Full Logical Structure Tree builder ([`StructTreeBuilder`]): `/StructTreeRoot`, `/ParentTree`
//!   number tree, `/RoleMap`, `/StructElem` hierarchy (`/Document`, `/H1`..`/H6`, `/P`, `/Table`,
//!   `/TR`, `/TH`, `/TD` with `RowSpan`/`ColSpan` `/A` attributes, `/Figure` with `/Alt`,
//!   `/L`/`/LI`/`/Lbl`/`/LBody`, `/Note`, `/Link`, `/Formula`), and Marked Content
//!   (`/<Tag> << /MCID N >> BDC ... EMC`) streams
//! - Full document exporter [`export_tagged_pdf`]

use crate::error::Result;
use crate::model::{Document, FieldKind, HeadingKind, InlineControl, Paragraph, Table, TableCell};
use crate::pdf_import::crypto::{md5, sha256};
use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, pdf_escape_name, pdf_text_string,
    zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

// ============================================================================
// 1. Deterministic XMP Metadata Packet Builder (ISO 16684-1 / 19005-1 / 14289-1)
// ============================================================================

/// Deterministic XMP metadata configuration for PDF/A-1b and PDF/UA-1 packets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XmpMetadata {
    pub title: String,
    pub creator: String,
    pub description: String,
    pub keywords: String,
    pub language: String,
    pub producer: String,
    pub creator_tool: String,
    /// Fixed ISO-8601 UTC timestamp (default `"2026-01-01T00:00:00Z"` for byte-reproducibility).
    pub create_date: String,
    /// Fixed ISO-8601 UTC timestamp (default `"2026-01-01T00:00:00Z"`).
    pub modify_date: String,
    /// PDF/A part (`Some(1)` for PDF/A-1).
    pub pdfa_part: Option<u8>,
    /// PDF/A conformance level (`Some("B")` for PDF/A-1b, `Some("A")` for PDF/A-1a).
    pub pdfa_conformance: Option<String>,
    /// PDF/UA part (`Some(1)` for PDF/UA-1).
    pub pdfua_part: Option<u8>,
    /// Deterministic `uuid:...` DocumentID (auto-derived via SHA-256 if empty).
    pub document_id: String,
}

impl Default for XmpMetadata {
    fn default() -> Self {
        Self {
            title: "Untitled Document".to_string(),
            creator: "hwp2x".to_string(),
            description: String::new(),
            keywords: String::new(),
            language: "ko-KR".to_string(),
            producer: "hwp2x".to_string(),
            creator_tool: "hwp2x".to_string(),
            create_date: "2026-01-01T00:00:00Z".to_string(),
            modify_date: "2026-01-01T00:00:00Z".to_string(),
            pdfa_part: Some(1),
            pdfa_conformance: Some("B".to_string()),
            pdfua_part: Some(1),
            document_id: String::new(),
        }
    }
}

impl XmpMetadata {
    /// Compute a deterministic RFC 4122 v4-formatted UUID derived purely from metadata fields.
    pub fn resolved_document_id(&self) -> String {
        if !self.document_id.is_empty() {
            return self.document_id.clone();
        }
        let mut seed = Vec::with_capacity(128);
        seed.extend_from_slice(b"hwp2x-xmp-doc-id|");
        seed.extend_from_slice(self.title.as_bytes());
        seed.push(b'|');
        seed.extend_from_slice(self.creator.as_bytes());
        seed.push(b'|');
        seed.extend_from_slice(self.description.as_bytes());
        seed.push(b'|');
        seed.extend_from_slice(self.create_date.as_bytes());
        let h = sha256(&seed);
        format!(
            "uuid:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            h[0],
            h[1],
            h[2],
            h[3],
            h[4],
            h[5],
            h[6] & 0x0F,
            h[7],
            (h[8] & 0x3F) | 0x80,
            h[9],
            h[10],
            h[11],
            h[12],
            h[13],
            h[14],
            h[15]
        )
    }
}

/// Build a deterministic, uncompressed UTF-8 XMP metadata packet (`<?xpacket ...?>`)
/// conforming to ISO 16684-1, ISO 19005-1 (PDF/A-1b), and ISO 14289-1 (PDF/UA-1).
pub fn build_xmp_packet(meta: &XmpMetadata) -> Vec<u8> {
    let doc_id = meta.resolved_document_id();
    let title = xml_escape(&meta.title);
    let creator = xml_escape(&meta.creator);
    let description = xml_escape(&meta.description);
    let keywords = xml_escape(&meta.keywords);
    let producer = xml_escape(&meta.producer);
    let creator_tool = xml_escape(&meta.creator_tool);
    let create_date = xml_escape(&meta.create_date);
    let modify_date = xml_escape(&meta.modify_date);

    let mut xml = String::with_capacity(2048);
    // UTF-8 BOM U+FEFF inside xpacket begin attribute per XMP specification & ISO 19005-1 §6.7.2
    xml.push_str("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");
    xml.push_str("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n");
    xml.push_str(" <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n");

    // Dublin Core description
    xml.push_str(
        "  <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n",
    );
    xml.push_str("   <dc:format>application/pdf</dc:format>\n");
    let _ = writeln!(
        xml,
        "   <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title>"
    );
    if !creator.is_empty() {
        let _ = writeln!(
            xml,
            "   <dc:creator><rdf:Seq><rdf:li>{creator}</rdf:li></rdf:Seq></dc:creator>"
        );
    }
    if !description.is_empty() {
        let _ = writeln!(
            xml,
            "   <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">{description}</rdf:li></rdf:Alt></dc:description>"
        );
    }
    xml.push_str("  </rdf:Description>\n");

    // Adobe PDF namespace
    xml.push_str("  <rdf:Description rdf:about=\"\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\">\n");
    let _ = writeln!(xml, "   <pdf:Producer>{producer}</pdf:Producer>");
    if !keywords.is_empty() {
        let _ = writeln!(xml, "   <pdf:Keywords>{keywords}</pdf:Keywords>");
    }
    xml.push_str("  </rdf:Description>\n");

    // XMP Basic & Media Management namespaces
    xml.push_str(
        "  <rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\">\n",
    );
    let _ = writeln!(xml, "   <xmp:CreatorTool>{creator_tool}</xmp:CreatorTool>");
    let _ = writeln!(xml, "   <xmp:CreateDate>{create_date}</xmp:CreateDate>");
    let _ = writeln!(xml, "   <xmp:ModifyDate>{modify_date}</xmp:ModifyDate>");
    let _ = writeln!(xml, "   <xmpMM:DocumentID>{doc_id}</xmpMM:DocumentID>");
    let _ = writeln!(xml, "   <xmpMM:InstanceID>{doc_id}</xmpMM:InstanceID>");
    xml.push_str("  </rdf:Description>\n");

    // PDF/A Identification Schema (ISO 19005-1)
    if let (Some(part), Some(conf)) = (meta.pdfa_part, meta.pdfa_conformance.as_deref()) {
        let conf_esc = xml_escape(conf);
        xml.push_str(
            "  <rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n",
        );
        let _ = writeln!(xml, "   <pdfaid:part>{part}</pdfaid:part>");
        let _ = writeln!(
            xml,
            "   <pdfaid:conformance>{conf_esc}</pdfaid:conformance>"
        );
        xml.push_str("  </rdf:Description>\n");
    }

    // PDF/UA Identification Schema (ISO 14289-1) + PDF/A Extension Schema declaration
    if let Some(ua_part) = meta.pdfua_part {
        xml.push_str(
            "  <rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\">\n",
        );
        let _ = writeln!(xml, "   <pdfuaid:part>{ua_part}</pdfuaid:part>");
        xml.push_str("  </rdf:Description>\n");

        if meta.pdfa_part.is_some() {
            xml.push_str(concat!(
                "  <rdf:Description rdf:about=\"\"",
                " xmlns:pdfaExtension=\"http://www.aiim.org/pdfa/ns/extension/\"",
                " xmlns:pdfaSchema=\"http://www.aiim.org/pdfa/ns/schema#\"",
                " xmlns:pdfaProperty=\"http://www.aiim.org/pdfa/ns/property#\">\n",
                "   <pdfaExtension:schemas>\n",
                "    <rdf:Bag>\n",
                "     <rdf:li rdf:parseType=\"Resource\">\n",
                "      <pdfaSchema:schema>PDF/UA Universal Accessibility Schema</pdfaSchema:schema>\n",
                "      <pdfaSchema:namespaceURI>http://www.aiim.org/pdfua/ns/id/</pdfaSchema:namespaceURI>\n",
                "      <pdfaSchema:prefix>pdfuaid</pdfaSchema:prefix>\n",
                "      <pdfaSchema:property>\n",
                "       <rdf:Seq>\n",
                "        <rdf:li rdf:parseType=\"Resource\">\n",
                "         <pdfaProperty:name>part</pdfaProperty:name>\n",
                "         <pdfaProperty:valueType>Integer</pdfaProperty:valueType>\n",
                "         <pdfaProperty:category>internal</pdfaProperty:category>\n",
                "         <pdfaProperty:description>Part of ISO 14289 standard</pdfaProperty:description>\n",
                "        </rdf:li>\n",
                "       </rdf:Seq>\n",
                "      </pdfaSchema:property>\n",
                "     </rdf:li>\n",
                "    </rdf:Bag>\n",
                "   </pdfaExtension:schemas>\n",
                "  </rdf:Description>\n",
            ));
        }
    }

    xml.push_str(" </rdf:RDF>\n");
    xml.push_str("</x:xmpmeta>\n");
    // Deterministic padding whitespace per XMP embedding recommendations
    for _ in 0..4 {
        xml.push_str(
            "                                                                                \n",
        );
    }
    xml.push_str("<?xpacket end=\"w\"?>");
    xml.into_bytes()
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\0' => {}
            c => out.push(c),
        }
    }
    out
}

/// Convert ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into a PDF Date string (`D:YYYYMMDDHHMMSSZ`).
fn iso8601_to_pdf_date(iso: &str) -> String {
    let digits: String = iso.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 14 {
        format!("D:{}Z", &digits[..14])
    } else {
        "D:20260101000000Z".to_string()
    }
}

// ============================================================================
// 2. Minimal Valid IEC 61966-2.1 sRGB ICC v2.1.0 Profile Generator
// ============================================================================

/// Encode an `f64` as an ICC `s15Fixed16Number` (big-endian signed 32-bit fixed-point).
#[inline]
fn s15_fixed_16(v: f64) -> [u8; 4] {
    ((v * 65536.0).round() as i32).to_be_bytes()
}

fn build_icc_xyz_tag(x: f64, y: f64, z: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(b"XYZ ");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&s15_fixed_16(x));
    out.extend_from_slice(&s15_fixed_16(y));
    out.extend_from_slice(&s15_fixed_16(z));
    out
}

fn build_icc_text_description_tag(ascii: &str) -> Vec<u8> {
    let bytes = ascii.as_bytes();
    let count = (bytes.len() + 1) as u32;
    let mut out = Vec::with_capacity(90 + bytes.len());
    out.extend_from_slice(b"desc");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(bytes);
    out.push(0); // NUL terminator
    out.extend_from_slice(&0u32.to_be_bytes()); // Unicode language code
    out.extend_from_slice(&0u32.to_be_bytes()); // Unicode count
    out.extend_from_slice(&0u16.to_be_bytes()); // ScriptCode code
    out.push(0); // Mac count
    out.extend_from_slice(&[0u8; 67]); // Mac description padding
    out
}

fn build_icc_text_tag(ascii: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + ascii.len());
    out.extend_from_slice(b"text");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(ascii.as_bytes());
    out.push(0);
    out
}

/// Build an ICC v2 `curv` tag with 256 16-bit entries sampling the exact IEC 61966-2.1 sRGB EOTF.
fn build_icc_srgb_curv_tag() -> Vec<u8> {
    let count: u32 = 256;
    let mut out = Vec::with_capacity(12 + (count as usize) * 2);
    out.extend_from_slice(b"curv");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    for i in 0..count {
        let x = f64::from(i) / 255.0;
        let linear = if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        };
        let val = (linear * 65535.0).round().clamp(0.0, 65535.0) as u16;
        out.extend_from_slice(&val.to_be_bytes());
    }
    out
}

/// Generate a deterministic, valid IEC 61966-2.1 sRGB ICC v2.1.0 display profile (`mntr`, `RGB `,
/// `XYZ `, `acsp` signature, D50-adapted primaries, 256-point sRGB TRC, and MD5 Profile ID).
pub fn build_srgb_icc_v2_profile() -> Vec<u8> {
    let desc_data = build_icc_text_description_tag("sRGB IEC61966-2.1");
    let cprt_data = build_icc_text_tag("Public Domain - hwp2x sRGB ICC v2");
    // Media white point (D65) & D50-adapted IEC 61966-2.1 Bradford primaries
    let wtpt_data = build_icc_xyz_tag(0.95045, 1.00000, 1.08905);
    let rxyz_data = build_icc_xyz_tag(0.43607, 0.22249, 0.01392);
    let gxyz_data = build_icc_xyz_tag(0.38515, 0.71687, 0.09708);
    let bxyz_data = build_icc_xyz_tag(0.14307, 0.06061, 0.71410);
    let trc_data = build_icc_srgb_curv_tag();

    // 9 required RGB display profile tags (rTRC/gTRC/bTRC share the identical sRGB curve payload)
    let tag_count: u32 = 9;
    let table_start = 128usize;
    let data_start = table_start + 4 + (tag_count as usize) * 12;

    let mut payload = Vec::with_capacity(1024);
    let mut push_aligned = |data: &[u8]| -> (u32, u32) {
        let offset = (data_start + payload.len()) as u32;
        let size = data.len() as u32;
        payload.extend_from_slice(data);
        while payload.len() % 4 != 0 {
            payload.push(0);
        }
        (offset, size)
    };

    let (desc_off, desc_sz) = push_aligned(&desc_data);
    let (cprt_off, cprt_sz) = push_aligned(&cprt_data);
    let (wtpt_off, wtpt_sz) = push_aligned(&wtpt_data);
    let (rxyz_off, rxyz_sz) = push_aligned(&rxyz_data);
    let (gxyz_off, gxyz_sz) = push_aligned(&gxyz_data);
    let (bxyz_off, bxyz_sz) = push_aligned(&bxyz_data);
    let (trc_off, trc_sz) = push_aligned(&trc_data);

    let total_size = (data_start + payload.len()) as u32;

    let mut profile = vec![0u8; data_start + payload.len()];
    // Header (128 bytes)
    profile[0..4].copy_from_slice(&total_size.to_be_bytes());
    profile[4..8].copy_from_slice(b"hwp2"); // Preferred CMM
    profile[8..12].copy_from_slice(&[0x02, 0x10, 0x00, 0x00]); // ICC v2.1.0
    profile[12..16].copy_from_slice(b"mntr"); // Display device class
    profile[16..20].copy_from_slice(b"RGB "); // Data color space
    profile[20..24].copy_from_slice(b"XYZ "); // PCS
    // Fixed deterministic creation date: 2026-01-01 00:00:00
    profile[24..26].copy_from_slice(&2026u16.to_be_bytes());
    profile[26..28].copy_from_slice(&1u16.to_be_bytes());
    profile[28..30].copy_from_slice(&1u16.to_be_bytes());
    profile[36..40].copy_from_slice(b"acsp"); // Required ICC profile file signature
    profile[40..44].copy_from_slice(b"APPL"); // Primary platform
    profile[48..52].copy_from_slice(b"IEC "); // Device manufacturer
    profile[52..56].copy_from_slice(b"sRGB"); // Device model
    // PCS illuminant D50 (0.9642, 1.0000, 0.8249)
    profile[68..72].copy_from_slice(&0x0000_F6D6u32.to_be_bytes());
    profile[72..76].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    profile[76..80].copy_from_slice(&0x0000_D32Du32.to_be_bytes());
    profile[80..84].copy_from_slice(b"hwp2"); // Profile creator

    // Tag table
    profile[128..132].copy_from_slice(&tag_count.to_be_bytes());
    let tags: [([u8; 4], u32, u32); 9] = [
        (*b"desc", desc_off, desc_sz),
        (*b"cprt", cprt_off, cprt_sz),
        (*b"wtpt", wtpt_off, wtpt_sz),
        (*b"rXYZ", rxyz_off, rxyz_sz),
        (*b"gXYZ", gxyz_off, gxyz_sz),
        (*b"bXYZ", bxyz_off, bxyz_sz),
        (*b"rTRC", trc_off, trc_sz),
        (*b"gTRC", trc_off, trc_sz),
        (*b"bTRC", trc_off, trc_sz),
    ];
    for (idx, (sig, off, sz)) in tags.iter().enumerate() {
        let base = 132 + idx * 12;
        profile[base..base + 4].copy_from_slice(sig);
        profile[base + 4..base + 8].copy_from_slice(&off.to_be_bytes());
        profile[base + 8..base + 12].copy_from_slice(&sz.to_be_bytes());
    }
    profile[data_start..].copy_from_slice(&payload);

    // Compute ICC Profile ID (MD5 over profile with flags/intent/id zeroed — they already are 0).
    let profile_id = md5(&profile);
    profile[84..100].copy_from_slice(&profile_id);
    profile
}

/// Allocate the compressed sRGB ICC profile stream and `/OutputIntent` dictionary object
/// (`/S /GTS_PDFA1`), returning `(icc_stream_obj_id, output_intent_obj_id)`.
pub fn emit_srgb_output_intent(writer: &mut PdfObjectWriter) -> (u32, u32) {
    let icc_raw = build_srgb_icc_v2_profile();
    let icc_comp = zlib_compress(&icc_raw);
    let icc_dict = format!(
        "<< /N 3 /Alternate /DeviceRGB /Filter /FlateDecode /Length {} >>",
        icc_comp.len()
    );
    let icc_id = writer.alloc(build_stream_object(&icc_dict, &icc_comp));
    let oi_body = format!(
        "<< /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB IEC61966-2.1) /RegistryName (http://www.color.org) /Info (sRGB IEC61966-2.1) /DestOutputProfile {icc_id} 0 R >>"
    );
    let oi_id = writer.alloc(oi_body.into_bytes());
    (icc_id, oi_id)
}

// ============================================================================
// 3. Full Logical Structure Tree Builder (ISO 32000-1 §14.7 & ISO 14289-1)
// ============================================================================

/// Standard PDF 1.4/1.7 & PDF/UA-1 logical structure roles.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StructRole {
    Document,
    Part,
    Sect,
    H1,
    H2,
    H3,
    H4,
    H5,
    H6,
    P,
    Table,
    TR,
    TH,
    TD,
    Figure,
    L,
    LI,
    Lbl,
    LBody,
    Note,
    Link,
    Span,
    Caption,
    Formula,
    Custom(String),
}

impl StructRole {
    /// Canonical PDF Name for this structure role (without leading `/`).
    pub fn as_pdf_name(&self) -> &str {
        match self {
            Self::Document => "Document",
            Self::Part => "Part",
            Self::Sect => "Sect",
            Self::H1 => "H1",
            Self::H2 => "H2",
            Self::H3 => "H3",
            Self::H4 => "H4",
            Self::H5 => "H5",
            Self::H6 => "H6",
            Self::P => "P",
            Self::Table => "Table",
            Self::TR => "TR",
            Self::TH => "TH",
            Self::TD => "TD",
            Self::Figure => "Figure",
            Self::L => "L",
            Self::LI => "LI",
            Self::Lbl => "Lbl",
            Self::LBody => "LBody",
            Self::Note => "Note",
            Self::Link => "Link",
            Self::Span => "Span",
            Self::Caption => "Caption",
            Self::Formula => "Formula",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Map a 1-based heading level (`1..=6`) to `/H1`..`/H6`.
    pub fn heading(level: u8) -> Self {
        match level {
            0 | 1 => Self::H1,
            2 => Self::H2,
            3 => Self::H3,
            4 => Self::H4,
            5 => Self::H5,
            _ => Self::H6,
        }
    }
}

/// Scope attribute for `/TH` table header cells (ISO 32000-1 Table 349).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableHeaderScope {
    Row,
    Column,
    Both,
}

impl TableHeaderScope {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Row => "Row",
            Self::Column => "Column",
            Self::Both => "Both",
        }
    }
}

/// Optional accessibility and layout attributes attached to a `/StructElem`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructAttributes {
    pub row_span: Option<u16>,
    pub col_span: Option<u16>,
    pub scope: Option<TableHeaderScope>,
    /// Alternative description (`/Alt`) — required on `/Figure` and `/Formula` for PDF/UA-1.
    pub alt: Option<String>,
    /// Replacement text (`/ActualText`).
    pub actual_text: Option<String>,
    /// Element-level BCP-47 language override (`/Lang`).
    pub lang: Option<String>,
    /// Optional human-readable element title (`/T`).
    pub title: Option<String>,
}

/// Opaque handle to a node inside [`StructTreeBuilder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StructNodeId(pub usize);

#[derive(Debug, Clone)]
enum StructKid {
    Elem(StructNodeId),
    Mcid { page_index: usize, mcid: u32 },
    ObjRef { page_index: usize, obj_id: u32 },
}

#[derive(Debug, Clone)]
struct StructNode {
    role: StructRole,
    parent: Option<StructNodeId>,
    attrs: StructAttributes,
    primary_page: Option<usize>,
    kids: Vec<StructKid>,
}

/// Result of emitting a [`StructTreeBuilder`] into a [`PdfObjectWriter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructTreeEmission {
    pub struct_tree_root_id: u32,
    pub parent_tree_id: u32,
    pub role_map_id: u32,
    pub document_elem_id: u32,
    /// Per-page `/StructParents` integer key (indexed by 0-based page index).
    pub page_struct_parents: Vec<u32>,
    /// Total `/StructElem` objects emitted.
    pub elem_count: usize,
}

/// Builder for PDF Logical Structure Trees (`/StructTreeRoot`, `/ParentTree`,
/// `/RoleMap`, `/StructElem`, and Marked Content `BDC`/`EMC` helpers).
#[derive(Debug, Clone)]
pub struct StructTreeBuilder {
    nodes: Vec<StructNode>,
    role_map: BTreeMap<String, String>,
    next_mcids: BTreeMap<usize, u32>,
    page_mcid_owners: BTreeMap<usize, Vec<StructNodeId>>,
    /// Annotation/Object `/StructParent` entries allocated after page keys.
    annot_parents: Vec<(u32, StructNodeId)>,
}

impl Default for StructTreeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl StructTreeBuilder {
    /// Create a new Logical Structure Tree with a root `/Document` element and standard `/RoleMap`.
    pub fn new() -> Self {
        let mut role_map = BTreeMap::new();
        role_map.insert("Title".to_string(), "H1".to_string());
        role_map.insert("Subtitle".to_string(), "H2".to_string());
        role_map.insert("Footnote".to_string(), "Note".to_string());
        role_map.insert("Endnote".to_string(), "Note".to_string());
        role_map.insert("Equation".to_string(), "Formula".to_string());

        let root = StructNode {
            role: StructRole::Document,
            parent: None,
            attrs: StructAttributes::default(),
            primary_page: None,
            kids: Vec::new(),
        };

        Self {
            nodes: vec![root],
            role_map,
            next_mcids: BTreeMap::new(),
            page_mcid_owners: BTreeMap::new(),
            annot_parents: Vec::new(),
        }
    }

    /// Return the root `/Document` node ID.
    #[inline]
    pub const fn root(&self) -> StructNodeId {
        StructNodeId(0)
    }

    /// Number of structure nodes currently in the tree.
    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Register a custom role mapping in `/RoleMap` (`custom_role -> standard_role`).
    pub fn add_role_mapping(
        &mut self,
        custom_role: impl Into<String>,
        standard_role: impl Into<String>,
    ) {
        self.role_map
            .insert(custom_role.into(), standard_role.into());
    }

    /// Add a child `/StructElem` under `parent`.
    pub fn add_elem(
        &mut self,
        parent: StructNodeId,
        role: StructRole,
        attrs: StructAttributes,
    ) -> StructNodeId {
        let id = StructNodeId(self.nodes.len());
        self.nodes.push(StructNode {
            role,
            parent: Some(parent),
            attrs,
            primary_page: None,
            kids: Vec::new(),
        });
        if let Some(p) = self.nodes.get_mut(parent.0) {
            p.kids.push(StructKid::Elem(id));
        }
        id
    }

    /// Allocate the next sequential `/MCID` integer for `page_index` (starting at 0)
    /// and bind it to `node` (updating both `/K` and `/ParentTree`).
    pub fn alloc_mcid(&mut self, node: StructNodeId, page_index: usize) -> u32 {
        let entry = self.next_mcids.entry(page_index).or_insert(0);
        let mcid = *entry;
        *entry += 1;
        self.attach_mcid(node, page_index, mcid);
        mcid
    }

    /// Bind an explicit `(page_index, mcid)` to `node`.
    pub fn attach_mcid(&mut self, node: StructNodeId, page_index: usize, mcid: u32) {
        if let Some(n) = self.nodes.get_mut(node.0) {
            if n.primary_page.is_none() {
                n.primary_page = Some(page_index);
            }
            n.kids.push(StructKid::Mcid { page_index, mcid });
        }
        let root = self.root();
        let owners = self.page_mcid_owners.entry(page_index).or_default();
        let idx = mcid as usize;
        if owners.len() <= idx {
            owners.resize(idx + 1, root);
        }
        owners[idx] = node;
    }

    /// Attach an annotation/object reference (`OBJR`) to `node` (e.g. for `/Link` annotations)
    /// and return its `/StructParent` integer key for the annotation dictionary.
    pub fn attach_annot_objr(
        &mut self,
        node: StructNodeId,
        page_index: usize,
        annot_obj_id: u32,
        page_count: usize,
    ) -> u32 {
        let key = (page_count + self.annot_parents.len()) as u32;
        self.annot_parents.push((key, node));
        if let Some(n) = self.nodes.get_mut(node.0) {
            if n.primary_page.is_none() {
                n.primary_page = Some(page_index);
            }
            n.kids.push(StructKid::ObjRef {
                page_index,
                obj_id: annot_obj_id,
            });
        }
        key
    }

    /// Emit a Marked Content begin operator: `/<Tag> << /MCID N >> BDC\n`.
    pub fn emit_marked_content_begin(out: &mut String, role: &StructRole, mcid: u32) {
        let _ = writeln!(
            out,
            "/{} << /MCID {mcid} >> BDC",
            pdf_escape_name(role.as_pdf_name())
        );
    }

    /// Emit a Marked Content end operator: `EMC\n`.
    pub fn emit_marked_content_end(out: &mut String) {
        out.push_str("EMC\n");
    }

    /// Emit a PDF/UA-1 pagination `/Artifact` begin operator (e.g. `"Header"`, `"Footer"`, `"Watermark"`).
    pub fn emit_artifact_begin(out: &mut String, subtype: Option<&str>) {
        if let Some(st) = subtype {
            let _ = writeln!(
                out,
                "/Artifact << /Type /Pagination /Subtype /{} >> BDC",
                pdf_escape_name(st)
            );
        } else {
            out.push_str("/Artifact BMC\n");
        }
    }

    /// Emit the complete `/StructTreeRoot`, `/RoleMap`, `/ParentTree`, and all `/StructElem`
    /// indirect objects into `writer`.
    pub fn emit_to_pdf(
        &self,
        writer: &mut PdfObjectWriter,
        page_obj_ids: &[u32],
    ) -> StructTreeEmission {
        let struct_tree_root_id = writer.reserve();
        let parent_tree_id = writer.reserve();
        let role_map_id = writer.reserve();

        // Pre-allocate deterministic object IDs for every StructNode.
        let mut node_obj_ids: Vec<u32> = Vec::with_capacity(self.nodes.len());
        for _ in 0..self.nodes.len() {
            node_obj_ids.push(writer.reserve());
        }

        // Emit each /StructElem dictionary.
        for (idx, node) in self.nodes.iter().enumerate() {
            let obj_id = node_obj_ids[idx];
            let parent_ref = match node.parent {
                Some(p) => node_obj_ids[p.0],
                None => struct_tree_root_id,
            };

            let mut d = String::with_capacity(192);
            let _ = write!(
                d,
                "<< /Type /StructElem /S /{} /P {parent_ref} 0 R",
                pdf_escape_name(node.role.as_pdf_name())
            );

            if let Some(pg_idx) = node.primary_page
                && let Some(&pg_obj) = page_obj_ids.get(pg_idx)
            {
                let _ = write!(d, " /Pg {pg_obj} 0 R");
            }

            if let Some(ref alt) = node.attrs.alt {
                let _ = write!(d, " /Alt {}", pdf_text_string(alt));
            }
            if let Some(ref actual) = node.attrs.actual_text {
                let _ = write!(d, " /ActualText {}", pdf_text_string(actual));
            }
            if let Some(ref lang) = node.attrs.lang {
                let _ = write!(d, " /Lang {}", pdf_escape_literal(lang));
            }
            if let Some(ref title) = node.attrs.title {
                let _ = write!(d, " /T {}", pdf_text_string(title));
            }

            // Table attributes `/A << /O /Table /RowSpan ... /ColSpan ... /Scope ... >>`
            let has_table_attrs = node.attrs.row_span.is_some_and(|v| v > 1)
                || node.attrs.col_span.is_some_and(|v| v > 1)
                || node.attrs.scope.is_some();
            if has_table_attrs {
                d.push_str(" /A << /O /Table");
                if let Some(rs) = node.attrs.row_span
                    && rs > 1
                {
                    let _ = write!(d, " /RowSpan {rs}");
                }
                if let Some(cs) = node.attrs.col_span
                    && cs > 1
                {
                    let _ = write!(d, " /ColSpan {cs}");
                }
                if let Some(scope) = node.attrs.scope {
                    let _ = write!(d, " /Scope /{}", scope.as_pdf_name());
                }
                d.push_str(" >>");
            }

            // Kids `/K`
            if !node.kids.is_empty() {
                if node.kids.len() == 1 {
                    match node.kids[0] {
                        StructKid::Elem(child) => {
                            let _ = write!(d, " /K {} 0 R", node_obj_ids[child.0]);
                        }
                        StructKid::Mcid { page_index, mcid } => {
                            if node.primary_page == Some(page_index) {
                                let _ = write!(d, " /K {mcid}");
                            } else if let Some(&pg_obj) = page_obj_ids.get(page_index) {
                                let _ =
                                    write!(d, " /K << /Type /MCR /Pg {pg_obj} 0 R /MCID {mcid} >>");
                            }
                        }
                        StructKid::ObjRef { page_index, obj_id } => {
                            if let Some(&pg_obj) = page_obj_ids.get(page_index) {
                                let _ = write!(
                                    d,
                                    " /K << /Type /OBJR /Pg {pg_obj} 0 R /Obj {obj_id} 0 R >>"
                                );
                            }
                        }
                    }
                } else {
                    d.push_str(" /K [");
                    for (k_idx, kid) in node.kids.iter().enumerate() {
                        if k_idx > 0 {
                            d.push(' ');
                        }
                        match *kid {
                            StructKid::Elem(child) => {
                                let _ = write!(d, "{} 0 R", node_obj_ids[child.0]);
                            }
                            StructKid::Mcid { page_index, mcid } => {
                                if node.primary_page == Some(page_index) {
                                    let _ = write!(d, "{mcid}");
                                } else if let Some(&pg_obj) = page_obj_ids.get(page_index) {
                                    let _ =
                                        write!(d, "<< /Type /MCR /Pg {pg_obj} 0 R /MCID {mcid} >>");
                                }
                            }
                            StructKid::ObjRef { page_index, obj_id } => {
                                if let Some(&pg_obj) = page_obj_ids.get(page_index) {
                                    let _ = write!(
                                        d,
                                        "<< /Type /OBJR /Pg {pg_obj} 0 R /Obj {obj_id} 0 R >>"
                                    );
                                }
                            }
                        }
                    }
                    d.push(']');
                }
            }

            d.push_str(" >>");
            writer.set(obj_id, d.into_bytes());
        }

        // Emit /RoleMap dictionary
        let mut rm = String::from("<<");
        for (custom, std_role) in &self.role_map {
            let _ = write!(
                rm,
                " /{} /{}",
                pdf_escape_name(custom),
                pdf_escape_name(std_role)
            );
        }
        rm.push_str(" >>");
        writer.set(role_map_id, rm.into_bytes());

        // Emit /ParentTree number tree (sorted ascending by integer key!)
        let mut pt = String::from("<< /Nums [");
        let mut page_struct_parents = Vec::with_capacity(page_obj_ids.len());
        let mut first_entry = true;
        for page_idx in 0..page_obj_ids.len() {
            let key = page_idx as u32;
            page_struct_parents.push(key);
            if !first_entry {
                pt.push(' ');
            }
            first_entry = false;
            let _ = write!(pt, "{key} [");
            if let Some(owners) = self.page_mcid_owners.get(&page_idx) {
                for (i, owner) in owners.iter().enumerate() {
                    if i > 0 {
                        pt.push(' ');
                    }
                    let _ = write!(pt, "{} 0 R", node_obj_ids[owner.0]);
                }
            }
            pt.push(']');
        }
        for &(key, owner) in &self.annot_parents {
            if !first_entry {
                pt.push(' ');
            }
            first_entry = false;
            let _ = write!(pt, "{key} {} 0 R", node_obj_ids[owner.0]);
        }
        pt.push_str("] >>");
        writer.set(parent_tree_id, pt.into_bytes());

        let next_key = page_obj_ids.len() + self.annot_parents.len();
        let doc_elem_id = node_obj_ids[0];
        let root_dict = format!(
            "<< /Type /StructTreeRoot /K [{doc_elem_id} 0 R] /ParentTree {parent_tree_id} 0 R /ParentTreeNextKey {next_key} /RoleMap {role_map_id} 0 R >>"
        );
        writer.set(struct_tree_root_id, root_dict.into_bytes());

        StructTreeEmission {
            struct_tree_root_id,
            parent_tree_id,
            role_map_id,
            document_elem_id: doc_elem_id,
            page_struct_parents,
            elem_count: self.nodes.len(),
        }
    }
}

// ============================================================================
// 4. Tagged PDF/A-1b + PDF/UA-1 Document Exporter
// ============================================================================

/// Configuration options for [`export_tagged_pdf`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedPdfOptions {
    /// Emit PDF/A-1b conformance (`pdfaid:part=1`, `pdfaid:conformance=B`, sRGB ICC `/OutputIntents`, `%PDF-1.4`).
    pub pdfa_1b: bool,
    /// Emit PDF/UA-1 conformance (`pdfuaid:part=1`, `/MarkInfo`, `/StructTreeRoot`, `/Lang`, `/DisplayDocTitle`, `/Tabs /S`).
    pub pdfua_1: bool,
    /// BCP-47 document language tag (e.g. `"ko-KR"`, `"en-US"`).
    pub language: String,
    /// Optional document title override (falls back to `doc.summary.title` or `"Untitled Document"`).
    pub title: Option<String>,
    /// Optional author override (falls back to `doc.summary.author`).
    pub author: Option<String>,
    /// Optional description/subject override (falls back to `doc.summary.subject`).
    pub description: Option<String>,
    /// Optional keywords override (falls back to `doc.summary.keywords`).
    pub keywords: Option<String>,
    /// PDF Producer metadata string (default `"hwp2x"`).
    pub producer: String,
    /// Fixed deterministic ISO-8601 UTC timestamp (default `"2026-01-01T00:00:00Z"`).
    pub create_date: String,
    /// Compress page content streams with FlateDecode (default `false`; XMP is always uncompressed per ISO 19005-1).
    pub compress_streams: bool,
}

impl Default for TaggedPdfOptions {
    fn default() -> Self {
        Self {
            pdfa_1b: true,
            pdfua_1: true,
            language: "ko-KR".to_string(),
            title: None,
            author: None,
            description: None,
            keywords: None,
            producer: "hwp2x".to_string(),
            create_date: "2026-01-01T00:00:00Z".to_string(),
            compress_streams: false,
        }
    }
}

struct TaggedPageBuf {
    width_pt: f64,
    height_pt: f64,
    margin_left: f64,
    margin_right: f64,
    margin_top: f64,
    margin_bottom: f64,
    cursor_y: f64,
    stream: String,
    link_annots: Vec<PendingLinkAnnot>,
}

struct PendingLinkAnnot {
    rect: [f64; 4],
    uri: String,
    struct_node: StructNodeId,
}

impl TaggedPageBuf {
    fn new(
        width_pt: f64,
        height_pt: f64,
        margin_left: f64,
        margin_right: f64,
        margin_top: f64,
        margin_bottom: f64,
    ) -> Self {
        Self {
            width_pt,
            height_pt,
            margin_left,
            margin_right,
            margin_top,
            margin_bottom,
            cursor_y: height_pt - margin_top,
            stream: String::with_capacity(2048),
            link_annots: Vec::new(),
        }
    }

    fn content_width(&self) -> f64 {
        (self.width_pt - self.margin_left - self.margin_right).max(72.0)
    }
}

/// Export a [`Document`] to a deterministic, tagged PDF/A-1b & PDF/UA-1 byte stream
/// containing an uncompressed XMP metadata packet, embedded IEC 61966-2.1 sRGB ICC v2 `/OutputIntents`,
/// complete `/StructTreeRoot` + `/ParentTree` + `/RoleMap` + `/StructElem` hierarchy, and
/// `/<Tag> << /MCID N >> BDC ... EMC` marked content streams.
pub fn export_tagged_pdf(doc: &Document, options: &TaggedPdfOptions) -> Result<Vec<u8>> {
    let title = options
        .title
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.title.is_empty()).then(|| doc.summary.title.clone()))
        .unwrap_or_else(|| "Untitled Document".to_string());
    let author = options
        .author
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.author.is_empty()).then(|| doc.summary.author.clone()))
        .unwrap_or_else(|| "hwp2x".to_string());
    let description = options
        .description
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.subject.is_empty()).then(|| doc.summary.subject.clone()))
        .unwrap_or_default();
    let keywords = options
        .keywords
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| (!doc.summary.keywords.is_empty()).then(|| doc.summary.keywords.clone()))
        .unwrap_or_default();

    let xmp_meta = XmpMetadata {
        title: title.clone(),
        creator: author.clone(),
        description: description.clone(),
        keywords: keywords.clone(),
        language: options.language.clone(),
        producer: options.producer.clone(),
        creator_tool: options.producer.clone(),
        create_date: options.create_date.clone(),
        modify_date: options.create_date.clone(),
        pdfa_part: options.pdfa_1b.then_some(1),
        pdfa_conformance: options.pdfa_1b.then(|| "B".to_string()),
        pdfua_part: options.pdfua_1.then_some(1),
        document_id: String::new(),
    };

    let mut struct_tree = StructTreeBuilder::new();
    let doc_root = struct_tree.root();

    let mut pages: Vec<TaggedPageBuf> = Vec::new();
    let mut footnote_nodes: Vec<(u16, String)> = Vec::new();

    // Ensure at least one section / page exists.
    let first_page_def = doc.sections.first().map(|s| s.page_def).unwrap_or_default();
    let init_w = first_page_def.width.to_pt().max(144.0);
    let init_h = first_page_def.height.to_pt().max(144.0);
    let init_ml = first_page_def
        .margins
        .left
        .to_pt()
        .clamp(18.0, init_w * 0.3);
    let init_mr = first_page_def
        .margins
        .right
        .to_pt()
        .clamp(18.0, init_w * 0.3);
    let init_mt = first_page_def.margins.top.to_pt().clamp(18.0, init_h * 0.3);
    let init_mb = first_page_def
        .margins
        .bottom
        .to_pt()
        .clamp(18.0, init_h * 0.3);

    pages.push(TaggedPageBuf::new(
        init_w, init_h, init_ml, init_mr, init_mt, init_mb,
    ));

    let emit_running_artifacts =
        |page: &mut TaggedPageBuf, header: Option<&str>, footer: Option<&str>| {
            if let Some(h) = header
                && !h.trim().is_empty()
            {
                StructTreeBuilder::emit_artifact_begin(&mut page.stream, Some("Header"));
                emit_pdf_text_line(
                    &mut page.stream,
                    "F1",
                    8.5,
                    page.margin_left,
                    page.height_pt - (page.margin_top * 0.55),
                    h.trim(),
                );
                StructTreeBuilder::emit_marked_content_end(&mut page.stream);
            }
            if let Some(f) = footer
                && !f.trim().is_empty()
            {
                StructTreeBuilder::emit_artifact_begin(&mut page.stream, Some("Footer"));
                emit_pdf_text_line(
                    &mut page.stream,
                    "F1",
                    8.5,
                    page.margin_left,
                    page.margin_bottom * 0.55,
                    f.trim(),
                );
                StructTreeBuilder::emit_marked_content_end(&mut page.stream);
            }
        };

    for (sec_idx, section) in doc.sections.iter().enumerate() {
        let w = section.page_def.width.to_pt().max(144.0);
        let h = section.page_def.height.to_pt().max(144.0);
        let ml = section.page_def.margins.left.to_pt().clamp(18.0, w * 0.3);
        let mr = section.page_def.margins.right.to_pt().clamp(18.0, w * 0.3);
        let mt = section.page_def.margins.top.to_pt().clamp(18.0, h * 0.3);
        let mb = section.page_def.margins.bottom.to_pt().clamp(18.0, h * 0.3);

        let header_text = section
            .headers
            .first()
            .map(|hf| {
                hf.paragraphs
                    .iter()
                    .map(Paragraph::plain_text)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|s| !s.trim().is_empty());
        let footer_text = section
            .footers
            .first()
            .map(|hf| {
                hf.paragraphs
                    .iter()
                    .map(Paragraph::plain_text)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|s| !s.trim().is_empty());

        if sec_idx > 0 {
            pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
        }
        if let Some(cur) = pages.last_mut() {
            emit_running_artifacts(cur, header_text.as_deref(), footer_text.as_deref());
        }

        // Active list container (`/L`) when consecutive list paragraphs appear.
        let mut active_list: Option<StructNodeId> = None;

        for para in &section.paragraphs {
            if para.page_break
                && pages
                    .last()
                    .is_some_and(|p| p.cursor_y < p.height_pt - p.margin_top - 1.0)
            {
                pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
                if let Some(cur) = pages.last_mut() {
                    emit_running_artifacts(cur, header_text.as_deref(), footer_text.as_deref());
                }
            }

            let para_shape = doc.doc_info.para_shape(para.para_shape_id);
            let is_list = matches!(
                para_shape.heading_kind,
                HeadingKind::Bullet | HeadingKind::Number
            );
            if !is_list {
                active_list = None;
            }

            // Check block-level controls in runs (Table, Picture, Equation, Footnote, Hyperlink)
            let mut has_only_block_controls = !para.runs.is_empty();
            for run in &para.runs {
                if !run.text.trim().is_empty() {
                    has_only_block_controls = false;
                    break;
                }
                if let Some(ctrl) = &run.control
                    && matches!(ctrl, InlineControl::Field(_) | InlineControl::Tab)
                {
                    has_only_block_controls = false;
                    break;
                }
            }

            // Collect footnotes & links embedded inside this paragraph
            let mut para_links: Vec<(String, String)> = Vec::new();
            for run in &para.runs {
                if let Some(ctrl) = &run.control {
                    match ctrl {
                        InlineControl::Footnote(fn_obj) => {
                            let fn_txt = fn_obj
                                .paragraphs
                                .iter()
                                .map(Paragraph::plain_text)
                                .collect::<Vec<_>>()
                                .join(" ");
                            footnote_nodes.push((fn_obj.number, fn_txt));
                        }
                        InlineControl::Field(f) if f.kind == FieldKind::Hyperlink => {
                            let url = if !f.command.is_empty() {
                                f.command.clone()
                            } else {
                                f.instruction.clone()
                            };
                            let label = if !f.text.is_empty() {
                                f.text.clone()
                            } else {
                                url.clone()
                            };
                            if !url.is_empty() {
                                para_links.push((label, url));
                            }
                        }
                        _ => {}
                    }
                }
            }

            // Emit text / heading / list paragraph if it carries text or inline fields
            let text = para.plain_text();
            if !has_only_block_controls && !text.trim().is_empty() {
                let first_cs = para
                    .runs
                    .first()
                    .map(|r| doc.doc_info.char_shape(r.char_shape_id));
                let font_size = first_cs
                    .as_ref()
                    .map(|cs| cs.base_size.to_pt().clamp(7.0, 36.0))
                    .unwrap_or(10.5);
                let is_bold = first_cs.as_ref().is_some_and(|cs| cs.bold);
                let font_key = if is_bold { "F2" } else { "F1" };

                let heading_role =
                    detect_paragraph_role(para, Some(&para_shape), font_size, is_bold);
                let line_height = (font_size * 1.45).max(12.0);
                let space_after = para_shape.space_after.to_pt().clamp(2.0, 24.0);

                // Ensure vertical space on current page
                if pages.last().is_none_or(|p| p.cursor_y - line_height < mb) {
                    pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
                    if let Some(cur) = pages.last_mut() {
                        emit_running_artifacts(cur, header_text.as_deref(), footer_text.as_deref());
                    }
                }
                let page_idx = pages.len() - 1;
                let page = &mut pages[page_idx];

                if is_list {
                    let list_id = match active_list {
                        Some(id) => id,
                        None => {
                            let id = struct_tree.add_elem(
                                doc_root,
                                StructRole::L,
                                StructAttributes::default(),
                            );
                            active_list = Some(id);
                            id
                        }
                    };
                    let li_id =
                        struct_tree.add_elem(list_id, StructRole::LI, StructAttributes::default());
                    let lbl_id =
                        struct_tree.add_elem(li_id, StructRole::Lbl, StructAttributes::default());
                    let body_id =
                        struct_tree.add_elem(li_id, StructRole::LBody, StructAttributes::default());

                    let marker = if para_shape.heading_kind == HeadingKind::Number {
                        "1."
                    } else {
                        "-"
                    };
                    let lbl_mcid = struct_tree.alloc_mcid(lbl_id, page_idx);
                    StructTreeBuilder::emit_marked_content_begin(
                        &mut page.stream,
                        &StructRole::Lbl,
                        lbl_mcid,
                    );
                    emit_pdf_text_line(
                        &mut page.stream,
                        font_key,
                        font_size,
                        page.margin_left,
                        page.cursor_y - font_size,
                        marker,
                    );
                    StructTreeBuilder::emit_marked_content_end(&mut page.stream);

                    let body_mcid = struct_tree.alloc_mcid(body_id, page_idx);
                    StructTreeBuilder::emit_marked_content_begin(
                        &mut page.stream,
                        &StructRole::LBody,
                        body_mcid,
                    );
                    emit_pdf_text_line(
                        &mut page.stream,
                        font_key,
                        font_size,
                        page.margin_left + 14.0,
                        page.cursor_y - font_size,
                        text.trim(),
                    );
                    StructTreeBuilder::emit_marked_content_end(&mut page.stream);
                    page.cursor_y -= line_height + space_after;
                } else {
                    let elem_id = struct_tree.add_elem(
                        doc_root,
                        heading_role.clone(),
                        StructAttributes::default(),
                    );
                    let mcid = struct_tree.alloc_mcid(elem_id, page_idx);
                    let baseline_y = page.cursor_y - font_size;
                    StructTreeBuilder::emit_marked_content_begin(
                        &mut page.stream,
                        &heading_role,
                        mcid,
                    );
                    emit_pdf_text_line(
                        &mut page.stream,
                        font_key,
                        font_size,
                        page.margin_left,
                        baseline_y,
                        text.trim(),
                    );
                    StructTreeBuilder::emit_marked_content_end(&mut page.stream);

                    // Emit tagged /Link child elements & link annotations for hyperlinks in this paragraph
                    for (idx_link, (label, uri)) in para_links.iter().enumerate() {
                        let link_node = struct_tree.add_elem(
                            elem_id,
                            StructRole::Link,
                            StructAttributes {
                                alt: Some(format!("{label} ({uri})")),
                                ..StructAttributes::default()
                            },
                        );
                        let link_mcid = struct_tree.alloc_mcid(link_node, page_idx);
                        let lx = page.margin_left + (idx_link as f64) * 90.0;
                        let ly = baseline_y - 12.0;
                        StructTreeBuilder::emit_marked_content_begin(
                            &mut page.stream,
                            &StructRole::Link,
                            link_mcid,
                        );
                        emit_pdf_text_line(&mut page.stream, "F1", 9.0, lx, ly, label);
                        StructTreeBuilder::emit_marked_content_end(&mut page.stream);
                        let lw =
                            (label.chars().count().max(4) as f64 * 5.0).min(page.content_width());
                        page.link_annots.push(PendingLinkAnnot {
                            rect: [lx, ly - 2.0, lx + lw, ly + 10.0],
                            uri: uri.clone(),
                            struct_node: link_node,
                        });
                    }

                    page.cursor_y -=
                        line_height + space_after + if para_links.is_empty() { 0.0 } else { 14.0 };
                }
            }

            // Emit block controls (Table, Picture, Equation)
            for run in &para.runs {
                let Some(ctrl) = &run.control else {
                    continue;
                };
                match ctrl {
                    InlineControl::Table(table) => {
                        emit_tagged_table(
                            table,
                            &mut pages,
                            &mut struct_tree,
                            doc_root,
                            (w, h, ml, mr, mt, mb),
                        );
                    }
                    InlineControl::Picture(pic) => {
                        let alt = if pic.alt_text.trim().is_empty() {
                            format!("Image {}", pic.bin_item_id)
                        } else {
                            pic.alt_text.clone()
                        };
                        let fig_h = pic.height.to_pt().clamp(24.0, 180.0);
                        let max_fig_w = pages
                            .last()
                            .map_or((w - ml - mr).max(36.0), TaggedPageBuf::content_width);
                        let fig_w = pic.width.to_pt().clamp(36.0, max_fig_w);
                        if pages.last().is_none_or(|p| p.cursor_y - fig_h < mb) {
                            pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
                        }
                        let page_idx = pages.len() - 1;
                        let page = &mut pages[page_idx];
                        let fig_id = struct_tree.add_elem(
                            doc_root,
                            StructRole::Figure,
                            StructAttributes {
                                alt: Some(alt.clone()),
                                ..StructAttributes::default()
                            },
                        );
                        let mcid = struct_tree.alloc_mcid(fig_id, page_idx);
                        let x = page.margin_left;
                        let y = page.cursor_y - fig_h;
                        StructTreeBuilder::emit_marked_content_begin(
                            &mut page.stream,
                            &StructRole::Figure,
                            mcid,
                        );
                        emit_pdf_stroked_rect(&mut page.stream, x, y, fig_w, fig_h, 0.5);
                        emit_pdf_text_line(
                            &mut page.stream,
                            "F1",
                            8.5,
                            x + 4.0,
                            y + fig_h * 0.5,
                            &alt,
                        );
                        StructTreeBuilder::emit_marked_content_end(&mut page.stream);
                        page.cursor_y = y - 6.0;
                    }
                    InlineControl::Equation(eq) => {
                        let eq_h = 22.0;
                        if pages.last().is_none_or(|p| p.cursor_y - eq_h < mb) {
                            pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
                        }
                        let page_idx = pages.len() - 1;
                        let page = &mut pages[page_idx];
                        let eq_id = struct_tree.add_elem(
                            doc_root,
                            StructRole::Formula,
                            StructAttributes {
                                alt: Some(eq.script.clone()),
                                actual_text: Some(eq.script.clone()),
                                ..StructAttributes::default()
                            },
                        );
                        let mcid = struct_tree.alloc_mcid(eq_id, page_idx);
                        let y = page.cursor_y - 14.0;
                        StructTreeBuilder::emit_marked_content_begin(
                            &mut page.stream,
                            &StructRole::Formula,
                            mcid,
                        );
                        emit_pdf_text_line(
                            &mut page.stream,
                            "F1",
                            10.0,
                            page.margin_left + 12.0,
                            y,
                            &eq.script,
                        );
                        StructTreeBuilder::emit_marked_content_end(&mut page.stream);
                        page.cursor_y -= eq_h;
                    }
                    _ => {}
                }
            }
        }
    }

    // Emit collected footnotes as `/Note` structure elements at the end of the last page.
    for (num, text) in &footnote_nodes {
        let Some(last) = pages.last() else {
            break;
        };
        let (w, h, ml, mr, mt, mb) = (
            last.width_pt,
            last.height_pt,
            last.margin_left,
            last.margin_right,
            last.margin_top,
            last.margin_bottom,
        );
        if last.cursor_y - 16.0 < mb {
            pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
        }
        let page_idx = pages.len() - 1;
        let page = &mut pages[page_idx];
        let note_id = struct_tree.add_elem(doc_root, StructRole::Note, StructAttributes::default());
        let mcid = struct_tree.alloc_mcid(note_id, page_idx);
        let note_line = format!("[{num}] {text}");
        let y = page.cursor_y - 10.0;
        StructTreeBuilder::emit_marked_content_begin(&mut page.stream, &StructRole::Note, mcid);
        emit_pdf_text_line(&mut page.stream, "F1", 8.5, page.margin_left, y, &note_line);
        StructTreeBuilder::emit_marked_content_end(&mut page.stream);
        page.cursor_y -= 14.0;
    }

    // Assemble PDF objects deterministically.
    let mut writer = PdfObjectWriter::with_capacity(32 + pages.len() * 4);
    let catalog_id = writer.reserve(); // 1
    let pages_id = writer.reserve(); // 2
    let f1_id = writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    let f2_id = writer.alloc(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );

    // Info dictionary (synchronized with XMP metadata per PDF/A-1b §6.7.3)
    let pdf_date = iso8601_to_pdf_date(&options.create_date);
    let mut info = String::from("<< ");
    let _ = write!(info, "/Title {} ", pdf_text_string(&title));
    if !author.is_empty() {
        let _ = write!(info, "/Author {} ", pdf_text_string(&author));
    }
    if !description.is_empty() {
        let _ = write!(info, "/Subject {} ", pdf_text_string(&description));
    }
    if !keywords.is_empty() {
        let _ = write!(info, "/Keywords {} ", pdf_text_string(&keywords));
    }
    let _ = write!(
        info,
        "/Creator {} /Producer {} /CreationDate ({pdf_date}) /ModDate ({pdf_date}) >>",
        pdf_text_string(&options.producer),
        pdf_text_string(&options.producer)
    );
    let info_id = writer.alloc(info.into_bytes());

    // Uncompressed XMP Metadata stream (ISO 19005-1 §6.7.2 requires no /Filter on XMP!)
    let xmp_bytes = build_xmp_packet(&xmp_meta);
    let xmp_dict = format!(
        "<< /Type /Metadata /Subtype /XML /Length {} >>",
        xmp_bytes.len()
    );
    let xmp_id = writer.alloc(build_stream_object(&xmp_dict, &xmp_bytes));

    // Embedded sRGB ICC v2 /OutputIntents (/S /GTS_PDFA1)
    let output_intent_id = options
        .pdfa_1b
        .then(|| emit_srgb_output_intent(&mut writer).1);

    // Pre-reserve Page object IDs
    let page_count = pages.len();
    let page_ids: Vec<u32> = (0..page_count).map(|_| writer.reserve()).collect();

    // Emit Link annotations and bind their OBJR keys into the StructTree before emitting StructTree.
    let mut page_annot_ids: Vec<Vec<u32>> = vec![Vec::new(); page_count];
    for (p_idx, page) in pages.iter().enumerate() {
        for link in &page.link_annots {
            let annot_id = writer.reserve();
            let sp_key =
                struct_tree.attach_annot_objr(link.struct_node, p_idx, annot_id, page_count);
            let [x1, y1, x2, y2] = link.rect;
            let mut a = String::with_capacity(192);
            a.push_str("<< /Type /Annot /Subtype /Link /Rect [");
            write_f2(&mut a, x1);
            a.push(' ');
            write_f2(&mut a, y1);
            a.push(' ');
            write_f2(&mut a, x2);
            a.push(' ');
            write_f2(&mut a, y2);
            let _ = write!(
                a,
                "] /Border [0 0 0] /F 4 /StructParent {sp_key} /A << /S /URI /URI {} >> >>",
                pdf_escape_literal(&link.uri)
            );
            writer.set(annot_id, a.into_bytes());
            page_annot_ids[p_idx].push(annot_id);
        }
    }

    // Emit Logical Structure Tree (/StructTreeRoot, /ParentTree, /RoleMap, /StructElem...)
    let struct_emission = struct_tree.emit_to_pdf(&mut writer, &page_ids);

    // Emit each page content stream & Page dictionary
    for (p_idx, page) in pages.iter().enumerate() {
        let content_id = if options.compress_streams {
            let comp = zlib_compress(page.stream.as_bytes());
            let dict = format!("<< /Filter /FlateDecode /Length {} >>", comp.len());
            writer.alloc(build_stream_object(&dict, &comp))
        } else {
            let dict = format!("<< /Length {} >>", page.stream.len());
            writer.alloc(build_stream_object(&dict, page.stream.as_bytes()))
        };

        let mut pg = String::with_capacity(256);
        let _ = write!(pg, "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 ");
        write_f2(&mut pg, page.width_pt);
        pg.push(' ');
        write_f2(&mut pg, page.height_pt);
        let _ = write!(
            pg,
            "] /Resources << /Font << /F1 {f1_id} 0 R /F2 {f2_id} 0 R >> >> /Contents {content_id} 0 R /StructParents {} /Tabs /S",
            struct_emission.page_struct_parents[p_idx]
        );
        if !page_annot_ids[p_idx].is_empty() {
            pg.push_str(" /Annots [");
            for (i, aid) in page_annot_ids[p_idx].iter().enumerate() {
                if i > 0 {
                    pg.push(' ');
                }
                let _ = write!(pg, "{aid} 0 R");
            }
            pg.push(']');
        }
        pg.push_str(" >>");
        writer.set(page_ids[p_idx], pg.into_bytes());
    }

    // Populate /Pages
    let mut kids = String::new();
    for (i, pid) in page_ids.iter().enumerate() {
        if i > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{pid} 0 R");
    }
    writer.set(
        pages_id,
        format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} >>").into_bytes(),
    );

    // Populate /Catalog
    let mut cat = format!(
        "<< /Type /Catalog /Pages {pages_id} 0 R /Lang {} /Metadata {xmp_id} 0 R /MarkInfo << /Marked true >> /ViewerPreferences << /DisplayDocTitle true >> /StructTreeRoot {} 0 R",
        pdf_escape_literal(&options.language),
        struct_emission.struct_tree_root_id
    );
    if let Some(oi_id) = output_intent_id {
        let _ = write!(cat, " /OutputIntents [{oi_id} 0 R]");
    }
    cat.push_str(" >>");
    writer.set(catalog_id, cat.into_bytes());

    let version = if options.pdfa_1b { "1.4" } else { "1.7" };
    let mut extra = BTreeMap::new();
    extra.insert("Info".to_string(), format!("{info_id} 0 R"));
    Ok(writer.finish(version, catalog_id, None, &extra, true))
}

fn detect_paragraph_role(
    para: &Paragraph,
    para_shape: Option<&crate::model::ParaShape>,
    font_size: f64,
    is_bold: bool,
) -> StructRole {
    if let Some(ps) = para_shape
        && ps.heading_kind == HeadingKind::Outline
    {
        return StructRole::heading(ps.heading_level.saturating_add(1));
    }
    if para.style_id > 0 && para.style_id <= 6 {
        return StructRole::heading(para.style_id as u8);
    }
    if is_bold && font_size >= 16.0 {
        return StructRole::H1;
    }
    if is_bold && font_size >= 13.5 {
        return StructRole::H2;
    }
    StructRole::P
}

fn emit_tagged_table(
    table: &Table,
    pages: &mut Vec<TaggedPageBuf>,
    struct_tree: &mut StructTreeBuilder,
    parent: StructNodeId,
    page_geom: (f64, f64, f64, f64, f64, f64),
) {
    let (w, h, ml, mr, mt, mb) = page_geom;
    let tbl_node = struct_tree.add_elem(parent, StructRole::Table, StructAttributes::default());

    for (r_idx, row) in table.rows.iter().enumerate() {
        let row_h = row
            .cells
            .iter()
            .map(|c| c.height.to_pt().max(18.0))
            .fold(18.0f64, f64::max)
            .min(96.0);

        if pages.last().is_none_or(|p| p.cursor_y - row_h < mb) {
            pages.push(TaggedPageBuf::new(w, h, ml, mr, mt, mb));
        }
        let page_idx = pages.len() - 1;
        let page = &mut pages[page_idx];
        let tr_node = struct_tree.add_elem(tbl_node, StructRole::TR, StructAttributes::default());

        let total_w = page.content_width();
        let fallback_cell_w = total_w / (row.cells.len().max(1) as f64);
        let mut cell_x = page.margin_left;
        let cell_y = page.cursor_y - row_h;

        for cell in &row.cells {
            let cw = cell.width.to_pt();
            let cw = if cw > 4.0 {
                cw.min(total_w)
            } else {
                fallback_cell_w
            };
            emit_tagged_table_cell(
                cell,
                r_idx == 0,
                cell_x,
                cell_y,
                cw,
                row_h,
                page_idx,
                page,
                struct_tree,
                tr_node,
            );
            cell_x += cw;
        }
        page.cursor_y = cell_y;
    }
    if let Some(page) = pages.last_mut() {
        page.cursor_y -= 6.0;
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_tagged_table_cell(
    cell: &TableCell,
    is_first_row: bool,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    page_idx: usize,
    page: &mut TaggedPageBuf,
    struct_tree: &mut StructTreeBuilder,
    tr_node: StructNodeId,
) {
    let is_header = cell.is_header || is_first_row;
    let role = if is_header {
        StructRole::TH
    } else {
        StructRole::TD
    };
    let attrs = StructAttributes {
        row_span: (cell.row_span > 1).then_some(cell.row_span),
        col_span: (cell.col_span > 1).then_some(cell.col_span),
        scope: is_header.then_some(TableHeaderScope::Column),
        ..StructAttributes::default()
    };
    let cell_node = struct_tree.add_elem(tr_node, role.clone(), attrs);
    let mcid = struct_tree.alloc_mcid(cell_node, page_idx);
    let text = cell.plain_text();
    let font_key = if is_header { "F2" } else { "F1" };

    StructTreeBuilder::emit_marked_content_begin(&mut page.stream, &role, mcid);
    emit_pdf_stroked_rect(&mut page.stream, x, y, w, h, 0.4);
    if !text.trim().is_empty() {
        emit_pdf_text_line(
            &mut page.stream,
            font_key,
            9.0,
            x + 3.0,
            y + h * 0.35,
            text.trim(),
        );
    }
    StructTreeBuilder::emit_marked_content_end(&mut page.stream);
}

/// Emit a simple PDF text drawing block (`BT /Fn size Tf x y Td (...) Tj ET`) with WinAnsi-safe ASCII fallback.
pub(crate) fn emit_pdf_text_line(
    out: &mut String,
    font_key: &str,
    size_pt: f64,
    x: f64,
    y: f64,
    text: &str,
) {
    let safe = sanitize_winansi_display(text);
    out.push_str("BT 0 0 0 rg /");
    out.push_str(font_key);
    out.push(' ');
    write_f2(out, size_pt);
    out.push_str(" Tf ");
    write_f2(out, x);
    out.push(' ');
    write_f2(out, y);
    out.push_str(" Td ");
    out.push_str(&pdf_escape_literal(&safe));
    out.push_str(" Tj ET\n");
}

pub(crate) fn emit_pdf_stroked_rect(out: &mut String, x: f64, y: f64, w: f64, h: f64, lw: f64) {
    out.push_str("q 0.2 0.2 0.2 RG ");
    write_f3(out, lw);
    out.push_str(" w ");
    write_f2(out, x);
    out.push(' ');
    write_f2(out, y);
    out.push(' ');
    write_f2(out, w);
    out.push(' ');
    write_f2(out, h);
    out.push_str(" re S Q\n");
}

fn sanitize_winansi_display(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if (0x20..=0x7E).contains(&(ch as u32)) {
            out.push(ch);
        } else if ch == '\t' || ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            // Deterministic printable representation for non-WinAnsi glyphs in Helvetica Type1 fallback
            let _ = write!(out, "U+{:04X}", ch as u32);
        }
    }
    out
}

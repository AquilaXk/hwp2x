//! `/EmbeddedFiles`, `/PageLabels`, `/ViewerPreferences`, and `/Trans` Slide Transitions Engine
//! (ISO 32000-1 §7.11, §12.2, §12.4.2, §12.4.4 & ISO 32000-2 §14.13).
//!
//! Capabilities:
//! - Balanced `/Names /EmbeddedFiles` name-tree builder with PDF 2.0 / PDF/A-3 `/AFRelationship`
//!   (`/Source`, `/Data`, `/Alternative`, `/Supplement`, `/FormData`, `/Schema`, etc.),
//!   FlateDecode compression, MD5 `/CheckSum` & `/Size` `/Params`, UTF-16BE `/UF` Unicode
//!   filenames, `/Catalog /AF` registration, and integrity-verified round-trip extraction
//! - Balanced `/PageLabels` number-tree builder supporting front-matter lowercase roman
//!   (`i, ii, iii`), uppercase roman (`I, II, III`), decimal (`1, 2, 3`), ISO 32000-1 repeated-letter
//!   alpha (`A..Z, AA..ZZ`), and prefixed sections (`A-1, A-2`, `부록-1`, `Cover`)
//! - Complete `/ViewerPreferences` dictionary (`Duplex`, `Direction /R2L` for vertical/RTL,
//!   `DisplayDocTitle`, `NonFullScreenPageMode`, `PrintScaling`, `PrintPageRange`, `NumCopies`,
//!   `Enforce`, window chrome flags)
//! - Complete `/Trans` slide transitions (`Split`, `Blinds`, `Box`, `Wipe`, `Dissolve`, `Glitter`,
//!   `Replace`, `Fly`, `Push`, `Cover`, `Uncover`, `Fade`) plus page `/Dur` auto-advance timing.

use super::{
    DEFAULT_TREE_LEAF_LIMIT, build_balanced_name_tree, build_balanced_number_tree,
    collect_name_tree_entries, collect_number_tree_entries, encode_pdf_text_bytes,
    format_pdf_ascii_fallback, normalize_pdf_date, pdf_obj_as_bool, sanitize_coord,
};
use crate::error::Result;
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_literal, pdf_escape_name, pdf_hex_string,
    pdf_text_string, serialize_pdf_obj, zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

/// Deterministic default PDF timestamp (`D:20260101000000Z`, 100% `wasm32`-safe).
pub const DEFAULT_INTERACTIVE_DATE: &str = "D:20260101000000Z";

// ============================================================================
// `/EmbeddedFiles` Attachment Name-Tree & PDF 2.0 / PDF/A-3 Associated Files
// ============================================================================

/// ISO 32000-2 §14.13 / ISO 19005-3 §6.8 `/AFRelationship` associated file relationship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AttachmentRelationship {
    /// Original editable source document (e.g., `.hwpx`, `.hwp`, `.hml`).
    #[default]
    Source,
    /// Structured data payload (e.g., `.json`, `.csv`, `.xml`, `.xlsx`).
    Data,
    /// Alternative rendering or textual representation of the document.
    Alternative,
    /// Supplemental material or appendix asset.
    Supplement,
    /// Encrypted payload wrapper (PDF 2.0).
    EncryptedPayload,
    /// Form data submission payload (PDF 2.0).
    FormData,
    /// Schema definition (e.g., XSD, JSON Schema, PDF 2.0).
    Schema,
    /// Unspecified relationship.
    Unspecified,
}

impl AttachmentRelationship {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Source => "Source",
            Self::Data => "Data",
            Self::Alternative => "Alternative",
            Self::Supplement => "Supplement",
            Self::EncryptedPayload => "EncryptedPayload",
            Self::FormData => "FormData",
            Self::Schema => "Schema",
            Self::Unspecified => "Unspecified",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "Source" => Some(Self::Source),
            "Data" => Some(Self::Data),
            "Alternative" => Some(Self::Alternative),
            "Supplement" => Some(Self::Supplement),
            "EncryptedPayload" => Some(Self::EncryptedPayload),
            "FormData" => Some(Self::FormData),
            "Schema" => Some(Self::Schema),
            "Unspecified" => Some(Self::Unspecified),
            _ => None,
        }
    }
}

/// Infer standard MIME type from a filename extension.
pub fn detect_mime_type(filename: &str) -> &'static str {
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "hwpx" => "application/haansofthwpx",
        "hwp" => "application/x-hwp",
        "hml" => "application/haansofthml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "xml" | "xsd" => "application/xml",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "html" | "htm" => "text/html",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}

/// Embedded file attachment specification for `/Names /EmbeddedFiles` and `/Catalog /AF`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedAttachment {
    /// Lookup key in the `/Names /EmbeddedFiles` name tree (defaults to `filename`).
    pub key: String,
    /// Display filename written to `/UF` (UTF-16BE BOM when non-ASCII) and ASCII fallback `/F`.
    pub filename: String,
    /// MIME media type written as escaped `/Subtype` on the `/EmbeddedFile` stream.
    pub mime_type: String,
    /// Optional human-readable description written to `/Desc`.
    pub description: Option<String>,
    /// PDF 2.0 / PDF/A-3 `/AFRelationship`.
    pub relationship: AttachmentRelationship,
    /// Raw uncompressed payload bytes.
    pub data: Vec<u8>,
    /// Apply FlateDecode (zlib) compression to the `/EmbeddedFile` stream (default `true`).
    pub compress: bool,
    /// Creation timestamp (`D:YYYYMMDDHHMMSSZ` or ISO-8601 normalized deterministically).
    pub creation_date: String,
    /// Modification timestamp (`D:YYYYMMDDHHMMSSZ` or ISO-8601 normalized deterministically).
    pub mod_date: String,
    /// Register this `/Filespec` in `/Catalog -> /AF [...]` as well as `/Names /EmbeddedFiles`.
    pub include_in_af: bool,
}

impl EmbeddedAttachment {
    /// Create a new attachment with auto-detected MIME type, Flate compression enabled,
    /// and deterministic default timestamps.
    pub fn new(
        filename: impl Into<String>,
        relationship: AttachmentRelationship,
        data: Vec<u8>,
    ) -> Self {
        let fname = filename.into();
        let mime = detect_mime_type(&fname).to_string();
        Self {
            key: fname.clone(),
            filename: fname,
            mime_type: mime,
            description: None,
            relationship,
            data,
            compress: true,
            creation_date: DEFAULT_INTERACTIVE_DATE.to_string(),
            mod_date: DEFAULT_INTERACTIVE_DATE.to_string(),
            include_in_af: true,
        }
    }

    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    pub fn with_mime_type(mut self, mime: impl Into<String>) -> Self {
        self.mime_type = mime.into();
        self
    }

    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    pub fn with_compression(mut self, compress: bool) -> Self {
        self.compress = compress;
        self
    }

    pub fn with_dates(
        mut self,
        creation_date: impl Into<String>,
        mod_date: impl Into<String>,
    ) -> Self {
        self.creation_date = normalize_pdf_date(&creation_date.into());
        self.mod_date = normalize_pdf_date(&mod_date.into());
        self
    }

    pub fn with_include_in_af(mut self, include: bool) -> Self {
        self.include_in_af = include;
        self
    }

    /// Compute the 16-byte MD5 `/CheckSum` digest over the uncompressed payload.
    pub fn md5_checksum(&self) -> [u8; 16] {
        md5(&self.data)
    }

    /// Verify uncompressed byte length and MD5 digest against expected values.
    pub fn verify_integrity(&self, expected_md5: &[u8; 16], expected_size: usize) -> bool {
        self.data.len() == expected_size && self.md5_checksum() == *expected_md5
    }
}

/// Result of emitting an [`EmbeddedFileRegistry`] into a [`PdfObjectWriter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedFileEmission {
    /// Indirect object ID of the balanced `/Names /EmbeddedFiles` name-tree root.
    pub name_tree_id: u32,
    /// Indirect object IDs of all emitted `/Type /Filespec` dictionaries.
    pub filespec_ids: Vec<u32>,
    /// Indirect object IDs flagged for `/Catalog -> /AF [...]`.
    pub af_refs: Vec<u32>,
    /// Sum of uncompressed payload bytes across all attachments.
    pub total_uncompressed_bytes: usize,
    /// Sum of stored stream bytes (after optional Flate compression).
    pub total_stored_bytes: usize,
}

/// Registry managing all embedded file attachments and balanced `/Names /EmbeddedFiles` emission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddedFileRegistry {
    attachments: Vec<EmbeddedAttachment>,
    pub max_leaf_size: usize,
}

impl Default for EmbeddedFileRegistry {
    fn default() -> Self {
        Self {
            attachments: Vec::new(),
            max_leaf_size: DEFAULT_TREE_LEAF_LIMIT,
        }
    }
}

impl EmbeddedFileRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_max_leaf_size(&mut self, max_leaf_size: usize) {
        self.max_leaf_size = max_leaf_size.max(2);
    }

    pub fn add(&mut self, attachment: EmbeddedAttachment) -> &mut Self {
        if let Some(existing) = self
            .attachments
            .iter_mut()
            .find(|a| a.key == attachment.key)
        {
            *existing = attachment;
        } else {
            self.attachments.push(attachment);
        }
        self
    }

    pub fn len(&self) -> usize {
        self.attachments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.attachments.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, EmbeddedAttachment> {
        self.attachments.iter()
    }

    /// Emit every attachment's `/EmbeddedFile` stream + `/Filespec` dictionary and build the
    /// balanced `/Names /EmbeddedFiles` name tree.
    pub fn emit(&self, writer: &mut PdfObjectWriter) -> Result<Option<EmbeddedFileEmission>> {
        if self.attachments.is_empty() {
            return Ok(None);
        }

        let mut tree_entries: Vec<(Vec<u8>, PdfObj)> = Vec::with_capacity(self.attachments.len());
        let mut filespec_ids = Vec::with_capacity(self.attachments.len());
        let mut af_refs = Vec::new();
        let mut total_uncompressed = 0usize;
        let mut total_stored = 0usize;

        for att in &self.attachments {
            let checksum = att.md5_checksum();
            total_uncompressed += att.data.len();

            let (stored_bytes, filter_clause) = if att.compress && !att.data.is_empty() {
                (zlib_compress(&att.data), "/Filter /FlateDecode ")
            } else {
                (att.data.clone(), "")
            };
            total_stored += stored_bytes.len();

            let subtype = pdf_escape_name(if att.mime_type.is_empty() {
                "application/octet-stream"
            } else {
                att.mime_type.as_str()
            });
            let cdate = normalize_pdf_date(&att.creation_date);
            let mdate = normalize_pdf_date(&att.mod_date);

            let ef_header = format!(
                "<< /Type /EmbeddedFile /Subtype /{subtype} {filter_clause}/Params << /Size {} /CheckSum {} /CreationDate {} /ModDate {} >> /Length {} >>",
                att.data.len(),
                pdf_hex_string(&checksum),
                pdf_escape_literal(&cdate),
                pdf_escape_literal(&mdate),
                stored_bytes.len()
            );
            let ef_stream_id = writer.alloc(build_stream_object(&ef_header, &stored_bytes));

            let ascii_f = format_pdf_ascii_fallback(&att.filename, "attachment.bin");
            let mut fs_str = format!(
                "<< /Type /Filespec /F {} /UF {} /AFRelationship /{} /EF << /F {ef_stream_id} 0 R /UF {ef_stream_id} 0 R >>",
                pdf_escape_literal(&ascii_f),
                pdf_text_string(&att.filename),
                att.relationship.as_pdf_name()
            );
            if let Some(ref desc) = att.description
                && !desc.is_empty()
            {
                let _ = write!(fs_str, " /Desc {}", pdf_text_string(desc));
            }
            fs_str.push_str(" >>");

            let fs_id = writer.alloc(fs_str.into_bytes());
            filespec_ids.push(fs_id);
            if att.include_in_af {
                af_refs.push(fs_id);
            }

            let key_str = if att.key.is_empty() {
                att.filename.as_str()
            } else {
                att.key.as_str()
            };
            tree_entries.push((encode_pdf_text_bytes(key_str, false), PdfObj::Ref(fs_id, 0)));
        }

        let name_tree_id = build_balanced_name_tree(writer, tree_entries, self.max_leaf_size);
        Ok(Some(EmbeddedFileEmission {
            name_tree_id,
            filespec_ids,
            af_refs,
            total_uncompressed_bytes: total_uncompressed,
            total_stored_bytes: total_stored,
        }))
    }
}

/// Extracted & verified embedded file returned by [`parse_embedded_files_from_pdf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEmbeddedAttachment {
    pub name_tree_key: Option<String>,
    pub filename: String,
    pub mime_type: Option<String>,
    pub relationship: Option<AttachmentRelationship>,
    pub description: Option<String>,
    pub is_compressed: bool,
    pub size_param: Option<usize>,
    pub checksum_md5: Option<[u8; 16]>,
    pub integrity_verified: bool,
    pub in_catalog_af: bool,
    pub data: Vec<u8>,
}

/// Extract and integrity-verify all embedded files from `/Catalog -> /Names -> /EmbeddedFiles`
/// and `/Catalog -> /AF` in a parsed [`PdfDocument`].
pub fn parse_embedded_files_from_pdf(doc: &PdfDocument) -> Result<Vec<ParsedEmbeddedAttachment>> {
    let Some(catalog) = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
    else {
        return Ok(Vec::new());
    };

    let mut af_id_set: HashSet<u32> = HashSet::new();
    let mut af_extra: Vec<PdfObj> = Vec::new();
    if let Some(af_arr) = catalog
        .get("AF")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for item in af_arr {
            if let Some((id, _)) = item.as_ref() {
                af_id_set.insert(id);
            }
            af_extra.push(item.clone());
        }
    }

    let mut ordered_specs: Vec<(Option<String>, PdfObj)> = Vec::new();
    let mut seen_ids: HashSet<u32> = HashSet::new();

    if let Some(ef_root) = catalog
        .get("Names")
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_dict)
        .and_then(|names| names.get("EmbeddedFiles"))
    {
        for (k_bytes, val) in collect_name_tree_entries(doc, ef_root) {
            if let Some((id, _)) = val.as_ref() {
                seen_ids.insert(id);
            }
            ordered_specs.push((Some(decode_pdf_text_string(&k_bytes)), val.clone()));
        }
    }

    for item in af_extra {
        let should_add = item.as_ref().is_none_or(|(id, _)| seen_ids.insert(id));
        if should_add {
            ordered_specs.push((None, item));
        }
    }

    let mut out = Vec::with_capacity(ordered_specs.len());
    for (tree_key, fs_ref) in ordered_specs {
        let fs_obj_id = fs_ref.as_ref().map(|(n, _)| n);
        let Some(fs_dict) = doc.resolve(&fs_ref).and_then(PdfObj::as_dict) else {
            continue;
        };

        let filename = fs_dict
            .get("UF")
            .or_else(|| fs_dict.get("F"))
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_bytes)
            .map(decode_pdf_text_string)
            .unwrap_or_default();
        let relationship = fs_dict
            .get("AFRelationship")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)
            .and_then(AttachmentRelationship::from_pdf_name);
        let description = fs_dict
            .get("Desc")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_bytes)
            .map(decode_pdf_text_string);

        let Some(ef_dict) = fs_dict
            .get("EF")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
        else {
            continue;
        };
        let Some(stream_ref) = ef_dict.get("UF").or_else(|| ef_dict.get("F")) else {
            continue;
        };
        let Some(stream_obj) = doc.resolve(stream_ref) else {
            continue;
        };
        let Some(stream_dict) = stream_obj.as_dict() else {
            continue;
        };

        let mime_type = stream_dict
            .get("Subtype")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)
            .map(str::to_string);
        let is_compressed = stream_dict.contains_key("Filter");
        let data = doc.decode_stream_obj(stream_obj)?;

        let params = stream_dict
            .get("Params")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict);
        let size_param = params
            .and_then(|p| p.get("Size"))
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64)
            .and_then(|n| usize::try_from(n).ok());
        let checksum_md5 = params
            .and_then(|p| p.get("CheckSum"))
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_bytes)
            .and_then(|b| {
                if b.len() == 16 {
                    let mut arr = [0u8; 16];
                    arr.copy_from_slice(b);
                    Some(arr)
                } else {
                    None
                }
            });

        let size_ok = size_param.is_some_and(|sz| sz == data.len());
        let md5_ok = checksum_md5.is_some_and(|expected| expected == md5(&data));

        out.push(ParsedEmbeddedAttachment {
            name_tree_key: tree_key,
            filename,
            mime_type,
            relationship,
            description,
            is_compressed,
            size_param,
            checksum_md5,
            integrity_verified: size_ok && md5_ok,
            in_catalog_af: fs_obj_id.is_some_and(|id| af_id_set.contains(&id)),
            data,
        });
    }

    Ok(out)
}

// ============================================================================
// `/PageLabels` Number-Tree Builder (ISO 32000-1 §12.4.2)
// ============================================================================

/// ISO 32000-1 Table 159 `/PageLabel` numbering style (`/S`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageLabelStyle {
    /// Decimal arabic numerals (`/D`: `1, 2, 3, ...`).
    #[default]
    Decimal,
    /// Uppercase roman numerals (`/R`: `I, II, III, IV, ...`).
    UpperRoman,
    /// Lowercase roman numerals (`/r`: `i, ii, iii, iv, ...`).
    LowerRoman,
    /// Uppercase letters (`/A`: `A..Z, AA..ZZ, AAA..ZZZ`).
    UpperAlpha,
    /// Lowercase letters (`/a`: `a..z, aa..zz, aaa..zzz`).
    LowerAlpha,
    /// Prefix only (no `/S` entry — renders only `/P`, e.g. `"Cover"`).
    PrefixOnly,
}

impl PageLabelStyle {
    pub const fn as_pdf_name(self) -> Option<&'static str> {
        match self {
            Self::Decimal => Some("D"),
            Self::UpperRoman => Some("R"),
            Self::LowerRoman => Some("r"),
            Self::UpperAlpha => Some("A"),
            Self::LowerAlpha => Some("a"),
            Self::PrefixOnly => None,
        }
    }

    pub fn from_pdf_name(name: Option<&str>) -> Self {
        match name {
            Some("D") => Self::Decimal,
            Some("R") => Self::UpperRoman,
            Some("r") => Self::LowerRoman,
            Some("A") => Self::UpperAlpha,
            Some("a") => Self::LowerAlpha,
            _ => Self::PrefixOnly,
        }
    }
}

/// Format a positive integer as a Roman numeral (`1..=3999`, uppercase or lowercase).
pub fn format_roman_numeral(num: u32, uppercase: bool) -> String {
    if num == 0 {
        return String::new();
    }
    if num > 3999 {
        return num.to_string();
    }
    const TABLE: &[(u32, &str)] = &[
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut rem = num;
    let mut out = String::with_capacity(16);
    for &(val, sym) in TABLE {
        while rem >= val {
            out.push_str(sym);
            rem -= val;
        }
    }
    if uppercase {
        out
    } else {
        out.to_ascii_lowercase()
    }
}

/// Format a positive integer per ISO 32000-1 §12.4.2 alphabetic page labeling:
/// `1..=26` → `A..Z`, `27..=52` → `AA..ZZ`, `53..=78` → `AAA..ZZZ`.
pub fn format_alpha_label(num: u32, uppercase: bool) -> String {
    if num == 0 {
        return String::new();
    }
    let zero_based = num - 1;
    let letter_idx = (zero_based % 26) as u8;
    let repeat_count = ((zero_based / 26) + 1) as usize;
    let base_char = if uppercase { b'A' } else { b'a' };
    let ch = (base_char + letter_idx) as char;
    std::iter::repeat_n(ch, repeat_count).collect()
}

/// Single contiguous page-labeling section starting at 0-based `start_page_index`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLabelRange {
    /// 0-based PDF page index where this numbering range begins.
    pub start_page_index: usize,
    /// Numbering style (`/S`).
    pub style: PageLabelStyle,
    /// Optional prefix prepended to every page label in this range (`/P`).
    pub prefix: Option<String>,
    /// Starting numeric value (`/St`, must be `>= 1`, default `1`).
    pub start_number: u32,
}

impl PageLabelRange {
    pub fn new(start_page_index: usize, style: PageLabelStyle) -> Self {
        Self {
            start_page_index,
            style,
            prefix: None,
            start_number: 1,
        }
    }

    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    pub fn with_start(mut self, start_number: u32) -> Self {
        self.start_number = start_number.max(1);
        self
    }

    /// Format the label string for a page at `offset_within_range` (`0` for the first page of this range).
    pub fn format_offset(&self, offset_within_range: usize) -> String {
        let num = self
            .start_number
            .max(1)
            .saturating_add(offset_within_range as u32);
        let prefix = self.prefix.as_deref().unwrap_or("");
        let suffix = match self.style {
            PageLabelStyle::Decimal => num.to_string(),
            PageLabelStyle::UpperRoman => format_roman_numeral(num, true),
            PageLabelStyle::LowerRoman => format_roman_numeral(num, false),
            PageLabelStyle::UpperAlpha => format_alpha_label(num, true),
            PageLabelStyle::LowerAlpha => format_alpha_label(num, false),
            PageLabelStyle::PrefixOnly => String::new(),
        };
        format!("{prefix}{suffix}")
    }

    /// Serialize this range into a PDF `/PageLabel` dictionary [`PdfObj::Dict`].
    pub fn to_pdf_obj(&self) -> PdfObj {
        let mut d = BTreeMap::new();
        d.insert("Type".to_string(), PdfObj::Name("PageLabel".to_string()));
        if let Some(style_name) = self.style.as_pdf_name() {
            d.insert("S".to_string(), PdfObj::Name(style_name.to_string()));
        }
        if let Some(ref pfx) = self.prefix
            && !pfx.is_empty()
        {
            d.insert(
                "P".to_string(),
                PdfObj::String(encode_pdf_text_bytes(pfx, false)),
            );
        }
        let st = self.start_number.max(1);
        if st != 1 {
            d.insert("St".to_string(), PdfObj::Int(i64::from(st)));
        }
        PdfObj::Dict(d)
    }

    /// Parse a `/PageLabel` dictionary back into a [`PageLabelRange`].
    pub fn from_pdf_dict(
        doc: &PdfDocument,
        start_page_index: usize,
        dict: &BTreeMap<String, PdfObj>,
    ) -> Self {
        let style = PageLabelStyle::from_pdf_name(
            dict.get("S")
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_name),
        );
        let prefix = dict
            .get("P")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_bytes)
            .map(decode_pdf_text_string);
        let start_number = dict
            .get("St")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1)
            .max(1);
        Self {
            start_page_index,
            style,
            prefix,
            start_number,
        }
    }
}

/// Balanced `/PageLabels` number-tree builder & page label formatter (ISO 32000-1 §12.4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageLabelTree {
    ranges: BTreeMap<usize, PageLabelRange>,
    pub max_leaf_size: usize,
}

impl Default for PageLabelTree {
    fn default() -> Self {
        Self {
            ranges: BTreeMap::new(),
            max_leaf_size: DEFAULT_TREE_LEAF_LIMIT,
        }
    }
}

impl PageLabelTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_max_leaf_size(&mut self, max_leaf_size: usize) {
        self.max_leaf_size = max_leaf_size.max(2);
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn ranges(&self) -> impl Iterator<Item = &PageLabelRange> {
        self.ranges.values()
    }

    pub fn add_range(&mut self, range: PageLabelRange) -> &mut Self {
        self.ranges.insert(range.start_page_index, range);
        self
    }

    /// Add a prefix-only label (e.g., `"Cover"` at page 0).
    pub fn add_cover(&mut self, start_page_index: usize, label: impl Into<String>) -> &mut Self {
        self.add_range(
            PageLabelRange::new(start_page_index, PageLabelStyle::PrefixOnly).with_prefix(label),
        )
    }

    /// Add lowercase Roman front-matter numbering (`i, ii, iii, ...`).
    pub fn add_front_matter_roman(&mut self, start_page_index: usize, start_num: u32) -> &mut Self {
        self.add_range(
            PageLabelRange::new(start_page_index, PageLabelStyle::LowerRoman).with_start(start_num),
        )
    }

    /// Add standard body decimal numbering (`1, 2, 3, ...`).
    pub fn add_body_decimal(&mut self, start_page_index: usize, start_num: u32) -> &mut Self {
        self.add_range(
            PageLabelRange::new(start_page_index, PageLabelStyle::Decimal).with_start(start_num),
        )
    }

    /// Add an appendix numbering range (e.g., prefix `"A-"` + `Decimal` → `A-1, A-2, ...`).
    pub fn add_appendix(
        &mut self,
        start_page_index: usize,
        prefix: impl Into<String>,
        style: PageLabelStyle,
        start_num: u32,
    ) -> &mut Self {
        self.add_range(
            PageLabelRange::new(start_page_index, style)
                .with_prefix(prefix)
                .with_start(start_num),
        )
    }

    /// Build a standard book/report numbering plan:
    /// optional Cover + lowercase roman front-matter (`i, ii, ...`) + decimal body (`1, 2, ...`)
    /// + optional appendix (`A-1, A-2, ...`).
    pub fn standard_book(
        has_cover: bool,
        front_matter_pages: usize,
        body_pages: usize,
        appendix_prefix: Option<&str>,
    ) -> Self {
        let mut tree = Self::new();
        let mut cursor = 0usize;
        if has_cover {
            tree.add_cover(0, "Cover");
            cursor = 1;
        }
        if front_matter_pages > 0 {
            tree.add_front_matter_roman(cursor, 1);
            cursor += front_matter_pages;
        }
        tree.add_body_decimal(cursor, 1);
        cursor += body_pages;
        if let Some(pfx) = appendix_prefix {
            tree.add_appendix(cursor, pfx, PageLabelStyle::Decimal, 1);
        }
        tree
    }

    /// Compute the formatted page label string for a 0-based `page_index`.
    pub fn format_label_for_page(&self, page_index: usize) -> String {
        if let Some((&start, range)) = self.ranges.range(..=page_index).next_back() {
            range.format_offset(page_index - start)
        } else {
            (page_index + 1).to_string()
        }
    }

    /// Compute formatted page labels for all `0..total_pages`.
    pub fn format_all_labels(&self, total_pages: usize) -> Vec<String> {
        (0..total_pages)
            .map(|p| self.format_label_for_page(p))
            .collect()
    }

    /// Emit the `/PageLabels` balanced number tree into `writer`.
    ///
    /// Per ISO 32000-1 §12.4.2, the number tree MUST always contain an entry for page index `0`;
    /// if the caller only registered later ranges, a default `0 -> Decimal(1)` range is prepended.
    pub fn emit(&self, writer: &mut PdfObjectWriter) -> Result<Option<u32>> {
        if self.ranges.is_empty() {
            return Ok(None);
        }
        let mut entries: Vec<(i64, PdfObj)> = Vec::with_capacity(self.ranges.len() + 1);
        if !self.ranges.contains_key(&0) {
            entries.push((
                0,
                PageLabelRange::new(0, PageLabelStyle::Decimal).to_pdf_obj(),
            ));
        }
        for (&start_idx, range) in &self.ranges {
            entries.push((start_idx as i64, range.to_pdf_obj()));
        }
        let root_id = build_balanced_number_tree(writer, entries, self.max_leaf_size);
        Ok(Some(root_id))
    }
}

/// Parse `/Catalog -> /PageLabels` back into a [`PageLabelTree`].
pub fn parse_page_labels_from_pdf(doc: &PdfDocument) -> Option<PageLabelTree> {
    let pl_root = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("PageLabels"))?;

    let entries = collect_number_tree_entries(doc, pl_root);
    if entries.is_empty() {
        return None;
    }

    let mut tree = PageLabelTree::new();
    for (page_idx, val) in entries {
        if let Ok(idx) = usize::try_from(page_idx)
            && let Some(dict) = doc.resolve(val).and_then(PdfObj::as_dict)
        {
            tree.add_range(PageLabelRange::from_pdf_dict(doc, idx, dict));
        }
    }
    Some(tree)
}

// ============================================================================
// `/ViewerPreferences` Dictionary (ISO 32000-1 §12.2 Table 150)
// ============================================================================

/// Predominant reading order for pages (`/Direction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ReadingDirection {
    /// Left-to-right binding/reading order (`/L2R`).
    #[default]
    L2R,
    /// Right-to-left binding/reading order (`/R2L`, for vertical Korean/CJK/Japanese or RTL scripts).
    R2L,
}

impl ReadingDirection {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::L2R => "L2R",
            Self::R2L => "R2L",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "L2R" => Some(Self::L2R),
            "R2L" => Some(Self::R2L),
            _ => None,
        }
    }
}

/// Paper handling option for printing (`/Duplex`, PDF 1.7+).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DuplexMode {
    Simplex,
    DuplexFlipShortEdge,
    DuplexFlipLongEdge,
}

impl DuplexMode {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Simplex => "Simplex",
            Self::DuplexFlipShortEdge => "DuplexFlipShortEdge",
            Self::DuplexFlipLongEdge => "DuplexFlipLongEdge",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "Simplex" => Some(Self::Simplex),
            "DuplexFlipShortEdge" => Some(Self::DuplexFlipShortEdge),
            "DuplexFlipLongEdge" => Some(Self::DuplexFlipLongEdge),
            _ => None,
        }
    }
}

/// Navigation panel mode upon exiting full-screen mode (`/NonFullScreenPageMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum NonFullScreenPageMode {
    #[default]
    UseNone,
    UseOutlines,
    UseThumbs,
    UseOC,
}

impl NonFullScreenPageMode {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::UseNone => "UseNone",
            Self::UseOutlines => "UseOutlines",
            Self::UseThumbs => "UseThumbs",
            Self::UseOC => "UseOC",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "UseNone" => Some(Self::UseNone),
            "UseOutlines" => Some(Self::UseOutlines),
            "UseThumbs" => Some(Self::UseThumbs),
            "UseOC" => Some(Self::UseOC),
            _ => None,
        }
    }
}

/// Print dialog page scaling preference (`/PrintScaling`, PDF 1.6+).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PrintScaling {
    None,
    #[default]
    AppDefault,
}

impl PrintScaling {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::AppDefault => "AppDefault",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "None" => Some(Self::None),
            "AppDefault" => Some(Self::AppDefault),
            _ => None,
        }
    }
}

/// Page boundary box reference for `/ViewArea`, `/ViewClip`, `/PrintArea`, `/PrintClip`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageBoundaryBox {
    MediaBox,
    CropBox,
    BleedBox,
    TrimBox,
    ArtBox,
}

impl PageBoundaryBox {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::MediaBox => "MediaBox",
            Self::CropBox => "CropBox",
            Self::BleedBox => "BleedBox",
            Self::TrimBox => "TrimBox",
            Self::ArtBox => "ArtBox",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "MediaBox" => Some(Self::MediaBox),
            "CropBox" => Some(Self::CropBox),
            "BleedBox" => Some(Self::BleedBox),
            "TrimBox" => Some(Self::TrimBox),
            "ArtBox" => Some(Self::ArtBox),
            _ => None,
        }
    }
}

/// Complete ISO 32000-1 Table 150 & PDF 2.0 `/ViewerPreferences` dictionary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerPreferences {
    pub hide_toolbar: bool,
    pub hide_menubar: bool,
    pub hide_window_ui: bool,
    pub fit_window: bool,
    pub center_window: bool,
    /// Display document `/Title` from metadata in window title bar (mandatory for PDF/UA-1).
    pub display_doc_title: bool,
    pub non_full_screen_page_mode: Option<NonFullScreenPageMode>,
    pub direction: Option<ReadingDirection>,
    pub view_area: Option<PageBoundaryBox>,
    pub view_clip: Option<PageBoundaryBox>,
    pub print_area: Option<PageBoundaryBox>,
    pub print_clip: Option<PageBoundaryBox>,
    pub print_scaling: Option<PrintScaling>,
    pub duplex: Option<DuplexMode>,
    pub pick_tray_by_pdf_size: Option<bool>,
    /// 1-based inclusive print page range pairs (`[(1, 4), (7, 10)]` → `[1 4 7 10]`).
    pub print_page_range: Vec<(u32, u32)>,
    /// Suggested print copy count (ISO 32000-1 Table 150 clamps to `1..=5`).
    pub num_copies: Option<u32>,
    /// PDF 2.0 `/Enforce` array of preference names (e.g., `["PrintScaling"]`).
    pub enforce: Vec<String>,
}

impl ViewerPreferences {
    pub fn new() -> Self {
        Self::default()
    }

    /// Preset for duplex-bound books & formal reports.
    pub fn book_duplex() -> Self {
        Self {
            display_doc_title: true,
            duplex: Some(DuplexMode::DuplexFlipLongEdge),
            non_full_screen_page_mode: Some(NonFullScreenPageMode::UseOutlines),
            direction: Some(ReadingDirection::L2R),
            ..Self::default()
        }
    }

    /// Preset for traditional vertical Korean/CJK or RTL right-bound books (`/Direction /R2L`).
    pub fn vertical_cjk_r2l() -> Self {
        Self {
            display_doc_title: true,
            direction: Some(ReadingDirection::R2L),
            duplex: Some(DuplexMode::DuplexFlipLongEdge),
            non_full_screen_page_mode: Some(NonFullScreenPageMode::UseOutlines),
            ..Self::default()
        }
    }

    /// Preset satisfying PDF/UA-1 accessibility requirements (`DisplayDocTitle true`).
    pub fn accessible_pdf_ua() -> Self {
        Self {
            display_doc_title: true,
            non_full_screen_page_mode: Some(NonFullScreenPageMode::UseOutlines),
            ..Self::default()
        }
    }

    /// Preset for kiosk / full-screen slide decks.
    pub fn presentation_kiosk() -> Self {
        Self {
            hide_toolbar: true,
            hide_menubar: true,
            hide_window_ui: true,
            fit_window: true,
            center_window: true,
            display_doc_title: true,
            non_full_screen_page_mode: Some(NonFullScreenPageMode::UseNone),
            ..Self::default()
        }
    }

    pub fn with_display_doc_title(mut self, enabled: bool) -> Self {
        self.display_doc_title = enabled;
        self
    }

    pub fn with_direction(mut self, dir: ReadingDirection) -> Self {
        self.direction = Some(dir);
        self
    }

    pub fn with_duplex(mut self, duplex: DuplexMode) -> Self {
        self.duplex = Some(duplex);
        self
    }

    pub fn with_non_full_screen_page_mode(mut self, mode: NonFullScreenPageMode) -> Self {
        self.non_full_screen_page_mode = Some(mode);
        self
    }

    pub fn with_print_scaling(mut self, scaling: PrintScaling) -> Self {
        self.print_scaling = Some(scaling);
        self
    }

    pub fn with_num_copies(mut self, copies: u32) -> Self {
        self.num_copies = Some(copies.clamp(1, 5));
        self
    }

    pub fn to_pdf_obj(&self) -> PdfObj {
        let mut d = BTreeMap::new();
        if self.hide_toolbar {
            d.insert("HideToolbar".to_string(), PdfObj::Bool(true));
        }
        if self.hide_menubar {
            d.insert("HideMenubar".to_string(), PdfObj::Bool(true));
        }
        if self.hide_window_ui {
            d.insert("HideWindowUI".to_string(), PdfObj::Bool(true));
        }
        if self.fit_window {
            d.insert("FitWindow".to_string(), PdfObj::Bool(true));
        }
        if self.center_window {
            d.insert("CenterWindow".to_string(), PdfObj::Bool(true));
        }
        if self.display_doc_title {
            d.insert("DisplayDocTitle".to_string(), PdfObj::Bool(true));
        }
        if let Some(mode) = self.non_full_screen_page_mode {
            d.insert(
                "NonFullScreenPageMode".to_string(),
                PdfObj::Name(mode.as_pdf_name().to_string()),
            );
        }
        if let Some(dir) = self.direction {
            d.insert(
                "Direction".to_string(),
                PdfObj::Name(dir.as_pdf_name().to_string()),
            );
        }
        if let Some(b) = self.view_area {
            d.insert(
                "ViewArea".to_string(),
                PdfObj::Name(b.as_pdf_name().to_string()),
            );
        }
        if let Some(b) = self.view_clip {
            d.insert(
                "ViewClip".to_string(),
                PdfObj::Name(b.as_pdf_name().to_string()),
            );
        }
        if let Some(b) = self.print_area {
            d.insert(
                "PrintArea".to_string(),
                PdfObj::Name(b.as_pdf_name().to_string()),
            );
        }
        if let Some(b) = self.print_clip {
            d.insert(
                "PrintClip".to_string(),
                PdfObj::Name(b.as_pdf_name().to_string()),
            );
        }
        if let Some(ps) = self.print_scaling {
            d.insert(
                "PrintScaling".to_string(),
                PdfObj::Name(ps.as_pdf_name().to_string()),
            );
        }
        if let Some(dup) = self.duplex {
            d.insert(
                "Duplex".to_string(),
                PdfObj::Name(dup.as_pdf_name().to_string()),
            );
        }
        if let Some(pick) = self.pick_tray_by_pdf_size {
            d.insert("PickTrayByPDFSize".to_string(), PdfObj::Bool(pick));
        }
        if !self.print_page_range.is_empty() {
            let mut arr = Vec::with_capacity(self.print_page_range.len() * 2);
            for &(start, end) in &self.print_page_range {
                let s = start.max(1);
                let e = end.max(s);
                arr.push(PdfObj::Int(i64::from(s)));
                arr.push(PdfObj::Int(i64::from(e)));
            }
            d.insert("PrintPageRange".to_string(), PdfObj::Array(arr));
        }
        if let Some(copies) = self.num_copies {
            d.insert(
                "NumCopies".to_string(),
                PdfObj::Int(i64::from(copies.clamp(1, 5))),
            );
        }
        if !self.enforce.is_empty() {
            d.insert(
                "Enforce".to_string(),
                PdfObj::Array(
                    self.enforce
                        .iter()
                        .map(|n| PdfObj::Name(n.clone()))
                        .collect(),
                ),
            );
        }
        PdfObj::Dict(d)
    }

    /// Allocate `/ViewerPreferences` as an indirect PDF dictionary in `writer`.
    pub fn emit(&self, writer: &mut PdfObjectWriter) -> u32 {
        writer.alloc(serialize_pdf_obj(&self.to_pdf_obj()))
    }
}

/// Parse `/Catalog -> /ViewerPreferences` from a [`PdfDocument`].
pub fn parse_viewer_preferences_from_pdf(doc: &PdfDocument) -> Option<ViewerPreferences> {
    let vp = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("ViewerPreferences"))
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)?;

    let get_bool = |key: &str| -> bool {
        vp.get(key)
            .and_then(|v| doc.resolve(v))
            .and_then(pdf_obj_as_bool)
            .unwrap_or(false)
    };
    let get_name = |key: &str| -> Option<&str> {
        vp.get(key)
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)
    };

    let print_page_range = vp
        .get("PrintPageRange")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .map(|arr| {
            arr.as_chunks::<2>()
                .0
                .iter()
                .filter_map(|pair| {
                    let s = u32::try_from(pair[0].as_i64()?).ok()?;
                    let e = u32::try_from(pair[1].as_i64()?).ok()?;
                    Some((s, e))
                })
                .collect()
        })
        .unwrap_or_default();

    let enforce = vp
        .get("Enforce")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| doc.resolve(e).and_then(PdfObj::as_name).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    Some(ViewerPreferences {
        hide_toolbar: get_bool("HideToolbar"),
        hide_menubar: get_bool("HideMenubar"),
        hide_window_ui: get_bool("HideWindowUI"),
        fit_window: get_bool("FitWindow"),
        center_window: get_bool("CenterWindow"),
        display_doc_title: get_bool("DisplayDocTitle"),
        non_full_screen_page_mode: get_name("NonFullScreenPageMode")
            .and_then(NonFullScreenPageMode::from_pdf_name),
        direction: get_name("Direction").and_then(ReadingDirection::from_pdf_name),
        view_area: get_name("ViewArea").and_then(PageBoundaryBox::from_pdf_name),
        view_clip: get_name("ViewClip").and_then(PageBoundaryBox::from_pdf_name),
        print_area: get_name("PrintArea").and_then(PageBoundaryBox::from_pdf_name),
        print_clip: get_name("PrintClip").and_then(PageBoundaryBox::from_pdf_name),
        print_scaling: get_name("PrintScaling").and_then(PrintScaling::from_pdf_name),
        duplex: get_name("Duplex").and_then(DuplexMode::from_pdf_name),
        pick_tray_by_pdf_size: vp
            .get("PickTrayByPDFSize")
            .and_then(|v| doc.resolve(v))
            .and_then(pdf_obj_as_bool),
        print_page_range,
        num_copies: vp
            .get("NumCopies")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64)
            .and_then(|n| u32::try_from(n).ok()),
        enforce,
    })
}

// ============================================================================
// `/Trans` Slide Transitions (ISO 32000-1 §12.4.4 Table 162)
// ============================================================================

/// ISO 32000-1 Table 162 slide transition style (`/S`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TransitionStyle {
    Split,
    Blinds,
    Box,
    Wipe,
    Dissolve,
    Glitter,
    #[default]
    Replace,
    Fly,
    Push,
    Cover,
    Uncover,
    Fade,
}

impl TransitionStyle {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Split => "Split",
            Self::Blinds => "Blinds",
            Self::Box => "Box",
            Self::Wipe => "Wipe",
            Self::Dissolve => "Dissolve",
            Self::Glitter => "Glitter",
            Self::Replace => "R",
            Self::Fly => "Fly",
            Self::Push => "Push",
            Self::Cover => "Cover",
            Self::Uncover => "Uncover",
            Self::Fade => "Fade",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "Split" => Some(Self::Split),
            "Blinds" => Some(Self::Blinds),
            "Box" => Some(Self::Box),
            "Wipe" => Some(Self::Wipe),
            "Dissolve" => Some(Self::Dissolve),
            "Glitter" => Some(Self::Glitter),
            "R" => Some(Self::Replace),
            "Fly" => Some(Self::Fly),
            "Push" => Some(Self::Push),
            "Cover" => Some(Self::Cover),
            "Uncover" => Some(Self::Uncover),
            "Fade" => Some(Self::Fade),
            _ => None,
        }
    }
}

/// Dimension axis (`/Dm`) for `Split` and `Blinds` transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionDimension {
    Horizontal,
    Vertical,
}

impl TransitionDimension {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Horizontal => "H",
            Self::Vertical => "V",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "H" => Some(Self::Horizontal),
            "V" => Some(Self::Vertical),
            _ => None,
        }
    }
}

/// Motion direction (`/M`) for `Split`, `Box`, and `Fly` transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionMotion {
    Inward,
    Outward,
}

impl TransitionMotion {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Inward => "I",
            Self::Outward => "O",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "I" => Some(Self::Inward),
            "O" => Some(Self::Outward),
            _ => None,
        }
    }
}

/// Movement direction (`/Di`) for `Wipe`, `Glitter`, `Fly`, `Cover`, `Uncover`, and `Push`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionDirection {
    /// 0° — Left to right.
    LeftToRight,
    /// 90° — Bottom to top (`Wipe` only).
    BottomToTop,
    /// 180° — Right to left (`Wipe` only).
    RightToLeft,
    /// 270° — Top to bottom.
    TopToBottom,
    /// 315° — Top-left to bottom-right (`Glitter` only).
    TopLeftToBottomRight,
    /// `/None` (`Fly` transition only, when `/SS != 1.0`).
    None,
}

impl TransitionDirection {
    pub fn to_pdf_obj(self) -> PdfObj {
        match self {
            Self::LeftToRight => PdfObj::Int(0),
            Self::BottomToTop => PdfObj::Int(90),
            Self::RightToLeft => PdfObj::Int(180),
            Self::TopToBottom => PdfObj::Int(270),
            Self::TopLeftToBottomRight => PdfObj::Int(315),
            Self::None => PdfObj::Name("None".to_string()),
        }
    }

    pub fn from_pdf_obj(obj: &PdfObj) -> Option<Self> {
        match obj {
            PdfObj::Int(0) => Some(Self::LeftToRight),
            PdfObj::Int(90) => Some(Self::BottomToTop),
            PdfObj::Int(180) => Some(Self::RightToLeft),
            PdfObj::Int(270) => Some(Self::TopToBottom),
            PdfObj::Int(315) => Some(Self::TopLeftToBottomRight),
            PdfObj::Name(n) if n == "None" => Some(Self::None),
            _ => None,
        }
    }
}

/// Complete ISO 32000-1 §12.4.4 Page `/Trans` slide transition specification (+ optional `/Dur`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageTransition {
    pub style: TransitionStyle,
    /// Duration of the transition effect in seconds (`/D`, default `1.0`).
    pub duration_secs: f64,
    /// Optional slide display duration before auto-advancing (page `/Dur` entry).
    pub display_duration_secs: Option<f64>,
    pub dimension: Option<TransitionDimension>,
    pub motion: Option<TransitionMotion>,
    pub direction: Option<TransitionDirection>,
    /// Starting/ending scale ratio for `Fly` transitions (`/SS`, default `1.0`).
    pub scale: Option<f64>,
    /// Opaque rectangular area flag for `Fly` transitions (`/B`).
    pub opaque_area: Option<bool>,
}

impl Default for PageTransition {
    fn default() -> Self {
        Self {
            style: TransitionStyle::Replace,
            duration_secs: 1.0,
            display_duration_secs: None,
            dimension: None,
            motion: None,
            direction: None,
            scale: None,
            opaque_area: None,
        }
    }
}

impl PageTransition {
    pub fn new(style: TransitionStyle, duration_secs: f64) -> Self {
        Self {
            style,
            duration_secs: sanitize_coord(duration_secs).max(0.0),
            ..Self::default()
        }
    }

    pub fn fade(duration_secs: f64) -> Self {
        Self::new(TransitionStyle::Fade, duration_secs)
    }

    pub fn dissolve(duration_secs: f64) -> Self {
        Self::new(TransitionStyle::Dissolve, duration_secs)
    }

    pub fn wipe_left(duration_secs: f64) -> Self {
        Self::new(TransitionStyle::Wipe, duration_secs)
            .with_direction(TransitionDirection::RightToLeft)
    }

    pub fn push_left(duration_secs: f64) -> Self {
        Self::new(TransitionStyle::Push, duration_secs)
            .with_direction(TransitionDirection::LeftToRight)
    }

    pub fn split_horizontal_out(duration_secs: f64) -> Self {
        Self::new(TransitionStyle::Split, duration_secs)
            .with_dimension(TransitionDimension::Horizontal)
            .with_motion(TransitionMotion::Outward)
    }

    pub fn fly_in(duration_secs: f64, scale: f64, opaque_area: bool) -> Self {
        Self {
            style: TransitionStyle::Fly,
            duration_secs: sanitize_coord(duration_secs).max(0.0),
            display_duration_secs: None,
            dimension: None,
            motion: Some(TransitionMotion::Inward),
            direction: Some(TransitionDirection::None),
            scale: Some(sanitize_coord(scale).max(0.01)),
            opaque_area: Some(opaque_area),
        }
    }

    pub fn with_display_duration(mut self, secs: f64) -> Self {
        self.display_duration_secs = Some(sanitize_coord(secs).max(0.0));
        self
    }

    pub fn with_dimension(mut self, dim: TransitionDimension) -> Self {
        self.dimension = Some(dim);
        self
    }

    pub fn with_motion(mut self, motion: TransitionMotion) -> Self {
        self.motion = Some(motion);
        self
    }

    pub fn with_direction(mut self, dir: TransitionDirection) -> Self {
        self.direction = Some(dir);
        self
    }

    pub fn to_pdf_obj(&self) -> PdfObj {
        let mut d = BTreeMap::new();
        d.insert("Type".to_string(), PdfObj::Name("Trans".to_string()));
        d.insert(
            "S".to_string(),
            PdfObj::Name(self.style.as_pdf_name().to_string()),
        );
        d.insert(
            "D".to_string(),
            PdfObj::Real(sanitize_coord(self.duration_secs).max(0.0)),
        );
        if let Some(dim) = self.dimension {
            d.insert(
                "Dm".to_string(),
                PdfObj::Name(dim.as_pdf_name().to_string()),
            );
        }
        if let Some(m) = self.motion {
            d.insert("M".to_string(), PdfObj::Name(m.as_pdf_name().to_string()));
        }
        if let Some(dir) = self.direction {
            d.insert("Di".to_string(), dir.to_pdf_obj());
        }
        if let Some(ss) = self.scale {
            d.insert("SS".to_string(), PdfObj::Real(sanitize_coord(ss).max(0.01)));
        }
        if let Some(b) = self.opaque_area {
            d.insert("B".to_string(), PdfObj::Bool(b));
        }
        PdfObj::Dict(d)
    }

    /// Allocate `/Trans` as an indirect PDF dictionary in `writer`.
    pub fn emit(&self, writer: &mut PdfObjectWriter) -> u32 {
        writer.alloc(serialize_pdf_obj(&self.to_pdf_obj()))
    }
}

/// Parse a page's `/Trans` dictionary (and optional `/Dur`) from a [`PdfDocument`].
pub fn parse_transition_from_dict(
    doc: &PdfDocument,
    page_dict: &BTreeMap<String, PdfObj>,
) -> Option<PageTransition> {
    let trans = page_dict
        .get("Trans")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)?;

    let style = trans
        .get("S")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .and_then(TransitionStyle::from_pdf_name)
        .unwrap_or(TransitionStyle::Replace);
    let duration_secs = trans
        .get("D")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64)
        .unwrap_or(1.0);
    let display_duration_secs = page_dict
        .get("Dur")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64);
    let dimension = trans
        .get("Dm")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .and_then(TransitionDimension::from_pdf_name);
    let motion = trans
        .get("M")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .and_then(TransitionMotion::from_pdf_name);
    let direction = trans
        .get("Di")
        .and_then(|v| doc.resolve(v))
        .and_then(TransitionDirection::from_pdf_obj);
    let scale = trans
        .get("SS")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_f64);
    let opaque_area = trans
        .get("B")
        .and_then(|v| doc.resolve(v))
        .and_then(pdf_obj_as_bool);

    Some(PageTransition {
        style,
        duration_secs,
        display_duration_secs,
        dimension,
        motion,
        direction,
        scale,
        opaque_area,
    })
}

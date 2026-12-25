//! Clean-Room Lossless HWP 5.0 Binary Serializer (`FileHeader`, `DocInfo`, `BodyText`/`ViewText`,
//! `\x05HwpSummaryInformation`, `PrvText`, `PrvImage`, `BinData`, and Hancom contract streams).
//!
//! 100% deterministic and WASM-safe (zero `SystemTime::now()` calls).

pub mod docinfo;
pub mod section;
pub mod shapes;

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataBytes, BinDataCompression, Document, DocumentLossless, DocumentVersion, FileHeader,
    PreviewImageFormat, SummaryInformation,
};
use crate::parser::hwp5::crypto;
use crate::serializer::cfb_writer::CleanCfbWriter;
use flate2::Compression;
use flate2::write::DeflateEncoder;
use std::io::Write;

/// Canonical HWP 5.0 Record Tag IDs (`DocInfo` `0x10..=0x61` and `BodyText` `0x42..=0x6F`).
///
/// Enforces the spec-accurate mapping:
/// - `86 (0x56) = SHAPE_COMPONENT_CONTAINER`
/// - `87 (0x57) = CTRL_DATA`
/// - `88 (0x58) = EQEDIT`
pub mod tags {
    // ── DocInfo Tags (0x10..=0x20, 0x5C, 0x5E, 0x60, 0x61) ──
    pub const DOCUMENT_PROPERTIES: u16 = 0x10; // 16
    pub const ID_MAPPINGS: u16 = 0x11; // 17
    pub const BIN_DATA: u16 = 0x12; // 18
    pub const FACE_NAME: u16 = 0x13; // 19
    pub const BORDER_FILL: u16 = 0x14; // 20
    pub const CHAR_SHAPE: u16 = 0x15; // 21
    pub const TAB_DEF: u16 = 0x16; // 22
    pub const NUMBERING: u16 = 0x17; // 23
    pub const BULLET: u16 = 0x18; // 24
    pub const PARA_SHAPE: u16 = 0x19; // 25
    pub const STYLE: u16 = 0x1A; // 26
    pub const DOC_DATA: u16 = 0x1B; // 27
    pub const DISTRIBUTE_DOC_DATA: u16 = 0x1C; // 28
    pub const COMPATIBLE_DOCUMENT: u16 = 0x1E; // 30
    pub const LAYOUT_COMPATIBILITY: u16 = 0x1F; // 31
    pub const TRACKCHANGE_CONFIG: u16 = 0x20; // 32
    pub const MEMO_SHAPE: u16 = 0x5C; // 92
    pub const FORBIDDEN_CHAR: u16 = 0x5E; // 94
    pub const TRACK_CHANGE: u16 = 0x60; // 96
    pub const TRACK_CHANGE_AUTHOR: u16 = 0x61; // 97

    // ── BodyText Tags (0x42..=0x63) ──
    pub const PARA_HEADER: u16 = 0x42; // 66
    pub const PARA_TEXT: u16 = 0x43; // 67
    pub const PARA_CHAR_SHAPE: u16 = 0x44; // 68
    pub const PARA_LINE_SEG: u16 = 0x45; // 69
    pub const PARA_RANGE_TAG: u16 = 0x46; // 70
    pub const CTRL_HEADER: u16 = 0x47; // 71
    pub const LIST_HEADER: u16 = 0x48; // 72
    pub const PAGE_DEF: u16 = 0x49; // 73
    pub const FOOTNOTE_SHAPE: u16 = 0x4A; // 74
    pub const PAGE_BORDER_FILL: u16 = 0x4B; // 75
    pub const SHAPE_COMPONENT: u16 = 0x4C; // 76
    pub const TABLE: u16 = 0x4D; // 77
    pub const SHAPE_COMPONENT_LINE: u16 = 0x4E; // 78
    pub const SHAPE_COMPONENT_RECTANGLE: u16 = 0x4F; // 79
    pub const SHAPE_COMPONENT_ELLIPSE: u16 = 0x50; // 80
    pub const SHAPE_COMPONENT_ARC: u16 = 0x51; // 81
    pub const SHAPE_COMPONENT_POLYGON: u16 = 0x52; // 82
    pub const SHAPE_COMPONENT_CURVE: u16 = 0x53; // 83
    pub const SHAPE_COMPONENT_OLE: u16 = 0x54; // 84
    pub const SHAPE_COMPONENT_PICTURE: u16 = 0x55; // 85
    pub const SHAPE_COMPONENT_CONTAINER: u16 = 0x56; // 86
    pub const CTRL_DATA: u16 = 0x57; // 87
    pub const EQEDIT: u16 = 0x58; // 88
    pub const LINE_NUMBER_SHAPE: u16 = 0x59; // 89
    pub const SHAPE_COMPONENT_TEXTART: u16 = 0x5A; // 90
    pub const FORM_OBJECT: u16 = 0x5B; // 91
    pub const MEMO_LIST: u16 = 0x5D; // 93
    pub const CHART_DATA: u16 = 0x5F; // 95
    pub const VIDEO_DATA: u16 = 0x62; // 98
    pub const SHAPE_COMPONENT_UNKNOWN: u16 = 0x63; // 99
}

/// Options controlling HWP 5.0 binary serialization.
#[derive(Debug, Clone)]
pub struct Hwp5SerializeOptions {
    /// Raw-deflate compress `DocInfo`, `BodyText/Section*`, and eligible `BinData/*`.
    pub compress: bool,
    /// Emit AES-128-ECB encrypted `/ViewText/Section*` distribution document.
    pub distribution: bool,
    /// Emit `\x05HwpSummaryInformation` OLE2 PropertySet stream.
    pub emit_summary_info: bool,
    /// Emit `PrvText` UTF-16LE preview stream.
    pub emit_preview_text: bool,
    /// Emit Hancom contract streams (`DocOptions/_LinkDoc`, `Scripts/DefaultJScript`, `Scripts/JScriptVersion`)
    /// when missing from `extra_streams`.
    pub emit_contract_streams: bool,
    /// Honor untouched-stream `DocInfoSeal` / `SectionSeal` passthrough when digest matches.
    pub use_seals: bool,
    /// Optional explicit HWP 5.0 version override (e.g., 5.0.5.0 or 5.1.0.1).
    pub version_override: Option<DocumentVersion>,
}

impl Default for Hwp5SerializeOptions {
    fn default() -> Self {
        Self {
            compress: true,
            distribution: false,
            emit_summary_info: true,
            emit_preview_text: true,
            emit_contract_streams: true,
            use_seals: true,
            version_override: None,
        }
    }
}

/// Serialize a `Document` IR into a compliant compressed HWP 5.0 OLE2 CFB binary.
pub fn serialize_hwp5(doc: &Document) -> Result<Vec<u8>> {
    serialize_hwp5_with_options(doc, &Hwp5SerializeOptions::default())
}

/// Serialize a `Document` IR into a distribution-encrypted HWP 5.0 binary (`/ViewText/Section*`).
pub fn serialize_hwp5_distribution(doc: &Document) -> Result<Vec<u8>> {
    let opts = Hwp5SerializeOptions {
        distribution: true,
        ..Hwp5SerializeOptions::default()
    };
    serialize_hwp5_with_options(doc, &opts)
}

/// Serialize a `Document` IR into HWP 5.0 binary using explicit options.
pub fn serialize_hwp5_with_options(doc: &Document, opts: &Hwp5SerializeOptions) -> Result<Vec<u8>> {
    serialize_hwp5_core(doc, None, opts)
}

/// Serialize a complete `DocumentLossless` envelope into a lossless HWP 5.0 binary.
pub fn serialize_hwp5_lossless(
    lossless: &DocumentLossless,
    opts: &Hwp5SerializeOptions,
) -> Result<Vec<u8>> {
    serialize_hwp5_core(&lossless.document, Some(lossless), opts)
}

fn serialize_hwp5_core(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    opts: &Hwp5SerializeOptions,
) -> Result<Vec<u8>> {
    let mut comp = CleanCfbWriter::new();

    // 1. FileHeader (256 bytes, uncompressed)
    let file_header_bytes = encode_file_header(doc, lossless, opts);
    comp.write_stream("/FileHeader", file_header_bytes.to_vec());

    // 2. DocInfo stream
    let doc_info_raw = docinfo::encode_doc_info(doc, lossless, opts.use_seals);
    let doc_info_bytes = if opts.compress {
        compress_raw_deflate(&doc_info_raw)?
    } else {
        doc_info_raw
    };
    comp.write_stream("/DocInfo", doc_info_bytes);

    // 3. BodyText/Section* or ViewText/Section*
    let storage = if opts.distribution {
        "/ViewText"
    } else {
        "/BodyText"
    };
    comp.create_storage(storage);
    let section_count = doc.sections.len().max(1);
    let fallback_sec = crate::model::Section::new(0);
    for idx in 0..section_count {
        let sec = doc.sections.get(idx).unwrap_or(&fallback_sec);
        let sec_def = lossless.and_then(|l| l.section_defs.get(&idx));
        let sec_raw = section::encode_section(sec, idx, sec_def, lossless, opts.use_seals);
        let sec_encoded = if opts.compress {
            compress_raw_deflate(&sec_raw)?
        } else {
            sec_raw
        };
        let final_bytes = if opts.distribution {
            let seed = 0x1234_5678u32.wrapping_add(idx as u32);
            let key = *b"HWP2X_CLEANRM_16";
            crypto::encrypt_distribution_stream(&sec_encoded, seed, key)?
        } else {
            sec_encoded
        };
        comp.write_stream(&format!("{storage}/Section{idx}"), final_bytes);
    }

    // 4. BinData/*
    let rich_bins = lossless.map(|l| l.doc_info_ext.rich_bin_data.as_slice());
    if let Some(rbins) = rich_bins.filter(|b| !b.is_empty()) {
        comp.create_storage("/BinData");
        for (idx, item) in rbins.iter().enumerate() {
            let raw = match &item.bytes {
                BinDataBytes::Loaded(b) => b.as_slice(),
                BinDataBytes::LazyZipEntry { .. } => &[],
            };
            let should_compress = match item.compression {
                BinDataCompression::Compress => true,
                BinDataCompression::NoCompress => false,
                BinDataCompression::Default => {
                    opts.compress && !is_precompressed_ext(&item.extension)
                }
            };
            let payload = if should_compress {
                compress_raw_deflate(raw)?
            } else {
                raw.to_vec()
            };
            let sid = if item.storage_id > 0 {
                item.storage_id
            } else if item.id > 0 {
                item.id
            } else {
                (idx + 1) as u16
            };
            let ext = if item.extension.is_empty() {
                "bin"
            } else {
                item.extension.as_str()
            };
            comp.write_stream(&format!("/BinData/BIN{sid:04X}.{ext}"), payload);
        }
    } else if !doc.doc_info.bin_data.is_empty() {
        comp.create_storage("/BinData");
        for (idx, item) in doc.doc_info.bin_data.iter().enumerate() {
            let payload = if opts.compress {
                compress_raw_deflate(&item.data)?
            } else {
                item.data.clone()
            };
            let stream_name = if item.name.is_empty() {
                let sid = if item.id > 0 {
                    item.id
                } else {
                    (idx + 1) as u16
                };
                format!("BIN{sid:04X}.{}", item.ext)
            } else {
                item.name.clone()
            };
            comp.write_stream(&format!("/BinData/{stream_name}"), payload);
        }
    }

    // 5. \x05HwpSummaryInformation
    if opts.emit_summary_info {
        let sum_bytes =
            if let Some(raw_ole) = lossless.and_then(|l| l.summary_info.raw_ole_props.as_ref()) {
                raw_ole.clone()
            } else {
                let summary = lossless
                    .map(|l| l.summary_info.clone())
                    .unwrap_or_else(|| SummaryInformation::from(&doc.summary));
                encode_summary_information(&summary)
            };
        comp.write_stream("/\x05HwpSummaryInformation", sum_bytes);
    }

    // 6. PrvText & PrvImage
    if opts.emit_preview_text {
        let prv_text = lossless
            .and_then(|l| l.preview.as_ref())
            .and_then(|p| p.text.clone())
            .unwrap_or_else(|| extract_preview_text(doc));
        comp.write_stream("/PrvText", encode_utf16le(&prv_text));
    }
    if let Some(img) = lossless
        .and_then(|l| l.preview.as_ref())
        .and_then(|p| p.image.as_ref())
        && !img.data.is_empty()
    {
        let _ = PreviewImageFormat::detect(&img.data);
        comp.write_stream("/PrvImage", img.data.clone());
    }

    // 7. Extra preserved streams (DocOptions/*, Scripts/*, etc.) + Hancom contract stubs
    let mut has_link_doc = false;
    let mut has_default_jscript = false;
    let mut has_jscript_version = false;
    if let Some(l) = lossless {
        for (path, bytes) in &l.preservation.extra_streams {
            let norm = if path.starts_with('/') {
                path.clone()
            } else {
                format!("/{path}")
            };
            if norm.eq_ignore_ascii_case("/DocOptions/_LinkDoc") {
                has_link_doc = true;
            } else if norm.eq_ignore_ascii_case("/Scripts/DefaultJScript") {
                has_default_jscript = true;
            } else if norm.eq_ignore_ascii_case("/Scripts/JScriptVersion") {
                has_jscript_version = true;
            }
            comp.write_stream(&norm, bytes.clone());
        }
    }
    if opts.emit_contract_streams {
        if !has_link_doc {
            comp.create_storage("/DocOptions");
            comp.write_stream("/DocOptions/_LinkDoc", default_link_doc_stub());
        }
        if !has_jscript_version {
            comp.create_storage("/Scripts");
            comp.write_stream("/Scripts/JScriptVersion", default_jscript_version_stub());
        }
        if !has_default_jscript {
            comp.create_storage("/Scripts");
            comp.write_stream("/Scripts/DefaultJScript", default_jscript_stub());
        }
    }

    comp.finish()
}

fn encode_file_header(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    opts: &Hwp5SerializeOptions,
) -> [u8; 256] {
    let mut buf = [0u8; 256];
    if let Some(raw) = lossless.and_then(|l| l.file_header.raw_data.as_ref())
        && raw.len() == 256
    {
        buf.copy_from_slice(raw);
    }

    // Signature: "HWP Document File" padded to 32 bytes
    buf[0..32].fill(0);
    let sig = b"HWP Document File";
    buf[0..sig.len()].copy_from_slice(sig);

    let default_ver = if let Some(l) = lossless
        && l.file_header.version.major == 5
    {
        l.file_header.version
    } else if doc.version.major == 5 {
        doc.version
    } else {
        DocumentVersion {
            major: 5,
            minor: 1,
            build: 0,
            revision: 1,
        }
    };
    let ver = opts.version_override.unwrap_or(default_ver);
    // Version wire layout: [revision, build, minor, major]
    buf[32] = ver.revision;
    buf[33] = ver.build;
    buf[34] = ver.minor;
    buf[35] = ver.major;

    let mut flags = lossless.map(|l| l.file_header.flags).unwrap_or(0);
    if opts.compress {
        flags |= FileHeader::FLAG_COMPRESSED;
    } else {
        flags &= !FileHeader::FLAG_COMPRESSED;
    }
    if opts.distribution {
        flags |= FileHeader::FLAG_DISTRIBUTION;
    } else {
        flags &= !FileHeader::FLAG_DISTRIBUTION;
    }
    if opts.emit_contract_streams {
        flags |= FileHeader::FLAG_SCRIPT;
    }
    if lossless.is_some_and(|l| !l.doc_info_ext.track_changes.is_empty()) {
        flags |= FileHeader::FLAG_TRACK_CHANGES;
    }
    buf[36..40].copy_from_slice(&flags.to_le_bytes());

    let license_flags = lossless.map(|l| l.file_header.license_flags).unwrap_or(0);
    buf[40..44].copy_from_slice(&license_flags.to_le_bytes());
    let encrypt_version = lossless.map(|l| l.file_header.encrypt_version).unwrap_or(0);
    buf[44..48].copy_from_slice(&encrypt_version.to_le_bytes());
    buf[48] = lossless.map(|l| l.file_header.kogl_country).unwrap_or(0);

    buf
}

fn is_precompressed_ext(ext: &str) -> bool {
    matches!(
        ext.trim().to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "webp"
    )
}

/// Write a framed HWP 5.0 tagged binary record (4B header + optional 4B extended size + payload).
pub(crate) fn write_record(out: &mut Vec<u8>, tag_id: u16, level: u16, data: &[u8]) {
    let len = data.len() as u32;
    let size_field = if len < 0xFFF { len } else { 0xFFF };
    let header: u32 = (u32::from(tag_id) & 0x3FF)
        | ((u32::from(level) & 0x3FF) << 10)
        | ((size_field & 0xFFF) << 20);
    out.extend_from_slice(&header.to_le_bytes());
    if len >= 0xFFF {
        out.extend_from_slice(&len.to_le_bytes());
    }
    out.extend_from_slice(data);
}

/// Encode a UTF-8 string into UTF-16LE bytes.
pub(crate) fn encode_utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Write a length-prefixed (`u16` WCHAR count) UTF-16LE string (`WCHAR[len]`).
pub(crate) fn write_wstring(out: &mut Vec<u8>, s: &str) {
    let u16s: Vec<u16> = s.encode_utf16().collect();
    let count = u16s.len().min(u16::MAX as usize) as u16;
    out.extend_from_slice(&count.to_le_bytes());
    for u in u16s.into_iter().take(count as usize) {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

/// Raw-deflate compress bytes (no zlib header, deterministic level 6).
pub(crate) fn compress_raw_deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("deflate write failed: {e}")))?;
    enc.finish()
        .map_err(|e| Hwp2xError::InvalidFormat(format!("deflate finish failed: {e}")))
}

/// Extract plain-text preview (up to 1024 Unicode scalars) for `PrvText`.
pub(crate) fn extract_preview_text(doc: &Document) -> String {
    let mut out = String::new();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            let pt = p.plain_text();
            if !pt.is_empty() {
                if !out.is_empty() {
                    out.push_str("\r\n");
                }
                out.push_str(&pt);
                if out.chars().count() >= 1024 {
                    return out.chars().take(1024).collect();
                }
            }
        }
    }
    out
}

/// Deterministic OLE2 PropertySet stream for `\x05HwpSummaryInformation`.
///
/// Uses UTF-16LE `VT_LPWSTR` (0x001F) properties with codepage 1200 so Korean/Unicode
/// metadata round-trips losslessly with zero OS locale or clock dependency.
pub(crate) fn encode_summary_information(summary: &SummaryInformation) -> Vec<u8> {
    // FMTID_SummaryInformation: {F29F85E0-4FF9-1068-AB91-08002B27B3D9}
    const FMTID_SUMMARY: [u8; 16] = [
        0xE0, 0x85, 0x9F, 0xF2, 0xF9, 0x4F, 0x68, 0x10, 0xAB, 0x91, 0x08, 0x00, 0x2B, 0x27, 0xB3,
        0xD9,
    ];
    const VT_I2: u32 = 0x0002;
    const VT_LPWSTR: u32 = 0x001F;

    let mut props: Vec<(u32, Vec<u8>)> = Vec::new();
    // PID_CODEPAGE = 1 -> UTF-16LE (1200)
    let mut cp_val = Vec::with_capacity(8);
    cp_val.extend_from_slice(&VT_I2.to_le_bytes());
    cp_val.extend_from_slice(&1200u16.to_le_bytes());
    cp_val.extend_from_slice(&0u16.to_le_bytes());
    props.push((1, cp_val));

    let push_wstr = |props: &mut Vec<(u32, Vec<u8>)>, pid: u32, s: &str| {
        if s.is_empty() {
            return;
        }
        let mut units: Vec<u16> = s.encode_utf16().collect();
        units.push(0); // NUL terminator
        let mut val = Vec::with_capacity(8 + units.len() * 2 + 4);
        val.extend_from_slice(&VT_LPWSTR.to_le_bytes());
        val.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in units {
            val.extend_from_slice(&u.to_le_bytes());
        }
        while val.len() % 4 != 0 {
            val.push(0);
        }
        props.push((pid, val));
    };

    push_wstr(&mut props, 2, &summary.title); // PIDSI_TITLE
    push_wstr(&mut props, 3, &summary.subject); // PIDSI_SUBJECT
    push_wstr(&mut props, 4, &summary.author); // PIDSI_AUTHOR
    push_wstr(&mut props, 5, &summary.keywords); // PIDSI_KEYWORDS
    push_wstr(&mut props, 6, &summary.comments); // PIDSI_COMMENTS
    push_wstr(&mut props, 8, &summary.last_saved_by); // PIDSI_LASTAUTHOR
    push_wstr(&mut props, 9, &summary.revision); // PIDSI_REVNUMBER
    push_wstr(&mut props, 18, "hwp2x"); // PIDSI_APPNAME

    // Build PropertySet section body
    let header_len = 8 + props.len() * 8; // size(4) + count(4) + [pid(4), offset(4)]*N
    let mut offsets = Vec::with_capacity(props.len());
    let mut cur_off = header_len as u32;
    for (_, val) in &props {
        offsets.push(cur_off);
        cur_off += val.len() as u32;
    }

    let mut section = Vec::with_capacity(cur_off as usize);
    section.extend_from_slice(&cur_off.to_le_bytes()); // Section Size
    section.extend_from_slice(&(props.len() as u32).to_le_bytes()); // Property Count
    for ((pid, _), off) in props.iter().zip(offsets.iter()) {
        section.extend_from_slice(&pid.to_le_bytes());
        section.extend_from_slice(&off.to_le_bytes());
    }
    for (_, val) in &props {
        section.extend_from_slice(val);
    }

    // PropertySetStream header (48 bytes)
    let mut out = Vec::with_capacity(48 + section.len());
    out.extend_from_slice(&0xFFFEu16.to_le_bytes()); // ByteOrder
    out.extend_from_slice(&0u16.to_le_bytes()); // Version 0
    out.extend_from_slice(&0x0002_0005u32.to_le_bytes()); // SystemIdentifier (Win32)
    out.extend_from_slice(&[0u8; 16]); // CLSID
    out.extend_from_slice(&1u32.to_le_bytes()); // NumPropertySets = 1
    out.extend_from_slice(&FMTID_SUMMARY); // FMTID0
    out.extend_from_slice(&48u32.to_le_bytes()); // Offset0 = 48
    out.extend_from_slice(&section);
    out
}

fn default_link_doc_stub() -> Vec<u8> {
    // Minimal deterministic Hancom DocOptions/_LinkDoc stub (4 zero bytes).
    vec![0u8; 4]
}

fn default_jscript_version_stub() -> Vec<u8> {
    // Standard 8-byte JScriptVersion stub (1, 0).
    let mut out = Vec::with_capacity(8);
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn default_jscript_stub() -> Vec<u8> {
    // Non-executable empty Hancom DefaultJScript contract stream (UTF-16LE header/body lengths = 0).
    vec![0u8; 16]
}

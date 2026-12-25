//! Zero-copy deep binary & XML format/version fingerprinter.
//!
//! Performs fast bounded O(1) magic and container-structure checks to identify:
//! - **HWP 5.0** (`5.0.0.x`..`5.1.x`) with all 18 `FileHeader` flags, license flags, and encrypt version
//! - **HWP 3.x** (`V3.00`, compressed/encrypted flags from Document Info block)
//! - **HWP 2.x / 1.x** legacy document signatures
//! - **HWPX** (KS X 6101 vs OWPML 2011/2016, plus encrypted `META-INF/manifest.xml` detection)
//! - **HML / HWPML** (`2.0`..`2.91`, `SubVersion`, `Style`)
//! - **PDF** (`1.0`..`2.0` + `/Encrypt` dictionary detection)
//! - **OOXML** (`DOCX`, `XLSX`, `PPTX`), **ODF** (`ODT`), **RTF**, legacy **OLE2**
//! - **Vector & Raster Images** (`WMF`, `EMF`, `PNG`, `JPEG`, `GIF`, `BMP`, `WebP`)

use crate::model::{DocumentFormat, DocumentVersion, FileHeader};
use crate::parser::hwp5::header::{HWP5_SIGNATURE, parse_model_file_header};
use crate::parser::hwp5::record::{read_u16_le, read_u32_le};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use std::io::Read;

const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const ZIP_LOCAL_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
const ZIP_EMPTY_MAGIC: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
const ZIP_SPANNED_MAGIC: [u8; 4] = [0x50, 0x4B, 0x07, 0x08];
const ZIP_CENTRAL_MAGIC: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];
const ZIP_EOCD_MAGIC: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const WMF_PLACEABLE_MAGIC: [u8; 4] = [0xD7, 0xCD, 0xC6, 0x9A];

/// Maximum bounded prefix inspected when scanning text/XML/PDF headers.
const MAX_HEADER_SCAN_BYTES: usize = 8192;
/// Maximum bounded local ZIP headers scanned during O(1) container fingerprinting.
const MAX_ZIP_PROBE_ENTRIES: usize = 64;
/// Maximum bounded decompressed bytes for inspecting `version.xml` or `manifest.xml` during fingerprinting.
const MAX_PROBE_ENTRY_BYTES: usize = 64 * 1024;

/// Fine-grained format classification returned by [`fingerprint_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DetectedFormat {
    Hwp5,
    Hwp3,
    Hwp2,
    Hwp1,
    Hwpx,
    Hml,
    Pdf,
    Docx,
    Xlsx,
    Pptx,
    Odt,
    Rtf,
    Wmf,
    Emf,
    Png,
    Jpeg,
    Gif,
    Bmp,
    WebP,
    Ole2Other,
    ZipArchive,
    XmlOther,
    Unknown,
}

impl DetectedFormat {
    /// Canonical MIME type for this format.
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Hwp5 | Self::Hwp3 | Self::Hwp2 | Self::Hwp1 => "application/x-hwp",
            Self::Hwpx => "application/hwp+zip",
            Self::Hml => "application/x-hwpml+xml",
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Xlsx => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            Self::Pptx => {
                "application/vnd.openxmlformats-officedocument.presentationml.presentation"
            }
            Self::Odt => "application/vnd.oasis.opendocument.text",
            Self::Rtf => "application/rtf",
            Self::Wmf => "image/wmf",
            Self::Emf => "image/emf",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Bmp => "image/bmp",
            Self::WebP => "image/webp",
            Self::Ole2Other => "application/x-ole-storage",
            Self::ZipArchive => "application/zip",
            Self::XmlOther => "application/xml",
            Self::Unknown => "application/octet-stream",
        }
    }

    /// Maps into the crate's parseable [`DocumentFormat`] if directly supported by the document engine.
    pub const fn to_document_format(self) -> Option<DocumentFormat> {
        match self {
            Self::Hwp5 => Some(DocumentFormat::Hwp5),
            Self::Hwp3 => Some(DocumentFormat::Hwp3),
            Self::Hwpx => Some(DocumentFormat::Hwpx),
            Self::Hml => Some(DocumentFormat::Hml),
            _ => None,
        }
    }
}

/// Detected HWPX dialect/generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HwpxDialect {
    /// KS X 6101 national standard (`owpml.org/owpml/2024` or KS X 6101 `xmlVersion >= 1.5`).
    KsX6101,
    /// OWPML 2016 extension generation (Hancom 2018/2020/2022+, `hwpml/2016`, `xmlVersion` 1.3–1.4).
    Owpml2016,
    /// OWPML 2011 baseline generation (Hancom 2014/2016, `hwpml/2011`, `xmlVersion` 1.0–1.2).
    Owpml2011,
    Unknown,
}

/// Complete decoded HWP 5.0 `FileHeader` flags (all 18 specification bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Hwp5FlagSummary {
    pub raw_flags: u32,
    pub license_flags: u32,
    pub encrypt_version: u32,
    pub kogl_country: u8,
    pub compressed: bool,
    pub encrypted: bool,
    pub distribution: bool,
    pub script: bool,
    pub drm: bool,
    pub xml_template: bool,
    pub history: bool,
    pub digital_signature: bool,
    pub cert_encrypted: bool,
    pub signature_reserve: bool,
    pub cert_drm: bool,
    pub ccl: bool,
    pub mobile: bool,
    pub privacy_security: bool,
    pub track_changes: bool,
    pub kogl: bool,
    pub video_control: bool,
    pub toc_field: bool,
}

impl Hwp5FlagSummary {
    pub const fn from_file_header(fh: &FileHeader) -> Self {
        let f = fh.flags;
        Self {
            raw_flags: f,
            license_flags: fh.license_flags,
            encrypt_version: fh.encrypt_version,
            kogl_country: fh.kogl_country,
            compressed: (f & FileHeader::FLAG_COMPRESSED) != 0,
            encrypted: (f & FileHeader::FLAG_ENCRYPTED) != 0,
            distribution: (f & FileHeader::FLAG_DISTRIBUTION) != 0,
            script: (f & FileHeader::FLAG_SCRIPT) != 0,
            drm: (f & FileHeader::FLAG_DRM) != 0,
            xml_template: (f & FileHeader::FLAG_XML_TEMPLATE) != 0,
            history: (f & FileHeader::FLAG_HISTORY) != 0,
            digital_signature: (f & FileHeader::FLAG_DIGITAL_SIGNATURE) != 0,
            cert_encrypted: (f & FileHeader::FLAG_CERT_ENCRYPTED) != 0,
            signature_reserve: (f & FileHeader::FLAG_SIGNATURE_RESERVE) != 0,
            cert_drm: (f & FileHeader::FLAG_CERT_DRM) != 0,
            ccl: (f & FileHeader::FLAG_CCL) != 0,
            mobile: (f & FileHeader::FLAG_MOBILE) != 0,
            privacy_security: (f & FileHeader::FLAG_PRIVACY_SECURITY) != 0,
            track_changes: (f & FileHeader::FLAG_TRACK_CHANGES) != 0,
            kogl: (f & FileHeader::FLAG_KOGL) != 0,
            video_control: (f & FileHeader::FLAG_VIDEO_CONTROL) != 0,
            toc_field: (f & FileHeader::FLAG_TOC_FIELD) != 0,
        }
    }
}

/// Result of zero-copy format and version fingerprinting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FormatFingerprint {
    pub format: DetectedFormat,
    pub document_format: Option<DocumentFormat>,
    pub version: Option<DocumentVersion>,
    pub version_string: Option<String>,
    /// Confidence in `0.0..=1.0`.
    pub confidence: f32,
    pub is_compressed: bool,
    pub is_encrypted: bool,
    pub hwp5_flags: Option<Hwp5FlagSummary>,
    pub hwpx_dialect: Option<HwpxDialect>,
    pub mime_type: String,
    pub details: Vec<String>,
}

impl FormatFingerprint {
    fn new(format: DetectedFormat, confidence: f32) -> Self {
        Self {
            format,
            document_format: format.to_document_format(),
            version: None,
            version_string: None,
            confidence,
            is_compressed: false,
            is_encrypted: false,
            hwp5_flags: None,
            hwpx_dialect: None,
            mime_type: format.mime_type().to_string(),
            details: Vec::new(),
        }
    }

    pub fn unknown() -> Self {
        Self::new(DetectedFormat::Unknown, 0.0)
    }
}

/// Zero-copy, bounded O(1) magic and container-structure fingerprinter.
///
/// Never allocates copies of the input buffer or full media payloads; inspects only
/// headers, directory metadata, and small XML metadata streams (`version.xml`, `manifest.xml`).
pub fn fingerprint_bytes(bytes: &[u8]) -> FormatFingerprint {
    if bytes.is_empty() {
        return FormatFingerprint::unknown();
    }

    // 1. OLE2 / CFB (HWP 5.0 vs other OLE2 documents)
    if bytes.len() >= 8 && bytes[..8] == OLE2_MAGIC {
        return fingerprint_ole2(bytes);
    }

    // 2. ZIP container (HWPX, DOCX, XLSX, PPTX, ODT, generic ZIP)
    if bytes.len() >= 4
        && (bytes[..4] == ZIP_LOCAL_MAGIC
            || bytes[..4] == ZIP_EMPTY_MAGIC
            || bytes[..4] == ZIP_SPANNED_MAGIC)
    {
        return fingerprint_zip(bytes);
    }

    // 3. HWP 3.x / 2.x / 1.x legacy binary signatures
    if bytes.starts_with(b"HWP Document File") {
        return fingerprint_legacy_hwp(bytes);
    }

    // 4. Image & Metafile magic checks (strict O(1) prefix tests)
    if let Some(img_fp) = fingerprint_image_or_metafile(bytes) {
        return img_fp;
    }

    // 5. PDF (`%PDF-1.0`..`%PDF-2.0` within first 1024 bytes per PDF 1.7 §7.5.2)
    if let Some(pdf_fp) = fingerprint_pdf(bytes) {
        return pdf_fp;
    }

    // 6. RTF (`{\rtf...`)
    if let Some(rtf_fp) = fingerprint_rtf(bytes) {
        return rtf_fp;
    }

    // 7. HML / HWPML 2.0..2.91 or generic XML
    if let Some(xml_fp) = fingerprint_xml_or_hml(bytes) {
        return xml_fp;
    }

    FormatFingerprint::unknown()
}

/// Fast zero-copy O(1) OLE2 / CFB probe locating `FileHeader` without loading the whole container.
fn fingerprint_ole2(bytes: &[u8]) -> FormatFingerprint {
    if let Some(file_header_bytes) = probe_cfb_stream_bounded(bytes, "FileHeader", 512)
        && let Ok(fh) = parse_model_file_header(&file_header_bytes)
    {
        let flags = Hwp5FlagSummary::from_file_header(&fh);
        let mut fp = FormatFingerprint::new(DetectedFormat::Hwp5, 1.0);
        fp.version = Some(fh.version);
        fp.version_string = Some(fh.version.to_string());
        fp.is_compressed = flags.compressed;
        fp.is_encrypted = flags.encrypted || flags.cert_encrypted;
        fp.hwp5_flags = Some(flags);
        if flags.distribution {
            fp.details.push("distribution-document".to_string());
        }
        if flags.drm || flags.cert_drm {
            fp.details.push("drm-protected".to_string());
        }
        if flags.track_changes {
            fp.details.push("track-changes".to_string());
        }
        if flags.script {
            fp.details.push("contains-script".to_string());
        }
        if flags.xml_template {
            fp.details.push("xml-template".to_string());
        }
        return fp;
    }

    // Secondary check: scan bounded prefix (first 16 KiB) for raw HWP5 FileHeader signature
    // in case FAT/directory is severely truncated but header sector is intact.
    let scan_end = bytes.len().min(16 * 1024);
    if let Some(sig_off) = find_subslice(&bytes[..scan_end], HWP5_SIGNATURE) {
        let candidate = &bytes[sig_off..bytes.len().min(sig_off + 256)];
        if let Ok(fh) = parse_model_file_header(candidate) {
            let flags = Hwp5FlagSummary::from_file_header(&fh);
            let mut fp = FormatFingerprint::new(DetectedFormat::Hwp5, 0.90);
            fp.version = Some(fh.version);
            fp.version_string = Some(fh.version.to_string());
            fp.is_compressed = flags.compressed;
            fp.is_encrypted = flags.encrypted || flags.cert_encrypted;
            fp.hwp5_flags = Some(flags);
            fp.details
                .push("recovered-fileheader-by-signature-scan".to_string());
            return fp;
        }
    }

    // Distinguish generic OLE2 (Word/Excel/PowerPoint legacy or unknown OLE2).
    let mut fp = FormatFingerprint::new(DetectedFormat::Ole2Other, 0.85);
    if probe_cfb_stream_bounded(bytes, "WordDocument", 32).is_some() {
        fp.details.push("ole2-msword-doc".to_string());
    } else if probe_cfb_stream_bounded(bytes, "Workbook", 32).is_some()
        || probe_cfb_stream_bounded(bytes, "Book", 32).is_some()
    {
        fp.details.push("ole2-msexcel-xls".to_string());
    } else if probe_cfb_stream_bounded(bytes, "PowerPoint Document", 32).is_some() {
        fp.details.push("ole2-mspowerpoint-ppt".to_string());
    }
    fp
}

/// Bounded O(1)-ish CFB reader that walks only the first few directory sectors and reads at most
/// `max_bytes` of a single target stream (used for `FileHeader` probing without allocating the file).
fn probe_cfb_stream_bounded(bytes: &[u8], target_name: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if bytes.len() < 512 || bytes[..8] != OLE2_MAGIC {
        return None;
    }
    let major_version = read_u16_le(bytes, 26)?;
    let raw_shift = read_u16_le(bytes, 30)?;
    let sector_shift = if (6..=16).contains(&raw_shift) {
        raw_shift
    } else if major_version == 4 {
        12
    } else {
        9
    };
    let sector_size = 1usize << sector_shift;
    let header_size = sector_size.max(512);
    let raw_mini_shift = read_u16_le(bytes, 32).unwrap_or(6);
    let mini_shift = if (3..=sector_shift).contains(&raw_mini_shift) {
        raw_mini_shift
    } else {
        6
    };
    let mini_sector_size = 1usize << mini_shift;
    let first_dir_sector = read_u32_le(bytes, 48)?;
    let mini_cutoff = u64::from(read_u32_le(bytes, 56).unwrap_or(4096));
    let first_minifat_sector = read_u32_le(bytes, 60).unwrap_or(0xFFFF_FFFE);

    // Collect up to 16 FAT sectors from header DIFAT (enough for early sectors like FileHeader/Dir/Root).
    let entries_per_sector = sector_size / 4;
    let mut fat: Vec<u32> = Vec::new();
    for i in 0..109 {
        let sid = read_u32_le(bytes, 76 + i * 4).unwrap_or(0xFFFF_FFFF);
        if sid > 0xFFFF_FFFA {
            break;
        }
        let Some(sec) = cfb_sector(bytes, header_size, sector_size, sid) else {
            break;
        };
        for j in 0..entries_per_sector {
            fat.push(read_u32_le(sec, j * 4).unwrap_or(0xFFFF_FFFE));
        }
        if fat.len() >= 16_384 {
            break;
        }
    }

    // Walk up to 16 directory sectors (64..512 entries) looking for Root Entry (0) and `target_name`.
    let mut dir_sid = first_dir_sector;
    let mut root_start_sec: Option<u32> = None;
    let mut root_size: u64 = 0;
    let mut found: Option<(u32, u64)> = None;

    for step in 0..16usize {
        if dir_sid > 0xFFFF_FFFA {
            break;
        }
        let Some(sec) = cfb_sector(bytes, header_size, sector_size, dir_sid) else {
            break;
        };
        let count = sec.len() / 128;
        for idx in 0..count {
            let e = &sec[idx * 128..(idx + 1) * 128];
            let obj_type = e[66];
            let raw_name_len = usize::from(read_u16_le(e, 64).unwrap_or(0)).min(64) & !1;
            let start_sector = read_u32_le(e, 116).unwrap_or(0xFFFF_FFFE);
            let size_lo = u64::from(read_u32_le(e, 120).unwrap_or(0));
            let size_hi = u64::from(read_u32_le(e, 124).unwrap_or(0));
            let stream_size = if major_version == 3 {
                size_lo
            } else {
                size_lo | (size_hi << 32)
            };

            if step == 0 && idx == 0 && obj_type == 5 {
                root_start_sec = Some(start_sector);
                root_size = stream_size;
                continue;
            }
            if obj_type == 2 && utf16le_eq_ascii(&e[..raw_name_len], target_name) {
                found = Some((start_sector, stream_size));
                break;
            }
        }
        if found.is_some() {
            break;
        }
        let next_sid = fat.get(dir_sid as usize).copied().unwrap_or(0xFFFF_FFFE);
        if next_sid == dir_sid {
            break;
        }
        dir_sid = next_sid;
    }

    let (start_sector, stream_size) = found?;
    let target_len = (stream_size as usize).min(max_bytes);
    if target_len == 0 {
        return Some(Vec::new());
    }

    if stream_size < mini_cutoff
        && let Some(root_sid) = root_start_sec
        && root_sid <= 0xFFFF_FFFA
        && root_size > 0
    {
        // Read bounded mini-FAT (up to 4 sectors) and mini-stream prefix needed to reach `start_sector`.
        let mut minifat: Vec<u32> = Vec::new();
        let mut mfid = first_minifat_sector;
        for _ in 0..4 {
            if mfid > 0xFFFF_FFFA {
                break;
            }
            let Some(sec) = cfb_sector(bytes, header_size, sector_size, mfid) else {
                break;
            };
            for j in 0..entries_per_sector {
                minifat.push(read_u32_le(sec, j * 4).unwrap_or(0xFFFF_FFFE));
            }
            mfid = fat.get(mfid as usize).copied().unwrap_or(0xFFFF_FFFE);
        }

        // Compute max mini-sector needed along the chain (bounded to 16 mini-sectors).
        let mut mini_chain = Vec::new();
        let mut cur_m = start_sector;
        let max_mini_steps = target_len.div_ceil(mini_sector_size).min(32);
        for _ in 0..max_mini_steps {
            if cur_m > 0xFFFF_FFFA || mini_chain.contains(&cur_m) {
                break;
            }
            mini_chain.push(cur_m);
            cur_m = minifat.get(cur_m as usize).copied().unwrap_or(0xFFFF_FFFE);
        }
        let max_m = mini_chain.iter().copied().max().unwrap_or(0) as usize;
        let needed_mini_bytes = ((max_m + 1) * mini_sector_size)
            .min(root_size as usize)
            .min(256 * 1024);
        let mini_stream = cfb_read_chain_bounded(
            bytes,
            header_size,
            sector_size,
            &fat,
            root_sid,
            needed_mini_bytes,
        );

        let mut out = Vec::with_capacity(target_len);
        for msid in mini_chain {
            let off = (msid as usize).saturating_mul(mini_sector_size);
            if off >= mini_stream.len() {
                break;
            }
            let end = off.saturating_add(mini_sector_size).min(mini_stream.len());
            let take = (end - off).min(target_len.saturating_sub(out.len()));
            out.extend_from_slice(&mini_stream[off..off + take]);
            if out.len() >= target_len {
                break;
            }
        }
        return Some(out);
    }

    Some(cfb_read_chain_bounded(
        bytes,
        header_size,
        sector_size,
        &fat,
        start_sector,
        target_len,
    ))
}

#[inline]
fn cfb_sector(bytes: &[u8], header_size: usize, sector_size: usize, sid: u32) -> Option<&[u8]> {
    let start = header_size.checked_add((sid as usize).checked_mul(sector_size)?)?;
    if start >= bytes.len() {
        return None;
    }
    let end = start.saturating_add(sector_size).min(bytes.len());
    Some(&bytes[start..end])
}

fn cfb_read_chain_bounded(
    bytes: &[u8],
    header_size: usize,
    sector_size: usize,
    fat: &[u32],
    start_sector: u32,
    max_bytes: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(max_bytes.min(8192));
    let mut cur = start_sector;
    let max_steps = max_bytes.div_ceil(sector_size).saturating_add(2).min(512);
    for _ in 0..max_steps {
        if cur > 0xFFFF_FFFA || out.len() >= max_bytes {
            break;
        }
        let Some(sec) = cfb_sector(bytes, header_size, sector_size, cur) else {
            break;
        };
        let take = sec.len().min(max_bytes - out.len());
        out.extend_from_slice(&sec[..take]);
        let next = fat.get(cur as usize).copied().unwrap_or(0xFFFF_FFFE);
        if next == cur {
            break;
        }
        cur = next;
    }
    out
}

/// Zero-allocation case-insensitive comparison of a UTF-16LE directory name against ASCII.
#[inline]
fn utf16le_eq_ascii(utf16_bytes: &[u8], ascii: &str) -> bool {
    let units = utf16_bytes.len() / 2;
    let mut trimmed = units;
    while trimmed > 0 {
        let u = u16::from_le_bytes([
            utf16_bytes[(trimmed - 1) * 2],
            utf16_bytes[(trimmed - 1) * 2 + 1],
        ]);
        if u == 0 {
            trimmed -= 1;
        } else {
            break;
        }
    }
    if trimmed != ascii.len() {
        return false;
    }
    for (i, b) in ascii.bytes().enumerate() {
        let u = u16::from_le_bytes([utf16_bytes[i * 2], utf16_bytes[i * 2 + 1]]);
        if u > 0x7F || !(u as u8).eq_ignore_ascii_case(&b) {
            return false;
        }
    }
    true
}

/// Legacy HWP 3.x / 2.x / 1.x fingerprinter.
fn fingerprint_legacy_hwp(bytes: &[u8]) -> FormatFingerprint {
    // Check HWP 3.x (`HWP Document File V3.00 ...`)
    if bytes.len() >= 23 && bytes[18..21] == *b"V3." {
        let minor_tens = bytes
            .get(21)
            .copied()
            .filter(u8::is_ascii_digit)
            .map(|b| b - b'0')
            .unwrap_or(0);
        let minor_ones = bytes
            .get(22)
            .copied()
            .filter(u8::is_ascii_digit)
            .map(|b| b - b'0')
            .unwrap_or(0);
        let minor = minor_tens * 10 + minor_ones;
        let full_sig = bytes.len() >= 30 && &bytes[..24] == b"HWP Document File V3.00 ";
        let mut fp =
            FormatFingerprint::new(DetectedFormat::Hwp3, if full_sig { 1.0 } else { 0.92 });
        fp.version = Some(DocumentVersion {
            major: 3,
            minor,
            build: 0,
            revision: 0,
        });
        fp.version_string = Some(format!("3.{minor:02}"));

        // Parse 128-byte HWP 3.x Document Information block (offset 30..158):
        // +96 (u16): encryption flag (0 = unencrypted)
        // +124 (u8): compression flag (0 = uncompressed, non-zero = compressed)
        if bytes.len() >= 30 + 128 {
            let enc = read_u16_le(bytes, 30 + 96).unwrap_or(0);
            let comp = bytes[30 + 124];
            fp.is_encrypted = enc != 0;
            fp.is_compressed = comp != 0;
            if fp.is_encrypted {
                fp.details.push(format!("hwp3-encrypted-mode-{enc}"));
            }
            if fp.is_compressed {
                fp.details.push("hwp3-deflate-compressed".to_string());
            }
        }
        return fp;
    }

    // Check HWP 2.x (`HWP Document File V2.00` / `V2.10`)
    if bytes.len() >= 21 && bytes[18..21] == *b"V2." {
        let minor_str = std::str::from_utf8(bytes.get(21..23).unwrap_or(b"00")).unwrap_or("00");
        let minor = minor_str.parse::<u8>().unwrap_or(0);
        let mut fp = FormatFingerprint::new(DetectedFormat::Hwp2, 0.95);
        fp.version = Some(DocumentVersion {
            major: 2,
            minor,
            build: 0,
            revision: 0,
        });
        fp.version_string = Some(format!("2.{minor:02}"));
        fp.details.push("legacy-hwp-2x".to_string());
        return fp;
    }

    // Check HWP 1.x (`HWP Document File V1.x` or bare `HWP Document File\x1A`)
    if bytes.len() >= 21 && bytes[18..21] == *b"V1." {
        let minor_str = std::str::from_utf8(bytes.get(21..23).unwrap_or(b"00")).unwrap_or("00");
        let minor = minor_str.parse::<u8>().unwrap_or(0);
        let mut fp = FormatFingerprint::new(DetectedFormat::Hwp1, 0.95);
        fp.version = Some(DocumentVersion {
            major: 1,
            minor,
            build: 0,
            revision: 0,
        });
        fp.version_string = Some(format!("1.{minor:02}"));
        fp.details.push("legacy-hwp-1x".to_string());
        return fp;
    }

    let mut fp = FormatFingerprint::new(DetectedFormat::Hwp1, 0.75);
    fp.version = Some(DocumentVersion {
        major: 1,
        minor: 0,
        build: 0,
        revision: 0,
    });
    fp.version_string = Some("1.x".to_string());
    fp.details.push("legacy-hwp-header-signature".to_string());
    fp
}

/// Zero-copy bounded ZIP container fingerprinter distinguishing HWPX (KS X 6101 vs OWPML 2011/2016 + encrypted manifest),
/// DOCX, XLSX, PPTX, ODT, and generic ZIP archives.
fn fingerprint_zip(bytes: &[u8]) -> FormatFingerprint {
    let mut is_hwpx = false;
    let mut is_odt = false;
    let mut is_docx = false;
    let mut is_xlsx = false;
    let mut is_pptx = false;
    let mut has_hwpx_header = false;
    let mut has_hwpx_content_hpf = false;
    let mut has_odf_content = false;
    let mut has_odf_meta = false;
    let mut version_xml_bytes: Option<Vec<u8>> = None;
    let mut manifest_xml_bytes: Option<Vec<u8>> = None;
    let mut header_xml_prefix: Option<Vec<u8>> = None;

    // Strategy A: Fast O(1) bounded Central Directory scan via EOCD (gives immediate access to
    // `META-INF/manifest.xml` even when placed at the end of a huge 200 MB HWPX archive!).
    if let Some(cd_entries) = scan_zip_central_directory_bounded(bytes, 512) {
        for entry in cd_entries {
            let lower = entry.name.trim_start_matches('/').to_ascii_lowercase();
            classify_zip_entry_name(
                &lower,
                &mut is_docx,
                &mut is_xlsx,
                &mut is_pptx,
                &mut has_hwpx_header,
                &mut has_hwpx_content_hpf,
                &mut has_odf_content,
                &mut has_odf_meta,
            );
            if lower == "mimetype"
                && let Some(data) = read_zip_local_payload(
                    bytes,
                    entry.local_header_offset,
                    Some(entry.compressed_size),
                    256,
                )
            {
                let mime = std::str::from_utf8(&data).unwrap_or("").trim();
                if mime == "application/hwp+zip" || mime.contains("hwp+zip") {
                    is_hwpx = true;
                } else if mime == "application/vnd.oasis.opendocument.text" {
                    is_odt = true;
                }
            } else if lower == "version.xml" && version_xml_bytes.is_none() {
                version_xml_bytes = read_zip_local_payload(
                    bytes,
                    entry.local_header_offset,
                    Some(entry.compressed_size),
                    MAX_PROBE_ENTRY_BYTES,
                );
            } else if lower == "meta-inf/manifest.xml" && manifest_xml_bytes.is_none() {
                manifest_xml_bytes = read_zip_local_payload(
                    bytes,
                    entry.local_header_offset,
                    Some(entry.compressed_size),
                    MAX_PROBE_ENTRY_BYTES,
                );
            } else if lower == "contents/header.xml" && header_xml_prefix.is_none() {
                header_xml_prefix = read_zip_local_payload(
                    bytes,
                    entry.local_header_offset,
                    Some(entry.compressed_size),
                    4096,
                );
            }
        }
    } else {
        // Strategy B: Fallback Local File Header sequential scan (works even on truncated ZIPs without EOCD!).
        let mut pos = 0usize;
        let mut count = 0usize;
        while pos + 30 <= bytes.len() && count < MAX_ZIP_PROBE_ENTRIES {
            if bytes[pos..pos + 4] != ZIP_LOCAL_MAGIC {
                if let Some(next_rel) = find_subslice(&bytes[pos + 1..], &ZIP_LOCAL_MAGIC) {
                    pos = pos + 1 + next_rel;
                    continue;
                } else {
                    break;
                }
            }
            count += 1;
            let flags = read_u16_le(bytes, pos + 6).unwrap_or(0);
            let method = read_u16_le(bytes, pos + 8).unwrap_or(0);
            let comp_size = read_u32_le(bytes, pos + 18).unwrap_or(0) as usize;
            let name_len = usize::from(read_u16_le(bytes, pos + 26).unwrap_or(0));
            let extra_len = usize::from(read_u16_le(bytes, pos + 28).unwrap_or(0));
            let name_start = pos + 30;
            let name_end = name_start.saturating_add(name_len).min(bytes.len());
            let payload_start = name_end.saturating_add(extra_len).min(bytes.len());

            if let Ok(name_str) = std::str::from_utf8(&bytes[name_start..name_end]) {
                let lower = name_str.trim_start_matches('/').to_ascii_lowercase();
                classify_zip_entry_name(
                    &lower,
                    &mut is_docx,
                    &mut is_xlsx,
                    &mut is_pptx,
                    &mut has_hwpx_header,
                    &mut has_hwpx_content_hpf,
                    &mut has_odf_content,
                    &mut has_odf_meta,
                );
                let comp_hint = if (flags & 0x08) == 0 && comp_size > 0 {
                    Some(comp_size)
                } else {
                    None
                };
                if lower == "mimetype"
                    && let Some(data) =
                        extract_zip_entry_payload(bytes, payload_start, method, comp_hint, 256)
                {
                    let mime = std::str::from_utf8(&data).unwrap_or("").trim();
                    if mime == "application/hwp+zip" || mime.contains("hwp+zip") {
                        is_hwpx = true;
                    } else if mime == "application/vnd.oasis.opendocument.text" {
                        is_odt = true;
                    }
                } else if lower == "version.xml" && version_xml_bytes.is_none() {
                    version_xml_bytes = extract_zip_entry_payload(
                        bytes,
                        payload_start,
                        method,
                        comp_hint,
                        MAX_PROBE_ENTRY_BYTES,
                    );
                } else if lower == "meta-inf/manifest.xml" && manifest_xml_bytes.is_none() {
                    manifest_xml_bytes = extract_zip_entry_payload(
                        bytes,
                        payload_start,
                        method,
                        comp_hint,
                        MAX_PROBE_ENTRY_BYTES,
                    );
                } else if lower == "contents/header.xml" && header_xml_prefix.is_none() {
                    header_xml_prefix =
                        extract_zip_entry_payload(bytes, payload_start, method, comp_hint, 4096);
                }
            }

            if (flags & 0x08) == 0
                && comp_size > 0
                && payload_start.saturating_add(comp_size) <= bytes.len()
            {
                pos = payload_start + comp_size;
            } else if let Some(next_rel) = find_subslice(&bytes[payload_start..], &ZIP_LOCAL_MAGIC)
            {
                pos = payload_start + next_rel;
            } else {
                break;
            }
        }
    }

    if is_hwpx
        || (has_hwpx_header && has_hwpx_content_hpf)
        || (has_hwpx_header && version_xml_bytes.is_some())
    {
        let conf = if is_hwpx { 1.0 } else { 0.94 };
        let mut fp = FormatFingerprint::new(DetectedFormat::Hwpx, conf);
        fp.is_compressed = true;

        // Inspect encrypted `META-INF/manifest.xml`
        if let Some(ref mbytes) = manifest_xml_bytes
            && let Ok(mxml) = std::str::from_utf8(mbytes)
            && (mxml.contains("encryption-data") || mxml.contains("EncryptionData"))
        {
            fp.is_encrypted = true;
            fp.details.push("hwpx-odf-manifest-encrypted".to_string());
        }

        // Inspect `version.xml` & `header.xml` namespace URIs to classify KS X 6101 vs OWPML 2011 / 2016
        let mut dialect = HwpxDialect::Unknown;
        if let Some(ref vbytes) = version_xml_bytes
            && let Ok(vxml) = std::str::from_utf8(vbytes)
        {
            if let Some(major) = extract_xml_attr(vxml, "major").and_then(|s| s.parse::<u8>().ok())
            {
                let minor = extract_xml_attr(vxml, "minor")
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(0);
                let micro = extract_xml_attr(vxml, "micro")
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(0);
                let build = extract_xml_attr(vxml, "buildNumber")
                    .and_then(|s| s.parse::<u8>().ok())
                    .unwrap_or(0);
                fp.version = Some(DocumentVersion {
                    major,
                    minor,
                    build: micro,
                    revision: build,
                });
            }
            if let Some(xml_ver) = extract_xml_attr(vxml, "xmlVersion") {
                fp.version_string = Some(xml_ver.to_string());
                if xml_ver.starts_with("1.5") || xml_ver.starts_with("2.") {
                    dialect = HwpxDialect::KsX6101;
                } else if xml_ver.starts_with("1.3") || xml_ver.starts_with("1.4") {
                    dialect = HwpxDialect::Owpml2016;
                } else if xml_ver.starts_with("1.0")
                    || xml_ver.starts_with("1.1")
                    || xml_ver.starts_with("1.2")
                {
                    dialect = HwpxDialect::Owpml2011;
                }
            }
            if vxml.contains("owpml.org/owpml") || vxml.contains("ksx6101") {
                dialect = HwpxDialect::KsX6101;
            } else if dialect == HwpxDialect::Unknown && vxml.contains("hwpml/2016") {
                dialect = HwpxDialect::Owpml2016;
            } else if dialect == HwpxDialect::Unknown && vxml.contains("hwpml/2011") {
                dialect = HwpxDialect::Owpml2011;
            }
            if let Some(app_ver) = extract_xml_attr(vxml, "appVersion") {
                fp.details.push(format!("appVersion={app_ver}"));
            }
        }
        if let Some(ref hbytes) = header_xml_prefix
            && let Ok(hxml) = std::str::from_utf8(hbytes)
        {
            if hxml.contains("owpml.org/owpml") {
                dialect = HwpxDialect::KsX6101;
            } else if hxml.contains("hwpml/2016/") && dialect == HwpxDialect::Owpml2011 {
                dialect = HwpxDialect::Owpml2016;
            } else if dialect == HwpxDialect::Unknown && hxml.contains("hwpml/2011/") {
                dialect = HwpxDialect::Owpml2011;
            }
        }
        fp.hwpx_dialect = Some(dialect);
        return fp;
    }

    if is_docx {
        let mut fp = FormatFingerprint::new(DetectedFormat::Docx, 0.99);
        fp.is_compressed = true;
        return fp;
    }
    if is_xlsx {
        let mut fp = FormatFingerprint::new(DetectedFormat::Xlsx, 0.99);
        fp.is_compressed = true;
        return fp;
    }
    if is_pptx {
        let mut fp = FormatFingerprint::new(DetectedFormat::Pptx, 0.99);
        fp.is_compressed = true;
        return fp;
    }
    if is_odt || (has_odf_content && has_odf_meta) {
        let mut fp = FormatFingerprint::new(DetectedFormat::Odt, if is_odt { 1.0 } else { 0.92 });
        fp.is_compressed = true;
        return fp;
    }

    let mut fp = FormatFingerprint::new(DetectedFormat::ZipArchive, 0.80);
    fp.is_compressed = true;
    fp
}

#[allow(clippy::too_many_arguments)]
fn classify_zip_entry_name(
    lower: &str,
    is_docx: &mut bool,
    is_xlsx: &mut bool,
    is_pptx: &mut bool,
    has_hwpx_header: &mut bool,
    has_hwpx_content_hpf: &mut bool,
    has_odf_content: &mut bool,
    has_odf_meta: &mut bool,
) {
    if lower == "contents/header.xml" {
        *has_hwpx_header = true;
    } else if lower == "contents/content.hpf" {
        *has_hwpx_content_hpf = true;
    } else if lower == "word/document.xml" || lower.starts_with("word/") {
        *is_docx = true;
    } else if lower == "xl/workbook.xml" || lower.starts_with("xl/") {
        *is_xlsx = true;
    } else if lower == "ppt/presentation.xml" || lower.starts_with("ppt/") {
        *is_pptx = true;
    } else if lower == "content.xml" {
        *has_odf_content = true;
    } else if lower == "meta.xml" {
        *has_odf_meta = true;
    }
}

struct CdEntryInfo<'a> {
    name: &'a str,
    compressed_size: usize,
    local_header_offset: usize,
}

/// Bounded O(1) End-of-Central-Directory + Central Directory entry scanner.
fn scan_zip_central_directory_bounded<'a>(
    bytes: &'a [u8],
    max_entries: usize,
) -> Option<Vec<CdEntryInfo<'a>>> {
    if bytes.len() < 22 {
        return None;
    }
    let search_start = bytes.len().saturating_sub(65_557);
    let tail = &bytes[search_start..];
    let mut eocd_pos: Option<usize> = None;
    let mut i = tail.len().saturating_sub(22);
    loop {
        if tail[i..i + 4] == ZIP_EOCD_MAGIC {
            let comment_len = usize::from(read_u16_le(tail, i + 20).unwrap_or(0));
            if i + 22 + comment_len == tail.len() {
                eocd_pos = Some(search_start + i);
                break;
            }
        }
        if i == 0 {
            break;
        }
        i -= 1;
    }
    let eocd = eocd_pos?;
    let entry_count = usize::from(read_u16_le(bytes, eocd + 10)?);
    let cd_size = read_u32_le(bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd + 16)? as usize;
    if cd_offset >= bytes.len() {
        return None;
    }
    let cd_end = cd_offset.saturating_add(cd_size).min(bytes.len());
    let mut pos = cd_offset;
    let mut out = Vec::with_capacity(entry_count.min(max_entries));

    while pos + 46 <= cd_end && out.len() < max_entries {
        if bytes[pos..pos + 4] != ZIP_CENTRAL_MAGIC {
            break;
        }
        let comp_size = read_u32_le(bytes, pos + 20).unwrap_or(0) as usize;
        let name_len = usize::from(read_u16_le(bytes, pos + 28).unwrap_or(0));
        let extra_len = usize::from(read_u16_le(bytes, pos + 30).unwrap_or(0));
        let comment_len = usize::from(read_u16_le(bytes, pos + 32).unwrap_or(0));
        let local_off = read_u32_le(bytes, pos + 42).unwrap_or(0) as usize;
        let name_start = pos + 46;
        let name_end = name_start.saturating_add(name_len);
        if name_end > cd_end {
            break;
        }
        if let Ok(name) = std::str::from_utf8(&bytes[name_start..name_end]) {
            out.push(CdEntryInfo {
                name,
                compressed_size: comp_size,
                local_header_offset: local_off,
            });
        }
        pos = name_end
            .saturating_add(extra_len)
            .saturating_add(comment_len);
    }

    if out.is_empty() && entry_count > 0 {
        None
    } else {
        Some(out)
    }
}

fn read_zip_local_payload(
    bytes: &[u8],
    local_offset: usize,
    comp_size_hint: Option<usize>,
    max_out: usize,
) -> Option<Vec<u8>> {
    if local_offset.saturating_add(30) > bytes.len()
        || bytes[local_offset..local_offset + 4] != ZIP_LOCAL_MAGIC
    {
        return None;
    }
    let method = read_u16_le(bytes, local_offset + 8)?;
    let local_comp_size = read_u32_le(bytes, local_offset + 18).unwrap_or(0) as usize;
    let name_len = usize::from(read_u16_le(bytes, local_offset + 26).unwrap_or(0));
    let extra_len = usize::from(read_u16_le(bytes, local_offset + 28).unwrap_or(0));
    let payload_start = local_offset
        .checked_add(30)?
        .checked_add(name_len)?
        .checked_add(extra_len)?;
    if payload_start > bytes.len() {
        return None;
    }
    let eff_comp = comp_size_hint
        .filter(|&n| n > 0)
        .or((local_comp_size > 0).then_some(local_comp_size));
    extract_zip_entry_payload(bytes, payload_start, method, eff_comp, max_out)
}

fn extract_zip_entry_payload(
    bytes: &[u8],
    payload_start: usize,
    method: u16,
    comp_size: Option<usize>,
    max_out: usize,
) -> Option<Vec<u8>> {
    let raw = match comp_size {
        Some(n) => {
            let end = payload_start.saturating_add(n).min(bytes.len());
            &bytes[payload_start..end]
        }
        None => &bytes[payload_start..bytes.len().min(payload_start.saturating_add(max_out * 2))],
    };
    match method {
        0 => Some(raw[..raw.len().min(max_out)].to_vec()),
        8 => {
            let mut dec = DeflateDecoder::new(raw).take(max_out as u64);
            let mut out = Vec::new();
            let _ = dec.read_to_end(&mut out);
            if out.is_empty() && !raw.is_empty() {
                None
            } else {
                Some(out)
            }
        }
        _ => None,
    }
}

/// Fast O(1) raster & vector image format fingerprinter (WMF, EMF, PNG, JPEG, GIF, BMP, WebP).
fn fingerprint_image_or_metafile(bytes: &[u8]) -> Option<FormatFingerprint> {
    // PNG
    if bytes.len() >= 8 && bytes[..8] == PNG_MAGIC {
        let mut fp = FormatFingerprint::new(DetectedFormat::Png, 1.0);
        if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
            let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            fp.details.push(format!("{w}x{h}"));
        }
        fp.is_compressed = true;
        return Some(fp);
    }

    // JPEG (`FF D8 FF`)
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        let mut fp = FormatFingerprint::new(DetectedFormat::Jpeg, 0.99);
        if bytes.len() >= 11 && &bytes[6..10] == b"JFIF" {
            fp.confidence = 1.0;
            fp.details.push("JFIF".to_string());
        } else if bytes.len() >= 10 && &bytes[6..10] == b"Exif" {
            fp.confidence = 1.0;
            fp.details.push("Exif".to_string());
        }
        fp.is_compressed = true;
        return Some(fp);
    }

    // GIF (`GIF87a` / `GIF89a`)
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let mut fp = FormatFingerprint::new(DetectedFormat::Gif, 1.0);
        fp.version_string = Some(String::from_utf8_lossy(&bytes[3..6]).into_owned());
        fp.is_compressed = true;
        return Some(fp);
    }

    // WebP (`RIFF....WEBP`)
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let mut fp = FormatFingerprint::new(DetectedFormat::WebP, 1.0);
        if bytes.len() >= 16 {
            fp.details
                .push(String::from_utf8_lossy(&bytes[12..16]).into_owned());
        }
        fp.is_compressed = true;
        return Some(fp);
    }

    // BMP (`BM` + valid DIB header size at offset 14)
    if bytes.len() >= 18 && &bytes[..2] == b"BM" {
        let dib_size = read_u32_le(bytes, 14).unwrap_or(0);
        if matches!(dib_size, 12 | 40 | 52 | 56 | 64 | 108 | 124) {
            let mut fp = FormatFingerprint::new(DetectedFormat::Bmp, 0.98);
            if dib_size >= 40 && bytes.len() >= 26 {
                let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
                let h =
                    i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
                fp.details.push(format!("{w}x{h}"));
            }
            return Some(fp);
        }
    }

    // EMF (EMR_HEADER record type == 1 at offset 0 and signature `0x464D4520` " EMF" at offset 40)
    if bytes.len() >= 44 && bytes[0..4] == [0x01, 0x00, 0x00, 0x00] && &bytes[40..44] == b" EMF" {
        let mut fp = FormatFingerprint::new(DetectedFormat::Emf, 1.0);
        if bytes.len() >= 48 {
            let ver = read_u32_le(bytes, 44).unwrap_or(0);
            fp.version_string = Some(format!("0x{ver:08X}"));
        }
        return Some(fp);
    }

    // WMF (Aldus Placeable `D7 CD C6 9A` or standard WMF type 1/2 + header size 9 words)
    if bytes.len() >= 22 && bytes[..4] == WMF_PLACEABLE_MAGIC {
        let mut fp = FormatFingerprint::new(DetectedFormat::Wmf, 1.0);
        fp.details.push("aldus-placeable-wmf".to_string());
        return Some(fp);
    }
    if bytes.len() >= 18
        && (bytes[..4] == [0x01, 0x00, 0x09, 0x00] || bytes[..4] == [0x02, 0x00, 0x09, 0x00])
        && matches!(read_u16_le(bytes, 4), Some(0x0100 | 0x0300))
    {
        let mut fp = FormatFingerprint::new(DetectedFormat::Wmf, 0.96);
        fp.details.push("standard-wmf".to_string());
        return Some(fp);
    }

    None
}

/// PDF 1.0–2.0 detector with bounded `/Encrypt` inspection.
fn fingerprint_pdf(bytes: &[u8]) -> Option<FormatFingerprint> {
    let head = &bytes[..bytes.len().min(1024)];
    let idx = find_subslice(head, b"%PDF-")?;
    let ver_slice = bytes.get(idx + 5..idx + 8)?;
    let major = ver_slice[0].checked_sub(b'0')?;
    if ver_slice[1] != b'.' || !ver_slice[2].is_ascii_digit() {
        return None;
    }
    let minor = ver_slice[2] - b'0';
    if !(major == 1 || (major == 2 && minor == 0)) {
        return None;
    }

    let mut fp = FormatFingerprint::new(DetectedFormat::Pdf, if idx == 0 { 1.0 } else { 0.95 });
    fp.version = Some(DocumentVersion {
        major,
        minor,
        build: 0,
        revision: 0,
    });
    fp.version_string = Some(format!("{major}.{minor}"));

    // Bounded check of tail (trailer / xref stream) and head (linearized PDF) for `/Encrypt`.
    let tail_start = bytes.len().saturating_sub(8192);
    let head_check = &bytes[..bytes.len().min(MAX_HEADER_SCAN_BYTES)];
    let tail_check = &bytes[tail_start..];
    if find_subslice(tail_check, b"/Encrypt").is_some()
        || find_subslice(head_check, b"/Encrypt").is_some()
    {
        fp.is_encrypted = true;
        fp.details.push("pdf-encrypted".to_string());
    }
    Some(fp)
}

/// RTF (`{\rtf...`) detector.
fn fingerprint_rtf(bytes: &[u8]) -> Option<FormatFingerprint> {
    let prefix = &bytes[..bytes.len().min(64)];
    let trimmed = trim_ascii_whitespace_start(prefix);
    if !trimmed.starts_with(b"{\\rtf") {
        return None;
    }
    let mut fp = FormatFingerprint::new(DetectedFormat::Rtf, 0.99);
    if let Some(&d) = trimmed.get(5)
        && d.is_ascii_digit()
    {
        let major = d - b'0';
        fp.version = Some(DocumentVersion {
            major,
            minor: 0,
            build: 0,
            revision: 0,
        });
        fp.version_string = Some(format!("{major}"));
    }
    Some(fp)
}

/// HML (HWPML 2.0..2.91) and generic XML fingerprinter over a bounded prefix.
fn fingerprint_xml_or_hml(bytes: &[u8]) -> Option<FormatFingerprint> {
    let slice = &bytes[..bytes.len().min(MAX_HEADER_SCAN_BYTES)];
    let slice = slice.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(slice);
    let trimmed = trim_ascii_whitespace_start(slice);
    if !trimmed.starts_with(b"<") {
        return None;
    }
    let text = String::from_utf8_lossy(trimmed);
    let upper = text.to_ascii_uppercase();

    if let Some(hwpml_pos) = upper.find("<HWPML") {
        let mut fp = FormatFingerprint::new(DetectedFormat::Hml, 1.0);
        let tag_slice = &text[hwpml_pos..text.len().min(hwpml_pos + 512)];
        if let Some(ver) = extract_xml_attr(tag_slice, "Version")
            .or_else(|| extract_xml_attr(tag_slice, "version"))
        {
            fp.version_string = Some(ver.to_string());
            fp.version = parse_dotted_version(ver);
        }
        if let Some(sub) = extract_xml_attr(tag_slice, "SubVersion")
            .or_else(|| extract_xml_attr(tag_slice, "subversion"))
        {
            fp.details.push(format!("SubVersion={sub}"));
        }
        if let Some(style) = extract_xml_attr(tag_slice, "Style") {
            fp.details.push(format!("Style={style}"));
        }
        return Some(fp);
    }

    if trimmed.starts_with(b"<?xml") {
        return Some(FormatFingerprint::new(DetectedFormat::XmlOther, 0.80));
    }

    None
}

fn parse_dotted_version(s: &str) -> Option<DocumentVersion> {
    let mut parts = s.split('.');
    let major = parts.next()?.trim().parse::<u8>().ok()?;
    let minor = parts
        .next()
        .and_then(|p| p.trim().parse::<u8>().ok())
        .unwrap_or(0);
    let build = parts
        .next()
        .and_then(|p| p.trim().parse::<u8>().ok())
        .unwrap_or(0);
    let revision = parts
        .next()
        .and_then(|p| p.trim().parse::<u8>().ok())
        .unwrap_or(0);
    Some(DocumentVersion {
        major,
        minor,
        build,
        revision,
    })
}

fn extract_xml_attr<'a>(xml: &'a str, attr_name: &str) -> Option<&'a str> {
    let bytes = xml.as_bytes();
    let needle = attr_name.as_bytes();
    let mut i = 0usize;
    while i + needle.len() + 2 <= bytes.len() {
        if bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            let prev_ok = i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || bytes[i - 1] == b':'
                || bytes[i - 1] == b'<';
            let mut j = i + needle.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if prev_ok && j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let start = j + 1;
                    if let Some(rel_end) = bytes[start..].iter().position(|&b| b == quote) {
                        return Some(&xml[start..start + rel_end]);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

#[inline]
fn trim_ascii_whitespace_start(mut b: &[u8]) -> &[u8] {
    while let Some(&first) = b.first() {
        if first.is_ascii_whitespace() {
            b = &b[1..];
        } else {
            break;
        }
    }
    b
}

#[inline]
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let last_start = haystack.len() - needle.len();
    let mut i = 0usize;
    while i <= last_start {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

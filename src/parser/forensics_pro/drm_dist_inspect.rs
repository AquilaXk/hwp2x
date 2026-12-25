//! Hancom Distribution Document (`배포용 문서` / `ViewText`), Password-Crypto &
//! Hidden Metadata Privacy Forensics Inspector.
//!
//! Capabilities:
//! - Complete HWP 5.0 `FileHeader` 32-bit property flag + license flag + `EncryptVersion` +
//!   `KOGL` decoder ([`decode_hwp5_file_header`]) with reserved-tail anomaly detection and
//!   CFB stream consistency cross-checks.
//! - Spec-compliant **read-only** `/ViewText/Section*` `DISTRIBUTE_DOC_DATA` envelope
//!   inspector ([`inspect_viewtext_envelope`]): parses seed, key-slot offset, SHA-1/SHA-256
//!   verification presence, copy/print restriction flags, AES-128-ECB block alignment, and
//!   ciphertext entropy — purely structured metadata inspection without bypassing DRM!
//! - HWPX `META-INF/manifest.xml` encryption strength auditor ([`inspect_hwpx_encryption_manifest`]).
//! - Hidden metadata & privacy leak auditor ([`audit_privacy_leaks`]): uncovers author/reviewer
//!   identities, hidden `/DocHistory` revisions, local Windows/Unix/UNC paths, printer/driver
//!   names, stale `/PrvText` / `/PrvImage` previews, timestamp inversions, and checksum-validated
//!   PII patterns (Korean RRN [`is_valid_korean_rrn`], email, phone, RFC1918 IPv4) with masked
//!   evidence previews.
//!
//! 100% pure safe Rust, zero `unsafe`, WASM32-safe.

use super::polyglot_security::bounded_inflate_deflate;
use super::stream_carver::{carve_zip_local_headers, repair_truncated_utf16le};
use super::{
    FindingCategory, ForensicFinding, ForensicsConfig, RiskSeverity, ZIP_LFH_MAGIC, bytes_to_hex,
    find_subslice,
};
use crate::model::{DocumentVersion, FileHeader};
use crate::parser::binary_pro::cfb_inspector::{
    CFB_MAGIC, compute_shannon_entropy, extract_cfb_stream, inspect_cfb,
};
use crate::parser::hwp5::crypto::sha256;
use crate::parser::hwp5::header::{HWP5_SIGNATURE, parse_model_file_header};
use crate::parser::hwp5::record::{RecordCursor, tags};
use crate::parser::hwp5::summary::parse_summary_information;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// ============================================================================
// 1. FileHeader 32-bit Property, License & Encryption Version Decoders
// ============================================================================

/// Decoded 32-bit HWP 5.0 `FileHeader` property flags (offset `36..40`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FilePropertyFlags {
    pub raw_bits: u32,
    pub compressed: bool,
    pub encrypted: bool,
    pub distribution: bool,
    pub has_script: bool,
    pub drm_protected: bool,
    pub has_xml_template: bool,
    pub has_revision_history: bool,
    pub has_digital_signature: bool,
    pub cert_encrypted: bool,
    pub signature_reserve: bool,
    pub cert_drm: bool,
    pub ccl: bool,
    pub mobile_optimized: bool,
    pub privacy_security: bool,
    pub track_changes: bool,
    pub kogl: bool,
    pub has_video_control: bool,
    pub has_toc_field: bool,
    /// Bits `18..=31` reserved by Hancom spec — non-zero values warrant forensic review.
    pub reserved_unknown_bits: u32,
}

impl FilePropertyFlags {
    /// Decode all 18 documented HWP 5.0 property bits plus reserved bits from raw `u32`.
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            raw_bits: raw,
            compressed: (raw & FileHeader::FLAG_COMPRESSED) != 0,
            encrypted: (raw & FileHeader::FLAG_ENCRYPTED) != 0,
            distribution: (raw & FileHeader::FLAG_DISTRIBUTION) != 0,
            has_script: (raw & FileHeader::FLAG_SCRIPT) != 0,
            drm_protected: (raw & FileHeader::FLAG_DRM) != 0,
            has_xml_template: (raw & FileHeader::FLAG_XML_TEMPLATE) != 0,
            has_revision_history: (raw & FileHeader::FLAG_HISTORY) != 0,
            has_digital_signature: (raw & FileHeader::FLAG_DIGITAL_SIGNATURE) != 0,
            cert_encrypted: (raw & FileHeader::FLAG_CERT_ENCRYPTED) != 0,
            signature_reserve: (raw & FileHeader::FLAG_SIGNATURE_RESERVE) != 0,
            cert_drm: (raw & FileHeader::FLAG_CERT_DRM) != 0,
            ccl: (raw & FileHeader::FLAG_CCL) != 0,
            mobile_optimized: (raw & FileHeader::FLAG_MOBILE) != 0,
            privacy_security: (raw & FileHeader::FLAG_PRIVACY_SECURITY) != 0,
            track_changes: (raw & FileHeader::FLAG_TRACK_CHANGES) != 0,
            kogl: (raw & FileHeader::FLAG_KOGL) != 0,
            has_video_control: (raw & FileHeader::FLAG_VIDEO_CONTROL) != 0,
            has_toc_field: (raw & FileHeader::FLAG_TOC_FIELD) != 0,
            reserved_unknown_bits: raw & !0x0003_FFFF,
        }
    }

    /// List human-readable names of all active property flags.
    pub fn active_flag_names(&self) -> Vec<&'static str> {
        let mut names = Vec::new();
        let pairs: &[(bool, &'static str)] = &[
            (self.compressed, "Compressed"),
            (self.encrypted, "Encrypted"),
            (self.distribution, "DistDoc"),
            (self.has_script, "Script"),
            (self.drm_protected, "DrmProtected"),
            (self.has_xml_template, "XmlTemplate"),
            (self.has_revision_history, "RevisionHistory"),
            (self.has_digital_signature, "DigitalSignature"),
            (self.cert_encrypted, "CertEncrypted"),
            (self.signature_reserve, "SignatureReserve"),
            (self.cert_drm, "CertDrm"),
            (self.ccl, "CCL"),
            (self.mobile_optimized, "MobileOptimized"),
            (self.privacy_security, "PrivacySecurity"),
            (self.track_changes, "TrackChanges"),
            (self.kogl, "KOGL"),
            (self.has_video_control, "VideoControl"),
            (self.has_toc_field, "TocField"),
        ];
        for &(flag, name) in pairs {
            if flag {
                names.push(name);
            }
        }
        names
    }
}

/// Decoded HWP 5.0 `FileHeader` 32-bit license/restriction word (offset `40..44`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LicenseFlags {
    pub raw_bits: u32,
    /// Bit 0: CCL license metadata present / commercial-use restriction flag.
    pub ccl_info: bool,
    /// Bit 1: Copy / replication protection flag (`CopyProtect`).
    pub copy_protect: bool,
    /// Bit 2: Print protection flag (`PrintProtect`).
    pub print_protect: bool,
    /// Bit 3: Derivative works prohibited (`NoDerivatives`).
    pub no_derivatives: bool,
    /// Bit 4: Share-alike requirement (`ShareAlike`).
    pub share_alike: bool,
    /// Upper undocumented bits (`5..=31`).
    pub extra_bits: u32,
}

impl LicenseFlags {
    pub const BIT_CCL_INFO: u32 = 1 << 0;
    pub const BIT_COPY_PROTECT: u32 = 1 << 1;
    pub const BIT_PRINT_PROTECT: u32 = 1 << 2;
    pub const BIT_NO_DERIVATIVES: u32 = 1 << 3;
    pub const BIT_SHARE_ALIKE: u32 = 1 << 4;

    pub const fn from_raw(raw: u32) -> Self {
        Self {
            raw_bits: raw,
            ccl_info: (raw & Self::BIT_CCL_INFO) != 0,
            copy_protect: (raw & Self::BIT_COPY_PROTECT) != 0,
            print_protect: (raw & Self::BIT_PRINT_PROTECT) != 0,
            no_derivatives: (raw & Self::BIT_NO_DERIVATIVES) != 0,
            share_alike: (raw & Self::BIT_SHARE_ALIKE) != 0,
            extra_bits: raw & !0x1F,
        }
    }

    pub const fn has_any_restriction(&self) -> bool {
        self.copy_protect || self.print_protect || self.no_derivatives
    }
}

/// Decoded HWP 5.0 `EncryptVersion` (offset `44..48`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EncryptVersionKind {
    #[default]
    None,
    Hwp25Legacy,
    Hwp30To5024,
    Hwp5025Standard,
    Hwp5030AesSha256,
    Unknown(u32),
}

impl EncryptVersionKind {
    pub const fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::None,
            1 => Self::Hwp25Legacy,
            2 => Self::Hwp30To5024,
            3 => Self::Hwp5025Standard,
            4 => Self::Hwp5030AesSha256,
            other => Self::Unknown(other),
        }
    }

    pub const fn is_weak_legacy(self) -> bool {
        matches!(self, Self::Hwp25Legacy | Self::Hwp30To5024)
    }
}

/// Korea Open Government License (`공공누리` KOGL) metadata from `FileHeader`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KoglLicenseInfo {
    pub kogl_enabled: bool,
    pub country_code: u8,
    pub country_label: String,
}

impl KoglLicenseInfo {
    pub fn from_header(kogl_enabled: bool, country_code: u8) -> Self {
        let country_label = match country_code {
            0 => "Unspecified".to_string(),
            6 => "KOR (Republic of Korea)".to_string(),
            15 => "USA (United States)".to_string(),
            other => format!("Code({other})"),
        };
        Self {
            kogl_enabled,
            country_code,
            country_label,
        }
    }
}

/// Complete forensic decode of a 256-byte HWP 5.0 `FileHeader` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedFileHeader {
    pub signature_valid: bool,
    pub raw_len: usize,
    pub version: DocumentVersion,
    pub properties: FilePropertyFlags,
    pub license: LicenseFlags,
    pub encrypt_version: EncryptVersionKind,
    pub kogl: KoglLicenseInfo,
    /// Count of non-zero bytes inside reserved padding `[49..256]` (potential hidden watermark/stego).
    pub reserved_tail_non_zero_bytes: usize,
}

/// Decode a raw HWP 5.0 `FileHeader` stream into structured forensic flags & license metadata.
pub fn decode_hwp5_file_header(data: &[u8]) -> crate::error::Result<DecodedFileHeader> {
    let fh = parse_model_file_header(data)?;
    let properties = FilePropertyFlags::from_raw(fh.flags);
    let license = LicenseFlags::from_raw(fh.license_flags);
    let encrypt_version = EncryptVersionKind::from_raw(fh.encrypt_version);
    let kogl = KoglLicenseInfo::from_header(properties.kogl, fh.kogl_country);

    let reserved_tail_non_zero_bytes = if data.len() > 49 {
        data[49..data.len().min(256)]
            .iter()
            .filter(|&&b| b != 0)
            .count()
    } else {
        0
    };

    Ok(DecodedFileHeader {
        signature_valid: data.len() >= HWP5_SIGNATURE.len()
            && data[..HWP5_SIGNATURE.len()] == *HWP5_SIGNATURE,
        raw_len: data.len(),
        version: fh.version,
        properties,
        license,
        encrypt_version,
        kogl,
        reserved_tail_non_zero_bytes,
    })
}

// ============================================================================
// 2. Read-Only Spec-Compliant ViewText Distribution Envelope Inspector
// ============================================================================

/// Distribution document (`배포용 문서`) permission flags decoded from `DISTRIBUTE_DOC_DATA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DistDocPermissionFlags {
    pub copy_prohibited: bool,
    pub print_prohibited: bool,
    pub raw_permission_word: u32,
}

/// Read-only forensic summary of a `/ViewText/Section*` distribution envelope.
///
/// Inspects the 256-byte `DISTRIBUTE_DOC_DATA` record header and ciphertext properties
/// strictly per public HWP 5.0 specification without exposing raw key material or bypassing DRM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewTextSectionEnvelope {
    pub stream_path: String,
    pub raw_stream_len: usize,
    pub has_distribute_record: bool,
    pub record_tag_id: u16,
    pub record_payload_len: usize,
    /// 32-bit seed used by Hancom's public MSVC-LCG header unmasking schedule.
    pub seed: u32,
    /// Key slot offset `4 + (seed & 0x0F)` inside the 256-byte distribution record.
    pub key_slot_offset: usize,
    /// SHA-256 fingerprint of the 256-byte `DISTRIBUTE_DOC_DATA` record (never exposes raw key).
    pub envelope_sha256_hex: String,
    /// Cipher specification per HWP 5.0 distribution document spec (`AES-128-ECB`).
    pub cipher_spec: String,
    /// Digest specification detected from header layout (`SHA-256` vs `SHA-1` / `None`).
    pub digest_spec: String,
    pub permissions: DistDocPermissionFlags,
    pub ciphertext_offset: usize,
    pub ciphertext_len: usize,
    pub is_aes_block_aligned: bool,
    pub ciphertext_entropy: f64,
}

/// Public MSVC-compatible LCG used solely for spec-compliant read-only header inspection.
struct SpecMsvcLcg {
    state: u32,
}

impl SpecMsvcLcg {
    const fn new(seed: u32) -> Self {
        Self { state: seed }
    }

    fn next_rand(&mut self) -> u32 {
        self.state = self.state.wrapping_mul(214_013).wrapping_add(2_531_011);
        (self.state >> 16) & 0x7FFF
    }
}

/// Inspect a `/ViewText/Section*` stream envelope cleanly in read-only mode.
pub fn inspect_viewtext_envelope(stream_path: &str, raw: &[u8]) -> Option<ViewTextSectionEnvelope> {
    if raw.len() < 4 {
        return None;
    }
    let first = RecordCursor::new(raw).next()?;
    let has_dist = first.tag_id == tags::DISTRIBUTE_DOC_DATA && first.data.len() >= 256;
    if !has_dist {
        return Some(ViewTextSectionEnvelope {
            stream_path: stream_path.to_string(),
            raw_stream_len: raw.len(),
            has_distribute_record: false,
            record_tag_id: first.tag_id,
            record_payload_len: first.data.len(),
            seed: 0,
            key_slot_offset: 0,
            envelope_sha256_hex: bytes_to_hex(&sha256(first.data)),
            cipher_spec: "Unknown".to_string(),
            digest_spec: "None".to_string(),
            permissions: DistDocPermissionFlags::default(),
            ciphertext_offset: 4 + first.data.len(),
            ciphertext_len: raw.len().saturating_sub(4 + first.data.len()),
            is_aes_block_aligned: false,
            ciphertext_entropy: 0.0,
        });
    }

    let dist = &first.data[..256];
    let seed = u32::from_le_bytes([dist[0], dist[1], dist[2], dist[3]]);
    let key_slot_offset = 4 + ((seed & 0x0F) as usize);
    let envelope_sha256_hex = bytes_to_hex(&sha256(dist));

    // Unmask header metadata per HWP 5.0 spec to inspect digest/permission flags only.
    let mut rng = SpecMsvcLcg::new(seed);
    let mut unmasked = [0u8; 256];
    unmasked[..4].copy_from_slice(&dist[..4]);
    let mut pos = 4usize;
    let mut mask_val = 0u8;
    let mut repeat = 0usize;
    while pos < 256 {
        if repeat == 0 {
            mask_val = (rng.next_rand() & 0xFF) as u8;
            repeat = ((rng.next_rand() & 0x0F) as usize) + 1;
        }
        unmasked[pos] = dist[pos] ^ mask_val;
        pos += 1;
        repeat -= 1;
    }

    // Inspect hash presence after the 16-byte key slot (HWP 5.0.2.x SHA-1 = 20B, 5.0.3.x+ SHA-256 = 32B)
    let hash_start = key_slot_offset + 16;
    let hash_region = &unmasked[hash_start..(hash_start + 80).min(256)];
    let non_zero_in_first_20 = hash_region.iter().take(20).filter(|&&b| b != 0).count();
    let non_zero_in_20_to_32 = hash_region
        .iter()
        .skip(20)
        .take(12)
        .filter(|&&b| b != 0)
        .count();
    let digest_spec = if non_zero_in_20_to_32 >= 4 && non_zero_in_first_20 >= 8 {
        "SHA-256 (HWP 5.0.3.x+)".to_string()
    } else if non_zero_in_first_20 >= 8 {
        "SHA-1 (HWP 5.0.2.x)".to_string()
    } else {
        "Unspecified / Zeroed".to_string()
    };

    // Permission metadata word sits at tail of unmasked 256-byte block when populated by Hancom Office
    let perm_word =
        u32::from_le_bytes([unmasked[252], unmasked[253], unmasked[254], unmasked[255]]);
    let permissions = DistDocPermissionFlags {
        copy_prohibited: (perm_word & 0x01) != 0,
        print_prohibited: (perm_word & 0x02) != 0,
        raw_permission_word: perm_word,
    };

    let header_len = if first.data.len() >= 0xFFF { 8 } else { 4 } + first.data.len();
    let ciphertext = raw.get(header_len..).unwrap_or(&[]);
    let is_aes_block_aligned = !ciphertext.is_empty() && ciphertext.len().is_multiple_of(16);
    let ciphertext_entropy = compute_shannon_entropy(ciphertext);

    Some(ViewTextSectionEnvelope {
        stream_path: stream_path.to_string(),
        raw_stream_len: raw.len(),
        has_distribute_record: true,
        record_tag_id: first.tag_id,
        record_payload_len: first.data.len(),
        seed,
        key_slot_offset,
        envelope_sha256_hex,
        cipher_spec: "AES-128-ECB".to_string(),
        digest_spec,
        permissions,
        ciphertext_offset: header_len,
        ciphertext_len: ciphertext.len(),
        is_aes_block_aligned,
        ciphertext_entropy,
    })
}

// ============================================================================
// 3. HWPX Encryption Manifest & Certificate Metadata Inspector
// ============================================================================

/// Audit of an HWPX `META-INF/manifest.xml` encryption metadata block.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HwpxEncryptionAudit {
    pub encrypted_entry_count: usize,
    pub cipher_algorithms: Vec<String>,
    pub checksum_algorithms: Vec<String>,
    pub kdf_algorithms: Vec<String>,
    pub min_pbkdf2_iterations: Option<u32>,
    pub has_weak_crypto: bool,
    pub warnings: Vec<String>,
}

/// Inspect HWPX `META-INF/manifest.xml` encryption descriptors for cipher & KDF strength.
pub fn inspect_hwpx_encryption_manifest(manifest_xml: &str) -> HwpxEncryptionAudit {
    let mut audit = HwpxEncryptionAudit::default();
    let lower = manifest_xml.to_ascii_lowercase();
    audit.encrypted_entry_count = lower.matches("encryption-data").count();
    if audit.encrypted_entry_count == 0 {
        return audit;
    }

    for attr in extract_xml_attr_values(manifest_xml, "algorithm-name") {
        if !audit.cipher_algorithms.contains(&attr) {
            let a_low = attr.to_ascii_lowercase();
            if a_low.contains("ecb") || a_low.contains("des") || a_low.contains("rc4") {
                audit.has_weak_crypto = true;
                audit.warnings.push(format!(
                    "Weak cipher algorithm declared in HWPX manifest: {attr}"
                ));
            }
            audit.cipher_algorithms.push(attr);
        }
    }

    for attr in extract_xml_attr_values(manifest_xml, "checksum-type") {
        if !audit.checksum_algorithms.contains(&attr) {
            if attr.to_ascii_lowercase().contains("sha1") {
                audit.has_weak_crypto = true;
                audit.warnings.push(format!(
                    "Legacy SHA-1 checksum declared in HWPX manifest: {attr}"
                ));
            }
            audit.checksum_algorithms.push(attr);
        }
    }

    for attr in extract_xml_attr_values(manifest_xml, "key-derivation-name") {
        if !audit.kdf_algorithms.contains(&attr) {
            audit.kdf_algorithms.push(attr);
        }
    }

    for iter_str in extract_xml_attr_values(manifest_xml, "iteration-count") {
        if let Ok(iters) = iter_str.trim().parse::<u32>() {
            audit.min_pbkdf2_iterations = Some(
                audit
                    .min_pbkdf2_iterations
                    .map_or(iters, |cur| cur.min(iters)),
            );
            if iters < 10_000 {
                audit.has_weak_crypto = true;
                audit.warnings.push(format!(
                    "Low PBKDF2 iteration count ({iters} < 10,000) in HWPX manifest."
                ));
            }
        }
    }

    audit
}

fn extract_xml_attr_values(xml: &str, attr_name: &str) -> Vec<String> {
    let mut vals = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let needle = format!("{}=", attr_name.to_ascii_lowercase());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(&needle) {
        let after = pos + rel + needle.len();
        let rest = xml[after..].trim_start();
        let bytes = rest.as_bytes();
        if let Some(&q) = bytes.first()
            && (q == b'"' || q == b'\'')
            && let Some(end_rel) = rest[1..].find(q as char)
        {
            vals.push(rest[1..1 + end_rel].to_string());
            pos = after + end_rel + 2;
            continue;
        }
        pos = after;
    }
    vals
}

/// Summary of certificate / DRM storage metadata extracted without attempting decryption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertMetadataSummary {
    pub stream_path: String,
    pub byte_len: usize,
    pub sha256_hex: String,
    pub detected_vendor_hints: Vec<String>,
    pub extracted_dn_strings: Vec<String>,
}

fn inspect_cert_or_drm_stream(path: &str, raw: &[u8]) -> CertMetadataSummary {
    let mut vendor_hints = Vec::new();
    let vendors: &[(&[u8], &str)] = &[
        (b"Fasoo", "Fasoo DRM"),
        (b"MarkAny", "MarkAny DRM"),
        (b"SoftCamp", "SoftCamp Document Security"),
        (b"Hancom", "Hancom CertDRM"),
        (b"SignKorea", "SignKorea PKI"),
        (b"KICA", "KICA Korea Information Certificate Authority"),
        (b"yessign", "yessign KFTC PKI"),
    ];
    for &(pat, label) in vendors {
        if find_subslice(raw, pat).is_some() {
            vendor_hints.push(label.to_string());
        }
    }

    // Extract printable ASN.1/ASCII DN-like strings (`CN=`, `O=`, `OU=`) conservatively
    let mut dn_strings = Vec::new();
    for prefix in [b"CN=" as &[u8], b"O=", b"OU="] {
        let mut cur = 0usize;
        while cur + prefix.len() < raw.len() && dn_strings.len() < 8 {
            let Some(rel) = find_subslice(&raw[cur..], prefix) else {
                break;
            };
            let start = cur + rel;
            let mut end = start + prefix.len();
            while end < raw.len()
                && end - start < 96
                && raw[end].is_ascii_graphic()
                && !matches!(raw[end], b'<' | b'>')
            {
                end += 1;
            }
            if end > start + prefix.len() {
                let s = String::from_utf8_lossy(&raw[start..end]).into_owned();
                if !dn_strings.contains(&s) {
                    dn_strings.push(s);
                }
            }
            cur = end.max(start + prefix.len());
        }
    }

    CertMetadataSummary {
        stream_path: path.to_string(),
        byte_len: raw.len(),
        sha256_hex: bytes_to_hex(&sha256(raw)),
        detected_vendor_hints: vendor_hints,
        extracted_dn_strings: dn_strings,
    }
}

/// Unified DRM, distribution, and encryption inspection report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DrmInspectionReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_header: Option<DecodedFileHeader>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub viewtext_envelopes: Vec<ViewTextSectionEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwpx_encryption: Option<HwpxEncryptionAudit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cert_and_drm_streams: Vec<CertMetadataSummary>,
    pub flag_consistency_warnings: Vec<String>,
    pub findings: Vec<ForensicFinding>,
}

/// Inspect HWP 5.0 `FileHeader`, `/ViewText/Section*` distribution envelopes, DRM/Cert streams,
/// and HWPX `META-INF/manifest.xml` encryption descriptors.
pub fn inspect_drm_and_distribution(data: &[u8], config: &ForensicsConfig) -> DrmInspectionReport {
    let mut report = DrmInspectionReport::default();

    // Case A: HWP 5.0 OLE2 CFB container
    if data.len() >= 8
        && data[..8] == CFB_MAGIC
        && let Ok(fh_bytes) = extract_cfb_stream(data, "/FileHeader")
        && let Ok(decoded) = decode_hwp5_file_header(&fh_bytes)
    {
        if decoded.properties.distribution {
            report.findings.push(
                    ForensicFinding::new(
                        "FOR-DRM-001",
                        RiskSeverity::Info,
                        FindingCategory::DrmProtection,
                        "Hancom Distribution Document (`배포용 문서`) detected",
                        format!(
                            "HWP {} with active flags {:?}; copy_protect={}, print_protect={}.",
                            decoded.version,
                            decoded.properties.active_flag_names(),
                            decoded.license.copy_protect,
                            decoded.license.print_protect
                        ),
                    )
                    .with_stream("/FileHeader")
                    .with_recommendation(
                        "Inspect ViewText envelope metadata in read-only mode; respect document distribution restrictions.",
                    ),
                );
        }
        if decoded.properties.drm_protected || decoded.properties.cert_drm {
            report.findings.push(
                    ForensicFinding::new(
                        "FOR-DRM-002",
                        RiskSeverity::Info,
                        FindingCategory::DrmProtection,
                        "DRM / Certificate-DRM protection flag set",
                        format!(
                            "drm_protected={}, cert_drm={}, cert_encrypted={}.",
                            decoded.properties.drm_protected,
                            decoded.properties.cert_drm,
                            decoded.properties.cert_encrypted
                        ),
                    )
                    .with_stream("/FileHeader")
                    .with_recommendation(
                        "DRM-protected payloads cannot be parsed without authorized enterprise DRM decryption.",
                    ),
                );
        }
        if decoded.properties.encrypted && decoded.encrypt_version.is_weak_legacy() {
            report.findings.push(
                    ForensicFinding::new(
                        "FOR-DRM-003",
                        RiskSeverity::Medium,
                        FindingCategory::DrmProtection,
                        "Legacy weak HWP password encryption version",
                        format!(
                            "Document uses legacy EncryptVersion {:?} instead of HWP 5.0.3.0+ AES/SHA-256.",
                            decoded.encrypt_version
                        ),
                    )
                    .with_stream("/FileHeader")
                    .with_recommendation("Re-encrypt sensitive documents with modern HWPX / AES-256."),
                );
        }
        if decoded.properties.reserved_unknown_bits != 0 && config.strict_mode {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-DRM-004",
                    RiskSeverity::Low,
                    FindingCategory::DrmProtection,
                    "Undocumented reserved FileHeader property bits set",
                    format!(
                        "Reserved FileHeader bits 0x{:08X} are non-zero.",
                        decoded.properties.reserved_unknown_bits
                    ),
                )
                .with_stream("/FileHeader")
                .with_recommendation(
                    "Investigate non-standard Hancom flags or custom tool tampering.",
                ),
            );
        }
        if decoded.reserved_tail_non_zero_bytes > 0 {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-DRM-005",
                    RiskSeverity::Low,
                    FindingCategory::PrivacyLeak,
                    "Non-zero bytes in reserved FileHeader padding `[49..256]`",
                    format!(
                        "Found {} non-zero byte(s) in normally zero-filled FileHeader tail.",
                        decoded.reserved_tail_non_zero_bytes
                    ),
                )
                .with_stream("/FileHeader")
                .with_recommendation(
                    "Inspect FileHeader tail for custom watermarks or hidden metadata.",
                ),
            );
        }

        // Cross-check streams against FileHeader flags
        if let Ok(cfb_rep) = inspect_cfb(data) {
            let mut has_bodytext = false;
            let mut has_viewtext = false;
            let mut has_scripts = false;
            let mut has_history = false;

            for st in &cfb_rep.streams {
                let low = st.path.to_ascii_lowercase();
                if low.starts_with("/bodytext/") {
                    has_bodytext = true;
                } else if low.starts_with("/viewtext/section") {
                    has_viewtext = true;
                    if let Ok(raw) = extract_cfb_stream(data, &st.path)
                        && let Some(env) = inspect_viewtext_envelope(&st.path, &raw)
                    {
                        report.viewtext_envelopes.push(env);
                    }
                } else if low.starts_with("/scripts/") {
                    has_scripts = true;
                } else if low.starts_with("/dochistory/") {
                    has_history = true;
                } else if (low.contains("drm") || low.contains("cert") || low.contains("sign"))
                    && let Ok(raw) = extract_cfb_stream(data, &st.path)
                {
                    report
                        .cert_and_drm_streams
                        .push(inspect_cert_or_drm_stream(&st.path, &raw));
                }
            }

            if has_scripts && !decoded.properties.has_script {
                let msg = "Stealth script mismatch: `/Scripts/` stream exists while FileHeader FLAG_SCRIPT is unset.".to_string();
                report.flag_consistency_warnings.push(msg.clone());
                report.findings.push(
                    ForensicFinding::new(
                        "FOR-DRM-006",
                        RiskSeverity::High,
                        FindingCategory::EmbeddedExploit,
                        "Stealth HWP5 script stream contradicts FileHeader flag",
                        msg,
                    )
                    .with_recommendation(
                        "Treat flag-contradicting `/Scripts/` streams as evasive active content.",
                    ),
                );
            }
            if has_history && !decoded.properties.has_revision_history {
                let msg =
                    "Hidden revision history: `/DocHistory/` exists while FLAG_HISTORY is unset."
                        .to_string();
                report.flag_consistency_warnings.push(msg.clone());
                report.findings.push(
                    ForensicFinding::new(
                        "FOR-DRM-007",
                        RiskSeverity::Medium,
                        FindingCategory::PrivacyLeak,
                        "Hidden `/DocHistory/` contradicts FileHeader flag",
                        msg,
                    )
                    .with_recommendation(
                        "Strip `/DocHistory/` streams before external publication.",
                    ),
                );
            }
            if decoded.properties.distribution && has_bodytext && has_viewtext {
                let msg = "Dual stream anomaly: distribution document contains BOTH `/BodyText` and `/ViewText`.".to_string();
                report.flag_consistency_warnings.push(msg.clone());
                report.findings.push(
                    ForensicFinding::new(
                        "FOR-DRM-008",
                        RiskSeverity::Medium,
                        FindingCategory::DrmProtection,
                        "Dual `/BodyText` + `/ViewText` streams in distribution document",
                        msg,
                    )
                    .with_recommendation(
                        "Verify whether unencrypted `/BodyText` shadows restricted `/ViewText`.",
                    ),
                );
            }
        }

        report.file_header = Some(decoded);
    }

    // Case B: HWPX ZIP container (`META-INF/manifest.xml`)
    if data.len() >= 4 && data[..4] == ZIP_LFH_MAGIC {
        let carved = carve_zip_local_headers(data, config);
        for entry in &carved.entries {
            if entry.name.eq_ignore_ascii_case("META-INF/manifest.xml") {
                let xml = String::from_utf8_lossy(&entry.payload);
                let audit = inspect_hwpx_encryption_manifest(&xml);
                if audit.encrypted_entry_count > 0 {
                    let sev = if audit.has_weak_crypto {
                        RiskSeverity::Medium
                    } else {
                        RiskSeverity::Info
                    };
                    report.findings.push(
                        ForensicFinding::new(
                            "FOR-DRM-009",
                            sev,
                            FindingCategory::DrmProtection,
                            "HWPX XML encryption manifest inspected",
                            format!(
                                "{} encrypted entry(ies); ciphers={:?}, min_pbkdf2_iters={:?}, warnings={:?}.",
                                audit.encrypted_entry_count,
                                audit.cipher_algorithms,
                                audit.min_pbkdf2_iterations,
                                audit.warnings
                            ),
                        )
                        .with_stream("META-INF/manifest.xml")
                        .with_recommendation(
                            "Use AES-256-CBC with SHA-256 and >= 100,000 PBKDF2 iterations for HWPX encryption.",
                        ),
                    );
                    report.hwpx_encryption = Some(audit);
                }
            }
        }
    }

    report
}

// ============================================================================
// 4. Hidden Metadata, Revision, Author, Printer, Path & PII Privacy Auditor
// ============================================================================

/// Category of privacy or metadata leak uncovered by [`audit_privacy_leaks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrivacyLeakKind {
    AuthorIdentity,
    RevisionHistory,
    LocalPathLeak,
    PrinterLeak,
    StalePreviewLeak,
    TimestampAnomaly,
    EmailAddress,
    InternalIpAddress,
    PhoneNumber,
    KoreanRrn,
    TrackChangeAuthor,
    HiddenCommentOrMemo,
}

impl PrivacyLeakKind {
    pub const fn default_severity(self) -> RiskSeverity {
        match self {
            Self::KoreanRrn => RiskSeverity::High,
            Self::RevisionHistory
            | Self::LocalPathLeak
            | Self::InternalIpAddress
            | Self::StalePreviewLeak => RiskSeverity::Medium,
            Self::AuthorIdentity
            | Self::PrinterLeak
            | Self::TimestampAnomaly
            | Self::EmailAddress
            | Self::PhoneNumber
            | Self::TrackChangeAuthor
            | Self::HiddenCommentOrMemo => RiskSeverity::Low,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AuthorIdentity => "author_identity",
            Self::RevisionHistory => "revision_history",
            Self::LocalPathLeak => "local_path_leak",
            Self::PrinterLeak => "printer_leak",
            Self::StalePreviewLeak => "stale_preview_leak",
            Self::TimestampAnomaly => "timestamp_anomaly",
            Self::EmailAddress => "email_address",
            Self::InternalIpAddress => "internal_ip_address",
            Self::PhoneNumber => "phone_number",
            Self::KoreanRrn => "korean_rrn",
            Self::TrackChangeAuthor => "track_change_author",
            Self::HiddenCommentOrMemo => "hidden_comment_or_memo",
        }
    }
}

/// Individual privacy or hidden-metadata leak finding (with sensitive PII masked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyLeak {
    pub kind: PrivacyLeakKind,
    pub severity: RiskSeverity,
    pub source_stream: String,
    pub field_name: String,
    pub masked_value: String,
    pub detail: String,
}

/// Complete privacy & metadata forensics audit report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PrivacyAudit {
    pub leaks: Vec<PrivacyLeak>,
    pub detected_authors: Vec<String>,
    pub detected_paths: Vec<String>,
    pub detected_printers: Vec<String>,
    pub history_streams: Vec<String>,
    pub has_preview_text: bool,
    pub has_preview_image: bool,
    pub privacy_risk_score: u8,
    pub sanitization_checklist: Vec<String>,
}

impl PrivacyAudit {
    /// Convert privacy leaks into unified [`ForensicFinding`] records.
    pub fn to_forensic_findings(&self) -> Vec<ForensicFinding> {
        self.leaks
            .iter()
            .enumerate()
            .map(|(idx, leak)| {
                ForensicFinding::new(
                    format!("FOR-PRIV-{:03}", idx + 1),
                    leak.severity,
                    FindingCategory::PrivacyLeak,
                    format!("Metadata / privacy leak ({})", leak.kind.as_str()),
                    format!(
                        "[{}] {}: {} ({})",
                        leak.source_stream, leak.field_name, leak.masked_value, leak.detail
                    ),
                )
                .with_stream(leak.source_stream.clone())
                .with_recommendation(
                    "Run `document_core::sanitize_document_deep` and strip summary/history/preview metadata before sharing.",
                )
                .with_tag(leak.kind.as_str())
            })
            .collect()
    }
}

/// Validate a 13-digit Korean Resident Registration Number (`YYMMDD-GXXXXXX` or `YYMMDDGXXXXXX`)
/// using date bounds, century/gender digit (`1..=8`), and the statutory modulo-11 checksum.
pub fn is_valid_korean_rrn(candidate: &str) -> bool {
    let digits: Vec<u8> = candidate
        .bytes()
        .filter(|b| b.is_ascii_digit())
        .map(|b| b - b'0')
        .collect();
    if digits.len() != 13 {
        return false;
    }
    let month = digits[2] * 10 + digits[3];
    let day = digits[4] * 10 + digits[5];
    let gender = digits[6];
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(1..=8).contains(&gender) {
        return false;
    }
    const WEIGHTS: [u32; 12] = [2, 3, 4, 5, 6, 7, 8, 9, 2, 3, 4, 5];
    let mut sum = 0u32;
    for (i, &w) in WEIGHTS.iter().enumerate() {
        sum += u32::from(digits[i]) * w;
    }
    let check = (11 - (sum % 11)) % 10;
    check == u32::from(digits[12])
}

/// Run a comprehensive hidden-metadata and privacy leak audit on HWP5, HWPX, or HML bytes.
pub fn audit_privacy_leaks(data: &[u8], config: &ForensicsConfig) -> PrivacyAudit {
    let mut audit = PrivacyAudit::default();
    let mut seen_keys: HashSet<String> = HashSet::new();

    // Helper to record deduplicated leaks
    let mut push_leak = |audit: &mut PrivacyAudit, leak: PrivacyLeak| {
        let key = format!(
            "{:?}|{}|{}|{}",
            leak.kind, leak.source_stream, leak.field_name, leak.masked_value
        );
        if seen_keys.insert(key) {
            audit.leaks.push(leak);
        }
    };

    if data.len() >= 8 && data[..8] == CFB_MAGIC {
        audit_hwp5_privacy(data, config, &mut audit, &mut push_leak);
    } else if data.len() >= 4 && data[..4] == ZIP_LFH_MAGIC {
        audit_hwpx_privacy(data, config, &mut audit, &mut push_leak);
    } else {
        let text = String::from_utf8_lossy(data);
        scan_text_for_privacy_leaks(&text, "raw_document", &mut audit, &mut push_leak);
    }

    // Compute normalized 0..=100 privacy score & actionable sanitization checklist
    let mut raw_score = 0u32;
    for leak in &audit.leaks {
        raw_score = raw_score.saturating_add(leak.severity.score_weight());
    }
    audit.privacy_risk_score = raw_score.min(100) as u8;

    if !audit.detected_authors.is_empty() {
        audit
            .sanitization_checklist
            .push("Clear Author / LastSavedBy / TrackChangeAuthor metadata.".to_string());
    }
    if !audit.history_streams.is_empty() {
        audit
            .sanitization_checklist
            .push("Purge `/DocHistory/*` revision history streams.".to_string());
    }
    if !audit.detected_paths.is_empty() {
        audit.sanitization_checklist.push(
            "Remove local filesystem and UNC paths from link/OLE/image metadata.".to_string(),
        );
    }
    if !audit.detected_printers.is_empty() {
        audit
            .sanitization_checklist
            .push("Strip cached local printer/driver names from document settings.".to_string());
    }
    if audit.has_preview_text || audit.has_preview_image {
        audit.sanitization_checklist.push(
            "Regenerate or strip `/PrvText` and `/PrvImage` previews after redaction.".to_string(),
        );
    }

    audit
}

fn audit_hwp5_privacy<F>(
    data: &[u8],
    config: &ForensicsConfig,
    audit: &mut PrivacyAudit,
    push_leak: &mut F,
) where
    F: FnMut(&mut PrivacyAudit, PrivacyLeak),
{
    let Ok(cfb_rep) = inspect_cfb(data) else {
        return;
    };

    let is_compressed = extract_cfb_stream(data, "/FileHeader")
        .ok()
        .and_then(|fh| parse_model_file_header(&fh).ok())
        .map(|fh| fh.is_compressed())
        .unwrap_or(true);

    // 1. OLE `\x05HwpSummaryInformation` & `\x05SummaryInformation`
    for sum_path in ["/\x05HwpSummaryInformation", "/\x05SummaryInformation"] {
        if let Ok(raw) = extract_cfb_stream(data, sum_path)
            && let Some(info) = parse_summary_information(&raw)
        {
            if !info.author.trim().is_empty() {
                if !audit.detected_authors.contains(&info.author) {
                    audit.detected_authors.push(info.author.clone());
                }
                push_leak(
                    audit,
                    PrivacyLeak {
                        kind: PrivacyLeakKind::AuthorIdentity,
                        severity: RiskSeverity::Low,
                        source_stream: sum_path.to_string(),
                        field_name: "Author".to_string(),
                        masked_value: info.author.clone(),
                        detail: "Author name embedded in OLE SummaryInformation.".to_string(),
                    },
                );
            }
            if !info.last_saved_by.trim().is_empty() {
                if !audit.detected_authors.contains(&info.last_saved_by) {
                    audit.detected_authors.push(info.last_saved_by.clone());
                }
                push_leak(
                    audit,
                    PrivacyLeak {
                        kind: PrivacyLeakKind::AuthorIdentity,
                        severity: RiskSeverity::Low,
                        source_stream: sum_path.to_string(),
                        field_name: "LastSavedBy".to_string(),
                        masked_value: info.last_saved_by.clone(),
                        detail: "Last-saved username embedded in OLE SummaryInformation."
                            .to_string(),
                    },
                );
            }
            if !info.comments.trim().is_empty() {
                push_leak(
                    audit,
                    PrivacyLeak {
                        kind: PrivacyLeakKind::HiddenCommentOrMemo,
                        severity: RiskSeverity::Low,
                        source_stream: sum_path.to_string(),
                        field_name: "Comments".to_string(),
                        masked_value: truncate_preview(&info.comments, 64),
                        detail: "Non-empty Comments field in SummaryInformation.".to_string(),
                    },
                );
            }
            if !info.created.is_empty() && !info.modified.is_empty() && info.modified < info.created
            {
                push_leak(
                    audit,
                    PrivacyLeak {
                        kind: PrivacyLeakKind::TimestampAnomaly,
                        severity: RiskSeverity::Low,
                        source_stream: sum_path.to_string(),
                        field_name: "Created/Modified".to_string(),
                        masked_value: format!("{} > {}", info.created, info.modified),
                        detail: "Timestamp inversion: modified date precedes created date."
                            .to_string(),
                    },
                );
            }
            // Scan all summary fields for paths/emails/PII
            let combined = format!(
                "{} {} {} {} {}",
                info.title, info.subject, info.keywords, info.comments, info.author
            );
            scan_text_for_privacy_leaks(&combined, sum_path, audit, push_leak);
        }
    }

    // 2. Inspect CFB streams: DocHistory, PrvText, PrvImage, DocInfo, BodyText, DocOptions
    for st in &cfb_rep.streams {
        let low = st.path.to_ascii_lowercase();
        if low.starts_with("/dochistory/") {
            audit.history_streams.push(st.path.clone());
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::RevisionHistory,
                    severity: RiskSeverity::Medium,
                    source_stream: st.path.clone(),
                    field_name: "DocHistory".to_string(),
                    masked_value: format!("{} bytes", st.stream_size),
                    detail:
                        "Hidden Hancom revision history stream may expose prior unredacted drafts."
                            .to_string(),
                },
            );
            continue;
        }
        if low == "/prvtext" {
            if let Ok(raw) = extract_cfb_stream(data, &st.path) {
                let rep = repair_truncated_utf16le(&raw, false);
                let preview = rep.text.trim();
                if !preview.is_empty() {
                    audit.has_preview_text = true;
                    push_leak(
                        audit,
                        PrivacyLeak {
                            kind: PrivacyLeakKind::StalePreviewLeak,
                            severity: RiskSeverity::Medium,
                            source_stream: st.path.clone(),
                            field_name: "PrvText".to_string(),
                            masked_value: truncate_preview(preview, 64),
                            detail: "Unencrypted UTF-16LE preview text cached in `/PrvText`."
                                .to_string(),
                        },
                    );
                    scan_text_for_privacy_leaks(preview, &st.path, audit, push_leak);
                }
            }
            continue;
        }
        if low == "/prvimage" {
            if st.stream_size > 0 {
                audit.has_preview_image = true;
                push_leak(
                    audit,
                    PrivacyLeak {
                        kind: PrivacyLeakKind::StalePreviewLeak,
                        severity: RiskSeverity::Low,
                        source_stream: st.path.clone(),
                        field_name: "PrvImage".to_string(),
                        masked_value: format!("{} bytes thumbnail", st.stream_size),
                        detail: "First-page thumbnail image cached in `/PrvImage`.".to_string(),
                    },
                );
            }
            continue;
        }

        // Scan DocInfo (TrackChangeAuthor, DOC_DATA printer/path), BodyText, and DocOptions
        if low == "/docinfo"
            || low.starts_with("/bodytext/section")
            || low.starts_with("/docoptions/")
        {
            let Ok(raw) = extract_cfb_stream(data, &st.path) else {
                continue;
            };
            let decoded_bytes: Vec<u8> =
                if is_compressed && (low == "/docinfo" || low.starts_with("/bodytext/section")) {
                    match bounded_inflate_deflate(&raw, &st.path, config).bytes() {
                        Some(b) => b.to_vec(),
                        None => continue,
                    }
                } else {
                    raw
                };

            if low == "/docinfo" {
                for rec in RecordCursor::new(&decoded_bytes) {
                    if rec.tag_id == tags::TRACK_CHANGE_AUTHOR && rec.data.len() >= 4 {
                        let name_len = u16::from_le_bytes([rec.data[0], rec.data[1]]) as usize;
                        let byte_end = (2 + name_len * 2).min(rec.data.len());
                        let name = repair_truncated_utf16le(&rec.data[2..byte_end], false)
                            .text
                            .trim()
                            .to_string();
                        if !name.is_empty() {
                            if !audit.detected_authors.contains(&name) {
                                audit.detected_authors.push(name.clone());
                            }
                            push_leak(
                                audit,
                                PrivacyLeak {
                                    kind: PrivacyLeakKind::TrackChangeAuthor,
                                    severity: RiskSeverity::Low,
                                    source_stream: st.path.clone(),
                                    field_name: "TrackChangeAuthor".to_string(),
                                    masked_value: name,
                                    detail:
                                        "Reviewer identity stored in DocInfo TRACK_CHANGE_AUTHOR."
                                            .to_string(),
                                },
                            );
                        }
                    } else if rec.tag_id == tags::DOC_DATA {
                        let txt = extract_printable_mixed_text(rec.data);
                        scan_text_for_privacy_leaks(&txt, &st.path, audit, push_leak);
                    }
                }
            } else if low.starts_with("/bodytext/section") {
                for rec in RecordCursor::new(&decoded_bytes) {
                    if rec.tag_id == tags::PARA_TEXT {
                        let txt = repair_truncated_utf16le(rec.data, true).text;
                        scan_text_for_privacy_leaks(&txt, &st.path, audit, push_leak);
                    }
                }
            } else {
                let txt = extract_printable_mixed_text(&decoded_bytes);
                scan_text_for_privacy_leaks(&txt, &st.path, audit, push_leak);
            }
        }
    }
}

fn audit_hwpx_privacy<F>(
    data: &[u8],
    config: &ForensicsConfig,
    audit: &mut PrivacyAudit,
    push_leak: &mut F,
) where
    F: FnMut(&mut PrivacyAudit, PrivacyLeak),
{
    let carved = carve_zip_local_headers(data, config);
    for entry in &carved.entries {
        let low = entry.name.to_ascii_lowercase();
        if low.ends_with("prvtext.txt") {
            let txt = String::from_utf8_lossy(&entry.payload);
            if !txt.trim().is_empty() {
                audit.has_preview_text = true;
                push_leak(
                    audit,
                    PrivacyLeak {
                        kind: PrivacyLeakKind::StalePreviewLeak,
                        severity: RiskSeverity::Medium,
                        source_stream: entry.name.clone(),
                        field_name: "PrvText.txt".to_string(),
                        masked_value: truncate_preview(txt.trim(), 64),
                        detail: "Cached HWPX preview text in Preview/PrvText.txt.".to_string(),
                    },
                );
                scan_text_for_privacy_leaks(&txt, &entry.name, audit, push_leak);
            }
        } else if low.ends_with("prvimage.png") || low.ends_with("prvimage.gif") {
            audit.has_preview_image = true;
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::StalePreviewLeak,
                    severity: RiskSeverity::Low,
                    source_stream: entry.name.clone(),
                    field_name: "PrvImage".to_string(),
                    masked_value: format!("{} bytes thumbnail", entry.payload.len()),
                    detail: "Cached HWPX thumbnail image.".to_string(),
                },
            );
        } else if low.ends_with(".xml") || low.ends_with(".hpf") {
            let xml = String::from_utf8_lossy(&entry.payload);
            // Extract <opf:meta name="creator"> / <dc:creator> / trackChangeAuthor name="..."
            for tag_key in ["creator", "lastsaveby", "author"] {
                for val in extract_simple_xml_meta(&xml, tag_key) {
                    if !val.trim().is_empty() {
                        if !audit.detected_authors.contains(&val) {
                            audit.detected_authors.push(val.clone());
                        }
                        push_leak(
                            audit,
                            PrivacyLeak {
                                kind: PrivacyLeakKind::AuthorIdentity,
                                severity: RiskSeverity::Low,
                                source_stream: entry.name.clone(),
                                field_name: tag_key.to_string(),
                                masked_value: val,
                                detail: "Author identity present in HWPX XML metadata.".to_string(),
                            },
                        );
                    }
                }
            }
            scan_text_for_privacy_leaks(&xml, &entry.name, audit, push_leak);
        }
    }
}

fn extract_simple_xml_meta(xml: &str, name_key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let low = xml.to_ascii_lowercase();
    let open_pat = format!("name=\"{name_key}\"");
    let mut pos = 0usize;
    while let Some(rel) = low[pos..].find(&open_pat) {
        let start = pos + rel + open_pat.len();
        if let Some(gt) = xml[start..].find('>')
            && let Some(lt) = xml[start + gt + 1..].find('<')
        {
            let val = xml[start + gt + 1..start + gt + 1 + lt].trim();
            if !val.is_empty() {
                out.push(val.to_string());
            }
            pos = start + gt + 1 + lt;
            continue;
        }
        pos = start;
    }
    out
}

/// Extract readable ASCII and UTF-16LE substrings from mixed binary metadata records.
fn extract_printable_mixed_text(raw: &[u8]) -> String {
    let mut out = String::new();
    // ASCII printable runs (>= 4 chars)
    let mut run = String::new();
    for &b in raw {
        if (0x20..=0x7E).contains(&b) {
            run.push(b as char);
        } else {
            if run.len() >= 4 {
                out.push_str(&run);
                out.push(' ');
            }
            run.clear();
        }
    }
    if run.len() >= 4 {
        out.push_str(&run);
        out.push(' ');
    }
    // Also attempt UTF-16LE extraction for Windows paths/printer names stored in UTF-16LE
    let u16_rep = repair_truncated_utf16le(raw, false);
    if !u16_rep.text.trim().is_empty() {
        out.push_str(&u16_rep.text);
    }
    out
}

/// Scan decoded text for local filesystem/UNC paths, printer/driver names, email addresses,
/// RFC1918 internal IPv4s, Korean phone numbers, and checksum-validated Korean RRNs.
fn scan_text_for_privacy_leaks<F>(
    text: &str,
    stream: &str,
    audit: &mut PrivacyAudit,
    push_leak: &mut F,
) where
    F: FnMut(&mut PrivacyAudit, PrivacyLeak),
{
    if text.is_empty() {
        return;
    }

    // 1. Local Windows/Unix/UNC paths
    for token in split_path_candidates(text) {
        if is_local_or_unc_path(token) {
            if !audit.detected_paths.iter().any(|p| p == token) {
                audit.detected_paths.push(token.to_string());
            }
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::LocalPathLeak,
                    severity: RiskSeverity::Medium,
                    source_stream: stream.to_string(),
                    field_name: "Path".to_string(),
                    masked_value: truncate_preview(token, 80),
                    detail:
                        "Local filesystem or UNC network path leaked in document metadata/content."
                            .to_string(),
                },
            );
        }
    }

    // 2. Printer & driver leaks
    let lower = text.to_ascii_lowercase();
    let printer_hints = [
        "hp laserjet",
        "hp officejet",
        "samsung scx",
        "samsung sl-",
        "samsung ml-",
        "canon ir",
        "canon lbp",
        "epson ",
        "brother hl-",
        "xerox ",
        "ricoh ",
        "kyocera ",
        "microsoft print to pdf",
        "hancom pdf",
        "sindoh ",
    ];
    for hint in printer_hints {
        if let Some(pos) = lower.find(hint) {
            let end = text[pos..]
                .find(['\n', '\r', '<', '>', '"', '\''])
                .map(|r| pos + r)
                .unwrap_or_else(|| (pos + 48).min(text.len()));
            let snippet = text[pos..end].trim().to_string();
            if !audit.detected_printers.contains(&snippet) {
                audit.detected_printers.push(snippet.clone());
            }
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::PrinterLeak,
                    severity: RiskSeverity::Low,
                    source_stream: stream.to_string(),
                    field_name: "Printer".to_string(),
                    masked_value: snippet,
                    detail: "Local printer or driver name leaked in document stream.".to_string(),
                },
            );
        }
    }

    // 3. Token-level PII checks (email, RFC1918 IPv4, Korean phone, Korean RRN)
    for raw_tok in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '<' | '>' | '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';'
            )
    }) {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?'));
        if tok.len() < 7 {
            continue;
        }
        // Email address
        if let Some(at) = tok.find('@')
            && at >= 1
            && let Some(dot) = tok[at + 1..].rfind('.')
            && dot >= 1
            && at + 1 + dot + 2 <= tok.len()
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'.' | b'_' | b'-' | b'+'))
        {
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::EmailAddress,
                    severity: RiskSeverity::Low,
                    source_stream: stream.to_string(),
                    field_name: "Email".to_string(),
                    masked_value: mask_email(tok),
                    detail: "Email address discovered in document.".to_string(),
                },
            );
            continue;
        }

        // Internal RFC 1918 IPv4
        if is_rfc1918_ipv4(tok) {
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::InternalIpAddress,
                    severity: RiskSeverity::Medium,
                    source_stream: stream.to_string(),
                    field_name: "InternalIPv4".to_string(),
                    masked_value: tok.to_string(),
                    detail: "Private RFC 1918 internal IPv4 address leaked.".to_string(),
                },
            );
            continue;
        }

        // Korean RRN (`YYMMDD-GXXXXXX`, validated by statutory checksum)
        if tok.len() == 14 && tok.as_bytes()[6] == b'-' && is_valid_korean_rrn(tok) {
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::KoreanRrn,
                    severity: RiskSeverity::High,
                    source_stream: stream.to_string(),
                    field_name: "KoreanRRN".to_string(),
                    masked_value: format!("{}-*******", &tok[..6]),
                    detail: "Checksum-validated Korean Resident Registration Number detected."
                        .to_string(),
                },
            );
            continue;
        }

        // Korean phone (`010-XXXX-XXXX` / `02-XXX-XXXX`)
        if is_korean_phone(tok) {
            push_leak(
                audit,
                PrivacyLeak {
                    kind: PrivacyLeakKind::PhoneNumber,
                    severity: RiskSeverity::Low,
                    source_stream: stream.to_string(),
                    field_name: "Phone".to_string(),
                    masked_value: mask_phone(tok),
                    detail: "Korean phone number detected.".to_string(),
                },
            );
        }
    }
}

fn split_path_candidates(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for raw in text
        .split(['\n', '\r', '\t', '"', '\'', '<', '>', ',', ';'])
        .flat_map(|seg| seg.split("  "))
        .map(str::trim)
        .filter(|s| s.len() >= 6)
    {
        if is_local_or_unc_path(raw) {
            out.push(raw);
            continue;
        }
        // Check for a path embedded after a label prefix (e.g., `Path: C:\Users\...`)
        let bytes = raw.as_bytes();
        let mut found = false;
        for i in 1..bytes.len().saturating_sub(5) {
            let prev_delim = bytes[i - 1].is_ascii_whitespace()
                || matches!(bytes[i - 1], b':' | b'=' | b'(' | b'[');
            if !prev_delim {
                continue;
            }
            let cand = &raw[i..];
            if is_local_or_unc_path(cand) {
                out.push(cand);
                found = true;
                break;
            }
        }
        if !found {
            out.push(raw);
        }
    }
    out
}

fn is_local_or_unc_path(s: &str) -> bool {
    let b = s.as_bytes();
    // Windows drive path: `C:\Users\...` or `D:\Projects\...`
    if b.len() >= 6 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        return s.contains('\\') || s.contains('/');
    }
    // UNC path: `\\server\share`
    if let Some(rest) = s.strip_prefix("\\\\")
        && let Some(slash) = rest.find('\\')
        && slash >= 2
        && slash + 2 <= rest.len()
    {
        return true;
    }
    // Unix home paths
    s.starts_with("/Users/") || s.starts_with("/home/") || s.starts_with("/var/folders/")
}

fn is_rfc1918_ipv4(s: &str) -> bool {
    let mut parts = s.split('.');
    let (Some(a), Some(b), Some(c), Some(d), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    let (Ok(o1), Ok(o2), Ok(_o3), Ok(_o4)) = (
        a.parse::<u8>(),
        b.parse::<u8>(),
        c.parse::<u8>(),
        d.parse::<u8>(),
    ) else {
        return false;
    };
    o1 == 10 || (o1 == 172 && (16..=31).contains(&o2)) || (o1 == 192 && o2 == 168)
}

fn is_korean_phone(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 {
        return false;
    }
    let valid_prefix = matches!(
        parts[0],
        "010"
            | "011"
            | "016"
            | "017"
            | "018"
            | "019"
            | "02"
            | "031"
            | "032"
            | "042"
            | "051"
            | "053"
            | "062"
    );
    valid_prefix
        && (3..=4).contains(&parts[1].len())
        && parts[2].len() == 4
        && parts[1].bytes().all(|b| b.is_ascii_digit())
        && parts[2].bytes().all(|b| b.is_ascii_digit())
}

fn mask_email(email: &str) -> String {
    if let Some(at) = email.find('@') {
        let user = &email[..at];
        let domain = &email[at..];
        let prefix: String = user.chars().take(2).collect();
        format!("{prefix}***{domain}")
    } else {
        "***@***".to_string()
    }
}

fn mask_phone(phone: &str) -> String {
    let parts: Vec<&str> = phone.split('-').collect();
    if parts.len() == 3 {
        format!("{}-****-{}", parts[0], parts[2])
    } else {
        "***-****-****".to_string()
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

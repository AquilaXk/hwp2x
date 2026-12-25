//! Deep Binary Format Forensics, Security/Polyglot Analyzer, Damaged-File Carver,
//! Hancom DRM/Distribution Inspector & Legacy HWP 1.x/2.x Johab Bridge (`forensics_pro`).
//!
//! Modularized into:
//! - [`polyglot_security`]: Streaming bounded ZIP/Zlib/Deflate bomb guard, XML Billion-Laughs /
//!   XXE / external DTD / XInclude detector, embedded EPS/PostScript/SWF/JavaScript/DDE/OLE
//!   Equation Editor exploit scanner, trailing/preamble polyglot payload detector (ZIP+PDF,
//!   HWP+PE/ELF), and HWP 5.0 record-header tag/size overflow auditor.
//! - [`stream_carver`]: Best-effort damaged/truncated HWP5 CFB raw sector-level zlib/deflate
//!   carver, TLV record resynchronizer, embedded PNG/JPEG/BMP/GIF/WebP/EMF image carver,
//!   EOCD-less broken HWPX ZIP Local File Header (`PK\x03\x04`) carver with Data Descriptor
//!   handling, and truncated UTF-16LE / XML fragment repairer.
//! - [`drm_dist_inspect`]: HWP 5.0 `FileHeader` 32-bit property + license flag decoder
//!   (`CCL`, `KOGL`, `CopyProtect`, `PrintProtect`, `DistDoc`, `CertDrm`, `XmlTemplate`),
//!   read-only spec-compliant `ViewText` distribution envelope & HWPX `manifest.xml` crypto
//!   auditor (no DRM bypassing), and hidden metadata / revision / author / printer / path / PII
//!   [`PrivacyAudit`].
//! - [`legacy_johab_bridge`]: Pure-Rust bit-level KSSM 16-bit Johab (`0x8441..=0xD3FE`, 5-5-5
//!   Choseong/Jungseong/Jongseong) ↔ Unicode Hangul (`U+AC00..=U+D7A3` + Old Hangul Jamo
//!   `U+1100..=U+11FF`) codec, KS C 5601 symbol/Hanja bridge, Hancom special-char/escape decoder,
//!   and HWP 1.x/2.x/Hangul-97 signature & text-stream extractor.
//!
//! 100% pure safe Rust (`#![forbid(unsafe_code)]`-compatible), zero `std::time` (WASM32-safe).

pub mod drm_dist_inspect;
pub mod legacy_johab_bridge;
pub mod polyglot_security;
pub mod stream_carver;

#[cfg(test)]
mod tests;

pub use drm_dist_inspect::{
    CertMetadataSummary, DecodedFileHeader, DistDocPermissionFlags, DrmInspectionReport,
    EncryptVersionKind, FilePropertyFlags, HwpxEncryptionAudit, KoglLicenseInfo, LicenseFlags,
    PrivacyAudit, PrivacyLeak, PrivacyLeakKind, ViewTextSectionEnvelope, audit_privacy_leaks,
    decode_hwp5_file_header, inspect_drm_and_distribution, inspect_hwpx_encryption_manifest,
    inspect_viewtext_envelope, is_valid_korean_rrn,
};
pub use legacy_johab_bridge::{
    EncodingLikelihood, HancomSpecialCode, JohabDecodeUnit, JohabSyllable, LegacyExtractionResult,
    LegacyHwpHeader, LegacyHwpVersion, LegacyProbeReport, LegacyToken, decode_hancom_escape_stream,
    decode_johab_code, decode_ksc5601_pair, decode_kssm_johab_bytes, encode_johab_char,
    encode_johab_jamo_sequence, encode_ksc5601_char, encode_kssm_johab_bytes,
    extract_legacy_hwp_text, is_valid_kssm_johab_code, johab_to_ksc5601_pair,
    ksc5601_pair_to_johab, probe_legacy_hwp, score_kssm_johab_likelihood,
    synthesize_legacy_hwp1_fixture,
};
pub use polyglot_security::{
    BoundedInflateOutcome, CompressionBombReport, ExploitKind, ExploitSignatureHit,
    PdfSecurityReport, PolyglotFinding, RecordAnomaly, RecordAnomalyKind, RecordStreamAudit,
    SecurityAnalysisReport, StreamInflateStats, TrailingPayloadInfo, XmlEntityStats,
    XmlSecurityReport, ZipEntryAudit, ZipSecurityReport, analyze_security, analyze_xml_security,
    audit_hwp5_record_stream, bounded_inflate_deflate, bounded_inflate_zlib,
    detect_polyglot_and_trailers, scan_embedded_exploits, scan_pdf_security, scan_zip_security,
};
pub use stream_carver::{
    CarveReport, CarvedDeflateStream, CarvedImage, CarvedParagraph, CarvedRecord, CarvedStreamKind,
    CarvedTable, CarvedZipEntry, ImageFormat, ResyncEvent, Utf16RepairResult, XmlRepairAction,
    XmlRepairResult, ZipCarveReport, carve_damaged_document, carve_embedded_images,
    carve_zip_local_headers, crc32_ieee, repair_truncated_utf16le, repair_truncated_xml,
    resync_hwp5_records, scan_deflate_streams,
};

use crate::parser::binary_pro::cfb_inspector::{CFB_MAGIC, compute_shannon_entropy};
use crate::parser::hwp5::crypto::sha256;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Magic signature for ZIP / HWPX local file headers (`PK\x03\x04`).
pub const ZIP_LFH_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];
/// Magic signature for empty ZIP EOCD (`PK\x05\x06`).
pub const ZIP_EOCD_MAGIC: [u8; 4] = [0x50, 0x4B, 0x05, 0x06];
/// Magic signature for PDF headers (`%PDF-`).
pub const PDF_MAGIC: &[u8; 5] = b"%PDF-";

/// Severity tier assigned to every [`ForensicFinding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RiskSeverity {
    Info,
    Low,
    Medium,
    High,
    Critical,
}

impl RiskSeverity {
    /// Numeric weight used when aggregating overall [`ThreatScoreSummary`].
    pub const fn score_weight(self) -> u32 {
        match self {
            Self::Info => 0,
            Self::Low => 5,
            Self::Medium => 15,
            Self::High => 35,
            Self::Critical => 60,
        }
    }

    /// Short uppercase label suitable for CLI / Markdown reports.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Low => "LOW",
            Self::Medium => "MEDIUM",
            Self::High => "HIGH",
            Self::Critical => "CRITICAL",
        }
    }
}

impl fmt::Display for RiskSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Functional domain of a [`ForensicFinding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FindingCategory {
    CompressionBomb,
    XmlInjection,
    EmbeddedExploit,
    PolyglotPayload,
    RecordHeaderAttack,
    ContainerCorruption,
    DrmProtection,
    PrivacyLeak,
    LegacyEncoding,
    EntropyAnomaly,
}

impl FindingCategory {
    /// Human-readable canonical category slug.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompressionBomb => "compression_bomb",
            Self::XmlInjection => "xml_injection",
            Self::EmbeddedExploit => "embedded_exploit",
            Self::PolyglotPayload => "polyglot_payload",
            Self::RecordHeaderAttack => "record_header_attack",
            Self::ContainerCorruption => "container_corruption",
            Self::DrmProtection => "drm_protection",
            Self::PrivacyLeak => "privacy_leak",
            Self::LegacyEncoding => "legacy_encoding",
            Self::EntropyAnomaly => "entropy_anomaly",
        }
    }
}

impl fmt::Display for FindingCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// High-level container classification discovered by byte-level magic & polyglot inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetectedContainerKind {
    Hwp5Ole2,
    HwpxZip,
    HmlXml,
    PdfDocument,
    Hwp3Legacy,
    Hwp2Legacy,
    Hwp1Legacy,
    RawZip,
    RawOle2,
    PolyglotHybrid {
        primary: Box<DetectedContainerKind>,
        embedded: Vec<String>,
    },
    Unknown,
}

impl DetectedContainerKind {
    /// Returns true if the detected container is a polyglot hybrid.
    pub const fn is_polyglot(&self) -> bool {
        matches!(self, Self::PolyglotHybrid { .. })
    }

    /// Returns the primary container kind, unwrapping [`Self::PolyglotHybrid`].
    pub fn primary_kind(&self) -> &Self {
        match self {
            Self::PolyglotHybrid { primary, .. } => primary.primary_kind(),
            other => other,
        }
    }

    /// Short canonical display name for reporting.
    pub fn label(&self) -> String {
        match self {
            Self::Hwp5Ole2 => "HWP 5.0 (OLE2 CFB)".to_string(),
            Self::HwpxZip => "HWPX (OWPML ZIP)".to_string(),
            Self::HmlXml => "HML (HWPML XML)".to_string(),
            Self::PdfDocument => "PDF Document".to_string(),
            Self::Hwp3Legacy => "HWP 3.x Legacy".to_string(),
            Self::Hwp2Legacy => "HWP 2.x Legacy".to_string(),
            Self::Hwp1Legacy => "HWP 1.x Legacy (KSSM)".to_string(),
            Self::RawZip => "ZIP Archive".to_string(),
            Self::RawOle2 => "OLE2 CFB Container".to_string(),
            Self::PolyglotHybrid { primary, embedded } => {
                format!("Polyglot({} + [{}])", primary.label(), embedded.join(", "))
            }
            Self::Unknown => "Unknown / Raw Binary".to_string(),
        }
    }
}

impl fmt::Display for DetectedContainerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label())
    }
}

/// A single structured forensic or security observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForensicFinding {
    pub id: String,
    pub severity: RiskSeverity,
    pub category: FindingCategory,
    pub title: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_path: Option<String>,
    pub recommendation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl ForensicFinding {
    /// Construct a new finding with required metadata.
    pub fn new(
        id: impl Into<String>,
        severity: RiskSeverity,
        category: FindingCategory,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            severity,
            category,
            title: title.into(),
            detail: detail.into(),
            offset: None,
            length: None,
            stream_path: None,
            recommendation: String::new(),
            evidence_hex: None,
            tags: Vec::new(),
        }
    }

    pub fn with_offset(mut self, offset: usize) -> Self {
        self.offset = Some(offset);
        self
    }

    pub fn with_span(mut self, offset: usize, length: usize) -> Self {
        self.offset = Some(offset);
        self.length = Some(length);
        self
    }

    pub fn with_stream(mut self, stream: impl Into<String>) -> Self {
        self.stream_path = Some(stream.into());
        self
    }

    pub fn with_recommendation(mut self, rec: impl Into<String>) -> Self {
        self.recommendation = rec.into();
        self
    }

    pub fn with_evidence_bytes(mut self, bytes: &[u8]) -> Self {
        self.evidence_hex = Some(format_hex_preview(bytes, 32));
        self
    }

    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }
}

/// Overall threat verdict derived from [`ThreatScoreSummary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ForensicsVerdict {
    Clean,
    Informational,
    Suspicious,
    HighRisk,
    MaliciousOrExploit,
}

impl ForensicsVerdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "CLEAN",
            Self::Informational => "INFORMATIONAL",
            Self::Suspicious => "SUSPICIOUS",
            Self::HighRisk => "HIGH_RISK",
            Self::MaliciousOrExploit => "MALICIOUS_OR_EXPLOIT",
        }
    }
}

impl fmt::Display for ForensicsVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Aggregated risk score and breakdown across severities and categories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreatScoreSummary {
    pub total_findings: usize,
    pub raw_score: u32,
    pub risk_index: u8,
    pub verdict: ForensicsVerdict,
    pub info_count: usize,
    pub low_count: usize,
    pub medium_count: usize,
    pub high_count: usize,
    pub critical_count: usize,
    pub by_category: BTreeMap<String, usize>,
}

impl ThreatScoreSummary {
    /// Compute a deterministic risk summary from a slice of findings.
    pub fn from_findings(findings: &[ForensicFinding]) -> Self {
        let mut raw_score = 0u32;
        let mut info_count = 0usize;
        let mut low_count = 0usize;
        let mut medium_count = 0usize;
        let mut high_count = 0usize;
        let mut critical_count = 0usize;
        let mut by_category: BTreeMap<String, usize> = BTreeMap::new();

        for f in findings {
            raw_score = raw_score.saturating_add(f.severity.score_weight());
            match f.severity {
                RiskSeverity::Info => info_count += 1,
                RiskSeverity::Low => low_count += 1,
                RiskSeverity::Medium => medium_count += 1,
                RiskSeverity::High => high_count += 1,
                RiskSeverity::Critical => critical_count += 1,
            }
            *by_category
                .entry(f.category.as_str().to_string())
                .or_insert(0) += 1;
        }

        let risk_index = raw_score.min(100) as u8;
        let verdict = if critical_count > 0 || raw_score >= 80 {
            ForensicsVerdict::MaliciousOrExploit
        } else if high_count > 0 || raw_score >= 40 {
            ForensicsVerdict::HighRisk
        } else if medium_count > 0 || raw_score >= 15 {
            ForensicsVerdict::Suspicious
        } else if low_count > 0 || info_count > 0 {
            ForensicsVerdict::Informational
        } else {
            ForensicsVerdict::Clean
        };

        Self {
            total_findings: findings.len(),
            raw_score,
            risk_index,
            verdict,
            info_count,
            low_count,
            medium_count,
            high_count,
            critical_count,
            by_category,
        }
    }
}

/// Configuration controlling all bounded limits and optional stages of [`ParserForensicsEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForensicsConfig {
    /// Maximum decompressed bytes permitted per individual stream before flagging a bomb.
    pub max_inflate_bytes: usize,
    /// Maximum aggregate decompressed bytes across an entire archive/document.
    pub max_total_inflate_bytes: usize,
    /// Maximum expansion ratio (`uncompressed / compressed`) permitted after grace threshold.
    pub max_inflate_ratio: f64,
    /// Minimum uncompressed size (bytes) before enforcing `max_inflate_ratio` (avoids false positives on tiny streams).
    pub ratio_grace_bytes: usize,
    /// Maximum ZIP entries inspected before flagging archive flooding.
    pub max_zip_entries: usize,
    /// Maximum XML element nesting depth allowed before flagging stack/depth abuse.
    pub max_xml_depth: usize,
    /// Maximum estimated entity expansion bytes before flagging Billion-Laughs / quadratic blowup.
    pub max_xml_entity_expansion_bytes: u64,
    /// Maximum XML entity declarations permitted inside a single DOCTYPE.
    pub max_xml_entity_count: usize,
    /// Maximum HWP5 TLV records inspected in a single stream.
    pub max_record_count: usize,
    /// Maximum single HWP5 TLV record size before flagging size overflow / allocation attack.
    pub max_record_size: usize,
    /// Maximum HWP5 record nesting level permitted.
    pub max_record_level: u16,
    /// Minimum trailing bytes after container logical EOF to trigger trailer inspection.
    pub min_trailing_payload_bytes: usize,
    /// Enable trailing/preamble polyglot scanning.
    pub scan_trailing_payloads: bool,
    /// Enable DRM / distribution envelope & FileHeader flag inspection.
    pub inspect_drm: bool,
    /// Enable hidden metadata & PII privacy leak audit.
    pub inspect_privacy: bool,
    /// Run damaged-file carving even if container appears partially valid.
    pub attempt_carving: bool,
    /// Automatically invoke carver when container corruption is detected.
    pub auto_carve_on_corruption: bool,
    /// Probe for legacy HWP 1.x / 2.x / raw KSSM Johab text.
    pub legacy_encoding_probe: bool,
    /// Maximum raw input bytes scanned during brute-force sector deflate carving.
    pub max_carve_scan_bytes: usize,
    /// High-entropy warning threshold (bits/byte, `0.0..=8.0`).
    pub high_entropy_threshold: f64,
    /// Strict mode escalates ambiguous anomalies (e.g., unknown FileHeader bits, non-zero trailing padding).
    pub strict_mode: bool,
}

impl Default for ForensicsConfig {
    fn default() -> Self {
        Self {
            max_inflate_bytes: 32 * 1024 * 1024,
            max_total_inflate_bytes: 128 * 1024 * 1024,
            max_inflate_ratio: 100.0,
            ratio_grace_bytes: 4096,
            max_zip_entries: 4096,
            max_xml_depth: 128,
            max_xml_entity_expansion_bytes: 1024 * 1024,
            max_xml_entity_count: 64,
            max_record_count: 500_000,
            max_record_size: 16 * 1024 * 1024,
            max_record_level: 64,
            min_trailing_payload_bytes: 8,
            scan_trailing_payloads: true,
            inspect_drm: true,
            inspect_privacy: true,
            attempt_carving: false,
            auto_carve_on_corruption: true,
            legacy_encoding_probe: true,
            max_carve_scan_bytes: 16 * 1024 * 1024,
            high_entropy_threshold: 7.85,
            strict_mode: false,
        }
    }
}

impl ForensicsConfig {
    /// Tight security profile suitable for untrusted email/web upload gateways.
    pub fn strict() -> Self {
        Self {
            max_inflate_bytes: 16 * 1024 * 1024,
            max_total_inflate_bytes: 64 * 1024 * 1024,
            max_inflate_ratio: 50.0,
            ratio_grace_bytes: 2048,
            max_zip_entries: 1024,
            max_xml_depth: 64,
            max_xml_entity_expansion_bytes: 256 * 1024,
            max_xml_entity_count: 16,
            max_record_count: 200_000,
            max_record_size: 8 * 1024 * 1024,
            max_record_level: 32,
            min_trailing_payload_bytes: 4,
            strict_mode: true,
            ..Self::default()
        }
    }

    /// Forensic recovery profile enabling aggressive carving on all inputs.
    pub fn forensic_recovery() -> Self {
        Self {
            attempt_carving: true,
            auto_carve_on_corruption: true,
            inspect_drm: true,
            inspect_privacy: true,
            legacy_encoding_probe: true,
            ..Self::default()
        }
    }

    /// Lightweight triage profile skipping heavy carving and deep privacy scanning.
    pub fn fast_triage() -> Self {
        Self {
            inspect_privacy: false,
            attempt_carving: false,
            auto_carve_on_corruption: false,
            max_carve_scan_bytes: 2 * 1024 * 1024,
            ..Self::default()
        }
    }
}

/// Unified forensic analysis report emitted by [`ParserForensicsEngine::analyze`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForensicsReport {
    pub container_kind: DetectedContainerKind,
    pub input_size: usize,
    pub sha256_hex: String,
    pub overall_entropy: f64,
    pub findings: Vec<ForensicFinding>,
    pub risk_summary: ThreatScoreSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_analysis: Option<SecurityAnalysisReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carve_report: Option<CarveReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm_report: Option<DrmInspectionReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub privacy_audit: Option<PrivacyAudit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_probe: Option<LegacyProbeReport>,
}

impl ForensicsReport {
    /// Highest severity observed across all findings, if any.
    pub fn max_severity(&self) -> Option<RiskSeverity> {
        self.findings.iter().map(|f| f.severity).max()
    }

    /// Returns true if any finding is [`RiskSeverity::High`] or [`RiskSeverity::Critical`].
    pub fn has_critical_or_high(&self) -> bool {
        self.findings
            .iter()
            .any(|f| matches!(f.severity, RiskSeverity::High | RiskSeverity::Critical))
    }

    /// Filter findings matching a minimum severity threshold.
    pub fn findings_at_least(&self, min_severity: RiskSeverity) -> Vec<&ForensicFinding> {
        self.findings
            .iter()
            .filter(|f| f.severity >= min_severity)
            .collect()
    }

    /// Filter findings belonging to a specific [`FindingCategory`].
    pub fn findings_by_category(&self, category: FindingCategory) -> Vec<&ForensicFinding> {
        self.findings
            .iter()
            .filter(|f| f.category == category)
            .collect()
    }

    /// Serialize this report to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> crate::error::Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Render a concise human-readable Markdown summary of the forensic triage.
    pub fn to_markdown_summary(&self) -> String {
        let mut out = String::new();
        out.push_str("# Document Forensics Report\n\n");
        out.push_str(&format!("- **Container**: {}\n", self.container_kind));
        out.push_str(&format!("- **Size**: {} bytes\n", self.input_size));
        out.push_str(&format!("- **SHA-256**: `{}`\n", self.sha256_hex));
        out.push_str(&format!(
            "- **Shannon Entropy**: {:.3} bits/byte\n",
            self.overall_entropy
        ));
        out.push_str(&format!(
            "- **Verdict**: `{}` (Risk Index: {}/100, Findings: {})\n\n",
            self.risk_summary.verdict,
            self.risk_summary.risk_index,
            self.risk_summary.total_findings
        ));

        if !self.findings.is_empty() {
            out.push_str("## Findings\n\n");
            for f in &self.findings {
                out.push_str(&format!(
                    "- **[{}]** `{}` ({}) — {}: {}\n",
                    f.severity, f.id, f.category, f.title, f.detail
                ));
            }
        }
        out
    }
}

/// Top-level orchestrator running security, polyglot, carving, DRM/privacy, and legacy Johab forensics.
#[derive(Debug, Clone)]
pub struct ParserForensicsEngine {
    config: ForensicsConfig,
}

impl Default for ParserForensicsEngine {
    fn default() -> Self {
        Self::new(ForensicsConfig::default())
    }
}

impl ParserForensicsEngine {
    /// Create a new engine with an explicit [`ForensicsConfig`].
    pub fn new(config: ForensicsConfig) -> Self {
        Self { config }
    }

    /// Create an engine using default balanced configuration.
    pub fn with_defaults() -> Self {
        Self::default()
    }

    /// Access the active configuration.
    pub fn config(&self) -> &ForensicsConfig {
        &self.config
    }

    /// Detect the container kind from raw magic bytes and lightweight structural probes.
    pub fn detect_container_kind(data: &[u8]) -> DetectedContainerKind {
        let primary = detect_primary_container_kind(data);
        let embedded = detect_secondary_polyglot_markers(data, &primary);
        if embedded.is_empty() {
            primary
        } else {
            DetectedContainerKind::PolyglotHybrid {
                primary: Box::new(primary),
                embedded,
            }
        }
    }

    /// Execute the full multi-stage forensics pipeline on raw document bytes.
    pub fn analyze(&self, data: &[u8]) -> ForensicsReport {
        let container_kind = Self::detect_container_kind(data);
        let digest = sha256(data);
        let sha256_hex = bytes_to_hex(&digest);
        let overall_entropy = compute_shannon_entropy(data);
        let mut findings = Vec::new();

        if container_kind.is_polyglot() {
            findings.push(
                ForensicFinding::new(
                    "FOR-POLY-000",
                    RiskSeverity::High,
                    FindingCategory::PolyglotPayload,
                    "Multi-format polyglot container detected",
                    format!(
                        "Input matches multiple container signatures: {}",
                        container_kind
                    ),
                )
                .with_offset(0)
                .with_recommendation(
                    "Reject or quarantine polyglot documents; normalize by re-serializing verified content only.",
                )
                .with_tag("polyglot"),
            );
        }

        if data.len() >= 1024 && overall_entropy >= self.config.high_entropy_threshold {
            let primary = container_kind.primary_kind();
            let expected_compressed = matches!(
                primary,
                DetectedContainerKind::HwpxZip
                    | DetectedContainerKind::RawZip
                    | DetectedContainerKind::PdfDocument
            );
            if !expected_compressed {
                findings.push(
                    ForensicFinding::new(
                        "FOR-ENT-001",
                        RiskSeverity::Info,
                        FindingCategory::EntropyAnomaly,
                        "Very high whole-file Shannon entropy",
                        format!(
                            "Overall entropy is {overall_entropy:.3} bits/byte (threshold {:.2}), indicating encryption, packing, or dense compressed payloads.",
                            self.config.high_entropy_threshold
                        ),
                    )
                    .with_recommendation("Verify whether the document is password-encrypted, DRM-protected, or contains packed binaries."),
                );
            }
        }

        // Stage 1: Security & polyglot deep analysis
        let security_analysis = analyze_security(data, &self.config);
        findings.extend(security_analysis.findings.iter().cloned());

        // Stage 2: DRM / distribution & privacy leak inspection
        let drm_report = if self.config.inspect_drm {
            let report = inspect_drm_and_distribution(data, &self.config);
            findings.extend(report.findings.iter().cloned());
            Some(report)
        } else {
            None
        };

        let privacy_audit = if self.config.inspect_privacy {
            let audit = audit_privacy_leaks(data, &self.config);
            findings.extend(audit.to_forensic_findings());
            Some(audit)
        } else {
            None
        };

        // Stage 3: Legacy HWP 1.x / 2.x / KSSM Johab probe
        let legacy_probe = if self.config.legacy_encoding_probe {
            let primary = container_kind.primary_kind();
            let should_probe = matches!(
                primary,
                DetectedContainerKind::Hwp1Legacy
                    | DetectedContainerKind::Hwp2Legacy
                    | DetectedContainerKind::Hwp3Legacy
                    | DetectedContainerKind::Unknown
            );
            if should_probe {
                let probe = probe_legacy_hwp(data);
                if probe.detected_version.is_some() || probe.johab_likelihood.johab_score >= 0.55 {
                    findings.push(
                        ForensicFinding::new(
                            "FOR-LEG-001",
                            RiskSeverity::Info,
                            FindingCategory::LegacyEncoding,
                            "Legacy Hancom / KSSM Johab encoding detected",
                            format!(
                                "Version: {:?}, KSSM Johab confidence: {:.2}, decoded preview chars: {}",
                                probe.detected_version,
                                probe.johab_likelihood.johab_score,
                                probe.preview_text.chars().count()
                            ),
                        )
                        .with_recommendation(
                            "Use `legacy_johab_bridge::extract_legacy_hwp_text` to transcode safely into Unicode.",
                        ),
                    );
                }
                Some(probe)
            } else {
                None
            }
        } else {
            None
        };

        // Stage 4: Damaged-file carving (explicitly requested or auto-triggered on corruption)
        let has_corruption = findings
            .iter()
            .any(|f| f.category == FindingCategory::ContainerCorruption);
        let carve_report = if self.config.attempt_carving
            || (self.config.auto_carve_on_corruption && has_corruption)
        {
            let carved = carve_damaged_document(data, &self.config);
            if !carved.resync_events.is_empty() || !carved.zip_entries.is_empty() {
                findings.push(
                        ForensicFinding::new(
                            "FOR-CARVE-001",
                            RiskSeverity::Info,
                            FindingCategory::ContainerCorruption,
                            "Damaged container carving completed",
                            format!(
                                "Carved {} deflate stream(s), {} paragraph(s), {} table(s), {} image(s), {} ZIP local entries ({} TLV resync events).",
                                carved.deflate_streams.len(),
                                carved.paragraphs.len(),
                                carved.tables.len(),
                                carved.images.len(),
                                carved.zip_entries.len(),
                                carved.resync_events.len()
                            ),
                        )
                        .with_recommendation(
                            "Review recovered text and assets carefully; damaged sectors may have missing spans.",
                        ),
                    );
            }
            Some(carved)
        } else {
            None
        };

        // Sort findings deterministically: Critical -> Info, then by id and offset.
        findings.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| a.offset.cmp(&b.offset))
        });

        let risk_summary = ThreatScoreSummary::from_findings(&findings);

        ForensicsReport {
            container_kind,
            input_size: data.len(),
            sha256_hex,
            overall_entropy,
            findings,
            risk_summary,
            security_analysis: Some(security_analysis),
            carve_report,
            drm_report,
            privacy_audit,
            legacy_probe,
        }
    }

    /// Run only the security & polyglot analyzer.
    pub fn analyze_security_only(&self, data: &[u8]) -> SecurityAnalysisReport {
        analyze_security(data, &self.config)
    }

    /// Run only the damaged-file carver.
    pub fn carve_damaged(&self, data: &[u8]) -> CarveReport {
        carve_damaged_document(data, &self.config)
    }

    /// Run only DRM/distribution inspection and privacy leak auditing.
    pub fn inspect_drm_and_privacy(&self, data: &[u8]) -> (DrmInspectionReport, PrivacyAudit) {
        (
            inspect_drm_and_distribution(data, &self.config),
            audit_privacy_leaks(data, &self.config),
        )
    }

    /// Run only the legacy HWP 1.x/2.x & KSSM Johab probe.
    pub fn probe_legacy(&self, data: &[u8]) -> LegacyProbeReport {
        probe_legacy_hwp(data)
    }
}

/// Detect the primary container kind from the leading bytes of `data`.
fn detect_primary_container_kind(data: &[u8]) -> DetectedContainerKind {
    if data.len() >= 8 && data[..8] == CFB_MAGIC {
        // Quick heuristic check for HWP 5.0 markers inside directory/header area
        if contains_ascii_or_utf16le_marker(data, "FileHeader")
            || find_subslice(data, b"HWP Document File").is_some()
        {
            return DetectedContainerKind::Hwp5Ole2;
        }
        return DetectedContainerKind::RawOle2;
    }

    if data.len() >= 4 && (data[..4] == ZIP_LFH_MAGIC || data[..4] == ZIP_EOCD_MAGIC) {
        if find_subslice(data, b"application/hwp+zip").is_some()
            || find_subslice(data, b"Contents/content.hpf").is_some()
            || find_subslice(data, b"Contents/header.xml").is_some()
            || find_subslice(data, b"Contents/section0.xml").is_some()
        {
            return DetectedContainerKind::HwpxZip;
        }
        return DetectedContainerKind::RawZip;
    }

    if data.len() >= 5 && &data[..5] == PDF_MAGIC {
        return DetectedContainerKind::PdfDocument;
    }

    // Legacy HWP 1.x / 2.x / 3.x text signatures
    if data.len() >= 23 && &data[..19] == b"HWP Document File V" {
        match &data[19..21] {
            b"3." => return DetectedContainerKind::Hwp3Legacy,
            b"2." => return DetectedContainerKind::Hwp2Legacy,
            b"1." => return DetectedContainerKind::Hwp1Legacy,
            _ => {}
        }
    }
    if data.len() >= 17 && &data[..17] == b"HWP Document File" {
        return DetectedContainerKind::Hwp1Legacy;
    }

    // XML / HML check (skipping optional UTF-8 BOM and whitespace)
    let xml_slice = data.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(data);
    let trimmed = trim_ascii_leading_whitespace(xml_slice);
    if trimmed.starts_with(b"<?xml")
        || trimmed.starts_with(b"<HWPML")
        || trimmed.starts_with(b"<hwpml")
        || trimmed.starts_with(b"<!DOCTYPE")
    {
        return DetectedContainerKind::HmlXml;
    }

    // PDF spec allows `%PDF-` anywhere within the first 1024 bytes
    let pdf_probe_len = data.len().min(1024);
    if find_subslice(&data[..pdf_probe_len], PDF_MAGIC).is_some() {
        return DetectedContainerKind::PdfDocument;
    }

    DetectedContainerKind::Unknown
}

/// Detect secondary embedded container markers indicative of a polyglot hybrid.
fn detect_secondary_polyglot_markers(data: &[u8], primary: &DetectedContainerKind) -> Vec<String> {
    let mut embedded = Vec::new();
    let probe_len = data.len().min(2048);

    // PDF + ZIP polyglot (either PDF leading with ZIP inside, or ZIP leading with PDF preamble)
    if *primary == DetectedContainerKind::PdfDocument {
        if find_subslice(data, &ZIP_LFH_MAGIC).is_some()
            && find_subslice(data, &ZIP_EOCD_MAGIC).is_some()
        {
            embedded.push("ZIP".to_string());
        }
    } else if matches!(
        primary,
        DetectedContainerKind::HwpxZip | DetectedContainerKind::RawZip
    ) {
        if find_subslice(&data[..probe_len], PDF_MAGIC).is_some() {
            embedded.push("PDF".to_string());
        }
    } else if matches!(
        primary,
        DetectedContainerKind::Hwp5Ole2 | DetectedContainerKind::RawOle2
    ) {
        // Check if ZIP EOCD sits near the end of an OLE2 file (OLE2+ZIP polyglot)
        let tail_start = data.len().saturating_sub(4096);
        if find_subslice(&data[tail_start..], &ZIP_EOCD_MAGIC).is_some()
            && find_subslice(data, &ZIP_LFH_MAGIC).is_some()
        {
            embedded.push("ZIP".to_string());
        }
    }

    // Check for PE/ELF executable header at non-zero offset near start or tail
    if let Some(pe_off) = find_pe_header_offset(data)
        && pe_off > 0
    {
        embedded.push("PE/MZ".to_string());
    }
    if let Some(elf_off) = find_subslice(data, b"\x7FELF")
        && elf_off > 0
    {
        embedded.push("ELF".to_string());
    }

    embedded
}

/// Find the byte offset of a validated Windows PE (`MZ` -> `e_lfanew` -> `PE\0\0`) header inside `data`.
pub(crate) fn find_pe_header_offset(data: &[u8]) -> Option<usize> {
    if data.len() < 68 {
        return None;
    }
    let mut pos = 0usize;
    while pos + 64 < data.len() {
        let Some(rel) = find_subslice(&data[pos..], b"MZ") else {
            break;
        };
        let mz_off = pos + rel;
        if mz_off + 64 <= data.len() {
            let e_lfanew = u32::from_le_bytes([
                data[mz_off + 60],
                data[mz_off + 61],
                data[mz_off + 62],
                data[mz_off + 63],
            ]) as usize;
            if (0x40..=0x1000).contains(&e_lfanew)
                && let Some(pe_off) = mz_off.checked_add(e_lfanew)
                && pe_off + 4 <= data.len()
                && &data[pe_off..pe_off + 4] == b"PE\0\0"
            {
                return Some(mz_off);
            }
        }
        pos = mz_off + 2;
    }
    None
}

/// Fast, allocation-free byte subslice search.
#[inline]
pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0usize;
    let limit = haystack.len() - needle.len();
    while i <= limit {
        if haystack[i] == first && &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Case-insensitive ASCII subslice search (allocation-free).
pub(crate) fn find_subslice_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() {
        return Some(0);
    }
    if needle_lower.len() > haystack.len() {
        return None;
    }
    let first = needle_lower[0];
    let limit = haystack.len() - needle_lower.len();
    for i in 0..=limit {
        if haystack[i].to_ascii_lowercase() == first {
            let mut matched = true;
            for j in 1..needle_lower.len() {
                if haystack[i + j].to_ascii_lowercase() != needle_lower[j] {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some(i);
            }
        }
    }
    None
}

/// Check if an ASCII name appears either as raw ASCII or UTF-16LE bytes (as in CFB directory entries).
pub(crate) fn contains_ascii_or_utf16le_marker(data: &[u8], ascii: &str) -> bool {
    if find_subslice(data, ascii.as_bytes()).is_some() {
        return true;
    }
    let mut utf16 = Vec::with_capacity(ascii.len() * 2);
    for b in ascii.bytes() {
        utf16.push(b);
        utf16.push(0);
    }
    find_subslice(data, &utf16).is_some()
}

/// Trim leading ASCII whitespace bytes without UTF-8 conversion.
#[inline]
pub(crate) fn trim_ascii_leading_whitespace(bytes: &[u8]) -> &[u8] {
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    &bytes[i..]
}

/// Encode raw bytes as lowercase hexadecimal string.
pub fn bytes_to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Format up to `max_bytes` of a byte slice as space-separated uppercase hex preview.
pub fn format_hex_preview(slice: &[u8], max_bytes: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let take = slice.len().min(max_bytes);
    let mut out = String::with_capacity(take * 3);
    for (idx, &b) in slice[..take].iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    if slice.len() > max_bytes {
        out.push_str(" ...");
    }
    out
}

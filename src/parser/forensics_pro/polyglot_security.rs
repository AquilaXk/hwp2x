//! Deep Security & Polyglot Document Analyzer for HWP 5.0, HWPX, HML, and PDF.
//!
//! Capabilities:
//! - Streaming bounded Deflate & Zlib inflation guard ([`bounded_inflate_deflate`],
//!   [`bounded_inflate_zlib`]) defeating ZIP-bombs and Zlib-bombs before allocation explosion.
//! - ZIP / HWPX archive auditor ([`scan_zip_security`]): declared & actual inflation ratios,
//!   overlapping entry detection (`zbsm`-style bombs), Zip-Slip path traversal, LFH/CD size
//!   mismatch spoofing, entry flooding, and nested archive detection.
//! - XML security analyzer ([`analyze_xml_security`]): Billion-Laughs / quadratic blowup
//!   expansion graph solver (with cycle detection), XXE (`SYSTEM`/`PUBLIC`/URI schemes),
//!   external DTD/schema references, XInclude/XSLT injection, deep nesting & attribute flooding.
//! - Embedded exploit & active content scanner ([`scan_embedded_exploits`]): EPS/PostScript
//!   dangerous operators, SWF/Flash headers, JavaScript/JScript/VBScript/ActiveX/PowerShell,
//!   DDE/DDEAUTO command injection, OLE Equation Editor (`Equation Native` CVE-2017-11882
//!   40-byte font-name overflow), `Ole10Native` executable droppers, and shellcode/heap-spray
//!   heuristics.
//! - PDF security scanner ([`scan_pdf_security`]): active actions (`/JS`, `/OpenAction`,
//!   `/Launch`, `/AA`, `/RichMedia`, `/EmbeddedFile`, `/JBIG2Decode`, `/XFA`) and bounded
//!   `/FlateDecode` bomb scanning.
//! - Polyglot & trailing appended payload detector ([`detect_polyglot_and_trailers`]): exact
//!   logical EOF calculation for OLE2 CFB, ZIP, PDF, and XML + preamble/trailer magic scanning
//!   for PE/MZ, ELF, Mach-O, ZIP, RAR, 7z, GZIP, PDF, OLE2, HTML/Script, and shell scripts.
//! - HWP 5.0 record-header tag/size overflow & `PARA_TEXT` control-stride auditor
//!   ([`audit_hwp5_record_stream`]).
//!
//! 100% pure safe Rust, zero `unsafe`, WASM32-safe.

use super::{
    DetectedContainerKind, FindingCategory, ForensicFinding, ForensicsConfig, PDF_MAGIC,
    ParserForensicsEngine, RiskSeverity, ZIP_EOCD_MAGIC, ZIP_LFH_MAGIC, find_pe_header_offset,
    find_subslice, find_subslice_ascii_ci,
};
use crate::parser::binary_pro::cfb_inspector::{CFB_MAGIC, extract_cfb_stream, inspect_cfb};
use crate::parser::hwp5::header::parse_model_file_header;
use crate::parser::hwp5::record::{tags, unpack_record_header};
use flate2::read::{DeflateDecoder, ZlibDecoder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

const INFLATE_CHUNK_BYTES: usize = 4096;
const ZIP_CD_MAGIC: [u8; 4] = [0x50, 0x4B, 0x01, 0x02];

/// Outcome of a bounded streaming inflation pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BoundedInflateOutcome {
    /// Stream decompressed cleanly within size and ratio limits.
    Ok {
        stats: StreamInflateStats,
        #[serde(skip)]
        data: Vec<u8>,
    },
    /// Stream exceeded `max_inflate_bytes`.
    SizeLimitExceeded { stats: StreamInflateStats },
    /// Stream exceeded `max_inflate_ratio` after the grace floor.
    RatioLimitExceeded { stats: StreamInflateStats },
    /// Stream failed to inflate cleanly (possibly truncated or corrupted).
    CorruptStream {
        stats: StreamInflateStats,
        error: String,
        #[serde(skip)]
        partial_data: Vec<u8>,
    },
}

impl BoundedInflateOutcome {
    /// Returns true if the stream triggered a bomb limit (size or ratio).
    pub const fn is_bomb(&self) -> bool {
        matches!(
            self,
            Self::SizeLimitExceeded { .. } | Self::RatioLimitExceeded { .. }
        )
    }

    /// Access inflation statistics regardless of outcome.
    pub const fn stats(&self) -> &StreamInflateStats {
        match self {
            Self::Ok { stats, .. }
            | Self::SizeLimitExceeded { stats }
            | Self::RatioLimitExceeded { stats }
            | Self::CorruptStream { stats, .. } => stats,
        }
    }

    /// Borrow decompressed data if inflation succeeded (or partial salvaged bytes if corrupt).
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Ok { data, .. } => Some(data),
            Self::CorruptStream { partial_data, .. } if !partial_data.is_empty() => {
                Some(partial_data)
            }
            _ => None,
        }
    }
}

/// Telemetry gathered while inflating a single compressed stream.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreamInflateStats {
    pub stream_name: String,
    pub codec: String,
    pub compressed_input_len: usize,
    pub compressed_consumed: usize,
    pub uncompressed_produced: usize,
    pub peak_ratio: f64,
    pub aborted_early: bool,
}

/// Summary of compression bomb checks across all streams in a document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompressionBombReport {
    pub streams_checked: usize,
    pub bombs_detected: usize,
    pub total_compressed_bytes: usize,
    pub total_uncompressed_bytes: usize,
    pub max_observed_ratio: f64,
    pub stream_stats: Vec<StreamInflateStats>,
}

/// Audit result for an individual ZIP entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZipEntryAudit {
    pub name: String,
    pub compression_method: u16,
    pub local_header_offset: usize,
    pub data_start_offset: usize,
    pub data_end_offset: usize,
    pub declared_compressed_size: u64,
    pub declared_uncompressed_size: u64,
    pub declared_ratio: f64,
    pub actual_uncompressed_size: Option<usize>,
    pub actual_ratio: Option<f64>,
    pub has_path_traversal: bool,
    pub has_header_mismatch: bool,
    pub overlaps_another_entry: bool,
    pub is_nested_archive: bool,
    pub is_bomb: bool,
}

/// Security audit report for a ZIP / HWPX archive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZipSecurityReport {
    pub eocd_offset: Option<usize>,
    pub cd_offset: Option<usize>,
    pub cd_entry_count: usize,
    pub lfh_count: usize,
    pub overlapping_entry_pairs: usize,
    pub zip_slip_count: usize,
    pub header_mismatch_count: usize,
    pub bomb_entry_count: usize,
    pub nested_archive_count: usize,
    pub total_declared_uncompressed: u64,
    pub total_actual_uncompressed: usize,
    pub entries: Vec<ZipEntryAudit>,
}

/// Statistics for XML entity declarations and projected amplification.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct XmlEntityStats {
    pub has_doctype: bool,
    pub has_external_dtd: bool,
    pub entity_declaration_count: usize,
    pub external_entity_count: usize,
    pub parameter_entity_count: usize,
    pub has_entity_cycle: bool,
    pub max_entity_chain_depth: usize,
    pub estimated_expanded_bytes: u64,
    pub external_uris: Vec<String>,
}

/// Security audit report for an XML / HML / HWPX-XML document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct XmlSecurityReport {
    pub source_name: String,
    pub input_bytes: usize,
    pub max_element_depth: usize,
    pub max_attributes_on_element: usize,
    pub entity_stats: XmlEntityStats,
    pub has_xinclude: bool,
    pub has_xslt_or_stylesheet: bool,
    pub has_external_schema_location: bool,
    pub suspicious_uris: Vec<String>,
    pub findings: Vec<ForensicFinding>,
}

/// Category of embedded exploit or active content signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExploitKind {
    EpsPostScript,
    SwfFlash,
    JavaScriptOrJScript,
    VbScriptOrActiveX,
    DdeCommandInjection,
    OleEquationOverflow,
    OleEmbeddedExecutable,
    ShellcodeOrHeapSpray,
    SuspiciousUriScheme,
    HwpScriptStream,
}

impl ExploitKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EpsPostScript => "eps_postscript",
            Self::SwfFlash => "swf_flash",
            Self::JavaScriptOrJScript => "javascript_jscript",
            Self::VbScriptOrActiveX => "vbscript_activex",
            Self::DdeCommandInjection => "dde_command_injection",
            Self::OleEquationOverflow => "ole_equation_overflow",
            Self::OleEmbeddedExecutable => "ole_embedded_executable",
            Self::ShellcodeOrHeapSpray => "shellcode_heap_spray",
            Self::SuspiciousUriScheme => "suspicious_uri_scheme",
            Self::HwpScriptStream => "hwp_script_stream",
        }
    }
}

/// A matched exploit/active-content signature hit inside a stream or buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExploitSignatureHit {
    pub kind: ExploitKind,
    pub severity: RiskSeverity,
    pub stream_name: String,
    pub offset: usize,
    pub matched_pattern: String,
    pub detail: String,
    pub evidence_hex: String,
}

/// Security audit report for a PDF container.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PdfSecurityReport {
    pub pdf_header_offset: Option<usize>,
    pub version_tag: Option<String>,
    pub has_javascript: bool,
    pub has_open_action: bool,
    pub has_additional_actions: bool,
    pub has_launch_action: bool,
    pub has_embedded_files: bool,
    pub has_rich_media: bool,
    pub has_jbig2: bool,
    pub has_xfa: bool,
    pub has_encryption: bool,
    pub suspicious_keywords: Vec<String>,
    pub flate_streams_checked: usize,
    pub flate_bombs_detected: usize,
}

/// Details of preamble or trailing appended bytes outside a container's logical bounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailingPayloadInfo {
    pub region: String,
    pub offset: usize,
    pub length: usize,
    pub detected_signatures: Vec<String>,
    pub non_zero_bytes: usize,
    pub preview_hex: String,
}

/// Polyglot / appended payload detection report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolyglotFinding {
    pub primary_container: String,
    pub logical_start_offset: usize,
    pub logical_end_offset: usize,
    pub physical_size: usize,
    pub preamble_bytes: usize,
    pub trailing_bytes: usize,
    pub detected_polyglot_pairs: Vec<String>,
    pub payload_regions: Vec<TrailingPayloadInfo>,
    pub findings: Vec<ForensicFinding>,
}

/// Classification of HWP 5.0 TLV record-header attack or structural anomaly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RecordAnomalyKind {
    TruncatedHeader,
    TruncatedExtendedSize,
    SizeExceedsStream,
    SizeLimitOverflow,
    IntegerWraparound,
    InvalidTagId,
    LevelJumpExplosion,
    ExcessiveNestingDepth,
    RecordCountFlood,
    ParaTextControlOverrun,
    ParaCharCountMismatch,
}

/// Individual HWP 5.0 record-header anomaly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAnomaly {
    pub kind: RecordAnomalyKind,
    pub severity: RiskSeverity,
    pub record_index: usize,
    pub offset: usize,
    pub tag_id: u16,
    pub level: u16,
    pub declared_size: u64,
    pub detail: String,
}

/// Complete audit summary for one uncompressed HWP 5.0 TLV record stream.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecordStreamAudit {
    pub stream_name: String,
    pub stream_bytes: usize,
    pub records_parsed: usize,
    pub max_level_seen: u16,
    pub max_record_size_seen: usize,
    pub truncated_tail_bytes: usize,
    pub anomalies: Vec<RecordAnomaly>,
}

/// Aggregate security & polyglot report returned by [`analyze_security`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecurityAnalysisReport {
    pub compression_bombs: CompressionBombReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_security: Option<ZipSecurityReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xml_reports: Vec<XmlSecurityReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf_security: Option<PdfSecurityReport>,
    pub exploit_hits: Vec<ExploitSignatureHit>,
    pub polyglot: PolyglotFinding,
    pub record_audits: Vec<RecordStreamAudit>,
    pub findings: Vec<ForensicFinding>,
}

// ============================================================================
// 1. Streaming Bounded Deflate & Zlib Inflation Guard
// ============================================================================

/// Inflate a raw RFC 1951 deflate stream with strict per-chunk byte and ratio guards.
pub fn bounded_inflate_deflate(
    input: &[u8],
    stream_name: &str,
    config: &ForensicsConfig,
) -> BoundedInflateOutcome {
    let mut decoder = DeflateDecoder::new(input);
    let mut out = Vec::with_capacity(input.len().min(65536));
    let mut chunk = [0u8; INFLATE_CHUNK_BYTES];
    let mut stats = StreamInflateStats {
        stream_name: stream_name.to_string(),
        codec: "deflate".to_string(),
        compressed_input_len: input.len(),
        ..StreamInflateStats::default()
    };

    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => {
                stats.compressed_consumed = decoder.total_in() as usize;
                stats.uncompressed_produced = out.len();
                let denom = stats.compressed_consumed.max(1) as f64;
                let ratio = (out.len() as f64) / denom;
                if ratio > stats.peak_ratio {
                    stats.peak_ratio = ratio;
                }
                if out.len() >= config.ratio_grace_bytes
                    && stats.peak_ratio > config.max_inflate_ratio
                {
                    stats.aborted_early = true;
                    return BoundedInflateOutcome::RatioLimitExceeded { stats };
                }
                return BoundedInflateOutcome::Ok { stats, data: out };
            }
            Ok(n) => {
                let next_len = out.len().saturating_add(n);
                stats.compressed_consumed = decoder.total_in() as usize;
                stats.uncompressed_produced = next_len;
                let denom = stats.compressed_consumed.max(1) as f64;
                let ratio = (next_len as f64) / denom;
                if ratio > stats.peak_ratio {
                    stats.peak_ratio = ratio;
                }

                if next_len > config.max_inflate_bytes {
                    stats.aborted_early = true;
                    return BoundedInflateOutcome::SizeLimitExceeded { stats };
                }
                if next_len >= config.ratio_grace_bytes && ratio > config.max_inflate_ratio {
                    stats.aborted_early = true;
                    return BoundedInflateOutcome::RatioLimitExceeded { stats };
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(err) => {
                stats.compressed_consumed = decoder.total_in() as usize;
                stats.uncompressed_produced = out.len();
                return BoundedInflateOutcome::CorruptStream {
                    stats,
                    error: err.to_string(),
                    partial_data: out,
                };
            }
        }
    }
}

/// Inflate an RFC 1950 zlib-wrapped stream with strict per-chunk byte and ratio guards.
pub fn bounded_inflate_zlib(
    input: &[u8],
    stream_name: &str,
    config: &ForensicsConfig,
) -> BoundedInflateOutcome {
    let mut decoder = ZlibDecoder::new(input);
    let mut out = Vec::with_capacity(input.len().min(65536));
    let mut chunk = [0u8; INFLATE_CHUNK_BYTES];
    let mut stats = StreamInflateStats {
        stream_name: stream_name.to_string(),
        codec: "zlib".to_string(),
        compressed_input_len: input.len(),
        ..StreamInflateStats::default()
    };

    loop {
        match decoder.read(&mut chunk) {
            Ok(0) => {
                stats.compressed_consumed = decoder.total_in() as usize;
                stats.uncompressed_produced = out.len();
                let denom = stats.compressed_consumed.max(1) as f64;
                let ratio = (out.len() as f64) / denom;
                if ratio > stats.peak_ratio {
                    stats.peak_ratio = ratio;
                }
                if out.len() >= config.ratio_grace_bytes
                    && stats.peak_ratio > config.max_inflate_ratio
                {
                    stats.aborted_early = true;
                    return BoundedInflateOutcome::RatioLimitExceeded { stats };
                }
                return BoundedInflateOutcome::Ok { stats, data: out };
            }
            Ok(n) => {
                let next_len = out.len().saturating_add(n);
                stats.compressed_consumed = decoder.total_in() as usize;
                stats.uncompressed_produced = next_len;
                let denom = stats.compressed_consumed.max(1) as f64;
                let ratio = (next_len as f64) / denom;
                if ratio > stats.peak_ratio {
                    stats.peak_ratio = ratio;
                }

                if next_len > config.max_inflate_bytes {
                    stats.aborted_early = true;
                    return BoundedInflateOutcome::SizeLimitExceeded { stats };
                }
                if next_len >= config.ratio_grace_bytes && ratio > config.max_inflate_ratio {
                    stats.aborted_early = true;
                    return BoundedInflateOutcome::RatioLimitExceeded { stats };
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(err) => {
                stats.compressed_consumed = decoder.total_in() as usize;
                stats.uncompressed_produced = out.len();
                return BoundedInflateOutcome::CorruptStream {
                    stats,
                    error: err.to_string(),
                    partial_data: out,
                };
            }
        }
    }
}

// ============================================================================
// 2. ZIP / HWPX Archive Security Scanner
// ============================================================================

/// Locate the last plausible End-of-Central-Directory (`PK\x05\x06`) record in `data`.
pub(crate) fn find_zip_eocd_offset(data: &[u8]) -> Option<usize> {
    if data.len() < 22 {
        return None;
    }
    let min_pos = data.len().saturating_sub(65_557);
    let mut pos = data.len() - 22;
    loop {
        if data[pos..pos + 4] == ZIP_EOCD_MAGIC {
            let comment_len = u16::from_le_bytes([data[pos + 20], data[pos + 21]]) as usize;
            if pos + 22 + comment_len <= data.len() {
                return Some(pos);
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    None
}

#[inline]
fn rd_u16_le(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn rd_u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Check if an archive path attempts Zip-Slip directory traversal or absolute path escape.
fn is_zip_slip_path(name: &str) -> bool {
    if name.contains('\0') {
        return true;
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return true;
    }
    // Windows drive prefix like C:\ or C:/
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    for segment in name.split(['/', '\\']) {
        if segment == ".." {
            return true;
        }
    }
    false
}

/// Audit a ZIP / HWPX archive for ZIP-bombs, overlapping entries, Zip-Slip, header spoofing,
/// XML attacks in extracted XML entries, and embedded exploit payloads.
pub fn scan_zip_security(
    data: &[u8],
    config: &ForensicsConfig,
) -> (
    ZipSecurityReport,
    Vec<XmlSecurityReport>,
    Vec<ExploitSignatureHit>,
    Vec<ForensicFinding>,
) {
    let mut report = ZipSecurityReport::default();
    let mut xml_reports = Vec::new();
    let mut exploit_hits = Vec::new();
    let mut findings = Vec::new();

    // Count all raw LFH signatures for comparison against Central Directory
    let mut lfh_positions = Vec::new();
    let mut scan_pos = 0usize;
    while scan_pos + 30 <= data.len() {
        let Some(rel) = find_subslice(&data[scan_pos..], &ZIP_LFH_MAGIC) else {
            break;
        };
        let off = scan_pos + rel;
        lfh_positions.push(off);
        scan_pos = off + 4;
        if lfh_positions.len() > config.max_zip_entries.saturating_mul(2) {
            break;
        }
    }
    report.lfh_count = lfh_positions.len();

    let eocd_off = find_zip_eocd_offset(data);
    report.eocd_offset = eocd_off;

    // Collect entry descriptors either from Central Directory or falling back to LFH scan.
    struct RawZipDesc {
        name: String,
        method: u16,
        flags: u16,
        cd_comp: u64,
        cd_uncomp: u64,
        lfh_offset: usize,
        from_cd: bool,
    }

    let mut raw_entries: Vec<RawZipDesc> = Vec::new();

    if let Some(eocd) = eocd_off {
        let cd_count = usize::from(rd_u16_le(data, eocd + 10).unwrap_or(0));
        let cd_size = rd_u32_le(data, eocd + 12).unwrap_or(0) as usize;
        let cd_offset = rd_u32_le(data, eocd + 16).unwrap_or(0) as usize;
        report.cd_offset = Some(cd_offset);
        report.cd_entry_count = cd_count;

        if cd_count > config.max_zip_entries {
            findings.push(
                ForensicFinding::new(
                    "FOR-ZIP-004",
                    RiskSeverity::High,
                    FindingCategory::CompressionBomb,
                    "Excessive ZIP entry count",
                    format!(
                        "ZIP Central Directory declares {cd_count} entries (limit {}).",
                        config.max_zip_entries
                    ),
                )
                .with_offset(eocd)
                .with_recommendation(
                    "Reject archives with extreme entry counts to prevent file-count DoS.",
                ),
            );
        }

        let mut pos = cd_offset;
        let cd_end = cd_offset.saturating_add(cd_size).min(data.len());
        while pos + 46 <= cd_end && raw_entries.len() < config.max_zip_entries {
            if data[pos..pos + 4] != ZIP_CD_MAGIC {
                break;
            }
            let flags = rd_u16_le(data, pos + 8).unwrap_or(0);
            let method = rd_u16_le(data, pos + 10).unwrap_or(0);
            let comp_size = u64::from(rd_u32_le(data, pos + 20).unwrap_or(0));
            let uncomp_size = u64::from(rd_u32_le(data, pos + 24).unwrap_or(0));
            let name_len = usize::from(rd_u16_le(data, pos + 28).unwrap_or(0));
            let extra_len = usize::from(rd_u16_le(data, pos + 30).unwrap_or(0));
            let comment_len = usize::from(rd_u16_le(data, pos + 32).unwrap_or(0));
            let lfh_offset = rd_u32_le(data, pos + 42).unwrap_or(0) as usize;

            let name_start = pos + 46;
            let name_end = name_start.saturating_add(name_len).min(data.len());
            let name = String::from_utf8_lossy(&data[name_start..name_end]).into_owned();

            raw_entries.push(RawZipDesc {
                name,
                method,
                flags,
                cd_comp: comp_size,
                cd_uncomp: uncomp_size,
                lfh_offset,
                from_cd: true,
            });

            let step = 46usize
                .saturating_add(name_len)
                .saturating_add(extra_len)
                .saturating_add(comment_len);
            if step == 0 {
                break;
            }
            pos = pos.saturating_add(step);
        }
    } else if !lfh_positions.is_empty() {
        findings.push(
            ForensicFinding::new(
                "FOR-ZIP-005",
                RiskSeverity::Medium,
                FindingCategory::ContainerCorruption,
                "Missing ZIP End-of-Central-Directory (EOCD)",
                format!(
                    "Found {} Local File Header(s) without a valid EOCD record; archive is truncated or corrupted.",
                    lfh_positions.len()
                ),
            )
            .with_recommendation(
                "Use `stream_carver::carve_zip_local_headers` to salvage entries safely.",
            ),
        );
        for &lfh_off in lfh_positions.iter().take(config.max_zip_entries) {
            if lfh_off + 30 > data.len() {
                continue;
            }
            let flags = rd_u16_le(data, lfh_off + 6).unwrap_or(0);
            let method = rd_u16_le(data, lfh_off + 8).unwrap_or(0);
            let comp_size = u64::from(rd_u32_le(data, lfh_off + 18).unwrap_or(0));
            let uncomp_size = u64::from(rd_u32_le(data, lfh_off + 22).unwrap_or(0));
            let name_len = usize::from(rd_u16_le(data, lfh_off + 26).unwrap_or(0));
            let name_start = lfh_off + 30;
            let name_end = name_start.saturating_add(name_len).min(data.len());
            let name = String::from_utf8_lossy(&data[name_start..name_end]).into_owned();
            raw_entries.push(RawZipDesc {
                name,
                method,
                flags,
                cd_comp: comp_size,
                cd_uncomp: uncomp_size,
                lfh_offset: lfh_off,
                from_cd: false,
            });
        }
    }

    let mut total_actual_uncompressed = 0usize;
    let mut data_ranges: Vec<(usize, usize, usize)> = Vec::new(); // (start, end, entry_idx)

    for desc in raw_entries {
        let lfh = desc.lfh_offset;
        if lfh + 30 > data.len() || data[lfh..lfh + 4] != ZIP_LFH_MAGIC {
            continue;
        }
        let lfh_flags = rd_u16_le(data, lfh + 6).unwrap_or(desc.flags);
        let lfh_method = rd_u16_le(data, lfh + 8).unwrap_or(desc.method);
        let lfh_comp = u64::from(rd_u32_le(data, lfh + 18).unwrap_or(0));
        let lfh_uncomp = u64::from(rd_u32_le(data, lfh + 22).unwrap_or(0));
        let lfh_name_len = usize::from(rd_u16_le(data, lfh + 26).unwrap_or(0));
        let lfh_extra_len = usize::from(rd_u16_le(data, lfh + 28).unwrap_or(0));

        let data_start = lfh
            .saturating_add(30)
            .saturating_add(lfh_name_len)
            .saturating_add(lfh_extra_len)
            .min(data.len());

        let has_data_descriptor = (lfh_flags & 0x0008) != 0;
        let has_header_mismatch = desc.from_cd
            && !has_data_descriptor
            && (lfh_comp != desc.cd_comp || lfh_uncomp != desc.cd_uncomp);

        let effective_comp = if desc.cd_comp > 0 {
            desc.cd_comp
        } else {
            lfh_comp
        };
        let effective_uncomp = if desc.cd_uncomp > 0 {
            desc.cd_uncomp
        } else {
            lfh_uncomp
        };
        let data_end = data_start
            .saturating_add(effective_comp as usize)
            .min(data.len());

        let declared_ratio = if effective_comp > 0 {
            (effective_uncomp as f64) / (effective_comp as f64)
        } else if effective_uncomp > 0 {
            f64::INFINITY
        } else {
            1.0
        };

        let has_path_traversal = is_zip_slip_path(&desc.name);
        if has_path_traversal {
            report.zip_slip_count += 1;
            findings.push(
                ForensicFinding::new(
                    "FOR-ZIP-003",
                    RiskSeverity::Critical,
                    FindingCategory::EmbeddedExploit,
                    "Zip-Slip path traversal entry detected",
                    format!(
                        "ZIP entry '{}' attempts directory traversal or absolute path escape.",
                        desc.name
                    ),
                )
                .with_offset(lfh)
                .with_stream(desc.name.clone())
                .with_recommendation(
                    "Reject archives containing `..`, absolute paths, drive prefixes, or NUL bytes.",
                )
                .with_tag("zip-slip"),
            );
        }

        if has_header_mismatch {
            report.header_mismatch_count += 1;
            findings.push(
                ForensicFinding::new(
                    "FOR-ZIP-006",
                    RiskSeverity::High,
                    FindingCategory::PolyglotPayload,
                    "ZIP Local Header vs Central Directory size spoofing",
                    format!(
                        "Entry '{}' declares LFH ({}/{}) vs CD ({}/{}) without data descriptor flag.",
                        desc.name, lfh_comp, lfh_uncomp, desc.cd_comp, desc.cd_uncomp
                    ),
                )
                .with_offset(lfh)
                .with_stream(desc.name.clone())
                .with_recommendation(
                    "Treat mismatched LFH/CD sizes as potential parser-differential evasion.",
                ),
            );
        }

        let mut is_bomb = false;
        if effective_uncomp as usize >= config.ratio_grace_bytes
            && (declared_ratio > config.max_inflate_ratio
                || effective_uncomp > config.max_inflate_bytes as u64)
        {
            is_bomb = true;
            findings.push(
                ForensicFinding::new(
                    "FOR-ZIP-001",
                    RiskSeverity::Critical,
                    FindingCategory::CompressionBomb,
                    "ZIP bomb declared size/ratio anomaly",
                    format!(
                        "Entry '{}' declares {} compressed -> {} uncompressed bytes (ratio {:.1}x, limit {:.1}x / {} bytes).",
                        desc.name,
                        effective_comp,
                        effective_uncomp,
                        declared_ratio,
                        config.max_inflate_ratio,
                        config.max_inflate_bytes
                    ),
                )
                .with_offset(lfh)
                .with_stream(desc.name.clone())
                .with_recommendation("Block extraction immediately using bounded streaming inflation.")
                .with_tag("zip-bomb"),
            );
        }

        report.total_declared_uncompressed = report
            .total_declared_uncompressed
            .saturating_add(effective_uncomp);

        let payload_slice = if data_start < data.len() {
            if effective_comp > 0 {
                &data[data_start..data_end]
            } else {
                &data[data_start..]
            }
        } else {
            &[]
        };

        // Perform bounded inflation to verify actual ratio & inspect XML/exploits
        let mut actual_uncomp: Option<usize> = None;
        let mut actual_ratio: Option<f64> = None;
        let mut extracted_bytes: Option<Vec<u8>> = None;

        if !is_bomb && !payload_slice.is_empty() {
            match lfh_method {
                0 => {
                    let stored_len = payload_slice.len().min(config.max_inflate_bytes);
                    actual_uncomp = Some(stored_len);
                    actual_ratio = Some(1.0);
                    total_actual_uncompressed =
                        total_actual_uncompressed.saturating_add(stored_len);
                    extracted_bytes = Some(payload_slice[..stored_len].to_vec());
                }
                8 => {
                    let outcome = bounded_inflate_deflate(payload_slice, &desc.name, config);
                    let st = outcome.stats();
                    actual_uncomp = Some(st.uncompressed_produced);
                    actual_ratio = Some(st.peak_ratio);
                    total_actual_uncompressed =
                        total_actual_uncompressed.saturating_add(st.uncompressed_produced);
                    if outcome.is_bomb() {
                        is_bomb = true;
                        findings.push(
                            ForensicFinding::new(
                                "FOR-ZIP-002",
                                RiskSeverity::Critical,
                                FindingCategory::CompressionBomb,
                                "ZIP deflate stream exceeded streaming bomb guard",
                                format!(
                                    "Entry '{}' expanded {} -> {} bytes (peak ratio {:.1}x) and was aborted early.",
                                    desc.name,
                                    st.compressed_consumed,
                                    st.uncompressed_produced,
                                    st.peak_ratio
                                ),
                            )
                            .with_offset(data_start)
                            .with_stream(desc.name.clone())
                            .with_recommendation("Quarantine archive; decompression bomb detected.")
                            .with_tag("zip-bomb"),
                        );
                    } else if let Some(b) = outcome.bytes() {
                        extracted_bytes = Some(b.to_vec());
                    }
                }
                _ => {}
            }
        }

        if is_bomb {
            report.bomb_entry_count += 1;
        }

        let lower_name = desc.name.to_ascii_lowercase();
        let mut is_nested_archive = lower_name.ends_with(".zip")
            || lower_name.ends_with(".hwpx")
            || lower_name.ends_with(".docx")
            || lower_name.ends_with(".jar");

        if let Some(ref content) = extracted_bytes {
            if content.len() >= 4 && content[..4] == ZIP_LFH_MAGIC {
                is_nested_archive = true;
            }
            if lower_name.ends_with(".xml")
                || lower_name.ends_with(".hpf")
                || lower_name.ends_with(".rels")
                || lower_name.ends_with(".rdf")
                || lower_name.ends_with(".hml")
            {
                let xml_rep = analyze_xml_security(content, &desc.name, config);
                findings.extend(xml_rep.findings.iter().cloned());
                xml_reports.push(xml_rep);
            }
            let hits = scan_embedded_exploits(content, &desc.name);
            for hit in &hits {
                findings.push(exploit_hit_to_finding(hit));
            }
            exploit_hits.extend(hits);
        }

        if is_nested_archive {
            report.nested_archive_count += 1;
            findings.push(
                ForensicFinding::new(
                    "FOR-ZIP-008",
                    RiskSeverity::Low,
                    FindingCategory::CompressionBomb,
                    "Nested ZIP archive inside container",
                    format!("Entry '{}' appears to be a nested ZIP archive.", desc.name),
                )
                .with_offset(lfh)
                .with_stream(desc.name.clone())
                .with_recommendation(
                    "Enforce bounded recursion depth when inspecting nested archives.",
                ),
            );
        }

        let entry_idx = report.entries.len();
        if data_end > data_start {
            data_ranges.push((data_start, data_end, entry_idx));
        }

        report.entries.push(ZipEntryAudit {
            name: desc.name,
            compression_method: lfh_method,
            local_header_offset: lfh,
            data_start_offset: data_start,
            data_end_offset: data_end,
            declared_compressed_size: effective_comp,
            declared_uncompressed_size: effective_uncomp,
            declared_ratio,
            actual_uncompressed_size: actual_uncomp,
            actual_ratio,
            has_path_traversal,
            has_header_mismatch,
            overlaps_another_entry: false,
            is_nested_archive,
            is_bomb,
        });
    }

    report.total_actual_uncompressed = total_actual_uncompressed;

    if report.total_declared_uncompressed > config.max_total_inflate_bytes as u64
        || total_actual_uncompressed > config.max_total_inflate_bytes
    {
        findings.push(
            ForensicFinding::new(
                "FOR-ZIP-009",
                RiskSeverity::Critical,
                FindingCategory::CompressionBomb,
                "Aggregate ZIP expansion exceeds total budget",
                format!(
                    "Aggregate declared={} bytes / actual={} bytes exceeds budget {} bytes.",
                    report.total_declared_uncompressed,
                    total_actual_uncompressed,
                    config.max_total_inflate_bytes
                ),
            )
            .with_recommendation("Reject archive; cumulative extraction budget exceeded.")
            .with_tag("zip-bomb"),
        );
    }

    // Detect overlapping ZIP entry payloads (`zbsm.zip` non-recursive bomb technique)
    data_ranges.sort_by_key(|&(start, end, _)| (start, end));
    for window in data_ranges.windows(2) {
        let (s1, e1, idx1) = window[0];
        let (s2, _e2, idx2) = window[1];
        if e1 > s2 {
            report.overlapping_entry_pairs += 1;
            report.entries[idx1].overlaps_another_entry = true;
            report.entries[idx2].overlaps_another_entry = true;
            findings.push(
                ForensicFinding::new(
                    "FOR-ZIP-007",
                    RiskSeverity::Critical,
                    FindingCategory::CompressionBomb,
                    "Overlapping ZIP entry payload offsets detected",
                    format!(
                        "Entry '{}' [{s1:#x}..{e1:#x}] overlaps entry '{}' starting at {s2:#x} (classic non-recursive ZIP bomb technique).",
                        report.entries[idx1].name, report.entries[idx2].name
                    ),
                )
                .with_offset(s2)
                .with_recommendation("Reject archives with overlapping Central Directory payload spans.")
                .with_tag("overlapping-zip-bomb"),
            );
        }
    }

    (report, xml_reports, exploit_hits, findings)
}

// ============================================================================
// 3. XML Billion-Laughs, XXE, External DTD & XInclude Analyzer
// ============================================================================

#[derive(Debug, Clone)]
struct ParsedEntityDef {
    literal_len: u64,
    refs: Vec<String>,
    is_external: bool,
    is_parameter: bool,
    external_uri: Option<String>,
}

/// Analyze XML / HML / HWPX-XML payloads for Billion-Laughs, XXE, External DTD, XInclude,
/// XSLT/stylesheet injection, deep element nesting, and attribute flooding.
pub fn analyze_xml_security(
    bytes: &[u8],
    source_name: &str,
    config: &ForensicsConfig,
) -> XmlSecurityReport {
    let mut report = XmlSecurityReport {
        source_name: source_name.to_string(),
        input_bytes: bytes.len(),
        ..XmlSecurityReport::default()
    };

    let text = String::from_utf8_lossy(bytes);
    let lower = text.to_ascii_lowercase();

    // 1. DOCTYPE & Entity declarations
    if let Some(dt_idx) = lower.find("<!doctype") {
        report.entity_stats.has_doctype = true;
        let doctype_slice = extract_doctype_region(&text[dt_idx..]);
        let dt_lower = doctype_slice.to_ascii_lowercase();

        // Check for external DTD reference outside the internal subset `[`
        let header_part = dt_lower.split('[').next().unwrap_or(&dt_lower);
        if header_part.contains(" system ")
            || header_part.contains("\tsystem ")
            || header_part.contains(" public ")
            || header_part.contains("\tpublic ")
        {
            report.entity_stats.has_external_dtd = true;
            report.findings.push(
                ForensicFinding::new(
                    "FOR-XML-003",
                    RiskSeverity::High,
                    FindingCategory::XmlInjection,
                    "External DTD declaration detected in XML DOCTYPE",
                    format!(
                        "XML '{source_name}' references an external DTD via SYSTEM/PUBLIC in <!DOCTYPE>."
                    ),
                )
                .with_offset(dt_idx)
                .with_stream(source_name.to_string())
                .with_recommendation(
                    "Disable external DTD resolution and prohibit DOCTYPE declarations in document XML.",
                )
                .with_tag("xxe")
                .with_tag("external-dtd"),
            );
        }

        // Parse every <!ENTITY ...> declaration inside DOCTYPE
        let entities = parse_xml_entity_declarations(doctype_slice);
        report.entity_stats.entity_declaration_count = entities.len();

        for (name, def) in &entities {
            if def.is_parameter {
                report.entity_stats.parameter_entity_count += 1;
            }
            if def.is_external {
                report.entity_stats.external_entity_count += 1;
                if let Some(uri) = &def.external_uri {
                    report.entity_stats.external_uris.push(uri.clone());
                }
                report.findings.push(
                    ForensicFinding::new(
                        "FOR-XML-002",
                        RiskSeverity::Critical,
                        FindingCategory::XmlInjection,
                        "XXE (XML External Entity) declaration detected",
                        format!(
                            "Entity '{}' in '{source_name}' declares an external resource ({:?}).",
                            name, def.external_uri
                        ),
                    )
                    .with_offset(dt_idx)
                    .with_stream(source_name.to_string())
                    .with_recommendation("Reject XML containing SYSTEM/PUBLIC entity declarations.")
                    .with_tag("xxe"),
                );
            }
        }

        if entities.len() > config.max_xml_entity_count {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-XML-007",
                    RiskSeverity::High,
                    FindingCategory::XmlInjection,
                    "Excessive XML entity declarations",
                    format!(
                        "XML '{source_name}' defines {} entities (limit {}).",
                        entities.len(),
                        config.max_xml_entity_count
                    ),
                )
                .with_offset(dt_idx)
                .with_stream(source_name.to_string())
                .with_recommendation("Cap or disallow custom XML entity declarations."),
            );
        }

        // Compute entity expansion graph (Billion Laughs / Quadratic Blowup)
        let mut memo: HashMap<String, (u64, usize)> = HashMap::new();
        let mut visiting: HashSet<String> = HashSet::new();
        let mut has_cycle = false;
        let mut max_chain_depth = 0usize;

        for name in entities.keys() {
            let (sz, depth, cyc) =
                compute_entity_expansion(name, &entities, &mut memo, &mut visiting);
            if cyc {
                has_cycle = true;
            }
            if depth > max_chain_depth {
                max_chain_depth = depth;
            }
            if sz > report.entity_stats.estimated_expanded_bytes {
                report.entity_stats.estimated_expanded_bytes = sz;
            }
        }

        // Also multiply by occurrences of each entity reference in the XML body outside DOCTYPE
        let body_start = dt_idx.saturating_add(doctype_slice.len()).min(text.len());
        let body = &text[body_start..];
        let mut body_expanded = 0u64;
        for (name, &(single_size, _)) in &memo {
            let needle = format!("&{name};");
            let count = body.matches(&needle).count() as u64;
            if count > 0 {
                body_expanded = body_expanded.saturating_add(single_size.saturating_mul(count));
            }
        }
        if body_expanded > report.entity_stats.estimated_expanded_bytes {
            report.entity_stats.estimated_expanded_bytes = body_expanded;
        }
        report.entity_stats.has_entity_cycle = has_cycle;
        report.entity_stats.max_entity_chain_depth = max_chain_depth;

        if has_cycle {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-XML-001",
                    RiskSeverity::Critical,
                    FindingCategory::XmlInjection,
                    "Cyclic recursive XML entity definition detected",
                    format!(
                        "XML '{source_name}' contains cyclic <!ENTITY> references causing infinite expansion."
                    ),
                )
                .with_offset(dt_idx)
                .with_stream(source_name.to_string())
                .with_recommendation("Reject XML with recursive or nested entity definitions.")
                .with_tag("billion-laughs"),
            );
        } else if report.entity_stats.estimated_expanded_bytes
            > config.max_xml_entity_expansion_bytes
            || (max_chain_depth >= 3
                && report.entity_stats.estimated_expanded_bytes
                    > (bytes.len() as u64).saturating_mul(20))
        {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-XML-001",
                    RiskSeverity::Critical,
                    FindingCategory::XmlInjection,
                    "XML Billion-Laughs / quadratic entity expansion bomb detected",
                    format!(
                        "XML '{source_name}' expands {} entities (max chain depth {}) to ~{} bytes (limit {} bytes).",
                        entities.len(),
                        max_chain_depth,
                        report.entity_stats.estimated_expanded_bytes,
                        config.max_xml_entity_expansion_bytes
                    ),
                )
                .with_offset(dt_idx)
                .with_stream(source_name.to_string())
                .with_recommendation(
                    "Disable XML entity expansion and reject DOCTYPE internal subsets.",
                )
                .with_tag("billion-laughs"),
            );
        }
    }

    // 2. XInclude injection
    if lower.contains("xi:include")
        || lower.contains("xinclude")
        || lower.contains("http://www.w3.org/2001/xinclude")
    {
        report.has_xinclude = true;
        let off = lower
            .find("xi:include")
            .or_else(|| lower.find("xinclude"))
            .unwrap_or(0);
        report.findings.push(
            ForensicFinding::new(
                "FOR-XML-004",
                RiskSeverity::High,
                FindingCategory::XmlInjection,
                "XInclude directive detected in XML",
                format!(
                    "XML '{source_name}' contains an XInclude reference capable of local file or SSRF inclusion."
                ),
            )
            .with_offset(off)
            .with_stream(source_name.to_string())
            .with_recommendation("Never process XInclude directives on untrusted documents.")
            .with_tag("xinclude"),
        );
    }

    // 3. XSLT / xml-stylesheet injection
    if lower.contains("<?xml-stylesheet")
        || lower.contains("<xsl:stylesheet")
        || lower.contains("msxsl:script")
    {
        report.has_xslt_or_stylesheet = true;
        let off = lower
            .find("<?xml-stylesheet")
            .or_else(|| lower.find("<xsl:stylesheet"))
            .or_else(|| lower.find("msxsl:script"))
            .unwrap_or(0);
        report.findings.push(
            ForensicFinding::new(
                "FOR-XML-005",
                RiskSeverity::High,
                FindingCategory::XmlInjection,
                "XML stylesheet / XSLT active directive detected",
                format!("XML '{source_name}' embeds `xml-stylesheet` or XSLT script constructs."),
            )
            .with_offset(off)
            .with_stream(source_name.to_string())
            .with_recommendation(
                "Strip stylesheet processing instructions and disallow XSLT evaluation.",
            )
            .with_tag("xslt"),
        );
    }

    // 4. External schemaLocation / suspicious URI schemes
    if lower.contains("schemalocation=") || lower.contains("nonamespaceschemalocation=") {
        report.has_external_schema_location = true;
        if lower.contains("http://") || lower.contains("https://") || lower.contains("file://") {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-XML-008",
                    RiskSeverity::Medium,
                    FindingCategory::XmlInjection,
                    "External XML schemaLocation URI detected",
                    format!(
                        "XML '{source_name}' references an external schemaLocation that may leak network callbacks."
                    ),
                )
                .with_stream(source_name.to_string())
                .with_recommendation("Disable network schema fetching during XML parsing."),
            );
        }
    }

    for scheme in [
        "file://",
        "php://",
        "expect://",
        "gopher://",
        "jar:",
        "ms-msdt:",
        "search-ms:",
    ] {
        if let Some(pos) = lower.find(scheme) {
            let end = text[pos..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>')
                .map(|rel| pos + rel)
                .unwrap_or_else(|| (pos + 64).min(text.len()));
            report.suspicious_uris.push(text[pos..end].to_string());
        }
    }

    // 5. Streaming tag nesting depth & attribute flood check
    let (max_depth, max_attrs) = measure_xml_nesting_and_attrs(bytes);
    report.max_element_depth = max_depth;
    report.max_attributes_on_element = max_attrs;

    if max_depth > config.max_xml_depth {
        report.findings.push(
            ForensicFinding::new(
                "FOR-XML-006",
                RiskSeverity::High,
                FindingCategory::XmlInjection,
                "Deep XML element nesting DoS detected",
                format!(
                    "XML '{source_name}' reaches element nesting depth {max_depth} (limit {}).",
                    config.max_xml_depth
                ),
            )
            .with_stream(source_name.to_string())
            .with_recommendation(
                "Enforce strict maximum XML tree depth to prevent stack exhaustion.",
            ),
        );
    }
    if max_attrs > 512 {
        report.findings.push(
            ForensicFinding::new(
                "FOR-XML-009",
                RiskSeverity::Medium,
                FindingCategory::XmlInjection,
                "XML element attribute flooding detected",
                format!("XML '{source_name}' has an element with {max_attrs} attributes (> 512)."),
            )
            .with_stream(source_name.to_string())
            .with_recommendation("Bound attribute counts per XML element."),
        );
    }

    report
}

/// Extract the full `<!DOCTYPE ...>` span respecting nested `[ ... ]` internal subset brackets.
fn extract_doctype_region(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut bracket_depth = 0usize;
    let mut in_quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => in_quote = Some(b),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'>' if bracket_depth == 0 => return &s[..=i],
                _ => {}
            }
        }
        i += 1;
    }
    s
}

/// Parse all `<!ENTITY ...>` declarations inside a DOCTYPE slice.
fn parse_xml_entity_declarations(doctype: &str) -> BTreeMap<String, ParsedEntityDef> {
    let mut map = BTreeMap::new();
    let lower = doctype.to_ascii_lowercase();
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find("<!entity") {
        let start = cursor + rel;
        let rest = &doctype[start + 8..];
        let Some(end_rel) = find_tag_close_outside_quotes(rest) else {
            break;
        };
        let body = rest[..end_rel].trim();
        cursor = start + 8 + end_rel + 1;

        let mut is_parameter = false;
        let after_pct = if let Some(stripped) = body.strip_prefix('%') {
            is_parameter = true;
            stripped.trim_start()
        } else {
            body
        };

        // Read entity name token
        let name_end = after_pct
            .find(|c: char| c.is_whitespace())
            .unwrap_or(after_pct.len());
        let name = after_pct[..name_end].trim();
        if name.is_empty() {
            continue;
        }
        let val_part = after_pct[name_end..].trim();
        let val_lower = val_part.to_ascii_lowercase();

        let is_external = val_lower.starts_with("system") || val_lower.starts_with("public");
        if is_external {
            let uri = extract_first_quoted(val_part);
            map.insert(
                name.to_string(),
                ParsedEntityDef {
                    literal_len: 0,
                    refs: Vec::new(),
                    is_external: true,
                    is_parameter,
                    external_uri: uri,
                },
            );
        } else if let Some(value) = extract_first_quoted(val_part) {
            let mut refs = Vec::new();
            let mut literal_len = value.len() as u64;
            let mut vpos = 0usize;
            let vbytes = value.as_bytes();
            while vpos < vbytes.len() {
                if (vbytes[vpos] == b'&' || vbytes[vpos] == b'%')
                    && let Some(semi_rel) = value[vpos + 1..].find(';')
                {
                    let ref_name = &value[vpos + 1..vpos + 1 + semi_rel];
                    if !ref_name.is_empty()
                        && !ref_name.starts_with('#')
                        && !matches!(ref_name, "amp" | "lt" | "gt" | "quot" | "apos")
                    {
                        refs.push(ref_name.to_string());
                        literal_len = literal_len.saturating_sub((semi_rel + 2) as u64);
                    }
                    vpos += semi_rel + 2;
                    continue;
                }
                vpos += 1;
            }
            map.insert(
                name.to_string(),
                ParsedEntityDef {
                    literal_len,
                    refs,
                    is_external: false,
                    is_parameter,
                    external_uri: None,
                },
            );
        }
    }

    map
}

fn find_tag_close_outside_quotes(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, &b) in s.as_bytes().iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

fn extract_first_quoted(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'"' || b == b'\'' {
            for (j, &c) in bytes[i + 1..].iter().enumerate() {
                if c == b {
                    return Some(s[i + 1..i + 1 + j].to_string());
                }
            }
            return None;
        }
    }
    None
}

/// Memoized DFS solving recursive XML entity expansion size and chain depth.
fn compute_entity_expansion(
    name: &str,
    entities: &BTreeMap<String, ParsedEntityDef>,
    memo: &mut HashMap<String, (u64, usize)>,
    visiting: &mut HashSet<String>,
) -> (u64, usize, bool) {
    if let Some(&(size, depth)) = memo.get(name) {
        return (size, depth, false);
    }
    if !visiting.insert(name.to_string()) {
        return (u64::MAX, 64, true);
    }
    let Some(def) = entities.get(name) else {
        visiting.remove(name);
        return (0, 0, false);
    };

    let mut total_size = def.literal_len;
    let mut max_child_depth = 0usize;
    let mut any_cycle = false;

    for r in &def.refs {
        let (child_sz, child_depth, cyc) = compute_entity_expansion(r, entities, memo, visiting);
        if cyc {
            any_cycle = true;
        }
        total_size = total_size.saturating_add(child_sz);
        if child_depth + 1 > max_child_depth {
            max_child_depth = child_depth + 1;
        }
    }

    visiting.remove(name);
    memo.insert(name.to_string(), (total_size, max_child_depth));
    (total_size, max_child_depth, any_cycle)
}

/// Streaming single-pass XML element depth and max-attributes-per-element counter.
fn measure_xml_nesting_and_attrs(bytes: &[u8]) -> (usize, usize) {
    let mut depth = 0usize;
    let mut max_depth = 0usize;
    let mut max_attrs = 0usize;
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            if let Some(rel) = find_subslice(&bytes[i + 4..], b"-->") {
                i += 4 + rel + 3;
                continue;
            }
            break;
        }
        if bytes[i..].starts_with(b"<![CDATA[") {
            if let Some(rel) = find_subslice(&bytes[i + 9..], b"]]>") {
                i += 9 + rel + 3;
                continue;
            }
            break;
        }
        if bytes[i..].starts_with(b"<?") {
            if let Some(rel) = find_subslice(&bytes[i + 2..], b"?>") {
                i += 2 + rel + 2;
                continue;
            }
            break;
        }
        if bytes[i..].starts_with(b"<!") {
            // DOCTYPE or declaration
            i += 2;
            continue;
        }

        let is_close = i + 1 < len && bytes[i + 1] == b'/';
        let mut j = i + 1;
        let mut quote: Option<u8> = None;
        let mut eq_count = 0usize;
        while j < len {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else {
                match b {
                    b'"' | b'\'' => quote = Some(b),
                    b'=' => eq_count += 1,
                    b'>' => break,
                    _ => {}
                }
            }
            j += 1;
        }
        if j >= len {
            break;
        }
        let self_closing = j > i + 1 && bytes[j - 1] == b'/';
        if is_close {
            depth = depth.saturating_sub(1);
        } else {
            if eq_count > max_attrs {
                max_attrs = eq_count;
            }
            if !self_closing {
                depth += 1;
                if depth > max_depth {
                    max_depth = depth;
                }
            } else if depth + 1 > max_depth {
                max_depth = depth + 1;
            }
        }
        i = j + 1;
    }

    (max_depth, max_attrs)
}

// ============================================================================
// 4. Embedded Exploit & Active Content Scanner
// ============================================================================

/// Scan a raw stream or payload for EPS/PostScript, SWF, JS/VBS/ActiveX, DDE,
/// OLE Equation Editor CVE-2017-11882 overflow, `Ole10Native` droppers, and shellcode.
pub fn scan_embedded_exploits(data: &[u8], stream_name: &str) -> Vec<ExploitSignatureHit> {
    let mut hits = Vec::new();
    if data.is_empty() {
        return hits;
    }

    // 4a. EPS / PostScript exploit patterns
    if let Some(ps_off) = find_subslice(data, b"%!PS-Adobe")
        .or_else(|| find_subslice(data, b"%!PS"))
        .or_else(|| {
            // Binary DOS EPS header: C5 D0 D3 C6
            find_subslice(data, &[0xC5, 0xD0, 0xD3, 0xC6])
        })
    {
        let dangerous_ops: &[&[u8]] = &[
            b"currentfile",
            b"eexec",
            b"deletefile",
            b"renamefile",
            b"putinterval",
            b"%pipe%",
            b"getenv",
            b"cvx exec",
        ];
        let mut matched_ops = Vec::new();
        for op in dangerous_ops {
            if find_subslice_ascii_ci(&data[ps_off..], op).is_some() {
                matched_ops.push(String::from_utf8_lossy(op).into_owned());
            }
        }
        let (sev, detail) = if !matched_ops.is_empty() {
            (
                RiskSeverity::Critical,
                format!(
                    "Embedded EPS/PostScript contains dangerous Ghostscript/interpreter operator(s): {}",
                    matched_ops.join(", ")
                ),
            )
        } else {
            (
                RiskSeverity::Medium,
                "Embedded EPS/PostScript payload detected (common HWP parser attack surface)."
                    .to_string(),
            )
        };
        hits.push(ExploitSignatureHit {
            kind: ExploitKind::EpsPostScript,
            severity: sev,
            stream_name: stream_name.to_string(),
            offset: ps_off,
            matched_pattern: if matched_ops.is_empty() {
                "%!PS".to_string()
            } else {
                matched_ops.join("+")
            },
            detail,
            evidence_hex: super::format_hex_preview(&data[ps_off..], 24),
        });
    }

    // 4b. SWF / Flash header (`FWS`, `CWS`, `ZWS` with plausible version 1..=50 and valid size)
    for magic in [b"FWS", b"CWS", b"ZWS"] {
        if let Some(off) = find_subslice(data, magic)
            && off + 8 <= data.len()
        {
            let ver = data[off + 3];
            let swf_len =
                u32::from_le_bytes([data[off + 4], data[off + 5], data[off + 6], data[off + 7]]);
            if (1..=50).contains(&ver) && (16..=64 * 1024 * 1024).contains(&swf_len) {
                hits.push(ExploitSignatureHit {
                    kind: ExploitKind::SwfFlash,
                    severity: RiskSeverity::High,
                    stream_name: stream_name.to_string(),
                    offset: off,
                    matched_pattern: String::from_utf8_lossy(magic).into_owned(),
                    detail: format!(
                        "Embedded Adobe Flash SWF (v{ver}, declared {swf_len} bytes) detected."
                    ),
                    evidence_hex: super::format_hex_preview(&data[off..], 16),
                });
            }
        }
    }

    // 4c. JavaScript / JScript / VBScript / ActiveX / PowerShell execution patterns
    let js_patterns: &[(&[u8], ExploitKind, RiskSeverity, &str)] = &[
        (
            b"wscript.shell",
            ExploitKind::VbScriptOrActiveX,
            RiskSeverity::Critical,
            "WScript.Shell command execution object",
        ),
        (
            b"activexobject",
            ExploitKind::VbScriptOrActiveX,
            RiskSeverity::High,
            "ActiveXObject instantiation inside document script",
        ),
        (
            b"shell.application",
            ExploitKind::VbScriptOrActiveX,
            RiskSeverity::Critical,
            "Shell.Application execution object",
        ),
        (
            b"adodb.stream",
            ExploitKind::VbScriptOrActiveX,
            RiskSeverity::High,
            "ADODB.Stream binary dropper construct",
        ),
        (
            b"msxml2.xmlhttp",
            ExploitKind::VbScriptOrActiveX,
            RiskSeverity::High,
            "MSXML2.XMLHTTP remote payload downloader",
        ),
        (
            b"powershell",
            ExploitKind::DdeCommandInjection,
            RiskSeverity::High,
            "PowerShell execution string detected",
        ),
        (
            b"cmd.exe",
            ExploitKind::DdeCommandInjection,
            RiskSeverity::High,
            "Windows cmd.exe shell invocation string detected",
        ),
        (
            b"mshta",
            ExploitKind::DdeCommandInjection,
            RiskSeverity::Critical,
            "mshta.exe LOLBin script execution reference",
        ),
        (
            b"certutil",
            ExploitKind::DdeCommandInjection,
            RiskSeverity::High,
            "certutil.exe LOLBin download/decode reference",
        ),
        (
            b"eval(",
            ExploitKind::JavaScriptOrJScript,
            RiskSeverity::Medium,
            "Dynamic JavaScript eval() invocation",
        ),
        (
            b"fromcharcode",
            ExploitKind::JavaScriptOrJScript,
            RiskSeverity::Medium,
            "Obfuscated String.fromCharCode payload builder",
        ),
    ];

    // Also scan UTF-16LE decoded view if stream looks UTF-16LE (common in HWP5 PARA_TEXT / Scripts)
    let utf16_ascii = extract_ascii_from_utf16le(data);
    for &(needle, kind, severity, desc) in js_patterns {
        if let Some(off) = find_subslice_ascii_ci(data, needle) {
            hits.push(ExploitSignatureHit {
                kind,
                severity,
                stream_name: stream_name.to_string(),
                offset: off,
                matched_pattern: String::from_utf8_lossy(needle).into_owned(),
                detail: desc.to_string(),
                evidence_hex: super::format_hex_preview(&data[off..], 24),
            });
        } else if !utf16_ascii.is_empty()
            && let Some(off) = find_subslice_ascii_ci(&utf16_ascii, needle)
        {
            hits.push(ExploitSignatureHit {
                kind,
                severity,
                stream_name: stream_name.to_string(),
                offset: off.saturating_mul(2),
                matched_pattern: format!("utf16le:{}", String::from_utf8_lossy(needle)),
                detail: format!("{desc} (UTF-16LE encoded)"),
                evidence_hex: super::format_hex_preview(
                    &data[(off.saturating_mul(2)).min(data.len())..],
                    24,
                ),
            });
        }
    }

    // 4d. DDE / DDEAUTO field command injection
    for dde_pat in [b"ddeauto" as &[u8], b"dde \""] {
        if let Some(off) = find_subslice_ascii_ci(data, dde_pat) {
            hits.push(ExploitSignatureHit {
                kind: ExploitKind::DdeCommandInjection,
                severity: RiskSeverity::Critical,
                stream_name: stream_name.to_string(),
                offset: off,
                matched_pattern: String::from_utf8_lossy(dde_pat).into_owned(),
                detail: "DDE / DDEAUTO dynamic command execution field detected.".to_string(),
                evidence_hex: super::format_hex_preview(&data[off..], 24),
            });
        }
    }

    // 4e. OLE Equation Editor (`Equation.3` / `Equation Native` CVE-2017-11882 & CVE-2018-0802)
    const EQN3_CLSID: [u8; 16] = [
        0x02, 0xCE, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x46,
    ];
    let has_eq_marker = find_subslice(data, &EQN3_CLSID).is_some()
        || find_subslice_ascii_ci(data, b"equation native").is_some()
        || find_subslice_ascii_ci(data, b"equation.3").is_some()
        || stream_name.to_ascii_lowercase().contains("equation native");

    if has_eq_marker {
        // Check for MTEF v3 header (`0x1C 0x00` 28-byte EQNOLEFILEHDR followed by MTEF v3 `0x03`)
        // and CVE-2017-11882 FONT_DEF (`0x08`) record with font name >= 40 bytes without NUL!
        let overflow_off = detect_equation_native_font_overflow(data);
        if let Some(ov_off) = overflow_off {
            hits.push(ExploitSignatureHit {
                kind: ExploitKind::OleEquationOverflow,
                severity: RiskSeverity::Critical,
                stream_name: stream_name.to_string(),
                offset: ov_off,
                matched_pattern: "EquationNative:MTEF-FONT-OVERFLOW".to_string(),
                detail: "OLE Equation Editor 3.0 MTEF FONT_DEF exceeds 40-byte stack buffer (CVE-2017-11882 / CVE-2018-0802 signature).".to_string(),
                evidence_hex: super::format_hex_preview(&data[ov_off..], 32),
            });
        } else {
            let eq_off = find_subslice(data, &EQN3_CLSID)
                .or_else(|| find_subslice_ascii_ci(data, b"equation native"))
                .unwrap_or(0);
            hits.push(ExploitSignatureHit {
                kind: ExploitKind::OleEquationOverflow,
                severity: RiskSeverity::High,
                stream_name: stream_name.to_string(),
                offset: eq_off,
                matched_pattern: "Equation.3".to_string(),
                detail: "Legacy OLE Equation Editor 3.0 object detected (high-risk legacy ActiveX/OLE surface).".to_string(),
                evidence_hex: super::format_hex_preview(&data[eq_off..], 24),
            });
        }
    }

    // 4f. Ole10Native embedded executable dropper
    if find_subslice_ascii_ci(data, b"ole10native").is_some()
        || stream_name.to_ascii_lowercase().contains("ole10native")
    {
        let exec_exts: &[&[u8]] = &[
            b".exe", b".bat", b".cmd", b".vbs", b".ps1", b".hta", b".scr", b".js",
        ];
        for ext in exec_exts {
            if let Some(off) = find_subslice_ascii_ci(data, ext) {
                hits.push(ExploitSignatureHit {
                    kind: ExploitKind::OleEmbeddedExecutable,
                    severity: RiskSeverity::Critical,
                    stream_name: stream_name.to_string(),
                    offset: off,
                    matched_pattern: format!("Ole10Native:{}", String::from_utf8_lossy(ext)),
                    detail: format!(
                        "Embedded OLE Package/Ole10Native stream contains executable filename extension '{}'.",
                        String::from_utf8_lossy(ext)
                    ),
                    evidence_hex: super::format_hex_preview(&data[off..], 24),
                });
                break;
            }
        }
    }

    // 4g. Shellcode & Heap-Spray heuristics
    if let Some(nop_off) = find_repeated_byte_run(data, 0x90, 24) {
        hits.push(ExploitSignatureHit {
            kind: ExploitKind::ShellcodeOrHeapSpray,
            severity: RiskSeverity::High,
            stream_name: stream_name.to_string(),
            offset: nop_off,
            matched_pattern: "x86-NOP-sled(>=24)".to_string(),
            detail: "Sustained x86 NOP sled (0x90 x 24+) detected in document stream.".to_string(),
            evidence_hex: super::format_hex_preview(&data[nop_off..], 24),
        });
    }
    for spray in [
        [0x0C, 0x0C, 0x0C, 0x0C],
        [0x0D, 0x0D, 0x0D, 0x0D],
        [0x0A, 0x0A, 0x0A, 0x0A],
    ] {
        let mut repeated = [0u8; 32];
        for chunk in repeated.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&spray);
        }
        if let Some(off) = find_subslice(data, &repeated) {
            hits.push(ExploitSignatureHit {
                kind: ExploitKind::ShellcodeOrHeapSpray,
                severity: RiskSeverity::High,
                stream_name: stream_name.to_string(),
                offset: off,
                matched_pattern: format!(
                    "heap-spray:{:02X}{:02X}{:02X}{:02X}",
                    spray[0], spray[1], spray[2], spray[3]
                ),
                detail: "Repeated classic heap-spray pointer pattern detected.".to_string(),
                evidence_hex: super::format_hex_preview(&data[off..], 24),
            });
            break;
        }
    }
    // x86 PEB walk (`mov eax, fs:[0x30]` = `64 A1 30 00 00 00`) or x64 PEB walk (`65 48 8B 04 25 60 00 00 00`)
    for (pat, label) in [
        (
            &[0x64u8, 0xA1, 0x30, 0x00, 0x00, 0x00][..],
            "x86-PEB-walk(fs:[0x30])",
        ),
        (
            &[0x65u8, 0x48, 0x8B, 0x04, 0x25, 0x60, 0x00, 0x00, 0x00][..],
            "x64-PEB-walk(gs:[0x60])",
        ),
    ] {
        if let Some(off) = find_subslice(data, pat) {
            hits.push(ExploitSignatureHit {
                kind: ExploitKind::ShellcodeOrHeapSpray,
                severity: RiskSeverity::Critical,
                stream_name: stream_name.to_string(),
                offset: off,
                matched_pattern: label.to_string(),
                detail: format!(
                    "Position-independent shellcode opcode sequence ({label}) detected."
                ),
                evidence_hex: super::format_hex_preview(&data[off..], 16),
            });
        }
    }

    hits
}

/// Detect MTEF v3 `FONT_DEF` (`0x08`) record with >= 40 non-NUL bytes (CVE-2017-11882).
fn detect_equation_native_font_overflow(data: &[u8]) -> Option<usize> {
    // Search for EQNOLEFILEHDR (`0x1C 0x00`) followed 28 bytes later by MTEF v3 (`0x03`)
    let mut pos = 0usize;
    while pos + 36 < data.len() {
        if data[pos] == 0x1C && data[pos + 1] == 0x00 && data[pos + 28] == 0x03 {
            // Scan MTEF records after the 5-byte MTEF header (pos + 33)
            let scan_start = pos + 33;
            let scan_end = (pos + 2048).min(data.len());
            let mut cur = scan_start;
            while cur + 44 < scan_end {
                if data[cur] == 0x08 {
                    // FONT_DEF: tag(1)=0x08, typeface(1), style(1), null-terminated font name
                    let name_start = cur + 3;
                    let mut run = 0usize;
                    while name_start + run < scan_end && data[name_start + run] != 0 {
                        run += 1;
                    }
                    if run >= 40 {
                        return Some(cur);
                    }
                }
                cur += 1;
            }
        }
        pos += 1;
    }
    None
}

fn find_repeated_byte_run(data: &[u8], byte: u8, min_run: usize) -> Option<usize> {
    let mut run = 0usize;
    for (i, &b) in data.iter().enumerate() {
        if b == byte {
            run += 1;
            if run >= min_run {
                return Some(i + 1 - run);
            }
        } else {
            run = 0;
        }
    }
    None
}

/// Extract ASCII-range characters from UTF-16LE pairs to catch UTF-16LE obfuscated scripts.
fn extract_ascii_from_utf16le(data: &[u8]) -> Vec<u8> {
    if data.len() < 8 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(data.len() / 2);
    let mut ascii_pair_count = 0usize;
    for pair in data.as_chunks::<2>().0 {
        if pair[1] == 0 && (0x20..=0x7E).contains(&pair[0]) {
            out.push(pair[0]);
            ascii_pair_count += 1;
        } else {
            out.push(b' ');
        }
    }
    if ascii_pair_count < 6 {
        return Vec::new();
    }
    out
}

fn exploit_hit_to_finding(hit: &ExploitSignatureHit) -> ForensicFinding {
    ForensicFinding::new(
        format!("FOR-EXP-{}", hit.kind.as_str().to_ascii_uppercase()),
        hit.severity,
        FindingCategory::EmbeddedExploit,
        format!("Embedded exploit / active content ({})", hit.matched_pattern),
        hit.detail.clone(),
    )
    .with_offset(hit.offset)
    .with_stream(hit.stream_name.clone())
    .with_recommendation(
        "Strip active scripts, EPS/SWF payloads, DDE fields, and legacy OLE Equation objects before rendering.",
    )
    .with_tag(hit.kind.as_str())
}

// ============================================================================
// 5. PDF Security & FlateDecode Bomb Scanner
// ============================================================================

/// Inspect a PDF container for active actions, embedded exploits, and `/FlateDecode` bombs.
pub fn scan_pdf_security(
    data: &[u8],
    config: &ForensicsConfig,
) -> (PdfSecurityReport, Vec<ForensicFinding>) {
    let mut report = PdfSecurityReport::default();
    let mut findings = Vec::new();

    let probe_len = data.len().min(1024);
    if let Some(off) = find_subslice(&data[..probe_len], PDF_MAGIC) {
        report.pdf_header_offset = Some(off);
        let ver_end = (off + 8).min(data.len());
        report.version_tag = Some(String::from_utf8_lossy(&data[off..ver_end]).into_owned());
    }

    let keywords: &[(&[u8], RiskSeverity, &str)] = &[
        (
            b"/JavaScript",
            RiskSeverity::High,
            "PDF JavaScript dictionary",
        ),
        (b"/JS", RiskSeverity::High, "PDF inline JavaScript action"),
        (
            b"/OpenAction",
            RiskSeverity::Medium,
            "PDF automatic OpenAction trigger",
        ),
        (
            b"/AA",
            RiskSeverity::Medium,
            "PDF Additional Actions (/AA) trigger",
        ),
        (
            b"/Launch",
            RiskSeverity::Critical,
            "PDF /Launch external command execution action",
        ),
        (
            b"/EmbeddedFile",
            RiskSeverity::Medium,
            "PDF embedded file attachment",
        ),
        (
            b"/RichMedia",
            RiskSeverity::High,
            "PDF RichMedia / Flash active annotation",
        ),
        (
            b"/JBIG2Decode",
            RiskSeverity::Medium,
            "PDF JBIG2Decode image filter (historical memory corruption surface)",
        ),
        (
            b"/XFA",
            RiskSeverity::Medium,
            "PDF XML Forms Architecture (XFA)",
        ),
        (b"/Encrypt", RiskSeverity::Info, "PDF encryption dictionary"),
    ];

    for &(kw, sev, desc) in keywords {
        if let Some(off) = find_subslice(data, kw) {
            let kw_str = String::from_utf8_lossy(kw).into_owned();
            report.suspicious_keywords.push(kw_str.clone());
            match kw {
                b"/JavaScript" | b"/JS" => report.has_javascript = true,
                b"/OpenAction" => report.has_open_action = true,
                b"/AA" => report.has_additional_actions = true,
                b"/Launch" => report.has_launch_action = true,
                b"/EmbeddedFile" => report.has_embedded_files = true,
                b"/RichMedia" => report.has_rich_media = true,
                b"/JBIG2Decode" => report.has_jbig2 = true,
                b"/XFA" => report.has_xfa = true,
                b"/Encrypt" => report.has_encryption = true,
                _ => {}
            }
            if sev >= RiskSeverity::Medium {
                findings.push(
                    ForensicFinding::new(
                        "FOR-PDF-001",
                        sev,
                        FindingCategory::EmbeddedExploit,
                        format!("Suspicious PDF active keyword {kw_str}"),
                        format!("{desc} detected at offset {off:#x}."),
                    )
                    .with_offset(off)
                    .with_recommendation(
                        "Sanitize active PDF actions (/JS, /Launch, /OpenAction, /RichMedia) before opening.",
                    )
                    .with_tag("pdf-security"),
                );
            }
        }
    }

    // Bounded `/FlateDecode` stream scanning
    let mut pos = 0usize;
    let mut stream_idx = 0usize;
    while pos + 16 < data.len() && stream_idx < 256 {
        let Some(rel) = find_subslice(&data[pos..], b"stream") else {
            break;
        };
        let marker = pos + rel;
        // Verify dictionary preceding `stream` mentions `/FlateDecode`
        let dict_start = marker.saturating_sub(256);
        let is_flate = find_subslice(&data[dict_start..marker], b"/FlateDecode").is_some();
        let mut s_start = marker + 6;
        if s_start < data.len() && data[s_start] == b'\r' {
            s_start += 1;
        }
        if s_start < data.len() && data[s_start] == b'\n' {
            s_start += 1;
        }
        let Some(end_rel) = find_subslice(&data[s_start..], b"endstream") else {
            break;
        };
        let s_end = s_start + end_rel;
        if is_flate && s_end > s_start {
            stream_idx += 1;
            report.flate_streams_checked += 1;
            let raw_stream = &data[s_start..s_end];
            let name = format!("pdf:FlateDecode#{stream_idx}");
            let outcome = bounded_inflate_zlib(raw_stream, &name, config);
            if outcome.is_bomb() {
                report.flate_bombs_detected += 1;
                let st = outcome.stats();
                findings.push(
                    ForensicFinding::new(
                        "FOR-PDF-002",
                        RiskSeverity::Critical,
                        FindingCategory::CompressionBomb,
                        "PDF /FlateDecode decompression bomb detected",
                        format!(
                            "PDF stream #{stream_idx} expanded {} -> {} bytes (peak ratio {:.1}x).",
                            st.compressed_consumed, st.uncompressed_produced, st.peak_ratio
                        ),
                    )
                    .with_offset(s_start)
                    .with_stream(name)
                    .with_recommendation(
                        "Reject PDF containing extreme FlateDecode expansion ratios.",
                    )
                    .with_tag("zlib-bomb"),
                );
            }
        }
        pos = s_end + 9;
    }

    (report, findings)
}

// ============================================================================
// 6. Polyglot & Trailing Appended Payload Detector
// ============================================================================

/// Detect preamble bytes, trailing appended payloads beyond container logical EOF,
/// and secondary executable/archive/script magic signatures (ZIP+PDF, HWP+PE/ELF, etc.).
pub fn detect_polyglot_and_trailers(data: &[u8], config: &ForensicsConfig) -> PolyglotFinding {
    let kind = ParserForensicsEngine::detect_container_kind(data);
    let primary = kind.primary_kind().clone();

    let mut result = PolyglotFinding {
        primary_container: primary.label(),
        logical_start_offset: 0,
        logical_end_offset: data.len(),
        physical_size: data.len(),
        ..PolyglotFinding::default()
    };

    if data.is_empty() {
        return result;
    }

    // Determine exact logical start & end offsets per container format
    match primary {
        DetectedContainerKind::Hwp5Ole2 | DetectedContainerKind::RawOle2 => {
            result.logical_end_offset = compute_cfb_logical_end(data);
        }
        DetectedContainerKind::HwpxZip | DetectedContainerKind::RawZip => {
            if let Some(first_lfh) = find_subslice(data, &ZIP_LFH_MAGIC) {
                result.logical_start_offset = first_lfh;
            }
            if let Some(eocd) = find_zip_eocd_offset(data) {
                let comment_len = usize::from(rd_u16_le(data, eocd + 20).unwrap_or(0));
                result.logical_end_offset = (eocd + 22 + comment_len).min(data.len());
            }
        }
        DetectedContainerKind::PdfDocument => {
            let probe = data.len().min(1024);
            if let Some(pdf_off) = find_subslice(&data[..probe], PDF_MAGIC) {
                result.logical_start_offset = pdf_off;
            }
            if let Some(eof_end) = find_pdf_logical_end(data) {
                result.logical_end_offset = eof_end;
            }
        }
        DetectedContainerKind::HmlXml => {
            if let Some(xml_end) = find_xml_logical_end(data) {
                result.logical_end_offset = xml_end;
            }
        }
        _ => {}
    }

    result.preamble_bytes = result.logical_start_offset;
    result.trailing_bytes = data.len().saturating_sub(result.logical_end_offset);

    // Inspect preamble bytes (offset 0..logical_start_offset)
    if result.preamble_bytes >= config.min_trailing_payload_bytes {
        let preamble = &data[..result.logical_start_offset];
        let sigs = scan_payload_magic_signatures(preamble);
        let non_zero = preamble.iter().filter(|&&b| b != 0).count();
        if !sigs.is_empty() || non_zero >= config.min_trailing_payload_bytes {
            let sev = if sigs.iter().any(|s| is_executable_or_archive_sig(s)) {
                RiskSeverity::Critical
            } else {
                RiskSeverity::High
            };
            for s in &sigs {
                result
                    .detected_polyglot_pairs
                    .push(format!("{s}+{}", primary.label()));
            }
            result.findings.push(
                ForensicFinding::new(
                    "FOR-POLY-001",
                    sev,
                    FindingCategory::PolyglotPayload,
                    "Prepended polyglot preamble before container header",
                    format!(
                        "{} bytes precede logical container start at {:#x}; signatures: {:?}.",
                        result.preamble_bytes, result.logical_start_offset, sigs
                    ),
                )
                .with_span(0, result.preamble_bytes)
                .with_evidence_bytes(preamble)
                .with_recommendation(
                    "Reject files with non-zero preambles before container magic (classic PDF+ZIP / PE+ZIP polyglot).",
                )
                .with_tag("polyglot-preamble"),
            );
            result.payload_regions.push(TrailingPayloadInfo {
                region: "preamble".to_string(),
                offset: 0,
                length: result.preamble_bytes,
                detected_signatures: sigs,
                non_zero_bytes: non_zero,
                preview_hex: super::format_hex_preview(preamble, 24),
            });
        }
    }

    // Inspect trailing bytes (logical_end_offset..data.len())
    if result.trailing_bytes >= config.min_trailing_payload_bytes {
        let trailer = &data[result.logical_end_offset..];
        let sigs = scan_payload_magic_signatures(trailer);
        let non_zero = trailer.iter().filter(|&&b| b != 0).count();
        if !sigs.is_empty() || (non_zero > 0 && (config.strict_mode || non_zero >= 16)) {
            let sev = if sigs.iter().any(|s| is_executable_or_archive_sig(s)) {
                RiskSeverity::Critical
            } else if !sigs.is_empty() {
                RiskSeverity::High
            } else {
                RiskSeverity::Medium
            };
            for s in &sigs {
                result
                    .detected_polyglot_pairs
                    .push(format!("{}+{s}", primary.label()));
            }
            result.findings.push(
                ForensicFinding::new(
                    "FOR-POLY-002",
                    sev,
                    FindingCategory::PolyglotPayload,
                    "Trailing appended payload beyond container logical EOF",
                    format!(
                        "{} byte(s) ({non_zero} non-zero) appended after logical EOF {:#x}; detected signatures: {:?}.",
                        result.trailing_bytes, result.logical_end_offset, sigs
                    ),
                )
                .with_span(result.logical_end_offset, result.trailing_bytes)
                .with_evidence_bytes(trailer)
                .with_recommendation(
                    "Strip or quarantine files containing appended executable/archive/script overlays.",
                )
                .with_tag("trailing-payload"),
            );
            result.payload_regions.push(TrailingPayloadInfo {
                region: "trailer".to_string(),
                offset: result.logical_end_offset,
                length: result.trailing_bytes,
                detected_signatures: sigs,
                non_zero_bytes: non_zero,
                preview_hex: super::format_hex_preview(trailer, 24),
            });
        }
    }

    // Cross-container polyglot check: PDF containing embedded ZIP archive (ZIP+PDF polyglot)
    if primary == DetectedContainerKind::PdfDocument
        && let Some(zip_off) = find_subslice(data, &ZIP_LFH_MAGIC)
        && find_zip_eocd_offset(data).is_some()
    {
        result.detected_polyglot_pairs.push("PDF+ZIP".to_string());
        result.findings.push(
            ForensicFinding::new(
                "FOR-POLY-003",
                RiskSeverity::High,
                FindingCategory::PolyglotPayload,
                "ZIP+PDF polyglot structure detected",
                format!(
                    "PDF document embeds a valid ZIP archive structure starting at offset {zip_off:#x}."
                ),
            )
            .with_offset(zip_off)
            .with_recommendation(
                "Treat ZIP+PDF polyglots as suspicious evasion containers; inspect both layers independently.",
            )
            .with_tag("zip-pdf-polyglot"),
        );
    }

    // Cross-container polyglot check: HWP/OLE2 or ZIP containing embedded PE or ELF anywhere
    if matches!(
        primary,
        DetectedContainerKind::Hwp5Ole2
            | DetectedContainerKind::RawOle2
            | DetectedContainerKind::HwpxZip
            | DetectedContainerKind::RawZip
    ) {
        if let Some(pe_off) = find_pe_header_offset(data)
            && pe_off < result.logical_end_offset
        {
            result
                .detected_polyglot_pairs
                .push(format!("{}+EmbeddedPE", primary.label()));
            result.findings.push(
                ForensicFinding::new(
                    "FOR-POLY-004",
                    RiskSeverity::Critical,
                    FindingCategory::PolyglotPayload,
                    "Embedded Windows PE/MZ executable inside document container",
                    format!("Validated PE/MZ executable header found at offset {pe_off:#x}."),
                )
                .with_offset(pe_off)
                .with_evidence_bytes(&data[pe_off..])
                .with_recommendation(
                    "Quarantine document; embedded native Windows executable detected.",
                )
                .with_tag("embedded-pe"),
            );
        }
        if let Some(elf_off) = find_subslice(data, b"\x7FELF")
            && elf_off < result.logical_end_offset
        {
            result
                .detected_polyglot_pairs
                .push(format!("{}+EmbeddedELF", primary.label()));
            result.findings.push(
                ForensicFinding::new(
                    "FOR-POLY-005",
                    RiskSeverity::Critical,
                    FindingCategory::PolyglotPayload,
                    "Embedded Linux ELF executable inside document container",
                    format!("ELF executable magic `\\x7FELF` found at offset {elf_off:#x}."),
                )
                .with_offset(elf_off)
                .with_evidence_bytes(&data[elf_off..])
                .with_recommendation(
                    "Quarantine document; embedded native Linux ELF executable detected.",
                )
                .with_tag("embedded-elf"),
            );
        }
    }

    result
}

/// Compute logical end offset of an OLE2 / MS-CFB container from its sector size and highest allocated sector.
fn compute_cfb_logical_end(data: &[u8]) -> usize {
    if data.len() < 512 || data[..8] != CFB_MAGIC {
        return data.len();
    }
    let sector_shift = rd_u16_le(data, 30).unwrap_or(9);
    let sector_size = match sector_shift {
        9 => 512usize,
        12 => 4096usize,
        _ => return data.len(),
    };

    // Walk header DIFAT (first 109 FAT sector entries at offset 76..512) to find FAT sectors
    let mut max_allocated_sector: Option<u32> = None;
    let mut fat_sectors = Vec::new();
    for i in 0..109 {
        let Some(sid) = rd_u32_le(data, 76 + i * 4) else {
            break;
        };
        if sid < 0xFFFF_FFFB {
            fat_sectors.push(sid);
            max_allocated_sector = Some(max_allocated_sector.map_or(sid, |m| m.max(sid)));
        }
    }

    // Walk each FAT sector to find the highest non-FREESECT (`0xFFFFFFFF`) sector index
    let entries_per_sector = sector_size / 4;
    for (fat_idx, &fat_sid) in fat_sectors.iter().enumerate() {
        let sector_off = (fat_sid as usize + 1).saturating_mul(sector_size);
        if sector_off + sector_size > data.len() {
            continue;
        }
        for e in 0..entries_per_sector {
            let entry_val = rd_u32_le(data, sector_off + e * 4).unwrap_or(0xFFFF_FFFF);
            if entry_val != 0xFFFF_FFFF {
                let global_sid = (fat_idx * entries_per_sector + e) as u32;
                max_allocated_sector =
                    Some(max_allocated_sector.map_or(global_sid, |m| m.max(global_sid)));
            }
        }
    }

    match max_allocated_sector {
        Some(max_sid) => {
            // Sector 0 starts at offset `sector_size`, so sector `max_sid` ends at `(max_sid + 2) * sector_size`.
            let logical = (max_sid as usize + 2).saturating_mul(sector_size);
            logical.min(data.len())
        }
        None => data.len(),
    }
}

/// Find the logical byte end immediately after the last `%%EOF` marker in a PDF.
fn find_pdf_logical_end(data: &[u8]) -> Option<usize> {
    let needle = b"%%EOF";
    if data.len() < needle.len() {
        return None;
    }
    let mut pos = data.len() - needle.len();
    loop {
        if &data[pos..pos + needle.len()] == needle {
            let mut end = pos + needle.len();
            while end < data.len()
                && (data[end] == b'\r' || data[end] == b'\n' || data[end] == b' ')
            {
                end += 1;
            }
            return Some(end);
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
    }
    None
}

/// Find the logical byte end after the closing root XML tag.
fn find_xml_logical_end(data: &[u8]) -> Option<usize> {
    for closing in [
        b"</HWPML>" as &[u8],
        b"</hwpml>",
        b"</hs:sec>",
        b"</hh:head>",
    ] {
        if let Some(off) = find_subslice(data, closing) {
            let mut end = off + closing.len();
            while end < data.len() && data[end].is_ascii_whitespace() {
                end += 1;
            }
            return Some(end);
        }
    }
    None
}

fn scan_payload_magic_signatures(slice: &[u8]) -> Vec<String> {
    let mut sigs = Vec::new();
    if find_pe_header_offset(slice).is_some() {
        sigs.push("PE/MZ".to_string());
    }
    if find_subslice(slice, b"\x7FELF").is_some() {
        sigs.push("ELF".to_string());
    }
    for macho in [
        [0xFE, 0xED, 0xFA, 0xCE],
        [0xCE, 0xFA, 0xED, 0xFE],
        [0xFE, 0xED, 0xFA, 0xCF],
        [0xCF, 0xFA, 0xED, 0xFE],
    ] {
        if find_subslice(slice, &macho).is_some() {
            sigs.push("Mach-O".to_string());
            break;
        }
    }
    if find_subslice(slice, &ZIP_LFH_MAGIC).is_some() {
        sigs.push("ZIP".to_string());
    }
    if find_subslice(slice, b"Rar!\x1A\x07").is_some() {
        sigs.push("RAR".to_string());
    }
    if find_subslice(slice, b"7z\xBC\xAF\x27\x1C").is_some() {
        sigs.push("7z".to_string());
    }
    if find_subslice(slice, &[0x1F, 0x8B, 0x08]).is_some() {
        sigs.push("GZIP".to_string());
    }
    if find_subslice(slice, PDF_MAGIC).is_some() {
        sigs.push("PDF".to_string());
    }
    if find_subslice(slice, &CFB_MAGIC).is_some() {
        sigs.push("OLE2".to_string());
    }
    if find_subslice_ascii_ci(slice, b"<script").is_some()
        || find_subslice_ascii_ci(slice, b"<!doctype html").is_some()
    {
        sigs.push("HTML/JS".to_string());
    }
    if find_subslice(slice, b"#!/bin/").is_some() || find_subslice(slice, b"#!/usr/bin/").is_some()
    {
        sigs.push("ShellScript".to_string());
    }
    if find_subslice_ascii_ci(slice, b"@echo off").is_some() {
        sigs.push("BatchScript".to_string());
    }
    sigs
}

fn is_executable_or_archive_sig(sig: &str) -> bool {
    matches!(
        sig,
        "PE/MZ"
            | "ELF"
            | "Mach-O"
            | "ShellScript"
            | "BatchScript"
            | "HTML/JS"
            | "ZIP"
            | "RAR"
            | "7z"
    )
}

// ============================================================================
// 7. HWP 5.0 Record-Header Tag/Size Overflow & Structural Attack Auditor
// ============================================================================

/// Strictly audit an uncompressed HWP 5.0 TLV record stream (`DocInfo` or `BodyText/Section*`)
/// for tag/size overflow attacks, integer wraparounds, nesting level explosions, record flooding,
/// and `PARA_TEXT` 16-byte control-char stride overruns.
pub fn audit_hwp5_record_stream(
    bytes: &[u8],
    stream_name: &str,
    config: &ForensicsConfig,
) -> (RecordStreamAudit, Vec<ForensicFinding>) {
    let mut audit = RecordStreamAudit {
        stream_name: stream_name.to_string(),
        stream_bytes: bytes.len(),
        ..RecordStreamAudit::default()
    };
    let mut findings = Vec::new();

    let mut pos = 0usize;
    let mut prev_level: Option<u16> = None;
    let mut last_para_declared_chars: Option<u32> = None;

    while pos < bytes.len() {
        if audit.records_parsed >= config.max_record_count {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::RecordCountFlood,
                severity: RiskSeverity::High,
                record_index: audit.records_parsed,
                offset: pos,
                tag_id: 0,
                level: 0,
                declared_size: 0,
                detail: format!(
                    "HWP5 stream '{stream_name}' exceeded {} records (DoS flood).",
                    config.max_record_count
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
            break;
        }

        if pos + 4 > bytes.len() {
            audit.truncated_tail_bytes = bytes.len() - pos;
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::TruncatedHeader,
                severity: RiskSeverity::Medium,
                record_index: audit.records_parsed,
                offset: pos,
                tag_id: 0,
                level: 0,
                declared_size: 0,
                detail: format!(
                    "Truncated 4-byte HWP5 record header at {pos:#x} ({} trailing bytes).",
                    audit.truncated_tail_bytes
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
            break;
        }

        let rec_off = pos;
        let hdr = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        pos += 4;
        let (tag_id, level, raw_size) = unpack_record_header(hdr);

        let declared_size: u64 = if raw_size == 0xFFF {
            if pos + 4 > bytes.len() {
                audit.truncated_tail_bytes = bytes.len() - rec_off;
                let anom = RecordAnomaly {
                    kind: RecordAnomalyKind::TruncatedExtendedSize,
                    severity: RiskSeverity::High,
                    record_index: audit.records_parsed,
                    offset: rec_off,
                    tag_id,
                    level,
                    declared_size: 0xFFF,
                    detail: format!(
                        "Extended size sentinel 0xFFF at {rec_off:#x} truncated before 4-byte length field."
                    ),
                };
                findings.push(record_anomaly_to_finding(&anom, stream_name));
                audit.anomalies.push(anom);
                break;
            }
            let ext =
                u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
            pos += 4;
            u64::from(ext)
        } else {
            raw_size as u64
        };

        // Check tag validity (valid HWP5 tags start at HWPTAG_BEGIN = 16; documented up to 111)
        if !(16..=127).contains(&tag_id) {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::InvalidTagId,
                severity: RiskSeverity::High,
                record_index: audit.records_parsed,
                offset: rec_off,
                tag_id,
                level,
                declared_size,
                detail: format!(
                    "Out-of-spec HWP5 record tag_id={tag_id} (0x{tag_id:03X}) at {rec_off:#x}."
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
        }

        // Check nesting level explosions and jumps > +1
        if level > audit.max_level_seen {
            audit.max_level_seen = level;
        }
        if level > config.max_record_level {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::ExcessiveNestingDepth,
                severity: RiskSeverity::High,
                record_index: audit.records_parsed,
                offset: rec_off,
                tag_id,
                level,
                declared_size,
                detail: format!(
                    "HWP5 record nesting level {level} exceeds limit {} at {rec_off:#x}.",
                    config.max_record_level
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
        } else if let Some(prev) = prev_level
            && level > prev.saturating_add(1)
        {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::LevelJumpExplosion,
                severity: RiskSeverity::Medium,
                record_index: audit.records_parsed,
                offset: rec_off,
                tag_id,
                level,
                declared_size,
                detail: format!(
                    "Discontinuous record level jump {prev} -> {level} at {rec_off:#x}."
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
        }
        prev_level = Some(level);

        // Check u32/usize wraparound & size overflow attacks
        let remaining = (bytes.len() - pos) as u64;
        if declared_size >= 0xF000_0000 || (pos as u64).checked_add(declared_size).is_none() {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::IntegerWraparound,
                severity: RiskSeverity::Critical,
                record_index: audit.records_parsed,
                offset: rec_off,
                tag_id,
                level,
                declared_size,
                detail: format!(
                    "HWP5 record at {rec_off:#x} (tag={tag_id}) declares wraparound size 0x{declared_size:08X} ({declared_size} bytes)."
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
            break;
        }

        if declared_size > config.max_record_size as u64 {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::SizeLimitOverflow,
                severity: RiskSeverity::Critical,
                record_index: audit.records_parsed,
                offset: rec_off,
                tag_id,
                level,
                declared_size,
                detail: format!(
                    "HWP5 record at {rec_off:#x} (tag={tag_id}) declares {declared_size} bytes exceeding cap {}.",
                    config.max_record_size
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
            break;
        }

        if declared_size > remaining {
            let anom = RecordAnomaly {
                kind: RecordAnomalyKind::SizeExceedsStream,
                severity: RiskSeverity::High,
                record_index: audit.records_parsed,
                offset: rec_off,
                tag_id,
                level,
                declared_size,
                detail: format!(
                    "HWP5 record at {rec_off:#x} (tag={tag_id}) declares {declared_size} bytes but only {remaining} remain in stream."
                ),
            };
            findings.push(record_anomaly_to_finding(&anom, stream_name));
            audit.anomalies.push(anom);
            break;
        }

        let size = declared_size as usize;
        if size > audit.max_record_size_seen {
            audit.max_record_size_seen = size;
        }
        let payload = &bytes[pos..pos + size];
        pos += size;
        audit.records_parsed += 1;

        // Inspect PARA_HEADER vs PARA_TEXT consistency & extended control-char stride bounds
        if tag_id == tags::PARA_HEADER && payload.len() >= 4 {
            let raw_nchars = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
            last_para_declared_chars = Some(raw_nchars & 0x7FFF_FFFF);
        } else if tag_id == tags::PARA_TEXT {
            let actual_units = payload.len() / 2;
            if let Some(expected) = last_para_declared_chars.take()
                && expected > 0
                && (expected as usize).abs_diff(actual_units) > 1
            {
                let anom = RecordAnomaly {
                    kind: RecordAnomalyKind::ParaCharCountMismatch,
                    severity: RiskSeverity::Medium,
                    record_index: audit.records_parsed - 1,
                    offset: rec_off,
                    tag_id,
                    level,
                    declared_size,
                    detail: format!(
                        "PARA_HEADER declared {expected} UTF-16LE units, but PARA_TEXT contains {actual_units} units."
                    ),
                };
                findings.push(record_anomaly_to_finding(&anom, stream_name));
                audit.anomalies.push(anom);
            }

            // Walk UTF-16LE units and verify extended/inline 8-unit controls do not overrun payload
            let mut u_idx = 0usize;
            while u_idx < actual_units {
                let code = u16::from_le_bytes([payload[u_idx * 2], payload[u_idx * 2 + 1]]);
                if is_hwp5_extended_or_inline_ctrl(code) {
                    if u_idx + 8 > actual_units {
                        let anom = RecordAnomaly {
                            kind: RecordAnomalyKind::ParaTextControlOverrun,
                            severity: RiskSeverity::High,
                            record_index: audit.records_parsed - 1,
                            offset: rec_off,
                            tag_id,
                            level,
                            declared_size,
                            detail: format!(
                                "PARA_TEXT 16-byte control code 0x{code:04X} at unit {u_idx} overruns record length ({actual_units} units)."
                            ),
                        };
                        findings.push(record_anomaly_to_finding(&anom, stream_name));
                        audit.anomalies.push(anom);
                        break;
                    }
                    u_idx += 8;
                } else {
                    u_idx += 1;
                }
            }
        }
    }

    (audit, findings)
}

/// Returns true for HWP 5.0 16-byte (8 `u16`) inline/extended control characters in `PARA_TEXT`.
#[inline]
pub(crate) const fn is_hwp5_extended_or_inline_ctrl(code: u16) -> bool {
    matches!(
        code,
        1 | 2
            | 3
            | 4
            | 5
            | 6
            | 7
            | 8
            | 9
            | 11
            | 12
            | 14
            | 15
            | 16
            | 17
            | 18
            | 19
            | 20
            | 21
            | 22
            | 23
    )
}

fn record_anomaly_to_finding(anom: &RecordAnomaly, stream_name: &str) -> ForensicFinding {
    let cat = match anom.kind {
        RecordAnomalyKind::TruncatedHeader | RecordAnomalyKind::TruncatedExtendedSize => {
            FindingCategory::ContainerCorruption
        }
        _ => FindingCategory::RecordHeaderAttack,
    };
    ForensicFinding::new(
        format!("FOR-REC-{:02}", anom.kind as u8 + 1),
        anom.severity,
        cat,
        format!("HWP5 record stream anomaly ({:?})", anom.kind),
        anom.detail.clone(),
    )
    .with_offset(anom.offset)
    .with_stream(stream_name.to_string())
    .with_recommendation(
        "Use strict bounds-checked TLV record parsing and reject streams with size/level overflows.",
    )
    .with_tag("hwp5-tlv")
}

// ============================================================================
// 8. Unified Top-Level Security & Polyglot Pipeline
// ============================================================================

/// Execute the full security & polyglot analysis pipeline appropriate for `data`.
pub fn analyze_security(data: &[u8], config: &ForensicsConfig) -> SecurityAnalysisReport {
    let mut report = SecurityAnalysisReport::default();
    let kind = ParserForensicsEngine::detect_container_kind(data);
    let primary = kind.primary_kind().clone();

    // Always run polyglot & trailing payload detection when enabled
    if config.scan_trailing_payloads {
        let poly = detect_polyglot_and_trailers(data, config);
        report.findings.extend(poly.findings.iter().cloned());
        report.polyglot = poly;
    }

    match primary {
        DetectedContainerKind::Hwp5Ole2 | DetectedContainerKind::RawOle2 => {
            analyze_hwp5_cfb_security(data, config, &mut report);
        }
        DetectedContainerKind::HwpxZip | DetectedContainerKind::RawZip => {
            let (zip_rep, xml_reps, hits, zip_findings) = scan_zip_security(data, config);
            report.compression_bombs.streams_checked += zip_rep.entries.len();
            report.compression_bombs.bombs_detected += zip_rep.bomb_entry_count;
            report.compression_bombs.total_uncompressed_bytes += zip_rep.total_actual_uncompressed;
            for e in &zip_rep.entries {
                if let Some(r) = e.actual_ratio
                    && r > report.compression_bombs.max_observed_ratio
                {
                    report.compression_bombs.max_observed_ratio = r;
                }
            }
            report.zip_security = Some(zip_rep);
            report.xml_reports.extend(xml_reps);
            report.exploit_hits.extend(hits);
            report.findings.extend(zip_findings);
        }
        DetectedContainerKind::HmlXml => {
            let xml_rep = analyze_xml_security(data, "document.hml", config);
            report.findings.extend(xml_rep.findings.iter().cloned());
            report.xml_reports.push(xml_rep);
            let hits = scan_embedded_exploits(data, "document.hml");
            for h in &hits {
                report.findings.push(exploit_hit_to_finding(h));
            }
            report.exploit_hits.extend(hits);
        }
        DetectedContainerKind::PdfDocument => {
            let (pdf_rep, pdf_findings) = scan_pdf_security(data, config);
            report.compression_bombs.streams_checked += pdf_rep.flate_streams_checked;
            report.compression_bombs.bombs_detected += pdf_rep.flate_bombs_detected;
            report.pdf_security = Some(pdf_rep);
            report.findings.extend(pdf_findings);
            let hits = scan_embedded_exploits(data, "document.pdf");
            for h in &hits {
                report.findings.push(exploit_hit_to_finding(h));
            }
            report.exploit_hits.extend(hits);
        }
        _ => {
            let hits = scan_embedded_exploits(data, "raw_input");
            for h in &hits {
                report.findings.push(exploit_hit_to_finding(h));
            }
            report.exploit_hits.extend(hits);
        }
    }

    report
}

/// Inspect an OLE2 / HWP 5.0 container's streams for Zlib/Deflate bombs, record-header attacks,
/// active `Scripts/` streams, and embedded BinData/OLE exploits.
fn analyze_hwp5_cfb_security(
    data: &[u8],
    config: &ForensicsConfig,
    report: &mut SecurityAnalysisReport,
) {
    let cfb_rep = match inspect_cfb(data) {
        Ok(rep) => rep,
        Err(err) => {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-CFB-001",
                    RiskSeverity::Medium,
                    FindingCategory::ContainerCorruption,
                    "OLE2 CFB structure is damaged or truncated",
                    format!("Strict MS-CFB inspection failed: {err}"),
                )
                .with_recommendation(
                    "Run `stream_carver::carve_damaged_document` to salvage compressed sections.",
                ),
            );
            // Still scan raw bytes for embedded exploits
            let hits = scan_embedded_exploits(data, "corrupt_cfb_raw");
            for h in &hits {
                report.findings.push(exploit_hit_to_finding(h));
            }
            report.exploit_hits.extend(hits);
            return;
        }
    };

    // Flag serious CFB chain integrity issues
    let total_chain_issues: usize = cfb_rep.streams.iter().map(|s| s.chain_issues.len()).sum();
    if total_chain_issues > 0 {
        report.findings.push(
            ForensicFinding::new(
                "FOR-CFB-002",
                RiskSeverity::Medium,
                FindingCategory::ContainerCorruption,
                "OLE2 FAT/MiniFAT sector chain integrity anomalies",
                format!(
                    "Detected {} sector chain integrity issue(s) in CFB container.",
                    total_chain_issues
                ),
            )
            .with_recommendation(
                "Inspect container with `binary_pro::inspect_cfb` or carve intact streams.",
            ),
        );
    }

    let is_compressed = extract_cfb_stream(data, "/FileHeader")
        .ok()
        .and_then(|fh| parse_model_file_header(&fh).ok())
        .map(|fh| fh.is_compressed())
        .unwrap_or(true);

    let mut total_uncomp = 0usize;

    for stream in &cfb_rep.streams {
        let path = &stream.path;
        let Ok(raw) = extract_cfb_stream(data, path) else {
            continue;
        };

        let lower_path = path.to_ascii_lowercase();

        // Flag Hancom Scripts storage (DefaultJScript / JScriptVersion)
        if lower_path.contains("/scripts/") {
            report.findings.push(
                ForensicFinding::new(
                    "FOR-HWP-SCRIPT-001",
                    RiskSeverity::High,
                    FindingCategory::EmbeddedExploit,
                    "HWP 5.0 embedded script stream present",
                    format!(
                        "Document contains active script stream '{path}' ({} bytes).",
                        raw.len()
                    ),
                )
                .with_stream(path.clone())
                .with_recommendation(
                    "Remove `/Scripts/` streams before opening untrusted HWP 5.0 files.",
                )
                .with_tag("hwp-script"),
            );
        }

        // Decompress & audit compressed HWP5 streams (DocInfo, BodyText/Section*, BinData/*)
        let is_record_stream =
            lower_path == "/docinfo" || lower_path.starts_with("/bodytext/section");
        let is_bin_stream = lower_path.starts_with("/bindata/");

        if is_compressed && (is_record_stream || is_bin_stream) && !raw.is_empty() {
            // HWP5 uses raw deflate (RFC 1951); also test zlib if header matches zlib magic
            let outcome = if is_zlib_header(&raw) {
                bounded_inflate_zlib(&raw, path, config)
            } else {
                bounded_inflate_deflate(&raw, path, config)
            };

            let st = outcome.stats().clone();
            report.compression_bombs.streams_checked += 1;
            report.compression_bombs.total_compressed_bytes += raw.len();
            report.compression_bombs.total_uncompressed_bytes += st.uncompressed_produced;
            if st.peak_ratio > report.compression_bombs.max_observed_ratio {
                report.compression_bombs.max_observed_ratio = st.peak_ratio;
            }
            total_uncomp = total_uncomp.saturating_add(st.uncompressed_produced);

            if outcome.is_bomb() {
                report.compression_bombs.bombs_detected += 1;
                report.findings.push(
                    ForensicFinding::new(
                        "FOR-ZLIB-001",
                        RiskSeverity::Critical,
                        FindingCategory::CompressionBomb,
                        "HWP 5.0 Zlib/Deflate decompression bomb detected",
                        format!(
                            "Stream '{path}' expanded {} -> {} bytes (peak ratio {:.1}x, limit {:.1}x / {} bytes).",
                            st.compressed_consumed,
                            st.uncompressed_produced,
                            st.peak_ratio,
                            config.max_inflate_ratio,
                            config.max_inflate_bytes
                        ),
                    )
                    .with_stream(path.clone())
                    .with_recommendation("Abort stream inflation and quarantine the HWP 5.0 file.")
                    .with_tag("zlib-bomb"),
                );
                report.compression_bombs.stream_stats.push(st);
                continue;
            }
            report.compression_bombs.stream_stats.push(st);

            if let Some(inflated) = outcome.bytes() {
                if is_record_stream {
                    let (rec_audit, rec_findings) =
                        audit_hwp5_record_stream(inflated, path, config);
                    report.record_audits.push(rec_audit);
                    report.findings.extend(rec_findings);
                }
                let hits = scan_embedded_exploits(inflated, path);
                for h in &hits {
                    report.findings.push(exploit_hit_to_finding(h));
                }
                report.exploit_hits.extend(hits);
            }
        } else {
            if is_record_stream {
                let (rec_audit, rec_findings) = audit_hwp5_record_stream(&raw, path, config);
                report.record_audits.push(rec_audit);
                report.findings.extend(rec_findings);
            }
            let hits = scan_embedded_exploits(&raw, path);
            for h in &hits {
                report.findings.push(exploit_hit_to_finding(h));
            }
            report.exploit_hits.extend(hits);
        }
    }

    if total_uncomp > config.max_total_inflate_bytes {
        report.findings.push(
            ForensicFinding::new(
                "FOR-ZLIB-002",
                RiskSeverity::Critical,
                FindingCategory::CompressionBomb,
                "Aggregate HWP 5.0 stream inflation exceeded budget",
                format!(
                    "Total inflated stream size ({total_uncomp} bytes) exceeded budget ({} bytes).",
                    config.max_total_inflate_bytes
                ),
            )
            .with_recommendation("Reject document; cumulative decompression budget exceeded.")
            .with_tag("zlib-bomb"),
        );
    }
}

/// Returns true if `bytes` begins with a valid RFC 1950 zlib 2-byte header.
#[inline]
pub(crate) fn is_zlib_header(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    let cmf = bytes[0];
    let flg = bytes[1];
    let cm = cmf & 0x0F;
    let cinfo = (cmf >> 4) & 0x0F;
    if cm != 8 || cinfo > 7 {
        return false;
    }
    let check = (u16::from(cmf) << 8) | u16::from(flg);
    check.is_multiple_of(31)
}

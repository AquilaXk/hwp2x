//! Full MS-CFB (`[MS-CFB]` / OLE2) Sector / FAT / MiniFAT / DIFAT Forensic Inspector.
//!
//! Parses raw Compound File Binary (v3 & v4) containers directly without external parsers:
//! - Header validation (magic, version, sector shift, mini-sector shift, CLSID, counts)
//! - DIFAT chain & duplicate/cycle/bounds checks
//! - FAT & MiniFAT table reconstruction and full sector ownership map
//! - Directory tree traversal (with red-black tree cycle guard & unlinked entry detection)
//! - Stream chain integrity checks (cycles, premature `FREESECT`, OOB pointers, cross-linked sectors, size mismatches)
//! - Orphaned allocated sectors & unallocated (`FREESECT`) non-zero residual data detection
//! - Per-stream Shannon entropy (0.0..=8.0 bits/byte) & encrypted/compressed payload classification
//! - Per-stream and container slack space metadata extraction
//!
//! 100% clean-room, safe Rust, WASM-compatible.

use crate::error::{Hwp2xError, Result};
use crate::parser::binary_pro::bit_reader::utf16le_to_utf8_fast;
use crate::parser::binary_pro::ole_props::{filetime_to_iso8601, format_guid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Standard 8-byte OLE2 / MS-CFB header magic signature.
pub const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// Maximum regular sector ID (`0xFFFFFFFA`).
pub const MAX_REG_SECT: u32 = 0xFFFF_FFFA;
/// DIFAT sector marker in FAT (`0xFFFFFFFC`).
pub const DIFSECT: u32 = 0xFFFF_FFFC;
/// FAT sector marker in FAT (`0xFFFFFFFD`).
pub const FATSECT: u32 = 0xFFFF_FFFD;
/// End-of-chain sentinel (`0xFFFFFFFE`).
pub const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
/// Unallocated / free sector sentinel (`0xFFFFFFFF`).
pub const FREESECT: u32 = 0xFFFF_FFFF;
/// Empty directory tree link sentinel (`0xFFFFFFFF`).
pub const NOSTREAM: u32 = 0xFFFF_FFFF;

const MAX_STREAM_READ_BYTES: usize = 64 * 1024 * 1024;
const SLACK_PREVIEW_LIMIT: usize = 128;

#[inline]
fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

/// Compute Shannon entropy in bits per byte (`0.0..=8.0`).
pub fn compute_shannon_entropy(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut freq = [0u64; 256];
    for &b in data {
        freq[usize::from(b)] += 1;
    }
    let len = data.len() as f64;
    let mut entropy = 0.0f64;
    for &count in &freq {
        if count > 0 {
            let p = (count as f64) / len;
            entropy -= p * p.log2();
        }
    }
    entropy.clamp(0.0, 8.0)
}

/// Entropy-based forensic payload classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntropyClassification {
    Empty,
    LowEntropyOrText,
    StructuredBinary,
    CompressedOrHighEntropy,
    EncryptedOrRandom,
}

impl EntropyClassification {
    /// Classify a stream based on its byte length and Shannon entropy (`0.0..=8.0`).
    pub fn classify(len: usize, entropy: f64) -> Self {
        if len == 0 {
            Self::Empty
        } else if entropy >= 7.85 && len >= 64 {
            Self::EncryptedOrRandom
        } else if entropy >= 6.8 && len >= 32 {
            Self::CompressedOrHighEntropy
        } else if entropy >= 4.2 {
            Self::StructuredBinary
        } else {
            Self::LowEntropyOrText
        }
    }
}

/// Directory entry object type per `[MS-CFB]` §2.6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectoryObjectType {
    UnknownOrUnallocated,
    Storage,
    Stream,
    RootStorage,
    Other(u8),
}

impl DirectoryObjectType {
    pub const fn from_raw(v: u8) -> Self {
        match v {
            0 => Self::UnknownOrUnallocated,
            1 => Self::Storage,
            2 => Self::Stream,
            5 => Self::RootStorage,
            other => Self::Other(other),
        }
    }
}

/// Red-black tree color flag in CFB directory entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectoryColor {
    Red,
    Black,
    Invalid(u8),
}

impl DirectoryColor {
    pub const fn from_raw(v: u8) -> Self {
        match v {
            0 => Self::Red,
            1 => Self::Black,
            other => Self::Invalid(other),
        }
    }
}

/// Parsed MS-CFB 512-byte (or v4 4096-byte) header metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfbHeaderInfo {
    pub clsid: String,
    pub minor_version: u16,
    pub major_version: u16,
    pub byte_order: u16,
    pub sector_shift: u16,
    pub sector_size: usize,
    pub header_size: usize,
    pub mini_sector_shift: u16,
    pub mini_sector_size: usize,
    pub num_dir_sectors: u32,
    pub num_fat_sectors: u32,
    pub first_dir_sector: u32,
    pub transaction_signature: u32,
    pub mini_stream_cutoff: u64,
    pub first_minifat_sector: u32,
    pub num_minifat_sectors: u32,
    pub first_difat_sector: u32,
    pub num_difat_sectors: u32,
    pub total_physical_sectors: usize,
    pub header_trailing_nonzero_bytes: usize,
}

/// DIFAT structure analysis summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DifatReport {
    pub header_fat_entries: usize,
    pub difat_chain_sectors: Vec<u32>,
    pub fat_sector_ids: Vec<u32>,
    pub duplicate_fat_sectors: Vec<u32>,
    pub out_of_range_fat_sectors: Vec<u32>,
    pub has_cycle: bool,
    pub declared_vs_actual_fat_mismatch: bool,
}

/// FAT table usage & integrity statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FatReport {
    pub total_entries: usize,
    pub physical_sectors: usize,
    pub fat_marked_sectors: usize,
    pub difat_marked_sectors: usize,
    pub free_marked_sectors: usize,
    pub end_of_chain_entries: usize,
    pub allocated_chain_entries: usize,
    pub orphaned_sector_count: usize,
    pub cross_linked_sector_count: usize,
}

/// MiniFAT table statistics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiniFatReport {
    pub minifat_chain_sectors: Vec<u32>,
    pub total_entries: usize,
    pub mini_stream_size: u64,
    pub mini_stream_sectors: usize,
    pub free_mini_sectors: usize,
    pub orphaned_mini_sectors: Vec<u32>,
    pub has_chain_anomaly: bool,
}

/// Detailed parsed 128-byte MS-CFB directory entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CfbDirectoryEntry {
    pub entry_id: usize,
    pub name: String,
    pub path: Option<String>,
    pub object_type: DirectoryObjectType,
    pub color: DirectoryColor,
    pub left_sibling: u32,
    pub right_sibling: u32,
    pub child_id: u32,
    pub clsid: String,
    pub state_bits: u32,
    pub created_filetime: u64,
    pub created_iso8601: Option<String>,
    pub modified_filetime: u64,
    pub modified_iso8601: Option<String>,
    pub start_sector: u32,
    pub stream_size: u64,
    pub uses_mini_stream: bool,
    pub reachable_from_root: bool,
}

/// Chain integrity issue discovered while walking a FAT or MiniFAT chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChainIntegrityIssue {
    CycleDetected {
        sector_id: u32,
    },
    OutOfRangeSector {
        sector_id: u32,
        limit: usize,
    },
    PrematureFreeSector {
        sector_id: u32,
    },
    UnexpectedSpecialSector {
        sector_id: u32,
        marker: u32,
    },
    TruncatedBeforeDeclaredSize {
        expected_bytes: u64,
        available_bytes: usize,
    },
    ExtraTrailingSectors {
        expected_sectors: usize,
        actual_sectors: usize,
    },
    CrossLinkedSector {
        sector_id: u32,
        other_owner: String,
    },
}

/// Extracted slack space metadata for a single stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamSlackMetadata {
    pub allocated_bytes: usize,
    pub declared_size: u64,
    pub slack_len: usize,
    pub slack_nonzero_bytes: usize,
    pub slack_preview: Vec<u8>,
}

/// Forensic profile of a single CFB stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamForensicInfo {
    pub entry_id: usize,
    pub path: String,
    pub stream_size: u64,
    pub uses_mini_stream: bool,
    pub start_sector: u32,
    pub chain_sector_count: usize,
    pub chain_valid: bool,
    pub chain_issues: Vec<ChainIntegrityIssue>,
    pub shannon_entropy: f64,
    pub entropy_class: EntropyClassification,
    pub detected_magic: String,
    pub slack: StreamSlackMetadata,
}

/// Forensic descriptor for an orphaned allocated sector or non-zero free sector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForensicSectorArtifact {
    pub sector_id: u32,
    pub fat_entry: u32,
    pub nonzero_bytes: usize,
    pub shannon_entropy: f64,
    pub preview: Vec<u8>,
}

/// Container-wide slack space & residual data summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackSpaceSummary {
    pub total_stream_slack_bytes: usize,
    pub total_stream_slack_nonzero_bytes: usize,
    pub header_slack_nonzero_bytes: usize,
    pub file_trailing_unaligned_bytes: usize,
    pub orphaned_sector_bytes: usize,
    pub unallocated_nonzero_sector_count: usize,
    pub unallocated_nonzero_bytes_total: usize,
}

/// Severity of a forensic anomaly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnomalySeverity {
    Info,
    Warning,
    Error,
}

/// Structured forensic anomaly recorded during inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForensicAnomaly {
    pub severity: AnomalySeverity,
    pub code: String,
    pub message: String,
}

/// Complete MS-CFB forensic inspection report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CfbForensicReport {
    pub file_size: usize,
    pub header: CfbHeaderInfo,
    pub difat: DifatReport,
    pub fat: FatReport,
    pub minifat: MiniFatReport,
    pub directory_entries: Vec<CfbDirectoryEntry>,
    pub streams: Vec<StreamForensicInfo>,
    pub orphaned_sectors: Vec<ForensicSectorArtifact>,
    pub unallocated_nonzero_sectors: Vec<ForensicSectorArtifact>,
    pub slack_summary: SlackSpaceSummary,
    pub anomalies: Vec<ForensicAnomaly>,
    pub is_structurally_clean: bool,
}

impl CfbForensicReport {
    /// Look up a stream forensic entry by path (exact or case-insensitive match).
    pub fn stream(&self, path: &str) -> Option<&StreamForensicInfo> {
        let norm = normalize_path(path);
        self.streams
            .iter()
            .find(|s| s.path == norm || s.path.eq_ignore_ascii_case(&norm))
    }

    /// Returns all streams flagged as high-entropy (compressed or encrypted/random).
    pub fn high_entropy_streams(&self) -> Vec<&StreamForensicInfo> {
        self.streams
            .iter()
            .filter(|s| {
                matches!(
                    s.entropy_class,
                    EntropyClassification::CompressedOrHighEntropy
                        | EntropyClassification::EncryptedOrRandom
                )
            })
            .collect()
    }
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn sector_slice(bytes: &[u8], header_size: usize, sector_size: usize, sid: u32) -> Option<&[u8]> {
    let off = header_size.checked_add((sid as usize).checked_mul(sector_size)?)?;
    if off >= bytes.len() {
        return None;
    }
    let end = off.saturating_add(sector_size).min(bytes.len());
    Some(&bytes[off..end])
}

#[derive(Debug, Default)]
struct ChainWalkResult {
    sectors: Vec<u32>,
    data: Vec<u8>,
    issues: Vec<ChainIntegrityIssue>,
}

#[allow(clippy::too_many_arguments)]
fn walk_fat_chain(
    bytes: &[u8],
    header_size: usize,
    sector_size: usize,
    fat: &[u32],
    physical_sectors: usize,
    start_sid: u32,
    declared_size: Option<u64>,
    max_bytes: usize,
) -> ChainWalkResult {
    let mut res = ChainWalkResult::default();
    if start_sid == ENDOFCHAIN || start_sid == NOSTREAM {
        if let Some(sz) = declared_size
            && sz > 0
        {
            res.issues
                .push(ChainIntegrityIssue::TruncatedBeforeDeclaredSize {
                    expected_bytes: sz,
                    available_bytes: 0,
                });
        }
        return res;
    }

    let mut visited = HashSet::new();
    let mut cur = start_sid;
    let max_hops = physical_sectors.max(fat.len()).max(1);

    while cur != ENDOFCHAIN {
        if cur > MAX_REG_SECT {
            match cur {
                FREESECT => res
                    .issues
                    .push(ChainIntegrityIssue::PrematureFreeSector { sector_id: cur }),
                other => res
                    .issues
                    .push(ChainIntegrityIssue::UnexpectedSpecialSector {
                        sector_id: cur,
                        marker: other,
                    }),
            }
            break;
        }
        if (cur as usize) >= physical_sectors {
            res.issues.push(ChainIntegrityIssue::OutOfRangeSector {
                sector_id: cur,
                limit: physical_sectors,
            });
            break;
        }
        if !visited.insert(cur) {
            res.issues
                .push(ChainIntegrityIssue::CycleDetected { sector_id: cur });
            break;
        }
        res.sectors.push(cur);
        if let Some(sec) = sector_slice(bytes, header_size, sector_size, cur)
            && res.data.len() < max_bytes
        {
            let take = sec.len().min(max_bytes - res.data.len());
            res.data.extend_from_slice(&sec[..take]);
        }
        if res.sectors.len() > max_hops {
            res.issues
                .push(ChainIntegrityIssue::CycleDetected { sector_id: cur });
            break;
        }
        let Some(&next) = fat.get(cur as usize) else {
            res.issues.push(ChainIntegrityIssue::OutOfRangeSector {
                sector_id: cur,
                limit: fat.len(),
            });
            break;
        };
        cur = next;
    }

    if let Some(sz) = declared_size {
        if (res.data.len() as u64) < sz && res.data.len() < max_bytes {
            res.issues
                .push(ChainIntegrityIssue::TruncatedBeforeDeclaredSize {
                    expected_bytes: sz,
                    available_bytes: res.data.len(),
                });
        }
        let expected_sectors = if sz == 0 {
            0
        } else {
            (sz as usize).div_ceil(sector_size)
        };
        if res.sectors.len() > expected_sectors && expected_sectors > 0 {
            res.issues.push(ChainIntegrityIssue::ExtraTrailingSectors {
                expected_sectors,
                actual_sectors: res.sectors.len(),
            });
        }
    }

    res
}

fn walk_minifat_chain(
    mini_stream: &[u8],
    mini_sector_size: usize,
    minifat: &[u32],
    start_sid: u32,
    declared_size: u64,
) -> ChainWalkResult {
    let mut res = ChainWalkResult::default();
    let max_mini_sectors = mini_stream.len().div_ceil(mini_sector_size);
    if start_sid == ENDOFCHAIN || start_sid == NOSTREAM {
        if declared_size > 0 {
            res.issues
                .push(ChainIntegrityIssue::TruncatedBeforeDeclaredSize {
                    expected_bytes: declared_size,
                    available_bytes: 0,
                });
        }
        return res;
    }

    let mut visited = HashSet::new();
    let mut cur = start_sid;
    let max_hops = max_mini_sectors.max(minifat.len()).max(1);

    while cur != ENDOFCHAIN {
        if cur > MAX_REG_SECT {
            match cur {
                FREESECT => res
                    .issues
                    .push(ChainIntegrityIssue::PrematureFreeSector { sector_id: cur }),
                other => res
                    .issues
                    .push(ChainIntegrityIssue::UnexpectedSpecialSector {
                        sector_id: cur,
                        marker: other,
                    }),
            }
            break;
        }
        let off = (cur as usize).saturating_mul(mini_sector_size);
        if off >= mini_stream.len() {
            res.issues.push(ChainIntegrityIssue::OutOfRangeSector {
                sector_id: cur,
                limit: max_mini_sectors,
            });
            break;
        }
        if !visited.insert(cur) {
            res.issues
                .push(ChainIntegrityIssue::CycleDetected { sector_id: cur });
            break;
        }
        res.sectors.push(cur);
        let end = off.saturating_add(mini_sector_size).min(mini_stream.len());
        res.data.extend_from_slice(&mini_stream[off..end]);

        if res.sectors.len() > max_hops {
            res.issues
                .push(ChainIntegrityIssue::CycleDetected { sector_id: cur });
            break;
        }
        let Some(&next) = minifat.get(cur as usize) else {
            res.issues.push(ChainIntegrityIssue::OutOfRangeSector {
                sector_id: cur,
                limit: minifat.len(),
            });
            break;
        };
        cur = next;
    }

    if (res.data.len() as u64) < declared_size {
        res.issues
            .push(ChainIntegrityIssue::TruncatedBeforeDeclaredSize {
                expected_bytes: declared_size,
                available_bytes: res.data.len(),
            });
    }
    let expected_sectors = if declared_size == 0 {
        0
    } else {
        (declared_size as usize).div_ceil(mini_sector_size)
    };
    if res.sectors.len() > expected_sectors && expected_sectors > 0 {
        res.issues.push(ChainIntegrityIssue::ExtraTrailingSectors {
            expected_sectors,
            actual_sectors: res.sectors.len(),
        });
    }

    res
}

fn sniff_stream_magic(path: &str, data: &[u8]) -> String {
    if data.is_empty() {
        return "Empty".to_string();
    }
    if data.len() >= 17 && &data[..17] == b"HWP Document File" {
        return "HWP5 FileHeader".to_string();
    }
    if data.len() >= 28
        && data[0] == 0xFE
        && data[1] == 0xFF
        && (data[2] == 0 || data[2] == 1)
        && data[3] == 0
    {
        return "MS-OLEPS PropertySet".to_string();
    }
    if data.len() >= 8 && data[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return "PNG Image".to_string();
    }
    if data.len() >= 3 && data[..3] == [0xFF, 0xD8, 0xFF] {
        return "JPEG Image".to_string();
    }
    if data.len() >= 6 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        return "GIF Image".to_string();
    }
    if data.len() >= 2 && &data[..2] == b"BM" {
        return "BMP Image".to_string();
    }
    if data.len() >= 4 && data[..4] == [0x50, 0x4B, 0x03, 0x04] {
        return "ZIP Archive".to_string();
    }
    if data.len() >= 8 && data[..8] == CFB_MAGIC {
        return "Nested OLE2 CFB".to_string();
    }
    if data.len() >= 2 && data[0] == 0x78 && matches!(data[1], 0x01 | 0x5E | 0x9C | 0xDA) {
        return "zlib Stream".to_string();
    }
    if path.ends_with("PrvText") {
        return "UTF-16LE Preview Text".to_string();
    }
    if data
        .iter()
        .all(|&b| b == 0 || b == b'\t' || b == b'\r' || b == b'\n' || (0x20..=0x7E).contains(&b))
    {
        return "ASCII/Text".to_string();
    }
    "Binary/RawDeflate".to_string()
}

fn collect_slack(allocated: &[u8], declared_size: u64) -> StreamSlackMetadata {
    let alloc_len = allocated.len();
    let decl = (declared_size as usize).min(alloc_len);
    let slack_slice = &allocated[decl..];
    let slack_nonzero_bytes = slack_slice.iter().filter(|&&b| b != 0).count();
    let preview_len = slack_slice.len().min(SLACK_PREVIEW_LIMIT);
    StreamSlackMetadata {
        allocated_bytes: alloc_len,
        declared_size,
        slack_len: slack_slice.len(),
        slack_nonzero_bytes,
        slack_preview: slack_slice[..preview_len].to_vec(),
    }
}

/// Perform full clean-room MS-CFB forensic inspection on raw OLE2 container bytes.
pub fn inspect_cfb(bytes: &[u8]) -> Result<CfbForensicReport> {
    if bytes.len() < 512 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "MS-CFB container too short: {} bytes (minimum 512)",
            bytes.len()
        )));
    }
    if bytes[..8] != CFB_MAGIC {
        return Err(Hwp2xError::InvalidFormat(
            "Invalid MS-CFB header magic signature".to_string(),
        ));
    }

    let mut anomalies: Vec<ForensicAnomaly> = Vec::new();

    let mut clsid_bytes = [0u8; 16];
    clsid_bytes.copy_from_slice(&bytes[8..24]);
    let minor_version = rd_u16(bytes, 24).unwrap_or(0);
    let major_version = rd_u16(bytes, 26).unwrap_or(3);
    let byte_order = rd_u16(bytes, 28).unwrap_or(0xFFFE);
    if byte_order != 0xFFFE {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Warning,
            code: "BAD_BYTE_ORDER".to_string(),
            message: format!("Expected header byte order 0xFFFE, found 0x{byte_order:04X}"),
        });
    }

    let raw_sector_shift = rd_u16(bytes, 30).unwrap_or(9);
    let sector_shift = if (6..=16).contains(&raw_sector_shift) {
        raw_sector_shift
    } else {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Error,
            code: "INVALID_SECTOR_SHIFT".to_string(),
            message: format!("Out-of-range sector shift {raw_sector_shift}; defaulting by version"),
        });
        if major_version == 4 { 12 } else { 9 }
    };
    let sector_size = 1usize << sector_shift;
    let header_size = sector_size.max(512);

    let raw_mini_shift = rd_u16(bytes, 32).unwrap_or(6);
    let mini_sector_shift = if (3..=sector_shift).contains(&raw_mini_shift) {
        raw_mini_shift
    } else {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Warning,
            code: "INVALID_MINI_SECTOR_SHIFT".to_string(),
            message: format!("Out-of-range mini-sector shift {raw_mini_shift}; defaulting to 6"),
        });
        6
    };
    let mini_sector_size = 1usize << mini_sector_shift;

    let num_dir_sectors = rd_u32(bytes, 40).unwrap_or(0);
    let num_fat_sectors = rd_u32(bytes, 44).unwrap_or(0);
    let first_dir_sector = rd_u32(bytes, 48).unwrap_or(ENDOFCHAIN);
    let transaction_signature = rd_u32(bytes, 52).unwrap_or(0);
    let mini_stream_cutoff = u64::from(rd_u32(bytes, 56).unwrap_or(4096));
    let first_minifat_sector = rd_u32(bytes, 60).unwrap_or(ENDOFCHAIN);
    let num_minifat_sectors = rd_u32(bytes, 64).unwrap_or(0);
    let first_difat_sector = rd_u32(bytes, 68).unwrap_or(ENDOFCHAIN);
    let num_difat_sectors = rd_u32(bytes, 72).unwrap_or(0);

    let body_bytes = bytes.len().saturating_sub(header_size);
    let total_physical_sectors = body_bytes.div_ceil(sector_size);
    let file_trailing_unaligned_bytes = if body_bytes == 0 {
        0
    } else {
        body_bytes % sector_size
    };

    let header_trailing_nonzero_bytes = if header_size > 512 && bytes.len() >= header_size {
        bytes[512..header_size].iter().filter(|&&b| b != 0).count()
    } else {
        0
    };
    if header_trailing_nonzero_bytes > 0 {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Info,
            code: "HEADER_TRAILING_SLACK".to_string(),
            message: format!(
                "v4 header slack region (bytes 512..{header_size}) contains {header_trailing_nonzero_bytes} non-zero bytes"
            ),
        });
    }

    let header = CfbHeaderInfo {
        clsid: format_guid(&clsid_bytes),
        minor_version,
        major_version,
        byte_order,
        sector_shift,
        sector_size,
        header_size,
        mini_sector_shift,
        mini_sector_size,
        num_dir_sectors,
        num_fat_sectors,
        first_dir_sector,
        transaction_signature,
        mini_stream_cutoff,
        first_minifat_sector,
        num_minifat_sectors,
        first_difat_sector,
        num_difat_sectors,
        total_physical_sectors,
        header_trailing_nonzero_bytes,
    };

    // 1. Parse DIFAT (109 inline header entries + chained DIFAT sectors)
    let mut fat_sector_ids: Vec<u32> = Vec::new();
    let mut seen_fat: HashSet<u32> = HashSet::new();
    let mut duplicate_fat_sectors: Vec<u32> = Vec::new();
    let mut out_of_range_fat_sectors: Vec<u32> = Vec::new();

    for i in 0..109 {
        let sid = rd_u32(bytes, 76 + i * 4).unwrap_or(FREESECT);
        if sid == FREESECT || sid == ENDOFCHAIN {
            continue;
        }
        if sid > MAX_REG_SECT || (sid as usize) >= total_physical_sectors {
            out_of_range_fat_sectors.push(sid);
        } else if !seen_fat.insert(sid) {
            duplicate_fat_sectors.push(sid);
        } else {
            fat_sector_ids.push(sid);
        }
    }
    let header_fat_entries = fat_sector_ids.len();

    let mut difat_chain_sectors: Vec<u32> = Vec::new();
    let mut visited_difat: HashSet<u32> = HashSet::new();
    let mut difat_has_cycle = false;
    let entries_per_sector = sector_size / 4;
    let mut cur_difat = first_difat_sector;

    while cur_difat <= MAX_REG_SECT {
        if (cur_difat as usize) >= total_physical_sectors {
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "DIFAT_OOB".to_string(),
                message: format!(
                    "DIFAT sector {cur_difat} out of range (total={total_physical_sectors})"
                ),
            });
            break;
        }
        if !visited_difat.insert(cur_difat) {
            difat_has_cycle = true;
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "DIFAT_CYCLE".to_string(),
                message: format!("Cycle detected in DIFAT chain at sector {cur_difat}"),
            });
            break;
        }
        difat_chain_sectors.push(cur_difat);
        let Some(sec) = sector_slice(bytes, header_size, sector_size, cur_difat) else {
            break;
        };
        let usable = entries_per_sector.saturating_sub(1);
        for i in 0..usable {
            let sid = rd_u32(sec, i * 4).unwrap_or(FREESECT);
            if sid == FREESECT || sid == ENDOFCHAIN {
                continue;
            }
            if sid > MAX_REG_SECT || (sid as usize) >= total_physical_sectors {
                out_of_range_fat_sectors.push(sid);
            } else if !seen_fat.insert(sid) {
                duplicate_fat_sectors.push(sid);
            } else {
                fat_sector_ids.push(sid);
            }
        }
        cur_difat = rd_u32(sec, usable * 4).unwrap_or(ENDOFCHAIN);
    }

    let declared_vs_actual_fat_mismatch =
        num_fat_sectors > 0 && (num_fat_sectors as usize) != fat_sector_ids.len();
    if !duplicate_fat_sectors.is_empty() {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Warning,
            code: "DIFAT_DUPLICATE_FAT".to_string(),
            message: format!(
                "DIFAT listed {} duplicate FAT sector ID(s): {:?}",
                duplicate_fat_sectors.len(),
                duplicate_fat_sectors
            ),
        });
    }
    if !out_of_range_fat_sectors.is_empty() {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Error,
            code: "DIFAT_OOB_FAT".to_string(),
            message: format!(
                "DIFAT listed {} out-of-range FAT sector ID(s): {:?}",
                out_of_range_fat_sectors.len(),
                out_of_range_fat_sectors
            ),
        });
    }
    if declared_vs_actual_fat_mismatch {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Warning,
            code: "FAT_COUNT_MISMATCH".to_string(),
            message: format!(
                "Header declares {num_fat_sectors} FAT sectors, DIFAT provides {}",
                fat_sector_ids.len()
            ),
        });
    }

    let difat = DifatReport {
        header_fat_entries,
        difat_chain_sectors: difat_chain_sectors.clone(),
        fat_sector_ids: fat_sector_ids.clone(),
        duplicate_fat_sectors,
        out_of_range_fat_sectors,
        has_cycle: difat_has_cycle,
        declared_vs_actual_fat_mismatch,
    };

    // 2. Build FAT table & sector ownership map
    let mut fat: Vec<u32> = Vec::with_capacity(fat_sector_ids.len() * entries_per_sector);
    for &sid in &fat_sector_ids {
        if let Some(sec) = sector_slice(bytes, header_size, sector_size, sid) {
            for i in 0..entries_per_sector {
                fat.push(rd_u32(sec, i * 4).unwrap_or(FREESECT));
            }
        }
    }

    // Ownership map: physical sector -> owner label (to detect cross-links & orphans).
    let mut sector_owners: HashMap<u32, String> = HashMap::new();
    let mut cross_linked_sectors: HashSet<u32> = HashSet::new();

    for &sid in &fat_sector_ids {
        sector_owners.insert(sid, "FAT".to_string());
    }
    for &sid in &difat_chain_sectors {
        if let Some(prev) = sector_owners.insert(sid, "DIFAT".to_string()) {
            cross_linked_sectors.insert(sid);
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "CROSS_LINKED_SECTOR".to_string(),
                message: format!("Sector {sid} claimed by both {prev} and DIFAT"),
            });
        }
    }

    // 3. Walk Directory stream
    let dir_walk = walk_fat_chain(
        bytes,
        header_size,
        sector_size,
        &fat,
        total_physical_sectors,
        first_dir_sector,
        None,
        MAX_STREAM_READ_BYTES,
    );
    for &sid in &dir_walk.sectors {
        if let Some(prev) = sector_owners.insert(sid, "Directory".to_string()) {
            cross_linked_sectors.insert(sid);
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "CROSS_LINKED_SECTOR".to_string(),
                message: format!("Sector {sid} claimed by both {prev} and Directory"),
            });
        }
    }
    for issue in &dir_walk.issues {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Error,
            code: "DIRECTORY_CHAIN_ISSUE".to_string(),
            message: format!("Directory chain anomaly: {issue:?}"),
        });
    }

    let entry_count = dir_walk.data.len() / 128;
    let mut directory_entries: Vec<CfbDirectoryEntry> = Vec::with_capacity(entry_count);
    for idx in 0..entry_count {
        let e = &dir_walk.data[idx * 128..(idx + 1) * 128];
        let raw_name_len = usize::from(rd_u16(e, 64).unwrap_or(0)).min(64);
        let name_bytes = raw_name_len & !1;
        let name = utf16le_to_utf8_fast(&e[..name_bytes])
            .trim_end_matches('\0')
            .to_string();
        let object_type = DirectoryObjectType::from_raw(e[66]);
        let color = DirectoryColor::from_raw(e[67]);
        let left_sibling = rd_u32(e, 68).unwrap_or(NOSTREAM);
        let right_sibling = rd_u32(e, 72).unwrap_or(NOSTREAM);
        let child_id = rd_u32(e, 76).unwrap_or(NOSTREAM);
        let mut e_clsid = [0u8; 16];
        e_clsid.copy_from_slice(&e[80..96]);
        let state_bits = rd_u32(e, 96).unwrap_or(0);
        let created_filetime = rd_u64(e, 100).unwrap_or(0);
        let modified_filetime = rd_u64(e, 108).unwrap_or(0);
        let start_sector = rd_u32(e, 116).unwrap_or(ENDOFCHAIN);
        let size_lo = u64::from(rd_u32(e, 120).unwrap_or(0));
        let size_hi = u64::from(rd_u32(e, 124).unwrap_or(0));
        let stream_size = if major_version == 3 {
            size_lo
        } else {
            size_lo | (size_hi << 32)
        };
        let uses_mini_stream = object_type == DirectoryObjectType::Stream
            && stream_size > 0
            && stream_size < mini_stream_cutoff;

        directory_entries.push(CfbDirectoryEntry {
            entry_id: idx,
            name,
            path: None,
            object_type,
            color,
            left_sibling,
            right_sibling,
            child_id,
            clsid: format_guid(&e_clsid),
            state_bits,
            created_filetime,
            created_iso8601: filetime_to_iso8601(created_filetime),
            modified_filetime,
            modified_iso8601: filetime_to_iso8601(modified_filetime),
            start_sector,
            stream_size,
            uses_mini_stream,
            reachable_from_root: false,
        });
    }

    if directory_entries.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "MS-CFB container contains no directory entries".to_string(),
        ));
    }

    // Walk directory red-black tree from Root (entry 0) to resolve canonical paths.
    directory_entries[0].reachable_from_root = true;
    directory_entries[0].path = Some("/".to_string());
    let root_child = directory_entries[0].child_id;
    let mut visited_dir: HashSet<usize> = HashSet::new();
    visited_dir.insert(0);
    let mut stack: Vec<(u32, String)> = Vec::new();
    if root_child != NOSTREAM {
        stack.push((root_child, String::new()));
    }
    while let Some((eid, parent_prefix)) = stack.pop() {
        let idx = eid as usize;
        if idx >= directory_entries.len() || !visited_dir.insert(idx) {
            continue;
        }
        let (left, right, child, name, obj_type) = {
            let e = &directory_entries[idx];
            (
                e.left_sibling,
                e.right_sibling,
                e.child_id,
                e.name.clone(),
                e.object_type,
            )
        };
        if left != NOSTREAM {
            stack.push((left, parent_prefix.clone()));
        }
        if right != NOSTREAM {
            stack.push((right, parent_prefix.clone()));
        }
        let full_path = if parent_prefix.is_empty() {
            format!("/{name}")
        } else {
            format!("{parent_prefix}/{name}")
        };
        directory_entries[idx].reachable_from_root = true;
        directory_entries[idx].path = Some(full_path.clone());
        if obj_type == DirectoryObjectType::Storage && child != NOSTREAM {
            stack.push((child, full_path));
        }
    }

    // Detect unlinked active directory entries
    for entry in &directory_entries {
        if !entry.reachable_from_root
            && !matches!(entry.object_type, DirectoryObjectType::UnknownOrUnallocated)
        {
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Warning,
                code: "UNLINKED_DIR_ENTRY".to_string(),
                message: format!(
                    "Directory entry {} ('{}', {:?}) is not reachable from Root red-black tree",
                    entry.entry_id, entry.name, entry.object_type
                ),
            });
        }
    }

    // 4. Walk MiniFAT & Root Mini-Stream
    let minifat_walk = if first_minifat_sector <= MAX_REG_SECT {
        walk_fat_chain(
            bytes,
            header_size,
            sector_size,
            &fat,
            total_physical_sectors,
            first_minifat_sector,
            None,
            MAX_STREAM_READ_BYTES,
        )
    } else {
        ChainWalkResult::default()
    };
    for &sid in &minifat_walk.sectors {
        if let Some(prev) = sector_owners.insert(sid, "MiniFAT".to_string()) {
            cross_linked_sectors.insert(sid);
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "CROSS_LINKED_SECTOR".to_string(),
                message: format!("Sector {sid} claimed by both {prev} and MiniFAT"),
            });
        }
    }

    let mut minifat: Vec<u32> = Vec::with_capacity(minifat_walk.data.len() / 4);
    for chunk in minifat_walk.data.as_chunks::<4>().0 {
        minifat.push(u32::from_le_bytes(*chunk));
    }

    let root_start = directory_entries[0].start_sector;
    let root_size = directory_entries[0].stream_size;
    let mini_stream_walk = if root_start <= MAX_REG_SECT && root_size > 0 {
        walk_fat_chain(
            bytes,
            header_size,
            sector_size,
            &fat,
            total_physical_sectors,
            root_start,
            Some(root_size),
            MAX_STREAM_READ_BYTES,
        )
    } else {
        ChainWalkResult::default()
    };
    for &sid in &mini_stream_walk.sectors {
        if let Some(prev) = sector_owners.insert(sid, "MiniStream".to_string()) {
            cross_linked_sectors.insert(sid);
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "CROSS_LINKED_SECTOR".to_string(),
                message: format!("Sector {sid} claimed by both {prev} and MiniStream"),
            });
        }
    }
    let mini_stream_len = (root_size as usize).min(mini_stream_walk.data.len());
    let mini_stream = &mini_stream_walk.data[..mini_stream_len];

    // 5. Inspect every stream entry (chain integrity, Shannon entropy, slack space)
    let mut mini_sector_owners: HashMap<u32, String> = HashMap::new();
    let mut streams: Vec<StreamForensicInfo> = Vec::new();
    let mut total_stream_slack_bytes = 0usize;
    let mut total_stream_slack_nonzero_bytes = 0usize;

    for entry in &directory_entries {
        if entry.object_type != DirectoryObjectType::Stream {
            continue;
        }
        let path = entry
            .path
            .clone()
            .unwrap_or_else(|| format!("<unlinked#{}>/{}", entry.entry_id, entry.name));

        let mut walk = if entry.stream_size == 0 {
            ChainWalkResult::default()
        } else if entry.uses_mini_stream {
            walk_minifat_chain(
                mini_stream,
                mini_sector_size,
                &minifat,
                entry.start_sector,
                entry.stream_size,
            )
        } else {
            walk_fat_chain(
                bytes,
                header_size,
                sector_size,
                &fat,
                total_physical_sectors,
                entry.start_sector,
                Some(entry.stream_size),
                MAX_STREAM_READ_BYTES,
            )
        };

        // Record sector ownership & check cross-linking
        if entry.uses_mini_stream {
            for &msid in &walk.sectors {
                if let Some(prev) = mini_sector_owners.insert(msid, path.clone()) {
                    walk.issues.push(ChainIntegrityIssue::CrossLinkedSector {
                        sector_id: msid,
                        other_owner: prev,
                    });
                }
            }
        } else {
            for &sid in &walk.sectors {
                if let Some(prev) = sector_owners.insert(sid, path.clone()) {
                    cross_linked_sectors.insert(sid);
                    walk.issues.push(ChainIntegrityIssue::CrossLinkedSector {
                        sector_id: sid,
                        other_owner: prev.clone(),
                    });
                    anomalies.push(ForensicAnomaly {
                        severity: AnomalySeverity::Error,
                        code: "CROSS_LINKED_SECTOR".to_string(),
                        message: format!("Sector {sid} cross-linked between '{prev}' and '{path}'"),
                    });
                }
            }
        }

        let payload_len = (entry.stream_size as usize).min(walk.data.len());
        let payload = &walk.data[..payload_len];
        let shannon_entropy = compute_shannon_entropy(payload);
        let entropy_class = EntropyClassification::classify(payload.len(), shannon_entropy);
        let detected_magic = sniff_stream_magic(&path, payload);
        let slack = collect_slack(&walk.data, entry.stream_size);

        total_stream_slack_bytes += slack.slack_len;
        total_stream_slack_nonzero_bytes += slack.slack_nonzero_bytes;

        let chain_valid = walk.issues.is_empty();
        if !chain_valid {
            anomalies.push(ForensicAnomaly {
                severity: AnomalySeverity::Error,
                code: "STREAM_CHAIN_INTEGRITY".to_string(),
                message: format!("Stream '{path}' has {} chain issue(s)", walk.issues.len()),
            });
        }

        streams.push(StreamForensicInfo {
            entry_id: entry.entry_id,
            path,
            stream_size: entry.stream_size,
            uses_mini_stream: entry.uses_mini_stream,
            start_sector: entry.start_sector,
            chain_sector_count: walk.sectors.len(),
            chain_valid,
            chain_issues: walk.issues,
            shannon_entropy,
            entropy_class,
            detected_magic,
            slack,
        });
    }

    // 6. Detect orphaned allocated sectors & unallocated non-zero sectors
    let mut fat_marked_sectors = 0usize;
    let mut difat_marked_sectors = 0usize;
    let mut free_marked_sectors = 0usize;
    let mut end_of_chain_entries = 0usize;
    let mut allocated_chain_entries = 0usize;

    let mut orphaned_sectors: Vec<ForensicSectorArtifact> = Vec::new();
    let mut unallocated_nonzero_sectors: Vec<ForensicSectorArtifact> = Vec::new();
    let mut unallocated_nonzero_bytes_total = 0usize;

    for (idx, &entry) in fat.iter().enumerate() {
        match entry {
            FATSECT => fat_marked_sectors += 1,
            DIFSECT => difat_marked_sectors += 1,
            FREESECT => free_marked_sectors += 1,
            ENDOFCHAIN => end_of_chain_entries += 1,
            _ => allocated_chain_entries += 1,
        }
        if idx >= total_physical_sectors {
            continue;
        }
        let sid = idx as u32;
        if entry == FREESECT {
            if let Some(sec) = sector_slice(bytes, header_size, sector_size, sid) {
                let nonzero = sec.iter().filter(|&&b| b != 0).count();
                if nonzero > 0 {
                    unallocated_nonzero_bytes_total += nonzero;
                    unallocated_nonzero_sectors.push(ForensicSectorArtifact {
                        sector_id: sid,
                        fat_entry: entry,
                        nonzero_bytes: nonzero,
                        shannon_entropy: compute_shannon_entropy(sec),
                        preview: sec[..sec.len().min(SLACK_PREVIEW_LIMIT)].to_vec(),
                    });
                }
            }
        } else if entry != FATSECT
            && entry != DIFSECT
            && !sector_owners.contains_key(&sid)
            && let Some(sec) = sector_slice(bytes, header_size, sector_size, sid)
        {
            let nonzero = sec.iter().filter(|&&b| b != 0).count();
            orphaned_sectors.push(ForensicSectorArtifact {
                sector_id: sid,
                fat_entry: entry,
                nonzero_bytes: nonzero,
                shannon_entropy: compute_shannon_entropy(sec),
                preview: sec[..sec.len().min(SLACK_PREVIEW_LIMIT)].to_vec(),
            });
        }
    }

    if !orphaned_sectors.is_empty() {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Warning,
            code: "ORPHANED_SECTORS".to_string(),
            message: format!(
                "Detected {} orphaned allocated FAT sector(s) unreachable from any directory entry",
                orphaned_sectors.len()
            ),
        });
    }
    if !unallocated_nonzero_sectors.is_empty() {
        anomalies.push(ForensicAnomaly {
            severity: AnomalySeverity::Info,
            code: "UNALLOCATED_NONZERO_SECTORS".to_string(),
            message: format!(
                "Detected {} FREESECT sector(s) holding {} non-zero residual byte(s)",
                unallocated_nonzero_sectors.len(),
                unallocated_nonzero_bytes_total
            ),
        });
    }

    // MiniFAT orphan scan
    let total_mini_slots = mini_stream.len().div_ceil(mini_sector_size);
    let mut free_mini_sectors = 0usize;
    let mut orphaned_mini_sectors = Vec::new();
    for (idx, &entry) in minifat.iter().enumerate() {
        if entry == FREESECT {
            free_mini_sectors += 1;
        } else if idx < total_mini_slots && !mini_sector_owners.contains_key(&(idx as u32)) {
            orphaned_mini_sectors.push(idx as u32);
        }
    }

    let minifat_report = MiniFatReport {
        minifat_chain_sectors: minifat_walk.sectors,
        total_entries: minifat.len(),
        mini_stream_size: root_size,
        mini_stream_sectors: mini_stream_walk.sectors.len(),
        free_mini_sectors,
        orphaned_mini_sectors,
        has_chain_anomaly: !minifat_walk.issues.is_empty() || !mini_stream_walk.issues.is_empty(),
    };

    let fat_report = FatReport {
        total_entries: fat.len(),
        physical_sectors: total_physical_sectors,
        fat_marked_sectors,
        difat_marked_sectors,
        free_marked_sectors,
        end_of_chain_entries,
        allocated_chain_entries,
        orphaned_sector_count: orphaned_sectors.len(),
        cross_linked_sector_count: cross_linked_sectors.len(),
    };

    let slack_summary = SlackSpaceSummary {
        total_stream_slack_bytes,
        total_stream_slack_nonzero_bytes,
        header_slack_nonzero_bytes: header_trailing_nonzero_bytes,
        file_trailing_unaligned_bytes,
        orphaned_sector_bytes: orphaned_sectors.len() * sector_size,
        unallocated_nonzero_sector_count: unallocated_nonzero_sectors.len(),
        unallocated_nonzero_bytes_total,
    };

    let is_structurally_clean = !anomalies
        .iter()
        .any(|a| matches!(a.severity, AnomalySeverity::Error));

    Ok(CfbForensicReport {
        file_size: bytes.len(),
        header,
        difat,
        fat: fat_report,
        minifat: minifat_report,
        directory_entries,
        streams,
        orphaned_sectors,
        unallocated_nonzero_sectors,
        slack_summary,
        anomalies,
        is_structurally_clean,
    })
}

/// Extract the raw bytes of a named stream (e.g. `"/\x05HwpSummaryInformation"` or `"FileHeader"`)
/// directly using the clean-room MS-CFB reader.
pub fn extract_cfb_stream(bytes: &[u8], stream_path: &str) -> Result<Vec<u8>> {
    let report = inspect_cfb(bytes)?;
    let target = report.stream(stream_path).ok_or_else(|| {
        Hwp2xError::InvalidIndex(format!(
            "Stream '{stream_path}' not found in MS-CFB container"
        ))
    })?;
    let entry = &report.directory_entries[target.entry_id];
    if entry.stream_size == 0 {
        return Ok(Vec::new());
    }

    let hdr = &report.header;
    let entries_per_sector = hdr.sector_size / 4;
    let mut fat = Vec::with_capacity(report.difat.fat_sector_ids.len() * entries_per_sector);
    for &sid in &report.difat.fat_sector_ids {
        if let Some(sec) = sector_slice(bytes, hdr.header_size, hdr.sector_size, sid) {
            for i in 0..entries_per_sector {
                fat.push(rd_u32(sec, i * 4).unwrap_or(FREESECT));
            }
        }
    }

    if entry.uses_mini_stream {
        let minifat_walk = walk_fat_chain(
            bytes,
            hdr.header_size,
            hdr.sector_size,
            &fat,
            hdr.total_physical_sectors,
            hdr.first_minifat_sector,
            None,
            MAX_STREAM_READ_BYTES,
        );
        let mut minifat = Vec::with_capacity(minifat_walk.data.len() / 4);
        for chunk in minifat_walk.data.as_chunks::<4>().0 {
            minifat.push(u32::from_le_bytes(*chunk));
        }
        let root = &report.directory_entries[0];
        let mini_stream_walk = walk_fat_chain(
            bytes,
            hdr.header_size,
            hdr.sector_size,
            &fat,
            hdr.total_physical_sectors,
            root.start_sector,
            Some(root.stream_size),
            MAX_STREAM_READ_BYTES,
        );
        let mini_len = (root.stream_size as usize).min(mini_stream_walk.data.len());
        let walk = walk_minifat_chain(
            &mini_stream_walk.data[..mini_len],
            hdr.mini_sector_size,
            &minifat,
            entry.start_sector,
            entry.stream_size,
        );
        let take = (entry.stream_size as usize).min(walk.data.len());
        Ok(walk.data[..take].to_vec())
    } else {
        let walk = walk_fat_chain(
            bytes,
            hdr.header_size,
            hdr.sector_size,
            &fat,
            hdr.total_physical_sectors,
            entry.start_sector,
            Some(entry.stream_size),
            MAX_STREAM_READ_BYTES,
        );
        let take = (entry.stream_size as usize).min(walk.data.len());
        Ok(walk.data[..take].to_vec())
    }
}

/// Summary histogram of sector roles (useful for dashboards & forensic visualizations).
pub fn sector_entropy_histogram(report: &CfbForensicReport) -> BTreeMap<String, usize> {
    let mut map = BTreeMap::new();
    for s in &report.streams {
        let key = format!("{:?}", s.entropy_class);
        *map.entry(key).or_insert(0) += 1;
    }
    map
}

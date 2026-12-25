//! Deterministic Reproducible Archive Serializer, Pure-Rust LZ4/Dictionary Codec,
//! CFB Defragmenter & Content-Addressed Asset Deduplicator (Wave 19).
//!
//! Pure-Rust, `wasm32`-safe (zero `std::time` calls), zero `unsafe`, and byte-deterministic.
//!
//! Modularized into:
//! - [`reproducible_zip`]: Bit-for-bit reproducible HWPX/ZIP archive builder, canonical HWPX
//!   entry ordering (`mimetype` uncompressed first, `version.xml`, `META-INF/*`,
//!   `Contents/header.xml`, `Contents/section*.xml`, `BinData/*`, `Preview/*`), fixed DOS epoch
//!   (`1980-01-01 00:00:00`), stripped UID/GID/UX/UT extra fields, canonical Unix `0644`
//!   permissions, normalized XML attribute ordering, and raw binary verifier
//!   ([`verify_reproducible_hwpx`]).
//! - [`lz4_dict_codec`]: Pure-Rust xxHash32, LZ4 Block (Fast + HC chain with lazy matching),
//!   LZ4 Frame v1.6.4 encoder/decoder, and pre-trained 64 KiB HWPX/OWPML XML dictionary
//!   pre-warming ([`HwpxXmlDictionary`]).
//! - [`cfb_defrag`]: MS-CFB v3/v4 forensic slack auditor, deleted-entry &
//!   freed/orphan-sector scrubber, and contiguous stream compactor/defragmenter
//!   ([`defragment_cfb`]).
//! - [`asset_dedup`]: SHA-256 content-addressed `BinData` deduplicator across [`Document`] and
//!   [`DocumentLossless`], rewriting all `bin_item_id`, `bin_data_id`, `poster_bin_data_id`,
//!   and HWPX XML `binaryItemIDRef` references, plus pure-Rust PNG lossless IDAT re-packing
//!   and BMP structural slack analysis.

pub mod asset_dedup;
pub mod cfb_defrag;
pub mod lz4_dict_codec;
pub mod reproducible_zip;

#[cfg(test)]
mod tests;

pub use asset_dedup::{
    AssetDedupOptions, AssetDedupReport, AssetMediaKind, BmpAnalysis, CanonicalAssetInfo,
    ImageRepackStat, analyze_bmp_asset, deduplicate_document_assets,
    deduplicate_document_assets_with_options, deduplicate_lossless_assets,
    deduplicate_lossless_assets_with_options, repack_png_lossless, rewrite_hwpx_xml_bin_refs,
};
pub use cfb_defrag::{
    CFB_MAGIC, CFB_MINI_SECTOR_SIZE, CFB_V3_SECTOR_SIZE, CfbDefragOptions, CfbDefragOutput,
    CfbDefragReport, CfbExtractedTree, CfbHeaderInfo, CfbSlackAudit, CfbStreamLayoutInfo,
    DEFAULT_MINI_STREAM_CUTOFF, DIFSECT, ENDOFCHAIN, FATSECT, FREESECT, NOSTREAM, defragment_cfb,
    defragment_cfb_with_options, emit_compacted_cfb_v3, extract_live_cfb_streams,
    inspect_cfb_slack, verify_cfb_contiguous_and_clean,
};
pub use lz4_dict_codec::{
    DictCompressionComparison, HwpxXmlDictionary, LZ4_DEFAULT_MAX_DECOMPRESSED_BYTES,
    LZ4_FRAME_MAGIC, LZ4_LAST_LITERALS, LZ4_MAX_DICT_SIZE, LZ4_MAX_DISTANCE, LZ4_MFLIMIT,
    LZ4_MIN_MATCH, Lz4BlockMaxSize, Lz4CompressionMode, Lz4EncodeStats, Lz4FrameHeader,
    Lz4FrameOptions, XxHash32, benchmark_dict_gain, compress_hwpx_xml_with_dict,
    decompress_hwpx_xml_with_dict, inspect_lz4_frame_header, lz4_compress_block,
    lz4_compress_block_fast, lz4_compress_block_fast_with_dict, lz4_compress_block_hc,
    lz4_compress_block_hc_with_dict, lz4_compress_frame, lz4_compress_frame_with_dict,
    lz4_decompress_block, lz4_decompress_block_with_dict, lz4_decompress_frame,
    lz4_decompress_frame_with_dict, lz4_header_checksum, xxhash32,
};
pub use reproducible_zip::{
    CANONICAL_DOS_DATE, CANONICAL_DOS_TIME, CANONICAL_UNIX_PERMS, DeterminismViolation,
    DeterminismViolationKind, HWPX_MIMETYPE_BYTES, HwpxEntryCategory, ReproducibilityCheckReport,
    ReproducibilityVerifyOptions, ReproducibleCompression, ReproducibleEntryReport,
    ReproducibleZipBuilder, ReproducibleZipEntry, ReproducibleZipOptions, ReproducibleZipOutput,
    ReproducibleZipReport, VerifiedZipEntryInfo, XmlNormalizationStats, XmlNormalizeOptions,
    build_reproducible_hwpx, canonical_hwpx_entry_cmp, classify_hwpx_entry,
    is_precompressed_media_path, is_xml_entry_path, normalize_hwpx_xml, normalize_hwpx_xml_bytes,
    normalize_hwpx_xml_with_options, normalize_zip_entry_path, repack_hwpx_reproducible,
    repack_hwpx_reproducible_with_options, verify_reproducible_hwpx,
    verify_reproducible_hwpx_with_options,
};

use crate::error::{Hwp2xError, Result};
use crate::model::{Document, DocumentLossless};
use crate::serializer::crypto_pro::hashes::{hex_encode, sha256_digest};
use crate::serializer::hwp5::{
    Hwp5SerializeOptions, serialize_hwp5_lossless, serialize_hwp5_with_options,
};
use crate::serializer::hwpx::{
    HwpxSerializeOptions, serialize_hwpx_lossless, serialize_hwpx_with_options,
};
use crate::serializer::pro::crc32_ieee;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{Cursor, Read};
use zip::ZipArchive;

/// Magic header for canonical HWPX-entry LZ4-dict snapshot containers (`"H2LZ"`).
pub const HWPX_LZ4_SNAPSHOT_MAGIC: [u8; 4] = *b"H2LZ";

/// Schema version for HWPX-entry LZ4-dict snapshot containers.
pub const HWPX_LZ4_SNAPSHOT_VERSION: u16 = 1;

// ── Compression Profile & Configuration ─────────────────────────────────────

/// High-level optimization and reproducibility profile for [`ArchiveProEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CompressionProfile {
    /// Prioritize encode speed (Deflate level 1, LZ4 Fast, skip PNG recompression).
    Fast,
    /// Balanced speed, size, and determinism (Deflate level 6, LZ4 HC-4 + HWPX dict, asset dedup).
    #[default]
    Balanced,
    /// Strict bit-for-bit reproducibility with full XML attribute normalization, slack scrubbing,
    /// and automatic post-build reproducibility verification.
    MaxDeterminism,
    /// Maximum archival space savings (Deflate level 9, LZ4 HC-9 linked + HWPX dict, asset dedup,
    /// unreferenced pruning, lossless PNG/BMP re-packing, full CFB compaction & slack scrubbing).
    ArchivalStore,
}

impl CompressionProfile {
    /// Canonical string identifier for reports and JSON serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::MaxDeterminism => "max-determinism",
            Self::ArchivalStore => "archival-store",
        }
    }

    /// Default Deflate level (`0..=9`) for ZIP/HWPX entries.
    pub const fn deflate_level(self) -> u32 {
        match self {
            Self::Fast => 1,
            Self::Balanced => 6,
            Self::MaxDeterminism => 6,
            Self::ArchivalStore => 9,
        }
    }

    /// Default LZ4 block compression mode for snapshot compression.
    pub const fn lz4_mode(self) -> Lz4CompressionMode {
        match self {
            Self::Fast => Lz4CompressionMode::Fast { acceleration: 1 },
            Self::Balanced => Lz4CompressionMode::HighCompression { level: 4 },
            Self::MaxDeterminism => Lz4CompressionMode::HighCompression { level: 6 },
            Self::ArchivalStore => Lz4CompressionMode::HighCompression { level: 9 },
        }
    }

    /// Whether HWPX XML dictionary pre-warming is enabled by default for LZ4 snapshots.
    pub const fn use_hwpx_dictionary(self) -> bool {
        !matches!(self, Self::Fast)
    }

    /// Whether XML attribute & newline normalization is enabled by default.
    pub const fn normalize_xml(self) -> bool {
        match self {
            Self::Fast => false,
            Self::Balanced | Self::MaxDeterminism | Self::ArchivalStore => true,
        }
    }

    /// Whether SHA-256 content-addressed `BinData` deduplication runs by default.
    pub const fn deduplicate_assets(self) -> bool {
        match self {
            Self::Fast => false,
            Self::Balanced | Self::MaxDeterminism | Self::ArchivalStore => true,
        }
    }

    /// Whether lossless PNG/BMP re-packing runs by default.
    pub const fn repack_images(self) -> bool {
        matches!(self, Self::ArchivalStore)
    }

    /// Whether unreferenced `BinData` pruning runs by default.
    pub const fn prune_unreferenced(self) -> bool {
        matches!(self, Self::ArchivalStore)
    }

    /// Whether post-build byte-level determinism verification runs automatically.
    pub const fn auto_verify(self) -> bool {
        matches!(self, Self::MaxDeterminism | Self::ArchivalStore)
    }
}

impl fmt::Display for CompressionProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Complete configuration envelope for [`ArchiveProEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveProConfig {
    pub profile: CompressionProfile,
    /// Optional explicit Deflate level override (`0..=9`). When `None`, uses `profile.deflate_level()`.
    pub deflate_level: Option<u32>,
    /// Normalize XML attribute ordering, BOM, and LF line endings in HWPX XML entries.
    pub normalize_xml_attributes: bool,
    /// Strip non-canonical extra fields (`UT`, `ux`, `Ux`, `UX`, `NTFS`) in ZIP headers.
    pub strip_extra_fields: bool,
    /// Store pre-compressed media entries (`png`, `jpg`, `webp`, etc.) uncompressed if Deflate expands them.
    pub store_incompressible_media: bool,
    /// Fixed DOS modification date (`0x0021` = `1980-01-01`).
    pub dos_date: u16,
    /// Fixed DOS modification time (`0x0000` = `00:00:00`).
    pub dos_time: u16,
    /// Canonical Unix file mode (`0o644`).
    pub unix_permissions: u32,
    /// Deduplicate `BinData` assets by SHA-256 and rewrite all references before serialization.
    pub deduplicate_bin_data: bool,
    /// Prune unreferenced `BinData` entries during deduplication.
    pub prune_unreferenced_bin_data: bool,
    /// Run pure-Rust lossless PNG IDAT re-packing and BMP slack trimming during asset optimization.
    pub repack_png_bmp_assets: bool,
    /// Compact & defragment HWP 5.0 CFB output containers and scrub leaked slack bytes.
    pub defrag_cfb_container: bool,
    /// CFB MiniStream cutoff threshold in bytes (default `4096`).
    pub cfb_mini_cutoff: u32,
    /// Verify reproducibility automatically after building HWPX archives.
    pub verify_reproducibility: bool,
    /// LZ4 block compression mode used by snapshot operations.
    pub lz4_mode: Lz4CompressionMode,
    /// Pre-warm LZ4 snapshots with the built-in HWPX/OWPML XML dictionary.
    pub lz4_use_hwpx_dict: bool,
    /// Maximum LZ4 frame block size.
    pub lz4_block_max_size: Lz4BlockMaxSize,
    /// Emit LZ4 per-block xxHash32 checksums.
    pub lz4_block_checksum: bool,
    /// Emit LZ4 content xxHash32 checksums.
    pub lz4_content_checksum: bool,
}

impl Default for ArchiveProConfig {
    fn default() -> Self {
        Self::for_profile(CompressionProfile::Balanced)
    }
}

impl ArchiveProConfig {
    /// Construct a fully configured [`ArchiveProConfig`] tuned for `profile`.
    pub fn for_profile(profile: CompressionProfile) -> Self {
        Self {
            profile,
            deflate_level: None,
            normalize_xml_attributes: profile.normalize_xml(),
            strip_extra_fields: true,
            store_incompressible_media: true,
            dos_date: CANONICAL_DOS_DATE,
            dos_time: CANONICAL_DOS_TIME,
            unix_permissions: CANONICAL_UNIX_PERMS,
            deduplicate_bin_data: profile.deduplicate_assets(),
            prune_unreferenced_bin_data: profile.prune_unreferenced(),
            repack_png_bmp_assets: profile.repack_images(),
            defrag_cfb_container: true,
            cfb_mini_cutoff: DEFAULT_MINI_STREAM_CUTOFF,
            verify_reproducibility: profile.auto_verify(),
            lz4_mode: profile.lz4_mode(),
            lz4_use_hwpx_dict: profile.use_hwpx_dictionary(),
            lz4_block_max_size: match profile {
                CompressionProfile::ArchivalStore => Lz4BlockMaxSize::Kb256,
                _ => Lz4BlockMaxSize::Kb64,
            },
            lz4_block_checksum: matches!(
                profile,
                CompressionProfile::MaxDeterminism | CompressionProfile::ArchivalStore
            ),
            lz4_content_checksum: true,
        }
    }

    /// Resolve effective Deflate level clamped to `0..=9`.
    #[inline]
    pub fn effective_deflate_level(&self) -> u32 {
        self.deflate_level
            .unwrap_or_else(|| self.profile.deflate_level())
            .min(9)
    }

    pub fn with_deflate_level(mut self, level: u32) -> Self {
        self.deflate_level = Some(level.min(9));
        self
    }

    pub fn with_xml_normalization(mut self, enabled: bool) -> Self {
        self.normalize_xml_attributes = enabled;
        self
    }

    pub fn with_asset_dedup(mut self, enabled: bool) -> Self {
        self.deduplicate_bin_data = enabled;
        self
    }

    pub fn with_prune_unreferenced(mut self, enabled: bool) -> Self {
        self.prune_unreferenced_bin_data = enabled;
        self
    }

    pub fn with_image_repack(mut self, enabled: bool) -> Self {
        self.repack_png_bmp_assets = enabled;
        self
    }

    pub fn with_cfb_defrag(mut self, enabled: bool) -> Self {
        self.defrag_cfb_container = enabled;
        self
    }

    pub fn with_verify_reproducibility(mut self, enabled: bool) -> Self {
        self.verify_reproducibility = enabled;
        self
    }

    pub fn with_lz4_dict(mut self, enabled: bool) -> Self {
        self.lz4_use_hwpx_dict = enabled;
        self
    }

    pub fn with_lz4_mode(mut self, mode: Lz4CompressionMode) -> Self {
        self.lz4_mode = mode;
        self
    }

    /// Derive [`ReproducibleZipOptions`] from this configuration.
    pub fn to_reproducible_zip_options(&self) -> ReproducibleZipOptions {
        ReproducibleZipOptions {
            deflate_level: self.effective_deflate_level(),
            normalize_xml: self.normalize_xml_attributes,
            xml_options: XmlNormalizeOptions::default(),
            store_incompressible_media: self.store_incompressible_media,
            dos_date: self.dos_date,
            dos_time: self.dos_time,
            unix_permissions: self.unix_permissions,
            enforce_mimetype_first: true,
            auto_inject_mimetype: false,
        }
    }

    /// Derive [`ReproducibilityVerifyOptions`] from this configuration.
    pub fn to_verify_options(&self) -> ReproducibilityVerifyOptions {
        ReproducibilityVerifyOptions {
            expected_dos_date: self.dos_date,
            expected_dos_time: self.dos_time,
            expected_unix_permissions: self.unix_permissions,
            require_mimetype_first: true,
            check_xml_normalization: self.normalize_xml_attributes,
            check_repack_idempotency: true,
            deflate_level_for_idempotency: self.effective_deflate_level(),
        }
    }

    /// Derive [`AssetDedupOptions`] from this configuration.
    pub fn to_asset_dedup_options(&self) -> AssetDedupOptions {
        AssetDedupOptions {
            prune_unreferenced: self.prune_unreferenced_bin_data,
            compact_ids: true,
            normalize_bin_names: true,
            repack_png_bmp: self.repack_png_bmp_assets,
            strip_png_metadata: true,
            rewrite_preserved_xml: true,
        }
    }

    /// Derive [`CfbDefragOptions`] from this configuration.
    pub fn to_cfb_defrag_options(&self) -> CfbDefragOptions {
        CfbDefragOptions {
            mini_cutoff: self.cfb_mini_cutoff,
            preserve_root_clsid: true,
            preserve_storage_clsids: true,
            zero_timestamps: true,
            canonical_hwp5_order: true,
            verify_stream_parity: true,
        }
    }

    /// Derive [`Lz4FrameOptions`] from this configuration.
    pub fn to_lz4_frame_options(&self, dict_id: Option<u32>) -> Lz4FrameOptions {
        Lz4FrameOptions {
            mode: self.lz4_mode,
            block_max_size: self.lz4_block_max_size,
            block_independence: !matches!(
                self.profile,
                CompressionProfile::ArchivalStore | CompressionProfile::Balanced
            ),
            block_checksum: self.lz4_block_checksum,
            content_checksum: self.lz4_content_checksum,
            include_content_size: true,
            dict_id,
        }
    }
}

// ── Build Reports & Footprint Inspection ────────────────────────────────────

/// Target artifact category produced by [`ArchiveProEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveOutputKind {
    ReproducibleHwpx,
    CompactedHwp5,
    Lz4Snapshot,
    Lz4DictHwpxSnapshot,
}

/// Comprehensive unified telemetry report returned by every [`ArchiveProEngine`] operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveBuildReport {
    pub output_kind: ArchiveOutputKind,
    pub profile: CompressionProfile,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub bytes_saved: i64,
    pub compression_ratio: f64,
    pub output_sha256: String,
    pub entry_count: usize,
    pub reproducibility_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zip_report: Option<ReproducibleZipReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_report: Option<AssetDedupReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfb_report: Option<CfbDefragReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lz4_stats: Option<Lz4EncodeStats>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl ArchiveBuildReport {
    /// Percentage reduction relative to `input_bytes` (positive means smaller output).
    pub fn savings_percent(&self) -> f64 {
        if self.input_bytes == 0 {
            0.0
        } else {
            (self.bytes_saved as f64 / self.input_bytes as f64) * 100.0
        }
    }

    /// Returns `true` if reproducibility verification ran and passed (or was satisfied by construction).
    pub const fn is_verified_deterministic(&self) -> bool {
        matches!(self.reproducibility_verified, Some(true))
    }

    /// One-line human-readable telemetry summary.
    pub fn summary_line(&self) -> String {
        format!(
            "[{:?}/{}] {} -> {} bytes ({:+.1}%), {} entries, sha256={}..",
            self.output_kind,
            self.profile,
            self.input_bytes,
            self.output_bytes,
            -self.savings_percent(),
            self.entry_count,
            &self.output_sha256[..12.min(self.output_sha256.len())]
        )
    }
}

/// Output payload paired with its [`ArchiveBuildReport`].
#[derive(Debug, Clone)]
pub struct ArchiveBuildResult {
    pub bytes: Vec<u8>,
    pub report: ArchiveBuildReport,
}

/// Detected container format for [`ArchiveProEngine::inspect_archive_footprint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveContainerKind {
    HwpxZip,
    Hwp5Cfb,
    Lz4Frame,
    Unknown,
}

/// Structural footprint & optimization-opportunity summary for any archive buffer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveFootprint {
    pub container_kind: ArchiveContainerKind,
    pub total_bytes: usize,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hwpx_check: Option<ReproducibilityCheckReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfb_audit: Option<CfbSlackAudit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lz4_header: Option<Lz4FrameHeader>,
}

// ── ArchiveProEngine Orchestrator ───────────────────────────────────────────

/// Unified Archive Pro Engine orchestrating reproducible HWPX packaging, SHA-256 `BinData`
/// deduplication, MS-CFB compaction & slack scrubbing, and LZ4/dictionary snapshot compression.
#[derive(Debug, Clone)]
pub struct ArchiveProEngine {
    config: ArchiveProConfig,
    hwpx_dict: HwpxXmlDictionary,
}

impl Default for ArchiveProEngine {
    fn default() -> Self {
        Self::new(ArchiveProConfig::default())
    }
}

impl ArchiveProEngine {
    /// Create a new engine with explicit [`ArchiveProConfig`].
    pub fn new(config: ArchiveProConfig) -> Self {
        Self {
            config,
            hwpx_dict: HwpxXmlDictionary::build_default(),
        }
    }

    /// Create an engine pre-configured for `profile`.
    pub fn for_profile(profile: CompressionProfile) -> Self {
        Self::new(ArchiveProConfig::for_profile(profile))
    }

    /// Attach a custom trained [`HwpxXmlDictionary`] for LZ4 snapshot operations.
    pub fn with_dictionary(mut self, dict: HwpxXmlDictionary) -> Self {
        self.hwpx_dict = dict;
        self
    }

    /// Active engine configuration.
    #[inline]
    pub const fn config(&self) -> &ArchiveProConfig {
        &self.config
    }

    /// Active pre-warming dictionary.
    #[inline]
    pub const fn dictionary(&self) -> &HwpxXmlDictionary {
        &self.hwpx_dict
    }

    /// Deduplicate and optionally optimize `BinData` assets in-place on a [`Document`].
    pub fn optimize_document_assets(&self, doc: &mut Document) -> Result<AssetDedupReport> {
        deduplicate_document_assets_with_options(doc, &self.config.to_asset_dedup_options())
    }

    /// Deduplicate and optionally optimize `BinData` assets in-place on a [`DocumentLossless`].
    pub fn optimize_lossless_assets(
        &self,
        lossless: &mut DocumentLossless,
    ) -> Result<AssetDedupReport> {
        deduplicate_lossless_assets_with_options(lossless, &self.config.to_asset_dedup_options())
    }

    /// Build a bit-for-bit reproducible HWPX archive from a [`Document`], running optional
    /// SHA-256 asset deduplication, canonical entry sorting, XML attribute normalization,
    /// metadata stripping, and optional determinism verification.
    pub fn build_reproducible_hwpx_from_document(
        &self,
        doc: &Document,
    ) -> Result<ArchiveBuildResult> {
        let mut working = doc.clone();
        let dedup_report = if self.config.deduplicate_bin_data {
            Some(self.optimize_document_assets(&mut working)?)
        } else {
            None
        };

        let raw_hwpx = serialize_hwpx_with_options(&working, &HwpxSerializeOptions::default())?;
        let mut result = self.repack_hwpx_bytes(&raw_hwpx)?;
        result.report.dedup_report = dedup_report;
        Ok(result)
    }

    /// Build a bit-for-bit reproducible HWPX archive from a [`DocumentLossless`] envelope.
    pub fn build_reproducible_hwpx_from_lossless(
        &self,
        lossless: &DocumentLossless,
    ) -> Result<ArchiveBuildResult> {
        let mut working = lossless.clone();
        let dedup_report = if self.config.deduplicate_bin_data {
            Some(self.optimize_lossless_assets(&mut working)?)
        } else {
            None
        };

        let raw_hwpx = serialize_hwpx_lossless(&working, &HwpxSerializeOptions::default())?;
        let mut result = self.repack_hwpx_bytes(&raw_hwpx)?;
        result.report.dedup_report = dedup_report;
        Ok(result)
    }

    /// Repack existing HWPX/ZIP bytes into a bit-for-bit reproducible canonical HWPX archive.
    pub fn repack_hwpx_bytes(&self, raw_hwpx: &[u8]) -> Result<ArchiveBuildResult> {
        let zip_opts = self.config.to_reproducible_zip_options();
        let out = repack_hwpx_reproducible_with_options(raw_hwpx, &zip_opts)?;

        let mut warnings = Vec::new();
        let verified = if self.config.verify_reproducibility {
            let check = verify_reproducible_hwpx_with_options(
                &out.bytes,
                &self.config.to_verify_options(),
            )?;
            if !check.is_reproducible {
                for v in &check.violations {
                    warnings.push(format!("{:?}: {}", v.kind, v.detail));
                }
            }
            Some(check.is_reproducible)
        } else {
            None
        };

        let input_bytes = raw_hwpx.len() as u64;
        let output_bytes = out.bytes.len() as u64;
        let bytes_saved = input_bytes as i64 - output_bytes as i64;
        let ratio = compute_ratio(input_bytes, output_bytes);

        let report = ArchiveBuildReport {
            output_kind: ArchiveOutputKind::ReproducibleHwpx,
            profile: self.config.profile,
            input_bytes,
            output_bytes,
            bytes_saved,
            compression_ratio: ratio,
            output_sha256: out.report.archive_sha256.clone(),
            entry_count: out.report.entry_count,
            reproducibility_verified: verified,
            zip_report: Some(out.report),
            dedup_report: None,
            cfb_report: None,
            lz4_stats: None,
            warnings,
        };

        Ok(ArchiveBuildResult {
            bytes: out.bytes,
            report,
        })
    }

    /// Build a compacted, defragmented, zero-slack HWP 5.0 CFB document from a [`Document`].
    pub fn build_compacted_hwp5_from_document(&self, doc: &Document) -> Result<ArchiveBuildResult> {
        let mut working = doc.clone();
        let dedup_report = if self.config.deduplicate_bin_data {
            Some(self.optimize_document_assets(&mut working)?)
        } else {
            None
        };

        let raw_hwp5 = serialize_hwp5_with_options(&working, &Hwp5SerializeOptions::default())?;
        let mut result = self.compact_hwp5_bytes(&raw_hwp5)?;
        result.report.dedup_report = dedup_report;
        Ok(result)
    }

    /// Build a compacted, defragmented, zero-slack HWP 5.0 CFB document from a [`DocumentLossless`].
    pub fn build_compacted_hwp5_from_lossless(
        &self,
        lossless: &DocumentLossless,
    ) -> Result<ArchiveBuildResult> {
        let mut working = lossless.clone();
        let dedup_report = if self.config.deduplicate_bin_data {
            Some(self.optimize_lossless_assets(&mut working)?)
        } else {
            None
        };

        let raw_hwp5 = serialize_hwp5_lossless(&working, &Hwp5SerializeOptions::default())?;
        let mut result = self.compact_hwp5_bytes(&raw_hwp5)?;
        result.report.dedup_report = dedup_report;
        Ok(result)
    }

    /// Compact, defragment, and scrub leaked forensic slack bytes from an existing HWP 5.0 CFB buffer.
    pub fn compact_hwp5_bytes(&self, raw_hwp5: &[u8]) -> Result<ArchiveBuildResult> {
        if !self.config.defrag_cfb_container {
            let audit = inspect_cfb_slack(raw_hwp5)?;
            let sha = hex_encode(&sha256_digest(raw_hwp5));
            let len = raw_hwp5.len() as u64;
            let report = ArchiveBuildReport {
                output_kind: ArchiveOutputKind::CompactedHwp5,
                profile: self.config.profile,
                input_bytes: len,
                output_bytes: len,
                bytes_saved: 0,
                compression_ratio: 1.0,
                output_sha256: sha,
                entry_count: audit.live_streams,
                reproducibility_verified: Some(audit.total_leaked_slack_bytes == 0),
                zip_report: None,
                dedup_report: None,
                cfb_report: None,
                lz4_stats: None,
                warnings: Vec::new(),
            };
            return Ok(ArchiveBuildResult {
                bytes: raw_hwp5.to_vec(),
                report,
            });
        }

        let defrag = defragment_cfb_with_options(raw_hwp5, &self.config.to_cfb_defrag_options())?;
        let input_bytes = raw_hwp5.len() as u64;
        let output_bytes = defrag.bytes.len() as u64;
        let bytes_saved = input_bytes as i64 - output_bytes as i64;
        let ratio = compute_ratio(input_bytes, output_bytes);
        let clean = defrag.report.all_streams_contiguous
            && defrag.report.audit_after.total_leaked_slack_bytes == 0;

        let report = ArchiveBuildReport {
            output_kind: ArchiveOutputKind::CompactedHwp5,
            profile: self.config.profile,
            input_bytes,
            output_bytes,
            bytes_saved,
            compression_ratio: ratio,
            output_sha256: defrag.report.output_sha256.clone(),
            entry_count: defrag.report.live_streams,
            reproducibility_verified: Some(clean && defrag.report.stream_parity_verified),
            zip_report: None,
            dedup_report: None,
            cfb_report: Some(defrag.report),
            lz4_stats: None,
            warnings: Vec::new(),
        };

        Ok(ArchiveBuildResult {
            bytes: defrag.bytes,
            report,
        })
    }

    /// Compress an arbitrary payload (e.g. XML stream, AST snapshot, JSON state) using LZ4 Frame
    /// format with optional pre-trained HWPX XML dictionary pre-warming.
    pub fn compress_snapshot_lz4(&self, payload: &[u8]) -> Result<ArchiveBuildResult> {
        let (encoded, stats) = if self.config.lz4_use_hwpx_dict {
            let opts = self
                .config
                .to_lz4_frame_options(Some(self.hwpx_dict.dict_id()));
            self.hwpx_dict.compress_frame(payload, &opts)?
        } else {
            let opts = self.config.to_lz4_frame_options(None);
            lz4_compress_frame(payload, &opts)?
        };

        let input_bytes = payload.len() as u64;
        let output_bytes = encoded.len() as u64;
        let output_sha256 = hex_encode(&sha256_digest(&encoded));

        let report = ArchiveBuildReport {
            output_kind: ArchiveOutputKind::Lz4Snapshot,
            profile: self.config.profile,
            input_bytes,
            output_bytes,
            bytes_saved: input_bytes as i64 - output_bytes as i64,
            compression_ratio: compute_ratio(input_bytes, output_bytes),
            output_sha256,
            entry_count: stats.block_count,
            reproducibility_verified: Some(true),
            zip_report: None,
            dedup_report: None,
            cfb_report: None,
            lz4_stats: Some(stats),
            warnings: Vec::new(),
        };

        Ok(ArchiveBuildResult {
            bytes: encoded,
            report,
        })
    }

    /// Decompress an LZ4 Frame snapshot created by [`Self::compress_snapshot_lz4`], automatically
    /// supplying [`Self::dictionary`] whenever the frame header specifies a matching `DictID`.
    pub fn decompress_snapshot_lz4(&self, frame_bytes: &[u8]) -> Result<Vec<u8>> {
        let hdr = inspect_lz4_frame_header(frame_bytes)?;
        match hdr.dict_id {
            Some(did) if did == self.hwpx_dict.dict_id() => {
                self.hwpx_dict.decompress_frame(frame_bytes)
            }
            Some(other) => Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 snapshot requires unknown DictID 0x{other:08X} (engine holds 0x{:08X})",
                self.hwpx_dict.dict_id()
            ))),
            None => lz4_decompress_frame(frame_bytes),
        }
    }

    /// Pack all entries of an HWPX archive into a single deterministic, dictionary-prewarmed
    /// LZ4-compressed snapshot (`H2LZ` framing) suitable for fast deduplicated version storage.
    pub fn compress_hwpx_entries_snapshot(&self, hwpx_bytes: &[u8]) -> Result<ArchiveBuildResult> {
        let mut archive = ZipArchive::new(Cursor::new(hwpx_bytes))?;
        let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
        for i in 0..archive.len() {
            let mut file = archive.by_index(i)?;
            if file.is_dir() {
                continue;
            }
            let raw_name = file.name()?;
            let path = normalize_zip_entry_path(&raw_name)?;
            let mut data = Vec::with_capacity(file.size() as usize);
            file.read_to_end(&mut data)?;
            entries.push((path, data));
        }
        entries.sort_by(|a, b| canonical_hwpx_entry_cmp(&a.0, &b.0));

        // Serialize canonical entry bundle:
        // [magic "H2LZ" (4)] [version u16 (2)] [entry_count u32 (4)]
        // repeated: [path_len u16 (2)] [path bytes] [data_len u32 (4)] [crc32 u32 (4)] [data bytes]
        let mut raw_stream = Vec::new();
        raw_stream.extend_from_slice(&HWPX_LZ4_SNAPSHOT_MAGIC);
        raw_stream.extend_from_slice(&HWPX_LZ4_SNAPSHOT_VERSION.to_le_bytes());
        raw_stream.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for (path, data) in &entries {
            let crc = crc32_ieee(data);
            raw_stream.extend_from_slice(&(path.len() as u16).to_le_bytes());
            raw_stream.extend_from_slice(path.as_bytes());
            raw_stream.extend_from_slice(&(data.len() as u32).to_le_bytes());
            raw_stream.extend_from_slice(&crc.to_le_bytes());
            raw_stream.extend_from_slice(data);
        }

        let mut res = self.compress_snapshot_lz4(&raw_stream)?;
        res.report.output_kind = ArchiveOutputKind::Lz4DictHwpxSnapshot;
        res.report.entry_count = entries.len();
        Ok(res)
    }

    /// Restore a bit-for-bit reproducible HWPX archive from an `H2LZ` LZ4-dict snapshot created by
    /// [`Self::compress_hwpx_entries_snapshot`].
    pub fn restore_hwpx_from_entries_snapshot(
        &self,
        snapshot_bytes: &[u8],
    ) -> Result<ReproducibleZipOutput> {
        let raw_stream = self.decompress_snapshot_lz4(snapshot_bytes)?;
        if raw_stream.len() < 10 || raw_stream[0..4] != HWPX_LZ4_SNAPSHOT_MAGIC {
            return Err(Hwp2xError::InvalidFormat(
                "Invalid H2LZ HWPX snapshot magic header".to_string(),
            ));
        }
        let version = u16::from_le_bytes([raw_stream[4], raw_stream[5]]);
        if version != HWPX_LZ4_SNAPSHOT_VERSION {
            return Err(Hwp2xError::Unsupported(format!(
                "Unsupported H2LZ snapshot version {version}"
            )));
        }
        let entry_count =
            u32::from_le_bytes([raw_stream[6], raw_stream[7], raw_stream[8], raw_stream[9]])
                as usize;

        let mut pos = 10usize;
        let mut builder = ReproducibleZipBuilder::new(self.config.to_reproducible_zip_options());

        for idx in 0..entry_count {
            if pos + 2 > raw_stream.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated H2LZ entry {idx} path length"
                )));
            }
            let path_len = u16::from_le_bytes([raw_stream[pos], raw_stream[pos + 1]]) as usize;
            pos += 2;
            if pos + path_len + 8 > raw_stream.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated H2LZ entry {idx} header"
                )));
            }
            let path = std::str::from_utf8(&raw_stream[pos..pos + path_len])
                .map_err(|e| Hwp2xError::InvalidFormat(format!("Non-UTF8 H2LZ entry path: {e}")))?
                .to_string();
            pos += path_len;

            let data_len = u32::from_le_bytes([
                raw_stream[pos],
                raw_stream[pos + 1],
                raw_stream[pos + 2],
                raw_stream[pos + 3],
            ]) as usize;
            let expected_crc = u32::from_le_bytes([
                raw_stream[pos + 4],
                raw_stream[pos + 5],
                raw_stream[pos + 6],
                raw_stream[pos + 7],
            ]);
            pos += 8;

            let end = pos.checked_add(data_len).ok_or_else(|| {
                Hwp2xError::InvalidFormat("H2LZ entry payload length overflow".to_string())
            })?;
            if end > raw_stream.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated H2LZ entry '{path}' payload"
                )));
            }
            let payload = raw_stream[pos..end].to_vec();
            pos = end;

            let actual_crc = crc32_ieee(&payload);
            if actual_crc != expected_crc {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "H2LZ entry '{path}' CRC32 mismatch: got 0x{actual_crc:08X}, expected 0x{expected_crc:08X}"
                )));
            }
            builder.add_bytes(path, payload)?;
        }

        builder.build()
    }

    /// Verify byte-level determinism invariants on an HWPX archive using engine configuration.
    pub fn verify_hwpx_determinism(&self, hwpx_bytes: &[u8]) -> Result<ReproducibilityCheckReport> {
        verify_reproducible_hwpx_with_options(hwpx_bytes, &self.config.to_verify_options())
    }

    /// Detect the container format of `bytes` (`HwpxZip`, `Hwp5Cfb`, `Lz4Frame`, or `Unknown`)
    /// and return deep structural footprint / hygiene / slack diagnostics.
    pub fn inspect_archive_footprint(&self, bytes: &[u8]) -> Result<ArchiveFootprint> {
        let sha256 = hex_encode(&sha256_digest(bytes));
        let kind = detect_archive_container_kind(bytes);

        match kind {
            ArchiveContainerKind::HwpxZip => {
                let check = self.verify_hwpx_determinism(bytes)?;
                Ok(ArchiveFootprint {
                    container_kind: kind,
                    total_bytes: bytes.len(),
                    sha256,
                    hwpx_check: Some(check),
                    cfb_audit: None,
                    lz4_header: None,
                })
            }
            ArchiveContainerKind::Hwp5Cfb => {
                let audit = inspect_cfb_slack(bytes)?;
                Ok(ArchiveFootprint {
                    container_kind: kind,
                    total_bytes: bytes.len(),
                    sha256,
                    hwpx_check: None,
                    cfb_audit: Some(audit),
                    lz4_header: None,
                })
            }
            ArchiveContainerKind::Lz4Frame => {
                let hdr = inspect_lz4_frame_header(bytes)?;
                Ok(ArchiveFootprint {
                    container_kind: kind,
                    total_bytes: bytes.len(),
                    sha256,
                    hwpx_check: None,
                    cfb_audit: None,
                    lz4_header: Some(hdr),
                })
            }
            ArchiveContainerKind::Unknown => Ok(ArchiveFootprint {
                container_kind: kind,
                total_bytes: bytes.len(),
                sha256,
                hwpx_check: None,
                cfb_audit: None,
                lz4_header: None,
            }),
        }
    }
}

/// Detect the binary container type from leading magic bytes.
pub fn detect_archive_container_kind(bytes: &[u8]) -> ArchiveContainerKind {
    if bytes.len() >= 8 && bytes[..8] == CFB_MAGIC {
        return ArchiveContainerKind::Hwp5Cfb;
    }
    if bytes.len() >= 4 && bytes[..4] == [0x50, 0x4B, 0x03, 0x04] {
        return ArchiveContainerKind::HwpxZip;
    }
    if bytes.len() >= 4
        && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == LZ4_FRAME_MAGIC
    {
        return ArchiveContainerKind::Lz4Frame;
    }
    ArchiveContainerKind::Unknown
}

fn compute_ratio(input_bytes: u64, output_bytes: u64) -> f64 {
    if input_bytes == 0 {
        1.0
    } else {
        output_bytes as f64 / input_bytes as f64
    }
}

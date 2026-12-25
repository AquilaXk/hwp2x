//! Streaming ZIP/CFB writers, compact H2AST binary snapshot, bit-exact record builder & bundler (Wave 15).
//!
//! 100% clean-room, WASM-safe, and byte-deterministic (zero `SystemTime::now()` calls).
//!
//! Modularized into:
//! - [`ast_codec`]: Ultra-compact `H2AST` binary AST snapshot codec (LEB128 varints,
//!   string-table interning, `H2AS` magic, schema version, IEEE CRC32, strict bounds checks).
//! - [`streaming_zip`]: Low-memory deterministic streaming ZIP writer supporting `Stored`,
//!   streaming `Deflate` via Data Descriptors, fixed DOS timestamp (`1980-01-01 00:00:00`),
//!   and full ZIP64 (>4 GiB / >65,535 entries).
//! - [`record_builder`]: Zero-alloc HWP 5.0 low-level record stream builder DSL with
//!   automatic `0xFFF` extended-length framing, strict `level` nesting guard, SHA-256
//!   [`crate::model::RecordSeal`] computation, and fluent builders for all `DocInfo` & `BodyText` records.
//! - [`bundle`]: Reproducible offline archival bundle packager with SHA-256 content-addressed
//!   `BinData/*` deduplication, JSON manifest, font usage inventory, and validation summary.

pub mod ast_codec;
pub mod bundle;
pub mod record_builder;
pub mod streaming_zip;

#[cfg(test)]
mod tests;

pub use ast_codec::{
    H2AST_FLAG_DEFLATE, H2AST_MAGIC, H2AST_SCHEMA_VERSION, H2astHeader, H2astOptions,
    decode_ast_binary, decode_value_binary, encode_ast_binary, encode_ast_binary_with_options,
    encode_value_binary, inspect_ast_binary,
};
pub use bundle::{
    AssetManifestEntry, BUNDLE_FORMAT_ID, BUNDLE_MIMETYPE, BUNDLE_SCHEMA_VERSION, BundleExport,
    BundleManifest, BundleOptions, BundleValidationSummary, BundleVerificationReport,
    FontInventory, FontUsageEntry, ManifestEntry, ValidationIssue, ValidationSeverity,
    export_document_bundle, export_document_bundle_with_report, restore_document_from_bundle,
    verify_document_bundle,
};
pub use record_builder::{
    Hwp5RecordBuilder, IdMappingsCounts, LevelGuardMode, ParaHeaderSpec, RecordPayloadWriter,
    RecordStreamSummary, validate_hwp5_record_stream,
};
pub use streaming_zip::{
    DETERMINISTIC_DOS_DATE, DETERMINISTIC_DOS_TIME, StreamingZipOptions, StreamingZipWriter,
    ZipArchiveSummary, ZipCompression, ZipEntryStats, ZipEntryWriter,
};

/// Compile-time generated IEEE 802.3 CRC32 lookup table (polynomial `0xEDB88320`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Streaming IEEE 802.3 CRC32 hasher (shared by `H2AST` and `StreamingZipWriter`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Crc32Hasher {
    state: u32,
}

impl Default for Crc32Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32Hasher {
    #[inline]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.state;
        for &b in bytes {
            let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        self.state = crc;
    }

    #[inline]
    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

/// Compute one-shot IEEE 802.3 CRC32 checksum.
#[inline]
pub(crate) fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut hasher = Crc32Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Format a 32-byte digest as a 64-character lowercase hexadecimal string.
pub(crate) fn hex_encode_32(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

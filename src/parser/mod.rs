//! Document format detection and parsers for HWP 5.0, HWP 3.x, HWPX, and HML 2.x.
//!
//! All untrusted entrypoints enforce fail-closed byte, archive entry, cumulative
//! decompression, and XML nesting depth ceilings via [`ParseLimits`].
//!
//! # Example
//! ```
//! use hwp2x::{
//!     Document, DocumentFormat, ParseLimits, SerializeFormat, SerializeOptions,
//!     detect_format, parse_bytes_with_limits, serialize_document,
//! };
//!
//! let bytes = serialize_document(
//!     &Document::new_blank(),
//!     &SerializeOptions::for_format(SerializeFormat::Hwpx),
//! ).unwrap();
//! assert_eq!(detect_format(&bytes), Some(DocumentFormat::Hwpx));
//!
//! let doc = parse_bytes_with_limits(&bytes, None, &ParseLimits::standard()).unwrap();
//! assert_eq!(doc.format, DocumentFormat::Hwpx);
//! ```

#[doc(hidden)]
pub mod binary_pro;
#[doc(hidden)]
pub mod compat;
pub mod forensics_pro;
pub mod hml;
pub mod hwp3;
pub mod hwp5;
pub mod hwpx;

use crate::error::{Hwp2xError, Result};
use crate::model::{Document, DocumentFormat};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Default maximum raw input size accepted by parser entrypoints (256 MiB).
pub const DEFAULT_MAX_INPUT_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum archive/container entry or stream count (10,000).
pub const DEFAULT_MAX_ARCHIVE_ENTRIES: usize = 10_000;
/// Default maximum uncompressed size of any single entry or stream (64 MiB).
pub const DEFAULT_MAX_ENTRY_BYTES: usize = 64 * 1024 * 1024;
/// Default maximum cumulative uncompressed bytes read across an entire container (256 MiB).
pub const DEFAULT_MAX_TOTAL_UNCOMPRESSED_BYTES: usize = 256 * 1024 * 1024;
/// Default maximum XML element nesting depth (256).
pub const DEFAULT_MAX_XML_DEPTH: usize = 256;

/// Fail-closed resource limits enforced when parsing untrusted document inputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseLimits {
    /// Maximum raw input byte length.
    pub max_input_bytes: usize,
    /// Maximum number of ZIP entries (HWPX) or OLE2 streams (HWP 5.0).
    pub max_entries: usize,
    /// Maximum uncompressed byte length of a single entry, stream, or `BINDATA` item.
    pub max_entry_bytes: usize,
    /// Maximum cumulative uncompressed bytes across all entries/streams in a container.
    pub max_total_uncompressed_bytes: usize,
    /// Maximum XML element nesting depth (HML / XML payloads).
    pub max_xml_depth: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self::standard()
    }
}

impl ParseLimits {
    /// Standard desktop/server safety budget (256 MiB input/total, 64 MiB per entry, 10,000 entries, 256 depth).
    pub const fn standard() -> Self {
        Self {
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_entries: DEFAULT_MAX_ARCHIVE_ENTRIES,
            max_entry_bytes: DEFAULT_MAX_ENTRY_BYTES,
            max_total_uncompressed_bytes: DEFAULT_MAX_TOTAL_UNCOMPRESSED_BYTES,
            max_xml_depth: DEFAULT_MAX_XML_DEPTH,
        }
    }

    /// Constrained budget for WASM and untrusted multi-tenant workloads.
    pub const fn constrained() -> Self {
        Self {
            max_input_bytes: 16 * 1024 * 1024,
            max_entries: 1_000,
            max_entry_bytes: 8 * 1024 * 1024,
            max_total_uncompressed_bytes: 32 * 1024 * 1024,
            max_xml_depth: 128,
        }
    }

    /// Overrides the maximum raw input size in bytes.
    pub const fn with_max_input_bytes(mut self, max_input_bytes: usize) -> Self {
        self.max_input_bytes = max_input_bytes;
        self
    }

    /// Overrides the maximum entry/stream count.
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Overrides the maximum uncompressed single-entry/stream byte length.
    pub const fn with_max_entry_bytes(mut self, max_entry_bytes: usize) -> Self {
        self.max_entry_bytes = max_entry_bytes;
        self
    }

    /// Overrides the maximum cumulative uncompressed byte budget across a container.
    pub const fn with_max_total_uncompressed_bytes(
        mut self,
        max_total_uncompressed_bytes: usize,
    ) -> Self {
        self.max_total_uncompressed_bytes = max_total_uncompressed_bytes;
        self
    }

    /// Overrides the maximum XML element nesting depth.
    pub const fn with_max_xml_depth(mut self, max_xml_depth: usize) -> Self {
        self.max_xml_depth = max_xml_depth;
        self
    }
}

/// Detect document format from magic bytes without trusting file extensions.
pub fn detect_format(bytes: &[u8]) -> Option<DocumentFormat> {
    if bytes.len() >= 8 && bytes[..8] == hwp5::OLE2_MAGIC {
        return Some(DocumentFormat::Hwp5);
    }
    if bytes.len() >= 30 && &bytes[..30] == hwp3::HWP3_SIGNATURE {
        return Some(DocumentFormat::Hwp3);
    }
    if bytes.len() >= 4 && bytes[..4] == hwpx::ZIP_MAGIC {
        return Some(DocumentFormat::Hwpx);
    }
    let trimmed = std::str::from_utf8(bytes)
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}').trim_start());
    if let Some(s) = trimmed
        && (s.starts_with("<?xml") || s.starts_with("<HWPML") || s.starts_with("<hwpml"))
    {
        return Some(DocumentFormat::Hml);
    }
    None
}

/// Auto-detect and parse an HWP 5.0, HWP 3.x, HWPX, or HML document from bytes
/// using [`ParseLimits::standard`].
pub fn parse_bytes(bytes: &[u8]) -> Result<Document> {
    parse_bytes_with_limits(bytes, None, &ParseLimits::standard())
}

/// Auto-detect and parse an HWP 5.0, HWP 3.x, HWPX, or HML document with an optional password
/// using [`ParseLimits::standard`].
pub fn parse_bytes_with_password(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    parse_bytes_with_limits(bytes, password, &ParseLimits::standard())
}

/// Auto-detect and parse a document from bytes with explicit fail-closed [`ParseLimits`].
pub fn parse_bytes_with_limits(
    bytes: &[u8],
    password: Option<&str>,
    limits: &ParseLimits,
) -> Result<Document> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "Input size ({} bytes) exceeds maximum allowed limit ({} bytes)",
            bytes.len(),
            limits.max_input_bytes
        )));
    }
    match detect_format(bytes) {
        Some(DocumentFormat::Hwp5) => {
            hwp5::parse_hwp5_lossless_with_limits(bytes, password, limits).map(|l| l.document)
        }
        Some(DocumentFormat::Hwp3) => {
            hwp3::parse_hwp3_lossless_with_limits(bytes, password, limits).map(|l| l.document)
        }
        Some(DocumentFormat::Hwpx) => {
            hwpx::parse_hwpx_lossless_with_limits(bytes, password, limits).map(|l| l.document)
        }
        Some(DocumentFormat::Hml) => {
            let xml = std::str::from_utf8(bytes).map_err(|e| {
                Hwp2xError::InvalidFormat(format!("HML file is not valid UTF-8: {e}"))
            })?;
            hml::parse_hml_lossless_with_limits(
                xml,
                limits.max_input_bytes,
                limits.max_xml_depth,
                limits.max_entry_bytes,
            )
            .map(|l| l.document)
        }
        _ => Err(Hwp2xError::InvalidFormat(
            "Unrecognized file magic: expected HWP 5.0 (OLE2), HWP 3.x, HWPX (ZIP), or HML (XML)"
                .to_string(),
        )),
    }
}

/// Read a document from disk and auto-detect its format using [`ParseLimits::standard`].
pub fn parse_file(path: impl AsRef<Path>) -> Result<Document> {
    parse_file_with_limits(path, None, &ParseLimits::standard())
}

/// Read a document from disk and auto-detect its format with an optional decryption password
/// using [`ParseLimits::standard`].
pub fn parse_file_with_password(
    path: impl AsRef<Path>,
    password: Option<&str>,
) -> Result<Document> {
    parse_file_with_limits(path, password, &ParseLimits::standard())
}

/// Read a document from disk and auto-detect its format with explicit fail-closed [`ParseLimits`].
pub fn parse_file_with_limits(
    path: impl AsRef<Path>,
    password: Option<&str>,
    limits: &ParseLimits,
) -> Result<Document> {
    use std::io::Read as _;

    let p = path.as_ref();
    let file = std::fs::File::open(p)?;
    let cap_plus_one = (limits.max_input_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(cap_plus_one).read_to_end(&mut bytes)?;
    if bytes.len() > limits.max_input_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "File '{}' exceeds maximum allowed input limit ({} bytes)",
            p.display(),
            limits.max_input_bytes
        )));
    }
    parse_bytes_with_limits(&bytes, password, limits)
}

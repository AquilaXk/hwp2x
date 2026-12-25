pub mod binary_pro;
pub mod compat;
pub mod forensics_pro;
pub mod hml;
pub mod hwp3;
pub mod hwp5;
pub mod hwpx;

use crate::error::{Hwp2xError, Result};
use crate::model::{Document, DocumentFormat};
use std::path::Path;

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

/// Auto-detect and parse an HWP 5.0, HWP 3.x, HWPX, or HML document from bytes.
pub fn parse_bytes(bytes: &[u8]) -> Result<Document> {
    parse_bytes_with_password(bytes, None)
}

/// Auto-detect and parse an HWP 5.0, HWP 3.x, HWPX, or HML document with an optional password.
pub fn parse_bytes_with_password(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    match detect_format(bytes) {
        Some(DocumentFormat::Hwp5) => hwp5::parse_hwp5_with_password(bytes, password),
        Some(DocumentFormat::Hwp3) => hwp3::parse_hwp3(bytes),
        Some(DocumentFormat::Hwpx) => hwpx::parse_hwpx_with_password(bytes, password),
        Some(DocumentFormat::Hml) => {
            let xml = std::str::from_utf8(bytes).map_err(|e| {
                Hwp2xError::InvalidFormat(format!("HML file is not valid UTF-8: {e}"))
            })?;
            hml::parse_hml(xml)
        }
        _ => Err(Hwp2xError::InvalidFormat(
            "Unrecognized file magic: expected HWP 5.0 (OLE2), HWP 3.x, HWPX (ZIP), or HML (XML)"
                .to_string(),
        )),
    }
}

/// Read a document from disk and auto-detect its format.
pub fn parse_file(path: impl AsRef<Path>) -> Result<Document> {
    parse_file_with_password(path, None)
}

/// Read a document from disk and auto-detect its format with an optional decryption password.
pub fn parse_file_with_password(
    path: impl AsRef<Path>,
    password: Option<&str>,
) -> Result<Document> {
    let bytes = std::fs::read(path)?;
    parse_bytes_with_password(&bytes, password)
}

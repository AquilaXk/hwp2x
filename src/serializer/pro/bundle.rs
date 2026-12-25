//! Reproducible Offline Archival Bundle Packager (`export_document_bundle`).
//!
//! Packages a canonical [`Document`] into a 100% deterministic, WASM-safe offline archival ZIP:
//! - `mimetype` (Stored, offset 30, zero Data Descriptor: `application/vnd.hwp2x.archive+zip`)
//! - `BinData/sha256_<hex>.<ext>` (SHA-256 content-addressed deduplicated binary assets)
//! - `document.h2ast` (ultra-compact `H2AST` binary AST snapshot of the normalized document)
//! - `document.json` (canonical deterministic JSON snapshot, optional via [`BundleOptions`])
//! - `exports/document.hwpx` & `exports/document.hwp` (optional native format exports)
//! - `manifest.json` (SHA-256 checksums for every archive entry, content-addressed asset table,
//!   recursive font usage inventory, structural validation summary, and `bundle_content_sha256`)
//!
//! Also provides [`verify_document_bundle`] (full SHA-256 & AST integrity verification) and
//! [`restore_document_from_bundle`] (lossless rehydration of deduplicated `BinData/*` assets).

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataItem, Document, DocumentFormat, InlineControl, Paragraph, sha256_digest,
};
use crate::serializer::hwp5::serialize_hwp5;
use crate::serializer::hwpx::serialize_hwpx;
use crate::serializer::pro::ast_codec::{
    H2astOptions, decode_ast_binary, encode_ast_binary_with_options,
};
use crate::serializer::pro::hex_encode_32;
use crate::serializer::pro::streaming_zip::{
    StreamingZipOptions, StreamingZipWriter, ZipCompression,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use zip::ZipArchive;

/// Archive MIME type stored uncompressed at offset 30 (`mimetype`).
pub const BUNDLE_MIMETYPE: &str = "application/vnd.hwp2x.archive+zip";

/// Bundle format identifier stored in `manifest.json`.
pub const BUNDLE_FORMAT_ID: &str = "hwp2x-offline-archive/1.0";

/// Bundle manifest schema version.
pub const BUNDLE_SCHEMA_VERSION: u32 = 1;

/// Options controlling offline archival bundle packaging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleOptions {
    /// Emit `document.h2ast` compact binary AST snapshot (default: `true`).
    pub include_h2ast: bool,
    /// Enable raw-deflate compression inside `document.h2ast` (default: `false`, since ZIP
    /// already deflates `document.h2ast`).
    pub compress_h2ast: bool,
    /// Emit `document.json` canonical JSON snapshot (default: `true`).
    pub include_json: bool,
    /// Pretty-print `document.json` and `manifest.json` (default: `true`).
    pub pretty_json: bool,
    /// Strip inline `BinDataItem.data` bytes from normalized `document.h2ast`/`document.json`
    /// because all assets are stored content-addressed under `BinData/sha256_*` (default: `true`).
    /// [`restore_document_from_bundle`] transparently rehydrates these bytes on load.
    pub strip_inline_bin_data: bool,
    /// Include a deterministic `exports/document.hwpx` artifact (default: `false`).
    pub include_hwpx: bool,
    /// Include a deterministic `exports/document.hwp` artifact (default: `false`).
    pub include_hwp5: bool,
    /// ZIP compression level (`0..=9`, default `6`).
    pub compression_level: u32,
}

impl Default for BundleOptions {
    fn default() -> Self {
        Self {
            include_h2ast: true,
            compress_h2ast: false,
            include_json: true,
            pretty_json: true,
            strip_inline_bin_data: true,
            include_hwpx: false,
            include_hwp5: false,
            compression_level: 6,
        }
    }
}

/// Severity classification for structural document validation diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ValidationSeverity {
    Info,
    Warning,
    Error,
}

/// A single deterministic validation diagnostic recorded in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub severity: ValidationSeverity,
    pub code: String,
    pub message: String,
}

/// Per-file integrity entry recorded in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub sha256: String,
    pub byte_len: u64,
    pub media_type: String,
    pub compression: String,
}

/// Content-addressed `BinData/*` asset mapping entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetManifestEntry {
    pub bin_item_id: u16,
    pub original_name: String,
    pub ext: String,
    pub sha256: String,
    pub byte_len: u64,
    pub archive_path: String,
    /// `true` when this asset reused an already-stored identical SHA-256 blob.
    pub deduplicated: bool,
}

/// Usage metrics for a single declared font face.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontUsageEntry {
    pub font_id: u16,
    pub name: String,
    pub fallback: String,
    pub used: bool,
    pub referenced_runs: usize,
    pub referenced_chars: usize,
    pub char_shape_ids: Vec<u16>,
}

/// Complete document font inventory recorded in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FontInventory {
    pub declared_font_count: usize,
    pub used_font_count: usize,
    pub fonts: Vec<FontUsageEntry>,
    pub missing_font_ids: Vec<u16>,
}

/// Structural metrics and validation summary recorded in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BundleValidationSummary {
    pub valid: bool,
    pub section_count: usize,
    pub paragraph_count: usize,
    pub run_count: usize,
    pub table_count: usize,
    pub equation_count: usize,
    pub picture_count: usize,
    pub footnote_count: usize,
    pub field_count: usize,
    pub bin_data_count: usize,
    pub unique_asset_count: usize,
    pub deduplicated_bytes_saved: u64,
    pub unsupported_element_count: usize,
    pub issues: Vec<ValidationIssue>,
}

/// Complete deterministic `manifest.json` schema inside an offline archival bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleManifest {
    pub schema_version: u32,
    pub bundle_format: String,
    pub document_title: String,
    pub document_author: String,
    pub document_format: DocumentFormat,
    pub document_version: String,
    pub strip_inline_bin_data: bool,
    pub entries: BTreeMap<String, ManifestEntry>,
    pub assets: Vec<AssetManifestEntry>,
    pub font_inventory: FontInventory,
    pub validation: BundleValidationSummary,
    /// Deterministic SHA-256 over all sorted `(path, sha256)` entry pairs.
    pub bundle_content_sha256: String,
}

/// Combined archival bundle output and its generated manifest.
#[derive(Debug, Clone)]
pub struct BundleExport {
    pub zip_bytes: Vec<u8>,
    pub manifest: BundleManifest,
}

/// Result returned by [`verify_document_bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleVerificationReport {
    pub valid: bool,
    pub verified_entries: usize,
    pub verified_assets: usize,
    pub h2ast_verified: bool,
    pub manifest: BundleManifest,
    pub errors: Vec<String>,
}

/// Export a canonical `Document` into a reproducible, deterministic offline archival ZIP bundle.
pub fn export_document_bundle(doc: &Document, opts: &BundleOptions) -> Result<Vec<u8>> {
    export_document_bundle_with_report(doc, opts).map(|b| b.zip_bytes)
}

/// Export a canonical `Document` into a reproducible offline archival ZIP bundle and return
/// both the ZIP bytes and the computed [`BundleManifest`].
pub fn export_document_bundle_with_report(
    doc: &Document,
    opts: &BundleOptions,
) -> Result<BundleExport> {
    if !opts.include_h2ast && !opts.include_json {
        return Err(Hwp2xError::InvalidFormat(
            "BundleOptions must include at least one document representation (include_h2ast or include_json)"
                .to_string(),
        ));
    }

    // 1. Analyze font usage & document structural validation on the original document.
    let (font_inventory, mut validation) = analyze_document(doc);

    // 2. Normalize document & content-address deduplicate BinData/* by SHA-256.
    let mut normalized = doc.clone();
    normalized.doc_info.bin_data.sort_by_key(|b| b.id);
    for (idx, sec) in normalized.sections.iter_mut().enumerate() {
        sec.index = idx;
    }

    let mut unique_blobs: BTreeMap<String, (&str, Vec<u8>)> = BTreeMap::new();
    let mut sha_to_path: BTreeMap<String, String> = BTreeMap::new();
    let mut assets = Vec::with_capacity(normalized.doc_info.bin_data.len());
    let mut deduplicated_bytes_saved = 0u64;

    for item in &mut normalized.doc_info.bin_data {
        let digest_hex = hex_encode_32(&sha256_digest(&item.data));
        let ext = sanitize_ext(&item.ext);
        let byte_len = item.data.len() as u64;

        let (archive_path, deduplicated) = if let Some(existing_path) = sha_to_path.get(&digest_hex)
        {
            deduplicated_bytes_saved = deduplicated_bytes_saved.saturating_add(byte_len);
            (existing_path.clone(), true)
        } else {
            let path = format!("BinData/sha256_{digest_hex}.{ext}");
            sha_to_path.insert(digest_hex.clone(), path.clone());
            unique_blobs.insert(path.clone(), (media_type_for_ext(&ext), item.data.clone()));
            (path, false)
        };

        assets.push(AssetManifestEntry {
            bin_item_id: item.id,
            original_name: item.name.clone(),
            ext,
            sha256: digest_hex,
            byte_len,
            archive_path,
            deduplicated,
        });

        if opts.strip_inline_bin_data {
            item.data.clear();
        }
    }

    validation.bin_data_count = assets.len();
    validation.unique_asset_count = unique_blobs.len();
    validation.deduplicated_bytes_saved = deduplicated_bytes_saved;

    // 3. Assemble deterministic ZIP via StreamingZipWriter.
    let mut zip = StreamingZipWriter::with_options(
        Vec::new(),
        StreamingZipOptions {
            compression_level: opts.compression_level,
            force_zip64: false,
        },
    );
    let mut entries: BTreeMap<String, ManifestEntry> = BTreeMap::new();

    // Entry 0: `mimetype` MUST be Stored (level 0) with no Data Descriptor at offset 30.
    let mime_bytes = BUNDLE_MIMETYPE.as_bytes();
    zip.write_stored_entry("mimetype", mime_bytes)?;
    entries.insert(
        "mimetype".to_string(),
        ManifestEntry {
            sha256: hex_encode_32(&sha256_digest(mime_bytes)),
            byte_len: mime_bytes.len() as u64,
            media_type: "text/plain".to_string(),
            compression: ZipCompression::Stored.as_str().to_string(),
        },
    );

    // Content-addressed deduplicated BinData/* entries (sorted deterministically by BTreeMap key).
    for (path, (media_type, bytes)) in &unique_blobs {
        let method = if is_precompressed_media(media_type) {
            zip.write_stored_entry(path, bytes)?;
            ZipCompression::Stored
        } else {
            zip.write_deflate_entry(path, bytes)?;
            ZipCompression::Deflate
        };
        entries.insert(
            path.clone(),
            ManifestEntry {
                sha256: hex_encode_32(&sha256_digest(bytes)),
                byte_len: bytes.len() as u64,
                media_type: (*media_type).to_string(),
                compression: method.as_str().to_string(),
            },
        );
    }

    // Compact `document.h2ast` snapshot.
    if opts.include_h2ast {
        let h2ast_bytes = encode_ast_binary_with_options(
            &normalized,
            &H2astOptions {
                compress: opts.compress_h2ast,
            },
        )?;
        let method = if opts.compress_h2ast {
            zip.write_stored_entry("document.h2ast", &h2ast_bytes)?;
            ZipCompression::Stored
        } else {
            zip.write_deflate_entry("document.h2ast", &h2ast_bytes)?;
            ZipCompression::Deflate
        };
        entries.insert(
            "document.h2ast".to_string(),
            ManifestEntry {
                sha256: hex_encode_32(&sha256_digest(&h2ast_bytes)),
                byte_len: h2ast_bytes.len() as u64,
                media_type: "application/vnd.hwp2x.ast+binary".to_string(),
                compression: method.as_str().to_string(),
            },
        );
    }

    // Canonical `document.json` snapshot.
    if opts.include_json {
        let json_bytes = if opts.pretty_json {
            serde_json::to_vec_pretty(&normalized)
        } else {
            serde_json::to_vec(&normalized)
        }
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Bundle JSON serialize failed: {e}")))?;
        zip.write_deflate_entry("document.json", &json_bytes)?;
        entries.insert(
            "document.json".to_string(),
            ManifestEntry {
                sha256: hex_encode_32(&sha256_digest(&json_bytes)),
                byte_len: json_bytes.len() as u64,
                media_type: "application/json".to_string(),
                compression: ZipCompression::Deflate.as_str().to_string(),
            },
        );
    }

    // Optional native format exports (serialized from the original full Document including BinData).
    if opts.include_hwpx {
        let hwpx_bytes = serialize_hwpx(doc)?;
        zip.write_stored_entry("exports/document.hwpx", &hwpx_bytes)?;
        entries.insert(
            "exports/document.hwpx".to_string(),
            ManifestEntry {
                sha256: hex_encode_32(&sha256_digest(&hwpx_bytes)),
                byte_len: hwpx_bytes.len() as u64,
                media_type: "application/hwp+zip".to_string(),
                compression: ZipCompression::Stored.as_str().to_string(),
            },
        );
    }

    if opts.include_hwp5 {
        let hwp5_bytes = serialize_hwp5(doc)?;
        zip.write_deflate_entry("exports/document.hwp", &hwp5_bytes)?;
        entries.insert(
            "exports/document.hwp".to_string(),
            ManifestEntry {
                sha256: hex_encode_32(&sha256_digest(&hwp5_bytes)),
                byte_len: hwp5_bytes.len() as u64,
                media_type: "application/x-hwp".to_string(),
                compression: ZipCompression::Deflate.as_str().to_string(),
            },
        );
    }

    let bundle_content_sha256 = compute_bundle_content_digest(&entries);
    let manifest = BundleManifest {
        schema_version: BUNDLE_SCHEMA_VERSION,
        bundle_format: BUNDLE_FORMAT_ID.to_string(),
        document_title: normalized.summary.title.clone(),
        document_author: normalized.summary.author.clone(),
        document_format: normalized.format,
        document_version: normalized.version.to_string(),
        strip_inline_bin_data: opts.strip_inline_bin_data,
        entries,
        assets,
        font_inventory,
        validation,
        bundle_content_sha256,
    };

    let manifest_bytes = if opts.pretty_json {
        serde_json::to_vec_pretty(&manifest)
    } else {
        serde_json::to_vec(&manifest)
    }
    .map_err(|e| Hwp2xError::InvalidFormat(format!("Bundle manifest serialize failed: {e}")))?;
    zip.write_deflate_entry("manifest.json", &manifest_bytes)?;

    let (zip_bytes, _summary) = zip.finish()?;
    Ok(BundleExport {
        zip_bytes,
        manifest,
    })
}

/// Verify an offline archival bundle's ZIP structure, `manifest.json` SHA-256 entry digests,
/// `bundle_content_sha256`, deduplicated `BinData/*` asset hashes, and `H2AST` integrity.
pub fn verify_document_bundle(zip_bytes: &[u8]) -> Result<BundleVerificationReport> {
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid bundle ZIP archive: {e}")))?;

    let manifest_raw = read_zip_entry_bytes(&mut archive, "manifest.json")?;
    let manifest: BundleManifest = serde_json::from_slice(&manifest_raw)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid bundle manifest.json: {e}")))?;

    let mut errors = Vec::new();
    if manifest.schema_version != BUNDLE_SCHEMA_VERSION {
        errors.push(format!(
            "Unsupported bundle schema version: {}",
            manifest.schema_version
        ));
    }

    // Verify bundle_content_sha256
    let expected_root = compute_bundle_content_digest(&manifest.entries);
    if expected_root != manifest.bundle_content_sha256 {
        errors.push(format!(
            "bundle_content_sha256 mismatch: manifest={} computed={expected_root}",
            manifest.bundle_content_sha256
        ));
    }

    // Verify every manifest entry exists and matches SHA-256 + byte_len.
    let mut verified_entries = 0usize;
    for (path, entry) in &manifest.entries {
        match read_zip_entry_bytes(&mut archive, path) {
            Ok(data) => {
                let actual_sha = hex_encode_32(&sha256_digest(&data));
                if data.len() as u64 != entry.byte_len {
                    errors.push(format!(
                        "Entry '{path}' length mismatch: manifest={} actual={}",
                        entry.byte_len,
                        data.len()
                    ));
                } else if actual_sha != entry.sha256 {
                    errors.push(format!(
                        "Entry '{path}' SHA-256 mismatch: manifest={} actual={actual_sha}",
                        entry.sha256
                    ));
                } else {
                    verified_entries += 1;
                }
            }
            Err(e) => {
                errors.push(format!("Missing or unreadable entry '{path}': {e}"));
            }
        }
    }

    // Detect unexpected extra files not listed in manifest (other than manifest.json itself).
    for i in 0..archive.len() {
        let name = archive
            .by_index(i)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP index {i} read failed: {e}")))?
            .name()
            .map_err(|e| Hwp2xError::InvalidFormat(format!("ZIP index {i} name failed: {e}")))?
            .into_owned();
        if name != "manifest.json" && !manifest.entries.contains_key(&name) {
            errors.push(format!("Unlisted entry present in archive: '{name}'"));
        }
    }

    // Verify every asset references a valid manifest entry with matching SHA-256.
    let mut verified_assets = 0usize;
    for asset in &manifest.assets {
        match manifest.entries.get(&asset.archive_path) {
            Some(me) if me.sha256 == asset.sha256 && me.byte_len == asset.byte_len => {
                verified_assets += 1;
            }
            Some(_) => errors.push(format!(
                "Asset bin_item_id={} hash/size does not match manifest entry '{}'",
                asset.bin_item_id, asset.archive_path
            )),
            None => errors.push(format!(
                "Asset bin_item_id={} references missing archive path '{}'",
                asset.bin_item_id, asset.archive_path
            )),
        }
    }

    // Verify document.h2ast decodes cleanly if present.
    let mut h2ast_verified = false;
    if manifest.entries.contains_key("document.h2ast") {
        match read_zip_entry_bytes(&mut archive, "document.h2ast")
            .and_then(|raw| decode_ast_binary(&raw))
        {
            Ok(_) => h2ast_verified = true,
            Err(e) => errors.push(format!("document.h2ast decode verification failed: {e}")),
        }
    }

    Ok(BundleVerificationReport {
        valid: errors.is_empty(),
        verified_entries,
        verified_assets,
        h2ast_verified,
        manifest,
        errors,
    })
}

/// Restore a complete [`Document`] from an offline archival bundle, verifying integrity and
/// rehydrating content-addressed `BinData/*` assets back into `doc.doc_info.bin_data`.
pub fn restore_document_from_bundle(zip_bytes: &[u8]) -> Result<Document> {
    let report = verify_document_bundle(zip_bytes)?;
    if !report.valid {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Cannot restore corrupted document bundle: {}",
            report.errors.join("; ")
        )));
    }

    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid bundle ZIP archive: {e}")))?;

    let mut doc = if report.manifest.entries.contains_key("document.h2ast") {
        let raw = read_zip_entry_bytes(&mut archive, "document.h2ast")?;
        decode_ast_binary(&raw)?
    } else if report.manifest.entries.contains_key("document.json") {
        let raw = read_zip_entry_bytes(&mut archive, "document.json")?;
        serde_json::from_slice(&raw).map_err(|e| {
            Hwp2xError::InvalidFormat(format!("Bundle document.json decode failed: {e}"))
        })?
    } else {
        return Err(Hwp2xError::InvalidFormat(
            "Bundle contains neither document.h2ast nor document.json".to_string(),
        ));
    };

    // Rehydrate stripped BinData bytes from content-addressed BinData/* archive entries.
    if report.manifest.strip_inline_bin_data && !report.manifest.assets.is_empty() {
        let mut blob_cache: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut asset_by_id: BTreeMap<u16, &AssetManifestEntry> = BTreeMap::new();
        for asset in &report.manifest.assets {
            asset_by_id.insert(asset.bin_item_id, asset);
        }

        if doc.doc_info.bin_data.is_empty() {
            for asset in &report.manifest.assets {
                let data = load_cached_blob(&mut archive, &mut blob_cache, &asset.archive_path)?;
                doc.doc_info.bin_data.push(BinDataItem {
                    id: asset.bin_item_id,
                    name: asset.original_name.clone(),
                    ext: asset.ext.clone(),
                    data,
                });
            }
        } else {
            for item in &mut doc.doc_info.bin_data {
                if let Some(asset) = asset_by_id.get(&item.id) {
                    item.data =
                        load_cached_blob(&mut archive, &mut blob_cache, &asset.archive_path)?;
                }
            }
        }
    }

    Ok(doc)
}

fn load_cached_blob(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    cache: &mut BTreeMap<String, Vec<u8>>,
    path: &str,
) -> Result<Vec<u8>> {
    if let Some(existing) = cache.get(path) {
        return Ok(existing.clone());
    }
    let bytes = read_zip_entry_bytes(archive, path)?;
    cache.insert(path.to_owned(), bytes.clone());
    Ok(bytes)
}

fn read_zip_entry_bytes(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Vec<u8>> {
    let mut file = archive.by_name(name).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Bundle missing ZIP entry '{name}': {e}"))
    })?;
    let mut out = Vec::with_capacity(file.size().min(16 * 1024 * 1024) as usize);
    file.read_to_end(&mut out).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Bundle failed reading ZIP entry '{name}': {e}"))
    })?;
    Ok(out)
}

fn compute_bundle_content_digest(entries: &BTreeMap<String, ManifestEntry>) -> String {
    let mut material = Vec::with_capacity(entries.len() * 96);
    for (path, entry) in entries {
        material.extend_from_slice(path.as_bytes());
        material.push(b'\0');
        material.extend_from_slice(entry.sha256.as_bytes());
        material.push(b'\n');
    }
    hex_encode_32(&sha256_digest(&material))
}

fn sanitize_ext(ext: &str) -> String {
    let cleaned: String = ext
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .take(12)
        .collect();
    if cleaned.is_empty() {
        "bin".to_string()
    } else {
        cleaned
    }
}

fn media_type_for_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "emf" => "image/emf",
        "wmf" => "image/wmf",
        "tif" | "tiff" => "image/tiff",
        "pdf" => "application/pdf",
        "ole" => "application/x-oleobject",
        _ => "application/octet-stream",
    }
}

fn is_precompressed_media(media_type: &str) -> bool {
    matches!(
        media_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "application/hwp+zip"
    )
}

// ── Recursive Document Analysis (Font Inventory + Validation) ────────────────

#[derive(Default)]
struct AnalysisAcc {
    paragraph_count: usize,
    run_count: usize,
    table_count: usize,
    equation_count: usize,
    picture_count: usize,
    footnote_count: usize,
    field_count: usize,
    used_char_shapes: BTreeMap<u16, (usize, usize)>, // cs_id -> (runs, chars)
    used_para_shapes: BTreeSet<u16>,
    used_styles: BTreeSet<u16>,
    used_border_fills: BTreeSet<u16>,
    used_bin_ids: BTreeSet<u16>,
}

fn walk_paragraphs(paragraphs: &[Paragraph], acc: &mut AnalysisAcc) {
    for p in paragraphs {
        acc.paragraph_count += 1;
        acc.used_para_shapes.insert(p.para_shape_id);
        acc.used_styles.insert(p.style_id);
        for run in &p.runs {
            acc.run_count += 1;
            let chars = run.text.chars().count();
            let entry = acc
                .used_char_shapes
                .entry(run.char_shape_id)
                .or_insert((0, 0));
            entry.0 += 1;
            entry.1 += chars;

            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        acc.table_count += 1;
                        acc.used_border_fills.insert(tbl.border_fill_id);
                        for row in &tbl.rows {
                            for cell in &row.cells {
                                acc.used_border_fills.insert(cell.border_fill_id);
                                walk_paragraphs(&cell.paragraphs, acc);
                            }
                        }
                    }
                    InlineControl::Equation(_) => {
                        acc.equation_count += 1;
                    }
                    InlineControl::Picture(pic) => {
                        acc.picture_count += 1;
                        acc.used_bin_ids.insert(pic.bin_item_id);
                    }
                    InlineControl::Emf(emf) => {
                        acc.picture_count += 1;
                        acc.used_bin_ids.insert(emf.bin_item_id);
                    }
                    InlineControl::Shape(sh) => {
                        walk_paragraphs(&sh.paragraphs, acc);
                    }
                    InlineControl::TextBox(tb) => {
                        acc.used_border_fills.insert(tb.border_fill_id);
                        walk_paragraphs(&tb.paragraphs, acc);
                    }
                    InlineControl::Footnote(fn_obj) => {
                        acc.footnote_count += 1;
                        walk_paragraphs(&fn_obj.paragraphs, acc);
                    }
                    InlineControl::Field(_) => {
                        acc.field_count += 1;
                    }
                    InlineControl::Chart(_)
                    | InlineControl::Tab
                    | InlineControl::LineBreak
                    | InlineControl::PageBreak
                    | InlineControl::ColumnBreak => {}
                }
            }
        }
    }
}

fn analyze_document(doc: &Document) -> (FontInventory, BundleValidationSummary) {
    let mut acc = AnalysisAcc::default();
    let mut issues = Vec::new();

    if doc.sections.is_empty() {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Error,
            code: "EMPTY_DOCUMENT".to_string(),
            message: "Document contains zero sections".to_string(),
        });
    }

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        if sec.paragraphs.is_empty() {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                code: "EMPTY_SECTION".to_string(),
                message: format!("Section {sec_idx} contains zero paragraphs"),
            });
        }
        walk_paragraphs(&sec.paragraphs, &mut acc);
        for hf in sec.headers.iter().chain(sec.footers.iter()) {
            walk_paragraphs(&hf.paragraphs, &mut acc);
        }
        for mp in &sec.master_pages {
            walk_paragraphs(&mp.paragraphs, &mut acc);
        }
    }

    // Build lookup sets for DocInfo registries.
    let declared_fonts: BTreeSet<u16> = doc
        .doc_info
        .fonts
        .iter()
        .enumerate()
        .flat_map(|(i, f)| [f.id, i as u16])
        .collect();
    let declared_char_shapes: BTreeSet<u16> = doc
        .doc_info
        .char_shapes
        .iter()
        .enumerate()
        .flat_map(|(i, cs)| [cs.id, i as u16])
        .collect();
    let declared_para_shapes: BTreeSet<u16> = doc
        .doc_info
        .para_shapes
        .iter()
        .enumerate()
        .flat_map(|(i, ps)| [ps.id, i as u16])
        .collect();
    let declared_styles: BTreeSet<u16> = doc
        .doc_info
        .styles
        .iter()
        .enumerate()
        .flat_map(|(i, st)| [st.id, i as u16])
        .collect();
    let declared_border_fills: BTreeSet<u16> = doc
        .doc_info
        .border_fills
        .iter()
        .enumerate()
        .flat_map(|(i, bf)| [bf.id, i as u16])
        .collect();

    let mut declared_bin_ids = BTreeSet::new();
    for item in &doc.doc_info.bin_data {
        if !declared_bin_ids.insert(item.id) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                code: "DUPLICATE_BIN_DATA_ID".to_string(),
                message: format!("Duplicate BinDataItem id {}", item.id),
            });
        }
        if item.data.is_empty() {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                code: "EMPTY_BIN_DATA".to_string(),
                message: format!(
                    "BinDataItem id {} ('{}') has empty payload",
                    item.id, item.name
                ),
            });
        }
    }

    // Validate references.
    for &cs_id in acc.used_char_shapes.keys() {
        if !declared_char_shapes.contains(&cs_id) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                code: "DANGLING_CHAR_SHAPE".to_string(),
                message: format!("Run references undeclared char_shape_id {cs_id}"),
            });
        }
    }
    for &ps_id in &acc.used_para_shapes {
        if !declared_para_shapes.contains(&ps_id) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                code: "DANGLING_PARA_SHAPE".to_string(),
                message: format!("Paragraph references undeclared para_shape_id {ps_id}"),
            });
        }
    }
    for &st_id in &acc.used_styles {
        if !declared_styles.contains(&st_id) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                code: "DANGLING_STYLE".to_string(),
                message: format!("Paragraph references undeclared style_id {st_id}"),
            });
        }
    }
    for &bf_id in &acc.used_border_fills {
        if bf_id != 0 && !declared_border_fills.contains(&bf_id) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                code: "DANGLING_BORDER_FILL".to_string(),
                message: format!("Control references undeclared border_fill_id {bf_id}"),
            });
        }
    }
    for &bin_id in &acc.used_bin_ids {
        if !declared_bin_ids.contains(&bin_id) {
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                code: "DANGLING_BIN_DATA".to_string(),
                message: format!("Picture/EMF references missing BinDataItem id {bin_id}"),
            });
        }
    }
    for elem in &doc.unsupported_elements {
        issues.push(ValidationIssue {
            severity: ValidationSeverity::Info,
            code: "UNSUPPORTED_ELEMENT".to_string(),
            message: elem.clone(),
        });
    }

    // Build Font Usage Inventory.
    let mut font_runs: BTreeMap<u16, (usize, usize, BTreeSet<u16>)> = BTreeMap::new();
    let mut missing_font_ids = BTreeSet::new();

    for (&cs_id, &(runs, chars)) in &acc.used_char_shapes {
        let cs = doc.doc_info.char_shape(cs_id);
        let unique_fids: BTreeSet<u16> = cs.font_ids.into_iter().collect();
        for fid in unique_fids {
            let entry = font_runs.entry(fid).or_default();
            entry.0 += runs;
            entry.1 += chars;
            entry.2.insert(cs_id);
            if !declared_fonts.contains(&fid) {
                missing_font_ids.insert(fid);
            }
        }
    }

    let mut fonts = Vec::with_capacity(doc.doc_info.fonts.len());
    let mut used_font_count = 0usize;
    for face in &doc.doc_info.fonts {
        let (referenced_runs, referenced_chars, cs_set) =
            font_runs.get(&face.id).cloned().unwrap_or_default();
        let used = referenced_runs > 0;
        if used {
            used_font_count += 1;
        }
        fonts.push(FontUsageEntry {
            font_id: face.id,
            name: face.name.clone(),
            fallback: face.default_fallback.clone(),
            used,
            referenced_runs,
            referenced_chars,
            char_shape_ids: cs_set.into_iter().collect(),
        });
    }

    let font_inventory = FontInventory {
        declared_font_count: doc.doc_info.fonts.len(),
        used_font_count,
        fonts,
        missing_font_ids: missing_font_ids.into_iter().collect(),
    };

    let has_errors = issues
        .iter()
        .any(|i| i.severity == ValidationSeverity::Error);

    let validation = BundleValidationSummary {
        valid: !has_errors,
        section_count: doc.sections.len(),
        paragraph_count: acc.paragraph_count,
        run_count: acc.run_count,
        table_count: acc.table_count,
        equation_count: acc.equation_count,
        picture_count: acc.picture_count,
        footnote_count: acc.footnote_count,
        field_count: acc.field_count,
        bin_data_count: doc.doc_info.bin_data.len(),
        unique_asset_count: 0,
        deduplicated_bytes_saved: 0,
        unsupported_element_count: doc.unsupported_elements.len(),
        issues,
    };

    (font_inventory, validation)
}

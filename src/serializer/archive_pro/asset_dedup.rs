//! SHA-256 Content-Addressed `BinData` Deduplicator, Reference Rewriter & PNG/BMP Optimizer.
//!
//! Eliminates redundant embedded binary assets (images, OLE packages, fonts, EMF/WMF, videos)
//! across both [`Document`] and [`DocumentLossless`] models:
//! - Computes canonical SHA-256 digests for every embedded `BinDataItem` / `RichBinDataItem`.
//! - Collapses byte-identical assets into a single canonical `BinData` entry (with optional
//!   contiguous `1..=N` ID compaction and unreferenced-asset pruning).
//! - Rewrites **every** `bin_item_id`, `bin_data_id`, `poster_bin_data_id`, and HWPX XML
//!   `binaryItemIDRef` reference across:
//!   - Sections, body paragraphs, tables, nested tables, shapes, textboxes, footnotes/endnotes
//!   - Headers, footers, and master pages (both legacy and rich)
//!   - `RichBorderFill` and `RichShapeObject.component.fill` (`FillBrush::Image` & `Composite`)
//!   - `RichBulletDef.image_fill` and `SectionDef.watermark` (`WatermarkSpec::Image`)
//!   - `RichPictureObject`, `OleObject`, `VideoObject` (+ `poster_bin_data_id`)
//!   - `UnknownPreservation` XML fragments & auxiliary HWPX XML entries (`binaryItemIDRef`)
//! - Optional pure-Rust **PNG lossless IDAT re-packer** (with metadata-chunk stripping & IEEE
//!   CRC32 recalculation) and **BMP structural analyzer / trailing-slack trimmer**.

use crate::error::{Hwp2xError, Result};
use crate::model::visitor::{
    DocumentVisitor, DocumentVisitorMut, VisitControl, walk_document, walk_document_lossless,
    walk_document_lossless_mut, walk_document_mut,
};
use crate::model::{
    BinDataBytes, BinDataItem, Document, DocumentLossless, EmfObject, FillBrush, OleObject,
    PictureObject, RichBinDataItem, RichPictureObject, RichShapeObject, VideoObject, WatermarkSpec,
};
use crate::serializer::crypto_pro::hashes::{hex_encode, sha256_digest};
use crate::serializer::pro::crc32_ieee;
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

// ── Media Classification & Optimization Telemetry ───────────────────────────

/// Detected binary asset container/media format based on magic bytes or file extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AssetMediaKind {
    Png,
    Jpeg,
    Bmp,
    Gif,
    Webp,
    Tiff,
    Emf,
    Wmf,
    Svg,
    OleCfb,
    TrueTypeFont,
    OpenTypeFont,
    Woff,
    Woff2,
    Unknown,
}

impl AssetMediaKind {
    /// Detect media kind from raw magic bytes, falling back to normalized file extension.
    pub fn detect(bytes: &[u8], ext: &str) -> Self {
        if bytes.len() >= 8 && bytes[..8] == PNG_SIGNATURE {
            return Self::Png;
        }
        if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
            return Self::Jpeg;
        }
        if bytes.len() >= 2 && &bytes[..2] == b"BM" {
            return Self::Bmp;
        }
        if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
            return Self::Gif;
        }
        if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            return Self::Webp;
        }
        if bytes.len() >= 4 && (&bytes[..4] == b"II*\0" || &bytes[..4] == b"MM\0*") {
            return Self::Tiff;
        }
        if bytes.len() >= 44
            && u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) == 1
            && &bytes[40..44] == b" EMF"
        {
            return Self::Emf;
        }
        if bytes.len() >= 4 && bytes[..4] == [0xD7, 0xCD, 0xC6, 0x9A] {
            return Self::Wmf;
        }
        if bytes.len() >= 8 && bytes[..8] == [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
            return Self::OleCfb;
        }
        if bytes.len() >= 4 && &bytes[..4] == b"OTTO" {
            return Self::OpenTypeFont;
        }
        if bytes.len() >= 4 && bytes[..4] == [0x00, 0x01, 0x00, 0x00] {
            return Self::TrueTypeFont;
        }
        if bytes.len() >= 4 && &bytes[..4] == b"wOFF" {
            return Self::Woff;
        }
        if bytes.len() >= 4 && &bytes[..4] == b"wOF2" {
            return Self::Woff2;
        }

        match ext
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => Self::Png,
            "jpg" | "jpeg" => Self::Jpeg,
            "bmp" | "dib" => Self::Bmp,
            "gif" => Self::Gif,
            "webp" => Self::Webp,
            "tif" | "tiff" => Self::Tiff,
            "emf" => Self::Emf,
            "wmf" => Self::Wmf,
            "svg" => Self::Svg,
            "ole" | "bin" => Self::OleCfb,
            "ttf" => Self::TrueTypeFont,
            "otf" => Self::OpenTypeFont,
            "woff" => Self::Woff,
            "woff2" => Self::Woff2,
            _ => Self::Unknown,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Bmp => "bmp",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Tiff => "tiff",
            Self::Emf => "emf",
            Self::Wmf => "wmf",
            Self::Svg => "svg",
            Self::OleCfb => "ole-cfb",
            Self::TrueTypeFont => "ttf",
            Self::OpenTypeFont => "otf",
            Self::Woff => "woff",
            Self::Woff2 => "woff2",
            Self::Unknown => "unknown",
        }
    }
}

/// Lossless image re-packing statistics for a single PNG or BMP asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRepackStat {
    pub bin_item_id: u16,
    pub media_kind: AssetMediaKind,
    pub original_bytes: usize,
    pub repacked_bytes: usize,
    pub bytes_saved: usize,
    pub chunks_stripped: usize,
    pub idat_recompressed: bool,
    pub trailing_slack_trimmed: usize,
    pub was_replaced: bool,
}

/// Structural analysis of a Windows BMP (`BITMAPFILEHEADER` + `BITMAPINFOHEADER`) asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BmpAnalysis {
    pub file_size_header: u32,
    pub actual_byte_len: usize,
    pub pixel_data_offset: u32,
    pub dib_header_size: u32,
    pub width: i32,
    pub height: i32,
    pub bits_per_pixel: u16,
    pub compression_method: u32,
    pub expected_min_bytes: usize,
    pub trailing_slack_bytes: usize,
    pub estimated_deflate_bytes: usize,
}

/// Options governing SHA-256 content-addressed `BinData` deduplication and image re-packing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetDedupOptions {
    /// Remove `BinData` entries that are never referenced anywhere in the document.
    pub prune_unreferenced: bool,
    /// Re-number surviving `BinData` IDs compactly (`1..=N`) and update all references.
    pub compact_ids: bool,
    /// Normalize `BinDataItem.name` to canonical `BINxxxx.<ext>` format matching its final ID.
    pub normalize_bin_names: bool,
    /// Run pure-Rust lossless PNG IDAT re-packing and BMP trailing-slack trimming.
    pub repack_png_bmp: bool,
    /// Strip non-color-critical PNG ancillary text/timestamp chunks (`tEXt`, `iTXt`, `zTXt`, `tIME`)
    /// during PNG lossless re-packing.
    pub strip_png_metadata: bool,
    /// Rewrite `binaryItemIDRef` occurrences in `UnknownPreservation` XML fragments & auxiliary entries.
    pub rewrite_preserved_xml: bool,
}

impl Default for AssetDedupOptions {
    fn default() -> Self {
        Self {
            prune_unreferenced: false,
            compact_ids: true,
            normalize_bin_names: true,
            repack_png_bmp: false,
            strip_png_metadata: true,
            rewrite_preserved_xml: true,
        }
    }
}

/// Metadata for a surviving canonical content-addressed `BinData` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalAssetInfo {
    pub id: u16,
    pub name: String,
    pub ext: String,
    pub sha256: String,
    pub byte_len: u64,
    pub media_kind: AssetMediaKind,
    pub merged_from_ids: Vec<u16>,
    pub reference_count: usize,
}

/// Aggregate deduplication and optimization report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetDedupReport {
    pub assets_before: usize,
    pub assets_after: usize,
    pub duplicates_collapsed: usize,
    pub unreferenced_pruned: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub bytes_saved_dedup: u64,
    pub bytes_saved_repack: u64,
    pub id_remap: BTreeMap<u16, u16>,
    pub name_remap: BTreeMap<String, String>,
    pub references_rewritten: usize,
    pub rewritten_by_kind: BTreeMap<String, usize>,
    pub canonical_assets: Vec<CanonicalAssetInfo>,
    pub repack_stats: Vec<ImageRepackStat>,
}

impl AssetDedupReport {
    /// Total bytes saved combining deduplication, pruning, and lossless image re-packing.
    pub const fn total_bytes_saved(&self) -> u64 {
        self.bytes_before.saturating_sub(self.bytes_after)
    }
}

// ── Pure-Rust PNG Lossless Re-Packer & BMP Analyzer ─────────────────────────

/// Losslessly re-pack a PNG image by verifying chunk CRC32s, optionally stripping ancillary
/// metadata chunks (`tEXt`, `iTXt`, `zTXt`, `tIME`), decompressing concatenated `IDAT` streams,
/// and re-compressing into a single best-compression zlib `IDAT` chunk with fresh IEEE CRC32s.
///
/// Guarantees pixel-for-pixel lossless fidelity; returns the original bytes untouched (with
/// `was_replaced = false`) if re-packing does not reduce size.
pub fn repack_png_lossless(
    png_bytes: &[u8],
    strip_metadata: bool,
) -> Result<(Vec<u8>, ImageRepackStat)> {
    if png_bytes.len() < 8 || png_bytes[..8] != PNG_SIGNATURE {
        return Err(Hwp2xError::InvalidFormat(
            "Input is not a valid PNG (missing 8-byte PNG signature)".to_string(),
        ));
    }

    struct RawChunk<'a> {
        chunk_type: [u8; 4],
        data: &'a [u8],
    }

    let mut chunks: Vec<RawChunk<'_>> = Vec::new();
    let mut pos = 8usize;
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    let mut is_apng = false;

    while pos < png_bytes.len() {
        if pos + 12 > png_bytes.len() {
            return Err(Hwp2xError::InvalidFormat(
                "Truncated PNG chunk header".to_string(),
            ));
        }
        let len = u32::from_be_bytes([
            png_bytes[pos],
            png_bytes[pos + 1],
            png_bytes[pos + 2],
            png_bytes[pos + 3],
        ]) as usize;
        let chunk_type = [
            png_bytes[pos + 4],
            png_bytes[pos + 5],
            png_bytes[pos + 6],
            png_bytes[pos + 7],
        ];
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or_else(|| Hwp2xError::InvalidFormat("PNG chunk length overflow".to_string()))?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or_else(|| Hwp2xError::InvalidFormat("PNG chunk CRC overflow".to_string()))?;
        if crc_end > png_bytes.len() {
            return Err(Hwp2xError::InvalidFormat(
                "PNG chunk payload extends past end of buffer".to_string(),
            ));
        }

        let stored_crc = u32::from_be_bytes([
            png_bytes[data_end],
            png_bytes[data_end + 1],
            png_bytes[data_end + 2],
            png_bytes[data_end + 3],
        ]);
        let computed_crc = crc32_ieee(&png_bytes[pos + 4..data_end]);
        if stored_crc != computed_crc {
            return Err(Hwp2xError::InvalidFormat(format!(
                "PNG chunk {:?} CRC32 mismatch: stored=0x{stored_crc:08X}, computed=0x{computed_crc:08X}",
                std::str::from_utf8(&chunk_type).unwrap_or("????")
            )));
        }

        if &chunk_type == b"IHDR" {
            saw_ihdr = true;
        } else if &chunk_type == b"acTL" || &chunk_type == b"fcTL" || &chunk_type == b"fdAT" {
            is_apng = true;
        } else if &chunk_type == b"IEND" {
            saw_iend = true;
        }

        chunks.push(RawChunk {
            chunk_type,
            data: &png_bytes[data_start..data_end],
        });
        pos = crc_end;

        if saw_iend {
            break;
        }
    }

    if !saw_ihdr || !saw_iend {
        return Err(Hwp2xError::InvalidFormat(
            "PNG missing required IHDR or IEND chunk".to_string(),
        ));
    }

    let trailing_slack = png_bytes.len().saturating_sub(pos);
    let mut chunks_stripped = 0usize;
    let mut idat_concat = Vec::new();
    let mut idat_insert_idx: Option<usize> = None;
    let mut kept_chunks: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(chunks.len());

    for ch in chunks {
        let is_metadata = matches!(&ch.chunk_type, b"tEXt" | b"iTXt" | b"zTXt" | b"tIME");
        if strip_metadata && is_metadata {
            chunks_stripped += 1;
            continue;
        }
        if !is_apng && &ch.chunk_type == b"IDAT" {
            if idat_insert_idx.is_none() {
                idat_insert_idx = Some(kept_chunks.len());
            }
            idat_concat.extend_from_slice(ch.data);
            continue;
        }
        kept_chunks.push((ch.chunk_type, ch.data.to_vec()));
    }

    let mut idat_recompressed = false;
    if !is_apng && !idat_concat.is_empty() {
        let mut decoder = ZlibDecoder::new(idat_concat.as_slice());
        let mut raw_scanlines = Vec::new();
        decoder.read_to_end(&mut raw_scanlines).map_err(|e| {
            Hwp2xError::InvalidFormat(format!("PNG IDAT zlib decompression failed: {e}"))
        })?;

        let mut encoder =
            ZlibEncoder::new(Vec::with_capacity(idat_concat.len()), Compression::best());
        encoder.write_all(&raw_scanlines).map_err(|e| {
            Hwp2xError::InvalidFormat(format!("PNG IDAT zlib recompression failed: {e}"))
        })?;
        let best_zlib = encoder
            .finish()
            .map_err(|e| Hwp2xError::InvalidFormat(format!("PNG IDAT zlib finish failed: {e}")))?;

        let final_idat = if best_zlib.len() < idat_concat.len() {
            idat_recompressed = true;
            best_zlib
        } else {
            idat_concat
        };

        let insert_at = idat_insert_idx.unwrap_or_else(|| kept_chunks.len().saturating_sub(1));
        kept_chunks.insert(insert_at, (*b"IDAT", final_idat));
    }

    let mut out = Vec::with_capacity(png_bytes.len());
    out.extend_from_slice(&PNG_SIGNATURE);
    for (ct, data) in &kept_chunks {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let crc_start = out.len();
        out.extend_from_slice(ct);
        out.extend_from_slice(data);
        let crc = crc32_ieee(&out[crc_start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let should_replace = out.len() < png_bytes.len()
        || (strip_metadata && chunks_stripped > 0 && out.len() <= png_bytes.len());

    if should_replace {
        let saved = png_bytes.len().saturating_sub(out.len());
        let stat = ImageRepackStat {
            bin_item_id: 0,
            media_kind: AssetMediaKind::Png,
            original_bytes: png_bytes.len(),
            repacked_bytes: out.len(),
            bytes_saved: saved,
            chunks_stripped,
            idat_recompressed,
            trailing_slack_trimmed: trailing_slack,
            was_replaced: true,
        };
        Ok((out, stat))
    } else {
        let stat = ImageRepackStat {
            bin_item_id: 0,
            media_kind: AssetMediaKind::Png,
            original_bytes: png_bytes.len(),
            repacked_bytes: png_bytes.len(),
            bytes_saved: 0,
            chunks_stripped: 0,
            idat_recompressed: false,
            trailing_slack_trimmed: 0,
            was_replaced: false,
        };
        Ok((png_bytes.to_vec(), stat))
    }
}

/// Analyze a Windows BMP asset (`BITMAPFILEHEADER` + `BITMAPINFOHEADER`) for dimensions,
/// compression mode, trailing slack bytes, and lossless Deflate compressibility.
pub fn analyze_bmp_asset(bmp_bytes: &[u8]) -> Result<BmpAnalysis> {
    if bmp_bytes.len() < 54 || &bmp_bytes[..2] != b"BM" {
        return Err(Hwp2xError::InvalidFormat(
            "Input is not a valid BMP (expected 'BM' signature and >= 54 bytes)".to_string(),
        ));
    }
    let file_size_header =
        u32::from_le_bytes([bmp_bytes[2], bmp_bytes[3], bmp_bytes[4], bmp_bytes[5]]);
    let pixel_data_offset =
        u32::from_le_bytes([bmp_bytes[10], bmp_bytes[11], bmp_bytes[12], bmp_bytes[13]]);
    let dib_header_size =
        u32::from_le_bytes([bmp_bytes[14], bmp_bytes[15], bmp_bytes[16], bmp_bytes[17]]);
    let width = i32::from_le_bytes([bmp_bytes[18], bmp_bytes[19], bmp_bytes[20], bmp_bytes[21]]);
    let height = i32::from_le_bytes([bmp_bytes[22], bmp_bytes[23], bmp_bytes[24], bmp_bytes[25]]);
    let bits_per_pixel = u16::from_le_bytes([bmp_bytes[28], bmp_bytes[29]]);
    let compression_method =
        u32::from_le_bytes([bmp_bytes[30], bmp_bytes[31], bmp_bytes[32], bmp_bytes[33]]);
    let declared_img_size =
        u32::from_le_bytes([bmp_bytes[34], bmp_bytes[35], bmp_bytes[36], bmp_bytes[37]]);

    let expected_pixel_bytes =
        if compression_method == 0 && width > 0 && height != 0 && bits_per_pixel > 0 {
            let row_bits = (width as u64).saturating_mul(u64::from(bits_per_pixel));
            let row_stride = row_bits.div_ceil(32).saturating_mul(4);
            row_stride.saturating_mul(u64::from(height.unsigned_abs())) as usize
        } else {
            declared_img_size as usize
        };

    let expected_min_bytes = (pixel_data_offset as usize)
        .saturating_add(expected_pixel_bytes)
        .min(bmp_bytes.len());
    let declared_total = (file_size_header as usize).max(expected_min_bytes);
    let effective_end = declared_total.min(bmp_bytes.len());
    let trailing_slack_bytes = if expected_min_bytes > 0 && bmp_bytes.len() > expected_min_bytes {
        bmp_bytes.len() - expected_min_bytes
    } else {
        bmp_bytes.len().saturating_sub(effective_end)
    };

    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    let _ = enc.write_all(&bmp_bytes[..expected_min_bytes.clamp(54, bmp_bytes.len())]);
    let estimated_deflate_bytes = enc.finish().map(|v| v.len()).unwrap_or(bmp_bytes.len());

    Ok(BmpAnalysis {
        file_size_header,
        actual_byte_len: bmp_bytes.len(),
        pixel_data_offset,
        dib_header_size,
        width,
        height,
        bits_per_pixel,
        compression_method,
        expected_min_bytes,
        trailing_slack_bytes,
        estimated_deflate_bytes,
    })
}

/// Losslessly trim verified trailing slack bytes past the declared pixel array of an uncompressed
/// `BI_RGB` BMP file and update `bfSize` accordingly.
fn trim_bmp_trailing_slack(bmp_bytes: &[u8]) -> Result<(Vec<u8>, ImageRepackStat)> {
    let info = analyze_bmp_asset(bmp_bytes)?;
    if info.compression_method == 0
        && info.trailing_slack_bytes > 0
        && info.expected_min_bytes >= 54
        && info.expected_min_bytes < bmp_bytes.len()
    {
        let mut trimmed = bmp_bytes[..info.expected_min_bytes].to_vec();
        let new_size = trimmed.len() as u32;
        trimmed[2..6].copy_from_slice(&new_size.to_le_bytes());
        let saved = bmp_bytes.len() - trimmed.len();
        return Ok((
            trimmed,
            ImageRepackStat {
                bin_item_id: 0,
                media_kind: AssetMediaKind::Bmp,
                original_bytes: bmp_bytes.len(),
                repacked_bytes: info.expected_min_bytes,
                bytes_saved: saved,
                chunks_stripped: 0,
                idat_recompressed: false,
                trailing_slack_trimmed: saved,
                was_replaced: true,
            },
        ));
    }
    Ok((
        bmp_bytes.to_vec(),
        ImageRepackStat {
            bin_item_id: 0,
            media_kind: AssetMediaKind::Bmp,
            original_bytes: bmp_bytes.len(),
            repacked_bytes: bmp_bytes.len(),
            bytes_saved: 0,
            chunks_stripped: 0,
            idat_recompressed: false,
            trailing_slack_trimmed: 0,
            was_replaced: false,
        },
    ))
}

// ── Reference Counting & Rewriting Visitors ─────────────────────────────────

#[derive(Default)]
struct FullBinRefCounter {
    counts: BTreeMap<u16, usize>,
}

impl FullBinRefCounter {
    fn record(&mut self, id: u16) {
        if id != 0 {
            *self.counts.entry(id).or_insert(0) += 1;
        }
    }

    fn record_fill(&mut self, fill: &FillBrush) {
        match fill {
            FillBrush::Image(img) => self.record(img.bin_data_id),
            FillBrush::Composite {
                image: Some(img), ..
            } => self.record(img.bin_data_id),
            _ => {}
        }
    }

    fn collect_doc(doc: &Document) -> BTreeMap<u16, usize> {
        let mut counter = Self::default();
        walk_document(doc, &mut counter);
        counter.counts
    }

    fn collect_lossless(lossless: &DocumentLossless) -> BTreeMap<u16, usize> {
        let mut counter = Self::default();
        walk_document_lossless(lossless, &mut counter);
        for sec_def in lossless.section_defs.values() {
            if let Some(WatermarkSpec::Image { bin_data_id, .. }) = &sec_def.watermark {
                counter.record(*bin_data_id);
            }
        }
        for bf in &lossless.doc_info_ext.rich_border_fills {
            counter.record_fill(&bf.fill);
        }
        for bullet in &lossless.doc_info_ext.rich_bullets {
            if let Some(img) = &bullet.image_fill {
                counter.record(img.bin_data_id);
            }
        }
        counter.counts
    }
}

impl DocumentVisitor for FullBinRefCounter {
    fn visit_picture(&mut self, pic: &PictureObject) -> VisitControl {
        self.record(pic.bin_item_id);
        VisitControl::Continue
    }

    fn visit_emf(&mut self, emf: &EmfObject) -> VisitControl {
        self.record(emf.bin_item_id);
        VisitControl::Continue
    }

    fn visit_rich_shape(&mut self, shape: &RichShapeObject) -> VisitControl {
        self.record_fill(&shape.component.fill);
        VisitControl::Continue
    }

    fn visit_rich_picture(&mut self, pic: &RichPictureObject) -> VisitControl {
        self.record(pic.bin_data_id);
        VisitControl::Continue
    }

    fn visit_ole(&mut self, ole: &OleObject) -> VisitControl {
        self.record(ole.bin_data_id);
        VisitControl::Continue
    }

    fn visit_video(&mut self, video: &VideoObject) -> VisitControl {
        self.record(video.bin_data_id);
        if let Some(poster) = video.poster_bin_data_id {
            self.record(poster);
        }
        VisitControl::Continue
    }
}

struct BinRefRewriter<'a> {
    id_map: &'a BTreeMap<u16, u16>,
    total_rewritten: usize,
    by_kind: BTreeMap<String, usize>,
}

impl<'a> BinRefRewriter<'a> {
    fn new(id_map: &'a BTreeMap<u16, u16>) -> Self {
        Self {
            id_map,
            total_rewritten: 0,
            by_kind: BTreeMap::new(),
        }
    }

    fn remap(&mut self, slot: &mut u16, kind: &str) {
        if let Some(&new_id) = self.id_map.get(slot)
            && *slot != new_id
        {
            *slot = new_id;
            self.total_rewritten += 1;
            *self.by_kind.entry(kind.to_string()).or_insert(0) += 1;
        }
    }

    fn remap_fill(&mut self, fill: &mut FillBrush, kind: &str) {
        match fill {
            FillBrush::Image(img) => self.remap(&mut img.bin_data_id, kind),
            FillBrush::Composite {
                image: Some(img), ..
            } => self.remap(&mut img.bin_data_id, kind),
            _ => {}
        }
    }
}

impl DocumentVisitorMut for BinRefRewriter<'_> {
    fn visit_picture_mut(&mut self, pic: &mut PictureObject) -> VisitControl {
        self.remap(&mut pic.bin_item_id, "picture");
        VisitControl::Continue
    }

    fn visit_emf_mut(&mut self, emf: &mut EmfObject) -> VisitControl {
        self.remap(&mut emf.bin_item_id, "emf");
        VisitControl::Continue
    }

    fn visit_rich_shape_mut(&mut self, shape: &mut RichShapeObject) -> VisitControl {
        self.remap_fill(&mut shape.component.fill, "shape_fill");
        VisitControl::Continue
    }

    fn visit_rich_picture_mut(&mut self, pic: &mut RichPictureObject) -> VisitControl {
        self.remap(&mut pic.bin_data_id, "rich_picture");
        VisitControl::Continue
    }

    fn visit_ole_mut(&mut self, ole: &mut OleObject) -> VisitControl {
        self.remap(&mut ole.bin_data_id, "ole");
        VisitControl::Continue
    }

    fn visit_video_mut(&mut self, video: &mut VideoObject) -> VisitControl {
        self.remap(&mut video.bin_data_id, "video");
        if let Some(poster) = &mut video.poster_bin_data_id {
            self.remap(poster, "video_poster");
        }
        VisitControl::Continue
    }
}

// ── HWPX XML `binaryItemIDRef` Rewriter ─────────────────────────────────────

/// Rewrite HWPX XML `binaryItemIDRef="..."` (and `binItemIDRef="..."`) attributes according
/// to `name_map` (mapping old stem/filename/id strings to canonical stem/filename strings).
///
/// Returns `(rewritten_xml, replacement_count)`.
pub fn rewrite_hwpx_xml_bin_refs(
    xml: &str,
    name_map: &BTreeMap<String, String>,
) -> (String, usize) {
    if name_map.is_empty() || (!xml.contains("binaryItemIDRef") && !xml.contains("binItemIDRef")) {
        return (xml.to_string(), 0);
    }

    let mut current = xml.to_string();
    let mut total_replaced = 0usize;

    for attr_name in ["binaryItemIDRef", "binItemIDRef"] {
        let (next, count) = rewrite_xml_attr_occurrences(&current, attr_name, name_map);
        current = next;
        total_replaced += count;
    }

    (current, total_replaced)
}

fn rewrite_xml_attr_occurrences(
    xml: &str,
    attr_name: &str,
    name_map: &BTreeMap<String, String>,
) -> (String, usize) {
    let mut out = String::with_capacity(xml.len());
    let mut replaced = 0usize;
    let mut cursor = 0usize;
    let bytes = xml.as_bytes();

    while let Some(rel) = xml[cursor..].find(attr_name) {
        let attr_start = cursor + rel;
        // Verify attr_name is preceded by whitespace/delimiter so we don't match substrings.
        let boundary_ok = attr_start == 0
            || matches!(
                bytes[attr_start - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b':' | b'<'
            );
        let after_name = attr_start + attr_name.len();
        if !boundary_ok || after_name >= xml.len() {
            out.push_str(&xml[cursor..after_name]);
            cursor = after_name;
            continue;
        }

        // Skip optional whitespace, expect `=`, optional whitespace, then `"` or `'`.
        let mut p = after_name;
        while p < xml.len() && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        if p >= xml.len() || bytes[p] != b'=' {
            out.push_str(&xml[cursor..p]);
            cursor = p;
            continue;
        }
        p += 1;
        while p < xml.len() && matches!(bytes[p], b' ' | b'\t' | b'\n' | b'\r') {
            p += 1;
        }
        if p >= xml.len() || (bytes[p] != b'"' && bytes[p] != b'\'') {
            out.push_str(&xml[cursor..p]);
            cursor = p;
            continue;
        }
        let quote = bytes[p];
        let val_start = p + 1;
        let Some(val_rel_end) = xml[val_start..].find(quote as char) else {
            out.push_str(&xml[cursor..]);
            return (out, replaced);
        };
        let val_end = val_start + val_rel_end;
        let old_val = &xml[val_start..val_end];

        out.push_str(&xml[cursor..val_start]);
        if let Some(new_val) = name_map.get(old_val)
            && new_val != old_val
        {
            out.push_str(new_val);
            replaced += 1;
        } else {
            out.push_str(old_val);
        }
        cursor = val_end;
    }

    out.push_str(&xml[cursor..]);
    (out, replaced)
}

// ── Core SHA-256 Content-Addressed Deduplication Engine ─────────────────────

/// Deduplicate all embedded `BinData` assets in a [`Document`] using SHA-256 content addressing
/// and rewrite every `bin_item_id` reference across sections, tables, shapes, headers/footers,
/// footnotes, and master pages.
pub fn deduplicate_document_assets(doc: &mut Document) -> Result<AssetDedupReport> {
    deduplicate_document_assets_with_options(doc, &AssetDedupOptions::default())
}

/// Deduplicate all embedded `BinData` assets in a [`Document`] with explicit [`AssetDedupOptions`].
pub fn deduplicate_document_assets_with_options(
    doc: &mut Document,
    opts: &AssetDedupOptions,
) -> Result<AssetDedupReport> {
    let ref_counts_before = FullBinRefCounter::collect_doc(doc);
    let referenced_ids: BTreeSet<u16> = ref_counts_before.keys().copied().collect();

    let mut report = deduplicate_bin_data_table(&mut doc.doc_info.bin_data, &referenced_ids, opts)?;

    // Rewrite every reference in the document AST.
    let mut rewriter = BinRefRewriter::new(&report.id_remap);
    walk_document_mut(doc, &mut rewriter);
    report.references_rewritten = rewriter.total_rewritten;
    report.rewritten_by_kind = rewriter.by_kind;

    // Populate post-dedup reference counts on canonical asset summaries.
    let ref_counts_after = FullBinRefCounter::collect_doc(doc);
    for asset in &mut report.canonical_assets {
        asset.reference_count = ref_counts_after.get(&asset.id).copied().unwrap_or(0);
    }

    Ok(report)
}

/// Deduplicate all embedded `BinData` assets in a [`DocumentLossless`] envelope using SHA-256
/// content addressing, synchronizing both `document.doc_info.bin_data` and
/// `doc_info_ext.rich_bin_data` and rewriting all references across sections, tables, rich
/// shapes, border fills, image bullets, watermarks, OLE/video objects, and preserved XML.
pub fn deduplicate_lossless_assets(lossless: &mut DocumentLossless) -> Result<AssetDedupReport> {
    deduplicate_lossless_assets_with_options(lossless, &AssetDedupOptions::default())
}

/// Deduplicate all embedded `BinData` assets in a [`DocumentLossless`] envelope with explicit
/// [`AssetDedupOptions`].
pub fn deduplicate_lossless_assets_with_options(
    lossless: &mut DocumentLossless,
    opts: &AssetDedupOptions,
) -> Result<AssetDedupReport> {
    // Synchronize `document.doc_info.bin_data` from `rich_bin_data` if only `rich_bin_data` is populated.
    if lossless.document.doc_info.bin_data.is_empty()
        && !lossless.doc_info_ext.rich_bin_data.is_empty()
    {
        for (idx, rb) in lossless.doc_info_ext.rich_bin_data.iter().enumerate() {
            let id = if rb.id > 0 { rb.id } else { (idx + 1) as u16 };
            let ext = normalize_ext(&rb.extension);
            let data = match &rb.bytes {
                BinDataBytes::Loaded(b) => b.clone(),
                BinDataBytes::LazyZipEntry { .. } => Vec::new(),
            };
            lossless.document.doc_info.bin_data.push(BinDataItem {
                id,
                name: format!("BIN{id:04X}.{ext}"),
                ext,
                data,
            });
        }
    }

    let ref_counts_before = FullBinRefCounter::collect_lossless(lossless);
    let mut referenced_ids: BTreeSet<u16> = ref_counts_before.keys().copied().collect();

    // Also inspect preserved XML for binaryItemIDRef mentions so pruning never drops XML-only assets.
    if opts.prune_unreferenced {
        collect_xml_referenced_bin_ids(lossless, &mut referenced_ids);
    }

    let mut report = deduplicate_bin_data_table(
        &mut lossless.document.doc_info.bin_data,
        &referenced_ids,
        opts,
    )?;

    // Synchronize `doc_info_ext.rich_bin_data` with the canonical deduplicated table.
    sync_rich_bin_data(
        &mut lossless.doc_info_ext.rich_bin_data,
        &lossless.document.doc_info.bin_data,
        &report.id_remap,
    );

    // Rewrite every AST reference across `DocumentLossless`.
    let mut rewriter = BinRefRewriter::new(&report.id_remap);
    walk_document_lossless_mut(lossless, &mut rewriter);

    // Rewrite section watermarks, rich border fills, and image bullets.
    for sec_def in lossless.section_defs.values_mut() {
        if let Some(WatermarkSpec::Image { bin_data_id, .. }) = &mut sec_def.watermark {
            rewriter.remap(bin_data_id, "watermark");
        }
    }
    for bf in &mut lossless.doc_info_ext.rich_border_fills {
        rewriter.remap_fill(&mut bf.fill, "border_fill");
    }
    for bullet in &mut lossless.doc_info_ext.rich_bullets {
        if let Some(img) = &mut bullet.image_fill {
            rewriter.remap(&mut img.bin_data_id, "bullet_image");
        }
    }

    // Rewrite preserved XML fragments & auxiliary HWPX XML entries (`binaryItemIDRef`).
    if opts.rewrite_preserved_xml && !report.name_remap.is_empty() {
        let mut xml_rewrites = 0usize;
        for elem in &mut lossless.preservation.unknown_xml_elements {
            let (new_xml, cnt) = rewrite_hwpx_xml_bin_refs(&elem.raw_xml, &report.name_remap);
            if cnt > 0 {
                elem.raw_xml = new_xml;
                xml_rewrites += cnt;
            }
            for (k, v) in &mut elem.attributes {
                if (k == "binaryItemIDRef" || k == "binItemIDRef")
                    && let Some(new_v) = report.name_remap.get(v.as_str())
                    && new_v != v
                {
                    *v = new_v.clone();
                    xml_rewrites += 1;
                }
            }
        }
        for (k, v) in &mut lossless.preservation.unknown_xml_attrs {
            if (k == "binaryItemIDRef" || k == "binItemIDRef")
                && let Some(new_v) = report.name_remap.get(v.as_str())
                && new_v != v
            {
                *v = new_v.clone();
                xml_rewrites += 1;
            }
        }
        for (path, bytes) in &mut lossless.preservation.hwpx_aux_entries {
            let lower = path.to_ascii_lowercase();
            if (lower.ends_with(".xml") || lower.ends_with(".hpf"))
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                let (new_text, cnt) = rewrite_hwpx_xml_bin_refs(text, &report.name_remap);
                if cnt > 0 {
                    *bytes = new_text.into_bytes();
                    xml_rewrites += cnt;
                }
            }
        }
        if xml_rewrites > 0 {
            rewriter.total_rewritten += xml_rewrites;
            *rewriter.by_kind.entry("xml_attr".to_string()).or_insert(0) += xml_rewrites;
        }
    }

    report.references_rewritten = rewriter.total_rewritten;
    report.rewritten_by_kind = rewriter.by_kind;

    // Populate post-dedup reference counts.
    let ref_counts_after = FullBinRefCounter::collect_lossless(lossless);
    for asset in &mut report.canonical_assets {
        asset.reference_count = ref_counts_after.get(&asset.id).copied().unwrap_or(0);
    }

    Ok(report)
}

struct CanonicalGroup {
    sha256_hex: String,
    final_id: u16,
    ext: String,
    data: Vec<u8>,
    media_kind: AssetMediaKind,
    merged_from_ids: Vec<u16>,
    old_stems: Vec<String>,
    old_names: Vec<String>,
    first_original_name: String,
}

fn deduplicate_bin_data_table(
    bin_data: &mut Vec<BinDataItem>,
    referenced_ids: &BTreeSet<u16>,
    opts: &AssetDedupOptions,
) -> Result<AssetDedupReport> {
    let assets_before = bin_data.len();
    let bytes_before: u64 = bin_data.iter().map(|b| b.data.len() as u64).sum();

    let mut groups: Vec<CanonicalGroup> = Vec::new();
    let mut hash_to_group: BTreeMap<[u8; 32], usize> = BTreeMap::new();
    let mut unreferenced_pruned = 0usize;
    let mut duplicates_collapsed = 0usize;
    let mut bytes_saved_dedup = 0u64;
    let mut bytes_saved_repack = 0u64;
    let mut repack_stats: Vec<ImageRepackStat> = Vec::new();

    // Step 1: Optional PNG/BMP re-packing BEFORE hashing so two PNGs that differ only in
    // stripped metadata/compression chunks also deduplicate to the same canonical digest!
    let mut working_items: Vec<(u16, String, String, Vec<u8>, AssetMediaKind)> =
        Vec::with_capacity(bin_data.len());

    for (idx, item) in bin_data.iter().enumerate() {
        let orig_id = if item.id > 0 {
            item.id
        } else {
            (idx + 1) as u16
        };

        if opts.prune_unreferenced && !referenced_ids.contains(&orig_id) {
            unreferenced_pruned += 1;
            continue;
        }

        let norm_ext = normalize_ext(if !item.ext.is_empty() {
            &item.ext
        } else {
            item.name.rsplit_once('.').map(|(_, e)| e).unwrap_or("bin")
        });
        let media_kind = AssetMediaKind::detect(&item.data, &norm_ext);

        let data = if opts.repack_png_bmp && !item.data.is_empty() {
            match media_kind {
                AssetMediaKind::Png => {
                    match repack_png_lossless(&item.data, opts.strip_png_metadata) {
                        Ok((repacked, mut stat)) => {
                            stat.bin_item_id = orig_id;
                            bytes_saved_repack =
                                bytes_saved_repack.saturating_add(stat.bytes_saved as u64);
                            repack_stats.push(stat);
                            repacked
                        }
                        Err(_) => item.data.clone(),
                    }
                }
                AssetMediaKind::Bmp => match trim_bmp_trailing_slack(&item.data) {
                    Ok((trimmed, mut stat)) => {
                        stat.bin_item_id = orig_id;
                        bytes_saved_repack =
                            bytes_saved_repack.saturating_add(stat.bytes_saved as u64);
                        repack_stats.push(stat);
                        trimmed
                    }
                    Err(_) => item.data.clone(),
                },
                _ => item.data.clone(),
            }
        } else {
            item.data.clone()
        };

        working_items.push((orig_id, item.name.clone(), norm_ext, data, media_kind));
    }

    // Step 2: Group by SHA-256 content digest.
    for (orig_id, orig_name, norm_ext, data, media_kind) in working_items {
        let digest = sha256_digest(&data);
        let stem = bin_stem_for_item(orig_id, &orig_name);
        let full_name = if orig_name.is_empty() {
            format!("BIN{orig_id:04X}.{norm_ext}")
        } else {
            orig_name.clone()
        };

        if let Some(&gidx) = hash_to_group.get(&digest) {
            duplicates_collapsed += 1;
            bytes_saved_dedup = bytes_saved_dedup.saturating_add(data.len() as u64);
            let grp = &mut groups[gidx];
            grp.merged_from_ids.push(orig_id);
            grp.old_stems.push(stem);
            grp.old_names.push(full_name);
        } else {
            let gidx = groups.len();
            hash_to_group.insert(digest, gidx);
            groups.push(CanonicalGroup {
                sha256_hex: hex_encode(&digest),
                final_id: orig_id,
                ext: norm_ext,
                data,
                media_kind,
                merged_from_ids: vec![orig_id],
                old_stems: vec![stem],
                old_names: vec![full_name.clone()],
                first_original_name: full_name,
            });
        }
    }

    // Step 3: Assign final canonical IDs and build id_remap & name_remap tables.
    let mut id_remap: BTreeMap<u16, u16> = BTreeMap::new();
    let mut name_remap: BTreeMap<String, String> = BTreeMap::new();
    let mut new_bin_data: Vec<BinDataItem> = Vec::with_capacity(groups.len());
    let mut canonical_assets: Vec<CanonicalAssetInfo> = Vec::with_capacity(groups.len());

    for (idx, grp) in groups.into_iter().enumerate() {
        let final_id = if opts.compact_ids {
            (idx + 1) as u16
        } else {
            grp.final_id
        };
        let canonical_stem = format!("BIN{final_id:04X}");
        let canonical_name = if opts.normalize_bin_names || grp.first_original_name.is_empty() {
            format!("{canonical_stem}.{}", grp.ext)
        } else {
            grp.first_original_name.clone()
        };
        let canonical_xml_stem = canonical_name
            .rsplit_once('.')
            .map(|(s, _)| s.to_string())
            .unwrap_or_else(|| canonical_stem.clone());

        for &old_id in &grp.merged_from_ids {
            id_remap.insert(old_id, final_id);
            let old_bin_stem = format!("BIN{old_id:04X}");
            if old_bin_stem != canonical_xml_stem {
                name_remap.insert(old_bin_stem, canonical_xml_stem.clone());
            }
            let old_img_stem = format!("image{old_id}");
            if old_img_stem != canonical_xml_stem {
                name_remap.insert(old_img_stem, canonical_xml_stem.clone());
            }
            let old_num = old_id.to_string();
            let new_num = final_id.to_string();
            if old_num != new_num {
                name_remap.insert(old_num, new_num);
            }
        }
        for old_stem in &grp.old_stems {
            if old_stem != &canonical_xml_stem {
                name_remap.insert(old_stem.clone(), canonical_xml_stem.clone());
            }
        }
        for old_name in &grp.old_names {
            if old_name != &canonical_name {
                name_remap.insert(old_name.clone(), canonical_name.clone());
            }
        }

        let byte_len = grp.data.len() as u64;
        canonical_assets.push(CanonicalAssetInfo {
            id: final_id,
            name: canonical_name.clone(),
            ext: grp.ext.clone(),
            sha256: grp.sha256_hex,
            byte_len,
            media_kind: grp.media_kind,
            merged_from_ids: grp.merged_from_ids,
            reference_count: 0,
        });

        new_bin_data.push(BinDataItem {
            id: final_id,
            name: canonical_name,
            ext: grp.ext,
            data: grp.data,
        });
    }

    let bytes_after: u64 = new_bin_data.iter().map(|b| b.data.len() as u64).sum();
    let assets_after = new_bin_data.len();
    *bin_data = new_bin_data;

    Ok(AssetDedupReport {
        assets_before,
        assets_after,
        duplicates_collapsed,
        unreferenced_pruned,
        bytes_before,
        bytes_after,
        bytes_saved_dedup,
        bytes_saved_repack,
        id_remap,
        name_remap,
        references_rewritten: 0,
        rewritten_by_kind: BTreeMap::new(),
        canonical_assets,
        repack_stats,
    })
}

fn sync_rich_bin_data(
    rich_bin_data: &mut Vec<RichBinDataItem>,
    canonical_items: &[BinDataItem],
    id_remap: &BTreeMap<u16, u16>,
) {
    if rich_bin_data.is_empty() {
        return;
    }

    // Index existing rich metadata by their remapped canonical ID (keeping first metadata record).
    let mut meta_by_new_id: BTreeMap<u16, RichBinDataItem> = BTreeMap::new();
    for (idx, rb) in rich_bin_data.iter().enumerate() {
        let old_id = if rb.id > 0 { rb.id } else { (idx + 1) as u16 };
        if let Some(&new_id) = id_remap.get(&old_id) {
            meta_by_new_id.entry(new_id).or_insert_with(|| rb.clone());
        }
    }

    let mut updated = Vec::with_capacity(canonical_items.len());
    for item in canonical_items {
        let mut rb = meta_by_new_id.remove(&item.id).unwrap_or_default();
        rb.id = item.id;
        rb.storage_id = item.id;
        rb.extension = item.ext.clone();
        rb.bytes = BinDataBytes::Loaded(item.data.clone());
        updated.push(rb);
    }
    *rich_bin_data = updated;
}

fn collect_xml_referenced_bin_ids(lossless: &DocumentLossless, out_ids: &mut BTreeSet<u16>) {
    let mut name_to_id: BTreeMap<String, u16> = BTreeMap::new();
    for item in &lossless.document.doc_info.bin_data {
        let stem = bin_stem_for_item(item.id, &item.name);
        name_to_id.insert(stem, item.id);
        name_to_id.insert(format!("BIN{:04X}", item.id), item.id);
        name_to_id.insert(format!("image{}", item.id), item.id);
        name_to_id.insert(item.id.to_string(), item.id);
        if !item.name.is_empty() {
            name_to_id.insert(item.name.clone(), item.id);
        }
    }

    for elem in &lossless.preservation.unknown_xml_elements {
        for (k, v) in &elem.attributes {
            if (k == "binaryItemIDRef" || k == "binItemIDRef")
                && let Some(&id) = name_to_id.get(v.as_str())
            {
                out_ids.insert(id);
            }
        }
        for (name, &id) in &name_to_id {
            if elem.raw_xml.contains(name.as_str()) {
                out_ids.insert(id);
            }
        }
    }
    for (k, v) in &lossless.preservation.unknown_xml_attrs {
        if (k == "binaryItemIDRef" || k == "binItemIDRef")
            && let Some(&id) = name_to_id.get(v.as_str())
        {
            out_ids.insert(id);
        }
    }
}

fn normalize_ext(raw: &str) -> String {
    let clean = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if clean.is_empty() {
        "bin".to_string()
    } else {
        clean
    }
}

fn bin_stem_for_item(id: u16, name: &str) -> String {
    if name.is_empty() {
        format!("BIN{id:04X}")
    } else {
        name.rsplit_once('.')
            .map(|(s, _)| s.to_string())
            .unwrap_or_else(|| name.to_string())
    }
}

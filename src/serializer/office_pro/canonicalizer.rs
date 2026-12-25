//! Deterministic Canonical Document Normalizer (`Document`, HWPX, and HWP 5.0).
//!
//! Normalizes semantically identical documents into a single diff-friendly canonical form so
//! that independent edits, style duplication, permuted style/BinData registries, and ephemeral
//! editor noise (timestamps, caret positions, `PARA_LINE_SEG` caches, random paragraph/table IDs)
//! all converge to **byte-identical** canonical IR, HWPX, HWP5, and SHA-256 hashes.
//!
//! 100% clean-room, WASM-safe, and deterministic (zero `SystemTime::now()` calls).

use crate::error::Result;
use crate::model::cascade::{CompactionReport, compact_doc_info};
use crate::model::{
    BinDataItem, BorderFill, CharShape, Document, DocumentFormat, DocumentLossless,
    DocumentVersion, FontFace, InlineControl, ParaShape, Paragraph, Run, StyleDef, sha256_digest,
};
use crate::parser::hwp5::parse_hwp5;
use crate::parser::hwpx::parse_hwpx;
use crate::serializer::hwp5::{Hwp5SerializeOptions, serialize_hwp5_with_options};
use crate::serializer::hwpx::{HwpxSerializeOptions, serialize_hwpx_with_options};
use crate::serializer::pro::ast_codec::{H2astOptions, encode_value_binary};
use crate::serializer::pro::hex_encode_32;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Configuration knobs for deterministic canonical normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalizeOptions {
    /// Strip ephemeral timestamps (`summary.created`, `summary.modified`, lossless dates/revisions).
    pub strip_timestamps: bool,
    /// Strip ephemeral caret positions, `Paragraph.line_segs` caches, and normalize `Paragraph.id`/`Table.id`.
    pub strip_caret_and_layout_cache: bool,
    /// Normalize `Document.format` -> `Synthetic` and `Document.version` -> canonical default.
    pub normalize_format_and_version: bool,
    /// Clear `Document.unsupported_elements` noise.
    pub strip_unsupported_elements: bool,
    /// Compact unused/duplicate styles via [`compact_doc_info`] and canonically sort non-zero style entries.
    pub compact_styles: bool,
    /// Compact and canonically sort `DocInfo.fonts` (remapping `CharShape.font_ids`).
    pub compact_fonts: bool,
    /// Deduplicate, prune unreferenced, and SHA-256-sort `DocInfo.bin_data` entries (`BIN0001.<ext>`, ...).
    pub deduplicate_and_sort_bin_data: bool,
    /// Merge adjacent plain-text runs sharing the same `char_shape_id` and drop empty no-control runs.
    pub merge_adjacent_runs: bool,
}

impl Default for CanonicalizeOptions {
    fn default() -> Self {
        Self {
            strip_timestamps: true,
            strip_caret_and_layout_cache: true,
            normalize_format_and_version: true,
            strip_unsupported_elements: true,
            compact_styles: true,
            compact_fonts: true,
            deduplicate_and_sort_bin_data: true,
            merge_adjacent_runs: true,
        }
    }
}

/// Summary report returned by canonical normalization passes.
#[derive(Debug, Clone)]
pub struct CanonicalizationReport {
    /// Report from [`compact_doc_info`] style garbage-collection & deduplication.
    pub compaction: CompactionReport,
    pub fonts_before: usize,
    pub fonts_after: usize,
    pub styles_before: usize,
    pub styles_after: usize,
    pub bin_data_before: usize,
    pub bin_data_after: usize,
    pub merged_runs: usize,
    pub removed_empty_runs: usize,
    pub stripped_line_segs: usize,
    pub ephemeral_fields_stripped: usize,
    /// Deterministic SHA-256 of the canonicalized `Document` (`H2AST` uncompressed representation).
    pub canonical_sha256: [u8; 32],
    /// Lowercase 64-character hex string of `canonical_sha256`.
    pub canonical_sha256_hex: String,
}

/// Produce a canonical normalized copy of `doc` with default [`CanonicalizeOptions`].
pub fn canonicalize_document(doc: &Document) -> Document {
    canonicalize_document_with_options(doc, &CanonicalizeOptions::default()).0
}

/// Produce a canonical normalized copy of `doc` along with its [`CanonicalizationReport`].
pub fn canonicalize_document_with_options(
    doc: &Document,
    opts: &CanonicalizeOptions,
) -> (Document, CanonicalizationReport) {
    let mut out = doc.clone();
    let report = canonicalize_document_in_place(&mut out, opts);
    (out, report)
}

/// Normalize `doc` in-place according to `opts`, returning a structured [`CanonicalizationReport`].
pub fn canonicalize_document_in_place(
    doc: &mut Document,
    opts: &CanonicalizeOptions,
) -> CanonicalizationReport {
    let fonts_before = doc.doc_info.fonts.len();
    let styles_before = doc.doc_info.styles.len();
    let bin_data_before = doc.doc_info.bin_data.len();

    let mut ephemeral_fields_stripped = 0usize;
    let mut stripped_line_segs = 0usize;
    let mut merged_runs = 0usize;
    let mut removed_empty_runs = 0usize;

    // 1. Strip ephemeral timestamps & provenance/format noise.
    if opts.strip_timestamps {
        if !doc.summary.created.is_empty() {
            doc.summary.created.clear();
            ephemeral_fields_stripped += 1;
        }
        if !doc.summary.modified.is_empty() {
            doc.summary.modified.clear();
            ephemeral_fields_stripped += 1;
        }
    }

    if opts.normalize_format_and_version {
        if doc.format != DocumentFormat::Synthetic {
            doc.format = DocumentFormat::Synthetic;
            ephemeral_fields_stripped += 1;
        }
        let default_ver = DocumentVersion::default();
        if doc.version != default_ver {
            doc.version = default_ver;
            ephemeral_fields_stripped += 1;
        }
    }

    if opts.strip_unsupported_elements && !doc.unsupported_elements.is_empty() {
        ephemeral_fields_stripped += doc.unsupported_elements.len();
        doc.unsupported_elements.clear();
    }

    // Ensure at least one section exists and section indices are canonical `0..N`.
    for (idx, sec) in doc.sections.iter_mut().enumerate() {
        sec.index = idx;
    }

    // 2. Normalize runs, strip `line_segs`, normalize `Paragraph.id` and `Table.id`.
    let mut next_table_id = 1u32;
    for sec in &mut doc.sections {
        normalize_paragraph_slice(
            &mut sec.paragraphs,
            opts,
            &mut next_table_id,
            &mut stripped_line_segs,
            &mut merged_runs,
            &mut removed_empty_runs,
        );
        for hf in &mut sec.headers {
            normalize_paragraph_slice(
                &mut hf.paragraphs,
                opts,
                &mut next_table_id,
                &mut stripped_line_segs,
                &mut merged_runs,
                &mut removed_empty_runs,
            );
        }
        for hf in &mut sec.footers {
            normalize_paragraph_slice(
                &mut hf.paragraphs,
                opts,
                &mut next_table_id,
                &mut stripped_line_segs,
                &mut merged_runs,
                &mut removed_empty_runs,
            );
        }
        for mp in &mut sec.master_pages {
            normalize_paragraph_slice(
                &mut mp.paragraphs,
                opts,
                &mut next_table_id,
                &mut stripped_line_segs,
                &mut merged_runs,
                &mut removed_empty_runs,
            );
        }
    }

    // 3. Deduplicate, prune unreferenced, and content-sort `BinData`.
    if opts.deduplicate_and_sort_bin_data {
        canonicalize_bin_data(doc);
    }

    // 4. Normalize raw wire-cache blobs on DocInfo entries before style compaction so
    //    semantically identical entries coalesce regardless of parser origin.
    if opts.compact_styles {
        for f in &mut doc.doc_info.fonts {
            if f.raw_data.take().is_some() {
                ephemeral_fields_stripped += 1;
            }
        }
        for cs in &mut doc.doc_info.char_shapes {
            if cs.raw_data.take().is_some() {
                ephemeral_fields_stripped += 1;
            }
            cs.raw_attr = cs.encode_hwp5_attr();
        }
        for ps in &mut doc.doc_info.para_shapes {
            if ps.raw_data.take().is_some() {
                ephemeral_fields_stripped += 1;
            }
            ps.raw_attrs = ps.encode_hwp5_attrs();
        }
    }

    // 5. Compact unused/duplicate styles via `model::cascade::compact_doc_info`.
    let compaction = if opts.compact_styles {
        // First prune unreferenced non-zero StyleDefs so unused styles don't keep
        // dead CharShape/ParaShape entries alive inside `compact_doc_info`!
        canonicalize_styles(doc);

        let report = compact_doc_info(doc);

        // Compact & canonically sort live fonts (remapping `CharShape.font_ids`), then
        // re-compact & canonically sort BorderFills, ParaShapes, CharShapes so order
        // differences in the input tables converge to identical IDs!
        if opts.compact_fonts {
            canonicalize_fonts(doc);
        }
        canonical_sort_style_tables(doc);
        report
    } else {
        if opts.compact_fonts {
            canonicalize_fonts(doc);
        }
        CompactionReport {
            char_shapes_before: doc.doc_info.char_shapes.len(),
            char_shapes_after: doc.doc_info.char_shapes.len(),
            para_shapes_before: doc.doc_info.para_shapes.len(),
            para_shapes_after: doc.doc_info.para_shapes.len(),
            border_fills_before: doc.doc_info.border_fills.len(),
            border_fills_after: doc.doc_info.border_fills.len(),
            ..CompactionReport::default()
        }
    };

    // 5b. Coalesce adjacent runs again after style IDs have been deduplicated and canonically
    //     sorted so runs that previously pointed at duplicate CharShape IDs now merge cleanly!
    if opts.merge_adjacent_runs {
        let mut dummy_tbl_id = 1u32;
        let mut dummy_segs = 0usize;
        let merge_only_opts = CanonicalizeOptions {
            strip_caret_and_layout_cache: false,
            merge_adjacent_runs: true,
            ..*opts
        };
        for sec in &mut doc.sections {
            normalize_paragraph_slice(
                &mut sec.paragraphs,
                &merge_only_opts,
                &mut dummy_tbl_id,
                &mut dummy_segs,
                &mut merged_runs,
                &mut removed_empty_runs,
            );
            for hf in &mut sec.headers {
                normalize_paragraph_slice(
                    &mut hf.paragraphs,
                    &merge_only_opts,
                    &mut dummy_tbl_id,
                    &mut dummy_segs,
                    &mut merged_runs,
                    &mut removed_empty_runs,
                );
            }
            for hf in &mut sec.footers {
                normalize_paragraph_slice(
                    &mut hf.paragraphs,
                    &merge_only_opts,
                    &mut dummy_tbl_id,
                    &mut dummy_segs,
                    &mut merged_runs,
                    &mut removed_empty_runs,
                );
            }
            for mp in &mut sec.master_pages {
                normalize_paragraph_slice(
                    &mut mp.paragraphs,
                    &merge_only_opts,
                    &mut dummy_tbl_id,
                    &mut dummy_segs,
                    &mut merged_runs,
                    &mut removed_empty_runs,
                );
            }
        }
    }

    // 6. Compute canonical SHA-256 over the deterministic uncompressed H2AST encoding.
    let canonical_sha256 = document_exact_sha256(doc);
    let canonical_sha256_hex = hex_encode_32(&canonical_sha256);

    CanonicalizationReport {
        compaction,
        fonts_before,
        fonts_after: doc.doc_info.fonts.len(),
        styles_before,
        styles_after: doc.doc_info.styles.len(),
        bin_data_before,
        bin_data_after: doc.doc_info.bin_data.len(),
        merged_runs,
        removed_empty_runs,
        stripped_line_segs,
        ephemeral_fields_stripped,
        canonical_sha256,
        canonical_sha256_hex,
    }
}

/// Canonicalize a complete [`DocumentLossless`] envelope, stripping ephemeral caret positions,
/// preview caches, OLE timestamps, and raw wire caches while normalizing the inner [`Document`].
pub fn canonicalize_lossless(
    lossless: &DocumentLossless,
    opts: &CanonicalizeOptions,
) -> (DocumentLossless, CanonicalizationReport) {
    let mut out = lossless.clone();
    let mut report = canonicalize_document_in_place(&mut out.document, opts);

    if opts.strip_caret_and_layout_cache {
        if out.doc_properties.caret_list_id != 0
            || out.doc_properties.caret_para_id != 0
            || out.doc_properties.caret_char_pos != 0
        {
            out.doc_properties.caret_list_id = 0;
            out.doc_properties.caret_para_id = 0;
            out.doc_properties.caret_char_pos = 0;
            report.ephemeral_fields_stripped += 1;
        }
        if out.doc_properties.raw_data.take().is_some() {
            report.ephemeral_fields_stripped += 1;
        }
        out.doc_properties.section_count = out.document.sections.len().max(1) as u16;
        if out.preview.take().is_some() {
            report.ephemeral_fields_stripped += 1;
        }
    }

    if opts.strip_timestamps {
        for field in [
            &mut out.summary_info.created,
            &mut out.summary_info.modified,
            &mut out.summary_info.date,
            &mut out.summary_info.last_saved_by,
            &mut out.summary_info.revision,
        ] {
            if !field.is_empty() {
                field.clear();
                report.ephemeral_fields_stripped += 1;
            }
        }
        if out.summary_info.raw_ole_props.take().is_some() {
            report.ephemeral_fields_stripped += 1;
        }
    }

    out.file_header.version = out.document.version;
    out.file_header.raw_data = None;
    (out, report)
}

/// Compute the deterministic canonical SHA-256 digest of `doc` (after canonical normalization).
///
/// Two semantically identical documents produce the exact same `[u8; 32]` digest.
pub fn canonical_document_hash(doc: &Document) -> [u8; 32] {
    let canon = canonicalize_document(doc);
    document_exact_sha256(&canon)
}

/// Compute the 64-char lowercase hexadecimal canonical SHA-256 digest of `doc`.
pub fn canonical_document_hash_hex(doc: &Document) -> String {
    hex_encode_32(&canonical_document_hash(doc))
}

/// Compute the deterministic exact-state SHA-256 digest of `doc` WITHOUT modifying or
/// normalizing it (used for exact patch preconditions and canonical hashing).
pub(crate) fn document_exact_sha256(doc: &Document) -> [u8; 32] {
    let bytes = encode_value_binary(doc, &H2astOptions { compress: false })
        .unwrap_or_else(|_| serde_json::to_vec(doc).unwrap_or_default());
    sha256_digest(&bytes)
}

/// Canonicalize `doc` and serialize it to a deterministic, KS X 6101-valid HWPX ZIP archive.
pub fn canonicalize_to_hwpx(doc: &Document) -> Result<Vec<u8>> {
    Ok(canonicalize_to_hwpx_with_options(doc, &CanonicalizeOptions::default())?.0)
}

/// Canonicalize `doc` with explicit options and serialize it to a deterministic HWPX archive.
pub fn canonicalize_to_hwpx_with_options(
    doc: &Document,
    opts: &CanonicalizeOptions,
) -> Result<(Vec<u8>, CanonicalizationReport)> {
    let (canon, report) = canonicalize_document_with_options(doc, opts);
    let hwpx_opts = HwpxSerializeOptions {
        emit_manifest: false,
        emit_settings: true, // emits deterministic zeroed CaretPosition(0,0,0) matching content.hpf
        emit_preview: false,
        preserve_unknown: false,
    };
    let bytes = serialize_hwpx_with_options(&canon, &hwpx_opts)?;
    Ok((bytes, report))
}

/// Parse an HWPX byte slice, normalize it canonically, and re-serialize a canonical HWPX archive.
pub fn canonicalize_hwpx_bytes(hwpx_bytes: &[u8]) -> Result<(Vec<u8>, CanonicalizationReport)> {
    let doc = parse_hwpx(hwpx_bytes)?;
    canonicalize_to_hwpx_with_options(&doc, &CanonicalizeOptions::default())
}

/// Canonicalize `doc` and serialize it to a deterministic HWP 5.0 OLE2 archive.
pub fn canonicalize_to_hwp5(doc: &Document) -> Result<Vec<u8>> {
    Ok(canonicalize_to_hwp5_with_options(doc, &CanonicalizeOptions::default())?.0)
}

/// Canonicalize `doc` with explicit options and serialize it to a deterministic HWP 5.0 archive.
pub fn canonicalize_to_hwp5_with_options(
    doc: &Document,
    opts: &CanonicalizeOptions,
) -> Result<(Vec<u8>, CanonicalizationReport)> {
    let (canon, report) = canonicalize_document_with_options(doc, opts);
    let hwp5_opts = Hwp5SerializeOptions {
        compress: true,
        distribution: false,
        emit_summary_info: true,
        emit_preview_text: false,
        emit_contract_streams: true,
        use_seals: false,
        version_override: Some(DocumentVersion::default()),
    };
    let bytes = serialize_hwp5_with_options(&canon, &hwp5_opts)?;
    Ok((bytes, report))
}

/// Parse an HWP 5.0 byte slice, normalize it canonically, and re-serialize a canonical HWP 5.0 archive.
pub fn canonicalize_hwp5_bytes(hwp5_bytes: &[u8]) -> Result<(Vec<u8>, CanonicalizationReport)> {
    let doc = parse_hwp5(hwp5_bytes)?;
    canonicalize_to_hwp5_with_options(&doc, &CanonicalizeOptions::default())
}

// ── Internal Canonicalization Passes ────────────────────────────────────────

fn normalize_paragraph_slice(
    paragraphs: &mut [Paragraph],
    opts: &CanonicalizeOptions,
    next_table_id: &mut u32,
    stripped_line_segs: &mut usize,
    merged_runs: &mut usize,
    removed_empty_runs: &mut usize,
) {
    for (idx, para) in paragraphs.iter_mut().enumerate() {
        if opts.strip_caret_and_layout_cache {
            para.id = idx as u32;
            if !para.line_segs.is_empty() {
                *stripped_line_segs += para.line_segs.len();
                para.line_segs.clear();
            }
        }

        // Recurse into nested paragraph containers first.
        for run in &mut para.runs {
            if let Some(ctrl) = &mut run.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        if opts.strip_caret_and_layout_cache {
                            tbl.id = *next_table_id;
                            *next_table_id = next_table_id.saturating_add(1);
                        }
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                normalize_paragraph_slice(
                                    &mut cell.paragraphs,
                                    opts,
                                    next_table_id,
                                    stripped_line_segs,
                                    merged_runs,
                                    removed_empty_runs,
                                );
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        normalize_paragraph_slice(
                            &mut tb.paragraphs,
                            opts,
                            next_table_id,
                            stripped_line_segs,
                            merged_runs,
                            removed_empty_runs,
                        );
                    }
                    InlineControl::Shape(sh) => {
                        normalize_paragraph_slice(
                            &mut sh.paragraphs,
                            opts,
                            next_table_id,
                            stripped_line_segs,
                            merged_runs,
                            removed_empty_runs,
                        );
                    }
                    InlineControl::Footnote(fn_obj) => {
                        normalize_paragraph_slice(
                            &mut fn_obj.paragraphs,
                            opts,
                            next_table_id,
                            stripped_line_segs,
                            merged_runs,
                            removed_empty_runs,
                        );
                    }
                    _ => {}
                }
            }
        }

        if opts.merge_adjacent_runs {
            coalesce_paragraph_runs(&mut para.runs, merged_runs, removed_empty_runs);
        }
    }
}

fn coalesce_paragraph_runs(
    runs: &mut Vec<Run>,
    merged_runs: &mut usize,
    removed_empty_runs: &mut usize,
) {
    if runs.is_empty() {
        return;
    }
    let mut out: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        if run.control.is_none() && run.text.is_empty() {
            *removed_empty_runs += 1;
            continue;
        }
        if run.control.is_none()
            && let Some(prev) = out.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == run.char_shape_id
        {
            prev.text.push_str(&run.text);
            *merged_runs += 1;
            continue;
        }
        out.push(run);
    }
    *runs = out;
}

/// Prune unreferenced `BinData`, deduplicate identical byte payloads by SHA-256,
/// sort deterministically by `(sha256, normalized_ext)`, assign canonical IDs `1..=N`
/// and filenames `BIN0001.<ext>`, and remap all `PictureObject` / `EmfObject` IDs.
fn canonicalize_bin_data(doc: &mut Document) {
    let mut live_ids: BTreeSet<u16> = BTreeSet::new();
    collect_live_bin_ids(doc, &mut live_ids);

    if doc.doc_info.bin_data.is_empty() {
        return;
    }

    // Build lookup by item.id (or 1-based positional fallback).
    let mut old_by_id: BTreeMap<u16, &BinDataItem> = BTreeMap::new();
    for (idx, item) in doc.doc_info.bin_data.iter().enumerate() {
        let effective_id = if item.id > 0 {
            item.id
        } else {
            (idx + 1) as u16
        };
        old_by_id.entry(effective_id).or_insert(item);
    }

    struct BinGroup {
        data: Vec<u8>,
        old_ids: Vec<u16>,
    }

    // Group live BinData by canonical content key `(sha256, normalized_ext)`.
    // BTreeMap guarantees deterministic sorted ordering!
    let mut canonical_groups: BTreeMap<([u8; 32], String), BinGroup> = BTreeMap::new();
    for (&old_id, item) in &old_by_id {
        if !live_ids.contains(&old_id) {
            continue;
        }
        let ext = normalize_bin_ext(item);
        let digest = sha256_digest(&item.data);
        canonical_groups
            .entry((digest, ext))
            .or_insert_with(|| BinGroup {
                data: item.data.clone(),
                old_ids: Vec::new(),
            })
            .old_ids
            .push(old_id);
    }

    let mut new_bin_data: Vec<BinDataItem> = Vec::with_capacity(canonical_groups.len());
    let mut remap: HashMap<u16, u16> = HashMap::new();

    for ((_, ext), group) in canonical_groups {
        let new_id = (new_bin_data.len() + 1) as u16;
        let name = format!("BIN{new_id:04X}.{ext}");
        new_bin_data.push(BinDataItem {
            id: new_id,
            name,
            ext,
            data: group.data,
        });
        for old_id in group.old_ids {
            remap.insert(old_id, new_id);
        }
    }

    doc.doc_info.bin_data = new_bin_data;
    remap_bin_ids(doc, &remap);
}

fn normalize_bin_ext(item: &BinDataItem) -> String {
    let raw = item.ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if !raw.is_empty() && raw != "bin" {
        if raw == "jpg" {
            "jpeg".to_string()
        } else {
            raw
        }
    } else if item
        .data
        .starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
    {
        "png".to_string()
    } else if item.data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpeg".to_string()
    } else if item.data.starts_with(b"GIF87a") || item.data.starts_with(b"GIF89a") {
        "gif".to_string()
    } else if item.data.starts_with(b"BM") {
        "bmp".to_string()
    } else if !raw.is_empty() {
        raw
    } else {
        "bin".to_string()
    }
}

fn collect_live_bin_ids(doc: &Document, out: &mut BTreeSet<u16>) {
    for sec in &doc.sections {
        collect_bin_ids_in_paras(&sec.paragraphs, out);
        for hf in &sec.headers {
            collect_bin_ids_in_paras(&hf.paragraphs, out);
        }
        for hf in &sec.footers {
            collect_bin_ids_in_paras(&hf.paragraphs, out);
        }
        for mp in &sec.master_pages {
            collect_bin_ids_in_paras(&mp.paragraphs, out);
        }
    }
}

fn collect_bin_ids_in_paras(paras: &[Paragraph], out: &mut BTreeSet<u16>) {
    for p in paras {
        for r in &p.runs {
            if let Some(ctrl) = &r.control {
                match ctrl {
                    InlineControl::Picture(pic) => {
                        out.insert(pic.bin_item_id);
                    }
                    InlineControl::Emf(emf) => {
                        out.insert(emf.bin_item_id);
                    }
                    InlineControl::Table(tbl) => {
                        for row in &tbl.rows {
                            for cell in &row.cells {
                                collect_bin_ids_in_paras(&cell.paragraphs, out);
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => collect_bin_ids_in_paras(&tb.paragraphs, out),
                    InlineControl::Shape(sh) => collect_bin_ids_in_paras(&sh.paragraphs, out),
                    InlineControl::Footnote(fn_obj) => {
                        collect_bin_ids_in_paras(&fn_obj.paragraphs, out);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn remap_bin_ids(doc: &mut Document, remap: &HashMap<u16, u16>) {
    for sec in &mut doc.sections {
        remap_bin_ids_in_paras(&mut sec.paragraphs, remap);
        for hf in &mut sec.headers {
            remap_bin_ids_in_paras(&mut hf.paragraphs, remap);
        }
        for hf in &mut sec.footers {
            remap_bin_ids_in_paras(&mut hf.paragraphs, remap);
        }
        for mp in &mut sec.master_pages {
            remap_bin_ids_in_paras(&mut mp.paragraphs, remap);
        }
    }
}

fn remap_bin_ids_in_paras(paras: &mut [Paragraph], remap: &HashMap<u16, u16>) {
    for p in paras {
        for r in &mut p.runs {
            if let Some(ctrl) = &mut r.control {
                match ctrl {
                    InlineControl::Picture(pic) => {
                        if let Some(&new_id) = remap.get(&pic.bin_item_id) {
                            pic.bin_item_id = new_id;
                        }
                    }
                    InlineControl::Emf(emf) => {
                        if let Some(&new_id) = remap.get(&emf.bin_item_id) {
                            emf.bin_item_id = new_id;
                        }
                    }
                    InlineControl::Table(tbl) => {
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                remap_bin_ids_in_paras(&mut cell.paragraphs, remap);
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => remap_bin_ids_in_paras(&mut tb.paragraphs, remap),
                    InlineControl::Shape(sh) => remap_bin_ids_in_paras(&mut sh.paragraphs, remap),
                    InlineControl::Footnote(fn_obj) => {
                        remap_bin_ids_in_paras(&mut fn_obj.paragraphs, remap);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Prune unreferenced non-zero `StyleDef`s, deduplicate identical definitions, sort non-zero
/// styles deterministically, and remap `Paragraph.style_id`.
fn canonicalize_styles(doc: &mut Document) {
    let mut live_style_ids: BTreeSet<u16> = BTreeSet::new();
    live_style_ids.insert(0);
    for sec in &doc.sections {
        collect_style_ids_in_paras(&sec.paragraphs, &mut live_style_ids);
        for hf in &sec.headers {
            collect_style_ids_in_paras(&hf.paragraphs, &mut live_style_ids);
        }
        for hf in &sec.footers {
            collect_style_ids_in_paras(&hf.paragraphs, &mut live_style_ids);
        }
        for mp in &sec.master_pages {
            collect_style_ids_in_paras(&mp.paragraphs, &mut live_style_ids);
        }
    }

    let mut zero_style: Option<StyleDef> = None;
    let mut non_zero: Vec<StyleDef> = Vec::new();
    for st in &doc.doc_info.styles {
        if st.id == 0 && zero_style.is_none() {
            zero_style = Some(st.clone());
        } else if live_style_ids.contains(&st.id) {
            non_zero.push(st.clone());
        }
    }

    non_zero.sort_by(|a, b| {
        (
            a.name.as_str(),
            a.english_name.as_str(),
            a.para_shape_id,
            a.char_shape_id,
        )
            .cmp(&(
                b.name.as_str(),
                b.english_name.as_str(),
                b.para_shape_id,
                b.char_shape_id,
            ))
    });

    let mut out_styles: Vec<StyleDef> = Vec::new();
    let mut remap: HashMap<u16, u16> = HashMap::new();
    if let Some(mut z) = zero_style {
        z.id = 0;
        out_styles.push(z);
        remap.insert(0, 0);
    }

    for mut st in non_zero {
        let old_id = st.id;
        if let Some(existing) = out_styles.iter().find(|e| {
            e.name == st.name
                && e.english_name == st.english_name
                && e.para_shape_id == st.para_shape_id
                && e.char_shape_id == st.char_shape_id
        }) {
            remap.insert(old_id, existing.id);
            continue;
        }
        let new_id = out_styles.len() as u16;
        st.id = new_id;
        out_styles.push(st);
        remap.insert(old_id, new_id);
    }

    if !out_styles.is_empty() {
        doc.doc_info.styles = out_styles;
        for sec in &mut doc.sections {
            remap_style_ids_in_paras(&mut sec.paragraphs, &remap);
            for hf in &mut sec.headers {
                remap_style_ids_in_paras(&mut hf.paragraphs, &remap);
            }
            for hf in &mut sec.footers {
                remap_style_ids_in_paras(&mut hf.paragraphs, &remap);
            }
            for mp in &mut sec.master_pages {
                remap_style_ids_in_paras(&mut mp.paragraphs, &remap);
            }
        }
    }
}

fn collect_style_ids_in_paras(paras: &[Paragraph], out: &mut BTreeSet<u16>) {
    for p in paras {
        out.insert(p.style_id);
        for r in &p.runs {
            if let Some(ctrl) = &r.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        for row in &tbl.rows {
                            for cell in &row.cells {
                                collect_style_ids_in_paras(&cell.paragraphs, out);
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => collect_style_ids_in_paras(&tb.paragraphs, out),
                    InlineControl::Shape(sh) => collect_style_ids_in_paras(&sh.paragraphs, out),
                    InlineControl::Footnote(fn_obj) => {
                        collect_style_ids_in_paras(&fn_obj.paragraphs, out);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn remap_style_ids_in_paras(paras: &mut [Paragraph], remap: &HashMap<u16, u16>) {
    for p in paras {
        if let Some(&new_id) = remap.get(&p.style_id) {
            p.style_id = new_id;
        }
        for r in &mut p.runs {
            if let Some(ctrl) = &mut r.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                remap_style_ids_in_paras(&mut cell.paragraphs, remap);
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        remap_style_ids_in_paras(&mut tb.paragraphs, remap)
                    }
                    InlineControl::Shape(sh) => remap_style_ids_in_paras(&mut sh.paragraphs, remap),
                    InlineControl::Footnote(fn_obj) => {
                        remap_style_ids_in_paras(&mut fn_obj.paragraphs, remap);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Deduplicate and canonically sort live fonts (keeping slot 0 pinned if it exists),
/// remapping every `CharShape.font_ids[0..7]` cleanly.
fn canonicalize_fonts(doc: &mut Document) {
    if doc.doc_info.fonts.is_empty() {
        return;
    }

    let mut live_fonts: BTreeSet<u16> = BTreeSet::new();
    live_fonts.insert(0);
    for cs in &doc.doc_info.char_shapes {
        for &fid in &cs.font_ids {
            live_fonts.insert(fid);
        }
    }

    // Collect live fonts; keep ID 0 pinned when referenced, sort non-zero fonts by canonical key.
    let mut zero_font: Option<FontFace> = None;
    let mut non_zero: Vec<FontFace> = Vec::new();

    for (idx, f) in doc.doc_info.fonts.iter().enumerate() {
        let mut cleaned = f.clone();
        cleaned.raw_data = None;
        let eff_id = if f.id == 0 && idx == 0 { 0 } else { f.id };
        if eff_id == 0 && zero_font.is_none() {
            zero_font = Some(cleaned);
        } else if live_fonts.contains(&eff_id) {
            non_zero.push(cleaned);
        }
    }

    non_zero.sort_by_key(font_canonical_key);

    let mut out_fonts: Vec<FontFace> = Vec::new();
    let mut remap: HashMap<u16, u16> = HashMap::new();

    if let Some(mut z) = zero_font {
        z.id = 0;
        out_fonts.push(z);
        remap.insert(0, 0);
    }

    for mut f in non_zero {
        let old_id = f.id;
        let key = font_canonical_key(&f);
        if let Some(existing) = out_fonts.iter().find(|e| font_canonical_key(e) == key) {
            remap.insert(old_id, existing.id);
            continue;
        }
        let new_id = out_fonts.len() as u16;
        f.id = new_id;
        out_fonts.push(f);
        remap.insert(old_id, new_id);
    }

    if !out_fonts.is_empty() {
        doc.doc_info.fonts = out_fonts;
        for cs in &mut doc.doc_info.char_shapes {
            for fid in &mut cs.font_ids {
                if let Some(&new_id) = remap.get(fid) {
                    *fid = new_id;
                }
            }
        }
    }
}

fn font_canonical_key(f: &FontFace) -> Vec<u8> {
    let mut c = f.clone();
    c.id = 0;
    c.raw_data = None;
    encode_value_binary(&c, &H2astOptions { compress: false }).unwrap_or_default()
}

/// Canonically sort non-zero `BorderFill`, `ParaShape`, and `CharShape` entries so two
/// semantically identical documents whose styles were registered in different orders converge
/// to identical style IDs and byte-identical output.
fn canonical_sort_style_tables(doc: &mut Document) {
    // 1. Sort non-zero BorderFills and remap all references.
    let bf_remap = sort_non_zero_table(&mut doc.doc_info.border_fills, |bf| {
        let mut c = bf.clone();
        c.id = 0;
        encode_value_binary(&c, &H2astOptions { compress: false }).unwrap_or_default()
    });
    if has_non_identity(&bf_remap) {
        for ps in &mut doc.doc_info.para_shapes {
            if let Some(&new_id) = bf_remap.get(&ps.border_fill_id) {
                ps.border_fill_id = new_id;
            }
            ps.raw_attrs = ps.encode_hwp5_attrs();
        }
        for cs in &mut doc.doc_info.char_shapes {
            if let Some(bf_id) = &mut cs.border_fill_id
                && let Some(&new_id) = bf_remap.get(bf_id)
            {
                *bf_id = new_id;
            }
            cs.raw_attr = cs.encode_hwp5_attr();
        }
    }

    // 2. Sort non-zero ParaShapes.
    let ps_remap = sort_non_zero_table(&mut doc.doc_info.para_shapes, |ps| {
        let mut c = ps.clone();
        c.id = 0;
        c.raw_data = None;
        c.raw_attrs = c.encode_hwp5_attrs();
        encode_value_binary(&c, &H2astOptions { compress: false }).unwrap_or_default()
    });

    // 3. Sort non-zero CharShapes.
    let cs_remap = sort_non_zero_table(&mut doc.doc_info.char_shapes, |cs| {
        let mut c = cs.clone();
        c.id = 0;
        c.raw_data = None;
        c.raw_attr = c.encode_hwp5_attr();
        encode_value_binary(&c, &H2astOptions { compress: false }).unwrap_or_default()
    });

    // 4. Remap references in Styles and across all sections/paragraphs/tables/controls.
    if has_non_identity(&ps_remap) || has_non_identity(&cs_remap) {
        for st in &mut doc.doc_info.styles {
            if let Some(&n) = ps_remap.get(&st.para_shape_id) {
                st.para_shape_id = n;
            }
            if let Some(&n) = cs_remap.get(&st.char_shape_id) {
                st.char_shape_id = n;
            }
        }
    }
    if has_non_identity(&bf_remap) || has_non_identity(&ps_remap) || has_non_identity(&cs_remap) {
        for sec in &mut doc.sections {
            remap_all_style_ids_in_paras(&mut sec.paragraphs, &ps_remap, &cs_remap, &bf_remap);
            for hf in &mut sec.headers {
                remap_all_style_ids_in_paras(&mut hf.paragraphs, &ps_remap, &cs_remap, &bf_remap);
            }
            for hf in &mut sec.footers {
                remap_all_style_ids_in_paras(&mut hf.paragraphs, &ps_remap, &cs_remap, &bf_remap);
            }
            for mp in &mut sec.master_pages {
                remap_all_style_ids_in_paras(&mut mp.paragraphs, &ps_remap, &cs_remap, &bf_remap);
            }
        }
    }
}

trait HasU16Id {
    fn id(&self) -> u16;
    fn set_id(&mut self, id: u16);
}

impl HasU16Id for BorderFill {
    fn id(&self) -> u16 {
        self.id
    }
    fn set_id(&mut self, id: u16) {
        self.id = id;
    }
}

impl HasU16Id for ParaShape {
    fn id(&self) -> u16 {
        self.id
    }
    fn set_id(&mut self, id: u16) {
        self.id = id;
    }
}

impl HasU16Id for CharShape {
    fn id(&self) -> u16 {
        self.id
    }
    fn set_id(&mut self, id: u16) {
        self.id = id;
    }
}

fn sort_non_zero_table<T: HasU16Id + Clone>(
    items: &mut Vec<T>,
    key_fn: impl Fn(&T) -> Vec<u8>,
) -> HashMap<u16, u16> {
    let mut remap: HashMap<u16, u16> = HashMap::new();
    if items.len() <= 2 {
        for item in items.iter() {
            remap.insert(item.id(), item.id());
        }
        return remap;
    }

    let mut zero: Option<T> = None;
    let mut rest: Vec<(Vec<u8>, T)> = Vec::new();
    for item in items.drain(..) {
        if item.id() == 0 && zero.is_none() {
            zero = Some(item);
        } else {
            let k = key_fn(&item);
            rest.push((k, item));
        }
    }

    rest.sort_by(|(ka, _), (kb, _)| ka.cmp(kb));

    if let Some(mut z) = zero {
        let old = z.id();
        z.set_id(0);
        remap.insert(old, 0);
        items.push(z);
    }

    for (_, mut item) in rest {
        let old = item.id();
        let new_id = items.len() as u16;
        item.set_id(new_id);
        remap.insert(old, new_id);
        items.push(item);
    }

    remap
}

fn has_non_identity(map: &HashMap<u16, u16>) -> bool {
    map.iter().any(|(k, v)| k != v)
}

fn remap_all_style_ids_in_paras(
    paras: &mut [Paragraph],
    ps_remap: &HashMap<u16, u16>,
    cs_remap: &HashMap<u16, u16>,
    bf_remap: &HashMap<u16, u16>,
) {
    for p in paras {
        if let Some(&n) = ps_remap.get(&p.para_shape_id) {
            p.para_shape_id = n;
        }
        for r in &mut p.runs {
            if let Some(&n) = cs_remap.get(&r.char_shape_id) {
                r.char_shape_id = n;
            }
            if let Some(ctrl) = &mut r.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        if let Some(&n) = bf_remap.get(&tbl.border_fill_id) {
                            tbl.border_fill_id = n;
                        }
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                if let Some(&n) = bf_remap.get(&cell.border_fill_id) {
                                    cell.border_fill_id = n;
                                }
                                remap_all_style_ids_in_paras(
                                    &mut cell.paragraphs,
                                    ps_remap,
                                    cs_remap,
                                    bf_remap,
                                );
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        if let Some(&n) = bf_remap.get(&tb.border_fill_id) {
                            tb.border_fill_id = n;
                        }
                        remap_all_style_ids_in_paras(
                            &mut tb.paragraphs,
                            ps_remap,
                            cs_remap,
                            bf_remap,
                        );
                    }
                    InlineControl::Shape(sh) => {
                        remap_all_style_ids_in_paras(
                            &mut sh.paragraphs,
                            ps_remap,
                            cs_remap,
                            bf_remap,
                        );
                    }
                    InlineControl::Footnote(fn_obj) => {
                        remap_all_style_ids_in_paras(
                            &mut fn_obj.paragraphs,
                            ps_remap,
                            cs_remap,
                            bf_remap,
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}

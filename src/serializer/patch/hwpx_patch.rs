//! Surgical In-Place HWPX (KS X 6101 / OWPML) ZIP Patcher & Package Integrity Verifier.
//!
//! Raw-copies all untouched ZIP entries byte-for-byte via `ZipWriter::raw_copy_file`
//! (preserving `mimetype` uncompressed-first, `ho:*` Hancom extensions, unknown namespaces,
//! digital signatures/manifests, styles, previews, and media verbatim) and patches ONLY
//! targeted byte spans inside `<hp:t>`, `<hp:tc>`, `<c:chartSpace>`, and `<opf:metadata>`.
//!
//! 100% deterministic and WASM-safe (fixed DOS epoch `1980-01-01 00:00:00`, zero `SystemTime::now()`).

use crate::error::{Hwp2xError, Result};
use crate::ooxml_chart::{ByteSpan, ChartXmlPatch, patch_chart_xml_values};
use crate::parser::hwpx::header::{attr_str, local_name};
use crate::serializer::hwpx::xml_esc;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

/// Deterministic DOS timestamp (`1980-01-01 00:00:00`) so patched ZIPs are 100% reproducible.
fn fixed_zip_time() -> DateTime {
    DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap_or_default()
}

/// Surgical paragraph text replacement targeting top-level `<hp:p>` at `(section_idx, para_idx)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HwpxParagraphPatch {
    pub section_idx: usize,
    pub para_idx: usize,
    pub new_text: String,
}

/// Surgical table cell text replacement targeting `(section_idx, table_idx, row, col)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HwpxTableCellPatch {
    pub section_idx: usize,
    pub table_idx: usize,
    pub row: usize,
    pub col: usize,
    pub new_text: String,
}

/// Surgical `<opf:metadata>` patch specification for `Contents/content.hpf`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HwpxMetadataPatch {
    pub title: Option<String>,
    pub creator: Option<String>,
    pub subject: Option<String>,
    pub date: Option<String>,
    pub keywords: Option<String>,
}

impl HwpxMetadataPatch {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.creator.is_none()
            && self.subject.is_none()
            && self.date.is_none()
            && self.keywords.is_none()
    }
}

/// Image / binary asset replacement or addition under `BinData/*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwpxBinDataPatch {
    /// Entry filename (e.g., `"image1.png"` or `"BinData/image1.png"`).
    pub filename: String,
    pub bytes: Vec<u8>,
    /// Optional explicit MIME type override (inferred from extension if `None`).
    pub media_type: Option<String>,
    /// Optional explicit OPF manifest `id` (defaults to file stem if `None`).
    pub item_id: Option<String>,
}

impl HwpxBinDataPatch {
    pub fn normalized_path(&self) -> Result<String> {
        let trimmed = self.filename.trim_start_matches('/');
        let path = if trimmed.starts_with("BinData/") {
            trimmed.to_string()
        } else {
            format!("BinData/{trimmed}")
        };
        validate_zip_path(&path)?;
        Ok(path)
    }

    pub fn resolved_media_type(&self) -> String {
        if let Some(mt) = &self.media_type {
            return mt.clone();
        }
        let ext = self
            .filename
            .rsplit_once('.')
            .map(|(_, e)| e)
            .unwrap_or("bin");
        mime_for_ext(ext).to_string()
    }

    pub fn resolved_item_id(&self) -> String {
        if let Some(id) = &self.item_id {
            return id.clone();
        }
        let base = self.filename.rsplit('/').next().unwrap_or(&self.filename);
        base.rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or_else(|| base.to_string())
    }
}

/// Custom XML or auxiliary ZIP entry injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwpxCustomEntry {
    pub path: String,
    pub bytes: Vec<u8>,
    /// When `true`, ensures an `<opf:item>` exists in `Contents/content.hpf`.
    pub register_in_hpf: bool,
    pub media_type: Option<String>,
    pub item_id: Option<String>,
    pub store_uncompressed: bool,
}

/// Unified surgical patch plan for [`patch_hwpx_in_place`].
#[derive(Debug, Clone, Default)]
pub struct HwpxPatchPlan {
    pub paragraph_replacements: Vec<HwpxParagraphPatch>,
    pub table_cell_replacements: Vec<HwpxTableCellPatch>,
    /// Chart XML patches keyed by ZIP entry path (e.g. `"Chart/chart1.xml"` or `"chart1.xml"`).
    pub chart_patches: BTreeMap<String, ChartXmlPatch>,
    pub metadata: Option<HwpxMetadataPatch>,
    pub bin_data_patches: Vec<HwpxBinDataPatch>,
    pub custom_entries: Vec<HwpxCustomEntry>,
    /// When `true` and any paragraph/cell text changed, updates `Preview/PrvText.txt` if present.
    pub update_preview_text: bool,
}

impl HwpxPatchPlan {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn replace_paragraph(
        mut self,
        section_idx: usize,
        para_idx: usize,
        new_text: impl Into<String>,
    ) -> Self {
        self.paragraph_replacements.push(HwpxParagraphPatch {
            section_idx,
            para_idx,
            new_text: new_text.into(),
        });
        self
    }

    pub fn replace_table_cell(
        mut self,
        section_idx: usize,
        table_idx: usize,
        row: usize,
        col: usize,
        new_text: impl Into<String>,
    ) -> Self {
        self.table_cell_replacements.push(HwpxTableCellPatch {
            section_idx,
            table_idx,
            row,
            col,
            new_text: new_text.into(),
        });
        self
    }

    pub fn patch_chart(mut self, chart_path: impl Into<String>, patch: ChartXmlPatch) -> Self {
        self.chart_patches.insert(chart_path.into(), patch);
        self
    }

    pub fn with_metadata(mut self, metadata: HwpxMetadataPatch) -> Self {
        self.metadata = Some(metadata);
        self
    }

    pub fn upsert_bin_data(
        mut self,
        filename: impl Into<String>,
        bytes: Vec<u8>,
        media_type: Option<String>,
    ) -> Self {
        self.bin_data_patches.push(HwpxBinDataPatch {
            filename: filename.into(),
            bytes,
            media_type,
            item_id: None,
        });
        self
    }

    pub fn inject_custom_entry(
        mut self,
        path: impl Into<String>,
        bytes: Vec<u8>,
        register_in_hpf: bool,
    ) -> Self {
        self.custom_entries.push(HwpxCustomEntry {
            path: path.into(),
            bytes,
            register_in_hpf,
            media_type: None,
            item_id: None,
            store_uncompressed: false,
        });
        self
    }
}

/// Detailed audit report returned by [`patch_hwpx_in_place`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HwpxPatchReport {
    /// Entries copied directly at raw compressed-stream level (`raw_copy_file`).
    pub raw_copied_entries: Vec<String>,
    /// Existing entries surgically patched in-place.
    pub patched_entries: Vec<String>,
    /// Brand-new entries appended to the ZIP archive.
    pub added_entries: Vec<String>,
    pub paragraphs_patched: usize,
    pub table_cells_patched: usize,
    pub charts_patched: usize,
    pub metadata_patched: bool,
    pub bin_data_replaced: usize,
    pub bin_data_added: usize,
    pub custom_entries_injected: usize,
    pub warnings: Vec<String>,
}

/// Surgically patch an HWPX ZIP package in-place according to `plan`.
///
/// Guarantees:
/// - `mimetype` stays entry index `0`, stored uncompressed (`application/hwp+zip`).
/// - Every untouched ZIP entry is copied via `ZipWriter::raw_copy_file` (byte-identical
///   compressed bytes, CRC32, compression method, extra fields).
/// - Patched entries use deterministic fixed DOS epoch `1980-01-01 00:00:00` (WASM-safe).
/// - All Hancom `ho:*` extensions, unknown namespaces, digital signatures/manifests, styles,
///   previews, and untouched media remain verbatim.
pub fn patch_hwpx_in_place(
    original_zip: &[u8],
    plan: &HwpxPatchPlan,
) -> Result<(Vec<u8>, HwpxPatchReport)> {
    let mut archive = ZipArchive::new(Cursor::new(original_zip))?;
    let mut report = HwpxPatchReport::default();

    // Index existing entry names in original order.
    let mut orig_names: Vec<String> = Vec::with_capacity(archive.len());
    let mut orig_name_set: BTreeSet<String> = BTreeSet::new();
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        let name = entry.name()?.into_owned();
        orig_name_set.insert(name.clone());
        orig_names.push(name);
    }

    // Group section edits by target entry path `Contents/section{K}.xml`.
    let mut para_by_path: BTreeMap<String, Vec<&HwpxParagraphPatch>> = BTreeMap::new();
    for p in &plan.paragraph_replacements {
        let path = format!("Contents/section{}.xml", p.section_idx);
        if !orig_name_set.contains(&path) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Target HWPX section entry '{path}' not found in archive"
            )));
        }
        para_by_path.entry(path).or_default().push(p);
    }

    let mut cell_by_path: BTreeMap<String, Vec<&HwpxTableCellPatch>> = BTreeMap::new();
    for c in &plan.table_cell_replacements {
        let path = format!("Contents/section{}.xml", c.section_idx);
        if !orig_name_set.contains(&path) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Target HWPX section entry '{path}' not found in archive"
            )));
        }
        cell_by_path.entry(path).or_default().push(c);
    }

    // Normalize chart patch paths.
    let mut chart_by_path: BTreeMap<String, &ChartXmlPatch> = BTreeMap::new();
    for (raw_path, patch) in &plan.chart_patches {
        let trimmed = raw_path.trim_start_matches('/');
        let norm = if orig_name_set.contains(trimmed) {
            trimmed.to_string()
        } else {
            let prefixed = format!("Chart/{trimmed}");
            if orig_name_set.contains(&prefixed) {
                prefixed
            } else {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Target chart entry '{raw_path}' not found in HWPX archive"
                )));
            }
        };
        chart_by_path.insert(norm, patch);
    }

    // Normalize BinData patches & track new items to register in content.hpf.
    let mut bin_by_path: BTreeMap<String, &HwpxBinDataPatch> = BTreeMap::new();
    let mut new_hpf_items: Vec<HpfNewItem> = Vec::new();
    for bp in &plan.bin_data_patches {
        let norm = bp.normalized_path()?;
        if !orig_name_set.contains(&norm) {
            new_hpf_items.push(HpfNewItem {
                id: bp.resolved_item_id(),
                href: norm.clone(),
                media_type: bp.resolved_media_type(),
                is_embedded: true,
            });
        }
        bin_by_path.insert(norm, bp);
    }

    // Normalize custom entries.
    let mut custom_by_path: BTreeMap<String, &HwpxCustomEntry> = BTreeMap::new();
    for ce in &plan.custom_entries {
        let norm = ce.path.trim_start_matches('/').to_string();
        validate_zip_path(&norm)?;
        if ce.register_in_hpf && !orig_name_set.contains(&norm) {
            let id = ce.item_id.clone().unwrap_or_else(|| {
                let base = norm.rsplit('/').next().unwrap_or(&norm);
                base.rsplit_once('.')
                    .map(|(s, _)| s.to_string())
                    .unwrap_or_else(|| base.to_string())
            });
            let mt = ce.media_type.clone().unwrap_or_else(|| {
                let ext = norm.rsplit_once('.').map(|(_, e)| e).unwrap_or("xml");
                mime_for_ext(ext).to_string()
            });
            new_hpf_items.push(HpfNewItem {
                id,
                href: norm.clone(),
                media_type: mt,
                is_embedded: false,
            });
        }
        custom_by_path.insert(norm, ce);
    }

    // Locate rootfile HPF path from META-INF/container.xml (default Contents/content.hpf).
    let hpf_path = resolve_container_rootfile(&mut archive)
        .unwrap_or_else(|| "Contents/content.hpf".to_string());
    let need_hpf_patch =
        plan.metadata.as_ref().is_some_and(|m| !m.is_empty()) || !new_hpf_items.is_empty();

    let stored_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(fixed_zip_time());
    let deflated_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(fixed_zip_time());

    let mut out_zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut written: BTreeSet<String> = BTreeSet::new();
    let mut preview_snippets: Vec<String> = Vec::new();

    // 1. Ensure `mimetype` is ALWAYS entry index 0, uncompressed Stored!
    if let Some(mime_idx) = orig_names.iter().position(|n| n == "mimetype") {
        let can_raw_copy = {
            let mut e = archive.by_index(mime_idx)?;
            let mut content = Vec::new();
            e.read_to_end(&mut content)?;
            e.compression() == CompressionMethod::Stored && content == b"application/hwp+zip"
        };
        if can_raw_copy {
            let raw_e = archive.by_index_raw(mime_idx)?;
            out_zip.raw_copy_file(raw_e)?;
            report.raw_copied_entries.push("mimetype".to_string());
        } else {
            out_zip.start_file("mimetype", stored_opts)?;
            out_zip.write_all(b"application/hwp+zip")?;
            report.patched_entries.push("mimetype".to_string());
        }
        written.insert("mimetype".to_string());
    } else {
        out_zip.start_file("mimetype", stored_opts)?;
        out_zip.write_all(b"application/hwp+zip")?;
        report.added_entries.push("mimetype".to_string());
        written.insert("mimetype".to_string());
    }

    // 2. Process all remaining original entries in original archive order.
    for (idx, name) in orig_names.iter().enumerate() {
        if written.contains(name) {
            continue;
        }
        written.insert(name.clone());

        // 2a. Custom entry replacement
        if let Some(ce) = custom_by_path.get(name) {
            let opts = if ce.store_uncompressed {
                stored_opts
            } else {
                deflated_opts
            };
            out_zip.start_file(name, opts)?;
            out_zip.write_all(&ce.bytes)?;
            report.patched_entries.push(name.clone());
            report.custom_entries_injected += 1;
            continue;
        }

        // 2b. BinData replacement
        if let Some(bp) = bin_by_path.get(name) {
            out_zip.start_file(name, deflated_opts)?;
            out_zip.write_all(&bp.bytes)?;
            report.patched_entries.push(name.clone());
            report.bin_data_replaced += 1;
            continue;
        }

        // 2c. Chart XML value patching (delegates to crate::ooxml_chart::patch_chart_xml_values!)
        if let Some(chart_patch) = chart_by_path.get(name) {
            let orig_xml = read_zip_entry_string(&mut archive, idx)?;
            let patched_xml = patch_chart_xml_values(&orig_xml, chart_patch)?;
            out_zip.start_file(name, deflated_opts)?;
            out_zip.write_all(patched_xml.as_bytes())?;
            report.patched_entries.push(name.clone());
            report.charts_patched += 1;
            continue;
        }

        // 2d. Section XML surgical paragraph & table cell patching
        let para_edits = para_by_path.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let cell_edits = cell_by_path.get(name).map(Vec::as_slice).unwrap_or(&[]);
        if !para_edits.is_empty() || !cell_edits.is_empty() {
            let orig_xml = read_zip_entry_string(&mut archive, idx)?;
            let (patched_xml, p_cnt, c_cnt) =
                patch_section_xml_in_place(&orig_xml, para_edits, cell_edits)?;
            if plan.update_preview_text {
                for p in para_edits {
                    preview_snippets.push(p.new_text.clone());
                }
                for c in cell_edits {
                    preview_snippets.push(c.new_text.clone());
                }
            }
            out_zip.start_file(name, deflated_opts)?;
            out_zip.write_all(patched_xml.as_bytes())?;
            report.patched_entries.push(name.clone());
            report.paragraphs_patched += p_cnt;
            report.table_cells_patched += c_cnt;
            continue;
        }

        // 2e. content.hpf metadata / manifest surgical patching
        if need_hpf_patch && *name == hpf_path {
            let orig_xml = read_zip_entry_string(&mut archive, idx)?;
            let (patched_xml, meta_changed) =
                patch_content_hpf_in_place(&orig_xml, plan.metadata.as_ref(), &new_hpf_items)?;
            out_zip.start_file(name, deflated_opts)?;
            out_zip.write_all(patched_xml.as_bytes())?;
            report.patched_entries.push(name.clone());
            report.metadata_patched = meta_changed;
            continue;
        }

        // 2f. Preview/PrvText.txt optional update
        if plan.update_preview_text && name == "Preview/PrvText.txt" && !preview_snippets.is_empty()
        {
            let text = preview_snippets.join("\r\n");
            out_zip.start_file(name, deflated_opts)?;
            out_zip.write_all(text.as_bytes())?;
            report.patched_entries.push(name.clone());
            continue;
        }

        // 2g. Untouched entry -> raw compressed stream copy byte-for-byte!
        let raw_entry = archive.by_index_raw(idx)?;
        out_zip.raw_copy_file(raw_entry)?;
        report.raw_copied_entries.push(name.clone());
    }

    // 3. Append newly added BinData entries
    for (norm, bp) in &bin_by_path {
        if written.insert(norm.clone()) {
            out_zip.start_file(norm, deflated_opts)?;
            out_zip.write_all(&bp.bytes)?;
            report.added_entries.push(norm.clone());
            report.bin_data_added += 1;
        }
    }

    // 4. Append newly added custom entries
    for (norm, ce) in &custom_by_path {
        if written.insert(norm.clone()) {
            let opts = if ce.store_uncompressed {
                stored_opts
            } else {
                deflated_opts
            };
            out_zip.start_file(norm, opts)?;
            out_zip.write_all(&ce.bytes)?;
            report.added_entries.push(norm.clone());
            report.custom_entries_injected += 1;
        }
    }

    let cursor = out_zip.finish()?;
    Ok((cursor.into_inner(), report))
}

// ============================================================================
// Surgical Byte-Span XML Patching for Contents/section*.xml
// ============================================================================

#[derive(Debug, Clone)]
enum TextTargetSpan {
    /// Inner text span `<hp:t>...</hp:t>` (replace `start..end` with escaped text).
    Inner(ByteSpan),
    /// Empty self-closing `<hp:t/>` (replace entire tag span with `<hp:t>...</hp:t>`).
    EmptyTag { span: ByteSpan, qname: String },
}

#[derive(Debug, Clone, Default)]
struct ParaSpanInfo {
    text_spans: Vec<TextTargetSpan>,
    /// Byte offset immediately before the first `</hp:run>` directly inside this `<hp:p>`.
    first_run_end: Option<usize>,
    /// Byte offset immediately before `</hp:p>`.
    para_end: Option<usize>,
}

#[derive(Debug, Clone, Default)]
struct CellSpanInfo {
    row: usize,
    col: usize,
    text_spans: Vec<TextTargetSpan>,
    first_run_end: Option<usize>,
    first_para_end: Option<usize>,
}

#[derive(Debug, Clone, Default)]
struct TableSpanInfo {
    cells: Vec<CellSpanInfo>,
}

#[derive(Debug, Default)]
struct SectionXmlIndex {
    top_paragraphs: Vec<ParaSpanInfo>,
    tables: Vec<TableSpanInfo>,
}

fn scan_section_xml_spans(xml: &str) -> Result<SectionXmlIndex> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut index = SectionXmlIndex::default();
    let mut depth = 0usize;

    // Top-level paragraph tracking (depth == 2 under <hs:sec>)
    let mut cur_top_para: Option<ParaSpanInfo> = None;
    let mut top_para_nested_depth = 0usize; // > 0 when inside <hp:tbl>, <hp:subList>, <hp:ctrl>, <ho:*>, etc.
    let mut top_para_in_run = false;

    // Table / cell tracking
    let mut table_stack: Vec<TableActive> = Vec::new();

    // Open <hp:t> tracking
    let mut open_t: Option<(usize, OpenTTarget)> = None;

    let mut buf = Vec::new();
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                depth += 1;
                let after_tag = reader.buffer_position() as usize;
                let raw_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let lname = local_name(e.name().as_ref());

                if depth == 2 && lname == "p" && table_stack.is_empty() {
                    cur_top_para = Some(ParaSpanInfo::default());
                    top_para_nested_depth = 0;
                    top_para_in_run = false;
                } else if cur_top_para.is_some() {
                    if top_para_nested_depth > 0 {
                        top_para_nested_depth += 1;
                    } else if lname == "run" {
                        top_para_in_run = true;
                    } else if lname == "t" && top_para_in_run {
                        open_t = Some((after_tag, OpenTTarget::TopPara));
                    } else if !matches!(lname.as_str(), "t" | "run") {
                        // Entering nested container (<hp:tbl>, <hp:subList>, <hp:ctrl>, <ho:*>, etc.)
                        top_para_nested_depth = 1;
                    }
                }

                // Track tables at any nesting level in document order
                if lname == "tbl" {
                    let tbl_id = index.tables.len();
                    index.tables.push(TableSpanInfo::default());
                    table_stack.push(TableActive {
                        table_idx: tbl_id,
                        tbl_depth: depth,
                        cur_row_seq: 0,
                        cur_col_seq: 0,
                        in_tr: false,
                        cur_cell: None,
                        cell_depth: 0,
                        in_cell_para: false,
                        in_cell_run: false,
                        cell_nested_depth: 0,
                    });
                } else if let Some(tbl) = table_stack.last_mut() {
                    if tbl.cur_cell.is_none() {
                        if lname == "tr" {
                            tbl.in_tr = true;
                            tbl.cur_col_seq = 0;
                        } else if lname == "tc" && tbl.in_tr {
                            tbl.cur_cell = Some(CellSpanInfo {
                                row: tbl.cur_row_seq,
                                col: tbl.cur_col_seq,
                                ..CellSpanInfo::default()
                            });
                            tbl.cell_depth = depth;
                            tbl.in_cell_para = false;
                            tbl.in_cell_run = false;
                            tbl.cell_nested_depth = 0;
                        }
                    } else if tbl.cell_nested_depth > 0 {
                        tbl.cell_nested_depth += 1;
                    } else if lname == "cellAddr" {
                        if let Some(cell) = tbl.cur_cell.as_mut() {
                            if let Some(r) =
                                attr_str(&e, "rowAddr").and_then(|s| s.parse::<usize>().ok())
                            {
                                cell.row = r;
                            }
                            if let Some(c) =
                                attr_str(&e, "colAddr").and_then(|s| s.parse::<usize>().ok())
                            {
                                cell.col = c;
                            }
                        }
                    } else if lname == "p" && !tbl.in_cell_para {
                        tbl.in_cell_para = true;
                    } else if lname == "run" && tbl.in_cell_para {
                        tbl.in_cell_run = true;
                    } else if lname == "t" && tbl.in_cell_run {
                        open_t = Some((after_tag, OpenTTarget::ActiveTableCell));
                    } else if !matches!(
                        lname.as_str(),
                        "subList"
                            | "p"
                            | "run"
                            | "t"
                            | "cellAddr"
                            | "cellSpan"
                            | "cellSz"
                            | "cellMargin"
                    ) && tbl.in_cell_para
                    {
                        tbl.cell_nested_depth = 1;
                    }
                }
                let _ = raw_name;
            }
            Ok(Event::Empty(e)) => {
                let after_tag = reader.buffer_position() as usize;
                let raw_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let lname = local_name(e.name().as_ref());

                if let Some(p) = cur_top_para.as_mut()
                    && top_para_nested_depth == 0
                    && top_para_in_run
                    && lname == "t"
                {
                    p.text_spans.push(TextTargetSpan::EmptyTag {
                        span: ByteSpan {
                            start: ev_start,
                            end: after_tag,
                        },
                        qname: raw_name.clone(),
                    });
                }

                if let Some(tbl) = table_stack.last_mut()
                    && let Some(cell) = tbl.cur_cell.as_mut()
                {
                    if lname == "cellAddr" {
                        if let Some(r) =
                            attr_str(&e, "rowAddr").and_then(|s| s.parse::<usize>().ok())
                        {
                            cell.row = r;
                        }
                        if let Some(c) =
                            attr_str(&e, "colAddr").and_then(|s| s.parse::<usize>().ok())
                        {
                            cell.col = c;
                        }
                    } else if tbl.cell_nested_depth == 0 && tbl.in_cell_run && lname == "t" {
                        cell.text_spans.push(TextTargetSpan::EmptyTag {
                            span: ByteSpan {
                                start: ev_start,
                                end: after_tag,
                            },
                            qname: raw_name,
                        });
                    }
                }
            }
            Ok(Event::End(e)) => {
                let lname = local_name(e.name().as_ref());

                if lname == "t"
                    && let Some((start, target)) = open_t.take()
                    && start <= ev_start
                {
                    let span = TextTargetSpan::Inner(ByteSpan {
                        start,
                        end: ev_start,
                    });
                    match target {
                        OpenTTarget::TopPara => {
                            if let Some(p) = cur_top_para.as_mut() {
                                p.text_spans.push(span);
                            }
                        }
                        OpenTTarget::ActiveTableCell => {
                            if let Some(tbl) = table_stack.last_mut()
                                && let Some(cell) = tbl.cur_cell.as_mut()
                            {
                                cell.text_spans.push(span);
                            }
                        }
                    }
                }

                // Close table / cell scopes
                let mut pop_table = false;
                if let Some(tbl) = table_stack.last_mut() {
                    if depth == tbl.tbl_depth && lname == "tbl" {
                        pop_table = true;
                    } else if tbl.cur_cell.is_some() {
                        if depth == tbl.cell_depth && lname == "tc" {
                            if let Some(cell) = tbl.cur_cell.take() {
                                index.tables[tbl.table_idx].cells.push(cell);
                            }
                            tbl.cur_col_seq += 1;
                            tbl.in_cell_para = false;
                            tbl.in_cell_run = false;
                            tbl.cell_nested_depth = 0;
                        } else if tbl.cell_nested_depth > 0 {
                            tbl.cell_nested_depth -= 1;
                        } else if lname == "run" && tbl.in_cell_run {
                            if let Some(cell) = tbl.cur_cell.as_mut()
                                && cell.first_run_end.is_none()
                            {
                                cell.first_run_end = Some(ev_start);
                            }
                            tbl.in_cell_run = false;
                        } else if lname == "p" && tbl.in_cell_para {
                            if let Some(cell) = tbl.cur_cell.as_mut()
                                && cell.first_para_end.is_none()
                            {
                                cell.first_para_end = Some(ev_start);
                            }
                            tbl.in_cell_para = false;
                        }
                    } else if lname == "tr" && tbl.in_tr {
                        tbl.in_tr = false;
                        tbl.cur_row_seq += 1;
                    }
                }
                if pop_table {
                    table_stack.pop();
                }

                // Close top-level paragraph scope
                if cur_top_para.is_some() {
                    if depth == 2 && lname == "p" && table_stack.is_empty() {
                        if let Some(mut p) = cur_top_para.take() {
                            p.para_end = Some(ev_start);
                            index.top_paragraphs.push(p);
                        }
                        top_para_in_run = false;
                        top_para_nested_depth = 0;
                    } else if top_para_nested_depth > 0 {
                        top_para_nested_depth -= 1;
                    } else if lname == "run" && top_para_in_run {
                        if let Some(p) = cur_top_para.as_mut()
                            && p.first_run_end.is_none()
                        {
                            p.first_run_end = Some(ev_start);
                        }
                        top_para_in_run = false;
                    }
                }

                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok(index)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenTTarget {
    TopPara,
    ActiveTableCell,
}

#[derive(Debug)]
struct TableActive {
    table_idx: usize,
    tbl_depth: usize,
    cur_row_seq: usize,
    cur_col_seq: usize,
    in_tr: bool,
    cur_cell: Option<CellSpanInfo>,
    cell_depth: usize,
    in_cell_para: bool,
    in_cell_run: bool,
    cell_nested_depth: usize,
}

fn push_text_replacement_edits(
    edits: &mut Vec<(ByteSpan, String)>,
    text_spans: &[TextTargetSpan],
    first_run_end: Option<usize>,
    para_end: Option<usize>,
    new_text: &str,
) -> Result<()> {
    let escaped = xml_esc(new_text);
    if !text_spans.is_empty() {
        match &text_spans[0] {
            TextTargetSpan::Inner(span) => edits.push((*span, escaped)),
            TextTargetSpan::EmptyTag { span, qname } => {
                edits.push((*span, format!("<{qname}>{escaped}</{qname}>")));
            }
        }
        for extra in text_spans.iter().skip(1) {
            match extra {
                TextTargetSpan::Inner(span) | TextTargetSpan::EmptyTag { span, .. } => {
                    edits.push((*span, String::new()));
                }
            }
        }
        return Ok(());
    }
    if let Some(run_end) = first_run_end {
        edits.push((
            ByteSpan {
                start: run_end,
                end: run_end,
            },
            format!("<hp:t>{escaped}</hp:t>"),
        ));
        return Ok(());
    }
    if let Some(p_end) = para_end {
        edits.push((
            ByteSpan {
                start: p_end,
                end: p_end,
            },
            format!("<hp:run charPrIDRef=\"0\"><hp:t>{escaped}</hp:t></hp:run>"),
        ));
        return Ok(());
    }
    Err(Hwp2xError::InvalidFormat(
        "Target XML container has no editable <hp:t>, <hp:run>, or <hp:p> insertion point"
            .to_string(),
    ))
}

fn patch_section_xml_in_place(
    xml: &str,
    para_edits: &[&HwpxParagraphPatch],
    cell_edits: &[&HwpxTableCellPatch],
) -> Result<(String, usize, usize)> {
    let index = scan_section_xml_spans(xml)?;
    let mut edits: Vec<(ByteSpan, String)> = Vec::new();
    let mut p_cnt = 0usize;
    let mut c_cnt = 0usize;

    for p in para_edits {
        let info = index.top_paragraphs.get(p.para_idx).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!(
                "Paragraph index {} out of range in section {} (count: {})",
                p.para_idx,
                p.section_idx,
                index.top_paragraphs.len()
            ))
        })?;
        push_text_replacement_edits(
            &mut edits,
            &info.text_spans,
            info.first_run_end,
            info.para_end,
            &p.new_text,
        )?;
        p_cnt += 1;
    }

    for c in cell_edits {
        let tbl = index.tables.get(c.table_idx).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!(
                "Table index {} out of range in section {} (count: {})",
                c.table_idx,
                c.section_idx,
                index.tables.len()
            ))
        })?;
        let cell = tbl
            .cells
            .iter()
            .find(|cell| cell.row == c.row && cell.col == c.col)
            .ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!(
                    "Table cell ({}, {}) not found in table {} of section {}",
                    c.row, c.col, c.table_idx, c.section_idx
                ))
            })?;
        push_text_replacement_edits(
            &mut edits,
            &cell.text_spans,
            cell.first_run_end,
            cell.first_para_end,
            &c.new_text,
        )?;
        c_cnt += 1;
    }

    let patched = apply_non_overlapping_edits(xml, edits)?;
    Ok((patched, p_cnt, c_cnt))
}

// ============================================================================
// Surgical Byte-Span XML Patching for Contents/content.hpf
// ============================================================================

struct HpfNewItem {
    id: String,
    href: String,
    media_type: String,
    is_embedded: bool,
}

fn patch_content_hpf_in_place(
    xml: &str,
    meta: Option<&HwpxMetadataPatch>,
    new_items: &[HpfNewItem],
) -> Result<(String, bool)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut in_metadata = false;
    let mut metadata_end: Option<usize> = None;
    let mut manifest_end: Option<usize> = None;
    let mut existing_hrefs: BTreeSet<String> = BTreeSet::new();
    let mut existing_ids: BTreeSet<String> = BTreeSet::new();

    let mut title_span: Option<TextTargetSpan> = None;
    let mut meta_spans: BTreeMap<String, TextTargetSpan> = BTreeMap::new();

    let mut open_title_start: Option<usize> = None;
    let mut open_meta: Option<(String, usize)> = None;

    let mut buf = Vec::new();
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let after_tag = reader.buffer_position() as usize;
                let lname = local_name(e.name().as_ref());
                match lname.as_str() {
                    "metadata" => in_metadata = true,
                    "title" if in_metadata => {
                        open_title_start = Some(after_tag);
                    }
                    "meta" if in_metadata => {
                        if let Some(mname) = attr_str(&e, "name") {
                            open_meta = Some((mname.to_ascii_lowercase(), after_tag));
                        }
                    }
                    "item" => {
                        if let Some(href) = attr_str(&e, "href") {
                            existing_hrefs.insert(href);
                        }
                        if let Some(id) = attr_str(&e, "id") {
                            existing_ids.insert(id);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let after_tag = reader.buffer_position() as usize;
                let raw_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let lname = local_name(e.name().as_ref());
                match lname.as_str() {
                    "title" if in_metadata => {
                        title_span = Some(TextTargetSpan::EmptyTag {
                            span: ByteSpan {
                                start: ev_start,
                                end: after_tag,
                            },
                            qname: raw_name,
                        });
                    }
                    "meta" if in_metadata => {
                        if let Some(mname) = attr_str(&e, "name") {
                            meta_spans.insert(
                                mname.to_ascii_lowercase(),
                                TextTargetSpan::EmptyTag {
                                    span: ByteSpan {
                                        start: ev_start,
                                        end: after_tag,
                                    },
                                    qname: raw_name,
                                },
                            );
                        }
                    }
                    "item" => {
                        if let Some(href) = attr_str(&e, "href") {
                            existing_hrefs.insert(href);
                        }
                        if let Some(id) = attr_str(&e, "id") {
                            existing_ids.insert(id);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let lname = local_name(e.name().as_ref());
                match lname.as_str() {
                    "title" if in_metadata => {
                        if let Some(start) = open_title_start.take()
                            && start <= ev_start
                        {
                            title_span = Some(TextTargetSpan::Inner(ByteSpan {
                                start,
                                end: ev_start,
                            }));
                        }
                    }
                    "meta" if in_metadata => {
                        if let Some((key, start)) = open_meta.take()
                            && start <= ev_start
                        {
                            meta_spans.insert(
                                key,
                                TextTargetSpan::Inner(ByteSpan {
                                    start,
                                    end: ev_start,
                                }),
                            );
                        }
                    }
                    "metadata" => {
                        in_metadata = false;
                        metadata_end = Some(ev_start);
                    }
                    "manifest" => {
                        manifest_end = Some(ev_start);
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    let mut edits: Vec<(ByteSpan, String)> = Vec::new();
    let mut meta_inserts = String::new();
    let mut meta_changed = false;

    if let Some(m) = meta {
        if let Some(new_title) = &m.title {
            meta_changed = true;
            let esc = xml_esc(new_title);
            match &title_span {
                Some(TextTargetSpan::Inner(span)) => edits.push((*span, esc)),
                Some(TextTargetSpan::EmptyTag { span, qname }) => {
                    edits.push((*span, format!("<{qname}>{esc}</{qname}>")));
                }
                None => {
                    meta_inserts.push_str(&format!("    <opf:title>{esc}</opf:title>\n"));
                }
            }
        }

        let mut apply_meta_field = |keys: &[&str], canonical_name: &str, value: &Option<String>| {
            let Some(val) = value else { return };
            meta_changed = true;
            let esc = xml_esc(val);
            for k in keys {
                if let Some(target) = meta_spans.get(*k) {
                    match target {
                        TextTargetSpan::Inner(span) => edits.push((*span, esc)),
                        TextTargetSpan::EmptyTag { span, .. } => {
                            edits.push((
                                *span,
                                format!(
                                    "<opf:meta name=\"{canonical_name}\" content=\"text\">{esc}</opf:meta>"
                                ),
                            ));
                        }
                    }
                    return;
                }
            }
            meta_inserts.push_str(&format!(
                "    <opf:meta name=\"{canonical_name}\" content=\"text\">{esc}</opf:meta>\n"
            ));
        };

        apply_meta_field(&["creator", "author"], "creator", &m.creator);
        apply_meta_field(&["subject"], "subject", &m.subject);
        apply_meta_field(
            &["modifieddate", "date", "createddate"],
            "ModifiedDate",
            &m.date,
        );
        apply_meta_field(&["keyword", "keywords"], "keyword", &m.keywords);
    }

    if !meta_inserts.is_empty() {
        let pos = metadata_end.ok_or_else(|| {
            Hwp2xError::InvalidFormat("content.hpf missing closing </opf:metadata>".to_string())
        })?;
        edits.push((
            ByteSpan {
                start: pos,
                end: pos,
            },
            meta_inserts,
        ));
    }

    let mut manifest_inserts = String::new();
    for item in new_items {
        if existing_hrefs.contains(&item.href) {
            continue;
        }
        let mut unique_id = item.id.clone();
        let mut suffix = 1usize;
        while existing_ids.contains(&unique_id) {
            unique_id = format!("{}_{suffix}", item.id);
            suffix += 1;
        }
        existing_ids.insert(unique_id.clone());
        existing_hrefs.insert(item.href.clone());
        let emb_attr = if item.is_embedded {
            " isEmbeded=\"1\""
        } else {
            ""
        };
        manifest_inserts.push_str(&format!(
            "    <opf:item id=\"{}\" href=\"{}\" media-type=\"{}\"{emb_attr}/>\n",
            xml_esc(&unique_id),
            xml_esc(&item.href),
            xml_esc(&item.media_type),
        ));
    }

    if !manifest_inserts.is_empty() {
        let pos = manifest_end.ok_or_else(|| {
            Hwp2xError::InvalidFormat("content.hpf missing closing </opf:manifest>".to_string())
        })?;
        edits.push((
            ByteSpan {
                start: pos,
                end: pos,
            },
            manifest_inserts,
        ));
    }

    let patched = apply_non_overlapping_edits(xml, edits)?;
    Ok((patched, meta_changed))
}

fn apply_non_overlapping_edits(xml: &str, mut edits: Vec<(ByteSpan, String)>) -> Result<String> {
    // Sort descending by start offset (tie-break descending by end)
    edits.sort_by(|a, b| {
        b.0.start
            .cmp(&a.0.start)
            .then_with(|| b.0.end.cmp(&a.0.end))
    });
    for w in edits.windows(2) {
        if w[1].0.end > w[0].0.start {
            return Err(Hwp2xError::InvalidFormat(
                "Overlapping byte spans detected during HWPX surgical XML patching".to_string(),
            ));
        }
    }
    let mut out = xml.to_string();
    for (span, repl) in edits {
        if span.end > out.len() || span.start > span.end {
            return Err(Hwp2xError::InvalidFormat(
                "Computed byte span out of bounds in HWPX surgical patcher".to_string(),
            ));
        }
        out.replace_range(span.start..span.end, &repl);
    }
    Ok(out)
}

// ============================================================================
// Post-Write HWPX Package Integrity Verifier (check_hwpx_package)
// ============================================================================

/// Severity of an integrity diagnostic in [`PackageCheckReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackageCheckSeverity {
    Error,
    Warning,
}

/// Structured integrity finding for an HWPX package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageCheckIssue {
    pub code: String,
    pub severity: PackageCheckSeverity,
    pub entry: String,
    pub message: String,
}

/// Comprehensive structural & referential integrity report returned by [`check_hwpx_package`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageCheckReport {
    pub ok: bool,
    pub entry_count: usize,
    pub mimetype_valid: bool,
    pub container_valid: bool,
    pub manifest_valid: bool,
    pub spine_valid: bool,
    pub bindata_refs_valid: bool,
    pub xml_well_formed: bool,
    pub rootfile_path: Option<String>,
    pub errors: Vec<PackageCheckIssue>,
    pub warnings: Vec<PackageCheckIssue>,
}

impl PackageCheckReport {
    fn push_error(&mut self, code: &str, entry: impl Into<String>, message: impl Into<String>) {
        self.ok = false;
        self.errors.push(PackageCheckIssue {
            code: code.to_string(),
            severity: PackageCheckSeverity::Error,
            entry: entry.into(),
            message: message.into(),
        });
    }

    fn push_warning(&mut self, code: &str, entry: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(PackageCheckIssue {
            code: code.to_string(),
            severity: PackageCheckSeverity::Warning,
            entry: entry.into(),
            message: message.into(),
        });
    }
}

/// Verify HWPX package invariants:
/// 1. `mimetype` is entry index 0, `Stored` uncompressed, exact bytes `application/hwp+zip`.
/// 2. `META-INF/container.xml` resolves `<rootfile full-path="..."/>` to an existing HPF entry.
/// 3. `content.hpf` `<opf:item>` IDs are unique, every `href` exists in the ZIP, and every
///    `<opf:spine><opf:itemref idref="..."/>` resolves to a declared manifest item.
/// 4. All XML entries (`header.xml`, `section*.xml`, `masterpage*.xml`, `content.hpf`,
///    `container.xml`) are well-formed UTF-8 XML 1.0 without illegal control characters.
/// 5. Every `binaryItemIDRef`, `chartIDRef`, and `masterPage` reference resolves cleanly.
pub fn check_hwpx_package(bytes: &[u8]) -> PackageCheckReport {
    let mut report = PackageCheckReport {
        ok: true,
        entry_count: 0,
        mimetype_valid: true,
        container_valid: true,
        manifest_valid: true,
        spine_valid: true,
        bindata_refs_valid: true,
        xml_well_formed: true,
        rootfile_path: None,
        errors: Vec::new(),
        warnings: Vec::new(),
    };

    let mut archive = match ZipArchive::new(Cursor::new(bytes)) {
        Ok(a) => a,
        Err(e) => {
            report.mimetype_valid = false;
            report.container_valid = false;
            report.manifest_valid = false;
            report.spine_valid = false;
            report.xml_well_formed = false;
            report.push_error(
                "HWP2X-E004",
                "<archive>",
                format!("Invalid ZIP archive: {e}"),
            );
            return report;
        }
    };

    report.entry_count = archive.len();
    let mut entry_names: BTreeSet<String> = BTreeSet::new();
    for i in 0..archive.len() {
        if let Ok(raw) = archive.by_index_raw(i)
            && let Ok(name) = raw.name()
        {
            entry_names.insert(name.into_owned());
        }
    }

    // 1. Check `mimetype` invariant: index 0, Stored, exact bytes "application/hwp+zip".
    if archive.is_empty() {
        report.mimetype_valid = false;
        report.push_error("HWP2X-E503", "mimetype", "ZIP archive is empty");
    } else {
        match archive.by_index(0) {
            Ok(mut first) => {
                let name = first.name().map(|n| n.into_owned()).unwrap_or_default();
                let comp = first.compression();
                let mut content = Vec::new();
                let _ = first.read_to_end(&mut content);
                if name != "mimetype" {
                    report.mimetype_valid = false;
                    report.push_error(
                        "HWP2X-E503",
                        &name,
                        format!("First ZIP entry must be 'mimetype', found '{name}'"),
                    );
                }
                if comp != CompressionMethod::Stored {
                    report.mimetype_valid = false;
                    report.push_error(
                        "HWP2X-E503",
                        "mimetype",
                        format!("'mimetype' must be Stored uncompressed, found {comp:?}"),
                    );
                }
                if content != b"application/hwp+zip" {
                    report.mimetype_valid = false;
                    report.push_error(
                        "HWP2X-E503",
                        "mimetype",
                        "Invalid 'mimetype' contents (expected 'application/hwp+zip')",
                    );
                }
            }
            Err(e) => {
                report.mimetype_valid = false;
                report.push_error(
                    "HWP2X-E503",
                    "mimetype",
                    format!("Failed to read entry 0: {e}"),
                );
            }
        }
    }

    // 2. Check META-INF/container.xml -> rootfile path
    let rootfile_path = if entry_names.contains("META-INF/container.xml") {
        match read_zip_by_name_string(&mut archive, "META-INF/container.xml") {
            Ok(xml) => {
                if let Err(msg) = verify_xml_well_formed(&xml) {
                    report.xml_well_formed = false;
                    report.container_valid = false;
                    report.push_error("HWP2X-E102", "META-INF/container.xml", msg);
                    None
                } else {
                    match parse_container_rootfile(&xml) {
                        Some(rf) if entry_names.contains(&rf) => {
                            report.rootfile_path = Some(rf.clone());
                            Some(rf)
                        }
                        Some(rf) => {
                            report.container_valid = false;
                            report.push_error(
                                "HWP2X-E503",
                                "META-INF/container.xml",
                                format!("container.xml rootfile '{rf}' does not exist in archive"),
                            );
                            None
                        }
                        None => {
                            report.container_valid = false;
                            report.push_error(
                                "HWP2X-E503",
                                "META-INF/container.xml",
                                "container.xml missing <rootfile full-path=\"...\"/>",
                            );
                            None
                        }
                    }
                }
            }
            Err(e) => {
                report.container_valid = false;
                report.push_error(
                    "HWP2X-E503",
                    "META-INF/container.xml",
                    format!("Failed to read container.xml: {e}"),
                );
                None
            }
        }
    } else {
        report.container_valid = false;
        report.push_error(
            "HWP2X-E503",
            "META-INF/container.xml",
            "Missing META-INF/container.xml",
        );
        None
    };

    // 3. Check content.hpf manifest & spine integrity
    let mut manifest_id_to_href: BTreeMap<String, String> = BTreeMap::new();
    let mut manifest_hrefs: BTreeSet<String> = BTreeSet::new();
    if let Some(hpf_path) = rootfile_path.as_deref() {
        match read_zip_by_name_string(&mut archive, hpf_path) {
            Ok(hpf_xml) => {
                if let Err(msg) = verify_xml_well_formed(&hpf_xml) {
                    report.xml_well_formed = false;
                    report.manifest_valid = false;
                    report.push_error("HWP2X-E102", hpf_path, msg);
                } else {
                    let (items, spine_refs) = parse_hpf_manifest_and_spine(&hpf_xml);
                    for (id, href) in items {
                        if id.is_empty() {
                            report.manifest_valid = false;
                            report.push_error(
                                "HWP2X-E503",
                                hpf_path,
                                format!("Manifest item for href '{href}' has empty id"),
                            );
                        } else {
                            match manifest_id_to_href.entry(id) {
                                std::collections::btree_map::Entry::Occupied(occ) => {
                                    report.manifest_valid = false;
                                    report.push_error(
                                        "HWP2X-E503",
                                        hpf_path,
                                        format!("Duplicate manifest item id '{}'", occ.key()),
                                    );
                                }
                                std::collections::btree_map::Entry::Vacant(vac) => {
                                    vac.insert(href.clone());
                                }
                            }
                        }
                        if !entry_names.contains(&href) {
                            report.manifest_valid = false;
                            report.push_error(
                                "HWP2X-E503",
                                hpf_path,
                                format!("Manifest item href '{href}' missing from ZIP archive"),
                            );
                        }
                        manifest_hrefs.insert(href);
                    }
                    if spine_refs.is_empty() {
                        report.push_warning(
                            "HWP2X-W003",
                            hpf_path,
                            "content.hpf <spine> contains no <itemref> entries",
                        );
                    }
                    for idref in spine_refs {
                        if !manifest_id_to_href.contains_key(&idref) {
                            report.spine_valid = false;
                            report.push_error(
                                "HWP2X-E503",
                                hpf_path,
                                format!("Spine itemref '{idref}' does not match any manifest id"),
                            );
                        }
                    }
                }
            }
            Err(e) => {
                report.manifest_valid = false;
                report.push_error(
                    "HWP2X-E503",
                    hpf_path,
                    format!("Failed to read HPF rootfile '{hpf_path}': {e}"),
                );
            }
        }
    } else {
        report.manifest_valid = false;
        report.spine_valid = false;
    }

    // Build set of known BinData IDs/stems & paths for referential checks.
    let mut bin_stems: BTreeSet<String> = BTreeSet::new();
    for name in &entry_names {
        if let Some(rest) = name.strip_prefix("BinData/") {
            bin_stems.insert(rest.to_string());
            if let Some((stem, _)) = rest.rsplit_once('.') {
                bin_stems.insert(stem.to_string());
            }
        }
    }
    for (id, href) in &manifest_id_to_href {
        if href.starts_with("BinData/") {
            bin_stems.insert(id.clone());
        }
    }

    // 4 & 5. Verify XML well-formedness & cross-references in header.xml, section*.xml, masterpage*.xml
    let xml_entries: Vec<String> = entry_names
        .iter()
        .filter(|n| {
            n.ends_with(".xml")
                && (n.starts_with("Contents/")
                    || *n == "version.xml"
                    || *n == "settings.xml"
                    || n.starts_with("Chart/"))
        })
        .cloned()
        .collect();

    // If manifest declares encryption, XML entries are encrypted ciphertext — skip plaintext XML checks.
    let is_encrypted = entry_names.contains("META-INF/manifest.xml")
        && read_zip_by_name_string(&mut archive, "META-INF/manifest.xml")
            .ok()
            .is_some_and(|m| crate::parser::hwpx::crypto::is_manifest_encrypted(&m));

    if !is_encrypted {
        for xml_path in &xml_entries {
            match read_zip_by_name_string(&mut archive, xml_path) {
                Ok(xml) => {
                    if let Err(msg) = verify_xml_well_formed(&xml) {
                        report.xml_well_formed = false;
                        report.push_error("HWP2X-E102", xml_path, msg);
                        continue;
                    }
                    if xml_path.starts_with("Contents/section")
                        || xml_path == "Contents/header.xml"
                        || xml_path.starts_with("Contents/masterpage")
                    {
                        let refs = extract_package_refs(&xml);
                        for bin_ref in refs.binary_item_refs {
                            if !bin_ref.is_empty()
                                && !bin_stems.contains(&bin_ref)
                                && !manifest_id_to_href.contains_key(&bin_ref)
                            {
                                report.bindata_refs_valid = false;
                                report.push_error(
                                    "HWP2X-E503",
                                    xml_path,
                                    format!(
                                        "Unresolved binaryItemIDRef '{bin_ref}' (no matching BinData entry)"
                                    ),
                                );
                            }
                        }
                        for chart_ref in refs.chart_refs {
                            if !chart_ref.is_empty() {
                                let normalized = chart_ref.trim_start_matches('/');
                                let resolved = entry_names.contains(normalized)
                                    || entry_names.contains(&format!("Chart/{normalized}"))
                                    || entry_names.contains(&format!("Chart/{normalized}.xml"))
                                    || manifest_id_to_href.contains_key(normalized);
                                if !resolved {
                                    report.bindata_refs_valid = false;
                                    report.push_error(
                                        "HWP2X-E503",
                                        xml_path,
                                        format!("Unresolved chartIDRef '{chart_ref}'"),
                                    );
                                }
                            }
                        }
                        for mp_ref in refs.masterpage_refs {
                            if !mp_ref.is_empty() {
                                let expected = format!("Contents/{mp_ref}.xml");
                                if !entry_names.contains(&expected)
                                    && !manifest_id_to_href.contains_key(&mp_ref)
                                {
                                    report.bindata_refs_valid = false;
                                    report.push_error(
                                        "HWP2X-E503",
                                        xml_path,
                                        format!(
                                            "Unresolved masterPage reference '{mp_ref}' (expected '{expected}')"
                                        ),
                                    );
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    report.xml_well_formed = false;
                    report.push_error(
                        "HWP2X-E102",
                        xml_path,
                        format!("Failed to read UTF-8 XML entry: {e}"),
                    );
                }
            }
        }
    }

    report
}

// ============================================================================
// Internal Helpers
// ============================================================================

fn validate_zip_path(path: &str) -> Result<()> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid HWPX ZIP entry path: '{path}'"
        )));
    }
    for comp in path.split('/') {
        if comp == ".." || comp == "." || comp.is_empty() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unsafe path segment in HWPX ZIP entry: '{path}'"
            )));
        }
    }
    Ok(())
}

fn read_zip_entry_string(archive: &mut ZipArchive<Cursor<&[u8]>>, idx: usize) -> Result<String> {
    let mut entry = archive.by_index(idx)?;
    let mut s = String::new();
    entry.read_to_string(&mut s)?;
    Ok(s)
}

fn read_zip_by_name_string(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<String> {
    let mut entry = archive.by_name(name)?;
    let mut s = String::new();
    entry.read_to_string(&mut s)?;
    Ok(s)
}

fn resolve_container_rootfile(archive: &mut ZipArchive<Cursor<&[u8]>>) -> Option<String> {
    let xml = read_zip_by_name_string(archive, "META-INF/container.xml").ok()?;
    parse_container_rootfile(&xml)
}

fn parse_container_rootfile(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if local_name(e.name().as_ref()) == "rootfile"
                    && let Some(path) = attr_str(&e, "full-path")
                {
                    return Some(path);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

fn parse_hpf_manifest_and_spine(xml: &str) -> (Vec<(String, String)>, Vec<String>) {
    let mut reader = Reader::from_str(xml);
    let mut items = Vec::new();
    let mut spine = Vec::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let lname = local_name(e.name().as_ref());
                if lname == "item" {
                    let id = attr_str(&e, "id").unwrap_or_default();
                    let href = attr_str(&e, "href").unwrap_or_default();
                    if !href.is_empty() {
                        items.push((id, href));
                    }
                } else if lname == "itemref"
                    && let Some(idref) = attr_str(&e, "idref")
                {
                    spine.push(idref);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    (items, spine)
}

#[derive(Default)]
struct ExtractedRefs {
    binary_item_refs: Vec<String>,
    chart_refs: Vec<String>,
    masterpage_refs: Vec<String>,
}

fn extract_package_refs(xml: &str) -> ExtractedRefs {
    let mut reader = Reader::from_str(xml);
    let mut refs = ExtractedRefs::default();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let lname = local_name(e.name().as_ref());
                if let Some(bref) = attr_str(&e, "binaryItemIDRef") {
                    refs.binary_item_refs.push(bref);
                }
                if let Some(cref) = attr_str(&e, "chartIDRef") {
                    refs.chart_refs.push(cref);
                }
                if lname == "masterPage"
                    && let Some(idref) = attr_str(&e, "idRef")
                {
                    refs.masterpage_refs.push(idref);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    refs
}

fn verify_xml_well_formed(xml: &str) -> std::result::Result<(), String> {
    if let Some((idx, ch)) = xml
        .char_indices()
        .find(|&(_, c)| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(format!(
            "Illegal XML 1.0 control character U+{:04X} at byte offset {idx}",
            ch as u32
        ));
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut saw_root = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(_)) | Ok(Event::Empty(_)) => saw_root = true,
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML parse error: {e}")),
            _ => {}
        }
        buf.clear();
    }
    if !saw_root {
        return Err("XML document contains no root element".to_string());
    }
    Ok(())
}

fn mime_for_ext(ext: &str) -> &'static str {
    match ext.trim().to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "emf" => "image/x-emf",
        "wmf" => "image/x-wmf",
        "tif" | "tiff" => "image/tiff",
        "xml" => "application/xml",
        "txt" => "text/plain",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

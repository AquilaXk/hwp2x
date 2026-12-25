//! Surgical In-Place HWP 5.0 CFB, `DocInfo`, and `BodyText/Section*` Stream Patcher.
//!
//! Features:
//! - Verifies `DocInfoSeal` and `SectionSeal` SHA-256 digests (`RecordSeal`) for verbatim
//!   compressed-stream passthrough (zero decompress/recompress!).
//! - Supports selective section re-encoding when ONLY section N changed (even without seals).
//! - Supports paragraph-level surgical patching inside a mutated section using `paragraph_seals`
//!   (reusing untouched raw paragraph record spans verbatim with automatic `PARA_HEADER` MSB
//!   `0x8000_0000` fixup).
//! - Supports selective `BinData/*` replacement/insertion with automatic `HWPTAG_ID_MAPPINGS`
//!   (`0x11`) + `HWPTAG_BIN_DATA` (`0x12`) record patching in `/DocInfo`.
//! - Preserves Root Entry 16-byte CLSID and ALL auxiliary CFB streams (`Scripts/*`, `DocOptions/*`,
//!   `PrvImage`, `\x05HwpSummaryInformation`, unknown `DocInfo`/`BodyText` records, custom storages)
//!   verbatim!
//!
//! 100% deterministic and WASM-safe (zero `SystemTime::now()` calls).

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataBytes, BinDataCompression, BinDataType, DocInfoSeal, DocumentLossless, FileHeader,
    Paragraph, RawRecord, RecordSeal, RichBinDataItem, Section, SectionDef, SectionSeal,
    SummaryInformation,
};
use crate::serializer::cfb_writer::CleanCfbWriter;
use crate::serializer::hwp5::{
    compress_raw_deflate, docinfo, encode_summary_information, encode_utf16le,
    extract_preview_text, section, tags, write_record, write_wstring,
};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

/// Selective `BinData` insertion or replacement operation for HWP 5.0 surgical patching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hwp5BinDataPatch {
    /// Target storage ID (`BIN{id:04X}.{ext}`). When `None`, allocates `max_existing_id + 1`.
    pub storage_id: Option<u16>,
    /// File extension without leading dot (e.g., `"png"`, `"jpg"`, `"ole"`).
    pub extension: String,
    /// Uncompressed binary payload bytes.
    pub bytes: Vec<u8>,
    /// Optional explicit deflate compression override (`None` = follow FileHeader + ext heuristic).
    pub compress: Option<bool>,
}

/// Unified patch plan for [`patch_hwp5_with_plan`].
#[derive(Debug, Clone)]
pub struct Hwp5PatchPlan {
    /// Honor `DocInfoSeal` / `SectionSeal` / `paragraph_seals` SHA-256 verification.
    pub use_seals: bool,
    /// Preserve all auxiliary CFB streams (`Scripts/*`, `DocOptions/*`, `PrvImage`, custom).
    pub preserve_aux_streams: bool,
    /// Regenerate `/PrvText` when any section changed.
    pub update_preview_text: bool,
    /// Selective `BinData` replacements or additions (with automatic `ID_MAPPINGS` + `BIN_DATA` patching).
    pub bin_data_patches: Vec<Hwp5BinDataPatch>,
    /// Optional explicit replacement for `\x05HwpSummaryInformation`.
    pub replace_summary_info: Option<SummaryInformation>,
    /// Force re-encoding specific section indices even if seals match.
    pub force_reencode_sections: BTreeSet<usize>,
    /// Force full `DocInfo` re-encoding.
    pub force_reencode_docinfo: bool,
}

impl Default for Hwp5PatchPlan {
    fn default() -> Self {
        Self {
            use_seals: true,
            preserve_aux_streams: true,
            update_preview_text: true,
            bin_data_patches: Vec::new(),
            replace_summary_info: None,
            force_reencode_sections: BTreeSet::new(),
            force_reencode_docinfo: false,
        }
    }
}

/// Detailed audit report returned by [`patch_hwp5_in_place`] and [`patch_hwp5_with_plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hwp5PatchReport {
    /// CFB streams copied verbatim from the original container (zero re-encode).
    pub reused_streams: Vec<String>,
    /// CFB streams fully re-encoded from the modified model.
    pub reencoded_streams: Vec<String>,
    /// CFB streams surgically patched in-place (record-level `DocInfo` or paragraph-level `Section`).
    pub patched_streams: Vec<String>,
    /// Brand-new CFB streams added to the container.
    pub added_streams: Vec<String>,
    /// Auxiliary CFB streams preserved verbatim (`Scripts/*`, `DocOptions/*`, `PrvImage`, etc.).
    pub preserved_aux_streams: Vec<String>,
    pub root_clsid_preserved: bool,
    pub docinfo_seal_verified: bool,
    pub sections_reused: Vec<usize>,
    pub sections_reencoded: Vec<usize>,
    pub paragraphs_reused: usize,
    pub paragraphs_reencoded: usize,
    pub bin_data_added: usize,
    pub bin_data_replaced: usize,
}

/// Populate `DocInfoSeal`, `SectionSeal`, and per-paragraph `RecordSeal`s on `lossless`
/// directly from the original HWP 5.0 container bytes.
///
/// Call this right after parsing or before mutating a single section/paragraph so subsequent
/// [`patch_hwp5_in_place`] calls can verify SHA-256 seals and pass untouched streams/paragraphs
/// through verbatim.
pub fn seal_hwp5_document_lossless(raw_hwp5: &[u8], lossless: &mut DocumentLossless) -> Result<()> {
    let mut comp = cfb::CompoundFile::open(Cursor::new(raw_hwp5)).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Failed to open HWP5 CFB for sealing: {e}"))
    })?;
    let fh = read_cfb_stream(&mut comp, "/FileHeader")?;
    if fh.len() < 256 {
        return Err(Hwp2xError::InvalidFormat(
            "HWP5 FileHeader shorter than 256 bytes".to_string(),
        ));
    }
    let flags = u32::from_le_bytes([fh[36], fh[37], fh[38], fh[39]]);
    let compressed = (flags & FileHeader::FLAG_COMPRESSED) != 0;

    if comp.exists("/DocInfo") {
        let di_wire = read_cfb_stream(&mut comp, "/DocInfo")?;
        let di_raw = if compressed {
            inflate_raw_deflate(&di_wire)?
        } else {
            di_wire
        };
        let model_bytes = serde_json::to_vec(&lossless.document.doc_info)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Serialize DocInfo for seal: {e}")))?;
        lossless.doc_info_ext.raw_stream = Some(di_raw.clone());
        lossless.doc_info_ext.raw_provenance = Some(DocInfoSeal {
            stream_seal: RecordSeal::create(&model_bytes, &di_raw),
            table_seals: BTreeMap::new(),
        });
    }

    for (sec_idx, sec) in lossless.document.sections.iter().enumerate() {
        let stream_path = format!("/BodyText/Section{sec_idx}");
        if !comp.exists(&stream_path) {
            continue;
        }
        let sec_wire = read_cfb_stream(&mut comp, &stream_path)?;
        let sec_raw = if compressed {
            inflate_raw_deflate(&sec_wire)?
        } else {
            sec_wire
        };
        let sec_model_bytes = serde_json::to_vec(sec)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("Serialize Section for seal: {e}")))?;

        let (para_spans, _tail) = split_section_paragraph_spans(&sec_raw)?;
        let mut paragraph_seals = BTreeMap::new();
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            if let Some(&(start, end)) = para_spans.get(p_idx)
                && let Ok(p_model_bytes) = serde_json::to_vec(para)
            {
                paragraph_seals.insert(
                    p_idx,
                    RecordSeal::create(&p_model_bytes, &sec_raw[start..end]),
                );
            }
        }

        let sd = lossless.section_defs.entry(sec_idx).or_default();
        sd.raw_stream = Some(sec_raw.clone());
        sd.raw_provenance = Some(SectionSeal {
            stream_seal: RecordSeal::create(&sec_model_bytes, &sec_raw),
            paragraph_seals,
        });
    }

    Ok(())
}

/// Surgically patch an existing HWP 5.0 binary container in-place using default [`Hwp5PatchPlan`].
pub fn patch_hwp5_in_place(
    original_hwp5: &[u8],
    modified: &DocumentLossless,
) -> Result<(Vec<u8>, Hwp5PatchReport)> {
    patch_hwp5_with_plan(original_hwp5, modified, &Hwp5PatchPlan::default())
}

/// Surgically patch an existing HWP 5.0 binary container in-place according to `plan`.
pub fn patch_hwp5_with_plan(
    original_hwp5: &[u8],
    modified: &DocumentLossless,
    plan: &Hwp5PatchPlan,
) -> Result<(Vec<u8>, Hwp5PatchReport)> {
    let mut comp = cfb::CompoundFile::open(Cursor::new(original_hwp5))
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Invalid original HWP5 CFB: {e}")))?;
    let mut report = Hwp5PatchReport::default();

    // Extract Root Entry CLSID (16 bytes LE) to preserve OLE identity verbatim.
    let root_clsid: [u8; 16] = comp.root_entry().clsid().to_bytes_le();
    let has_non_zero_clsid = root_clsid != [0u8; 16];

    // Enumerate every existing stream in original CFB.
    let mut orig_streams: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut orig_storages: BTreeSet<String> = BTreeSet::new();
    let entry_paths: Vec<(String, bool)> = comp
        .walk()
        .filter(|e| !e.is_root())
        .map(|e| {
            (
                normalize_cfb_path(&e.path().to_string_lossy()),
                e.is_storage(),
            )
        })
        .collect();
    for (path, is_storage) in entry_paths {
        if is_storage {
            orig_storages.insert(path);
        } else if let Ok(data) = read_cfb_stream(&mut comp, &path) {
            orig_streams.insert(path, data);
        }
    }

    let orig_fh = orig_streams.get("/FileHeader").ok_or_else(|| {
        Hwp2xError::InvalidFormat("Original HWP5 container missing /FileHeader".to_string())
    })?;
    if orig_fh.len() < 256 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Original /FileHeader too short: {} bytes",
            orig_fh.len()
        )));
    }
    let orig_flags = u32::from_le_bytes([orig_fh[36], orig_fh[37], orig_fh[38], orig_fh[39]]);
    let compressed = (orig_flags & FileHeader::FLAG_COMPRESSED) != 0;
    let is_distribution = (orig_flags & FileHeader::FLAG_DISTRIBUTION) != 0;
    if is_distribution {
        return Err(Hwp2xError::Unsupported(
            "In-place surgical patching of distribution-encrypted ViewText HWP5 is not supported"
                .to_string(),
        ));
    }

    // Lazily parse original HWP5 only if we need unsealed diff comparison.
    let orig_parsed_cache: std::cell::OnceCell<Option<crate::model::Document>> =
        std::cell::OnceCell::new();
    let get_orig_doc = || -> Option<&crate::model::Document> {
        orig_parsed_cache
            .get_or_init(|| crate::parser::hwp5::parse_hwp5(original_hwp5).ok())
            .as_ref()
    };

    let mut writer = CleanCfbWriter::new();
    writer.set_root_clsid(root_clsid);
    let _ = has_non_zero_clsid;
    report.root_clsid_preserved = true;

    for storage in &orig_storages {
        writer.create_storage(storage);
    }

    // 1. /FileHeader: copy original 256 bytes verbatim unless track-change flag needs enabling.
    let mut new_fh = [0u8; 256];
    new_fh.copy_from_slice(&orig_fh[..256]);
    let mut new_flags = orig_flags;
    if !modified.doc_info_ext.track_changes.is_empty() {
        new_flags |= FileHeader::FLAG_TRACK_CHANGES;
    }
    new_fh[36..40].copy_from_slice(&new_flags.to_le_bytes());
    writer.write_stream("/FileHeader", new_fh.to_vec());
    if new_fh.as_slice() == &orig_fh[..256] {
        report.reused_streams.push("/FileHeader".to_string());
    } else {
        report.patched_streams.push("/FileHeader".to_string());
    }

    // 2. Resolve BinData patches (existing vs newly inserted).
    let mut existing_bin_ids: BTreeMap<u16, String> = BTreeMap::new();
    for path in orig_streams.keys() {
        if let Some(rest) = path.strip_prefix("/BinData/")
            && let Some(sid) = parse_bin_storage_id(rest)
        {
            existing_bin_ids.insert(sid, path.clone());
        }
    }
    let mut next_bin_id: u16 = existing_bin_ids
        .keys()
        .copied()
        .max()
        .unwrap_or(0)
        .saturating_add(1);

    let mut resolved_bin_patches: Vec<(u16, bool, &Hwp5BinDataPatch)> = Vec::new();
    for bp in &plan.bin_data_patches {
        let sid = match bp.storage_id {
            Some(id) if id > 0 => id,
            _ => {
                let alloc = next_bin_id;
                next_bin_id = next_bin_id.saturating_add(1);
                alloc
            }
        };
        let is_existing = existing_bin_ids.contains_key(&sid);
        resolved_bin_patches.push((sid, is_existing, bp));
    }
    let newly_added_bins: Vec<(u16, &Hwp5BinDataPatch)> = resolved_bin_patches
        .iter()
        .filter(|(_, existing, _)| !*existing)
        .map(|(sid, _, bp)| (*sid, *bp))
        .collect();

    // 3. /DocInfo: verify DocInfoSeal -> reuse verbatim OR surgically patch BIN_DATA/section_count OR re-encode.
    let target_sec_count = modified.document.sections.len().max(1);
    let orig_sec_count = orig_streams
        .keys()
        .filter(|k| k.starts_with("/BodyText/Section"))
        .count();
    let sec_count_changed = target_sec_count != orig_sec_count;

    let docinfo_seal_ok = plan.use_seals
        && !plan.force_reencode_docinfo
        && modified
            .doc_info_ext
            .raw_provenance
            .as_ref()
            .is_some_and(|seal| {
                seal.stream_seal.sealed
                    && serde_json::to_vec(&modified.document.doc_info)
                        .ok()
                        .is_some_and(|mb| seal.stream_seal.matches_model(&mb))
            });
    report.docinfo_seal_verified = docinfo_seal_ok;

    let docinfo_unsealed_unchanged = !docinfo_seal_ok
        && !plan.force_reencode_docinfo
        && modified.doc_info_ext.raw_provenance.is_none()
        && orig_streams.get("/DocInfo").is_some_and(|orig_di_wire| {
            let orig_di_raw = if compressed {
                inflate_raw_deflate(orig_di_wire).ok()
            } else {
                Some(orig_di_wire.clone())
            };
            let encoded_eq = orig_di_raw.as_deref()
                == Some(
                    docinfo::encode_doc_info(&modified.document, Some(modified), false).as_slice(),
                );
            encoded_eq
                || get_orig_doc().is_some_and(|orig_doc| {
                    serde_json::to_vec(&orig_doc.doc_info).ok()
                        == serde_json::to_vec(&modified.document.doc_info).ok()
                })
        });

    let can_reuse_docinfo_base =
        (docinfo_seal_ok || docinfo_unsealed_unchanged) && orig_streams.contains_key("/DocInfo");

    if can_reuse_docinfo_base && newly_added_bins.is_empty() && !sec_count_changed {
        // Verbatim compressed-stream passthrough!
        writer.write_stream("/DocInfo", orig_streams["/DocInfo"].clone());
        report.reused_streams.push("/DocInfo".to_string());
    } else if can_reuse_docinfo_base {
        // Surgical record-level DocInfo patch (BIN_DATA insertion + ID_MAPPINGS + section_count)!
        let orig_di_wire = &orig_streams["/DocInfo"];
        let mut raw_di = if compressed {
            inflate_raw_deflate(orig_di_wire)?
        } else {
            orig_di_wire.clone()
        };
        if sec_count_changed {
            raw_di = surgical_update_docinfo_section_count(&raw_di, target_sec_count as u16)?;
        }
        for (sid, bp) in &newly_added_bins {
            raw_di = surgical_insert_bin_data_record(&raw_di, *sid, &bp.extension, bp.compress)?;
        }
        let encoded_di = if compressed {
            compress_raw_deflate(&raw_di)?
        } else {
            raw_di
        };
        writer.write_stream("/DocInfo", encoded_di);
        report.patched_streams.push("/DocInfo".to_string());
    } else {
        // Full lossless DocInfo re-encode + any explicit plan BIN_DATA additions.
        let mut raw_di = docinfo::encode_doc_info(&modified.document, Some(modified), false);
        for (sid, bp) in &newly_added_bins {
            raw_di = surgical_insert_bin_data_record(&raw_di, *sid, &bp.extension, bp.compress)?;
        }
        let encoded_di = if compressed {
            compress_raw_deflate(&raw_di)?
        } else {
            raw_di
        };
        writer.write_stream("/DocInfo", encoded_di);
        report.reencoded_streams.push("/DocInfo".to_string());
    }

    // 4. /BodyText/Section*: verify SectionSeal -> verbatim reuse, paragraph-level surgical patch, or selective re-encode!
    writer.create_storage("/BodyText");
    let fallback_sec = Section::new(0);
    let mut any_section_changed = false;

    for sec_idx in 0..target_sec_count {
        let sec = modified
            .document
            .sections
            .get(sec_idx)
            .unwrap_or(&fallback_sec);
        let sec_def = modified.section_defs.get(&sec_idx);
        let stream_path = format!("/BodyText/Section{sec_idx}");
        let force_reencode = plan.force_reencode_sections.contains(&sec_idx);

        // 4a. Check full-section SectionSeal SHA-256 match
        let sec_seal_ok = plan.use_seals
            && !force_reencode
            && orig_streams.contains_key(&stream_path)
            && sec_def
                .and_then(|sd| sd.raw_provenance.as_ref())
                .is_some_and(|seal| {
                    seal.stream_seal.sealed
                        && serde_json::to_vec(sec)
                            .ok()
                            .is_some_and(|mb| seal.stream_seal.matches_model(&mb))
                });

        // 4b. Unsealed selective section reuse: compare against original parsed section
        let sec_unsealed_unchanged = !sec_seal_ok
            && !force_reencode
            && orig_streams.contains_key(&stream_path)
            && sec_def.and_then(|sd| sd.raw_provenance.as_ref()).is_none()
            && get_orig_doc()
                .and_then(|d| d.sections.get(sec_idx))
                .is_some_and(|orig_sec| sections_semantically_equal(orig_sec, sec));

        if sec_seal_ok || sec_unsealed_unchanged {
            // Verbatim compressed-stream passthrough!
            writer.write_stream(&stream_path, orig_streams[&stream_path].clone());
            report.reused_streams.push(stream_path);
            report.sections_reused.push(sec_idx);
            continue;
        }

        // 4c. Paragraph-level surgical patching if paragraph_seals exist on SectionSeal
        if plan.use_seals
            && !force_reencode
            && let Some(orig_sec_wire) = orig_streams.get(&stream_path)
            && let Some(para_seals) = sec_def
                .and_then(|sd| sd.raw_provenance.as_ref())
                .map(|s| &s.paragraph_seals)
                .filter(|m| !m.is_empty())
        {
            let orig_sec_raw = if compressed {
                inflate_raw_deflate(orig_sec_wire)?
            } else {
                orig_sec_wire.clone()
            };
            if let Ok((patched_raw, reused_p, reenc_p)) = surgical_patch_section_paragraphs(
                &orig_sec_raw,
                sec,
                sec_idx,
                sec_def,
                Some(modified),
                para_seals,
            ) {
                let encoded = if compressed {
                    compress_raw_deflate(&patched_raw)?
                } else {
                    patched_raw
                };
                writer.write_stream(&stream_path, encoded);
                report.patched_streams.push(stream_path);
                report.sections_reencoded.push(sec_idx);
                report.paragraphs_reused += reused_p;
                report.paragraphs_reencoded += reenc_p;
                any_section_changed = true;
                continue;
            }
        }

        // 4d. Selective full re-encode for ONLY this mutated/added section
        let sec_raw = section::encode_section(sec, sec_idx, sec_def, Some(modified), false);
        let encoded = if compressed {
            compress_raw_deflate(&sec_raw)?
        } else {
            sec_raw
        };
        writer.write_stream(&stream_path, encoded);
        if orig_streams.contains_key(&stream_path) {
            report.reencoded_streams.push(stream_path);
        } else {
            report.added_streams.push(stream_path);
        }
        report.sections_reencoded.push(sec_idx);
        report.paragraphs_reencoded += sec.paragraphs.len().max(1);
        any_section_changed = true;
    }

    // 5. /BinData/*: verbatim passthrough for untouched streams + apply replacements/additions!
    let mut handled_bin_paths: BTreeSet<String> = BTreeSet::new();
    let has_any_bin = !existing_bin_ids.is_empty()
        || !resolved_bin_patches.is_empty()
        || !modified.document.doc_info.bin_data.is_empty()
        || !modified.doc_info_ext.rich_bin_data.is_empty();
    if has_any_bin {
        writer.create_storage("/BinData");
    }

    for (sid, is_existing, bp) in &resolved_bin_patches {
        let ext = if bp.extension.is_empty() {
            "bin"
        } else {
            bp.extension.as_str()
        };
        let target_path = if let Some(old_path) = existing_bin_ids.get(sid) {
            handled_bin_paths.insert(old_path.clone());
            old_path.clone()
        } else {
            format!("/BinData/BIN{sid:04X}.{ext}")
        };
        handled_bin_paths.insert(target_path.clone());
        let should_comp = bp
            .compress
            .unwrap_or_else(|| compressed && !is_precompressed_ext(ext));
        let wire = if should_comp {
            compress_raw_deflate(&bp.bytes)?
        } else {
            bp.bytes.clone()
        };
        writer.write_stream(&target_path, wire);
        if *is_existing {
            report.patched_streams.push(target_path);
            report.bin_data_replaced += 1;
        } else {
            report.added_streams.push(target_path);
            report.bin_data_added += 1;
        }
    }

    // Copy all untouched original /BinData/* streams verbatim!
    for (path, data) in &orig_streams {
        if path.starts_with("/BinData/") && !handled_bin_paths.contains(path) {
            handled_bin_paths.insert(path.clone());
            writer.write_stream(path, data.clone());
            report.reused_streams.push(path.clone());
        }
    }

    // Also materialize any newly added BinData present in `modified` not yet in CFB.
    if !modified.doc_info_ext.rich_bin_data.is_empty() {
        for (idx, item) in modified.doc_info_ext.rich_bin_data.iter().enumerate() {
            let sid = if item.storage_id > 0 {
                item.storage_id
            } else if item.id > 0 {
                item.id
            } else {
                (idx + 1) as u16
            };
            let ext = if item.extension.is_empty() {
                "bin"
            } else {
                item.extension.as_str()
            };
            let path = format!("/BinData/BIN{sid:04X}.{ext}");
            if !handled_bin_paths.contains(&path) && !existing_bin_ids.contains_key(&sid) {
                let raw = match &item.bytes {
                    BinDataBytes::Loaded(b) => b.as_slice(),
                    BinDataBytes::LazyZipEntry { .. } => &[],
                };
                let should_comp = match item.compression {
                    BinDataCompression::Compress => true,
                    BinDataCompression::NoCompress => false,
                    BinDataCompression::Default => compressed && !is_precompressed_ext(ext),
                };
                let wire = if should_comp {
                    compress_raw_deflate(raw)?
                } else {
                    raw.to_vec()
                };
                handled_bin_paths.insert(path.clone());
                writer.write_stream(&path, wire);
                report.added_streams.push(path);
                report.bin_data_added += 1;
            }
        }
    }

    // 6. /\x05HwpSummaryInformation
    let summary_path = "/\x05HwpSummaryInformation";
    if let Some(new_sum) = &plan.replace_summary_info {
        writer.write_stream(summary_path, encode_summary_information(new_sum));
        if orig_streams.contains_key(summary_path) {
            report.patched_streams.push(summary_path.to_string());
        } else {
            report.added_streams.push(summary_path.to_string());
        }
    } else if let Some(orig_sum) = orig_streams.get(summary_path) {
        writer.write_stream(summary_path, orig_sum.clone());
        report.reused_streams.push(summary_path.to_string());
        report.preserved_aux_streams.push(summary_path.to_string());
    }

    // 7. /PrvText
    if plan.update_preview_text && any_section_changed {
        let prv = extract_preview_text(&modified.document);
        writer.write_stream("/PrvText", encode_utf16le(&prv));
        if orig_streams.contains_key("/PrvText") {
            report.patched_streams.push("/PrvText".to_string());
        } else {
            report.added_streams.push("/PrvText".to_string());
        }
    } else if let Some(orig_prv) = orig_streams.get("/PrvText") {
        writer.write_stream("/PrvText", orig_prv.clone());
        report.reused_streams.push("/PrvText".to_string());
    }

    // 8. ALL other auxiliary streams verbatim (Scripts/*, DocOptions/*, PrvImage, custom streams)
    if plan.preserve_aux_streams {
        for (path, data) in &orig_streams {
            if path == "/FileHeader"
                || path == "/DocInfo"
                || path == summary_path
                || path == "/PrvText"
                || path.starts_with("/BodyText/")
                || path.starts_with("/BinData/")
            {
                continue;
            }
            writer.write_stream(path, data.clone());
            report.reused_streams.push(path.clone());
            report.preserved_aux_streams.push(path.clone());
        }
    }

    let bytes = writer.finish()?;
    Ok((bytes, report))
}

// ============================================================================
// Surgical Record-Level DocInfo Patchers
// ============================================================================

/// Canonical `DocInfo` record tag ordering for locating insertion points when count was `0`.
const DOCINFO_TAG_ORDER: &[u16] = &[
    tags::DOCUMENT_PROPERTIES,
    tags::ID_MAPPINGS,
    tags::BIN_DATA,
    tags::FACE_NAME,
    tags::BORDER_FILL,
    tags::CHAR_SHAPE,
    tags::TAB_DEF,
    tags::NUMBERING,
    tags::BULLET,
    tags::PARA_SHAPE,
    tags::STYLE,
    tags::MEMO_SHAPE,
    tags::TRACK_CHANGE_AUTHOR,
    tags::TRACK_CHANGE,
    tags::TRACKCHANGE_CONFIG,
    tags::FORBIDDEN_CHAR,
    tags::COMPATIBLE_DOCUMENT,
    tags::LAYOUT_COMPATIBILITY,
];

/// Surgically insert a single framed record into a raw (uncompressed) HWP 5.0 `DocInfo` stream,
/// optionally incrementing `id_mappings_slot` inside `HWPTAG_ID_MAPPINGS` (`0x11`) while leaving
/// every other record byte-identical.
pub fn surgical_insert_docinfo_record(
    raw_docinfo: &[u8],
    tag_id: u16,
    level: u16,
    payload: &[u8],
    id_mappings_slot: Option<usize>,
) -> Result<Vec<u8>> {
    let mut records = decode_all_raw_records(raw_docinfo)?;

    // 1. Update ID_MAPPINGS slot count if requested
    if let Some(slot) = id_mappings_slot {
        let id_map_rec = records
            .iter_mut()
            .find(|r| r.tag_id == tags::ID_MAPPINGS)
            .ok_or_else(|| {
                Hwp2xError::InvalidFormat("DocInfo stream missing HWPTAG_ID_MAPPINGS".to_string())
            })?;
        let needed_len = (slot + 1) * 4;
        if id_map_rec.data.len() < needed_len {
            id_map_rec.data.resize(needed_len, 0);
        }
        let off = slot * 4;
        let cur = i32::from_le_bytes([
            id_map_rec.data[off],
            id_map_rec.data[off + 1],
            id_map_rec.data[off + 2],
            id_map_rec.data[off + 3],
        ]);
        let next = cur.saturating_add(1);
        id_map_rec.data[off..off + 4].copy_from_slice(&next.to_le_bytes());
    }

    // 2. Locate exact insertion index (after last existing record with `tag_id`, or canonical slot)
    let insert_idx = if let Some(last_pos) = records.iter().rposition(|r| r.tag_id == tag_id) {
        last_pos + 1
    } else if let Some(target_rank) = DOCINFO_TAG_ORDER.iter().position(|&t| t == tag_id) {
        let mut pos = records.len();
        for (i, rec) in records.iter().enumerate() {
            if let Some(rank) = DOCINFO_TAG_ORDER.iter().position(|&t| t == rec.tag_id)
                && rank > target_rank
            {
                pos = i;
                break;
            }
        }
        pos
    } else {
        records.len()
    };

    records.insert(insert_idx, RawRecord::new(tag_id, level, payload.to_vec()));

    let mut out = Vec::with_capacity(raw_docinfo.len() + payload.len() + 8);
    for rec in &records {
        rec.encode_to(&mut out);
    }
    Ok(out)
}

/// Surgically insert a `HWPTAG_BIN_DATA` (`0x12`) record and increment `ID_MAPPINGS[0]`
/// in an existing raw `DocInfo` stream.
pub fn surgical_insert_bin_data_record(
    raw_docinfo: &[u8],
    storage_id: u16,
    extension: &str,
    compress: Option<bool>,
) -> Result<Vec<u8>> {
    let comp = match compress {
        Some(true) => BinDataCompression::Compress,
        Some(false) => BinDataCompression::NoCompress,
        None => BinDataCompression::Default,
    };
    let item = RichBinDataItem {
        id: storage_id,
        data_type: BinDataType::Embedding,
        compression: comp,
        storage_id,
        extension: extension.to_string(),
        ..RichBinDataItem::default()
    };
    let mut payload = Vec::new();
    payload.extend_from_slice(&item.encode_hwp5_attr().to_le_bytes());
    payload.extend_from_slice(&storage_id.to_le_bytes());
    write_wstring(&mut payload, extension);

    surgical_insert_docinfo_record(raw_docinfo, tags::BIN_DATA, 1, &payload, Some(0))
}

/// Surgically patch `section_count: u16` inside `HWPTAG_DOCUMENT_PROPERTIES` (`0x10`)
/// without disturbing any other record in `DocInfo`.
pub fn surgical_update_docinfo_section_count(
    raw_docinfo: &[u8],
    section_count: u16,
) -> Result<Vec<u8>> {
    let mut records = decode_all_raw_records(raw_docinfo)?;
    let dp = records
        .iter_mut()
        .find(|r| r.tag_id == tags::DOCUMENT_PROPERTIES)
        .ok_or_else(|| {
            Hwp2xError::InvalidFormat(
                "DocInfo stream missing HWPTAG_DOCUMENT_PROPERTIES".to_string(),
            )
        })?;
    if dp.data.len() < 2 {
        return Err(Hwp2xError::InvalidFormat(
            "DOCUMENT_PROPERTIES record shorter than 2 bytes".to_string(),
        ));
    }
    dp.data[0..2].copy_from_slice(&section_count.to_le_bytes());

    let mut out = Vec::with_capacity(raw_docinfo.len());
    for rec in &records {
        rec.encode_to(&mut out);
    }
    Ok(out)
}

// ============================================================================
// Surgical Paragraph-Level Section Stream Patcher
// ============================================================================

/// Surgically patch a raw (uncompressed) `BodyText/Section*` stream at paragraph granularity.
///
/// Untouched paragraphs whose `RecordSeal` matches `serde_json::to_vec(para)` are spliced
/// verbatim from `raw_section` with ONLY bit 31 (`0x8000_0000`) of `PARA_HEADER.nchars`
/// adjusted to reflect whether the paragraph is now the last paragraph in the section.
/// Dirty or newly inserted paragraphs are cleanly re-encoded via `section::encode_paragraph`.
/// Trailing non-paragraph section tail records (e.g. `MasterPage` / `MemoList`) are preserved verbatim.
pub fn surgical_patch_section_paragraphs(
    raw_section: &[u8],
    modified_sec: &Section,
    sec_idx: usize,
    sec_def: Option<&SectionDef>,
    lossless: Option<&DocumentLossless>,
    paragraph_seals: &BTreeMap<usize, RecordSeal>,
) -> Result<(Vec<u8>, usize, usize)> {
    let (para_spans, tail_start) = split_section_paragraph_spans(raw_section)?;
    let paras: Vec<Paragraph> = if modified_sec.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        modified_sec.paragraphs.clone()
    };

    let mut out = Vec::with_capacity(raw_section.len());
    let mut reused = 0usize;
    let mut reencoded = 0usize;

    for (p_idx, para) in paras.iter().enumerate() {
        let is_first = p_idx == 0;
        let is_last = p_idx + 1 == paras.len();

        let can_reuse = paragraph_seals.get(&p_idx).is_some_and(|seal| {
            seal.sealed
                && serde_json::to_vec(para)
                    .ok()
                    .is_some_and(|mb| seal.matches_model(&mb))
        });

        if can_reuse && let Some(&(start, end)) = para_spans.get(p_idx) {
            let mut slice = raw_section[start..end].to_vec();
            fixup_para_header_msb(&mut slice, is_last)?;
            out.extend_from_slice(&slice);
            reused += 1;
            continue;
        }

        let para_ext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, p_idx)));
        let sec_ctx = is_first.then_some(section::SectionPrefixCtx {
            sec: modified_sec,
            sec_def,
        });
        section::encode_paragraph(&mut out, para, 0, is_last, sec_ctx, para_ext);
        reencoded += 1;
    }

    if tail_start < raw_section.len() {
        out.extend_from_slice(&raw_section[tail_start..]);
    }

    Ok((out, reused, reencoded))
}

fn fixup_para_header_msb(para_bytes: &mut [u8], is_last: bool) -> Result<()> {
    if para_bytes.len() < 8 {
        return Err(Hwp2xError::InvalidFormat(
            "Sealed PARA_HEADER slice too short for MSB fixup".to_string(),
        ));
    }
    let header = u32::from_le_bytes([para_bytes[0], para_bytes[1], para_bytes[2], para_bytes[3]]);
    let raw_size = (header >> 20) & 0xFFF;
    let payload_off = if raw_size == RawRecord::EXTENDED_SIZE_SENTINEL {
        8usize
    } else {
        4usize
    };
    if para_bytes.len() < payload_off + 4 {
        return Err(Hwp2xError::InvalidFormat(
            "Sealed PARA_HEADER payload too short for nchars MSB fixup".to_string(),
        ));
    }
    let mut nchars = u32::from_le_bytes([
        para_bytes[payload_off],
        para_bytes[payload_off + 1],
        para_bytes[payload_off + 2],
        para_bytes[payload_off + 3],
    ]);
    if is_last {
        nchars |= 0x8000_0000;
    } else {
        nchars &= 0x7FFF_FFFF;
    }
    para_bytes[payload_off..payload_off + 4].copy_from_slice(&nchars.to_le_bytes());
    Ok(())
}

/// Partition an uncompressed section record stream into `(para_spans, tail_byte_offset)`.
fn split_section_paragraph_spans(raw_section: &[u8]) -> Result<(Vec<(usize, usize)>, usize)> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    let mut cur_start: Option<usize> = None;
    let mut tail_start = raw_section.len();

    while pos < raw_section.len() {
        let (rec, consumed) = RawRecord::decode_from(&raw_section[pos..]).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!(
                "Truncated or invalid HWP5 record at offset {pos} in section stream"
            ))
        })?;
        if rec.level == 0 {
            if rec.tag_id == tags::PARA_HEADER {
                if let Some(s) = cur_start.replace(pos) {
                    spans.push((s, pos));
                }
            } else {
                if let Some(s) = cur_start.take() {
                    spans.push((s, pos));
                }
                tail_start = pos;
                break;
            }
        }
        pos += consumed;
    }

    if let Some(s) = cur_start.take() {
        spans.push((s, pos));
        tail_start = pos;
    }

    Ok((spans, tail_start))
}

// ============================================================================
// Internal Utilities
// ============================================================================

fn decode_all_raw_records(stream: &[u8]) -> Result<Vec<RawRecord>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < stream.len() {
        let (rec, consumed) = RawRecord::decode_from(&stream[pos..]).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!("Invalid HWP5 record at byte offset {pos}"))
        })?;
        out.push(rec);
        pos += consumed;
    }
    Ok(out)
}

fn inflate_raw_deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut dec = DeflateDecoder::new(data);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("Failed to inflate HWP5 stream: {e}")))?;
    Ok(out)
}

fn read_cfb_stream<R: Read + std::io::Seek>(
    comp: &mut cfb::CompoundFile<R>,
    path: &str,
) -> Result<Vec<u8>> {
    let mut stream = comp.open_stream(path).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Failed to open CFB stream '{path}': {e}"))
    })?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).map_err(|e| {
        Hwp2xError::InvalidFormat(format!("Failed to read CFB stream '{path}': {e}"))
    })?;
    Ok(buf)
}

fn normalize_cfb_path(raw: &str) -> String {
    let trimmed = raw.trim_start_matches('/');
    format!("/{trimmed}")
}

fn parse_bin_storage_id(name: &str) -> Option<u16> {
    let stem = name.split('.').next()?;
    let hex = stem
        .strip_prefix("BIN")
        .or_else(|| stem.strip_prefix("bin"))?;
    u16::from_str_radix(hex, 16).ok().filter(|&id| id > 0)
}

fn is_precompressed_ext(ext: &str) -> bool {
    matches!(
        ext.trim().to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "webp"
    )
}

fn sections_semantically_equal(a: &Section, b: &Section) -> bool {
    serde_json::to_vec(a).ok() == serde_json::to_vec(b).ok()
}

/// Ensure `write_record` import stays available for future extensions.
#[allow(dead_code)]
fn _frame_record_helper(tag_id: u16, level: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    write_record(&mut out, tag_id, level, payload);
    out
}

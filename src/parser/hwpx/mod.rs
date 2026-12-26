pub mod controls;
pub mod crypto;
pub mod header;
pub mod manifest;
pub mod section;
pub mod shapes;

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataBytes, BinDataCompression, BinDataItem, BinDataStatus, BinDataType, DocInfo, DocInfoExt,
    DocProperties, Document, DocumentFormat, DocumentLossless, DocumentSummary, DocumentVersion,
    FileHeader, Preview, PreviewImage, RichBinDataItem, SectionDef, SourceFormat, SourceProvenance,
    SummaryInformation, UnknownPreservation,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Cursor, Read};
use zip::ZipArchive;

pub const ZIP_MAGIC: [u8; 4] = [0x50, 0x4B, 0x03, 0x04];

/// Maximum uncompressed size allowed for `META-INF/manifest.xml` (4 MiB).
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

pub fn parse_hwpx(bytes: &[u8]) -> Result<Document> {
    parse_hwpx_with_password(bytes, None)
}

/// Parse an HWPX archive, optionally decrypting ODF 1.2 `<encryption-data>` entries with `password`.
pub fn parse_hwpx_with_password(bytes: &[u8], password: Option<&str>) -> Result<Document> {
    Ok(parse_hwpx_lossless(bytes, password)?.document)
}

/// Parse an HWPX archive into the full lossless [`DocumentLossless`] IR envelope,
/// capturing `version.xml`, `container.xml`, `manifest.xml`, `content.hpf`, `settings.xml`,
/// `masterpage*.xml`, `Preview/*`, `BinData/*`, `Chart/*`, `DocInfoExt`, `SectionDef`,
/// `ParagraphExt`, `RichTable`, and `UnknownPreservation`.
pub fn parse_hwpx_lossless(bytes: &[u8], password: Option<&str>) -> Result<DocumentLossless> {
    parse_hwpx_lossless_with_limits(bytes, password, &crate::parser::ParseLimits::standard())
}

/// Parse an HWPX archive into [`DocumentLossless`] with explicit fail-closed
/// [`crate::parser::ParseLimits`].
pub fn parse_hwpx_lossless_with_limits(
    bytes: &[u8],
    password: Option<&str>,
    limits: &crate::parser::ParseLimits,
) -> Result<DocumentLossless> {
    if bytes.len() > limits.max_input_bytes {
        return Err(Hwp2xError::LimitExceeded(format!(
            "HWPX input ({} bytes) exceeds maximum allowed limit ({} bytes)",
            bytes.len(),
            limits.max_input_bytes
        )));
    }
    let cursor = Cursor::new(bytes);
    let mut archive = ZipArchive::new(cursor)?;
    crate::zip_util::validate_zip_archive_security(bytes, &mut archive, limits.max_entries)?;

    let mut budget = HwpxReadBudget::new(limits);

    let mut entry_names: Vec<String> = Vec::with_capacity(archive.len());
    let mut lower_to_exact: HashMap<String, String> = HashMap::new();
    let mut header_path_scan: Option<String> = None;
    let mut manifest_path: Option<String> = None;
    let mut container_path: Option<String> = None;
    let mut version_path: Option<String> = None;
    let mut settings_path: Option<String> = None;
    let mut content_hpf_scan: Option<String> = None;
    let mut prv_text_path: Option<String> = None;
    let mut prv_image_path: Option<String> = None;
    let mut section_names_scan: Vec<String> = Vec::new();
    let mut masterpage_names_scan: Vec<String> = Vec::new();
    let mut bin_names: Vec<String> = Vec::new();
    let mut chart_names: Vec<String> = Vec::new();

    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name()?.into_owned();
        let lower = name.trim_start_matches('/').to_ascii_lowercase();
        if lower_to_exact.contains_key(&lower) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HWPX archive contains duplicate entry (case-insensitive collision): '{name}'"
            )));
        }
        entry_names.push(name.clone());
        lower_to_exact.insert(lower.clone(), name.clone());

        if lower == "contents/header.xml" {
            header_path_scan = Some(name);
        } else if lower == "meta-inf/manifest.xml" {
            manifest_path = Some(name);
        } else if lower == "meta-inf/container.xml" {
            container_path = Some(name);
        } else if lower == "version.xml" {
            version_path = Some(name);
        } else if lower == "settings.xml" {
            settings_path = Some(name);
        } else if lower == "contents/content.hpf" {
            content_hpf_scan = Some(name);
        } else if lower == "preview/prvtext.txt" {
            prv_text_path = Some(name);
        } else if lower.starts_with("preview/prvimage") {
            prv_image_path = Some(name);
        } else if lower.starts_with("contents/section") && lower.ends_with(".xml") {
            section_names_scan.push(name);
        } else if lower.starts_with("contents/masterpage") && lower.ends_with(".xml") {
            masterpage_names_scan.push(name);
        } else if lower.starts_with("bindata/") {
            bin_names.push(name);
        } else if lower.starts_with("chart/") && lower.ends_with(".xml") {
            chart_names.push(name);
        }
    }

    // 1. Encryption manifest (META-INF/manifest.xml) — strictly bounded read
    let mut enc_map: HashMap<String, crypto::OdfEncryptionInfo> = HashMap::new();
    let mut is_encrypted = false;
    if let Some(ref mpath) = manifest_path {
        let raw = read_hwpx_raw_bounded(
            &mut archive,
            mpath,
            budget.max_entry_bytes.min(MAX_MANIFEST_BYTES),
            &mut budget,
        )?;
        if let Ok(ms) = String::from_utf8(raw) {
            let parsed_enc = crypto::parse_manifest_encryption_map(&ms)?;
            if !parsed_enc.is_empty() || crypto::is_manifest_encrypted(&ms) {
                is_encrypted = true;
                if password.is_none() {
                    return Err(Hwp2xError::Unsupported(
                        "Password-encrypted HWPX file requires a password".to_string(),
                    ));
                }
                enc_map = parsed_enc;
            }
        }
    }

    let mut consumed_paths: HashSet<String> = HashSet::new();
    consumed_paths.insert("mimetype".to_string());
    if let Some(ref p) = manifest_path {
        consumed_paths.insert(p.trim_start_matches('/').to_ascii_lowercase());
    }

    // 2. version.xml
    let mut doc_version = DocumentVersion {
        major: 1,
        minor: 2,
        build: 0,
        revision: 0,
    };
    if let Some(ref vpath) = version_path {
        consumed_paths.insert(vpath.trim_start_matches('/').to_ascii_lowercase());
        let raw = read_hwpx_entry(&mut archive, vpath, &enc_map, password, &mut budget)?;
        if let Ok(s) = String::from_utf8(raw) {
            match manifest::parse_version_xml(&s) {
                Ok(vinfo) => doc_version = vinfo.to_document_version(),
                Err(e) if is_doctype_security_error(&e) => return Err(e),
                Err(_) => {}
            }
        }
    }

    // 3. META-INF/container.xml -> locate content.hpf
    let mut hpf_path = content_hpf_scan.clone();
    if let Some(ref cpath) = container_path {
        consumed_paths.insert(cpath.trim_start_matches('/').to_ascii_lowercase());
        let raw = read_hwpx_entry(&mut archive, cpath, &enc_map, password, &mut budget)?;
        if let Ok(s) = String::from_utf8(raw) {
            match manifest::parse_container_xml(&s) {
                Ok(cinfo) => {
                    if let Some(found) = cinfo.content_hpf_path() {
                        let norm = found.trim_start_matches('/').to_ascii_lowercase();
                        if let Some(exact) = lower_to_exact.get(&norm) {
                            hpf_path = Some(exact.clone());
                        }
                    }
                }
                Err(e) if is_doctype_security_error(&e) => return Err(e),
                Err(_) => {}
            }
        }
    }

    // 4. Contents/content.hpf -> OPF metadata, manifest items, spine order
    let mut pkg_info = manifest::HwpxPackageInfo::default();
    if let Some(ref ppath) = hpf_path {
        consumed_paths.insert(ppath.trim_start_matches('/').to_ascii_lowercase());
        let raw = read_hwpx_entry(&mut archive, ppath, &enc_map, password, &mut budget)?;
        if let Ok(s) = String::from_utf8(raw) {
            match manifest::parse_content_hpf(&s) {
                Ok(parsed_pkg) => pkg_info = parsed_pkg,
                Err(e) if is_doctype_security_error(&e) => return Err(e),
                Err(_) => {}
            }
        }
    }

    // 5. BinData/* (sorted deterministically, also registering OPF manifest item IDs!)
    bin_names.sort();
    let mut bin_lookup: HashMap<String, u16> = HashMap::new();
    let mut bin_items: Vec<BinDataItem> = Vec::new();
    let mut rich_bin_items: Vec<RichBinDataItem> = Vec::new();
    let mut href_to_bin_id: HashMap<String, u16> = HashMap::new();

    for (idx, bname) in bin_names.into_iter().enumerate() {
        let lower_bname = bname.trim_start_matches('/').to_ascii_lowercase();
        consumed_paths.insert(lower_bname.clone());
        match read_hwpx_entry(&mut archive, &bname, &enc_map, password, &mut budget) {
            Ok(data) => {
                let short = bname.rsplit('/').next().unwrap_or(&bname).to_string();
                let ext = short.rsplit('.').next().unwrap_or("bin").to_string();
                let id = (idx + 1) as u16;
                let short_lower = short.to_ascii_lowercase();
                let stem_lower = short
                    .rsplit_once('.')
                    .map(|(s, _)| s)
                    .unwrap_or(&short)
                    .to_ascii_lowercase();
                bin_lookup.entry(stem_lower).or_insert(id);
                bin_lookup.entry(short_lower).or_insert(id);
                bin_lookup.entry(lower_bname.clone()).or_insert(id);
                href_to_bin_id.insert(lower_bname, id);

                rich_bin_items.push(RichBinDataItem {
                    id,
                    data_type: BinDataType::Embedding,
                    compression: BinDataCompression::Default,
                    status: BinDataStatus::Success,
                    abs_path: None,
                    rel_path: Some(bname.clone()),
                    storage_id: id,
                    extension: ext.clone(),
                    bytes: BinDataBytes::Loaded(data.clone()),
                    raw_data: None,
                });
                bin_items.push(BinDataItem {
                    id,
                    name: short,
                    ext,
                    data,
                });
            }
            Err(e) if e.is_limit_exceeded() => return Err(e),
            Err(_) => {}
        }
    }

    // Register OPF manifest IDs for BinData items (e.g., `<opf:item id="image1" href="BinData/image1.png"/>`).
    for item in pkg_info.bin_data_items() {
        let norm_href = item.href.trim_start_matches('/').to_ascii_lowercase();
        if let Some(&id) = href_to_bin_id.get(&norm_href) {
            bin_lookup.entry(item.id.to_ascii_lowercase()).or_insert(id);
        }
    }

    // 6. Chart/*
    chart_names.sort();
    let mut chart_xmls: HashMap<String, String> = HashMap::new();
    let mut preservation = UnknownPreservation::default();
    for cname in chart_names {
        let norm = cname.trim_start_matches('/').to_ascii_lowercase();
        match read_hwpx_entry(&mut archive, &cname, &enc_map, password, &mut budget) {
            Ok(raw) => {
                preservation
                    .hwpx_aux_entries
                    .insert(cname.clone(), raw.clone());
                if let Ok(xml) = String::from_utf8(raw) {
                    let base = norm.rsplit('/').next().unwrap_or(&norm).to_string();
                    chart_xmls.insert(norm.clone(), xml.clone());
                    chart_xmls.entry(base).or_insert(xml);
                }
            }
            Err(e) if e.is_limit_exceeded() => return Err(e),
            Err(_) => {}
        }
        consumed_paths.insert(norm);
    }

    // 7. Contents/header.xml (prefer OPF manifest path, fallback to scan)
    let header_path = pkg_info
        .header_path()
        .and_then(|h| {
            lower_to_exact
                .get(&h.trim_start_matches('/').to_ascii_lowercase())
                .cloned()
        })
        .or(header_path_scan);

    let (mut doc_info, mut doc_info_ext, mut doc_properties) = if let Some(hpath) = header_path {
        consumed_paths.insert(hpath.trim_start_matches('/').to_ascii_lowercase());
        let raw = read_hwpx_entry(&mut archive, &hpath, &enc_map, password, &mut budget)?;
        let s = String::from_utf8(raw).map_err(|e| {
            Hwp2xError::InvalidFormat(format!("HWPX header.xml is not valid UTF-8: {e}"))
        })?;
        let parsed = header::parse_header_xml_full_with_bins(&s, &bin_lookup)?;
        preservation.merge(parsed.preservation);
        (parsed.doc_info, parsed.doc_info_ext, parsed.doc_properties)
    } else {
        (
            DocInfo::default(),
            DocInfoExt::default(),
            DocProperties::default(),
        )
    };
    doc_info.bin_data = bin_items;
    doc_info_ext.rich_bin_data = rich_bin_items;

    // 8. settings.xml (preserve raw bytes in hwpx_aux_entries AND extract caret position)
    if let Some(ref spath) = settings_path {
        let norm = spath.trim_start_matches('/').to_ascii_lowercase();
        match read_hwpx_entry(&mut archive, spath, &enc_map, password, &mut budget) {
            Ok(raw) => {
                preservation
                    .hwpx_aux_entries
                    .insert(spath.clone(), raw.clone());
                if let Ok(s) = String::from_utf8(raw) {
                    match manifest::parse_settings_xml(&s) {
                        Ok(settings) => {
                            doc_properties.caret_list_id = settings.caret_list_id;
                            doc_properties.caret_para_id = settings.caret_para_id;
                            doc_properties.caret_char_pos = settings.caret_pos;
                        }
                        Err(e) if is_doctype_security_error(&e) => return Err(e),
                        Err(_) => {}
                    }
                }
            }
            Err(e) if e.is_limit_exceeded() => return Err(e),
            Err(_) => {}
        }
        consumed_paths.insert(norm);
    }

    // 9. Preview/PrvText.txt & Preview/PrvImage.*
    let mut preview_text: Option<String> = None;
    let mut preview_image: Option<PreviewImage> = None;
    if let Some(ref pt_path) = prv_text_path {
        let norm = pt_path.trim_start_matches('/').to_ascii_lowercase();
        match read_hwpx_entry(&mut archive, pt_path, &enc_map, password, &mut budget) {
            Ok(raw) => {
                preview_text = decode_preview_text(&raw);
                preservation.hwpx_aux_entries.insert(pt_path.clone(), raw);
            }
            Err(e) if e.is_limit_exceeded() => return Err(e),
            Err(_) => {}
        }
        consumed_paths.insert(norm);
    }
    if let Some(ref pi_path) = prv_image_path {
        let norm = pi_path.trim_start_matches('/').to_ascii_lowercase();
        match read_hwpx_entry(&mut archive, pi_path, &enc_map, password, &mut budget) {
            Ok(raw) => {
                preservation
                    .hwpx_aux_entries
                    .insert(pi_path.clone(), raw.clone());
                preview_image = Some(PreviewImage::from_bytes(raw));
            }
            Err(e) if e.is_limit_exceeded() => return Err(e),
            Err(_) => {}
        }
        consumed_paths.insert(norm);
    }
    let preview = if preview_text.is_some() || preview_image.is_some() {
        Some(Preview {
            text: preview_text,
            image: preview_image,
        })
    } else {
        None
    };

    // 10. External Contents/masterpage*.xml entries
    let mut masterpage_map: HashMap<
        String,
        (crate::model::MasterPage, crate::model::RichMasterPage),
    > = HashMap::new();
    let mut mp_paths: Vec<(Option<String>, String)> = Vec::new();
    for (id, href) in pkg_info.masterpage_paths() {
        let norm = href.trim_start_matches('/').to_ascii_lowercase();
        if let Some(exact) = lower_to_exact.get(&norm) {
            mp_paths.push((Some(id), exact.clone()));
        }
    }
    for mpath in masterpage_names_scan {
        if !mp_paths.iter().any(|(_, p)| p == &mpath) {
            mp_paths.push((None, mpath));
        }
    }
    for (opf_id, mpath) in mp_paths {
        let norm = mpath.trim_start_matches('/').to_ascii_lowercase();
        consumed_paths.insert(norm.clone());
        match read_hwpx_entry(&mut archive, &mpath, &enc_map, password, &mut budget) {
            Ok(raw) => {
                if let Ok(xml) = String::from_utf8(raw) {
                    match section::parse_masterpage_xml(&xml, &bin_lookup, &chart_xmls) {
                        Ok(pair) => {
                            let stem = mpath
                                .rsplit('/')
                                .next()
                                .unwrap_or(&mpath)
                                .trim_end_matches(".xml")
                                .trim_end_matches(".XML")
                                .to_ascii_lowercase();
                            masterpage_map.insert(stem, pair.clone());
                            masterpage_map.insert(norm, pair.clone());
                            if let Some(id) = opf_id {
                                masterpage_map.insert(id.to_ascii_lowercase(), pair);
                            }
                        }
                        Err(e) if is_doctype_security_error(&e) => return Err(e),
                        Err(_) => {}
                    }
                }
            }
            Err(e) if e.is_limit_exceeded() => return Err(e),
            Err(_) => {}
        }
    }

    // 11. Resolve section order: OPF spine first, fallback to numeric-sorted Contents/section*.xml
    let mut section_names: Vec<String> = Vec::new();
    for sp in pkg_info.section_paths() {
        let norm = sp.trim_start_matches('/').to_ascii_lowercase();
        if let Some(exact) = lower_to_exact.get(&norm)
            && !section_names.contains(exact)
        {
            section_names.push(exact.clone());
        }
    }
    if section_names.is_empty() {
        section_names_scan.sort_by_key(|name| {
            let stem = name
                .rsplit('/')
                .next()
                .unwrap_or(name)
                .trim_end_matches(".xml")
                .trim_end_matches(".XML");
            let digits: String = stem.chars().skip_while(|c| !c.is_ascii_digit()).collect();
            (digits.parse::<usize>().unwrap_or(usize::MAX), name.clone())
        });
        section_names = section_names_scan;
    }

    if section_names.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "HWPX archive contains no Contents/section*.xml entries".to_string(),
        ));
    }

    // 12. Parse all sections + attach referenced external masterpages
    let mut sections = Vec::with_capacity(section_names.len());
    let mut section_defs: BTreeMap<usize, SectionDef> = BTreeMap::new();
    let mut paragraph_exts: BTreeMap<(usize, usize), crate::model::ParagraphExt> = BTreeMap::new();
    let mut rich_tables: BTreeMap<u32, crate::model::RichTable> = BTreeMap::new();

    for (idx, spath) in section_names.iter().enumerate() {
        consumed_paths.insert(spath.trim_start_matches('/').to_ascii_lowercase());
        let raw = read_hwpx_entry(&mut archive, spath, &enc_map, password, &mut budget)?;
        let xml = String::from_utf8(raw).map_err(|e| {
            Hwp2xError::InvalidFormat(format!("HWPX {spath} is not valid UTF-8: {e}"))
        })?;
        let mut parsed = section::parse_section_xml_full(idx, &xml, &bin_lookup, &chart_xmls)?;

        // Attach referenced external master pages (Contents/masterpage*.xml)
        for mp_ref in &parsed.master_page_refs {
            let key = mp_ref.trim_start_matches('/').to_ascii_lowercase();
            if let Some((leg_mp, rich_mp)) = masterpage_map.get(&key) {
                parsed.section.master_pages.push(leg_mp.clone());
                parsed.section_def.master_pages.push(rich_mp.clone());
            }
        }
        // Fallback: if section 0 declares no explicit masterPage idRef and has no inline masterPages,
        // attach `masterpage0` if present in archive (matches Hancom `masterPageCnt="1"` without idRef child).
        if idx == 0
            && parsed.section.master_pages.is_empty()
            && parsed.master_page_refs.is_empty()
            && let Some((leg_mp, rich_mp)) = masterpage_map.get("masterpage0")
        {
            parsed.section.master_pages.push(leg_mp.clone());
            parsed.section_def.master_pages.push(rich_mp.clone());
        }

        for (p_idx, pext) in parsed.paragraph_exts {
            paragraph_exts.insert((idx, p_idx), pext);
        }
        for (tid, rtbl) in parsed.rich_tables {
            rich_tables.insert(tid, rtbl);
        }
        preservation.merge(parsed.preservation);
        section_defs.insert(idx, parsed.section_def);
        sections.push(parsed.section);
    }

    // 13. Preserve any unmodeled auxiliary ZIP entries verbatim (Scripts/*, container.rdf, etc.)
    for ename in entry_names {
        let norm = ename.trim_start_matches('/').to_ascii_lowercase();
        if !consumed_paths.contains(&norm) {
            match read_hwpx_entry(&mut archive, &ename, &enc_map, password, &mut budget) {
                Ok(raw) => {
                    preservation.hwpx_aux_entries.insert(ename, raw);
                }
                Err(e) if e.is_limit_exceeded() => return Err(e),
                Err(_) => {}
            }
        }
    }

    doc_properties.section_count = sections.len().max(1) as u16;

    let mut file_header = FileHeader {
        version: doc_version,
        ..FileHeader::default()
    };
    file_header.set_flag(FileHeader::FLAG_COMPRESSED, true);
    file_header.set_flag(FileHeader::FLAG_ENCRYPTED, is_encrypted);
    if !doc_info_ext.track_changes.is_empty() {
        file_header.set_flag(FileHeader::FLAG_TRACK_CHANGES, true);
    }

    let layout_compat = doc_info_ext
        .compatible_document
        .as_ref()
        .and_then(|c| c.layout_compatibility);

    let summary: DocumentSummary = pkg_info.summary;
    let summary_info: SummaryInformation = pkg_info.summary_info;

    let document = Document {
        format: DocumentFormat::Hwpx,
        version: doc_version,
        summary,
        doc_info,
        sections,
        unsupported_elements: Vec::new(),
    };

    Ok(DocumentLossless {
        document,
        file_header,
        doc_properties,
        summary_info,
        preview,
        doc_info_ext,
        section_defs,
        paragraph_exts,
        rich_tables,
        provenance: SourceProvenance {
            original_format: SourceFormat::Hwpx,
            container_lineage: vec![SourceFormat::Hwpx],
            originating_version: Some(doc_version),
            layout_compatibility: layout_compat,
        },
        preservation,
    })
}

fn decode_preview_text(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with(&[0xFF, 0xFE]) && raw.len() >= 2 {
        let units: Vec<u16> = raw[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return Some(s.trim_start_matches('\u{feff}').to_string());
    }
    Some(String::from_utf8_lossy(raw).into_owned())
}

struct HwpxReadBudget {
    max_entry_bytes: u64,
    max_total_bytes: u64,
    total_read: u64,
}

impl HwpxReadBudget {
    fn new(limits: &crate::parser::ParseLimits) -> Self {
        Self {
            max_entry_bytes: limits.max_entry_bytes as u64,
            max_total_bytes: limits.max_total_uncompressed_bytes as u64,
            total_read: 0,
        }
    }

    fn remaining(&self) -> u64 {
        self.max_total_bytes.saturating_sub(self.total_read)
    }

    fn charge(&mut self, bytes: u64, entry_path: &str) -> Result<()> {
        self.total_read = self.total_read.saturating_add(bytes);
        if self.total_read > self.max_total_bytes {
            return Err(Hwp2xError::LimitExceeded(format!(
                "HWPX cumulative uncompressed size ({} bytes) exceeds {} byte security ceiling at '{entry_path}'",
                self.total_read, self.max_total_bytes
            )));
        }
        Ok(())
    }
}

fn is_doctype_security_error(err: &Hwp2xError) -> bool {
    matches!(err, Hwp2xError::InvalidFormat(msg) if msg.contains("DOCTYPE"))
}

fn read_hwpx_raw_bounded<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    entry_path: &str,
    max_entry_bytes: u64,
    budget: &mut HwpxReadBudget,
) -> Result<Vec<u8>> {
    let raw = crate::zip_util::read_zip_name_bounded(
        archive,
        entry_path,
        max_entry_bytes,
        crate::zip_util::DEFAULT_MAX_DECOMPRESSION_RATIO,
    )?;
    budget.charge(raw.len() as u64, entry_path)?;
    Ok(raw)
}

fn read_hwpx_entry<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    entry_path: &str,
    enc_map: &HashMap<String, crypto::OdfEncryptionInfo>,
    password: Option<&str>,
    budget: &mut HwpxReadBudget,
) -> Result<Vec<u8>> {
    let raw = read_hwpx_raw_bounded(archive, entry_path, budget.max_entry_bytes, budget)?;

    let enc_info = enc_map.get(entry_path).or_else(|| {
        let trimmed = entry_path.trim_start_matches('/');
        enc_map.get(trimmed).or_else(|| {
            enc_map
                .iter()
                .find(|(k, _)| k.trim_start_matches('/').eq_ignore_ascii_case(trimmed))
                .map(|(_, v)| v)
        })
    });

    if let Some(info) = enc_info {
        let pw = password.ok_or_else(|| {
            Hwp2xError::Unsupported("Password-encrypted HWPX file requires a password".to_string())
        })?;
        // `raw.len()` was already charged to `budget.total_read`; bound plaintext so neither
        // single-entry (`max_entry_bytes`) nor cumulative (`max_total_bytes`) ceilings can be exceeded.
        let raw_len = raw.len() as u64;
        let max_plain = budget
            .max_entry_bytes
            .min(budget.remaining().saturating_add(raw_len));
        let decrypted = crypto::decrypt_hwpx_entry_bounded(&raw, pw, info, max_plain)?;
        let extra = (decrypted.len() as u64).saturating_sub(raw_len);
        budget.charge(extra, entry_path)?;
        Ok(decrypted)
    } else {
        Ok(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Alignment, ArrowStyle, AutoNumKind, BorderLineStyle, BreakLatinWord, BreakNonLatinWord,
        CenterLineKind, CharOverlapBorder, CheckState, ColumnType, CompatibleTargetProgram,
        DiagonalShape, Document, DrawingGeometry, FillBrush, FormControlKind, GradientKind,
        HatchStyle, ImageEffect, ImageFillMode, LineNumberRestart, NumberFormat, OutlineType,
        PageBinding, PageBorderBasis, PageNumPosition, Paragraph, PreviewImageFormat,
        RichFieldKind, RichInlineControl, RubyPosition, ScriptGroup, ShadowType, StyleKind,
        SymMark, TrackChangeKind, TrackChangeMarkerKind, UnderlineKind, VideoType,
    };
    use crate::serializer::hwpx::serialize_hwpx;
    use crate::units::{ColorRef, HwpUnit};
    use std::io::Write;
    use std::path::PathBuf;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    #[test]
    fn encrypted_hwpx_password_roundtrip() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs = vec![Paragraph::from_text("비밀 HWPX 테스트 문서")];
        let plain_zip = serialize_hwpx(&doc).expect("serialize plain hwpx");

        let mut src = ZipArchive::new(Cursor::new(&plain_zip)).unwrap();
        let mut out_buf = Cursor::new(Vec::new());
        let mut writer = ZipWriter::new(&mut out_buf);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let password = "hwpx-secret-password";

        let mut enc_entries = Vec::new();
        for i in 0..src.len() {
            let (name, data) = crate::zip_util::read_zip_index_bytes(&mut src, i).unwrap();
            if name.eq_ignore_ascii_case("META-INF/manifest.xml") {
                continue;
            }
            if name.eq_ignore_ascii_case("Contents/header.xml")
                || name.eq_ignore_ascii_case("Contents/section0.xml")
            {
                let mut info = crypto::OdfEncryptionInfo::aes128_pbkdf2_sha256(
                    &name,
                    b"0123456789abcdef".to_vec(),
                    *b"fedcba9876543210",
                    1024,
                );
                info.compressed = true;
                let cipher = crypto::encrypt_hwpx_entry_with_info(&data, password, &mut info)
                    .expect("encrypt hwpx entry");
                enc_entries.push(info);
                writer.start_file(&name, stored).unwrap();
                writer.write_all(&cipher).unwrap();
            } else {
                writer.start_file(&name, stored).unwrap();
                writer.write_all(&data).unwrap();
            }
        }
        let manifest_xml = crypto::build_manifest_encryption_xml(&enc_entries);
        writer.start_file("META-INF/manifest.xml", stored).unwrap();
        writer.write_all(manifest_xml.as_bytes()).unwrap();
        writer.finish().unwrap();

        let enc_hwpx = out_buf.into_inner();

        let err_no_pw = parse_hwpx(&enc_hwpx).unwrap_err();
        assert!(matches!(err_no_pw.root_cause(), Hwp2xError::Unsupported(_)));
        assert!(parse_hwpx_with_password(&enc_hwpx, Some("wrong-pw")).is_err());

        let parsed = parse_hwpx_with_password(&enc_hwpx, Some(password))
            .expect("decrypt and parse encrypted HWPX");
        assert_eq!(
            parsed.sections[0].paragraphs[0].plain_text(),
            "비밀 HWPX 테스트 문서"
        );
    }

    #[test]
    fn deep_header_lossless_7script_borders_char_para_numbering_trackchange_unknown() {
        let xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<hh:head xmlns:hh="http://www.hancom.co.kr/hwpml/2011/head"
         xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core"
         xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph"
         version="1.5" secCnt="2">
  <hh:beginNum page="3" footnote="5" endnote="7" pic="2" tbl="4" equation="6"/>
  <hh:refList>
    <hh:fontfaces itemCnt="7">
      <hh:fontface lang="HANGUL" fontCnt="1">
        <hh:font id="0" face="함초롬바탕" type="TTF" isEmbedded="1" binaryItemIDRef="font0">
          <hh:substFont face="Noto Serif KR" type="TTF" isEmbedded="0"/>
          <hh:typeInfo familyType="FCAT_MYUNGJO" serifStyle="2" weight="5" proportion="3" contrast="4" strokeVariation="1" armStyle="2" letterform="3" midline="4" xHeight="5"/>
        </hh:font>
      </hh:fontface>
      <hh:fontface lang="LATIN" fontCnt="1">
        <hh:font id="0" face="Times New Roman" type="TTF" isEmbedded="0"/>
      </hh:fontface>
      <hh:fontface lang="HANJA" fontCnt="1"><hh:font id="0" face="HCR Batang" type="HFT"/></hh:fontface>
      <hh:fontface lang="JAPANESE" fontCnt="1"><hh:font id="0" face="MS Mincho" type="TTF"/></hh:fontface>
      <hh:fontface lang="OTHER" fontCnt="1"><hh:font id="0" face="Arial" type="TTF"/></hh:fontface>
      <hh:fontface lang="SYMBOL" fontCnt="1"><hh:font id="0" face="Symbol" type="TTF"/></hh:fontface>
      <hh:fontface lang="USER" fontCnt="1"><hh:font id="0" face="CustomFont" type="TTF"/></hh:fontface>
    </hh:fontfaces>
    <hh:borderFills itemCnt="3">
      <hh:borderFill id="1" threeD="1" shadow="1" centerLine="CROSS" breakCellSeparateLine="1">
        <hh:slash type="ALL" Crooked="1" isCounter="1"/>
        <hh:backSlash type="CENTER" Crooked="0" isCounter="0"/>
        <hh:leftBorder type="DOUBLE_WAVE" width="0.4 mm" color="#112233"/>
        <hh:rightBorder type="THIN_THICK" width="0.5 mm" color="#445566"/>
        <hh:topBorder type="THICK_3D" width="1.0 mm" color="#778899"/>
        <hh:bottomBorder type="SLIM_3D_REVERSE_LIGHTING" width="0.25 mm" color="#AABBCC"/>
        <hh:diagonal type="WAVE" width="0.3 mm" color="#FF0000"/>
        <hc:fillBrush>
          <hc:winBrush faceColor="#FFEEAA" hatchColor="#223344" hatchStyle="CROSS_DIAGONAL" alpha="128"/>
        </hc:fillBrush>
      </hh:borderFill>
      <hh:borderFill id="2" threeD="0" shadow="0" centerLine="NONE" breakCellSeparateLine="0">
        <hc:fillBrush>
          <hc:gradation type="RADIAL" angle="45" centerX="30" centerY="70" step="255" blur="10" stepCenter="60" alpha="200">
            <hc:color value="#FF0000" pos="0"/>
            <hc:color value="#0000FF" pos="100"/>
          </hc:gradation>
        </hc:fillBrush>
      </hh:borderFill>
      <hh:borderFill id="3" threeD="0" shadow="0" centerLine="NONE" breakCellSeparateLine="0">
        <hc:fillBrush>
          <hc:imgBrush mode="CENTER_ZOOM">
            <hc:img binaryItemIDRef="image1" bright="70" contrast="-50" effect="GRAY_SCALE" alpha="90"/>
          </hc:imgBrush>
        </hc:fillBrush>
      </hh:borderFill>
    </hh:borderFills>
    <hh:charProperties itemCnt="1">
      <hh:charPr id="0" height="1200" textColor="#112233" shadeColor="#FFFF00" useFontSpace="1" useKerning="1" symMark="DOT_ABOVE" borderFillIDRef="1">
        <hh:fontRef hangul="0" latin="0" hanja="0" japanese="0" other="0" symbol="0" user="0"/>
        <hh:ratio hangul="95" latin="105" hanja="100" japanese="100" other="100" symbol="100" user="100"/>
        <hh:spacing hangul="-5" latin="10" hanja="0" japanese="0" other="0" symbol="0" user="0"/>
        <hh:relSz hangul="100" latin="90" hanja="100" japanese="100" other="100" symbol="100" user="100"/>
        <hh:offset hangul="0" latin="15" hanja="0" japanese="0" other="0" symbol="0" user="0"/>
        <hh:bold/>
        <hh:italic/>
        <hh:underline type="BOTTOM" shape="DOUBLE_SLIM" color="#0000FF"/>
        <hh:strikeout shape="DASH" color="#FF0000"/>
        <hh:outline type="THICK"/>
        <hh:shadow type="CONTINUOUS" color="#888888" offsetX="12" offsetY="-8"/>
        <hh:emboss/>
        <hh:supscript/>
      </hh:charPr>
    </hh:charProperties>
    <hh:tabProperties itemCnt="1">
      <hh:tabPr id="0" autoTabLeft="1" autoTabRight="1">
        <hh:tabItem pos="7200" type="DECIMAL" leader="WAVE"/>
      </hh:tabPr>
    </hh:tabProperties>
    <hh:numberings itemCnt="1">
      <hh:numbering id="1" start="1">
        <hh:paraHead level="1" start="1" align="LEFT" useInstWidth="1" autoIndent="1" widthAdjust="0" textOffsetType="PERCENT" textOffset="50" numFormat="DIGIT" charPrIDRef="4294967295">^1.</hh:paraHead>
        <hh:paraHead level="10" start="3" align="RIGHT" useInstWidth="0" autoIndent="0" widthAdjust="100" textOffsetType="HWPUNIT" textOffset="400" numFormat="CIRCLE_DIGIT" charPrIDRef="0">(^10)</hh:paraHead>
      </hh:numbering>
    </hh:numberings>
    <hh:bullets itemCnt="1">
      <hh:bullet id="1" char="▪" checkedChar="☑" useImage="1">
        <hc:img binaryItemIDRef="image1" bright="0" contrast="0" effect="REAL_PIC" alpha="0"/>
        <hh:paraHead level="1" align="CENTER" widthAdjust="50" textOffsetType="HWPUNIT" textOffset="300" charPrIDRef="0"/>
      </hh:bullet>
    </hh:bullets>
    <hh:paraProperties itemCnt="2">
      <hh:paraPr id="0" tabPrIDRef="0" condense="20" fontLineHeight="1" snapToGrid="0" suppressLineNumbers="1">
        <hh:align horizontal="DISTRIBUTE_SPACE" vertical="CENTER"/>
        <hh:heading type="NUMBER" idRef="1" level="2"/>
        <hh:breakSetting breakLatinWord="HYPHENATION" breakNonLatinWord="KEEP_WORD" widowOrphan="1" keepWithNext="1" keepLines="1" pageBreakBefore="1" lineWrap="BREAK"/>
        <hh:autoSpacing eAsianEng="1" eAsianNum="1"/>
        <hp:switch>
          <hp:case hp:required-namespace="http://www.hancom.co.kr/hwpml/2016/HwpUnitChar">
            <hh:margin>
              <hc:intent value="-400" unit="HWPUNIT"/>
              <hc:left value="1500" unit="HWPUNIT"/>
              <hc:right value="500" unit="CHAR"/>
              <hc:prev value="200" unit="HWPUNIT"/>
              <hc:next value="300" unit="HWPUNIT"/>
            </hh:margin>
            <hh:lineSpacing type="FIXED" value="1800" unit="HWPUNIT"/>
          </hp:case>
          <hp:default>
            <hh:margin>
              <hc:left value="3000" unit="HWPUNIT"/>
            </hh:margin>
            <hh:lineSpacing type="PERCENT" value="160" unit="HWPUNIT"/>
          </hp:default>
        </hp:switch>
        <hh:border borderFillIDRef="1" offsetLeft="100" offsetRight="200" offsetTop="300" offsetBottom="400" connect="1" ignoreMargin="1"/>
      </hh:paraPr>
      <hh:paraPr id="1">
        <hh:breakSetting breakNonLatinWord="BREAK_WORD"/>
      </hh:paraPr>
    </hh:paraProperties>
    <hh:styles itemCnt="1">
      <hh:style id="0" type="CHAR" name="강조" engName="Emphasis" paraPrIDRef="0" charPrIDRef="0" nextStyleIDRef="0" langID="1042" lockForm="1"/>
    </hh:styles>
    <hh:memoProperties itemCnt="1">
      <hh:memoPr id="1" width="15591" lineWidth="0.25 mm" lineType="DASH" lineColor="#112233" fillColor="#FFFFEE" activeColor="#FFEEAA" memoType="NOMAL"/>
    </hh:memoProperties>
    <hh:trackChanges itemCnt="1">
      <hh:trackChange id="7" type="DELETE" date="2026-10-20T12:00:00Z" authorID="2" hide="0" charshapeID="0"/>
    </hh:trackChanges>
    <hh:trackChangeAuthors itemCnt="1">
      <hh:trackChangeAuthor id="2" name="홍길동" mark="1" color="#CC0000"/>
    </hh:trackChangeAuthors>
    <hh:forbiddenWordList>
      <hh:forbiddenWord>.,!?</hh:forbiddenWord>
      <hh:forbiddenWord>([</hh:forbiddenWord>
    </hh:forbiddenWordList>
  </hh:refList>
  <hh:compatibleDocument targetProgram="MS_WORD">
    <hh:layoutCompatibility><hh:applyFontWeightToBold/></hh:layoutCompatibility>
  </hh:compatibleDocument>
  <hh:trackchageConfig flags="56"/>
  <hh:customVendorExt foo="bar"><hh:child>payload</hh:child></hh:customVendorExt>
</hh:head>"##;

        let parsed = header::parse_header_xml_full(xml).expect("parse full header");
        assert_eq!(parsed.doc_properties.section_count, 2);
        assert_eq!(parsed.doc_properties.page_start_num, 3);
        assert_eq!(parsed.doc_properties.equation_start_num, 6);

        // 7-script fonts + PANOSE + substFont
        for script in ScriptGroup::ALL {
            assert_eq!(parsed.doc_info_ext.fonts_by_script.bucket(script).len(), 1);
        }
        let kr = &parsed
            .doc_info_ext
            .fonts_by_script
            .bucket(ScriptGroup::Hangul)[0];
        assert_eq!(kr.name, "함초롬바탕");
        assert!(kr.is_embedded);
        assert_eq!(kr.subst_font.as_ref().unwrap().face, "Noto Serif KR");
        assert_eq!(kr.panose.unwrap().family_type, 1);
        assert_eq!(kr.panose.unwrap().x_height, 5);

        // Rich border fills (solid/hatch, gradient, image, 18 line styles, diagonal, 3D/shadow)
        let bf1 = &parsed.doc_info_ext.rich_border_fills[0];
        assert!(bf1.three_d && bf1.shadow && bf1.break_cell_separate_line);
        assert_eq!(bf1.center_line, CenterLineKind::Cross);
        assert_eq!(bf1.slash_diagonal.shape, DiagonalShape::LeftTopToBothEdges);
        assert!(bf1.slash_diagonal.crooked && bf1.slash_diagonal.is_counter);
        assert_eq!(bf1.left.style, BorderLineStyle::DoubleWave);
        assert_eq!(bf1.right.style, BorderLineStyle::SlimThick);
        assert_eq!(bf1.top.style, BorderLineStyle::Thick3D);
        assert_eq!(bf1.bottom.style, BorderLineStyle::Slim3DReverse);
        assert_eq!(bf1.diagonal_edge.style, BorderLineStyle::Wave);
        match &bf1.fill {
            FillBrush::Solid(s) => {
                assert_eq!(s.background_color, Some(ColorRef::rgb(0xFF, 0xEE, 0xAA)));
                assert_eq!(s.hatch_style, Some(HatchStyle::CrossDiagonal));
                assert_eq!(s.alpha, 128);
            }
            other => panic!("expected Solid fill, got {other:?}"),
        }
        match &parsed.doc_info_ext.rich_border_fills[1].fill {
            FillBrush::Gradient(g) => {
                assert_eq!(g.kind, GradientKind::Radial);
                assert_eq!(g.angle_deg, 45);
                assert_eq!(g.colors.len(), 2);
                assert_eq!(g.alpha, 200);
            }
            other => panic!("expected Gradient fill, got {other:?}"),
        }
        match &parsed.doc_info_ext.rich_border_fills[2].fill {
            FillBrush::Image(im) => {
                assert_eq!(im.mode, ImageFillMode::CenterZoom);
                assert_eq!(im.brightness, 70);
                assert_eq!(im.contrast, -50);
                assert_eq!(im.effect, ImageEffect::GrayScale);
                assert_eq!(im.alpha, 90);
            }
            other => panic!("expected Image fill, got {other:?}"),
        }

        // Rich CharShape
        let cs = &parsed.doc_info.char_shapes[0];
        assert_eq!(cs.ratios[0], 95);
        assert_eq!(cs.ratios[1], 105);
        assert_eq!(cs.spacings[0], -5);
        assert_eq!(cs.spacings[1], 10);
        assert_eq!(cs.rel_sizes[1], 90);
        assert_eq!(cs.char_offsets[1], 15);
        assert_eq!(cs.underline, UnderlineKind::Bottom);
        assert_eq!(cs.underline_shape, BorderLineStyle::DoubleSlim);
        assert!(cs.strikeout);
        assert_eq!(cs.strikeout_shape, BorderLineStyle::Dash);
        assert_eq!(cs.outline_type, OutlineType::Thick);
        assert_eq!(cs.shadow_type, ShadowType::Continuous);
        assert_eq!(cs.shadow_offset_x, 12);
        assert_eq!(cs.shadow_offset_y, -8);
        assert_eq!(cs.sym_mark, SymMark::DotAbove);
        assert!(cs.use_font_space && cs.use_kerning && cs.emboss && cs.superscript);
        assert_eq!(cs.border_fill_id, Some(1));

        // Tab, 10-level Numbering, Bullet
        assert_eq!(
            parsed.doc_info_ext.rich_tab_defs[0].stops[0].leader,
            BorderLineStyle::Wave
        );
        let num = &parsed.doc_info_ext.rich_numberings[0];
        assert_eq!(num.levels[0].format_string, "^1.");
        assert_eq!(num.levels[9].format_string, "(^10)");
        assert_eq!(num.levels[9].num_format, NumberFormat::CircledDigit);
        assert_eq!(num.levels[9].start_number, 3);
        let bul = &parsed.doc_info_ext.rich_bullets[0];
        assert_eq!(bul.bullet_char, '▪');
        assert_eq!(bul.check_bullet_char, Some('☑'));
        assert!(bul.use_image && bul.image_fill.is_some());

        // Rich ParaShape (switch/case preferred over default, inverted breakNonLatinWord!)
        let ps0 = &parsed.doc_info.para_shapes[0];
        assert_eq!(ps0.alignment, Alignment::DistributeSpace);
        assert_eq!(ps0.break_latin_word, BreakLatinWord::Hyphenation);
        assert_eq!(ps0.break_non_latin_word, BreakNonLatinWord::Char);
        assert!(
            ps0.widow_orphan
                && ps0.keep_with_next
                && ps0.keep_lines_together
                && ps0.page_break_before
        );
        assert!(ps0.auto_space_ea_en && ps0.auto_space_ea_num);
        assert_eq!(ps0.condense, 20);
        assert!(!ps0.snap_to_grid);
        assert_eq!(ps0.margin_left, HwpUnit::new(1500)); // case=1500, NOT default=3000!
        assert_eq!(ps0.indent, HwpUnit::new(-400));
        assert!(ps0.unit_provenance.unwrap().right_is_char);
        assert!(ps0.border_connect && ps0.border_ignore_margin);
        assert_eq!(
            parsed.doc_info.para_shapes[1].break_non_latin_word,
            BreakNonLatinWord::Word
        );

        // Style, Memo, TrackChange, Forbidden, Compatible, Unknown XML
        assert_eq!(parsed.doc_info_ext.rich_styles[0].kind, StyleKind::Char);
        assert!(parsed.doc_info_ext.rich_styles[0].lock_form);
        assert_eq!(
            parsed.doc_info_ext.memo_shapes[0].line_type,
            BorderLineStyle::Dash
        );
        assert_eq!(
            parsed.doc_info_ext.track_changes[0].kind,
            TrackChangeKind::Delete
        );
        assert_eq!(parsed.doc_info_ext.track_change_authors[0].name, "홍길동");
        assert_eq!(
            parsed
                .doc_info_ext
                .track_change_config
                .as_ref()
                .unwrap()
                .flags,
            56
        );
        assert_eq!(
            parsed
                .doc_info_ext
                .forbidden_chars
                .as_ref()
                .unwrap()
                .leading_forbidden,
            ".,!?"
        );
        assert_eq!(
            parsed
                .doc_info_ext
                .compatible_document
                .as_ref()
                .unwrap()
                .target_program,
            CompatibleTargetProgram::MsWord
        );
        assert_eq!(parsed.preservation.unknown_xml_elements.len(), 1);
        assert!(
            parsed.preservation.unknown_xml_elements[0]
                .raw_xml
                .contains("customVendorExt")
        );
    }

    #[test]
    fn deep_section_all_shapes_forms_inline_controls_fields_and_unknown_xml() {
        let xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<hs:sec xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section"
        xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph"
        xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core">
  <hp:p id="1" paraPrIDRef="0" styleIDRef="0">
    <hp:run charPrIDRef="0">
      <hp:secPr textDirection="HORIZONTAL" spaceColumns="1134" tabStopVal="4000" outlineShapeIDRef="2" memoShapeIDRef="1" masterPageCnt="1">
        <hp:grid lineGrid="100" charGrid="200"/>
        <hp:startNum pageStartsOn="ODD" page="2" pic="3" tbl="4" equation="5"/>
        <hp:visibility hideFirstHeader="1" hideFirstFooter="0" hideFirstMasterPage="1" border="HIDE_FIRST" fill="SHOW_ALL" hideFirstPageNum="1"/>
        <hp:lineNumberShape restartType="PAGE" countBy="5" distance="500" startNumber="1"/>
        <hp:pagePr landscape="NARROWLY" width="59528" height="84188" gutterType="LEFT_RIGHT">
          <hp:margin left="5669" right="5669" top="4251" bottom="4251" header="2834" footer="2834" gutter="500"/>
        </hp:pagePr>
        <hp:footNotePr>
          <hp:autoNumFormat type="CIRCLED_DIGIT" suffixChar=")" supscript="1"/>
          <hp:noteLine length="-2" type="DASH" width="0.2 mm" color="#333333"/>
          <hp:noteSpacing betweenNotes="200" belowLine="400" aboveLine="600"/>
          <hp:numbering type="ON_PAGE" newNum="1"/>
          <hp:placement place="MERGED_COLUMN" beneathText="1"/>
        </hp:footNotePr>
        <hp:endNotePr>
          <hp:autoNumFormat type="ROMAN_LOWER" suffixChar="."/>
          <hp:placement place="END_OF_SECTION" beneathText="0"/>
        </hp:endNotePr>
        <hp:pageBorderFill type="BOTH" borderFillIDRef="2" textBorder="PAPER" headerInside="1" footerInside="1" fillArea="PAGE">
          <hp:offset left="1417" right="1417" top="1417" bottom="1417"/>
        </hp:pageBorderFill>
        <hp:masterPage idRef="masterpage0"/>
      </hp:secPr>
      <hp:ctrl>
        <hp:colPr type="BALANCED_NEWSPAPER" colCount="2" layout="LEFT" sameSz="0" sameGap="1134">
          <hp:colSz width="20000" gap="1134"/>
          <hp:colSz width="25000" gap="0"/>
          <hp:colLine type="SOLID" width="0.12 mm" color="#000000"/>
        </hp:colPr>
      </hp:ctrl>
      <hp:ctrl>
        <hp:fieldBegin id="101" type="CLICK_HERE" name="author_field" editable="1" dirty="0" fieldid="999">
          <hp:parameters cnt="2">
            <hp:stringParam name="Command">이름 입력;도움말</hp:stringParam>
          </hp:parameters>
        </hp:fieldBegin>
      </hp:ctrl>
      <hp:t>홍길동<hp:tab width="4000" type="RIGHT" leader="DOT"/><hp:fwSpace/><hp:nbSpace/><hp:hyphen/><hp:titleMark ignore="0"/><hp:markpenBegin color="#FFFF00"/>형광<hp:markpenEnd/><hp:insertBegin TcId="7" paraend="0"/>추가<hp:insertEnd TcId="7"/></hp:t>
      <hp:ctrl><hp:fieldEnd beginIDRef="101" fieldid="999"/></hp:ctrl>
      <hp:ctrl><hp:bookmark name="sec_top"/></hp:ctrl>
      <hp:ctrl><hp:indexmark><hp:firstKey>한글</hp:firstKey><hp:secondKey>문서</hp:secondKey></hp:indexmark></hp:ctrl>
      <hp:ctrl><hp:hiddenComment><hp:subList><hp:p id="2"><hp:run charPrIDRef="0"><hp:t>숨은 설명</hp:t></hp:run></hp:p></hp:subList></hp:hiddenComment></hp:ctrl>
      <hp:ctrl><hp:autoNum num="1" numType="TABLE"><hp:autoNumFormat type="DIGIT" prefixChar="[" suffixChar="]"/></hp:autoNum></hp:ctrl>
      <hp:ctrl><hp:newNum num="5" numType="PAGE"/></hp:ctrl>
      <hp:ctrl><hp:pageNum pos="BOTTOM_CENTER" formatType="DIGIT" sideChar="-"/></hp:ctrl>
      <hp:ctrl><hp:pageNumCtrl pageStartsOn="ODD"/></hp:ctrl>
      <hp:ctrl><hp:pageHiding hideHeader="1" hideFooter="1" hidePageNum="1"/></hp:ctrl>
      <hp:dutmal posType="TOP" align="CENTER" szRatio="50"><hp:mainText>漢字</hp:mainText><hp:subText>한자</hp:subText></hp:dutmal>
      <hp:compose composeText="12" circleType="SHAPE_CIRCLE" charSz="80"><hp:charPr prIDRef="0"/></hp:compose>
    </hp:run>
  </hp:p>
  <hp:p id="10" paraPrIDRef="0" styleIDRef="0">
    <hp:run charPrIDRef="0">
      <hp:line><hp:lineShape color="#FF0000" width="0.5 mm" headStyle="ARROW" headSz="LARGE_LARGE" tailStyle="FILLED_CIRCLE"/><hp:startPt x="0" y="0"/><hp:endPt x="5000" y="1000"/></hp:line>
      <hp:rect ratio="25"><hp:sz width="8000" height="4000"/><hp:pt0 x="0" y="0"/><hp:pt1 x="8000" y="0"/><hp:pt2 x="8000" y="4000"/><hp:pt3 x="0" y="4000"/></hp:rect>
      <hp:ellipse hasArcPr="1" arcType="PIE"><hp:center x="1000" y="1000"/><hp:ax1 x="2000" y="1000"/><hp:ax2 x="1000" y="2000"/></hp:ellipse>
      <hp:arc type="CHORD"><hp:center x="500" y="500"/><hp:ax1 x="1000" y="500"/><hp:ax2 x="500" y="1000"/></hp:arc>
      <hp:polygon><hp:pt x="0" y="0"/><hp:pt x="1000" y="0"/><hp:pt x="500" y="1000"/></hp:polygon>
      <hp:curve><hp:seg type="LINE" x1="0" y1="0" x2="1000" y2="0"/><hp:seg type="CURVE" x1="1000" y1="0" x2="2000" y2="1000"/></hp:curve>
      <hp:connectLine type="STROKE_BOTH"><hp:startPt x="0" y="0" subjectIDRef="1" subjectIdx="0"/><hp:endPt x="3000" y="2000" subjectIDRef="2" subjectIdx="1"/><hp:controlPoints><hp:point x="1500" y="0"/></hp:controlPoints></hp:connectLine>
      <hp:container>
        <hp:rect ratio="10"><hp:sz width="2000" height="1000"/></hp:rect>
        <hp:line><hp:startPt x="0" y="0"/><hp:endPt x="1000" y="1000"/></hp:line>
      </hp:container>
      <hp:textart text="글맵시"><hp:textartPr fontName="맑은 고딕" textShape="ARCH_UP" align="CENTER"/></hp:textart>
      <hp:ole binaryItemIDRef="ole1" drawAspect="CONTENT"><hp:extent x="4000" y="3000"/></hp:ole>
      <hp:video videotype="WEB" webTag="https://example.com/v.mp4"><hp:sz width="16000" height="9000"/></hp:video>
      <hp:btn name="b1" caption="확인"/>
      <hp:checkBtn name="c1" caption="동의" checked="CHECKED"/>
      <hp:radioBtn name="r1" caption="옵션A" checked="UNCHECKED"/>
      <hp:comboBox name="cb1"><hp:listItem value="k1" displayText="서울" selected="1"/><hp:listItem value="k2" displayText="부산"/></hp:comboBox>
      <hp:listBox name="lb1"><hp:listItem value="a" displayText="항목1"/></hp:listBox>
      <hp:edit name="e1" multiLine="1" readOnly="1"><hp:text>초기값</hp:text></hp:edit>
      <hp:scrollBar name="s1" type="HORIZONTAL" min="0" max="100" value="42" page="10"/>
      <hp:equation baseUnit="1200"><hp:script>a^2 + b^2 = c^2</hp:script></hp:equation>
    </hp:run>
  </hp:p>
  <hp:futureExtension attr="v1">opaque</hp:futureExtension>
</hs:sec>"##;

        let parsed = section::parse_section_xml_full(0, xml, &HashMap::new(), &HashMap::new())
            .expect("parse deep section");

        // secPr
        assert!(parsed.section.page_def.landscape);
        assert_eq!(
            parsed.section_def.page_def.binding,
            PageBinding::DuplexSided
        );
        assert_eq!(
            parsed.section_def.footnote_shape.number_format,
            NumberFormat::CircledDigit
        );
        assert_eq!(
            parsed.section_def.page_border_fills[0].basis,
            PageBorderBasis::PaperBased
        );
        assert_eq!(
            parsed.section_def.line_number_shape.unwrap().restart_type,
            LineNumberRestart::RestartPage
        );
        assert_eq!(parsed.master_page_refs, vec!["masterpage0".to_string()]);
        assert_eq!(
            parsed.section_def.col_def.column_type,
            ColumnType::BalancedNewspaper
        );
        assert_eq!(parsed.section_def.col_def.widths.len(), 2);

        // Paragraph 0 inline controls & field
        let p0_ext = parsed.paragraph_exts.get(&0).expect("p0 ext");
        assert_eq!(p0_ext.field_ranges.len(), 1);
        assert_eq!(p0_ext.field_ranges[0].field.kind, RichFieldKind::ClickHere);
        assert_eq!(p0_ext.field_ranges[0].field.instruction, "이름 입력");
        assert_eq!(p0_ext.field_ranges[0].field.text, "홍길동  -형광추가");
        assert_eq!(p0_ext.title_marks.len(), 1);
        assert_eq!(p0_ext.markpen_marks.len(), 1);
        assert_eq!(p0_ext.track_change_markers.len(), 2);
        assert_eq!(
            p0_ext.track_change_markers[0].kind,
            TrackChangeMarkerKind::InsertBegin
        );
        assert_eq!(p0_ext.tab_extended.len(), 1);

        assert!(
            p0_ext
                .rich_controls
                .iter()
                .any(|c| matches!(c, RichInlineControl::Bookmark(b) if b.name == "sec_top"))
        );
        assert!(p0_ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::IndexMark(i) if i.first_key == "한글" && i.second_key == "문서")));
        assert!(
            p0_ext.rich_controls.iter().any(
                |c| matches!(c, RichInlineControl::HiddenComment(h) if h.paragraphs.len() == 1)
            )
        );
        assert!(
            p0_ext.rich_controls.iter().any(
                |c| matches!(c, RichInlineControl::AutoNum(a) if a.kind == AutoNumKind::Table)
            )
        );
        assert!(
            p0_ext
                .rich_controls
                .iter()
                .any(|c| matches!(c, RichInlineControl::NewNum(n) if n.number == 5))
        );
        assert!(p0_ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::PageNumPos(p) if p.position == PageNumPosition::BottomCenter && p.dash)));
        assert!(p0_ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Ruby(r) if r.main_text == "漢字" && r.ruby_text == "한자" && r.pos_type == RubyPosition::Top)));
        assert!(p0_ext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::CharOverlap(co) if co.chars == "12" && co.border_type == CharOverlapBorder::Circle)));

        // Paragraph 1 shapes + 7 form controls + equation
        let p1_ext = parsed.paragraph_exts.get(&1).expect("p1 ext");
        let shapes: Vec<&crate::model::RichShapeObject> = p1_ext
            .rich_controls
            .iter()
            .filter_map(|c| match c {
                RichInlineControl::Shape(s) => Some(s.as_ref()),
                _ => None,
            })
            .collect();
        // 11 shapes + 7 form controls + 1 equation = 19 rich shape objects
        assert_eq!(shapes.len(), 19);
        assert!(
            matches!(&shapes[0].geometry, DrawingGeometry::Line(l) if l.start_arrow.style == ArrowStyle::Arrow && l.end_arrow.style == ArrowStyle::FilledCircle)
        );
        assert!(
            matches!(&shapes[1].geometry, DrawingGeometry::Rect(r) if r.corner_radius_ratio == 25)
        );
        assert!(matches!(&shapes[2].geometry, DrawingGeometry::Ellipse(e) if e.has_arc));
        assert!(matches!(&shapes[3].geometry, DrawingGeometry::Arc(_)));
        assert!(matches!(&shapes[4].geometry, DrawingGeometry::Polygon(p) if p.points.len() == 3));
        assert!(
            matches!(&shapes[5].geometry, DrawingGeometry::Curve(c) if c.segment_types.len() == 2)
        );
        assert!(
            matches!(&shapes[6].geometry, DrawingGeometry::ConnectLine(cl) if cl.control_points.len() == 1)
        );
        assert!(
            matches!(&shapes[7].geometry, DrawingGeometry::Container(g) if g.children.len() == 2)
        );
        assert!(matches!(&shapes[8].geometry, DrawingGeometry::TextArt(t) if t.text == "글맵시"));
        assert!(matches!(&shapes[9].geometry, DrawingGeometry::Ole(o) if o.extent_x == 4000));
        assert!(
            matches!(&shapes[10].geometry, DrawingGeometry::Video(v) if v.video_type == VideoType::Web)
        );

        // Verify all 7 form controls parsed accurately
        let form_kinds: Vec<FormControlKind> = shapes
            .iter()
            .filter_map(|s| match &s.geometry {
                DrawingGeometry::Form(f) => Some(f.kind),
                _ => None,
            })
            .collect();
        assert_eq!(form_kinds, FormControlKind::ALL.to_vec());
        assert!(
            matches!(&shapes[12].geometry, DrawingGeometry::Form(f) if f.check_state == CheckState::Checked)
        );
        assert!(
            matches!(&shapes[14].geometry, DrawingGeometry::Form(f) if f.items == vec!["서울", "부산"] && f.selected_indices == vec![0])
        );
        assert!(
            matches!(&shapes[16].geometry, DrawingGeometry::Form(f) if f.text == "초기값" && f.multiline && f.read_only)
        );
        assert!(matches!(&shapes[17].geometry, DrawingGeometry::Form(f) if f.scroll_value == 42));
        assert!(
            matches!(&shapes[18].geometry, DrawingGeometry::Equation(eq) if eq.version == "Equation Version 60" && eq.baseline == 85 && eq.font_name == "HYhwpEQ")
        );

        // Unknown XML preserved
        assert_eq!(parsed.preservation.unknown_xml_elements.len(), 1);
        assert!(
            parsed.preservation.unknown_xml_elements[0]
                .raw_xml
                .contains("futureExtension")
        );
    }

    #[test]
    fn real_blackbox_hwpx_samples_parse_losslessly() {
        let Some(samples_dir) = std::env::var_os("HWP2X_SAMPLES_DIR")
            .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
            .map(PathBuf::from)
            .filter(|p| p.exists())
        else {
            return;
        };

        // 1. master-page-section-carry.hwpx: external masterpage0.xml + OPF metadata + settings + Preview
        let mp_path = samples_dir.join("master-page-section-carry.hwpx");
        if mp_path.exists() {
            let bytes = std::fs::read(&mp_path).unwrap();
            let lossless = parse_hwpx_lossless(&bytes, None).expect("parse master-page sample");
            assert_eq!(lossless.document.sections.len(), 2);
            assert!(
                !lossless.document.sections[0].master_pages.is_empty(),
                "external masterpage0.xml must attach to section 0"
            );
            assert_eq!(lossless.doc_properties.caret_char_pos, 24);
            let prv = lossless.preview.as_ref().expect("preview present");
            assert!(prv.image.as_ref().unwrap().format == PreviewImageFormat::Png);
            assert!(!lossless.summary_info.created.is_empty());
        }

        // 2. issue1893_clickhere_field_roundtrip.hwpx: ClickHere field with Direction extraction (including inside table cells)
        let f_path = samples_dir.join("issue1893_clickhere_field_roundtrip.hwpx");
        if f_path.exists() {
            let bytes = std::fs::read(&f_path).unwrap();
            let lossless = parse_hwpx_lossless(&bytes, None).expect("parse clickhere sample");
            fn para_has_clickhere(p: &Paragraph) -> bool {
                p.runs.iter().any(|r| match &r.control {
                    Some(crate::model::InlineControl::Field(f)) => {
                        f.kind == crate::model::FieldKind::ClickHere && !f.instruction.is_empty()
                    }
                    Some(crate::model::InlineControl::Table(t)) => t
                        .rows
                        .iter()
                        .flat_map(|row| row.cells.iter())
                        .flat_map(|cell| cell.paragraphs.iter())
                        .any(para_has_clickhere),
                    _ => false,
                })
            }
            let has_clickhere = lossless
                .document
                .sections
                .iter()
                .flat_map(|s| s.paragraphs.iter())
                .any(para_has_clickhere);
            assert!(has_clickhere, "must extract ClickHere field & Direction");
        }

        // 3. issue6619_cellzone_border.hwpx: table cellzones preserved
        let cz_path = samples_dir.join("issue6619_cellzone_border.hwpx");
        if cz_path.exists() {
            let bytes = std::fs::read(&cz_path).unwrap();
            let lossless = parse_hwpx_lossless(&bytes, None).expect("parse cellzone sample");
            assert!(
                lossless.rich_tables.values().any(|t| !t.zones.is_empty()),
                "must parse hp:cellzoneList entries"
            );
        }

        // 4. hwpx_sample2.hwpx & pic2.hwpx: full complex real documents
        for name in [
            "hwpx_sample2.hwpx",
            "pic2.hwpx",
            "header-footer-paper-frame.hwpx",
            "issue5590_per_row_column_widths.hwpx",
            "HWP5-nopassword-123456.hwpx",
            "hwp3-sample5-hwpx.hwpx",
        ] {
            let p = samples_dir.join(name);
            if p.exists() {
                let bytes = std::fs::read(&p).unwrap();
                let lossless = parse_hwpx_lossless(&bytes, None)
                    .unwrap_or_else(|e| panic!("failed to parse {name}: {e}"));
                assert!(!lossless.document.sections.is_empty(), "{name} sections");
                assert!(
                    !lossless.doc_info_ext.rich_border_fills.is_empty(),
                    "{name} borderFills"
                );
            }
        }

        // 5. Encrypted real Hancom HWPX sample (`HWP5-password-123456.hwpx`)
        let enc_path = samples_dir.join("HWP5-password-123456.hwpx");
        if enc_path.exists() {
            let bytes = std::fs::read(&enc_path).unwrap();
            assert!(parse_hwpx(&bytes).is_err());
            let lossless = parse_hwpx_lossless(&bytes, Some("123456"))
                .expect("decrypt real Hancom AES-256-CBC HWPX sample");
            assert!(lossless.file_header.is_encrypted());
            assert!(!lossless.document.sections.is_empty());
        }
    }
}

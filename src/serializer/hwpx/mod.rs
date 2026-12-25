//! Clean-Room Lossless HWPX (KS X 6101 / OWPML) ZIP Package Serializer.
//!
//! Produces 100% byte-deterministic ZIP archives (fixed DOS epoch `1980-01-01 00:00:00`,
//! `mimetype` stored first uncompressed, zero `SystemTime::now()` calls).

pub mod header;
pub mod section;
pub mod shapes;

use crate::error::Result;
use crate::model::{BinDataBytes, Document, DocumentLossless, PreviewImageFormat, RichMasterPage};
use crate::serializer::hwp5::extract_preview_text;
use std::collections::BTreeSet;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

/// Options controlling HWPX package serialization.
#[derive(Debug, Clone)]
pub struct HwpxSerializeOptions {
    /// Emit `META-INF/manifest.xml` ODF 1.2 manifest.
    pub emit_manifest: bool,
    /// Emit `settings.xml` (`ha:HWPApplicationSetting` with caret position).
    pub emit_settings: bool,
    /// Emit `Preview/PrvText.txt` (and `Preview/PrvImage.*` when present).
    pub emit_preview: bool,
    /// Preserve `UnknownPreservation.hwpx_aux_entries` and unknown XML elements/attributes.
    pub preserve_unknown: bool,
}

impl Default for HwpxSerializeOptions {
    fn default() -> Self {
        Self {
            emit_manifest: false,
            emit_settings: true,
            emit_preview: true,
            preserve_unknown: true,
        }
    }
}

/// Serialize a `Document` IR into a KS X 6101 / OWPML compliant HWPX ZIP package.
pub fn serialize_hwpx(doc: &Document) -> Result<Vec<u8>> {
    serialize_hwpx_with_options(doc, &HwpxSerializeOptions::default())
}

/// Serialize a `Document` IR into an HWPX ZIP package with explicit options.
pub fn serialize_hwpx_with_options(doc: &Document, opts: &HwpxSerializeOptions) -> Result<Vec<u8>> {
    serialize_hwpx_core(doc, None, opts)
}

/// Serialize a complete `DocumentLossless` envelope into a lossless HWPX ZIP package.
pub fn serialize_hwpx_lossless(
    lossless: &DocumentLossless,
    opts: &HwpxSerializeOptions,
) -> Result<Vec<u8>> {
    serialize_hwpx_core(&lossless.document, Some(lossless), opts)
}

/// Deterministic DOS timestamp (1980-01-01 00:00:00) so ZIP output is byte-identical across runs.
fn fixed_zip_time() -> DateTime {
    DateTime::from_date_and_time(1980, 1, 1, 0, 0, 0).unwrap_or_default()
}

fn serialize_hwpx_core(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    opts: &HwpxSerializeOptions,
) -> Result<Vec<u8>> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = ZipWriter::new(cursor);

    let stored = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(fixed_zip_time());
    let deflated = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(fixed_zip_time());

    let mut written_entries: BTreeSet<String> = BTreeSet::new();

    // 1. mimetype (MUST be first entry and stored uncompressed per OCF / KS X 6101)
    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/hwp+zip")?;
    written_entries.insert("mimetype".to_string());

    // 2. version.xml
    let ver = doc.version;
    let version_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <hv:HCFVersion xmlns:hv=\"http://www.hancom.co.kr/hwpml/2011/version\" \
         tagetApplication=\"WORDPROCESSOR\" major=\"{}\" minor=\"{}\" micro=\"{}\" \
         buildNumber=\"{}\" os=\"1\" xmlVersion=\"1.4\" application=\"hwp2x\" appVersion=\"0.3.0\"/>\n",
        ver.major, ver.minor, ver.build, ver.revision
    );
    zip.start_file("version.xml", deflated)?;
    zip.write_all(version_xml.as_bytes())?;
    written_entries.insert("version.xml".to_string());

    // 3. META-INF/container.xml
    let container_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<ocf:container xmlns:ocf="urn:oasis:names:tc:opendocument:xmlns:container">
  <ocf:rootfiles>
    <ocf:rootfile full-path="Contents/content.hpf" media-type="application/hwpml-package+xml"/>
  </ocf:rootfiles>
</ocf:container>
"#;
    zip.start_file("META-INF/container.xml", deflated)?;
    zip.write_all(container_xml.as_bytes())?;
    written_entries.insert("META-INF/container.xml".to_string());

    // Collect masterpages and charts referenced across sections so content.hpf stays consistent
    let mut masterpages: Vec<(String, RichMasterPage)> = Vec::new();
    let mut charts: Vec<(String, Vec<u8>)> = Vec::new();
    let sec_count = doc.sections.len().max(1);
    let mut section_xmls: Vec<String> = Vec::with_capacity(sec_count);
    let fallback_sec = crate::model::Section::new(0);

    for idx in 0..sec_count {
        let sec = doc.sections.get(idx).unwrap_or(&fallback_sec);
        let sec_def = lossless.and_then(|l| l.section_defs.get(&idx));
        let mut mp_ids: Vec<String> = Vec::new();
        if let Some(sd) = sec_def
            && !sd.master_pages.is_empty()
        {
            for mp in &sd.master_pages {
                let mp_id = format!("masterpage{}", masterpages.len());
                mp_ids.push(mp_id.clone());
                masterpages.push((mp_id, mp.clone()));
            }
        } else {
            for mp in &sec.master_pages {
                let mp_id = format!("masterpage{}", masterpages.len());
                mp_ids.push(mp_id.clone());
                masterpages.push((
                    mp_id,
                    RichMasterPage {
                        apply_to: match mp.target {
                            crate::model::ApplyPageTarget::Both => {
                                crate::model::MasterPageTarget::Both
                            }
                            crate::model::ApplyPageTarget::Even => {
                                crate::model::MasterPageTarget::Even
                            }
                            crate::model::ApplyPageTarget::Odd => {
                                crate::model::MasterPageTarget::Odd
                            }
                        },
                        is_extension: mp.is_extension,
                        overlap: mp.overlap,
                        paragraphs: mp.paragraphs.clone(),
                        ..RichMasterPage::default()
                    },
                ));
            }
        }
        let sec_xml = section::render_section_xml(
            sec,
            idx,
            sec_def,
            lossless,
            &doc.doc_info.bin_data,
            &mp_ids,
            &mut charts,
            opts.preserve_unknown,
        );
        section_xmls.push(sec_xml);
    }

    // Collect BinData entries
    let bin_entries = collect_bin_entries(doc, lossless);

    // 4. META-INF/manifest.xml
    if opts.emit_manifest {
        let manifest_xml = render_manifest_xml(sec_count, masterpages.len(), &bin_entries, &charts);
        zip.start_file("META-INF/manifest.xml", deflated)?;
        zip.write_all(manifest_xml.as_bytes())?;
        written_entries.insert("META-INF/manifest.xml".to_string());
    }

    // 5. Contents/content.hpf (OPF metadata + manifest + spine)
    let hpf_xml = render_content_hpf(
        doc,
        lossless,
        sec_count,
        &masterpages,
        &bin_entries,
        &charts,
    );
    zip.start_file("Contents/content.hpf", deflated)?;
    zip.write_all(hpf_xml.as_bytes())?;
    written_entries.insert("Contents/content.hpf".to_string());

    // 6. Contents/header.xml
    let header_xml = header::render_header_xml(doc, lossless);
    zip.start_file("Contents/header.xml", deflated)?;
    zip.write_all(header_xml.as_bytes())?;
    written_entries.insert("Contents/header.xml".to_string());

    // 7. Contents/section*.xml
    for (idx, sec_xml) in section_xmls.iter().enumerate() {
        let path = format!("Contents/section{idx}.xml");
        zip.start_file(&path, deflated)?;
        zip.write_all(sec_xml.as_bytes())?;
        written_entries.insert(path);
    }

    // 8. Contents/masterpage*.xml
    for (mp_id, mp) in &masterpages {
        let path = format!("Contents/{mp_id}.xml");
        let mp_xml = section::render_masterpage_xml(mp_id, mp, &doc.doc_info.bin_data);
        zip.start_file(&path, deflated)?;
        zip.write_all(mp_xml.as_bytes())?;
        written_entries.insert(path);
    }

    // 9. settings.xml
    if opts.emit_settings {
        let settings_xml = render_settings_xml(lossless);
        zip.start_file("settings.xml", deflated)?;
        zip.write_all(settings_xml.as_bytes())?;
        written_entries.insert("settings.xml".to_string());
    }

    // 10. Preview/PrvText.txt & Preview/PrvImage.*
    if opts.emit_preview {
        let prv_text = lossless
            .and_then(|l| l.preview.as_ref())
            .and_then(|p| p.text.clone())
            .unwrap_or_else(|| extract_preview_text(doc));
        zip.start_file("Preview/PrvText.txt", deflated)?;
        zip.write_all(prv_text.as_bytes())?;
        written_entries.insert("Preview/PrvText.txt".to_string());

        if let Some(img) = lossless
            .and_then(|l| l.preview.as_ref())
            .and_then(|p| p.image.as_ref())
            && !img.data.is_empty()
        {
            let ext = match PreviewImageFormat::detect(&img.data) {
                PreviewImageFormat::Png => "png",
                PreviewImageFormat::Bmp => "bmp",
                PreviewImageFormat::Gif => "gif",
                PreviewImageFormat::Unknown => "bin",
            };
            let path = format!("Preview/PrvImage.{ext}");
            zip.start_file(&path, deflated)?;
            zip.write_all(&img.data)?;
            written_entries.insert(path);
        }
    }

    // 11. BinData/*
    for entry in &bin_entries {
        let path = format!("BinData/{}", entry.filename);
        if written_entries.insert(path.clone()) {
            zip.start_file(&path, deflated)?;
            zip.write_all(&entry.data)?;
        }
    }

    // 12. Chart/*
    for (chart_id, chart_bytes) in &charts {
        let path = format!("Chart/{chart_id}.xml");
        if written_entries.insert(path.clone()) {
            zip.start_file(&path, deflated)?;
            zip.write_all(chart_bytes)?;
        }
    }

    // 13. Auxiliary preserved HWPX ZIP entries (hwpx_aux_entries)
    if opts.preserve_unknown
        && let Some(l) = lossless
    {
        for (path, bytes) in &l.preservation.hwpx_aux_entries {
            let norm = path.trim_start_matches('/');
            if !norm.is_empty() && written_entries.insert(norm.to_string()) {
                zip.start_file(norm, deflated)?;
                zip.write_all(bytes)?;
            }
        }
    }

    let cursor = zip.finish()?;
    Ok(cursor.into_inner())
}

struct BinZipEntry {
    id: String,
    filename: String,
    media_type: String,
    data: Vec<u8>,
}

fn collect_bin_entries(doc: &Document, lossless: Option<&DocumentLossless>) -> Vec<BinZipEntry> {
    if let Some(rbins) = lossless
        .map(|l| l.doc_info_ext.rich_bin_data.as_slice())
        .filter(|b| !b.is_empty())
    {
        return rbins
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let sid = if item.storage_id > 0 {
                    item.storage_id
                } else if item.id > 0 {
                    item.id
                } else {
                    (idx + 1) as u16
                };
                let ext = if item.extension.is_empty() {
                    "bin".to_string()
                } else {
                    item.extension.clone()
                };
                let stem = format!("BIN{sid:04X}");
                let filename = format!("{stem}.{ext}");
                let data = match &item.bytes {
                    BinDataBytes::Loaded(b) => b.clone(),
                    BinDataBytes::LazyZipEntry { .. } => Vec::new(),
                };
                BinZipEntry {
                    id: stem,
                    filename,
                    media_type: mime_for_ext(&ext).to_string(),
                    data,
                }
            })
            .collect();
    }
    doc.doc_info
        .bin_data
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let filename = if item.name.is_empty() {
                let sid = if item.id > 0 {
                    item.id
                } else {
                    (idx + 1) as u16
                };
                format!("BIN{sid:04X}.{}", item.ext)
            } else {
                item.name.clone()
            };
            let id = filename
                .rsplit_once('.')
                .map(|(s, _)| s.to_string())
                .unwrap_or_else(|| filename.clone());
            let ext = filename
                .rsplit_once('.')
                .map(|(_, e)| e)
                .unwrap_or(&item.ext);
            BinZipEntry {
                id,
                filename: filename.clone(),
                media_type: mime_for_ext(ext).to_string(),
                data: item.data.clone(),
            }
        })
        .collect()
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
        _ => "application/octet-stream",
    }
}

fn render_manifest_xml(
    sec_count: usize,
    mp_count: usize,
    bins: &[BinZipEntry],
    charts: &[(String, Vec<u8>)],
) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <odf:manifest xmlns:odf=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\">\n\
         \x20 <odf:file-entry odf:full-path=\"/\" odf:media-type=\"application/hwp+zip\"/>\n\
         \x20 <odf:file-entry odf:full-path=\"Contents/content.hpf\" odf:media-type=\"application/hwpml-package+xml\"/>\n\
         \x20 <odf:file-entry odf:full-path=\"Contents/header.xml\" odf:media-type=\"application/xml\"/>\n",
    );
    for idx in 0..sec_count {
        x.push_str(&format!(
            "  <odf:file-entry odf:full-path=\"Contents/section{idx}.xml\" odf:media-type=\"application/xml\"/>\n"
        ));
    }
    for idx in 0..mp_count {
        x.push_str(&format!(
            "  <odf:file-entry odf:full-path=\"Contents/masterpage{idx}.xml\" odf:media-type=\"application/xml\"/>\n"
        ));
    }
    for b in bins {
        x.push_str(&format!(
            "  <odf:file-entry odf:full-path=\"BinData/{}\" odf:media-type=\"{}\"/>\n",
            xml_esc(&b.filename),
            b.media_type
        ));
    }
    for (cid, _) in charts {
        x.push_str(&format!(
            "  <odf:file-entry odf:full-path=\"Chart/{}.xml\" odf:media-type=\"application/xml\"/>\n",
            xml_esc(cid)
        ));
    }
    x.push_str("</odf:manifest>\n");
    x
}

fn render_content_hpf(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    sec_count: usize,
    masterpages: &[(String, RichMasterPage)],
    bins: &[BinZipEntry],
    charts: &[(String, Vec<u8>)],
) -> String {
    let title = lossless
        .map(|l| l.summary_info.title.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.title);
    let author = lossless
        .map(|l| l.summary_info.author.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.author);
    let subject = lossless
        .map(|l| l.summary_info.subject.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.subject);
    let keywords = lossless
        .map(|l| l.summary_info.keywords.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.keywords);

    let mut hpf = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <opf:package xmlns:opf=\"http://www.idpf.org/2007/opf/\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" version=\"\" unique-identifier=\"\" id=\"\">\n\
         \x20 <opf:metadata>\n",
    );
    hpf.push_str(&format!("    <opf:title>{}</opf:title>\n", xml_esc(title)));
    hpf.push_str("    <opf:language>ko</opf:language>\n");
    if !author.is_empty() {
        hpf.push_str(&format!(
            "    <opf:meta name=\"creator\" content=\"text\">{}</opf:meta>\n",
            xml_esc(author)
        ));
    }
    if !subject.is_empty() {
        hpf.push_str(&format!(
            "    <opf:meta name=\"subject\" content=\"text\">{}</opf:meta>\n",
            xml_esc(subject)
        ));
    }
    if !keywords.is_empty() {
        hpf.push_str(&format!(
            "    <opf:meta name=\"keyword\" content=\"text\">{}</opf:meta>\n",
            xml_esc(keywords)
        ));
    }
    hpf.push_str("  </opf:metadata>\n  <opf:manifest>\n");
    hpf.push_str("    <opf:item id=\"header\" href=\"Contents/header.xml\" media-type=\"application/xml\"/>\n");
    for idx in 0..sec_count {
        hpf.push_str(&format!(
            "    <opf:item id=\"section{idx}\" href=\"Contents/section{idx}.xml\" media-type=\"application/xml\"/>\n"
        ));
    }
    for (mp_id, _) in masterpages {
        hpf.push_str(&format!(
            "    <opf:item id=\"{mp_id}\" href=\"Contents/{mp_id}.xml\" media-type=\"application/xml\"/>\n"
        ));
    }
    for b in bins {
        hpf.push_str(&format!(
            "    <opf:item id=\"{}\" href=\"BinData/{}\" media-type=\"{}\" isEmbeded=\"1\"/>\n",
            xml_esc(&b.id),
            xml_esc(&b.filename),
            b.media_type
        ));
    }
    for (cid, _) in charts {
        hpf.push_str(&format!(
            "    <opf:item id=\"{}\" href=\"Chart/{}.xml\" media-type=\"application/xml\"/>\n",
            xml_esc(cid),
            xml_esc(cid)
        ));
    }
    hpf.push_str(
        "    <opf:item id=\"settings\" href=\"settings.xml\" media-type=\"application/xml\"/>\n",
    );
    hpf.push_str("  </opf:manifest>\n  <opf:spine>\n");
    hpf.push_str("    <opf:itemref idref=\"header\" linear=\"yes\"/>\n");
    for idx in 0..sec_count {
        hpf.push_str(&format!(
            "    <opf:itemref idref=\"section{idx}\" linear=\"yes\"/>\n"
        ));
    }
    hpf.push_str("  </opf:spine>\n</opf:package>\n");
    hpf
}

fn render_settings_xml(lossless: Option<&DocumentLossless>) -> String {
    let (list_id, para_id, char_pos) = lossless
        .map(|l| {
            (
                l.doc_properties.caret_list_id,
                l.doc_properties.caret_para_id,
                l.doc_properties.caret_char_pos,
            )
        })
        .unwrap_or((0, 0, 0));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <ha:HWPApplicationSetting xmlns:ha=\"http://www.hancom.co.kr/hwpml/2011/app\" \
         xmlns:config=\"urn:oasis:names:tc:opendocument:xmlns:config:1.0\">\n\
         \x20 <ha:CaretPosition listIDRef=\"{list_id}\" paraIDRef=\"{para_id}\" pos=\"{char_pos}\"/>\n\
         </ha:HWPApplicationSetting>\n"
    )
}

/// Escape XML 1.0 special characters (`&`, `<`, `>`, `"`, `'`) and strip illegal XML 1.0 control chars.
pub(crate) fn xml_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 => {}
            _ => out.push(c),
        }
    }
    out
}

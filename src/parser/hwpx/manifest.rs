//! HWPX (KS X 6101 / OWPML) container manifest, package OPF, version, and settings parsers.
//!
//! Handles:
//! - `version.xml` (`<hv:HCFVersion>`)
//! - `META-INF/container.xml` (`<ocf:container>`)
//! - `Contents/content.hpf` (`<opf:package>`: metadata, manifest items, spine order)
//! - `settings.xml` (`<ha:HWPApplicationSetting>`: caret position & config items)

use crate::error::Result;
use crate::model::{DocumentSummary, DocumentVersion, SummaryInformation};
use crate::parser::hwpx::header::{attr_bool, attr_str, attr_u32, local_name};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::BTreeMap;

/// Parsed `version.xml` (`<hv:HCFVersion>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HwpxVersionInfo {
    pub target_application: String,
    pub major: u8,
    pub minor: u8,
    pub micro: u8,
    pub build_number: u8,
    pub os: String,
    pub xml_version: String,
    pub application: String,
    pub app_version: String,
}

impl HwpxVersionInfo {
    pub fn to_document_version(&self) -> DocumentVersion {
        if self.major == 0 && self.minor == 0 && self.micro == 0 && self.build_number == 0 {
            DocumentVersion {
                major: 1,
                minor: 2,
                build: 0,
                revision: 0,
            }
        } else {
            DocumentVersion {
                major: self.major,
                minor: self.minor,
                build: self.micro,
                revision: self.build_number,
            }
        }
    }
}

/// Parse `version.xml` (`<hv:HCFVersion>`).
pub fn parse_version_xml(xml: &str) -> Result<HwpxVersionInfo> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut info = HwpxVersionInfo::default();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "HWPX version.xml forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                if name.eq_ignore_ascii_case("HCFVersion") {
                    // Hancom officially spells this `tagetApplication` (sic) in KS X 6101.
                    info.target_application = attr_str(&e, "tagetApplication")
                        .or_else(|| attr_str(&e, "targetApplication"))
                        .unwrap_or_default();
                    info.major = attr_u32(&e, "major").unwrap_or(0).min(255) as u8;
                    info.minor = attr_u32(&e, "minor").unwrap_or(0).min(255) as u8;
                    info.micro = attr_u32(&e, "micro").unwrap_or(0).min(255) as u8;
                    info.build_number = attr_u32(&e, "buildNumber").unwrap_or(0).min(255) as u8;
                    info.os = attr_str(&e, "os").unwrap_or_default();
                    info.xml_version = attr_str(&e, "xmlVersion").unwrap_or_default();
                    info.application = attr_str(&e, "application").unwrap_or_default();
                    info.app_version = attr_str(&e, "appVersion").unwrap_or_default();
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(info)
}

/// Rootfile entry declared inside `META-INF/container.xml`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HwpxRootfile {
    pub full_path: String,
    pub media_type: String,
}

/// Parsed `META-INF/container.xml` (`<ocf:container>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HwpxContainerInfo {
    pub rootfiles: Vec<HwpxRootfile>,
}

impl HwpxContainerInfo {
    /// Locate the OPF package path (`Contents/content.hpf` or `application/hwpml-package+xml`).
    pub fn content_hpf_path(&self) -> Option<&str> {
        self.rootfiles
            .iter()
            .find(|rf| {
                rf.media_type
                    .eq_ignore_ascii_case("application/hwpml-package+xml")
                    || rf.full_path.to_ascii_lowercase().ends_with(".hpf")
            })
            .map(|rf| rf.full_path.as_str())
    }
}

/// Parse `META-INF/container.xml`.
pub fn parse_container_xml(xml: &str) -> Result<HwpxContainerInfo> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut info = HwpxContainerInfo::default();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "HWPX container.xml forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                if name.eq_ignore_ascii_case("rootfile")
                    && let Some(full_path) = attr_str(&e, "full-path")
                {
                    let media_type = attr_str(&e, "media-type").unwrap_or_default();
                    info.rootfiles.push(HwpxRootfile {
                        full_path,
                        media_type,
                    });
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(info)
}

/// Single `<opf:item>` declared in `Contents/content.hpf`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpfManifestItem {
    pub id: String,
    pub href: String,
    pub media_type: String,
    pub is_embedded: bool,
}

/// Parsed `Contents/content.hpf` OPF package metadata, manifest items, and spine order.
#[derive(Debug, Clone, Default)]
pub struct HwpxPackageInfo {
    pub summary: DocumentSummary,
    pub summary_info: SummaryInformation,
    pub language: String,
    pub manifest_items: Vec<OpfManifestItem>,
    pub spine: Vec<String>,
}

impl HwpxPackageInfo {
    /// Resolve an OPF manifest item `id` to its archive `href`.
    pub fn href_for_id(&self, id: &str) -> Option<&str> {
        self.manifest_items
            .iter()
            .find(|item| item.id == id || item.id.eq_ignore_ascii_case(id))
            .map(|item| item.href.as_str())
    }

    /// Locate `header.xml` via OPF manifest.
    pub fn header_path(&self) -> Option<String> {
        self.manifest_items
            .iter()
            .find(|item| {
                item.id.eq_ignore_ascii_case("header")
                    || item.href.to_ascii_lowercase().ends_with("header.xml")
            })
            .map(|item| item.href.clone())
    }

    /// Resolve section XML paths in spine reading order (skipping header/settings/masterpages).
    pub fn section_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for idref in &self.spine {
            if let Some(href) = self.href_for_id(idref) {
                let lower = href.to_ascii_lowercase();
                if lower.contains("section") && lower.ends_with(".xml") {
                    out.push(href.to_string());
                }
            }
        }
        if out.is_empty() {
            for item in &self.manifest_items {
                let lower = item.href.to_ascii_lowercase();
                if lower.contains("section") && lower.ends_with(".xml") {
                    out.push(item.href.clone());
                }
            }
        }
        out
    }

    /// Map masterpage item IDs (and lowercase stems) to archive paths.
    pub fn masterpage_paths(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for item in &self.manifest_items {
            let lower_href = item.href.to_ascii_lowercase();
            let lower_id = item.id.to_ascii_lowercase();
            if lower_href.contains("masterpage") || lower_id.starts_with("masterpage") {
                out.insert(item.id.clone(), item.href.clone());
            }
        }
        out
    }

    /// Return manifest items referencing `BinData/*` entries.
    pub fn bin_data_items(&self) -> Vec<&OpfManifestItem> {
        self.manifest_items
            .iter()
            .filter(|item| {
                let lower = item.href.to_ascii_lowercase();
                lower.starts_with("bindata/") || item.is_embedded
            })
            .collect()
    }
}

/// Parse `Contents/content.hpf` (`<opf:package>`).
pub fn parse_content_hpf(xml: &str) -> Result<HwpxPackageInfo> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut pkg = HwpxPackageInfo::default();
    let mut active_meta: Option<String> = None;
    let mut in_title = false;
    let mut in_language = false;
    let mut text_buf = String::new();

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "HWPX content.hpf forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_str() {
                    "title" => {
                        in_title = true;
                        text_buf.clear();
                    }
                    "language" => {
                        in_language = true;
                        text_buf.clear();
                    }
                    "meta" => {
                        active_meta = attr_str(&e, "name");
                        text_buf.clear();
                    }
                    "item" => {
                        if let (Some(id), Some(href)) = (attr_str(&e, "id"), attr_str(&e, "href")) {
                            let media_type = attr_str(&e, "media-type").unwrap_or_default();
                            // KS X 6101 spells `isEmbeded` with a single 'd'; accept both.
                            let is_embedded = attr_bool(&e, "isEmbeded")
                                .or_else(|| attr_bool(&e, "isEmbedded"))
                                .unwrap_or(false);
                            pkg.manifest_items.push(OpfManifestItem {
                                id,
                                href,
                                media_type,
                                is_embedded,
                            });
                        }
                    }
                    "itemref" => {
                        if let Some(idref) = attr_str(&e, "idref") {
                            pkg.spine.push(idref);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_str() {
                    "item" => {
                        if let (Some(id), Some(href)) = (attr_str(&e, "id"), attr_str(&e, "href")) {
                            let media_type = attr_str(&e, "media-type").unwrap_or_default();
                            let is_embedded = attr_bool(&e, "isEmbeded")
                                .or_else(|| attr_bool(&e, "isEmbedded"))
                                .unwrap_or(false);
                            pkg.manifest_items.push(OpfManifestItem {
                                id,
                                href,
                                media_type,
                                is_embedded,
                            });
                        }
                    }
                    "itemref" => {
                        if let Some(idref) = attr_str(&e, "idref") {
                            pkg.spine.push(idref);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if in_title || in_language || active_meta.is_some() {
                    text_buf.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if (in_title || in_language || active_meta.is_some())
                    && let Some(t) = crate::zip_util::resolve_xml_general_ref(&e)
                {
                    text_buf.push_str(&t);
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_str() {
                    "title" => {
                        in_title = false;
                        let val = std::mem::take(&mut text_buf);
                        if !val.is_empty() {
                            pkg.summary.title = val.clone();
                            pkg.summary_info.title = val;
                        }
                    }
                    "language" => {
                        in_language = false;
                        pkg.language = std::mem::take(&mut text_buf);
                    }
                    "meta" => {
                        if let Some(meta_name) = active_meta.take() {
                            let val = std::mem::take(&mut text_buf);
                            if !val.is_empty() {
                                match meta_name.to_ascii_lowercase().as_str() {
                                    "creator" | "author" => {
                                        pkg.summary.author = val.clone();
                                        pkg.summary_info.author = val;
                                    }
                                    "subject" => {
                                        pkg.summary.subject = val.clone();
                                        pkg.summary_info.subject = val;
                                    }
                                    "description" | "comments" => {
                                        pkg.summary_info.comments = val;
                                    }
                                    "lastsaveby" | "lastsavedby" => {
                                        pkg.summary_info.last_saved_by = val;
                                    }
                                    "createddate" | "created" => {
                                        pkg.summary.created = val.clone();
                                        pkg.summary_info.created = val;
                                    }
                                    "modifieddate" | "modified" => {
                                        pkg.summary.modified = val.clone();
                                        pkg.summary_info.modified = val;
                                    }
                                    "date" => {
                                        pkg.summary_info.date = val;
                                    }
                                    "keyword" | "keywords" => {
                                        pkg.summary.keywords = val.clone();
                                        pkg.summary_info.keywords = val;
                                    }
                                    "revision" => {
                                        pkg.summary_info.revision = val;
                                    }
                                    _ => {}
                                }
                            }
                        }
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

    Ok(pkg)
}

/// Parsed `settings.xml` (`<ha:HWPApplicationSetting>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HwpxSettings {
    pub caret_list_id: u32,
    pub caret_para_id: u32,
    pub caret_pos: u32,
    pub config_items: BTreeMap<String, String>,
}

/// Parse `settings.xml` (`<ha:HWPApplicationSetting>`).
pub fn parse_settings_xml(xml: &str) -> Result<HwpxSettings> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut settings = HwpxSettings::default();
    let mut cur_config_name: Option<String> = None;
    let mut text_buf = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "HWPX settings.xml forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                match name.as_str() {
                    "CaretPosition" => {
                        settings.caret_list_id = attr_u32(&e, "listIDRef").unwrap_or(0);
                        settings.caret_para_id = attr_u32(&e, "paraIDRef").unwrap_or(0);
                        settings.caret_pos = attr_u32(&e, "pos").unwrap_or(0);
                    }
                    "config-item" => {
                        cur_config_name = attr_str(&e, "name");
                        text_buf.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "CaretPosition" {
                    settings.caret_list_id = attr_u32(&e, "listIDRef").unwrap_or(0);
                    settings.caret_para_id = attr_u32(&e, "paraIDRef").unwrap_or(0);
                    settings.caret_pos = attr_u32(&e, "pos").unwrap_or(0);
                }
            }
            Ok(Event::Text(e)) => {
                if cur_config_name.is_some() {
                    text_buf.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if cur_config_name.is_some()
                    && let Some(t) = crate::zip_util::resolve_xml_general_ref(&e)
                {
                    text_buf.push_str(&t);
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if name == "config-item"
                    && let Some(k) = cur_config_name.take()
                {
                    settings
                        .config_items
                        .insert(k, std::mem::take(&mut text_buf));
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok(settings)
}

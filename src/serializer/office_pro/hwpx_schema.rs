//! KS X 6101 / OWPML HWPX Package & XML Schema Conformance Validator.
//!
//! Validates `.hwpx` byte slices deterministically (100% WASM-safe, zero filesystem/clock I/O)
//! against KS X 6101 / OCF / OPF / OWPML structural and referential-integrity rules:
//!
//! 1. **ZIP & OCF `mimetype`**: present, first archive entry (index 0), uncompressed (`Stored`),
//!    exact payload `"application/hwp+zip"`.
//! 2. **`META-INF/container.xml`**: well-formed XML, OCF namespace, `<rootfile full-path>` pointing
//!    to an existing OPF package entry.
//! 3. **OPF package (`Contents/content.hpf`)**: OPF namespace, unique manifest `id`s, valid `href`
//!    targets in the archive, non-empty `<spine>` with every `<itemref idref>` resolved in manifest.
//! 4. **`Contents/header.xml`**: required OWPML namespaces (`hh`, `hc`, `hp`), table `itemCnt`
//!    consistency, and full IDREF bounds (`fontRef`, `charPrIDRef`, `paraPrIDRef`, `borderFillIDRef`,
//!    `tabPrIDRef`, `nextStyleIDRef`, `binaryItemIDRef`).
//! 5. **`Contents/section*.xml` (and `masterpage*.xml`)**: required OWPML namespaces (`hs`, `hp`, `hc`),
//!    KS X 6101 `<hp:secPr>` placement (must appear inside the first top-level `<hp:p>`'s first
//!    `<hp:run>`), `<hp:pagePr>` geometry/landscape validity, and section-wide IDREF bounds.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};
use zip::{CompressionMethod, ZipArchive};

/// Exact KS X 6101 / OCF MIME type string for HWPX packages.
pub const HWPX_MIMETYPE: &str = "application/hwp+zip";

/// OCF container XML namespace URI.
pub const NS_OCF_CONTAINER: &str = "urn:oasis:names:tc:opendocument:xmlns:container";

/// OPF package XML namespace URI.
pub const NS_OPF: &str = "http://www.idpf.org/2007/opf/";

/// OWPML `header.xml` namespace URI (`hh`).
pub const NS_OWPML_HEAD: &str = "http://www.hancom.co.kr/hwpml/2011/head";

/// OWPML core namespace URI (`hc`).
pub const NS_OWPML_CORE: &str = "http://www.hancom.co.kr/hwpml/2011/core";

/// OWPML paragraph namespace URI (`hp`).
pub const NS_OWPML_PARA: &str = "http://www.hancom.co.kr/hwpml/2011/paragraph";

/// OWPML section namespace URI (`hs`).
pub const NS_OWPML_SEC: &str = "http://www.hancom.co.kr/hwpml/2011/section";

/// Sentinel `charPrIDRef` (`u32::MAX`) used on `<hh:paraHead>` to inherit paragraph character shape.
const PARA_HEAD_INHERIT_CHAR_PR: u32 = u32::MAX;

/// Severity level of a KS X 6101 schema conformance finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SchemaSeverity {
    Info,
    Warning,
    Error,
}

/// Machine-readable KS X 6101 / OWPML conformance violation code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SchemaViolationCode {
    InvalidZip,
    MissingMimetype,
    MimetypeNotFirst,
    MimetypeCompressed,
    MimetypeContentMismatch,
    MissingContainerXml,
    MalformedXml,
    MissingRootfile,
    MissingOpfPackage,
    UnexpectedMediaType,
    MissingRequiredNamespace,
    ManifestDuplicateId,
    ManifestInvalidItem,
    ManifestMissingHrefTarget,
    SpineEmpty,
    SpineDanglingIdRef,
    MissingHeaderXml,
    MissingSectionXml,
    SectionCountMismatch,
    ItemCountMismatch,
    DanglingFontRef,
    DanglingCharPrIdRef,
    DanglingParaPrIdRef,
    DanglingBorderFillIdRef,
    DanglingTabPrIdRef,
    DanglingStyleIdRef,
    DanglingNumberingIdRef,
    DanglingBulletIdRef,
    DanglingBinaryItemIdRef,
    DanglingMasterPageIdRef,
    MissingSecPr,
    MisplacedSecPr,
    InvalidPagePr,
    UnpairedFieldMarker,
}

/// Single diagnostic issue discovered during KS X 6101 validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaIssue {
    pub severity: SchemaSeverity,
    pub code: SchemaViolationCode,
    pub location: String,
    pub message: String,
}

/// Options tuning KS X 6101 validation strictness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaValidationOptions {
    /// Validate `<hh:head>` `itemCnt`/`fontCnt` and `secCnt` attributes (emits warnings on mismatch).
    pub check_item_counts: bool,
    /// Validate `fieldBegin/@id` vs `fieldEnd/@beginIDRef` pairing (emits warnings on mismatch).
    pub check_field_pairing: bool,
    /// Require `xmlns:hp` on `Contents/header.xml` even if no `hp:*` element appears in header.
    pub strict_header_hp_namespace: bool,
}

impl Default for SchemaValidationOptions {
    fn default() -> Self {
        Self {
            check_item_counts: true,
            check_field_pairing: true,
            strict_header_hp_namespace: false,
        }
    }
}

/// Structural inventory collected during KS X 6101 validation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaStats {
    pub zip_entry_count: usize,
    pub manifest_item_count: usize,
    pub spine_item_count: usize,
    pub section_count: usize,
    pub masterpage_count: usize,
    pub font_count: usize,
    pub border_fill_count: usize,
    pub char_pr_count: usize,
    pub para_pr_count: usize,
    pub tab_pr_count: usize,
    pub style_count: usize,
    pub numbering_count: usize,
    pub bullet_count: usize,
    pub binary_item_count: usize,
    pub checked_idrefs: usize,
}

/// Complete structured KS X 6101 / OWPML conformance validation report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaReport {
    /// `true` iff zero [`SchemaSeverity::Error`] issues were found.
    pub valid: bool,
    /// Resolved OPF package path from `META-INF/container.xml` (if found).
    pub rootfile_path: Option<String>,
    /// All diagnostics in deterministic discovery order.
    pub issues: Vec<SchemaIssue>,
    /// Package & header inventory statistics.
    pub stats: SchemaStats,
}

impl SchemaReport {
    /// Returns `true` when the archive passed all KS X 6101 error-level checks.
    pub const fn is_valid(&self) -> bool {
        self.valid
    }

    /// Count of `Error`-level issues.
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == SchemaSeverity::Error)
            .count()
    }

    /// Count of `Warning`-level issues.
    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == SchemaSeverity::Warning)
            .count()
    }

    /// Iterator over `Error`-level issues.
    pub fn errors(&self) -> impl Iterator<Item = &SchemaIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == SchemaSeverity::Error)
    }

    /// Iterator over `Warning`-level issues.
    pub fn warnings(&self) -> impl Iterator<Item = &SchemaIssue> {
        self.issues
            .iter()
            .filter(|i| i.severity == SchemaSeverity::Warning)
    }

    /// Returns `true` if any diagnostic matches `code`.
    pub fn has_code(&self, code: SchemaViolationCode) -> bool {
        self.issues.iter().any(|i| i.code == code)
    }

    fn push_issue(
        &mut self,
        severity: SchemaSeverity,
        code: SchemaViolationCode,
        location: impl Into<String>,
        message: impl Into<String>,
    ) {
        if severity == SchemaSeverity::Error {
            self.valid = false;
        }
        self.issues.push(SchemaIssue {
            severity,
            code,
            location: location.into(),
            message: message.into(),
        });
    }

    fn error(
        &mut self,
        code: SchemaViolationCode,
        location: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.push_issue(SchemaSeverity::Error, code, location, message);
    }

    fn warn(
        &mut self,
        code: SchemaViolationCode,
        location: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.push_issue(SchemaSeverity::Warning, code, location, message);
    }
}

/// Validate an `.hwpx` byte slice against KS X 6101 / OWPML conformance rules with default options.
pub fn validate_hwpx_schema(bytes: &[u8]) -> SchemaReport {
    validate_hwpx_schema_with_options(bytes, &SchemaValidationOptions::default())
}

/// Validate an `.hwpx` byte slice against KS X 6101 / OWPML conformance rules with explicit options.
pub fn validate_hwpx_schema_with_options(
    bytes: &[u8],
    opts: &SchemaValidationOptions,
) -> SchemaReport {
    let mut report = SchemaReport {
        valid: true,
        rootfile_path: None,
        issues: Vec::new(),
        stats: SchemaStats::default(),
    };

    let mut zip = match ZipArchive::new(Cursor::new(bytes)) {
        Ok(z) => z,
        Err(e) => {
            report.error(
                SchemaViolationCode::InvalidZip,
                "<archive>",
                format!("Input is not a valid ZIP archive: {e}"),
            );
            return report;
        }
    };

    report.stats.zip_entry_count = zip.len();

    // Index ZIP entry names and check mimetype placement/compression/content.
    let mut zip_names: BTreeSet<String> = BTreeSet::new();
    let mut mimetype_index: Option<usize> = None;
    let mut mimetype_method: Option<CompressionMethod> = None;
    let mut mimetype_bytes: Option<Vec<u8>> = None;

    for i in 0..zip.len() {
        match zip.by_index(i) {
            Ok(mut entry) => {
                let Ok(name) = entry.name().map(|n| n.into_owned()) else {
                    continue;
                };
                if name == "mimetype" {
                    mimetype_index = Some(i);
                    mimetype_method = Some(entry.compression());
                    let mut buf = Vec::new();
                    if entry.read_to_end(&mut buf).is_ok() {
                        mimetype_bytes = Some(buf);
                    }
                }
                zip_names.insert(name);
            }
            Err(e) => {
                report.error(
                    SchemaViolationCode::InvalidZip,
                    format!("zip[{i}]"),
                    format!("Failed to read ZIP central directory entry {i}: {e}"),
                );
            }
        }
    }

    // 1. Validate `mimetype` entry.
    validate_mimetype(
        mimetype_index,
        mimetype_method,
        mimetype_bytes.as_deref(),
        &mut report,
    );

    // 2. Validate `META-INF/container.xml` and resolve rootfile path.
    let rootfile_path = validate_container_xml(&mut zip, &zip_names, &mut report);
    report.rootfile_path = rootfile_path.clone();

    // 3. Validate OPF package (`Contents/content.hpf`).
    let opf_info = if let Some(ref opf_path) = rootfile_path {
        validate_opf_package(&mut zip, opf_path, &zip_names, &mut report)
    } else {
        None
    };

    // Collect valid binaryItemIDRef targets from OPF manifest and `BinData/*`.
    let mut bin_item_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(ref opf) = opf_info {
        for (id, resolved_href) in &opf.manifest_id_to_path {
            bin_item_ids.insert(id.clone());
            if let Some(stem) = file_stem_of(resolved_href) {
                bin_item_ids.insert(stem.to_string());
            }
        }
    }
    for name in &zip_names {
        if let Some(rest) = name.strip_prefix("BinData/") {
            bin_item_ids.insert(name.clone());
            bin_item_ids.insert(rest.to_string());
            if let Some(stem) = file_stem_of(rest) {
                bin_item_ids.insert(stem.to_string());
            }
        }
    }
    report.stats.binary_item_count = zip_names
        .iter()
        .filter(|n| n.starts_with("BinData/") && !n.ends_with('/'))
        .count();

    // Determine header, section, and masterpage paths.
    let (header_path, section_paths, masterpage_paths) =
        resolve_content_paths(opf_info.as_ref(), &zip_names);
    report.stats.section_count = section_paths.len();
    report.stats.masterpage_count = masterpage_paths.len();

    // 4. Validate `Contents/header.xml`.
    let header_tables = if let Some(ref hpath) = header_path {
        if zip_names.contains(hpath) {
            validate_header_xml(
                &mut zip,
                hpath,
                &bin_item_ids,
                section_paths.len(),
                opts,
                &mut report,
            )
        } else {
            report.error(
                SchemaViolationCode::MissingHeaderXml,
                hpath,
                format!("Referenced header XML '{hpath}' is missing from archive"),
            );
            HeaderTables::default()
        }
    } else {
        report.error(
            SchemaViolationCode::MissingHeaderXml,
            "Contents/header.xml",
            "HWPX package is missing required Contents/header.xml",
        );
        HeaderTables::default()
    };

    // 5. Validate `Contents/section*.xml`.
    if section_paths.is_empty() {
        report.error(
            SchemaViolationCode::MissingSectionXml,
            "Contents/section0.xml",
            "HWPX package contains no section XML files",
        );
    } else {
        let manifest_ids: BTreeSet<String> = opf_info
            .as_ref()
            .map(|o| o.manifest_id_to_path.keys().cloned().collect())
            .unwrap_or_default();

        for spath in &section_paths {
            if !zip_names.contains(spath) {
                report.error(
                    SchemaViolationCode::MissingSectionXml,
                    spath,
                    format!("Section XML '{spath}' is missing from archive"),
                );
                continue;
            }
            validate_section_xml(
                &mut zip,
                spath,
                &header_tables,
                &bin_item_ids,
                &manifest_ids,
                opts,
                &mut report,
            );
        }
    }

    // 6. Validate `Contents/masterpage*.xml` if present.
    for mpath in &masterpage_paths {
        if zip_names.contains(mpath) {
            validate_masterpage_xml(&mut zip, mpath, &header_tables, &bin_item_ids, &mut report);
        }
    }

    report
}

fn validate_mimetype(
    index: Option<usize>,
    method: Option<CompressionMethod>,
    bytes: Option<&[u8]>,
    report: &mut SchemaReport,
) {
    let Some(idx) = index else {
        report.error(
            SchemaViolationCode::MissingMimetype,
            "mimetype",
            "KS X 6101 / OCF requires an uncompressed 'mimetype' entry as the first ZIP member",
        );
        return;
    };

    if idx != 0 {
        report.error(
            SchemaViolationCode::MimetypeNotFirst,
            "mimetype",
            format!("'mimetype' must be the first ZIP entry (index 0), found at index {idx}"),
        );
    }

    if let Some(m) = method
        && m != CompressionMethod::Stored
    {
        report.error(
            SchemaViolationCode::MimetypeCompressed,
            "mimetype",
            format!("'mimetype' must be stored uncompressed (Stored), found {m:?}"),
        );
    }

    match bytes {
        Some(b) if b == HWPX_MIMETYPE.as_bytes() => {}
        Some(b) => {
            let preview = String::from_utf8_lossy(b);
            report.error(
                SchemaViolationCode::MimetypeContentMismatch,
                "mimetype",
                format!(
                    "'mimetype' must be exact bytes '{HWPX_MIMETYPE}', found '{preview}' ({} bytes)",
                    b.len()
                ),
            );
        }
        None => {
            report.error(
                SchemaViolationCode::MimetypeContentMismatch,
                "mimetype",
                "Failed to read 'mimetype' entry payload",
            );
        }
    }
}

fn validate_container_xml(
    zip: &mut ZipArchive<Cursor<&[u8]>>,
    zip_names: &BTreeSet<String>,
    report: &mut SchemaReport,
) -> Option<String> {
    const CONTAINER_PATH: &str = "META-INF/container.xml";
    if !zip_names.contains(CONTAINER_PATH) {
        report.error(
            SchemaViolationCode::MissingContainerXml,
            CONTAINER_PATH,
            "HWPX package is missing required META-INF/container.xml",
        );
        return None;
    }

    let xml = match read_zip_utf8(zip, CONTAINER_PATH) {
        Ok(s) => s,
        Err(msg) => {
            report.error(SchemaViolationCode::MalformedXml, CONTAINER_PATH, msg);
            return None;
        }
    };

    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut saw_root = false;
    let mut rootfile_path: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = local_name(qname.as_ref());
                if !saw_root {
                    saw_root = true;
                    let ns = collect_namespaces(e);
                    let has_ocf_ns = ns.values().any(|v| v == NS_OCF_CONTAINER);
                    if local != "container" {
                        report.error(
                            SchemaViolationCode::MalformedXml,
                            CONTAINER_PATH,
                            format!("Expected root element <ocf:container>, found <{local}>"),
                        );
                    }
                    if !has_ocf_ns {
                        report.error(
                            SchemaViolationCode::MissingRequiredNamespace,
                            CONTAINER_PATH,
                            format!("Missing required OCF namespace '{NS_OCF_CONTAINER}'"),
                        );
                    }
                }
                if local == "rootfile" && rootfile_path.is_none() {
                    if let Some(fp) = attr_value(e, "full-path") {
                        let norm = fp.trim().trim_start_matches('/').to_string();
                        if !norm.is_empty() {
                            rootfile_path = Some(norm);
                        }
                    }
                    if let Some(mt) = attr_value(e, "media-type")
                        && mt != "application/hwpml-package+xml"
                    {
                        report.warn(
                            SchemaViolationCode::UnexpectedMediaType,
                            CONTAINER_PATH,
                            format!(
                                "Expected rootfile media-type 'application/hwpml-package+xml', found '{mt}'"
                            ),
                        );
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                report.error(
                    SchemaViolationCode::MalformedXml,
                    CONTAINER_PATH,
                    format!("XML parse error: {e}"),
                );
                return None;
            }
            _ => {}
        }
        buf.clear();
    }

    let Some(path) = rootfile_path else {
        report.error(
            SchemaViolationCode::MissingRootfile,
            CONTAINER_PATH,
            "META-INF/container.xml is missing <rootfile full-path=\"...\"/>",
        );
        return None;
    };

    if !zip_names.contains(&path) {
        report.error(
            SchemaViolationCode::MissingOpfPackage,
            &path,
            format!("Rootfile target '{path}' declared in META-INF/container.xml does not exist in archive"),
        );
        return None;
    }

    Some(path)
}

struct OpfPackageInfo {
    manifest_id_to_path: BTreeMap<String, String>,
    spine_idrefs: Vec<String>,
}

fn validate_opf_package(
    zip: &mut ZipArchive<Cursor<&[u8]>>,
    opf_path: &str,
    zip_names: &BTreeSet<String>,
    report: &mut SchemaReport,
) -> Option<OpfPackageInfo> {
    let xml = match read_zip_utf8(zip, opf_path) {
        Ok(s) => s,
        Err(msg) => {
            report.error(SchemaViolationCode::MalformedXml, opf_path, msg);
            return None;
        }
    };

    let base_dir = opf_path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");

    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut saw_root = false;
    let mut in_manifest = false;
    let mut in_spine = false;

    let mut manifest_id_to_path: BTreeMap<String, String> = BTreeMap::new();
    let mut spine_idrefs: Vec<String> = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let local = local_name(qname.as_ref());
                if !saw_root {
                    saw_root = true;
                    check_opf_root(e, local, opf_path, report);
                }
                match local {
                    "manifest" => in_manifest = true,
                    "spine" => in_spine = true,
                    "item" if in_manifest => {
                        record_opf_manifest_item(
                            e,
                            opf_path,
                            base_dir,
                            zip_names,
                            &mut manifest_id_to_path,
                            report,
                        );
                    }
                    "itemref" if in_spine => {
                        if let Some(idref) = attr_value(e, "idref") {
                            spine_idrefs.push(idref);
                        } else {
                            report.error(
                                SchemaViolationCode::SpineDanglingIdRef,
                                opf_path,
                                "<opf:itemref> is missing required 'idref' attribute",
                            );
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = local_name(qname.as_ref());
                if !saw_root {
                    saw_root = true;
                    check_opf_root(e, local, opf_path, report);
                }
                match local {
                    "item" if in_manifest => {
                        record_opf_manifest_item(
                            e,
                            opf_path,
                            base_dir,
                            zip_names,
                            &mut manifest_id_to_path,
                            report,
                        );
                    }
                    "itemref" if in_spine => {
                        if let Some(idref) = attr_value(e, "idref") {
                            spine_idrefs.push(idref);
                        } else {
                            report.error(
                                SchemaViolationCode::SpineDanglingIdRef,
                                opf_path,
                                "<opf:itemref> is missing required 'idref' attribute",
                            );
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(ref e)) => match local_name(e.name().as_ref()) {
                "manifest" => in_manifest = false,
                "spine" => in_spine = false,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => {
                report.error(
                    SchemaViolationCode::MalformedXml,
                    opf_path,
                    format!("XML parse error in OPF package: {e}"),
                );
                return None;
            }
            _ => {}
        }
        buf.clear();
    }

    report.stats.manifest_item_count = manifest_id_to_path.len();
    report.stats.spine_item_count = spine_idrefs.len();

    if spine_idrefs.is_empty() {
        report.error(
            SchemaViolationCode::SpineEmpty,
            opf_path,
            "OPF <spine> has no <itemref> entries",
        );
    } else {
        for idref in &spine_idrefs {
            report.stats.checked_idrefs += 1;
            if !manifest_id_to_path.contains_key(idref) {
                report.error(
                    SchemaViolationCode::SpineDanglingIdRef,
                    opf_path,
                    format!("OPF <spine> itemref idref='{idref}' does not exist in <manifest>"),
                );
            }
        }
    }

    Some(OpfPackageInfo {
        manifest_id_to_path,
        spine_idrefs,
    })
}

fn check_opf_root(e: &BytesStart<'_>, local: &str, opf_path: &str, report: &mut SchemaReport) {
    if local != "package" {
        report.error(
            SchemaViolationCode::MalformedXml,
            opf_path,
            format!("Expected OPF root <opf:package>, found <{local}>"),
        );
    }
    let ns = collect_namespaces(e);
    if !ns.values().any(|v| v == NS_OPF) {
        report.error(
            SchemaViolationCode::MissingRequiredNamespace,
            opf_path,
            format!("Missing required OPF namespace '{NS_OPF}'"),
        );
    }
}

fn record_opf_manifest_item(
    e: &BytesStart<'_>,
    opf_path: &str,
    base_dir: &str,
    zip_names: &BTreeSet<String>,
    manifest: &mut BTreeMap<String, String>,
    report: &mut SchemaReport,
) {
    let id = attr_value(e, "id").unwrap_or_default();
    let href = attr_value(e, "href").unwrap_or_default();
    let media_type = attr_value(e, "media-type").unwrap_or_default();

    if id.trim().is_empty() || href.trim().is_empty() {
        report.error(
            SchemaViolationCode::ManifestInvalidItem,
            opf_path,
            format!("OPF <item> must have non-empty 'id' and 'href' (id='{id}', href='{href}')"),
        );
        return;
    }
    if media_type.trim().is_empty() {
        report.warn(
            SchemaViolationCode::UnexpectedMediaType,
            opf_path,
            format!("OPF <item id='{id}'> is missing 'media-type' attribute"),
        );
    }

    let direct = href.trim_start_matches('/').to_string();
    let resolved = if zip_names.contains(&direct) {
        direct
    } else if !base_dir.is_empty() {
        let rel = format!("{base_dir}/{direct}");
        if zip_names.contains(&rel) {
            rel
        } else {
            report.error(
                SchemaViolationCode::ManifestMissingHrefTarget,
                opf_path,
                format!(
                    "OPF manifest item id='{id}' href='{href}' does not resolve to an entry in ZIP"
                ),
            );
            direct
        }
    } else {
        report.error(
            SchemaViolationCode::ManifestMissingHrefTarget,
            opf_path,
            format!(
                "OPF manifest item id='{id}' href='{href}' does not resolve to an entry in ZIP"
            ),
        );
        direct
    };

    if manifest.insert(id.clone(), resolved).is_some() {
        report.error(
            SchemaViolationCode::ManifestDuplicateId,
            opf_path,
            format!("Duplicate OPF manifest item id='{id}'"),
        );
    }
}

fn resolve_content_paths(
    opf: Option<&OpfPackageInfo>,
    zip_names: &BTreeSet<String>,
) -> (Option<String>, Vec<String>, Vec<String>) {
    let mut header_path: Option<String> = None;
    let mut section_paths: Vec<String> = Vec::new();
    let mut seen_sections: BTreeSet<String> = BTreeSet::new();
    let mut masterpage_paths: Vec<String> = Vec::new();

    if let Some(o) = opf {
        if let Some(h) = o.manifest_id_to_path.get("header") {
            header_path = Some(h.clone());
        } else {
            header_path = o
                .manifest_id_to_path
                .values()
                .find(|p| p.ends_with("header.xml"))
                .cloned();
        }

        for idref in &o.spine_idrefs {
            if let Some(path) = o.manifest_id_to_path.get(idref) {
                if header_path.as_deref() == Some(path.as_str()) || path.ends_with("header.xml") {
                    continue;
                }
                if seen_sections.insert(path.clone()) {
                    section_paths.push(path.clone());
                }
            }
        }

        for path in o.manifest_id_to_path.values() {
            if path.contains("masterpage") && path.ends_with(".xml") {
                masterpage_paths.push(path.clone());
            }
        }
    }

    if header_path.is_none() && zip_names.contains("Contents/header.xml") {
        header_path = Some("Contents/header.xml".to_string());
    }

    if section_paths.is_empty() {
        let mut fallback: Vec<String> = zip_names
            .iter()
            .filter(|n| n.starts_with("Contents/section") && n.ends_with(".xml"))
            .cloned()
            .collect();
        fallback.sort();
        section_paths = fallback;
    }

    if masterpage_paths.is_empty() {
        masterpage_paths = zip_names
            .iter()
            .filter(|n| n.starts_with("Contents/masterpage") && n.ends_with(".xml"))
            .cloned()
            .collect();
    }
    masterpage_paths.sort();
    masterpage_paths.dedup();

    (header_path, section_paths, masterpage_paths)
}

#[derive(Default)]
struct HeaderTables {
    /// Per-script fontface IDs (`"HANGUL"`, `"LATIN"`, etc. -> set of font IDs).
    fonts_by_lang: BTreeMap<String, BTreeSet<u32>>,
    border_fill_ids: BTreeSet<u32>,
    char_pr_ids: BTreeSet<u32>,
    tab_pr_ids: BTreeSet<u32>,
    numbering_ids: BTreeSet<u32>,
    bullet_ids: BTreeSet<u32>,
    para_pr_ids: BTreeSet<u32>,
    style_ids: BTreeSet<u32>,
    memo_pr_ids: BTreeSet<u32>,
}

impl HeaderTables {
    fn has_border_fill(&self, id: u32) -> bool {
        if self.border_fill_ids.contains(&id) {
            return true;
        }
        // Real-world 1-based HWPX files sometimes encode "no borderFill" as 0.
        if id == 0
            && !self.border_fill_ids.is_empty()
            && self.border_fill_ids.iter().next().copied() == Some(1)
        {
            return true;
        }
        false
    }
}

struct DeferredHeaderRefs {
    font_refs: Vec<(String, String, u32)>,
    char_pr_refs: Vec<(String, u32)>,
    para_pr_refs: Vec<(String, u32)>,
    border_fill_refs: Vec<(String, u32)>,
    tab_pr_refs: Vec<(String, u32)>,
    style_refs: Vec<(String, u32)>,
    numbering_refs: Vec<(String, u32)>,
    bullet_refs: Vec<(String, u32)>,
    binary_refs: Vec<(String, String)>,
}

impl DeferredHeaderRefs {
    fn new() -> Self {
        Self {
            font_refs: Vec::new(),
            char_pr_refs: Vec::new(),
            para_pr_refs: Vec::new(),
            border_fill_refs: Vec::new(),
            tab_pr_refs: Vec::new(),
            style_refs: Vec::new(),
            numbering_refs: Vec::new(),
            bullet_refs: Vec::new(),
            binary_refs: Vec::new(),
        }
    }
}

fn validate_header_xml(
    zip: &mut ZipArchive<Cursor<&[u8]>>,
    header_path: &str,
    bin_item_ids: &BTreeSet<String>,
    actual_section_count: usize,
    opts: &SchemaValidationOptions,
    report: &mut SchemaReport,
) -> HeaderTables {
    let mut tables = HeaderTables::default();
    let xml = match read_zip_utf8(zip, header_path) {
        Ok(s) => s,
        Err(msg) => {
            report.error(SchemaViolationCode::MalformedXml, header_path, msg);
            return tables;
        }
    };

    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut saw_root = false;
    let mut has_hp_ns = false;
    let mut used_hp_prefix = false;

    let mut current_font_lang: Option<String> = None;
    let mut expected_font_cnt: Option<usize> = None;
    let mut actual_font_cnt: usize = 0;

    let mut container_expected: BTreeMap<String, usize> = BTreeMap::new();
    let mut container_actual: BTreeMap<String, usize> = BTreeMap::new();
    let mut current_char_pr_id: Option<u32> = None;
    let mut current_para_pr_id: Option<u32> = None;
    let mut in_numbering = false;
    let mut in_bullet = false;
    let mut refs = DeferredHeaderRefs::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let raw_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if raw_name.starts_with("hp:") {
                    used_hp_prefix = true;
                }
                let local = local_name(e.name().as_ref()).to_string();
                if !saw_root {
                    saw_root = true;
                    has_hp_ns = check_header_root(
                        e,
                        &local,
                        header_path,
                        actual_section_count,
                        opts,
                        report,
                    );
                }
                handle_header_element(
                    e,
                    &local,
                    header_path,
                    false,
                    &mut tables,
                    &mut refs,
                    &mut current_font_lang,
                    &mut expected_font_cnt,
                    &mut actual_font_cnt,
                    &mut container_expected,
                    &mut container_actual,
                    &mut current_char_pr_id,
                    &mut current_para_pr_id,
                    &mut in_numbering,
                    &mut in_bullet,
                );
            }
            Ok(Event::Empty(ref e)) => {
                let raw_name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if raw_name.starts_with("hp:") {
                    used_hp_prefix = true;
                }
                let local = local_name(e.name().as_ref()).to_string();
                if !saw_root {
                    saw_root = true;
                    has_hp_ns = check_header_root(
                        e,
                        &local,
                        header_path,
                        actual_section_count,
                        opts,
                        report,
                    );
                }
                handle_header_element(
                    e,
                    &local,
                    header_path,
                    true,
                    &mut tables,
                    &mut refs,
                    &mut current_font_lang,
                    &mut expected_font_cnt,
                    &mut actual_font_cnt,
                    &mut container_expected,
                    &mut container_actual,
                    &mut current_char_pr_id,
                    &mut current_para_pr_id,
                    &mut in_numbering,
                    &mut in_bullet,
                );
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let local = local_name(qname.as_ref());
                match local {
                    "fontface" => {
                        if opts.check_item_counts
                            && let (Some(lang), Some(exp)) =
                                (current_font_lang.as_deref(), expected_font_cnt)
                            && exp != actual_font_cnt
                        {
                            report.warn(
                                SchemaViolationCode::ItemCountMismatch,
                                format!("{header_path}:fontface[{lang}]"),
                                format!(
                                    "fontface lang='{lang}' declares fontCnt={exp}, found {actual_font_cnt}"
                                ),
                            );
                        }
                        current_font_lang = None;
                        expected_font_cnt = None;
                        actual_font_cnt = 0;
                    }
                    "charPr" => current_char_pr_id = None,
                    "paraPr" => current_para_pr_id = None,
                    "numbering" => in_numbering = false,
                    "bullet" => in_bullet = false,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                report.error(
                    SchemaViolationCode::MalformedXml,
                    header_path,
                    format!("XML parse error in header: {e}"),
                );
                return tables;
            }
            _ => {}
        }
        buf.clear();
    }

    if used_hp_prefix && !has_hp_ns {
        report.error(
            SchemaViolationCode::MissingRequiredNamespace,
            header_path,
            format!("Prefix 'hp:' used in header.xml without declaring '{NS_OWPML_PARA}'"),
        );
    }

    if opts.check_item_counts {
        for (container, exp) in &container_expected {
            let act = container_actual.get(container).copied().unwrap_or(0);
            if *exp != act {
                report.warn(
                    SchemaViolationCode::ItemCountMismatch,
                    format!("{header_path}:{container}"),
                    format!("<hh:{container}> declares itemCnt={exp}, found {act} items"),
                );
            }
        }
    }

    // Populate inventory stats.
    report.stats.font_count = tables.fonts_by_lang.values().map(BTreeSet::len).sum();
    report.stats.border_fill_count = tables.border_fill_ids.len();
    report.stats.char_pr_count = tables.char_pr_ids.len();
    report.stats.para_pr_count = tables.para_pr_ids.len();
    report.stats.tab_pr_count = tables.tab_pr_ids.len();
    report.stats.style_count = tables.style_ids.len();
    report.stats.numbering_count = tables.numbering_ids.len();
    report.stats.bullet_count = tables.bullet_ids.len();

    // Validate deferred header-internal IDREFs.
    for (loc, lang, font_id) in refs.font_refs {
        report.stats.checked_idrefs += 1;
        let exists = tables
            .fonts_by_lang
            .get(&lang)
            .is_some_and(|set| set.contains(&font_id));
        if !exists {
            report.error(
                SchemaViolationCode::DanglingFontRef,
                loc,
                format!("fontRef {lang}='{font_id}' does not match any <hh:font> in lang='{lang}'"),
            );
        }
    }
    for (loc, id) in refs.char_pr_refs {
        report.stats.checked_idrefs += 1;
        if !tables.char_pr_ids.contains(&id) {
            report.error(
                SchemaViolationCode::DanglingCharPrIdRef,
                loc,
                format!("charPrIDRef='{id}' is out of bounds (not defined in <hh:charProperties>)"),
            );
        }
    }
    for (loc, id) in refs.para_pr_refs {
        report.stats.checked_idrefs += 1;
        if !tables.para_pr_ids.contains(&id) {
            report.error(
                SchemaViolationCode::DanglingParaPrIdRef,
                loc,
                format!("paraPrIDRef='{id}' is out of bounds (not defined in <hh:paraProperties>)"),
            );
        }
    }
    for (loc, id) in refs.border_fill_refs {
        report.stats.checked_idrefs += 1;
        if !tables.has_border_fill(id) {
            report.error(
                SchemaViolationCode::DanglingBorderFillIdRef,
                loc,
                format!(
                    "borderFillIDRef='{id}' is out of bounds (not defined in <hh:borderFills>)"
                ),
            );
        }
    }
    for (loc, id) in refs.tab_pr_refs {
        report.stats.checked_idrefs += 1;
        if !tables.tab_pr_ids.is_empty() && !tables.tab_pr_ids.contains(&id) {
            report.error(
                SchemaViolationCode::DanglingTabPrIdRef,
                loc,
                format!("tabPrIDRef='{id}' is out of bounds (not defined in <hh:tabProperties>)"),
            );
        }
    }
    for (loc, id) in refs.style_refs {
        report.stats.checked_idrefs += 1;
        if !tables.style_ids.is_empty() && !tables.style_ids.contains(&id) {
            report.error(
                SchemaViolationCode::DanglingStyleIdRef,
                loc,
                format!("style reference '{id}' is out of bounds (not defined in <hh:styles>)"),
            );
        }
    }
    for (loc, id) in refs.numbering_refs {
        report.stats.checked_idrefs += 1;
        if !tables.numbering_ids.is_empty() && !tables.numbering_ids.contains(&id) {
            report.error(
                SchemaViolationCode::DanglingNumberingIdRef,
                loc,
                format!("heading numbering idRef='{id}' is not defined in <hh:numberings>"),
            );
        }
    }
    for (loc, id) in refs.bullet_refs {
        report.stats.checked_idrefs += 1;
        if !tables.bullet_ids.is_empty() && !tables.bullet_ids.contains(&id) {
            report.error(
                SchemaViolationCode::DanglingBulletIdRef,
                loc,
                format!("heading bullet idRef='{id}' is not defined in <hh:bullets>"),
            );
        }
    }
    for (loc, bin_ref) in refs.binary_refs {
        report.stats.checked_idrefs += 1;
        if !bin_item_ids.contains(&bin_ref) {
            report.error(
                SchemaViolationCode::DanglingBinaryItemIdRef,
                loc,
                format!(
                    "binaryItemIDRef='{bin_ref}' does not match any OPF manifest or BinData item"
                ),
            );
        }
    }

    tables
}

fn check_header_root(
    e: &BytesStart<'_>,
    local: &str,
    header_path: &str,
    actual_section_count: usize,
    opts: &SchemaValidationOptions,
    report: &mut SchemaReport,
) -> bool {
    if local != "head" {
        report.error(
            SchemaViolationCode::MalformedXml,
            header_path,
            format!("Expected header root <hh:head>, found <{local}>"),
        );
    }
    let ns = collect_namespaces(e);
    if !ns.values().any(|v| v == NS_OWPML_HEAD) {
        report.error(
            SchemaViolationCode::MissingRequiredNamespace,
            header_path,
            format!("header.xml missing required namespace '{NS_OWPML_HEAD}'"),
        );
    }
    if !ns.values().any(|v| v == NS_OWPML_CORE) {
        report.error(
            SchemaViolationCode::MissingRequiredNamespace,
            header_path,
            format!("header.xml missing required namespace '{NS_OWPML_CORE}'"),
        );
    }
    let has_hp_ns = ns.values().any(|v| v == NS_OWPML_PARA);
    if !has_hp_ns && opts.strict_header_hp_namespace {
        report.error(
            SchemaViolationCode::MissingRequiredNamespace,
            header_path,
            format!("header.xml missing required namespace '{NS_OWPML_PARA}'"),
        );
    }

    if opts.check_item_counts
        && let Some(sec_cnt) = attr_u32(e, "secCnt")
        && sec_cnt as usize != actual_section_count
    {
        report.warn(
            SchemaViolationCode::SectionCountMismatch,
            header_path,
            format!(
                "<hh:head secCnt=\"{sec_cnt}\"> does not match actual section count ({actual_section_count})"
            ),
        );
    }

    has_hp_ns
}

#[allow(clippy::too_many_arguments)]
fn handle_header_element(
    e: &BytesStart<'_>,
    local: &str,
    header_path: &str,
    is_empty: bool,
    tables: &mut HeaderTables,
    refs: &mut DeferredHeaderRefs,
    current_font_lang: &mut Option<String>,
    expected_font_cnt: &mut Option<usize>,
    actual_font_cnt: &mut usize,
    container_expected: &mut BTreeMap<String, usize>,
    container_actual: &mut BTreeMap<String, usize>,
    current_char_pr_id: &mut Option<u32>,
    current_para_pr_id: &mut Option<u32>,
    in_numbering: &mut bool,
    in_bullet: &mut bool,
) {
    match local {
        "fontfaces" | "borderFills" | "charProperties" | "tabProperties" | "numberings"
        | "bullets" | "paraProperties" | "styles" | "memoProperties" => {
            if let Some(cnt) = attr_u32(e, "itemCnt") {
                container_expected.insert(local.to_string(), cnt as usize);
            }
        }
        "fontface" => {
            *container_actual.entry("fontfaces".to_string()).or_insert(0) += 1;
            let lang = attr_value(e, "lang")
                .unwrap_or_default()
                .to_ascii_uppercase();
            if !is_empty {
                *current_font_lang = Some(lang.clone());
                *expected_font_cnt = attr_u32(e, "fontCnt").map(|v| v as usize);
                *actual_font_cnt = 0;
            }
            tables.fonts_by_lang.entry(lang).or_default();
        }
        "font" => {
            *actual_font_cnt += 1;
            if let (Some(lang), Some(id)) = (current_font_lang.as_ref(), attr_u32(e, "id")) {
                tables
                    .fonts_by_lang
                    .entry(lang.clone())
                    .or_default()
                    .insert(id);
            }
            if let Some(bin_ref) = attr_non_empty(e, "binaryItemIDRef") {
                refs.binary_refs
                    .push((format!("{header_path}:font"), bin_ref));
            }
        }
        "substFont" => {
            if let Some(bin_ref) = attr_non_empty(e, "binaryItemIDRef") {
                refs.binary_refs
                    .push((format!("{header_path}:substFont"), bin_ref));
            }
        }
        "borderFill" => {
            *container_actual
                .entry("borderFills".to_string())
                .or_insert(0) += 1;
            if let Some(id) = attr_u32(e, "id") {
                tables.border_fill_ids.insert(id);
            }
        }
        "img" => {
            if let Some(bin_ref) = attr_non_empty(e, "binaryItemIDRef") {
                refs.binary_refs
                    .push((format!("{header_path}:img"), bin_ref));
            }
        }
        "charPr" => {
            *container_actual
                .entry("charProperties".to_string())
                .or_insert(0) += 1;
            let id = attr_u32(e, "id");
            if let Some(cid) = id {
                tables.char_pr_ids.insert(cid);
                if !is_empty {
                    *current_char_pr_id = Some(cid);
                }
            }
            if let Some(bf) = attr_u32(e, "borderFillIDRef") {
                let loc = format!("{header_path}:charPr[id={}]", id.unwrap_or(0));
                refs.border_fill_refs.push((loc, bf));
            }
        }
        "fontRef" => {
            let loc = format!(
                "{header_path}:charPr[id={}]->fontRef",
                current_char_pr_id.unwrap_or(0)
            );
            for (attr, lang) in [
                ("hangul", "HANGUL"),
                ("latin", "LATIN"),
                ("hanja", "HANJA"),
                ("japanese", "JAPANESE"),
                ("other", "OTHER"),
                ("symbol", "SYMBOL"),
                ("user", "USER"),
            ] {
                if let Some(fid) = attr_u32(e, attr) {
                    refs.font_refs.push((loc.clone(), lang.to_string(), fid));
                }
            }
        }
        "tabPr" => {
            *container_actual
                .entry("tabProperties".to_string())
                .or_insert(0) += 1;
            if let Some(id) = attr_u32(e, "id") {
                tables.tab_pr_ids.insert(id);
            }
        }
        "numbering" => {
            *container_actual
                .entry("numberings".to_string())
                .or_insert(0) += 1;
            if let Some(id) = attr_u32(e, "id") {
                tables.numbering_ids.insert(id);
            }
            if !is_empty {
                *in_numbering = true;
            }
        }
        "bullet" => {
            *container_actual.entry("bullets".to_string()).or_insert(0) += 1;
            if let Some(id) = attr_u32(e, "id") {
                tables.bullet_ids.insert(id);
            }
            if !is_empty {
                *in_bullet = true;
            }
        }
        "paraHead" if *in_numbering || *in_bullet => {
            if let Some(cid) = attr_u32(e, "charPrIDRef")
                && cid != PARA_HEAD_INHERIT_CHAR_PR
                && cid != u32::from(u16::MAX)
            {
                let kind = if *in_numbering { "numbering" } else { "bullet" };
                refs.char_pr_refs
                    .push((format!("{header_path}:{kind}/paraHead"), cid));
            }
        }
        "paraPr" => {
            *container_actual
                .entry("paraProperties".to_string())
                .or_insert(0) += 1;
            let id = attr_u32(e, "id");
            if let Some(pid) = id {
                tables.para_pr_ids.insert(pid);
                if !is_empty {
                    *current_para_pr_id = Some(pid);
                }
            }
            if let Some(tid) = attr_u32(e, "tabPrIDRef") {
                refs.tab_pr_refs
                    .push((format!("{header_path}:paraPr[id={}]", id.unwrap_or(0)), tid));
            }
        }
        "border" if current_para_pr_id.is_some() => {
            if let Some(bf) = attr_u32(e, "borderFillIDRef") {
                refs.border_fill_refs.push((
                    format!(
                        "{header_path}:paraPr[id={}]->border",
                        current_para_pr_id.unwrap_or(0)
                    ),
                    bf,
                ));
            }
        }
        "heading" if current_para_pr_id.is_some() => {
            let htype = attr_value(e, "type")
                .unwrap_or_default()
                .to_ascii_uppercase();
            if let Some(id_ref) = attr_u32(e, "idRef") {
                let loc = format!(
                    "{header_path}:paraPr[id={}]->heading",
                    current_para_pr_id.unwrap_or(0)
                );
                match htype.as_str() {
                    "NUMBER" | "OUTLINE" => refs.numbering_refs.push((loc, id_ref)),
                    "BULLET" => refs.bullet_refs.push((loc, id_ref)),
                    _ => {}
                }
            }
        }
        "style" => {
            *container_actual.entry("styles".to_string()).or_insert(0) += 1;
            let id = attr_u32(e, "id");
            if let Some(sid) = id {
                tables.style_ids.insert(sid);
            }
            let loc = format!("{header_path}:style[id={}]", id.unwrap_or(0));
            if let Some(pid) = attr_u32(e, "paraPrIDRef") {
                refs.para_pr_refs.push((loc.clone(), pid));
            }
            if let Some(cid) = attr_u32(e, "charPrIDRef") {
                refs.char_pr_refs.push((loc.clone(), cid));
            }
            if let Some(next_id) = attr_u32(e, "nextStyleIDRef") {
                refs.style_refs.push((loc, next_id));
            }
        }
        "memoPr" => {
            *container_actual
                .entry("memoProperties".to_string())
                .or_insert(0) += 1;
            if let Some(id) = attr_u32(e, "id") {
                tables.memo_pr_ids.insert(id);
            }
        }
        _ => {}
    }
}

fn validate_section_xml(
    zip: &mut ZipArchive<Cursor<&[u8]>>,
    sec_path: &str,
    tables: &HeaderTables,
    bin_item_ids: &BTreeSet<String>,
    manifest_ids: &BTreeSet<String>,
    opts: &SchemaValidationOptions,
    report: &mut SchemaReport,
) {
    let xml = match read_zip_utf8(zip, sec_path) {
        Ok(s) => s,
        Err(msg) => {
            report.error(SchemaViolationCode::MalformedXml, sec_path, msg);
            return;
        }
    };

    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let mut saw_root = false;
    let mut stack: Vec<String> = Vec::new();
    let mut top_para_count: usize = 0;
    let mut first_para_run_count: usize = 0;
    let mut sec_pr_count: usize = 0;
    let mut in_sec_pr = false;

    let mut field_begins: BTreeSet<u32> = BTreeSet::new();
    let mut field_ends: BTreeSet<u32> = BTreeSet::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let local = local_name(e.name().as_ref()).to_string();
                if !saw_root {
                    saw_root = true;
                    check_section_root(e, &local, sec_path, report);
                }

                // Track top-level paragraph & run indices BEFORE pushing `local`.
                if local == "p" && stack.len() == 1 && stack[0] == "sec" {
                    top_para_count += 1;
                }
                if local == "run"
                    && stack.len() == 2
                    && stack[0] == "sec"
                    && stack[1] == "p"
                    && top_para_count == 1
                {
                    first_para_run_count += 1;
                }

                if local == "secPr" {
                    sec_pr_count += 1;
                    in_sec_pr = true;
                    validate_sec_pr_placement(
                        &stack,
                        top_para_count,
                        first_para_run_count,
                        sec_path,
                        report,
                    );
                }

                check_section_element_refs(
                    e,
                    &local,
                    in_sec_pr,
                    sec_path,
                    tables,
                    bin_item_ids,
                    manifest_ids,
                    &mut field_begins,
                    &mut field_ends,
                    report,
                );

                stack.push(local);
            }
            Ok(Event::Empty(ref e)) => {
                let local = local_name(e.name().as_ref()).to_string();
                if !saw_root {
                    saw_root = true;
                    check_section_root(e, &local, sec_path, report);
                }

                if local == "p" && stack.len() == 1 && stack[0] == "sec" {
                    top_para_count += 1;
                }
                if local == "run"
                    && stack.len() == 2
                    && stack[0] == "sec"
                    && stack[1] == "p"
                    && top_para_count == 1
                {
                    first_para_run_count += 1;
                }

                if local == "secPr" {
                    sec_pr_count += 1;
                    validate_sec_pr_placement(
                        &stack,
                        top_para_count,
                        first_para_run_count,
                        sec_path,
                        report,
                    );
                }

                check_section_element_refs(
                    e,
                    &local,
                    in_sec_pr,
                    sec_path,
                    tables,
                    bin_item_ids,
                    manifest_ids,
                    &mut field_begins,
                    &mut field_ends,
                    report,
                );
            }
            Ok(Event::End(ref e)) => {
                let qname = e.name();
                let local = local_name(qname.as_ref());
                if local == "secPr" {
                    in_sec_pr = false;
                }
                stack.pop();
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                report.error(
                    SchemaViolationCode::MalformedXml,
                    sec_path,
                    format!("XML parse error in section: {e}"),
                );
                return;
            }
            _ => {}
        }
        buf.clear();
    }

    if sec_pr_count == 0 {
        report.error(
            SchemaViolationCode::MissingSecPr,
            sec_path,
            "Section XML is missing required <hp:secPr> inside the first paragraph's first run",
        );
    }

    if opts.check_field_pairing {
        for id in &field_begins {
            if !field_ends.contains(id) {
                report.warn(
                    SchemaViolationCode::UnpairedFieldMarker,
                    sec_path,
                    format!("<hp:fieldBegin id=\"{id}\"> has no matching <hp:fieldEnd beginIDRef=\"{id}\"/>"),
                );
            }
        }
        for id in &field_ends {
            if !field_begins.contains(id) {
                report.warn(
                    SchemaViolationCode::UnpairedFieldMarker,
                    sec_path,
                    format!("<hp:fieldEnd beginIDRef=\"{id}\"> has no matching <hp:fieldBegin id=\"{id}\"/>"),
                );
            }
        }
    }
}

fn check_section_root(e: &BytesStart<'_>, local: &str, sec_path: &str, report: &mut SchemaReport) {
    if local != "sec" {
        report.error(
            SchemaViolationCode::MalformedXml,
            sec_path,
            format!("Expected section root <hs:sec>, found <{local}>"),
        );
    }
    let ns = collect_namespaces(e);
    for required in [NS_OWPML_SEC, NS_OWPML_PARA, NS_OWPML_CORE] {
        if !ns.values().any(|v| v == required) {
            report.error(
                SchemaViolationCode::MissingRequiredNamespace,
                sec_path,
                format!("Section XML missing required OWPML namespace '{required}'"),
            );
        }
    }
}

fn validate_sec_pr_placement(
    parent_stack: &[String],
    top_para_count: usize,
    first_para_run_count: usize,
    sec_path: &str,
    report: &mut SchemaReport,
) {
    let valid_ancestry = parent_stack.len() == 3
        && parent_stack[0] == "sec"
        && parent_stack[1] == "p"
        && parent_stack[2] == "run";
    if !(valid_ancestry && top_para_count == 1 && first_para_run_count == 1) {
        let path_desc = if parent_stack.is_empty() {
            "<root>".to_string()
        } else {
            parent_stack.join("/")
        };
        report.error(
            SchemaViolationCode::MisplacedSecPr,
            sec_path,
            format!(
                "<hp:secPr> must be placed inside the first top-level <hp:p>'s first <hp:run> \
                 (sec/p[1]/run[1]), found under '{path_desc}' (top_para={top_para_count}, run={first_para_run_count})"
            ),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn check_section_element_refs(
    e: &BytesStart<'_>,
    local: &str,
    in_sec_pr: bool,
    sec_path: &str,
    tables: &HeaderTables,
    bin_item_ids: &BTreeSet<String>,
    manifest_ids: &BTreeSet<String>,
    field_begins: &mut BTreeSet<u32>,
    field_ends: &mut BTreeSet<u32>,
    report: &mut SchemaReport,
) {
    if let Some(pid) = attr_u32(e, "paraPrIDRef") {
        report.stats.checked_idrefs += 1;
        if !tables.para_pr_ids.contains(&pid) {
            report.error(
                SchemaViolationCode::DanglingParaPrIdRef,
                format!("{sec_path}:{local}"),
                format!("paraPrIDRef='{pid}' on <{local}> is not defined in header.xml"),
            );
        }
    }

    if let Some(cid) = attr_u32(e, "charPrIDRef") {
        report.stats.checked_idrefs += 1;
        if !tables.char_pr_ids.contains(&cid) {
            report.error(
                SchemaViolationCode::DanglingCharPrIdRef,
                format!("{sec_path}:{local}"),
                format!("charPrIDRef='{cid}' on <{local}> is not defined in header.xml"),
            );
        }
    }

    if local == "charPr"
        && let Some(cid) = attr_u32(e, "prIDRef")
    {
        report.stats.checked_idrefs += 1;
        if !tables.char_pr_ids.contains(&cid) {
            report.error(
                SchemaViolationCode::DanglingCharPrIdRef,
                format!("{sec_path}:compose/charPr"),
                format!("prIDRef='{cid}' on <hp:charPr> is not defined in header.xml"),
            );
        }
    }

    if let Some(sid) = attr_u32(e, "styleIDRef") {
        report.stats.checked_idrefs += 1;
        if !tables.style_ids.is_empty() && !tables.style_ids.contains(&sid) {
            report.error(
                SchemaViolationCode::DanglingStyleIdRef,
                format!("{sec_path}:{local}"),
                format!("styleIDRef='{sid}' on <{local}> is not defined in header.xml"),
            );
        }
    }

    if let Some(bf) = attr_u32(e, "borderFillIDRef") {
        report.stats.checked_idrefs += 1;
        if !tables.has_border_fill(bf) {
            report.error(
                SchemaViolationCode::DanglingBorderFillIdRef,
                format!("{sec_path}:{local}"),
                format!("borderFillIDRef='{bf}' on <{local}> is not defined in header.xml"),
            );
        }
    }

    if let Some(bin_ref) = attr_non_empty(e, "binaryItemIDRef") {
        report.stats.checked_idrefs += 1;
        if !bin_item_ids.contains(&bin_ref) {
            report.error(
                SchemaViolationCode::DanglingBinaryItemIdRef,
                format!("{sec_path}:{local}"),
                format!(
                    "binaryItemIDRef='{bin_ref}' on <{local}> does not match any OPF manifest or BinData item"
                ),
            );
        }
    }

    if local == "pagePr" && in_sec_pr {
        let w = attr_u32(e, "width").unwrap_or(0);
        let h = attr_u32(e, "height").unwrap_or(0);
        if w == 0 || h == 0 {
            report.error(
                SchemaViolationCode::InvalidPagePr,
                format!("{sec_path}:pagePr"),
                format!("<hp:pagePr> must have positive width and height (width={w}, height={h})"),
            );
        }
        if let Some(land) = attr_value(e, "landscape")
            && !matches!(land.as_str(), "WIDELY" | "NARROWLY")
        {
            report.error(
                SchemaViolationCode::InvalidPagePr,
                format!("{sec_path}:pagePr"),
                format!(
                    "<hp:pagePr landscape=\"{land}\"> must be 'WIDELY' (portrait) or 'NARROWLY' (landscape)"
                ),
            );
        }
    }

    if local == "masterPage"
        && in_sec_pr
        && let Some(id_ref) = attr_non_empty(e, "idRef")
    {
        report.stats.checked_idrefs += 1;
        if !manifest_ids.is_empty() && !manifest_ids.contains(&id_ref) {
            report.error(
                SchemaViolationCode::DanglingMasterPageIdRef,
                format!("{sec_path}:masterPage"),
                format!("<hp:masterPage idRef=\"{id_ref}\"/> is not declared in OPF manifest"),
            );
        }
    }

    if local == "fieldBegin"
        && let Some(id) = attr_u32(e, "id")
    {
        field_begins.insert(id);
    }
    if local == "fieldEnd"
        && let Some(id) = attr_u32(e, "beginIDRef")
    {
        field_ends.insert(id);
    }
}

fn validate_masterpage_xml(
    zip: &mut ZipArchive<Cursor<&[u8]>>,
    mp_path: &str,
    tables: &HeaderTables,
    bin_item_ids: &BTreeSet<String>,
    report: &mut SchemaReport,
) {
    let xml = match read_zip_utf8(zip, mp_path) {
        Ok(s) => s,
        Err(msg) => {
            report.error(SchemaViolationCode::MalformedXml, mp_path, msg);
            return;
        }
    };
    let mut reader = Reader::from_str(&xml);
    let mut buf = Vec::new();
    let empty_manifest = BTreeSet::new();
    let mut dummy_begins = BTreeSet::new();
    let mut dummy_ends = BTreeSet::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let local = local_name(e.name().as_ref()).to_string();
                check_section_element_refs(
                    e,
                    &local,
                    false,
                    mp_path,
                    tables,
                    bin_item_ids,
                    &empty_manifest,
                    &mut dummy_begins,
                    &mut dummy_ends,
                    report,
                );
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                report.error(
                    SchemaViolationCode::MalformedXml,
                    mp_path,
                    format!("XML parse error in masterpage: {e}"),
                );
                return;
            }
            _ => {}
        }
        buf.clear();
    }
}

fn read_zip_utf8(zip: &mut ZipArchive<Cursor<&[u8]>>, path: &str) -> Result<String, String> {
    let mut file = zip
        .by_name(path)
        .map_err(|e| format!("Failed to open ZIP entry '{path}': {e}"))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| format!("Failed to read ZIP entry '{path}': {e}"))?;
    String::from_utf8(bytes).map_err(|e| format!("ZIP entry '{path}' is not valid UTF-8: {e}"))
}

fn local_name(raw: &[u8]) -> &str {
    let s = std::str::from_utf8(raw).unwrap_or("");
    s.rsplit_once(':').map(|(_, local)| local).unwrap_or(s)
}

fn collect_namespaces(e: &BytesStart<'_>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for attr in e.attributes().flatten() {
        let key = std::str::from_utf8(attr.key.as_ref()).unwrap_or("");
        if key == "xmlns" || key.starts_with("xmlns:") {
            let val = attr
                .unescape_value()
                .map(|v| v.into_owned())
                .unwrap_or_default();
            out.insert(key.to_string(), val);
        }
    }
    out
}

fn attr_value(e: &BytesStart<'_>, target: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        let raw_key = std::str::from_utf8(attr.key.as_ref()).unwrap_or("");
        let local_key = raw_key.rsplit_once(':').map(|(_, l)| l).unwrap_or(raw_key);
        if (raw_key == target || local_key == target)
            && let Ok(v) = attr.unescape_value()
        {
            return Some(v.into_owned());
        }
    }
    None
}

fn attr_non_empty(e: &BytesStart<'_>, target: &str) -> Option<String> {
    attr_value(e, target).filter(|s| !s.trim().is_empty())
}

fn attr_u32(e: &BytesStart<'_>, target: &str) -> Option<u32> {
    attr_value(e, target)?.trim().parse::<u32>().ok()
}

fn file_stem_of(path: &str) -> Option<&str> {
    let file = path.rsplit('/').next()?;
    let stem = file.rsplit_once('.').map(|(s, _)| s).unwrap_or(file);
    if stem.is_empty() { None } else { Some(stem) }
}

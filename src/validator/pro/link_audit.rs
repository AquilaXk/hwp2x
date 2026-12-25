//! Hyperlink, Bookmark, Asset & Metadata Compliance Auditor (`link_audit`).
//!
//! Comprehensive pre-flight compliance audit covering:
//! - **Hyperlinks (`LINK-001`..`LINK-005`)**: URI scheme safety (`javascript:`/`vbscript:`/`data:`/`file:`
//!   blocked), broken internal `#bookmark` target resolution, ambiguous/empty anchor text,
//!   external domain classification (`go.kr` Korean Gov, `ac.kr`/`or.kr` Public/Edu, URL shorteners,
//!   private/localhost targets, raw IPs), and insecure plain `http://` upgrade hints.
//! - **Image DPI & Asset Bloat (`ASSET-001`..`ASSET-004`)**: Pure-Rust header decoding for
//!   PNG, JPEG, BMP, GIF, and WebP to compute exact print DPI against `PictureObject` dimensions,
//!   flagging low-DPI pixelation, oversampled bloat, large individual/total payloads, and orphan `BinData`.
//! - **Metadata Completeness (`META-001`..`META-003`)**: Weighted completeness score (`0..=100`)
//!   across `title`, `author`, `subject`, `keywords`, `created`, `modified` plus default/placeholder detection.
//!
//! 100% pure-Rust and WASM-safe.

use crate::model::{BinDataItem, Document, FieldKind, InlineControl, Paragraph};
use crate::validator::{Severity, ValidationFinding};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Configurable thresholds for [`audit_links_and_assets`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkAuditConfig {
    /// Minimum acceptable print resolution in DPI (default `150.0`).
    pub min_print_dpi: f64,
    /// Critical pixelation resolution threshold in DPI (default `72.0`).
    pub critical_low_dpi: f64,
    /// Maximum reasonable print DPI before flagging oversampled bloat (default `600.0`).
    pub max_reasonable_dpi: f64,
    /// Oversampled bloat byte threshold (default `512 KiB`).
    pub oversampled_bloat_bytes: usize,
    /// Maximum recommended single embedded asset size in bytes (default `5 MiB`).
    pub max_single_asset_bytes: usize,
    /// Maximum recommended total embedded asset payload in bytes (default `20 MiB`).
    pub max_total_assets_bytes: usize,
    /// Warn when plain `http://` links could be upgraded to `https://` (default `true`).
    pub warn_insecure_http: bool,
}

impl Default for LinkAuditConfig {
    fn default() -> Self {
        Self {
            min_print_dpi: 150.0,
            critical_low_dpi: 72.0,
            max_reasonable_dpi: 600.0,
            oversampled_bloat_bytes: 512 * 1024,
            max_single_asset_bytes: 5 * 1024 * 1024,
            max_total_assets_bytes: 20 * 1024 * 1024,
            warn_insecure_http: true,
        }
    }
}

/// URI scheme security classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UriSchemeClass {
    SafeHttps,
    InsecureHttp,
    Contact,
    InternalBookmark,
    Dangerous,
    MalformedOrEmpty,
}

/// External domain risk / governance classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalDomainClass {
    NotApplicable,
    KoreanGovernment,
    KoreanPublicOrEdu,
    ExternalCommercial,
    UrlShortener,
    InternalOrLocal,
    RawIpAddress,
}

/// Audited hyperlink record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HyperlinkAuditEntry {
    pub location: String,
    pub uri: String,
    pub anchor_text: String,
    pub scheme_class: UriSchemeClass,
    pub domain_class: ExternalDomainClass,
    pub host: Option<String>,
    pub broken_bookmark_target: bool,
    pub ambiguous_anchor: bool,
}

/// Detected embedded image format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFormatKind {
    Png,
    Jpeg,
    Bmp,
    Gif,
    WebP,
    Unknown,
}

/// Audited embedded image / asset record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageAssetAuditEntry {
    pub location: String,
    pub bin_item_id: u16,
    pub format: ImageFormatKind,
    pub byte_size: usize,
    pub pixel_width: Option<u32>,
    pub pixel_height: Option<u32>,
    pub display_width_mm: f64,
    pub display_height_mm: f64,
    pub effective_dpi: Option<f64>,
}

/// Metadata completeness summary (`0..=100`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetadataCompleteness {
    pub score_percent: u8,
    pub present_fields: Vec<String>,
    pub missing_fields: Vec<String>,
    pub placeholder_fields: Vec<String>,
}

/// Complete link, bookmark, asset, and metadata audit report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkAssetAuditReport {
    pub compliant: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub hyperlinks: Vec<HyperlinkAuditEntry>,
    pub defined_bookmarks: Vec<String>,
    pub orphan_bookmarks: Vec<String>,
    pub image_assets: Vec<ImageAssetAuditEntry>,
    pub orphan_bin_data_ids: Vec<u16>,
    pub total_asset_bytes: usize,
    pub metadata: MetadataCompleteness,
    pub findings: Vec<ValidationFinding>,
}

impl LinkAssetAuditReport {
    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.findings.iter().any(|f| f.rule_id == rule_id)
    }
}

const AMBIGUOUS_ANCHOR_LABELS: &[&str] = &[
    "여기",
    "이곳",
    "클릭",
    "클릭하세요",
    "바로가기",
    "링크",
    "자세히",
    "자세히 보기",
    "더보기",
    "더 보기",
    "참고",
    "click",
    "click here",
    "here",
    "link",
    "more",
    "read more",
    "learn more",
    "this",
    "this link",
    "go",
    "url",
    "website",
];

const URL_SHORTENERS: &[&str] = &[
    "bit.ly",
    "tinyurl.com",
    "t.co",
    "goo.gl",
    "ow.ly",
    "is.gd",
    "buff.ly",
    "rebrand.ly",
    "shorturl.at",
    "han.gl",
    "me2.do",
    "vo.la",
    "url.kr",
    "zrr.kr",
];

/// Runs the complete Hyperlink, Bookmark, Asset DPI/Bloat, and Metadata Compliance audit.
pub fn audit_links_and_assets(doc: &Document, config: &LinkAuditConfig) -> LinkAssetAuditReport {
    let mut findings = Vec::new();

    // 1. Collect all bookmark definitions across body, headers, footers, tables, shapes, footnotes.
    let mut bookmark_defs: HashMap<String, Vec<String>> = HashMap::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let sec_loc = format!("s{s_idx}");
        for (pi, p) in sec.paragraphs.iter().enumerate() {
            collect_bookmarks(p, &format!("{sec_loc}:pi={pi}"), &mut bookmark_defs);
        }
        for (hi, hf) in sec.headers.iter().enumerate() {
            for (pi, p) in hf.paragraphs.iter().enumerate() {
                collect_bookmarks(
                    p,
                    &format!("{sec_loc}:header={hi}:pi={pi}"),
                    &mut bookmark_defs,
                );
            }
        }
        for (fi, hf) in sec.footers.iter().enumerate() {
            for (pi, p) in hf.paragraphs.iter().enumerate() {
                collect_bookmarks(
                    p,
                    &format!("{sec_loc}:footer={fi}:pi={pi}"),
                    &mut bookmark_defs,
                );
            }
        }
    }

    let bin_map: HashMap<u16, &BinDataItem> =
        doc.doc_info.bin_data.iter().map(|b| (b.id, b)).collect();

    // 2. Audit all hyperlinks and image usages recursively.
    let mut hyperlinks = Vec::new();
    let mut referenced_bookmarks: HashSet<String> = HashSet::new();
    let mut referenced_bin_ids: HashSet<u16> = HashSet::new();
    let mut image_assets = Vec::new();

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        let sec_loc = format!("s{s_idx}");
        for (pi, p) in sec.paragraphs.iter().enumerate() {
            audit_para_links_and_assets(
                p,
                &format!("{sec_loc}:pi={pi}"),
                config,
                &bookmark_defs,
                &bin_map,
                &mut hyperlinks,
                &mut referenced_bookmarks,
                &mut referenced_bin_ids,
                &mut image_assets,
                &mut findings,
            );
        }
        for (hi, hf) in sec.headers.iter().enumerate() {
            for (pi, p) in hf.paragraphs.iter().enumerate() {
                audit_para_links_and_assets(
                    p,
                    &format!("{sec_loc}:header={hi}:pi={pi}"),
                    config,
                    &bookmark_defs,
                    &bin_map,
                    &mut hyperlinks,
                    &mut referenced_bookmarks,
                    &mut referenced_bin_ids,
                    &mut image_assets,
                    &mut findings,
                );
            }
        }
        for (fi, hf) in sec.footers.iter().enumerate() {
            for (pi, p) in hf.paragraphs.iter().enumerate() {
                audit_para_links_and_assets(
                    p,
                    &format!("{sec_loc}:footer={fi}:pi={pi}"),
                    config,
                    &bookmark_defs,
                    &bin_map,
                    &mut hyperlinks,
                    &mut referenced_bookmarks,
                    &mut referenced_bin_ids,
                    &mut image_assets,
                    &mut findings,
                );
            }
        }
    }

    // 3. Asset bloat & orphan BinData checks.
    let mut total_asset_bytes = 0usize;
    let mut orphan_bin_data_ids = Vec::new();
    for bin in &doc.doc_info.bin_data {
        total_asset_bytes = total_asset_bytes.saturating_add(bin.data.len());
        let loc = format!("docinfo:binData={}", bin.id);

        if bin.data.len() > config.max_single_asset_bytes {
            findings.push(ValidationFinding::new(
                "ASSET-002",
                Severity::Warning,
                &loc,
                format!(
                    "Embedded asset '{}' (id={}) is large ({:.2} MiB > {:.2} MiB limit)",
                    bin.name,
                    bin.id,
                    bin.data.len() as f64 / (1024.0 * 1024.0),
                    config.max_single_asset_bytes as f64 / (1024.0 * 1024.0),
                ),
                Some(
                    "Compress or re-encode the image (PNG/JPEG/WebP) to reduce document bloat"
                        .to_string(),
                ),
            ));
        }

        // Uncompressed BMP > 256 KiB warning
        let (fmt, _) = probe_image_dimensions(&bin.data);
        if fmt == ImageFormatKind::Bmp && bin.data.len() > 256 * 1024 {
            findings.push(ValidationFinding::new(
                "ASSET-002",
                Severity::Warning,
                &loc,
                format!(
                    "Uncompressed BMP asset '{}' (id={}, {:.1} KiB) inflates document size",
                    bin.name,
                    bin.id,
                    bin.data.len() as f64 / 1024.0
                ),
                Some("Convert uncompressed BMP images to lossless PNG or JPEG".to_string()),
            ));
        }

        if !referenced_bin_ids.contains(&bin.id) {
            orphan_bin_data_ids.push(bin.id);
            findings.push(ValidationFinding::new(
                "ASSET-004",
                Severity::Info,
                &loc,
                format!(
                    "Unreferenced orphan BinData item '{}' (id={}, {} bytes)",
                    bin.name,
                    bin.id,
                    bin.data.len()
                ),
                Some("Remove unreferenced binary assets to shrink file size".to_string()),
            ));
        }
    }

    if total_asset_bytes > config.max_total_assets_bytes {
        findings.push(ValidationFinding::new(
            "ASSET-003",
            Severity::Warning,
            "docinfo:binData",
            format!(
                "Total embedded BinData payload ({:.2} MiB) exceeds recommended threshold ({:.2} MiB)",
                total_asset_bytes as f64 / (1024.0 * 1024.0),
                config.max_total_assets_bytes as f64 / (1024.0 * 1024.0),
            ),
            Some("Downsample oversized images and remove unused binary items".to_string()),
        ));
    }

    // 4. Metadata completeness check.
    let metadata = audit_metadata(doc, &mut findings);

    let mut defined_bookmarks: Vec<String> = bookmark_defs.keys().cloned().collect();
    defined_bookmarks.sort();
    let mut orphan_bookmarks: Vec<String> = defined_bookmarks
        .iter()
        .filter(|b| !referenced_bookmarks.contains(*b))
        .cloned()
        .collect();
    orphan_bookmarks.sort();

    let error_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warning_count = findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .count();

    LinkAssetAuditReport {
        compliant: error_count == 0,
        error_count,
        warning_count,
        hyperlinks,
        defined_bookmarks,
        orphan_bookmarks,
        image_assets,
        orphan_bin_data_ids,
        total_asset_bytes,
        metadata,
        findings,
    }
}

fn collect_bookmarks(para: &Paragraph, loc: &str, out: &mut HashMap<String, Vec<String>>) {
    for (ri, run) in para.runs.iter().enumerate() {
        let run_loc = format!("{loc}:run={ri}");
        match &run.control {
            Some(InlineControl::Field(f)) if f.kind == FieldKind::Bookmark => {
                let name = f.name.trim();
                if !name.is_empty() {
                    out.entry(name.to_string()).or_default().push(run_loc);
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        for (p_idx, p) in cell.paragraphs.iter().enumerate() {
                            collect_bookmarks(
                                p,
                                &format!("{loc}:tbl:r{r_idx}c{c_idx}:p{p_idx}"),
                                out,
                            );
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for (p_idx, p) in tb.paragraphs.iter().enumerate() {
                    collect_bookmarks(p, &format!("{run_loc}:textbox:p{p_idx}"), out);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for (p_idx, p) in sh.paragraphs.iter().enumerate() {
                    collect_bookmarks(p, &format!("{run_loc}:shape:p{p_idx}"), out);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (p_idx, p) in fn_obj.paragraphs.iter().enumerate() {
                    collect_bookmarks(p, &format!("{run_loc}:footnote:p{p_idx}"), out);
                }
            }
            _ => {}
        }
    }
}

/// Classifies a hyperlink URI's scheme safety and optional extracted host.
pub fn classify_uri_scheme(raw_uri: &str) -> (UriSchemeClass, Option<String>) {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return (UriSchemeClass::MalformedOrEmpty, None);
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return (UriSchemeClass::Dangerous, None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:")
        || lower.starts_with("file:")
    {
        return (UriSchemeClass::Dangerous, None);
    }
    if trimmed.starts_with('#') {
        return (UriSchemeClass::InternalBookmark, None);
    }
    if lower.starts_with("mailto:") || lower.starts_with("tel:") {
        let host = if let Some(rest) = lower.strip_prefix("mailto:") {
            rest.split('@')
                .nth(1)
                .map(|h| h.split('?').next().unwrap_or(h).to_string())
        } else {
            None
        };
        return (UriSchemeClass::Contact, host);
    }
    if let Some(rest) = lower.strip_prefix("https://") {
        let host = extract_authority_host(rest);
        if host.is_none() {
            return (UriSchemeClass::MalformedOrEmpty, None);
        }
        return (UriSchemeClass::SafeHttps, host);
    }
    if let Some(rest) = lower.strip_prefix("http://") {
        let host = extract_authority_host(rest);
        if host.is_none() {
            return (UriSchemeClass::MalformedOrEmpty, None);
        }
        return (UriSchemeClass::InsecureHttp, host);
    }
    (UriSchemeClass::MalformedOrEmpty, None)
}

fn extract_authority_host(after_scheme: &str) -> Option<String> {
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    if authority.is_empty() {
        return None;
    }
    // Strip optional userinfo@
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        // IPv6 literal like [::1]:8080
        host_port
            .split(']')
            .next()
            .map(|s| s.trim_start_matches('['))
            .unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Classifies an external web hostname into governance / security buckets.
pub fn classify_external_domain(host: &str) -> ExternalDomainClass {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return ExternalDomainClass::NotApplicable;
    }

    // Localhost / loopback / private network / internal suffixes
    if h == "localhost"
        || h == "::1"
        || h == "127.0.0.1"
        || h.starts_with("127.")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".corp")
        || h.ends_with(".lan")
        || is_private_ipv4(&h)
    {
        return ExternalDomainClass::InternalOrLocal;
    }

    if is_ipv4_literal(&h) {
        return ExternalDomainClass::RawIpAddress;
    }

    if URL_SHORTENERS
        .iter()
        .any(|&s| h == s || h.ends_with(&format!(".{s}")))
    {
        return ExternalDomainClass::UrlShortener;
    }

    if h == "go.kr" || h.ends_with(".go.kr") || h == "korea.kr" || h.ends_with(".korea.kr") {
        return ExternalDomainClass::KoreanGovernment;
    }

    if h.ends_with(".or.kr")
        || h.ends_with(".ac.kr")
        || h.ends_with(".re.kr")
        || h.ends_with(".hs.kr")
        || h.ends_with(".ms.kr")
        || h.ends_with(".es.kr")
        || h.ends_with(".kg.kr")
        || h.ends_with(".sc.kr")
    {
        return ExternalDomainClass::KoreanPublicOrEdu;
    }

    ExternalDomainClass::ExternalCommercial
}

fn parse_ipv4(host: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut octets = [0u8; 4];
    for (i, p) in parts.iter().enumerate() {
        octets[i] = p.parse::<u8>().ok()?;
    }
    Some(octets)
}

fn is_ipv4_literal(host: &str) -> bool {
    parse_ipv4(host).is_some()
}

fn is_private_ipv4(host: &str) -> bool {
    let Some([a, b, _, _]) = parse_ipv4(host) else {
        return false;
    };
    a == 10
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
}

#[allow(clippy::too_many_arguments)]
fn audit_para_links_and_assets(
    para: &Paragraph,
    loc: &str,
    config: &LinkAuditConfig,
    bookmark_defs: &HashMap<String, Vec<String>>,
    bin_map: &HashMap<u16, &BinDataItem>,
    hyperlinks: &mut Vec<HyperlinkAuditEntry>,
    referenced_bookmarks: &mut HashSet<String>,
    referenced_bin_ids: &mut HashSet<u16>,
    image_assets: &mut Vec<ImageAssetAuditEntry>,
    findings: &mut Vec<ValidationFinding>,
) {
    for (ri, run) in para.runs.iter().enumerate() {
        let run_loc = format!("{loc}:run={ri}");
        match &run.control {
            Some(InlineControl::Field(f)) if f.kind == FieldKind::Hyperlink => {
                let raw_uri = if !f.command.trim().is_empty() {
                    f.command.trim()
                } else {
                    f.instruction.trim()
                };
                let anchor = f.text.trim();
                let (scheme_class, host) = classify_uri_scheme(raw_uri);
                let domain_class = match (&scheme_class, &host) {
                    (UriSchemeClass::SafeHttps | UriSchemeClass::InsecureHttp, Some(h)) => {
                        classify_external_domain(h)
                    }
                    _ => ExternalDomainClass::NotApplicable,
                };

                // LINK-001: Dangerous / malformed URI scheme
                match scheme_class {
                    UriSchemeClass::Dangerous => {
                        findings.push(ValidationFinding::new(
                            "LINK-001",
                            Severity::Error,
                            &run_loc,
                            format!("Dangerous hyperlink URI scheme detected: {raw_uri:?}"),
                            Some("Remove executable/local URI and use https://, mailto:, or #bookmark".to_string()),
                        ));
                    }
                    UriSchemeClass::MalformedOrEmpty => {
                        findings.push(ValidationFinding::new(
                            "LINK-001",
                            Severity::Error,
                            &run_loc,
                            format!("Empty or malformed hyperlink URI: {raw_uri:?}"),
                            Some(
                                "Provide a valid https://, mailto:, tel:, or #bookmark target"
                                    .to_string(),
                            ),
                        ));
                    }
                    UriSchemeClass::InsecureHttp
                        if config.warn_insecure_http
                            && domain_class != ExternalDomainClass::InternalOrLocal =>
                    {
                        findings.push(ValidationFinding::new(
                            "LINK-005",
                            Severity::Warning,
                            &run_loc,
                            format!(
                                "Unencrypted HTTP hyperlink {raw_uri:?} should be upgraded to HTTPS"
                            ),
                            Some(format!(
                                "Upgrade link scheme to 'https://{}'",
                                raw_uri
                                    .trim_start_matches("http://")
                                    .trim_start_matches("HTTP://")
                            )),
                        ));
                    }
                    _ => {}
                }

                // LINK-002: Internal #bookmark target resolution
                let mut broken_bookmark_target = false;
                if scheme_class == UriSchemeClass::InternalBookmark {
                    let target = raw_uri.trim_start_matches('#').trim();
                    if target.is_empty() || !bookmark_defs.contains_key(target) {
                        broken_bookmark_target = true;
                        findings.push(ValidationFinding::new(
                            "LINK-002",
                            Severity::Error,
                            &run_loc,
                            format!(
                                "Broken internal bookmark target '{raw_uri}' — no matching Bookmark found in document"
                            ),
                            Some("Define a matching Bookmark control or update the '#target' fragment".to_string()),
                        ));
                    } else {
                        referenced_bookmarks.insert(target.to_string());
                    }
                }

                // LINK-003: Ambiguous / empty / raw-URL anchor text
                let anchor_lower = anchor.to_lowercase();
                let mut ambiguous_anchor = false;
                if anchor.is_empty() {
                    ambiguous_anchor = true;
                    findings.push(ValidationFinding::new(
                        "LINK-003",
                        Severity::Error,
                        &run_loc,
                        format!("Hyperlink to {raw_uri:?} has empty anchor text"),
                        Some(
                            "Provide descriptive anchor text explaining the destination"
                                .to_string(),
                        ),
                    ));
                } else if AMBIGUOUS_ANCHOR_LABELS.contains(&anchor_lower.as_str()) {
                    ambiguous_anchor = true;
                    findings.push(ValidationFinding::new(
                        "LINK-003",
                        Severity::Warning,
                        &run_loc,
                        format!("Ambiguous hyperlink anchor text {anchor:?} (WCAG 2.4.4)"),
                        Some("Replace generic text like '여기'/'click here' with a descriptive label".to_string()),
                    ));
                } else if anchor_lower.starts_with("http://")
                    || anchor_lower.starts_with("https://")
                    || anchor_lower.starts_with("www.")
                {
                    ambiguous_anchor = true;
                    findings.push(ValidationFinding::new(
                        "LINK-003",
                        Severity::Warning,
                        &run_loc,
                        format!("Hyperlink uses raw URL {anchor:?} as anchor text"),
                        Some(
                            "Use human-readable anchor text describing the linked resource"
                                .to_string(),
                        ),
                    ));
                }

                // LINK-004: Domain risk warnings (URL shorteners, private/local hosts, raw IPs)
                match domain_class {
                    ExternalDomainClass::InternalOrLocal => {
                        findings.push(ValidationFinding::new(
                            "LINK-004",
                            Severity::Warning,
                            &run_loc,
                            format!(
                                "Hyperlink points to internal/localhost address ({}) unreachable externally",
                                host.as_deref().unwrap_or(raw_uri)
                            ),
                            Some("Replace internal/localhost links with public URLs before distribution".to_string()),
                        ));
                    }
                    ExternalDomainClass::UrlShortener => {
                        findings.push(ValidationFinding::new(
                            "LINK-004",
                            Severity::Warning,
                            &run_loc,
                            format!(
                                "Opaque URL shortener domain ({}) obscures link destination",
                                host.as_deref().unwrap_or(raw_uri)
                            ),
                            Some(
                                "Expand shortened URL to its canonical destination URL".to_string(),
                            ),
                        ));
                    }
                    ExternalDomainClass::RawIpAddress => {
                        findings.push(ValidationFinding::new(
                            "LINK-004",
                            Severity::Warning,
                            &run_loc,
                            format!(
                                "Hyperlink targets raw IP address ({}) instead of a stable domain name",
                                host.as_deref().unwrap_or(raw_uri)
                            ),
                            Some("Use a stable HTTPS domain name instead of a bare IP address".to_string()),
                        ));
                    }
                    _ => {}
                }

                hyperlinks.push(HyperlinkAuditEntry {
                    location: run_loc,
                    uri: raw_uri.to_string(),
                    anchor_text: anchor.to_string(),
                    scheme_class,
                    domain_class,
                    host,
                    broken_bookmark_target,
                    ambiguous_anchor,
                });
            }
            Some(InlineControl::Picture(pic)) => {
                referenced_bin_ids.insert(pic.bin_item_id);
                let disp_w_mm = pic.width.to_mm();
                let disp_h_mm = pic.height.to_mm();
                if let Some(bin) = bin_map.get(&pic.bin_item_id) {
                    let (fmt, dims) = probe_image_dimensions(&bin.data);
                    let effective_dpi = match dims {
                        Some((pw, ph)) if disp_w_mm > 0.0 && disp_h_mm > 0.0 => {
                            let dpi_x = f64::from(pw) / (disp_w_mm / 25.4);
                            let dpi_y = f64::from(ph) / (disp_h_mm / 25.4);
                            Some(dpi_x.min(dpi_y))
                        }
                        _ => None,
                    };

                    if let Some(dpi) = effective_dpi {
                        if dpi < config.critical_low_dpi {
                            findings.push(ValidationFinding::new(
                                "ASSET-001",
                                Severity::Warning,
                                &run_loc,
                                format!(
                                    "Picture (bin_item_id={}) has critically low print resolution ({dpi:.1} DPI < {:.0} DPI)",
                                    pic.bin_item_id, config.critical_low_dpi
                                ),
                                Some("Replace with a higher-resolution image (>= 150 DPI for print, 300 DPI ideal)".to_string()),
                            ));
                        } else if dpi < config.min_print_dpi {
                            findings.push(ValidationFinding::new(
                                "ASSET-001",
                                Severity::Info,
                                &run_loc,
                                format!(
                                    "Picture (bin_item_id={}) is below standard print resolution ({dpi:.1} DPI < {:.0} DPI)",
                                    pic.bin_item_id, config.min_print_dpi
                                ),
                                Some(format!(
                                    "Use an image with at least {:.0} DPI at displayed size ({disp_w_mm:.1}mm x {disp_h_mm:.1}mm)",
                                    config.min_print_dpi
                                )),
                            ));
                        } else if dpi > config.max_reasonable_dpi
                            && bin.data.len() > config.oversampled_bloat_bytes
                        {
                            findings.push(ValidationFinding::new(
                                "ASSET-002",
                                Severity::Warning,
                                &run_loc,
                                format!(
                                    "Oversampled picture (bin_item_id={}) renders at {dpi:.0} DPI ({:.1} KiB) causing avoidable bloat",
                                    pic.bin_item_id,
                                    bin.data.len() as f64 / 1024.0
                                ),
                                Some("Downsample image to 300 DPI to significantly reduce document size".to_string()),
                            ));
                        }
                    }

                    image_assets.push(ImageAssetAuditEntry {
                        location: run_loc,
                        bin_item_id: pic.bin_item_id,
                        format: fmt,
                        byte_size: bin.data.len(),
                        pixel_width: dims.map(|(w, _)| w),
                        pixel_height: dims.map(|(_, h)| h),
                        display_width_mm: disp_w_mm,
                        display_height_mm: disp_h_mm,
                        effective_dpi,
                    });
                }
            }
            Some(InlineControl::Emf(emf)) => {
                referenced_bin_ids.insert(emf.bin_item_id);
            }
            Some(InlineControl::Table(tbl)) => {
                for (r_idx, row) in tbl.rows.iter().enumerate() {
                    for (c_idx, cell) in row.cells.iter().enumerate() {
                        for (p_idx, p) in cell.paragraphs.iter().enumerate() {
                            audit_para_links_and_assets(
                                p,
                                &format!("{loc}:tbl:r{r_idx}c{c_idx}:p{p_idx}"),
                                config,
                                bookmark_defs,
                                bin_map,
                                hyperlinks,
                                referenced_bookmarks,
                                referenced_bin_ids,
                                image_assets,
                                findings,
                            );
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for (p_idx, p) in tb.paragraphs.iter().enumerate() {
                    audit_para_links_and_assets(
                        p,
                        &format!("{run_loc}:textbox:p{p_idx}"),
                        config,
                        bookmark_defs,
                        bin_map,
                        hyperlinks,
                        referenced_bookmarks,
                        referenced_bin_ids,
                        image_assets,
                        findings,
                    );
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for (p_idx, p) in sh.paragraphs.iter().enumerate() {
                    audit_para_links_and_assets(
                        p,
                        &format!("{run_loc}:shape:p{p_idx}"),
                        config,
                        bookmark_defs,
                        bin_map,
                        hyperlinks,
                        referenced_bookmarks,
                        referenced_bin_ids,
                        image_assets,
                        findings,
                    );
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (p_idx, p) in fn_obj.paragraphs.iter().enumerate() {
                    audit_para_links_and_assets(
                        p,
                        &format!("{run_loc}:footnote:p{p_idx}"),
                        config,
                        bookmark_defs,
                        bin_map,
                        hyperlinks,
                        referenced_bookmarks,
                        referenced_bin_ids,
                        image_assets,
                        findings,
                    );
                }
            }
            _ => {}
        }
    }
}

/// Pure-Rust image header dimension prober supporting PNG, JPEG, BMP, GIF, and WebP.
pub fn probe_image_dimensions(bytes: &[u8]) -> (ImageFormatKind, Option<(u32, u32)>) {
    // 1. PNG: 8-byte signature + IHDR chunk (length 13 + "IHDR" + 4-byte width + 4-byte height)
    if bytes.len() >= 24 && bytes[0..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return (ImageFormatKind::Png, (w > 0 && h > 0).then_some((w, h)));
    }

    // 2. GIF: "GIF87a" or "GIF89a" + LE u16 width & height at offsets 6..10
    if bytes.len() >= 10 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return (ImageFormatKind::Gif, (w > 0 && h > 0).then_some((w, h)));
    }

    // 3. BMP: "BM" + DIB header (BITMAPINFOHEADER at offset 18..26)
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        return (ImageFormatKind::Bmp, (w > 0 && h > 0).then_some((w, h)));
    }

    // 4. WebP: "RIFF" + size + "WEBP" + ("VP8X" / "VP8L" / "VP8 ")
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let chunk = &bytes[12..16];
        if chunk == b"VP8X" && bytes.len() >= 30 {
            let w = 1
                + (u32::from(bytes[24])
                    | (u32::from(bytes[25]) << 8)
                    | (u32::from(bytes[26]) << 16));
            let h = 1
                + (u32::from(bytes[27])
                    | (u32::from(bytes[28]) << 8)
                    | (u32::from(bytes[29]) << 16));
            return (ImageFormatKind::WebP, Some((w, h)));
        }
        if chunk == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            return (ImageFormatKind::WebP, Some((w, h)));
        }
        if chunk == b"VP8 "
            && bytes.len() >= 30
            && bytes[23] == 0x9D
            && bytes[24] == 0x01
            && bytes[25] == 0x2A
        {
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            return (ImageFormatKind::WebP, (w > 0 && h > 0).then_some((w, h)));
        }
        return (ImageFormatKind::WebP, None);
    }

    // 5. JPEG: 0xFF 0xD8 + scan markers for SOF0..SOF3/SOF5..SOF7/SOF9..SOF11/SOF13..SOF15
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 1 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break; // EOI or SOS
            }
            if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                continue; // standalone markers
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            let is_sof = matches!(
                marker,
                0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
            );
            if is_sof && seg_len >= 7 {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                return (ImageFormatKind::Jpeg, (w > 0 && h > 0).then_some((w, h)));
            }
            i += seg_len;
        }
        return (ImageFormatKind::Jpeg, None);
    }

    (ImageFormatKind::Unknown, None)
}

const PLACEHOLDER_TITLES: &[&str] = &[
    "untitled",
    "document",
    "document1",
    "빈 문서",
    "빈 문서 1",
    "제목 없음",
    "제목없음",
    "문서1",
    "test",
    "sample",
];

const PLACEHOLDER_AUTHORS: &[&str] = &[
    "user",
    "admin",
    "administrator",
    "owner",
    "pc",
    "unknown",
    "작성자",
    "사용자",
    "관리자",
];

fn audit_metadata(doc: &Document, findings: &mut Vec<ValidationFinding>) -> MetadataCompleteness {
    let s = &doc.summary;
    let fields: [(&str, &str, u8, bool); 6] = [
        ("title", s.title.trim(), 25, true),
        ("author", s.author.trim(), 25, true),
        ("subject", s.subject.trim(), 15, false),
        ("keywords", s.keywords.trim(), 15, false),
        ("created", s.created.trim(), 10, false),
        ("modified", s.modified.trim(), 10, false),
    ];

    let mut score: u8 = 0;
    let mut present_fields = Vec::new();
    let mut missing_fields = Vec::new();
    let mut placeholder_fields = Vec::new();

    for (name, val, weight, is_primary) in fields {
        if val.is_empty() {
            missing_fields.push(name.to_string());
            if is_primary {
                findings.push(ValidationFinding::new(
                    "META-001",
                    Severity::Warning,
                    format!("document:summary:{name}"),
                    format!("Required document metadata field '{name}' is empty"),
                    Some(format!(
                        "Populate DocumentSummary.{name} before publication"
                    )),
                ));
            } else {
                findings.push(ValidationFinding::new(
                    "META-002",
                    Severity::Info,
                    format!("document:summary:{name}"),
                    format!("Recommended document metadata field '{name}' is missing"),
                    Some(format!(
                        "Set DocumentSummary.{name} to improve archival searchability"
                    )),
                ));
            }
        } else {
            present_fields.push(name.to_string());
            score = score.saturating_add(weight);

            let low = val.to_lowercase();
            let is_placeholder = (name == "title" && PLACEHOLDER_TITLES.contains(&low.as_str()))
                || (name == "author" && PLACEHOLDER_AUTHORS.contains(&low.as_str()));
            if is_placeholder {
                placeholder_fields.push(name.to_string());
                findings.push(ValidationFinding::new(
                    "META-003",
                    Severity::Warning,
                    format!("document:summary:{name}"),
                    format!("Metadata field '{name}' contains generic placeholder value {val:?}"),
                    Some(format!(
                        "Replace generic placeholder in DocumentSummary.{name} with real metadata"
                    )),
                ));
            }
        }
    }

    MetadataCompleteness {
        score_percent: score,
        present_fields,
        missing_fields,
        placeholder_fields,
    }
}

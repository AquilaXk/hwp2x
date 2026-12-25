//! Automated PDF/A-1b, PDF/A-3b & PDF/UA-1 Preflight Compliance Checker
//! (ISO 19005-1, ISO 19005-3, ISO 14289-1).
//!
//! Pure-Rust, 100% deterministic, WASM-safe compliance validator checking:
//! - PDF header version & mandatory 4-byte high-bit binary comment (`%` + >=4 bytes >= 0x80)
//! - `/Encrypt` prohibition in PDF/A-1b and PDF/A-3b (including password-locked PDFs)
//! - Trailer `/ID` presence
//! - Uncompressed XMP metadata packet (`pdfaid:part`, `pdfaid:conformance`, `pdfuaid:part`, `dc:title`)
//! - `/OutputIntents` (`/S /GTS_PDFA1` with valid `/DestOutputProfile` ICC stream)
//! - PDF/A-1b `/EmbeddedFiles` prohibition vs PDF/A-3b `/AF` + `/AFRelationship` + `/Subtype` checks
//! - Zero unembedded standard-14 (and non-Type3) font violations (`/FontDescriptor` -> `/FontFile*`)
//! - PDF/UA-1 `/StructTreeRoot`, `/MarkInfo << /Marked true >>`, `/Lang`,
//!   `/ViewerPreferences << /DisplayDocTitle true >>`, `/Tabs /S`, and `/Figure` `/Alt` text

use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::advanced::{collect_page_object_ids, find_subslice};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// Standard 14 PDF Type 1 font names that MUST be embedded for PDF/A compliance.
pub const STANDARD_14_FONTS: &[&str] = &[
    "Courier",
    "Courier-Bold",
    "Courier-Oblique",
    "Courier-BoldOblique",
    "Helvetica",
    "Helvetica-Bold",
    "Helvetica-Oblique",
    "Helvetica-BoldOblique",
    "Times-Roman",
    "Times-Bold",
    "Times-Italic",
    "Times-BoldItalic",
    "Symbol",
    "ZapfDingbats",
];

/// Target archival / accessibility standard profile for [`preflight_pdf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreflightProfile {
    /// ISO 19005-1 Level B (PDF/A-1b).
    PdfA1b,
    /// ISO 19005-3 Level B (PDF/A-3b with Associated Files).
    PdfA3b,
    /// ISO 14289-1 (PDF/UA-1 Universal Accessibility).
    PdfUA1,
    /// Dual PDF/A-1b + PDF/UA-1 compliance.
    PdfA1bAndUA1,
    /// Dual PDF/A-3b + PDF/UA-1 compliance.
    PdfA3bAndUA1,
}

impl PreflightProfile {
    /// Returns `Some(1)` for PDF/A-1b profiles, `Some(3)` for PDF/A-3b profiles, or `None`.
    pub const fn pdfa_part(self) -> Option<u8> {
        match self {
            Self::PdfA1b | Self::PdfA1bAndUA1 => Some(1),
            Self::PdfA3b | Self::PdfA3bAndUA1 => Some(3),
            Self::PdfUA1 => None,
        }
    }

    /// Returns `true` if PDF/UA-1 accessibility rules are enforced.
    pub const fn requires_pdfua(self) -> bool {
        matches!(self, Self::PdfUA1 | Self::PdfA1bAndUA1 | Self::PdfA3bAndUA1)
    }
}

/// Severity of an individual preflight finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreflightSeverity {
    /// Hard standard violation causing non-compliance.
    Error,
    /// Best-practice warning (does not fail strict compliance on its own).
    Warning,
    /// Informational diagnostic.
    Info,
}

/// Single diagnostic rule finding emitted by [`preflight_pdf`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightFinding {
    pub rule_id: String,
    pub clause: String,
    pub severity: PreflightSeverity,
    pub message: String,
    pub object_id: Option<u32>,
}

/// Structural metrics gathered during preflight inspection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightSummary {
    pub pdf_version: Option<String>,
    pub has_binary_header_comment: bool,
    pub is_encrypted: bool,
    pub has_trailer_id: bool,
    pub has_xmp_metadata: bool,
    pub xmp_uncompressed: bool,
    pub xmp_pdfa_part: Option<u8>,
    pub xmp_pdfa_conformance: Option<String>,
    pub xmp_pdfua_part: Option<u8>,
    pub has_output_intent_pdfa: bool,
    pub has_struct_tree_root: bool,
    pub has_mark_info_marked: bool,
    pub lang: Option<String>,
    pub display_doc_title: bool,
    pub page_count: usize,
    pub total_fonts: usize,
    pub unembedded_fonts: Vec<String>,
    pub embedded_file_count: usize,
    pub has_catalog_af: bool,
}

/// Complete compliance report returned by [`preflight_pdf`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub profile: PreflightProfile,
    /// `true` iff zero [`PreflightSeverity::Error`] findings were reported.
    pub compliant: bool,
    pub findings: Vec<PreflightFinding>,
    pub summary: PreflightSummary,
}

impl PreflightReport {
    pub fn errors(&self) -> Vec<&PreflightFinding> {
        self.findings
            .iter()
            .filter(|f| f.severity == PreflightSeverity::Error)
            .collect()
    }

    pub fn warnings(&self) -> Vec<&PreflightFinding> {
        self.findings
            .iter()
            .filter(|f| f.severity == PreflightSeverity::Warning)
            .collect()
    }

    pub fn error_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == PreflightSeverity::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == PreflightSeverity::Warning)
            .count()
    }

    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.findings.iter().any(|f| f.rule_id == rule_id)
    }
}

/// Returns `true` if `base_font` (ignoring optional 6-letter subset prefix `ABCDEF+`) is one of
/// the 14 standard PDF Type 1 fonts.
pub fn is_standard_14_font(base_font: &str) -> bool {
    let normalized = base_font
        .split_once('+')
        .map_or(base_font, |(_, rest)| rest);
    STANDARD_14_FONTS.contains(&normalized)
}

/// Run automated PDF/A-1b, PDF/A-3b, and/or PDF/UA-1 compliance preflight on `pdf_bytes`.
pub fn preflight_pdf(pdf_bytes: &[u8], profile: PreflightProfile) -> PreflightReport {
    let mut findings: Vec<PreflightFinding> = Vec::new();
    let mut summary = PreflightSummary::default();

    let push_err = |findings: &mut Vec<PreflightFinding>,
                    rule_id: &str,
                    clause: &str,
                    message: String,
                    object_id: Option<u32>| {
        findings.push(PreflightFinding {
            rule_id: rule_id.to_string(),
            clause: clause.to_string(),
            severity: PreflightSeverity::Error,
            message,
            object_id,
        });
    };
    let push_warn = |findings: &mut Vec<PreflightFinding>,
                     rule_id: &str,
                     clause: &str,
                     message: String,
                     object_id: Option<u32>| {
        findings.push(PreflightFinding {
            rule_id: rule_id.to_string(),
            clause: clause.to_string(),
            severity: PreflightSeverity::Warning,
            message,
            object_id,
        });
    };

    // 1. Header version & binary comment check (ISO 19005-1 §6.1.2 / ISO 19005-3 §6.1.2)
    summary.pdf_version = parse_pdf_header_version(pdf_bytes);
    summary.has_binary_header_comment = has_valid_binary_header_comment(pdf_bytes);

    if summary.pdf_version.is_none() {
        push_err(
            &mut findings,
            "PDF-HEADER-MISSING",
            "ISO 32000-1 §7.5.2",
            "Missing valid %PDF-X.Y header at start of file".to_string(),
            None,
        );
    }

    if let Some(pdfa_part) = profile.pdfa_part() {
        let clause = if pdfa_part == 1 {
            "ISO 19005-1 §6.1.2"
        } else {
            "ISO 19005-3 §6.1.2"
        };
        if !summary.has_binary_header_comment {
            push_err(
                &mut findings,
                "PDFA-HEADER-BINARY",
                clause,
                "Missing mandatory binary header comment (% followed by at least 4 bytes >= 0x80)"
                    .to_string(),
                None,
            );
        }
        if pdfa_part == 1
            && let Some(ver) = summary.pdf_version.as_deref()
            && ver != "1.4"
        {
            push_warn(
                &mut findings,
                "PDFA1-HEADER-VERSION",
                "ISO 19005-1 §6.1.2",
                format!("PDF/A-1b recommends %PDF-1.4 header, found %PDF-{ver}"),
                None,
            );
        }
    }

    // 2. Parse PDF structure (gracefully catching encrypted PDFs requiring a non-empty password)
    let doc = match PdfDocument::parse(pdf_bytes, &PdfResourceProfile::standard()) {
        Ok(d) => d,
        Err(err) => {
            let err_msg = err.to_string();
            let looks_encrypted = raw_trailer_has_encrypt(pdf_bytes)
                || err_msg.contains("Encrypt")
                || err_msg.contains("password")
                || err_msg.contains("encrypted");
            if looks_encrypted {
                summary.is_encrypted = true;
                if let Some(part) = profile.pdfa_part() {
                    let clause = if part == 1 {
                        "ISO 19005-1 §6.1.3"
                    } else {
                        "ISO 19005-3 §6.1.3"
                    };
                    push_err(
                        &mut findings,
                        "PDFA-ENCRYPT-FORBIDDEN",
                        clause,
                        "Encrypted PDF (/Encrypt dictionary present) is strictly prohibited in PDF/A"
                            .to_string(),
                        None,
                    );
                } else {
                    push_err(
                        &mut findings,
                        "PDF-ENCRYPTED-UNREADABLE",
                        "ISO 14289-1 §7.1",
                        format!("Cannot inspect password-protected PDF: {err_msg}"),
                        None,
                    );
                }
            } else {
                push_err(
                    &mut findings,
                    "PDF-PARSE-ERROR",
                    "ISO 32000-1 §7.5",
                    format!("Failed to parse PDF structure: {err_msg}"),
                    None,
                );
            }
            return finalize_report(profile, findings, summary);
        }
    };

    // 3. Encryption prohibition & trailer /ID check
    summary.is_encrypted = doc.is_encrypted();
    if summary.is_encrypted
        && let Some(part) = profile.pdfa_part()
    {
        let clause = if part == 1 {
            "ISO 19005-1 §6.1.3"
        } else {
            "ISO 19005-3 §6.1.3"
        };
        push_err(
            &mut findings,
            "PDFA-ENCRYPT-FORBIDDEN",
            clause,
            "Encrypted PDF (/Encrypt dictionary present) is strictly prohibited in PDF/A"
                .to_string(),
            None,
        );
    }

    summary.has_trailer_id = doc
        .trailer
        .get("ID")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .is_some_and(|arr| arr.len() >= 2);
    if let Some(part) = profile.pdfa_part()
        && !summary.has_trailer_id
    {
        let clause = if part == 1 {
            "ISO 19005-1 §6.1.3"
        } else {
            "ISO 19005-3 §6.1.3"
        };
        push_err(
            &mut findings,
            "PDFA-TRAILER-ID",
            clause,
            "Trailer missing required 2-element /ID array".to_string(),
            None,
        );
    }

    // 4. Resolve /Catalog
    let Some(root_ref) = doc.trailer.get("Root") else {
        push_err(
            &mut findings,
            "PDF-CATALOG-MISSING",
            "ISO 32000-1 §7.7.2",
            "Trailer missing /Root catalog reference".to_string(),
            None,
        );
        return finalize_report(profile, findings, summary);
    };
    let catalog_id = root_ref.as_ref().map(|(n, _)| n);
    let Some(catalog) = doc.resolve(root_ref).and_then(PdfObj::as_dict) else {
        push_err(
            &mut findings,
            "PDF-CATALOG-INVALID",
            "ISO 32000-1 §7.7.2",
            "/Root does not resolve to a /Catalog dictionary".to_string(),
            catalog_id,
        );
        return finalize_report(profile, findings, summary);
    };

    // 5. XMP Metadata inspection
    check_xmp_metadata(&doc, catalog, profile, &mut findings, &mut summary);

    // 6. /OutputIntents inspection (mandatory for PDF/A)
    check_output_intents(&doc, catalog, profile, &mut findings, &mut summary);

    // 7. Embedded files & /AF rules (forbidden in PDF/A-1b, validated in PDF/A-3b)
    check_embedded_files(&doc, catalog, profile, &mut findings, &mut summary);

    // 8. Font embedding & Standard-14 check
    check_fonts(&doc, profile, &mut findings, &mut summary);

    // 9. PDF/UA-1 Accessibility checks (/StructTreeRoot, /MarkInfo, /Lang, /DisplayDocTitle, /Tabs, /Figure /Alt)
    check_pdfua_accessibility(&doc, catalog, profile, &mut findings, &mut summary);

    finalize_report(profile, findings, summary)
}

fn finalize_report(
    profile: PreflightProfile,
    findings: Vec<PreflightFinding>,
    summary: PreflightSummary,
) -> PreflightReport {
    let compliant = !findings
        .iter()
        .any(|f| f.severity == PreflightSeverity::Error);
    PreflightReport {
        profile,
        compliant,
        findings,
        summary,
    }
}

fn check_xmp_metadata(
    doc: &PdfDocument,
    catalog: &BTreeMap<String, PdfObj>,
    profile: PreflightProfile,
    findings: &mut Vec<PreflightFinding>,
    summary: &mut PreflightSummary,
) {
    let meta_ref = catalog.get("Metadata");
    let meta_obj_id = meta_ref.and_then(PdfObj::as_ref).map(|(n, _)| n);
    let meta_obj = meta_ref.and_then(|v| doc.resolve(v));

    let Some(meta_stream @ PdfObj::Stream { dict, data }) = meta_obj else {
        if profile.pdfa_part().is_some() {
            findings.push(PreflightFinding {
                rule_id: "PDFA-XMP-MISSING".to_string(),
                clause: "ISO 19005-1 §6.7.2".to_string(),
                severity: PreflightSeverity::Error,
                message: "Catalog missing /Metadata XMP stream".to_string(),
                object_id: None,
            });
        }
        if profile.requires_pdfua() {
            findings.push(PreflightFinding {
                rule_id: "PDFUA-XMP-MISSING".to_string(),
                clause: "ISO 14289-1 §7.1".to_string(),
                severity: PreflightSeverity::Error,
                message: "Catalog missing /Metadata XMP stream required for PDF/UA-1".to_string(),
                object_id: None,
            });
        }
        return;
    };

    let is_xml_meta = dict.get("Type").and_then(PdfObj::as_name) == Some("Metadata")
        && dict.get("Subtype").and_then(PdfObj::as_name) == Some("XML");
    summary.has_xmp_metadata = is_xml_meta;
    if !is_xml_meta {
        findings.push(PreflightFinding {
            rule_id: "PDFA-XMP-TYPE".to_string(),
            clause: "ISO 19005-1 §6.7.2".to_string(),
            severity: PreflightSeverity::Error,
            message: "/Metadata stream must declare /Type /Metadata and /Subtype /XML".to_string(),
            object_id: meta_obj_id,
        });
    }

    let has_filter = dict.contains_key("Filter") || dict.contains_key("F");
    summary.xmp_uncompressed = !has_filter;
    if has_filter && profile.pdfa_part().is_some() {
        findings.push(PreflightFinding {
            rule_id: "PDFA-XMP-COMPRESSED".to_string(),
            clause: "ISO 19005-1 §6.7.2".to_string(),
            severity: PreflightSeverity::Error,
            message: "XMP /Metadata stream must not be filtered/compressed in PDF/A".to_string(),
            object_id: meta_obj_id,
        });
    }

    let xmp_bytes = if has_filter {
        doc.decode_stream_obj(meta_stream)
            .unwrap_or_else(|_| data.clone())
    } else {
        data.clone()
    };
    let xmp_text = String::from_utf8_lossy(&xmp_bytes);

    if !xmp_text.contains("<?xpacket") && profile.pdfa_part().is_some() {
        findings.push(PreflightFinding {
            rule_id: "PDFA-XMP-PACKET".to_string(),
            clause: "ISO 19005-1 §6.7.2".to_string(),
            severity: PreflightSeverity::Error,
            message: "XMP metadata stream missing <?xpacket?> wrapper".to_string(),
            object_id: meta_obj_id,
        });
    }

    summary.xmp_pdfa_part =
        extract_xmp_value(&xmp_text, "pdfaid:part").and_then(|v| v.trim().parse::<u8>().ok());
    summary.xmp_pdfa_conformance =
        extract_xmp_value(&xmp_text, "pdfaid:conformance").map(|v| v.trim().to_string());
    summary.xmp_pdfua_part =
        extract_xmp_value(&xmp_text, "pdfuaid:part").and_then(|v| v.trim().parse::<u8>().ok());

    if let Some(expected_part) = profile.pdfa_part() {
        let clause = if expected_part == 1 {
            "ISO 19005-1 §6.7.11"
        } else {
            "ISO 19005-3 §6.6.4"
        };
        if summary.xmp_pdfa_part != Some(expected_part) {
            findings.push(PreflightFinding {
                rule_id: "PDFA-XMP-PART".to_string(),
                clause: clause.to_string(),
                severity: PreflightSeverity::Error,
                message: format!(
                    "XMP pdfaid:part expected {expected_part}, found {:?}",
                    summary.xmp_pdfa_part
                ),
                object_id: meta_obj_id,
            });
        }
        let valid_conf = matches!(
            (expected_part, summary.xmp_pdfa_conformance.as_deref()),
            (1, Some("A" | "B")) | (3, Some("A" | "B" | "U"))
        );
        if !valid_conf {
            findings.push(PreflightFinding {
                rule_id: "PDFA-XMP-CONFORMANCE".to_string(),
                clause: clause.to_string(),
                severity: PreflightSeverity::Error,
                message: format!(
                    "XMP pdfaid:conformance invalid or missing for PDF/A-{expected_part}: {:?}",
                    summary.xmp_pdfa_conformance
                ),
                object_id: meta_obj_id,
            });
        }
    }

    if profile.requires_pdfua() {
        if summary.xmp_pdfua_part != Some(1) {
            findings.push(PreflightFinding {
                rule_id: "PDFUA-XMP-PART".to_string(),
                clause: "ISO 14289-1 §7.1".to_string(),
                severity: PreflightSeverity::Error,
                message: format!(
                    "XMP pdfuaid:part expected 1, found {:?}",
                    summary.xmp_pdfua_part
                ),
                object_id: meta_obj_id,
            });
        }
        if !xmp_text.contains("dc:title") {
            findings.push(PreflightFinding {
                rule_id: "PDFUA-XMP-TITLE".to_string(),
                clause: "ISO 14289-1 §7.1".to_string(),
                severity: PreflightSeverity::Error,
                message: "XMP metadata missing dc:title entry required for PDF/UA-1".to_string(),
                object_id: meta_obj_id,
            });
        }
    }
}

fn check_output_intents(
    doc: &PdfDocument,
    catalog: &BTreeMap<String, PdfObj>,
    profile: PreflightProfile,
    findings: &mut Vec<PreflightFinding>,
    summary: &mut PreflightSummary,
) {
    let mut found_valid_pdfa_intent = false;
    if let Some(intents) = catalog
        .get("OutputIntents")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for item in intents {
            if let Some(d) = doc.resolve(item).and_then(PdfObj::as_dict)
                && d.get("S").and_then(PdfObj::as_name) == Some("GTS_PDFA1")
                && let Some(PdfObj::Stream { data, .. }) =
                    d.get("DestOutputProfile").and_then(|p| doc.resolve(p))
                && !data.is_empty()
            {
                found_valid_pdfa_intent = true;
                break;
            }
        }
    }
    summary.has_output_intent_pdfa = found_valid_pdfa_intent;

    if let Some(part) = profile.pdfa_part()
        && !found_valid_pdfa_intent
    {
        let clause = if part == 1 {
            "ISO 19005-1 §6.2.2"
        } else {
            "ISO 19005-3 §6.2.2"
        };
        findings.push(PreflightFinding {
            rule_id: "PDFA-OUTPUT-INTENT".to_string(),
            clause: clause.to_string(),
            severity: PreflightSeverity::Error,
            message: "Catalog missing /OutputIntents with /S /GTS_PDFA1 and embedded ICC /DestOutputProfile".to_string(),
            object_id: None,
        });
    }
}

fn check_embedded_files(
    doc: &PdfDocument,
    catalog: &BTreeMap<String, PdfObj>,
    profile: PreflightProfile,
    findings: &mut Vec<PreflightFinding>,
    summary: &mut PreflightSummary,
) {
    let af_entries: Vec<&PdfObj> = catalog
        .get("AF")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    summary.has_catalog_af = !af_entries.is_empty();

    let mut ef_entries: Vec<PdfObj> = Vec::new();
    if let Some(ef_root) = catalog
        .get("Names")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
        .and_then(|names| names.get("EmbeddedFiles"))
    {
        let mut visited = HashSet::new();
        collect_ef_tree(doc, ef_root, &mut visited, &mut ef_entries);
    }

    let mut unique_ids = HashSet::new();
    let mut all_filespecs: Vec<(Option<u32>, PdfObj)> = Vec::new();
    for item in af_entries
        .into_iter()
        .cloned()
        .chain(ef_entries.iter().cloned())
    {
        if let Some((id, _)) = item.as_ref() {
            if unique_ids.insert(id) {
                all_filespecs.push((Some(id), item));
            }
        } else {
            all_filespecs.push((None, item));
        }
    }
    summary.embedded_file_count = all_filespecs.len();

    match profile.pdfa_part() {
        Some(1) => {
            if !all_filespecs.is_empty() {
                findings.push(PreflightFinding {
                    rule_id: "PDFA1-EMBEDDED-FILES-FORBIDDEN".to_string(),
                    clause: "ISO 19005-1 §6.1.11".to_string(),
                    severity: PreflightSeverity::Error,
                    message: format!(
                        "PDF/A-1b prohibits embedded files (/EmbeddedFiles or /AF); found {}",
                        all_filespecs.len()
                    ),
                    object_id: None,
                });
            }
        }
        Some(3) => {
            if !ef_entries.is_empty() && !summary.has_catalog_af {
                findings.push(PreflightFinding {
                    rule_id: "PDFA3-AF-MISSING".to_string(),
                    clause: "ISO 19005-3 §6.8".to_string(),
                    severity: PreflightSeverity::Error,
                    message: "PDF/A-3b embedded files in /Names /EmbeddedFiles must also be associated via /AF".to_string(),
                    object_id: None,
                });
            }
            for (fs_id, fs_ref) in &all_filespecs {
                let Some(fs_dict) = doc.resolve(fs_ref).and_then(PdfObj::as_dict) else {
                    continue;
                };
                if fs_dict
                    .get("AFRelationship")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .is_none()
                {
                    findings.push(PreflightFinding {
                        rule_id: "PDFA3-AF-RELATIONSHIP".to_string(),
                        clause: "ISO 19005-3 §6.8".to_string(),
                        severity: PreflightSeverity::Error,
                        message: "PDF/A-3b /Filespec missing required /AFRelationship entry"
                            .to_string(),
                        object_id: *fs_id,
                    });
                }
                let ef_stream_dict = fs_dict
                    .get("EF")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_dict)
                    .and_then(|ef| ef.get("F").or_else(|| ef.get("UF")))
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_dict);
                if ef_stream_dict
                    .and_then(|d| d.get("Subtype"))
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)
                    .is_none()
                {
                    findings.push(PreflightFinding {
                        rule_id: "PDFA3-EF-SUBTYPE".to_string(),
                        clause: "ISO 19005-3 §6.8".to_string(),
                        severity: PreflightSeverity::Error,
                        message: "PDF/A-3b /EmbeddedFile stream missing required MIME /Subtype"
                            .to_string(),
                        object_id: *fs_id,
                    });
                }
            }
        }
        _ => {}
    }
}

fn check_fonts(
    doc: &PdfDocument,
    profile: PreflightProfile,
    findings: &mut Vec<PreflightFinding>,
    summary: &mut PreflightSummary,
) {
    let enforce_embedding = profile.pdfa_part().is_some() || profile.requires_pdfua();
    let mut checked_ids: HashSet<u32> = HashSet::new();

    for (&obj_id, obj) in &doc.objects {
        let Some(dict) = obj.as_dict() else {
            continue;
        };
        if dict.get("Type").and_then(PdfObj::as_name) != Some("Font") {
            continue;
        }
        if !checked_ids.insert(obj_id) {
            continue;
        }
        inspect_font_dict(
            doc,
            dict,
            Some(obj_id),
            enforce_embedding,
            &mut checked_ids,
            findings,
            summary,
        );
    }
}

fn inspect_font_dict(
    doc: &PdfDocument,
    dict: &BTreeMap<String, PdfObj>,
    obj_id: Option<u32>,
    enforce_embedding: bool,
    checked_ids: &mut HashSet<u32>,
    findings: &mut Vec<PreflightFinding>,
    summary: &mut PreflightSummary,
) {
    let subtype = dict.get("Subtype").and_then(PdfObj::as_name).unwrap_or("");
    let base_font = dict
        .get("BaseFont")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_name)
        .unwrap_or("UnknownFont")
        .to_string();

    if subtype == "Type3" {
        summary.total_fonts += 1;
        return;
    }

    if subtype == "Type0" {
        // Inspect descendant CIDFonts
        if let Some(descendants) = dict
            .get("DescendantFonts")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_array)
        {
            for desc in descendants {
                let desc_id = desc.as_ref().map(|(n, _)| n);
                if let Some(id) = desc_id
                    && !checked_ids.insert(id)
                {
                    continue;
                }
                if let Some(desc_dict) = doc.resolve(desc).and_then(PdfObj::as_dict) {
                    inspect_font_dict(
                        doc,
                        desc_dict,
                        desc_id,
                        enforce_embedding,
                        checked_ids,
                        findings,
                        summary,
                    );
                }
            }
        }
        return;
    }

    summary.total_fonts += 1;

    let embedded = dict
        .get("FontDescriptor")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
        .is_some_and(|fd| {
            ["FontFile", "FontFile2", "FontFile3"].iter().any(|key| {
                matches!(
                    fd.get(*key).and_then(|v| doc.resolve(v)),
                    Some(PdfObj::Stream { data, .. }) if !data.is_empty()
                )
            })
        });

    if !embedded {
        summary.unembedded_fonts.push(base_font.clone());
        if enforce_embedding {
            if is_standard_14_font(&base_font) {
                findings.push(PreflightFinding {
                    rule_id: "PDFA-STD14-UNEMBEDDED".to_string(),
                    clause: "ISO 19005-1 §6.3.5".to_string(),
                    severity: PreflightSeverity::Error,
                    message: format!(
                        "Unembedded Standard-14 font '/{base_font}' is forbidden in PDF/A & PDF/UA"
                    ),
                    object_id: obj_id,
                });
            } else {
                findings.push(PreflightFinding {
                    rule_id: "PDFA-FONT-UNEMBEDDED".to_string(),
                    clause: "ISO 19005-1 §6.3.5".to_string(),
                    severity: PreflightSeverity::Error,
                    message: format!(
                        "Font '/{base_font}' ({subtype}) is missing embedded /FontDescriptor stream"
                    ),
                    object_id: obj_id,
                });
            }
        }
    }
}

fn check_pdfua_accessibility(
    doc: &PdfDocument,
    catalog: &BTreeMap<String, PdfObj>,
    profile: PreflightProfile,
    findings: &mut Vec<PreflightFinding>,
    summary: &mut PreflightSummary,
) {
    // /StructTreeRoot
    let struct_root_dict = catalog
        .get("StructTreeRoot")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict);
    summary.has_struct_tree_root = struct_root_dict.is_some_and(|d| {
        d.get("Type").and_then(PdfObj::as_name) == Some("StructTreeRoot") && d.contains_key("K")
    });

    // /MarkInfo << /Marked true >>
    summary.has_mark_info_marked = catalog
        .get("MarkInfo")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
        .and_then(|m| m.get("Marked"))
        .and_then(|v| doc.resolve(v))
        == Some(&PdfObj::Bool(true));

    // /Lang
    summary.lang = catalog
        .get("Lang")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_bytes)
        .map(decode_pdf_text_string)
        .filter(|s| !s.trim().is_empty());

    // /ViewerPreferences << /DisplayDocTitle true >>
    summary.display_doc_title = catalog
        .get("ViewerPreferences")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_dict)
        .and_then(|vp| vp.get("DisplayDocTitle"))
        .and_then(|v| doc.resolve(v))
        == Some(&PdfObj::Bool(true));

    let page_ids = collect_page_object_ids(doc);
    summary.page_count = page_ids.len();

    if !profile.requires_pdfua() {
        return;
    }

    if !summary.has_struct_tree_root {
        findings.push(PreflightFinding {
            rule_id: "PDFUA-STRUCT-TREE".to_string(),
            clause: "ISO 14289-1 §7.1".to_string(),
            severity: PreflightSeverity::Error,
            message: "Catalog missing valid /StructTreeRoot logical structure tree".to_string(),
            object_id: None,
        });
    }
    if !summary.has_mark_info_marked {
        findings.push(PreflightFinding {
            rule_id: "PDFUA-MARK-INFO".to_string(),
            clause: "ISO 14289-1 §7.1".to_string(),
            severity: PreflightSeverity::Error,
            message: "Catalog missing /MarkInfo << /Marked true >>".to_string(),
            object_id: None,
        });
    }
    if summary.lang.is_none() {
        findings.push(PreflightFinding {
            rule_id: "PDFUA-LANG".to_string(),
            clause: "ISO 14289-1 §7.2".to_string(),
            severity: PreflightSeverity::Error,
            message: "Catalog missing non-empty /Lang natural language specification".to_string(),
            object_id: None,
        });
    }
    if !summary.display_doc_title {
        findings.push(PreflightFinding {
            rule_id: "PDFUA-DISPLAY-DOC-TITLE".to_string(),
            clause: "ISO 14289-1 §7.1".to_string(),
            severity: PreflightSeverity::Error,
            message: "Catalog missing /ViewerPreferences << /DisplayDocTitle true >>".to_string(),
            object_id: None,
        });
    }

    // Verify /Tabs /S on pages (advisory warning if missing)
    for page_id in page_ids {
        if let Some(p_dict) = doc.objects.get(&page_id).and_then(PdfObj::as_dict)
            && p_dict.get("Tabs").and_then(PdfObj::as_name) != Some("S")
        {
            findings.push(PreflightFinding {
                rule_id: "PDFUA-TABS-S".to_string(),
                clause: "ISO 14289-1 §7.18.3".to_string(),
                severity: PreflightSeverity::Warning,
                message: format!("Page object {page_id} missing /Tabs /S structure tab order"),
                object_id: Some(page_id),
            });
        }
    }

    // Verify every /StructElem with /S /Figure carries /Alt or /ActualText
    for (&obj_id, obj) in &doc.objects {
        let Some(d) = obj.as_dict() else {
            continue;
        };
        if d.get("Type").and_then(PdfObj::as_name) == Some("StructElem")
            && d.get("S").and_then(PdfObj::as_name) == Some("Figure")
        {
            let has_alt = d
                .get("Alt")
                .or_else(|| d.get("ActualText"))
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_alt {
                findings.push(PreflightFinding {
                    rule_id: "PDFUA-FIGURE-ALT".to_string(),
                    clause: "ISO 14289-1 §7.3".to_string(),
                    severity: PreflightSeverity::Error,
                    message: format!(
                        "Figure structure element {obj_id} missing required /Alt description"
                    ),
                    object_id: Some(obj_id),
                });
            }
        }
    }
}

fn parse_pdf_header_version(bytes: &[u8]) -> Option<String> {
    let head = &bytes[..bytes.len().min(64)];
    let pos = find_subslice(head, b"%PDF-")?;
    let rest = &head[pos + 5..];
    let end = rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n' || b == b' ')
        .unwrap_or(rest.len());
    let ver = std::str::from_utf8(&rest[..end]).ok()?.trim();
    if ver.len() >= 3 && ver.as_bytes()[0].is_ascii_digit() && ver.as_bytes()[1] == b'.' {
        Some(ver.to_string())
    } else {
        None
    }
}

fn has_valid_binary_header_comment(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(128)];
    let Some(nl_pos) = head.iter().position(|&b| b == b'\n' || b == b'\r') else {
        return false;
    };
    let mut i = nl_pos;
    while i < head.len() && (head[i] == b'\r' || head[i] == b'\n') {
        i += 1;
    }
    if head.get(i) != Some(&b'%') {
        return false;
    }
    let line_rest = &head[i + 1..];
    let line_end = line_rest
        .iter()
        .position(|&b| b == b'\r' || b == b'\n')
        .unwrap_or(line_rest.len());
    let high_bit_count = line_rest[..line_end].iter().filter(|&&b| b >= 0x80).count();
    high_bit_count >= 4
}

fn raw_trailer_has_encrypt(bytes: &[u8]) -> bool {
    let tail_start = bytes.len().saturating_sub(4096);
    find_subslice(&bytes[tail_start..], b"/Encrypt").is_some()
        || find_subslice(bytes, b"/Filter /Standard").is_some()
}

fn extract_xmp_value(xml: &str, tag: &str) -> Option<String> {
    // 1. Element syntax: `<pdfaid:part>3</pdfaid:part>`
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    if let Some(start) = xml.find(&open) {
        let rest = &xml[start + open.len()..];
        if let Some(end) = rest.find(&close) {
            return Some(rest[..end].to_string());
        }
    }
    // 2. Attribute syntax: `pdfaid:part="3"` or `pdfaid:part='3'`
    for quote in ['"', '\''] {
        let attr = format!("{tag}={quote}");
        if let Some(start) = xml.find(&attr) {
            let rest = &xml[start + attr.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn collect_ef_tree(
    doc: &PdfDocument,
    node_ref: &PdfObj,
    visited: &mut HashSet<u32>,
    out: &mut Vec<PdfObj>,
) {
    if let Some((id, _)) = node_ref.as_ref()
        && !visited.insert(id)
    {
        return;
    }
    let Some(dict) = doc.resolve(node_ref).and_then(PdfObj::as_dict) else {
        return;
    };
    if let Some(names) = dict
        .get("Names")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for pair in names.as_chunks::<2>().0 {
            out.push(pair[1].clone());
        }
    }
    if let Some(kids) = dict
        .get("Kids")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_array)
    {
        for kid in kids {
            collect_ef_tree(doc, kid, visited, out);
        }
    }
}

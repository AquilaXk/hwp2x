//! Automated Document Auto-Fixer, Korean Official Public-Document Ruleset,
//! Font License & Redistribution Auditor, and Link/Asset/Metadata Compliance Suite (Wave 16).
//!
//! Modularized cleanly into:
//! - [`auto_fix`]: One-click [`auto_fix_document`] repairing dangling references, page geometry,
//!   table spans/overlaps/headers, dangerous hyperlink URIs, hidden/micro text, skipped headings,
//!   and style compaction via [`crate::model::cascade::compact_doc_info`].
//! - [`korean_gov_rules`]: Korean government *행정업무의 운영 및 혁신에 관한 규정* compliance
//!   engine (A4 + 위30/아래15/왼20/오른15 margins, 8-level `1.→가.→1)→가)→(1)→(가)→①→㉮`
//!   hierarchy validator, `2026. 12. 21.` date notation, `끝.` end-mark, agency/title consistency).
//! - [`font_license`]: 95+ Korean/CJK/Latin font license & redistribution classifier with
//!   PANOSE-10 metric-compatible open-font replacement recommendations via
//!   [`crate::renderer::font_pro::panose_match`].
//! - [`link_audit`]: Hyperlink safety, internal `#bookmark` resolution, ambiguous anchor detection,
//!   domain risk classification, pure-Rust PNG/JPEG/BMP/GIF/WebP DPI & bloat audit, and metadata scoring.
//!
//! 100% pure-Rust and WASM-safe.

pub mod auto_fix;
pub mod font_license;
pub mod korean_gov_rules;
pub mod link_audit;

#[cfg(test)]
mod tests;

pub use auto_fix::{AppliedFix, AutoFixOptions, AutoFixReport, FixCategory, auto_fix_document};
pub use font_license::{
    FONT_LICENSE_CATALOG, FontAuditRecord, FontLicenseAuditReport, FontLicenseClassification,
    FontLicenseEntry, FontLicenseKind, FontLicenseTier, OpenFontRecommendation,
    audit_document_font_licenses, classify_font_license, recommend_open_replacement,
};
pub use korean_gov_rules::{
    DateAuditEntry, DateFormatIssue, EndMarkStatus, KoreanGovConfig, KoreanGovReport,
    KoreanItemLevel, OFFICIAL_MARGIN_BOTTOM_MM, OFFICIAL_MARGIN_LEFT_MM, OFFICIAL_MARGIN_RIGHT_MM,
    OFFICIAL_MARGIN_TOP_MM, ParsedItemMarker, audit_korean_dates_in_text,
    is_valid_official_korean_date, parse_korean_item_marker, run_korean_gov_rules,
    validate_korean_gov_rules,
};
pub use link_audit::{
    ExternalDomainClass, HyperlinkAuditEntry, ImageAssetAuditEntry, ImageFormatKind,
    LinkAssetAuditReport, LinkAuditConfig, MetadataCompleteness, UriSchemeClass,
    audit_links_and_assets, classify_external_domain, classify_uri_scheme, probe_image_dimensions,
};

use crate::model::Document;
use serde::{Deserialize, Serialize};

/// Combined Wave 16 Pro audit report uniting Korean Official Rules, Font Licensing,
/// and Hyperlink / Asset / Metadata compliance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProAuditSummary {
    pub korean_gov: KoreanGovReport,
    pub font_licenses: FontLicenseAuditReport,
    pub links_and_assets: LinkAssetAuditReport,
}

/// Runs all three Wave 16 Pro auditors with default configurations.
pub fn run_pro_audit(doc: &Document) -> ProAuditSummary {
    ProAuditSummary {
        korean_gov: validate_korean_gov_rules(doc, &KoreanGovConfig::default()),
        font_licenses: audit_document_font_licenses(doc),
        links_and_assets: audit_links_and_assets(doc, &LinkAuditConfig::default()),
    }
}

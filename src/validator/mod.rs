//! Modular Document Validation & Accessibility Engine (`validator`).
//!
//! Composes three rule suites behind [`ValidationProfile`]:
//! - [`structural`]: Structural integrity (`STR-xxx`, `FONT-001`, `CHAR-001/002`, `PARA-001/002`, `FIELD-001`, `FORMAT-001`).
//! - [`gov`]: Korean public-official document compliance (`GOV-xxx`).
//! - [`a11y`]: WCAG 2.1 AA / KWCAG 2.2 accessibility auditing (`A11Y-xxx`) with exact
//!   relative-luminance contrast calculation.

pub mod a11y;
pub mod gov;
pub mod pro;
pub mod structural;

#[cfg(test)]
mod tests;

use crate::model::{Document, DocumentLossless};
use serde::{Deserialize, Serialize};

pub use a11y::{
    contrast_ratio, is_wcag_aa_large_text, relative_luminance, srgb_channel_to_linear,
    wcag_aa_min_contrast,
};

/// Finding severity emitted by [`validate_document`] and [`validate_document_lossless`].
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationFinding {
    pub rule_id: String,
    pub severity: Severity,
    pub location: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

/// Backward-compatible alias for [`ValidationFinding`].
pub type ValidationIssue = ValidationFinding;

impl ValidationFinding {
    pub fn new(
        rule_id: impl Into<String>,
        severity: Severity,
        location: impl Into<String>,
        message: impl Into<String>,
        suggestion: impl Into<Option<String>>,
    ) -> Self {
        Self {
            rule_id: rule_id.into(),
            severity,
            location: location.into(),
            message: message.into(),
            suggestion: suggestion.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub profile: String,
    pub valid: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub findings: Vec<ValidationFinding>,
}

impl ValidationReport {
    pub(crate) fn from_findings(profile: String, findings: Vec<ValidationFinding>) -> Self {
        let error_count = findings
            .iter()
            .filter(|f| f.severity == Severity::Error)
            .count();
        let warning_count = findings
            .iter()
            .filter(|f| f.severity == Severity::Warning)
            .count();
        let info_count = findings
            .iter()
            .filter(|f| f.severity == Severity::Info)
            .count();

        Self {
            profile,
            valid: error_count == 0,
            error_count,
            warning_count,
            info_count,
            findings,
        }
    }

    pub fn has_rule(&self, rule_id: &str) -> bool {
        self.findings.iter().any(|f| f.rule_id == rule_id)
    }

    pub fn findings_by_rule(&self, rule_id: &str) -> Vec<&ValidationFinding> {
        self.findings
            .iter()
            .filter(|f| f.rule_id == rule_id)
            .collect()
    }
}

fn default_true() -> bool {
    true
}

/// Configurable DVC / GOV / WCAG validation rule profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationProfile {
    pub name: String,
    pub allowed_fonts: Option<Vec<String>>,
    pub min_font_pt: Option<f64>,
    pub max_font_pt: Option<f64>,
    pub min_line_spacing_pct: Option<i32>,
    pub max_line_spacing_pct: Option<i32>,
    pub disallow_unfilled_fields: bool,
    pub check_table_integrity: bool,
    pub check_bin_data_refs: bool,
    #[serde(default = "default_true")]
    pub check_dangling_refs: bool,
    #[serde(default = "default_true")]
    pub check_page_geometry: bool,
    #[serde(default = "default_true")]
    pub check_hyperlinks_and_equations: bool,
    #[serde(default)]
    pub check_gov_rules: bool,
    #[serde(default)]
    pub check_accessibility: bool,
}

impl Default for ValidationProfile {
    fn default() -> Self {
        Self::default_structural()
    }
}

impl ValidationProfile {
    pub fn default_structural() -> Self {
        Self {
            name: "default".to_string(),
            allowed_fonts: None,
            min_font_pt: Some(4.0),
            max_font_pt: Some(144.0),
            min_line_spacing_pct: Some(80),
            max_line_spacing_pct: Some(500),
            disallow_unfilled_fields: false,
            check_table_integrity: true,
            check_bin_data_refs: true,
            check_dangling_refs: true,
            check_page_geometry: true,
            check_hyperlinks_and_equations: true,
            check_gov_rules: false,
            check_accessibility: false,
        }
    }

    /// Korean public-document formatting & compliance profile (공공기관 공문서 표준 검증).
    pub fn public_official() -> Self {
        Self {
            name: "public-official".to_string(),
            allowed_fonts: Some(
                gov::APPROVED_GOV_FONTS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            ),
            min_font_pt: Some(8.0),
            max_font_pt: Some(36.0),
            min_line_spacing_pct: Some(120),
            max_line_spacing_pct: Some(250),
            disallow_unfilled_fields: true,
            check_table_integrity: true,
            check_bin_data_refs: true,
            check_dangling_refs: true,
            check_page_geometry: true,
            check_hyperlinks_and_equations: true,
            check_gov_rules: true,
            check_accessibility: false,
        }
    }

    /// WCAG 2.1 AA / KWCAG 2.2 accessibility auditing profile.
    pub fn accessibility() -> Self {
        Self {
            name: "accessibility".to_string(),
            allowed_fonts: None,
            min_font_pt: Some(6.0),
            max_font_pt: Some(144.0),
            min_line_spacing_pct: Some(100),
            max_line_spacing_pct: Some(500),
            disallow_unfilled_fields: false,
            check_table_integrity: true,
            check_bin_data_refs: true,
            check_dangling_refs: true,
            check_page_geometry: true,
            check_hyperlinks_and_equations: true,
            check_gov_rules: false,
            check_accessibility: true,
        }
    }

    /// Runs all three suites: Structural + Public-Official + Accessibility.
    pub fn comprehensive() -> Self {
        let mut p = Self::public_official();
        p.name = "comprehensive".to_string();
        p.check_accessibility = true;
        p
    }

    /// Enables or disables Korean public-official document compliance rules.
    pub fn with_gov_rules(mut self, enabled: bool) -> Self {
        self.check_gov_rules = enabled;
        self
    }

    /// Enables or disables WCAG 2.1 AA / KWCAG 2.2 accessibility auditing rules.
    pub fn with_accessibility(mut self, enabled: bool) -> Self {
        self.check_accessibility = enabled;
        self
    }

    /// Sets whether unfilled template/ClickHere fields are flagged as findings.
    pub fn with_disallow_unfilled_fields(mut self, disallow: bool) -> Self {
        self.disallow_unfilled_fields = disallow;
        self
    }
}

/// Validates a canonical [`Document`] IR against `profile`.
pub fn validate_document(doc: &Document, profile: &ValidationProfile) -> ValidationReport {
    let mut findings = Vec::new();

    structural::run_structural_rules(doc, profile, &mut findings);

    if profile.check_gov_rules {
        gov::run_gov_rules(doc, profile, &mut findings);
    }

    if profile.check_accessibility {
        a11y::run_a11y_rules(doc, profile, &mut findings);
    }

    ValidationReport::from_findings(profile.name.clone(), findings)
}

/// Validates a lossless [`DocumentLossless`] envelope against `profile`, additionally auditing
/// `FileHeader` encryption/distribution flags, track-change tables, hidden comments/memos,
/// external `RichBinDataItem` links, and style language IDs.
pub fn validate_document_lossless(
    lossless: &DocumentLossless,
    profile: &ValidationProfile,
) -> ValidationReport {
    let mut findings = Vec::new();

    structural::run_structural_rules(&lossless.document, profile, &mut findings);

    if profile.check_gov_rules {
        gov::run_gov_rules(&lossless.document, profile, &mut findings);
        gov::run_gov_lossless_rules(lossless, &mut findings);
    }

    if profile.check_accessibility {
        a11y::run_a11y_rules(&lossless.document, profile, &mut findings);
        a11y::run_a11y_lossless_rules(lossless, &mut findings);
    }

    ValidationReport::from_findings(profile.name.clone(), findings)
}

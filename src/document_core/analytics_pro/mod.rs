//! Wave 21 Document Readability, Korean Stylometry, Extractive Summary,
//! Reference-Integrity Graph & Enterprise Compliance Auditor (`analytics_pro`).
//!
//! Modular architecture:
//! - [`readability_ko`]: Bilingual Korean & English readability, 200-char manuscript paper
//!   (`원고지 매수`), sentence length distribution, Sino-Korean/Hanja/loanword/passive/nominalization
//!   stylometry, Flesch-Kincaid / Coleman-Liau / ARI / Gunning Fog / SMOG, reading & speaking time,
//!   and TTR / MATTR / bidirectional MTLD vocabulary richness.
//! - [`extractive_summary`]: Deterministic pure-Rust TextRank / LexRank extractive summarizer
//!   (TF-IDF cosine + symmetric BM25 graph, power-iteration PageRank, heading/position lead bias,
//!   MMR redundancy penalty) and bilingual keyword/keyphrase extractor.
//! - [`ref_integrity_graph`]: Directed document dependency & reference graph analyzer detecting
//!   broken internal bookmarks, orphaned footnotes, unreferenced tables/figures, numbering gaps,
//!   circular cross-references (Tarjan SCC), and missing/unused `BinData` assets, with DOT & Mermaid export.
//! - [`compliance_policy`]: Composable declarative enterprise & Korean public-sector (`공문서`)
//!   compliance policy engine with weighted `0..100` scoring and **SARIF 2.1.0** JSON audit export.

pub mod compliance_policy;
pub mod extractive_summary;
pub mod readability_ko;
pub mod ref_integrity_graph;

#[cfg(test)]
mod tests;

pub use compliance_policy::{
    ComplianceAuditContext, ComplianceCategory, CompliancePolicy, ComplianceReport,
    ComplianceSeverity, MetadataField, PolicyRuleKind, PolicyRuleSpec, PolicyViolation,
    RuleEvaluationResult, SARIF_SCHEMA_URI, SARIF_VERSION, detect_korean_gongmunseo_level,
    evaluate_compliance,
};
pub use extractive_summary::{
    ExtractedKeyphrase, ExtractedKeyword, ExtractiveSummaryReport, PageRankResult, RankedSentence,
    SentenceNode, SimilarityMetric, SummaryConfig, SummaryGraphStats, run_power_iteration_pagerank,
    summarize_document, summarize_text, tokenize_content_terms,
};
pub use readability_ko::{
    CharacterInventory, EnglishReadability, HonorificRegister, KoreanReadingLevel,
    KoreanStylometry, LanguageProfile, ManuscriptMetrics, ReadabilityConfig, ReadabilityReport,
    ReadingTimeEstimate, ScriptKind, SentenceDiagnostic, SentenceLengthStats, StylometryHit,
    VocabularyRichness, analyze_document_readability, analyze_text_readability, classify_script,
    compute_manuscript_cells_200, compute_mtld, count_english_syllables, decompose_hangul_syllable,
    split_sentences_bilingual,
};
pub use ref_integrity_graph::{
    EdgeKind, GraphEdge, GraphNode, IntegrityIssue, IntegrityIssueKind, IntegritySeverity,
    NodeKind, RefIntegrityConfig, RefIntegrityReport, SequenceAudit, analyze_reference_integrity,
    detect_reference_cycles,
};

use crate::document_core::security;
use crate::model::{Document, DocumentFormat, DocumentLossless, FileHeader};
use serde::{Deserialize, Serialize};

// ============================================================================
// Unified Configuration
// ============================================================================

/// Master configuration bundle for [`AnalyticsProEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentAnalyticsConfig {
    pub readability: ReadabilityConfig,
    pub summary: SummaryConfig,
    pub ref_integrity: RefIntegrityConfig,
    /// Optional compliance policy to audit (defaults to `CompliancePolicy::enterprise_standard()`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance_policy: Option<CompliancePolicy>,
    /// Logical artifact URI embedded in SARIF 2.1.0 audit exports.
    pub document_uri: String,
    /// Optional exact source file size in bytes (when parsed from disk or buffer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_file_size_bytes: Option<usize>,
    /// Maximum number of top priority issues surfaced on [`DocumentHealthDashboard`].
    pub dashboard_top_issues_limit: usize,
}

impl Default for DocumentAnalyticsConfig {
    fn default() -> Self {
        Self {
            readability: ReadabilityConfig::default(),
            summary: SummaryConfig::default(),
            ref_integrity: RefIntegrityConfig::default(),
            compliance_policy: Some(CompliancePolicy::enterprise_standard()),
            document_uri: "document.hwpx".to_string(),
            raw_file_size_bytes: None,
            dashboard_top_issues_limit: 10,
        }
    }
}

impl DocumentAnalyticsConfig {
    /// Preset tailored for Korean public-sector (`대한민국 공문서`) auditing.
    pub fn korean_public_sector() -> Self {
        Self {
            compliance_policy: Some(CompliancePolicy::korean_public_sector()),
            ..Self::default()
        }
    }

    /// Preset tailored for strict security & zero-leak CI gates.
    pub fn strict_zero_leak() -> Self {
        Self {
            compliance_policy: Some(CompliancePolicy::strict_zero_leak()),
            ..Self::default()
        }
    }

    /// Preset for WCAG 2.1 AA accessibility compliance auditing.
    pub fn accessibility_wcag_aa() -> Self {
        Self {
            compliance_policy: Some(CompliancePolicy::accessibility_wcag_aa()),
            ..Self::default()
        }
    }

    /// Lightweight preset running readability, summary, and reference integrity without compliance rules.
    pub fn without_compliance() -> Self {
        Self {
            compliance_policy: None,
            ..Self::default()
        }
    }
}

// ============================================================================
// Unified Report & Dashboard
// ============================================================================

/// Executive top-line health scorecard combining readability, reference integrity, and compliance.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentHealthDashboard {
    /// Composite document quality score (`0.0..=100.0`).
    pub overall_health_score: f64,
    pub readability_score: f64,
    pub clarity_score: f64,
    pub integrity_score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance_score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance_passed: Option<bool>,
    pub language_profile: LanguageProfile,
    pub manuscript_pages_200: f64,
    pub estimated_reading_minutes: f64,
    pub estimated_speaking_minutes: f64,
    pub total_reference_issues: usize,
    pub total_compliance_violations: usize,
    pub top_issues: Vec<String>,
}

/// Complete unified analytics report emitted by [`AnalyticsProEngine::analyze`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentAnalyticsReport {
    pub document_uri: String,
    pub document_title: String,
    pub document_author: String,
    pub format: DocumentFormat,
    pub section_count: usize,
    pub dashboard: DocumentHealthDashboard,
    pub readability: ReadabilityReport,
    pub summary: ExtractiveSummaryReport,
    pub ref_integrity: RefIntegrityReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance: Option<ComplianceReport>,
}

impl DocumentAnalyticsReport {
    /// Serializes the full unified analytics report to pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Exports the compliance audit component as a **SARIF 2.1.0** JSON string, if compliance
    /// evaluation was enabled.
    pub fn to_sarif_json(&self) -> Option<String> {
        self.compliance
            .as_ref()
            .map(|c| c.to_sarif_json(&self.document_uri))
    }

    /// Formats a human-readable bilingual Markdown executive audit report.
    pub fn to_markdown_summary(&self) -> String {
        let mut md = String::new();
        let title = if self.document_title.trim().is_empty() {
            "(제목 없음)"
        } else {
            self.document_title.trim()
        };
        md.push_str(&format!("# Document Analytics Pro Report — {title}\n\n"));
        md.push_str(&format!(
            "- **URI**: `{}` | **Format**: `{:?}` | **Language**: `{:?}`\n",
            self.document_uri, self.format, self.dashboard.language_profile
        ));
        md.push_str(&format!(
            "- **Overall Health**: **{:.1} / 100** (Readability: {:.1}, Clarity: {:.1}, Integrity: {:.1}",
            self.dashboard.overall_health_score,
            self.dashboard.readability_score,
            self.dashboard.clarity_score,
            self.dashboard.integrity_score
        ));
        if let Some(cs) = self.dashboard.compliance_score {
            md.push_str(&format!(", Compliance: {cs:.1}"));
        }
        md.push_str(")\n");
        md.push_str(&format!(
            "- **Manuscript Volume**: {:.2} 매 (200자 원고지, {} cells) | **Reading**: {} | **Speaking**: {}\n\n",
            self.readability.manuscript.manuscript_pages_200,
            self.readability.manuscript.manuscript_cells_exact,
            self.readability.reading_time.formatted_reading_time,
            self.readability.reading_time.formatted_speaking_time
        ));

        if !self.summary.bullets.is_empty() {
            md.push_str("## Extractive Summary\n\n");
            for b in &self.summary.bullets {
                md.push_str(&format!("- {b}\n"));
            }
            md.push('\n');
        }

        if !self.summary.keywords.is_empty() {
            let kws: Vec<&str> = self
                .summary
                .keywords
                .iter()
                .take(8)
                .map(|k| k.term.as_str())
                .collect();
            md.push_str(&format!("**Top Keywords**: {}\n\n", kws.join(", ")));
        }

        if !self.dashboard.top_issues.is_empty() {
            md.push_str("## Priority Findings\n\n");
            for item in &self.dashboard.top_issues {
                md.push_str(&format!("- {item}\n"));
            }
            md.push('\n');
        }

        md
    }
}

/// Revision-to-revision delta report comparing two [`DocumentAnalyticsReport`] snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsDeltaReport {
    pub overall_health_delta: f64,
    pub readability_delta: f64,
    pub clarity_delta: f64,
    pub integrity_delta: f64,
    pub compliance_delta: Option<f64>,
    pub manuscript_pages_delta: f64,
    pub eojeol_count_delta: isize,
    pub reference_issues_delta: isize,
    pub compliance_violations_delta: isize,
    pub improved: bool,
}

// ============================================================================
// Orchestration Engine
// ============================================================================

/// High-level orchestrator combining bilingual readability, Korean stylometry, TextRank+MMR
/// extractive summarization, reference-integrity graph auditing, and compliance policy evaluation.
#[derive(Debug, Clone)]
pub struct AnalyticsProEngine {
    config: DocumentAnalyticsConfig,
}

impl Default for AnalyticsProEngine {
    fn default() -> Self {
        Self::new(DocumentAnalyticsConfig::default())
    }
}

impl AnalyticsProEngine {
    /// Creates an engine with explicit [`DocumentAnalyticsConfig`].
    pub fn new(config: DocumentAnalyticsConfig) -> Self {
        Self { config }
    }

    /// Creates an engine using default enterprise configuration.
    pub fn with_default_config() -> Self {
        Self::default()
    }

    /// Replaces the active compliance policy on this engine.
    pub fn with_policy(mut self, policy: CompliancePolicy) -> Self {
        self.config.compliance_policy = Some(policy);
        self
    }

    /// Disables compliance policy auditing on this engine.
    pub fn without_policy(mut self) -> Self {
        self.config.compliance_policy = None;
        self
    }

    /// Sets the logical artifact URI used in SARIF 2.1.0 outputs.
    pub fn with_document_uri(mut self, uri: impl Into<String>) -> Self {
        self.config.document_uri = uri.into();
        self
    }

    /// Supplies exact raw file byte size for `MaxFileSizeBytes` compliance rules.
    pub fn with_raw_file_size(mut self, size_bytes: usize) -> Self {
        self.config.raw_file_size_bytes = Some(size_bytes);
        self
    }

    /// Returns an immutable reference to the active configuration.
    pub fn config(&self) -> &DocumentAnalyticsConfig {
        &self.config
    }

    /// Runs the readability & Korean stylometry analyzer alone.
    pub fn analyze_readability(&self, doc: &Document) -> ReadabilityReport {
        analyze_document_readability(doc, &self.config.readability)
    }

    /// Runs the TextRank/LexRank + MMR extractive summarizer & keyword extractor alone.
    pub fn summarize(&self, doc: &Document) -> ExtractiveSummaryReport {
        summarize_document(doc, &self.config.summary)
    }

    /// Runs the internal reference, citation & dependency graph analyzer alone.
    pub fn audit_references(&self, doc: &Document) -> RefIntegrityReport {
        analyze_reference_integrity(doc, &self.config.ref_integrity)
    }

    /// Runs a specific [`CompliancePolicy`] against `doc`.
    pub fn audit_compliance(&self, doc: &Document, policy: &CompliancePolicy) -> ComplianceReport {
        let readability = analyze_document_readability(doc, &self.config.readability);
        let ref_integrity = analyze_reference_integrity(doc, &self.config.ref_integrity);
        let threats = security::scan_threats(doc);
        let ctx = ComplianceAuditContext {
            raw_file_size_bytes: self.config.raw_file_size_bytes,
            readability: Some(&readability),
            ref_integrity: Some(&ref_integrity),
            threat_report: Some(&threats),
        };
        evaluate_compliance(doc, policy, &ctx)
    }

    /// Executes the complete end-to-end analytics pipeline against a [`Document`].
    pub fn analyze(&self, doc: &Document) -> DocumentAnalyticsReport {
        let readability = analyze_document_readability(doc, &self.config.readability);
        let summary = summarize_document(doc, &self.config.summary);
        let ref_integrity = analyze_reference_integrity(doc, &self.config.ref_integrity);

        let compliance = self.config.compliance_policy.as_ref().map(|policy| {
            let threats = security::scan_threats(doc);
            let ctx = ComplianceAuditContext {
                raw_file_size_bytes: self.config.raw_file_size_bytes,
                readability: Some(&readability),
                ref_integrity: Some(&ref_integrity),
                threat_report: Some(&threats),
            };
            evaluate_compliance(doc, policy, &ctx)
        });

        let dashboard = build_health_dashboard(
            &readability,
            &ref_integrity,
            compliance.as_ref(),
            self.config.dashboard_top_issues_limit,
        );

        DocumentAnalyticsReport {
            document_uri: self.config.document_uri.clone(),
            document_title: doc.summary.title.clone(),
            document_author: doc.summary.author.clone(),
            format: doc.format,
            section_count: doc.sections.len(),
            dashboard,
            readability,
            summary,
            ref_integrity,
            compliance,
        }
    }

    /// Executes the full analytics pipeline on a [`DocumentLossless`] envelope, enriching
    /// active-content checks with `FileHeader::FLAG_SCRIPT` when present.
    pub fn analyze_lossless(&self, lossless: &DocumentLossless) -> DocumentAnalyticsReport {
        let mut report = self.analyze(&lossless.document);
        if lossless.file_header.has_flag(FileHeader::FLAG_SCRIPT)
            && let Some(comp) = &mut report.compliance
        {
            comp.violations.push(PolicyViolation {
                rule_id: "COMP-HEADER-SCRIPT".to_string(),
                rule_name: "FileHeader Script Flag".to_string(),
                category: ComplianceCategory::ActiveContent,
                severity: ComplianceSeverity::Error,
                message: "HWP FileHeader declares FLAG_SCRIPT (embedded script stream present)."
                    .to_string(),
                location: "document.fileHeader".to_string(),
                section_idx: None,
                paragraph_idx: None,
                evidence: format!("flags=0x{:08X}", lossless.file_header.flags),
                remediation: "Strip script streams and clear FileHeader::FLAG_SCRIPT.".to_string(),
            });
            comp.error_count += 1;
            comp.passed = false;
            comp.weighted_score =
                ((comp.weighted_score - 15.0).clamp(0.0, 100.0) * 100.0).round() / 100.0;
            report.dashboard.compliance_score = Some(comp.weighted_score);
            report.dashboard.compliance_passed = Some(false);
            report.dashboard.total_compliance_violations = comp.violations.len();
        }
        report
    }

    /// Computes structured quality & compliance deltas between two revisions of a document.
    pub fn compare_reports(
        before: &DocumentAnalyticsReport,
        after: &DocumentAnalyticsReport,
    ) -> AnalyticsDeltaReport {
        let overall_delta =
            round2(after.dashboard.overall_health_score - before.dashboard.overall_health_score);
        let readability_delta =
            round2(after.dashboard.readability_score - before.dashboard.readability_score);
        let clarity_delta = round2(after.dashboard.clarity_score - before.dashboard.clarity_score);
        let integrity_delta =
            round2(after.dashboard.integrity_score - before.dashboard.integrity_score);
        let compliance_delta = match (
            before.dashboard.compliance_score,
            after.dashboard.compliance_score,
        ) {
            (Some(b), Some(a)) => Some(round2(a - b)),
            _ => None,
        };
        let pages_delta = round2(
            after.readability.manuscript.manuscript_pages_200
                - before.readability.manuscript.manuscript_pages_200,
        );
        let eojeol_delta = after.readability.manuscript.eojeol_count as isize
            - before.readability.manuscript.eojeol_count as isize;
        let ref_issues_delta =
            after.ref_integrity.issues.len() as isize - before.ref_integrity.issues.len() as isize;
        let comp_viol_delta = after.dashboard.total_compliance_violations as isize
            - before.dashboard.total_compliance_violations as isize;

        let improved = overall_delta >= 0.0 && ref_issues_delta <= 0 && comp_viol_delta <= 0;

        AnalyticsDeltaReport {
            overall_health_delta: overall_delta,
            readability_delta,
            clarity_delta,
            integrity_delta,
            compliance_delta,
            manuscript_pages_delta: pages_delta,
            eojeol_count_delta: eojeol_delta,
            reference_issues_delta: ref_issues_delta,
            compliance_violations_delta: comp_viol_delta,
            improved,
        }
    }
}

fn build_health_dashboard(
    readability: &ReadabilityReport,
    ref_integrity: &RefIntegrityReport,
    compliance: Option<&ComplianceReport>,
    top_issues_limit: usize,
) -> DocumentHealthDashboard {
    let r_score = readability.overall_readability_score;
    let c_score = if readability.language_profile == LanguageProfile::English {
        readability.overall_readability_score
    } else {
        readability.korean_stylometry.clarity_score
    };
    let i_score = ref_integrity.integrity_score;

    let overall = match compliance {
        Some(comp) => {
            if readability.language_profile == LanguageProfile::Empty {
                round2(0.45 * i_score + 0.55 * comp.weighted_score)
            } else {
                round2(0.25 * r_score + 0.30 * i_score + 0.45 * comp.weighted_score)
            }
        }
        None => {
            if readability.language_profile == LanguageProfile::Empty {
                round2(i_score)
            } else {
                round2(0.45 * r_score + 0.55 * i_score)
            }
        }
    };

    let mut top_issues = Vec::new();
    if let Some(comp) = compliance {
        for v in &comp.violations {
            if top_issues.len() >= top_issues_limit {
                break;
            }
            top_issues.push(format!(
                "[Compliance/{:?}] {}: {}",
                v.severity, v.rule_id, v.message
            ));
        }
    }
    for issue in &ref_integrity.issues {
        if top_issues.len() >= top_issues_limit {
            break;
        }
        top_issues.push(format!(
            "[RefGraph/{:?}] {}: {}",
            issue.severity, issue.code, issue.message_ko
        ));
    }
    for rec in &readability.recommendations {
        if top_issues.len() >= top_issues_limit {
            break;
        }
        top_issues.push(format!("[Readability] {rec}"));
    }

    DocumentHealthDashboard {
        overall_health_score: overall,
        readability_score: r_score,
        clarity_score: c_score,
        integrity_score: i_score,
        compliance_score: compliance.map(|c| c.weighted_score),
        compliance_passed: compliance.map(|c| c.passed),
        language_profile: readability.language_profile,
        manuscript_pages_200: readability.manuscript.manuscript_pages_200,
        estimated_reading_minutes: readability.reading_time.reading_minutes_silent,
        estimated_speaking_minutes: readability.reading_time.speaking_minutes,
        total_reference_issues: ref_integrity.issues.len(),
        total_compliance_violations: compliance.map_or(0, |c| c.violations.len()),
        top_issues,
    }
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

//! Declarative Enterprise & Korean Public-Sector Document Compliance Policy Engine.
//!
//! Features:
//! - Composable JSON/struct policy definitions (`CompliancePolicy`, `PolicyRuleSpec`, `PolicyRuleKind`)
//!   with ready-to-use presets (`enterprise_standard`, `korean_public_sector`, `strict_zero_leak`,
//!   `accessibility_wcag_aa`) and deterministic `merge()` composition
//! - Evaluates:
//!   - Maximum file/payload size budgets
//!   - Forbidden / unlicensed font detection and optional public-sector font allowlists
//!   - Required document metadata fields (`title`, `author`, `subject`, `keywords`, `created`, `modified`)
//!   - Zero PII leaks (powered by [`crate::document_core::security::scan_threats`] + metadata scan)
//!   - Zero hardcoded secrets/credentials (AWS keys, GitHub PATs, JWTs, PEM private keys, API keys)
//!   - Zero macros, OLE objects, embedded scripts, and dangerous binary attachments
//!   - Zero hidden text, BiDi trojans, zero-width steganography, and prompt injection
//!   - Zero unauthorized external hyperlinks (with domain allowlist support e.g. `go.kr`)
//!   - WCAG 2.1 text contrast ratio verification (using [`crate::model::color::Color32::contrast_ratio`])
//!   - Image alt-text accessibility coverage (`PictureObject.alt_text`)
//!   - Korean public-sector (`공문서`) heading & item hierarchy (`1.` → `가.` → `1)` → `가)` → `(1)` → `(가)` → `①` → `㉮`)
//!   - Internal reference integrity checks (broken links, missing `BinData`, circular cross-refs)
//! - Weighted compliance score (`0.0..=100.0`), per-category scores, grade, and strict **SARIF 2.1.0**
//!   JSON export (`to_sarif_json` / `to_sarif_value`).

use super::readability_ko::ReadabilityReport;
use super::ref_integrity_graph::{IntegrityIssueKind, RefIntegrityReport};
use crate::document_core::security::{self, ThreatCategory, ThreatReport};
use crate::model::color::{Color32, WcagLevel};
use crate::model::{Document, FieldKind, HeadingKind, InlineControl, Paragraph};
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Official SARIF 2.1.0 JSON schema URI.
pub const SARIF_SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";
/// Official SARIF specification version string.
pub const SARIF_VERSION: &str = "2.1.0";

// ============================================================================
// Declarative Policy Schema
// ============================================================================

/// Severity level aligned 1:1 with SARIF 2.1.0 result levels (`error`, `warning`, `note`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComplianceSeverity {
    Note,
    Warning,
    Error,
}

impl ComplianceSeverity {
    pub const fn sarif_level(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }
}

/// Functional compliance domain for scorecard grouping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComplianceCategory {
    SizeAndAssets,
    TypographyAndLicensing,
    Metadata,
    PrivacyAndSecurity,
    ActiveContent,
    ExternalLinks,
    Accessibility,
    KoreanPublicStructure,
    ReferenceIntegrity,
    Readability,
}

impl ComplianceCategory {
    pub const fn key(self) -> &'static str {
        match self {
            Self::SizeAndAssets => "sizeAndAssets",
            Self::TypographyAndLicensing => "typographyAndLicensing",
            Self::Metadata => "metadata",
            Self::PrivacyAndSecurity => "privacyAndSecurity",
            Self::ActiveContent => "activeContent",
            Self::ExternalLinks => "externalLinks",
            Self::Accessibility => "accessibility",
            Self::KoreanPublicStructure => "koreanPublicStructure",
            Self::ReferenceIntegrity => "referenceIntegrity",
            Self::Readability => "readability",
        }
    }
}

/// Document summary metadata field selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MetadataField {
    Title,
    Author,
    Subject,
    Keywords,
    Created,
    Modified,
}

impl MetadataField {
    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::Title => "제목(title)",
            Self::Author => "작성자(author)",
            Self::Subject => "주제(subject)",
            Self::Keywords => "키워드(keywords)",
            Self::Created => "작성일(created)",
            Self::Modified => "수정일(modified)",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Author => "author",
            Self::Subject => "subject",
            Self::Keywords => "keywords",
            Self::Created => "created",
            Self::Modified => "modified",
        }
    }
}

/// Declarative rule predicate evaluated against a [`Document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PolicyRuleKind {
    /// Enforce maximum estimated or raw file size in bytes.
    MaxFileSizeBytes { max_bytes: usize },
    /// Reject forbidden/unlicensed fonts and optionally require every font to match an allowlist.
    ForbiddenFonts {
        #[serde(default)]
        forbidden_patterns: Vec<String>,
        #[serde(default)]
        require_allowlist: bool,
        #[serde(default)]
        allowed_fonts: Vec<String>,
    },
    /// Require listed metadata fields on `doc.summary` to be non-empty.
    RequiredMetadata { fields: Vec<MetadataField> },
    /// Require zero PII leaks (Korean RRN, BRN, phone, email, credit card, IBAN, IPv4).
    ZeroPii {
        #[serde(default)]
        allowed_kinds: Vec<String>,
        #[serde(default = "default_true")]
        scan_metadata: bool,
    },
    /// Require zero leaked secrets, API tokens, private keys, or hardcoded credentials.
    ZeroSecrets,
    /// Require zero macros, embedded scripts, OLE payloads, or dangerous binary attachments.
    ZeroMacrosOrOle,
    /// Require zero hidden text, BiDi trojans, zero-width steganography, or prompt injections.
    ZeroHiddenTextOrBidi,
    /// Require zero external hyperlinks unless targeting an allowed domain suffix.
    ZeroExternalLinks {
        #[serde(default)]
        allowed_domains: Vec<String>,
    },
    /// Require WCAG 2.1 text/background contrast ratio on all visible text runs.
    WcagTextContrast {
        #[serde(default = "default_wcag_normal")]
        min_normal_ratio: f64,
        #[serde(default = "default_wcag_large")]
        min_large_ratio: f64,
    },
    /// Require minimum percentage (`0..=100`) of embedded images to carry non-empty alt text.
    AltTextCoverage {
        #[serde(default = "default_alt_coverage")]
        min_coverage_percent: f64,
    },
    /// Enforce Korean public-sector (`공문서`) item & heading hierarchy (`1.` -> `가.` -> `1)` -> `가)` -> `(1)` -> `(가)` -> `①` -> `㉮`).
    KoreanPublicHeadingHierarchy {
        #[serde(default = "default_true")]
        require_standard_sequence: bool,
        #[serde(default = "default_max_depth")]
        max_depth: u8,
    },
    /// Require zero broken internal links, missing BinData assets, or circular references.
    ZeroBrokenReferences,
    /// Optional minimum readability clarity score and maximum average sentence length.
    ReadabilityFloor {
        min_clarity_score: f64,
        max_avg_sentence_chars: f64,
    },
}

fn default_true() -> bool {
    true
}

fn default_wcag_normal() -> f64 {
    WcagLevel::AA_NORMAL_MIN
}

fn default_wcag_large() -> f64 {
    WcagLevel::AA_LARGE_MIN
}

fn default_alt_coverage() -> f64 {
    100.0
}

fn default_max_depth() -> u8 {
    8
}

/// Single composable compliance rule with weight, severity, and metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyRuleSpec {
    pub rule_id: String,
    pub name: String,
    pub description: String,
    pub category: ComplianceCategory,
    pub severity: ComplianceSeverity,
    pub weight: f64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub kind: PolicyRuleKind,
}

/// Composable enterprise / public-sector document compliance policy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompliancePolicy {
    pub policy_id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Minimum weighted score (`0.0..=100.0`) required to pass.
    pub pass_threshold: f64,
    /// If `true`, any violation with `ComplianceSeverity::Error` forces `passed = false`.
    pub fail_on_any_error: bool,
    pub rules: Vec<PolicyRuleSpec>,
}

impl Default for CompliancePolicy {
    fn default() -> Self {
        Self::enterprise_standard()
    }
}

impl CompliancePolicy {
    /// Parses a declarative policy from JSON.
    pub fn from_json(json_str: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json_str)
    }

    /// Serializes this policy into pretty JSON for storage, auditing, or CI sharing.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Composes two policies into a merged policy; rules in `overlay` with matching `rule_id`
    /// override rules in `self`, and new rules are appended deterministically.
    pub fn merge(&self, overlay: &Self) -> Self {
        let mut by_id: BTreeMap<String, PolicyRuleSpec> = BTreeMap::new();
        for r in &self.rules {
            by_id.insert(r.rule_id.clone(), r.clone());
        }
        for r in &overlay.rules {
            by_id.insert(r.rule_id.clone(), r.clone());
        }
        Self {
            policy_id: format!("{}+{}", self.policy_id, overlay.policy_id),
            name: format!("{} + {}", self.name, overlay.name),
            version: overlay.version.clone(),
            description: format!("{} | {}", self.description, overlay.description),
            pass_threshold: self.pass_threshold.max(overlay.pass_threshold),
            fail_on_any_error: self.fail_on_any_error || overlay.fail_on_any_error,
            rules: by_id.into_values().collect(),
        }
    }

    /// Balanced enterprise document governance policy.
    pub fn enterprise_standard() -> Self {
        Self {
            policy_id: "enterprise-standard-v1".to_string(),
            name: "Enterprise Standard Document Compliance".to_string(),
            version: "1.0.0".to_string(),
            description:
                "Balanced enterprise policy enforcing size limits, licensed fonts, core metadata, zero PII/secrets/macros, WCAG AA contrast, alt-text, and reference integrity."
                    .to_string(),
            pass_threshold: 80.0,
            fail_on_any_error: true,
            rules: vec![
                PolicyRuleSpec {
                    rule_id: "COMP-SIZE-001".to_string(),
                    name: "Maximum Document Size".to_string(),
                    description: "Document payload must not exceed 25 MiB.".to_string(),
                    category: ComplianceCategory::SizeAndAssets,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::MaxFileSizeBytes {
                        max_bytes: 25 * 1024 * 1024,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "COMP-FONT-001".to_string(),
                    name: "Unlicensed Commercial Font Guard".to_string(),
                    description: "Disallow unlicensed commercial fonts unless explicitly approved."
                        .to_string(),
                    category: ComplianceCategory::TypographyAndLicensing,
                    severity: ComplianceSeverity::Error,
                    weight: 10.0,
                    enabled: true,
                    kind: PolicyRuleKind::ForbiddenFonts {
                        forbidden_patterns: vec![
                            "윤고딕".to_string(),
                            "윤명조".to_string(),
                            "산돌".to_string(),
                            "Sandoll".to_string(),
                            "Rix".to_string(),
                            "Asia".to_string(),
                        ],
                        require_allowlist: false,
                        allowed_fonts: Vec::new(),
                    },
                },
                PolicyRuleSpec {
                    rule_id: "COMP-META-001".to_string(),
                    name: "Required Core Metadata".to_string(),
                    description: "Document must declare title and author metadata.".to_string(),
                    category: ComplianceCategory::Metadata,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::RequiredMetadata {
                        fields: vec![MetadataField::Title, MetadataField::Author],
                    },
                },
                PolicyRuleSpec {
                    rule_id: "COMP-PII-001".to_string(),
                    name: "Zero Unredacted PII".to_string(),
                    description: "Document must not expose RRN, phone numbers, credit cards, or personal emails."
                        .to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 18.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroPii {
                        allowed_kinds: Vec::new(),
                        scan_metadata: true,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "COMP-SEC-001".to_string(),
                    name: "Zero Hardcoded Secrets".to_string(),
                    description: "Document must not contain API keys, cloud tokens, JWTs, or private keys."
                        .to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 16.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroSecrets,
                },
                PolicyRuleSpec {
                    rule_id: "COMP-MACRO-001".to_string(),
                    name: "Zero Macros, Scripts & OLE Payloads".to_string(),
                    description: "Embedded scripts, macros, OLE objects, and executable attachments are forbidden."
                        .to_string(),
                    category: ComplianceCategory::ActiveContent,
                    severity: ComplianceSeverity::Error,
                    weight: 14.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroMacrosOrOle,
                },
                PolicyRuleSpec {
                    rule_id: "COMP-A11Y-001".to_string(),
                    name: "WCAG 2.1 AA Text Contrast".to_string(),
                    description: "Normal text must achieve >= 4.5:1 contrast (>= 3.0:1 for large text)."
                        .to_string(),
                    category: ComplianceCategory::Accessibility,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::WcagTextContrast {
                        min_normal_ratio: WcagLevel::AA_NORMAL_MIN,
                        min_large_ratio: WcagLevel::AA_LARGE_MIN,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "COMP-A11Y-002".to_string(),
                    name: "Image Alt-Text Accessibility Coverage".to_string(),
                    description: "All embedded images must include descriptive alt text.".to_string(),
                    category: ComplianceCategory::Accessibility,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::AltTextCoverage {
                        min_coverage_percent: 100.0,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "COMP-REF-001".to_string(),
                    name: "Zero Broken Internal References".to_string(),
                    description: "Bookmarks, citations, and BinData asset references must resolve cleanly."
                        .to_string(),
                    category: ComplianceCategory::ReferenceIntegrity,
                    severity: ComplianceSeverity::Warning,
                    weight: 10.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroBrokenReferences,
                },
            ],
        }
    }

    /// Korean public-sector (`대한민국 공문서`) compliance policy.
    pub fn korean_public_sector() -> Self {
        Self {
            policy_id: "kr-public-sector-v1".to_string(),
            name: "대한민국 공공기관 공문서 표준 컴플라이언스".to_string(),
            version: "1.0.0".to_string(),
            description:
                "행정업무 운영 규정 기반 항목 계층(1.→가.→1)→가)→(1)→(가)→①→㉮), 공공 허용 글꼴, 개인정보·매크로 차단, 웹접근성(KWCAG/WCAG AA) 검증 정책"
                    .to_string(),
            pass_threshold: 85.0,
            fail_on_any_error: true,
            rules: vec![
                PolicyRuleSpec {
                    rule_id: "PUB-SIZE-001".to_string(),
                    name: "공문서 용량 제한 (10MB)".to_string(),
                    description: "전자문서 유통 안정성을 위해 파일 크기를 10 MiB 이하로 제한합니다."
                        .to_string(),
                    category: ComplianceCategory::SizeAndAssets,
                    severity: ComplianceSeverity::Warning,
                    weight: 6.0,
                    enabled: true,
                    kind: PolicyRuleKind::MaxFileSizeBytes {
                        max_bytes: 10 * 1024 * 1024,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-FONT-001".to_string(),
                    name: "공공기관 허용/오픈 라이선스 글꼴 검증".to_string(),
                    description: "저작권 분쟁 방지를 위해 공공 허용 글꼴(함초롬/휴먼/맑은 고딕/나눔/Noto/본고딕 등)만 허용합니다."
                        .to_string(),
                    category: ComplianceCategory::TypographyAndLicensing,
                    severity: ComplianceSeverity::Error,
                    weight: 12.0,
                    enabled: true,
                    kind: PolicyRuleKind::ForbiddenFonts {
                        forbidden_patterns: vec![
                            "윤고딕".to_string(),
                            "윤명조".to_string(),
                            "산돌".to_string(),
                            "Sandoll".to_string(),
                            "Rix".to_string(),
                        ],
                        require_allowlist: true,
                        allowed_fonts: vec![
                            "함초롬바탕".to_string(),
                            "함초롬돋움".to_string(),
                            "휴먼명조".to_string(),
                            "휴먼고딕".to_string(),
                            "맑은 고딕".to_string(),
                            "Malgun Gothic".to_string(),
                            "바탕".to_string(),
                            "돋움".to_string(),
                            "굴림".to_string(),
                            "나눔고딕".to_string(),
                            "나눔명조".to_string(),
                            "나눔바른고딕".to_string(),
                            "Noto Sans KR".to_string(),
                            "Noto Serif KR".to_string(),
                            "본고딕".to_string(),
                            "KoPub".to_string(),
                            "HY헤드라인M".to_string(),
                        ],
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-META-001".to_string(),
                    name: "공문서 필수 메타데이터".to_string(),
                    description: "문서 제목(title), 작성자(author), 주제(subject)를 필수로 기록합니다."
                        .to_string(),
                    category: ComplianceCategory::Metadata,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::RequiredMetadata {
                        fields: vec![
                            MetadataField::Title,
                            MetadataField::Author,
                            MetadataField::Subject,
                        ],
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-PII-001".to_string(),
                    name: "개인정보(주민등록번호·연락처 등) 유출 차단".to_string(),
                    description: "개인정보보호법에 따라 비식별화되지 않은 개인정보 노출을 차단합니다."
                        .to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 18.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroPii {
                        allowed_kinds: Vec::new(),
                        scan_metadata: true,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-SEC-001".to_string(),
                    name: "인증키·비밀번호·시크릿 유출 차단".to_string(),
                    description: "문서 내 API 키, 개인키, 하드코딩된 비밀번호 노출을 차단합니다."
                        .to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 12.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroSecrets,
                },
                PolicyRuleSpec {
                    rule_id: "PUB-MACRO-001".to_string(),
                    name: "매크로·스크립트·OLE 개체 금지".to_string(),
                    description: "악성코드 유입 방지를 위해 매크로, 스크립트, OLE 개체를 금지합니다."
                        .to_string(),
                    category: ComplianceCategory::ActiveContent,
                    severity: ComplianceSeverity::Error,
                    weight: 12.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroMacrosOrOle,
                },
                PolicyRuleSpec {
                    rule_id: "PUB-LINK-001".to_string(),
                    name: "외부 링크 제한 (공공 도메인 외 차단)".to_string(),
                    description: "인가된 공공 도메인(*.go.kr, *.or.kr, *.kr) 외 외부 하이퍼링크를 금지합니다."
                        .to_string(),
                    category: ComplianceCategory::ExternalLinks,
                    severity: ComplianceSeverity::Warning,
                    weight: 6.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroExternalLinks {
                        allowed_domains: vec!["go.kr".to_string(), "or.kr".to_string()],
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-A11Y-001".to_string(),
                    name: "KWCAG / WCAG 2.1 명도 대비 준수".to_string(),
                    description: "본문 텍스트 명도 대비 4.5:1 이상을 준수합니다.".to_string(),
                    category: ComplianceCategory::Accessibility,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::WcagTextContrast {
                        min_normal_ratio: WcagLevel::AA_NORMAL_MIN,
                        min_large_ratio: WcagLevel::AA_LARGE_MIN,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-A11Y-002".to_string(),
                    name: "이미지 대체 텍스트(Alt-Text) 100% 제공".to_string(),
                    description: "시각장애인 접근성을 위해 모든 삽입 이미지에 대체 텍스트를 기재합니다."
                        .to_string(),
                    category: ComplianceCategory::Accessibility,
                    severity: ComplianceSeverity::Warning,
                    weight: 8.0,
                    enabled: true,
                    kind: PolicyRuleKind::AltTextCoverage {
                        min_coverage_percent: 100.0,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "PUB-STRUCT-001".to_string(),
                    name: "공문서 항목 계층(1.→가.→1)→가)→(1)→(가)→①→㉮) 검증".to_string(),
                    description: "행정업무 운영 규정에 따른 공문서 항목 번호 체계를 준수해야 합니다."
                        .to_string(),
                    category: ComplianceCategory::KoreanPublicStructure,
                    severity: ComplianceSeverity::Warning,
                    weight: 10.0,
                    enabled: true,
                    kind: PolicyRuleKind::KoreanPublicHeadingHierarchy {
                        require_standard_sequence: true,
                        max_depth: 8,
                    },
                },
            ],
        }
    }

    /// Strict zero-leak security & sanitization audit policy.
    pub fn strict_zero_leak() -> Self {
        Self {
            policy_id: "strict-zero-leak-v1".to_string(),
            name: "Strict Zero-Leak Security Policy".to_string(),
            version: "1.0.0".to_string(),
            description: "Zero tolerance for PII, secrets, macros/OLE, hidden text/BiDi, or any external links."
                .to_string(),
            pass_threshold: 95.0,
            fail_on_any_error: true,
            rules: vec![
                PolicyRuleSpec {
                    rule_id: "ZLK-PII-001".to_string(),
                    name: "Strict Zero PII".to_string(),
                    description: "Zero PII allowed in body or metadata.".to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 25.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroPii {
                        allowed_kinds: Vec::new(),
                        scan_metadata: true,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "ZLK-SEC-001".to_string(),
                    name: "Strict Zero Secrets".to_string(),
                    description: "Zero credentials, tokens, or keys allowed.".to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 25.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroSecrets,
                },
                PolicyRuleSpec {
                    rule_id: "ZLK-MACRO-001".to_string(),
                    name: "Strict Zero Active Content".to_string(),
                    description: "Zero macros, scripts, or OLE streams allowed.".to_string(),
                    category: ComplianceCategory::ActiveContent,
                    severity: ComplianceSeverity::Error,
                    weight: 20.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroMacrosOrOle,
                },
                PolicyRuleSpec {
                    rule_id: "ZLK-STEGO-001".to_string(),
                    name: "Zero Hidden Text, BiDi & Prompt Injection".to_string(),
                    description: "Zero hidden/invisible text, BiDi overrides, zero-width stego, or prompt injection."
                        .to_string(),
                    category: ComplianceCategory::PrivacyAndSecurity,
                    severity: ComplianceSeverity::Error,
                    weight: 15.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroHiddenTextOrBidi,
                },
                PolicyRuleSpec {
                    rule_id: "ZLK-LINK-001".to_string(),
                    name: "Strict Zero External Links".to_string(),
                    description: "Zero external hyperlinks or URLs allowed.".to_string(),
                    category: ComplianceCategory::ExternalLinks,
                    severity: ComplianceSeverity::Error,
                    weight: 15.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroExternalLinks {
                        allowed_domains: Vec::new(),
                    },
                },
            ],
        }
    }

    /// Accessibility-focused WCAG 2.1 AA policy.
    pub fn accessibility_wcag_aa() -> Self {
        Self {
            policy_id: "wcag-2-1-aa-v1".to_string(),
            name: "WCAG 2.1 AA Document Accessibility Policy".to_string(),
            version: "1.0.0".to_string(),
            description: "Enforces WCAG 2.1 AA color contrast, 100% alt-text coverage, document title metadata, and clean heading hierarchy."
                .to_string(),
            pass_threshold: 85.0,
            fail_on_any_error: true,
            rules: vec![
                PolicyRuleSpec {
                    rule_id: "A11Y-CONTRAST-001".to_string(),
                    name: "WCAG 2.1 AA Text Contrast".to_string(),
                    description: "Normal text >= 4.5:1, large text >= 3.0:1.".to_string(),
                    category: ComplianceCategory::Accessibility,
                    severity: ComplianceSeverity::Error,
                    weight: 40.0,
                    enabled: true,
                    kind: PolicyRuleKind::WcagTextContrast {
                        min_normal_ratio: WcagLevel::AA_NORMAL_MIN,
                        min_large_ratio: WcagLevel::AA_LARGE_MIN,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "A11Y-ALT-001".to_string(),
                    name: "Image Alt-Text Coverage".to_string(),
                    description: "100% of embedded pictures must provide alt text.".to_string(),
                    category: ComplianceCategory::Accessibility,
                    severity: ComplianceSeverity::Error,
                    weight: 35.0,
                    enabled: true,
                    kind: PolicyRuleKind::AltTextCoverage {
                        min_coverage_percent: 100.0,
                    },
                },
                PolicyRuleSpec {
                    rule_id: "A11Y-TITLE-001".to_string(),
                    name: "Document Title Metadata".to_string(),
                    description: "Accessible documents require a non-empty title.".to_string(),
                    category: ComplianceCategory::Metadata,
                    severity: ComplianceSeverity::Warning,
                    weight: 15.0,
                    enabled: true,
                    kind: PolicyRuleKind::RequiredMetadata {
                        fields: vec![MetadataField::Title],
                    },
                },
                PolicyRuleSpec {
                    rule_id: "A11Y-REF-001".to_string(),
                    name: "Navigable Internal References".to_string(),
                    description: "Internal bookmarks and links must resolve without errors.".to_string(),
                    category: ComplianceCategory::ReferenceIntegrity,
                    severity: ComplianceSeverity::Warning,
                    weight: 10.0,
                    enabled: true,
                    kind: PolicyRuleKind::ZeroBrokenReferences,
                },
            ],
        }
    }
}

// ============================================================================
// Audit Report & SARIF 2.1.0 Export
// ============================================================================

/// Single compliance rule violation with location, evidence, and remediation advice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyViolation {
    pub rule_id: String,
    pub rule_name: String,
    pub category: ComplianceCategory,
    pub severity: ComplianceSeverity,
    pub message: String,
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraph_idx: Option<usize>,
    pub evidence: String,
    pub remediation: String,
}

/// Per-rule evaluation outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleEvaluationResult {
    pub rule_id: String,
    pub rule_name: String,
    pub description: String,
    pub category: ComplianceCategory,
    pub severity: ComplianceSeverity,
    pub weight: f64,
    pub passed: bool,
    pub score_earned: f64,
    pub violation_count: usize,
}

/// Optional contextual signals fed into policy evaluation to avoid recomputing work.
#[derive(Debug, Clone, Default)]
pub struct ComplianceAuditContext<'a> {
    pub raw_file_size_bytes: Option<usize>,
    pub readability: Option<&'a ReadabilityReport>,
    pub ref_integrity: Option<&'a RefIntegrityReport>,
    pub threat_report: Option<&'a ThreatReport>,
}

/// Full compliance evaluation report with weighted score (`0..100`) and SARIF 2.1.0 export.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceReport {
    pub policy_id: String,
    pub policy_name: String,
    pub policy_version: String,
    pub passed: bool,
    pub weighted_score: f64,
    pub grade: String,
    pub error_count: usize,
    pub warning_count: usize,
    pub note_count: usize,
    pub rules_evaluated: usize,
    pub rules_passed: usize,
    pub estimated_payload_bytes: usize,
    pub category_scores: BTreeMap<String, f64>,
    pub rule_results: Vec<RuleEvaluationResult>,
    pub violations: Vec<PolicyViolation>,
}

impl ComplianceReport {
    /// Builds a standards-compliant **SARIF 2.1.0** `serde_json::Value` payload.
    pub fn to_sarif_value(&self, artifact_uri: &str) -> Value {
        let rules_json: Vec<Value> = self
            .rule_results
            .iter()
            .map(|r| {
                json!({
                    "id": r.rule_id,
                    "name": r.rule_name,
                    "shortDescription": { "text": r.rule_name },
                    "fullDescription": { "text": r.description },
                    "defaultConfiguration": {
                        "level": r.severity.sarif_level()
                    },
                    "properties": {
                        "category": r.category.key(),
                        "weight": r.weight,
                        "passed": r.passed,
                        "tags": [r.category.key(), "hwp2x-compliance"]
                    }
                })
            })
            .collect();

        let results_json: Vec<Value> = self
            .violations
            .iter()
            .map(|v| {
                let start_line = v.paragraph_idx.map_or(1usize, |p| p + 1);
                let logical_fqn = match (v.section_idx, v.paragraph_idx) {
                    (Some(s), Some(p)) => format!("document.section[{s}].paragraph[{p}]"),
                    (Some(s), None) => format!("document.section[{s}]"),
                    _ => v.location.clone(),
                };
                json!({
                    "ruleId": v.rule_id,
                    "level": v.severity.sarif_level(),
                    "message": {
                        "text": v.message
                    },
                    "locations": [
                        {
                            "physicalLocation": {
                                "artifactLocation": {
                                    "uri": artifact_uri
                                },
                                "region": {
                                    "startLine": start_line,
                                    "snippet": {
                                        "text": v.evidence
                                    }
                                }
                            },
                            "logicalLocations": [
                                {
                                    "name": v.location,
                                    "fullyQualifiedName": logical_fqn,
                                    "kind": "documentNode"
                                }
                            ]
                        }
                    ],
                    "properties": {
                        "category": v.category.key(),
                        "remediation": v.remediation,
                        "evidence": v.evidence
                    }
                })
            })
            .collect();

        json!({
            "$schema": SARIF_SCHEMA_URI,
            "version": SARIF_VERSION,
            "runs": [
                {
                    "tool": {
                        "driver": {
                            "name": "hwp2x-analytics-pro",
                            "version": env!("CARGO_PKG_VERSION"),
                            "informationUri": "https://github.com/AquilaXk/hwp2x",
                            "rules": rules_json
                        }
                    },
                    "results": results_json,
                    "properties": {
                        "policyId": self.policy_id,
                        "policyName": self.policy_name,
                        "policyVersion": self.policy_version,
                        "weightedScore": self.weighted_score,
                        "grade": self.grade,
                        "passed": self.passed,
                        "errorCount": self.error_count,
                        "warningCount": self.warning_count,
                        "noteCount": self.note_count
                    }
                }
            ]
        })
    }

    /// Exports this compliance audit report as a pretty-printed **SARIF 2.1.0** JSON string.
    pub fn to_sarif_json(&self, artifact_uri: &str) -> String {
        let val = self.to_sarif_value(artifact_uri);
        serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".to_string())
    }
}

// ============================================================================
// Policy Evaluation Engine
// ============================================================================

/// Evaluates `policy` against `doc` using optional precomputed analytics context.
pub fn evaluate_compliance(
    doc: &Document,
    policy: &CompliancePolicy,
    ctx: &ComplianceAuditContext<'_>,
) -> ComplianceReport {
    let owned_threat: Option<ThreatReport> = if ctx.threat_report.is_none() {
        Some(security::scan_threats(doc))
    } else {
        None
    };
    let threat_ref = ctx
        .threat_report
        .or(owned_threat.as_ref())
        .expect("threat_report initialized");

    let estimated_bytes = estimate_document_payload_bytes(doc);
    let effective_bytes = ctx.raw_file_size_bytes.unwrap_or(estimated_bytes);

    let mut rule_results = Vec::new();
    let mut violations = Vec::new();

    let mut total_weight = 0.0f64;
    let mut earned_weight = 0.0f64;
    let mut cat_totals: BTreeMap<String, (f64, f64)> = BTreeMap::new();

    for rule in &policy.rules {
        if !rule.enabled {
            continue;
        }
        let rule_w = rule.weight.max(0.0);
        total_weight += rule_w;

        let mut rule_violations = Vec::new();
        let partial_pass_ratio = evaluate_single_rule(
            doc,
            rule,
            effective_bytes,
            threat_ref,
            ctx,
            &mut rule_violations,
        );

        let passed = rule_violations.is_empty();
        let score_earned = if passed {
            rule_w
        } else {
            // Partial credit only for warnings/notes (errors earn 0 for that rule)
            match rule.severity {
                ComplianceSeverity::Error => 0.0,
                ComplianceSeverity::Warning => rule_w * (partial_pass_ratio * 0.5).clamp(0.0, 0.5),
                ComplianceSeverity::Note => rule_w * (partial_pass_ratio * 0.75).clamp(0.0, 0.75),
            }
        };

        earned_weight += score_earned;
        let entry = cat_totals
            .entry(rule.category.key().to_string())
            .or_insert((0.0, 0.0));
        entry.0 += score_earned;
        entry.1 += rule_w;

        rule_results.push(RuleEvaluationResult {
            rule_id: rule.rule_id.clone(),
            rule_name: rule.name.clone(),
            description: rule.description.clone(),
            category: rule.category,
            severity: rule.severity,
            weight: rule_w,
            passed,
            score_earned: round2(score_earned),
            violation_count: rule_violations.len(),
        });

        violations.extend(rule_violations);
    }

    let weighted_score = if total_weight > 0.0 {
        round2(((earned_weight / total_weight) * 100.0).clamp(0.0, 100.0))
    } else {
        100.0
    };

    let mut category_scores = BTreeMap::new();
    for (cat, (earned, total)) in cat_totals {
        let pct = if total > 0.0 {
            round2(((earned / total) * 100.0).clamp(0.0, 100.0))
        } else {
            100.0
        };
        category_scores.insert(cat, pct);
    }

    let error_count = violations
        .iter()
        .filter(|v| v.severity == ComplianceSeverity::Error)
        .count();
    let warning_count = violations
        .iter()
        .filter(|v| v.severity == ComplianceSeverity::Warning)
        .count();
    let note_count = violations
        .iter()
        .filter(|v| v.severity == ComplianceSeverity::Note)
        .count();

    let passed =
        weighted_score >= policy.pass_threshold && (!policy.fail_on_any_error || error_count == 0);

    let grade = score_to_grade(weighted_score, error_count, policy.fail_on_any_error).to_string();
    let rules_evaluated = rule_results.len();
    let rules_passed = rule_results.iter().filter(|r| r.passed).count();

    ComplianceReport {
        policy_id: policy.policy_id.clone(),
        policy_name: policy.name.clone(),
        policy_version: policy.version.clone(),
        passed,
        weighted_score,
        grade,
        error_count,
        warning_count,
        note_count,
        rules_evaluated,
        rules_passed,
        estimated_payload_bytes: effective_bytes,
        category_scores,
        rule_results,
        violations,
    }
}

/// Evaluates one rule and returns a `0.0..=1.0` partial compliance ratio (1.0 when zero violations).
fn evaluate_single_rule(
    doc: &Document,
    rule: &PolicyRuleSpec,
    effective_bytes: usize,
    threats: &ThreatReport,
    ctx: &ComplianceAuditContext<'_>,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    match &rule.kind {
        PolicyRuleKind::MaxFileSizeBytes { max_bytes } => {
            if effective_bytes > *max_bytes {
                out.push(make_violation(
                    rule,
                    format!(
                        "Document size ({effective_bytes} bytes) exceeds policy maximum ({max_bytes} bytes)."
                    ),
                    "document.payload".to_string(),
                    None,
                    None,
                    format!("{effective_bytes} > {max_bytes} bytes"),
                    "Compress or downscale embedded BinData images and remove unused binary assets.",
                ));
                (*max_bytes as f64 / effective_bytes.max(1) as f64).clamp(0.0, 1.0)
            } else {
                1.0
            }
        }
        PolicyRuleKind::ForbiddenFonts {
            forbidden_patterns,
            require_allowlist,
            allowed_fonts,
        } => eval_forbidden_fonts(
            doc,
            rule,
            forbidden_patterns,
            *require_allowlist,
            allowed_fonts,
            out,
        ),
        PolicyRuleKind::RequiredMetadata { fields } => {
            eval_required_metadata(doc, rule, fields, out)
        }
        PolicyRuleKind::ZeroPii {
            allowed_kinds,
            scan_metadata,
        } => eval_zero_pii(doc, rule, threats, allowed_kinds, *scan_metadata, out),
        PolicyRuleKind::ZeroSecrets => eval_zero_secrets(doc, rule, out),
        PolicyRuleKind::ZeroMacrosOrOle => eval_zero_macros_ole(doc, rule, threats, out),
        PolicyRuleKind::ZeroHiddenTextOrBidi => eval_zero_hidden_bidi(rule, threats, out),
        PolicyRuleKind::ZeroExternalLinks { allowed_domains } => {
            eval_zero_external_links(doc, rule, allowed_domains, out)
        }
        PolicyRuleKind::WcagTextContrast {
            min_normal_ratio,
            min_large_ratio,
        } => eval_wcag_contrast(doc, rule, *min_normal_ratio, *min_large_ratio, out),
        PolicyRuleKind::AltTextCoverage {
            min_coverage_percent,
        } => eval_alt_text_coverage(doc, rule, *min_coverage_percent, out),
        PolicyRuleKind::KoreanPublicHeadingHierarchy {
            require_standard_sequence,
            max_depth,
        } => eval_korean_public_hierarchy(doc, rule, *require_standard_sequence, *max_depth, out),
        PolicyRuleKind::ZeroBrokenReferences => eval_zero_broken_references(doc, rule, ctx, out),
        PolicyRuleKind::ReadabilityFloor {
            min_clarity_score,
            max_avg_sentence_chars,
        } => eval_readability_floor(rule, ctx, *min_clarity_score, *max_avg_sentence_chars, out),
    }
}

// ============================================================================
// Rule Evaluators
// ============================================================================

fn eval_forbidden_fonts(
    doc: &Document,
    rule: &PolicyRuleSpec,
    forbidden_patterns: &[String],
    require_allowlist: bool,
    allowed_fonts: &[String],
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    if doc.doc_info.fonts.is_empty() {
        return 1.0;
    }
    let mut bad_count = 0usize;

    for font in &doc.doc_info.fonts {
        let lower = font.name.to_lowercase();
        let matched_forbidden = forbidden_patterns
            .iter()
            .find(|pat| !pat.is_empty() && lower.contains(&pat.to_lowercase()));

        if let Some(pat) = matched_forbidden {
            bad_count += 1;
            out.push(make_violation(
                rule,
                format!(
                    "Forbidden/unlicensed font '{}' matched blocked pattern '{pat}'.",
                    font.name
                ),
                format!("docInfo.fonts[{}]", font.id),
                None,
                None,
                font.name.clone(),
                "Replace with an approved open-source or organization-licensed font (e.g., 함초롬바탕, 나눔고딕, Noto Sans KR).",
            ));
            continue;
        }

        if require_allowlist && !allowed_fonts.is_empty() {
            let is_allowed = allowed_fonts
                .iter()
                .any(|a| lower.contains(&a.to_lowercase()) || a.to_lowercase().contains(&lower));
            if !is_allowed {
                bad_count += 1;
                out.push(make_violation(
                    rule,
                    format!(
                        "Font '{}' is not in the approved public/enterprise font allowlist.",
                        font.name
                    ),
                    format!("docInfo.fonts[{}]", font.id),
                    None,
                    None,
                    font.name.clone(),
                    "Switch the font face to a policy-approved font.",
                ));
            }
        }
    }

    let total = doc.doc_info.fonts.len();
    ((total.saturating_sub(bad_count)) as f64 / total as f64).clamp(0.0, 1.0)
}

fn eval_required_metadata(
    doc: &Document,
    rule: &PolicyRuleSpec,
    fields: &[MetadataField],
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    if fields.is_empty() {
        return 1.0;
    }
    let mut present = 0usize;
    for &field in fields {
        let val = match field {
            MetadataField::Title => doc.summary.title.trim(),
            MetadataField::Author => doc.summary.author.trim(),
            MetadataField::Subject => doc.summary.subject.trim(),
            MetadataField::Keywords => doc.summary.keywords.trim(),
            MetadataField::Created => doc.summary.created.trim(),
            MetadataField::Modified => doc.summary.modified.trim(),
        };
        if val.is_empty() {
            out.push(make_violation(
                rule,
                format!(
                    "필수 메타데이터 {} ({})가 비어 있습니다.",
                    field.label_ko(),
                    field.label_en()
                ),
                format!("document.summary.{}", field.label_en()),
                None,
                None,
                format!("{}=\"\"", field.label_en()),
                "Populate the missing document summary property before publication.",
            ));
        } else {
            present += 1;
        }
    }
    present as f64 / fields.len() as f64
}

fn eval_zero_pii(
    doc: &Document,
    rule: &PolicyRuleSpec,
    threats: &ThreatReport,
    allowed_kinds: &[String],
    scan_metadata: bool,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let allowed_lower: BTreeSet<String> = allowed_kinds
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    for pii in &threats.pii_matches {
        let kind_str = format!("{:?}", pii.kind).to_ascii_lowercase();
        if allowed_lower.contains(&kind_str) {
            continue;
        }
        let (sec, para) = parse_sec_para_from_location(&pii.location);
        out.push(make_violation(
            rule,
            format!(
                "Unredacted PII ({:?}) detected at {}: {}",
                pii.kind, pii.location, pii.masked_preview
            ),
            pii.location.clone(),
            sec,
            para,
            pii.masked_preview.clone(),
            "Redact or mask personal data via DocumentCore::redact_pii() prior to distribution.",
        ));
    }

    if scan_metadata {
        let meta_fields = [
            ("summary.title", doc.summary.title.as_str()),
            ("summary.author", doc.summary.author.as_str()),
            ("summary.subject", doc.summary.subject.as_str()),
            ("summary.keywords", doc.summary.keywords.as_str()),
        ];
        for (loc, val) in meta_fields {
            if contains_email_or_phone_like(val) {
                out.push(make_violation(
                    rule,
                    format!("Potential PII (email/phone) detected in metadata field '{loc}'."),
                    loc.to_string(),
                    None,
                    None,
                    mask_preview(val),
                    "Strip personal contact details from document summary metadata.",
                ));
            }
        }
    }

    if out.is_empty() { 1.0 } else { 0.0 }
}

fn eval_zero_secrets(doc: &Document, rule: &PolicyRuleSpec, out: &mut Vec<PolicyViolation>) -> f64 {
    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let text = collect_all_paragraph_text(p);
            for (kind_name, preview) in detect_secrets_in_text(&text) {
                out.push(make_violation(
                    rule,
                    format!("Potential leaked secret ({kind_name}) detected in document text."),
                    format!("section[{sec_idx}].paragraph[{p_idx}]"),
                    Some(sec_idx),
                    Some(p_idx),
                    preview,
                    "Remove credentials/API tokens immediately and rotate compromised keys.",
                ));
            }
        }
    }
    if out.is_empty() { 1.0 } else { 0.0 }
}

fn eval_zero_macros_ole(
    doc: &Document,
    rule: &PolicyRuleSpec,
    threats: &ThreatReport,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    for f in &threats.findings {
        if matches!(
            f.category,
            ThreatCategory::EmbeddedScript | ThreatCategory::MacroOrOle
        ) {
            let (sec, para) = parse_sec_para_from_location(&f.location);
            out.push(make_violation(
                rule,
                format!("Active content / macro / OLE threat detected: {}", f.description),
                f.location.clone(),
                sec,
                para,
                f.evidence.clone(),
                "Strip embedded scripts, macros, and OLE streams via DocumentCore::sanitize_deep().",
            ));
        }
    }

    // Check dangerous BinData attachment extensions
    const DANGEROUS_EXTS: &[&str] = &[
        "ole", "exe", "dll", "bat", "cmd", "vbs", "vbe", "js", "jse", "ps1", "scr", "hta", "jar",
        "bin",
    ];
    for item in &doc.doc_info.bin_data {
        let ext = item.ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if DANGEROUS_EXTS.contains(&ext.as_str()) {
            out.push(make_violation(
                rule,
                format!(
                    "Disallowed binary attachment extension '.{ext}' in BinData #{} ('{}').",
                    item.id, item.name
                ),
                format!("docInfo.binData[{}]", item.id),
                None,
                None,
                format!("{}.{}", item.name, item.ext),
                "Remove executable or OLE binary objects from BinData before release.",
            ));
        }
    }

    // Check unsupported elements indicating macro/OLE/script lossy content
    for elem in &doc.unsupported_elements {
        let lower = elem.to_ascii_lowercase();
        if lower.contains("macro")
            || lower.contains("ole")
            || lower.contains("script")
            || lower.contains("activex")
        {
            out.push(make_violation(
                rule,
                format!("Unsupported active-content element detected: '{elem}'."),
                "document.unsupportedElements".to_string(),
                None,
                None,
                elem.clone(),
                "Remove macro/OLE controls from source document.",
            ));
        }
    }

    if out.is_empty() { 1.0 } else { 0.0 }
}

fn eval_zero_hidden_bidi(
    rule: &PolicyRuleSpec,
    threats: &ThreatReport,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    for f in &threats.findings {
        if matches!(
            f.category,
            ThreatCategory::HiddenText
                | ThreatCategory::UnicodeBidi
                | ThreatCategory::UnicodeSteganography
                | ThreatCategory::PromptInjection
        ) {
            let (sec, para) = parse_sec_para_from_location(&f.location);
            out.push(make_violation(
                rule,
                format!("Security/obfuscation threat ({:?}): {}", f.category, f.description),
                f.location.clone(),
                sec,
                para,
                f.evidence.clone(),
                "Run DocumentCore::sanitize_deep() to eliminate hidden text, BiDi trojans, and zero-width characters.",
            ));
        }
    }
    if out.is_empty() { 1.0 } else { 0.0 }
}

fn eval_zero_external_links(
    doc: &Document,
    rule: &PolicyRuleSpec,
    allowed_domains: &[String],
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let mut total_links = 0usize;
    let mut disallowed = 0usize;

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let mut urls = Vec::new();
            collect_external_urls_in_paragraph(p, &mut urls);

            for url in urls {
                total_links += 1;
                if !is_url_domain_allowed(&url, allowed_domains) {
                    disallowed += 1;
                    out.push(make_violation(
                        rule,
                        format!("Unauthorized external link detected: '{url}'."),
                        format!("section[{sec_idx}].paragraph[{p_idx}]"),
                        Some(sec_idx),
                        Some(p_idx),
                        url,
                        "Remove external hyperlink or restrict links to policy-approved domains.",
                    ));
                }
            }
        }
    }

    if total_links == 0 {
        1.0
    } else {
        ((total_links.saturating_sub(disallowed)) as f64 / total_links as f64).clamp(0.0, 1.0)
    }
}

fn eval_wcag_contrast(
    doc: &Document,
    rule: &PolicyRuleSpec,
    min_normal_ratio: f64,
    min_large_ratio: f64,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let mut checked_runs = 0usize;
    let mut failed_runs = 0usize;

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            let para_bg = doc
                .doc_info
                .border_fill(ps.border_fill_id)
                .background_color
                .unwrap_or(ColorRef::WHITE);

            check_paragraph_contrast(
                doc,
                p,
                para_bg,
                sec_idx,
                p_idx,
                min_normal_ratio,
                min_large_ratio,
                rule,
                &mut checked_runs,
                &mut failed_runs,
                out,
            );
        }
    }

    if checked_runs == 0 {
        1.0
    } else {
        ((checked_runs.saturating_sub(failed_runs)) as f64 / checked_runs as f64).clamp(0.0, 1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn check_paragraph_contrast(
    doc: &Document,
    p: &Paragraph,
    inherited_bg: ColorRef,
    sec_idx: usize,
    p_idx: usize,
    min_normal: f64,
    min_large: f64,
    rule: &PolicyRuleSpec,
    checked: &mut usize,
    failed: &mut usize,
    out: &mut Vec<PolicyViolation>,
) {
    for run in &p.runs {
        if !run.text.trim().is_empty() {
            *checked += 1;
            let cs = doc.doc_info.char_shape(run.char_shape_id);
            let fg = Color32::from_color_ref(cs.text_color);
            let bg_ref = cs.shade_color.unwrap_or(inherited_bg);
            let bg = Color32::from_color_ref(bg_ref);
            let ratio = fg.contrast_ratio(bg);

            let pt = cs.base_size.to_pt();
            let is_large = pt >= 18.0 || (cs.bold && pt >= 14.0);
            let required = if is_large { min_large } else { min_normal };

            if ratio + 1e-6 < required {
                *failed += 1;
                if out.len() < 30 {
                    out.push(make_violation(
                        rule,
                        format!(
                            "WCAG contrast failure ({:.2}:1 < required {:.1}:1) for {} on {} ({:.1}pt{}).",
                            ratio,
                            required,
                            cs.text_color.to_css_hex(),
                            bg_ref.to_css_hex(),
                            pt,
                            if cs.bold { " bold" } else { "" }
                        ),
                        format!("section[{sec_idx}].paragraph[{p_idx}]"),
                        Some(sec_idx),
                        Some(p_idx),
                        truncate_str(run.text.trim(), 48),
                        "Darken foreground text or lighten background to meet WCAG 2.1 AA contrast.",
                    ));
                }
            }
        }

        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            let cell_bg = doc
                                .doc_info
                                .border_fill(cell.border_fill_id)
                                .background_color
                                .unwrap_or(inherited_bg);
                            for cp in &cell.paragraphs {
                                check_paragraph_contrast(
                                    doc, cp, cell_bg, sec_idx, p_idx, min_normal, min_large, rule,
                                    checked, failed, out,
                                );
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    let tb_bg = doc
                        .doc_info
                        .border_fill(tb.border_fill_id)
                        .background_color
                        .unwrap_or(inherited_bg);
                    for cp in &tb.paragraphs {
                        check_paragraph_contrast(
                            doc, cp, tb_bg, sec_idx, p_idx, min_normal, min_large, rule, checked,
                            failed, out,
                        );
                    }
                }
                InlineControl::Shape(sh) => {
                    let sh_bg = sh.fill_color.unwrap_or(inherited_bg);
                    for cp in &sh.paragraphs {
                        check_paragraph_contrast(
                            doc, cp, sh_bg, sec_idx, p_idx, min_normal, min_large, rule, checked,
                            failed, out,
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

fn eval_alt_text_coverage(
    doc: &Document,
    rule: &PolicyRuleSpec,
    min_coverage_percent: f64,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let mut total_pics = 0usize;
    let mut with_alt = 0usize;
    let mut missing_locs: Vec<(usize, usize, u16)> = Vec::new();

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            tally_picture_alt_text(
                p,
                sec_idx,
                p_idx,
                &mut total_pics,
                &mut with_alt,
                &mut missing_locs,
            );
        }
    }

    if total_pics == 0 {
        return 1.0;
    }

    let coverage = (with_alt as f64 / total_pics as f64) * 100.0;
    if coverage + 1e-6 < min_coverage_percent {
        for (sec_idx, p_idx, bin_id) in missing_locs.into_iter().take(25) {
            out.push(make_violation(
                rule,
                format!(
                    "Image (BinData #{bin_id}) is missing accessible alt text (overall coverage: {:.1}% < {:.1}%).",
                    coverage, min_coverage_percent
                ),
                format!("section[{sec_idx}].paragraph[{p_idx}]"),
                Some(sec_idx),
                Some(p_idx),
                format!("PictureObject(bin_item_id={bin_id}, alt_text=\"\")"),
                "Populate PictureObject.alt_text with a concise description of the image.",
            ));
        }
    }

    (coverage / 100.0).clamp(0.0, 1.0)
}

fn tally_picture_alt_text(
    p: &Paragraph,
    sec_idx: usize,
    p_idx: usize,
    total: &mut usize,
    with_alt: &mut usize,
    missing: &mut Vec<(usize, usize, u16)>,
) {
    for run in &p.runs {
        let Some(ctrl) = &run.control else {
            continue;
        };
        match ctrl {
            InlineControl::Picture(pic) => {
                *total += 1;
                if pic.alt_text.trim().is_empty() {
                    missing.push((sec_idx, p_idx, pic.bin_item_id));
                } else {
                    *with_alt += 1;
                }
            }
            InlineControl::Table(tbl) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            tally_picture_alt_text(cp, sec_idx, p_idx, total, with_alt, missing);
                        }
                    }
                }
            }
            InlineControl::TextBox(tb) => {
                for cp in &tb.paragraphs {
                    tally_picture_alt_text(cp, sec_idx, p_idx, total, with_alt, missing);
                }
            }
            InlineControl::Shape(sh) => {
                for cp in &sh.paragraphs {
                    tally_picture_alt_text(cp, sec_idx, p_idx, total, with_alt, missing);
                }
            }
            InlineControl::Footnote(fn_obj) => {
                for cp in &fn_obj.paragraphs {
                    tally_picture_alt_text(cp, sec_idx, p_idx, total, with_alt, missing);
                }
            }
            _ => {}
        }
    }
}

/// Validates Korean public-sector (`공문서`) item hierarchy per 행정업무의 운영 및 혁신에 관한 규정:
/// Level 1: `1.`, `2.` ...
/// Level 2: `가.`, `나.` ...
/// Level 3: `1)`, `2)` ...
/// Level 4: `가)`, `나)` ...
/// Level 5: `(1)`, `(2)` ...
/// Level 6: `(가)`, `(나)` ...
/// Level 7: `①`, `②` ...
/// Level 8: `㉮`, `㉯` ...
fn eval_korean_public_hierarchy(
    doc: &Document,
    rule: &PolicyRuleSpec,
    require_standard_sequence: bool,
    max_depth: u8,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let mut items_checked = 0usize;
    let mut bad_items = 0usize;
    let mut current_level: u8 = 0;
    let mut prev_outline_level: Option<u8> = None;

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            // Check ParaShape outline level skips
            let ps = doc.doc_info.para_shape(p.para_shape_id);
            if ps.heading_kind == HeadingKind::Outline {
                let lvl = ps.heading_level.saturating_add(1);
                items_checked += 1;
                if lvl > max_depth {
                    bad_items += 1;
                    out.push(make_violation(
                        rule,
                        format!("개요 계층 깊이 초과: Level {lvl} > 최대 허용 {max_depth}."),
                        format!("section[{sec_idx}].paragraph[{p_idx}]"),
                        Some(sec_idx),
                        Some(p_idx),
                        truncate_str(p.plain_text().trim(), 48),
                        "Keep outline depth within configured public-sector document hierarchy limits.",
                    ));
                }
                if let Some(prev) = prev_outline_level
                    && lvl > prev + 1
                {
                    bad_items += 1;
                    out.push(make_violation(
                        rule,
                        format!("개요 계층 건너뜀: H{prev} 다음 바로 H{lvl} 사용."),
                        format!("section[{sec_idx}].paragraph[{p_idx}]"),
                        Some(sec_idx),
                        Some(p_idx),
                        truncate_str(p.plain_text().trim(), 48),
                        "Do not skip outline levels between parent and child headings.",
                    ));
                }
                prev_outline_level = Some(lvl);
            }

            // Check Korean public-document item prefix hierarchy
            let text = p.plain_text();
            let trimmed = text.trim();
            if let Some((lvl, marker)) = detect_korean_gongmunseo_level(trimmed) {
                items_checked += 1;
                if lvl > max_depth {
                    bad_items += 1;
                    out.push(make_violation(
                        rule,
                        format!(
                            "공문서 항목 계층 깊이 초과: '{marker}' (수준 {lvl} > 최대 {max_depth})."
                        ),
                        format!("section[{sec_idx}].paragraph[{p_idx}]"),
                        Some(sec_idx),
                        Some(p_idx),
                        truncate_str(trimmed, 48),
                        "Reduce nesting depth to conform to public-sector document guidelines.",
                    ));
                } else if require_standard_sequence {
                    if current_level == 0 && lvl > 1 {
                        bad_items += 1;
                        out.push(make_violation(
                            rule,
                            format!(
                                "공문서 항목 계층 위반: 최상위 '1.' 없이 하위 항목 '{marker}'(수준 {lvl})으로 시작했습니다."
                            ),
                            format!("section[{sec_idx}].paragraph[{p_idx}]"),
                            Some(sec_idx),
                            Some(p_idx),
                            truncate_str(trimmed, 48),
                            "Start public-sector item hierarchies at level 1 ('1.') before nested sub-items ('가.', '1)').",
                        ));
                    } else if lvl > current_level + 1 {
                        bad_items += 1;
                        out.push(make_violation(
                            rule,
                            format!(
                                "공문서 항목 계층 건너뜀: 수준 {current_level} 다음 바로 수준 {lvl} ('{marker}')이 나타났습니다 (표준 순서: 1.→가.→1)→가)→(1)→(가)→①→㉮)."
                            ),
                            format!("section[{sec_idx}].paragraph[{p_idx}]"),
                            Some(sec_idx),
                            Some(p_idx),
                            truncate_str(trimmed, 48),
                            "Follow the Korean official document numbering sequence without skipping intermediate levels.",
                        ));
                    }
                }
                current_level = lvl;
            }
        }
    }

    if items_checked == 0 {
        1.0
    } else {
        ((items_checked.saturating_sub(bad_items)) as f64 / items_checked as f64).clamp(0.0, 1.0)
    }
}

/// Detects the 1..=8 Korean public-sector (`공문서`) item hierarchy level from a paragraph prefix.
pub fn detect_korean_gongmunseo_level(trimmed: &str) -> Option<(u8, String)> {
    const GANADA: [char; 14] = [
        '가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파', '하',
    ];
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.is_empty() {
        return None;
    }

    // Level 7: Circled digit ①..⑳ (`U+2460..=U+2473`)
    if ('\u{2460}'..='\u{2473}').contains(&chars[0]) {
        return Some((7, chars[0].to_string()));
    }
    // Level 8: Circled Hangul ㉮..㉻ (`U+326E..=U+327B`)
    if ('\u{326E}'..='\u{327B}').contains(&chars[0]) {
        return Some((8, chars[0].to_string()));
    }

    // Level 5: `(1)` .. `(99)` followed by whitespace
    if chars[0] == '(' {
        let mut i = 1usize;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i > 1 && i < chars.len() && chars[i] == ')' {
            let marker: String = chars[0..=i].iter().collect();
            return Some((5, marker));
        }
        // Level 6: `(가)` .. `(하)`
        if chars.len() >= 3 && GANADA.contains(&chars[1]) && chars[2] == ')' {
            let marker: String = chars[0..=2].iter().collect();
            return Some((6, marker));
        }
    }

    // Level 1: `1. ` or `12. `  |  Level 3: `1) ` or `12) `
    if chars[0].is_ascii_digit() {
        let mut i = 0usize;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i < chars.len() && chars[i] == '.' && chars.get(i + 1).is_some_and(|c| c.is_whitespace())
        {
            let marker: String = chars[0..=i].iter().collect();
            return Some((1, marker));
        }
        if i < chars.len() && chars[i] == ')' && chars.get(i + 1).is_some_and(|c| c.is_whitespace())
        {
            let marker: String = chars[0..=i].iter().collect();
            return Some((3, marker));
        }
    }

    // Level 2: `가. `  |  Level 4: `가) `
    if chars.len() >= 3 && GANADA.contains(&chars[0]) && chars[2].is_whitespace() {
        if chars[1] == '.' {
            let marker: String = chars[0..=1].iter().collect();
            return Some((2, marker));
        }
        if chars[1] == ')' {
            let marker: String = chars[0..=1].iter().collect();
            return Some((4, marker));
        }
    }

    None
}

fn eval_zero_broken_references(
    doc: &Document,
    rule: &PolicyRuleSpec,
    ctx: &ComplianceAuditContext<'_>,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let owned = if ctx.ref_integrity.is_none() {
        Some(super::ref_integrity_graph::analyze_reference_integrity(
            doc,
            &super::ref_integrity_graph::RefIntegrityConfig::default(),
        ))
    } else {
        None
    };
    let report = ctx
        .ref_integrity
        .or(owned.as_ref())
        .expect("ref_integrity initialized");

    for issue in &report.issues {
        if matches!(
            issue.kind,
            IntegrityIssueKind::BrokenInternalBookmark
                | IntegrityIssueKind::EmptyHyperlinkTarget
                | IntegrityIssueKind::DanglingTableCitation
                | IntegrityIssueKind::DanglingFigureCitation
                | IntegrityIssueKind::DanglingEquationCitation
                | IntegrityIssueKind::MissingBinDataAsset
                | IntegrityIssueKind::CircularCrossReference
        ) {
            let loc = match (issue.section_idx, issue.paragraph_idx) {
                (Some(s), Some(p)) => format!("section[{s}].paragraph[{p}]"),
                _ => issue
                    .source_node
                    .clone()
                    .unwrap_or_else(|| "document.references".to_string()),
            };
            out.push(make_violation(
                rule,
                format!("{} ({})", issue.message_en, issue.message_ko),
                loc,
                issue.section_idx,
                issue.paragraph_idx,
                issue.code.clone(),
                "Repair or remove broken cross-references, bookmarks, or missing BinData assets.",
            ));
        }
    }

    if out.is_empty() { 1.0 } else { 0.0 }
}

fn eval_readability_floor(
    rule: &PolicyRuleSpec,
    ctx: &ComplianceAuditContext<'_>,
    min_clarity: f64,
    max_avg_sent_chars: f64,
    out: &mut Vec<PolicyViolation>,
) -> f64 {
    let Some(r) = ctx.readability else {
        return 1.0;
    };
    if r.sentences.sentence_count == 0 {
        return 1.0;
    }

    let mut checks = 0usize;
    let mut passed = 0usize;

    if min_clarity > 0.0 && r.korean_stylometry.clarity_score > 0.0 {
        checks += 1;
        if r.korean_stylometry.clarity_score < min_clarity {
            out.push(make_violation(
                rule,
                format!(
                    "Korean clarity score ({:.1}) is below policy minimum ({:.1}).",
                    r.korean_stylometry.clarity_score, min_clarity
                ),
                "document.readability".to_string(),
                None,
                None,
                format!("clarity_score={:.1}", r.korean_stylometry.clarity_score),
                "Reduce passive voice, heavy nominalization (~적/~화), and bureaucratic jargon.",
            ));
        } else {
            passed += 1;
        }
    }

    if max_avg_sent_chars > 0.0 {
        checks += 1;
        if r.sentences.mean_chars > max_avg_sent_chars {
            out.push(make_violation(
                rule,
                format!(
                    "Average sentence length ({:.1} chars) exceeds policy limit ({:.1} chars).",
                    r.sentences.mean_chars, max_avg_sent_chars
                ),
                "document.readability".to_string(),
                None,
                None,
                format!("mean_chars={:.1}", r.sentences.mean_chars),
                "Split overly long sentences into shorter, direct clauses.",
            ));
        } else {
            passed += 1;
        }
    }

    if checks == 0 {
        1.0
    } else {
        passed as f64 / checks as f64
    }
}

// ============================================================================
// Secret, URL & Payload Helpers
// ============================================================================

fn detect_secrets_in_text(text: &str) -> Vec<(&'static str, String)> {
    let mut hits = Vec::new();

    // 1. PEM Private Key header
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        hits.push((
            "PEM Private Key",
            "-----BEGIN ... PRIVATE KEY-----".to_string(),
        ));
    }

    // 2. Token-prefix checks (AWS, GitHub, Slack, OpenAI/Stripe, JWT)
    for raw in text.split_whitespace() {
        let tok = raw.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | ',' | ';' | ')' | '(' | '[' | ']' | '<' | '>'
            )
        });
        if tok.starts_with("AKIA")
            && tok.len() >= 20
            && tok[..20]
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            hits.push(("AWS Access Key ID", mask_secret(tok)));
        } else if (tok.starts_with("ghp_")
            || tok.starts_with("gho_")
            || tok.starts_with("ghs_")
            || tok.starts_with("github_pat_"))
            && tok.len() >= 20
        {
            hits.push(("GitHub Personal Access Token", mask_secret(tok)));
        } else if (tok.starts_with("xoxb-")
            || tok.starts_with("xoxp-")
            || tok.starts_with("xoxa-")
            || tok.starts_with("xoxr-"))
            && tok.len() >= 18
        {
            hits.push(("Slack API Token", mask_secret(tok)));
        } else if (tok.starts_with("sk-live-")
            || tok.starts_with("sk_live_")
            || tok.starts_with("sk-proj-"))
            && tok.len() >= 18
        {
            hits.push(("API Secret Key", mask_secret(tok)));
        } else if tok.starts_with("eyJ") && tok.matches('.').count() == 2 && tok.len() >= 36 {
            hits.push(("JWT Bearer Token", mask_secret(tok)));
        }
    }

    // 3. Hardcoded credential assignments: `password=...`, `api_key=...`, `client_secret=...`
    let lower = text.to_ascii_lowercase();
    for key in [
        "password=",
        "passwd=",
        "api_key=",
        "apikey=",
        "secret_key=",
        "client_secret=",
        "access_token=",
    ] {
        if let Some(pos) = lower.find(key) {
            let after = &text[pos + key.len()..];
            let val: String = after
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, ';' | ',' | ')' | ']'))
                .collect();
            let clean_val = val.trim_matches(|c: char| matches!(c, '"' | '\''));
            if clean_val.len() >= 6 && !matches!(clean_val, "******" | "REDACTED" | "<secret>") {
                hits.push(("Hardcoded Credential", format!("{key}***")));
            }
        }
    }

    hits
}

fn collect_external_urls_in_paragraph(p: &Paragraph, out: &mut Vec<String>) {
    for run in &p.runs {
        if !run.text.is_empty() {
            extract_inline_http_urls(&run.text, out);
        }
        let Some(ctrl) = &run.control else {
            continue;
        };
        match ctrl {
            InlineControl::Field(f) if f.kind == FieldKind::Hyperlink => {
                let target = if !f.command.trim().is_empty() {
                    f.command.trim()
                } else {
                    f.instruction.trim()
                };
                let lower = target.to_ascii_lowercase();
                if lower.starts_with("http://") || lower.starts_with("https://") {
                    out.push(target.to_string());
                }
            }
            InlineControl::Table(tbl) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            collect_external_urls_in_paragraph(cp, out);
                        }
                    }
                }
            }
            InlineControl::TextBox(tb) => {
                for cp in &tb.paragraphs {
                    collect_external_urls_in_paragraph(cp, out);
                }
            }
            InlineControl::Shape(sh) => {
                for cp in &sh.paragraphs {
                    collect_external_urls_in_paragraph(cp, out);
                }
            }
            InlineControl::Footnote(fn_obj) => {
                for cp in &fn_obj.paragraphs {
                    collect_external_urls_in_paragraph(cp, out);
                }
            }
            _ => {}
        }
    }
}

fn extract_inline_http_urls(text: &str, out: &mut Vec<String>) {
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | '.'
            )
        });
        let lower = clean.to_ascii_lowercase();
        if (lower.starts_with("http://") || lower.starts_with("https://")) && clean.len() > 10 {
            out.push(clean.to_string());
        }
    }
}

fn is_url_domain_allowed(url: &str, allowed_domains: &[String]) -> bool {
    if allowed_domains.is_empty() {
        return false;
    }
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host_port = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    allowed_domains.iter().any(|dom| {
        let d = dom.trim().trim_start_matches("*.").to_ascii_lowercase();
        !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
    })
}

fn estimate_document_payload_bytes(doc: &Document) -> usize {
    let mut total = 4096usize; // Base container/DocInfo overhead
    for item in &doc.doc_info.bin_data {
        total += item.data.len() + item.name.len() + 64;
    }
    total += doc.summary.title.len()
        + doc.summary.author.len()
        + doc.summary.subject.len()
        + doc.summary.keywords.len();
    for sec in &doc.sections {
        for p in &sec.paragraphs {
            total += collect_all_paragraph_text(p).len() + 64;
        }
    }
    total
}

fn collect_all_paragraph_text(p: &Paragraph) -> String {
    let mut out = p.plain_text();
    for run in &p.runs {
        if let Some(InlineControl::Table(tbl)) = &run.control {
            for row in &tbl.rows {
                for cell in &row.cells {
                    let ct = cell.plain_text();
                    if !ct.is_empty() {
                        out.push('\n');
                        out.push_str(&ct);
                    }
                }
            }
        }
    }
    out
}

fn contains_email_or_phone_like(s: &str) -> bool {
    for tok in s.split_whitespace() {
        if tok.contains('@') && tok.contains('.') && tok.len() >= 6 {
            return true;
        }
        let digits: String = tok.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 10 && digits.starts_with("01") {
            return true;
        }
    }
    false
}

fn parse_sec_para_from_location(loc: &str) -> (Option<usize>, Option<usize>) {
    let mut sec = None;
    let mut para = None;
    if let Some(rest) = loc.strip_prefix("section[")
        && let Some((s_str, tail)) = rest.split_once(']')
    {
        sec = s_str.parse::<usize>().ok();
        if let Some(p_rest) = tail.strip_prefix(".paragraph[")
            && let Some((p_str, _)) = p_rest.split_once(']')
        {
            para = p_str.parse::<usize>().ok();
        }
    }
    (sec, para)
}

fn make_violation(
    rule: &PolicyRuleSpec,
    message: String,
    location: String,
    section_idx: Option<usize>,
    paragraph_idx: Option<usize>,
    evidence: String,
    remediation: &str,
) -> PolicyViolation {
    PolicyViolation {
        rule_id: rule.rule_id.clone(),
        rule_name: rule.name.clone(),
        category: rule.category,
        severity: rule.severity,
        message,
        location,
        section_idx,
        paragraph_idx,
        evidence,
        remediation: remediation.to_string(),
    }
}

fn score_to_grade(score: f64, error_count: usize, fail_on_error: bool) -> &'static str {
    if fail_on_error && error_count > 0 && score >= 70.0 {
        return "C";
    }
    match score {
        x if x >= 95.0 => "A+",
        x if x >= 88.0 => "A",
        x if x >= 78.0 => "B",
        x if x >= 65.0 => "C",
        x if x >= 50.0 => "D",
        _ => "F",
    }
}

fn mask_secret(tok: &str) -> String {
    let chars: Vec<char> = tok.chars().collect();
    if chars.len() <= 8 {
        return "***".to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 3..].iter().collect();
    format!("{head}***{tail}")
}

fn mask_preview(s: &str) -> String {
    truncate_str(s, 28)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[inline]
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

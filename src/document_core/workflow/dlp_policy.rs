//! Enterprise DLP & Static Script/Macro/OLE Security Policy Engine (`dlp_policy`).
//!
//! Provides:
//! - Customizable [`DlpPolicy`] with `Strict`, `Enterprise`, and `PublicOfficial` presets:
//!   - Hyperlink domain allowlist / denylist and blocked URI scheme gates
//!   - Per-category PII thresholds (`KoreanRrn`, `KoreanBrn`, `PhoneNumber`, `Email`, `CreditCard`, `Iban`, `Ipv4`)
//!   - Hidden-text, prompt-injection, BiDi-trojan, steganography, blocked-keyword, and unaccepted-track-change gates
//! - **Static, non-executing** HWP script / macro / EPS risk classifier ([`classify_hwp_script`])
//! - **Static, non-executing** OLE COM CLSID & binary payload risk classifier ([`classify_ole_clsid`])
//! - Tamper-evident, SHA-256-sealed structured JSON Compliance Certificate ([`DlpComplianceCertificate`])
//!
//! 100% WASM-safe: all timestamps come from an injectable [`WorkflowClock`] (zero `SystemTime::now()`).

use crate::document_core::security::{self, PiiKind, ThreatCategory, ThreatSeverity};
use crate::document_core::workflow::review::list_changes;
use crate::document_core::workflow::{LogicalClock, WorkflowClock};
use crate::error::{Hwp2xError, Result};
use crate::model::preservation::sha256_digest;
use crate::model::{
    Document, DocumentLossless, DrawingGeometry, FieldKind, InlineControl, Paragraph,
    RichInlineControl,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Built-in enterprise DLP security presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlpPreset {
    Strict,
    #[default]
    Enterprise,
    PublicOfficial,
}

/// Ordered PII category mirroring [`security::PiiKind`] for policy threshold maps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PiiCategory {
    KoreanRrn,
    KoreanBrn,
    PhoneNumber,
    Email,
    CreditCard,
    Iban,
    Ipv4,
}

impl From<PiiKind> for PiiCategory {
    fn from(k: PiiKind) -> Self {
        match k {
            PiiKind::KoreanRrn => Self::KoreanRrn,
            PiiKind::KoreanBrn => Self::KoreanBrn,
            PiiKind::PhoneNumber => Self::PhoneNumber,
            PiiKind::Email => Self::Email,
            PiiKind::CreditCard => Self::CreditCard,
            PiiKind::Iban => Self::Iban,
            PiiKind::Ipv4 => Self::Ipv4,
        }
    }
}

/// Ordered static risk tier for OLE objects, COM CLSIDs, and embedded HWP scripts.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum OleRiskLevel {
    #[default]
    Safe,
    Low,
    Medium,
    High,
    Critical,
}

impl OleRiskLevel {
    pub const fn weight(self) -> u32 {
        match self {
            Self::Safe => 0,
            Self::Low => 5,
            Self::Medium => 15,
            Self::High => 35,
            Self::Critical => 50,
        }
    }
}

/// Overall compliance decision recorded on a [`DlpComplianceCertificate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlpVerdict {
    Pass,
    PassWithWarnings,
    Fail,
}

/// Policy gate identifier inside [`DlpComplianceCertificate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DlpGateKind {
    HyperlinkPolicy,
    PiiThresholds,
    HiddenText,
    PromptInjection,
    UnicodeBidi,
    UnicodeSteganography,
    EmbeddedScripts,
    OleObjects,
    BlockedKeywords,
    TrackChanges,
    OverallRiskScore,
}

/// Customizable Enterprise DLP & Static Security Policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpPolicy {
    pub name: String,
    pub preset: DlpPreset,
    /// When non-empty, every external HTTP/HTTPS hyperlink host must match one of these
    /// domains or domain suffixes (e.g. `"go.kr"`, `"corp.example.com"`).
    pub hyperlink_allowlist: Vec<String>,
    /// Domains or domain suffixes that are always rejected in hyperlinks.
    pub hyperlink_denylist: Vec<String>,
    /// Lowercase URI schemes that always fail the hyperlink gate (`javascript`, `vbscript`, `file`, `data`, ...).
    pub blocked_uri_schemes: Vec<String>,
    /// Maximum allowed occurrences per PII category (`0` = fail on any occurrence).
    pub pii_thresholds: BTreeMap<PiiCategory, usize>,
    /// Fallback threshold for PII categories not explicitly listed in `pii_thresholds`.
    pub default_pii_threshold: usize,
    pub fail_on_hidden_text: bool,
    pub fail_on_prompt_injection: bool,
    pub fail_on_bidi_trojan: bool,
    pub fail_on_steganography: bool,
    pub fail_on_embedded_script: bool,
    pub fail_on_unaccepted_track_changes: bool,
    /// Maximum permitted risk tier for static OLE CLSID & script assessments.
    /// Any object/script strictly exceeding `max_ole_risk` fails the gate.
    pub max_ole_risk: OleRiskLevel,
    /// Maximum tolerated aggregate risk score (`0..=100`).
    pub max_risk_score: u32,
    /// Case-insensitive confidentiality/classification keywords that fail the keyword gate.
    pub custom_blocked_keywords: Vec<String>,
}

impl Default for DlpPolicy {
    fn default() -> Self {
        Self::enterprise()
    }
}

impl DlpPolicy {
    /// Zero-tolerance policy for high-security / air-gapped ingestion pipelines.
    pub fn strict() -> Self {
        let mut pii = BTreeMap::new();
        for cat in [
            PiiCategory::KoreanRrn,
            PiiCategory::KoreanBrn,
            PiiCategory::PhoneNumber,
            PiiCategory::Email,
            PiiCategory::CreditCard,
            PiiCategory::Iban,
            PiiCategory::Ipv4,
        ] {
            pii.insert(cat, 0);
        }
        Self {
            name: "strict".to_string(),
            preset: DlpPreset::Strict,
            hyperlink_allowlist: vec!["localhost".to_string()],
            hyperlink_denylist: default_malicious_domains(),
            blocked_uri_schemes: default_blocked_schemes(),
            pii_thresholds: pii,
            default_pii_threshold: 0,
            fail_on_hidden_text: true,
            fail_on_prompt_injection: true,
            fail_on_bidi_trojan: true,
            fail_on_steganography: true,
            fail_on_embedded_script: true,
            fail_on_unaccepted_track_changes: true,
            max_ole_risk: OleRiskLevel::Safe,
            max_risk_score: 0,
            custom_blocked_keywords: vec![
                "TOP SECRET".to_string(),
                "극비".to_string(),
                "1급 비밀".to_string(),
            ],
        }
    }

    /// Balanced corporate enterprise DLP policy: blocks high-risk PII, hidden text,
    /// prompt injection, BiDi trojans, scripts, and high/critical OLE objects while
    /// allowing reasonable business contact details (emails/phones/BRN).
    pub fn enterprise() -> Self {
        let mut pii = BTreeMap::new();
        pii.insert(PiiCategory::KoreanRrn, 0);
        pii.insert(PiiCategory::CreditCard, 0);
        pii.insert(PiiCategory::Iban, 0);
        pii.insert(PiiCategory::KoreanBrn, 5);
        pii.insert(PiiCategory::PhoneNumber, 10);
        pii.insert(PiiCategory::Email, 10);
        pii.insert(PiiCategory::Ipv4, 5);

        Self {
            name: "enterprise".to_string(),
            preset: DlpPreset::Enterprise,
            hyperlink_allowlist: Vec::new(),
            hyperlink_denylist: default_malicious_domains(),
            blocked_uri_schemes: default_blocked_schemes(),
            pii_thresholds: pii,
            default_pii_threshold: 0,
            fail_on_hidden_text: true,
            fail_on_prompt_injection: true,
            fail_on_bidi_trojan: true,
            fail_on_steganography: true,
            fail_on_embedded_script: true,
            fail_on_unaccepted_track_changes: false,
            max_ole_risk: OleRiskLevel::Medium,
            max_risk_score: 30,
            custom_blocked_keywords: Vec::new(),
        }
    }

    /// Korean public-official (`공공기관 공문서`) DLP policy enforcing strict PII protection
    /// (`주민등록번호`/card/IBAN zero tolerance), `.go.kr`/`.or.kr`/`.ac.kr` hyperlink governance,
    /// zero unaccepted track changes, and fail-closed script/OLE blocking.
    pub fn public_official() -> Self {
        let mut pii = BTreeMap::new();
        pii.insert(PiiCategory::KoreanRrn, 0);
        pii.insert(PiiCategory::CreditCard, 0);
        pii.insert(PiiCategory::Iban, 0);
        pii.insert(PiiCategory::KoreanBrn, 3);
        pii.insert(PiiCategory::PhoneNumber, 5);
        pii.insert(PiiCategory::Email, 5);
        pii.insert(PiiCategory::Ipv4, 0);

        Self {
            name: "public-official".to_string(),
            preset: DlpPreset::PublicOfficial,
            hyperlink_allowlist: vec![
                "go.kr".to_string(),
                "or.kr".to_string(),
                "ac.kr".to_string(),
                "korea.kr".to_string(),
            ],
            hyperlink_denylist: default_malicious_domains(),
            blocked_uri_schemes: default_blocked_schemes(),
            pii_thresholds: pii,
            default_pii_threshold: 0,
            fail_on_hidden_text: true,
            fail_on_prompt_injection: true,
            fail_on_bidi_trojan: true,
            fail_on_steganography: true,
            fail_on_embedded_script: true,
            fail_on_unaccepted_track_changes: true,
            max_ole_risk: OleRiskLevel::Low,
            max_risk_score: 15,
            custom_blocked_keywords: vec!["대외비".to_string(), "극비".to_string()],
        }
    }

    /// Adds a domain or domain suffix to the hyperlink allowlist.
    pub fn allow_domain(mut self, domain: impl Into<String>) -> Self {
        self.hyperlink_allowlist
            .push(domain.into().trim().to_ascii_lowercase());
        self
    }

    /// Replaces the hyperlink allowlist (empty = allow any non-denylisted host).
    pub fn with_allowlist<I, S>(mut self, domains: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.hyperlink_allowlist = domains
            .into_iter()
            .map(|d| d.into().trim().to_ascii_lowercase())
            .collect();
        self
    }

    /// Adds a domain or domain suffix to the hyperlink denylist.
    pub fn deny_domain(mut self, domain: impl Into<String>) -> Self {
        self.hyperlink_denylist
            .push(domain.into().trim().to_ascii_lowercase());
        self
    }

    /// Sets the maximum allowed count for a specific [`PiiCategory`].
    pub fn set_pii_threshold(mut self, category: PiiCategory, max_allowed: usize) -> Self {
        self.pii_thresholds.insert(category, max_allowed);
        self
    }

    /// Adds a case-insensitive blocked confidentiality keyword.
    pub fn with_blocked_keyword(mut self, keyword: impl Into<String>) -> Self {
        self.custom_blocked_keywords.push(keyword.into());
        self
    }

    /// Sets the maximum allowed aggregate risk score (`0..=100`).
    pub fn with_max_risk_score(mut self, max_score: u32) -> Self {
        self.max_risk_score = max_score.min(100);
        self
    }

    /// Returns the effective threshold for `category`.
    pub fn threshold_for(&self, category: PiiCategory) -> usize {
        self.pii_thresholds
            .get(&category)
            .copied()
            .unwrap_or(self.default_pii_threshold)
    }
}

fn default_malicious_domains() -> Vec<String> {
    vec![
        "bit.ly".to_string(),
        "tinyurl.com".to_string(),
        "pastebin.com".to_string(),
        "ngrok.io".to_string(),
        "evil.example".to_string(),
    ]
}

fn default_blocked_schemes() -> Vec<String> {
    vec![
        "javascript".to_string(),
        "vbscript".to_string(),
        "file".to_string(),
        "data".to_string(),
        "ms-msdt".to_string(),
        "mhtml".to_string(),
        "search-ms".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// Static Non-Executing OLE CLSID & HWP Script Risk Classifiers
// ---------------------------------------------------------------------------

/// Result of statically classifying an OLE COM CLSID or embedded binary payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OleClsidClassification {
    pub clsid: String,
    pub prog_id: String,
    pub risk_level: OleRiskLevel,
    pub location: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cve_references: Vec<String>,
}

/// Result of statically analyzing an embedded HWP script / macro / EPS stream without execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptRiskAssessment {
    pub location: String,
    pub risk_level: OleRiskLevel,
    pub score: u32,
    pub matched_indicators: Vec<String>,
    pub summary: String,
}

/// Formats a 16-byte Microsoft mixed-endian OLE CLSID into canonical `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`.
pub fn format_clsid_bytes(bytes: &[u8; 16]) -> String {
    let d1 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let d2 = u16::from_le_bytes([bytes[4], bytes[5]]);
    let d3 = u16::from_le_bytes([bytes[6], bytes[7]]);
    format!(
        "{{{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Parses a GUID string (`{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` or without braces) into
/// its 16-byte Microsoft mixed-endian OLE CLSID representation.
pub fn parse_clsid_str(s: &str) -> Option<[u8; 16]> {
    let trimmed = s.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() != 5
        || parts[0].len() != 8
        || parts[1].len() != 4
        || parts[2].len() != 4
        || parts[3].len() != 4
        || parts[4].len() != 12
    {
        return None;
    }
    let d1 = u32::from_str_radix(parts[0], 16).ok()?;
    let d2 = u16::from_str_radix(parts[1], 16).ok()?;
    let d3 = u16::from_str_radix(parts[2], 16).ok()?;
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&d1.to_le_bytes());
    out[4..6].copy_from_slice(&d2.to_le_bytes());
    out[6..8].copy_from_slice(&d3.to_le_bytes());
    out[8] = u8::from_str_radix(&parts[3][0..2], 16).ok()?;
    out[9] = u8::from_str_radix(&parts[3][2..4], 16).ok()?;
    for i in 0..6 {
        out[10 + i] = u8::from_str_radix(&parts[4][i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Statically classifies a 16-byte OLE COM CLSID by known exploit history and execution capability.
pub fn classify_ole_clsid(clsid: &[u8; 16]) -> OleClsidClassification {
    let formatted = format_clsid_bytes(clsid);
    classify_ole_clsid_str(&formatted)
}

/// Statically classifies an OLE COM CLSID string (`{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`).
pub fn classify_ole_clsid_str(clsid: &str) -> OleClsidClassification {
    let normalized = clsid
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .to_ascii_uppercase();
    let canonical = format!("{{{normalized}}}");

    let (prog_id, risk_level, reason, cves): (&str, OleRiskLevel, &str, &[&str]) =
        match normalized.as_str() {
            "0002CE02-0000-0000-C000-000000000046" => (
                "Equation.3",
                OleRiskLevel::Critical,
                "Legacy Microsoft Equation Editor 3.0 (EQNEDT32) — historic RCE exploit vector",
                &["CVE-2017-11882", "CVE-2018-0802"],
            ),
            "00000300-0000-0000-C000-000000000046"
            | "00020C01-0000-0000-C000-000000000046"
            | "F20DA720-C02F-11CE-927B-0800095AE340" => (
                "Package",
                OleRiskLevel::Critical,
                "OLE Packager object — capable of dropping and executing arbitrary payloads",
                &["CVE-2014-4114"],
            ),
            "F414C260-6AC0-11CF-B6D1-00AA00BBBB58" => (
                "JScript",
                OleRiskLevel::Critical,
                "Active Scripting JScript COM engine",
                &[],
            ),
            "B54F3741-5B07-11CF-A4B0-00AA004A55E8" => (
                "VBScript",
                OleRiskLevel::Critical,
                "Active Scripting VBScript COM engine",
                &[],
            ),
            "D27CDB6E-AE6D-11CF-96B8-444553540000" => (
                "ShockwaveFlash.ShockwaveFlash",
                OleRiskLevel::Critical,
                "Adobe Flash ActiveX control — deprecated high-risk HWP exploit vector",
                &["CVE-2018-4878"],
            ),
            "0002DF01-0000-0000-C000-000000000046" | "8856F961-340A-11D0-A96B-00C04FD705A2" => (
                "Shell.Explorer",
                OleRiskLevel::Critical,
                "Internet Explorer / WebBrowser ActiveX control",
                &["CVE-2021-40444"],
            ),
            "00021401-0000-0000-C000-000000000046" => (
                "ShellLink",
                OleRiskLevel::Critical,
                "Windows Shell Link (.LNK) COM object — arbitrary command invocation risk",
                &[],
            ),
            "00020906-0000-0000-C000-000000000046" => (
                "Word.Document",
                OleRiskLevel::Medium,
                "Embedded Microsoft Word OLE document (inspect for VBA macros / DDE)",
                &[],
            ),
            "00020820-0000-0000-C000-000000000046" | "00020830-0000-0000-C000-000000000046" => (
                "Excel.Sheet",
                OleRiskLevel::Medium,
                "Embedded Microsoft Excel OLE workbook (inspect for XLM/VBA macros)",
                &[],
            ),
            "64818D10-4F9B-11CF-86EA-00AA00B929E8" | "CF4F55F4-8F87-4D47-80BB-5808164BB3F8" => (
                "PowerPoint.Show",
                OleRiskLevel::Medium,
                "Embedded Microsoft PowerPoint OLE presentation",
                &[],
            ),
            "0003000A-0000-0000-C000-000000000046" => (
                "PBrush",
                OleRiskLevel::Low,
                "Embedded Paintbrush raster bitmap OLE object",
                &[],
            ),
            "00000000-0000-0000-0000-000000000000" => (
                "NullCLSID",
                OleRiskLevel::Low,
                "Zero/uninitialized OLE CLSID",
                &[],
            ),
            _ => (
                "Unknown.COM",
                OleRiskLevel::High,
                "Unrecognized embedded COM CLSID — fail-closed high risk",
                &[],
            ),
        };

    OleClsidClassification {
        clsid: canonical,
        prog_id: prog_id.to_string(),
        risk_level,
        location: String::new(),
        reason: reason.to_string(),
        cve_references: cves.iter().map(|s| (*s).to_string()).collect(),
    }
}

/// Statically analyzes an HWP script, JScript/VBScript macro, or PostScript/EPS payload
/// **without executing any code**, returning a deterministic [`ScriptRiskAssessment`].
pub fn classify_hwp_script(script: &str, location: &str) -> ScriptRiskAssessment {
    let lower = script.to_ascii_lowercase();
    let mut matched = Vec::new();
    let mut score = 0u32;

    // Critical indicators: shell/process execution, dynamic code eval, COM object creation
    const CRITICAL_PATTERNS: &[(&str, &str)] = &[
        ("wscript.shell", "WScript.Shell process spawner"),
        ("shellexecute", "ShellExecute command launch"),
        ("powershell", "PowerShell command execution"),
        ("cmd.exe", "cmd.exe command shell"),
        ("activexobject", "ActiveXObject COM instantiation"),
        ("createobject", "CreateObject COM instantiation"),
        ("eval(", "Dynamic eval() code execution"),
        ("new function(", "Dynamic Function() constructor"),
        ("systemdict", "PostScript/EPS systemdict operator access"),
        ("currentfile", "PostScript/EPS currentfile execution"),
        ("urldownloadtofile", "URLDownloadToFile dropper API"),
    ];

    // High indicators: network exfiltration, file/registry writes, auto-execute hooks
    const HIGH_PATTERNS: &[(&str, &str)] = &[
        ("xmlhttprequest", "XMLHttpRequest network call"),
        ("msxml2", "MSXML2 HTTP client"),
        ("winhttp", "WinHttp network client"),
        ("adodb.stream", "ADODB.Stream binary file I/O"),
        (
            "scripting.filesystemobject",
            "FileSystemObject filesystem access",
        ),
        ("regwrite", "Windows Registry write"),
        ("regread", "Windows Registry read"),
        ("ondocument_open", "Auto-exec OnDocument_Open hook"),
        ("ondocument_new", "Auto-exec OnDocument_New hook"),
        ("autoopen", "AutoOpen macro trigger"),
        ("document_open", "Document_Open macro trigger"),
        ("fetch(", "Network fetch() call"),
    ];

    // Medium indicators: Hancom HAction automation & obfuscation primitives
    const MEDIUM_PATTERNS: &[(&str, &str)] = &[
        ("haction.run", "Hancom HAction.Run automation"),
        ("haction.execute", "Hancom HAction.Execute automation"),
        ("xhwpdocuments", "Hancom XHwpDocuments scripting API"),
        ("hparameterset", "Hancom HParameterSet scripting API"),
        ("fromcharcode", "String.fromCharCode obfuscation"),
        ("unescape(", "unescape() obfuscation"),
        ("atob(", "Base64 atob() decoding"),
    ];

    let mut has_critical = false;
    let mut has_high = false;
    let mut has_medium = false;

    for &(pat, label) in CRITICAL_PATTERNS {
        if lower.contains(pat) {
            has_critical = true;
            score = score.saturating_add(45);
            matched.push(label.to_string());
        }
    }
    for &(pat, label) in HIGH_PATTERNS {
        if lower.contains(pat) {
            has_high = true;
            score = score.saturating_add(25);
            matched.push(label.to_string());
        }
    }
    for &(pat, label) in MEDIUM_PATTERNS {
        if lower.contains(pat) {
            has_medium = true;
            score = score.saturating_add(12);
            matched.push(label.to_string());
        }
    }

    // Heuristic obfuscation boost: long hex/unicode escape sequences
    let hex_escapes = lower.matches("\\x").count() + lower.matches("\\u00").count();
    if hex_escapes >= 8 {
        has_high = true;
        score = score.saturating_add(20);
        matched.push(format!(
            "Heavy character escape obfuscation ({hex_escapes} escapes)"
        ));
    }

    score = score.min(100);
    let risk_level = if has_critical || score >= 70 {
        OleRiskLevel::Critical
    } else if has_high || score >= 40 {
        OleRiskLevel::High
    } else if has_medium || score >= 15 {
        OleRiskLevel::Medium
    } else if !script.trim().is_empty() {
        OleRiskLevel::Low
    } else {
        OleRiskLevel::Safe
    };

    let summary = if matched.is_empty() {
        "No dangerous script APIs detected".to_string()
    } else {
        format!(
            "{:?} script risk (score={score}/100): {}",
            risk_level,
            matched.join(", ")
        )
    };

    ScriptRiskAssessment {
        location: location.to_string(),
        risk_level,
        score,
        matched_indicators: matched,
        summary,
    }
}

// ---------------------------------------------------------------------------
// Compliance Certificate & Evaluation Engine
// ---------------------------------------------------------------------------

/// Audit record for an individual hyperlink discovered in a document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HyperlinkAudit {
    pub location: String,
    pub url: String,
    pub scheme: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Pass/fail status of a single policy gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpGateResult {
    pub gate: DlpGateKind,
    pub passed: bool,
    pub finding_count: usize,
    pub detail: String,
}

/// Specific policy violation recorded in a [`DlpComplianceCertificate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpViolation {
    pub gate: DlpGateKind,
    pub severity: ThreatSeverity,
    pub location: String,
    pub message: String,
    pub evidence: String,
}

/// Structured, tamper-evident JSON Compliance Certificate emitted by the DLP policy engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlpComplianceCertificate {
    pub certificate_version: String,
    pub certificate_id: String,
    pub issued_at: String,
    pub logical_tick: u64,
    pub policy_name: String,
    pub policy_preset: DlpPreset,
    pub document_title: String,
    pub document_author: String,
    pub document_digest_sha256: String,
    pub passed: bool,
    pub verdict: DlpVerdict,
    pub risk_score: u32,
    pub gates: Vec<DlpGateResult>,
    pub violations: Vec<DlpViolation>,
    pub pii_counts: BTreeMap<PiiCategory, usize>,
    pub hyperlink_audits: Vec<HyperlinkAudit>,
    pub script_assessments: Vec<ScriptRiskAssessment>,
    pub ole_classifications: Vec<OleClsidClassification>,
    pub certificate_sha256: String,
}

impl DlpComplianceCertificate {
    /// Serializes this certificate to pretty-printed JSON.
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("DLP certificate JSON error: {e}")))
    }

    /// Serializes this certificate to compact single-line JSON.
    pub fn to_compact_json(&self) -> Result<String> {
        serde_json::to_string(self)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("DLP certificate JSON error: {e}")))
    }

    /// Recomputes the canonical SHA-256 seal over the certificate body and verifies it matches `certificate_sha256`.
    pub fn verify_integrity(&self) -> bool {
        self.certificate_sha256 == compute_certificate_seal(self)
    }
}

/// Convenience evaluator using a default deterministic [`LogicalClock`].
pub fn evaluate_dlp(doc: &Document, policy: &DlpPolicy) -> DlpComplianceCertificate {
    let mut clock = LogicalClock::default();
    evaluate_dlp_policy(doc, policy, &mut clock)
}

/// Evaluates `doc` against `policy` using an injectable WASM-safe [`WorkflowClock`],
/// returning a sealed [`DlpComplianceCertificate`].
pub fn evaluate_dlp_policy(
    doc: &Document,
    policy: &DlpPolicy,
    clock: &mut dyn WorkflowClock,
) -> DlpComplianceCertificate {
    evaluate_internal(doc, None, policy, clock)
}

/// Evaluates a complete [`DocumentLossless`] envelope (including lossless `OleObject` CLSIDs,
/// `RichInlineControl::Hyperlink`, `RichBinDataItem`, and `HiddenComment`) against `policy`.
pub fn evaluate_dlp_policy_lossless(
    lossless: &DocumentLossless,
    policy: &DlpPolicy,
    clock: &mut dyn WorkflowClock,
) -> DlpComplianceCertificate {
    evaluate_internal(&lossless.document, Some(lossless), policy, clock)
}

fn evaluate_internal(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    policy: &DlpPolicy,
    clock: &mut dyn WorkflowClock,
) -> DlpComplianceCertificate {
    let issued_at = clock.timestamp();
    let logical_tick = clock.current_tick();

    // 1. Run core threat & PII scanner from `document_core::security`
    let threat_report = security::scan_threats(doc);

    let mut violations = Vec::new();
    let mut gates = Vec::new();

    // 2. Hyperlink allowlist/denylist & URI scheme gate
    let hyperlink_audits = audit_all_hyperlinks(doc, lossless, policy);
    let failed_links: Vec<&HyperlinkAudit> =
        hyperlink_audits.iter().filter(|a| !a.allowed).collect();
    for bad in &failed_links {
        violations.push(DlpViolation {
            gate: DlpGateKind::HyperlinkPolicy,
            severity: if policy.blocked_uri_schemes.iter().any(|s| s == &bad.scheme) {
                ThreatSeverity::Critical
            } else {
                ThreatSeverity::High
            },
            location: bad.location.clone(),
            message: bad
                .reason
                .clone()
                .unwrap_or_else(|| "Hyperlink violates domain policy".to_string()),
            evidence: bad.url.clone(),
        });
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::HyperlinkPolicy,
        passed: failed_links.is_empty(),
        finding_count: failed_links.len(),
        detail: if failed_links.is_empty() {
            format!(
                "All {} hyperlink(s) passed domain/scheme policy",
                hyperlink_audits.len()
            )
        } else {
            format!(
                "{} of {} hyperlink(s) blocked by domain/scheme policy",
                failed_links.len(),
                hyperlink_audits.len()
            )
        },
    });

    // 3. Per-category PII thresholds gate
    let mut pii_counts: BTreeMap<PiiCategory, usize> = BTreeMap::new();
    for m in &threat_report.pii_matches {
        *pii_counts.entry(PiiCategory::from(m.kind)).or_insert(0) += 1;
    }
    let mut pii_over_limit = 0usize;
    for (&cat, &count) in &pii_counts {
        let max_allowed = policy.threshold_for(cat);
        if count > max_allowed {
            pii_over_limit += 1;
            violations.push(DlpViolation {
                gate: DlpGateKind::PiiThresholds,
                severity: match cat {
                    PiiCategory::KoreanRrn | PiiCategory::CreditCard | PiiCategory::Iban => {
                        ThreatSeverity::Critical
                    }
                    _ => ThreatSeverity::High,
                },
                location: format!("pii:{cat:?}"),
                message: format!(
                    "PII category {cat:?} count ({count}) exceeds threshold ({max_allowed})"
                ),
                evidence: format!("count={count}, threshold={max_allowed}"),
            });
        }
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::PiiThresholds,
        passed: pii_over_limit == 0,
        finding_count: pii_over_limit,
        detail: if pii_over_limit == 0 {
            format!(
                "All PII categories within configured thresholds (total matches: {})",
                threat_report.pii_matches.len()
            )
        } else {
            format!("{pii_over_limit} PII category threshold(s) exceeded")
        },
    });

    // 4. Hidden text, Prompt Injection, BiDi Trojan, Unicode Steganography gates
    let hidden_findings: Vec<_> = threat_report
        .findings
        .iter()
        .filter(|f| f.category == ThreatCategory::HiddenText)
        .collect();
    if policy.fail_on_hidden_text {
        for f in &hidden_findings {
            violations.push(DlpViolation {
                gate: DlpGateKind::HiddenText,
                severity: f.severity,
                location: f.location.clone(),
                message: f.description.clone(),
                evidence: f.evidence.clone(),
            });
        }
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::HiddenText,
        passed: !policy.fail_on_hidden_text || hidden_findings.is_empty(),
        finding_count: hidden_findings.len(),
        detail: if hidden_findings.is_empty() {
            "No hidden text detected".to_string()
        } else {
            format!("{} hidden text finding(s) detected", hidden_findings.len())
        },
    });

    let pi_findings: Vec<_> = threat_report
        .findings
        .iter()
        .filter(|f| f.category == ThreatCategory::PromptInjection)
        .collect();
    if policy.fail_on_prompt_injection {
        for f in &pi_findings {
            violations.push(DlpViolation {
                gate: DlpGateKind::PromptInjection,
                severity: f.severity,
                location: f.location.clone(),
                message: f.description.clone(),
                evidence: f.evidence.clone(),
            });
        }
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::PromptInjection,
        passed: !policy.fail_on_prompt_injection || pi_findings.is_empty(),
        finding_count: pi_findings.len(),
        detail: if pi_findings.is_empty() {
            "No prompt-injection indicators detected".to_string()
        } else {
            format!("{} prompt-injection finding(s) detected", pi_findings.len())
        },
    });

    let bidi_findings: Vec<_> = threat_report
        .findings
        .iter()
        .filter(|f| f.category == ThreatCategory::UnicodeBidi)
        .collect();
    if policy.fail_on_bidi_trojan {
        for f in &bidi_findings {
            violations.push(DlpViolation {
                gate: DlpGateKind::UnicodeBidi,
                severity: f.severity,
                location: f.location.clone(),
                message: f.description.clone(),
                evidence: f.evidence.clone(),
            });
        }
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::UnicodeBidi,
        passed: !policy.fail_on_bidi_trojan || bidi_findings.is_empty(),
        finding_count: bidi_findings.len(),
        detail: if bidi_findings.is_empty() {
            "No BiDi trojan control characters detected".to_string()
        } else {
            format!("{} BiDi trojan finding(s) detected", bidi_findings.len())
        },
    });

    let stego_findings: Vec<_> = threat_report
        .findings
        .iter()
        .filter(|f| f.category == ThreatCategory::UnicodeSteganography)
        .collect();
    if policy.fail_on_steganography {
        for f in &stego_findings {
            violations.push(DlpViolation {
                gate: DlpGateKind::UnicodeSteganography,
                severity: f.severity,
                location: f.location.clone(),
                message: f.description.clone(),
                evidence: f.evidence.clone(),
            });
        }
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::UnicodeSteganography,
        passed: !policy.fail_on_steganography || stego_findings.is_empty(),
        finding_count: stego_findings.len(),
        detail: if stego_findings.is_empty() {
            "No zero-width/tag steganography detected".to_string()
        } else {
            format!("{} steganography finding(s) detected", stego_findings.len())
        },
    });

    // 5. Static non-executing HWP script & OLE CLSID inspection
    let (script_assessments, ole_classifications) = inspect_scripts_and_ole(doc, lossless);

    let bad_scripts: Vec<&ScriptRiskAssessment> = script_assessments
        .iter()
        .filter(|s| {
            (policy.fail_on_embedded_script && s.risk_level > OleRiskLevel::Safe)
                || s.risk_level > policy.max_ole_risk
        })
        .collect();
    for sc in &bad_scripts {
        violations.push(DlpViolation {
            gate: DlpGateKind::EmbeddedScripts,
            severity: ole_risk_to_severity(sc.risk_level),
            location: sc.location.clone(),
            message: sc.summary.clone(),
            evidence: sc.matched_indicators.join("; "),
        });
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::EmbeddedScripts,
        passed: bad_scripts.is_empty(),
        finding_count: bad_scripts.len(),
        detail: if bad_scripts.is_empty() {
            "No policy-violating embedded scripts detected".to_string()
        } else {
            format!("{} embedded script payload(s) blocked", bad_scripts.len())
        },
    });

    let bad_ole: Vec<&OleClsidClassification> = ole_classifications
        .iter()
        .filter(|o| o.risk_level > policy.max_ole_risk)
        .collect();
    for ole in &bad_ole {
        violations.push(DlpViolation {
            gate: DlpGateKind::OleObjects,
            severity: ole_risk_to_severity(ole.risk_level),
            location: ole.location.clone(),
            message: format!(
                "OLE object {} ({}) blocked: {}",
                ole.prog_id, ole.clsid, ole.reason
            ),
            evidence: if ole.cve_references.is_empty() {
                ole.clsid.clone()
            } else {
                format!("{} [{}]", ole.clsid, ole.cve_references.join(", "))
            },
        });
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::OleObjects,
        passed: bad_ole.is_empty(),
        finding_count: bad_ole.len(),
        detail: if bad_ole.is_empty() {
            format!(
                "All {} OLE object(s) within max risk tier ({:?})",
                ole_classifications.len(),
                policy.max_ole_risk
            )
        } else {
            format!(
                "{} OLE object(s) exceed max risk tier ({:?})",
                bad_ole.len(),
                policy.max_ole_risk
            )
        },
    });

    // 6. Blocked confidentiality keywords gate
    let keyword_hits = scan_blocked_keywords(doc, &policy.custom_blocked_keywords);
    for (loc, kw) in &keyword_hits {
        violations.push(DlpViolation {
            gate: DlpGateKind::BlockedKeywords,
            severity: ThreatSeverity::High,
            location: loc.clone(),
            message: format!("Blocked classification keyword detected: '{kw}'"),
            evidence: kw.clone(),
        });
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::BlockedKeywords,
        passed: keyword_hits.is_empty(),
        finding_count: keyword_hits.len(),
        detail: if keyword_hits.is_empty() {
            "No blocked classification keywords found".to_string()
        } else {
            format!("{} blocked keyword occurrence(s) found", keyword_hits.len())
        },
    });

    // 7. Unaccepted track changes gate
    let pending_changes = list_changes(doc);
    let tc_failed = policy.fail_on_unaccepted_track_changes && !pending_changes.is_empty();
    if tc_failed {
        violations.push(DlpViolation {
            gate: DlpGateKind::TrackChanges,
            severity: ThreatSeverity::Medium,
            location: "document:track_changes".to_string(),
            message: format!(
                "{} unaccepted track change(s) remain in document",
                pending_changes.len()
            ),
            evidence: format!("count={}", pending_changes.len()),
        });
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::TrackChanges,
        passed: !tc_failed,
        finding_count: pending_changes.len(),
        detail: if pending_changes.is_empty() {
            "No unaccepted track changes".to_string()
        } else {
            format!(
                "{} unaccepted track change(s) present",
                pending_changes.len()
            )
        },
    });

    // 8. Overall risk score gate
    let extra_risk: u32 = failed_links.len() as u32 * 20
        + bad_scripts
            .iter()
            .map(|s| s.risk_level.weight())
            .sum::<u32>()
        + bad_ole.iter().map(|o| o.risk_level.weight()).sum::<u32>()
        + keyword_hits.len() as u32 * 15;
    let total_risk_score = threat_report.risk_score.saturating_add(extra_risk).min(100);
    let score_passed = total_risk_score <= policy.max_risk_score;
    if !score_passed {
        violations.push(DlpViolation {
            gate: DlpGateKind::OverallRiskScore,
            severity: ThreatSeverity::High,
            location: "document:risk_score".to_string(),
            message: format!(
                "Aggregate risk score ({total_risk_score}/100) exceeds policy limit ({}/100)",
                policy.max_risk_score
            ),
            evidence: format!(
                "risk_score={total_risk_score}, max={}",
                policy.max_risk_score
            ),
        });
    }
    gates.push(DlpGateResult {
        gate: DlpGateKind::OverallRiskScore,
        passed: score_passed,
        finding_count: usize::from(!score_passed),
        detail: format!(
            "Risk score {total_risk_score}/100 (policy max: {}/100)",
            policy.max_risk_score
        ),
    });

    let all_gates_passed = gates.iter().all(|g| g.passed);
    let has_warnings = !threat_report.findings.is_empty()
        || !script_assessments.is_empty()
        || !ole_classifications.is_empty();
    let verdict = if !all_gates_passed {
        DlpVerdict::Fail
    } else if has_warnings {
        DlpVerdict::PassWithWarnings
    } else {
        DlpVerdict::Pass
    };

    let doc_digest = compute_document_digest_hex(doc);
    let cert_id_input = format!("DLPID|{}|{}|{}", doc_digest, policy.name, logical_tick);
    let cert_id_hex = to_hex(&sha256_digest(cert_id_input.as_bytes()));
    let certificate_id = format!("DLP-{}", cert_id_hex[..16].to_ascii_uppercase());

    let mut cert = DlpComplianceCertificate {
        certificate_version: "1.0".to_string(),
        certificate_id,
        issued_at,
        logical_tick,
        policy_name: policy.name.clone(),
        policy_preset: policy.preset,
        document_title: doc.summary.title.clone(),
        document_author: doc.summary.author.clone(),
        document_digest_sha256: doc_digest,
        passed: all_gates_passed,
        verdict,
        risk_score: total_risk_score,
        gates,
        violations,
        pii_counts,
        hyperlink_audits,
        script_assessments,
        ole_classifications,
        certificate_sha256: String::new(),
    };
    cert.certificate_sha256 = compute_certificate_seal(&cert);
    cert
}

// ---------------------------------------------------------------------------
// Internal Auditing & Static Inspection Helpers
// ---------------------------------------------------------------------------

fn ole_risk_to_severity(r: OleRiskLevel) -> ThreatSeverity {
    match r {
        OleRiskLevel::Safe => ThreatSeverity::Info,
        OleRiskLevel::Low => ThreatSeverity::Low,
        OleRiskLevel::Medium => ThreatSeverity::Medium,
        OleRiskLevel::High => ThreatSeverity::High,
        OleRiskLevel::Critical => ThreatSeverity::Critical,
    }
}

fn audit_all_hyperlinks(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    policy: &DlpPolicy,
) -> Vec<HyperlinkAudit> {
    let mut audits = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            audit_hyperlinks_in_para(p, &format!("s{s_idx}:p{p_idx}"), policy, &mut audits);
        }
        for (h_idx, h) in sec.headers.iter().enumerate() {
            for (p_idx, p) in h.paragraphs.iter().enumerate() {
                audit_hyperlinks_in_para(
                    p,
                    &format!("s{s_idx}:header{h_idx}:p{p_idx}"),
                    policy,
                    &mut audits,
                );
            }
        }
        for (f_idx, f) in sec.footers.iter().enumerate() {
            for (p_idx, p) in f.paragraphs.iter().enumerate() {
                audit_hyperlinks_in_para(
                    p,
                    &format!("s{s_idx}:footer{f_idx}:p{p_idx}"),
                    policy,
                    &mut audits,
                );
            }
        }
    }

    if let Some(ll) = lossless {
        for ((s_idx, p_idx), p_ext) in &ll.paragraph_exts {
            for (c_idx, rc) in p_ext.rich_controls.iter().enumerate() {
                if let RichInlineControl::Hyperlink(hlk) = rc {
                    audits.push(audit_url(
                        &hlk.url,
                        &format!("lossless:s{s_idx}:p{p_idx}:rc{c_idx}"),
                        policy,
                    ));
                }
            }
        }
    }

    audits
}

fn audit_hyperlinks_in_para(
    p: &Paragraph,
    loc: &str,
    policy: &DlpPolicy,
    out: &mut Vec<HyperlinkAudit>,
) {
    for (r_idx, run) in p.runs.iter().enumerate() {
        match &run.control {
            Some(InlineControl::Field(f)) if f.kind == FieldKind::Hyperlink => {
                let raw = if !f.command.trim().is_empty() {
                    f.command.trim()
                } else {
                    f.name.trim()
                };
                if !raw.is_empty() && !raw.starts_with('#') && !raw.starts_with("bookmark:") {
                    out.push(audit_url(raw, &format!("{loc}:r{r_idx}"), policy));
                }
            }
            Some(InlineControl::Table(tbl)) => {
                for (ri, row) in tbl.rows.iter().enumerate() {
                    for cell in &row.cells {
                        for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                            audit_hyperlinks_in_para(
                                cp,
                                &format!("{loc}:r{r_idx}:tbl:r{ri}c{}:p{cpi}", cell.col),
                                policy,
                                out,
                            );
                        }
                    }
                }
            }
            Some(InlineControl::TextBox(tb)) => {
                for (cpi, cp) in tb.paragraphs.iter().enumerate() {
                    audit_hyperlinks_in_para(cp, &format!("{loc}:r{r_idx}:tb:p{cpi}"), policy, out);
                }
            }
            Some(InlineControl::Shape(sh)) => {
                for (cpi, cp) in sh.paragraphs.iter().enumerate() {
                    audit_hyperlinks_in_para(cp, &format!("{loc}:r{r_idx}:sh:p{cpi}"), policy, out);
                }
            }
            Some(InlineControl::Footnote(fn_obj)) => {
                for (cpi, cp) in fn_obj.paragraphs.iter().enumerate() {
                    audit_hyperlinks_in_para(
                        cp,
                        &format!("{loc}:r{r_idx}:note{}:p{cpi}", fn_obj.number),
                        policy,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

fn audit_url(raw_url: &str, location: &str, policy: &DlpPolicy) -> HyperlinkAudit {
    let trimmed = raw_url.trim();
    let (scheme, host) = extract_scheme_and_host(trimmed);

    // 1. Blocked URI scheme gate
    if !scheme.is_empty()
        && policy
            .blocked_uri_schemes
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&scheme))
    {
        return HyperlinkAudit {
            location: location.to_string(),
            url: trimmed.to_string(),
            scheme: scheme.clone(),
            host,
            allowed: false,
            reason: Some(format!("Blocked URI scheme '{scheme}:'")),
        };
    }

    // 2. Denylist check
    if let Some(ref h) = host {
        for denied in &policy.hyperlink_denylist {
            if domain_matches(h, denied) {
                return HyperlinkAudit {
                    location: location.to_string(),
                    url: trimmed.to_string(),
                    scheme,
                    host: Some(h.clone()),
                    allowed: false,
                    reason: Some(format!("Domain '{h}' matched denylist rule '{denied}'")),
                };
            }
        }

        // 3. Allowlist check (when non-empty)
        if !policy.hyperlink_allowlist.is_empty()
            && !policy
                .hyperlink_allowlist
                .iter()
                .any(|allowed| domain_matches(h, allowed))
        {
            return HyperlinkAudit {
                location: location.to_string(),
                url: trimmed.to_string(),
                scheme,
                host: Some(h.clone()),
                allowed: false,
                reason: Some(format!(
                    "Domain '{h}' is not in policy allowlist [{}]",
                    policy.hyperlink_allowlist.join(", ")
                )),
            };
        }
    }

    HyperlinkAudit {
        location: location.to_string(),
        url: trimmed.to_string(),
        scheme,
        host,
        allowed: true,
        reason: None,
    }
}

fn extract_scheme_and_host(url: &str) -> (String, Option<String>) {
    let Some(colon_idx) = url.find(':') else {
        return (String::new(), None);
    };
    let scheme = url[..colon_idx].trim().to_ascii_lowercase();
    let after_colon = &url[colon_idx + 1..];

    if scheme == "mailto" {
        let host = after_colon
            .split('?')
            .next()
            .and_then(|addr| addr.rsplit_once('@'))
            .map(|(_, dom)| dom.trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty());
        return (scheme, host);
    }

    if let Some(rest) = after_colon.strip_prefix("//") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let without_userinfo = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host_part = if without_userinfo.starts_with('[') {
            without_userinfo
                .split(']')
                .next()
                .map(|s| s.trim_start_matches('['))
                .unwrap_or("")
        } else {
            without_userinfo.split(':').next().unwrap_or("")
        };
        let normalized = host_part.trim().trim_end_matches('.').to_ascii_lowercase();
        let host = if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        };
        return (scheme, host);
    }

    (scheme, None)
}

fn domain_matches(host: &str, rule: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let r = rule
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if r.is_empty() {
        return false;
    }
    h == r || h.ends_with(&format!(".{r}"))
}

fn inspect_scripts_and_ole(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
) -> (Vec<ScriptRiskAssessment>, Vec<OleClsidClassification>) {
    let mut scripts = Vec::new();
    let mut oles = Vec::new();

    // 1. Inspect unsupported_elements for embedded scripts, macros, or OLE CLSIDs
    for (idx, elem) in doc.unsupported_elements.iter().enumerate() {
        let lower = elem.to_ascii_lowercase();
        let loc = format!("unsupported_elements[{idx}]");
        if lower.contains("script") || lower.contains("macro") || lower.contains("vba") {
            let mut assessment = classify_hwp_script(elem, &loc);
            if assessment.risk_level < OleRiskLevel::High {
                assessment.risk_level = OleRiskLevel::High;
                assessment.score = assessment.score.max(50);
                assessment
                    .matched_indicators
                    .push("Embedded script/macro stream declaration".to_string());
                assessment.summary = format!(
                    "High script risk: embedded script/macro element '{}'",
                    elem.chars().take(80).collect::<String>()
                );
            }
            scripts.push(assessment);
        }
        if let Some(clsid_str) = find_clsid_in_text(elem) {
            let mut cls = classify_ole_clsid_str(&clsid_str);
            cls.location = loc.clone();
            oles.push(cls);
        } else if lower.contains("ole") || lower.contains("activex") {
            oles.push(OleClsidClassification {
                clsid: "{UNKNOWN-OLE}".to_string(),
                prog_id: "Embedded.OLE".to_string(),
                risk_level: OleRiskLevel::High,
                location: loc,
                reason: format!("Embedded OLE/ActiveX element detected: {elem}"),
                cve_references: Vec::new(),
            });
        }
    }

    // 2. Inspect BinData items statically (never executing!)
    for bin in &doc.doc_info.bin_data {
        let ext = bin.ext.trim().to_ascii_lowercase();
        let loc = format!("bin_data:{}({})", bin.id, bin.name);

        let is_script_ext = matches!(
            ext.as_str(),
            "js" | "jse" | "vbs" | "vbe" | "ps1" | "bat" | "cmd" | "hta" | "eps" | "ps" | "wsf"
        );
        let is_eps_magic = bin.data.starts_with(b"%!PS");
        if is_script_ext || is_eps_magic {
            let text = String::from_utf8_lossy(&bin.data);
            let mut assessment = classify_hwp_script(&text, &loc);
            if is_script_ext && assessment.risk_level < OleRiskLevel::High {
                assessment.risk_level = OleRiskLevel::High;
                assessment.score = assessment.score.max(45);
                assessment
                    .matched_indicators
                    .push(format!("Executable script BinData extension '.{ext}'"));
                assessment.summary = format!("High script risk in BinData (.{ext})");
            }
            scripts.push(assessment);
        }

        // Check OLE Compound File Binary (CFB) magic `D0 CF 11 E0 A1 B1 1A E1`, PE `MZ`, ELF, Flash
        let is_cfb = bin
            .data
            .starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        let is_exec = bin.data.starts_with(b"MZ")
            || bin.data.starts_with(b"\x7fELF")
            || matches!(ext.as_str(), "exe" | "dll" | "scr" | "msi" | "com");
        let is_flash = bin.data.starts_with(b"FWS") || bin.data.starts_with(b"CWS") || ext == "swf";

        if is_exec {
            oles.push(OleClsidClassification {
                clsid: "{EXECUTABLE-PAYLOAD}".to_string(),
                prog_id: format!("Binary.{ext}"),
                risk_level: OleRiskLevel::Critical,
                location: loc.clone(),
                reason: "Native executable binary payload embedded in BinData".to_string(),
                cve_references: Vec::new(),
            });
        } else if is_flash {
            let mut cls = classify_ole_clsid_str("D27CDB6E-AE6D-11CF-96B8-444553540000");
            cls.location = loc.clone();
            oles.push(cls);
        } else if is_cfb || ext == "ole" {
            // Check if a known 16-byte CLSID appears in the CFB directory or root entry
            let detected = scan_cfb_for_known_clsid(&bin.data);
            let mut cls = if let Some(found) = detected {
                classify_ole_clsid(&found)
            } else {
                OleClsidClassification {
                    clsid: "{CFB-OLE-STREAM}".to_string(),
                    prog_id: "OLE.CompoundDocument".to_string(),
                    risk_level: OleRiskLevel::High,
                    location: String::new(),
                    reason: "Embedded OLE Compound File Binary stream in BinData".to_string(),
                    cve_references: Vec::new(),
                }
            };
            cls.location = loc.clone();
            oles.push(cls);
        }
    }

    // 3. Inspect lossless `OleObject` CLSIDs inside `DocumentLossless`
    if let Some(ll) = lossless {
        for ((s_idx, p_idx), p_ext) in &ll.paragraph_exts {
            for (c_idx, rc) in p_ext.rich_controls.iter().enumerate() {
                if let RichInlineControl::Shape(sh) = rc
                    && let DrawingGeometry::Ole(ole) = &sh.geometry
                {
                    let mut cls = match &ole.root_clsid {
                        Some(bytes) => classify_ole_clsid(bytes),
                        None => OleClsidClassification {
                            clsid: "{UNSPECIFIED-OLE}".to_string(),
                            prog_id: "OLE.Object".to_string(),
                            risk_level: OleRiskLevel::High,
                            location: String::new(),
                            reason: "Embedded OLE shape without root CLSID metadata".to_string(),
                            cve_references: Vec::new(),
                        },
                    };
                    cls.location = format!("lossless:s{s_idx}:p{p_idx}:rc{c_idx}:ole");
                    oles.push(cls);
                }
            }
        }
    }

    (scripts, oles)
}

fn find_clsid_in_text(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    for i in 0..=bytes.len() - 36 {
        let candidate = &text[i..i + 36];
        if candidate.is_ascii() && parse_clsid_str(candidate).is_some() {
            return Some(format!("{{{}}}", candidate.to_ascii_uppercase()));
        }
    }
    None
}

fn scan_cfb_for_known_clsid(data: &[u8]) -> Option<[u8; 16]> {
    const KNOWN: &[&str] = &[
        "0002CE02-0000-0000-C000-000000000046",
        "00000300-0000-0000-C000-000000000046",
        "00020C01-0000-0000-C000-000000000046",
        "F20DA720-C02F-11CE-927B-0800095AE340",
        "F414C260-6AC0-11CF-B6D1-00AA00BBBB58",
        "B54F3741-5B07-11CF-A4B0-00AA004A55E8",
        "D27CDB6E-AE6D-11CF-96B8-444553540000",
        "0002DF01-0000-0000-C000-000000000046",
        "8856F961-340A-11D0-A96B-00C04FD705A2",
        "00021401-0000-0000-C000-000000000046",
        "00020906-0000-0000-C000-000000000046",
        "00020820-0000-0000-C000-000000000046",
        "0003000A-0000-0000-C000-000000000046",
    ];
    for guid in KNOWN {
        if let Some(needle) = parse_clsid_str(guid)
            && data.windows(16).any(|w| w == needle)
        {
            return Some(needle);
        }
    }
    None
}

fn scan_blocked_keywords(doc: &Document, keywords: &[String]) -> Vec<(String, String)> {
    if keywords.is_empty() {
        return Vec::new();
    }
    let lowered_kws: Vec<(&str, String)> = keywords
        .iter()
        .filter(|k| !k.trim().is_empty())
        .map(|k| (k.as_str(), k.to_lowercase()))
        .collect();
    if lowered_kws.is_empty() {
        return Vec::new();
    }

    let mut hits = Vec::new();
    for (field, val) in [
        ("summary.title", &doc.summary.title),
        ("summary.subject", &doc.summary.subject),
        ("summary.keywords", &doc.summary.keywords),
    ] {
        let lower = val.to_lowercase();
        for &(orig, ref kw_l) in &lowered_kws {
            if lower.contains(kw_l.as_str()) {
                hits.push((field.to_string(), orig.to_string()));
            }
        }
    }

    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            scan_keywords_in_para(p, &format!("s{s_idx}:p{p_idx}"), &lowered_kws, &mut hits);
        }
        for (h_idx, h) in sec.headers.iter().enumerate() {
            for (p_idx, p) in h.paragraphs.iter().enumerate() {
                scan_keywords_in_para(
                    p,
                    &format!("s{s_idx}:header{h_idx}:p{p_idx}"),
                    &lowered_kws,
                    &mut hits,
                );
            }
        }
        for (f_idx, f) in sec.footers.iter().enumerate() {
            for (p_idx, p) in f.paragraphs.iter().enumerate() {
                scan_keywords_in_para(
                    p,
                    &format!("s{s_idx}:footer{f_idx}:p{p_idx}"),
                    &lowered_kws,
                    &mut hits,
                );
            }
        }
    }
    hits
}

fn scan_keywords_in_para(
    p: &Paragraph,
    loc: &str,
    lowered_kws: &[(&str, String)],
    hits: &mut Vec<(String, String)>,
) {
    let text_lower = p.plain_text().to_lowercase();
    for &(orig, ref kw_l) in lowered_kws {
        if text_lower.contains(kw_l.as_str()) {
            hits.push((loc.to_string(), orig.to_string()));
        }
    }
    for (r_idx, run) in p.runs.iter().enumerate() {
        if let Some(InlineControl::Table(tbl)) = &run.control {
            for (ri, row) in tbl.rows.iter().enumerate() {
                for cell in &row.cells {
                    for (cpi, cp) in cell.paragraphs.iter().enumerate() {
                        scan_keywords_in_para(
                            cp,
                            &format!("{loc}:r{r_idx}:tbl:r{ri}c{}:p{cpi}", cell.col),
                            lowered_kws,
                            hits,
                        );
                    }
                }
            }
        }
    }
}

fn compute_document_digest_hex(doc: &Document) -> String {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"HWDLP_DOC\x01");
    for s in [
        &doc.summary.title,
        &doc.summary.author,
        &doc.summary.subject,
        &doc.summary.keywords,
    ] {
        buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
        buf.extend_from_slice(s.as_bytes());
    }
    for sec in &doc.sections {
        buf.extend_from_slice(&(sec.paragraphs.len() as u64).to_le_bytes());
        for p in &sec.paragraphs {
            let txt = p.plain_text();
            buf.extend_from_slice(&(txt.len() as u64).to_le_bytes());
            buf.extend_from_slice(txt.as_bytes());
            for tbl in p.tables() {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        let ct = cell.plain_text();
                        buf.extend_from_slice(&(ct.len() as u64).to_le_bytes());
                        buf.extend_from_slice(ct.as_bytes());
                    }
                }
            }
        }
    }
    for bin in &doc.doc_info.bin_data {
        buf.extend_from_slice(&(bin.data.len() as u64).to_le_bytes());
        buf.extend_from_slice(&bin.data);
    }
    to_hex(&sha256_digest(&buf))
}

fn compute_certificate_seal(cert: &DlpComplianceCertificate) -> String {
    let mut clone = cert.clone();
    clone.certificate_sha256.clear();
    let payload = serde_json::to_vec(&clone).unwrap_or_default();
    let mut buf = Vec::with_capacity(11 + payload.len());
    buf.extend_from_slice(b"HWDLP_CERT\x01");
    buf.extend_from_slice(&payload);
    to_hex(&sha256_digest(&buf))
}

fn to_hex(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

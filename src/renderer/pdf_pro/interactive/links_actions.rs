//! Complete PDF 1.7 / 2.0 Actions & Link Annotations Engine (ISO 32000-1 §12.5.6.5 & §12.6).
//!
//! Capabilities:
//! - `/GoTo` internal page & named destination jumps
//! - `/URI` external web links with strict RFC 3986 sanitizer, scheme allowlist, and automatic
//!   UTF-8 percent-encoding for Korean/CJK IRIs
//! - `/GoToR` remote cross-document jumps with 0-based page destinations, named destinations,
//!   and `/NewWindow` preference
//! - `/Named` standard navigation actions (`NextPage`, `PrevPage`, `FirstPage`, `LastPage`)
//! - `/Launch` safety-blocked validator (`LaunchPolicy::DenyAll` default; strict executable,
//!   path-traversal, UNC, and shell-metacharacter blocking)
//! - `/Next` action chaining
//! - Multi-rect `/QuadPoints` wrapped-line hyperlink hit regions (`8 * N` vertices + tight `/Rect`)
//! - Bidirectional footnote ↔ back-reference link pairs (same-page footnotes & cross-page endnotes)
//! - Automatic extraction from clean-room [`Document`] `FieldKind::Hyperlink` & `InlineControl::Footnote`
//! - Full round-trip parser ([`parse_links_from_pdf`]) verifying every emitted link annotation.

use super::{
    DEFAULT_A4_HEIGHT_PT, PdfDestination, PdfRect, PdfRgbColor, build_page_id_to_index,
    encode_pdf_text_bytes, pdf_obj_as_bool, sanitize_coord,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, FieldKind, InlineControl};
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::advanced::collect_page_object_ids;
use crate::renderer::pdf_pro::{PdfObjectWriter, serialize_pdf_obj};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

/// Default PDF annotation flag bit (`Print = 4`) per ISO 32000-1 Table 165.
pub const LINK_FLAG_PRINT: u32 = 1 << 2;

/// Standard ISO 32000-1 §12.6.4.11 `/Named` PDF actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NamedAction {
    /// Go to the next page of the document (`/NextPage`).
    NextPage,
    /// Go to the previous page of the document (`/PrevPage`).
    PrevPage,
    /// Go to the first page of the document (`/FirstPage`).
    FirstPage,
    /// Go to the last page of the document (`/LastPage`).
    LastPage,
    /// Viewer extension: navigate backward in view history (`/GoBack`).
    GoBack,
    /// Viewer extension: navigate forward in view history (`/GoForward`).
    GoForward,
    /// Viewer extension: open find dialog (`/Find`).
    Find,
    /// Viewer extension: open print dialog (`/Print`).
    Print,
}

impl NamedAction {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::NextPage => "NextPage",
            Self::PrevPage => "PrevPage",
            Self::FirstPage => "FirstPage",
            Self::LastPage => "LastPage",
            Self::GoBack => "GoBack",
            Self::GoForward => "GoForward",
            Self::Find => "Find",
            Self::Print => "Print",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "NextPage" => Some(Self::NextPage),
            "PrevPage" => Some(Self::PrevPage),
            "FirstPage" => Some(Self::FirstPage),
            "LastPage" => Some(Self::LastPage),
            "GoBack" => Some(Self::GoBack),
            "GoForward" => Some(Self::GoForward),
            "Find" => Some(Self::Find),
            "Print" => Some(Self::Print),
            _ => None,
        }
    }

    /// Returns `true` if this is one of the 4 strictly required ISO 32000-1 Table 211 named actions.
    pub const fn is_iso_standard(self) -> bool {
        matches!(
            self,
            Self::NextPage | Self::PrevPage | Self::FirstPage | Self::LastPage
        )
    }
}

/// Destination inside an external PDF document for `/GoToR` remote actions (ISO 32000-1 §12.6.4.3).
///
/// Unlike local `/GoTo` destinations which use indirect page object references, `/GoToR` explicit
/// destinations encode a 0-based integer page index directly in the destination array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RemoteDestination {
    XYZ {
        page_index: usize,
        left: Option<f64>,
        top: Option<f64>,
        zoom: Option<f64>,
    },
    Fit {
        page_index: usize,
    },
    FitH {
        page_index: usize,
        top: Option<f64>,
    },
    FitV {
        page_index: usize,
        left: Option<f64>,
    },
    FitR {
        page_index: usize,
        left: f64,
        bottom: f64,
        right: f64,
        top: f64,
    },
    FitB {
        page_index: usize,
    },
    Named(String),
}

impl RemoteDestination {
    pub fn to_pdf_obj(&self) -> Result<PdfObj> {
        let opt_num = |v: Option<f64>| match v {
            Some(n) if n.is_finite() => PdfObj::Real(n),
            _ => PdfObj::Null,
        };
        match self {
            Self::XYZ {
                page_index,
                left,
                top,
                zoom,
            } => Ok(PdfObj::Array(vec![
                PdfObj::Int(*page_index as i64),
                PdfObj::Name("XYZ".to_string()),
                opt_num(*left),
                opt_num(*top),
                opt_num(*zoom),
            ])),
            Self::Fit { page_index } => Ok(PdfObj::Array(vec![
                PdfObj::Int(*page_index as i64),
                PdfObj::Name("Fit".to_string()),
            ])),
            Self::FitH { page_index, top } => Ok(PdfObj::Array(vec![
                PdfObj::Int(*page_index as i64),
                PdfObj::Name("FitH".to_string()),
                opt_num(*top),
            ])),
            Self::FitV { page_index, left } => Ok(PdfObj::Array(vec![
                PdfObj::Int(*page_index as i64),
                PdfObj::Name("FitV".to_string()),
                opt_num(*left),
            ])),
            Self::FitR {
                page_index,
                left,
                bottom,
                right,
                top,
            } => Ok(PdfObj::Array(vec![
                PdfObj::Int(*page_index as i64),
                PdfObj::Name("FitR".to_string()),
                PdfObj::Real(sanitize_coord(*left)),
                PdfObj::Real(sanitize_coord(*bottom)),
                PdfObj::Real(sanitize_coord(*right)),
                PdfObj::Real(sanitize_coord(*top)),
            ])),
            Self::FitB { page_index } => Ok(PdfObj::Array(vec![
                PdfObj::Int(*page_index as i64),
                PdfObj::Name("FitB".to_string()),
            ])),
            Self::Named(name) => {
                if name.is_empty() {
                    return Err(Hwp2xError::InvalidFormat(
                        "Remote /GoToR named destination cannot be empty".to_string(),
                    ));
                }
                Ok(PdfObj::String(encode_pdf_text_bytes(name, false)))
            }
        }
    }

    pub fn parse_from_pdf_obj(doc: &PdfDocument, obj: &PdfObj) -> Option<Self> {
        let resolved = doc.resolve(obj)?;
        match resolved {
            PdfObj::String(bytes) => Some(Self::Named(decode_pdf_text_string(bytes))),
            PdfObj::Name(name) => Some(Self::Named(name.clone())),
            PdfObj::Array(arr) => {
                if arr.len() < 2 {
                    return None;
                }
                let page_index = usize::try_from(arr[0].as_i64()?).ok()?;
                let mode = arr[1].as_name()?;
                let opt_f64 = |i: usize| match arr.get(i) {
                    Some(PdfObj::Null) | None => None,
                    Some(v) => v.as_f64(),
                };
                match mode {
                    "XYZ" => Some(Self::XYZ {
                        page_index,
                        left: opt_f64(2),
                        top: opt_f64(3),
                        zoom: opt_f64(4),
                    }),
                    "Fit" => Some(Self::Fit { page_index }),
                    "FitH" => Some(Self::FitH {
                        page_index,
                        top: opt_f64(2),
                    }),
                    "FitV" => Some(Self::FitV {
                        page_index,
                        left: opt_f64(2),
                    }),
                    "FitR" => Some(Self::FitR {
                        page_index,
                        left: opt_f64(2)?,
                        bottom: opt_f64(3)?,
                        right: opt_f64(4)?,
                        top: opt_f64(5)?,
                    }),
                    "FitB" => Some(Self::FitB { page_index }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// Specification for a PDF `/Launch` action (ISO 32000-1 §12.6.4.5).
///
/// `/Launch` actions are **blocked by default** by [`ActionSecurityPolicy`] because launching
/// arbitrary executables or commands from a PDF is a major security risk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchSpec {
    /// Target file path or application name (`/F`).
    pub target_file: String,
    /// Optional command-line parameters (`/Win /P` — ALWAYS rejected by safe policies).
    pub parameters: Option<String>,
    /// Optional default working directory (`/Win /D`).
    pub default_directory: Option<String>,
    /// Optional operation verb (`"open"` or `"print"`).
    pub operation: Option<String>,
    /// Optional `/NewWindow` flag.
    pub new_window: Option<bool>,
}

impl LaunchSpec {
    pub fn new(target_file: impl Into<String>) -> Self {
        Self {
            target_file: target_file.into(),
            parameters: None,
            default_directory: None,
            operation: Some("open".to_string()),
            new_window: None,
        }
    }
}

/// Security policy governing PDF `/Launch` actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LaunchPolicy {
    /// Block ALL `/Launch` actions unconditionally (recommended & default).
    #[default]
    DenyAll,
    /// Allow only benign relative document paths (`.pdf`, `.txt`, `.csv`, `.hwpx`, `.hwp`, `.md`)
    /// with zero parameters, zero path traversal (`..`), zero UNC/absolute paths, and zero shell
    /// metacharacters. Rejects all executables, scripts, and shortcuts.
    SafeDocumentExtensionsOnly,
}

/// Security policy enforced when validating and emitting PDF actions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionSecurityPolicy {
    /// Policy for `/Launch` actions (default: [`LaunchPolicy::DenyAll`]).
    pub launch_policy: LaunchPolicy,
    /// Allowed lowercase URI schemes for `/URI` actions.
    pub allowed_uri_schemes: Vec<String>,
    /// Restrict `/Named` actions strictly to the 4 ISO 32000-1 standard names.
    pub strict_iso_named_actions: bool,
    /// Maximum allowed `/Next` action chain depth (prevents recursive DoS).
    pub max_next_chain_depth: usize,
}

impl Default for ActionSecurityPolicy {
    fn default() -> Self {
        Self {
            launch_policy: LaunchPolicy::DenyAll,
            allowed_uri_schemes: vec![
                "http".to_string(),
                "https".to_string(),
                "mailto".to_string(),
                "tel".to_string(),
                "ftp".to_string(),
                "ftps".to_string(),
            ],
            strict_iso_named_actions: false,
            max_next_chain_depth: 8,
        }
    }
}

/// Outcome of validating a [`PdfAction`] against an [`ActionSecurityPolicy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionValidationReport {
    pub valid: bool,
    pub warnings: Vec<String>,
    pub normalized_uri: Option<String>,
}

/// Executable / script extensions unconditionally rejected by the `/Launch` safety validator.
const BLOCKED_LAUNCH_EXTENSIONS: &[&str] = &[
    "exe",
    "bat",
    "cmd",
    "com",
    "msi",
    "msp",
    "ps1",
    "psm1",
    "psd1",
    "sh",
    "bash",
    "zsh",
    "csh",
    "ksh",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "scr",
    "pif",
    "jar",
    "app",
    "dmg",
    "pkg",
    "py",
    "pyc",
    "rb",
    "pl",
    "php",
    "dll",
    "so",
    "dylib",
    "lnk",
    "hta",
    "reg",
    "inf",
    "cpl",
    "msc",
    "gadget",
    "application",
    "vb",
    "ps2",
    "command",
    "tool",
    "workflow",
    "action",
    "elf",
];

/// Benign document extensions permitted ONLY when [`LaunchPolicy::SafeDocumentExtensionsOnly`]
/// is explicitly selected.
const SAFE_LAUNCH_DOC_EXTENSIONS: &[&str] = &["pdf", "txt", "csv", "hwpx", "hwp", "hml", "md"];

/// Validate a [`LaunchSpec`] under the given [`LaunchPolicy`].
///
/// Under the default [`LaunchPolicy::DenyAll`], EVERY `/Launch` action returns `Err(Hwp2xError::Unsupported)`.
pub fn validate_launch_spec(spec: &LaunchSpec, policy: LaunchPolicy) -> Result<()> {
    match policy {
        LaunchPolicy::DenyAll => Err(Hwp2xError::Unsupported(format!(
            "Blocked unsafe PDF /Launch action targeting '{}' (LaunchPolicy::DenyAll)",
            spec.target_file
        ))),
        LaunchPolicy::SafeDocumentExtensionsOnly => {
            let target = spec.target_file.trim();
            if target.is_empty() {
                return Err(Hwp2xError::InvalidFormat(
                    "PDF /Launch action target file is empty".to_string(),
                ));
            }
            if spec
                .parameters
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
            {
                return Err(Hwp2xError::Unsupported(
                    "Blocked PDF /Launch action with command-line parameters (/P)".to_string(),
                ));
            }
            if target.chars().any(|c| {
                c.is_control()
                    || matches!(
                        c,
                        '|' | '&'
                            | ';'
                            | '$'
                            | '`'
                            | '<'
                            | '>'
                            | '('
                            | ')'
                            | '{'
                            | '}'
                            | '!'
                            | '*'
                            | '?'
                            | '"'
                            | '\''
                    )
            }) {
                return Err(Hwp2xError::Unsupported(format!(
                    "Blocked PDF /Launch target containing unsafe shell or control characters: '{target}'"
                )));
            }
            // Reject UNC paths (`\\server\share` or `//server/share`), absolute UNIX/Windows paths, and drive prefixes.
            if target.starts_with('/')
                || target.starts_with('\\')
                || target.starts_with("//")
                || (target.len() >= 2 && target.as_bytes()[1] == b':')
            {
                return Err(Hwp2xError::Unsupported(format!(
                    "Blocked PDF /Launch absolute or UNC path: '{target}'"
                )));
            }
            // Reject path traversal segments (`..`).
            if target.split(['/', '\\']).any(|seg| seg == "..") {
                return Err(Hwp2xError::Unsupported(format!(
                    "Blocked PDF /Launch path traversal ('..'): '{target}'"
                )));
            }
            // Verify extension is not blocked and IS in the explicit safe document allowlist.
            let ext = target
                .rsplit('.')
                .next()
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if ext.is_empty() || !target.contains('.') {
                return Err(Hwp2xError::Unsupported(format!(
                    "Blocked PDF /Launch target without safe document extension: '{target}'"
                )));
            }
            if BLOCKED_LAUNCH_EXTENSIONS.contains(&ext.as_str()) {
                return Err(Hwp2xError::Unsupported(format!(
                    "Blocked PDF /Launch executable/script extension '.{ext}': '{target}'"
                )));
            }
            if !SAFE_LAUNCH_DOC_EXTENSIONS.contains(&ext.as_str()) {
                return Err(Hwp2xError::Unsupported(format!(
                    "Blocked PDF /Launch non-whitelisted extension '.{ext}': '{target}'"
                )));
            }
            if let Some(ref op) = spec.operation {
                let op_low = op.trim().to_ascii_lowercase();
                if !op_low.is_empty() && op_low != "open" && op_low != "print" {
                    return Err(Hwp2xError::Unsupported(format!(
                        "Blocked PDF /Launch operation verb '{op}'"
                    )));
                }
            }
            Ok(())
        }
    }
}

// ============================================================================
// RFC 3986 URI Sanitizer & Validator
// ============================================================================

/// Result of sanitizing and normalizing a URI according to RFC 3986.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedUri {
    /// RFC 3986 normalized ASCII URI string (with UTF-8 bytes percent-encoded).
    pub normalized: String,
    /// Lowercase URI scheme (e.g., `"https"`, `"mailto"`, `"tel"`).
    pub scheme: String,
    /// Extracted authority/host when applicable (e.g., `"example.com"`).
    pub host: Option<String>,
    /// Any non-fatal normalization notes (e.g., percent-encoding applied to Unicode path).
    pub warnings: Vec<String>,
}

/// Sanitize and validate a URI string per RFC 3986 using the default safe scheme allowlist
/// (`http`, `https`, `mailto`, `tel`, `ftp`, `ftps`).
///
/// Automatically percent-encodes non-ASCII UTF-8 bytes (such as Korean Hangul IRIs) and spaces,
/// rejects dangerous schemes (`javascript:`, `vbscript:`, `data:`, `file:`, `blob:`), control
/// characters, CRLF injection, and malformed authorities.
pub fn sanitize_uri(raw: &str) -> Result<SanitizedUri> {
    sanitize_uri_with_policy(raw, &ActionSecurityPolicy::default())
}

/// Sanitize and validate a URI string per RFC 3986 using an explicit [`ActionSecurityPolicy`].
pub fn sanitize_uri_with_policy(raw: &str, policy: &ActionSecurityPolicy) -> Result<SanitizedUri> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Hwp2xError::InvalidFormat("URI cannot be empty".to_string()));
    }

    // Reject ASCII control characters (0x00..=0x1F, 0x7F) including CR/LF/NUL/TAB injection.
    if trimmed
        .chars()
        .any(|c| (c as u32) < 0x20 || c as u32 == 0x7F)
    {
        return Err(Hwp2xError::InvalidFormat(
            "URI contains forbidden control characters (CR/LF/NUL)".to_string(),
        ));
    }

    let Some(colon_pos) = trimmed.find(':') else {
        return Err(Hwp2xError::InvalidFormat(format!(
            "URI missing scheme delimiter ':': '{trimmed}'"
        )));
    };

    let raw_scheme = &trimmed[..colon_pos];
    if raw_scheme.is_empty() || !is_valid_rfc3986_scheme(raw_scheme) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid RFC 3986 URI scheme '{raw_scheme}'"
        )));
    }
    let scheme = raw_scheme.to_ascii_lowercase();

    // Explicitly reject dangerous schemes even if someone misconfigured the allowlist.
    if matches!(
        scheme.as_str(),
        "javascript" | "vbscript" | "data" | "file" | "blob" | "about" | "chrome" | "ms-msdt"
    ) {
        return Err(Hwp2xError::Unsupported(format!(
            "Blocked dangerous URI scheme '{scheme}:'"
        )));
    }

    if !policy
        .allowed_uri_schemes
        .iter()
        .any(|s| s.eq_ignore_ascii_case(&scheme))
    {
        return Err(Hwp2xError::Unsupported(format!(
            "URI scheme '{scheme}:' is not in the allowed scheme list"
        )));
    }

    let remainder = &trimmed[colon_pos + 1..];
    let mut warnings = Vec::new();

    let host: Option<String> = match scheme.as_str() {
        "http" | "https" | "ftp" | "ftps" => {
            let Some(after_slashes) = remainder.strip_prefix("//") else {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Hierarchical URI '{scheme}:' must start with '//'"
                )));
            };
            let auth_end = after_slashes
                .find(['/', '?', '#'])
                .unwrap_or(after_slashes.len());
            let authority = &after_slashes[..auth_end];
            if authority.is_empty() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "URI '{scheme}://' missing authority/host"
                )));
            }
            let validated_host = validate_uri_authority(authority)?;
            Some(validated_host)
        }
        "mailto" => {
            let addr_part = remainder.split('?').next().unwrap_or("");
            if addr_part.is_empty() || !addr_part.contains('@') {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Invalid mailto URI (missing '@' address): '{trimmed}'"
                )));
            }
            let mut parts = addr_part.splitn(2, '@');
            let local = parts.next().unwrap_or("");
            let domain = parts.next().unwrap_or("");
            if local.is_empty() || domain.is_empty() || !domain.contains('.') {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Invalid mailto email address in '{trimmed}'"
                )));
            }
            Some(domain.to_ascii_lowercase())
        }
        "tel" => {
            let cleaned = remainder.trim();
            if cleaned.is_empty()
                || !cleaned
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | '(' | ')' | ' '))
                || !cleaned.chars().any(|c| c.is_ascii_digit())
            {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Invalid tel URI: '{trimmed}'"
                )));
            }
            None
        }
        _ => {
            if remainder.is_empty() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "URI '{scheme}:' has empty body"
                )));
            }
            None
        }
    };

    // Encode remainder to pure RFC 3986 ASCII, preserving already-valid %XX triplets and
    // percent-encoding non-ASCII UTF-8 bytes (e.g., Korean characters) and spaces.
    let (encoded_rest, encoded_any) = percent_encode_uri_component(remainder)?;
    if encoded_any {
        warnings.push("Percent-encoded non-ASCII or unsafe characters per RFC 3986".to_string());
    }

    let normalized = format!("{scheme}:{encoded_rest}");
    Ok(SanitizedUri {
        normalized,
        scheme,
        host,
        warnings,
    })
}

fn is_valid_rfc3986_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn validate_uri_authority(authority: &str) -> Result<String> {
    // Strip optional `userinfo@`
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    if host_port.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "URI authority has empty host".to_string(),
        ));
    }

    // Handle IPv6 literal `[::1]:8080`
    if let Some(after_open) = host_port.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unclosed IPv6 bracket in URI host: '{host_port}'"
            )));
        };
        let ipv6 = &after_open[..close_idx];
        if ipv6.is_empty()
            || !ipv6
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Malformed IPv6 host literal: '[{ipv6}]'"
            )));
        }
        let after_bracket = &after_open[close_idx + 1..];
        if let Some(port_str) = after_bracket.strip_prefix(':') {
            validate_uri_port(port_str)?;
        } else if !after_bracket.is_empty() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Unexpected trailing characters after IPv6 literal: '{host_port}'"
            )));
        }
        return Ok(format!("[{ipv6}]"));
    }

    // Standard reg-name / IPv4 host with optional `:port`
    let (host, port_opt) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (host_port, None),
    };
    if host.is_empty() || host.contains(['[', ']', ' ', '<', '>', '"', '\\']) {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid characters in URI host: '{host}'"
        )));
    }
    if let Some(p) = port_opt {
        validate_uri_port(p)?;
    }
    Ok(host.to_ascii_lowercase())
}

fn validate_uri_port(port_str: &str) -> Result<()> {
    if port_str.is_empty() {
        return Ok(());
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| Hwp2xError::InvalidFormat(format!("Invalid URI port number: '{port_str}'")))?;
    if port == 0 {
        return Err(Hwp2xError::InvalidFormat(
            "URI port cannot be 0".to_string(),
        ));
    }
    Ok(())
}

fn percent_encode_uri_component(input: &str) -> Result<(String, bool)> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 16);
    let mut changed = false;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit()
            {
                out.push('%');
                out.push((bytes[i + 1] as char).to_ascii_uppercase());
                out.push((bytes[i + 2] as char).to_ascii_uppercase());
                i += 3;
                continue;
            }
            return Err(Hwp2xError::InvalidFormat(format!(
                "Malformed percent-encoding sequence in URI near byte {i}"
            )));
        }

        if is_rfc3986_allowed_uri_byte(b) {
            out.push(b as char);
        } else {
            changed = true;
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
        i += 1;
    }

    Ok((out, changed))
}

#[inline]
const fn is_rfc3986_allowed_uri_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b':'
                | b'/'
                | b'?'
                | b'#'
                | b'['
                | b']'
                | b'@'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
        )
}

// ============================================================================
// PDF Actions (ISO 32000-1 §12.6)
// ============================================================================

/// Complete ISO 32000-1 PDF Action model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PdfAction {
    /// Internal document jump (`/S /GoTo`).
    GoTo(PdfDestination),
    /// External web link (`/S /URI`).
    Uri { uri: String, is_map: bool },
    /// Remote cross-document PDF jump (`/S /GoToR`).
    GoToRemote {
        file: String,
        destination: RemoteDestination,
        new_window: Option<bool>,
    },
    /// Standard PDF viewer named action (`/S /Named`).
    Named(NamedAction),
    /// Launch application/file action (`/S /Launch`) — safety-blocked by default!
    Launch(LaunchSpec),
    /// Chained sequence of actions (`/Next`).
    NextChain {
        primary: Box<PdfAction>,
        next: Vec<PdfAction>,
    },
}

impl PdfAction {
    /// Construct an internal `/GoTo` action.
    pub fn goto(dest: PdfDestination) -> Self {
        Self::GoTo(dest)
    }

    /// Construct an external `/URI` action.
    pub fn uri(uri: impl Into<String>) -> Self {
        Self::Uri {
            uri: uri.into(),
            is_map: false,
        }
    }

    /// Construct a `/GoToR` remote cross-document action.
    pub fn goto_remote(
        file: impl Into<String>,
        destination: RemoteDestination,
        new_window: Option<bool>,
    ) -> Self {
        Self::GoToRemote {
            file: file.into(),
            destination,
            new_window,
        }
    }

    /// Construct a `/Named` navigation action.
    pub const fn named(action: NamedAction) -> Self {
        Self::Named(action)
    }

    /// Construct a `/Launch` action (subject to [`ActionSecurityPolicy`] validation).
    pub fn launch(spec: LaunchSpec) -> Self {
        Self::Launch(spec)
    }

    /// Chain one or more follow-up `/Next` actions after this action.
    pub fn then(self, next_action: PdfAction) -> Self {
        match self {
            Self::NextChain { primary, mut next } => {
                next.push(next_action);
                Self::NextChain { primary, next }
            }
            other => Self::NextChain {
                primary: Box::new(other),
                next: vec![next_action],
            },
        }
    }

    /// Serialize this action into a [`PdfObj::Dict`] enforcing `policy`.
    pub fn to_pdf_obj(&self, page_ids: &[u32], policy: &ActionSecurityPolicy) -> Result<PdfObj> {
        self.to_pdf_obj_depth(page_ids, policy, 0)
    }

    fn to_pdf_obj_depth(
        &self,
        page_ids: &[u32],
        policy: &ActionSecurityPolicy,
        depth: usize,
    ) -> Result<PdfObj> {
        if depth > policy.max_next_chain_depth {
            return Err(Hwp2xError::InvalidFormat(format!(
                "PDF /Next action chain exceeded maximum depth ({})",
                policy.max_next_chain_depth
            )));
        }

        match self {
            Self::GoTo(dest) => {
                let mut d = BTreeMap::new();
                d.insert("Type".to_string(), PdfObj::Name("Action".to_string()));
                d.insert("S".to_string(), PdfObj::Name("GoTo".to_string()));
                d.insert("D".to_string(), dest.to_pdf_obj(page_ids)?);
                Ok(PdfObj::Dict(d))
            }
            Self::Uri { uri, is_map } => {
                let sanitized = sanitize_uri_with_policy(uri, policy)?;
                let mut d = BTreeMap::new();
                d.insert("Type".to_string(), PdfObj::Name("Action".to_string()));
                d.insert("S".to_string(), PdfObj::Name("URI".to_string()));
                d.insert(
                    "URI".to_string(),
                    PdfObj::String(sanitized.normalized.into_bytes()),
                );
                if *is_map {
                    d.insert("IsMap".to_string(), PdfObj::Bool(true));
                }
                Ok(PdfObj::Dict(d))
            }
            Self::GoToRemote {
                file,
                destination,
                new_window,
            } => {
                if file.trim().is_empty() {
                    return Err(Hwp2xError::InvalidFormat(
                        "/GoToR remote action missing target filename".to_string(),
                    ));
                }
                let mut d = BTreeMap::new();
                d.insert("Type".to_string(), PdfObj::Name("Action".to_string()));
                d.insert("S".to_string(), PdfObj::Name("GoToR".to_string()));
                d.insert(
                    "F".to_string(),
                    PdfObj::String(encode_pdf_text_bytes(file, false)),
                );
                d.insert("D".to_string(), destination.to_pdf_obj()?);
                if let Some(nw) = new_window {
                    d.insert("NewWindow".to_string(), PdfObj::Bool(*nw));
                }
                Ok(PdfObj::Dict(d))
            }
            Self::Named(named_act) => {
                if policy.strict_iso_named_actions && !named_act.is_iso_standard() {
                    return Err(Hwp2xError::Unsupported(format!(
                        "Non-standard /Named action '{}' blocked by strict_iso_named_actions",
                        named_act.as_pdf_name()
                    )));
                }
                let mut d = BTreeMap::new();
                d.insert("Type".to_string(), PdfObj::Name("Action".to_string()));
                d.insert("S".to_string(), PdfObj::Name("Named".to_string()));
                d.insert(
                    "N".to_string(),
                    PdfObj::Name(named_act.as_pdf_name().to_string()),
                );
                Ok(PdfObj::Dict(d))
            }
            Self::Launch(spec) => {
                validate_launch_spec(spec, policy.launch_policy)?;
                let mut d = BTreeMap::new();
                d.insert("Type".to_string(), PdfObj::Name("Action".to_string()));
                d.insert("S".to_string(), PdfObj::Name("Launch".to_string()));
                d.insert(
                    "F".to_string(),
                    PdfObj::String(encode_pdf_text_bytes(&spec.target_file, false)),
                );
                if let Some(nw) = spec.new_window {
                    d.insert("NewWindow".to_string(), PdfObj::Bool(nw));
                }
                Ok(PdfObj::Dict(d))
            }
            Self::NextChain { primary, next } => {
                let mut base = match primary.to_pdf_obj_depth(page_ids, policy, depth + 1)? {
                    PdfObj::Dict(map) => map,
                    _ => unreachable!("action always serializes to dict"),
                };
                if next.len() == 1 {
                    let n_obj = next[0].to_pdf_obj_depth(page_ids, policy, depth + 1)?;
                    base.insert("Next".to_string(), n_obj);
                } else if !next.is_empty() {
                    let mut arr = Vec::with_capacity(next.len());
                    for item in next {
                        arr.push(item.to_pdf_obj_depth(page_ids, policy, depth + 1)?);
                    }
                    base.insert("Next".to_string(), PdfObj::Array(arr));
                }
                Ok(PdfObj::Dict(base))
            }
        }
    }

    /// Allocate this action as an indirect PDF object in `writer`.
    pub fn emit_indirect(
        &self,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
        policy: &ActionSecurityPolicy,
    ) -> Result<u32> {
        let obj = self.to_pdf_obj(page_ids, policy)?;
        Ok(writer.alloc(serialize_pdf_obj(&obj)))
    }

    /// Parse a [`PdfAction`] back from a PDF `/Action` dictionary object.
    pub fn parse_from_pdf_obj(
        doc: &PdfDocument,
        obj: &PdfObj,
        page_map: &HashMap<u32, usize>,
    ) -> Option<Self> {
        Self::parse_from_pdf_obj_depth(doc, obj, page_map, 0)
    }

    fn parse_from_pdf_obj_depth(
        doc: &PdfDocument,
        obj: &PdfObj,
        page_map: &HashMap<u32, usize>,
        depth: usize,
    ) -> Option<Self> {
        if depth > 16 {
            return None;
        }
        let dict = doc.resolve(obj)?.as_dict()?;
        let subtype = dict
            .get("S")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_name)?;
        let primary = match subtype {
            "GoTo" => {
                let d_obj = dict.get("D")?;
                let dest = PdfDestination::parse_from_pdf_obj(doc, d_obj, page_map)?;
                Self::GoTo(dest)
            }
            "URI" => {
                let uri_bytes = dict
                    .get("URI")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_bytes)?;
                let uri = decode_pdf_text_string(uri_bytes);
                let is_map = dict
                    .get("IsMap")
                    .and_then(|v| doc.resolve(v))
                    .and_then(pdf_obj_as_bool)
                    .unwrap_or(false);
                Self::Uri { uri, is_map }
            }
            "GoToR" => {
                let file_bytes = dict
                    .get("F")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_bytes)?;
                let file = decode_pdf_text_string(file_bytes);
                let d_obj = dict.get("D")?;
                let destination = RemoteDestination::parse_from_pdf_obj(doc, d_obj)?;
                let new_window = dict
                    .get("NewWindow")
                    .and_then(|v| doc.resolve(v))
                    .and_then(pdf_obj_as_bool);
                Self::GoToRemote {
                    file,
                    destination,
                    new_window,
                }
            }
            "Named" => {
                let name = dict
                    .get("N")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_name)?;
                Self::Named(NamedAction::from_pdf_name(name)?)
            }
            "Launch" => {
                let file_bytes = dict
                    .get("F")
                    .and_then(|v| doc.resolve(v))
                    .and_then(PdfObj::as_bytes)?;
                let mut spec = LaunchSpec::new(decode_pdf_text_string(file_bytes));
                spec.new_window = dict
                    .get("NewWindow")
                    .and_then(|v| doc.resolve(v))
                    .and_then(pdf_obj_as_bool);
                Self::Launch(spec)
            }
            _ => return None,
        };

        if let Some(next_obj) = dict.get("Next").and_then(|v| doc.resolve(v)) {
            let mut chained = Vec::new();
            match next_obj {
                PdfObj::Dict(_) => {
                    if let Some(n) =
                        Self::parse_from_pdf_obj_depth(doc, next_obj, page_map, depth + 1)
                    {
                        chained.push(n);
                    }
                }
                PdfObj::Array(arr) => {
                    for item in arr {
                        if let Some(n) =
                            Self::parse_from_pdf_obj_depth(doc, item, page_map, depth + 1)
                        {
                            chained.push(n);
                        }
                    }
                }
                _ => {}
            }
            if !chained.is_empty() {
                return Some(Self::NextChain {
                    primary: Box::new(primary),
                    next: chained,
                });
            }
        }

        Some(primary)
    }
}

/// Validate a [`PdfAction`] (including recursive `/Next` chains) against `policy`.
pub fn validate_action(
    action: &PdfAction,
    policy: &ActionSecurityPolicy,
) -> Result<ActionValidationReport> {
    let mut warnings = Vec::new();
    let mut normalized_uri = None;
    validate_action_inner(action, policy, 0, &mut warnings, &mut normalized_uri)?;
    Ok(ActionValidationReport {
        valid: true,
        warnings,
        normalized_uri,
    })
}

fn validate_action_inner(
    action: &PdfAction,
    policy: &ActionSecurityPolicy,
    depth: usize,
    warnings: &mut Vec<String>,
    normalized_uri: &mut Option<String>,
) -> Result<()> {
    if depth > policy.max_next_chain_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "PDF /Next action chain exceeded maximum depth ({})",
            policy.max_next_chain_depth
        )));
    }
    match action {
        PdfAction::GoTo(PdfDestination::Named(n)) if n.is_empty() => Err(
            Hwp2xError::InvalidFormat("GoTo named destination cannot be empty".to_string()),
        ),
        PdfAction::GoTo(_) => Ok(()),
        PdfAction::Uri { uri, .. } => {
            let s = sanitize_uri_with_policy(uri, policy)?;
            warnings.extend(s.warnings);
            if normalized_uri.is_none() {
                *normalized_uri = Some(s.normalized);
            }
            Ok(())
        }
        PdfAction::GoToRemote {
            file, destination, ..
        } => {
            if file.trim().is_empty() {
                return Err(Hwp2xError::InvalidFormat(
                    "/GoToR target file cannot be empty".to_string(),
                ));
            }
            if let RemoteDestination::Named(n) = destination
                && n.is_empty()
            {
                return Err(Hwp2xError::InvalidFormat(
                    "/GoToR named destination cannot be empty".to_string(),
                ));
            }
            Ok(())
        }
        PdfAction::Named(named) => {
            if policy.strict_iso_named_actions && !named.is_iso_standard() {
                return Err(Hwp2xError::Unsupported(format!(
                    "Non-standard /Named action '{}' blocked by policy",
                    named.as_pdf_name()
                )));
            }
            Ok(())
        }
        PdfAction::Launch(spec) => validate_launch_spec(spec, policy.launch_policy),
        PdfAction::NextChain { primary, next } => {
            validate_action_inner(primary, policy, depth + 1, warnings, normalized_uri)?;
            for item in next {
                validate_action_inner(item, policy, depth + 1, warnings, normalized_uri)?;
            }
            Ok(())
        }
    }
}

// ============================================================================
// Link Annotation Styling, Wrapped-Line `/QuadPoints`, and Footnote Pairs
// ============================================================================

/// ISO 32000-1 Table 173 Link annotation highlighting mode (`/H`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LinkHighlightMode {
    /// No highlighting (`/N`).
    None,
    /// Invert contents of annotation rectangle (`/I`, PDF default).
    #[default]
    Invert,
    /// Invert border of annotation (`/O`).
    Outline,
    /// Display pushed/inset appearance (`/P`).
    Push,
}

impl LinkHighlightMode {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::None => "N",
            Self::Invert => "I",
            Self::Outline => "O",
            Self::Push => "P",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "N" => Some(Self::None),
            "I" => Some(Self::Invert),
            "O" => Some(Self::Outline),
            "P" => Some(Self::Push),
            _ => None,
        }
    }
}

/// ISO 32000-1 Table 166 border style (`/BS /S`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LinkBorderType {
    #[default]
    Solid,
    Dashed,
    Beveled,
    Inset,
    Underline,
}

impl LinkBorderType {
    pub const fn as_pdf_name(self) -> &'static str {
        match self {
            Self::Solid => "S",
            Self::Dashed => "D",
            Self::Beveled => "B",
            Self::Inset => "I",
            Self::Underline => "U",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "S" => Some(Self::Solid),
            "D" => Some(Self::Dashed),
            "B" => Some(Self::Beveled),
            "I" => Some(Self::Inset),
            "U" => Some(Self::Underline),
            _ => None,
        }
    }
}

/// Border & color styling for a PDF `/Subtype /Link` annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkBorderStyle {
    /// Border width in points (`0.0` = invisible link box, standard for modern web-style links).
    pub width: f64,
    /// Border line style (`/BS /S`).
    pub style: LinkBorderType,
    /// Dash array when `style == LinkBorderType::Dashed` (e.g., `[3.0, 2.0]`).
    pub dash_pattern: Vec<f64>,
    /// Optional border RGB color (`/C`).
    pub color: Option<PdfRgbColor>,
}

impl Default for LinkBorderStyle {
    fn default() -> Self {
        Self::invisible()
    }
}

impl LinkBorderStyle {
    /// Clean invisible border (`[0 0 0]`) — best for styled underlined text links.
    pub fn invisible() -> Self {
        Self {
            width: 0.0,
            style: LinkBorderType::Solid,
            dash_pattern: Vec::new(),
            color: None,
        }
    }

    /// Subtle bottom underline link border (`/BS << /W width /S /U >>`).
    pub fn underline(width: f64, color: PdfRgbColor) -> Self {
        Self {
            width: width.max(0.0),
            style: LinkBorderType::Underline,
            dash_pattern: Vec::new(),
            color: Some(color),
        }
    }

    /// Solid framed link box.
    pub fn solid(width: f64, color: PdfRgbColor) -> Self {
        Self {
            width: width.max(0.0),
            style: LinkBorderType::Solid,
            dash_pattern: Vec::new(),
            color: Some(color),
        }
    }

    /// Dashed framed link box.
    pub fn dashed(width: f64, dash: Vec<f64>, color: PdfRgbColor) -> Self {
        Self {
            width: width.max(0.0),
            style: LinkBorderType::Dashed,
            dash_pattern: dash,
            color: Some(color),
        }
    }
}

/// Geometry helper computing tight enclosing `/Rect` + multi-line `/QuadPoints` for wrapped
/// hyperlinks spanning multiple text lines (ISO 32000-1 §12.5.6.5 Table 173).
pub struct LinkQuadBuilder;

impl LinkQuadBuilder {
    /// Convert a slice of line segment rectangles (in PDF bottom-left user space) into
    /// `(enclosing_rect, quad_points)`.
    ///
    /// Each rectangle becomes an 8-element quadrilateral
    /// `[ul_x, ul_y, ur_x, ur_y, ll_x, ll_y, lr_x, lr_y]`.
    pub fn from_line_rects(rects: &[PdfRect]) -> (PdfRect, Vec<[f64; 8]>) {
        if rects.is_empty() {
            return (PdfRect::default(), Vec::new());
        }
        let mut bbox = rects[0];
        let mut quads = Vec::with_capacity(rects.len());
        for &r in rects {
            bbox = bbox.union(r);
            quads.push(r.to_quad_points());
        }
        (bbox, quads)
    }

    /// Convert top-left origin line segments `(x, y, width, height)` in points into PDF
    /// bottom-left `(enclosing_rect, quad_points)`.
    pub fn from_top_left_line_rects(
        line_boxes: &[(f64, f64, f64, f64)],
        page_height_pt: f64,
    ) -> (PdfRect, Vec<[f64; 8]>) {
        let rects: Vec<PdfRect> = line_boxes
            .iter()
            .map(|&(x, y, w, h)| PdfRect::from_top_left_pt(x, y, w, h, page_height_pt))
            .collect();
        Self::from_line_rects(&rects)
    }

    /// Compute a rotated quadrilateral `[ul_x, ul_y, ur_x, ur_y, ll_x, ll_y, lr_x, lr_y]`
    /// centered at `(cx, cy)` rotated counter-clockwise by `angle_rad`.
    pub fn rotated_quad(cx: f64, cy: f64, width: f64, height: f64, angle_rad: f64) -> [f64; 8] {
        let hw = width * 0.5;
        let hh = height * 0.5;
        let (sin_a, cos_a) = angle_rad.sin_cos();
        let rot = |dx: f64, dy: f64| -> (f64, f64) {
            (cx + dx * cos_a - dy * sin_a, cy + dx * sin_a + dy * cos_a)
        };
        let (ul_x, ul_y) = rot(-hw, hh);
        let (ur_x, ur_y) = rot(hw, hh);
        let (ll_x, ll_y) = rot(-hw, -hh);
        let (lr_x, lr_y) = rot(hw, -hh);
        [ul_x, ul_y, ur_x, ur_y, ll_x, ll_y, lr_x, lr_y]
    }

    /// Compute the tight enclosing [`PdfRect`] covering all quadrilaterals in `quads`.
    pub fn enclosing_rect_from_quads(quads: &[[f64; 8]]) -> PdfRect {
        if quads.is_empty() {
            return PdfRect::default();
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for q in quads {
            for i in (0..8).step_by(2) {
                let x = sanitize_coord(q[i]);
                let y = sanitize_coord(q[i + 1]);
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
        PdfRect::new(min_x, min_y, max_x, max_y)
    }

    /// Convert a slice of 8-coordinate quads into a flat PDF `/QuadPoints` array (`8 * N` reals).
    pub fn quads_to_pdf_obj(quads: &[[f64; 8]]) -> PdfObj {
        let mut nums = Vec::with_capacity(quads.len() * 8);
        for q in quads {
            for &coord in q {
                nums.push(PdfObj::Real(sanitize_coord(coord)));
            }
        }
        PdfObj::Array(nums)
    }

    /// Parse a PDF `/QuadPoints` array back into `Vec<[f64; 8]>`.
    pub fn quads_from_pdf_obj(obj: &PdfObj) -> Vec<[f64; 8]> {
        let Some(arr) = obj.as_array() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(arr.len() / 8);
        for chunk in arr.as_chunks::<8>().0 {
            let mut quad = [0.0f64; 8];
            let mut ok = true;
            for (i, item) in chunk.iter().enumerate() {
                if let Some(v) = item.as_f64() {
                    quad[i] = v;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                out.push(quad);
            }
        }
        out
    }
}

/// Complete PDF `/Type /Annot /Subtype /Link` annotation specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkAnnotation {
    /// 0-based page index where the link hit area appears.
    pub page_index: usize,
    /// Bounding hit rectangle (`/Rect`) in PDF bottom-left user space.
    pub rect: PdfRect,
    /// Optional wrapped-line multi-rect hit regions (`/QuadPoints`, `8 * N` coordinates).
    pub quad_points: Vec<[f64; 8]>,
    /// Action executed when the link is clicked (`/A`).
    pub action: PdfAction,
    /// Highlighting mode on click (`/H`).
    pub highlight_mode: LinkHighlightMode,
    /// Border width, dash style, and RGB color (`/Border`, `/BS`, `/C`).
    pub border: LinkBorderStyle,
    /// Accessibility tooltip / alternate description (`/Contents`).
    pub contents: Option<String>,
    /// Optional PDF/UA-1 `/StructParent` integer key.
    pub struct_parent: Option<i32>,
    /// ISO 32000-1 Table 165 annotation flags (`/F`, default `LINK_FLAG_PRINT`).
    pub flags: u32,
    /// Optional OCG/OCMD layer key (resolved to `/OC <id> 0 R` if present in `OcgRegistry`).
    pub ocg_key: Option<String>,
}

impl LinkAnnotation {
    /// Construct a single-rect link annotation.
    pub fn new(page_index: usize, rect: PdfRect, action: PdfAction) -> Self {
        Self {
            page_index,
            rect,
            quad_points: Vec::new(),
            action,
            highlight_mode: LinkHighlightMode::Invert,
            border: LinkBorderStyle::invisible(),
            contents: None,
            struct_parent: None,
            flags: LINK_FLAG_PRINT,
            ocg_key: None,
        }
    }

    /// Construct a wrapped multi-line hyperlink from per-line PDF rectangles, automatically
    /// computing both the enclosing `/Rect` and exact `/QuadPoints`.
    pub fn from_wrapped_rects(
        page_index: usize,
        line_rects: &[PdfRect],
        action: PdfAction,
    ) -> Self {
        let (rect, quad_points) = LinkQuadBuilder::from_line_rects(line_rects);
        Self {
            page_index,
            rect,
            quad_points,
            action,
            highlight_mode: LinkHighlightMode::Invert,
            border: LinkBorderStyle::invisible(),
            contents: None,
            struct_parent: None,
            flags: LINK_FLAG_PRINT,
            ocg_key: None,
        }
    }

    /// Convenience constructor for an external `/URI` link annotation.
    pub fn uri(page_index: usize, rect: PdfRect, uri: impl Into<String>) -> Self {
        Self::new(page_index, rect, PdfAction::uri(uri))
    }

    /// Convenience constructor for an internal `/GoTo` link annotation.
    pub fn goto(page_index: usize, rect: PdfRect, dest: PdfDestination) -> Self {
        Self::new(page_index, rect, PdfAction::goto(dest))
    }

    /// Convenience constructor for a `/GoToR` remote cross-document link.
    pub fn goto_remote(
        page_index: usize,
        rect: PdfRect,
        file: impl Into<String>,
        destination: RemoteDestination,
        new_window: Option<bool>,
    ) -> Self {
        Self::new(
            page_index,
            rect,
            PdfAction::goto_remote(file, destination, new_window),
        )
    }

    /// Convenience constructor for a `/Named` navigation button link.
    pub fn named(page_index: usize, rect: PdfRect, action: NamedAction) -> Self {
        Self::new(page_index, rect, PdfAction::named(action))
    }

    pub fn with_quad_points(mut self, quads: Vec<[f64; 8]>) -> Self {
        if !quads.is_empty() {
            self.rect = LinkQuadBuilder::enclosing_rect_from_quads(&quads);
        }
        self.quad_points = quads;
        self
    }

    pub fn with_highlight(mut self, mode: LinkHighlightMode) -> Self {
        self.highlight_mode = mode;
        self
    }

    pub fn with_border(mut self, border: LinkBorderStyle) -> Self {
        self.border = border;
        self
    }

    pub fn with_contents(mut self, contents: impl Into<String>) -> Self {
        self.contents = Some(contents.into());
        self
    }

    pub fn with_struct_parent(mut self, sp: i32) -> Self {
        self.struct_parent = Some(sp);
        self
    }

    pub fn with_ocg(mut self, ocg_key: impl Into<String>) -> Self {
        self.ocg_key = Some(ocg_key.into());
        self
    }
}

/// Specification for a bidirectional Footnote / Endnote ↔ Back-Reference link pair.
///
/// Clicking the inline footnote callout marker jumps directly to the footnote body;
/// clicking the footnote number / return marker jumps right back to the inline text callout!
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FootnoteLinkPair {
    /// Human-readable footnote/endnote number (1-based).
    pub number: u32,
    /// `true` for endnotes (typically at section/document end), `false` for bottom-of-page footnotes.
    pub is_endnote: bool,
    /// Page index of the inline callout superscript marker (e.g., `[1]`).
    pub ref_page_index: usize,
    /// Hit rectangle of the inline callout marker in PDF bottom-left space.
    pub ref_rect: PdfRect,
    /// Page index of the footnote/endnote body entry.
    pub note_page_index: usize,
    /// Hit rectangle of the footnote number / back-reference anchor (`↩`) in PDF bottom-left space.
    pub note_rect: PdfRect,
    /// Optional tooltip snippet from the footnote text for accessibility `/Contents`.
    pub note_preview: Option<String>,
    /// Use named destinations (`fn_{num}_body` / `fn_{num}_ref`) in addition to explicit targets.
    pub use_named_destinations: bool,
}

impl FootnoteLinkPair {
    pub fn new(
        number: u32,
        is_endnote: bool,
        ref_page_index: usize,
        ref_rect: PdfRect,
        note_page_index: usize,
        note_rect: PdfRect,
    ) -> Self {
        Self {
            number,
            is_endnote,
            ref_page_index,
            ref_rect,
            note_page_index,
            note_rect,
            note_preview: None,
            use_named_destinations: true,
        }
    }

    pub fn with_preview(mut self, preview: impl Into<String>) -> Self {
        self.note_preview = Some(preview.into());
        self
    }

    pub fn body_dest_name(&self) -> String {
        let prefix = if self.is_endnote { "en" } else { "fn" };
        format!("{prefix}_{}_body", self.number)
    }

    pub fn ref_dest_name(&self) -> String {
        let prefix = if self.is_endnote { "en" } else { "fn" };
        format!("{prefix}_{}_ref", self.number)
    }

    /// Generate the `(forward_link, back_reference_link, named_destinations)` tuple for this pair.
    pub fn build_links_and_dests(
        &self,
    ) -> (
        LinkAnnotation,
        LinkAnnotation,
        Vec<(String, PdfDestination)>,
    ) {
        let body_explicit = PdfDestination::xyz(
            self.note_page_index,
            Some(self.note_rect.llx),
            Some(self.note_rect.ury + 12.0),
            None,
        );
        let ref_explicit = PdfDestination::xyz(
            self.ref_page_index,
            Some(self.ref_rect.llx),
            Some(self.ref_rect.ury + 24.0),
            None,
        );

        let body_name = self.body_dest_name();
        let ref_name = self.ref_dest_name();

        let (fwd_dest, back_dest, dests) = if self.use_named_destinations {
            (
                PdfDestination::named(body_name.clone()),
                PdfDestination::named(ref_name.clone()),
                vec![(body_name, body_explicit), (ref_name, ref_explicit)],
            )
        } else {
            (body_explicit, ref_explicit, Vec::new())
        };

        let kind_label = if self.is_endnote {
            "Endnote"
        } else {
            "Footnote"
        };
        let fwd_tip = match &self.note_preview {
            Some(p) if !p.trim().is_empty() => {
                format!("{kind_label} {}: {}", self.number, p.trim())
            }
            _ => format!("Jump to {kind_label} {}", self.number),
        };
        let back_tip = format!("Return to {kind_label} {} reference", self.number);

        let forward = LinkAnnotation::goto(self.ref_page_index, self.ref_rect, fwd_dest)
            .with_contents(fwd_tip)
            .with_border(LinkBorderStyle::invisible());

        let backward = LinkAnnotation::goto(self.note_page_index, self.note_rect, back_dest)
            .with_contents(back_tip)
            .with_border(LinkBorderStyle::invisible());

        (forward, backward, dests)
    }
}

/// Fluent helper for assembling multiple bidirectional footnote ↔ back-reference pairs.
#[derive(Debug, Clone, Default)]
pub struct FootnoteLinkBuilder {
    pairs: Vec<FootnoteLinkPair>,
}

impl FootnoteLinkBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_pair(&mut self, pair: FootnoteLinkPair) -> &mut Self {
        self.pairs.push(pair);
        self
    }

    pub fn build_into(&self, links: &mut LinkCollection) -> Vec<(String, PdfDestination)> {
        let mut all_dests = Vec::with_capacity(self.pairs.len() * 2);
        for pair in &self.pairs {
            let (fwd, back, dests) = pair.build_links_and_dests();
            links.push(fwd);
            links.push(back);
            all_dests.extend(dests);
        }
        all_dests
    }
}

/// Result of emitting a [`LinkCollection`] into a [`PdfObjectWriter`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkEmission {
    /// Per-page (0-based) emitted `/Subtype /Link` indirect object IDs.
    pub per_page_annot_ids: Vec<Vec<u32>>,
    /// Total number of link annotations emitted.
    pub total_emitted: usize,
}

/// Collection of PDF Link Annotations ready for security-validated emission.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LinkCollection {
    links: Vec<LinkAnnotation>,
}

impl LinkCollection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, link: LinkAnnotation) {
        self.links.push(link);
    }

    pub fn extend<I: IntoIterator<Item = LinkAnnotation>>(&mut self, iter: I) {
        self.links.extend(iter);
    }

    pub fn len(&self) -> usize {
        self.links.len()
    }

    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, LinkAnnotation> {
        self.links.iter()
    }

    /// Emit all link annotations into `writer`, enforcing `policy` on every action.
    pub fn emit_for_writer(
        &self,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
        policy: &ActionSecurityPolicy,
        ocg_key_to_obj: &HashMap<String, u32>,
    ) -> Result<LinkEmission> {
        let mut per_page: Vec<Vec<u32>> = vec![Vec::new(); page_ids.len()];
        let mut total_emitted = 0usize;

        for (seq_idx, link) in self.links.iter().enumerate() {
            let Some(&page_obj_id) = page_ids.get(link.page_index) else {
                return Err(Hwp2xError::InvalidIndex(format!(
                    "Link annotation #{seq_idx} references page index {} >= page count {}",
                    link.page_index,
                    page_ids.len()
                )));
            };

            let action_obj = link.action.to_pdf_obj(page_ids, policy)?;

            let mut annot = BTreeMap::new();
            annot.insert("Type".to_string(), PdfObj::Name("Annot".to_string()));
            annot.insert("Subtype".to_string(), PdfObj::Name("Link".to_string()));
            annot.insert("P".to_string(), PdfObj::Ref(page_obj_id, 0));
            annot.insert("Rect".to_string(), link.rect.to_pdf_obj());

            if !link.quad_points.is_empty() {
                annot.insert(
                    "QuadPoints".to_string(),
                    LinkQuadBuilder::quads_to_pdf_obj(&link.quad_points),
                );
            }

            annot.insert(
                "Border".to_string(),
                PdfObj::Array(vec![
                    PdfObj::Int(0),
                    PdfObj::Int(0),
                    PdfObj::Real(link.border.width.max(0.0)),
                ]),
            );

            if link.border.width > 0.0 || link.border.style != LinkBorderType::Solid {
                let mut bs = BTreeMap::new();
                bs.insert("Type".to_string(), PdfObj::Name("Border".to_string()));
                bs.insert("W".to_string(), PdfObj::Real(link.border.width.max(0.0)));
                bs.insert(
                    "S".to_string(),
                    PdfObj::Name(link.border.style.as_pdf_name().to_string()),
                );
                if link.border.style == LinkBorderType::Dashed
                    && !link.border.dash_pattern.is_empty()
                {
                    bs.insert(
                        "D".to_string(),
                        PdfObj::Array(
                            link.border
                                .dash_pattern
                                .iter()
                                .map(|&v| PdfObj::Real(sanitize_coord(v).max(0.1)))
                                .collect(),
                        ),
                    );
                }
                annot.insert("BS".to_string(), PdfObj::Dict(bs));
            }

            if let Some(color) = link.border.color {
                annot.insert("C".to_string(), color.to_pdf_obj());
            }

            annot.insert(
                "H".to_string(),
                PdfObj::Name(link.highlight_mode.as_pdf_name().to_string()),
            );
            annot.insert("F".to_string(), PdfObj::Int(i64::from(link.flags)));
            annot.insert("A".to_string(), action_obj);

            if let Some(ref contents) = link.contents
                && !contents.is_empty()
            {
                annot.insert(
                    "Contents".to_string(),
                    PdfObj::String(encode_pdf_text_bytes(contents, false)),
                );
            }

            if let Some(sp) = link.struct_parent {
                annot.insert("StructParent".to_string(), PdfObj::Int(i64::from(sp)));
            }

            if let Some(ref ocg_key) = link.ocg_key
                && let Some(&ocg_id) = ocg_key_to_obj.get(ocg_key)
            {
                annot.insert("OC".to_string(), PdfObj::Ref(ocg_id, 0));
            }

            let mut nm = String::with_capacity(20);
            let _ = write!(nm, "link-{}-{}", link.page_index, seq_idx);
            annot.insert("NM".to_string(), PdfObj::String(nm.into_bytes()));

            let annot_id = writer.alloc(serialize_pdf_obj(&PdfObj::Dict(annot)));
            per_page[link.page_index].push(annot_id);
            total_emitted += 1;
        }

        Ok(LinkEmission {
            per_page_annot_ids: per_page,
            total_emitted,
        })
    }
}

/// Automatically extract hyperlink fields (`FieldKind::Hyperlink`) and bidirectional footnote /
/// endnote pairs (`InlineControl::Footnote`) from a clean-room [`Document`].
pub fn extract_links_and_footnotes_from_document(
    doc: &Document,
) -> (LinkCollection, Vec<(String, PdfDestination)>) {
    let mut links = LinkCollection::new();
    let mut fn_builder = FootnoteLinkBuilder::new();
    let mut current_page = 0usize;
    let mut y_cursor = DEFAULT_A4_HEIGHT_PT - 90.0;
    let mut footnote_y = 92.0f64;

    for (sec_idx, section) in doc.sections.iter().enumerate() {
        if sec_idx > 0 {
            current_page += 1;
            y_cursor = DEFAULT_A4_HEIGHT_PT - 90.0;
            footnote_y = 92.0;
        }
        for (para_idx, para) in section.paragraphs.iter().enumerate() {
            if para.page_break && para_idx > 0 {
                current_page += 1;
                y_cursor = DEFAULT_A4_HEIGHT_PT - 90.0;
                footnote_y = 92.0;
            }
            for run in &para.runs {
                let Some(ref ctrl) = run.control else {
                    continue;
                };
                match ctrl {
                    InlineControl::Field(field) if field.kind == FieldKind::Hyperlink => {
                        let target = if !field.command.trim().is_empty() {
                            field.command.trim()
                        } else {
                            field.instruction.trim()
                        };
                        if target.is_empty() {
                            continue;
                        }
                        let rect = PdfRect::new(72.0, y_cursor - 12.0, 260.0, y_cursor);
                        if let Some(anchor) = target.strip_prefix('#') {
                            if !anchor.is_empty() {
                                let mut link = LinkAnnotation::goto(
                                    current_page,
                                    rect,
                                    PdfDestination::named(anchor),
                                );
                                if !field.text.is_empty() {
                                    link = link.with_contents(field.text.clone());
                                }
                                links.push(link);
                            }
                        } else if sanitize_uri(target).is_ok() {
                            let mut link = LinkAnnotation::uri(current_page, rect, target);
                            if !field.text.is_empty() {
                                link = link.with_contents(field.text.clone());
                            }
                            links.push(link);
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        let ref_rect = PdfRect::new(220.0, y_cursor - 10.0, 234.0, y_cursor + 2.0);
                        let note_rect =
                            PdfRect::new(72.0, footnote_y - 10.0, 96.0, footnote_y + 2.0);
                        let preview: String = fn_obj
                            .paragraphs
                            .iter()
                            .map(crate::model::Paragraph::plain_text)
                            .collect::<Vec<_>>()
                            .join(" ");
                        let mut pair = FootnoteLinkPair::new(
                            u32::from(fn_obj.number),
                            fn_obj.is_endnote,
                            current_page,
                            ref_rect,
                            current_page,
                            note_rect,
                        );
                        if !preview.trim().is_empty() {
                            pair = pair.with_preview(preview);
                        }
                        fn_builder.add_pair(pair);
                        footnote_y = (footnote_y - 14.0).max(24.0);
                    }
                    _ => {}
                }
            }
            y_cursor = (y_cursor - 18.0).max(120.0);
        }
    }

    let fn_dests = fn_builder.build_into(&mut links);
    (links, fn_dests)
}

// ============================================================================
// Round-Trip Link Annotation Parser
// ============================================================================

/// Parsed `/Subtype /Link` annotation returned by [`parse_links_from_pdf`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedLinkAnnotation {
    pub page_index: usize,
    pub annot_obj_id: u32,
    pub rect: Option<PdfRect>,
    pub quad_points: Vec<[f64; 8]>,
    pub action: Option<PdfAction>,
    pub direct_dest: Option<PdfDestination>,
    pub highlight_mode: Option<LinkHighlightMode>,
    pub border_width: Option<f64>,
    pub contents: Option<String>,
    pub ocg_ref: Option<u32>,
}

/// Extract and parse all `/Subtype /Link` annotations across every page of `doc`.
pub fn parse_links_from_pdf(doc: &PdfDocument) -> Vec<ParsedLinkAnnotation> {
    let page_ids = collect_page_object_ids(doc);
    let page_map = build_page_id_to_index(doc);
    let mut out = Vec::new();

    for (page_index, &page_id) in page_ids.iter().enumerate() {
        let Some(annots) = doc
            .get_obj(page_id)
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("Annots"))
            .and_then(|a| doc.resolve(a))
            .and_then(PdfObj::as_array)
        else {
            continue;
        };

        for annot_ref in annots {
            let annot_obj_id = annot_ref.as_ref().map_or(0, |(n, _)| n);
            let Some(dict) = doc.resolve(annot_ref).and_then(PdfObj::as_dict) else {
                continue;
            };
            if dict
                .get("Subtype")
                .and_then(|s| doc.resolve(s))
                .and_then(PdfObj::as_name)
                != Some("Link")
            {
                continue;
            }

            let rect = dict
                .get("Rect")
                .and_then(|v| doc.resolve(v))
                .and_then(PdfRect::from_pdf_obj);
            let quad_points = dict
                .get("QuadPoints")
                .and_then(|v| doc.resolve(v))
                .map(LinkQuadBuilder::quads_from_pdf_obj)
                .unwrap_or_default();
            let action = dict
                .get("A")
                .and_then(|a| PdfAction::parse_from_pdf_obj(doc, a, &page_map));
            let direct_dest = dict
                .get("Dest")
                .and_then(|d| PdfDestination::parse_from_pdf_obj(doc, d, &page_map));
            let highlight_mode = dict
                .get("H")
                .and_then(|h| doc.resolve(h))
                .and_then(PdfObj::as_name)
                .and_then(LinkHighlightMode::from_pdf_name);
            let border_width = dict
                .get("BS")
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_dict)
                .and_then(|bs| bs.get("W"))
                .and_then(PdfObj::as_f64)
                .or_else(|| {
                    dict.get("Border")
                        .and_then(|v| doc.resolve(v))
                        .and_then(PdfObj::as_array)
                        .and_then(|arr| arr.get(2))
                        .and_then(PdfObj::as_f64)
                });
            let contents = dict
                .get("Contents")
                .and_then(|v| doc.resolve(v))
                .and_then(PdfObj::as_bytes)
                .map(decode_pdf_text_string);
            let ocg_ref = dict.get("OC").and_then(PdfObj::as_ref).map(|(n, _)| n);

            out.push(ParsedLinkAnnotation {
                page_index,
                annot_obj_id,
                rect,
                quad_points,
                action,
                direct_dest,
                highlight_mode,
                border_width,
                contents,
                ocg_ref,
            });
        }
    }

    out
}

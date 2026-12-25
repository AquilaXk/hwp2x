use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

/// Structured diagnostic metadata attached to an [`Hwp2xError`] for developer ergonomics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticContext {
    pub file: Option<String>,
    pub section: Option<usize>,
    pub paragraph: Option<usize>,
    pub offset: Option<usize>,
    pub hint: Option<String>,
}

impl DiagnosticContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn with_section(mut self, section: usize) -> Self {
        self.section = Some(section);
        self
    }

    pub fn with_paragraph(mut self, paragraph: usize) -> Self {
        self.paragraph = Some(paragraph);
        self
    }

    pub fn with_offset(mut self, offset: usize) -> Self {
        self.offset = Some(offset);
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Returns true if no location or hint fields are populated.
    pub fn is_empty(&self) -> bool {
        self.file.is_none()
            && self.section.is_none()
            && self.paragraph.is_none()
            && self.offset.is_none()
            && self.hint.is_none()
    }
}

impl fmt::Display for DiagnosticContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut loc_parts = Vec::new();
        if let Some(file) = &self.file {
            loc_parts.push(format!("file={file}"));
        }
        if let Some(sec) = self.section {
            loc_parts.push(format!("section={sec}"));
        }
        if let Some(para) = self.paragraph {
            loc_parts.push(format!("paragraph={para}"));
        }
        if let Some(off) = self.offset {
            loc_parts.push(format!("offset=0x{off:x}"));
        }
        if !loc_parts.is_empty() {
            write!(f, "[{}]", loc_parts.join(", "))?;
        }
        if let Some(hint) = &self.hint {
            if !loc_parts.is_empty() {
                write!(f, " ")?;
            }
            write!(f, "hint: {hint}")?;
        }
        Ok(())
    }
}

/// Unified error type for `hwp2x` parsing, serialization, rendering, and editing operations.
///
/// Use [`Hwp2xError::root_cause`] to inspect the underlying variant through any
/// [`Hwp2xError::WithContext`] wrappers, or use convenience predicates such as
/// [`Hwp2xError::is_password_required`] and [`Hwp2xError::is_limit_exceeded`].
///
/// # Example
/// ```
/// use hwp2x::{DiagnosticContext, Hwp2xError};
///
/// let err = Hwp2xError::LimitExceeded("archive exceeded 10000 entries".into())
///     .with_context(DiagnosticContext::new().with_file("input.hwpx"));
/// assert!(err.is_limit_exceeded());
/// assert_eq!(err.exit_code(), 4);
/// assert!(err.format_diagnostic().contains("input.hwpx"));
/// ```
#[non_exhaustive]
#[derive(Debug, Error)]
pub enum Hwp2xError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("ZIP archive error: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("XML parsing error: {0}")]
    Xml(#[from] quick_xml::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Invalid or unrecognized document format: {0}")]
    InvalidFormat(String),

    #[error("Unsupported feature or structure: {0}")]
    Unsupported(String),

    #[error("Resource or safety limit exceeded: {0}")]
    LimitExceeded(String),

    #[error("Loss-safe save blocked due to unsupported elements: {0}")]
    LossySaveBlocked(String),

    #[error("Out-of-bounds index: {0}")]
    InvalidIndex(String),

    #[error("Formula evaluation error: {0}")]
    Formula(String),

    #[error("Command execution error: {0}")]
    Command(String),

    #[error("{source} {context}")]
    WithContext {
        #[source]
        source: Box<Hwp2xError>,
        context: Box<DiagnosticContext>,
    },
}

impl Hwp2xError {
    /// Attach structured [`DiagnosticContext`] (file, section, paragraph, offset, hint) to this error.
    pub fn with_context(self, context: DiagnosticContext) -> Self {
        Self::WithContext {
            source: Box::new(self),
            context: Box::new(context),
        }
    }

    /// Returns the outermost [`DiagnosticContext`], if present.
    pub fn context(&self) -> Option<&DiagnosticContext> {
        match self {
            Self::WithContext { context, .. } => Some(context.as_ref()),
            _ => None,
        }
    }

    /// Unwraps any [`Hwp2xError::WithContext`] wrappers to return the underlying root cause.
    pub fn root_cause(&self) -> &Hwp2xError {
        let mut cur = self;
        while let Self::WithContext { source, .. } = cur {
            cur = source.as_ref();
        }
        cur
    }

    /// Returns `true` if the root cause is an I/O error.
    pub fn is_io(&self) -> bool {
        matches!(self.root_cause(), Self::Io(_))
    }

    /// Returns `true` if the root cause indicates an invalid, corrupted, or unrecognized format.
    pub fn is_invalid_format(&self) -> bool {
        matches!(
            self.root_cause(),
            Self::InvalidFormat(_) | Self::Zip(_) | Self::Xml(_)
        )
    }

    /// Returns `true` if the root cause indicates an unsupported document feature or encryption mode.
    pub fn is_unsupported(&self) -> bool {
        matches!(self.root_cause(), Self::Unsupported(_))
    }

    /// Returns `true` if the root cause indicates that a password is required to open the document.
    pub fn is_password_required(&self) -> bool {
        match self.root_cause() {
            Self::Unsupported(msg) => {
                let lower = msg.to_ascii_lowercase();
                lower.contains("passwordrequired")
                    || (lower.contains("password") && lower.contains("require"))
                    || (lower.contains("encrypted") && lower.contains("password"))
            }
            _ => false,
        }
    }

    /// Returns `true` if parsing or processing was rejected due to a fail-closed resource ceiling.
    pub fn is_limit_exceeded(&self) -> bool {
        matches!(self.root_cause(), Self::LimitExceeded(_))
    }

    /// Provides a default actionable developer hint based on the root error variant.
    pub fn default_hint(&self) -> &'static str {
        match self.root_cause() {
            Self::Io(_) => "Verify the file path exists and has read/write permissions.",
            Self::Zip(_) => "Ensure the .hwpx archive is a valid, non-corrupted ZIP container.",
            Self::Xml(_) => {
                "Inspect the XML payload for malformed tags or invalid UTF-8 sequences."
            }
            Self::Json(_) => "Validate JSON payload syntax and expected parameter types.",
            Self::InvalidFormat(_) => {
                "Confirm the file is a valid HWP 5.0, HWP 3.x, HWPX, or HML document."
            }
            Self::Unsupported(_) => {
                "This document feature is not yet supported; try converting or inspecting with `hwp2x info`."
            }
            Self::LimitExceeded(_) => {
                "Input exceeded fail-closed byte, entry, or nesting safety ceilings; inspect the file or adjust explicit ParseLimits."
            }
            Self::LossySaveBlocked(_) => {
                "Re-run with `--allow-lossy` or save to `.hwp`/`.hwpx` to preserve all elements."
            }
            Self::InvalidIndex(_) => {
                "Check section, paragraph, or table coordinates using `hwp2x info` or `hwp2x dump`."
            }
            Self::Formula(_) => "Check table formula syntax (e.g., `=SUM(ABOVE)`, `=AVG(A1:A3)`).",
            Self::Command(_) => {
                "Verify field names and command parameters against `hwp2x capabilities`."
            }
            Self::WithContext { .. } => "Inspect the attached diagnostic context for details.",
        }
    }

    /// Returns deterministic CLI exit code for this error:
    /// - `1`: I/O or runtime error
    /// - `3`: Unsupported feature or encrypted document
    /// - `4`: Invalid, corrupted, or safety-limit-exceeded document input
    pub fn exit_code(&self) -> i32 {
        match self.root_cause() {
            Self::Unsupported(_) => 3,
            Self::InvalidFormat(_) | Self::LimitExceeded(_) | Self::Zip(_) | Self::Xml(_) => 4,
            Self::Io(_)
            | Self::Json(_)
            | Self::LossySaveBlocked(_)
            | Self::InvalidIndex(_)
            | Self::Formula(_)
            | Self::Command(_)
            | Self::WithContext { .. } => 1,
        }
    }

    /// Renders a developer-friendly multi-line diagnostic with location metadata and hint.
    pub fn format_diagnostic(&self) -> String {
        let root = self.root_cause();
        let mut out = format!("error: {root}");
        if let Some(ctx) = self.context() {
            if let Some(file) = &ctx.file {
                out.push_str(&format!("\n  --> file: {file}"));
            }
            let mut pos = Vec::new();
            if let Some(sec) = ctx.section {
                pos.push(format!("section {sec}"));
            }
            if let Some(para) = ctx.paragraph {
                pos.push(format!("paragraph {para}"));
            }
            if let Some(off) = ctx.offset {
                pos.push(format!("byte offset 0x{off:x} ({off})"));
            }
            if !pos.is_empty() {
                out.push_str(&format!("\n  at: {}", pos.join(", ")));
            }
            let hint = ctx.hint.as_deref().unwrap_or_else(|| self.default_hint());
            out.push_str(&format!("\n  hint: {hint}"));
        } else {
            out.push_str(&format!("\n  hint: {}", self.default_hint()));
        }
        out
    }
}

/// Convenience extension trait for attaching [`DiagnosticContext`] to [`Result`] values.
pub trait Hwp2xResultExt<T> {
    fn with_diagnostic(self, ctx: DiagnosticContext) -> Result<T>;
}

impl<T> Hwp2xResultExt<T> for Result<T> {
    fn with_diagnostic(self, ctx: DiagnosticContext) -> Result<T> {
        self.map_err(|e| e.with_context(ctx))
    }
}

pub type Result<T> = std::result::Result<T, Hwp2xError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_context_formatting_and_root_cause() {
        let base = Hwp2xError::InvalidFormat("Corrupt record header".to_string());
        let ctx = DiagnosticContext::new()
            .with_file("report.hwp")
            .with_section(2)
            .with_paragraph(14)
            .with_offset(0x2a0)
            .with_hint("Check BodyText/Section2 zlib stream");
        let wrapped = base.with_context(ctx.clone());

        assert_eq!(wrapped.context(), Some(&ctx));
        assert!(matches!(wrapped.root_cause(), Hwp2xError::InvalidFormat(_)));
        assert_eq!(wrapped.exit_code(), 4);

        let formatted = wrapped.format_diagnostic();
        assert!(formatted.contains("Corrupt record header"));
        assert!(formatted.contains("file: report.hwp"));
        assert!(formatted.contains("section 2"));
        assert!(formatted.contains("paragraph 14"));
        assert!(formatted.contains("0x2a0"));
        assert!(formatted.contains("Check BodyText/Section2 zlib stream"));
    }

    #[test]
    fn result_ext_attaches_diagnostic_and_default_hint() {
        let res: Result<()> = Err(Hwp2xError::LossySaveBlocked("PICTURE".to_string()))
            .with_diagnostic(DiagnosticContext::new().with_file("legacy.hml"));
        let err = res.unwrap_err();
        let diag = err.format_diagnostic();
        assert!(diag.contains("legacy.hml"));
        assert!(diag.contains("--allow-lossy"));
        assert_eq!(err.exit_code(), 1);
    }

    #[test]
    fn deterministic_cli_exit_codes() {
        assert_eq!(Hwp2xError::Command("x".into()).exit_code(), 1);
        assert_eq!(Hwp2xError::Unsupported("encrypted".into()).exit_code(), 3);
        assert_eq!(
            Hwp2xError::Unsupported("encrypted".into())
                .with_context(DiagnosticContext::new().with_file("secret.hwp"))
                .exit_code(),
            3
        );
        assert_eq!(
            Hwp2xError::InvalidFormat("bad header".into()).exit_code(),
            4
        );
    }
}

//! High-level DX Ergonomics, Production Template Engine, and Actionable Bilingual Diagnostics.
//!
//! Modularized into:
//! - [`facade`]: Unified 1-line [`HwpDoc`] facade and [`HwpDocBuilder`]
//! - [`prelude`]: Curated single-import `use hwp2x::dx::prelude::*;`
//! - [`template`]: Split-run-safe [`TemplateEngine`] with filters, conditionals, loops,
//!   dynamic table row cloning, formula shifting/recalculation, and image slot binding
//! - [`diagnostics`]: Structured bilingual (EN/KO) [`HwpDiagnostic`] catalog (`HWP2X-E001..`),
//!   Damerau-Levenshtein + Hangul Jamo [`did_you_mean`], ANSI & JSON renderers, and
//!   `From<&Hwp2xError>` conversion.

pub mod diagnostics;
pub mod facade;
pub mod prelude;
pub mod template;

#[cfg(test)]
mod tests;

pub use diagnostics::{
    DiagnosticCode, DiagnosticLocale, DiagnosticSeverity, DiagnosticSpan, HwpDiagnostic,
    KNOWN_CLI_FLAGS, KNOWN_FORMULA_FUNCTIONS, KNOWN_TEMPLATE_FILTERS, RelatedSpan, SourceSpan,
    damerau_levenshtein, did_you_mean, did_you_mean_limit, suggest_cli_flag,
    suggest_formula_function, suggest_hwpctl_action, suggest_template_filter,
};
pub use facade::{
    DocumentStats, HwpDoc, HwpDocBuilder, RenderFormat, RenderOptions, SaveFormat, SaveOptions,
    TocEntry,
};
pub use template::{
    ImageFitMode, ImageSlotFit, MissingVarPolicy, TemplateContext, TemplateEngine, TemplateImage,
    TemplateOptions, TemplateReport, TemplateSchema, TemplateValue,
};

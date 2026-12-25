//! High-level DX Ergonomics, Production Template Engine, and Actionable Bilingual Diagnostics.
//!
//! Modularized into:
//! - `facade`: Unified 1-line [`HwpDoc`] facade and [`HwpDocBuilder`]
//! - [`prelude`]: Curated single-import `use hwp2x::prelude::*;`
//! - `template`: Split-run-safe [`TemplateEngine`] with filters, conditionals, loops,
//!   dynamic table row cloning, formula shifting/recalculation, and image slot binding
//! - `diagnostics`: Structured bilingual (EN/KO) [`HwpDiagnostic`] catalog (`HWP2X-E001..`),
//!   ANSI & JSON renderers, and `From<&Hwp2xError>` conversion.

pub(crate) mod diagnostics;
pub(crate) mod facade;
pub mod prelude;
pub(crate) mod template;

#[cfg(test)]
mod tests;

pub use diagnostics::{
    DiagnosticCode, DiagnosticLocale, DiagnosticSeverity, DiagnosticSpan, HwpDiagnostic,
    RelatedSpan,
};
pub use facade::{
    DocumentStats, HwpDoc, HwpDocBuilder, RenderFormat, RenderOptions, SaveFormat, SaveOptions,
    TocEntry,
};
pub use template::{
    ImageSlotFit, MissingVarPolicy, TemplateContext, TemplateEngine, TemplateImage,
    TemplateOptions, TemplateReport, TemplateSchema, TemplateValue,
};

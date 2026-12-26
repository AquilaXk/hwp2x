//! Pure-Rust document engine for HWP 5.0, HWP 3.x, HWPX, HML 2.x, and PDF.
//!
//! Built independently from public file format specifications (HWP 5.0 binary format,
//! legacy HWP 3.x format, KS X 6101 / OWPML HWPX standard, HWPML 2.91 XML structure, and
//! ISO 32000-1 PDF 1.4–1.7), providing lossless parsing, deterministic serialization,
//! layout/pagination, SVG/PNG/PDF/HTML5 rendering, validation, and document
//! manipulation.
//!
//! # Quick Start
//!
//! Use [`prelude`] and [`HwpDoc`] for single-import document workflows:
//!
//! ```
//! use hwp2x::prelude::*;
//!
//! let mut doc = HwpDoc::builder()
//!     .title("Quarterly Report")
//!     .heading(1, "Overview")
//!     .paragraph("Prepared for {{team}}.")
//!     .build();
//!
//! let ctx = TemplateContext::new().set("team", "Platform Engineering");
//! doc.render_template(&ctx).unwrap();
//! assert!(doc.plain_text().contains("Platform Engineering"));
//!
//! // Deterministic round-trip via HWPX
//! let hwpx_bytes = doc.to_hwpx().unwrap();
//! let reopened = HwpDoc::from_bytes(&hwpx_bytes).unwrap();
//! assert_eq!(reopened.source_format(), Some(DocumentFormat::Hwpx));
//! assert!(reopened.plain_text().contains("Platform Engineering"));
//! ```
//!
//! # Low-Level Parse, Validate, and Serialize
//!
//! ```
//! use hwp2x::{
//!     Document, ParseLimits, SerializeFormat, SerializeOptions, ValidationProfile,
//!     parse_bytes_with_limits, serialize_document, validate_document,
//! };
//!
//! let doc = Document::sample_demo();
//! let report = validate_document(&doc, &ValidationProfile::default_structural());
//! assert!(report.valid);
//!
//! let hwpx = serialize_document(&doc, &SerializeOptions::for_format(SerializeFormat::Hwpx)).unwrap();
//! let parsed = parse_bytes_with_limits(&hwpx, None, &ParseLimits::standard()).unwrap();
//! assert_eq!(parsed.sections.len(), 1);
//! ```
//!
//! # Cargo Features
//!
//! - `cli` *(enabled by default)*: enables the `hwp2x` CLI binary (`clap` dependency).
//!   Library-only consumers can opt out of CLI dependencies via `default-features = false`.
//! - `wasm`: enables `wasm-bindgen` bindings under the `wasm_api` module.
//!
//! # Public Surface Overview
//!
//! - [`prelude`], [`HwpDoc`], [`HwpDocBuilder`]: High-level ergonomic facade,
//!   split-run-safe [`TemplateEngine`], and bilingual [`HwpDiagnostic`].
//! - [`model`]: Unified Document IR ([`Document`], [`DocumentLossless`]) and measurement
//!   primitives ([`HwpUnit`], [`ColorRef`], [`Margins`], [`RectPx`]).
//! - [`paint`]: Paint IR v2 scene graph ([`PaintDocument`]) and validation.
//! - [`interop`]: Cross-office codecs for DOCX, ODT, RTF, EPUB 3, and XeLaTeX.
//! - Root facade functions: fail-closed parsing ([`parse_bytes_with_limits`], [`ParseLimits`]),
//!   deterministic serialization ([`serialize_document`], [`SerializeOptions`]), layout &
//!   rendering ([`layout_document_to_paint_document`], [`render_paint_document_to_svg`],
//!   [`render_paint_document_to_pngs`], [`render_paint_document_to_pdf`]),
//!   validation ([`validate_document`], [`ValidationProfile`]), PDF import
//!   ([`import_pdf_bytes`], [`PdfImportOptions`]), and CQRS editing ([`DocumentCore`],
//!   [`DocumentBuilder`]).

#![forbid(unsafe_code)]

#[cfg(feature = "cli")]
mod cli;
#[allow(
    dead_code,
    unused_imports,
    clippy::enum_variant_names,
    clippy::upper_case_acronyms,
    clippy::wrong_self_convention
)]
pub(crate) mod document_core;
pub(crate) mod dx;
#[allow(
    dead_code,
    unused_imports,
    clippy::enum_variant_names,
    clippy::upper_case_acronyms,
    clippy::wrong_self_convention
)]
pub(crate) mod emf;
pub(crate) mod error;
pub mod interop;
#[allow(dead_code, unused_imports)]
pub(crate) mod mcp;
pub mod model;
#[allow(dead_code, unused_imports)]
pub(crate) mod ooxml_chart;
pub mod paint;
#[allow(dead_code, unused_imports)]
pub(crate) mod parser;
#[allow(dead_code, unused_imports)]
pub(crate) mod pdf_import;
#[allow(
    dead_code,
    unused_imports,
    clippy::enum_variant_names,
    clippy::upper_case_acronyms,
    clippy::wrong_self_convention
)]
pub(crate) mod renderer;
#[allow(dead_code, unused_imports)]
pub(crate) mod serializer;
pub(crate) mod units;
#[allow(dead_code, unused_imports)]
pub(crate) mod validator;
#[cfg(feature = "wasm")]
pub mod wasm_api;
#[allow(dead_code)]
pub(crate) mod zip_util;

/// Internal CLI binary entry point. Not part of the public library API.
#[cfg(feature = "cli")]
#[doc(hidden)]
pub fn run_cli() -> ! {
    cli::run_cli()
}

/// Ergonomic single-import prelude (`use hwp2x::prelude::*;`).
pub use dx::prelude;

pub use document_core::{
    CHAR_OVERLAP_MAX_SIZE_STEP, CHAR_OVERLAP_MIN_SIZE_STEP, ColumnDefInfo, ConflictPolicy,
    DeepSanitizeOptions, DeepSanitizeReport, DocumentBuilder, DocumentCore, DocumentDiff,
    DocumentEvent, DocumentInfo, EditCommand, InspectReport, KoreanSortOrder, MergeResult,
    ParagraphSliceItem, ParagraphStyle, PiiRedactionReport, QueryBuilder, QueryExpr, QueryOptions,
    QueryResult, RedactionReport, SanitizeOptions, SanitizeReport, ScoredSearchHit, SearchHit,
    ThreatReport, UndoFrameSummary, korean_sort_key,
};
pub use dx::{
    DiagnosticCode, DiagnosticLocale, DiagnosticSeverity, DiagnosticSpan, DocumentStats,
    HwpDiagnostic, HwpDoc, HwpDocBuilder, ImageSlotFit, MissingVarPolicy, RelatedSpan,
    RenderFormat, RenderOptions, SaveFormat, SaveOptions, TemplateContext, TemplateEngine,
    TemplateImage, TemplateOptions, TemplateReport, TemplateSchema, TemplateValue, TocEntry,
};
pub use error::{DiagnosticContext, Hwp2xError, Hwp2xResultExt, Result};
pub use model::{Document, DocumentFormat, DocumentLossless, DocumentVersion};
pub use paint::{PaintDocument, RenderProfile};
pub use parser::{
    ParseLimits, detect_format, parse_bytes, parse_bytes_with_limits, parse_bytes_with_password,
    parse_file, parse_file_with_limits, parse_file_with_password,
};
pub use pdf_import::{
    ImportProfile, PdfImportOptions, PdfImportResult, PdfImportStats, PdfResourceProfile,
    import_pdf_bytes, import_pdf_bytes_with_progress,
};
pub use renderer::{
    font_env::{
        FontCategory, FontEnvironment, HostFontEntry, OpenTypeFontMetrics, ResolvedFontFace,
        SharedFontDb,
    },
    html_export::{
        FixedHtmlOptions, SemanticHtmlOptions, render_document_lossless_to_semantic_html,
        render_document_to_fixed_html, render_document_to_semantic_html,
        render_paint_document_to_fixed_html,
    },
    layout::{layout_document_to_paint_document, layout_lossless_to_paint_document},
    pdf::{
        PdfRenderOptions, PdfTextMode, render_paint_document_to_pdf,
        render_paint_document_to_pdf_with_fonts,
    },
    png::{
        render_paint_document_to_pngs, render_paint_page_to_png,
        render_paint_page_to_png_with_options,
    },
    svg::{
        SvgRenderOptions, render_paint_document_to_svg, render_paint_document_to_svg_with_options,
    },
};
pub use serializer::{
    CipherAlgorithm, EncryptOptions, HtmlLayoutMode, HtmlOptions, Hwp3SerializeOptions,
    Hwp5SerializeOptions, HwpxSerializeOptions, KdfHash, MarkdownOptions, SerializeFormat,
    SerializeOptions, serialize_document, serialize_document_lossless, serialize_hwp5_encrypted,
    serialize_hwp5_lossless_encrypted, serialize_hwpx_encrypted, serialize_hwpx_lossless_encrypted,
};
pub use units::{ColorRef, HwpUnit, Margins, RectPx};
pub use validator::{
    Severity, ValidationFinding, ValidationProfile, ValidationReport, validate_document,
    validate_document_lossless,
};

#[cfg(test)]
mod internal_tests {
    #[path = "campaign2_core_io/tests.rs"]
    mod campaign2_core_io;
    #[path = "campaign2_renderer/tests.rs"]
    mod campaign2_renderer;
    #[path = "deep_parity/tests.rs"]
    mod deep_parity;
    #[path = "document_core_suite/tests.rs"]
    mod document_core_suite;
    #[path = "format_roundtrip/tests.rs"]
    mod format_roundtrip;
    #[path = "graphics_charts/tests.rs"]
    mod graphics_charts;
    #[path = "integration/tests.rs"]
    mod integration;
    #[path = "layout_render/tests.rs"]
    mod layout_render;
    #[path = "milestone/tests.rs"]
    mod milestone;
    #[path = "parser_security/tests.rs"]
    mod parser_security;
    #[path = "wave3_parity/tests.rs"]
    mod wave3_parity;
}

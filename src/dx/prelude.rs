//! Curated single-import prelude (`use hwp2x::dx::prelude::*;`).
//!
//! Re-exports the ergonomic happy-path types across [`HwpDoc`], [`TemplateEngine`],
//! [`HwpDiagnostic`], document construction, queries, validation, rendering, and units
//! without polluting caller namespaces.

pub use crate::document_core::{
    ConflictPolicy, DeepSanitizeOptions, DeepSanitizeReport, DocumentBuilder, DocumentCore,
    DocumentDiff, DocumentInfo, InspectReport, MergeResult, ParagraphStyle, PiiRedactionReport,
    QueryBuilder, QueryExpr, QueryOptions, QueryResult, RedactionReport, SanitizeOptions,
    SanitizeReport, ThreatReport,
};
pub use crate::dx::diagnostics::{
    DiagnosticCode, DiagnosticLocale, DiagnosticSeverity, DiagnosticSpan, HwpDiagnostic,
    RelatedSpan, SourceSpan, damerau_levenshtein, did_you_mean,
};
pub use crate::dx::facade::{
    DocumentStats, HwpDoc, HwpDocBuilder, RenderFormat, RenderOptions, SaveFormat, SaveOptions,
    TocEntry,
};
pub use crate::dx::template::{
    ImageFitMode, ImageSlotFit, MissingVarPolicy, TemplateContext, TemplateEngine, TemplateImage,
    TemplateOptions, TemplateReport, TemplateSchema, TemplateValue,
};
pub use crate::error::{DiagnosticContext, Hwp2xError, Hwp2xResultExt, Result};
pub use crate::model::{Document, DocumentFormat, DocumentVersion};
pub use crate::paint::RenderProfile;
pub use crate::parser::{
    ParseLimits, detect_format, parse_bytes, parse_bytes_with_limits, parse_bytes_with_password,
    parse_file, parse_file_with_limits, parse_file_with_password,
};
pub use crate::pdf_import::{ImportProfile, PdfImportOptions, PdfResourceProfile};
pub use crate::renderer::html_export::{FixedHtmlOptions, SemanticHtmlOptions};
pub use crate::renderer::pdf::PdfRenderOptions;
pub use crate::renderer::svg::SvgRenderOptions;
pub use crate::serializer::{SerializeFormat, SerializeOptions, serialize_document};
pub use crate::units::{ColorRef, HwpUnit, Margins};
pub use crate::validator::{Severity, ValidationProfile, ValidationReport, validate_document};

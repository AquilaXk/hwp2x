//! Curated single-import prelude (`use hwp2x::prelude::*;`).
//!
//! Re-exports the ergonomic happy-path types across [`HwpDoc`], [`TemplateEngine`],
//! [`HwpDiagnostic`], document construction, queries, validation, rendering, and units
//! without polluting caller namespaces.

pub use crate::document_core::{DocumentBuilder, DocumentCore};
pub use crate::dx::diagnostics::{DiagnosticCode, HwpDiagnostic};
pub use crate::dx::facade::{
    HwpDoc, HwpDocBuilder, RenderFormat, RenderOptions, SaveFormat, SaveOptions,
};
pub use crate::dx::template::{TemplateContext, TemplateEngine, TemplateValue};
pub use crate::error::{DiagnosticContext, Hwp2xError, Hwp2xResultExt, Result};
pub use crate::model::{Document, DocumentFormat, DocumentVersion};
pub use crate::paint::RenderProfile;
pub use crate::parser::{
    ParseLimits, detect_format, parse_bytes, parse_bytes_with_limits, parse_bytes_with_password,
    parse_file, parse_file_with_limits, parse_file_with_password,
};
pub use crate::pdf_import::{ImportProfile, PdfImportOptions, PdfResourceProfile};
pub use crate::renderer::html_export::{FixedHtmlOptions, SemanticHtmlOptions};
pub use crate::renderer::pdf::{PdfRenderOptions, PdfTextMode};
pub use crate::renderer::svg::SvgRenderOptions;
pub use crate::serializer::{SerializeFormat, SerializeOptions, serialize_document};
pub use crate::units::{ColorRef, HwpUnit, Margins};
pub use crate::validator::{Severity, ValidationProfile, ValidationReport, validate_document};

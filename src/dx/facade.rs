//! Ultra-ergonomic [`HwpDoc`] unified facade for 1-line HWP / HWPX / HML / HWP3 / PDF workflows.
//!
//! Wraps [`DocumentCore`] alongside optional lossless provenance metadata so developers can open,
//! inspect, query, edit, render templates, recalculate formulas, validate, scan/redact/sanitize,
//! diff/merge, render (SVG/PNG/PDF/HTML5), and save to any supported format with minimal boilerplate.

use crate::document_core::table_calc::{FormulaClock, recalculate_table_with_clock};
use crate::document_core::{
    ConflictPolicy, DeepSanitizeOptions, DeepSanitizeReport, DocumentBuilder, DocumentCore,
    DocumentDiff, DocumentInfo, EditCommand, HwpCtl, InspectReport, MergeResult, ParagraphStyle,
    PiiRedactionReport, QueryBuilder, RedactionReport, SanitizeOptions, SanitizeReport, SearchHit,
    ThreatReport,
};
use crate::dx::template::{
    TemplateContext, TemplateEngine, TemplateOptions, TemplateReport, TemplateSchema,
};
use crate::error::{DiagnosticContext, Hwp2xError, Result};
use crate::model::{
    BinDataItem, Document, DocumentFormat, DocumentLossless, HeadingKind, InlineControl, Paragraph,
    PictureObject, Run, TextWrapMode,
};
use crate::paint::{PaintDocument, RenderProfile};
use crate::parser::{detect_format, hml, hwp3, hwp5, hwpx, parse_bytes_with_password};
use crate::pdf_import::{PdfImportOptions, import_pdf_bytes};
use crate::renderer::html_export::{
    FixedHtmlOptions, SemanticHtmlOptions, render_document_to_fixed_html,
    render_document_to_semantic_html,
};
use crate::renderer::layout::{
    layout_document_to_paint_document, layout_lossless_to_paint_document,
};
use crate::renderer::pdf::{PdfRenderOptions, PdfTextMode, render_paint_document_to_pdf};
use crate::renderer::png::{render_paint_document_to_pngs, render_paint_page_to_png};
use crate::renderer::svg::{
    SvgRenderOptions, render_paint_document_to_svg, render_paint_document_to_svg_with_options,
};
use crate::serializer::{
    Hwp3SerializeOptions, Hwp5SerializeOptions, HwpxSerializeOptions, serialize_hml,
    serialize_hml_lossless, serialize_hwp3_with_options, serialize_hwp5_lossless,
    serialize_hwp5_with_options, serialize_hwpx_lossless, serialize_hwpx_with_options,
};
use crate::units::HwpUnit;
use crate::validator::{ValidationProfile, ValidationReport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Output file format auto-detected by [`HwpDoc::save`] from file extension.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SaveFormat {
    Hwp5,
    Hwpx,
    Hml,
    Hwp3,
    Pdf,
    Svg,
    Png,
    HtmlSemantic,
    HtmlFixed,
    Markdown,
    DocLang,
    PlainText,
}

impl SaveFormat {
    /// Infers [`SaveFormat`] from a filesystem path's extension.
    pub fn from_path(path: impl AsRef<Path>, html_fixed: bool) -> Result<Self> {
        let ext = path
            .as_ref()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "hwp" => Ok(Self::Hwp5),
            "hwpx" => Ok(Self::Hwpx),
            "hml" | "hwpml" => Ok(Self::Hml),
            "hwp3" => Ok(Self::Hwp3),
            "pdf" => Ok(Self::Pdf),
            "svg" => Ok(Self::Svg),
            "png" => Ok(Self::Png),
            "html" | "htm" => Ok(if html_fixed {
                Self::HtmlFixed
            } else {
                Self::HtmlSemantic
            }),
            "md" | "markdown" => Ok(Self::Markdown),
            "dl" | "doclang" => Ok(Self::DocLang),
            "txt" => Ok(Self::PlainText),
            "" => Err(Hwp2xError::InvalidFormat(format!(
                "Cannot auto-detect output format: path `{}` has no file extension",
                path.as_ref().display()
            ))),
            other => Err(Hwp2xError::Unsupported(format!(
                "Unsupported output file extension `.{other}` (expected .hwp, .hwpx, .hml, .hwp3, .pdf, .svg, .png, .html, .md, .dl, or .txt)"
            ))),
        }
    }
}

/// Options controlling [`HwpDoc::save_with`].
#[derive(Debug, Clone)]
pub struct SaveOptions {
    /// Override extension-based format detection if set.
    pub format: Option<SaveFormat>,
    /// Allow lossy lowering when saving to formats such as `.hml` or `.hwp3`.
    pub allow_lossy: bool,
    /// When saving `.html`, emit fixed-layout HTML5 instead of semantic HTML5.
    pub html_fixed: bool,
    /// DPI used when saving `.png` output (default: `150.0`).
    pub dpi: f32,
    /// PDF export options when saving `.pdf`.
    pub pdf: PdfRenderOptions,
    /// SVG export options when saving `.svg`.
    pub svg: SvgRenderOptions,
    /// HWP 5.0 serializer options when saving `.hwp`.
    pub hwp5: Hwp5SerializeOptions,
    /// HWPX serializer options when saving `.hwpx`.
    pub hwpx: HwpxSerializeOptions,
    /// HWP 3.x serializer options when saving `.hwp3`.
    pub hwp3: Hwp3SerializeOptions,
}

impl Default for SaveOptions {
    fn default() -> Self {
        Self {
            format: None,
            allow_lossy: true,
            html_fixed: false,
            dpi: 150.0,
            pdf: PdfRenderOptions::default(),
            svg: SvgRenderOptions::default(),
            hwp5: Hwp5SerializeOptions::default(),
            hwpx: HwpxSerializeOptions::default(),
            hwp3: Hwp3SerializeOptions::default(),
        }
    }
}

impl SaveOptions {
    /// Creates default [`SaveOptions`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Explicitly overrides the output format instead of inferring from file extension.
    pub fn with_format(mut self, format: SaveFormat) -> Self {
        self.format = Some(format);
        self
    }

    /// Controls whether lossy lowering (e.g. when saving to `.hml`/`.hwp3`) is permitted.
    pub fn with_allow_lossy(mut self, allow_lossy: bool) -> Self {
        self.allow_lossy = allow_lossy;
        self
    }

    /// Selects fixed-layout HTML5 (`true`) vs semantic HTML5 (`false`) when saving `.html`.
    pub fn with_html_fixed(mut self, html_fixed: bool) -> Self {
        self.html_fixed = html_fixed;
        self
    }

    /// Sets target rasterization DPI when saving `.png` output.
    pub fn with_dpi(mut self, dpi: f32) -> Self {
        self.dpi = dpi;
        self
    }
}

/// High-level render output format selector.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderFormat {
    Svg,
    Png,
    Pdf,
    PdfSearchable,
    HtmlSemantic,
    HtmlFixed,
}

/// Unified render configuration envelope.
#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub profile: RenderProfile,
    pub dpi: f32,
    pub svg: SvgRenderOptions,
    pub pdf: PdfRenderOptions,
    pub html_semantic: SemanticHtmlOptions,
    pub html_fixed: FixedHtmlOptions,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            profile: RenderProfile::Print,
            dpi: 150.0,
            svg: SvgRenderOptions::default(),
            pdf: PdfRenderOptions::default(),
            html_semantic: SemanticHtmlOptions::default(),
            html_fixed: FixedHtmlOptions::default(),
        }
    }
}

impl RenderOptions {
    /// Creates default [`RenderOptions`] (`RenderProfile::Print`, `150.0` DPI).
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the rendering profile (`Screen` vs `Print`).
    pub fn with_profile(mut self, profile: RenderProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Sets rasterization DPI for PNG rendering.
    pub fn with_dpi(mut self, dpi: f32) -> Self {
        self.dpi = dpi;
        self
    }
}

/// Live Table of Contents entry extracted by [`HwpDoc::toc`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TocEntry {
    pub section: usize,
    pub paragraph: usize,
    pub level: u8,
    pub title: String,
    pub style_id: u16,
}

/// Comprehensive Korean + English document statistics returned by [`HwpDoc::stats`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentStats {
    pub page_count: usize,
    pub section_count: usize,
    pub paragraph_count: usize,
    pub non_empty_paragraph_count: usize,
    pub table_count: usize,
    pub table_cell_count: usize,
    pub picture_count: usize,
    pub equation_count: usize,
    pub footnote_count: usize,
    pub field_count: usize,
    pub char_count_with_spaces: usize,
    pub char_count_without_spaces: usize,
    pub hangul_syllable_count: usize,
    pub hanja_count: usize,
    pub latin_word_count: usize,
    /// Korean whitespace-delimited words (`어절` count, matching Hancom Office document stats).
    pub eojeol_count: usize,
    pub utf16_code_unit_count: usize,
    /// Korean 200-character manuscript page count (`원고지 200자` = `ceil(chars_with_spaces / 200)`).
    pub manuscript_pages_200: usize,
}

/// Ultra-ergonomic unified document facade for `hwp2x`.
///
/// # Example
/// ```
/// use hwp2x::dx::prelude::*;
///
/// let mut doc = HwpDoc::builder()
///     .title("Quarterly Report")
///     .heading(1, "Summary")
///     .paragraph("Hello {{name}}!")
///     .build();
///
/// let ctx = TemplateContext::new().set("name", "Hancom");
/// doc.render_template(&ctx).unwrap();
/// assert!(doc.plain_text().contains("Hello Hancom!"));
/// ```
#[derive(Debug, Clone)]
pub struct HwpDoc {
    core: DocumentCore,
    lossless: Option<DocumentLossless>,
    source_bytes: Option<Vec<u8>>,
    source_format: Option<DocumentFormat>,
    source_path: Option<PathBuf>,
    mutated: bool,
}

impl HwpDoc {
    // =======================================================================
    // Open & Construct
    // =======================================================================

    /// Opens an `.hwp`, `.hwpx`, `.hml`, `.hwp3`, or `.pdf` file from disk, auto-detecting format.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let p = path.as_ref();
        let bytes = std::fs::read(p).map_err(|e| {
            Hwp2xError::Io(e)
                .with_context(DiagnosticContext::new().with_file(p.display().to_string()))
        })?;
        let mut doc = if is_pdf_magic(&bytes) {
            Self::from_pdf(&bytes)?
        } else {
            Self::from_bytes_with_password(&bytes, None).map_err(|e| {
                e.with_context(DiagnosticContext::new().with_file(p.display().to_string()))
            })?
        };
        doc.source_path = Some(p.to_path_buf());
        Ok(doc)
    }

    /// Opens a password-protected `.hwp`, `.hwpx`, or `.hwp3` file from disk.
    pub fn open_with_password(path: impl AsRef<Path>, password: &str) -> Result<Self> {
        let p = path.as_ref();
        let bytes = std::fs::read(p).map_err(|e| {
            Hwp2xError::Io(e)
                .with_context(DiagnosticContext::new().with_file(p.display().to_string()))
        })?;
        let mut doc = Self::from_bytes_with_password(&bytes, Some(password)).map_err(|e| {
            e.with_context(DiagnosticContext::new().with_file(p.display().to_string()))
        })?;
        doc.source_path = Some(p.to_path_buf());
        Ok(doc)
    }

    /// Auto-detects format and parses an HWP 5.0, HWP 3.x, HWPX, HML, or PDF document from bytes.
    pub fn from_bytes(bytes: impl AsRef<[u8]>) -> Result<Self> {
        let raw = bytes.as_ref();
        if is_pdf_magic(raw) {
            return Self::from_pdf(raw);
        }
        Self::from_bytes_with_password(raw, None)
    }

    /// Auto-detects format and parses bytes with an optional decryption password,
    /// retaining lossless metadata & source bytes when available.
    pub fn from_bytes_with_password(
        bytes: impl AsRef<[u8]>,
        password: Option<&str>,
    ) -> Result<Self> {
        let raw = bytes.as_ref();
        let format = detect_format(raw);
        let lossless = match format {
            Some(DocumentFormat::Hwp5) => {
                hwp5::parse_hwp5_lossless_with_password(raw, password).ok()
            }
            Some(DocumentFormat::Hwpx) => hwpx::parse_hwpx_lossless(raw, password).ok(),
            Some(DocumentFormat::Hwp3) => hwp3::parse_hwp3_lossless(raw, password).ok(),
            Some(DocumentFormat::Hml) => std::str::from_utf8(raw)
                .ok()
                .and_then(|s| hml::parse_hml_lossless(s).ok()),
            _ => None,
        };

        let doc = if let Some(ref ll) = lossless {
            ll.document.clone()
        } else {
            parse_bytes_with_password(raw, password)?
        };

        Ok(Self {
            core: DocumentCore::new(doc),
            lossless,
            source_bytes: Some(raw.to_vec()),
            source_format: format,
            source_path: None,
            mutated: false,
        })
    }

    /// Parses a `doclang` document string into a [`HwpDoc`].
    pub fn from_doclang(src: &str) -> Result<Self> {
        let core = DocumentCore::from_doclang(src)?;
        Ok(Self::from_core(core))
    }

    /// Parses a `doclang` document string with initial string variables.
    pub fn from_doclang_with_vars(src: &str, vars: &BTreeMap<String, String>) -> Result<Self> {
        let core = DocumentCore::from_doclang_with_vars(src, vars)?;
        Ok(Self::from_core(core))
    }

    /// Imports a PDF document from raw bytes using default [`PdfImportOptions`].
    pub fn from_pdf(bytes: &[u8]) -> Result<Self> {
        Self::from_pdf_with_options(bytes, &PdfImportOptions::default())
    }

    /// Imports a PDF document from raw bytes using explicit [`PdfImportOptions`].
    pub fn from_pdf_with_options(bytes: &[u8], opts: &PdfImportOptions) -> Result<Self> {
        let imported = import_pdf_bytes(bytes, opts)?;
        Ok(Self {
            core: DocumentCore::new(imported.document),
            lossless: None,
            source_bytes: Some(bytes.to_vec()),
            source_format: None,
            source_path: None,
            mutated: false,
        })
    }

    /// Wraps an existing [`Document`] in an [`HwpDoc`].
    pub fn from_document(doc: Document) -> Self {
        Self::from_core(DocumentCore::new(doc))
    }

    /// Wraps an existing [`DocumentCore`] in an [`HwpDoc`].
    pub fn from_core(core: DocumentCore) -> Self {
        Self {
            core,
            lossless: None,
            source_bytes: None,
            source_format: None,
            source_path: None,
            mutated: false,
        }
    }

    /// Creates a blank single-section A4 document.
    pub fn blank() -> Self {
        Self::from_document(Document::new_blank())
    }

    /// Starts a fluent [`HwpDocBuilder`] for constructing a rich document from scratch.
    pub fn builder() -> HwpDocBuilder {
        HwpDocBuilder::new()
    }

    // =======================================================================
    // Inner Access & Conversions
    // =======================================================================

    pub fn core(&self) -> &DocumentCore {
        &self.core
    }

    pub fn core_mut(&mut self) -> &mut DocumentCore {
        self.mutated = true;
        &mut self.core
    }

    pub fn document(&self) -> &Document {
        self.core.document()
    }

    pub fn document_mut(&mut self) -> &mut Document {
        self.mutated = true;
        self.core.document_mut()
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    pub fn source_format(&self) -> Option<DocumentFormat> {
        self.source_format
    }

    pub fn source_bytes(&self) -> Option<&[u8]> {
        self.source_bytes.as_deref()
    }

    pub fn revision(&self) -> u64 {
        self.core.revision()
    }

    /// Consumes this facade and returns the underlying [`DocumentCore`].
    pub fn into_core(self) -> DocumentCore {
        self.core
    }

    /// Consumes this facade and returns the underlying [`Document`].
    pub fn into_document(self) -> Document {
        self.core.document().clone()
    }

    /// Returns a synced [`DocumentLossless`] snapshot when lossless provenance is present.
    fn synced_lossless(&self) -> Option<DocumentLossless> {
        self.lossless.as_ref().map(|ll| {
            let mut copy = ll.clone();
            if self.mutated {
                copy.document = self.core.document().clone();
            }
            copy
        })
    }

    // =======================================================================
    // Read, Stats, TOC, Query & Text/Markup Outputs
    // =======================================================================

    pub fn info(&self) -> DocumentInfo {
        self.core.info()
    }

    pub fn inspect(&self) -> InspectReport {
        self.core.inspect()
    }

    /// Computes real-time document statistics including Korean `eojeol` (`어절`)
    /// and 200-char manuscript pages (`원고지 200자`).
    pub fn stats(&self) -> DocumentStats {
        compute_document_stats(&self.core)
    }

    /// Extracts a live Table of Contents from outline/heading paragraphs.
    pub fn toc(&self) -> Vec<TocEntry> {
        extract_toc(self.core.document())
    }

    pub fn plain_text(&self) -> String {
        self.core.to_plain_text()
    }

    /// Renders rich GFM Markdown representation of the document (headings, lists, tables, emphasis).
    pub fn markdown(&self) -> String {
        crate::serializer::serialize_markdown(self.core.document())
            .unwrap_or_else(|_| self.core.to_markdown())
    }

    /// Alias for [`Self::markdown`].
    pub fn to_markdown(&self) -> String {
        self.markdown()
    }

    /// Renders clean, accessible semantic HTML5 (`<article>`, `<h1>..<h6>`, `<table>`, `<figure>`).
    pub fn html_semantic(&self) -> Result<String> {
        self.html_semantic_with(&SemanticHtmlOptions::default())
    }

    /// Renders semantic HTML5 with explicit [`SemanticHtmlOptions`].
    pub fn html_semantic_with(&self, opts: &SemanticHtmlOptions) -> Result<String> {
        render_document_to_semantic_html(self.core.document(), opts)
    }

    /// Renders print-ready fixed-layout HTML5 with exact page frames and selectable text overlay.
    pub fn html_fixed(&self) -> String {
        self.html_fixed_with(&FixedHtmlOptions::default())
    }

    /// Renders fixed-layout HTML5 with explicit [`FixedHtmlOptions`].
    pub fn html_fixed_with(&self, opts: &FixedHtmlOptions) -> String {
        render_document_to_fixed_html(self.core.document(), opts)
    }

    /// Exports `doclang` representation.
    pub fn doclang(&self) -> String {
        self.core.to_doclang()
    }

    /// Alias for [`Self::doclang`].
    pub fn to_doclang(&self) -> String {
        self.doclang()
    }

    /// Exports all tables as OTSL strings.
    pub fn otsl_tables(&self) -> Vec<String> {
        self.core.export_otsl_tables()
    }

    pub fn fields(&self) -> Vec<String> {
        self.core.field_list()
    }

    pub fn field(&self, name: &str) -> Option<String> {
        self.core.get_field_text(name)
    }

    pub fn search(&self, needle: &str) -> Vec<SearchHit> {
        self.core.search(needle)
    }

    pub fn query(&self) -> QueryBuilder<'_> {
        self.core.query()
    }

    // =======================================================================
    // Paint IR, SVG, PNG, PDF & Multi-Format Binary Export
    // =======================================================================

    /// Lays out and paginates this document into Paint IR v2 [`PaintDocument`].
    pub fn paint_document(&self, profile: RenderProfile) -> PaintDocument {
        if let Some(ll) = self.synced_lossless()
            && !self.mutated
        {
            layout_lossless_to_paint_document(&ll, profile.into())
        } else {
            layout_document_to_paint_document(self.core.document(), profile.into())
        }
    }

    /// Renders every page into deterministic layered SVG strings.
    pub fn svg_pages(&self) -> Vec<String> {
        let paint = self.paint_document(RenderProfile::Screen);
        render_paint_document_to_svg(&paint)
    }

    /// Renders every page into SVG strings with explicit [`SvgRenderOptions`].
    pub fn svg_pages_with(&self, opts: &SvgRenderOptions) -> Vec<String> {
        let paint = self.paint_document(RenderProfile::Screen);
        render_paint_document_to_svg_with_options(&paint, opts)
    }

    /// Renders a single 0-based page to SVG, returning `None` if `page` is out of range.
    pub fn render_svg(&self, page: usize) -> Option<String> {
        self.svg_pages().into_iter().nth(page)
    }

    /// Renders every page to anti-aliased RGBA PNG byte vectors at `dpi`.
    pub fn png_pages(&self, dpi: f32) -> Result<Vec<Vec<u8>>> {
        let paint = self.paint_document(RenderProfile::Print);
        render_paint_document_to_pngs(&paint, dpi)
    }

    /// Renders a single 0-based page to RGBA PNG bytes at `dpi`.
    pub fn render_png(&self, page: usize, dpi: f32) -> Result<Vec<u8>> {
        let paint = self.paint_document(RenderProfile::Print);
        let p = paint.pages.get(page).ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!(
                "Page index {page} out of range (total pages: {})",
                paint.pages.len()
            ))
        })?;
        render_paint_page_to_png(p, &paint.resources, dpi)
    }

    /// Renders deterministic PDF 1.7 bytes using default [`PdfRenderOptions`].
    pub fn pdf_bytes(&self) -> Result<Vec<u8>> {
        self.pdf_bytes_with(&PdfRenderOptions::default())
    }

    /// Renders deterministic PDF 1.7 bytes with explicit [`PdfRenderOptions`].
    pub fn pdf_bytes_with(&self, opts: &PdfRenderOptions) -> Result<Vec<u8>> {
        let paint = self.paint_document(RenderProfile::Print);
        let mut effective = opts.clone();
        if effective.title.is_none() && !self.core.document().summary.title.is_empty() {
            effective.title = Some(self.core.document().summary.title.clone());
        }
        if effective.author.is_none() && !self.core.document().summary.author.is_empty() {
            effective.author = Some(self.core.document().summary.author.clone());
        }
        render_paint_document_to_pdf(&paint, &effective)
    }

    /// Renders PDF 1.7 with pixel-exact vector outlines PLUS an invisible searchable text layer
    /// (`PdfTextMode::SearchableOutlines`).
    pub fn pdf_searchable_bytes(&self) -> Result<Vec<u8>> {
        let opts = PdfRenderOptions {
            text_mode: PdfTextMode::SearchableOutlines,
            text_as_paths: false,
            ..PdfRenderOptions::default()
        };
        self.pdf_bytes_with(&opts)
    }

    /// Serializes to HWP 5.0 binary bytes.
    pub fn to_hwp5(&self) -> Result<Vec<u8>> {
        self.to_hwp5_with(&Hwp5SerializeOptions::default())
    }

    /// Serializes to HWP 5.0 binary bytes with explicit [`Hwp5SerializeOptions`].
    pub fn to_hwp5_with(&self, opts: &Hwp5SerializeOptions) -> Result<Vec<u8>> {
        if let Some(ll) = self.synced_lossless()
            && !self.mutated
        {
            serialize_hwp5_lossless(&ll, opts)
        } else {
            serialize_hwp5_with_options(self.core.document(), opts)
        }
    }

    /// Serializes to HWPX (KS X 6101 / OWPML ZIP) bytes.
    pub fn to_hwpx(&self) -> Result<Vec<u8>> {
        self.to_hwpx_with(&HwpxSerializeOptions::default())
    }

    /// Serializes to HWPX bytes with explicit [`HwpxSerializeOptions`].
    pub fn to_hwpx_with(&self, opts: &HwpxSerializeOptions) -> Result<Vec<u8>> {
        if let Some(ll) = self.synced_lossless()
            && !self.mutated
        {
            serialize_hwpx_lossless(&ll, opts)
        } else {
            serialize_hwpx_with_options(self.core.document(), opts)
        }
    }

    /// Serializes to HML 2.x XML string (permitting lossy fallback by default for ergonomic DX).
    pub fn to_hml(&self) -> Result<String> {
        self.to_hml_with(true)
    }

    /// Serializes to HML 2.x XML string with explicit `allow_lossy` control.
    pub fn to_hml_with(&self, allow_lossy: bool) -> Result<String> {
        if let Some(ll) = self.synced_lossless()
            && !self.mutated
        {
            serialize_hml_lossless(&ll, allow_lossy)
        } else {
            serialize_hml(self.core.document(), allow_lossy)
        }
    }

    /// Serializes to legacy HWP 3.x binary bytes.
    pub fn to_hwp3(&self) -> Result<Vec<u8>> {
        self.to_hwp3_with(&Hwp3SerializeOptions::default())
    }

    /// Serializes to HWP 3.x binary bytes with explicit [`Hwp3SerializeOptions`].
    pub fn to_hwp3_with(&self, opts: &Hwp3SerializeOptions) -> Result<Vec<u8>> {
        serialize_hwp3_with_options(self.core.document(), opts)
    }

    /// Saves the document to `path`, auto-detecting target format from its extension
    /// (`.hwp`, `.hwpx`, `.hml`, `.hwp3`, `.pdf`, `.svg`, `.png`, `.html`, `.md`, `.dl`, `.txt`)
    /// using an atomic temp-file write + rename.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<SaveFormat> {
        self.save_with(path, &SaveOptions::default())
    }

    /// Saves the document to `path` with explicit [`SaveOptions`].
    pub fn save_with(&self, path: impl AsRef<Path>, opts: &SaveOptions) -> Result<SaveFormat> {
        let p = path.as_ref();
        let format = match opts.format {
            Some(f) => f,
            None => SaveFormat::from_path(p, opts.html_fixed)?,
        };

        let bytes: Vec<u8> = match format {
            SaveFormat::Hwp5 => self.to_hwp5_with(&opts.hwp5)?,
            SaveFormat::Hwpx => self.to_hwpx_with(&opts.hwpx)?,
            SaveFormat::Hml => self.to_hml_with(opts.allow_lossy)?.into_bytes(),
            SaveFormat::Hwp3 => self.to_hwp3_with(&opts.hwp3)?,
            SaveFormat::Pdf => self.pdf_bytes_with(&opts.pdf)?,
            SaveFormat::Svg => {
                let pages = self.svg_pages_with(&opts.svg);
                pages.into_iter().next().unwrap_or_default().into_bytes()
            }
            SaveFormat::Png => {
                let pages = self.png_pages(opts.dpi)?;
                pages.into_iter().next().unwrap_or_default()
            }
            SaveFormat::HtmlSemantic => self.html_semantic()?.into_bytes(),
            SaveFormat::HtmlFixed => self.html_fixed().into_bytes(),
            SaveFormat::Markdown => self.markdown().into_bytes(),
            SaveFormat::DocLang => self.doclang().into_bytes(),
            SaveFormat::PlainText => self.plain_text().into_bytes(),
        };

        atomic_write_file(p, &bytes).map_err(|e| {
            Hwp2xError::Io(e)
                .with_context(DiagnosticContext::new().with_file(p.display().to_string()))
        })?;
        Ok(format)
    }

    // =======================================================================
    // Fluent Analysis, Security, Diff/Merge, Formulas & Template Mutations
    // =======================================================================

    /// Validates document structural integrity against `profile`.
    pub fn validate(&self, profile: &ValidationProfile) -> ValidationReport {
        self.core.validate(profile)
    }

    /// Scans for hidden text, prompt injection, BiDi/stego Unicode, PII, scripts, and OLE risks.
    pub fn scan_threats(&self) -> ThreatReport {
        self.core.scan_threats()
    }

    /// Redacts all occurrences of `pattern` with `replacement`.
    pub fn redact(&mut self, pattern: &str, replacement: &str) -> RedactionReport {
        self.mutated = true;
        self.core.redact(pattern, replacement)
    }

    /// Alias for [`Self::redact`].
    pub fn replace_all(&mut self, pattern: &str, replacement: &str) -> RedactionReport {
        self.redact(pattern, replacement)
    }

    /// Irreversibly redacts all detected PII with `"[REDACTED]"`.
    pub fn redact_pii(&mut self) -> PiiRedactionReport {
        self.redact_pii_with("[REDACTED]")
    }

    /// Irreversibly redacts all detected PII with a custom `replacement` string.
    pub fn redact_pii_with(&mut self, replacement: &str) -> PiiRedactionReport {
        self.mutated = true;
        self.core.redact_pii(replacement)
    }

    /// Strips metadata using default [`SanitizeOptions`].
    pub fn sanitize(&mut self) -> SanitizeReport {
        self.sanitize_with(&SanitizeOptions::default())
    }

    /// Strips metadata and optional headers/footers/fields using explicit [`SanitizeOptions`].
    pub fn sanitize_with(&mut self, opts: &SanitizeOptions) -> SanitizeReport {
        self.mutated = true;
        self.core.sanitize(opts)
    }

    /// Runs deep security sanitization (hidden text, BiDi/zero-width chars, scripts, orphan BinData).
    pub fn sanitize_deep(&mut self, opts: &DeepSanitizeOptions) -> DeepSanitizeReport {
        self.mutated = true;
        self.core.sanitize_deep(opts)
    }

    /// Computes a structural diff against `other`.
    pub fn diff(&self, other: &HwpDoc) -> DocumentDiff {
        self.core.diff(&other.core)
    }

    /// Performs a structural 3-way merge using `base`, `self` (ours), and `theirs`.
    pub fn merge(&self, base: &HwpDoc, theirs: &HwpDoc, policy: ConflictPolicy) -> MergeResult {
        self.core
            .merge_with(base.document(), theirs.document(), policy)
    }

    /// Recalculates all formulas across every table (including nested tables, headers, footers,
    /// textboxes, shapes, and footnotes), returning the total number of evaluated formula cells.
    pub fn recalculate_formulas(&mut self) -> Result<usize> {
        self.recalculate_formulas_with_clock(FormulaClock::default())
    }

    /// Recalculates all table formulas with an injected deterministic [`FormulaClock`].
    pub fn recalculate_formulas_with_clock(&mut self, clock: FormulaClock) -> Result<usize> {
        self.mutated = true;
        let doc = self.core.document_mut();
        let mut total = 0usize;
        for sec in &mut doc.sections {
            total += recalc_paragraphs_recursive(&mut sec.paragraphs, clock)?;
            for h in &mut sec.headers {
                total += recalc_paragraphs_recursive(&mut h.paragraphs, clock)?;
            }
            for f in &mut sec.footers {
                total += recalc_paragraphs_recursive(&mut f.paragraphs, clock)?;
            }
            for mp in &mut sec.master_pages {
                total += recalc_paragraphs_recursive(&mut mp.paragraphs, clock)?;
            }
        }
        Ok(total)
    }

    /// Binds template placeholders, conditionals, loops, dynamic table rows, and image slots
    /// in-place using [`TemplateEngine`] and default [`TemplateOptions`].
    pub fn render_template(&mut self, ctx: &TemplateContext) -> Result<TemplateReport> {
        self.render_template_with(ctx, &TemplateOptions::default())
    }

    /// Binds template directives in-place with explicit [`TemplateOptions`].
    pub fn render_template_with(
        &mut self,
        ctx: &TemplateContext,
        opts: &TemplateOptions,
    ) -> Result<TemplateReport> {
        self.mutated = true;
        let doc = self.core.document_mut();
        TemplateEngine::render_with_options(doc, ctx, opts)
    }

    /// Dry-run inspection discovering all template variables, loops, conditionals, image slots,
    /// and ClickHere fields.
    pub fn inspect_template(&self) -> TemplateSchema {
        TemplateEngine::inspect(self.core.document())
    }

    /// Sets the value of a named ClickHere / MailMerge field everywhere in the document.
    pub fn set_field(
        &mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<&mut Self> {
        self.mutated = true;
        self.core.execute(EditCommand::PutFieldText {
            name: name.into(),
            text: value.into(),
        })?;
        Ok(self)
    }

    /// Fills multiple named fields in a single atomic transaction, returning how many succeeded.
    pub fn fill_fields<K, V>(&mut self, entries: impl IntoIterator<Item = (K, V)>) -> Result<usize>
    where
        K: Into<String>,
        V: Into<String>,
    {
        self.mutated = true;
        self.core.begin_transaction("FillFields");
        let mut count = 0usize;
        for (k, v) in entries {
            if self
                .core
                .execute(EditCommand::PutFieldText {
                    name: k.into(),
                    text: v.into(),
                })
                .is_ok()
            {
                count += 1;
            }
        }
        let _ = self.core.commit_transaction()?;
        Ok(count)
    }

    /// Runs a batch of edits inside an atomic [`DocumentCore`] transaction.
    pub fn edit<F, R>(&mut self, label: impl Into<String>, f: F) -> Result<R>
    where
        F: FnOnce(&mut DocumentCore) -> Result<R>,
    {
        self.mutated = true;
        self.core.begin_transaction(label);
        match f(&mut self.core) {
            Ok(val) => {
                let _ = self.core.commit_transaction()?;
                Ok(val)
            }
            Err(err) => {
                let _ = self.core.rollback_transaction();
                Err(err)
            }
        }
    }

    /// Opens an `hwpctl` action controller over the underlying [`DocumentCore`].
    pub fn hwpctl(&mut self) -> HwpCtl<'_> {
        self.mutated = true;
        self.core.hwpctl()
    }

    pub fn undo(&mut self) -> bool {
        self.mutated = true;
        self.core.undo()
    }

    pub fn redo(&mut self) -> bool {
        self.mutated = true;
        self.core.redo()
    }
}

// ===========================================================================
// Fluent `HwpDocBuilder` Wrapper
// ===========================================================================

/// Fluent builder returned by [`HwpDoc::builder`] with `.build() -> HwpDoc`.
#[derive(Debug, Clone, Default)]
pub struct HwpDocBuilder {
    inner: DocumentBuilder,
    pending_images: Vec<(Vec<u8>, String, f64, f64, String)>,
}

impl HwpDocBuilder {
    pub fn new() -> Self {
        Self {
            inner: DocumentBuilder::new(),
            pending_images: Vec::new(),
        }
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.inner = self.inner.title(title);
        self
    }

    pub fn author(mut self, author: impl Into<String>) -> Self {
        self.inner = self.inner.author(author);
        self
    }

    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.inner = self.inner.subject(subject);
        self
    }

    pub fn keywords(mut self, keywords: impl Into<String>) -> Self {
        self.inner = self.inner.keywords(keywords);
        self
    }

    pub fn page_size(mut self, width_mm: f64, height_mm: f64, landscape: bool) -> Self {
        self.inner = self.inner.page_size(width_mm, height_mm, landscape);
        self
    }

    pub fn header(mut self, text: impl Into<String>) -> Self {
        self.inner = self.inner.header(text);
        self
    }

    pub fn footer(mut self, text: impl Into<String>) -> Self {
        self.inner = self.inner.footer(text);
        self
    }

    pub fn new_section(mut self) -> Self {
        self.inner = self.inner.new_section();
        self
    }

    pub fn heading(mut self, level: u8, text: impl Into<String>) -> Self {
        self.inner = self.inner.heading(level, text);
        self
    }

    pub fn paragraph(mut self, text: impl Into<String>) -> Self {
        self.inner = self.inner.paragraph(text);
        self
    }

    pub fn styled_paragraph(mut self, text: impl Into<String>, style: ParagraphStyle) -> Self {
        self.inner = self.inner.styled_paragraph(text, style);
        self
    }

    pub fn table_from_rows<H, R, C>(
        mut self,
        headers: impl IntoIterator<Item = H>,
        rows: impl IntoIterator<Item = R>,
    ) -> Self
    where
        H: Into<String>,
        R: IntoIterator<Item = C>,
        C: Into<String>,
    {
        self.inner = self.inner.table_from_rows(headers, rows);
        self
    }

    pub fn equation(mut self, script: impl Into<String>) -> Self {
        self.inner = self.inner.equation(script);
        self
    }

    pub fn field(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner = self.inner.field(name, value);
        self
    }

    pub fn labeled_field(
        mut self,
        label: impl Into<String>,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.inner = self.inner.labeled_field(label, name, value);
        self
    }

    /// Appends an inline picture paragraph with explicit dimensions (in mm) and optional alt text.
    pub fn image(
        mut self,
        bytes: Vec<u8>,
        ext: impl Into<String>,
        width_mm: f64,
        height_mm: f64,
        alt_text: impl Into<String>,
    ) -> Self {
        self.pending_images.push((
            bytes,
            ext.into().trim_start_matches('.').to_ascii_lowercase(),
            width_mm,
            height_mm,
            alt_text.into(),
        ));
        self
    }

    pub fn page_break(mut self) -> Self {
        self.inner = self.inner.page_break();
        self
    }

    /// Finalizes and returns the constructed [`Document`].
    pub fn build_document(self) -> Document {
        let mut doc = self.inner.build();
        for (bytes, ext, w_mm, h_mm, alt_text) in self.pending_images {
            let next_id = doc
                .doc_info
                .bin_data
                .iter()
                .map(|b| b.id)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            doc.doc_info.bin_data.push(BinDataItem {
                id: next_id,
                name: format!("BIN{next_id:04}.{ext}"),
                ext,
                data: bytes,
            });
            let pic_para = Paragraph {
                runs: vec![Run::control(
                    0,
                    InlineControl::Picture(PictureObject {
                        bin_item_id: next_id,
                        width: HwpUnit::from_mm(w_mm),
                        height: HwpUnit::from_mm(h_mm),
                        treat_as_char: true,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        alt_text,
                    }),
                )],
                ..Paragraph::default()
            };
            if let Some(sec) = doc.sections.last_mut() {
                sec.paragraphs.push(pic_para);
            }
        }
        doc
    }

    /// Finalizes and wraps directly in a [`DocumentCore`].
    pub fn build_core(self) -> DocumentCore {
        DocumentCore::new(self.build_document())
    }

    /// Finalizes and wraps directly in an ergonomic [`HwpDoc`].
    pub fn build(self) -> HwpDoc {
        HwpDoc::from_document(self.build_document())
    }
}

// ===========================================================================
// Internal Helpers: Stats, TOC, Formula Traversal, Atomic File Write
// ===========================================================================

fn is_pdf_magic(bytes: &[u8]) -> bool {
    let prefix = if bytes.len() > 1024 {
        &bytes[..1024]
    } else {
        bytes
    };
    prefix.windows(5).any(|w| w == b"%PDF-")
}

fn atomic_write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("output");
    let pid = std::process::id();
    let tmp_name = format!(".{file_name}.hwp2x.{pid}.tmp");
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    std::fs::write(&tmp_path, bytes)?;
    if let Err(_rename_err) = std::fs::rename(&tmp_path, path) {
        // Fallback if cross-device or platform rename constraint occurs
        let _ = std::fs::remove_file(&tmp_path);
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

fn recalc_paragraphs_recursive(paragraphs: &mut [Paragraph], clock: FormulaClock) -> Result<usize> {
    let mut evaluated = 0usize;
    for p in paragraphs {
        for run in &mut p.runs {
            if let Some(ctrl) = &mut run.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                evaluated +=
                                    recalc_paragraphs_recursive(&mut cell.paragraphs, clock)?;
                            }
                        }
                        let rep = recalculate_table_with_clock(tbl, clock)?;
                        evaluated += rep.evaluated_cells;
                    }
                    InlineControl::TextBox(tb) => {
                        evaluated += recalc_paragraphs_recursive(&mut tb.paragraphs, clock)?;
                    }
                    InlineControl::Shape(sh) => {
                        evaluated += recalc_paragraphs_recursive(&mut sh.paragraphs, clock)?;
                    }
                    InlineControl::Footnote(fn_obj) => {
                        evaluated += recalc_paragraphs_recursive(&mut fn_obj.paragraphs, clock)?;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(evaluated)
}

fn extract_toc(doc: &Document) -> Vec<TocEntry> {
    let mut entries = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let title = p.plain_text().trim().to_string();
            if title.is_empty() {
                continue;
            }
            if let Some(ps) = doc.doc_info.para_shapes.get(usize::from(p.para_shape_id))
                && ps.heading_kind == HeadingKind::Outline
            {
                entries.push(TocEntry {
                    section: s_idx,
                    paragraph: p_idx,
                    level: ps.heading_level + 1,
                    title,
                    style_id: p.style_id,
                });
            }
        }
    }
    entries
}

fn compute_document_stats(core: &DocumentCore) -> DocumentStats {
    let doc = core.document();
    let mut stats = DocumentStats {
        page_count: core.page_count(),
        section_count: doc.sections.len(),
        ..DocumentStats::default()
    };

    for sec in &doc.sections {
        for p in &sec.paragraphs {
            tally_stats_paragraph(p, &mut stats);
        }
    }

    stats.manuscript_pages_200 = stats.char_count_with_spaces.div_ceil(200);
    stats
}

fn tally_stats_paragraph(p: &Paragraph, stats: &mut DocumentStats) {
    stats.paragraph_count += 1;
    let mut para_text = String::new();

    for run in &p.runs {
        if !run.text.is_empty() {
            para_text.push_str(&run.text);
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    stats.table_count += 1;
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            stats.table_cell_count += 1;
                            for cp in &cell.paragraphs {
                                tally_stats_paragraph(cp, stats);
                            }
                        }
                    }
                }
                InlineControl::Picture(_) => stats.picture_count += 1,
                InlineControl::Equation(_) => stats.equation_count += 1,
                InlineControl::Field(f) => {
                    stats.field_count += 1;
                    if !f.text.is_empty() {
                        para_text.push_str(&f.text);
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    stats.footnote_count += 1;
                    for cp in &fn_obj.paragraphs {
                        tally_stats_paragraph(cp, stats);
                    }
                }
                InlineControl::TextBox(tb) => {
                    for cp in &tb.paragraphs {
                        tally_stats_paragraph(cp, stats);
                    }
                }
                InlineControl::Shape(sh) => {
                    for cp in &sh.paragraphs {
                        tally_stats_paragraph(cp, stats);
                    }
                }
                _ => {}
            }
        }
    }

    if !para_text.trim().is_empty() {
        stats.non_empty_paragraph_count += 1;
    }

    let mut in_latin_word = false;
    for ch in para_text.chars() {
        stats.char_count_with_spaces += 1;
        stats.utf16_code_unit_count += ch.len_utf16();
        if !ch.is_whitespace() {
            stats.char_count_without_spaces += 1;
        }
        let code = ch as u32;
        if (0xAC00..=0xD7A3).contains(&code) {
            stats.hangul_syllable_count += 1;
            in_latin_word = false;
        } else if (0x4E00..=0x9FFF).contains(&code) || (0x3400..=0x4DBF).contains(&code) {
            stats.hanja_count += 1;
            in_latin_word = false;
        } else if ch.is_ascii_alphanumeric() {
            if !in_latin_word {
                stats.latin_word_count += 1;
                in_latin_word = true;
            }
        } else {
            in_latin_word = false;
        }
    }

    stats.eojeol_count += para_text.split_whitespace().count();
}

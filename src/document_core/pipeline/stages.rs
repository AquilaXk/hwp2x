//! Composable DX [`DocumentPipeline`] builder and declarative stage execution engine.
//!
//! Supports declarative multi-stage chains across parsing, Hancom quirk normalization,
//! split-run-safe template binding, sandboxed `HwpScript` execution, recursive table
//! formula recalculation, automated repair (`auto_fix_document`), multi-profile validation,
//! threat & PII scanning/redaction, metadata sanitization, watermarking, multi-format
//! serialization, Paint IR v2 PDF/PNG/SVG rendering, and RAG JSONL export — with both
//! [`ErrorMode::FailFast`] and [`ErrorMode::CollectAll`] semantics.
//!
//! 100% pure-Rust and WASM-safe (`std::time::Instant` strictly guarded behind
//! `#[cfg(not(target_arch = "wasm32"))]`).

use crate::document_core::DocumentCore;
use crate::document_core::pipeline::cache::{
    CachedPayload, StageCache, StageCacheKey, hash_bytes, hash_document,
};
use crate::document_core::rag::{ChunkOptions, chunk_document_to_jsonl};
use crate::document_core::scripting::{VmLimits, run_script_transaction};
use crate::document_core::security::{
    PiiRedactionReport, SanitizeOptions, SanitizeReport, ThreatReport, redact_pii,
    sanitize_document, scan_threats,
};
use crate::document_core::table_calc::{FormulaClock, recalculate_table_with_clock};
use crate::dx::template::{TemplateContext, TemplateEngine, TemplateOptions, TemplateReport};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, DocumentLossless, InlineControl, Paragraph, WatermarkSpec};
use crate::paint::PaintDocument;
use crate::parser::compat::{QuirkOptions, QuirkReport, normalize_document_quirks_with_options};
use crate::parser::parse_bytes_with_password;
use crate::renderer::layout::{
    RenderProfile, layout_document_to_paint_document, layout_lossless_to_paint_document,
};
use crate::renderer::pdf::{PdfRenderOptions, render_paint_document_to_pdf};
use crate::renderer::png::render_paint_document_to_pngs;
use crate::renderer::svg::{SvgRenderOptions, render_paint_document_to_svg_with_options};
use crate::serializer::{SerializeFormat, SerializeOptions, serialize_document};
use crate::validator::pro::{AutoFixOptions, AutoFixReport, auto_fix_document};
use crate::validator::{ValidationProfile, ValidationReport, validate_document};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default PII replacement token used by [`PipelineStage::RedactPii`].
pub const DEFAULT_PII_REPLACEMENT: &str = "[REDACTED]";

/// WASM-safe monotonic microsecond stopwatch (zero `std::time` calls on `wasm32`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Stopwatch {
    start: std::time::Instant,
}

#[cfg(not(target_arch = "wasm32"))]
impl Stopwatch {
    pub(crate) fn start() -> Self {
        Self {
            start: std::time::Instant::now(),
        }
    }

    pub(crate) fn elapsed_us(&self) -> u64 {
        self.start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct Stopwatch;

#[cfg(target_arch = "wasm32")]
impl Stopwatch {
    pub(crate) fn start() -> Self {
        Self
    }

    pub(crate) fn elapsed_us(&self) -> u64 {
        0
    }
}

/// Error-handling mode governing pipeline and DAG stage failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorMode {
    /// Abort immediately upon the first failing stage.
    #[default]
    FailFast,
    /// Record failures and continue executing subsequent eligible stages.
    CollectAll,
}

/// Execution outcome of an individual pipeline or DAG stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageStatus {
    Succeeded,
    CacheHit,
    Failed,
    Skipped,
}

/// Declarative stage in a [`DocumentPipeline`] or [`crate::document_core::pipeline::PipelineDag`].
#[derive(Debug, Clone)]
pub enum PipelineStage {
    /// Parses raw input bytes (`HWP 5.0`, `HWP 3.x`, `HWPX`, `HML`) into a canonical [`Document`].
    Parse,
    /// Normalizes Hancom version quirks, PUA symbols, zero-width columns, and dangling IDs.
    NormalizeQuirks,
    /// Normalizes Hancom quirks with explicit [`QuirkOptions`].
    NormalizeQuirksWith(QuirkOptions),
    /// Binds split-run-safe template placeholders, loops, conditionals, and image slots.
    BindTemplate(TemplateContext),
    /// Executes a sandboxed `HwpScript` program against the document inside an atomic transaction.
    RunScript(String),
    /// Recursively recalculates all table formulas in dependency topological order.
    RecalcFormulas,
    /// Repairs structural, table, geometry, hyperlink, heading, and style issues.
    AutoFix(AutoFixOptions),
    /// Validates the document against the specified [`ValidationProfile`].
    Validate(ValidationProfile),
    /// Scans the document for hidden text, prompt injection, BiDi/stego Unicode, scripts, and PII.
    ScanThreats,
    /// Redacts all detected PII using [`DEFAULT_PII_REPLACEMENT`].
    RedactPii,
    /// Redacts all detected PII using a custom replacement token.
    RedactPiiWith(String),
    /// Strips document metadata using default [`SanitizeOptions`].
    Sanitize,
    /// Strips document metadata/fields/headers/footers using custom [`SanitizeOptions`].
    SanitizeWith(SanitizeOptions),
    /// Attaches a page [`WatermarkSpec`] applied to subsequent PDF/PNG/SVG renders.
    Watermark(WatermarkSpec),
    /// Serializes the document to any supported [`SerializeFormat`].
    Export(SerializeFormat),
    /// Renders the document via Paint IR v2 into deterministic PDF 1.7 bytes.
    ExportPdf,
    /// Renders every page via Paint IR v2 into RGBA PNG images at the requested DPI.
    ExportPng(f32),
    /// Renders every page via Paint IR v2 into layered SVG markup strings.
    ExportSvg,
    /// Chunks the document into layout-aware RAG JSONL output.
    ExportRagJsonl(ChunkOptions),
}

impl PipelineStage {
    /// Returns a concise, stable stage name suitable for telemetry, logs, and cache keys.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::NormalizeQuirks | Self::NormalizeQuirksWith(_) => "normalize_quirks",
            Self::BindTemplate(_) => "bind_template",
            Self::RunScript(_) => "run_script",
            Self::RecalcFormulas => "recalc_formulas",
            Self::AutoFix(_) => "auto_fix",
            Self::Validate(_) => "validate",
            Self::ScanThreats => "scan_threats",
            Self::RedactPii | Self::RedactPiiWith(_) => "redact_pii",
            Self::Sanitize | Self::SanitizeWith(_) => "sanitize",
            Self::Watermark(_) => "watermark",
            Self::Export(_) => "export",
            Self::ExportPdf => "export_pdf",
            Self::ExportPng(_) => "export_png",
            Self::ExportSvg => "export_svg",
            Self::ExportRagJsonl(_) => "export_rag_jsonl",
        }
    }

    /// Returns a descriptive key label for storing this stage's output in an artifact map.
    pub fn artifact_key(&self) -> String {
        match self {
            Self::Export(fmt) => format!("export:{}", serialize_format_tag(*fmt)),
            Self::ExportPng(dpi) => format!("export_png:{}", dpi.round() as i64),
            _ => self.name().to_string(),
        }
    }

    /// Returns `true` if this stage mutates the working document or attached render furniture.
    pub const fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::Parse
                | Self::NormalizeQuirks
                | Self::NormalizeQuirksWith(_)
                | Self::BindTemplate(_)
                | Self::RunScript(_)
                | Self::RecalcFormulas
                | Self::AutoFix(_)
                | Self::RedactPii
                | Self::RedactPiiWith(_)
                | Self::Sanitize
                | Self::SanitizeWith(_)
                | Self::Watermark(_)
        )
    }

    /// Produces canonical parameter bytes for content-addressed SHA-256 [`StageCacheKey`] hashing.
    pub fn params_fingerprint(
        &self,
        config: &PipelineConfig,
        watermarks: &[WatermarkSpec],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Self::Parse => {}
            Self::NormalizeQuirks => {
                if let Ok(b) = serde_json::to_vec(&QuirkOptions::default()) {
                    out.extend_from_slice(&b);
                }
            }
            Self::NormalizeQuirksWith(opts) => {
                if let Ok(b) = serde_json::to_vec(opts) {
                    out.extend_from_slice(&b);
                }
            }
            Self::BindTemplate(ctx) => {
                if let Ok(b) = serde_json::to_vec(ctx) {
                    out.extend_from_slice(&b);
                }
                if let Ok(b) = serde_json::to_vec(&config.template_options) {
                    out.extend_from_slice(&b);
                }
            }
            Self::RunScript(src) => {
                out.extend_from_slice(src.as_bytes());
                if let Ok(b) = serde_json::to_vec(&config.script_limits) {
                    out.extend_from_slice(&b);
                }
            }
            Self::RecalcFormulas => {
                if let Ok(b) = serde_json::to_vec(&config.formula_clock) {
                    out.extend_from_slice(&b);
                }
            }
            Self::AutoFix(opts) => {
                if let Ok(b) = serde_json::to_vec(opts) {
                    out.extend_from_slice(&b);
                }
            }
            Self::Validate(profile) => {
                if let Ok(b) = serde_json::to_vec(profile) {
                    out.extend_from_slice(&b);
                }
            }
            Self::ScanThreats => {}
            Self::RedactPii => {
                out.extend_from_slice(DEFAULT_PII_REPLACEMENT.as_bytes());
            }
            Self::RedactPiiWith(rep) => {
                out.extend_from_slice(rep.as_bytes());
            }
            Self::Sanitize => {
                if let Ok(b) = serde_json::to_vec(&SanitizeOptions::default()) {
                    out.extend_from_slice(&b);
                }
            }
            Self::SanitizeWith(opts) => {
                if let Ok(b) = serde_json::to_vec(opts) {
                    out.extend_from_slice(&b);
                }
            }
            Self::Watermark(spec) => {
                if let Ok(b) = serde_json::to_vec(spec) {
                    out.extend_from_slice(&b);
                }
            }
            Self::Export(fmt) => {
                out.extend_from_slice(serialize_format_tag(*fmt).as_bytes());
                out.push(u8::from(config.allow_lossy_hml));
            }
            Self::ExportPdf => {
                let tag = format!("{:?}|{:?}", config.render_profile, config.pdf_options);
                out.extend_from_slice(tag.as_bytes());
                if let Ok(b) = serde_json::to_vec(watermarks) {
                    out.extend_from_slice(&b);
                }
            }
            Self::ExportPng(dpi) => {
                out.extend_from_slice(&dpi.to_bits().to_le_bytes());
                let tag = format!("{:?}", config.render_profile);
                out.extend_from_slice(tag.as_bytes());
                if let Ok(b) = serde_json::to_vec(watermarks) {
                    out.extend_from_slice(&b);
                }
            }
            Self::ExportSvg => {
                let tag = format!("{:?}|{:?}", config.render_profile, config.svg_options);
                out.extend_from_slice(tag.as_bytes());
                if let Ok(b) = serde_json::to_vec(watermarks) {
                    out.extend_from_slice(&b);
                }
            }
            Self::ExportRagJsonl(opts) => {
                if let Ok(b) = serde_json::to_vec(opts) {
                    out.extend_from_slice(&b);
                }
            }
        }
        out
    }
}

fn serialize_format_tag(fmt: SerializeFormat) -> &'static str {
    match fmt {
        SerializeFormat::Hwp5 => "hwp5",
        SerializeFormat::Hwp5Distribution => "hwp5_distribution",
        SerializeFormat::Hwpx => "hwpx",
        SerializeFormat::Hml => "hml",
        SerializeFormat::Hwp3 => "hwp3",
        SerializeFormat::HtmlSemantic => "html_semantic",
        SerializeFormat::HtmlFixed => "html_fixed",
        SerializeFormat::Markdown => "markdown",
    }
}

/// Input fed into [`DocumentPipeline`] or [`crate::document_core::pipeline::PipelineDag`].
#[derive(Debug, Clone)]
pub enum PipelineInput {
    /// Raw encoded document bytes (`HWP 5.0`, `HWP 3.x`, `HWPX`, `HML`) plus optional password.
    Bytes {
        bytes: Vec<u8>,
        password: Option<String>,
        name: Option<String>,
    },
    /// Already-parsed canonical [`Document`].
    Document {
        document: Box<Document>,
        name: Option<String>,
    },
}

impl PipelineInput {
    /// Wraps raw encoded bytes as a [`PipelineInput`].
    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self::Bytes {
            bytes: bytes.into(),
            password: None,
            name: None,
        }
    }

    /// Wraps password-protected raw encoded bytes as a [`PipelineInput`].
    pub fn from_bytes_with_password(
        bytes: impl Into<Vec<u8>>,
        password: impl Into<String>,
    ) -> Self {
        Self::Bytes {
            bytes: bytes.into(),
            password: Some(password.into()),
            name: None,
        }
    }

    /// Wraps an already-parsed canonical [`Document`] as a [`PipelineInput`].
    pub fn from_document(document: Document) -> Self {
        Self::Document {
            document: Box::new(document),
            name: None,
        }
    }

    /// Attaches an optional logical label (such as a filename) for diagnostics.
    pub fn with_name(mut self, label: impl Into<String>) -> Self {
        match &mut self {
            Self::Bytes { name, .. } | Self::Document { name, .. } => {
                *name = Some(label.into());
            }
        }
        self
    }

    /// Returns the optional logical name attached to this input.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Bytes { name, .. } | Self::Document { name, .. } => name.as_deref(),
        }
    }

    /// Estimates relative processing weight for LPT batch scheduling.
    pub fn estimated_work_units(&self) -> usize {
        match self {
            Self::Bytes { bytes, .. } => bytes.len().max(1),
            Self::Document { document, .. } => {
                let mut weight = 64usize;
                for sec in &document.sections {
                    weight = weight.saturating_add(sec.paragraphs.len() * 64);
                    for p in &sec.paragraphs {
                        for run in &p.runs {
                            weight = weight.saturating_add(run.text.len());
                            if let Some(InlineControl::Table(tbl)) = &run.control {
                                weight = weight.saturating_add(tbl.rows.len() * 256);
                            }
                        }
                    }
                }
                for bin in &document.doc_info.bin_data {
                    weight = weight.saturating_add(bin.data.len());
                }
                weight.max(1)
            }
        }
    }
}

/// Typed artifact emitted by an executed pipeline or DAG stage.
#[derive(Debug, Clone)]
pub enum StageArtifact {
    Parsed,
    Quirk(QuirkReport),
    Template(TemplateReport),
    Script {
        value_display: String,
        value_json: serde_json::Value,
        output: Vec<String>,
        fuel_used: u64,
    },
    FormulaRecalc {
        evaluated_cells: usize,
    },
    AutoFix(AutoFixReport),
    Validation(ValidationReport),
    ThreatScan(ThreatReport),
    PiiRedaction(PiiRedactionReport),
    Sanitize(SanitizeReport),
    WatermarkApplied(WatermarkSpec),
    Exported {
        format: SerializeFormat,
        bytes: Vec<u8>,
    },
    Pdf(Vec<u8>),
    PngPages {
        dpi: f32,
        pages: Vec<Vec<u8>>,
    },
    SvgPages(Vec<String>),
    RagJsonl(String),
}

/// Per-stage execution telemetry record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageTelemetry {
    pub stage_index: usize,
    pub stage_name: String,
    pub status: StageStatus,
    pub elapsed_us: u64,
    pub cache_hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Recorded stage failure in a pipeline or DAG execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageError {
    pub stage_index: usize,
    pub stage_name: String,
    pub message: String,
}

/// Execution options shared across [`DocumentPipeline`] and [`crate::document_core::pipeline::PipelineDag`].
#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub error_mode: ErrorMode,
    pub fail_on_validation_errors: bool,
    pub fail_on_threats: bool,
    pub allow_lossy_hml: bool,
    pub render_profile: RenderProfile,
    pub formula_clock: FormulaClock,
    pub script_limits: VmLimits,
    pub template_options: TemplateOptions,
    pub pdf_options: PdfRenderOptions,
    pub svg_options: SvgRenderOptions,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            error_mode: ErrorMode::FailFast,
            fail_on_validation_errors: false,
            fail_on_threats: false,
            allow_lossy_hml: false,
            render_profile: RenderProfile::Print,
            formula_clock: FormulaClock::default(),
            script_limits: VmLimits::default(),
            template_options: TemplateOptions::default(),
            pdf_options: PdfRenderOptions::default(),
            svg_options: SvgRenderOptions::default(),
        }
    }
}

/// Mutable working state threaded through pipeline stages (and cloned cleanly across DAG fan-out).
#[derive(Debug, Clone)]
pub(crate) struct PipelineState {
    pub raw_bytes: Option<Vec<u8>>,
    pub password: Option<String>,
    pub document: Option<Document>,
    pub watermarks: Vec<WatermarkSpec>,
    doc_digest: Option<[u8; 32]>,
    paint_cache: Option<PaintDocument>,
}

impl PipelineState {
    pub(crate) fn from_input(input: PipelineInput) -> Self {
        match input {
            PipelineInput::Bytes {
                bytes, password, ..
            } => Self {
                raw_bytes: Some(bytes),
                password,
                document: None,
                watermarks: Vec::new(),
                doc_digest: None,
                paint_cache: None,
            },
            PipelineInput::Document { document, .. } => Self {
                raw_bytes: None,
                password: None,
                document: Some(*document),
                watermarks: Vec::new(),
                doc_digest: None,
                paint_cache: None,
            },
        }
    }

    pub(crate) fn invalidate_derived(&mut self) {
        self.doc_digest = None;
        self.paint_cache = None;
    }

    pub(crate) fn document_ref(&self, stage_name: &str) -> Result<&Document> {
        self.document.as_ref().ok_or_else(|| {
            Hwp2xError::Command(format!(
                "Pipeline stage '{stage_name}' requires a parsed Document (add `PipelineStage::Parse` or pass `PipelineInput::Document`)"
            ))
        })
    }

    pub(crate) fn document_mut(&mut self, stage_name: &str) -> Result<&mut Document> {
        self.invalidate_derived();
        self.document.as_mut().ok_or_else(|| {
            Hwp2xError::Command(format!(
                "Pipeline stage '{stage_name}' requires a parsed Document (add `PipelineStage::Parse` or pass `PipelineInput::Document`)"
            ))
        })
    }

    pub(crate) fn document_digest(&mut self, stage_name: &str) -> Result<[u8; 32]> {
        if let Some(d) = self.doc_digest {
            return Ok(d);
        }
        let doc = self.document_ref(stage_name)?;
        let digest = hash_document(doc);
        self.doc_digest = Some(digest);
        Ok(digest)
    }

    pub(crate) fn paint_document(
        &mut self,
        profile: RenderProfile,
        stage_name: &str,
    ) -> Result<&PaintDocument> {
        if self.paint_cache.is_none() {
            let doc = self.document_ref(stage_name)?;
            let paint = if self.watermarks.is_empty() {
                layout_document_to_paint_document(doc, profile)
            } else {
                let mut lossless = DocumentLossless::from_document(doc.clone());
                if let Some(wm) = self.watermarks.last() {
                    for sec_def in lossless.section_defs.values_mut() {
                        sec_def.watermark = Some(wm.clone());
                    }
                }
                layout_lossless_to_paint_document(&lossless, profile)
            };
            self.paint_cache = Some(paint);
        }
        self.paint_cache.as_ref().ok_or_else(|| {
            Hwp2xError::Command(format!("Failed to build PaintDocument for '{stage_name}'"))
        })
    }
}

/// Complete output of running a [`DocumentPipeline`], including final document state,
/// typed artifacts, per-stage telemetry, and any collected errors.
#[derive(Debug, Clone)]
pub struct PipelineOutput {
    pub document: Option<Document>,
    pub watermarks: Vec<WatermarkSpec>,
    pub artifacts: BTreeMap<String, StageArtifact>,
    pub telemetry: Vec<StageTelemetry>,
    pub errors: Vec<StageError>,
    pub total_elapsed_us: u64,
    pub cache_hits: usize,
    pub cache_misses: usize,
}

impl PipelineOutput {
    /// Returns `true` if every executed stage completed without error.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns rendered PDF bytes if an `ExportPdf` stage ran.
    pub fn pdf_bytes(&self) -> Option<&[u8]> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::Pdf(bytes) => Some(bytes.as_slice()),
            _ => None,
        })
    }

    /// Returns rendered PNG pages if an `ExportPng` stage ran.
    pub fn png_pages(&self) -> Option<&[Vec<u8>]> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::PngPages { pages, .. } => Some(pages.as_slice()),
            _ => None,
        })
    }

    /// Returns rendered SVG pages if an `ExportSvg` stage ran.
    pub fn svg_pages(&self) -> Option<&[String]> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::SvgPages(pages) => Some(pages.as_slice()),
            _ => None,
        })
    }

    /// Returns exported RAG JSONL output if an `ExportRagJsonl` stage ran.
    pub fn rag_jsonl(&self) -> Option<&str> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::RagJsonl(jsonl) => Some(jsonl.as_str()),
            _ => None,
        })
    }

    /// Returns serialized bytes for a specific [`SerializeFormat`] if exported.
    pub fn exported_bytes(&self, format: SerializeFormat) -> Option<&[u8]> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::Exported { format: fmt, bytes } if *fmt == format => {
                Some(bytes.as_slice())
            }
            _ => None,
        })
    }

    /// Returns the [`ValidationReport`] if a `Validate` stage ran.
    pub fn validation_report(&self) -> Option<&ValidationReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::Validation(rep) => Some(rep),
            _ => None,
        })
    }

    /// Returns the [`ThreatReport`] if a `ScanThreats` stage ran.
    pub fn threat_report(&self) -> Option<&ThreatReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::ThreatScan(rep) => Some(rep),
            _ => None,
        })
    }

    /// Returns the [`AutoFixReport`] if an `AutoFix` stage ran.
    pub fn auto_fix_report(&self) -> Option<&AutoFixReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::AutoFix(rep) => Some(rep),
            _ => None,
        })
    }

    /// Returns the [`QuirkReport`] if a `NormalizeQuirks` stage ran.
    pub fn quirk_report(&self) -> Option<&QuirkReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::Quirk(rep) => Some(rep),
            _ => None,
        })
    }

    /// Returns the [`PiiRedactionReport`] if a `RedactPii` stage ran.
    pub fn pii_report(&self) -> Option<&PiiRedactionReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::PiiRedaction(rep) => Some(rep),
            _ => None,
        })
    }

    /// Returns the [`SanitizeReport`] if a `Sanitize` stage ran.
    pub fn sanitize_report(&self) -> Option<&SanitizeReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::Sanitize(rep) => Some(rep),
            _ => None,
        })
    }

    /// Returns the [`TemplateReport`] if a `BindTemplate` stage ran.
    pub fn template_report(&self) -> Option<&TemplateReport> {
        self.artifacts.values().find_map(|a| match a {
            StageArtifact::Template(rep) => Some(rep),
            _ => None,
        })
    }
}

/// Composable DX builder for declarative multi-stage document transformation pipelines.
#[derive(Debug, Clone, Default)]
pub struct DocumentPipeline {
    stages: Vec<PipelineStage>,
    config: PipelineConfig,
}

impl DocumentPipeline {
    /// Creates an empty [`DocumentPipeline`] with default [`ErrorMode::FailFast`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends an arbitrary [`PipelineStage`] to the chain.
    pub fn stage(mut self, stage: PipelineStage) -> Self {
        self.stages.push(stage);
        self
    }

    /// Appends multiple [`PipelineStage`]s to the chain.
    pub fn stages(mut self, stages: impl IntoIterator<Item = PipelineStage>) -> Self {
        self.stages.extend(stages);
        self
    }

    /// Appends [`PipelineStage::Parse`].
    pub fn parse(self) -> Self {
        self.stage(PipelineStage::Parse)
    }

    /// Appends [`PipelineStage::NormalizeQuirks`].
    pub fn normalize_quirks(self) -> Self {
        self.stage(PipelineStage::NormalizeQuirks)
    }

    /// Appends [`PipelineStage::NormalizeQuirksWith`].
    pub fn normalize_quirks_with(self, opts: QuirkOptions) -> Self {
        self.stage(PipelineStage::NormalizeQuirksWith(opts))
    }

    /// Appends [`PipelineStage::BindTemplate`].
    pub fn bind_template(self, ctx: TemplateContext) -> Self {
        self.stage(PipelineStage::BindTemplate(ctx))
    }

    /// Appends [`PipelineStage::RunScript`].
    pub fn run_script(self, script: impl Into<String>) -> Self {
        self.stage(PipelineStage::RunScript(script.into()))
    }

    /// Appends [`PipelineStage::RecalcFormulas`].
    pub fn recalc_formulas(self) -> Self {
        self.stage(PipelineStage::RecalcFormulas)
    }

    /// Appends [`PipelineStage::AutoFix`].
    pub fn auto_fix(self, opts: AutoFixOptions) -> Self {
        self.stage(PipelineStage::AutoFix(opts))
    }

    /// Appends [`PipelineStage::Validate`].
    pub fn validate(self, profile: ValidationProfile) -> Self {
        self.stage(PipelineStage::Validate(profile))
    }

    /// Appends [`PipelineStage::ScanThreats`].
    pub fn scan_threats(self) -> Self {
        self.stage(PipelineStage::ScanThreats)
    }

    /// Appends [`PipelineStage::RedactPii`].
    pub fn redact_pii(self) -> Self {
        self.stage(PipelineStage::RedactPii)
    }

    /// Appends [`PipelineStage::RedactPiiWith`].
    pub fn redact_pii_with(self, replacement: impl Into<String>) -> Self {
        self.stage(PipelineStage::RedactPiiWith(replacement.into()))
    }

    /// Appends [`PipelineStage::Sanitize`].
    pub fn sanitize(self) -> Self {
        self.stage(PipelineStage::Sanitize)
    }

    /// Appends [`PipelineStage::SanitizeWith`].
    pub fn sanitize_with(self, opts: SanitizeOptions) -> Self {
        self.stage(PipelineStage::SanitizeWith(opts))
    }

    /// Appends [`PipelineStage::Watermark`].
    pub fn watermark(self, spec: WatermarkSpec) -> Self {
        self.stage(PipelineStage::Watermark(spec))
    }

    /// Appends [`PipelineStage::Export`].
    pub fn export(self, format: SerializeFormat) -> Self {
        self.stage(PipelineStage::Export(format))
    }

    /// Appends [`PipelineStage::ExportPdf`].
    pub fn export_pdf(self) -> Self {
        self.stage(PipelineStage::ExportPdf)
    }

    /// Appends [`PipelineStage::ExportPng`].
    pub fn export_png(self, dpi: f32) -> Self {
        self.stage(PipelineStage::ExportPng(dpi))
    }

    /// Appends [`PipelineStage::ExportSvg`].
    pub fn export_svg(self) -> Self {
        self.stage(PipelineStage::ExportSvg)
    }

    /// Appends [`PipelineStage::ExportRagJsonl`].
    pub fn export_rag_jsonl(self, opts: ChunkOptions) -> Self {
        self.stage(PipelineStage::ExportRagJsonl(opts))
    }

    /// Sets the [`ErrorMode`] (`FailFast` or `CollectAll`).
    pub fn error_mode(mut self, mode: ErrorMode) -> Self {
        self.config.error_mode = mode;
        self
    }

    /// Shorthand for `.error_mode(ErrorMode::FailFast)`.
    pub fn fail_fast(self) -> Self {
        self.error_mode(ErrorMode::FailFast)
    }

    /// Shorthand for `.error_mode(ErrorMode::CollectAll)`.
    pub fn collect_all(self) -> Self {
        self.error_mode(ErrorMode::CollectAll)
    }

    /// When `true`, a [`PipelineStage::Validate`] stage producing validation errors fails the stage.
    pub fn fail_on_validation_errors(mut self, enabled: bool) -> Self {
        self.config.fail_on_validation_errors = enabled;
        self
    }

    /// When `true`, a [`PipelineStage::ScanThreats`] stage finding any threats fails the stage.
    pub fn fail_on_threats(mut self, enabled: bool) -> Self {
        self.config.fail_on_threats = enabled;
        self
    }

    /// Configures whether lossy HML serialization is allowed for `Export(SerializeFormat::Hml)`.
    pub fn allow_lossy_hml(mut self, allow: bool) -> Self {
        self.config.allow_lossy_hml = allow;
        self
    }

    /// Sets the [`RenderProfile`] used by `ExportPdf`, `ExportPng`, and `ExportSvg`.
    pub fn render_profile(mut self, profile: RenderProfile) -> Self {
        self.config.render_profile = profile;
        self
    }

    /// Sets the deterministic [`FormulaClock`] used by `RecalcFormulas`.
    pub fn formula_clock(mut self, clock: FormulaClock) -> Self {
        self.config.formula_clock = clock;
        self
    }

    /// Sets sandbox [`VmLimits`] used by `RunScript`.
    pub fn script_limits(mut self, limits: VmLimits) -> Self {
        self.config.script_limits = limits;
        self
    }

    /// Sets [`TemplateOptions`] used by `BindTemplate`.
    pub fn template_options(mut self, opts: TemplateOptions) -> Self {
        self.config.template_options = opts;
        self
    }

    /// Sets [`PdfRenderOptions`] used by `ExportPdf`.
    pub fn pdf_options(mut self, opts: PdfRenderOptions) -> Self {
        self.config.pdf_options = opts;
        self
    }

    /// Sets [`SvgRenderOptions`] used by `ExportSvg`.
    pub fn svg_options(mut self, opts: SvgRenderOptions) -> Self {
        self.config.svg_options = opts;
        self
    }

    /// Returns the configured stage slice.
    pub fn stage_list(&self) -> &[PipelineStage] {
        &self.stages
    }

    /// Returns the pipeline execution configuration.
    pub fn config(&self) -> &PipelineConfig {
        &self.config
    }

    /// Executes the pipeline on raw input bytes without a stage cache.
    pub fn run_bytes(&self, bytes: impl Into<Vec<u8>>) -> Result<PipelineOutput> {
        self.run(PipelineInput::from_bytes(bytes))
    }

    /// Executes the pipeline on an already-parsed [`Document`] without a stage cache.
    pub fn run_document(&self, document: Document) -> Result<PipelineOutput> {
        self.run(PipelineInput::from_document(document))
    }

    /// Executes the pipeline without a stage cache.
    ///
    /// - In [`ErrorMode::FailFast`], returns `Err` on the first failing stage.
    /// - In [`ErrorMode::CollectAll`], returns `Ok(PipelineOutput)` with all stage errors
    ///   recorded in [`PipelineOutput::errors`] alongside partial artifacts and telemetry.
    pub fn run(&self, input: PipelineInput) -> Result<PipelineOutput> {
        self.run_inner(input, None)
    }

    /// Executes the pipeline using a content-addressed SHA-256 [`StageCache`].
    pub fn run_with_cache(
        &self,
        input: PipelineInput,
        cache: &StageCache,
    ) -> Result<PipelineOutput> {
        self.run_inner(input, Some(cache))
    }

    fn run_inner(
        &self,
        input: PipelineInput,
        cache: Option<&StageCache>,
    ) -> Result<PipelineOutput> {
        let out = self.run_detailed(input, cache);
        if self.config.error_mode == ErrorMode::FailFast
            && let Some(first) = out.errors.first()
        {
            return Err(Hwp2xError::Command(format!(
                "Pipeline stage #{} '{}' failed: {}",
                first.stage_index, first.stage_name, first.message
            )));
        }
        Ok(out)
    }

    /// Executes the pipeline and always returns the full [`PipelineOutput`] (including
    /// partial artifacts and telemetry even when [`ErrorMode::FailFast`] halted early).
    pub fn run_detailed(&self, input: PipelineInput, cache: Option<&StageCache>) -> PipelineOutput {
        let total_sw = Stopwatch::start();
        let mut state = PipelineState::from_input(input);
        let mut artifacts = BTreeMap::new();
        let mut telemetry = Vec::with_capacity(self.stages.len());
        let mut errors = Vec::new();
        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;
        let mut halted = false;

        for (idx, stage) in self.stages.iter().enumerate() {
            let stage_name = stage.name().to_string();
            if halted {
                telemetry.push(StageTelemetry {
                    stage_index: idx,
                    stage_name,
                    status: StageStatus::Skipped,
                    elapsed_us: 0,
                    cache_hit: false,
                    error: None,
                });
                continue;
            }

            let sw = Stopwatch::start();
            match execute_single_stage(stage, &mut state, &self.config, cache) {
                Ok(StageExecOutcome {
                    artifact,
                    cache_hit,
                    cache_checked,
                    soft_error,
                }) => {
                    let elapsed_us = sw.elapsed_us();
                    if cache_checked {
                        if cache_hit {
                            cache_hits += 1;
                        } else {
                            cache_misses += 1;
                        }
                    }
                    artifacts.insert(stage.artifact_key(), artifact);
                    if let Some(msg) = soft_error {
                        errors.push(StageError {
                            stage_index: idx,
                            stage_name: stage_name.clone(),
                            message: msg.clone(),
                        });
                        telemetry.push(StageTelemetry {
                            stage_index: idx,
                            stage_name,
                            status: StageStatus::Failed,
                            elapsed_us,
                            cache_hit,
                            error: Some(msg),
                        });
                        if self.config.error_mode == ErrorMode::FailFast {
                            halted = true;
                        }
                    } else {
                        telemetry.push(StageTelemetry {
                            stage_index: idx,
                            stage_name,
                            status: if cache_hit {
                                StageStatus::CacheHit
                            } else {
                                StageStatus::Succeeded
                            },
                            elapsed_us,
                            cache_hit,
                            error: None,
                        });
                    }
                }
                Err(err) => {
                    let elapsed_us = sw.elapsed_us();
                    let msg = err.to_string();
                    errors.push(StageError {
                        stage_index: idx,
                        stage_name: stage_name.clone(),
                        message: msg.clone(),
                    });
                    telemetry.push(StageTelemetry {
                        stage_index: idx,
                        stage_name,
                        status: StageStatus::Failed,
                        elapsed_us,
                        cache_hit: false,
                        error: Some(msg),
                    });
                    if self.config.error_mode == ErrorMode::FailFast {
                        halted = true;
                    }
                }
            }
        }

        PipelineOutput {
            document: state.document,
            watermarks: state.watermarks,
            artifacts,
            telemetry,
            errors,
            total_elapsed_us: total_sw.elapsed_us(),
            cache_hits,
            cache_misses,
        }
    }
}

pub(crate) struct StageExecOutcome {
    pub artifact: StageArtifact,
    pub cache_hit: bool,
    pub cache_checked: bool,
    pub soft_error: Option<String>,
}

/// Core single-stage executor shared by [`DocumentPipeline`] and
/// [`crate::document_core::pipeline::PipelineDag`].
pub(crate) fn execute_single_stage(
    stage: &PipelineStage,
    state: &mut PipelineState,
    config: &PipelineConfig,
    cache: Option<&StageCache>,
) -> Result<StageExecOutcome> {
    match stage {
        PipelineStage::Parse => {
            if state.document.is_some() && state.raw_bytes.is_none() {
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::Parsed,
                    cache_hit: false,
                    cache_checked: false,
                    soft_error: None,
                });
            }
            let bytes = state.raw_bytes.as_deref().ok_or_else(|| {
                Hwp2xError::Command(
                    "PipelineStage::Parse requires raw input bytes (`PipelineInput::from_bytes`)"
                        .to_string(),
                )
            })?;
            let mut params = Vec::new();
            if let Some(pw) = &state.password {
                params.extend_from_slice(pw.as_bytes());
            }
            if let Some(c) = cache {
                let input_digest = hash_bytes(bytes);
                let key = StageCacheKey::from_parts("parse", &input_digest, &params);
                if let Some(CachedPayload::Document(doc)) = c.get(&key) {
                    state.document = Some(*doc);
                    state.invalidate_derived();
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::Parsed,
                        cache_hit: true,
                        cache_checked: true,
                        soft_error: None,
                    });
                }
                let doc = parse_bytes_with_password(bytes, state.password.as_deref())?;
                c.insert(key, CachedPayload::Document(Box::new(doc.clone())));
                state.document = Some(doc);
                state.invalidate_derived();
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::Parsed,
                    cache_hit: false,
                    cache_checked: true,
                    soft_error: None,
                });
            }
            let doc = parse_bytes_with_password(bytes, state.password.as_deref())?;
            state.document = Some(doc);
            state.invalidate_derived();
            Ok(StageExecOutcome {
                artifact: StageArtifact::Parsed,
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::NormalizeQuirks => {
            let doc = state.document_mut(stage.name())?;
            let report =
                normalize_document_quirks_with_options(doc, None, &QuirkOptions::default());
            Ok(StageExecOutcome {
                artifact: StageArtifact::Quirk(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::NormalizeQuirksWith(opts) => {
            let doc = state.document_mut(stage.name())?;
            let report = normalize_document_quirks_with_options(doc, None, opts);
            Ok(StageExecOutcome {
                artifact: StageArtifact::Quirk(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::BindTemplate(ctx) => {
            let doc = state.document_mut(stage.name())?;
            let report = TemplateEngine::render_with_options(doc, ctx, &config.template_options)?;
            Ok(StageExecOutcome {
                artifact: StageArtifact::Template(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::RunScript(script) => {
            let doc = state.document_ref(stage.name())?.clone();
            let mut core = DocumentCore::new(doc);
            let exec = run_script_transaction(
                script,
                &mut core,
                "PipelineRunScript",
                config.script_limits,
            )
            .map_err(|e| Hwp2xError::Command(format!("HwpScript execution failed: {e}")))?;
            state.document = Some(core.document().clone());
            state.invalidate_derived();
            Ok(StageExecOutcome {
                artifact: StageArtifact::Script {
                    value_display: exec.value.display_string(),
                    value_json: exec.value.to_json(),
                    output: exec.output,
                    fuel_used: exec.stats.fuel_used,
                },
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::RecalcFormulas => {
            let clock = config.formula_clock;
            let doc = state.document_mut(stage.name())?;
            let evaluated_cells = recalculate_document_formulas(doc, clock)?;
            Ok(StageExecOutcome {
                artifact: StageArtifact::FormulaRecalc { evaluated_cells },
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::AutoFix(opts) => {
            let doc = state.document_mut(stage.name())?;
            let report = auto_fix_document(doc, opts);
            Ok(StageExecOutcome {
                artifact: StageArtifact::AutoFix(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::Validate(profile) => {
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let params = stage.params_fingerprint(config, &state.watermarks);
                let key = StageCacheKey::from_parts("validate", &digest, &params);
                if let Some(CachedPayload::Json(raw)) = c.get(&key)
                    && let Ok(report) = serde_json::from_str::<ValidationReport>(&raw)
                {
                    let soft_error = validation_soft_error(&report, config);
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::Validation(report),
                        cache_hit: true,
                        cache_checked: true,
                        soft_error,
                    });
                }
                let doc = state.document_ref(stage.name())?;
                let report = validate_document(doc, profile);
                if let Ok(json) = serde_json::to_string(&report) {
                    c.insert(key, CachedPayload::Json(json));
                }
                let soft_error = validation_soft_error(&report, config);
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::Validation(report),
                    cache_hit: false,
                    cache_checked: true,
                    soft_error,
                });
            }
            let doc = state.document_ref(stage.name())?;
            let report = validate_document(doc, profile);
            let soft_error = validation_soft_error(&report, config);
            Ok(StageExecOutcome {
                artifact: StageArtifact::Validation(report),
                cache_hit: false,
                cache_checked: false,
                soft_error,
            })
        }

        PipelineStage::ScanThreats => {
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let key = StageCacheKey::from_parts("scan_threats", &digest, b"");
                if let Some(CachedPayload::Json(raw)) = c.get(&key)
                    && let Ok(report) = serde_json::from_str::<ThreatReport>(&raw)
                {
                    let soft_error = threat_soft_error(&report, config);
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::ThreatScan(report),
                        cache_hit: true,
                        cache_checked: true,
                        soft_error,
                    });
                }
                let doc = state.document_ref(stage.name())?;
                let report = scan_threats(doc);
                if let Ok(json) = serde_json::to_string(&report) {
                    c.insert(key, CachedPayload::Json(json));
                }
                let soft_error = threat_soft_error(&report, config);
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::ThreatScan(report),
                    cache_hit: false,
                    cache_checked: true,
                    soft_error,
                });
            }
            let doc = state.document_ref(stage.name())?;
            let report = scan_threats(doc);
            let soft_error = threat_soft_error(&report, config);
            Ok(StageExecOutcome {
                artifact: StageArtifact::ThreatScan(report),
                cache_hit: false,
                cache_checked: false,
                soft_error,
            })
        }

        PipelineStage::RedactPii => {
            let doc = state.document_mut(stage.name())?;
            let report = redact_pii(doc, DEFAULT_PII_REPLACEMENT);
            Ok(StageExecOutcome {
                artifact: StageArtifact::PiiRedaction(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::RedactPiiWith(replacement) => {
            let doc = state.document_mut(stage.name())?;
            let report = redact_pii(doc, replacement);
            Ok(StageExecOutcome {
                artifact: StageArtifact::PiiRedaction(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::Sanitize => {
            let doc = state.document_mut(stage.name())?;
            let report = sanitize_document(doc, &SanitizeOptions::default());
            Ok(StageExecOutcome {
                artifact: StageArtifact::Sanitize(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::SanitizeWith(opts) => {
            let doc = state.document_mut(stage.name())?;
            let report = sanitize_document(doc, opts);
            Ok(StageExecOutcome {
                artifact: StageArtifact::Sanitize(report),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::Watermark(spec) => {
            let _ = state.document_ref(stage.name())?;
            state.watermarks.push(spec.clone());
            state.paint_cache = None;
            Ok(StageExecOutcome {
                artifact: StageArtifact::WatermarkApplied(spec.clone()),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::Export(format) => {
            let mut opts = SerializeOptions::for_format(*format);
            opts.allow_lossy = config.allow_lossy_hml;
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let params = stage.params_fingerprint(config, &state.watermarks);
                let key = StageCacheKey::from_parts("export", &digest, &params);
                if let Some(CachedPayload::Bytes(bytes)) = c.get(&key) {
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::Exported {
                            format: *format,
                            bytes,
                        },
                        cache_hit: true,
                        cache_checked: true,
                        soft_error: None,
                    });
                }
                let doc = state.document_ref(stage.name())?;
                let bytes = serialize_document(doc, &opts)?;
                c.insert(key, CachedPayload::Bytes(bytes.clone()));
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::Exported {
                        format: *format,
                        bytes,
                    },
                    cache_hit: false,
                    cache_checked: true,
                    soft_error: None,
                });
            }
            let doc = state.document_ref(stage.name())?;
            let bytes = serialize_document(doc, &opts)?;
            Ok(StageExecOutcome {
                artifact: StageArtifact::Exported {
                    format: *format,
                    bytes,
                },
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::ExportPdf => {
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let params = stage.params_fingerprint(config, &state.watermarks);
                let key = StageCacheKey::from_parts("export_pdf", &digest, &params);
                if let Some(CachedPayload::Bytes(bytes)) = c.get(&key) {
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::Pdf(bytes),
                        cache_hit: true,
                        cache_checked: true,
                        soft_error: None,
                    });
                }
                let paint = state.paint_document(config.render_profile, stage.name())?;
                let bytes = render_paint_document_to_pdf(paint, &config.pdf_options)?;
                c.insert(key, CachedPayload::Bytes(bytes.clone()));
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::Pdf(bytes),
                    cache_hit: false,
                    cache_checked: true,
                    soft_error: None,
                });
            }
            let paint = state.paint_document(config.render_profile, stage.name())?;
            let bytes = render_paint_document_to_pdf(paint, &config.pdf_options)?;
            Ok(StageExecOutcome {
                artifact: StageArtifact::Pdf(bytes),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::ExportPng(dpi) => {
            if !dpi.is_finite() || *dpi <= 0.0 {
                return Err(Hwp2xError::Command(format!(
                    "ExportPng requires a positive finite DPI, got {dpi}"
                )));
            }
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let params = stage.params_fingerprint(config, &state.watermarks);
                let key = StageCacheKey::from_parts("export_png", &digest, &params);
                if let Some(CachedPayload::BytePages(pages)) = c.get(&key) {
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::PngPages { dpi: *dpi, pages },
                        cache_hit: true,
                        cache_checked: true,
                        soft_error: None,
                    });
                }
                let paint = state.paint_document(config.render_profile, stage.name())?;
                let pages = render_paint_document_to_pngs(paint, *dpi)?;
                c.insert(key, CachedPayload::BytePages(pages.clone()));
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::PngPages { dpi: *dpi, pages },
                    cache_hit: false,
                    cache_checked: true,
                    soft_error: None,
                });
            }
            let paint = state.paint_document(config.render_profile, stage.name())?;
            let pages = render_paint_document_to_pngs(paint, *dpi)?;
            Ok(StageExecOutcome {
                artifact: StageArtifact::PngPages { dpi: *dpi, pages },
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::ExportSvg => {
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let params = stage.params_fingerprint(config, &state.watermarks);
                let key = StageCacheKey::from_parts("export_svg", &digest, &params);
                if let Some(CachedPayload::StringPages(pages)) = c.get(&key) {
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::SvgPages(pages),
                        cache_hit: true,
                        cache_checked: true,
                        soft_error: None,
                    });
                }
                let paint = state.paint_document(config.render_profile, stage.name())?;
                let pages = render_paint_document_to_svg_with_options(paint, &config.svg_options);
                c.insert(key, CachedPayload::StringPages(pages.clone()));
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::SvgPages(pages),
                    cache_hit: false,
                    cache_checked: true,
                    soft_error: None,
                });
            }
            let paint = state.paint_document(config.render_profile, stage.name())?;
            let pages = render_paint_document_to_svg_with_options(paint, &config.svg_options);
            Ok(StageExecOutcome {
                artifact: StageArtifact::SvgPages(pages),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }

        PipelineStage::ExportRagJsonl(opts) => {
            if let Some(c) = cache {
                let digest = state.document_digest(stage.name())?;
                let params = stage.params_fingerprint(config, &state.watermarks);
                let key = StageCacheKey::from_parts("export_rag_jsonl", &digest, &params);
                if let Some(CachedPayload::Text(jsonl)) = c.get(&key) {
                    return Ok(StageExecOutcome {
                        artifact: StageArtifact::RagJsonl(jsonl),
                        cache_hit: true,
                        cache_checked: true,
                        soft_error: None,
                    });
                }
                let doc = state.document_ref(stage.name())?;
                let jsonl = chunk_document_to_jsonl(doc, opts);
                c.insert(key, CachedPayload::Text(jsonl.clone()));
                return Ok(StageExecOutcome {
                    artifact: StageArtifact::RagJsonl(jsonl),
                    cache_hit: false,
                    cache_checked: true,
                    soft_error: None,
                });
            }
            let doc = state.document_ref(stage.name())?;
            let jsonl = chunk_document_to_jsonl(doc, opts);
            Ok(StageExecOutcome {
                artifact: StageArtifact::RagJsonl(jsonl),
                cache_hit: false,
                cache_checked: false,
                soft_error: None,
            })
        }
    }
}

fn validation_soft_error(report: &ValidationReport, config: &PipelineConfig) -> Option<String> {
    if config.fail_on_validation_errors && !report.valid {
        Some(format!(
            "Validation profile '{}' failed with {} error(s)",
            report.profile, report.error_count
        ))
    } else {
        None
    }
}

fn threat_soft_error(report: &ThreatReport, config: &PipelineConfig) -> Option<String> {
    if config.fail_on_threats && report.threat_count > 0 {
        Some(format!(
            "Threat scan detected {} finding(s) (risk_score={})",
            report.threat_count, report.risk_score
        ))
    } else {
        None
    }
}

fn recalculate_document_formulas(doc: &mut Document, clock: FormulaClock) -> Result<usize> {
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

//! Print-Production PDF/X-4, Spot/DeviceN Color, Prepress Printer Marks, PDF/UA-1 Structure
//! Verifier & ISO 32000-1 Annex F Fast-Web-View Linearization Engine (Wave 20).
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, deterministic and `wasm32`-safe:
//! - [`spot_devicen`]: `/Separation` (Pantone, KS, Metallic, Varnish, White Underprint, DieCut,
//!   `/All`) & multi-ink `/DeviceN` (`NChannel`) compiler with Type 2 & Type 4 PostScript
//!   calculator tint transforms (+ clean-room [`PsType4Vm`]), `/OutputIntents` (`GTS_PDFX`,
//!   `GTS_PDFA1`) ICC embedding via [`crate::renderer::raster_2d::color_mgmt::icc_parser::IccProfile`],
//!   and Overprint (`/OP`, `/op`, `/OPM 1`) + TrapNet validation
//! - [`page_boxes_marks`]: Prepress Page Box Hierarchy (`/MediaBox` ⊇ `/CropBox` ⊇ `/BleedBox` ⊇
//!   `/TrimBox` ⊇ `/ArtBox`) invariant checker + pure-vector prepress printer marks generator
//!   (trim/crop/Tombo marks, bleed marks, 4-plate `/Separation /All` bullseye targets, 11-step
//!   CMYK + RGB grayscale density bars, and slug job/date/plate strip)
//! - [`pdfua_struct_tree`]: PDF/UA-1 (ISO 14289-1) Logical Structure Tree builder
//!   (`/StructTreeRoot`, `/RoleMap`, `/ParentTree`, `/IDTree`, `/StructElem`), content-stream
//!   marked-content scanner, and Matterhorn Protocol 1.1 compliance auditor
//! - [`linearize_hints`]: ISO 32000-1 Annex F Part 1–11 Linearized (Fast-Web-View) PDF reorganizer,
//!   MSB-first bit-packed Page Offset & Shared Object Hint Tables, and single-pass streaming
//!   first-page byte-offset verifier

pub mod linearize_hints;
pub mod page_boxes_marks;
pub mod pdfua_struct_tree;
pub mod spot_devicen;

#[cfg(test)]
mod tests;

pub use linearize_hints::{
    BitReader, BitWriter, LinearizationParams, LinearizationResult,
    LinearizationVerificationReport, LinearizeOptions, PageOffsetHintEntry, PageOffsetHintTable,
    SharedObjectHintEntry, SharedObjectHintTable, bits_needed_for, linearize_pdf_bytes,
    verify_linearized_pdf,
};
pub use page_boxes_marks::{
    BoxValidationOptions, BoxValidationReport, BoxViolation, BoxViolationKind, ColorBarStyle,
    CropMarkStyle, DEFAULT_BLEED_PT, DEFAULT_SLUG_PT, MarksColorMode, PT_PER_MM, PdfBoxRect,
    PrepressPageBoxes, PressSheetPreset, PrinterMarksConfig, PrinterMarksGeometrySummary,
    PrinterMarksOutput, SlugMetadata, emit_registration_all_color_space, emit_slug_helvetica_font,
    generate_printer_marks_stream, validate_page_box_hierarchy,
};
pub use pdfua_struct_tree::{
    ArtifactKind, ListNumberingStyle, MatterhornFinding, MatterhornSeverity, PageTagScanResult,
    PdfUaAuditReport, PdfUaAuditor, PdfUaCatalogContext, UaNodeAttributes, UaNodeId, UaStructRole,
    UaStructTreeBuilder, UaStructTreeEmission, is_valid_bcp47_lang,
    scan_page_content_stream_tagging,
};
pub use spot_devicen::{
    AlternateColorSpace, CompiledColorSpace, DeviceNSpec, DeviceNSubtype, OutputConditionPreset,
    OutputIntentEmission, OutputIntentSpec, OutputIntentSubtype, OverprintSeverity, OverprintState,
    OverprintValidationReport, OverprintValidator, OverprintViolation, PaintedColorUsage,
    PsCalcError, PsType4Vm, SpotColorLibrary, SpotColorSpec, SpotInkKind, TintTransformKind,
    TrapNetConfig, TrapNetStatus, collect_plate_names, compile_devicen_color_space,
    compile_devicen_type4_ps, compile_separation_color_space, compile_separation_type4_ps,
    emit_output_intent, emit_separation_type2_function, emit_type4_ps_function,
    validate_output_intent_icc,
};

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::sha256;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_escape_name, pdf_text_string, zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

// ============================================================================
// 1. Target Print-Production Standards & Unified Configuration
// ============================================================================

/// Supported PDF print-production, archival, accessibility, and modern ISO standards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PdfPrintStandard {
    /// ISO 15930-1 (PDF 1.3): Blind CMYK + Spot exchange, no live transparency, no RGB.
    PdfX1a2001,
    /// ISO 15930-7 (PDF 1.6): Modern color-managed print production with live transparency,
    /// ICC OutputIntents, Spot/DeviceN, and layers.
    #[default]
    PdfX4,
    /// ISO 19005-2 (PDF 1.7): Archival PDF/A-2b with JPEG2000/transparency & OutputIntent.
    PdfA2b,
    /// ISO 19005-3 (PDF 1.7): Archival PDF/A-3b allowing embedded source files (e.g. HWPX/XML).
    PdfA3b,
    /// ISO 14289-1 (PDF 1.7): Universal Accessibility (Matterhorn Protocol 1.1 compliant).
    PdfUa1,
    /// ISO 32000-2 (PDF 2.0): Modern PDF 2.0 with Black Point Compensation & UTF-8 metadata.
    Pdf20,
}

impl PdfPrintStandard {
    /// Canonical PDF header version required by this standard.
    #[inline]
    pub const fn pdf_version(self) -> &'static str {
        match self {
            Self::PdfX1a2001 => "1.3",
            Self::PdfX4 => "1.6",
            Self::PdfA2b | Self::PdfA3b | Self::PdfUa1 => "1.7",
            Self::Pdf20 => "2.0",
        }
    }

    /// Whether this standard is a PDF/X prepress exchange standard.
    #[inline]
    pub const fn is_pdfx(self) -> bool {
        matches!(self, Self::PdfX1a2001 | Self::PdfX4)
    }

    /// Whether this standard requires an embedded `/OutputIntents` dictionary.
    #[inline]
    pub const fn requires_output_intent(self) -> bool {
        matches!(
            self,
            Self::PdfX1a2001 | Self::PdfX4 | Self::PdfA2b | Self::PdfA3b
        )
    }

    /// Whether live PDF transparency (`ca`/`CA < 1`, blend modes) is permitted.
    #[inline]
    pub const fn allows_transparency(self) -> bool {
        !matches!(self, Self::PdfX1a2001)
    }

    /// Whether explicit `/Trapped /True` or `/Trapped /False` (never `/Unknown`) is mandatory.
    #[inline]
    pub const fn requires_explicit_trapped(self) -> bool {
        self.is_pdfx()
    }

    /// Whether a complete PDF/UA-1 Logical Structure Tree is mandatory.
    #[inline]
    pub const fn requires_struct_tree(self) -> bool {
        matches!(self, Self::PdfUa1)
    }

    /// Default `/OutputIntent` subtype for this standard.
    #[inline]
    pub const fn default_output_intent_subtype(self) -> OutputIntentSubtype {
        match self {
            Self::PdfX1a2001 | Self::PdfX4 => OutputIntentSubtype::GtsPdfX,
            Self::PdfA2b | Self::PdfA3b | Self::PdfUa1 | Self::Pdf20 => {
                OutputIntentSubtype::GtsPdfA1
            }
        }
    }

    /// PDF/X `GTS_PDFXVersion` identifier string when applicable.
    #[inline]
    pub const fn pdfx_version_tag(self) -> Option<&'static str> {
        match self {
            Self::PdfX1a2001 => Some("PDF/X-1:2001"),
            Self::PdfX4 => Some("PDF/X-4"),
            _ => None,
        }
    }

    /// PDF/A `(part, conformance)` tuple when applicable.
    #[inline]
    pub const fn pdfa_part_conformance(self) -> Option<(u8, &'static str)> {
        match self {
            Self::PdfA2b => Some((2, "B")),
            Self::PdfA3b => Some((3, "B")),
            _ => None,
        }
    }
}

/// Unified print-production configuration for [`PdfPrintProEngine`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrintProductionConfig {
    /// Primary target standard (e.g. `PdfX4`, `PdfA2b`, `PdfUa1`).
    pub standard: PdfPrintStandard,
    /// Optional dual-conformance PDF/UA-1 tagging & Matterhorn audit alongside PDF/X or PDF/A.
    pub enforce_pdfua1: bool,
    /// Document title (required for PDF/X, PDF/A, and PDF/UA-1).
    pub title: String,
    /// Author / creator metadata.
    pub creator: String,
    /// BCP-47 natural language tag (`/Lang`, e.g. `"ko-KR"`, `"en-US"`).
    pub language: String,
    /// Deterministic ISO-8601 UTC timestamp string (zero `std::time`).
    pub timestamp_iso: String,
    /// OutputIntent + ICC profile configuration.
    pub output_intent: Option<OutputIntentSpec>,
    /// Standalone `/Separation` spot inks to compile into page color-space resources.
    pub spot_colors: Vec<SpotColorSpec>,
    /// Multi-ink `/DeviceN` / `/NChannel` color spaces to compile into page resources.
    pub devicen_spaces: Vec<DeviceNSpec>,
    /// Overprint graphics states emitted as `/ExtGState` resources (`name -> OverprintState`).
    pub overprint_states: BTreeMap<String, OverprintState>,
    /// TrapNet & `/Trapped` metadata configuration.
    pub trapnet: TrapNetConfig,
    /// Optional pure-vector prepress printer marks configuration (`None` disables marks).
    pub printer_marks: Option<PrinterMarksConfig>,
    /// Auto-clamp page box hierarchies if any minor nesting violation is found during export.
    pub auto_repair_page_boxes: bool,
    /// Enable ISO 32000-1 Annex F Linearized (Fast-Web-View) reorganization & verification.
    pub linearize: bool,
    /// Annex F linearization options (used when `linearize == true`).
    pub linearize_options: LinearizeOptions,
    /// Compress page content streams & hint/ICC streams with FlateDecode.
    pub compress_streams: bool,
}

impl Default for PrintProductionConfig {
    fn default() -> Self {
        Self::pdfx4_default()
    }
}

impl PrintProductionConfig {
    /// Standard PDF/X-4 CMYK coated prepress configuration (FOGRA39 + `/Separation /All` marks
    /// + `/Trapped /False` + OPM 1 overprint state).
    pub fn pdfx4_default() -> Self {
        let mut overprint_states = BTreeMap::new();
        overprint_states.insert("GS_Knockout".to_string(), OverprintState::KNOCKOUT);
        overprint_states.insert("GS_Overprint".to_string(), OverprintState::OVERPRINT_OPM1);
        overprint_states.insert(
            "GS_BlackTextOP".to_string(),
            OverprintState::BLACK_TEXT_FILL_OVERPRINT,
        );
        Self {
            standard: PdfPrintStandard::PdfX4,
            enforce_pdfua1: false,
            title: "Print-Production Document".to_string(),
            creator: "hwp2x".to_string(),
            language: "ko-KR".to_string(),
            timestamp_iso: "2026-01-01T00:00:00Z".to_string(),
            output_intent: Some(OutputIntentSpec::pdfx4_fogra39()),
            spot_colors: Vec::new(),
            devicen_spaces: Vec::new(),
            overprint_states,
            trapnet: TrapNetConfig::default(),
            printer_marks: Some(PrinterMarksConfig::default()),
            auto_repair_page_boxes: false,
            linearize: false,
            linearize_options: LinearizeOptions {
                pdf_version: "1.6".to_string(),
                compress_hint_stream: true,
                include_shared_md5_signatures: true,
            },
            compress_streams: true,
        }
    }

    /// Standard PDF/A-2b + PDF/UA-1 dual-conformance archival & accessible configuration.
    pub fn pdfa2b_pdfua1_default() -> Self {
        Self {
            standard: PdfPrintStandard::PdfA2b,
            enforce_pdfua1: true,
            title: "Accessible Archival Document".to_string(),
            creator: "hwp2x".to_string(),
            language: "ko-KR".to_string(),
            timestamp_iso: "2026-01-01T00:00:00Z".to_string(),
            output_intent: Some(OutputIntentSpec::pdfa_srgb()),
            spot_colors: Vec::new(),
            devicen_spaces: Vec::new(),
            overprint_states: BTreeMap::new(),
            trapnet: TrapNetConfig::default(),
            printer_marks: None,
            auto_repair_page_boxes: false,
            linearize: true,
            linearize_options: LinearizeOptions {
                pdf_version: "1.7".to_string(),
                compress_hint_stream: true,
                include_shared_md5_signatures: true,
            },
            compress_streams: true,
        }
    }
}

/// Declarative per-page input for [`PdfPrintProEngine::build_pdf`].
#[derive(Debug, Clone)]
pub struct PrintPageInput {
    /// Complete prepress page boxes (`/MediaBox`..`/ArtBox`).
    pub boxes: PrepressPageBoxes,
    /// Raw PDF page content stream bytes (artwork + text).
    pub content_stream: Vec<u8>,
    /// Optional explicit color-usage records for press overprint auditing.
    pub declared_color_usages: Vec<PaintedColorUsage>,
}

impl PrintPageInput {
    /// Create a page input from finished trim size (pt), bleed, slug, and content stream bytes.
    pub fn from_trim(
        trim_w: f64,
        trim_h: f64,
        bleed_pt: f64,
        slug_pt: f64,
        content_stream: Vec<u8>,
    ) -> Self {
        Self {
            boxes: PrepressPageBoxes::from_trim(trim_w, trim_h, bleed_pt, slug_pt, None),
            content_stream,
            declared_color_usages: Vec::new(),
        }
    }
}

/// Severity of a top-level print-production preflight finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreflightSeverity {
    Error,
    Warning,
    Info,
}

/// Top-level preflight diagnostic item aggregated in [`PrintProductionReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightIssue {
    pub category: String,
    pub code: String,
    pub severity: PreflightSeverity,
    pub message: String,
}

/// Unified end-to-end print-production export & preflight report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrintProductionReport {
    pub standard: PdfPrintStandard,
    pub pdf_version: String,
    pub page_count: usize,
    pub output_byte_len: usize,
    pub press_ready: bool,
    pub compiled_spot_colors: Vec<CompiledColorSpace>,
    pub compiled_devicen_spaces: Vec<CompiledColorSpace>,
    pub plate_names: Vec<String>,
    pub output_intent: Option<OutputIntentEmission>,
    pub overprint_report: OverprintValidationReport,
    pub page_box_reports: Vec<BoxValidationReport>,
    pub printer_marks_summaries: Vec<PrinterMarksGeometrySummary>,
    pub pdfua_report: Option<PdfUaAuditReport>,
    pub linearization_report: Option<LinearizationVerificationReport>,
    pub issues: Vec<PreflightIssue>,
}

impl PrintProductionReport {
    /// Returns `true` if zero `PreflightSeverity::Error` issues were recorded.
    #[inline]
    pub fn is_compliant(&self) -> bool {
        self.press_ready
    }

    /// Count of fatal errors in `issues`.
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|i| i.severity == PreflightSeverity::Error)
            .count()
    }
}

// ============================================================================
// 2. Unified Print-Production Engine
// ============================================================================

/// End-to-end Print-Production PDF/X-4, Spot/DeviceN, Printer Marks, PDF/UA-1 & Fast-Web-View
/// Linearization Engine.
#[derive(Debug, Clone)]
pub struct PdfPrintProEngine {
    pub config: PrintProductionConfig,
}

impl Default for PdfPrintProEngine {
    fn default() -> Self {
        Self::new(PrintProductionConfig::default())
    }
}

impl PdfPrintProEngine {
    pub const fn new(config: PrintProductionConfig) -> Self {
        Self { config }
    }

    /// Build a complete print-production PDF document and comprehensive [`PrintProductionReport`].
    pub fn build_pdf(
        &self,
        pages: &[PrintPageInput],
        struct_tree: Option<&UaStructTreeBuilder>,
    ) -> Result<(Vec<u8>, PrintProductionReport)> {
        if pages.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "PdfPrintProEngine requires at least 1 page".to_string(),
            ));
        }

        let mut writer = PdfObjectWriter::with_capacity(64 + pages.len() * 8);
        let mut issues = Vec::new();

        // 1. Reserve Catalog & Pages root
        let catalog_id = writer.reserve();
        let pages_root_id = writer.reserve();
        let default_font_id = emit_slug_helvetica_font(&mut writer);

        // 2. Compile /Separation spot color spaces & /DeviceN multi-ink spaces
        let mut compiled_spots = Vec::with_capacity(self.config.spot_colors.len());
        let mut cs_resource_map: BTreeMap<String, u32> = BTreeMap::new();
        for (idx, spot) in self.config.spot_colors.iter().enumerate() {
            let res_name = format!("CS_Spot_{idx}");
            let compiled = compile_separation_color_space(
                &mut writer,
                res_name.clone(),
                spot,
                AlternateColorSpace::DeviceCmyk,
                self.config.compress_streams,
            );
            cs_resource_map.insert(res_name, compiled.color_space_obj_id);
            compiled_spots.push(compiled);
        }

        let mut compiled_devicen = Vec::with_capacity(self.config.devicen_spaces.len());
        for dn in &self.config.devicen_spaces {
            let compiled =
                compile_devicen_color_space(&mut writer, dn, self.config.compress_streams)?;
            cs_resource_map.insert(compiled.resource_name.clone(), compiled.color_space_obj_id);
            compiled_devicen.push(compiled);
        }

        // Emit /Separation /All registration color space if printer marks use SeparationAll
        let mut sep_all_res_name: Option<String> = None;
        if let Some(marks_cfg) = &self.config.printer_marks
            && marks_cfg.color_mode == MarksColorMode::SeparationAll
        {
            let name = marks_cfg.separation_all_resource_name.clone();
            let compiled_all = emit_registration_all_color_space(&mut writer, name.clone());
            cs_resource_map.insert(name.clone(), compiled_all.color_space_obj_id);
            sep_all_res_name = Some(name);
        }

        // 3. Emit Overprint /ExtGState objects
        let mut gs_resource_map: BTreeMap<String, u32> = BTreeMap::new();
        for (name, op_state) in &self.config.overprint_states {
            let gs_id = op_state.emit_ext_gstate(&mut writer);
            gs_resource_map.insert(name.clone(), gs_id);
        }

        // 4. Emit /OutputIntent + embedded validated ICC profile
        let output_intent_emission = if let Some(oi_spec) = &self.config.output_intent {
            let em = emit_output_intent(&mut writer, oi_spec)?;
            for w in &em.warnings {
                issues.push(PreflightIssue {
                    category: "OutputIntent".to_string(),
                    code: "OI-WARN".to_string(),
                    severity: PreflightSeverity::Warning,
                    message: w.clone(),
                });
            }
            Some(em)
        } else {
            if self.config.standard.requires_output_intent() {
                issues.push(PreflightIssue {
                    category: "OutputIntent".to_string(),
                    code: "OI-MISSING".to_string(),
                    severity: PreflightSeverity::Error,
                    message: format!(
                        "{:?} requires an embedded /OutputIntents ICC profile",
                        self.config.standard
                    ),
                });
            }
            None
        };

        // 5. Build shared page /Resources dictionary
        let mut res_dict = String::with_capacity(256);
        res_dict.push_str("<< /Font << /F1 ");
        let _ = write!(
            res_dict,
            "{default_font_id} 0 R /F_Slug {default_font_id} 0 R >>"
        );
        if !cs_resource_map.is_empty() {
            res_dict.push_str(" /ColorSpace <<");
            for (name, oid) in &cs_resource_map {
                let _ = write!(res_dict, " /{} {oid} 0 R", pdf_escape_name(name));
            }
            res_dict.push_str(" >>");
        }
        if !gs_resource_map.is_empty() {
            res_dict.push_str(" /ExtGState <<");
            for (name, oid) in &gs_resource_map {
                let _ = write!(res_dict, " /{} {oid} 0 R", pdf_escape_name(name));
            }
            res_dict.push_str(" >>");
        }
        res_dict.push_str(" >>");
        let shared_resources_id = writer.alloc(res_dict.into_bytes());

        // 6. Validate page boxes, generate printer marks, combine streams, and collect overprint audit
        let plate_names =
            collect_plate_names(&self.config.spot_colors, &self.config.devicen_spaces, true);
        let box_opts = if self.config.standard.is_pdfx() {
            BoxValidationOptions::pdfx4()
        } else {
            BoxValidationOptions::full_five_box_chain()
        };

        let mut page_obj_ids = Vec::with_capacity(pages.len());
        for _ in pages {
            page_obj_ids.push(writer.reserve());
        }

        // Emit Logical Structure Tree if provided (before finishing pages so /StructParents keys exist!)
        let struct_emission = struct_tree.map(|st| st.emit(&mut writer, &page_obj_ids));

        let mut page_box_reports = Vec::with_capacity(pages.len());
        let mut marks_summaries = Vec::with_capacity(pages.len());
        let mut combined_raw_streams: Vec<Vec<u8>> = Vec::with_capacity(pages.len());
        let mut all_declared_usages = Vec::new();

        let op_validator = if self.config.standard == PdfPrintStandard::PdfX1a2001 {
            OverprintValidator::pdfx1a()
        } else {
            OverprintValidator::pdfx4()
        };

        for (page_idx, page) in pages.iter().enumerate() {
            let effective_boxes = if self.config.auto_repair_page_boxes {
                page.boxes.clamp_to_valid_hierarchy()
            } else {
                page.boxes
            };
            let box_rep = validate_page_box_hierarchy(&effective_boxes, &box_opts);
            if !box_rep.valid {
                for v in &box_rep.violations {
                    if v.is_error {
                        issues.push(PreflightIssue {
                            category: "PageBoxes".to_string(),
                            code: format!("{:?}", v.kind),
                            severity: PreflightSeverity::Error,
                            message: format!("Page {}: {}", page_idx + 1, v.message),
                        });
                    }
                }
            }
            page_box_reports.push(box_rep);

            let mut final_stream = page.content_stream.clone();
            if let Some(base_marks_cfg) = &self.config.printer_marks {
                let mut mcfg = base_marks_cfg.clone();
                mcfg.slug_metadata.page_number = page_idx + 1;
                mcfg.slug_metadata.total_pages = pages.len();
                mcfg.slug_metadata.date_iso = self.config.timestamp_iso.clone();
                mcfg.slug_metadata.plate_names = plate_names.clone();
                if let Some(oi) = &self.config.output_intent {
                    mcfg.slug_metadata.output_condition = oi.output_condition_identifier.clone();
                }
                if self.config.enforce_pdfua1 || self.config.standard == PdfPrintStandard::PdfUa1 {
                    mcfg.wrap_as_pdfua_artifact = true;
                }
                let marks_out = generate_printer_marks_stream(&effective_boxes, &mcfg);
                if marks_out.geometry.intrudes_trim_box {
                    issues.push(PreflightIssue {
                        category: "PrinterMarks".to_string(),
                        code: "MARKS-TRIM-INTRUSION".to_string(),
                        severity: PreflightSeverity::Error,
                        message: format!(
                            "Page {}: printer marks intrude inside /TrimBox",
                            page_idx + 1
                        ),
                    });
                }
                if !final_stream.is_empty() && !final_stream.ends_with(b"\n") {
                    final_stream.push(b'\n');
                }
                final_stream.extend_from_slice(&marks_out.content_stream);
                marks_summaries.push(marks_out.geometry);
            }

            // Scan stream overprint usages & merge declared usages
            let stream_op_rep = op_validator.scan_content_stream(
                &final_stream,
                &self.config.overprint_states,
                &self.config.trapnet,
            );
            for v in stream_op_rep.violations {
                if v.code != "PDFX-TRAP-001"
                    && v.code != "PDFX-TRAP-002"
                    && v.code != "PDFX-TRAP-003"
                {
                    issues.push(PreflightIssue {
                        category: "Overprint".to_string(),
                        code: v.code,
                        severity: match v.severity {
                            OverprintSeverity::Error => PreflightSeverity::Error,
                            OverprintSeverity::Warning => PreflightSeverity::Warning,
                        },
                        message: format!("Page {}: {}", page_idx + 1, v.message),
                    });
                }
            }
            all_declared_usages.extend(page.declared_color_usages.iter().cloned());

            let (stored_stream, filter_part) = if self.config.compress_streams {
                (zlib_compress(&final_stream), " /Filter /FlateDecode")
            } else {
                (final_stream.clone(), "")
            };
            let content_dict = format!("<< /Length {}{filter_part} >>", stored_stream.len());
            let content_obj_id = writer.alloc(build_stream_object(&content_dict, &stored_stream));

            // Optional TrapNet annotation when Trapped == True
            let annot_clause = if self.config.trapnet.emit_trapnet_annot
                && self.config.trapnet.trapped == TrapNetStatus::True
            {
                let ver_hash = sha256(&final_stream);
                let mut ver16 = [0u8; 16];
                ver16.copy_from_slice(&ver_hash[..16]);
                let trap_id = self.config.trapnet.emit_trapnet_annotation(
                    &mut writer,
                    effective_boxes.media_box.to_array(),
                    &ver16,
                );
                format!(" /Annots [{trap_id} 0 R]")
            } else {
                String::new()
            };

            let mut page_dict = format!(
                "<< /Type /Page /Parent {pages_root_id} 0 R /Resources {shared_resources_id} 0 R /Contents {content_obj_id} 0 R{annot_clause}"
            );
            effective_boxes
                .write_pdf_page_dict_entries(&mut page_dict, self.config.standard.is_pdfx());
            if let Some(ref em) = struct_emission
                && let Some(&sp_key) = em.page_struct_parents.get(page_idx)
            {
                let _ = write!(page_dict, " /StructParents {sp_key} /Tabs /S");
            }
            page_dict.push_str(" >>");
            writer.set(page_obj_ids[page_idx], page_dict.into_bytes());
            combined_raw_streams.push(final_stream);
        }

        // Validate declared color usages & TrapNet config
        let overprint_report = op_validator.validate(&all_declared_usages, &self.config.trapnet);
        for v in &overprint_report.violations {
            issues.push(PreflightIssue {
                category: "Overprint/TrapNet".to_string(),
                code: v.code.clone(),
                severity: match v.severity {
                    OverprintSeverity::Error => PreflightSeverity::Error,
                    OverprintSeverity::Warning => PreflightSeverity::Warning,
                },
                message: v.message.clone(),
            });
        }

        // 7. Emit /Pages root
        let mut kids_str = String::new();
        for (i, pid) in page_obj_ids.iter().enumerate() {
            if i > 0 {
                kids_str.push(' ');
            }
            let _ = write!(kids_str, "{pid} 0 R");
        }
        let pages_dict = format!(
            "<< /Type /Pages /Kids [{kids_str}] /Count {} >>",
            page_obj_ids.len()
        );
        writer.set(pages_root_id, pages_dict.into_bytes());

        // 8. Emit deterministic XMP /Metadata stream & /Info dictionary
        let wants_ua =
            self.config.enforce_pdfua1 || self.config.standard == PdfPrintStandard::PdfUa1;
        let xmp_bytes = build_print_pro_xmp_packet(&self.config, wants_ua);
        let xmp_dict = format!(
            "<< /Type /Metadata /Subtype /XML /Length {} >>",
            xmp_bytes.len()
        );
        let metadata_id = writer.alloc(build_stream_object(&xmp_dict, &xmp_bytes));

        let mut info_dict = format!(
            "<< /Title {} /Author {} /Producer (hwp2x) /Creator (hwp2x) /CreationDate (D:20260101000000Z) /ModDate (D:20260101000000Z) /Trapped /{}",
            pdf_text_string(&self.config.title),
            pdf_text_string(&self.config.creator),
            self.config.trapnet.trapped.pdf_name()
        );
        if let Some(tag) = self.config.standard.pdfx_version_tag() {
            let _ = write!(info_dict, " /GTS_PDFXVersion {}", pdf_text_string(tag));
        }
        info_dict.push_str(" >>");
        let info_id = writer.alloc(info_dict.into_bytes());

        // 9. Emit Catalog (/Root)
        let mut cat = format!(
            "<< /Type /Catalog /Pages {pages_root_id} 0 R /Metadata {metadata_id} 0 R /Lang {} /ViewerPreferences << /DisplayDocTitle true >>",
            pdf_text_string(&self.config.language)
        );
        if let Some(ref oi_em) = output_intent_emission {
            let _ = write!(cat, " /OutputIntents [{} 0 R]", oi_em.output_intent_obj_id);
        }
        if let Some(ref st_em) = struct_emission {
            let _ = write!(
                cat,
                " /StructTreeRoot {} 0 R /MarkInfo << /Marked true >>",
                st_em.struct_tree_root_id
            );
        }
        cat.push_str(" >>");
        writer.set(catalog_id, cat.into_bytes());

        // 10. Run PDF/UA-1 Matterhorn Protocol compliance audit if requested or required
        let pdfua_report = if wants_ua || struct_tree.is_some() {
            let auditor = PdfUaAuditor::strict();
            let catalog_ctx = PdfUaCatalogContext {
                lang: Some(self.config.language.clone()),
                mark_info_marked: struct_tree.is_some(),
                display_doc_title: true,
                title: Some(self.config.title.clone()),
                has_xmp_metadata: true,
                xmp_pdfua_part: wants_ua.then_some(1),
            };
            let stream_slices: Vec<&[u8]> =
                combined_raw_streams.iter().map(Vec::as_slice).collect();
            let rep = match struct_tree {
                Some(st) => auditor.audit_builder(st, &stream_slices, &catalog_ctx),
                None => {
                    let empty_tree = UaStructTreeBuilder::new();
                    let mut r = auditor.audit_builder(&empty_tree, &stream_slices, &catalog_ctx);
                    r.findings.push(MatterhornFinding {
                        code: "01-006".to_string(),
                        severity: MatterhornSeverity::Failure,
                        page_index: None,
                        node_id: None,
                        message: "PDF/UA-1 requested but no UaStructTreeBuilder was provided"
                            .to_string(),
                        remediation: "Pass a populated UaStructTreeBuilder to build_pdf"
                            .to_string(),
                    });
                    r.compliant = false;
                    r
                }
            };
            if wants_ua && !rep.compliant {
                for f in &rep.findings {
                    if f.severity == MatterhornSeverity::Failure {
                        issues.push(PreflightIssue {
                            category: "PDF/UA-1".to_string(),
                            code: f.code.clone(),
                            severity: PreflightSeverity::Error,
                            message: f.message.clone(),
                        });
                    }
                }
            }
            Some(rep)
        } else {
            None
        };

        // 11. Serialize base PDF
        let mut extra_trailer = BTreeMap::new();
        extra_trailer.insert("Info".to_string(), format!("{info_id} 0 R"));
        let version = self.config.standard.pdf_version();
        let base_pdf = writer.finish(version, catalog_id, None, &extra_trailer, true);

        // 12. Optional ISO 32000-1 Annex F Linearization + Streaming Verification
        let (final_pdf, lin_report) = if self.config.linearize {
            let mut lin_opts = self.config.linearize_options.clone();
            lin_opts.pdf_version = version.to_string();
            let lin_res = linearize_pdf_bytes(&base_pdf, &lin_opts)?;
            let ver = verify_linearized_pdf(&lin_res.pdf_bytes);
            if !ver.valid {
                for err in &ver.errors {
                    issues.push(PreflightIssue {
                        category: "Linearization".to_string(),
                        code: "ANNEX-F-FAIL".to_string(),
                        severity: PreflightSeverity::Error,
                        message: err.clone(),
                    });
                }
            }
            (lin_res.pdf_bytes, Some(ver))
        } else {
            (base_pdf, None)
        };

        if let Some(ref res_name) = sep_all_res_name {
            issues.push(PreflightIssue {
                category: "PrinterMarks".to_string(),
                code: "MARKS-ALL-CS".to_string(),
                severity: PreflightSeverity::Info,
                message: format!(
                    "Emitted 4-plate /Separation /All registration resource /{res_name}"
                ),
            });
        }

        let press_ready = !issues
            .iter()
            .any(|i| i.severity == PreflightSeverity::Error);

        let report = PrintProductionReport {
            standard: self.config.standard,
            pdf_version: version.to_string(),
            page_count: pages.len(),
            output_byte_len: final_pdf.len(),
            press_ready,
            compiled_spot_colors: compiled_spots,
            compiled_devicen_spaces: compiled_devicen,
            plate_names,
            output_intent: output_intent_emission,
            overprint_report,
            page_box_reports,
            printer_marks_summaries: marks_summaries,
            pdfua_report,
            linearization_report: lin_report,
            issues,
        };

        Ok((final_pdf, report))
    }

    /// Inspect and preflight an existing PDF byte stream against `self.config.standard`.
    pub fn preflight_pdf(&self, pdf_bytes: &[u8]) -> Result<PrintProductionReport> {
        let profile = PdfResourceProfile::standard();
        let doc = PdfDocument::parse(pdf_bytes, &profile)?;
        let mut issues = Vec::new();

        // Check /OutputIntents in Catalog
        let catalog = doc
            .trailer
            .get("Root")
            .and_then(|r| doc.resolve(r))
            .and_then(PdfObj::as_dict);
        let has_output_intent = catalog
            .and_then(|c| c.get("OutputIntents"))
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_array)
            .is_some_and(|arr| !arr.is_empty());

        if self.config.standard.requires_output_intent() && !has_output_intent {
            issues.push(PreflightIssue {
                category: "OutputIntent".to_string(),
                code: "OI-MISSING".to_string(),
                severity: PreflightSeverity::Error,
                message: format!(
                    "{:?} requires /OutputIntents in Catalog",
                    self.config.standard
                ),
            });
        }

        // Check /Trapped in /Info when PDF/X
        if self.config.standard.requires_explicit_trapped() {
            let trapped_name = doc
                .trailer
                .get("Info")
                .and_then(|r| doc.resolve(r))
                .and_then(PdfObj::as_dict)
                .and_then(|d| d.get("Trapped"))
                .and_then(PdfObj::as_name);
            if !matches!(trapped_name, Some("True" | "False")) {
                issues.push(PreflightIssue {
                    category: "TrapNet".to_string(),
                    code: "PDFX-TRAP-001".to_string(),
                    severity: PreflightSeverity::Error,
                    message: format!(
                        "PDF/X requires /Info /Trapped to be /True or /False (found {:?})",
                        trapped_name
                    ),
                });
            }
        }

        // Check PDF/UA-1 if applicable
        let wants_ua =
            self.config.enforce_pdfua1 || self.config.standard == PdfPrintStandard::PdfUa1;
        let pdfua_report = if wants_ua {
            let rep = PdfUaAuditor::strict().audit_pdf_document(&doc);
            if !rep.compliant {
                for f in &rep.findings {
                    if f.severity == MatterhornSeverity::Failure {
                        issues.push(PreflightIssue {
                            category: "PDF/UA-1".to_string(),
                            code: f.code.clone(),
                            severity: PreflightSeverity::Error,
                            message: f.message.clone(),
                        });
                    }
                }
            }
            Some(rep)
        } else {
            None
        };

        // Check Linearization if header indicates /Linearized
        let header_slice = &pdf_bytes[..pdf_bytes.len().min(1024)];
        let lin_report = if header_slice
            .windows(b"/Linearized".len())
            .any(|w| w == b"/Linearized")
        {
            Some(verify_linearized_pdf(pdf_bytes))
        } else {
            None
        };

        let press_ready = !issues
            .iter()
            .any(|i| i.severity == PreflightSeverity::Error);

        Ok(PrintProductionReport {
            standard: self.config.standard,
            pdf_version: self.config.standard.pdf_version().to_string(),
            page_count: doc.total_page_count(),
            output_byte_len: pdf_bytes.len(),
            press_ready,
            compiled_spot_colors: Vec::new(),
            compiled_devicen_spaces: Vec::new(),
            plate_names: Vec::new(),
            output_intent: None,
            overprint_report: OverprintValidationReport {
                passed: true,
                checked_usages: 0,
                violations: Vec::new(),
            },
            page_box_reports: Vec::new(),
            printer_marks_summaries: Vec::new(),
            pdfua_report,
            linearization_report: lin_report,
            issues,
        })
    }
}

/// Build a deterministic UTF-8 XMP metadata packet containing PDF/X (`pdfxid:GTS_PDFXVersion`),
/// PDF/A (`pdfaid:part`, `pdfaid:conformance`), PDF/UA (`pdfuaid:part`), and `pdf:Trapped`.
pub fn build_print_pro_xmp_packet(config: &PrintProductionConfig, include_pdfua: bool) -> Vec<u8> {
    let mut seed = Vec::with_capacity(128);
    seed.extend_from_slice(b"hwp2x-print-pro-xmp|");
    seed.extend_from_slice(config.title.as_bytes());
    seed.push(b'|');
    seed.extend_from_slice(config.timestamp_iso.as_bytes());
    let h = sha256(&seed);
    let doc_id = format!(
        "uuid:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-4{:01x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        h[0],
        h[1],
        h[2],
        h[3],
        h[4],
        h[5],
        h[6] & 0x0F,
        h[7],
        (h[8] & 0x3F) | 0x80,
        h[9],
        h[10],
        h[11],
        h[12],
        h[13],
        h[14],
        h[15]
    );

    let title = escape_xml(&config.title);
    let creator = escape_xml(&config.creator);
    let ts = escape_xml(&config.timestamp_iso);
    let trapped = config.trapnet.trapped.xmp_value();

    let mut xml = String::with_capacity(2048);
    xml.push_str("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n");
    xml.push_str("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n");
    xml.push_str(" <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n");
    xml.push_str(
        "  <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n",
    );
    xml.push_str("   <dc:format>application/pdf</dc:format>\n");
    let _ = writeln!(
        xml,
        "   <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{title}</rdf:li></rdf:Alt></dc:title>"
    );
    let _ = writeln!(
        xml,
        "   <dc:creator><rdf:Seq><rdf:li>{creator}</rdf:li></rdf:Seq></dc:creator>"
    );
    xml.push_str("  </rdf:Description>\n");

    xml.push_str("  <rdf:Description rdf:about=\"\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\">\n");
    xml.push_str("   <pdf:Producer>hwp2x</pdf:Producer>\n");
    let _ = writeln!(xml, "   <pdf:Trapped>{trapped}</pdf:Trapped>");
    xml.push_str("   <xmp:CreatorTool>hwp2x</xmp:CreatorTool>\n");
    let _ = writeln!(xml, "   <xmp:CreateDate>{ts}</xmp:CreateDate>");
    let _ = writeln!(xml, "   <xmp:ModifyDate>{ts}</xmp:ModifyDate>");
    let _ = writeln!(xml, "   <xmpMM:DocumentID>{doc_id}</xmpMM:DocumentID>");
    let _ = writeln!(xml, "   <xmpMM:InstanceID>{doc_id}</xmpMM:InstanceID>");
    xml.push_str("  </rdf:Description>\n");

    if let Some(pdfx_tag) = config.standard.pdfx_version_tag() {
        xml.push_str(
            "  <rdf:Description rdf:about=\"\" xmlns:pdfxid=\"http://www.npes.org/pdfx/ns/id/\">\n",
        );
        let _ = writeln!(
            xml,
            "   <pdfxid:GTS_PDFXVersion>{pdfx_tag}</pdfxid:GTS_PDFXVersion>"
        );
        xml.push_str("  </rdf:Description>\n");
    }

    if let Some((part, conf)) = config.standard.pdfa_part_conformance() {
        xml.push_str(
            "  <rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n",
        );
        let _ = writeln!(xml, "   <pdfaid:part>{part}</pdfaid:part>");
        let _ = writeln!(xml, "   <pdfaid:conformance>{conf}</pdfaid:conformance>");
        xml.push_str("  </rdf:Description>\n");
    }

    if include_pdfua {
        xml.push_str("  <rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\">\n");
        xml.push_str("   <pdfuaid:part>1</pdfuaid:part>\n");
        xml.push_str("  </rdf:Description>\n");
    }

    xml.push_str(" </rdf:RDF>\n");
    xml.push_str("</x:xmpmeta>\n");
    xml.push_str("<?xpacket end=\"w\"?>");
    xml.into_bytes()
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\0' => {}
            c => out.push(c),
        }
    }
    out
}

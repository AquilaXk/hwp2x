//! Production PDF Content-Stream Optimizer, CFF/OTF Font Subsetter, Transparency Group
//! & Form XObject Deduplication Engine (Wave 18).
//!
//! Pure-Rust, 100% deterministic, zero-`unsafe`, `wasm32`-safe engine suite composed of:
//! - [`stream_opt`]: State-tracking PDF content-stream compiler & multi-pass optimizer
//!   (graphics-state stack elision, dead-store removal, `cm` composition, empty `q Q` removal,
//!   exact `Td`/`Tj` → `TJ` kerning compaction, and canonical minimal number formatting)
//! - [`cff_subset`]: OpenType CFF (`OTTO` / `CFF `) CIDFontType0 subsetter, `/DW` + `/W`
//!   compressed width builder, and UTF-16BE `/ToUnicode` CMap generator
//! - [`transparency_shading`]: PDF 1.4+ `/ExtGState` registry (fill/stroke alpha, all 16 PDF
//!   blend modes, overprint `/OP`/`/op`/`/OPM`), isolated & knockout `/Group` transparency
//!   groups, and Type 2 Axial / Type 3 Radial `/Shading` + stitched Type 3 `/Function` engine
//! - [`xobject_dedup`]: Multi-page Form XObject (`/Subtype /Form`) SHA-256 deduplicator,
//!   origin-normalized subtree canonicalizer, and per-XObject `/Resources` manager.

pub mod cff_subset;
pub mod stream_opt;
pub mod transparency_shading;
pub mod xobject_dedup;

#[cfg(test)]
mod tests;

pub use cff_subset::{
    CFF_FIRST_CUSTOM_SID, CffDictEntry, CffDictOp, CffHeader, CffIndex, CffNumber, CffPdfFontRefs,
    CffSubsetError, CffSubsetOptions, CffSubsetResult, CffTopDict, CidWidthEntry, CidWidthTable,
    MAX_CMAP_BLOCK_ENTRIES, ParsedCff, ParsedFdSelect, ParsedFontDict, ParsedPrivateDict,
    SyntheticCffFontSpec, SyntheticCffGlyph, build_synthetic_otf_cff, build_tounicode_cmap,
    emit_cff_font_objects, encode_cff_dict, encode_cff_index, encode_cff_int, encode_cff_real,
    parse_cff_dict, subset_cff_table, subset_otf_cff,
};
pub use stream_opt::{
    DEFAULT_STATE_EPSILON, FontAdvanceMetrics, FontMetricsTable, MAX_GSTATE_STACK_DEPTH,
    OptimizedStream, PdfColorState, PdfDashPattern, PdfGraphicsState, PdfLineCap, PdfLineJoin,
    PdfOp, PdfStreamCompiler, PdfTextState, PdfTextString, StreamOptOptions, StreamOptStats,
    TjElement, format_pdf_num, optimize_content_stream, optimize_ops, parse_content_stream,
    serialize_ops, write_pdf_num,
};
pub use transparency_shading::{
    AxialShadingSpec, ExtGStateRegistry, ExtGStateSpec, PdfBlendMode, PdfColorFunction,
    PdfShadingSpec, RadialShadingSpec, ShadingColorSpace, ShadingExtend, ShadingRegistry,
    ShadingStop, SoftMaskSetting, TransparencyColorSpace, TransparencyGroupSpec,
    TransparencyGroupXObject, Type2ExpFunction, Type3StitchFunction,
};
pub use xobject_dedup::{
    CandidateId, DedupPlan, FormResolution, FormTemplateCandidate, FormTemplateKind,
    FormXObjectDeduplicator, FormXObjectResources, HoistedFormXObject, PaintPdfContext,
    ResourceObjectMap, XObjectDedupConfig, XObjectDedupStats, compile_commands_with_offset,
    compile_layer_node_to_candidate, format_form_invocation,
};

use crate::error::{Hwp2xError, Result};
use crate::paint::{LayerNode, PaintDocument, PaintPlane, RenderProfile};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, build_stream_object, pdf_text_string, zlib_compress,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Default CSS-pixel (`96 DPI`) to PDF-point (`72 DPI`) conversion factor (`72 / 96 = 0.75`).
pub const DEFAULT_PX_TO_PT: f64 = 0.75;

/// Top-level configuration for [`PdfEnginePro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfEngineConfig {
    /// PDF header version string (default `"1.7"`).
    pub pdf_version: String,
    /// Apply FlateDecode (`zlib`) compression to page, Form XObject, CFF, and CMap streams.
    pub compress_streams: bool,
    /// Run the state-tracking [`stream_opt`] optimizer on page and Form XObject streams.
    pub optimize_streams: bool,
    /// Content-stream optimizer options.
    pub stream_opt: StreamOptOptions,
    /// Enable multi-page Form XObject deduplication and hoisting.
    pub dedup_xobjects: bool,
    /// Form XObject deduplicator options.
    pub xobject_dedup: XObjectDedupConfig,
    /// OpenType CFF subsetter options.
    #[serde(skip)]
    pub cff_options: CffSubsetOptions,
    /// Conversion factor from Paint IR pixels to PDF points (default `0.75`).
    pub px_to_pt: f64,
    /// Page-level transparency blending group emitted on pages that use transparency/blend modes.
    pub page_transparency_group: Option<TransparencyGroupSpec>,
    /// Include deterministic MD5 `/ID` in the PDF trailer.
    pub include_file_id: bool,
    /// Optional document title written to `/Info`.
    pub title: Option<String>,
    /// `/Producer` metadata string written to `/Info`.
    pub producer: String,
}

impl Default for PdfEngineConfig {
    fn default() -> Self {
        Self {
            pdf_version: "1.7".to_string(),
            compress_streams: true,
            optimize_streams: true,
            stream_opt: StreamOptOptions::default(),
            dedup_xobjects: true,
            xobject_dedup: XObjectDedupConfig::default(),
            cff_options: CffSubsetOptions::default(),
            px_to_pt: DEFAULT_PX_TO_PT,
            page_transparency_group: Some(TransparencyGroupSpec::srgb_isolated()),
            include_file_id: true,
            title: None,
            producer: "hwp2x PdfEnginePro".to_string(),
        }
    }
}

/// Comprehensive build statistics returned by [`PdfEnginePro`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfBuildStats {
    /// Total number of pages emitted.
    pub page_count: usize,
    /// Total raw uncompressed content-stream bytes before optimization & XObject hoisting.
    pub raw_stream_bytes: usize,
    /// Total optimized uncompressed content-stream bytes (pages + unique hoisted Form XObjects).
    pub optimized_stream_bytes: usize,
    /// Total compressed stream payload bytes written to the PDF (FlateDecode when enabled).
    pub compressed_stream_bytes: usize,
    /// Number of unique Form XObjects (`/Fm1..`) hoisted across the document.
    pub deduped_form_xobjects: usize,
    /// Total number of `/FmN Do` invocations across all pages.
    pub form_xobject_invocations: usize,
    /// Bytes saved specifically by Form XObject deduplication.
    pub form_xobject_bytes_saved: usize,
    /// Number of unique deduplicated `/ExtGState` dictionaries (`/gs1..`).
    pub ext_gstate_count: usize,
    /// Number of unique deduplicated `/Shading` dictionaries (`/Sh1..`).
    pub shading_count: usize,
    /// Number of transparency groups emitted (pages + isolated Form XObjects).
    pub transparency_group_count: usize,
    /// Number of OpenType CFF fonts subsetted and embedded as `/CIDFontType0C`.
    pub cff_fonts_subsetted: usize,
    /// Total glyphs retained across all subsetted CFF fonts.
    pub cff_glyphs_retained: usize,
    /// Total redundant graphics-state operators elided by `stream_opt`.
    pub elided_state_ops: usize,
    /// Total straight-line dead state stores elided by `stream_opt`.
    pub elided_dead_state_ops: usize,
    /// Total empty/state-only `q ... Q` wrappers eliminated.
    pub elided_empty_q_pairs: usize,
    /// Total text runs merged into compact `TJ` kerning arrays.
    pub merged_tj_runs: usize,
    /// Total serialized PDF file size in bytes.
    pub total_pdf_bytes: usize,
}

impl PdfBuildStats {
    pub fn stream_savings_bytes(&self) -> usize {
        self.raw_stream_bytes
            .saturating_sub(self.optimized_stream_bytes)
    }

    pub fn stream_savings_percent(&self) -> f64 {
        if self.raw_stream_bytes == 0 {
            0.0
        } else {
            (self.stream_savings_bytes() as f64 / self.raw_stream_bytes as f64) * 100.0
        }
    }

    pub fn total_compression_percent(&self) -> f64 {
        if self.raw_stream_bytes == 0 {
            0.0
        } else {
            let saved = self
                .raw_stream_bytes
                .saturating_sub(self.compressed_stream_bytes);
            (saved as f64 / self.raw_stream_bytes as f64) * 100.0
        }
    }
}

/// OpenType CFF font input to be subsetted and embedded by [`PdfEnginePro::build_from_pages`].
#[derive(Debug, Clone)]
pub struct EngineCffFontInput {
    /// PDF font resource name without leading `/` (e.g. `"F2"`).
    pub resource_name: String,
    /// Raw `.otf` (`OTTO`) binary bytes.
    pub otf_bytes: Vec<u8>,
    /// Unicode codepoints used across the document for this font.
    pub used_codepoints: Vec<char>,
}

/// Explicit page input for [`PdfEnginePro::build_from_pages`].
#[derive(Debug, Clone)]
pub struct EnginePageInput {
    pub width_pt: f64,
    pub height_pt: f64,
    /// Page-unique raw content-stream bytes.
    pub body_stream: Vec<u8>,
    /// Reusable template candidates placed on this page (headers, footers, watermarks, logos, groups).
    pub templates: Vec<FormTemplateCandidate>,
    /// Optional explicit `/ExtGState` specs used by this page.
    pub ext_gstates: Vec<ExtGStateSpec>,
    /// Optional explicit `/Shading` specs used by this page.
    pub shadings: Vec<PdfShadingSpec>,
    /// Optional explicit page-level transparency group override.
    pub transparency_group: Option<TransparencyGroupSpec>,
}

impl EnginePageInput {
    /// Create an A4 portrait page (`595.28 x 841.89 pt`) with empty body stream.
    pub fn a4() -> Self {
        Self {
            width_pt: 595.28,
            height_pt: 841.89,
            body_stream: Vec::new(),
            templates: Vec::new(),
            ext_gstates: Vec::new(),
            shadings: Vec::new(),
            transparency_group: None,
        }
    }
}

/// Complete output artifact of a [`PdfEnginePro`] build.
#[derive(Debug, Clone)]
pub struct PdfBuildOutput {
    pub pdf_bytes: Vec<u8>,
    pub stats: PdfBuildStats,
    pub page_object_ids: Vec<u32>,
    pub form_xobject_ids: BTreeMap<String, u32>,
    pub ext_gstate_ids: BTreeMap<String, u32>,
    pub shading_ids: BTreeMap<String, u32>,
    pub cff_font_refs: BTreeMap<String, CffPdfFontRefs>,
    pub cff_subsets: BTreeMap<String, CffSubsetResult>,
    pub dedup_plan: DedupPlan,
}

#[derive(Debug, Clone)]
enum PageSegment {
    InlineBytes(Vec<u8>),
    Template(CandidateId),
}

/// Production PDF engine coordinating stream optimization, CFF subsetting, `/ExtGState` +
/// transparency groups, Type 2/3 `/Shading` gradients, and multi-page Form XObject deduplication.
#[derive(Debug, Clone)]
pub struct PdfEnginePro {
    config: PdfEngineConfig,
}

impl Default for PdfEnginePro {
    fn default() -> Self {
        Self::new(PdfEngineConfig::default())
    }
}

impl PdfEnginePro {
    pub fn new(config: PdfEngineConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &PdfEngineConfig {
        &self.config
    }

    /// Optimize an individual raw PDF content stream using this engine's [`StreamOptOptions`].
    pub fn optimize_stream(&self, raw: &[u8]) -> OptimizedStream {
        optimize_content_stream(raw, &self.config.stream_opt)
    }

    /// Subset an OpenType CFF (`.otf`) binary using this engine's [`CffSubsetOptions`].
    pub fn subset_cff_font(
        &self,
        otf_bytes: &[u8],
        codepoints: &[char],
    ) -> std::result::Result<CffSubsetResult, CffSubsetError> {
        subset_otf_cff(otf_bytes, codepoints, &self.config.cff_options)
    }

    /// Build a complete, optimized PDF document from explicit [`EnginePageInput`]s and optional
    /// OpenType CFF fonts.
    pub fn build_from_pages(
        &self,
        pages: &[EnginePageInput],
        cff_fonts: &[EngineCffFontInput],
    ) -> Result<PdfBuildOutput> {
        if pages.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "PdfEnginePro requires at least one page".to_string(),
            ));
        }

        let mut ext_gstates = ExtGStateRegistry::new();
        let mut shadings = ShadingRegistry::new();
        let mut dedup_cfg = self.config.xobject_dedup.clone();
        if !self.config.dedup_xobjects {
            dedup_cfg.min_occurrences = usize::MAX;
        }
        dedup_cfg.compress_streams = self.config.compress_streams;
        dedup_cfg.optimize_form_streams = self.config.optimize_streams;
        let mut dedup = FormXObjectDeduplicator::new(dedup_cfg);

        // Register explicit ExtGStates, Shadings, and per-page template candidates
        let mut page_segments: Vec<Vec<PageSegment>> = Vec::with_capacity(pages.len());
        let mut page_dims: Vec<(f64, f64)> = Vec::with_capacity(pages.len());
        let mut page_group_overrides: Vec<Option<TransparencyGroupSpec>> =
            Vec::with_capacity(pages.len());
        let mut raw_stream_bytes = 0usize;

        for (page_idx, page) in pages.iter().enumerate() {
            for gs in &page.ext_gstates {
                let _ = ext_gstates.register(gs.clone());
            }
            for sh in &page.shadings {
                let _ = shadings.register(sh.clone());
            }
            let mut segs = Vec::with_capacity(page.templates.len() + 1);
            for tmpl in &page.templates {
                raw_stream_bytes += tmpl.stream_bytes.len();
                let cid = dedup.record(page_idx, tmpl.clone());
                segs.push(PageSegment::Template(cid));
            }
            if !page.body_stream.is_empty() {
                raw_stream_bytes += page.body_stream.len();
                segs.push(PageSegment::InlineBytes(page.body_stream.clone()));
            }
            page_segments.push(segs);
            page_dims.push((page.width_pt.max(1.0), page.height_pt.max(1.0)));
            page_group_overrides.push(page.transparency_group);
        }

        self.assemble_pdf(
            &page_dims,
            &page_segments,
            &page_group_overrides,
            raw_stream_bytes,
            &ext_gstates,
            &shadings,
            &dedup,
            cff_fonts,
        )
    }

    /// Compile a multi-page Paint IR v2 [`PaintDocument`] directly into an optimized PDF with
    /// automatic Form XObject deduplication, `/ExtGState` alpha & blend modes, Type 2/3 `/Shading`
    /// gradients, isolated transparency groups, and content-stream optimization.
    pub fn build_from_paint_document(&self, doc: &PaintDocument) -> Result<PdfBuildOutput> {
        if doc.pages.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "PaintDocument contains zero pages".to_string(),
            ));
        }

        let mut ext_gstates = ExtGStateRegistry::new();
        let mut shadings = ShadingRegistry::new();
        let mut dedup_cfg = self.config.xobject_dedup.clone();
        if !self.config.dedup_xobjects {
            dedup_cfg.min_occurrences = usize::MAX;
        }
        dedup_cfg.compress_streams = self.config.compress_streams;
        dedup_cfg.optimize_form_streams = self.config.optimize_streams;
        let mut dedup = FormXObjectDeduplicator::new(dedup_cfg);

        let mut page_segments: Vec<Vec<PageSegment>> = Vec::with_capacity(doc.pages.len());
        let mut page_dims: Vec<(f64, f64)> = Vec::with_capacity(doc.pages.len());
        let mut page_group_overrides: Vec<Option<TransparencyGroupSpec>> =
            Vec::with_capacity(doc.pages.len());
        let mut raw_stream_bytes = 0usize;

        let px_to_pt = self.config.px_to_pt;

        for (page_idx, page) in doc.pages.iter().enumerate() {
            let width_pt = (page.width_px * px_to_pt).max(1.0);
            let height_pt = (page.height_px * px_to_pt).max(1.0);
            let mut segs: Vec<PageSegment> = Vec::new();
            let mut pending_inline = PdfStreamCompiler::new(self.config.stream_opt.clone());
            let mut page_has_isolation = false;

            let flush_inline = |compiler: &mut PdfStreamCompiler,
                                segs: &mut Vec<PageSegment>,
                                raw_acc: &mut usize| {
                if !compiler.is_empty() {
                    let bytes = compiler.to_unoptimized_bytes();
                    *raw_acc += bytes.len();
                    segs.push(PageSegment::InlineBytes(bytes));
                    *compiler = PdfStreamCompiler::new(self.config.stream_opt.clone());
                }
            };

            for plane in PaintPlane::ALL {
                let Some(layer) = page.tree.plane(plane) else {
                    continue;
                };
                for node in &layer.nodes {
                    if page.tree.profile == RenderProfile::Print && node.is_editor_only() {
                        continue;
                    }
                    let is_template_candidate = matches!(
                        node,
                        LayerNode::Group { .. } | LayerNode::IsolationGroup { .. }
                    );
                    if matches!(node, LayerNode::IsolationGroup { .. })
                        || matches!(
                            node,
                            LayerNode::Group {
                                isolation: true,
                                ..
                            }
                        )
                    {
                        page_has_isolation = true;
                    }

                    let mut ctx = PaintPdfContext {
                        page_height_pt: height_pt,
                        px_to_pt,
                        default_font_name: "F1",
                        ext_gstates: &mut ext_gstates,
                        shadings: &mut shadings,
                    };

                    if is_template_candidate {
                        // Measure raw unoptimized byte cost using scratch registries so we never
                        // pollute the document's ExtGState/Shading registries with unshifted copies.
                        let mut raw_flat = Vec::new();
                        node.flatten_into(page.tree.profile, &mut raw_flat);
                        let mut scratch_gs = ExtGStateRegistry::new();
                        let mut scratch_sh = ShadingRegistry::new();
                        let mut scratch_ctx = PaintPdfContext {
                            page_height_pt: height_pt,
                            px_to_pt,
                            default_font_name: "F1",
                            ext_gstates: &mut scratch_gs,
                            shadings: &mut scratch_sh,
                        };
                        let mut raw_comp = PdfStreamCompiler::new(self.config.stream_opt.clone());
                        compile_commands_with_offset(
                            &raw_flat,
                            &mut scratch_ctx,
                            0.0,
                            0.0,
                            &mut raw_comp,
                        );
                        let raw_len = raw_comp.to_unoptimized_bytes().len();

                        if let Some(cand) =
                            compile_layer_node_to_candidate(node, &mut ctx, &self.config.stream_opt)
                        {
                            flush_inline(&mut pending_inline, &mut segs, &mut raw_stream_bytes);
                            raw_stream_bytes += raw_len.max(cand.stream_bytes.len());
                            let cid = dedup.record(page_idx, cand);
                            segs.push(PageSegment::Template(cid));
                        }
                    } else {
                        let mut flat = Vec::new();
                        node.flatten_into(page.tree.profile, &mut flat);
                        compile_commands_with_offset(
                            &flat,
                            &mut ctx,
                            0.0,
                            0.0,
                            &mut pending_inline,
                        );
                    }
                }
            }

            flush_inline(&mut pending_inline, &mut segs, &mut raw_stream_bytes);
            page_segments.push(segs);
            page_dims.push((width_pt, height_pt));
            page_group_overrides.push(if page_has_isolation {
                self.config.page_transparency_group
            } else {
                None
            });
        }

        self.assemble_pdf(
            &page_dims,
            &page_segments,
            &page_group_overrides,
            raw_stream_bytes,
            &ext_gstates,
            &shadings,
            &dedup,
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble_pdf(
        &self,
        page_dims: &[(f64, f64)],
        page_segments: &[Vec<PageSegment>],
        page_group_overrides: &[Option<TransparencyGroupSpec>],
        raw_stream_bytes: usize,
        ext_gstates: &ExtGStateRegistry,
        shadings: &ShadingRegistry,
        dedup: &FormXObjectDeduplicator,
        cff_fonts: &[EngineCffFontInput],
    ) -> Result<PdfBuildOutput> {
        let dedup_plan = dedup.finalize(&self.config.stream_opt);

        let mut writer = PdfObjectWriter::with_capacity(
            page_dims.len() * 3
                + dedup_plan.hoisted.len()
                + ext_gstates.len()
                + shadings.len()
                + 16,
        );
        let catalog_id = writer.reserve();
        let pages_id = writer.reserve();

        // 1. Built-in fallback Type1 Helvetica font `/F1`
        let mut resource_map = ResourceObjectMap::default();
        let f1_id = writer.alloc(
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_vec(),
        );
        resource_map.fonts.insert("F1".to_string(), f1_id);

        // 2. Subset & emit OpenType CFF fonts (`/Subtype /Type0` + `/CIDFontType0C` + `/ToUnicode`)
        let mut cff_font_refs: BTreeMap<String, CffPdfFontRefs> = BTreeMap::new();
        let mut cff_subsets: BTreeMap<String, CffSubsetResult> = BTreeMap::new();
        let mut cff_glyphs_retained = 0usize;
        for font_in in cff_fonts {
            let subset = subset_otf_cff(
                &font_in.otf_bytes,
                &font_in.used_codepoints,
                &self.config.cff_options,
            )
            .map_err(|e| Hwp2xError::InvalidFormat(format!("CFF subset error: {e}")))?;
            let refs = emit_cff_font_objects(&mut writer, &subset, self.config.compress_streams);
            cff_glyphs_retained += usize::from(subset.glyph_count);
            resource_map
                .fonts
                .insert(font_in.resource_name.clone(), refs.type0_font_id);
            cff_font_refs.insert(font_in.resource_name.clone(), refs);
            cff_subsets.insert(font_in.resource_name.clone(), subset);
        }

        // 3. Emit deduplicated `/ExtGState` & `/Shading` objects
        let ext_gstate_ids = ext_gstates.emit_all(&mut writer);
        let shading_ids = shadings.emit_all(&mut writer);
        resource_map.ext_gstates = ext_gstate_ids.clone();
        resource_map.shadings = shading_ids.clone();

        // 4. Emit hoisted `/Subtype /Form` XObjects
        let form_xobject_ids = dedup_plan.emit_form_xobjects(&mut writer, &resource_map);
        resource_map.xobjects = form_xobject_ids.clone();

        let mut transparency_group_count = dedup_plan
            .hoisted
            .iter()
            .filter(|h| h.transparency_group.is_some())
            .count();

        let mut optimized_stream_bytes: usize = dedup_plan
            .hoisted
            .iter()
            .map(|h| h.stream_bytes.len())
            .sum();
        let mut compressed_stream_bytes: usize = dedup_plan
            .hoisted
            .iter()
            .map(|h| {
                if self.config.compress_streams {
                    zlib_compress(&h.stream_bytes).len()
                } else {
                    h.stream_bytes.len()
                }
            })
            .sum();

        let mut total_opt_stats = StreamOptStats::default();
        let mut page_object_ids: Vec<u32> = Vec::with_capacity(page_dims.len());
        let doc_uses_transparency = ext_gstates.any_uses_transparency();

        // 5. Assemble, optimize, compress, and emit each page
        for (page_idx, &(width_pt, height_pt)) in page_dims.iter().enumerate() {
            let mut combined = String::new();
            for seg in &page_segments[page_idx] {
                match seg {
                    PageSegment::InlineBytes(bytes) => {
                        combined.push_str(&String::from_utf8_lossy(bytes));
                        if !combined.ends_with('\n') && !combined.is_empty() {
                            combined.push('\n');
                        }
                    }
                    PageSegment::Template(cid) => {
                        combined.push_str(&dedup_plan.format_candidate_stream(*cid));
                    }
                }
            }

            let final_page_bytes = if self.config.optimize_streams && !combined.is_empty() {
                let opt = optimize_content_stream(combined.as_bytes(), &self.config.stream_opt);
                total_opt_stats.accumulate(&opt.stats);
                opt.bytes
            } else {
                combined.into_bytes()
            };

            optimized_stream_bytes += final_page_bytes.len();
            let (payload, filter) = if self.config.compress_streams {
                (zlib_compress(&final_page_bytes), " /Filter /FlateDecode")
            } else {
                (final_page_bytes.clone(), "")
            };
            compressed_stream_bytes += payload.len();

            let content_dict = format!("<< /Length {}{filter} >>", payload.len());
            let content_id = writer.alloc(build_stream_object(&content_dict, &payload));

            // Collect exact page resources (direct ops + invoked XObjects)
            let mut page_res = FormXObjectResources::scan_from_stream_bytes(&final_page_bytes);
            for fm in dedup_plan.xobjects_for_page(page_idx) {
                page_res.xobjects.insert(fm);
            }
            // Include any explicitly registered fonts/ExtGStates/Shadings referenced in the page
            let page_res_inner = format_page_resources(&page_res, &resource_map);

            let effective_group = page_group_overrides[page_idx].or_else(|| {
                let uses_gs = !page_res.ext_gstates.is_empty() || doc_uses_transparency;
                if uses_gs {
                    self.config.page_transparency_group
                } else {
                    None
                }
            });
            let group_clause = if let Some(grp) = effective_group {
                transparency_group_count += 1;
                format!(" /Group {}", grp.to_pdf_dict())
            } else {
                String::new()
            };

            let page_dict = format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {} {}]{group_clause} /Resources << {page_res_inner} >> /Contents {content_id} 0 R >>",
                format_pdf_num(width_pt, 3),
                format_pdf_num(height_pt, 3),
            );
            let page_id = writer.alloc(page_dict.into_bytes());
            page_object_ids.push(page_id);
        }

        // 6. Emit `/Pages`, `/Catalog`, and `/Info`
        let mut kids = String::new();
        for (idx, &pid) in page_object_ids.iter().enumerate() {
            if idx > 0 {
                kids.push(' ');
            }
            let _ = write!(kids, "{pid} 0 R");
        }
        writer.set(
            pages_id,
            format!(
                "<< /Type /Pages /Kids [{kids}] /Count {} >>",
                page_object_ids.len()
            )
            .into_bytes(),
        );
        writer.set(
            catalog_id,
            format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes(),
        );

        let mut extra_trailer = BTreeMap::new();
        let mut info = format!("<< /Producer {}", pdf_text_string(&self.config.producer));
        if let Some(title) = &self.config.title {
            let _ = write!(info, " /Title {}", pdf_text_string(title));
        }
        info.push_str(" >>");
        let info_id = writer.alloc(info.into_bytes());
        extra_trailer.insert("Info".to_string(), format!("{info_id} 0 R"));

        let pdf_bytes = writer.finish(
            &self.config.pdf_version,
            catalog_id,
            None,
            &extra_trailer,
            self.config.include_file_id,
        );

        let stats = PdfBuildStats {
            page_count: page_object_ids.len(),
            raw_stream_bytes,
            optimized_stream_bytes,
            compressed_stream_bytes,
            deduped_form_xobjects: dedup_plan.stats.hoisted_xobjects,
            form_xobject_invocations: dedup_plan.stats.hoisted_invocations,
            form_xobject_bytes_saved: dedup_plan.stats.bytes_saved,
            ext_gstate_count: ext_gstates.len(),
            shading_count: shadings.len(),
            transparency_group_count,
            cff_fonts_subsetted: cff_font_refs.len(),
            cff_glyphs_retained,
            elided_state_ops: total_opt_stats.elided_state_ops,
            elided_dead_state_ops: total_opt_stats.elided_dead_state_ops,
            elided_empty_q_pairs: total_opt_stats.elided_empty_q_pairs,
            merged_tj_runs: total_opt_stats.merged_tj_runs,
            total_pdf_bytes: pdf_bytes.len(),
        };

        Ok(PdfBuildOutput {
            pdf_bytes,
            stats,
            page_object_ids,
            form_xobject_ids,
            ext_gstate_ids,
            shading_ids,
            cff_font_refs,
            cff_subsets,
            dedup_plan,
        })
    }
}

fn format_page_resources(used: &FormXObjectResources, map: &ResourceObjectMap) -> String {
    let mut effective = used.clone();
    // Always include registered document fonts when the page has no explicit font refs or uses them,
    // and ensure every explicitly registered ExtGState/Shading used by this page is linked.
    let mut parts: Vec<String> = Vec::new();
    if effective.fonts.is_empty() && !map.fonts.is_empty() {
        for k in map.fonts.keys() {
            effective.fonts.insert(k.clone());
        }
    }
    let inner = effective.format_inner_dict(map);
    if !inner.is_empty() {
        parts.push(inner);
    }
    // Include document-level ExtGStates/Shadings if referenced only by explicit page specs
    if effective.ext_gstates.is_empty() && !map.ext_gstates.is_empty() {
        let mut s = String::from("/ExtGState <<");
        for (name, id) in &map.ext_gstates {
            let _ = write!(s, " /{name} {id} 0 R");
        }
        s.push_str(" >>");
        parts.push(s);
    }
    if effective.shadings.is_empty() && !map.shadings.is_empty() {
        let mut s = String::from("/Shading <<");
        for (name, id) in &map.shadings {
            let _ = write!(s, " /{name} {id} 0 R");
        }
        s.push_str(" >>");
        parts.push(s);
    }
    parts.join(" ")
}

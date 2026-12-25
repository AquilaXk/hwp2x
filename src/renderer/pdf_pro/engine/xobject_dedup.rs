//! Form XObject (`/Subtype /Form`) Deduplicator & Resource Manager (ISO 32000-1 §8.10).
//!
//! Pure-Rust, deterministic, zero-`unsafe`, `wasm32`-safe multi-page template hoisting engine:
//! - SHA-256 content-addressed hashing of canonicalized page templates (headers, footers,
//!   watermarks, logos, vector icons, repeating table headers, and isolated transparency groups)
//! - Origin-normalized local-space bounding-box compilation so identical subtrees placed at
//!   different `(x, y)` coordinates across pages share a single hoisted `/FmN` Form XObject
//! - Automatic resource dependency extraction (`/Font`, `/ExtGState`, `/Shading`, `/XObject`)
//!   producing self-contained minimal `/Resources` dictionaries on every Form XObject
//! - Compact invocation emission: `q <a b c d e f> cm /FmN Do Q` (or `/FmN Do` when identity)
//! - Exact per-page XObject usage tracking and byte-savings accounting.

use crate::paint::resources::sha256;
use crate::paint::{
    FillRule, LayerNode, PaintBrush, PaintColor, PaintCommand, PathVerb, SemanticRole, StrokeStyle,
    Transform2D, VectorPath,
};
use crate::renderer::pdf_pro::engine::stream_opt::{
    PdfLineCap, PdfLineJoin, PdfOp, PdfStreamCompiler, PdfTextString, StreamOptOptions,
    format_pdf_num, optimize_content_stream, parse_content_stream,
};
use crate::renderer::pdf_pro::engine::transparency_shading::{
    ExtGStateRegistry, ExtGStateSpec, PdfBlendMode, ShadingRegistry, TransparencyGroupSpec,
};
use crate::renderer::pdf_pro::{PdfObjectWriter, build_stream_object, zlib_compress};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// Cubic Bezier approximation constant for 90-degree elliptical arcs: `(4/3) * (sqrt(2) - 1)`.
const ELLIPSE_KAPPA: f64 = 0.552_284_749_830_793_6;

/// Handle referencing a recorded candidate inside [`FormXObjectDeduplicator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CandidateId(pub usize);

/// Semantic classification of a Form XObject template candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FormTemplateKind {
    Header,
    Footer,
    Watermark,
    Logo,
    VectorIcon,
    TableHeader,
    TransparencyGroup,
    #[default]
    Generic,
}

impl From<SemanticRole> for FormTemplateKind {
    fn from(role: SemanticRole) -> Self {
        match role {
            SemanticRole::Header => Self::Header,
            SemanticRole::Footer => Self::Footer,
            SemanticRole::Watermark => Self::Watermark,
            SemanticRole::Table => Self::TableHeader,
            SemanticRole::Shape => Self::VectorIcon,
            _ => Self::Generic,
        }
    }
}

/// Resource names referenced by a Form XObject's content stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormXObjectResources {
    pub fonts: BTreeSet<String>,
    pub ext_gstates: BTreeSet<String>,
    pub shadings: BTreeSet<String>,
    pub xobjects: BTreeSet<String>,
}

impl FormXObjectResources {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
            && self.ext_gstates.is_empty()
            && self.shadings.is_empty()
            && self.xobjects.is_empty()
    }

    /// Extract every referenced `/Font`, `/ExtGState`, `/Shading`, and `/XObject` name from `ops`.
    pub fn scan_from_ops(ops: &[PdfOp]) -> Self {
        let mut res = Self::new();
        for op in ops {
            match op {
                PdfOp::SetFont(name, _) => {
                    res.fonts.insert(name.clone());
                }
                PdfOp::SetExtGState(name) => {
                    res.ext_gstates.insert(name.clone());
                }
                PdfOp::PaintShading(name) => {
                    res.shadings.insert(name.clone());
                }
                PdfOp::DrawXObject(name) => {
                    res.xobjects.insert(name.clone());
                }
                _ => {}
            }
        }
        res
    }

    /// Parse raw content-stream bytes and collect all referenced resource names.
    pub fn scan_from_stream_bytes(bytes: &[u8]) -> Self {
        let ops = parse_content_stream(bytes);
        Self::scan_from_ops(&ops)
    }

    pub fn merge(&mut self, other: &Self) {
        self.fonts.extend(other.fonts.iter().cloned());
        self.ext_gstates.extend(other.ext_gstates.iter().cloned());
        self.shadings.extend(other.shadings.iter().cloned());
        self.xobjects.extend(other.xobjects.iter().cloned());
    }

    /// Format the inner entries of a PDF `/Resources << ... >>` dictionary (without outer `<< >>`).
    pub fn format_inner_dict(&self, map: &ResourceObjectMap) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.fonts.is_empty() {
            let mut s = String::from("/Font <<");
            let mut count = 0usize;
            for name in &self.fonts {
                if let Some(&id) = map.fonts.get(name) {
                    let _ = write!(s, " /{name} {id} 0 R");
                    count += 1;
                }
            }
            if count > 0 {
                s.push_str(" >>");
                parts.push(s);
            }
        }
        if !self.ext_gstates.is_empty() {
            let mut s = String::from("/ExtGState <<");
            let mut count = 0usize;
            for name in &self.ext_gstates {
                if let Some(&id) = map.ext_gstates.get(name) {
                    let _ = write!(s, " /{name} {id} 0 R");
                    count += 1;
                }
            }
            if count > 0 {
                s.push_str(" >>");
                parts.push(s);
            }
        }
        if !self.shadings.is_empty() {
            let mut s = String::from("/Shading <<");
            let mut count = 0usize;
            for name in &self.shadings {
                if let Some(&id) = map.shadings.get(name) {
                    let _ = write!(s, " /{name} {id} 0 R");
                    count += 1;
                }
            }
            if count > 0 {
                s.push_str(" >>");
                parts.push(s);
            }
        }
        if !self.xobjects.is_empty() {
            let mut s = String::from("/XObject <<");
            let mut count = 0usize;
            for name in &self.xobjects {
                if let Some(&id) = map.xobjects.get(name) {
                    let _ = write!(s, " /{name} {id} 0 R");
                    count += 1;
                }
            }
            if count > 0 {
                s.push_str(" >>");
                parts.push(s);
            }
        }
        parts.join(" ")
    }
}

/// Global indirect object ID lookup map used when serializing Page and Form XObject `/Resources`.
#[derive(Debug, Clone, Default)]
pub struct ResourceObjectMap {
    pub fonts: BTreeMap<String, u32>,
    pub ext_gstates: BTreeMap<String, u32>,
    pub shadings: BTreeMap<String, u32>,
    pub xobjects: BTreeMap<String, u32>,
}

/// Candidate visual subtree eligible for Form XObject (`/Subtype /Form`) deduplication.
#[derive(Debug, Clone, PartialEq)]
pub struct FormTemplateCandidate {
    /// Content stream in local Form coordinate space.
    pub stream_bytes: Vec<u8>,
    /// Form `/BBox [llx lly urx ury]` in local Form coordinate space.
    pub bbox: [f64; 4],
    /// Affine transform placing this Form XObject into page user space.
    pub placement_matrix: Transform2D,
    /// Resources referenced inside `stream_bytes`.
    pub resources: FormXObjectResources,
    /// Optional transparency group attributes (`/Group << /Type /Group /S /Transparency ... >>`).
    pub transparency_group: Option<TransparencyGroupSpec>,
    /// Semantic template classification.
    pub kind: FormTemplateKind,
    /// Optional human-readable label (excluded from content fingerprint).
    pub label: Option<String>,
}

impl FormTemplateCandidate {
    /// Create a candidate from raw local-space content-stream bytes and bounding box,
    /// automatically scanning referenced PDF resources.
    pub fn from_stream(
        stream_bytes: Vec<u8>,
        bbox: [f64; 4],
        placement_matrix: Transform2D,
        kind: FormTemplateKind,
    ) -> Self {
        let resources = FormXObjectResources::scan_from_stream_bytes(&stream_bytes);
        Self {
            stream_bytes,
            bbox,
            placement_matrix,
            resources,
            transparency_group: None,
            kind,
            label: None,
        }
    }

    pub fn with_transparency_group(mut self, group: TransparencyGroupSpec) -> Self {
        self.transparency_group = Some(group);
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Compute a deterministic SHA-256 content-addressing fingerprint over the Form payload,
    /// quantized `/BBox`, sorted resource dependencies, and optional `/Group` attributes.
    ///
    /// Deliberately excludes `placement_matrix` and `label` so identical subtrees positioned
    /// at different coordinates across pages share one Form XObject.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut buf = Vec::with_capacity(self.stream_bytes.len() + 128);
        buf.extend_from_slice(b"HWP2X_FORM_XOBJ_V1\0");
        buf.extend_from_slice(&(self.stream_bytes.len() as u64).to_be_bytes());
        buf.extend_from_slice(&self.stream_bytes);
        for &coord in &self.bbox {
            let q = if coord.is_finite() {
                (coord * 1000.0).round() as i64
            } else {
                0
            };
            buf.extend_from_slice(&q.to_be_bytes());
        }
        if let Some(grp) = self.transparency_group {
            buf.push(1);
            buf.extend_from_slice(grp.to_pdf_dict().as_bytes());
        } else {
            buf.push(0);
        }
        buf.push(b'F');
        for f in &self.resources.fonts {
            buf.extend_from_slice(f.as_bytes());
            buf.push(0);
        }
        buf.push(b'G');
        for g in &self.resources.ext_gstates {
            buf.extend_from_slice(g.as_bytes());
            buf.push(0);
        }
        buf.push(b'S');
        for s in &self.resources.shadings {
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        buf.push(b'X');
        for x in &self.resources.xobjects {
            buf.extend_from_slice(x.as_bytes());
            buf.push(0);
        }
        sha256(&buf)
    }
}

/// Configuration knobs for [`FormXObjectDeduplicator`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct XObjectDedupConfig {
    /// Minimum occurrences across the document required to hoist a template (default `2`).
    pub min_occurrences: usize,
    /// Minimum local stream byte length required to hoist (avoids overhead on tiny primitives; default `48`).
    pub min_stream_bytes: usize,
    /// Always hoist isolated/knockout transparency groups even if they occur only once (default `true`).
    pub force_hoist_transparency_groups: bool,
    /// Compress hoisted Form XObject streams with `/Filter /FlateDecode` (default `true`).
    pub compress_streams: bool,
    /// Optimize hoisted Form XObject streams with `stream_opt` before hashing/hoisting (default `true`).
    pub optimize_form_streams: bool,
    /// Maximum number of unique hoisted Form XObjects per document (safety cap; default `4096`).
    pub max_xobjects: usize,
    /// Decimal places for Form `/BBox` coordinates (default `3`).
    pub coord_precision: u8,
    /// Decimal places for invocation `cm` matrices (default `5`).
    pub matrix_precision: u8,
}

impl Default for XObjectDedupConfig {
    fn default() -> Self {
        Self {
            min_occurrences: 2,
            min_stream_bytes: 48,
            force_hoist_transparency_groups: true,
            compress_streams: true,
            optimize_form_streams: true,
            max_xobjects: 4096,
            coord_precision: 3,
            matrix_precision: 5,
        }
    }
}

/// Materialized unique Form XObject hoisted by [`FormXObjectDeduplicator`].
#[derive(Debug, Clone, PartialEq)]
pub struct HoistedFormXObject {
    /// PDF XObject resource name without leading `/` (e.g. `"Fm1"`).
    pub name: String,
    pub fingerprint: [u8; 32],
    pub stream_bytes: Vec<u8>,
    pub bbox: [f64; 4],
    pub resources: FormXObjectResources,
    pub transparency_group: Option<TransparencyGroupSpec>,
    pub kind: FormTemplateKind,
    pub occurrence_count: usize,
}

/// Resolution decision for a single recorded [`CandidateId`].
#[derive(Debug, Clone, PartialEq)]
pub enum FormResolution {
    /// Candidate was hoisted to shared Form XObject `name`; invoke via `q <matrix> cm /<name> Do Q`.
    Invoke { name: String, matrix: Transform2D },
    /// Candidate remained inline (either below `min_occurrences` or below `min_stream_bytes`).
    Inline {
        stream_bytes: Vec<u8>,
        matrix: Transform2D,
    },
}

/// Aggregate statistics produced by [`FormXObjectDeduplicator::finalize`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XObjectDedupStats {
    pub total_candidates: usize,
    pub unique_fingerprints: usize,
    pub hoisted_xobjects: usize,
    pub hoisted_invocations: usize,
    pub inline_fallbacks: usize,
    pub raw_inline_bytes: usize,
    pub hoisted_payload_bytes: usize,
    pub invocation_bytes: usize,
    pub bytes_saved: usize,
}

#[derive(Debug, Clone)]
struct RecordedCandidate {
    page_index: usize,
    candidate: FormTemplateCandidate,
}

/// Multi-page Form XObject deduplication plan produced by [`FormXObjectDeduplicator::finalize`].
#[derive(Debug, Clone)]
pub struct DedupPlan {
    pub hoisted: Vec<HoistedFormXObject>,
    pub resolutions: Vec<FormResolution>,
    pub page_xobjects: BTreeMap<usize, BTreeSet<String>>,
    pub stats: XObjectDedupStats,
    pub compress_streams: bool,
    pub coord_precision: u8,
    pub matrix_precision: u8,
}

impl DedupPlan {
    pub fn resolve(&self, id: CandidateId) -> Option<&FormResolution> {
        self.resolutions.get(id.0)
    }

    /// Render the PDF content-stream snippet invoking (or inlining) candidate `id`.
    pub fn format_candidate_stream(&self, id: CandidateId) -> String {
        let Some(res) = self.resolve(id) else {
            return String::new();
        };
        match res {
            FormResolution::Invoke { name, matrix } => {
                format_form_invocation(name, matrix, self.matrix_precision)
            }
            FormResolution::Inline {
                stream_bytes,
                matrix,
            } => {
                let body = String::from_utf8_lossy(stream_bytes);
                if matrix.is_identity() {
                    let mut out = body.into_owned();
                    if !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                    out
                } else {
                    format!(
                        "q {} cm\n{}\nQ\n",
                        format_matrix(matrix, self.matrix_precision),
                        body.trim_end()
                    )
                }
            }
        }
    }

    /// Return the set of hoisted Form XObject names (`/FmN` without `/`) invoked on `page_index`.
    pub fn xobjects_for_page(&self, page_index: usize) -> BTreeSet<String> {
        self.page_xobjects
            .get(&page_index)
            .cloned()
            .unwrap_or_default()
    }

    /// Emit every hoisted `/Subtype /Form` XObject into `writer` and return `(name -> obj_id)`.
    pub fn emit_form_xobjects(
        &self,
        writer: &mut PdfObjectWriter,
        resource_map: &ResourceObjectMap,
    ) -> BTreeMap<String, u32> {
        let mut emitted = BTreeMap::new();
        for form in &self.hoisted {
            let (payload, filter) = if self.compress_streams {
                (zlib_compress(&form.stream_bytes), " /Filter /FlateDecode")
            } else {
                (form.stream_bytes.clone(), "")
            };
            let res_inner = form.resources.format_inner_dict(resource_map);
            let group_clause = form
                .transparency_group
                .map(|g| format!(" /Group {}", g.to_pdf_dict()))
                .unwrap_or_default();
            let p = self.coord_precision;
            let dict = format!(
                "<< /Type /XObject /Subtype /Form /FormType 1 /BBox [{} {} {} {}] /Matrix [1 0 0 1 0 0]{group_clause} /Resources << {} >> /Length {}{filter} >>",
                format_pdf_num(form.bbox[0], p),
                format_pdf_num(form.bbox[1], p),
                format_pdf_num(form.bbox[2], p),
                format_pdf_num(form.bbox[3], p),
                res_inner,
                payload.len(),
            );
            let obj_id = writer.alloc(build_stream_object(&dict, &payload));
            emitted.insert(form.name.clone(), obj_id);
        }
        emitted
    }
}

/// Format a compact PDF Form XObject invocation (`q <a b c d e f> cm /FmN Do Q` or `/FmN Do`).
pub fn format_form_invocation(name: &str, matrix: &Transform2D, matrix_precision: u8) -> String {
    if matrix.is_identity() {
        format!("/{name} Do\n")
    } else {
        format!(
            "q {} cm /{name} Do Q\n",
            format_matrix(matrix, matrix_precision)
        )
    }
}

fn format_matrix(matrix: &Transform2D, precision: u8) -> String {
    let m = matrix.as_array();
    format!(
        "{} {} {} {} {} {}",
        format_pdf_num(m[0], precision),
        format_pdf_num(m[1], precision),
        format_pdf_num(m[2], precision),
        format_pdf_num(m[3], precision),
        format_pdf_num(m[4], precision),
        format_pdf_num(m[5], precision),
    )
}

/// Two-phase multi-page Form XObject deduplicator and resource manager.
#[derive(Debug, Clone)]
pub struct FormXObjectDeduplicator {
    config: XObjectDedupConfig,
    recorded: Vec<RecordedCandidate>,
}

impl Default for FormXObjectDeduplicator {
    fn default() -> Self {
        Self::new(XObjectDedupConfig::default())
    }
}

impl FormXObjectDeduplicator {
    pub fn new(config: XObjectDedupConfig) -> Self {
        Self {
            config,
            recorded: Vec::new(),
        }
    }

    pub fn config(&self) -> &XObjectDedupConfig {
        &self.config
    }

    /// Record a candidate subtree occurring on `page_index` and receive its [`CandidateId`].
    pub fn record(&mut self, page_index: usize, candidate: FormTemplateCandidate) -> CandidateId {
        let id = CandidateId(self.recorded.len());
        self.recorded.push(RecordedCandidate {
            page_index,
            candidate,
        });
        id
    }

    pub fn recorded_count(&self) -> usize {
        self.recorded.len()
    }

    /// Analyze all recorded candidates across pages, hoist qualifying unique templates into
    /// `/Fm1`, `/Fm2`, ..., and produce a deterministic [`DedupPlan`].
    pub fn finalize(&self, stream_opts: &StreamOptOptions) -> DedupPlan {
        // Step 1: Optionally optimize each candidate's local stream before fingerprinting
        let mut normalized: Vec<(usize, FormTemplateCandidate, [u8; 32])> =
            Vec::with_capacity(self.recorded.len());
        let mut counts: BTreeMap<[u8; 32], usize> = BTreeMap::new();
        let mut first_order: Vec<[u8; 32]> = Vec::new();

        for rec in &self.recorded {
            let mut cand = rec.candidate.clone();
            if self.config.optimize_form_streams && !cand.stream_bytes.is_empty() {
                let opt = optimize_content_stream(&cand.stream_bytes, stream_opts);
                cand.stream_bytes = opt.bytes;
                cand.resources = FormXObjectResources::scan_from_ops(&opt.ops);
            }
            let fp = cand.fingerprint();
            let entry = counts.entry(fp).or_insert(0);
            if *entry == 0 {
                first_order.push(fp);
            }
            *entry += 1;
            normalized.push((rec.page_index, cand, fp));
        }

        // Step 2: Decide which fingerprints get hoisted into Form XObjects
        let mut fp_to_name: BTreeMap<[u8; 32], String> = BTreeMap::new();
        let mut hoisted: Vec<HoistedFormXObject> = Vec::new();

        for fp in &first_order {
            if hoisted.len() >= self.config.max_xobjects {
                break;
            }
            let count = counts.get(fp).copied().unwrap_or(0);
            let Some((_, first_cand, _)) = normalized.iter().find(|(_, _, f)| f == fp) else {
                continue;
            };
            let force_group = self.config.force_hoist_transparency_groups
                && first_cand.transparency_group.is_some();
            let meets_threshold = count >= self.config.min_occurrences
                && first_cand.stream_bytes.len() >= self.config.min_stream_bytes;

            if force_group || meets_threshold {
                let name = format!("Fm{}", hoisted.len() + 1);
                fp_to_name.insert(*fp, name.clone());
                hoisted.push(HoistedFormXObject {
                    name,
                    fingerprint: *fp,
                    stream_bytes: first_cand.stream_bytes.clone(),
                    bbox: first_cand.bbox,
                    resources: first_cand.resources.clone(),
                    transparency_group: first_cand.transparency_group,
                    kind: first_cand.kind,
                    occurrence_count: count,
                });
            }
        }

        // Step 3: Resolve each candidate and accumulate exact byte-savings metrics
        let mut resolutions: Vec<FormResolution> = Vec::with_capacity(normalized.len());
        let mut page_xobjects: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
        let mut hoisted_invocations = 0usize;
        let mut inline_fallbacks = 0usize;
        let mut raw_inline_bytes = 0usize;
        let mut invocation_bytes = 0usize;

        for (page_idx, cand, fp) in normalized {
            raw_inline_bytes += cand.stream_bytes.len();
            if let Some(name) = fp_to_name.get(&fp) {
                hoisted_invocations += 1;
                let inv = format_form_invocation(
                    name,
                    &cand.placement_matrix,
                    self.config.matrix_precision,
                );
                invocation_bytes += inv.len();
                page_xobjects
                    .entry(page_idx)
                    .or_default()
                    .insert(name.clone());
                resolutions.push(FormResolution::Invoke {
                    name: name.clone(),
                    matrix: cand.placement_matrix,
                });
            } else {
                inline_fallbacks += 1;
                invocation_bytes += cand.stream_bytes.len();
                resolutions.push(FormResolution::Inline {
                    stream_bytes: cand.stream_bytes,
                    matrix: cand.placement_matrix,
                });
            }
        }

        let hoisted_payload_bytes: usize = hoisted.iter().map(|h| h.stream_bytes.len()).sum();
        let total_after = hoisted_payload_bytes + invocation_bytes;
        let bytes_saved = raw_inline_bytes.saturating_sub(total_after);

        let stats = XObjectDedupStats {
            total_candidates: resolutions.len(),
            unique_fingerprints: first_order.len(),
            hoisted_xobjects: hoisted.len(),
            hoisted_invocations,
            inline_fallbacks,
            raw_inline_bytes,
            hoisted_payload_bytes,
            invocation_bytes,
            bytes_saved,
        };

        DedupPlan {
            hoisted,
            resolutions,
            page_xobjects,
            stats,
            compress_streams: self.config.compress_streams,
            coord_precision: self.config.coord_precision,
            matrix_precision: self.config.matrix_precision,
        }
    }
}

// ============================================================================
// Paint IR -> Local-Space PDF Compiler & Origin-Normalized Subtree Extractor
// ============================================================================

/// Shared mutable registries passed while compiling Paint IR commands to PDF operators.
pub struct PaintPdfContext<'a> {
    pub page_height_pt: f64,
    pub px_to_pt: f64,
    pub default_font_name: &'a str,
    pub ext_gstates: &'a mut ExtGStateRegistry,
    pub shadings: &'a mut ShadingRegistry,
}

impl PaintPdfContext<'_> {
    #[inline]
    pub fn to_pdf_x(&self, x_px: f64) -> f64 {
        x_px * self.px_to_pt
    }

    #[inline]
    pub fn to_pdf_y(&self, y_px: f64) -> f64 {
        self.page_height_pt - y_px * self.px_to_pt
    }

    #[inline]
    pub fn rect_to_pdf(&self, rect: RectPx) -> [f64; 4] {
        let x = rect.x * self.px_to_pt;
        let w = rect.width * self.px_to_pt;
        let h = rect.height * self.px_to_pt;
        let y = self.page_height_pt - (rect.y + rect.height) * self.px_to_pt;
        [x, y, w, h]
    }
}

/// Compile a [`LayerNode`] into an origin-normalized [`FormTemplateCandidate`] suitable for
/// multi-page Form XObject deduplication.
///
/// Shifts emitted coordinates so the subtree's bounding box starts at `(0, 0)` in local Form
/// space, placing the translation in `placement_matrix`. Identical headers, logos, icons, or
/// table headers positioned at different locations on different pages therefore hash identically.
pub fn compile_layer_node_to_candidate(
    node: &LayerNode,
    ctx: &mut PaintPdfContext<'_>,
    stream_opts: &StreamOptOptions,
) -> Option<FormTemplateCandidate> {
    let mut flat = Vec::new();
    node.flatten_into(crate::paint::RenderProfile::Print, &mut flat);
    if flat.is_empty() {
        return None;
    }

    let bbox_page = estimate_commands_pdf_bbox(&flat, ctx).unwrap_or([0.0, 0.0, 100.0, 100.0]);
    let origin_x = bbox_page[0];
    let origin_y = bbox_page[1];
    let local_w = (bbox_page[2] - bbox_page[0]).max(1.0);
    let local_h = (bbox_page[3] - bbox_page[1]).max(1.0);

    // Compile with local coordinate origin shifted by (-origin_x, -origin_y)
    let mut compiler = PdfStreamCompiler::new(stream_opts.clone());
    compile_commands_with_offset(&flat, ctx, origin_x, origin_y, &mut compiler);
    let opt = compiler.finish();
    if opt.bytes.is_empty() {
        return None;
    }

    let resources = FormXObjectResources::scan_from_ops(&opt.ops);
    let (kind, transparency_group, label) = match node {
        LayerNode::IsolationGroup { metadata, .. } => (
            FormTemplateKind::TransparencyGroup,
            Some(TransparencyGroupSpec::srgb_isolated()),
            metadata.as_ref().and_then(|m| m.label.clone()),
        ),
        LayerNode::Group {
            isolation,
            metadata,
            ..
        } => {
            let role_kind = metadata
                .as_ref()
                .and_then(|m| m.role)
                .map_or(FormTemplateKind::Generic, FormTemplateKind::from);
            let group = if *isolation {
                Some(TransparencyGroupSpec::srgb_isolated())
            } else {
                None
            };
            (
                if *isolation {
                    FormTemplateKind::TransparencyGroup
                } else {
                    role_kind
                },
                group,
                metadata.as_ref().and_then(|m| m.label.clone()),
            )
        }
        _ => (FormTemplateKind::Generic, None, None),
    };

    Some(FormTemplateCandidate {
        stream_bytes: opt.bytes,
        bbox: [0.0, 0.0, local_w, local_h],
        placement_matrix: Transform2D::translate(origin_x, origin_y),
        resources,
        transparency_group,
        kind,
        label,
    })
}

/// Compile a flat list of [`PaintCommand`]s directly into `compiler` in PDF user-space points
/// (shifted by `(-offset_x, -offset_y)` so local Form XObjects can normalize to origin `(0, 0)`).
pub fn compile_commands_with_offset(
    commands: &[PaintCommand],
    ctx: &mut PaintPdfContext<'_>,
    offset_x: f64,
    offset_y: f64,
    compiler: &mut PdfStreamCompiler,
) {
    let shift_x = |x_px: f64, px_to_pt: f64| x_px * px_to_pt - offset_x;
    let shift_y = |y_px: f64, page_h: f64, px_to_pt: f64| (page_h - y_px * px_to_pt) - offset_y;

    for cmd in commands {
        match cmd {
            PaintCommand::Save => {
                compiler.save();
            }
            PaintCommand::Restore => {
                compiler.restore();
            }
            PaintCommand::ConcatTransform(m) => {
                // Convert pixel-space translation to PDF point scale
                let pdf_m = Transform2D {
                    a: m.a,
                    b: -m.b,
                    c: -m.c,
                    d: m.d,
                    e: m.e * ctx.px_to_pt,
                    f: -m.f * ctx.px_to_pt,
                };
                compiler.concat_matrix(pdf_m);
            }
            PaintCommand::PushClip { shape } => {
                compiler.save();
                let path = shape.to_vector_path();
                emit_vector_path(&path, ctx, offset_x, offset_y, compiler);
                compiler.clip();
            }
            PaintCommand::PopClip => {
                compiler.restore();
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                ..
            } => {
                compiler.save();
                let gs_spec = ExtGStateSpec::with_alpha_and_blend(
                    f64::from(*opacity),
                    PdfBlendMode::from(*blend_mode),
                );
                let gs_name = ctx.ext_gstates.register(gs_spec);
                compiler.set_ext_gstate(gs_name);
            }
            PaintCommand::PopOpacity => {
                compiler.restore();
            }
            PaintCommand::FillRect { rect, brush } => {
                let [rx, ry, rw, rh] = ctx.rect_to_pdf(*rect);
                let lx = rx - offset_x;
                let ly = ry - offset_y;
                emit_brush_fill_rect(brush, [lx, ly, rw, rh], ctx, offset_x, offset_y, compiler);
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                let [rx, ry, rw, rh] = ctx.rect_to_pdf(*rect);
                emit_stroke_setup(stroke, *color, ctx, compiler);
                compiler.rect(rx - offset_x, ry - offset_y, rw, rh).stroke();
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                ..
            } => {
                emit_stroke_setup(stroke, *color, ctx, compiler);
                compiler
                    .move_to(
                        shift_x(*x1, ctx.px_to_pt),
                        shift_y(*y1, ctx.page_height_pt, ctx.px_to_pt),
                    )
                    .line_to(
                        shift_x(*x2, ctx.px_to_pt),
                        shift_y(*y2, ctx.page_height_pt, ctx.px_to_pt),
                    )
                    .stroke();
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let pcx = shift_x(*cx, ctx.px_to_pt);
                let pcy = shift_y(*cy, ctx.page_height_pt, ctx.px_to_pt);
                let prx = rx.abs() * ctx.px_to_pt;
                let pry = ry.abs() * ctx.px_to_pt;
                if let Some(brush) = fill {
                    match brush {
                        PaintBrush::Solid(c) => {
                            emit_fill_color_with_alpha(*c, ctx, compiler);
                            emit_ellipse_path(pcx, pcy, prx, pry, compiler);
                            compiler.fill();
                        }
                        PaintBrush::LinearGradient { .. } | PaintBrush::RadialGradient { .. } => {
                            if let Some(sh_name) =
                                register_shifted_brush(brush, ctx, offset_x, offset_y)
                            {
                                compiler.save();
                                emit_ellipse_path(pcx, pcy, prx, pry, compiler);
                                compiler.clip().paint_shading(sh_name).restore();
                            }
                        }
                        _ => {}
                    }
                }
                if let Some((st, col)) = stroke {
                    emit_stroke_setup(st, *col, ctx, compiler);
                    emit_ellipse_path(pcx, pcy, prx, pry, compiler);
                    compiler.stroke();
                }
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => match brush {
                PaintBrush::Solid(c) => {
                    emit_fill_color_with_alpha(*c, ctx, compiler);
                    emit_vector_path(path, ctx, offset_x, offset_y, compiler);
                    match fill_rule {
                        FillRule::NonZero => {
                            compiler.fill();
                        }
                        FillRule::EvenOdd => {
                            compiler.fill_even_odd();
                        }
                    }
                }
                PaintBrush::LinearGradient { .. } | PaintBrush::RadialGradient { .. } => {
                    if let Some(sh_name) = register_shifted_brush(brush, ctx, offset_x, offset_y) {
                        compiler.save();
                        emit_vector_path(path, ctx, offset_x, offset_y, compiler);
                        match fill_rule {
                            FillRule::NonZero => {
                                compiler.clip();
                            }
                            FillRule::EvenOdd => {
                                compiler.clip_even_odd();
                            }
                        }
                        compiler.paint_shading(sh_name).restore();
                    }
                }
                _ => {}
            },
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                emit_stroke_setup(stroke, *color, ctx, compiler);
                emit_vector_path(path, ctx, offset_x, offset_y, compiler);
                compiler.stroke();
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_size_px,
                color,
                ..
            } => {
                if text.is_empty() {
                    continue;
                }
                let px = shift_x(*x, ctx.px_to_pt);
                let py = shift_y(*y, ctx.page_height_pt, ctx.px_to_pt);
                let fs_pt = (*font_size_px * ctx.px_to_pt).max(1.0);
                emit_fill_color_with_alpha(*color, ctx, compiler);
                compiler
                    .begin_text()
                    .set_font(ctx.default_font_name, fs_pt)
                    .move_text(px, py)
                    .show_text(PdfTextString::literal(text))
                    .end_text();
            }
            PaintCommand::DrawGlyphOutline {
                path, fill, stroke, ..
            } => {
                if let Some(c) = fill {
                    emit_fill_color_with_alpha(*c, ctx, compiler);
                    emit_vector_path(path, ctx, offset_x, offset_y, compiler);
                    compiler.fill();
                }
                if let Some((st, c)) = stroke {
                    emit_stroke_setup(st, *c, ctx, compiler);
                    emit_vector_path(path, ctx, offset_x, offset_y, compiler);
                    compiler.stroke();
                }
            }
            _ => {}
        }
    }
}

fn emit_fill_color_with_alpha(
    color: PaintColor,
    ctx: &mut PaintPdfContext<'_>,
    compiler: &mut PdfStreamCompiler,
) {
    if color.a < 255 {
        let gs = ctx
            .ext_gstates
            .register(ExtGStateSpec::new().fill_alpha(f64::from(color.a) / 255.0));
        compiler.set_ext_gstate(gs);
    }
    compiler.set_fill_color(color);
}

fn emit_stroke_setup(
    stroke: &StrokeStyle,
    color: PaintColor,
    ctx: &mut PaintPdfContext<'_>,
    compiler: &mut PdfStreamCompiler,
) {
    if color.a < 255 {
        let gs = ctx
            .ext_gstates
            .register(ExtGStateSpec::new().stroke_alpha(f64::from(color.a) / 255.0));
        compiler.set_ext_gstate(gs);
    }
    compiler
        .set_stroke_color(color)
        .set_line_width((stroke.width * ctx.px_to_pt).max(0.0))
        .set_line_cap(PdfLineCap::from(stroke.cap))
        .set_line_join(PdfLineJoin::from(stroke.join))
        .set_miter_limit(stroke.miter_limit.max(1.0));
    let scaled_dash: Vec<f64> = stroke
        .dash_array
        .iter()
        .map(|&d| (d * ctx.px_to_pt).max(0.0))
        .collect();
    compiler.set_dash(scaled_dash, stroke.dash_offset * ctx.px_to_pt);
}

fn emit_brush_fill_rect(
    brush: &PaintBrush,
    rect_pdf: [f64; 4],
    ctx: &mut PaintPdfContext<'_>,
    offset_x: f64,
    offset_y: f64,
    compiler: &mut PdfStreamCompiler,
) {
    match brush {
        PaintBrush::Solid(color) => {
            emit_fill_color_with_alpha(*color, ctx, compiler);
            compiler
                .rect(rect_pdf[0], rect_pdf[1], rect_pdf[2], rect_pdf[3])
                .fill();
        }
        PaintBrush::LinearGradient { .. } | PaintBrush::RadialGradient { .. } => {
            if let Some(sh_name) = register_shifted_brush(brush, ctx, offset_x, offset_y) {
                compiler
                    .save()
                    .rect(rect_pdf[0], rect_pdf[1], rect_pdf[2], rect_pdf[3])
                    .clip()
                    .paint_shading(sh_name)
                    .restore();
            }
        }
        PaintBrush::HatchPattern { fg, bg, .. } => {
            if let Some(bg_col) = bg {
                emit_fill_color_with_alpha(*bg_col, ctx, compiler);
                compiler
                    .rect(rect_pdf[0], rect_pdf[1], rect_pdf[2], rect_pdf[3])
                    .fill();
            }
            emit_fill_color_with_alpha(*fg, ctx, compiler);
            compiler
                .rect(rect_pdf[0], rect_pdf[1], rect_pdf[2], rect_pdf[3])
                .stroke();
        }
        _ => {}
    }
}

fn register_shifted_brush(
    brush: &PaintBrush,
    ctx: &mut PaintPdfContext<'_>,
    offset_x: f64,
    offset_y: f64,
) -> Option<String> {
    if offset_x.abs() <= 1e-9 && offset_y.abs() <= 1e-9 {
        return ctx
            .shadings
            .register_paint_brush(brush, ctx.page_height_pt, ctx.px_to_pt);
    }
    // Shift brush coordinates into local Form space so translated copies share the same Shading!
    let px_off_x = offset_x / ctx.px_to_pt.max(1e-9);
    let px_off_y = offset_y / ctx.px_to_pt.max(1e-9);
    match brush {
        PaintBrush::LinearGradient {
            x0,
            y0,
            x1,
            y1,
            stops,
            spread,
        } => {
            let shifted = PaintBrush::LinearGradient {
                x0: x0 - px_off_x,
                y0: y0 + px_off_y,
                x1: x1 - px_off_x,
                y1: y1 + px_off_y,
                stops: stops.clone(),
                spread: *spread,
            };
            ctx.shadings
                .register_paint_brush(&shifted, ctx.page_height_pt, ctx.px_to_pt)
        }
        PaintBrush::RadialGradient {
            cx,
            cy,
            r,
            fx,
            fy,
            stops,
            spread,
        } => {
            let shifted = PaintBrush::RadialGradient {
                cx: cx - px_off_x,
                cy: cy + px_off_y,
                r: *r,
                fx: fx - px_off_x,
                fy: fy + px_off_y,
                stops: stops.clone(),
                spread: *spread,
            };
            ctx.shadings
                .register_paint_brush(&shifted, ctx.page_height_pt, ctx.px_to_pt)
        }
        _ => None,
    }
}

fn emit_vector_path(
    path: &VectorPath,
    ctx: &PaintPdfContext<'_>,
    offset_x: f64,
    offset_y: f64,
    compiler: &mut PdfStreamCompiler,
) {
    let mut cur_x = 0.0;
    let mut cur_y = 0.0;
    let tx = |x: f64| x * ctx.px_to_pt - offset_x;
    let ty = |y: f64| (ctx.page_height_pt - y * ctx.px_to_pt) - offset_y;

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                cur_x = tx(x);
                cur_y = ty(y);
                compiler.move_to(cur_x, cur_y);
            }
            PathVerb::LineTo { x, y } => {
                cur_x = tx(x);
                cur_y = ty(y);
                compiler.line_to(cur_x, cur_y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                // Exact degree elevation from quadratic Bezier to cubic Bezier
                let qx = tx(x1);
                let qy = ty(y1);
                let ex = tx(x);
                let ey = ty(y);
                let c1x = cur_x + (2.0 / 3.0) * (qx - cur_x);
                let c1y = cur_y + (2.0 / 3.0) * (qy - cur_y);
                let c2x = ex + (2.0 / 3.0) * (qx - ex);
                let c2y = ey + (2.0 / 3.0) * (qy - ey);
                compiler.curve_to(c1x, c1y, c2x, c2y, ex, ey);
                cur_x = ex;
                cur_y = ey;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let ex = tx(x);
                let ey = ty(y);
                compiler.curve_to(tx(x1), ty(y1), tx(x2), ty(y2), ex, ey);
                cur_x = ex;
                cur_y = ey;
            }
            PathVerb::Close => {
                compiler.close_path();
            }
        }
    }
}

fn emit_ellipse_path(cx: f64, cy: f64, rx: f64, ry: f64, compiler: &mut PdfStreamCompiler) {
    let kx = rx * ELLIPSE_KAPPA;
    let ky = ry * ELLIPSE_KAPPA;
    compiler
        .move_to(cx + rx, cy)
        .curve_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry)
        .curve_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy)
        .curve_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry)
        .curve_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy)
        .close_path();
}

fn estimate_commands_pdf_bbox(
    commands: &[PaintCommand],
    ctx: &PaintPdfContext<'_>,
) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut include = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    };

    for cmd in commands {
        match cmd {
            PaintCommand::FillRect { rect, .. } | PaintCommand::StrokeRect { rect, .. } => {
                let [x, y, w, h] = ctx.rect_to_pdf(*rect);
                include(x, y);
                include(x + w, y + h);
            }
            PaintCommand::StrokeLine { x1, y1, x2, y2, .. } => {
                include(ctx.to_pdf_x(*x1), ctx.to_pdf_y(*y1));
                include(ctx.to_pdf_x(*x2), ctx.to_pdf_y(*y2));
            }
            PaintCommand::DrawEllipse { cx, cy, rx, ry, .. } => {
                let pcx = ctx.to_pdf_x(*cx);
                let pcy = ctx.to_pdf_y(*cy);
                let prx = rx.abs() * ctx.px_to_pt;
                let pry = ry.abs() * ctx.px_to_pt;
                include(pcx - prx, pcy - pry);
                include(pcx + prx, pcy + pry);
            }
            PaintCommand::FillPath { path, .. }
            | PaintCommand::StrokePath { path, .. }
            | PaintCommand::DrawGlyphOutline { path, .. } => {
                if let Some(bb) = path.bounding_box() {
                    let [x, y, w, h] = ctx.rect_to_pdf(bb);
                    include(x, y);
                    include(x + w, y + h);
                }
            }
            PaintCommand::DrawText {
                x,
                y,
                font_size_px,
                width_px,
                ..
            } => {
                let px = ctx.to_pdf_x(*x);
                let py = ctx.to_pdf_y(*y);
                let w = (width_px.max(*font_size_px)) * ctx.px_to_pt;
                let h = (*font_size_px) * ctx.px_to_pt;
                include(px, py - h * 0.25);
                include(px + w, py + h);
            }
            _ => {}
        }
    }

    if min_x.is_finite() && max_x.is_finite() {
        Some([min_x, min_y, max_x, max_y])
    } else {
        None
    }
}

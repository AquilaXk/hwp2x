//! Streaming SVG 2.0 Pro Backend & Path/Glyph Deduplicator (`renderer::svg_pro`).
//!
//! Architecture across five tightly integrated components:
//! - [`path_encoder`]: Bit-fast quantized compact SVG `d` serializer (`H`/`V`/`S`/`T`
//!   shorthands, shortest relative-vs-absolute selection, `-0.0` canonicalization) and
//!   bounded-memory [`SvgChunkWriter`] streaming emitter.
//! - [`defs_dedup`]: Structural FNV-1a `<defs>` deduplicator across `<linearGradient>`,
//!   `<radialGradient>`, `<pattern>`, `<clipPath>`, `<mask>`, `<filter>`, and base64
//!   `<image>` assets shared across single- and multi-page exports.
//! - [`glyph_symbol_cache`]: Font-outline `<symbol>`/`<use>` caching engine achieving
//!   3x–8x+ SVG size reduction on outline-mode exports.
//! - [`layers_css`]: Frequency-aware CSS class extractor (`.fN`, `.sN`, `.tN`), `@page` /
//!   `@media print` rules, dark-mode CSS custom properties, ARIA landmarks, and interactive
//!   `data-para-id` / `data-table-cell` hooks.
//! - This module: [`SvgProOptions`], [`SvgProStats`], [`SvgProOutput`], and the Paint IR v2
//!   rendering entry points ([`render_scene_to_svg_pro`], [`render_scene_to_svg_pro_stream`],
//!   [`render_document_to_svg_pro`]).

pub mod defs_dedup;
pub mod glyph_symbol_cache;
pub mod layers_css;
pub mod path_encoder;

#[cfg(test)]
mod tests;

pub use defs_dedup::{
    BrushRef, DefKind, DefRef, DefsDeduplicator, DefsStats, FilterDef, FilterPrimitive,
    Fnv1aHasher, ImageAssetDef, LinearGradientDef, MaskDef, MaskPrimitive, MaskType, MaskUnits,
    PatternDef, RadialGradientDef,
};
pub use glyph_symbol_cache::{
    GlyphCacheOptions, GlyphCacheStats, GlyphKey, GlyphSymbolCache, GlyphSymbolEntry,
    GlyphSymbolHandle, GlyphUsePlacement, extract_ttf_glyph_outline,
};
pub use layers_css::{
    CompiledCssRule, CssCompilerOptions, CssStyleRegistry, DarkModePalette, FillPaintKey,
    FillStyleKey, PrintCssConfig, StrokeStyleKey, TextStyleKey, emit_dark_mode_css,
    emit_interactive_css, emit_print_css, plane_aria_descriptor, semantic_role_mapping,
};
pub use path_encoder::{
    CompactPathEncoder, IoWriteChunkSink, MAX_PRECISION, PathEncodeMetrics, PathEncoderOptions,
    StringChunkSink, SvgChunkSink, SvgChunkWriter, SvgStreamError, VecChunkSink,
    encode_verbose_path_d, escape_xml_attr, escape_xml_text, format_compact_number,
    format_compact_transform, sanitize_xml_id, write_compact_number, write_compact_transform,
};

use crate::paint::{
    BackendCapabilities, BlendMode, BorderLineStyle, ControlMarkKind, EmbossMode, FillRule,
    LayerNode, LinkAnnotation, LinkTarget, LoweringOptions, PageLayerTree, PaintColor,
    PaintCommand, PaintDocument, PaintPlane, RenderProfile, ResourceArena, SceneLayerTree,
    StrikeoutStyle, StrokeGeometry, SymMarkKind, TextDecorations, TextOutlineStyle, TextShadowKind,
    Transform2D, UnderlinePosition, UnderlineStyle, VectorPath, lower_scene_tree_for_backend,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Comprehensive options configuring SVG 2.0 Pro output quality, size optimization,
/// accessibility, print CSS, dark-mode theming, and streaming chunk size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SvgProOptions {
    /// Coordinate fractional decimal precision (`0..=6`, default `2`).
    pub precision: u8,
    /// Emit single-line minified XML with short `#RGB` hex colors and minimal whitespace.
    pub minify: bool,
    /// Indentation width in spaces when `minify` is `false` (default `2`).
    pub indent_spaces: u8,
    /// Emit `<?xml version="1.0" encoding="UTF-8"?>` header (default `true`).
    pub xml_declaration: bool,
    /// Deduplicate glyph outlines into `<symbol id="gN">` + `<use href="#gN"/>` (default `true`).
    pub glyph_as_symbols: bool,
    /// Convert `DrawText` runs into cached `<symbol>`/`<use>` glyph outlines when possible.
    pub outline_text_mode: bool,
    /// Emit responsive `viewBox` (`width="100%"` + `preserveAspectRatio`) instead of fixed px sizes.
    pub responsive_viewbox: bool,
    /// Include `@page` and `@media print` stylesheet rules.
    pub include_print_css: bool,
    /// Detailed `@page` / `@media print` rules configuration.
    pub print_css: PrintCssConfig,
    /// Emit WAI-ARIA `role`, `aria-label`, `aria-labelledby`, and `aria-describedby` landmarks.
    pub emit_aria_landmarks: bool,
    /// Emit `:root` and `@media (prefers-color-scheme: dark)` CSS custom properties.
    pub dark_mode_css_vars: bool,
    /// Light/dark CSS custom property palette.
    pub dark_palette: DarkModePalette,
    /// Group repeated fill/stroke/text styles into compact `.fN`/`.sN`/`.tN` CSS classes.
    pub extract_css_classes: bool,
    /// Minimum occurrences required before promoting a style into a CSS class (default `2`).
    pub css_class_min_uses: usize,
    /// Emit interactive hover/selection hooks (`data-para-id`, `data-table-cell`, `data-source-id`).
    pub emit_interactive_attrs: bool,
    /// Optional explicit SVG `<title>` text (defaults to `"Page N"` / `"Document"`).
    pub title: Option<String>,
    /// Optional explicit SVG `<desc>` text for screen readers.
    pub description: Option<String>,
    /// Optional BCP 47 language tag (e.g., `"ko"`, `"en"`) emitted as `xml:lang` / `lang`.
    pub lang: Option<String>,
    /// Emit `DebugBox` commands when scene profile is `RenderProfile::Screen`.
    pub include_debug: bool,
    /// Vertical spacing in px between stacked pages in combined multi-page exports.
    pub page_gap_px: f64,
    /// Target byte size per flushed chunk in streaming emission (default 16 KiB).
    pub stream_chunk_bytes: usize,
    /// Paint IR lowering options applied before SVG emission.
    pub lowering: LoweringOptions,
}

impl Default for SvgProOptions {
    fn default() -> Self {
        Self {
            precision: 2,
            minify: false,
            indent_spaces: 2,
            xml_declaration: true,
            glyph_as_symbols: true,
            outline_text_mode: false,
            responsive_viewbox: false,
            include_print_css: false,
            print_css: PrintCssConfig::default(),
            emit_aria_landmarks: true,
            dark_mode_css_vars: false,
            dark_palette: DarkModePalette::default(),
            extract_css_classes: true,
            css_class_min_uses: 2,
            emit_interactive_attrs: false,
            title: None,
            description: None,
            lang: None,
            include_debug: false,
            page_gap_px: 16.0,
            stream_chunk_bytes: 16 * 1024,
            lowering: LoweringOptions::default(),
        }
    }
}

impl SvgProOptions {
    /// Preset optimized for minimal wire size (minified, compact CSS classes, symbol glyphs).
    pub fn minified() -> Self {
        Self {
            minify: true,
            xml_declaration: false,
            extract_css_classes: true,
            css_class_min_uses: 2,
            glyph_as_symbols: true,
            ..Self::default()
        }
    }

    /// Preset optimized for human inspection and diffs.
    pub fn pretty() -> Self {
        Self {
            minify: false,
            indent_spaces: 2,
            xml_declaration: true,
            ..Self::default()
        }
    }

    /// Preset configured for browser/print fidelity with `@page` and `@media print` CSS.
    pub fn print_ready() -> Self {
        Self {
            include_print_css: true,
            responsive_viewbox: true,
            include_debug: false,
            ..Self::default()
        }
    }

    /// Preset for font-free outline exports using `<symbol>`/`<use>` glyph deduplication.
    pub fn outline_symbols() -> Self {
        Self {
            glyph_as_symbols: true,
            outline_text_mode: true,
            extract_css_classes: true,
            ..Self::default()
        }
    }

    pub fn with_precision(mut self, precision: u8) -> Self {
        self.precision = precision.min(MAX_PRECISION);
        self
    }

    pub fn with_responsive_viewbox(mut self, enabled: bool) -> Self {
        self.responsive_viewbox = enabled;
        self
    }

    pub fn with_dark_mode(mut self, enabled: bool) -> Self {
        self.dark_mode_css_vars = enabled;
        self
    }

    pub fn with_aria_landmarks(mut self, enabled: bool) -> Self {
        self.emit_aria_landmarks = enabled;
        self
    }

    pub fn with_interactive_attrs(mut self, enabled: bool) -> Self {
        self.emit_interactive_attrs = enabled;
        self
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }
}

/// Output metrics reporting raw vs deduplicated byte size, symbol counts, and `<defs>` stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SvgProStats {
    /// Estimated byte size without `<defs>` deduplication, `<symbol>` reuse, or path compaction.
    pub raw_bytes: usize,
    /// Actual emitted UTF-8 byte length of the generated SVG.
    pub deduped_bytes: usize,
    /// Unique `<symbol id="gN">` glyph entries emitted.
    pub symbol_count: usize,
    /// Total `<use href="#gN"/>` glyph instances emitted.
    pub symbol_use_count: usize,
    /// Unique non-symbol `<defs>` definitions (gradients, patterns, clips, masks, filters, images).
    pub defs_count: usize,
    /// Number of `<defs>` deduplication cache hits.
    pub defs_dedup_hits: usize,
    /// Number of extracted `.fN` / `.sN` / `.tN` CSS classes.
    pub css_class_count: usize,
    /// Number of vector path elements encoded.
    pub path_count: usize,
    /// Total graphical SVG leaf elements emitted.
    pub element_count: usize,
    /// Number of document pages rendered into this SVG output.
    pub page_count: usize,
}

impl SvgProStats {
    /// Total bytes saved relative to the undeduplicated baseline.
    pub const fn bytes_saved(&self) -> usize {
        self.raw_bytes.saturating_sub(self.deduped_bytes)
    }

    /// Compression ratio (`raw_bytes / deduped_bytes`), or `1.0` when empty.
    pub fn compression_ratio(&self) -> f64 {
        if self.deduped_bytes == 0 {
            1.0
        } else {
            self.raw_bytes as f64 / self.deduped_bytes as f64
        }
    }

    /// Percentage reduction `0.0..100.0`.
    pub fn savings_percent(&self) -> f64 {
        if self.raw_bytes == 0 {
            0.0
        } else {
            (self.bytes_saved() as f64 / self.raw_bytes as f64) * 100.0
        }
    }
}

/// Complete output of an SVG 2.0 Pro render pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SvgProOutput {
    pub svg: String,
    pub stats: SvgProStats,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Render a single Paint IR v2 [`SceneLayerTree`] to SVG 2.0 Pro using `options`.
pub fn render_scene_to_svg_pro(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    options: &SvgProOptions,
) -> SvgProOutput {
    render_scene_to_svg_pro_with_links(tree, arena, &[], options)
}

/// Render a single Paint IR v2 [`SceneLayerTree`] with explicit hyperlink annotations.
pub fn render_scene_to_svg_pro_with_links(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    links: &[LinkAnnotation],
    options: &SvgProOptions,
) -> SvgProOutput {
    let mut sink = StringChunkSink::with_capacity(4096);
    let mut warnings = Vec::new();
    let stats = render_scene_internal(tree, arena, links, options, &mut sink, &mut warnings)
        .unwrap_or_default();
    SvgProOutput {
        svg: sink.into_string(),
        stats,
        warnings,
    }
}

/// Stream a single Paint IR v2 [`SceneLayerTree`] directly into an [`SvgChunkSink`] in bounded
/// UTF-8 chunks, producing byte-for-byte identical output to [`render_scene_to_svg_pro_with_links`].
pub fn render_scene_to_svg_pro_stream<S: SvgChunkSink + ?Sized>(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    links: &[LinkAnnotation],
    options: &SvgProOptions,
    sink: &mut S,
) -> Result<SvgProStats, SvgStreamError> {
    let mut warnings = Vec::new();
    render_scene_internal(tree, arena, links, options, sink, &mut warnings)
}

/// Render all pages of a multi-page [`PaintDocument`] into a single vertically stacked SVG 2.0
/// sharing one deduplicated `<defs>`, `<symbol>` glyph cache, and `<style>` stylesheet.
pub fn render_document_to_svg_pro(doc: &PaintDocument, options: &SvgProOptions) -> SvgProOutput {
    let mut sink = StringChunkSink::with_capacity(8192);
    let mut warnings = Vec::new();
    let stats =
        render_document_internal(doc, options, &mut sink, &mut warnings).unwrap_or_default();
    SvgProOutput {
        svg: sink.into_string(),
        stats,
        warnings,
    }
}

/// Stream a multi-page [`PaintDocument`] into an [`SvgChunkSink`] with shared `<defs>` across pages.
pub fn render_document_to_svg_pro_stream<S: SvgChunkSink + ?Sized>(
    doc: &PaintDocument,
    options: &SvgProOptions,
    sink: &mut S,
) -> Result<SvgProStats, SvgStreamError> {
    let mut warnings = Vec::new();
    render_document_internal(doc, options, sink, &mut warnings)
}

/// Render each page of a [`PaintDocument`] as an independent standalone SVG 2.0 Pro document.
pub fn render_document_pages_to_svg_pro(
    doc: &PaintDocument,
    options: &SvgProOptions,
) -> Vec<SvgProOutput> {
    doc.pages
        .iter()
        .map(|page| {
            let mut merged_links = page.links.clone();
            if merged_links.is_empty() && !page.tree.links.is_empty() {
                merged_links.extend(page.tree.links.iter().cloned());
            }
            render_scene_to_svg_pro_with_links(&page.tree, &doc.resources, &merged_links, options)
        })
        .collect()
}

/// Lift a legacy Paint IR v1 [`PageLayerTree`] and render it via the SVG 2.0 Pro pipeline.
pub fn render_v1_page_to_svg_pro(v1: &PageLayerTree, options: &SvgProOptions) -> SvgProOutput {
    let scene = SceneLayerTree::from_v1(v1);
    let arena = ResourceArena::new();
    render_scene_to_svg_pro(&scene, &arena, options)
}

// ============================================================================
// Core Rendering Pipeline (`SvgProEngine`)
// ============================================================================

#[derive(Debug, Clone, Copy)]
enum StateFrame {
    Save { transform_groups: usize },
    Clip,
    Opacity,
}

struct SvgProEngine<'a> {
    arena: &'a ResourceArena,
    options: &'a SvgProOptions,
    precision: u8,
    defs: DefsDeduplicator,
    glyphs: GlyphSymbolCache,
    css: CssStyleRegistry,
    path_encoder: CompactPathEncoder,
    collected_links: Vec<LinkAnnotation>,
    warnings: Vec<String>,
    path_count: usize,
    element_count: usize,
    path_bytes_saved: usize,
    css_bytes_saved: usize,
}

impl<'a> SvgProEngine<'a> {
    fn new(arena: &'a ResourceArena, options: &'a SvgProOptions) -> Self {
        let precision = options.precision.min(MAX_PRECISION);
        let css_opts = CssCompilerOptions {
            extract_classes: options.extract_css_classes,
            min_uses: options.css_class_min_uses.max(1),
            minify: options.minify,
            precision,
            include_print_css: options.include_print_css,
            print_config: options.print_css.clone(),
            dark_mode_vars: options.dark_mode_css_vars,
            dark_palette: options.dark_palette.clone(),
            emit_interactive_css: options.emit_interactive_attrs,
        };
        let glyph_opts = GlyphCacheOptions {
            precision,
            minify: options.minify,
            dedup_identical_geometry: true,
            include_overflow_visible: true,
            emit_symbol_viewbox: false,
        };
        let path_opts = PathEncoderOptions {
            precision,
            use_relative_heuristic: true,
            emit_shorthand_hv: true,
            emit_smooth_curves: true,
            omit_redundant_spaces: options.minify,
            collapse_zero_length_segments: true,
        };
        Self {
            arena,
            options,
            precision,
            defs: DefsDeduplicator::new(precision, options.minify),
            glyphs: GlyphSymbolCache::new(glyph_opts),
            css: CssStyleRegistry::new(css_opts),
            path_encoder: CompactPathEncoder::new(path_opts),
            collected_links: Vec::new(),
            warnings: Vec::new(),
            path_count: 0,
            element_count: 0,
            path_bytes_saved: 0,
            css_bytes_saved: 0,
        }
    }

    fn indent_str(&self, depth: usize) -> String {
        if self.options.minify || depth == 0 {
            String::new()
        } else {
            " ".repeat(depth * usize::from(self.options.indent_spaces))
        }
    }

    fn newline(&self) -> &'static str {
        if self.options.minify { "" } else { "\n" }
    }

    /// Pass 1: Pre-scan a lowered [`SceneLayerTree`] to count fill/stroke/text style
    /// frequencies and pre-intern gradients/patterns so `.fN`/`.sN`/`.tN` classes resolve
    /// identically during Pass 2.
    fn prescan_tree(&mut self, tree: &SceneLayerTree) {
        if !self.options.extract_css_classes {
            return;
        }
        let profile = tree.profile;
        for plane in PaintPlane::ALL {
            if let Some(layer) = tree.plane(plane) {
                self.prescan_nodes(&layer.nodes, profile);
            }
        }
    }

    fn prescan_nodes(&mut self, nodes: &[LayerNode], profile: RenderProfile) {
        for node in nodes {
            if profile == RenderProfile::Print && node.is_editor_only() {
                continue;
            }
            match node {
                LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
                    self.prescan_nodes(children, profile);
                }
                LayerNode::Transform { child, .. }
                | LayerNode::Clip { child, .. }
                | LayerNode::Opacity { child, .. } => {
                    self.prescan_nodes(std::slice::from_ref(child.as_ref()), profile);
                }
                LayerNode::Leaf { commands } => {
                    for cmd in commands {
                        self.prescan_command(cmd, profile);
                    }
                }
            }
        }
    }

    fn prescan_command(&mut self, cmd: &PaintCommand, profile: RenderProfile) {
        match cmd {
            PaintCommand::FillRect { rect, brush } => {
                let bref = self.defs.intern_brush(brush, self.arena, Some(*rect));
                self.css
                    .record_fill(FillStyleKey::from_brush(&bref, FillRule::NonZero));
            }
            PaintCommand::StrokeRect { stroke, color, .. }
            | PaintCommand::StrokePath { stroke, color, .. } => {
                self.css.record_stroke(StrokeStyleKey::from_stroke(
                    stroke,
                    *color,
                    self.precision,
                    true,
                ));
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style,
            } => {
                if *border_style != BorderLineStyle::None && *border_style != BorderLineStyle::Solid
                {
                    let plan =
                        border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                    for pass in &plan.strokes {
                        self.css.record_stroke(StrokeStyleKey::from_stroke(
                            &pass.style,
                            pass.color,
                            self.precision,
                            true,
                        ));
                    }
                } else if *border_style != BorderLineStyle::None {
                    self.css.record_stroke(StrokeStyleKey::from_stroke(
                        stroke,
                        *color,
                        self.precision,
                        true,
                    ));
                }
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let bounds = RectPx {
                    x: cx - rx,
                    y: cy - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                };
                if let Some(brush) = fill {
                    let bref = self.defs.intern_brush(brush, self.arena, Some(bounds));
                    self.css
                        .record_fill(FillStyleKey::from_brush(&bref, FillRule::NonZero));
                }
                if let Some((st, col)) = stroke {
                    self.css.record_stroke(StrokeStyleKey::from_stroke(
                        st,
                        *col,
                        self.precision,
                        fill.is_none(),
                    ));
                }
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                let bref = self
                    .defs
                    .intern_brush(brush, self.arena, path.bounding_box());
                self.css
                    .record_fill(FillStyleKey::from_brush(&bref, *fill_rule));
            }
            PaintCommand::DrawText {
                font_family,
                font_size_px,
                bold,
                italic,
                color,
                spacing_percent,
                editor_only,
                ..
            } => {
                if profile == RenderProfile::Print && *editor_only {
                    return;
                }
                if !self.options.outline_text_mode {
                    let letter_spacing = *font_size_px * (f64::from(*spacing_percent) / 100.0);
                    self.css.record_text(TextStyleKey::new(
                        font_family,
                        *font_size_px,
                        *bold,
                        *italic,
                        *color,
                        letter_spacing,
                        self.precision,
                    ));
                } else {
                    self.css.record_fill(FillStyleKey::solid(*color));
                }
            }
            PaintCommand::DrawGlyphOutline { fill, stroke, .. } => {
                if let Some(c) = fill {
                    self.css.record_fill(FillStyleKey::solid(*c));
                }
                if let Some((st, col)) = stroke {
                    self.css.record_stroke(StrokeStyleKey::from_stroke(
                        st,
                        *col,
                        self.precision,
                        fill.is_none(),
                    ));
                }
            }
            _ => {}
        }
    }

    /// Pass 2: Emit all 4 canonical planes of a single lowered page into `body`.
    fn emit_page_body(
        &mut self,
        tree: &SceneLayerTree,
        extra_links: &[LinkAnnotation],
        body: &mut String,
        base_depth: usize,
    ) {
        let profile = tree.profile;
        let nl = self.newline();

        for plane in PaintPlane::ALL {
            let has_nodes = tree.plane(plane).is_some_and(|l| !l.nodes.is_empty());
            if !has_nodes && self.options.minify {
                continue;
            }
            let pad = self.indent_str(base_depth);
            body.push_str(&pad);
            body.push_str("<g");
            layers_css::write_plane_group_attrs(body, plane, self.options.emit_aria_landmarks);
            body.push('>');
            body.push_str(nl);
            if let Some(layer) = tree.plane(plane) {
                self.emit_nodes_sorted(&layer.nodes, profile, body, base_depth + 1);
            }
            body.push_str(&pad);
            body.push_str("</g>");
            body.push_str(nl);
        }

        // Gather & deduplicate safe hyperlinks from parameter, scene tree, and Annotation commands.
        let mut all_links: Vec<LinkAnnotation> = Vec::new();
        let drained = std::mem::take(&mut self.collected_links);
        for link in extra_links
            .iter()
            .chain(tree.links.iter())
            .chain(drained.iter())
        {
            if (!self.options.lowering.strip_unsafe_links || link.is_safe_target())
                && !all_links.contains(link)
            {
                all_links.push(link.clone());
            }
        }
        if !all_links.is_empty() {
            let pad = self.indent_str(base_depth);
            body.push_str(&pad);
            body.push_str("<g data-plane=\"annotations\"");
            if self.options.emit_aria_landmarks {
                body.push_str(" role=\"navigation\" aria-label=\"Document links\"");
            }
            body.push('>');
            body.push_str(nl);
            for link in &all_links {
                self.emit_link_annotation(link, body, base_depth + 1);
            }
            body.push_str(&pad);
            body.push_str("</g>");
            body.push_str(nl);
        }
    }

    fn emit_nodes_sorted(
        &mut self,
        nodes: &[LayerNode],
        profile: RenderProfile,
        out: &mut String,
        depth: usize,
    ) {
        let needs_sort = nodes.windows(2).any(|w| w[0].z_order() > w[1].z_order());
        if !needs_sort {
            for node in nodes {
                self.emit_node(node, profile, out, depth);
            }
        } else {
            let mut indexed: Vec<(usize, &LayerNode)> = nodes.iter().enumerate().collect();
            indexed.sort_by_key(|(idx, n)| (n.z_order(), *idx));
            for (_, node) in indexed {
                self.emit_node(node, profile, out, depth);
            }
        }
    }

    fn emit_node(
        &mut self,
        node: &LayerNode,
        profile: RenderProfile,
        out: &mut String,
        depth: usize,
    ) {
        if profile == RenderProfile::Print && node.is_editor_only() {
            return;
        }
        let nl = self.newline();
        match node {
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
                children,
            } => {
                let has_tx = transform.is_some_and(|m| !m.is_identity());
                let has_op = (*opacity - 1.0).abs() > 1e-4;
                let has_blend = *blend_mode != BlendMode::Normal;
                let has_clip = clip.is_some();
                let has_meta = metadata.is_some();
                let needs_wrapper =
                    has_tx || has_op || has_blend || *isolation || has_clip || has_meta;

                if !needs_wrapper {
                    self.emit_nodes_sorted(children, profile, out, depth);
                    return;
                }
                let pad = self.indent_str(depth);
                out.push_str(&pad);
                out.push_str("<g");
                if let Some(m) = transform
                    && !m.is_identity()
                {
                    out.push_str(" transform=\"");
                    write_compact_transform(out, m, self.precision);
                    out.push('"');
                }
                if let Some(shape) = clip {
                    let cref = self.defs.intern_clip_path(shape);
                    out.push_str(" clip-path=\"url(#");
                    out.push_str(&cref.id);
                    out.push_str(")\"");
                }
                if has_op {
                    out.push_str(" opacity=\"");
                    write_compact_number(out, f64::from(opacity.clamp(0.0, 1.0)), 3);
                    out.push('"');
                }
                if has_blend || *isolation {
                    out.push_str(" style=\"");
                    if has_blend {
                        out.push_str("mix-blend-mode:");
                        out.push_str(blend_mode.css_name());
                        if *isolation {
                            out.push(';');
                        }
                    }
                    if *isolation {
                        out.push_str("isolation:isolate");
                    }
                    out.push('"');
                }
                if let Some(meta) = metadata {
                    layers_css::write_group_metadata_attrs(
                        out,
                        meta,
                        self.options.emit_aria_landmarks,
                        self.options.emit_interactive_attrs,
                    );
                }
                out.push('>');
                out.push_str(nl);
                self.emit_nodes_sorted(children, profile, out, depth + 1);
                out.push_str(&pad);
                out.push_str("</g>");
                out.push_str(nl);
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
                children,
            } => {
                let pad = self.indent_str(depth);
                out.push_str(&pad);
                out.push_str("<g");
                if (*opacity - 1.0).abs() > 1e-4 {
                    out.push_str(" opacity=\"");
                    write_compact_number(out, f64::from(opacity.clamp(0.0, 1.0)), 3);
                    out.push('"');
                }
                out.push_str(" style=\"isolation:isolate");
                if *blend_mode != BlendMode::Normal {
                    out.push_str(";mix-blend-mode:");
                    out.push_str(blend_mode.css_name());
                }
                out.push('"');
                if let Some(meta) = metadata {
                    layers_css::write_group_metadata_attrs(
                        out,
                        meta,
                        self.options.emit_aria_landmarks,
                        self.options.emit_interactive_attrs,
                    );
                }
                out.push('>');
                out.push_str(nl);
                self.emit_nodes_sorted(children, profile, out, depth + 1);
                out.push_str(&pad);
                out.push_str("</g>");
                out.push_str(nl);
            }
            LayerNode::Transform { matrix, child } => {
                if matrix.is_identity() {
                    self.emit_node(child, profile, out, depth);
                } else {
                    let pad = self.indent_str(depth);
                    out.push_str(&pad);
                    out.push_str("<g transform=\"");
                    write_compact_transform(out, matrix, self.precision);
                    out.push_str("\">");
                    out.push_str(nl);
                    self.emit_node(child, profile, out, depth + 1);
                    out.push_str(&pad);
                    out.push_str("</g>");
                    out.push_str(nl);
                }
            }
            LayerNode::Clip { shape, child } => {
                let cref = self.defs.intern_clip_path(shape);
                let pad = self.indent_str(depth);
                out.push_str(&pad);
                out.push_str("<g clip-path=\"url(#");
                out.push_str(&cref.id);
                out.push_str(")\">");
                out.push_str(nl);
                self.emit_node(child, profile, out, depth + 1);
                out.push_str(&pad);
                out.push_str("</g>");
                out.push_str(nl);
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                let has_op = (*opacity - 1.0).abs() > 1e-4;
                let has_blend = *blend_mode != BlendMode::Normal;
                if !has_op && !has_blend {
                    self.emit_node(child, profile, out, depth);
                    return;
                }
                let pad = self.indent_str(depth);
                out.push_str(&pad);
                out.push_str("<g");
                if has_op {
                    out.push_str(" opacity=\"");
                    write_compact_number(out, f64::from(opacity.clamp(0.0, 1.0)), 3);
                    out.push('"');
                }
                if has_blend {
                    out.push_str(" style=\"mix-blend-mode:");
                    out.push_str(blend_mode.css_name());
                    out.push('"');
                }
                out.push('>');
                out.push_str(nl);
                self.emit_node(child, profile, out, depth + 1);
                out.push_str(&pad);
                out.push_str("</g>");
                out.push_str(nl);
            }
            LayerNode::Leaf { commands } => {
                let mut stack: Vec<StateFrame> = Vec::new();
                let mut loose_groups = 0usize;
                for cmd in commands {
                    let cur_depth = depth + stack.len() + loose_groups;
                    self.emit_command(cmd, profile, out, cur_depth, &mut stack, &mut loose_groups);
                }
                // Guarantee balanced XML tags even if an input leaf omitted Restore/PopClip/PopOpacity.
                while let Some(frame) = stack.pop() {
                    match frame {
                        StateFrame::Save { transform_groups } => {
                            for _ in 0..transform_groups {
                                out.push_str("</g>");
                                out.push_str(nl);
                            }
                        }
                        StateFrame::Clip | StateFrame::Opacity => {
                            out.push_str("</g>");
                            out.push_str(nl);
                        }
                    }
                }
                while loose_groups > 0 {
                    loose_groups -= 1;
                    out.push_str("</g>");
                    out.push_str(nl);
                }
            }
        }
    }

    fn emit_command(
        &mut self,
        cmd: &PaintCommand,
        profile: RenderProfile,
        out: &mut String,
        depth: usize,
        stack: &mut Vec<StateFrame>,
        loose_groups: &mut usize,
    ) {
        let p = self.precision;
        let nl = self.newline();
        let pad = self.indent_str(depth);

        match cmd {
            PaintCommand::Save => {
                stack.push(StateFrame::Save {
                    transform_groups: 0,
                });
            }
            PaintCommand::Restore => {
                while let Some(frame) = stack.pop() {
                    match frame {
                        StateFrame::Save { transform_groups } => {
                            for _ in 0..transform_groups {
                                out.push_str(&pad);
                                out.push_str("</g>");
                                out.push_str(nl);
                            }
                            break;
                        }
                        StateFrame::Clip | StateFrame::Opacity => {
                            out.push_str(&pad);
                            out.push_str("</g>");
                            out.push_str(nl);
                        }
                    }
                }
            }
            PaintCommand::ConcatTransform(m) => {
                if m.is_identity() {
                    return;
                }
                out.push_str(&pad);
                out.push_str("<g transform=\"");
                write_compact_transform(out, m, p);
                out.push_str("\">");
                out.push_str(nl);
                if let Some(StateFrame::Save { transform_groups }) = stack
                    .iter_mut()
                    .rev()
                    .find(|f| matches!(f, StateFrame::Save { .. }))
                {
                    *transform_groups += 1;
                } else {
                    *loose_groups += 1;
                }
            }
            PaintCommand::PushClip { shape } => {
                let cref = self.defs.intern_clip_path(shape);
                out.push_str(&pad);
                out.push_str("<g clip-path=\"url(#");
                out.push_str(&cref.id);
                out.push_str(")\">");
                out.push_str(nl);
                stack.push(StateFrame::Clip);
            }
            PaintCommand::PopClip => {
                if let Some(pos) = stack.iter().rposition(|f| matches!(f, StateFrame::Clip)) {
                    stack.remove(pos);
                    out.push_str(&pad);
                    out.push_str("</g>");
                    out.push_str(nl);
                }
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                isolated,
            } => {
                out.push_str(&pad);
                out.push_str("<g");
                if (*opacity - 1.0).abs() > 1e-4 {
                    out.push_str(" opacity=\"");
                    write_compact_number(out, f64::from(opacity.clamp(0.0, 1.0)), 3);
                    out.push('"');
                }
                if *blend_mode != BlendMode::Normal || *isolated {
                    out.push_str(" style=\"");
                    if *blend_mode != BlendMode::Normal {
                        out.push_str("mix-blend-mode:");
                        out.push_str(blend_mode.css_name());
                        if *isolated {
                            out.push(';');
                        }
                    }
                    if *isolated {
                        out.push_str("isolation:isolate");
                    }
                    out.push('"');
                }
                out.push('>');
                out.push_str(nl);
                stack.push(StateFrame::Opacity);
            }
            PaintCommand::PopOpacity => {
                if let Some(pos) = stack.iter().rposition(|f| matches!(f, StateFrame::Opacity)) {
                    stack.remove(pos);
                    out.push_str(&pad);
                    out.push_str("</g>");
                    out.push_str(nl);
                }
            }
            PaintCommand::FillRect { rect, brush } => {
                let bref = self.defs.intern_brush(brush, self.arena, Some(*rect));
                if bref == BrushRef::None {
                    return;
                }
                let fkey = FillStyleKey::from_brush(&bref, FillRule::NonZero);
                if self.css.fill_class(&fkey).is_some() {
                    self.css_bytes_saved += 12;
                }
                out.push_str(&pad);
                out.push_str("<rect");
                write_rect_attrs(out, *rect, p);
                self.css.write_fill_presentation(&fkey, out);
                out.push_str("/>");
                out.push_str(nl);
                self.element_count += 1;
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                if stroke.width <= 0.0 || color.a == 0 {
                    return;
                }
                let skey = StrokeStyleKey::from_stroke(stroke, *color, p, true);
                if self.css.stroke_class(&skey).is_some() {
                    self.css_bytes_saved += 26;
                }
                out.push_str(&pad);
                out.push_str("<rect");
                write_rect_attrs(out, *rect, p);
                self.css.write_stroke_presentation(&skey, out);
                out.push_str("/>");
                out.push_str(nl);
                self.element_count += 1;
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style,
            } => {
                if *border_style == BorderLineStyle::None || stroke.width <= 0.0 || color.a == 0 {
                    return;
                }
                if *border_style != BorderLineStyle::Solid {
                    let plan =
                        border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                    for pass in &plan.strokes {
                        let skey = StrokeStyleKey::from_stroke(&pass.style, pass.color, p, true);
                        match &pass.geometry {
                            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                                self.emit_line_elem(*x1, *y1, *x2, *y2, &skey, out, &pad);
                            }
                            StrokeGeometry::Path(vp) => {
                                self.emit_stroked_path_elem(vp, &skey, out, &pad);
                            }
                        }
                    }
                } else {
                    let skey = StrokeStyleKey::from_stroke(stroke, *color, p, true);
                    self.emit_line_elem(*x1, *y1, *x2, *y2, &skey, out, &pad);
                }
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let bounds = RectPx {
                    x: cx - rx,
                    y: cy - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                };
                let fkey = fill.as_ref().map(|b| {
                    let bref = self.defs.intern_brush(b, self.arena, Some(bounds));
                    FillStyleKey::from_brush(&bref, FillRule::NonZero)
                });
                let skey = stroke
                    .as_ref()
                    .map(|(st, col)| StrokeStyleKey::from_stroke(st, *col, p, fkey.is_none()));
                out.push_str(&pad);
                out.push_str("<ellipse cx=\"");
                write_compact_number(out, *cx, p);
                out.push_str("\" cy=\"");
                write_compact_number(out, *cy, p);
                out.push_str("\" rx=\"");
                write_compact_number(out, rx.max(0.0), p);
                out.push_str("\" ry=\"");
                write_compact_number(out, ry.max(0.0), p);
                out.push('"');
                self.css
                    .write_fill_and_stroke_presentation(fkey.as_ref(), skey.as_ref(), out);
                out.push_str("/>");
                out.push_str(nl);
                self.element_count += 1;
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                if path.is_empty() {
                    return;
                }
                let bref = self
                    .defs
                    .intern_brush(brush, self.arena, path.bounding_box());
                if bref == BrushRef::None {
                    return;
                }
                let fkey = FillStyleKey::from_brush(&bref, *fill_rule);
                if self.css.fill_class(&fkey).is_some() {
                    self.css_bytes_saved += 12;
                }
                let mut d = String::with_capacity(path.len() * 12);
                let m = self.path_encoder.encode_vector_path_into(path, &mut d);
                self.path_bytes_saved += m.verbose_bytes.saturating_sub(m.compact_bytes);
                self.path_count += 1;
                self.element_count += 1;

                out.push_str(&pad);
                out.push_str("<path d=\"");
                out.push_str(&d);
                out.push('"');
                self.css.write_fill_presentation(&fkey, out);
                out.push_str("/>");
                out.push_str(nl);
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                if path.is_empty() || stroke.width <= 0.0 || color.a == 0 {
                    return;
                }
                let skey = StrokeStyleKey::from_stroke(stroke, *color, p, true);
                if self.css.stroke_class(&skey).is_some() {
                    self.css_bytes_saved += 26;
                }
                self.emit_stroked_path_elem(path, &skey, out, &pad);
            }
            PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            } => {
                let Some(res) = self.arena.get_image(*resource_id) else {
                    self.warnings.push(format!(
                        "Missing ImageResourceId({}) in ResourceArena",
                        resource_id.0
                    ));
                    return;
                };
                let intrinsic_w = res.width_px.map_or(rect.width.max(1.0), f64::from);
                let intrinsic_h = res.height_px.map_or(rect.height.max(1.0), f64::from);
                let Some(def_ref) = self.defs.intern_arena_image(
                    *resource_id,
                    self.arena,
                    intrinsic_w,
                    intrinsic_h,
                ) else {
                    return;
                };
                let filter_ref = self.defs.intern_image_effect_filter(effect);
                self.emit_image_use(
                    &def_ref.id,
                    *rect,
                    intrinsic_w,
                    intrinsic_h,
                    *source_crop,
                    *opacity,
                    filter_ref.as_ref().map(|f| f.id.as_str()),
                    out,
                    &pad,
                );
            }
            PaintCommand::DrawInlineImage {
                rect,
                mime,
                data_base64,
                opacity,
            } => {
                let def_ref = self.defs.intern_image_base64(
                    mime,
                    data_base64,
                    rect.width.max(1.0),
                    rect.height.max(1.0),
                );
                self.emit_image_use(
                    &def_ref.id,
                    *rect,
                    rect.width.max(1.0),
                    rect.height.max(1.0),
                    None,
                    *opacity,
                    None,
                    out,
                    &pad,
                );
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_resource_id,
                font_size_px,
                bold,
                italic,
                color,
                width_px,
                ratio_percent,
                spacing_percent,
                decorations,
                source_id,
                editor_only,
            } => {
                if profile == RenderProfile::Print && *editor_only {
                    return;
                }
                self.emit_draw_text(
                    TextCommandArgs {
                        x: *x,
                        y: *y,
                        text,
                        font_family,
                        font_resource_id: *font_resource_id,
                        font_size_px: *font_size_px,
                        bold: *bold,
                        italic: *italic,
                        color: *color,
                        width_px: *width_px,
                        ratio_percent: *ratio_percent,
                        spacing_percent: *spacing_percent,
                        decorations,
                        source_id: *source_id,
                    },
                    out,
                    &pad,
                );
            }
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => {
                if path.is_empty() {
                    return;
                }
                let fkey = fill.map(FillStyleKey::solid);
                let skey = stroke
                    .as_ref()
                    .map(|(st, col)| StrokeStyleKey::from_stroke(st, *col, p, fkey.is_none()));

                if self.options.glyph_as_symbols
                    && let Some((handle, ox, oy)) = self.glyphs.intern_positioned_outline(0, path)
                {
                    let mut placement = GlyphUsePlacement::at(handle.symbol_id, ox + *x, oy + *y);
                    // Apply fill/stroke via CSS classes or inline attributes cleanly.
                    let mut cls_parts = Vec::new();
                    if let Some(fk) = &fkey {
                        if let Some(fc) = self.css.fill_class(fk) {
                            cls_parts.push(fc.to_string());
                        } else if let Some(c) = fill {
                            let mut hx = String::with_capacity(7);
                            path_encoder::write_compact_hex_rgb(
                                &mut hx,
                                c.r,
                                c.g,
                                c.b,
                                self.options.minify,
                            );
                            placement.fill_attr = Some(hx);
                            if c.a < 255 {
                                placement.fill_opacity = Some(f64::from(c.a) / 255.0);
                            }
                        }
                    } else {
                        placement.fill_attr = Some("none".to_string());
                    }
                    if let Some(sk) = &skey {
                        if let Some(sc) = self.css.stroke_class(sk) {
                            cls_parts.push(sc.to_string());
                        } else if let Some((st, col)) = stroke {
                            let mut hx = String::with_capacity(7);
                            path_encoder::write_compact_hex_rgb(
                                &mut hx,
                                col.r,
                                col.g,
                                col.b,
                                self.options.minify,
                            );
                            placement.stroke_attr = Some(hx);
                            placement.stroke_width = Some(st.width);
                        }
                    }
                    if !cls_parts.is_empty() {
                        placement.css_class = Some(cls_parts.join(" "));
                    }
                    out.push_str(&pad);
                    self.glyphs.write_use_element(&placement, out);
                    out.push_str(nl);
                    self.element_count += 1;
                    return;
                }

                let mut d = String::with_capacity(path.len() * 12);
                let shifted = path_encoder::translate_path(path, *x, *y);
                let m = self.path_encoder.encode_vector_path_into(&shifted, &mut d);
                self.path_bytes_saved += m.verbose_bytes.saturating_sub(m.compact_bytes);
                self.path_count += 1;
                self.element_count += 1;

                out.push_str(&pad);
                out.push_str("<path d=\"");
                out.push_str(&d);
                out.push('"');
                self.css
                    .write_fill_and_stroke_presentation(fkey.as_ref(), skey.as_ref(), out);
                out.push_str("/>");
                out.push_str(nl);
            }
            PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            } => {
                if *style == BorderLineStyle::None || color.a == 0 {
                    return;
                }
                let w = (*font_size_px * 0.06).clamp(0.5, 2.0);
                let plan = style.resolve_stroke_plan(*x1, *baseline_y, *x2, *baseline_y, w, *color);
                for pass in &plan.strokes {
                    let skey = StrokeStyleKey::from_stroke(&pass.style, pass.color, p, true);
                    match &pass.geometry {
                        StrokeGeometry::Line { x1, y1, x2, y2 } => {
                            self.emit_line_elem(*x1, *y1, *x2, *y2, &skey, out, &pad);
                        }
                        StrokeGeometry::Path(vp) => {
                            self.emit_stroked_path_elem(vp, &skey, out, &pad);
                        }
                    }
                }
            }
            PaintCommand::TextControlMark { rect, kind, color } => {
                if profile == RenderProfile::Print {
                    return;
                }
                let glyph = match kind {
                    ControlMarkKind::ParaEnd => "↵",
                    ControlMarkKind::LineBreak => "↓",
                    ControlMarkKind::Space => "·",
                    ControlMarkKind::Tab => "→",
                    ControlMarkKind::Field => "□",
                };
                out.push_str(&pad);
                out.push_str("<text x=\"");
                write_compact_number(out, rect.x, p);
                out.push_str("\" y=\"");
                write_compact_number(out, rect.y + rect.height * 0.8, p);
                out.push_str("\" font-size=\"");
                write_compact_number(out, rect.height.max(8.0), p);
                out.push_str("\" fill=\"");
                path_encoder::write_compact_hex_rgb(
                    out,
                    color.r,
                    color.g,
                    color.b,
                    self.options.minify,
                );
                out.push_str("\" data-editor-only=\"true\">");
                path_encoder::write_xml_text(out, glyph);
                out.push_str("</text>");
                out.push_str(nl);
                self.element_count += 1;
            }
            PaintCommand::Annotation(link) => {
                self.collected_links.push(link.clone());
            }
            PaintCommand::DebugBox {
                rect,
                label,
                is_table,
            } => {
                if !self.options.include_debug || profile == RenderProfile::Print {
                    return;
                }
                let stroke_hex = if *is_table { "#DC2626" } else { "#2563EB" };
                out.push_str(&pad);
                out.push_str("<g data-editor-only=\"true\" data-debug=\"");
                path_encoder::write_xml_attr(out, label);
                out.push_str("\"><rect");
                write_rect_attrs(out, *rect, p);
                out.push_str(" fill=\"none\" stroke=\"");
                out.push_str(stroke_hex);
                out.push_str("\" stroke-width=\"0.6\" stroke-dasharray=\"2,2\"/></g>");
                out.push_str(nl);
                self.element_count += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_line_elem(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        skey: &StrokeStyleKey,
        out: &mut String,
        pad: &str,
    ) {
        let p = self.precision;
        let nl = self.newline();
        if self.css.stroke_class(skey).is_some() {
            self.css_bytes_saved += 22;
        }
        out.push_str(pad);
        out.push_str("<line x1=\"");
        write_compact_number(out, x1, p);
        out.push_str("\" y1=\"");
        write_compact_number(out, y1, p);
        out.push_str("\" x2=\"");
        write_compact_number(out, x2, p);
        out.push_str("\" y2=\"");
        write_compact_number(out, y2, p);
        out.push('"');
        self.css.write_stroke_presentation(skey, out);
        out.push_str("/>");
        out.push_str(nl);
        self.element_count += 1;
    }

    fn emit_stroked_path_elem(
        &mut self,
        path: &VectorPath,
        skey: &StrokeStyleKey,
        out: &mut String,
        pad: &str,
    ) {
        let nl = self.newline();
        let mut d = String::with_capacity(path.len() * 12);
        let m = self.path_encoder.encode_vector_path_into(path, &mut d);
        self.path_bytes_saved += m.verbose_bytes.saturating_sub(m.compact_bytes);
        self.path_count += 1;
        self.element_count += 1;

        out.push_str(pad);
        out.push_str("<path d=\"");
        out.push_str(&d);
        out.push('"');
        self.css.write_stroke_presentation(skey, out);
        out.push_str("/>");
        out.push_str(nl);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_image_use(
        &mut self,
        image_def_id: &str,
        rect: RectPx,
        intrinsic_w: f64,
        intrinsic_h: f64,
        source_crop: Option<RectPx>,
        opacity: f32,
        filter_id: Option<&str>,
        out: &mut String,
        pad: &str,
    ) {
        let p = self.precision;
        let nl = self.newline();
        let needs_clip = source_crop.is_some();
        if needs_clip {
            let cref = self
                .defs
                .intern_clip_path(&crate::paint::ClipShape::Rect(rect));
            out.push_str(pad);
            out.push_str("<g clip-path=\"url(#");
            out.push_str(&cref.id);
            out.push_str(")\">");
            out.push_str(nl);
        }

        let (tx, ty, sx, sy) = if let Some(crop) = source_crop
            && crop.width > 1e-6
            && crop.height > 1e-6
        {
            let scale_x = rect.width / crop.width;
            let scale_y = rect.height / crop.height;
            (
                rect.x - crop.x * scale_x,
                rect.y - crop.y * scale_y,
                scale_x,
                scale_y,
            )
        } else {
            let iw = intrinsic_w.max(1e-6);
            let ih = intrinsic_h.max(1e-6);
            (rect.x, rect.y, rect.width / iw, rect.height / ih)
        };

        out.push_str(pad);
        out.push_str("<use href=\"#");
        out.push_str(image_def_id);
        out.push('"');
        let unit_scale = (sx - 1.0).abs() < 1e-4 && (sy - 1.0).abs() < 1e-4;
        if unit_scale {
            if tx.abs() >= 1e-9 {
                out.push_str(" x=\"");
                write_compact_number(out, tx, p);
                out.push('"');
            }
            if ty.abs() >= 1e-9 {
                out.push_str(" y=\"");
                write_compact_number(out, ty, p);
                out.push('"');
            }
        } else {
            let m = Transform2D::translate(tx, ty).compose(&Transform2D::scale(sx, sy));
            out.push_str(" transform=\"");
            write_compact_transform(out, &m, p);
            out.push('"');
        }
        if (opacity - 1.0).abs() > 1e-4 {
            out.push_str(" opacity=\"");
            write_compact_number(out, f64::from(opacity.clamp(0.0, 1.0)), 3);
            out.push('"');
        }
        if let Some(fid) = filter_id {
            out.push_str(" filter=\"url(#");
            out.push_str(fid);
            out.push_str(")\"");
        }
        out.push_str("/>");
        out.push_str(nl);
        if needs_clip {
            out.push_str(pad);
            out.push_str("</g>");
            out.push_str(nl);
        }
        self.element_count += 1;
    }

    fn emit_draw_text(&mut self, args: TextCommandArgs<'_>, out: &mut String, pad: &str) {
        let p = self.precision;
        let nl = self.newline();
        let dec = args.decorations;

        // 1. Optional background highlight shading behind text run.
        if let Some(shade) = dec.shade_color
            && shade.a > 0
            && args.width_px > 0.0
        {
            let box_rect = RectPx {
                x: args.x,
                y: args.y - args.font_size_px * 0.85,
                width: args.width_px,
                height: args.font_size_px * 1.15,
            };
            out.push_str(pad);
            out.push_str("<rect");
            write_rect_attrs(out, box_rect, p);
            out.push_str(" fill=\"");
            path_encoder::write_compact_hex_rgb(
                out,
                shade.r,
                shade.g,
                shade.b,
                self.options.minify,
            );
            out.push('"');
            if shade.a < 255 {
                out.push_str(" fill-opacity=\"");
                write_compact_number(out, f64::from(shade.a) / 255.0, 3);
                out.push('"');
            }
            out.push_str("/>");
            out.push_str(nl);
            self.element_count += 1;
        }

        // 2. Outline-symbol mode when `outline_text_mode` is enabled and embedded font bytes exist.
        if self.options.outline_text_mode
            && self.options.glyph_as_symbols
            && let Some(fid) = args.font_resource_id
            && let Some(font_res) = self.arena.get_font(fid)
            && let Some(placements) = self.glyphs.outline_text_with_ttf_bytes(
                &font_res.data,
                args.text,
                args.x,
                args.y,
                args.font_size_px,
                args.ratio_percent,
                args.spacing_percent,
            )
            && !placements.is_empty()
        {
            let fkey = FillStyleKey::solid(args.color);
            out.push_str(pad);
            out.push_str("<g");
            self.css.write_fill_presentation(&fkey, out);
            if let Some(rot) = dec.rotated
                && rot.angle_deg.abs() > 1e-6
            {
                out.push_str(" transform=\"rotate(");
                write_compact_number(out, rot.angle_deg, p);
                out.push(' ');
                write_compact_number(out, rot.pivot_x, p);
                out.push(' ');
                write_compact_number(out, rot.pivot_y, p);
                out.push_str(")\"");
            }
            layers_css::write_text_source_attr(
                out,
                args.source_id,
                self.options.emit_interactive_attrs,
            );
            out.push('>');
            out.push_str(nl);
            for pl in &placements {
                out.push_str(pad);
                self.glyphs.write_use_element(pl, out);
                out.push_str(nl);
                self.element_count += 1;
            }
            out.push_str(pad);
            out.push_str("</g>");
            out.push_str(nl);
            self.emit_text_decorations(&args, out, pad);
            return;
        }

        // 3. Vector `<text>` emission with CSS `.tN` class deduplication.
        let letter_spacing = args.font_size_px * (f64::from(args.spacing_percent) / 100.0);
        let tkey = TextStyleKey::new(
            args.font_family,
            args.font_size_px,
            args.bold,
            args.italic,
            args.color,
            letter_spacing,
            p,
        );
        if self.css.text_class(&tkey).is_some() {
            self.css_bytes_saved += 44;
        }

        // Optional shadow pass.
        if let Some(shadow) = dec.shadow
            && shadow.kind != TextShadowKind::None
        {
            let sh_key = TextStyleKey::new(
                args.font_family,
                args.font_size_px,
                args.bold,
                args.italic,
                shadow.color,
                letter_spacing,
                p,
            );
            self.emit_single_text_elem(
                args.x + shadow.offset_x_px,
                args.y + shadow.offset_y_px,
                args.text,
                &sh_key,
                args.ratio_percent,
                dec.rotated,
                None,
                None,
                None,
                out,
                pad,
            );
        }

        // Optional emboss / engrave bevel pass.
        if dec.emboss != EmbossMode::None {
            let (dx, dy, bevel_col) = match dec.emboss {
                EmbossMode::Emboss => (-0.8, -0.8, args.color.lighten(0.65)),
                EmbossMode::Engrave => (0.8, 0.8, args.color.darken(0.5)),
                EmbossMode::None => (0.0, 0.0, args.color),
            };
            let bev_key = TextStyleKey::new(
                args.font_family,
                args.font_size_px,
                args.bold,
                args.italic,
                bevel_col,
                letter_spacing,
                p,
            );
            self.emit_single_text_elem(
                args.x + dx,
                args.y + dy,
                args.text,
                &bev_key,
                args.ratio_percent,
                dec.rotated,
                None,
                None,
                None,
                out,
                pad,
            );
        }

        let outline_stroke = if dec.outline != TextOutlineStyle::None {
            Some((dec.outline, dec.outline_color.unwrap_or(args.color)))
        } else {
            None
        };

        self.emit_single_text_elem(
            args.x,
            args.y,
            args.text,
            &tkey,
            args.ratio_percent,
            dec.rotated,
            outline_stroke,
            args.source_id,
            None,
            out,
            pad,
        );

        self.emit_text_decorations(&args, out, pad);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_single_text_elem(
        &mut self,
        x: f64,
        y: f64,
        text: &str,
        tkey: &TextStyleKey,
        ratio_percent: u16,
        rotated: Option<crate::paint::RotatedText>,
        outline: Option<(TextOutlineStyle, PaintColor)>,
        source_id: Option<crate::paint::TextSourceId>,
        aria_label: Option<&str>,
        out: &mut String,
        pad: &str,
    ) {
        let p = self.precision;
        let nl = self.newline();
        out.push_str(pad);
        out.push_str("<text x=\"");
        write_compact_number(out, x, p);
        out.push_str("\" y=\"");
        write_compact_number(out, y, p);
        out.push('"');
        self.css.write_text_presentation(tkey, out);

        let has_ratio = ratio_percent != 100 && ratio_percent > 0;
        let has_rot = rotated.is_some_and(|r| r.angle_deg.abs() > 1e-6);
        if has_ratio || has_rot {
            out.push_str(" transform=\"");
            if let Some(rot) = rotated
                && rot.angle_deg.abs() > 1e-6
            {
                out.push_str("rotate(");
                write_compact_number(out, rot.angle_deg, p);
                out.push(' ');
                write_compact_number(out, rot.pivot_x, p);
                out.push(' ');
                write_compact_number(out, rot.pivot_y, p);
                out.push(')');
                if has_ratio {
                    out.push(' ');
                }
            }
            if has_ratio {
                let scale_x = f64::from(ratio_percent) / 100.0;
                let tx = x * (1.0 - scale_x);
                out.push_str("translate(");
                write_compact_number(out, tx, p);
                out.push_str(" 0) scale(");
                write_compact_number(out, scale_x, 3);
                out.push_str(" 1)");
            }
            out.push('"');
        }

        if let Some((style, col)) = outline {
            let sw = match style {
                TextOutlineStyle::ThickSolid => 1.5,
                _ => 0.7,
            };
            out.push_str(" stroke=\"");
            path_encoder::write_compact_hex_rgb(out, col.r, col.g, col.b, self.options.minify);
            out.push_str("\" stroke-width=\"");
            write_compact_number(out, sw, p);
            out.push_str("\" paint-order=\"stroke\"");
        }

        layers_css::write_text_source_attr(out, source_id, self.options.emit_interactive_attrs);
        if let Some(lbl) = aria_label
            && self.options.emit_aria_landmarks
        {
            out.push_str(" aria-label=\"");
            path_encoder::write_xml_attr(out, lbl);
            out.push('"');
        }

        out.push_str(" xml:space=\"preserve\">");
        path_encoder::write_xml_text(out, text);
        out.push_str("</text>");
        out.push_str(nl);
        self.element_count += 1;
    }

    fn emit_text_decorations(&mut self, args: &TextCommandArgs<'_>, out: &mut String, pad: &str) {
        let dec = args.decorations;
        let x1 = args.x;
        let x2 = args.x + args.width_px.max(0.0);
        let stroke_w = (args.font_size_px * 0.065).clamp(0.6, 2.5);

        if let Some(ul) = dec.underline
            && ul.style != UnderlineStyle::None
            && x2 > x1
        {
            let ly = match ul.position {
                UnderlinePosition::Bottom => args.y + args.font_size_px * 0.14,
                UnderlinePosition::Top => args.y - args.font_size_px * 0.92,
                UnderlinePosition::Center => args.y - args.font_size_px * 0.34,
            };
            let col = ul.color.unwrap_or(args.color);
            self.emit_underline_style(x1, x2, ly, stroke_w, ul.style, col, out, pad);
        }

        if let Some(ol) = dec.overline
            && ol.style != UnderlineStyle::None
            && x2 > x1
        {
            let ly = args.y - args.font_size_px * 0.92;
            let col = ol.color.unwrap_or(args.color);
            self.emit_underline_style(x1, x2, ly, stroke_w, ol.style, col, out, pad);
        }

        if let Some(so) = dec.strikeout
            && so.style != StrikeoutStyle::None
            && x2 > x1
        {
            let ly = args.y - args.font_size_px * 0.32;
            let col = so.color.unwrap_or(args.color);
            let bstyle = match so.style {
                StrikeoutStyle::None => BorderLineStyle::None,
                StrikeoutStyle::Single => BorderLineStyle::Solid,
                StrikeoutStyle::Double => BorderLineStyle::DoubleSlim,
                StrikeoutStyle::Dashed => BorderLineStyle::Dash,
                StrikeoutStyle::Dotted => BorderLineStyle::Dot,
            };
            let plan = bstyle.resolve_stroke_plan(x1, ly, x2, ly, stroke_w, col);
            for pass in &plan.strokes {
                let skey =
                    StrokeStyleKey::from_stroke(&pass.style, pass.color, self.precision, true);
                if let StrokeGeometry::Line { x1, y1, x2, y2 } = pass.geometry {
                    self.emit_line_elem(x1, y1, x2, y2, &skey, out, pad);
                }
            }
        }

        for mark in &dec.sym_marks {
            if mark.kind == SymMarkKind::None {
                continue;
            }
            let col = mark.color.unwrap_or(args.color);
            let r = (mark.size_px * 0.25).clamp(0.8, 4.0);
            let nl = self.newline();
            out.push_str(pad);
            match mark.kind {
                SymMarkKind::RingAbove | SymMarkKind::SesameOpen => {
                    out.push_str("<circle cx=\"");
                    write_compact_number(out, mark.x, self.precision);
                    out.push_str("\" cy=\"");
                    write_compact_number(out, mark.y, self.precision);
                    out.push_str("\" r=\"");
                    write_compact_number(out, r, self.precision);
                    out.push_str("\" fill=\"none\" stroke=\"");
                    path_encoder::write_compact_hex_rgb(
                        out,
                        col.r,
                        col.g,
                        col.b,
                        self.options.minify,
                    );
                    out.push_str("\" stroke-width=\"0.6\"/>");
                }
                _ => {
                    out.push_str("<circle cx=\"");
                    write_compact_number(out, mark.x, self.precision);
                    out.push_str("\" cy=\"");
                    write_compact_number(out, mark.y, self.precision);
                    out.push_str("\" r=\"");
                    write_compact_number(out, r, self.precision);
                    out.push_str("\" fill=\"");
                    path_encoder::write_compact_hex_rgb(
                        out,
                        col.r,
                        col.g,
                        col.b,
                        self.options.minify,
                    );
                    out.push_str("\"/>");
                }
            }
            out.push_str(nl);
            self.element_count += 1;
        }

        if let Some(ruby) = &dec.ruby
            && !ruby.sub_text.is_empty()
        {
            let rkey = TextStyleKey::new(
                args.font_family,
                ruby.sub_font_size_px.max(4.0),
                args.bold,
                args.italic,
                args.color,
                0.0,
                self.precision,
            );
            self.emit_single_text_elem(
                ruby.sub_x,
                ruby.sub_y,
                &ruby.sub_text,
                &rkey,
                100,
                None,
                None,
                None,
                Some("Ruby annotation"),
                out,
                pad,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_underline_style(
        &mut self,
        x1: f64,
        x2: f64,
        y: f64,
        base_w: f64,
        style: UnderlineStyle,
        color: PaintColor,
        out: &mut String,
        pad: &str,
    ) {
        let (bstyle, w) = match style {
            UnderlineStyle::None => return,
            UnderlineStyle::Single => (BorderLineStyle::Solid, base_w),
            UnderlineStyle::Thick => (BorderLineStyle::Solid, base_w * 2.0),
            UnderlineStyle::Double => (BorderLineStyle::DoubleSlim, base_w * 2.2),
            UnderlineStyle::Dotted => (BorderLineStyle::Dot, base_w),
            UnderlineStyle::Dashed => (BorderLineStyle::Dash, base_w),
            UnderlineStyle::DashDot => (BorderLineStyle::DashDot, base_w),
            UnderlineStyle::DashDotDot => (BorderLineStyle::DashDotDot, base_w),
            UnderlineStyle::Wave => (BorderLineStyle::Wave, base_w * 1.1),
            UnderlineStyle::DoubleWave => (BorderLineStyle::DoubleWave, base_w * 1.1),
        };
        let plan = bstyle.resolve_stroke_plan(x1, y, x2, y, w, color);
        for pass in &plan.strokes {
            let skey = StrokeStyleKey::from_stroke(&pass.style, pass.color, self.precision, true);
            match &pass.geometry {
                StrokeGeometry::Line { x1, y1, x2, y2 } => {
                    self.emit_line_elem(*x1, *y1, *x2, *y2, &skey, out, pad);
                }
                StrokeGeometry::Path(vp) => {
                    self.emit_stroked_path_elem(vp, &skey, out, pad);
                }
            }
        }
    }

    fn emit_link_annotation(&mut self, link: &LinkAnnotation, out: &mut String, depth: usize) {
        let pad = self.indent_str(depth);
        let nl = self.newline();
        let href = match &link.target {
            LinkTarget::Uri(u) => u.clone(),
            LinkTarget::InternalDest { page, .. } => format!("#page-{}", page + 1),
        };
        out.push_str(&pad);
        out.push_str("<a href=\"");
        path_encoder::write_xml_attr(out, &href);
        out.push('"');
        if let Some(title) = &link.title {
            out.push_str(" aria-label=\"");
            path_encoder::write_xml_attr(out, title);
            out.push('"');
        }
        out.push_str("><rect");
        write_rect_attrs(out, link.rect, self.precision);
        out.push_str(" fill=\"none\" pointer-events=\"all\"/></a>");
        out.push_str(nl);
        self.element_count += 1;
    }

    /// Pass 3: Stream the complete assembled SVG 2.0 Pro document through [`SvgChunkWriter`].
    #[allow(clippy::too_many_arguments)]
    fn stream_document<S: SvgChunkSink + ?Sized>(
        &self,
        width_px: f64,
        height_px: f64,
        title_text: &str,
        body: &str,
        page_count: usize,
        sink: &mut S,
    ) -> Result<SvgProStats, SvgStreamError> {
        let mut writer = SvgChunkWriter::new(sink, self.options.stream_chunk_bytes, self.precision);
        let nl = self.newline();
        let ind1 = self.indent_str(1);
        let ind2_spaces = usize::from(self.options.indent_spaces) * 2;
        let ind1_spaces = usize::from(self.options.indent_spaces);

        if self.options.xml_declaration {
            writer.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>")?;
            writer.push_str(nl)?;
        }

        // Root `<svg>` opening tag.
        writer.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\"")?;
        if self.options.responsive_viewbox {
            writer.push_str(" width=\"100%\" preserveAspectRatio=\"xMidYMid meet\"")?;
        } else {
            writer.push_str(" width=\"")?;
            writer.push_num(width_px)?;
            writer.push_str("\" height=\"")?;
            writer.push_num(height_px)?;
            writer.push_char('"')?;
        }
        writer.push_str(" viewBox=\"0 0 ")?;
        writer.push_num(width_px)?;
        writer.push_char(' ')?;
        writer.push_num(height_px)?;
        writer.push_char('"')?;

        if let Some(lang) = &self.options.lang
            && !lang.is_empty()
        {
            writer.push_str(" lang=\"")?;
            writer.push_escaped_attr(lang)?;
            writer.push_char('"')?;
        }

        let has_desc = self
            .options
            .description
            .as_deref()
            .is_some_and(|d| !d.is_empty());
        if self.options.emit_aria_landmarks {
            writer.push_str(" role=\"document\" aria-labelledby=\"svg-title\"")?;
            if has_desc {
                writer.push_str(" aria-describedby=\"svg-desc\"")?;
            }
        }
        writer.push_char('>')?;
        writer.push_str(nl)?;

        // Accessible `<title>` and optional `<desc>`.
        let mut td_buf = String::with_capacity(96);
        layers_css::write_accessible_title_desc(
            &mut td_buf,
            "svg-title",
            title_text,
            has_desc.then_some("svg-desc"),
            self.options.description.as_deref(),
            self.options.minify,
            ind1_spaces,
        );
        writer.push_str(&td_buf)?;

        // Compiled `<style>` block (CSS classes + print CSS + dark-mode vars + interactive CSS).
        self.css.stream_style_element(&mut writer, ind1_spaces)?;

        // Deduplicated `<defs>` (gradients, patterns, clips, masks, filters, images, glyph `<symbol>`s).
        if !self.defs.is_empty() || !self.glyphs.is_empty() {
            writer.push_str(&ind1)?;
            writer.push_str("<defs>")?;
            writer.push_str(nl)?;
            self.defs.stream_inner_defs(&mut writer, ind2_spaces)?;
            self.glyphs.stream_symbols(&mut writer, ind2_spaces)?;
            writer.push_str(&ind1)?;
            writer.push_str("</defs>")?;
            writer.push_str(nl)?;
        }

        // Body layers.
        writer.push_str(body)?;

        // Closing `</svg>`.
        writer.push_str("</svg>")?;
        if !self.options.minify {
            writer.push_char('\n')?;
        }

        let deduped_bytes = writer.finish()?;
        let defs_stats = self.defs.stats();
        let glyph_stats = self.glyphs.stats();
        let saved_total = defs_stats.bytes_saved()
            + glyph_stats.bytes_saved()
            + self.path_bytes_saved
            + self.css_bytes_saved;

        Ok(SvgProStats {
            raw_bytes: deduped_bytes.saturating_add(saved_total),
            deduped_bytes,
            symbol_count: glyph_stats.unique_symbols,
            symbol_use_count: glyph_stats.total_uses,
            defs_count: defs_stats.total_defs(),
            defs_dedup_hits: defs_stats.dedup_hits,
            css_class_count: self.css.class_count(),
            path_count: self.path_count,
            element_count: self.element_count,
            page_count,
        })
    }
}

struct TextCommandArgs<'a> {
    x: f64,
    y: f64,
    text: &'a str,
    font_family: &'a str,
    font_resource_id: Option<crate::paint::FontResourceId>,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    color: PaintColor,
    width_px: f64,
    ratio_percent: u16,
    spacing_percent: i16,
    decorations: &'a TextDecorations,
    source_id: Option<crate::paint::TextSourceId>,
}

fn write_rect_attrs(out: &mut String, rect: RectPx, precision: u8) {
    if rect.x.abs() >= 1e-9 {
        out.push_str(" x=\"");
        write_compact_number(out, rect.x, precision);
        out.push('"');
    }
    if rect.y.abs() >= 1e-9 {
        out.push_str(" y=\"");
        write_compact_number(out, rect.y, precision);
        out.push('"');
    }
    out.push_str(" width=\"");
    write_compact_number(out, rect.width.max(0.0), precision);
    out.push_str("\" height=\"");
    write_compact_number(out, rect.height.max(0.0), precision);
    out.push('"');
}

fn render_scene_internal<S: SvgChunkSink + ?Sized>(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    links: &[LinkAnnotation],
    options: &SvgProOptions,
    sink: &mut S,
    warnings: &mut Vec<String>,
) -> Result<SvgProStats, SvgStreamError> {
    let caps = BackendCapabilities::svg();
    let (lowered, _) = lower_scene_tree_for_backend(tree, &caps, &options.lowering);

    let mut engine = SvgProEngine::new(arena, options);
    engine.prescan_tree(&lowered);
    engine.css.finalize();
    engine.defs.reset_stats_after_prescan();

    let mut body = String::with_capacity(2048);
    engine.emit_page_body(&lowered, links, &mut body, 1);

    let default_title = format!("Page {}", lowered.page_index + 1);
    let title = options.title.as_deref().unwrap_or(&default_title);
    let stats = engine.stream_document(
        lowered.width_px.max(0.0),
        lowered.height_px.max(0.0),
        title,
        &body,
        1,
        sink,
    )?;
    warnings.extend(engine.warnings);
    Ok(stats)
}

fn render_document_internal<S: SvgChunkSink + ?Sized>(
    doc: &PaintDocument,
    options: &SvgProOptions,
    sink: &mut S,
    warnings: &mut Vec<String>,
) -> Result<SvgProStats, SvgStreamError> {
    let caps = BackendCapabilities::svg();
    let lowered_pages: Vec<(SceneLayerTree, Vec<LinkAnnotation>)> = doc
        .pages
        .iter()
        .map(|page| {
            let (ltree, _) = lower_scene_tree_for_backend(&page.tree, &caps, &options.lowering);
            let mut merged_links = page.links.clone();
            if merged_links.is_empty() && !ltree.links.is_empty() {
                merged_links.extend(ltree.links.iter().cloned());
            }
            (ltree, merged_links)
        })
        .collect();

    let mut engine = SvgProEngine::new(&doc.resources, options);
    for (ltree, _) in &lowered_pages {
        engine.prescan_tree(ltree);
    }
    engine.css.finalize();
    engine.defs.reset_stats_after_prescan();

    let gap = options.page_gap_px.max(0.0);
    let mut total_width: f64 = 0.0;
    let mut cursor_y: f64 = 0.0;
    let mut body = String::with_capacity(lowered_pages.len().max(1) * 2048);
    let nl = engine.newline();
    let ind1 = engine.indent_str(1);

    for (idx, (ltree, links)) in lowered_pages.iter().enumerate() {
        let w = ltree.width_px.max(0.0);
        let h = ltree.height_px.max(0.0);
        total_width = total_width.max(w);

        body.push_str(&ind1);
        body.push_str("<g id=\"page-");
        let _ = write!(body, "{}", idx + 1);
        body.push_str("\" class=\"svg-page\"");
        if options.emit_aria_landmarks {
            body.push_str(" role=\"region\" aria-label=\"Page ");
            let _ = write!(body, "{}", idx + 1);
            body.push('"');
        }
        if cursor_y.abs() >= 1e-9 {
            body.push_str(" transform=\"translate(0 ");
            write_compact_number(&mut body, cursor_y, engine.precision);
            body.push_str(")\"");
        }
        body.push('>');
        body.push_str(nl);

        engine.emit_page_body(ltree, links, &mut body, 2);

        body.push_str(&ind1);
        body.push_str("</g>");
        body.push_str(nl);

        cursor_y += h;
        if idx + 1 < lowered_pages.len() {
            cursor_y += gap;
        }
    }

    let default_title = format!("Document ({} pages)", lowered_pages.len());
    let title = options.title.as_deref().unwrap_or(&default_title);
    let stats = engine.stream_document(
        total_width,
        cursor_y,
        title,
        &body,
        lowered_pages.len(),
        sink,
    )?;
    warnings.extend(engine.warnings);
    Ok(stats)
}

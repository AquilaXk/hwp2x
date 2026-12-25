//! Accessible ARIA SVG 1.1 / 2.0 Exporter (`src/renderer/html_export/pro/svg_a11y.rs`).
//!
//! Renders Paint IR v2 [`SceneLayerTree`] / [`PaintPage`] / [`Document`] into WCAG-friendly
//! accessible SVG featuring:
//! - Root `role="document"`, `<title>`, `<desc>`, `aria-labelledby`, and `aria-describedby`
//! - Semantic groups: `<g role="heading" aria-level="N">`, `<g role="table">` (`row`/`cell`),
//!   `<g role="figure">`, `<g role="banner">`, `<g role="contentinfo">`, `<g role="doc-footnote">`
//! - Logical reading-order text groups ordered by [`TextSourceTable`] logical coordinates
//!   (or top-to-bottom / left-to-right visual flow fallback)
//! - High-contrast keyboard focus outlines (`:focus-visible`, `prefers-contrast: more`,
//!   `forced-colors: active`)
//! - Strict XSS escaping and safe URI protocol filtering

use crate::model::{Document, HeadingKind, InlineControl};
use crate::paint::{
    GroupMetadata, LayerNode, LinkAnnotation, LinkTarget, LogicalPos, PaintCommand, PaintDocument,
    PaintOp, PaintPage, PaintPlane, RenderProfile, ResourceArena, SceneLayerTree, SemanticRole,
    TextSourceTable, VisualGlyphBox, build_page_layer_tree,
};
use crate::renderer::fast_fmt::write_f2;
use crate::renderer::pagination::paginate_document;
use crate::renderer::svg::{SvgRenderOptions, render_scene_tree_to_svg_with_options};
use crate::serializer::hwpx::xml_esc;
use crate::units::RectPx;
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Target SVG specification profile for accessible SVG export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SvgA11yVersion {
    /// SVG 1.1 (`version="1.1"` attribute on root `<svg>`).
    Svg11,
    /// SVG 2.0 (omits deprecated `version` attribute; annotates `data-svg-version="2.0"`).
    #[default]
    Svg20,
}

/// Configuration options for [`render_accessible_svg`].
#[derive(Debug, Clone, PartialEq)]
pub struct AccessibleSvgOptions {
    pub title: Option<String>,
    pub description: Option<String>,
    pub lang: String,
    pub svg_version: SvgA11yVersion,
    pub include_xml_prolog: bool,
    pub include_focus_styles: bool,
    pub include_reading_order_layer: bool,
    pub text_as_paths: bool,
    pub embed_fonts: bool,
    /// Font-size thresholds (px) for inferring heading levels 1, 2, and 3 when explicit
    /// semantic heading metadata is not attached to the scene graph.
    pub heading_font_size_thresholds: [f64; 3],
}

impl Default for AccessibleSvgOptions {
    fn default() -> Self {
        Self {
            title: None,
            description: None,
            lang: "ko".to_string(),
            svg_version: SvgA11yVersion::Svg20,
            include_xml_prolog: true,
            include_focus_styles: true,
            include_reading_order_layer: true,
            text_as_paths: false,
            embed_fonts: true,
            heading_font_size_thresholds: [22.0, 18.0, 14.5],
        }
    }
}

/// Semantic kind for optional caller-supplied structural hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgSemanticKind {
    Heading {
        level: u8,
    },
    Table {
        rows: Vec<Vec<String>>,
    },
    Figure {
        alt: String,
        caption: Option<String>,
    },
    Equation {
        script: String,
    },
    Paragraph,
}

/// Optional structural hint enriching an accessible SVG page (for example from a [`Document`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SvgSemanticHint {
    pub kind: SvgSemanticKind,
    pub label: String,
    pub bbox: Option<RectPx>,
    pub reading_order: usize,
}

#[derive(Debug, Clone)]
struct ExtractedTextItem {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    font_size_px: f64,
    text: String,
}

#[derive(Debug, Clone)]
struct ExtractedTable {
    label: String,
    bbox: RectPx,
    rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ExtractedFigure {
    label: String,
    description: String,
    bbox: RectPx,
    is_math: bool,
}

#[derive(Debug, Clone)]
struct ExtractedHeading {
    level: u8,
    text: String,
    bbox: RectPx,
    font_size_px: f64,
}

#[derive(Debug, Clone)]
struct ExtractedLandmark {
    role: &'static str,
    label: String,
    bbox: RectPx,
    text: String,
}

#[derive(Debug, Clone)]
struct ReadingOrderGroup {
    order: usize,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    font_size_px: f64,
    is_rtl: bool,
    text: String,
}

#[derive(Default)]
struct SceneA11yAnalysis {
    headings: Vec<ExtractedHeading>,
    tables: Vec<ExtractedTable>,
    figures: Vec<ExtractedFigure>,
    landmarks: Vec<ExtractedLandmark>,
    text_items: Vec<ExtractedTextItem>,
}

/// Render a Paint IR v2 [`SceneLayerTree`] into an accessible ARIA SVG 1.1/2.0 document.
pub fn render_accessible_svg(
    tree: &SceneLayerTree,
    resources: &ResourceArena,
    text_sources: Option<&TextSourceTable>,
    options: &AccessibleSvgOptions,
) -> String {
    render_accessible_svg_with_hints(tree, resources, text_sources, &[], &[], options)
}

/// Render a [`PaintPage`] with its shared [`ResourceArena`] and optional [`TextSourceTable`]
/// into an accessible ARIA SVG 1.1/2.0 document.
pub fn render_paint_page_accessible_svg(
    page: &PaintPage,
    resources: &ResourceArena,
    text_sources: Option<&TextSourceTable>,
    options: &AccessibleSvgOptions,
) -> String {
    render_accessible_svg_with_hints(
        &page.tree,
        resources,
        text_sources,
        &page.links,
        &[],
        options,
    )
}

/// Render every page in a [`PaintDocument`] to accessible ARIA SVGs.
pub fn render_paint_document_accessible_svgs(
    doc: &PaintDocument,
    options: &AccessibleSvgOptions,
) -> Vec<String> {
    doc.pages
        .iter()
        .map(|page| {
            let mut page_opts = options.clone();
            if page_opts.title.is_none() {
                page_opts.title = Some(format!("Page {}", page.page_index + 1));
            }
            render_paint_page_accessible_svg(
                page,
                &doc.resources,
                Some(&doc.text_sources),
                &page_opts,
            )
        })
        .collect()
}

/// Paginate a [`Document`] and render each page as an accessible ARIA SVG 1.1/2.0,
/// preserving document-level outline headings, tables, figures, and reading order.
pub fn render_document_accessible_svgs(
    doc: &Document,
    options: &AccessibleSvgOptions,
) -> Vec<String> {
    let pages = paginate_document(doc);
    let doc_hints = collect_document_semantic_hints(doc);
    let resources = ResourceArena::new();

    pages
        .iter()
        .enumerate()
        .map(|(idx, lp)| {
            let v1 = build_page_layer_tree(lp, 1);
            let mut text_table = TextSourceTable::new();
            let mut char_off = 0usize;
            for layer in &v1.layers {
                for op in &layer.ops {
                    if let PaintOp::TextRun {
                        x,
                        y,
                        text,
                        font_size_px,
                        width_px,
                        ..
                    } = op
                        && !text.is_empty()
                    {
                        let h = (*font_size_px * 1.15).max(8.0);
                        let top_y = (*y - *font_size_px * 0.85).max(0.0);
                        text_table.insert_run(
                            LogicalPos::new(0, idx, char_off),
                            lp.page_index,
                            *x,
                            top_y,
                            width_px.max(1.0),
                            h,
                            *y,
                            text.clone(),
                        );
                        char_off += text.chars().count();
                    }
                }
            }
            let scene = SceneLayerTree::from_v1(&v1);
            let mut page_opts = options.clone();
            if page_opts.title.is_none() {
                let base = if !doc.summary.title.is_empty() {
                    doc.summary.title.as_str()
                } else {
                    "Document"
                };
                page_opts.title = Some(format!("{base} - Page {}", lp.page_index + 1));
            }
            // Attach document-level hints on the first page (or when single-page) so every
            // structural table/figure/heading is discoverable in the exported SVG.
            let page_hints: &[SvgSemanticHint] = if idx == 0 { &doc_hints } else { &[] };
            render_accessible_svg_with_hints(
                &scene,
                &resources,
                Some(&text_table),
                &[],
                page_hints,
                &page_opts,
            )
        })
        .collect()
}

/// Full-featured accessible ARIA SVG renderer accepting explicit [`LinkAnnotation`]s and
/// [`SvgSemanticHint`]s in addition to the [`SceneLayerTree`].
pub fn render_accessible_svg_with_hints(
    tree: &SceneLayerTree,
    resources: &ResourceArena,
    text_sources: Option<&TextSourceTable>,
    extra_links: &[LinkAnnotation],
    hints: &[SvgSemanticHint],
    options: &AccessibleSvgOptions,
) -> String {
    let w = tree.width_px.max(1.0);
    let h = tree.height_px.max(1.0);
    let page_num = tree.page_index + 1;

    // 1. Render pixel-accurate base visual artwork via the canonical SVG renderer.
    let svg_opts = SvgRenderOptions {
        text_as_paths: options.text_as_paths,
        embed_fonts: options.embed_fonts,
        include_debug: false,
        ..SvgRenderOptions::default()
    };
    let raw_visual_svg = render_scene_tree_to_svg_with_options(tree, resources, &[], &svg_opts);
    let visual_inner = extract_svg_inner(&raw_visual_svg);

    // 2. Analyze scene graph semantics and merge optional caller hints.
    let mut analysis = analyze_scene_tree(tree, options);
    merge_semantic_hints(&mut analysis, hints, w, h);

    // 3. Build logical reading-order text groups.
    let reading_groups = if options.include_reading_order_layer {
        build_reading_order_groups(tree.page_index, text_sources, &analysis.text_items)
    } else {
        Vec::new()
    };

    // 4. Deduplicate & sanitize link annotations.
    let mut safe_links: Vec<&LinkAnnotation> = Vec::new();
    for link in tree.links.iter().chain(extra_links.iter()) {
        if link.is_safe_target() && !safe_links.contains(&link) {
            safe_links.push(link);
        }
    }

    // 5. Determine accessible title & description.
    let title_id = format!("svg-title-p{page_num}");
    let desc_id = format!("svg-desc-p{page_num}");
    let default_title = format!("Document Page {page_num}");
    let title_text = options
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&default_title);

    let auto_desc = format!(
        "Accessible vector page {page_num} ({:.0}x{:.0}px): {} heading(s), {} table(s), {} figure(s), {} reading-order text group(s).",
        w,
        h,
        analysis.headings.len(),
        analysis.tables.len(),
        analysis.figures.len(),
        reading_groups.len()
    );
    let desc_text = options
        .description
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&auto_desc);

    let mut out = String::with_capacity(raw_visual_svg.len() + 2048);

    if options.include_xml_prolog {
        out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    }

    out.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\"");
    match options.svg_version {
        SvgA11yVersion::Svg11 => out.push_str(" version=\"1.1\""),
        SvgA11yVersion::Svg20 => out.push_str(" data-svg-version=\"2.0\""),
    }
    let escaped_lang = xml_esc(&options.lang);
    let _ = write!(
        out,
        " xml:lang=\"{escaped_lang}\" lang=\"{escaped_lang}\" width=\""
    );
    write_f2(&mut out, w);
    out.push_str("\" height=\"");
    write_f2(&mut out, h);
    out.push_str("\" viewBox=\"0 0 ");
    write_f2(&mut out, w);
    out.push(' ');
    write_f2(&mut out, h);
    let _ = writeln!(
        out,
        "\" role=\"document\" aria-labelledby=\"{title_id}\" aria-describedby=\"{desc_id}\" tabindex=\"0\">"
    );

    let _ = writeln!(
        out,
        "  <title id=\"{title_id}\">{}</title>",
        xml_esc(title_text)
    );
    let _ = writeln!(
        out,
        "  <desc id=\"{desc_id}\">{}</desc>",
        xml_esc(desc_text)
    );

    if options.include_focus_styles {
        out.push_str("  <style>\n");
        out.push_str(SVG_A11Y_FOCUS_CSS);
        out.push_str("  </style>\n");
    }

    // Visual layer (hidden from assistive tech when logical ARIA layer carries text/structure).
    let hide_visual = options.include_reading_order_layer
        || !analysis.headings.is_empty()
        || !analysis.tables.is_empty()
        || !analysis.figures.is_empty();
    let _ = writeln!(
        out,
        "  <g class=\"hwp-svg-visual-layer\" aria-hidden=\"{}\">",
        if hide_visual { "true" } else { "false" }
    );
    out.push_str(visual_inner);
    if !visual_inner.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("  </g>\n");

    // Semantic ARIA tree + logical reading-order layer.
    let _ = writeln!(
        out,
        "  <g class=\"hwp-a11y-layer\" role=\"region\" aria-label=\"Page {page_num} accessible structure\" data-reading-order=\"logical\">"
    );

    // Landmarks (header / footer / footnote)
    for (idx, lm) in analysis.landmarks.iter().enumerate() {
        let id = format!("p{page_num}-lm-{}", idx + 1);
        let _ = writeln!(
            out,
            "    <g id=\"{id}\" class=\"hwp-a11y-focusable hwp-a11y-landmark\" role=\"{}\" aria-label=\"{}\" tabindex=\"0\">",
            lm.role,
            xml_esc(&lm.label)
        );
        emit_focus_rect(&mut out, lm.bbox, 6);
        if !lm.text.is_empty() {
            emit_sr_text(
                &mut out,
                lm.bbox.x,
                lm.bbox.y + 12.0,
                11.0,
                &lm.text,
                false,
                6,
            );
        }
        out.push_str("    </g>\n");
    }

    // Semantic headings (<g role="heading" aria-level="N">)
    for (idx, heading) in analysis.headings.iter().enumerate() {
        let id = format!("p{page_num}-heading-{}", idx + 1);
        let level = heading.level.clamp(1, 6);
        let esc = xml_esc(&heading.text);
        let _ = writeln!(
            out,
            "    <g id=\"{id}\" class=\"hwp-a11y-focusable hwp-a11y-heading\" role=\"heading\" aria-level=\"{level}\" aria-label=\"{esc}\" tabindex=\"0\">"
        );
        let _ = writeln!(out, "      <title>{esc}</title>");
        emit_focus_rect(&mut out, heading.bbox, 6);
        emit_sr_text(
            &mut out,
            heading.bbox.x,
            heading.bbox.y + heading.bbox.height.max(heading.font_size_px),
            heading.font_size_px,
            &heading.text,
            false,
            6,
        );
        out.push_str("    </g>\n");
    }

    // Semantic tables (<g role="table"> with role="row" / role="cell")
    for (idx, tbl) in analysis.tables.iter().enumerate() {
        let id = format!("p{page_num}-table-{}", idx + 1);
        let esc_label = xml_esc(&tbl.label);
        let _ = writeln!(
            out,
            "    <g id=\"{id}\" class=\"hwp-a11y-focusable hwp-a11y-table\" role=\"table\" aria-label=\"{esc_label}\" tabindex=\"0\">"
        );
        let _ = writeln!(out, "      <title>{esc_label}</title>");
        emit_focus_rect(&mut out, tbl.bbox, 6);
        for (r_idx, row) in tbl.rows.iter().enumerate() {
            let _ = writeln!(
                out,
                "      <g role=\"row\" aria-rowindex=\"{}\">",
                r_idx + 1
            );
            for (c_idx, cell_text) in row.iter().enumerate() {
                let cell_role = if r_idx == 0 && tbl.rows.len() > 1 {
                    "columnheader"
                } else {
                    "cell"
                };
                let esc_cell = xml_esc(cell_text);
                let _ = writeln!(
                    out,
                    "        <g role=\"{cell_role}\" aria-colindex=\"{}\" aria-label=\"{esc_cell}\"><desc>{esc_cell}</desc></g>",
                    c_idx + 1
                );
            }
            out.push_str("      </g>\n");
        }
        out.push_str("    </g>\n");
    }

    // Semantic figures (<g role="figure">)
    for (idx, fig) in analysis.figures.iter().enumerate() {
        let id = format!("p{page_num}-figure-{}", idx + 1);
        let esc_label = xml_esc(&fig.label);
        let esc_desc = xml_esc(&fig.description);
        let _ = writeln!(
            out,
            "    <g id=\"{id}\" class=\"hwp-a11y-focusable hwp-a11y-figure\" role=\"figure\" aria-label=\"{esc_label}\" tabindex=\"0\">"
        );
        let _ = writeln!(out, "      <title>{esc_label}</title>");
        if !fig.description.is_empty() {
            let _ = writeln!(out, "      <desc>{esc_desc}</desc>");
        }
        emit_focus_rect(&mut out, fig.bbox, 6);
        if fig.is_math {
            let _ = writeln!(out, "      <g role=\"math\" aria-label=\"{esc_desc}\"/>");
        }
        out.push_str("    </g>\n");
    }

    // Logical reading-order text groups
    if !reading_groups.is_empty() {
        out.push_str("    <g class=\"hwp-a11y-reading-order\" data-reading-order=\"logical\">\n");
        for grp in &reading_groups {
            let id = format!("p{page_num}-text-{}", grp.order + 1);
            let _ = writeln!(
                out,
                "      <g id=\"{id}\" class=\"hwp-a11y-focusable hwp-a11y-text-group\" role=\"paragraph\" data-reading-index=\"{}\" tabindex=\"0\">",
                grp.order
            );
            emit_focus_rect(
                &mut out,
                RectPx {
                    x: grp.x,
                    y: grp.y,
                    width: grp.width.max(1.0),
                    height: grp.height.max(1.0),
                },
                8,
            );
            emit_sr_text(
                &mut out,
                grp.x,
                grp.y + grp.height.max(grp.font_size_px),
                grp.font_size_px,
                &grp.text,
                grp.is_rtl,
                8,
            );
            out.push_str("      </g>\n");
        }
        out.push_str("    </g>\n");
    }

    // Safe focusable links
    if !safe_links.is_empty() {
        out.push_str(
            "    <g class=\"hwp-a11y-links\" role=\"navigation\" aria-label=\"Page links\">\n",
        );
        for (idx, link) in safe_links.iter().enumerate() {
            let href = match &link.target {
                LinkTarget::Uri(u) => xml_esc(u),
                LinkTarget::InternalDest { page, .. } => format!("#page-{}", page + 1),
            };
            let label = link
                .title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&href);
            let _ = writeln!(
                out,
                "      <a id=\"p{page_num}-link-{}\" class=\"hwp-a11y-link hwp-a11y-focusable\" href=\"{href}\" role=\"link\" aria-label=\"{}\" tabindex=\"0\">",
                idx + 1,
                xml_esc(label)
            );
            emit_focus_rect(&mut out, link.rect, 8);
            out.push_str("      </a>\n");
        }
        out.push_str("    </g>\n");
    }

    out.push_str("  </g>\n");
    out.push_str("</svg>\n");
    out
}

fn extract_svg_inner(raw_svg: &str) -> &str {
    let trimmed = super::strip_xml_prolog(raw_svg);
    if let Some(svg_start) = trimmed.find("<svg")
        && let Some(open_end_rel) = trimmed[svg_start..].find('>')
    {
        let content_start = svg_start + open_end_rel + 1;
        if let Some(close_idx) = trimmed.rfind("</svg>")
            && close_idx >= content_start
        {
            return trimmed[content_start..close_idx].trim_matches(['\r', '\n']);
        }
    }
    trimmed
}

fn analyze_scene_tree(tree: &SceneLayerTree, options: &AccessibleSvgOptions) -> SceneA11yAnalysis {
    let mut analysis = SceneA11yAnalysis::default();
    for plane in PaintPlane::ALL {
        if let Some(layer) = tree.plane(plane) {
            for node in &layer.nodes {
                walk_layer_node(node, tree.profile, options, &mut analysis);
            }
        }
    }
    analysis
}

fn walk_layer_node(
    node: &LayerNode,
    profile: RenderProfile,
    options: &AccessibleSvgOptions,
    analysis: &mut SceneA11yAnalysis,
) {
    if profile == RenderProfile::Print && node.is_editor_only() {
        return;
    }
    match node {
        LayerNode::Group {
            metadata, children, ..
        }
        | LayerNode::IsolationGroup {
            metadata, children, ..
        } => {
            if let Some(meta) = metadata
                && handle_semantic_metadata(meta, children, profile, analysis)
            {
                // Still extract text items for logical reading order, while avoiding duplicate
                // top-level semantic boxes for children already captured inside table/figure.
                collect_text_items_from_nodes(children, profile, &mut analysis.text_items);
                return;
            }
            for child in children {
                walk_layer_node(child, profile, options, analysis);
            }
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => {
            walk_layer_node(child, profile, options, analysis);
        }
        LayerNode::Leaf { commands } => {
            for cmd in commands {
                match cmd {
                    PaintCommand::DrawText {
                        x,
                        y,
                        text,
                        font_size_px,
                        bold,
                        width_px,
                        editor_only,
                        ..
                    } if !(*editor_only && profile == RenderProfile::Print)
                        && !text.trim().is_empty() =>
                    {
                        let h = (*font_size_px * 1.2).max(8.0);
                        let top_y = (*y - *font_size_px * 0.85).max(0.0);
                        let w = width_px.max(*font_size_px * 0.6);
                        analysis.text_items.push(ExtractedTextItem {
                            x: *x,
                            y: top_y,
                            width: w,
                            height: h,
                            font_size_px: *font_size_px,
                            text: text.clone(),
                        });
                        if let Some(level) = infer_heading_level(
                            *font_size_px,
                            *bold,
                            &options.heading_font_size_thresholds,
                        ) {
                            analysis.headings.push(ExtractedHeading {
                                level,
                                text: text.trim().to_string(),
                                bbox: RectPx {
                                    x: *x,
                                    y: top_y,
                                    width: w,
                                    height: h,
                                },
                                font_size_px: *font_size_px,
                            });
                        }
                    }
                    PaintCommand::DrawImage { rect, .. }
                    | PaintCommand::DrawInlineImage { rect, .. } => {
                        analysis.figures.push(ExtractedFigure {
                            label: format!("Image figure {}", analysis.figures.len() + 1),
                            description: format!(
                                "Embedded graphic ({:.0}x{:.0}px)",
                                rect.width, rect.height
                            ),
                            bbox: *rect,
                            is_math: false,
                        });
                    }
                    _ => {}
                }
            }
        }
    }
}

fn handle_semantic_metadata(
    meta: &GroupMetadata,
    children: &[LayerNode],
    profile: RenderProfile,
    analysis: &mut SceneA11yAnalysis,
) -> bool {
    let Some(role) = meta.role else {
        // Also support explicit heading labels like "h1".."h6" or "heading-1".."heading-6".
        if let Some(label) = &meta.label
            && let Some(level) = parse_heading_label(label)
        {
            let mut texts = Vec::new();
            collect_text_items_from_nodes(children, profile, &mut texts);
            let joined = join_text_items(&texts);
            let bbox = compute_nodes_bbox(children, profile);
            let fs = texts
                .iter()
                .map(|t| t.font_size_px)
                .fold(16.0_f64, f64::max);
            if !joined.is_empty() {
                analysis.headings.push(ExtractedHeading {
                    level,
                    text: joined,
                    bbox,
                    font_size_px: fs,
                });
                return true;
            }
        }
        return false;
    };

    let bbox = compute_nodes_bbox(children, profile);
    match role {
        SemanticRole::Table => {
            let label = meta
                .label
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Table {}", analysis.tables.len() + 1));
            let rows = extract_table_rows_from_children(children, profile);
            analysis.tables.push(ExtractedTable { label, bbox, rows });
            true
        }
        SemanticRole::Shape | SemanticRole::Chart | SemanticRole::Equation => {
            let is_math = role == SemanticRole::Equation;
            let default_label = match role {
                SemanticRole::Chart => format!("Chart {}", analysis.figures.len() + 1),
                SemanticRole::Equation => format!("Equation {}", analysis.figures.len() + 1),
                _ => format!("Figure {}", analysis.figures.len() + 1),
            };
            let label = meta
                .label
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or(default_label);
            let mut texts = Vec::new();
            collect_text_items_from_nodes(children, profile, &mut texts);
            let description = join_text_items(&texts);
            analysis.figures.push(ExtractedFigure {
                label,
                description,
                bbox,
                is_math,
            });
            true
        }
        SemanticRole::Header | SemanticRole::Footer | SemanticRole::Footnote => {
            let aria_role = match role {
                SemanticRole::Header => "banner",
                SemanticRole::Footer => "contentinfo",
                SemanticRole::Footnote => "doc-footnote",
                _ => "region",
            };
            let label = meta
                .label
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| aria_role.to_string());
            let mut texts = Vec::new();
            collect_text_items_from_nodes(children, profile, &mut texts);
            analysis.landmarks.push(ExtractedLandmark {
                role: aria_role,
                label,
                bbox,
                text: join_text_items(&texts),
            });
            true
        }
        SemanticRole::Paragraph => {
            if let Some(label) = &meta.label
                && let Some(level) = parse_heading_label(label)
            {
                let mut texts = Vec::new();
                collect_text_items_from_nodes(children, profile, &mut texts);
                let joined = join_text_items(&texts);
                let fs = texts
                    .iter()
                    .map(|t| t.font_size_px)
                    .fold(16.0_f64, f64::max);
                if !joined.is_empty() {
                    analysis.headings.push(ExtractedHeading {
                        level,
                        text: joined,
                        bbox,
                        font_size_px: fs,
                    });
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn extract_table_rows_from_children(
    children: &[LayerNode],
    profile: RenderProfile,
) -> Vec<Vec<String>> {
    let mut cells: Vec<(f64, f64, String)> = Vec::new();
    for child in children {
        collect_table_cells(child, profile, &mut cells);
    }
    if cells.is_empty() {
        let mut texts = Vec::new();
        collect_text_items_from_nodes(children, profile, &mut texts);
        for item in texts {
            cells.push((item.y, item.x, item.text));
        }
    }
    if cells.is_empty() {
        return Vec::new();
    }
    cells.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut rows: Vec<(f64, Vec<String>)> = Vec::new();
    for (cy, _cx, text) in cells {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((last_y, row_cells)) = rows.last_mut()
            && (cy - *last_y).abs() <= 14.0
        {
            row_cells.push(trimmed.to_string());
            continue;
        }
        rows.push((cy, vec![trimmed.to_string()]));
    }
    rows.into_iter().map(|(_, r)| r).collect()
}

fn collect_table_cells(
    node: &LayerNode,
    profile: RenderProfile,
    out: &mut Vec<(f64, f64, String)>,
) {
    match node {
        LayerNode::Group {
            metadata, children, ..
        }
        | LayerNode::IsolationGroup {
            metadata, children, ..
        } => {
            if metadata.as_ref().and_then(|m| m.role) == Some(SemanticRole::Cell) {
                let mut texts = Vec::new();
                collect_text_items_from_nodes(children, profile, &mut texts);
                let bbox = compute_nodes_bbox(children, profile);
                let label = metadata
                    .as_ref()
                    .and_then(|m| m.label.as_deref())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| join_text_items(&texts));
                out.push((bbox.y, bbox.x, label));
                return;
            }
            for child in children {
                collect_table_cells(child, profile, out);
            }
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => collect_table_cells(child, profile, out),
        LayerNode::Leaf { .. } => {}
    }
}

fn collect_text_items_from_nodes(
    nodes: &[LayerNode],
    profile: RenderProfile,
    out: &mut Vec<ExtractedTextItem>,
) {
    for node in nodes {
        if profile == RenderProfile::Print && node.is_editor_only() {
            continue;
        }
        match node {
            LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
                collect_text_items_from_nodes(children, profile, out);
            }
            LayerNode::Transform { child, .. }
            | LayerNode::Clip { child, .. }
            | LayerNode::Opacity { child, .. } => {
                collect_text_items_from_nodes(std::slice::from_ref(child.as_ref()), profile, out);
            }
            LayerNode::Leaf { commands } => {
                for cmd in commands {
                    if let PaintCommand::DrawText {
                        x,
                        y,
                        text,
                        font_size_px,
                        width_px,
                        editor_only,
                        ..
                    } = cmd
                        && !(*editor_only && profile == RenderProfile::Print)
                        && !text.trim().is_empty()
                    {
                        out.push(ExtractedTextItem {
                            x: *x,
                            y: (*y - *font_size_px * 0.85).max(0.0),
                            width: width_px.max(*font_size_px * 0.6),
                            height: (*font_size_px * 1.2).max(8.0),
                            font_size_px: *font_size_px,
                            text: text.clone(),
                        });
                    }
                }
            }
        }
    }
}

fn compute_nodes_bbox(nodes: &[LayerNode], profile: RenderProfile) -> RectPx {
    let mut flat = Vec::new();
    for node in nodes {
        node.flatten_into(profile, &mut flat);
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    let mut include_rect = |r: RectPx| {
        if r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite() {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.x + r.width.max(0.0));
            max_y = max_y.max(r.y + r.height.max(0.0));
        }
    };

    for cmd in &flat {
        match cmd {
            PaintCommand::FillRect { rect, .. }
            | PaintCommand::StrokeRect { rect, .. }
            | PaintCommand::DrawImage { rect, .. }
            | PaintCommand::DrawInlineImage { rect, .. }
            | PaintCommand::DebugBox { rect, .. } => include_rect(*rect),
            PaintCommand::StrokeLine { x1, y1, x2, y2, .. } => {
                let lx = x1.min(*x2);
                let ly = y1.min(*y2);
                include_rect(RectPx {
                    x: lx,
                    y: ly,
                    width: (x1 - x2).abs().max(1.0),
                    height: (y1 - y2).abs().max(1.0),
                });
            }
            PaintCommand::DrawEllipse { cx, cy, rx, ry, .. } => {
                include_rect(RectPx {
                    x: cx - rx,
                    y: cy - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                });
            }
            PaintCommand::FillPath { path, .. }
            | PaintCommand::StrokePath { path, .. }
            | PaintCommand::DrawGlyphOutline { path, .. } => {
                if let Some(bb) = path.bounding_box() {
                    include_rect(bb);
                }
            }
            PaintCommand::DrawText {
                x,
                y,
                font_size_px,
                width_px,
                ..
            } => {
                include_rect(RectPx {
                    x: *x,
                    y: (*y - *font_size_px * 0.85).max(0.0),
                    width: width_px.max(*font_size_px * 0.6),
                    height: (*font_size_px * 1.2).max(8.0),
                });
            }
            _ => {}
        }
    }

    if !min_x.is_finite() {
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }
    } else {
        RectPx {
            x: min_x.max(0.0),
            y: min_y.max(0.0),
            width: (max_x - min_x).max(1.0),
            height: (max_y - min_y).max(1.0),
        }
    }
}

fn parse_heading_label(label: &str) -> Option<u8> {
    let lower = label.trim().to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("heading-")
        && let Ok(n) = rest.parse::<u8>()
        && (1..=6).contains(&n)
    {
        return Some(n);
    }
    if lower.len() == 2
        && lower.starts_with('h')
        && let Ok(n) = lower[1..].parse::<u8>()
        && (1..=6).contains(&n)
    {
        return Some(n);
    }
    None
}

fn infer_heading_level(font_size_px: f64, bold: bool, thresholds: &[f64; 3]) -> Option<u8> {
    if font_size_px >= thresholds[0] {
        Some(1)
    } else if font_size_px >= thresholds[1] {
        Some(2)
    } else if bold && font_size_px >= thresholds[2] {
        Some(3)
    } else {
        None
    }
}

fn join_text_items(items: &[ExtractedTextItem]) -> String {
    let mut sorted = items.to_vec();
    sorted.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));
    let mut out = String::new();
    for item in sorted {
        let t = item.text.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
    }
    out
}

fn merge_semantic_hints(
    analysis: &mut SceneA11yAnalysis,
    hints: &[SvgSemanticHint],
    page_w: f64,
    page_h: f64,
) {
    let default_box = RectPx {
        x: 24.0,
        y: 24.0,
        width: (page_w - 48.0).max(20.0),
        height: 24.0,
    };
    for hint in hints {
        let bbox = hint.bbox.unwrap_or_else(|| RectPx {
            x: default_box.x,
            y: (default_box.y + (hint.reading_order as f64) * 18.0).min((page_h - 24.0).max(0.0)),
            width: default_box.width,
            height: default_box.height,
        });
        match &hint.kind {
            SvgSemanticKind::Heading { level } => {
                if !analysis.headings.iter().any(|h| h.text == hint.label) {
                    analysis.headings.push(ExtractedHeading {
                        level: (*level).clamp(1, 6),
                        text: hint.label.clone(),
                        bbox,
                        font_size_px: (26.0 - f64::from(*level) * 2.0).max(12.0),
                    });
                }
            }
            SvgSemanticKind::Table { rows } => {
                analysis.tables.push(ExtractedTable {
                    label: hint.label.clone(),
                    bbox,
                    rows: rows.clone(),
                });
            }
            SvgSemanticKind::Figure { alt, caption } => {
                let desc = caption.clone().unwrap_or_else(|| alt.clone());
                analysis.figures.push(ExtractedFigure {
                    label: hint.label.clone(),
                    description: desc,
                    bbox,
                    is_math: false,
                });
            }
            SvgSemanticKind::Equation { script } => {
                analysis.figures.push(ExtractedFigure {
                    label: hint.label.clone(),
                    description: script.clone(),
                    bbox,
                    is_math: true,
                });
            }
            SvgSemanticKind::Paragraph => {}
        }
    }
}

fn build_reading_order_groups(
    page_index: usize,
    text_sources: Option<&TextSourceTable>,
    fallback_items: &[ExtractedTextItem],
) -> Vec<ReadingOrderGroup> {
    if let Some(table) = text_sources {
        let entries: Vec<&VisualGlyphBox> = table.entries_on_page(page_index);
        if !entries.is_empty() {
            // Group by logical (section_idx, para_idx) and sort runs strictly by char_offset.
            let mut grouped: BTreeMap<(usize, usize), Vec<&VisualGlyphBox>> = BTreeMap::new();
            for entry in entries {
                if entry.text.trim().is_empty() {
                    continue;
                }
                grouped
                    .entry((
                        entry.logical_start.section_idx,
                        entry.logical_start.para_idx,
                    ))
                    .or_default()
                    .push(entry);
            }

            let mut groups = Vec::with_capacity(grouped.len());
            for (order, (_key, mut runs)) in grouped.into_iter().enumerate() {
                runs.sort_by_key(|r| r.logical_start.char_offset);
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                let mut is_rtl = false;
                let mut text = String::new();
                for r in &runs {
                    min_x = min_x.min(r.x);
                    min_y = min_y.min(r.y);
                    max_x = max_x.max(r.x + r.width.max(1.0));
                    max_y = max_y.max(r.y + r.height.max(1.0));
                    is_rtl |= r.is_rtl;
                    if !text.is_empty() && !text.ends_with(' ') && !r.text.starts_with(' ') {
                        text.push(' ');
                    }
                    text.push_str(r.text.trim());
                }
                if text.is_empty() {
                    continue;
                }
                let height = (max_y - min_y).max(10.0);
                groups.push(ReadingOrderGroup {
                    order,
                    x: min_x.max(0.0),
                    y: min_y.max(0.0),
                    width: (max_x - min_x).max(1.0),
                    height,
                    font_size_px: (height * 0.82).clamp(8.0, 72.0),
                    is_rtl,
                    text,
                });
            }
            if !groups.is_empty() {
                return groups;
            }
        }
    }

    // Fallback: cluster extracted DrawText items into top-to-bottom, left-to-right reading bands.
    let mut items: Vec<&ExtractedTextItem> = fallback_items
        .iter()
        .filter(|i| !i.text.trim().is_empty())
        .collect();
    items.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    let mut groups: Vec<ReadingOrderGroup> = Vec::new();
    for item in items {
        let band_tol = (item.font_size_px * 0.7).max(6.0);
        if let Some(last) = groups.last_mut()
            && (item.y - last.y).abs() <= band_tol
        {
            let right = (last.x + last.width).max(item.x + item.width);
            let bottom = (last.y + last.height).max(item.y + item.height);
            last.x = last.x.min(item.x);
            last.y = last.y.min(item.y);
            last.width = (right - last.x).max(1.0);
            last.height = (bottom - last.y).max(1.0);
            last.font_size_px = last.font_size_px.max(item.font_size_px);
            if !last.text.is_empty() {
                last.text.push(' ');
            }
            last.text.push_str(item.text.trim());
            continue;
        }
        let order = groups.len();
        groups.push(ReadingOrderGroup {
            order,
            x: item.x,
            y: item.y,
            width: item.width,
            height: item.height,
            font_size_px: item.font_size_px,
            is_rtl: false,
            text: item.text.trim().to_string(),
        });
    }
    groups
}

fn collect_document_semantic_hints(doc: &Document) -> Vec<SvgSemanticHint> {
    let mut hints = Vec::new();
    let mut order = 0usize;
    for sec in &doc.sections {
        for para in &sec.paragraphs {
            let ps = doc.doc_info.para_shape(para.para_shape_id);
            if ps.heading_kind == HeadingKind::Outline {
                let text = para.plain_text();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    hints.push(SvgSemanticHint {
                        kind: SvgSemanticKind::Heading {
                            level: ps.heading_level.clamp(1, 6),
                        },
                        label: trimmed.to_string(),
                        bbox: None,
                        reading_order: order,
                    });
                    order += 1;
                }
            }
            for run in &para.runs {
                if let Some(ctrl) = &run.control {
                    match ctrl {
                        InlineControl::Table(tbl) => {
                            let rows: Vec<Vec<String>> = tbl
                                .rows
                                .iter()
                                .map(|r| {
                                    r.cells
                                        .iter()
                                        .map(|c| {
                                            c.paragraphs
                                                .iter()
                                                .map(|p| p.plain_text())
                                                .collect::<Vec<_>>()
                                                .join(" ")
                                                .trim()
                                                .to_string()
                                        })
                                        .collect()
                                })
                                .collect();
                            hints.push(SvgSemanticHint {
                                kind: SvgSemanticKind::Table { rows },
                                label: format!("Table {}", order + 1),
                                bbox: None,
                                reading_order: order,
                            });
                            order += 1;
                        }
                        InlineControl::Picture(pic) => {
                            let label = if pic.alt_text.is_empty() {
                                format!("Picture {}", order + 1)
                            } else {
                                pic.alt_text.clone()
                            };
                            hints.push(SvgSemanticHint {
                                kind: SvgSemanticKind::Figure {
                                    alt: label.clone(),
                                    caption: (!pic.alt_text.is_empty())
                                        .then(|| pic.alt_text.clone()),
                                },
                                label,
                                bbox: None,
                                reading_order: order,
                            });
                            order += 1;
                        }
                        InlineControl::Chart(chart) => {
                            let label = if chart.title.is_empty() {
                                format!("Chart {}", order + 1)
                            } else {
                                chart.title.clone()
                            };
                            hints.push(SvgSemanticHint {
                                kind: SvgSemanticKind::Figure {
                                    alt: label.clone(),
                                    caption: (!chart.title.is_empty()).then(|| chart.title.clone()),
                                },
                                label,
                                bbox: None,
                                reading_order: order,
                            });
                            order += 1;
                        }
                        InlineControl::Equation(eq) => {
                            hints.push(SvgSemanticHint {
                                kind: SvgSemanticKind::Equation {
                                    script: eq.script.clone(),
                                },
                                label: format!("Equation {}", order + 1),
                                bbox: None,
                                reading_order: order,
                            });
                            order += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    hints
}

fn emit_focus_rect(out: &mut String, rect: RectPx, indent: usize) {
    let pad = " ".repeat(indent);
    out.push_str(&pad);
    out.push_str("<rect class=\"hwp-focus-ring\" x=\"");
    write_f2(out, rect.x.max(0.0));
    out.push_str("\" y=\"");
    write_f2(out, rect.y.max(0.0));
    out.push_str("\" width=\"");
    write_f2(out, rect.width.max(1.0));
    out.push_str("\" height=\"");
    write_f2(out, rect.height.max(1.0));
    out.push_str("\" fill=\"transparent\" stroke=\"none\"/>\n");
}

fn emit_sr_text(
    out: &mut String,
    x: f64,
    y: f64,
    font_size_px: f64,
    text: &str,
    is_rtl: bool,
    indent: usize,
) {
    let pad = " ".repeat(indent);
    out.push_str(&pad);
    out.push_str("<text class=\"hwp-a11y-text\" x=\"");
    write_f2(out, x.max(0.0));
    out.push_str("\" y=\"");
    write_f2(out, y.max(0.0));
    out.push_str("\" font-size=\"");
    write_f2(out, font_size_px.clamp(6.0, 144.0));
    out.push_str("\" fill-opacity=\"0\"");
    if is_rtl {
        out.push_str(" direction=\"rtl\"");
    }
    out.push('>');
    out.push_str(&xml_esc(text));
    out.push_str("</text>\n");
}

const SVG_A11Y_FOCUS_CSS: &str = r#"    .hwp-a11y-focusable { cursor: default; }
    .hwp-a11y-focusable:focus,
    .hwp-a11y-focusable:focus-visible { outline: 3px solid #1d4ed8; outline-offset: 2px; }
    .hwp-a11y-focusable:focus .hwp-focus-ring,
    .hwp-a11y-focusable:focus-visible .hwp-focus-ring { stroke: #1d4ed8; stroke-width: 2.5; fill: rgba(29, 78, 216, 0.08); }
    .hwp-a11y-link { cursor: pointer; }
    .hwp-a11y-link:hover .hwp-focus-ring { stroke: #1d4ed8; stroke-width: 1.5; fill: rgba(29, 78, 216, 0.08); }
    @media (prefers-contrast: more) {
      .hwp-a11y-focusable:focus,
      .hwp-a11y-focusable:focus-visible { outline: 3px solid #000000; outline-offset: 2px; }
      .hwp-a11y-focusable:focus .hwp-focus-ring,
      .hwp-a11y-focusable:focus-visible .hwp-focus-ring { stroke: #000000; stroke-width: 3; fill: rgba(255, 255, 0, 0.25); }
    }
    @media (forced-colors: active) {
      .hwp-a11y-focusable:focus,
      .hwp-a11y-focusable:focus-visible { outline: 3px solid Highlight; outline-offset: 2px; }
      .hwp-a11y-focusable:focus .hwp-focus-ring,
      .hwp-a11y-focusable:focus-visible .hwp-focus-ring { stroke: Highlight; stroke-width: 3; }
    }
"#;

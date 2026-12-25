//! Output backend capability profiles (`BackendCapabilities`) and deterministic automatic
//! lowering passes that decompose unsupported gradients, blend modes, clips, hatches, and
//! compound Hancom borders into backend-safe primitives.

use crate::paint::HatchStyle;
use crate::paint::commands::{
    ArcMode, BorderLineStyle, FillRule, GradientStop, PaintBrush, PaintColor, PaintCommand,
    StrokeGeometry, StrokeStyle, VectorPath, sample_gradient_stops,
};
use crate::paint::tree::{
    BlendMode, ClipShape, LayerNode, PaintPlane, PlaneLayer, SceneLayerTree, is_command_editor_only,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;

/// Rendering output profile controlling editor-only chrome, control marks, and clip snapping.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RenderProfile {
    #[default]
    Screen,
    Print,
}

/// Canonical output backend targets supported by the Paint IR.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackendKind {
    Svg,
    PngTinySkia,
    PdfVector,
    Canvas2D,
    Html5,
}

/// Self-consistent capability descriptor queried by lowering passes and callers.
///
/// Invariant: `!(raster_only && vector_text)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendCapabilities {
    pub name: String,
    pub kind: BackendKind,
    pub vector_text: bool,
    pub embedded_fonts: bool,
    pub gradients: bool,
    pub conical_gradients: bool,
    pub square_gradients: bool,
    pub hatch_patterns: bool,
    pub clipping: bool,
    pub clip_paths: bool,
    pub blend_modes: bool,
    pub supported_blend_modes: Vec<BlendMode>,
    pub isolation_groups: bool,
    pub images: bool,
    pub hyperlinks: bool,
    pub bookmarks: bool,
    pub raster_only: bool,
    pub multi_page: bool,
    pub deterministic: bool,
}

impl BackendCapabilities {
    pub fn for_backend(kind: BackendKind) -> Self {
        match kind {
            BackendKind::Svg => Self::svg(),
            BackendKind::PngTinySkia => Self::png_tiny_skia(),
            BackendKind::PdfVector => Self::pdf_vector(),
            BackendKind::Canvas2D => Self::canvas_2d(),
            BackendKind::Html5 => Self::html5(),
        }
    }

    pub fn svg() -> Self {
        Self {
            name: "svg".to_string(),
            kind: BackendKind::Svg,
            vector_text: true,
            embedded_fonts: true,
            gradients: true,
            conical_gradients: false,
            square_gradients: false,
            hatch_patterns: true,
            clipping: true,
            clip_paths: true,
            blend_modes: true,
            supported_blend_modes: BlendMode::ALL.to_vec(),
            isolation_groups: true,
            images: true,
            hyperlinks: true,
            bookmarks: false,
            raster_only: false,
            multi_page: false,
            deterministic: true,
        }
    }

    pub fn png_tiny_skia() -> Self {
        Self {
            name: "png-tiny-skia".to_string(),
            kind: BackendKind::PngTinySkia,
            vector_text: false,
            embedded_fonts: false,
            gradients: true,
            conical_gradients: true,
            square_gradients: true,
            hatch_patterns: true,
            clipping: true,
            clip_paths: true,
            blend_modes: true,
            supported_blend_modes: BlendMode::ALL.to_vec(),
            isolation_groups: true,
            images: true,
            hyperlinks: false,
            bookmarks: false,
            raster_only: true,
            multi_page: false,
            deterministic: true,
        }
    }

    pub fn pdf_vector() -> Self {
        Self {
            name: "pdf-vector".to_string(),
            kind: BackendKind::PdfVector,
            vector_text: true,
            embedded_fonts: true,
            gradients: true,
            conical_gradients: false,
            square_gradients: false,
            hatch_patterns: true,
            clipping: true,
            clip_paths: true,
            blend_modes: true,
            supported_blend_modes: BlendMode::ALL.to_vec(),
            isolation_groups: true,
            images: true,
            hyperlinks: true,
            bookmarks: true,
            raster_only: false,
            multi_page: true,
            deterministic: true,
        }
    }

    pub fn canvas_2d() -> Self {
        Self {
            name: "canvas-2d".to_string(),
            kind: BackendKind::Canvas2D,
            vector_text: true,
            embedded_fonts: false,
            gradients: true,
            conical_gradients: true,
            square_gradients: false,
            hatch_patterns: true,
            clipping: true,
            clip_paths: true,
            blend_modes: true,
            supported_blend_modes: BlendMode::ALL.to_vec(),
            isolation_groups: false,
            images: true,
            hyperlinks: false,
            bookmarks: false,
            raster_only: false,
            multi_page: false,
            deterministic: true,
        }
    }

    pub fn html5() -> Self {
        Self {
            name: "html5".to_string(),
            kind: BackendKind::Html5,
            vector_text: true,
            embedded_fonts: true,
            gradients: true,
            conical_gradients: true,
            square_gradients: false,
            hatch_patterns: true,
            clipping: true,
            clip_paths: true,
            blend_modes: true,
            supported_blend_modes: BlendMode::ALL.to_vec(),
            isolation_groups: true,
            images: true,
            hyperlinks: true,
            bookmarks: true,
            raster_only: false,
            multi_page: true,
            deterministic: true,
        }
    }

    /// Verify capability invariants mandated by the Paint IR contract.
    pub fn is_self_consistent(&self) -> bool {
        !(self.raster_only && self.vector_text) && (!self.clip_paths || self.clipping)
    }

    pub fn supports_blend_mode(&self, mode: BlendMode) -> bool {
        if mode == BlendMode::Normal {
            return true;
        }
        self.blend_modes && self.supported_blend_modes.contains(&mode)
    }
}

/// Tuning parameters for automatic backend lowering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoweringOptions {
    /// Number of angular pie wedges used to approximate unsupported conical gradients.
    pub conical_wedges: usize,
    /// Number of concentric Chebyshev bands used to approximate unsupported square gradients.
    pub square_bands: usize,
    /// When `true`, expand compound Hancom border styles (`DoubleSlim`, `Wave`, `Thick3D`, etc.)
    /// into primitive `StrokeLine`/`StrokePath` commands.
    pub expand_compound_borders: bool,
    /// When `true`, strip hyperlink annotations targeting unsafe URI schemes.
    pub strip_unsafe_links: bool,
}

impl Default for LoweringOptions {
    fn default() -> Self {
        Self {
            conical_wedges: 36,
            square_bands: 24,
            expand_compound_borders: false,
            strip_unsafe_links: true,
        }
    }
}

/// Summary counters recorded during a backend lowering pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoweringReport {
    pub lowered_conical_gradients: usize,
    pub lowered_square_gradients: usize,
    pub lowered_hatches: usize,
    pub lowered_blend_modes: usize,
    pub lowered_clip_paths: usize,
    pub expanded_borders: usize,
    pub stripped_editor_only: usize,
    pub stripped_links: usize,
}

/// Lower a flat `PaintCommand` stream so every emitted command is supported by `caps`.
pub fn lower_commands_for_backend(
    cmds: &[PaintCommand],
    caps: &BackendCapabilities,
    profile: RenderProfile,
    opts: &LoweringOptions,
) -> (Vec<PaintCommand>, LoweringReport) {
    let mut out = Vec::with_capacity(cmds.len());
    let mut report = LoweringReport::default();

    for cmd in cmds {
        if profile == RenderProfile::Print && is_command_editor_only(cmd) {
            report.stripped_editor_only += 1;
            continue;
        }
        lower_single_command(cmd, caps, opts, &mut out, &mut report);
    }

    (out, report)
}

/// Lower a hierarchical [`SceneLayerTree`] for `caps`, preserving structure while decomposing
/// unsupported gradients, blend modes, clip paths, and Print-excluded editor chrome.
pub fn lower_scene_tree_for_backend(
    tree: &SceneLayerTree,
    caps: &BackendCapabilities,
    opts: &LoweringOptions,
) -> (SceneLayerTree, LoweringReport) {
    let mut report = LoweringReport::default();
    let mut lowered_planes = Vec::with_capacity(tree.planes.len());

    for plane_layer in &tree.planes {
        let mut nodes = Vec::with_capacity(plane_layer.nodes.len());
        for node in &plane_layer.nodes {
            if let Some(lowered) = lower_layer_node(node, caps, tree.profile, opts, &mut report) {
                nodes.push(lowered);
            }
        }
        lowered_planes.push(PlaneLayer {
            plane: plane_layer.plane,
            nodes,
        });
    }

    let links = if caps.hyperlinks {
        tree.links
            .iter()
            .filter(|link| {
                let ok = !opts.strip_unsafe_links || link.is_safe_target();
                if !ok {
                    report.stripped_links += 1;
                }
                ok
            })
            .cloned()
            .collect()
    } else {
        report.stripped_links += tree.links.len();
        Vec::new()
    };

    (
        SceneLayerTree {
            schema_version: tree.schema_version,
            revision: tree.revision,
            page_index: tree.page_index,
            width_px: tree.width_px,
            height_px: tree.height_px,
            profile: tree.profile,
            planes: lowered_planes,
            links,
        },
        report,
    )
}

fn lower_layer_node(
    node: &LayerNode,
    caps: &BackendCapabilities,
    profile: RenderProfile,
    opts: &LoweringOptions,
    report: &mut LoweringReport,
) -> Option<LayerNode> {
    if profile == RenderProfile::Print && node.is_editor_only() {
        report.stripped_editor_only += 1;
        return None;
    }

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
            let lowered_blend = if caps.supports_blend_mode(*blend_mode) {
                *blend_mode
            } else {
                report.lowered_blend_modes += 1;
                BlendMode::Normal
            };
            let lowered_clip = clip
                .as_ref()
                .and_then(|c| lower_clip_shape(c, caps, report));
            let lowered_isolation = *isolation && caps.isolation_groups;
            let lowered_children: Vec<LayerNode> = children
                .iter()
                .filter_map(|ch| lower_layer_node(ch, caps, profile, opts, report))
                .collect();
            Some(LayerNode::Group {
                transform: *transform,
                clip: lowered_clip,
                opacity: *opacity,
                blend_mode: lowered_blend,
                isolation: lowered_isolation,
                metadata: metadata.clone(),
                children: lowered_children,
            })
        }
        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            let lowered_blend = if caps.supports_blend_mode(*blend_mode) {
                *blend_mode
            } else {
                report.lowered_blend_modes += 1;
                BlendMode::Normal
            };
            let lowered_children: Vec<LayerNode> = children
                .iter()
                .filter_map(|ch| lower_layer_node(ch, caps, profile, opts, report))
                .collect();
            if caps.isolation_groups {
                Some(LayerNode::IsolationGroup {
                    opacity: *opacity,
                    blend_mode: lowered_blend,
                    metadata: metadata.clone(),
                    children: lowered_children,
                })
            } else {
                Some(LayerNode::Group {
                    transform: None,
                    clip: None,
                    opacity: *opacity,
                    blend_mode: lowered_blend,
                    isolation: false,
                    metadata: metadata.clone(),
                    children: lowered_children,
                })
            }
        }
        LayerNode::Transform { matrix, child } => {
            let ch = lower_layer_node(child, caps, profile, opts, report)?;
            Some(LayerNode::Transform {
                matrix: *matrix,
                child: Box::new(ch),
            })
        }
        LayerNode::Clip { shape, child } => {
            let ch = lower_layer_node(child, caps, profile, opts, report)?;
            if let Some(lowered_shape) = lower_clip_shape(shape, caps, report) {
                Some(LayerNode::Clip {
                    shape: lowered_shape,
                    child: Box::new(ch),
                })
            } else {
                Some(ch)
            }
        }
        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            let lowered_blend = if caps.supports_blend_mode(*blend_mode) {
                *blend_mode
            } else {
                report.lowered_blend_modes += 1;
                BlendMode::Normal
            };
            let ch = lower_layer_node(child, caps, profile, opts, report)?;
            Some(LayerNode::Opacity {
                opacity: *opacity,
                blend_mode: lowered_blend,
                child: Box::new(ch),
            })
        }
        LayerNode::Leaf { commands } => {
            let (lowered_cmds, sub_report) =
                lower_commands_for_backend(commands, caps, profile, opts);
            merge_reports(report, &sub_report);
            Some(LayerNode::Leaf {
                commands: lowered_cmds,
            })
        }
    }
}

fn merge_reports(dst: &mut LoweringReport, src: &LoweringReport) {
    dst.lowered_conical_gradients += src.lowered_conical_gradients;
    dst.lowered_square_gradients += src.lowered_square_gradients;
    dst.lowered_hatches += src.lowered_hatches;
    dst.lowered_blend_modes += src.lowered_blend_modes;
    dst.lowered_clip_paths += src.lowered_clip_paths;
    dst.expanded_borders += src.expanded_borders;
    dst.stripped_editor_only += src.stripped_editor_only;
    dst.stripped_links += src.stripped_links;
}

fn lower_clip_shape(
    shape: &ClipShape,
    caps: &BackendCapabilities,
    report: &mut LoweringReport,
) -> Option<ClipShape> {
    if !caps.clipping {
        report.lowered_clip_paths += 1;
        return None;
    }
    match shape {
        ClipShape::Rect(r) => Some(ClipShape::Rect(*r)),
        ClipShape::RoundedRect { .. } | ClipShape::VectorPath { .. } => {
            if caps.clip_paths {
                Some(shape.clone())
            } else {
                report.lowered_clip_paths += 1;
                shape.bounding_box().map(ClipShape::Rect)
            }
        }
    }
}

fn lower_single_command(
    cmd: &PaintCommand,
    caps: &BackendCapabilities,
    opts: &LoweringOptions,
    out: &mut Vec<PaintCommand>,
    report: &mut LoweringReport,
) {
    match cmd {
        PaintCommand::PushOpacity {
            opacity,
            blend_mode,
            isolated,
        } => {
            let bm = if caps.supports_blend_mode(*blend_mode) {
                *blend_mode
            } else {
                report.lowered_blend_modes += 1;
                BlendMode::Normal
            };
            out.push(PaintCommand::PushOpacity {
                opacity: *opacity,
                blend_mode: bm,
                isolated: *isolated && caps.isolation_groups,
            });
        }
        PaintCommand::PushClip { shape } => {
            if let Some(lowered) = lower_clip_shape(shape, caps, report) {
                out.push(PaintCommand::PushClip { shape: lowered });
            }
        }
        PaintCommand::FillRect { rect, brush } => {
            if lower_fill_brush(
                ClipShape::Rect(*rect),
                *rect,
                brush,
                caps,
                opts,
                out,
                report,
            ) {
                return;
            }
            out.push(cmd.clone());
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            if let Some(bbox) = path.bounding_box()
                && lower_fill_brush(
                    ClipShape::VectorPath {
                        path: path.clone(),
                        fill_rule: *fill_rule,
                    },
                    bbox,
                    brush,
                    caps,
                    opts,
                    out,
                    report,
                )
            {
                return;
            }
            out.push(cmd.clone());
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
            let is_compound =
                !matches!(border_style, BorderLineStyle::None | BorderLineStyle::Solid);
            if opts.expand_compound_borders && is_compound {
                let plan =
                    border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                for pass in plan.strokes {
                    match pass.geometry {
                        StrokeGeometry::Line { x1, y1, x2, y2 } => {
                            out.push(PaintCommand::StrokeLine {
                                x1,
                                y1,
                                x2,
                                y2,
                                stroke: pass.style,
                                color: pass.color,
                                border_style: BorderLineStyle::Solid,
                            });
                        }
                        StrokeGeometry::Path(path) => {
                            out.push(PaintCommand::StrokePath {
                                path,
                                stroke: pass.style,
                                color: pass.color,
                            });
                        }
                    }
                }
                report.expanded_borders += 1;
            } else {
                out.push(cmd.clone());
            }
        }
        PaintCommand::Annotation(link) => {
            if !caps.hyperlinks || (opts.strip_unsafe_links && !link.is_safe_target()) {
                report.stripped_links += 1;
            } else {
                out.push(cmd.clone());
            }
        }
        other => {
            out.push(other.clone());
        }
    }
}

/// Attempt to decompose an unsupported brush fill into backend-safe vector primitives.
/// Returns `true` if lowering emitted replacement commands.
fn lower_fill_brush(
    clip_shape: ClipShape,
    bbox: RectPx,
    brush: &PaintBrush,
    caps: &BackendCapabilities,
    opts: &LoweringOptions,
    out: &mut Vec<PaintCommand>,
    report: &mut LoweringReport,
) -> bool {
    match brush {
        PaintBrush::ConicalGradient {
            cx,
            cy,
            start_angle,
            stops,
        } if !caps.conical_gradients => {
            let wedges = opts.conical_wedges.clamp(8, 360);
            let radius = bbox.width.hypot(bbox.height).max(1.0) * 1.5;
            let clip_emitted = emit_clip_if_supported(&clip_shape, caps, out, report);
            emit_conical_wedges(*cx, *cy, radius, *start_angle, stops, wedges, out);
            if clip_emitted {
                out.push(PaintCommand::PopClip);
            }
            report.lowered_conical_gradients += 1;
            true
        }
        PaintBrush::SquareGradient { rect, stops } if !caps.square_gradients => {
            let bands = opts.square_bands.clamp(4, 128);
            let clip_emitted = emit_clip_if_supported(&clip_shape, caps, out, report);
            emit_square_gradient_bands(*rect, stops, bands, out);
            if clip_emitted {
                out.push(PaintCommand::PopClip);
            }
            report.lowered_square_gradients += 1;
            true
        }
        PaintBrush::HatchPattern {
            kind,
            fg,
            bg,
            spacing_pt,
            line_width_pt,
        } if !caps.hatch_patterns => {
            let clip_emitted = emit_clip_if_supported(&clip_shape, caps, out, report);
            emit_hatch_lines(bbox, *kind, *fg, *bg, *spacing_pt, *line_width_pt, out);
            if clip_emitted {
                out.push(PaintCommand::PopClip);
            }
            report.lowered_hatches += 1;
            true
        }
        PaintBrush::LinearGradient { stops, .. } | PaintBrush::RadialGradient { stops, .. }
            if !caps.gradients =>
        {
            let mid = sample_gradient_stops(stops, 0.5);
            out.push(PaintCommand::FillRect {
                rect: bbox,
                brush: PaintBrush::Solid(mid),
            });
            true
        }
        _ => false,
    }
}

fn emit_clip_if_supported(
    shape: &ClipShape,
    caps: &BackendCapabilities,
    out: &mut Vec<PaintCommand>,
    report: &mut LoweringReport,
) -> bool {
    if let Some(lowered) = lower_clip_shape(shape, caps, report) {
        out.push(PaintCommand::PushClip { shape: lowered });
        true
    } else {
        false
    }
}

fn emit_conical_wedges(
    cx: f64,
    cy: f64,
    radius: f64,
    start_angle_deg: f64,
    stops: &[GradientStop],
    wedges: usize,
    out: &mut Vec<PaintCommand>,
) {
    let start_rad = start_angle_deg.to_radians();
    let step = TAU / (wedges as f64);
    for i in 0..wedges {
        let t = (i as f64 + 0.5) / (wedges as f64);
        let color = sample_gradient_stops(stops, t);
        let a0 = start_rad + (i as f64) * step;
        // Slight angular overlap (0.5%) avoids hairline antialiasing seams between adjacent wedges.
        let path = VectorPath::from_arc(cx, cy, radius, radius, a0, step * 1.005, ArcMode::Pie);
        out.push(PaintCommand::FillPath {
            path,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(color),
        });
    }
}

fn emit_square_gradient_bands(
    rect: RectPx,
    stops: &[GradientStop],
    bands: usize,
    out: &mut Vec<PaintCommand>,
) {
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    // Paint outer-to-inner concentric rectangles so each inner band overlays cleanly.
    for i in (0..bands).rev() {
        let scale = (i as f64 + 1.0) / (bands as f64);
        let color = sample_gradient_stops(stops, scale);
        let w = rect.width * scale;
        let h = rect.height * scale;
        out.push(PaintCommand::FillRect {
            rect: crate::paint::rect_px(cx - w * 0.5, cy - h * 0.5, w, h),
            brush: PaintBrush::Solid(color),
        });
    }
}

fn emit_hatch_lines(
    bbox: RectPx,
    kind: HatchStyle,
    fg: PaintColor,
    bg: Option<PaintColor>,
    spacing_pt: f64,
    line_width_pt: f64,
    out: &mut Vec<PaintCommand>,
) {
    if let Some(bg_color) = bg {
        out.push(PaintCommand::FillRect {
            rect: bbox,
            brush: PaintBrush::Solid(bg_color),
        });
    }
    let pitch = (spacing_pt * (96.0 / 72.0)).max(2.0);
    let lw = (line_width_pt * (96.0 / 72.0)).max(0.5);
    let stroke = StrokeStyle::solid(lw);

    let emit_line = |x1: f64, y1: f64, x2: f64, y2: f64, out: &mut Vec<PaintCommand>| {
        out.push(PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke: stroke.clone(),
            color: fg,
            border_style: BorderLineStyle::Solid,
        });
    };

    let draw_horizontal = matches!(kind, HatchStyle::Horizontal | HatchStyle::Cross);
    let draw_vertical = matches!(kind, HatchStyle::Vertical | HatchStyle::Cross);
    let draw_slash = matches!(kind, HatchStyle::Slash | HatchStyle::CrossDiagonal);
    let draw_backslash = matches!(kind, HatchStyle::BackSlash | HatchStyle::CrossDiagonal);

    if draw_horizontal {
        let mut y = bbox.y;
        while y <= bbox.y + bbox.height + 0.5 {
            emit_line(bbox.x, y, bbox.x + bbox.width, y, out);
            y += pitch;
        }
    }
    if draw_vertical {
        let mut x = bbox.x;
        while x <= bbox.x + bbox.width + 0.5 {
            emit_line(x, bbox.y, x, bbox.y + bbox.height, out);
            x += pitch;
        }
    }
    let diag_span = bbox.width + bbox.height;
    if draw_slash {
        let mut d = 0.0;
        while d <= diag_span + 0.5 {
            emit_line(bbox.x + d, bbox.y, bbox.x, bbox.y + d, out);
            d += pitch;
        }
    }
    if draw_backslash {
        let mut d = -bbox.height;
        while d <= bbox.width + 0.5 {
            emit_line(
                bbox.x + d,
                bbox.y,
                bbox.x + d + bbox.height,
                bbox.y + bbox.height,
                out,
            );
            d += pitch;
        }
    }
}

/// Ensure every canonical [`PaintPlane`] variant is reachable by lowering tests.
#[allow(dead_code)]
const _PLANES_COUNT: usize = PaintPlane::ALL.len();

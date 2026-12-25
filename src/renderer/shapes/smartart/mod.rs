//! SmartArt / diagram layout engine & A* obstacle-avoiding orthogonal connector router (Wave 17).
//!
//! Modular architecture:
//! - [`hierarchy`]: Clean-room Reingold-Tilford O(N) tidy tree layout for Organizational Charts
//!   (top-down, left-right, assistant nodes, sibling & subtree contour separation, zero-overlap
//!   guarantee, orthogonal elbow connectors + rounded boxes emitted into `paint::SceneLayerTree`).
//! - [`process_cycle`]: Process diagrams (Chevron Flow, Stepped Process, Timeline with milestones)
//!   and Cycle/Radial diagrams (Circular Cycle with curved arrows, Radial Hub-and-Spoke, Gear/Ring Cycle).
//! - [`matrix_venn`]: Matrix (2×2 / 3×3 / Titled Matrix), Pyramid (Segmented / Inverted with exact
//!   trapezoid slicing), and 2/3/4-Set Venn Diagrams (translucent overlapping circles & intersection
//!   label placement).
//! - [`connectors_adv`]: A* Obstacle-Avoiding Orthogonal Connector Router over a sparse Hanan grid
//!   built from shape bounding boxes + margins, penalizing bends & crossings while guaranteeing
//!   obstacle-free Manhattan paths.

pub mod connectors_adv;
pub mod hierarchy;
pub mod matrix_venn;
pub mod process_cycle;

#[cfg(test)]
mod tests;

pub use connectors_adv::{
    HananGrid, PortSide, PortSpec, RoutedConnector, RouterConfig, build_hanan_grid,
    emit_routed_connector_commands, emit_routed_connectors_scene, polyline_intersects_any_obstacle,
    route_connectors_batch, route_orthogonal_astar, segment_intersects_rect_interior,
};
pub use hierarchy::{
    OrgChartConfig, OrgChartLayout, OrgConnector, OrgNode, OrgNodePlacement, OrgNodeRole,
    OrgOrientation, emit_org_chart_scene, layout_org_chart, render_org_chart_in_bounds,
    render_org_chart_to_scene,
};
pub use matrix_venn::{
    MatrixCell, MatrixCellPlacement, MatrixConfig, MatrixHeaderPlacement, MatrixKind, MatrixLayout,
    PyramidBand, PyramidBandPlacement, PyramidConfig, PyramidLayout, PyramidSizingMode,
    PyramidVariant, VennCirclePlacement, VennConfig, VennLayout, VennRegionLabel,
    VennRegionPlacement, VennSet, layout_matrix, layout_pyramid, layout_venn, point_in_venn_circle,
    render_matrix_to_scene, render_pyramid_to_scene, render_venn_to_scene, venn_membership_mask,
};
pub use process_cycle::{
    CycleArcConnector, CycleConfig, CycleLayout, CycleNode, CycleNodePlacement, GearRingConfig,
    GearRingLayout, GearSectorPlacement, ProcessConfig, ProcessItemPlacement, ProcessLayout,
    ProcessStep, RadialHubSpokeConfig, RadialLayout, RadialSpokePlacement, TimelineConfig,
    TimelineLayout, TimelineMilestone, TimelineMilestonePlacement, layout_chevron_flow,
    layout_circular_cycle, layout_gear_ring_cycle, layout_radial_hub_spoke, layout_stepped_process,
    layout_timeline, render_chevron_flow_to_scene, render_circular_cycle_to_scene,
    render_gear_ring_cycle_to_scene, render_radial_hub_spoke_to_scene,
    render_stepped_process_to_scene, render_timeline_to_scene,
};

use crate::paint::{
    BlendMode, FillRule, GroupMetadata, LayerNode, LineCap, LineJoin, PaintBrush, PaintColor,
    PaintCommand, PaintPlane, SceneLayerTree, SemanticRole, StrokeStyle, TextDecorations,
    VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Visual palette and typography configuration shared across all SmartArt diagram families.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartArtTheme {
    pub colors: Vec<PaintColor>,
    pub connector_color: PaintColor,
    pub connector_width: f64,
    pub border_color: PaintColor,
    pub border_width: f64,
    pub light_text_color: PaintColor,
    pub dark_text_color: PaintColor,
    pub font_family: String,
    pub font_size_px: f64,
    pub corner_radius: f64,
    pub padding_px: f64,
}

impl Default for SmartArtTheme {
    fn default() -> Self {
        Self::corporate()
    }
}

impl SmartArtTheme {
    /// Clean corporate blue/teal/slate palette.
    pub fn corporate() -> Self {
        Self {
            colors: vec![
                PaintColor::rgb(37, 99, 235),  // Royal Blue
                PaintColor::rgb(14, 116, 144), // Deep Cyan
                PaintColor::rgb(5, 150, 105),  // Emerald
                PaintColor::rgb(217, 119, 6),  // Warm Amber
                PaintColor::rgb(124, 58, 237), // Violet
                PaintColor::rgb(225, 29, 72),  // Rose
                PaintColor::rgb(71, 85, 105),  // Slate
            ],
            connector_color: PaintColor::rgb(71, 85, 105),
            connector_width: 1.75,
            border_color: PaintColor::WHITE,
            border_width: 1.25,
            light_text_color: PaintColor::WHITE,
            dark_text_color: PaintColor::rgb(15, 23, 42),
            font_family: "sans-serif".to_string(),
            font_size_px: 12.0,
            corner_radius: 8.0,
            padding_px: 16.0,
        }
    }

    /// High-contrast vibrant multi-hue palette suited for Venn and cycle diagrams.
    pub fn colorful() -> Self {
        Self {
            colors: vec![
                PaintColor::rgb(59, 130, 246), // Blue
                PaintColor::rgb(16, 185, 129), // Green
                PaintColor::rgb(245, 158, 11), // Amber
                PaintColor::rgb(239, 68, 68),  // Red
                PaintColor::rgb(139, 92, 246), // Purple
                PaintColor::rgb(236, 72, 153), // Pink
            ],
            ..Self::corporate()
        }
    }

    /// Tonal monochrome ramp derived from `base`.
    pub fn monochrome(base: PaintColor) -> Self {
        Self {
            colors: vec![
                base.darken(0.25),
                base,
                base.lighten(0.18),
                base.lighten(0.36),
                base.lighten(0.54),
            ],
            connector_color: base.darken(0.35),
            ..Self::corporate()
        }
    }

    /// Resolve palette color for `index` with safe wrap-around fallback.
    pub fn color_for_index(&self, index: usize) -> PaintColor {
        if self.colors.is_empty() {
            PaintColor::rgb(37, 99, 235)
        } else {
            self.colors[index % self.colors.len()]
        }
    }

    /// Pick light or dark text color based on relative perceived luminance of `bg`.
    pub fn contrasting_text_color(&self, bg: PaintColor) -> PaintColor {
        let luma = 0.2126 * (bg.r as f64) + 0.7152 * (bg.g as f64) + 0.0722 * (bg.b as f64);
        if luma > 156.0 {
            self.dark_text_color
        } else {
            self.light_text_color
        }
    }
}

/// Unified high-level SmartArt diagram descriptor for one-call scene rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SmartArtDiagram {
    OrgChart {
        root: OrgNode,
        #[serde(default)]
        config: OrgChartConfig,
    },
    ChevronFlow {
        steps: Vec<ProcessStep>,
        #[serde(default)]
        config: ProcessConfig,
    },
    SteppedProcess {
        steps: Vec<ProcessStep>,
        #[serde(default)]
        config: ProcessConfig,
    },
    Timeline {
        milestones: Vec<TimelineMilestone>,
        #[serde(default)]
        config: TimelineConfig,
    },
    CircularCycle {
        nodes: Vec<CycleNode>,
        #[serde(default)]
        config: CycleConfig,
    },
    RadialHubSpoke {
        hub: CycleNode,
        spokes: Vec<CycleNode>,
        #[serde(default)]
        config: RadialHubSpokeConfig,
    },
    GearRingCycle {
        nodes: Vec<CycleNode>,
        #[serde(default)]
        config: GearRingConfig,
    },
    Matrix {
        cells: Vec<MatrixCell>,
        #[serde(default)]
        config: MatrixConfig,
    },
    Pyramid {
        bands: Vec<PyramidBand>,
        #[serde(default)]
        config: PyramidConfig,
    },
    Venn {
        sets: Vec<VennSet>,
        #[serde(default)]
        region_labels: Vec<VennRegionLabel>,
        #[serde(default)]
        config: VennConfig,
    },
}

/// Render any [`SmartArtDiagram`] into a validated Paint IR v2 [`SceneLayerTree`].
pub fn render_smartart(
    diagram: &SmartArtDiagram,
    bounds: RectPx,
    theme: &SmartArtTheme,
) -> SceneLayerTree {
    match diagram {
        SmartArtDiagram::OrgChart { root, config } => {
            render_org_chart_in_bounds(root, config, bounds, theme)
        }
        SmartArtDiagram::ChevronFlow { steps, config } => {
            render_chevron_flow_to_scene(steps, bounds, config, theme).1
        }
        SmartArtDiagram::SteppedProcess { steps, config } => {
            render_stepped_process_to_scene(steps, bounds, config, theme).1
        }
        SmartArtDiagram::Timeline { milestones, config } => {
            render_timeline_to_scene(milestones, bounds, config, theme).1
        }
        SmartArtDiagram::CircularCycle { nodes, config } => {
            render_circular_cycle_to_scene(nodes, bounds, config, theme).1
        }
        SmartArtDiagram::RadialHubSpoke {
            hub,
            spokes,
            config,
        } => render_radial_hub_spoke_to_scene(hub, spokes, bounds, config, theme).1,
        SmartArtDiagram::GearRingCycle { nodes, config } => {
            render_gear_ring_cycle_to_scene(nodes, bounds, config, theme).1
        }
        SmartArtDiagram::Matrix { cells, config } => {
            render_matrix_to_scene(cells, bounds, config, theme).1
        }
        SmartArtDiagram::Pyramid { bands, config } => {
            render_pyramid_to_scene(bands, bounds, config, theme).1
        }
        SmartArtDiagram::Venn {
            sets,
            region_labels,
            config,
        } => render_venn_to_scene(sets, region_labels, bounds, config, theme).1,
    }
}

/// Construct a finite, non-negative `RectPx`.
pub(crate) fn safe_rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x: if x.is_finite() { x } else { 0.0 },
        y: if y.is_finite() { y } else { 0.0 },
        width: if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        },
        height: if height.is_finite() {
            height.max(0.0)
        } else {
            0.0
        },
    }
}

/// Check whether two rectangles overlap strictly by more than `eps` on both axes.
pub fn rects_overlap_strict(a: RectPx, b: RectPx, eps: f64) -> bool {
    let ax2 = a.x + a.width;
    let ay2 = a.y + a.height;
    let bx2 = b.x + b.width;
    let by2 = b.y + b.height;
    (a.x + eps < bx2) && (b.x + eps < ax2) && (a.y + eps < by2) && (b.y + eps < ay2)
}

/// Deterministic advance-width estimate in CSS pixels for centering diagram labels.
pub(crate) fn estimate_text_width_px(text: &str, font_size_px: f64) -> f64 {
    let fs = font_size_px.max(1.0);
    text.chars()
        .map(|ch| {
            if ch.is_ascii() {
                if ch == ' ' || ch == 'i' || ch == 'l' || ch == 'I' || ch == '.' || ch == ',' {
                    fs * 0.34
                } else if ch == 'W' || ch == 'M' || ch == 'm' || ch == 'w' {
                    fs * 0.78
                } else {
                    fs * 0.56
                }
            } else {
                fs * 0.96
            }
        })
        .sum()
}

/// Emit a filled + optionally stroked rounded rectangle into `out`.
pub(crate) fn emit_rounded_box(
    rect: RectPx,
    radius: f64,
    fill: PaintBrush,
    stroke: Option<(StrokeStyle, PaintColor)>,
    out: &mut Vec<PaintCommand>,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let r = radius.max(0.0).min(rect.width * 0.5).min(rect.height * 0.5);
    let path = VectorPath::from_rounded_rect(rect.x, rect.y, rect.width, rect.height, r, r);
    out.push(PaintCommand::FillPath {
        path: path.clone(),
        fill_rule: FillRule::NonZero,
        brush: fill,
    });
    if let Some((st, color)) = stroke
        && st.width > 0.0
    {
        out.push(PaintCommand::StrokePath {
            path,
            stroke: st,
            color,
        });
    }
}

/// Emit a crisp filled triangular arrowhead at `tip` pointing along `dir_unit`.
pub(crate) fn emit_arrowhead(
    tip: (f64, f64),
    dir_unit: (f64, f64),
    length: f64,
    half_width: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    let norm = dir_unit.0.hypot(dir_unit.1);
    if !norm.is_finite() || norm <= 1e-9 || length <= 0.0 || half_width <= 0.0 {
        return;
    }
    let ux = dir_unit.0 / norm;
    let uy = dir_unit.1 / norm;
    let nx = -uy;
    let ny = ux;
    let bx = tip.0 - ux * length;
    let by = tip.1 - uy * length;
    let p1 = (bx + nx * half_width, by + ny * half_width);
    let p2 = (bx - nx * half_width, by - ny * half_width);
    let path = VectorPath::from_polygon(&[tip, p1, p2], true);
    out.push(PaintCommand::FillPath {
        path,
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::solid(color),
    });
}

/// Emit centered single- or two-line label text inside `rect`, auto-fitting font size cleanly.
pub(crate) fn emit_centered_label(
    rect: RectPx,
    title: &str,
    subtitle: Option<&str>,
    theme: &SmartArtTheme,
    color: PaintColor,
    bold_title: bool,
    out: &mut Vec<PaintCommand>,
) {
    if title.is_empty() && subtitle.is_none_or(str::is_empty) {
        return;
    }
    let avail_w = (rect.width - 8.0).max(8.0);
    let avail_h = (rect.height - 6.0).max(8.0);
    let has_sub = subtitle.is_some_and(|s| !s.is_empty());

    let max_title_fs = (avail_h * if has_sub { 0.36 } else { 0.52 }).max(7.0);
    let mut title_fs = theme.font_size_px.clamp(7.0, max_title_fs);
    let raw_title_w = estimate_text_width_px(title, title_fs);
    if raw_title_w > avail_w && raw_title_w > 1e-6 {
        title_fs = (title_fs * (avail_w / raw_title_w)).clamp(6.5, title_fs.max(6.5));
    }
    let title_w = estimate_text_width_px(title, title_fs);

    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;

    if has_sub {
        let sub_text = subtitle.unwrap_or_default();
        let max_sub_fs = (avail_h * 0.30).max(6.0);
        let mut sub_fs = (title_fs * 0.82).clamp(6.0, max_sub_fs);
        let raw_sub_w = estimate_text_width_px(sub_text, sub_fs);
        if raw_sub_w > avail_w && raw_sub_w > 1e-6 {
            sub_fs = (sub_fs * (avail_w / raw_sub_w)).clamp(6.0, sub_fs.max(6.0));
        }
        let sub_w = estimate_text_width_px(sub_text, sub_fs);
        let gap = (title_fs * 0.25).max(2.0);
        let total_h = title_fs + gap + sub_fs;
        let top_y = cy - total_h * 0.5;
        let title_baseline = top_y + title_fs * 0.82;
        let sub_baseline = top_y + title_fs + gap + sub_fs * 0.82;

        if !title.is_empty() {
            out.push(make_draw_text(
                cx - title_w * 0.5,
                title_baseline,
                title,
                &theme.font_family,
                title_fs,
                bold_title,
                color,
                title_w,
            ));
        }
        out.push(make_draw_text(
            cx - sub_w * 0.5,
            sub_baseline,
            sub_text,
            &theme.font_family,
            sub_fs,
            false,
            color.with_alpha(220),
            sub_w,
        ));
    } else {
        let baseline = cy + title_fs * 0.34;
        out.push(make_draw_text(
            cx - title_w * 0.5,
            baseline,
            title,
            &theme.font_family,
            title_fs,
            bold_title,
            color,
            title_w,
        ));
    }
}

/// Emit a single-line centered text label at an explicit `(cx, cy)` center point.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_label_at_point(
    cx: f64,
    cy: f64,
    max_width: f64,
    text: &str,
    theme: &SmartArtTheme,
    color: PaintColor,
    bold: bool,
    out: &mut Vec<PaintCommand>,
) {
    if text.is_empty() {
        return;
    }
    let avail_w = max_width.max(12.0);
    let mut fs = theme.font_size_px.max(7.0);
    let raw_w = estimate_text_width_px(text, fs);
    if raw_w > avail_w && raw_w > 1e-6 {
        fs = (fs * (avail_w / raw_w)).clamp(6.5, fs.max(6.5));
    }
    let w = estimate_text_width_px(text, fs);
    out.push(make_draw_text(
        cx - w * 0.5,
        cy + fs * 0.34,
        text,
        &theme.font_family,
        fs,
        bold,
        color,
        w,
    ));
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_draw_text(
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    color: PaintColor,
    width_px: f64,
) -> PaintCommand {
    PaintCommand::DrawText {
        x: if x.is_finite() { x } else { 0.0 },
        y: if y.is_finite() { y } else { 0.0 },
        text: text.to_string(),
        font_family: font_family.to_string(),
        font_resource_id: None,
        font_size_px: font_size_px.max(1.0),
        bold,
        italic: false,
        color,
        width_px: width_px.max(0.0),
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

/// Create a default rounded-join stroke style for connectors.
pub(crate) fn connector_stroke_style(width: f64) -> StrokeStyle {
    StrokeStyle {
        width: width.max(0.5),
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    }
}

/// Wrap semantic SmartArt child layer nodes into a complete Paint IR v2 [`SceneLayerTree`].
pub(crate) fn wrap_into_scene(
    width_px: f64,
    height_px: f64,
    label: &str,
    children: Vec<LayerNode>,
) -> SceneLayerTree {
    let w = if width_px.is_finite() {
        width_px.max(1.0)
    } else {
        1.0
    };
    let h = if height_px.is_finite() {
        height_px.max(1.0)
    } else {
        1.0
    };
    let mut tree = SceneLayerTree::new(0, w, h);
    let root_group = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some(label.to_string()),
            ..GroupMetadata::default()
        }),
        children,
    };
    tree.push_node(PaintPlane::FlowContent, root_group);
    tree
}

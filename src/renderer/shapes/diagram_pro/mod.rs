//! Technical Diagram Auto-Layout Engine (`diagram_pro`, Wave 20).
//!
//! Clean-room, deterministic, `wasm32`-safe technical diagram layout and Paint IR v2
//! scene emission engine supporting six major diagram families:
//! - [`sugiyama_dag`]: Full 4-phase Sugiyama hierarchical layered DAG layout (feedback-arc
//!   cycle removal, longest-path & Coffman-Graham layer assignment with dummy nodes,
//!   Fenwick-tree exact crossing counting with Barycenter + Adjacent-Transpose minimization,
//!   and Brandes-Köpf O(V+E) 4-alignment median horizontal coordinate assignment).
//! - [`mindmap_fishbone`]: Balanced Left-Right & Radial Mindmap layout (subtree weight
//!   allocation, Karmarkar-Karp hemisphere balancing, tapered cubic Bezier branches,
//!   depth-graded branch palettes) plus Ishikawa Fishbone cause-and-effect diagram solver
//!   (central spine arrow, alternating upper/lower 60° ribs, non-overlapping horizontal twigs).
//! - [`swimlane_bpmn`]: Multi-lane Swimlane / BPMN container auto-sizer (horizontal &
//!   vertical lanes, dynamic lane breadth from intra-lane sub-layouts, cross-lane sequence
//!   & message flow corridor routing) plus UML 3-compartment class boxes (`Name / Attributes /
//!   Methods`) and relationship markers (inheritance, realization, composition, aggregation).
//! - [`force_routing`]: Deterministic fixed-seed Fruchterman-Reingold (with Barnes-Hut
//!   O(N log N) quadtree repulsion) & Kamada-Kawai stress-minimization force layout, plus
//!   multi-port slot allocation, force-directed edge bundling (FDEB), smooth cubic spline
//!   routing, and non-overlapping edge-label box placement.

pub mod force_routing;
pub mod mindmap_fishbone;
pub mod sugiyama_dag;
pub mod swimlane_bpmn;

#[cfg(test)]
mod tests;

pub use force_routing::{
    BarnesHutQuadTree, EdgeBundlingStats, EdgeRoutingConfig, ForceAlgorithm, ForceLayoutConfig,
    ForceLayoutResult, PortAssignment, SplitMix64, assign_multi_ports, bundle_edges_fdeb,
    layout_force_network, place_edge_labels, resolve_node_overlaps, route_diagram_edges,
};
pub use mindmap_fishbone::{
    FishboneConfig, FishboneResult, FishboneRib, FishboneSubTwig, FishboneTwig, MindmapConfig,
    MindmapResult, MindmapStyle, branch_color_for_depth, build_tapered_bezier_ribbon,
    layout_fishbone, layout_mindmap,
};
pub use sugiyama_dag::{
    AlignmentBalance, DummyNodeInfo, LayeringMethod, SugiyamaConfig, SugiyamaResult,
    brandes_kopf_coordinates, count_total_crossings, count_two_layer_crossings, layout_sugiyama,
    minimize_crossings, remove_cycles,
};
pub use swimlane_bpmn::{
    LaneOrientation, SwimlaneBpmnConfig, SwimlaneBpmnResult, UmlClassMetrics, layout_swimlane_bpmn,
    layout_uml_class_diagram, measure_uml_class_box,
};

use crate::paint::{
    BlendMode, BorderLineStyle, FillRule, GradientStop, GroupMetadata, LayerNode, LineCap,
    LineJoin, PaintBrush, PaintColor, PaintCommand, PaintPlane, PaintValidationReport,
    SceneLayerTree, SemanticRole, SpreadMode, StrokeStyle, TextDecorations, VectorPath,
    validate_scene_tree,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// High-level technical diagram family selecting the primary layout solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagramKind {
    #[default]
    Flowchart,
    UmlClass,
    BpmnSwimlane,
    Mindmap,
    Fishbone,
    ForceNetwork,
}

impl DiagramKind {
    pub const ALL: [Self; 6] = [
        Self::Flowchart,
        Self::UmlClass,
        Self::BpmnSwimlane,
        Self::Mindmap,
        Self::Fishbone,
        Self::ForceNetwork,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Flowchart => "flowchart",
            Self::UmlClass => "uml-class",
            Self::BpmnSwimlane => "bpmn-swimlane",
            Self::Mindmap => "mindmap",
            Self::Fishbone => "fishbone",
            Self::ForceNetwork => "force-network",
        }
    }
}

/// Primary flow axis for hierarchical and swimlane diagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayoutDirection {
    #[default]
    TopToBottom,
    BottomToTop,
    LeftToRight,
    RightToLeft,
}

impl LayoutDirection {
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::LeftToRight | Self::RightToLeft)
    }

    pub const fn is_reversed(self) -> bool {
        matches!(self, Self::BottomToTop | Self::RightToLeft)
    }
}

/// Visual geometry preset for a diagram vertex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeShapeKind {
    #[default]
    RoundedRect,
    Rectangle,
    Stadium,
    Diamond,
    Parallelogram,
    Hexagon,
    Cylinder,
    Circle,
    DoubleCircle,
    Document,
    Subroutine,
    UmlClassBox,
    BpmnEventStart,
    BpmnEventIntermediate,
    BpmnEventEnd,
    BpmnTask,
    BpmnGatewayExclusive,
    BpmnGatewayParallel,
    BpmnGatewayInclusive,
    MindmapRoot,
    MindmapBranch,
    FishboneHead,
    FishboneCategory,
}

impl NodeShapeKind {
    pub const fn is_bpmn_event(self) -> bool {
        matches!(
            self,
            Self::BpmnEventStart | Self::BpmnEventIntermediate | Self::BpmnEventEnd
        )
    }

    pub const fn is_bpmn_gateway(self) -> bool {
        matches!(
            self,
            Self::BpmnGatewayExclusive | Self::BpmnGatewayParallel | Self::BpmnGatewayInclusive
        )
    }

    pub const fn is_circular(self) -> bool {
        matches!(
            self,
            Self::Circle
                | Self::DoubleCircle
                | Self::BpmnEventStart
                | Self::BpmnEventIntermediate
                | Self::BpmnEventEnd
        )
    }
}

/// Stroke style applied to a diagram connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeStyleKind {
    #[default]
    Solid,
    Dashed,
    Dotted,
    Bold,
    Tapered,
}

/// Endpoint marker rendered at the head or tail of a diagram edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeArrowKind {
    None,
    OpenArrow,
    #[default]
    FilledArrow,
    /// UML inheritance / realization hollow triangle.
    HollowTriangle,
    /// UML composition filled diamond.
    FilledDiamond,
    /// UML aggregation hollow diamond.
    HollowDiamond,
    /// BPMN message-flow start circle.
    CircleDot,
    /// Cancellation / default-flow cross tick.
    Cross,
}

/// Routing geometry preference for a diagram edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeRouteStyle {
    #[default]
    Auto,
    Straight,
    Orthogonal,
    CubicSpline,
    Bundled,
}

/// Port attachment side on a node boundary.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum PortAnchor {
    #[default]
    Auto,
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
    Center,
}

/// UML 3-compartment class box details (`Name / Attributes / Methods`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UmlClassDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stereotype: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    #[serde(default)]
    pub is_abstract: bool,
    #[serde(default)]
    pub is_interface: bool,
}

impl UmlClassDetails {
    pub fn new(attributes: Vec<String>, methods: Vec<String>) -> Self {
        Self {
            stereotype: None,
            attributes,
            methods,
            is_abstract: false,
            is_interface: false,
        }
    }

    pub fn with_stereotype(mut self, stereotype: impl Into<String>) -> Self {
        self.stereotype = Some(stereotype.into());
        self
    }

    pub fn as_abstract(mut self) -> Self {
        self.is_abstract = true;
        if self.stereotype.is_none() {
            self.stereotype = Some("abstract".to_string());
        }
        self
    }

    pub fn as_interface(mut self) -> Self {
        self.is_interface = true;
        if self.stereotype.is_none() {
            self.stereotype = Some("interface".to_string());
        }
        self
    }
}

/// Input vertex in a [`DiagramGraph`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramNode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub shape: NodeShapeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uml: Option<UmlClassDetails>,
    #[serde(default = "default_unit_weight")]
    pub weight: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank_hint: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_pos: Option<(f64, f64)>,
}

fn default_unit_weight() -> f64 {
    1.0
}

impl DiagramNode {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            subtitle: None,
            shape: NodeShapeKind::RoundedRect,
            width: None,
            height: None,
            lane: None,
            group: None,
            fill_color: None,
            stroke_color: None,
            text_color: None,
            uml: None,
            weight: 1.0,
            rank_hint: None,
            pinned_pos: None,
        }
    }

    pub fn uml_class(
        id: impl Into<String>,
        name: impl Into<String>,
        attributes: Vec<String>,
        methods: Vec<String>,
    ) -> Self {
        Self::new(id, name)
            .with_shape(NodeShapeKind::UmlClassBox)
            .with_uml(UmlClassDetails::new(attributes, methods))
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_shape(mut self, shape: NodeShapeKind) -> Self {
        self.shape = shape;
        self
    }

    pub fn with_size(mut self, width: f64, height: f64) -> Self {
        self.width = Some(width.max(12.0));
        self.height = Some(height.max(12.0));
        self
    }

    pub fn with_lane(mut self, lane: impl Into<String>) -> Self {
        self.lane = Some(lane.into());
        self
    }

    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub fn with_colors(
        mut self,
        fill: Option<PaintColor>,
        stroke: Option<PaintColor>,
        text: Option<PaintColor>,
    ) -> Self {
        self.fill_color = fill;
        self.stroke_color = stroke;
        self.text_color = text;
        self
    }

    pub fn with_uml(mut self, uml: UmlClassDetails) -> Self {
        self.uml = Some(uml);
        self.shape = NodeShapeKind::UmlClassBox;
        self
    }

    pub fn with_weight(mut self, weight: f64) -> Self {
        self.weight = if weight.is_finite() {
            weight.max(0.1)
        } else {
            1.0
        };
        self
    }

    pub fn with_rank_hint(mut self, rank: usize) -> Self {
        self.rank_hint = Some(rank);
        self
    }

    pub fn with_pinned_pos(mut self, x: f64, y: f64) -> Self {
        if x.is_finite() && y.is_finite() {
            self.pinned_pos = Some((x, y));
        }
        self
    }
}

/// Directed (or visually undirected) relationship between two [`DiagramNode`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub style: EdgeStyleKind,
    #[serde(default = "default_start_arrow")]
    pub start_arrow: EdgeArrowKind,
    #[serde(default)]
    pub end_arrow: EdgeArrowKind,
    #[serde(default)]
    pub route: EdgeRouteStyle,
    #[serde(default)]
    pub source_port: PortAnchor,
    #[serde(default)]
    pub target_port: PortAnchor,
    #[serde(default = "default_unit_weight")]
    pub weight: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
    #[serde(default)]
    pub is_message_flow: bool,
}

fn default_start_arrow() -> EdgeArrowKind {
    EdgeArrowKind::None
}

impl DiagramEdge {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        let from_s = from.into();
        let to_s = to.into();
        let id = format!("{from_s}->{to_s}");
        Self {
            id,
            from: from_s,
            to: to_s,
            label: None,
            style: EdgeStyleKind::Solid,
            start_arrow: EdgeArrowKind::None,
            end_arrow: EdgeArrowKind::FilledArrow,
            route: EdgeRouteStyle::Auto,
            source_port: PortAnchor::Auto,
            target_port: PortAnchor::Auto,
            weight: 1.0,
            color: None,
            is_message_flow: false,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn with_style(mut self, style: EdgeStyleKind) -> Self {
        self.style = style;
        self
    }

    pub fn with_arrows(mut self, start: EdgeArrowKind, end: EdgeArrowKind) -> Self {
        self.start_arrow = start;
        self.end_arrow = end;
        self
    }

    pub fn with_route(mut self, route: EdgeRouteStyle) -> Self {
        self.route = route;
        self
    }

    pub fn with_ports(mut self, source: PortAnchor, target: PortAnchor) -> Self {
        self.source_port = source;
        self.target_port = target;
        self
    }

    pub fn with_weight(mut self, weight: f64) -> Self {
        self.weight = if weight.is_finite() {
            weight.max(0.1)
        } else {
            1.0
        };
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }

    /// Mark as a BPMN cross-lane message flow (dashed stroke with circle start + open arrow).
    pub fn as_message_flow(mut self) -> Self {
        self.is_message_flow = true;
        self.style = EdgeStyleKind::Dashed;
        self.start_arrow = EdgeArrowKind::CircleDot;
        self.end_arrow = EdgeArrowKind::OpenArrow;
        self
    }

    /// Convenience UML inheritance arrow (from subclass to superclass or parent-to-child).
    pub fn uml_inheritance(subclass: impl Into<String>, superclass: impl Into<String>) -> Self {
        Self::new(subclass, superclass)
            .with_style(EdgeStyleKind::Solid)
            .with_arrows(EdgeArrowKind::None, EdgeArrowKind::HollowTriangle)
    }

    /// Convenience UML interface realization arrow (dashed + hollow triangle).
    pub fn uml_realization(implementor: impl Into<String>, interface: impl Into<String>) -> Self {
        Self::new(implementor, interface)
            .with_style(EdgeStyleKind::Dashed)
            .with_arrows(EdgeArrowKind::None, EdgeArrowKind::HollowTriangle)
    }

    /// Convenience UML composition edge (filled diamond on owner side).
    pub fn uml_composition(owner: impl Into<String>, part: impl Into<String>) -> Self {
        Self::new(owner, part)
            .with_style(EdgeStyleKind::Solid)
            .with_arrows(EdgeArrowKind::FilledDiamond, EdgeArrowKind::OpenArrow)
    }

    /// Convenience UML aggregation edge (hollow diamond on container side).
    pub fn uml_aggregation(container: impl Into<String>, member: impl Into<String>) -> Self {
        Self::new(container, member)
            .with_style(EdgeStyleKind::Solid)
            .with_arrows(EdgeArrowKind::HollowDiamond, EdgeArrowKind::OpenArrow)
    }

    /// Convenience UML dependency edge (dashed + open arrow).
    pub fn uml_dependency(client: impl Into<String>, supplier: impl Into<String>) -> Self {
        Self::new(client, supplier)
            .with_style(EdgeStyleKind::Dashed)
            .with_arrows(EdgeArrowKind::None, EdgeArrowKind::OpenArrow)
    }
}

/// Explicit swimlane declaration (Department / Role / Pool) for BPMN & Swimlane diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwimlaneSpec {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
    #[serde(default)]
    pub min_breadth: f64,
    #[serde(default)]
    pub collapsed: bool,
}

impl SwimlaneSpec {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            color: None,
            min_breadth: 0.0,
            collapsed: false,
        }
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }

    pub fn with_min_breadth(mut self, min_breadth: f64) -> Self {
        self.min_breadth = min_breadth.max(0.0);
        self
    }
}

/// Complete input graph specification accepted by [`DiagramProEngine`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramGraph {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: DiagramKind,
    #[serde(default)]
    pub direction: LayoutDirection,
    #[serde(default)]
    pub nodes: Vec<DiagramNode>,
    #[serde(default)]
    pub edges: Vec<DiagramEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<SwimlaneSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
}

impl DiagramGraph {
    pub fn new(kind: DiagramKind) -> Self {
        Self {
            title: None,
            kind,
            direction: match kind {
                DiagramKind::BpmnSwimlane => LayoutDirection::LeftToRight,
                DiagramKind::Fishbone => LayoutDirection::LeftToRight,
                _ => LayoutDirection::TopToBottom,
            },
            nodes: Vec::new(),
            edges: Vec::new(),
            lanes: Vec::new(),
            root_id: None,
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn with_direction(mut self, direction: LayoutDirection) -> Self {
        self.direction = direction;
        self
    }

    pub fn with_root(mut self, root_id: impl Into<String>) -> Self {
        self.root_id = Some(root_id.into());
        self
    }

    pub fn add_node(&mut self, node: DiagramNode) -> &mut Self {
        self.nodes.push(node);
        self
    }

    pub fn add_edge(&mut self, edge: DiagramEdge) -> &mut Self {
        self.edges.push(edge);
        self
    }

    pub fn add_lane(&mut self, lane: SwimlaneSpec) -> &mut Self {
        self.lanes.push(lane);
        self
    }

    /// Deterministic mapping from node ID to slice index in `self.nodes`.
    pub fn node_index_map(&self) -> BTreeMap<&str, usize> {
        let mut map = BTreeMap::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            map.entry(node.id.as_str()).or_insert(idx);
        }
        map
    }

    /// Return connected component indices (undirected) in deterministic vertex order.
    pub fn connected_components(&self) -> Vec<Vec<usize>> {
        let n = self.nodes.len();
        if n == 0 {
            return Vec::new();
        }
        let idx_map = self.node_index_map();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        for e in &self.edges {
            if let (Some(&u), Some(&v)) = (idx_map.get(e.from.as_str()), idx_map.get(e.to.as_str()))
                && u != v
            {
                adj[u].push(v);
                adj[v].push(u);
            }
        }
        for neighbors in &mut adj {
            neighbors.sort_unstable();
            neighbors.dedup();
        }

        let mut visited = vec![false; n];
        let mut comps = Vec::new();
        for start in 0..n {
            if visited[start] {
                continue;
            }
            let mut comp = Vec::new();
            let mut q = VecDeque::new();
            visited[start] = true;
            q.push_back(start);
            while let Some(u) = q.pop_front() {
                comp.push(u);
                for &v in &adj[u] {
                    if !visited[v] {
                        visited[v] = true;
                        q.push_back(v);
                    }
                }
            }
            comp.sort_unstable();
            comps.push(comp);
        }
        comps
    }

    /// Validate structural integrity (duplicate node IDs, dangling edge references).
    pub fn validate_integrity(&self) -> Vec<String> {
        let mut issues = Vec::new();
        let mut seen = BTreeSet::new();
        for node in &self.nodes {
            if node.id.is_empty() {
                issues.push("node has empty id".to_string());
            } else if !seen.insert(node.id.as_str()) {
                issues.push(format!("duplicate node id '{}'", node.id));
            }
        }
        for edge in &self.edges {
            if !seen.contains(edge.from.as_str()) {
                issues.push(format!(
                    "edge '{}' references unknown source '{}'",
                    edge.id, edge.from
                ));
            }
            if !seen.contains(edge.to.as_str()) {
                issues.push(format!(
                    "edge '{}' references unknown target '{}'",
                    edge.id, edge.to
                ));
            }
        }
        issues
    }
}

/// Visual theme for technical diagrams emitted into `SceneLayerTree`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramTheme {
    pub background: PaintColor,
    pub node_fill: PaintColor,
    pub node_fill_accent: PaintColor,
    pub node_stroke: PaintColor,
    pub node_stroke_width: f64,
    pub text_primary: PaintColor,
    pub text_secondary: PaintColor,
    pub text_on_dark: PaintColor,
    pub edge_color: PaintColor,
    pub edge_width: f64,
    pub edge_label_bg: PaintColor,
    pub edge_label_border: PaintColor,
    pub shadow_color: PaintColor,
    pub lane_header_palette: Vec<PaintColor>,
    pub branch_palette: Vec<PaintColor>,
    pub uml_header_bg: PaintColor,
    pub uml_body_bg: PaintColor,
    pub uml_divider: PaintColor,
    pub fishbone_spine: PaintColor,
    pub fishbone_rib: PaintColor,
    pub font_family: String,
    pub mono_font_family: String,
    pub font_size_px: f64,
    pub title_font_size_px: f64,
    pub edge_label_font_size_px: f64,
    pub corner_radius: f64,
    pub arrow_length: f64,
    pub arrow_half_width: f64,
}

impl Default for DiagramTheme {
    fn default() -> Self {
        Self::technical_light()
    }
}

impl DiagramTheme {
    /// Crisp engineering light theme (slate/cobalt/emerald accents on clean white canvas).
    pub fn technical_light() -> Self {
        Self {
            background: PaintColor::WHITE,
            node_fill: PaintColor::rgb(248, 250, 252),
            node_fill_accent: PaintColor::rgb(37, 99, 235),
            node_stroke: PaintColor::rgb(51, 65, 85),
            node_stroke_width: 1.5,
            text_primary: PaintColor::rgb(15, 23, 42),
            text_secondary: PaintColor::rgb(71, 85, 105),
            text_on_dark: PaintColor::WHITE,
            edge_color: PaintColor::rgb(71, 85, 105),
            edge_width: 1.6,
            edge_label_bg: PaintColor::rgba(255, 255, 255, 238),
            edge_label_border: PaintColor::rgb(203, 213, 225),
            shadow_color: PaintColor::rgba(15, 23, 42, 28),
            lane_header_palette: vec![
                PaintColor::rgb(37, 99, 235),
                PaintColor::rgb(13, 148, 136),
                PaintColor::rgb(124, 58, 237),
                PaintColor::rgb(217, 119, 6),
                PaintColor::rgb(225, 29, 72),
                PaintColor::rgb(71, 85, 105),
            ],
            branch_palette: vec![
                PaintColor::rgb(37, 99, 235),
                PaintColor::rgb(16, 185, 129),
                PaintColor::rgb(245, 158, 11),
                PaintColor::rgb(239, 68, 68),
                PaintColor::rgb(139, 92, 246),
                PaintColor::rgb(6, 182, 212),
                PaintColor::rgb(236, 72, 153),
                PaintColor::rgb(132, 204, 22),
            ],
            uml_header_bg: PaintColor::rgb(226, 232, 240),
            uml_body_bg: PaintColor::WHITE,
            uml_divider: PaintColor::rgb(148, 163, 184),
            fishbone_spine: PaintColor::rgb(30, 41, 59),
            fishbone_rib: PaintColor::rgb(51, 65, 85),
            font_family: "sans-serif".to_string(),
            mono_font_family: "monospace".to_string(),
            font_size_px: 12.0,
            title_font_size_px: 16.0,
            edge_label_font_size_px: 10.5,
            corner_radius: 7.0,
            arrow_length: 10.0,
            arrow_half_width: 4.5,
        }
    }

    /// High-contrast CAD / architecture dark blueprint theme.
    pub fn blueprint_dark() -> Self {
        Self {
            background: PaintColor::rgb(15, 23, 42),
            node_fill: PaintColor::rgb(30, 41, 59),
            node_fill_accent: PaintColor::rgb(56, 189, 248),
            node_stroke: PaintColor::rgb(148, 163, 184),
            text_primary: PaintColor::rgb(241, 245, 249),
            text_secondary: PaintColor::rgb(148, 163, 184),
            edge_color: PaintColor::rgb(148, 163, 184),
            edge_label_bg: PaintColor::rgba(30, 41, 59, 235),
            edge_label_border: PaintColor::rgb(71, 85, 105),
            shadow_color: PaintColor::rgba(0, 0, 0, 72),
            uml_header_bg: PaintColor::rgb(51, 65, 85),
            uml_body_bg: PaintColor::rgb(30, 41, 59),
            uml_divider: PaintColor::rgb(100, 116, 139),
            fishbone_spine: PaintColor::rgb(226, 232, 240),
            fishbone_rib: PaintColor::rgb(148, 163, 184),
            ..Self::technical_light()
        }
    }

    /// Vibrant presentation theme tuned for mindmaps and cause-and-effect visuals.
    pub fn colorful_mindmap() -> Self {
        Self {
            node_fill_accent: PaintColor::rgb(79, 70, 229),
            branch_palette: vec![
                PaintColor::rgb(59, 130, 246),
                PaintColor::rgb(16, 185, 129),
                PaintColor::rgb(249, 115, 22),
                PaintColor::rgb(236, 72, 153),
                PaintColor::rgb(139, 92, 246),
                PaintColor::rgb(14, 165, 233),
                PaintColor::rgb(234, 179, 8),
                PaintColor::rgb(244, 63, 94),
            ],
            ..Self::technical_light()
        }
    }

    /// Choose crisp dark or light text color contrasting against `bg`.
    pub fn contrasting_text(&self, bg: PaintColor) -> PaintColor {
        let luma = 0.2126 * f64::from(bg.r) + 0.7152 * f64::from(bg.g) + 0.0722 * f64::from(bg.b);
        if luma > 152.0 {
            PaintColor::rgb(15, 23, 42)
        } else {
            self.text_on_dark
        }
    }

    /// Pick a branch color by cyclic index.
    pub fn branch_color(&self, index: usize) -> PaintColor {
        if self.branch_palette.is_empty() {
            self.node_fill_accent
        } else {
            self.branch_palette[index % self.branch_palette.len()]
        }
    }

    /// Pick a swimlane header accent color by cyclic index.
    pub fn lane_color(&self, index: usize) -> PaintColor {
        if self.lane_header_palette.is_empty() {
            self.node_fill_accent
        } else {
            self.lane_header_palette[index % self.lane_header_palette.len()]
        }
    }
}

/// Unified configuration for [`DiagramProEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramProConfig {
    pub theme: DiagramTheme,
    pub sugiyama: SugiyamaConfig,
    pub mindmap: MindmapConfig,
    pub fishbone: FishboneConfig,
    pub swimlane_bpmn: SwimlaneBpmnConfig,
    pub force: ForceLayoutConfig,
    pub routing: EdgeRoutingConfig,
    pub canvas_padding: f64,
    pub emit_background: bool,
    pub emit_shadows: bool,
    pub emit_title_banner: bool,
    pub emit_edge_labels: bool,
}

impl Default for DiagramProConfig {
    fn default() -> Self {
        Self {
            theme: DiagramTheme::default(),
            sugiyama: SugiyamaConfig::default(),
            mindmap: MindmapConfig::default(),
            fishbone: FishboneConfig::default(),
            swimlane_bpmn: SwimlaneBpmnConfig::default(),
            force: ForceLayoutConfig::default(),
            routing: EdgeRoutingConfig::default(),
            canvas_padding: 28.0,
            emit_background: true,
            emit_shadows: true,
            emit_title_banner: true,
            emit_edge_labels: true,
        }
    }
}

/// Explicit cubic Bezier curve segment `p0 -> (c1, c2) -> p3`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CubicSegment {
    pub p0: (f64, f64),
    pub c1: (f64, f64),
    pub c2: (f64, f64),
    pub p3: (f64, f64),
}

impl CubicSegment {
    pub fn eval(&self, t: f64) -> (f64, f64) {
        let t = t.clamp(0.0, 1.0);
        let mt = 1.0 - t;
        let mt2 = mt * mt;
        let t2 = t * t;
        let x = mt2 * mt * self.p0.0
            + 3.0 * mt2 * t * self.c1.0
            + 3.0 * mt * t2 * self.c2.0
            + t2 * t * self.p3.0;
        let y = mt2 * mt * self.p0.1
            + 3.0 * mt2 * t * self.c1.1
            + 3.0 * mt * t2 * self.c2.1
            + t2 * t * self.p3.1;
        (x, y)
    }

    pub fn tangent(&self, t: f64) -> (f64, f64) {
        let t = t.clamp(0.0, 1.0);
        let mt = 1.0 - t;
        let dx = 3.0 * mt * mt * (self.c1.0 - self.p0.0)
            + 6.0 * mt * t * (self.c2.0 - self.c1.0)
            + 3.0 * t * t * (self.p3.0 - self.c2.0);
        let dy = 3.0 * mt * mt * (self.c1.1 - self.p0.1)
            + 6.0 * mt * t * (self.c2.1 - self.c1.1)
            + 3.0 * t * t * (self.p3.1 - self.c2.1);
        (dx, dy)
    }

    pub fn approx_length(&self) -> f64 {
        let mut len = 0.0;
        let mut prev = self.p0;
        const STEPS: usize = 8;
        for i in 1..=STEPS {
            let p = self.eval(i as f64 / STEPS as f64);
            len += (p.0 - prev.0).hypot(p.1 - prev.1);
            prev = p;
        }
        len
    }

    pub fn is_finite(&self) -> bool {
        self.p0.0.is_finite()
            && self.p0.1.is_finite()
            && self.c1.0.is_finite()
            && self.c1.1.is_finite()
            && self.c2.0.is_finite()
            && self.c2.1.is_finite()
            && self.p3.0.is_finite()
            && self.p3.1.is_finite()
    }
}

/// Auxiliary diagram vector element (e.g., Ishikawa spine, tapered branch ribbon, divider).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuxiliaryGraphic {
    pub tag: String,
    pub path: VectorPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke: Option<(StrokeStyle, PaintColor)>,
    #[serde(default)]
    pub behind_nodes: bool,
}

/// Positioned vertex in a [`LaidOutDiagram`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaidOutNode {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub rect: RectPx,
    pub shape: NodeShapeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_in_layer: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane_id: Option<String>,
    #[serde(default)]
    pub depth: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub angle_rad: Option<f64>,
    pub fill: PaintColor,
    pub stroke: PaintColor,
    pub text_color: PaintColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uml: Option<UmlClassDetails>,
}

/// Routed connector in a [`LaidOutDiagram`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaidOutEdge {
    pub id: String,
    pub from: String,
    pub to: String,
    pub waypoints: Vec<(f64, f64)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cubic_segments: Vec<CubicSegment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_rect: Option<RectPx>,
    pub style: EdgeStyleKind,
    pub start_arrow: EdgeArrowKind,
    pub end_arrow: EdgeArrowKind,
    pub color: PaintColor,
    pub stroke_width: f64,
    #[serde(default)]
    pub reversed_in_dag: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taper_start_width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taper_end_width: Option<f64>,
    #[serde(default)]
    pub is_cross_lane: bool,
}

impl LaidOutEdge {
    /// Total polyline/curve length in pixels.
    pub fn geometric_length(&self) -> f64 {
        if !self.cubic_segments.is_empty() {
            self.cubic_segments
                .iter()
                .map(CubicSegment::approx_length)
                .sum()
        } else {
            self.waypoints
                .windows(2)
                .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
                .sum()
        }
    }

    /// Sample point and unit tangent along the routed edge at normalized parameter `t` in `[0, 1]`.
    pub fn sample_at(&self, t: f64) -> Option<((f64, f64), (f64, f64))> {
        let t = t.clamp(0.0, 1.0);
        if !self.cubic_segments.is_empty() {
            let lengths: Vec<f64> = self
                .cubic_segments
                .iter()
                .map(CubicSegment::approx_length)
                .collect();
            let total: f64 = lengths.iter().sum();
            if total <= 1e-9 {
                let seg = self.cubic_segments[0];
                return Some((seg.p0, (1.0, 0.0)));
            }
            let target = t * total;
            let mut acc = 0.0;
            for (seg, seg_len) in self.cubic_segments.iter().zip(lengths.iter()) {
                if acc + seg_len >= target || *seg_len <= 1e-9 {
                    let local_t = if *seg_len > 1e-9 {
                        ((target - acc) / seg_len).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let pt = seg.eval(local_t);
                    let tan = normalize_or_default(seg.tangent(local_t), (1.0, 0.0));
                    return Some((pt, tan));
                }
                acc += seg_len;
            }
            let last = *self.cubic_segments.last()?;
            return Some((last.p3, normalize_or_default(last.tangent(1.0), (1.0, 0.0))));
        }
        if self.waypoints.len() < 2 {
            return None;
        }
        let mut seg_lens = Vec::with_capacity(self.waypoints.len() - 1);
        let mut total = 0.0;
        for w in self.waypoints.windows(2) {
            let d = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
            seg_lens.push(d);
            total += d;
        }
        if total <= 1e-9 {
            return Some((self.waypoints[0], (1.0, 0.0)));
        }
        let target = t * total;
        let mut acc = 0.0;
        for (idx, &d) in seg_lens.iter().enumerate() {
            if acc + d >= target {
                let a = self.waypoints[idx];
                let b = self.waypoints[idx + 1];
                let local_t = if d > 1e-9 {
                    ((target - acc) / d).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let pt = (a.0 + (b.0 - a.0) * local_t, a.1 + (b.1 - a.1) * local_t);
                let tan = normalize_or_default((b.0 - a.0, b.1 - a.1), (1.0, 0.0));
                return Some((pt, tan));
            }
            acc += d;
        }
        let last_idx = self.waypoints.len() - 1;
        let a = self.waypoints[last_idx - 1];
        let b = self.waypoints[last_idx];
        Some((b, normalize_or_default((b.0 - a.0, b.1 - a.1), (1.0, 0.0))))
    }
}

/// Positioned swimlane container in a [`LaidOutDiagram`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaidOutLane {
    pub id: String,
    pub title: String,
    pub bounds: RectPx,
    pub header_rect: RectPx,
    pub body_rect: RectPx,
    pub header_color: PaintColor,
    pub body_tint: PaintColor,
    pub horizontal: bool,
    pub node_ids: Vec<String>,
}

/// Diagnostic & quality metrics collected during layout computation.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutMetrics {
    pub node_count: usize,
    pub edge_count: usize,
    pub crossing_count: usize,
    pub reversed_edge_count: usize,
    pub dummy_node_count: usize,
    pub layer_count: usize,
    pub overlap_count: usize,
    pub force_iterations: usize,
    pub final_energy: f64,
    pub total_edge_length: f64,
    pub straight_edge_ratio: f64,
}

/// Fully positioned technical diagram ready for inspection or Paint IR v2 emission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaidOutDiagram {
    pub kind: DiagramKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub bounds: RectPx,
    pub nodes: Vec<LaidOutNode>,
    pub edges: Vec<LaidOutEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lanes: Vec<LaidOutLane>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auxiliary_paths: Vec<AuxiliaryGraphic>,
    pub metrics: LayoutMetrics,
}

impl LaidOutDiagram {
    pub fn empty(kind: DiagramKind, title: Option<String>) -> Self {
        Self {
            kind,
            title,
            bounds: safe_rect(0.0, 0.0, 120.0, 80.0),
            nodes: Vec::new(),
            edges: Vec::new(),
            lanes: Vec::new(),
            auxiliary_paths: Vec::new(),
            metrics: LayoutMetrics::default(),
        }
    }

    pub fn node_by_id(&self, id: &str) -> Option<&LaidOutNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_rect(&self, id: &str) -> Option<RectPx> {
        self.node_by_id(id).map(|n| n.rect)
    }

    pub fn lane_by_id(&self, id: &str) -> Option<&LaidOutLane> {
        self.lanes.iter().find(|l| l.id == id)
    }

    /// Return all pairs of node IDs whose bounding rectangles overlap strictly by > `eps`.
    pub fn pairwise_node_overlaps(&self, eps: f64) -> Vec<(String, String)> {
        let mut overlaps = Vec::new();
        for i in 0..self.nodes.len() {
            for j in (i + 1)..self.nodes.len() {
                if rects_overlap_strict(self.nodes[i].rect, self.nodes[j].rect, eps) {
                    overlaps.push((self.nodes[i].id.clone(), self.nodes[j].id.clone()));
                }
            }
        }
        overlaps
    }

    /// Return true iff every node, lane, edge waypoint, cubic segment, and label rect is finite.
    pub fn all_coordinates_finite(&self) -> bool {
        let rect_ok = |r: RectPx| {
            r.x.is_finite()
                && r.y.is_finite()
                && r.width.is_finite()
                && r.height.is_finite()
                && r.width >= 0.0
                && r.height >= 0.0
        };
        if !rect_ok(self.bounds) {
            return false;
        }
        if !self.nodes.iter().all(|n| rect_ok(n.rect)) {
            return false;
        }
        if !self
            .lanes
            .iter()
            .all(|l| rect_ok(l.bounds) && rect_ok(l.header_rect) && rect_ok(l.body_rect))
        {
            return false;
        }
        if !self.edges.iter().all(|e| {
            e.waypoints
                .iter()
                .all(|&(x, y)| x.is_finite() && y.is_finite())
                && e.cubic_segments.iter().all(CubicSegment::is_finite)
                && e.label_rect.is_none_or(rect_ok)
        }) {
            return false;
        }
        self.auxiliary_paths.iter().all(|a| a.path.is_finite())
    }

    /// Translate the entire diagram by `(dx, dy)` and recompute canvas bounds with `padding`.
    pub fn translate_all(&mut self, dx: f64, dy: f64) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.bounds.x += dx;
        self.bounds.y += dy;
        for n in &mut self.nodes {
            n.rect.x += dx;
            n.rect.y += dy;
        }
        for l in &mut self.lanes {
            l.bounds.x += dx;
            l.bounds.y += dy;
            l.header_rect.x += dx;
            l.header_rect.y += dy;
            l.body_rect.x += dx;
            l.body_rect.y += dy;
        }
        for e in &mut self.edges {
            for p in &mut e.waypoints {
                p.0 += dx;
                p.1 += dy;
            }
            for seg in &mut e.cubic_segments {
                seg.p0.0 += dx;
                seg.p0.1 += dy;
                seg.c1.0 += dx;
                seg.c1.1 += dy;
                seg.c2.0 += dx;
                seg.c2.1 += dy;
                seg.p3.0 += dx;
                seg.p3.1 += dy;
            }
            if let Some(lr) = &mut e.label_rect {
                lr.x += dx;
                lr.y += dy;
            }
        }
        let m = crate::paint::Transform2D::translate(dx, dy);
        for aux in &mut self.auxiliary_paths {
            aux.path = aux.path.transform(&m);
        }
    }

    /// Normalize coordinates so content starts at `(padding, padding + title_offset)` and
    /// `self.bounds` tightly wraps all nodes, lanes, edges, and auxiliary paths.
    pub fn normalize_to_origin(&mut self, padding: f64, top_extra: f64) {
        let pad = padding.max(4.0);
        let mut bounds = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );

        fn include_pt(b: &mut (f64, f64, f64, f64), x: f64, y: f64) {
            if x.is_finite() && y.is_finite() {
                b.0 = b.0.min(x);
                b.1 = b.1.min(y);
                b.2 = b.2.max(x);
                b.3 = b.3.max(y);
            }
        }
        fn include_rect(b: &mut (f64, f64, f64, f64), r: RectPx) {
            include_pt(b, r.x, r.y);
            include_pt(b, r.x + r.width, r.y + r.height);
        }

        for n in &self.nodes {
            include_rect(&mut bounds, n.rect);
        }
        for l in &self.lanes {
            include_rect(&mut bounds, l.bounds);
        }
        for e in &self.edges {
            for &(x, y) in &e.waypoints {
                include_pt(&mut bounds, x, y);
            }
            for seg in &e.cubic_segments {
                include_pt(&mut bounds, seg.p0.0, seg.p0.1);
                include_pt(&mut bounds, seg.c1.0, seg.c1.1);
                include_pt(&mut bounds, seg.c2.0, seg.c2.1);
                include_pt(&mut bounds, seg.p3.0, seg.p3.1);
            }
            if let Some(lr) = e.label_rect {
                include_rect(&mut bounds, lr);
            }
        }
        for aux in &self.auxiliary_paths {
            if let Some(bb) = aux.path.bounding_box() {
                include_rect(&mut bounds, bb);
            }
        }
        let (min_x, min_y, max_x, max_y) = bounds;

        if !min_x.is_finite() || !min_y.is_finite() {
            self.bounds = safe_rect(0.0, 0.0, 2.0 * pad + 120.0, 2.0 * pad + top_extra + 60.0);
            return;
        }

        let dx = pad - min_x;
        let dy = pad + top_extra - min_y;
        self.translate_all(dx, dy);
        let width = ((max_x - min_x) + 2.0 * pad).max(120.0);
        let height = ((max_y - min_y) + 2.0 * pad + top_extra).max(80.0);
        self.bounds = safe_rect(0.0, 0.0, width, height);
    }

    /// Recompute aggregate metrics (`overlap_count`, `total_edge_length`, `straight_edge_ratio`).
    pub fn refresh_summary_metrics(&mut self) {
        self.metrics.node_count = self.nodes.len();
        self.metrics.edge_count = self.edges.len();
        self.metrics.overlap_count = self.pairwise_node_overlaps(1e-3).len();
        let mut total_len = 0.0;
        let mut straight_count = 0usize;
        for edge in &self.edges {
            total_len += edge.geometric_length();
            if is_edge_nearly_straight(edge) {
                straight_count += 1;
            }
        }
        self.metrics.total_edge_length = total_len;
        self.metrics.straight_edge_ratio = if self.edges.is_empty() {
            1.0
        } else {
            straight_count as f64 / self.edges.len() as f64
        };
    }
}

/// Top-level facade combining all layout solvers and Paint IR v2 scene emission.
#[derive(Debug, Clone, Default)]
pub struct DiagramProEngine {
    pub config: DiagramProConfig,
}

impl DiagramProEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config(config: DiagramProConfig) -> Self {
        Self { config }
    }

    /// Dispatch `graph` to the appropriate specialized layout engine and return a positioned
    /// [`LaidOutDiagram`] normalized to origin with non-overlapping edge labels.
    pub fn layout(&self, graph: &DiagramGraph) -> LaidOutDiagram {
        let mut diagram = match graph.kind {
            DiagramKind::Flowchart => {
                let mut cfg = self.config.sugiyama.clone();
                cfg.direction = graph.direction;
                cfg.canvas_padding = self.config.canvas_padding;
                layout_sugiyama(graph, &cfg, &self.config.theme).diagram
            }
            DiagramKind::UmlClass => {
                let mut cfg = self.config.swimlane_bpmn.clone();
                cfg.canvas_padding = self.config.canvas_padding;
                layout_uml_class_diagram(graph, &cfg, &self.config.theme)
            }
            DiagramKind::BpmnSwimlane => {
                let mut cfg = self.config.swimlane_bpmn.clone();
                cfg.canvas_padding = self.config.canvas_padding;
                cfg.orientation = if graph.direction.is_horizontal() {
                    LaneOrientation::Horizontal
                } else {
                    LaneOrientation::Vertical
                };
                layout_swimlane_bpmn(graph, &cfg, &self.config.theme).diagram
            }
            DiagramKind::Mindmap => {
                let mut cfg = self.config.mindmap.clone();
                cfg.canvas_padding = self.config.canvas_padding;
                layout_mindmap(graph, &cfg, &self.config.theme).diagram
            }
            DiagramKind::Fishbone => {
                let mut cfg = self.config.fishbone.clone();
                cfg.canvas_padding = self.config.canvas_padding;
                layout_fishbone(graph, &cfg, &self.config.theme).diagram
            }
            DiagramKind::ForceNetwork => {
                let mut cfg = self.config.force.clone();
                cfg.canvas_padding = self.config.canvas_padding;
                layout_force_network(graph, &cfg, &self.config.theme).diagram
            }
        };

        // Ensure edge labels are placed without overlapping nodes or other labels.
        if self.config.emit_edge_labels {
            let node_rects: Vec<RectPx> = diagram.nodes.iter().map(|n| n.rect).collect();
            place_edge_labels(&mut diagram.edges, &node_rects, &self.config.theme);
        }

        let title_banner_h = if self.config.emit_title_banner && diagram.title.is_some() {
            self.config.theme.title_font_size_px + 20.0
        } else {
            0.0
        };
        diagram.normalize_to_origin(self.config.canvas_padding, title_banner_h);
        diagram.refresh_summary_metrics();
        diagram
    }

    /// Emit a positioned [`LaidOutDiagram`] into a structured, validated Paint IR v2
    /// [`SceneLayerTree`].
    pub fn render_to_scene(&self, diagram: &LaidOutDiagram) -> SceneLayerTree {
        render_diagram_to_scene(diagram, &self.config)
    }

    /// One-shot layout + Paint IR v2 scene emission.
    pub fn layout_and_render(&self, graph: &DiagramGraph) -> (LaidOutDiagram, SceneLayerTree) {
        let diagram = self.layout(graph);
        let scene = self.render_to_scene(&diagram);
        (diagram, scene)
    }

    /// One-shot layout + Paint IR v2 scene emission + structural validation report.
    pub fn layout_and_render_validated(
        &self,
        graph: &DiagramGraph,
    ) -> (LaidOutDiagram, SceneLayerTree, PaintValidationReport) {
        let (diagram, scene) = self.layout_and_render(graph);
        let report = validate_scene_tree(&scene, None);
        (diagram, scene, report)
    }
}

/// Emit any [`LaidOutDiagram`] into a multi-layer Paint IR v2 [`SceneLayerTree`].
pub fn render_diagram_to_scene(
    diagram: &LaidOutDiagram,
    config: &DiagramProConfig,
) -> SceneLayerTree {
    let theme = &config.theme;
    let width = diagram.bounds.width.max(1.0);
    let height = diagram.bounds.height.max(1.0);
    let mut tree = SceneLayerTree::new(0, width, height);

    // 1. MasterBackground plane: canvas backdrop + swimlane containers.
    let mut bg_cmds = Vec::new();
    if config.emit_background {
        bg_cmds.push(PaintCommand::FillRect {
            rect: safe_rect(0.0, 0.0, width, height),
            brush: PaintBrush::solid(theme.background),
        });
    }
    if !bg_cmds.is_empty() {
        tree.push_node(
            PaintPlane::MasterBackground,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    label: Some("diagram-background".to_string()),
                    z_order: -100,
                    ..GroupMetadata::default()
                }),
                children: vec![LayerNode::leaf(bg_cmds)],
            },
        );
    }

    let mut flow_children: Vec<LayerNode> = Vec::new();

    // 2. Swimlanes (behind edges & nodes).
    if !diagram.lanes.is_empty() {
        let mut lane_cmds = Vec::new();
        for lane in &diagram.lanes {
            emit_swimlane_commands(lane, theme, &mut lane_cmds);
        }
        flow_children.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                label: Some("diagram-swimlanes".to_string()),
                z_order: 10,
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(lane_cmds)],
        });
    }

    // 3. Background auxiliary paths (e.g., fishbone spine/ribs, tapered mindmap branches).
    let mut aux_behind_cmds = Vec::new();
    let mut aux_front_cmds = Vec::new();
    for aux in &diagram.auxiliary_paths {
        let target = if aux.behind_nodes {
            &mut aux_behind_cmds
        } else {
            &mut aux_front_cmds
        };
        if let Some(fill) = aux.fill {
            target.push(PaintCommand::FillPath {
                path: aux.path.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(fill),
            });
        }
        if let Some((ref stroke, color)) = aux.stroke
            && stroke.width > 0.0
        {
            target.push(PaintCommand::StrokePath {
                path: aux.path.clone(),
                stroke: stroke.clone(),
                color,
            });
        }
    }
    if !aux_behind_cmds.is_empty() {
        flow_children.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                label: Some("diagram-auxiliary-back".to_string()),
                z_order: 20,
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(aux_behind_cmds)],
        });
    }

    // 4. Edges & arrowheads.
    if !diagram.edges.is_empty() {
        let mut edge_cmds = Vec::new();
        for edge in &diagram.edges {
            emit_edge_commands(edge, theme, false, &mut edge_cmds);
        }
        flow_children.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                label: Some("diagram-edges".to_string()),
                z_order: 30,
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(edge_cmds)],
        });
    }

    // 5. Nodes.
    if !diagram.nodes.is_empty() {
        let mut node_layers = Vec::with_capacity(diagram.nodes.len());
        for (idx, node) in diagram.nodes.iter().enumerate() {
            let mut cmds = Vec::new();
            emit_node_commands(node, theme, config.emit_shadows, &mut cmds);
            node_layers.push(LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    id: Some(node.id.clone()),
                    label: Some(node.label.clone()),
                    z_order: 40 + idx as i32,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(cmds)],
            });
        }
        flow_children.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                label: Some("diagram-nodes".to_string()),
                z_order: 40,
                ..GroupMetadata::default()
            }),
            children: node_layers,
        });
    }

    // 6. Foreground auxiliary paths + Edge label pills (above nodes/edges for clarity).
    if !aux_front_cmds.is_empty() {
        flow_children.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                label: Some("diagram-auxiliary-front".to_string()),
                z_order: 50,
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(aux_front_cmds)],
        });
    }

    if config.emit_edge_labels {
        let mut label_cmds = Vec::new();
        for edge in &diagram.edges {
            emit_edge_label_commands(edge, theme, &mut label_cmds);
        }
        if !label_cmds.is_empty() {
            flow_children.push(LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    label: Some("diagram-edge-labels".to_string()),
                    z_order: 60,
                    ..GroupMetadata::default()
                }),
                children: vec![LayerNode::leaf(label_cmds)],
            });
        }
    }

    // 7. Optional title banner.
    if config.emit_title_banner
        && let Some(ref title) = diagram.title
        && !title.is_empty()
    {
        let mut title_cmds = Vec::new();
        let fs = theme.title_font_size_px.max(10.0);
        let tw = estimate_text_width_px(title, fs);
        let x = ((width - tw) * 0.5).max(config.canvas_padding);
        let y = (config.canvas_padding * 0.5 + fs).max(fs + 4.0);
        title_cmds.push(make_draw_text(
            x,
            y,
            title,
            &theme.font_family,
            fs,
            true,
            false,
            theme.text_primary,
            tw,
        ));
        flow_children.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Header),
                label: Some("diagram-title".to_string()),
                z_order: 70,
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(title_cmds)],
        });
    }

    let root = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some(format!("diagram-pro-{}", diagram.kind.label())),
            ..GroupMetadata::default()
        }),
        children: flow_children,
    };
    tree.push_node(PaintPlane::FlowContent, root);
    tree
}

// ============================================================================
// Shared Geometry, Sizing & Paint Emission Utilities
// ============================================================================

/// Construct a finite, non-negative [`RectPx`].
pub fn safe_rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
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

/// Center coordinates `(cx, cy)` of `rect`.
#[inline]
pub fn rect_center(rect: RectPx) -> (f64, f64) {
    (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
}

/// Expand `rect` uniformly on all 4 sides by `margin`.
#[inline]
pub fn rect_expand(rect: RectPx, margin: f64) -> RectPx {
    safe_rect(
        rect.x - margin,
        rect.y - margin,
        rect.width + 2.0 * margin,
        rect.height + 2.0 * margin,
    )
}

/// Check whether two rectangles strictly overlap by more than `eps` on both axes.
#[inline]
pub fn rects_overlap_strict(a: RectPx, b: RectPx, eps: f64) -> bool {
    let ax2 = a.x + a.width;
    let ay2 = a.y + a.height;
    let bx2 = b.x + b.width;
    let by2 = b.y + b.height;
    (a.x + eps < bx2) && (b.x + eps < ax2) && (a.y + eps < by2) && (b.y + eps < ay2)
}

/// Normalize a 2D vector, falling back to `default` if zero or non-finite.
#[inline]
pub fn normalize_or_default(v: (f64, f64), default: (f64, f64)) -> (f64, f64) {
    let len = v.0.hypot(v.1);
    if len.is_finite() && len > 1e-9 {
        (v.0 / len, v.1 / len)
    } else {
        default
    }
}

/// Compute the intersection point of the ray from `rect` center toward `target` with `rect` border.
pub fn point_on_rect_border(rect: RectPx, target: (f64, f64)) -> (f64, f64) {
    let (cx, cy) = rect_center(rect);
    let dx = target.0 - cx;
    let dy = target.1 - cy;
    let hw = (rect.width * 0.5).max(1e-6);
    let hh = (rect.height * 0.5).max(1e-6);
    if dx.abs() <= 1e-9 && dy.abs() <= 1e-9 {
        return (cx + hw, cy);
    }
    let scale_x = if dx.abs() > 1e-9 {
        hw / dx.abs()
    } else {
        f64::INFINITY
    };
    let scale_y = if dy.abs() > 1e-9 {
        hh / dy.abs()
    } else {
        f64::INFINITY
    };
    let s = scale_x.min(scale_y);
    (cx + dx * s, cy + dy * s)
}

/// Compute the anchor coordinates and outward unit normal for a [`PortAnchor`] on `rect`
/// with optional fractional slot `slot_frac` in `[0.0, 1.0]` along the edge.
pub fn port_anchor_point(
    rect: RectPx,
    anchor: PortAnchor,
    slot_frac: f64,
    fallback_target: (f64, f64),
) -> ((f64, f64), (f64, f64)) {
    let frac = slot_frac.clamp(0.05, 0.95);
    let (cx, cy) = rect_center(rect);
    match anchor {
        PortAnchor::North => ((rect.x + rect.width * frac, rect.y), (0.0, -1.0)),
        PortAnchor::South => (
            (rect.x + rect.width * frac, rect.y + rect.height),
            (0.0, 1.0),
        ),
        PortAnchor::East => (
            (rect.x + rect.width, rect.y + rect.height * frac),
            (1.0, 0.0),
        ),
        PortAnchor::West => ((rect.x, rect.y + rect.height * frac), (-1.0, 0.0)),
        PortAnchor::NorthEast => (
            (rect.x + rect.width, rect.y),
            normalize_or_default((1.0, -1.0), (1.0, 0.0)),
        ),
        PortAnchor::NorthWest => (
            (rect.x, rect.y),
            normalize_or_default((-1.0, -1.0), (-1.0, 0.0)),
        ),
        PortAnchor::SouthEast => (
            (rect.x + rect.width, rect.y + rect.height),
            normalize_or_default((1.0, 1.0), (1.0, 0.0)),
        ),
        PortAnchor::SouthWest => (
            (rect.x, rect.y + rect.height),
            normalize_or_default((-1.0, 1.0), (-1.0, 0.0)),
        ),
        PortAnchor::Center => (
            (cx, cy),
            normalize_or_default((fallback_target.0 - cx, fallback_target.1 - cy), (1.0, 0.0)),
        ),
        PortAnchor::Auto => {
            let pt = point_on_rect_border(rect, fallback_target);
            let n = normalize_or_default((pt.0 - cx, pt.1 - cy), (1.0, 0.0));
            (pt, n)
        }
    }
}

/// Deterministic advance-width estimate in CSS pixels (CJK-aware, zero font-file I/O).
pub fn estimate_text_width_px(text: &str, font_size_px: f64) -> f64 {
    let fs = font_size_px.max(1.0);
    text.chars()
        .map(|ch| {
            if ch.is_ascii() {
                if matches!(
                    ch,
                    ' ' | 'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '!' | '|'
                ) {
                    fs * 0.34
                } else if matches!(ch, 'W' | 'M' | 'm' | 'w' | '@' | '%') {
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

/// Deterministically wrap `text` into lines that fit within `max_width_px`.
pub fn wrap_text_lines(text: &str, font_size_px: f64, max_width_px: f64) -> Vec<String> {
    let limit = max_width_px.max(font_size_px * 2.0);
    let mut lines = Vec::new();
    for raw_line in text.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if estimate_text_width_px(trimmed, font_size_px) <= limit {
            lines.push(trimmed.to_string());
            continue;
        }
        let mut current = String::new();
        for word in trimmed.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if !current.is_empty() && estimate_text_width_px(&candidate, font_size_px) > limit {
                lines.push(current);
                current = word.to_string();
            } else {
                current = candidate;
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() && !text.is_empty() {
        lines.push(text.to_string());
    }
    lines
}

/// Compute natural `(width, height)` for a [`DiagramNode`] when explicit dimensions are omitted.
pub fn auto_size_node(node: &DiagramNode, theme: &DiagramTheme) -> (f64, f64) {
    if let (Some(w), Some(h)) = (node.width, node.height) {
        return (w.max(24.0), h.max(20.0));
    }

    if node.shape == NodeShapeKind::UmlClassBox || node.uml.is_some() {
        let metrics = measure_uml_class_box(node, theme, 10.0, 16.0);
        return (
            node.width.unwrap_or(metrics.width).max(120.0),
            node.height.unwrap_or(metrics.height).max(60.0),
        );
    }

    if node.shape.is_bpmn_event() {
        let d = node.width.or(node.height).unwrap_or(42.0).max(28.0);
        return (d, d);
    }

    if node.shape.is_bpmn_gateway() {
        let d = node.width.or(node.height).unwrap_or(52.0).max(36.0);
        return (d, d);
    }

    let fs = theme.font_size_px.max(8.0);
    let title_w = estimate_text_width_px(&node.label, fs);
    let sub_w = node
        .subtitle
        .as_deref()
        .map_or(0.0, |s| estimate_text_width_px(s, fs * 0.84));
    let text_w = title_w.max(sub_w);
    let has_sub = node.subtitle.as_deref().is_some_and(|s| !s.is_empty());

    let (min_w, min_h, pad_x, pad_y) = match node.shape {
        NodeShapeKind::Circle | NodeShapeKind::DoubleCircle => {
            let diam = (text_w + 26.0).clamp(48.0, 120.0);
            return (node.width.unwrap_or(diam), node.height.unwrap_or(diam));
        }
        NodeShapeKind::Diamond => (116.0, 68.0, 44.0, 28.0),
        NodeShapeKind::Parallelogram | NodeShapeKind::Hexagon => (124.0, 48.0, 38.0, 20.0),
        NodeShapeKind::Cylinder => (116.0, 64.0, 28.0, 28.0),
        NodeShapeKind::MindmapRoot => (148.0, 54.0, 36.0, 24.0),
        NodeShapeKind::MindmapBranch => (108.0, 34.0, 24.0, 14.0),
        NodeShapeKind::FishboneHead => (148.0, 56.0, 30.0, 22.0),
        NodeShapeKind::FishboneCategory => (114.0, 34.0, 24.0, 14.0),
        _ => (112.0, 44.0, 28.0, 18.0),
    };

    let line_h = fs * 1.32;
    let content_h = if has_sub { line_h * 2.0 + 4.0 } else { line_h };
    let w = (text_w + pad_x).clamp(min_w, 260.0);
    let h = (content_h + pad_y).max(min_h);
    (node.width.unwrap_or(w), node.height.unwrap_or(h))
}

/// Build the outer [`VectorPath`] for any [`NodeShapeKind`] at `rect`.
pub fn build_node_shape_path(shape: NodeShapeKind, rect: RectPx, corner_radius: f64) -> VectorPath {
    let x = rect.x;
    let y = rect.y;
    let w = rect.width.max(1.0);
    let h = rect.height.max(1.0);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let r = corner_radius.max(0.0).min(w * 0.45).min(h * 0.45);

    match shape {
        NodeShapeKind::Rectangle | NodeShapeKind::UmlClassBox | NodeShapeKind::Subroutine => {
            VectorPath::from_rect(x, y, w, h)
        }
        NodeShapeKind::RoundedRect
        | NodeShapeKind::BpmnTask
        | NodeShapeKind::FishboneHead
        | NodeShapeKind::FishboneCategory => VectorPath::from_rounded_rect(x, y, w, h, r, r),
        NodeShapeKind::Stadium | NodeShapeKind::MindmapRoot | NodeShapeKind::MindmapBranch => {
            let pill_r = (h * 0.5).min(w * 0.5);
            VectorPath::from_rounded_rect(x, y, w, h, pill_r, pill_r)
        }
        NodeShapeKind::Diamond
        | NodeShapeKind::BpmnGatewayExclusive
        | NodeShapeKind::BpmnGatewayParallel
        | NodeShapeKind::BpmnGatewayInclusive => {
            VectorPath::from_polygon(&[(cx, y), (x + w, cy), (cx, y + h), (x, cy)], true)
        }
        NodeShapeKind::Parallelogram => {
            let skew = (w * 0.16).min(h * 0.45);
            VectorPath::from_polygon(
                &[(x + skew, y), (x + w, y), (x + w - skew, y + h), (x, y + h)],
                true,
            )
        }
        NodeShapeKind::Hexagon => {
            let cut = (w * 0.16).min(h * 0.5);
            VectorPath::from_polygon(
                &[
                    (x + cut, y),
                    (x + w - cut, y),
                    (x + w, cy),
                    (x + w - cut, y + h),
                    (x + cut, y + h),
                    (x, cy),
                ],
                true,
            )
        }
        NodeShapeKind::Circle
        | NodeShapeKind::DoubleCircle
        | NodeShapeKind::BpmnEventStart
        | NodeShapeKind::BpmnEventIntermediate
        | NodeShapeKind::BpmnEventEnd => VectorPath::from_ellipse(cx, cy, w * 0.5, h * 0.5),
        NodeShapeKind::Cylinder => {
            let ry = (h * 0.14).clamp(4.0, 14.0);
            let kx = (w * 0.5) * 0.552_284_749_830_793_6;
            let ky = ry * 0.552_284_749_830_793_6;
            let top_y = y + ry;
            let bot_y = y + h - ry;
            let mut p = VectorPath::with_capacity(10);
            p.move_to(x, top_y)
                .cubic_to(x, top_y - ky, cx - kx, y, cx, y)
                .cubic_to(cx + kx, y, x + w, top_y - ky, x + w, top_y)
                .line_to(x + w, bot_y)
                .cubic_to(x + w, bot_y + ky, cx + kx, y + h, cx, y + h)
                .cubic_to(cx - kx, y + h, x, bot_y + ky, x, bot_y)
                .close();
            p
        }
        NodeShapeKind::Document => {
            let wave_h = (h * 0.14).clamp(4.0, 14.0);
            let bot = y + h - wave_h;
            let mut p = VectorPath::with_capacity(8);
            p.move_to(x, y)
                .line_to(x + w, y)
                .line_to(x + w, bot)
                .cubic_to(
                    x + w * 0.75,
                    bot - wave_h * 1.4,
                    x + w * 0.5,
                    bot + wave_h * 1.6,
                    x + w * 0.25,
                    bot + wave_h * 0.4,
                )
                .cubic_to(
                    x + w * 0.12,
                    bot - wave_h * 0.3,
                    x + w * 0.04,
                    bot + wave_h * 0.2,
                    x,
                    bot,
                )
                .close();
            p
        }
    }
}

/// Emit Paint IR v2 commands for a single [`LaidOutNode`].
pub fn emit_node_commands(
    node: &LaidOutNode,
    theme: &DiagramTheme,
    emit_shadow: bool,
    out: &mut Vec<PaintCommand>,
) {
    let rect = node.rect;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }

    if node.shape == NodeShapeKind::UmlClassBox {
        emit_uml_class_box_commands(node, theme, emit_shadow, out);
        return;
    }

    let path = build_node_shape_path(node.shape, rect, theme.corner_radius);

    // Subtle soft-offset drop shadow.
    if emit_shadow {
        let shadow_path = path.transform(&crate::paint::Transform2D::translate(2.5, 3.0));
        out.push(PaintCommand::FillPath {
            path: shadow_path,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(theme.shadow_color),
        });
    }

    // Subtle top-to-bottom tint gradient for modern technical polish.
    let top_color = node.fill.lighten(0.08);
    let bot_color = node.fill.darken(0.04);
    let brush = PaintBrush::LinearGradient {
        x0: rect.x,
        y0: rect.y,
        x1: rect.x,
        y1: rect.y + rect.height,
        stops: vec![
            GradientStop::new(0.0, top_color),
            GradientStop::new(1.0, bot_color),
        ],
        spread: SpreadMode::Pad,
    };
    out.push(PaintCommand::FillPath {
        path: path.clone(),
        fill_rule: FillRule::NonZero,
        brush,
    });

    // Border stroke (BPMN End Event uses bold outer border).
    let border_w = match node.shape {
        NodeShapeKind::BpmnEventEnd => (theme.node_stroke_width * 2.2).max(3.0),
        NodeShapeKind::MindmapRoot | NodeShapeKind::FishboneHead => {
            (theme.node_stroke_width * 1.35).max(2.0)
        }
        _ => theme.node_stroke_width,
    };
    out.push(PaintCommand::StrokePath {
        path,
        stroke: StrokeStyle {
            width: border_w,
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(border_w)
        },
        color: node.stroke,
    });

    // Shape-specific interior adornments.
    let (cx, cy) = rect_center(rect);
    match node.shape {
        NodeShapeKind::DoubleCircle | NodeShapeKind::BpmnEventIntermediate => {
            let inset = 4.0_f64.min(rect.width * 0.15).min(rect.height * 0.15);
            let inner = VectorPath::from_ellipse(
                cx,
                cy,
                (rect.width * 0.5 - inset).max(2.0),
                (rect.height * 0.5 - inset).max(2.0),
            );
            out.push(PaintCommand::StrokePath {
                path: inner,
                stroke: StrokeStyle::solid(theme.node_stroke_width.max(1.0)),
                color: node.stroke,
            });
        }
        NodeShapeKind::Cylinder => {
            let ry = (rect.height * 0.14).clamp(4.0, 14.0);
            let kx = (rect.width * 0.5) * 0.552_284_749_830_793_6;
            let ky = ry * 0.552_284_749_830_793_6;
            let top_y = rect.y + ry;
            let mut lid = VectorPath::with_capacity(4);
            lid.move_to(rect.x, top_y)
                .cubic_to(rect.x, top_y + ky, cx - kx, top_y + ry, cx, top_y + ry)
                .cubic_to(
                    cx + kx,
                    top_y + ry,
                    rect.x + rect.width,
                    top_y + ky,
                    rect.x + rect.width,
                    top_y,
                );
            out.push(PaintCommand::StrokePath {
                path: lid,
                stroke: StrokeStyle::solid(theme.node_stroke_width),
                color: node.stroke,
            });
        }
        NodeShapeKind::Subroutine => {
            let bar = (rect.width * 0.1).clamp(6.0, 14.0);
            let st = StrokeStyle::solid(theme.node_stroke_width);
            out.push(PaintCommand::StrokeLine {
                x1: rect.x + bar,
                y1: rect.y,
                x2: rect.x + bar,
                y2: rect.y + rect.height,
                stroke: st.clone(),
                color: node.stroke,
                border_style: BorderLineStyle::Solid,
            });
            out.push(PaintCommand::StrokeLine {
                x1: rect.x + rect.width - bar,
                y1: rect.y,
                x2: rect.x + rect.width - bar,
                y2: rect.y + rect.height,
                stroke: st,
                color: node.stroke,
                border_style: BorderLineStyle::Solid,
            });
        }
        NodeShapeKind::BpmnGatewayExclusive => {
            let arm = (rect.width.min(rect.height) * 0.18).max(5.0);
            let st = StrokeStyle {
                width: 2.2,
                cap: LineCap::Round,
                join: LineJoin::Round,
                ..StrokeStyle::solid(2.2)
            };
            out.push(PaintCommand::StrokeLine {
                x1: cx - arm,
                y1: cy - arm,
                x2: cx + arm,
                y2: cy + arm,
                stroke: st.clone(),
                color: node.stroke,
                border_style: BorderLineStyle::Solid,
            });
            out.push(PaintCommand::StrokeLine {
                x1: cx + arm,
                y1: cy - arm,
                x2: cx - arm,
                y2: cy + arm,
                stroke: st,
                color: node.stroke,
                border_style: BorderLineStyle::Solid,
            });
        }
        NodeShapeKind::BpmnGatewayParallel => {
            let arm = (rect.width.min(rect.height) * 0.22).max(6.0);
            let st = StrokeStyle {
                width: 2.4,
                cap: LineCap::Round,
                join: LineJoin::Round,
                ..StrokeStyle::solid(2.4)
            };
            out.push(PaintCommand::StrokeLine {
                x1: cx - arm,
                y1: cy,
                x2: cx + arm,
                y2: cy,
                stroke: st.clone(),
                color: node.stroke,
                border_style: BorderLineStyle::Solid,
            });
            out.push(PaintCommand::StrokeLine {
                x1: cx,
                y1: cy - arm,
                x2: cx,
                y2: cy + arm,
                stroke: st,
                color: node.stroke,
                border_style: BorderLineStyle::Solid,
            });
        }
        NodeShapeKind::BpmnGatewayInclusive => {
            let rad = (rect.width.min(rect.height) * 0.2).max(5.5);
            let ring = VectorPath::from_ellipse(cx, cy, rad, rad);
            out.push(PaintCommand::StrokePath {
                path: ring,
                stroke: StrokeStyle::solid(2.4),
                color: node.stroke,
            });
        }
        _ => {}
    }

    // Label text (for BPMN events & gateways, place caption cleanly below if non-empty).
    if node.shape.is_bpmn_event() || node.shape.is_bpmn_gateway() {
        if !node.label.is_empty() {
            let fs = (theme.font_size_px * 0.85).max(8.5);
            let tw = estimate_text_width_px(&node.label, fs);
            out.push(make_draw_text(
                cx - tw * 0.5,
                rect.y + rect.height + fs + 3.0,
                &node.label,
                &theme.font_family,
                fs,
                false,
                false,
                theme.text_primary,
                tw,
            ));
        }
    } else {
        let label_rect = if node.shape == NodeShapeKind::Cylinder {
            safe_rect(
                rect.x + 6.0,
                rect.y + rect.height * 0.22,
                (rect.width - 12.0).max(8.0),
                (rect.height * 0.68).max(8.0),
            )
        } else {
            rect
        };
        emit_centered_node_label(
            label_rect,
            &node.label,
            node.subtitle.as_deref(),
            theme,
            node.text_color,
            matches!(
                node.shape,
                NodeShapeKind::MindmapRoot
                    | NodeShapeKind::FishboneHead
                    | NodeShapeKind::FishboneCategory
            ),
            out,
        );
    }
}

/// Emit a crisp 3-compartment UML class box (`Header / Attributes / Methods`).
pub fn emit_uml_class_box_commands(
    node: &LaidOutNode,
    theme: &DiagramTheme,
    emit_shadow: bool,
    out: &mut Vec<PaintCommand>,
) {
    let rect = node.rect;
    let details = node.uml.clone().unwrap_or_default();
    let pad = 10.0;
    let line_h = 16.0;
    let fs = theme.font_size_px.max(9.0);
    let member_fs = (fs * 0.88).max(8.5);

    let has_stereo = details.stereotype.as_deref().is_some_and(|s| !s.is_empty());
    let header_h = if has_stereo {
        line_h * 2.0 + pad
    } else {
        line_h + pad * 1.2
    };
    let attr_rows = details.attributes.len().max(1);
    let meth_rows = details.methods.len().max(1);
    let attr_h_natural = attr_rows as f64 * line_h + pad;
    let meth_h_natural = meth_rows as f64 * line_h + pad;
    let total_natural = header_h + attr_h_natural + meth_h_natural;
    let scale_y = if total_natural > 1e-6 {
        rect.height / total_natural
    } else {
        1.0
    };
    let h_header = (header_h * scale_y).max(20.0);
    let h_attr = (attr_h_natural * scale_y).max(16.0);
    let div1_y = rect.y + h_header;
    let div2_y = (div1_y + h_attr).min(rect.y + rect.height - 12.0);

    let outer_path =
        VectorPath::from_rounded_rect(rect.x, rect.y, rect.width, rect.height, 4.0, 4.0);
    if emit_shadow {
        let shadow_path = outer_path.transform(&crate::paint::Transform2D::translate(2.5, 3.0));
        out.push(PaintCommand::FillPath {
            path: shadow_path,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(theme.shadow_color),
        });
    }

    // Body background.
    out.push(PaintCommand::FillPath {
        path: outer_path.clone(),
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::solid(theme.uml_body_bg),
    });

    // Header compartment background.
    let header_rect = safe_rect(rect.x, rect.y, rect.width, h_header);
    out.push(PaintCommand::FillRect {
        rect: header_rect,
        brush: PaintBrush::solid(node.fill),
    });

    // Outer border + two horizontal compartment dividers.
    let border_st = StrokeStyle::solid(theme.node_stroke_width.max(1.2));
    out.push(PaintCommand::StrokePath {
        path: outer_path,
        stroke: border_st,
        color: node.stroke,
    });
    let div_st = StrokeStyle::solid(1.1);
    out.push(PaintCommand::StrokeLine {
        x1: rect.x,
        y1: div1_y,
        x2: rect.x + rect.width,
        y2: div1_y,
        stroke: div_st.clone(),
        color: theme.uml_divider,
        border_style: BorderLineStyle::Solid,
    });
    out.push(PaintCommand::StrokeLine {
        x1: rect.x,
        y1: div2_y,
        x2: rect.x + rect.width,
        y2: div2_y,
        stroke: div_st,
        color: theme.uml_divider,
        border_style: BorderLineStyle::Solid,
    });

    // Header text (stereotype + class name).
    let cx = rect.x + rect.width * 0.5;
    if let Some(ref stereo) = details.stereotype
        && !stereo.is_empty()
    {
        let st_label = format!("\u{00AB}{stereo}\u{00BB}");
        let st_fs = (fs * 0.80).max(8.0);
        let st_w = estimate_text_width_px(&st_label, st_fs);
        out.push(make_draw_text(
            cx - st_w * 0.5,
            rect.y + h_header * 0.36 + st_fs * 0.25,
            &st_label,
            &theme.font_family,
            st_fs,
            false,
            true,
            node.text_color,
            st_w,
        ));
        let name_w = estimate_text_width_px(&node.label, fs);
        out.push(make_draw_text(
            cx - name_w * 0.5,
            rect.y + h_header * 0.76 + fs * 0.22,
            &node.label,
            &theme.font_family,
            fs,
            true,
            details.is_abstract,
            node.text_color,
            name_w,
        ));
    } else {
        let name_w = estimate_text_width_px(&node.label, fs);
        out.push(make_draw_text(
            cx - name_w * 0.5,
            rect.y + h_header * 0.5 + fs * 0.34,
            &node.label,
            &theme.font_family,
            fs,
            true,
            details.is_abstract,
            node.text_color,
            name_w,
        ));
    }

    // Attributes compartment lines.
    let step_attr = if details.attributes.is_empty() {
        line_h * scale_y
    } else {
        (div2_y - div1_y - 6.0).max(line_h) / details.attributes.len() as f64
    };
    for (idx, attr) in details.attributes.iter().enumerate() {
        let y = div1_y + 4.0 + step_attr * (idx as f64 + 0.75);
        let w = estimate_text_width_px(attr, member_fs);
        out.push(make_draw_text(
            rect.x + pad,
            y,
            attr,
            &theme.mono_font_family,
            member_fs,
            false,
            false,
            theme.text_primary,
            w,
        ));
    }

    // Methods compartment lines.
    let meth_span = (rect.y + rect.height - div2_y - 6.0).max(line_h);
    let step_meth = if details.methods.is_empty() {
        line_h * scale_y
    } else {
        meth_span / details.methods.len() as f64
    };
    for (idx, meth) in details.methods.iter().enumerate() {
        let y = div2_y + 4.0 + step_meth * (idx as f64 + 0.75);
        let w = estimate_text_width_px(meth, member_fs);
        out.push(make_draw_text(
            rect.x + pad,
            y,
            meth,
            &theme.mono_font_family,
            member_fs,
            false,
            false,
            theme.text_primary,
            w,
        ));
    }
}

/// Emit Paint IR v2 commands for a [`LaidOutLane`] swimlane container.
pub fn emit_swimlane_commands(
    lane: &LaidOutLane,
    theme: &DiagramTheme,
    out: &mut Vec<PaintCommand>,
) {
    // Lane body background.
    out.push(PaintCommand::FillRect {
        rect: lane.body_rect,
        brush: PaintBrush::solid(lane.body_tint),
    });

    // Lane header bar.
    out.push(PaintCommand::FillRect {
        rect: lane.header_rect,
        brush: PaintBrush::solid(lane.header_color),
    });

    // Outer border & header separator.
    let border_st = StrokeStyle::solid(1.25);
    out.push(PaintCommand::StrokeRect {
        rect: lane.bounds,
        stroke: border_st.clone(),
        color: lane.header_color.darken(0.25),
    });
    if lane.horizontal {
        let sep_x = lane.header_rect.x + lane.header_rect.width;
        out.push(PaintCommand::StrokeLine {
            x1: sep_x,
            y1: lane.bounds.y,
            x2: sep_x,
            y2: lane.bounds.y + lane.bounds.height,
            stroke: border_st,
            color: lane.header_color.darken(0.25),
            border_style: BorderLineStyle::Solid,
        });
    } else {
        let sep_y = lane.header_rect.y + lane.header_rect.height;
        out.push(PaintCommand::StrokeLine {
            x1: lane.bounds.x,
            y1: sep_y,
            x2: lane.bounds.x + lane.bounds.width,
            y2: sep_y,
            stroke: border_st,
            color: lane.header_color.darken(0.25),
            border_style: BorderLineStyle::Solid,
        });
    }

    // Header title text.
    let text_color = theme.contrasting_text(lane.header_color);
    let (hcx, hcy) = rect_center(lane.header_rect);
    let fs = theme.font_size_px.clamp(9.0, 13.0);
    let tw = estimate_text_width_px(&lane.title, fs);
    if lane.horizontal {
        let deco = TextDecorations {
            rotated: Some(crate::paint::RotatedText {
                angle_deg: -90.0,
                pivot_x: hcx,
                pivot_y: hcy,
            }),
            ..TextDecorations::default()
        };
        out.push(PaintCommand::DrawText {
            x: hcx - tw * 0.5,
            y: hcy + fs * 0.34,
            text: lane.title.clone(),
            font_family: theme.font_family.clone(),
            font_resource_id: None,
            font_size_px: fs,
            bold: true,
            italic: false,
            color: text_color,
            width_px: tw.max(0.0),
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(deco),
            source_id: None,
            editor_only: false,
        });
    } else {
        emit_centered_node_label(
            lane.header_rect,
            &lane.title,
            None,
            theme,
            text_color,
            true,
            out,
        );
    }
}

/// Emit vector stroke + endpoint markers for a [`LaidOutEdge`].
pub fn emit_edge_commands(
    edge: &LaidOutEdge,
    theme: &DiagramTheme,
    include_label: bool,
    out: &mut Vec<PaintCommand>,
) {
    // Tapered Bezier ribbon (mindmaps).
    if edge.style == EdgeStyleKind::Tapered
        && let (Some(w0), Some(w1)) = (edge.taper_start_width, edge.taper_end_width)
        && !edge.cubic_segments.is_empty()
    {
        let total_segs = edge.cubic_segments.len();
        for (i, seg) in edge.cubic_segments.iter().enumerate() {
            let t0 = i as f64 / total_segs as f64;
            let t1 = (i + 1) as f64 / total_segs as f64;
            let sw0 = w0 + (w1 - w0) * t0;
            let sw1 = w0 + (w1 - w0) * t1;
            let ribbon = build_tapered_bezier_ribbon(*seg, sw0, sw1, 12);
            if !ribbon.is_empty() {
                out.push(PaintCommand::FillPath {
                    path: ribbon,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::solid(edge.color),
                });
            }
        }
        if include_label {
            emit_edge_label_commands(edge, theme, out);
        }
        return;
    }

    let path = edge_to_vector_path(edge);
    if path.is_empty() {
        return;
    }

    let width = match edge.style {
        EdgeStyleKind::Bold => (edge.stroke_width * 1.6).max(2.6),
        _ => edge.stroke_width.max(0.75),
    };
    let stroke = match edge.style {
        EdgeStyleKind::Dashed => StrokeStyle {
            width,
            dash_array: vec![6.0, 4.0],
            dash_offset: 0.0,
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: 4.0,
        },
        EdgeStyleKind::Dotted => StrokeStyle {
            width,
            dash_array: vec![2.0, 3.5],
            dash_offset: 0.0,
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: 4.0,
        },
        _ => StrokeStyle {
            width,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: 4.0,
        },
    };
    out.push(PaintCommand::StrokePath {
        path,
        stroke,
        color: edge.color,
    });

    // Endpoint markers.
    if edge.start_arrow != EdgeArrowKind::None
        && let Some((tip, tan)) = edge_start_tip_and_dir(edge)
    {
        emit_edge_marker(
            tip,
            (-tan.0, -tan.1),
            edge.start_arrow,
            theme.arrow_length,
            theme.arrow_half_width,
            edge.color,
            theme.background,
            out,
        );
    }
    if edge.end_arrow != EdgeArrowKind::None
        && let Some((tip, tan)) = edge_end_tip_and_dir(edge)
    {
        emit_edge_marker(
            tip,
            tan,
            edge.end_arrow,
            theme.arrow_length,
            theme.arrow_half_width,
            edge.color,
            theme.background,
            out,
        );
    }

    if include_label {
        emit_edge_label_commands(edge, theme, out);
    }
}

/// Emit pill background + centered text for an edge's label if present.
pub fn emit_edge_label_commands(
    edge: &LaidOutEdge,
    theme: &DiagramTheme,
    out: &mut Vec<PaintCommand>,
) {
    let Some(ref label) = edge.label else {
        return;
    };
    if label.is_empty() {
        return;
    }
    let rect = match edge.label_rect {
        Some(r) => r,
        None => {
            let Some((mid, _)) = edge.sample_at(0.5) else {
                return;
            };
            let fs = theme.edge_label_font_size_px.max(8.0);
            let w = estimate_text_width_px(label, fs) + 10.0;
            let h = fs + 6.0;
            safe_rect(mid.0 - w * 0.5, mid.1 - h * 0.5, w, h)
        }
    };

    let pill = VectorPath::from_rounded_rect(rect.x, rect.y, rect.width, rect.height, 4.0, 4.0);
    out.push(PaintCommand::FillPath {
        path: pill.clone(),
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::solid(theme.edge_label_bg),
    });
    out.push(PaintCommand::StrokePath {
        path: pill,
        stroke: StrokeStyle::solid(0.85),
        color: theme.edge_label_border,
    });

    let fs = theme.edge_label_font_size_px.max(8.0);
    let tw = estimate_text_width_px(label, fs);
    let (cx, cy) = rect_center(rect);
    out.push(make_draw_text(
        cx - tw * 0.5,
        cy + fs * 0.34,
        label,
        &theme.font_family,
        fs,
        false,
        false,
        theme.text_primary,
        tw,
    ));
}

/// Convert a [`LaidOutEdge`] into a [`VectorPath`].
pub fn edge_to_vector_path(edge: &LaidOutEdge) -> VectorPath {
    if !edge.cubic_segments.is_empty() {
        let mut p = VectorPath::with_capacity(edge.cubic_segments.len() + 1);
        p.move_to(edge.cubic_segments[0].p0.0, edge.cubic_segments[0].p0.1);
        for seg in &edge.cubic_segments {
            p.cubic_to(seg.c1.0, seg.c1.1, seg.c2.0, seg.c2.1, seg.p3.0, seg.p3.1);
        }
        return p;
    }
    VectorPath::from_polygon(&edge.waypoints, false)
}

/// Emit any of the 8 [`EdgeArrowKind`] endpoint markers at `tip` pointing along `dir`.
#[allow(clippy::too_many_arguments)]
pub fn emit_edge_marker(
    tip: (f64, f64),
    dir: (f64, f64),
    kind: EdgeArrowKind,
    length: f64,
    half_width: f64,
    stroke_color: PaintColor,
    hollow_fill: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if kind == EdgeArrowKind::None {
        return;
    }
    let norm = dir.0.hypot(dir.1);
    if !norm.is_finite() || norm <= 1e-9 || length <= 0.0 || half_width <= 0.0 {
        return;
    }
    let ux = dir.0 / norm;
    let uy = dir.1 / norm;
    let nx = -uy;
    let ny = ux;
    let bx = tip.0 - ux * length;
    let by = tip.1 - uy * length;
    let p1 = (bx + nx * half_width, by + ny * half_width);
    let p2 = (bx - nx * half_width, by - ny * half_width);

    match kind {
        EdgeArrowKind::None => {}
        EdgeArrowKind::FilledArrow => {
            let tri = VectorPath::from_polygon(&[tip, p1, p2], true);
            out.push(PaintCommand::FillPath {
                path: tri,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(stroke_color),
            });
        }
        EdgeArrowKind::OpenArrow => {
            let chevron = VectorPath::from_polygon(&[p1, tip, p2], false);
            out.push(PaintCommand::StrokePath {
                path: chevron,
                stroke: StrokeStyle {
                    width: 1.6,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(1.6)
                },
                color: stroke_color,
            });
        }
        EdgeArrowKind::HollowTriangle => {
            let tri = VectorPath::from_polygon(&[tip, p1, p2], true);
            out.push(PaintCommand::FillPath {
                path: tri.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(hollow_fill),
            });
            out.push(PaintCommand::StrokePath {
                path: tri,
                stroke: StrokeStyle {
                    width: 1.5,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(1.5)
                },
                color: stroke_color,
            });
        }
        EdgeArrowKind::FilledDiamond | EdgeArrowKind::HollowDiamond => {
            let mid = (tip.0 - ux * (length * 0.65), tip.1 - uy * (length * 0.65));
            let tail = (tip.0 - ux * (length * 1.3), tip.1 - uy * (length * 1.3));
            let side_w = half_width * 0.9;
            let d1 = (mid.0 + nx * side_w, mid.1 + ny * side_w);
            let d2 = (mid.0 - nx * side_w, mid.1 - ny * side_w);
            let diamond = VectorPath::from_polygon(&[tip, d1, tail, d2], true);
            let fill = if kind == EdgeArrowKind::FilledDiamond {
                stroke_color
            } else {
                hollow_fill
            };
            out.push(PaintCommand::FillPath {
                path: diamond.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(fill),
            });
            out.push(PaintCommand::StrokePath {
                path: diamond,
                stroke: StrokeStyle::solid(1.4),
                color: stroke_color,
            });
        }
        EdgeArrowKind::CircleDot => {
            let rad = (half_width * 0.85).max(3.0);
            let center = (tip.0 - ux * rad, tip.1 - uy * rad);
            let circle = VectorPath::from_ellipse(center.0, center.1, rad, rad);
            out.push(PaintCommand::FillPath {
                path: circle.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(hollow_fill),
            });
            out.push(PaintCommand::StrokePath {
                path: circle,
                stroke: StrokeStyle::solid(1.5),
                color: stroke_color,
            });
        }
        EdgeArrowKind::Cross => {
            let mid = (tip.0 - ux * (length * 0.55), tip.1 - uy * (length * 0.55));
            let arm = half_width * 0.9;
            let st = StrokeStyle::solid(1.6);
            out.push(PaintCommand::StrokeLine {
                x1: mid.0 + nx * arm,
                y1: mid.1 + ny * arm,
                x2: mid.0 - nx * arm,
                y2: mid.1 - ny * arm,
                stroke: st,
                color: stroke_color,
                border_style: BorderLineStyle::Solid,
            });
        }
    }
}

/// Emit centered single- or two-line label text inside `rect`, auto-fitting font size cleanly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_centered_node_label(
    rect: RectPx,
    title: &str,
    subtitle: Option<&str>,
    theme: &DiagramTheme,
    color: PaintColor,
    bold_title: bool,
    out: &mut Vec<PaintCommand>,
) {
    if title.is_empty() && subtitle.is_none_or(str::is_empty) {
        return;
    }
    let avail_w = (rect.width - 10.0).max(8.0);
    let avail_h = (rect.height - 6.0).max(8.0);
    let has_sub = subtitle.is_some_and(|s| !s.is_empty());

    let max_title_fs = (avail_h * if has_sub { 0.36 } else { 0.52 }).max(7.0);
    let mut title_fs = theme.font_size_px.clamp(7.0, max_title_fs);
    let raw_w = estimate_text_width_px(title, title_fs);
    if raw_w > avail_w && raw_w > 1e-6 {
        title_fs = (title_fs * (avail_w / raw_w)).clamp(6.5, title_fs.max(6.5));
    }
    let title_w = estimate_text_width_px(title, title_fs);
    let (cx, cy) = rect_center(rect);

    if has_sub {
        let sub = subtitle.unwrap_or_default();
        let max_sub_fs = (avail_h * 0.30).max(6.0);
        let mut sub_fs = (title_fs * 0.82).clamp(6.0, max_sub_fs);
        let raw_sub_w = estimate_text_width_px(sub, sub_fs);
        if raw_sub_w > avail_w && raw_sub_w > 1e-6 {
            sub_fs = (sub_fs * (avail_w / raw_sub_w)).clamp(6.0, sub_fs.max(6.0));
        }
        let sub_w = estimate_text_width_px(sub, sub_fs);
        let gap = (title_fs * 0.24).max(2.0);
        let total_h = title_fs + gap + sub_fs;
        let top_y = cy - total_h * 0.5;
        if !title.is_empty() {
            out.push(make_draw_text(
                cx - title_w * 0.5,
                top_y + title_fs * 0.82,
                title,
                &theme.font_family,
                title_fs,
                bold_title,
                false,
                color,
                title_w,
            ));
        }
        out.push(make_draw_text(
            cx - sub_w * 0.5,
            top_y + title_fs + gap + sub_fs * 0.82,
            sub,
            &theme.font_family,
            sub_fs,
            false,
            false,
            color.with_alpha(220),
            sub_w,
        ));
    } else {
        out.push(make_draw_text(
            cx - title_w * 0.5,
            cy + title_fs * 0.34,
            title,
            &theme.font_family,
            title_fs,
            bold_title,
            false,
            color,
            title_w,
        ));
    }
}

/// Construct a clean, finite `PaintCommand::DrawText`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn make_draw_text(
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    color: PaintColor,
    width_px: f64,
) -> PaintCommand {
    PaintCommand::DrawText {
        x: if x.is_finite() { x } else { 0.0 },
        y: if y.is_finite() { y } else { 0.0 },
        text: text.to_string(),
        font_family: font_family.to_string(),
        font_resource_id: None,
        font_size_px: if font_size_px.is_finite() {
            font_size_px.max(1.0)
        } else {
            10.0
        },
        bold,
        italic,
        color,
        width_px: if width_px.is_finite() {
            width_px.max(0.0)
        } else {
            0.0
        },
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

/// Convert a polyline `points` into smooth C1 Catmull-Rom cubic Bezier segments.
pub fn polyline_to_smooth_cubics(points: &[(f64, f64)], tension: f64) -> Vec<CubicSegment> {
    if points.len() < 2 {
        return Vec::new();
    }
    let alpha = tension.clamp(0.0, 1.0);
    if points.len() == 2 {
        let p0 = points[0];
        let p3 = points[1];
        let c1 = (p0.0 + (p3.0 - p0.0) / 3.0, p0.1 + (p3.1 - p0.1) / 3.0);
        let c2 = (
            p0.0 + (p3.0 - p0.0) * (2.0 / 3.0),
            p0.1 + (p3.1 - p0.1) * (2.0 / 3.0),
        );
        return vec![CubicSegment { p0, c1, c2, p3 }];
    }
    let scale = (1.0 - alpha) / 6.0;
    let mut segs = Vec::with_capacity(points.len() - 1);
    for i in 0..(points.len() - 1) {
        let p_prev = if i == 0 { points[0] } else { points[i - 1] };
        let p0 = points[i];
        let p3 = points[i + 1];
        let p_next = if i + 2 < points.len() {
            points[i + 2]
        } else {
            points[i + 1]
        };
        let c1 = (
            p0.0 + (p3.0 - p_prev.0) * scale,
            p0.1 + (p3.1 - p_prev.1) * scale,
        );
        let c2 = (
            p3.0 - (p_next.0 - p0.0) * scale,
            p3.1 - (p_next.1 - p0.1) * scale,
        );
        segs.push(CubicSegment { p0, c1, c2, p3 });
    }
    segs
}

/// Extract the start point and forward tangent direction of a [`LaidOutEdge`].
fn edge_start_tip_and_dir(edge: &LaidOutEdge) -> Option<((f64, f64), (f64, f64))> {
    if let Some(first) = edge.cubic_segments.first() {
        let tan = first.tangent(0.0);
        let dir = if tan.0.hypot(tan.1) > 1e-6 {
            tan
        } else {
            (first.p3.0 - first.p0.0, first.p3.1 - first.p0.1)
        };
        return Some((first.p0, normalize_or_default(dir, (1.0, 0.0))));
    }
    if edge.waypoints.len() >= 2 {
        let a = edge.waypoints[0];
        let b = edge.waypoints[1];
        return Some((a, normalize_or_default((b.0 - a.0, b.1 - a.1), (1.0, 0.0))));
    }
    None
}

/// Extract the end point and arrival tangent direction of a [`LaidOutEdge`].
fn edge_end_tip_and_dir(edge: &LaidOutEdge) -> Option<((f64, f64), (f64, f64))> {
    if let Some(last) = edge.cubic_segments.last() {
        let tan = last.tangent(1.0);
        let dir = if tan.0.hypot(tan.1) > 1e-6 {
            tan
        } else {
            (last.p3.0 - last.p0.0, last.p3.1 - last.p0.1)
        };
        return Some((last.p3, normalize_or_default(dir, (1.0, 0.0))));
    }
    if edge.waypoints.len() >= 2 {
        let n = edge.waypoints.len();
        let a = edge.waypoints[n - 2];
        let b = edge.waypoints[n - 1];
        return Some((b, normalize_or_default((b.0 - a.0, b.1 - a.1), (1.0, 0.0))));
    }
    None
}

/// Determine whether an edge is nearly straight (geometric length within 4% of chord length).
fn is_edge_nearly_straight(edge: &LaidOutEdge) -> bool {
    let (start, end) =
        if let (Some(f), Some(l)) = (edge.cubic_segments.first(), edge.cubic_segments.last()) {
            (f.p0, l.p3)
        } else if edge.waypoints.len() >= 2 {
            (edge.waypoints[0], *edge.waypoints.last().unwrap())
        } else {
            return true;
        };
    let chord = (end.0 - start.0).hypot(end.1 - start.1);
    if chord <= 1e-6 {
        return true;
    }
    let len = edge.geometric_length();
    len <= chord * 1.04 + 1.0
}

/// Resolve fill, stroke, and contrasting text color for a [`DiagramNode`] under `theme`.
pub(crate) fn resolve_node_colors(
    node: &DiagramNode,
    theme: &DiagramTheme,
    accent_index: Option<usize>,
) -> (PaintColor, PaintColor, PaintColor) {
    let default_fill = match node.shape {
        NodeShapeKind::BpmnEventStart => PaintColor::rgb(220, 252, 231),
        NodeShapeKind::BpmnEventIntermediate => PaintColor::rgb(254, 249, 195),
        NodeShapeKind::BpmnEventEnd => PaintColor::rgb(254, 226, 226),
        NodeShapeKind::BpmnGatewayExclusive
        | NodeShapeKind::BpmnGatewayParallel
        | NodeShapeKind::BpmnGatewayInclusive => PaintColor::rgb(254, 243, 199),
        NodeShapeKind::UmlClassBox => theme.uml_header_bg,
        NodeShapeKind::MindmapRoot | NodeShapeKind::FishboneHead => theme.node_fill_accent,
        _ => accent_index.map_or(theme.node_fill, |i| theme.branch_color(i).lighten(0.78)),
    };
    let default_stroke = match node.shape {
        NodeShapeKind::BpmnEventStart => PaintColor::rgb(22, 163, 74),
        NodeShapeKind::BpmnEventIntermediate => PaintColor::rgb(202, 138, 4),
        NodeShapeKind::BpmnEventEnd => PaintColor::rgb(220, 38, 38),
        NodeShapeKind::BpmnGatewayExclusive
        | NodeShapeKind::BpmnGatewayParallel
        | NodeShapeKind::BpmnGatewayInclusive => PaintColor::rgb(217, 119, 6),
        NodeShapeKind::MindmapRoot | NodeShapeKind::FishboneHead => {
            theme.node_fill_accent.darken(0.25)
        }
        _ => accent_index.map_or(theme.node_stroke, |i| theme.branch_color(i).darken(0.15)),
    };
    let fill = node.fill_color.unwrap_or(default_fill);
    let stroke = node.stroke_color.unwrap_or(default_stroke);
    let text = node
        .text_color
        .unwrap_or_else(|| theme.contrasting_text(fill));
    (fill, stroke, text)
}

/// Normalize an angle in radians into `(-PI, PI]`.
#[inline]
pub(crate) fn wrap_angle_rad(angle: f64) -> f64 {
    let mut a = angle % TAU;
    if a <= -PI {
        a += TAU;
    } else if a > PI {
        a -= TAU;
    }
    a
}

/// Check if an angle in radians points primarily horizontally vs vertically.
#[inline]
pub(crate) fn is_mostly_horizontal_angle(angle: f64) -> bool {
    let a = wrap_angle_rad(angle).abs();
    a <= FRAC_PI_2 * 0.5 || a >= PI - FRAC_PI_2 * 0.5
}

//! Multi-Lane Swimlane, BPMN Workflow & UML 3-Compartment Class Auto-Layout Engine.
//!
//! Provides two production diagram engines:
//! 1. **Multi-Lane Swimlane / BPMN Container Auto-Sizer** ([`layout_swimlane_bpmn`]):
//!    - Assigns nodes to horizontal or vertical swimlanes (Departments / Roles / Pools).
//!    - Breaks workflow loops deterministically via Sugiyama Phase 1 feedback-arc removal
//!      and assigns global topological workflow stages across lanes.
//!    - Auto-sizes every lane's height (horizontal) or width (vertical) dynamically from
//!      the maximum concurrent intra-lane node stack + padding, and auto-sizes global stage
//!      columns/rows from the widest/tallest tasks across all lanes.
//!    - Routes intra-lane sequence flows, backward rework loops, and cross-lane sequence /
//!      BPMN message flows cleanly through dedicated non-overlapping gutter channels.
//! 2. **UML 3-Compartment Class Diagram Solver** ([`layout_uml_class_diagram`],
//!    [`measure_uml_class_box`]):
//!    - Dynamically sizes `Name / Attributes / Methods` compartments from actual member
//!      text metrics and renders crisp compartment dividers.
//!    - Orients inheritance & interface realization (`HollowTriangle`) hierarchies cleanly
//!      top-to-bottom while preserving composition (`FilledDiamond`), aggregation
//!      (`HollowDiamond`), and dependency (`Dashed + OpenArrow`) relationships.

use crate::paint::PaintColor;
use crate::renderer::shapes::diagram_pro::sugiyama_dag::{
    SugiyamaConfig, layout_sugiyama, remove_cycles,
};
use crate::renderer::shapes::diagram_pro::{
    DiagramEdge, DiagramGraph, DiagramNode, DiagramTheme, EdgeArrowKind, EdgeRouteStyle,
    EdgeStyleKind, LaidOutDiagram, LaidOutEdge, LaidOutLane, LaidOutNode, LayoutMetrics,
    NodeShapeKind, PortAnchor, SwimlaneSpec, auto_size_node, estimate_text_width_px,
    polyline_to_smooth_cubics, port_anchor_point, rect_center, resolve_node_colors, safe_rect,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Orientation of swimlane containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LaneOrientation {
    /// Lanes are stacked horizontal bands; workflow progresses left-to-right.
    #[default]
    Horizontal,
    /// Lanes are side-by-side vertical columns; workflow progresses top-to-bottom.
    Vertical,
}

/// Configuration for the Swimlane/BPMN container auto-sizer and UML class diagram engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwimlaneBpmnConfig {
    pub orientation: LaneOrientation,
    pub lane_header_size: f64,
    pub lane_padding: f64,
    pub lane_min_breadth: f64,
    pub stage_spacing: f64,
    pub intra_lane_node_spacing: f64,
    pub uml_compartment_padding: f64,
    pub uml_line_height: f64,
    pub route_cross_lane_orthogonal: bool,
    pub canvas_padding: f64,
}

impl Default for SwimlaneBpmnConfig {
    fn default() -> Self {
        Self {
            orientation: LaneOrientation::Horizontal,
            lane_header_size: 40.0,
            lane_padding: 26.0,
            lane_min_breadth: 112.0,
            stage_spacing: 74.0,
            intra_lane_node_spacing: 24.0,
            uml_compartment_padding: 10.0,
            uml_line_height: 16.0,
            route_cross_lane_orthogonal: true,
            canvas_padding: 28.0,
        }
    }
}

/// Exact measured dimensions for a 3-compartment UML class box.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UmlClassMetrics {
    pub width: f64,
    pub height: f64,
    pub header_height: f64,
    pub attributes_height: f64,
    pub methods_height: f64,
    pub divider1_y_offset: f64,
    pub divider2_y_offset: f64,
}

/// Diagnostic and geometric result of [`layout_swimlane_bpmn`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwimlaneBpmnResult {
    pub orientation: LaneOrientation,
    pub lane_count: usize,
    pub stage_count: usize,
    pub cross_lane_edge_count: usize,
    pub message_flow_count: usize,
    pub lane_breadths: BTreeMap<String, f64>,
    pub diagram: LaidOutDiagram,
}

// ============================================================================
// UML 3-Compartment Class Box Measurement & Layout
// ============================================================================

/// Compute exact 3-compartment dimensions (`Header / Attributes / Methods`) for a UML class box.
pub fn measure_uml_class_box(
    node: &DiagramNode,
    theme: &DiagramTheme,
    padding: f64,
    line_height: f64,
) -> UmlClassMetrics {
    let pad = padding.max(6.0);
    let lh = line_height.max(12.0);
    let title_fs = theme.font_size_px.max(9.0);
    let member_fs = (title_fs * 0.88).max(8.5);
    let stereo_fs = (title_fs * 0.80).max(8.0);

    let details = node.uml.as_ref();
    let stereotype = details.and_then(|d| d.stereotype.as_deref());
    let has_stereo = stereotype.is_some_and(|s| !s.is_empty());

    let mut max_text_w = estimate_text_width_px(&node.label, title_fs) + 12.0;
    if let Some(st) = stereotype
        && !st.is_empty()
    {
        let st_str = format!("\u{00AB}{st}\u{00BB}");
        max_text_w = max_text_w.max(estimate_text_width_px(&st_str, stereo_fs) + 12.0);
    }
    if let Some(d) = details {
        for attr in &d.attributes {
            max_text_w = max_text_w.max(estimate_text_width_px(attr, member_fs) + 8.0);
        }
        for meth in &d.methods {
            max_text_w = max_text_w.max(estimate_text_width_px(meth, member_fs) + 8.0);
        }
    }

    let width = (max_text_w + 2.0 * pad).clamp(148.0, 380.0);
    let header_height = if has_stereo {
        lh * 2.0 + pad
    } else {
        lh + pad * 1.2
    };
    let attr_count = details.map_or(1, |d| d.attributes.len().max(1));
    let meth_count = details.map_or(1, |d| d.methods.len().max(1));
    let attributes_height = attr_count as f64 * lh + pad;
    let methods_height = meth_count as f64 * lh + pad;
    let height = header_height + attributes_height + methods_height;

    UmlClassMetrics {
        width,
        height,
        header_height,
        attributes_height,
        methods_height,
        divider1_y_offset: header_height,
        divider2_y_offset: header_height + attributes_height,
    }
}

/// Lay out a UML Class diagram with auto-sized 3-compartment class boxes and clean
/// inheritance/realization hierarchy orientation.
pub fn layout_uml_class_diagram(
    graph: &DiagramGraph,
    config: &SwimlaneBpmnConfig,
    theme: &DiagramTheme,
) -> LaidOutDiagram {
    if graph.nodes.is_empty() {
        return LaidOutDiagram::empty(graph.kind, graph.title.clone());
    }

    // Build a layout-normalized copy of the graph:
    // 1. Force `UmlClassBox` sizing from `measure_uml_class_box`.
    // 2. Flip inheritance/realization edges (`subclass --|> superclass`) into
    //    `superclass -> subclass` for Sugiyama layering so base classes sit cleanly on top,
    //    then restore original endpoints & arrows after coordinates are assigned!
    let mut working = graph.clone();
    for node in &mut working.nodes {
        if node.shape == NodeShapeKind::RoundedRect || node.uml.is_some() {
            node.shape = NodeShapeKind::UmlClassBox;
        }
        if node.shape == NodeShapeKind::UmlClassBox {
            let m = measure_uml_class_box(
                node,
                theme,
                config.uml_compartment_padding,
                config.uml_line_height,
            );
            node.width = Some(node.width.map_or(m.width, |w| w.max(m.width)));
            node.height = Some(node.height.map_or(m.height, |h| h.max(m.height)));
        }
    }

    let mut flipped_inheritance = vec![false; working.edges.len()];
    for (ei, edge) in working.edges.iter_mut().enumerate() {
        if edge.end_arrow == EdgeArrowKind::HollowTriangle
            && edge.start_arrow != EdgeArrowKind::HollowTriangle
        {
            std::mem::swap(&mut edge.from, &mut edge.to);
            std::mem::swap(&mut edge.start_arrow, &mut edge.end_arrow);
            std::mem::swap(&mut edge.source_port, &mut edge.target_port);
            flipped_inheritance[ei] = true;
        }
    }

    let sugi_cfg = SugiyamaConfig {
        direction: graph.direction,
        layer_spacing: config.stage_spacing.max(76.0),
        node_spacing: 46.0,
        crossing_passes: 24,
        enable_transpose: true,
        enable_brandes_kopf: true,
        canvas_padding: config.canvas_padding,
        orthogonal_edges: config.route_cross_lane_orthogonal,
        ..SugiyamaConfig::default()
    };

    let mut diagram = layout_sugiyama(&working, &sugi_cfg, theme).diagram;

    // Restore original semantic `from`/`to` and arrow endpoints on flipped inheritance edges
    // by reversing waypoint order so the HollowTriangle stays cleanly anchored at the superclass!
    let mut edge_by_id: BTreeMap<&str, usize> = BTreeMap::new();
    for (ei, e) in graph.edges.iter().enumerate() {
        edge_by_id.insert(e.id.as_str(), ei);
    }
    for laid_edge in &mut diagram.edges {
        if let Some(&orig_idx) = edge_by_id.get(laid_edge.id.as_str())
            && flipped_inheritance.get(orig_idx).copied().unwrap_or(false)
        {
            let orig = &graph.edges[orig_idx];
            laid_edge.from = orig.from.clone();
            laid_edge.to = orig.to.clone();
            laid_edge.start_arrow = orig.start_arrow;
            laid_edge.end_arrow = orig.end_arrow;
            laid_edge.waypoints.reverse();
            laid_edge.cubic_segments.reverse();
            for seg in &mut laid_edge.cubic_segments {
                std::mem::swap(&mut seg.p0, &mut seg.p3);
                std::mem::swap(&mut seg.c1, &mut seg.c2);
            }
        }
    }

    diagram.kind = graph.kind;
    diagram.normalize_to_origin(config.canvas_padding, 0.0);
    diagram.refresh_summary_metrics();
    diagram
}

// ============================================================================
// Multi-Lane Swimlane & BPMN Container Auto-Sizer
// ============================================================================

/// Execute multi-lane Swimlane / BPMN layout with dynamic lane auto-sizing and clean
/// intra-lane + cross-lane sequence & message flow routing.
pub fn layout_swimlane_bpmn(
    graph: &DiagramGraph,
    config: &SwimlaneBpmnConfig,
    theme: &DiagramTheme,
) -> SwimlaneBpmnResult {
    let n = graph.nodes.len();
    if n == 0 {
        return SwimlaneBpmnResult {
            orientation: config.orientation,
            lane_count: 0,
            stage_count: 0,
            cross_lane_edge_count: 0,
            message_flow_count: 0,
            lane_breadths: BTreeMap::new(),
            diagram: LaidOutDiagram::empty(graph.kind, graph.title.clone()),
        };
    }

    let horizontal = config.orientation == LaneOrientation::Horizontal;

    // Step 1: Resolve ordered swimlane list from declared `graph.lanes` + discovered `node.lane`.
    let (lane_specs, node_lane_idx) = resolve_swimlanes(graph);
    let lane_count = lane_specs.len();

    // Step 2: Size every node cleanly (including BPMN events, gateways, tasks, or UML boxes).
    let node_sizes: Vec<(f64, f64)> = graph
        .nodes
        .iter()
        .map(|node| auto_size_node(node, theme))
        .collect();

    // Step 3: Global topological stage assignment across all lanes (breaking loops cleanly).
    let idx_map = graph.node_index_map();
    let raw_edges: Vec<(usize, usize, usize)> = graph
        .edges
        .iter()
        .enumerate()
        .filter_map(|(ei, e)| {
            let &u = idx_map.get(e.from.as_str())?;
            let &v = idx_map.get(e.to.as_str())?;
            Some((u, v, ei))
        })
        .collect();
    let cycle_res = remove_cycles(n, &raw_edges);
    let reversed_set: std::collections::BTreeSet<usize> =
        cycle_res.reversed_edge_indices.iter().copied().collect();

    let node_stage = assign_swimlane_stages(
        n,
        &cycle_res.acyclic_edges,
        &cycle_res.topological_order,
        &graph.nodes,
    );
    let stage_count = node_stage.iter().copied().max().unwrap_or(0) + 1;

    // Step 4: Populate `(lane, stage)` cells and sort nodes within each cell by neighbor lane barycenter
    // so cross-lane connectors minimize crossings!
    let mut cells: Vec<Vec<Vec<usize>>> = vec![vec![Vec::new(); stage_count]; lane_count];
    for i in 0..n {
        cells[node_lane_idx[i]][node_stage[i]].push(i);
    }

    let mut neighbor_lanes: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v, _) in &raw_edges {
        if u != v {
            neighbor_lanes[u].push(node_lane_idx[v]);
            neighbor_lanes[v].push(node_lane_idx[u]);
        }
    }
    for (lane_i, lane_cells) in cells.iter_mut().enumerate() {
        for cell in lane_cells.iter_mut() {
            if cell.len() > 1 {
                cell.sort_by(|&a, &b| {
                    let ba = lane_barycenter(&neighbor_lanes[a], lane_i);
                    let bb = lane_barycenter(&neighbor_lanes[b], lane_i);
                    ba.total_cmp(&bb).then(a.cmp(&b))
                });
            }
        }
    }

    // Step 5: Dynamically size each stage extent (along flow axis) and each lane breadth
    // (perpendicular to flow axis) from actual intra-lane cell sub-layouts!
    let intra_gap = config.intra_lane_node_spacing.max(14.0);
    let lane_pad = config.lane_padding.max(14.0);
    let stage_gap = config.stage_spacing.max(44.0);
    let header_sz = config.lane_header_size.max(28.0);

    // Extra vertical caption allowance for BPMN events/gateways in horizontal lanes.
    let effective_cell_size = |idx: usize| -> (f64, f64) {
        let (w, h) = node_sizes[idx];
        let label_extra_h = if (graph.nodes[idx].shape.is_bpmn_event()
            || graph.nodes[idx].shape.is_bpmn_gateway())
            && !graph.nodes[idx].label.is_empty()
        {
            18.0
        } else {
            0.0
        };
        (w, h + label_extra_h)
    };

    let mut stage_extents = vec![96.0_f64; stage_count];
    for (s, stage_ext) in stage_extents.iter_mut().enumerate() {
        let mut max_ext = 64.0_f64;
        for lane_cells in &cells {
            for &v in &lane_cells[s] {
                let (ew, eh) = effective_cell_size(v);
                let flow_dim = if horizontal { ew } else { eh };
                max_ext = max_ext.max(flow_dim);
            }
        }
        *stage_ext = max_ext;
    }

    let mut lane_breadths_vec = vec![config.lane_min_breadth.max(84.0); lane_count];
    for (l, lane_cells) in cells.iter().enumerate() {
        let mut max_stack = 0.0_f64;
        for cell in lane_cells {
            if cell.is_empty() {
                continue;
            }
            let stack_sum: f64 = cell
                .iter()
                .map(|&v| {
                    let (ew, eh) = effective_cell_size(v);
                    if horizontal { eh } else { ew }
                })
                .sum();
            let total = stack_sum + intra_gap * (cell.len() - 1) as f64;
            max_stack = max_stack.max(total);
        }
        // Account for top/bottom bypass channel if lane has non-adjacent intra-lane edges.
        let min_b = lane_specs[l]
            .min_breadth
            .max(config.lane_min_breadth.max(84.0));
        lane_breadths_vec[l] = (max_stack + 2.0 * lane_pad).max(min_b);
    }

    // Compute stage center offsets along the primary flow axis (starting right after header).
    let mut stage_starts = vec![0.0; stage_count];
    let mut stage_centers = vec![0.0; stage_count];
    let mut flow_cursor = header_sz + lane_pad;
    for s in 0..stage_count {
        stage_starts[s] = flow_cursor;
        stage_centers[s] = flow_cursor + stage_extents[s] * 0.5;
        flow_cursor += stage_extents[s] + stage_gap;
    }
    let total_flow_len = (flow_cursor - stage_gap + lane_pad).max(header_sz + 180.0);

    // Compute lane start offsets along the perpendicular axis.
    let mut lane_starts = vec![0.0; lane_count];
    let mut breadth_cursor = 0.0;
    for l in 0..lane_count {
        lane_starts[l] = breadth_cursor;
        breadth_cursor += lane_breadths_vec[l];
    }

    // Step 6: Build `LaidOutLane` containers and `LaidOutNode` placements.
    let mut laid_lanes: Vec<LaidOutLane> = Vec::with_capacity(lane_count);
    let mut lane_breadths_map: BTreeMap<String, f64> = BTreeMap::new();
    for (l, spec) in lane_specs.iter().enumerate() {
        let accent = spec.color.unwrap_or_else(|| theme.lane_color(l));
        let body_tint = if l % 2 == 0 {
            accent.lighten(0.92)
        } else {
            accent.lighten(0.87)
        };
        let (bounds, header_rect, body_rect) = if horizontal {
            let y = lane_starts[l];
            let h = lane_breadths_vec[l];
            (
                safe_rect(0.0, y, total_flow_len, h),
                safe_rect(0.0, y, header_sz, h),
                safe_rect(header_sz, y, (total_flow_len - header_sz).max(1.0), h),
            )
        } else {
            let x = lane_starts[l];
            let w = lane_breadths_vec[l];
            (
                safe_rect(x, 0.0, w, total_flow_len),
                safe_rect(x, 0.0, w, header_sz),
                safe_rect(x, header_sz, w, (total_flow_len - header_sz).max(1.0)),
            )
        };

        let mut lane_node_ids = Vec::new();
        for cell in &cells[l] {
            for &v in cell {
                lane_node_ids.push(graph.nodes[v].id.clone());
            }
        }
        lane_breadths_map.insert(spec.id.clone(), lane_breadths_vec[l]);
        laid_lanes.push(LaidOutLane {
            id: spec.id.clone(),
            title: spec.title.clone(),
            bounds,
            header_rect,
            body_rect,
            header_color: accent,
            body_tint,
            horizontal,
            node_ids: lane_node_ids,
        });
    }

    // Place every node centered cleanly inside its `(lane, stage)` cell stack.
    let mut node_rects = vec![safe_rect(0.0, 0.0, 40.0, 40.0); n];
    let mut node_order_in_cell = vec![0usize; n];
    for (l, lane_cells) in cells.iter().enumerate() {
        let lane_mid = lane_starts[l] + lane_breadths_vec[l] * 0.5;
        for (s, cell) in lane_cells.iter().enumerate() {
            if cell.is_empty() {
                continue;
            }
            let stack_total: f64 = cell
                .iter()
                .map(|&v| {
                    let (ew, eh) = effective_cell_size(v);
                    if horizontal { eh } else { ew }
                })
                .sum::<f64>()
                + intra_gap * (cell.len() - 1) as f64;
            let mut perp_cursor = lane_mid - stack_total * 0.5;
            for (ord, &v) in cell.iter().enumerate() {
                node_order_in_cell[v] = ord;
                let (w, h) = node_sizes[v];
                let (ew, eh) = effective_cell_size(v);
                if horizontal {
                    let x = stage_centers[s] - w * 0.5;
                    let y = perp_cursor + (eh - h) * 0.15;
                    node_rects[v] = safe_rect(x, y, w, h);
                    perp_cursor += eh + intra_gap;
                } else {
                    let x = perp_cursor + (ew - w) * 0.5;
                    let y = stage_centers[s] - h * 0.5;
                    node_rects[v] = safe_rect(x, y, w, h);
                    perp_cursor += ew + intra_gap;
                }
            }
        }
    }

    let mut laid_nodes: Vec<LaidOutNode> = Vec::with_capacity(n);
    for (i, node) in graph.nodes.iter().enumerate() {
        let l_idx = node_lane_idx[i];
        let (fill, stroke, text_color) = resolve_node_colors(node, theme, Some(l_idx));
        laid_nodes.push(LaidOutNode {
            id: node.id.clone(),
            label: node.label.clone(),
            subtitle: node.subtitle.clone(),
            rect: node_rects[i],
            shape: node.shape,
            layer: Some(node_stage[i]),
            order_in_layer: Some(node_order_in_cell[i]),
            lane_id: Some(lane_specs[l_idx].id.clone()),
            depth: node_stage[i],
            angle_rad: None,
            fill,
            stroke,
            text_color,
            uml: node.uml.clone(),
        });
    }

    // Step 7: Route intra-lane sequence flows, rework loops, and cross-lane sequence / message flows.
    let (laid_edges, cross_lane_edge_count, message_flow_count) = route_swimlane_edges(
        graph,
        &laid_nodes,
        &laid_lanes,
        &node_lane_idx,
        &node_stage,
        &stage_starts,
        &reversed_set,
        stage_gap,
        config,
        theme,
    );

    let mut diagram = LaidOutDiagram {
        kind: graph.kind,
        title: graph.title.clone(),
        bounds: safe_rect(0.0, 0.0, 120.0, 80.0),
        nodes: laid_nodes,
        edges: laid_edges,
        lanes: laid_lanes,
        auxiliary_paths: Vec::new(),
        metrics: LayoutMetrics {
            node_count: n,
            edge_count: graph.edges.len(),
            reversed_edge_count: cycle_res.reversed_edge_indices.len(),
            layer_count: stage_count,
            ..LayoutMetrics::default()
        },
    };
    diagram.normalize_to_origin(config.canvas_padding, 0.0);
    diagram.refresh_summary_metrics();

    SwimlaneBpmnResult {
        orientation: config.orientation,
        lane_count,
        stage_count,
        cross_lane_edge_count,
        message_flow_count,
        lane_breadths: lane_breadths_map,
        diagram,
    }
}

/// Resolve ordered swimlane specs and map each node index to its lane index.
fn resolve_swimlanes(graph: &DiagramGraph) -> (Vec<SwimlaneSpec>, Vec<usize>) {
    let mut specs: Vec<SwimlaneSpec> = graph.lanes.clone();
    let mut id_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, spec) in specs.iter().enumerate() {
        id_to_idx.insert(spec.id.clone(), idx);
    }

    // Discover any undeclared lane IDs referenced by nodes.
    for node in &graph.nodes {
        if let Some(ref lane_id) = node.lane
            && !lane_id.is_empty()
            && !id_to_idx.contains_key(lane_id)
        {
            let idx = specs.len();
            specs.push(SwimlaneSpec::new(lane_id.clone(), lane_id.clone()));
            id_to_idx.insert(lane_id.clone(), idx);
        }
    }

    // Ensure at least one default lane exists if any node has `lane: None`.
    let has_unassigned = graph
        .nodes
        .iter()
        .any(|node| node.lane.as_deref().is_none_or(str::is_empty));
    if specs.is_empty() && has_unassigned {
        specs.push(SwimlaneSpec::new("default", "Process"));
        id_to_idx.insert("default".to_string(), 0);
    }

    let node_lane_idx: Vec<usize> = graph
        .nodes
        .iter()
        .map(|node| {
            node.lane
                .as_deref()
                .filter(|s| !s.is_empty())
                .and_then(|id| id_to_idx.get(id).copied())
                .unwrap_or(0)
        })
        .collect();

    (specs, node_lane_idx)
}

/// Global topological stage assignment for swimlane diagrams with `rank_hint` support.
fn assign_swimlane_stages(
    node_count: usize,
    acyclic_edges: &[(usize, usize, usize, bool)],
    topo_order: &[usize],
    nodes: &[DiagramNode],
) -> Vec<usize> {
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for &(u, v, _, _) in acyclic_edges {
        if u < node_count && v < node_count && u != v {
            out_adj[u].push(v);
        }
    }

    let mut stage = vec![0usize; node_count];
    for &u in topo_order {
        if let Some(hint) = nodes[u].rank_hint
            && hint > stage[u]
        {
            stage[u] = hint;
        }
        let su = stage[u];
        for &v in &out_adj[u] {
            if stage[v] < su + 1 {
                stage[v] = su + 1;
            }
        }
    }
    stage
}

fn lane_barycenter(neighbor_lanes: &[usize], own_lane: usize) -> f64 {
    if neighbor_lanes.is_empty() {
        return own_lane as f64;
    }
    let sum: usize = neighbor_lanes.iter().sum();
    sum as f64 / neighbor_lanes.len() as f64
}

/// Route all intra-lane and cross-lane swimlane / BPMN connectors with gutter channel allocation
/// so parallel cross-lane transitions never stack on top of each other.
#[allow(clippy::too_many_arguments)]
fn route_swimlane_edges(
    graph: &DiagramGraph,
    laid_nodes: &[LaidOutNode],
    laid_lanes: &[LaidOutLane],
    node_lane_idx: &[usize],
    node_stage: &[usize],
    stage_starts: &[f64],
    reversed_set: &std::collections::BTreeSet<usize>,
    stage_gap: f64,
    config: &SwimlaneBpmnConfig,
    theme: &DiagramTheme,
) -> (Vec<LaidOutEdge>, usize, usize) {
    let horizontal = config.orientation == LaneOrientation::Horizontal;
    let idx_map = graph.node_index_map();

    // Track gutter slot usage per inter-stage corridor `(stage_idx)` so parallel cross-lane
    // edges spread smoothly inside the gutter!
    let mut gutter_usage: BTreeMap<usize, usize> = BTreeMap::new();
    let mut bypass_usage: BTreeMap<usize, usize> = BTreeMap::new();

    // Pre-allocate multi-port fractions on each `(node_idx, PortAnchor)`.
    let mut edge_endpoints: Vec<(usize, usize, usize, PortAnchor, PortAnchor, bool)> = Vec::new();
    let mut port_buckets: BTreeMap<(usize, PortAnchor), Vec<(usize, f64)>> = BTreeMap::new();

    for (ei, edge) in graph.edges.iter().enumerate() {
        let (Some(&u), Some(&v)) = (
            idx_map.get(edge.from.as_str()),
            idx_map.get(edge.to.as_str()),
        ) else {
            continue;
        };
        if u == v {
            continue;
        }
        let lu = node_lane_idx[u];
        let lv = node_lane_idx[v];
        let su = node_stage[u];
        let sv = node_stage[v];
        let is_cross = lu != lv;

        let (src_port, dst_port) = choose_swimlane_ports(edge, horizontal, lu, lv, su, sv);

        let (cu, cv) = (
            rect_center(laid_nodes[u].rect),
            rect_center(laid_nodes[v].rect),
        );
        let src_key = if matches!(src_port, PortAnchor::North | PortAnchor::South) {
            cv.0
        } else {
            cv.1
        };
        let dst_key = if matches!(dst_port, PortAnchor::North | PortAnchor::South) {
            cu.0
        } else {
            cu.1
        };
        let token_idx = edge_endpoints.len();
        port_buckets
            .entry((u, src_port))
            .or_default()
            .push((token_idx * 2, src_key));
        port_buckets
            .entry((v, dst_port))
            .or_default()
            .push((token_idx * 2 + 1, dst_key));
        edge_endpoints.push((ei, u, v, src_port, dst_port, is_cross));
    }

    let mut slot_fracs: BTreeMap<usize, f64> = BTreeMap::new();
    for bucket in port_buckets.values_mut() {
        bucket.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let m = bucket.len();
        for (rank, &(tok, _)) in bucket.iter().enumerate() {
            let f = if m == 1 {
                0.5
            } else {
                0.24 + 0.52 * (rank as f64 / (m - 1) as f64)
            };
            slot_fracs.insert(tok, f);
        }
    }

    let mut out = Vec::with_capacity(edge_endpoints.len());
    let mut cross_count = 0usize;
    let mut msg_count = 0usize;

    for (tok_idx, &(ei, u, v, src_port, dst_port, is_cross)) in edge_endpoints.iter().enumerate() {
        let edge = &graph.edges[ei];
        let lu = node_lane_idx[u];
        let lv = node_lane_idx[v];
        let su = node_stage[u];
        let sv = node_stage[v];
        let is_msg = edge.is_message_flow;
        if is_cross {
            cross_count += 1;
        }
        if is_msg {
            msg_count += 1;
        }

        let u_rect = laid_nodes[u].rect;
        let v_rect = laid_nodes[v].rect;
        let sf = slot_fracs.get(&(tok_idx * 2)).copied().unwrap_or(0.5);
        let df = slot_fracs.get(&(tok_idx * 2 + 1)).copied().unwrap_or(0.5);
        let (p_start, _) = port_anchor_point(u_rect, src_port, sf, rect_center(v_rect));
        let (p_end, _) = port_anchor_point(v_rect, dst_port, df, rect_center(u_rect));

        let waypoints = if !is_cross {
            // Intra-lane routing.
            let forward_adj = sv == su + 1;
            let same_stage = sv == su;
            if forward_adj || same_stage {
                build_ortho_connector(p_start, p_end, horizontal, None)
            } else {
                // Non-adjacent skip-stage or backward rework edge: route cleanly along lane edge bypass.
                let slot = *bypass_usage.entry(lu).or_insert(0);
                *bypass_usage.entry(lu).or_insert(0) += 1;
                let offset = 10.0 + (slot % 3) as f64 * 7.0;
                let lane_b = laid_lanes[lu].body_rect;
                if horizontal {
                    let bypass_y = if sv < su {
                        (lane_b.y + lane_b.height - offset).max(lane_b.y + 8.0)
                    } else {
                        (lane_b.y + offset).min(lane_b.y + lane_b.height - 8.0)
                    };
                    vec![p_start, (p_start.0, bypass_y), (p_end.0, bypass_y), p_end]
                } else {
                    let bypass_x = if sv < su {
                        (lane_b.x + lane_b.width - offset).max(lane_b.x + 8.0)
                    } else {
                        (lane_b.x + offset).min(lane_b.x + lane_b.width - 8.0)
                    };
                    vec![p_start, (bypass_x, p_start.1), (bypass_x, p_end.1), p_end]
                }
            }
        } else {
            // Cross-lane sequence or message flow routing via inter-stage gutter corridor.
            let corridor_stage = su.min(sv);
            let slot = *gutter_usage.entry(corridor_stage).or_insert(0);
            *gutter_usage.entry(corridor_stage).or_insert(0) += 1;
            let max_shift = (stage_gap * 0.34).min(20.0);
            let signed_step = if slot.is_multiple_of(2) {
                (slot / 2) as f64
            } else {
                -((slot.div_ceil(2)) as f64)
            };
            let gutter_offset = (signed_step * 7.0).clamp(-max_shift, max_shift);

            if su == sv {
                // Vertical (or horizontal) direct cross-lane handoff within the same stage!
                if horizontal {
                    let mid_y = 0.5 * (p_start.1 + p_end.1);
                    if (p_start.0 - p_end.0).abs() <= 2.0 {
                        vec![p_start, p_end]
                    } else {
                        vec![p_start, (p_start.0, mid_y), (p_end.0, mid_y), p_end]
                    }
                } else {
                    let mid_x = 0.5 * (p_start.0 + p_end.0);
                    if (p_start.1 - p_end.1).abs() <= 2.0 {
                        vec![p_start, p_end]
                    } else {
                        vec![p_start, (mid_x, p_start.1), (mid_x, p_end.1), p_end]
                    }
                }
            } else {
                // Multi-stage cross-lane transition routed cleanly through the inter-stage gutter!
                let base_gutter = if sv > su {
                    stage_starts[sv] - stage_gap * 0.5
                } else {
                    stage_starts[su] - stage_gap * 0.5
                };
                let gutter_coord = base_gutter + gutter_offset;
                if horizontal {
                    let exit_out = if matches!(src_port, PortAnchor::South | PortAnchor::North) {
                        let stub_y = if lv > lu {
                            p_start.1 + 12.0
                        } else {
                            p_start.1 - 12.0
                        };
                        vec![
                            p_start,
                            (p_start.0, stub_y),
                            (gutter_coord, stub_y),
                            (gutter_coord, p_end.1),
                            p_end,
                        ]
                    } else {
                        vec![
                            p_start,
                            (gutter_coord, p_start.1),
                            (gutter_coord, p_end.1),
                            p_end,
                        ]
                    };
                    dedup_polyline(exit_out)
                } else {
                    let exit_out = if matches!(src_port, PortAnchor::East | PortAnchor::West) {
                        let stub_x = if lv > lu {
                            p_start.0 + 12.0
                        } else {
                            p_start.0 - 12.0
                        };
                        vec![
                            p_start,
                            (stub_x, p_start.1),
                            (stub_x, gutter_coord),
                            (p_end.0, gutter_coord),
                            p_end,
                        ]
                    } else {
                        vec![
                            p_start,
                            (p_start.0, gutter_coord),
                            (p_end.0, gutter_coord),
                            p_end,
                        ]
                    };
                    dedup_polyline(exit_out)
                }
            }
        };

        let style = if is_msg && edge.style == EdgeStyleKind::Solid {
            EdgeStyleKind::Dashed
        } else {
            edge.style
        };
        let start_arrow = if is_msg && edge.start_arrow == EdgeArrowKind::None {
            EdgeArrowKind::CircleDot
        } else {
            edge.start_arrow
        };
        let end_arrow = if is_msg && edge.end_arrow == EdgeArrowKind::FilledArrow {
            EdgeArrowKind::OpenArrow
        } else {
            edge.end_arrow
        };
        let edge_color = edge.color.unwrap_or_else(|| {
            if is_msg {
                PaintColor::rgb(37, 99, 235)
            } else {
                theme.edge_color
            }
        });

        let cubic_segments =
            if !config.route_cross_lane_orthogonal && edge.route == EdgeRouteStyle::CubicSpline {
                polyline_to_smooth_cubics(&waypoints, 0.25)
            } else {
                Vec::new()
            };

        out.push(LaidOutEdge {
            id: edge.id.clone(),
            from: edge.from.clone(),
            to: edge.to.clone(),
            waypoints,
            cubic_segments,
            label: edge.label.clone(),
            label_rect: None,
            style,
            start_arrow,
            end_arrow,
            color: edge_color,
            stroke_width: theme.edge_width,
            reversed_in_dag: reversed_set.contains(&ei),
            taper_start_width: None,
            taper_end_width: None,
            is_cross_lane: is_cross,
        });
    }

    (out, cross_count, msg_count)
}

fn choose_swimlane_ports(
    edge: &DiagramEdge,
    horizontal: bool,
    lu: usize,
    lv: usize,
    su: usize,
    sv: usize,
) -> (PortAnchor, PortAnchor) {
    let default_pair = if lu == lv {
        if horizontal {
            if sv > su {
                if sv == su + 1 {
                    (PortAnchor::East, PortAnchor::West)
                } else {
                    (PortAnchor::North, PortAnchor::North)
                }
            } else if sv < su {
                (PortAnchor::South, PortAnchor::South)
            } else {
                (PortAnchor::South, PortAnchor::North)
            }
        } else if sv > su {
            if sv == su + 1 {
                (PortAnchor::South, PortAnchor::North)
            } else {
                (PortAnchor::West, PortAnchor::West)
            }
        } else if sv < su {
            (PortAnchor::East, PortAnchor::East)
        } else {
            (PortAnchor::East, PortAnchor::West)
        }
    } else if su == sv {
        // Same-stage vertical (or horizontal) cross-lane message/sequence flow.
        if horizontal {
            if lv > lu {
                (PortAnchor::South, PortAnchor::North)
            } else {
                (PortAnchor::North, PortAnchor::South)
            }
        } else if lv > lu {
            (PortAnchor::East, PortAnchor::West)
        } else {
            (PortAnchor::West, PortAnchor::East)
        }
    } else if horizontal {
        if sv > su {
            (PortAnchor::East, PortAnchor::West)
        } else {
            (PortAnchor::West, PortAnchor::East)
        }
    } else if sv > su {
        (PortAnchor::South, PortAnchor::North)
    } else {
        (PortAnchor::North, PortAnchor::South)
    };

    let src = if edge.source_port != PortAnchor::Auto {
        edge.source_port
    } else {
        default_pair.0
    };
    let dst = if edge.target_port != PortAnchor::Auto {
        edge.target_port
    } else {
        default_pair.1
    };
    (src, dst)
}

fn build_ortho_connector(
    start: (f64, f64),
    end: (f64, f64),
    horizontal: bool,
    explicit_mid: Option<f64>,
) -> Vec<(f64, f64)> {
    if horizontal {
        if (start.1 - end.1).abs() <= 1.0 {
            vec![start, end]
        } else {
            let mid_x = explicit_mid.unwrap_or(0.5 * (start.0 + end.0));
            dedup_polyline(vec![start, (mid_x, start.1), (mid_x, end.1), end])
        }
    } else if (start.0 - end.0).abs() <= 1.0 {
        vec![start, end]
    } else {
        let mid_y = explicit_mid.unwrap_or(0.5 * (start.1 + end.1));
        dedup_polyline(vec![start, (start.0, mid_y), (end.0, mid_y), end])
    }
}

fn dedup_polyline(pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for pt in pts {
        if out
            .last()
            .is_none_or(|last| (last.0 - pt.0).abs() > 1e-4 || (last.1 - pt.1).abs() > 1e-4)
        {
            out.push(pt);
        }
    }
    out
}

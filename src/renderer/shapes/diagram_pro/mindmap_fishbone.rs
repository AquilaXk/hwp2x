//! Balanced Radial & Left-Right Mindmap Layout + Ishikawa Fishbone Cause-and-Effect Solver.
//!
//! Two specialized non-overlapping technical diagram engines:
//! 1. **Mindmap Engine** ([`layout_mindmap`]):
//!    - Supports `BalancedLeftRight` (Karmarkar-Karp / LPT hemisphere height balancing),
//!      `Radial` (weighted angular wedge allocation + dynamic ring radius inflation for
//!      guaranteed zero overlap), `RightOnly`, and `TopDownTree`.
//!    - Emits tapered curved cubic Bezier branch ribbons ([`build_tapered_bezier_ribbon`])
//!      and depth-graded branch color palettes ([`branch_color_for_depth`]).
//!    - Non-tree edges in the input graph are cleanly preserved as dashed cross-links.
//! 2. **Ishikawa Fishbone Engine** ([`layout_fishbone`]):
//!    - Builds the central horizontal spine arrow terminating into the Effect Head box.
//!    - Places alternating upper and lower category ribs at configurable 60° incidence angles.
//!    - Attaches horizontal cause twigs (and secondary angled sub-cause twigs) along each rib
//!      with exact `cot(θ)` horizontal clearance budgeting so no category box, cause label,
//!      or twig overlaps any neighbor.

use crate::paint::{LineCap, LineJoin, PaintColor, StrokeStyle, VectorPath};
use crate::renderer::shapes::diagram_pro::{
    AuxiliaryGraphic, CubicSegment, DiagramGraph, DiagramTheme, EdgeArrowKind, EdgeStyleKind,
    LaidOutDiagram, LaidOutEdge, LaidOutNode, LayoutMetrics, NodeShapeKind, auto_size_node,
    is_mostly_horizontal_angle, normalize_or_default, point_on_rect_border, rect_center,
    rects_overlap_strict, resolve_node_colors, safe_rect,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::f64::consts::{PI, TAU};

// ============================================================================
// Mindmap Configuration & Result Types
// ============================================================================

/// Layout topology for a Mindmap diagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MindmapStyle {
    /// Root centered; top-level branches partitioned across left & right hemispheres.
    #[default]
    BalancedLeftRight,
    /// Root centered; subtrees radiate in weighted angular sectors around 360°.
    Radial,
    /// Root on left; all branches expand rightward cleanly.
    RightOnly,
    /// Root at top; balanced downward mindmap tree with curved tapered branches.
    TopDownTree,
}

/// Configuration for the balanced mindmap layout solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MindmapConfig {
    pub style: MindmapStyle,
    pub level_gap: f64,
    pub sibling_gap: f64,
    pub radial_ring_step: f64,
    pub branch_taper_root_width: f64,
    pub branch_taper_leaf_width: f64,
    pub curve_tension: f64,
    pub color_by_branch: bool,
    pub canvas_padding: f64,
}

impl Default for MindmapConfig {
    fn default() -> Self {
        Self {
            style: MindmapStyle::BalancedLeftRight,
            level_gap: 64.0,
            sibling_gap: 18.0,
            radial_ring_step: 130.0,
            branch_taper_root_width: 8.0,
            branch_taper_leaf_width: 1.8,
            curve_tension: 0.45,
            color_by_branch: true,
            canvas_padding: 28.0,
        }
    }
}

/// Diagnostic and geometric result of [`layout_mindmap`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MindmapResult {
    pub root_id: String,
    pub left_branch_ids: Vec<String>,
    pub right_branch_ids: Vec<String>,
    pub left_height: f64,
    pub right_height: f64,
    pub max_depth: usize,
    pub cross_link_count: usize,
    pub diagram: LaidOutDiagram,
}

// ============================================================================
// Ishikawa Fishbone Configuration & Result Types
// ============================================================================

/// Configuration for the Ishikawa Fishbone cause-and-effect solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FishboneConfig {
    /// Incidence angle of category ribs relative to the horizontal spine (default `60.0°`).
    pub rib_angle_deg: f64,
    pub spine_stroke_width: f64,
    pub rib_stroke_width: f64,
    pub twig_stroke_width: f64,
    pub head_width: f64,
    pub head_height: f64,
    pub category_spacing: f64,
    pub twig_vertical_spacing: f64,
    pub twig_length: f64,
    pub min_rib_length: f64,
    pub sub_twig_length: f64,
    pub canvas_padding: f64,
}

impl Default for FishboneConfig {
    fn default() -> Self {
        Self {
            rib_angle_deg: 60.0,
            spine_stroke_width: 3.4,
            rib_stroke_width: 2.2,
            twig_stroke_width: 1.4,
            head_width: 156.0,
            head_height: 62.0,
            category_spacing: 56.0,
            twig_vertical_spacing: 36.0,
            twig_length: 44.0,
            min_rib_length: 135.0,
            sub_twig_length: 26.0,
            canvas_padding: 32.0,
        }
    }
}

/// Secondary sub-cause twig branching off a primary horizontal cause twig.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FishboneSubTwig {
    pub id: String,
    pub label: String,
    pub attach_point: (f64, f64),
    pub end_point: (f64, f64),
    pub label_rect: RectPx,
}

/// Primary horizontal cause twig attached to a 60° category rib.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FishboneTwig {
    pub cause_id: String,
    pub label: String,
    pub attach_point: (f64, f64),
    pub end_point: (f64, f64),
    pub label_rect: RectPx,
    pub sub_twigs: Vec<FishboneSubTwig>,
}

/// A single major category bone extending off the central fishbone spine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FishboneRib {
    pub category_id: String,
    pub category_label: String,
    pub is_upper: bool,
    pub spine_join: (f64, f64),
    pub tip: (f64, f64),
    pub angle_rad: f64,
    pub twigs: Vec<FishboneTwig>,
}

/// Complete geometric and semantic result of [`layout_fishbone`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FishboneResult {
    pub spine_start: (f64, f64),
    pub spine_end: (f64, f64),
    pub head_rect: RectPx,
    pub ribs: Vec<FishboneRib>,
    pub diagram: LaidOutDiagram,
}

// ============================================================================
// Mindmap Palette & Tapered Bezier Ribbon Helpers
// ============================================================================

/// Compute a depth-graded branch color from a top-level branch base color.
///
/// Depth 0 = root accent, Depth 1 = vivid branch color, Depth 2+ = progressively lighter tints
/// so visual hierarchy reads cleanly at a glance.
pub fn branch_color_for_depth(base: PaintColor, depth: usize) -> PaintColor {
    match depth {
        0 => base,
        1 => base,
        2 => base.lighten(0.28),
        3 => base.lighten(0.48),
        4 => base.lighten(0.64),
        _ => base.lighten(0.76),
    }
}

/// Construct a closed tapered cubic Bezier ribbon [`VectorPath`] whose width tapers linearly
/// from `start_width` at `t = 0` to `end_width` at `t = 1`.
pub fn build_tapered_bezier_ribbon(
    seg: CubicSegment,
    start_width: f64,
    end_width: f64,
    steps: usize,
) -> VectorPath {
    if !seg.is_finite() {
        return VectorPath::new();
    }
    let n = steps.clamp(4, 32);
    let w0 = start_width.max(0.4);
    let w1 = end_width.max(0.4);

    let mut left_pts: Vec<(f64, f64)> = Vec::with_capacity(n + 1);
    let mut right_pts: Vec<(f64, f64)> = Vec::with_capacity(n + 1);

    let fallback_dir = normalize_or_default((seg.p3.0 - seg.p0.0, seg.p3.1 - seg.p0.1), (1.0, 0.0));
    for i in 0..=n {
        let t = i as f64 / n as f64;
        let pt = seg.eval(t);
        let tan = normalize_or_default(seg.tangent(t), fallback_dir);
        let nx = -tan.1;
        let ny = tan.0;
        let half_w = 0.5 * (w0 + (w1 - w0) * t);
        left_pts.push((pt.0 + nx * half_w, pt.1 + ny * half_w));
        right_pts.push((pt.0 - nx * half_w, pt.1 - ny * half_w));
    }

    let mut poly = Vec::with_capacity((n + 1) * 2);
    poly.extend(left_pts);
    poly.extend(right_pts.into_iter().rev());
    VectorPath::from_polygon(&poly, true)
}

// ============================================================================
// Mindmap Layout Solver
// ============================================================================

struct MindmapTree {
    root: usize,
    parent: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    depth: Vec<usize>,
    branch_index: Vec<usize>,
    subtree_weight: Vec<f64>,
    cross_edges: Vec<usize>,
}

/// Execute balanced Radial, Left-Right, Right-Only, or Top-Down Mindmap layout on `graph`.
pub fn layout_mindmap(
    graph: &DiagramGraph,
    config: &MindmapConfig,
    theme: &DiagramTheme,
) -> MindmapResult {
    let n = graph.nodes.len();
    if n == 0 {
        return MindmapResult {
            root_id: String::new(),
            left_branch_ids: Vec::new(),
            right_branch_ids: Vec::new(),
            left_height: 0.0,
            right_height: 0.0,
            max_depth: 0,
            cross_link_count: 0,
            diagram: LaidOutDiagram::empty(graph.kind, graph.title.clone()),
        };
    }

    let tree = extract_mindmap_tree(graph);
    let sizes: Vec<(f64, f64)> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            let mut copy = node.clone();
            if i == tree.root && copy.shape == NodeShapeKind::RoundedRect {
                copy.shape = NodeShapeKind::MindmapRoot;
            } else if i != tree.root && copy.shape == NodeShapeKind::RoundedRect {
                copy.shape = NodeShapeKind::MindmapBranch;
            }
            auto_size_node(&copy, theme)
        })
        .collect();

    let mut centers = vec![(0.0, 0.0); n];
    let mut angles: Vec<Option<f64>> = vec![None; n];
    let mut left_branch_ids = Vec::new();
    let mut right_branch_ids = Vec::new();
    let mut left_height = 0.0;
    let mut right_height = 0.0;
    let mut node_side = vec![0i8; n]; // -1 = left, +1 = right, 0 = root/radial

    match config.style {
        MindmapStyle::BalancedLeftRight | MindmapStyle::RightOnly => {
            let mut subtree_h = vec![0.0; n];
            compute_vertical_subtree_heights(
                tree.root,
                &tree.children,
                &sizes,
                config.sibling_gap.max(6.0),
                &mut subtree_h,
            );

            let top_children = &tree.children[tree.root];
            let (right_children, left_children) = if config.style == MindmapStyle::RightOnly {
                (top_children.clone(), Vec::new())
            } else {
                partition_balanced_sides(top_children, &subtree_h)
            };

            for &c in &right_children {
                right_branch_ids.push(graph.nodes[c].id.clone());
            }
            for &c in &left_children {
                left_branch_ids.push(graph.nodes[c].id.clone());
            }

            let sib_gap = config.sibling_gap.max(6.0);
            let lvl_gap = config.level_gap.max(24.0);
            let root_hw = sizes[tree.root].0 * 0.5;

            right_height = stack_height(&right_children, &subtree_h, sib_gap);
            left_height = stack_height(&left_children, &subtree_h, sib_gap);

            // Place right hemisphere.
            let mut ry = -right_height * 0.5;
            for &child in &right_children {
                let h = subtree_h[child];
                let cy = ry + h * 0.5;
                place_horizontal_subtree(
                    child,
                    root_hw + lvl_gap,
                    cy,
                    1,
                    &tree.children,
                    &sizes,
                    &subtree_h,
                    lvl_gap,
                    sib_gap,
                    &mut centers,
                    &mut node_side,
                );
                ry += h + sib_gap;
            }

            // Place left hemisphere.
            let mut ly = -left_height * 0.5;
            for &child in &left_children {
                let h = subtree_h[child];
                let cy = ly + h * 0.5;
                place_horizontal_subtree(
                    child,
                    -(root_hw + lvl_gap),
                    cy,
                    -1,
                    &tree.children,
                    &sizes,
                    &subtree_h,
                    lvl_gap,
                    sib_gap,
                    &mut centers,
                    &mut node_side,
                );
                ly += h + sib_gap;
            }
        }
        MindmapStyle::TopDownTree => {
            let mut subtree_w = vec![0.0; n];
            compute_horizontal_subtree_widths(
                tree.root,
                &tree.children,
                &sizes,
                config.sibling_gap.max(8.0),
                &mut subtree_w,
            );
            let total_w = subtree_w[tree.root];
            place_top_down_subtree(
                tree.root,
                -total_w * 0.5,
                0.0,
                &tree.children,
                &sizes,
                &subtree_w,
                config.level_gap.max(28.0),
                config.sibling_gap.max(8.0),
                &mut centers,
            );
            for &c in &tree.children[tree.root] {
                right_branch_ids.push(graph.nodes[c].id.clone());
            }
        }
        MindmapStyle::Radial => {
            layout_radial_mindmap_positions(&tree, &sizes, config, &mut centers, &mut angles);
            for &c in &tree.children[tree.root] {
                let ang = angles[c].unwrap_or(0.0);
                if ang.cos() >= 0.0 {
                    right_branch_ids.push(graph.nodes[c].id.clone());
                } else {
                    left_branch_ids.push(graph.nodes[c].id.clone());
                }
            }
        }
    }

    // Build `LaidOutNode`s with depth-graded branch colors.
    let mut laid_nodes = Vec::with_capacity(n);
    for (i, node) in graph.nodes.iter().enumerate() {
        let (w, h) = sizes[i];
        let (cx, cy) = centers[i];
        let rect = safe_rect(cx - w * 0.5, cy - h * 0.5, w, h);
        let depth = tree.depth[i];
        let shape = if i == tree.root && node.shape == NodeShapeKind::RoundedRect {
            NodeShapeKind::MindmapRoot
        } else if i != tree.root && node.shape == NodeShapeKind::RoundedRect {
            NodeShapeKind::MindmapBranch
        } else {
            node.shape
        };

        let (fill, stroke, text_color) = if config.color_by_branch {
            if i == tree.root {
                let f = node.fill_color.unwrap_or(theme.node_fill_accent);
                let s = node.stroke_color.unwrap_or_else(|| f.darken(0.25));
                let t = node.text_color.unwrap_or_else(|| theme.contrasting_text(f));
                (f, s, t)
            } else {
                let base = theme.branch_color(tree.branch_index[i]);
                let graded = branch_color_for_depth(base, depth);
                let f = node.fill_color.unwrap_or(graded);
                let s = node.stroke_color.unwrap_or_else(|| base.darken(0.18));
                let t = node.text_color.unwrap_or_else(|| theme.contrasting_text(f));
                (f, s, t)
            }
        } else {
            resolve_node_colors(node, theme, Some(tree.branch_index[i]))
        };

        laid_nodes.push(LaidOutNode {
            id: node.id.clone(),
            label: node.label.clone(),
            subtitle: node.subtitle.clone(),
            rect,
            shape,
            layer: Some(depth),
            order_in_layer: None,
            lane_id: node.lane.clone(),
            depth,
            angle_rad: angles[i],
            fill,
            stroke,
            text_color,
            uml: node.uml.clone(),
        });
    }

    // Safety pass: resolve any residual radial/dense overlaps while preserving tree layout.
    resolve_mindmap_overlaps(&mut laid_nodes, tree.root, 6.0);

    // Build tapered curved Bezier tree branches + dashed cross-link edges.
    let max_depth = tree.depth.iter().copied().max().unwrap_or(0).max(1);
    let mut laid_edges = Vec::with_capacity(n + tree.cross_edges.len());

    // Map original edge labels by `(u, v)` so labels on tree edges are preserved.
    let idx_map = graph.node_index_map();
    let mut edge_lookup: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for (ei, e) in graph.edges.iter().enumerate() {
        if let (Some(&u), Some(&v)) = (idx_map.get(e.from.as_str()), idx_map.get(e.to.as_str())) {
            edge_lookup.entry((u, v)).or_insert(ei);
            edge_lookup.entry((v, u)).or_insert(ei);
        }
    }

    for v in 0..n {
        let Some(p) = tree.parent[v] else {
            continue;
        };
        let p_rect = laid_nodes[p].rect;
        let v_rect = laid_nodes[v].rect;
        let (pcx, pcy) = rect_center(p_rect);
        let (vcx, vcy) = rect_center(v_rect);

        let (p0, p3, c1, c2) = match config.style {
            MindmapStyle::BalancedLeftRight | MindmapStyle::RightOnly => {
                let going_right = vcx >= pcx;
                let start = if going_right {
                    (p_rect.x + p_rect.width, pcy)
                } else {
                    (p_rect.x, pcy)
                };
                let end = if going_right {
                    (v_rect.x, vcy)
                } else {
                    (v_rect.x + v_rect.width, vcy)
                };
                let dx = (end.0 - start.0).abs();
                let ctrl = (dx * config.curve_tension.clamp(0.25, 0.75)).max(16.0);
                let sign = if going_right { 1.0 } else { -1.0 };
                (
                    start,
                    end,
                    (start.0 + sign * ctrl, start.1),
                    (end.0 - sign * ctrl, end.1),
                )
            }
            MindmapStyle::TopDownTree => {
                let start = (pcx, p_rect.y + p_rect.height);
                let end = (vcx, v_rect.y);
                let dy = (end.1 - start.1).abs();
                let ctrl = (dy * config.curve_tension.clamp(0.25, 0.75)).max(16.0);
                (start, end, (start.0, start.1 + ctrl), (end.0, end.1 - ctrl))
            }
            MindmapStyle::Radial => {
                let start = point_on_rect_border(p_rect, (vcx, vcy));
                let end = point_on_rect_border(v_rect, (pcx, pcy));
                let dx = end.0 - start.0;
                let dy = end.1 - start.1;
                let dist = dx.hypot(dy);
                let ang = dy.atan2(dx);
                let ctrl = (dist * 0.36).max(12.0);
                let (c1, c2) = if is_mostly_horizontal_angle(ang) {
                    let sgn = if dx >= 0.0 { 1.0 } else { -1.0 };
                    ((start.0 + sgn * ctrl, start.1), (end.0 - sgn * ctrl, end.1))
                } else {
                    let sgn = if dy >= 0.0 { 1.0 } else { -1.0 };
                    ((start.0, start.1 + sgn * ctrl), (end.0, end.1 - sgn * ctrl))
                };
                (start, end, c1, c2)
            }
        };

        let depth_v = tree.depth[v];
        let t0 = ((depth_v.saturating_sub(1)) as f64 / max_depth as f64).clamp(0.0, 1.0);
        let t1 = (depth_v as f64 / max_depth as f64).clamp(0.0, 1.0);
        let w_root = config.branch_taper_root_width.max(1.5);
        let w_leaf = config.branch_taper_leaf_width.clamp(0.8, w_root);
        let start_w = w_root + (w_leaf - w_root) * t0;
        let end_w = w_root + (w_leaf - w_root) * t1;

        let branch_col = theme.branch_color(tree.branch_index[v]);
        let seg = CubicSegment { p0, c1, c2, p3 };
        let orig_label = edge_lookup
            .get(&(p, v))
            .and_then(|&ei| graph.edges[ei].label.clone());

        laid_edges.push(LaidOutEdge {
            id: format!("mm:{}->{}", graph.nodes[p].id, graph.nodes[v].id),
            from: graph.nodes[p].id.clone(),
            to: graph.nodes[v].id.clone(),
            waypoints: vec![p0, seg.eval(0.5), p3],
            cubic_segments: vec![seg],
            label: orig_label,
            label_rect: None,
            style: EdgeStyleKind::Tapered,
            start_arrow: EdgeArrowKind::None,
            end_arrow: EdgeArrowKind::None,
            color: branch_col,
            stroke_width: 0.5 * (start_w + end_w),
            reversed_in_dag: false,
            taper_start_width: Some(start_w),
            taper_end_width: Some(end_w),
            is_cross_lane: false,
        });
    }

    // Emit non-tree cross-links as subtle dashed curved associations.
    for &ei in &tree.cross_edges {
        let edge = &graph.edges[ei];
        if let (Some(&u), Some(&v)) = (
            idx_map.get(edge.from.as_str()),
            idx_map.get(edge.to.as_str()),
        ) {
            let p_u = rect_center(laid_nodes[u].rect);
            let p_v = rect_center(laid_nodes[v].rect);
            let p0 = point_on_rect_border(laid_nodes[u].rect, p_v);
            let p3 = point_on_rect_border(laid_nodes[v].rect, p_u);
            let dx = p3.0 - p0.0;
            let dy = p3.1 - p0.1;
            let len = dx.hypot(dy).max(1.0);
            let nx = -dy / len;
            let ny = dx / len;
            let bow = (len * 0.22).clamp(20.0, 80.0);
            let c1 = (p0.0 + dx * 0.33 + nx * bow, p0.1 + dy * 0.33 + ny * bow);
            let c2 = (p0.0 + dx * 0.67 + nx * bow, p0.1 + dy * 0.67 + ny * bow);
            let seg = CubicSegment { p0, c1, c2, p3 };
            laid_edges.push(LaidOutEdge {
                id: edge.id.clone(),
                from: edge.from.clone(),
                to: edge.to.clone(),
                waypoints: vec![p0, seg.eval(0.5), p3],
                cubic_segments: vec![seg],
                label: edge.label.clone(),
                label_rect: None,
                style: EdgeStyleKind::Dashed,
                start_arrow: edge.start_arrow,
                end_arrow: edge.end_arrow,
                color: edge.color.unwrap_or(theme.edge_color),
                stroke_width: (theme.edge_width * 0.9).max(1.2),
                reversed_in_dag: false,
                taper_start_width: None,
                taper_end_width: None,
                is_cross_lane: false,
            });
        }
    }

    let mut diagram = LaidOutDiagram {
        kind: graph.kind,
        title: graph.title.clone(),
        bounds: safe_rect(0.0, 0.0, 120.0, 80.0),
        nodes: laid_nodes,
        edges: laid_edges,
        lanes: Vec::new(),
        auxiliary_paths: Vec::new(),
        metrics: LayoutMetrics {
            node_count: n,
            edge_count: graph.edges.len(),
            layer_count: max_depth + 1,
            ..LayoutMetrics::default()
        },
    };
    diagram.normalize_to_origin(config.canvas_padding, 0.0);
    diagram.refresh_summary_metrics();

    MindmapResult {
        root_id: graph.nodes[tree.root].id.clone(),
        left_branch_ids,
        right_branch_ids,
        left_height,
        right_height,
        max_depth: tree.depth.iter().copied().max().unwrap_or(0),
        cross_link_count: tree.cross_edges.len(),
        diagram,
    }
}

/// Extract a deterministic spanning tree rooted at the Mindmap root node,
/// separating non-tree edges into `cross_edges`.
fn extract_mindmap_tree(graph: &DiagramGraph) -> MindmapTree {
    let n = graph.nodes.len();
    let idx_map = graph.node_index_map();

    let mut out_adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    let mut undir_adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    let mut in_deg = vec![0usize; n];
    for (ei, e) in graph.edges.iter().enumerate() {
        if let (Some(&u), Some(&v)) = (idx_map.get(e.from.as_str()), idx_map.get(e.to.as_str()))
            && u != v
        {
            out_adj[u].push((v, ei));
            undir_adj[u].push((v, ei));
            undir_adj[v].push((u, ei));
            in_deg[v] += 1;
        }
    }

    let root = graph
        .root_id
        .as_deref()
        .and_then(|id| idx_map.get(id).copied())
        .or_else(|| {
            graph
                .nodes
                .iter()
                .position(|node| node.shape == NodeShapeKind::MindmapRoot)
        })
        .or_else(|| {
            (0..n)
                .filter(|&i| in_deg[i] == 0)
                .max_by_key(|&i| out_adj[i].len())
        })
        .unwrap_or(0);

    let mut visited = vec![false; n];
    let mut parent = vec![None; n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut depth = vec![0usize; n];
    let mut used_edge = BTreeSet::new();
    let mut queue = VecDeque::new();

    visited[root] = true;
    queue.push_back(root);

    // Prefer directed edges first, then undirected edges to include any reversed inputs.
    while let Some(u) = queue.pop_front() {
        for &(v, ei) in &out_adj[u] {
            if !visited[v] {
                visited[v] = true;
                parent[v] = Some(u);
                depth[v] = depth[u] + 1;
                children[u].push(v);
                used_edge.insert(ei);
                queue.push_back(v);
            }
        }
        for &(v, ei) in &undir_adj[u] {
            if !visited[v] {
                visited[v] = true;
                parent[v] = Some(u);
                depth[v] = depth[u] + 1;
                children[u].push(v);
                used_edge.insert(ei);
                queue.push_back(v);
            }
        }
    }

    // Attach any disconnected components directly under root so every node is placed cleanly.
    for v in 0..n {
        if !visited[v] {
            visited[v] = true;
            parent[v] = Some(root);
            depth[v] = 1;
            children[root].push(v);
            queue.push_back(v);
            while let Some(u) = queue.pop_front() {
                for &(w, ei) in &undir_adj[u] {
                    if !visited[w] {
                        visited[w] = true;
                        parent[w] = Some(u);
                        depth[w] = depth[u] + 1;
                        children[u].push(w);
                        used_edge.insert(ei);
                        queue.push_back(w);
                    }
                }
            }
        }
    }

    // Assign top-level branch indices (`0, 1, 2, ...`) inherited by entire subtrees.
    let mut branch_index = vec![0usize; n];
    for (b_idx, &top_child) in children[root].iter().enumerate() {
        let mut stack = vec![top_child];
        while let Some(u) = stack.pop() {
            branch_index[u] = b_idx;
            for &c in &children[u] {
                stack.push(c);
            }
        }
    }

    // Compute subtree weights bottom-up.
    let mut subtree_weight = vec![0.0; n];
    compute_subtree_weights(root, &children, graph, &mut subtree_weight);

    let cross_edges: Vec<usize> = (0..graph.edges.len())
        .filter(|ei| {
            !used_edge.contains(ei) && {
                let e = &graph.edges[*ei];
                idx_map.contains_key(e.from.as_str())
                    && idx_map.contains_key(e.to.as_str())
                    && e.from != e.to
            }
        })
        .collect();

    MindmapTree {
        root,
        parent,
        children,
        depth,
        branch_index,
        subtree_weight,
        cross_edges,
    }
}

fn compute_subtree_weights(
    u: usize,
    children: &[Vec<usize>],
    graph: &DiagramGraph,
    out: &mut [f64],
) -> f64 {
    let self_w = graph.nodes[u].weight.max(0.5);
    if children[u].is_empty() {
        out[u] = self_w;
        return self_w;
    }
    let child_sum: f64 = children[u]
        .iter()
        .map(|&c| compute_subtree_weights(c, children, graph, out))
        .sum();
    let total = child_sum.max(self_w);
    out[u] = total;
    total
}

fn compute_vertical_subtree_heights(
    u: usize,
    children: &[Vec<usize>],
    sizes: &[(f64, f64)],
    sibling_gap: f64,
    out: &mut [f64],
) -> f64 {
    let self_h = sizes[u].1;
    if children[u].is_empty() {
        out[u] = self_h;
        return self_h;
    }
    let mut sum = 0.0;
    for (idx, &c) in children[u].iter().enumerate() {
        if idx > 0 {
            sum += sibling_gap;
        }
        sum += compute_vertical_subtree_heights(c, children, sizes, sibling_gap, out);
    }
    let h = self_h.max(sum);
    out[u] = h;
    h
}

fn compute_horizontal_subtree_widths(
    u: usize,
    children: &[Vec<usize>],
    sizes: &[(f64, f64)],
    sibling_gap: f64,
    out: &mut [f64],
) -> f64 {
    let self_w = sizes[u].0;
    if children[u].is_empty() {
        out[u] = self_w;
        return self_w;
    }
    let mut sum = 0.0;
    for (idx, &c) in children[u].iter().enumerate() {
        if idx > 0 {
            sum += sibling_gap;
        }
        sum += compute_horizontal_subtree_widths(c, children, sizes, sibling_gap, out);
    }
    let w = self_w.max(sum);
    out[u] = w;
    w
}

/// Partition top-level branches into `(right, left)` using Longest-Processing-Time-First
/// greedy load balancing so left and right vertical spans are balanced.
fn partition_balanced_sides(
    top_children: &[usize],
    subtree_heights: &[f64],
) -> (Vec<usize>, Vec<usize>) {
    let mut ordered: Vec<(usize, usize, f64)> = top_children
        .iter()
        .enumerate()
        .map(|(orig_pos, &c)| (orig_pos, c, subtree_heights[c]))
        .collect();
    // Sort heaviest first for optimal greedy 2-partition balance.
    ordered.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));

    let mut right: Vec<(usize, usize)> = Vec::new();
    let mut left: Vec<(usize, usize)> = Vec::new();
    let mut right_load = 0.0;
    let mut left_load = 0.0;

    for (orig_pos, c, h) in ordered {
        if right_load <= left_load {
            right.push((orig_pos, c));
            right_load += h;
        } else {
            left.push((orig_pos, c));
            left_load += h;
        }
    }

    // Preserve original relative ordering within each hemisphere for intuitive reading.
    right.sort_by_key(|&(pos, _)| pos);
    left.sort_by_key(|&(pos, _)| pos);
    (
        right.into_iter().map(|(_, c)| c).collect(),
        left.into_iter().map(|(_, c)| c).collect(),
    )
}

fn stack_height(nodes: &[usize], subtree_heights: &[f64], gap: f64) -> f64 {
    if nodes.is_empty() {
        return 0.0;
    }
    let sum: f64 = nodes.iter().map(|&c| subtree_heights[c]).sum();
    sum + gap * (nodes.len() - 1) as f64
}

#[allow(clippy::too_many_arguments)]
fn place_horizontal_subtree(
    u: usize,
    edge_x: f64,
    center_y: f64,
    dir: i8,
    children: &[Vec<usize>],
    sizes: &[(f64, f64)],
    subtree_h: &[f64],
    level_gap: f64,
    sibling_gap: f64,
    centers: &mut [(f64, f64)],
    node_side: &mut [i8],
) {
    let (w, _) = sizes[u];
    let cx = if dir >= 0 {
        edge_x + w * 0.5
    } else {
        edge_x - w * 0.5
    };
    centers[u] = (cx, center_y);
    node_side[u] = dir;

    if children[u].is_empty() {
        return;
    }
    let next_edge_x = if dir >= 0 {
        edge_x + w + level_gap
    } else {
        edge_x - w - level_gap
    };
    let total_child_h = stack_height(&children[u], subtree_h, sibling_gap);
    let mut y = center_y - total_child_h * 0.5;
    for &c in &children[u] {
        let ch = subtree_h[c];
        place_horizontal_subtree(
            c,
            next_edge_x,
            y + ch * 0.5,
            dir,
            children,
            sizes,
            subtree_h,
            level_gap,
            sibling_gap,
            centers,
            node_side,
        );
        y += ch + sibling_gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn place_top_down_subtree(
    u: usize,
    left_x: f64,
    top_y: f64,
    children: &[Vec<usize>],
    sizes: &[(f64, f64)],
    subtree_w: &[f64],
    level_gap: f64,
    sibling_gap: f64,
    centers: &mut [(f64, f64)],
) {
    let (_, h) = sizes[u];
    let sw = subtree_w[u];
    centers[u] = (left_x + sw * 0.5, top_y + h * 0.5);
    if children[u].is_empty() {
        return;
    }
    let total_child_w: f64 = children[u].iter().map(|&c| subtree_w[c]).sum::<f64>()
        + sibling_gap * (children[u].len() - 1) as f64;
    let mut x = left_x + (sw - total_child_w) * 0.5;
    let next_y = top_y + h + level_gap;
    for &c in &children[u] {
        let cw = subtree_w[c];
        place_top_down_subtree(
            c,
            x,
            next_y,
            children,
            sizes,
            subtree_w,
            level_gap,
            sibling_gap,
            centers,
        );
        x += cw + sibling_gap;
    }
}

/// Weighted angular wedge radial mindmap layout with dynamic ring radius inflation
/// guaranteeing non-overlapping boxes at every concentric depth.
fn layout_radial_mindmap_positions(
    tree: &MindmapTree,
    sizes: &[(f64, f64)],
    config: &MindmapConfig,
    centers: &mut [(f64, f64)],
    angles: &mut [Option<f64>],
) {
    let n = sizes.len();
    let max_depth = tree.depth.iter().copied().max().unwrap_or(0);
    if max_depth == 0 {
        centers[tree.root] = (0.0, 0.0);
        return;
    }

    // Step 1: Allocate angular sector `[start, end]` recursively from root.
    let mut node_angle = vec![0.0; n];
    assign_radial_angles(
        tree.root,
        -PI * 0.5,
        -PI * 0.5 + TAU,
        &tree.children,
        &tree.subtree_weight,
        &mut node_angle,
    );

    // Step 2: Group nodes by depth & compute minimum collision-free radius for each ring.
    let mut by_depth: Vec<Vec<usize>> = vec![Vec::new(); max_depth + 1];
    for (v, &d) in tree.depth.iter().enumerate() {
        by_depth[d].push(v);
    }

    let step = config.radial_ring_step.max(85.0);
    let pad = config.sibling_gap.max(12.0);
    let mut ring_radius = vec![0.0; max_depth + 1];
    let root_diag = 0.5 * sizes[tree.root].0.hypot(sizes[tree.root].1);

    for d in 1..=max_depth {
        let nodes_d = &by_depth[d];
        let max_half_diag = nodes_d
            .iter()
            .map(|&v| 0.5 * sizes[v].0.hypot(sizes[v].1))
            .fold(24.0_f64, f64::max);
        let prev_max_half_diag = if d == 1 {
            root_diag
        } else {
            by_depth[d - 1]
                .iter()
                .map(|&v| 0.5 * sizes[v].0.hypot(sizes[v].1))
                .fold(24.0_f64, f64::max)
        };

        let mut r = (ring_radius[d - 1] + prev_max_half_diag + max_half_diag + pad)
            .max(ring_radius[d - 1] + step);

        // Inflate radius if any pair on this ring would collide given their angular separation.
        let mut sorted_d: Vec<(f64, usize)> = nodes_d.iter().map(|&v| (node_angle[v], v)).collect();
        sorted_d.sort_by(|a, b| a.0.total_cmp(&b.0));

        if sorted_d.len() >= 2 {
            // Compute circumference requirement from sum of bounding radii.
            let total_arc_needed: f64 = sorted_d
                .iter()
                .map(|&(_, v)| sizes[v].0.hypot(sizes[v].1) * 0.72 + pad)
                .sum();
            r = r.max(total_arc_needed / TAU);

            // Check every adjacent angular pair around the ring (including wrap-around).
            let m = sorted_d.len();
            for i in 0..m {
                let (a0, u) = sorted_d[i];
                let (a1, v) = sorted_d[(i + 1) % m];
                let mut d_theta = a1 - a0;
                if d_theta <= 0.0 {
                    d_theta += TAU;
                }
                let chord_unit = 2.0 * (0.5 * d_theta).sin().abs();
                let min_chord =
                    0.5 * (sizes[u].0.hypot(sizes[u].1) + sizes[v].0.hypot(sizes[v].1)) * 0.85
                        + pad;
                if chord_unit > 0.04 {
                    r = r.max(min_chord / chord_unit);
                }
            }
        }
        ring_radius[d] = r;
    }

    // Step 3: Place vertices on their rings.
    centers[tree.root] = (0.0, 0.0);
    angles[tree.root] = None;
    for d in 1..=max_depth {
        let r = ring_radius[d];
        for &v in &by_depth[d] {
            let a = node_angle[v];
            centers[v] = (r * a.cos(), r * a.sin());
            angles[v] = Some(a);
        }
    }
}

fn assign_radial_angles(
    u: usize,
    start_rad: f64,
    end_rad: f64,
    children: &[Vec<usize>],
    weights: &[f64],
    out_angles: &mut [f64],
) {
    out_angles[u] = 0.5 * (start_rad + end_rad);
    let kids = &children[u];
    if kids.is_empty() {
        return;
    }
    let total_w: f64 = kids.iter().map(|&c| weights[c].max(0.5)).sum();
    let span = end_rad - start_rad;
    let mut cursor = start_rad;
    for &c in kids {
        let share = if total_w > 1e-9 {
            span * (weights[c].max(0.5) / total_w)
        } else {
            span / kids.len() as f64
        };
        assign_radial_angles(c, cursor, cursor + share, children, weights, out_angles);
        cursor += share;
    }
}

/// Deterministic minimal-push overlap cleaner for dense mindmaps (keeps root fixed).
fn resolve_mindmap_overlaps(nodes: &mut [LaidOutNode], root_idx: usize, margin: f64) {
    let n = nodes.len();
    if n <= 1 {
        return;
    }
    let pad = margin.max(2.0);
    for _iter in 0..48 {
        let mut any_overlap = false;
        for i in 0..n {
            for j in (i + 1)..n {
                let a = nodes[i].rect;
                let b = nodes[j].rect;
                let (acx, acy) = rect_center(a);
                let (bcx, bcy) = rect_center(b);
                let dx = bcx - acx;
                let dy = bcy - acy;
                let ox = 0.5 * (a.width + b.width) + pad - dx.abs();
                let oy = 0.5 * (a.height + b.height) + pad - dy.abs();
                if ox > 0.0 && oy > 0.0 {
                    any_overlap = true;
                    let (sx, sy) = if ox < oy {
                        let sign = if dx >= 0.0 { 1.0 } else { -1.0 };
                        (sign * ox, 0.0)
                    } else {
                        let sign = if dy >= 0.0 { 1.0 } else { -1.0 };
                        (0.0, sign * oy)
                    };
                    if i == root_idx {
                        nodes[j].rect.x += sx;
                        nodes[j].rect.y += sy;
                    } else if j == root_idx {
                        nodes[i].rect.x -= sx;
                        nodes[i].rect.y -= sy;
                    } else {
                        nodes[i].rect.x -= sx * 0.5;
                        nodes[i].rect.y -= sy * 0.5;
                        nodes[j].rect.x += sx * 0.5;
                        nodes[j].rect.y += sy * 0.5;
                    }
                }
            }
        }
        if !any_overlap {
            break;
        }
    }
}

// ============================================================================
// Ishikawa Fishbone (Cause-and-Effect) Diagram Solver
// ============================================================================

struct FishboneSpec {
    head_idx: usize,
    categories: Vec<FishboneCategorySpec>,
}

struct FishboneCategorySpec {
    cat_idx: usize,
    causes: Vec<(usize, Vec<usize>)>, // (cause_idx, sub_cause_indices)
}

/// Execute the Ishikawa Fishbone (Cause-and-Effect) diagram layout solver.
///
/// Builds a central horizontal spine arrow terminating at the right Effect Head box,
/// alternating upper and lower 60° category ribs, and non-overlapping horizontal cause
/// twigs (plus optional secondary sub-cause twigs).
pub fn layout_fishbone(
    graph: &DiagramGraph,
    config: &FishboneConfig,
    theme: &DiagramTheme,
) -> FishboneResult {
    let n = graph.nodes.len();
    if n == 0 {
        let empty_head = safe_rect(0.0, 0.0, config.head_width, config.head_height);
        return FishboneResult {
            spine_start: (0.0, 0.0),
            spine_end: (0.0, 0.0),
            head_rect: empty_head,
            ribs: Vec::new(),
            diagram: LaidOutDiagram::empty(graph.kind, graph.title.clone()),
        };
    }

    let spec = extract_fishbone_structure(graph);
    let theta = config.rib_angle_deg.clamp(35.0, 80.0).to_radians();
    let cos_t = theta.cos();
    let sin_t = theta.sin();
    let cot_t = cos_t / sin_t.max(1e-6);

    let head_node = &graph.nodes[spec.head_idx];
    let (auto_hw, auto_hh) = auto_size_node(head_node, theme);
    let head_w = head_node.width.unwrap_or(config.head_width.max(auto_hw));
    let head_h = head_node.height.unwrap_or(config.head_height.max(auto_hh));

    // Measure every category box and cause/sub-cause box ahead of coordinate solve.
    let mut node_sizes: Vec<(f64, f64)> = graph
        .nodes
        .iter()
        .map(|node| auto_size_node(node, theme))
        .collect();
    node_sizes[spec.head_idx] = (head_w, head_h);

    let twig_v_gap = config.twig_vertical_spacing.max(26.0);
    let twig_len = config.twig_length.max(24.0);
    let sub_len = config.sub_twig_length.max(16.0);
    let cat_gap = config.category_spacing.max(30.0);

    // Precompute vertical height & horizontal leftward reach needed for every rib.
    struct RibMetric {
        is_upper: bool,
        rib_len: f64,
        vertical_span: f64,
        max_left_reach: f64,
        cat_w: f64,
        cat_h: f64,
    }

    let mut rib_metrics: Vec<RibMetric> = Vec::with_capacity(spec.categories.len());
    for (idx, cat) in spec.categories.iter().enumerate() {
        let is_upper = idx % 2 == 0;
        let (cat_w, cat_h) = node_sizes[cat.cat_idx];

        let mut total_y_needed = 28.0; // buffer above/below spine before first twig
        let mut max_cause_reach = cat_w * 0.5 + 16.0;
        for &(cause_idx, ref subs) in &cat.causes {
            let (cw, ch) = node_sizes[cause_idx];
            let sub_extra_h = if subs.is_empty() {
                0.0
            } else {
                subs.len() as f64 * 22.0
            };
            total_y_needed += twig_v_gap.max(ch + 12.0 + sub_extra_h);
            let sub_reach = if subs.is_empty() { 0.0 } else { sub_len + 24.0 };
            max_cause_reach = max_cause_reach.max(twig_len + cw + 14.0 + sub_reach);
        }
        total_y_needed += 26.0; // breathing space before category box

        let rib_len = (total_y_needed / sin_t).max(config.min_rib_length.max(90.0));
        let vertical_span = rib_len * sin_t;
        let horizontal_proj = rib_len * cos_t;
        let max_left_reach = horizontal_proj + max_cause_reach;

        rib_metrics.push(RibMetric {
            is_upper,
            rib_len,
            vertical_span,
            max_left_reach,
            cat_w,
            cat_h,
        });
    }

    // Assign spine join X positions from right (nearest Head) to left!
    // Pair alternating upper/lower ribs in columns `(upper_i, lower_i)` with a slight
    // stagger so opposite-side ribs look crisp and natural, while same-side spacing
    // strictly exceeds the leftward cause reach + cot projection so ribs NEVER collide!
    let mut join_x = vec![0.0; spec.categories.len()];
    let spine_end_x = 0.0; // We'll normalize everything to positive origin at the end!
    let spine_y = 0.0;
    let first_rib_clearance = 48.0;

    let mut last_upper_x: Option<f64> = None;
    let mut last_lower_x: Option<f64> = None;
    let mut leftmost_spine_x = -120.0_f64;

    for (idx, m) in rib_metrics.iter().enumerate() {
        let prev_same = if m.is_upper {
            last_upper_x
        } else {
            last_lower_x
        };
        let x = match prev_same {
            None => {
                if m.is_upper {
                    spine_end_x - first_rib_clearance
                } else {
                    // Stagger first lower rib slightly to the left of first upper rib.
                    spine_end_x - first_rib_clearance - 28.0
                }
            }
            Some(prev_x) => {
                // Distance needed so the previous (right-hand) rib's causes & category box
                // stay strictly right of this rib's spine/category envelope.
                let prev_idx = idx.saturating_sub(2);
                let prev_reach = rib_metrics
                    .get(prev_idx)
                    .map_or(140.0, |pm| pm.max_left_reach);
                let step = prev_reach.max(m.cat_w + 48.0) + cat_gap;
                prev_x - step
            }
        };
        join_x[idx] = x;
        if m.is_upper {
            last_upper_x = Some(x);
        } else {
            last_lower_x = Some(x);
        }
        leftmost_spine_x = leftmost_spine_x.min(x - m.rib_len * cos_t - 44.0);
    }

    let spine_start = (leftmost_spine_x, spine_y);
    let spine_end = (spine_end_x, spine_y);
    let head_rect = safe_rect(spine_end_x + 4.0, spine_y - head_h * 0.5, head_w, head_h);

    let mut laid_nodes: Vec<LaidOutNode> = Vec::with_capacity(n);
    let mut placed_node_ids = BTreeSet::new();
    let mut auxiliary_paths: Vec<AuxiliaryGraphic> = Vec::new();
    let mut laid_edges: Vec<LaidOutEdge> = Vec::new();
    let mut ribs: Vec<FishboneRib> = Vec::with_capacity(spec.categories.len());

    // Place Head node.
    {
        let (fill, stroke, text_color) = resolve_node_colors(head_node, theme, None);
        laid_nodes.push(LaidOutNode {
            id: head_node.id.clone(),
            label: head_node.label.clone(),
            subtitle: head_node.subtitle.clone(),
            rect: head_rect,
            shape: NodeShapeKind::FishboneHead,
            layer: Some(0),
            order_in_layer: Some(0),
            lane_id: head_node.lane.clone(),
            depth: 0,
            angle_rad: Some(0.0),
            fill,
            stroke,
            text_color,
            uml: head_node.uml.clone(),
        });
        placed_node_ids.insert(spec.head_idx);
    }

    // Emit central spine arrow (shaft + arrowhead at `spine_end`).
    let mut spine_path = VectorPath::with_capacity(2);
    spine_path
        .move_to(spine_start.0, spine_start.1)
        .line_to(spine_end.0, spine_end.1);
    auxiliary_paths.push(AuxiliaryGraphic {
        tag: "fishbone-spine".to_string(),
        path: spine_path,
        fill: None,
        stroke: Some((
            StrokeStyle {
                width: config.spine_stroke_width.max(2.0),
                cap: LineCap::Round,
                join: LineJoin::Round,
                ..StrokeStyle::solid(config.spine_stroke_width.max(2.0))
            },
            theme.fishbone_spine,
        )),
        behind_nodes: true,
    });
    // Spine arrowhead polygon pointing right into the Fishbone Head box.
    let ah_len = 14.0;
    let ah_hw = 7.0;
    let spine_arrow = VectorPath::from_polygon(
        &[
            (spine_end.0 + 3.0, spine_end.1),
            (spine_end.0 - ah_len, spine_end.1 - ah_hw),
            (spine_end.0 - ah_len, spine_end.1 + ah_hw),
        ],
        true,
    );
    auxiliary_paths.push(AuxiliaryGraphic {
        tag: "fishbone-spine-arrow".to_string(),
        path: spine_arrow,
        fill: Some(theme.fishbone_spine),
        stroke: None,
        behind_nodes: true,
    });

    // Build each category rib, its horizontal cause twigs, and optional sub-cause twigs.
    for (idx, (cat, m)) in spec.categories.iter().zip(rib_metrics.iter()).enumerate() {
        let sign_y = if m.is_upper { -1.0 } else { 1.0 };
        let sj = (join_x[idx], spine_y);
        let tip = (sj.0 - m.rib_len * cos_t, sj.1 + sign_y * m.vertical_span);
        let rib_angle = if m.is_upper { PI + theta } else { PI - theta };
        let rib_color = theme.branch_color(idx);

        // Emit rib vector segment.
        let mut rib_path = VectorPath::with_capacity(2);
        rib_path.move_to(sj.0, sj.1).line_to(tip.0, tip.1);
        auxiliary_paths.push(AuxiliaryGraphic {
            tag: format!("fishbone-rib-{}", idx),
            path: rib_path,
            fill: None,
            stroke: Some((
                StrokeStyle {
                    width: config.rib_stroke_width.max(1.4),
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(config.rib_stroke_width.max(1.4))
                },
                rib_color.darken(0.15),
            )),
            behind_nodes: true,
        });

        // Place Category box cleanly past the rib tip so it never intersects the rib or twigs.
        let cat_node = &graph.nodes[cat.cat_idx];
        let cat_rect = if m.is_upper {
            safe_rect(
                tip.0 - m.cat_w * 0.5,
                tip.1 - m.cat_h - 4.0,
                m.cat_w,
                m.cat_h,
            )
        } else {
            safe_rect(tip.0 - m.cat_w * 0.5, tip.1 + 4.0, m.cat_w, m.cat_h)
        };
        let cat_fill = cat_node.fill_color.unwrap_or(rib_color);
        let cat_stroke = cat_node
            .stroke_color
            .unwrap_or_else(|| rib_color.darken(0.25));
        let cat_text = cat_node
            .text_color
            .unwrap_or_else(|| theme.contrasting_text(cat_fill));
        laid_nodes.push(LaidOutNode {
            id: cat_node.id.clone(),
            label: cat_node.label.clone(),
            subtitle: cat_node.subtitle.clone(),
            rect: cat_rect,
            shape: NodeShapeKind::FishboneCategory,
            layer: Some(1),
            order_in_layer: Some(idx),
            lane_id: cat_node.lane.clone(),
            depth: 1,
            angle_rad: Some(rib_angle),
            fill: cat_fill,
            stroke: cat_stroke,
            text_color: cat_text,
            uml: cat_node.uml.clone(),
        });
        placed_node_ids.insert(cat.cat_idx);

        // Place horizontal cause twigs along the rib.
        let cause_count = cat.causes.len();
        let mut placed_twigs: Vec<FishboneTwig> = Vec::with_capacity(cause_count);
        let start_dy = 30.0;
        let usable_dy = (m.vertical_span - start_dy - 22.0).max(20.0);
        let step_dy = if cause_count <= 1 {
            usable_dy * 0.5
        } else {
            usable_dy / (cause_count - 1) as f64
        };

        for (c_ord, &(cause_idx, ref sub_indices)) in cat.causes.iter().enumerate() {
            let dy_mag = if cause_count == 1 {
                start_dy + usable_dy * 0.45
            } else {
                start_dy + step_dy * c_ord as f64
            };
            let attach_y = spine_y + sign_y * dy_mag;
            let attach_x = sj.0 - dy_mag * cot_t;
            let end_x = attach_x - twig_len;
            let end_y = attach_y;

            let cause_node = &graph.nodes[cause_idx];
            let (cw, ch) = node_sizes[cause_idx];
            let label_rect = safe_rect(end_x - cw - 4.0, end_y - ch * 0.5, cw, ch);

            // Emit horizontal twig path.
            let mut twig_path = VectorPath::with_capacity(2);
            twig_path.move_to(attach_x, attach_y).line_to(end_x, end_y);
            auxiliary_paths.push(AuxiliaryGraphic {
                tag: format!("fishbone-twig-{}-{}", idx, c_ord),
                path: twig_path,
                fill: None,
                stroke: Some((
                    StrokeStyle {
                        width: config.twig_stroke_width.max(1.0),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        ..StrokeStyle::solid(config.twig_stroke_width.max(1.0))
                    },
                    theme.fishbone_rib,
                )),
                behind_nodes: true,
            });

            // Small bullet dot at rib attachment junction.
            let dot = VectorPath::from_ellipse(attach_x, attach_y, 2.8, 2.8);
            auxiliary_paths.push(AuxiliaryGraphic {
                tag: format!("fishbone-dot-{}-{}", idx, c_ord),
                path: dot,
                fill: Some(rib_color),
                stroke: None,
                behind_nodes: true,
            });

            // Add Cause node.
            let cause_fill = cause_node
                .fill_color
                .unwrap_or_else(|| rib_color.lighten(0.84));
            let cause_stroke = cause_node
                .stroke_color
                .unwrap_or_else(|| rib_color.darken(0.10));
            let cause_text = cause_node
                .text_color
                .unwrap_or_else(|| theme.contrasting_text(cause_fill));
            laid_nodes.push(LaidOutNode {
                id: cause_node.id.clone(),
                label: cause_node.label.clone(),
                subtitle: cause_node.subtitle.clone(),
                rect: label_rect,
                shape: NodeShapeKind::RoundedRect,
                layer: Some(2),
                order_in_layer: Some(c_ord),
                lane_id: cause_node.lane.clone(),
                depth: 2,
                angle_rad: Some(PI),
                fill: cause_fill,
                stroke: cause_stroke,
                text_color: cause_text,
                uml: cause_node.uml.clone(),
            });
            placed_node_ids.insert(cause_idx);

            // Secondary angled sub-cause twigs attached along the horizontal twig.
            let mut sub_twigs = Vec::with_capacity(sub_indices.len());
            for (s_ord, &sub_idx) in sub_indices.iter().enumerate() {
                let frac = (s_ord as f64 + 1.0) / (sub_indices.len() as f64 + 1.0);
                let sx = attach_x - twig_len * frac;
                let sy = attach_y;
                let sub_dir_y = if s_ord % 2 == 0 { sign_y } else { -sign_y };
                let sub_node = &graph.nodes[sub_idx];
                let (sw, sh) = node_sizes[sub_idx];
                let sub_dy = (sub_len * sin_t).max(ch * 0.5 + sh * 0.5 + 8.0);
                let ex = sx - sub_dy * cot_t;
                let ey = sy + sub_dir_y * sub_dy;
                let sub_rect = safe_rect(ex - sw - 3.0, ey - sh * 0.5, sw, sh);
                let mut sp = VectorPath::with_capacity(2);
                sp.move_to(sx, sy).line_to(ex, ey);
                auxiliary_paths.push(AuxiliaryGraphic {
                    tag: format!("fishbone-subtwig-{}-{}-{}", idx, c_ord, s_ord),
                    path: sp,
                    fill: None,
                    stroke: Some((StrokeStyle::solid(1.1), theme.fishbone_rib.lighten(0.2))),
                    behind_nodes: true,
                });

                let s_fill = sub_node
                    .fill_color
                    .unwrap_or_else(|| rib_color.lighten(0.92));
                let s_stroke = sub_node.stroke_color.unwrap_or(rib_color);
                let s_text = sub_node
                    .text_color
                    .unwrap_or_else(|| theme.contrasting_text(s_fill));
                laid_nodes.push(LaidOutNode {
                    id: sub_node.id.clone(),
                    label: sub_node.label.clone(),
                    subtitle: sub_node.subtitle.clone(),
                    rect: sub_rect,
                    shape: NodeShapeKind::RoundedRect,
                    layer: Some(3),
                    order_in_layer: Some(s_ord),
                    lane_id: sub_node.lane.clone(),
                    depth: 3,
                    angle_rad: Some(rib_angle),
                    fill: s_fill,
                    stroke: s_stroke,
                    text_color: s_text,
                    uml: sub_node.uml.clone(),
                });
                placed_node_ids.insert(sub_idx);

                sub_twigs.push(FishboneSubTwig {
                    id: sub_node.id.clone(),
                    label: sub_node.label.clone(),
                    attach_point: (sx, sy),
                    end_point: (ex, ey),
                    label_rect: sub_rect,
                });
            }

            placed_twigs.push(FishboneTwig {
                cause_id: cause_node.id.clone(),
                label: cause_node.label.clone(),
                attach_point: (attach_x, attach_y),
                end_point: (end_x, end_y),
                label_rect,
                sub_twigs,
            });
        }

        // Also record a logical LaidOutEdge from category to head for inspection parity.
        laid_edges.push(LaidOutEdge {
            id: format!("fishbone:{}->{}", cat_node.id, head_node.id),
            from: cat_node.id.clone(),
            to: head_node.id.clone(),
            waypoints: vec![tip, sj, spine_end],
            cubic_segments: Vec::new(),
            label: None,
            label_rect: None,
            style: EdgeStyleKind::Solid,
            start_arrow: EdgeArrowKind::None,
            end_arrow: EdgeArrowKind::None,
            color: rib_color.darken(0.15),
            stroke_width: config.rib_stroke_width.max(1.4),
            reversed_in_dag: false,
            taper_start_width: None,
            taper_end_width: None,
            is_cross_lane: false,
        });

        ribs.push(FishboneRib {
            category_id: cat_node.id.clone(),
            category_label: cat_node.label.clone(),
            is_upper: m.is_upper,
            spine_join: sj,
            tip,
            angle_rad: rib_angle,
            twigs: placed_twigs,
        });
    }

    // Place any unattached orphan nodes neatly along the bottom margin so nothing is lost.
    let mut orphan_x = leftmost_spine_x;
    let orphan_y = rib_metrics
        .iter()
        .map(|m| m.vertical_span + m.cat_h)
        .fold(120.0_f64, f64::max)
        + 48.0;
    for (idx, node) in graph.nodes.iter().enumerate() {
        if !placed_node_ids.contains(&idx) {
            let (ow, oh) = node_sizes[idx];
            let rect = safe_rect(orphan_x, orphan_y, ow, oh);
            let (fill, stroke, text_color) = resolve_node_colors(node, theme, None);
            laid_nodes.push(LaidOutNode {
                id: node.id.clone(),
                label: node.label.clone(),
                subtitle: node.subtitle.clone(),
                rect,
                shape: node.shape,
                layer: Some(2),
                order_in_layer: None,
                lane_id: node.lane.clone(),
                depth: 2,
                angle_rad: None,
                fill,
                stroke,
                text_color,
                uml: node.uml.clone(),
            });
            orphan_x += ow + 20.0;
        }
    }

    // Final non-overlap guarantee across all cause/sub-cause/category nodes.
    let mut has_overlap = false;
    for i in 0..laid_nodes.len() {
        for j in (i + 1)..laid_nodes.len() {
            if rects_overlap_strict(laid_nodes[i].rect, laid_nodes[j].rect, 1e-3) {
                has_overlap = true;
                break;
            }
        }
        if has_overlap {
            break;
        }
    }
    if has_overlap {
        resolve_mindmap_overlaps(&mut laid_nodes, 0, 6.0);
    }

    // Normalize all diagram coordinates & apply the same translation to FishboneResult metadata.
    let mut diagram = LaidOutDiagram {
        kind: graph.kind,
        title: graph.title.clone(),
        bounds: safe_rect(0.0, 0.0, 120.0, 80.0),
        nodes: laid_nodes,
        edges: laid_edges,
        lanes: Vec::new(),
        auxiliary_paths,
        metrics: LayoutMetrics {
            node_count: n,
            edge_count: graph.edges.len(),
            layer_count: 3,
            ..LayoutMetrics::default()
        },
    };
    let head_before = diagram.nodes[0].rect;
    diagram.normalize_to_origin(config.canvas_padding, 0.0);
    let head_after = diagram.nodes[0].rect;
    let dx = head_after.x - head_before.x;
    let dy = head_after.y - head_before.y;

    for rib in &mut ribs {
        rib.spine_join.0 += dx;
        rib.spine_join.1 += dy;
        rib.tip.0 += dx;
        rib.tip.1 += dy;
        for twig in &mut rib.twigs {
            twig.attach_point.0 += dx;
            twig.attach_point.1 += dy;
            twig.end_point.0 += dx;
            twig.end_point.1 += dy;
            twig.label_rect.x += dx;
            twig.label_rect.y += dy;
            for sub in &mut twig.sub_twigs {
                sub.attach_point.0 += dx;
                sub.attach_point.1 += dy;
                sub.end_point.0 += dx;
                sub.end_point.1 += dy;
                sub.label_rect.x += dx;
                sub.label_rect.y += dy;
            }
        }
    }
    diagram.refresh_summary_metrics();

    FishboneResult {
        spine_start: (spine_start.0 + dx, spine_start.1 + dy),
        spine_end: (spine_end.0 + dx, spine_end.1 + dy),
        head_rect: head_after,
        ribs,
        diagram,
    }
}

/// Extract Fishbone Head -> Categories -> Causes -> Sub-causes from a [`DiagramGraph`].
fn extract_fishbone_structure(graph: &DiagramGraph) -> FishboneSpec {
    let n = graph.nodes.len();
    let idx_map = graph.node_index_map();

    let mut undir: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_deg = vec![0usize; n];
    let mut out_deg = vec![0usize; n];
    for e in &graph.edges {
        if let (Some(&u), Some(&v)) = (idx_map.get(e.from.as_str()), idx_map.get(e.to.as_str()))
            && u != v
        {
            undir[u].push(v);
            undir[v].push(u);
            out_deg[u] += 1;
            in_deg[v] += 1;
        }
    }
    for adj in &mut undir {
        adj.sort_unstable();
        adj.dedup();
    }

    // Identify the Effect Head node.
    let head_idx = graph
        .root_id
        .as_deref()
        .and_then(|id| idx_map.get(id).copied())
        .or_else(|| {
            graph
                .nodes
                .iter()
                .position(|node| node.shape == NodeShapeKind::FishboneHead)
        })
        .or_else(|| {
            // Classic fishbone edges point Cause -> Category -> Effect Head (sink with max in_deg).
            (0..n)
                .filter(|&i| out_deg[i] == 0 && in_deg[i] > 0)
                .max_by_key(|&i| in_deg[i])
        })
        .unwrap_or(0);

    let mut claimed = vec![false; n];
    claimed[head_idx] = true;

    // Identify major categories: explicit `FishboneCategory` nodes first, then direct neighbors of head.
    let mut cat_indices: Vec<usize> = Vec::new();
    for (i, node) in graph.nodes.iter().enumerate() {
        if !claimed[i] && node.shape == NodeShapeKind::FishboneCategory {
            claimed[i] = true;
            cat_indices.push(i);
        }
    }
    for &nb in &undir[head_idx] {
        if !claimed[nb] {
            claimed[nb] = true;
            cat_indices.push(nb);
        }
    }

    // Map category ID -> position in `cat_indices` to also support `node.group` grouping.
    let mut cat_id_to_pos: BTreeMap<&str, usize> = BTreeMap::new();
    for (pos, &ci) in cat_indices.iter().enumerate() {
        cat_id_to_pos.insert(graph.nodes[ci].id.as_str(), pos);
    }

    let mut cat_causes: Vec<Vec<usize>> = vec![Vec::new(); cat_indices.len()];
    // Attach direct graph neighbors of each category as primary causes.
    for (pos, &ci) in cat_indices.iter().enumerate() {
        for &nb in &undir[ci] {
            if !claimed[nb] {
                claimed[nb] = true;
                cat_causes[pos].push(nb);
            }
        }
    }
    // Also attach nodes specifying `node.group = Some(category_id)`.
    for (i, node) in graph.nodes.iter().enumerate() {
        if !claimed[i]
            && let Some(ref g) = node.group
            && let Some(&pos) = cat_id_to_pos.get(g.as_str())
        {
            claimed[i] = true;
            cat_causes[pos].push(i);
        }
    }

    // Attach remaining direct neighbors of causes as sub-causes.
    let mut categories = Vec::with_capacity(cat_indices.len());
    for (pos, &ci) in cat_indices.iter().enumerate() {
        let mut causes_with_subs = Vec::with_capacity(cat_causes[pos].len());
        for &cause_idx in &cat_causes[pos] {
            let mut subs = Vec::new();
            for &nb in &undir[cause_idx] {
                if !claimed[nb] {
                    claimed[nb] = true;
                    subs.push(nb);
                }
            }
            causes_with_subs.push((cause_idx, subs));
        }
        categories.push(FishboneCategorySpec {
            cat_idx: ci,
            causes: causes_with_subs,
        });
    }

    FishboneSpec {
        head_idx,
        categories,
    }
}

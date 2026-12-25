//! Deterministic Force-Directed Network Layout (Fruchterman-Reingold + Barnes-Hut O(N log N)
//! Quadtree + Kamada-Kawai Stress Minimization) and Multi-Port Spline / Force-Directed Edge
//! Bundling (FDEB) Router with Non-Overlapping Edge-Label Box Placement.
//!
//! 100% deterministic and `wasm32`-safe: uses an embedded [`SplitMix64`] fixed-seed PRNG
//! and `BTreeMap`/`BTreeSet` collections with zero `std::time` or OS entropy dependencies.

use crate::renderer::shapes::diagram_pro::{
    CubicSegment, DiagramEdge, DiagramGraph, DiagramTheme, EdgeRouteStyle, LaidOutDiagram,
    LaidOutEdge, LaidOutNode, LayoutMetrics, PortAnchor, auto_size_node, estimate_text_width_px,
    normalize_or_default, polyline_to_smooth_cubics, port_anchor_point, rect_center, rect_expand,
    rects_overlap_strict, resolve_node_colors, safe_rect,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::f64::consts::PI;

// ============================================================================
// Deterministic Fixed-Seed PRNG (SplitMix64)
// ============================================================================

/// Fast, 100% deterministic, platform-independent 64-bit SplitMix64 PRNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Deterministic uniform float in `[0.0, 1.0)`.
    pub fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    /// Deterministic uniform float in `[-1.0, 1.0)`.
    pub fn next_signed(&mut self) -> f64 {
        self.next_f64() * 2.0 - 1.0
    }
}

// ============================================================================
// Force Layout & Edge Routing Configuration Types
// ============================================================================

/// Force-directed layout solver mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForceAlgorithm {
    /// Fruchterman-Reingold simulated annealing accelerated with Barnes-Hut O(N log N) quadtree.
    #[default]
    FruchtermanReingoldBarnesHut,
    /// Kamada-Kawai all-pairs shortest-path spring stress minimization via Newton-Raphson.
    KamadaKawai,
    /// Barnes-Hut FR global warm-start followed by Kamada-Kawai local stress polish.
    HybridFrKk,
}

/// Configuration for [`layout_force_network`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForceLayoutConfig {
    pub algorithm: ForceAlgorithm,
    pub seed: u64,
    pub iterations: usize,
    pub ideal_edge_length: f64,
    /// Barnes-Hut multipole opening angle threshold `θ` (typically `0.5..=0.8`).
    pub barnes_hut_theta: f64,
    pub repulsion_strength: f64,
    pub attraction_strength: f64,
    pub gravity_strength: f64,
    pub initial_temperature: f64,
    pub cooling_factor: f64,
    pub min_node_clearance: f64,
    pub canvas_padding: f64,
    pub enable_edge_bundling: bool,
    pub bundling_strength: f64,
}

impl Default for ForceLayoutConfig {
    fn default() -> Self {
        Self {
            algorithm: ForceAlgorithm::FruchtermanReingoldBarnesHut,
            seed: 0x5EED_D1A6_2026_0001,
            iterations: 160,
            ideal_edge_length: 145.0,
            barnes_hut_theta: 0.65,
            repulsion_strength: 1.0,
            attraction_strength: 1.0,
            gravity_strength: 0.06,
            initial_temperature: 90.0,
            cooling_factor: 0.965,
            min_node_clearance: 16.0,
            canvas_padding: 32.0,
            enable_edge_bundling: false,
            bundling_strength: 0.55,
        }
    }
}

/// Configuration for multi-port spline routing & force-directed edge bundling (FDEB).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeRoutingConfig {
    pub enable_bundling: bool,
    pub bundling_subdivisions: usize,
    pub bundling_iterations: usize,
    pub bundling_step_size: f64,
    pub bundling_spring_k: f64,
    pub compatibility_threshold: f64,
    pub parallel_edge_gap: f64,
    pub spline_tension: f64,
    pub port_margin_fraction: f64,
}

impl Default for EdgeRoutingConfig {
    fn default() -> Self {
        Self {
            enable_bundling: false,
            bundling_subdivisions: 7,
            bundling_iterations: 28,
            bundling_step_size: 0.08,
            bundling_spring_k: 0.12,
            compatibility_threshold: 0.48,
            parallel_edge_gap: 22.0,
            spline_tension: 0.30,
            port_margin_fraction: 0.18,
        }
    }
}

/// Assigned port anchors & fractional slots along node borders for a single edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortAssignment {
    pub source_side: PortAnchor,
    pub source_slot: f64,
    pub target_side: PortAnchor,
    pub target_slot: f64,
    pub source_point: (f64, f64),
    pub source_normal: (f64, f64),
    pub target_point: (f64, f64),
    pub target_normal: (f64, f64),
}

/// Diagnostics collected during Force-Directed Edge Bundling (`bundle_edges_fdeb`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeBundlingStats {
    pub edges_processed: usize,
    pub compatible_pairs: usize,
    pub average_control_displacement: f64,
}

/// Complete result of [`layout_force_network`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForceLayoutResult {
    pub algorithm: ForceAlgorithm,
    pub seed: u64,
    pub iterations_run: usize,
    pub final_energy: f64,
    pub quadtree_node_count: usize,
    pub quadtree_max_depth: usize,
    pub bundling_stats: EdgeBundlingStats,
    pub diagram: LaidOutDiagram,
}

// ============================================================================
// Barnes-Hut O(N log N) Quadtree Repulsion Engine
// ============================================================================

const QUADTREE_MAX_DEPTH: usize = 22;

#[derive(Debug, Clone)]
struct QuadNode {
    cx: f64,
    cy: f64,
    half_size: f64,
    com_x: f64,
    com_y: f64,
    total_mass: f64,
    /// Single body stored in a leaf, or `None` when subdivided / empty.
    body: Option<usize>,
    /// Overflow bucket for bodies at `QUADTREE_MAX_DEPTH` (prevents infinite subdivision on ties).
    overflow: Vec<usize>,
    /// Children quadrants `[NW, NE, SW, SE]`.
    children: [Option<usize>; 4],
}

impl QuadNode {
    fn empty(cx: f64, cy: f64, half_size: f64) -> Self {
        Self {
            cx,
            cy,
            half_size,
            com_x: cx,
            com_y: cy,
            total_mass: 0.0,
            body: None,
            overflow: Vec::new(),
            children: [None; 4],
        }
    }

    fn is_internal(&self) -> bool {
        self.children.iter().any(Option::is_some)
    }

    fn quadrant_index(&self, x: f64, y: f64) -> usize {
        let east = usize::from(x >= self.cx);
        let south = usize::from(y >= self.cy);
        (south << 1) | east
    }

    fn child_center(&self, quad: usize) -> (f64, f64, f64) {
        let quarter = self.half_size * 0.5;
        let dx = if (quad & 1) != 0 { quarter } else { -quarter };
        let dy = if (quad & 2) != 0 { quarter } else { -quarter };
        (self.cx + dx, self.cy + dy, quarter)
    }
}

/// Arena-allocated 2D Barnes-Hut quadtree for O(N log N) all-pairs repulsive force evaluation.
#[derive(Debug, Clone)]
pub struct BarnesHutQuadTree {
    nodes: Vec<QuadNode>,
    positions: Vec<(f64, f64)>,
    masses: Vec<f64>,
    max_depth_reached: usize,
}

impl BarnesHutQuadTree {
    /// Build a Barnes-Hut quadtree enclosing all `positions` with per-vertex `masses`.
    pub fn build(positions: &[(f64, f64)], masses: &[f64]) -> Self {
        if positions.is_empty() {
            return Self {
                nodes: Vec::new(),
                positions: Vec::new(),
                masses: Vec::new(),
                max_depth_reached: 0,
            };
        }

        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(x, y) in positions {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        let cx = 0.5 * (min_x + max_x);
        let cy = 0.5 * (min_y + max_y);
        let half_size = (0.5 * (max_x - min_x).max(max_y - min_y)).max(1.0) + 1.0;

        let mut qt = Self {
            nodes: Vec::with_capacity(positions.len() * 2 + 4),
            positions: positions.to_vec(),
            masses: masses.to_vec(),
            max_depth_reached: 0,
        };
        qt.nodes.push(QuadNode::empty(cx, cy, half_size));

        for (i, &(x, y)) in positions.iter().enumerate() {
            let m = masses.get(i).copied().unwrap_or(1.0).max(0.1);
            if x.is_finite() && y.is_finite() {
                qt.insert(0, i, x, y, m, 0);
            }
        }
        qt
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn max_depth(&self) -> usize {
        self.max_depth_reached
    }

    pub fn total_mass(&self) -> f64 {
        self.nodes.first().map_or(0.0, |n| n.total_mass)
    }

    fn insert(&mut self, node_idx: usize, body_idx: usize, x: f64, y: f64, m: f64, depth: usize) {
        if depth > self.max_depth_reached {
            self.max_depth_reached = depth;
        }
        // Update center of mass incrementally.
        let prev_mass = self.nodes[node_idx].total_mass;
        let new_mass = prev_mass + m;
        if new_mass > 1e-12 {
            self.nodes[node_idx].com_x =
                (self.nodes[node_idx].com_x * prev_mass + x * m) / new_mass;
            self.nodes[node_idx].com_y =
                (self.nodes[node_idx].com_y * prev_mass + y * m) / new_mass;
            self.nodes[node_idx].total_mass = new_mass;
        }

        if self.nodes[node_idx].is_internal() {
            let q = self.nodes[node_idx].quadrant_index(x, y);
            let child = self.get_or_create_child(node_idx, q);
            self.insert(child, body_idx, x, y, m, depth + 1);
            return;
        }

        match self.nodes[node_idx].body {
            None => {
                self.nodes[node_idx].body = Some(body_idx);
            }
            Some(existing_idx) => {
                if depth >= QUADTREE_MAX_DEPTH {
                    self.nodes[node_idx].overflow.push(body_idx);
                    return;
                }
                // Subdivide leaf and push both existing and new body into child quadrants.
                self.nodes[node_idx].body = None;
                let (ex, ey) = self.positions[existing_idx];
                let em = self
                    .masses
                    .get(existing_idx)
                    .copied()
                    .unwrap_or(1.0)
                    .max(0.1);
                let q_existing = self.nodes[node_idx].quadrant_index(ex, ey);
                let c_existing = self.get_or_create_child(node_idx, q_existing);
                self.insert(c_existing, existing_idx, ex, ey, em, depth + 1);

                let q_new = self.nodes[node_idx].quadrant_index(x, y);
                let c_new = self.get_or_create_child(node_idx, q_new);
                self.insert(c_new, body_idx, x, y, m, depth + 1);
            }
        }
    }

    fn get_or_create_child(&mut self, parent_idx: usize, quad: usize) -> usize {
        if let Some(c) = self.nodes[parent_idx].children[quad] {
            return c;
        }
        let (ccx, ccy, chalf) = self.nodes[parent_idx].child_center(quad);
        let new_idx = self.nodes.len();
        self.nodes.push(QuadNode::empty(ccx, ccy, chalf));
        self.nodes[parent_idx].children[quad] = Some(new_idx);
        new_idx
    }

    /// Evaluate repulsive force vector `(fx, fy)` exerted on `body_idx` at `(x, y)` using
    /// opening threshold `theta` (`size / dist < theta` uses multipole center-of-mass).
    pub fn repulsive_force(
        &self,
        body_idx: usize,
        x: f64,
        y: f64,
        theta: f64,
        k_sq: f64,
    ) -> (f64, f64) {
        if self.nodes.is_empty() {
            return (0.0, 0.0);
        }
        let theta_clamped = theta.clamp(0.1, 1.5);
        let mut fx = 0.0;
        let mut fy = 0.0;
        let mut stack = vec![0usize];

        while let Some(ni) = stack.pop() {
            let node = &self.nodes[ni];
            if node.total_mass <= 0.0 {
                continue;
            }
            if !node.is_internal() {
                if let Some(other) = node.body
                    && other != body_idx
                {
                    let (ox, oy) = self.positions[other];
                    let om = self.masses.get(other).copied().unwrap_or(1.0).max(0.1);
                    let (dfx, dfy) = pair_repulsion(x, y, ox, oy, om, k_sq);
                    fx += dfx;
                    fy += dfy;
                }
                for &other in &node.overflow {
                    if other != body_idx {
                        let (ox, oy) = self.positions[other];
                        let om = self.masses.get(other).copied().unwrap_or(1.0).max(0.1);
                        let (dfx, dfy) = pair_repulsion(x, y, ox, oy, om, k_sq);
                        fx += dfx;
                        fy += dfy;
                    }
                }
                continue;
            }

            let dx = x - node.com_x;
            let dy = y - node.com_y;
            let dist = dx.hypot(dy);
            let width = node.half_size * 2.0;
            if dist > 1e-6 && (width / dist) < theta_clamped {
                let (dfx, dfy) =
                    pair_repulsion(x, y, node.com_x, node.com_y, node.total_mass, k_sq);
                fx += dfx;
                fy += dfy;
            } else {
                for ci in node.children.into_iter().flatten() {
                    stack.push(ci);
                }
            }
        }
        (fx, fy)
    }
}

#[inline]
fn pair_repulsion(x: f64, y: f64, ox: f64, oy: f64, other_mass: f64, k_sq: f64) -> (f64, f64) {
    let dx = x - ox;
    let dy = y - oy;
    let dist_sq = (dx * dx + dy * dy).max(4.0);
    let dist = dist_sq.sqrt();
    // Fruchterman-Reingold repulsive magnitude: `f_r(d) = (k^2 / d) * mass`.
    let mag = (k_sq * other_mass) / dist;
    (dx / dist * mag, dy / dist * mag)
}

// ============================================================================
// Force-Directed Network Layout Orchestrator
// ============================================================================

/// Execute deterministic force-directed network layout on `graph` using Fruchterman-Reingold
/// (with Barnes-Hut quadtree), Kamada-Kawai stress minimization, or Hybrid FR+KK, followed by
/// overlap removal and multi-port spline / edge-bundling routing.
pub fn layout_force_network(
    graph: &DiagramGraph,
    config: &ForceLayoutConfig,
    theme: &DiagramTheme,
) -> ForceLayoutResult {
    let n = graph.nodes.len();
    if n == 0 {
        return ForceLayoutResult {
            algorithm: config.algorithm,
            seed: config.seed,
            iterations_run: 0,
            final_energy: 0.0,
            quadtree_node_count: 0,
            quadtree_max_depth: 0,
            bundling_stats: EdgeBundlingStats::default(),
            diagram: LaidOutDiagram::empty(graph.kind, graph.title.clone()),
        };
    }

    let idx_map = graph.node_index_map();
    let sizes: Vec<(f64, f64)> = graph
        .nodes
        .iter()
        .map(|node| auto_size_node(node, theme))
        .collect();
    let masses: Vec<f64> = graph
        .nodes
        .iter()
        .map(|node| node.weight.clamp(0.25, 10.0))
        .collect();
    let pinned: Vec<bool> = graph
        .nodes
        .iter()
        .map(|node| node.pinned_pos.is_some())
        .collect();

    let edges_idx: Vec<(usize, usize, f64)> = graph
        .edges
        .iter()
        .filter_map(|e| {
            let &u = idx_map.get(e.from.as_str())?;
            let &v = idx_map.get(e.to.as_str())?;
            if u != v {
                Some((u, v, e.weight.clamp(0.1, 10.0)))
            } else {
                None
            }
        })
        .collect();

    let mut positions =
        initial_deterministic_positions(graph, config.ideal_edge_length, config.seed);

    let iterations_run;
    let final_energy;
    let last_qt_nodes;
    let last_qt_depth;

    match config.algorithm {
        ForceAlgorithm::FruchtermanReingoldBarnesHut => {
            let (iters, energy, qn, qd) = run_fr_barnes_hut(
                &mut positions,
                &masses,
                &pinned,
                &edges_idx,
                config,
                config.iterations,
            );
            iterations_run = iters;
            final_energy = energy;
            last_qt_nodes = qn;
            last_qt_depth = qd;
        }
        ForceAlgorithm::KamadaKawai => {
            let (iters, energy) = run_kamada_kawai(
                &mut positions,
                &pinned,
                &edges_idx,
                config.ideal_edge_length,
                config.iterations.max(40),
            );
            iterations_run = iters;
            final_energy = energy;
            let qt = BarnesHutQuadTree::build(&positions, &masses);
            last_qt_nodes = qt.node_count();
            last_qt_depth = qt.max_depth();
        }
        ForceAlgorithm::HybridFrKk => {
            let fr_iters = (config.iterations * 6 / 10).max(20);
            let (it1, e1, qn, qd) = run_fr_barnes_hut(
                &mut positions,
                &masses,
                &pinned,
                &edges_idx,
                config,
                fr_iters,
            );
            last_qt_nodes = qn;
            last_qt_depth = qd;
            if n <= 96 {
                let kk_iters = (config.iterations - fr_iters).max(24);
                let (it2, e2) = run_kamada_kawai(
                    &mut positions,
                    &pinned,
                    &edges_idx,
                    config.ideal_edge_length,
                    kk_iters,
                );
                iterations_run = it1 + it2;
                final_energy = e2;
            } else {
                iterations_run = it1;
                final_energy = e1;
            }
        }
    }

    // Build initial node rectangles and resolve any bounding-box overlaps cleanly.
    let mut node_rects: Vec<RectPx> = (0..n)
        .map(|i| {
            let (w, h) = sizes[i];
            let (cx, cy) = positions[i];
            safe_rect(cx - w * 0.5, cy - h * 0.5, w, h)
        })
        .collect();
    resolve_node_overlaps(&mut node_rects, &pinned, config.min_node_clearance.max(6.0));

    let mut laid_nodes: Vec<LaidOutNode> = Vec::with_capacity(n);
    for (i, node) in graph.nodes.iter().enumerate() {
        let (fill, stroke, text_color) = resolve_node_colors(node, theme, None);
        laid_nodes.push(LaidOutNode {
            id: node.id.clone(),
            label: node.label.clone(),
            subtitle: node.subtitle.clone(),
            rect: node_rects[i],
            shape: node.shape,
            layer: None,
            order_in_layer: None,
            lane_id: node.lane.clone(),
            depth: 0,
            angle_rad: None,
            fill,
            stroke,
            text_color,
            uml: node.uml.clone(),
        });
    }

    // Route edges with multi-port slot distribution & optional force-directed edge bundling.
    let routing_cfg = EdgeRoutingConfig {
        enable_bundling: config.enable_edge_bundling,
        bundling_step_size: (0.04 + 0.08 * config.bundling_strength.clamp(0.0, 1.0)),
        ..EdgeRoutingConfig::default()
    };
    let (mut laid_edges, bundling_stats) =
        route_diagram_edges(graph, &laid_nodes, &routing_cfg, theme);
    place_edge_labels(&mut laid_edges, &node_rects, theme);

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
            force_iterations: iterations_run,
            final_energy,
            ..LayoutMetrics::default()
        },
    };
    diagram.normalize_to_origin(config.canvas_padding, 0.0);
    diagram.refresh_summary_metrics();

    ForceLayoutResult {
        algorithm: config.algorithm,
        seed: config.seed,
        iterations_run,
        final_energy,
        quadtree_node_count: last_qt_nodes,
        quadtree_max_depth: last_qt_depth,
        bundling_stats,
        diagram,
    }
}

/// Deterministic golden-angle Fibonacci spiral + reproducible SplitMix64 jitter placement.
fn initial_deterministic_positions(
    graph: &DiagramGraph,
    ideal_len: f64,
    seed: u64,
) -> Vec<(f64, f64)> {
    let n = graph.nodes.len();
    let mut rng = SplitMix64::new(seed);
    let golden_angle = PI * (3.0 - 5.0_f64.sqrt());
    let scale = ideal_len.max(60.0) * 0.72;
    let mut pos = Vec::with_capacity(n);
    for (i, node) in graph.nodes.iter().enumerate() {
        if let Some((px, py)) = node.pinned_pos {
            pos.push((px, py));
        } else {
            let r = scale * ((i as f64 + 0.5).sqrt());
            let theta = (i as f64) * golden_angle;
            let jx = rng.next_signed() * 6.0;
            let jy = rng.next_signed() * 6.0;
            pos.push((r * theta.cos() + jx, r * theta.sin() + jy));
        }
    }
    pos
}

/// Fruchterman-Reingold simulated annealing loop using Barnes-Hut quadtree repulsion.
fn run_fr_barnes_hut(
    positions: &mut [(f64, f64)],
    masses: &[f64],
    pinned: &[bool],
    edges: &[(usize, usize, f64)],
    config: &ForceLayoutConfig,
    max_iters: usize,
) -> (usize, f64, usize, usize) {
    let n = positions.len();
    if n <= 1 || max_iters == 0 {
        let qt = BarnesHutQuadTree::build(positions, masses);
        return (0, 0.0, qt.node_count(), qt.max_depth());
    }

    let k = config.ideal_edge_length.max(40.0);
    let k_sq = k * k * config.repulsion_strength.max(0.1);
    let attr_gain = config.attraction_strength.max(0.1);
    let gravity = config.gravity_strength.max(0.0);
    let cooling = config.cooling_factor.clamp(0.80, 0.995);
    let mut temp = config.initial_temperature.max(12.0);

    let mut disp = vec![(0.0, 0.0); n];
    let mut iters_done = 0usize;
    let mut energy = 0.0;
    let mut last_qt_nodes = 0usize;
    let mut last_qt_depth = 0usize;

    for iter in 0..max_iters {
        iters_done = iter + 1;
        let qt = BarnesHutQuadTree::build(positions, masses);
        last_qt_nodes = qt.node_count();
        last_qt_depth = qt.max_depth();

        // 1. Barnes-Hut O(N log N) repulsive forces + weak central gravity.
        for i in 0..n {
            let (x, y) = positions[i];
            let (rfx, rfy) = qt.repulsive_force(i, x, y, config.barnes_hut_theta, k_sq);
            disp[i] = (rfx - x * gravity, rfy - y * gravity);
        }

        // 2. Attractive spring forces along edges: `f_a(d) = (d^2 / k) * weight`.
        for &(u, v, w) in edges {
            let dx = positions[v].0 - positions[u].0;
            let dy = positions[v].1 - positions[u].1;
            let dist = dx.hypot(dy).max(1e-4);
            let mag = (dist * dist / k) * attr_gain * w;
            let fx = (dx / dist) * mag;
            let fy = (dy / dist) * mag;
            disp[u].0 += fx;
            disp[u].1 += fy;
            disp[v].0 -= fx;
            disp[v].1 -= fy;
        }

        // 3. Temperature-clamped integration.
        let mut step_energy = 0.0;
        let mut max_move = 0.0_f64;
        for i in 0..n {
            if pinned[i] {
                continue;
            }
            let (dx, dy) = disp[i];
            let len = dx.hypot(dy);
            if len > 1e-9 && len.is_finite() {
                let capped = len.min(temp);
                let mx = (dx / len) * capped;
                let my = (dy / len) * capped;
                positions[i].0 += mx;
                positions[i].1 += my;
                step_energy += capped * capped;
                max_move = max_move.max(capped);
            }
        }
        energy = step_energy;
        temp *= cooling;
        if max_move < 0.08 && iter >= 16 {
            break;
        }
    }

    (iters_done, energy, last_qt_nodes, last_qt_depth)
}

/// Kamada-Kawai all-pairs shortest-path spring stress minimization via Newton-Raphson.
fn run_kamada_kawai(
    positions: &mut [(f64, f64)],
    pinned: &[bool],
    edges: &[(usize, usize, f64)],
    ideal_edge_len: f64,
    max_iters: usize,
) -> (usize, f64) {
    let n = positions.len();
    if n <= 1 || max_iters == 0 {
        return (0, 0.0);
    }

    let dist_mat = all_pairs_shortest_paths(n, edges);
    let max_finite_d = dist_mat
        .iter()
        .flat_map(|row| row.iter())
        .copied()
        .filter(|&d| d < usize::MAX)
        .max()
        .unwrap_or(1)
        .max(1);
    let disconnected_d = (max_finite_d + 1) as f64;
    let l0 = ideal_edge_len.max(50.0);
    let spring_const = 1.0;

    let mut l_mat = vec![vec![0.0; n]; n];
    let mut k_mat = vec![vec![0.0; n]; n];
    for i in 0..n {
        for j in 0..n {
            if i == j {
                continue;
            }
            let d = if dist_mat[i][j] < usize::MAX {
                dist_mat[i][j] as f64
            } else {
                disconnected_d
            };
            l_mat[i][j] = l0 * d;
            k_mat[i][j] = spring_const / (d * d);
        }
    }

    let mut iters_done = 0usize;
    for iter in 0..max_iters {
        iters_done = iter + 1;
        // Pick unpinned vertex with maximum gradient magnitude `Δ_m`.
        let mut best_m = None;
        let mut best_delta = 0.0;
        for (m, &is_pinned) in pinned.iter().enumerate() {
            if is_pinned {
                continue;
            }
            let (gx, gy) = kk_gradient(m, positions, &l_mat, &k_mat);
            let delta = gx.hypot(gy);
            if delta > best_delta {
                best_delta = delta;
                best_m = Some(m);
            }
        }
        let Some(m) = best_m else {
            break;
        };
        if best_delta < 1e-3 {
            break;
        }

        // Inner Newton-Raphson coordinate descent steps on vertex `m`.
        for _inner in 0..8 {
            let (gx, gy) = kk_gradient(m, positions, &l_mat, &k_mat);
            if gx.hypot(gy) < 1e-3 {
                break;
            }
            let (hxx, hxy, hyy) = kk_hessian(m, positions, &l_mat, &k_mat);
            // Solve 2x2 linear system `H * [dx, dy]^T = -[gx, gy]^T` with diagonal damping.
            let damp = 1e-3;
            let a = hxx + damp;
            let b = hxy;
            let c = hyy + damp;
            let det = a * c - b * b;
            if det.abs() <= 1e-12 || !det.is_finite() {
                break;
            }
            let mut dx = (-gx * c + gy * b) / det;
            let mut dy = (-gy * a + gx * b) / det;
            let step_len = dx.hypot(dy);
            let max_step = l0 * 0.75;
            if step_len > max_step {
                dx = dx / step_len * max_step;
                dy = dy / step_len * max_step;
            }
            if dx.is_finite() && dy.is_finite() {
                positions[m].0 += dx;
                positions[m].1 += dy;
            }
        }
    }

    let energy = kk_total_energy(positions, &l_mat, &k_mat);
    (iters_done, energy)
}

fn all_pairs_shortest_paths(n: usize, edges: &[(usize, usize, f64)]) -> Vec<Vec<usize>> {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v, _) in edges {
        if u < n && v < n && u != v {
            adj[u].push(v);
            adj[v].push(u);
        }
    }
    let mut dist = vec![vec![usize::MAX; n]; n];
    for (src, dist_row) in dist.iter_mut().enumerate().take(n) {
        dist_row[src] = 0;
        let mut q = VecDeque::new();
        q.push_back(src);
        while let Some(u) = q.pop_front() {
            let du = dist_row[u];
            for &v in &adj[u] {
                if dist_row[v] == usize::MAX {
                    dist_row[v] = du + 1;
                    q.push_back(v);
                }
            }
        }
    }
    dist
}

fn kk_gradient(m: usize, pos: &[(f64, f64)], l_mat: &[Vec<f64>], k_mat: &[Vec<f64>]) -> (f64, f64) {
    let (xm, ym) = pos[m];
    let mut gx = 0.0;
    let mut gy = 0.0;
    for (i, &(xi, yi)) in pos.iter().enumerate() {
        if i == m {
            continue;
        }
        let dx = xm - xi;
        let dy = ym - yi;
        let dist = dx.hypot(dy).max(1e-3);
        let factor = k_mat[m][i] * (1.0 - l_mat[m][i] / dist);
        gx += factor * dx;
        gy += factor * dy;
    }
    (gx, gy)
}

fn kk_hessian(
    m: usize,
    pos: &[(f64, f64)],
    l_mat: &[Vec<f64>],
    k_mat: &[Vec<f64>],
) -> (f64, f64, f64) {
    let (xm, ym) = pos[m];
    let mut hxx = 0.0;
    let mut hxy = 0.0;
    let mut hyy = 0.0;
    for (i, &(xi, yi)) in pos.iter().enumerate() {
        if i == m {
            continue;
        }
        let dx = xm - xi;
        let dy = ym - yi;
        let d2 = (dx * dx + dy * dy).max(1e-4);
        let d3 = d2 * d2.sqrt();
        let k = k_mat[m][i];
        let l = l_mat[m][i];
        hxx += k * (1.0 - l * dy * dy / d3);
        hyy += k * (1.0 - l * dx * dx / d3);
        hxy += k * (l * dx * dy / d3);
    }
    (hxx, hxy, hyy)
}

fn kk_total_energy(pos: &[(f64, f64)], l_mat: &[Vec<f64>], k_mat: &[Vec<f64>]) -> f64 {
    let n = pos.len();
    let mut energy = 0.0;
    for i in 0..n {
        for j in (i + 1)..n {
            let d = (pos[i].0 - pos[j].0).hypot(pos[i].1 - pos[j].1);
            let diff = d - l_mat[i][j];
            energy += 0.5 * k_mat[i][j] * diff * diff;
        }
    }
    energy
}

/// Iteratively separate any overlapping rectangles by minimum separating-axis displacement
/// plus `min_clearance`, respecting `pinned` nodes.
pub fn resolve_node_overlaps(rects: &mut [RectPx], pinned: &[bool], min_clearance: f64) {
    let n = rects.len();
    if n <= 1 {
        return;
    }
    let gap = min_clearance.max(2.0);
    for _pass in 0..80 {
        let mut any = false;
        for i in 0..n {
            for j in (i + 1)..n {
                let a = rects[i];
                let b = rects[j];
                let (acx, acy) = rect_center(a);
                let (bcx, bcy) = rect_center(b);
                let dx = bcx - acx;
                let dy = bcy - acy;
                let ox = 0.5 * (a.width + b.width) + gap - dx.abs();
                let oy = 0.5 * (a.height + b.height) + gap - dy.abs();
                if ox > 0.0 && oy > 0.0 {
                    any = true;
                    let (sx, sy) = if ox <= oy {
                        let sgn = if dx >= 0.0 { 1.0 } else { -1.0 };
                        (sgn * (ox + 0.25), 0.0)
                    } else {
                        let sgn = if dy >= 0.0 { 1.0 } else { -1.0 };
                        (0.0, sgn * (oy + 0.25))
                    };
                    let pin_i = pinned.get(i).copied().unwrap_or(false);
                    let pin_j = pinned.get(j).copied().unwrap_or(false);
                    match (pin_i, pin_j) {
                        (true, false) => {
                            rects[j].x += sx;
                            rects[j].y += sy;
                        }
                        (false, true) => {
                            rects[i].x -= sx;
                            rects[i].y -= sy;
                        }
                        _ => {
                            rects[i].x -= sx * 0.5;
                            rects[i].y -= sy * 0.5;
                            rects[j].x += sx * 0.5;
                            rects[j].y += sy * 0.5;
                        }
                    }
                }
            }
        }
        if !any {
            break;
        }
    }
}

// ============================================================================
// Multi-Port Slot Allocator, Spline Router & Force-Directed Edge Bundling (FDEB)
// ============================================================================

/// Assign evenly distributed multi-port attachment sides and coordinates along every node
/// border so incident edges never pile onto a single point.
pub fn assign_multi_ports(
    edges: &[DiagramEdge],
    nodes: &[LaidOutNode],
    port_margin_fraction: f64,
) -> Vec<Option<PortAssignment>> {
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, n) in nodes.iter().enumerate() {
        id_to_idx.insert(n.id.as_str(), idx);
    }

    let margin = port_margin_fraction.clamp(0.08, 0.35);
    let span = (1.0 - 2.0 * margin).max(0.1);

    // Step 1: Resolve source/target side for every valid non-self edge.
    let mut raw_sides: Vec<Option<(usize, usize, PortAnchor, PortAnchor)>> =
        vec![None; edges.len()];
    type PortBucketMap = BTreeMap<(usize, PortAnchor), Vec<(usize, bool, f64)>>;
    let mut buckets: PortBucketMap = BTreeMap::new();

    for (ei, edge) in edges.iter().enumerate() {
        let (Some(&u), Some(&v)) = (
            id_to_idx.get(edge.from.as_str()),
            id_to_idx.get(edge.to.as_str()),
        ) else {
            continue;
        };
        if u == v {
            continue;
        }
        let cu = rect_center(nodes[u].rect);
        let cv = rect_center(nodes[v].rect);
        let dx = cv.0 - cu.0;
        let dy = cv.1 - cu.1;

        let auto_src = dominant_port_side(dx, dy);
        let auto_dst = dominant_port_side(-dx, -dy);
        let src_side = if edge.source_port != PortAnchor::Auto {
            edge.source_port
        } else {
            auto_src
        };
        let dst_side = if edge.target_port != PortAnchor::Auto {
            edge.target_port
        } else {
            auto_dst
        };

        raw_sides[ei] = Some((u, v, src_side, dst_side));
        let src_key = if matches!(src_side, PortAnchor::North | PortAnchor::South) {
            cv.0
        } else {
            cv.1
        };
        let dst_key = if matches!(dst_side, PortAnchor::North | PortAnchor::South) {
            cu.0
        } else {
            cu.1
        };
        buckets
            .entry((u, src_side))
            .or_default()
            .push((ei, true, src_key));
        buckets
            .entry((v, dst_side))
            .or_default()
            .push((ei, false, dst_key));
    }

    // Step 2: Sort each `(node, side)` bucket monotonically to prevent local port crossings.
    let mut src_slots = vec![0.5; edges.len()];
    let mut dst_slots = vec![0.5; edges.len()];
    for bucket in buckets.values_mut() {
        bucket.sort_by(|a, b| a.2.total_cmp(&b.2).then(a.0.cmp(&b.0)));
        let m = bucket.len();
        for (rank, &(ei, is_src, _)) in bucket.iter().enumerate() {
            let slot = if m == 1 {
                0.5
            } else {
                margin + span * (rank as f64 / (m - 1) as f64)
            };
            if is_src {
                src_slots[ei] = slot;
            } else {
                dst_slots[ei] = slot;
            }
        }
    }

    // Step 3: Materialize exact border coordinates and outward normals.
    let mut out = vec![None; edges.len()];
    for (ei, entry) in raw_sides.into_iter().enumerate() {
        if let Some((u, v, src_side, dst_side)) = entry {
            let u_rect = nodes[u].rect;
            let v_rect = nodes[v].rect;
            let (sp, sn) = port_anchor_point(u_rect, src_side, src_slots[ei], rect_center(v_rect));
            let (tp, tn) = port_anchor_point(v_rect, dst_side, dst_slots[ei], rect_center(u_rect));
            out[ei] = Some(PortAssignment {
                source_side: src_side,
                source_slot: src_slots[ei],
                target_side: dst_side,
                target_slot: dst_slots[ei],
                source_point: sp,
                source_normal: sn,
                target_point: tp,
                target_normal: tn,
            });
        }
    }
    out
}

fn dominant_port_side(dx: f64, dy: f64) -> PortAnchor {
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 {
            PortAnchor::East
        } else {
            PortAnchor::West
        }
    } else if dy >= 0.0 {
        PortAnchor::South
    } else {
        PortAnchor::North
    }
}

/// Route all edges of `graph` between positioned `nodes` using multi-port slot spread,
/// parallel multi-edge separation, and optional Holten & van Wijk Force-Directed Edge Bundling.
pub fn route_diagram_edges(
    graph: &DiagramGraph,
    nodes: &[LaidOutNode],
    config: &EdgeRoutingConfig,
    theme: &DiagramTheme,
) -> (Vec<LaidOutEdge>, EdgeBundlingStats) {
    let ports = assign_multi_ports(&graph.edges, nodes, config.port_margin_fraction);
    let mut id_to_idx: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, n) in nodes.iter().enumerate() {
        id_to_idx.insert(n.id.as_str(), i);
    }

    // Count parallel edges between the same unordered node pair `{u, v}` for symmetric fanning.
    let mut pair_groups: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    for (ei, edge) in graph.edges.iter().enumerate() {
        if let (Some(&u), Some(&v)) = (
            id_to_idx.get(edge.from.as_str()),
            id_to_idx.get(edge.to.as_str()),
        ) && u != v
        {
            let key = if u < v { (u, v) } else { (v, u) };
            pair_groups.entry(key).or_default().push(ei);
        }
    }

    let mut parallel_offset = vec![0.0; graph.edges.len()];
    for group in pair_groups.values() {
        let m = group.len();
        if m <= 1 {
            continue;
        }
        let half = (m - 1) as f64 * 0.5;
        for (rank, &ei) in group.iter().enumerate() {
            parallel_offset[ei] = (rank as f64 - half) * config.parallel_edge_gap.max(12.0);
        }
    }

    // Build initial polylines or cubic splines per edge.
    let mut routed: Vec<LaidOutEdge> = Vec::with_capacity(graph.edges.len());
    let mut bundling_indices: Vec<usize> = Vec::new();

    for (ei, edge) in graph.edges.iter().enumerate() {
        let Some(pa) = ports[ei] else {
            // Self-loop fallback if `from == to`.
            if let Some(&u) = id_to_idx.get(edge.from.as_str())
                && edge.from == edge.to
            {
                let r = nodes[u].rect;
                let p0 = (r.x + r.width, r.y + r.height * 0.28);
                let p3 = (r.x + r.width, r.y + r.height * 0.72);
                let bow = (r.height * 0.65).clamp(22.0, 44.0);
                let seg = CubicSegment {
                    p0,
                    c1: (r.x + r.width + bow, r.y - bow * 0.2),
                    c2: (r.x + r.width + bow, r.y + r.height + bow * 0.2),
                    p3,
                };
                routed.push(LaidOutEdge {
                    id: edge.id.clone(),
                    from: edge.from.clone(),
                    to: edge.to.clone(),
                    waypoints: vec![p0, seg.eval(0.5), p3],
                    cubic_segments: vec![seg],
                    label: edge.label.clone(),
                    label_rect: None,
                    style: edge.style,
                    start_arrow: edge.start_arrow,
                    end_arrow: edge.end_arrow,
                    color: edge.color.unwrap_or(theme.edge_color),
                    stroke_width: theme.edge_width,
                    reversed_in_dag: false,
                    taper_start_width: None,
                    taper_end_width: None,
                    is_cross_lane: false,
                });
            }
            continue;
        };

        let p0 = pa.source_point;
        let p3 = pa.target_point;
        let dx = p3.0 - p0.0;
        let dy = p3.1 - p0.1;
        let dist = dx.hypot(dy).max(1.0);
        let par_off = parallel_offset[ei];

        let (waypoints, cubic_segments) =
            if edge.route == EdgeRouteStyle::Straight && par_off.abs() <= 1e-6 {
                (vec![p0, p3], Vec::new())
            } else if par_off.abs() > 1e-6 {
                // Canonical normal oriented by sorted endpoint order so opposite edges bow apart!
                let (ax, ay) = if edge.from < edge.to {
                    (dx / dist, dy / dist)
                } else {
                    (-dx / dist, -dy / dist)
                };
                let nx = -ay;
                let ny = ax;
                let mid = (
                    0.5 * (p0.0 + p3.0) + nx * par_off,
                    0.5 * (p0.1 + p3.1) + ny * par_off,
                );
                let c1 = (
                    p0.0 + dx * 0.30 + nx * par_off * 1.15,
                    p0.1 + dy * 0.30 + ny * par_off * 1.15,
                );
                let c2 = (
                    p0.0 + dx * 0.70 + nx * par_off * 1.15,
                    p0.1 + dy * 0.70 + ny * par_off * 1.15,
                );
                (vec![p0, mid, p3], vec![CubicSegment { p0, c1, c2, p3 }])
            } else {
                let handle = (dist * 0.28).clamp(12.0, 72.0);
                let c1 = (
                    p0.0 + pa.source_normal.0 * handle,
                    p0.1 + pa.source_normal.1 * handle,
                );
                let c2 = (
                    p3.0 + pa.target_normal.0 * handle,
                    p3.1 + pa.target_normal.1 * handle,
                );
                let seg = CubicSegment { p0, c1, c2, p3 };
                (vec![p0, seg.eval(0.5), p3], vec![seg])
            };

        let out_idx = routed.len();
        if config.enable_bundling || edge.route == EdgeRouteStyle::Bundled {
            bundling_indices.push(out_idx);
        }
        routed.push(LaidOutEdge {
            id: edge.id.clone(),
            from: edge.from.clone(),
            to: edge.to.clone(),
            waypoints,
            cubic_segments,
            label: edge.label.clone(),
            label_rect: None,
            style: edge.style,
            start_arrow: edge.start_arrow,
            end_arrow: edge.end_arrow,
            color: edge.color.unwrap_or(theme.edge_color),
            stroke_width: theme.edge_width,
            reversed_in_dag: false,
            taper_start_width: None,
            taper_end_width: None,
            is_cross_lane: false,
        });
    }

    let stats = if bundling_indices.len() >= 2 {
        bundle_edges_fdeb(&mut routed, &bundling_indices, config)
    } else {
        EdgeBundlingStats::default()
    };

    (routed, stats)
}

/// Holten & van Wijk Force-Directed Edge Bundling (FDEB) over selected edge indices.
///
/// Subdivides each edge into `subdivisions` interior control points, computes pairwise
/// angle/scale/position/visibility compatibility, iteratively attracts compatible interior
/// points while preserving spring tension and exact anchored endpoints, and fits smooth
/// Catmull-Rom cubic Bezier segments through the bundled polylines.
pub fn bundle_edges_fdeb(
    edges: &mut [LaidOutEdge],
    selected: &[usize],
    config: &EdgeRoutingConfig,
) -> EdgeBundlingStats {
    let m = selected.len();
    if m < 2 {
        return EdgeBundlingStats::default();
    }
    let p_inner = config.bundling_subdivisions.clamp(3, 15);
    let total_pts = p_inner + 2;

    // Extract anchored start/end points & subdivide uniformly.
    let mut polys: Vec<Vec<(f64, f64)>> = Vec::with_capacity(m);
    let mut orig_polys: Vec<Vec<(f64, f64)>> = Vec::with_capacity(m);
    for &ei in selected {
        let e = &edges[ei];
        let (start, end) =
            if let (Some(f), Some(l)) = (e.cubic_segments.first(), e.cubic_segments.last()) {
                (f.p0, l.p3)
            } else if e.waypoints.len() >= 2 {
                (e.waypoints[0], *e.waypoints.last().unwrap())
            } else {
                ((0.0, 0.0), (0.0, 0.0))
            };
        let mut pts = Vec::with_capacity(total_pts);
        for k in 0..total_pts {
            let t = k as f64 / (total_pts - 1) as f64;
            pts.push((
                start.0 + (end.0 - start.0) * t,
                start.1 + (end.1 - start.1) * t,
            ));
        }
        orig_polys.push(pts.clone());
        polys.push(pts);
    }

    // Precompute compatible pairs `(i, j, compat_score, reversed_match)`.
    let thresh = config.compatibility_threshold.clamp(0.1, 0.95);
    let mut compat_pairs: Vec<(usize, usize, f64, bool)> = Vec::new();
    for (i, poly_i) in polys.iter().enumerate().take(m) {
        let p0 = poly_i[0];
        let p1 = poly_i[total_pts - 1];
        for (offset, poly_j) in polys[i + 1..m].iter().enumerate() {
            let j = i + 1 + offset;
            let q0 = poly_j[0];
            let q1 = poly_j[total_pts - 1];
            let (score, rev) = fdeb_compatibility(p0, p1, q0, q1);
            if score >= thresh {
                compat_pairs.push((i, j, score, rev));
            }
        }
    }

    if compat_pairs.is_empty() {
        return EdgeBundlingStats {
            edges_processed: m,
            compatible_pairs: 0,
            average_control_displacement: 0.0,
        };
    }

    let mut step = config.bundling_step_size.clamp(0.01, 0.25);
    let spring_k = config.bundling_spring_k.clamp(0.02, 0.6);
    let iters = config.bundling_iterations.clamp(6, 60);

    for _iter in 0..iters {
        let mut forces = vec![vec![(0.0, 0.0); total_pts]; m];

        // 1. Internal Hooke spring forces keeping edge smooth & taut.
        for i in 0..m {
            let len = (polys[i][total_pts - 1].0 - polys[i][0].0)
                .hypot(polys[i][total_pts - 1].1 - polys[i][0].1)
                .max(1.0);
            let kp = spring_k * (total_pts as f64) / len.max(20.0);
            for k in 1..(total_pts - 1) {
                let prev = polys[i][k - 1];
                let cur = polys[i][k];
                let next = polys[i][k + 1];
                forces[i][k].0 += kp * ((prev.0 - cur.0) + (next.0 - cur.0));
                forces[i][k].1 += kp * ((prev.1 - cur.1) + (next.1 - cur.1));
            }
        }

        // 2. Pairwise electrostatic attraction between compatible edges.
        for &(i, j, compat, rev) in &compat_pairs {
            for k in 1..(total_pts - 1) {
                let k_other = if rev { total_pts - 1 - k } else { k };
                let pi = polys[i][k];
                let pj = polys[j][k_other];
                let dx = pj.0 - pi.0;
                let dy = pj.1 - pi.1;
                let d = dx.hypot(dy);
                if d > 1.0 {
                    let pull = compat / d.max(6.0);
                    let fx = dx * pull;
                    let fy = dy * pull;
                    forces[i][k].0 += fx;
                    forces[i][k].1 += fy;
                    forces[j][k_other].0 -= fx;
                    forces[j][k_other].1 -= fy;
                }
            }
        }

        // 3. Apply bounded displacement to interior points only (endpoints stay locked).
        for i in 0..m {
            for k in 1..(total_pts - 1) {
                let (fx, fy) = forces[i][k];
                let mag = fx.hypot(fy);
                if mag > 1e-9 && mag.is_finite() {
                    let delta = (mag * step * 18.0).min(12.0);
                    polys[i][k].0 += (fx / mag) * delta;
                    polys[i][k].1 += (fy / mag) * delta;
                }
            }
        }
        step *= 0.96;
    }

    // Write back smooth Catmull-Rom cubic Bezier segments & measure average displacement.
    let mut total_disp = 0.0;
    let mut sample_count = 0usize;
    for (idx, &ei) in selected.iter().enumerate() {
        for k in 1..(total_pts - 1) {
            total_disp += (polys[idx][k].0 - orig_polys[idx][k].0)
                .hypot(polys[idx][k].1 - orig_polys[idx][k].1);
            sample_count += 1;
        }
        let cubics = polyline_to_smooth_cubics(&polys[idx], config.spline_tension);
        edges[ei].waypoints = polys[idx].clone();
        edges[ei].cubic_segments = cubics;
    }

    EdgeBundlingStats {
        edges_processed: m,
        compatible_pairs: compat_pairs.len(),
        average_control_displacement: if sample_count > 0 {
            total_disp / sample_count as f64
        } else {
            0.0
        },
    }
}

/// Holten & van Wijk 4-factor compatibility score `C_angle * C_scale * C_position * C_visibility`.
fn fdeb_compatibility(
    p0: (f64, f64),
    p1: (f64, f64),
    q0: (f64, f64),
    q1: (f64, f64),
) -> (f64, bool) {
    let px = p1.0 - p0.0;
    let py = p1.1 - p0.1;
    let qx = q1.0 - q0.0;
    let qy = q1.1 - q0.1;
    let lp = px.hypot(py);
    let lq = qx.hypot(qy);
    if lp <= 1e-3 || lq <= 1e-3 {
        return (0.0, false);
    }

    let dot = (px * qx + py * qy) / (lp * lq);
    let reversed = dot < 0.0;
    let c_angle = dot.abs().clamp(0.0, 1.0);

    let l_avg = 0.5 * (lp + lq);
    let c_scale = 2.0 / (l_avg / lp.min(lq) + lp.max(lq) / l_avg);

    let pm = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let qm = (0.5 * (q0.0 + q1.0), 0.5 * (q0.1 + q1.1));
    let mid_dist = (pm.0 - qm.0).hypot(pm.1 - qm.1);
    let c_pos = l_avg / (l_avg + mid_dist);

    let c_vis = fdeb_visibility(p0, p1, q0, q1).min(fdeb_visibility(q0, q1, p0, p1));
    (
        (c_angle * c_scale * c_pos * c_vis).clamp(0.0, 1.0),
        reversed,
    )
}

fn fdeb_visibility(p0: (f64, f64), p1: (f64, f64), q0: (f64, f64), q1: (f64, f64)) -> f64 {
    let i0 = project_point_onto_line(q0, p0, p1);
    let i1 = project_point_onto_line(q1, p0, p1);
    let im = (0.5 * (i0.0 + i1.0), 0.5 * (i0.1 + i1.1));
    let pm = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let i_len = (i1.0 - i0.0).hypot(i1.1 - i0.1);
    if i_len <= 1e-6 {
        return 0.0;
    }
    let d_mid = (pm.0 - im.0).hypot(pm.1 - im.1);
    (1.0 - (2.0 * d_mid) / i_len).max(0.0)
}

fn project_point_onto_line(pt: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-9 {
        return a;
    }
    let t = ((pt.0 - a.0) * dx + (pt.1 - a.1) * dy) / len_sq;
    (a.0 + dx * t, a.1 + dy * t)
}

// ============================================================================
// Non-Overlapping Edge-Label Box Placer
// ============================================================================

/// Compute non-overlapping label pill bounding boxes (`edge.label_rect`) for every labeled
/// edge in `edges`, avoiding all `node_rects` and all previously placed edge labels.
pub fn place_edge_labels(edges: &mut [LaidOutEdge], node_rects: &[RectPx], theme: &DiagramTheme) {
    let fs = theme.edge_label_font_size_px.max(8.0);
    let mut placed_labels: Vec<RectPx> = Vec::new();
    let padded_nodes: Vec<RectPx> = node_rects.iter().map(|&r| rect_expand(r, 3.0)).collect();

    let t_samples = [0.50, 0.42, 0.58, 0.34, 0.66, 0.25, 0.75];
    let normal_offsets = [0.0, 14.0, -14.0, 26.0, -26.0, 40.0, -40.0, 56.0, -56.0];

    for edge in edges.iter_mut() {
        let Some(ref label) = edge.label else {
            edge.label_rect = None;
            continue;
        };
        if label.is_empty() {
            edge.label_rect = None;
            continue;
        }

        let w = (estimate_text_width_px(label, fs) + 12.0).max(24.0);
        let h = (fs + 7.0).max(16.0);

        let mut best_rect: Option<RectPx> = None;
        let mut best_cost = f64::INFINITY;

        for &t in &t_samples {
            let Some((pt, tan)) = edge.sample_at(t) else {
                continue;
            };
            let n_dir = normalize_or_default((-tan.1, tan.0), (0.0, -1.0));
            for &off in &normal_offsets {
                let cx = pt.0 + n_dir.0 * off;
                let cy = pt.1 + n_dir.1 * off;
                let cand = safe_rect(cx - w * 0.5, cy - h * 0.5, w, h);

                let node_hits = padded_nodes
                    .iter()
                    .filter(|&&nr| rects_overlap_strict(cand, nr, 0.5))
                    .count();
                let label_hits = placed_labels
                    .iter()
                    .filter(|&&lr| rects_overlap_strict(cand, rect_expand(lr, 2.0), 0.5))
                    .count();

                let cost = (node_hits as f64) * 10_000.0
                    + (label_hits as f64) * 5_000.0
                    + (t - 0.5).abs() * 45.0
                    + off.abs() * 1.4;

                if cost < best_cost {
                    best_cost = cost;
                    best_rect = Some(cand);
                    if node_hits == 0
                        && label_hits == 0
                        && off.abs() <= 14.5
                        && (t - 0.5).abs() <= 0.09
                    {
                        break;
                    }
                }
            }
            if best_cost < 30.0 {
                break;
            }
        }

        if let Some(chosen) = best_rect {
            edge.label_rect = Some(chosen);
            placed_labels.push(chosen);
        }
    }
}

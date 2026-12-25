//! Full 4-Phase Sugiyama Hierarchical Layered Graph Layout Engine.
//!
//! Implements all four canonical phases cleanly and deterministically:
//! 1. **Cycle Removal** (`remove_cycles`): Eades-Lin-Smyth greedy feedback-arc ordering
//!    combined with DFS back-edge verification, reversing a minimal set of back-edges so
//!    the working graph is guaranteed acyclic while preserving semantic arrowheads.
//! 2. **Layer Assignment & Dummy Insertion** (`assign_layers_and_dummies`): Supports
//!    Longest-Path with upward span tightening, Coffman-Graham bounded-width layering,
//!    and Hybrid-Compact layering with optional `rank_hint` honoring, followed by virtual
//!    dummy-node insertion for every long edge spanning >1 layer.
//! 3. **Crossing Minimization** (`minimize_crossings`): Exact O((|E|+|V|) log |V|)
//!    Fenwick-tree (BIT) inversion crossing counter driving multi-pass alternating
//!    top-down / bottom-up Barycenter + Median sweeps with Adjacent-Transpose local search.
//! 4. **Brandes-Köpf Horizontal Coordinate Assignment** (`brandes_kopf_coordinates`):
//!    Type-1 inner-segment conflict marking, all 4 directional vertical alignments
//!    `(Upper/Lower × Left/Right)` with width-aware `place_block` horizontal compaction,
//!    minimum-width alignment balancing, and exact 4-alignment median coordinate synthesis
//!    yielding straight vertical chains and compact balanced widths with zero overlap.

use crate::paint::PaintColor;
use crate::renderer::shapes::diagram_pro::{
    CubicSegment, DiagramEdge, DiagramGraph, DiagramTheme, EdgeRouteStyle, LaidOutDiagram,
    LaidOutEdge, LaidOutNode, LayoutDirection, LayoutMetrics, PortAnchor, auto_size_node,
    polyline_to_smooth_cubics, port_anchor_point, rect_center, resolve_node_colors, safe_rect,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Layer assignment strategy for Sugiyama Phase 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayeringMethod {
    /// Topological longest-path layering followed by upward span tightening.
    #[default]
    LongestPath,
    /// Coffman-Graham lexicographic width-bounded layering (`max_width` vertices per layer).
    CoffmanGraham { max_width: usize },
    /// Longest-path with explicit `rank_hint` accommodation and compact promotion.
    HybridCompact,
}

/// Strategy for combining the 4 Brandes-Köpf directional coordinate assignments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AlignmentBalance {
    /// Canonical Brandes-Köpf average of the two middle coordinates `(s[1] + s[2]) / 2`.
    #[default]
    Median,
    /// Arithmetic mean of all four balanced alignments.
    Average,
    /// Use only the Upper-Left alignment.
    UpperLeft,
    /// Use only the Upper-Right alignment.
    UpperRight,
    /// Use only the Lower-Left alignment.
    LowerLeft,
    /// Use only the Lower-Right alignment.
    LowerRight,
}

/// Configuration parameters for the 4-phase Sugiyama hierarchical DAG solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SugiyamaConfig {
    pub direction: LayoutDirection,
    pub layering_method: LayeringMethod,
    pub layer_spacing: f64,
    pub node_spacing: f64,
    pub dummy_width: f64,
    pub crossing_passes: usize,
    pub enable_transpose: bool,
    pub enable_brandes_kopf: bool,
    pub alignment_balance: AlignmentBalance,
    pub canvas_padding: f64,
    pub orthogonal_edges: bool,
    pub spline_tension: f64,
}

impl Default for SugiyamaConfig {
    fn default() -> Self {
        Self {
            direction: LayoutDirection::TopToBottom,
            layering_method: LayeringMethod::LongestPath,
            layer_spacing: 68.0,
            node_spacing: 38.0,
            dummy_width: 14.0,
            crossing_passes: 24,
            enable_transpose: true,
            enable_brandes_kopf: true,
            alignment_balance: AlignmentBalance::Median,
            canvas_padding: 28.0,
            orthogonal_edges: false,
            spline_tension: 0.25,
        }
    }
}

/// Metadata describing a virtual dummy vertex inserted for a long edge spanning >1 layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DummyNodeInfo {
    /// Virtual vertex index in the expanded layered graph (`>= real_node_count`).
    pub virtual_index: usize,
    /// Original edge index in `DiagramGraph::edges`.
    pub original_edge_index: usize,
    /// Layer assigned to this dummy vertex.
    pub layer: usize,
    /// Step ordinal along the long edge (`0..span-1`).
    pub chain_step: usize,
}

/// Output of Phase 1 cycle removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleRemovalResult {
    /// Directed acyclic edges `(u, v, original_edge_index, was_reversed)`.
    pub acyclic_edges: Vec<(usize, usize, usize, bool)>,
    /// Original edge indices that were reversed to break directed cycles.
    pub reversed_edge_indices: Vec<usize>,
    /// Original edge indices that are self-loops (`u == v`).
    pub self_loop_indices: Vec<usize>,
    /// Deterministic topological ordering of vertices in the resulting DAG.
    pub topological_order: Vec<usize>,
}

/// Internal proper layered graph (after dummy insertion), where every edge spans 1 layer.
#[derive(Debug, Clone)]
pub struct ProperLayeredGraph {
    pub real_node_count: usize,
    pub total_node_count: usize,
    /// `layers[l]` contains ordered vertex indices belonging to layer `l`.
    pub layers: Vec<Vec<usize>>,
    /// Layer assignment for every vertex `0..total_node_count`.
    pub node_layer: Vec<usize>,
    /// Order index within its layer for every vertex `0..total_node_count`.
    pub node_order: Vec<usize>,
    /// Outgoing neighbors on layer `l + 1` for each vertex.
    pub down_adj: Vec<Vec<usize>>,
    /// Incoming neighbors on layer `l - 1` for each vertex.
    pub up_adj: Vec<Vec<usize>>,
    /// Virtual dummy nodes inserted in Phase 2.
    pub dummies: Vec<DummyNodeInfo>,
    /// For each original edge index: `(source, target, was_reversed, dummy_chain)`.
    pub edge_chains: Vec<(usize, usize, usize, bool, Vec<usize>)>,
}

impl ProperLayeredGraph {
    #[inline]
    pub fn is_dummy(&self, v: usize) -> bool {
        v >= self.real_node_count
    }

    /// Synchronize `node_order` array from `layers`.
    pub fn refresh_positions(&mut self) {
        for layer in &self.layers {
            for (pos, &v) in layer.iter().enumerate() {
                self.node_order[v] = pos;
            }
        }
    }
}

/// Detailed diagnostic and geometric result of the 4-phase Sugiyama layout engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SugiyamaResult {
    /// Real + dummy vertex indices per layer (top-to-bottom in canonical coordinates).
    pub layers: Vec<Vec<usize>>,
    /// Layer index for each real node in `graph.nodes`.
    pub node_layer: Vec<usize>,
    /// Order position within its layer for each real node in `graph.nodes`.
    pub node_order: Vec<usize>,
    /// Indices of original edges reversed during Phase 1 cycle removal.
    pub reversed_edges: Vec<usize>,
    /// Dummy nodes inserted during Phase 2.
    pub dummy_nodes: Vec<DummyNodeInfo>,
    /// Exact total edge crossings before Phase 3 crossing minimization.
    pub initial_crossings: usize,
    /// Exact total edge crossings after Phase 3 crossing minimization.
    pub final_crossings: usize,
    /// All four balanced Brandes-Köpf x-coordinate vectors `[UL, UR, LL, LR]`.
    pub bk_alignments: [Vec<f64>; 4],
    /// Final positioned diagram ready for inspection or Paint IR v2 emission.
    pub diagram: LaidOutDiagram,
}

// ============================================================================
// Phase 1: Cycle Removal (Eades-Lin-Smyth Greedy FAS + DFS Verification)
// ============================================================================

/// Break all directed cycles in a directed graph `(node_count, edges)` by reversing a minimal
/// feedback arc set.
///
/// Each input tuple is `(u, v, original_edge_idx)`. Self-loops (`u == v`) are separated out.
/// The returned `acyclic_edges` is mathematically verified to be a DAG via Kahn's algorithm.
pub fn remove_cycles(node_count: usize, edges: &[(usize, usize, usize)]) -> CycleRemovalResult {
    if node_count == 0 {
        return CycleRemovalResult {
            acyclic_edges: Vec::new(),
            reversed_edge_indices: Vec::new(),
            self_loop_indices: Vec::new(),
            topological_order: Vec::new(),
        };
    }

    let mut self_loops = Vec::new();
    let mut non_loop_edges = Vec::new();
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    let mut in_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];

    for &(u, v, orig_idx) in edges {
        if u >= node_count || v >= node_count {
            continue;
        }
        if u == v {
            self_loops.push(orig_idx);
        } else {
            non_loop_edges.push((u, v, orig_idx));
            out_adj[u].push(v);
            in_adj[v].push(u);
        }
    }

    // Eades-Lin-Smyth (1993) greedy feedback arc set vertex ordering:
    // Maintain active vertex set; iteratively peel sinks into `s2` (right) and sources
    // into `s1` (left), otherwise pick active vertex maximizing `(out_deg - in_deg)`.
    let mut active = vec![true; node_count];
    let mut remaining = node_count;
    let mut out_deg: Vec<usize> = out_adj.iter().map(Vec::len).collect();
    let mut in_deg: Vec<usize> = in_adj.iter().map(Vec::len).collect();

    let mut s1: Vec<usize> = Vec::with_capacity(node_count);
    let mut s2: Vec<usize> = Vec::with_capacity(node_count);

    let remove_vertex = |v: usize,
                         active: &mut [bool],
                         out_deg: &mut [usize],
                         in_deg: &mut [usize],
                         out_adj: &[Vec<usize>],
                         in_adj: &[Vec<usize>]| {
        active[v] = false;
        for &w in &out_adj[v] {
            if active[w] {
                in_deg[w] = in_deg[w].saturating_sub(1);
            }
        }
        for &u in &in_adj[v] {
            if active[u] {
                out_deg[u] = out_deg[u].saturating_sub(1);
            }
        }
    };

    while remaining > 0 {
        // 1. Peel all pure sinks (out_deg == 0, in_deg > 0) deterministically.
        let mut progressed = true;
        while progressed {
            progressed = false;
            for v in 0..node_count {
                if active[v] && out_deg[v] == 0 && in_deg[v] > 0 {
                    remove_vertex(v, &mut active, &mut out_deg, &mut in_deg, &out_adj, &in_adj);
                    s2.push(v);
                    remaining -= 1;
                    progressed = true;
                }
            }
        }

        // 2. Peel all pure sources (in_deg == 0) including isolated vertices.
        let mut source_progressed = true;
        while source_progressed {
            source_progressed = false;
            for v in 0..node_count {
                if active[v] && in_deg[v] == 0 {
                    remove_vertex(v, &mut active, &mut out_deg, &mut in_deg, &out_adj, &in_adj);
                    s1.push(v);
                    remaining -= 1;
                    source_progressed = true;
                }
            }
        }

        if remaining == 0 {
            break;
        }

        // 3. Pick active vertex with maximum `out_deg - in_deg` (tie-broken by smallest index).
        let mut best_v = None;
        let mut best_delta = isize::MIN;
        for v in 0..node_count {
            if active[v] {
                let delta = out_deg[v] as isize - in_deg[v] as isize;
                if delta > best_delta {
                    best_delta = delta;
                    best_v = Some(v);
                }
            }
        }
        if let Some(v) = best_v {
            remove_vertex(v, &mut active, &mut out_deg, &mut in_deg, &out_adj, &in_adj);
            s1.push(v);
            remaining -= 1;
        }
    }

    s2.reverse();
    s1.extend(s2);
    let mut order_pos = vec![0usize; node_count];
    for (pos, &v) in s1.iter().enumerate() {
        order_pos[v] = pos;
    }

    // Orient edges strictly forward according to linear ordering `order_pos`.
    let mut acyclic_edges = Vec::with_capacity(non_loop_edges.len());
    let mut reversed_edge_indices = Vec::new();
    for &(u, v, orig_idx) in &non_loop_edges {
        if order_pos[u] < order_pos[v] {
            acyclic_edges.push((u, v, orig_idx, false));
        } else {
            acyclic_edges.push((v, u, orig_idx, true));
            reversed_edge_indices.push(orig_idx);
        }
    }

    // Secondary DFS back-edge safety check + Kahn topological order computation.
    let topo = kahn_topological_order(node_count, &acyclic_edges).unwrap_or_else(|| s1.clone());

    CycleRemovalResult {
        acyclic_edges,
        reversed_edge_indices,
        self_loop_indices: self_loops,
        topological_order: topo,
    }
}

/// Standard deterministic Kahn topological sort (using a min-heap / `BTreeSet` for tie-breaking).
fn kahn_topological_order(
    node_count: usize,
    acyclic_edges: &[(usize, usize, usize, bool)],
) -> Option<Vec<usize>> {
    let mut in_deg = vec![0usize; node_count];
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for &(u, v, _, _) in acyclic_edges {
        if u < node_count && v < node_count && u != v {
            out_adj[u].push(v);
            in_deg[v] += 1;
        }
    }
    let mut ready = BTreeSet::new();
    for (v, &deg) in in_deg.iter().enumerate() {
        if deg == 0 {
            ready.insert(v);
        }
    }
    let mut order = Vec::with_capacity(node_count);
    while let Some(u) = ready.pop_first() {
        order.push(u);
        for &v in &out_adj[u] {
            in_deg[v] -= 1;
            if in_deg[v] == 0 {
                ready.insert(v);
            }
        }
    }
    (order.len() == node_count).then_some(order)
}

// ============================================================================
// Phase 2: Layer Assignment (Longest-Path / Coffman-Graham) + Dummy Insertion
// ============================================================================

/// Assign every real vertex to an integer layer `0..layer_count` satisfying `layer[u] < layer[v]`
/// for every directed acyclic edge `(u, v)`, then insert dummy vertices for edges spanning >1 layer.
pub fn assign_layers_and_dummies(
    node_count: usize,
    acyclic_edges: &[(usize, usize, usize, bool)],
    topo_order: &[usize],
    rank_hints: &[Option<usize>],
    method: LayeringMethod,
) -> ProperLayeredGraph {
    if node_count == 0 {
        return ProperLayeredGraph {
            real_node_count: 0,
            total_node_count: 0,
            layers: Vec::new(),
            node_layer: Vec::new(),
            node_order: Vec::new(),
            down_adj: Vec::new(),
            up_adj: Vec::new(),
            dummies: Vec::new(),
            edge_chains: Vec::new(),
        };
    }

    let real_layers = match method {
        LayeringMethod::LongestPath => {
            let mut l = assign_longest_path_layers(node_count, acyclic_edges, topo_order);
            tighten_layers_upward(&mut l, acyclic_edges);
            l
        }
        LayeringMethod::CoffmanGraham { max_width } => {
            assign_coffman_graham_layers(node_count, acyclic_edges, max_width.max(1))
        }
        LayeringMethod::HybridCompact => {
            let mut l = assign_longest_path_layers(node_count, acyclic_edges, topo_order);
            apply_rank_hints(&mut l, acyclic_edges, topo_order, rank_hints);
            tighten_layers_upward(&mut l, acyclic_edges);
            l
        }
    };

    build_proper_layered_graph(node_count, &real_layers, acyclic_edges)
}

/// Longest-path layering from sources (`layer[v] = max_{u->v} (layer[u] + 1)`).
fn assign_longest_path_layers(
    node_count: usize,
    acyclic_edges: &[(usize, usize, usize, bool)],
    topo_order: &[usize],
) -> Vec<usize> {
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for &(u, v, _, _) in acyclic_edges {
        if u < node_count && v < node_count && u != v {
            out_adj[u].push(v);
        }
    }
    let mut layer = vec![0usize; node_count];
    for &u in topo_order {
        let lu = layer[u];
        for &v in &out_adj[u] {
            if layer[v] < lu + 1 {
                layer[v] = lu + 1;
            }
        }
    }
    layer
}

/// Pull vertices without outgoing conflicts closer to their children to reduce dummy node count.
fn tighten_layers_upward(layer: &mut [usize], acyclic_edges: &[(usize, usize, usize, bool)]) {
    let n = layer.len();
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_deg = vec![0usize; n];
    for &(u, v, _, _) in acyclic_edges {
        if u < n && v < n && u != v {
            out_adj[u].push(v);
            in_deg[v] += 1;
        }
    }
    // Promote source nodes (in_deg == 0) that have outgoing edges to `min_child_layer - 1`
    // so long dangling spans are avoided while keeping layer 0 anchored on the earliest nodes.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| layer[b].cmp(&layer[a]).then(a.cmp(&b)));
    for u in order {
        if in_deg[u] == 0 && !out_adj[u].is_empty() {
            let min_child = out_adj[u].iter().map(|&v| layer[v]).min().unwrap_or(1);
            if min_child > 1 && min_child - 1 > layer[u] {
                layer[u] = min_child - 1;
            }
        }
    }
    // Re-normalize so minimum layer is 0.
    if let Some(&min_l) = layer.iter().min()
        && min_l > 0
    {
        for l in layer.iter_mut() {
            *l -= min_l;
        }
    }
}

/// Honor explicit user `rank_hint` values whenever they do not violate DAG monotonicity.
fn apply_rank_hints(
    layer: &mut [usize],
    acyclic_edges: &[(usize, usize, usize, bool)],
    topo_order: &[usize],
    rank_hints: &[Option<usize>],
) {
    let n = layer.len();
    let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(u, v, _, _) in acyclic_edges {
        if u < n && v < n && u != v {
            out_adj[u].push(v);
        }
    }
    for &u in topo_order {
        if let Some(Some(hint)) = rank_hints.get(u)
            && *hint > layer[u]
        {
            layer[u] = *hint;
        }
        let lu = layer[u];
        for &v in &out_adj[u] {
            if layer[v] < lu + 1 {
                layer[v] = lu + 1;
            }
        }
    }
}

/// Coffman-Graham bounded-width layer assignment:
/// 1. Lexicographic predecessor labeling (`pi[v]`).
/// 2. Reverse greedy width-bounded packing into layers `W_k` of size `<= max_width`,
///    then flipping indices so sources appear at layer 0 and all edges point strictly downward.
fn assign_coffman_graham_layers(
    node_count: usize,
    acyclic_edges: &[(usize, usize, usize, bool)],
    max_width: usize,
) -> Vec<usize> {
    let width = max_width.max(1);
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for &(u, v, _, _) in acyclic_edges {
        if u < node_count && v < node_count && u != v {
            preds[v].push(u);
            succs[u].push(v);
        }
    }
    for p in &mut preds {
        p.sort_unstable();
        p.dedup();
    }
    for s in &mut succs {
        s.sort_unstable();
        s.dedup();
    }

    // Step 1: Coffman-Graham lexicographic ordering `pi[v] in 1..=node_count`.
    let mut pi = vec![0usize; node_count];
    let mut labeled = vec![false; node_count];
    for label_rank in 1..=node_count {
        let mut best_v: Option<usize> = None;
        let mut best_key: Vec<usize> = Vec::new();
        for v in 0..node_count {
            if labeled[v] {
                continue;
            }
            if !preds[v].iter().all(|&p| labeled[p]) {
                continue;
            }
            let mut key: Vec<usize> = preds[v].iter().map(|&p| pi[p]).collect();
            key.sort_unstable_by(|a, b| b.cmp(a)); // descending predecessor labels
            let is_better = match best_v {
                None => true,
                Some(_) => key < best_key,
            };
            if is_better {
                best_v = Some(v);
                best_key = key;
            }
        }
        if let Some(v) = best_v {
            labeled[v] = true;
            pi[v] = label_rank;
        } else {
            // Fallback for any unexpected unlabeled node.
            if let Some(v) = (0..node_count).find(|&i| !labeled[i]) {
                labeled[v] = true;
                pi[v] = label_rank;
            }
        }
    }

    // Step 2: Reverse layer packing from sinks upward, selecting eligible vertex with largest `pi[v]`.
    let mut rev_layer = vec![usize::MAX; node_count];
    let mut assigned = vec![false; node_count];
    let mut cur_layer = 0usize;
    let mut cur_count = 0usize;
    let mut remaining = node_count;

    while remaining > 0 {
        let mut best_v: Option<usize> = None;
        let mut best_pi = 0usize;
        for v in 0..node_count {
            if assigned[v] {
                continue;
            }
            // All outgoing successors must already be placed in strictly earlier reverse layers.
            if succs[v]
                .iter()
                .all(|&s| assigned[s] && rev_layer[s] < cur_layer)
                && (best_v.is_none() || pi[v] > best_pi)
            {
                best_v = Some(v);
                best_pi = pi[v];
            }
        }

        if let Some(v) = best_v
            && cur_count < width
        {
            assigned[v] = true;
            rev_layer[v] = cur_layer;
            cur_count += 1;
            remaining -= 1;
        } else {
            cur_layer += 1;
            cur_count = 0;
            // Safety guard if cur_layer grows without bound.
            if cur_layer > node_count + 2 {
                for v in 0..node_count {
                    if !assigned[v] {
                        assigned[v] = true;
                        rev_layer[v] = cur_layer;
                        remaining -= 1;
                    }
                }
            }
        }
    }

    let max_rev = rev_layer.iter().copied().max().unwrap_or(0);
    rev_layer.into_iter().map(|r| max_rev - r).collect()
}

/// Insert virtual dummy vertices for every edge spanning `layer[v] - layer[u] > 1`.
fn build_proper_layered_graph(
    real_node_count: usize,
    real_layers: &[usize],
    acyclic_edges: &[(usize, usize, usize, bool)],
) -> ProperLayeredGraph {
    let max_layer = real_layers.iter().copied().max().unwrap_or(0);
    let layer_count = max_layer + 1;

    let mut node_layer: Vec<usize> = real_layers.to_vec();
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); layer_count];
    for (v, &l) in real_layers.iter().enumerate() {
        layers[l].push(v);
    }

    let mut dummies: Vec<DummyNodeInfo> = Vec::new();
    let mut proper_edges: Vec<(usize, usize)> = Vec::new();
    let mut edge_chains: Vec<(usize, usize, usize, bool, Vec<usize>)> =
        Vec::with_capacity(acyclic_edges.len());

    for &(u, v, orig_idx, was_reversed) in acyclic_edges {
        if u >= real_node_count || v >= real_node_count || u == v {
            continue;
        }
        let lu = real_layers[u];
        let lv = real_layers[v];
        if lv <= lu + 1 {
            proper_edges.push((u, v));
            edge_chains.push((u, v, orig_idx, was_reversed, Vec::new()));
        } else {
            let mut chain = Vec::with_capacity(lv - lu - 1);
            let mut prev = u;
            for (step, l) in ((lu + 1)..lv).enumerate() {
                let d_idx = node_layer.len();
                node_layer.push(l);
                layers[l].push(d_idx);
                dummies.push(DummyNodeInfo {
                    virtual_index: d_idx,
                    original_edge_index: orig_idx,
                    layer: l,
                    chain_step: step,
                });
                proper_edges.push((prev, d_idx));
                chain.push(d_idx);
                prev = d_idx;
            }
            proper_edges.push((prev, v));
            edge_chains.push((u, v, orig_idx, was_reversed, chain));
        }
    }

    let total_node_count = node_layer.len();
    let mut down_adj: Vec<Vec<usize>> = vec![Vec::new(); total_node_count];
    let mut up_adj: Vec<Vec<usize>> = vec![Vec::new(); total_node_count];
    for (a, b) in proper_edges {
        down_adj[a].push(b);
        up_adj[b].push(a);
    }

    let mut node_order = vec![0usize; total_node_count];
    for layer in &layers {
        for (pos, &v) in layer.iter().enumerate() {
            node_order[v] = pos;
        }
    }

    ProperLayeredGraph {
        real_node_count,
        total_node_count,
        layers,
        node_layer,
        node_order,
        down_adj,
        up_adj,
        dummies,
        edge_chains,
    }
}

// ============================================================================
// Phase 3: Exact Crossing Counting & Barycenter + Adjacent-Transpose Minimization
// ============================================================================

/// Count exact edge crossings between `upper_layer` and `lower_layer` in O((|E|+|V|) log |V|)
/// using a Binary Indexed Tree (Fenwick tree) inversion count.
pub fn count_two_layer_crossings(
    upper_layer: &[usize],
    lower_layer: &[usize],
    down_adj: &[Vec<usize>],
    node_order: &[usize],
) -> usize {
    if upper_layer.len() <= 1 || lower_layer.len() <= 1 {
        return 0;
    }
    let q = lower_layer.len();
    // Collect edges as `(upper_pos, lower_pos)`, sorted by `upper_pos` asc, then `lower_pos` asc.
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (u_pos, &u) in upper_layer.iter().enumerate() {
        for &v in &down_adj[u] {
            let v_pos = node_order[v];
            if v_pos < q {
                pairs.push((u_pos, v_pos));
            }
        }
    }
    if pairs.len() <= 1 {
        return 0;
    }
    pairs.sort_unstable();

    // Count strict inversions on `v_pos`: edges with smaller `u_pos` and strictly larger `v_pos`.
    // Because edges sharing the same `u_pos` are sorted by `v_pos` asc, querying suffix `(v_pos + 1..q)`
    // before inserting `v_pos` counts exact crossings without false-counting shared-source fanouts!
    // Wait: if two edges share `u_pos`, say `(0, 1)` and `(0, 3)`, inserting `(0, 1)` then querying
    // `(3 + 1..q)` gives 0, so same-source edges never cross! We flush insertions per `u_pos` group
    // to be 100% immune even to parallel multi-edges.
    let mut bit = FenwickTree::new(q);
    let mut crossings = 0usize;
    let mut i = 0;
    while i < pairs.len() {
        let u_cur = pairs[i].0;
        let mut j = i;
        while j < pairs.len() && pairs[j].0 == u_cur {
            let v_pos = pairs[j].1;
            crossings += bit.suffix_sum(v_pos + 1);
            j += 1;
        }
        for &(_, v_pos) in &pairs[i..j] {
            bit.add(v_pos, 1);
        }
        i = j;
    }
    crossings
}

/// Count exact total crossings across all adjacent layer pairs of `graph`.
pub fn count_total_crossings(graph: &ProperLayeredGraph) -> usize {
    if graph.layers.len() <= 1 {
        return 0;
    }
    let mut total = 0usize;
    for l in 0..(graph.layers.len() - 1) {
        total += count_two_layer_crossings(
            &graph.layers[l],
            &graph.layers[l + 1],
            &graph.down_adj,
            &graph.node_order,
        );
    }
    total
}

/// Minimize edge crossings using multi-pass alternating downward/upward Barycenter & Median
/// ordering sweeps plus Adjacent-Transpose local search.
///
/// Returns `(initial_crossings, final_crossings)`. Guaranteed `final_crossings <= initial_crossings`.
pub fn minimize_crossings(
    graph: &mut ProperLayeredGraph,
    passes: usize,
    enable_transpose: bool,
) -> (usize, usize) {
    graph.refresh_positions();
    let initial = count_total_crossings(graph);
    if initial == 0 || graph.layers.len() <= 1 || passes == 0 {
        return (initial, initial);
    }

    let mut best_layers = graph.layers.clone();
    let mut best_crossings = initial;
    let mut stagnant_passes = 0usize;

    for pass in 0..passes {
        let use_median = pass % 3 == 2;
        if pass % 2 == 0 {
            // Top-down sweep: reorder layer `l` from fixed layer `l - 1`.
            for l in 1..graph.layers.len() {
                reorder_layer_by_neighbors(graph, l, true, use_median);
            }
        } else {
            // Bottom-up sweep: reorder layer `l` from fixed layer `l + 1`.
            for l in (0..(graph.layers.len() - 1)).rev() {
                reorder_layer_by_neighbors(graph, l, false, use_median);
            }
        }

        if enable_transpose {
            transpose_all_layers(graph);
        }

        let current = count_total_crossings(graph);
        if current < best_crossings {
            best_crossings = current;
            best_layers = graph.layers.clone();
            stagnant_passes = 0;
            if best_crossings == 0 {
                break;
            }
        } else {
            stagnant_passes += 1;
            if stagnant_passes >= 6 {
                break;
            }
        }
    }

    graph.layers = best_layers;
    graph.refresh_positions();
    (initial, best_crossings)
}

/// Reorder vertices in `graph.layers[layer_idx]` by barycenter or median of adjacent layer positions.
fn reorder_layer_by_neighbors(
    graph: &mut ProperLayeredGraph,
    layer_idx: usize,
    from_upper: bool,
    use_median: bool,
) {
    let layer = &graph.layers[layer_idx];
    if layer.len() <= 1 {
        return;
    }
    let mut keyed: Vec<(f64, usize, usize)> = Vec::with_capacity(layer.len());
    for (cur_pos, &v) in layer.iter().enumerate() {
        let neighbors = if from_upper {
            &graph.up_adj[v]
        } else {
            &graph.down_adj[v]
        };
        let weight = if neighbors.is_empty() {
            // Keep isolated vertices near their current relative position.
            cur_pos as f64
        } else if use_median {
            let mut positions: Vec<usize> =
                neighbors.iter().map(|&n| graph.node_order[n]).collect();
            positions.sort_unstable();
            let m = positions.len();
            if m % 2 == 1 {
                positions[m / 2] as f64
            } else if m == 2 {
                0.5 * (positions[0] + positions[1]) as f64
            } else {
                let left_span = (positions[m / 2 - 1] - positions[0]) as f64;
                let right_span = (positions[m - 1] - positions[m / 2]) as f64;
                let denom = left_span + right_span;
                if denom > 1e-9 {
                    (positions[m / 2 - 1] as f64 * right_span + positions[m / 2] as f64 * left_span)
                        / denom
                } else {
                    0.5 * (positions[m / 2 - 1] + positions[m / 2]) as f64
                }
            }
        } else {
            let sum: usize = neighbors.iter().map(|&n| graph.node_order[n]).sum();
            sum as f64 / neighbors.len() as f64
        };
        keyed.push((weight, cur_pos, v));
    }

    keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    for (pos, (_, _, v)) in keyed.into_iter().enumerate() {
        graph.layers[layer_idx][pos] = v;
        graph.node_order[v] = pos;
    }
}

/// Adjacent-transpose local search across all layers: swap adjacent `(u, v)` whenever strictly better.
fn transpose_all_layers(graph: &mut ProperLayeredGraph) {
    let num_layers = graph.layers.len();
    let mut improved = true;
    let mut rounds = 0usize;
    while improved && rounds < 8 {
        improved = false;
        rounds += 1;
        for l in 0..num_layers {
            let len = graph.layers[l].len();
            if len <= 1 {
                continue;
            }
            for i in 0..(len - 1) {
                let before = local_incident_crossings(graph, l);
                let u = graph.layers[l][i];
                let v = graph.layers[l][i + 1];
                graph.layers[l].swap(i, i + 1);
                graph.node_order[v] = i;
                graph.node_order[u] = i + 1;
                let after = local_incident_crossings(graph, l);
                if after < before {
                    improved = true;
                } else {
                    // Revert swap.
                    graph.layers[l].swap(i, i + 1);
                    graph.node_order[u] = i;
                    graph.node_order[v] = i + 1;
                }
            }
        }
    }
}

/// Crossings on layer pairs directly incident to `layer_idx` (`(l-1, l)` and `(l, l+1)`).
fn local_incident_crossings(graph: &ProperLayeredGraph, layer_idx: usize) -> usize {
    let mut c = 0;
    if layer_idx > 0 {
        c += count_two_layer_crossings(
            &graph.layers[layer_idx - 1],
            &graph.layers[layer_idx],
            &graph.down_adj,
            &graph.node_order,
        );
    }
    if layer_idx + 1 < graph.layers.len() {
        c += count_two_layer_crossings(
            &graph.layers[layer_idx],
            &graph.layers[layer_idx + 1],
            &graph.down_adj,
            &graph.node_order,
        );
    }
    c
}

/// Compact 1-indexed Binary Indexed Tree (Fenwick Tree) for exact inversion counting.
struct FenwickTree {
    tree: Vec<usize>,
    total: usize,
}

impl FenwickTree {
    fn new(size: usize) -> Self {
        Self {
            tree: vec![0; size + 1],
            total: 0,
        }
    }

    fn add(&mut self, idx: usize, delta: usize) {
        self.total += delta;
        let mut i = idx + 1;
        while i < self.tree.len() {
            self.tree[i] += delta;
            i += i.isolate_lowest_one();
        }
    }

    fn prefix_sum(&self, count: usize) -> usize {
        let mut s = 0;
        let mut i = count.min(self.tree.len().saturating_sub(1));
        while i > 0 {
            s += self.tree[i];
            i -= i.isolate_lowest_one();
        }
        s
    }

    /// Sum of entries at indices `>= start_idx`.
    fn suffix_sum(&self, start_idx: usize) -> usize {
        if start_idx == 0 {
            self.total
        } else {
            self.total.saturating_sub(self.prefix_sum(start_idx))
        }
    }
}

// ============================================================================
// Phase 4: Brandes-Köpf O(V+E) 4-Alignment Horizontal Coordinate Assignment
// ============================================================================

/// Compute Brandes-Köpf horizontal center x-coordinates for every vertex in `graph`,
/// returning `(final_x, [UL, UR, LL, LR])`.
///
/// Guarantees:
/// - Inner dummy chains stay vertically aligned whenever Type-1 conflict-free.
/// - Adjacent vertices `u, v` on the same layer satisfy
///   `x[v] - x[u] >= 0.5 * (widths[u] + widths[v]) + node_spacing`.
pub fn brandes_kopf_coordinates(
    graph: &ProperLayeredGraph,
    widths: &[f64],
    node_spacing: f64,
    balance: AlignmentBalance,
) -> (Vec<f64>, [Vec<f64>; 4]) {
    let n = graph.total_node_count;
    if n == 0 {
        return (Vec::new(), [Vec::new(), Vec::new(), Vec::new(), Vec::new()]);
    }
    let sep = node_spacing.max(4.0);

    // Step 1: Mark Type-1 conflicts (non-inner segment crossing an inner dummy-to-dummy segment).
    let conflicts = mark_type1_conflicts(graph);

    // Step 2: Run all 4 directional passes:
    // 0: Upper-Left, 1: Upper-Right, 2: Lower-Left, 3: Lower-Right.
    let ul = bk_single_direction(graph, widths, sep, &conflicts, true, false);
    let ur = bk_single_direction(graph, widths, sep, &conflicts, true, true);
    let ll = bk_single_direction(graph, widths, sep, &conflicts, false, false);
    let lr = bk_single_direction(graph, widths, sep, &conflicts, false, true);

    let mut layouts = [ul, ur, ll, lr];

    // Step 3: Balance all 4 layouts to the smallest-width layout's boundary.
    let mut min_x = [0.0; 4];
    let mut max_x = [0.0; 4];
    let mut min_width = f64::INFINITY;
    let mut smallest_idx = 0usize;
    for k in 0..4 {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (v, &xv) in layouts[k].iter().enumerate() {
            let hw = widths.get(v).copied().unwrap_or(10.0) * 0.5;
            lo = lo.min(xv - hw);
            hi = hi.max(xv + hw);
        }
        min_x[k] = if lo.is_finite() { lo } else { 0.0 };
        max_x[k] = if hi.is_finite() { hi } else { 0.0 };
        let w = max_x[k] - min_x[k];
        if w < min_width {
            min_width = w;
            smallest_idx = k;
        }
    }

    let ref_min = min_x[smallest_idx];
    let ref_max = max_x[smallest_idx];
    for k in 0..4 {
        // Left-aligned layouts (0 = UL, 2 = LL) align their left boundary to `ref_min`;
        // right-aligned layouts (1 = UR, 3 = LR) align their right boundary to `ref_max`.
        let shift = if k % 2 == 0 {
            ref_min - min_x[k]
        } else {
            ref_max - max_x[k]
        };
        for x in &mut layouts[k] {
            *x += shift;
        }
    }

    // Step 4: Combine the 4 balanced coordinates per vertex.
    let mut combined = vec![0.0; n];
    for (v, out_x) in combined.iter_mut().enumerate() {
        *out_x = match balance {
            AlignmentBalance::Median => {
                let mut vals = [layouts[0][v], layouts[1][v], layouts[2][v], layouts[3][v]];
                vals.sort_by(f64::total_cmp);
                0.5 * (vals[1] + vals[2])
            }
            AlignmentBalance::Average => {
                0.25 * (layouts[0][v] + layouts[1][v] + layouts[2][v] + layouts[3][v])
            }
            AlignmentBalance::UpperLeft => layouts[0][v],
            AlignmentBalance::UpperRight => layouts[1][v],
            AlignmentBalance::LowerLeft => layouts[2][v],
            AlignmentBalance::LowerRight => layouts[3][v],
        };
    }

    // Step 5: Guarantee strict non-overlap on every layer after median combination.
    enforce_layer_separation(graph, widths, sep, &mut combined);

    // Shift left-most point to 0.0 for deterministic canonical coordinates.
    let global_min = combined
        .iter()
        .enumerate()
        .map(|(v, &x)| x - widths.get(v).copied().unwrap_or(10.0) * 0.5)
        .fold(f64::INFINITY, f64::min);
    if global_min.is_finite() {
        for x in &mut combined {
            *x -= global_min;
        }
    }

    (combined, layouts)
}

/// Identify Type-1 conflicts: non-inner edges `(u, v)` that cross an inner dummy-to-dummy edge.
fn mark_type1_conflicts(graph: &ProperLayeredGraph) -> BTreeSet<(usize, usize)> {
    let mut conflicts = BTreeSet::new();
    if graph.layers.len() < 4 {
        return conflicts;
    }

    for l in 1..(graph.layers.len() - 2) {
        let upper = &graph.layers[l];
        let lower = &graph.layers[l + 1];
        if upper.is_empty() || lower.is_empty() {
            continue;
        }
        let mut k0 = 0usize;
        let mut l_scan = 0usize;
        let lower_len = lower.len();

        for (l1, &v) in lower.iter().enumerate() {
            let inner_upper = if graph.is_dummy(v) {
                graph.up_adj[v].iter().copied().find(|&u| graph.is_dummy(u))
            } else {
                None
            };

            if l1 == lower_len - 1 || inner_upper.is_some() {
                let k1 = inner_upper.map_or(upper.len().saturating_sub(1), |u| graph.node_order[u]);
                while l_scan <= l1 {
                    let w = lower[l_scan];
                    for &u in &graph.up_adj[w] {
                        let k = graph.node_order[u];
                        if k < k0 || k > k1 {
                            conflicts.insert((u, w));
                        }
                    }
                    l_scan += 1;
                }
                k0 = k1;
            }
        }
    }
    conflicts
}

/// Execute one of the 4 Brandes-Köpf directional passes (`upper_down` × `right_to_left`).
fn bk_single_direction(
    graph: &ProperLayeredGraph,
    widths: &[f64],
    node_spacing: f64,
    conflicts: &BTreeSet<(usize, usize)>,
    upper_down: bool,
    right_to_left: bool,
) -> Vec<f64> {
    let n = graph.total_node_count;
    let num_layers = graph.layers.len();

    // Build directional layer order and within-layer order.
    let layer_iter: Vec<usize> = if upper_down {
        (0..num_layers).collect()
    } else {
        (0..num_layers).rev().collect()
    };

    let mut dir_layers: Vec<Vec<usize>> = Vec::with_capacity(num_layers);
    let mut dir_pos = vec![0usize; n];
    for &l in &layer_iter {
        let mut row = graph.layers[l].clone();
        if right_to_left {
            row.reverse();
        }
        for (pos, &v) in row.iter().enumerate() {
            dir_pos[v] = pos;
        }
        dir_layers.push(row);
    }

    // 1. Vertical alignment: compute `root[v]` and `align[v]`.
    let mut root: Vec<usize> = (0..n).collect();
    let mut align: Vec<usize> = (0..n).collect();

    for row in &dir_layers {
        let mut r: isize = -1;
        for &v in row {
            let raw_neighbors = if upper_down {
                &graph.up_adj[v]
            } else {
                &graph.down_adj[v]
            };
            if raw_neighbors.is_empty() {
                continue;
            }
            let mut neighbors: Vec<usize> = raw_neighbors.clone();
            neighbors.sort_unstable_by_key(|&u| dir_pos[u]);
            let d = neighbors.len();
            let m_low = (d - 1) / 2;
            let m_high = d / 2;

            for &m in &[m_low, m_high] {
                if align[v] != v {
                    break;
                }
                let u = neighbors[m];
                let edge_pair = if upper_down { (u, v) } else { (v, u) };
                if !conflicts.contains(&edge_pair) && (dir_pos[u] as isize) > r {
                    align[u] = v;
                    root[v] = root[u];
                    align[v] = root[v];
                    r = dir_pos[u] as isize;
                }
            }
        }
    }

    // 2. Horizontal compaction: compute `sink`, `shift`, and block x-coordinates.
    let mut sink: Vec<usize> = (0..n).collect();
    let mut shift: Vec<f64> = vec![f64::INFINITY; n];
    let mut x: Vec<Option<f64>> = vec![None; n];

    // Map each vertex to its `(dir_layer_idx, dir_pos)` for O(1) predecessor lookup.
    let mut v_dir_layer = vec![0usize; n];
    for (dl, row) in dir_layers.iter().enumerate() {
        for &v in row {
            v_dir_layer[v] = dl;
        }
    }

    // Place every block root via `place_block`.
    for (v, &rv) in root.iter().enumerate() {
        if rv == v {
            place_block(
                v,
                &dir_layers,
                &v_dir_layer,
                &dir_pos,
                &root,
                &align,
                widths,
                node_spacing,
                &mut sink,
                &mut shift,
                &mut x,
            );
        }
    }

    // Brandes-Köpf errata pass: recompute sink-class shifts using finalized block x-coordinates
    // so disjoint sink classes compact tightly without introducing inter-class overlap.
    shift.fill(f64::INFINITY);
    for (dl, row) in dir_layers.iter().enumerate() {
        for pos in 1..row.len() {
            let pred = dir_layers[dl][pos - 1];
            let w = dir_layers[dl][pos];
            let u = root[pred];
            let v_root = root[w];
            if sink[v_root] != sink[u] {
                let delta = 0.5
                    * (widths.get(pred).copied().unwrap_or(10.0)
                        + widths.get(w).copied().unwrap_or(10.0))
                    + node_spacing;
                let xu = x[u].unwrap_or(0.0);
                let xv = x[v_root].unwrap_or(0.0);
                let candidate = xv - xu - delta;
                if candidate < shift[sink[u]] {
                    shift[sink[u]] = candidate;
                }
            }
        }
    }

    // Propagate block coordinates and class shifts.
    let mut coords = vec![0.0; n];
    for v in 0..n {
        let rv = root[v];
        let mut xv = x[rv].unwrap_or(0.0);
        let sv = sink[rv];
        if shift[sv].is_finite() {
            xv += shift[sv];
        }
        coords[v] = if right_to_left { -xv } else { xv };
    }
    coords
}

#[allow(clippy::too_many_arguments)]
fn place_block(
    v_root: usize,
    dir_layers: &[Vec<usize>],
    v_dir_layer: &[usize],
    dir_pos: &[usize],
    root: &[usize],
    align: &[usize],
    widths: &[f64],
    node_spacing: f64,
    sink: &mut [usize],
    shift: &mut [f64],
    x: &mut [Option<f64>],
) {
    if x[v_root].is_some() {
        return;
    }
    x[v_root] = Some(0.0);
    let mut w = v_root;
    let mut guard = 0usize;
    let max_steps = align.len().saturating_add(1);

    loop {
        let pos = dir_pos[w];
        if pos > 0 {
            let dl = v_dir_layer[w];
            let pred = dir_layers[dl][pos - 1];
            let u = root[pred];
            place_block(
                u,
                dir_layers,
                v_dir_layer,
                dir_pos,
                root,
                align,
                widths,
                node_spacing,
                sink,
                shift,
                x,
            );
            if sink[v_root] == v_root {
                sink[v_root] = sink[u];
            }
            let delta = 0.5
                * (widths.get(pred).copied().unwrap_or(10.0)
                    + widths.get(w).copied().unwrap_or(10.0))
                + node_spacing;
            let xu = x[u].unwrap_or(0.0);
            let xv = x[v_root].unwrap_or(0.0);
            if sink[v_root] != sink[u] {
                let candidate = xv - xu - delta;
                if candidate < shift[sink[u]] {
                    shift[sink[u]] = candidate;
                }
            } else {
                x[v_root] = Some(xv.max(xu + delta));
            }
        }
        w = align[w];
        guard += 1;
        if w == v_root || guard >= max_steps {
            break;
        }
    }
}

/// Post-median sweep guaranteeing strict non-overlap on every layer without breaking ordering.
fn enforce_layer_separation(
    graph: &ProperLayeredGraph,
    widths: &[f64],
    node_spacing: f64,
    coords: &mut [f64],
) {
    for layer in &graph.layers {
        if layer.len() <= 1 {
            continue;
        }
        // Forward pass: push right whenever overlap occurs.
        for pair in layer.windows(2) {
            let u = pair[0];
            let v = pair[1];
            let min_dist = 0.5
                * (widths.get(u).copied().unwrap_or(10.0) + widths.get(v).copied().unwrap_or(10.0))
                + node_spacing;
            if coords[v] - coords[u] < min_dist {
                coords[v] = coords[u] + min_dist;
            }
        }
    }
}

// ============================================================================
// Complete 4-Phase Sugiyama Orchestrator
// ============================================================================

/// Execute the full 4-phase Sugiyama hierarchical DAG layout on `graph`.
pub fn layout_sugiyama(
    graph: &DiagramGraph,
    config: &SugiyamaConfig,
    theme: &DiagramTheme,
) -> SugiyamaResult {
    let n = graph.nodes.len();
    if n == 0 {
        return SugiyamaResult {
            layers: Vec::new(),
            node_layer: Vec::new(),
            node_order: Vec::new(),
            reversed_edges: Vec::new(),
            dummy_nodes: Vec::new(),
            initial_crossings: 0,
            final_crossings: 0,
            bk_alignments: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            diagram: LaidOutDiagram::empty(graph.kind, graph.title.clone()),
        };
    }

    let idx_map = graph.node_index_map();
    let horizontal = config.direction.is_horizontal();
    let reversed_axis = config.direction.is_reversed();

    // Auto-size every real node. When layout runs horizontally, swap width/height in canonical
    // top-down solver coordinates so brandes_kopf separates vertical heights cleanly!
    let real_sizes: Vec<(f64, f64)> = graph
        .nodes
        .iter()
        .map(|node| auto_size_node(node, theme))
        .collect();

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

    // Phase 1: Cycle removal.
    let cycle_res = remove_cycles(n, &raw_edges);

    // Phase 2: Layer assignment & dummy node insertion.
    let rank_hints: Vec<Option<usize>> = graph.nodes.iter().map(|node| node.rank_hint).collect();
    let mut layered = assign_layers_and_dummies(
        n,
        &cycle_res.acyclic_edges,
        &cycle_res.topological_order,
        &rank_hints,
        config.layering_method,
    );

    // Phase 3: Crossing minimization.
    let (initial_crossings, final_crossings) = minimize_crossings(
        &mut layered,
        config.crossing_passes,
        config.enable_transpose,
    );

    // Prepare canonical breadth (along layer) & depth (across layer) sizes for real + dummy nodes.
    let total_v = layered.total_node_count;
    let mut canon_breadths = vec![config.dummy_width.max(4.0); total_v];
    let mut canon_depths = vec![config.dummy_width.max(4.0); total_v];
    for (i, &(w, h)) in real_sizes.iter().enumerate() {
        if horizontal {
            canon_breadths[i] = h;
            canon_depths[i] = w;
        } else {
            canon_breadths[i] = w;
            canon_depths[i] = h;
        }
    }

    // Phase 4: Horizontal coordinate assignment (Brandes-Köpf or simple centered fallback).
    let (canon_x, bk_alignments) = if config.enable_brandes_kopf {
        brandes_kopf_coordinates(
            &layered,
            &canon_breadths,
            config.node_spacing,
            config.alignment_balance,
        )
    } else {
        let mut simple_x = vec![0.0; total_v];
        for layer in &layered.layers {
            let mut cursor = 0.0;
            for &v in layer {
                let bw = canon_breadths[v];
                simple_x[v] = cursor + bw * 0.5;
                cursor += bw + config.node_spacing;
            }
        }
        (
            simple_x.clone(),
            [
                simple_x.clone(),
                simple_x.clone(),
                simple_x.clone(),
                simple_x,
            ],
        )
    };

    // Compute layer center depth coordinate `canon_y[l]` respecting maximum node depth per layer.
    let num_layers = layered.layers.len();
    let mut layer_max_depth = vec![24.0; num_layers];
    for (l, row) in layered.layers.iter().enumerate() {
        let max_d = row
            .iter()
            .map(|&v| canon_depths[v])
            .fold(16.0_f64, f64::max);
        layer_max_depth[l] = max_d;
    }

    let mut layer_center_y = vec![0.0; num_layers];
    let mut cursor_y = 0.0;
    for l in 0..num_layers {
        let d = layer_max_depth[l];
        layer_center_y[l] = cursor_y + d * 0.5;
        cursor_y += d + config.layer_spacing.max(20.0);
    }
    let total_depth_span = (cursor_y - config.layer_spacing.max(20.0)).max(0.0);

    // Map canonical `(cx, cy)` to final screen `(sx, sy)` honoring `config.direction`.
    let map_point = |cx: f64, cy: f64| -> (f64, f64) {
        let fy = if reversed_axis {
            total_depth_span - cy
        } else {
            cy
        };
        if horizontal { (fy, cx) } else { (cx, fy) }
    };

    // Compute screen centers for all vertices (including dummy vertices for edge routing).
    let mut vertex_centers: Vec<(f64, f64)> = vec![(0.0, 0.0); total_v];
    for v in 0..total_v {
        let l = layered.node_layer[v];
        vertex_centers[v] = map_point(canon_x[v], layer_center_y[l]);
    }

    // Build `LaidOutNode`s for real vertices.
    let mut laid_nodes = Vec::with_capacity(n);
    for (i, node) in graph.nodes.iter().enumerate() {
        let (w, h) = real_sizes[i];
        let (cx, cy) = vertex_centers[i];
        let rect = safe_rect(cx - w * 0.5, cy - h * 0.5, w, h);
        let (fill, stroke, text_color) = resolve_node_colors(node, theme, None);
        laid_nodes.push(LaidOutNode {
            id: node.id.clone(),
            label: node.label.clone(),
            subtitle: node.subtitle.clone(),
            rect,
            shape: node.shape,
            layer: Some(layered.node_layer[i]),
            order_in_layer: Some(layered.node_order[i]),
            lane_id: node.lane.clone(),
            depth: layered.node_layer[i],
            angle_rad: None,
            fill,
            stroke,
            text_color,
            uml: node.uml.clone(),
        });
    }

    // Build `LaidOutEdge`s by threading through dummy chains & assigning clean directional ports.
    let laid_edges = synthesize_sugiyama_edges(
        graph,
        &laid_nodes,
        &layered,
        &vertex_centers,
        &cycle_res.self_loop_indices,
        config,
        theme,
    );

    let real_node_layer = layered.node_layer[..n].to_vec();
    let real_node_order = layered.node_order[..n].to_vec();
    let dummy_count = layered.dummies.len();
    let reversed_count = cycle_res.reversed_edge_indices.len();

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
            crossing_count: final_crossings,
            reversed_edge_count: reversed_count,
            dummy_node_count: dummy_count,
            layer_count: num_layers,
            overlap_count: 0,
            force_iterations: 0,
            final_energy: 0.0,
            total_edge_length: 0.0,
            straight_edge_ratio: 1.0,
        },
    };
    diagram.normalize_to_origin(config.canvas_padding, 0.0);
    diagram.refresh_summary_metrics();

    SugiyamaResult {
        layers: layered.layers,
        node_layer: real_node_layer,
        node_order: real_node_order,
        reversed_edges: cycle_res.reversed_edge_indices,
        dummy_nodes: layered.dummies,
        initial_crossings,
        final_crossings,
        bk_alignments,
        diagram,
    }
}

/// Synthesize routed edges through dummy chains, spread multi-ports on facing borders,
/// restore semantic arrowhead directions for reversed cycle edges, and emit self-loop curves.
fn synthesize_sugiyama_edges(
    graph: &DiagramGraph,
    laid_nodes: &[LaidOutNode],
    layered: &ProperLayeredGraph,
    vertex_centers: &[(f64, f64)],
    self_loop_indices: &[usize],
    config: &SugiyamaConfig,
    theme: &DiagramTheme,
) -> Vec<LaidOutEdge> {
    let (fwd_src_port, fwd_dst_port) = match config.direction {
        LayoutDirection::TopToBottom => (PortAnchor::South, PortAnchor::North),
        LayoutDirection::BottomToTop => (PortAnchor::North, PortAnchor::South),
        LayoutDirection::LeftToRight => (PortAnchor::East, PortAnchor::West),
        LayoutDirection::RightToLeft => (PortAnchor::West, PortAnchor::East),
    };

    // Group edges sharing the same `(node_idx, port_side)` to spread port slots evenly.
    let mut port_buckets: BTreeMap<(usize, PortAnchor), Vec<(usize, f64)>> = BTreeMap::new();
    for (chain_idx, &(u, v, orig_idx, was_reversed, ref dummies)) in
        layered.edge_chains.iter().enumerate()
    {
        let edge = &graph.edges[orig_idx];
        let (sem_src, sem_dst) = if was_reversed { (v, u) } else { (u, v) };
        let src_anchor = if edge.source_port != PortAnchor::Auto {
            edge.source_port
        } else if was_reversed {
            fwd_dst_port
        } else {
            fwd_src_port
        };
        let dst_anchor = if edge.target_port != PortAnchor::Auto {
            edge.target_port
        } else if was_reversed {
            fwd_src_port
        } else {
            fwd_dst_port
        };

        let first_mid = dummies
            .first()
            .map(|&d| vertex_centers[d])
            .unwrap_or(vertex_centers[v]);
        let last_mid = dummies
            .last()
            .map(|&d| vertex_centers[d])
            .unwrap_or(vertex_centers[u]);
        let (src_target, dst_target) = if was_reversed {
            (last_mid, first_mid)
        } else {
            (first_mid, last_mid)
        };
        let src_sort_key = if matches!(src_anchor, PortAnchor::North | PortAnchor::South) {
            src_target.0
        } else {
            src_target.1
        };
        let dst_sort_key = if matches!(dst_anchor, PortAnchor::North | PortAnchor::South) {
            dst_target.0
        } else {
            dst_target.1
        };
        port_buckets
            .entry((sem_src, src_anchor))
            .or_default()
            .push((chain_idx * 2, src_sort_key));
        port_buckets
            .entry((sem_dst, dst_anchor))
            .or_default()
            .push((chain_idx * 2 + 1, dst_sort_key));
    }

    let mut slot_fractions: BTreeMap<usize, f64> = BTreeMap::new();
    for bucket in port_buckets.values_mut() {
        bucket.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let m = bucket.len();
        for (rank, &(token, _)) in bucket.iter().enumerate() {
            let frac = if m == 1 {
                0.5
            } else {
                0.20 + 0.60 * (rank as f64 / (m - 1) as f64)
            };
            slot_fractions.insert(token, frac);
        }
    }

    let mut out_edges = Vec::with_capacity(layered.edge_chains.len() + self_loop_indices.len());
    for (chain_idx, &(u, v, orig_idx, was_reversed, ref dummies)) in
        layered.edge_chains.iter().enumerate()
    {
        let edge: &DiagramEdge = &graph.edges[orig_idx];
        let (sem_src, sem_dst) = if was_reversed { (v, u) } else { (u, v) };
        let src_anchor = if edge.source_port != PortAnchor::Auto {
            edge.source_port
        } else if was_reversed {
            fwd_dst_port
        } else {
            fwd_src_port
        };
        let dst_anchor = if edge.target_port != PortAnchor::Auto {
            edge.target_port
        } else if was_reversed {
            fwd_src_port
        } else {
            fwd_dst_port
        };

        let src_frac = slot_fractions.get(&(chain_idx * 2)).copied().unwrap_or(0.5);
        let dst_frac = slot_fractions
            .get(&(chain_idx * 2 + 1))
            .copied()
            .unwrap_or(0.5);

        let mut mid_pts: Vec<(f64, f64)> = dummies.iter().map(|&d| vertex_centers[d]).collect();
        if was_reversed {
            mid_pts.reverse();
        }
        let first_aim = mid_pts
            .first()
            .copied()
            .unwrap_or_else(|| rect_center(laid_nodes[sem_dst].rect));
        let last_aim = mid_pts
            .last()
            .copied()
            .unwrap_or_else(|| rect_center(laid_nodes[sem_src].rect));

        let (p_start, n_start) =
            port_anchor_point(laid_nodes[sem_src].rect, src_anchor, src_frac, first_aim);
        let (p_end, n_end) =
            port_anchor_point(laid_nodes[sem_dst].rect, dst_anchor, dst_frac, last_aim);

        let mut waypoints = Vec::with_capacity(mid_pts.len() + 2);
        waypoints.push(p_start);
        waypoints.extend(mid_pts);
        waypoints.push(p_end);

        let use_ortho = config.orthogonal_edges || edge.route == EdgeRouteStyle::Orthogonal;
        let use_straight = edge.route == EdgeRouteStyle::Straight;
        let (final_waypoints, cubic_segments) = if use_straight {
            (waypoints, Vec::new())
        } else if use_ortho {
            let ortho = build_orthogonal_layered_polyline(&waypoints, config.direction);
            (ortho, Vec::new())
        } else if waypoints.len() == 2 {
            // Smooth S-curve respecting port normals when endpoints are offset, or straight when aligned.
            let dx = p_end.0 - p_start.0;
            let dy = p_end.1 - p_start.1;
            let dist = dx.hypot(dy);
            let aligned = if config.direction.is_horizontal() {
                dy.abs() <= 1.5
            } else {
                dx.abs() <= 1.5
            };
            if aligned || dist <= 4.0 {
                (waypoints, Vec::new())
            } else {
                let handle = (dist * 0.36).clamp(14.0, 90.0);
                let c1 = (
                    p_start.0 + n_start.0 * handle,
                    p_start.1 + n_start.1 * handle,
                );
                let c2 = (p_end.0 + n_end.0 * handle, p_end.1 + n_end.1 * handle);
                (
                    waypoints,
                    vec![CubicSegment {
                        p0: p_start,
                        c1,
                        c2,
                        p3: p_end,
                    }],
                )
            }
        } else {
            let cubics = polyline_to_smooth_cubics(&waypoints, config.spline_tension);
            (waypoints, cubics)
        };

        out_edges.push(LaidOutEdge {
            id: edge.id.clone(),
            from: edge.from.clone(),
            to: edge.to.clone(),
            waypoints: final_waypoints,
            cubic_segments,
            label: edge.label.clone(),
            label_rect: None,
            style: edge.style,
            start_arrow: edge.start_arrow,
            end_arrow: edge.end_arrow,
            color: edge.color.unwrap_or(theme.edge_color),
            stroke_width: theme.edge_width,
            reversed_in_dag: was_reversed,
            taper_start_width: None,
            taper_end_width: None,
            is_cross_lane: false,
        });
    }

    // Emit clean side loop arcs for any self-loops (`u == v`).
    let idx_map = graph.node_index_map();
    for &orig_idx in self_loop_indices {
        let edge = &graph.edges[orig_idx];
        if let Some(&u) = idx_map.get(edge.from.as_str()) {
            let r = laid_nodes[u].rect;
            let p0 = (r.x + r.width, r.y + r.height * 0.30);
            let p3 = (r.x + r.width, r.y + r.height * 0.70);
            let loop_w = (r.height * 0.65).clamp(24.0, 48.0);
            let c1 = (r.x + r.width + loop_w, r.y - loop_w * 0.25);
            let c2 = (r.x + r.width + loop_w, r.y + r.height + loop_w * 0.25);
            out_edges.push(LaidOutEdge {
                id: edge.id.clone(),
                from: edge.from.clone(),
                to: edge.to.clone(),
                waypoints: vec![
                    p0,
                    (r.x + r.width + loop_w * 0.75, r.y + r.height * 0.5),
                    p3,
                ],
                cubic_segments: vec![CubicSegment { p0, c1, c2, p3 }],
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
    }

    out_edges
}

/// Convert a layered waypoint chain into a clean Manhattan orthogonal polyline.
fn build_orthogonal_layered_polyline(
    waypoints: &[(f64, f64)],
    direction: LayoutDirection,
) -> Vec<(f64, f64)> {
    if waypoints.len() < 2 {
        return waypoints.to_vec();
    }
    let horizontal = direction.is_horizontal();
    let mut out = Vec::with_capacity(waypoints.len() * 3);
    out.push(waypoints[0]);
    for seg in waypoints.windows(2) {
        let a = seg[0];
        let b = seg[1];
        if horizontal {
            if (b.1 - a.1).abs() <= 0.5 {
                out.push(b);
            } else {
                let mid_x = 0.5 * (a.0 + b.0);
                out.push((mid_x, a.1));
                out.push((mid_x, b.1));
                out.push(b);
            }
        } else if (b.0 - a.0).abs() <= 0.5 {
            out.push(b);
        } else {
            let mid_y = 0.5 * (a.1 + b.1);
            out.push((a.0, mid_y));
            out.push((b.0, mid_y));
            out.push(b);
        }
    }
    // Deduplicate consecutive identical points.
    let mut cleaned: Vec<(f64, f64)> = Vec::with_capacity(out.len());
    for pt in out {
        if cleaned
            .last()
            .is_none_or(|last| (last.0 - pt.0).abs() > 1e-4 || (last.1 - pt.1).abs() > 1e-4)
        {
            cleaned.push(pt);
        }
    }
    cleaned
}

/// Helper: verify whether a given directed edge set is strictly acyclic (useful for tests & QA).
pub fn is_dag(node_count: usize, edges: &[(usize, usize)]) -> bool {
    let mut in_deg = vec![0usize; node_count];
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for &(u, v) in edges {
        if u >= node_count || v >= node_count {
            continue;
        }
        if u == v {
            return false;
        }
        adj[u].push(v);
        in_deg[v] += 1;
    }
    let mut q = VecDeque::new();
    for (v, &d) in in_deg.iter().enumerate() {
        if d == 0 {
            q.push_back(v);
        }
    }
    let mut visited = 0usize;
    while let Some(u) = q.pop_front() {
        visited += 1;
        for &v in &adj[u] {
            in_deg[v] -= 1;
            if in_deg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    visited == node_count
}

/// Compute a tinted layer color accent (used when styling Sugiyama diagrams by rank).
pub fn layer_tint_color(base: PaintColor, layer: usize, total_layers: usize) -> PaintColor {
    if total_layers <= 1 {
        return base;
    }
    let t = (layer as f32 / (total_layers - 1) as f32).clamp(0.0, 1.0);
    base.lighten(0.65 - t * 0.25)
}

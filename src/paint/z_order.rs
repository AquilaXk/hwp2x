//! Deterministic 4-plane Z-order compiler with Kahn min-heap topological sorting and
//! automatic transparency/blend-mode isolation group wrapping.
//!
//! Guarantees reproducible paint order across `(PaintPlane, z_order: i32, source_order: u32)`
//! and prevents multi-child alpha/blend double-compositing artifacts by automatically wrapping
//! translucent (`opacity < 1.0`) or non-`Normal` `BlendMode` subtrees that span multiple
//! drawable primitives in an isolated compositing backdrop (`LayerNode::IsolationGroup` /
//! `isolation: true`).

use crate::paint::commands::PaintCommand;
use crate::paint::tree::{
    BlendMode, GroupMetadata, LayerNode, PaintPlane, PlaneLayer, SceneLayerTree,
};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

const OPACITY_EPS: f32 = 1e-6;

/// Handle identifying a node registered inside [`ZOrderCompiler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ZOrderNodeId(pub usize);

/// Single schedulable entry in the 4-plane z-order compilation pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZOrderEntry {
    pub plane: PaintPlane,
    pub z_order: i32,
    pub source_order: u32,
    pub node: LayerNode,
}

/// Telemetry emitted by [`compile_scene_z_order`] and [`ZOrderCompiler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZOrderCompileStats {
    pub planes_canonicalized: usize,
    pub nodes_reordered: usize,
    pub isolation_groups_wrapped: usize,
    pub dependency_edges_resolved: usize,
    pub cycles_broken: usize,
}

/// Deterministic 4-plane z-order compiler supporting stable `(PaintPlane, z_order, source_order)`
/// ordering, optional intra-plane dependency constraints (via Kahn's min-heap topological sort),
/// and automatic isolation group wrapping.
#[derive(Debug, Clone, Default)]
pub struct ZOrderCompiler {
    entries: Vec<ZOrderEntry>,
    edges: Vec<(usize, usize)>,
    next_source_order: u32,
}

impl ZOrderCompiler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Push a [`LayerNode`] onto `plane` with explicit `z_order` and auto-incrementing `source_order`.
    pub fn push(&mut self, plane: PaintPlane, z_order: i32, node: LayerNode) -> ZOrderNodeId {
        let source_order = self.next_source_order;
        self.next_source_order = self.next_source_order.saturating_add(1);
        self.push_with_source_order(plane, z_order, source_order, node)
    }

    /// Push a [`LayerNode`] with explicit `(plane, z_order, source_order)`.
    pub fn push_with_source_order(
        &mut self,
        plane: PaintPlane,
        z_order: i32,
        source_order: u32,
        node: LayerNode,
    ) -> ZOrderNodeId {
        let id = ZOrderNodeId(self.entries.len());
        if source_order >= self.next_source_order {
            self.next_source_order = source_order.saturating_add(1);
        }
        self.entries.push(ZOrderEntry {
            plane,
            z_order,
            source_order,
            node,
        });
        id
    }

    /// Push a single leaf [`PaintCommand`] onto `plane` with explicit `z_order`.
    pub fn push_command(
        &mut self,
        plane: PaintPlane,
        z_order: i32,
        cmd: PaintCommand,
    ) -> ZOrderNodeId {
        self.push(plane, z_order, LayerNode::leaf(vec![cmd]))
    }

    /// Add an ordering constraint requiring `before` to paint prior to `after`.
    ///
    /// Constraints are enforced strictly within the same [`PaintPlane`] so the canonical
    /// 4-plane order (`MasterBackground < FlowContent < FloatOverlay < PageForeground`) is
    /// never violated. Returns `true` if the edge was accepted.
    pub fn add_dependency(&mut self, before: ZOrderNodeId, after: ZOrderNodeId) -> bool {
        if before.0 == after.0 || before.0 >= self.entries.len() || after.0 >= self.entries.len() {
            return false;
        }
        if self.entries[before.0].plane != self.entries[after.0].plane {
            return false;
        }
        self.edges.push((before.0, after.0));
        true
    }

    /// Deterministically compile all registered entries via stable min-heap topological sort
    /// across `(PaintPlane, z_order, source_order)` and apply automatic isolation wrapping.
    pub fn compile_entries(self) -> (Vec<ZOrderEntry>, ZOrderCompileStats) {
        let n = self.entries.len();
        let mut stats = ZOrderCompileStats::default();
        if n == 0 {
            return (Vec::new(), stats);
        }

        // Build adjacency list & in-degree counts (deduplicated deterministically).
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut indegree: Vec<usize> = vec![0; n];
        let mut edges = self.edges;
        edges.sort_unstable();
        edges.dedup();
        for (u, v) in edges {
            adj[u].push(v);
            indegree[v] += 1;
            stats.dependency_edges_resolved += 1;
        }

        type TopoKey = (PaintPlane, i32, u32, usize);
        let sort_key = |idx: usize, entries: &[ZOrderEntry]| -> TopoKey {
            let e = &entries[idx];
            (e.plane, e.z_order, e.source_order, idx)
        };

        // Kahn's algorithm backed by a deterministic min-heap keyed by (plane, z_order, source_order, idx).
        let mut ready: BinaryHeap<Reverse<TopoKey>> = BinaryHeap::with_capacity(n);
        for (idx, &deg) in indegree.iter().enumerate() {
            if deg == 0 {
                ready.push(Reverse(sort_key(idx, &self.entries)));
            }
        }

        let mut visited = vec![false; n];
        let mut order = Vec::with_capacity(n);

        while order.len() < n {
            if let Some(Reverse((_, _, _, u))) = ready.pop() {
                if visited[u] {
                    continue;
                }
                visited[u] = true;
                order.push(u);
                for &v in &adj[u] {
                    indegree[v] = indegree[v].saturating_sub(1);
                    if indegree[v] == 0 && !visited[v] {
                        ready.push(Reverse(sort_key(v, &self.entries)));
                    }
                }
            } else {
                // Deterministic cycle-breaking: pick unvisited node with smallest canonical key.
                if let Some(next_idx) = (0..n)
                    .filter(|&i| !visited[i])
                    .min_by_key(|&i| sort_key(i, &self.entries))
                {
                    stats.cycles_broken += 1;
                    visited[next_idx] = true;
                    order.push(next_idx);
                    for &v in &adj[next_idx] {
                        indegree[v] = indegree[v].saturating_sub(1);
                        if indegree[v] == 0 && !visited[v] {
                            ready.push(Reverse(sort_key(v, &self.entries)));
                        }
                    }
                } else {
                    break;
                }
            }
        }

        for (pos, &orig_idx) in order.iter().enumerate() {
            if pos != orig_idx {
                stats.nodes_reordered += 1;
            }
        }

        let mut slots: Vec<Option<ZOrderEntry>> = self.entries.into_iter().map(Some).collect();
        let mut compiled = Vec::with_capacity(n);
        for idx in order {
            if let Some(mut entry) = slots[idx].take() {
                entry.node = compile_node_recursive(entry.node, &mut stats);
                compiled.push(entry);
            }
        }

        (compiled, stats)
    }

    /// Compile all entries into a canonical 4-plane [`SceneLayerTree`].
    pub fn compile_into_tree(
        self,
        page_index: usize,
        width_px: f64,
        height_px: f64,
    ) -> (SceneLayerTree, ZOrderCompileStats) {
        let (compiled, stats) = self.compile_entries();
        let mut tree = SceneLayerTree::new(page_index, width_px, height_px);

        // Track monotonic effective z_order per plane so SceneLayerTree::flatten_to_commands
        // always preserves explicit topological constraints when edges override raw z_order.
        let mut last_plane_z: [Option<i32>; 4] = [None; 4];

        for entry in compiled {
            let p_idx = entry.plane.index();
            let node_z = entry.node.z_order();
            let mut effective_z = entry.z_order.max(node_z);
            let mut node = entry.node;

            if let Some(prev_z) = last_plane_z[p_idx]
                && effective_z < prev_z
            {
                effective_z = prev_z;
            }
            last_plane_z[p_idx] = Some(effective_z);

            // Synchronize node's metadata z_order if it disagrees with the compiled order.
            if node.z_order() != effective_z {
                node = set_node_z_order(node, effective_z);
            }

            tree.push_node(entry.plane, node);
        }

        (tree, stats)
    }
}

/// Canonicalize an existing [`SceneLayerTree`] in place:
/// 1. Normalizes `tree.planes` into strictly the 4 canonical [`PaintPlane::ALL`] planes in order.
/// 2. Stably sorts every plane's nodes and every nested group's children by `(z_order, source_order)`.
/// 3. Automatically wraps multi-child translucent (`opacity < 1.0`) or non-`Normal` `BlendMode`
///    subtrees in isolated compositing groups.
pub fn compile_scene_z_order(tree: &mut SceneLayerTree) -> ZOrderCompileStats {
    let mut stats = ZOrderCompileStats::default();

    let needs_plane_canon = tree.planes.len() != PaintPlane::ALL.len()
        || tree
            .planes
            .iter()
            .zip(PaintPlane::ALL.iter())
            .any(|(layer, expected)| layer.plane != *expected);

    let mut buckets: [Vec<LayerNode>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for layer in std::mem::take(&mut tree.planes) {
        buckets[layer.plane.index()].extend(layer.nodes);
    }
    if needs_plane_canon {
        stats.planes_canonicalized += 1;
    }

    tree.planes = PaintPlane::ALL
        .into_iter()
        .zip(buckets)
        .map(|(plane, nodes)| {
            let sorted = compile_children_stable(nodes, &mut stats);
            PlaneLayer {
                plane,
                nodes: sorted,
            }
        })
        .collect();

    stats
}

/// Automatically enforce isolation group wrapping on `node` whenever `BlendMode != Normal`
/// or `opacity < 1.0` spans multiple drawable children.
pub fn enforce_isolation_groups(node: LayerNode, stats: &mut ZOrderCompileStats) -> LayerNode {
    match node {
        LayerNode::Leaf { .. } => node,

        LayerNode::Transform { matrix, child } => LayerNode::Transform {
            matrix,
            child: Box::new(enforce_isolation_groups(*child, stats)),
        },

        LayerNode::Clip { shape, child } => LayerNode::Clip {
            shape,
            child: Box::new(enforce_isolation_groups(*child, stats)),
        },

        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            let inner = enforce_isolation_groups(*child, stats);
            let needs_iso = (blend_mode != BlendMode::Normal || opacity < 1.0 - OPACITY_EPS)
                && node_drawable_units(&inner) > 1;
            if needs_iso {
                stats.isolation_groups_wrapped += 1;
                let children = match inner {
                    LayerNode::Group {
                        transform: None,
                        clip: None,
                        opacity: inner_op,
                        blend_mode: BlendMode::Normal,
                        isolation: false,
                        metadata: None,
                        children,
                    } if (inner_op - 1.0).abs() <= OPACITY_EPS => children,
                    other => vec![other],
                };
                LayerNode::IsolationGroup {
                    opacity,
                    blend_mode,
                    metadata: None,
                    children,
                }
            } else {
                LayerNode::Opacity {
                    opacity,
                    blend_mode,
                    child: Box::new(inner),
                }
            }
        }

        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            let wrapped: Vec<LayerNode> = children
                .into_iter()
                .map(|c| enforce_isolation_groups(c, stats))
                .collect();
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
                children: wrapped,
            }
        }

        LayerNode::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            mut isolation,
            metadata,
            children,
        } => {
            let wrapped: Vec<LayerNode> = children
                .into_iter()
                .map(|c| enforce_isolation_groups(c, stats))
                .collect();

            let needs_iso = (blend_mode != BlendMode::Normal || opacity < 1.0 - OPACITY_EPS)
                && slice_drawable_units(&wrapped) > 1;

            if needs_iso && !isolation {
                stats.isolation_groups_wrapped += 1;
                if transform.is_none() && clip.is_none() {
                    return LayerNode::IsolationGroup {
                        opacity,
                        blend_mode,
                        metadata,
                        children: wrapped,
                    };
                }
                isolation = true;
            }

            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
                children: wrapped,
            }
        }
    }
}

// ============================================================================
// Internal Stable Sorting & Drawable Counting Helpers
// ============================================================================

fn compile_children_stable(
    nodes: Vec<LayerNode>,
    stats: &mut ZOrderCompileStats,
) -> Vec<LayerNode> {
    let mut keyed: Vec<(i32, u32, LayerNode)> = nodes
        .into_iter()
        .enumerate()
        .map(|(idx, node)| {
            let compiled = compile_node_recursive(node, stats);
            (compiled.z_order(), idx as u32, compiled)
        })
        .collect();

    let already_sorted = keyed
        .windows(2)
        .all(|w| (w[0].0, w[0].1) <= (w[1].0, w[1].1));
    if !already_sorted {
        keyed.sort_by_key(|(z, src, _)| (*z, *src));
        for (new_pos, &(_, orig_pos, _)) in keyed.iter().enumerate() {
            if new_pos as u32 != orig_pos {
                stats.nodes_reordered += 1;
            }
        }
    }

    keyed.into_iter().map(|(_, _, n)| n).collect()
}

fn compile_node_recursive(node: LayerNode, stats: &mut ZOrderCompileStats) -> LayerNode {
    let sorted = match node {
        LayerNode::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
            children,
        } => LayerNode::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
            children: compile_children_stable(children, stats),
        },
        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children: compile_children_stable(children, stats),
        },
        LayerNode::Transform { matrix, child } => LayerNode::Transform {
            matrix,
            child: Box::new(compile_node_recursive(*child, stats)),
        },
        LayerNode::Clip { shape, child } => LayerNode::Clip {
            shape,
            child: Box::new(compile_node_recursive(*child, stats)),
        },
        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => LayerNode::Opacity {
            opacity,
            blend_mode,
            child: Box::new(compile_node_recursive(*child, stats)),
        },
        leaf @ LayerNode::Leaf { .. } => leaf,
    };

    enforce_isolation_groups(sorted, stats)
}

/// Count how many visual drawing units exist inside `nodes` (saturated at 2, since isolation
/// triggers whenever a translucent/blended group spans `> 1` visual children).
fn slice_drawable_units(nodes: &[LayerNode]) -> usize {
    let mut count = 0usize;
    for node in nodes {
        count = count.saturating_add(node_drawable_units(node));
        if count > 1 {
            return count;
        }
    }
    count
}

fn node_drawable_units(node: &LayerNode) -> usize {
    match node {
        LayerNode::Leaf { commands } => {
            let mut count = 0usize;
            for cmd in commands {
                if is_drawable_command(cmd) {
                    count += 1;
                    if count > 1 {
                        return count;
                    }
                }
            }
            count
        }
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            slice_drawable_units(children)
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => node_drawable_units(child),
    }
}

fn is_drawable_command(cmd: &PaintCommand) -> bool {
    !matches!(
        cmd,
        PaintCommand::Save
            | PaintCommand::Restore
            | PaintCommand::ConcatTransform(_)
            | PaintCommand::PushClip { .. }
            | PaintCommand::PopClip
            | PaintCommand::PushOpacity { .. }
            | PaintCommand::PopOpacity
    )
}

fn set_node_z_order(node: LayerNode, z_order: i32) -> LayerNode {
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
            let mut meta = metadata.unwrap_or_default();
            meta.z_order = z_order;
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata: Some(meta),
                children,
            }
        }
        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            let mut meta = metadata.unwrap_or_default();
            meta.z_order = z_order;
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                metadata: Some(meta),
                children,
            }
        }
        other => {
            if z_order == 0 {
                other
            } else {
                LayerNode::Group {
                    transform: None,
                    clip: None,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    isolation: false,
                    metadata: Some(GroupMetadata {
                        z_order,
                        ..GroupMetadata::default()
                    }),
                    children: vec![other],
                }
            }
        }
    }
}

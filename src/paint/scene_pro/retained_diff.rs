//! Incremental Retained Scene-Graph & Structural Tree Differ (`retained_diff`).
//!
//! Compares frame `N` against frame `N+1` in `O(changed nodes)` by short-circuiting untouched
//! subtrees via cached bottom-up Merkle FNV-1a subtree hashes (`RetainedNode::subtree_hash`),
//! reconciling sibling lists via prefix/suffix hash trimming + key/semantic-ID/hash/LCS
//! alignment, and emitting minimal [`SceneDiffPatch`] mutation lists alongside exact old and new
//! world-space dirty bounding rectangles.

use crate::paint::optimize::rect_is_finite;
use crate::paint::scene_pro::{
    GEOM_EPS, NodeKey, RetainedNode, RetainedNodeKind, RetainedSceneGraph, SceneDiffPatch,
    SceneMutation, SceneProResult, canonical_f32_bits, rect_area, rect_expand, rect_union,
};
use crate::paint::tree::{PaintPlane, SceneLayerTree};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Configuration knobs for [`RetainedDiffer`] and [`diff_retained_graphs`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MerkleDiffConfig {
    /// Match moved or edited sibling groups by `GroupMetadata::id` across rebuilt trees.
    pub enable_semantic_id_matching: bool,
    /// Match reordered untouched siblings by identical `subtree_hash`.
    pub enable_hash_move_matching: bool,
    /// Maximum middle-slice window size for exact DP LCS alignment; larger slices fall back to
    /// deterministic positional pairing to preserve linear-time latency.
    pub max_lcs_window: usize,
    /// Optional outward inflation (in CSS px) applied to every emitted dirty rect.
    pub dirty_rect_pad_px: f64,
    /// When `false`, skips constructing `SceneMutation` payloads and computes only dirty rects
    /// and telemetry (useful for pure invalidation passes).
    pub emit_mutations: bool,
}

impl Default for MerkleDiffConfig {
    fn default() -> Self {
        Self {
            enable_semantic_id_matching: true,
            enable_hash_move_matching: true,
            max_lcs_window: 256,
            dirty_rect_pad_px: 0.0,
            emit_mutations: true,
        }
    }
}

/// Detailed performance and match-provenance telemetry from a single Merkle tree diff pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MerkleDiffStats {
    /// Number of nodes actually inspected in the old graph.
    pub visited_old_nodes: usize,
    /// Number of nodes actually inspected in the new graph.
    pub visited_new_nodes: usize,
    /// Number of untouched subtrees completely skipped in `O(1)` via matching Merkle hashes.
    pub skipped_subtrees: usize,
    /// Total number of nodes inside all skipped subtrees.
    pub skipped_nodes: usize,
    /// Sibling pairs matched via identical persistent `NodeKey`.
    pub matched_by_key: usize,
    /// Sibling pairs matched via `GroupMetadata::id`.
    pub matched_by_semantic_id: usize,
    /// Sibling pairs matched via identical `subtree_hash`.
    pub matched_by_hash: usize,
    /// Sibling pairs matched via LCS or positional fallback.
    pub matched_by_position: usize,
    /// Number of `SceneMutation` operations emitted into the patch.
    pub emitted_mutations: usize,
    /// Number of old-frame dirty rects emitted.
    pub old_dirty_count: usize,
    /// Number of new-frame dirty rects emitted.
    pub new_dirty_count: usize,
    /// `true` when `old.root_hash == new.root_hash` short-circuited the entire diff in `O(1)`.
    pub fast_path_identical_root: bool,
}

impl MerkleDiffStats {
    /// Total visited nodes across both graphs.
    #[inline]
    pub fn total_visited(&self) -> usize {
        self.visited_old_nodes + self.visited_new_nodes
    }
}

/// Reusable retained scene-graph structural differ parameterized by [`MerkleDiffConfig`].
#[derive(Debug, Clone, Default)]
pub struct RetainedDiffer {
    config: MerkleDiffConfig,
}

impl RetainedDiffer {
    pub fn new(config: MerkleDiffConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &MerkleDiffConfig {
        &self.config
    }

    /// Diff retained graph `old` (frame `N`) against `new` (frame `N+1`) in `O(changed nodes)`.
    pub fn diff(
        &self,
        old: &RetainedSceneGraph,
        new: &RetainedSceneGraph,
    ) -> (SceneDiffPatch, MerkleDiffStats) {
        diff_retained_graphs(old, new, &self.config)
    }

    /// Convenience wrapper diffing two raw Paint IR v2 [`SceneLayerTree`] snapshots.
    pub fn diff_scene_trees(
        &self,
        old: &SceneLayerTree,
        new: &SceneLayerTree,
    ) -> (SceneDiffPatch, MerkleDiffStats) {
        let old_graph = RetainedSceneGraph::from_scene_tree(old);
        let new_graph = RetainedSceneGraph::from_scene_tree(new);
        self.diff(&old_graph, &new_graph)
    }
}

/// Diff two [`SceneLayerTree`] frames using default [`MerkleDiffConfig`].
pub fn diff_scene_layer_trees(
    old: &SceneLayerTree,
    new: &SceneLayerTree,
) -> (SceneDiffPatch, MerkleDiffStats) {
    RetainedDiffer::default().diff_scene_trees(old, new)
}

/// Diff two [`RetainedSceneGraph`] frames in `O(changed nodes)`, skipping untouched subtrees
/// in `O(1)` via bottom-up Merkle hashes and emitting minimal mutations + exact dirty rects.
pub fn diff_retained_graphs(
    old: &RetainedSceneGraph,
    new: &RetainedSceneGraph,
    config: &MerkleDiffConfig,
) -> (SceneDiffPatch, MerkleDiffStats) {
    let mut patch = SceneDiffPatch {
        from_revision: old.revision,
        to_revision: new.revision,
        old_root_hash: old.root_hash,
        new_root_hash: new.root_hash,
        ..SceneDiffPatch::default()
    };
    let mut stats = MerkleDiffStats::default();

    let geometry_changed = (old.width_px - new.width_px).abs() > GEOM_EPS
        || (old.height_px - new.height_px).abs() > GEOM_EPS
        || old.profile != new.profile;

    // O(1) root Merkle hash fast path: zero child inspection when nothing changed.
    if !geometry_changed && old.root_hash == new.root_hash {
        let total = old.node_count();
        stats.fast_path_identical_root = true;
        stats.skipped_subtrees = 1;
        stats.skipped_nodes = total;
        patch.skipped_subtrees = 1;
        patch.skipped_nodes = total;
        return (patch, stats);
    }

    let mut ctx = DiffWalker {
        old,
        new,
        config,
        patch: &mut patch,
        stats: &mut stats,
    };

    if geometry_changed {
        ctx.patch.full_invalidation = true;
        if ctx.config.emit_mutations {
            ctx.patch.mutations.push(SceneMutation::UpdatePageGeometry {
                width_px: new.width_px,
                height_px: new.height_px,
                profile: new.profile,
            });
        }
        if let Some(ob) = old.page_bounds() {
            ctx.push_old_dirty(ob);
        }
        if let Some(nb) = new.page_bounds() {
            ctx.push_new_dirty(nb);
        }
    }

    for plane in PaintPlane::ALL {
        let old_pk = old.plane_root(plane);
        let new_pk = new.plane_root(plane);
        let (Some(old_pnode), Some(new_pnode)) = (old.get(old_pk), new.get(new_pk)) else {
            continue;
        };

        // O(1) per-plane Merkle hash skip!
        if !geometry_changed && old_pnode.subtree_hash == new_pnode.subtree_hash {
            ctx.record_skipped_subtree(old_pnode.subtree_node_count);
            continue;
        }

        ctx.stats.visited_old_nodes += 1;
        ctx.stats.visited_new_nodes += 1;
        ctx.diff_children(old_pk, new_pk, geometry_changed);
    }

    ctx.finalize();
    (patch, stats)
}

/// Apply a [`SceneDiffPatch`] to `graph` so its visual structure and Merkle hashes match the
/// target frame from which the patch was generated.
pub fn apply_diff_patch(
    graph: &mut RetainedSceneGraph,
    patch: &SceneDiffPatch,
) -> SceneProResult<()> {
    for mutation in &patch.mutations {
        graph.apply_mutation(mutation)?;
    }
    graph.revision = patch.to_revision;
    Ok(())
}

// ============================================================================
// Internal O(changed) Merkle Diff Walker
// ============================================================================

struct DiffWalker<'a> {
    old: &'a RetainedSceneGraph,
    new: &'a RetainedSceneGraph,
    config: &'a MerkleDiffConfig,
    patch: &'a mut SceneDiffPatch,
    stats: &'a mut MerkleDiffStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchKind {
    ExactKey,
    SemanticId,
    SubtreeHash,
    Position,
}

#[derive(Debug, Clone, Copy)]
struct ChildMatch {
    old_idx: usize,
    new_idx: usize,
    old_key: NodeKey,
    new_key: NodeKey,
    kind: MatchKind,
}

impl<'a> DiffWalker<'a> {
    fn record_skipped_subtree(&mut self, node_count: usize) {
        self.stats.skipped_subtrees += 1;
        self.stats.skipped_nodes += node_count;
    }

    fn pad_rect(&self, r: RectPx) -> Option<RectPx> {
        if !rect_is_finite(r) || r.width < 0.0 || r.height < 0.0 {
            return None;
        }
        let expanded = if self.config.dirty_rect_pad_px > 0.0 {
            rect_expand(r, self.config.dirty_rect_pad_px)
        } else {
            r
        };
        Some(expanded)
    }

    fn push_old_dirty(&mut self, r: RectPx) {
        if let Some(p) = self.pad_rect(r) {
            self.patch.old_dirty_rects.push(p);
            self.patch.dirty_rects.push(p);
        }
    }

    fn push_new_dirty(&mut self, r: RectPx) {
        if let Some(p) = self.pad_rect(r) {
            self.patch.new_dirty_rects.push(p);
            self.patch.dirty_rects.push(p);
        }
    }

    fn push_old_node_dirty(&mut self, node: &RetainedNode) {
        if node.unbounded {
            self.patch.full_invalidation = true;
            if let Some(pb) = self.old.page_bounds() {
                self.push_old_dirty(pb);
            }
        }
        if let Some(wb) = node.world_bounds {
            self.push_old_dirty(wb);
        }
    }

    fn push_new_node_dirty(&mut self, node: &RetainedNode) {
        if node.unbounded {
            self.patch.full_invalidation = true;
            if let Some(pb) = self.new.page_bounds() {
                self.push_new_dirty(pb);
            }
        }
        if let Some(wb) = node.world_bounds {
            self.push_new_dirty(wb);
        }
    }

    fn emit(&mut self, m: SceneMutation) {
        if self.config.emit_mutations {
            self.patch.mutations.push(m);
        }
    }

    fn finalize(self) {
        self.stats.emitted_mutations = self.patch.mutations.len();
        self.stats.old_dirty_count = self.patch.old_dirty_rects.len();
        self.stats.new_dirty_count = self.patch.new_dirty_rects.len();
        self.patch.visited_nodes = self.stats.visited_old_nodes + self.stats.visited_new_nodes;
        self.patch.skipped_subtrees = self.stats.skipped_subtrees;
        self.patch.skipped_nodes = self.stats.skipped_nodes;
    }

    fn diff_children(
        &mut self,
        old_parent_key: NodeKey,
        new_parent_key: NodeKey,
        ancestor_ctx_changed: bool,
    ) {
        let (Some(old_parent), Some(new_parent)) =
            (self.old.get(old_parent_key), self.new.get(new_parent_key))
        else {
            return;
        };

        let old_kids = &old_parent.children;
        let new_kids = &new_parent.children;

        if old_kids.is_empty() && new_kids.is_empty() {
            return;
        }

        // Fast-path 1: trim identical-hash common prefix.
        let mut prefix = 0usize;
        while prefix < old_kids.len() && prefix < new_kids.len() {
            let ok = old_kids[prefix];
            let nk = new_kids[prefix];
            let (Some(on), Some(nn)) = (self.old.get(ok), self.new.get(nk)) else {
                break;
            };
            if on.subtree_hash == nn.subtree_hash {
                self.record_skipped_subtree(on.subtree_node_count);
                if ancestor_ctx_changed {
                    self.push_old_node_dirty(on);
                    self.push_new_node_dirty(nn);
                }
                prefix += 1;
            } else {
                break;
            }
        }

        // Fast-path 2: trim identical-hash common suffix.
        let mut old_end = old_kids.len();
        let mut new_end = new_kids.len();
        while old_end > prefix && new_end > prefix {
            let ok = old_kids[old_end - 1];
            let nk = new_kids[new_end - 1];
            let (Some(on), Some(nn)) = (self.old.get(ok), self.new.get(nk)) else {
                break;
            };
            if on.subtree_hash == nn.subtree_hash {
                self.record_skipped_subtree(on.subtree_node_count);
                if ancestor_ctx_changed {
                    self.push_old_node_dirty(on);
                    self.push_new_node_dirty(nn);
                }
                old_end -= 1;
                new_end -= 1;
            } else {
                break;
            }
        }

        if prefix == old_end && prefix == new_end {
            return;
        }

        // Reconcile the changed middle slice `[prefix..old_end]` vs `[prefix..new_end]`.
        let mid_old = &old_kids[prefix..old_end];
        let mid_new = &new_kids[prefix..new_end];
        let matches = self.match_sibling_slice(mid_old, mid_new, prefix);

        let matched_old_indices: BTreeSet<usize> = matches.iter().map(|m| m.old_idx).collect();
        let matched_new_indices: BTreeSet<usize> = matches.iter().map(|m| m.new_idx).collect();

        // Step 1: Remove unmatched old children in the middle slice.
        for (rel_idx, &old_key) in mid_old.iter().enumerate() {
            let abs_old_idx = prefix + rel_idx;
            if !matched_old_indices.contains(&abs_old_idx) {
                if let Some(on) = self.old.get(old_key) {
                    self.stats.visited_old_nodes += 1;
                    self.push_old_node_dirty(on);
                }
                self.patch.removed_keys.push(old_key);
                self.emit(SceneMutation::RemoveSubtree { key: old_key });
            }
        }

        // Step 2: Check whether surviving matched children require a `ReorderChildren` mutation.
        // Build surviving list in current old order vs desired new order (including prefix/suffix).
        let mut surviving_in_old_order: Vec<NodeKey> =
            Vec::with_capacity(prefix + matches.len() + (old_kids.len() - old_end));
        surviving_in_old_order.extend_from_slice(&old_kids[..prefix]);
        let mut by_old = matches.clone();
        by_old.sort_by_key(|m| m.old_idx);
        for m in &by_old {
            surviving_in_old_order.push(m.old_key);
        }
        surviving_in_old_order.extend_from_slice(&old_kids[old_end..]);

        let mut surviving_in_new_order: Vec<NodeKey> =
            Vec::with_capacity(surviving_in_old_order.len());
        surviving_in_new_order.extend_from_slice(&old_kids[..prefix]);
        let mut by_new = matches.clone();
        by_new.sort_by_key(|m| m.new_idx);
        for m in &by_new {
            surviving_in_new_order.push(m.old_key);
        }
        surviving_in_new_order.extend_from_slice(&old_kids[old_end..]);

        let reordered = surviving_in_old_order != surviving_in_new_order;
        if reordered {
            // Any moved sibling whose relative z-order shifted may uncover/cover overlapping geometry.
            for (pos, &k) in surviving_in_new_order.iter().enumerate() {
                if surviving_in_old_order.get(pos) != Some(&k)
                    && let Some(on) = self.old.get(k)
                {
                    self.push_old_node_dirty(on);
                }
            }
            for m in &by_new {
                if let Some(nn) = self.new.get(m.new_key) {
                    self.push_new_node_dirty(nn);
                }
            }
            self.emit(SceneMutation::ReorderChildren {
                parent: old_parent_key,
                new_order: surviving_in_new_order,
            });
        }

        // Step 3: Recursively diff each matched pair in deterministic new-index order.
        for m in &by_new {
            match m.kind {
                MatchKind::ExactKey => self.stats.matched_by_key += 1,
                MatchKind::SemanticId => self.stats.matched_by_semantic_id += 1,
                MatchKind::SubtreeHash => self.stats.matched_by_hash += 1,
                MatchKind::Position => self.stats.matched_by_position += 1,
            }
            self.diff_matched_node(m.old_key, m.new_key, ancestor_ctx_changed);
        }

        // Step 4: Insert unmatched new children in ascending `new_idx` order so every index
        // lands at its exact final position in `parent.children`.
        for (rel_idx, &new_key) in mid_new.iter().enumerate() {
            let abs_new_idx = prefix + rel_idx;
            if !matched_new_indices.contains(&abs_new_idx) {
                if let Some(nn) = self.new.get(new_key) {
                    self.stats.visited_new_nodes += 1;
                    self.push_new_node_dirty(nn);
                }
                self.patch.inserted_keys.push(new_key);
                if self.config.emit_mutations
                    && let Some(layer_node) = self.new.extract_layer_node(new_key)
                {
                    self.emit(SceneMutation::InsertSubtree {
                        parent: old_parent_key,
                        index: abs_new_idx,
                        node: layer_node,
                    });
                }
            }
        }
    }

    fn match_sibling_slice(
        &self,
        mid_old: &[NodeKey],
        mid_new: &[NodeKey],
        prefix: usize,
    ) -> Vec<ChildMatch> {
        let mut used_old = vec![false; mid_old.len()];
        let mut used_new = vec![false; mid_new.len()];
        let mut matches: Vec<ChildMatch> = Vec::new();

        // Phase 1: Exact persistent `NodeKey` match (skipping accidental slot collisions
        // between nodes with differing semantic IDs across independently built graphs).
        let mut new_key_map: BTreeMap<NodeKey, usize> = BTreeMap::new();
        for (ni, &nk) in mid_new.iter().enumerate() {
            new_key_map.insert(nk, ni);
        }
        for (oi, &ok) in mid_old.iter().enumerate() {
            if let Some(&ni) = new_key_map.get(&ok)
                && !used_new[ni]
            {
                if self.config.enable_semantic_id_matching {
                    let old_sem = self.old.get(ok).and_then(RetainedNode::semantic_id);
                    let new_sem = self
                        .new
                        .get(mid_new[ni])
                        .and_then(RetainedNode::semantic_id);
                    if old_sem != new_sem {
                        continue;
                    }
                }
                used_old[oi] = true;
                used_new[ni] = true;
                matches.push(ChildMatch {
                    old_idx: prefix + oi,
                    new_idx: prefix + ni,
                    old_key: ok,
                    new_key: mid_new[ni],
                    kind: MatchKind::ExactKey,
                });
            }
        }

        // Phase 2: Semantic ID (`GroupMetadata::id`) match.
        if self.config.enable_semantic_id_matching {
            let mut new_id_map: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
            for (ni, &nk) in mid_new.iter().enumerate() {
                if !used_new[ni]
                    && let Some(id) = self.new.get(nk).and_then(RetainedNode::semantic_id)
                {
                    new_id_map.entry(id).or_default().push(ni);
                }
            }
            for (oi, &ok) in mid_old.iter().enumerate() {
                if used_old[oi] {
                    continue;
                }
                if let Some(id) = self.old.get(ok).and_then(RetainedNode::semantic_id)
                    && let Some(cands) = new_id_map.get_mut(id)
                    && let Some(pos) = cands.iter().position(|&ni| !used_new[ni])
                {
                    let ni = cands.remove(pos);
                    used_old[oi] = true;
                    used_new[ni] = true;
                    matches.push(ChildMatch {
                        old_idx: prefix + oi,
                        new_idx: prefix + ni,
                        old_key: ok,
                        new_key: mid_new[ni],
                        kind: MatchKind::SemanticId,
                    });
                }
            }
        }

        // Phase 3: Exact `subtree_hash` match for reordered untouched subtrees.
        if self.config.enable_hash_move_matching {
            let mut new_hash_map: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
            for (ni, &nk) in mid_new.iter().enumerate() {
                if !used_new[ni]
                    && let Some(nn) = self.new.get(nk)
                {
                    new_hash_map.entry(nn.subtree_hash).or_default().push(ni);
                }
            }
            for (oi, &ok) in mid_old.iter().enumerate() {
                if used_old[oi] {
                    continue;
                }
                if let Some(on) = self.old.get(ok)
                    && let Some(cands) = new_hash_map.get_mut(&on.subtree_hash)
                    && let Some(pos) = cands.iter().position(|&ni| !used_new[ni])
                {
                    let ni = cands.remove(pos);
                    used_old[oi] = true;
                    used_new[ni] = true;
                    matches.push(ChildMatch {
                        old_idx: prefix + oi,
                        new_idx: prefix + ni,
                        old_key: ok,
                        new_key: mid_new[ni],
                        kind: MatchKind::SubtreeHash,
                    });
                }
            }
        }

        // Phase 4: LCS alignment by `(kind.tag(), local_hash)` on remaining unmatched elements,
        // followed by compatible-kind positional pairing.
        let rem_old: Vec<usize> = (0..mid_old.len()).filter(|&i| !used_old[i]).collect();
        let rem_new: Vec<usize> = (0..mid_new.len()).filter(|&i| !used_new[i]).collect();

        if !rem_old.is_empty() && !rem_new.is_empty() {
            if rem_old.len() <= self.config.max_lcs_window
                && rem_new.len() <= self.config.max_lcs_window
            {
                let old_sigs: Vec<(u8, u64)> = rem_old
                    .iter()
                    .map(|&oi| {
                        self.old
                            .get(mid_old[oi])
                            .map_or((255, 0), |n| (n.kind.tag(), n.local_hash))
                    })
                    .collect();
                let new_sigs: Vec<(u8, u64)> = rem_new
                    .iter()
                    .map(|&ni| {
                        self.new
                            .get(mid_new[ni])
                            .map_or((254, 0), |n| (n.kind.tag(), n.local_hash))
                    })
                    .collect();

                for (ri, rj) in compute_lcs_pairs(&old_sigs, &new_sigs) {
                    let oi = rem_old[ri];
                    let ni = rem_new[rj];
                    used_old[oi] = true;
                    used_new[ni] = true;
                    matches.push(ChildMatch {
                        old_idx: prefix + oi,
                        new_idx: prefix + ni,
                        old_key: mid_old[oi],
                        new_key: mid_new[ni],
                        kind: MatchKind::Position,
                    });
                }
            }

            // Positional pairing for remaining unkeyed same-tag nodes (e.g., edited leaf or anonymous group).
            // Nodes carrying explicit semantic IDs that did not match in Phase 2 represent distinct
            // keyed entities and must be removed/inserted rather than mutating across different IDs.
            let rem_old2: Vec<usize> = (0..mid_old.len()).filter(|&i| !used_old[i]).collect();
            let rem_new2: Vec<usize> = (0..mid_new.len()).filter(|&i| !used_new[i]).collect();
            let mut ni_cursor = 0usize;
            for oi in rem_old2 {
                let ok = mid_old[oi];
                let old_node = self.old.get(ok);
                if self.config.enable_semantic_id_matching
                    && old_node.and_then(RetainedNode::semantic_id).is_some()
                {
                    continue;
                }
                let old_tag = old_node.map_or(255, |n| n.kind.tag());
                while ni_cursor < rem_new2.len() {
                    let ni = rem_new2[ni_cursor];
                    let nk = mid_new[ni];
                    let new_node = self.new.get(nk);
                    if self.config.enable_semantic_id_matching
                        && new_node.and_then(RetainedNode::semantic_id).is_some()
                    {
                        ni_cursor += 1;
                        continue;
                    }
                    let new_tag = new_node.map_or(254, |n| n.kind.tag());
                    if old_tag == new_tag {
                        used_old[oi] = true;
                        used_new[ni] = true;
                        matches.push(ChildMatch {
                            old_idx: prefix + oi,
                            new_idx: prefix + ni,
                            old_key: ok,
                            new_key: nk,
                            kind: MatchKind::Position,
                        });
                        ni_cursor += 1;
                        break;
                    }
                    ni_cursor += 1;
                }
            }
        }

        matches
    }

    fn diff_matched_node(
        &mut self,
        old_key: NodeKey,
        new_key: NodeKey,
        ancestor_ctx_changed: bool,
    ) {
        let (Some(old_node), Some(new_node)) = (self.old.get(old_key), self.new.get(new_key))
        else {
            return;
        };

        // O(1) Merkle subtree skip!
        if old_node.subtree_hash == new_node.subtree_hash {
            self.record_skipped_subtree(old_node.subtree_node_count);
            if ancestor_ctx_changed {
                self.push_old_node_dirty(old_node);
                self.push_new_node_dirty(new_node);
            }
            return;
        }

        self.stats.visited_old_nodes += 1;
        self.stats.visited_new_nodes += 1;

        // Incompatible node kinds -> full subtree replacement.
        if old_node.kind.tag() != new_node.kind.tag() {
            self.patch.changed_keys.push(old_key);
            self.push_old_node_dirty(old_node);
            self.push_new_node_dirty(new_node);
            if self.config.emit_mutations
                && let Some(replacement) = self.new.extract_layer_node(new_key)
            {
                self.emit(SceneMutation::ReplaceSubtree {
                    target: old_key,
                    replacement,
                });
            }
            return;
        }

        let mut child_ctx_changed = ancestor_ctx_changed;
        let mut header_changed = false;

        match (&old_node.kind, &new_node.kind) {
            (
                RetainedNodeKind::Group {
                    transform: ot,
                    clip: oc,
                    opacity: oo,
                    blend_mode: ob,
                    isolation: oi,
                    metadata: om,
                },
                RetainedNodeKind::Group {
                    transform: nt,
                    clip: nc,
                    opacity: no,
                    blend_mode: nb,
                    isolation: ni,
                    metadata: nm,
                },
            ) => {
                if *ot != *nt {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateTransform {
                        key: old_key,
                        transform: *nt,
                    });
                }
                if oc != nc {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateClip {
                        key: old_key,
                        clip: nc.clone(),
                    });
                }
                if canonical_f32_bits(*oo) != canonical_f32_bits(*no) || ob != nb || oi != ni {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateOpacity {
                        key: old_key,
                        opacity: *no,
                        blend_mode: *nb,
                        isolation: *ni,
                    });
                }
                if om != nm {
                    header_changed = true;
                    let z_or_vis_changed = om.as_ref().map(|m| (m.z_order, m.editor_only))
                        != nm.as_ref().map(|m| (m.z_order, m.editor_only));
                    if z_or_vis_changed {
                        child_ctx_changed = true;
                    }
                    self.emit(SceneMutation::UpdateMetadata {
                        key: old_key,
                        metadata: nm.clone(),
                    });
                }
            }
            (
                RetainedNodeKind::IsolationGroup {
                    opacity: oo,
                    blend_mode: ob,
                    metadata: om,
                },
                RetainedNodeKind::IsolationGroup {
                    opacity: no,
                    blend_mode: nb,
                    metadata: nm,
                },
            ) => {
                if canonical_f32_bits(*oo) != canonical_f32_bits(*no) || ob != nb {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateOpacity {
                        key: old_key,
                        opacity: *no,
                        blend_mode: *nb,
                        isolation: true,
                    });
                }
                if om != nm {
                    header_changed = true;
                    let z_or_vis_changed = om.as_ref().map(|m| (m.z_order, m.editor_only))
                        != nm.as_ref().map(|m| (m.z_order, m.editor_only));
                    if z_or_vis_changed {
                        child_ctx_changed = true;
                    }
                    self.emit(SceneMutation::UpdateMetadata {
                        key: old_key,
                        metadata: nm.clone(),
                    });
                }
            }
            (
                RetainedNodeKind::Transform { matrix: om },
                RetainedNodeKind::Transform { matrix: nm },
            ) => {
                if om != nm {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateTransform {
                        key: old_key,
                        transform: Some(*nm),
                    });
                }
            }
            (RetainedNodeKind::Clip { shape: os }, RetainedNodeKind::Clip { shape: ns }) => {
                if os != ns {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateClip {
                        key: old_key,
                        clip: Some(ns.clone()),
                    });
                }
            }
            (
                RetainedNodeKind::Opacity {
                    opacity: oo,
                    blend_mode: ob,
                },
                RetainedNodeKind::Opacity {
                    opacity: no,
                    blend_mode: nb,
                },
            ) => {
                if canonical_f32_bits(*oo) != canonical_f32_bits(*no) || ob != nb {
                    header_changed = true;
                    child_ctx_changed = true;
                    self.emit(SceneMutation::UpdateOpacity {
                        key: old_key,
                        opacity: *no,
                        blend_mode: *nb,
                        isolation: false,
                    });
                }
            }
            (RetainedNodeKind::Leaf { .. }, RetainedNodeKind::Leaf { commands: new_cmds }) => {
                if old_node.local_hash != new_node.local_hash || ancestor_ctx_changed {
                    self.patch.changed_keys.push(old_key);
                    self.push_old_node_dirty(old_node);
                    self.push_new_node_dirty(new_node);
                    if old_node.local_hash != new_node.local_hash {
                        self.emit(SceneMutation::UpdateLeafCommands {
                            key: old_key,
                            commands: new_cmds.clone(),
                        });
                    }
                }
                return;
            }
            _ => {}
        }

        if header_changed {
            self.patch.changed_keys.push(old_key);
        }

        self.diff_children(old_key, new_key, child_ctx_changed);
    }
}

/// Standard bottom-up dynamic programming LCS returning matched `(old_index, new_index)` pairs
/// in strictly increasing order.
fn compute_lcs_pairs<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let m = a.len();
    let n = b.len();
    if m == 0 || n == 0 {
        return Vec::new();
    }

    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if a[i] == b[j] {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }

    let mut pairs = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    while i < m && j < n {
        if a[i] == b[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

// ============================================================================
// Incremental Live Dirty Tracker & Stateful Retained Session
// ============================================================================

/// Lightweight accumulator tracking exact old/new dirty bounding rectangles and mutated keys
/// across a batch of incremental [`SceneMutation`]s before committing a frame.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncrementalDirtyTracker {
    pub mutations: Vec<SceneMutation>,
    pub old_dirty_rects: Vec<RectPx>,
    pub new_dirty_rects: Vec<RectPx>,
    pub changed_keys: BTreeSet<NodeKey>,
    pub inserted_keys: BTreeSet<NodeKey>,
    pub removed_keys: BTreeSet<NodeKey>,
    pub full_invalidation: bool,
    pub ancestor_rehash_steps: usize,
}

impl IncrementalDirtyTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.mutations.is_empty()
            && self.old_dirty_rects.is_empty()
            && self.new_dirty_rects.is_empty()
            && !self.full_invalidation
    }

    pub fn clear(&mut self) {
        self.mutations.clear();
        self.old_dirty_rects.clear();
        self.new_dirty_rects.clear();
        self.changed_keys.clear();
        self.inserted_keys.clear();
        self.removed_keys.clear();
        self.full_invalidation = false;
        self.ancestor_rehash_steps = 0;
    }

    /// Combine all recorded old and new dirty rects into one list.
    pub fn combined_dirty_rects(&self) -> Vec<RectPx> {
        let mut out = Vec::with_capacity(self.old_dirty_rects.len() + self.new_dirty_rects.len());
        out.extend_from_slice(&self.old_dirty_rects);
        out.extend_from_slice(&self.new_dirty_rects);
        out
    }

    /// Compute the enclosing bounding box of all pending dirty rects, if any.
    pub fn bounding_dirty_rect(&self) -> Option<RectPx> {
        let mut acc: Option<RectPx> = None;
        for &r in self
            .old_dirty_rects
            .iter()
            .chain(self.new_dirty_rects.iter())
        {
            if rect_area(r) > 0.0 {
                acc = Some(match acc {
                    Some(cur) => rect_union(cur, r),
                    None => r,
                });
            }
        }
        acc
    }
}

/// Stateful frame-`N` -> frame-`N+1` retained scene-graph editing session.
///
/// Maintains a live [`RetainedSceneGraph`], applies incremental [`SceneMutation`]s while
/// recomputing only `O(depth)` dirty ancestor Merkle hashes, and emits frame-commit
/// [`SceneDiffPatch`]es ready for damage coalescing or binary replay recording.
#[derive(Debug, Clone)]
pub struct RetainedSceneSession {
    graph: RetainedSceneGraph,
    checkpoint_revision: u64,
    checkpoint_root_hash: u64,
    tracker: IncrementalDirtyTracker,
    diff_config: MerkleDiffConfig,
}

impl RetainedSceneSession {
    pub fn new(graph: RetainedSceneGraph) -> Self {
        let checkpoint_revision = graph.revision;
        let checkpoint_root_hash = graph.root_hash;
        Self {
            graph,
            checkpoint_revision,
            checkpoint_root_hash,
            tracker: IncrementalDirtyTracker::new(),
            diff_config: MerkleDiffConfig::default(),
        }
    }

    pub fn from_scene_tree(tree: &SceneLayerTree) -> Self {
        Self::new(RetainedSceneGraph::from_scene_tree(tree))
    }

    pub fn with_diff_config(mut self, config: MerkleDiffConfig) -> Self {
        self.diff_config = config;
        self
    }

    #[inline]
    pub fn graph(&self) -> &RetainedSceneGraph {
        &self.graph
    }

    #[inline]
    pub fn tracker(&self) -> &IncrementalDirtyTracker {
        &self.tracker
    }

    /// Apply a live incremental mutation to the retained graph, updating only `O(depth)` ancestors
    /// and recording exact old + new dirty rects into the pending frame tracker.
    pub fn mutate(&mut self, mutation: SceneMutation) -> SceneProResult<NodeKey> {
        let (key, old_bounds, new_bounds) = self.graph.apply_mutation(&mutation)?;

        if let Some(ob) = old_bounds {
            self.tracker.old_dirty_rects.push(ob);
        }
        if let Some(nb) = new_bounds {
            self.tracker.new_dirty_rects.push(nb);
        }

        match &mutation {
            SceneMutation::InsertChild { .. } | SceneMutation::InsertSubtree { .. } => {
                self.tracker.inserted_keys.insert(key);
            }
            SceneMutation::RemoveSubtree { .. } => {
                self.tracker.removed_keys.insert(key);
            }
            SceneMutation::UpdatePageGeometry { .. } => {
                self.tracker.full_invalidation = true;
                self.tracker.changed_keys.insert(key);
            }
            _ => {
                self.tracker.changed_keys.insert(key);
            }
        }

        if let Some(depth) = self.graph.depth_of(key) {
            self.tracker.ancestor_rehash_steps += depth + 1;
        }
        self.tracker.mutations.push(mutation);
        Ok(key)
    }

    /// Apply a batch of mutations atomically (stopping on first error).
    pub fn mutate_batch(&mut self, mutations: Vec<SceneMutation>) -> SceneProResult<Vec<NodeKey>> {
        let mut keys = Vec::with_capacity(mutations.len());
        for m in mutations {
            keys.push(self.mutate(m)?);
        }
        Ok(keys)
    }

    /// Synchronize the retained session against an externally rebuilt [`SceneLayerTree`] using
    /// the O(changed) Merkle differ, returning the emitted patch and telemetry.
    pub fn sync_from_scene_tree(
        &mut self,
        next_tree: &SceneLayerTree,
    ) -> (SceneDiffPatch, MerkleDiffStats) {
        let next_graph = RetainedSceneGraph::from_scene_tree(next_tree);
        let (patch, stats) = diff_retained_graphs(&self.graph, &next_graph, &self.diff_config);
        self.graph = next_graph;
        self.checkpoint_revision = self.graph.revision;
        self.checkpoint_root_hash = self.graph.root_hash;
        self.tracker.clear();
        (patch, stats)
    }

    /// Commit all incremental mutations accumulated since the last checkpoint into a
    /// [`SceneDiffPatch`] and advance the frame checkpoint.
    pub fn commit_frame(&mut self) -> SceneDiffPatch {
        let dirty_rects = self.tracker.combined_dirty_rects();
        let patch = SceneDiffPatch {
            from_revision: self.checkpoint_revision,
            to_revision: self.graph.revision,
            old_root_hash: self.checkpoint_root_hash,
            new_root_hash: self.graph.root_hash,
            mutations: std::mem::take(&mut self.tracker.mutations),
            dirty_rects,
            old_dirty_rects: std::mem::take(&mut self.tracker.old_dirty_rects),
            new_dirty_rects: std::mem::take(&mut self.tracker.new_dirty_rects),
            full_invalidation: self.tracker.full_invalidation,
            changed_keys: self.tracker.changed_keys.iter().copied().collect(),
            inserted_keys: self.tracker.inserted_keys.iter().copied().collect(),
            removed_keys: self.tracker.removed_keys.iter().copied().collect(),
            visited_nodes: self.tracker.ancestor_rehash_steps,
            skipped_subtrees: 0,
            skipped_nodes: 0,
        };
        self.checkpoint_revision = self.graph.revision;
        self.checkpoint_root_hash = self.graph.root_hash;
        self.tracker.clear();
        patch
    }
}

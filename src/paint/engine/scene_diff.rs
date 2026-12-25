//! Structural retained [`SceneLayerTree`] diff engine with subtree Merkle FNV-1a hashing,
//! minimal structural [`ScenePatchOp`] generation, sound patch application, and exact
//! affected [`TileMask`] propagation.

use crate::paint::HatchStyle;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, LinkTarget, PaintBrush,
    PaintColor, PaintCommand, PathVerb, RubyAlign, RubyPosition, SpreadMode, StrikeoutStyle,
    StrokeStyle, SymMarkKind, TextDecorations, TextOutlineStyle, TextShadowKind, UnderlinePosition,
    UnderlineStyle, VectorPath,
};
use crate::paint::optimize::{command_tile_bounds, rect_intersection, rect_is_finite};
use crate::paint::rect_px;
use crate::paint::tiles::{TILE_SIZE_PX, TileMask};
use crate::paint::tree::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintPlane, SceneLayerTree, SemanticRole,
    Transform2D,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// Stable path addressing a [`LayerNode`] inside a [`SceneLayerTree`].
///
/// An empty `indices` vector addresses the root node list of `plane`.
/// For single-child wrappers (`Transform`, `Clip`, `Opacity`), child index `0` addresses the wrapped child.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodePath {
    pub plane: PaintPlane,
    pub indices: Vec<usize>,
}

impl NodePath {
    pub fn plane_root(plane: PaintPlane) -> Self {
        Self {
            plane,
            indices: Vec::new(),
        }
    }

    pub fn new(plane: PaintPlane, indices: Vec<usize>) -> Self {
        Self { plane, indices }
    }

    pub fn child(&self, index: usize) -> Self {
        let mut indices = Vec::with_capacity(self.indices.len() + 1);
        indices.extend_from_slice(&self.indices);
        indices.push(index);
        Self {
            plane: self.plane,
            indices,
        }
    }
}

/// Minimal structural patch operation transforming an old [`SceneLayerTree`] into a new one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum ScenePatchOp {
    /// Insert `node` at `index` inside the container addressed by `parent_path`.
    InsertNode {
        parent_path: NodePath,
        index: usize,
        node: LayerNode,
    },
    /// Remove the node addressed by `path`.
    RemoveNode { path: NodePath },
    /// Update the affine transform on a `Group` or `Transform` node.
    UpdateTransform {
        path: NodePath,
        transform: Option<Transform2D>,
    },
    /// Update opacity, blend mode, and isolation on a `Group`, `IsolationGroup`, or `Opacity` node.
    UpdateOpacity {
        path: NodePath,
        opacity: f32,
        blend_mode: BlendMode,
        isolated: bool,
    },
    /// Update the clip shape on a `Group` or `Clip` node.
    UpdateClip {
        path: NodePath,
        clip: Option<ClipShape>,
    },
    /// Replace the command list of a `Leaf` node in place.
    UpdateLeafPayload {
        path: NodePath,
        commands: Vec<PaintCommand>,
    },
    /// Reorder children of `parent_path` such that `new_children[i] = old_children[permutation[i]]`.
    ReorderChildren {
        parent_path: NodePath,
        permutation: Vec<usize>,
    },
}

/// Bottom-up Merkle hash and top-down conservative world-space bounds for a [`LayerNode`].
#[derive(Debug, Clone, PartialEq)]
pub struct MerkleNode {
    pub subtree_hash: u64,
    pub header_hash: u64,
    pub identity_key: Option<String>,
    pub world_bounds: Option<RectPx>,
    pub unbounded: bool,
    pub children: Vec<MerkleNode>,
}

/// Result of diffing two [`SceneLayerTree`] snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneDiff {
    pub ops: Vec<ScenePatchOp>,
    pub affected_tiles: TileMask,
    pub dirty_rects_device: Vec<RectPx>,
    pub dirty_rects_css: Vec<RectPx>,
    pub full_invalidation: bool,
    pub skipped_subtrees: usize,
    pub old_root_hash: u64,
    pub new_root_hash: u64,
}

impl SceneDiff {
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty() && self.affected_tiles.is_empty() && !self.full_invalidation
    }
}

/// Error returned when applying a [`ScenePatchOp`] sequence fails due to mismatched structure.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SceneDiffError {
    #[error("invalid node path on plane {plane:?}: {indices:?}")]
    InvalidPath {
        plane: PaintPlane,
        indices: Vec<usize>,
    },
    #[error("node type mismatch for patch op: {0}")]
    NodeKindMismatch(&'static str),
    #[error("child index {index} out of bounds (len {len})")]
    IndexOutOfBounds { index: usize, len: usize },
    #[error("invalid child permutation of length {perm_len} for {child_len} children")]
    InvalidPermutation { perm_len: usize, child_len: usize },
}

/// Compute a deterministic Merkle FNV-1a hash of the entire [`SceneLayerTree`].
pub fn hash_scene_tree(tree: &SceneLayerTree) -> u64 {
    let mut h = FnvHasher::new();
    h.write_u32(tree.schema_version);
    h.write_f64(tree.width_px);
    h.write_f64(tree.height_px);
    h.write_u8(tree.profile as u8);
    for plane in PaintPlane::ALL {
        h.write_u8(plane as u8);
        if let Some(layer) = tree.plane(plane) {
            h.write_usize(layer.nodes.len());
            let page_clip = page_bounds_rect(tree);
            for node in &layer.nodes {
                let m = build_merkle_node(node, Transform2D::identity(), page_clip);
                h.write_u64(m.subtree_hash);
            }
        } else {
            h.write_usize(0);
        }
    }
    h.finish()
}

/// Compute a Merkle node tree (hashes + world bounds) for a single [`LayerNode`].
pub fn build_merkle_node(
    node: &LayerNode,
    parent_ctm: Transform2D,
    parent_clip: Option<RectPx>,
) -> MerkleNode {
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
            let mut hh = FnvHasher::new();
            hh.write_u8(0);
            hash_opt_transform(&mut hh, transform.as_ref());
            hash_opt_clip(&mut hh, clip.as_ref());
            hh.write_f32(*opacity);
            hh.write_u8(*blend_mode as u8);
            hh.write_bool(*isolation);
            hash_opt_metadata(&mut hh, metadata.as_ref());
            let header_hash = hh.finish();

            let ctm = match transform {
                Some(m) => parent_ctm.compose(m),
                None => parent_ctm,
            };
            let next_clip = intersect_clip_shape(parent_clip, clip.as_ref(), &ctm);

            let mut sub_h = FnvHasher::new();
            sub_h.write_u64(header_hash);
            sub_h.write_usize(children.len());

            let mut merkle_children = Vec::with_capacity(children.len());
            let mut acc_bounds: Option<RectPx> = None;
            let mut unbounded = false;
            for child in children {
                let cm = build_merkle_node(child, ctm, next_clip);
                sub_h.write_u64(cm.subtree_hash);
                unbounded |= cm.unbounded;
                acc_bounds = union_opt_rect(acc_bounds, cm.world_bounds);
                merkle_children.push(cm);
            }

            let clipped_bounds = match (acc_bounds, next_clip) {
                (Some(b), Some(c)) => rect_intersection(b, c),
                (Some(b), None) => Some(b),
                (None, _) => None,
            };

            MerkleNode {
                subtree_hash: sub_h.finish(),
                header_hash,
                identity_key: metadata.as_ref().and_then(|m| m.id.clone()),
                world_bounds: clipped_bounds,
                unbounded,
                children: merkle_children,
            }
        }
        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            let mut hh = FnvHasher::new();
            hh.write_u8(1);
            hh.write_f32(*opacity);
            hh.write_u8(*blend_mode as u8);
            hash_opt_metadata(&mut hh, metadata.as_ref());
            let header_hash = hh.finish();

            let mut sub_h = FnvHasher::new();
            sub_h.write_u64(header_hash);
            sub_h.write_usize(children.len());

            let mut merkle_children = Vec::with_capacity(children.len());
            let mut acc_bounds: Option<RectPx> = None;
            let mut unbounded = false;
            for child in children {
                let cm = build_merkle_node(child, parent_ctm, parent_clip);
                sub_h.write_u64(cm.subtree_hash);
                unbounded |= cm.unbounded;
                acc_bounds = union_opt_rect(acc_bounds, cm.world_bounds);
                merkle_children.push(cm);
            }

            MerkleNode {
                subtree_hash: sub_h.finish(),
                header_hash,
                identity_key: metadata.as_ref().and_then(|m| m.id.clone()),
                world_bounds: acc_bounds,
                unbounded,
                children: merkle_children,
            }
        }
        LayerNode::Transform { matrix, child } => {
            let mut hh = FnvHasher::new();
            hh.write_u8(2);
            hash_transform(&mut hh, matrix);
            let header_hash = hh.finish();

            let ctm = parent_ctm.compose(matrix);
            let cm = build_merkle_node(child, ctm, parent_clip);

            let mut sub_h = FnvHasher::new();
            sub_h.write_u64(header_hash);
            sub_h.write_u64(cm.subtree_hash);

            MerkleNode {
                subtree_hash: sub_h.finish(),
                header_hash,
                identity_key: None,
                world_bounds: cm.world_bounds,
                unbounded: cm.unbounded,
                children: vec![cm],
            }
        }
        LayerNode::Clip { shape, child } => {
            let mut hh = FnvHasher::new();
            hh.write_u8(3);
            hash_clip_shape(&mut hh, shape);
            let header_hash = hh.finish();

            let next_clip = intersect_clip_shape(parent_clip, Some(shape), &parent_ctm);
            let cm = build_merkle_node(child, parent_ctm, next_clip);

            let mut sub_h = FnvHasher::new();
            sub_h.write_u64(header_hash);
            sub_h.write_u64(cm.subtree_hash);

            let clipped_bounds = match (cm.world_bounds, next_clip) {
                (Some(b), Some(c)) => rect_intersection(b, c),
                (Some(b), None) => Some(b),
                (None, _) => None,
            };

            MerkleNode {
                subtree_hash: sub_h.finish(),
                header_hash,
                identity_key: None,
                world_bounds: clipped_bounds,
                unbounded: cm.unbounded,
                children: vec![cm],
            }
        }
        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            let mut hh = FnvHasher::new();
            hh.write_u8(4);
            hh.write_f32(*opacity);
            hh.write_u8(*blend_mode as u8);
            let header_hash = hh.finish();

            let cm = build_merkle_node(child, parent_ctm, parent_clip);

            let mut sub_h = FnvHasher::new();
            sub_h.write_u64(header_hash);
            sub_h.write_u64(cm.subtree_hash);

            MerkleNode {
                subtree_hash: sub_h.finish(),
                header_hash,
                identity_key: None,
                world_bounds: cm.world_bounds,
                unbounded: cm.unbounded,
                children: vec![cm],
            }
        }
        LayerNode::Leaf { commands } => {
            let mut hh = FnvHasher::new();
            hh.write_u8(5);
            hh.write_usize(commands.len());

            let mut ctm = parent_ctm;
            let mut ctm_stack: Vec<Transform2D> = Vec::new();
            let mut clip_stack: Vec<Option<RectPx>> = Vec::new();
            let mut active_clip = parent_clip;
            let mut acc_bounds: Option<RectPx> = None;
            let mut unbounded = false;

            for cmd in commands {
                hash_paint_command(&mut hh, cmd);
                match cmd {
                    PaintCommand::Save => ctm_stack.push(ctm),
                    PaintCommand::Restore => {
                        if let Some(prev) = ctm_stack.pop() {
                            ctm = prev;
                        }
                    }
                    PaintCommand::ConcatTransform(m) => {
                        ctm = ctm.compose(m);
                    }
                    PaintCommand::PushClip { shape } => {
                        clip_stack.push(active_clip);
                        active_clip = intersect_clip_shape(active_clip, Some(shape), &ctm);
                    }
                    PaintCommand::PopClip => {
                        if let Some(prev) = clip_stack.pop() {
                            active_clip = prev;
                        }
                    }
                    PaintCommand::PushOpacity { .. } | PaintCommand::PopOpacity => {}
                    _ => match command_tile_bounds(cmd, &ctm) {
                        Some(b) => {
                            let clipped = match active_clip {
                                Some(c) => rect_intersection(b, c),
                                None => Some(b),
                            };
                            acc_bounds = union_opt_rect(acc_bounds, clipped);
                        }
                        None => {
                            if !is_zero_area_cmd(cmd) {
                                unbounded = true;
                                acc_bounds = union_opt_rect(acc_bounds, active_clip);
                            }
                        }
                    },
                }
            }

            let h = hh.finish();
            MerkleNode {
                subtree_hash: h,
                header_hash: h,
                identity_key: None,
                world_bounds: acc_bounds,
                unbounded,
                children: Vec::new(),
            }
        }
    }
}

/// Compute minimal structural patches and exact affected [`TileMask`] between `old` and `new`
/// at `dpi` (CSS pixels are 96 DPI, so `scale = dpi / 96.0`).
pub fn diff_scene_trees(old: &SceneLayerTree, new: &SceneLayerTree, dpi: f64) -> SceneDiff {
    let effective_dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        96.0
    };
    let scale = (effective_dpi / 96.0).max(1e-3);
    diff_scene_trees_with_scale(old, new, scale)
}

/// Same as [`diff_scene_trees`], accepting an explicit `scale = zoom * dpr` factor.
pub fn diff_scene_trees_with_scale(
    old: &SceneLayerTree,
    new: &SceneLayerTree,
    scale: f64,
) -> SceneDiff {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let page_w = if new.width_px.is_finite() && new.width_px > 0.0 {
        new.width_px
    } else {
        0.0
    };
    let page_h = if new.height_px.is_finite() && new.height_px > 0.0 {
        new.height_px
    } else {
        0.0
    };
    let cols = ((page_w * scale) / f64::from(TILE_SIZE_PX)).ceil().max(1.0) as u32;
    let rows = ((page_h * scale) / f64::from(TILE_SIZE_PX)).ceil().max(1.0) as u32;

    let old_page_clip = page_bounds_rect(old);
    let new_page_clip = page_bounds_rect(new);

    let mut old_plane_merkles: [Vec<MerkleNode>; 4] = Default::default();
    let mut new_plane_merkles: [Vec<MerkleNode>; 4] = Default::default();
    let mut old_root = FnvHasher::new();
    let mut new_root = FnvHasher::new();

    old_root.write_u32(old.schema_version);
    old_root.write_f64(old.width_px);
    old_root.write_f64(old.height_px);
    old_root.write_u8(old.profile as u8);

    new_root.write_u32(new.schema_version);
    new_root.write_f64(new.width_px);
    new_root.write_f64(new.height_px);
    new_root.write_u8(new.profile as u8);

    for plane in PaintPlane::ALL {
        let p_idx = plane.index();
        old_root.write_u8(plane as u8);
        if let Some(layer) = old.plane(plane) {
            old_root.write_usize(layer.nodes.len());
            for node in &layer.nodes {
                let m = build_merkle_node(node, Transform2D::identity(), old_page_clip);
                old_root.write_u64(m.subtree_hash);
                old_plane_merkles[p_idx].push(m);
            }
        } else {
            old_root.write_usize(0);
        }

        new_root.write_u8(plane as u8);
        if let Some(layer) = new.plane(plane) {
            new_root.write_usize(layer.nodes.len());
            for node in &layer.nodes {
                let m = build_merkle_node(node, Transform2D::identity(), new_page_clip);
                new_root.write_u64(m.subtree_hash);
                new_plane_merkles[p_idx].push(m);
            }
        } else {
            new_root.write_usize(0);
        }
    }

    let old_root_hash = old_root.finish();
    let new_root_hash = new_root.finish();

    let geometry_changed = (old.width_px - new.width_px).abs() > 1e-9
        || (old.height_px - new.height_px).abs() > 1e-9
        || old.profile != new.profile;

    let mut ctx = DiffContext {
        ops: Vec::new(),
        mask: TileMask::new(cols, rows),
        scale,
        skipped_subtrees: 0,
    };

    if geometry_changed {
        ctx.mask.mark_all();
    }

    for plane in PaintPlane::ALL {
        let p_idx = plane.index();
        let old_nodes: &[LayerNode] = old.plane(plane).map_or(&[], |l| l.nodes.as_slice());
        let new_nodes: &[LayerNode] = new.plane(plane).map_or(&[], |l| l.nodes.as_slice());
        ctx.diff_child_list(
            &NodePath::plane_root(plane),
            old_nodes,
            &old_plane_merkles[p_idx],
            new_nodes,
            &new_plane_merkles[p_idx],
            false,
        );
    }

    let max_w_dev = (page_w * scale).ceil();
    let max_h_dev = (page_h * scale).ceil();
    let dirty_rects_device = ctx.mask.coalesce_dirty_rects_device(max_w_dev, max_h_dev);
    let inv_scale = 1.0 / scale;
    let dirty_rects_css = dirty_rects_device
        .iter()
        .map(|r| {
            rect_px(
                r.x * inv_scale,
                r.y * inv_scale,
                (r.width * inv_scale).min(page_w),
                (r.height * inv_scale).min(page_h),
            )
        })
        .collect();

    SceneDiff {
        ops: ctx.ops,
        affected_tiles: ctx.mask,
        dirty_rects_device,
        dirty_rects_css,
        full_invalidation: geometry_changed,
        skipped_subtrees: ctx.skipped_subtrees,
        old_root_hash,
        new_root_hash,
    }
}

/// Apply a [`SceneDiff`] patch sequence to `tree` in place.
///
/// Guarantees that applying `diff_scene_trees(&old, &new, dpi)` to `old.clone()` yields
/// a tree structurally equal to `new` across all four planes.
pub fn apply_scene_patch(
    tree: &mut SceneLayerTree,
    ops: &[ScenePatchOp],
) -> Result<(), SceneDiffError> {
    for op in ops {
        match op {
            ScenePatchOp::InsertNode {
                parent_path,
                index,
                node,
            } => {
                let list = resolve_children_mut(tree, parent_path)?;
                if *index > list.len() {
                    return Err(SceneDiffError::IndexOutOfBounds {
                        index: *index,
                        len: list.len(),
                    });
                }
                list.insert(*index, node.clone());
            }
            ScenePatchOp::RemoveNode { path } => {
                let (&last, parent_indices) =
                    path.indices
                        .split_last()
                        .ok_or_else(|| SceneDiffError::InvalidPath {
                            plane: path.plane,
                            indices: path.indices.clone(),
                        })?;
                let parent_path = NodePath::new(path.plane, parent_indices.to_vec());
                let list = resolve_children_mut(tree, &parent_path)?;
                if last >= list.len() {
                    return Err(SceneDiffError::IndexOutOfBounds {
                        index: last,
                        len: list.len(),
                    });
                }
                list.remove(last);
            }
            ScenePatchOp::UpdateTransform { path, transform } => {
                let node = resolve_node_mut(tree, path)?;
                match node {
                    LayerNode::Group { transform: t, .. } => *t = *transform,
                    LayerNode::Transform { matrix, .. } => {
                        *matrix = transform.ok_or(SceneDiffError::NodeKindMismatch(
                            "Transform node requires Some(Transform2D)",
                        ))?;
                    }
                    _ => {
                        return Err(SceneDiffError::NodeKindMismatch(
                            "UpdateTransform requires Group or Transform",
                        ));
                    }
                }
            }
            ScenePatchOp::UpdateOpacity {
                path,
                opacity,
                blend_mode,
                isolated,
            } => {
                let node = resolve_node_mut(tree, path)?;
                match node {
                    LayerNode::Group {
                        opacity: op_f,
                        blend_mode: bm,
                        isolation,
                        ..
                    } => {
                        *op_f = *opacity;
                        *bm = *blend_mode;
                        *isolation = *isolated;
                    }
                    LayerNode::IsolationGroup {
                        opacity: op_f,
                        blend_mode: bm,
                        ..
                    }
                    | LayerNode::Opacity {
                        opacity: op_f,
                        blend_mode: bm,
                        ..
                    } => {
                        *op_f = *opacity;
                        *bm = *blend_mode;
                    }
                    _ => {
                        return Err(SceneDiffError::NodeKindMismatch(
                            "UpdateOpacity requires Group, IsolationGroup, or Opacity",
                        ));
                    }
                }
            }
            ScenePatchOp::UpdateClip { path, clip } => {
                let node = resolve_node_mut(tree, path)?;
                match node {
                    LayerNode::Group { clip: c, .. } => *c = clip.clone(),
                    LayerNode::Clip { shape, .. } => {
                        *shape = clip.clone().ok_or(SceneDiffError::NodeKindMismatch(
                            "Clip node requires Some(ClipShape)",
                        ))?;
                    }
                    _ => {
                        return Err(SceneDiffError::NodeKindMismatch(
                            "UpdateClip requires Group or Clip",
                        ));
                    }
                }
            }
            ScenePatchOp::UpdateLeafPayload { path, commands } => {
                let node = resolve_node_mut(tree, path)?;
                match node {
                    LayerNode::Leaf { commands: cmds } => *cmds = commands.clone(),
                    _ => {
                        return Err(SceneDiffError::NodeKindMismatch(
                            "UpdateLeafPayload requires Leaf",
                        ));
                    }
                }
            }
            ScenePatchOp::ReorderChildren {
                parent_path,
                permutation,
            } => {
                let list = resolve_children_mut(tree, parent_path)?;
                if permutation.len() != list.len() {
                    return Err(SceneDiffError::InvalidPermutation {
                        perm_len: permutation.len(),
                        child_len: list.len(),
                    });
                }
                let mut seen = vec![false; list.len()];
                for &idx in permutation {
                    if idx >= list.len() || seen[idx] {
                        return Err(SceneDiffError::InvalidPermutation {
                            perm_len: permutation.len(),
                            child_len: list.len(),
                        });
                    }
                    seen[idx] = true;
                }
                let mut old_opts: Vec<Option<LayerNode>> = list.drain(..).map(Some).collect();
                for &idx in permutation {
                    if let Some(n) = old_opts[idx].take() {
                        list.push(n);
                    }
                }
            }
        }
    }
    Ok(())
}

struct DiffContext {
    ops: Vec<ScenePatchOp>,
    mask: TileMask,
    scale: f64,
    skipped_subtrees: usize,
}

impl DiffContext {
    fn mark_merkle_dirty(&mut self, m: &MerkleNode) {
        if m.unbounded && m.world_bounds.is_none() {
            self.mask.mark_all();
            return;
        }
        if let Some(r) = m.world_bounds
            && rect_is_finite(r)
        {
            let dev = rect_px(
                r.x * self.scale,
                r.y * self.scale,
                r.width * self.scale,
                r.height * self.scale,
            );
            self.mask.mark_rect_device(dev);
        }
    }

    fn diff_child_list(
        &mut self,
        parent_path: &NodePath,
        old_children: &[LayerNode],
        old_merkles: &[MerkleNode],
        new_children: &[LayerNode],
        new_merkles: &[MerkleNode],
        ancestor_visual_changed: bool,
    ) {
        let old_len = old_children.len();
        let new_len = new_children.len();

        let mut old_used = vec![false; old_len];
        let mut matched_old_for_new: Vec<Option<usize>> = vec![None; new_len];

        // Pass 1: Match by explicit unique `GroupMetadata.id` when structurally patchable.
        for j in 0..new_len {
            if let Some(ref key) = new_merkles[j].identity_key
                && !key.is_empty()
                && let Some(i) = (0..old_len).find(|&i| {
                    !old_used[i]
                        && old_merkles[i].identity_key.as_deref() == Some(key.as_str())
                        && can_patch_in_place(&old_children[i], &new_children[j])
                })
            {
                old_used[i] = true;
                matched_old_for_new[j] = Some(i);
            }
        }

        // Pass 2: Match by exact subtree Merkle FNV-1a hash (preserves moved/reordered subtrees).
        for j in 0..new_len {
            if matched_old_for_new[j].is_some() {
                continue;
            }
            let h = new_merkles[j].subtree_hash;
            if let Some(i) = (0..old_len).find(|&i| {
                !old_used[i]
                    && old_merkles[i].subtree_hash == h
                    && old_children[i] == new_children[j]
            }) {
                old_used[i] = true;
                matched_old_for_new[j] = Some(i);
            }
        }

        // Pass 3: Match remaining nodes positionally when compatible for in-place patching.
        for j in 0..new_len {
            if matched_old_for_new[j].is_some() {
                continue;
            }
            if j < old_len && !old_used[j] && can_patch_in_place(&old_children[j], &new_children[j])
            {
                old_used[j] = true;
                matched_old_for_new[j] = Some(j);
            }
        }

        // Step A: Emit removals in descending index order so earlier indices remain valid.
        for i in (0..old_len).rev() {
            if !old_used[i] {
                self.mark_merkle_dirty(&old_merkles[i]);
                self.ops.push(ScenePatchOp::RemoveNode {
                    path: parent_path.child(i),
                });
            }
        }

        // Step B: Reorder surviving matched nodes if their relative order changed.
        let surviving: Vec<usize> = (0..old_len).filter(|&i| old_used[i]).collect();
        let desired: Vec<usize> = matched_old_for_new.iter().copied().flatten().collect();
        if desired != surviving {
            let mut permutation = Vec::with_capacity(desired.len());
            for &old_i in &desired {
                if let Some(pos) = surviving.iter().position(|&s| s == old_i) {
                    permutation.push(pos);
                }
            }
            for (new_slot, &perm_pos) in permutation.iter().enumerate() {
                if perm_pos != new_slot {
                    let old_i = surviving[perm_pos];
                    self.mark_merkle_dirty(&old_merkles[old_i]);
                }
            }
            for (j, &old_opt) in matched_old_for_new.iter().enumerate() {
                if let Some(old_i) = old_opt {
                    let pos_in_surv = surviving.iter().position(|&s| s == old_i);
                    let pos_in_des = desired.iter().position(|&d| d == old_i);
                    if pos_in_surv != pos_in_des {
                        self.mark_merkle_dirty(&new_merkles[j]);
                    }
                }
            }
            self.ops.push(ScenePatchOp::ReorderChildren {
                parent_path: parent_path.clone(),
                permutation,
            });
        }

        // Step C: Emit insertions in ascending target index order.
        for j in 0..new_len {
            if matched_old_for_new[j].is_none() {
                self.mark_merkle_dirty(&new_merkles[j]);
                self.ops.push(ScenePatchOp::InsertNode {
                    parent_path: parent_path.clone(),
                    index: j,
                    node: new_children[j].clone(),
                });
            }
        }

        // Step D: Recurse into matched pairs whose subtree hash differs.
        for j in 0..new_len {
            if let Some(old_i) = matched_old_for_new[j] {
                if old_merkles[old_i].subtree_hash == new_merkles[j].subtree_hash {
                    self.skipped_subtrees += 1;
                    if ancestor_visual_changed {
                        self.mark_merkle_dirty(&old_merkles[old_i]);
                        self.mark_merkle_dirty(&new_merkles[j]);
                    }
                    continue;
                }
                self.diff_matched_node(
                    &parent_path.child(j),
                    &old_children[old_i],
                    &old_merkles[old_i],
                    &new_children[j],
                    &new_merkles[j],
                    ancestor_visual_changed,
                );
            }
        }
    }

    fn diff_matched_node(
        &mut self,
        path: &NodePath,
        old_node: &LayerNode,
        old_m: &MerkleNode,
        new_node: &LayerNode,
        new_m: &MerkleNode,
        ancestor_visual_changed: bool,
    ) {
        if old_m.subtree_hash == new_m.subtree_hash {
            self.skipped_subtrees += 1;
            if ancestor_visual_changed {
                self.mark_merkle_dirty(old_m);
                self.mark_merkle_dirty(new_m);
            }
            return;
        }

        match (old_node, new_node) {
            (
                LayerNode::Group {
                    transform: ot,
                    clip: oc,
                    opacity: oo,
                    blend_mode: ob,
                    isolation: oi,
                    children: old_ch,
                    ..
                },
                LayerNode::Group {
                    transform: nt,
                    clip: nc,
                    opacity: no,
                    blend_mode: nb,
                    isolation: ni,
                    children: new_ch,
                    ..
                },
            ) => {
                let mut self_changed = ancestor_visual_changed;
                if ot != nt {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateTransform {
                        path: path.clone(),
                        transform: *nt,
                    });
                }
                if oc != nc {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateClip {
                        path: path.clone(),
                        clip: nc.clone(),
                    });
                }
                if oo.to_bits() != no.to_bits() || ob != nb || oi != ni {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateOpacity {
                        path: path.clone(),
                        opacity: *no,
                        blend_mode: *nb,
                        isolated: *ni,
                    });
                }
                if self_changed {
                    self.mark_merkle_dirty(old_m);
                    self.mark_merkle_dirty(new_m);
                }
                self.diff_child_list(
                    path,
                    old_ch,
                    &old_m.children,
                    new_ch,
                    &new_m.children,
                    self_changed,
                );
            }
            (
                LayerNode::IsolationGroup {
                    opacity: oo,
                    blend_mode: ob,
                    children: old_ch,
                    ..
                },
                LayerNode::IsolationGroup {
                    opacity: no,
                    blend_mode: nb,
                    children: new_ch,
                    ..
                },
            ) => {
                let mut self_changed = ancestor_visual_changed;
                if oo.to_bits() != no.to_bits() || ob != nb {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateOpacity {
                        path: path.clone(),
                        opacity: *no,
                        blend_mode: *nb,
                        isolated: true,
                    });
                    self.mark_merkle_dirty(old_m);
                    self.mark_merkle_dirty(new_m);
                }
                self.diff_child_list(
                    path,
                    old_ch,
                    &old_m.children,
                    new_ch,
                    &new_m.children,
                    self_changed,
                );
            }
            (
                LayerNode::Transform {
                    matrix: om,
                    child: oc,
                },
                LayerNode::Transform {
                    matrix: nm,
                    child: nc,
                },
            ) => {
                let mut self_changed = ancestor_visual_changed;
                if om != nm {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateTransform {
                        path: path.clone(),
                        transform: Some(*nm),
                    });
                    self.mark_merkle_dirty(old_m);
                    self.mark_merkle_dirty(new_m);
                }
                self.diff_single_child(
                    path,
                    oc,
                    &old_m.children[0],
                    nc,
                    &new_m.children[0],
                    self_changed,
                );
            }
            (
                LayerNode::Clip {
                    shape: os,
                    child: oc,
                },
                LayerNode::Clip {
                    shape: ns,
                    child: nc,
                },
            ) => {
                let mut self_changed = ancestor_visual_changed;
                if os != ns {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateClip {
                        path: path.clone(),
                        clip: Some(ns.clone()),
                    });
                    self.mark_merkle_dirty(old_m);
                    self.mark_merkle_dirty(new_m);
                }
                self.diff_single_child(
                    path,
                    oc,
                    &old_m.children[0],
                    nc,
                    &new_m.children[0],
                    self_changed,
                );
            }
            (
                LayerNode::Opacity {
                    opacity: oo,
                    blend_mode: ob,
                    child: oc,
                },
                LayerNode::Opacity {
                    opacity: no,
                    blend_mode: nb,
                    child: nc,
                },
            ) => {
                let mut self_changed = ancestor_visual_changed;
                if oo.to_bits() != no.to_bits() || ob != nb {
                    self_changed = true;
                    self.ops.push(ScenePatchOp::UpdateOpacity {
                        path: path.clone(),
                        opacity: *no,
                        blend_mode: *nb,
                        isolated: false,
                    });
                    self.mark_merkle_dirty(old_m);
                    self.mark_merkle_dirty(new_m);
                }
                self.diff_single_child(
                    path,
                    oc,
                    &old_m.children[0],
                    nc,
                    &new_m.children[0],
                    self_changed,
                );
            }
            (LayerNode::Leaf { commands: oc }, LayerNode::Leaf { commands: nc }) => {
                if oc != nc {
                    self.mark_merkle_dirty(old_m);
                    self.mark_merkle_dirty(new_m);
                    self.ops.push(ScenePatchOp::UpdateLeafPayload {
                        path: path.clone(),
                        commands: nc.clone(),
                    });
                }
            }
            _ => {
                // Fallback: incompatible node kinds — replace via Remove + Insert.
                self.mark_merkle_dirty(old_m);
                self.mark_merkle_dirty(new_m);
                if let Some((&idx, parent_indices)) = path.indices.split_last() {
                    let parent_path = NodePath::new(path.plane, parent_indices.to_vec());
                    self.ops
                        .push(ScenePatchOp::RemoveNode { path: path.clone() });
                    self.ops.push(ScenePatchOp::InsertNode {
                        parent_path,
                        index: idx,
                        node: new_node.clone(),
                    });
                }
            }
        }
    }

    fn diff_single_child(
        &mut self,
        parent_path: &NodePath,
        old_child: &LayerNode,
        old_cm: &MerkleNode,
        new_child: &LayerNode,
        new_cm: &MerkleNode,
        ancestor_visual_changed: bool,
    ) {
        if old_cm.subtree_hash == new_cm.subtree_hash {
            self.skipped_subtrees += 1;
            if ancestor_visual_changed {
                self.mark_merkle_dirty(old_cm);
                self.mark_merkle_dirty(new_cm);
            }
            return;
        }
        if can_patch_in_place(old_child, new_child) {
            self.diff_matched_node(
                &parent_path.child(0),
                old_child,
                old_cm,
                new_child,
                new_cm,
                ancestor_visual_changed,
            );
        } else {
            // Single-child wrappers (`Transform`/`Clip`/`Opacity`) hold `Box<LayerNode>` — replace the wrapper.
            self.mark_merkle_dirty(old_cm);
            self.mark_merkle_dirty(new_cm);
            let child_path = parent_path.child(0);
            self.ops.push(ScenePatchOp::RemoveNode { path: child_path });
            self.ops.push(ScenePatchOp::InsertNode {
                parent_path: parent_path.clone(),
                index: 0,
                node: new_child.clone(),
            });
        }
    }
}

fn can_patch_in_place(a: &LayerNode, b: &LayerNode) -> bool {
    match (a, b) {
        (LayerNode::Group { metadata: ma, .. }, LayerNode::Group { metadata: mb, .. }) => ma == mb,
        (
            LayerNode::IsolationGroup { metadata: ma, .. },
            LayerNode::IsolationGroup { metadata: mb, .. },
        ) => ma == mb,
        (LayerNode::Transform { child: ca, .. }, LayerNode::Transform { child: cb, .. })
        | (LayerNode::Clip { child: ca, .. }, LayerNode::Clip { child: cb, .. })
        | (LayerNode::Opacity { child: ca, .. }, LayerNode::Opacity { child: cb, .. }) => {
            can_patch_in_place(ca, cb)
        }
        (LayerNode::Leaf { .. }, LayerNode::Leaf { .. }) => true,
        _ => false,
    }
}

fn resolve_node_mut<'a>(
    tree: &'a mut SceneLayerTree,
    path: &NodePath,
) -> Result<&'a mut LayerNode, SceneDiffError> {
    let (&first, rest) = path
        .indices
        .split_first()
        .ok_or_else(|| SceneDiffError::InvalidPath {
            plane: path.plane,
            indices: path.indices.clone(),
        })?;
    let layer = tree.plane_mut(path.plane);
    let mut current = layer
        .nodes
        .get_mut(first)
        .ok_or_else(|| SceneDiffError::InvalidPath {
            plane: path.plane,
            indices: path.indices.clone(),
        })?;
    for &idx in rest {
        current = match current {
            LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
                children
                    .get_mut(idx)
                    .ok_or_else(|| SceneDiffError::InvalidPath {
                        plane: path.plane,
                        indices: path.indices.clone(),
                    })?
            }
            LayerNode::Transform { child, .. }
            | LayerNode::Clip { child, .. }
            | LayerNode::Opacity { child, .. } => {
                if idx != 0 {
                    return Err(SceneDiffError::InvalidPath {
                        plane: path.plane,
                        indices: path.indices.clone(),
                    });
                }
                child.as_mut()
            }
            LayerNode::Leaf { .. } => {
                return Err(SceneDiffError::InvalidPath {
                    plane: path.plane,
                    indices: path.indices.clone(),
                });
            }
        };
    }
    Ok(current)
}

fn resolve_children_mut<'a>(
    tree: &'a mut SceneLayerTree,
    parent_path: &NodePath,
) -> Result<&'a mut Vec<LayerNode>, SceneDiffError> {
    if parent_path.indices.is_empty() {
        return Ok(&mut tree.plane_mut(parent_path.plane).nodes);
    }
    match resolve_node_mut(tree, parent_path)? {
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            Ok(children)
        }
        _ => Err(SceneDiffError::NodeKindMismatch(
            "expected Group or IsolationGroup for child list op",
        )),
    }
}

fn page_bounds_rect(tree: &SceneLayerTree) -> Option<RectPx> {
    if tree.width_px.is_finite()
        && tree.height_px.is_finite()
        && tree.width_px > 0.0
        && tree.height_px > 0.0
    {
        Some(rect_px(0.0, 0.0, tree.width_px, tree.height_px))
    } else {
        None
    }
}

fn intersect_clip_shape(
    current: Option<RectPx>,
    clip: Option<&ClipShape>,
    ctm: &Transform2D,
) -> Option<RectPx> {
    let Some(shape) = clip else {
        return current;
    };
    let Some(local_bb) = shape.bounding_box() else {
        return current;
    };
    if !rect_is_finite(local_bb) || !ctm.is_finite() {
        return current;
    }
    let world_bb = ctm.transform_rect(local_bb);
    match current {
        Some(cur) => rect_intersection(cur, world_bb),
        None => Some(world_bb),
    }
}

fn union_opt_rect(a: Option<RectPx>, b: Option<RectPx>) -> Option<RectPx> {
    match (a, b) {
        (Some(ra), Some(rb)) => {
            let min_x = ra.x.min(rb.x);
            let min_y = ra.y.min(rb.y);
            let max_x = (ra.x + ra.width).max(rb.x + rb.width);
            let max_y = (ra.y + ra.height).max(rb.y + rb.height);
            Some(rect_px(
                min_x,
                min_y,
                (max_x - min_x).max(0.0),
                (max_y - min_y).max(0.0),
            ))
        }
        (Some(r), None) | (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

fn is_zero_area_cmd(cmd: &PaintCommand) -> bool {
    match cmd {
        PaintCommand::FillRect { rect, .. }
        | PaintCommand::StrokeRect { rect, .. }
        | PaintCommand::DrawImage { rect, .. }
        | PaintCommand::DrawInlineImage { rect, .. }
        | PaintCommand::TextControlMark { rect, .. }
        | PaintCommand::DebugBox { rect, .. } => rect.width == 0.0 || rect.height == 0.0,
        PaintCommand::FillPath { path, .. } | PaintCommand::StrokePath { path, .. } => {
            path.is_empty()
        }
        _ => false,
    }
}

/// Deterministic 64-bit FNV-1a hasher for Merkle subtree fingerprinting.
struct FnvHasher(u64);

impl FnvHasher {
    const fn new() -> Self {
        Self(FNV_OFFSET_BASIS)
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.0 ^= u64::from(v);
        self.0 = self.0.wrapping_mul(FNV_PRIME);
    }

    #[inline]
    fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    #[inline]
    fn write_u16(&mut self, v: u16) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_i16(&mut self, v: i16) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    #[inline]
    fn write_f32(&mut self, v: f32) {
        let canon = if v == 0.0 { 0.0f32 } else { v };
        self.write_u32(canon.to_bits());
    }

    #[inline]
    fn write_f64(&mut self, v: f64) {
        let canon = if v == 0.0 { 0.0f64 } else { v };
        self.write_u64(canon.to_bits());
    }

    #[inline]
    fn write_str(&mut self, s: &str) {
        self.write_usize(s.len());
        self.write_bytes(s.as_bytes());
    }

    #[inline]
    const fn finish(self) -> u64 {
        self.0
    }
}

fn hash_color(h: &mut FnvHasher, c: PaintColor) {
    h.write_bytes(&[c.r, c.g, c.b, c.a]);
}

fn hash_opt_color(h: &mut FnvHasher, c: Option<PaintColor>) {
    match c {
        Some(col) => {
            h.write_u8(1);
            hash_color(h, col);
        }
        None => h.write_u8(0),
    }
}

fn hash_rect(h: &mut FnvHasher, r: RectPx) {
    h.write_f64(r.x);
    h.write_f64(r.y);
    h.write_f64(r.width);
    h.write_f64(r.height);
}

fn hash_transform(h: &mut FnvHasher, m: &Transform2D) {
    h.write_f64(m.a);
    h.write_f64(m.b);
    h.write_f64(m.c);
    h.write_f64(m.d);
    h.write_f64(m.e);
    h.write_f64(m.f);
}

fn hash_opt_transform(h: &mut FnvHasher, m: Option<&Transform2D>) {
    match m {
        Some(t) => {
            h.write_u8(1);
            hash_transform(h, t);
        }
        None => h.write_u8(0),
    }
}

fn hash_path(h: &mut FnvHasher, path: &VectorPath) {
    h.write_usize(path.verbs.len());
    for v in &path.verbs {
        match *v {
            PathVerb::MoveTo { x, y } => {
                h.write_u8(0);
                h.write_f64(x);
                h.write_f64(y);
            }
            PathVerb::LineTo { x, y } => {
                h.write_u8(1);
                h.write_f64(x);
                h.write_f64(y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                h.write_u8(2);
                h.write_f64(x1);
                h.write_f64(y1);
                h.write_f64(x);
                h.write_f64(y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                h.write_u8(3);
                h.write_f64(x1);
                h.write_f64(y1);
                h.write_f64(x2);
                h.write_f64(y2);
                h.write_f64(x);
                h.write_f64(y);
            }
            PathVerb::Close => h.write_u8(4),
        }
    }
}

fn hash_clip_shape(h: &mut FnvHasher, shape: &ClipShape) {
    match shape {
        ClipShape::Rect(r) => {
            h.write_u8(0);
            hash_rect(h, *r);
        }
        ClipShape::RoundedRect { rect, rx, ry } => {
            h.write_u8(1);
            hash_rect(h, *rect);
            h.write_f64(*rx);
            h.write_f64(*ry);
        }
        ClipShape::VectorPath { path, fill_rule } => {
            h.write_u8(2);
            hash_path(h, path);
            h.write_u8(match fill_rule {
                FillRule::NonZero => 0,
                FillRule::EvenOdd => 1,
            });
        }
    }
}

fn hash_opt_clip(h: &mut FnvHasher, clip: Option<&ClipShape>) {
    match clip {
        Some(c) => {
            h.write_u8(1);
            hash_clip_shape(h, c);
        }
        None => h.write_u8(0),
    }
}

fn hash_opt_metadata(h: &mut FnvHasher, meta: Option<&GroupMetadata>) {
    match meta {
        Some(m) => {
            h.write_u8(1);
            match m.role {
                Some(r) => {
                    h.write_u8(1);
                    h.write_u8(role_tag(r));
                }
                None => h.write_u8(0),
            }
            match &m.id {
                Some(id) => {
                    h.write_u8(1);
                    h.write_str(id);
                }
                None => h.write_u8(0),
            }
            match &m.label {
                Some(lbl) => {
                    h.write_u8(1);
                    h.write_str(lbl);
                }
                None => h.write_u8(0),
            }
            h.write_i32(m.z_order);
            h.write_bool(m.editor_only);
        }
        None => h.write_u8(0),
    }
}

fn role_tag(r: SemanticRole) -> u8 {
    match r {
        SemanticRole::Table => 0,
        SemanticRole::Cell => 1,
        SemanticRole::Paragraph => 2,
        SemanticRole::Shape => 3,
        SemanticRole::Equation => 4,
        SemanticRole::Chart => 5,
        SemanticRole::Header => 6,
        SemanticRole::Footer => 7,
        SemanticRole::Footnote => 8,
        SemanticRole::Watermark => 9,
        SemanticRole::TrackChange => 10,
        SemanticRole::FormControl => 11,
    }
}

fn hash_stops(h: &mut FnvHasher, stops: &[GradientStop]) {
    h.write_usize(stops.len());
    for s in stops {
        h.write_f64(s.offset);
        hash_color(h, s.color);
    }
}

fn hash_brush(h: &mut FnvHasher, brush: &PaintBrush) {
    match brush {
        PaintBrush::Solid(c) => {
            h.write_u8(0);
            hash_color(h, *c);
        }
        PaintBrush::LinearGradient {
            x0,
            y0,
            x1,
            y1,
            stops,
            spread,
        } => {
            h.write_u8(1);
            h.write_f64(*x0);
            h.write_f64(*y0);
            h.write_f64(*x1);
            h.write_f64(*y1);
            hash_stops(h, stops);
            h.write_u8(match spread {
                SpreadMode::Pad => 0,
                SpreadMode::Reflect => 1,
                SpreadMode::Repeat => 2,
            });
        }
        PaintBrush::RadialGradient {
            cx,
            cy,
            r,
            fx,
            fy,
            stops,
            spread,
        } => {
            h.write_u8(2);
            h.write_f64(*cx);
            h.write_f64(*cy);
            h.write_f64(*r);
            h.write_f64(*fx);
            h.write_f64(*fy);
            hash_stops(h, stops);
            h.write_u8(match spread {
                SpreadMode::Pad => 0,
                SpreadMode::Reflect => 1,
                SpreadMode::Repeat => 2,
            });
        }
        PaintBrush::ConicalGradient {
            cx,
            cy,
            start_angle,
            stops,
        } => {
            h.write_u8(3);
            h.write_f64(*cx);
            h.write_f64(*cy);
            h.write_f64(*start_angle);
            hash_stops(h, stops);
        }
        PaintBrush::SquareGradient { rect, stops } => {
            h.write_u8(4);
            hash_rect(h, *rect);
            hash_stops(h, stops);
        }
        PaintBrush::HatchPattern {
            kind,
            fg,
            bg,
            spacing_pt,
            line_width_pt,
        } => {
            h.write_u8(5);
            h.write_u8(match kind {
                HatchStyle::Horizontal => 0,
                HatchStyle::Vertical => 1,
                HatchStyle::BackSlash => 2,
                HatchStyle::Slash => 3,
                HatchStyle::Cross => 4,
                HatchStyle::CrossDiagonal => 5,
            });
            hash_color(h, *fg);
            hash_opt_color(h, *bg);
            h.write_f64(*spacing_pt);
            h.write_f64(*line_width_pt);
        }
        PaintBrush::ImagePattern {
            resource_id,
            mode,
            opacity,
            transform,
        } => {
            h.write_u8(6);
            h.write_u32(resource_id.0);
            h.write_u8(match mode {
                ImageFillMode::TileAll => 0,
                ImageFillMode::TileHorzTop => 1,
                ImageFillMode::TileHorzBottom => 2,
                ImageFillMode::TileVertLeft => 3,
                ImageFillMode::TileVertRight => 4,
                ImageFillMode::Total => 5,
                ImageFillMode::Zoom => 6,
                ImageFillMode::Center => 7,
                ImageFillMode::CenterTop => 8,
                ImageFillMode::CenterBottom => 9,
                ImageFillMode::LeftCenter => 10,
                ImageFillMode::LeftTop => 11,
                ImageFillMode::LeftBottom => 12,
                ImageFillMode::RightCenter => 13,
                ImageFillMode::RightTop => 14,
                ImageFillMode::RightBottom => 15,
            });
            h.write_f32(*opacity);
            hash_transform(h, transform);
        }
    }
}

fn hash_stroke(h: &mut FnvHasher, s: &StrokeStyle) {
    h.write_f64(s.width);
    h.write_usize(s.dash_array.len());
    for &d in &s.dash_array {
        h.write_f64(d);
    }
    h.write_f64(s.dash_offset);
    h.write_u8(match s.cap {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    });
    h.write_u8(match s.join {
        LineJoin::Miter => 0,
        LineJoin::Round => 1,
        LineJoin::Bevel => 2,
    });
    h.write_f64(s.miter_limit);
}

fn hash_border_style(h: &mut FnvHasher, s: BorderLineStyle) {
    h.write_u8(match s {
        BorderLineStyle::None => 0,
        BorderLineStyle::Solid => 1,
        BorderLineStyle::Dash => 2,
        BorderLineStyle::Dot => 3,
        BorderLineStyle::DashDot => 4,
        BorderLineStyle::DashDotDot => 5,
        BorderLineStyle::LongDash => 6,
        BorderLineStyle::CircleDot => 7,
        BorderLineStyle::DoubleSlim => 8,
        BorderLineStyle::SlimThick => 9,
        BorderLineStyle::ThickSlim => 10,
        BorderLineStyle::SlimThickSlim => 11,
        BorderLineStyle::Wave => 12,
        BorderLineStyle::DoubleWave => 13,
        BorderLineStyle::Thick3D => 14,
        BorderLineStyle::Thick3DReverse => 15,
        BorderLineStyle::Slim3D => 16,
        BorderLineStyle::Slim3DReverse => 17,
    });
}

fn hash_image_effect(h: &mut FnvHasher, e: ImageEffectSpec) {
    h.write_u8(match e.kind {
        ImageEffectKind::RealPic => 0,
        ImageEffectKind::GrayScale => 1,
        ImageEffectKind::BlackWhite => 2,
        ImageEffectKind::Pattern8x8 => 3,
    });
    h.write_u8(e.brightness as u8);
    h.write_u8(e.contrast as u8);
    h.write_u8(e.alpha);
    h.write_bool(e.watermark);
}

fn hash_decorations(h: &mut FnvHasher, dec: &TextDecorations) {
    if dec.is_empty() {
        h.write_u8(0);
        return;
    }
    h.write_u8(1);
    if let Some(u) = dec.underline {
        h.write_u8(1);
        h.write_u8(underline_tag(u.style));
        hash_opt_color(h, u.color);
        h.write_u8(match u.position {
            UnderlinePosition::Bottom => 0,
            UnderlinePosition::Top => 1,
            UnderlinePosition::Center => 2,
        });
    } else {
        h.write_u8(0);
    }
    if let Some(s) = dec.strikeout {
        h.write_u8(1);
        h.write_u8(match s.style {
            StrikeoutStyle::None => 0,
            StrikeoutStyle::Single => 1,
            StrikeoutStyle::Double => 2,
            StrikeoutStyle::Dashed => 3,
            StrikeoutStyle::Dotted => 4,
        });
        hash_opt_color(h, s.color);
    } else {
        h.write_u8(0);
    }
    if let Some(o) = dec.overline {
        h.write_u8(1);
        h.write_u8(underline_tag(o.style));
        hash_opt_color(h, o.color);
    } else {
        h.write_u8(0);
    }
    h.write_usize(dec.sym_marks.len());
    for m in &dec.sym_marks {
        h.write_f64(m.x);
        h.write_f64(m.y);
        h.write_u8(match m.kind {
            SymMarkKind::None => 0,
            SymMarkKind::DotAbove => 1,
            SymMarkKind::RingAbove => 2,
            SymMarkKind::Caron => 3,
            SymMarkKind::Tilde => 4,
            SymMarkKind::DotMiddle => 5,
            SymMarkKind::Colon => 6,
            SymMarkKind::Comma => 7,
            SymMarkKind::SesameFilled => 8,
            SymMarkKind::SesameOpen => 9,
        });
        h.write_f64(m.size_px);
        hash_opt_color(h, m.color);
    }
    h.write_u8(match dec.outline {
        TextOutlineStyle::None => 0,
        TextOutlineStyle::Solid => 1,
        TextOutlineStyle::Dotted => 2,
        TextOutlineStyle::ThickSolid => 3,
        TextOutlineStyle::Dashed => 4,
        TextOutlineStyle::DashDot => 5,
        TextOutlineStyle::DashDotDot => 6,
    });
    hash_opt_color(h, dec.outline_color);
    if let Some(sh) = dec.shadow {
        h.write_u8(1);
        h.write_u8(match sh.kind {
            TextShadowKind::None => 0,
            TextShadowKind::Drop => 1,
            TextShadowKind::Continuous => 2,
        });
        h.write_f64(sh.offset_x_px);
        h.write_f64(sh.offset_y_px);
        hash_color(h, sh.color);
    } else {
        h.write_u8(0);
    }
    h.write_u8(match dec.emboss {
        EmbossMode::None => 0,
        EmbossMode::Emboss => 1,
        EmbossMode::Engrave => 2,
    });
    if let Some(rot) = dec.rotated {
        h.write_u8(1);
        h.write_f64(rot.angle_deg);
        h.write_f64(rot.pivot_x);
        h.write_f64(rot.pivot_y);
    } else {
        h.write_u8(0);
    }
    if let Some(ruby) = &dec.ruby {
        h.write_u8(1);
        h.write_str(&ruby.main_text);
        h.write_str(&ruby.sub_text);
        h.write_u8(match ruby.position {
            RubyPosition::Top => 0,
            RubyPosition::Bottom => 1,
            RubyPosition::Center => 2,
        });
        h.write_u8(match ruby.align {
            RubyAlign::Left => 0,
            RubyAlign::Center => 1,
            RubyAlign::Right => 2,
            RubyAlign::Distribute => 3,
            RubyAlign::Divide => 4,
        });
        h.write_f64(ruby.sub_font_size_px);
        h.write_f64(ruby.sub_x);
        h.write_f64(ruby.sub_y);
        h.write_f64(ruby.sub_width_px);
    } else {
        h.write_u8(0);
    }
    hash_opt_color(h, dec.shade_color);
}

fn underline_tag(u: UnderlineStyle) -> u8 {
    match u {
        UnderlineStyle::None => 0,
        UnderlineStyle::Single => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Dotted => 3,
        UnderlineStyle::Dashed => 4,
        UnderlineStyle::DashDot => 5,
        UnderlineStyle::DashDotDot => 6,
        UnderlineStyle::Wave => 7,
        UnderlineStyle::DoubleWave => 8,
        UnderlineStyle::Thick => 9,
    }
}

fn hash_paint_command(h: &mut FnvHasher, cmd: &PaintCommand) {
    match cmd {
        PaintCommand::Save => h.write_u8(1),
        PaintCommand::Restore => h.write_u8(2),
        PaintCommand::ConcatTransform(m) => {
            h.write_u8(3);
            hash_transform(h, m);
        }
        PaintCommand::PushClip { shape } => {
            h.write_u8(4);
            hash_clip_shape(h, shape);
        }
        PaintCommand::PopClip => h.write_u8(5),
        PaintCommand::PushOpacity {
            opacity,
            blend_mode,
            isolated,
        } => {
            h.write_u8(6);
            h.write_f32(*opacity);
            h.write_u8(*blend_mode as u8);
            h.write_bool(*isolated);
        }
        PaintCommand::PopOpacity => h.write_u8(7),
        PaintCommand::FillRect { rect, brush } => {
            h.write_u8(8);
            hash_rect(h, *rect);
            hash_brush(h, brush);
        }
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            h.write_u8(9);
            hash_rect(h, *rect);
            hash_stroke(h, stroke);
            hash_color(h, *color);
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
            h.write_u8(10);
            h.write_f64(*x1);
            h.write_f64(*y1);
            h.write_f64(*x2);
            h.write_f64(*y2);
            hash_stroke(h, stroke);
            hash_color(h, *color);
            hash_border_style(h, *border_style);
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            h.write_u8(11);
            h.write_f64(*cx);
            h.write_f64(*cy);
            h.write_f64(*rx);
            h.write_f64(*ry);
            if let Some(b) = fill {
                h.write_u8(1);
                hash_brush(h, b);
            } else {
                h.write_u8(0);
            }
            if let Some((st, col)) = stroke {
                h.write_u8(1);
                hash_stroke(h, st);
                hash_color(h, *col);
            } else {
                h.write_u8(0);
            }
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            h.write_u8(12);
            hash_path(h, path);
            h.write_u8(match fill_rule {
                FillRule::NonZero => 0,
                FillRule::EvenOdd => 1,
            });
            hash_brush(h, brush);
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            h.write_u8(13);
            hash_path(h, path);
            hash_stroke(h, stroke);
            hash_color(h, *color);
        }
        PaintCommand::DrawImage {
            rect,
            resource_id,
            source_crop,
            opacity,
            effect,
        } => {
            h.write_u8(14);
            hash_rect(h, *rect);
            h.write_u32(resource_id.0);
            if let Some(c) = source_crop {
                h.write_u8(1);
                hash_rect(h, *c);
            } else {
                h.write_u8(0);
            }
            h.write_f32(*opacity);
            hash_image_effect(h, *effect);
        }
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            opacity,
        } => {
            h.write_u8(15);
            hash_rect(h, *rect);
            h.write_str(mime);
            h.write_str(data_base64);
            h.write_f32(*opacity);
        }
        PaintCommand::DrawText {
            x,
            y,
            text,
            font_family,
            font_resource_id,
            font_size_px,
            bold,
            italic,
            color,
            width_px,
            ratio_percent,
            spacing_percent,
            decorations,
            source_id,
            editor_only,
        } => {
            h.write_u8(16);
            h.write_f64(*x);
            h.write_f64(*y);
            h.write_str(text);
            h.write_str(font_family);
            if let Some(fid) = font_resource_id {
                h.write_u8(1);
                h.write_u32(fid.0);
            } else {
                h.write_u8(0);
            }
            h.write_f64(*font_size_px);
            h.write_bool(*bold);
            h.write_bool(*italic);
            hash_color(h, *color);
            h.write_f64(*width_px);
            h.write_u16(*ratio_percent);
            h.write_i16(*spacing_percent);
            hash_decorations(h, decorations);
            if let Some(sid) = source_id {
                h.write_u8(1);
                h.write_u32(sid.0);
            } else {
                h.write_u8(0);
            }
            h.write_bool(*editor_only);
        }
        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            h.write_u8(17);
            h.write_f64(*x);
            h.write_f64(*y);
            hash_path(h, path);
            hash_opt_color(h, *fill);
            if let Some((st, col)) = stroke {
                h.write_u8(1);
                hash_stroke(h, st);
                hash_color(h, *col);
            } else {
                h.write_u8(0);
            }
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            color,
            font_size_px,
        } => {
            h.write_u8(18);
            h.write_f64(*x1);
            h.write_f64(*x2);
            h.write_f64(*baseline_y);
            hash_border_style(h, *style);
            hash_color(h, *color);
            h.write_f64(*font_size_px);
        }
        PaintCommand::TextControlMark { rect, kind, color } => {
            h.write_u8(19);
            hash_rect(h, *rect);
            h.write_u8(match kind {
                ControlMarkKind::ParaEnd => 0,
                ControlMarkKind::LineBreak => 1,
                ControlMarkKind::Space => 2,
                ControlMarkKind::Tab => 3,
                ControlMarkKind::Field => 4,
            });
            hash_color(h, *color);
        }
        PaintCommand::Annotation(LinkAnnotation {
            rect,
            target,
            title,
        }) => {
            h.write_u8(20);
            hash_rect(h, *rect);
            match target {
                LinkTarget::Uri(u) => {
                    h.write_u8(0);
                    h.write_str(u);
                }
                LinkTarget::InternalDest { page, x, y } => {
                    h.write_u8(1);
                    h.write_usize(*page);
                    h.write_f64(*x);
                    h.write_f64(*y);
                }
            }
            match title {
                Some(t) => {
                    h.write_u8(1);
                    h.write_str(t);
                }
                None => h.write_u8(0),
            }
        }
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => {
            h.write_u8(21);
            hash_rect(h, *rect);
            h.write_str(label);
            h.write_bool(*is_table);
        }
    }
}

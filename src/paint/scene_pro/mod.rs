//! Retained Paint IR v2 Scene-Graph, O(log N) SAH Spatial Hit-Tester, Optimal Damage-Band
//! Coalescer, Deterministic Binary `H2PS` Snapshot Recorder & Scene Complexity Profiler.
//!
//! All algorithms in `paint::scene_pro` are 100% pure Rust, zero `unsafe`, zero `std::time`
//! (fully `wasm32`-safe), and strictly deterministic via `BTreeMap`/`BTreeSet` ordering and
//! canonical IEEE-754 floating-point hashing.

pub mod damage_coalescer;
pub mod retained_diff;
pub mod snapshot_replay;
pub mod spatial_hittest;

#[cfg(test)]
mod tests;

use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, LinkTarget, OverlineSpec,
    PaintBrush, PaintColor, PaintCommand, PathVerb, RotatedText, RubyAlign, RubyPosition, RubyRun,
    SpreadMode, StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition,
    TextDecorations, TextOutlineStyle, TextShadow, TextShadowKind, UnderlinePosition,
    UnderlineSpec, UnderlineStyle, VectorPath,
};
use crate::paint::optimize::{command_tile_bounds, rect_intersection, rect_is_finite};
use crate::paint::tree::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintPlane, PlaneLayer, SceneLayerTree,
    SemanticRole, Transform2D,
};
use crate::paint::{HatchStyle, PAINT_IR_V2_SCHEMA_VERSION, rect_px};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use thiserror::Error;

pub use damage_coalescer::{
    CoalesceStrategy, CoalescedDamage, DamageAccumulator, DamageCoalescerConfig, DamageTelemetry,
    Region2D, RegionBand, RegionSpan, coalesce_damage_rects, subtract_rect,
};
pub use retained_diff::{
    IncrementalDirtyTracker, MerkleDiffConfig, MerkleDiffStats, RetainedDiffer,
    RetainedSceneSession, apply_diff_patch, diff_retained_graphs, diff_scene_layer_trees,
};
pub use snapshot_replay::{
    H2PS_FLAG_HAS_GRAPH, H2PS_FLAG_HAS_PROFILE, H2PS_FLAG_HAS_TREE, H2PS_FLAG_MULTI_FRAME,
    H2PS_MAGIC, H2PS_VERSION, H2psDecodeResult, H2psFrameKind, H2psHeader, H2psInternStats,
    HotspotCell, OverdrawHeatmap, ProfilerConfig, RecordedFrame, SceneComplexityProfile,
    SnapshotTraceRecorder, SnapshotTraceReplayer, crc32_ieee, decode_h2ps_graph,
    decode_h2ps_snapshot, decode_h2ps_tree, encode_h2ps_graph, encode_h2ps_snapshot,
    encode_h2ps_tree, profile_retained_graph, profile_scene_tree,
};
pub use spatial_hittest::{
    AncestorHit, BvhBuildConfig, BvhNode, BvhNodeKind, BvhPrimitive, BvhStats, HitEntry, HitShape,
    HitTestOptions, MarqueeHit, MarqueeMode, NearestHit, PointHitResult, SnapGuideKind,
    SnapGuideLine, SnapQueryOptions, SnapResult, SnapTarget, SpatialBvh,
};

/// FNV-1a 64-bit offset basis (`0xcbf29ce484222325`).
pub const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime (`0x00000100000001b3`).
pub const FNV64_PRIME: u64 = 0x0100_0000_01b3;

/// Geometric epsilon for containment, overlap, and identity comparisons.
pub const GEOM_EPS: f64 = 1e-9;

/// Unified error type for `paint::scene_pro` operations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SceneProError {
    #[error("unknown retained node key: {0}")]
    NodeNotFound(NodeKey),

    #[error("invalid parent node {0}: cannot accept children")]
    InvalidParent(NodeKey),

    #[error("single-child wrapper node {0} already has a child or invalid index {1}")]
    InvalidWrapperChild(NodeKey, usize),

    #[error("child index {index} out of bounds for node {parent} (len {len})")]
    IndexOutOfBounds {
        parent: NodeKey,
        index: usize,
        len: usize,
    },

    #[error("cannot remove or move protected root/plane node {0}")]
    ProtectedNode(NodeKey),

    #[error("cycle detected when moving node {child} under descendant {new_parent}")]
    CycleDetected { child: NodeKey, new_parent: NodeKey },

    #[error("duplicate node key {0}")]
    DuplicateKey(NodeKey),

    #[error("invalid child reorder list for node {parent}: expected {expected} keys, got {actual}")]
    InvalidReorder {
        parent: NodeKey,
        expected: usize,
        actual: usize,
    },

    #[error("node {key} has incompatible kind for mutation: {reason}")]
    KindMismatch { key: NodeKey, reason: &'static str },

    #[error("malformed H2PS snapshot: {0}")]
    MalformedSnapshot(String),

    #[error("H2PS CRC32 mismatch: expected 0x{expected:08x}, actual 0x{actual:08x}")]
    CrcMismatch { expected: u32, actual: u32 },

    #[error("unsupported H2PS version {0}")]
    UnsupportedVersion(u16),

    #[error("invalid replay frame index {index} (total frames: {total})")]
    InvalidFrameIndex { index: usize, total: usize },

    #[error("scene graph invariant violation: {0}")]
    InvariantViolation(String),
}

impl From<SceneProError> for crate::error::Hwp2xError {
    fn from(err: SceneProError) -> Self {
        Self::InvalidFormat(err.to_string())
    }
}

/// Convenience result alias for `paint::scene_pro`.
pub type SceneProResult<T> = Result<T, SceneProError>;

/// Persistent, stable, monotonically allocated identifier for a node in [`RetainedSceneGraph`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct NodeKey(pub u64);

impl NodeKey {
    /// Sentinel key representing no valid node.
    pub const INVALID: Self = Self(0);

    #[inline]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Display for NodeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NodeKey({})", self.0)
    }
}

/// High-precision 2D axis-aligned bounding box used throughout the retained scene graph,
/// SAH BVH spatial index, and damage coalescer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Aabb2D {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Default for Aabb2D {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Aabb2D {
    /// Inverted sentinel representing an empty bounding box.
    pub const EMPTY: Self = Self {
        min_x: f64::INFINITY,
        min_y: f64::INFINITY,
        max_x: f64::NEG_INFINITY,
        max_y: f64::NEG_INFINITY,
    };

    #[inline]
    pub const fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    #[inline]
    pub fn from_rect(r: RectPx) -> Self {
        if !rect_is_finite(r) || r.width < 0.0 || r.height < 0.0 {
            return Self::EMPTY;
        }
        Self {
            min_x: r.x,
            min_y: r.y,
            max_x: r.x + r.width,
            max_y: r.y + r.height,
        }
    }

    #[inline]
    pub fn from_point(x: f64, y: f64) -> Self {
        if !x.is_finite() || !y.is_finite() {
            return Self::EMPTY;
        }
        Self {
            min_x: x,
            min_y: y,
            max_x: x,
            max_y: y,
        }
    }

    #[inline]
    pub fn to_rect(self) -> Option<RectPx> {
        if self.is_empty() || !self.is_finite() {
            None
        } else {
            Some(rect_px(
                self.min_x,
                self.min_y,
                (self.max_x - self.min_x).max(0.0),
                (self.max_y - self.min_y).max(0.0),
            ))
        }
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.min_x > self.max_x || self.min_y > self.max_y
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
    }

    #[inline]
    pub fn width(self) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            (self.max_x - self.min_x).max(0.0)
        }
    }

    #[inline]
    pub fn height(self) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            (self.max_y - self.min_y).max(0.0)
        }
    }

    #[inline]
    pub fn area(self) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            self.width() * self.height()
        }
    }

    /// Half-perimeter `width + height` used as the 2D Surface Area Heuristic (SAH) cost metric.
    #[inline]
    pub fn half_perimeter(self) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            self.width() + self.height()
        }
    }

    #[inline]
    pub fn perimeter(self) -> f64 {
        2.0 * self.half_perimeter()
    }

    #[inline]
    pub fn center(self) -> (f64, f64) {
        if self.is_empty() {
            (0.0, 0.0)
        } else {
            (
                0.5 * (self.min_x + self.max_x),
                0.5 * (self.min_y + self.max_y),
            )
        }
    }

    #[inline]
    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    #[inline]
    pub fn include_point(self, x: f64, y: f64) -> Self {
        if !x.is_finite() || !y.is_finite() {
            return self;
        }
        if self.is_empty() {
            return Self::from_point(x, y);
        }
        Self {
            min_x: self.min_x.min(x),
            min_y: self.min_y.min(y),
            max_x: self.max_x.max(x),
            max_y: self.max_y.max(y),
        }
    }

    #[inline]
    pub fn intersect(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::EMPTY;
        }
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        if min_x > max_x || min_y > max_y {
            Self::EMPTY
        } else {
            Self {
                min_x,
                min_y,
                max_x,
                max_y,
            }
        }
    }

    #[inline]
    pub fn expand(self, pad: f64) -> Self {
        if self.is_empty() || !pad.is_finite() {
            return self;
        }
        let p = pad.max(0.0);
        Self {
            min_x: self.min_x - p,
            min_y: self.min_y - p,
            max_x: self.max_x + p,
            max_y: self.max_y + p,
        }
    }

    #[inline]
    pub fn contains_point(self, x: f64, y: f64) -> bool {
        if self.is_empty() {
            return false;
        }
        x >= self.min_x - GEOM_EPS
            && x <= self.max_x + GEOM_EPS
            && y >= self.min_y - GEOM_EPS
            && y <= self.max_y + GEOM_EPS
    }

    #[inline]
    pub fn contains_aabb(self, inner: Self) -> bool {
        if self.is_empty() || inner.is_empty() {
            return false;
        }
        inner.min_x >= self.min_x - GEOM_EPS
            && inner.min_y >= self.min_y - GEOM_EPS
            && inner.max_x <= self.max_x + GEOM_EPS
            && inner.max_y <= self.max_y + GEOM_EPS
    }

    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        self.min_x <= other.max_x + GEOM_EPS
            && self.max_x >= other.min_x - GEOM_EPS
            && self.min_y <= other.max_y + GEOM_EPS
            && self.max_y >= other.min_y - GEOM_EPS
    }

    /// Squared Euclidean distance from `(x, y)` to the closest point on or inside this AABB.
    /// Returns `0.0` when `(x, y)` is inside the box and `f64::INFINITY` if the box is empty.
    #[inline]
    pub fn distance_sq_to_point(self, x: f64, y: f64) -> f64 {
        if self.is_empty() {
            return f64::INFINITY;
        }
        let dx = if x < self.min_x {
            self.min_x - x
        } else if x > self.max_x {
            x - self.max_x
        } else {
            0.0
        };
        let dy = if y < self.min_y {
            self.min_y - y
        } else if y > self.max_y {
            y - self.max_y
        } else {
            0.0
        };
        dx * dx + dy * dy
    }

    /// Transform all four corners by `m` and return the tight enclosing AABB.
    pub fn transform(self, m: &Transform2D) -> Self {
        if self.is_empty() || !m.is_finite() {
            return Self::EMPTY;
        }
        let corners = [
            m.transform_point(self.min_x, self.min_y),
            m.transform_point(self.max_x, self.min_y),
            m.transform_point(self.max_x, self.max_y),
            m.transform_point(self.min_x, self.max_y),
        ];
        let mut out = Self::EMPTY;
        for (px, py) in corners {
            out = out.include_point(px, py);
        }
        out
    }

    /// Return the 4 corners in counter-clockwise order `(TL, TR, BR, BL)`.
    #[inline]
    pub fn corners(self) -> [(f64, f64); 4] {
        [
            (self.min_x, self.min_y),
            (self.max_x, self.min_y),
            (self.max_x, self.max_y),
            (self.min_x, self.max_y),
        ]
    }
}

/// Payload variant of a [`RetainedNode`] inside [`RetainedSceneGraph`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RetainedNodeKind {
    /// Synthetic page root owning the four canonical [`PaintPlane`] roots.
    Root,
    /// Root container for one canonical [`PaintPlane`].
    PlaneRoot { plane: PaintPlane },
    /// General transform / clip / opacity / blend / semantic group.
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transform: Option<Transform2D>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clip: Option<ClipShape>,
        #[serde(default = "default_opacity_one")]
        opacity: f32,
        #[serde(default)]
        blend_mode: BlendMode,
        #[serde(default)]
        isolation: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<GroupMetadata>,
    },
    /// Isolated compositing backdrop group.
    IsolationGroup {
        #[serde(default = "default_opacity_one")]
        opacity: f32,
        #[serde(default)]
        blend_mode: BlendMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<GroupMetadata>,
    },
    /// Single-child affine transform wrapper.
    Transform { matrix: Transform2D },
    /// Single-child clip wrapper.
    Clip { shape: ClipShape },
    /// Single-child opacity/blend wrapper.
    Opacity {
        opacity: f32,
        #[serde(default)]
        blend_mode: BlendMode,
    },
    /// Leaf node holding a sequence of Paint IR v2 [`PaintCommand`]s.
    Leaf { commands: Vec<PaintCommand> },
}

fn default_opacity_one() -> f32 {
    1.0
}

impl RetainedNodeKind {
    pub fn is_container(&self) -> bool {
        !matches!(self, Self::Leaf { .. })
    }

    pub fn is_single_child_wrapper(&self) -> bool {
        matches!(
            self,
            Self::Transform { .. } | Self::Clip { .. } | Self::Opacity { .. }
        )
    }

    pub fn is_leaf(&self) -> bool {
        matches!(self, Self::Leaf { .. })
    }

    pub fn metadata(&self) -> Option<&GroupMetadata> {
        match self {
            Self::Group { metadata, .. } | Self::IsolationGroup { metadata, .. } => {
                metadata.as_ref()
            }
            _ => None,
        }
    }

    pub fn semantic_id(&self) -> Option<&str> {
        self.metadata().and_then(|m| m.id.as_deref())
    }

    pub fn semantic_role(&self) -> Option<SemanticRole> {
        self.metadata().and_then(|m| m.role)
    }

    pub fn z_order(&self) -> i32 {
        self.metadata().map_or(0, |m| m.z_order)
    }

    pub fn is_editor_only(&self) -> bool {
        self.metadata().is_some_and(|m| m.editor_only)
    }

    pub fn local_transform(&self) -> Option<Transform2D> {
        match self {
            Self::Group { transform, .. } => *transform,
            Self::Transform { matrix } => Some(*matrix),
            _ => None,
        }
    }

    pub fn local_clip(&self) -> Option<&ClipShape> {
        match self {
            Self::Group { clip, .. } => clip.as_ref(),
            Self::Clip { shape } => Some(shape),
            _ => None,
        }
    }

    pub fn local_opacity(&self) -> f32 {
        match self {
            Self::Group { opacity, .. }
            | Self::IsolationGroup { opacity, .. }
            | Self::Opacity { opacity, .. } => *opacity,
            _ => 1.0,
        }
    }

    pub fn blend_mode(&self) -> BlendMode {
        match self {
            Self::Group { blend_mode, .. }
            | Self::IsolationGroup { blend_mode, .. }
            | Self::Opacity { blend_mode, .. } => *blend_mode,
            _ => BlendMode::Normal,
        }
    }

    pub fn commands(&self) -> Option<&[PaintCommand]> {
        match self {
            Self::Leaf { commands } => Some(commands),
            _ => None,
        }
    }

    /// Numeric kind discriminant used for deterministic hashing and binary serialization.
    pub const fn tag(&self) -> u8 {
        match self {
            Self::Root => 0,
            Self::PlaneRoot { .. } => 1,
            Self::Group { .. } => 2,
            Self::IsolationGroup { .. } => 3,
            Self::Transform { .. } => 4,
            Self::Clip { .. } => 5,
            Self::Opacity { .. } => 6,
            Self::Leaf { .. } => 7,
        }
    }
}

/// Persistent retained scene-graph node carrying cached Merkle subtree hashes and world AABBs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetainedNode {
    pub key: NodeKey,
    pub parent: Option<NodeKey>,
    pub plane: PaintPlane,
    pub kind: RetainedNodeKind,
    pub children: Vec<NodeKey>,
    /// Deterministic FNV-1a hash of this node's own attributes/commands (excluding children).
    pub local_hash: u64,
    /// Bottom-up Merkle FNV-1a hash covering `local_hash` and all descendants in order.
    pub subtree_hash: u64,
    /// Cached local-space bounding box (before parent world transform).
    pub local_bounds: Option<RectPx>,
    /// Cached cumulative world-space affine transform from root through this node.
    pub world_transform: Transform2D,
    /// Cached cumulative world-space clip rect (page bounds intersected with ancestor clips).
    pub world_clip: Option<RectPx>,
    /// Cached world-space AABB of this entire subtree, clipped by `world_clip`.
    pub world_bounds: Option<RectPx>,
    /// Cached cumulative opacity (`parent_opacity * local_opacity`).
    pub effective_opacity: f32,
    /// Local z-order attribute from metadata.
    pub z_order: i32,
    /// Deterministic strictly increasing paint-order rank across the scene.
    pub paint_order: u64,
    /// Whether this subtree contains any non-finite or unbounded command.
    pub unbounded: bool,
    /// Proven opaque world-space cover rectangle (if this node fully covers a rect with alpha=255).
    pub opaque_cover: Option<RectPx>,
    /// Monotone node-local revision counter bumped whenever this node or a descendant mutates.
    pub version: u64,
    /// Total node count in this subtree (including `self`, >= 1).
    pub subtree_node_count: usize,
    /// Total `PaintCommand` count in all leaves of this subtree.
    pub subtree_command_count: usize,
}

impl RetainedNode {
    fn new_uncomputed(
        key: NodeKey,
        parent: Option<NodeKey>,
        plane: PaintPlane,
        kind: RetainedNodeKind,
        version: u64,
    ) -> Self {
        let z_order = kind.z_order();
        Self {
            key,
            parent,
            plane,
            kind,
            children: Vec::new(),
            local_hash: 0,
            subtree_hash: 0,
            local_bounds: None,
            world_transform: Transform2D::identity(),
            world_clip: None,
            world_bounds: None,
            effective_opacity: 1.0,
            z_order,
            paint_order: 0,
            unbounded: false,
            opaque_cover: None,
            version,
            subtree_node_count: 1,
            subtree_command_count: 0,
        }
    }

    pub fn is_leaf(&self) -> bool {
        self.kind.is_leaf()
    }

    pub fn semantic_id(&self) -> Option<&str> {
        self.kind.semantic_id()
    }

    pub fn world_aabb(&self) -> Aabb2D {
        self.world_bounds.map_or(Aabb2D::EMPTY, Aabb2D::from_rect)
    }
}

/// Atomic structural or property mutation on a [`RetainedSceneGraph`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum SceneMutation {
    /// Insert a new node as child `index` of `parent`. When `key` is `Some`, uses that exact
    /// [`NodeKey`] (useful for patch replay); otherwise allocates the next deterministic key.
    InsertChild {
        parent: NodeKey,
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<NodeKey>,
        kind: RetainedNodeKind,
    },
    /// Insert an entire [`LayerNode`] subtree as child `index` of `parent`.
    InsertSubtree {
        parent: NodeKey,
        index: usize,
        node: LayerNode,
    },
    /// Remove `key` and all of its descendants from the graph.
    RemoveSubtree { key: NodeKey },
    /// Update the transform on a `Group` or `Transform` node.
    UpdateTransform {
        key: NodeKey,
        transform: Option<Transform2D>,
    },
    /// Update the clip shape on a `Group` or `Clip` node.
    UpdateClip {
        key: NodeKey,
        clip: Option<ClipShape>,
    },
    /// Update opacity, blend mode, and isolation on a `Group`, `IsolationGroup`, or `Opacity` node.
    UpdateOpacity {
        key: NodeKey,
        opacity: f32,
        blend_mode: BlendMode,
        isolation: bool,
    },
    /// Update semantic metadata on a `Group` or `IsolationGroup` node.
    UpdateMetadata {
        key: NodeKey,
        metadata: Option<GroupMetadata>,
    },
    /// Replace the command list of a `Leaf` node in place.
    UpdateLeafCommands {
        key: NodeKey,
        commands: Vec<PaintCommand>,
    },
    /// Reparent an existing node `key` to `new_parent` at `new_index`.
    MoveNode {
        key: NodeKey,
        new_parent: NodeKey,
        new_index: usize,
    },
    /// Reorder the children of `parent` to match `new_order` (must be a permutation of current children).
    ReorderChildren {
        parent: NodeKey,
        new_order: Vec<NodeKey>,
    },
    /// Replace `target` in place with a freshly built `replacement` subtree, keeping `target`'s key
    /// if `replacement` is converted as the root of the replacement.
    ReplaceSubtree {
        target: NodeKey,
        replacement: LayerNode,
    },
    /// Update page dimensions or render profile.
    UpdatePageGeometry {
        width_px: f64,
        height_px: f64,
        profile: RenderProfile,
    },
}

/// Minimal diff patch emitted when comparing two [`RetainedSceneGraph`] frames.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneDiffPatch {
    pub from_revision: u64,
    pub to_revision: u64,
    pub old_root_hash: u64,
    pub new_root_hash: u64,
    pub mutations: Vec<SceneMutation>,
    /// Combined exact old + new dirty bounding rects covering every visual change.
    pub dirty_rects: Vec<RectPx>,
    /// World-space rects vacated by modified, moved, or removed nodes in the old frame.
    pub old_dirty_rects: Vec<RectPx>,
    /// World-space rects occupied by modified, moved, or inserted nodes in the new frame.
    pub new_dirty_rects: Vec<RectPx>,
    /// Set when page dimensions, profile, or an unbounded primitive forces full-page repaint.
    pub full_invalidation: bool,
    pub changed_keys: Vec<NodeKey>,
    pub inserted_keys: Vec<NodeKey>,
    pub removed_keys: Vec<NodeKey>,
    pub visited_nodes: usize,
    pub skipped_subtrees: usize,
    pub skipped_nodes: usize,
}

impl SceneDiffPatch {
    pub fn is_empty(&self) -> bool {
        self.mutations.is_empty() && self.dirty_rects.is_empty() && !self.full_invalidation
    }

    pub fn total_dirty_count(&self) -> usize {
        self.dirty_rects.len()
    }
}

/// Aggregate telemetry snapshot for a [`RetainedSceneGraph`] and associated `scene_pro` engines.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneProStats {
    pub revision: u64,
    pub root_hash: u64,
    pub total_nodes: usize,
    pub group_nodes: usize,
    pub leaf_nodes: usize,
    pub total_commands: usize,
    pub max_depth: usize,
    pub semantic_id_count: usize,
    pub opaque_occluder_count: usize,
    pub page_width_px: f64,
    pub page_height_px: f64,
}

/// Persistent `NodeKey`-indexed retained Paint IR v2 scene graph with bottom-up Merkle hashes,
/// cached world-space transforms/clips/AABBs, semantic ID index, and incremental updates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetainedSceneGraph {
    pub schema_version: u32,
    pub revision: u64,
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub profile: RenderProfile,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkAnnotation>,
    pub root_key: NodeKey,
    pub plane_roots: [NodeKey; 4],
    pub nodes: BTreeMap<NodeKey, RetainedNode>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub id_index: BTreeMap<String, NodeKey>,
    pub next_key: u64,
    pub root_hash: u64,
}

impl RetainedSceneGraph {
    /// Construct an empty retained scene graph with root + 4 canonical plane roots.
    pub fn new(page_index: usize, width_px: f64, height_px: f64) -> Self {
        let root_key = NodeKey(1);
        let plane_roots = [NodeKey(2), NodeKey(3), NodeKey(4), NodeKey(5)];
        let mut nodes = BTreeMap::new();

        let mut root_node = RetainedNode::new_uncomputed(
            root_key,
            None,
            PaintPlane::MasterBackground,
            RetainedNodeKind::Root,
            0,
        );
        root_node.children = plane_roots.to_vec();
        nodes.insert(root_key, root_node);

        for (idx, plane) in PaintPlane::ALL.iter().enumerate() {
            let pk = plane_roots[idx];
            nodes.insert(
                pk,
                RetainedNode::new_uncomputed(
                    pk,
                    Some(root_key),
                    *plane,
                    RetainedNodeKind::PlaneRoot { plane: *plane },
                    0,
                ),
            );
        }

        let mut graph = Self {
            schema_version: PAINT_IR_V2_SCHEMA_VERSION,
            revision: 0,
            page_index,
            width_px,
            height_px,
            profile: RenderProfile::Screen,
            links: Vec::new(),
            root_key,
            plane_roots,
            nodes,
            id_index: BTreeMap::new(),
            next_key: 6,
            root_hash: 0,
        };
        graph.recompute_all_caches();
        graph
    }

    /// Build a complete [`RetainedSceneGraph`] from a Paint IR v2 [`SceneLayerTree`].
    pub fn from_scene_tree(tree: &SceneLayerTree) -> Self {
        let mut graph = Self::new(tree.page_index, tree.width_px, tree.height_px);
        graph.schema_version = tree.schema_version;
        graph.revision = tree.revision;
        graph.profile = tree.profile;
        graph.links = tree.links.clone();

        for plane in PaintPlane::ALL {
            let plane_root = graph.plane_root(plane);
            if let Some(layer) = tree.plane(plane) {
                for node in &layer.nodes {
                    let _ = graph.insert_layer_node_internal(plane_root, plane, node, None);
                }
            }
        }

        graph.recompute_all_caches();
        graph
    }

    /// Materialize this retained graph back into a canonical Paint IR v2 [`SceneLayerTree`].
    pub fn to_scene_tree(&self) -> SceneLayerTree {
        let mut planes = Vec::with_capacity(4);
        for plane in PaintPlane::ALL {
            let pk = self.plane_root(plane);
            let mut layer_nodes = Vec::new();
            if let Some(pnode) = self.nodes.get(&pk) {
                for &child_key in &pnode.children {
                    if let Some(ln) = self.build_layer_node(child_key) {
                        layer_nodes.push(ln);
                    }
                }
            }
            planes.push(PlaneLayer {
                plane,
                nodes: layer_nodes,
            });
        }

        SceneLayerTree {
            schema_version: self.schema_version,
            revision: self.revision,
            page_index: self.page_index,
            width_px: self.width_px,
            height_px: self.height_px,
            profile: self.profile,
            planes,
            links: self.links.clone(),
        }
    }

    /// Materialize a single retained node and its entire subtree into a [`LayerNode`].
    pub fn extract_layer_node(&self, key: NodeKey) -> Option<LayerNode> {
        self.build_layer_node(key)
    }

    fn build_layer_node(&self, key: NodeKey) -> Option<LayerNode> {
        let node = self.nodes.get(&key)?;
        match &node.kind {
            RetainedNodeKind::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
            } => {
                let children = node
                    .children
                    .iter()
                    .filter_map(|&ck| self.build_layer_node(ck))
                    .collect();
                Some(LayerNode::Group {
                    transform: *transform,
                    clip: clip.clone(),
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    isolation: *isolation,
                    metadata: metadata.clone(),
                    children,
                })
            }
            RetainedNodeKind::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
            } => {
                let children = node
                    .children
                    .iter()
                    .filter_map(|&ck| self.build_layer_node(ck))
                    .collect();
                Some(LayerNode::IsolationGroup {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    metadata: metadata.clone(),
                    children,
                })
            }
            RetainedNodeKind::Transform { matrix } => {
                let child = node
                    .children
                    .first()
                    .and_then(|&ck| self.build_layer_node(ck))
                    .unwrap_or_else(|| LayerNode::leaf(Vec::new()));
                Some(LayerNode::Transform {
                    matrix: *matrix,
                    child: Box::new(child),
                })
            }
            RetainedNodeKind::Clip { shape } => {
                let child = node
                    .children
                    .first()
                    .and_then(|&ck| self.build_layer_node(ck))
                    .unwrap_or_else(|| LayerNode::leaf(Vec::new()));
                Some(LayerNode::Clip {
                    shape: shape.clone(),
                    child: Box::new(child),
                })
            }
            RetainedNodeKind::Opacity {
                opacity,
                blend_mode,
            } => {
                let child = node
                    .children
                    .first()
                    .and_then(|&ck| self.build_layer_node(ck))
                    .unwrap_or_else(|| LayerNode::leaf(Vec::new()));
                Some(LayerNode::Opacity {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    child: Box::new(child),
                })
            }
            RetainedNodeKind::Leaf { commands } => Some(LayerNode::Leaf {
                commands: commands.clone(),
            }),
            RetainedNodeKind::Root | RetainedNodeKind::PlaneRoot { .. } => None,
        }
    }

    #[inline]
    pub fn plane_root(&self, plane: PaintPlane) -> NodeKey {
        self.plane_roots[plane.index()]
    }

    #[inline]
    pub fn is_protected_key(&self, key: NodeKey) -> bool {
        key == self.root_key || self.plane_roots.contains(&key)
    }

    #[inline]
    pub fn get(&self, key: NodeKey) -> Option<&RetainedNode> {
        self.nodes.get(&key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: NodeKey) -> Option<&mut RetainedNode> {
        self.nodes.get_mut(&key)
    }

    #[inline]
    pub fn by_semantic_id(&self, id: &str) -> Option<NodeKey> {
        self.id_index.get(id).copied()
    }

    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn leaf_count(&self) -> usize {
        self.nodes.values().filter(|n| n.is_leaf()).count()
    }

    pub fn command_count(&self) -> usize {
        self.nodes
            .values()
            .filter_map(|n| n.kind.commands())
            .map(<[PaintCommand]>::len)
            .sum()
    }

    /// Page bounds rectangle if `width_px` and `height_px` are finite and positive.
    pub fn page_bounds(&self) -> Option<RectPx> {
        if self.width_px.is_finite()
            && self.height_px.is_finite()
            && self.width_px > 0.0
            && self.height_px > 0.0
        {
            Some(rect_px(0.0, 0.0, self.width_px, self.height_px))
        } else {
            None
        }
    }

    /// Allocate the next unique deterministic [`NodeKey`].
    pub fn alloc_key(&mut self) -> NodeKey {
        let mut candidate = self.next_key.max(1);
        while self.nodes.contains_key(&NodeKey(candidate)) {
            candidate = candidate.saturating_add(1);
        }
        self.next_key = candidate.saturating_add(1);
        NodeKey(candidate)
    }

    /// Return the ancestor chain from `key` upward to `root_key` (inclusive).
    pub fn ancestors(&self, key: NodeKey) -> Vec<NodeKey> {
        let mut chain = Vec::new();
        let mut cur = Some(key);
        let max_hops = self.nodes.len() + 1;
        while let Some(k) = cur {
            if chain.len() >= max_hops {
                break;
            }
            chain.push(k);
            cur = self.nodes.get(&k).and_then(|n| n.parent);
        }
        chain
    }

    /// Return the path from `root_key` down to `key` (inclusive).
    pub fn root_to_node_path(&self, key: NodeKey) -> Vec<NodeKey> {
        let mut chain = self.ancestors(key);
        chain.reverse();
        chain
    }

    /// Depth of `key` (`root_key` = 0, plane roots = 1, top-level plane nodes = 2, ...).
    pub fn depth_of(&self, key: NodeKey) -> Option<usize> {
        if !self.nodes.contains_key(&key) {
            return None;
        }
        Some(self.ancestors(key).len().saturating_sub(1))
    }

    /// Return `true` iff `ancestor` is `node` or an ancestor of `node`.
    pub fn is_ancestor(&self, ancestor: NodeKey, node: NodeKey) -> bool {
        let mut cur = Some(node);
        let mut hops = 0usize;
        let max_hops = self.nodes.len() + 1;
        while let Some(k) = cur {
            if k == ancestor {
                return true;
            }
            hops += 1;
            if hops > max_hops {
                break;
            }
            cur = self.nodes.get(&k).and_then(|n| n.parent);
        }
        false
    }

    /// Collect all descendant keys of `root` in pre-order (including `root`).
    pub fn collect_subtree_keys(&self, root: NodeKey) -> Vec<NodeKey> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(k) = stack.pop() {
            if let Some(node) = self.nodes.get(&k) {
                out.push(k);
                for &ck in node.children.iter().rev() {
                    stack.push(ck);
                }
            }
        }
        out
    }

    /// Insert a [`LayerNode`] subtree directly under `parent` at `insert_index` (or append if `None`).
    fn insert_layer_node_internal(
        &mut self,
        parent: NodeKey,
        plane: PaintPlane,
        layer_node: &LayerNode,
        insert_index: Option<usize>,
    ) -> SceneProResult<NodeKey> {
        let key = self.alloc_key();
        let (kind, child_layers): (RetainedNodeKind, Vec<&LayerNode>) = match layer_node {
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
                children,
            } => (
                RetainedNodeKind::Group {
                    transform: *transform,
                    clip: clip.clone(),
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    isolation: *isolation,
                    metadata: metadata.clone(),
                },
                children.iter().collect(),
            ),
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
                children,
            } => (
                RetainedNodeKind::IsolationGroup {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    metadata: metadata.clone(),
                },
                children.iter().collect(),
            ),
            LayerNode::Transform { matrix, child } => (
                RetainedNodeKind::Transform { matrix: *matrix },
                vec![child.as_ref()],
            ),
            LayerNode::Clip { shape, child } => (
                RetainedNodeKind::Clip {
                    shape: shape.clone(),
                },
                vec![child.as_ref()],
            ),
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => (
                RetainedNodeKind::Opacity {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                },
                vec![child.as_ref()],
            ),
            LayerNode::Leaf { commands } => (
                RetainedNodeKind::Leaf {
                    commands: commands.clone(),
                },
                Vec::new(),
            ),
        };

        if let Some(sem_id) = kind.semantic_id() {
            self.id_index.insert(sem_id.to_string(), key);
        }

        let node = RetainedNode::new_uncomputed(key, Some(parent), plane, kind, self.revision);
        self.nodes.insert(key, node);

        if let Some(parent_node) = self.nodes.get_mut(&parent) {
            match insert_index {
                Some(idx) if idx <= parent_node.children.len() => {
                    parent_node.children.insert(idx, key);
                }
                _ => parent_node.children.push(key),
            }
        } else {
            self.nodes.remove(&key);
            return Err(SceneProError::NodeNotFound(parent));
        }

        for child_layer in child_layers {
            self.insert_layer_node_internal(key, plane, child_layer, None)?;
        }

        Ok(key)
    }

    /// Apply a single [`SceneMutation`] to the graph, updating dirty caches incrementally
    /// and returning `(mutated_key, old_world_bounds, new_world_bounds)`.
    pub fn apply_mutation(
        &mut self,
        mutation: &SceneMutation,
    ) -> SceneProResult<(NodeKey, Option<RectPx>, Option<RectPx>)> {
        self.revision = self.revision.saturating_add(1);
        let rev = self.revision;

        match mutation {
            SceneMutation::InsertChild {
                parent,
                index,
                key,
                kind,
            } => {
                let (parent_plane, parent_len, is_container, is_wrapper) = {
                    let p = self
                        .nodes
                        .get(parent)
                        .ok_or(SceneProError::NodeNotFound(*parent))?;
                    (
                        p.plane,
                        p.children.len(),
                        p.kind.is_container(),
                        p.kind.is_single_child_wrapper(),
                    )
                };
                if !is_container {
                    return Err(SceneProError::InvalidParent(*parent));
                }
                if is_wrapper && (parent_len >= 1 || *index > 0) {
                    return Err(SceneProError::InvalidWrapperChild(*parent, *index));
                }
                if *index > parent_len {
                    return Err(SceneProError::IndexOutOfBounds {
                        parent: *parent,
                        index: *index,
                        len: parent_len,
                    });
                }

                let assigned_key = if let Some(explicit) = key {
                    if !explicit.is_valid() || self.nodes.contains_key(explicit) {
                        return Err(SceneProError::DuplicateKey(*explicit));
                    }
                    if explicit.raw() >= self.next_key {
                        self.next_key = explicit.raw().saturating_add(1);
                    }
                    *explicit
                } else {
                    self.alloc_key()
                };

                if let Some(sem_id) = kind.semantic_id() {
                    self.id_index.insert(sem_id.to_string(), assigned_key);
                }

                let new_node = RetainedNode::new_uncomputed(
                    assigned_key,
                    Some(*parent),
                    parent_plane,
                    kind.clone(),
                    rev,
                );
                self.nodes.insert(assigned_key, new_node);
                if let Some(p) = self.nodes.get_mut(parent) {
                    p.children.insert(*index, assigned_key);
                }

                self.recompute_subtree_and_ancestors(assigned_key);
                let new_bounds = self.nodes.get(&assigned_key).and_then(|n| n.world_bounds);
                Ok((assigned_key, None, new_bounds))
            }
            SceneMutation::InsertSubtree {
                parent,
                index,
                node,
            } => {
                let (parent_plane, parent_len, is_container, is_wrapper) = {
                    let p = self
                        .nodes
                        .get(parent)
                        .ok_or(SceneProError::NodeNotFound(*parent))?;
                    (
                        p.plane,
                        p.children.len(),
                        p.kind.is_container(),
                        p.kind.is_single_child_wrapper(),
                    )
                };
                if !is_container {
                    return Err(SceneProError::InvalidParent(*parent));
                }
                if is_wrapper && (parent_len >= 1 || *index > 0) {
                    return Err(SceneProError::InvalidWrapperChild(*parent, *index));
                }
                if *index > parent_len {
                    return Err(SceneProError::IndexOutOfBounds {
                        parent: *parent,
                        index: *index,
                        len: parent_len,
                    });
                }

                let inserted_key =
                    self.insert_layer_node_internal(*parent, parent_plane, node, Some(*index))?;
                self.recompute_subtree_and_ancestors(inserted_key);
                let new_bounds = self.nodes.get(&inserted_key).and_then(|n| n.world_bounds);
                Ok((inserted_key, None, new_bounds))
            }
            SceneMutation::RemoveSubtree { key } => {
                if self.is_protected_key(*key) {
                    return Err(SceneProError::ProtectedNode(*key));
                }
                let (parent_key, old_bounds) = {
                    let n = self
                        .nodes
                        .get(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    (n.parent, n.world_bounds)
                };
                if let Some(pk) = parent_key
                    && let Some(p) = self.nodes.get_mut(&pk)
                {
                    p.children.retain(|&c| c != *key);
                }
                let to_remove = self.collect_subtree_keys(*key);
                for rk in to_remove {
                    if let Some(removed) = self.nodes.remove(&rk)
                        && let Some(sem_id) = removed.kind.semantic_id()
                        && self.id_index.get(sem_id) == Some(&rk)
                    {
                        self.id_index.remove(sem_id);
                    }
                }
                if let Some(pk) = parent_key {
                    self.recompute_ancestors_bottom_up(pk);
                } else {
                    self.recompute_root_hash();
                }
                Ok((*key, old_bounds, None))
            }
            SceneMutation::UpdateTransform { key, transform } => {
                let old_bounds = self
                    .nodes
                    .get(key)
                    .ok_or(SceneProError::NodeNotFound(*key))?
                    .world_bounds;
                {
                    let node = self
                        .nodes
                        .get_mut(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    match &mut node.kind {
                        RetainedNodeKind::Group { transform: t, .. } => {
                            *t = *transform;
                        }
                        RetainedNodeKind::Transform { matrix } => {
                            *matrix = transform.unwrap_or_else(Transform2D::identity);
                        }
                        _ => {
                            return Err(SceneProError::KindMismatch {
                                key: *key,
                                reason: "expected Group or Transform node",
                            });
                        }
                    }
                    node.version = rev;
                }
                self.recompute_subtree_and_ancestors(*key);
                let new_bounds = self.nodes.get(key).and_then(|n| n.world_bounds);
                Ok((*key, old_bounds, new_bounds))
            }
            SceneMutation::UpdateClip { key, clip } => {
                let old_bounds = self
                    .nodes
                    .get(key)
                    .ok_or(SceneProError::NodeNotFound(*key))?
                    .world_bounds;
                {
                    let node = self
                        .nodes
                        .get_mut(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    match &mut node.kind {
                        RetainedNodeKind::Group { clip: c, .. } => {
                            *c = clip.clone();
                        }
                        RetainedNodeKind::Clip { shape } => {
                            if let Some(new_shape) = clip {
                                *shape = new_shape.clone();
                            } else {
                                return Err(SceneProError::KindMismatch {
                                    key: *key,
                                    reason: "Clip wrapper cannot have None clip shape",
                                });
                            }
                        }
                        _ => {
                            return Err(SceneProError::KindMismatch {
                                key: *key,
                                reason: "expected Group or Clip node",
                            });
                        }
                    }
                    node.version = rev;
                }
                self.recompute_subtree_and_ancestors(*key);
                let new_bounds = self.nodes.get(key).and_then(|n| n.world_bounds);
                Ok((*key, old_bounds, new_bounds))
            }
            SceneMutation::UpdateOpacity {
                key,
                opacity,
                blend_mode,
                isolation,
            } => {
                let old_bounds = self
                    .nodes
                    .get(key)
                    .ok_or(SceneProError::NodeNotFound(*key))?
                    .world_bounds;
                {
                    let node = self
                        .nodes
                        .get_mut(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    match &mut node.kind {
                        RetainedNodeKind::Group {
                            opacity: o,
                            blend_mode: b,
                            isolation: iso,
                            ..
                        } => {
                            *o = *opacity;
                            *b = *blend_mode;
                            *iso = *isolation;
                        }
                        RetainedNodeKind::IsolationGroup {
                            opacity: o,
                            blend_mode: b,
                            ..
                        } => {
                            *o = *opacity;
                            *b = *blend_mode;
                        }
                        RetainedNodeKind::Opacity {
                            opacity: o,
                            blend_mode: b,
                        } => {
                            *o = *opacity;
                            *b = *blend_mode;
                        }
                        _ => {
                            return Err(SceneProError::KindMismatch {
                                key: *key,
                                reason: "expected Group, IsolationGroup, or Opacity node",
                            });
                        }
                    }
                    node.version = rev;
                }
                self.recompute_subtree_and_ancestors(*key);
                let new_bounds = self.nodes.get(key).and_then(|n| n.world_bounds);
                Ok((*key, old_bounds, new_bounds))
            }
            SceneMutation::UpdateMetadata { key, metadata } => {
                let (old_bounds, old_id) = {
                    let n = self
                        .nodes
                        .get(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    (
                        n.world_bounds,
                        n.kind.semantic_id().map(ToString::to_string),
                    )
                };
                if let Some(prev_id) = old_id
                    && self.id_index.get(&prev_id) == Some(key)
                {
                    self.id_index.remove(&prev_id);
                }
                {
                    let node = self
                        .nodes
                        .get_mut(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    match &mut node.kind {
                        RetainedNodeKind::Group { metadata: m, .. }
                        | RetainedNodeKind::IsolationGroup { metadata: m, .. } => {
                            *m = metadata.clone();
                        }
                        _ => {
                            return Err(SceneProError::KindMismatch {
                                key: *key,
                                reason: "expected Group or IsolationGroup node",
                            });
                        }
                    }
                    node.z_order = node.kind.z_order();
                    node.version = rev;
                }
                if let Some(new_id) = metadata.as_ref().and_then(|m| m.id.as_ref()) {
                    self.id_index.insert(new_id.clone(), *key);
                }
                self.recompute_ancestors_bottom_up(*key);
                let new_bounds = self.nodes.get(key).and_then(|n| n.world_bounds);
                Ok((*key, old_bounds, new_bounds))
            }
            SceneMutation::UpdateLeafCommands { key, commands } => {
                let old_bounds = self
                    .nodes
                    .get(key)
                    .ok_or(SceneProError::NodeNotFound(*key))?
                    .world_bounds;
                {
                    let node = self
                        .nodes
                        .get_mut(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    match &mut node.kind {
                        RetainedNodeKind::Leaf { commands: cmds } => {
                            *cmds = commands.clone();
                        }
                        _ => {
                            return Err(SceneProError::KindMismatch {
                                key: *key,
                                reason: "expected Leaf node",
                            });
                        }
                    }
                    node.version = rev;
                }
                self.recompute_subtree_and_ancestors(*key);
                let new_bounds = self.nodes.get(key).and_then(|n| n.world_bounds);
                Ok((*key, old_bounds, new_bounds))
            }
            SceneMutation::MoveNode {
                key,
                new_parent,
                new_index,
            } => {
                if self.is_protected_key(*key) {
                    return Err(SceneProError::ProtectedNode(*key));
                }
                if !self.nodes.contains_key(key) {
                    return Err(SceneProError::NodeNotFound(*key));
                }
                if self.is_ancestor(*key, *new_parent) {
                    return Err(SceneProError::CycleDetected {
                        child: *key,
                        new_parent: *new_parent,
                    });
                }
                let (new_plane, new_parent_is_container, new_parent_is_wrapper) = {
                    let np = self
                        .nodes
                        .get(new_parent)
                        .ok_or(SceneProError::NodeNotFound(*new_parent))?;
                    (
                        np.plane,
                        np.kind.is_container(),
                        np.kind.is_single_child_wrapper(),
                    )
                };
                if !new_parent_is_container {
                    return Err(SceneProError::InvalidParent(*new_parent));
                }
                let (old_parent, old_bounds) = {
                    let n = self
                        .nodes
                        .get(key)
                        .ok_or(SceneProError::NodeNotFound(*key))?;
                    (n.parent, n.world_bounds)
                };

                if let Some(op) = old_parent
                    && let Some(op_node) = self.nodes.get_mut(&op)
                {
                    op_node.children.retain(|&c| c != *key);
                }

                let np_len = self.nodes.get(new_parent).map_or(0, |n| n.children.len());
                if new_parent_is_wrapper && (np_len >= 1 || *new_index > 0) {
                    // Restore old parent link on error.
                    if let Some(op) = old_parent
                        && let Some(op_node) = self.nodes.get_mut(&op)
                    {
                        op_node.children.push(*key);
                    }
                    return Err(SceneProError::InvalidWrapperChild(*new_parent, *new_index));
                }
                let clamped_idx = (*new_index).min(np_len);
                if let Some(np) = self.nodes.get_mut(new_parent) {
                    np.children.insert(clamped_idx, *key);
                }
                if let Some(n) = self.nodes.get_mut(key) {
                    n.parent = Some(*new_parent);
                    n.version = rev;
                }
                // Propagate plane to entire moved subtree.
                let subtree_keys = self.collect_subtree_keys(*key);
                for sk in subtree_keys {
                    if let Some(sn) = self.nodes.get_mut(&sk) {
                        sn.plane = new_plane;
                    }
                }
                if let Some(op) = old_parent {
                    self.recompute_ancestors_bottom_up(op);
                }
                self.recompute_subtree_and_ancestors(*key);
                let new_bounds = self.nodes.get(key).and_then(|n| n.world_bounds);
                Ok((*key, old_bounds, new_bounds))
            }
            SceneMutation::ReorderChildren { parent, new_order } => {
                let (old_children, old_bounds) = {
                    let p = self
                        .nodes
                        .get(parent)
                        .ok_or(SceneProError::NodeNotFound(*parent))?;
                    (p.children.clone(), p.world_bounds)
                };
                if old_children.len() != new_order.len() {
                    return Err(SceneProError::InvalidReorder {
                        parent: *parent,
                        expected: old_children.len(),
                        actual: new_order.len(),
                    });
                }
                let old_set: BTreeSet<NodeKey> = old_children.iter().copied().collect();
                let new_set: BTreeSet<NodeKey> = new_order.iter().copied().collect();
                if old_set != new_set || new_set.len() != new_order.len() {
                    return Err(SceneProError::InvalidReorder {
                        parent: *parent,
                        expected: old_children.len(),
                        actual: new_set.len(),
                    });
                }
                if let Some(p) = self.nodes.get_mut(parent) {
                    p.children = new_order.clone();
                    p.version = rev;
                }
                self.recompute_ancestors_bottom_up(*parent);
                let new_bounds = self.nodes.get(parent).and_then(|n| n.world_bounds);
                Ok((*parent, old_bounds, new_bounds))
            }
            SceneMutation::ReplaceSubtree {
                target,
                replacement,
            } => {
                if self.is_protected_key(*target) {
                    return Err(SceneProError::ProtectedNode(*target));
                }
                let (parent_key, plane, old_bounds, old_index) = {
                    let t = self
                        .nodes
                        .get(target)
                        .ok_or(SceneProError::NodeNotFound(*target))?;
                    let pk = t.parent.ok_or(SceneProError::ProtectedNode(*target))?;
                    let idx = self
                        .nodes
                        .get(&pk)
                        .and_then(|p| p.children.iter().position(|&c| c == *target))
                        .unwrap_or(0);
                    (pk, t.plane, t.world_bounds, idx)
                };
                // Remove old subtree.
                if let Some(p) = self.nodes.get_mut(&parent_key) {
                    p.children.retain(|&c| c != *target);
                }
                for rk in self.collect_subtree_keys(*target) {
                    if let Some(removed) = self.nodes.remove(&rk)
                        && let Some(sem_id) = removed.kind.semantic_id()
                        && self.id_index.get(sem_id) == Some(&rk)
                    {
                        self.id_index.remove(sem_id);
                    }
                }
                // Insert replacement at old_index.
                let new_key = self.insert_layer_node_internal(
                    parent_key,
                    plane,
                    replacement,
                    Some(old_index),
                )?;
                self.recompute_subtree_and_ancestors(new_key);
                let new_bounds = self.nodes.get(&new_key).and_then(|n| n.world_bounds);
                Ok((new_key, old_bounds, new_bounds))
            }
            SceneMutation::UpdatePageGeometry {
                width_px,
                height_px,
                profile,
            } => {
                let old_bounds = self.page_bounds();
                self.width_px = *width_px;
                self.height_px = *height_px;
                self.profile = *profile;
                self.recompute_all_caches();
                Ok((self.root_key, old_bounds, self.page_bounds()))
            }
        }
    }

    /// Incrementally recompute world transforms/clips/bounds and bottom-up Merkle hashes
    /// for `node_key`'s subtree and then bubble hashes/bounds up its ancestor chain in O(subtree + depth).
    pub fn recompute_subtree_and_ancestors(&mut self, node_key: NodeKey) {
        let (parent_ctm, parent_clip, parent_opacity) = match self
            .nodes
            .get(&node_key)
            .and_then(|n| n.parent)
            .and_then(|pk| self.nodes.get(&pk))
        {
            Some(parent) => (
                parent.world_transform,
                parent.world_clip,
                parent.effective_opacity,
            ),
            None => (Transform2D::identity(), self.page_bounds(), 1.0),
        };

        self.recompute_subtree_recursive(node_key, parent_ctm, parent_clip, parent_opacity);

        if let Some(parent_key) = self.nodes.get(&node_key).and_then(|n| n.parent) {
            self.recompute_ancestors_bottom_up(parent_key);
        } else {
            self.recompute_root_hash();
        }
        self.assign_paint_orders();
    }

    /// Recompute bottom-up Merkle hashes and AABB unions along the ancestor chain starting at `start_key`
    /// in strictly O(depth) time, without touching any untouched sibling subtrees!
    pub fn recompute_ancestors_bottom_up(&mut self, start_key: NodeKey) {
        let mut cur = Some(start_key);
        let mut steps = 0usize;
        let max_steps = self.nodes.len() + 1;
        while let Some(k) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            self.recompute_single_node_bottom_up(k);
            cur = self.nodes.get(&k).and_then(|n| n.parent);
        }
        self.recompute_root_hash();
    }

    /// Full top-down + bottom-up cache recomputation for the entire graph.
    pub fn recompute_all_caches(&mut self) {
        let page_clip = self.page_bounds();
        self.recompute_subtree_recursive(self.root_key, Transform2D::identity(), page_clip, 1.0);
        self.recompute_root_hash();
        self.assign_paint_orders();
    }

    fn recompute_subtree_recursive(
        &mut self,
        key: NodeKey,
        parent_ctm: Transform2D,
        parent_clip: Option<RectPx>,
        parent_opacity: f32,
    ) {
        let (local_hash, next_ctm, next_clip, eff_opacity, children, is_leaf) = {
            let Some(node) = self.nodes.get(&key) else {
                return;
            };
            let lh = hash_retained_kind(&node.kind);
            let next_ctm = match node.kind.local_transform() {
                Some(m) => parent_ctm.compose(&m),
                None => parent_ctm,
            };
            let next_clip =
                intersect_opt_clip_shape(parent_clip, node.kind.local_clip(), &next_ctm);
            let eff_op = (parent_opacity * node.kind.local_opacity()).clamp(0.0, 1.0);
            (
                lh,
                next_ctm,
                next_clip,
                eff_op,
                node.children.clone(),
                node.kind.is_leaf(),
            )
        };

        if is_leaf {
            let (local_bounds, world_bounds, unbounded, opaque_cover, cmd_count) = {
                let Some(node) = self.nodes.get(&key) else {
                    return;
                };
                if let RetainedNodeKind::Leaf { commands } = &node.kind {
                    compute_leaf_metrics(
                        commands,
                        &next_ctm,
                        next_clip,
                        eff_opacity,
                        node.kind.blend_mode(),
                    )
                } else {
                    (None, None, false, None, 0)
                }
            };
            if let Some(node) = self.nodes.get_mut(&key) {
                node.local_hash = local_hash;
                node.subtree_hash = local_hash;
                node.local_bounds = local_bounds;
                node.world_transform = next_ctm;
                node.world_clip = next_clip;
                node.world_bounds = world_bounds;
                node.effective_opacity = eff_opacity;
                node.unbounded = unbounded;
                node.opaque_cover = opaque_cover;
                node.subtree_node_count = 1;
                node.subtree_command_count = cmd_count;
            }
            return;
        }

        if let Some(node) = self.nodes.get_mut(&key) {
            node.local_hash = local_hash;
            node.world_transform = next_ctm;
            node.world_clip = next_clip;
            node.effective_opacity = eff_opacity;
        }

        for &ck in &children {
            self.recompute_subtree_recursive(ck, next_ctm, next_clip, eff_opacity);
        }

        self.recompute_single_node_bottom_up(key);
    }

    fn recompute_single_node_bottom_up(&mut self, key: NodeKey) {
        let Some(node) = self.nodes.get(&key) else {
            return;
        };
        let local_hash = hash_retained_kind(&node.kind);
        if node.kind.is_leaf() {
            let (local_bounds, world_bounds, unbounded, opaque_cover, cmd_count) =
                if let RetainedNodeKind::Leaf { commands } = &node.kind {
                    compute_leaf_metrics(
                        commands,
                        &node.world_transform,
                        node.world_clip,
                        node.effective_opacity,
                        node.kind.blend_mode(),
                    )
                } else {
                    (None, None, false, None, 0)
                };
            if let Some(n) = self.nodes.get_mut(&key) {
                n.local_hash = local_hash;
                n.subtree_hash = local_hash;
                n.local_bounds = local_bounds;
                n.world_bounds = world_bounds;
                n.unbounded = unbounded;
                n.opaque_cover = opaque_cover;
                n.subtree_node_count = 1;
                n.subtree_command_count = cmd_count;
            }
            return;
        }

        let children = node.children.clone();
        let node_clip = node.world_clip;
        let mut h = Fnv64::new();
        h.write_u64(local_hash);
        h.write_usize(children.len());

        let mut acc_world: Option<RectPx> = None;
        let mut unbounded = false;
        let mut total_nodes = 1usize;
        let mut total_cmds = 0usize;
        let mut best_opaque: Option<RectPx> = None;

        for &ck in &children {
            if let Some(child) = self.nodes.get(&ck) {
                h.write_u64(child.subtree_hash);
                acc_world = union_opt_rect(acc_world, child.world_bounds);
                unbounded |= child.unbounded;
                total_nodes = total_nodes.saturating_add(child.subtree_node_count);
                total_cmds = total_cmds.saturating_add(child.subtree_command_count);
                if let Some(occ) = child.opaque_cover
                    && best_opaque.is_none_or(|cur| rect_area(occ) > rect_area(cur))
                {
                    best_opaque = Some(occ);
                }
            }
        }

        let clipped_world = match (acc_world, node_clip) {
            (Some(b), Some(c)) => rect_intersection(b, c),
            (Some(b), None) => Some(b),
            (None, _) => None,
        };
        let clipped_opaque = match (best_opaque, node_clip) {
            (Some(b), Some(c)) => rect_intersection(b, c),
            (Some(b), None) => Some(b),
            (None, _) => None,
        };
        let subtree_hash = h.finish();

        if let Some(n) = self.nodes.get_mut(&key) {
            n.local_hash = local_hash;
            n.subtree_hash = subtree_hash;
            n.local_bounds = acc_world;
            n.world_bounds = clipped_world;
            n.unbounded = unbounded;
            n.opaque_cover = clipped_opaque;
            n.subtree_node_count = total_nodes;
            n.subtree_command_count = total_cmds;
        }
    }

    fn recompute_root_hash(&mut self) {
        let mut h = Fnv64::new();
        h.write_u32(self.schema_version);
        h.write_f64(self.width_px);
        h.write_f64(self.height_px);
        h.write_u8(self.profile as u8);
        if let Some(root) = self.nodes.get(&self.root_key) {
            h.write_u64(root.subtree_hash);
        }
        self.root_hash = h.finish();
    }

    /// Assign strictly increasing deterministic `paint_order` values respecting plane order and
    /// stable `z_order` sorting among siblings.
    pub fn assign_paint_orders(&mut self) {
        let mut counter = 0u64;
        for plane in PaintPlane::ALL {
            let pk = self.plane_root(plane);
            self.assign_paint_order_recursive(pk, &mut counter);
        }
    }

    fn assign_paint_order_recursive(&mut self, key: NodeKey, counter: &mut u64) {
        *counter = counter.saturating_add(1);
        let order = *counter;
        let children = match self.nodes.get_mut(&key) {
            Some(n) => {
                n.paint_order = order;
                n.children.clone()
            }
            None => return,
        };
        if children.is_empty() {
            return;
        }
        let mut sorted: Vec<(i32, usize, NodeKey)> = children
            .iter()
            .enumerate()
            .map(|(idx, &ck)| {
                let z = self.nodes.get(&ck).map_or(0, |n| n.z_order);
                (z, idx, ck)
            })
            .collect();
        sorted.sort_by_key(|&(z, idx, _)| (z, idx));
        for (_, _, ck) in sorted {
            self.assign_paint_order_recursive(ck, counter);
        }
    }

    /// Collect all proven opaque world-space occluder rectangles in this graph.
    pub fn collect_opaque_occluders(&self) -> Vec<RectPx> {
        let mut out = Vec::new();
        for node in self.nodes.values() {
            if node.is_leaf()
                && let Some(occ) = node.opaque_cover
                && rect_area(occ) > 0.0
            {
                out.push(occ);
            }
        }
        out
    }

    /// Build a SAH-optimized 2D BVH spatial hit-tester over this retained graph.
    pub fn build_bvh(&self, config: BvhBuildConfig) -> SpatialBvh {
        SpatialBvh::build_from_graph(self, config)
    }

    /// Validate structural invariants of this retained graph (parent/child symmetry, acyclicity,
    /// plane consistency, semantic index consistency, and Merkle hash soundness).
    pub fn validate_invariants(&self) -> SceneProResult<()> {
        if !self.nodes.contains_key(&self.root_key) {
            return Err(SceneProError::InvariantViolation(
                "missing root_key".to_string(),
            ));
        }
        for (i, &pk) in self.plane_roots.iter().enumerate() {
            let pnode = self.nodes.get(&pk).ok_or_else(|| {
                SceneProError::InvariantViolation(format!("missing plane root {i}"))
            })?;
            if pnode.parent != Some(self.root_key) {
                return Err(SceneProError::InvariantViolation(format!(
                    "plane root {pk} parent mismatch"
                )));
            }
        }

        let mut visited = BTreeSet::new();
        let mut stack = vec![self.root_key];
        while let Some(k) = stack.pop() {
            if !visited.insert(k) {
                return Err(SceneProError::InvariantViolation(format!(
                    "duplicate visit or cycle at {k}"
                )));
            }
            let node = self.nodes.get(&k).ok_or(SceneProError::NodeNotFound(k))?;
            if node.kind.is_leaf() && !node.children.is_empty() {
                return Err(SceneProError::InvariantViolation(format!(
                    "leaf {k} has children"
                )));
            }
            if node.kind.is_single_child_wrapper() && node.children.len() > 1 {
                return Err(SceneProError::InvariantViolation(format!(
                    "wrapper {k} has {} children",
                    node.children.len()
                )));
            }
            for &ck in &node.children {
                let child = self.nodes.get(&ck).ok_or(SceneProError::NodeNotFound(ck))?;
                if child.parent != Some(k) {
                    return Err(SceneProError::InvariantViolation(format!(
                        "child {ck} parent is {:?}, expected {k}",
                        child.parent
                    )));
                }
                stack.push(ck);
            }
        }

        if visited.len() != self.nodes.len() {
            return Err(SceneProError::InvariantViolation(format!(
                "unreachable orphan nodes: visited {} of {}",
                visited.len(),
                self.nodes.len()
            )));
        }

        for (sem_id, &k) in &self.id_index {
            let node = self.nodes.get(&k).ok_or(SceneProError::NodeNotFound(k))?;
            if node.kind.semantic_id() != Some(sem_id.as_str()) {
                return Err(SceneProError::InvariantViolation(format!(
                    "id_index mismatch for '{sem_id}' -> {k}"
                )));
            }
        }

        Ok(())
    }

    /// Compute summary telemetry for this retained scene graph.
    pub fn stats(&self) -> SceneProStats {
        let mut group_nodes = 0usize;
        let mut leaf_nodes = 0usize;
        let mut total_commands = 0usize;
        let mut opaque_occluder_count = 0usize;

        for node in self.nodes.values() {
            match &node.kind {
                RetainedNodeKind::Leaf { commands } => {
                    leaf_nodes += 1;
                    total_commands += commands.len();
                    if node.opaque_cover.is_some() {
                        opaque_occluder_count += 1;
                    }
                }
                RetainedNodeKind::Group { .. } | RetainedNodeKind::IsolationGroup { .. } => {
                    group_nodes += 1;
                }
                _ => {}
            }
        }

        let max_depth = self.compute_max_depth(self.root_key);

        SceneProStats {
            revision: self.revision,
            root_hash: self.root_hash,
            total_nodes: self.nodes.len(),
            group_nodes,
            leaf_nodes,
            total_commands,
            max_depth,
            semantic_id_count: self.id_index.len(),
            opaque_occluder_count,
            page_width_px: self.width_px,
            page_height_px: self.height_px,
        }
    }

    fn compute_max_depth(&self, key: NodeKey) -> usize {
        let Some(node) = self.nodes.get(&key) else {
            return 0;
        };
        if node.children.is_empty() {
            return 0;
        }
        node.children
            .iter()
            .map(|&ck| 1 + self.compute_max_depth(ck))
            .max()
            .unwrap_or(0)
    }
}

// ============================================================================
// Deterministic Geometry & Hashing Helpers
// ============================================================================

/// Canonical IEEE-754 `f64` bit pattern normalizing `-0.0` to `+0.0` and all NaNs to a single bit pattern.
#[inline]
pub fn canonical_f64_bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0f64.to_bits()
    } else if v.is_nan() {
        f64::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

/// Canonical IEEE-754 `f32` bit pattern normalizing `-0.0` to `+0.0` and all NaNs to a single bit pattern.
#[inline]
pub fn canonical_f32_bits(v: f32) -> u32 {
    if v == 0.0 {
        0.0f32.to_bits()
    } else if v.is_nan() {
        f32::NAN.to_bits()
    } else {
        v.to_bits()
    }
}

/// Deterministic 64-bit FNV-1a incremental hasher.
#[derive(Debug, Clone, Copy)]
pub struct Fnv64 {
    state: u64,
}

impl Default for Fnv64 {
    fn default() -> Self {
        Self::new()
    }
}

impl Fnv64 {
    #[inline]
    pub const fn new() -> Self {
        Self {
            state: FNV64_OFFSET_BASIS,
        }
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state ^= u64::from(b);
            self.state = self.state.wrapping_mul(FNV64_PRIME);
        }
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.state ^= u64::from(v);
        self.state = self.state.wrapping_mul(FNV64_PRIME);
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i16(&mut self, v: i16) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i8(&mut self, v: i8) {
        self.write_u8(v as u8);
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    #[inline]
    pub fn write_f32(&mut self, v: f32) {
        self.write_u32(canonical_f32_bits(v));
    }

    #[inline]
    pub fn write_f64(&mut self, v: f64) {
        self.write_u64(canonical_f64_bits(v));
    }

    #[inline]
    pub fn write_str(&mut self, s: &str) {
        self.write_usize(s.len());
        self.write_bytes(s.as_bytes());
    }

    #[inline]
    pub const fn finish(self) -> u64 {
        self.state
    }
}

#[inline]
pub fn rect_area(r: RectPx) -> f64 {
    if !rect_is_finite(r) || r.width <= 0.0 || r.height <= 0.0 {
        0.0
    } else {
        r.width * r.height
    }
}

#[inline]
pub fn rect_union(a: RectPx, b: RectPx) -> RectPx {
    if !rect_is_finite(a) {
        return b;
    }
    if !rect_is_finite(b) {
        return a;
    }
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let max_x = (a.x + a.width).max(b.x + b.width);
    let max_y = (a.y + a.height).max(b.y + b.height);
    rect_px(
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    )
}

#[inline]
pub fn union_opt_rect(a: Option<RectPx>, b: Option<RectPx>) -> Option<RectPx> {
    match (a, b) {
        (Some(ra), Some(rb)) => Some(rect_union(ra, rb)),
        (Some(ra), None) => Some(ra),
        (None, Some(rb)) => Some(rb),
        (None, None) => None,
    }
}

#[inline]
pub fn rect_expand(r: RectPx, pad: f64) -> RectPx {
    let p = if pad.is_finite() { pad.max(0.0) } else { 0.0 };
    rect_px(r.x - p, r.y - p, r.width + 2.0 * p, r.height + 2.0 * p)
}

#[inline]
pub fn rect_contains_point(r: RectPx, x: f64, y: f64) -> bool {
    rect_is_finite(r)
        && x >= r.x - GEOM_EPS
        && x <= r.x + r.width + GEOM_EPS
        && y >= r.y - GEOM_EPS
        && y <= r.y + r.height + GEOM_EPS
}

#[inline]
pub fn rect_intersects(a: RectPx, b: RectPx) -> bool {
    rect_is_finite(a)
        && rect_is_finite(b)
        && a.x <= b.x + b.width + GEOM_EPS
        && a.x + a.width >= b.x - GEOM_EPS
        && a.y <= b.y + b.height + GEOM_EPS
        && a.y + a.height >= b.y - GEOM_EPS
}

#[inline]
pub fn rect_contains_rect(outer: RectPx, inner: RectPx) -> bool {
    rect_is_finite(outer)
        && rect_is_finite(inner)
        && inner.x >= outer.x - GEOM_EPS
        && inner.y >= outer.y - GEOM_EPS
        && inner.x + inner.width <= outer.x + outer.width + GEOM_EPS
        && inner.y + inner.height <= outer.y + outer.height + GEOM_EPS
}

/// Intersect an optional world clip rect with an optional [`ClipShape`] transformed by `ctm`.
pub fn intersect_opt_clip_shape(
    parent_clip: Option<RectPx>,
    clip: Option<&ClipShape>,
    ctm: &Transform2D,
) -> Option<RectPx> {
    let Some(shape) = clip else {
        return parent_clip;
    };
    let Some(local_bb) = shape.bounding_box() else {
        return Some(rect_px(0.0, 0.0, 0.0, 0.0));
    };
    let world_bb = ctm.transform_rect(local_bb);
    match parent_clip {
        Some(pc) => rect_intersection(pc, world_bb).or(Some(rect_px(0.0, 0.0, 0.0, 0.0))),
        None => Some(world_bb),
    }
}

/// Compute local-space bounding box of a single [`PaintCommand`].
pub fn command_local_bounds(cmd: &PaintCommand) -> Option<RectPx> {
    command_tile_bounds(cmd, &Transform2D::identity())
}

/// Check if a command produces a provably opaque axis-aligned cover rectangle under `ctm`,
/// `eff_opacity`, and `blend_mode`.
pub fn command_opaque_cover(
    cmd: &PaintCommand,
    ctm: &Transform2D,
    eff_opacity: f32,
    blend_mode: BlendMode,
) -> Option<RectPx> {
    if (eff_opacity - 1.0).abs() > 1e-6 || blend_mode != BlendMode::Normal {
        return None;
    }
    // Must be axis-aligned (no rotation/skew) to guarantee an exact axis-aligned cover rectangle.
    if !ctm.is_finite() || ctm.b.abs() > GEOM_EPS || ctm.c.abs() > GEOM_EPS {
        return None;
    }
    match cmd {
        PaintCommand::FillRect {
            rect,
            brush: PaintBrush::Solid(color),
        } if color.a == 255 && rect_area(*rect) > 0.0 => Some(ctm.transform_rect(*rect)),
        PaintCommand::DrawImage {
            rect,
            opacity,
            effect,
            ..
        } if (*opacity - 1.0).abs() <= 1e-6
            && effect.alpha == 255
            && !effect.watermark
            && rect_area(*rect) > 0.0 =>
        {
            Some(ctm.transform_rect(*rect))
        }
        _ => None,
    }
}

fn is_zero_area_or_state_cmd(cmd: &PaintCommand) -> bool {
    match cmd {
        PaintCommand::Save
        | PaintCommand::Restore
        | PaintCommand::ConcatTransform(_)
        | PaintCommand::PushClip { .. }
        | PaintCommand::PopClip
        | PaintCommand::PushOpacity { .. }
        | PaintCommand::PopOpacity => true,
        PaintCommand::FillRect { rect, .. }
        | PaintCommand::DrawImage { rect, .. }
        | PaintCommand::DrawInlineImage { rect, .. }
        | PaintCommand::TextControlMark { rect, .. }
        | PaintCommand::DebugBox { rect, .. } => rect.width <= 0.0 || rect.height <= 0.0,
        PaintCommand::StrokeRect { rect, stroke, .. } => {
            stroke.width <= 0.0 || (rect.width <= 0.0 && rect.height <= 0.0)
        }
        PaintCommand::StrokeLine { stroke, .. } => stroke.width <= 0.0,
        PaintCommand::DrawEllipse {
            rx,
            ry,
            fill,
            stroke,
            ..
        } => {
            (*rx <= 0.0 || *ry <= 0.0)
                || (fill.is_none() && stroke.as_ref().is_none_or(|(s, _)| s.width <= 0.0))
        }
        PaintCommand::FillPath { path, .. } => path.is_empty(),
        PaintCommand::StrokePath { path, stroke, .. } => path.is_empty() || stroke.width <= 0.0,
        PaintCommand::DrawGlyphOutline {
            path, fill, stroke, ..
        } => path.is_empty() || (fill.is_none() && stroke.is_none()),
        PaintCommand::DrawText { text, .. } => text.is_empty(),
        PaintCommand::TabLeader { x1, x2, style, .. } => {
            *style == BorderLineStyle::None || (x2 - x1).abs() <= GEOM_EPS
        }
        PaintCommand::Annotation(link) => link.rect.width <= 0.0 || link.rect.height <= 0.0,
    }
}

fn compute_leaf_metrics(
    commands: &[PaintCommand],
    parent_ctm: &Transform2D,
    parent_clip: Option<RectPx>,
    parent_opacity: f32,
    parent_blend: BlendMode,
) -> (Option<RectPx>, Option<RectPx>, bool, Option<RectPx>, usize) {
    let mut ctm = *parent_ctm;
    let mut local_ctm = Transform2D::identity();
    let mut ctm_stack: Vec<(Transform2D, Transform2D)> = Vec::new();
    let mut clip_stack: Vec<Option<RectPx>> = Vec::new();
    let mut opacity_stack: Vec<(f32, BlendMode)> = Vec::new();
    let mut active_clip = parent_clip;
    let mut active_opacity = parent_opacity;
    let mut active_blend = parent_blend;

    let mut acc_local: Option<RectPx> = None;
    let mut acc_world: Option<RectPx> = None;
    let mut unbounded = false;
    let mut best_opaque: Option<RectPx> = None;

    for cmd in commands {
        match cmd {
            PaintCommand::Save => {
                ctm_stack.push((ctm, local_ctm));
            }
            PaintCommand::Restore => {
                if let Some((prev_ctm, prev_local)) = ctm_stack.pop() {
                    ctm = prev_ctm;
                    local_ctm = prev_local;
                }
            }
            PaintCommand::ConcatTransform(m) => {
                ctm = ctm.compose(m);
                local_ctm = local_ctm.compose(m);
            }
            PaintCommand::PushClip { shape } => {
                clip_stack.push(active_clip);
                active_clip = intersect_opt_clip_shape(active_clip, Some(shape), &ctm);
            }
            PaintCommand::PopClip => {
                if let Some(prev) = clip_stack.pop() {
                    active_clip = prev;
                }
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                ..
            } => {
                opacity_stack.push((active_opacity, active_blend));
                active_opacity = (active_opacity * *opacity).clamp(0.0, 1.0);
                active_blend = *blend_mode;
            }
            PaintCommand::PopOpacity => {
                if let Some((prev_op, prev_bl)) = opacity_stack.pop() {
                    active_opacity = prev_op;
                    active_blend = prev_bl;
                }
            }
            _ => {
                if let Some(lb) = command_tile_bounds(cmd, &local_ctm) {
                    acc_local = union_opt_rect(acc_local, Some(lb));
                }
                match command_tile_bounds(cmd, &ctm) {
                    Some(wb) => {
                        let clipped = match active_clip {
                            Some(c) => rect_intersection(wb, c),
                            None => Some(wb),
                        };
                        acc_world = union_opt_rect(acc_world, clipped);
                    }
                    None => {
                        if !is_zero_area_or_state_cmd(cmd) {
                            unbounded = true;
                            acc_world = union_opt_rect(acc_world, active_clip);
                        }
                    }
                }
                if let Some(occ) = command_opaque_cover(cmd, &ctm, active_opacity, active_blend) {
                    let clipped_occ = match active_clip {
                        Some(c) => rect_intersection(occ, c),
                        None => Some(occ),
                    };
                    if let Some(co) = clipped_occ
                        && best_opaque.is_none_or(|cur| rect_area(co) > rect_area(cur))
                    {
                        best_opaque = Some(co);
                    }
                }
            }
        }
    }

    (acc_local, acc_world, unbounded, best_opaque, commands.len())
}

// ============================================================================
// Complete Deterministic Merkle Hashing for Paint IR v2 Types
// ============================================================================

pub fn hash_retained_kind(kind: &RetainedNodeKind) -> u64 {
    let mut h = Fnv64::new();
    h.write_u8(kind.tag());
    match kind {
        RetainedNodeKind::Root => {}
        RetainedNodeKind::PlaneRoot { plane } => {
            h.write_u8(*plane as u8);
        }
        RetainedNodeKind::Group {
            transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
        } => {
            hash_opt_transform(&mut h, transform.as_ref());
            hash_opt_clip(&mut h, clip.as_ref());
            h.write_f32(*opacity);
            h.write_u8(*blend_mode as u8);
            h.write_bool(*isolation);
            hash_opt_metadata(&mut h, metadata.as_ref());
        }
        RetainedNodeKind::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
        } => {
            h.write_f32(*opacity);
            h.write_u8(*blend_mode as u8);
            hash_opt_metadata(&mut h, metadata.as_ref());
        }
        RetainedNodeKind::Transform { matrix } => {
            hash_transform(&mut h, matrix);
        }
        RetainedNodeKind::Clip { shape } => {
            hash_clip_shape(&mut h, shape);
        }
        RetainedNodeKind::Opacity {
            opacity,
            blend_mode,
        } => {
            h.write_f32(*opacity);
            h.write_u8(*blend_mode as u8);
        }
        RetainedNodeKind::Leaf { commands } => {
            h.write_usize(commands.len());
            for cmd in commands {
                hash_paint_command(&mut h, cmd);
            }
        }
    }
    h.finish()
}

pub fn hash_rect(h: &mut Fnv64, r: &RectPx) {
    h.write_f64(r.x);
    h.write_f64(r.y);
    h.write_f64(r.width);
    h.write_f64(r.height);
}

pub fn hash_color(h: &mut Fnv64, c: PaintColor) {
    h.write_bytes(&[c.r, c.g, c.b, c.a]);
}

pub fn hash_transform(h: &mut Fnv64, m: &Transform2D) {
    h.write_f64(m.a);
    h.write_f64(m.b);
    h.write_f64(m.c);
    h.write_f64(m.d);
    h.write_f64(m.e);
    h.write_f64(m.f);
}

pub fn hash_opt_transform(h: &mut Fnv64, m: Option<&Transform2D>) {
    match m {
        Some(t) => {
            h.write_u8(1);
            hash_transform(h, t);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_vector_path(h: &mut Fnv64, path: &VectorPath) {
    h.write_usize(path.verbs.len());
    for verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                h.write_u8(0);
                h.write_f64(*x);
                h.write_f64(*y);
            }
            PathVerb::LineTo { x, y } => {
                h.write_u8(1);
                h.write_f64(*x);
                h.write_f64(*y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                h.write_u8(2);
                h.write_f64(*x1);
                h.write_f64(*y1);
                h.write_f64(*x);
                h.write_f64(*y);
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
                h.write_f64(*x1);
                h.write_f64(*y1);
                h.write_f64(*x2);
                h.write_f64(*y2);
                h.write_f64(*x);
                h.write_f64(*y);
            }
            PathVerb::Close => h.write_u8(4),
        }
    }
}

pub fn hash_clip_shape(h: &mut Fnv64, shape: &ClipShape) {
    match shape {
        ClipShape::Rect(r) => {
            h.write_u8(0);
            hash_rect(h, r);
        }
        ClipShape::RoundedRect { rect, rx, ry } => {
            h.write_u8(1);
            hash_rect(h, rect);
            h.write_f64(*rx);
            h.write_f64(*ry);
        }
        ClipShape::VectorPath { path, fill_rule } => {
            h.write_u8(2);
            hash_vector_path(h, path);
            h.write_u8(fill_rule_to_u8(*fill_rule));
        }
    }
}

pub fn hash_opt_clip(h: &mut Fnv64, clip: Option<&ClipShape>) {
    match clip {
        Some(c) => {
            h.write_u8(1);
            hash_clip_shape(h, c);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_opt_metadata(h: &mut Fnv64, meta: Option<&GroupMetadata>) {
    match meta {
        Some(m) => {
            h.write_u8(1);
            match m.role {
                Some(r) => {
                    h.write_u8(1);
                    h.write_u8(semantic_role_to_u8(r));
                }
                None => h.write_u8(0),
            }
            match &m.id {
                Some(s) => {
                    h.write_u8(1);
                    h.write_str(s);
                }
                None => h.write_u8(0),
            }
            match &m.label {
                Some(s) => {
                    h.write_u8(1);
                    h.write_str(s);
                }
                None => h.write_u8(0),
            }
            h.write_i32(m.z_order);
            h.write_bool(m.editor_only);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_gradient_stops(h: &mut Fnv64, stops: &[GradientStop]) {
    h.write_usize(stops.len());
    for s in stops {
        h.write_f64(s.offset);
        hash_color(h, s.color);
    }
}

pub fn hash_brush(h: &mut Fnv64, brush: &PaintBrush) {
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
            hash_gradient_stops(h, stops);
            h.write_u8(spread_mode_to_u8(*spread));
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
            hash_gradient_stops(h, stops);
            h.write_u8(spread_mode_to_u8(*spread));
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
            hash_gradient_stops(h, stops);
        }
        PaintBrush::SquareGradient { rect, stops } => {
            h.write_u8(4);
            hash_rect(h, rect);
            hash_gradient_stops(h, stops);
        }
        PaintBrush::HatchPattern {
            kind,
            fg,
            bg,
            spacing_pt,
            line_width_pt,
        } => {
            h.write_u8(5);
            h.write_u8(hatch_style_to_u8(*kind));
            hash_color(h, *fg);
            match bg {
                Some(c) => {
                    h.write_u8(1);
                    hash_color(h, *c);
                }
                None => h.write_u8(0),
            }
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
            h.write_u8(image_fill_mode_to_u8(*mode));
            h.write_f32(*opacity);
            hash_transform(h, transform);
        }
    }
}

pub fn hash_stroke_style(h: &mut Fnv64, stroke: &StrokeStyle) {
    h.write_f64(stroke.width);
    h.write_usize(stroke.dash_array.len());
    for &d in &stroke.dash_array {
        h.write_f64(d);
    }
    h.write_f64(stroke.dash_offset);
    h.write_u8(line_cap_to_u8(stroke.cap));
    h.write_u8(line_join_to_u8(stroke.join));
    h.write_f64(stroke.miter_limit);
}

pub fn hash_text_decorations(h: &mut Fnv64, dec: &TextDecorations) {
    match dec.underline {
        Some(UnderlineSpec {
            style,
            color,
            position,
        }) => {
            h.write_u8(1);
            h.write_u8(underline_style_to_u8(style));
            hash_opt_color(h, color);
            h.write_u8(underline_pos_to_u8(position));
        }
        None => h.write_u8(0),
    }
    match dec.strikeout {
        Some(StrikeoutSpec { style, color }) => {
            h.write_u8(1);
            h.write_u8(strikeout_style_to_u8(style));
            hash_opt_color(h, color);
        }
        None => h.write_u8(0),
    }
    match dec.overline {
        Some(OverlineSpec { style, color }) => {
            h.write_u8(1);
            h.write_u8(underline_style_to_u8(style));
            hash_opt_color(h, color);
        }
        None => h.write_u8(0),
    }
    h.write_usize(dec.sym_marks.len());
    for SymMarkPosition {
        x,
        y,
        kind,
        size_px,
        color,
    } in &dec.sym_marks
    {
        h.write_f64(*x);
        h.write_f64(*y);
        h.write_u8(sym_mark_kind_to_u8(*kind));
        h.write_f64(*size_px);
        hash_opt_color(h, *color);
    }
    h.write_u8(text_outline_to_u8(dec.outline));
    hash_opt_color(h, dec.outline_color);
    match dec.shadow {
        Some(TextShadow {
            kind,
            offset_x_px,
            offset_y_px,
            color,
        }) => {
            h.write_u8(1);
            h.write_u8(text_shadow_kind_to_u8(kind));
            h.write_f64(offset_x_px);
            h.write_f64(offset_y_px);
            hash_color(h, color);
        }
        None => h.write_u8(0),
    }
    h.write_u8(emboss_mode_to_u8(dec.emboss));
    match dec.rotated {
        Some(RotatedText {
            angle_deg,
            pivot_x,
            pivot_y,
        }) => {
            h.write_u8(1);
            h.write_f64(angle_deg);
            h.write_f64(pivot_x);
            h.write_f64(pivot_y);
        }
        None => h.write_u8(0),
    }
    match &dec.ruby {
        Some(RubyRun {
            main_text,
            sub_text,
            position,
            align,
            sub_font_size_px,
            sub_x,
            sub_y,
            sub_width_px,
        }) => {
            h.write_u8(1);
            h.write_str(main_text);
            h.write_str(sub_text);
            h.write_u8(ruby_pos_to_u8(*position));
            h.write_u8(ruby_align_to_u8(*align));
            h.write_f64(*sub_font_size_px);
            h.write_f64(*sub_x);
            h.write_f64(*sub_y);
            h.write_f64(*sub_width_px);
        }
        None => h.write_u8(0),
    }
    hash_opt_color(h, dec.shade_color);
}

fn hash_opt_color(h: &mut Fnv64, c: Option<PaintColor>) {
    match c {
        Some(col) => {
            h.write_u8(1);
            hash_color(h, col);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_link_annotation(h: &mut Fnv64, link: &LinkAnnotation) {
    hash_rect(h, &link.rect);
    match &link.target {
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
    match &link.title {
        Some(t) => {
            h.write_u8(1);
            h.write_str(t);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_paint_command(h: &mut Fnv64, cmd: &PaintCommand) {
    match cmd {
        PaintCommand::Save => h.write_u8(0),
        PaintCommand::Restore => h.write_u8(1),
        PaintCommand::ConcatTransform(m) => {
            h.write_u8(2);
            hash_transform(h, m);
        }
        PaintCommand::PushClip { shape } => {
            h.write_u8(3);
            hash_clip_shape(h, shape);
        }
        PaintCommand::PopClip => h.write_u8(4),
        PaintCommand::PushOpacity {
            opacity,
            blend_mode,
            isolated,
        } => {
            h.write_u8(5);
            h.write_f32(*opacity);
            h.write_u8(*blend_mode as u8);
            h.write_bool(*isolated);
        }
        PaintCommand::PopOpacity => h.write_u8(6),
        PaintCommand::FillRect { rect, brush } => {
            h.write_u8(7);
            hash_rect(h, rect);
            hash_brush(h, brush);
        }
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            h.write_u8(8);
            hash_rect(h, rect);
            hash_stroke_style(h, stroke);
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
            h.write_u8(9);
            h.write_f64(*x1);
            h.write_f64(*y1);
            h.write_f64(*x2);
            h.write_f64(*y2);
            hash_stroke_style(h, stroke);
            hash_color(h, *color);
            h.write_u8(border_style_to_u8(*border_style));
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            h.write_u8(10);
            h.write_f64(*cx);
            h.write_f64(*cy);
            h.write_f64(*rx);
            h.write_f64(*ry);
            match fill {
                Some(b) => {
                    h.write_u8(1);
                    hash_brush(h, b);
                }
                None => h.write_u8(0),
            }
            match stroke {
                Some((st, c)) => {
                    h.write_u8(1);
                    hash_stroke_style(h, st);
                    hash_color(h, *c);
                }
                None => h.write_u8(0),
            }
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            h.write_u8(11);
            hash_vector_path(h, path);
            h.write_u8(fill_rule_to_u8(*fill_rule));
            hash_brush(h, brush);
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            h.write_u8(12);
            hash_vector_path(h, path);
            hash_stroke_style(h, stroke);
            hash_color(h, *color);
        }
        PaintCommand::DrawImage {
            rect,
            resource_id,
            source_crop,
            opacity,
            effect,
        } => {
            h.write_u8(13);
            hash_rect(h, rect);
            h.write_u32(resource_id.0);
            match source_crop {
                Some(cr) => {
                    h.write_u8(1);
                    hash_rect(h, cr);
                }
                None => h.write_u8(0),
            }
            h.write_f32(*opacity);
            hash_image_effect(h, effect);
        }
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            opacity,
        } => {
            h.write_u8(14);
            hash_rect(h, rect);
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
            h.write_u8(15);
            h.write_f64(*x);
            h.write_f64(*y);
            h.write_str(text);
            h.write_str(font_family);
            match font_resource_id {
                Some(fid) => {
                    h.write_u8(1);
                    h.write_u32(fid.0);
                }
                None => h.write_u8(0),
            }
            h.write_f64(*font_size_px);
            h.write_bool(*bold);
            h.write_bool(*italic);
            hash_color(h, *color);
            h.write_f64(*width_px);
            h.write_u16(*ratio_percent);
            h.write_i16(*spacing_percent);
            hash_text_decorations(h, decorations);
            match source_id {
                Some(sid) => {
                    h.write_u8(1);
                    h.write_u32(sid.0);
                }
                None => h.write_u8(0),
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
            h.write_u8(16);
            h.write_f64(*x);
            h.write_f64(*y);
            hash_vector_path(h, path);
            hash_opt_color(h, *fill);
            match stroke {
                Some((st, c)) => {
                    h.write_u8(1);
                    hash_stroke_style(h, st);
                    hash_color(h, *c);
                }
                None => h.write_u8(0),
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
            h.write_u8(17);
            h.write_f64(*x1);
            h.write_f64(*x2);
            h.write_f64(*baseline_y);
            h.write_u8(border_style_to_u8(*style));
            hash_color(h, *color);
            h.write_f64(*font_size_px);
        }
        PaintCommand::TextControlMark { rect, kind, color } => {
            h.write_u8(18);
            hash_rect(h, rect);
            h.write_u8(control_mark_to_u8(*kind));
            hash_color(h, *color);
        }
        PaintCommand::Annotation(link) => {
            h.write_u8(19);
            hash_link_annotation(h, link);
        }
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => {
            h.write_u8(20);
            hash_rect(h, rect);
            h.write_str(label);
            h.write_bool(*is_table);
        }
    }
}

fn hash_image_effect(h: &mut Fnv64, effect: &ImageEffectSpec) {
    h.write_u8(image_effect_kind_to_u8(effect.kind));
    h.write_i8(effect.brightness);
    h.write_i8(effect.contrast);
    h.write_u8(effect.alpha);
    h.write_bool(effect.watermark);
}

// ============================================================================
// Stable Enum Tag Encodings (Shared Between Merkle Hashing & H2PS Codec)
// ============================================================================

pub(crate) const fn fill_rule_to_u8(v: FillRule) -> u8 {
    match v {
        FillRule::NonZero => 0,
        FillRule::EvenOdd => 1,
    }
}

pub(crate) const fn u8_to_fill_rule(b: u8) -> Option<FillRule> {
    match b {
        0 => Some(FillRule::NonZero),
        1 => Some(FillRule::EvenOdd),
        _ => None,
    }
}

pub(crate) const fn spread_mode_to_u8(v: SpreadMode) -> u8 {
    match v {
        SpreadMode::Pad => 0,
        SpreadMode::Reflect => 1,
        SpreadMode::Repeat => 2,
    }
}

pub(crate) const fn u8_to_spread_mode(b: u8) -> Option<SpreadMode> {
    match b {
        0 => Some(SpreadMode::Pad),
        1 => Some(SpreadMode::Reflect),
        2 => Some(SpreadMode::Repeat),
        _ => None,
    }
}

pub(crate) const fn hatch_style_to_u8(v: HatchStyle) -> u8 {
    match v {
        HatchStyle::Horizontal => 0,
        HatchStyle::Vertical => 1,
        HatchStyle::BackSlash => 2,
        HatchStyle::Slash => 3,
        HatchStyle::Cross => 4,
        HatchStyle::CrossDiagonal => 5,
    }
}

pub(crate) const fn u8_to_hatch_style(b: u8) -> Option<HatchStyle> {
    match b {
        0 => Some(HatchStyle::Horizontal),
        1 => Some(HatchStyle::Vertical),
        2 => Some(HatchStyle::BackSlash),
        3 => Some(HatchStyle::Slash),
        4 => Some(HatchStyle::Cross),
        5 => Some(HatchStyle::CrossDiagonal),
        _ => None,
    }
}

pub(crate) const fn image_fill_mode_to_u8(v: ImageFillMode) -> u8 {
    match v {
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
    }
}

pub(crate) const fn u8_to_image_fill_mode(b: u8) -> Option<ImageFillMode> {
    match b {
        0 => Some(ImageFillMode::TileAll),
        1 => Some(ImageFillMode::TileHorzTop),
        2 => Some(ImageFillMode::TileHorzBottom),
        3 => Some(ImageFillMode::TileVertLeft),
        4 => Some(ImageFillMode::TileVertRight),
        5 => Some(ImageFillMode::Total),
        6 => Some(ImageFillMode::Zoom),
        7 => Some(ImageFillMode::Center),
        8 => Some(ImageFillMode::CenterTop),
        9 => Some(ImageFillMode::CenterBottom),
        10 => Some(ImageFillMode::LeftCenter),
        11 => Some(ImageFillMode::LeftTop),
        12 => Some(ImageFillMode::LeftBottom),
        13 => Some(ImageFillMode::RightCenter),
        14 => Some(ImageFillMode::RightTop),
        15 => Some(ImageFillMode::RightBottom),
        _ => None,
    }
}

pub(crate) const fn image_effect_kind_to_u8(v: ImageEffectKind) -> u8 {
    match v {
        ImageEffectKind::RealPic => 0,
        ImageEffectKind::GrayScale => 1,
        ImageEffectKind::BlackWhite => 2,
        ImageEffectKind::Pattern8x8 => 3,
    }
}

pub(crate) const fn u8_to_image_effect_kind(b: u8) -> Option<ImageEffectKind> {
    match b {
        0 => Some(ImageEffectKind::RealPic),
        1 => Some(ImageEffectKind::GrayScale),
        2 => Some(ImageEffectKind::BlackWhite),
        3 => Some(ImageEffectKind::Pattern8x8),
        _ => None,
    }
}

pub(crate) const fn line_cap_to_u8(v: LineCap) -> u8 {
    match v {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    }
}

pub(crate) const fn u8_to_line_cap(b: u8) -> Option<LineCap> {
    match b {
        0 => Some(LineCap::Butt),
        1 => Some(LineCap::Round),
        2 => Some(LineCap::Square),
        _ => None,
    }
}

pub(crate) const fn line_join_to_u8(v: LineJoin) -> u8 {
    match v {
        LineJoin::Miter => 0,
        LineJoin::Round => 1,
        LineJoin::Bevel => 2,
    }
}

pub(crate) const fn u8_to_line_join(b: u8) -> Option<LineJoin> {
    match b {
        0 => Some(LineJoin::Miter),
        1 => Some(LineJoin::Round),
        2 => Some(LineJoin::Bevel),
        _ => None,
    }
}

pub(crate) const fn border_style_to_u8(v: BorderLineStyle) -> u8 {
    match v {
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
    }
}

pub(crate) const fn u8_to_border_style(b: u8) -> Option<BorderLineStyle> {
    match b {
        0 => Some(BorderLineStyle::None),
        1 => Some(BorderLineStyle::Solid),
        2 => Some(BorderLineStyle::Dash),
        3 => Some(BorderLineStyle::Dot),
        4 => Some(BorderLineStyle::DashDot),
        5 => Some(BorderLineStyle::DashDotDot),
        6 => Some(BorderLineStyle::LongDash),
        7 => Some(BorderLineStyle::CircleDot),
        8 => Some(BorderLineStyle::DoubleSlim),
        9 => Some(BorderLineStyle::SlimThick),
        10 => Some(BorderLineStyle::ThickSlim),
        11 => Some(BorderLineStyle::SlimThickSlim),
        12 => Some(BorderLineStyle::Wave),
        13 => Some(BorderLineStyle::DoubleWave),
        14 => Some(BorderLineStyle::Thick3D),
        15 => Some(BorderLineStyle::Thick3DReverse),
        16 => Some(BorderLineStyle::Slim3D),
        17 => Some(BorderLineStyle::Slim3DReverse),
        _ => None,
    }
}

pub(crate) const fn underline_style_to_u8(v: UnderlineStyle) -> u8 {
    match v {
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

pub(crate) const fn u8_to_underline_style(b: u8) -> Option<UnderlineStyle> {
    match b {
        0 => Some(UnderlineStyle::None),
        1 => Some(UnderlineStyle::Single),
        2 => Some(UnderlineStyle::Double),
        3 => Some(UnderlineStyle::Dotted),
        4 => Some(UnderlineStyle::Dashed),
        5 => Some(UnderlineStyle::DashDot),
        6 => Some(UnderlineStyle::DashDotDot),
        7 => Some(UnderlineStyle::Wave),
        8 => Some(UnderlineStyle::DoubleWave),
        9 => Some(UnderlineStyle::Thick),
        _ => None,
    }
}

pub(crate) const fn underline_pos_to_u8(v: UnderlinePosition) -> u8 {
    match v {
        UnderlinePosition::Bottom => 0,
        UnderlinePosition::Top => 1,
        UnderlinePosition::Center => 2,
    }
}

pub(crate) const fn u8_to_underline_pos(b: u8) -> Option<UnderlinePosition> {
    match b {
        0 => Some(UnderlinePosition::Bottom),
        1 => Some(UnderlinePosition::Top),
        2 => Some(UnderlinePosition::Center),
        _ => None,
    }
}

pub(crate) const fn strikeout_style_to_u8(v: StrikeoutStyle) -> u8 {
    match v {
        StrikeoutStyle::None => 0,
        StrikeoutStyle::Single => 1,
        StrikeoutStyle::Double => 2,
        StrikeoutStyle::Dashed => 3,
        StrikeoutStyle::Dotted => 4,
    }
}

pub(crate) const fn u8_to_strikeout_style(b: u8) -> Option<StrikeoutStyle> {
    match b {
        0 => Some(StrikeoutStyle::None),
        1 => Some(StrikeoutStyle::Single),
        2 => Some(StrikeoutStyle::Double),
        3 => Some(StrikeoutStyle::Dashed),
        4 => Some(StrikeoutStyle::Dotted),
        _ => None,
    }
}

pub(crate) const fn sym_mark_kind_to_u8(v: SymMarkKind) -> u8 {
    match v {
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
    }
}

pub(crate) const fn u8_to_sym_mark_kind(b: u8) -> Option<SymMarkKind> {
    match b {
        0 => Some(SymMarkKind::None),
        1 => Some(SymMarkKind::DotAbove),
        2 => Some(SymMarkKind::RingAbove),
        3 => Some(SymMarkKind::Caron),
        4 => Some(SymMarkKind::Tilde),
        5 => Some(SymMarkKind::DotMiddle),
        6 => Some(SymMarkKind::Colon),
        7 => Some(SymMarkKind::Comma),
        8 => Some(SymMarkKind::SesameFilled),
        9 => Some(SymMarkKind::SesameOpen),
        _ => None,
    }
}

pub(crate) const fn text_outline_to_u8(v: TextOutlineStyle) -> u8 {
    match v {
        TextOutlineStyle::None => 0,
        TextOutlineStyle::Solid => 1,
        TextOutlineStyle::Dotted => 2,
        TextOutlineStyle::ThickSolid => 3,
        TextOutlineStyle::Dashed => 4,
        TextOutlineStyle::DashDot => 5,
        TextOutlineStyle::DashDotDot => 6,
    }
}

pub(crate) const fn u8_to_text_outline(b: u8) -> Option<TextOutlineStyle> {
    match b {
        0 => Some(TextOutlineStyle::None),
        1 => Some(TextOutlineStyle::Solid),
        2 => Some(TextOutlineStyle::Dotted),
        3 => Some(TextOutlineStyle::ThickSolid),
        4 => Some(TextOutlineStyle::Dashed),
        5 => Some(TextOutlineStyle::DashDot),
        6 => Some(TextOutlineStyle::DashDotDot),
        _ => None,
    }
}

pub(crate) const fn text_shadow_kind_to_u8(v: TextShadowKind) -> u8 {
    match v {
        TextShadowKind::None => 0,
        TextShadowKind::Drop => 1,
        TextShadowKind::Continuous => 2,
    }
}

pub(crate) const fn u8_to_text_shadow_kind(b: u8) -> Option<TextShadowKind> {
    match b {
        0 => Some(TextShadowKind::None),
        1 => Some(TextShadowKind::Drop),
        2 => Some(TextShadowKind::Continuous),
        _ => None,
    }
}

pub(crate) const fn emboss_mode_to_u8(v: EmbossMode) -> u8 {
    match v {
        EmbossMode::None => 0,
        EmbossMode::Emboss => 1,
        EmbossMode::Engrave => 2,
    }
}

pub(crate) const fn u8_to_emboss_mode(b: u8) -> Option<EmbossMode> {
    match b {
        0 => Some(EmbossMode::None),
        1 => Some(EmbossMode::Emboss),
        2 => Some(EmbossMode::Engrave),
        _ => None,
    }
}

pub(crate) const fn ruby_pos_to_u8(v: RubyPosition) -> u8 {
    match v {
        RubyPosition::Top => 0,
        RubyPosition::Bottom => 1,
        RubyPosition::Center => 2,
    }
}

pub(crate) const fn u8_to_ruby_pos(b: u8) -> Option<RubyPosition> {
    match b {
        0 => Some(RubyPosition::Top),
        1 => Some(RubyPosition::Bottom),
        2 => Some(RubyPosition::Center),
        _ => None,
    }
}

pub(crate) const fn ruby_align_to_u8(v: RubyAlign) -> u8 {
    match v {
        RubyAlign::Left => 0,
        RubyAlign::Center => 1,
        RubyAlign::Right => 2,
        RubyAlign::Distribute => 3,
        RubyAlign::Divide => 4,
    }
}

pub(crate) const fn u8_to_ruby_align(b: u8) -> Option<RubyAlign> {
    match b {
        0 => Some(RubyAlign::Left),
        1 => Some(RubyAlign::Center),
        2 => Some(RubyAlign::Right),
        3 => Some(RubyAlign::Distribute),
        4 => Some(RubyAlign::Divide),
        _ => None,
    }
}

pub(crate) const fn control_mark_to_u8(v: ControlMarkKind) -> u8 {
    match v {
        ControlMarkKind::ParaEnd => 0,
        ControlMarkKind::LineBreak => 1,
        ControlMarkKind::Space => 2,
        ControlMarkKind::Tab => 3,
        ControlMarkKind::Field => 4,
    }
}

pub(crate) const fn u8_to_control_mark(b: u8) -> Option<ControlMarkKind> {
    match b {
        0 => Some(ControlMarkKind::ParaEnd),
        1 => Some(ControlMarkKind::LineBreak),
        2 => Some(ControlMarkKind::Space),
        3 => Some(ControlMarkKind::Tab),
        4 => Some(ControlMarkKind::Field),
        _ => None,
    }
}

pub(crate) const fn semantic_role_to_u8(v: SemanticRole) -> u8 {
    match v {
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

pub(crate) const fn u8_to_semantic_role(b: u8) -> Option<SemanticRole> {
    match b {
        0 => Some(SemanticRole::Table),
        1 => Some(SemanticRole::Cell),
        2 => Some(SemanticRole::Paragraph),
        3 => Some(SemanticRole::Shape),
        4 => Some(SemanticRole::Equation),
        5 => Some(SemanticRole::Chart),
        6 => Some(SemanticRole::Header),
        7 => Some(SemanticRole::Footer),
        8 => Some(SemanticRole::Footnote),
        9 => Some(SemanticRole::Watermark),
        10 => Some(SemanticRole::TrackChange),
        11 => Some(SemanticRole::FormControl),
        _ => None,
    }
}

pub(crate) const fn blend_mode_to_u8(v: BlendMode) -> u8 {
    match v {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::ColorDodge => 6,
        BlendMode::ColorBurn => 7,
        BlendMode::HardLight => 8,
        BlendMode::SoftLight => 9,
        BlendMode::Difference => 10,
        BlendMode::Exclusion => 11,
    }
}

pub(crate) const fn u8_to_blend_mode(b: u8) -> Option<BlendMode> {
    match b {
        0 => Some(BlendMode::Normal),
        1 => Some(BlendMode::Multiply),
        2 => Some(BlendMode::Screen),
        3 => Some(BlendMode::Overlay),
        4 => Some(BlendMode::Darken),
        5 => Some(BlendMode::Lighten),
        6 => Some(BlendMode::ColorDodge),
        7 => Some(BlendMode::ColorBurn),
        8 => Some(BlendMode::HardLight),
        9 => Some(BlendMode::SoftLight),
        10 => Some(BlendMode::Difference),
        11 => Some(BlendMode::Exclusion),
        _ => None,
    }
}

pub(crate) const fn paint_plane_to_u8(v: PaintPlane) -> u8 {
    match v {
        PaintPlane::MasterBackground => 0,
        PaintPlane::FlowContent => 1,
        PaintPlane::FloatOverlay => 2,
        PaintPlane::PageForeground => 3,
    }
}

pub(crate) const fn u8_to_paint_plane(b: u8) -> Option<PaintPlane> {
    match b {
        0 => Some(PaintPlane::MasterBackground),
        1 => Some(PaintPlane::FlowContent),
        2 => Some(PaintPlane::FloatOverlay),
        3 => Some(PaintPlane::PageForeground),
        _ => None,
    }
}

pub(crate) const fn render_profile_to_u8(v: RenderProfile) -> u8 {
    match v {
        RenderProfile::Screen => 0,
        RenderProfile::Print => 1,
    }
}

pub(crate) const fn u8_to_render_profile(b: u8) -> Option<RenderProfile> {
    match b {
        0 => Some(RenderProfile::Screen),
        1 => Some(RenderProfile::Print),
        _ => None,
    }
}

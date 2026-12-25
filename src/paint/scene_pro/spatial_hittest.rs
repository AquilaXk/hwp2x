//! Surface-Area-Heuristic (SAH) 2D BVH Spatial Hit-Test, Marquee Selection & Editor Snapping.
//!
//! Builds a cache-friendly binary BVH over all leaf paint primitives in a [`RetainedSceneGraph`]
//! (or [`SceneLayerTree`]), preserving full affine transform chains, clip stacks, and deterministic
//! z-order. Supports:
//! - `O(log N)` point hit-testing returning the complete front-to-back ancestor hit stack with
//!   exact inverse-transformed local coordinates at every ancestor level.
//! - Marquee rectangle selection in [`MarqueeMode::Touch`] (exact SAT OBB/polygon intersection)
//!   and [`MarqueeMode::Contain`] (full geometric containment) modes.
//! - Best-first `O(log N)` k-nearest element queries and interactive editor edge/center/corner/
//!   baseline alignment snapping.

use crate::paint::commands::{FillRule, PaintCommand};
use crate::paint::optimize::rect_is_finite;
use crate::paint::rect_px;
use crate::paint::scene_pro::{
    Aabb2D, GEOM_EPS, NodeKey, RetainedNodeKind, RetainedSceneGraph, intersect_opt_clip_shape,
};
use crate::paint::tree::{ClipShape, PaintPlane, SceneLayerTree, SemanticRole, Transform2D};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Configuration parameters for building a [`SpatialBvh`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BvhBuildConfig {
    /// Target maximum primitives per leaf node.
    pub max_leaf_size: usize,
    /// Number of spatial SAH bins evaluated along each axis (`>= 2`).
    pub sah_bins: usize,
    /// Relative SAH cost of traversing an interior BVH node.
    pub traversal_cost: f64,
    /// Relative SAH cost of intersecting a single primitive.
    pub intersection_cost: f64,
    /// Whether editor-only nodes/commands are indexed in the BVH.
    pub include_editor_only: bool,
    /// Extra default stroke pick tolerance baked into thin stroke primitive bounds.
    pub stroke_hit_tolerance_px: f64,
}

impl Default for BvhBuildConfig {
    fn default() -> Self {
        Self {
            max_leaf_size: 4,
            sah_bins: 16,
            traversal_cost: 1.0,
            intersection_cost: 1.5,
            include_editor_only: true,
            stroke_hit_tolerance_px: 2.0,
        }
    }
}

/// Filter and tolerance options for point and marquee hit-test queries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HitTestOptions {
    /// Additional world-space hit tolerance (in CSS px) for point picking.
    pub point_tolerance_px: f64,
    /// Optional filter restricting hits to a single [`PaintPlane`].
    pub plane_filter: Option<PaintPlane>,
    /// Skip primitives whose effective opacity is below this threshold (e.g. `0.001`).
    pub min_opacity: f32,
    /// Whether editor-only primitives are eligible hits.
    pub include_editor_only: bool,
    /// Optional cap on the number of hits returned (front-to-back).
    pub max_hits: Option<usize>,
}

impl Default for HitTestOptions {
    fn default() -> Self {
        Self {
            point_tolerance_px: 0.0,
            plane_filter: None,
            min_opacity: 0.0,
            include_editor_only: true,
            max_hits: None,
        }
    }
}

/// Marquee selection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarqueeMode {
    /// Matches any primitive whose geometry touches or intersects the marquee rectangle.
    #[default]
    Touch,
    /// Matches only primitives completely enclosed inside the marquee rectangle.
    Contain,
}

/// Exact local-space geometry representation used for transform-aware hit testing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "shape", rename_all = "camelCase")]
pub enum HitShape {
    /// Filled rectangle (e.g., `FillRect`, `DrawImage`, `DrawText` box, `Annotation`).
    Rect { rect: RectPx },
    /// Stroked rectangle outline with stroke width.
    StrokedRect { rect: RectPx, half_width: f64 },
    /// Axis-aligned local ellipse (filled and/or stroked).
    Ellipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        filled: bool,
        stroke_half_width: f64,
    },
    /// Line segment with half stroke thickness.
    LineSegment {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        half_width: f64,
    },
    /// Flattened closed/open polygon contours with fill rule (`FillPath`, `DrawGlyphOutline`).
    FilledPath {
        contours: Vec<Vec<(f64, f64)>>,
        fill_rule: FillRule,
        local_aabb: Aabb2D,
    },
    /// Flattened polyline contours with stroke half-width (`StrokePath`).
    StrokedPath {
        contours: Vec<Vec<(f64, f64)>>,
        half_width: f64,
        local_aabb: Aabb2D,
    },
}

impl HitShape {
    /// Tight local-space AABB of this geometric shape.
    pub fn local_aabb(&self) -> Aabb2D {
        match self {
            Self::Rect { rect } => Aabb2D::from_rect(*rect),
            Self::StrokedRect { rect, half_width } => {
                Aabb2D::from_rect(*rect).expand(half_width.max(0.0))
            }
            Self::Ellipse {
                cx,
                cy,
                rx,
                ry,
                stroke_half_width,
                ..
            } => {
                let pad = stroke_half_width.max(0.0);
                Aabb2D::new(cx - rx - pad, cy - ry - pad, cx + rx + pad, cy + ry + pad)
            }
            Self::LineSegment {
                x1,
                y1,
                x2,
                y2,
                half_width,
            } => {
                let pad = half_width.max(0.0);
                Aabb2D::new(
                    x1.min(*x2) - pad,
                    y1.min(*y2) - pad,
                    x1.max(*x2) + pad,
                    y1.max(*y2) + pad,
                )
            }
            Self::FilledPath { local_aabb, .. } => *local_aabb,
            Self::StrokedPath {
                local_aabb,
                half_width,
                ..
            } => local_aabb.expand(half_width.max(0.0)),
        }
    }

    /// Tight conservative world-space AABB under affine transform `world_transform`.
    pub fn world_aabb(&self, world_transform: &Transform2D) -> Aabb2D {
        match self {
            Self::FilledPath { contours, .. } => {
                let mut aabb = Aabb2D::EMPTY;
                for c in contours {
                    for &(px, py) in c {
                        let (wx, wy) = world_transform.transform_point(px, py);
                        aabb = aabb.include_point(wx, wy);
                    }
                }
                if aabb.is_empty() {
                    self.local_aabb().transform(world_transform)
                } else {
                    aabb
                }
            }
            Self::StrokedPath {
                contours,
                half_width,
                ..
            } => {
                let scale = transform_max_scale(world_transform);
                let pad = half_width.max(0.0) * scale;
                let mut aabb = Aabb2D::EMPTY;
                for c in contours {
                    for &(px, py) in c {
                        let (wx, wy) = world_transform.transform_point(px, py);
                        aabb = aabb.include_point(wx, wy);
                    }
                }
                if aabb.is_empty() {
                    self.local_aabb().transform(world_transform)
                } else {
                    aabb.expand(pad)
                }
            }
            Self::LineSegment {
                x1,
                y1,
                x2,
                y2,
                half_width,
            } => {
                let (wx1, wy1) = world_transform.transform_point(*x1, *y1);
                let (wx2, wy2) = world_transform.transform_point(*x2, *y2);
                let scale = transform_max_scale(world_transform);
                let pad = half_width.max(0.0) * scale;
                Aabb2D::from_point(wx1, wy1)
                    .include_point(wx2, wy2)
                    .expand(pad)
            }
            _ => self.local_aabb().transform(world_transform),
        }
    }

    /// Exact local-space point containment test with local-space tolerance `tol`.
    pub fn contains_local_point(&self, lx: f64, ly: f64, tol: f64) -> bool {
        let t = tol.max(0.0);
        match self {
            Self::Rect { rect } => Aabb2D::from_rect(*rect).expand(t).contains_point(lx, ly),
            Self::StrokedRect { rect, half_width } => {
                let pad = half_width.max(0.0) + t;
                let outer = Aabb2D::from_rect(*rect).expand(pad);
                if !outer.contains_point(lx, ly) {
                    return false;
                }
                let inner_w = rect.width - 2.0 * pad;
                let inner_h = rect.height - 2.0 * pad;
                if inner_w > 0.0 && inner_h > 0.0 {
                    let inner = Aabb2D::new(
                        rect.x + pad,
                        rect.y + pad,
                        rect.x + rect.width - pad,
                        rect.y + rect.height - pad,
                    );
                    !inner.contains_point(lx, ly)
                } else {
                    true
                }
            }
            Self::Ellipse {
                cx,
                cy,
                rx,
                ry,
                filled,
                stroke_half_width,
            } => {
                if *rx <= GEOM_EPS || *ry <= GEOM_EPS {
                    return false;
                }
                let dx = lx - cx;
                let dy = ly - cy;
                let pad = stroke_half_width.max(0.0) + t;
                let outer_rx = rx + pad;
                let outer_ry = ry + pad;
                let outer_norm =
                    (dx * dx) / (outer_rx * outer_rx) + (dy * dy) / (outer_ry * outer_ry);
                if outer_norm > 1.0 + 1e-9 {
                    return false;
                }
                if *filled {
                    return true;
                }
                let inner_rx = (rx - pad).max(0.0);
                let inner_ry = (ry - pad).max(0.0);
                if inner_rx <= GEOM_EPS || inner_ry <= GEOM_EPS {
                    return true;
                }
                let inner_norm =
                    (dx * dx) / (inner_rx * inner_rx) + (dy * dy) / (inner_ry * inner_ry);
                inner_norm >= 1.0 - 1e-9
            }
            Self::LineSegment {
                x1,
                y1,
                x2,
                y2,
                half_width,
            } => {
                let r = half_width.max(0.0) + t;
                point_to_segment_dist_sq((lx, ly), (*x1, *y1), (*x2, *y2)) <= r * r + 1e-12
            }
            Self::FilledPath {
                contours,
                fill_rule,
                local_aabb,
            } => {
                if !local_aabb.expand(t).contains_point(lx, ly) {
                    return false;
                }
                if point_in_contours(lx, ly, contours, *fill_rule) {
                    return true;
                }
                if t > GEOM_EPS {
                    let t_sq = t * t;
                    return min_dist_sq_to_contours((lx, ly), contours) <= t_sq + 1e-12;
                }
                false
            }
            Self::StrokedPath {
                contours,
                half_width,
                local_aabb,
            } => {
                let r = half_width.max(0.0) + t;
                if !local_aabb.expand(r).contains_point(lx, ly) {
                    return false;
                }
                min_dist_sq_to_contours((lx, ly), contours) <= r * r + 1e-12
            }
        }
    }

    /// Extract a representative convex/polygon boundary in world space for exact marquee SAT tests.
    fn world_sample_polygons(&self, m: &Transform2D) -> Vec<Vec<(f64, f64)>> {
        match self {
            Self::Rect { .. } | Self::StrokedRect { .. } => {
                let aabb = self.local_aabb();
                let corners = aabb.corners();
                vec![
                    corners
                        .iter()
                        .map(|&(px, py)| m.transform_point(px, py))
                        .collect(),
                ]
            }
            Self::Ellipse {
                cx,
                cy,
                rx,
                ry,
                stroke_half_width,
                ..
            } => {
                let erx = rx + stroke_half_width.max(0.0);
                let ery = ry + stroke_half_width.max(0.0);
                const N: usize = 16;
                let mut pts = Vec::with_capacity(N);
                for i in 0..N {
                    let angle = (i as f64) * std::f64::consts::TAU / (N as f64);
                    let lx = cx + erx * angle.cos();
                    let ly = cy + ery * angle.sin();
                    pts.push(m.transform_point(lx, ly));
                }
                vec![pts]
            }
            Self::LineSegment {
                x1,
                y1,
                x2,
                y2,
                half_width,
            } => {
                let dx = x2 - x1;
                let dy = y2 - y1;
                let len = dx.hypot(dy);
                let hw = half_width.max(0.0);
                if len <= GEOM_EPS || hw <= GEOM_EPS {
                    vec![vec![
                        m.transform_point(*x1, *y1),
                        m.transform_point(*x2, *y2),
                    ]]
                } else {
                    let nx = (-dy / len) * hw;
                    let ny = (dx / len) * hw;
                    let quad = [
                        (x1 + nx, y1 + ny),
                        (x2 + nx, y2 + ny),
                        (x2 - nx, y2 - ny),
                        (x1 - nx, y1 - ny),
                    ];
                    vec![
                        quad.iter()
                            .map(|&(px, py)| m.transform_point(px, py))
                            .collect(),
                    ]
                }
            }
            Self::FilledPath { contours, .. } | Self::StrokedPath { contours, .. } => contours
                .iter()
                .filter(|c| !c.is_empty())
                .map(|c| {
                    c.iter()
                        .map(|&(px, py)| m.transform_point(px, py))
                        .collect()
                })
                .collect(),
        }
    }
}

/// Cached ancestor record attached to each [`BvhPrimitive`] so point hit-tests can immediately
/// return exact local coordinates at every level of the scene hierarchy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AncestorInfo {
    pub key: NodeKey,
    pub world_transform: Transform2D,
    pub inv_world_transform: Option<Transform2D>,
    pub semantic_role: Option<SemanticRole>,
    pub semantic_id: Option<String>,
}

/// Active clip record along a primitive's ancestor + leaf stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipEntry {
    pub shape: ClipShape,
    pub inv_world_transform: Option<Transform2D>,
}

/// Single indexed leaf paint primitive stored inside [`SpatialBvh`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BvhPrimitive {
    pub node_key: NodeKey,
    pub command_index: usize,
    pub plane: PaintPlane,
    pub paint_order: u64,
    pub z_order: i32,
    pub world_aabb: Aabb2D,
    pub local_aabb: Aabb2D,
    pub centroid: (f64, f64),
    pub world_transform: Transform2D,
    pub inv_world_transform: Option<Transform2D>,
    pub world_clip: Option<RectPx>,
    pub clip_chain: Vec<ClipEntry>,
    pub effective_opacity: f32,
    pub editor_only: bool,
    pub semantic_role: Option<SemanticRole>,
    pub semantic_id: Option<String>,
    /// Optional world-space text baseline Y (populated for `DrawText` for editor snapping).
    pub text_baseline_y: Option<f64>,
    /// Ancestors ordered from root down to this primitive's leaf node.
    pub ancestors: Vec<AncestorInfo>,
    pub exact_shape: HitShape,
}

impl BvhPrimitive {
    /// Deterministic paint-order sort key (higher = closer to viewer / painted later).
    #[inline]
    pub fn z_rank(&self) -> (u8, u64, usize) {
        (self.plane as u8, self.paint_order, self.command_index)
    }

    fn passes_filters(&self, opts: &HitTestOptions) -> bool {
        if let Some(pf) = opts.plane_filter
            && self.plane != pf
        {
            return false;
        }
        if !opts.include_editor_only && self.editor_only {
            return false;
        }
        if self.effective_opacity < opts.min_opacity {
            return false;
        }
        true
    }

    fn passes_clip_point(&self, wx: f64, wy: f64) -> bool {
        if let Some(wc) = self.world_clip
            && !Aabb2D::from_rect(wc).contains_point(wx, wy)
        {
            return false;
        }
        for clip in &self.clip_chain {
            let Some(inv) = clip.inv_world_transform else {
                return false;
            };
            let (lx, ly) = inv.transform_point(wx, wy);
            if !point_in_clip_shape(&clip.shape, lx, ly) {
                return false;
            }
        }
        true
    }

    /// Test whether world-space point `(wx, wy)` hits this primitive under `opts`.
    /// Returns the exact local coordinates `(lx, ly)` when hit.
    pub fn test_point(&self, wx: f64, wy: f64, opts: &HitTestOptions) -> Option<(f64, f64)> {
        if !self.passes_filters(opts) {
            return None;
        }
        if !self
            .world_aabb
            .expand(opts.point_tolerance_px)
            .contains_point(wx, wy)
        {
            return None;
        }
        if !self.passes_clip_point(wx, wy) {
            return None;
        }
        let inv = self.inv_world_transform?;
        let (lx, ly) = inv.transform_point(wx, wy);
        let local_tol = if opts.point_tolerance_px > 0.0 {
            opts.point_tolerance_px * transform_max_scale(&inv)
        } else {
            0.0
        };
        if self.exact_shape.contains_local_point(lx, ly, local_tol) {
            Some((lx, ly))
        } else {
            None
        }
    }

    /// Test marquee rectangle inclusion in [`MarqueeMode::Touch`] or [`MarqueeMode::Contain`].
    pub fn test_marquee(&self, marquee: Aabb2D, mode: MarqueeMode, opts: &HitTestOptions) -> bool {
        if marquee.is_empty() || !self.passes_filters(opts) {
            return false;
        }
        if !self.world_aabb.intersects(marquee) {
            return false;
        }
        let polys = self
            .exact_shape
            .world_sample_polygons(&self.world_transform);
        if polys.is_empty() {
            return match mode {
                MarqueeMode::Touch => self.world_aabb.intersects(marquee),
                MarqueeMode::Contain => marquee.contains_aabb(self.world_aabb),
            };
        }
        match mode {
            MarqueeMode::Contain => {
                // Every transformed vertex of the primitive must lie inside the marquee,
                // and its clipped world AABB must also be contained.
                if !marquee.contains_aabb(self.world_aabb) {
                    return false;
                }
                polys
                    .iter()
                    .all(|poly| poly.iter().all(|&(px, py)| marquee.contains_point(px, py)))
            }
            MarqueeMode::Touch => {
                // If active world clip exists, clip the marquee against it first.
                let query_box = match self.world_clip {
                    Some(wc) => marquee.intersect(Aabb2D::from_rect(wc)),
                    None => marquee,
                };
                if query_box.is_empty() {
                    return false;
                }
                let is_stroked = matches!(
                    self.exact_shape,
                    HitShape::StrokedRect { .. }
                        | HitShape::LineSegment { .. }
                        | HitShape::StrokedPath { .. }
                );
                if is_stroked {
                    polys
                        .iter()
                        .any(|poly| polyline_intersects_aabb(poly, query_box))
                } else {
                    polys
                        .iter()
                        .any(|poly| polygon_intersects_aabb(poly, query_box))
                }
            }
        }
    }

    /// Compute tight Euclidean distance from `(wx, wy)` to this primitive and the closest world point.
    pub fn distance_to_point(&self, wx: f64, wy: f64) -> (f64, (f64, f64)) {
        if let Some(inv) = self.inv_world_transform {
            let (lx, ly) = inv.transform_point(wx, wy);
            if self.exact_shape.contains_local_point(lx, ly, 0.0) && self.passes_clip_point(wx, wy)
            {
                return (0.0, (wx, wy));
            }
        }
        // Closest point on transformed OBB or world polygons.
        let polys = self
            .exact_shape
            .world_sample_polygons(&self.world_transform);
        let mut best_sq = f64::INFINITY;
        let mut best_pt = (
            wx.clamp(self.world_aabb.min_x, self.world_aabb.max_x),
            wy.clamp(self.world_aabb.min_y, self.world_aabb.max_y),
        );

        for poly in &polys {
            if poly.len() == 1 {
                let p = poly[0];
                let dsq = (wx - p.0).powi(2) + (wy - p.1).powi(2);
                if dsq < best_sq {
                    best_sq = dsq;
                    best_pt = p;
                }
            } else if poly.len() >= 2 {
                let closed = !matches!(self.exact_shape, HitShape::StrokedPath { .. });
                let seg_count = if closed { poly.len() } else { poly.len() - 1 };
                for i in 0..seg_count {
                    let a = poly[i];
                    let b = poly[(i + 1) % poly.len()];
                    let (dsq, cp) = closest_point_on_segment((wx, wy), a, b);
                    if dsq < best_sq {
                        best_sq = dsq;
                        best_pt = cp;
                    }
                }
            }
        }

        if !best_sq.is_finite() {
            best_sq = self.world_aabb.distance_sq_to_point(wx, wy);
        }
        (best_sq.sqrt(), best_pt)
    }

    fn build_ancestor_hits(&self, wx: f64, wy: f64) -> Vec<AncestorHit> {
        // Ordered from leaf upward to root for ergonomic hit-stack traversal.
        self.ancestors
            .iter()
            .rev()
            .map(|a| {
                let local_point = a.inv_world_transform.map(|inv| inv.transform_point(wx, wy));
                AncestorHit {
                    key: a.key,
                    local_point,
                    world_transform: a.world_transform,
                    semantic_role: a.semantic_role,
                    semantic_id: a.semantic_id.clone(),
                }
            })
            .collect()
    }
}

/// One level in the ancestor hit stack returned by [`SpatialBvh::hit_test_point`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AncestorHit {
    pub key: NodeKey,
    /// Exact inverse-transformed local coordinate `(lx, ly)` in this ancestor's coordinate frame.
    pub local_point: Option<(f64, f64)>,
    pub world_transform: Transform2D,
    pub semantic_role: Option<SemanticRole>,
    pub semantic_id: Option<String>,
}

/// Single hit entry returned by point hit-testing, ordered front-to-back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HitEntry {
    pub node_key: NodeKey,
    pub command_index: usize,
    pub plane: PaintPlane,
    pub paint_order: u64,
    pub world_point: (f64, f64),
    pub local_point: (f64, f64),
    pub world_aabb: Aabb2D,
    pub local_aabb: Aabb2D,
    pub semantic_role: Option<SemanticRole>,
    pub semantic_id: Option<String>,
    /// Ancestor chain ordered from the hit leaf upward to the root, each with its exact
    /// inverse-transformed local coordinates.
    pub ancestor_stack: Vec<AncestorHit>,
}

/// Full result of [`SpatialBvh::hit_test_point`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PointHitResult {
    pub query_point: (f64, f64),
    /// Front-to-back z-ordered hits (index `0` is the topmost visual hit).
    pub hits: Vec<HitEntry>,
    /// Number of BVH nodes visited during traversal.
    pub visited_nodes: usize,
    /// Number of primitive intersection tests executed.
    pub tested_primitives: usize,
}

impl PointHitResult {
    pub fn topmost(&self) -> Option<&HitEntry> {
        self.hits.first()
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    pub fn len(&self) -> usize {
        self.hits.len()
    }
}

/// Single hit entry returned by [`SpatialBvh::query_marquee`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarqueeHit {
    pub node_key: NodeKey,
    pub command_index: usize,
    pub plane: PaintPlane,
    pub paint_order: u64,
    pub world_aabb: Aabb2D,
    pub semantic_role: Option<SemanticRole>,
    pub semantic_id: Option<String>,
}

/// Single result returned by [`SpatialBvh::find_nearest_elements`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NearestHit {
    pub node_key: NodeKey,
    pub command_index: usize,
    pub plane: PaintPlane,
    pub paint_order: u64,
    pub distance_px: f64,
    pub closest_point: (f64, f64),
    pub world_aabb: Aabb2D,
    pub semantic_role: Option<SemanticRole>,
    pub semantic_id: Option<String>,
}

/// Kind of interactive editor snap alignment guide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnapGuideKind {
    LeftEdge,
    RightEdge,
    CenterX,
    TopEdge,
    BottomEdge,
    CenterY,
    Corner,
    Baseline,
}

/// Options controlling interactive editor snapping in [`SpatialBvh::snap_point_to_guides`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapQueryOptions {
    pub snap_edges: bool,
    pub snap_centers: bool,
    pub snap_corners: bool,
    pub snap_baselines: bool,
    /// Optional node to exclude from snapping (e.g. the element currently being dragged).
    pub exclude_node: Option<NodeKey>,
}

impl Default for SnapQueryOptions {
    fn default() -> Self {
        Self {
            snap_edges: true,
            snap_centers: true,
            snap_corners: true,
            snap_baselines: true,
            exclude_node: None,
        }
    }
}

/// Snap target anchor matched on a nearby element.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapTarget {
    pub node_key: NodeKey,
    pub kind: SnapGuideKind,
    pub target_x: Option<f64>,
    pub target_y: Option<f64>,
    pub distance_px: f64,
}

/// Visual alignment guide segment returned for interactive editor overlay rendering.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapGuideLine {
    pub kind: SnapGuideKind,
    pub source_node: NodeKey,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

/// Result of [`SpatialBvh::snap_point_to_guides`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapResult {
    pub original: (f64, f64),
    pub snapped: (f64, f64),
    pub snapped_x: bool,
    pub snapped_y: bool,
    pub targets: Vec<SnapTarget>,
    pub guide_lines: Vec<SnapGuideLine>,
}

/// Compact BVH node kind stored in a flat contiguous `Vec<BvhNode>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BvhNodeKind {
    Interior {
        left: u32,
        right: u32,
        split_axis: u8,
    },
    Leaf {
        first_prim: u32,
        prim_count: u32,
    },
}

/// Single node inside the flat SAH binary BVH.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BvhNode {
    pub bounds: Aabb2D,
    pub kind: BvhNodeKind,
}

/// Construction and quality telemetry for a [`SpatialBvh`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BvhStats {
    pub node_count: usize,
    pub interior_count: usize,
    pub leaf_count: usize,
    pub primitive_count: usize,
    pub max_depth: usize,
    pub avg_leaf_size: f64,
    pub sah_cost: f64,
    pub total_half_perimeter: f64,
}

/// Surface-Area-Heuristic (SAH) 2D Bounding Volume Hierarchy for transform-aware spatial queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpatialBvh {
    nodes: Vec<BvhNode>,
    prim_indices: Vec<usize>,
    primitives: Vec<BvhPrimitive>,
    config: BvhBuildConfig,
    stats: BvhStats,
}

impl SpatialBvh {
    /// Build a SAH-optimized 2D BVH directly from a [`RetainedSceneGraph`].
    pub fn build_from_graph(graph: &RetainedSceneGraph, config: BvhBuildConfig) -> Self {
        let mut primitives = Vec::new();
        let page_clip = graph.page_bounds();

        for plane in PaintPlane::ALL {
            let pk = graph.plane_root(plane);
            let mut ancestors = Vec::new();
            let mut clip_chain = Vec::new();
            collect_graph_primitives(
                graph,
                pk,
                plane,
                Transform2D::identity(),
                page_clip,
                1.0,
                false,
                &mut ancestors,
                &mut clip_chain,
                &config,
                &mut primitives,
            );
        }

        Self::build_from_primitives(primitives, config)
    }

    /// Convenience builder from a raw Paint IR v2 [`SceneLayerTree`].
    pub fn build_from_scene_tree(tree: &SceneLayerTree, config: BvhBuildConfig) -> Self {
        let graph = RetainedSceneGraph::from_scene_tree(tree);
        Self::build_from_graph(&graph, config)
    }

    /// Build a SAH-optimized 2D BVH from an explicit list of [`BvhPrimitive`]s.
    pub fn build_from_primitives(primitives: Vec<BvhPrimitive>, config: BvhBuildConfig) -> Self {
        let prim_count = primitives.len();
        let mut prim_indices: Vec<usize> = (0..prim_count).collect();
        let mut nodes = Vec::with_capacity(prim_count.saturating_mul(2).max(1));

        if prim_count > 0 {
            let mut builder = SahBuilder {
                primitives: &primitives,
                prim_indices: &mut prim_indices,
                nodes: &mut nodes,
                config: BvhBuildConfig {
                    max_leaf_size: config.max_leaf_size.max(1),
                    sah_bins: config.sah_bins.clamp(2, 64),
                    traversal_cost: config.traversal_cost.max(0.01),
                    intersection_cost: config.intersection_cost.max(0.01),
                    ..config
                },
            };
            builder.build_range(0, prim_count);
        }

        let stats = compute_bvh_stats(&nodes, &primitives, &config);
        Self {
            nodes,
            prim_indices,
            primitives,
            config,
            stats,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.primitives.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.primitives.len()
    }

    #[inline]
    pub fn stats(&self) -> BvhStats {
        self.stats
    }

    #[inline]
    pub fn config(&self) -> BvhBuildConfig {
        self.config
    }

    #[inline]
    pub fn nodes(&self) -> &[BvhNode] {
        &self.nodes
    }

    #[inline]
    pub fn primitives(&self) -> &[BvhPrimitive] {
        &self.primitives
    }

    #[inline]
    pub fn root_bounds(&self) -> Aabb2D {
        self.nodes.first().map_or(Aabb2D::EMPTY, |n| n.bounds)
    }

    /// `O(log N)` BVH-accelerated point hit-test returning the full z-ordered (front-to-back)
    /// ancestor hit stack with exact inverse-transformed local coordinates.
    pub fn hit_test_point(&self, x: f64, y: f64, opts: &HitTestOptions) -> PointHitResult {
        let mut result = PointHitResult {
            query_point: (x, y),
            hits: Vec::new(),
            visited_nodes: 0,
            tested_primitives: 0,
        };
        if self.nodes.is_empty() || !x.is_finite() || !y.is_finite() {
            return result;
        }

        let tol = opts.point_tolerance_px.max(0.0);
        let mut stack: Vec<u32> = Vec::with_capacity(64);
        stack.push(0);

        while let Some(node_idx) = stack.pop() {
            let node = self.nodes[node_idx as usize];
            result.visited_nodes += 1;
            if !node.bounds.expand(tol).contains_point(x, y) {
                continue;
            }
            match node.kind {
                BvhNodeKind::Interior { left, right, .. } => {
                    stack.push(right);
                    stack.push(left);
                }
                BvhNodeKind::Leaf {
                    first_prim,
                    prim_count,
                } => {
                    let start = first_prim as usize;
                    let end = start + prim_count as usize;
                    for &pidx in &self.prim_indices[start..end] {
                        result.tested_primitives += 1;
                        let prim = &self.primitives[pidx];
                        if let Some(local_point) = prim.test_point(x, y, opts) {
                            result.hits.push(HitEntry {
                                node_key: prim.node_key,
                                command_index: prim.command_index,
                                plane: prim.plane,
                                paint_order: prim.paint_order,
                                world_point: (x, y),
                                local_point,
                                world_aabb: prim.world_aabb,
                                local_aabb: prim.local_aabb,
                                semantic_role: prim.semantic_role,
                                semantic_id: prim.semantic_id.clone(),
                                ancestor_stack: prim.build_ancestor_hits(x, y),
                            });
                        }
                    }
                }
            }
        }

        // Strict deterministic front-to-back z-ordering.
        result.hits.sort_by(|a, b| {
            (b.plane as u8, b.paint_order, b.command_index, b.node_key).cmp(&(
                a.plane as u8,
                a.paint_order,
                a.command_index,
                a.node_key,
            ))
        });

        if let Some(limit) = opts.max_hits {
            result.hits.truncate(limit);
        }

        result
    }

    /// Convenience helper returning the topmost (front-most) visual hit at `(x, y)`.
    pub fn hit_test_topmost(&self, x: f64, y: f64, opts: &HitTestOptions) -> Option<HitEntry> {
        let mut res = self.hit_test_point(x, y, opts);
        if res.hits.is_empty() {
            None
        } else {
            Some(res.hits.swap_remove(0))
        }
    }

    /// Exact `O(N)` brute-force point hit-test reference over all indexed primitives (for testing
    /// and parity verification).
    pub fn hit_test_brute_force(&self, x: f64, y: f64, opts: &HitTestOptions) -> PointHitResult {
        let mut result = PointHitResult {
            query_point: (x, y),
            hits: Vec::new(),
            visited_nodes: 0,
            tested_primitives: self.primitives.len(),
        };
        if !x.is_finite() || !y.is_finite() {
            return result;
        }
        for prim in &self.primitives {
            if let Some(local_point) = prim.test_point(x, y, opts) {
                result.hits.push(HitEntry {
                    node_key: prim.node_key,
                    command_index: prim.command_index,
                    plane: prim.plane,
                    paint_order: prim.paint_order,
                    world_point: (x, y),
                    local_point,
                    world_aabb: prim.world_aabb,
                    local_aabb: prim.local_aabb,
                    semantic_role: prim.semantic_role,
                    semantic_id: prim.semantic_id.clone(),
                    ancestor_stack: prim.build_ancestor_hits(x, y),
                });
            }
        }
        result.hits.sort_by(|a, b| {
            (b.plane as u8, b.paint_order, b.command_index, b.node_key).cmp(&(
                a.plane as u8,
                a.paint_order,
                a.command_index,
                a.node_key,
            ))
        });
        if let Some(limit) = opts.max_hits {
            result.hits.truncate(limit);
        }
        result
    }

    /// `O(log N + K)` BVH marquee rectangle selection query supporting [`MarqueeMode::Touch`] and
    /// [`MarqueeMode::Contain`], returning matches in deterministic front-to-back z-order.
    pub fn query_marquee(
        &self,
        rect: RectPx,
        mode: MarqueeMode,
        opts: &HitTestOptions,
    ) -> Vec<MarqueeHit> {
        let marquee = Aabb2D::from_rect(rect);
        if self.nodes.is_empty() || marquee.is_empty() {
            return Vec::new();
        }

        let mut hits = Vec::new();
        let mut stack = vec![0u32];
        while let Some(node_idx) = stack.pop() {
            let node = self.nodes[node_idx as usize];
            if !node.bounds.intersects(marquee) {
                continue;
            }
            match node.kind {
                BvhNodeKind::Interior { left, right, .. } => {
                    stack.push(right);
                    stack.push(left);
                }
                BvhNodeKind::Leaf {
                    first_prim,
                    prim_count,
                } => {
                    let start = first_prim as usize;
                    let end = start + prim_count as usize;
                    for &pidx in &self.prim_indices[start..end] {
                        let prim = &self.primitives[pidx];
                        if prim.test_marquee(marquee, mode, opts) {
                            hits.push(MarqueeHit {
                                node_key: prim.node_key,
                                command_index: prim.command_index,
                                plane: prim.plane,
                                paint_order: prim.paint_order,
                                world_aabb: prim.world_aabb,
                                semantic_role: prim.semantic_role,
                                semantic_id: prim.semantic_id.clone(),
                            });
                        }
                    }
                }
            }
        }

        hits.sort_by(|a, b| {
            (b.plane as u8, b.paint_order, b.command_index, b.node_key).cmp(&(
                a.plane as u8,
                a.paint_order,
                a.command_index,
                a.node_key,
            ))
        });
        if let Some(limit) = opts.max_hits {
            hits.truncate(limit);
        }
        hits
    }

    /// Exact `O(N)` brute-force marquee query reference (for testing & parity verification).
    pub fn query_marquee_brute_force(
        &self,
        rect: RectPx,
        mode: MarqueeMode,
        opts: &HitTestOptions,
    ) -> Vec<MarqueeHit> {
        let marquee = Aabb2D::from_rect(rect);
        if marquee.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<MarqueeHit> = self
            .primitives
            .iter()
            .filter(|prim| prim.test_marquee(marquee, mode, opts))
            .map(|prim| MarqueeHit {
                node_key: prim.node_key,
                command_index: prim.command_index,
                plane: prim.plane,
                paint_order: prim.paint_order,
                world_aabb: prim.world_aabb,
                semantic_role: prim.semantic_role,
                semantic_id: prim.semantic_id.clone(),
            })
            .collect();
        hits.sort_by(|a, b| {
            (b.plane as u8, b.paint_order, b.command_index, b.node_key).cmp(&(
                a.plane as u8,
                a.paint_order,
                a.command_index,
                a.node_key,
            ))
        });
        if let Some(limit) = opts.max_hits {
            hits.truncate(limit);
        }
        hits
    }

    /// Best-first `O(log N)` k-nearest element query within `max_dist_px` of world point `(x, y)`.
    pub fn find_nearest_elements(
        &self,
        x: f64,
        y: f64,
        k: usize,
        max_dist_px: f64,
    ) -> Vec<NearestHit> {
        if self.nodes.is_empty() || k == 0 || !x.is_finite() || !y.is_finite() {
            return Vec::new();
        }
        let max_d = if max_dist_px.is_finite() && max_dist_px >= 0.0 {
            max_dist_px
        } else {
            f64::INFINITY
        };
        let mut cutoff_sq = if max_d.is_finite() {
            max_d * max_d
        } else {
            f64::INFINITY
        };

        let mut heap: BinaryHeap<BvhQueueItem> = BinaryHeap::new();
        let root_d_sq = self.nodes[0].bounds.distance_sq_to_point(x, y);
        if root_d_sq <= cutoff_sq {
            heap.push(BvhQueueItem {
                dist_sq: root_d_sq,
                node_idx: 0,
            });
        }

        let mut best: Vec<NearestHit> = Vec::with_capacity(k + 1);

        while let Some(item) = heap.pop() {
            if item.dist_sq > cutoff_sq + GEOM_EPS {
                break;
            }
            let node = self.nodes[item.node_idx as usize];
            match node.kind {
                BvhNodeKind::Interior { left, right, .. } => {
                    for child in [left, right] {
                        let d_sq = self.nodes[child as usize].bounds.distance_sq_to_point(x, y);
                        if d_sq <= cutoff_sq + GEOM_EPS {
                            heap.push(BvhQueueItem {
                                dist_sq: d_sq,
                                node_idx: child,
                            });
                        }
                    }
                }
                BvhNodeKind::Leaf {
                    first_prim,
                    prim_count,
                } => {
                    let start = first_prim as usize;
                    let end = start + prim_count as usize;
                    for &pidx in &self.prim_indices[start..end] {
                        let prim = &self.primitives[pidx];
                        let lb_sq = prim.world_aabb.distance_sq_to_point(x, y);
                        if lb_sq > cutoff_sq + GEOM_EPS {
                            continue;
                        }
                        let (dist, closest_point) = prim.distance_to_point(x, y);
                        if dist <= max_d + GEOM_EPS {
                            best.push(NearestHit {
                                node_key: prim.node_key,
                                command_index: prim.command_index,
                                plane: prim.plane,
                                paint_order: prim.paint_order,
                                distance_px: dist,
                                closest_point,
                                world_aabb: prim.world_aabb,
                                semantic_role: prim.semantic_role,
                                semantic_id: prim.semantic_id.clone(),
                            });
                            best.sort_by(cmp_nearest_hits);
                            if best.len() > k {
                                best.truncate(k);
                            }
                            if best.len() == k {
                                let kth = best[k - 1].distance_px;
                                cutoff_sq = cutoff_sq.min(kth * kth);
                            }
                        }
                    }
                }
            }
        }

        best.sort_by(cmp_nearest_hits);
        best.truncate(k);
        best
    }

    /// Interactive editor magnetic snapping of pointer `(x, y)` to nearby element edges, centers,
    /// corners, and text baselines within `snap_radius_px`.
    pub fn snap_point_to_guides(
        &self,
        x: f64,
        y: f64,
        snap_radius_px: f64,
        opts: &SnapQueryOptions,
    ) -> SnapResult {
        let mut res = SnapResult {
            original: (x, y),
            snapped: (x, y),
            snapped_x: false,
            snapped_y: false,
            targets: Vec::new(),
            guide_lines: Vec::new(),
        };
        if self.nodes.is_empty()
            || !x.is_finite()
            || !y.is_finite()
            || !snap_radius_px.is_finite()
            || snap_radius_px <= 0.0
        {
            return res;
        }

        let search_box = Aabb2D::new(
            x - snap_radius_px,
            y - snap_radius_px,
            x + snap_radius_px,
            y + snap_radius_px,
        );

        let mut candidates = Vec::new();
        let mut stack = vec![0u32];
        while let Some(node_idx) = stack.pop() {
            let node = self.nodes[node_idx as usize];
            if !node.bounds.intersects(search_box) {
                continue;
            }
            match node.kind {
                BvhNodeKind::Interior { left, right, .. } => {
                    stack.push(right);
                    stack.push(left);
                }
                BvhNodeKind::Leaf {
                    first_prim,
                    prim_count,
                } => {
                    let start = first_prim as usize;
                    let end = start + prim_count as usize;
                    for &pidx in &self.prim_indices[start..end] {
                        let prim = &self.primitives[pidx];
                        if opts.exclude_node == Some(prim.node_key) {
                            continue;
                        }
                        if prim.world_aabb.intersects(search_box) {
                            candidates.push(prim);
                        }
                    }
                }
            }
        }

        // 1. Check direct corner snaps first (snaps both X and Y simultaneously if within radius).
        if opts.snap_corners {
            let mut best_corner: Option<(f64, NodeKey, (f64, f64))> = None;
            for prim in &candidates {
                for corner in prim.world_aabb.corners() {
                    let d = (x - corner.0).hypot(y - corner.1);
                    if d <= snap_radius_px + GEOM_EPS
                        && best_corner.is_none_or(|(bd, _, _)| d < bd - GEOM_EPS)
                    {
                        best_corner = Some((d, prim.node_key, corner));
                    }
                }
            }
            if let Some((dist, nk, (cx, cy))) = best_corner {
                res.snapped = (cx, cy);
                res.snapped_x = true;
                res.snapped_y = true;
                res.targets.push(SnapTarget {
                    node_key: nk,
                    kind: SnapGuideKind::Corner,
                    target_x: Some(cx),
                    target_y: Some(cy),
                    distance_px: dist,
                });
                res.guide_lines.push(SnapGuideLine {
                    kind: SnapGuideKind::Corner,
                    source_node: nk,
                    x1: cx,
                    y1: cy.min(y),
                    x2: cx,
                    y2: cy.max(y),
                });
                res.guide_lines.push(SnapGuideLine {
                    kind: SnapGuideKind::Corner,
                    source_node: nk,
                    x1: cx.min(x),
                    y1: cy,
                    x2: cx.max(x),
                    y2: cy,
                });
                return res;
            }
        }

        // 2. Independent vertical (X) and horizontal (Y) alignment guide snapping.
        let mut best_x: Option<(f64, NodeKey, SnapGuideKind, f64, Aabb2D)> = None;
        let mut best_y: Option<(f64, NodeKey, SnapGuideKind, f64, Aabb2D)> = None;

        for prim in &candidates {
            let b = prim.world_aabb;
            let (cx, cy) = b.center();

            let mut x_cands = Vec::with_capacity(3);
            if opts.snap_edges {
                x_cands.push((SnapGuideKind::LeftEdge, b.min_x));
                x_cands.push((SnapGuideKind::RightEdge, b.max_x));
            }
            if opts.snap_centers {
                x_cands.push((SnapGuideKind::CenterX, cx));
            }
            for (kind, tx) in x_cands {
                let d = (x - tx).abs();
                if d <= snap_radius_px + GEOM_EPS
                    && best_x.is_none_or(|(bd, _, _, _, _)| d < bd - GEOM_EPS)
                {
                    best_x = Some((d, prim.node_key, kind, tx, b));
                }
            }

            let mut y_cands = Vec::with_capacity(4);
            if opts.snap_edges {
                y_cands.push((SnapGuideKind::TopEdge, b.min_y));
                y_cands.push((SnapGuideKind::BottomEdge, b.max_y));
            }
            if opts.snap_centers {
                y_cands.push((SnapGuideKind::CenterY, cy));
            }
            if opts.snap_baselines
                && let Some(by) = prim.text_baseline_y
            {
                y_cands.push((SnapGuideKind::Baseline, by));
            }
            for (kind, ty) in y_cands {
                let d = (y - ty).abs();
                if d <= snap_radius_px + GEOM_EPS
                    && best_y.is_none_or(|(bd, _, _, _, _)| d < bd - GEOM_EPS)
                {
                    best_y = Some((d, prim.node_key, kind, ty, b));
                }
            }
        }

        if let Some((dist, nk, kind, tx, b)) = best_x {
            res.snapped.0 = tx;
            res.snapped_x = true;
            res.targets.push(SnapTarget {
                node_key: nk,
                kind,
                target_x: Some(tx),
                target_y: None,
                distance_px: dist,
            });
            res.guide_lines.push(SnapGuideLine {
                kind,
                source_node: nk,
                x1: tx,
                y1: b.min_y.min(y),
                x2: tx,
                y2: b.max_y.max(y),
            });
        }

        if let Some((dist, nk, kind, ty, b)) = best_y {
            res.snapped.1 = ty;
            res.snapped_y = true;
            res.targets.push(SnapTarget {
                node_key: nk,
                kind,
                target_x: None,
                target_y: Some(ty),
                distance_px: dist,
            });
            res.guide_lines.push(SnapGuideLine {
                kind,
                source_node: nk,
                x1: b.min_x.min(x),
                y1: ty,
                x2: b.max_x.max(x),
                y2: ty,
            });
        }

        res
    }
}

// ============================================================================
// SAH Binned Builder Implementation
// ============================================================================

struct SahBuilder<'a> {
    primitives: &'a [BvhPrimitive],
    prim_indices: &'a mut [usize],
    nodes: &'a mut Vec<BvhNode>,
    config: BvhBuildConfig,
}

#[derive(Clone, Copy)]
struct SahBin {
    bounds: Aabb2D,
    count: usize,
}

impl Default for SahBin {
    fn default() -> Self {
        Self {
            bounds: Aabb2D::EMPTY,
            count: 0,
        }
    }
}

impl<'a> SahBuilder<'a> {
    fn build_range(&mut self, start: usize, end: usize) -> u32 {
        let count = end - start;
        let node_idx = self.nodes.len() as u32;
        self.nodes.push(BvhNode {
            bounds: Aabb2D::EMPTY,
            kind: BvhNodeKind::Leaf {
                first_prim: start as u32,
                prim_count: count as u32,
            },
        });

        let mut node_bounds = Aabb2D::EMPTY;
        let mut centroid_bounds = Aabb2D::EMPTY;
        for &pidx in &self.prim_indices[start..end] {
            let p = &self.primitives[pidx];
            node_bounds = node_bounds.union(p.world_aabb);
            centroid_bounds = centroid_bounds.include_point(p.centroid.0, p.centroid.1);
        }
        self.nodes[node_idx as usize].bounds = node_bounds;

        if count <= self.config.max_leaf_size {
            return node_idx;
        }

        let parent_sa = node_bounds.half_perimeter().max(GEOM_EPS);
        let leaf_cost = (count as f64) * self.config.intersection_cost;
        let num_bins = self.config.sah_bins;

        let mut best_cost = f64::INFINITY;
        let mut best_axis: u8 = 0;
        let mut best_split_pos: f64 = 0.0;
        let mut found_sah_split = false;

        for axis in 0u8..2u8 {
            let (c_min, c_max) = if axis == 0 {
                (centroid_bounds.min_x, centroid_bounds.max_x)
            } else {
                (centroid_bounds.min_y, centroid_bounds.max_y)
            };
            let extent = c_max - c_min;
            if extent <= GEOM_EPS {
                continue;
            }

            let mut bins = vec![SahBin::default(); num_bins];
            let scale = (num_bins as f64) / extent;
            for &pidx in &self.prim_indices[start..end] {
                let p = &self.primitives[pidx];
                let c = if axis == 0 {
                    p.centroid.0
                } else {
                    p.centroid.1
                };
                let b_idx = (((c - c_min) * scale) as usize).min(num_bins - 1);
                bins[b_idx].count += 1;
                bins[b_idx].bounds = bins[b_idx].bounds.union(p.world_aabb);
            }

            // Prefix sweep (left of split s in 1..num_bins).
            let mut left_area = vec![0.0f64; num_bins - 1];
            let mut left_count = vec![0usize; num_bins - 1];
            let mut acc_bounds = Aabb2D::EMPTY;
            let mut acc_count = 0usize;
            for s in 0..(num_bins - 1) {
                acc_count += bins[s].count;
                acc_bounds = acc_bounds.union(bins[s].bounds);
                left_count[s] = acc_count;
                left_area[s] = acc_bounds.half_perimeter();
            }

            // Suffix sweep (right of split s).
            let mut right_bounds = Aabb2D::EMPTY;
            let mut right_count = 0usize;
            for s in (0..(num_bins - 1)).rev() {
                right_count += bins[s + 1].count;
                right_bounds = right_bounds.union(bins[s + 1].bounds);
                if left_count[s] == 0 || right_count == 0 {
                    continue;
                }
                let cost = self.config.traversal_cost
                    + ((left_area[s] * (left_count[s] as f64)
                        + right_bounds.half_perimeter() * (right_count as f64))
                        / parent_sa)
                        * self.config.intersection_cost;
                if cost < best_cost {
                    best_cost = cost;
                    best_axis = axis;
                    best_split_pos = c_min + ((s + 1) as f64) * (extent / (num_bins as f64));
                    found_sah_split = true;
                }
            }
        }

        // Decide whether to stop as leaf or partition.
        let mid = if found_sah_split && best_cost < leaf_cost {
            partition_by_centroid(
                self.primitives,
                &mut self.prim_indices[start..end],
                best_axis,
                best_split_pos,
            ) + start
        } else if count > self.config.max_leaf_size.saturating_mul(2) {
            // Forced median split on longest axis to prevent deep degenerate leaves.
            best_axis = if node_bounds.width() >= node_bounds.height() {
                0
            } else {
                1
            };
            let slice = &mut self.prim_indices[start..end];
            slice.sort_by(|&a, &b| {
                let ca = if best_axis == 0 {
                    self.primitives[a].centroid.0
                } else {
                    self.primitives[a].centroid.1
                };
                let cb = if best_axis == 0 {
                    self.primitives[b].centroid.0
                } else {
                    self.primitives[b].centroid.1
                };
                ca.total_cmp(&cb).then_with(|| a.cmp(&b))
            });
            start + count / 2
        } else {
            return node_idx;
        };

        if mid == start || mid == end {
            return node_idx;
        }

        let left = self.build_range(start, mid);
        let right = self.build_range(mid, end);
        self.nodes[node_idx as usize].kind = BvhNodeKind::Interior {
            left,
            right,
            split_axis: best_axis,
        };
        node_idx
    }
}

fn partition_by_centroid(
    primitives: &[BvhPrimitive],
    indices: &mut [usize],
    axis: u8,
    split_pos: f64,
) -> usize {
    let mut left = 0usize;
    let mut right = indices.len();
    while left < right {
        let p = &primitives[indices[left]];
        let c = if axis == 0 {
            p.centroid.0
        } else {
            p.centroid.1
        };
        if c < split_pos {
            left += 1;
        } else {
            right -= 1;
            indices.swap(left, right);
        }
    }
    left
}

fn compute_bvh_stats(
    nodes: &[BvhNode],
    primitives: &[BvhPrimitive],
    config: &BvhBuildConfig,
) -> BvhStats {
    if nodes.is_empty() {
        return BvhStats::default();
    }
    let root_sa = nodes[0].bounds.half_perimeter().max(GEOM_EPS);
    let mut interior_count = 0usize;
    let mut leaf_count = 0usize;
    let mut leaf_prim_sum = 0usize;
    let mut total_hp = 0.0f64;
    let mut sah_cost = 0.0f64;

    for node in nodes {
        let hp = node.bounds.half_perimeter();
        total_hp += hp;
        let prob = hp / root_sa;
        match node.kind {
            BvhNodeKind::Interior { .. } => {
                interior_count += 1;
                sah_cost += prob * config.traversal_cost;
            }
            BvhNodeKind::Leaf { prim_count, .. } => {
                leaf_count += 1;
                leaf_prim_sum += prim_count as usize;
                sah_cost += prob * (prim_count as f64) * config.intersection_cost;
            }
        }
    }

    let max_depth = compute_bvh_depth(nodes, 0);
    let avg_leaf_size = if leaf_count > 0 {
        (leaf_prim_sum as f64) / (leaf_count as f64)
    } else {
        0.0
    };

    BvhStats {
        node_count: nodes.len(),
        interior_count,
        leaf_count,
        primitive_count: primitives.len(),
        max_depth,
        avg_leaf_size,
        sah_cost,
        total_half_perimeter: total_hp,
    }
}

fn compute_bvh_depth(nodes: &[BvhNode], idx: u32) -> usize {
    match nodes[idx as usize].kind {
        BvhNodeKind::Leaf { .. } => 1,
        BvhNodeKind::Interior { left, right, .. } => {
            1 + compute_bvh_depth(nodes, left).max(compute_bvh_depth(nodes, right))
        }
    }
}

// ============================================================================
// Primitive Extraction From RetainedSceneGraph
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn collect_graph_primitives(
    graph: &RetainedSceneGraph,
    key: NodeKey,
    plane: PaintPlane,
    parent_ctm: Transform2D,
    parent_clip: Option<RectPx>,
    parent_opacity: f32,
    parent_editor_only: bool,
    ancestors: &mut Vec<AncestorInfo>,
    clip_chain: &mut Vec<ClipEntry>,
    config: &BvhBuildConfig,
    out: &mut Vec<BvhPrimitive>,
) {
    let Some(node) = graph.get(key) else {
        return;
    };

    let editor_only = parent_editor_only || node.kind.is_editor_only();
    if !config.include_editor_only && editor_only {
        return;
    }

    let ctm = match node.kind.local_transform() {
        Some(m) => parent_ctm.compose(&m),
        None => parent_ctm,
    };
    let next_clip = intersect_opt_clip_shape(parent_clip, node.kind.local_clip(), &ctm);
    let eff_opacity = (parent_opacity * node.kind.local_opacity()).clamp(0.0, 1.0);

    let pushed_clip = if let Some(clip_shape) = node.kind.local_clip() {
        clip_chain.push(ClipEntry {
            shape: clip_shape.clone(),
            inv_world_transform: ctm.invert(),
        });
        true
    } else {
        false
    };

    let pushed_ancestor = !matches!(
        node.kind,
        RetainedNodeKind::Root | RetainedNodeKind::PlaneRoot { .. }
    );
    if pushed_ancestor {
        ancestors.push(AncestorInfo {
            key,
            world_transform: ctm,
            inv_world_transform: ctm.invert(),
            semantic_role: node.kind.semantic_role(),
            semantic_id: node.kind.semantic_id().map(ToString::to_string),
        });
    }

    if let RetainedNodeKind::Leaf { commands } = &node.kind {
        extract_leaf_primitives(
            key,
            plane,
            node.paint_order,
            node.z_order,
            commands,
            ctm,
            next_clip,
            eff_opacity,
            editor_only,
            ancestors,
            clip_chain,
            config,
            out,
        );
    } else {
        // Visit children in deterministic z-order (matching paint order).
        let mut sorted_children: Vec<(i32, usize, NodeKey)> = node
            .children
            .iter()
            .enumerate()
            .map(|(i, &ck)| {
                let z = graph.get(ck).map_or(0, |c| c.z_order);
                (z, i, ck)
            })
            .collect();
        sorted_children.sort_by_key(|&(z, i, _)| (z, i));

        for (_, _, ck) in sorted_children {
            collect_graph_primitives(
                graph,
                ck,
                plane,
                ctm,
                next_clip,
                eff_opacity,
                editor_only,
                ancestors,
                clip_chain,
                config,
                out,
            );
        }
    }

    if pushed_ancestor {
        ancestors.pop();
    }
    if pushed_clip {
        clip_chain.pop();
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_leaf_primitives(
    node_key: NodeKey,
    plane: PaintPlane,
    paint_order: u64,
    z_order: i32,
    commands: &[PaintCommand],
    base_ctm: Transform2D,
    base_clip: Option<RectPx>,
    base_opacity: f32,
    base_editor_only: bool,
    ancestors: &[AncestorInfo],
    base_clip_chain: &[ClipEntry],
    config: &BvhBuildConfig,
    out: &mut Vec<BvhPrimitive>,
) {
    let mut ctm = base_ctm;
    let mut ctm_stack: Vec<Transform2D> = Vec::new();
    let mut active_clip = base_clip;
    let mut clip_rect_stack: Vec<Option<RectPx>> = Vec::new();
    let mut active_clip_chain: Vec<ClipEntry> = base_clip_chain.to_vec();
    let mut clip_chain_lens: Vec<usize> = Vec::new();
    let mut active_opacity = base_opacity;
    let mut opacity_stack: Vec<f32> = Vec::new();

    let (sem_role, sem_id) = ancestors
        .iter()
        .rev()
        .find_map(|a| {
            if a.semantic_role.is_some() || a.semantic_id.is_some() {
                Some((a.semantic_role, a.semantic_id.clone()))
            } else {
                None
            }
        })
        .unwrap_or((None, None));

    for (cmd_idx, cmd) in commands.iter().enumerate() {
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
                clip_rect_stack.push(active_clip);
                clip_chain_lens.push(active_clip_chain.len());
                active_clip = intersect_opt_clip_shape(active_clip, Some(shape), &ctm);
                active_clip_chain.push(ClipEntry {
                    shape: shape.clone(),
                    inv_world_transform: ctm.invert(),
                });
            }
            PaintCommand::PopClip => {
                if let Some(prev) = clip_rect_stack.pop() {
                    active_clip = prev;
                }
                if let Some(prev_len) = clip_chain_lens.pop() {
                    active_clip_chain.truncate(prev_len);
                }
            }
            PaintCommand::PushOpacity { opacity, .. } => {
                opacity_stack.push(active_opacity);
                active_opacity = (active_opacity * *opacity).clamp(0.0, 1.0);
            }
            PaintCommand::PopOpacity => {
                if let Some(prev) = opacity_stack.pop() {
                    active_opacity = prev;
                }
            }
            _ => {
                let cmd_editor_only = base_editor_only
                    || matches!(
                        cmd,
                        PaintCommand::TextControlMark { .. } | PaintCommand::DebugBox { .. }
                    )
                    || matches!(
                        cmd,
                        PaintCommand::DrawText {
                            editor_only: true,
                            ..
                        }
                    );
                if !config.include_editor_only && cmd_editor_only {
                    continue;
                }

                let Some((exact_shape, prim_ctm, cmd_opacity, text_baseline_y)) =
                    command_to_hit_shape(cmd, &ctm, config.stroke_hit_tolerance_px)
                else {
                    continue;
                };

                let local_aabb = exact_shape.local_aabb();
                if local_aabb.is_empty() || !local_aabb.is_finite() {
                    continue;
                }
                let raw_world = exact_shape.world_aabb(&prim_ctm);
                if raw_world.is_empty() || !raw_world.is_finite() {
                    continue;
                }
                let world_aabb = match active_clip {
                    Some(wc) => raw_world.intersect(Aabb2D::from_rect(wc)),
                    None => raw_world,
                };
                if world_aabb.is_empty() {
                    continue;
                }

                let centroid = world_aabb.center();
                out.push(BvhPrimitive {
                    node_key,
                    command_index: cmd_idx,
                    plane,
                    paint_order,
                    z_order,
                    world_aabb,
                    local_aabb,
                    centroid,
                    world_transform: prim_ctm,
                    inv_world_transform: prim_ctm.invert(),
                    world_clip: active_clip,
                    clip_chain: active_clip_chain.clone(),
                    effective_opacity: (active_opacity * cmd_opacity).clamp(0.0, 1.0),
                    editor_only: cmd_editor_only,
                    semantic_role: sem_role,
                    semantic_id: sem_id.clone(),
                    text_baseline_y,
                    ancestors: ancestors.to_vec(),
                    exact_shape,
                });
            }
        }
    }
}

fn command_to_hit_shape(
    cmd: &PaintCommand,
    ctm: &Transform2D,
    stroke_tol: f64,
) -> Option<(HitShape, Transform2D, f32, Option<f64>)> {
    let min_hw = stroke_tol.max(0.0) * 0.5;
    match cmd {
        PaintCommand::FillRect { rect, .. }
        | PaintCommand::TextControlMark { rect, .. }
        | PaintCommand::DebugBox { rect, .. } => {
            if !rect_is_finite(*rect) || rect.width <= 0.0 || rect.height <= 0.0 {
                return None;
            }
            Some((HitShape::Rect { rect: *rect }, *ctm, 1.0, None))
        }
        PaintCommand::DrawImage { rect, opacity, .. }
        | PaintCommand::DrawInlineImage { rect, opacity, .. } => {
            if !rect_is_finite(*rect) || rect.width <= 0.0 || rect.height <= 0.0 {
                return None;
            }
            Some((HitShape::Rect { rect: *rect }, *ctm, *opacity, None))
        }
        PaintCommand::Annotation(link) => {
            if !rect_is_finite(link.rect) || link.rect.width <= 0.0 || link.rect.height <= 0.0 {
                return None;
            }
            Some((HitShape::Rect { rect: link.rect }, *ctm, 1.0, None))
        }
        PaintCommand::StrokeRect { rect, stroke, .. } => {
            if !rect_is_finite(*rect) || !stroke.is_finite() || stroke.width <= 0.0 {
                return None;
            }
            Some((
                HitShape::StrokedRect {
                    rect: *rect,
                    half_width: (stroke.width * 0.5).max(min_hw),
                },
                *ctm,
                1.0,
                None,
            ))
        }
        PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
            ..
        } => {
            if !x1.is_finite()
                || !y1.is_finite()
                || !x2.is_finite()
                || !y2.is_finite()
                || !stroke.is_finite()
                || stroke.width <= 0.0
            {
                return None;
            }
            Some((
                HitShape::LineSegment {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                    half_width: (stroke.width * 0.5).max(min_hw),
                },
                *ctm,
                1.0,
                None,
            ))
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            font_size_px,
            ..
        } => {
            if !x1.is_finite() || !x2.is_finite() || !baseline_y.is_finite() {
                return None;
            }
            let hw = (font_size_px.abs() * 0.15).max(min_hw).max(1.0);
            Some((
                HitShape::LineSegment {
                    x1: *x1,
                    y1: *baseline_y,
                    x2: *x2,
                    y2: *baseline_y,
                    half_width: hw,
                },
                *ctm,
                1.0,
                Some(ctm.transform_point(*x1, *baseline_y).1),
            ))
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            if !cx.is_finite()
                || !cy.is_finite()
                || !rx.is_finite()
                || !ry.is_finite()
                || *rx <= 0.0
                || *ry <= 0.0
            {
                return None;
            }
            let filled = fill.is_some();
            let stroke_hw = stroke
                .as_ref()
                .filter(|(s, _)| s.width > 0.0)
                .map_or(0.0, |(s, _)| (s.width * 0.5).max(min_hw));
            if !filled && stroke_hw <= 0.0 {
                return None;
            }
            Some((
                HitShape::Ellipse {
                    cx: *cx,
                    cy: *cy,
                    rx: *rx,
                    ry: *ry,
                    filled,
                    stroke_half_width: stroke_hw,
                },
                *ctm,
                1.0,
                None,
            ))
        }
        PaintCommand::FillPath {
            path, fill_rule, ..
        } => {
            if path.is_empty() || !path.is_finite() {
                return None;
            }
            let contours = path.flatten(0.25);
            let local_aabb = contours_aabb(&contours);
            if local_aabb.is_empty() {
                return None;
            }
            Some((
                HitShape::FilledPath {
                    contours,
                    fill_rule: *fill_rule,
                    local_aabb,
                },
                *ctm,
                1.0,
                None,
            ))
        }
        PaintCommand::StrokePath { path, stroke, .. } => {
            if path.is_empty() || !path.is_finite() || stroke.width <= 0.0 {
                return None;
            }
            let contours = path.flatten(0.25);
            let local_aabb = contours_aabb(&contours);
            if local_aabb.is_empty() {
                return None;
            }
            Some((
                HitShape::StrokedPath {
                    contours,
                    half_width: (stroke.width * 0.5).max(min_hw),
                    local_aabb,
                },
                *ctm,
                1.0,
                None,
            ))
        }
        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            if path.is_empty() || !path.is_finite() || (fill.is_none() && stroke.is_none()) {
                return None;
            }
            let shifted_ctm = ctm.compose(&Transform2D::translate(*x, *y));
            let contours = path.flatten(0.25);
            let local_aabb = contours_aabb(&contours);
            if local_aabb.is_empty() {
                return None;
            }
            if fill.is_some() {
                Some((
                    HitShape::FilledPath {
                        contours,
                        fill_rule: FillRule::NonZero,
                        local_aabb,
                    },
                    shifted_ctm,
                    1.0,
                    None,
                ))
            } else {
                let hw = stroke
                    .as_ref()
                    .map_or(min_hw, |(s, _)| (s.width * 0.5).max(min_hw));
                Some((
                    HitShape::StrokedPath {
                        contours,
                        half_width: hw,
                        local_aabb,
                    },
                    shifted_ctm,
                    1.0,
                    None,
                ))
            }
        }
        PaintCommand::DrawText {
            x,
            y,
            text,
            font_size_px,
            width_px,
            decorations,
            ..
        } => {
            if text.is_empty() || !x.is_finite() || !y.is_finite() || !font_size_px.is_finite() {
                return None;
            }
            let fs = font_size_px.abs().max(1.0);
            let w = if width_px.is_finite() && *width_px > 0.0 {
                *width_px
            } else {
                (text.chars().count() as f64) * fs * 0.6
            };
            let ascent = fs * 0.85;
            let descent = fs * 0.25;
            let text_rect = rect_px(*x, y - ascent, w.max(1.0), ascent + descent);
            let prim_ctm = if let Some(rot) = decorations.rotated {
                let rot_m = Transform2D::rotate_around(
                    rot.angle_deg.to_radians(),
                    rot.pivot_x,
                    rot.pivot_y,
                );
                ctm.compose(&rot_m)
            } else {
                *ctm
            };
            let (_, world_baseline_y) = prim_ctm.transform_point(*x, *y);
            Some((
                HitShape::Rect { rect: text_rect },
                prim_ctm,
                1.0,
                Some(world_baseline_y),
            ))
        }
        _ => None,
    }
}

// ============================================================================
// Exact 2D Computational Geometry Helpers
// ============================================================================

#[inline]
fn transform_max_scale(m: &Transform2D) -> f64 {
    let sx = m.a.hypot(m.b);
    let sy = m.c.hypot(m.d);
    sx.max(sy).max(1e-6)
}

fn contours_aabb(contours: &[Vec<(f64, f64)>]) -> Aabb2D {
    let mut aabb = Aabb2D::EMPTY;
    for c in contours {
        for &(x, y) in c {
            aabb = aabb.include_point(x, y);
        }
    }
    aabb
}

fn point_in_clip_shape(shape: &ClipShape, lx: f64, ly: f64) -> bool {
    match shape {
        ClipShape::Rect(r) => Aabb2D::from_rect(*r).contains_point(lx, ly),
        ClipShape::RoundedRect { rect, rx, ry } => {
            if !Aabb2D::from_rect(*rect).contains_point(lx, ly) {
                return false;
            }
            let crx = rx.max(0.0).min(rect.width * 0.5);
            let cry = ry.max(0.0).min(rect.height * 0.5);
            if crx <= GEOM_EPS || cry <= GEOM_EPS {
                return true;
            }
            let x_left = rect.x + crx;
            let x_right = rect.x + rect.width - crx;
            let y_top = rect.y + cry;
            let y_bottom = rect.y + rect.height - cry;
            let corner_cx = if lx < x_left {
                x_left
            } else if lx > x_right {
                x_right
            } else {
                return true;
            };
            let corner_cy = if ly < y_top {
                y_top
            } else if ly > y_bottom {
                y_bottom
            } else {
                return true;
            };
            let dx = (lx - corner_cx) / crx;
            let dy = (ly - corner_cy) / cry;
            dx * dx + dy * dy <= 1.0 + 1e-9
        }
        ClipShape::VectorPath { path, fill_rule } => {
            if let Some(bb) = path.bounding_box()
                && !Aabb2D::from_rect(bb).contains_point(lx, ly)
            {
                return false;
            }
            let contours = path.flatten(0.25);
            point_in_contours(lx, ly, &contours, *fill_rule)
        }
    }
}

/// Exact point-in-polygon winding / even-odd test across flattened multi-contour paths.
fn point_in_contours(px: f64, py: f64, contours: &[Vec<(f64, f64)>], rule: FillRule) -> bool {
    let mut winding: i32 = 0;
    let mut crossings: usize = 0;

    for contour in contours {
        if contour.len() < 3 {
            continue;
        }
        let n = contour.len();
        for i in 0..n {
            let (x0, y0) = contour[i];
            let (x1, y1) = contour[(i + 1) % n];
            match rule {
                FillRule::NonZero => {
                    if y0 <= py {
                        if y1 > py && cross_2d((x0, y0), (x1, y1), (px, py)) > 0.0 {
                            winding += 1;
                        }
                    } else if y1 <= py && cross_2d((x0, y0), (x1, y1), (px, py)) < 0.0 {
                        winding -= 1;
                    }
                }
                FillRule::EvenOdd => {
                    if (y0 > py) != (y1 > py) {
                        let intersect_x = x0 + (py - y0) * (x1 - x0) / (y1 - y0);
                        if px < intersect_x {
                            crossings += 1;
                        }
                    }
                }
            }
        }
    }

    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => crossings % 2 == 1,
    }
}

#[inline]
fn cross_2d(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> f64 {
    (b.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (b.1 - a.1)
}

fn closest_point_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, (f64, f64)) {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-18 {
        let dx = p.0 - a.0;
        let dy = p.1 - a.1;
        return (dx * dx + dy * dy, a);
    }
    let t = (((p.0 - a.0) * abx + (p.1 - a.1) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = a.0 + t * abx;
    let cy = a.1 + t * aby;
    let dx = p.0 - cx;
    let dy = p.1 - cy;
    (dx * dx + dy * dy, (cx, cy))
}

fn point_to_segment_dist_sq(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    closest_point_on_segment(p, a, b).0
}

fn min_dist_sq_to_contours(p: (f64, f64), contours: &[Vec<(f64, f64)>]) -> f64 {
    let mut best = f64::INFINITY;
    for contour in contours {
        if contour.len() == 1 {
            let dx = p.0 - contour[0].0;
            let dy = p.1 - contour[0].1;
            best = best.min(dx * dx + dy * dy);
        } else {
            for pair in contour.windows(2) {
                best = best.min(point_to_segment_dist_sq(p, pair[0], pair[1]));
            }
        }
    }
    best
}

/// Exact Liang-Barsky segment vs AABB intersection test.
fn segment_intersects_aabb(a: (f64, f64), b: (f64, f64), rect: Aabb2D) -> bool {
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;

    let checks = [
        (-dx, a.0 - rect.min_x),
        (dx, rect.max_x - a.0),
        (-dy, a.1 - rect.min_y),
        (dy, rect.max_y - a.1),
    ];

    for (p, q) in checks {
        if p.abs() <= 1e-12 {
            if q < -GEOM_EPS {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 + GEOM_EPS {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 - GEOM_EPS {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1 + GEOM_EPS
}

fn polyline_intersects_aabb(poly: &[(f64, f64)], rect: Aabb2D) -> bool {
    if poly.is_empty() {
        return false;
    }
    if poly.len() == 1 {
        return rect.contains_point(poly[0].0, poly[0].1);
    }
    for pair in poly.windows(2) {
        if segment_intersects_aabb(pair[0], pair[1], rect) {
            return true;
        }
    }
    false
}

/// Exact polygon vs AABB intersection test (handles rotated/skewed rectangles and concave polygons):
/// true iff any vertex of `poly` is in `rect`, any corner of `rect` is inside `poly`, or any
/// edge of `poly` crosses `rect`.
fn polygon_intersects_aabb(poly: &[(f64, f64)], rect: Aabb2D) -> bool {
    if poly.is_empty() {
        return false;
    }
    // 1. Any vertex of poly inside rect.
    if poly.iter().any(|&(px, py)| rect.contains_point(px, py)) {
        return true;
    }
    // 2. Any edge of poly intersects rect.
    let n = poly.len();
    for i in 0..n {
        if segment_intersects_aabb(poly[i], poly[(i + 1) % n], rect) {
            return true;
        }
    }
    // 3. Any corner of rect inside poly (handles rect strictly inside large rotated polygon).
    if n >= 3 {
        let single_contour = [poly.to_vec()];
        for (cx, cy) in rect.corners() {
            if point_in_contours(cx, cy, &single_contour, FillRule::NonZero) {
                return true;
            }
        }
    }
    false
}

// ============================================================================
// Priority Queue Helper for Best-First Nearest Search
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct BvhQueueItem {
    dist_sq: f64,
    node_idx: u32,
}

impl PartialEq for BvhQueueItem {
    fn eq(&self, other: &Self) -> bool {
        self.dist_sq.to_bits() == other.dist_sq.to_bits() && self.node_idx == other.node_idx
    }
}

impl Eq for BvhQueueItem {}

impl PartialOrd for BvhQueueItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for BvhQueueItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed ordering so `BinaryHeap` pops the smallest `dist_sq` first.
        other
            .dist_sq
            .total_cmp(&self.dist_sq)
            .then_with(|| other.node_idx.cmp(&self.node_idx))
    }
}

fn cmp_nearest_hits(a: &NearestHit, b: &NearestHit) -> Ordering {
    a.distance_px
        .total_cmp(&b.distance_px)
        .then_with(|| b.paint_order.cmp(&a.paint_order))
        .then_with(|| a.node_key.cmp(&b.node_key))
        .then_with(|| a.command_index.cmp(&b.command_index))
}

//! Recursive `ContainerShape` & multi-object group composite wrap hull builder
//! with exact planar-union tight hulls, convex hulls, and z-order hit-testing (Wave 15).

use crate::model::shapes::{ContainerShape, DrawingGeometry, RichShapeObject};
use crate::renderer::float_placement::anchor::{
    ContourPolygon, FloatBox, FloatMargins, FloatWrapMode, GEOM_EPS, hwp_unit_to_px,
};
use crate::renderer::float_placement::contour::{
    convex_hull_monotone_chain, extract_shape_contour, polygon_signed_area,
};
use crate::renderer::float_placement::pro::poly_wrap::{
    JoinStyle, StripMaskCache, StripMaskDomain, WindingRule, minkowski_inflate_contour,
    point_in_polygon_winding,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum recursive nesting depth for `ContainerShape` trees.
const MAX_GROUP_DEPTH: usize = 64;

/// Planar-arrangement coordinate snap tolerance in pixels.
const PLANAR_EPS: f64 = 1e-4;

/// 2D affine transformation matrix `[a, b, c, d, tx, ty]` mapping:
/// `x' = a * x + c * y + tx`, `y' = b * x + d * y + ty`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Affine2D {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Default for Affine2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2D {
    pub const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    pub const fn new(a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) -> Self {
        Self { a, b, c, d, tx, ty }
    }

    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, tx, ty)
    }

    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    /// Build a flip + rotation transform centered around `(cx, cy)`.
    pub fn flip_rotate_around(cx: f64, cy: f64, flip_h: bool, flip_v: bool, rot_deg: f64) -> Self {
        let sx = if flip_h { -1.0 } else { 1.0 };
        let sy = if flip_v { -1.0 } else { 1.0 };
        let (sin_r, cos_r) = rot_deg.to_radians().sin_cos();
        let to_origin = Self::translate(-cx, -cy);
        let flip = Self::scale(sx, sy);
        let rot = Self::new(cos_r, sin_r, -sin_r, cos_r, 0.0, 0.0);
        let back = Self::translate(cx, cy);
        back.then_apply(&rot.then_apply(&flip.then_apply(&to_origin)))
    }

    /// Construct from HWP `ShapeComponentAttr::render_matrix` `[a, b, c, d, tx, ty]`,
    /// ignoring degenerate/zero matrices in favor of [`Self::IDENTITY`].
    pub fn from_render_matrix(m: [f64; 6]) -> Self {
        if !m.iter().all(|v| v.is_finite()) {
            return Self::IDENTITY;
        }
        let det = m[0] * m[3] - m[1] * m[2];
        if det.abs() <= GEOM_EPS {
            return Self::IDENTITY;
        }
        Self::new(m[0], m[1], m[2], m[3], m[4], m[5])
    }

    #[inline]
    pub fn determinant(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        (self.a - 1.0).abs() <= GEOM_EPS
            && self.b.abs() <= GEOM_EPS
            && self.c.abs() <= GEOM_EPS
            && (self.d - 1.0).abs() <= GEOM_EPS
            && self.tx.abs() <= GEOM_EPS
            && self.ty.abs() <= GEOM_EPS
    }

    /// Matrix product `self * rhs` (applies `rhs` first, then `self`).
    #[inline]
    pub fn then_apply(&self, rhs: &Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            tx: self.a * rhs.tx + self.c * rhs.ty + self.tx,
            ty: self.b * rhs.tx + self.d * rhs.ty + self.ty,
        }
    }

    #[inline]
    pub fn transform_point(&self, pt: (f64, f64)) -> (f64, f64) {
        (
            self.a * pt.0 + self.c * pt.1 + self.tx,
            self.b * pt.0 + self.d * pt.1 + self.ty,
        )
    }

    /// Transform a [`ContourPolygon`] and normalize outer ring winding to CW (`area > 0`)
    /// and hole rings to CCW (`area < 0`).
    pub fn transform_contour(&self, contour: &ContourPolygon) -> ContourPolygon {
        let mut outer: Vec<(f64, f64)> = contour
            .outer
            .iter()
            .map(|&p| self.transform_point(p))
            .collect();
        if polygon_signed_area(&outer) < 0.0 {
            outer.reverse();
        }
        let holes = contour
            .holes
            .iter()
            .map(|hole| {
                let mut h: Vec<(f64, f64)> =
                    hole.iter().map(|&p| self.transform_point(p)).collect();
                if polygon_signed_area(&h) > 0.0 {
                    h.reverse();
                }
                h
            })
            .collect();
        ContourPolygon::with_holes(outer, holes)
    }
}

/// Composite hull construction strategy for grouped objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum GroupHullMode {
    /// Tight planar-arrangement union hull preserving concavities (e.g. L/T/U shapes) and interior holes.
    #[default]
    TightUnion,
    /// Single convex hull (Andrew's Monotone Chain) enclosing all descendant contours.
    ConvexHull,
}

/// Flattened, transformed leaf child inside a grouped composite hull.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransformedGroupChild {
    /// Index path within nested [`ContainerShape`] hierarchy (e.g. `[0, 2]`).
    pub child_path: Vec<usize>,
    pub instance_id: u32,
    pub z_order: i32,
    /// Deterministic DFS document-order paint tie-breaker (higher paints later / on top).
    pub paint_order: usize,
    pub bounds: RectPx,
    pub contour: ContourPolygon,
    pub world_transform: Affine2D,
}

/// Input member for building a multi-object group composite hull from arbitrary contours or [`FloatBox`]es.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMemberInput {
    pub instance_id: u32,
    pub z_order: i32,
    pub contour: ContourPolygon,
    pub transform: Affine2D,
}

impl GroupMemberInput {
    pub fn from_float_box(fb: &FloatBox) -> Self {
        let contour = fb
            .contour
            .clone()
            .filter(ContourPolygon::is_valid)
            .unwrap_or_else(|| ContourPolygon::from_rect(fb.composite_rect()));
        Self {
            instance_id: fb.id,
            z_order: fb.z_order,
            contour,
            transform: Affine2D::IDENTITY,
        }
    }
}

/// Result of a z-order-aware hit test against a [`GroupCompositeHull`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupHitResult {
    pub child_path: Vec<usize>,
    pub instance_id: u32,
    pub z_order: i32,
    pub paint_order: usize,
    pub bounds: RectPx,
}

/// Complete composite wrap hull + transformed child index for a grouped shape or multi-object selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupCompositeHull {
    pub mode: GroupHullMode,
    /// Exact composite outer contour components (each CW, with any enclosed CCW holes attached).
    pub outer_contours: Vec<ContourPolygon>,
    /// Single unified [`ContourPolygon`] suitable for single-contour wrap callers:
    /// - For `ConvexHull`: the exact convex hull.
    /// - For `TightUnion` with 1 connected component: that exact tight union contour (including holes!).
    /// - For `TightUnion` with multiple disjoint components: the convex hull fallback for single-contour APIs,
    ///   while `outer_contours` retains every exact disjoint island!
    pub unified_contour: ContourPolygon,
    /// Tight axis-aligned bounding box of the composite hull.
    pub bounds: RectPx,
    /// All leaf members in traversal order with their transformed contours and z-orders.
    pub children: Vec<TransformedGroupChild>,
}

impl GroupCompositeHull {
    /// Hit-test `pt` against all leaf children in topmost z-order first
    /// (descending `(z_order, paint_order)`), returning the first exact polygon hit.
    pub fn hit_test(&self, pt: (f64, f64)) -> Option<GroupHitResult> {
        self.hit_test_all(pt).into_iter().next()
    }

    /// Hit-test `pt` against all leaf children, returning every hit sorted topmost-to-bottommost.
    pub fn hit_test_all(&self, pt: (f64, f64)) -> Vec<GroupHitResult> {
        if !point_in_rect(pt, self.bounds) {
            return Vec::new();
        }
        let mut ordered: Vec<&TransformedGroupChild> = self.children.iter().collect();
        ordered.sort_by(|a, b| {
            b.z_order
                .cmp(&a.z_order)
                .then_with(|| b.paint_order.cmp(&a.paint_order))
        });

        let mut hits = Vec::new();
        for child in ordered {
            if !point_in_rect(pt, child.bounds) {
                continue;
            }
            if point_in_polygon_winding(pt, &child.contour, WindingRule::EvenOdd) {
                hits.push(GroupHitResult {
                    child_path: child.child_path.clone(),
                    instance_id: child.instance_id,
                    z_order: child.z_order,
                    paint_order: child.paint_order,
                    bounds: child.bounds,
                });
            }
        }
        hits
    }

    /// Return `true` iff `pt` lies inside the composite wrap hull itself (respecting concavities and holes).
    pub fn contains_point(&self, pt: (f64, f64)) -> bool {
        if !point_in_rect(pt, self.bounds) {
            return false;
        }
        self.outer_contours
            .iter()
            .any(|c| point_in_polygon_winding(pt, c, WindingRule::EvenOdd))
    }

    /// Build a `[u64; 16]` [`StripMaskCache`] rasterizing all exact composite outer contours
    /// for O(1) scanline text-wrap queries around the group.
    pub fn to_strip_mask_cache(
        &self,
        domain: StripMaskDomain,
        through_holes: bool,
    ) -> StripMaskCache {
        StripMaskCache::from_contours(
            &self.outer_contours,
            domain,
            FloatMargins::ZERO,
            WindingRule::EvenOdd,
            through_holes,
        )
    }
}

/// Recursively extract and combine contours for a [`RichShapeObject`] (especially nested
/// [`ContainerShape`] trees) into a [`GroupCompositeHull`] in root-local coordinates
/// `[0..width_px, 0..height_px]`.
pub fn build_container_group_hull(
    root: &RichShapeObject,
    width_px: f64,
    height_px: f64,
    wrap_mode: FloatWrapMode,
    hull_mode: GroupHullMode,
    margin: FloatMargins,
) -> Option<GroupCompositeHull> {
    let w = width_px.max(0.0);
    let h = height_px.max(0.0);
    if w <= GEOM_EPS || h <= GEOM_EPS {
        return None;
    }

    let mut children = Vec::new();
    let mut paint_counter = 0usize;
    let mut path = Vec::new();

    match &root.geometry {
        DrawingGeometry::Container(group) => {
            let root_xf = container_root_transform(root, w, h);
            let orig_w = hwp_unit_to_px(root.component.original_width);
            let orig_h = hwp_unit_to_px(root.component.original_height);
            let sx = if orig_w > GEOM_EPS { w / orig_w } else { 1.0 };
            let sy = if orig_h > GEOM_EPS { h / orig_h } else { 1.0 };
            let scale_xf = root_xf.then_apply(&Affine2D::scale(sx, sy));
            collect_container_children(
                group,
                &scale_xf,
                wrap_mode,
                0,
                &mut path,
                &mut paint_counter,
                &mut children,
            );
        }
        _ => {
            if let Some(contour) = extract_shape_contour(root, w, h, wrap_mode) {
                let bounds = contour_bounds(&contour);
                children.push(TransformedGroupChild {
                    child_path: vec![0],
                    instance_id: root.common.instance_id,
                    z_order: root.common.z_order,
                    paint_order: 0,
                    bounds,
                    contour,
                    world_transform: Affine2D::IDENTITY,
                });
            }
        }
    }

    if children.is_empty() {
        return None;
    }

    finalize_group_hull(children, hull_mode, margin)
}

/// Build a composite wrap hull from an arbitrary list of multi-object group members
/// (e.g., selected [`FloatBox`]es or heterogeneous vector/image shapes).
pub fn build_multi_object_group_hull(
    members: &[GroupMemberInput],
    hull_mode: GroupHullMode,
    margin: FloatMargins,
) -> Option<GroupCompositeHull> {
    let mut children = Vec::with_capacity(members.len());
    for (idx, m) in members.iter().enumerate() {
        if !m.contour.is_valid() {
            continue;
        }
        let transformed = m.transform.transform_contour(&m.contour);
        if !transformed.is_valid() {
            continue;
        }
        let bounds = contour_bounds(&transformed);
        children.push(TransformedGroupChild {
            child_path: vec![idx],
            instance_id: m.instance_id,
            z_order: m.z_order,
            paint_order: idx,
            bounds,
            contour: transformed,
            world_transform: m.transform,
        });
    }
    if children.is_empty() {
        return None;
    }
    finalize_group_hull(children, hull_mode, margin)
}

fn container_root_transform(shape: &RichShapeObject, w: f64, h: f64) -> Affine2D {
    let flip_h = shape.common.flip_h ^ shape.component.is_effectively_flipped_h();
    let flip_v = shape.common.flip_v ^ shape.component.is_effectively_flipped_v();
    let rot_deg = if shape.common.rotation_deg.abs() > GEOM_EPS {
        shape.common.rotation_deg
    } else {
        f64::from(shape.component.rotation_angle)
    };
    let mut xf = Affine2D::IDENTITY;
    if flip_h || flip_v || rot_deg.abs() > GEOM_EPS {
        xf = Affine2D::flip_rotate_around(w * 0.5, h * 0.5, flip_h, flip_v, rot_deg);
    }
    let rm = Affine2D::from_render_matrix(shape.component.render_matrix);
    if !rm.is_identity() {
        xf = xf.then_apply(&rm);
    }
    xf
}

fn collect_container_children(
    group: &ContainerShape,
    parent_xf: &Affine2D,
    wrap_mode: FloatWrapMode,
    depth: usize,
    path: &mut Vec<usize>,
    paint_counter: &mut usize,
    out: &mut Vec<TransformedGroupChild>,
) {
    if depth >= MAX_GROUP_DEPTH {
        return;
    }

    for (idx, child) in group.children.iter().enumerate() {
        path.push(idx);
        let (cw_u, ch_u) = child.component.effective_size();
        let cw = if cw_u.raw() > 0 {
            hwp_unit_to_px(cw_u)
        } else {
            hwp_unit_to_px(child.common.width)
        };
        let ch = if ch_u.raw() > 0 {
            hwp_unit_to_px(ch_u)
        } else {
            hwp_unit_to_px(child.common.height)
        };
        let ox = hwp_unit_to_px(child.component.offset_x);
        let oy = hwp_unit_to_px(child.component.offset_y);
        let child_translate = parent_xf.then_apply(&Affine2D::translate(ox, oy));

        match &child.geometry {
            DrawingGeometry::Container(sub_group) => {
                let sub_local = container_root_transform(child, cw, ch);
                let orig_w = hwp_unit_to_px(child.component.original_width);
                let orig_h = hwp_unit_to_px(child.component.original_height);
                let sx = if orig_w > GEOM_EPS && cw > GEOM_EPS {
                    cw / orig_w
                } else {
                    1.0
                };
                let sy = if orig_h > GEOM_EPS && ch > GEOM_EPS {
                    ch / orig_h
                } else {
                    1.0
                };
                let sub_xf = child_translate
                    .then_apply(&sub_local)
                    .then_apply(&Affine2D::scale(sx, sy));
                collect_container_children(
                    sub_group,
                    &sub_xf,
                    wrap_mode,
                    depth + 1,
                    path,
                    paint_counter,
                    out,
                );
            }
            _ => {
                if cw > GEOM_EPS
                    && ch > GEOM_EPS
                    && let Some(local_contour) = extract_shape_contour(child, cw, ch, wrap_mode)
                {
                    let rm = Affine2D::from_render_matrix(child.component.render_matrix);
                    let world_xf = if rm.is_identity() {
                        child_translate
                    } else {
                        child_translate.then_apply(&rm)
                    };
                    let world_contour = world_xf.transform_contour(&local_contour);
                    if world_contour.is_valid() {
                        let bounds = contour_bounds(&world_contour);
                        let paint_order = *paint_counter;
                        *paint_counter += 1;
                        out.push(TransformedGroupChild {
                            child_path: path.clone(),
                            instance_id: child.common.instance_id,
                            z_order: child.common.z_order,
                            paint_order,
                            bounds,
                            contour: world_contour,
                            world_transform: world_xf,
                        });
                    }
                }
            }
        }

        path.pop();
    }
}

fn finalize_group_hull(
    children: Vec<TransformedGroupChild>,
    hull_mode: GroupHullMode,
    margin: FloatMargins,
) -> Option<GroupCompositeHull> {
    let all_pts: Vec<(f64, f64)> = children
        .iter()
        .flat_map(|c| c.contour.outer.iter().copied())
        .collect();
    if all_pts.len() < 3 {
        return None;
    }

    let has_margin = margin.left > GEOM_EPS
        || margin.right > GEOM_EPS
        || margin.top > GEOM_EPS
        || margin.bottom > GEOM_EPS;

    let inflate_if_needed = |c: ContourPolygon| -> ContourPolygon {
        if has_margin {
            minkowski_inflate_contour(&c, margin, JoinStyle::default())
        } else {
            c
        }
    };

    let (outer_contours, unified_contour) = match hull_mode {
        GroupHullMode::ConvexHull => {
            let hull_pts = convex_hull_monotone_chain(&all_pts);
            if hull_pts.len() < 3 {
                return None;
            }
            let hull = inflate_if_needed(ContourPolygon::new(hull_pts));
            (vec![hull.clone()], hull)
        }
        GroupHullMode::TightUnion => {
            let raw_rings: Vec<Vec<(f64, f64)>> = children
                .iter()
                .map(|c| {
                    let mut r = c.contour.outer.clone();
                    if polygon_signed_area(&r) < 0.0 {
                        r.reverse();
                    }
                    r
                })
                .collect();

            let union_contours = compute_planar_union_contours(&raw_rings);
            if union_contours.is_empty() {
                let hull_pts = convex_hull_monotone_chain(&all_pts);
                if hull_pts.len() < 3 {
                    return None;
                }
                let hull = inflate_if_needed(ContourPolygon::new(hull_pts));
                (vec![hull.clone()], hull)
            } else {
                let inflated: Vec<ContourPolygon> = union_contours
                    .into_iter()
                    .map(inflate_if_needed)
                    .filter(ContourPolygon::is_valid)
                    .collect();
                if inflated.is_empty() {
                    return None;
                }
                let unified = if inflated.len() == 1 {
                    inflated[0].clone()
                } else {
                    let pts: Vec<(f64, f64)> = inflated
                        .iter()
                        .flat_map(|c| c.outer.iter().copied())
                        .collect();
                    let hull_pts = convex_hull_monotone_chain(&pts);
                    if hull_pts.len() >= 3 {
                        ContourPolygon::new(hull_pts)
                    } else {
                        inflated[0].clone()
                    }
                };
                (inflated, unified)
            }
        }
    };

    let bounds = multi_contour_bounds(&outer_contours);
    Some(GroupCompositeHull {
        mode: hull_mode,
        outer_contours,
        unified_contour,
        bounds,
        children,
    })
}

/// Exact planar-arrangement boolean union of CW polygon outer rings, preserving concavities
/// and discovering enclosed CCW interior holes.
pub fn compute_planar_union_contours(polygons: &[Vec<(f64, f64)>]) -> Vec<ContourPolygon> {
    let valid_polys: Vec<ContourPolygon> = polygons
        .iter()
        .filter_map(|ring| {
            if ring.len() < 3 || polygon_signed_area(ring).abs() <= GEOM_EPS {
                return None;
            }
            let mut r = ring.clone();
            if polygon_signed_area(&r) < 0.0 {
                r.reverse();
            }
            Some(ContourPolygon::new(r))
        })
        .collect();

    if valid_polys.is_empty() {
        return Vec::new();
    }
    if valid_polys.len() == 1 {
        return valid_polys;
    }

    // Step 1: Collect all atomic boundary sub-segments by splitting each edge at intersections
    // with every edge of every other polygon.
    let mut kept_segments: Vec<((f64, f64), (f64, f64))> = Vec::new();

    for (pi, poly_i) in valid_polys.iter().enumerate() {
        let ring_i = &poly_i.outer;
        let ni = ring_i.len();
        for ei in 0..ni {
            let a = ring_i[ei];
            let b = ring_i[(ei + 1) % ni];
            let edge_len = (b.0 - a.0).hypot(b.1 - a.1);
            if edge_len <= PLANAR_EPS {
                continue;
            }

            let mut ts = vec![0.0f64, 1.0f64];
            for (pj, poly_j) in valid_polys.iter().enumerate() {
                if pi == pj {
                    continue;
                }
                let ring_j = &poly_j.outer;
                let nj = ring_j.len();
                for ej in 0..nj {
                    let c = ring_j[ej];
                    let d = ring_j[(ej + 1) % nj];
                    collect_segment_split_params(a, b, c, d, &mut ts);
                }
            }

            ts.sort_by(f64::total_cmp);
            ts.dedup_by(|x, y| (*x - *y).abs() <= 1e-7);

            for win in ts.windows(2) {
                let t0 = win[0];
                let t1 = win[1];
                if (t1 - t0) * edge_len <= PLANAR_EPS {
                    continue;
                }
                let p0 = (a.0 + t0 * (b.0 - a.0), a.1 + t0 * (b.1 - a.1));
                let p1 = (a.0 + t1 * (b.0 - a.0), a.1 + t1 * (b.1 - a.1));
                let seg_len = (p1.0 - p0.0).hypot(p1.1 - p0.1);
                if seg_len <= PLANAR_EPS {
                    continue;
                }

                // Outward normal in Y-down CW space: (dy / len, -dx / len).
                let dx = p1.0 - p0.0;
                let dy = p1.1 - p0.1;
                let nx = dy / seg_len;
                let ny = -dx / seg_len;
                let mx = 0.5 * (p0.0 + p1.0);
                let my = 0.5 * (p0.1 + p1.1);
                let probe_eps = (seg_len * 0.01).clamp(1e-4, 2e-3);
                let p_out = (mx + probe_eps * nx, my + probe_eps * ny);
                let p_in = (mx - probe_eps * nx, my - probe_eps * ny);

                let out_is_inside_any = valid_polys
                    .iter()
                    .any(|p| point_in_polygon_winding(p_out, p, WindingRule::EvenOdd));
                if out_is_inside_any {
                    continue;
                }

                let in_is_inside_any = valid_polys
                    .iter()
                    .any(|p| point_in_polygon_winding(p_in, p, WindingRule::EvenOdd));
                if !in_is_inside_any {
                    continue;
                }

                // Deduplicate coincident directed boundary edges shared by two touching polygons.
                let already_present = kept_segments.iter().any(|&(q0, q1)| {
                    (q0.0 - p0.0).abs() <= PLANAR_EPS
                        && (q0.1 - p0.1).abs() <= PLANAR_EPS
                        && (q1.0 - p1.0).abs() <= PLANAR_EPS
                        && (q1.1 - p1.1).abs() <= PLANAR_EPS
                });
                if !already_present {
                    kept_segments.push((p0, p1));
                }
            }
        }
    }

    if kept_segments.is_empty() {
        return Vec::new();
    }

    // Step 2: Stitch directed segments into closed rings using quantized vertex adjacency.
    let loops = stitch_directed_segments(&kept_segments);
    if loops.is_empty() {
        return Vec::new();
    }

    // Step 3: Classify CW outer boundaries vs CCW interior holes, attaching holes to their
    // smallest enclosing outer component.
    struct OuterComponent {
        area: f64,
        outer: Vec<(f64, f64)>,
        holes: Vec<Vec<(f64, f64)>>,
    }

    let mut outers: Vec<OuterComponent> = Vec::new();
    let mut holes: Vec<Vec<(f64, f64)>> = Vec::new();

    for ring in loops {
        let simplified = remove_collinear_vertices(&ring);
        if simplified.len() < 3 {
            continue;
        }
        let area = polygon_signed_area(&simplified);
        if area > PLANAR_EPS {
            outers.push(OuterComponent {
                area,
                outer: simplified,
                holes: Vec::new(),
            });
        } else if area < -PLANAR_EPS {
            holes.push(simplified);
        }
    }

    if outers.is_empty() {
        return Vec::new();
    }

    // Sort outer components largest-area first for deterministic ordering.
    outers.sort_by(|a, b| b.area.total_cmp(&a.area));

    for hole in holes {
        let Some(&probe) = hole.first() else {
            continue;
        };
        // Find smallest-area outer polygon containing this hole.
        let mut best_owner: Option<(usize, f64)> = None;
        for (idx, comp) in outers.iter().enumerate() {
            let outer_poly = ContourPolygon::new(comp.outer.clone());
            if point_in_polygon_winding(probe, &outer_poly, WindingRule::EvenOdd) {
                match best_owner {
                    Some((_, best_area)) if comp.area < best_area => {
                        best_owner = Some((idx, comp.area));
                    }
                    None => best_owner = Some((idx, comp.area)),
                    _ => {}
                }
            }
        }
        if let Some((owner_idx, _)) = best_owner {
            outers[owner_idx].holes.push(hole);
        }
    }

    outers
        .into_iter()
        .map(|comp| ContourPolygon::with_holes(comp.outer, comp.holes))
        .collect()
}

fn collect_segment_split_params(
    a: (f64, f64),
    b: (f64, f64),
    c: (f64, f64),
    d: (f64, f64),
    ts: &mut Vec<f64>,
) {
    let r = (b.0 - a.0, b.1 - a.1);
    let s = (d.0 - c.0, d.1 - c.1);
    let rxs = r.0 * s.1 - r.1 * s.0;
    let qp = (c.0 - a.0, c.1 - a.1);
    let qpxr = qp.0 * r.1 - qp.1 * r.0;

    if rxs.abs() > 1e-10 {
        let t = (qp.0 * s.1 - qp.1 * s.0) / rxs;
        let u = qpxr / rxs;
        if (-1e-7..=1.0 + 1e-7).contains(&t) && (-1e-7..=1.0 + 1e-7).contains(&u) {
            let tc = t.clamp(0.0, 1.0);
            if tc > 1e-7 && tc < 1.0 - 1e-7 {
                ts.push(tc);
            }
        }
    } else if qpxr.abs() <= 1e-6 * r.0.hypot(r.1).max(1.0) {
        // Collinear segments: project endpoints c and d onto a..b.
        let r_len_sq = r.0 * r.0 + r.1 * r.1;
        if r_len_sq > 1e-12 {
            let tc = ((c.0 - a.0) * r.0 + (c.1 - a.1) * r.1) / r_len_sq;
            let td = ((d.0 - a.0) * r.0 + (d.1 - a.1) * r.1) / r_len_sq;
            for param in [tc, td] {
                if param > 1e-7 && param < 1.0 - 1e-7 {
                    ts.push(param);
                }
            }
        }
    }
}

type VertexKey = (i64, i64);
type DirectedSegment2D = ((f64, f64), (f64, f64));

#[inline]
fn quantize_vertex(p: (f64, f64)) -> VertexKey {
    const SCALE: f64 = 10_000.0; // 1e-4 px grid matches PLANAR_EPS
    ((p.0 * SCALE).round() as i64, (p.1 * SCALE).round() as i64)
}

fn stitch_directed_segments(segments: &[DirectedSegment2D]) -> Vec<Vec<(f64, f64)>> {
    let mut adj: BTreeMap<VertexKey, Vec<usize>> = BTreeMap::new();
    for (idx, &(a, _)) in segments.iter().enumerate() {
        adj.entry(quantize_vertex(a)).or_default().push(idx);
    }

    let mut used = vec![false; segments.len()];
    let mut loops = Vec::new();

    for start_idx in 0..segments.len() {
        if used[start_idx] {
            continue;
        }
        let mut ring = Vec::new();
        let mut curr_idx = start_idx;
        let start_key = quantize_vertex(segments[start_idx].0);

        let max_steps = segments.len().saturating_add(2);
        let mut closed = false;
        for _ in 0..max_steps {
            used[curr_idx] = true;
            let (p0, p1) = segments[curr_idx];
            ring.push(p0);
            let next_key = quantize_vertex(p1);
            if next_key == start_key && ring.len() >= 3 {
                closed = true;
                break;
            }
            let Some(candidates) = adj.get(&next_key) else {
                break;
            };
            let in_dx = p1.0 - p0.0;
            let in_dy = p1.1 - p0.1;
            let in_ang = in_dy.atan2(in_dx);

            // Pick unused outgoing edge with tightest right-turn continuity (smallest positive turn delta).
            let mut best_next: Option<(usize, f64)> = None;
            for &cand in candidates {
                if used[cand] {
                    continue;
                }
                let (c0, c1) = segments[cand];
                let out_ang = (c1.1 - c0.1).atan2(c1.0 - c0.0);
                let mut turn = out_ang - in_ang;
                while turn <= -std::f64::consts::PI {
                    turn += 2.0 * std::f64::consts::PI;
                }
                while turn > std::f64::consts::PI {
                    turn -= 2.0 * std::f64::consts::PI;
                }
                // Prefer sharpest right/clockwise turn in Y-down screen space (largest turn angle).
                match best_next {
                    Some((_, best_turn)) if turn > best_turn => best_next = Some((cand, turn)),
                    None => best_next = Some((cand, turn)),
                    _ => {}
                }
            }
            if let Some((next_idx, _)) = best_next {
                curr_idx = next_idx;
            } else {
                break;
            }
        }

        if closed && ring.len() >= 3 {
            loops.push(ring);
        }
    }

    loops
}

fn remove_collinear_vertices(ring: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let n = ring.len();
    if n <= 3 {
        return ring.to_vec();
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = ring[(i + n - 1) % n];
        let curr = ring[i];
        let next = ring[(i + 1) % n];
        let v1 = (curr.0 - prev.0, curr.1 - prev.1);
        let v2 = (next.0 - curr.0, next.1 - curr.1);
        let l1 = v1.0.hypot(v1.1);
        let l2 = v2.0.hypot(v2.1);
        if l1 <= PLANAR_EPS || l2 <= PLANAR_EPS {
            continue;
        }
        let cross = (v1.0 * v2.1 - v1.1 * v2.0).abs() / (l1 * l2);
        let dot = (v1.0 * v2.0 + v1.1 * v2.1) / (l1 * l2);
        if cross <= 1e-5 && dot > 0.0 {
            continue;
        }
        out.push(curr);
    }
    if out.len() >= 3 { out } else { ring.to_vec() }
}

fn contour_bounds(contour: &ContourPolygon) -> RectPx {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in &contour.outer {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if !min_x.is_finite() {
        return RectPx {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    }
    RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    }
}

fn multi_contour_bounds(contours: &[ContourPolygon]) -> RectPx {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for c in contours {
        for &(x, y) in &c.outer {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !min_x.is_finite() {
        return RectPx {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    }
    RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    }
}

#[inline]
fn point_in_rect(pt: (f64, f64), r: RectPx) -> bool {
    pt.0 >= r.x - GEOM_EPS
        && pt.0 <= r.x + r.width + GEOM_EPS
        && pt.1 >= r.y - GEOM_EPS
        && pt.1 <= r.y + r.height + GEOM_EPS
}

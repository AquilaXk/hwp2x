//! Analytical 2D polygon clipper, boolean engine, winding normalizer, and point-in-path hit-tester.
//!
//! Provides:
//! - [`clip_rect`], [`clip_path_to_rect`], and [`clip_polygon_sutherland_hodgman`]
//! - [`boolean_polygon_op`] & [`boolean_polygon_op_single`] supporting `Union`, `Intersection`,
//!   `Difference`, and `Xor` via exact planar subdivision + analytical left/right winding classification
//! - Winding orientation utilities: [`polygon_signed_area`], [`polygon_area`], [`polygon_winding`],
//!   [`normalize_winding`], and [`normalize_contours_winding`]
//! - Exact hit-testing: [`winding_number_polygon`], [`point_in_polygon`], [`point_in_contours`],
//!   and [`point_in_path`]

use crate::paint::{FillRule, VectorPath};
use crate::renderer::vector_engine::curves::Point2;
use crate::renderer::vector_engine::tessellator::flatten_vector_path;
use crate::units::RectPx;
use std::collections::HashMap;
use std::f64::consts::TAU;

/// 2D polygon boolean set operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BooleanOp {
    Union,
    Intersection,
    Difference,
    Xor,
}

impl BooleanOp {
    #[inline]
    fn eval(self, in_subject: bool, in_clip: bool) -> bool {
        match self {
            Self::Union => in_subject || in_clip,
            Self::Intersection => in_subject && in_clip,
            Self::Difference => in_subject && !in_clip,
            Self::Xor => in_subject ^ in_clip,
        }
    }
}

/// Polygon contour winding orientation in standard Cartesian coordinates (`+X` right, `+Y` up).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindingOrder {
    /// Counter-clockwise (positive signed shoelace area).
    Ccw,
    /// Clockwise (negative signed shoelace area).
    Cw,
}

impl WindingOrder {
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Ccw => Self::Cw,
            Self::Cw => Self::Ccw,
        }
    }
}

/// Exact signed shoelace area of a closed polygon ring (positive = CCW, negative = CW).
pub fn polygon_signed_area(ring: &[Point2]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        sum += a.cross(b);
    }
    0.5 * sum
}

/// Unsigned area of a closed polygon ring.
#[inline]
pub fn polygon_area(ring: &[Point2]) -> f64 {
    polygon_signed_area(ring).abs()
}

/// Total signed area summed across a multi-contour polygon (outer CCW positive, holes CW negative).
pub fn contours_signed_area(contours: &[Vec<Point2>]) -> f64 {
    contours.iter().map(|c| polygon_signed_area(c)).sum()
}

/// Determine the winding orientation of a closed polygon ring.
#[inline]
pub fn polygon_winding(ring: &[Point2]) -> WindingOrder {
    if polygon_signed_area(ring) >= 0.0 {
        WindingOrder::Ccw
    } else {
        WindingOrder::Cw
    }
}

/// Return a copy of `ring` normalized to `desired` winding orientation.
pub fn normalize_winding(ring: &[Point2], desired: WindingOrder) -> Vec<Point2> {
    let mut out = clean_polygon(ring);
    if out.len() >= 3 && polygon_winding(&out) != desired {
        out.reverse();
    }
    out
}

/// Normalize winding orientations across nested multi-contours (outer boundaries get
/// `outer_winding`, holes at odd nesting depth get `outer_winding.opposite()`, islands inside
/// holes get `outer_winding`, etc.).
pub fn normalize_contours_winding(
    contours: &[Vec<Point2>],
    outer_winding: WindingOrder,
) -> Vec<Vec<Point2>> {
    let cleaned: Vec<Vec<Point2>> = contours
        .iter()
        .map(|c| clean_polygon(c))
        .filter(|c| c.len() >= 3 && polygon_area(c) > 1e-11)
        .collect();

    let mut out = Vec::with_capacity(cleaned.len());
    for (i, ring) in cleaned.iter().enumerate() {
        let probe = ring[0];
        let area_i = polygon_area(ring);
        let mut depth = 0usize;
        for (j, other) in cleaned.iter().enumerate() {
            if i != j && polygon_area(other) > area_i + 1e-9 && point_in_polygon(probe, other) {
                depth += 1;
            }
        }
        let target = if depth.is_multiple_of(2) {
            outer_winding
        } else {
            outer_winding.opposite()
        };
        let mut normalized = ring.clone();
        if polygon_winding(&normalized) != target {
            normalized.reverse();
        }
        out.push(normalized);
    }
    out
}

/// Dan Sunday's exact winding number of `pt` with respect to closed polygon `ring`.
pub fn winding_number_polygon(pt: Point2, ring: &[Point2]) -> i32 {
    let n = ring.len();
    if n < 3 {
        return 0;
    }
    let mut wn = 0i32;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        if a.y <= pt.y {
            if b.y > pt.y && (b - a).cross(pt - a) > 0.0 {
                wn += 1;
            }
        } else if b.y <= pt.y && (b - a).cross(pt - a) < 0.0 {
            wn -= 1;
        }
    }
    wn
}

/// Test whether `pt` lies inside or on the boundary of a single polygon `ring`.
pub fn point_in_polygon(pt: Point2, ring: &[Point2]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    if point_on_polygon_boundary(pt, ring, 1e-9) {
        return true;
    }
    winding_number_polygon(pt, ring) != 0
}

/// Test whether `pt` lies inside a multi-contour region under `fill_rule`.
pub fn point_in_contours(pt: Point2, contours: &[Vec<Point2>], fill_rule: FillRule) -> bool {
    let mut wn = 0i32;
    for ring in contours {
        if ring.len() < 3 {
            continue;
        }
        if point_on_polygon_boundary(pt, ring, 1e-9) {
            return true;
        }
        wn += winding_number_polygon(pt, ring);
    }
    match fill_rule {
        FillRule::NonZero => wn != 0,
        FillRule::EvenOdd => wn.rem_euclid(2) != 0,
    }
}

/// Analytical point-in-path hit-test for any [`VectorPath`] (curves flattened adaptively to
/// `tolerance`) under `fill_rule`.
pub fn point_in_path(pt: Point2, path: &VectorPath, fill_rule: FillRule, tolerance: f64) -> bool {
    if !pt.is_finite() || path.is_empty() {
        return false;
    }
    if let Some(bbox) = path.bounding_box() {
        let pad = tolerance.max(1e-6);
        if pt.x < bbox.x - pad
            || pt.x > bbox.x + bbox.width + pad
            || pt.y < bbox.y - pad
            || pt.y > bbox.y + bbox.height + pad
        {
            return false;
        }
    }
    let contours = flatten_vector_path(path, tolerance);
    point_in_contours(pt, &contours, fill_rule)
}

/// Analytical Sutherland-Hodgman polygon clipping against an arbitrary convex polygon `clip_convex`.
pub fn clip_polygon_sutherland_hodgman(subject: &[Point2], clip_convex: &[Point2]) -> Vec<Point2> {
    let mut output = clean_polygon(subject);
    let mut clipper = clean_polygon(clip_convex);
    if output.len() < 3 || clipper.len() < 3 {
        return Vec::new();
    }
    // Ensure clip polygon is CCW so inside of every clip edge (a -> b) is cross(b - a, p - a) >= 0.
    if polygon_signed_area(&clipper) < 0.0 {
        clipper.reverse();
    }

    let m = clipper.len();
    for i in 0..m {
        let edge_a = clipper[i];
        let edge_b = clipper[(i + 1) % m];
        let edge_dir = edge_b - edge_a;

        let input = std::mem::take(&mut output);
        let Some(&last) = input.last() else {
            return Vec::new();
        };

        let is_inside = |p: Point2| edge_dir.cross(p - edge_a) >= -1e-11;

        let mut prev = last;
        let mut prev_in = is_inside(prev);

        for &curr in &input {
            let curr_in = is_inside(curr);
            if curr_in {
                if !prev_in
                    && let Some(hit) = intersect_line_segment_with_line(prev, curr, edge_a, edge_b)
                {
                    push_unique(&mut output, hit);
                }
                push_unique(&mut output, curr);
            } else if prev_in
                && let Some(hit) = intersect_line_segment_with_line(prev, curr, edge_a, edge_b)
            {
                push_unique(&mut output, hit);
            }
            prev = curr;
            prev_in = curr_in;
        }
    }

    let cleaned = clean_polygon(&output);
    if cleaned.len() >= 3 && polygon_area(&cleaned) > 1e-11 {
        cleaned
    } else {
        Vec::new()
    }
}

/// Fast analytical polygon clipping against an axis-aligned rectangle `rect`.
pub fn clip_rect(polygon: &[Point2], rect: RectPx) -> Vec<Point2> {
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return Vec::new();
    }
    let min_x = rect.x;
    let max_x = rect.x + rect.width;
    let min_y = rect.y;
    let max_y = rect.y + rect.height;

    let mut pts = clean_polygon(polygon);
    if pts.len() < 3 {
        return Vec::new();
    }

    // Clip sequentially against x >= min_x, x <= max_x, y >= min_y, y <= max_y.
    pts = clip_axis_halfplane(
        &pts,
        |p| p.x >= min_x - 1e-11,
        |a, b| {
            let t = (min_x - a.x) / (b.x - a.x);
            Point2::new(min_x, a.y + t * (b.y - a.y))
        },
    );
    pts = clip_axis_halfplane(
        &pts,
        |p| p.x <= max_x + 1e-11,
        |a, b| {
            let t = (max_x - a.x) / (b.x - a.x);
            Point2::new(max_x, a.y + t * (b.y - a.y))
        },
    );
    pts = clip_axis_halfplane(
        &pts,
        |p| p.y >= min_y - 1e-11,
        |a, b| {
            let t = (min_y - a.y) / (b.y - a.y);
            Point2::new(a.x + t * (b.x - a.x), min_y)
        },
    );
    pts = clip_axis_halfplane(
        &pts,
        |p| p.y <= max_y + 1e-11,
        |a, b| {
            let t = (max_y - a.y) / (b.y - a.y);
            Point2::new(a.x + t * (b.x - a.x), max_y)
        },
    );

    let cleaned = clean_polygon(&pts);
    if cleaned.len() >= 3 && polygon_area(&cleaned) > 1e-11 {
        cleaned
    } else {
        Vec::new()
    }
}

/// Flatten a [`VectorPath`] and clip every contour against `rect`.
pub fn clip_path_to_rect(path: &VectorPath, rect: RectPx, tolerance: f64) -> Vec<Vec<Point2>> {
    let contours = flatten_vector_path(path, tolerance);
    contours
        .into_iter()
        .map(|c| clip_rect(&c, rect))
        .filter(|c| c.len() >= 3)
        .collect()
}

/// Convenience wrapper around [`boolean_polygon_op`] for two single-ring polygons.
pub fn boolean_polygon_op_single(
    subject: &[Point2],
    clip: &[Point2],
    op: BooleanOp,
) -> Vec<Vec<Point2>> {
    let s = if subject.len() >= 3 {
        vec![subject.to_vec()]
    } else {
        Vec::new()
    };
    let c = if clip.len() >= 3 {
        vec![clip.to_vec()]
    } else {
        Vec::new()
    };
    boolean_polygon_op(&s, &c, op)
}

/// Exact analytical 2D boolean set operation (`Union`, `Intersection`, `Difference`, `Xor`)
/// between two multi-contour polygons using planar edge subdivision and exact analytical
/// left/right winding classification.
///
/// Output contours are oriented with outer boundaries CCW (positive area) and interior holes
/// CW (negative area), so `contours_signed_area(&result)` equals the exact resulting area.
pub fn boolean_polygon_op(
    subject: &[Vec<Point2>],
    clip: &[Vec<Point2>],
    op: BooleanOp,
) -> Vec<Vec<Point2>> {
    #[derive(Clone, Copy)]
    struct RawEdge {
        a: Point2,
        b: Point2,
        is_subject: bool,
    }

    let mut raw_edges: Vec<RawEdge> = Vec::new();
    let mut subj_edges: Vec<(Point2, Point2)> = Vec::new();
    let mut clip_edges: Vec<(Point2, Point2)> = Vec::new();

    for ring in subject {
        let cleaned = clean_polygon(ring);
        let n = cleaned.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let a = cleaned[i];
            let b = cleaned[(i + 1) % n];
            if a.distance(b) > 1e-10 {
                raw_edges.push(RawEdge {
                    a,
                    b,
                    is_subject: true,
                });
                subj_edges.push((a, b));
            }
        }
    }

    for ring in clip {
        let cleaned = clean_polygon(ring);
        let n = cleaned.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let a = cleaned[i];
            let b = cleaned[(i + 1) % n];
            if a.distance(b) > 1e-10 {
                raw_edges.push(RawEdge {
                    a,
                    b,
                    is_subject: false,
                });
                clip_edges.push((a, b));
            }
        }
    }

    if raw_edges.is_empty() {
        return Vec::new();
    }

    // Step 1: Collect exact split parameters for every segment against every other segment
    // (proper crossings, T-junctions, and collinear endpoint projections).
    let edge_count = raw_edges.len();
    let mut splits: Vec<Vec<f64>> = vec![Vec::new(); edge_count];

    for i in 0..edge_count {
        let ei = raw_edges[i];
        let min_xi = ei.a.x.min(ei.b.x);
        let max_xi = ei.a.x.max(ei.b.x);
        let min_yi = ei.a.y.min(ei.b.y);
        let max_yi = ei.a.y.max(ei.b.y);

        for (j, &ej) in raw_edges.iter().enumerate().skip(i + 1) {
            if max_xi < ej.a.x.min(ej.b.x) - 1e-8
                || min_xi > ej.a.x.max(ej.b.x) + 1e-8
                || max_yi < ej.a.y.min(ej.b.y) - 1e-8
                || min_yi > ej.a.y.max(ej.b.y) + 1e-8
            {
                continue;
            }
            let (left, right) = splits.split_at_mut(j);
            collect_segment_splits(ei.a, ei.b, ej.a, ej.b, &mut left[i], &mut right[0]);
        }
    }

    // Step 2: Weld vertices and merge coincident elementary edges into canonical undirected edges,
    // tracking net directional multiplicity for `subject` and `clip`.
    struct VertexPool {
        pts: Vec<Point2>,
        grid: HashMap<(i64, i64), usize>,
    }

    impl VertexPool {
        fn new() -> Self {
            Self {
                pts: Vec::new(),
                grid: HashMap::new(),
            }
        }

        fn intern(&mut self, p: Point2) -> usize {
            let gx = (p.x * 1e6).round() as i64;
            let gy = (p.y * 1e6).round() as i64;
            // Search 3x3 neighborhood in spatial hash for exact snapping within 1e-6.
            for dx in -1..=1 {
                for dy in -1..=1 {
                    if let Some(&idx) = self.grid.get(&(gx + dx, gy + dy))
                        && self.pts[idx].distance(p) <= 1e-6
                    {
                        return idx;
                    }
                }
            }
            let idx = self.pts.len();
            self.pts.push(p);
            self.grid.insert((gx, gy), idx);
            idx
        }
    }

    #[derive(Clone, Copy)]
    struct CanonicalEdge {
        u: usize, // canonical start vertex (upward if non-horizontal, rightward if horizontal)
        v: usize, // canonical end vertex
        horizontal: bool,
        subj_delta: i32,
        clip_delta: i32,
    }

    let mut pool = VertexPool::new();
    let mut edge_map: HashMap<(usize, usize), usize> = HashMap::new();
    let mut canonical_edges: Vec<CanonicalEdge> = Vec::new();

    for (idx, ei) in raw_edges.iter().enumerate() {
        let mut ts = std::mem::take(&mut splits[idx]);
        ts.push(0.0);
        ts.push(1.0);
        ts.sort_by(f64::total_cmp);
        ts.dedup_by(|a, b| (*a - *b).abs() <= 1e-9);

        for win in ts.windows(2) {
            let p0 = ei.a.lerp(ei.b, win[0]);
            let p1 = ei.a.lerp(ei.b, win[1]);
            let id0 = pool.intern(p0);
            let id1 = pool.intern(p1);
            if id0 == id1 {
                continue;
            }
            let a = pool.pts[id0];
            let b = pool.pts[id1];
            let horizontal = (a.y - b.y).abs() <= 1e-9;

            // Canonical orientation: upward (a.y < b.y) for non-horizontal,
            // rightward (a.x < b.x) for horizontal.
            let forward = if horizontal { a.x < b.x } else { a.y < b.y };
            let (cu, cv, dir) = if forward {
                (id0, id1, 1i32)
            } else {
                (id1, id0, -1i32)
            };

            let entry_idx = if let Some(&existing) = edge_map.get(&(cu, cv)) {
                existing
            } else {
                let new_idx = canonical_edges.len();
                canonical_edges.push(CanonicalEdge {
                    u: cu,
                    v: cv,
                    horizontal,
                    subj_delta: 0,
                    clip_delta: 0,
                });
                edge_map.insert((cu, cv), new_idx);
                new_idx
            };

            if ei.is_subject {
                canonical_edges[entry_idx].subj_delta += dir;
            } else {
                canonical_edges[entry_idx].clip_delta += dir;
            }
        }
    }

    // Step 3: Analytically evaluate left/right winding numbers for both `subject` and `clip`
    // at every canonical edge midpoint and keep directed boundary half-edges where the boolean
    // predicate transitions between interior (LEFT) and exterior (RIGHT).
    let mut half_edges: Vec<(usize, usize)> = Vec::new();

    for ce in &canonical_edges {
        let a = pool.pts[ce.u];
        let b = pool.pts[ce.v];
        let mid = a.lerp(b, 0.5);

        let (subj_left, subj_right) =
            edge_side_windings(mid, a, b, ce.horizontal, ce.subj_delta, &subj_edges);
        let (clip_left, clip_right) =
            edge_side_windings(mid, a, b, ce.horizontal, ce.clip_delta, &clip_edges);

        let res_left = op.eval(subj_left != 0, clip_left != 0);
        let res_right = op.eval(subj_right != 0, clip_right != 0);

        if res_left && !res_right {
            half_edges.push((ce.u, ce.v));
        } else if !res_left && res_right {
            half_edges.push((ce.v, ce.u));
        }
    }

    if half_edges.is_empty() {
        return Vec::new();
    }

    // Step 4: Trace closed boundary rings from directed half-edges by always selecting the
    // sharpest left turn (smallest positive clockwise angle from the backward direction).
    let mut outgoing: HashMap<usize, Vec<usize>> = HashMap::new();
    for (edge_idx, &(from, _)) in half_edges.iter().enumerate() {
        outgoing.entry(from).or_default().push(edge_idx);
    }

    let mut used = vec![false; half_edges.len()];
    let mut rings: Vec<Vec<Point2>> = Vec::new();

    for start_edge in 0..half_edges.len() {
        if used[start_edge] {
            continue;
        }
        let mut ring_verts: Vec<usize> = Vec::new();
        let mut cur_edge = start_edge;
        let start_v = half_edges[start_edge].0;

        loop {
            used[cur_edge] = true;
            let (u, v) = half_edges[cur_edge];
            ring_verts.push(u);

            if v == start_v {
                break;
            }

            let Some(candidates) = outgoing.get(&v) else {
                break;
            };
            let back = pool.pts[u] - pool.pts[v];
            let alpha_back = back.y.atan2(back.x);

            let mut best_next: Option<(f64, usize)> = None;
            for &cand in candidates {
                if used[cand] {
                    continue;
                }
                let w = half_edges[cand].1;
                let fwd = pool.pts[w] - pool.pts[v];
                let alpha_out = fwd.y.atan2(fwd.x);
                let mut cw_angle = (alpha_back - alpha_out).rem_euclid(TAU);
                if cw_angle <= 1e-12 {
                    cw_angle = TAU;
                }
                if best_next.is_none_or(|(ba, _)| cw_angle < ba) {
                    best_next = Some((cw_angle, cand));
                }
            }

            if let Some((_, next_edge)) = best_next {
                cur_edge = next_edge;
            } else {
                break;
            }
        }

        if ring_verts.len() >= 3 {
            let pts: Vec<Point2> = ring_verts.into_iter().map(|id| pool.pts[id]).collect();
            let simplified = simplify_collinear(&pts);
            if simplified.len() >= 3 && polygon_area(&simplified) > 1e-10 {
                rings.push(simplified);
            }
        }
    }

    rings
}

/// Analytically compute `(w_left, w_right)` for canonical edge `a -> b` (with net coincident
/// multiplicity `delta`) against an input polygon's directed edge list `poly_edges`.
fn edge_side_windings(
    mid: Point2,
    a: Point2,
    b: Point2,
    horizontal: bool,
    delta: i32,
    poly_edges: &[(Point2, Point2)],
) -> (i32, i32) {
    if !horizontal {
        // Canonical edge goes upward (a.y < b.y): LEFT is -X, RIGHT is +X.
        // Shoot horizontal +X ray from `mid` strictly to the right to compute `w_right`.
        let mut w_right = 0i32;
        for &(p, q) in poly_edges {
            if is_point_on_segment(mid, p, q, 1e-7) && is_collinear_with(a, b, p, q) {
                continue;
            }
            if p.y <= mid.y && q.y > mid.y {
                let x_hit = p.x + (mid.y - p.y) * (q.x - p.x) / (q.y - p.y);
                if x_hit > mid.x {
                    w_right += 1;
                }
            } else if q.y <= mid.y && p.y > mid.y {
                let x_hit = q.x + (mid.y - q.y) * (p.x - q.x) / (p.y - q.y);
                if x_hit > mid.x {
                    w_right -= 1;
                }
            }
        }
        (w_right + delta, w_right)
    } else {
        // Canonical edge goes rightward (a.x < b.x): LEFT is +Y (above), RIGHT is -Y (below).
        // Shoot vertical +Y ray from `mid` strictly upward to compute `w_left`.
        let mut w_left = 0i32;
        for &(p, q) in poly_edges {
            if is_point_on_segment(mid, p, q, 1e-7) && is_collinear_with(a, b, p, q) {
                continue;
            }
            if q.x <= mid.x && p.x > mid.x {
                // Edge crosses x = mid.x going leftward -> CCW (+1).
                let y_hit = q.y + (mid.x - q.x) * (p.y - q.y) / (p.x - q.x);
                if y_hit > mid.y {
                    w_left += 1;
                }
            } else if p.x <= mid.x && q.x > mid.x {
                // Edge crosses x = mid.x going rightward -> CW (-1).
                let y_hit = p.y + (mid.x - p.x) * (q.y - p.y) / (q.x - p.x);
                if y_hit > mid.y {
                    w_left -= 1;
                }
            }
        }
        (w_left, w_left - delta)
    }
}

fn collect_segment_splits(
    a0: Point2,
    a1: Point2,
    b0: Point2,
    b1: Point2,
    splits_a: &mut Vec<f64>,
    splits_b: &mut Vec<f64>,
) {
    let r = a1 - a0;
    let s = b1 - b0;
    let r_len_sq = r.length_sq();
    let s_len_sq = s.length_sq();
    if r_len_sq <= 1e-18 || s_len_sq <= 1e-18 {
        return;
    }
    let denom = r.cross(s);
    let qp = b0 - a0;

    if denom.abs() > 1e-11 * (r_len_sq * s_len_sq).sqrt() {
        let t = qp.cross(s) / denom;
        let u = qp.cross(r) / denom;
        if (-1e-9..=1.0 + 1e-9).contains(&t) && (-1e-9..=1.0 + 1e-9).contains(&u) {
            if t > 1e-9 && t < 1.0 - 1e-9 {
                splits_a.push(t);
            }
            if u > 1e-9 && u < 1.0 - 1e-9 {
                splits_b.push(u);
            }
        }
    } else {
        // Parallel or collinear: check if collinear, then project each segment's endpoints onto the other.
        let dist_sq = {
            let c = qp.cross(r);
            (c * c) / r_len_sq
        };
        if dist_sq <= 1e-14 {
            for &pt in &[b0, b1] {
                let t = (pt - a0).dot(r) / r_len_sq;
                if t > 1e-9 && t < 1.0 - 1e-9 {
                    splits_a.push(t);
                }
            }
            for &pt in &[a0, a1] {
                let u = (pt - b0).dot(s) / s_len_sq;
                if u > 1e-9 && u < 1.0 - 1e-9 {
                    splits_b.push(u);
                }
            }
        }
    }
}

fn is_collinear_with(a: Point2, b: Point2, p: Point2, q: Point2) -> bool {
    let r = b - a;
    let s = q - p;
    let scale = r.length() * s.length();
    if scale <= 1e-18 {
        return false;
    }
    r.cross(s).abs() <= 1e-7 * scale
}

fn is_point_on_segment(pt: Point2, a: Point2, b: Point2, tol: f64) -> bool {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-18 {
        return pt.distance(a) <= tol;
    }
    let ap = pt - a;
    let t = ap.dot(ab) / len_sq;
    if t < -1e-7 || t > 1.0 + 1e-7 {
        return false;
    }
    let proj = a + ab * t.clamp(0.0, 1.0);
    pt.distance(proj) <= tol
}

fn point_on_polygon_boundary(pt: Point2, ring: &[Point2], tol: f64) -> bool {
    let n = ring.len();
    for i in 0..n {
        if is_point_on_segment(pt, ring[i], ring[(i + 1) % n], tol) {
            return true;
        }
    }
    false
}

fn clip_axis_halfplane<F, I>(input: &[Point2], inside: F, intersect: I) -> Vec<Point2>
where
    F: Fn(Point2) -> bool,
    I: Fn(Point2, Point2) -> Point2,
{
    let Some(&last) = input.last() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(input.len() + 2);
    let mut prev = last;
    let mut prev_in = inside(prev);

    for &curr in input {
        let curr_in = inside(curr);
        if curr_in {
            if !prev_in {
                push_unique(&mut out, intersect(prev, curr));
            }
            push_unique(&mut out, curr);
        } else if prev_in {
            push_unique(&mut out, intersect(prev, curr));
        }
        prev = curr;
        prev_in = curr_in;
    }
    out
}

fn intersect_line_segment_with_line(
    p0: Point2,
    p1: Point2,
    line_a: Point2,
    line_b: Point2,
) -> Option<Point2> {
    let r = p1 - p0;
    let s = line_b - line_a;
    let denom = r.cross(s);
    if denom.abs() <= 1e-12 {
        return None;
    }
    let t = (line_a - p0).cross(s) / denom;
    Some(p0 + r * t.clamp(0.0, 1.0))
}

fn push_unique(out: &mut Vec<Point2>, p: Point2) {
    if out.last().is_none_or(|last| last.distance(p) > 1e-9) {
        out.push(p);
    }
}

fn clean_polygon(ring: &[Point2]) -> Vec<Point2> {
    let mut out: Vec<Point2> = Vec::with_capacity(ring.len());
    for &p in ring {
        if p.is_finite() {
            push_unique(&mut out, p);
        }
    }
    while out.len() >= 2
        && let (Some(first), Some(&last)) = (out.first(), out.last())
        && first.distance(last) <= 1e-9
    {
        out.pop();
    }
    out
}

fn simplify_collinear(ring: &[Point2]) -> Vec<Point2> {
    let mut pts = clean_polygon(ring);
    let mut changed = true;
    while changed && pts.len() >= 3 {
        changed = false;
        let n = pts.len();
        let mut next = Vec::with_capacity(n);
        for i in 0..n {
            let prev = pts[(i + n - 1) % n];
            let curr = pts[i];
            let succ = pts[(i + 1) % n];
            let v1 = curr - prev;
            let v2 = succ - curr;
            let area2 = v1.cross(v2).abs();
            if area2 <= 1e-9 * v1.length() * v2.length() && v1.dot(v2) >= 0.0 {
                changed = true;
            } else {
                next.push(curr);
            }
        }
        pts = next;
    }
    pts
}

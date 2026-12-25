//! 2D Computational Geometry, Polygon Boolean Operations, Cubic Bézier Arc-Length
//! Parameterization, Dashed-Stroke Expansion & Path Offsetting.

use crate::paint::{FillRule, LineCap, LineJoin, PathVerb, StrokeStyle, VectorPath};
use std::f64::consts::{PI, TAU};

const GEOM_EPS: f64 = 1e-8;
const VERTEX_SNAP_EPS: f64 = 1e-6;

/// Polygon winding orientation in standard mathematical coordinates (`signed_area > 0` = `Ccw`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindingOrder {
    /// Positive shoelace area (`sum(x_i * y_{i+1} - x_{i+1} * y_i) > 0`).
    Ccw,
    /// Negative shoelace area (`sum(x_i * y_{i+1} - x_{i+1} * y_i) < 0`).
    Cw,
}

/// Set-theoretic 2D boolean operation on closed polygons or paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BooleanOp {
    Union,
    Intersection,
    Difference,
    Xor,
}

// ── Area, Winding & Centroid ─────────────────────────────────────────────────

/// Compute signed area via the shoelace formula (`> 0` for `Ccw`, `< 0` for `Cw`).
pub fn polygon_signed_area(pts: &[(f64, f64)]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % n];
        sum += x0 * y1 - x1 * y0;
    }
    0.5 * sum
}

/// Compute unsigned (non-negative) polygon area.
pub fn polygon_area(pts: &[(f64, f64)]) -> f64 {
    polygon_signed_area(pts).abs()
}

/// Determine the winding order of a simple polygon.
pub fn polygon_winding(pts: &[(f64, f64)]) -> WindingOrder {
    if polygon_signed_area(pts) >= 0.0 {
        WindingOrder::Ccw
    } else {
        WindingOrder::Cw
    }
}

/// Return a copy of `pts` normalized to `target` winding order (removing duplicate closing point).
pub fn normalize_winding(pts: &[(f64, f64)], target: WindingOrder) -> Vec<(f64, f64)> {
    let mut cleaned = clean_polygon_ring(pts);
    if cleaned.len() < 3 {
        return cleaned;
    }
    if polygon_winding(&cleaned) != target {
        cleaned.reverse();
    }
    cleaned
}

/// Test whether a simple polygon is convex (allowing collinear consecutive edges).
pub fn is_convex_polygon(pts: &[(f64, f64)]) -> bool {
    let ring = clean_polygon_ring(pts);
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut sign = 0.0f64;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        let c = ring[(i + 2) % n];
        let cross = (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0);
        if cross.abs() > GEOM_EPS {
            if sign == 0.0 {
                sign = cross.signum();
            } else if cross.signum() != sign {
                return false;
            }
        }
    }
    sign != 0.0
}

/// Compute the area-weighted centroid of a non-degenerate polygon.
pub fn polygon_centroid(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    let ring = clean_polygon_ring(pts);
    let n = ring.len();
    if n < 3 {
        return None;
    }
    let mut area2 = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..n {
        let (x0, y0) = ring[i];
        let (x1, y1) = ring[(i + 1) % n];
        let cross = x0 * y1 - x1 * y0;
        area2 += cross;
        cx += (x0 + x1) * cross;
        cy += (y0 + y1) * cross;
    }
    if area2.abs() <= 1e-12 {
        return None;
    }
    let factor = 1.0 / (3.0 * area2);
    Some((cx * factor, cy * factor))
}

fn clean_polygon_ring(pts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &(x, y) in pts {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        if let Some(&(px, py)) = out.last()
            && (x - px).hypot(y - py) <= VERTEX_SNAP_EPS
        {
            continue;
        }
        out.push((x, y));
    }
    while out.len() >= 2 {
        let first = out[0];
        let Some(&last) = out.last() else {
            break;
        };
        if (first.0 - last.0).hypot(first.1 - last.1) <= VERTEX_SNAP_EPS {
            out.pop();
        } else {
            break;
        }
    }
    out
}

fn simplify_collinear_ring(pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let mut cur = clean_polygon_ring(&pts);
    let mut changed = true;
    while changed && cur.len() >= 3 {
        changed = false;
        let n = cur.len();
        let mut next = Vec::with_capacity(n);
        for i in 0..n {
            let prev = cur[(i + n - 1) % n];
            let p = cur[i];
            let nxt = cur[(i + 1) % n];
            let dx1 = p.0 - prev.0;
            let dy1 = p.1 - prev.1;
            let dx2 = nxt.0 - p.0;
            let dy2 = nxt.1 - p.1;
            let len1 = dx1.hypot(dy1);
            let len2 = dx2.hypot(dy2);
            if len1 <= VERTEX_SNAP_EPS || len2 <= VERTEX_SNAP_EPS {
                changed = true;
                continue;
            }
            let cross = (dx1 * dy2 - dy1 * dx2).abs() / (len1 * len2);
            let dot = (dx1 * dx2 + dy1 * dy2) / (len1 * len2);
            if cross <= 1e-7 && dot > 0.0 {
                changed = true;
                continue;
            }
            next.push(p);
        }
        cur = next;
    }
    cur
}

// ── Point-in-Polygon & Point-in-Path ─────────────────────────────────────────

#[inline]
fn is_left(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> f64 {
    (b.0 - a.0) * (p.1 - a.1) - (p.0 - a.0) * (b.1 - a.1)
}

/// Ray-casting even-odd point-in-polygon test.
pub fn point_in_polygon_even_odd(pt: (f64, f64), poly: &[(f64, f64)]) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let (px, py) = pt;
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let crosses = (yi > py) != (yj > py);
        if crosses {
            let x_intersect = xj + (py - yj) * (xi - xj) / (yi - yj);
            if px < x_intersect {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Winding-number count for `pt` with respect to a single closed polygon ring (Dan Sunday).
pub fn polygon_winding_number(pt: (f64, f64), poly: &[(f64, f64)]) -> i32 {
    let n = poly.len();
    if n < 3 {
        return 0;
    }
    let mut wn = 0i32;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if a.1 <= pt.1 {
            if b.1 > pt.1 && is_left(a, b, pt) > 0.0 {
                wn += 1;
            }
        } else if b.1 <= pt.1 && is_left(a, b, pt) < 0.0 {
            wn -= 1;
        }
    }
    wn
}

/// Non-zero winding rule point-in-polygon test.
pub fn point_in_polygon_non_zero(pt: (f64, f64), poly: &[(f64, f64)]) -> bool {
    polygon_winding_number(pt, poly) != 0
}

/// Point-in-path hit test supporting both [`FillRule::EvenOdd`] and [`FillRule::NonZero`].
pub fn point_in_path(
    pt: (f64, f64),
    path: &VectorPath,
    fill_rule: FillRule,
    flatten_tol: f64,
) -> bool {
    let contours = path.flatten(flatten_tol);
    match fill_rule {
        FillRule::EvenOdd => {
            let mut inside = false;
            for c in &contours {
                let ring = clean_polygon_ring(c);
                if point_in_polygon_even_odd(pt, &ring) {
                    inside = !inside;
                }
            }
            inside
        }
        FillRule::NonZero => {
            let mut wn = 0i32;
            for c in &contours {
                let ring = clean_polygon_ring(c);
                wn += polygon_winding_number(pt, &ring);
            }
            wn != 0
        }
    }
}

// ── Sutherland-Hodgman Convex Polygon Clipping ───────────────────────────────

/// Clip an arbitrary polygon `subject` against a convex polygon `clip_convex` using the
/// Sutherland-Hodgman half-plane clipping algorithm.
pub fn clip_polygon_sutherland_hodgman(
    subject: &[(f64, f64)],
    clip_convex: &[(f64, f64)],
) -> Vec<(f64, f64)> {
    let mut output = clean_polygon_ring(subject);
    let clip = normalize_winding(clip_convex, WindingOrder::Ccw);
    if output.len() < 3 || clip.len() < 3 {
        return Vec::new();
    }

    for i in 0..clip.len() {
        let edge_a = clip[i];
        let edge_b = clip[(i + 1) % clip.len()];
        let input = std::mem::take(&mut output);
        let Some(&last) = input.last() else {
            break;
        };
        let mut prev = last;
        let mut prev_inside = is_left(edge_a, edge_b, prev) >= -GEOM_EPS;

        for &curr in &input {
            let curr_inside = is_left(edge_a, edge_b, curr) >= -GEOM_EPS;
            if curr_inside {
                if !prev_inside
                    && let Some(inter) = line_segment_intersect_infinite(prev, curr, edge_a, edge_b)
                {
                    output.push(inter);
                }
                output.push(curr);
            } else if prev_inside
                && let Some(inter) = line_segment_intersect_infinite(prev, curr, edge_a, edge_b)
            {
                output.push(inter);
            }
            prev = curr;
            prev_inside = curr_inside;
        }
    }

    simplify_collinear_ring(output)
}

fn line_segment_intersect_infinite(
    p1: (f64, f64),
    p2: (f64, f64),
    l1: (f64, f64),
    l2: (f64, f64),
) -> Option<(f64, f64)> {
    let d1x = p2.0 - p1.0;
    let d1y = p2.1 - p1.1;
    let d2x = l2.0 - l1.0;
    let d2y = l2.1 - l1.1;
    let denom = d1x * d2y - d1y * d2x;
    if denom.abs() <= 1e-12 {
        return None;
    }
    let t = ((l1.0 - p1.0) * d2y - (l1.1 - p1.1) * d2x) / denom;
    Some((p1.0 + t * d1x, p1.1 + t * d1y))
}

// ── General 2D Boolean Polygon Clipping (Weiler-Atherton / Planar Subdivision) ─

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeRelation {
    Outside,
    Inside,
    OnSameDir,
    OnOppDir,
}

/// Compute exact 2D boolean operation (`Union`, `Intersection`, `Difference`, `Xor`) between two
/// general simple polygons (convex or concave, overlapping, disjoint, contained, or sharing edges).
///
/// Outer boundaries are returned with `WindingOrder::Ccw` (positive signed area) and any resulting
/// holes are returned with `WindingOrder::Cw` (negative signed area), so the sum of
/// [`polygon_signed_area`] across all returned rings equals the exact net boolean area.
pub fn clip_polygon_weiler_atherton(
    subject: &[(f64, f64)],
    clip: &[(f64, f64)],
    op: BooleanOp,
) -> Vec<Vec<(f64, f64)>> {
    boolean_op_polygons(subject, clip, op)
}

/// General 2D polygon boolean operation (`Union`, `Intersection`, `Difference`, `Xor`).
pub fn boolean_op_polygons(
    poly_a: &[(f64, f64)],
    poly_b: &[(f64, f64)],
    op: BooleanOp,
) -> Vec<Vec<(f64, f64)>> {
    let a = simplify_collinear_ring(normalize_winding(poly_a, WindingOrder::Ccw));
    let b = simplify_collinear_ring(normalize_winding(poly_b, WindingOrder::Ccw));

    let a_valid = a.len() >= 3 && polygon_area(&a) > 1e-9;
    let b_valid = b.len() >= 3 && polygon_area(&b) > 1e-9;
    match (a_valid, b_valid) {
        (false, false) => return Vec::new(),
        (true, false) => {
            return match op {
                BooleanOp::Union | BooleanOp::Difference | BooleanOp::Xor => vec![a],
                BooleanOp::Intersection => Vec::new(),
            };
        }
        (false, true) => {
            return match op {
                BooleanOp::Union | BooleanOp::Xor => vec![b],
                BooleanOp::Intersection | BooleanOp::Difference => Vec::new(),
            };
        }
        (true, true) => {}
    }

    // 1. Subdivide all edges of A against B, and all edges of B against A.
    let segs_a = subdivide_polygon_edges(&a, &b);
    let segs_b = subdivide_polygon_edges(&b, &a);

    // 2. Classify each directed sub-segment against the opposite polygon.
    let mut kept_edges: Vec<((f64, f64), (f64, f64))> =
        Vec::with_capacity(segs_a.len() + segs_b.len());

    for &(u, v) in &segs_a {
        let rel = classify_subsegment(u, v, &b, &segs_b);
        match op {
            BooleanOp::Union => {
                if matches!(rel, EdgeRelation::Outside | EdgeRelation::OnSameDir) {
                    kept_edges.push((u, v));
                }
            }
            BooleanOp::Intersection => {
                if matches!(rel, EdgeRelation::Inside | EdgeRelation::OnSameDir) {
                    kept_edges.push((u, v));
                }
            }
            BooleanOp::Difference => {
                if matches!(rel, EdgeRelation::Outside | EdgeRelation::OnOppDir) {
                    kept_edges.push((u, v));
                }
            }
            BooleanOp::Xor => match rel {
                EdgeRelation::Outside => kept_edges.push((u, v)),
                EdgeRelation::Inside => kept_edges.push((v, u)),
                EdgeRelation::OnSameDir | EdgeRelation::OnOppDir => {}
            },
        }
    }

    for &(u, v) in &segs_b {
        let rel = classify_subsegment(u, v, &a, &segs_a);
        match op {
            BooleanOp::Union => {
                if rel == EdgeRelation::Outside {
                    kept_edges.push((u, v));
                }
            }
            BooleanOp::Intersection => {
                if rel == EdgeRelation::Inside {
                    kept_edges.push((u, v));
                }
            }
            BooleanOp::Difference => {
                if rel == EdgeRelation::Inside {
                    kept_edges.push((v, u));
                }
            }
            BooleanOp::Xor => match rel {
                EdgeRelation::Outside => kept_edges.push((u, v)),
                EdgeRelation::Inside => kept_edges.push((v, u)),
                EdgeRelation::OnSameDir | EdgeRelation::OnOppDir => {}
            },
        }
    }

    if kept_edges.is_empty() {
        return Vec::new();
    }

    // 3. Assemble non-crossing closed loops from the directed half-edge set.
    trace_directed_loops(&kept_edges)
}

/// Apply a boolean operation to two [`VectorPath`]s by flattening curves to `flatten_tol` and
/// returning the resulting combined [`VectorPath`].
pub fn boolean_op_paths(
    path_a: &VectorPath,
    path_b: &VectorPath,
    op: BooleanOp,
    flatten_tol: f64,
) -> VectorPath {
    let contours_a = path_a.flatten(flatten_tol);
    let contours_b = path_b.flatten(flatten_tol);
    let poly_a = contours_a
        .into_iter()
        .max_by(|x, y| polygon_area(x).total_cmp(&polygon_area(y)))
        .unwrap_or_default();
    let poly_b = contours_b
        .into_iter()
        .max_by(|x, y| polygon_area(x).total_cmp(&polygon_area(y)))
        .unwrap_or_default();

    let rings = boolean_op_polygons(&poly_a, &poly_b, op);
    let mut out = VectorPath::new();
    for ring in rings {
        if let Some(&(x0, y0)) = ring.first() {
            out.move_to(x0, y0);
            for &(x, y) in &ring[1..] {
                out.line_to(x, y);
            }
            out.close();
        }
    }
    out
}

fn subdivide_polygon_edges(
    subject: &[(f64, f64)],
    other: &[(f64, f64)],
) -> Vec<((f64, f64), (f64, f64))> {
    let n_s = subject.len();
    let n_o = other.len();
    let mut out = Vec::with_capacity(n_s * 2);

    for i in 0..n_s {
        let a0 = subject[i];
        let a1 = subject[(i + 1) % n_s];
        let dx = a1.0 - a0.0;
        let dy = a1.1 - a0.1;
        let len = dx.hypot(dy);
        if len <= VERTEX_SNAP_EPS {
            continue;
        }
        let mut ts = vec![0.0_f64, 1.0_f64];

        for j in 0..n_o {
            let b0 = other[j];
            let b1 = other[(j + 1) % n_o];
            // Check proper intersection or overlap
            if let Some(t) = segment_intersection_param(a0, a1, b0, b1) {
                ts.push(t.clamp(0.0, 1.0));
            }
            // Check if endpoints b0 / b1 lie on segment (a0, a1)
            if let Some(t) = point_on_segment_param(b0, a0, a1, VERTEX_SNAP_EPS) {
                ts.push(t);
            }
            if let Some(t) = point_on_segment_param(b1, a0, a1, VERTEX_SNAP_EPS) {
                ts.push(t);
            }
        }

        ts.sort_by(|x, y| x.total_cmp(y));
        let mut uniq: Vec<f64> = Vec::with_capacity(ts.len());
        for t in ts {
            if uniq
                .last()
                .is_none_or(|&prev| (t - prev) * len > VERTEX_SNAP_EPS)
            {
                uniq.push(t);
            }
        }
        if let Some(last) = uniq.last_mut() {
            *last = 1.0;
        }

        for w in uniq.windows(2) {
            let p0 = (a0.0 + dx * w[0], a0.1 + dy * w[0]);
            let p1 = (a0.0 + dx * w[1], a0.1 + dy * w[1]);
            if (p1.0 - p0.0).hypot(p1.1 - p0.1) > VERTEX_SNAP_EPS {
                out.push((p0, p1));
            }
        }
    }
    out
}

fn segment_intersection_param(
    a0: (f64, f64),
    a1: (f64, f64),
    b0: (f64, f64),
    b1: (f64, f64),
) -> Option<f64> {
    let r = (a1.0 - a0.0, a1.1 - a0.1);
    let s = (b1.0 - b0.0, b1.1 - b0.1);
    let rxs = r.0 * s.1 - r.1 * s.0;
    if rxs.abs() <= 1e-11 {
        return None;
    }
    let qp = (b0.0 - a0.0, b0.1 - a0.1);
    let t = (qp.0 * s.1 - qp.1 * s.0) / rxs;
    let u = (qp.0 * r.1 - qp.1 * r.0) / rxs;
    if (-1e-7..=1.0 + 1e-7).contains(&t) && (-1e-7..=1.0 + 1e-7).contains(&u) {
        Some(t.clamp(0.0, 1.0))
    } else {
        None
    }
}

fn point_on_segment_param(p: (f64, f64), a: (f64, f64), b: (f64, f64), eps: f64) -> Option<f64> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-18 {
        return None;
    }
    let len = len_sq.sqrt();
    let cross = ((p.0 - a.0) * dy - (p.1 - a.1) * dx).abs() / len;
    if cross > eps {
        return None;
    }
    let t = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq;
    if t >= -eps / len && t <= 1.0 + eps / len {
        Some(t.clamp(0.0, 1.0))
    } else {
        None
    }
}

type Segment2D = ((f64, f64), (f64, f64));

fn classify_subsegment(
    u: (f64, f64),
    v: (f64, f64),
    other_poly: &[(f64, f64)],
    other_segs: &[Segment2D],
) -> EdgeRelation {
    let mid = ((u.0 + v.0) * 0.5, (u.1 + v.1) * 0.5);
    let du = (v.0 - u.0, v.1 - u.1);

    for &(ou, ov) in other_segs {
        let omid = ((ou.0 + ov.0) * 0.5, (ou.1 + ov.1) * 0.5);
        if (mid.0 - omid.0).hypot(mid.1 - omid.1) <= VERTEX_SNAP_EPS * 2.0 {
            let same_ends = ((u.0 - ou.0).hypot(u.1 - ou.1) <= VERTEX_SNAP_EPS * 2.0
                && (v.0 - ov.0).hypot(v.1 - ov.1) <= VERTEX_SNAP_EPS * 2.0)
                || ((u.0 - ov.0).hypot(u.1 - ov.1) <= VERTEX_SNAP_EPS * 2.0
                    && (v.0 - ou.0).hypot(v.1 - ou.1) <= VERTEX_SNAP_EPS * 2.0);
            if same_ends {
                let dov = (ov.0 - ou.0, ov.1 - ou.1);
                return if du.0 * dov.0 + du.1 * dov.1 >= 0.0 {
                    EdgeRelation::OnSameDir
                } else {
                    EdgeRelation::OnOppDir
                };
            }
        }
    }

    if point_in_polygon_non_zero(mid, other_poly) {
        EdgeRelation::Inside
    } else {
        EdgeRelation::Outside
    }
}

fn trace_directed_loops(edges: &[Segment2D]) -> Vec<Vec<(f64, f64)>> {
    // Intern vertices within VERTEX_SNAP_EPS so floating-point endpoints connect cleanly.
    let mut verts: Vec<(f64, f64)> = Vec::new();
    let mut intern = |pt: (f64, f64)| -> usize {
        for (idx, &existing) in verts.iter().enumerate() {
            if (existing.0 - pt.0).hypot(existing.1 - pt.1) <= VERTEX_SNAP_EPS * 2.0 {
                return idx;
            }
        }
        let id = verts.len();
        verts.push(pt);
        id
    };

    let mut dir_edges: Vec<(usize, usize)> = Vec::with_capacity(edges.len());
    for &(u, v) in edges {
        let ui = intern(u);
        let vi = intern(v);
        if ui != vi {
            dir_edges.push((ui, vi));
        }
    }

    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); verts.len()];
    for (edge_idx, &(u, _)) in dir_edges.iter().enumerate() {
        outgoing[u].push(edge_idx);
    }

    let mut used = vec![false; dir_edges.len()];
    let mut loops: Vec<Vec<(f64, f64)>> = Vec::new();

    for start_edge in 0..dir_edges.len() {
        if used[start_edge] {
            continue;
        }
        let mut ring_pts: Vec<(f64, f64)> = Vec::new();
        let mut cur_edge = start_edge;
        let start_vertex = dir_edges[start_edge].0;
        let mut steps = 0usize;
        let max_steps = dir_edges.len() + 2;

        loop {
            if used[cur_edge] || steps > max_steps {
                break;
            }
            used[cur_edge] = true;
            steps += 1;
            let (u, v) = dir_edges[cur_edge];
            ring_pts.push(verts[u]);
            if v == start_vertex {
                break;
            }

            // Pick the unused outgoing edge at `v` minimizing clockwise angle from back-vector (u - v).
            let back_angle = (verts[u].1 - verts[v].1).atan2(verts[u].0 - verts[v].0);
            let mut best_next: Option<(f64, usize)> = None;
            for &cand in &outgoing[v] {
                if used[cand] {
                    continue;
                }
                let (_, w) = dir_edges[cand];
                let out_angle = (verts[w].1 - verts[v].1).atan2(verts[w].0 - verts[v].0);
                let mut cw_delta = (back_angle - out_angle).rem_euclid(TAU);
                if cw_delta < 1e-9 {
                    cw_delta = TAU;
                }
                if best_next.is_none_or(|(best_d, _)| cw_delta < best_d) {
                    best_next = Some((cw_delta, cand));
                }
            }

            match best_next {
                Some((_, nxt)) => cur_edge = nxt,
                None => break,
            }
        }

        let simplified = simplify_collinear_ring(ring_pts);
        if simplified.len() >= 3 && polygon_area(&simplified) > 1e-7 {
            loops.push(simplified);
        }
    }

    loops
}

// ── Cubic Bézier Arc-Length Parameterization ─────────────────────────────────

/// 5-point Gauss-Legendre quadrature nodes and weights on `[-1, 1]`.
const GAUSS5_NODES: [f64; 5] = [
    -0.906_179_845_938_664,
    -0.538_469_310_105_683_1,
    0.0,
    0.538_469_310_105_683_1,
    0.906_179_845_938_664,
];
const GAUSS5_WEIGHTS: [f64; 5] = [
    0.236_926_885_056_189_1,
    0.478_628_670_499_366_5,
    0.568_888_888_888_888_9,
    0.478_628_670_499_366_5,
    0.236_926_885_056_189_1,
];

/// Analytical 2D cubic Bézier curve with high-precision Gauss-Legendre arc-length parameterization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub p0: (f64, f64),
    pub p1: (f64, f64),
    pub p2: (f64, f64),
    pub p3: (f64, f64),
}

impl CubicBezier {
    pub const fn new(p0: (f64, f64), p1: (f64, f64), p2: (f64, f64), p3: (f64, f64)) -> Self {
        Self { p0, p1, p2, p3 }
    }

    /// Exact degree elevation of a quadratic Bézier `(q0, q1, q2)` into a cubic Bézier.
    pub fn from_quadratic(q0: (f64, f64), q1: (f64, f64), q2: (f64, f64)) -> Self {
        Self {
            p0: q0,
            p1: (
                q0.0 + (2.0 / 3.0) * (q1.0 - q0.0),
                q0.1 + (2.0 / 3.0) * (q1.1 - q0.1),
            ),
            p2: (
                q2.0 + (2.0 / 3.0) * (q1.0 - q2.0),
                q2.1 + (2.0 / 3.0) * (q1.1 - q2.1),
            ),
            p3: q2,
        }
    }

    /// Evaluate position `B(t)` at parameter `t in [0, 1]`.
    pub fn eval(&self, t: f64) -> (f64, f64) {
        let mt = 1.0 - t;
        let mt2 = mt * mt;
        let t2 = t * t;
        let a = mt2 * mt;
        let b = 3.0 * mt2 * t;
        let c = 3.0 * mt * t2;
        let d = t2 * t;
        (
            a * self.p0.0 + b * self.p1.0 + c * self.p2.0 + d * self.p3.0,
            a * self.p0.1 + b * self.p1.1 + c * self.p2.1 + d * self.p3.1,
        )
    }

    /// Evaluate first derivative `B'(t)`.
    pub fn derivative(&self, t: f64) -> (f64, f64) {
        let mt = 1.0 - t;
        let a = 3.0 * mt * mt;
        let b = 6.0 * mt * t;
        let c = 3.0 * t * t;
        (
            a * (self.p1.0 - self.p0.0) + b * (self.p2.0 - self.p1.0) + c * (self.p3.0 - self.p2.0),
            a * (self.p1.1 - self.p0.1) + b * (self.p2.1 - self.p1.1) + c * (self.p3.1 - self.p2.1),
        )
    }

    /// Evaluate unit tangent vector at `t` (falls back to chord direction at degenerate cusps).
    pub fn tangent(&self, t: f64) -> (f64, f64) {
        let d = self.derivative(t);
        let len = d.0.hypot(d.1);
        if len > 1e-12 {
            (d.0 / len, d.1 / len)
        } else {
            let cx = self.p3.0 - self.p0.0;
            let cy = self.p3.1 - self.p0.1;
            let clen = cx.hypot(cy);
            if clen > 1e-12 {
                (cx / clen, cy / clen)
            } else {
                (1.0, 0.0)
            }
        }
    }

    /// Evaluate unit left normal vector at `t`.
    pub fn normal(&self, t: f64) -> (f64, f64) {
        let (tx, ty) = self.tangent(t);
        (-ty, tx)
    }

    /// Compute speed `|B'(t)|`.
    #[inline]
    pub fn speed(&self, t: f64) -> f64 {
        let (dx, dy) = self.derivative(t);
        dx.hypot(dy)
    }

    /// Arc length from `t = 0` to `t` using composite 5-point Gauss-Legendre quadrature (4 panels).
    pub fn arc_length(&self, t_end: f64) -> f64 {
        let t = t_end.clamp(0.0, 1.0);
        if t <= 1e-12 {
            return 0.0;
        }
        const PANELS: usize = 4;
        let h = t / (PANELS as f64);
        let mut total = 0.0;
        for panel in 0..PANELS {
            let a = (panel as f64) * h;
            let b = a + h;
            let mid = 0.5 * (a + b);
            let half = 0.5 * (b - a);
            let mut sum = 0.0;
            for k in 0..5 {
                sum += GAUSS5_WEIGHTS[k] * self.speed(mid + half * GAUSS5_NODES[k]);
            }
            total += half * sum;
        }
        total
    }

    /// Total arc length of the cubic Bézier segment over `[0, 1]`.
    pub fn total_arc_length(&self) -> f64 {
        self.arc_length(1.0)
    }

    /// Invert arc length `s -> t` using Newton-Raphson with bracketed bisection fallback.
    pub fn t_at_arc_length(&self, target_s: f64) -> f64 {
        let total = self.total_arc_length();
        if total <= 1e-12 || target_s <= 0.0 {
            return 0.0;
        }
        if target_s >= total {
            return 1.0;
        }
        let mut lo = 0.0_f64;
        let mut hi = 1.0_f64;
        let mut t = (target_s / total).clamp(0.0, 1.0);

        for _ in 0..16 {
            let s = self.arc_length(t);
            let err = s - target_s;
            if err.abs() <= 1e-7 * total.max(1.0) {
                return t;
            }
            if err < 0.0 {
                lo = t;
            } else {
                hi = t;
            }
            let spd = self.speed(t);
            let next_t = if spd > 1e-9 {
                t - err / spd
            } else {
                0.5 * (lo + hi)
            };
            t = if next_t > lo && next_t < hi {
                next_t
            } else {
                0.5 * (lo + hi)
            };
        }
        t
    }

    /// Sample point at arc-length distance `s`.
    pub fn point_at_arc_length(&self, s: f64) -> (f64, f64) {
        self.eval(self.t_at_arc_length(s))
    }

    /// Exact de Casteljau split at parameter `t`, returning `(left_curve, right_curve)`.
    pub fn split_at(&self, t: f64) -> (Self, Self) {
        let lerp = |a: (f64, f64), b: (f64, f64)| (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        let q0 = lerp(self.p0, self.p1);
        let q1 = lerp(self.p1, self.p2);
        let q2 = lerp(self.p2, self.p3);
        let r0 = lerp(q0, q1);
        let r1 = lerp(q1, q2);
        let s = lerp(r0, r1);
        (Self::new(self.p0, q0, r0, s), Self::new(s, r1, q2, self.p3))
    }

    /// Extract exact cubic Bézier subsegment on `[t0, t1]`.
    pub fn subsegment(&self, t0: f64, t1: f64) -> Self {
        let a = t0.clamp(0.0, 1.0);
        let b = t1.clamp(a, 1.0);
        let (_, right) = self.split_at(a);
        let rel = if (1.0 - a) > 1e-12 {
            ((b - a) / (1.0 - a)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let (mid, _) = right.split_at(rel);
        mid
    }
}

#[derive(Debug, Clone, Copy)]
enum PathSegment {
    Line((f64, f64), (f64, f64)),
    Cubic(CubicBezier),
}

impl PathSegment {
    fn arc_length(&self) -> f64 {
        match *self {
            Self::Line(a, b) => (b.0 - a.0).hypot(b.1 - a.1),
            Self::Cubic(c) => c.total_arc_length(),
        }
    }

    fn eval_at_distance(&self, s: f64) -> ((f64, f64), (f64, f64)) {
        match *self {
            Self::Line(a, b) => {
                let len = (b.0 - a.0).hypot(b.1 - a.1);
                if len <= 1e-12 {
                    (a, (1.0, 0.0))
                } else {
                    let t = (s / len).clamp(0.0, 1.0);
                    (
                        (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t),
                        ((b.0 - a.0) / len, (b.1 - a.1) / len),
                    )
                }
            }
            Self::Cubic(c) => {
                let t = c.t_at_arc_length(s);
                (c.eval(t), c.tangent(t))
            }
        }
    }

    fn emit_subsegment(&self, s0: f64, s1: f64, out: &mut VectorPath, move_start: bool) {
        match *self {
            Self::Line(a, b) => {
                let len = (b.0 - a.0).hypot(b.1 - a.1);
                if len <= 1e-12 {
                    return;
                }
                let t0 = (s0 / len).clamp(0.0, 1.0);
                let t1 = (s1 / len).clamp(t0, 1.0);
                let p0 = (a.0 + (b.0 - a.0) * t0, a.1 + (b.1 - a.1) * t0);
                let p1 = (a.0 + (b.0 - a.0) * t1, a.1 + (b.1 - a.1) * t1);
                if move_start {
                    out.move_to(p0.0, p0.1);
                }
                out.line_to(p1.0, p1.1);
            }
            Self::Cubic(c) => {
                let t0 = c.t_at_arc_length(s0);
                let t1 = c.t_at_arc_length(s1);
                let sub = c.subsegment(t0, t1);
                if move_start {
                    out.move_to(sub.p0.0, sub.p0.1);
                }
                out.cubic_to(sub.p1.0, sub.p1.1, sub.p2.0, sub.p2.1, sub.p3.0, sub.p3.1);
            }
        }
    }
}

fn decompose_path_subpaths(path: &VectorPath) -> Vec<Vec<PathSegment>> {
    let mut subpaths: Vec<Vec<PathSegment>> = Vec::new();
    let mut cur_sub: Vec<PathSegment> = Vec::new();
    let mut cur = (0.0, 0.0);
    let mut start = (0.0, 0.0);
    let mut started = false;

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                if !cur_sub.is_empty() {
                    subpaths.push(std::mem::take(&mut cur_sub));
                }
                cur = (x, y);
                start = cur;
                started = true;
            }
            PathVerb::LineTo { x, y } => {
                if !started {
                    start = cur;
                    started = true;
                }
                let next = (x, y);
                if (next.0 - cur.0).hypot(next.1 - cur.1) > 1e-12 {
                    cur_sub.push(PathSegment::Line(cur, next));
                }
                cur = next;
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let c = CubicBezier::from_quadratic(cur, (x1, y1), (x, y));
                cur_sub.push(PathSegment::Cubic(c));
                cur = (x, y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c = CubicBezier::new(cur, (x1, y1), (x2, y2), (x, y));
                cur_sub.push(PathSegment::Cubic(c));
                cur = (x, y);
            }
            PathVerb::Close => {
                if (start.0 - cur.0).hypot(start.1 - cur.1) > 1e-12 {
                    cur_sub.push(PathSegment::Line(cur, start));
                }
                if !cur_sub.is_empty() {
                    subpaths.push(std::mem::take(&mut cur_sub));
                }
                cur = start;
            }
        }
    }
    if !cur_sub.is_empty() {
        subpaths.push(cur_sub);
    }
    subpaths
}

/// Compute total exact arc length across all subpaths of a [`VectorPath`].
pub fn path_arc_length(path: &VectorPath) -> f64 {
    decompose_path_subpaths(path)
        .iter()
        .flatten()
        .map(PathSegment::arc_length)
        .sum()
}

/// Sample `(point, unit_tangent)` at arc-length distance `distance` along `path`.
pub fn sample_path_at_distance(
    path: &VectorPath,
    distance: f64,
) -> Option<((f64, f64), (f64, f64))> {
    let subpaths = decompose_path_subpaths(path);
    let mut remaining = distance.max(0.0);
    let mut last_seg: Option<(PathSegment, f64)> = None;

    for seg in subpaths.into_iter().flatten() {
        let len = seg.arc_length();
        last_seg = Some((seg, len));
        if remaining <= len + 1e-9 {
            return Some(seg.eval_at_distance(remaining));
        }
        remaining -= len;
    }
    last_seg.map(|(seg, len)| seg.eval_at_distance(len))
}

// ── Dashed-Stroke Path Expander ──────────────────────────────────────────────

/// Expand a [`VectorPath`] into explicit dashed subpaths according to SVG `dash_array` and
/// `dash_offset` using exact arc-length curve subdivision.
pub fn expand_dashed_path(path: &VectorPath, dash_array: &[f64], dash_offset: f64) -> VectorPath {
    let pattern: Vec<f64> = dash_array
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .collect();
    if pattern.is_empty() {
        return path.clone();
    }
    // SVG spec: odd-length dasharray is repeated once to form an even on/off cycle.
    let cycle: Vec<f64> = if pattern.len() % 2 == 1 {
        pattern.iter().chain(pattern.iter()).copied().collect()
    } else {
        pattern
    };
    let cycle_len: f64 = cycle.iter().sum();
    if cycle_len <= 1e-9 {
        return path.clone();
    }

    let mut out = VectorPath::new();
    for sub in decompose_path_subpaths(path) {
        // Initialize dash cursor for this subpath using normalized dash_offset.
        let mut offset = dash_offset.rem_euclid(cycle_len);
        let mut idx = 0usize;
        while offset >= cycle[idx] && cycle[idx] > 0.0 {
            offset -= cycle[idx];
            idx = (idx + 1) % cycle.len();
        }
        let mut dash_rem = (cycle[idx] - offset).max(0.0);
        let mut is_on = idx.is_multiple_of(2);
        let mut pen_down = false;

        for seg in sub {
            let seg_len = seg.arc_length();
            if seg_len <= 1e-12 {
                continue;
            }
            let mut s = 0.0;
            while s < seg_len - 1e-9 {
                while dash_rem <= 1e-9 {
                    idx = (idx + 1) % cycle.len();
                    dash_rem = cycle[idx];
                    is_on = idx.is_multiple_of(2);
                    if !is_on {
                        pen_down = false;
                    }
                    // Guard against zero-length patterns
                    if dash_rem <= 1e-9 && cycle.iter().all(|&c| c <= 1e-9) {
                        break;
                    }
                }
                let step = dash_rem.min(seg_len - s);
                if is_on && step > 1e-9 {
                    seg.emit_subsegment(s, s + step, &mut out, !pen_down);
                    pen_down = true;
                } else {
                    pen_down = false;
                }
                s += step;
                dash_rem -= step;
            }
        }
    }
    out
}

// ── Polygon Offsetting & Path Stroke Expansion ───────────────────────────────

/// Offset a closed polygon outward (`delta > 0`) or inward (`delta < 0`) with configurable
/// corner join style (`Miter`, `Bevel`, `Round`) and `miter_limit`.
pub fn offset_polygon(
    poly: &[(f64, f64)],
    delta: f64,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<(f64, f64)> {
    let ring = normalize_winding(poly, WindingOrder::Ccw);
    let n = ring.len();
    if n < 3 || !delta.is_finite() || delta.abs() <= 1e-9 {
        return ring;
    }

    // For a CCW polygon, the outward unit normal of edge (p0 -> p1) is (dy, -dx) / len.
    let mut out = Vec::with_capacity(n * 2);
    let mlim = miter_limit.max(1.0);

    for i in 0..n {
        let prev = ring[(i + n - 1) % n];
        let curr = ring[i];
        let next = ring[(i + 1) % n];

        let e1 = (curr.0 - prev.0, curr.1 - prev.1);
        let e2 = (next.0 - curr.0, next.1 - curr.1);
        let l1 = e1.0.hypot(e1.1);
        let l2 = e2.0.hypot(e2.1);
        if l1 <= 1e-12 || l2 <= 1e-12 {
            continue;
        }
        let n1 = (e1.1 / l1, -e1.0 / l1);
        let n2 = (e2.1 / l2, -e2.0 / l2);

        let p1 = (curr.0 + n1.0 * delta, curr.1 + n1.1 * delta);
        let p2 = (curr.0 + n2.0 * delta, curr.1 + n2.1 * delta);

        // Determine if this corner is reflex or convex relative to offset direction.
        let cross = n1.0 * n2.1 - n1.1 * n2.0;
        let outer_turn = if delta > 0.0 {
            cross > 1e-9
        } else {
            cross < -1e-9
        };

        if !outer_turn {
            // Concave / inner corner: intersect shifted edges directly
            if let Some(inter) = line_segment_intersect_infinite(
                (prev.0 + n1.0 * delta, prev.1 + n1.1 * delta),
                p1,
                p2,
                (next.0 + n2.0 * delta, next.1 + n2.1 * delta),
            ) {
                out.push(inter);
            } else {
                out.push(p1);
            }
        } else {
            match join {
                LineJoin::Bevel => {
                    out.push(p1);
                    out.push(p2);
                }
                LineJoin::Round => {
                    let a1 = n1.1.atan2(n1.0);
                    let a2 = n2.1.atan2(n2.0);
                    let mut sweep = a2 - a1;
                    if delta > 0.0 && sweep < 0.0 {
                        sweep += TAU;
                    } else if delta < 0.0 && sweep > 0.0 {
                        sweep -= TAU;
                    }
                    let steps = ((sweep.abs() / (PI / 8.0)).ceil() as usize).clamp(2, 16);
                    for s in 0..=steps {
                        let a = a1 + sweep * (s as f64) / (steps as f64);
                        out.push((
                            curr.0 + a.cos() * delta.abs(),
                            curr.1 + a.sin() * delta.abs(),
                        ));
                    }
                }
                LineJoin::Miter => {
                    let inter = line_segment_intersect_infinite(
                        (prev.0 + n1.0 * delta, prev.1 + n1.1 * delta),
                        p1,
                        p2,
                        (next.0 + n2.0 * delta, next.1 + n2.1 * delta),
                    );
                    if let Some(m) = inter {
                        let miter_len = (m.0 - curr.0).hypot(m.1 - curr.1);
                        if miter_len <= delta.abs() * mlim {
                            out.push(m);
                        } else {
                            out.push(p1);
                            out.push(p2);
                        }
                    } else {
                        out.push(p1);
                        out.push(p2);
                    }
                }
            }
        }
    }

    simplify_collinear_ring(out)
}

/// Expand a stroked [`VectorPath`] (including optional `dash_array`, line caps, and line joins)
/// into a closed filled outline [`VectorPath`].
pub fn expand_stroke_to_path(
    path: &VectorPath,
    stroke: &StrokeStyle,
    flatten_tol: f64,
) -> VectorPath {
    if path.is_empty() || !stroke.width.is_finite() || stroke.width <= 1e-6 {
        return VectorPath::new();
    }
    let half_w = stroke.width * 0.5;
    let effective = if !stroke.dash_array.is_empty() {
        expand_dashed_path(path, &stroke.dash_array, stroke.dash_offset)
    } else {
        path.clone()
    };

    let contours = effective.flatten(flatten_tol);
    let mut out = VectorPath::new();

    for contour in contours {
        if contour.len() < 2 {
            continue;
        }
        let closed = contour.len() >= 4
            && contour.last().is_some_and(|&last| {
                (contour[0].0 - last.0).hypot(contour[0].1 - last.1) <= VERTEX_SNAP_EPS * 2.0
            });

        if closed {
            let ring = clean_polygon_ring(&contour);
            if ring.len() < 3 {
                continue;
            }
            let outer = offset_polygon(&ring, half_w, stroke.join, stroke.miter_limit);
            let mut inner = offset_polygon(&ring, -half_w, stroke.join, stroke.miter_limit);
            // Reverse inner hole so NonZero & EvenOdd both carve out the interior.
            inner.reverse();
            append_ring_to_path(&mut out, &outer);
            if inner.len() >= 3 && polygon_area(&inner) > 1e-6 {
                append_ring_to_path(&mut out, &inner);
            }
        } else {
            let poly = expand_open_polyline(
                &contour,
                half_w,
                stroke.cap,
                stroke.join,
                stroke.miter_limit,
            );
            append_ring_to_path(&mut out, &poly);
        }
    }

    out
}

fn append_ring_to_path(out: &mut VectorPath, ring: &[(f64, f64)]) {
    if let Some(&(x0, y0)) = ring.first() {
        out.move_to(x0, y0);
        for &(x, y) in &ring[1..] {
            out.line_to(x, y);
        }
        out.close();
    }
}

fn expand_open_polyline(
    pts: &[(f64, f64)],
    half_w: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<(f64, f64)> {
    // Deduplicate adjacent coincident vertices
    let mut clean: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &p in pts {
        if clean
            .last()
            .is_none_or(|&prev| (p.0 - prev.0).hypot(p.1 - prev.1) > VERTEX_SNAP_EPS)
        {
            clean.push(p);
        }
    }
    if clean.len() < 2 {
        return Vec::new();
    }

    let mut left_side: Vec<(f64, f64)> = Vec::with_capacity(clean.len() * 2);
    let mut right_side: Vec<(f64, f64)> = Vec::with_capacity(clean.len() * 2);

    // Segment unit tangents and left normals
    let mut seg_t: Vec<(f64, f64)> = Vec::with_capacity(clean.len() - 1);
    let mut seg_n: Vec<(f64, f64)> = Vec::with_capacity(clean.len() - 1);
    for w in clean.windows(2) {
        let dx = w[1].0 - w[0].0;
        let dy = w[1].1 - w[0].1;
        let len = dx.hypot(dy).max(1e-12);
        let t = (dx / len, dy / len);
        seg_t.push(t);
        seg_n.push((-t.1, t.0));
    }

    // Start cap points
    let p_start = clean[0];
    let t0 = seg_t[0];
    let n0 = seg_n[0];
    let start_ext = match cap {
        LineCap::Square => (p_start.0 - t0.0 * half_w, p_start.1 - t0.1 * half_w),
        LineCap::Butt | LineCap::Round => p_start,
    };
    left_side.push((start_ext.0 + n0.0 * half_w, start_ext.1 + n0.1 * half_w));
    right_side.push((start_ext.0 - n0.0 * half_w, start_ext.1 - n0.1 * half_w));

    // Interior joins
    for i in 1..(clean.len() - 1) {
        let p = clean[i];
        let n_prev = seg_n[i - 1];
        let n_next = seg_n[i];
        push_join_point(&mut left_side, p, n_prev, n_next, half_w, join, miter_limit);
        push_join_point(
            &mut right_side,
            p,
            (-n_prev.0, -n_prev.1),
            (-n_next.0, -n_next.1),
            half_w,
            join,
            miter_limit,
        );
    }

    // End cap points
    let (Some(&p_end), Some(&t_last), Some(&n_last)) = (clean.last(), seg_t.last(), seg_n.last())
    else {
        return Vec::new();
    };
    let end_ext = match cap {
        LineCap::Square => (p_end.0 + t_last.0 * half_w, p_end.1 + t_last.1 * half_w),
        LineCap::Butt | LineCap::Round => p_end,
    };
    left_side.push((end_ext.0 + n_last.0 * half_w, end_ext.1 + n_last.1 * half_w));
    right_side.push((end_ext.0 - n_last.0 * half_w, end_ext.1 - n_last.1 * half_w));

    // Assemble closed outline: left_side -> end round cap -> reversed right_side -> start round cap
    let mut ring = Vec::with_capacity(left_side.len() + right_side.len() + 18);
    ring.extend(left_side);
    if cap == LineCap::Round {
        let a_start = n_last.1.atan2(n_last.0);
        for s in 1..8 {
            let a = a_start - PI * (s as f64) / 8.0;
            ring.push((p_end.0 + a.cos() * half_w, p_end.1 + a.sin() * half_w));
        }
    }
    ring.extend(right_side.into_iter().rev());
    if cap == LineCap::Round {
        let a_start = (-n0.1).atan2(-n0.0);
        for s in 1..8 {
            let a = a_start - PI * (s as f64) / 8.0;
            ring.push((p_start.0 + a.cos() * half_w, p_start.1 + a.sin() * half_w));
        }
    }

    simplify_collinear_ring(ring)
}

fn push_join_point(
    side: &mut Vec<(f64, f64)>,
    p: (f64, f64),
    n1: (f64, f64),
    n2: (f64, f64),
    half_w: f64,
    join: LineJoin,
    miter_limit: f64,
) {
    let q1 = (p.0 + n1.0 * half_w, p.1 + n1.1 * half_w);
    let q2 = (p.0 + n2.0 * half_w, p.1 + n2.1 * half_w);
    let dot = (n1.0 * n2.0 + n1.1 * n2.1).clamp(-1.0, 1.0);
    if dot > 0.9999 {
        side.push(q1);
        return;
    }
    match join {
        LineJoin::Bevel => {
            side.push(q1);
            side.push(q2);
        }
        LineJoin::Round => {
            let a1 = n1.1.atan2(n1.0);
            let a2 = n2.1.atan2(n2.0);
            let mut sweep = a2 - a1;
            if sweep > PI {
                sweep -= TAU;
            } else if sweep < -PI {
                sweep += TAU;
            }
            let steps = ((sweep.abs() / (PI / 8.0)).ceil() as usize).clamp(2, 12);
            for s in 0..=steps {
                let a = a1 + sweep * (s as f64) / (steps as f64);
                side.push((p.0 + a.cos() * half_w, p.1 + a.sin() * half_w));
            }
        }
        LineJoin::Miter => {
            let bx = n1.0 + n2.0;
            let by = n1.1 + n2.1;
            let blen = bx.hypot(by);
            if blen > 1e-6 {
                let denom = (1.0 + dot) * 0.5;
                let scale = 1.0 / denom.sqrt().max(1e-6);
                if scale <= miter_limit.max(1.0) {
                    side.push((
                        p.0 + (bx / blen) * half_w * scale,
                        p.1 + (by / blen) * half_w * scale,
                    ));
                    return;
                }
            }
            side.push(q1);
            side.push(q2);
        }
    }
}

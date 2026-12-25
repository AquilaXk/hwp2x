//! Tight Contour Polygon Offsetter, Self-Intersection Resolver & Horizontal Wrap-Lane Slicer.
//!
//! Provides exact geometric text-wrapping around arbitrary convex and concave vector/image contours:
//! - **Polygon Cleaning & Canonicalization**: deduplicates coincident/collinear vertices, removes
//!   zero-area spikes, and normalizes ring orientation (positive signed area in page Y-down
//!   coordinates for outer boundaries, negative for interior holes).
//! - **Anisotropic Minkowski Outward Offsetter (`wrap_margin_l/r/t/b`)**: supports
//!   [`OffsetJoinKind::Miter`], [`OffsetJoinKind::Bevel`], and [`OffsetJoinKind::Round`] joins with
//!   selectable [`AnisotropicMetric::Elliptical`] or [`AnisotropicMetric::RectSupport`] margin norms.
//!   Interior holes for `Through` wrapping are inset inward by the wrap margins and automatically
//!   collapsed when margins exceed half the hole clearance.
//! - **Planar-Arrangement Self-Intersection Resolver**: detects edge crossings (accelerated via
//!   [`RTreeIndex`]), splits segments at exact intersection points, walks minimal planar faces,
//!   retains positive-winding faces, and cancels shared interior edges to emit clean, simple
//!   non-self-intersecting outer and hole rings.
//! - **Exact Continuous-Band Text-Wrap Scanline Slicer**: computes exact surviving horizontal
//!   [`WrapLane`]s across any vertical line band `[y0, y1]` for `Square`, `Tight`, `Through`,
//!   `TopAndBottom`, `BehindText`, and `InFrontOfText`, with full [`TextFlowSide`] filtering
//!   (`BothSides`, `LeftOnly`, `RightOnly`, `LargestOnly`) and interior-hole `Through` support.

use crate::model::shapes::TextFlowSide;
use crate::renderer::float_placement::anchor::{ContourPolygon, FloatMargins, FloatWrapMode};
use crate::renderer::float_placement::solver_pro::rtree_index::{
    Aabb2D, Point2D, RTreeConfig, RTreeIndex, SPATIAL_EPS, Segment2D,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::f64::consts::PI;

/// Default miter-length multiplier limit before falling back to a bevel join.
pub const DEFAULT_OFFSET_MITER_LIMIT: f64 = 4.0;

/// Default number of arc segments per 90-degree turn for rounded outward corners.
pub const DEFAULT_ROUND_ARC_SEGMENTS: usize = 6;

/// Default minimum viable horizontal text-wrap lane width in pixels.
pub const DEFAULT_MIN_WRAP_LANE_PX: f64 = 12.0;

/// Corner join geometry for polygon outward/inward offsetting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum OffsetJoinKind {
    /// Sharp miter intersection clamped to `limit * local_offset`; falls back to bevel when exceeded.
    Miter { limit: f64 },
    /// Straight bevel chamfer bridging consecutive offset edges.
    Bevel,
    /// Circular/elliptical arc with `arc_segments` subdivisions per right-angle turn.
    Round { arc_segments: usize },
}

impl Default for OffsetJoinKind {
    fn default() -> Self {
        Self::Miter {
            limit: DEFAULT_OFFSET_MITER_LIMIT,
        }
    }
}

/// Directional norm used when expanding edges with anisotropic `(left, right, top, bottom)` margins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AnisotropicMetric {
    /// Smooth elliptical support `sqrt((rx * nx)^2 + (ry * ny)^2)` — reduces to exact Euclidean
    /// radial offset when `left == right == top == bottom`.
    #[default]
    Elliptical,
    /// Axis-aligned rectangle Minkowski support `rx * |nx| + ry * |ny|` — exact Minkowski sum with
    /// the margin box `[-left, right] x [-top, bottom]`.
    RectSupport,
}

/// Configuration controlling polygon offsetting and self-intersection cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ContourOffsetConfig {
    pub join_kind: OffsetJoinKind,
    pub metric: AnisotropicMetric,
    /// Vertex snap tolerance used during self-intersection splitting and cleanup (in px).
    pub snap_epsilon: f64,
    /// Minimum surviving polygon area (in px^2) below which degenerate loops/holes are discarded.
    pub min_ring_area: f64,
    /// Minimum text-wrap lane width (in px) used during scanline slicing.
    pub min_lane_width: f64,
    /// Whether to run planar-arrangement self-intersection resolution on offset rings.
    pub resolve_intersections: bool,
}

impl Default for ContourOffsetConfig {
    fn default() -> Self {
        Self {
            join_kind: OffsetJoinKind::default(),
            metric: AnisotropicMetric::Elliptical,
            snap_epsilon: 1e-4,
            min_ring_area: 1.0,
            min_lane_width: DEFAULT_MIN_WRAP_LANE_PX,
            resolve_intersections: true,
        }
    }
}

/// Result of offsetting a [`ContourPolygon`] with anisotropic wrap margins.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct OffsetContourResult {
    /// Cleaned, non-self-intersecting outward-offset outer rings (positive signed area).
    pub outer_rings: Vec<Vec<Point2D>>,
    /// Cleaned, non-self-intersecting inward-inset interior hole rings (negative signed area).
    pub hole_rings: Vec<Vec<Point2D>>,
    /// Exact axis-aligned bounding box of all `outer_rings`.
    pub bounds: Aabb2D,
    /// Number of self-intersections detected and resolved during construction.
    pub resolved_intersections: usize,
    /// Number of interior holes collapsed because wrap margins closed them completely.
    pub collapsed_holes: usize,
}

impl OffsetContourResult {
    /// Build a rectangular offset contour directly from `bounds`.
    pub fn from_aabb(bounds: Aabb2D) -> Self {
        let ring = vec![
            Point2D::new(bounds.min_x, bounds.min_y),
            Point2D::new(bounds.max_x, bounds.min_y),
            Point2D::new(bounds.max_x, bounds.max_y),
            Point2D::new(bounds.min_x, bounds.max_y),
        ];
        Self {
            outer_rings: vec![ring],
            hole_rings: Vec::new(),
            bounds,
            resolved_intersections: 0,
            collapsed_holes: 0,
        }
    }

    /// Convert the primary outer ring and all surviving hole rings back into a [`ContourPolygon`].
    pub fn to_primary_contour_polygon(&self) -> Option<ContourPolygon> {
        let primary = self.outer_rings.first()?;
        let outer = primary.iter().map(|p| p.to_tuple()).collect();
        let holes = self
            .hole_rings
            .iter()
            .map(|h| h.iter().map(|p| p.to_tuple()).collect())
            .collect();
        Some(ContourPolygon::with_holes(outer, holes))
    }

    /// Translate all outer rings, hole rings, and bounds by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        for ring in &mut self.outer_rings {
            for p in ring.iter_mut() {
                p.x += dx;
                p.y += dy;
            }
        }
        for ring in &mut self.hole_rings {
            for p in ring.iter_mut() {
                p.x += dx;
                p.y += dy;
            }
        }
        self.bounds = self.bounds.translated(dx, dy);
    }

    /// Return `true` if no outer ring survived.
    pub fn is_empty(&self) -> bool {
        self.outer_rings.is_empty()
    }

    /// Total net solid area (`sum(outer_areas) - sum(|hole_areas|)`).
    pub fn net_area(&self) -> f64 {
        let outer: f64 = self
            .outer_rings
            .iter()
            .map(|r| ring_signed_area(r).abs())
            .sum();
        let holes: f64 = self
            .hole_rings
            .iter()
            .map(|r| ring_signed_area(r).abs())
            .sum();
        (outer - holes).max(0.0)
    }

    /// Exact point containment test (inside at least one outer ring and outside all hole rings).
    pub fn contains_point(&self, p: Point2D) -> bool {
        if !self.bounds.contains_point(p.x, p.y) {
            return false;
        }
        let in_outer = self.outer_rings.iter().any(|r| point_in_ring_evenodd(p, r));
        if !in_outer {
            return false;
        }
        !self.hole_rings.iter().any(|h| point_in_ring_evenodd(p, h))
    }
}

/// A horizontal 1D interval `[min_x, max_x]` representing either a blocked span or a surviving lane.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct WrapInterval {
    pub min_x: f64,
    pub max_x: f64,
}

impl WrapInterval {
    #[inline]
    pub fn new(a: f64, b: f64) -> Self {
        Self {
            min_x: a.min(b),
            max_x: a.max(b),
        }
    }

    #[inline]
    pub fn width(self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.max_x <= self.min_x + SPATIAL_EPS
    }
}

/// A viable horizontal text-wrap lane returned by the contour scanline slicer.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WrapLane {
    pub min_x: f64,
    pub max_x: f64,
    /// `true` if this lane lies inside an interior hole of a `Through`-wrapped contour.
    pub inside_hole: bool,
}

impl WrapLane {
    #[inline]
    pub fn width(self) -> f64 {
        (self.max_x - self.min_x).max(0.0)
    }

    #[inline]
    pub const fn as_tuple(self) -> (f64, f64) {
        (self.min_x, self.max_x)
    }
}

/// Complete scanline wrap-slice result for a vertical text band `[y0, y1]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContourWrapSlice {
    pub y0: f64,
    pub y1: f64,
    /// Merged blocked horizontal intervals across `[y0, y1]`.
    pub blocked_spans: Vec<WrapInterval>,
    /// Surviving viable horizontal text lanes after subtracting `blocked_spans` and applying
    /// [`TextFlowSide`] and `min_lane_width`.
    pub lanes: Vec<WrapLane>,
}

/// Compute signed shoelace area of a closed polygon ring.
///
/// In page Y-down coordinates (`+X` right, `+Y` down), a visually clockwise outer rectangle
/// `(0,0)->(w,0)->(w,h)->(0,h)` has **positive** signed area `+w*h`.
pub fn ring_signed_area(ring: &[Point2D]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        sum += a.x * b.y - b.x * a.y;
    }
    0.5 * sum
}

/// Compute the axis-aligned bounding box of a polygon ring.
pub fn ring_bounds(ring: &[Point2D]) -> Option<Aabb2D> {
    Aabb2D::from_point_iter(ring.iter().copied())
}

/// Remove consecutive duplicate vertices, zero-length edges, and near-collinear redundant vertices.
pub fn clean_ring(raw: &[Point2D], eps: f64) -> Vec<Point2D> {
    let tol = eps.max(SPATIAL_EPS);
    let tol_sq = tol * tol;

    // 1. Deduplicate consecutive points.
    let mut pts: Vec<Point2D> = Vec::with_capacity(raw.len());
    for &p in raw {
        if !p.is_finite() {
            continue;
        }
        if pts.last().is_none_or(|last| last.distance_sq(p) > tol_sq) {
            pts.push(p);
        }
    }
    while pts.len() >= 2
        && pts
            .first()
            .is_some_and(|f| pts.last().is_some_and(|l| f.distance_sq(*l) <= tol_sq))
    {
        pts.pop();
    }
    if pts.len() < 3 {
        return Vec::new();
    }

    // 2. Iteratively remove collinear points and 180-degree spike reversals.
    let mut changed = true;
    let mut guard = 0usize;
    while changed && pts.len() >= 3 && guard < 16 {
        changed = false;
        guard += 1;
        let n = pts.len();
        let mut next_pts: Vec<Point2D> = Vec::with_capacity(n);
        for i in 0..n {
            let prev = pts[(i + n - 1) % n];
            let curr = pts[i];
            let next = pts[(i + 1) % n];
            let v1 = curr.sub(prev);
            let v2 = next.sub(curr);
            let len1 = v1.length();
            let len2 = v2.length();
            if len1 <= tol || len2 <= tol {
                changed = true;
                continue;
            }
            let cross = v1.cross(v2).abs();
            // Collinear or spike check: perpendicular height of curr from prev->next < tol.
            let chord = next.sub(prev).length();
            if chord <= tol {
                // Exact spike reversal (prev == next): drop curr.
                changed = true;
                continue;
            }
            let sin_angle = cross / (len1 * len2);
            let perp_dist = cross / chord;
            if sin_angle <= 1e-8 && perp_dist <= tol && v1.dot(v2) > 0.0 {
                changed = true;
                continue;
            }
            next_pts.push(curr);
        }
        pts = next_pts;
    }

    if pts.len() < 3 { Vec::new() } else { pts }
}

/// Normalize a ring so its signed area has the desired sign (`positive == true` -> area > 0).
pub fn normalize_ring_orientation(mut ring: Vec<Point2D>, positive: bool) -> Vec<Point2D> {
    let area = ring_signed_area(&ring);
    if (positive && area < 0.0) || (!positive && area > 0.0) {
        ring.reverse();
    }
    ring
}

/// Exact even-odd ray-casting point-in-ring test.
pub fn point_in_ring_evenodd(p: Point2D, ring: &[Point2D]) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let pi = ring[i];
        let pj = ring[j];
        let crosses_y = (pi.y > p.y) != (pj.y > p.y);
        if crosses_y {
            let x_inter = pj.x + (p.y - pj.y) * (pi.x - pj.x) / (pi.y - pj.y);
            if p.x < x_inter {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Exact integer winding number of point `p` with respect to closed polygon `ring`.
///
/// In page Y-down coordinates, a positively-oriented ring (`ring_signed_area > 0`) yields
/// winding number `+1` for interior points and `0` for exterior points.
pub fn point_winding_number(p: Point2D, ring: &[Point2D]) -> i32 {
    let n = ring.len();
    if n < 3 {
        return 0;
    }
    let mut wn = 0i32;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        if a.y <= p.y {
            if b.y > p.y && is_left(a, b, p) > 0.0 {
                wn += 1;
            }
        } else if b.y <= p.y && is_left(a, b, p) < 0.0 {
            wn -= 1;
        }
    }
    wn
}

/// 2D orientation determinant `(b - a) x (p - a)`.
///
/// In page Y-down coordinates, for an edge moving downward (`a.y < b.y`), points to the
/// geometric left (smaller X, interior of a CW-in-Y-down positive-area polygon) yield `> 0`.
#[inline]
fn is_left(a: Point2D, b: Point2D, p: Point2D) -> f64 {
    (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y)
}

/// Compute outward unit normal of a directed edge `a -> b` on a positive-area ring.
#[inline]
fn edge_outward_normal(a: Point2D, b: Point2D) -> Option<Point2D> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= SPATIAL_EPS {
        None
    } else {
        // For positive-area ring in Y-down coords, outward normal is (dy, -dx) / len.
        Some(Point2D::new(dy / len, -dx / len))
    }
}

/// Evaluate directional offset distance along outward unit normal `n` under anisotropic margins.
#[inline]
pub fn directional_margin_distance(
    normal: Point2D,
    margins: FloatMargins,
    metric: AnisotropicMetric,
) -> f64 {
    let rx = if normal.x < 0.0 {
        margins.left.max(0.0)
    } else {
        margins.right.max(0.0)
    };
    let ry = if normal.y < 0.0 {
        margins.top.max(0.0)
    } else {
        margins.bottom.max(0.0)
    };
    match metric {
        AnisotropicMetric::Elliptical => ((rx * normal.x).powi(2) + (ry * normal.y).powi(2)).sqrt(),
        AnisotropicMetric::RectSupport => rx * normal.x.abs() + ry * normal.y.abs(),
    }
}

/// Evaluate directional offset vector along outward unit normal `n`.
#[inline]
fn directional_offset_vec(
    normal: Point2D,
    margins: FloatMargins,
    metric: AnisotropicMetric,
) -> Point2D {
    let dist = directional_margin_distance(normal, margins, metric);
    normal.scale(dist)
}

/// Intersect two infinite lines `(p1 + t * d1)` and `(p2 + u * d2)`.
fn intersect_lines(p1: Point2D, d1: Point2D, p2: Point2D, d2: Point2D) -> Option<Point2D> {
    let denom = d1.cross(d2);
    if denom.abs() <= 1e-10 {
        return None;
    }
    let t = p2.sub(p1).cross(d2) / denom;
    if !t.is_finite() {
        return None;
    }
    Some(p1.add(d1.scale(t)))
}

/// Build the raw offset ring for a cleaned ring.
///
/// - `outward == true`: expands a positive-area outer ring outward by `margins`.
/// - `outward == false`: insets a positive-area hole ring inward by `margins` (shifting along
///   `-outward_normal`, shrinking the interior hole so text stays clear of the graphic).
pub fn build_raw_offset_ring(
    ring: &[Point2D],
    margins: FloatMargins,
    outward: bool,
    config: ContourOffsetConfig,
) -> Vec<Point2D> {
    let cleaned = clean_ring(ring, config.snap_epsilon);
    if cleaned.len() < 3 {
        return Vec::new();
    }
    let pos_ring = normalize_ring_orientation(cleaned, true);
    let max_margin = margins
        .left
        .max(margins.right)
        .max(margins.top)
        .max(margins.bottom);
    if max_margin <= SPATIAL_EPS {
        return pos_ring;
    }

    let n = pos_ring.len();
    let sign = if outward { 1.0 } else { -1.0 };

    // Precompute shifted edge lines (a_off -> b_off), unit tangents, and shift normals.
    let mut edge_normals: Vec<Point2D> = Vec::with_capacity(n);
    let mut edge_tangents: Vec<Point2D> = Vec::with_capacity(n);
    let mut edge_offsets: Vec<(Point2D, Point2D, f64)> = Vec::with_capacity(n);

    for i in 0..n {
        let a = pos_ring[i];
        let b = pos_ring[(i + 1) % n];
        let Some(out_n) = edge_outward_normal(a, b) else {
            return Vec::new();
        };
        let shift_n = out_n.scale(sign);
        let dist = directional_margin_distance(shift_n, margins, config.metric);
        let delta = shift_n.scale(dist);
        let tangent = b.sub(a).normalized().unwrap_or(Point2D::new(1.0, 0.0));
        edge_normals.push(shift_n);
        edge_tangents.push(tangent);
        edge_offsets.push((a.add(delta), b.add(delta), dist));
    }

    let mut out_pts: Vec<Point2D> = Vec::with_capacity(n * 3);

    for i in 0..n {
        let prev = (i + n - 1) % n;
        let curr = i;
        let vertex = pos_ring[curr];

        let (p0_a, p0_b, dist_prev) = edge_offsets[prev];
        let (p1_a, _p1_b, dist_curr) = edge_offsets[curr];
        let t_prev = edge_tangents[prev];
        let t_curr = edge_tangents[curr];
        let n_prev = edge_normals[prev];
        let n_curr = edge_normals[curr];

        // Cross product determines whether this corner turns outward (convex w.r.t. shift side)
        // or inward (reflex w.r.t. shift side).
        let turn = t_prev.cross(t_curr) * sign;

        if turn <= 1e-9 {
            // Concave / reflex or collinear corner: intersect offset lines directly if valid,
            // otherwise bridge endpoints cleanly.
            if let Some(inter) = intersect_lines(p0_a, t_prev, p1_a, t_curr) {
                let local_scale = dist_prev.max(dist_curr).max(1.0);
                if inter.distance(vertex) <= local_scale * 16.0 {
                    out_pts.push(inter);
                } else {
                    out_pts.push(p0_b);
                    out_pts.push(p1_a);
                }
            } else {
                out_pts.push(p0_b);
            }
            continue;
        }

        // Convex corner on the expansion side: apply configured JoinKind.
        match config.join_kind {
            OffsetJoinKind::Bevel => {
                out_pts.push(p0_b);
                out_pts.push(p1_a);
            }
            OffsetJoinKind::Miter { limit } => {
                let lim = limit.max(1.0);
                let local_dist = dist_prev.max(dist_curr).max(SPATIAL_EPS);
                if let Some(inter) = intersect_lines(p0_a, t_prev, p1_a, t_curr) {
                    if inter.distance(vertex) <= lim * local_dist + SPATIAL_EPS {
                        out_pts.push(inter);
                    } else {
                        // Exceeds miter limit -> bevel fallback.
                        out_pts.push(p0_b);
                        out_pts.push(p1_a);
                    }
                } else {
                    out_pts.push(p0_b);
                    out_pts.push(p1_a);
                }
            }
            OffsetJoinKind::Round { arc_segments } => {
                let a0 = n_prev.y.atan2(n_prev.x);
                let a1 = n_curr.y.atan2(n_curr.x);
                // Sweep direction: for outward (sign=+1), outward normal rotates in positive angle
                // direction (in Y-down coords, (0,-1)->(1,0)->(0,1)->(-1,0) increases atan2 by +PI/2!).
                let mut sweep = a1 - a0;
                if outward {
                    while sweep <= 0.0 {
                        sweep += 2.0 * PI;
                    }
                    if sweep > 2.0 * PI - 1e-6 {
                        sweep = 0.0;
                    }
                } else {
                    while sweep >= 0.0 {
                        sweep -= 2.0 * PI;
                    }
                    if sweep < -(2.0 * PI - 1e-6) {
                        sweep = 0.0;
                    }
                }
                let segs_per_90 = arc_segments.max(1) as f64;
                let steps = ((sweep.abs() / (0.5 * PI)) * segs_per_90).ceil().max(1.0) as usize;
                out_pts.push(p0_b);
                for s in 1..steps {
                    let frac = (s as f64) / (steps as f64);
                    let ang = a0 + sweep * frac;
                    let n_mid = Point2D::new(ang.cos(), ang.sin());
                    let off = directional_offset_vec(n_mid, margins, config.metric);
                    out_pts.push(vertex.add(off));
                }
                out_pts.push(p1_a);
            }
        }
    }

    clean_ring(&out_pts, config.snap_epsilon)
}

/// Exact segment-segment intersection test between `a` and `b`.
///
/// Returns `Some((t_a, t_b, point))` when segments properly intersect or touch at an interior point
/// (excluding shared endpoints of adjacent polygon edges).
pub fn segment_intersection(a: Segment2D, b: Segment2D, eps: f64) -> Option<(f64, f64, Point2D)> {
    let r = a.direction();
    let s = b.direction();
    let denom = r.cross(s);
    if denom.abs() <= 1e-12 {
        return None;
    }
    let qp = b.start.sub(a.start);
    let t = qp.cross(s) / denom;
    let u = qp.cross(r) / denom;
    if t >= -eps && t <= 1.0 + eps && u >= -eps && u <= 1.0 + eps {
        let tc = t.clamp(0.0, 1.0);
        let uc = u.clamp(0.0, 1.0);
        let pt = a.point_at(tc);
        Some((tc, uc, pt))
    } else {
        None
    }
}

/// Test whether a closed polygon ring has any non-adjacent edge self-intersections.
pub fn has_self_intersections(ring: &[Point2D], eps: f64) -> bool {
    let n = ring.len();
    if n < 4 {
        return false;
    }
    let segs: Vec<Segment2D> = (0..n)
        .map(|i| Segment2D::new(ring[i], ring[(i + 1) % n]))
        .collect();

    if n > 32 {
        let items: Vec<(Aabb2D, usize)> = segs
            .iter()
            .enumerate()
            .map(|(i, s)| (s.bounds().inflate(eps.max(1e-6)), i))
            .collect();
        let tree = RTreeIndex::bulk_load_str(items, RTreeConfig::default());
        for (ea, eb) in tree.find_overlapping_pairs(0.0) {
            let i = ea.value;
            let j = eb.value;
            if are_adjacent_ring_edges(i, j, n) {
                continue;
            }
            if let Some((t, u, _)) = segment_intersection(segs[i], segs[j], 1e-7)
                && is_nontrivial_crossing(t, u, segs[i], segs[j], eps)
            {
                return true;
            }
        }
        false
    } else {
        for i in 0..n {
            for j in (i + 2)..n {
                if i == 0 && j == n - 1 {
                    continue;
                }
                if let Some((t, u, _)) = segment_intersection(segs[i], segs[j], 1e-7)
                    && is_nontrivial_crossing(t, u, segs[i], segs[j], eps)
                {
                    return true;
                }
            }
        }
        false
    }
}

#[inline]
fn are_adjacent_ring_edges(i: usize, j: usize, n: usize) -> bool {
    i == j || (i + 1) % n == j || (j + 1) % n == i
}

#[inline]
fn is_nontrivial_crossing(t: f64, u: f64, a: Segment2D, b: Segment2D, eps: f64) -> bool {
    let tol = eps.max(1e-6);
    let p = a.point_at(t);
    let near_a_end = p.distance(a.start) <= tol || p.distance(a.end) <= tol;
    let near_b_end = p.distance(b.start) <= tol || p.distance(b.end) <= tol;
    // Allow touching only if strictly at endpoints of adjacent edges (already excluded),
    // otherwise any interior crossing or non-adjacent vertex kiss counts.
    if near_a_end && near_b_end {
        // Non-adjacent vertices touching at a single point is a pinch self-intersection.
        true
    } else {
        t > 1e-7 && t < 1.0 - 1e-7 || u > 1e-7 && u < 1.0 - 1e-7
    }
}

/// Resolve all local and global self-intersections in `raw_ring` via planar arrangement
/// face decomposition, positive-winding filtering (`winding > 0`), and interior-edge cancellation.
///
/// Returns `(resolved_outer_rings, resolved_hole_rings, intersection_count)`.
pub fn resolve_self_intersections(
    raw_ring: &[Point2D],
    snap_eps: f64,
    min_ring_area: f64,
) -> (Vec<Vec<Point2D>>, Vec<Vec<Point2D>>, usize) {
    let cleaned = clean_ring(raw_ring, snap_eps);
    let n = cleaned.len();
    if n < 3 {
        return (Vec::new(), Vec::new(), 0);
    }

    let segs: Vec<Segment2D> = (0..n)
        .map(|i| Segment2D::new(cleaned[i], cleaned[(i + 1) % n]))
        .collect();

    // 1. Find all edge-edge intersections (accelerated via STR R-Tree for large rings).
    let mut splits: Vec<Vec<f64>> = vec![vec![0.0, 1.0]; n];
    let mut inter_count = 0usize;

    let candidate_pairs: Vec<(usize, usize)> = if n > 24 {
        let items: Vec<(Aabb2D, usize)> = segs
            .iter()
            .enumerate()
            .map(|(i, s)| (s.bounds().inflate(snap_eps.max(1e-4)), i))
            .collect();
        let tree = RTreeIndex::bulk_load_str(items, RTreeConfig::default());
        tree.find_overlapping_pairs(0.0)
            .into_iter()
            .filter_map(|(a, b)| {
                let (i, j) = if a.value < b.value {
                    (a.value, b.value)
                } else {
                    (b.value, a.value)
                };
                if are_adjacent_ring_edges(i, j, n) {
                    None
                } else {
                    Some((i, j))
                }
            })
            .collect()
    } else {
        let mut pairs = Vec::new();
        for i in 0..n {
            for j in (i + 2)..n {
                if i == 0 && j == n - 1 {
                    continue;
                }
                if segs[i]
                    .bounds()
                    .inflate(snap_eps)
                    .intersects(segs[j].bounds())
                {
                    pairs.push((i, j));
                }
            }
        }
        pairs
    };

    for (i, j) in candidate_pairs {
        if let Some((t, u, _)) = segment_intersection(segs[i], segs[j], 1e-7) {
            inter_count += 1;
            if t > 1e-7 && t < 1.0 - 1e-7 {
                splits[i].push(t);
            }
            if u > 1e-7 && u < 1.0 - 1e-7 {
                splits[j].push(u);
            }
        }
    }

    if inter_count == 0 {
        let area = ring_signed_area(&cleaned);
        if area > min_ring_area {
            return (vec![cleaned], Vec::new(), 0);
        }
        return (Vec::new(), Vec::new(), 0);
    }

    // 2. Snap vertices into a unified vertex pool and build undirected unique planar edges.
    let mut vertices: Vec<Point2D> = Vec::new();
    let mut cell_map: HashMap<(i64, i64), Vec<usize>> = HashMap::new();
    let quant = snap_eps.max(1e-4);

    let mut intern_vertex = |p: Point2D| -> usize {
        let gx = (p.x / quant).round() as i64;
        let gy = (p.y / quant).round() as i64;
        let snap_sq = (quant * 1.5).powi(2);
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = cell_map.get(&(gx + dx, gy + dy)) {
                    for &vid in bucket {
                        if vertices[vid].distance_sq(p) <= snap_sq {
                            return vid;
                        }
                    }
                }
            }
        }
        let vid = vertices.len();
        vertices.push(p);
        cell_map.entry((gx, gy)).or_default().push(vid);
        vid
    };

    // Build deduplicated undirected edge set `(min_v, max_v)`.
    let mut undirected_edges: Vec<(usize, usize)> = Vec::new();
    let mut edge_seen: HashMap<(usize, usize), bool> = HashMap::new();

    for (i, seg) in segs.iter().enumerate() {
        let ts = &mut splits[i];
        ts.sort_by(|a, b| a.total_cmp(b));
        ts.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);

        for w in ts.windows(2) {
            let p0 = seg.point_at(w[0]);
            let p1 = seg.point_at(w[1]);
            let u = intern_vertex(p0);
            let v = intern_vertex(p1);
            if u == v {
                continue;
            }
            let key = if u < v { (u, v) } else { (v, u) };
            if let std::collections::hash_map::Entry::Vacant(e) = edge_seen.entry(key) {
                e.insert(true);
                undirected_edges.push(key);
            }
        }
    }

    if undirected_edges.len() < 3 {
        return (Vec::new(), Vec::new(), inter_count);
    }

    // 3. Build half-edges (2 per undirected edge) and sort outgoing half-edges CCW by angle
    //    around each vertex to walk all minimal planar faces.
    let half_count = undirected_edges.len() * 2;
    let mut half_from: Vec<usize> = Vec::with_capacity(half_count);
    let mut half_to: Vec<usize> = Vec::with_capacity(half_count);
    let mut outgoing: Vec<Vec<(f64, usize)>> = vec![Vec::new(); vertices.len()];

    for &(u, v) in &undirected_edges {
        let h_uv = half_from.len();
        half_from.push(u);
        half_to.push(v);
        let ang_uv = (vertices[v].y - vertices[u].y).atan2(vertices[v].x - vertices[u].x);
        outgoing[u].push((ang_uv, h_uv));

        let h_vu = half_from.len();
        half_from.push(v);
        half_to.push(u);
        let ang_vu = (vertices[u].y - vertices[v].y).atan2(vertices[u].x - vertices[v].x);
        outgoing[v].push((ang_vu, h_vu));
    }

    for adj in &mut outgoing {
        adj.sort_by(|a, b| a.0.total_cmp(&b.0));
    }

    // Map each incoming half-edge `h` (u -> v) to the next half-edge around face on its positive-area
    // side: at vertex `v`, find twin `h^1` (v -> u) in `outgoing[v]` and take the predecessor
    // cyclic entry (sharpest clockwise turn in Y-down == positive-area minimal bounded face).
    let mut next_half: Vec<usize> = vec![0; half_count];
    for h in 0..half_count {
        let v = half_to[h];
        let twin = h ^ 1;
        let adj = &outgoing[v];
        if adj.is_empty() {
            continue;
        }
        let pos = adj.iter().position(|&(_, id)| id == twin).unwrap_or(0);
        let next_pos = if pos == 0 { adj.len() - 1 } else { pos - 1 };
        next_half[h] = adj[next_pos].1;
    }

    // 4. Trace every minimal face cycle, keep positive-area minimal faces whose strict interior
    //    point has positive winding number `> 0` against `cleaned`.
    let mut visited = vec![false; half_count];
    let mut kept_directed_edges: BTreeMap<(usize, usize), i32> = BTreeMap::new();

    for start_h in 0..half_count {
        if visited[start_h] {
            continue;
        }
        let mut cycle_h: Vec<usize> = Vec::new();
        let mut cur = start_h;
        let mut steps = 0usize;
        let mut valid_cycle = true;
        while !visited[cur] {
            visited[cur] = true;
            cycle_h.push(cur);
            cur = next_half[cur];
            steps += 1;
            if steps > half_count + 1 {
                valid_cycle = false;
                break;
            }
        }
        if !valid_cycle || cur != start_h || cycle_h.len() < 3 {
            continue;
        }

        let face_pts: Vec<Point2D> = cycle_h.iter().map(|&h| vertices[half_from[h]]).collect();
        let area = ring_signed_area(&face_pts);
        // Only bounded minimal faces have positive area in this turn convention.
        if area <= min_ring_area * 0.25 {
            continue;
        }

        if let Some(sample) = find_strict_interior_point(&face_pts)
            && point_winding_number(sample, &cleaned) > 0
        {
            for &h in &cycle_h {
                let u = half_from[h];
                let v = half_to[h];
                // Cancel twin edges shared between two adjacent kept faces!
                if let Some(rev_count) = kept_directed_edges.get_mut(&(v, u))
                    && *rev_count > 0
                {
                    *rev_count -= 1;
                    if *rev_count == 0 {
                        kept_directed_edges.remove(&(v, u));
                    }
                    continue;
                }
                *kept_directed_edges.entry((u, v)).or_insert(0) += 1;
            }
        }
    }

    // 5. Stitch surviving uncancelled boundary edges into clean closed rings.
    let mut boundary_adj: HashMap<usize, Vec<usize>> = HashMap::new();
    for ((u, v), count) in kept_directed_edges {
        for _ in 0..count {
            boundary_adj.entry(u).or_default().push(v);
        }
    }

    let mut raw_cycles: Vec<Vec<Point2D>> = Vec::new();
    while let Some(start_u) = boundary_adj
        .iter()
        .filter(|(_, vs)| !vs.is_empty())
        .map(|(&u, _)| u)
        .min()
    {
        let mut cycle_verts: Vec<usize> = vec![start_u];
        let mut cur = start_u;
        let mut prev_dir: Option<Point2D> = None;

        for _ in 0..(half_count + 2) {
            let next_v = {
                let Some(neighbors) = boundary_adj.get_mut(&cur) else {
                    break;
                };
                if neighbors.is_empty() {
                    break;
                }
                if neighbors.len() == 1 {
                    neighbors.pop().unwrap()
                } else if let Some(pd) = prev_dir {
                    // Pinch vertex with degree > 1: choose the sharpest right/left turn that keeps
                    // the cycle simple.
                    let base_ang = (-pd.y).atan2(-pd.x);
                    let mut best_i = 0usize;
                    let mut best_delta = f64::INFINITY;
                    for (idx, &cand) in neighbors.iter().enumerate() {
                        let d = vertices[cand].sub(vertices[cur]);
                        let ang = d.y.atan2(d.x);
                        let mut delta = base_ang - ang;
                        while delta <= 0.0 {
                            delta += 2.0 * PI;
                        }
                        if delta < best_delta {
                            best_delta = delta;
                            best_i = idx;
                        }
                    }
                    neighbors.swap_remove(best_i)
                } else {
                    neighbors.pop().unwrap()
                }
            };

            prev_dir = Some(vertices[next_v].sub(vertices[cur]));
            cur = next_v;
            if cur == start_u {
                break;
            }
            cycle_verts.push(cur);
        }

        if cycle_verts.len() >= 3 {
            let pts: Vec<Point2D> = cycle_verts.into_iter().map(|vid| vertices[vid]).collect();
            let ring = clean_ring(&pts, snap_eps);
            if ring.len() >= 3 {
                raw_cycles.push(ring);
            }
        }
    }

    let mut outers = Vec::new();
    let mut holes = Vec::new();
    for ring in raw_cycles {
        let area = ring_signed_area(&ring);
        if area >= min_ring_area {
            outers.push(ring);
        } else if area <= -min_ring_area {
            holes.push(ring);
        }
    }

    // Sort outer rings largest-area first so `outer_rings[0]` is always the primary boundary.
    outers.sort_by(|a, b| ring_signed_area(b).total_cmp(&ring_signed_area(a)));

    (outers, holes, inter_count)
}

/// Find a point guaranteed to lie strictly inside simple polygon `ring` via critical-Y scanline.
fn find_strict_interior_point(ring: &[Point2D]) -> Option<Point2D> {
    if ring.len() < 3 {
        return None;
    }
    let mut ys: Vec<f64> = ring.iter().map(|p| p.y).collect();
    ys.sort_by(|a, b| a.total_cmp(b));
    ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);
    if ys.len() < 2 {
        return None;
    }

    // Pick the widest vertical slab between consecutive vertex Y coordinates for maximum numerical stability.
    let mut best_y = 0.5 * (ys[0] + ys[1]);
    let mut best_span = ys[1] - ys[0];
    for w in ys.windows(2) {
        let span = w[1] - w[0];
        if span > best_span {
            best_span = span;
            best_y = 0.5 * (w[0] + w[1]);
        }
    }

    let xs = scanline_ring_crossings(ring, best_y);
    if xs.len() < 2 {
        return None;
    }
    // Midpoint of first (or widest) interior crossing pair is strictly inside the face.
    let mut best_x = 0.5 * (xs[0] + xs[1]);
    let mut best_w = xs[1] - xs[0];
    for pair in xs.as_chunks::<2>().0 {
        let w = pair[1] - pair[0];
        if w > best_w {
            best_w = w;
            best_x = 0.5 * (pair[0] + pair[1]);
        }
    }
    Some(Point2D::new(best_x, best_y))
}

/// Offset a complete [`ContourPolygon`] (outer boundary + optional `Through` interior holes)
/// outward by anisotropic `margins`, resolving any resulting self-intersections and collapsing
/// holes that vanish under the margin inset.
pub fn offset_contour_polygon(
    contour: &ContourPolygon,
    margins: FloatMargins,
    config: ContourOffsetConfig,
) -> OffsetContourResult {
    let raw_outer: Vec<Point2D> = contour.outer.iter().copied().map(Point2D::from).collect();
    let offset_outer_raw = build_raw_offset_ring(&raw_outer, margins, true, config);
    if offset_outer_raw.len() < 3 {
        return OffsetContourResult::default();
    }

    let mut total_intersections = 0usize;
    let (mut outer_rings, mut hole_rings) = if config.resolve_intersections {
        let (outers, auto_holes, ic) = resolve_self_intersections(
            &offset_outer_raw,
            config.snap_epsilon,
            config.min_ring_area,
        );
        total_intersections += ic;
        (outers, auto_holes)
    } else {
        (vec![offset_outer_raw], Vec::new())
    };

    // Inset each original interior hole inward by `margins` (shrinking the open region).
    let mut collapsed_holes = 0usize;
    for hole in &contour.holes {
        let hole_pts: Vec<Point2D> = hole.iter().copied().map(Point2D::from).collect();
        let cleaned_hole = clean_ring(&hole_pts, config.snap_epsilon);
        if cleaned_hole.len() < 3 {
            collapsed_holes += 1;
            continue;
        }
        let pos_hole = normalize_ring_orientation(cleaned_hole, true);
        let inset_raw = build_raw_offset_ring(&pos_hole, margins, false, config);
        if inset_raw.len() < 3 {
            collapsed_holes += 1;
            continue;
        }

        let surviving_sub_holes: Vec<Vec<Point2D>> = if config.resolve_intersections {
            let (mut sub_pos, _sub_neg, ic) =
                resolve_self_intersections(&inset_raw, config.snap_epsilon, config.min_ring_area);
            total_intersections += ic;
            // Verify every surviving inset piece lies inside the original hole AND respects
            // the full inward margin clearance (rejecting double-inverted inside-out loops).
            sub_pos.retain(|sub| {
                find_strict_interior_point(sub).is_some_and(|p| {
                    point_in_ring_evenodd(p, &pos_hole)
                        && point_satisfies_hole_clearance(
                            p,
                            &pos_hole,
                            margins,
                            config.metric,
                            config.snap_epsilon,
                        )
                })
            });
            sub_pos
        } else if ring_signed_area(&inset_raw) >= config.min_ring_area
            && find_strict_interior_point(&inset_raw).is_some_and(|p| {
                point_in_ring_evenodd(p, &pos_hole)
                    && point_satisfies_hole_clearance(
                        p,
                        &pos_hole,
                        margins,
                        config.metric,
                        config.snap_epsilon,
                    )
            })
        {
            vec![inset_raw]
        } else {
            Vec::new()
        };

        if surviving_sub_holes.is_empty() {
            collapsed_holes += 1;
        } else {
            for sub in surviving_sub_holes {
                // Canonical hole orientation: negative signed area.
                hole_rings.push(normalize_ring_orientation(sub, false));
            }
        }
    }

    // Remove any degenerate outer rings and compute combined bounds.
    outer_rings.retain(|r| ring_signed_area(r) >= config.min_ring_area);
    let mut bounds: Option<Aabb2D> = None;
    for r in &outer_rings {
        if let Some(rb) = ring_bounds(r) {
            bounds = Some(match bounds {
                Some(prev) => prev.union(rb),
                None => rb,
            });
        }
    }

    OffsetContourResult {
        outer_rings,
        hole_rings,
        bounds: bounds.unwrap_or(Aabb2D::ZERO),
        resolved_intersections: total_intersections,
        collapsed_holes,
    }
}

/// Compute sorted X-coordinates where horizontal scanline `y` crosses closed polygon `ring`
/// using the standard half-open vertex interval convention (`(a.y <= y < b.y) || (b.y <= y < a.y)`).
pub fn scanline_ring_crossings(ring: &[Point2D], y: f64) -> Vec<f64> {
    let n = ring.len();
    if n < 3 {
        return Vec::new();
    }
    let mut xs = Vec::new();
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        if (a.y <= y && b.y > y) || (b.y <= y && a.y > y) {
            let t = (y - a.y) / (b.y - a.y);
            xs.push(a.x + t * (b.x - a.x));
        }
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    xs
}

/// Merge overlapping or abutting horizontal intervals into sorted disjoint intervals.
pub fn merge_intervals(mut intervals: Vec<WrapInterval>, eps: f64) -> Vec<WrapInterval> {
    intervals.retain(|iv| iv.max_x > iv.min_x + SPATIAL_EPS);
    if intervals.is_empty() {
        return intervals;
    }
    intervals.sort_by(|a, b| {
        a.min_x
            .total_cmp(&b.min_x)
            .then_with(|| a.max_x.total_cmp(&b.max_x))
    });
    let mut merged: Vec<WrapInterval> = Vec::with_capacity(intervals.len());
    for iv in intervals {
        if let Some(last) = merged.last_mut()
            && iv.min_x <= last.max_x + eps
        {
            last.max_x = last.max_x.max(iv.max_x);
            continue;
        }
        merged.push(iv);
    }
    merged
}

/// Subtract `blocked` intervals from a base list of `open` intervals, returning sorted disjoint
/// surviving intervals.
pub fn subtract_intervals(open: &[WrapInterval], blocked: &[WrapInterval]) -> Vec<WrapInterval> {
    let mut current: Vec<WrapInterval> = open.to_vec();
    for &blk in blocked {
        if blk.is_empty() {
            continue;
        }
        let mut next = Vec::with_capacity(current.len() + 1);
        for seg in current {
            if blk.max_x <= seg.min_x + SPATIAL_EPS || blk.min_x >= seg.max_x - SPATIAL_EPS {
                next.push(seg);
            } else {
                if blk.min_x > seg.min_x + SPATIAL_EPS {
                    next.push(WrapInterval::new(seg.min_x, blk.min_x));
                }
                if blk.max_x < seg.max_x - SPATIAL_EPS {
                    next.push(WrapInterval::new(blk.max_x, seg.max_x));
                }
            }
        }
        current = next;
        if current.is_empty() {
            break;
        }
    }
    current
}

/// Compute exact solid blocked horizontal intervals at a single scanline `y` for `offset_contour`.
///
/// When `include_holes == true` (`Through` mode), interior hole intervals are subtracted from
/// outer solid intervals so text can flow inside the hole.
pub fn scanline_solid_intervals(
    contour: &OffsetContourResult,
    y: f64,
    include_holes: bool,
) -> Vec<WrapInterval> {
    let mut outer_spans = Vec::new();
    for ring in &contour.outer_rings {
        let xs = scanline_ring_crossings(ring, y);
        for pair in xs.as_chunks::<2>().0 {
            outer_spans.push(WrapInterval::new(pair[0], pair[1]));
        }
    }
    let merged_outer = merge_intervals(outer_spans, 1e-6);
    if !include_holes || contour.hole_rings.is_empty() || merged_outer.is_empty() {
        return merged_outer;
    }

    let mut hole_spans = Vec::new();
    for hole in &contour.hole_rings {
        let xs = scanline_ring_crossings(hole, y);
        for pair in xs.as_chunks::<2>().0 {
            hole_spans.push(WrapInterval::new(pair[0], pair[1]));
        }
    }
    let merged_holes = merge_intervals(hole_spans, 1e-6);
    subtract_intervals(&merged_outer, &merged_holes)
}

/// Compute the exact swept solid blocked intervals across a vertical band `[y0, y1]`.
///
/// Partitions `[y0, y1]` at every polygon vertex Y inside `(y0, y1)`. Across each vertex-free
/// sub-slab `[ya, yb]`, solid intervals move linearly between `ya` and `yb`, so sweeping the
/// paired endpoints yields the exact continuous 2D shadow of the polygon over `[y0, y1]`.
pub fn band_blocked_intervals(
    contour: &OffsetContourResult,
    y0: f64,
    y1: f64,
    include_holes: bool,
) -> Vec<WrapInterval> {
    let band_top = y0.min(y1);
    let band_bot = y0.max(y1);
    if contour.is_empty()
        || band_bot <= contour.bounds.min_y + SPATIAL_EPS
        || band_top >= contour.bounds.max_y - SPATIAL_EPS
    {
        return Vec::new();
    }

    let eff_top = band_top.max(contour.bounds.min_y);
    let eff_bot = band_bot.min(contour.bounds.max_y);
    if eff_bot <= eff_top + SPATIAL_EPS {
        return scanline_solid_intervals(contour, eff_top, include_holes);
    }

    // Collect all critical Y values (band endpoints + all vertices strictly inside the band).
    let mut crit_y: Vec<f64> = vec![eff_top, eff_bot];
    for ring in &contour.outer_rings {
        for p in ring {
            if p.y > eff_top + 1e-7 && p.y < eff_bot - 1e-7 {
                crit_y.push(p.y);
            }
        }
    }
    if include_holes {
        for hole in &contour.hole_rings {
            for p in hole {
                if p.y > eff_top + 1e-7 && p.y < eff_bot - 1e-7 {
                    crit_y.push(p.y);
                }
            }
        }
    }
    crit_y.sort_by(|a, b| a.total_cmp(b));
    crit_y.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);

    let mut all_blocked: Vec<WrapInterval> = Vec::new();

    for slab in crit_y.windows(2) {
        let ya = slab[0];
        let yb = slab[1];
        let dy = yb - ya;
        if dy <= 1e-9 {
            continue;
        }
        let eps = (dy * 1e-4).min(1e-6);
        let top_spans = scanline_solid_intervals(contour, ya + eps, include_holes);
        let bot_spans = scanline_solid_intervals(contour, yb - eps, include_holes);

        if top_spans.len() == bot_spans.len() {
            // Exact linear interpolation across vertex-free slab: sweep each strip's [min_x, max_x].
            for (t_sp, b_sp) in top_spans.iter().zip(bot_spans.iter()) {
                all_blocked.push(WrapInterval::new(
                    t_sp.min_x.min(b_sp.min_x),
                    t_sp.max_x.max(b_sp.max_x),
                ));
            }
        } else {
            // Defensive fallback if numerical degeneracy changed span count: union top, mid, bot.
            all_blocked.extend(top_spans);
            all_blocked.extend(scanline_solid_intervals(
                contour,
                0.5 * (ya + yb),
                include_holes,
            ));
            all_blocked.extend(bot_spans);
        }
    }

    // Also include horizontal edge segments lying directly inside `[eff_top, eff_bot]` on outer rings.
    for ring in &contour.outer_rings {
        let n = ring.len();
        for i in 0..n {
            let a = ring[i];
            let b = ring[(i + 1) % n];
            if (a.y - b.y).abs() <= 1e-7 && a.y >= eff_top - 1e-7 && a.y <= eff_bot + 1e-7 {
                all_blocked.push(WrapInterval::new(a.x, b.x));
            }
        }
    }

    merge_intervals(all_blocked, 1e-5)
}

/// Horizontal column & vertical line-band parameters for wrap-lane slicing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WrapBandQuery {
    pub y0: f64,
    pub y1: f64,
    pub lane_min_x: f64,
    pub lane_max_x: f64,
    pub min_lane_width: f64,
}

impl WrapBandQuery {
    #[inline]
    pub const fn new(
        y0: f64,
        y1: f64,
        lane_min_x: f64,
        lane_max_x: f64,
        min_lane_width: f64,
    ) -> Self {
        Self {
            y0,
            y1,
            lane_min_x,
            lane_max_x,
            min_lane_width,
        }
    }
}

/// Slice a single offset contour across text band `query`, applying [`FloatWrapMode`],
/// [`TextFlowSide`], and `query.min_lane_width`.
pub fn slice_contour_wrap_lanes(
    contour: &OffsetContourResult,
    wrap_mode: FloatWrapMode,
    text_flow: TextFlowSide,
    query: WrapBandQuery,
) -> ContourWrapSlice {
    let y0 = query.y0;
    let y1 = query.y1;
    let base_min = query.lane_min_x.min(query.lane_max_x);
    let base_max = query.lane_min_x.max(query.lane_max_x);
    let min_w = query.min_lane_width.max(SPATIAL_EPS);

    if base_max - base_min < min_w - SPATIAL_EPS {
        return ContourWrapSlice {
            y0,
            y1,
            blocked_spans: Vec::new(),
            lanes: Vec::new(),
        };
    }

    // Non-excluding modes leave the entire column open.
    if !wrap_mode.excludes_text() || contour.is_empty() {
        return ContourWrapSlice {
            y0,
            y1,
            blocked_spans: Vec::new(),
            lanes: vec![WrapLane {
                min_x: base_min,
                max_x: base_max,
                inside_hole: false,
            }],
        };
    }

    // Check vertical intersection with contour bounding box.
    let band_top = y0.min(y1);
    let band_bot = y0.max(y1);
    if band_bot <= contour.bounds.min_y + SPATIAL_EPS
        || band_top >= contour.bounds.max_y - SPATIAL_EPS
        || contour.bounds.max_x <= base_min + SPATIAL_EPS
        || contour.bounds.min_x >= base_max - SPATIAL_EPS
    {
        return ContourWrapSlice {
            y0,
            y1,
            blocked_spans: Vec::new(),
            lanes: vec![WrapLane {
                min_x: base_min,
                max_x: base_max,
                inside_hole: false,
            }],
        };
    }

    let blocked_spans: Vec<WrapInterval> = match wrap_mode {
        FloatWrapMode::TopAndBottom => vec![WrapInterval::new(base_min, base_max)],
        FloatWrapMode::Square => {
            vec![WrapInterval::new(
                contour.bounds.min_x.max(base_min),
                contour.bounds.max_x.min(base_max),
            )]
        }
        FloatWrapMode::Tight => {
            // Tight wraps tightly to the outer hull contour, closing interior holes.
            let raw = band_blocked_intervals(contour, band_top, band_bot, false);
            if raw.is_empty() {
                Vec::new()
            } else {
                let min_x = raw.first().map_or(base_min, |s| s.min_x).max(base_min);
                let max_x = raw.last().map_or(base_max, |s| s.max_x).min(base_max);
                if max_x > min_x + SPATIAL_EPS {
                    vec![WrapInterval::new(min_x, max_x)]
                } else {
                    Vec::new()
                }
            }
        }
        FloatWrapMode::Through => {
            // Through preserves exterior concavities AND opens interior inset holes!
            band_blocked_intervals(contour, band_top, band_bot, true)
                .into_iter()
                .filter_map(|iv| {
                    let lo = iv.min_x.max(base_min);
                    let hi = iv.max_x.min(base_max);
                    if hi > lo + SPATIAL_EPS {
                        Some(WrapInterval::new(lo, hi))
                    } else {
                        None
                    }
                })
                .collect()
        }
        FloatWrapMode::BehindText | FloatWrapMode::InFrontOfText => Vec::new(),
    };

    if blocked_spans.is_empty() {
        return ContourWrapSlice {
            y0,
            y1,
            blocked_spans,
            lanes: vec![WrapLane {
                min_x: base_min,
                max_x: base_max,
                inside_hole: false,
            }],
        };
    }

    let outer_block_min = blocked_spans.first().map_or(base_max, |s| s.min_x);
    let outer_block_max = blocked_spans.last().map_or(base_min, |s| s.max_x);

    let open = subtract_intervals(&[WrapInterval::new(base_min, base_max)], &blocked_spans);

    let y_mid = 0.5 * (band_top + band_bot);
    let mut candidate_lanes: Vec<WrapLane> = open
        .into_iter()
        .filter(|iv| iv.width() >= min_w - SPATIAL_EPS)
        .map(|iv| {
            let mid_pt = Point2D::new(0.5 * (iv.min_x + iv.max_x), y_mid);
            let inside_hole = wrap_mode == FloatWrapMode::Through
                && contour
                    .hole_rings
                    .iter()
                    .any(|h| point_in_ring_evenodd(mid_pt, h));
            WrapLane {
                min_x: iv.min_x,
                max_x: iv.max_x,
                inside_hole,
            }
        })
        .collect();

    // Apply TextFlowSide filtering.
    match text_flow {
        TextFlowSide::BothSides => {}
        TextFlowSide::LeftOnly => {
            candidate_lanes.retain(|lane| lane.max_x <= outer_block_min + 1e-4);
        }
        TextFlowSide::RightOnly => {
            candidate_lanes.retain(|lane| lane.min_x >= outer_block_max - 1e-4);
        }
        TextFlowSide::LargestOnly => {
            if candidate_lanes.len() > 1 {
                let mut best_idx = 0usize;
                let mut best_w = candidate_lanes[0].width();
                for (i, lane) in candidate_lanes.iter().enumerate().skip(1) {
                    if lane.width() > best_w + SPATIAL_EPS {
                        best_w = lane.width();
                        best_idx = i;
                    }
                }
                let best = candidate_lanes[best_idx];
                candidate_lanes.clear();
                candidate_lanes.push(best);
            }
        }
    }

    ContourWrapSlice {
        y0,
        y1,
        blocked_spans,
        lanes: candidate_lanes,
    }
}

/// An indexed float contour entry stored inside [`PageContourWrapIndex`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedFloatContour {
    pub id: u32,
    pub wrap_mode: FloatWrapMode,
    pub text_flow: TextFlowSide,
    pub contour: OffsetContourResult,
}

/// Page-wide R-Tree-accelerated multi-contour wrap-lane query engine.
///
/// Combines [`RTreeIndex`] band filtering with exact per-contour scanline slicing so pages with
/// hundreds of `Tight`/`Through` shapes answer line-wrap queries in `O(log N + k)` time.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PageContourWrapIndex {
    entries: Vec<IndexedFloatContour>,
    tree: RTreeIndex<usize>,
    min_lane_width: f64,
}

impl PageContourWrapIndex {
    /// Build a page-wide STR-packed contour wrap index.
    pub fn build(entries: Vec<IndexedFloatContour>, min_lane_width: f64) -> Self {
        let items: Vec<(Aabb2D, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.wrap_mode.excludes_text() && !e.contour.is_empty())
            .map(|(idx, e)| (e.contour.bounds, idx))
            .collect();
        let tree = RTreeIndex::bulk_load_str(items, RTreeConfig::default());
        Self {
            entries,
            tree,
            min_lane_width: min_lane_width.max(SPATIAL_EPS),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Compute surviving horizontal text lanes across `[y0, y1]` inside `[lane_min_x, lane_max_x]`
    /// taking every intersecting float's `wrap_mode` and `text_flow` into account.
    pub fn query_lanes(
        &self,
        y0: f64,
        y1: f64,
        lane_min_x: f64,
        lane_max_x: f64,
    ) -> ContourWrapSlice {
        let base_min = lane_min_x.min(lane_max_x);
        let base_max = lane_min_x.max(lane_max_x);
        let band_top = y0.min(y1);
        let band_bot = y0.max(y1);

        let query_box = Aabb2D::new(base_min, band_top, base_max, band_bot);
        let hits = self.tree.query_rect(query_box);
        if hits.is_empty() {
            let lanes = if base_max - base_min >= self.min_lane_width - SPATIAL_EPS {
                vec![WrapLane {
                    min_x: base_min,
                    max_x: base_max,
                    inside_hole: false,
                }]
            } else {
                Vec::new()
            };
            return ContourWrapSlice {
                y0: band_top,
                y1: band_bot,
                blocked_spans: Vec::new(),
                lanes,
            };
        }

        // Start with the full column interval and intersect with each float's permitted lanes!
        let mut surviving: Vec<WrapInterval> = vec![WrapInterval::new(base_min, base_max)];
        let mut all_blocked: Vec<WrapInterval> = Vec::new();
        let mut hole_candidates: Vec<&OffsetContourResult> = Vec::new();

        for hit in hits {
            let entry = &self.entries[hit.value];
            let slice = slice_contour_wrap_lanes(
                &entry.contour,
                entry.wrap_mode,
                entry.text_flow,
                WrapBandQuery::new(band_top, band_bot, base_min, base_max, SPATIAL_EPS),
            );
            all_blocked.extend(slice.blocked_spans);
            if entry.wrap_mode == FloatWrapMode::Through && !entry.contour.hole_rings.is_empty() {
                hole_candidates.push(&entry.contour);
            }

            // Convert permitted lanes of this float into interval intersection with `surviving`.
            let permitted: Vec<WrapInterval> = slice
                .lanes
                .iter()
                .map(|l| WrapInterval::new(l.min_x, l.max_x))
                .collect();
            surviving = intersect_interval_sets(&surviving, &permitted);
            if surviving.is_empty() {
                break;
            }
        }

        let y_mid = 0.5 * (band_top + band_bot);
        let lanes: Vec<WrapLane> = surviving
            .into_iter()
            .filter(|iv| iv.width() >= self.min_lane_width - SPATIAL_EPS)
            .map(|iv| {
                let mid_pt = Point2D::new(0.5 * (iv.min_x + iv.max_x), y_mid);
                let inside_hole = hole_candidates.iter().any(|c| {
                    c.hole_rings
                        .iter()
                        .any(|h| point_in_ring_evenodd(mid_pt, h))
                });
                WrapLane {
                    min_x: iv.min_x,
                    max_x: iv.max_x,
                    inside_hole,
                }
            })
            .collect();

        ContourWrapSlice {
            y0: band_top,
            y1: band_bot,
            blocked_spans: merge_intervals(all_blocked, 1e-5),
            lanes,
        }
    }

    /// Advance monotonically from `start_y` to the earliest `y >= start_y` where a line of height
    /// `line_height` has at least one viable text lane inside `[lane_min_x, lane_max_x]`.
    pub fn next_clear_y(
        &self,
        start_y: f64,
        line_height: f64,
        lane_min_x: f64,
        lane_max_x: f64,
        page_bottom: f64,
    ) -> Option<f64> {
        let mut cur_y = start_y;
        let lh = line_height.max(1.0);
        let max_steps = self.entries.len().saturating_mul(6).saturating_add(32);

        for _ in 0..max_steps {
            if cur_y + lh > page_bottom + SPATIAL_EPS {
                return None;
            }
            let slice = self.query_lanes(cur_y, cur_y + lh, lane_min_x, lane_max_x);
            if !slice.lanes.is_empty() {
                return Some(cur_y);
            }
            let hits = self
                .tree
                .query_rect(Aabb2D::new(lane_min_x, cur_y, lane_max_x, cur_y + lh));
            let mut next_jump: Option<f64> = None;
            for hit in hits {
                let bottom = self.entries[hit.value].contour.bounds.max_y;
                if bottom > cur_y + 1e-4 {
                    next_jump = Some(match next_jump {
                        Some(prev) => prev.min(bottom),
                        None => bottom,
                    });
                }
            }
            {
                let ny = next_jump?;
                cur_y = ny
            }
        }
        None
    }
}

/// Exact intersection of two sorted disjoint interval sets.
fn intersect_interval_sets(a: &[WrapInterval], b: &[WrapInterval]) -> Vec<WrapInterval> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let lo = a[i].min_x.max(b[j].min_x);
        let hi = a[i].max_x.min(b[j].max_x);
        if hi > lo + SPATIAL_EPS {
            out.push(WrapInterval::new(lo, hi));
        }
        if a[i].max_x < b[j].max_x {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// Return the closest point on line segment `[a, b]` to `p`.
#[inline]
fn closest_point_on_segment(p: Point2D, a: Point2D, b: Point2D) -> Point2D {
    let ab = b.sub(a);
    let len_sq = ab.length_sq();
    if len_sq <= SPATIAL_EPS * SPATIAL_EPS {
        return a;
    }
    let t = (p.sub(a).dot(ab) / len_sq).clamp(0.0, 1.0);
    a.add(ab.scale(t))
}

/// Verify that interior point `p` stays at least the required anisotropic inward margin away from
/// every boundary edge of `hole_ring` (prevents inside-out inverted holes from surviving).
fn point_satisfies_hole_clearance(
    p: Point2D,
    hole_ring: &[Point2D],
    margins: FloatMargins,
    metric: AnisotropicMetric,
    tol: f64,
) -> bool {
    let n = hole_ring.len();
    if n < 3 {
        return false;
    }
    let eps = tol.max(1e-4);
    for i in 0..n {
        let a = hole_ring[i];
        let b = hole_ring[(i + 1) % n];
        let q = closest_point_on_segment(p, a, b);
        let v = p.sub(q);
        let dist = v.length();
        let Some(dir) = v.normalized() else {
            return false;
        };
        let req = directional_margin_distance(dir, margins, metric);
        if dist + eps < req {
            return false;
        }
    }
    true
}

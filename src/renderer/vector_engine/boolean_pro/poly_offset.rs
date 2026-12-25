//! General 2D Polygon Offsetting / Inflating / Deflating Engine (`poly_offset`).
//!
//! Provides exact outward inflation (`delta > 0`) and inward deflation (`delta < 0`) for
//! arbitrary polygons with holes, multi-polygons, open polylines, and [`VectorPath`]s:
//! - [`JoinStyle::Miter`] with configurable `miter_limit` (falls back to bevel on acute spikes)
//! - [`JoinStyle::Round`] with adaptive sagitta `arc_tolerance`
//! - [`JoinStyle::Bevel`]
//! - Negative-area inverted loop removal via the Martinez-Rueda-Feito sweepline positive-winding
//!   filter (`winding > 0`) combined with exact reference union (inflate) / intersection (deflate)
//! - Canonical hole winding preservation (CCW outer boundaries, CW holes) and automatic hole
//!   closure when an inflation distance exceeds the hole's inradius.

use std::f64::consts::PI;

use crate::paint::{LineJoin, VectorPath};

use super::sweepline_bool::{
    SweepBooleanOptions, clean_offset_with_reference, clean_self_intersections_positive,
};
use super::{
    BooleanEnginePro, BooleanOp, DEFAULT_AREA_EPS, DEFAULT_SNAP_EPS, MultiPolygon2D, Point2,
    Poly2D, Ring2D, Winding,
};

// ============================================================================
// Public Configuration Types: JoinStyle, EndCapStyle, OffsetConfig
// ============================================================================

/// Corner join geometry used when offsetting polygonal vertices.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JoinStyle {
    /// Extend adjacent offset edges to their sharp intersection, falling back to a bevel
    /// whenever the miter ratio `distance(vertex, miter) / |delta|` exceeds `miter_limit`.
    Miter { miter_limit: f64 },
    /// Connect adjacent offset edges with a circular arc centered at the vertex whose chord
    /// sagitta error is bounded by `arc_tolerance`.
    Round { arc_tolerance: f64 },
    /// Connect adjacent offset edge endpoints with a straight bevel segment.
    Bevel,
}

impl Default for JoinStyle {
    fn default() -> Self {
        Self::Miter { miter_limit: 4.0 }
    }
}

impl JoinStyle {
    /// Create a miter join style with the specified `miter_limit` (clamped to `>= 1.0`).
    #[inline]
    pub fn miter(miter_limit: f64) -> Self {
        Self::Miter {
            miter_limit: if miter_limit.is_finite() {
                miter_limit.max(1.0)
            } else {
                4.0
            },
        }
    }

    /// Create a round join style with the specified chord sagitta tolerance.
    #[inline]
    pub fn round(arc_tolerance: f64) -> Self {
        Self::Round {
            arc_tolerance: if arc_tolerance.is_finite() && arc_tolerance > 0.0 {
                arc_tolerance
            } else {
                0.05
            },
        }
    }

    /// Create a bevel join style.
    #[inline]
    pub const fn bevel() -> Self {
        Self::Bevel
    }
}

impl From<LineJoin> for JoinStyle {
    fn from(join: LineJoin) -> Self {
        match join {
            LineJoin::Miter => Self::Miter { miter_limit: 4.0 },
            LineJoin::Round => Self::Round {
                arc_tolerance: 0.05,
            },
            LineJoin::Bevel => Self::Bevel,
        }
    }
}

/// End-cap style for open polyline buffering ([`offset_polyline`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EndCapStyle {
    /// Flat cap flush with the polyline endpoint.
    Butt,
    /// Flat cap extended outward by the offset radius beyond the polyline endpoint.
    Square,
    /// Semicircular cap centered at the polyline endpoint with sagitta bound `arc_tolerance`.
    Round { arc_tolerance: f64 },
}

impl Default for EndCapStyle {
    fn default() -> Self {
        Self::Round {
            arc_tolerance: 0.05,
        }
    }
}

/// Complete configuration for polygon and polyline offsetting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffsetConfig {
    /// Corner join style (`Miter`, `Round`, or `Bevel`).
    pub join: JoinStyle,
    /// End-cap style for open polylines.
    pub end_cap: EndCapStyle,
    /// Coordinate snapping tolerance passed to the sweepline self-intersection cleaner.
    pub snap_eps: f64,
    /// Minimum output contour area threshold.
    pub area_eps: f64,
    /// Remove redundant collinear vertices on output rings.
    pub clean_collinear: bool,
    /// Optional post-offset Ramer-Douglas-Peucker simplification tolerance (`0.0` = disabled).
    pub simplify_tolerance: f64,
}

impl Default for OffsetConfig {
    fn default() -> Self {
        Self {
            join: JoinStyle::default(),
            end_cap: EndCapStyle::default(),
            snap_eps: DEFAULT_SNAP_EPS,
            area_eps: DEFAULT_AREA_EPS,
            clean_collinear: true,
            simplify_tolerance: 0.0,
        }
    }
}

impl OffsetConfig {
    pub fn with_join(join: JoinStyle) -> Self {
        Self {
            join,
            ..Self::default()
        }
    }

    fn sweep_options(&self) -> SweepBooleanOptions {
        SweepBooleanOptions {
            fill_rule: super::FillRule::NonZero,
            snap_eps: self.snap_eps,
            area_eps: self.area_eps,
            clean_collinear: self.clean_collinear,
        }
    }
}

// ============================================================================
// Core Geometry Helpers: Edge Normals, Arc Sampling & Corner Joins
// ============================================================================

/// Precomputed directed edge descriptor for offsetting.
#[derive(Debug, Clone, Copy)]
struct OffsetEdge {
    a: Point2,
    b: Point2,
    tangent: Point2,
    /// Right-hand unit normal `(t.y, -t.x)` (points OUTWARD from a CCW outer ring and
    /// INTO the interior of a CW hole — i.e., always away from the solid material!).
    outward_normal: Point2,
    length: f64,
}

impl OffsetEdge {
    fn from_points(a: Point2, b: Point2) -> Option<Self> {
        let d = b - a;
        let length = d.length();
        if length <= 1e-12 || !length.is_finite() {
            return None;
        }
        let tangent = Point2::new(d.x / length, d.y / length);
        let outward_normal = Point2::new(tangent.y, -tangent.x);
        Some(Self {
            a,
            b,
            tangent,
            outward_normal,
            length,
        })
    }
}

/// Emit intermediate circular arc points (strictly between `start_pt` and `end_pt`) centered at
/// `center` with radius `radius` sweeping by `signed_sweep` radians.
fn emit_arc_points(
    center: Point2,
    start_vec: Point2,
    radius: f64,
    signed_sweep: f64,
    arc_tolerance: f64,
    out: &mut Vec<Point2>,
) {
    let abs_sweep = signed_sweep.abs();
    if abs_sweep <= 1e-9 || radius <= 1e-12 {
        return;
    }

    let tol = arc_tolerance.clamp(1e-6, radius * 0.5).max(1e-6);
    let cos_half = (1.0 - tol / radius).clamp(-1.0, 1.0);
    let max_step = (2.0 * cos_half.acos()).max(1e-3);
    let steps = (abs_sweep / max_step).ceil().clamp(2.0, 512.0) as usize;

    let start_angle = start_vec.y.atan2(start_vec.x);
    let step_angle = signed_sweep / (steps as f64);

    for k in 1..steps {
        let ang = start_angle + step_angle * (k as f64);
        let (s, c) = ang.sin_cos();
        out.push(Point2::new(center.x + radius * c, center.y + radius * s));
    }
}

/// Emit join vertices at vertex `v` between incoming `prev` edge and outgoing `curr` edge
/// for signed offset `delta` (positive = inflate away from solid, negative = deflate into solid).
fn emit_corner_join(
    v: Point2,
    prev: &OffsetEdge,
    curr: &OffsetEdge,
    delta: f64,
    join: JoinStyle,
    out: &mut Vec<Point2>,
) {
    let n1 = prev.outward_normal;
    let n2 = curr.outward_normal;
    let p1 = v + n1 * delta;
    let p2 = v + n2 * delta;

    let cross = n1.cross(n2);
    let dot = n1.dot(n2).clamp(-1.0, 1.0);

    // Nearly collinear continuation: emit single offset vertex.
    if cross.abs() <= 1e-10 && dot > 0.0 {
        out.push(p2);
        return;
    }

    // Outer (convex) corner relative to offset direction when `delta * cross > 0`.
    let is_outer_corner = delta * cross > 0.0;

    if is_outer_corner {
        match join {
            JoinStyle::Bevel => {
                out.push(p1);
                out.push(p2);
            }
            JoinStyle::Miter { miter_limit } => {
                let limit = miter_limit.max(1.0);
                let denom = 1.0 + dot;
                // Miter length ratio squared is `2 / (1 + dot)`.
                if denom > 1e-12 && 2.0 <= limit * limit * denom {
                    let scale = delta / denom;
                    let q = v + (n1 + n2) * scale;
                    out.push(q);
                } else {
                    // Acute angle exceeds miter limit -> clean bevel fallback.
                    out.push(p1);
                    out.push(p2);
                }
            }
            JoinStyle::Round { arc_tolerance } => {
                out.push(p1);
                let theta = dot.acos();
                let signed_sweep = if cross >= 0.0 { theta } else { -theta };
                let start_vec = p1 - v;
                emit_arc_points(v, start_vec, delta.abs(), signed_sweep, arc_tolerance, out);
                out.push(p2);
            }
        }
    } else {
        // Inner (reflex / concave) corner relative to offset direction.
        // Try exact intersection of the two shifted edge segments if it lies cleanly within spans.
        if cross.abs() > 1e-11 {
            let diff = p2 - p1;
            let s = diff.cross(curr.tangent) / cross;
            let u = diff.cross(prev.tangent) / cross;
            let margin = 1e-9;
            if s >= -prev.length - margin
                && s <= margin
                && u >= -margin
                && u <= curr.length + margin
            {
                let q = p1 + prev.tangent * s;
                out.push(q);
                return;
            }
        }

        // Shifted segments do not meet cleanly within their spans: emit the exact reflex pocket
        // `(p1, v, p2)` so the sweepline positive-winding filter trims any negative-area loop
        // cleanly without creating spurious overshoot spikes!
        out.push(p1);
        out.push(v);
        out.push(p2);
    }
}

/// Construct the raw (possibly self-intersecting) offset contour for a single oriented closed ring.
///
/// Assumes the caller has already oriented the ring properly (CCW for outer boundary, CW for hole).
/// Returns `None` if the ring has fewer than 3 valid edges.
fn build_raw_offset_ring(ring: &Ring2D, delta: f64, join: JoinStyle) -> Option<Ring2D> {
    let cleaned = ring.cleaned(1e-10);
    let n = cleaned.vertices.len();
    if n < 3 {
        return None;
    }

    let mut edges: Vec<OffsetEdge> = Vec::with_capacity(n);
    for i in 0..n {
        if let Some(e) = OffsetEdge::from_points(cleaned.vertices[i], cleaned.vertices[(i + 1) % n])
        {
            edges.push(e);
        }
    }
    let m = edges.len();
    if m < 3 {
        return None;
    }

    let mut out_pts: Vec<Point2> = Vec::with_capacity(m * 3);
    for i in 0..m {
        let prev = &edges[(i + m - 1) % m];
        let curr = &edges[i];
        emit_corner_join(curr.a, prev, curr, delta, join, &mut out_pts);
    }

    let mut raw = Ring2D::from_points(out_pts);
    raw.remove_consecutive_duplicates(1e-11);
    if raw.vertices.len() < 3 {
        None
    } else {
        Some(raw)
    }
}

/// Filter out any spurious over-deflated components that might appear only in pathological
/// deep-spiral geometry: for a valid deflation by `|delta|`, every component must lie inside the
/// original polygon and (for non-bevel joins) its deepest interior point must have positive
/// clearance from the original boundary.
fn filter_valid_deflated_components(
    candidate: MultiPolygon2D,
    original: &Poly2D,
    abs_delta: f64,
    join: JoinStyle,
) -> MultiPolygon2D {
    let min_clearance = match join {
        JoinStyle::Bevel => 1e-7,
        JoinStyle::Miter { .. } | JoinStyle::Round { .. } => abs_delta * 0.25,
    };
    let mut kept = Vec::with_capacity(candidate.polygons.len());
    for poly in candidate.polygons {
        if poly.is_empty() {
            continue;
        }
        // Check that at least one interior probe point lies inside `original` with valid clearance.
        if let Some(probe) = poly.interior_probe_point()
            && original.contains_point(probe)
        {
            let d = original.distance_to_boundary(probe);
            // If probe is on a very thin valid sliver, verify either probe or centroid or max vertex distance.
            if d >= min_clearance - 1e-6
                || poly
                    .outer
                    .vertices
                    .iter()
                    .any(|&v| original.distance_to_boundary(v) >= abs_delta * 0.5)
            {
                kept.push(poly);
            }
        }
    }
    MultiPolygon2D::from_polys(kept)
}

// ============================================================================
// Public Offsetting APIs
// ============================================================================

/// Offset a single [`Poly2D`] (outer CCW boundary + CW holes) by signed distance `delta`
/// using the specified [`JoinStyle`].
///
/// - `delta > 0.0`: inflates the polygon outward (expanding the outer ring and shrinking holes;
///   holes whose inradius is `<= delta` collapse and vanish cleanly).
/// - `delta < 0.0`: deflates the polygon inward (shrinking the outer ring and expanding holes;
///   negative-area inverted loops are trimmed via the sweepline positive-winding filter, and
///   thin necks pinch cleanly into disjoint islands).
/// - `delta == 0.0`: returns a normalized copy of `poly`.
pub fn offset_polygon(poly: &Poly2D, delta: f64, join: JoinStyle) -> MultiPolygon2D {
    offset_polygon_with_config(poly, delta, OffsetConfig::with_join(join))
}

/// Offset a single [`Poly2D`] using full [`OffsetConfig`] control.
pub fn offset_polygon_with_config(
    poly: &Poly2D,
    delta: f64,
    config: OffsetConfig,
) -> MultiPolygon2D {
    if poly.is_empty() || !delta.is_finite() {
        return MultiPolygon2D::new();
    }

    let mut normalized = poly.clone();
    normalized.normalize(config.snap_eps);
    if normalized.is_empty() {
        return MultiPolygon2D::new();
    }

    if delta.abs() <= config.snap_eps {
        return MultiPolygon2D::from_poly(normalized);
    }

    let is_inflate = delta > 0.0;
    let sweep_opts = config.sweep_options();

    // Quick over-deflation rejection: if `|delta|` exceeds half the smaller bbox dimension,
    // no point can remain inside the deflated polygon!
    if !is_inflate {
        let bb = normalized.bbox();
        let min_span = bb.width().min(bb.height());
        if delta.abs() * 2.0 >= min_span - config.snap_eps {
            return MultiPolygon2D::new();
        }
    }

    // Build raw offset rings for outer boundary and every hole.
    let mut raw_rings: Vec<Ring2D> = Vec::with_capacity(1 + normalized.holes.len());
    if let Some(raw_outer) = build_raw_offset_ring(&normalized.outer, delta, config.join) {
        // Quick over-deflation check for a simple convex polygon without holes:
        // if a strictly convex outer ring deflates to negative signed area with no self-crossings,
        // it has completely inverted -> empty!
        if !is_inflate
            && normalized.holes.is_empty()
            && normalized.outer.is_convex()
            && raw_outer.signed_area() <= config.area_eps
        {
            return MultiPolygon2D::new();
        }
        raw_rings.push(raw_outer);
    } else {
        return MultiPolygon2D::new();
    }

    // Handle holes:
    // - On inflation (`delta > 0`): each CW hole shrinks inward by `delta`. If a convex hole
    //   completely collapses (inverts to CCW or vanishes), omitting it cleanly closes the hole!
    //   If a non-convex hole partially collapses, its raw offset ring keeps CW (`-1`) in surviving
    //   hole pockets and flips to CCW (`+1`) in collapsed regions, which adds to outer `+1` -> `+2 > 0`
    //   so collapsed pockets vanish cleanly!
    // - On deflation (`delta < 0`): each CW hole expands outward by `|delta|`, subtracting from the
    //   solid material (`w_hole = -1`).
    for hole in &normalized.holes {
        if is_inflate {
            // Check quick collapse of hole by bbox span.
            let hbb = hole.bbox();
            if delta * 2.0 >= hbb.width().min(hbb.height()) - config.snap_eps {
                continue;
            }
            // Deflate the hole as a positive CCW polygon by `-delta` first to obtain exact
            // surviving hole regions (eliminating any inverted hole loops cleanly!).
            let mut hole_as_ccw = hole.clone();
            hole_as_ccw.ensure_winding(Winding::Ccw);
            let hole_poly = Poly2D::from_outer(hole_as_ccw);
            let shrunk_holes = offset_polygon_with_config(&hole_poly, -delta, config);
            for sh in shrunk_holes.polygons {
                let mut cw_hole = sh.outer;
                cw_hole.ensure_winding(Winding::Cw);
                raw_rings.push(cw_hole);
            }
        } else if let Some(raw_hole) = build_raw_offset_ring(hole, delta, config.join) {
            // For deflation, expanding the CW hole is equivalent to inflating the hole!
            // Clean self-intersections of the expanded hole by inflating it as a CCW polygon
            // and re-orienting its outer contour CW so negative hole pockets never misfire!
            let mut hole_as_ccw = hole.clone();
            hole_as_ccw.ensure_winding(Winding::Ccw);
            let hole_poly = Poly2D::from_outer(hole_as_ccw);
            let expanded_holes = offset_single_ring_inflate(&hole_poly, -delta, config);
            if expanded_holes.is_empty() {
                raw_rings.push(raw_hole);
            } else {
                for eh in expanded_holes.polygons {
                    let mut cw_hole = eh.outer;
                    cw_hole.ensure_winding(Winding::Cw);
                    raw_rings.push(cw_hole);
                }
            }
        }
    }

    // Run sweepline positive-winding self-intersection cleanup combined with exact reference
    // (`PositiveUnionClip` for inflate, `PositiveIntersectClip` for deflate).
    let orig_mp = MultiPolygon2D::from_poly(normalized.clone());

    // Note: for inflation with holes, we must NOT union `orig_mp` inside surviving holes
    // (which `orig_mp` already excludes anyway, since `orig_mp` has CW holes!).
    // Wait: if a hole shrank, `orig_mp` is `0` inside the original hole and `1` outside,
    // while `raw_rings` is `+1` in the shrunk-hole margin and `0` in the surviving hole ->
    // `PositiveUnionClip` (`raw > 0 || orig != 0`) gives `+1` everywhere outside the surviving hole
    // and `0` strictly inside the surviving hole!
    // For deflation, `raw_rings` has `+1` strictly inside the shrunk solid and `0` inside the
    // expanded hole, and `PositiveIntersectClip` (`raw > 0 && orig != 0`) guarantees the result
    // is strictly a subset of `orig_mp` with ZERO inverted loops!
    let mut result = clean_offset_with_reference(&raw_rings, &orig_mp, is_inflate, sweep_opts);

    if !is_inflate {
        result = filter_valid_deflated_components(result, &normalized, delta.abs(), config.join);
    }

    if config.simplify_tolerance > 0.0 {
        result = result.simplified(config.simplify_tolerance);
    }

    result.normalize(config.snap_eps);
    result
}

/// Internal helper to inflate a hole-free CCW polygon without recursing on holes.
fn offset_single_ring_inflate(
    poly: &Poly2D,
    pos_delta: f64,
    config: OffsetConfig,
) -> MultiPolygon2D {
    let Some(raw_outer) = build_raw_offset_ring(&poly.outer, pos_delta, config.join) else {
        return MultiPolygon2D::new();
    };
    let orig_mp = MultiPolygon2D::from_poly(poly.clone());
    clean_offset_with_reference(&[raw_outer], &orig_mp, true, config.sweep_options())
}

/// Offset a single [`Ring2D`] (treated as a simple CCW polygon) by signed distance `delta`.
pub fn offset_ring(ring: &Ring2D, delta: f64, join: JoinStyle) -> MultiPolygon2D {
    let poly = Poly2D::from_outer(ring.clone());
    offset_polygon(&poly, delta, join)
}

/// Offset every polygon in a [`MultiPolygon2D`] by signed distance `delta`.
///
/// When inflating (`delta > 0`), nearby offset polygons that expand into each other are
/// automatically unioned into a clean non-overlapping [`MultiPolygon2D`].
pub fn offset_multipolygon(mp: &MultiPolygon2D, delta: f64, join: JoinStyle) -> MultiPolygon2D {
    offset_multipolygon_with_config(mp, delta, OffsetConfig::with_join(join))
}

/// Offset every polygon in a [`MultiPolygon2D`] using full [`OffsetConfig`] control.
pub fn offset_multipolygon_with_config(
    mp: &MultiPolygon2D,
    delta: f64,
    config: OffsetConfig,
) -> MultiPolygon2D {
    if mp.is_empty() || !delta.is_finite() {
        return MultiPolygon2D::new();
    }
    if mp.polygons.len() == 1 {
        return offset_polygon_with_config(&mp.polygons[0], delta, config);
    }

    let parts: Vec<MultiPolygon2D> = mp
        .polygons
        .iter()
        .map(|p| offset_polygon_with_config(p, delta, config))
        .filter(|m| !m.is_empty())
        .collect();

    if parts.is_empty() {
        return MultiPolygon2D::new();
    }

    if delta > 0.0 {
        let engine = BooleanEnginePro::new();
        engine.union_many(&parts)
    } else {
        let mut all_polys = Vec::new();
        for part in parts {
            all_polys.extend(part.polygons);
        }
        MultiPolygon2D::from_polys(all_polys)
    }
}

/// Buffer / stroke an open polyline `points` by half-width `radius > 0` into a clean closed
/// [`MultiPolygon2D`], supporting `Miter`/`Round`/`Bevel` joins and `Butt`/`Square`/`Round` caps.
pub fn offset_polyline(
    points: &[Point2],
    radius: f64,
    join: JoinStyle,
    cap: EndCapStyle,
) -> MultiPolygon2D {
    offset_polyline_with_config(
        points,
        radius,
        OffsetConfig {
            join,
            end_cap: cap,
            ..OffsetConfig::default()
        },
    )
}

/// Buffer an open polyline using full [`OffsetConfig`].
pub fn offset_polyline_with_config(
    points: &[Point2],
    radius: f64,
    config: OffsetConfig,
) -> MultiPolygon2D {
    if points.is_empty() || radius <= 1e-12 || !radius.is_finite() {
        return MultiPolygon2D::new();
    }

    // Deduplicate consecutive identical points.
    let mut clean: Vec<Point2> = Vec::with_capacity(points.len());
    for &p in points {
        if !p.is_finite() {
            continue;
        }
        if let Some(&prev) = clean.last()
            && prev.distance_sq(p) <= 1e-20
        {
            continue;
        }
        clean.push(p);
    }

    if clean.is_empty() {
        return MultiPolygon2D::new();
    }

    // Single-point degenerate stroke: produce cap disk (Round) or square (Square).
    if clean.len() == 1 {
        let c = clean[0];
        return match config.end_cap {
            EndCapStyle::Butt => MultiPolygon2D::new(),
            EndCapStyle::Square => MultiPolygon2D::from_poly(Poly2D::from_rect(
                c.x - radius,
                c.y - radius,
                2.0 * radius,
                2.0 * radius,
            )),
            EndCapStyle::Round { arc_tolerance } => {
                let tol = arc_tolerance.clamp(1e-5, radius * 0.5);
                let step = (2.0 * (1.0 - tol / radius).clamp(-1.0, 1.0).acos()).max(1e-3);
                let segs = (std::f64::consts::TAU / step).ceil().clamp(12.0, 256.0) as usize;
                MultiPolygon2D::from_poly(Poly2D::from_circle(c, radius, segs))
            }
        };
    }

    let mut fwd_edges: Vec<OffsetEdge> = Vec::with_capacity(clean.len() - 1);
    for pair in clean.windows(2) {
        if let Some(e) = OffsetEdge::from_points(pair[0], pair[1]) {
            fwd_edges.push(e);
        }
    }
    if fwd_edges.is_empty() {
        return MultiPolygon2D::new();
    }

    // Reverse path edges (going backward along the polyline) so the left side of the forward
    // stroke is the right-hand outward normal of the reversed stroke!
    let mut rev_edges: Vec<OffsetEdge> = Vec::with_capacity(fwd_edges.len());
    for e in fwd_edges.iter().rev() {
        rev_edges.push(OffsetEdge {
            a: e.b,
            b: e.a,
            tangent: -e.tangent,
            outward_normal: -e.outward_normal,
            length: e.length,
        });
    }

    let mut contour: Vec<Point2> = Vec::with_capacity(fwd_edges.len() * 6 + 16);

    // Forward side (right-hand offset by +radius):
    let first_e = &fwd_edges[0];
    contour.push(first_e.a + first_e.outward_normal * radius);
    for i in 1..fwd_edges.len() {
        emit_corner_join(
            fwd_edges[i].a,
            &fwd_edges[i - 1],
            &fwd_edges[i],
            radius,
            config.join,
            &mut contour,
        );
    }

    // End cap at polyline tail (`last_e.b`):
    let last_e = &fwd_edges[fwd_edges.len() - 1];
    emit_end_cap(
        last_e.b,
        last_e.tangent,
        last_e.outward_normal,
        radius,
        config.end_cap,
        &mut contour,
    );

    // Return side (right-hand offset of reversed edges by +radius):
    for i in 1..rev_edges.len() {
        emit_corner_join(
            rev_edges[i].a,
            &rev_edges[i - 1],
            &rev_edges[i],
            radius,
            config.join,
            &mut contour,
        );
    }

    // Start cap at polyline head (`rev_last.b == first_e.a`):
    let rev_last = &rev_edges[rev_edges.len() - 1];
    emit_end_cap(
        rev_last.b,
        rev_last.tangent,
        rev_last.outward_normal,
        radius,
        config.end_cap,
        &mut contour,
    );

    let raw_ring = Ring2D::from_points(contour);
    if raw_ring.len() < 3 {
        return MultiPolygon2D::new();
    }

    let mut result = clean_self_intersections_positive(&[raw_ring], config.sweep_options());
    if config.simplify_tolerance > 0.0 {
        result = result.simplified(config.simplify_tolerance);
    }
    result.normalize(config.snap_eps);
    result
}

/// Emit end-cap vertices turning CCW (`+PI` radians) around `tip` from `+normal * r` to `-normal * r`.
fn emit_end_cap(
    tip: Point2,
    tangent: Point2,
    outward_normal: Point2,
    radius: f64,
    cap: EndCapStyle,
    out: &mut Vec<Point2>,
) {
    let p_start = tip + outward_normal * radius;
    let p_end = tip - outward_normal * radius;
    match cap {
        EndCapStyle::Butt => {
            out.push(p_start);
            out.push(p_end);
        }
        EndCapStyle::Square => {
            let ext = tangent * radius;
            out.push(p_start + ext);
            out.push(p_end + ext);
        }
        EndCapStyle::Round { arc_tolerance } => {
            out.push(p_start);
            emit_arc_points(tip, outward_normal * radius, radius, PI, arc_tolerance, out);
            out.push(p_end);
        }
    }
}

/// Offset a [`VectorPath`] by signed distance `delta` and return the cleaned polygonal [`VectorPath`].
pub fn offset_vector_path(
    path: &VectorPath,
    delta: f64,
    join: JoinStyle,
    flatten_tol: f64,
) -> VectorPath {
    let mp = MultiPolygon2D::from_vector_path(path, flatten_tol);
    offset_multipolygon(&mp, delta, join).to_vector_path()
}

/// Compute the morphological opening `(P ⊖ r) ⊕ r` (smooths protruding spikes smaller than `r`).
pub fn morphological_open(mp: &MultiPolygon2D, radius: f64, join: JoinStyle) -> MultiPolygon2D {
    let r = radius.abs();
    let eroded = offset_multipolygon(mp, -r, join);
    if eroded.is_empty() {
        return eroded;
    }
    offset_multipolygon(&eroded, r, join)
}

/// Compute the morphological closing `(P ⊕ r) ⊖ r` (fills concavities and gaps smaller than `r`).
pub fn morphological_close(mp: &MultiPolygon2D, radius: f64, join: JoinStyle) -> MultiPolygon2D {
    let r = radius.abs();
    let dilated = offset_multipolygon(mp, r, join);
    if dilated.is_empty() {
        return dilated;
    }
    offset_multipolygon(&dilated, -r, join)
}

/// Compute an exact hollow outline shell `inflate(P, outer_delta) \ deflate(P, -inner_delta)`.
pub fn polygon_shell(
    mp: &MultiPolygon2D,
    outer_delta: f64,
    inner_delta: f64,
    join: JoinStyle,
) -> MultiPolygon2D {
    let outer = if outer_delta.abs() <= DEFAULT_SNAP_EPS {
        mp.clone()
    } else {
        offset_multipolygon(mp, outer_delta, join)
    };
    let inner = if inner_delta.abs() <= DEFAULT_SNAP_EPS {
        mp.clone()
    } else {
        offset_multipolygon(mp, -inner_delta, join)
    };
    let engine = BooleanEnginePro::new();
    engine.boolean_op(&outer, &inner, BooleanOp::Difference)
}

//! Path Topology Cleaner, Winding Normalizer & Self-Intersection Untangler.
//!
//! Provides:
//! - **Zero-length & degenerate segment pruning** (`remove_zero_length_segments`) removing
//!   collapsed lines, zero-area curves, duplicate `MoveTo`s, and redundant closing lines
//! - **Tangent-continuous colinear & co-circular segment merging**
//!   (`merge_tangent_continuous_segments`): flattens nearly-straight curves to lines, merges
//!   colinear line chains (including closed-seam wrap-around), and merges G1-continuous
//!   co-circular or smooth cubic Bezier splits into single error-bounded cubics
//! - **Exact PSLG self-intersection detection** (`count_path_self_intersections`,
//!   `find_path_self_intersections`) built on Shewchuk `orient2d` & `segment_intersection`
//! - **Self-intersection untangling & `NonZero` ↔ `EvenOdd` conversion**
//!   (`untangle_self_intersections`, `convert_nonzero_to_evenodd`, `convert_evenodd_to_nonzero`)
//!   splitting self-overlapping paths and strokes into simple, non-overlapping regions with
//!   canonical outer/hole nesting for clean PDF/SVG/GPU rendering
//! - **Curve-preserving contour winding normalization** (`normalize_vector_path_winding`)
//!   assigning exact outer/hole orientations by geometric nesting depth without flattening curves.

use std::f64::consts::PI;

use crate::paint::{FillRule, VectorPath};
use crate::renderer::vector_engine::boolean_pro::{
    BBox2D, BooleanOp, FillRule as BoolFillRule, MultiPolygon2D, Poly2D, Ring2D,
    SegmentIntersection, SweepBooleanOptions, Winding, segment_intersection,
    sweepline_bool::boolean_rings_sweepline,
};
use crate::renderer::vector_engine::curves::{CubicBezier, Point2};

use super::calligraphic_brush::fit_smooth_outline_beziers;
use super::{PathSegment, PathSubpath, extract_subpaths, sanitize_tol, subpaths_to_vector_path};

/// Default minimum length below which a path segment is pruned as zero-length.
pub const DEFAULT_MIN_SEGMENT_LEN: f64 = 1e-7;

/// Default perpendicular distance tolerance for colinear segment merging (px).
pub const DEFAULT_COLLINEAR_TOL: f64 = 1e-4;

/// Default tangent angular tolerance for G1 continuity merging (radians, ~0.5°).
pub const DEFAULT_ANGLE_TOL_RAD: f64 = 0.008_726_646_259_971_648;

/// Default Hausdorff tolerance for co-circular / smooth cubic Bezier merging (px).
pub const DEFAULT_COCIRCULAR_TOL: f64 = 0.05;

/// Target contour winding orientation convention for PDF/SVG/GPU consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WindingConvention {
    /// Standard Cartesian / PostScript / PDF math convention:
    /// outer boundaries are CCW (`signed_area > 0`), holes are CW (`signed_area < 0`).
    #[default]
    CartesianCcwOuterCwHole,
    /// Y-down screen-space convention:
    /// outer boundaries are CW (`signed_area < 0`), holes are CCW (`signed_area > 0`).
    ScreenCwOuterCcwHole,
}

impl WindingConvention {
    /// Expected [`Winding`] for a contour at nesting depth `depth` (`0` = outer, `1` = hole,
    /// `2` = island inside hole, ...).
    #[inline]
    pub const fn expected_winding(self, depth: usize) -> Winding {
        let is_outer = (depth & 1) == 0;
        match self {
            Self::CartesianCcwOuterCwHole => {
                if is_outer {
                    Winding::Ccw
                } else {
                    Winding::Cw
                }
            }
            Self::ScreenCwOuterCcwHole => {
                if is_outer {
                    Winding::Cw
                } else {
                    Winding::Ccw
                }
            }
        }
    }
}

/// Configuration for path topology cleaning, simplification, untangling, and winding normalization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TopologySimplifyConfig {
    /// Minimum segment chord/arc length below which degenerate segments are dropped.
    pub min_segment_length: f64,
    /// Maximum perpendicular deviation for merging colinear line segments (px).
    pub collinear_tolerance: f64,
    /// Maximum tangent angle discrepancy (radians) for G1-continuous merging.
    pub angle_tolerance_rad: f64,
    /// Maximum geometric deviation for merging co-circular / smooth cubic Bezier pairs (px).
    pub cocircular_tolerance: f64,
    /// Adaptive flattening tolerance when untangling curved self-intersections (px).
    pub flatten_tolerance: f64,
    /// Vertex snapping epsilon for planar sweepline subdivision.
    pub snap_eps: f64,
    /// Minimum contour area below which degenerate slivers are discarded.
    pub area_eps: f64,
    /// Whether to merge tangent-continuous colinear and co-circular segments.
    pub merge_tangent_segments: bool,
    /// Whether to run planar sweepline self-intersection untangling.
    pub untangle_self_intersections: bool,
    /// Whether to refit smooth cubic Beziers onto untangled polygonal contours.
    pub refit_curves: bool,
    /// Target outer/hole winding orientation convention.
    pub winding_convention: WindingConvention,
}

impl Default for TopologySimplifyConfig {
    fn default() -> Self {
        Self {
            min_segment_length: DEFAULT_MIN_SEGMENT_LEN,
            collinear_tolerance: DEFAULT_COLLINEAR_TOL,
            angle_tolerance_rad: DEFAULT_ANGLE_TOL_RAD,
            cocircular_tolerance: DEFAULT_COCIRCULAR_TOL,
            flatten_tolerance: 0.05,
            snap_eps: 1e-8,
            area_eps: 1e-8,
            merge_tangent_segments: true,
            untangle_self_intersections: true,
            refit_curves: false,
            winding_convention: WindingConvention::CartesianCcwOuterCwHole,
        }
    }
}

impl TopologySimplifyConfig {
    /// Create a topology config with a specific curve flattening & simplification tolerance.
    pub fn with_tolerance(tol: f64) -> Self {
        let t = sanitize_tol(tol);
        Self {
            flatten_tolerance: t,
            cocircular_tolerance: t,
            ..Self::default()
        }
    }
}

/// Diagnostic counters produced by topology simplification and untangling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TopologyStats {
    /// Zero-length / degenerate segments removed.
    pub zero_length_removed: usize,
    /// Consecutive colinear line segment merges performed.
    pub colinear_merges: usize,
    /// Consecutive G1 co-circular / smooth cubic merges performed.
    pub cocircular_merges: usize,
    /// Proper self-intersection crossings detected before untangling.
    pub self_intersections_found: usize,
    /// Input subpath count.
    pub contours_input: usize,
    /// Output contour count (outers + holes).
    pub contours_output: usize,
    /// Contours whose orientation was reversed during winding normalization.
    pub contours_reversed: usize,
}

/// Output of path topology cleaning, untangling, or fill-rule conversion.
#[derive(Debug, Clone, Default)]
pub struct TopologyCleanResult {
    /// Cleaned and normalized output [`VectorPath`].
    pub path: VectorPath,
    /// Canonical simple non-overlapping [`MultiPolygon2D`] (populated when untangling runs).
    pub polygons: MultiPolygon2D,
    /// Output fill rule (when untangled, `NonZero` and `EvenOdd` produce identical regions!).
    pub output_fill_rule: FillRule,
    /// Detailed cleaning & simplification statistics.
    pub stats: TopologyStats,
}

// ============================================================================
// Part 1: Zero-Length & Degenerate Segment Pruning
// ============================================================================

/// Test whether a [`PathSegment`] has negligible length (`<= min_len`).
#[inline]
fn is_zero_length_segment(seg: PathSegment, min_len: f64) -> bool {
    let min_sq = min_len * min_len;
    match seg {
        PathSegment::Line(a, b) => a.distance_sq(b) <= min_sq,
        PathSegment::Quad(q) => {
            q.p0.distance_sq(q.p2) <= min_sq && q.p0.distance_sq(q.p1) <= min_sq
        }
        PathSegment::Cubic(c) => {
            c.p0.distance_sq(c.p3) <= min_sq
                && c.p0.distance_sq(c.p1) <= min_sq
                && c.p0.distance_sq(c.p2) <= min_sq
        }
    }
}

/// Prune zero-length segments from a single [`PathSubpath`], healing tiny endpoint gaps so
/// continuity is preserved. Returns `(cleaned_subpath, removed_count)`.
fn prune_subpath_zero_length(subpath: &PathSubpath, min_len: f64) -> (Option<PathSubpath>, usize) {
    let mut removed = 0usize;
    let mut kept: Vec<PathSegment> = Vec::with_capacity(subpath.segments.len());

    for &seg in &subpath.segments {
        if is_zero_length_segment(seg, min_len) {
            removed += 1;
            continue;
        }
        // Snap start of `seg` to previous end if within `min_len`.
        let snapped = if let Some(prev) = kept.last() {
            let pe = prev.end();
            if seg.start().distance(pe) <= min_len {
                seg.with_start(pe)
            } else {
                seg
            }
        } else {
            seg
        };
        kept.push(snapped);
    }

    if kept.is_empty() {
        return (None, removed);
    }

    let origin = kept[0].start();
    // If closed, ensure final endpoint snaps cleanly to origin if within `min_len`.
    if subpath.closed {
        let mut drop_last = false;
        if let Some(last) = kept.last_mut()
            && last.end().distance(origin) <= min_len
        {
            *last = last.with_end(origin);
            if is_zero_length_segment(*last, min_len) {
                drop_last = true;
            }
        }
        if drop_last {
            kept.pop();
            removed += 1;
        }
    }

    if kept.is_empty() {
        return (None, removed);
    }

    (
        Some(PathSubpath {
            origin,
            segments: kept,
            closed: subpath.closed,
        }),
        removed,
    )
}

/// Remove all zero-length and degenerate segments from `path`, returning `(cleaned_path, removed_count)`.
pub fn remove_zero_length_segments(path: &VectorPath, min_len: f64) -> (VectorPath, usize) {
    let eps = min_len.abs().max(1e-12);
    let subpaths = extract_subpaths(path);
    let mut out_subs = Vec::with_capacity(subpaths.len());
    let mut total_removed = 0usize;

    for sp in &subpaths {
        let (cleaned, rem) = prune_subpath_zero_length(sp, eps);
        total_removed += rem;
        if let Some(c) = cleaned {
            out_subs.push(c);
        }
    }

    (subpaths_to_vector_path(&out_subs), total_removed)
}

// ============================================================================
// Part 2: Tangent-Continuous Colinear & Co-Circular Segment Merging
// ============================================================================

/// Downgrade a nearly-straight `Quad` or `Cubic` segment to an exact `Line` if all interior
/// control points lie within `tol` of the chord and project monotonically inside `[0, chord_len]`.
fn simplify_straight_curve(seg: PathSegment, tol: f64) -> PathSegment {
    match seg {
        PathSegment::Line(_, _) => seg,
        PathSegment::Quad(q) => {
            let chord = q.p2 - q.p0;
            let clen = chord.length();
            if clen <= 1e-12 {
                return PathSegment::Line(q.p0, q.p2);
            }
            let dist = (q.p1 - q.p0).cross(chord).abs() / clen;
            let proj = (q.p1 - q.p0).dot(chord / clen);
            if dist <= tol && proj >= -tol && proj <= clen + tol {
                PathSegment::Line(q.p0, q.p2)
            } else {
                seg
            }
        }
        PathSegment::Cubic(c) => {
            let chord = c.p3 - c.p0;
            let clen = chord.length();
            if clen <= 1e-12 {
                return PathSegment::Line(c.p0, c.p3);
            }
            let dir = chord / clen;
            let d1 = (c.p1 - c.p0).cross(dir).abs();
            let d2 = (c.p2 - c.p0).cross(dir).abs();
            let p1 = (c.p1 - c.p0).dot(dir);
            let p2 = (c.p2 - c.p0).dot(dir);
            if d1 <= tol
                && d2 <= tol
                && p1 >= -tol
                && p1 <= clen + tol
                && p2 >= -tol
                && p2 <= clen + tol
            {
                PathSegment::Line(c.p0, c.p3)
            } else {
                seg
            }
        }
    }
}

/// Attempt to merge two consecutive `Line` segments `AB` and `BC` into `AC` if they are colinear
/// within `(collinear_tol, cos_angle_tol)`.
fn try_merge_colinear_lines(
    a: Point2,
    b: Point2,
    c: Point2,
    collinear_tol: f64,
    cos_angle_tol: f64,
) -> Option<PathSegment> {
    let d1 = (b - a).normalize()?;
    let d2 = (c - b).normalize()?;
    if d1.dot(d2) < cos_angle_tol {
        return None;
    }
    let ac = c - a;
    let ac_len = ac.length();
    if ac_len <= 1e-12 {
        return None;
    }
    // Perpendicular distance of intermediate vertex `b` to merged chord `AC`.
    let perp_err = (b - a).cross(ac).abs() / ac_len;
    if perp_err <= collinear_tol {
        Some(PathSegment::Line(a, c))
    } else {
        None
    }
}

/// Attempt to compute the unique circumcircle `(center, radius)` passing through 3 non-colinear
/// points `(p0, p1, p2)`.
fn fit_circumcircle(p0: Point2, p1: Point2, p2: Point2) -> Option<(Point2, f64)> {
    let ax = p0.x;
    let ay = p0.y;
    let bx = p1.x;
    let by = p1.y;
    let cx = p2.x;
    let cy = p2.y;

    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() <= 1e-10 {
        return None;
    }
    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;

    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;
    let center = Point2::new(ux, uy);
    let r = center.distance(p0);
    if !center.is_finite() || !r.is_finite() || r <= 1e-6 || r > 1e7 {
        return None;
    }
    Some((center, r))
}

/// Attempt to merge two consecutive G1-continuous curves `(seg1, seg2)` into a single cubic Bezier
/// if they are co-circular (same osculating circle, combined sweep <= 95°) OR if a single
/// G1-Hermite cubic reproduces both curves within `cocircular_tol`!
fn try_merge_smooth_curves(
    seg1: PathSegment,
    seg2: PathSegment,
    cos_angle_tol: f64,
    cocircular_tol: f64,
) -> Option<CubicBezier> {
    let c1 = match seg1 {
        PathSegment::Cubic(c) => c,
        PathSegment::Quad(q) => q.elevate_to_cubic(),
        PathSegment::Line(_, _) => return None,
    };
    let c2 = match seg2 {
        PathSegment::Cubic(c) => c,
        PathSegment::Quad(q) => q.elevate_to_cubic(),
        PathSegment::Line(_, _) => return None,
    };

    // Endpoints must connect seamlessly.
    if c1.p3.distance(c2.p0) > cocircular_tol.max(1e-5) {
        return None;
    }

    // Check G1 tangent continuity at the join.
    let t1_end = c1.tangent(1.0)?;
    let t2_start = c2.tangent(0.0)?;
    if t1_end.dot(t2_start) < cos_angle_tol {
        return None;
    }

    let t_start = c1.tangent(0.0)?;
    let t_end = c2.tangent(1.0)?;

    // Do not merge across a turning angle > 95 degrees (a single cubic arc degrades above ~95 deg).
    let cos_total = t_start.dot(t_end).clamp(-1.0, 1.0);
    if cos_total < -0.09 {
        return None;
    }

    // Do not merge across an inflection sign flip!
    let k1 = c1.curvature(0.5);
    let k2 = c2.curvature(0.5);
    if k1 * k2 < -1e-10 {
        return None;
    }

    let l1 = c1.arc_length();
    let l2 = c2.arc_length();
    let total_l = l1 + l2;
    if total_l <= 1e-8 {
        return None;
    }

    // Collect verification samples from both original segments.
    let mut samples: Vec<(f64, Point2)> = Vec::with_capacity(11);
    for i in 1..=4 {
        let u = (i as f64) / 5.0;
        let s_frac = (u * l1) / total_l;
        samples.push((s_frac, c1.eval(u)));
    }
    samples.push((l1 / total_l, c1.p3));
    for i in 1..=4 {
        let u = (i as f64) / 5.0;
        let s_frac = (l1 + u * l2) / total_l;
        samples.push((s_frac, c2.eval(u)));
    }

    let mut best_candidate: Option<(CubicBezier, f64)> = None;

    // Candidate A: Exact co-circular arc cubic if all samples share a common circle.
    if let Some((center, radius)) = fit_circumcircle(c1.p0, c1.p3, c2.p3) {
        let mut max_rad_err = 0.0_f64;
        for &(_, pt) in &samples {
            let err = (pt.distance(center) - radius).abs();
            if err > max_rad_err {
                max_rad_err = err;
            }
        }
        if max_rad_err <= cocircular_tol * 0.8 {
            let v0 = c1.p0 - center;
            let v1 = c2.p3 - center;
            let ang0 = v0.y.atan2(v0.x);
            let ang1 = v1.y.atan2(v1.x);
            let mut sweep = ang1 - ang0;
            while sweep > PI {
                sweep -= 2.0 * PI;
            }
            while sweep < -PI {
                sweep += 2.0 * PI;
            }
            // Verify sweep sign matches curve orientation at midpoint.
            let vm = c1.p3 - center;
            let cross_mid = v0.cross(vm);
            if cross_mid * sweep >= 0.0 && sweep.abs() <= 1.66 {
                let alpha = (4.0 / 3.0) * (sweep * 0.25).tan().abs() * radius;
                let cand =
                    CubicBezier::new(c1.p0, c1.p0 + t_start * alpha, c2.p3 - t_end * alpha, c2.p3);
                let err = max_merge_sample_error(&cand, &samples);
                if err <= cocircular_tol {
                    best_candidate = Some((cand, err));
                }
            }
        }
    }

    // Candidate B: G1-Hermite least-squares cubic matching endpoints, end-tangents, and samples.
    let chord = c1.p0.distance(c2.p3);
    if chord > 1e-8 {
        let mut h00 = 0.0;
        let mut h01 = 0.0;
        let mut h11 = 0.0;
        let mut g0 = 0.0;
        let mut g1 = 0.0;

        for &(t, target) in &samples {
            let mt = 1.0 - t;
            let b0 = mt * mt * mt;
            let b1 = 3.0 * mt * mt * t;
            let b2 = 3.0 * mt * t * t;
            let b3 = t * t * t;
            let base = c1.p0 * (b0 + b1) + c2.p3 * (b2 + b3);
            let rhs = target - base;
            let ja = t_start * b1;
            let jb = t_end * (-b2);
            h00 += ja.dot(ja);
            h01 += ja.dot(jb);
            h11 += jb.dot(jb);
            g0 += ja.dot(rhs);
            g1 += jb.dot(rhs);
        }

        let det = h00 * h11 - h01 * h01;
        if det.abs() > 1e-12 {
            let a = (h11 * g0 - h01 * g1) / det;
            let b = (h00 * g1 - h01 * g0) / det;
            if a.is_finite()
                && b.is_finite()
                && a > 1e-5 * chord
                && b > 1e-5 * chord
                && a < 2.0 * chord
                && b < 2.0 * chord
            {
                let cand = CubicBezier::new(c1.p0, c1.p0 + t_start * a, c2.p3 - t_end * b, c2.p3);
                let err = max_merge_sample_error(&cand, &samples);
                if err <= cocircular_tol && best_candidate.is_none_or(|(_, be)| err < be) {
                    best_candidate = Some((cand, err));
                }
            }
        }
    }

    best_candidate.map(|(c, _)| c)
}

/// Measure maximum point-to-curve distance from `samples` to candidate merged cubic `cand`.
fn max_merge_sample_error(cand: &CubicBezier, samples: &[(f64, Point2)]) -> f64 {
    let mut max_err = 0.0_f64;
    for &(t_hint, pt) in samples {
        // Refine closest parameter with 3 local Newton steps starting from `t_hint`.
        let mut t = t_hint.clamp(0.0, 1.0);
        for _ in 0..3 {
            let diff = cand.eval(t) - pt;
            let d1 = cand.derivative(t);
            let d2 = cand.second_derivative(t);
            let num = diff.dot(d1);
            let den = d1.dot(d1) + diff.dot(d2);
            if den.abs() > 1e-14 {
                t = (t - num / den).clamp(0.0, 1.0);
            }
        }
        let err = cand.eval(t).distance(pt);
        if err > max_err {
            max_err = err;
        }
    }
    max_err
}

/// Merge tangent-continuous colinear and co-circular/smooth cubic segments across all subpaths
/// of `path`. Returns `(simplified_path, colinear_merges, cocircular_merges)`.
pub fn merge_tangent_continuous_segments(
    path: &VectorPath,
    collinear_tol: f64,
    angle_tol_rad: f64,
    cocircular_tol: f64,
) -> (VectorPath, usize, usize) {
    let c_tol = collinear_tol.abs().max(1e-12);
    let cc_tol = cocircular_tol.abs().max(1e-12);
    let cos_ang = angle_tol_rad.abs().clamp(1e-6, 0.5).cos();

    let subpaths = extract_subpaths(path);
    let mut out_subs = Vec::with_capacity(subpaths.len());
    let mut total_colinear = 0usize;
    let mut total_cocircular = 0usize;

    for sp in &subpaths {
        if sp.segments.is_empty() {
            continue;
        }
        // Step 1: Downgrade nearly-straight curves to lines.
        let mut segs: Vec<PathSegment> = sp
            .segments
            .iter()
            .map(|&s| simplify_straight_curve(s, c_tol))
            .collect();

        // Step 2: Iterative linear & smooth-curve merging until convergence.
        let mut changed = true;
        let mut guard = 0usize;
        while changed && segs.len() >= 2 && guard < 16 {
            changed = false;
            guard += 1;
            let mut next: Vec<PathSegment> = Vec::with_capacity(segs.len());
            for seg in segs {
                if let Some(prev_slot) = next.last_mut() {
                    let prev = *prev_slot;
                    if let (PathSegment::Line(a, b), PathSegment::Line(b2, c)) = (prev, seg)
                        && b.distance(b2) <= c_tol.max(1e-6)
                        && let Some(merged) = try_merge_colinear_lines(a, b, c, c_tol, cos_ang)
                    {
                        *prev_slot = merged;
                        total_colinear += 1;
                        changed = true;
                        continue;
                    }
                    if let Some(merged_cubic) = try_merge_smooth_curves(prev, seg, cos_ang, cc_tol)
                    {
                        *prev_slot = PathSegment::Cubic(merged_cubic);
                        total_cocircular += 1;
                        changed = true;
                        continue;
                    }
                }
                next.push(seg);
            }

            // Closed-seam merge: check if last and first segment merge seamlessly!
            if sp.closed && next.len() >= 2 {
                let first = next[0];
                let last = next[next.len() - 1];
                if let (PathSegment::Line(a, b), PathSegment::Line(b2, c)) = (last, first)
                    && b.distance(b2) <= c_tol.max(1e-6)
                    && let Some(merged) = try_merge_colinear_lines(a, b, c, c_tol, cos_ang)
                {
                    next.pop();
                    next[0] = merged;
                    total_colinear += 1;
                    changed = true;
                } else if let Some(merged_cubic) =
                    try_merge_smooth_curves(last, first, cos_ang, cc_tol)
                {
                    next.pop();
                    next[0] = PathSegment::Cubic(merged_cubic);
                    total_cocircular += 1;
                    changed = true;
                }
            }

            segs = next;
        }

        if let Some(&first) = segs.first() {
            out_subs.push(PathSubpath {
                origin: first.start(),
                segments: segs,
                closed: sp.closed,
            });
        }
    }

    (
        subpaths_to_vector_path(&out_subs),
        total_colinear,
        total_cocircular,
    )
}

// ============================================================================
// Part 3: Flattening to Raw Rings & Exact Self-Intersection Detection
// ============================================================================

/// Flatten all subpaths of `path` into raw oriented [`Ring2D`] contours (preserving exact
/// vertices of polygonal edges and adaptively flattening `Quad`/`Cubic` segments to `tol`).
fn flatten_path_to_raw_rings(path: &VectorPath, flatten_tol: f64) -> Vec<Ring2D> {
    let tol = sanitize_tol(flatten_tol);
    let subpaths = extract_subpaths(path);
    let mut rings = Vec::with_capacity(subpaths.len());

    for sp in &subpaths {
        let pts = sp.flatten(tol);
        if pts.len() < 3 {
            continue;
        }
        let ring = Ring2D::from_points(pts);
        if ring.len() >= 3 {
            rings.push(ring);
        }
    }
    rings
}

/// Find all proper self-intersection points across all edges of `path` (flattened to `flatten_tol`)
/// using exact Shewchuk `orient2d` & `segment_intersection` predicates.
pub fn find_path_self_intersections(path: &VectorPath, flatten_tol: f64) -> Vec<Point2> {
    let rings = flatten_path_to_raw_rings(path, flatten_tol);
    let mut edges: Vec<(usize, usize, Point2, Point2, BBox2D)> = Vec::new();

    for (ri, r) in rings.iter().enumerate() {
        let n = r.vertices.len();
        for ei in 0..n {
            let a = r.vertices[ei];
            let b = r.vertices[(ei + 1) % n];
            if a.distance_sq(b) <= 1e-20 {
                continue;
            }
            edges.push((ri, ei, a, b, BBox2D::from_segment(a, b)));
        }
    }

    let m = edges.len();
    let mut hits: Vec<Point2> = Vec::new();
    let endpoint_eps_sq = 1e-12;

    for (i, &(r_i, e_i, a0, a1, bb_i)) in edges.iter().enumerate().take(m) {
        let n_i = rings[r_i].vertices.len();

        for &(r_j, e_j, b0, b1, bb_j) in &edges[i + 1..m] {
            if !bb_i.overlaps_with_tol(&bb_j, 1e-9) {
                continue;
            }

            // Skip adjacent edges within the same ring (they share an endpoint by definition).
            if r_i == r_j && ((e_i + 1) % n_i == e_j || (e_j + 1) % n_i == e_i) {
                continue;
            }

            match segment_intersection(a0, a1, b0, b1) {
                SegmentIntersection::None => {}
                SegmentIntersection::Point(pt) => {
                    // Exclude pure shared vertex touches between distinct rings when vertices match.
                    let touches_a = pt.distance_sq(a0) <= endpoint_eps_sq
                        || pt.distance_sq(a1) <= endpoint_eps_sq;
                    let touches_b = pt.distance_sq(b0) <= endpoint_eps_sq
                        || pt.distance_sq(b1) <= endpoint_eps_sq;
                    if touches_a && touches_b {
                        continue;
                    }
                    if !hits.iter().any(|h| h.distance_sq(pt) <= 1e-10) {
                        hits.push(pt);
                    }
                }
                SegmentIntersection::Overlap(p0, p1) => {
                    let mid = p0.lerp(p1, 0.5);
                    if !hits.iter().any(|h| h.distance_sq(mid) <= 1e-10) {
                        hits.push(mid);
                    }
                }
            }
        }
    }

    hits
}

/// Count the number of proper self-intersections in `path` (flattened to `flatten_tol`).
pub fn count_path_self_intersections(path: &VectorPath, flatten_tol: f64) -> usize {
    find_path_self_intersections(path, flatten_tol).len()
}

// ============================================================================
// Part 4: Self-Intersection Untangler & NonZero <-> EvenOdd Conversion
// ============================================================================

/// Apply a [`WindingConvention`] to a canonical CCW-outer/CW-hole [`MultiPolygon2D`] and convert
/// it to a [`VectorPath`] (optionally refitting smooth cubic Beziers). Returns `(path, reversed_count)`.
fn multipolygon_to_path_with_convention(
    mp: &MultiPolygon2D,
    convention: WindingConvention,
    refit_curves: bool,
    tol: f64,
) -> (VectorPath, usize) {
    let mut path = VectorPath::new();
    let mut reversed = 0usize;
    let flip = convention == WindingConvention::ScreenCwOuterCcwHole;

    let emit_ring = |ring: &Ring2D, should_flip: bool, out: &mut VectorPath| {
        let mut pts = ring.vertices.clone();
        if should_flip {
            pts.reverse();
        }
        if pts.len() < 3 {
            return;
        }
        if refit_curves {
            let cubics = fit_smooth_outline_beziers(&pts, true, tol);
            if !cubics.is_empty() {
                let s = cubics[0].p0;
                out.move_to(s.x, s.y);
                for c in &cubics {
                    let chord = c.p3 - c.p0;
                    let clen = chord.length();
                    let is_line = clen <= 1e-10
                        || ((c.p1 - c.p0).cross(chord).abs() / clen)
                            .max((c.p2 - c.p0).cross(chord).abs() / clen)
                            <= tol * 0.05;
                    if is_line {
                        out.line_to(c.p3.x, c.p3.y);
                    } else {
                        out.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
                    }
                }
                out.close();
                return;
            }
        }
        let first = pts[0];
        out.move_to(first.x, first.y);
        for &p in &pts[1..] {
            out.line_to(p.x, p.y);
        }
        out.close();
    };

    for poly in &mp.polygons {
        if flip {
            reversed += 1;
        }
        emit_ring(&poly.outer, flip, &mut path);
        for hole in &poly.holes {
            if flip {
                reversed += 1;
            }
            emit_ring(hole, flip, &mut path);
        }
    }

    (path, reversed)
}

/// Untangle all self-intersections in `path` under `input_rule` (`NonZero` or `EvenOdd`),
/// splitting overlapping regions into strictly simple, non-overlapping polygons with canonical
/// outer/hole orientation.
///
/// The resulting contours have winding `+1` on every filled region and `0` everywhere outside
/// (including inside holes), so rendering the output produces the **exact same filled area under
/// BOTH `FillRule::NonZero` AND `FillRule::EvenOdd`**!
pub fn untangle_self_intersections(
    path: &VectorPath,
    input_rule: FillRule,
    config: &TopologySimplifyConfig,
) -> TopologyCleanResult {
    let raw_rings = flatten_path_to_raw_rings(path, config.flatten_tolerance);
    let contours_input = raw_rings.len();
    let self_intersections_found =
        find_path_self_intersections(path, config.flatten_tolerance).len();

    if raw_rings.is_empty() {
        return TopologyCleanResult {
            path: VectorPath::new(),
            polygons: MultiPolygon2D::new(),
            output_fill_rule: input_rule,
            stats: TopologyStats {
                contours_input,
                ..TopologyStats::default()
            },
        };
    }

    let sweep_opts = SweepBooleanOptions {
        fill_rule: BoolFillRule::from(input_rule),
        snap_eps: config.snap_eps.clamp(1e-12, 1e-4),
        area_eps: config.area_eps.max(1e-12),
        clean_collinear: true,
    };

    let mut mp = boolean_rings_sweepline(&raw_rings, &[], BooleanOp::Union, sweep_opts);
    // Clean any residual micro-slivers and ensure canonical CCW-outer / CW-hole nesting.
    let mut clean_polys: Vec<Poly2D> = Vec::with_capacity(mp.polygons.len());
    for mut poly in mp.polygons.drain(..) {
        poly.outer.clean(config.collinear_tolerance.min(1e-6));
        poly.outer.ensure_winding(Winding::Ccw);
        if poly.outer.len() < 3 || poly.outer.area() <= config.area_eps {
            continue;
        }
        let mut holes = Vec::with_capacity(poly.holes.len());
        for mut h in poly.holes {
            h.clean(config.collinear_tolerance.min(1e-6));
            h.ensure_winding(Winding::Cw);
            if h.len() >= 3 && h.area() > config.area_eps {
                holes.push(h);
            }
        }
        clean_polys.push(Poly2D::new(poly.outer, holes));
    }
    let polygons = MultiPolygon2D::from_polys(clean_polys);

    let (out_path, contours_reversed) = multipolygon_to_path_with_convention(
        &polygons,
        config.winding_convention,
        config.refit_curves,
        config.flatten_tolerance,
    );

    let contours_output = polygons.ring_count();
    TopologyCleanResult {
        path: out_path,
        polygons,
        output_fill_rule: input_rule,
        stats: TopologyStats {
            zero_length_removed: 0,
            colinear_merges: 0,
            cocircular_merges: 0,
            self_intersections_found,
            contours_input,
            contours_output,
            contours_reversed,
        },
    }
}

/// Convert an arbitrary `FillRule::NonZero` path (such as a pentagram star or self-overlapping
/// thick stroke where interior overlaps have winding `±2`) into an exact simple non-overlapping
/// path that renders identically under `FillRule::EvenOdd` (and `FillRule::NonZero`).
pub fn convert_nonzero_to_evenodd(path: &VectorPath, flatten_tol: f64) -> TopologyCleanResult {
    let cfg = TopologySimplifyConfig::with_tolerance(flatten_tol);
    let mut res = untangle_self_intersections(path, FillRule::NonZero, &cfg);
    res.output_fill_rule = FillRule::EvenOdd;
    res
}

/// Convert an arbitrary `FillRule::EvenOdd` path (such as a pentagram with an unfilled central
/// pentagon hole) into an exact simple non-overlapping CCW-outer / CW-hole path that renders
/// identically under `FillRule::NonZero` (and `FillRule::EvenOdd`).
pub fn convert_evenodd_to_nonzero(path: &VectorPath, flatten_tol: f64) -> TopologyCleanResult {
    let cfg = TopologySimplifyConfig::with_tolerance(flatten_tol);
    let mut res = untangle_self_intersections(path, FillRule::EvenOdd, &cfg);
    res.output_fill_rule = FillRule::NonZero;
    res
}

// ============================================================================
// Part 5: Curve-Preserving Contour Winding Normalizer
// ============================================================================

/// Normalize contour winding orientations of `path` according to `convention` **while preserving
/// all exact `QuadTo` and `CubicTo` Bezier segments** (no destructive flattening!).
///
/// Computes exact geometric containment depth for every closed contour (depth 0 = outer, depth 1
/// = hole, depth 2 = island inside hole, ...) using flattened probe rings and Shewchuk
/// `winding_number`, then reverses only those subpaths whose current winding disagrees with
/// `convention.expected_winding(depth)`.
///
/// Returns `(normalized_path, contours_reversed)`.
pub fn normalize_vector_path_winding(
    path: &VectorPath,
    convention: WindingConvention,
    flatten_tol: f64,
) -> (VectorPath, usize) {
    let tol = sanitize_tol(flatten_tol);
    let mut subpaths = extract_subpaths(path);
    let n = subpaths.len();
    if n == 0 {
        return (VectorPath::new(), 0);
    }

    // Build flattened proxy rings for exact area, bbox, and containment depth computation.
    type ProxyRingEntry = (Ring2D, BBox2D, f64, Option<Point2>);
    let proxies: Vec<Option<ProxyRingEntry>> = subpaths
        .iter()
        .map(|sp| {
            let pts = sp.flatten(tol);
            if pts.len() < 3 {
                return None;
            }
            let ring = Ring2D::from_points(pts);
            let area = ring.area();
            if ring.len() < 3 || area <= 1e-10 {
                return None;
            }
            let bb = ring.bbox();
            let probe = ring.interior_probe_point();
            Some((ring, bb, area, probe))
        })
        .collect();

    // Compute exact containment depth for each non-degenerate contour by counting strictly
    // larger-area contours that enclose its interior probe point.
    let mut reversed_count = 0usize;
    for i in 0..n {
        let Some((ref ring_i, ref bb_i, area_i, Some(probe_i))) = proxies[i] else {
            continue;
        };

        let mut depth = 0usize;
        for (j, proxy_j) in proxies.iter().enumerate() {
            if i == j {
                continue;
            }
            let Some((ref ring_j, ref bb_j, area_j, _)) = *proxy_j else {
                continue;
            };
            if area_j <= area_i + 1e-9 {
                continue;
            }
            if !bb_j.contains_box(bb_i, 1e-5) {
                continue;
            }
            if ring_j.winding_number(probe_i) != 0 {
                depth += 1;
            }
        }

        let desired = convention.expected_winding(depth);
        let current = ring_i.winding();
        if current != Winding::Degenerate && current != desired {
            subpaths[i] = subpaths[i].reversed();
            reversed_count += 1;
        }
    }

    (subpaths_to_vector_path(&subpaths), reversed_count)
}

// ============================================================================
// Part 6: Unified Full Topology Cleaning Pipeline
// ============================================================================

/// Execute the full topology cleanup pipeline on `path`:
/// 1. Prune zero-length & degenerate segments
/// 2. Merge tangent-continuous colinear & co-circular segments (when enabled)
/// 3. Untangle self-intersections via exact planar sweepline (when enabled) OR perform
///    curve-preserving winding normalization
pub fn clean_and_simplify_path(
    path: &VectorPath,
    input_rule: FillRule,
    config: &TopologySimplifyConfig,
) -> TopologyCleanResult {
    let input_subs = extract_subpaths(path).len();

    // Stage 1: Zero-length removal.
    let (stage1, zero_removed) = remove_zero_length_segments(path, config.min_segment_length);

    // Stage 2: Tangent-continuous colinear / co-circular merge.
    let (stage2, colinear_merges, cocircular_merges) = if config.merge_tangent_segments {
        merge_tangent_continuous_segments(
            &stage1,
            config.collinear_tolerance,
            config.angle_tolerance_rad,
            config.cocircular_tolerance,
        )
    } else {
        (stage1, 0, 0)
    };

    // Stage 3: Untangle self-intersections OR curve-preserving winding normalization.
    if config.untangle_self_intersections {
        let mut res = untangle_self_intersections(&stage2, input_rule, config);
        res.stats.zero_length_removed = zero_removed;
        res.stats.colinear_merges = colinear_merges;
        res.stats.cocircular_merges = cocircular_merges;
        res.stats.contours_input = input_subs;
        res
    } else {
        let self_ix = count_path_self_intersections(&stage2, config.flatten_tolerance);
        let (norm_path, rev_count) = normalize_vector_path_winding(
            &stage2,
            config.winding_convention,
            config.flatten_tolerance,
        );
        let out_subs = extract_subpaths(&norm_path).len();
        let rings = flatten_path_to_raw_rings(&norm_path, config.flatten_tolerance);
        let polygons = MultiPolygon2D::from_rings(rings, false);
        TopologyCleanResult {
            path: norm_path,
            polygons,
            output_fill_rule: input_rule,
            stats: TopologyStats {
                zero_length_removed: zero_removed,
                colinear_merges,
                cocircular_merges,
                self_intersections_found: self_ix,
                contours_input: input_subs,
                contours_output: out_subs,
                contours_reversed: rev_count,
            },
        }
    }
}

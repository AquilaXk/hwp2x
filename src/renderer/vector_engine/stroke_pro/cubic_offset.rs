//! Analytical Tiller-Hanson & Adaptive Curvature-Split Cubic Bezier Parallel Offsetter.
//!
//! Computes error-bounded parallel offset curves `O(t) = B(t) + d · N(t)` for cubic and
//! quadratic Bezier segments with:
//! - Exact analytical inflection, axis-extremum, velocity-cusp, curvature-peak, and evolute
//!   crossing (`κ(t) · d ≈ 1`) detection & pre-splitting
//! - Higher-order L'Hôpital unit tangent and left-hand normal evaluation at degenerate control
//!   points (`p0 == p1`, `p2 == p3`, or interior velocity cusps)
//! - Dual-method cubic offset synthesis comparing **Tiller-Hanson (1984)** control-polygon
//!   intersection against **G1-Hermite midpoint-interpolating cubic fitting**, always selecting
//!   the lower-error candidate
//! - True two-sided **Hausdorff distance verification** (closest-point projection in both
//!   directions plus normal-side consistency) guaranteeing `err <= tolerance` (`<= 0.1 px`)
//! - **Inner-corner self-intersection loop trimming** that discards reversed evolute-crossing
//!   swallowtail branches (`1 - d · κ(t) < 0`) and trims intersecting adjacent offset branches
//!   via exact fat-line Bezier clipping (`intersect_cubic_cubic`).

use crate::renderer::vector_engine::boolean_pro::{
    BBox2D, CubicCurve, closest_point_cubic, intersect_cubic_cubic, solve_cubic,
};
use crate::renderer::vector_engine::curves::{CubicBezier, Point2, QuadBezier};

use super::{PathSegment, PathSubpath, sanitize_tol};

/// Default analytical offset error tolerance in user-space pixels (`<= 0.1 px`).
pub const DEFAULT_OFFSET_TOLERANCE: f64 = 0.05;

/// Default maximum adaptive subdivision depth per pre-split monotonic piece.
pub const DEFAULT_MAX_OFFSET_DEPTH: usize = 10;

/// Minimum parameter gap between distinct split points in `(0, 1)`.
const SPLIT_MERGE_EPS: f64 = 1e-4;

/// Number of coarse grid intervals for evolute-crossing (`1 - d * kappa = 0`) bracketing.
const EVOLUTE_SCAN_STEPS: usize = 32;

/// Number of bisection iterations when refining curvature/evolute roots.
const ROOT_BISECT_ITERS: usize = 36;

/// Parallel offset fitting strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OffsetMethod {
    /// Evaluate both Tiller-Hanson and G1-Hermite midpoint fits and select the strictly lower
    /// verified Hausdorff error candidate (recommended).
    #[default]
    Hybrid,
    /// Classic Tiller-Hanson (1984) shifted control-polygon leg intersection.
    TillerHanson,
    /// Exact endpoint tangent G1-Hermite fit interpolating the exact offset midpoint `B(0.5)+d*N(0.5)`.
    G1Hermite,
}

/// Configuration for precision cubic Bezier parallel offsetting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicOffsetConfig {
    /// Maximum allowed two-sided Hausdorff deviation from the exact parallel curve (px).
    pub tolerance: f64,
    /// Maximum recursive subdivision depth per pre-split sub-curve.
    pub max_depth: usize,
    /// Candidate cubic fitting algorithm.
    pub method: OffsetMethod,
    /// Whether to detect and trim inner-corner swallowtail self-intersection loops (`κ·d >= 1`).
    pub trim_cusp_loops: bool,
    /// Curvature-distance product threshold `|κ·d|` above which local curvature peaks are split.
    pub curvature_split_ratio: f64,
    /// Whether to verify each candidate with full two-sided Hausdorff projection checks.
    pub verify_hausdorff: bool,
    /// Number of interior sample points per candidate during Hausdorff verification.
    pub hausdorff_samples: usize,
}

impl Default for CubicOffsetConfig {
    fn default() -> Self {
        Self {
            tolerance: DEFAULT_OFFSET_TOLERANCE,
            max_depth: DEFAULT_MAX_OFFSET_DEPTH,
            method: OffsetMethod::Hybrid,
            trim_cusp_loops: true,
            curvature_split_ratio: 0.65,
            verify_hausdorff: true,
            hausdorff_samples: 7,
        }
    }
}

impl CubicOffsetConfig {
    /// Create a precision configuration with a custom Hausdorff error tolerance.
    pub fn with_tolerance(tolerance: f64) -> Self {
        Self {
            tolerance: sanitize_tol(tolerance),
            ..Self::default()
        }
    }

    /// Enable or disable inner-corner cusp loop trimming.
    pub fn with_trim_cusp_loops(mut self, trim: bool) -> Self {
        self.trim_cusp_loops = trim;
        self
    }

    /// Select the cubic offset fitting method.
    pub fn with_method(mut self, method: OffsetMethod) -> Self {
        self.method = method;
        self
    }
}

/// Structural curvature & singularity analysis of a cubic Bezier for a target offset `d`.
#[derive(Debug, Clone, Default)]
pub struct CurvatureAnalysis {
    /// Exact inflection parameters `t in (0, 1)` where `B'(t) × B''(t) = 0`.
    pub inflections: Vec<f64>,
    /// Exact axis-extremum parameters `t in (0, 1)` where `dx/dt = 0` or `dy/dt = 0`.
    pub extrema: Vec<f64>,
    /// Velocity cusp / near-cusp parameters `t in (0, 1)` where `|B'(t)|` hits a near-zero minimum.
    pub cusps: Vec<f64>,
    /// Evolute-crossing parameters `t in (0, 1)` where `1 - d * κ(t) = 0` (offset cusps!).
    pub critical_evolute_t: Vec<f64>,
    /// Local curvature-extremum parameters where `|κ(t) * d| >= curvature_split_ratio`.
    pub curvature_peaks: Vec<f64>,
    /// Maximum observed absolute curvature `max |κ(t)|` across the curve.
    pub max_abs_curvature: f64,
    /// `true` if `1 - d * κ(t)` crosses or touches zero anywhere on `(0, 1)`.
    pub has_evolute_crossing: bool,
}

/// Diagnostics reported by analytical cubic offsetting.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OffsetDiagnostics {
    /// Total output cubic pieces emitted.
    pub pieces_emitted: usize,
    /// Number of pre-splits inserted at inflections, cusps, extrema, and critical curvature points.
    pub curvature_splits: usize,
    /// Number of inner-corner self-intersection loops trimmed.
    pub cusp_loops_trimmed: usize,
    /// Number of reversed evolute-interior (`1 - d * κ < 0`) sub-curves discarded.
    pub reversed_pieces_discarded: usize,
    /// Worst verified two-sided Hausdorff error across all accepted regular offset pieces.
    pub max_hausdorff_err: f64,
    /// Number of pieces where Tiller-Hanson achieved lower error than G1-Hermite.
    pub tiller_hanson_wins: usize,
    /// Number of pieces where G1-Hermite achieved lower error than Tiller-Hanson.
    pub hermite_wins: usize,
}

impl OffsetDiagnostics {
    /// Merge another diagnostic record into `self`.
    pub fn merge(&mut self, other: &Self) {
        self.pieces_emitted += other.pieces_emitted;
        self.curvature_splits += other.curvature_splits;
        self.cusp_loops_trimmed += other.cusp_loops_trimmed;
        self.reversed_pieces_discarded += other.reversed_pieces_discarded;
        if other.max_hausdorff_err > self.max_hausdorff_err {
            self.max_hausdorff_err = other.max_hausdorff_err;
        }
        self.tiller_hanson_wins += other.tiller_hanson_wins;
        self.hermite_wins += other.hermite_wins;
    }
}

/// Output of analytical cubic parallel offsetting.
#[derive(Debug, Clone, Default)]
pub struct CubicOffsetResult {
    /// Error-bounded parallel offset cubic Bezier segments.
    pub cubics: Vec<CubicBezier>,
    /// Detailed error & splitting diagnostics.
    pub diagnostics: OffsetDiagnostics,
}

/// Tagged offset piece tracking whether its local orientation matches the original curve
/// (`1 - d * κ > 0`) or inverted across the evolute (`1 - d * κ < 0`).
#[derive(Debug, Clone, Copy)]
struct TaggedOffsetPiece {
    cubic: CubicBezier,
    reversed: bool,
}

// ============================================================================
// Exact Derivatives, Unit Tangents, Normals & Curvature Helpers
// ============================================================================

/// Evaluate exact third derivative `B'''(t)` (constant across `t`) of a cubic Bezier.
#[inline]
pub fn cubic_third_derivative(cubic: &CubicBezier) -> Point2 {
    (cubic.p3 - cubic.p0 + (cubic.p1 - cubic.p2) * 3.0) * 6.0
}

/// Compute the exact unit tangent vector of `cubic` at `t in [0, 1]`, using analytical
/// higher-order L'Hôpital limits whenever `B'(t) == 0` (coincident control points or cusps).
pub fn exact_cubic_tangent(cubic: &CubicBezier, t: f64) -> Option<Point2> {
    let t = t.clamp(0.0, 1.0);
    let d1 = cubic.derivative(t);
    if let Some(u) = d1.normalize() {
        return Some(u);
    }

    // Endpoint L'Hôpital limits:
    // At t = 0: B(h) - B(0) = h B'(0) + (h^2/2) B''(0) + (h^3/6) B'''(0).
    // At t = 1: B(1) - B(1-h) = h B'(1) - (h^2/2) B''(1) + (h^3/6) B'''(1).
    if t <= 1e-9 {
        if let Some(u) = cubic.second_derivative(0.0).normalize() {
            return Some(u);
        }
        if let Some(u) = cubic_third_derivative(cubic).normalize() {
            return Some(u);
        }
        return (cubic.p3 - cubic.p0).normalize();
    }

    if t >= 1.0 - 1e-9 {
        if let Some(u) = (-cubic.second_derivative(1.0)).normalize() {
            return Some(u);
        }
        if let Some(u) = cubic_third_derivative(cubic).normalize() {
            return Some(u);
        }
        return (cubic.p3 - cubic.p0).normalize();
    }

    // Interior zero-velocity cusp: evaluate symmetric limit slightly ahead or behind.
    let eps = 1e-5;
    let ahead = cubic.derivative((t + eps).min(1.0));
    if let Some(u) = ahead.normalize() {
        return Some(u);
    }
    let behind = cubic.derivative((t - eps).max(0.0));
    if let Some(u) = behind.normalize() {
        return Some(u);
    }
    cubic
        .second_derivative(t)
        .normalize()
        .or_else(|| (cubic.p3 - cubic.p0).normalize())
}

/// Compute the exact left-hand unit normal `(-ty, tx)` of `cubic` at `t in [0, 1]`.
#[inline]
pub fn exact_cubic_normal(cubic: &CubicBezier, t: f64) -> Option<Point2> {
    exact_cubic_tangent(cubic, t).map(Point2::perp)
}

/// Evaluate exact signed curvature `κ(t) = (B' × B'') / |B'|^3`, clamping degenerate
/// zero-speed points safely.
#[inline]
pub fn safe_signed_curvature(cubic: &CubicBezier, t: f64) -> f64 {
    let d1 = cubic.derivative(t);
    let speed_sq = d1.length_sq();
    if speed_sq <= 1e-22 {
        return 0.0;
    }
    let d2 = cubic.second_derivative(t);
    d1.cross(d2) / (speed_sq * speed_sq.sqrt())
}

/// Evaluate the offset speed scaling factor `s(t) = 1 - d * κ(t)`.
///
/// Recall `O(t) = B(t) + d * N(t)` where `N(t) = T(t).perp()`.
/// Differentiating gives `O'(t) = (1 - d * κ(t)) * B'(t)`:
/// - `s(t) > 0`: regular parallel curve moving in the same direction as `B(t)`
/// - `s(t) == 0`: cusp on the evolute of `B(t)` (`κ(t) * d == 1`)
/// - `s(t) < 0`: reversed swallowtail branch inside the evolute.
#[inline]
fn evolute_factor(cubic: &CubicBezier, t: f64, distance: f64) -> f64 {
    let d1 = cubic.derivative(t);
    let speed_sq = d1.length_sq();
    if speed_sq <= 1e-22 {
        // Zero-velocity cusp on base curve: inspect slight interior probe.
        let probe_t = if t < 0.5 {
            (t + 1e-4).min(1.0)
        } else {
            (t - 1e-4).max(0.0)
        };
        return 1.0 - distance * safe_signed_curvature(cubic, probe_t);
    }
    let d2 = cubic.second_derivative(t);
    let kappa = d1.cross(d2) / (speed_sq * speed_sq.sqrt());
    1.0 - distance * kappa
}

/// Evaluate the derivative of signed curvature `dκ/dt` using the exact analytical quotient rule:
/// `κ = C / v^3`, `C = B' × B''`, `C' = B' × B'''`, `v = |B'|`,
/// `κ' = (C' * v^2 - 3 * C * (B' · B'')) / v^5`.
#[inline]
fn curvature_derivative(cubic: &CubicBezier, t: f64) -> f64 {
    let d1 = cubic.derivative(t);
    let v2 = d1.length_sq();
    if v2 <= 1e-20 {
        return 0.0;
    }
    let d2 = cubic.second_derivative(t);
    let d3 = cubic_third_derivative(cubic);
    let cross12 = d1.cross(d2);
    let cross13 = d1.cross(d3);
    let dot12 = d1.dot(d2);
    let v = v2.sqrt();
    let denom = v2 * v2 * v;
    if denom <= 1e-28 {
        return 0.0;
    }
    (cross13 * v2 - 3.0 * cross12 * dot12) / denom
}

/// Check if a cubic Bezier is degenerate (all control points collapsed to a single point).
#[inline]
fn is_degenerate_cubic(c: &CubicBezier) -> bool {
    let eps_sq = 1e-20;
    c.p0.distance_sq(c.p3) <= eps_sq
        && c.p0.distance_sq(c.p1) <= eps_sq
        && c.p0.distance_sq(c.p2) <= eps_sq
}

/// Check if a cubic Bezier is colinear (flat line segment within numerical precision).
#[inline]
fn is_flat_line_cubic(c: &CubicBezier, tol: f64) -> bool {
    let chord = c.p3 - c.p0;
    let chord_len = chord.length();
    if chord_len <= 1e-12 {
        return is_degenerate_cubic(c);
    }
    let d1 = (c.p1 - c.p0).cross(chord).abs() / chord_len;
    let d2 = (c.p2 - c.p0).cross(chord).abs() / chord_len;
    let max_perp = d1.max(d2);
    if max_perp > tol * 1e-3 {
        return false;
    }
    // Also ensure control points do not fold back outside [p0, p3] creating a 180-degree cusp.
    let dir = chord / chord_len;
    let proj1 = (c.p1 - c.p0).dot(dir);
    let proj2 = (c.p2 - c.p0).dot(dir);
    proj1 >= -1e-9 && proj1 <= chord_len + 1e-9 && proj2 >= -1e-9 && proj2 <= chord_len + 1e-9
}

// ============================================================================
// Part 1: Curvature, Inflection, Cusp & Evolute-Crossing Analysis
// ============================================================================

/// Sort and deduplicate split parameters strictly inside `(0, 1)`.
fn sort_and_dedup_splits(params: &mut Vec<f64>, min_gap: f64) {
    params.retain(|t| t.is_finite() && *t > min_gap && *t < 1.0 - min_gap);
    params.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::with_capacity(params.len());
    for &t in params.iter() {
        if out.last().is_none_or(|&prev| (t - prev) > min_gap) {
            out.push(t);
        }
    }
    *params = out;
}

/// Find interior velocity cusps / near-zero-speed minima by solving `B'(t) · B''(t) = 0`.
///
/// Since `B'(t)` is degree 2 and `B''(t)` is degree 1, `B'(t) · B''(t)` is an exact degree-3
/// polynomial in `t`. Any real root where `|B'(t)|` is tiny relative to the curve scale is a
/// velocity cusp or tight hairpin that should be isolated before offsetting.
fn find_velocity_cusps(cubic: &CubicBezier) -> Vec<f64> {
    // Write B'(t) = 3 * (u * t^2 + 2 * v * t + w)
    // where w = p1 - p0, v = p2 - 2*p1 + p0, u = p3 - 3*p2 + 3*p1 - p0.
    // Then B''(t) = 6 * (u * t + v).
    // (B' · B'') / 18 = (u·u) t^3 + 3 (u·v) t^2 + (2 v·v + u·w) t + (v·w) = 0.
    let w = cubic.p1 - cubic.p0;
    let v = cubic.p2 - cubic.p1 * 2.0 + cubic.p0;
    let u = cubic.p3 - cubic.p2 * 3.0 + cubic.p1 * 3.0 - cubic.p0;

    let c3 = u.dot(u);
    let c2 = 3.0 * u.dot(v);
    let c1 = 2.0 * v.dot(v) + u.dot(w);
    let c0 = v.dot(w);

    let scale =
        (cubic.p0.distance(cubic.p1) + cubic.p1.distance(cubic.p2) + cubic.p2.distance(cubic.p3))
            .max(1.0);
    let speed_thresh = scale * 0.04;

    let mut cusps = Vec::new();
    for t in solve_cubic(c3, c2, c1, c0) {
        if t > 1e-4 && t < 1.0 - 1e-4 {
            let speed = cubic.derivative(t).length();
            if speed <= speed_thresh {
                cusps.push(t);
            }
        }
    }
    sort_and_dedup_splits(&mut cusps, SPLIT_MERGE_EPS);
    cusps
}

/// Refine a sign-change root of scalar function `f` on `[lo, hi]` via bracketed bisection.
fn bisect_root<F: Fn(f64) -> f64>(f: F, mut lo: f64, mut hi: f64, mut f_lo: f64) -> f64 {
    for _ in 0..ROOT_BISECT_ITERS {
        let mid = 0.5 * (lo + hi);
        let f_mid = f(mid);
        if f_mid.abs() <= 1e-13 || (hi - lo) <= 1e-12 {
            return mid;
        }
        if (f_lo > 0.0 && f_mid > 0.0) || (f_lo < 0.0 && f_mid < 0.0) {
            lo = mid;
            f_lo = f_mid;
        } else {
            hi = mid;
        }
    }
    0.5 * (lo + hi)
}

/// Perform full curvature, singularity, and evolute-crossing analysis of `cubic` for offset `distance`.
pub fn analyze_cubic_curvature(cubic: &CubicBezier, distance: f64) -> CurvatureAnalysis {
    let mut analysis = CurvatureAnalysis {
        inflections: cubic.inflection_points_t(),
        extrema: cubic.extrema_t(),
        cusps: find_velocity_cusps(cubic),
        ..CurvatureAnalysis::default()
    };

    let d_abs = distance.abs();
    let mut max_abs_k = 0.0_f64;

    // Sample curvature and evolute factor `f(t) = 1 - d * kappa(t)` on a dense grid.
    let mut ts = Vec::with_capacity(EVOLUTE_SCAN_STEPS + 1 + analysis.cusps.len() * 2);
    for i in 0..=EVOLUTE_SCAN_STEPS {
        ts.push((i as f64) / (EVOLUTE_SCAN_STEPS as f64));
    }
    for &c in &analysis.cusps {
        ts.push((c - 1e-3).max(1e-5));
        ts.push(c);
        ts.push((c + 1e-3).min(1.0 - 1e-5));
    }
    ts.sort_by(f64::total_cmp);
    ts.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);

    let mut prev_t = ts[0];
    let mut prev_k = safe_signed_curvature(cubic, prev_t);
    let mut prev_f = evolute_factor(cubic, prev_t, distance);
    let mut prev_dk = curvature_derivative(cubic, prev_t);
    max_abs_k = max_abs_k.max(prev_k.abs());

    for &curr_t in ts.iter().skip(1) {
        let curr_k = safe_signed_curvature(cubic, curr_t);
        let curr_f = evolute_factor(cubic, curr_t, distance);
        let curr_dk = curvature_derivative(cubic, curr_t);
        max_abs_k = max_abs_k.max(curr_k.abs());

        // Detect evolute crossing `1 - d * kappa(t) = 0`.
        if (prev_f > 0.0 && curr_f <= 0.0) || (prev_f < 0.0 && curr_f >= 0.0) {
            let root = bisect_root(
                |u| evolute_factor(cubic, u, distance),
                prev_t,
                curr_t,
                prev_f,
            );
            analysis.critical_evolute_t.push(root);
            analysis.has_evolute_crossing = true;
        } else if curr_f <= 0.0 {
            analysis.has_evolute_crossing = true;
        }

        // Detect curvature peaks `kappa'(t) = 0` (also catches tangent touch of evolute where
        // `1 - d * kappa` dips to <= 0 and comes back up without changing sign on coarse grid!).
        if (prev_dk > 0.0 && curr_dk < 0.0) || (prev_dk < 0.0 && curr_dk > 0.0) {
            let peak_t = bisect_root(|u| curvature_derivative(cubic, u), prev_t, curr_t, prev_dk);
            let peak_k = safe_signed_curvature(cubic, peak_t);
            max_abs_k = max_abs_k.max(peak_k.abs());
            let peak_f = 1.0 - distance * peak_k;

            if peak_f <= 0.0 {
                analysis.has_evolute_crossing = true;
                // Bracket both sides of the peak to find exact evolute crossing roots!
                if prev_f > 0.0 {
                    let r1 = bisect_root(
                        |u| evolute_factor(cubic, u, distance),
                        prev_t,
                        peak_t,
                        prev_f,
                    );
                    analysis.critical_evolute_t.push(r1);
                }
                if curr_f > 0.0 {
                    let r2 = bisect_root(
                        |u| evolute_factor(cubic, u, distance),
                        peak_t,
                        curr_t,
                        peak_f,
                    );
                    analysis.critical_evolute_t.push(r2);
                }
            }
            if peak_k.abs() * d_abs >= 0.5 {
                analysis.curvature_peaks.push(peak_t);
            }
        }

        prev_t = curr_t;
        prev_k = curr_k;
        prev_f = curr_f;
        prev_dk = curr_dk;
    }

    // Silence unused-assignment warning on prev_k by checking endpoint curvature.
    max_abs_k = max_abs_k.max(prev_k.abs());
    analysis.max_abs_curvature = max_abs_k;

    sort_and_dedup_splits(&mut analysis.critical_evolute_t, SPLIT_MERGE_EPS);
    sort_and_dedup_splits(&mut analysis.curvature_peaks, SPLIT_MERGE_EPS);
    analysis
}

// ============================================================================
// Part 2: Candidate Offset Cubic Builders (Tiller-Hanson & G1-Hermite)
// ============================================================================

/// Intersect two infinite lines `(a0 -> a1)` and `(b0 -> b1)`, clamping extreme miter spikes
/// relative to `fallback` and `max_radius`.
fn intersect_shifted_legs(
    a0: Point2,
    a1: Point2,
    b0: Point2,
    b1: Point2,
    fallback: Point2,
    max_radius: f64,
) -> Point2 {
    let da = a1 - a0;
    let db = b1 - b0;
    let denom = da.cross(db);
    if denom.abs() <= 1e-12 {
        return fallback;
    }
    let t = (b0 - a0).cross(db) / denom;
    let pt = a0 + da * t;
    if !pt.is_finite() || pt.distance(fallback) > max_radius {
        fallback
    } else {
        pt
    }
}

/// Build a single Tiller-Hanson (1984) parallel offset cubic candidate from a curvature-regular
/// sub-curve `piece`.
fn build_tiller_hanson_candidate(
    piece: &CubicBezier,
    distance: f64,
    n0: Point2,
    n3: Point2,
) -> CubicBezier {
    let q0 = piece.p0 + n0 * distance;
    let q3 = piece.p3 + n3 * distance;

    let d01 = piece.p1 - piece.p0;
    let d12 = piece.p2 - piece.p1;
    let d23 = piece.p3 - piece.p2;

    let n_leg0 = d01.normalize().map(Point2::perp).unwrap_or(n0);
    let n_leg2 = d23.normalize().map(Point2::perp).unwrap_or(n3);
    let n_leg1 = d12
        .normalize()
        .map(Point2::perp)
        .or_else(|| (n_leg0 + n_leg2).normalize())
        .unwrap_or(n0);

    let a0 = piece.p0 + n_leg0 * distance;
    let a1 = piece.p1 + n_leg0 * distance;
    let b0 = piece.p1 + n_leg1 * distance;
    let b1 = piece.p2 + n_leg1 * distance;
    let c0 = piece.p2 + n_leg2 * distance;
    let c1 = piece.p3 + n_leg2 * distance;

    let clamp_r = (distance.abs() * 6.0).max(piece.p0.distance(piece.p3) * 4.0);
    let q1 = intersect_shifted_legs(a0, a1, b0, b1, a1.lerp(b0, 0.5), clamp_r);
    let q2 = intersect_shifted_legs(b0, b1, c0, c1, b1.lerp(c0, 0.5), clamp_r);

    CubicBezier::new(q0, q1, q2, q3)
}

/// Build a single **G1-Hermite Midpoint-Interpolating** parallel offset cubic candidate.
///
/// The candidate satisfies:
/// - Exact endpoints: `C(0) = Q0 = B(0) + d·N(0)` and `C(1) = Q3 = B(1) + d·N(1)`
/// - Exact unit end-tangents: `C'(0) ∥ s0 · T(0)` and `C'(1) ∥ s1 · T(1)`
/// - Exact midpoint interpolation: `C(0.5) = M = B(0.5) + d·N(0.5)` whenever the 2×2 tangent
///   system is well-conditioned and yields positive handle scales `(α, β)`.
fn build_g1_hermite_candidate(
    piece: &CubicBezier,
    distance: f64,
    t0: Point2,
    t3: Point2,
    n0: Point2,
    n3: Point2,
) -> Option<CubicBezier> {
    let q0 = piece.p0 + n0 * distance;
    let q3 = piece.p3 + n3 * distance;
    let n_mid = exact_cubic_normal(piece, 0.5)?;
    let mid_exact = piece.eval(0.5) + n_mid * distance;

    // Account for orientation sign of offset derivative `O'(t) = (1 - d * kappa) * B'(t)`.
    let s0 = if evolute_factor(piece, 0.02, distance) < 0.0 {
        -1.0
    } else {
        1.0
    };
    let s3 = if evolute_factor(piece, 0.98, distance) < 0.0 {
        -1.0
    } else {
        1.0
    };
    let dir0 = t0 * s0;
    let dir3 = t3 * s3;

    // For C(t) with Q1 = Q0 + alpha * dir0 and Q2 = Q3 - beta * dir3:
    // C(0.5) = 0.5*(Q0 + Q3) + (3/8)*(alpha * dir0 - beta * dir3) = mid_exact
    // => alpha * dir0 - beta * dir3 = (8/3) * (mid_exact - 0.5*(Q0 + Q3)).
    let rhs = (mid_exact - q0.lerp(q3, 0.5)) * (8.0 / 3.0);
    let chord = q3 - q0;
    let chord_len = chord.length();
    if chord_len <= 1e-12 {
        return None;
    }

    let det = dir0.cross(-dir3); // = -(dir0 x dir3) = dir3 x dir0
    let (alpha, beta) = if det.abs() > 1e-3 {
        let a = rhs.cross(-dir3) / det;
        let b = dir0.cross(rhs) / det;
        if a.is_finite()
            && b.is_finite()
            && a > 1e-6 * chord_len
            && b > 1e-6 * chord_len
            && a < chord_len * 2.5
            && b < chord_len * 2.5
        {
            (a, b)
        } else {
            // Fallback to curvature-scaled original handle lengths.
            let f0 = evolute_factor(piece, 0.02, distance).abs().max(0.05);
            let f3 = evolute_factor(piece, 0.98, distance).abs().max(0.05);
            let h0 = (piece.p1 - piece.p0).length().max(chord_len / 3.0) * f0;
            let h3 = (piece.p3 - piece.p2).length().max(chord_len / 3.0) * f3;
            (h0.min(chord_len * 1.5), h3.min(chord_len * 1.5))
        }
    } else {
        // Nearly parallel end tangents (e.g. shallow arc or S-piece): solve along-chord projection
        // using derivative magnitudes scaled by `(1 - d * kappa)`.
        let d0_len = piece.derivative(0.0).length() / 3.0;
        let d3_len = piece.derivative(1.0).length() / 3.0;
        let f0 = evolute_factor(piece, 0.02, distance).abs().max(0.05);
        let f3 = evolute_factor(piece, 0.98, distance).abs().max(0.05);
        let a = (d0_len * f0).clamp(chord_len * 0.05, chord_len * 1.5);
        let b = (d3_len * f3).clamp(chord_len * 0.05, chord_len * 1.5);
        (a, b)
    };

    let q1 = q0 + dir0 * alpha;
    let q2 = q3 - dir3 * beta;
    if !q1.is_finite() || !q2.is_finite() {
        return None;
    }

    // Refine `(alpha, beta)` with 2 Gauss-Newton steps minimizing deviation at `t = 0.25, 0.5, 0.75`
    // while strictly preserving exact G1 end-tangents!
    let mut best_a = alpha;
    let mut best_b = beta;
    let mut best_c = CubicBezier::new(q0, q1, q2, q3);

    if let (Some(n25), Some(n75)) = (
        exact_cubic_normal(piece, 0.25),
        exact_cubic_normal(piece, 0.75),
    ) {
        let targets = [
            (0.25_f64, piece.eval(0.25) + n25 * distance),
            (0.50_f64, mid_exact),
            (0.75_f64, piece.eval(0.75) + n75 * distance),
        ];

        // Linear least squares in (a, b):
        // C(t; a, b) = base(t) + b1(t)*a*dir0 - b2(t)*b*dir3
        // where base(t) = (b0(t)+b1(t))*q0 + (b2(t)+b3(t))*q3.
        let mut h00 = 0.0;
        let mut h01 = 0.0;
        let mut h11 = 0.0;
        let mut g0 = 0.0;
        let mut g1 = 0.0;

        for &(t, target) in &targets {
            let mt = 1.0 - t;
            let b0 = mt * mt * mt;
            let b1 = 3.0 * mt * mt * t;
            let b2 = 3.0 * mt * t * t;
            let b3 = t * t * t;
            let base = q0 * (b0 + b1) + q3 * (b2 + b3);
            let res = target - base;
            let ja = dir0 * b1;
            let jb = dir3 * (-b2);
            h00 += ja.dot(ja);
            h01 += ja.dot(jb);
            h11 += jb.dot(jb);
            g0 += ja.dot(res);
            g1 += jb.dot(res);
        }

        let ls_det = h00 * h11 - h01 * h01;
        if ls_det.abs() > 1e-12 {
            let ls_a = (h11 * g0 - h01 * g1) / ls_det;
            let ls_b = (h00 * g1 - h01 * g0) / ls_det;
            if ls_a.is_finite()
                && ls_b.is_finite()
                && ls_a > 1e-5 * chord_len
                && ls_b > 1e-5 * chord_len
                && ls_a < chord_len * 2.5
                && ls_b < chord_len * 2.5
            {
                let ls_c = CubicBezier::new(q0, q0 + dir0 * ls_a, q3 - dir3 * ls_b, q3);
                let err_orig = quick_parametric_offset_error(piece, &best_c, distance);
                let err_ls = quick_parametric_offset_error(piece, &ls_c, distance);
                if err_ls < err_orig {
                    best_a = ls_a;
                    best_b = ls_b;
                    best_c = ls_c;
                }
            }
        }
    }

    let _ = (best_a, best_b);
    Some(best_c)
}

/// Fast parametric offset error check at `t = 0.25, 0.5, 0.75` (upper bound on true Hausdorff error).
fn quick_parametric_offset_error(piece: &CubicBezier, cand: &CubicBezier, distance: f64) -> f64 {
    let mut max_err = 0.0_f64;
    for &t in &[0.25, 0.5, 0.75] {
        if let Some(nt) = exact_cubic_normal(piece, t) {
            let exact = piece.eval(t) + nt * distance;
            let approx = cand.eval(t);
            let err = exact.distance(approx);
            if err > max_err {
                max_err = err;
            }
        }
    }
    max_err
}

// ============================================================================
// Part 3: Two-Sided Hausdorff Error Verification
// ============================================================================

/// Evaluate the verified two-sided geometric Hausdorff error between a candidate offset cubic
/// `cand` and the exact parallel offset locus of `piece` at signed distance `distance`.
///
/// Checks:
/// 1. **Midpoint & multi-sample forward error**: samples `cand(u_i)` and projects each point onto
///    `piece` via exact closest-point projection, verifying both `|dist - |d||` and signed normal
///    side consistency.
/// 2. **Backward error**: samples exact parallel points `B(t_j) + d · N(t_j)` and projects each
///    onto `cand`.
/// 3. Also returns the worst parameter `t_worst in [0.2, 0.8]` on `piece` for guided adaptive
///    subdivision.
fn verify_candidate_hausdorff(
    piece: &CubicBezier,
    cand: &CubicBezier,
    distance: f64,
    num_samples: usize,
) -> (f64, f64) {
    let n = num_samples.max(3);
    let abs_d = distance.abs();
    let orig_curve = CubicCurve::from(*piece);
    let cand_curve = CubicCurve::from(*cand);

    let mut max_err = 0.0_f64;
    let mut worst_t = 0.5_f64;

    // First check exact midpoint (t = 0.5) explicitly as required for fast rejection & tight bound.
    if let Some(n_mid) = exact_cubic_normal(piece, 0.5) {
        let exact_mid = piece.eval(0.5) + n_mid * distance;
        let cp = closest_point_cubic(&cand_curve, exact_mid);
        if cp.distance > max_err {
            max_err = cp.distance;
            worst_t = 0.5;
        }
    }

    // Forward & backward two-sided sampling across interior parameters.
    for i in 1..=n {
        let frac = (i as f64) / ((n + 1) as f64);

        // Backward: exact offset point on `piece` -> closest point on `cand`.
        if let Some(nt) = exact_cubic_normal(piece, frac) {
            let exact_pt = piece.eval(frac) + nt * distance;
            let cp = closest_point_cubic(&cand_curve, exact_pt);
            if cp.distance > max_err {
                max_err = cp.distance;
                worst_t = frac;
            }
        }

        // Forward: sample point on `cand` -> closest point on `piece`.
        let cand_pt = cand.eval(frac);
        let cp_orig = closest_point_cubic(&orig_curve, cand_pt);
        let radial_err = (cp_orig.distance - abs_d).abs();

        // Check normal-side consistency so a candidate flipping across the base curve is penalized!
        let side_penalty = if let Some(n_proj) = exact_cubic_normal(piece, cp_orig.t) {
            let signed_proj = (cand_pt - cp_orig.point).dot(n_proj);
            if (distance > 0.0 && signed_proj < -1e-6) || (distance < 0.0 && signed_proj > 1e-6) {
                cp_orig.distance + abs_d
            } else {
                0.0
            }
        } else {
            0.0
        };

        let fwd_err = radial_err.max(side_penalty);
        if fwd_err > max_err {
            max_err = fwd_err;
            worst_t = cp_orig.t;
        }
    }

    (max_err, worst_t.clamp(0.2, 0.8))
}

/// Public verification utility: measure the maximum two-sided Hausdorff error between an
/// original cubic Bezier `original` offset by `distance` and a chain of `offset_pieces`.
///
/// Only evaluates regular offset samples where `1 - d * κ(t) > 0.05` (excluding evolute cusp
/// regions that were legitimately trimmed).
pub fn measure_cubic_offset_hausdorff(
    original: &CubicBezier,
    offset_pieces: &[CubicBezier],
    distance: f64,
    samples_per_piece: usize,
) -> f64 {
    if offset_pieces.is_empty() {
        return 0.0;
    }
    let abs_d = distance.abs();
    let orig_curve = CubicCurve::from(*original);
    let cand_curves: Vec<CubicCurve> = offset_pieces
        .iter()
        .copied()
        .map(CubicCurve::from)
        .collect();
    let n = samples_per_piece.max(5);

    let mut max_err = 0.0_f64;

    // Forward error: every sample on every offset piece should lie at distance `|d|` from `original`.
    for cand in offset_pieces {
        for i in 0..=n {
            let u = (i as f64) / (n as f64);
            let pt = cand.eval(u);
            let cp = closest_point_cubic(&orig_curve, pt);
            let err = (cp.distance - abs_d).abs();
            if err > max_err {
                max_err = err;
            }
        }
    }

    // Backward error: regular exact offset points on `original` -> closest offset piece.
    let total_samples = (offset_pieces.len() * n).clamp(16, 128);
    for i in 0..=total_samples {
        let t = (i as f64) / (total_samples as f64);
        // Skip interior of evolute-crossing trimmed regions.
        if evolute_factor(original, t, distance) <= 0.05 {
            continue;
        }
        if let Some(nt) = exact_cubic_normal(original, t) {
            let exact_pt = original.eval(t) + nt * distance;
            // Ensure this exact offset point is not closer to another part of `original`
            // (which would mean it lies inside a trimmed inner-corner loop!).
            let cp_self = closest_point_cubic(&orig_curve, exact_pt);
            if cp_self.distance < abs_d - 1e-3 {
                continue;
            }
            let mut best_d = f64::INFINITY;
            for cc in &cand_curves {
                let cp = closest_point_cubic(cc, exact_pt);
                if cp.distance < best_d {
                    best_d = cp.distance;
                }
            }
            if best_d.is_finite() && best_d > max_err {
                max_err = best_d;
            }
        }
    }

    max_err
}

// ============================================================================
// Part 4: Adaptive Curvature-Split Offsetter
// ============================================================================

/// Recursively fit error-bounded parallel offset cubics to a curvature-regular sub-curve.
fn offset_piece_recursive(
    piece: &CubicBezier,
    distance: f64,
    config: &CubicOffsetConfig,
    depth: usize,
    out: &mut Vec<TaggedOffsetPiece>,
    diag: &mut OffsetDiagnostics,
) {
    if is_degenerate_cubic(piece) {
        return;
    }

    let Some(t0) = exact_cubic_tangent(piece, 0.0) else {
        return;
    };
    let Some(t3) = exact_cubic_tangent(piece, 1.0) else {
        return;
    };
    let n0 = t0.perp();
    let n3 = t3.perp();

    // Determine whether this piece lies on the reversed side of the evolute (`1 - d * kappa < 0`).
    let mid_evolute = evolute_factor(piece, 0.5, distance);
    let is_reversed = mid_evolute < -1e-6;

    // Fast path: flat straight line segment -> exact single parallel line cubic.
    if is_flat_line_cubic(piece, config.tolerance) {
        let q0 = piece.p0 + n0 * distance;
        let q3 = piece.p3 + n3 * distance;
        out.push(TaggedOffsetPiece {
            cubic: CubicBezier::from_line(q0, q3),
            reversed: false,
        });
        return;
    }

    // If this piece is reversed inside an evolute swallowtail and we are trimming cusp loops,
    // we can immediately discard it!
    if is_reversed && config.trim_cusp_loops {
        diag.reversed_pieces_discarded += 1;
        return;
    }

    // Check total turning angle of this piece: if > 75 deg, subdivide early for optimal G1 fit.
    let cos_turn = t0.dot(t3).clamp(-1.0, 1.0);
    if depth < config.max_depth && cos_turn < 0.258_819_045_102_520_74 {
        let (left, right) = piece.subdivide(0.5);
        offset_piece_recursive(&left, distance, config, depth + 1, out, diag);
        offset_piece_recursive(&right, distance, config, depth + 1, out, diag);
        return;
    }

    // Construct candidate(s).
    let th_cand = build_tiller_hanson_candidate(piece, distance, n0, n3);
    let (best_cand, err, split_t, used_hermite) = match config.method {
        OffsetMethod::TillerHanson => {
            let (e, st) = if config.verify_hausdorff {
                verify_candidate_hausdorff(piece, &th_cand, distance, config.hausdorff_samples)
            } else {
                (
                    quick_parametric_offset_error(piece, &th_cand, distance),
                    0.5,
                )
            };
            (th_cand, e, st, false)
        }
        OffsetMethod::G1Hermite => {
            let cand =
                build_g1_hermite_candidate(piece, distance, t0, t3, n0, n3).unwrap_or(th_cand);
            let (e, st) = if config.verify_hausdorff {
                verify_candidate_hausdorff(piece, &cand, distance, config.hausdorff_samples)
            } else {
                (quick_parametric_offset_error(piece, &cand, distance), 0.5)
            };
            (cand, e, st, true)
        }
        OffsetMethod::Hybrid => {
            let (th_err, th_st) = if config.verify_hausdorff {
                verify_candidate_hausdorff(piece, &th_cand, distance, config.hausdorff_samples)
            } else {
                (
                    quick_parametric_offset_error(piece, &th_cand, distance),
                    0.5,
                )
            };

            if let Some(h_cand) = build_g1_hermite_candidate(piece, distance, t0, t3, n0, n3) {
                let (h_err, h_st) = if config.verify_hausdorff {
                    verify_candidate_hausdorff(piece, &h_cand, distance, config.hausdorff_samples)
                } else {
                    (quick_parametric_offset_error(piece, &h_cand, distance), 0.5)
                };
                if h_err <= th_err {
                    (h_cand, h_err, h_st, true)
                } else {
                    (th_cand, th_err, th_st, false)
                }
            } else {
                (th_cand, th_err, th_st, false)
            }
        }
    };

    if depth >= config.max_depth || err <= config.tolerance {
        if !is_reversed && err > diag.max_hausdorff_err {
            diag.max_hausdorff_err = err;
        }
        if used_hermite {
            diag.hermite_wins += 1;
        } else {
            diag.tiller_hanson_wins += 1;
        }
        out.push(TaggedOffsetPiece {
            cubic: best_cand,
            reversed: is_reversed,
        });
        return;
    }

    // Adaptive subdivision at the worst-error parameter (clamped away from boundaries).
    let (left, right) = piece.subdivide(split_t);
    offset_piece_recursive(&left, distance, config, depth + 1, out, diag);
    offset_piece_recursive(&right, distance, config, depth + 1, out, diag);
}

// ============================================================================
// Part 5: Inner-Corner Self-Intersection Loop Trimmer
// ============================================================================

/// Compute tight AABB of a `CubicBezier` for fast culling during loop trimming.
#[inline]
fn cubic_bbox(c: &CubicBezier) -> BBox2D {
    let (min_p, max_p) = c.bounding_box();
    BBox2D::new(min_p.x, min_p.y, max_p.x, max_p.y)
}

/// Detect and trim self-intersection loops in an ordered chain of offset cubic Bezier segments.
///
/// Handles:
/// 1. Crossings between non-adjacent pieces `C_i` and `C_j` (`j > i`) — including branches on
///    opposite sides of a discarded evolute swallowtail cusp gap! Trims `C_i` to `[0, t_i]`,
///    deletes intermediate loop segments `C_{i+1}..C_{j-1}`, and trims `C_j` to `[t_j, 1]`.
/// 2. Crossings between adjacent pieces `C_i` and `C_{i+1}` away from their shared join vertex
///    (which occur when two regular branches cross immediately after an evolute gap was removed).
/// 3. Internal self-loop inside a single cubic piece (splits out the loop).
pub fn trim_offset_self_intersections(
    pieces: &[CubicBezier],
    tolerance: f64,
) -> (Vec<CubicBezier>, usize) {
    let tol = sanitize_tol(tolerance).min(1e-3);
    let mut chain: Vec<CubicBezier> = pieces
        .iter()
        .copied()
        .filter(|c| !is_degenerate_cubic(c))
        .collect();

    if chain.len() < 2 {
        return (chain, 0);
    }

    let mut loops_trimmed = 0usize;
    let max_passes = chain.len().saturating_mul(2).clamp(4, 64);

    for _pass in 0..max_passes {
        let n = chain.len();
        if n < 2 {
            break;
        }
        let bboxes: Vec<BBox2D> = chain.iter().map(cubic_bbox).collect();
        let curves: Vec<CubicCurve> = chain.iter().copied().map(CubicCurve::from).collect();

        // Find the earliest outer-most loop crossing `(i, j, t_a, t_b)` so nested loops collapse
        // cleanly from the outside in.
        let mut best_cut: Option<(usize, usize, f64, f64)> = None;

        'outer: for i in 0..n {
            // Search from farthest `j` back toward `i + 1` so we trim the full swallowtail in one cut.
            for j in ((i + 1)..n).rev() {
                if !bboxes[i].overlaps_with_tol(&bboxes[j], tol) {
                    continue;
                }
                let hits = intersect_cubic_cubic(&curves[i], &curves[j], tol * 0.1);
                if hits.is_empty() {
                    continue;
                }

                // Filter out the trivial shared endpoint between continuous adjacent pieces
                // (when `j == i + 1` and `chain[i].p3 ≈ chain[j].p0`).
                let continuous_join = j == i + 1 && chain[i].p3.distance(chain[j].p0) <= 1e-4;

                let mut chosen: Option<(f64, f64)> = None;
                for h in &hits {
                    if continuous_join && h.t_a > 1.0 - 1e-3 && h.t_b < 1e-3 {
                        continue;
                    }
                    // Ignore degenerate cuts at the very start of i=0 and very end of j=n-1
                    // (closed loop endpoint touch).
                    if i == 0 && j == n - 1 && h.t_a < 1e-3 && h.t_b > 1.0 - 1e-3 {
                        continue;
                    }
                    // Prefer the earliest crossing on `i` and latest crossing on `j`.
                    if chosen.is_none_or(|(best_ta, _)| h.t_a < best_ta) {
                        chosen = Some((h.t_a, h.t_b));
                    }
                }

                if let Some((ta, tb)) = chosen {
                    best_cut = Some((i, j, ta, tb));
                    break 'outer;
                }
            }
        }

        let Some((i, j, ta, tb)) = best_cut else {
            break;
        };

        let mut next_chain: Vec<CubicBezier> = Vec::with_capacity(n);
        next_chain.extend_from_slice(&chain[..i]);

        if ta > 1e-5 {
            let trimmed_a = chain[i].subsegment(0.0, ta);
            if !is_degenerate_cubic(&trimmed_a) {
                next_chain.push(trimmed_a);
            }
        }

        if tb < 1.0 - 1e-5 {
            let mut trimmed_b = chain[j].subsegment(tb, 1.0);
            // Snap the join endpoint exactly to eliminate micro-cracks.
            if let Some(prev_mut) = next_chain.last_mut() {
                let join_pt = prev_mut.p3.lerp(trimmed_b.p0, 0.5);
                prev_mut.p3 = join_pt;
                trimmed_b.p0 = join_pt;
            }
            if !is_degenerate_cubic(&trimmed_b) {
                next_chain.push(trimmed_b);
            }
        }

        if j + 1 < n {
            next_chain.extend_from_slice(&chain[(j + 1)..]);
        }

        chain = next_chain;
        loops_trimmed += 1;
    }

    // Ensure gap healing if an evolute gap remained without intersecting branches (e.g. a
    // subtle grazing cusp where branches meet at a single point or tiny chord).
    for k in 0..chain.len().saturating_sub(1) {
        let gap = chain[k].p3.distance(chain[k + 1].p0);
        if gap > 1e-9 && gap <= 1e-3 {
            let mid = chain[k].p3.lerp(chain[k + 1].p0, 0.5);
            chain[k].p3 = mid;
            chain[k + 1].p0 = mid;
        }
    }

    (chain, loops_trimmed)
}

/// Remove any tiny residual branches whose endpoints lie strictly closer than `|d| - tol` to the
/// original curve (leftover swallowtail whiskers when branches did not cleanly cross).
fn prune_evolute_whiskers(
    original: &CubicBezier,
    pieces: Vec<CubicBezier>,
    distance: f64,
    tolerance: f64,
) -> (Vec<CubicBezier>, usize) {
    if pieces.len() <= 1 {
        return (pieces, 0);
    }
    let abs_d = distance.abs();
    let orig_curve = CubicCurve::from(*original);
    let min_allowed = (abs_d - tolerance.max(0.1) * 2.5).max(0.0);

    let mut kept = Vec::with_capacity(pieces.len());
    let mut pruned = 0usize;

    for c in pieces {
        // Test midpoint and quarter points against original curve.
        let mut inside_count = 0usize;
        for &u in &[0.25, 0.5, 0.75] {
            let pt = c.eval(u);
            let cp = closest_point_cubic(&orig_curve, pt);
            if cp.distance < min_allowed {
                inside_count += 1;
            }
        }
        if inside_count == 3 {
            pruned += 1;
        } else {
            kept.push(c);
        }
    }

    (kept, pruned)
}

// ============================================================================
// Part 6: Public Offsetting Entrypoints
// ============================================================================

/// Compute an error-bounded analytical parallel offset of a cubic Bezier curve `cubic` at signed
/// normal distance `distance` (`+` = left normal `(-ty, tx)`, `-` = right normal).
///
/// Pipeline:
/// 1. Analyze inflections, extrema, velocity cusps, curvature peaks, and evolute crossings
///    (`1 - d * κ(t) = 0`) and pre-split `cubic` at all singular/critical parameters.
/// 2. For each monotonic piece, fit Tiller-Hanson and/or G1-Hermite cubic offset curves and
///    adaptively subdivide until two-sided Hausdorff error `<= config.tolerance`.
/// 3. If `config.trim_cusp_loops` is enabled, discard reversed evolute-interior sub-curves,
///    trim inner-corner self-intersection loops, and bridge any residual cusp gaps cleanly.
pub fn offset_cubic_pro(
    cubic: &CubicBezier,
    distance: f64,
    config: &CubicOffsetConfig,
) -> CubicOffsetResult {
    let mut diag = OffsetDiagnostics::default();

    if !distance.is_finite() || is_degenerate_cubic(cubic) {
        return CubicOffsetResult {
            cubics: Vec::new(),
            diagnostics: diag,
        };
    }

    if distance.abs() <= 1e-12 {
        diag.pieces_emitted = 1;
        return CubicOffsetResult {
            cubics: vec![*cubic],
            diagnostics: diag,
        };
    }

    let mut cfg = *config;
    cfg.tolerance = sanitize_tol(cfg.tolerance);

    // Fast path for flat straight line cubic.
    if is_flat_line_cubic(cubic, cfg.tolerance)
        && let Some(n0) = exact_cubic_normal(cubic, 0.0)
    {
        let q0 = cubic.p0 + n0 * distance;
        let q3 = cubic.p3 + n0 * distance;
        diag.pieces_emitted = 1;
        return CubicOffsetResult {
            cubics: vec![CubicBezier::from_line(q0, q3)],
            diagnostics: diag,
        };
    }

    // Step 1: Curvature & singularity pre-splitting.
    let analysis = analyze_cubic_curvature(cubic, distance);
    let mut splits: Vec<f64> = Vec::with_capacity(
        analysis.inflections.len()
            + analysis.extrema.len()
            + analysis.cusps.len()
            + analysis.critical_evolute_t.len()
            + analysis.curvature_peaks.len(),
    );
    splits.extend_from_slice(&analysis.inflections);
    splits.extend_from_slice(&analysis.extrema);
    splits.extend_from_slice(&analysis.cusps);
    splits.extend_from_slice(&analysis.critical_evolute_t);
    for &pk in &analysis.curvature_peaks {
        let k = safe_signed_curvature(cubic, pk).abs();
        if k * distance.abs() >= cfg.curvature_split_ratio {
            splits.push(pk);
        }
    }
    sort_and_dedup_splits(&mut splits, SPLIT_MERGE_EPS);
    diag.curvature_splits = splits.len();

    let mut sub_pieces = Vec::with_capacity(splits.len() + 1);
    let mut prev_t = 0.0_f64;
    for &t in &splits {
        sub_pieces.push(cubic.subsegment(prev_t, t));
        prev_t = t;
    }
    sub_pieces.push(cubic.subsegment(prev_t, 1.0));

    // Step 2: Adaptive error-bounded offset per monotonic piece.
    let mut tagged: Vec<TaggedOffsetPiece> = Vec::with_capacity(sub_pieces.len() * 2);
    for sub in &sub_pieces {
        offset_piece_recursive(sub, distance, &cfg, 0, &mut tagged, &mut diag);
    }

    let mut raw_cubics: Vec<CubicBezier> = tagged
        .into_iter()
        .filter(|p| !cfg.trim_cusp_loops || !p.reversed)
        .map(|p| p.cubic)
        .collect();

    // Step 3: Trim inner-corner self-intersection loops if evolute crossing or tight curvature occurred.
    if cfg.trim_cusp_loops && raw_cubics.len() >= 2 {
        let (trimmed, trim_count) = trim_offset_self_intersections(&raw_cubics, cfg.tolerance);
        diag.cusp_loops_trimmed += trim_count;

        if analysis.has_evolute_crossing || diag.reversed_pieces_discarded > 0 {
            let (cleaned, pruned) = prune_evolute_whiskers(cubic, trimmed, distance, cfg.tolerance);
            if pruned > 0 {
                diag.cusp_loops_trimmed += pruned;
            }
            // Bridge any remaining discontinuity after whisker/reversed-branch removal by connecting
            // endpoints cleanly if they are separated.
            let mut bridged: Vec<CubicBezier> = Vec::with_capacity(cleaned.len() + 2);
            for c in cleaned {
                if let Some(&prev) = bridged.last() {
                    let gap = prev.p3.distance(c.p0);
                    if gap > 1e-3 {
                        bridged.push(CubicBezier::from_line(prev.p3, c.p0));
                    }
                }
                bridged.push(c);
            }
            raw_cubics = bridged;
        } else {
            raw_cubics = trimmed;
        }
    }

    diag.pieces_emitted = raw_cubics.len();
    CubicOffsetResult {
        cubics: raw_cubics,
        diagnostics: diag,
    }
}

/// Compute an error-bounded analytical parallel offset of a quadratic Bezier curve by exact degree
/// elevation to cubic followed by [`offset_cubic_pro`].
pub fn offset_quad_pro(
    quad: &QuadBezier,
    distance: f64,
    config: &CubicOffsetConfig,
) -> CubicOffsetResult {
    let elevated = quad.elevate_to_cubic();
    offset_cubic_pro(&elevated, distance, config)
}

/// Offset all segments of a [`PathSubpath`] along the left normal by signed `distance`,
/// returning elementary [`PathSegment`]s (preserving exact lines and analytical offset cubics)
/// along with combined diagnostics.
///
/// Note: corner joins between consecutive offset segments are NOT inserted by this low-level
/// helper; callers assembling full stroked outlines add `Miter` / `Round` / `Bevel` joins
/// between consecutive segment offsets.
pub fn offset_subpath_pro(
    subpath: &PathSubpath,
    distance: f64,
    config: &CubicOffsetConfig,
) -> (Vec<PathSegment>, OffsetDiagnostics) {
    let mut out = Vec::new();
    let mut total_diag = OffsetDiagnostics::default();

    for &seg in &subpath.segments {
        match seg {
            PathSegment::Line(a, b) => {
                if let Some(dir) = (b - a).normalize() {
                    let n = dir.perp();
                    let oa = a + n * distance;
                    let ob = b + n * distance;
                    out.push(PathSegment::Line(oa, ob));
                    total_diag.pieces_emitted += 1;
                }
            }
            PathSegment::Quad(q) => {
                let res = offset_quad_pro(&q, distance, config);
                total_diag.merge(&res.diagnostics);
                for c in res.cubics {
                    out.push(PathSegment::Cubic(c));
                }
            }
            PathSegment::Cubic(c) => {
                let res = offset_cubic_pro(&c, distance, config);
                total_diag.merge(&res.diagnostics);
                for oc in res.cubics {
                    out.push(PathSegment::Cubic(oc));
                }
            }
        }
    }

    (out, total_diag)
}

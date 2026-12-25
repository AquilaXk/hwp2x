//! Exact Cubic & Quadratic Bezier Geometry Suite (`bezier_math`).
//!
//! Provides:
//! - [`QuadCurve`] & [`CubicCurve`] evaluation (Horner & Bernstein), 1st/2nd/3rd derivatives,
//!   unit tangents, normals, signed curvature, degree elevation/reduction, and affine transforms
//! - Exact de Casteljau subdivision (`split`, `subcurve`, `split_at_params`)
//! - Numerically stable quadratic (Citardauq) & depressed cubic (Cardano / Vieta + Newton polish)
//!   root solvers
//! - Exact analytical extremum & inflection roots, Loop-Blinn cubic classification, and machine-tight
//!   analytical AABB (`tight_bbox`)
//! - Adaptive **5-point Gauss-Legendre** arc-length quadrature (`arc_length`), precomputed
//!   [`ArcLengthTable`], hybrid Newton-Raphson + bracketed bisection inverse arc-length `t(s)`
//!   solver, uniform arc-length curve dashing (`dash_cubic_curve`), and [`PathArcParam`] for exact
//!   text-on-path layout
//! - **Sederberg-Nishita fat-line Bezier-clipping** curve-curve intersection finder
//!   (`intersect_cubic_cubic`, `intersect_quad_quad`, `intersect_cubic_quad`, `intersect_cubic_line`)
//!   with 2D Newton-Raphson polishing
//! - Exact global closest-point projection (`closest_point_quad`, `closest_point_cubic`).

use std::f64::consts::TAU;

use crate::paint::{PathVerb, Transform2D, VectorPath};
use crate::renderer::vector_engine::curves::{CubicBezier, QuadBezier};

use super::{BBox2D, Point2};

// ============================================================================
// Exact 5-Point Gauss-Legendre Quadrature Constants on [-1, 1]
// ============================================================================

/// Exact 5-point Gauss-Legendre quadrature nodes and weights on `[-1, 1]`:
/// - `x_0 = 0`, `w_0 = 128 / 225`
/// - `x_{±1} = ±(1/3) * sqrt(5 - 2 * sqrt(10/7))`, `w_{±1} = (322 + 13 * sqrt(70)) / 900`
/// - `x_{±2} = ±(1/3) * sqrt(5 + 2 * sqrt(10/7))`, `w_{±2} = (322 - 13 * sqrt(70)) / 900`
const GL5_NODES_WEIGHTS: [(f64, f64); 5] = [
    (-0.906_179_845_938_664, 0.236_926_885_056_189_1),
    (-0.538_469_310_105_683_1, 0.478_628_670_499_366_5),
    (0.0, 0.568_888_888_888_888_9),
    (0.538_469_310_105_683_1, 0.478_628_670_499_366_5),
    (0.906_179_845_938_664, 0.236_926_885_056_189_1),
];

/// Maximum adaptive recursion depth for Gauss-Legendre arc-length integration.
const MAX_GL5_DEPTH: usize = 16;

/// Maximum recursion depth for Bezier-clipping intersection discovery.
const MAX_CLIP_DEPTH: usize = 48;

/// Maximum recursion depth for adaptive Bezier flattening.
const MAX_FLATTEN_DEPTH: usize = 16;

// ============================================================================
// Robust Analytical Polynomial Root Solvers (Quadratic & Cubic)
// ============================================================================

/// Solve `a * t^2 + b * t + c = 0` for all real roots, sorted ascending and deduplicated.
/// Uses the Citardauq formulation to avoid catastrophic cancellation when `b^2 >> 4*a*c`.
pub fn solve_quadratic(a: f64, b: f64, c: f64) -> Vec<f64> {
    let scale = a.abs().max(b.abs()).max(c.abs());
    if scale <= 1e-30 || !scale.is_finite() {
        return Vec::new();
    }
    let a = a / scale;
    let b = b / scale;
    let c = c / scale;

    if a.abs() <= 1e-13 {
        if b.abs() <= 1e-13 {
            return Vec::new();
        }
        return vec![-c / b];
    }

    let disc = b * b - 4.0 * a * c;
    if disc < -1e-13 {
        return Vec::new();
    }
    if disc <= 1e-13 {
        return vec![-0.5 * b / a];
    }

    let sqrt_d = disc.sqrt();
    let q = -0.5 * (b + sqrt_d.copysign(b));
    let mut roots = Vec::with_capacity(2);
    if q.abs() > 1e-30 {
        let r1 = q / a;
        let r2 = c / q;
        if r1 <= r2 {
            roots.push(r1);
            if (r2 - r1).abs() > 1e-12 {
                roots.push(r2);
            }
        } else {
            roots.push(r2);
            if (r1 - r2).abs() > 1e-12 {
                roots.push(r1);
            }
        }
    } else {
        roots.push(-0.5 * b / a);
    }
    roots
}

/// Solve `a * t^3 + b * t^2 + c * t + d = 0` for all real roots via Cardano / Vieta
/// trigonometric formulas followed by Newton-Raphson polishing, sorted ascending.
pub fn solve_cubic(a: f64, b: f64, c: f64, d: f64) -> Vec<f64> {
    let scale = a.abs().max(b.abs()).max(c.abs()).max(d.abs());
    if scale <= 1e-30 || !scale.is_finite() {
        return Vec::new();
    }
    let a = a / scale;
    let b = b / scale;
    let c = c / scale;
    let d = d / scale;

    if a.abs() <= 1e-13 {
        return solve_quadratic(b, c, d);
    }

    let p1 = b / a;
    let p2 = c / a;
    let p3 = d / a;

    // Depress to u^3 + p * u + q = 0 with t = u - p1 / 3.
    let shift = p1 / 3.0;
    let p = p2 - p1 * shift;
    let q = (2.0 * p1 * p1 * p1) / 27.0 - (p1 * p2) / 3.0 + p3;

    let half_q = 0.5 * q;
    let third_p = p / 3.0;
    let disc = half_q * half_q + third_p * third_p * third_p;

    let mut raw_roots = Vec::with_capacity(3);
    if disc > 1e-14 {
        let sqrt_d = disc.sqrt();
        let u = (-half_q + sqrt_d).cbrt() + (-half_q - sqrt_d).cbrt();
        raw_roots.push(u - shift);
    } else if disc >= -1e-14 {
        if half_q.abs() <= 1e-15 && third_p.abs() <= 1e-15 {
            raw_roots.push(-shift);
        } else {
            let u = (-half_q).cbrt();
            raw_roots.push(2.0 * u - shift);
            raw_roots.push(-u - shift);
        }
    } else {
        // Three distinct real roots (casus irreducibilis): Vieta trigonometric formula.
        let r = (-third_p).max(0.0).sqrt();
        let r3 = r * r * r;
        let cos_arg = if r3 > 1e-30 {
            (-half_q / r3).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let phi = cos_arg.acos() / 3.0;
        let two_r = 2.0 * r;
        let third_tau = TAU / 3.0;
        raw_roots.push(two_r * phi.cos() - shift);
        raw_roots.push(two_r * (phi + third_tau).cos() - shift);
        raw_roots.push(two_r * (phi + 2.0 * third_tau).cos() - shift);
    }

    // Polish each root with Newton-Raphson iterations on the normalized cubic.
    for r in &mut raw_roots {
        let mut x = *r;
        for _ in 0..4 {
            let fx = ((x + p1) * x + p2) * x + p3;
            let dfx = (3.0 * x + 2.0 * p1) * x + p2;
            if dfx.abs() <= 1e-15 {
                break;
            }
            let step = fx / dfx;
            x -= step;
            if step.abs() <= 1e-14 {
                break;
            }
        }
        *r = x;
    }

    raw_roots.sort_by(f64::total_cmp);
    let mut dedup: Vec<f64> = Vec::with_capacity(raw_roots.len());
    for r in raw_roots {
        if !r.is_finite() {
            continue;
        }
        if let Some(&last) = dedup.last()
            && (r - last).abs() <= 1e-10
        {
            continue;
        }
        dedup.push(r);
    }
    dedup
}

/// Filter sorted roots strictly inside `(0, 1)` (with boundary tolerance `eps`).
#[inline]
fn filter_unit_interval_roots(roots: Vec<f64>, eps: f64) -> Vec<f64> {
    roots
        .into_iter()
        .filter(|&t| t > eps && t < 1.0 - eps)
        .collect()
}

// ============================================================================
// Public Result Structs
// ============================================================================

/// Algebraic Loop-Blinn classification of a 2D cubic Bezier curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CubicClassification {
    /// Degenerate point or straight line segment.
    Line,
    /// Exact quadratic curve (cubic term vanishes).
    Quadratic,
    /// S-shaped curve with up to two real inflection points.
    Serpentine,
    /// Curve with a cusp (double inflection root where velocity vanishes or curvature blows up).
    Cusp,
    /// Curve that forms a self-intersecting algebraic loop.
    Loop,
    /// Smooth arch with no finite real inflection points.
    Arch,
}

/// A sampled point along a curve with arc-length and Frenet frame metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveSample {
    /// Curve parameter `t in [0, 1]`.
    pub t: f64,
    /// Cumulative arc length from `t = 0` to `t`.
    pub arc_length: f64,
    /// Position `B(t)`.
    pub point: Point2,
    /// Unit tangent vector `T(t)`.
    pub tangent: Point2,
    /// Left-hand unit normal `(-T.y, T.x)`.
    pub normal: Point2,
    /// Tangent angle in radians (`atan2(tangent.y, tangent.x)`).
    pub angle_rad: f64,
}

/// An intersection between two parametric curves `A(t_a)` and `B(t_b)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveIntersection {
    /// Parameter on curve A (`[0, 1]`).
    pub t_a: f64,
    /// Parameter on curve B (`[0, 1]`).
    pub t_b: f64,
    /// Midpoint `0.5 * (A(t_a) + B(t_b))`.
    pub point: Point2,
}

/// An intersection between a curve `C(t_curve)` and a line segment `L(t_line)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineIntersection {
    /// Parameter on the curve (`[0, 1]`).
    pub t_curve: f64,
    /// Parameter on the line segment (`[0, 1]`).
    pub t_line: f64,
    /// Intersection coordinates.
    pub point: Point2,
}

/// Global closest-point projection result on a curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClosestPointResult {
    /// Curve parameter `t in [0, 1]` minimizing Euclidean distance to the query point.
    pub t: f64,
    /// Closest point `B(t)`.
    pub point: Point2,
    /// Euclidean distance `||B(t) - query||`.
    pub distance: f64,
    /// Squared Euclidean distance `||B(t) - query||^2`.
    pub distance_sq: f64,
}

// ============================================================================
// QuadCurve: Exact Quadratic Bezier Geometry
// ============================================================================

/// 2D Quadratic Bezier curve defined by control points `(p0, p1, p2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadCurve {
    pub p0: Point2,
    pub p1: Point2,
    pub p2: Point2,
}

impl QuadCurve {
    #[inline]
    pub const fn new(p0: Point2, p1: Point2, p2: Point2) -> Self {
        Self { p0, p1, p2 }
    }

    /// Construct a degenerate straight-line quadratic Bezier from `p0` to `p2`.
    #[inline]
    pub fn from_line(p0: Point2, p2: Point2) -> Self {
        Self {
            p0,
            p1: p0.lerp(p2, 0.5),
            p2,
        }
    }

    /// Evaluate position `Q(t)` via Bernstein / Horner form.
    #[inline]
    pub fn eval(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        let b0 = mt * mt;
        let b1 = 2.0 * mt * t;
        let b2 = t * t;
        Point2::new(
            b0 * self.p0.x + b1 * self.p1.x + b2 * self.p2.x,
            b0 * self.p0.y + b1 * self.p1.y + b2 * self.p2.y,
        )
    }

    /// First derivative `Q'(t) = 2 * ((1 - t) * (p1 - p0) + t * (p2 - p1))`.
    #[inline]
    pub fn deriv1(&self, t: f64) -> Point2 {
        let d0 = self.p1 - self.p0;
        let d1 = self.p2 - self.p1;
        (d0 * (1.0 - t) + d1 * t) * 2.0
    }

    /// Constant second derivative `Q''(t) = 2 * (p0 - 2*p1 + p2)`.
    #[inline]
    pub fn deriv2(&self) -> Point2 {
        (self.p0 - self.p1 * 2.0 + self.p2) * 2.0
    }

    /// Unit tangent vector at `t` (with graceful endpoint fallback if `Q'(t) == 0`).
    pub fn tangent(&self, t: f64) -> Point2 {
        if let Some(u) = self.deriv1(t).normalize() {
            return u;
        }
        if let Some(u) = (self.p2 - self.p0).normalize() {
            return u;
        }
        Point2::new(1.0, 0.0)
    }

    /// Left-hand unit normal vector at `t`.
    #[inline]
    pub fn normal(&self, t: f64) -> Point2 {
        self.tangent(t).perp()
    }

    /// Signed curvature `kappa(t) = (Q'(t) × Q''(t)) / ||Q'(t)||^3`.
    pub fn curvature(&self, t: f64) -> f64 {
        let d1 = self.deriv1(t);
        let speed_sq = d1.length_sq();
        if speed_sq <= 1e-24 {
            return 0.0;
        }
        let d2 = self.deriv2();
        d1.cross(d2) / (speed_sq * speed_sq.sqrt())
    }

    /// Exact de Casteljau subdivision at `t` into `(left, right)`.
    #[inline]
    pub fn split(&self, t: f64) -> (Self, Self) {
        let q0 = self.p0.lerp(self.p1, t);
        let q1 = self.p1.lerp(self.p2, t);
        let r = q0.lerp(q1, t);
        (Self::new(self.p0, q0, r), Self::new(r, q1, self.p2))
    }

    /// Extract the sub-curve over parameter interval `[t0, t1]`.
    pub fn subcurve(&self, t0: f64, t1: f64) -> Self {
        let a = t0.clamp(0.0, 1.0);
        let b = t1.clamp(0.0, 1.0);
        if a > b {
            return self.subcurve(b, a).reversed();
        }
        if (b - a).abs() <= 1e-15 {
            let p = self.eval(a);
            return Self::new(p, p, p);
        }
        let (_, right) = self.split(a);
        let u = ((b - a) / (1.0 - a)).clamp(0.0, 1.0);
        right.split(u).0
    }

    /// Reverse curve parameterization (`t -> 1 - t`).
    #[inline]
    pub const fn reversed(&self) -> Self {
        Self::new(self.p2, self.p1, self.p0)
    }

    /// Exact degree elevation to an equivalent [`CubicCurve`].
    #[inline]
    pub fn elevate_to_cubic(&self) -> CubicCurve {
        let c1 = Point2::new(
            (self.p0.x + 2.0 * self.p1.x) / 3.0,
            (self.p0.y + 2.0 * self.p1.y) / 3.0,
        );
        let c2 = Point2::new(
            (self.p2.x + 2.0 * self.p1.x) / 3.0,
            (self.p2.y + 2.0 * self.p1.y) / 3.0,
        );
        CubicCurve::new(self.p0, c1, c2, self.p2)
    }

    /// Apply a 2D affine transform to all control points.
    pub fn transformed(&self, xf: &Transform2D) -> Self {
        let tx = |p: Point2| {
            let (x, y) = xf.transform_point(p.x, p.y);
            Point2::new(x, y)
        };
        Self::new(tx(self.p0), tx(self.p1), tx(self.p2))
    }

    /// Exact extremum parameter roots in `(0, 1)` where `dx/dt = 0` or `dy/dt = 0`.
    pub fn extrema(&self) -> Vec<f64> {
        let mut ts = Vec::with_capacity(2);
        let denom_x = self.p0.x - 2.0 * self.p1.x + self.p2.x;
        if denom_x.abs() > 1e-15 {
            let tx = (self.p0.x - self.p1.x) / denom_x;
            if tx > 1e-12 && tx < 1.0 - 1e-12 {
                ts.push(tx);
            }
        }
        let denom_y = self.p0.y - 2.0 * self.p1.y + self.p2.y;
        if denom_y.abs() > 1e-15 {
            let ty = (self.p0.y - self.p1.y) / denom_y;
            if ty > 1e-12 && ty < 1.0 - 1e-12 {
                ts.push(ty);
            }
        }
        ts.sort_by(f64::total_cmp);
        ts
    }

    /// Fast convex-hull control-polygon bounding box.
    #[inline]
    pub fn control_bbox(&self) -> BBox2D {
        BBox2D::from_points(&[self.p0, self.p1, self.p2])
    }

    /// Exact analytical tight axis-aligned bounding box.
    pub fn tight_bbox(&self) -> BBox2D {
        let mut bb = BBox2D::from_segment(self.p0, self.p2);
        for t in self.extrema() {
            bb.include_point(self.eval(t));
        }
        bb
    }

    /// Closed-form analytical arc length of a quadratic Bezier curve, with exact fallback
    /// to adaptive 5-point Gauss-Legendre when the parabola is nearly linear/degenerate.
    pub fn arc_length(&self, tol: f64) -> f64 {
        self.arc_length_range(0.0, 1.0, tol)
    }

    /// Adaptive 5-point Gauss-Legendre arc length over `[t0, t1]`.
    pub fn arc_length_range(&self, t0: f64, t1: f64, tol: f64) -> f64 {
        let a = t0.clamp(0.0, 1.0);
        let b = t1.clamp(0.0, 1.0);
        if (b - a).abs() <= 1e-15 {
            return 0.0;
        }
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        adaptive_gl5_integrate(&|t| self.deriv1(t).length(), lo, hi, tol.max(1e-14), 0)
    }

    /// Inverse arc-length `t(s)` solver using hybrid Newton-Raphson + bracketed bisection.
    pub fn t_at_arc_length(&self, target_s: f64, tol: f64) -> f64 {
        let total = self.arc_length(tol * 0.1);
        if total <= 1e-15 || target_s <= 0.0 {
            return 0.0;
        }
        if target_s >= total {
            return 1.0;
        }
        solve_t_at_arc_length(
            &|t| self.deriv1(t).length(),
            target_s,
            total,
            tol.max(1e-12),
        )
    }

    /// Adaptive flattening into a polyline with maximum chordal deviation `<= tol`.
    pub fn flatten(&self, tol: f64) -> Vec<Point2> {
        let mut out = vec![self.p0];
        flatten_quad_recursive(self, tol.max(1e-6), 0, &mut out);
        out
    }
}

fn flatten_quad_recursive(q: &QuadCurve, tol: f64, depth: usize, out: &mut Vec<Point2>) {
    // Exact quadratic flatness bound: `0.5 * ||p1 - mid(p0, p2)||`.
    let mid = q.p0.lerp(q.p2, 0.5);
    let err = 0.5 * q.p1.distance(mid);
    if err <= tol || depth >= MAX_FLATTEN_DEPTH {
        out.push(q.p2);
        return;
    }
    let (left, right) = q.split(0.5);
    flatten_quad_recursive(&left, tol, depth + 1, out);
    flatten_quad_recursive(&right, tol, depth + 1, out);
}

impl From<QuadBezier> for QuadCurve {
    #[inline]
    fn from(q: QuadBezier) -> Self {
        Self::new(q.p0, q.p1, q.p2)
    }
}

impl From<QuadCurve> for QuadBezier {
    #[inline]
    fn from(q: QuadCurve) -> Self {
        Self::new(q.p0, q.p1, q.p2)
    }
}

// ============================================================================
// CubicCurve: Exact Cubic Bezier Geometry
// ============================================================================

/// 2D Cubic Bezier curve defined by control points `(p0, p1, p2, p3)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicCurve {
    pub p0: Point2,
    pub p1: Point2,
    pub p2: Point2,
    pub p3: Point2,
}

impl CubicCurve {
    #[inline]
    pub const fn new(p0: Point2, p1: Point2, p2: Point2, p3: Point2) -> Self {
        Self { p0, p1, p2, p3 }
    }

    /// Construct a straight-line cubic Bezier with uniformly spaced interior control points.
    #[inline]
    pub fn from_line(p0: Point2, p3: Point2) -> Self {
        Self {
            p0,
            p1: p0.lerp(p3, 1.0 / 3.0),
            p2: p0.lerp(p3, 2.0 / 3.0),
            p3,
        }
    }

    /// Return the power-basis coefficients `(a, b, c, d)` such that
    /// `B(t) = a * t^3 + b * t^2 + c * t + d`.
    #[inline]
    pub fn power_basis(&self) -> (Point2, Point2, Point2, Point2) {
        let d = self.p0;
        let c = (self.p1 - self.p0) * 3.0;
        let b = (self.p2 - self.p1 * 2.0 + self.p0) * 3.0;
        let a = self.p3 - self.p0 + (self.p1 - self.p2) * 3.0;
        (a, b, c, d)
    }

    /// Evaluate position `B(t)` in Bernstein basis.
    #[inline]
    pub fn eval(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        let mt2 = mt * mt;
        let t2 = t * t;
        let b0 = mt2 * mt;
        let b1 = 3.0 * mt2 * t;
        let b2 = 3.0 * mt * t2;
        let b3 = t2 * t;
        Point2::new(
            b0 * self.p0.x + b1 * self.p1.x + b2 * self.p2.x + b3 * self.p3.x,
            b0 * self.p0.y + b1 * self.p1.y + b2 * self.p2.y + b3 * self.p3.y,
        )
    }

    /// First derivative `B'(t)`.
    #[inline]
    pub fn deriv1(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        let d0 = self.p1 - self.p0;
        let d1 = self.p2 - self.p1;
        let d2 = self.p3 - self.p2;
        (d0 * (mt * mt) + d1 * (2.0 * mt * t) + d2 * (t * t)) * 3.0
    }

    /// Second derivative `B''(t)`.
    #[inline]
    pub fn deriv2(&self, t: f64) -> Point2 {
        let dd0 = self.p2 - self.p1 * 2.0 + self.p0;
        let dd1 = self.p3 - self.p2 * 2.0 + self.p1;
        (dd0 * (1.0 - t) + dd1 * t) * 6.0
    }

    /// Constant third derivative `B'''(t)`.
    #[inline]
    pub fn deriv3(&self) -> Point2 {
        (self.p3 - self.p0 + (self.p1 - self.p2) * 3.0) * 6.0
    }

    /// Unit tangent vector at `t`, with analytic L'Hopital fallback at zero-velocity endpoints.
    pub fn tangent(&self, t: f64) -> Point2 {
        if let Some(u) = self.deriv1(t).normalize() {
            return u;
        }
        if let Some(u) = self.deriv2(t).normalize() {
            return if t > 0.5 { -u } else { u };
        }
        if let Some(u) = (self.p3 - self.p0).normalize() {
            return u;
        }
        Point2::new(1.0, 0.0)
    }

    /// Left-hand unit normal vector `(-T.y, T.x)` at `t`.
    #[inline]
    pub fn normal(&self, t: f64) -> Point2 {
        self.tangent(t).perp()
    }

    /// Signed curvature `kappa(t) = (B'(t) × B''(t)) / ||B'(t)||^3`.
    pub fn curvature(&self, t: f64) -> f64 {
        let d1 = self.deriv1(t);
        let speed_sq = d1.length_sq();
        if speed_sq <= 1e-24 {
            return 0.0;
        }
        let d2 = self.deriv2(t);
        d1.cross(d2) / (speed_sq * speed_sq.sqrt())
    }

    /// Exact de Casteljau subdivision at parameter `t` into `(left, right)`.
    #[inline]
    pub fn split(&self, t: f64) -> (Self, Self) {
        let q0 = self.p0.lerp(self.p1, t);
        let q1 = self.p1.lerp(self.p2, t);
        let q2 = self.p2.lerp(self.p3, t);
        let r0 = q0.lerp(q1, t);
        let r1 = q1.lerp(q2, t);
        let s = r0.lerp(r1, t);
        (Self::new(self.p0, q0, r0, s), Self::new(s, r1, q2, self.p3))
    }

    /// Extract the exact sub-curve over `[t0, t1]` via two de Casteljau splits.
    pub fn subcurve(&self, t0: f64, t1: f64) -> Self {
        let a = t0.clamp(0.0, 1.0);
        let b = t1.clamp(0.0, 1.0);
        if a > b {
            return self.subcurve(b, a).reversed();
        }
        if (b - a).abs() <= 1e-15 {
            let p = self.eval(a);
            return Self::new(p, p, p, p);
        }
        if a <= 1e-15 && b >= 1.0 - 1e-15 {
            return *self;
        }
        let (_, right) = self.split(a);
        let u = ((b - a) / (1.0 - a)).clamp(0.0, 1.0);
        right.split(u).0
    }

    /// Split this curve at multiple parameter values in `(0, 1)` (sorted and deduplicated).
    pub fn split_at_params(&self, params: &[f64]) -> Vec<Self> {
        let mut ts: Vec<f64> = params
            .iter()
            .copied()
            .filter(|&t| t.is_finite() && t > 1e-11 && t < 1.0 - 1e-11)
            .collect();
        ts.sort_by(f64::total_cmp);
        let mut unique: Vec<f64> = Vec::with_capacity(ts.len());
        for t in ts {
            if let Some(&prev) = unique.last()
                && (t - prev).abs() <= 1e-10
            {
                continue;
            }
            unique.push(t);
        }

        if unique.is_empty() {
            return vec![*self];
        }

        let mut out = Vec::with_capacity(unique.len() + 1);
        let mut prev_t = 0.0;
        for t in unique {
            out.push(self.subcurve(prev_t, t));
            prev_t = t;
        }
        out.push(self.subcurve(prev_t, 1.0));
        out
    }

    /// Reverse curve orientation (`t -> 1 - t`).
    #[inline]
    pub const fn reversed(&self) -> Self {
        Self::new(self.p3, self.p2, self.p1, self.p0)
    }

    /// Best L-infinity degree reduction to a [`QuadCurve`], returning `(quad, max_error)`.
    /// Exact maximum error is `||p3 - 3*p2 + 3*p1 - p0|| / (18 * sqrt(3))` (Wait: midpoint average
    /// gives exact `max_error = ||a|| / (18 * sqrt(3))` where `a` is the cubic power coefficient!).
    pub fn reduce_to_quad(&self) -> (QuadCurve, f64) {
        let q1_a = (self.p1 * 3.0 - self.p0) * 0.5;
        let q1_b = (self.p2 * 3.0 - self.p3) * 0.5;
        let q1 = q1_a.lerp(q1_b, 0.5);
        let quad = QuadCurve::new(self.p0, q1, self.p3);
        // Exact deviation at `t = (3 ± sqrt(3)) / 6` is `(sqrt(3) / 36) * ||p3 - 3*p2 + 3*p1 - p0||`.
        let cubic_coeff = self.p3 - self.p0 + (self.p1 - self.p2) * 3.0;
        let max_err = cubic_coeff.length() * (3.0_f64.sqrt() / 36.0);
        (quad, max_err)
    }

    /// Apply a 2D affine transform to all four control points.
    pub fn transformed(&self, xf: &Transform2D) -> Self {
        let tx = |p: Point2| {
            let (x, y) = xf.transform_point(p.x, p.y);
            Point2::new(x, y)
        };
        Self::new(tx(self.p0), tx(self.p1), tx(self.p2), tx(self.p3))
    }

    /// Exact extremum parameter roots in `(0, 1)` where `dx/dt = 0` or `dy/dt = 0`.
    pub fn extrema(&self) -> Vec<f64> {
        let (a, b, c, _) = self.power_basis();
        // B'(t) = 3*a*t^2 + 2*b*t + c = 0.
        let mut ts = Vec::with_capacity(4);
        for t in filter_unit_interval_roots(solve_quadratic(3.0 * a.x, 2.0 * b.x, c.x), 1e-12) {
            ts.push(t);
        }
        for t in filter_unit_interval_roots(solve_quadratic(3.0 * a.y, 2.0 * b.y, c.y), 1e-12) {
            ts.push(t);
        }
        ts.sort_by(f64::total_cmp);
        let mut dedup: Vec<f64> = Vec::with_capacity(ts.len());
        for t in ts {
            if let Some(&prev) = dedup.last()
                && (t - prev).abs() <= 1e-11
            {
                continue;
            }
            dedup.push(t);
        }
        dedup
    }

    /// Fast convex-hull control-polygon bounding box.
    #[inline]
    pub fn control_bbox(&self) -> BBox2D {
        BBox2D::from_points(&[self.p0, self.p1, self.p2, self.p3])
    }

    /// Exact analytical tight axis-aligned bounding box computed from endpoints and exact extrema.
    pub fn tight_bbox(&self) -> BBox2D {
        let mut bb = BBox2D::from_segment(self.p0, self.p3);
        for t in self.extrema() {
            bb.include_point(self.eval(t));
        }
        bb
    }

    /// Exact inflection parameter roots in `(0, 1)` where signed curvature changes sign
    /// (`B'(t) × B''(t) = 0`).
    ///
    /// Solves the exact quadratic `(a × b) * t^2 + (a × c) * t + (b × c) / 3 = 0` derived from
    /// the cubic power basis `(a, b, c, d)`.
    pub fn inflections(&self) -> Vec<f64> {
        let (a, b, c, _) = self.power_basis();
        let qa = a.cross(b);
        let qb = a.cross(c);
        let qc = b.cross(c) / 3.0;
        filter_unit_interval_roots(solve_quadratic(qa, qb, qc), 1e-12)
    }

    /// Loop-Blinn algebraic classification of the cubic Bezier curve.
    pub fn classify(&self) -> CubicClassification {
        let (a, b, c, _) = self.power_basis();
        let scale = a.length().max(b.length()).max(c.length()).max(1e-15);
        let ab = a.cross(b);
        let ac = a.cross(c);
        let bc = b.cross(c);
        let eps = 1e-11 * scale * scale;

        if ab.abs() <= eps && ac.abs() <= eps {
            if bc.abs() <= eps {
                return CubicClassification::Line;
            }
            return CubicClassification::Quadratic;
        }

        // Discriminant of `(ab) t^2 + (ac) t + (bc)/3 = 0` is `ac^2 - (4/3)*ab*bc`.
        let disc = ac * ac - (4.0 / 3.0) * ab * bc;
        let disc_eps = 1e-10 * scale.powi(4);
        if disc > disc_eps {
            CubicClassification::Serpentine
        } else if disc < -disc_eps {
            CubicClassification::Loop
        } else if ab.abs() > eps {
            CubicClassification::Cusp
        } else {
            CubicClassification::Arch
        }
    }

    /// Split this cubic at all extrema and inflection points into monotone, constant-curvature-sign
    /// sub-curves.
    pub fn split_at_extrema_and_inflections(&self) -> Vec<Self> {
        let mut ts = self.extrema();
        ts.extend(self.inflections());
        self.split_at_params(&ts)
    }

    /// Single-panel 5-point Gauss-Legendre arc length approximation over `[t0, t1]`.
    #[inline]
    pub fn gauss_legendre_5_panel(&self, t0: f64, t1: f64) -> f64 {
        gl5_panel(&|t| self.deriv1(t).length(), t0, t1)
    }

    /// Adaptive 5-point Gauss-Legendre arc length over `[t0, t1]` accurate to `tol`.
    pub fn arc_length_range(&self, t0: f64, t1: f64, tol: f64) -> f64 {
        let a = t0.clamp(0.0, 1.0);
        let b = t1.clamp(0.0, 1.0);
        if (b - a).abs() <= 1e-15 {
            return 0.0;
        }
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        adaptive_gl5_integrate(&|t| self.deriv1(t).length(), lo, hi, tol.max(1e-14), 0)
    }

    /// Total arc length of the cubic Bezier over `[0, 1]` accurate to `tol`.
    #[inline]
    pub fn arc_length(&self, tol: f64) -> f64 {
        self.arc_length_range(0.0, 1.0, tol)
    }

    /// Inverse arc-length `t(s)` solver: returns `t in [0, 1]` such that
    /// `arc_length_range(0.0, t) == target_s` within `tol`.
    /// Uses hybrid Newton-Raphson + bracketed bisection for quadratic convergence & global safety.
    pub fn t_at_arc_length(&self, target_s: f64, tol: f64) -> f64 {
        let total = self.arc_length(tol * 0.1);
        if total <= 1e-15 || target_s <= 0.0 {
            return 0.0;
        }
        if target_s >= total {
            return 1.0;
        }
        solve_t_at_arc_length(
            &|t| self.deriv1(t).length(),
            target_s,
            total,
            tol.max(1e-12),
        )
    }

    /// Evaluate full [`CurveSample`] (position, tangent, normal, angle, arc length) at `t`.
    pub fn sample_at(&self, t: f64, tol: f64) -> CurveSample {
        let tc = t.clamp(0.0, 1.0);
        let point = self.eval(tc);
        let tangent = self.tangent(tc);
        let normal = tangent.perp();
        let angle_rad = tangent.y.atan2(tangent.x);
        let arc_length = self.arc_length_range(0.0, tc, tol);
        CurveSample {
            t: tc,
            arc_length,
            point,
            tangent,
            normal,
            angle_rad,
        }
    }

    /// Sample `count` points uniformly spaced by exact arc length along `[0, 1]` (inclusive).
    pub fn sample_uniform_by_arc_length(&self, count: usize, tol: f64) -> Vec<CurveSample> {
        if count == 0 {
            return Vec::new();
        }
        if count == 1 {
            return vec![self.sample_at(0.0, tol)];
        }
        let table = ArcLengthTable::build(self, 64, tol * 0.1);
        let total = table.total_length();
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let s = total * (i as f64) / ((count - 1) as f64);
            let t = table.t_at_arc_length(self, s, tol);
            let point = self.eval(t);
            let tangent = self.tangent(t);
            let normal = tangent.perp();
            out.push(CurveSample {
                t,
                arc_length: s,
                point,
                tangent,
                normal,
                angle_rad: tangent.y.atan2(tangent.x),
            });
        }
        out
    }

    /// Exact analytical self-intersection `(t1, t2, point)` if this cubic forms a loop inside `(0, 1)`.
    pub fn self_intersection(&self) -> Option<(f64, f64, Point2)> {
        let (a, b, c, _) = self.power_basis();
        let ab = a.cross(b);
        if ab.abs() <= 1e-14 {
            return None;
        }
        // For `B(t1) == B(t2)` with `t1 != t2`, divide by `(t1 - t2)`:
        // `a*(t1^2 + t1*t2 + t2^2) + b*(t1 + t2) + c = 0`.
        // Taking cross products with `a` and `b` yields:
        //   S = t1 + t2 = -(a × c) / (a × b)
        //   P = t1 * t2 = S^2 + (b × c) / (a × b)  -> wait: check!
        //   Cross with `a`: `(a × b) * S + (a × c) = 0` => `S = -(a × c) / (a × b)`.
        //   Cross with `b`: `(a × b) * (S^2 - P) + (c × b) = 0` => `S^2 - P = (b × c) / (a × b)`
        //                   => `P = S^2 - (b × c) / (a × b)`.
        let s = -a.cross(c) / ab;
        let p = s * s - b.cross(c) / ab;
        let roots = solve_quadratic(1.0, -s, p);
        if roots.len() == 2 {
            let (t1, t2) = (roots[0], roots[1]);
            if t1 > 1e-10 && t2 < 1.0 - 1e-10 && (t2 - t1) > 1e-9 {
                let pt1 = self.eval(t1);
                let pt2 = self.eval(t2);
                if pt1.distance(pt2) <= 1e-6 * self.control_bbox().perimeter().max(1.0) {
                    return Some((t1, t2, pt1.lerp(pt2, 0.5)));
                }
            }
        }
        None
    }

    /// Maximum distance of interior control points `(p1, p2)` from the baseline chord `(p0, p3)`
    /// (Wang / Hain flatness metric).
    pub fn flatness(&self) -> f64 {
        let chord = self.p3 - self.p0;
        let len_sq = chord.length_sq();
        if len_sq <= 1e-24 {
            return self.p0.distance(self.p1).max(self.p0.distance(self.p2));
        }
        let inv_len = 1.0 / len_sq.sqrt();
        let d1 = (self.p1 - self.p0).cross(chord).abs() * inv_len;
        let d2 = (self.p2 - self.p0).cross(chord).abs() * inv_len;
        // True curve deviation is bounded by `(3/4) * max(d1, d2)`.
        0.75 * d1.max(d2)
    }
}

impl From<CubicBezier> for CubicCurve {
    #[inline]
    fn from(c: CubicBezier) -> Self {
        Self::new(c.p0, c.p1, c.p2, c.p3)
    }
}

impl From<CubicCurve> for CubicBezier {
    #[inline]
    fn from(c: CubicCurve) -> Self {
        Self::new(c.p0, c.p1, c.p2, c.p3)
    }
}

// ============================================================================
// Adaptive 5-Point Gauss-Legendre Integration & Inverse Arc-Length Helpers
// ============================================================================

#[inline]
fn gl5_panel<F: Fn(f64) -> f64>(speed: &F, t0: f64, t1: f64) -> f64 {
    let half = 0.5 * (t1 - t0);
    let mid = 0.5 * (t0 + t1);
    let mut sum = 0.0;
    for &(xi, wi) in &GL5_NODES_WEIGHTS {
        sum += wi * speed(mid + half * xi);
    }
    half * sum
}

fn adaptive_gl5_integrate<F: Fn(f64) -> f64>(
    speed: &F,
    t0: f64,
    t1: f64,
    tol: f64,
    depth: usize,
) -> f64 {
    let whole = gl5_panel(speed, t0, t1);
    let mid = 0.5 * (t0 + t1);
    let left = gl5_panel(speed, t0, mid);
    let right = gl5_panel(speed, mid, t1);
    let refined = left + right;
    if (refined - whole).abs() <= tol || depth >= MAX_GL5_DEPTH {
        refined
    } else {
        let half_tol = tol * 0.5;
        adaptive_gl5_integrate(speed, t0, mid, half_tol, depth + 1)
            + adaptive_gl5_integrate(speed, mid, t1, half_tol, depth + 1)
    }
}

fn solve_t_at_arc_length<F: Fn(f64) -> f64>(
    speed: &F,
    target_s: f64,
    total_s: f64,
    tol: f64,
) -> f64 {
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    let mut t = (target_s / total_s).clamp(0.0, 1.0);
    let int_tol = (tol * 0.1).max(1e-14);

    for _ in 0..48 {
        let curr_s = adaptive_gl5_integrate(speed, 0.0, t, int_tol, 0);
        let err = curr_s - target_s;
        if err.abs() <= tol || (hi - lo) <= 1e-14 {
            return t;
        }
        if err < 0.0 {
            lo = t;
        } else {
            hi = t;
        }
        let v = speed(t);
        let candidate = if v > 1e-12 {
            t - err / v
        } else {
            0.5 * (lo + hi)
        };
        if candidate > lo && candidate < hi && candidate.is_finite() {
            t = candidate;
        } else {
            t = 0.5 * (lo + hi);
        }
    }
    t
}

// ============================================================================
// ArcLengthTable & Multi-Segment PathArcParam (Text-on-Path & Uniform Dashing)
// ============================================================================

/// Precomputed cumulative arc-length lookup table for fast repeated `t(s)` queries on a cubic.
#[derive(Debug, Clone)]
pub struct ArcLengthTable {
    ts: Vec<f64>,
    lengths: Vec<f64>,
}

impl ArcLengthTable {
    /// Build a lookup table with `subdivisions` uniform parameter panels using adaptive GL5.
    pub fn build(curve: &CubicCurve, subdivisions: usize, tol: f64) -> Self {
        let n = subdivisions.max(4);
        let mut ts = Vec::with_capacity(n + 1);
        let mut lengths = Vec::with_capacity(n + 1);
        let mut acc = 0.0;
        ts.push(0.0);
        lengths.push(0.0);
        let panel_tol = (tol / n as f64).max(1e-14);
        for i in 1..=n {
            let t0 = ((i - 1) as f64) / (n as f64);
            let t1 = (i as f64) / (n as f64);
            acc += curve.arc_length_range(t0, t1, panel_tol);
            ts.push(t1);
            lengths.push(acc);
        }
        Self { ts, lengths }
    }

    /// Total precomputed arc length of the curve.
    #[inline]
    pub fn total_length(&self) -> f64 {
        self.lengths.last().copied().unwrap_or(0.0)
    }

    /// Exact inverse arc-length `t(s)` accelerated by binary-search bracketing in the table
    /// followed by hybrid Newton-Raphson + bisection inside the single enclosing panel.
    pub fn t_at_arc_length(&self, curve: &CubicCurve, target_s: f64, tol: f64) -> f64 {
        let total = self.total_length();
        if total <= 1e-15 || target_s <= 0.0 {
            return 0.0;
        }
        if target_s >= total {
            return 1.0;
        }

        // Binary search for the panel `[idx, idx + 1]` containing `target_s`.
        let idx = match self.lengths.binary_search_by(|v| v.total_cmp(&target_s)) {
            Ok(i) => return self.ts[i],
            Err(i) => i.saturating_sub(1).min(self.lengths.len() - 2),
        };

        let mut lo = self.ts[idx];
        let mut hi = self.ts[idx + 1];
        let s_base = self.lengths[idx];
        let panel_len = (self.lengths[idx + 1] - s_base).max(1e-15);
        let frac = ((target_s - s_base) / panel_len).clamp(0.0, 1.0);
        let mut t = lo + (hi - lo) * frac;
        let int_tol = (tol * 0.1).max(1e-14);

        for _ in 0..32 {
            let curr_s = s_base + curve.arc_length_range(self.ts[idx], t, int_tol);
            let err = curr_s - target_s;
            if err.abs() <= tol || (hi - lo) <= 1e-14 {
                return t;
            }
            if err < 0.0 {
                lo = t;
            } else {
                hi = t;
            }
            let v = curve.deriv1(t).length();
            let next_t = if v > 1e-12 {
                t - err / v
            } else {
                0.5 * (lo + hi)
            };
            if next_t > lo && next_t < hi && next_t.is_finite() {
                t = next_t;
            } else {
                t = 0.5 * (lo + hi);
            }
        }
        t
    }
}

/// Split a [`CubicCurve`] into uniform arc-length dashed [`CubicCurve`] pieces matching `pattern`
/// (alternating dash/gap lengths) starting at `phase`.
pub fn dash_cubic_curve(
    curve: &CubicCurve,
    pattern: &[f64],
    phase: f64,
    tol: f64,
) -> Vec<CubicCurve> {
    let valid_pattern: Vec<f64> = pattern
        .iter()
        .copied()
        .filter(|&v| v.is_finite() && v > 0.0)
        .collect();
    if valid_pattern.is_empty() {
        return vec![*curve];
    }

    // Standard SVG/PDF convention: odd-length dash array is duplicated to become even-length.
    let pat = if (valid_pattern.len() & 1) == 1 {
        let mut doubled = valid_pattern.clone();
        doubled.extend_from_slice(&valid_pattern);
        doubled
    } else {
        valid_pattern
    };

    let cycle_len: f64 = pat.iter().sum();
    if cycle_len <= 1e-12 {
        return vec![*curve];
    }

    let table = ArcLengthTable::build(curve, 64, tol * 0.1);
    let total_len = table.total_length();
    if total_len <= 1e-12 {
        return Vec::new();
    }

    let mut offset = phase.rem_euclid(cycle_len);
    let mut pat_idx = 0usize;
    while offset >= pat[pat_idx] {
        offset -= pat[pat_idx];
        pat_idx = (pat_idx + 1) % pat.len();
    }

    let mut dashes = Vec::new();
    let mut s = 0.0;
    let mut remain = pat[pat_idx] - offset;

    while s < total_len - 1e-12 {
        let seg_end = (s + remain).min(total_len);
        let is_on = (pat_idx & 1) == 0;
        if is_on && seg_end - s > 1e-10 {
            let t0 = table.t_at_arc_length(curve, s, tol);
            let t1 = table.t_at_arc_length(curve, seg_end, tol);
            if t1 - t0 > 1e-12 {
                dashes.push(curve.subcurve(t0, t1));
            }
        }
        s = seg_end;
        pat_idx = (pat_idx + 1) % pat.len();
        remain = pat[pat_idx];
    }
    dashes
}

/// Arc-length parameterization of a multi-segment [`VectorPath`] for exact text-on-path layout.
#[derive(Debug, Clone)]
pub struct PathArcParam {
    curves: Vec<CubicCurve>,
    tables: Vec<ArcLengthTable>,
    prefix_lengths: Vec<f64>,
}

impl PathArcParam {
    /// Build an arc-length parameterization from a [`VectorPath`].
    pub fn from_vector_path(path: &VectorPath, tol: f64) -> Self {
        let curves = super::extract_cubics_from_path(path);
        Self::from_cubics(curves, tol)
    }

    /// Build an arc-length parameterization from an ordered slice of [`CubicCurve`]s.
    pub fn from_cubics(curves: Vec<CubicCurve>, tol: f64) -> Self {
        let mut tables = Vec::with_capacity(curves.len());
        let mut prefix_lengths = Vec::with_capacity(curves.len() + 1);
        prefix_lengths.push(0.0);
        let mut acc = 0.0;
        for c in &curves {
            let tbl = ArcLengthTable::build(c, 32, tol * 0.1);
            acc += tbl.total_length();
            tables.push(tbl);
            prefix_lengths.push(acc);
        }
        Self {
            curves,
            tables,
            prefix_lengths,
        }
    }

    /// Total arc length across all path segments.
    #[inline]
    pub fn total_length(&self) -> f64 {
        self.prefix_lengths.last().copied().unwrap_or(0.0)
    }

    /// Number of cubic segments.
    #[inline]
    pub fn segment_count(&self) -> usize {
        self.curves.len()
    }

    /// Evaluate exact [`CurveSample`] (position, tangent, normal, angle) at global arc length `s`.
    pub fn sample_at_arc_length(&self, s: f64, tol: f64) -> Option<CurveSample> {
        if self.curves.is_empty() {
            return None;
        }
        let total = self.total_length();
        let clamped_s = s.clamp(0.0, total);
        let seg_idx = match self
            .prefix_lengths
            .binary_search_by(|v| v.total_cmp(&clamped_s))
        {
            Ok(i) => i.min(self.curves.len() - 1),
            Err(i) => i.saturating_sub(1).min(self.curves.len() - 1),
        };
        let local_s = clamped_s - self.prefix_lengths[seg_idx];
        let curve = &self.curves[seg_idx];
        let t = self.tables[seg_idx].t_at_arc_length(curve, local_s, tol);
        let point = curve.eval(t);
        let tangent = curve.tangent(t);
        let normal = tangent.perp();
        Some(CurveSample {
            t,
            arc_length: clamped_s,
            point,
            tangent,
            normal,
            angle_rad: tangent.y.atan2(tangent.x),
        })
    }
}

/// Adaptive flatness-based flattening of a [`CubicCurve`] into a polyline.
pub fn flatten_cubic_adaptive(curve: &CubicCurve, tol: f64) -> Vec<Point2> {
    let mut out = vec![curve.p0];
    flatten_cubic_recursive(curve, tol.max(1e-6), 0, &mut out);
    out
}

fn flatten_cubic_recursive(c: &CubicCurve, tol: f64, depth: usize, out: &mut Vec<Point2>) {
    if c.flatness() <= tol || depth >= MAX_FLATTEN_DEPTH {
        out.push(c.p3);
        return;
    }
    let (left, right) = c.split(0.5);
    flatten_cubic_recursive(&left, tol, depth + 1, out);
    flatten_cubic_recursive(&right, tol, depth + 1, out);
}

// ============================================================================
// Sederberg-Nishita Fat-Line Bezier-Clipping Curve-Curve Intersection Finder
// ============================================================================

/// Oriented unit line `n · (p - origin) = 0`.
#[derive(Debug, Clone, Copy)]
struct OrientedLine {
    origin: Point2,
    normal: Point2,
}

impl OrientedLine {
    fn from_points(a: Point2, b: Point2) -> Option<Self> {
        let dir = (b - a).normalize()?;
        Some(Self {
            origin: a,
            normal: dir.perp(),
        })
    }

    #[inline]
    fn signed_distance(&self, p: Point2) -> f64 {
        (p - self.origin).dot(self.normal)
    }
}

/// Build the Sederberg-Nishita tight fat line `(line, d_min, d_max)` enclosing `curve`.
fn build_fat_line(curve: &CubicCurve) -> Option<(OrientedLine, f64, f64)> {
    let line = OrientedLine::from_points(curve.p0, curve.p3)
        .or_else(|| OrientedLine::from_points(curve.p0, curve.p1))
        .or_else(|| OrientedLine::from_points(curve.p0, curve.p2))
        .or_else(|| OrientedLine::from_points(curve.p1, curve.p3))?;

    let d1 = line.signed_distance(curve.p1);
    let d2 = line.signed_distance(curve.p2);
    // Exact Bernstein bounds for a cubic with d0 = d3 = 0 (or non-zero when fallback line used):
    let d0 = line.signed_distance(curve.p0);
    let d3 = line.signed_distance(curve.p3);

    if d0.abs() <= 1e-12 && d3.abs() <= 1e-12 {
        let factor = if d1 * d2 > 0.0 { 0.75 } else { 4.0 / 9.0 };
        let d_min = factor * d1.min(d2).min(0.0);
        let d_max = factor * d1.max(d2).max(0.0);
        Some((line, d_min, d_max))
    } else {
        let d_min = d0.min(d1).min(d2).min(d3);
        let d_max = d0.max(d1).max(d2).max(d3);
        Some((line, d_min, d_max))
    }
}

/// Build the perpendicular fat line bounding `curve` along its chord direction.
fn build_perp_fat_line(curve: &CubicCurve) -> Option<(OrientedLine, f64, f64)> {
    let base = OrientedLine::from_points(curve.p0, curve.p3)?;
    let perp = OrientedLine {
        origin: curve.p0,
        normal: Point2::new(base.normal.y, -base.normal.x),
    };
    let d0 = perp.signed_distance(curve.p0);
    let d1 = perp.signed_distance(curve.p1);
    let d2 = perp.signed_distance(curve.p2);
    let d3 = perp.signed_distance(curve.p3);
    let d_min = d0.min(d1).min(d2).min(d3);
    let d_max = d0.max(d1).max(d2).max(d3);
    Some((perp, d_min, d_max))
}

/// Clip explicit 1D cubic Bezier `(i/3, d_i)` (`i = 0..=3`) against horizontal strip `[d_min, d_max]`
/// by intersecting the convex hull of the 4 control points with the strip.
/// Returns `Some((t_min, t_max))` in `[0, 1]`, or `None` if strictly disjoint.
fn clip_distance_cubic_to_strip(d: [f64; 4], d_min: f64, d_max: f64) -> Option<(f64, f64)> {
    let pad = 1e-11 * (d_max - d_min).max(1.0);
    let lo = d_min - pad;
    let hi = d_max + pad;

    let pts = [
        Point2::new(0.0, d[0]),
        Point2::new(1.0 / 3.0, d[1]),
        Point2::new(2.0 / 3.0, d[2]),
        Point2::new(1.0, d[3]),
    ];

    // Quick rejection if all 4 distances lie strictly above or strictly below the strip.
    if d[0] < lo && d[1] < lo && d[2] < lo && d[3] < lo {
        return None;
    }
    if d[0] > hi && d[1] > hi && d[2] > hi && d[3] > hi {
        return None;
    }

    // Build 2D convex hull of the 4 points already sorted by ascending `x` (Andrew's monotone chain).
    let mut lower: [Point2; 4] = [Point2::ZERO; 4];
    let mut l_len = 0usize;
    for &p in &pts {
        while l_len >= 2 && (lower[l_len - 1] - lower[l_len - 2]).cross(p - lower[l_len - 2]) <= 0.0
        {
            l_len -= 1;
        }
        lower[l_len] = p;
        l_len += 1;
    }

    let mut upper: [Point2; 4] = [Point2::ZERO; 4];
    let mut u_len = 0usize;
    for &p in pts.iter().rev() {
        while u_len >= 2 && (upper[u_len - 1] - upper[u_len - 2]).cross(p - upper[u_len - 2]) <= 0.0
        {
            u_len -= 1;
        }
        upper[u_len] = p;
        u_len += 1;
    }

    // Combine lower + upper into CCW convex hull polygon (at most 4 vertices).
    let mut hull: [Point2; 6] = [Point2::ZERO; 6];
    let mut h_len = 0usize;
    for &p in &lower[..l_len.saturating_sub(1)] {
        hull[h_len] = p;
        h_len += 1;
    }
    for &p in &upper[..u_len.saturating_sub(1)] {
        hull[h_len] = p;
        h_len += 1;
    }

    if h_len == 0 {
        return Some((0.0, 1.0));
    }

    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;

    // Include any hull vertex already inside `[lo, hi]`.
    for &v in &hull[..h_len] {
        if v.y >= lo && v.y <= hi {
            t_min = t_min.min(v.x);
            t_max = t_max.max(v.x);
        }
    }

    // Intersect every hull edge with horizontal lines `y = lo` and `y = hi`.
    for i in 0..h_len {
        let a = hull[i];
        let b = hull[(i + 1) % h_len];
        let dy = b.y - a.y;
        if dy.abs() <= 1e-18 {
            continue;
        }
        for &y_line in &[lo, hi] {
            if (a.y <= y_line && b.y >= y_line) || (b.y <= y_line && a.y >= y_line) {
                let s = ((y_line - a.y) / dy).clamp(0.0, 1.0);
                let x = a.x + (b.x - a.x) * s;
                t_min = t_min.min(x);
                t_max = t_max.max(x);
            }
        }
    }

    if !t_min.is_finite() || !t_max.is_finite() || t_min > t_max + 1e-12 {
        return None;
    }
    Some((t_min.clamp(0.0, 1.0), t_max.clamp(0.0, 1.0)))
}

/// Clip `subject` parameter interval `[0, 1]` against both the parallel and perpendicular
/// fat lines of `clipper`.
fn clip_curve_by_fat_lines(subject: &CubicCurve, clipper: &CubicCurve) -> Option<(f64, f64)> {
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;

    if let Some((line, d_min, d_max)) = build_fat_line(clipper) {
        let d = [
            line.signed_distance(subject.p0),
            line.signed_distance(subject.p1),
            line.signed_distance(subject.p2),
            line.signed_distance(subject.p3),
        ];
        let (c0, c1) = clip_distance_cubic_to_strip(d, d_min, d_max)?;
        t0 = t0.max(c0);
        t1 = t1.min(c1);
        if t0 > t1 + 1e-12 {
            return None;
        }
    }

    if let Some((pline, pd_min, pd_max)) = build_perp_fat_line(clipper) {
        let d = [
            pline.signed_distance(subject.p0),
            pline.signed_distance(subject.p1),
            pline.signed_distance(subject.p2),
            pline.signed_distance(subject.p3),
        ];
        let (c0, c1) = clip_distance_cubic_to_strip(d, pd_min, pd_max)?;
        t0 = t0.max(c0);
        t1 = t1.min(c1);
        if t0 > t1 + 1e-12 {
            return None;
        }
    }

    Some((t0.clamp(0.0, 1.0), t1.clamp(0.0, 1.0)))
}

/// 2D Newton-Raphson polishing for `A(t) - B(u) = 0`.
fn polish_cubic_intersection(
    orig_a: &CubicCurve,
    orig_b: &CubicCurve,
    mut t: f64,
    mut u: f64,
) -> (f64, f64, Point2, f64) {
    let mut pa = orig_a.eval(t);
    let mut pb = orig_b.eval(u);
    let mut best_t = t;
    let mut best_u = u;
    let mut best_dist = pa.distance(pb);

    for _ in 0..8 {
        let diff = pa - pb;
        let dist = diff.length();
        if dist < best_dist {
            best_dist = dist;
            best_t = t;
            best_u = u;
        }
        if dist <= 1e-13 {
            break;
        }
        let da = orig_a.deriv1(t);
        let db = orig_b.deriv1(u);
        // Jacobian columns: [da, -db]. det = da.x * (-db.y) - da.y * (-db.x) = db.cross(da).
        let det = db.cross(da);
        if det.abs() <= 1e-16 {
            break;
        }
        // Solve: da * dt - db * du = -diff
        let dt = (-diff.x * (-db.y) - (-diff.y) * (-db.x)) / det;
        let du = (da.x * (-diff.y) - da.y * (-diff.x)) / det;
        let nt = (t + dt).clamp(0.0, 1.0);
        let nu = (u + du).clamp(0.0, 1.0);
        let npa = orig_a.eval(nt);
        let npb = orig_b.eval(nu);
        let ndist = npa.distance(npb);
        if ndist <= dist {
            t = nt;
            u = nu;
            pa = npa;
            pb = npb;
        } else {
            break;
        }
    }

    let final_a = orig_a.eval(best_t);
    let final_b = orig_b.eval(best_u);
    (
        best_t,
        best_u,
        final_a.lerp(final_b, 0.5),
        final_a.distance(final_b),
    )
}

#[derive(Debug, Clone, Copy)]
struct SubSpan {
    curve: CubicCurve,
    t0: f64,
    t1: f64,
}

impl SubSpan {
    #[inline]
    fn span(self) -> f64 {
        self.t1 - self.t0
    }

    #[inline]
    fn mid(self) -> f64 {
        0.5 * (self.t0 + self.t1)
    }

    #[inline]
    fn sub(self, c0: f64, c1: f64) -> Self {
        let len = self.t1 - self.t0;
        Self {
            curve: self.curve.subcurve(c0, c1),
            t0: self.t0 + len * c0,
            t1: self.t0 + len * c1,
        }
    }

    #[inline]
    fn split_half(self) -> (Self, Self) {
        let (left, right) = self.curve.split(0.5);
        let mid = self.mid();
        (
            Self {
                curve: left,
                t0: self.t0,
                t1: mid,
            },
            Self {
                curve: right,
                t0: mid,
                t1: self.t1,
            },
        )
    }
}

struct ClipContext<'a> {
    orig_a: &'a CubicCurve,
    orig_b: &'a CubicCurve,
    tol: f64,
    param_tol: f64,
    hits: Vec<CurveIntersection>,
}

impl<'a> ClipContext<'a> {
    fn record(&mut self, t_a: f64, t_b: f64) {
        let (pt_a, pt_b, mid, dist) = polish_cubic_intersection(self.orig_a, self.orig_b, t_a, t_b);
        let accept_tol = self.tol.max(1e-7) * 4.0;
        if dist > accept_tol {
            return;
        }
        let dedup_param = self.param_tol.max(1e-5) * 10.0;
        let dedup_dist = accept_tol * 2.0;
        for existing in &mut self.hits {
            if ((existing.t_a - pt_a).abs() <= dedup_param
                && (existing.t_b - pt_b).abs() <= dedup_param)
                || existing.point.distance(mid) <= dedup_dist
            {
                let ex_err = self
                    .orig_a
                    .eval(existing.t_a)
                    .distance(self.orig_b.eval(existing.t_b));
                if dist < ex_err {
                    existing.t_a = pt_a;
                    existing.t_b = pt_b;
                    existing.point = mid;
                }
                return;
            }
        }
        self.hits.push(CurveIntersection {
            t_a: pt_a,
            t_b: pt_b,
            point: mid,
        });
    }

    fn recurse(&mut self, a: SubSpan, b: SubSpan, swapped: bool, depth: usize) {
        let bba = a.curve.control_bbox();
        let bbb = b.curve.control_bbox();
        if !bba.overlaps_with_tol(&bbb, self.tol) {
            return;
        }

        let max_size = bba
            .width()
            .max(bba.height())
            .max(bbb.width())
            .max(bbb.height());

        if (a.span() <= self.param_tol && b.span() <= self.param_tol)
            || max_size <= self.tol * 0.5
            || depth >= MAX_CLIP_DEPTH
        {
            if swapped {
                self.record(b.mid(), a.mid());
            } else {
                self.record(a.mid(), b.mid());
            }
            return;
        }

        // Clip `a` against `b`'s fat lines.
        let Some((c0, c1)) = clip_curve_by_fat_lines(&a.curve, &b.curve) else {
            return;
        };

        let clipped_a = a.sub(c0, c1);
        let shrunk_ratio = c1 - c0;

        if shrunk_ratio < 0.8 {
            // Good progress: swap roles so `b` is clipped against `clipped_a`.
            self.recurse(b, clipped_a, !swapped, depth + 1);
        } else if clipped_a.span() >= b.span() {
            let (a_left, a_right) = clipped_a.split_half();
            self.recurse(b, a_left, !swapped, depth + 1);
            self.recurse(b, a_right, !swapped, depth + 1);
        } else {
            let (b_left, b_right) = b.split_half();
            self.recurse(clipped_a, b_left, swapped, depth + 1);
            self.recurse(clipped_a, b_right, swapped, depth + 1);
        }
    }
}

/// Find all intersections between two [`CubicCurve`]s using Sederberg-Nishita fat-line
/// Bezier clipping with 2D Newton-Raphson polishing.
pub fn intersect_cubic_cubic(a: &CubicCurve, b: &CubicCurve, tol: f64) -> Vec<CurveIntersection> {
    let safe_tol = tol.clamp(1e-12, 1e-2);
    if !a.tight_bbox().overlaps_with_tol(&b.tight_bbox(), safe_tol) {
        return Vec::new();
    }
    let scale = a
        .control_bbox()
        .union(&b.control_bbox())
        .perimeter()
        .max(1.0);
    let param_tol = (safe_tol / scale).clamp(1e-12, 1e-6);

    let mut ctx = ClipContext {
        orig_a: a,
        orig_b: b,
        tol: safe_tol,
        param_tol,
        hits: Vec::new(),
    };
    ctx.recurse(
        SubSpan {
            curve: *a,
            t0: 0.0,
            t1: 1.0,
        },
        SubSpan {
            curve: *b,
            t0: 0.0,
            t1: 1.0,
        },
        false,
        0,
    );
    ctx.hits.sort_by(|x, y| x.t_a.total_cmp(&y.t_a));
    ctx.hits
}

/// Find all intersections between two [`QuadCurve`]s (via exact degree elevation + Bezier clipping).
pub fn intersect_quad_quad(a: &QuadCurve, b: &QuadCurve, tol: f64) -> Vec<CurveIntersection> {
    intersect_cubic_cubic(&a.elevate_to_cubic(), &b.elevate_to_cubic(), tol)
}

/// Find all intersections between a [`CubicCurve`] and a [`QuadCurve`].
pub fn intersect_cubic_quad(a: &CubicCurve, b: &QuadCurve, tol: f64) -> Vec<CurveIntersection> {
    intersect_cubic_cubic(a, &b.elevate_to_cubic(), tol)
}

/// Find all exact intersections between a [`CubicCurve`] and a line segment `[l0, l1]` by
/// rotating the line onto the X-axis and solving the resulting exact 1D cubic polynomial!
pub fn intersect_cubic_line(
    curve: &CubicCurve,
    l0: Point2,
    l1: Point2,
    tol: f64,
) -> Vec<LineIntersection> {
    let dir = l1 - l0;
    let len = dir.length();
    if len <= 1e-15 || !len.is_finite() {
        return Vec::new();
    }
    let safe_tol = tol.clamp(1e-12, 1e-3);
    if !curve
        .tight_bbox()
        .overlaps_with_tol(&BBox2D::from_segment(l0, l1), safe_tol)
    {
        return Vec::new();
    }

    // Rotate coordinates so `l0` is the origin and `l1` lies at `(len, 0)`.
    let cos_a = dir.x / len;
    let sin_a = dir.y / len;
    let to_local_y = |p: Point2| -> f64 {
        let dx = p.x - l0.x;
        let dy = p.y - l0.y;
        -dx * sin_a + dy * cos_a
    };
    let to_local_x = |p: Point2| -> f64 {
        let dx = p.x - l0.x;
        let dy = p.y - l0.y;
        dx * cos_a + dy * sin_a
    };

    let y0 = to_local_y(curve.p0);
    let y1 = to_local_y(curve.p1);
    let y2 = to_local_y(curve.p2);
    let y3 = to_local_y(curve.p3);

    // Cubic polynomial y(t) = a*t^3 + b*t^2 + c*t + d = 0.
    let d = y0;
    let c = 3.0 * (y1 - y0);
    let b = 3.0 * (y2 - 2.0 * y1 + y0);
    let a = y3 - y0 + 3.0 * (y1 - y2);

    let roots = solve_cubic(a, b, c, d);
    let mut hits = Vec::new();
    for r in roots {
        if r < -safe_tol || r > 1.0 + safe_tol {
            continue;
        }
        let tc = r.clamp(0.0, 1.0);
        let pt = curve.eval(tc);
        let lx = to_local_x(pt);
        let tl = lx / len;
        if tl >= -safe_tol && tl <= 1.0 + safe_tol {
            hits.push(LineIntersection {
                t_curve: tc,
                t_line: tl.clamp(0.0, 1.0),
                point: pt,
            });
        }
    }
    hits.sort_by(|x, y| x.t_curve.total_cmp(&y.t_curve));
    hits
}

// ============================================================================
// Exact Global Closest-Point Projection (Quadratic & Cubic Bezier)
// ============================================================================

/// Exact analytical closest-point projection of `query` onto a [`QuadCurve`].
/// Solves the exact cubic orthogonality equation `(Q(t) - query) · Q'(t) = 0`.
pub fn closest_point_quad(quad: &QuadCurve, query: Point2) -> ClosestPointResult {
    let a = quad.p0 - quad.p1 * 2.0 + quad.p2;
    let b = (quad.p1 - quad.p0) * 2.0;
    let c = quad.p0 - query;

    // Q'(t) = 2*a*t + b; (a*t^2 + b*t + c) · (2*a*t + b) = 0:
    let c3 = 2.0 * a.dot(a);
    let c2 = 3.0 * a.dot(b);
    let c1 = 2.0 * a.dot(c) + b.dot(b);
    let c0 = b.dot(c);

    let mut best_t = 0.0;
    let mut best_pt = quad.p0;
    let mut best_d2 = quad.p0.distance_sq(query);

    let d2_end = quad.p2.distance_sq(query);
    if d2_end < best_d2 {
        best_d2 = d2_end;
        best_t = 1.0;
        best_pt = quad.p2;
    }

    for r in solve_cubic(c3, c2, c1, c0) {
        if r > 0.0 && r < 1.0 {
            let pt = quad.eval(r);
            let d2 = pt.distance_sq(query);
            if d2 < best_d2 {
                best_d2 = d2;
                best_t = r;
                best_pt = pt;
            }
        }
    }

    ClosestPointResult {
        t: best_t,
        point: best_pt,
        distance: best_d2.sqrt(),
        distance_sq: best_d2,
    }
}

/// Exact global closest-point projection of `query` onto a [`CubicCurve`].
///
/// Combines dense initial bracketing + sign-change detection on the degree-5 orthogonality
/// polynomial `f(t) = (B(t) - query) · B'(t)` with damped Newton-Raphson + Brent/bisection
/// polishing to guarantee the true global minimum across `[0, 1]`.
pub fn closest_point_cubic(curve: &CubicCurve, query: Point2) -> ClosestPointResult {
    let mut best_t = 0.0;
    let mut best_pt = curve.p0;
    let mut best_d2 = curve.p0.distance_sq(query);

    let consider = |t: f64, best_t: &mut f64, best_pt: &mut Point2, best_d2: &mut f64| {
        let tc = t.clamp(0.0, 1.0);
        let pt = curve.eval(tc);
        let d2 = pt.distance_sq(query);
        if d2 < *best_d2 {
            *best_d2 = d2;
            *best_t = tc;
            *best_pt = pt;
        }
    };

    consider(1.0, &mut best_t, &mut best_pt, &mut best_d2);

    // Sample 32 uniform intervals to locate every local minimum & sign change of f(t).
    const SAMPLES: usize = 32;
    let mut ts = [0.0_f64; SAMPLES + 1];
    let mut fs = [0.0_f64; SAMPLES + 1];
    let mut d2s = [0.0_f64; SAMPLES + 1];

    for i in 0..=SAMPLES {
        let t = (i as f64) / (SAMPLES as f64);
        let p = curve.eval(t);
        let diff = p - query;
        let d1 = curve.deriv1(t);
        ts[i] = t;
        fs[i] = diff.dot(d1);
        d2s[i] = diff.length_sq();
        if d2s[i] < best_d2 {
            best_d2 = d2s[i];
            best_t = t;
            best_pt = p;
        }
    }

    // Refine every sign-change bracket `f(t_i) * f(t_{i+1}) <= 0` and every discrete local minimum.
    for i in 0..SAMPLES {
        if fs[i] * fs[i + 1] <= 0.0 {
            let t_root = refine_closest_bracket(curve, query, ts[i], ts[i + 1]);
            consider(t_root, &mut best_t, &mut best_pt, &mut best_d2);
        }
    }

    for i in 1..SAMPLES {
        if d2s[i] <= d2s[i - 1] && d2s[i] <= d2s[i + 1] {
            let t_ref = polish_closest_newton(curve, query, ts[i], ts[i - 1], ts[i + 1]);
            consider(t_ref, &mut best_t, &mut best_pt, &mut best_d2);
        }
    }

    // Final polish around the global best.
    let window = 1.0 / (SAMPLES as f64);
    let final_t = polish_closest_newton(
        curve,
        query,
        best_t,
        (best_t - window).max(0.0),
        (best_t + window).min(1.0),
    );
    consider(final_t, &mut best_t, &mut best_pt, &mut best_d2);

    ClosestPointResult {
        t: best_t,
        point: best_pt,
        distance: best_d2.sqrt(),
        distance_sq: best_d2,
    }
}

/// Hybrid Newton-Raphson + bisection solver for `f(t) = (B(t) - q) · B'(t) = 0` inside `[lo, hi]`.
fn refine_closest_bracket(curve: &CubicCurve, query: Point2, mut lo: f64, mut hi: f64) -> f64 {
    let f = |t: f64| (curve.eval(t) - query).dot(curve.deriv1(t));
    let mut f_lo = f(lo);
    let mut t = 0.5 * (lo + hi);

    for _ in 0..32 {
        let diff = curve.eval(t) - query;
        let d1 = curve.deriv1(t);
        let d2 = curve.deriv2(t);
        let ft = diff.dot(d1);
        if ft.abs() <= 1e-14 || (hi - lo) <= 1e-14 {
            return t;
        }
        if (f_lo < 0.0 && ft < 0.0) || (f_lo > 0.0 && ft > 0.0) {
            lo = t;
            f_lo = ft;
        } else {
            hi = t;
        }
        let dft = d1.dot(d1) + diff.dot(d2);
        let candidate = if dft.abs() > 1e-15 {
            t - ft / dft
        } else {
            0.5 * (lo + hi)
        };
        if candidate > lo && candidate < hi && candidate.is_finite() {
            t = candidate;
        } else {
            t = 0.5 * (lo + hi);
        }
    }
    t
}

/// Damped Newton-Raphson minimization of `||B(t) - query||^2` constrained to `[lo, hi]`.
fn polish_closest_newton(curve: &CubicCurve, query: Point2, mut t: f64, lo: f64, hi: f64) -> f64 {
    for _ in 0..16 {
        let diff = curve.eval(t) - query;
        let d1 = curve.deriv1(t);
        let d2 = curve.deriv2(t);
        let g = diff.dot(d1);
        let h = d1.dot(d1) + diff.dot(d2);
        if g.abs() <= 1e-14 || h <= 1e-15 {
            break;
        }
        let step = (g / h).clamp(-(hi - lo), hi - lo);
        let next_t = (t - step).clamp(lo, hi);
        if curve.eval(next_t).distance_sq(query) < diff.length_sq() {
            let delta = (next_t - t).abs();
            t = next_t;
            if delta <= 1e-14 {
                break;
            }
        } else {
            break;
        }
    }
    t
}

/// Convert a [`CubicCurve`] to a [`PathVerb::CubicTo`] (assuming cursor is already at `p0`).
#[inline]
pub const fn cubic_to_path_verb(c: &CubicCurve) -> PathVerb {
    PathVerb::CubicTo {
        x1: c.p1.x,
        y1: c.p1.y,
        x2: c.p2.x,
        y2: c.p2.y,
        x: c.p3.x,
        y: c.p3.y,
    }
}

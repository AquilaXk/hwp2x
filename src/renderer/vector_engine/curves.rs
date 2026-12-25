//! High-precision 2D quadratic & cubic Bezier toolkit and smooth spline fitting.
//!
//! Provides:
//! - [`Point2`] 2D Euclidean point/vector algebra
//! - [`QuadBezier`] & [`CubicBezier`] evaluation, derivatives, curvature, and de Casteljau subdivision
//! - Exact analytical extremum & inflection roots
//! - Adaptive flatness & Wang's formula curve flattening
//! - Adaptive 16-point Gauss-Legendre arc-length quadrature & arc-length inversion (`t_at_arc_length`)
//! - Parallel offset curve approximation via the Tiller-Hanson (1984) control-polygon algorithm
//! - Smooth spline fitting: centripetal/uniform/chordal Catmull-Rom and Hobby (1986) MetaPost splines

use std::f64::consts::PI;
use std::ops::{Add, Div, Mul, Neg, Sub};

/// Cubic Bezier handle length factor for a 90-degree circular arc: `(4/3) * (sqrt(2) - 1)`.
pub const KAPPA_90: f64 = 0.552_284_749_830_793_6;

/// Positive half of 16-point Gauss-Legendre quadrature nodes and weights on `[-1, 1]`.
/// Because the rule is symmetric, each `(x_i, w_i)` evaluates at both `+x_i` and `-x_i`.
const GL16_HALF: [(f64, f64); 8] = [
    (0.989_400_934_991_649_9, 0.027_152_459_411_754_06),
    (0.944_575_023_073_232_6, 0.062_253_523_938_647_78),
    (0.865_631_202_387_831_8, 0.095_158_511_682_492_9),
    (0.755_404_408_355_003, 0.124_628_971_255_533_95),
    (0.617_876_244_402_643_8, 0.149_595_988_816_576_82),
    (0.458_016_777_657_227_4, 0.169_156_519_395_002_56),
    (0.281_603_550_779_258_9, 0.182_603_415_044_923_6),
    (0.095_012_509_837_637_44, 0.189_450_610_455_068_47),
];

/// Maximum recursion depth for adaptive Bezier flattening.
const MAX_FLATTEN_DEPTH: usize = 16;

/// Maximum recursion depth for Tiller-Hanson adaptive curve offsetting.
const MAX_OFFSET_DEPTH: usize = 10;

/// Maximum recursion depth for adaptive Gauss-Legendre arc-length integration.
const MAX_ARC_DEPTH: usize = 10;

/// 2D double-precision point / vector.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point2 {
    pub x: f64,
    pub y: f64,
}

impl Point2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f64 {
        self.x * rhs.x + self.y * rhs.y
    }

    /// 2D scalar cross product (`self.x * rhs.y - self.y * rhs.x`).
    #[inline]
    pub fn cross(self, rhs: Self) -> f64 {
        self.x * rhs.y - self.y * rhs.x
    }

    #[inline]
    pub fn length_sq(self) -> f64 {
        self.x * self.x + self.y * self.y
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.x.hypot(self.y)
    }

    #[inline]
    pub fn distance_sq(self, other: Self) -> f64 {
        (self - other).length_sq()
    }

    #[inline]
    pub fn distance(self, other: Self) -> f64 {
        (self - other).length()
    }

    /// Return unit vector, or `None` if length is below `1e-12` or non-finite.
    #[inline]
    pub fn normalize(self) -> Option<Self> {
        let len = self.length();
        if len > 1e-12 && len.is_finite() {
            Some(Self::new(self.x / len, self.y / len))
        } else {
            None
        }
    }

    /// Left-hand 90-degree perpendicular vector `(-y, x)`.
    #[inline]
    pub const fn perp(self) -> Self {
        Self {
            x: -self.y,
            y: self.x,
        }
    }

    /// Linear interpolation `self + t * (other - self)`.
    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
        )
    }

    /// Rotate vector counter-clockwise by `angle_rad`.
    #[inline]
    pub fn rotate(self, angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self::new(self.x * c - self.y * s, self.x * s + self.y * c)
    }

    #[inline]
    pub const fn to_tuple(self) -> (f64, f64) {
        (self.x, self.y)
    }

    #[inline]
    pub const fn to_array(self) -> [f64; 2] {
        [self.x, self.y]
    }

    #[inline]
    pub const fn to_f32_array(self) -> [f32; 2] {
        [self.x as f32, self.y as f32]
    }
}

impl From<(f64, f64)> for Point2 {
    #[inline]
    fn from((x, y): (f64, f64)) -> Self {
        Self { x, y }
    }
}

impl From<[f64; 2]> for Point2 {
    #[inline]
    fn from([x, y]: [f64; 2]) -> Self {
        Self { x, y }
    }
}

impl From<[f32; 2]> for Point2 {
    #[inline]
    fn from([x, y]: [f32; 2]) -> Self {
        Self {
            x: f64::from(x),
            y: f64::from(y),
        }
    }
}

impl Add for Point2 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl Sub for Point2 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl Mul<f64> for Point2 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f64) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}

impl Mul<Point2> for f64 {
    type Output = Point2;
    #[inline]
    fn mul(self, rhs: Point2) -> Point2 {
        Point2::new(self * rhs.x, self * rhs.y)
    }
}

impl Div<f64> for Point2 {
    type Output = Self;
    #[inline]
    fn div(self, rhs: f64) -> Self {
        Self::new(self.x / rhs, self.y / rhs)
    }
}

impl Neg for Point2 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

/// Quadratic Bezier curve defined by control points `p0`, `p1`, `p2`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuadBezier {
    pub p0: Point2,
    pub p1: Point2,
    pub p2: Point2,
}

impl QuadBezier {
    #[inline]
    pub const fn new(p0: Point2, p1: Point2, p2: Point2) -> Self {
        Self { p0, p1, p2 }
    }

    /// Evaluate curve position at parameter `t`.
    #[inline]
    pub fn eval(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        self.p0 * (mt * mt) + self.p1 * (2.0 * mt * t) + self.p2 * (t * t)
    }

    /// First derivative `B'(t)`.
    #[inline]
    pub fn derivative(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        (self.p1 - self.p0) * (2.0 * mt) + (self.p2 - self.p1) * (2.0 * t)
    }

    /// Constant second derivative `B''(t) = 2(p0 - 2p1 + p2)`.
    #[inline]
    pub fn second_derivative(&self) -> Point2 {
        (self.p0 - self.p1 * 2.0 + self.p2) * 2.0
    }

    /// Unit tangent vector at `t`, with L'Hopital fallback at degenerate endpoints.
    pub fn tangent(&self, t: f64) -> Option<Point2> {
        if let Some(u) = self.derivative(t).normalize() {
            return Some(u);
        }
        (self.p2 - self.p0).normalize()
    }

    /// Unit left-hand normal vector `(-ty, tx)` at `t`.
    pub fn normal(&self, t: f64) -> Option<Point2> {
        self.tangent(t).map(Point2::perp)
    }

    /// Signed curvature `kappa(t) = (B' x B'') / |B'|^3`.
    pub fn curvature(&self, t: f64) -> f64 {
        let d1 = self.derivative(t);
        let speed = d1.length();
        if speed <= 1e-12 {
            return 0.0;
        }
        d1.cross(self.second_derivative()) / (speed * speed * speed)
    }

    /// Exact de Casteljau subdivision at `t` returning `(left, right)`.
    pub fn subdivide(&self, t: f64) -> (Self, Self) {
        let q0 = self.p0.lerp(self.p1, t);
        let q1 = self.p1.lerp(self.p2, t);
        let r = q0.lerp(q1, t);
        (Self::new(self.p0, q0, r), Self::new(r, q1, self.p2))
    }

    /// Extract exact sub-curve over parameter interval `[t0, t1]`.
    pub fn subsegment(&self, t0: f64, t1: f64) -> Self {
        let t0 = t0.clamp(0.0, 1.0);
        let t1 = t1.clamp(0.0, 1.0);
        if (t1 - t0).abs() <= 1e-15 {
            let p = self.eval(t0);
            return Self::new(p, p, p);
        }
        let (_, right) = self.subdivide(t0);
        let u = (t1 - t0) / (1.0 - t0).max(1e-15);
        right.subdivide(u.clamp(0.0, 1.0)).0
    }

    /// Reverse curve orientation.
    #[inline]
    pub const fn reverse(&self) -> Self {
        Self::new(self.p2, self.p1, self.p0)
    }

    /// Exact degree elevation to an equivalent [`CubicBezier`].
    pub fn elevate_to_cubic(&self) -> CubicBezier {
        CubicBezier::new(
            self.p0,
            self.p0 + (self.p1 - self.p0) * (2.0 / 3.0),
            self.p2 + (self.p1 - self.p2) * (2.0 / 3.0),
            self.p2,
        )
    }

    /// Exact analytical parameter roots in `(0, 1)` where `dx/dt = 0` or `dy/dt = 0`,
    /// sorted and deduplicated.
    pub fn extrema_t(&self) -> Vec<f64> {
        let mut roots = Vec::with_capacity(2);
        let dx = self.p0.x - 2.0 * self.p1.x + self.p2.x;
        if dx.abs() > 1e-12 {
            let tx = (self.p0.x - self.p1.x) / dx;
            if tx > 1e-12 && tx < 1.0 - 1e-12 {
                roots.push(tx);
            }
        }
        let dy = self.p0.y - 2.0 * self.p1.y + self.p2.y;
        if dy.abs() > 1e-12 {
            let ty = (self.p0.y - self.p1.y) / dy;
            if ty > 1e-12 && ty < 1.0 - 1e-12 {
                roots.push(ty);
            }
        }
        sort_and_dedup_params(&mut roots);
        roots
    }

    /// Exact tight axis-aligned bounding box `(min, max)`.
    pub fn bounding_box(&self) -> (Point2, Point2) {
        let mut min_x = self.p0.x.min(self.p2.x);
        let mut min_y = self.p0.y.min(self.p2.y);
        let mut max_x = self.p0.x.max(self.p2.x);
        let mut max_y = self.p0.y.max(self.p2.y);
        for t in self.extrema_t() {
            let p = self.eval(t);
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        (Point2::new(min_x, min_y), Point2::new(max_x, max_y))
    }

    /// Wang's formula subdivision count guaranteeing uniform chord error `<= tolerance`.
    pub fn wang_subdivisions(&self, tolerance: f64) -> usize {
        let tol = sanitize_tolerance(tolerance);
        let accel = (self.p0 - self.p1 * 2.0 + self.p2).length();
        if accel <= 1e-12 {
            return 1;
        }
        // Max chord deviation over step 1/n is (1 / (8 n^2)) * |B''| = (1 / (4 n^2)) * |p0 - 2p1 + p2|.
        let n = (accel / (4.0 * tol)).sqrt().ceil();
        (n as usize).clamp(1, 4096)
    }

    /// Flatten using Wang's formula uniform evaluation (includes both endpoints `p0` and `p2`).
    pub fn flatten_wang(&self, tolerance: f64) -> Vec<Point2> {
        let n = self.wang_subdivisions(tolerance);
        let mut pts = Vec::with_capacity(n + 1);
        pts.push(self.p0);
        for i in 1..n {
            let t = (i as f64) / (n as f64);
            pts.push(self.eval(t));
        }
        pts.push(self.p2);
        pts
    }

    /// Adaptive de Casteljau flatness flattening (includes both endpoints `p0` and `p2`).
    pub fn flatten_adaptive(&self, tolerance: f64) -> Vec<Point2> {
        let tol = sanitize_tolerance(tolerance);
        let mut pts = vec![self.p0];
        self.flatten_adaptive_rec(tol * tol, 0, &mut pts);
        pts
    }

    fn flatten_adaptive_rec(&self, tol_sq: f64, depth: usize, out: &mut Vec<Point2>) {
        // Exact maximum chord error of a quadratic Bezier occurs at t = 0.5:
        // |B(0.5) - 0.5(p0 + p2)| = 0.25 * |p0 - 2*p1 + p2|.
        let d = (self.p0 - self.p1 * 2.0 + self.p2) * 0.25;
        if depth >= MAX_FLATTEN_DEPTH || d.length_sq() <= tol_sq {
            out.push(self.p2);
            return;
        }
        let (left, right) = self.subdivide(0.5);
        left.flatten_adaptive_rec(tol_sq, depth + 1, out);
        right.flatten_adaptive_rec(tol_sq, depth + 1, out);
    }

    /// High-precision arc length over `[0, 1]` using adaptive 16-point Gauss-Legendre quadrature.
    pub fn arc_length(&self) -> f64 {
        self.arc_length_to(1.0)
    }

    /// High-precision arc length over `[0, t]` using adaptive 16-point Gauss-Legendre quadrature.
    pub fn arc_length_to(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        adaptive_gl16(|u| self.derivative(u).length(), 0.0, t, 1e-12, 0)
    }

    /// Invert arc length: find parameter `t in [0, 1]` where `arc_length_to(t) == target_s`.
    pub fn t_at_arc_length(&self, target_s: f64) -> f64 {
        let total = self.arc_length();
        if target_s <= 0.0 || total <= 1e-15 {
            return 0.0;
        }
        if target_s >= total {
            return 1.0;
        }
        invert_arc_length(
            target_s,
            total,
            |t| self.arc_length_to(t),
            |t| self.derivative(t).length(),
        )
    }

    /// Parallel offset curve approximation via Tiller-Hanson (elevated to cubic Beziers for
    /// tight adaptive control-polygon offsetting).
    pub fn offset_tiller_hanson(&self, distance: f64, tolerance: f64) -> Vec<CubicBezier> {
        self.elevate_to_cubic()
            .offset_tiller_hanson(distance, tolerance)
    }
}

/// Cubic Bezier curve defined by control points `p0`, `p1`, `p2`, `p3`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    pub p0: Point2,
    pub p1: Point2,
    pub p2: Point2,
    pub p3: Point2,
}

impl CubicBezier {
    #[inline]
    pub const fn new(p0: Point2, p1: Point2, p2: Point2, p3: Point2) -> Self {
        Self { p0, p1, p2, p3 }
    }

    /// Construct a straight line segment represented as a cubic Bezier.
    #[inline]
    pub fn from_line(p0: Point2, p3: Point2) -> Self {
        Self::new(p0, p0.lerp(p3, 1.0 / 3.0), p0.lerp(p3, 2.0 / 3.0), p3)
    }

    /// Evaluate curve position at parameter `t`.
    #[inline]
    pub fn eval(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        let mt2 = mt * mt;
        let t2 = t * t;
        self.p0 * (mt2 * mt)
            + self.p1 * (3.0 * mt2 * t)
            + self.p2 * (3.0 * mt * t2)
            + self.p3 * (t2 * t)
    }

    /// First derivative `B'(t)`.
    #[inline]
    pub fn derivative(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        (self.p1 - self.p0) * (3.0 * mt * mt)
            + (self.p2 - self.p1) * (6.0 * mt * t)
            + (self.p3 - self.p2) * (3.0 * t * t)
    }

    /// Second derivative `B''(t)`.
    #[inline]
    pub fn second_derivative(&self, t: f64) -> Point2 {
        let mt = 1.0 - t;
        (self.p2 - self.p1 * 2.0 + self.p0) * (6.0 * mt)
            + (self.p3 - self.p2 * 2.0 + self.p1) * (6.0 * t)
    }

    /// Unit tangent vector at `t`, with L'Hopital fallback when `B'(t) == 0` at endpoints.
    pub fn tangent(&self, t: f64) -> Option<Point2> {
        if let Some(u) = self.derivative(t).normalize() {
            return Some(u);
        }
        if t <= 1e-9 {
            if let Some(u) = (self.p2 - self.p0).normalize() {
                return Some(u);
            }
            return (self.p3 - self.p0).normalize();
        }
        if t >= 1.0 - 1e-9 {
            if let Some(u) = (self.p3 - self.p1).normalize() {
                return Some(u);
            }
            return (self.p3 - self.p0).normalize();
        }
        self.second_derivative(t)
            .normalize()
            .or_else(|| (self.p3 - self.p0).normalize())
    }

    /// Unit left-hand normal vector `(-ty, tx)` at `t`.
    pub fn normal(&self, t: f64) -> Option<Point2> {
        self.tangent(t).map(Point2::perp)
    }

    /// Signed curvature `kappa(t) = (B'(t) x B''(t)) / |B'(t)|^3`.
    pub fn curvature(&self, t: f64) -> f64 {
        let d1 = self.derivative(t);
        let speed = d1.length();
        if speed <= 1e-12 {
            return 0.0;
        }
        let d2 = self.second_derivative(t);
        d1.cross(d2) / (speed * speed * speed)
    }

    /// Exact de Casteljau subdivision at `t` returning `(left, right)`.
    pub fn subdivide(&self, t: f64) -> (Self, Self) {
        let p01 = self.p0.lerp(self.p1, t);
        let p12 = self.p1.lerp(self.p2, t);
        let p23 = self.p2.lerp(self.p3, t);
        let p012 = p01.lerp(p12, t);
        let p123 = p12.lerp(p23, t);
        let p0123 = p012.lerp(p123, t);
        (
            Self::new(self.p0, p01, p012, p0123),
            Self::new(p0123, p123, p23, self.p3),
        )
    }

    /// Extract exact sub-curve over parameter interval `[t0, t1]`.
    pub fn subsegment(&self, t0: f64, t1: f64) -> Self {
        let t0 = t0.clamp(0.0, 1.0);
        let t1 = t1.clamp(0.0, 1.0);
        if (t1 - t0).abs() <= 1e-15 {
            let p = self.eval(t0);
            return Self::new(p, p, p, p);
        }
        let (_, right) = self.subdivide(t0);
        let u = (t1 - t0) / (1.0 - t0).max(1e-15);
        right.subdivide(u.clamp(0.0, 1.0)).0
    }

    /// Reverse curve orientation.
    #[inline]
    pub const fn reverse(&self) -> Self {
        Self::new(self.p3, self.p2, self.p1, self.p0)
    }

    /// Exact analytical parameter roots in `(0, 1)` where `dx/dt = 0` or `dy/dt = 0`,
    /// sorted and deduplicated.
    pub fn extrema_t(&self) -> Vec<f64> {
        let mut roots = Vec::with_capacity(4);
        push_cubic_axis_extrema(self.p0.x, self.p1.x, self.p2.x, self.p3.x, &mut roots);
        push_cubic_axis_extrema(self.p0.y, self.p1.y, self.p2.y, self.p3.y, &mut roots);
        sort_and_dedup_params(&mut roots);
        roots
    }

    /// Exact analytical inflection point parameters in `(0, 1)` where `B'(t) x B''(t) = 0`.
    ///
    /// Writing `B(t) = p0 + 3 a t + 3 b t^2 + c t^3`, the cross product reduces exactly to
    /// the quadratic `(b x c) t^2 + (a x c) t + (a x b) = 0`.
    pub fn inflection_points_t(&self) -> Vec<f64> {
        let a = self.p1 - self.p0;
        let b = self.p2 - self.p1 * 2.0 + self.p0;
        let c = self.p3 - self.p2 * 3.0 + self.p1 * 3.0 - self.p0;

        let qa = b.cross(c);
        let qb = a.cross(c);
        let qc = a.cross(b);

        let mut roots = Vec::with_capacity(2);
        solve_quadratic_unit_interval(qa, qb, qc, &mut roots);
        sort_and_dedup_params(&mut roots);
        roots
    }

    /// Exact tight axis-aligned bounding box `(min, max)`.
    pub fn bounding_box(&self) -> (Point2, Point2) {
        let mut min_x = self.p0.x.min(self.p3.x);
        let mut min_y = self.p0.y.min(self.p3.y);
        let mut max_x = self.p0.x.max(self.p3.x);
        let mut max_y = self.p0.y.max(self.p3.y);
        for t in self.extrema_t() {
            let p = self.eval(t);
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        (Point2::new(min_x, min_y), Point2::new(max_x, max_y))
    }

    /// Wang's formula (1985) subdivision count guaranteeing uniform chord error `<= tolerance`.
    pub fn wang_subdivisions(&self, tolerance: f64) -> usize {
        let tol = sanitize_tolerance(tolerance);
        let d0 = (self.p0 - self.p1 * 2.0 + self.p2).length();
        let d1 = (self.p1 - self.p2 * 2.0 + self.p3).length();
        let l = d0.max(d1);
        if l <= 1e-12 {
            return 1;
        }
        // Max chord deviation over uniform step 1/n is <= (3 / (4 n^2)) * max(|p0-2p1+p2|, |p1-2p2+p3|).
        let n = (0.75 * l / tol).sqrt().ceil();
        (n as usize).clamp(1, 4096)
    }

    /// Flatten using Wang's formula uniform evaluation (includes both endpoints `p0` and `p3`).
    pub fn flatten_wang(&self, tolerance: f64) -> Vec<Point2> {
        let n = self.wang_subdivisions(tolerance);
        let mut pts = Vec::with_capacity(n + 1);
        pts.push(self.p0);
        for i in 1..n {
            let t = (i as f64) / (n as f64);
            pts.push(self.eval(t));
        }
        pts.push(self.p3);
        pts
    }

    /// Adaptive de Casteljau flatness flattening (includes both endpoints `p0` and `p3`).
    ///
    /// Uses the tight parametric deviation bound:
    /// `max_{t in [0,1]} |B(t) - lerp(p0, p3, t)| <= (1/4) max(|3p1 - 2p0 - p3|, |3p2 - p0 - 2p3|)`.
    pub fn flatten_adaptive(&self, tolerance: f64) -> Vec<Point2> {
        let tol = sanitize_tolerance(tolerance);
        let mut pts = vec![self.p0];
        // Bound: max(|u|^2, |v|^2) <= 16 * tol^2.
        self.flatten_adaptive_rec(16.0 * tol * tol, 0, &mut pts);
        pts
    }

    fn flatten_adaptive_rec(&self, scaled_tol_sq: f64, depth: usize, out: &mut Vec<Point2>) {
        let u = self.p1 * 3.0 - self.p0 * 2.0 - self.p3;
        let v = self.p2 * 3.0 - self.p0 - self.p3 * 2.0;
        let err_sq = u.length_sq().max(v.length_sq());
        if depth >= MAX_FLATTEN_DEPTH || err_sq <= scaled_tol_sq {
            out.push(self.p3);
            return;
        }
        let (left, right) = self.subdivide(0.5);
        left.flatten_adaptive_rec(scaled_tol_sq, depth + 1, out);
        right.flatten_adaptive_rec(scaled_tol_sq, depth + 1, out);
    }

    /// High-precision arc length over `[0, 1]` using adaptive 16-point Gauss-Legendre quadrature.
    pub fn arc_length(&self) -> f64 {
        self.arc_length_to(1.0)
    }

    /// High-precision arc length over `[0, t]` using adaptive 16-point Gauss-Legendre quadrature.
    pub fn arc_length_to(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        adaptive_gl16(|u| self.derivative(u).length(), 0.0, t, 1e-12, 0)
    }

    /// Invert arc length: find parameter `t in [0, 1]` where `arc_length_to(t) == target_s`.
    pub fn t_at_arc_length(&self, target_s: f64) -> f64 {
        let total = self.arc_length();
        if target_s <= 0.0 || total <= 1e-15 {
            return 0.0;
        }
        if target_s >= total {
            return 1.0;
        }
        invert_arc_length(
            target_s,
            total,
            |t| self.arc_length_to(t),
            |t| self.derivative(t).length(),
        )
    }

    /// Parallel offset curve approximation via the Tiller-Hanson (1984) control-polygon method.
    ///
    /// Positive `distance` offsets along the left-hand unit normal `(-ty, tx)`; negative
    /// `distance` offsets along the right-hand normal. Splits at inflection points and extrema
    /// first, then recursively subdivides until offset deviation is `<= tolerance`.
    pub fn offset_tiller_hanson(&self, distance: f64, tolerance: f64) -> Vec<CubicBezier> {
        if !distance.is_finite() || distance.abs() <= 1e-12 {
            return vec![*self];
        }
        if self.p0.distance(self.p3) <= 1e-12
            && self.p0.distance(self.p1) <= 1e-12
            && self.p0.distance(self.p2) <= 1e-12
        {
            return Vec::new();
        }
        let tol = sanitize_tolerance(tolerance);

        // Pre-split at inflection points and extrema so each piece is curvature-regular.
        let mut splits = self.inflection_points_t();
        splits.extend(self.extrema_t());
        sort_and_dedup_params(&mut splits);

        let mut pieces = Vec::with_capacity(splits.len() + 1);
        let mut prev = 0.0;
        for t in splits {
            if t - prev > 1e-5 && 1.0 - t > 1e-5 {
                pieces.push(self.subsegment(prev, t));
                prev = t;
            }
        }
        pieces.push(self.subsegment(prev, 1.0));

        let mut out = Vec::new();
        for piece in pieces {
            piece.offset_tiller_hanson_rec(distance, tol, 0, &mut out);
        }
        out
    }

    fn offset_tiller_hanson_rec(
        &self,
        distance: f64,
        tolerance: f64,
        depth: usize,
        out: &mut Vec<CubicBezier>,
    ) {
        let Some(n0) = self.normal(0.0) else {
            return;
        };
        let Some(n3) = self.normal(1.0) else {
            return;
        };

        let q0 = self.p0 + n0 * distance;
        let q3 = self.p3 + n3 * distance;

        // If the segment is nearly straight, emit a direct parallel line cubic.
        let u = self.p1 * 3.0 - self.p0 * 2.0 - self.p3;
        let v = self.p2 * 3.0 - self.p0 - self.p3 * 2.0;
        if u.length_sq().max(v.length_sq()) <= 1e-16 {
            out.push(CubicBezier::from_line(q0, q3));
            return;
        }

        // Control polygon edge directions and normals.
        let d01 = self.p1 - self.p0;
        let d12 = self.p2 - self.p1;
        let d23 = self.p3 - self.p2;

        let n_leg0 = d01.normalize().map(Point2::perp).unwrap_or(n0);
        let n_leg2 = d23.normalize().map(Point2::perp).unwrap_or(n3);
        let n_leg1 = d12
            .normalize()
            .map(Point2::perp)
            .or_else(|| (n_leg0 + n_leg2).normalize())
            .unwrap_or(n0);

        let a0 = self.p0 + n_leg0 * distance;
        let a1 = self.p1 + n_leg0 * distance;
        let b0 = self.p1 + n_leg1 * distance;
        let b1 = self.p2 + n_leg1 * distance;
        let c0 = self.p2 + n_leg2 * distance;
        let c1 = self.p3 + n_leg2 * distance;

        // Tiller-Hanson intersections of shifted control polygon edges.
        let q1 = intersect_lines_clamped(a0, a1, b0, b1, a1.lerp(b0, 0.5), distance.abs() * 8.0);
        let q2 = intersect_lines_clamped(b0, b1, c0, c1, b1.lerp(c0, 0.5), distance.abs() * 8.0);
        let candidate = CubicBezier::new(q0, q1, q2, q3);

        // Validate against exact offset samples at t = 0.25, 0.5, 0.75.
        let mut max_err = 0.0_f64;
        for &t in &[0.25, 0.5, 0.75] {
            if let Some(nt) = self.normal(t) {
                let exact = self.eval(t) + nt * distance;
                let approx = candidate.eval(t);
                let err = exact.distance(approx);
                if err > max_err {
                    max_err = err;
                }
            }
        }

        if depth >= MAX_OFFSET_DEPTH || max_err <= tolerance {
            out.push(candidate);
            return;
        }

        let (left, right) = self.subdivide(0.5);
        left.offset_tiller_hanson_rec(distance, tolerance, depth + 1, out);
        right.offset_tiller_hanson_rec(distance, tolerance, depth + 1, out);
    }
}

/// Fit a Catmull-Rom spline through `points` as exact cubic Bezier segments.
///
/// - `alpha = 0.0`: uniform Catmull-Rom
/// - `alpha = 0.5`: centripetal Catmull-Rom (recommended; guaranteed free of cusps & self-loops)
/// - `alpha = 1.0`: chordal Catmull-Rom
pub fn fit_catmull_rom(points: &[Point2], alpha: f64, closed: bool) -> Vec<CubicBezier> {
    let n = points.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 && !closed {
        return vec![CubicBezier::from_line(points[0], points[1])];
    }

    let alpha = alpha.clamp(0.0, 1.0);
    let seg_count = if closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(seg_count);

    for i in 0..seg_count {
        let p1 = points[i];
        let p2 = points[(i + 1) % n];

        let p0 = if closed {
            points[(i + n - 1) % n]
        } else if i == 0 {
            p1 * 2.0 - p2
        } else {
            points[i - 1]
        };

        let p3 = if closed {
            points[(i + 2) % n]
        } else if i + 2 >= n {
            p2 * 2.0 - p1
        } else {
            points[i + 2]
        };

        let d1 = p1.distance(p0).powf(alpha).max(1e-9);
        let d2 = p2.distance(p1).powf(alpha).max(1e-9);
        let d3 = p3.distance(p2).powf(alpha).max(1e-9);

        let d1_2 = d1 * d1;
        let d2_2 = d2 * d2;
        let d3_2 = d3 * d3;

        let b1 = (p2 * d1_2 - p0 * d2_2 + p1 * (2.0 * d1_2 + 3.0 * d1 * d2 + d2_2))
            / (3.0 * d1 * (d1 + d2));
        let b2 = (p1 * d3_2 - p3 * d2_2 + p2 * (2.0 * d3_2 + 3.0 * d3 * d2 + d2_2))
            / (3.0 * d3 * (d3 + d2));

        out.push(CubicBezier::new(p1, b1, b2, p2));
    }

    out
}

/// Fit a Hobby (1986) MetaPost smooth interpolating cubic spline through `points`.
///
/// `tension` controls curve tightness (`1.0` = default MetaPost tension; values `< 0.75`
/// are clamped to `0.75` to prevent inflections). On a square of 4 points with `closed = true`
/// and `tension = 1.0`, Hobby's algorithm recovers the exact `KAPPA_90 = (4/3)(sqrt(2) - 1)`
/// circular cubic approximation.
pub fn fit_hobby_spline(points: &[Point2], tension: f64, closed: bool) -> Vec<CubicBezier> {
    // Filter consecutive duplicate points.
    let mut pts: Vec<Point2> = Vec::with_capacity(points.len());
    for &p in points {
        if pts.last().is_none_or(|last| last.distance(p) > 1e-9) {
            pts.push(p);
        }
    }
    if closed
        && pts.len() >= 2
        && let (Some(first), Some(&last)) = (pts.first(), pts.last())
        && first.distance(last) <= 1e-9
    {
        pts.pop();
    }

    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 && !closed {
        return vec![CubicBezier::from_line(pts[0], pts[1])];
    }

    let tau = if tension.is_finite() {
        tension.max(0.75)
    } else {
        1.0
    };

    if closed {
        fit_hobby_closed(&pts, tau)
    } else {
        fit_hobby_open(&pts, tau)
    }
}

fn fit_hobby_open(pts: &[Point2], tau: f64) -> Vec<CubicBezier> {
    let n = pts.len();
    let m = n - 1; // number of segments

    let mut d = vec![0.0; m];
    let mut chord_angle = vec![0.0; m];
    for k in 0..m {
        let delta = pts[k + 1] - pts[k];
        d[k] = delta.length().max(1e-9);
        chord_angle[k] = delta.y.atan2(delta.x);
    }

    let mut psi = vec![0.0; n];
    for k in 1..m {
        psi[k] = wrap_angle(chord_angle[k] - chord_angle[k - 1]);
    }

    // Tridiagonal system for outgoing tangent angles theta[0..n]:
    // Natural (zero-curvature-change) open endpoints:
    //   2 theta_0 - theta_1 = psi_1  (since phi_1 = -psi_1 - theta_1 => 2 theta_0 + phi_1 = 0)
    // Interior k in 1..m:
    //   (-1/d[k-1]) theta_{k-1} + (2/d[k-1] + 2/d[k]) theta_k + (-1/d[k]) theta_{k+1}
    //     = -2 psi_k / d[k-1] + psi_{k+1} / d[k]
    // End k = m (n - 1):
    //   theta_{m-1} + 2 phi_m = 0  with phi_m = -theta_m (psi_m = 0) => -theta_{m-1} + 2 theta_m = 0
    let mut a = vec![0.0; n];
    let mut b = vec![0.0; n];
    let mut c = vec![0.0; n];
    let mut rhs = vec![0.0; n];

    b[0] = 2.0;
    c[0] = -1.0;
    rhs[0] = psi[1];

    for k in 1..m {
        let inv_prev = 1.0 / d[k - 1];
        let inv_curr = 1.0 / d[k];
        a[k] = -inv_prev;
        b[k] = 2.0 * (inv_prev + inv_curr);
        c[k] = -inv_curr;
        rhs[k] = -2.0 * psi[k] * inv_prev + psi[k + 1] * inv_curr;
    }

    a[m] = -1.0;
    b[m] = 2.0;
    rhs[m] = 0.0;

    let theta = solve_tridiagonal(&a, &b, &c, &rhs);
    let mut phi = vec![0.0; n];
    for k in 1..n {
        phi[k] = -psi[k] - theta[k];
    }

    build_hobby_beziers(pts, &d, &theta, &phi, tau, false)
}

fn fit_hobby_closed(pts: &[Point2], tau: f64) -> Vec<CubicBezier> {
    let n = pts.len();
    let mut d = vec![0.0; n];
    let mut chord_angle = vec![0.0; n];
    for k in 0..n {
        let delta = pts[(k + 1) % n] - pts[k];
        d[k] = delta.length().max(1e-9);
        chord_angle[k] = delta.y.atan2(delta.x);
    }

    let mut psi = vec![0.0; n];
    for k in 0..n {
        let prev = (k + n - 1) % n;
        psi[k] = wrap_angle(chord_angle[k] - chord_angle[prev]);
    }

    // Cyclic tridiagonal system for k = 0..n:
    //   a[k] theta[k-1] + b[k] theta[k] + c[k] theta[k+1] = rhs[k]
    let mut a = vec![0.0; n];
    let mut b = vec![0.0; n];
    let mut c = vec![0.0; n];
    let mut rhs = vec![0.0; n];
    for k in 0..n {
        let prev = (k + n - 1) % n;
        let next = (k + 1) % n;
        let inv_prev = 1.0 / d[prev];
        let inv_curr = 1.0 / d[k];
        a[k] = -inv_prev;
        b[k] = 2.0 * (inv_prev + inv_curr);
        c[k] = -inv_curr;
        rhs[k] = -2.0 * psi[k] * inv_prev + psi[next] * inv_curr;
    }

    let theta = solve_cyclic_tridiagonal(&a, &b, &c, &rhs);
    let mut phi = vec![0.0; n];
    for k in 0..n {
        phi[k] = -psi[k] - theta[k];
    }

    build_hobby_beziers(pts, &d, &theta, &phi, tau, true)
}

fn build_hobby_beziers(
    pts: &[Point2],
    d: &[f64],
    theta: &[f64],
    phi: &[f64],
    tau: f64,
    closed: bool,
) -> Vec<CubicBezier> {
    let n = pts.len();
    let segs = if closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(segs);

    for k in 0..segs {
        let next = (k + 1) % n;
        let p0 = pts[k];
        let p3 = pts[next];
        let chord = p3 - p0;
        let unit = chord / d[k];

        let th = theta[k];
        let ph = phi[next];
        let alpha_len = d[k] * hobby_velocity(th, ph) / (3.0 * tau);
        let beta_len = d[k] * hobby_velocity(ph, th) / (3.0 * tau);

        let p1 = p0 + unit.rotate(th) * alpha_len;
        let p2 = p3 - unit.rotate(-ph) * beta_len;
        out.push(CubicBezier::new(p0, p1, p2, p3));
    }

    out
}

/// Hobby's (1986) empirical velocity function `rho(theta, phi)`.
fn hobby_velocity(theta: f64, phi: f64) -> f64 {
    let sqrt2 = std::f64::consts::SQRT_2;
    let sqrt5 = 5.0_f64.sqrt();
    let (st, ct) = theta.sin_cos();
    let (sp, cp) = phi.sin_cos();

    let num = 2.0 + sqrt2 * (st - sp / 16.0) * (sp - st / 16.0) * (ct - cp);
    let den = 1.0 + 0.5 * (sqrt5 - 1.0) * ct + 0.5 * (3.0 - sqrt5) * cp;
    if den.abs() > 1e-12 {
        (num / den).clamp(0.1, 4.0)
    } else {
        1.0
    }
}

/// Wrap angle into `(-PI, PI]`.
fn wrap_angle(mut a: f64) -> f64 {
    let tau = 2.0 * PI;
    while a <= -PI {
        a += tau;
    }
    while a > PI {
        a -= tau;
    }
    a
}

/// Thomas algorithm for strictly diagonally dominant tridiagonal systems.
fn solve_tridiagonal(a: &[f64], b: &[f64], c: &[f64], rhs: &[f64]) -> Vec<f64> {
    let n = b.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![if b[0].abs() > 1e-15 {
            rhs[0] / b[0]
        } else {
            0.0
        }];
    }
    let mut c_prime = vec![0.0; n];
    let mut d_prime = vec![0.0; n];

    let denom0 = if b[0].abs() > 1e-15 { b[0] } else { 1.0 };
    c_prime[0] = c[0] / denom0;
    d_prime[0] = rhs[0] / denom0;

    for i in 1..n {
        let m = b[i] - a[i] * c_prime[i - 1];
        let denom = if m.abs() > 1e-15 { m } else { 1.0 };
        c_prime[i] = c[i] / denom;
        d_prime[i] = (rhs[i] - a[i] * d_prime[i - 1]) / denom;
    }

    let mut x = vec![0.0; n];
    x[n - 1] = d_prime[n - 1];
    for i in (0..n - 1).rev() {
        x[i] = d_prime[i] - c_prime[i] * x[i + 1];
    }
    x
}

/// Sherman-Morrison solver for cyclic tridiagonal systems.
fn solve_cyclic_tridiagonal(a: &[f64], b: &[f64], c: &[f64], rhs: &[f64]) -> Vec<f64> {
    let n = b.len();
    if n <= 2 {
        return solve_tridiagonal(a, b, c, rhs);
    }

    let gamma = -b[0];
    let mut bb = b.to_vec();
    bb[0] = b[0] - gamma;
    bb[n - 1] = b[n - 1] - (a[0] * c[n - 1]) / gamma;

    let mut aa = a.to_vec();
    let mut cc = c.to_vec();
    aa[0] = 0.0;
    cc[n - 1] = 0.0;

    let y = solve_tridiagonal(&aa, &bb, &cc, rhs);

    let mut u = vec![0.0; n];
    u[0] = gamma;
    u[n - 1] = c[n - 1];
    let z = solve_tridiagonal(&aa, &bb, &cc, &u);

    let fact_num = y[0] + (a[0] / gamma) * y[n - 1];
    let fact_den = 1.0 + z[0] + (a[0] / gamma) * z[n - 1];
    let factor = if fact_den.abs() > 1e-15 {
        fact_num / fact_den
    } else {
        0.0
    };

    (0..n).map(|i| y[i] - factor * z[i]).collect()
}

fn sanitize_tolerance(tolerance: f64) -> f64 {
    if tolerance.is_finite() && tolerance > 1e-7 {
        tolerance
    } else {
        0.25
    }
}

fn gl16_integrate<F: Fn(f64) -> f64>(f: &F, a: f64, b: f64) -> f64 {
    let mid = 0.5 * (a + b);
    let half = 0.5 * (b - a);
    let mut sum = 0.0;
    for &(node, weight) in &GL16_HALF {
        let dx = half * node;
        sum += weight * (f(mid - dx) + f(mid + dx));
    }
    half * sum
}

fn adaptive_gl16<F: Fn(f64) -> f64>(f: F, a: f64, b: f64, tol: f64, depth: usize) -> f64 {
    let whole = gl16_integrate(&f, a, b);
    adaptive_gl16_rec(&f, a, b, whole, tol, depth)
}

fn adaptive_gl16_rec<F: Fn(f64) -> f64>(
    f: &F,
    a: f64,
    b: f64,
    whole: f64,
    tol: f64,
    depth: usize,
) -> f64 {
    let mid = 0.5 * (a + b);
    let left = gl16_integrate(f, a, mid);
    let right = gl16_integrate(f, mid, b);
    let combined = left + right;
    if depth >= MAX_ARC_DEPTH || (combined - whole).abs() <= tol.max(1e-13 * combined.abs()) {
        return combined;
    }
    adaptive_gl16_rec(f, a, mid, left, tol * 0.5, depth + 1)
        + adaptive_gl16_rec(f, mid, b, right, tol * 0.5, depth + 1)
}

fn invert_arc_length<F, D>(target_s: f64, total_s: f64, arc_len: F, speed: D) -> f64
where
    F: Fn(f64) -> f64,
    D: Fn(f64) -> f64,
{
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    let mut t = (target_s / total_s).clamp(0.0, 1.0);
    let tol = 1e-11 * total_s.max(1.0);

    for _ in 0..32 {
        let err = arc_len(t) - target_s;
        if err.abs() <= tol {
            return t;
        }
        if err < 0.0 {
            lo = t;
        } else {
            hi = t;
        }
        let sp = speed(t);
        let newton = if sp > 1e-12 { t - err / sp } else { -1.0 };
        if newton > lo && newton < hi {
            t = newton;
        } else {
            t = 0.5 * (lo + hi);
        }
    }
    t
}

fn push_cubic_axis_extrema(p0: f64, p1: f64, p2: f64, p3: f64, out: &mut Vec<f64>) {
    // B'(t) = 3(a t^2 + b t + c)
    let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
    let b = 2.0 * (p0 - 2.0 * p1 + p2);
    let c = p1 - p0;
    solve_quadratic_unit_interval(a, b, c, out);
}

fn solve_quadratic_unit_interval(a: f64, b: f64, c: f64, out: &mut Vec<f64>) {
    const EPS: f64 = 1e-12;
    if a.abs() <= EPS {
        if b.abs() > EPS {
            let t = -c / b;
            if t > EPS && t < 1.0 - EPS {
                out.push(t);
            }
        }
        return;
    }
    let disc = b * b - 4.0 * a * c;
    if disc < -EPS {
        return;
    }
    let sqrt_d = disc.max(0.0).sqrt();
    // Citardauq / numerically stable quadratic formula.
    let q = -0.5 * (b + b.signum() * sqrt_d);
    if q.abs() > EPS {
        let t1 = q / a;
        let t2 = c / q;
        if t1 > EPS && t1 < 1.0 - EPS {
            out.push(t1);
        }
        if t2 > EPS && t2 < 1.0 - EPS {
            out.push(t2);
        }
    } else {
        let t1 = (-b - sqrt_d) / (2.0 * a);
        let t2 = (-b + sqrt_d) / (2.0 * a);
        if t1 > EPS && t1 < 1.0 - EPS {
            out.push(t1);
        }
        if t2 > EPS && t2 < 1.0 - EPS {
            out.push(t2);
        }
    }
}

fn sort_and_dedup_params(params: &mut Vec<f64>) {
    params.sort_by(f64::total_cmp);
    params.dedup_by(|a, b| (*a - *b).abs() <= 1e-9);
}

fn intersect_lines_clamped(
    p0: Point2,
    p1: Point2,
    q0: Point2,
    q1: Point2,
    fallback: Point2,
    max_dist: f64,
) -> Point2 {
    let d1 = p1 - p0;
    let d2 = q1 - q0;
    let denom = d1.cross(d2);
    if denom.abs() <= 1e-9 {
        return fallback;
    }
    let t = (q0 - p0).cross(d2) / denom;
    let hit = p0 + d1 * t;
    if hit.is_finite() && hit.distance(fallback) <= max_dist.max(1.0) {
        hit
    } else {
        fallback
    }
}

//! Clean-room Exact Planar Sweepline Polygon Boolean Engine, Polygon Offsetter,
//! Cubic Bezier Intersector & Smooth Spline Fitter (`boolean_pro`).
//!
//! 100% pure-Rust, zero `unsafe`, zero unconditional `std::time` (100% `wasm32`-safe).
//!
//! # Architecture
//! - [`sweepline_bool`]: Shewchuk-style adaptive exact orientation predicates (`orient2d`),
//!   exact planar subdivision with an `O(log k)` AVL sweep-status tree, Martinez-Rueda-Feito
//!   winding-number (`NonZero` & `EvenOdd`) inside/outside classification, collinear overlap
//!   merging, and pinch-safe boundary contour chaining.
//! - [`poly_offset`]: General polygon inflation/deflation engine supporting `Miter` (with
//!   `miter_limit`), `Round` (adaptive arc tolerance), and `Bevel` joins, negative-area
//!   inverted loop removal via sweepline positive-winding filtering, and hole-winding
//!   preservation.
//! - [`bezier_math`]: Exact quadratic & cubic Bezier toolkit with de Casteljau subdivision,
//!   analytical extremum/inflection roots (tight AABB), adaptive 5-point Gauss-Legendre
//!   arc-length quadrature & hybrid Newton/bisection inverse arc-length `t(s)` solver,
//!   Sederberg-Nishita fat-line Bezier-clipping curve-curve intersection finder, and
//!   global closest-point projection.
//! - [`spline_fit`]: Smooth curve fitting & vector simplification suite featuring
//!   centripetal/uniform/chordal Catmull-Rom, Cardinal & Kochanek-Bartels splines,
//!   John Hobby's aesthetic spline solver (`O(N)` tridiagonal Thomas & cyclic
//!   Sherman-Morrison algorithms), Philip J. Schneider's least-squares cubic Bezier
//!   ink-stroke fitter, and Ramer-Douglas-Peucker / Visvalingam-Whyatt simplification.

pub mod bezier_math;
pub mod poly_offset;
pub mod spline_fit;
pub mod sweepline_bool;

#[cfg(test)]
mod tests;

use std::f64::consts::TAU;

use crate::paint::{FillRule as PaintFillRule, PathCmd, PathVerb, Transform2D, VectorPath};
use crate::renderer::vector_engine::clipper::BooleanOp as LegacyBooleanOp;
use crate::units::RectPx;

pub use crate::renderer::vector_engine::curves::Point2;

pub use bezier_math::{
    ArcLengthTable, ClosestPointResult, CubicClassification, CubicCurve, CurveIntersection,
    CurveSample, LineIntersection, PathArcParam, QuadCurve, closest_point_cubic,
    closest_point_quad, dash_cubic_curve, flatten_cubic_adaptive, intersect_cubic_cubic,
    intersect_cubic_line, intersect_cubic_quad, intersect_quad_quad, solve_cubic, solve_quadratic,
};
pub use poly_offset::{
    EndCapStyle, JoinStyle, OffsetConfig, offset_multipolygon, offset_polygon, offset_polyline,
    offset_ring, offset_vector_path,
};
pub use spline_fit::{
    CatmullRomParam, FitReport, HobbyOptions, SchneiderConfig, beziers_to_vector_path,
    cardinal_spline_to_beziers, catmull_rom_to_beziers, chaikin_smooth, decimate_radial,
    fit_hobby_curve, fit_schneider_beziers, kochanek_bartels_to_beziers, simplify_rdp,
    simplify_visvalingam, solve_cyclic_tridiagonal_thomas, solve_tridiagonal_thomas,
};
pub use sweepline_bool::{
    SegmentIntersection, SweepBooleanOptions, SweepStats, boolean_op_sweepline,
    boolean_op_sweepline_with_stats, clean_self_intersections_positive, incircle_adaptive,
    orient2d, orient2d_exact, orient2d_sign, segment_intersection,
};

/// Default geometric coordinate snapping epsilon.
pub const DEFAULT_SNAP_EPS: f64 = 1e-9;

/// Default minimum polygon area threshold below which degenerate slivers are pruned.
pub const DEFAULT_AREA_EPS: f64 = 1e-10;

/// Default curve flattening tolerance in user-space pixels.
pub const DEFAULT_FLATTEN_TOL: f64 = 0.25;

// ============================================================================
// Core Enumerations: BooleanOp, FillRule, Winding
// ============================================================================

/// 2D planar polygon boolean set operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BooleanOp {
    /// Set union `A ∪ B`.
    Union,
    /// Set intersection `A ∩ B`.
    Intersection,
    /// Set difference `A \ B` (subject minus clip).
    Difference,
    /// Symmetric difference `(A \ B) ∪ (B \ A)`.
    Xor,
}

impl BooleanOp {
    /// Evaluate boolean set membership from subject and clip occupancy flags.
    #[inline]
    pub const fn eval(self, in_subject: bool, in_clip: bool) -> bool {
        match self {
            Self::Union => in_subject || in_clip,
            Self::Intersection => in_subject && in_clip,
            Self::Difference => in_subject && !in_clip,
            Self::Xor => in_subject ^ in_clip,
        }
    }

    /// Returns `true` if `A op B == B op A` for all polygons `A` and `B`.
    #[inline]
    pub const fn is_commutative(self) -> bool {
        matches!(self, Self::Union | Self::Intersection | Self::Xor)
    }

    /// Returns `true` if `A op A == A` for all polygons `A`.
    #[inline]
    pub const fn is_idempotent(self) -> bool {
        matches!(self, Self::Union | Self::Intersection)
    }
}

impl From<LegacyBooleanOp> for BooleanOp {
    #[inline]
    fn from(op: LegacyBooleanOp) -> Self {
        match op {
            LegacyBooleanOp::Union => Self::Union,
            LegacyBooleanOp::Intersection => Self::Intersection,
            LegacyBooleanOp::Difference => Self::Difference,
            LegacyBooleanOp::Xor => Self::Xor,
        }
    }
}

impl From<BooleanOp> for LegacyBooleanOp {
    #[inline]
    fn from(op: BooleanOp) -> Self {
        match op {
            BooleanOp::Union => Self::Union,
            BooleanOp::Intersection => Self::Intersection,
            BooleanOp::Difference => Self::Difference,
            BooleanOp::Xor => Self::Xor,
        }
    }
}

/// Polygon interior fill rule governing how integer winding numbers map to inside/outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FillRule {
    /// Non-zero winding rule: a point is inside iff its winding number is `!= 0`.
    #[default]
    NonZero,
    /// Even-odd parity rule: a point is inside iff its winding number is odd.
    EvenOdd,
}

impl FillRule {
    /// Determine whether an integer winding number represents an interior region.
    #[inline]
    pub const fn is_filled(self, winding: i32) -> bool {
        match self {
            Self::NonZero => winding != 0,
            Self::EvenOdd => (winding & 1) != 0,
        }
    }
}

impl From<PaintFillRule> for FillRule {
    #[inline]
    fn from(rule: PaintFillRule) -> Self {
        match rule {
            PaintFillRule::NonZero => Self::NonZero,
            PaintFillRule::EvenOdd => Self::EvenOdd,
        }
    }
}

impl From<FillRule> for PaintFillRule {
    #[inline]
    fn from(rule: FillRule) -> Self {
        match rule {
            FillRule::NonZero => Self::NonZero,
            FillRule::EvenOdd => Self::EvenOdd,
        }
    }
}

/// Orientation of a closed 2D ring in standard Cartesian coordinates (`+X` right, `+Y` up).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Winding {
    /// Counter-clockwise (positive signed area; canonical outer boundary).
    Ccw,
    /// Clockwise (negative signed area; canonical hole boundary).
    Cw,
    /// Degenerate (zero or near-zero signed area).
    Degenerate,
}

impl Winding {
    /// Return the reversed winding orientation.
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Ccw => Self::Cw,
            Self::Cw => Self::Ccw,
            Self::Degenerate => Self::Degenerate,
        }
    }
}

// ============================================================================
// Axis-Aligned Bounding Box (BBox2D)
// ============================================================================

/// Double-precision 2D axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox2D {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Default for BBox2D {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl BBox2D {
    /// Empty sentinel bounding box (`min = +inf`, `max = -inf`).
    pub const EMPTY: Self = Self {
        min_x: f64::INFINITY,
        min_y: f64::INFINITY,
        max_x: f64::NEG_INFINITY,
        max_y: f64::NEG_INFINITY,
    };

    /// Construct a bounding box from explicit bounds.
    #[inline]
    pub const fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    /// Construct a degenerate single-point bounding box.
    #[inline]
    pub const fn from_point(p: Point2) -> Self {
        Self {
            min_x: p.x,
            min_y: p.y,
            max_x: p.x,
            max_y: p.y,
        }
    }

    /// Construct the tight bounding box enclosing two points.
    #[inline]
    pub fn from_segment(a: Point2, b: Point2) -> Self {
        Self {
            min_x: a.x.min(b.x),
            min_y: a.y.min(b.y),
            max_x: a.x.max(b.x),
            max_y: a.y.max(b.y),
        }
    }

    /// Construct the tight bounding box enclosing a slice of points.
    pub fn from_points(pts: &[Point2]) -> Self {
        let mut bb = Self::EMPTY;
        for &p in pts {
            bb.include_point(p);
        }
        bb
    }

    /// Returns `true` if this bounding box is non-empty and finite.
    #[inline]
    pub fn is_valid(&self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
            && self.min_x <= self.max_x
            && self.min_y <= self.max_y
    }

    /// Expand this box in place to enclose `p`.
    #[inline]
    pub fn include_point(&mut self, p: Point2) {
        if !p.is_finite() {
            return;
        }
        if p.x < self.min_x {
            self.min_x = p.x;
        }
        if p.y < self.min_y {
            self.min_y = p.y;
        }
        if p.x > self.max_x {
            self.max_x = p.x;
        }
        if p.y > self.max_y {
            self.max_y = p.y;
        }
    }

    /// Return the union of two bounding boxes.
    #[inline]
    pub fn union(&self, other: &Self) -> Self {
        if !self.is_valid() {
            return *other;
        }
        if !other.is_valid() {
            return *self;
        }
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    /// Return the intersection of two bounding boxes, or `None` if disjoint.
    #[inline]
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        if !self.is_valid() || !other.is_valid() {
            return None;
        }
        let min_x = self.min_x.max(other.min_x);
        let min_y = self.min_y.max(other.min_y);
        let max_x = self.max_x.min(other.max_x);
        let max_y = self.max_y.min(other.max_y);
        if min_x <= max_x && min_y <= max_y {
            Some(Self {
                min_x,
                min_y,
                max_x,
                max_y,
            })
        } else {
            None
        }
    }

    /// Test whether two bounding boxes overlap (including touching boundaries within `eps`).
    #[inline]
    pub fn overlaps_with_tol(&self, other: &Self, eps: f64) -> bool {
        if !self.is_valid() || !other.is_valid() {
            return false;
        }
        self.min_x <= other.max_x + eps
            && self.max_x + eps >= other.min_x
            && self.min_y <= other.max_y + eps
            && self.max_y + eps >= other.min_y
    }

    /// Test whether two bounding boxes overlap (including touching edges).
    #[inline]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.overlaps_with_tol(other, 0.0)
    }

    /// Test whether `p` lies inside or on the boundary of this box.
    #[inline]
    pub fn contains_point(&self, p: Point2) -> bool {
        self.is_valid()
            && p.x >= self.min_x
            && p.x <= self.max_x
            && p.y >= self.min_y
            && p.y <= self.max_y
    }

    /// Test whether `other` is completely contained inside `self` (with tolerance `eps`).
    #[inline]
    pub fn contains_box(&self, other: &Self, eps: f64) -> bool {
        self.is_valid()
            && other.is_valid()
            && self.min_x - eps <= other.min_x
            && self.min_y - eps <= other.min_y
            && self.max_x + eps >= other.max_x
            && self.max_y + eps >= other.max_y
    }

    /// Expand this box uniformly outward on all four sides by `margin`.
    #[inline]
    pub fn expand(&self, margin: f64) -> Self {
        if !self.is_valid() {
            return *self;
        }
        Self {
            min_x: self.min_x - margin,
            min_y: self.min_y - margin,
            max_x: self.max_x + margin,
            max_y: self.max_y + margin,
        }
    }

    #[inline]
    pub fn width(&self) -> f64 {
        if self.is_valid() {
            self.max_x - self.min_x
        } else {
            0.0
        }
    }

    #[inline]
    pub fn height(&self) -> f64 {
        if self.is_valid() {
            self.max_y - self.min_y
        } else {
            0.0
        }
    }

    #[inline]
    pub fn area(&self) -> f64 {
        self.width() * self.height()
    }

    #[inline]
    pub fn perimeter(&self) -> f64 {
        2.0 * (self.width() + self.height())
    }

    #[inline]
    pub fn center(&self) -> Point2 {
        Point2::new(
            0.5 * (self.min_x + self.max_x),
            0.5 * (self.min_y + self.max_y),
        )
    }

    /// Minimum squared Euclidean distance from `p` to any point inside or on this box.
    #[inline]
    pub fn distance_sq_to_point(&self, p: Point2) -> f64 {
        if !self.is_valid() {
            return f64::INFINITY;
        }
        let dx = if p.x < self.min_x {
            self.min_x - p.x
        } else if p.x > self.max_x {
            p.x - self.max_x
        } else {
            0.0
        };
        let dy = if p.y < self.min_y {
            self.min_y - p.y
        } else if p.y > self.max_y {
            p.y - self.max_y
        } else {
            0.0
        };
        dx * dx + dy * dy
    }

    /// Convert to crate [`RectPx`].
    #[inline]
    pub fn to_rect_px(&self) -> RectPx {
        if !self.is_valid() {
            return RectPx {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            };
        }
        RectPx {
            x: self.min_x,
            y: self.min_y,
            width: self.width(),
            height: self.height(),
        }
    }
}

// ============================================================================
// Ring2D: Closed Contour Ring
// ============================================================================

/// A closed 2D polygonal ring (implicit closing edge from `vertices.last()` to `vertices[0]`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Ring2D {
    pub vertices: Vec<Point2>,
}

impl Ring2D {
    /// Create an empty ring.
    pub fn new() -> Self {
        Self {
            vertices: Vec::new(),
        }
    }

    /// Create a ring from an explicit list of vertices (strips duplicate closing endpoint).
    pub fn from_points(mut pts: Vec<Point2>) -> Self {
        pts.retain(|p| p.is_finite());
        let mut ring = Self { vertices: pts };
        ring.remove_consecutive_duplicates(1e-12);
        ring
    }

    /// Create a ring from a slice of `(x, y)` coordinate tuples.
    pub fn from_tuples(pts: &[(f64, f64)]) -> Self {
        Self::from_points(pts.iter().map(|&(x, y)| Point2::new(x, y)).collect())
    }

    /// Number of vertices in the ring.
    #[inline]
    pub fn len(&self) -> usize {
        self.vertices.len()
    }

    /// Returns `true` if the ring has fewer than 3 vertices.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.vertices.len() < 3
    }

    /// Remove consecutive duplicate vertices (including wrap-around `last == first`).
    pub fn remove_consecutive_duplicates(&mut self, eps: f64) {
        let eps_sq = eps * eps;
        let mut out: Vec<Point2> = Vec::with_capacity(self.vertices.len());
        for &p in &self.vertices {
            if !p.is_finite() {
                continue;
            }
            if let Some(&prev) = out.last()
                && prev.distance_sq(p) <= eps_sq
            {
                continue;
            }
            out.push(p);
        }
        while out.len() >= 2 {
            let first = out[0];
            let last = out[out.len() - 1];
            if first.distance_sq(last) <= eps_sq {
                out.pop();
            } else {
                break;
            }
        }
        self.vertices = out;
    }

    /// Remove consecutive duplicates and collinear/spike intermediate vertices.
    pub fn clean(&mut self, eps: f64) {
        self.remove_consecutive_duplicates(eps);
        let eps_sq = eps * eps;
        let ang_eps = eps.min(1e-9);
        let mut changed = true;
        let mut guard = 0usize;
        while changed && self.vertices.len() >= 3 && guard < 16 {
            changed = false;
            guard += 1;
            let n = self.vertices.len();
            let mut next = Vec::with_capacity(n);
            for i in 0..n {
                let prev = self.vertices[(i + n - 1) % n];
                let curr = self.vertices[i];
                let after = self.vertices[(i + 1) % n];
                if prev.distance_sq(curr) <= eps_sq {
                    changed = true;
                    continue;
                }
                let v1 = curr - prev;
                let v2 = after - curr;
                let l1 = v1.length();
                let l2 = v2.length();
                if l1 <= eps || l2 <= eps {
                    changed = true;
                    continue;
                }
                let cross = v1.cross(v2).abs();
                // Drop strictly collinear or 180-degree spike vertex.
                if cross <= ang_eps * l1 * l2 {
                    changed = true;
                    continue;
                }
                next.push(curr);
            }
            self.vertices = next;
            self.remove_consecutive_duplicates(eps);
        }
    }

    /// Return a cleaned copy of this ring.
    pub fn cleaned(&self, eps: f64) -> Self {
        let mut copy = self.clone();
        copy.clean(eps);
        copy
    }

    /// Exact signed shoelace area (positive = CCW, negative = CW).
    /// Uses centroid shifting to avoid catastrophic cancellation far from the origin.
    pub fn signed_area(&self) -> f64 {
        let n = self.vertices.len();
        if n < 3 {
            return 0.0;
        }
        let origin = self.vertices[0];
        let mut sum = 0.0;
        for i in 0..n {
            let a = self.vertices[i] - origin;
            let b = self.vertices[(i + 1) % n] - origin;
            sum += a.cross(b);
        }
        0.5 * sum
    }

    /// Unsigned area of the ring.
    #[inline]
    pub fn area(&self) -> f64 {
        self.signed_area().abs()
    }

    /// Total perimeter length around all edges of the closed ring.
    pub fn perimeter(&self) -> f64 {
        let n = self.vertices.len();
        if n < 2 {
            return 0.0;
        }
        let mut total = 0.0;
        for i in 0..n {
            total += self.vertices[i].distance(self.vertices[(i + 1) % n]);
        }
        total
    }

    /// Determine the winding orientation of the ring.
    #[inline]
    pub fn winding(&self) -> Winding {
        let sa = self.signed_area();
        if sa > DEFAULT_AREA_EPS {
            Winding::Ccw
        } else if sa < -DEFAULT_AREA_EPS {
            Winding::Cw
        } else {
            Winding::Degenerate
        }
    }

    /// Reverse vertex order in place.
    #[inline]
    pub fn reverse(&mut self) {
        self.vertices.reverse();
    }

    /// Ensure the ring has the requested winding orientation (`Ccw` or `Cw`).
    pub fn ensure_winding(&mut self, desired: Winding) {
        if desired == Winding::Degenerate || self.vertices.len() < 3 {
            return;
        }
        let current = self.winding();
        if current != Winding::Degenerate && current != desired {
            self.vertices.reverse();
        }
    }

    /// Tight axis-aligned bounding box of the ring.
    #[inline]
    pub fn bbox(&self) -> BBox2D {
        BBox2D::from_points(&self.vertices)
    }

    /// Exact area-weighted geometric centroid of the ring (falls back to vertex average if zero-area).
    pub fn centroid(&self) -> Point2 {
        let n = self.vertices.len();
        if n == 0 {
            return Point2::ZERO;
        }
        if n < 3 {
            let mut sx = 0.0;
            let mut sy = 0.0;
            for &p in &self.vertices {
                sx += p.x;
                sy += p.y;
            }
            return Point2::new(sx / n as f64, sy / n as f64);
        }
        let origin = self.vertices[0];
        let mut a2 = 0.0;
        let mut cx = 0.0;
        let mut cy = 0.0;
        for i in 0..n {
            let p0 = self.vertices[i] - origin;
            let p1 = self.vertices[(i + 1) % n] - origin;
            let cross = p0.cross(p1);
            a2 += cross;
            cx += (p0.x + p1.x) * cross;
            cy += (p0.y + p1.y) * cross;
        }
        if a2.abs() <= 1e-18 {
            let mut sx = 0.0;
            let mut sy = 0.0;
            for &p in &self.vertices {
                sx += p.x;
                sy += p.y;
            }
            return Point2::new(sx / n as f64, sy / n as f64);
        }
        Point2::new(origin.x + cx / (3.0 * a2), origin.y + cy / (3.0 * a2))
    }

    /// Test whether this ring is strictly convex (all turns have the same sign).
    pub fn is_convex(&self) -> bool {
        let n = self.vertices.len();
        if n < 3 {
            return false;
        }
        let mut sign = 0i8;
        for i in 0..n {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];
            let c = self.vertices[(i + 2) % n];
            let s = sweepline_bool::orient2d_sign(a, b, c);
            if s != 0 {
                if sign == 0 {
                    sign = s;
                } else if sign != s {
                    return false;
                }
            }
        }
        sign != 0
    }

    /// Compute the exact integer winding number of `pt` with respect to this closed ring
    /// using the exact Shewchuk `orient2d` predicate (Sunday's algorithm).
    pub fn winding_number(&self, pt: Point2) -> i32 {
        let n = self.vertices.len();
        if n < 3 {
            return 0;
        }
        let mut wn = 0i32;
        for i in 0..n {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];
            if a.y <= pt.y {
                if b.y > pt.y && sweepline_bool::orient2d_sign(a, b, pt) > 0 {
                    wn += 1;
                }
            } else if b.y <= pt.y && sweepline_bool::orient2d_sign(a, b, pt) < 0 {
                wn -= 1;
            }
        }
        wn
    }

    /// Test whether `pt` lies on any edge of this ring within distance `eps`.
    pub fn point_on_boundary(&self, pt: Point2, eps: f64) -> bool {
        let n = self.vertices.len();
        if n < 2 {
            return false;
        }
        let eps_sq = eps * eps;
        for i in 0..n {
            let a = self.vertices[i];
            let b = self.vertices[(i + 1) % n];
            if point_to_segment_dist_sq(pt, a, b) <= eps_sq {
                return true;
            }
        }
        false
    }

    /// Test whether `pt` lies inside this ring under the specified [`FillRule`].
    pub fn contains_point(&self, pt: Point2, rule: FillRule) -> bool {
        if !self.bbox().contains_point(pt) {
            return false;
        }
        rule.is_filled(self.winding_number(pt))
    }

    /// Find an interior probe point guaranteed to lie strictly inside a simple non-degenerate ring.
    /// Useful for robust hole-parent classification even for concave/C-shaped rings.
    pub fn interior_probe_point(&self) -> Option<Point2> {
        let n = self.vertices.len();
        if n < 3 {
            return None;
        }
        // Fast path: check centroid first.
        let c = self.centroid();
        if self.winding_number(c) != 0 && !self.point_on_boundary(c, 1e-10) {
            return Some(c);
        }
        // Scan an ear triangle midpoint (for any simple polygon, a convex vertex ear exists).
        let is_ccw = self.signed_area() > 0.0;
        for i in 0..n {
            let prev = self.vertices[(i + n - 1) % n];
            let curr = self.vertices[i];
            let next = self.vertices[(i + 1) % n];
            let o = sweepline_bool::orient2d(prev, curr, next);
            if (is_ccw && o > 0.0) || (!is_ccw && o < 0.0) {
                // Probe at progressively tighter fractions toward the corner.
                for &alpha in &[0.333_333_333_333_333_3, 0.1, 0.01, 1e-4] {
                    let mid = prev.lerp(next, 0.5);
                    let probe = curr.lerp(mid, alpha);
                    if self.winding_number(probe) != 0 && !self.point_on_boundary(probe, 1e-11) {
                        return Some(probe);
                    }
                }
            }
        }
        // Fallback: horizontal ray midpoint at the median vertex y.
        let mut ys: Vec<f64> = self.vertices.iter().map(|p| p.y).collect();
        ys.sort_by(f64::total_cmp);
        for w in ys.windows(2) {
            if w[1] - w[0] > 1e-11 {
                let y_mid = 0.5 * (w[0] + w[1]);
                let mut xs = Vec::new();
                for i in 0..n {
                    let a = self.vertices[i];
                    let b = self.vertices[(i + 1) % n];
                    if (a.y <= y_mid && b.y > y_mid) || (b.y <= y_mid && a.y > y_mid) {
                        let t = (y_mid - a.y) / (b.y - a.y);
                        xs.push(a.x + t * (b.x - a.x));
                    }
                }
                xs.sort_by(f64::total_cmp);
                if xs.len() >= 2 {
                    let probe = Point2::new(0.5 * (xs[0] + xs[1]), y_mid);
                    if self.winding_number(probe) != 0 {
                        return Some(probe);
                    }
                }
            }
        }
        self.vertices.first().copied()
    }

    /// Minimum Euclidean distance from `pt` to any edge of this ring.
    pub fn distance_to_boundary(&self, pt: Point2) -> f64 {
        let n = self.vertices.len();
        if n == 0 {
            return f64::INFINITY;
        }
        if n == 1 {
            return pt.distance(self.vertices[0]);
        }
        let mut best_sq = f64::INFINITY;
        for i in 0..n {
            let d2 = point_to_segment_dist_sq(pt, self.vertices[i], self.vertices[(i + 1) % n]);
            if d2 < best_sq {
                best_sq = d2;
            }
        }
        best_sq.sqrt()
    }

    /// Return a translated copy of this ring.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        Self {
            vertices: self
                .vertices
                .iter()
                .map(|&p| Point2::new(p.x + dx, p.y + dy))
                .collect(),
        }
    }

    /// Return an affine-transformed copy of this ring.
    pub fn transformed(&self, xf: &Transform2D) -> Self {
        Self {
            vertices: self
                .vertices
                .iter()
                .map(|&p| {
                    let (nx, ny) = xf.transform_point(p.x, p.y);
                    Point2::new(nx, ny)
                })
                .collect(),
        }
    }

    /// Simplify this closed ring using Ramer-Douglas-Peucker with distance tolerance `eps`.
    pub fn simplified(&self, eps: f64) -> Self {
        let pts = spline_fit::simplify_rdp(&self.vertices, eps, true);
        Self::from_points(pts)
    }

    /// Append this ring's verbs to a [`VectorPath`].
    pub fn append_to_vector_path(&self, path: &mut VectorPath) {
        if self.vertices.len() < 3 {
            return;
        }
        let first = self.vertices[0];
        path.move_to(first.x, first.y);
        for &p in &self.vertices[1..] {
            path.line_to(p.x, p.y);
        }
        path.close();
    }
}

/// Squared distance from point `p` to line segment `[a, b]`.
#[inline]
pub(crate) fn point_to_segment_dist_sq(p: Point2, a: Point2, b: Point2) -> f64 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-24 {
        return p.distance_sq(a);
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    let proj = a + ab * t;
    p.distance_sq(proj)
}

// ============================================================================
// Poly2D: Polygon with Outer Boundary + Zero or More Holes
// ============================================================================

/// A single 2D polygon consisting of one CCW outer boundary ring and zero or more CW hole rings.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Poly2D {
    /// Outer boundary contour (canonical CCW winding, positive signed area).
    pub outer: Ring2D,
    /// Interior hole contours (canonical CW winding, negative signed area).
    pub holes: Vec<Ring2D>,
}

impl Poly2D {
    /// Construct a polygon from an outer ring and optional holes, normalizing windings
    /// (outer -> CCW, holes -> CW).
    pub fn new(mut outer: Ring2D, mut holes: Vec<Ring2D>) -> Self {
        outer.ensure_winding(Winding::Ccw);
        for hole in &mut holes {
            hole.ensure_winding(Winding::Cw);
        }
        holes.retain(|h| h.vertices.len() >= 3 && h.area() > DEFAULT_AREA_EPS);
        Self { outer, holes }
    }

    /// Construct a simple polygon without holes from a [`Ring2D`].
    pub fn from_outer(outer: Ring2D) -> Self {
        Self::new(outer, Vec::new())
    }

    /// Construct a simple polygon from a list of vertices (automatically normalized to CCW).
    pub fn from_points(pts: Vec<Point2>) -> Self {
        Self::from_outer(Ring2D::from_points(pts))
    }

    /// Construct a simple polygon from `(x, y)` coordinate tuples.
    pub fn from_tuples(pts: &[(f64, f64)]) -> Self {
        Self::from_outer(Ring2D::from_tuples(pts))
    }

    /// Construct an axis-aligned CCW rectangle `[x, x + width] × [y, y + height]`.
    pub fn from_rect(x: f64, y: f64, width: f64, height: f64) -> Self {
        if width <= 0.0 || height <= 0.0 || !x.is_finite() || !y.is_finite() {
            return Self::default();
        }
        Self::from_points(vec![
            Point2::new(x, y),
            Point2::new(x + width, y),
            Point2::new(x + width, y + height),
            Point2::new(x, y + height),
        ])
    }

    /// Construct a regular CCW `sides`-gon inscribed in a circle of radius `radius` centered at `center`.
    pub fn from_regular_ngon(center: Point2, radius: f64, sides: usize) -> Self {
        if sides < 3 || radius <= 0.0 || !radius.is_finite() || !center.is_finite() {
            return Self::default();
        }
        let mut pts = Vec::with_capacity(sides);
        for i in 0..sides {
            let angle = TAU * (i as f64) / (sides as f64);
            let (s, c) = angle.sin_cos();
            pts.push(Point2::new(center.x + radius * c, center.y + radius * s));
        }
        Self::from_points(pts)
    }

    /// Construct a CCW circle polygon approximation with `segments` vertices.
    pub fn from_circle(center: Point2, radius: f64, segments: usize) -> Self {
        Self::from_regular_ngon(center, radius, segments.max(8))
    }

    /// Construct a CCW ellipse polygon approximation.
    pub fn from_ellipse(center: Point2, rx: f64, ry: f64, segments: usize) -> Self {
        let n = segments.max(8);
        if rx <= 0.0 || ry <= 0.0 || !rx.is_finite() || !ry.is_finite() {
            return Self::default();
        }
        let mut pts = Vec::with_capacity(n);
        for i in 0..n {
            let angle = TAU * (i as f64) / (n as f64);
            let (s, c) = angle.sin_cos();
            pts.push(Point2::new(center.x + rx * c, center.y + ry * s));
        }
        Self::from_points(pts)
    }

    /// Construct a CCW `points`-pointed star alternating between `outer_r` and `inner_r`.
    pub fn from_star(center: Point2, outer_r: f64, inner_r: f64, points: usize) -> Self {
        if points < 3 || outer_r <= 0.0 || inner_r <= 0.0 {
            return Self::default();
        }
        let total = points * 2;
        let mut pts = Vec::with_capacity(total);
        for i in 0..total {
            let r = if (i & 1) == 0 { outer_r } else { inner_r };
            let angle = TAU * (i as f64) / (total as f64);
            let (s, c) = angle.sin_cos();
            pts.push(Point2::new(center.x + r * c, center.y + r * s));
        }
        Self::from_points(pts)
    }

    /// Attach a hole ring (automatically normalized to CW winding).
    pub fn with_hole(mut self, mut hole: Ring2D) -> Self {
        hole.ensure_winding(Winding::Cw);
        if hole.vertices.len() >= 3 && hole.area() > DEFAULT_AREA_EPS {
            self.holes.push(hole);
        }
        self
    }

    /// Add a hole ring in place (automatically normalized to CW winding).
    pub fn add_hole(&mut self, mut hole: Ring2D) {
        hole.ensure_winding(Winding::Cw);
        if hole.vertices.len() >= 3 && hole.area() > DEFAULT_AREA_EPS {
            self.holes.push(hole);
        }
    }

    /// Returns `true` if the outer ring is empty or has zero area.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.outer.is_empty() || self.outer.area() <= DEFAULT_AREA_EPS
    }

    /// Net signed area (`outer.signed_area() + sum(hole.signed_area())`).
    /// For a canonical `Poly2D`, this equals `outer.area() - sum(hole.area())`.
    pub fn signed_area(&self) -> f64 {
        let mut total = self.outer.signed_area();
        for h in &self.holes {
            total += h.signed_area();
        }
        total
    }

    /// Net positive area of the polygon (outer area minus total hole area).
    #[inline]
    pub fn area(&self) -> f64 {
        self.signed_area().max(0.0)
    }

    /// Total boundary perimeter (outer perimeter plus all hole perimeters).
    pub fn perimeter(&self) -> f64 {
        let mut total = self.outer.perimeter();
        for h in &self.holes {
            total += h.perimeter();
        }
        total
    }

    /// Tight bounding box of the polygon (determined by its outer ring).
    #[inline]
    pub fn bbox(&self) -> BBox2D {
        self.outer.bbox()
    }

    /// Area-weighted centroid accounting for holes.
    pub fn centroid(&self) -> Point2 {
        let oa = self.outer.signed_area();
        let oc = self.outer.centroid();
        let mut total_area = oa;
        let mut wx = oc.x * oa;
        let mut wy = oc.y * oa;
        for h in &self.holes {
            let ha = h.signed_area();
            let hc = h.centroid();
            total_area += ha;
            wx += hc.x * ha;
            wy += hc.y * ha;
        }
        if total_area.abs() <= 1e-18 {
            oc
        } else {
            Point2::new(wx / total_area, wy / total_area)
        }
    }

    /// Test whether `pt` lies inside the polygon (inside outer ring and outside all holes).
    pub fn contains_point(&self, pt: Point2) -> bool {
        if !self.outer.contains_point(pt, FillRule::NonZero) {
            return false;
        }
        for h in &self.holes {
            if h.contains_point(pt, FillRule::NonZero) {
                return false;
            }
        }
        true
    }

    /// Find an interior probe point guaranteed to lie strictly inside `self.outer` and
    /// strictly outside all `self.holes`.
    pub fn interior_probe_point(&self) -> Option<Point2> {
        if self.outer.vertices.len() < 3 {
            return None;
        }
        if self.holes.is_empty() {
            return self.outer.interior_probe_point();
        }
        if let Some(p) = self.outer.interior_probe_point()
            && self.contains_point(p)
            && self.distance_to_boundary(p) > 1e-11
        {
            return Some(p);
        }
        // Scan horizontal mid-slab lines between consecutive sorted vertex Y coordinates across
        // outer and all holes; any non-degenerate polygon with holes has at least one filled span.
        let mut ys: Vec<f64> = self.outer.vertices.iter().map(|v| v.y).collect();
        for h in &self.holes {
            ys.extend(h.vertices.iter().map(|v| v.y));
        }
        ys.sort_by(f64::total_cmp);
        ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-11);

        let mut best: Option<(f64, Point2)> = None;
        for w in ys.windows(2) {
            if w[1] - w[0] <= 1e-11 {
                continue;
            }
            let y_mid = 0.5 * (w[0] + w[1]);
            let mut xs: Vec<f64> = Vec::new();
            for ring in std::iter::once(&self.outer).chain(self.holes.iter()) {
                let n = ring.vertices.len();
                for i in 0..n {
                    let a = ring.vertices[i];
                    let b = ring.vertices[(i + 1) % n];
                    if (a.y <= y_mid && b.y > y_mid) || (b.y <= y_mid && a.y > y_mid) {
                        let t = (y_mid - a.y) / (b.y - a.y);
                        xs.push(a.x + t * (b.x - a.x));
                    }
                }
            }
            xs.sort_by(f64::total_cmp);
            for span in xs.windows(2) {
                if span[1] - span[0] <= 1e-11 {
                    continue;
                }
                let probe = Point2::new(0.5 * (span[0] + span[1]), y_mid);
                if self.contains_point(probe) {
                    let clearance = self.distance_to_boundary(probe);
                    if best.is_none_or(|(d, _)| clearance > d) {
                        best = Some((clearance, probe));
                    }
                }
            }
        }
        best.map(|(_, p)| p)
    }

    /// Minimum Euclidean distance from `pt` to any boundary edge (outer or holes).
    pub fn distance_to_boundary(&self, pt: Point2) -> f64 {
        let mut best = self.outer.distance_to_boundary(pt);
        for h in &self.holes {
            let d = h.distance_to_boundary(pt);
            if d < best {
                best = d;
            }
        }
        best
    }

    /// Clean and normalize winding orientations of outer ring (CCW) and all holes (CW).
    pub fn normalize(&mut self, eps: f64) {
        self.outer.clean(eps);
        self.outer.ensure_winding(Winding::Ccw);
        for h in &mut self.holes {
            h.clean(eps);
            h.ensure_winding(Winding::Cw);
        }
        self.holes
            .retain(|h| h.vertices.len() >= 3 && h.area() > DEFAULT_AREA_EPS);
    }

    /// Return a translated copy of this polygon.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        Self {
            outer: self.outer.translated(dx, dy),
            holes: self.holes.iter().map(|h| h.translated(dx, dy)).collect(),
        }
    }

    /// Return an affine-transformed copy of this polygon, preserving canonical windings
    /// even under negative-determinant reflections.
    pub fn transformed(&self, xf: &Transform2D) -> Self {
        let outer = self.outer.transformed(xf);
        let holes = self.holes.iter().map(|h| h.transformed(xf)).collect();
        Self::new(outer, holes)
    }

    /// Iterate over all rings (outer ring first, followed by all hole rings).
    pub fn all_rings(&self) -> impl Iterator<Item = &Ring2D> {
        std::iter::once(&self.outer).chain(self.holes.iter())
    }

    /// Total vertex count across outer ring and all holes.
    pub fn vertex_count(&self) -> usize {
        self.outer.len() + self.holes.iter().map(Ring2D::len).sum::<usize>()
    }

    /// Convert to a [`VectorPath`].
    pub fn to_vector_path(&self) -> VectorPath {
        let mut path = VectorPath::with_capacity(self.vertex_count() + self.holes.len() + 2);
        self.outer.append_to_vector_path(&mut path);
        for h in &self.holes {
            h.append_to_vector_path(&mut path);
        }
        path
    }

    /// Wrap this single polygon into a [`MultiPolygon2D`].
    pub fn into_multi(self) -> MultiPolygon2D {
        MultiPolygon2D::from_poly(self)
    }
}

// ============================================================================
// MultiPolygon2D: Arbitrary Multi-Contour Polygon Set with Nesting Hierarchy
// ============================================================================

/// A collection of disjoint or nested 2D polygons (each with an outer CCW ring and CW holes).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MultiPolygon2D {
    pub polygons: Vec<Poly2D>,
}

impl MultiPolygon2D {
    /// Create an empty multi-polygon.
    pub fn new() -> Self {
        Self {
            polygons: Vec::new(),
        }
    }

    /// Create a multi-polygon from a single [`Poly2D`].
    pub fn from_poly(poly: Poly2D) -> Self {
        if poly.is_empty() {
            Self::new()
        } else {
            Self {
                polygons: vec![poly],
            }
        }
    }

    /// Create a multi-polygon from a list of polygons (dropping empty ones).
    pub fn from_polys(polys: Vec<Poly2D>) -> Self {
        Self {
            polygons: polys.into_iter().filter(|p| !p.is_empty()).collect(),
        }
    }

    /// Reconstruct a properly nested [`MultiPolygon2D`] from a flat list of oriented rings.
    ///
    /// Positive-area (CCW) rings become outer boundaries; negative-area (CW) rings are
    /// assigned as holes to the smallest-area enclosing CCW outer ring. If a CW ring has
    /// no enclosing CCW parent (e.g. caller passed an unoriented single polygon), when
    /// `preserve_winding` is `false` nesting depth parity assigns outer/hole roles automatically.
    pub fn from_rings(rings: Vec<Ring2D>, preserve_winding: bool) -> Self {
        let cleaned: Vec<Ring2D> = rings
            .into_iter()
            .filter(|r| r.vertices.len() >= 3 && r.area() > DEFAULT_AREA_EPS)
            .collect();

        if cleaned.is_empty() {
            return Self::new();
        }

        if preserve_winding {
            // Respect explicit CCW = outer, CW = hole from sweepline output.
            let mut outers: Vec<(Ring2D, BBox2D, f64)> = Vec::new();
            let mut holes: Vec<(Ring2D, BBox2D, f64)> = Vec::new();

            for r in cleaned {
                let sa = r.signed_area();
                let bb = r.bbox();
                if sa > DEFAULT_AREA_EPS {
                    outers.push((r, bb, sa));
                } else if sa < -DEFAULT_AREA_EPS {
                    holes.push((r, bb, -sa));
                }
            }

            if outers.is_empty() {
                return Self::new();
            }

            // Sort outers by ascending area so the first enclosing outer is the tightest parent.
            outers.sort_by(|a, b| a.2.total_cmp(&b.2));

            let mut polys: Vec<Poly2D> = outers
                .iter()
                .map(|(r, _, _)| Poly2D {
                    outer: r.clone(),
                    holes: Vec::new(),
                })
                .collect();

            for (hole, h_bb, h_area) in holes {
                let Some(probe) = hole.interior_probe_point() else {
                    continue;
                };
                let mut parent_idx: Option<usize> = None;
                for (i, (outer_ring, o_bb, o_area)) in outers.iter().enumerate() {
                    if *o_area <= h_area + DEFAULT_AREA_EPS {
                        continue;
                    }
                    if !o_bb.contains_box(&h_bb, 1e-6) {
                        continue;
                    }
                    if outer_ring.winding_number(probe) != 0 {
                        parent_idx = Some(i);
                        break;
                    }
                }
                if let Some(idx) = parent_idx {
                    polys[idx].holes.push(hole);
                }
            }

            Self::from_polys(polys)
        } else {
            // Rebuild nesting tree strictly from geometric containment depth.
            let n = cleaned.len();
            let mut meta: Vec<(Ring2D, BBox2D, f64, Option<Point2>)> = cleaned
                .into_iter()
                .map(|r| {
                    let bb = r.bbox();
                    let a = r.area();
                    let probe = r.interior_probe_point();
                    (r, bb, a, probe)
                })
                .collect();
            // Sort largest area first so parents precede children.
            meta.sort_by(|a, b| b.2.total_cmp(&a.2));

            let mut parent: Vec<Option<usize>> = vec![None; n];
            let mut depth: Vec<usize> = vec![0; n];

            for i in 0..n {
                let Some(probe) = meta[i].3 else {
                    continue;
                };
                // Find tightest (smallest-area, hence highest-index < i) containing ring.
                for j in (0..i).rev() {
                    if meta[j].2 <= meta[i].2 + DEFAULT_AREA_EPS {
                        continue;
                    }
                    if !meta[j].1.contains_box(&meta[i].1, 1e-6) {
                        continue;
                    }
                    if meta[j].0.winding_number(probe) != 0 {
                        parent[i] = Some(j);
                        depth[i] = depth[j] + 1;
                        break;
                    }
                }
            }

            // Even depth => outer CCW; odd depth => hole CW belonging to parent[i].
            let mut outer_map: Vec<Option<usize>> = vec![None; n];
            let mut polys: Vec<Poly2D> = Vec::new();
            for i in 0..n {
                if (depth[i] & 1) == 0 {
                    let mut r = meta[i].0.clone();
                    r.ensure_winding(Winding::Ccw);
                    outer_map[i] = Some(polys.len());
                    polys.push(Poly2D {
                        outer: r,
                        holes: Vec::new(),
                    });
                }
            }
            for i in 0..n {
                if (depth[i] & 1) == 1
                    && let Some(p_idx) = parent[i]
                    && let Some(poly_idx) = outer_map[p_idx]
                {
                    let mut h = meta[i].0.clone();
                    h.ensure_winding(Winding::Cw);
                    polys[poly_idx].holes.push(h);
                }
            }
            Self::from_polys(polys)
        }
    }

    /// Flatten a [`VectorPath`] with adaptive Bezier tolerance into a [`MultiPolygon2D`].
    pub fn from_vector_path(path: &VectorPath, flatten_tol: f64) -> Self {
        let tol = flatten_tol.max(1e-5);
        let mut rings: Vec<Ring2D> = Vec::new();
        let mut current: Vec<Point2> = Vec::new();
        let mut start = Point2::ZERO;
        let mut cursor = Point2::ZERO;

        let flush = |pts: &mut Vec<Point2>, out: &mut Vec<Ring2D>| {
            if pts.len() >= 3 {
                let ring = Ring2D::from_points(std::mem::take(pts));
                if ring.len() >= 3 && ring.area() > DEFAULT_AREA_EPS {
                    out.push(ring);
                }
            } else {
                pts.clear();
            }
        };

        for &verb in &path.verbs {
            match verb {
                PathVerb::MoveTo { x, y } => {
                    flush(&mut current, &mut rings);
                    start = Point2::new(x, y);
                    cursor = start;
                    current.push(start);
                }
                PathVerb::LineTo { x, y } => {
                    let p = Point2::new(x, y);
                    if current.is_empty() {
                        start = p;
                    }
                    current.push(p);
                    cursor = p;
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    let q = QuadCurve::new(cursor, Point2::new(x1, y1), Point2::new(x, y));
                    let pts = q.flatten(tol);
                    if current.is_empty() && !pts.is_empty() {
                        start = pts[0];
                        current.push(start);
                    }
                    for &p in pts.iter().skip(1) {
                        current.push(p);
                    }
                    cursor = q.p2;
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let c = CubicCurve::new(
                        cursor,
                        Point2::new(x1, y1),
                        Point2::new(x2, y2),
                        Point2::new(x, y),
                    );
                    let pts = bezier_math::flatten_cubic_adaptive(&c, tol);
                    if current.is_empty() && !pts.is_empty() {
                        start = pts[0];
                        current.push(start);
                    }
                    for &p in pts.iter().skip(1) {
                        current.push(p);
                    }
                    cursor = c.p3;
                }
                PathVerb::Close => {
                    flush(&mut current, &mut rings);
                    cursor = start;
                }
            }
        }
        flush(&mut current, &mut rings);

        // Preserve winding if all rings look intentionally oriented, otherwise rebuild hierarchy.
        let has_cw = rings.iter().any(|r| r.signed_area() < -DEFAULT_AREA_EPS);
        let has_ccw = rings.iter().any(|r| r.signed_area() > DEFAULT_AREA_EPS);
        Self::from_rings(rings, has_ccw && has_cw)
    }

    /// Convert this multi-polygon into a [`VectorPath`].
    pub fn to_vector_path(&self) -> VectorPath {
        let mut path = VectorPath::with_capacity(self.vertex_count() + self.ring_count() * 2);
        for poly in &self.polygons {
            poly.outer.append_to_vector_path(&mut path);
            for h in &poly.holes {
                h.append_to_vector_path(&mut path);
            }
        }
        path
    }

    /// Convert this multi-polygon into v1 [`PathCmd`] commands.
    pub fn to_path_cmds(&self) -> Vec<PathCmd> {
        self.to_vector_path().to_path_cmds()
    }

    /// Number of polygons (outer components).
    #[inline]
    pub fn len(&self) -> usize {
        self.polygons.len()
    }

    /// Returns `true` if there are no polygons.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.polygons.is_empty()
    }

    /// Total number of rings (outers + holes).
    pub fn ring_count(&self) -> usize {
        self.polygons.iter().map(|p| 1 + p.holes.len()).sum()
    }

    /// Total number of holes across all polygons.
    pub fn hole_count(&self) -> usize {
        self.polygons.iter().map(|p| p.holes.len()).sum()
    }

    /// Total vertex count across all polygons and holes.
    pub fn vertex_count(&self) -> usize {
        self.polygons.iter().map(Poly2D::vertex_count).sum()
    }

    /// Total net signed area across all polygons.
    pub fn signed_area(&self) -> f64 {
        self.polygons.iter().map(Poly2D::signed_area).sum()
    }

    /// Total unsigned net area across all polygons.
    pub fn area(&self) -> f64 {
        self.polygons.iter().map(Poly2D::area).sum()
    }

    /// Total boundary perimeter across all polygons and holes.
    pub fn perimeter(&self) -> f64 {
        self.polygons.iter().map(Poly2D::perimeter).sum()
    }

    /// Combined axis-aligned bounding box of all polygons.
    pub fn bbox(&self) -> BBox2D {
        let mut bb = BBox2D::EMPTY;
        for p in &self.polygons {
            bb = bb.union(&p.bbox());
        }
        bb
    }

    /// Test whether `pt` lies inside any polygon of this multi-polygon.
    pub fn contains_point(&self, pt: Point2) -> bool {
        self.polygons.iter().any(|p| p.contains_point(pt))
    }

    /// Collect references to all rings (outers and holes) in flat order.
    pub fn all_rings(&self) -> Vec<&Ring2D> {
        let mut out = Vec::with_capacity(self.ring_count());
        for p in &self.polygons {
            out.push(&p.outer);
            for h in &p.holes {
                out.push(h);
            }
        }
        out
    }

    /// Normalize and clean every polygon in place.
    pub fn normalize(&mut self, eps: f64) {
        for p in &mut self.polygons {
            p.normalize(eps);
        }
        self.polygons.retain(|p| !p.is_empty());
    }

    /// Return a translated copy.
    pub fn translated(&self, dx: f64, dy: f64) -> Self {
        Self {
            polygons: self.polygons.iter().map(|p| p.translated(dx, dy)).collect(),
        }
    }

    /// Return an affine-transformed copy.
    pub fn transformed(&self, xf: &Transform2D) -> Self {
        Self {
            polygons: self.polygons.iter().map(|p| p.transformed(xf)).collect(),
        }
    }

    /// Simplify every ring in this multi-polygon using Ramer-Douglas-Peucker.
    pub fn simplified(&self, eps: f64) -> Self {
        let mut polys = Vec::with_capacity(self.polygons.len());
        for p in &self.polygons {
            let outer = p.outer.simplified(eps);
            if outer.len() < 3 || outer.area() <= DEFAULT_AREA_EPS {
                continue;
            }
            let holes = p
                .holes
                .iter()
                .map(|h| h.simplified(eps))
                .filter(|h| h.len() >= 3 && h.area() > DEFAULT_AREA_EPS)
                .collect();
            polys.push(Poly2D::new(outer, holes));
        }
        Self::from_polys(polys)
    }

    /// Validate structural invariants: finite coordinates, CCW outers, CW holes, non-degenerate areas.
    pub fn validate(&self) -> Result<(), String> {
        for (pi, poly) in self.polygons.iter().enumerate() {
            if poly.outer.len() < 3 {
                return Err(format!("polygon {pi} outer ring has fewer than 3 vertices"));
            }
            if poly.outer.vertices.iter().any(|p| !p.is_finite()) {
                return Err(format!(
                    "polygon {pi} outer ring has non-finite coordinates"
                ));
            }
            if poly.outer.signed_area() <= 0.0 {
                return Err(format!(
                    "polygon {pi} outer ring is not CCW (signed_area={})",
                    poly.outer.signed_area()
                ));
            }
            for (hi, hole) in poly.holes.iter().enumerate() {
                if hole.len() < 3 {
                    return Err(format!("polygon {pi} hole {hi} has fewer than 3 vertices"));
                }
                if hole.vertices.iter().any(|p| !p.is_finite()) {
                    return Err(format!("polygon {pi} hole {hi} has non-finite coordinates"));
                }
                if hole.signed_area() >= 0.0 {
                    return Err(format!(
                        "polygon {pi} hole {hi} is not CW (signed_area={})",
                        hole.signed_area()
                    ));
                }
            }
        }
        Ok(())
    }
}

impl From<Poly2D> for MultiPolygon2D {
    #[inline]
    fn from(poly: Poly2D) -> Self {
        Self::from_poly(poly)
    }
}

// ============================================================================
// Lightweight Static 2D Bounding Volume Hierarchy (Bvh2D)
// ============================================================================

#[derive(Debug, Clone)]
enum BvhNode {
    Leaf {
        bbox: BBox2D,
        item_index: usize,
    },
    Internal {
        bbox: BBox2D,
        left: usize,
        right: usize,
    },
}

/// Static 2D axis-aligned Bounding Volume Hierarchy (median-split longest-axis tree)
/// for fast `O(log N)` box-overlap and point-containment queries across polygon batches.
#[derive(Debug, Clone, Default)]
pub struct Bvh2D {
    nodes: Vec<BvhNode>,
    root: Option<usize>,
}

impl Bvh2D {
    /// Build a BVH from a slice of item bounding boxes.
    pub fn build(boxes: &[BBox2D]) -> Self {
        let mut entries: Vec<(usize, BBox2D)> = boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.is_valid())
            .map(|(i, &b)| (i, b))
            .collect();

        if entries.is_empty() {
            return Self::default();
        }

        let mut nodes = Vec::with_capacity(entries.len() * 2);
        let root = Self::build_recursive(&mut entries, &mut nodes);
        Self {
            nodes,
            root: Some(root),
        }
    }

    fn build_recursive(entries: &mut [(usize, BBox2D)], nodes: &mut Vec<BvhNode>) -> usize {
        if entries.len() == 1 {
            let idx = nodes.len();
            nodes.push(BvhNode::Leaf {
                bbox: entries[0].1,
                item_index: entries[0].0,
            });
            return idx;
        }

        let mut total_bb = BBox2D::EMPTY;
        for &(_, bb) in entries.iter() {
            total_bb = total_bb.union(&bb);
        }

        let split_x = total_bb.width() >= total_bb.height();
        entries.sort_by(|a, b| {
            let ca = a.1.center();
            let cb = b.1.center();
            if split_x {
                ca.x.total_cmp(&cb.x)
            } else {
                ca.y.total_cmp(&cb.y)
            }
        });

        let mid = entries.len() / 2;
        let (left_slice, right_slice) = entries.split_at_mut(mid);
        let left = Self::build_recursive(left_slice, nodes);
        let right = Self::build_recursive(right_slice, nodes);

        let idx = nodes.len();
        nodes.push(BvhNode::Internal {
            bbox: total_bb,
            left,
            right,
        });
        idx
    }

    /// Returns `true` if the BVH contains no items.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// Query all item indices whose bounding box overlaps `query` (within `eps`).
    pub fn query_overlap(&self, query: &BBox2D, eps: f64, out: &mut Vec<usize>) {
        let Some(root) = self.root else {
            return;
        };
        if !query.is_valid() {
            return;
        }
        let mut stack = vec![root];
        while let Some(node_idx) = stack.pop() {
            match self.nodes[node_idx] {
                BvhNode::Leaf { bbox, item_index } => {
                    if bbox.overlaps_with_tol(query, eps) {
                        out.push(item_index);
                    }
                }
                BvhNode::Internal { bbox, left, right } => {
                    if bbox.overlaps_with_tol(query, eps) {
                        stack.push(right);
                        stack.push(left);
                    }
                }
            }
        }
    }

    /// Query all item indices whose bounding box contains `pt`.
    pub fn query_point(&self, pt: Point2, out: &mut Vec<usize>) {
        let q = BBox2D::from_point(pt);
        self.query_overlap(&q, 0.0, out);
    }
}

// ============================================================================
// BooleanEngineConfig & BooleanEnginePro High-Level Facade
// ============================================================================

/// Configuration options for [`BooleanEnginePro`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BooleanEngineConfig {
    /// Coordinate snapping tolerance for planar subdivision.
    pub snap_eps: f64,
    /// Minimum ring area threshold for pruning zero-area slivers.
    pub area_eps: f64,
    /// Adaptive flattening tolerance when converting curved `VectorPath`s to polygons.
    pub flatten_tolerance: f64,
    /// Fill rule applied to subject and clip polygons.
    pub fill_rule: FillRule,
    /// Whether to prune redundant collinear vertices in output rings.
    pub clean_collinear: bool,
}

impl Default for BooleanEngineConfig {
    fn default() -> Self {
        Self {
            snap_eps: DEFAULT_SNAP_EPS,
            area_eps: DEFAULT_AREA_EPS,
            flatten_tolerance: DEFAULT_FLATTEN_TOL,
            fill_rule: FillRule::NonZero,
            clean_collinear: true,
        }
    }
}

/// High-level facade for exact planar polygon boolean operations, polygon offsetting,
/// Bezier curve intersections, and smooth spline fitting.
#[derive(Debug, Clone, Default)]
pub struct BooleanEnginePro {
    pub config: BooleanEngineConfig,
}

impl BooleanEnginePro {
    /// Create a new engine with default high-precision configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new engine with custom configuration.
    pub fn with_config(config: BooleanEngineConfig) -> Self {
        Self { config }
    }

    /// Return a copy of this engine configured with the given [`FillRule`].
    pub fn with_fill_rule(mut self, fill_rule: FillRule) -> Self {
        self.config.fill_rule = fill_rule;
        self
    }

    /// Build [`SweepBooleanOptions`] from the current engine config.
    pub fn sweep_options(&self) -> SweepBooleanOptions {
        SweepBooleanOptions {
            fill_rule: self.config.fill_rule,
            snap_eps: self.config.snap_eps,
            area_eps: self.config.area_eps,
            clean_collinear: self.config.clean_collinear,
        }
    }

    /// Execute a boolean set operation (`Union`, `Intersection`, `Difference`, `Xor`)
    /// between two [`MultiPolygon2D`] operands using the Martinez-Rueda-Feito sweepline engine.
    pub fn boolean_op(
        &self,
        subject: &MultiPolygon2D,
        clip: &MultiPolygon2D,
        op: BooleanOp,
    ) -> MultiPolygon2D {
        // Fast bounding-box disjointness short-circuits.
        if subject.is_empty() && clip.is_empty() {
            return MultiPolygon2D::new();
        }
        let s_bb = subject.bbox();
        let c_bb = clip.bbox();
        let disjoint = !s_bb.overlaps_with_tol(&c_bb, self.config.snap_eps * 10.0);
        if disjoint && self.config.fill_rule == FillRule::NonZero {
            match op {
                BooleanOp::Intersection => return MultiPolygon2D::new(),
                BooleanOp::Difference => {
                    if subject.is_empty() {
                        return MultiPolygon2D::new();
                    }
                    // Still run self-cleanup only if needed; for clean disjoint inputs, normalize directly.
                    return sweepline_bool::boolean_op_sweepline(
                        subject,
                        &MultiPolygon2D::new(),
                        BooleanOp::Union,
                        self.sweep_options(),
                    );
                }
                BooleanOp::Union | BooleanOp::Xor => {
                    if subject.is_empty() {
                        return sweepline_bool::boolean_op_sweepline(
                            clip,
                            &MultiPolygon2D::new(),
                            BooleanOp::Union,
                            self.sweep_options(),
                        );
                    }
                    if clip.is_empty() {
                        return sweepline_bool::boolean_op_sweepline(
                            subject,
                            &MultiPolygon2D::new(),
                            BooleanOp::Union,
                            self.sweep_options(),
                        );
                    }
                }
            }
        }

        sweepline_bool::boolean_op_sweepline(subject, clip, op, self.sweep_options())
    }

    /// Execute a boolean set operation and also return diagnostic [`SweepStats`].
    pub fn boolean_op_with_stats(
        &self,
        subject: &MultiPolygon2D,
        clip: &MultiPolygon2D,
        op: BooleanOp,
    ) -> (MultiPolygon2D, SweepStats) {
        sweepline_bool::boolean_op_sweepline_with_stats(subject, clip, op, self.sweep_options())
    }

    /// Execute a boolean operation between two single [`Poly2D`] polygons.
    pub fn boolean_poly(&self, subject: &Poly2D, clip: &Poly2D, op: BooleanOp) -> MultiPolygon2D {
        self.boolean_op(
            &MultiPolygon2D::from_poly(subject.clone()),
            &MultiPolygon2D::from_poly(clip.clone()),
            op,
        )
    }

    /// Compute `subject ∪ clip`.
    pub fn union(&self, subject: &MultiPolygon2D, clip: &MultiPolygon2D) -> MultiPolygon2D {
        self.boolean_op(subject, clip, BooleanOp::Union)
    }

    /// Compute `subject ∩ clip`.
    pub fn intersection(&self, subject: &MultiPolygon2D, clip: &MultiPolygon2D) -> MultiPolygon2D {
        self.boolean_op(subject, clip, BooleanOp::Intersection)
    }

    /// Compute `subject \ clip`.
    pub fn difference(&self, subject: &MultiPolygon2D, clip: &MultiPolygon2D) -> MultiPolygon2D {
        self.boolean_op(subject, clip, BooleanOp::Difference)
    }

    /// Compute `subject ⊕ clip`.
    pub fn xor(&self, subject: &MultiPolygon2D, clip: &MultiPolygon2D) -> MultiPolygon2D {
        self.boolean_op(subject, clip, BooleanOp::Xor)
    }

    /// Clean and resolve self-intersections in a single multi-polygon under the configured fill rule.
    pub fn resolve_self_intersections(&self, mp: &MultiPolygon2D) -> MultiPolygon2D {
        sweepline_bool::boolean_op_sweepline(
            mp,
            &MultiPolygon2D::new(),
            BooleanOp::Union,
            self.sweep_options(),
        )
    }

    /// Compute the balanced divide-and-conquer union of an arbitrary slice of multi-polygons.
    pub fn union_many(&self, items: &[MultiPolygon2D]) -> MultiPolygon2D {
        let mut current: Vec<MultiPolygon2D> =
            items.iter().filter(|m| !m.is_empty()).cloned().collect();
        if current.is_empty() {
            return MultiPolygon2D::new();
        }
        if current.len() == 1 {
            return self.resolve_self_intersections(&current[0]);
        }
        while current.len() > 1 {
            let mut next = Vec::with_capacity(current.len().div_ceil(2));
            let mut iter = current.into_iter();
            while let Some(a) = iter.next() {
                if let Some(b) = iter.next() {
                    next.push(self.union(&a, &b));
                } else {
                    next.push(a);
                }
            }
            current = next;
        }
        current.pop().unwrap_or_default()
    }

    /// Compute the intersection of all multi-polygons in `items` (short-circuits on empty).
    pub fn intersection_many(&self, items: &[MultiPolygon2D]) -> MultiPolygon2D {
        let Some((first, rest)) = items.split_first() else {
            return MultiPolygon2D::new();
        };
        let mut acc = self.resolve_self_intersections(first);
        for item in rest {
            if acc.is_empty() {
                break;
            }
            acc = self.intersection(&acc, item);
        }
        acc
    }

    /// Compute the exact area of the symmetric difference `Area(A ⊕ B)` (geometric L1 distance).
    pub fn symmetric_difference_area(&self, a: &MultiPolygon2D, b: &MultiPolygon2D) -> f64 {
        self.xor(a, b).area()
    }

    /// Run a boolean operation directly on two [`VectorPath`] shapes.
    pub fn boolean_paths(
        &self,
        subject: &VectorPath,
        clip: &VectorPath,
        op: BooleanOp,
    ) -> VectorPath {
        let s = MultiPolygon2D::from_vector_path(subject, self.config.flatten_tolerance);
        let c = MultiPolygon2D::from_vector_path(clip, self.config.flatten_tolerance);
        self.boolean_op(&s, &c, op).to_vector_path()
    }

    /// Offset (inflate for `delta > 0`, deflate for `delta < 0`) a single [`Poly2D`].
    pub fn offset_poly(&self, poly: &Poly2D, delta: f64, style: JoinStyle) -> MultiPolygon2D {
        poly_offset::offset_polygon(poly, delta, style)
    }

    /// Offset an entire [`MultiPolygon2D`].
    pub fn offset_multi(
        &self,
        mp: &MultiPolygon2D,
        delta: f64,
        style: JoinStyle,
    ) -> MultiPolygon2D {
        poly_offset::offset_multipolygon(mp, delta, style)
    }

    /// Offset a [`VectorPath`] and return the resulting clean polygonal [`VectorPath`].
    pub fn offset_path(&self, path: &VectorPath, delta: f64, style: JoinStyle) -> VectorPath {
        poly_offset::offset_vector_path(path, delta, style, self.config.flatten_tolerance)
    }

    /// Fit a hand-drawn HWP ink/pen stroke into smooth cubic Bezier segments via Schneider's algorithm.
    pub fn fit_ink_stroke(&self, samples: &[Point2], tolerance: f64) -> FitReport {
        let cfg = SchneiderConfig {
            max_error: tolerance.max(1e-6),
            ..SchneiderConfig::default()
        };
        spline_fit::fit_schneider_beziers(samples, cfg)
    }

    /// Fit an aesthetic smooth Hobby curve through ordered waypoints.
    pub fn fit_smooth_hobby(&self, waypoints: &[Point2], closed: bool) -> Vec<CubicCurve> {
        spline_fit::fit_hobby_curve(
            waypoints,
            HobbyOptions {
                closed,
                ..HobbyOptions::default()
            },
        )
    }

    /// Intersect all cubic Bezier segments extracted from two [`VectorPath`]s.
    pub fn intersect_vector_paths(
        &self,
        path_a: &VectorPath,
        path_b: &VectorPath,
        tol: f64,
    ) -> Vec<Point2> {
        let curves_a = extract_cubics_from_path(path_a);
        let curves_b = extract_cubics_from_path(path_b);
        if curves_a.is_empty() || curves_b.is_empty() {
            return Vec::new();
        }
        let boxes_b: Vec<BBox2D> = curves_b.iter().map(CubicCurve::tight_bbox).collect();
        let bvh = Bvh2D::build(&boxes_b);
        let mut hits: Vec<Point2> = Vec::new();
        let mut candidates: Vec<usize> = Vec::new();
        let dedup_sq = (tol.max(1e-7) * 2.0).powi(2);

        for ca in &curves_a {
            let bba = ca.tight_bbox();
            candidates.clear();
            bvh.query_overlap(&bba, tol.max(1e-7), &mut candidates);
            for &idx in &candidates {
                let isects = bezier_math::intersect_cubic_cubic(ca, &curves_b[idx], tol);
                for hit in isects {
                    if !hits.iter().any(|&p| p.distance_sq(hit.point) <= dedup_sq) {
                        hits.push(hit.point);
                    }
                }
            }
        }
        hits
    }
}

/// Convert all drawable segments in a [`VectorPath`] (lines, quads, cubics) into [`CubicCurve`]s.
pub fn extract_cubics_from_path(path: &VectorPath) -> Vec<CubicCurve> {
    let mut out = Vec::new();
    let mut start = Point2::ZERO;
    let mut cursor = Point2::ZERO;
    let mut has_open = false;

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                start = Point2::new(x, y);
                cursor = start;
                has_open = true;
            }
            PathVerb::LineTo { x, y } => {
                let p = Point2::new(x, y);
                if has_open && cursor.distance_sq(p) > 1e-20 {
                    out.push(CubicCurve::from_line(cursor, p));
                }
                cursor = p;
                has_open = true;
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let q = QuadCurve::new(cursor, Point2::new(x1, y1), Point2::new(x, y));
                out.push(q.elevate_to_cubic());
                cursor = q.p2;
                has_open = true;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c = CubicCurve::new(
                    cursor,
                    Point2::new(x1, y1),
                    Point2::new(x2, y2),
                    Point2::new(x, y),
                );
                out.push(c);
                cursor = c.p3;
                has_open = true;
            }
            PathVerb::Close => {
                if has_open && cursor.distance_sq(start) > 1e-20 {
                    out.push(CubicCurve::from_line(cursor, start));
                }
                cursor = start;
                has_open = false;
            }
        }
    }
    out
}

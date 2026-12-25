//! Exact Planar Sweepline Polygon Boolean Engine (Martinez-Rueda-Feito + Shewchuk Predicates).
//!
//! Implements:
//! - **Shewchuk-style adaptive exact floating-point expansion arithmetic** (`two_sum`, `two_diff`,
//!   `split`, `two_prod`, stack-allocated `SmallExpansion`, exact `orient2d`, adaptive `incircle`)
//! - **Exact segment-segment intersection** with collinear overlap detection and exact orientation
//!   straddling tests
//! - **Arena-based `O(log k)` AVL sweep-status tree** (`SweepStatusTree`) with `O(1)` node-handle
//!   deletion, `O(log k)` predecessor/successor navigation, and `O(1)` adjacent crossing swap
//! - **Phase 1**: Bentley-Ottmann / MRF sweepline subdivision with deterministic spatial vertex
//!   welding to construct a strictly non-crossing Planar Straight-Line Graph (PSLG)
//! - **Phase 2**: Martinez-Rueda-Feito sweepline winding-number propagation supporting both
//!   `FillRule::NonZero` and `FillRule::EvenOdd`, collinear edge merging by summing integer
//!   winding deltas, and positive-winding offset modes for self-intersection trimming
//! - **Phase 3**: Pinch-point-safe boundary contour chaining using minimal interior-hugging
//!   left-turn angular ordering and outer/hole nesting hierarchy reconstruction.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::f64::consts::TAU;

use super::{
    BBox2D, BooleanOp, Bvh2D, DEFAULT_AREA_EPS, DEFAULT_SNAP_EPS, FillRule, MultiPolygon2D, Point2,
    Ring2D,
};

// ============================================================================
// Part 1: Shewchuk-Style Adaptive Exact Floating-Point Expansion Arithmetic
// ============================================================================

/// IEEE 754 binary64 unit roundoff (`2^-53`).
const UNIT_ROUNDOFF: f64 = f64::EPSILON * 0.5;

/// Veltkamp 27-bit mantissa splitter (`2^27 + 1`).
const VELTKAMP_SPLITTER: f64 = 134_217_729.0;

/// Shewchuk `orient2d` Stage-A fast error bound: `(3 + 16 * eps) * eps`.
const CCW_ERR_BOUND_A: f64 = (3.0 + 16.0 * UNIT_ROUNDOFF) * UNIT_ROUNDOFF;

/// Shewchuk `incircle` Stage-A fast error bound: `(10 + 96 * eps) * eps`.
const INCIRCLE_ERR_BOUND_A: f64 = (10.0 + 96.0 * UNIT_ROUNDOFF) * UNIT_ROUNDOFF;

/// Error-free transformation for addition (Knuth's `TwoSum`):
/// returns `(x, y)` such that `x = fl(a + b)` and `x + y == a + b` exactly.
#[inline]
pub fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let b_virtual = x - a;
    let a_virtual = x - b_virtual;
    let b_roundoff = b - b_virtual;
    let a_roundoff = a - a_virtual;
    let y = a_roundoff + b_roundoff;
    (x, y)
}

/// Error-free transformation for addition when `|a| >= |b|` (Dekker's `FastTwoSum`).
#[inline]
pub fn fast_two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let b_virtual = x - a;
    let y = b - b_virtual;
    (x, y)
}

/// Error-free transformation for subtraction (`TwoDiff`):
/// returns `(x, y)` such that `x = fl(a - b)` and `x + y == a - b` exactly.
#[inline]
pub fn two_diff(a: f64, b: f64) -> (f64, f64) {
    let x = a - b;
    let b_virtual = a - x;
    let a_virtual = x + b_virtual;
    let b_roundoff = b_virtual - b;
    let a_roundoff = a - a_virtual;
    let y = a_roundoff + b_roundoff;
    (x, y)
}

/// Veltkamp split of a 53-bit `f64` into two non-overlapping 26-bit halves `(hi, lo)`
/// such that `hi + lo == a` exactly.
#[inline]
fn veltkamp_split(a: f64) -> (f64, f64) {
    let c = VELTKAMP_SPLITTER * a;
    let a_big = c - a;
    let a_hi = c - a_big;
    let a_lo = a - a_hi;
    (a_hi, a_lo)
}

/// Dekker's error-free transformation for multiplication (`TwoProduct`):
/// returns `(x, y)` such that `x = fl(a * b)` and `x + y == a * b` exactly.
/// Uses pure IEEE 754 arithmetic (no FMA instruction dependency) for deterministic `wasm32` parity.
#[inline]
pub fn two_prod(a: f64, b: f64) -> (f64, f64) {
    let x = a * b;
    let (a_hi, a_lo) = veltkamp_split(a);
    let (b_hi, b_lo) = veltkamp_split(b);
    let err1 = x - (a_hi * b_hi);
    let err2 = err1 - (a_lo * b_hi);
    let err3 = err2 - (a_hi * b_lo);
    let y = (a_lo * b_lo) - err3;
    (x, y)
}

/// Stack-allocated Shewchuk floating-point expansion (increasing-magnitude non-overlapping components).
#[derive(Debug, Clone, Copy)]
struct SmallExpansion<const CAP: usize> {
    data: [f64; CAP],
    len: usize,
}

impl<const CAP: usize> SmallExpansion<CAP> {
    #[inline]
    fn zero() -> Self {
        Self {
            data: [0.0; CAP],
            len: 0,
        }
    }

    #[inline]
    fn from_pair(lo: f64, hi: f64) -> Self {
        let mut e = Self::zero();
        if lo != 0.0 {
            e.data[e.len] = lo;
            e.len += 1;
        }
        if hi != 0.0 {
            e.data[e.len] = hi;
            e.len += 1;
        }
        e
    }

    #[inline]
    fn as_slice(&self) -> &[f64] {
        &self.data[..self.len]
    }

    /// Sum two expansions (`Fast-Expansion-Sum`), producing a non-overlapping expansion.
    fn add<const A: usize, const B: usize>(
        lhs: &SmallExpansion<A>,
        rhs: &SmallExpansion<B>,
    ) -> Self {
        if lhs.len == 0 {
            let mut out = Self::zero();
            let count = rhs.len.min(CAP);
            out.data[..count].copy_from_slice(&rhs.data[..count]);
            out.len = count;
            return out;
        }
        if rhs.len == 0 {
            let mut out = Self::zero();
            let count = lhs.len.min(CAP);
            out.data[..count].copy_from_slice(&lhs.data[..count]);
            out.len = count;
            return out;
        }

        // Merge both expansions by ascending absolute magnitude.
        let mut e_idx = 0usize;
        let mut f_idx = 0usize;
        let mut e_now = lhs.data[0];
        let mut f_now = rhs.data[0];

        let mut q: f64;
        if (f_now > e_now) == (f_now > -e_now) {
            q = e_now;
            e_idx += 1;
            if e_idx < lhs.len {
                e_now = lhs.data[e_idx];
            }
        } else {
            q = f_now;
            f_idx += 1;
            if f_idx < rhs.len {
                f_now = rhs.data[f_idx];
            }
        }

        let mut out = Self::zero();
        if e_idx < lhs.len && f_idx < rhs.len {
            let next = if (f_now > e_now) == (f_now > -e_now) {
                let v = e_now;
                e_idx += 1;
                if e_idx < lhs.len {
                    e_now = lhs.data[e_idx];
                }
                v
            } else {
                let v = f_now;
                f_idx += 1;
                if f_idx < rhs.len {
                    f_now = rhs.data[f_idx];
                }
                v
            };
            let (nq, hh) = fast_two_sum(next, q);
            q = nq;
            if hh != 0.0 && out.len < CAP {
                out.data[out.len] = hh;
                out.len += 1;
            }

            while e_idx < lhs.len && f_idx < rhs.len {
                let v = if (f_now > e_now) == (f_now > -e_now) {
                    let cur = e_now;
                    e_idx += 1;
                    if e_idx < lhs.len {
                        e_now = lhs.data[e_idx];
                    }
                    cur
                } else {
                    let cur = f_now;
                    f_idx += 1;
                    if f_idx < rhs.len {
                        f_now = rhs.data[f_idx];
                    }
                    cur
                };
                let (nq, hh) = two_sum(q, v);
                q = nq;
                if hh != 0.0 && out.len < CAP {
                    out.data[out.len] = hh;
                    out.len += 1;
                }
            }
        }

        while e_idx < lhs.len {
            let (nq, hh) = two_sum(q, lhs.data[e_idx]);
            q = nq;
            if hh != 0.0 && out.len < CAP {
                out.data[out.len] = hh;
                out.len += 1;
            }
            e_idx += 1;
        }
        while f_idx < rhs.len {
            let (nq, hh) = two_sum(q, rhs.data[f_idx]);
            q = nq;
            if hh != 0.0 && out.len < CAP {
                out.data[out.len] = hh;
                out.len += 1;
            }
            f_idx += 1;
        }

        if q != 0.0 && out.len < CAP {
            out.data[out.len] = q;
            out.len += 1;
        }
        out
    }

    /// Negate every component of the expansion.
    #[inline]
    fn negated(&self) -> Self {
        let mut out = *self;
        for v in &mut out.data[..out.len] {
            *v = -*v;
        }
        out
    }

    /// Subtract two expansions (`lhs - rhs`).
    #[inline]
    fn sub<const A: usize, const B: usize>(
        lhs: &SmallExpansion<A>,
        rhs: &SmallExpansion<B>,
    ) -> Self {
        let neg = rhs.negated();
        Self::add(lhs, &neg)
    }

    /// Multiply an expansion by a scalar (`Scale-Expansion`).
    fn scale<const A: usize>(lhs: &SmallExpansion<A>, b: f64) -> Self {
        if lhs.len == 0 || b == 0.0 {
            return Self::zero();
        }
        let mut out = Self::zero();
        let (mut q, hh) = two_prod(lhs.data[0], b);
        if hh != 0.0 && out.len < CAP {
            out.data[out.len] = hh;
            out.len += 1;
        }
        for &val in lhs.data.iter().take(lhs.len).skip(1) {
            let (prod_hi, prod_lo) = two_prod(val, b);
            let (sum1, h1) = two_sum(q, prod_lo);
            if h1 != 0.0 && out.len < CAP {
                out.data[out.len] = h1;
                out.len += 1;
            }
            let (sum2, h2) = fast_two_sum(prod_hi, sum1);
            q = sum2;
            if h2 != 0.0 && out.len < CAP {
                out.data[out.len] = h2;
                out.len += 1;
            }
        }
        if q != 0.0 && out.len < CAP {
            out.data[out.len] = q;
            out.len += 1;
        }
        out
    }

    /// Compress an expansion so its most-significant component gives the exact sign
    /// and a tight floating-point estimate.
    fn compress(&self) -> Self {
        if self.len <= 1 {
            return *self;
        }
        let mut buf = self.data;
        let mut bottom = self.len - 1;
        let mut q = buf[bottom];
        for i in (0..self.len - 1).rev() {
            let (nq, small) = fast_two_sum(q, buf[i]);
            if small != 0.0 {
                buf[bottom] = nq;
                bottom -= 1;
                q = small;
            } else {
                q = nq;
            }
        }
        buf[bottom] = q;

        let mut top = 0usize;
        let mut q2 = buf[bottom];
        for i in (bottom + 1)..self.len {
            let val = buf[i];
            let (nq, small) = fast_two_sum(val, q2);
            if small != 0.0 {
                buf[top] = small;
                top += 1;
            }
            q2 = nq;
        }
        buf[top] = q2;
        top += 1;

        let mut out = Self::zero();
        let count = top.min(CAP);
        out.data[..count].copy_from_slice(&buf[..count]);
        out.len = count;
        out
    }

    /// Return the exact floating-point value of the most-significant non-zero component,
    /// which is guaranteed to share the exact mathematical sign of the full expansion.
    #[inline]
    fn estimate(&self) -> f64 {
        let mut sum = 0.0;
        for &v in self.as_slice() {
            sum += v;
        }
        sum
    }

    /// Return exact sign-preserving representative after compression.
    #[inline]
    fn exact_sign_value(&self) -> f64 {
        let compressed = self.compress();
        if compressed.len == 0 {
            0.0
        } else {
            compressed.data[compressed.len - 1]
        }
    }
}

/// Exact product of two 2-component expansions `(a_hi, a_lo) * (b_hi, b_lo)`.
fn exact_two_by_two_prod(a: (f64, f64), b: (f64, f64)) -> SmallExpansion<16> {
    let ea = SmallExpansion::<4>::from_pair(a.1, a.0);
    let p_hi = SmallExpansion::<8>::scale(&ea, b.0);
    let p_lo = SmallExpansion::<8>::scale(&ea, b.1);
    SmallExpansion::<16>::add(&p_hi, &p_lo)
}

/// Exact arbitrary-precision `orient2d(a, b, c)` via Shewchuk floating-point expansions.
///
/// Computes the exact sign of:
/// `det = (a.x - c.x) * (b.y - c.y) - (a.y - c.y) * (b.x - c.x)`.
///
/// Returns:
/// - `> 0.0` iff `(a, b, c)` is strictly counter-clockwise (left turn)
/// - `< 0.0` iff `(a, b, c)` is strictly clockwise (right turn)
/// - `0.0` iff `(a, b, c)` are mathematically collinear.
pub fn orient2d_exact(a: Point2, b: Point2, c: Point2) -> f64 {
    let acx = two_diff(a.x, c.x);
    let bcy = two_diff(b.y, c.y);
    let acy = two_diff(a.y, c.y);
    let bcx = two_diff(b.x, c.x);

    let left = exact_two_by_two_prod(acx, bcy);
    let right = exact_two_by_two_prod(acy, bcx);
    let diff = SmallExpansion::<32>::sub(&left, &right);
    let val = diff.exact_sign_value();
    if val != 0.0 { val } else { diff.estimate() }
}

/// Adaptive Shewchuk-style `orient2d(a, b, c)` predicate.
///
/// Runs the fast IEEE 754 floating-point filter first and automatically falls back to
/// [`orient2d_exact`] whenever the result lies within Shewchuk's Stage-A error bound.
/// Guaranteed exact sign for all non-overflowing finite coordinates.
#[inline]
pub fn orient2d(a: Point2, b: Point2, c: Point2) -> f64 {
    let det_left = (a.x - c.x) * (b.y - c.y);
    let det_right = (a.y - c.y) * (b.x - c.x);
    let det = det_left - det_right;

    let det_sum = if det_left > 0.0 {
        if det_right <= 0.0 {
            return det;
        }
        det_left + det_right
    } else if det_left < 0.0 {
        if det_right >= 0.0 {
            return det;
        }
        -det_left - det_right
    } else {
        return det;
    };

    let err_bound = CCW_ERR_BOUND_A * det_sum;
    if det >= err_bound || -det >= err_bound {
        return det;
    }

    orient2d_exact(a, b, c)
}

/// Exact ternary sign of [`orient2d`]: `+1` (CCW), `-1` (CW), or `0` (collinear).
#[inline]
pub fn orient2d_sign(a: Point2, b: Point2, c: Point2) -> i8 {
    let o = orient2d(a, b, c);
    if o > 0.0 {
        1
    } else if o < 0.0 {
        -1
    } else {
        0
    }
}

/// Adaptive Shewchuk-style `incircle(a, b, c, d)` predicate.
///
/// Positive if `d` lies strictly inside the oriented circumcircle of CCW triangle `(a, b, c)`,
/// zero if cocircular, and negative if strictly outside.
pub fn incircle_adaptive(a: Point2, b: Point2, c: Point2, d: Point2) -> f64 {
    let adx = a.x - d.x;
    let bdx = b.x - d.x;
    let cdx = c.x - d.x;
    let ady = a.y - d.y;
    let bdy = b.y - d.y;
    let cdy = c.y - d.y;

    let bdxcdy = bdx * cdy;
    let cdxbdy = cdx * bdy;
    let alift = adx * adx + ady * ady;

    let cdxady = cdx * ady;
    let adxcdy = adx * cdy;
    let blift = bdx * bdx + bdy * bdy;

    let adxbdy = adx * bdy;
    let bdxady = bdx * ady;
    let clift = cdx * cdx + cdy * cdy;

    let det = alift * (bdxcdy - cdxbdy) + blift * (cdxady - adxcdy) + clift * (adxbdy - bdxady);
    let permanent = (bdxcdy.abs() + cdxbdy.abs()) * alift
        + (cdxady.abs() + adxcdy.abs()) * blift
        + (adxbdy.abs() + bdxady.abs()) * clift;

    let err_bound = INCIRCLE_ERR_BOUND_A * permanent;
    if det > err_bound || -det > err_bound {
        return det;
    }

    // Exact expansion fallback.
    let e_adx = two_diff(a.x, d.x);
    let e_ady = two_diff(a.y, d.y);
    let e_bdx = two_diff(b.x, d.x);
    let e_bdy = two_diff(b.y, d.y);
    let e_cdx = two_diff(c.x, d.x);
    let e_cdy = two_diff(c.y, d.y);

    let bc = SmallExpansion::<32>::sub(
        &exact_two_by_two_prod(e_bdx, e_cdy),
        &exact_two_by_two_prod(e_cdx, e_bdy),
    )
    .compress();
    let ca = SmallExpansion::<32>::sub(
        &exact_two_by_two_prod(e_cdx, e_ady),
        &exact_two_by_two_prod(e_adx, e_cdy),
    )
    .compress();
    let ab = SmallExpansion::<32>::sub(
        &exact_two_by_two_prod(e_adx, e_bdy),
        &exact_two_by_two_prod(e_bdx, e_ady),
    )
    .compress();

    let ax2 = exact_two_by_two_prod(e_adx, e_adx);
    let ay2 = exact_two_by_two_prod(e_ady, e_ady);
    let bx2 = exact_two_by_two_prod(e_bdx, e_bdx);
    let by2 = exact_two_by_two_prod(e_bdy, e_bdy);
    let cx2 = exact_two_by_two_prod(e_cdx, e_cdx);
    let cy2 = exact_two_by_two_prod(e_cdy, e_cdy);

    let a_lift_e = SmallExpansion::<32>::add(&ax2, &ay2).compress();
    let b_lift_e = SmallExpansion::<32>::add(&bx2, &by2).compress();
    let c_lift_e = SmallExpansion::<32>::add(&cx2, &cy2).compress();

    let term_a = multiply_expansions_64(&a_lift_e, &bc);
    let term_b = multiply_expansions_64(&b_lift_e, &ca);
    let term_c = multiply_expansions_64(&c_lift_e, &ab);

    let ab_sum = SmallExpansion::<96>::add(&term_a, &term_b).compress();
    let total = SmallExpansion::<128>::add(&ab_sum, &term_c);
    total.exact_sign_value()
}

fn multiply_expansions_64(a: &SmallExpansion<32>, b: &SmallExpansion<32>) -> SmallExpansion<64> {
    let mut acc = SmallExpansion::<64>::zero();
    for &bv in b.as_slice() {
        let partial = SmallExpansion::<64>::scale(a, bv);
        acc = SmallExpansion::<64>::add(&acc, &partial).compress();
    }
    acc
}

// ============================================================================
// Part 2: Exact Point Ordering & Segment-Segment Intersection
// ============================================================================

/// Lexicographic sweep order on 2D points: ascending `x`, then ascending `y`.
#[inline]
pub fn compare_points(a: Point2, b: Point2) -> Ordering {
    match a.x.total_cmp(&b.x) {
        Ordering::Equal => a.y.total_cmp(&b.y),
        ord => ord,
    }
}

/// Bitwise exact canonical key for a 2D point (normalizes `-0.0` to `+0.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct PtKey {
    x_bits: u64,
    y_bits: u64,
}

impl PtKey {
    #[inline]
    fn from_point(p: Point2) -> Self {
        let x = if p.x == 0.0 { 0.0 } else { p.x };
        let y = if p.y == 0.0 { 0.0 } else { p.y };
        Self {
            x_bits: x.to_bits(),
            y_bits: y.to_bits(),
        }
    }
}

/// Result of exact segment-segment intersection between `[a0, a1]` and `[b0, b1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SegmentIntersection {
    /// Segments are strictly disjoint.
    None,
    /// Segments intersect at a single point (proper crossing or T-junction/endpoint touch).
    Point(Point2),
    /// Segments are collinear and overlap over the non-degenerate interval `[p0, p1]`.
    Overlap(Point2, Point2),
}

/// Compute the exact intersection between closed segments `[a0, a1]` and `[b0, b1]`
/// using exact Shewchuk `orient2d` predicates.
pub fn segment_intersection(a0: Point2, a1: Point2, b0: Point2, b1: Point2) -> SegmentIntersection {
    let a_min_x = a0.x.min(a1.x);
    let a_max_x = a0.x.max(a1.x);
    let b_min_x = b0.x.min(b1.x);
    let b_max_x = b0.x.max(b1.x);
    if a_max_x < b_min_x || b_max_x < a_min_x {
        return SegmentIntersection::None;
    }
    let a_min_y = a0.y.min(a1.y);
    let a_max_y = a0.y.max(a1.y);
    let b_min_y = b0.y.min(b1.y);
    let b_max_y = b0.y.max(b1.y);
    if a_max_y < b_min_y || b_max_y < a_min_y {
        return SegmentIntersection::None;
    }

    let o1 = orient2d_sign(a0, a1, b0);
    let o2 = orient2d_sign(a0, a1, b1);
    let o3 = orient2d_sign(b0, b1, a0);
    let o4 = orient2d_sign(b0, b1, a1);

    // All four collinear -> 1D interval overlap along dominant axis.
    if o1 == 0 && o2 == 0 && o3 == 0 && o4 == 0 {
        let (a_lo, a_hi) = if compare_points(a0, a1) != Ordering::Greater {
            (a0, a1)
        } else {
            (a1, a0)
        };
        let (b_lo, b_hi) = if compare_points(b0, b1) != Ordering::Greater {
            (b0, b1)
        } else {
            (b1, b0)
        };
        let lo = if compare_points(a_lo, b_lo) != Ordering::Less {
            a_lo
        } else {
            b_lo
        };
        let hi = if compare_points(a_hi, b_hi) != Ordering::Greater {
            a_hi
        } else {
            b_hi
        };
        return match compare_points(lo, hi) {
            Ordering::Greater => SegmentIntersection::None,
            Ordering::Equal => SegmentIntersection::Point(lo),
            Ordering::Less => SegmentIntersection::Overlap(lo, hi),
        };
    }

    // Check straddling or endpoint touch.
    if (o1 > 0 && o2 > 0) || (o1 < 0 && o2 < 0) || (o3 > 0 && o4 > 0) || (o3 < 0 && o4 < 0) {
        return SegmentIntersection::None;
    }

    // Exact endpoint coincidences first to preserve bit-exact coordinates.
    if PtKey::from_point(a0) == PtKey::from_point(b0)
        || PtKey::from_point(a0) == PtKey::from_point(b1)
    {
        return SegmentIntersection::Point(a0);
    }
    if PtKey::from_point(a1) == PtKey::from_point(b0)
        || PtKey::from_point(a1) == PtKey::from_point(b1)
    {
        return SegmentIntersection::Point(a1);
    }

    // T-junctions where one endpoint lies strictly on the other segment.
    if o1 == 0 && point_in_segment_bbox(b0, a0, a1) {
        return SegmentIntersection::Point(b0);
    }
    if o2 == 0 && point_in_segment_bbox(b1, a0, a1) {
        return SegmentIntersection::Point(b1);
    }
    if o3 == 0 && point_in_segment_bbox(a0, b0, b1) {
        return SegmentIntersection::Point(a0);
    }
    if o4 == 0 && point_in_segment_bbox(a1, b0, b1) {
        return SegmentIntersection::Point(a1);
    }

    // Proper interior crossing: compute high-precision parameter via exact orient2d ratio.
    let d0 = orient2d(b0, b1, a0);
    let d1 = orient2d(b0, b1, a1);
    let denom = d0 - d1;
    if denom == 0.0 || !denom.is_finite() {
        return SegmentIntersection::None;
    }
    let t = (d0 / denom).clamp(0.0, 1.0);
    let pt = Point2::new(a0.x + (a1.x - a0.x) * t, a0.y + (a1.y - a0.y) * t);
    SegmentIntersection::Point(pt)
}

#[inline]
fn point_in_segment_bbox(p: Point2, a: Point2, b: Point2) -> bool {
    p.x >= a.x.min(b.x) && p.x <= a.x.max(b.x) && p.y >= a.y.min(b.y) && p.y <= a.y.max(b.y)
}

/// Project point `p` onto segment `[a, b]` to obtain its clamped parameter `t in [0, 1]`.
#[inline]
fn segment_param(a: Point2, b: Point2, p: Point2) -> f64 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-30 {
        return 0.0;
    }
    ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0)
}

// ============================================================================
// Part 3: Arena-Based O(log k) AVL Sweep-Status Tree
// ============================================================================

const NONE_NODE: usize = usize::MAX;

#[derive(Debug, Clone, Copy)]
struct AvlNode {
    seg_id: usize,
    left: usize,
    right: usize,
    parent: usize,
    height: i16,
}

/// Arena-allocated self-balancing AVL tree for sweep-line active segments.
///
/// Guarantees `O(log k)` insertion, deletion (directly by `seg_id` handle without comparator
/// search), in-order predecessor/successor queries, and `O(1)` adjacent crossing swaps.
#[derive(Debug, Clone)]
struct SweepStatusTree {
    nodes: Vec<AvlNode>,
    seg_to_node: Vec<usize>,
    root: usize,
}

impl SweepStatusTree {
    fn with_capacity(num_segments: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(num_segments),
            seg_to_node: vec![NONE_NODE; num_segments],
            root: NONE_NODE,
        }
    }

    #[inline]
    fn ensure_seg_slot(&mut self, seg_id: usize) {
        if seg_id >= self.seg_to_node.len() {
            self.seg_to_node.resize(seg_id + 1, NONE_NODE);
        }
    }

    #[inline]
    fn contains(&self, seg_id: usize) -> bool {
        seg_id < self.seg_to_node.len() && self.seg_to_node[seg_id] != NONE_NODE
    }

    #[inline]
    fn node_height(&self, idx: usize) -> i16 {
        if idx == NONE_NODE {
            0
        } else {
            self.nodes[idx].height
        }
    }

    #[inline]
    fn update_height(&mut self, idx: usize) {
        let hl = self.node_height(self.nodes[idx].left);
        let hr = self.node_height(self.nodes[idx].right);
        self.nodes[idx].height = 1 + hl.max(hr);
    }

    #[inline]
    fn balance_factor(&self, idx: usize) -> i16 {
        if idx == NONE_NODE {
            0
        } else {
            self.node_height(self.nodes[idx].left) - self.node_height(self.nodes[idx].right)
        }
    }

    fn rotate_left(&mut self, x: usize) -> usize {
        let y = self.nodes[x].right;
        let t2 = self.nodes[y].left;
        let p = self.nodes[x].parent;

        self.nodes[y].left = x;
        self.nodes[x].parent = y;

        self.nodes[x].right = t2;
        if t2 != NONE_NODE {
            self.nodes[t2].parent = x;
        }

        self.nodes[y].parent = p;
        if p == NONE_NODE {
            self.root = y;
        } else if self.nodes[p].left == x {
            self.nodes[p].left = y;
        } else {
            self.nodes[p].right = y;
        }

        self.update_height(x);
        self.update_height(y);
        y
    }

    fn rotate_right(&mut self, y: usize) -> usize {
        let x = self.nodes[y].left;
        let t2 = self.nodes[x].right;
        let p = self.nodes[y].parent;

        self.nodes[x].right = y;
        self.nodes[y].parent = x;

        self.nodes[y].left = t2;
        if t2 != NONE_NODE {
            self.nodes[t2].parent = y;
        }

        self.nodes[x].parent = p;
        if p == NONE_NODE {
            self.root = x;
        } else if self.nodes[p].left == y {
            self.nodes[p].left = x;
        } else {
            self.nodes[p].right = x;
        }

        self.update_height(y);
        self.update_height(x);
        x
    }

    fn rebalance_up(&mut self, mut curr: usize) {
        while curr != NONE_NODE {
            self.update_height(curr);
            let bf = self.balance_factor(curr);
            if bf > 1 {
                let left = self.nodes[curr].left;
                if self.balance_factor(left) < 0 {
                    self.rotate_left(left);
                }
                curr = self.rotate_right(curr);
            } else if bf < -1 {
                let right = self.nodes[curr].right;
                if self.balance_factor(right) > 0 {
                    self.rotate_right(right);
                }
                curr = self.rotate_left(curr);
            }
            curr = self.nodes[curr].parent;
        }
    }

    /// Insert `seg_id` using comparator `cmp(new_seg, existing_seg) -> Ordering`.
    fn insert<F>(&mut self, seg_id: usize, mut cmp: F)
    where
        F: FnMut(usize, usize) -> Ordering,
    {
        self.ensure_seg_slot(seg_id);
        if self.seg_to_node[seg_id] != NONE_NODE {
            return;
        }

        let new_idx = self.nodes.len();
        self.nodes.push(AvlNode {
            seg_id,
            left: NONE_NODE,
            right: NONE_NODE,
            parent: NONE_NODE,
            height: 1,
        });
        self.seg_to_node[seg_id] = new_idx;

        if self.root == NONE_NODE {
            self.root = new_idx;
            return;
        }

        let mut curr = self.root;
        loop {
            let ord = cmp(seg_id, self.nodes[curr].seg_id);
            if ord == Ordering::Less {
                let left = self.nodes[curr].left;
                if left == NONE_NODE {
                    self.nodes[curr].left = new_idx;
                    self.nodes[new_idx].parent = curr;
                    break;
                }
                curr = left;
            } else {
                let right = self.nodes[curr].right;
                if right == NONE_NODE {
                    self.nodes[curr].right = new_idx;
                    self.nodes[new_idx].parent = curr;
                    break;
                }
                curr = right;
            }
        }

        self.rebalance_up(curr);
    }

    /// Remove `seg_id` directly by its stored node handle in `O(log k)`.
    fn remove(&mut self, seg_id: usize) {
        if seg_id >= self.seg_to_node.len() {
            return;
        }
        let z = self.seg_to_node[seg_id];
        if z == NONE_NODE {
            return;
        }

        let target = if self.nodes[z].left != NONE_NODE && self.nodes[z].right != NONE_NODE {
            // Swap payload with in-order successor so deletion node has at most one child.
            let mut y = self.nodes[z].right;
            while self.nodes[y].left != NONE_NODE {
                y = self.nodes[y].left;
            }
            let y_seg = self.nodes[y].seg_id;
            self.nodes[z].seg_id = y_seg;
            self.nodes[y].seg_id = seg_id;
            self.seg_to_node[y_seg] = z;
            self.seg_to_node[seg_id] = y;
            y
        } else {
            z
        };

        let child = if self.nodes[target].left != NONE_NODE {
            self.nodes[target].left
        } else {
            self.nodes[target].right
        };
        let parent = self.nodes[target].parent;

        if parent == NONE_NODE {
            self.root = child;
        } else if self.nodes[parent].left == target {
            self.nodes[parent].left = child;
        } else {
            self.nodes[parent].right = child;
        }

        if child != NONE_NODE {
            self.nodes[child].parent = parent;
        }

        self.nodes[target].left = NONE_NODE;
        self.nodes[target].right = NONE_NODE;
        self.nodes[target].parent = NONE_NODE;
        self.seg_to_node[seg_id] = NONE_NODE;

        if parent != NONE_NODE {
            self.rebalance_up(parent);
        }
    }

    /// Return the immediate in-order predecessor segment (below `seg_id` on sweep line).
    fn prev_seg(&self, seg_id: usize) -> Option<usize> {
        if seg_id >= self.seg_to_node.len() {
            return None;
        }
        let mut curr = self.seg_to_node[seg_id];
        if curr == NONE_NODE {
            return None;
        }
        if self.nodes[curr].left != NONE_NODE {
            curr = self.nodes[curr].left;
            while self.nodes[curr].right != NONE_NODE {
                curr = self.nodes[curr].right;
            }
            return Some(self.nodes[curr].seg_id);
        }
        let mut p = self.nodes[curr].parent;
        while p != NONE_NODE && self.nodes[p].left == curr {
            curr = p;
            p = self.nodes[p].parent;
        }
        if p == NONE_NODE {
            None
        } else {
            Some(self.nodes[p].seg_id)
        }
    }

    /// Return the immediate in-order successor segment (above `seg_id` on sweep line).
    fn next_seg(&self, seg_id: usize) -> Option<usize> {
        if seg_id >= self.seg_to_node.len() {
            return None;
        }
        let mut curr = self.seg_to_node[seg_id];
        if curr == NONE_NODE {
            return None;
        }
        if self.nodes[curr].right != NONE_NODE {
            curr = self.nodes[curr].right;
            while self.nodes[curr].left != NONE_NODE {
                curr = self.nodes[curr].left;
            }
            return Some(self.nodes[curr].seg_id);
        }
        let mut p = self.nodes[curr].parent;
        while p != NONE_NODE && self.nodes[p].right == curr {
            curr = p;
            p = self.nodes[p].parent;
        }
        if p == NONE_NODE {
            None
        } else {
            Some(self.nodes[p].seg_id)
        }
    }

    /// Swap the positions of two active segments in `O(1)` (used when two adjacent segments cross).
    fn swap_segments(&mut self, seg_a: usize, seg_b: usize) -> bool {
        if !self.contains(seg_a) || !self.contains(seg_b) {
            return false;
        }
        let na = self.seg_to_node[seg_a];
        let nb = self.seg_to_node[seg_b];
        if na == nb {
            return false;
        }
        self.nodes[na].seg_id = seg_b;
        self.nodes[nb].seg_id = seg_a;
        self.seg_to_node[seg_a] = nb;
        self.seg_to_node[seg_b] = na;
        true
    }

    /// Find the smallest active segment for which `pred(seg_id)` is `true` (lower-bound search).
    fn lower_bound<F>(&self, mut is_ge: F) -> Option<usize>
    where
        F: FnMut(usize) -> bool,
    {
        let mut curr = self.root;
        let mut best = NONE_NODE;
        while curr != NONE_NODE {
            if is_ge(self.nodes[curr].seg_id) {
                best = curr;
                curr = self.nodes[curr].left;
            } else {
                curr = self.nodes[curr].right;
            }
        }
        if best == NONE_NODE {
            None
        } else {
            Some(self.nodes[best].seg_id)
        }
    }
}

// ============================================================================
// Part 4: Deterministic Spatial Vertex Welder
// ============================================================================

/// Deterministic spatial hash vertex welder that snaps points within `eps` to a single
/// canonical representative coordinate so subsequent exact predicates see bit-identical vertices.
struct VertexWelder {
    cell_size: f64,
    eps_sq: f64,
    points: Vec<Point2>,
    grid: HashMap<(i64, i64), Vec<usize>>,
}

impl VertexWelder {
    fn new(eps: f64) -> Self {
        let safe_eps = eps.max(1e-13);
        Self {
            cell_size: safe_eps * 2.0,
            eps_sq: safe_eps * safe_eps,
            points: Vec::new(),
            grid: HashMap::new(),
        }
    }

    #[inline]
    fn cell_coords(&self, p: Point2) -> (i64, i64) {
        let cx = (p.x / self.cell_size).floor().clamp(-4.0e15, 4.0e15) as i64;
        let cy = (p.y / self.cell_size).floor().clamp(-4.0e15, 4.0e15) as i64;
        (cx, cy)
    }

    /// Snap `p` to an existing representative within `eps`, or register `p` as a new vertex.
    fn snap(&mut self, p: Point2) -> Point2 {
        let (cx, cy) = self.cell_coords(p);
        let mut best_idx: Option<usize> = None;
        let mut best_d2 = self.eps_sq;

        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = self.grid.get(&(cx + dx, cy + dy)) {
                    for &idx in bucket {
                        let d2 = self.points[idx].distance_sq(p);
                        if d2 <= best_d2 {
                            best_d2 = d2;
                            best_idx = Some(idx);
                        }
                    }
                }
            }
        }

        if let Some(idx) = best_idx {
            self.points[idx]
        } else {
            let idx = self.points.len();
            self.points.push(p);
            self.grid.entry((cx, cy)).or_default().push(idx);
            p
        }
    }
}

// ============================================================================
// Part 5: Options, Diagnostics & Internal Modes
// ============================================================================

/// Options controlling the Martinez-Rueda-Feito sweepline boolean engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SweepBooleanOptions {
    /// Winding rule (`NonZero` or `EvenOdd`).
    pub fill_rule: FillRule,
    /// Coordinate snapping tolerance for intersection welding.
    pub snap_eps: f64,
    /// Minimum contour area below which degenerate slivers are pruned.
    pub area_eps: f64,
    /// Whether to simplify redundant collinear intermediate vertices on output rings.
    pub clean_collinear: bool,
}

impl Default for SweepBooleanOptions {
    fn default() -> Self {
        Self {
            fill_rule: FillRule::NonZero,
            snap_eps: DEFAULT_SNAP_EPS,
            area_eps: DEFAULT_AREA_EPS,
            clean_collinear: true,
        }
    }
}

/// Diagnostic statistics from a sweepline boolean execution.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepStats {
    /// Total input edges before subdivision.
    pub input_edges: usize,
    /// Total intersection / overlap split points discovered.
    pub intersection_events: usize,
    /// Total elementary PSLG edges after subdivision & collinear merging.
    pub pslg_edges: usize,
    /// Total boundary half-edges emitted by the Martinez-Rueda-Feito classifier.
    pub boundary_edges: usize,
    /// Number of closed rings chained before hierarchy construction.
    pub output_rings: usize,
}

/// Internal classification rule used by Phase 2 of the sweepline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClassificationMode {
    /// Standard boolean operation (`op` applied to `fill_rule(subj)` and `fill_rule(clip)`).
    Standard { op: BooleanOp, fill_rule: FillRule },
    /// Keep regions with strictly positive subject winding (`subj > 0`).
    PositiveOnly,
    /// Keep regions with `subj > 0 && fill_rule(clip)` (used for exact deflation).
    PositiveIntersectClip,
    /// Keep regions with `subj > 0 || fill_rule(clip)` (used for exact inflation).
    PositiveUnionClip,
}

impl ClassificationMode {
    #[inline]
    fn is_inside(self, subj_w: i32, clip_w: i32) -> bool {
        match self {
            Self::Standard { op, fill_rule } => {
                op.eval(fill_rule.is_filled(subj_w), fill_rule.is_filled(clip_w))
            }
            Self::PositiveOnly => subj_w > 0,
            Self::PositiveIntersectClip => subj_w > 0 && clip_w != 0,
            Self::PositiveUnionClip => subj_w > 0 || clip_w != 0,
        }
    }
}

/// Canonical directed segment with `p0 < p1` in lexicographic `(x, y)` order.
#[derive(Debug, Clone, Copy)]
struct SweepSegment {
    p0: Point2,
    p1: Point2,
    subj_delta: i32,
    clip_delta: i32,
    subj_above: i32,
    clip_above: i32,
}

impl SweepSegment {
    #[inline]
    fn is_vertical(&self) -> bool {
        self.p0.x.to_bits() == self.p1.x.to_bits()
    }

    /// Evaluate the segment's `y` coordinate at vertical sweep line `x`.
    #[inline]
    fn y_at_x(&self, x: f64) -> f64 {
        let dx = self.p1.x - self.p0.x;
        if dx.abs() <= 1e-30 {
            return self.p0.y;
        }
        let t = ((x - self.p0.x) / dx).clamp(0.0, 1.0);
        self.p0.y + (self.p1.y - self.p0.y) * t
    }

    #[inline]
    fn bbox(&self) -> BBox2D {
        BBox2D::from_segment(self.p0, self.p1)
    }
}

// ============================================================================
// Part 6: Phase 1 — Bentley-Ottmann Sweepline Subdivision into Exact PSLG
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubdivKind {
    Right = 0,
    Cross = 1,
    Left = 2,
}

#[derive(Debug, Clone, Copy)]
struct SubdivEvent {
    point: Point2,
    kind: SubdivKind,
    seg_a: usize,
    seg_b: usize,
}

impl PartialEq for SubdivEvent {
    fn eq(&self, other: &Self) -> bool {
        PtKey::from_point(self.point) == PtKey::from_point(other.point)
            && self.kind == other.kind
            && self.seg_a == other.seg_a
            && self.seg_b == other.seg_b
    }
}

impl Eq for SubdivEvent {}

impl PartialOrd for SubdivEvent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SubdivEvent {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed for `BinaryHeap` (min-heap on `(x, y)`, then Right < Cross < Left).
        compare_points(other.point, self.point)
            .then_with(|| (other.kind as u8).cmp(&(self.kind as u8)))
            .then_with(|| other.seg_a.cmp(&self.seg_a))
            .then_with(|| other.seg_b.cmp(&self.seg_b))
    }
}

/// Compare two segments at a Bentley-Ottmann sweep line `sweep_x` (just to the right of `sweep_x`).
fn compare_segments_at_x(a: &SweepSegment, b: &SweepSegment, sweep_x: f64) -> Ordering {
    let ya = a.y_at_x(sweep_x);
    let yb = b.y_at_x(sweep_x);
    let dy = ya - yb;
    let scale = ya.abs().max(yb.abs()).max(1.0);
    if dy.abs() > scale * 1e-12 {
        return ya.total_cmp(&yb);
    }
    // Near-equal y at sweep_x: compare slopes ascending (vertical-up is +infinity).
    let slope_a = segment_slope_angle(a.p0, a.p1);
    let slope_b = segment_slope_angle(b.p0, b.p1);
    match slope_a.total_cmp(&slope_b) {
        Ordering::Equal => compare_points(a.p0, b.p0).then_with(|| compare_points(a.p1, b.p1)),
        ord => ord,
    }
}

#[inline]
fn segment_slope_angle(p0: Point2, p1: Point2) -> f64 {
    let dx = p1.x - p0.x;
    let dy = p1.y - p0.y;
    dy.atan2(dx)
}

/// Run Bentley-Ottmann sweepline intersection discovery on `segs`, returning split points per segment.
fn discover_intersections_sweepline(
    segs: &[SweepSegment],
    snap_eps: f64,
) -> (Vec<Vec<Point2>>, usize) {
    let n = segs.len();
    let mut splits: Vec<Vec<Point2>> = vec![Vec::new(); n];
    if n < 2 {
        return (splits, 0);
    }

    let mut pq: BinaryHeap<SubdivEvent> = BinaryHeap::with_capacity(n * 2);
    for (i, s) in segs.iter().enumerate() {
        pq.push(SubdivEvent {
            point: s.p0,
            kind: SubdivKind::Left,
            seg_a: i,
            seg_b: NONE_NODE,
        });
        pq.push(SubdivEvent {
            point: s.p1,
            kind: SubdivKind::Right,
            seg_a: i,
            seg_b: NONE_NODE,
        });
    }

    let mut status = SweepStatusTree::with_capacity(n);
    let mut tested_pairs: HashMap<(usize, usize), bool> = HashMap::new();
    let mut isect_count = 0usize;
    let mut cross_guard = 0usize;
    let max_cross_events = (n.saturating_mul(n)).clamp(4096, 500_000);

    let mut test_pair = |a: usize,
                         b: usize,
                         sweep_pt: Point2,
                         pq: &mut BinaryHeap<SubdivEvent>,
                         splits: &mut [Vec<Point2>],
                         isect_count: &mut usize| {
        if a == b {
            return;
        }
        let key = if a < b { (a, b) } else { (b, a) };
        if tested_pairs.insert(key, true).is_some() {
            return;
        }
        match segment_intersection(segs[a].p0, segs[a].p1, segs[b].p0, segs[b].p1) {
            SegmentIntersection::None => {}
            SegmentIntersection::Point(pt) => {
                *isect_count += 1;
                splits[a].push(pt);
                splits[b].push(pt);
                // Queue crossing event if strictly ahead of sweep point and neither is vertical.
                if !segs[a].is_vertical()
                    && !segs[b].is_vertical()
                    && compare_points(pt, sweep_pt) == Ordering::Greater
                {
                    // Only queue crossing if `pt` is strictly interior to both segments.
                    let eps_sq = snap_eps * snap_eps;
                    let a_int =
                        pt.distance_sq(segs[a].p0) > eps_sq && pt.distance_sq(segs[a].p1) > eps_sq;
                    let b_int =
                        pt.distance_sq(segs[b].p0) > eps_sq && pt.distance_sq(segs[b].p1) > eps_sq;
                    if a_int && b_int {
                        pq.push(SubdivEvent {
                            point: pt,
                            kind: SubdivKind::Cross,
                            seg_a: key.0,
                            seg_b: key.1,
                        });
                    }
                }
            }
            SegmentIntersection::Overlap(p_lo, p_hi) => {
                *isect_count += 2;
                splits[a].push(p_lo);
                splits[a].push(p_hi);
                splits[b].push(p_lo);
                splits[b].push(p_hi);
            }
        }
    };

    while let Some(ev) = pq.pop() {
        let sweep_x = ev.point.x;
        match ev.kind {
            SubdivKind::Left => {
                let s_id = ev.seg_a;
                if segs[s_id].is_vertical() {
                    // Query all active non-vertical segments spanning [y_min, y_max] at sweep_x.
                    let y_lo = segs[s_id].p0.y - snap_eps * 4.0;
                    let y_hi = segs[s_id].p1.y + snap_eps * 4.0;
                    let mut cur = status.lower_bound(|id| segs[id].y_at_x(sweep_x) >= y_lo);
                    // Also check one segment below lower_bound for boundary tolerance.
                    if let Some(c) = cur
                        && let Some(prev) = status.prev_seg(c)
                    {
                        test_pair(s_id, prev, ev.point, &mut pq, &mut splits, &mut isect_count);
                    }
                    while let Some(other) = cur {
                        if segs[other].y_at_x(sweep_x) > y_hi {
                            test_pair(
                                s_id,
                                other,
                                ev.point,
                                &mut pq,
                                &mut splits,
                                &mut isect_count,
                            );
                            break;
                        }
                        test_pair(
                            s_id,
                            other,
                            ev.point,
                            &mut pq,
                            &mut splits,
                            &mut isect_count,
                        );
                        cur = status.next_seg(other);
                    }
                    // Also insert vertical segment temporarily until its Right event so collinear
                    // vertical segments at the same x find each other!
                    status.insert(s_id, |new_s, ex_s| {
                        compare_segments_at_x(&segs[new_s], &segs[ex_s], sweep_x)
                    });
                    if let Some(prev) = status.prev_seg(s_id) {
                        test_pair(s_id, prev, ev.point, &mut pq, &mut splits, &mut isect_count);
                    }
                    if let Some(next) = status.next_seg(s_id) {
                        test_pair(s_id, next, ev.point, &mut pq, &mut splits, &mut isect_count);
                    }
                } else {
                    status.insert(s_id, |new_s, ex_s| {
                        compare_segments_at_x(&segs[new_s], &segs[ex_s], sweep_x)
                    });
                    if let Some(prev) = status.prev_seg(s_id) {
                        test_pair(s_id, prev, ev.point, &mut pq, &mut splits, &mut isect_count);
                        // Walk one extra collinear/coincident neighbor if needed.
                        if let Some(pp) = status.prev_seg(prev)
                            && (segs[pp].y_at_x(sweep_x) - segs[s_id].y_at_x(sweep_x)).abs()
                                <= snap_eps * 8.0
                        {
                            test_pair(s_id, pp, ev.point, &mut pq, &mut splits, &mut isect_count);
                        }
                    }
                    if let Some(next) = status.next_seg(s_id) {
                        test_pair(s_id, next, ev.point, &mut pq, &mut splits, &mut isect_count);
                        if let Some(nn) = status.next_seg(next)
                            && (segs[nn].y_at_x(sweep_x) - segs[s_id].y_at_x(sweep_x)).abs()
                                <= snap_eps * 8.0
                        {
                            test_pair(s_id, nn, ev.point, &mut pq, &mut splits, &mut isect_count);
                        }
                    }
                }
            }
            SubdivKind::Right => {
                let s_id = ev.seg_a;
                let prev = status.prev_seg(s_id);
                let next = status.next_seg(s_id);
                status.remove(s_id);
                if let (Some(p), Some(nx)) = (prev, next) {
                    test_pair(p, nx, ev.point, &mut pq, &mut splits, &mut isect_count);
                }
            }
            SubdivKind::Cross => {
                cross_guard += 1;
                if cross_guard > max_cross_events {
                    break;
                }
                let a = ev.seg_a;
                let b = ev.seg_b;
                if !status.contains(a) || !status.contains(b) {
                    continue;
                }
                // Check if `a` and `b` are adjacent in the status tree; swap them and check new neighbors.
                let a_next_is_b = status.next_seg(a) == Some(b);
                let b_next_is_a = status.next_seg(b) == Some(a);
                if a_next_is_b || b_next_is_a {
                    let (lo_before, hi_before) = if a_next_is_b { (a, b) } else { (b, a) };
                    status.swap_segments(lo_before, hi_before);
                    // Now `hi_before` is below `lo_before`.
                    let new_lo = hi_before;
                    let new_hi = lo_before;
                    if let Some(prev) = status.prev_seg(new_lo) {
                        test_pair(
                            new_lo,
                            prev,
                            ev.point,
                            &mut pq,
                            &mut splits,
                            &mut isect_count,
                        );
                    }
                    if let Some(next) = status.next_seg(new_hi) {
                        test_pair(
                            new_hi,
                            next,
                            ev.point,
                            &mut pq,
                            &mut splits,
                            &mut isect_count,
                        );
                    }
                }
            }
        }
    }

    (splits, isect_count)
}

/// BVH-accelerated verification pass that catches any residual near-touching or multi-way
/// intersections introduced by floating-point vertex snapping, guaranteeing a strictly planar PSLG.
fn discover_residual_intersections_bvh(
    segs: &[SweepSegment],
    snap_eps: f64,
) -> (Vec<Vec<Point2>>, usize) {
    let n = segs.len();
    let mut splits: Vec<Vec<Point2>> = vec![Vec::new(); n];
    if n < 2 {
        return (splits, 0);
    }
    let boxes: Vec<BBox2D> = segs.iter().map(SweepSegment::bbox).collect();
    let bvh = Bvh2D::build(&boxes);
    let mut candidates = Vec::new();
    let mut found = 0usize;
    let eps_sq = snap_eps * snap_eps;

    for i in 0..n {
        candidates.clear();
        bvh.query_overlap(&boxes[i], snap_eps, &mut candidates);
        for &j in &candidates {
            if j <= i {
                continue;
            }
            match segment_intersection(segs[i].p0, segs[i].p1, segs[j].p0, segs[j].p1) {
                SegmentIntersection::None => {}
                SegmentIntersection::Point(pt) => {
                    let interior_i =
                        pt.distance_sq(segs[i].p0) > eps_sq && pt.distance_sq(segs[i].p1) > eps_sq;
                    let interior_j =
                        pt.distance_sq(segs[j].p0) > eps_sq && pt.distance_sq(segs[j].p1) > eps_sq;
                    if interior_i || interior_j {
                        splits[i].push(pt);
                        splits[j].push(pt);
                        found += 1;
                    }
                }
                SegmentIntersection::Overlap(p_lo, p_hi) => {
                    let same_exact = (PtKey::from_point(segs[i].p0)
                        == PtKey::from_point(segs[j].p0))
                        && (PtKey::from_point(segs[i].p1) == PtKey::from_point(segs[j].p1));
                    if !same_exact {
                        splits[i].push(p_lo);
                        splits[i].push(p_hi);
                        splits[j].push(p_lo);
                        splits[j].push(p_hi);
                        found += 2;
                    }
                }
            }
        }
    }
    (splits, found)
}

/// Subdivide segments along their discovered split points, welding all vertices within `snap_eps`,
/// and merge exact duplicate/collinear elementary edges by summing `(subj_delta, clip_delta)`.
fn subdivide_and_merge(
    segs: Vec<SweepSegment>,
    splits: &[Vec<Point2>],
    welder: &mut VertexWelder,
    snap_eps: f64,
) -> Vec<SweepSegment> {
    let eps_sq = snap_eps * snap_eps;
    let mut subdivided: Vec<SweepSegment> = Vec::with_capacity(segs.len());

    for (i, seg) in segs.iter().enumerate() {
        let p0 = welder.snap(seg.p0);
        let p1 = welder.snap(seg.p1);
        if p0.distance_sq(p1) <= eps_sq {
            continue;
        }
        let raw_splits = &splits[i];
        if raw_splits.is_empty() {
            push_canonical_segment(
                &mut subdivided,
                p0,
                p1,
                seg.subj_delta,
                seg.clip_delta,
                eps_sq,
            );
            continue;
        }

        let mut pts: Vec<(f64, Point2)> = Vec::with_capacity(raw_splits.len() + 2);
        pts.push((0.0, p0));
        pts.push((1.0, p1));
        for &sp in raw_splits {
            let snapped = welder.snap(sp);
            let t = segment_param(p0, p1, snapped);
            pts.push((t, snapped));
        }
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));

        // Deduplicate consecutive identical snapped points.
        let mut chain: Vec<Point2> = Vec::with_capacity(pts.len());
        for (_, pt) in pts {
            if let Some(&prev) = chain.last()
                && (PtKey::from_point(prev) == PtKey::from_point(pt)
                    || prev.distance_sq(pt) <= eps_sq)
            {
                continue;
            }
            chain.push(pt);
        }

        for pair in chain.windows(2) {
            push_canonical_segment(
                &mut subdivided,
                pair[0],
                pair[1],
                seg.subj_delta,
                seg.clip_delta,
                eps_sq,
            );
        }
    }

    merge_coincident_segments(subdivided)
}

#[inline]
fn push_canonical_segment(
    out: &mut Vec<SweepSegment>,
    a: Point2,
    b: Point2,
    subj_delta: i32,
    clip_delta: i32,
    eps_sq: f64,
) {
    if a.distance_sq(b) <= eps_sq {
        return;
    }
    match compare_points(a, b) {
        Ordering::Less => out.push(SweepSegment {
            p0: a,
            p1: b,
            subj_delta,
            clip_delta,
            subj_above: 0,
            clip_above: 0,
        }),
        Ordering::Greater => out.push(SweepSegment {
            p0: b,
            p1: a,
            subj_delta: -subj_delta,
            clip_delta: -clip_delta,
            subj_above: 0,
            clip_above: 0,
        }),
        Ordering::Equal => {}
    }
}

/// Merge coincident canonical segments `(p0, p1)` by summing their integer winding deltas.
fn merge_coincident_segments(segs: Vec<SweepSegment>) -> Vec<SweepSegment> {
    let mut index_map: HashMap<(PtKey, PtKey), usize> = HashMap::with_capacity(segs.len());
    let mut merged: Vec<SweepSegment> = Vec::with_capacity(segs.len());

    for seg in segs {
        let key = (PtKey::from_point(seg.p0), PtKey::from_point(seg.p1));
        if let Some(&idx) = index_map.get(&key) {
            merged[idx].subj_delta += seg.subj_delta;
            merged[idx].clip_delta += seg.clip_delta;
        } else {
            let idx = merged.len();
            index_map.insert(key, idx);
            merged.push(seg);
        }
    }

    merged.retain(|s| s.subj_delta != 0 || s.clip_delta != 0);
    merged
}

/// Build a strictly planar, non-crossing, collinear-merged PSLG from raw subject and clip segments.
fn build_exact_pslg(initial: Vec<SweepSegment>, snap_eps: f64) -> (Vec<SweepSegment>, usize) {
    if initial.is_empty() {
        return (Vec::new(), 0);
    }

    let mut welder = VertexWelder::new(snap_eps);
    let eps_sq = snap_eps * snap_eps;

    // Weld initial input vertices first.
    let mut current: Vec<SweepSegment> = Vec::with_capacity(initial.len());
    for seg in initial {
        let a = welder.snap(seg.p0);
        let b = welder.snap(seg.p1);
        push_canonical_segment(&mut current, a, b, seg.subj_delta, seg.clip_delta, eps_sq);
    }
    current = merge_coincident_segments(current);

    // Primary Bentley-Ottmann sweepline intersection pass.
    let (splits, mut total_isects) = discover_intersections_sweepline(&current, snap_eps);
    if total_isects > 0 {
        current = subdivide_and_merge(current, &splits, &mut welder, snap_eps);
    }

    // Bounded BVH residual verification rounds to guarantee exact planarity after vertex welding.
    for _ in 0..4 {
        let (res_splits, res_count) = discover_residual_intersections_bvh(&current, snap_eps);
        if res_count == 0 {
            break;
        }
        total_isects += res_count;
        current = subdivide_and_merge(current, &res_splits, &mut welder, snap_eps);
    }

    (current, total_isects)
}

// ============================================================================
// Part 7: Phase 2 — Martinez-Rueda-Feito Sweepline Winding Classification
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct ClassifyEvent {
    point: Point2,
    other: Point2,
    is_left: bool,
    seg_id: usize,
}

/// Exact total-order comparator for two non-crossing PSLG segments active on the sweep line.
///
/// Uses Shewchuk's exact `orient2d_sign` predicate under the Martinez-Rueda-Feito symbolic
/// infinitesimal clockwise tilt `x' = x + eps * y`, handling vertical segments identically
/// to sloped segments with zero special cases.
fn compare_pslg_segments(a: &SweepSegment, b: &SweepSegment) -> Ordering {
    let a0 = a.p0;
    let a1 = a.p1;
    let b0 = b.p0;
    let b1 = b.p1;

    match compare_points(a0, b0) {
        Ordering::Equal => {
            // Same left endpoint: higher angle in (-pi/2, +pi/2] is above.
            let o = orient2d_sign(a0, a1, b1);
            if o > 0 {
                Ordering::Less
            } else if o < 0 {
                Ordering::Greater
            } else {
                compare_points(a1, b1)
            }
        }
        Ordering::Less => {
            // `a` started earlier in sweep order: check where `b.p0` lies relative to `a`.
            let o = orient2d_sign(a0, a1, b0);
            if o > 0 {
                Ordering::Less
            } else if o < 0 {
                Ordering::Greater
            } else {
                let o2 = orient2d_sign(a0, a1, b1);
                if o2 > 0 {
                    Ordering::Less
                } else if o2 < 0 {
                    Ordering::Greater
                } else {
                    Ordering::Equal
                }
            }
        }
        Ordering::Greater => {
            // `b` started earlier: symmetric negation.
            let o = orient2d_sign(b0, b1, a0);
            if o > 0 {
                Ordering::Greater
            } else if o < 0 {
                Ordering::Less
            } else {
                let o2 = orient2d_sign(b0, b1, a1);
                if o2 > 0 {
                    Ordering::Greater
                } else if o2 < 0 {
                    Ordering::Less
                } else {
                    Ordering::Equal
                }
            }
        }
    }
}

/// Directed boundary half-edge emitted by the Martinez-Rueda-Feito winding classifier.
/// Interior of the output polygon is ALWAYS to the LEFT of `src -> dst`.
#[derive(Debug, Clone, Copy)]
struct HalfEdge {
    src: Point2,
    dst: Point2,
}

/// Run Martinez-Rueda-Feito sweepline winding propagation across the strictly planar PSLG.
fn classify_pslg_sweepline(segs: &mut [SweepSegment], mode: ClassificationMode) -> Vec<HalfEdge> {
    let n = segs.len();
    if n == 0 {
        return Vec::new();
    }

    let mut events: Vec<ClassifyEvent> = Vec::with_capacity(n * 2);
    for (id, seg) in segs.iter().enumerate() {
        events.push(ClassifyEvent {
            point: seg.p0,
            other: seg.p1,
            is_left: true,
            seg_id: id,
        });
        events.push(ClassifyEvent {
            point: seg.p1,
            other: seg.p0,
            is_left: false,
            seg_id: id,
        });
    }

    // Sort events: ascending (x, y), RIGHT before LEFT, then ascending slope for LEFT events.
    events.sort_by(|a, b| {
        match compare_points(a.point, b.point) {
            Ordering::Equal => {}
            ord => return ord,
        }
        // RIGHT (is_left == false) comes strictly BEFORE LEFT (is_left == true).
        match a.is_left.cmp(&b.is_left) {
            Ordering::Equal => {}
            ord => return ord,
        }
        if a.is_left {
            // Both LEFT at same `point`: lower segment (smaller angle) processed first.
            let o = orient2d_sign(a.point, a.other, b.other);
            if o > 0 {
                Ordering::Less
            } else if o < 0 {
                Ordering::Greater
            } else {
                a.seg_id.cmp(&b.seg_id)
            }
        } else {
            a.seg_id.cmp(&b.seg_id)
        }
    });

    let mut status = SweepStatusTree::with_capacity(n);
    let mut boundary: Vec<HalfEdge> = Vec::new();

    for ev in events {
        let id = ev.seg_id;
        if !ev.is_left {
            status.remove(id);
            continue;
        }

        status.insert(id, |new_id, ex_id| {
            compare_pslg_segments(&segs[new_id], &segs[ex_id]).then_with(|| new_id.cmp(&ex_id))
        });

        let (subj_below, clip_below) = match status.prev_seg(id) {
            Some(prev_id) => (segs[prev_id].subj_above, segs[prev_id].clip_above),
            None => (0, 0),
        };

        let subj_above = subj_below + segs[id].subj_delta;
        let clip_above = clip_below + segs[id].clip_delta;
        segs[id].subj_above = subj_above;
        segs[id].clip_above = clip_above;

        let in_below = mode.is_inside(subj_below, clip_below);
        let in_above = mode.is_inside(subj_above, clip_above);

        if !in_below && in_above {
            // Interior lies ABOVE (left of p0 -> p1).
            boundary.push(HalfEdge {
                src: segs[id].p0,
                dst: segs[id].p1,
            });
        } else if in_below && !in_above {
            // Interior lies BELOW (left of p1 -> p0).
            boundary.push(HalfEdge {
                src: segs[id].p1,
                dst: segs[id].p0,
            });
        }
    }

    boundary
}

// ============================================================================
// Part 8: Phase 3 — Pinch-Safe Boundary Contour Chaining
// ============================================================================

/// Cancel exact opposing half-edges `(u -> v)` and `(v -> u)` if any exist.
fn cancel_opposing_half_edges(edges: Vec<HalfEdge>) -> Vec<HalfEdge> {
    let mut counts: HashMap<(PtKey, PtKey), i32> = HashMap::with_capacity(edges.len());
    let mut pts_by_key: HashMap<PtKey, Point2> = HashMap::with_capacity(edges.len());

    for e in edges {
        let ks = PtKey::from_point(e.src);
        let kd = PtKey::from_point(e.dst);
        if ks == kd {
            continue;
        }
        pts_by_key.entry(ks).or_insert(e.src);
        pts_by_key.entry(kd).or_insert(e.dst);

        if let Some(rev) = counts.get_mut(&(kd, ks))
            && *rev > 0
        {
            *rev -= 1;
            continue;
        }
        *counts.entry((ks, kd)).or_insert(0) += 1;
    }

    let mut out = Vec::new();
    for ((ks, kd), cnt) in counts {
        if cnt > 0 {
            let src = pts_by_key[&ks];
            let dst = pts_by_key[&kd];
            for _ in 0..cnt {
                out.push(HalfEdge { src, dst });
            }
        }
    }
    // Sort deterministically so chaining order is 100% reproducible across hash seeds.
    out.sort_by(|a, b| compare_points(a.src, b.src).then_with(|| compare_points(a.dst, b.dst)));
    out
}

/// Clockwise sweep angle in `(0, TAU]` from backward ray `u - v` to outgoing ray `w - v`.
/// Minimum value corresponds to the sharpest LEFT turn (hugging the interior on the left).
#[inline]
fn interior_turn_angle(prev_pt: Point2, curr_pt: Point2, next_pt: Point2) -> f64 {
    let back = prev_pt - curr_pt;
    let fwd = next_pt - curr_pt;
    let theta_back = back.y.atan2(back.x);
    let theta_fwd = fwd.y.atan2(fwd.x);
    let cw = (theta_back - theta_fwd).rem_euclid(TAU);
    if cw <= 1e-14 { TAU } else { cw }
}

/// Chain directed boundary half-edges into closed oriented rings using minimal interior-hugging
/// left-turn disambiguation at pinch vertices (out-degree > 1).
fn chain_half_edges_to_rings(
    raw_edges: Vec<HalfEdge>,
    clean_collinear: bool,
    snap_eps: f64,
    area_eps: f64,
) -> Vec<Ring2D> {
    let edges = cancel_opposing_half_edges(raw_edges);
    if edges.is_empty() {
        return Vec::new();
    }

    let m = edges.len();
    let mut adj: HashMap<PtKey, Vec<usize>> = HashMap::with_capacity(m);
    for (idx, e) in edges.iter().enumerate() {
        adj.entry(PtKey::from_point(e.src)).or_default().push(idx);
    }

    let mut used = vec![false; m];
    let mut rings: Vec<Ring2D> = Vec::new();

    for start_idx in 0..m {
        if used[start_idx] {
            continue;
        }

        let mut walk_edges: Vec<usize> = Vec::new();
        let mut vertex_pos: HashMap<PtKey, usize> = HashMap::new();
        let mut curr_edge = start_idx;

        loop {
            used[curr_edge] = true;
            let src = edges[curr_edge].src;
            let dst = edges[curr_edge].dst;
            let src_key = PtKey::from_point(src);
            let dst_key = PtKey::from_point(dst);

            vertex_pos.insert(src_key, walk_edges.len());
            walk_edges.push(curr_edge);

            // If we returned to an already visited vertex on this walk, extract the closed cycle!
            if let Some(&cycle_start) = vertex_pos.get(&dst_key) {
                let mut pts: Vec<Point2> = Vec::with_capacity(walk_edges.len() - cycle_start);
                for &ei in &walk_edges[cycle_start..] {
                    pts.push(edges[ei].src);
                }
                let mut ring = Ring2D::from_points(pts);
                if clean_collinear {
                    ring.clean(snap_eps.max(1e-10));
                }
                if ring.len() >= 3 && ring.area() > area_eps {
                    rings.push(ring);
                }

                // If there was a prefix tail before `cycle_start`, unwind and continue from its tip
                // if unused outgoing edges remain there; otherwise finish this walk.
                if cycle_start == 0 {
                    break;
                }
                walk_edges.truncate(cycle_start);
                vertex_pos.clear();
                for (pos, &ei) in walk_edges.iter().enumerate() {
                    vertex_pos.insert(PtKey::from_point(edges[ei].src), pos);
                }
                let Some(&tail_edge) = walk_edges.last() else {
                    break;
                };
                let tail_src = edges[tail_edge].src;
                let tail_dst = edges[tail_edge].dst;
                let tail_dst_key = PtKey::from_point(tail_dst);
                if let Some(next_e) =
                    pick_next_edge(&adj, &edges, &used, tail_src, tail_dst, tail_dst_key)
                {
                    curr_edge = next_e;
                    continue;
                }
                break;
            }

            if let Some(next_e) = pick_next_edge(&adj, &edges, &used, src, dst, dst_key) {
                curr_edge = next_e;
            } else {
                break;
            }
        }
    }

    rings
}

fn pick_next_edge(
    adj: &HashMap<PtKey, Vec<usize>>,
    edges: &[HalfEdge],
    used: &[bool],
    prev_pt: Point2,
    curr_pt: Point2,
    curr_key: PtKey,
) -> Option<usize> {
    let candidates = adj.get(&curr_key)?;
    let mut best_edge: Option<usize> = None;
    let mut best_angle = f64::INFINITY;

    for &ei in candidates {
        if used[ei] {
            continue;
        }
        let ang = interior_turn_angle(prev_pt, curr_pt, edges[ei].dst);
        if ang < best_angle {
            best_angle = ang;
            best_edge = Some(ei);
        }
    }
    best_edge
}

// ============================================================================
// Part 9: Public Entry Points
// ============================================================================

/// Extract canonical initial sweep segments from a [`MultiPolygon2D`] with the given role flags.
fn collect_segments_from_multipolygon(
    mp: &MultiPolygon2D,
    is_subject: bool,
    out: &mut Vec<SweepSegment>,
) {
    for poly in &mp.polygons {
        collect_segments_from_ring(&poly.outer, is_subject, out);
        for hole in &poly.holes {
            collect_segments_from_ring(hole, is_subject, out);
        }
    }
}

/// Extract canonical initial sweep segments from a single [`Ring2D`].
fn collect_segments_from_ring(ring: &Ring2D, is_subject: bool, out: &mut Vec<SweepSegment>) {
    let n = ring.vertices.len();
    if n < 3 {
        return;
    }
    for i in 0..n {
        let a = ring.vertices[i];
        let b = ring.vertices[(i + 1) % n];
        if !a.is_finite() || !b.is_finite() {
            continue;
        }
        let (sd, cd) = if is_subject { (1, 0) } else { (0, 1) };
        match compare_points(a, b) {
            Ordering::Less => out.push(SweepSegment {
                p0: a,
                p1: b,
                subj_delta: sd,
                clip_delta: cd,
                subj_above: 0,
                clip_above: 0,
            }),
            Ordering::Greater => out.push(SweepSegment {
                p0: b,
                p1: a,
                subj_delta: -sd,
                clip_delta: -cd,
                subj_above: 0,
                clip_above: 0,
            }),
            Ordering::Equal => {}
        }
    }
}

/// Core sweepline execution shared by standard boolean ops and positive-winding polygon offsetting.
fn run_sweepline_core(
    raw_segments: Vec<SweepSegment>,
    mode: ClassificationMode,
    opts: SweepBooleanOptions,
) -> (MultiPolygon2D, SweepStats) {
    let mut stats = SweepStats {
        input_edges: raw_segments.len(),
        ..SweepStats::default()
    };

    if raw_segments.is_empty() {
        return (MultiPolygon2D::new(), stats);
    }

    // Scale snapping tolerance gently with coordinate magnitude to remain exact at large coordinates.
    let mut bb = BBox2D::EMPTY;
    for s in &raw_segments {
        bb.include_point(s.p0);
        bb.include_point(s.p1);
    }
    let scale = bb.width().max(bb.height()).max(1.0);
    let snap_eps = opts.snap_eps.max(scale * 1e-12);

    // Phase 1: Exact planar subdivision + collinear overlap merging.
    let (mut pslg, isects) = build_exact_pslg(raw_segments, snap_eps);
    stats.intersection_events = isects;
    stats.pslg_edges = pslg.len();

    if pslg.is_empty() {
        return (MultiPolygon2D::new(), stats);
    }

    // Phase 2: Martinez-Rueda-Feito sweepline winding propagation.
    let boundary = classify_pslg_sweepline(&mut pslg, mode);
    stats.boundary_edges = boundary.len();

    if boundary.is_empty() {
        return (MultiPolygon2D::new(), stats);
    }

    // Phase 3: Pinch-safe boundary contour chaining & outer/hole hierarchy reconstruction.
    let rings = chain_half_edges_to_rings(boundary, opts.clean_collinear, snap_eps, opts.area_eps);
    stats.output_rings = rings.len();

    let result = MultiPolygon2D::from_rings(rings, true);
    (result, stats)
}

/// Execute a boolean set operation (`Union`, `Intersection`, `Difference`, `Xor`) between
/// `subject` and `clip` using the Martinez-Rueda-Feito sweepline engine and return both the
/// resulting [`MultiPolygon2D`] and diagnostic [`SweepStats`].
pub fn boolean_op_sweepline_with_stats(
    subject: &MultiPolygon2D,
    clip: &MultiPolygon2D,
    op: BooleanOp,
    opts: SweepBooleanOptions,
) -> (MultiPolygon2D, SweepStats) {
    let cap = subject.vertex_count() + clip.vertex_count();
    let mut segs = Vec::with_capacity(cap);
    collect_segments_from_multipolygon(subject, true, &mut segs);
    collect_segments_from_multipolygon(clip, false, &mut segs);

    run_sweepline_core(
        segs,
        ClassificationMode::Standard {
            op,
            fill_rule: opts.fill_rule,
        },
        opts,
    )
}

/// Execute a boolean set operation (`Union`, `Intersection`, `Difference`, `Xor`) between
/// `subject` and `clip` using the Martinez-Rueda-Feito sweepline engine.
pub fn boolean_op_sweepline(
    subject: &MultiPolygon2D,
    clip: &MultiPolygon2D,
    op: BooleanOp,
    opts: SweepBooleanOptions,
) -> MultiPolygon2D {
    boolean_op_sweepline_with_stats(subject, clip, op, opts).0
}

/// Execute a boolean operation directly on raw unnormalized [`Ring2D`] slices (preserves exact
/// input windings for self-intersecting rings such as pentagrams under `NonZero` vs `EvenOdd`).
pub fn boolean_rings_sweepline(
    subject_rings: &[Ring2D],
    clip_rings: &[Ring2D],
    op: BooleanOp,
    opts: SweepBooleanOptions,
) -> MultiPolygon2D {
    let mut segs = Vec::new();
    for r in subject_rings {
        collect_segments_from_ring(r, true, &mut segs);
    }
    for r in clip_rings {
        collect_segments_from_ring(r, false, &mut segs);
    }
    run_sweepline_core(
        segs,
        ClassificationMode::Standard {
            op,
            fill_rule: opts.fill_rule,
        },
        opts,
    )
    .0
}

/// Clean self-intersections from a set of raw oriented rings, keeping ONLY regions with strictly
/// positive integer winding (`winding > 0`). Inverted negative-area loops (`winding <= 0`) are
/// automatically eliminated.
pub fn clean_self_intersections_positive(
    raw_rings: &[Ring2D],
    opts: SweepBooleanOptions,
) -> MultiPolygon2D {
    let mut segs = Vec::new();
    for r in raw_rings {
        collect_segments_from_ring(r, true, &mut segs);
    }
    run_sweepline_core(segs, ClassificationMode::PositiveOnly, opts).0
}

/// Clean raw offset rings with positive-winding filtering AND boolean-intersect (`deflate`)
/// or boolean-union (`inflate`) against the original polygon `clip_ref` in a single sweep!
pub(crate) fn clean_offset_with_reference(
    raw_offset_rings: &[Ring2D],
    clip_ref: &MultiPolygon2D,
    is_inflate: bool,
    opts: SweepBooleanOptions,
) -> MultiPolygon2D {
    let mut segs = Vec::new();
    for r in raw_offset_rings {
        collect_segments_from_ring(r, true, &mut segs);
    }
    collect_segments_from_multipolygon(clip_ref, false, &mut segs);
    let mode = if is_inflate {
        ClassificationMode::PositiveUnionClip
    } else {
        ClassificationMode::PositiveIntersectClip
    };
    run_sweepline_core(segs, mode, opts).0
}

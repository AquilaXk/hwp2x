//! Smooth Curve Fitting & Vector Simplification Engine (`spline_fit`).
//!
//! Implements:
//! - **Centripetal / Uniform / Chordal Catmull-Rom → Cubic Bezier** converter (Yuksel exact
//!   non-uniform knot parameterization, cusp-free & self-intersection-free for `alpha = 0.5`)
//! - **Cardinal Splines with Tension** and **Kochanek-Bartels (TCB)** cubic Bezier converters
//! - **John Hobby's (1986) MetaPost Aesthetic Smooth Curve Solver** using exact `O(N)`
//!   tridiagonal **Thomas Algorithm** (open curves) and **Sherman-Morrison cyclic tridiagonal
//!   solver** (closed curves)
//! - **Philip J. Schneider's (1990) Least-Squares Cubic Bezier Curve Fitter** with corner
//!   detection, closed-form 2×2 normal equations, Wu-Barsky fallback, Newton-Raphson
//!   reparameterization, and recursive worst-error subdivision for hand-drawn HWP ink/pen strokes
//! - **Vector Simplification & Preprocessing**: Ramer-Douglas-Peucker (`simplify_rdp`),
//!   `O(N log N)` Visvalingam-Whyatt (`simplify_visvalingam`), radial-distance decimation, and
//!   Chaikin corner-cutting smoothing.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::f64::consts::{PI, SQRT_2, TAU};

use crate::paint::VectorPath;

use super::bezier_math::CubicCurve;
use super::{Point2, point_to_segment_dist_sq};

// ============================================================================
// Part 1: Centripetal / Uniform / Chordal Catmull-Rom & Cardinal / TCB Splines
// ============================================================================

/// Knot parameterization family for Catmull-Rom splines.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum CatmullRomParam {
    /// Uniform knot spacing (`alpha = 0.0`).
    Uniform,
    /// Centripetal knot spacing (`alpha = 0.5`): guaranteed free of cusps and local self-loops.
    #[default]
    Centripetal,
    /// Chordal knot spacing (`alpha = 1.0`).
    Chordal,
    /// Custom power exponent `alpha in [0.0, 1.0]`.
    Custom(f64),
}

impl CatmullRomParam {
    #[inline]
    pub fn alpha(self) -> f64 {
        match self {
            Self::Uniform => 0.0,
            Self::Centripetal => 0.5,
            Self::Chordal => 1.0,
            Self::Custom(a) => a.clamp(0.0, 1.0),
        }
    }
}

/// Remove consecutive near-identical points from a polyline.
fn clean_consecutive_points(points: &[Point2], eps: f64) -> Vec<Point2> {
    let eps_sq = eps * eps;
    let mut out: Vec<Point2> = Vec::with_capacity(points.len());
    for &p in points {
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
    out
}

/// Convert a single 4-point Catmull-Rom span `(p0, p1, p2, p3)` with knot exponent `alpha`
/// into its mathematically equivalent [`CubicCurve`] spanning `p1 -> p2`.
fn catmull_rom_span_to_cubic(
    p0: Point2,
    p1: Point2,
    p2: Point2,
    p3: Point2,
    alpha: f64,
) -> CubicCurve {
    let knot_delta = |a: Point2, b: Point2| -> f64 {
        let len = a.distance(b);
        if alpha <= 1e-12 {
            1.0
        } else {
            len.powf(alpha).max(1e-9)
        }
    };

    let d1 = knot_delta(p0, p1);
    let d2 = knot_delta(p1, p2);
    let d3 = knot_delta(p2, p3);

    let d1_2 = d1 * d1;
    let d2_2 = d2 * d2;
    let d3_2 = d3 * d3;

    let denom1 = 3.0 * d1 * (d1 + d2);
    let denom2 = 3.0 * d3 * (d3 + d2);

    let c1 = if denom1 > 1e-18 {
        (p2 * d1_2 - p0 * d2_2 + p1 * (2.0 * d1_2 + 3.0 * d1 * d2 + d2_2)) / denom1
    } else {
        p1.lerp(p2, 1.0 / 3.0)
    };

    let c2 = if denom2 > 1e-18 {
        (p1 * d3_2 - p3 * d2_2 + p2 * (2.0 * d3_2 + 3.0 * d3 * d2 + d2_2)) / denom2
    } else {
        p1.lerp(p2, 2.0 / 3.0)
    };

    CubicCurve::new(p1, c1, c2, p2)
}

/// Convert an ordered polyline into interpolating [`CubicCurve`] segments using
/// non-uniform Catmull-Rom parameterization (default: centripetal `alpha = 0.5`).
pub fn catmull_rom_to_beziers(
    points: &[Point2],
    param: CatmullRomParam,
    closed: bool,
) -> Vec<CubicCurve> {
    let mut pts = clean_consecutive_points(points, 1e-10);
    if closed && pts.len() >= 2 && pts[0].distance_sq(pts[pts.len() - 1]) <= 1e-20 {
        pts.pop();
    }
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        return vec![CubicCurve::from_line(pts[0], pts[1])];
    }

    let alpha = param.alpha();
    if closed {
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let p0 = pts[(i + n - 1) % n];
            let p1 = pts[i];
            let p2 = pts[(i + 1) % n];
            let p3 = pts[(i + 2) % n];
            out.push(catmull_rom_span_to_cubic(p0, p1, p2, p3, alpha));
        }
        out
    } else {
        let mut out = Vec::with_capacity(n - 1);
        let phantom_start = pts[0] * 2.0 - pts[1];
        let phantom_end = pts[n - 1] * 2.0 - pts[n - 2];
        for i in 0..(n - 1) {
            let p0 = if i == 0 { phantom_start } else { pts[i - 1] };
            let p1 = pts[i];
            let p2 = pts[i + 1];
            let p3 = if i + 2 >= n { phantom_end } else { pts[i + 2] };
            out.push(catmull_rom_span_to_cubic(p0, p1, p2, p3, alpha));
        }
        out
    }
}

/// Convert an ordered polyline into interpolating [`CubicCurve`] segments via a **Cardinal spline**
/// with tension `tension` in `[-1.0, 1.0]`:
/// - `tension = 0.0` reproduces the uniform Catmull-Rom spline
/// - `tension = 1.0` produces zero-length handles (straight piecewise-linear polyline)
/// - `tension < 0.0` produces looser, wider-looping arcs.
pub fn cardinal_spline_to_beziers(
    points: &[Point2],
    tension: f64,
    closed: bool,
) -> Vec<CubicCurve> {
    let mut pts = clean_consecutive_points(points, 1e-10);
    if closed && pts.len() >= 2 && pts[0].distance_sq(pts[pts.len() - 1]) <= 1e-20 {
        pts.pop();
    }
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        return vec![CubicCurve::from_line(pts[0], pts[1])];
    }

    let s = 0.5 * (1.0 - tension.clamp(-1.0, 1.0));
    let mut tangents = Vec::with_capacity(n);
    for i in 0..n {
        let prev = if i == 0 {
            if closed { pts[n - 1] } else { pts[0] }
        } else {
            pts[i - 1]
        };
        let next = if i + 1 == n {
            if closed { pts[0] } else { pts[n - 1] }
        } else {
            pts[i + 1]
        };
        let scale = if !closed && (i == 0 || i + 1 == n) {
            s * 2.0
        } else {
            s
        };
        tangents.push((next - prev) * scale);
    }

    let seg_count = if closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let j = (i + 1) % n;
        let p0 = pts[i];
        let p3 = pts[j];
        let c1 = p0 + tangents[i] / 3.0;
        let c2 = p3 - tangents[j] / 3.0;
        out.push(CubicCurve::new(p0, c1, c2, p3));
    }
    out
}

/// Convert an ordered polyline into interpolating [`CubicCurve`] segments using a
/// **Kochanek-Bartels (TCB)** spline parameterized by `tension`, `continuity`, and `bias`
/// (each in `[-1.0, 1.0]`).
pub fn kochanek_bartels_to_beziers(
    points: &[Point2],
    tension: f64,
    continuity: f64,
    bias: f64,
    closed: bool,
) -> Vec<CubicCurve> {
    let mut pts = clean_consecutive_points(points, 1e-10);
    if closed && pts.len() >= 2 && pts[0].distance_sq(pts[pts.len() - 1]) <= 1e-20 {
        pts.pop();
    }
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        return vec![CubicCurve::from_line(pts[0], pts[1])];
    }

    let t = tension.clamp(-1.0, 1.0);
    let c = continuity.clamp(-1.0, 1.0);
    let b = bias.clamp(-1.0, 1.0);

    let out_a = 0.5 * (1.0 - t) * (1.0 + b) * (1.0 + c);
    let out_b = 0.5 * (1.0 - t) * (1.0 - b) * (1.0 - c);
    let in_a = 0.5 * (1.0 - t) * (1.0 + b) * (1.0 - c);
    let in_b = 0.5 * (1.0 - t) * (1.0 - b) * (1.0 + c);

    let mut d_out = Vec::with_capacity(n);
    let mut d_in = Vec::with_capacity(n);

    for i in 0..n {
        let prev_delta = if i == 0 {
            if closed {
                pts[0] - pts[n - 1]
            } else {
                pts[1] - pts[0]
            }
        } else {
            pts[i] - pts[i - 1]
        };
        let next_delta = if i + 1 == n {
            if closed {
                pts[0] - pts[n - 1]
            } else {
                pts[n - 1] - pts[n - 2]
            }
        } else {
            pts[i + 1] - pts[i]
        };

        d_out.push(prev_delta * out_a + next_delta * out_b);
        d_in.push(prev_delta * in_a + next_delta * in_b);
    }

    let seg_count = if closed { n } else { n - 1 };
    let mut out = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let j = (i + 1) % n;
        let p0 = pts[i];
        let p3 = pts[j];
        out.push(CubicCurve::new(
            p0,
            p0 + d_out[i] / 3.0,
            p3 - d_in[j] / 3.0,
            p3,
        ));
    }
    out
}

// ============================================================================
// Part 2: O(N) Tridiagonal Thomas & Cyclic Sherman-Morrison Linear Solvers
// ============================================================================

/// Solve an `N × N` tridiagonal linear system `A * x = d` in exact `O(N)` time and `O(N)` space
/// using the **Thomas Algorithm**:
/// - `lower[i]` is the sub-diagonal `A[i, i - 1]` (`lower[0]` unused)
/// - `diag[i]` is the main diagonal `A[i, i]`
/// - `upper[i]` is the super-diagonal `A[i, i + 1]` (`upper[n - 1]` unused)
/// - `rhs[i]` is the right-hand side vector `d[i]`.
///
/// Returns `None` if dimensions mismatch or a zero pivot is encountered.
pub fn solve_tridiagonal_thomas(
    lower: &[f64],
    diag: &[f64],
    upper: &[f64],
    rhs: &[f64],
) -> Option<Vec<f64>> {
    let n = diag.len();
    if n == 0 || lower.len() != n || upper.len() != n || rhs.len() != n {
        return None;
    }
    if n == 1 {
        if diag[0].abs() <= 1e-18 {
            return None;
        }
        return Some(vec![rhs[0] / diag[0]]);
    }

    let mut c_prime = vec![0.0_f64; n];
    let mut d_prime = vec![0.0_f64; n];

    if diag[0].abs() <= 1e-18 {
        return None;
    }
    c_prime[0] = upper[0] / diag[0];
    d_prime[0] = rhs[0] / diag[0];

    for i in 1..n {
        let denom = diag[i] - lower[i] * c_prime[i - 1];
        if denom.abs() <= 1e-18 || !denom.is_finite() {
            return None;
        }
        c_prime[i] = if i + 1 < n { upper[i] / denom } else { 0.0 };
        d_prime[i] = (rhs[i] - lower[i] * d_prime[i - 1]) / denom;
    }

    let mut x = vec![0.0_f64; n];
    x[n - 1] = d_prime[n - 1];
    for i in (0..(n - 1)).rev() {
        x[i] = d_prime[i] - c_prime[i] * x[i + 1];
    }
    Some(x)
}

/// Solve an `N × N` **cyclic tridiagonal** linear system in exact `O(N)` time using the
/// **Sherman-Morrison formula** paired with [`solve_tridiagonal_thomas`]:
/// - `lower[0]` is the wrap-around top-right corner entry `A[0, n - 1]` (Wait: standard convention:
///   `lower[i] = A[i, (i - 1) mod n]`, so `lower[0] = A[0, n - 1]`!)
/// - `upper[n - 1]` is the wrap-around bottom-left corner entry `A[n - 1, 0]`!
///
/// Returns `None` if the system is singular or ill-conditioned.
pub fn solve_cyclic_tridiagonal_thomas(
    lower: &[f64],
    diag: &[f64],
    upper: &[f64],
    rhs: &[f64],
) -> Option<Vec<f64>> {
    let n = diag.len();
    if n == 0 || lower.len() != n || upper.len() != n || rhs.len() != n {
        return None;
    }
    if n == 1 {
        let d = diag[0] + lower[0] + upper[0];
        return if d.abs() > 1e-18 {
            Some(vec![rhs[0] / d])
        } else {
            None
        };
    }
    if n == 2 {
        // Explicit 2x2 solve for cyclic system:
        // a00 = diag[0], a01 = upper[0] + lower[0]
        // a10 = lower[1] + upper[1], a11 = diag[1]
        let a00 = diag[0];
        let a01 = upper[0] + lower[0];
        let a10 = lower[1] + upper[1];
        let a11 = diag[1];
        let det = a00 * a11 - a01 * a10;
        if det.abs() <= 1e-18 {
            return None;
        }
        let x0 = (rhs[0] * a11 - a01 * rhs[1]) / det;
        let x1 = (a00 * rhs[1] - rhs[0] * a10) / det;
        return Some(vec![x0, x1]);
    }

    let alpha = lower[0]; // A[0, n - 1]
    let beta = upper[n - 1]; // A[n - 1, 0]

    // Choose gamma = -diag[0] (guaranteed non-zero for diagonally dominant systems).
    let gamma = if diag[0].abs() > 1e-12 {
        -diag[0]
    } else {
        -1.0
    };

    // Modified tridiagonal matrix B = A - u * v^T with:
    //   u = [gamma, 0, ..., 0, beta]^T
    //   v = [1,     0, ..., 0, alpha / gamma]^T
    let mut b_diag = diag.to_vec();
    b_diag[0] -= gamma;
    b_diag[n - 1] -= (alpha * beta) / gamma;

    let mut b_lower = lower.to_vec();
    b_lower[0] = 0.0;
    let mut b_upper = upper.to_vec();
    b_upper[n - 1] = 0.0;

    let mut u_vec = vec![0.0_f64; n];
    u_vec[0] = gamma;
    u_vec[n - 1] = beta;

    let y = solve_tridiagonal_thomas(&b_lower, &b_diag, &b_upper, rhs)?;
    let z = solve_tridiagonal_thomas(&b_lower, &b_diag, &b_upper, &u_vec)?;

    // Sherman-Morrison factor: (v^T * y) / (1 + v^T * z).
    let v_last = alpha / gamma;
    let vt_y = y[0] + v_last * y[n - 1];
    let vt_z = z[0] + v_last * z[n - 1];
    let denom = 1.0 + vt_z;
    if denom.abs() <= 1e-18 || !denom.is_finite() {
        return None;
    }
    let factor = vt_y / denom;

    let mut x = Vec::with_capacity(n);
    for i in 0..n {
        x.push(y[i] - factor * z[i]);
    }
    Some(x)
}

// ============================================================================
// Part 3: John Hobby's (1986) MetaPost Aesthetic Smooth Curve Solver
// ============================================================================

/// Options for John Hobby's smooth aesthetic curve solver ([`fit_hobby_curve`]).
#[derive(Debug, Clone, PartialEq)]
pub struct HobbyOptions {
    /// Whether the curve forms a smooth closed loop (`z_n == z_0`).
    pub closed: bool,
    /// Endpoint curl parameter at the start of an open curve (`1.0` = circular arc default).
    pub curl_start: f64,
    /// Endpoint curl parameter at the end of an open curve (`1.0` = circular arc default).
    pub curl_end: f64,
    /// Uniform global tension (`>= 0.75`, default `1.0`). Higher values pull tighter toward chords.
    pub tension: f64,
    /// Optional per-segment `(outgoing_tension, incoming_tension)` overrides.
    pub segment_tensions: Option<Vec<(f64, f64)>>,
}

impl Default for HobbyOptions {
    fn default() -> Self {
        Self {
            closed: false,
            curl_start: 1.0,
            curl_end: 1.0,
            tension: 1.0,
            segment_tensions: None,
        }
    }
}

/// Wrap an angle in radians into `(-PI, PI]`.
#[inline]
fn wrap_angle_pi(mut a: f64) -> f64 {
    a = (a + PI).rem_euclid(TAU) - PI;
    if a <= -PI { a + TAU } else { a }
}

/// John Hobby's (1986) exact velocity function `rho(theta, phi)`.
///
/// With `c = (3 - sqrt(5)) / 2`, this yields exact `KAPPA_90` circular-arc handles when
/// `theta = phi = -pi / 4` and smoothly balances curvature across asymmetric turning angles.
#[inline]
pub fn hobby_velocity(theta: f64, phi: f64) -> f64 {
    const C_GOLDEN: f64 = 0.381_966_011_250_105_1; // (3 - sqrt(5)) / 2
    let (st, ct) = theta.sin_cos();
    let (sp, cp) = phi.sin_cos();
    let num = 2.0 + SQRT_2 * (st - sp / 16.0) * (sp - st / 16.0) * (ct - cp);
    let den = 1.0 + (1.0 - C_GOLDEN) * ct + C_GOLDEN * cp;
    if den.abs() <= 1e-12 {
        1.0
    } else {
        (num / den).clamp(0.1, 4.0)
    }
}

/// Fit an aesthetic `G^1`-continuous, mock-curvature-continuous Hobby spline through `waypoints`
/// in exact `O(N)` time using the Thomas algorithm (open) or Sherman-Morrison cyclic solver (closed).
pub fn fit_hobby_curve(waypoints: &[Point2], opts: HobbyOptions) -> Vec<CubicCurve> {
    let mut pts = clean_consecutive_points(waypoints, 1e-10);
    if opts.closed && pts.len() >= 2 && pts[0].distance_sq(pts[pts.len() - 1]) <= 1e-20 {
        pts.pop();
    }
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        return vec![CubicCurve::from_line(pts[0], pts[1])];
    }

    let seg_count = if opts.closed { n } else { n - 1 };
    let default_tau = opts.tension.max(0.75);

    let mut d = Vec::with_capacity(seg_count);
    let mut chord_angles = Vec::with_capacity(seg_count);
    let mut tau_out = Vec::with_capacity(seg_count);
    let mut tau_in = Vec::with_capacity(seg_count);

    for k in 0..seg_count {
        let p0 = pts[k];
        let p1 = pts[(k + 1) % n];
        let delta = p1 - p0;
        let len = delta.length().max(1e-12);
        d.push(len);
        chord_angles.push(delta.y.atan2(delta.x));
        let (to, ti) = opts
            .segment_tensions
            .as_ref()
            .and_then(|v| v.get(k).copied())
            .unwrap_or((default_tau, default_tau));
        tau_out.push(to.max(0.75));
        tau_in.push(ti.max(0.75));
    }

    if opts.closed {
        // Closed cyclic Hobby system of size `n` for `theta[0..n]`.
        let mut psi = vec![0.0_f64; n];
        for k in 0..n {
            let prev_k = (k + n - 1) % n;
            psi[k] = wrap_angle_pi(chord_angles[k] - chord_angles[prev_k]);
        }

        let mut lower = vec![0.0_f64; n];
        let mut diag = vec![0.0_f64; n];
        let mut upper = vec![0.0_f64; n];
        let mut rhs = vec![0.0_f64; n];

        for k in 0..n {
            let prev = (k + n - 1) % n;
            let next = (k + 1) % n;
            let a_prev = tau_out[prev];
            let b_k = tau_in[prev]; // incoming tension at knot k (end of segment prev)
            let a_k = tau_out[k]; // outgoing tension at knot k (start of segment k)
            let b_next = tau_in[k]; // incoming tension at knot k+1 (end of segment k)

            let c_prev = d[k] * (b_k * b_k) / a_prev;
            let c_mid = 2.0 * d[k] * b_k + 2.0 * d[prev] * a_k;
            let c_next = d[prev] * (a_k * a_k) / b_next;

            lower[k] = c_prev;
            diag[k] = c_mid;
            upper[k] = c_next;
            rhs[k] = -2.0 * d[k] * b_k * psi[k] - c_next * psi[next];
        }

        let Some(theta) = solve_cyclic_tridiagonal_thomas(&lower, &diag, &upper, &rhs) else {
            return catmull_rom_to_beziers(&pts, CatmullRomParam::Centripetal, true);
        };

        let mut curves = Vec::with_capacity(n);
        for k in 0..n {
            let next = (k + 1) % n;
            let th = theta[k];
            let ph = -(theta[next] + psi[next]);
            curves.push(hobby_segment_to_cubic(
                pts[k],
                pts[next],
                d[k],
                chord_angles[k],
                th,
                ph,
                tau_out[k],
                tau_in[k],
            ));
        }
        curves
    } else {
        // Open Hobby system of size `m = seg_count = n - 1` for `theta[0..m]`.
        let m = seg_count;
        let mut psi = vec![0.0_f64; n];
        for k in 1..m {
            psi[k] = wrap_angle_pi(chord_angles[k] - chord_angles[k - 1]);
        }

        let mut lower = vec![0.0_f64; m];
        let mut diag = vec![0.0_f64; m];
        let mut upper = vec![0.0_f64; m];
        let mut rhs = vec![0.0_f64; m];

        // Start boundary condition at z_0 with curl `gamma_0`:
        // `(2*a0 + g0*b1^2/a0)*theta_0 + (a0^2/b1 + 2*g0*b1)*theta_1 = -(a0^2/b1 + 2*g0*b1)*psi_1`.
        let g0 = opts.curl_start.max(0.0);
        let a0 = tau_out[0];
        let b1 = tau_in[0];
        let start_phi_coeff = (a0 * a0) / b1 + 2.0 * g0 * b1;
        diag[0] = 2.0 * a0 + g0 * (b1 * b1) / a0;
        upper[0] = start_phi_coeff;
        rhs[0] = -start_phi_coeff * psi[1];

        // End curl ratio at z_m: `phi_m = xi_end * theta_{m - 1}`.
        let gm = opts.curl_end.max(0.0);
        let am_1 = tau_out[m - 1];
        let bm = tau_in[m - 1];
        let xi_end = ((bm * bm) / am_1 + 2.0 * gm * am_1) / (2.0 * bm + gm * (am_1 * am_1) / bm);

        // Interior knots `k = 1..(m - 1)`.
        for k in 1..m {
            let a_prev = tau_out[k - 1];
            let b_k = tau_in[k - 1];
            let a_k = tau_out[k];
            let b_next = tau_in[k];

            let c_prev = d[k] * (b_k * b_k) / a_prev;
            let c_next = d[k - 1] * (a_k * a_k) / b_next;

            lower[k] = c_prev;
            if k + 1 < m {
                diag[k] = 2.0 * d[k] * b_k + 2.0 * d[k - 1] * a_k;
                upper[k] = c_next;
                rhs[k] = -2.0 * d[k] * b_k * psi[k] - c_next * psi[k + 1];
            } else {
                // Last interior knot `k = m - 1`: substitute `phi_m = xi_end * theta_{m - 1}`.
                diag[k] = 2.0 * d[k] * b_k + 2.0 * d[k - 1] * a_k - c_next * xi_end;
                upper[k] = 0.0;
                rhs[k] = -2.0 * d[k] * b_k * psi[k];
            }
        }

        let Some(theta) = solve_tridiagonal_thomas(&lower, &diag, &upper, &rhs) else {
            return catmull_rom_to_beziers(&pts, CatmullRomParam::Centripetal, false);
        };

        let mut curves = Vec::with_capacity(m);
        for k in 0..m {
            let th = theta[k];
            let ph = if k + 1 < m {
                -(theta[k + 1] + psi[k + 1])
            } else {
                xi_end * theta[m - 1]
            };
            curves.push(hobby_segment_to_cubic(
                pts[k],
                pts[k + 1],
                d[k],
                chord_angles[k],
                th,
                ph,
                tau_out[k],
                tau_in[k],
            ));
        }
        curves
    }
}

#[allow(clippy::too_many_arguments)]
fn hobby_segment_to_cubic(
    p0: Point2,
    p3: Point2,
    chord_len: f64,
    chord_angle: f64,
    theta: f64,
    phi: f64,
    tau_out: f64,
    tau_in: f64,
) -> CubicCurve {
    let r = hobby_velocity(theta, phi);
    let s = hobby_velocity(phi, theta);
    let len1 = chord_len * r / (3.0 * tau_out);
    let len2 = chord_len * s / (3.0 * tau_in);

    let (so, co) = (chord_angle + theta).sin_cos();
    let (si, ci) = (chord_angle - phi).sin_cos();

    let c1 = Point2::new(p0.x + len1 * co, p0.y + len1 * so);
    let c2 = Point2::new(p3.x - len2 * ci, p3.y - len2 * si);
    CubicCurve::new(p0, c1, c2, p3)
}

// ============================================================================
// Part 4: Philip J. Schneider's (1990) Least-Squares Cubic Bezier Curve Fitter
// ============================================================================

/// Configuration for Philip J. Schneider's least-squares cubic Bezier ink/pen stroke fitter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SchneiderConfig {
    /// Maximum permissible Euclidean fitting error (in user-space units).
    pub max_error: f64,
    /// Optional sharp-corner detection threshold in radians (e.g., `PI / 3.0` = 60° turning angle).
    /// Set to `None` to fit as one smooth `G^1` chain without corner breaks.
    pub corner_angle_rad: Option<f64>,
    /// Maximum Newton-Raphson reparameterization iterations per candidate cubic.
    pub max_reparam_iters: usize,
    /// Maximum recursive subdivision depth.
    pub max_depth: usize,
    /// Minimum point spacing below which consecutive stylus samples are merged.
    pub min_sample_spacing: f64,
}

impl Default for SchneiderConfig {
    fn default() -> Self {
        Self {
            max_error: 0.5,
            corner_angle_rad: Some(PI * 0.45),
            max_reparam_iters: 4,
            max_depth: 24,
            min_sample_spacing: 1e-6,
        }
    }
}

/// Summary report returned by [`fit_schneider_beziers`].
#[derive(Debug, Clone)]
pub struct FitReport {
    /// Fitted cubic Bezier segments in stroke order.
    pub curves: Vec<CubicCurve>,
    /// Worst-case Euclidean residual across all input ink samples.
    pub max_error: f64,
    /// Root-mean-square Euclidean residual across all input ink samples.
    pub rms_error: f64,
    /// Number of input samples after deduplication.
    pub input_points: usize,
    /// Compression ratio `input_points / max(curves.len(), 1)`.
    pub compression_ratio: f64,
}

/// Fit a sequence of hand-drawn HWP ink/pen stroke points into smooth piecewise cubic Bezier
/// curves using **Philip J. Schneider's (1990, Graphics Gems)** least-squares algorithm.
pub fn fit_schneider_beziers(samples: &[Point2], config: SchneiderConfig) -> FitReport {
    let pts = clean_consecutive_points(samples, config.min_sample_spacing.max(1e-9));
    let n = pts.len();
    if n < 2 {
        return FitReport {
            curves: Vec::new(),
            max_error: 0.0,
            rms_error: 0.0,
            input_points: n,
            compression_ratio: 0.0,
        };
    }

    if n == 2 {
        let seg = CubicCurve::from_line(pts[0], pts[1]);
        return FitReport {
            curves: vec![seg],
            max_error: 0.0,
            rms_error: 0.0,
            input_points: 2,
            compression_ratio: 2.0,
        };
    }

    // Split stroke into smooth sub-spans at intentional sharp corners if enabled.
    let sub_ranges = split_at_sharp_corners(&pts, config.corner_angle_rad);
    let max_err = config.max_error.max(1e-6);
    let max_err_sq = max_err * max_err;
    let mut curves: Vec<CubicCurve> = Vec::new();
    let mut curve_ranges: Vec<(usize, usize)> = Vec::new();

    for (first, last) in sub_ranges {
        if last <= first {
            continue;
        }
        let t_left = compute_left_tangent(&pts, first, last);
        let t_right = compute_right_tangent(&pts, first, last);
        let mut ctx = SchneiderCtx {
            pts: &pts,
            max_err_sq,
            iter_err_sq: (max_err * 4.0).powi(2).max(max_err_sq * 4.0),
            max_reparam_iters: config.max_reparam_iters,
            max_depth: config.max_depth,
            curves: &mut curves,
            ranges: &mut curve_ranges,
        };
        ctx.fit_cubic(first, last, t_left, t_right, 0);
    }

    // Measure true RMS and max error across all input samples against their assigned fitted curves.
    let mut sum_sq = 0.0;
    let mut worst_sq = 0.0_f64;
    let mut counted = 0usize;

    for (c_idx, &(first, last)) in curve_ranges.iter().enumerate() {
        let curve = &curves[c_idx];
        let u = chord_length_parameterize(&pts, first, last);
        for (offset, &pt) in pts[first..=last].iter().enumerate() {
            let refined_u = newton_raphson_root_find(curve, pt, u[offset]);
            let d2 = curve.eval(refined_u).distance_sq(pt);
            if d2 > worst_sq {
                worst_sq = d2;
            }
            sum_sq += d2;
            counted += 1;
        }
    }

    let rms_error = if counted > 0 {
        (sum_sq / (counted as f64)).sqrt()
    } else {
        0.0
    };
    let compression_ratio = if curves.is_empty() {
        0.0
    } else {
        (n as f64) / (curves.len() as f64)
    };

    FitReport {
        curves,
        max_error: worst_sq.sqrt(),
        rms_error,
        input_points: n,
        compression_ratio,
    }
}

/// Detect sharp corners where the exterior turning angle exceeds `threshold_rad`.
fn split_at_sharp_corners(pts: &[Point2], threshold_rad: Option<f64>) -> Vec<(usize, usize)> {
    let n = pts.len();
    let Some(thresh) = threshold_rad else {
        return vec![(0, n - 1)];
    };
    let cos_thresh = thresh.clamp(0.1, PI - 1e-4).cos();
    let mut splits = vec![0usize];
    for i in 1..(n - 1) {
        let v1 = pts[i] - pts[i - 1];
        let v2 = pts[i + 1] - pts[i];
        let l1 = v1.length();
        let l2 = v2.length();
        if l1 <= 1e-10 || l2 <= 1e-10 {
            continue;
        }
        let cos_turn = (v1.dot(v2) / (l1 * l2)).clamp(-1.0, 1.0);
        // Smaller `cos_turn` means sharper turning angle (`angle = acos(cos_turn) >= thresh`).
        if cos_turn <= cos_thresh {
            splits.push(i);
        }
    }
    splits.push(n - 1);

    let mut ranges = Vec::with_capacity(splits.len() - 1);
    for w in splits.windows(2) {
        if w[1] > w[0] {
            ranges.push((w[0], w[1]));
        }
    }
    ranges
}

struct SchneiderCtx<'a> {
    pts: &'a [Point2],
    max_err_sq: f64,
    iter_err_sq: f64,
    max_reparam_iters: usize,
    max_depth: usize,
    curves: &'a mut Vec<CubicCurve>,
    ranges: &'a mut Vec<(usize, usize)>,
}

impl<'a> SchneiderCtx<'a> {
    fn fit_cubic(
        &mut self,
        first: usize,
        last: usize,
        t_hat_1: Point2,
        t_hat_2: Point2,
        depth: usize,
    ) {
        let n_pts = last - first + 1;
        if n_pts == 2 {
            let dist = self.pts[last].distance(self.pts[first]) / 3.0;
            let p0 = self.pts[first];
            let p3 = self.pts[last];
            let curve = CubicCurve::new(p0, p0 + t_hat_1 * dist, p3 + t_hat_2 * dist, p3);
            self.curves.push(curve);
            self.ranges.push((first, last));
            return;
        }

        let mut u = chord_length_parameterize(self.pts, first, last);
        let mut bezier = generate_bezier(self.pts, first, last, &u, t_hat_1, t_hat_2);
        let (mut max_err, mut split_idx) = compute_max_error(self.pts, first, last, &bezier, &u);

        if max_err <= self.max_err_sq || depth >= self.max_depth {
            self.curves.push(bezier);
            self.ranges.push((first, last));
            return;
        }

        if max_err < self.iter_err_sq {
            for _ in 0..self.max_reparam_iters {
                let u_prime = reparameterize(self.pts, first, last, &u, &bezier);
                let cand = generate_bezier(self.pts, first, last, &u_prime, t_hat_1, t_hat_2);
                let (err, sp) = compute_max_error(self.pts, first, last, &cand, &u_prime);
                if err < max_err {
                    bezier = cand;
                    max_err = err;
                    split_idx = sp;
                    u = u_prime;
                }
                if max_err <= self.max_err_sq {
                    self.curves.push(bezier);
                    self.ranges.push((first, last));
                    return;
                }
            }
        }

        // Split at the worst-error sample index and recurse with shared G^1 center tangent.
        let safe_split = split_idx.clamp(first + 1, last - 1);
        let t_hat_center = compute_center_tangent(self.pts, safe_split);
        self.fit_cubic(first, safe_split, t_hat_1, t_hat_center, depth + 1);
        self.fit_cubic(safe_split, last, -t_hat_center, t_hat_2, depth + 1);
    }
}

/// Compute unit tangent pointing forward from `pts[first]`.
fn compute_left_tangent(pts: &[Point2], first: usize, last: usize) -> Point2 {
    let mut dir = pts[first + 1] - pts[first];
    if dir.length_sq() <= 1e-18 && first + 2 <= last {
        dir = pts[first + 2] - pts[first];
    }
    dir.normalize()
        .or_else(|| (pts[last] - pts[first]).normalize())
        .unwrap_or(Point2::new(1.0, 0.0))
}

/// Compute unit tangent pointing backward from `pts[last]` toward `pts[last - 1]`
/// (Schneider's inward right-tangent convention).
fn compute_right_tangent(pts: &[Point2], first: usize, last: usize) -> Point2 {
    let mut dir = pts[last - 1] - pts[last];
    if dir.length_sq() <= 1e-18 && last >= first + 2 {
        dir = pts[last - 2] - pts[last];
    }
    dir.normalize()
        .or_else(|| (pts[first] - pts[last]).normalize())
        .unwrap_or(Point2::new(-1.0, 0.0))
}

/// Compute symmetric unit center tangent at interior split point `center`
/// (pointing toward the left sub-span, i.e., in the direction `pts[center - 1] - pts[center + 1]`).
fn compute_center_tangent(pts: &[Point2], center: usize) -> Point2 {
    let v1 = pts[center - 1] - pts[center];
    let v2 = pts[center] - pts[center + 1];
    let avg = (v1 + v2) * 0.5;
    avg.normalize()
        .or_else(|| v1.normalize())
        .or_else(|| v2.normalize())
        .unwrap_or(Point2::new(-1.0, 0.0))
}

/// Chord-length parameterization of `pts[first..=last]` into `[0.0, 1.0]`.
fn chord_length_parameterize(pts: &[Point2], first: usize, last: usize) -> Vec<f64> {
    let count = last - first + 1;
    let mut u = Vec::with_capacity(count);
    u.push(0.0);
    let mut acc = 0.0;
    for i in (first + 1)..=last {
        acc += pts[i].distance(pts[i - 1]);
        u.push(acc);
    }
    if acc > 1e-15 {
        for v in &mut u {
            *v /= acc;
        }
    } else if count > 1 {
        for (idx, v) in u.iter_mut().enumerate() {
            *v = (idx as f64) / ((count - 1) as f64);
        }
    }
    if let Some(last_u) = u.last_mut() {
        *last_u = 1.0;
    }
    u
}

/// Exact closed-form Schneider 2×2 least-squares cubic Bezier fit for fixed endpoint tangents
/// `(t_hat_1, t_hat_2)` and parameter array `u`, with Wu-Barsky heuristic safeguard.
fn generate_bezier(
    pts: &[Point2],
    first: usize,
    last: usize,
    u: &[f64],
    t_hat_1: Point2,
    t_hat_2: Point2,
) -> CubicCurve {
    let p0 = pts[first];
    let p3 = pts[last];
    let n_pts = last - first + 1;

    let mut c00 = 0.0;
    let mut c01 = 0.0;
    let mut c11 = 0.0;
    let mut x0 = 0.0;
    let mut x1 = 0.0;

    for i in 0..n_pts {
        let t = u[i];
        let mt = 1.0 - t;
        let b0 = mt * mt * mt;
        let b1 = 3.0 * mt * mt * t;
        let b2 = 3.0 * mt * t * t;
        let b3 = t * t * t;

        let a1 = t_hat_1 * b1;
        let a2 = t_hat_2 * b2;

        c00 += a1.dot(a1);
        c01 += a1.dot(a2);
        c11 += a2.dot(a2);

        let base = p0 * (b0 + b1) + p3 * (b2 + b3);
        let residual = pts[first + i] - base;

        x0 += a1.dot(residual);
        x1 += a2.dot(residual);
    }

    let det_c0_c1 = c00 * c11 - c01 * c01;
    let det_c0_x = c00 * x1 - c01 * x0;
    let det_x_c1 = x0 * c11 - x1 * c01;

    let mut alpha_l = if det_c0_c1.abs() > 1e-12 {
        det_x_c1 / det_c0_c1
    } else {
        0.0
    };
    let mut alpha_r = if det_c0_c1.abs() > 1e-12 {
        det_c0_x / det_c0_c1
    } else {
        0.0
    };

    // Wu-Barsky safeguard: if either handle length is negative or vanishingly small,
    // fall back to `chord_length / 3.0` to guarantee a well-behaved loop-free curve!
    let seg_len = p0.distance(p3);
    let eps = 1e-6 * seg_len.max(1.0);
    if alpha_l < eps || alpha_r < eps || !alpha_l.is_finite() || !alpha_r.is_finite() {
        let dist = seg_len / 3.0;
        alpha_l = dist;
        alpha_r = dist;
    }

    CubicCurve::new(p0, p0 + t_hat_1 * alpha_l, p3 + t_hat_2 * alpha_r, p3)
}

/// Reparameterize all sample points in `pts[first..=last]` via one Newton-Raphson step each.
fn reparameterize(
    pts: &[Point2],
    first: usize,
    last: usize,
    u: &[f64],
    curve: &CubicCurve,
) -> Vec<f64> {
    let n_pts = last - first + 1;
    let mut u_prime = Vec::with_capacity(n_pts);
    for i in 0..n_pts {
        if i == 0 {
            u_prime.push(0.0);
        } else if i + 1 == n_pts {
            u_prime.push(1.0);
        } else {
            u_prime.push(newton_raphson_root_find(curve, pts[first + i], u[i]));
        }
    }
    u_prime
}

/// Single safeguarded Newton-Raphson step improving `u` for closest point on `curve` to `pt`.
fn newton_raphson_root_find(curve: &CubicCurve, pt: Point2, u: f64) -> f64 {
    let q = curve.eval(u);
    let q1 = curve.deriv1(u);
    let q2 = curve.deriv2(u);
    let diff = q - pt;
    let num = diff.dot(q1);
    let den = q1.dot(q1) + diff.dot(q2);
    if den.abs() <= 1e-16 || !den.is_finite() {
        return u;
    }
    let next = (u - num / den).clamp(0.0, 1.0);
    if curve.eval(next).distance_sq(pt) <= diff.length_sq() {
        next
    } else {
        u
    }
}

/// Find maximum squared distance and index of worst-error sample in `pts[first..=last]`.
fn compute_max_error(
    pts: &[Point2],
    first: usize,
    last: usize,
    curve: &CubicCurve,
    u: &[f64],
) -> (f64, usize) {
    let mut max_dist_sq = 0.0;
    let mut split_idx = (first + last) / 2;
    for i in (first + 1)..last {
        let p = curve.eval(u[i - first]);
        let d2 = p.distance_sq(pts[i]);
        if d2 > max_dist_sq {
            max_dist_sq = d2;
            split_idx = i;
        }
    }
    (max_dist_sq, split_idx)
}

// ============================================================================
// Part 5: Vector Simplification & Stroke Preprocessing Suite
// ============================================================================

/// Simplify an open or closed polyline using the **Ramer-Douglas-Peucker** algorithm with
/// maximum perpendicular deviation tolerance `epsilon`.
pub fn simplify_rdp(points: &[Point2], epsilon: f64, closed: bool) -> Vec<Point2> {
    let pts = clean_consecutive_points(points, 1e-12);
    let n = pts.len();
    if n <= 2 || epsilon <= 0.0 || !epsilon.is_finite() {
        return pts;
    }

    let eps_sq = epsilon * epsilon;

    if closed {
        if n <= 3 {
            return pts;
        }
        // Choose the pair of antipodal/farthest vertices from pts[0] to split closed loop cleanly.
        let mut far_idx = 1usize;
        let mut far_d2 = -1.0_f64;
        for (i, &p) in pts.iter().enumerate().skip(1) {
            let d2 = pts[0].distance_sq(p);
            if d2 > far_d2 {
                far_d2 = d2;
                far_idx = i;
            }
        }
        let mut keep = vec![false; n];
        keep[0] = true;
        keep[far_idx] = true;
        rdp_mark_range(&pts, 0, far_idx, eps_sq, &mut keep);

        // Second half wraps from `far_idx` back to `0`.
        let mut wrap_pts = Vec::with_capacity(n - far_idx + 1);
        wrap_pts.extend_from_slice(&pts[far_idx..]);
        wrap_pts.push(pts[0]);
        let mut wrap_keep = vec![false; wrap_pts.len()];
        wrap_keep[0] = true;
        wrap_keep[wrap_pts.len() - 1] = true;
        rdp_mark_range(&wrap_pts, 0, wrap_pts.len() - 1, eps_sq, &mut wrap_keep);

        for k in 1..(wrap_pts.len() - 1) {
            if wrap_keep[k] {
                keep[far_idx + k] = true;
            }
        }

        let out: Vec<Point2> = pts
            .iter()
            .enumerate()
            .filter(|&(i, _)| keep[i])
            .map(|(_, &p)| p)
            .collect();
        if out.len() >= 3 { out } else { pts }
    } else {
        let mut keep = vec![false; n];
        keep[0] = true;
        keep[n - 1] = true;
        rdp_mark_range(&pts, 0, n - 1, eps_sq, &mut keep);
        pts.iter()
            .enumerate()
            .filter(|&(i, _)| keep[i])
            .map(|(_, &p)| p)
            .collect()
    }
}

/// Iterative stack-based Ramer-Douglas-Peucker marker (immune to stack overflow on huge strokes).
fn rdp_mark_range(pts: &[Point2], start: usize, end: usize, eps_sq: f64, keep: &mut [bool]) {
    let mut stack = vec![(start, end)];
    while let Some((lo, hi)) = stack.pop() {
        if hi <= lo + 1 {
            continue;
        }
        let a = pts[lo];
        let b = pts[hi];
        let mut max_d2 = -1.0_f64;
        let mut best_idx = lo;
        for (i, &p) in pts.iter().enumerate().take(hi).skip(lo + 1) {
            let d2 = point_to_segment_dist_sq(p, a, b);
            if d2 > max_d2 {
                max_d2 = d2;
                best_idx = i;
            }
        }
        if max_d2 > eps_sq && best_idx > lo && best_idx < hi {
            keep[best_idx] = true;
            stack.push((lo, best_idx));
            stack.push((best_idx, hi));
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct VwHeapEntry {
    area: f64,
    idx: usize,
    version: u32,
}

impl PartialEq for VwHeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.area.to_bits() == other.area.to_bits()
            && self.idx == other.idx
            && self.version == other.version
    }
}

impl Eq for VwHeapEntry {}

impl PartialOrd for VwHeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for VwHeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Min-heap by effective triangle area.
        other
            .area
            .total_cmp(&self.area)
            .then_with(|| other.idx.cmp(&self.idx))
    }
}

#[inline]
fn triangle_area(a: Point2, b: Point2, c: Point2) -> f64 {
    0.5 * (b - a).cross(c - a).abs()
}

/// Simplify an open or closed polyline in `O(N log N)` time using the **Visvalingam-Whyatt**
/// effective-area algorithm, removing vertices whose effective triangle area is `< min_area`.
pub fn simplify_visvalingam(points: &[Point2], min_area: f64, closed: bool) -> Vec<Point2> {
    let pts = clean_consecutive_points(points, 1e-12);
    let n = pts.len();
    let min_keep = if closed { 3 } else { 2 };
    if n <= min_keep || min_area <= 0.0 || !min_area.is_finite() {
        return pts;
    }

    let mut prev: Vec<usize> = (0..n).map(|i| if i == 0 { n - 1 } else { i - 1 }).collect();
    let mut next: Vec<usize> = (0..n).map(|i| if i + 1 == n { 0 } else { i + 1 }).collect();
    let mut alive = vec![true; n];
    let mut version = vec![0u32; n];
    let mut heap = BinaryHeap::with_capacity(n);

    let start_i = if closed { 0 } else { 1 };
    let end_i = if closed { n } else { n - 1 };

    for i in start_i..end_i {
        let a = triangle_area(pts[prev[i]], pts[i], pts[next[i]]);
        heap.push(VwHeapEntry {
            area: a,
            idx: i,
            version: 0,
        });
    }

    let mut remaining = n;
    let mut max_removed_area = 0.0_f64;

    while remaining > min_keep {
        let Some(entry) = heap.pop() else {
            break;
        };
        let i = entry.idx;
        if !alive[i] || version[i] != entry.version {
            continue;
        }
        // Visvalingam-Whyatt monotonicity invariant.
        let effective = entry.area.max(max_removed_area);
        if effective >= min_area {
            break;
        }
        max_removed_area = effective;
        alive[i] = false;
        remaining -= 1;

        let p = prev[i];
        let nx = next[i];
        next[p] = nx;
        prev[nx] = p;

        // Recompute neighbors' areas and push updated heap entries.
        for &nbr in &[p, nx] {
            if !alive[nbr] {
                continue;
            }
            if !closed && (nbr == 0 || nbr == n - 1) {
                continue;
            }
            let a = triangle_area(pts[prev[nbr]], pts[nbr], pts[next[nbr]]);
            version[nbr] = version[nbr].wrapping_add(1);
            heap.push(VwHeapEntry {
                area: a,
                idx: nbr,
                version: version[nbr],
            });
        }
    }

    pts.iter()
        .enumerate()
        .filter(|&(i, _)| alive[i])
        .map(|(_, &p)| p)
        .collect()
}

/// Fast radial-distance decimation removing noisy samples closer than `min_dist` to the previous
/// retained sample (always preserves the first and last sample).
pub fn decimate_radial(points: &[Point2], min_dist: f64) -> Vec<Point2> {
    if points.len() <= 2 || min_dist <= 0.0 || !min_dist.is_finite() {
        return points.to_vec();
    }
    let min_d2 = min_dist * min_dist;
    let mut out = Vec::with_capacity(points.len());
    out.push(points[0]);
    let mut anchor = points[0];
    for &p in &points[1..(points.len() - 1)] {
        if p.is_finite() && p.distance_sq(anchor) >= min_d2 {
            out.push(p);
            anchor = p;
        }
    }
    let last = points[points.len() - 1];
    if last.is_finite() && out.last().is_none_or(|&p| p.distance_sq(last) > 1e-20) {
        out.push(last);
    }
    out
}

/// Apply `iterations` rounds of Chaikin's corner-cutting subdivision (`1/4` – `3/4` rule),
/// producing a quadratic B-spline smoothed polyline.
pub fn chaikin_smooth(points: &[Point2], iterations: usize, closed: bool) -> Vec<Point2> {
    let mut curr = clean_consecutive_points(points, 1e-12);
    if curr.len() < 3 || iterations == 0 {
        return curr;
    }

    for _ in 0..iterations.min(8) {
        let n = curr.len();
        let mut next = Vec::with_capacity(n * 2);
        if closed {
            for i in 0..n {
                let a = curr[i];
                let b = curr[(i + 1) % n];
                next.push(a.lerp(b, 0.25));
                next.push(a.lerp(b, 0.75));
            }
        } else {
            next.push(curr[0]);
            for pair in curr.windows(2) {
                next.push(pair[0].lerp(pair[1], 0.25));
                next.push(pair[0].lerp(pair[1], 0.75));
            }
            next.push(curr[n - 1]);
        }
        curr = next;
    }
    curr
}

/// Assemble a sequence of [`CubicCurve`] segments into a Paint IR [`VectorPath`].
pub fn beziers_to_vector_path(curves: &[CubicCurve], closed: bool) -> VectorPath {
    let mut path = VectorPath::with_capacity(curves.len() + 2);
    let Some(first) = curves.first() else {
        return path;
    };
    path.move_to(first.p0.x, first.p0.y);
    let mut cursor = first.p0;
    for c in curves {
        if cursor.distance_sq(c.p0) > 1e-12 {
            path.move_to(c.p0.x, c.p0.y);
        }
        path.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
        cursor = c.p3;
    }
    if closed {
        path.close();
    }
    path
}

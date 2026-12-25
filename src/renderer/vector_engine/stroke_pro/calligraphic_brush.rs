//! Variable-Width Pressure-Sensitive & Calligraphic Pen Outline Generator.
//!
//! Synthesizes clean closed outline polygons and smooth cubic Bezier contours for HWP
//! tablet/stylus ink objects, brush strokes, and tilted calligraphic nib pens:
//! - Arbitrary `(t, left_width, right_width)` pressure profiles with `Linear`, `SmoothStep`,
//!   and Fritsch-Carlson `MonotoneCubic` interpolation (guaranteed overshoot-free & non-negative)
//! - Exact differential disk-envelope offset `E(s) = B(s) - r·r'·T ± r·sqrt(1 - r'²)·N` for
//!   smooth variable-width strokes with independent left and right profiles
//! - Tilted **Elliptical**, **Chisel**, and **Diamond** calligraphic nibs (`angle_rad`,
//!   `roundness`, `width`) evaluated via exact Minkowski support functions, plus combined
//!   calligraphic nib + stylus pressure scaling
//! - Smooth tapered start/end caps (`Pointed`, `Rounded`, `Flat`, `NibProfile`) and corner joins
//! - Adaptive arc-length / curvature centerline sampling and error-bounded cubic Bezier outline
//!   fitting (`fit_smooth_outline_beziers`).

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use crate::paint::{LineJoin, VectorPath};
use crate::renderer::vector_engine::boolean_pro::{
    BooleanOp, FillRule as BoolFillRule, MultiPolygon2D, Poly2D, Ring2D, SweepBooleanOptions,
    sweepline_bool::boolean_rings_sweepline,
};
use crate::renderer::vector_engine::curves::{CubicBezier, Point2};

use super::{
    CalligraphicNib, NibShape, PathSegment, PathSubpath, VariableWidthSample, circular_arc_cubics,
    extract_subpaths, sanitize_tol,
};

/// Default geometric tolerance for calligraphic brush outlines (px).
pub const DEFAULT_BRUSH_TOLERANCE: f64 = 0.08;

/// Interpolation method between discrete [`VariableWidthSample`] control points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WidthInterpolation {
    /// Piecewise linear interpolation between consecutive samples.
    Linear,
    /// C1 cubic Hermite smoothstep easing (`3u^2 - 2u^3`) between consecutive samples.
    SmoothStep,
    /// Fritsch-Carlson monotone piecewise cubic Hermite spline (C1 smooth, never overshoots).
    #[default]
    MonotoneCubic,
}

/// Start/end cap style for open variable-width and calligraphic strokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TaperCapStyle {
    /// Tapered pointed tip (cleanly joins left and right envelopes at the start/end point).
    Pointed,
    /// Smooth semicircular rounded cap matching the endpoint width.
    #[default]
    Rounded,
    /// Crisp flat butt cap connecting left and right envelope endpoints directly.
    Flat,
    /// Authentic calligraphic nib profile cap (tilted elliptical or chisel nib contour).
    NibProfile,
}

/// Configuration for variable-width and calligraphic outline synthesis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalligraphicBrushConfig {
    /// Geometric approximation tolerance in user-space pixels.
    pub tolerance: f64,
    /// Width-profile interpolation mode.
    pub interpolation: WidthInterpolation,
    /// Cap geometry at open subpath start.
    pub start_cap: TaperCapStyle,
    /// Cap geometry at open subpath end.
    pub end_cap: TaperCapStyle,
    /// Corner join style between non-tangent segments.
    pub join: LineJoin,
    /// Miter ratio limit before falling back to bevel join.
    pub miter_limit: f64,
    /// Whether to fit smooth cubic Beziers to the synthesized outline (when `false`, emits
    /// a dense precision polygon).
    pub fit_beziers: bool,
    /// Whether to run planar sweepline self-intersection union cleanup on the closed outline.
    pub clean_self_intersections: bool,
    /// Minimum adaptive samples per curved path segment.
    pub min_samples_per_segment: usize,
    /// Maximum adaptive samples per curved path segment.
    pub max_samples_per_segment: usize,
}

impl Default for CalligraphicBrushConfig {
    fn default() -> Self {
        Self {
            tolerance: DEFAULT_BRUSH_TOLERANCE,
            interpolation: WidthInterpolation::MonotoneCubic,
            start_cap: TaperCapStyle::Rounded,
            end_cap: TaperCapStyle::Rounded,
            join: LineJoin::Round,
            miter_limit: 4.0,
            fit_beziers: true,
            clean_self_intersections: false,
            min_samples_per_segment: 8,
            max_samples_per_segment: 128,
        }
    }
}

impl CalligraphicBrushConfig {
    /// Create a brush configuration tuned for smooth Bezier calligraphic strokes.
    pub fn calligraphic(tolerance: f64) -> Self {
        Self {
            tolerance: sanitize_tol(tolerance),
            start_cap: TaperCapStyle::NibProfile,
            end_cap: TaperCapStyle::NibProfile,
            join: LineJoin::Round,
            ..Self::default()
        }
    }

    /// Create a brush configuration tuned for pointed tapered stylus ink strokes.
    pub fn stylus_ink(tolerance: f64) -> Self {
        Self {
            tolerance: sanitize_tol(tolerance),
            interpolation: WidthInterpolation::MonotoneCubic,
            start_cap: TaperCapStyle::Pointed,
            end_cap: TaperCapStyle::Pointed,
            join: LineJoin::Round,
            ..Self::default()
        }
    }

    /// Enable or disable sweepline self-intersection cleanup.
    pub fn with_clean_self_intersections(mut self, clean: bool) -> Self {
        self.clean_self_intersections = clean;
        self
    }

    /// Enable or disable smooth cubic Bezier outline fitting.
    pub fn with_fit_beziers(mut self, fit: bool) -> Self {
        self.fit_beziers = fit;
        self
    }
}

/// Output of variable-width or calligraphic stroke outline generation.
#[derive(Debug, Clone, Default)]
pub struct CalligraphicOutlineResult {
    /// Final closed outline path (curves or polygon depending on `fit_beziers` / `clean_self_intersections`).
    pub outline: VectorPath,
    /// Sampled left envelope boundary points (from the last processed subpath or concatenated).
    pub left_boundary: Vec<Point2>,
    /// Sampled right envelope boundary points (ordered from start to end along the spine).
    pub right_boundary: Vec<Point2>,
    /// Closed polygonal representation (CCW outers, CW holes).
    pub contours: MultiPolygon2D,
    /// Total centerline samples evaluated across all subpaths.
    pub sample_count: usize,
    /// Number of cubic Bezier segments emitted in `outline`.
    pub bezier_segments: usize,
}

// ============================================================================
// Part 1: Variable-Width Pressure Profile Evaluation
// ============================================================================

/// Monotone / smooth variable-width profile over normalized arc length `t in [0, 1]`.
#[derive(Debug, Clone)]
pub struct WidthProfile {
    /// Sorted, sanitized width samples with `t in [0.0, 1.0]`.
    pub samples: Vec<VariableWidthSample>,
    /// Interpolation strategy.
    pub interpolation: WidthInterpolation,
    /// Precomputed Fritsch-Carlson tangents for `left_width`.
    left_tangents: Vec<f64>,
    /// Precomputed Fritsch-Carlson tangents for `right_width`.
    right_tangents: Vec<f64>,
}

impl WidthProfile {
    /// Construct a sanitized [`WidthProfile`] from arbitrary unsorted samples.
    pub fn new(raw_samples: &[VariableWidthSample], interpolation: WidthInterpolation) -> Self {
        let mut samples: Vec<VariableWidthSample> = raw_samples
            .iter()
            .filter(|s| {
                s.t.is_finite()
                    && s.left_width.is_finite()
                    && s.right_width.is_finite()
                    && s.pressure.is_finite()
            })
            .map(|s| VariableWidthSample {
                t: s.t.clamp(0.0, 1.0),
                left_width: s.left_width.max(0.0),
                right_width: s.right_width.max(0.0),
                pressure: s.pressure.clamp(0.0, 1.0),
            })
            .collect();

        if samples.is_empty() {
            samples.push(VariableWidthSample::symmetric(0.0, 0.5));
            samples.push(VariableWidthSample::symmetric(1.0, 0.5));
        }

        samples.sort_by(|a, b| a.t.total_cmp(&b.t));

        // Deduplicate samples with identical `t`, keeping the later specification.
        let mut dedup: Vec<VariableWidthSample> = Vec::with_capacity(samples.len());
        for s in samples {
            let merge_last = dedup
                .last()
                .is_some_and(|last| (s.t - last.t).abs() <= 1e-9);
            if merge_last {
                if let Some(last) = dedup.last_mut() {
                    *last = s;
                }
            } else {
                dedup.push(s);
            }
        }

        let left_vals: Vec<f64> = dedup.iter().map(|s| s.left_width).collect();
        let right_vals: Vec<f64> = dedup.iter().map(|s| s.right_width).collect();
        let ts: Vec<f64> = dedup.iter().map(|s| s.t).collect();

        let left_tangents = compute_fritsch_carlson_tangents(&ts, &left_vals);
        let right_tangents = compute_fritsch_carlson_tangents(&ts, &right_vals);

        Self {
            samples: dedup,
            interpolation,
            left_tangents,
            right_tangents,
        }
    }

    /// Uniform constant-width profile of full width `width` (`left = right = width / 2`).
    pub fn constant(width: f64) -> Self {
        let hw = (width * 0.5).max(0.0);
        Self::new(
            &[
                VariableWidthSample::symmetric(0.0, hw),
                VariableWidthSample::symmetric(1.0, hw),
            ],
            WidthInterpolation::Linear,
        )
    }

    /// Symmetric tapered brush profile ramping from `0` at start and end to full `width`.
    pub fn tapered(width: f64, taper_start: f64, taper_end: f64) -> Self {
        let hw = (width * 0.5).max(0.0);
        let ts = taper_start.clamp(0.0, 0.49);
        let te = taper_end.clamp(0.0, 0.49);
        let mut pts = Vec::with_capacity(5);
        if ts > 1e-6 {
            pts.push(VariableWidthSample::symmetric(0.0, 0.0));
            pts.push(VariableWidthSample::symmetric(ts, hw));
        } else {
            pts.push(VariableWidthSample::symmetric(0.0, hw));
        }
        if te > 1e-6 {
            let end_plateau = (1.0 - te).max(ts + 1e-4);
            if end_plateau > ts + 1e-4 {
                pts.push(VariableWidthSample::symmetric(end_plateau, hw));
            }
            pts.push(VariableWidthSample::symmetric(1.0, 0.0));
        } else {
            pts.push(VariableWidthSample::symmetric(1.0, hw));
        }
        Self::new(&pts, WidthInterpolation::MonotoneCubic)
    }

    /// Construct a tablet/stylus pressure profile from `(t, pressure)` pairs scaled by `base_width`.
    pub fn from_pressures(base_width: f64, pressures: &[(f64, f64)]) -> Self {
        let samples: Vec<VariableWidthSample> = pressures
            .iter()
            .map(|&(t, p)| VariableWidthSample::from_pressure(t, base_width, p))
            .collect();
        Self::new(&samples, WidthInterpolation::MonotoneCubic)
    }

    /// Evaluate `(left_width, right_width)` at normalized position `t in [0, 1]`.
    pub fn eval(&self, t: f64) -> (f64, f64) {
        let (lw, rw, _, _) = self.eval_with_deriv(t);
        (lw, rw)
    }

    /// Evaluate `(left_width, right_width, d_left_dt, d_right_dt)` at normalized position `t in [0, 1]`.
    pub fn eval_with_deriv(&self, t: f64) -> (f64, f64, f64, f64) {
        let n = self.samples.len();
        if n == 0 {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let t = t.clamp(0.0, 1.0);
        if n == 1 || t <= self.samples[0].t {
            let s = self.samples[0];
            return (s.left_width, s.right_width, 0.0, 0.0);
        }
        if t >= self.samples[n - 1].t {
            let s = self.samples[n - 1];
            return (s.left_width, s.right_width, 0.0, 0.0);
        }

        // Binary search interval `samples[idx].t <= t <= samples[idx + 1].t`.
        let idx = match self.samples.binary_search_by(|s| s.t.total_cmp(&t)) {
            Ok(i) => i.min(n - 2),
            Err(i) => i.saturating_sub(1).min(n - 2),
        };

        let s0 = self.samples[idx];
        let s1 = self.samples[idx + 1];
        let h = (s1.t - s0.t).max(1e-12);
        let u = ((t - s0.t) / h).clamp(0.0, 1.0);

        match self.interpolation {
            WidthInterpolation::Linear => {
                let lw = s0.left_width + (s1.left_width - s0.left_width) * u;
                let rw = s0.right_width + (s1.right_width - s0.right_width) * u;
                let dl = (s1.left_width - s0.left_width) / h;
                let dr = (s1.right_width - s0.right_width) / h;
                (lw.max(0.0), rw.max(0.0), dl, dr)
            }
            WidthInterpolation::SmoothStep => {
                let su = u * u * (3.0 - 2.0 * u);
                let dsu = 6.0 * u * (1.0 - u) / h;
                let lw = s0.left_width + (s1.left_width - s0.left_width) * su;
                let rw = s0.right_width + (s1.right_width - s0.right_width) * su;
                let dl = (s1.left_width - s0.left_width) * dsu;
                let dr = (s1.right_width - s0.right_width) * dsu;
                (lw.max(0.0), rw.max(0.0), dl, dr)
            }
            WidthInterpolation::MonotoneCubic => {
                let (lw, dl) = eval_hermite(
                    s0.left_width,
                    s1.left_width,
                    self.left_tangents[idx],
                    self.left_tangents[idx + 1],
                    h,
                    u,
                );
                let (rw, dr) = eval_hermite(
                    s0.right_width,
                    s1.right_width,
                    self.right_tangents[idx],
                    self.right_tangents[idx + 1],
                    h,
                    u,
                );
                (lw.max(0.0), rw.max(0.0), dl, dr)
            }
        }
    }

    /// Evaluate normalized average pressure multiplier at `t in [0, 1]`.
    pub fn eval_pressure_scale(&self, t: f64) -> f64 {
        let n = self.samples.len();
        if n == 0 {
            return 1.0;
        }
        let t = t.clamp(0.0, 1.0);
        if n == 1 || t <= self.samples[0].t {
            return self.samples[0].pressure;
        }
        if t >= self.samples[n - 1].t {
            return self.samples[n - 1].pressure;
        }
        let idx = match self.samples.binary_search_by(|s| s.t.total_cmp(&t)) {
            Ok(i) => i.min(n - 2),
            Err(i) => i.saturating_sub(1).min(n - 2),
        };
        let s0 = self.samples[idx];
        let s1 = self.samples[idx + 1];
        let h = (s1.t - s0.t).max(1e-12);
        let u = ((t - s0.t) / h).clamp(0.0, 1.0);
        let su = match self.interpolation {
            WidthInterpolation::Linear => u,
            WidthInterpolation::SmoothStep | WidthInterpolation::MonotoneCubic => {
                u * u * (3.0 - 2.0 * u)
            }
        };
        (s0.pressure + (s1.pressure - s0.pressure) * su).clamp(0.0, 1.0)
    }

    /// Maximum combined width (`left + right`) across all profile samples.
    pub fn max_total_width(&self) -> f64 {
        self.samples
            .iter()
            .map(|s| s.left_width + s.right_width)
            .fold(0.0_f64, f64::max)
    }
}

/// Evaluate cubic Hermite basis and first derivative with respect to `t` over interval length `h`.
#[inline]
fn eval_hermite(y0: f64, y1: f64, m0: f64, m1: f64, h: f64, u: f64) -> (f64, f64) {
    let u2 = u * u;
    let u3 = u2 * u;
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = u3 - 2.0 * u2 + u;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = u3 - u2;
    let val = h00 * y0 + h10 * h * m0 + h01 * y1 + h11 * h * m1;

    let dh00 = 6.0 * u2 - 6.0 * u;
    let dh10 = 3.0 * u2 - 4.0 * u + 1.0;
    let dh01 = -6.0 * u2 + 6.0 * u;
    let dh11 = 3.0 * u2 - 2.0 * u;
    let deriv = (dh00 * y0 + dh01 * y1) / h + dh10 * m0 + dh11 * m1;
    (val, deriv)
}

/// Compute Fritsch-Carlson (1980) monotone cubic Hermite slopes for `(ts[i], ys[i])`.
fn compute_fritsch_carlson_tangents(ts: &[f64], ys: &[f64]) -> Vec<f64> {
    let n = ts.len();
    if n <= 1 {
        return vec![0.0; n];
    }
    let mut deltas = vec![0.0; n - 1];
    for i in 0..(n - 1) {
        let dt = (ts[i + 1] - ts[i]).max(1e-12);
        deltas[i] = (ys[i + 1] - ys[i]) / dt;
    }

    let mut m = vec![0.0; n];
    m[0] = deltas[0];
    m[n - 1] = deltas[n - 2];
    for i in 1..(n - 1) {
        if deltas[i - 1] * deltas[i] <= 0.0 {
            m[i] = 0.0;
        } else {
            m[i] = 0.5 * (deltas[i - 1] + deltas[i]);
        }
    }

    // Fritsch-Carlson monotonicity limiter: ensure `alpha^2 + beta^2 <= 9`.
    for i in 0..(n - 1) {
        let d = deltas[i];
        if d.abs() <= 1e-12 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
        } else {
            let alpha = m[i] / d;
            let beta = m[i + 1] / d;
            let r2 = alpha * alpha + beta * beta;
            if r2 > 9.0 {
                let tau = 3.0 / r2.sqrt();
                m[i] = tau * alpha * d;
                m[i + 1] = tau * beta * d;
            }
        }
    }

    m
}

// ============================================================================
// Part 2: Analytical Calligraphic Nib Support Geometry
// ============================================================================

/// Evaluate the total perpendicular stroke thickness produced by `nib` when the pen moves along
/// unit tangent `tangent`.
///
/// For a tilted elliptical or chisel nib with major axis along `u = (cos θ, sin θ)` of length
/// `width` and minor axis `v = (-sin θ, cos θ)` of length `width * roundness`:
/// - Elliptical nib: `W(T) = 2 * sqrt((a · (u·N))^2 + (b · (v·N))^2)`
/// - Chisel nib (oriented rectangle): `W(T) = 2 * (a · |u·N| + b · |v·N|)`
/// - Diamond nib (rhombus): `W(T) = 2 * max(a · |u·N|, b · |v·N|)`
pub fn evaluate_nib_envelope_width(nib: &CalligraphicNib, tangent: Point2) -> f64 {
    let Some(t_unit) = tangent.normalize() else {
        return nib.width.max(0.0);
    };
    let n = t_unit.perp();
    let p_left = nib_support_offset(nib, n, 1.0);
    let p_right = nib_support_offset(nib, -n, 1.0);
    (p_left - p_right).dot(n).abs()
}

/// Compute the exact Minkowski support vector `p ∈ Nib` maximizing `p · dir` (scaled by `scale`).
fn nib_support_offset(nib: &CalligraphicNib, dir: Point2, scale: f64) -> Point2 {
    let s = scale.max(0.0);
    let a = 0.5 * nib.width.max(0.0) * s;
    let b = a * nib.roundness.clamp(0.01, 1.0);
    if a <= 1e-12 {
        return Point2::ZERO;
    }

    let (sin_a, cos_a) = nib.angle_rad.sin_cos();
    let u = Point2::new(cos_a, sin_a);
    let v = Point2::new(-sin_a, cos_a);

    let dn_u = dir.dot(u);
    let dn_v = dir.dot(v);

    match nib.shape {
        NibShape::Elliptical => {
            let denom = (a * dn_u).hypot(b * dn_v);
            if denom <= 1e-15 {
                u * a
            } else {
                u * (a * a * dn_u / denom) + v * (b * b * dn_v / denom)
            }
        }
        NibShape::Chisel => {
            // Oriented rectangle corners `±a*u ± b*v`. Use smooth hyper-corner transition only
            // within `1e-9` of axis alignment so support stays deterministic.
            let su = if dn_u >= 0.0 { 1.0 } else { -1.0 };
            let sv = if dn_v >= 0.0 { 1.0 } else { -1.0 };
            u * (su * a) + v * (sv * b)
        }
        NibShape::Diamond => {
            // Convex hull of `{±a*u, ±b*v}`.
            let proj_u = (a * dn_u).abs();
            let proj_v = (b * dn_v).abs();
            if proj_u >= proj_v {
                let su = if dn_u >= 0.0 { 1.0 } else { -1.0 };
                u * (su * a)
            } else {
                let sv = if dn_v >= 0.0 { 1.0 } else { -1.0 };
                v * (sv * b)
            }
        }
    }
}

/// Compute taper multiplier `in [0, 1]` from `nib.taper_start` and `nib.taper_end` at normalized
/// arc-length `t in [0, 1]`.
#[inline]
fn nib_taper_scale(nib: &CalligraphicNib, t: f64) -> f64 {
    let mut scale = 1.0_f64;
    let ts = nib.taper_start.clamp(0.0, 0.5);
    let te = nib.taper_end.clamp(0.0, 0.5);
    if ts > 1e-6 && t < ts {
        let u = (t / ts).clamp(0.0, 1.0);
        // Smooth cubic ease-out ramp for natural ink entry.
        scale = scale.min(u * u * (3.0 - 2.0 * u));
    }
    if te > 1e-6 && t > 1.0 - te {
        let u = ((1.0 - t) / te).clamp(0.0, 1.0);
        scale = scale.min(u * u * (3.0 - 2.0 * u));
    }
    scale
}

/// Build the nib contour points sweeping around the start or end cap of a calligraphic stroke,
/// from `start_offset` to `end_offset` around `center` in counter-clockwise or clockwise order.
fn build_nib_cap_points(
    center: Point2,
    nib: &CalligraphicNib,
    scale: f64,
    from_dir: Point2,
    to_dir: Point2,
    sweep_ccw: bool,
    steps: usize,
) -> Vec<Point2> {
    let mut out = Vec::new();
    let a = 0.5 * nib.width.max(0.0) * scale.max(0.0);
    if a <= 1e-9 {
        return out;
    }

    let ang0 = from_dir.y.atan2(from_dir.x);
    let ang1 = to_dir.y.atan2(to_dir.x);
    let mut delta = ang1 - ang0;
    if sweep_ccw {
        while delta <= 0.0 {
            delta += TAU;
        }
    } else {
        while delta >= 0.0 {
            delta -= TAU;
        }
    }

    let n = steps.max(4);
    for i in 1..n {
        let frac = (i as f64) / (n as f64);
        let ang = ang0 + delta * frac;
        let (s, c) = ang.sin_cos();
        let dir = Point2::new(c, s);
        let pt = center + nib_support_offset(nib, dir, scale);
        if out
            .last()
            .is_none_or(|prev: &Point2| prev.distance_sq(pt) > 1e-12)
        {
            out.push(pt);
        }
    }
    out
}

// ============================================================================
// Part 3: Centerline Adaptive Sampling & Envelope Synthesis
// ============================================================================

/// Sampled centerline spine frame.
#[derive(Debug, Clone, Copy)]
struct SpineSample {
    /// Arc-length normalized parameter `t in [0, 1]` along the subpath.
    t_norm: f64,
    /// Centerline position `B(s)`.
    pos: Point2,
    /// Unit tangent `T(s)`.
    tangent: Point2,
    /// Left-hand unit normal `N(s) = (-T.y, T.x)`.
    normal: Point2,
    /// `true` if a sharp corner occurs entering this sample (from previous segment).
    is_corner: bool,
    /// Incoming unit tangent before a sharp corner (if `is_corner`).
    prev_tangent: Point2,
}

/// Sample a [`PathSubpath`] adaptively according to curve flatness, curvature, and target width
/// variation so that the synthesized left/right envelopes maintain `<= config.tolerance` accuracy.
fn sample_subpath_spine(
    subpath: &PathSubpath,
    max_width: f64,
    config: &CalligraphicBrushConfig,
) -> (Vec<SpineSample>, f64) {
    if subpath.segments.is_empty() {
        return (Vec::new(), 0.0);
    }

    let seg_lens: Vec<f64> = subpath.segments.iter().map(|s| s.arc_length()).collect();
    let total_len: f64 = seg_lens.iter().sum();
    if total_len <= 1e-10 {
        return (Vec::new(), 0.0);
    }

    let tol = sanitize_tol(config.tolerance);
    let min_n = config.min_samples_per_segment.max(2);
    let max_n = config.max_samples_per_segment.max(min_n);

    let mut samples: Vec<SpineSample> = Vec::new();
    let mut cum_s = 0.0_f64;
    let mut last_end_tangent: Option<Point2> = None;

    for (seg_idx, &seg) in subpath.segments.iter().enumerate() {
        let slen = seg_lens[seg_idx];
        if slen <= 1e-10 {
            continue;
        }

        // Determine sample count based on segment geometry and stroke width.
        let steps = match seg {
            PathSegment::Line(a, b) => {
                // Sample lines finely enough for smooth nonlinear width profiles!
                let desired = ((slen / (max_width.max(4.0) * 0.25)).ceil() as usize)
                    .max(min_n)
                    .min(max_n);
                let _ = (a, b);
                desired
            }
            PathSegment::Quad(q) => {
                let flat_n = q.wang_subdivisions(tol * 0.5);
                let curve_n = ((slen * 0.15 / tol.sqrt()).ceil() as usize).max(flat_n * 2);
                curve_n.clamp(min_n, max_n)
            }
            PathSegment::Cubic(c) => {
                let flat_n = c.wang_subdivisions(tol * 0.5);
                let curve_n = ((slen * 0.15 / tol.sqrt()).ceil() as usize).max(flat_n * 2);
                curve_n.clamp(min_n, max_n)
            }
        };

        let start_tan = seg.start_tangent().unwrap_or(Point2::new(1.0, 0.0));
        let corner_here = if let Some(prev_t) = last_end_tangent {
            prev_t.dot(start_tan) < 0.996 // > ~5 degree corner
        } else {
            false
        };

        // Always emit start of first segment or corner transition; otherwise avoid duplicating
        // continuous segment join point.
        let start_i = if samples.is_empty() || corner_here {
            0
        } else {
            1
        };

        for i in start_i..=steps {
            let u = (i as f64) / (steps as f64);
            let local_s = seg.arc_length_to(u);
            let s = (cum_s + local_s).clamp(0.0, total_len);
            let t_norm = (s / total_len).clamp(0.0, 1.0);
            let pos = seg.eval(u);
            let tangent = seg.tangent_at(u).unwrap_or(start_tan);
            let normal = tangent.perp();
            let is_c = i == 0 && corner_here;
            let prev_t = if is_c {
                last_end_tangent.unwrap_or(tangent)
            } else {
                tangent
            };
            samples.push(SpineSample {
                t_norm,
                pos,
                tangent,
                normal,
                is_corner: is_c,
                prev_tangent: prev_t,
            });
        }

        last_end_tangent = seg.end_tangent().or(Some(start_tan));
        cum_s += slen;
    }

    (samples, total_len)
}

/// Emit corner join vertices on the outer side of a turn from `prev_n` to `curr_n` around `corner`.
fn append_corner_join(
    corner: Point2,
    prev_n: Point2,
    curr_n: Point2,
    radius: f64,
    config: &CalligraphicBrushConfig,
    out: &mut Vec<Point2>,
) {
    if radius <= 1e-9 {
        return;
    }
    let tol = sanitize_tol(config.tolerance);
    let dot = prev_n.dot(curr_n).clamp(-1.0, 1.0);
    if dot > 0.9995 {
        return;
    }
    let cross = prev_n.cross(curr_n);

    match config.join {
        LineJoin::Bevel => {
            // Direct chord between previous and next offset points (already emitted by caller).
        }
        LineJoin::Miter => {
            // Half-angle cos = sqrt((1 + dot) / 2); miter ratio = 1 / half_cos.
            let half_cos = (0.5 * (1.0 + dot)).max(0.0).sqrt();
            if half_cos > 1e-6
                && (1.0 / half_cos) <= config.miter_limit.max(1.0)
                && let Some(bisector) = (prev_n + curr_n).normalize()
            {
                let miter_len = radius / half_cos;
                out.push(corner + bisector * miter_len);
            }
        }
        LineJoin::Round => {
            let angle = dot.acos();
            let step_ang =
                (2.0 * (1.0 - (tol / radius).clamp(1e-4, 0.5)).acos()).clamp(0.05, FRAC_PI_2 * 0.5);
            let segs = ((angle / step_ang).ceil() as usize).clamp(2, 32);
            let start_ang = prev_n.y.atan2(prev_n.x);
            let signed_angle = if cross >= 0.0 { angle } else { -angle };
            for i in 1..segs {
                let a = start_ang + signed_angle * ((i as f64) / (segs as f64));
                let (s, c) = a.sin_cos();
                out.push(corner + Point2::new(c, s) * radius);
            }
        }
    }
}

/// Geometry descriptor for an open stroke start or end cap.
#[derive(Debug, Clone, Copy)]
struct CapSpec<'a> {
    center: Point2,
    tangent: Point2,
    left_w: f64,
    right_w: f64,
    is_end: bool,
    style: TaperCapStyle,
    nib: Option<(&'a CalligraphicNib, f64)>,
    tol: f64,
}

/// Emit cap points around an open endpoint described by `spec`.
fn append_taper_cap(spec: CapSpec<'_>, out: &mut Vec<Point2>) {
    let avg_r = 0.5 * (spec.left_w + spec.right_w);
    match spec.style {
        TaperCapStyle::Pointed => {
            if avg_r > 1e-6 {
                out.push(spec.center);
            }
        }
        TaperCapStyle::Flat => {
            // Straight segment directly connects left to right (or right to left).
        }
        TaperCapStyle::Rounded => {
            if avg_r <= 1e-6 {
                return;
            }
            let n = spec.tangent.perp();
            let step_ang = (2.0 * (1.0 - (spec.tol / avg_r).clamp(1e-4, 0.5)).acos())
                .clamp(0.06, FRAC_PI_2 * 0.5);
            let segs = ((PI / step_ang).ceil() as usize).clamp(6, 32);
            // At end cap: sweep from +N (left) through +T (forward) to -N (right).
            // At start cap: sweep from -N (right) through -T (backward) to +N (left).
            for i in 1..segs {
                let frac = (i as f64) / (segs as f64);
                let phi = frac * PI;
                let (s, c) = phi.sin_cos();
                let r_interp = if spec.is_end {
                    spec.left_w * (1.0 - frac) + spec.right_w * frac
                } else {
                    spec.right_w * (1.0 - frac) + spec.left_w * frac
                };
                let pt = if spec.is_end {
                    spec.center + n * (r_interp * c) + spec.tangent * (r_interp * s)
                } else {
                    spec.center + n * (-r_interp * c) - spec.tangent * (r_interp * s)
                };
                out.push(pt);
            }
        }
        TaperCapStyle::NibProfile => {
            if let Some((nib_ref, scale)) = spec.nib {
                let n = spec.tangent.perp();
                let pts = if spec.is_end {
                    // Sweep clockwise from +N through +T to -N.
                    build_nib_cap_points(spec.center, nib_ref, scale, n, -n, false, 12)
                } else {
                    // Sweep clockwise from -N through -T to +N.
                    build_nib_cap_points(spec.center, nib_ref, scale, -n, n, false, 12)
                };
                out.extend(pts);
            } else {
                append_taper_cap(
                    CapSpec {
                        style: TaperCapStyle::Rounded,
                        nib: None,
                        ..spec
                    },
                    out,
                );
            }
        }
    }
}

/// Remove near-duplicate consecutive vertices from a boundary polyline.
fn dedup_polyline(pts: &[Point2], eps: f64) -> Vec<Point2> {
    let eps_sq = eps * eps;
    let mut out = Vec::with_capacity(pts.len());
    for &p in pts {
        if !p.is_finite() {
            continue;
        }
        if out
            .last()
            .is_none_or(|prev: &Point2| prev.distance_sq(p) > eps_sq)
        {
            out.push(p);
        }
    }
    out
}

/// Build left and right envelope polylines for a variable-width stroke on a single [`PathSubpath`].
fn build_variable_width_envelopes(
    subpath: &PathSubpath,
    profile: &WidthProfile,
    config: &CalligraphicBrushConfig,
) -> (Vec<Point2>, Vec<Point2>, Vec<SpineSample>) {
    let max_w = profile.max_total_width().max(1.0);
    let (samples, total_len) = sample_subpath_spine(subpath, max_w, config);
    if samples.len() < 2 || total_len <= 1e-10 {
        return (Vec::new(), Vec::new(), samples);
    }

    let mut left_pts = Vec::with_capacity(samples.len() * 2);
    let mut right_pts = Vec::with_capacity(samples.len() * 2);

    for sp in &samples {
        let (lw, rw, dl_dt, dr_dt) = profile.eval_with_deriv(sp.t_norm);

        // Exact variable-radius disk envelope:
        // E_left(s)  = B(s) - r_L * (dr_L/ds) * T + r_L * sqrt(1 - (dr_L/ds)^2) * N
        // E_right(s) = B(s) - r_R * (dr_R/ds) * T - r_R * sqrt(1 - (dr_R/ds)^2) * N
        let dl_ds = (dl_dt / total_len).clamp(-0.92, 0.92);
        let dr_ds = (dr_dt / total_len).clamp(-0.92, 0.92);
        let cos_l = (1.0 - dl_ds * dl_ds).max(0.0).sqrt();
        let cos_r = (1.0 - dr_ds * dr_ds).max(0.0).sqrt();

        if sp.is_corner {
            let prev_n = sp.prev_tangent.perp();
            let curr_n = sp.normal;
            let turn = sp.prev_tangent.cross(sp.tangent);
            // Add outer join on the convex side of the bend.
            if turn < -1e-4 {
                // Turning right -> left side is outer!
                left_pts.push(sp.pos + prev_n * lw);
                append_corner_join(sp.pos, prev_n, curr_n, lw, config, &mut left_pts);
            } else if turn > 1e-4 {
                // Turning left -> right side is outer!
                right_pts.push(sp.pos - prev_n * rw);
                append_corner_join(sp.pos, -prev_n, -curr_n, rw, config, &mut right_pts);
            }
        }

        let lp = sp.pos - sp.tangent * (lw * dl_ds) + sp.normal * (lw * cos_l);
        let rp = sp.pos - sp.tangent * (rw * dr_ds) - sp.normal * (rw * cos_r);
        left_pts.push(lp);
        right_pts.push(rp);
    }

    (
        dedup_polyline(&left_pts, 1e-7),
        dedup_polyline(&right_pts, 1e-7),
        samples,
    )
}

/// Build left and right envelope polylines for a calligraphic nib stroke (with optional pressure
/// modulation profile) on a single [`PathSubpath`].
fn build_calligraphic_envelopes(
    subpath: &PathSubpath,
    nib: &CalligraphicNib,
    pressure_profile: Option<&WidthProfile>,
    config: &CalligraphicBrushConfig,
) -> (Vec<Point2>, Vec<Point2>, Vec<SpineSample>) {
    let max_w = nib.width.max(1.0);
    let (samples, total_len) = sample_subpath_spine(subpath, max_w, config);
    if samples.len() < 2 || total_len <= 1e-10 {
        return (Vec::new(), Vec::new(), samples);
    }

    let mut left_pts = Vec::with_capacity(samples.len() * 2);
    let mut right_pts = Vec::with_capacity(samples.len() * 2);

    let mut prev_normal: Option<Point2> = None;

    for sp in &samples {
        let taper = nib_taper_scale(nib, sp.t_norm);
        let press = pressure_profile.map_or(1.0, |p| p.eval_pressure_scale(sp.t_norm));
        let scale = (taper * press).max(0.0);

        // If the stroke turns sharply at a corner or sweeps across a chisel nib edge,
        // emit intermediate nib-support transition points on the outer side!
        if let Some(pn) = prev_normal {
            let dot = pn.dot(sp.normal).clamp(-1.0, 1.0);
            if dot < 0.985 {
                let turn = pn.cross(sp.normal);
                if turn < 0.0 {
                    // Left side is outer: sweep nib support clockwise from `pn` to `sp.normal`.
                    let arc = build_nib_cap_points(sp.pos, nib, scale, pn, sp.normal, false, 6);
                    left_pts.extend(arc);
                } else if turn > 0.0 {
                    // Right side is outer: sweep nib support counter-clockwise from `-pn` to `-sp.normal`.
                    let arc = build_nib_cap_points(sp.pos, nib, scale, -pn, -sp.normal, true, 6);
                    right_pts.extend(arc);
                }
            }
        }

        let off_l = nib_support_offset(nib, sp.normal, scale);
        let off_r = nib_support_offset(nib, -sp.normal, scale);

        left_pts.push(sp.pos + off_l);
        right_pts.push(sp.pos + off_r);
        prev_normal = Some(sp.normal);
    }

    (
        dedup_polyline(&left_pts, 1e-7),
        dedup_polyline(&right_pts, 1e-7),
        samples,
    )
}

// ============================================================================
// Part 4: Smooth Cubic Bezier Outline Synthesis (Tangent-Guided Fitting)
// ============================================================================

/// Detect sharp corner indices in a polyline where turning angle exceeds `cos_thresh`.
fn detect_polyline_corners(pts: &[Point2], closed: bool, cos_thresh: f64) -> Vec<usize> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let mut corners = Vec::new();
    let start = if closed { 0 } else { 1 };
    let end = if closed { n } else { n - 1 };

    for i in start..end {
        let prev = pts[(i + n - 1) % n];
        let curr = pts[i];
        let next = pts[(i + 1) % n];
        if let (Some(d1), Some(d2)) = ((curr - prev).normalize(), (next - curr).normalize())
            && d1.dot(d2) < cos_thresh
        {
            corners.push(i);
        }
    }
    corners
}

/// Chord-length parameterization of `pts[0..m]` mapped to `[0, 1]`.
fn chord_length_params(pts: &[Point2]) -> Vec<f64> {
    let m = pts.len();
    let mut u = vec![0.0; m];
    let mut total = 0.0;
    for i in 1..m {
        total += pts[i].distance(pts[i - 1]);
        u[i] = total;
    }
    if total > 1e-12 {
        for v in &mut u {
            *v /= total;
        }
        u[m - 1] = 1.0;
    }
    u
}

/// Fit a single cubic Bezier with prescribed unit end tangents `t_left` and `t_right` (Schneider
/// least-squares method) to a smooth open point run `pts`.
fn fit_single_cubic_with_tangents(
    pts: &[Point2],
    u: &[f64],
    t_left: Point2,
    t_right: Point2,
) -> CubicBezier {
    let p0 = pts[0];
    let p3 = pts[pts.len() - 1];
    let chord = p0.distance(p3);
    if pts.len() <= 2 || chord <= 1e-10 {
        return CubicBezier::from_line(p0, p3);
    }

    let mut c00 = 0.0;
    let mut c01 = 0.0;
    let mut c11 = 0.0;
    let mut x0 = 0.0;
    let mut x1 = 0.0;

    for (k, &pt) in pts.iter().enumerate() {
        let t = u[k];
        let mt = 1.0 - t;
        let b0 = mt * mt * mt;
        let b1 = 3.0 * mt * mt * t;
        let b2 = 3.0 * mt * t * t;
        let b3 = t * t * t;

        let a1 = t_left * b1;
        let a2 = t_right * b2;

        c00 += a1.dot(a1);
        c01 += a1.dot(a2);
        c11 += a2.dot(a2);

        let base = p0 * (b0 + b1) + p3 * (b2 + b3);
        let rhs = pt - base;
        x0 += a1.dot(rhs);
        x1 += a2.dot(rhs);
    }

    let det = c00 * c11 - c01 * c01;
    let fallback = chord / 3.0;

    let (alpha_l, alpha_r) = if det.abs() > 1e-12 {
        let a_l = (c11 * x0 - c01 * x1) / det;
        let a_r = (c00 * x1 - c01 * x0) / det;
        let min_a = 1e-5 * chord;
        let max_a = 2.0 * chord;
        if a_l.is_finite()
            && a_r.is_finite()
            && a_l >= min_a
            && a_r >= min_a
            && a_l <= max_a
            && a_r <= max_a
        {
            (a_l, a_r)
        } else {
            (fallback, fallback)
        }
    } else {
        (fallback, fallback)
    };

    CubicBezier::new(p0, p0 + t_left * alpha_l, p3 + t_right * alpha_r, p3)
}

/// Recursively fit error-bounded smooth cubic Beziers to an open polyline slice `pts`.
fn fit_cubic_chain_rec(
    pts: &[Point2],
    t_left: Point2,
    t_right: Point2,
    tol_sq: f64,
    depth: usize,
    out: &mut Vec<CubicBezier>,
) {
    let m = pts.len();
    if m < 2 {
        return;
    }
    if m == 2 {
        out.push(CubicBezier::from_line(pts[0], pts[1]));
        return;
    }

    let u = chord_length_params(pts);
    let cand = fit_single_cubic_with_tangents(pts, &u, t_left, t_right);

    let mut max_err_sq = 0.0_f64;
    let mut split_idx = m / 2;
    for k in 1..(m - 1) {
        let d2 = cand.eval(u[k]).distance_sq(pts[k]);
        if d2 > max_err_sq {
            max_err_sq = d2;
            split_idx = k;
        }
    }

    if max_err_sq <= tol_sq || depth >= 10 || m <= 4 {
        out.push(cand);
        return;
    }

    // Center tangent at split point.
    let split_idx = split_idx.clamp(1, m - 2);
    let v1 = pts[split_idx] - pts[split_idx - 1];
    let v2 = pts[split_idx + 1] - pts[split_idx];
    let t_mid = (v1 + v2)
        .normalize()
        .or_else(|| v2.normalize())
        .or_else(|| v1.normalize())
        .unwrap_or(t_left);

    fit_cubic_chain_rec(&pts[..=split_idx], t_left, -t_mid, tol_sq, depth + 1, out);
    fit_cubic_chain_rec(&pts[split_idx..], t_mid, t_right, tol_sq, depth + 1, out);
}

/// Fit an error-bounded sequence of smooth cubic Bezier curves to an open or closed outline
/// polyline while preserving crisp corners (`angle > 30°`).
pub fn fit_smooth_outline_beziers(
    points: &[Point2],
    closed: bool,
    tolerance: f64,
) -> Vec<CubicBezier> {
    let clean = dedup_polyline(points, 1e-7);
    let n = clean.len();
    if n < 2 {
        return Vec::new();
    }

    let tol = sanitize_tol(tolerance);
    let tol_sq = tol * tol;
    // Detect corners sharper than ~30 degrees (`cos(30°) ≈ 0.866`).
    let corners = detect_polyline_corners(&clean, closed, 0.866);

    let mut out = Vec::new();

    if !closed {
        let mut breaks = vec![0usize];
        breaks.extend(corners);
        breaks.push(n - 1);
        breaks.sort_unstable();
        breaks.dedup();

        for win in breaks.windows(2) {
            let slice = &clean[win[0]..=win[1]];
            if slice.len() == 2 {
                out.push(CubicBezier::from_line(slice[0], slice[1]));
            } else if slice.len() > 2 {
                let tl = (slice[1] - slice[0])
                    .normalize()
                    .unwrap_or(Point2::new(1.0, 0.0));
                let tr = (slice[slice.len() - 2] - slice[slice.len() - 1])
                    .normalize()
                    .unwrap_or(-tl);
                fit_cubic_chain_rec(slice, tl, tr, tol_sq, 0, &mut out);
            }
        }
        return out;
    }

    // Closed contour: rotate to start at the first detected corner (or index 0 if completely smooth).
    if corners.is_empty() {
        let mut ring = clean.clone();
        ring.push(clean[0]);
        let m = ring.len();
        let tl = (ring[1] - ring[m - 2])
            .normalize()
            .or_else(|| (ring[1] - ring[0]).normalize())
            .unwrap_or(Point2::new(1.0, 0.0));
        // Split smooth closed contour in half so both halves fit cleanly with C1 seam.
        let mid = m / 2;
        let tm = (ring[mid + 1] - ring[mid - 1]).normalize().unwrap_or(-tl);
        fit_cubic_chain_rec(&ring[..=mid], tl, -tm, tol_sq, 0, &mut out);
        fit_cubic_chain_rec(&ring[mid..], tm, -tl, tol_sq, 0, &mut out);
    } else {
        let k = corners.len();
        for ci in 0..k {
            let start = corners[ci];
            let end = corners[(ci + 1) % k];
            let mut seg_pts = Vec::new();
            let mut idx = start;
            loop {
                seg_pts.push(clean[idx]);
                if idx == end && seg_pts.len() > 1 {
                    break;
                }
                idx = (idx + 1) % n;
                if seg_pts.len() > n + 1 {
                    break;
                }
            }
            if seg_pts.len() == 2 {
                out.push(CubicBezier::from_line(seg_pts[0], seg_pts[1]));
            } else if seg_pts.len() > 2 {
                let tl = (seg_pts[1] - seg_pts[0])
                    .normalize()
                    .unwrap_or(Point2::new(1.0, 0.0));
                let tr = (seg_pts[seg_pts.len() - 2] - seg_pts[seg_pts.len() - 1])
                    .normalize()
                    .unwrap_or(-tl);
                fit_cubic_chain_rec(&seg_pts, tl, tr, tol_sq, 0, &mut out);
            }
        }
    }

    out
}

/// Append a closed ring as smooth fitted cubic Beziers (or straight lines when flat) to `path`.
fn append_ring_to_path_smooth(
    ring: &Ring2D,
    fit_beziers: bool,
    tolerance: f64,
    path: &mut VectorPath,
) -> usize {
    if ring.vertices.len() < 3 {
        return 0;
    }
    if !fit_beziers {
        ring.append_to_vector_path(path);
        return 0;
    }
    let cubics = fit_smooth_outline_beziers(&ring.vertices, true, tolerance);
    if cubics.is_empty() {
        ring.append_to_vector_path(path);
        return 0;
    }
    let first = cubics[0].p0;
    path.move_to(first.x, first.y);
    let mut cubic_count = 0usize;
    for c in &cubics {
        // Emit LineTo when cubic is straight to keep output lean.
        let chord = c.p3 - c.p0;
        let clen = chord.length();
        let is_line = if clen <= 1e-10 {
            true
        } else {
            let d1 = (c.p1 - c.p0).cross(chord).abs() / clen;
            let d2 = (c.p2 - c.p0).cross(chord).abs() / clen;
            d1.max(d2) <= tolerance * 0.05
        };
        if is_line {
            path.line_to(c.p3.x, c.p3.y);
        } else {
            path.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
            cubic_count += 1;
        }
    }
    path.close();
    cubic_count
}

// ============================================================================
// Part 5: Ring Assembly & Public Stroke Entrypoints
// ============================================================================

/// Bundled start/end width and optional calligraphic nib metadata for cap synthesis.
#[derive(Debug, Clone, Copy)]
struct CapEndpoints<'a> {
    start_widths: (f64, f64),
    end_widths: (f64, f64),
    nib_caps: Option<(&'a CalligraphicNib, f64, f64)>,
}

/// Assemble one or two closed [`Ring2D`] contours from left & right envelopes of a subpath.
fn assemble_envelope_rings(
    subpath: &PathSubpath,
    left: &[Point2],
    right: &[Point2],
    samples: &[SpineSample],
    caps: CapEndpoints<'_>,
    config: &CalligraphicBrushConfig,
) -> Vec<Ring2D> {
    if left.len() < 2 || right.len() < 2 || samples.len() < 2 {
        return Vec::new();
    }
    let tol = sanitize_tol(config.tolerance);

    if subpath.closed {
        // Closed spine produces an outer boundary ring and an inner hole ring.
        let mut r_left = Ring2D::from_points(left.to_vec());
        let mut r_right = Ring2D::from_points(right.iter().rev().copied().collect());
        r_left.clean(1e-7);
        r_right.clean(1e-7);
        let mut rings = Vec::with_capacity(2);
        if r_left.len() >= 3 && r_left.area() > 1e-9 {
            rings.push(r_left);
        }
        if r_right.len() >= 3 && r_right.area() > 1e-9 {
            rings.push(r_right);
        }
        return rings;
    }

    // Open spine: trace left forward -> end cap -> right backward -> start cap -> close!
    let mut contour = Vec::with_capacity(left.len() + right.len() + 32);
    contour.extend_from_slice(left);

    let last_sp = samples[samples.len() - 1];
    append_taper_cap(
        CapSpec {
            center: last_sp.pos,
            tangent: last_sp.tangent,
            left_w: caps.end_widths.0,
            right_w: caps.end_widths.1,
            is_end: true,
            style: config.end_cap,
            nib: caps.nib_caps.map(|(n, _, es)| (n, es)),
            tol,
        },
        &mut contour,
    );

    contour.extend(right.iter().rev().copied());

    let first_sp = samples[0];
    append_taper_cap(
        CapSpec {
            center: first_sp.pos,
            tangent: first_sp.tangent,
            left_w: caps.start_widths.0,
            right_w: caps.start_widths.1,
            is_end: false,
            style: config.start_cap,
            nib: caps.nib_caps.map(|(n, ss, _)| (n, ss)),
            tol,
        },
        &mut contour,
    );

    let mut ring = Ring2D::from_points(contour);
    ring.clean(1e-7);
    if ring.len() >= 3 && ring.area() > 1e-9 {
        vec![ring]
    } else {
        Vec::new()
    }
}

/// Finalize raw outline rings into a clean [`CalligraphicOutlineResult`] (with optional sweepline
/// self-intersection union and smooth Bezier fitting).
fn finalize_outline_rings(
    raw_rings: Vec<Ring2D>,
    left_boundary: Vec<Point2>,
    right_boundary: Vec<Point2>,
    sample_count: usize,
    config: &CalligraphicBrushConfig,
) -> CalligraphicOutlineResult {
    if raw_rings.is_empty() {
        return CalligraphicOutlineResult {
            left_boundary,
            right_boundary,
            sample_count,
            ..CalligraphicOutlineResult::default()
        };
    }

    let contours = if config.clean_self_intersections {
        let opts = SweepBooleanOptions {
            fill_rule: BoolFillRule::NonZero,
            snap_eps: 1e-8,
            area_eps: 1e-9,
            clean_collinear: true,
        };
        boolean_rings_sweepline(&raw_rings, &[], BooleanOp::Union, opts)
    } else if raw_rings.len() == 1 {
        let mut r = raw_rings[0].clone();
        r.ensure_winding(crate::renderer::vector_engine::boolean_pro::Winding::Ccw);
        MultiPolygon2D::from_poly(Poly2D::from_outer(r))
    } else {
        MultiPolygon2D::from_rings(raw_rings, false)
    };

    let mut outline = VectorPath::new();
    let mut bezier_segments = 0usize;
    let tol = sanitize_tol(config.tolerance);

    for poly in &contours.polygons {
        bezier_segments +=
            append_ring_to_path_smooth(&poly.outer, config.fit_beziers, tol, &mut outline);
        for hole in &poly.holes {
            bezier_segments +=
                append_ring_to_path_smooth(hole, config.fit_beziers, tol, &mut outline);
        }
    }

    CalligraphicOutlineResult {
        outline,
        left_boundary,
        right_boundary,
        contours,
        sample_count,
        bezier_segments,
    }
}

/// Generate a closed variable-width outline path for `path` using an arbitrary asymmetric
/// `(t, left_width, right_width)` [`WidthProfile`].
pub fn stroke_variable_width_path(
    path: &VectorPath,
    profile: &WidthProfile,
    config: &CalligraphicBrushConfig,
) -> CalligraphicOutlineResult {
    let subpaths = extract_subpaths(path);
    let mut all_rings = Vec::new();
    let mut last_left = Vec::new();
    let mut last_right = Vec::new();
    let mut total_samples = 0usize;

    let start_w = profile.eval(0.0);
    let end_w = profile.eval(1.0);

    for sp in &subpaths {
        let (left, right, samples) = build_variable_width_envelopes(sp, profile, config);
        total_samples += samples.len();
        let rings = assemble_envelope_rings(
            sp,
            &left,
            &right,
            &samples,
            CapEndpoints {
                start_widths: start_w,
                end_widths: end_w,
                nib_caps: None,
            },
            config,
        );
        all_rings.extend(rings);
        last_left = left;
        last_right = right;
    }

    finalize_outline_rings(all_rings, last_left, last_right, total_samples, config)
}

/// Generate a closed calligraphic outline path for `path` swept by a tilted elliptical, chisel,
/// or diamond [`CalligraphicNib`].
pub fn stroke_calligraphic_path(
    path: &VectorPath,
    nib: &CalligraphicNib,
    config: &CalligraphicBrushConfig,
) -> CalligraphicOutlineResult {
    let subpaths = extract_subpaths(path);
    let mut all_rings = Vec::new();
    let mut last_left = Vec::new();
    let mut last_right = Vec::new();
    let mut total_samples = 0usize;

    let s_scale = nib_taper_scale(nib, 0.0);
    let e_scale = nib_taper_scale(nib, 1.0);

    for sp in &subpaths {
        let (left, right, samples) = build_calligraphic_envelopes(sp, nib, None, config);
        total_samples += samples.len();
        if samples.len() < 2 {
            continue;
        }
        let sw = 0.5 * evaluate_nib_envelope_width(nib, samples[0].tangent) * s_scale;
        let ew =
            0.5 * evaluate_nib_envelope_width(nib, samples[samples.len() - 1].tangent) * e_scale;
        let rings = assemble_envelope_rings(
            sp,
            &left,
            &right,
            &samples,
            CapEndpoints {
                start_widths: (sw, sw),
                end_widths: (ew, ew),
                nib_caps: Some((nib, s_scale, e_scale)),
            },
            config,
        );
        all_rings.extend(rings);
        last_left = left;
        last_right = right;
    }

    finalize_outline_rings(all_rings, last_left, last_right, total_samples, config)
}

/// Generate a closed calligraphic outline combining a tilted [`CalligraphicNib`] with a dynamic
/// stylus pressure [`WidthProfile`] (scaling nib width smoothly along arc length).
pub fn stroke_calligraphic_with_pressure_path(
    path: &VectorPath,
    nib: &CalligraphicNib,
    profile: &WidthProfile,
    config: &CalligraphicBrushConfig,
) -> CalligraphicOutlineResult {
    let subpaths = extract_subpaths(path);
    let mut all_rings = Vec::new();
    let mut last_left = Vec::new();
    let mut last_right = Vec::new();
    let mut total_samples = 0usize;

    let s_scale = nib_taper_scale(nib, 0.0) * profile.eval_pressure_scale(0.0);
    let e_scale = nib_taper_scale(nib, 1.0) * profile.eval_pressure_scale(1.0);

    for sp in &subpaths {
        let (left, right, samples) = build_calligraphic_envelopes(sp, nib, Some(profile), config);
        total_samples += samples.len();
        if samples.len() < 2 {
            continue;
        }
        let sw = 0.5 * evaluate_nib_envelope_width(nib, samples[0].tangent) * s_scale;
        let ew =
            0.5 * evaluate_nib_envelope_width(nib, samples[samples.len() - 1].tangent) * e_scale;
        let rings = assemble_envelope_rings(
            sp,
            &left,
            &right,
            &samples,
            CapEndpoints {
                start_widths: (sw, sw),
                end_widths: (ew, ew),
                nib_caps: Some((nib, s_scale, e_scale)),
            },
            config,
        );
        all_rings.extend(rings);
        last_left = left;
        last_right = right;
    }

    finalize_outline_rings(all_rings, last_left, last_right, total_samples, config)
}

/// Build an exact analytical closed ellipse outline for a single-dot calligraphic nib stamp
/// centered at `center` (useful for zero-length tap dots in tablet ink strokes).
pub fn build_nib_dot_stamp(center: Point2, nib: &CalligraphicNib, scale: f64) -> VectorPath {
    let a = 0.5 * nib.width.max(0.0) * scale.max(0.0);
    let b = a * nib.roundness.clamp(0.01, 1.0);
    let mut path = VectorPath::new();
    if a <= 1e-9 {
        return path;
    }

    let (sin_a, cos_a) = nib.angle_rad.sin_cos();
    let u = Point2::new(cos_a, sin_a);
    let v = Point2::new(-sin_a, cos_a);

    match nib.shape {
        NibShape::Elliptical => {
            // Map unit-circle quarter cubics through `(u * a, v * b)`.
            let unit_cubics = circular_arc_cubics(Point2::ZERO, 1.0, 0.0, TAU);
            let map_pt = |p: Point2| center + u * (p.x * a) + v * (p.y * b);
            if let Some(first) = unit_cubics.first() {
                let s = map_pt(first.p0);
                path.move_to(s.x, s.y);
                for c in &unit_cubics {
                    let q1 = map_pt(c.p1);
                    let q2 = map_pt(c.p2);
                    let q3 = map_pt(c.p3);
                    path.cubic_to(q1.x, q1.y, q2.x, q2.y, q3.x, q3.y);
                }
                path.close();
            }
        }
        NibShape::Chisel => {
            let c0 = center + u * a + v * b;
            let c1 = center - u * a + v * b;
            let c2 = center - u * a - v * b;
            let c3 = center + u * a - v * b;
            path.move_to(c0.x, c0.y)
                .line_to(c1.x, c1.y)
                .line_to(c2.x, c2.y)
                .line_to(c3.x, c3.y)
                .close();
        }
        NibShape::Diamond => {
            let c0 = center + u * a;
            let c1 = center + v * b;
            let c2 = center - u * a;
            let c3 = center - v * b;
            path.move_to(c0.x, c0.y)
                .line_to(c1.x, c1.y)
                .line_to(c2.x, c2.y)
                .line_to(c3.x, c3.y)
                .close();
        }
    }
    path
}

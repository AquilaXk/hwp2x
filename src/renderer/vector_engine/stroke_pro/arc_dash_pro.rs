//! Exact Arc-Length Phase-Continuous Path Dasher & Pattern-Along-Path Engine.
//!
//! Provides:
//! - **16-point Adaptive Gauss-Legendre Arc-Length Parameterization** (`gl16_cubic_arc_length`,
//!   `gl16_quad_arc_length`, [`MultiSegmentArcParam`]) with hybrid Newton-Raphson + bisection
//!   inverse `t(s)` lookup and exact analytical sub-segment extraction (`Line`/`Quad`/`Cubic`)
//! - **Phase-Continuous Multi-Segment Dashing** (`dash_path_pro`) supporting arbitrary
//!   `dash_array`, signed `dash_offset`, closed-seam dash merging, and multi-subpath phase
//!   continuity
//! - **Adaptive Corner-Symmetric Dashing** (`DashMode::CornerSymmetric`, Hancom/Illustrator
//!   style): detects sharp corners, adjusts dash period slightly per corner-delimited span so
//!   every edge begins and ends squarely on a symmetric dash, and optionally merges meeting
//!   corner dash arms into crisp continuous L-shaped corner subpaths
//! - **Pattern-Along-Path Vector Stamp Engine** (`generate_pattern_along_path`) with built-in
//!   `Wave`, `DoubleWave`, `ZigZag`, `Scallop`, `Stitch`, `Beads`, `DiamondChain`, and arbitrary
//!   `CustomStamp` patterns in both `Rigid` and `DeformAlongCurve` Frenet-frame modes.

use std::f64::consts::PI;

use crate::paint::{PathVerb, VectorPath};
use crate::renderer::vector_engine::curves::{CubicBezier, KAPPA_90, Point2, QuadBezier};

use super::{PathSegment, PathSubpath, extract_subpaths, sanitize_tol, subpaths_to_vector_path};

/// Positive half of 16-point Gauss-Legendre quadrature nodes and weights on `[-1, 1]`.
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

/// Maximum adaptive recursion depth for Gauss-Legendre integration.
const MAX_GL_DEPTH: usize = 10;

/// Number of lookup table entries per curved segment in [`MultiSegmentArcParam`].
const ARC_LUT_STEPS: usize = 32;

// ============================================================================
// Part 1: Exact Adaptive 16-Point Gauss-Legendre Quadrature & Inversion
// ============================================================================

/// Evaluate 16-point Gauss-Legendre integral of `f` on `[a, b]`.
#[inline]
fn gl16_eval<F: Fn(f64) -> f64>(f: &F, a: f64, b: f64) -> f64 {
    let half = 0.5 * (b - a);
    let mid = 0.5 * (a + b);
    let mut sum = 0.0;
    for &(x, w) in &GL16_HALF {
        let dx = half * x;
        sum += w * (f(mid - dx) + f(mid + dx));
    }
    half * sum
}

/// Adaptive 16-point Gauss-Legendre quadrature on `[a, b]` to absolute tolerance `tol`.
fn gl16_adaptive<F: Fn(f64) -> f64>(f: &F, a: f64, b: f64, tol: f64, depth: usize) -> f64 {
    if (b - a).abs() <= 1e-15 {
        return 0.0;
    }
    let whole = gl16_eval(f, a, b);
    if depth >= MAX_GL_DEPTH {
        return whole;
    }
    let mid = 0.5 * (a + b);
    let left = gl16_eval(f, a, mid);
    let right = gl16_eval(f, mid, b);
    let refined = left + right;
    if (refined - whole).abs() <= tol.max(1e-13) {
        refined
    } else {
        gl16_adaptive(f, a, mid, tol * 0.5, depth + 1)
            + gl16_adaptive(f, mid, b, tol * 0.5, depth + 1)
    }
}

/// Exact arc length of a [`CubicBezier`] over parameter interval `[t0, t1]` via adaptive
/// 16-point Gauss-Legendre quadrature.
pub fn gl16_cubic_arc_length(cubic: &CubicBezier, t0: f64, t1: f64) -> f64 {
    let a = t0.clamp(0.0, 1.0);
    let b = t1.clamp(0.0, 1.0);
    if b <= a {
        return 0.0;
    }
    gl16_adaptive(&|t| cubic.derivative(t).length(), a, b, 1e-11, 0)
}

/// Exact arc length of a [`QuadBezier`] over parameter interval `[t0, t1]` via adaptive
/// 16-point Gauss-Legendre quadrature.
pub fn gl16_quad_arc_length(quad: &QuadBezier, t0: f64, t1: f64) -> f64 {
    let a = t0.clamp(0.0, 1.0);
    let b = t1.clamp(0.0, 1.0);
    if b <= a {
        return 0.0;
    }
    gl16_adaptive(&|t| quad.derivative(t).length(), a, b, 1e-11, 0)
}

/// Exact arc length of a [`PathSegment`] over `[t0, t1]`.
#[inline]
fn segment_arc_length_interval(seg: PathSegment, t0: f64, t1: f64) -> f64 {
    let a = t0.clamp(0.0, 1.0);
    let b = t1.clamp(0.0, 1.0);
    if b <= a {
        return 0.0;
    }
    match seg {
        PathSegment::Line(p0, p1) => p0.distance(p1) * (b - a),
        PathSegment::Quad(q) => gl16_quad_arc_length(&q, a, b),
        PathSegment::Cubic(c) => gl16_cubic_arc_length(&c, a, b),
    }
}

/// Speed `|B'(t)|` of a [`PathSegment`] at `t`.
#[inline]
fn segment_speed(seg: PathSegment, t: f64) -> f64 {
    match seg {
        PathSegment::Line(p0, p1) => p0.distance(p1),
        PathSegment::Quad(q) => q.derivative(t).length(),
        PathSegment::Cubic(c) => c.derivative(t).length(),
    }
}

/// Signed curvature `κ(t)` of a [`PathSegment`] at `t`.
#[inline]
fn segment_curvature(seg: PathSegment, t: f64) -> f64 {
    match seg {
        PathSegment::Line(_, _) => 0.0,
        PathSegment::Quad(q) => q.curvature(t),
        PathSegment::Cubic(c) => c.curvature(t),
    }
}

// ============================================================================
// Part 2: Multi-Segment Exact Arc-Length Parameterizer
// ============================================================================

/// Exact Frenet-frame sample at arc-length distance `s` along a multi-segment path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArcSample {
    /// Cumulative arc-length distance `s` from subpath start.
    pub s: f64,
    /// Point position `P(s)`.
    pub point: Point2,
    /// Unit tangent `T(s)`.
    pub tangent: Point2,
    /// Left-hand unit normal `N(s) = (-T.y, T.x)`.
    pub normal: Point2,
    /// Signed curvature `κ(s)`.
    pub curvature: f64,
    /// Segment index within the subpath.
    pub segment_index: usize,
    /// Local curve parameter `t in [0, 1]` within that segment.
    pub local_t: f64,
}

/// Precomputed per-segment arc-length lookup table.
#[derive(Debug, Clone)]
struct SegmentArcEntry {
    segment: PathSegment,
    /// Cumulative arc length at start of this segment.
    s_start: f64,
    /// Exact Gauss-Legendre arc length of this segment.
    length: f64,
    /// For curved segments, cumulative local lengths at `u_k = k / ARC_LUT_STEPS`.
    lut: Vec<f64>,
}

impl SegmentArcEntry {
    fn new(segment: PathSegment, s_start: f64) -> Self {
        match segment {
            PathSegment::Line(a, b) => Self {
                segment,
                s_start,
                length: a.distance(b),
                lut: Vec::new(),
            },
            PathSegment::Quad(_) | PathSegment::Cubic(_) => {
                let mut lut = Vec::with_capacity(ARC_LUT_STEPS + 1);
                lut.push(0.0);
                let mut acc = 0.0;
                for k in 0..ARC_LUT_STEPS {
                    let t0 = (k as f64) / (ARC_LUT_STEPS as f64);
                    let t1 = ((k + 1) as f64) / (ARC_LUT_STEPS as f64);
                    acc += segment_arc_length_interval(segment, t0, t1);
                    lut.push(acc);
                }
                Self {
                    segment,
                    s_start,
                    length: acc,
                    lut,
                }
            }
        }
    }

    /// Invert local arc length `local_s in [0, self.length]` to exact parameter `t in [0, 1]`
    /// using LUT bracketing + hybrid safeguarded Newton-Raphson / bisection.
    fn t_at_local_s(&self, local_s: f64, tol: f64) -> f64 {
        if self.length <= 1e-13 || local_s <= 0.0 {
            return 0.0;
        }
        if local_s >= self.length {
            return 1.0;
        }
        if matches!(self.segment, PathSegment::Line(_, _)) {
            return (local_s / self.length).clamp(0.0, 1.0);
        }

        // Binary search LUT bracket `[lo_idx, lo_idx + 1]`.
        let n = ARC_LUT_STEPS;
        let idx = match self.lut.binary_search_by(|v| v.total_cmp(&local_s)) {
            Ok(i) => return ((i as f64) / (n as f64)).clamp(0.0, 1.0),
            Err(i) => i.saturating_sub(1).min(n - 1),
        };

        let mut lo_t = (idx as f64) / (n as f64);
        let mut hi_t = ((idx + 1) as f64) / (n as f64);
        let lo_s = self.lut[idx];
        let hi_s = self.lut[idx + 1];

        let frac = if (hi_s - lo_s) > 1e-14 {
            ((local_s - lo_s) / (hi_s - lo_s)).clamp(0.0, 1.0)
        } else {
            0.5
        };
        let mut t = lo_t + (hi_t - lo_t) * frac;
        let target_tol = tol.clamp(1e-11, 1e-5);

        // Safeguarded Newton-Raphson with Gauss-Legendre residual from bracket base `lo_t`.
        let base_t = lo_t;
        let base_s = lo_s;
        for _ in 0..24 {
            let s_cur = base_s + segment_arc_length_interval(self.segment, base_t, t);
            let err = s_cur - local_s;
            if err.abs() <= target_tol || (hi_t - lo_t) <= 1e-12 {
                return t.clamp(0.0, 1.0);
            }
            if err < 0.0 {
                lo_t = t;
            } else {
                hi_t = t;
            }
            let speed = segment_speed(self.segment, t);
            let next_t = if speed > 1e-10 {
                let cand = t - err / speed;
                if cand > lo_t && cand < hi_t {
                    cand
                } else {
                    0.5 * (lo_t + hi_t)
                }
            } else {
                0.5 * (lo_t + hi_t)
            };
            t = next_t;
        }

        t.clamp(0.0, 1.0)
    }
}

/// High-precision arc-length parameterizer over an arbitrary multi-segment [`PathSubpath`].
#[derive(Debug, Clone)]
pub struct MultiSegmentArcParam {
    entries: Vec<SegmentArcEntry>,
    total_length: f64,
    closed: bool,
    arc_tol: f64,
}

impl MultiSegmentArcParam {
    /// Build an arc-length parameterizer for a [`PathSubpath`].
    pub fn from_subpath(subpath: &PathSubpath, arc_tol: f64) -> Self {
        let mut entries = Vec::with_capacity(subpath.segments.len());
        let mut acc = 0.0;
        for &seg in &subpath.segments {
            let entry = SegmentArcEntry::new(seg, acc);
            if entry.length > 1e-12 {
                acc += entry.length;
                entries.push(entry);
            }
        }
        Self {
            entries,
            total_length: acc,
            closed: subpath.closed,
            arc_tol: arc_tol.clamp(1e-10, 1e-3),
        }
    }

    /// Total Gauss-Legendre arc length of this subpath.
    #[inline]
    pub fn total_length(&self) -> f64 {
        self.total_length
    }

    /// Whether the underlying subpath is closed.
    #[inline]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Number of non-degenerate segments.
    #[inline]
    pub fn segment_count(&self) -> usize {
        self.entries.len()
    }

    /// Locate the segment index and local arc length for global distance `s`.
    fn locate(&self, s: f64) -> Option<(usize, f64)> {
        if self.entries.is_empty() || self.total_length <= 1e-12 {
            return None;
        }
        let s_eff = if self.closed {
            let m = s.rem_euclid(self.total_length);
            if m >= self.total_length { 0.0 } else { m }
        } else {
            s.clamp(0.0, self.total_length)
        };

        let idx = match self
            .entries
            .binary_search_by(|e| e.s_start.total_cmp(&s_eff))
        {
            Ok(i) => i.min(self.entries.len() - 1),
            Err(i) => i.saturating_sub(1).min(self.entries.len() - 1),
        };
        let local_s = (s_eff - self.entries[idx].s_start).clamp(0.0, self.entries[idx].length);
        Some((idx, local_s))
    }

    /// Sample exact position, tangent, normal, and curvature at arc-length distance `s`.
    pub fn sample_at(&self, s: f64) -> Option<ArcSample> {
        let (idx, local_s) = self.locate(s)?;
        let entry = &self.entries[idx];
        let t = entry.t_at_local_s(local_s, self.arc_tol);
        let point = entry.segment.eval(t);
        let tangent = entry
            .segment
            .tangent_at(t)
            .or_else(|| entry.segment.start_tangent())
            .unwrap_or(Point2::new(1.0, 0.0));
        let normal = tangent.perp();
        let curvature = segment_curvature(entry.segment, t);
        Some(ArcSample {
            s: s.clamp(0.0, self.total_length),
            point,
            tangent,
            normal,
            curvature,
            segment_index: idx,
            local_t: t,
        })
    }

    /// Extract exact analytical [`PathSegment`]s covering arc-length interval `[s0, s1]`
    /// (preserving exact `Line`, `Quad`, and `Cubic` Beziers across segment boundaries!).
    pub fn extract_interval(&self, s0: f64, s1: f64) -> Vec<PathSegment> {
        let a = s0.clamp(0.0, self.total_length);
        let b = s1.clamp(0.0, self.total_length);
        if b - a <= 1e-10 || self.entries.is_empty() {
            return Vec::new();
        }

        let mut out = Vec::new();
        for entry in &self.entries {
            let e_start = entry.s_start;
            let e_end = entry.s_start + entry.length;
            if e_end <= a + 1e-11 {
                continue;
            }
            if e_start >= b - 1e-11 {
                break;
            }
            let loc0 = (a - e_start).clamp(0.0, entry.length);
            let loc1 = (b - e_start).clamp(0.0, entry.length);
            if loc1 - loc0 <= 1e-11 {
                continue;
            }
            let t0 = entry.t_at_local_s(loc0, self.arc_tol);
            let t1 = entry.t_at_local_s(loc1, self.arc_tol);
            if t1 - t0 <= 1e-11 {
                continue;
            }
            let sub = entry.segment.subsegment(t0, t1);
            if !sub.is_degenerate() {
                out.push(sub);
            }
        }
        out
    }
}

// ============================================================================
// Part 3: Phase-Continuous & Adaptive Corner-Symmetric Dashing
// ============================================================================

/// Dashing mode controlling how dash lengths align to corners and path endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DashMode {
    /// Standard SVG/PDF/PostScript exact arc-length phase-continuous dashing.
    #[default]
    Standard,
    /// Hancom / Illustrator adaptive corner-symmetric dashing: splits paths at sharp corners
    /// and scales dash lengths slightly so every edge begins and ends squarely on a symmetric dash.
    CornerSymmetric,
    /// Adjust dash cycle length uniformly over the entire subpath so an exact integer number of
    /// `[dash, gap]` cycles fit cleanly on closed curves (circles, ellipses, rounded rects).
    StretchToFit,
}

/// Strategy used by [`DashMode::CornerSymmetric`] and [`DashMode::StretchToFit`] to match span length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DashFitStrategy {
    /// Scale both dashes and gaps uniformly by the computed fit factor.
    #[default]
    ScaleUniform,
    /// Keep dash lengths fixed and adjust only gap lengths to absorb length discrepancy.
    ScaleGapsOnly,
}

/// Configuration for [`dash_path_pro`].
#[derive(Debug, Clone, PartialEq)]
pub struct ArcDashConfig {
    /// Alternating `[dash, gap, ...]` lengths in user-space pixels (odd-length arrays are
    /// doubled per SVG/PDF specification).
    pub dash_array: Vec<f64>,
    /// Starting phase offset into the dash pattern (supports negative and large offsets).
    pub dash_offset: f64,
    /// Standard, corner-symmetric, or stretch-to-fit dashing mode.
    pub mode: DashMode,
    /// Uniform vs gap-only period adjustment strategy for adaptive modes.
    pub fit_strategy: DashFitStrategy,
    /// Turn-angle threshold in degrees above which a vertex is treated as a sharp corner
    /// (default `15.0°`).
    pub corner_angle_deg: f64,
    /// Merge wrap-around dash crossing the `s = 0` seam on closed smooth subpaths.
    pub merge_closed_seam: bool,
    /// In `CornerSymmetric` mode, join trailing and leading corner dashes of adjacent spans
    /// into a single continuous L-shaped 2-segment subpath for crisp corner miter/bevel joins.
    pub merge_corner_joins: bool,
    /// Maintain dash phase across separate subpaths in `Standard` mode.
    pub phase_continuous_across_subpaths: bool,
    /// Arc-length inversion accuracy tolerance.
    pub arc_tolerance: f64,
}

impl Default for ArcDashConfig {
    fn default() -> Self {
        Self {
            dash_array: Vec::new(),
            dash_offset: 0.0,
            mode: DashMode::Standard,
            fit_strategy: DashFitStrategy::ScaleUniform,
            corner_angle_deg: 15.0,
            merge_closed_seam: true,
            merge_corner_joins: true,
            phase_continuous_across_subpaths: false,
            arc_tolerance: 1e-6,
        }
    }
}

impl ArcDashConfig {
    /// Create a standard phase-continuous dash configuration.
    pub fn standard(dash_array: Vec<f64>, dash_offset: f64) -> Self {
        Self {
            dash_array,
            dash_offset,
            mode: DashMode::Standard,
            ..Self::default()
        }
    }

    /// Create an adaptive corner-symmetric dash configuration (Hancom / Illustrator border style).
    pub fn corner_symmetric(dash_array: Vec<f64>) -> Self {
        Self {
            dash_array,
            dash_offset: 0.0,
            mode: DashMode::CornerSymmetric,
            merge_corner_joins: true,
            ..Self::default()
        }
    }

    /// Create a stretch-to-fit closed-loop dash configuration.
    pub fn stretch_to_fit(dash_array: Vec<f64>) -> Self {
        Self {
            dash_array,
            dash_offset: 0.0,
            mode: DashMode::StretchToFit,
            ..Self::default()
        }
    }
}

/// Per-span diagnostics emitted by [`dash_path_pro`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DashSpanStats {
    /// Exact Gauss-Legendre arc length of this span.
    pub span_length: f64,
    /// Period scale factor applied (`1.0` in `Standard` mode).
    pub scale_applied: f64,
    /// Number of dash intervals emitted on this span.
    pub dashes_emitted: usize,
}

/// Output of [`dash_path_pro`].
#[derive(Debug, Clone, Default)]
pub struct DashResult {
    /// Dashed analytical path (exact `Line`/`Quad`/`Cubic` subpaths).
    pub path: VectorPath,
    /// Total number of emitted dash subpaths.
    pub dash_count: usize,
    /// Total Gauss-Legendre arc length of the input path.
    pub total_arc_length: f64,
    /// Per-span dashing diagnostics.
    pub span_stats: Vec<DashSpanStats>,
}

/// Normalize a user dash array to an even-length list of non-negative finite lengths with positive
/// cycle period, returning `(pattern, period)`.
fn normalize_dash_pattern(raw: &[f64]) -> Option<(Vec<f64>, f64)> {
    if raw.is_empty() {
        return None;
    }
    let mut vals: Vec<f64> = raw
        .iter()
        .map(|&v| if v.is_finite() && v >= 0.0 { v } else { 0.0 })
        .collect();
    // Odd-length dash arrays repeat twice per SVG/PDF specification.
    if (vals.len() & 1) == 1 {
        let clone = vals.clone();
        vals.extend(clone);
    }
    let period: f64 = vals.iter().sum();
    if period <= 1e-9 {
        return None;
    }
    Some((vals, period))
}

/// Advance `(index, remaining_in_entry)` forward through `pattern` by `delta >= 0`.
fn advance_dash_cursor(
    pattern: &[f64],
    mut idx: usize,
    mut rem: f64,
    mut delta: f64,
) -> (usize, f64) {
    let n = pattern.len();
    while delta > 1e-12 {
        if delta < rem - 1e-12 {
            rem -= delta;
            break;
        }
        delta -= rem;
        idx = (idx + 1) % n;
        rem = pattern[idx];
        // Guard against zero-length entries.
        let mut hops = 0usize;
        while rem <= 1e-12 && hops < n {
            idx = (idx + 1) % n;
            rem = pattern[idx];
            hops += 1;
        }
        if hops >= n {
            break;
        }
    }
    (idx, rem)
}

/// Split a [`PathSubpath`] into corner-delimited spans wherever turning angle between consecutive
/// segments exceeds `corner_angle_deg`. Returns `(spans, is_closed_ring_of_spans)`.
fn split_subpath_at_corners(
    subpath: &PathSubpath,
    corner_angle_deg: f64,
) -> (Vec<PathSubpath>, bool) {
    let segs = &subpath.segments;
    if segs.is_empty() {
        return (Vec::new(), false);
    }
    let cos_thresh = corner_angle_deg.clamp(1.0, 179.0).to_radians().cos();

    // Identify corner indices `k` where junction `(k-1 -> k)` is a sharp corner.
    let n = segs.len();
    let mut corner_indices = Vec::new();
    for k in 0..n {
        if k == 0 && !subpath.closed {
            continue;
        }
        let prev = segs[(k + n - 1) % n];
        let curr = segs[k];
        if let (Some(t_prev), Some(t_curr)) = (prev.end_tangent(), curr.start_tangent())
            && t_prev.dot(t_curr) < cos_thresh
        {
            corner_indices.push(k);
        }
    }

    if corner_indices.is_empty() {
        return (vec![subpath.clone()], false);
    }

    let mut spans = Vec::new();
    if subpath.closed {
        // Rotate closed subpath so each span runs from corner `c[i]` to corner `c[i+1]`.
        let k = corner_indices.len();
        for ci in 0..k {
            let start = corner_indices[ci];
            let end = corner_indices[(ci + 1) % k];
            let mut span_segs = Vec::new();
            let mut idx = start;
            loop {
                span_segs.push(segs[idx]);
                idx = (idx + 1) % n;
                if idx == end {
                    break;
                }
            }
            if let Some(&first) = span_segs.first() {
                spans.push(PathSubpath {
                    origin: first.start(),
                    segments: span_segs,
                    closed: false,
                });
            }
        }
        (spans, true)
    } else {
        let mut breaks = vec![0usize];
        breaks.extend(corner_indices);
        breaks.push(n);
        breaks.sort_unstable();
        breaks.dedup();
        for win in breaks.windows(2) {
            let slice = &segs[win[0]..win[1]];
            if let Some(first) = slice.first() {
                spans.push(PathSubpath {
                    origin: first.start(),
                    segments: slice.to_vec(),
                    closed: false,
                });
            }
        }
        (spans, false)
    }
}

/// Compute an adjusted dash array and uniform scale factor so that a span of length `span_len`
/// starts AND ends cleanly on a symmetric dash (`k` full cycles + leading dash `d0`).
///
/// For `ScaleUniform`: finds integer `k >= 0` minimizing `|span_len / (k * P + d0) - 1.0|` and
/// scales every entry by `scale = span_len / (k * P + d0)`.
/// For `ScaleGapsOnly`: keeps dash lengths constant and scales only gaps to fit `span_len`.
fn compute_symmetric_span_pattern(
    base_pattern: &[f64],
    base_period: f64,
    span_len: f64,
    strategy: DashFitStrategy,
) -> (Vec<f64>, f64) {
    let d0 = base_pattern[0].max(1e-6);
    if span_len <= d0 * 1.35 {
        // Very short span: emit a single crisp solid dash spanning the entire edge.
        return (vec![span_len, span_len], span_len / d0);
    }

    // Choose integer cycle count `k >= 1` closest to `(span_len - d0) / base_period`.
    let ideal_k = ((span_len - d0) / base_period).max(1.0);
    let k_lo = (ideal_k.floor() as usize).max(1);
    let k_hi = ideal_k.ceil() as usize;

    let len_lo = (k_lo as f64) * base_period + d0;
    let len_hi = (k_hi as f64) * base_period + d0;
    let err_lo = (span_len / len_lo - 1.0).abs();
    let err_hi = (span_len / len_hi - 1.0).abs();
    let k = if err_lo <= err_hi { k_lo } else { k_hi };
    let target_unscaled = (k as f64) * base_period + d0;

    match strategy {
        DashFitStrategy::ScaleUniform => {
            let scale = span_len / target_unscaled;
            let scaled = base_pattern.iter().map(|&v| v * scale).collect();
            (scaled, scale)
        }
        DashFitStrategy::ScaleGapsOnly => {
            let dash_sum: f64 = base_pattern.iter().step_by(2).sum();
            let gap_sum: f64 = base_pattern.iter().skip(1).step_by(2).sum();
            let total_dashes = (k as f64) * dash_sum + d0;
            let total_gaps_base = (k as f64) * gap_sum;
            let avail_for_gaps = span_len - total_dashes;
            if total_gaps_base > 1e-9 && avail_for_gaps > total_gaps_base * 0.2 {
                let gap_scale = avail_for_gaps / total_gaps_base;
                let adjusted = base_pattern
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| if (i & 1) == 1 { v * gap_scale } else { v })
                    .collect();
                (adjusted, gap_scale)
            } else {
                // Fall back to uniform scaling if gaps would collapse.
                let scale = span_len / target_unscaled;
                let scaled = base_pattern.iter().map(|&v| v * scale).collect();
                (scaled, scale)
            }
        }
    }
}

/// Dash a single [`PathSubpath`] using `pattern` and starting `(idx, rem)`, returning
/// `(emitted_dash_subpaths, next_idx, next_rem, total_arc_len)`.
fn dash_single_span(
    subpath: &PathSubpath,
    pattern: &[f64],
    start_idx: usize,
    start_rem: f64,
    merge_closed_seam: bool,
    arc_tol: f64,
) -> (Vec<PathSubpath>, usize, f64, f64) {
    let param = MultiSegmentArcParam::from_subpath(subpath, arc_tol);
    let total_len = param.total_length();
    if total_len <= 1e-10 {
        return (Vec::new(), start_idx, start_rem, 0.0);
    }

    let n_pat = pattern.len();
    let mut idx = start_idx % n_pat;
    let mut rem = start_rem;
    let mut cursor_s = 0.0_f64;

    let mut dashes: Vec<PathSubpath> = Vec::new();
    let mut started_with_dash = false;
    let mut ended_with_dash = false;

    while cursor_s < total_len - 1e-10 {
        let is_on = (idx & 1) == 0;
        let step = rem.min(total_len - cursor_s);
        let next_s = cursor_s + step;

        if is_on && step > 1e-9 {
            let segs = param.extract_interval(cursor_s, next_s);
            if let Some(&first) = segs.first() {
                if cursor_s <= 1e-9 {
                    started_with_dash = true;
                }
                if next_s >= total_len - 1e-9 {
                    ended_with_dash = true;
                }
                dashes.push(PathSubpath {
                    origin: first.start(),
                    segments: segs,
                    closed: false,
                });
            }
        }

        cursor_s = next_s;
        if step < rem - 1e-12 {
            rem -= step;
        } else {
            idx = (idx + 1) % n_pat;
            rem = pattern[idx];
            let mut hops = 0usize;
            while rem <= 1e-12 && hops < n_pat {
                idx = (idx + 1) % n_pat;
                rem = pattern[idx];
                hops += 1;
            }
        }
    }

    // Merge closed-seam wrap-around dash when both start and end are active dashes.
    if subpath.closed
        && merge_closed_seam
        && started_with_dash
        && ended_with_dash
        && dashes.len() >= 2
        && let Some(last_dash) = dashes.pop()
    {
        let mut merged_segs = last_dash.segments;
        merged_segs.extend(dashes[0].segments.iter().copied());
        dashes[0] = PathSubpath {
            origin: last_dash.origin,
            segments: merged_segs,
            closed: false,
        };
    }

    (dashes, idx, rem, total_len)
}

/// Merge touching corner dash arms between consecutive corner-delimited spans into continuous
/// L-shaped corner subpaths so miter/bevel/round joins render crisply at all corners!
fn merge_corner_dash_arms(
    mut span_dashes: Vec<Vec<PathSubpath>>,
    is_closed_ring: bool,
) -> Vec<PathSubpath> {
    let k = span_dashes.len();
    if k == 0 {
        return Vec::new();
    }
    if k == 1 {
        return span_dashes.remove(0);
    }

    // Join the last dash of span `i` with the first dash of span `i + 1` when their endpoints meet.
    // Process in order `0..k-1`, and finally wrap `k-1 -> 0` if `is_closed_ring`.
    let mut flat: Vec<PathSubpath> = Vec::new();
    let mut pending_tail: Option<PathSubpath> = None;

    for sp_list in span_dashes {
        if sp_list.is_empty() {
            if let Some(tail) = pending_tail.take() {
                flat.push(tail);
            }
            continue;
        }
        let mut iter = sp_list.into_iter();
        if let Some(first) = iter.next() {
            if let Some(mut tail) = pending_tail.take() {
                let tail_end = tail.segments.last().map_or(tail.origin, |s| s.end());
                if tail_end.distance(first.origin) <= 1e-4 {
                    tail.segments.extend(first.segments);
                    // If `sp_list` had ONLY 1 dash, this merged dash might also continue into next span!
                    let rest: Vec<PathSubpath> = iter.collect();
                    if rest.is_empty() {
                        pending_tail = Some(tail);
                    } else {
                        flat.push(tail);
                        let last_idx = rest.len() - 1;
                        for (ri, item) in rest.into_iter().enumerate() {
                            if ri == last_idx {
                                pending_tail = Some(item);
                            } else {
                                flat.push(item);
                            }
                        }
                    }
                    continue;
                }
                flat.push(tail);
            }

            let rest: Vec<PathSubpath> = iter.collect();
            if rest.is_empty() {
                pending_tail = Some(first);
            } else {
                flat.push(first);
                let last_idx = rest.len() - 1;
                for (ri, item) in rest.into_iter().enumerate() {
                    if ri == last_idx {
                        pending_tail = Some(item);
                    } else {
                        flat.push(item);
                    }
                }
            }
        }
    }

    if let Some(mut tail) = pending_tail.take() {
        if is_closed_ring && !flat.is_empty() {
            let tail_end = tail.segments.last().map_or(tail.origin, |s| s.end());
            if tail_end.distance(flat[0].origin) <= 1e-4 {
                tail.segments.extend(flat[0].segments.iter().copied());
                flat[0] = tail;
            } else {
                flat.push(tail);
            }
        } else {
            flat.push(tail);
        }
    }

    flat
}

/// Dash an arbitrary multi-segment [`VectorPath`] using exact 16-point Gauss-Legendre arc-length
/// parameterization, phase continuity, and optional adaptive corner-symmetric alignment.
pub fn dash_path_pro(path: &VectorPath, config: &ArcDashConfig) -> DashResult {
    let subpaths = extract_subpaths(path);
    let Some((base_pattern, base_period)) = normalize_dash_pattern(&config.dash_array) else {
        let total_len: f64 = subpaths
            .iter()
            .map(|sp| MultiSegmentArcParam::from_subpath(sp, config.arc_tolerance).total_length())
            .sum();
        return DashResult {
            path: path.clone(),
            dash_count: subpaths.len(),
            total_arc_length: total_len,
            span_stats: Vec::new(),
        };
    };

    let wrapped_offset = config.dash_offset.rem_euclid(base_period);
    let (init_idx, init_rem) =
        advance_dash_cursor(&base_pattern, 0, base_pattern[0], wrapped_offset);

    let mut cur_idx = init_idx;
    let mut cur_rem = init_rem;
    let mut all_dashes: Vec<PathSubpath> = Vec::new();
    let mut span_stats: Vec<DashSpanStats> = Vec::new();
    let mut total_arc_len = 0.0;

    for sp in &subpaths {
        match config.mode {
            DashMode::Standard => {
                if !config.phase_continuous_across_subpaths {
                    cur_idx = init_idx;
                    cur_rem = init_rem;
                }
                let (dashes, next_idx, next_rem, len) = dash_single_span(
                    sp,
                    &base_pattern,
                    cur_idx,
                    cur_rem,
                    config.merge_closed_seam,
                    config.arc_tolerance,
                );
                total_arc_len += len;
                span_stats.push(DashSpanStats {
                    span_length: len,
                    scale_applied: 1.0,
                    dashes_emitted: dashes.len(),
                });
                all_dashes.extend(dashes);
                cur_idx = next_idx;
                cur_rem = next_rem;
            }
            DashMode::StretchToFit => {
                let param = MultiSegmentArcParam::from_subpath(sp, config.arc_tolerance);
                let len = param.total_length();
                total_arc_len += len;
                if len <= 1e-10 {
                    continue;
                }
                let (adj_pat, scale) = if sp.closed {
                    let k = (len / base_period).round().max(1.0);
                    let sc = len / (k * base_period);
                    (base_pattern.iter().map(|&v| v * sc).collect::<Vec<_>>(), sc)
                } else {
                    compute_symmetric_span_pattern(
                        &base_pattern,
                        base_period,
                        len,
                        config.fit_strategy,
                    )
                };
                let (dashes, _, _, _) = dash_single_span(
                    sp,
                    &adj_pat,
                    0,
                    adj_pat[0],
                    config.merge_closed_seam,
                    config.arc_tolerance,
                );
                span_stats.push(DashSpanStats {
                    span_length: len,
                    scale_applied: scale,
                    dashes_emitted: dashes.len(),
                });
                all_dashes.extend(dashes);
            }
            DashMode::CornerSymmetric => {
                let (spans, is_closed_ring) = split_subpath_at_corners(sp, config.corner_angle_deg);

                if spans.len() == 1 && sp.closed && !is_closed_ring {
                    // Smooth closed curve with no sharp corners (e.g. circle): stretch cleanly!
                    let param = MultiSegmentArcParam::from_subpath(sp, config.arc_tolerance);
                    let len = param.total_length();
                    total_arc_len += len;
                    if len <= 1e-10 {
                        continue;
                    }
                    let k = (len / base_period).round().max(1.0);
                    let scale = len / (k * base_period);
                    let adj: Vec<f64> = base_pattern.iter().map(|&v| v * scale).collect();
                    let (dashes, _, _, _) = dash_single_span(
                        sp,
                        &adj,
                        0,
                        adj[0],
                        config.merge_closed_seam,
                        config.arc_tolerance,
                    );
                    span_stats.push(DashSpanStats {
                        span_length: len,
                        scale_applied: scale,
                        dashes_emitted: dashes.len(),
                    });
                    all_dashes.extend(dashes);
                    continue;
                }

                let mut per_span_dashes: Vec<Vec<PathSubpath>> = Vec::with_capacity(spans.len());
                for span in &spans {
                    let param = MultiSegmentArcParam::from_subpath(span, config.arc_tolerance);
                    let len = param.total_length();
                    total_arc_len += len;
                    if len <= 1e-10 {
                        per_span_dashes.push(Vec::new());
                        continue;
                    }
                    let (adj_pat, scale) = compute_symmetric_span_pattern(
                        &base_pattern,
                        base_period,
                        len,
                        config.fit_strategy,
                    );
                    let (dashes, _, _, _) = dash_single_span(
                        span,
                        &adj_pat,
                        0,
                        adj_pat[0],
                        false,
                        config.arc_tolerance,
                    );
                    span_stats.push(DashSpanStats {
                        span_length: len,
                        scale_applied: scale,
                        dashes_emitted: dashes.len(),
                    });
                    per_span_dashes.push(dashes);
                }

                if config.merge_corner_joins {
                    let merged = merge_corner_dash_arms(per_span_dashes, is_closed_ring);
                    all_dashes.extend(merged);
                } else {
                    for d in per_span_dashes {
                        all_dashes.extend(d);
                    }
                }
            }
        }
    }

    let dash_count = all_dashes.len();
    let out_path = subpaths_to_vector_path(&all_dashes);
    DashResult {
        path: out_path,
        dash_count,
        total_arc_length: total_arc_len,
        span_stats,
    }
}

// ============================================================================
// Part 4: Repeating Vector-Stamp Pattern-Along-Path Engine
// ============================================================================

/// Built-in and custom repeating border / decorative vector patterns mapped along any path.
#[derive(Debug, Clone, PartialEq)]
pub enum BuiltInPattern {
    /// Smooth cubic sinusoidal wave oscillating `±amplitude` perpendicular to the path.
    Wave { amplitude: f64, wavelength: f64 },
    /// Two parallel sinusoidal waves offset by `±separation * 0.5`.
    DoubleWave {
        amplitude: f64,
        wavelength: f64,
        separation: f64,
    },
    /// Crisp triangular zigzag/sawtooth oscillating `±amplitude` every `period`.
    ZigZag { amplitude: f64, period: f64 },
    /// Continuous semicircular scalloped arch border of radius `radius` (`inward` flips normal).
    Scallop { radius: f64, inward: bool },
    /// Railroad / sewing cross-stitch dashes with perpendicular cross-ticks.
    Stitch {
        stitch_length: f64,
        gap: f64,
        cross_width: f64,
    },
    /// Circular beads (analytical 4-cubic circles) spaced along arc length.
    Beads { radius: f64, spacing: f64 },
    /// Repeating diamond/rhombus chain along the path.
    DiamondChain {
        width: f64,
        length: f64,
        spacing: f64,
    },
    /// Arbitrary user vector stamp defined in local `(u, v)` coordinates where `u in [0, repeat_length]`
    /// runs along the tangent and `v` runs along the left normal.
    CustomStamp {
        stamp: VectorPath,
        repeat_length: f64,
        height_scale: f64,
    },
}

impl BuiltInPattern {
    /// Nominal unscaled repeat period of this pattern along the path.
    pub fn base_period(&self) -> f64 {
        match *self {
            Self::Wave { wavelength, .. } | Self::DoubleWave { wavelength, .. } => {
                wavelength.abs().max(1e-3)
            }
            Self::ZigZag { period, .. } => period.abs().max(1e-3),
            Self::Scallop { radius, .. } => (2.0 * radius.abs()).max(1e-3),
            Self::Stitch {
                stitch_length, gap, ..
            } => (stitch_length.abs() + gap.abs()).max(1e-3),
            Self::Beads { radius, spacing } => (2.0 * radius.abs() + spacing.abs()).max(1e-3),
            Self::DiamondChain {
                length, spacing, ..
            } => (length.abs() + spacing.abs()).max(1e-3),
            Self::CustomStamp { repeat_length, .. } => repeat_length.abs().max(1e-3),
        }
    }
}

/// How stamps are mapped onto curved paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PatternPlacementMode {
    /// Rigid Frenet transform anchored at the stamp center `s_mid` (no distortion on tight bends).
    Rigid,
    /// Continuous nonlinear Frenet warping `(u, v) -> B(s_start + u) + v · N(s_start + u)` so
    /// waves, zigzags, scallops, and custom stamps bend smoothly around curves!
    #[default]
    DeformAlongCurve,
}

/// Configuration for [`generate_pattern_along_path`].
#[derive(Debug, Clone, PartialEq)]
pub struct PatternAlongPathConfig {
    /// Pattern geometry definition.
    pub pattern: BuiltInPattern,
    /// Rigid vs curve-deforming Frenet mapping.
    pub placement: PatternPlacementMode,
    /// Initial phase offset along arc length (px).
    pub phase_offset: f64,
    /// Scale repeat period slightly so an exact integer number of periods fit each span/loop.
    pub fit_to_path: bool,
    /// Split path at sharp corners before fitting pattern periods (recommended for rectangles!).
    pub corner_split: bool,
    /// Corner detection angle threshold in degrees.
    pub corner_angle_deg: f64,
    /// Maximum arc-length step when subdividing curved stamps in `DeformAlongCurve` mode.
    pub flatten_step: f64,
}

impl PatternAlongPathConfig {
    /// Create a default curve-deforming configuration for any [`BuiltInPattern`].
    pub fn new(pattern: BuiltInPattern) -> Self {
        Self {
            pattern,
            placement: PatternPlacementMode::DeformAlongCurve,
            phase_offset: 0.0,
            fit_to_path: true,
            corner_split: true,
            corner_angle_deg: 20.0,
            flatten_step: 2.0,
        }
    }

    /// Set placement mode (`Rigid` or `DeformAlongCurve`).
    pub fn with_placement(mut self, placement: PatternPlacementMode) -> Self {
        self.placement = placement;
        self
    }

    /// Enable or disable integer-period fitting.
    pub fn with_fit_to_path(mut self, fit: bool) -> Self {
        self.fit_to_path = fit;
        self
    }
}

/// Output of [`generate_pattern_along_path`].
#[derive(Debug, Clone, Default)]
pub struct PatternResult {
    /// Synthesized decorative pattern vector path.
    pub path: VectorPath,
    /// Total number of repeating pattern cycles / stamps emitted.
    pub stamp_count: usize,
    /// Total arc length covered across all subpaths.
    pub total_arc_length: f64,
    /// Effective repeat period used on the last processed span.
    pub effective_period: f64,
}

/// Map local Frenet coordinates `(u, v)` anchored at `s_origin` onto world space via `param`.
#[inline]
fn map_frenet_point(
    param: &MultiSegmentArcParam,
    s_origin: f64,
    u: f64,
    v: f64,
    placement: PatternPlacementMode,
    anchor_sample: &ArcSample,
) -> Point2 {
    match placement {
        PatternPlacementMode::Rigid => {
            anchor_sample.point + anchor_sample.tangent * u + anchor_sample.normal * v
        }
        PatternPlacementMode::DeformAlongCurve => {
            let s = s_origin + u;
            if let Some(sp) = param.sample_at(s) {
                sp.point + sp.normal * v
            } else {
                anchor_sample.point + anchor_sample.tangent * u + anchor_sample.normal * v
            }
        }
    }
}

/// Emit a continuous smooth cubic wave along `param` with normal bias `v_offset`.
fn emit_wave_along_span(
    param: &MultiSegmentArcParam,
    amplitude: f64,
    period: f64,
    v_offset: f64,
    phase: f64,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    if total <= 1e-9 || period <= 1e-6 {
        return 0;
    }
    let half_p = 0.5 * period;
    // Cubic Bezier approximation of half-sine wave `y = A * sin(pi * u / half_p)` on `[0, half_p]`:
    // Control handles at `(0.3642 * half_p, ±A * 1.3333)` match amplitude `A` at midpoint & exact
    // slope `pi * A / half_p` at crossings!
    let ctrl_u = half_p * (1.0 / PI);
    let ctrl_v = amplitude * (4.0 / 3.0);

    let mut s = phase;
    let mut half_idx = 0usize;
    let mut started = false;

    while s < total - 1e-9 {
        let s0 = s;
        let s1 = (s + half_p).min(total);
        let frac = (s1 - s0) / half_p;
        let sign = if (half_idx & 1) == 0 { 1.0 } else { -1.0 };

        let Some(sp0) = param.sample_at(s0) else {
            break;
        };
        let Some(sp1) = param.sample_at(s1) else {
            break;
        };
        let Some(sp_c1) = param.sample_at(s0 + ctrl_u * frac) else {
            break;
        };
        let Some(sp_c2) = param.sample_at(s1 - ctrl_u * frac) else {
            break;
        };

        let p0 = sp0.point + sp0.normal * v_offset;
        let p3 = sp1.point + sp1.normal * v_offset;
        let p1 = sp_c1.point + sp_c1.normal * (v_offset + sign * ctrl_v * frac);
        let p2 = sp_c2.point + sp_c2.normal * (v_offset + sign * ctrl_v * frac);

        if !started {
            out.move_to(p0.x, p0.y);
            started = true;
        }
        out.cubic_to(p1.x, p1.y, p2.x, p2.y, p3.x, p3.y);

        s += half_p;
        half_idx += 1;
    }

    half_idx.div_ceil(2)
}

/// Emit a continuous zigzag polyline along `param`.
fn emit_zigzag_along_span(
    param: &MultiSegmentArcParam,
    amplitude: f64,
    period: f64,
    phase: f64,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    if total <= 1e-9 || period <= 1e-6 {
        return 0;
    }
    let q = 0.25 * period;
    let mut s = phase;
    let mut cycles = 0usize;
    let mut started = false;

    if let Some(sp0) = param.sample_at(s.clamp(0.0, total)) {
        out.move_to(sp0.point.x, sp0.point.y);
        started = true;
    }

    while s < total - 1e-9 && started {
        let milestones = [
            (s + q, amplitude),
            (s + 2.0 * q, 0.0),
            (s + 3.0 * q, -amplitude),
            (s + period, 0.0),
        ];
        for (ms, v) in milestones {
            if ms > total + 1e-9 {
                let Some(end_sp) = param.sample_at(total) else {
                    break;
                };
                out.line_to(end_sp.point.x, end_sp.point.y);
                return cycles + 1;
            }
            if let Some(sp) = param.sample_at(ms.min(total)) {
                let pt = sp.point + sp.normal * v;
                out.line_to(pt.x, pt.y);
            }
        }
        s += period;
        cycles += 1;
    }
    cycles
}

/// Emit continuous semicircular scalloped cubic arches along `param`.
fn emit_scallop_along_span(
    param: &MultiSegmentArcParam,
    radius: f64,
    inward: bool,
    period: f64,
    phase: f64,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    if total <= 1e-9 || period <= 1e-6 {
        return 0;
    }
    let dir = if inward { -1.0 } else { 1.0 };
    let r = (0.5 * period).min(radius.abs().max(1e-3));
    let k = r * KAPPA_90;

    let mut s = phase;
    let mut count = 0usize;
    let mut started = false;

    while s + 1e-6 < total {
        let s0 = s;
        let s_mid = (s + 0.5 * period).min(total);
        let s1 = (s + period).min(total);

        let (Some(sp0), Some(sp_mid), Some(sp1)) = (
            param.sample_at(s0),
            param.sample_at(s_mid),
            param.sample_at(s1),
        ) else {
            break;
        };

        let p0 = sp0.point;
        let apex = sp_mid.point + sp_mid.normal * (dir * r);
        let p_end = sp1.point;

        // First quarter-arc: p0 -> apex.
        let c1 = p0 + sp0.normal * (dir * k);
        let c2 = apex - sp_mid.tangent * k;
        // Second quarter-arc: apex -> p_end.
        let c3 = apex + sp_mid.tangent * k;
        let c4 = p_end + sp1.normal * (dir * k);

        if !started {
            out.move_to(p0.x, p0.y);
            started = true;
        }
        out.cubic_to(c1.x, c1.y, c2.x, c2.y, apex.x, apex.y);
        out.cubic_to(c3.x, c3.y, c4.x, c4.y, p_end.x, p_end.y);

        s += period;
        count += 1;
    }
    count
}

/// Emit railroad / cross-stitch border along `param`.
fn emit_stitch_along_span(
    param: &MultiSegmentArcParam,
    stitch_len: f64,
    period: f64,
    cross_width: f64,
    phase: f64,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    if total <= 1e-9 || period <= 1e-6 {
        return 0;
    }
    let half_cw = 0.5 * cross_width.abs();
    let mut s = phase;
    let mut count = 0usize;

    while s < total - 1e-9 {
        let s_end = (s + stitch_len).min(total);
        // Longitudinal stitch dash.
        let segs = param.extract_interval(s, s_end);
        if let Some(&first) = segs.first() {
            let sp0 = first.start();
            out.move_to(sp0.x, sp0.y);
            for seg in segs {
                seg.push_to_path(out);
            }
        }
        // Perpendicular cross-tick at stitch midpoint.
        let s_mid = 0.5 * (s + s_end);
        if half_cw > 1e-6
            && let Some(sp) = param.sample_at(s_mid)
        {
            let a = sp.point + sp.normal * half_cw;
            let b = sp.point - sp.normal * half_cw;
            out.move_to(a.x, a.y).line_to(b.x, b.y);
        }
        s += period;
        count += 1;
    }
    count
}

/// Emit circular beads spaced along `param`.
fn emit_beads_along_span(
    param: &MultiSegmentArcParam,
    radius: f64,
    period: f64,
    phase: f64,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    let r = radius.abs();
    if total <= 1e-9 || period <= 1e-6 || r <= 1e-6 {
        return 0;
    }
    let k = r * KAPPA_90;
    let mut s = phase + 0.5 * period;
    let mut count = 0usize;

    while s <= total - 1e-6 {
        if let Some(sp) = param.sample_at(s) {
            let c = sp.point;
            let t = sp.tangent;
            let n = sp.normal;
            let p0 = c + t * r;
            let p1 = c + n * r;
            let p2 = c - t * r;
            let p3 = c - n * r;
            out.move_to(p0.x, p0.y)
                .cubic_to(
                    (p0 + n * k).x,
                    (p0 + n * k).y,
                    (p1 + t * k).x,
                    (p1 + t * k).y,
                    p1.x,
                    p1.y,
                )
                .cubic_to(
                    (p1 - t * k).x,
                    (p1 - t * k).y,
                    (p2 + n * k).x,
                    (p2 + n * k).y,
                    p2.x,
                    p2.y,
                )
                .cubic_to(
                    (p2 - n * k).x,
                    (p2 - n * k).y,
                    (p3 - t * k).x,
                    (p3 - t * k).y,
                    p3.x,
                    p3.y,
                )
                .cubic_to(
                    (p3 + t * k).x,
                    (p3 + t * k).y,
                    (p0 - n * k).x,
                    (p0 - n * k).y,
                    p0.x,
                    p0.y,
                )
                .close();
            count += 1;
        }
        s += period;
    }
    count
}

/// Emit repeating diamond chain along `param`.
fn emit_diamond_chain_along_span(
    param: &MultiSegmentArcParam,
    width: f64,
    length: f64,
    period: f64,
    phase: f64,
    placement: PatternPlacementMode,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    let half_w = 0.5 * width.abs();
    let half_l = 0.5 * length.abs();
    if total <= 1e-9 || period <= 1e-6 || half_w <= 1e-6 || half_l <= 1e-6 {
        return 0;
    }
    let mut s = phase;
    let mut count = 0usize;

    while s + length * 0.5 <= total + 1e-6 {
        let s_center = (s + 0.5 * period).min(total);
        let Some(anchor) = param.sample_at(s_center) else {
            break;
        };
        let s_orig = s_center;
        let d0 = map_frenet_point(param, s_orig, -half_l, 0.0, placement, &anchor);
        let d1 = map_frenet_point(param, s_orig, 0.0, half_w, placement, &anchor);
        let d2 = map_frenet_point(param, s_orig, half_l, 0.0, placement, &anchor);
        let d3 = map_frenet_point(param, s_orig, 0.0, -half_w, placement, &anchor);
        out.move_to(d0.x, d0.y)
            .line_to(d1.x, d1.y)
            .line_to(d2.x, d2.y)
            .line_to(d3.x, d3.y)
            .close();
        count += 1;
        s += period;
    }
    count
}

/// Bundled per-span mapping parameters for custom vector stamps.
#[derive(Debug, Clone, Copy)]
struct StampSpanParams {
    repeat_len: f64,
    height_scale: f64,
    period: f64,
    phase: f64,
    placement: PatternPlacementMode,
}

/// Emit a repeating arbitrary [`VectorPath`] stamp mapped along `param` via `params`.
fn emit_custom_stamp_along_span(
    param: &MultiSegmentArcParam,
    stamp: &VectorPath,
    params: StampSpanParams,
    out: &mut VectorPath,
) -> usize {
    let total = param.total_length();
    let period = params.period;
    if total <= 1e-9 || period <= 1e-6 || stamp.is_empty() {
        return 0;
    }
    let u_scale = period / params.repeat_len.abs().max(1e-6);
    let v_scale = params.height_scale;
    let placement = params.placement;
    let mut s = params.phase;
    let mut count = 0usize;

    while s + 0.5 * period <= total + 1e-6 {
        let s_mid = (s + 0.5 * period).min(total);
        let Some(anchor) = param.sample_at(s_mid) else {
            break;
        };

        let map = |lx: f64, ly: f64| -> Point2 {
            let u_local = lx * u_scale;
            let v_local = ly * v_scale;
            match placement {
                PatternPlacementMode::Rigid => {
                    let du = u_local - 0.5 * period;
                    anchor.point + anchor.tangent * du + anchor.normal * v_local
                }
                PatternPlacementMode::DeformAlongCurve => {
                    map_frenet_point(param, s, u_local, v_local, placement, &anchor)
                }
            }
        };

        for &verb in &stamp.verbs {
            match verb {
                PathVerb::MoveTo { x, y } => {
                    let p = map(x, y);
                    out.move_to(p.x, p.y);
                }
                PathVerb::LineTo { x, y } => {
                    let p = map(x, y);
                    out.line_to(p.x, p.y);
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    let p1 = map(x1, y1);
                    let p2 = map(x, y);
                    out.quad_to(p1.x, p1.y, p2.x, p2.y);
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let p1 = map(x1, y1);
                    let p2 = map(x2, y2);
                    let p3 = map(x, y);
                    out.cubic_to(p1.x, p1.y, p2.x, p2.y, p3.x, p3.y);
                }
                PathVerb::Close => {
                    out.close();
                }
            }
        }
        count += 1;
        s += period;
    }

    count
}

/// Generate a repeating vector-stamp pattern (wave, double-wave, zigzag, scallop, stitch, beads,
/// diamond chain, or custom vector stamp) mapped by exact Gauss-Legendre arc length along `path`.
pub fn generate_pattern_along_path(
    path: &VectorPath,
    config: &PatternAlongPathConfig,
) -> PatternResult {
    let subpaths = extract_subpaths(path);
    let base_period = config.pattern.base_period();
    let mut out = VectorPath::new();
    let mut total_stamps = 0usize;
    let mut total_len = 0.0_f64;
    let mut last_period = base_period;

    let arc_tol = sanitize_tol(config.flatten_step * 1e-4).min(1e-5);

    for sp in &subpaths {
        let spans = if config.corner_split {
            split_subpath_at_corners(sp, config.corner_angle_deg).0
        } else {
            vec![sp.clone()]
        };

        for span in &spans {
            let param = MultiSegmentArcParam::from_subpath(span, arc_tol);
            let len = param.total_length();
            if len <= 1e-9 {
                continue;
            }
            total_len += len;

            let eff_period = if config.fit_to_path {
                let count = (len / base_period).round().max(1.0);
                len / count
            } else {
                base_period
            };
            last_period = eff_period;
            let phase = config.phase_offset.rem_euclid(eff_period);
            let phase_start = if phase > 1e-9 {
                phase - eff_period
            } else {
                0.0
            }
            .max(0.0);

            let emitted = match &config.pattern {
                BuiltInPattern::Wave { amplitude, .. } => {
                    emit_wave_along_span(&param, *amplitude, eff_period, 0.0, phase_start, &mut out)
                }
                BuiltInPattern::DoubleWave {
                    amplitude,
                    separation,
                    ..
                } => {
                    let half_sep = 0.5 * separation.abs();
                    let a = emit_wave_along_span(
                        &param,
                        *amplitude,
                        eff_period,
                        half_sep,
                        phase_start,
                        &mut out,
                    );
                    let b = emit_wave_along_span(
                        &param,
                        *amplitude,
                        eff_period,
                        -half_sep,
                        phase_start,
                        &mut out,
                    );
                    a + b
                }
                BuiltInPattern::ZigZag { amplitude, .. } => {
                    emit_zigzag_along_span(&param, *amplitude, eff_period, phase_start, &mut out)
                }
                BuiltInPattern::Scallop { radius, inward } => emit_scallop_along_span(
                    &param,
                    *radius,
                    *inward,
                    eff_period,
                    phase_start,
                    &mut out,
                ),
                BuiltInPattern::Stitch {
                    stitch_length,
                    cross_width,
                    ..
                } => {
                    let scale = eff_period / base_period;
                    emit_stitch_along_span(
                        &param,
                        stitch_length.abs() * scale,
                        eff_period,
                        *cross_width,
                        phase_start,
                        &mut out,
                    )
                }
                BuiltInPattern::Beads { radius, .. } => {
                    emit_beads_along_span(&param, *radius, eff_period, phase_start, &mut out)
                }
                BuiltInPattern::DiamondChain { width, length, .. } => {
                    let scale = eff_period / base_period;
                    emit_diamond_chain_along_span(
                        &param,
                        *width,
                        length.abs() * scale,
                        eff_period,
                        phase_start,
                        config.placement,
                        &mut out,
                    )
                }
                BuiltInPattern::CustomStamp {
                    stamp,
                    repeat_length,
                    height_scale,
                } => emit_custom_stamp_along_span(
                    &param,
                    stamp,
                    StampSpanParams {
                        repeat_len: *repeat_length,
                        height_scale: *height_scale,
                        period: eff_period,
                        phase: phase_start,
                        placement: config.placement,
                    },
                    &mut out,
                ),
            };
            total_stamps += emitted;
        }
    }

    PatternResult {
        path: out,
        stamp_count: total_stamps,
        total_arc_length: total_len,
        effective_period: last_period,
    }
}

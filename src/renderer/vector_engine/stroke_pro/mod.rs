//! Precision Analytical Curve Offsetting, Calligraphic Variable-Width Brush,
//! Arc-Length Phase-Continuous Dasher & Path Topology Engine (`stroke_pro`).
//!
//! 100% pure-Rust, zero `unsafe`, zero unconditional `std::time` (100% `wasm32`-safe).
//!
//! # Architecture
//! - [`cubic_offset`]: Tiller-Hanson (1984) & G1-Hermite adaptive curvature-split cubic Bezier
//!   parallel offsetter with inflection/extremum/cusp/evolute (`κ·d ≈ 1`) splitting, verified
//!   two-sided Hausdorff error (`<= 0.1 px`), and inner-corner self-intersection loop trimming.
//! - [`calligraphic_brush`]: Variable-width pressure-sensitive (`(t, left_width, right_width)`)
//!   and tilted elliptical/chisel/diamond calligraphic nib outline generator for HWP tablet/stylus
//!   ink strokes and artistic brushes, with smooth tapered caps and Bezier outline fitting.
//! - [`arc_dash_pro`]: Exact 16-point Gauss-Legendre arc-length phase-continuous path dasher,
//!   Hancom/Illustrator adaptive corner-symmetric dashing, and repeating vector-stamp
//!   pattern-along-path border engine (`Wave`, `DoubleWave`, `ZigZag`, `Scallop`, `Stitch`,
//!   `Beads`, `DiamondChain`, and `CustomStamp`).
//! - [`topology_simplify`]: Zero-length segment pruner, tangent-continuous colinear/co-circular
//!   segment merger, exact Shewchuk-predicate self-intersection detector & sweepline untangler
//!   (`NonZero` ↔ `EvenOdd`), and curve-preserving contour winding normalizer.

pub mod arc_dash_pro;
pub mod calligraphic_brush;
pub mod cubic_offset;
pub mod topology_simplify;

#[cfg(test)]
mod tests;

use std::f64::consts::{FRAC_PI_2, PI, TAU};

use crate::paint::{FillRule, LineCap, LineJoin, PathCmd, PathVerb, StrokeStyle, VectorPath};
use crate::renderer::vector_engine::boolean_pro::{BBox2D, MultiPolygon2D, Ring2D};
use crate::renderer::vector_engine::curves::{CubicBezier, Point2, QuadBezier};

pub use arc_dash_pro::{
    ArcDashConfig, ArcSample, BuiltInPattern, DashFitStrategy, DashMode, DashResult, DashSpanStats,
    MultiSegmentArcParam, PatternAlongPathConfig, PatternPlacementMode, PatternResult,
    dash_path_pro, generate_pattern_along_path, gl16_cubic_arc_length, gl16_quad_arc_length,
};
pub use calligraphic_brush::{
    CalligraphicBrushConfig, CalligraphicOutlineResult, TaperCapStyle, WidthInterpolation,
    WidthProfile, build_nib_dot_stamp, evaluate_nib_envelope_width, fit_smooth_outline_beziers,
    stroke_calligraphic_path, stroke_calligraphic_with_pressure_path, stroke_variable_width_path,
};
pub use cubic_offset::{
    CubicOffsetConfig, CubicOffsetResult, CurvatureAnalysis, OffsetDiagnostics, OffsetMethod,
    analyze_cubic_curvature, exact_cubic_normal, exact_cubic_tangent,
    measure_cubic_offset_hausdorff, offset_cubic_pro, offset_quad_pro, offset_subpath_pro,
    trim_offset_self_intersections,
};
pub use topology_simplify::{
    TopologyCleanResult, TopologySimplifyConfig, TopologyStats, WindingConvention,
    clean_and_simplify_path, convert_evenodd_to_nonzero, convert_nonzero_to_evenodd,
    count_path_self_intersections, find_path_self_intersections, merge_tangent_continuous_segments,
    normalize_vector_path_winding, remove_zero_length_segments, untangle_self_intersections,
};

/// Default analytical stroke approximation tolerance in user-space pixels (`<= 0.1 px`).
pub const DEFAULT_STROKE_TOLERANCE: f64 = 0.05;

/// Default minimum segment length threshold for zero-length pruning.
pub const DEFAULT_MIN_SEGMENT_LEN: f64 = 1e-7;

/// Default colinear/tangent simplification tolerance.
pub const DEFAULT_SIMPLIFY_TOLERANCE: f64 = 1e-4;

/// Sanitize a geometric tolerance to a finite positive value clamped to `[1e-6, 10.0]`.
#[inline]
pub fn sanitize_tol(tol: f64) -> f64 {
    if tol.is_finite() && tol > 0.0 {
        tol.clamp(1e-6, 10.0)
    } else {
        DEFAULT_STROKE_TOLERANCE
    }
}

// ============================================================================
// Core Data Types: VariableWidthSample, CalligraphicNib, StrokeProConfig
// ============================================================================

/// A single variable-width pressure sample along a stroke spine (`t in [0.0, 1.0]`).
///
/// Supports asymmetric left/right ribbon widths as well as tablet/stylus pressure metadata.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VariableWidthSample {
    /// Normalized arc-length position along the subpath in `[0.0, 1.0]`.
    pub t: f64,
    /// Offset distance along the left-hand unit normal `+N` (`>= 0.0`).
    pub left_width: f64,
    /// Offset distance along the right-hand unit normal `-N` (`>= 0.0`).
    pub right_width: f64,
    /// Normalized stylus pressure scalar in `[0.0, 1.0]` (used when modulating calligraphic nibs).
    pub pressure: f64,
}

impl VariableWidthSample {
    /// Construct a symmetric half-width sample (`left_width = right_width = half_width`).
    #[inline]
    pub fn symmetric(t: f64, half_width: f64) -> Self {
        let hw = half_width.max(0.0);
        Self {
            t: t.clamp(0.0, 1.0),
            left_width: hw,
            right_width: hw,
            pressure: 1.0,
        }
    }

    /// Construct an asymmetric `(t, left_width, right_width)` ribbon width sample.
    #[inline]
    pub fn asymmetric(t: f64, left_width: f64, right_width: f64) -> Self {
        Self {
            t: t.clamp(0.0, 1.0),
            left_width: left_width.max(0.0),
            right_width: right_width.max(0.0),
            pressure: 1.0,
        }
    }

    /// Construct a symmetric pressure sample from `base_width` (full width) and `pressure in [0, 1]`.
    #[inline]
    pub fn from_pressure(t: f64, base_width: f64, pressure: f64) -> Self {
        let p = pressure.clamp(0.0, 1.0);
        let hw = 0.5 * base_width.max(0.0) * p;
        Self {
            t: t.clamp(0.0, 1.0),
            left_width: hw,
            right_width: hw,
            pressure: p,
        }
    }

    /// Combined stroke thickness `left_width + right_width`.
    #[inline]
    pub fn total_width(&self) -> f64 {
        self.left_width + self.right_width
    }
}

/// Cross-sectional nib geometry for calligraphic pen strokes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NibShape {
    /// Smooth tilted elliptical fountain-pen / calligraphy nib.
    #[default]
    Elliptical,
    /// Flat rectangular chisel / broad-edge calligraphic nib.
    Chisel,
    /// Rhombus / diamond calligraphic nib.
    Diamond,
}

/// Tilted elliptical, chisel, or diamond calligraphic nib definition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalligraphicNib {
    /// Full major-axis nib width in user-space pixels.
    pub width: f64,
    /// Aspect ratio `minor / major` in `(0.0, 1.0]` (`1.0` = round, `0.05..0.25` = flat chisel).
    pub roundness: f64,
    /// Tilt angle of the nib major axis in radians (CCW from `+X`, e.g., `PI / 4` for 45°).
    pub angle_rad: f64,
    /// Smooth entry taper fraction at stroke start in `[0.0, 0.5]`.
    pub taper_start: f64,
    /// Smooth exit taper fraction at stroke end in `[0.0, 0.5]`.
    pub taper_end: f64,
    /// Cross-sectional nib profile (`Elliptical`, `Chisel`, `Diamond`).
    pub shape: NibShape,
}

impl Default for CalligraphicNib {
    fn default() -> Self {
        Self::elliptical(8.0, 0.25, 45.0)
    }
}

impl CalligraphicNib {
    /// Construct a tilted elliptical calligraphic nib with angle in degrees.
    pub fn elliptical(width: f64, roundness: f64, angle_deg: f64) -> Self {
        Self {
            width: width.max(0.0),
            roundness: roundness.clamp(0.01, 1.0),
            angle_rad: angle_deg.to_radians(),
            taper_start: 0.0,
            taper_end: 0.0,
            shape: NibShape::Elliptical,
        }
    }

    /// Construct a flat broad-edge chisel calligraphic nib with angle in degrees.
    pub fn chisel(width: f64, roundness: f64, angle_deg: f64) -> Self {
        Self {
            width: width.max(0.0),
            roundness: roundness.clamp(0.01, 1.0),
            angle_rad: angle_deg.to_radians(),
            taper_start: 0.0,
            taper_end: 0.0,
            shape: NibShape::Chisel,
        }
    }

    /// Construct a flat chisel calligraphic nib with angle in radians.
    pub fn chisel_rad(width: f64, roundness: f64, angle_rad: f64) -> Self {
        Self {
            width: width.max(0.0),
            roundness: roundness.clamp(0.01, 1.0),
            angle_rad,
            taper_start: 0.0,
            taper_end: 0.0,
            shape: NibShape::Chisel,
        }
    }

    /// Construct a diamond/rhombus calligraphic nib with angle in degrees.
    pub fn diamond(width: f64, roundness: f64, angle_deg: f64) -> Self {
        Self {
            width: width.max(0.0),
            roundness: roundness.clamp(0.01, 1.0),
            angle_rad: angle_deg.to_radians(),
            taper_start: 0.0,
            taper_end: 0.0,
            shape: NibShape::Diamond,
        }
    }

    /// Construct a circular brush nib (`roundness = 1.0`).
    pub fn round(width: f64) -> Self {
        Self::elliptical(width, 1.0, 0.0)
    }

    /// Configure smooth entry/exit taper fractions in `[0.0, 0.5]`.
    pub fn with_taper(mut self, start: f64, end: f64) -> Self {
        self.taper_start = start.clamp(0.0, 0.5);
        self.taper_end = end.clamp(0.0, 0.5);
        self
    }

    /// Evaluate the total perpendicular stroke width when moving along `tangent`.
    #[inline]
    pub fn effective_width(&self, tangent: Point2) -> f64 {
        evaluate_nib_envelope_width(self, tangent)
    }
}

/// Complete configuration for [`VectorStrokeProEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeProConfig {
    /// Base uniform stroke width in user-space pixels (ignored if `variable_width_profile` or
    /// `calligraphic_nib` is specified).
    pub width: f64,
    /// Analytical curve offset & approximation tolerance in user-space pixels (default `0.05 px`).
    pub tolerance: f64,
    /// Open subpath end cap style (`Butt`, `Round`, `Square`).
    pub cap: LineCap,
    /// Corner join style (`Miter`, `Round`, `Bevel`).
    pub join: LineJoin,
    /// Miter length ratio limit before falling back to bevel join.
    pub miter_limit: f64,
    /// Alternating `[dash, gap, ...]` lengths (empty = solid stroke).
    pub dash_array: Vec<f64>,
    /// Starting phase offset into `dash_array`.
    pub dash_offset: f64,
    /// Standard, adaptive corner-symmetric, or stretch-to-fit dashing mode.
    pub dash_mode: DashMode,
    /// Whether to trim inner-corner self-intersection swallowtail loops during cubic offsetting.
    pub trim_offset_loops: bool,
    /// Whether to run exact planar sweepline self-intersection untangling on the final stroke
    /// outline (producing strictly simple non-overlapping contours valid under both `NonZero`
    /// and `EvenOdd`).
    pub untangle_self_intersections: bool,
    /// Target fill rule metadata for [`StrokeProOutput`].
    pub output_fill_rule: FillRule,
    /// Whether to normalize contour winding order (`WindingConvention`) for PDF/SVG/GPU output.
    pub normalize_winding: bool,
    /// Target contour winding convention.
    pub winding_convention: WindingConvention,
    /// Colinear / tangent segment simplification tolerance.
    pub simplify_tolerance: f64,
    /// Zero-length segment pruning threshold.
    pub min_segment_length: f64,
    /// Optional tilted calligraphic nib (enables calligraphic outline synthesis).
    pub calligraphic_nib: Option<CalligraphicNib>,
    /// Optional `(t, left_width, right_width)` variable-width / stylus pressure profile.
    pub variable_width_profile: Vec<VariableWidthSample>,
    /// Optional repeating vector-stamp pattern-along-path generator applied prior to stroking.
    pub pattern_along_path: Option<PatternAlongPathConfig>,
}

impl Default for StrokeProConfig {
    fn default() -> Self {
        Self::solid(1.0)
    }
}

impl StrokeProConfig {
    /// Create a precision solid-stroke configuration with base width `width`.
    pub fn solid(width: f64) -> Self {
        Self {
            width: width.max(0.0),
            tolerance: DEFAULT_STROKE_TOLERANCE,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            dash_mode: DashMode::Standard,
            trim_offset_loops: true,
            untangle_self_intersections: false,
            output_fill_rule: FillRule::NonZero,
            normalize_winding: true,
            winding_convention: WindingConvention::CartesianCcwOuterCwHole,
            simplify_tolerance: DEFAULT_SIMPLIFY_TOLERANCE,
            min_segment_length: DEFAULT_MIN_SEGMENT_LEN,
            calligraphic_nib: None,
            variable_width_profile: Vec::new(),
            pattern_along_path: None,
        }
    }

    /// Construct from an existing crate [`StrokeStyle`].
    pub fn from_stroke_style(style: &StrokeStyle) -> Self {
        Self {
            width: style.width.max(0.0),
            cap: style.cap,
            join: style.join,
            miter_limit: style.miter_limit.max(1.0),
            dash_array: style.dash_array.clone(),
            dash_offset: style.dash_offset,
            ..Self::solid(style.width)
        }
    }

    pub fn with_tolerance(mut self, tol: f64) -> Self {
        self.tolerance = sanitize_tol(tol);
        self
    }

    pub fn with_cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }

    pub fn with_join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }

    pub fn with_miter_limit(mut self, miter_limit: f64) -> Self {
        self.miter_limit = miter_limit.max(1.0);
        self
    }

    pub fn with_dash(mut self, dash_array: Vec<f64>, dash_offset: f64) -> Self {
        self.dash_array = dash_array;
        self.dash_offset = dash_offset;
        self.dash_mode = DashMode::Standard;
        self
    }

    pub fn with_corner_symmetric_dash(mut self, dash_array: Vec<f64>) -> Self {
        self.dash_array = dash_array;
        self.dash_offset = 0.0;
        self.dash_mode = DashMode::CornerSymmetric;
        self
    }

    pub fn with_calligraphic_nib(mut self, nib: CalligraphicNib) -> Self {
        self.calligraphic_nib = Some(nib);
        self
    }

    pub fn with_variable_width(mut self, samples: Vec<VariableWidthSample>) -> Self {
        self.variable_width_profile = samples;
        self
    }

    pub fn with_pattern(mut self, pattern: PatternAlongPathConfig) -> Self {
        self.pattern_along_path = Some(pattern);
        self
    }

    pub fn with_untangle(mut self, untangle: bool) -> Self {
        self.untangle_self_intersections = untangle;
        if untangle {
            self.output_fill_rule = FillRule::EvenOdd;
        }
        self
    }
}

/// Comprehensive diagnostic metrics returned alongside [`StrokeProOutput`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StrokeProStats {
    pub input_subpaths: usize,
    pub input_segments: usize,
    pub offset_cubics: usize,
    pub curvature_splits: usize,
    pub cusp_loops_trimmed: usize,
    pub dash_segments: usize,
    pub pattern_stamps: usize,
    pub zero_length_removed: usize,
    pub tangent_merges: usize,
    pub self_intersections_resolved: usize,
    pub output_contours: usize,
    pub max_offset_hausdorff_err: f64,
}

/// Final stroke expansion output from [`VectorStrokeProEngine`].
#[derive(Debug, Clone, Default)]
pub struct StrokeProOutput {
    /// Final closed stroke outline [`VectorPath`].
    pub outline: VectorPath,
    /// Fill rule guaranteed to render `outline` accurately (`EvenOdd` & `NonZero` equivalent when
    /// untangled).
    pub fill_rule: FillRule,
    /// Simple non-overlapping polygon representation (populated on untangled or brush outputs).
    pub contours: MultiPolygon2D,
    /// Detailed pipeline diagnostics.
    pub stats: StrokeProStats,
}

impl StrokeProOutput {
    /// Returns `true` if no outline geometry was emitted.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.outline.is_empty()
    }

    /// Convert the outline path to v1 [`PathCmd`] commands.
    pub fn to_path_cmds(&self) -> Vec<PathCmd> {
        self.outline.to_path_cmds()
    }

    /// Compute total unsigned filled area of `self.contours` (or flattened `self.outline`).
    pub fn total_area(&self) -> f64 {
        if !self.contours.is_empty() {
            return self.contours.area();
        }
        let subpaths = extract_subpaths(&self.outline);
        subpaths
            .iter()
            .map(|sp| Ring2D::from_points(sp.flatten(0.1)).signed_area())
            .sum::<f64>()
            .abs()
    }

    /// Compute the axis-aligned bounding box of the outline.
    pub fn bounding_box(&self) -> BBox2D {
        if !self.contours.is_empty() {
            return self.contours.bbox();
        }
        let mut bb = BBox2D::EMPTY;
        for sp in extract_subpaths(&self.outline) {
            for p in sp.flatten(0.25) {
                bb.include_point(p);
            }
        }
        bb
    }
}

// ============================================================================
// Shared Path Segment & Subpath Intermediate Representation
// ============================================================================

/// Elementary analytical curve or line segment within a [`PathSubpath`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathSegment {
    Line(Point2, Point2),
    Quad(QuadBezier),
    Cubic(CubicBezier),
}

impl PathSegment {
    /// Start point of the segment (`t = 0`).
    #[inline]
    pub fn start(self) -> Point2 {
        match self {
            Self::Line(a, _) => a,
            Self::Quad(q) => q.p0,
            Self::Cubic(c) => c.p0,
        }
    }

    /// End point of the segment (`t = 1`).
    #[inline]
    pub fn end(self) -> Point2 {
        match self {
            Self::Line(_, b) => b,
            Self::Quad(q) => q.p2,
            Self::Cubic(c) => c.p3,
        }
    }

    /// Return a copy of this segment with its start point snapped to `new_start`.
    #[inline]
    pub fn with_start(self, new_start: Point2) -> Self {
        match self {
            Self::Line(_, b) => Self::Line(new_start, b),
            Self::Quad(mut q) => {
                q.p0 = new_start;
                Self::Quad(q)
            }
            Self::Cubic(mut c) => {
                c.p0 = new_start;
                Self::Cubic(c)
            }
        }
    }

    /// Return a copy of this segment with its end point snapped to `new_end`.
    #[inline]
    pub fn with_end(self, new_end: Point2) -> Self {
        match self {
            Self::Line(a, _) => Self::Line(a, new_end),
            Self::Quad(mut q) => {
                q.p2 = new_end;
                Self::Quad(q)
            }
            Self::Cubic(mut c) => {
                c.p3 = new_end;
                Self::Cubic(c)
            }
        }
    }

    /// Reverse segment orientation.
    #[inline]
    pub fn reverse(self) -> Self {
        match self {
            Self::Line(a, b) => Self::Line(b, a),
            Self::Quad(q) => Self::Quad(q.reverse()),
            Self::Cubic(c) => Self::Cubic(c.reverse()),
        }
    }

    /// Evaluate position `B(t)` for `t in [0, 1]`.
    #[inline]
    pub fn eval(self, t: f64) -> Point2 {
        match self {
            Self::Line(a, b) => a.lerp(b, t),
            Self::Quad(q) => q.eval(t),
            Self::Cubic(c) => c.eval(t),
        }
    }

    /// Unit tangent vector at `t in [0, 1]`.
    #[inline]
    pub fn tangent_at(self, t: f64) -> Option<Point2> {
        match self {
            Self::Line(a, b) => (b - a).normalize(),
            Self::Quad(q) => q.tangent(t),
            Self::Cubic(c) => exact_cubic_tangent(&c, t),
        }
    }

    /// Unit tangent at segment start (`t = 0`).
    #[inline]
    pub fn start_tangent(self) -> Option<Point2> {
        self.tangent_at(0.0)
    }

    /// Unit tangent at segment end (`t = 1`).
    #[inline]
    pub fn end_tangent(self) -> Option<Point2> {
        self.tangent_at(1.0)
    }

    /// Exact Gauss-Legendre arc length of this segment over `[0, 1]`.
    #[inline]
    pub fn arc_length(self) -> f64 {
        match self {
            Self::Line(a, b) => a.distance(b),
            Self::Quad(q) => gl16_quad_arc_length(&q, 0.0, 1.0),
            Self::Cubic(c) => gl16_cubic_arc_length(&c, 0.0, 1.0),
        }
    }

    /// Exact Gauss-Legendre arc length over `[0, t]`.
    #[inline]
    pub fn arc_length_to(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Line(a, b) => a.distance(b) * t,
            Self::Quad(q) => gl16_quad_arc_length(&q, 0.0, t),
            Self::Cubic(c) => gl16_cubic_arc_length(&c, 0.0, t),
        }
    }

    /// Exact sub-segment over `[t0, t1]` preserving analytical degree.
    #[inline]
    pub fn subsegment(self, t0: f64, t1: f64) -> Self {
        let a = t0.clamp(0.0, 1.0);
        let b = t1.clamp(0.0, 1.0);
        match self {
            Self::Line(p0, p1) => Self::Line(p0.lerp(p1, a), p0.lerp(p1, b)),
            Self::Quad(q) => Self::Quad(q.subsegment(a, b)),
            Self::Cubic(c) => Self::Cubic(c.subsegment(a, b)),
        }
    }

    /// Returns `true` if all control points coincide within `1e-10`.
    #[inline]
    pub fn is_degenerate(self) -> bool {
        match self {
            Self::Line(a, b) => a.distance_sq(b) <= 1e-20,
            Self::Quad(q) => q.p0.distance_sq(q.p2) <= 1e-20 && q.p0.distance_sq(q.p1) <= 1e-20,
            Self::Cubic(c) => {
                c.p0.distance_sq(c.p3) <= 1e-20
                    && c.p0.distance_sq(c.p1) <= 1e-20
                    && c.p0.distance_sq(c.p2) <= 1e-20
            }
        }
    }

    /// Append this segment verb to `out` assuming cursor is already at `self.start()`.
    #[inline]
    pub fn push_to_path(self, out: &mut VectorPath) {
        match self {
            Self::Line(_, b) => {
                out.line_to(b.x, b.y);
            }
            Self::Quad(q) => {
                out.quad_to(q.p1.x, q.p1.y, q.p2.x, q.p2.y);
            }
            Self::Cubic(c) => {
                out.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
            }
        }
    }
}

/// Contiguous sequence of analytical [`PathSegment`]s forming one open or closed subpath.
#[derive(Debug, Clone, PartialEq)]
pub struct PathSubpath {
    pub origin: Point2,
    pub segments: Vec<PathSegment>,
    pub closed: bool,
}

impl PathSubpath {
    /// Return a reversed copy of this subpath (preserving all analytical curves).
    pub fn reversed(&self) -> Self {
        let segments: Vec<PathSegment> = self.segments.iter().rev().map(|s| s.reverse()).collect();
        let origin = segments.first().map_or(self.origin, |s| s.start());
        Self {
            origin,
            segments,
            closed: self.closed,
        }
    }

    /// Adaptively flatten this subpath into a sequence of points with chord error `<= tol`.
    pub fn flatten(&self, tol: f64) -> Vec<Point2> {
        let t = sanitize_tol(tol);
        let mut pts = Vec::new();
        for &seg in &self.segments {
            if pts.is_empty() {
                pts.push(seg.start());
            }
            match seg {
                PathSegment::Line(_, b) => pts.push(b),
                PathSegment::Quad(q) => {
                    let sub = q.flatten_adaptive(t);
                    pts.extend(sub.into_iter().skip(1));
                }
                PathSegment::Cubic(c) => {
                    let sub = c.flatten_adaptive(t);
                    pts.extend(sub.into_iter().skip(1));
                }
            }
        }
        pts
    }
}

/// Parse a [`VectorPath`] into structured analytical [`PathSubpath`]s.
pub fn extract_subpaths(path: &VectorPath) -> Vec<PathSubpath> {
    let mut subpaths = Vec::new();
    let mut current: Option<PathSubpath> = None;
    let mut cursor = Point2::ZERO;

    let flush = |cur: &mut Option<PathSubpath>, out: &mut Vec<PathSubpath>| {
        if let Some(sp) = cur.take()
            && !sp.segments.is_empty()
        {
            out.push(sp);
        }
    };

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                flush(&mut current, &mut subpaths);
                let p = Point2::new(x, y);
                if p.is_finite() {
                    cursor = p;
                    current = Some(PathSubpath {
                        origin: p,
                        segments: Vec::new(),
                        closed: false,
                    });
                }
            }
            PathVerb::LineTo { x, y } => {
                let p = Point2::new(x, y);
                if !p.is_finite() {
                    continue;
                }
                let sp = current.get_or_insert_with(|| PathSubpath {
                    origin: cursor,
                    segments: Vec::new(),
                    closed: false,
                });
                sp.segments.push(PathSegment::Line(cursor, p));
                cursor = p;
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let p1 = Point2::new(x1, y1);
                let p2 = Point2::new(x, y);
                if !p1.is_finite() || !p2.is_finite() {
                    continue;
                }
                let sp = current.get_or_insert_with(|| PathSubpath {
                    origin: cursor,
                    segments: Vec::new(),
                    closed: false,
                });
                sp.segments
                    .push(PathSegment::Quad(QuadBezier::new(cursor, p1, p2)));
                cursor = p2;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let p1 = Point2::new(x1, y1);
                let p2 = Point2::new(x2, y2);
                let p3 = Point2::new(x, y);
                if !p1.is_finite() || !p2.is_finite() || !p3.is_finite() {
                    continue;
                }
                let sp = current.get_or_insert_with(|| PathSubpath {
                    origin: cursor,
                    segments: Vec::new(),
                    closed: false,
                });
                sp.segments
                    .push(PathSegment::Cubic(CubicBezier::new(cursor, p1, p2, p3)));
                cursor = p3;
            }
            PathVerb::Close => {
                if let Some(mut sp) = current.take() {
                    if cursor.distance(sp.origin) > 1e-10 {
                        sp.segments.push(PathSegment::Line(cursor, sp.origin));
                    }
                    sp.closed = true;
                    cursor = sp.origin;
                    if !sp.segments.is_empty() {
                        subpaths.push(sp);
                    }
                }
            }
        }
    }

    flush(&mut current, &mut subpaths);
    subpaths
}

/// Serialize a slice of [`PathSubpath`]s back into a [`VectorPath`].
pub fn subpaths_to_vector_path(subpaths: &[PathSubpath]) -> VectorPath {
    let mut path = VectorPath::new();
    for sp in subpaths {
        if sp.segments.is_empty() {
            continue;
        }
        let first = sp.segments[0].start();
        path.move_to(first.x, first.y);
        for &seg in &sp.segments {
            seg.push_to_path(&mut path);
        }
        if sp.closed {
            path.close();
        }
    }
    path
}

// ============================================================================
// Analytical Circular Arc Cubics, Caps & Corner Joins
// ============================================================================

/// Construct an analytical circular arc from `start_angle` sweeping by `sweep_angle` (radians)
/// around `center` with `radius`, split into `<= 90°` cubic Beziers using the exact optimal
/// tangent handle factor `(4/3) * tan(delta / 4)`.
pub fn circular_arc_cubics(
    center: Point2,
    radius: f64,
    start_angle: f64,
    sweep_angle: f64,
) -> Vec<CubicBezier> {
    if radius <= 1e-12
        || sweep_angle.abs() <= 1e-9
        || !radius.is_finite()
        || !sweep_angle.is_finite()
    {
        return Vec::new();
    }
    let clamped = sweep_angle.clamp(-TAU, TAU);
    let count = ((clamped.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = clamped / (count as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan() * radius;

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let a0 = start_angle + (i as f64) * delta;
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let p0 = Point2::new(center.x + radius * c0, center.y + radius * s0);
        let p3 = Point2::new(center.x + radius * c1, center.y + radius * s1);
        let t0 = Point2::new(-s0, c0);
        let t1 = Point2::new(-s1, c1);
        let p1 = p0 + t0 * alpha;
        let p2 = p3 - t1 * alpha;
        out.push(CubicBezier::new(p0, p1, p2, p3));
    }
    out
}

/// Append an analytical join (`Miter`, `Round`, `Bevel`) connecting incoming offset endpoint
/// `corner + n_in * r` to outgoing offset start `corner + n_out * r` along the left offset side.
fn append_analytical_join(
    corner: Point2,
    n_in: Point2,
    n_out: Point2,
    radius: f64,
    join: LineJoin,
    miter_limit: f64,
    out: &mut VectorPath,
) {
    let p_in = corner + n_in * radius;
    let p_out = corner + n_out * radius;
    if p_in.distance(p_out) <= 1e-9 {
        return;
    }

    // Left offset side is convex (outer) when `n_in × n_out < 0` (turning clockwise / right).
    let cross = n_in.cross(n_out);
    let dot = n_in.dot(n_out).clamp(-1.0, 1.0);

    if cross >= -1e-6 {
        // Concave (inner) side: connect cleanly through corner bevel chord so untangler/NonZero
        // produces a crisp inner corner without spikes.
        out.line_to(p_out.x, p_out.y);
        return;
    }

    match join {
        LineJoin::Bevel => {
            out.line_to(p_out.x, p_out.y);
        }
        LineJoin::Miter => {
            let half_cos = (0.5 * (1.0 + dot)).max(0.0).sqrt();
            if half_cos > 1e-6
                && (1.0 / half_cos) <= miter_limit.max(1.0)
                && let Some(bis) = (n_in + n_out).normalize()
            {
                let miter_pt = corner + bis * (radius / half_cos);
                out.line_to(miter_pt.x, miter_pt.y);
            }
            out.line_to(p_out.x, p_out.y);
        }
        LineJoin::Round => {
            let start_ang = n_in.y.atan2(n_in.x);
            let angle = dot.acos();
            // Outer join on left side sweeps clockwise (`-angle`).
            let cubics = circular_arc_cubics(corner, radius, start_ang, -angle);
            if cubics.is_empty() {
                out.line_to(p_out.x, p_out.y);
            } else {
                for c in cubics {
                    out.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
                }
            }
        }
    }
}

/// Append an analytical end cap (`Butt`, `Round`, `Square`) from `center + n * r` around `+tangent`
/// to `center - n * r`.
fn append_analytical_cap(
    center: Point2,
    tangent: Point2,
    radius: f64,
    cap: LineCap,
    out: &mut VectorPath,
) {
    let n = tangent.perp();
    let p_right = center - n * radius;

    match cap {
        LineCap::Butt => {
            out.line_to(p_right.x, p_right.y);
        }
        LineCap::Square => {
            let ext_l = center + n * radius + tangent * radius;
            let ext_r = center - n * radius + tangent * radius;
            out.line_to(ext_l.x, ext_l.y)
                .line_to(ext_r.x, ext_r.y)
                .line_to(p_right.x, p_right.y);
        }
        LineCap::Round => {
            let start_ang = n.y.atan2(n.x);
            // Sweep clockwise by -PI from +N through +T to -N.
            let cubics = circular_arc_cubics(center, radius, start_ang, -PI);
            for c in cubics {
                out.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
            }
        }
    }
}

/// Offset a single [`PathSegment`] along its left normal by `+radius` and return `(pieces, start_normal, end_normal, diag)`.
fn offset_segment_left(
    seg: PathSegment,
    radius: f64,
    cfg: &CubicOffsetConfig,
) -> Option<(Vec<PathSegment>, Point2, Point2, OffsetDiagnostics)> {
    let t0 = seg.start_tangent()?;
    let t1 = seg.end_tangent()?;
    let n0 = t0.perp();
    let n1 = t1.perp();

    match seg {
        PathSegment::Line(a, b) => {
            let diag = OffsetDiagnostics {
                pieces_emitted: 1,
                ..OffsetDiagnostics::default()
            };
            Some((
                vec![PathSegment::Line(a + n0 * radius, b + n1 * radius)],
                n0,
                n1,
                diag,
            ))
        }
        PathSegment::Quad(q) => {
            let res = offset_quad_pro(&q, radius, cfg);
            let pieces: Vec<PathSegment> = res.cubics.into_iter().map(PathSegment::Cubic).collect();
            if pieces.is_empty() {
                None
            } else {
                Some((pieces, n0, n1, res.diagnostics))
            }
        }
        PathSegment::Cubic(c) => {
            let res = offset_cubic_pro(&c, radius, cfg);
            let pieces: Vec<PathSegment> = res.cubics.into_iter().map(PathSegment::Cubic).collect();
            if pieces.is_empty() {
                None
            } else {
                Some((pieces, n0, n1, res.diagnostics))
            }
        }
    }
}

/// Bundled parameters for analytical subpath outline expansion.
#[derive(Debug, Clone, Copy)]
struct AnalyticalStrokeParams {
    radius: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    offset_cfg: CubicOffsetConfig,
}

/// Trace one closed side loop of a closed subpath offset to the left by `+params.radius`, emitting
/// analytical corner joins between consecutive offset segments.
fn trace_closed_offset_side(
    subpath: &PathSubpath,
    params: &AnalyticalStrokeParams,
    out: &mut VectorPath,
    total_diag: &mut OffsetDiagnostics,
) {
    let mut pieces_list = Vec::with_capacity(subpath.segments.len());
    for &seg in &subpath.segments {
        if let Some((pieces, n0, n1, diag)) =
            offset_segment_left(seg, params.radius, &params.offset_cfg)
        {
            total_diag.merge(&diag);
            pieces_list.push((seg.start(), seg.end(), pieces, n0, n1));
        }
    }
    if pieces_list.is_empty() {
        return;
    }

    let first_pt = pieces_list[0].2[0].start();
    out.move_to(first_pt.x, first_pt.y);

    let m = pieces_list.len();
    for i in 0..m {
        let (_, corner_end, ref pieces, _, n_end) = pieces_list[i];
        for &p in pieces {
            p.push_to_path(out);
        }
        let next = &pieces_list[(i + 1) % m];
        append_analytical_join(
            corner_end,
            n_end,
            next.3,
            params.radius,
            params.join,
            params.miter_limit,
            out,
        );
    }
    out.close();
}

/// Expand one open or closed [`PathSubpath`] into an analytical closed stroke outline using
/// [`offset_cubic_pro`] + exact caps & joins.
fn stroke_subpath_analytical(
    subpath: &PathSubpath,
    params: &AnalyticalStrokeParams,
    out: &mut VectorPath,
    total_diag: &mut OffsetDiagnostics,
) {
    let radius = params.radius;
    let cap = params.cap;
    let join = params.join;
    let miter_limit = params.miter_limit;
    let offset_cfg = &params.offset_cfg;
    if subpath.segments.is_empty() || radius <= 1e-9 {
        return;
    }

    if subpath.closed {
        // Left side of forward subpath + left side of reversed subpath (= right side of forward).
        trace_closed_offset_side(subpath, params, out, total_diag);
        let rev = subpath.reversed();
        trace_closed_offset_side(&rev, params, out, total_diag);
        return;
    }

    // Open subpath: forward left side -> end cap -> reversed left side (= right side) -> start cap.
    let mut fwd_pieces = Vec::with_capacity(subpath.segments.len());
    for &seg in &subpath.segments {
        if let Some((pieces, n0, n1, diag)) = offset_segment_left(seg, radius, offset_cfg) {
            total_diag.merge(&diag);
            fwd_pieces.push((seg, pieces, n0, n1));
        }
    }
    if fwd_pieces.is_empty() {
        return;
    }

    let rev_sp = subpath.reversed();
    let mut rev_pieces = Vec::with_capacity(rev_sp.segments.len());
    for &seg in &rev_sp.segments {
        if let Some((pieces, n0, n1, diag)) = offset_segment_left(seg, radius, offset_cfg) {
            total_diag.merge(&diag);
            rev_pieces.push((seg, pieces, n0, n1));
        }
    }
    if rev_pieces.is_empty() {
        return;
    }

    let start_pt = fwd_pieces[0].1[0].start();
    out.move_to(start_pt.x, start_pt.y);

    // Forward left side.
    for i in 0..fwd_pieces.len() {
        let (seg, ref pieces, _, n_end) = fwd_pieces[i];
        for &p in pieces {
            p.push_to_path(out);
        }
        if i + 1 < fwd_pieces.len() {
            append_analytical_join(
                seg.end(),
                n_end,
                fwd_pieces[i + 1].2,
                radius,
                join,
                miter_limit,
                out,
            );
        }
    }

    // End cap.
    let last_seg = fwd_pieces[fwd_pieces.len() - 1].0;
    let end_tan = last_seg.end_tangent().unwrap_or(Point2::new(1.0, 0.0));
    append_analytical_cap(last_seg.end(), end_tan, radius, cap, out);

    // Backward right side (= left side of reversed subpath).
    for i in 0..rev_pieces.len() {
        let (seg, ref pieces, _, n_end) = rev_pieces[i];
        for &p in pieces {
            p.push_to_path(out);
        }
        if i + 1 < rev_pieces.len() {
            append_analytical_join(
                seg.end(),
                n_end,
                rev_pieces[i + 1].2,
                radius,
                join,
                miter_limit,
                out,
            );
        }
    }

    // Start cap (around reversed end tangent = `-start_tan`).
    let first_rev_last = rev_pieces[rev_pieces.len() - 1].0;
    let start_rev_tan = first_rev_last
        .end_tangent()
        .unwrap_or(Point2::new(-1.0, 0.0));
    append_analytical_cap(first_rev_last.end(), start_rev_tan, radius, cap, out);
    out.close();
}

// ============================================================================
// Unified High-Level Engine: VectorStrokeProEngine
// ============================================================================

/// Precision analytical stroking, calligraphic brush, arc-length dashing, pattern-along-path,
/// and topology cleanup engine (`stroke_pro`).
#[derive(Debug, Clone)]
pub struct VectorStrokeProEngine {
    pub config: StrokeProConfig,
}

impl Default for VectorStrokeProEngine {
    fn default() -> Self {
        Self::new(StrokeProConfig::default())
    }
}

impl VectorStrokeProEngine {
    /// Create a new [`VectorStrokeProEngine`] with the provided [`StrokeProConfig`].
    pub fn new(config: StrokeProConfig) -> Self {
        Self { config }
    }

    /// Execute the complete configured stroke pipeline on `path`:
    /// 1. Optional pattern-along-path generation (`config.pattern_along_path`)
    /// 2. Optional exact Gauss-Legendre arc-length dashing (`config.dash_array`)
    /// 3. Stroke outline expansion via:
    ///    - Calligraphic nib + pressure profile, OR
    ///    - Calligraphic nib alone, OR
    ///    - Variable-width pressure profile, OR
    ///    - Analytical Tiller-Hanson / G1-Hermite cubic Bezier offsetting + caps & joins
    /// 4. Topology cleaning (zero-length pruning, tangent merging, optional self-intersection
    ///    untangling for `NonZero` ↔ `EvenOdd`, and contour winding normalization).
    pub fn stroke_path(&self, path: &VectorPath) -> StrokeProOutput {
        let initial_subpaths = extract_subpaths(path);
        let mut stats = StrokeProStats {
            input_subpaths: initial_subpaths.len(),
            input_segments: initial_subpaths.iter().map(|s| s.segments.len()).sum(),
            ..StrokeProStats::default()
        };

        if path.is_empty() {
            return StrokeProOutput {
                outline: VectorPath::new(),
                fill_rule: self.config.output_fill_rule,
                contours: MultiPolygon2D::new(),
                stats,
            };
        }

        // Stage 1: Pattern-along-path preprocessing (if configured).
        let mut working_path = if let Some(ref pat_cfg) = self.config.pattern_along_path {
            let pat_res = generate_pattern_along_path(path, pat_cfg);
            stats.pattern_stamps = pat_res.stamp_count;
            pat_res.path
        } else {
            path.clone()
        };

        // Stage 2: Exact arc-length dashing (if configured).
        if !self.config.dash_array.is_empty() {
            let dash_cfg = ArcDashConfig {
                dash_array: self.config.dash_array.clone(),
                dash_offset: self.config.dash_offset,
                mode: self.config.dash_mode,
                ..ArcDashConfig::default()
            };
            let dash_res = dash_path_pro(&working_path, &dash_cfg);
            stats.dash_segments = dash_res.dash_count;
            working_path = dash_res.path;
        }

        // Stage 3: Calligraphic / Variable-Width / Uniform Analytical Outline Synthesis.
        if let Some(nib) = self.config.calligraphic_nib {
            let brush_cfg = CalligraphicBrushConfig {
                tolerance: sanitize_tol(self.config.tolerance),
                join: self.config.join,
                miter_limit: self.config.miter_limit,
                clean_self_intersections: self.config.untangle_self_intersections,
                ..CalligraphicBrushConfig::calligraphic(self.config.tolerance)
            };
            let res = if !self.config.variable_width_profile.is_empty() {
                let profile = WidthProfile::new(
                    &self.config.variable_width_profile,
                    WidthInterpolation::MonotoneCubic,
                );
                stroke_calligraphic_with_pressure_path(&working_path, &nib, &profile, &brush_cfg)
            } else {
                stroke_calligraphic_path(&working_path, &nib, &brush_cfg)
            };
            return self.finalize_brush_output(res, stats);
        }

        if !self.config.variable_width_profile.is_empty() {
            let profile = WidthProfile::new(
                &self.config.variable_width_profile,
                WidthInterpolation::MonotoneCubic,
            );
            let brush_cfg = CalligraphicBrushConfig {
                tolerance: sanitize_tol(self.config.tolerance),
                join: self.config.join,
                miter_limit: self.config.miter_limit,
                clean_self_intersections: self.config.untangle_self_intersections,
                ..CalligraphicBrushConfig::stylus_ink(self.config.tolerance)
            };
            let res = stroke_variable_width_path(&working_path, &profile, &brush_cfg);
            return self.finalize_brush_output(res, stats);
        }

        // Uniform analytical stroke expansion via `cubic_offset`.
        let half_w = 0.5 * self.config.width.max(0.0);
        if half_w <= 1e-9 {
            return StrokeProOutput {
                outline: VectorPath::new(),
                fill_rule: self.config.output_fill_rule,
                contours: MultiPolygon2D::new(),
                stats,
            };
        }

        let offset_cfg = CubicOffsetConfig {
            tolerance: sanitize_tol(self.config.tolerance),
            trim_cusp_loops: self.config.trim_offset_loops,
            ..CubicOffsetConfig::default()
        };

        let stroke_params = AnalyticalStrokeParams {
            radius: half_w,
            cap: self.config.cap,
            join: self.config.join,
            miter_limit: self.config.miter_limit,
            offset_cfg,
        };

        let mut raw_outline = VectorPath::new();
        let mut total_diag = OffsetDiagnostics::default();
        for sp in &extract_subpaths(&working_path) {
            stroke_subpath_analytical(sp, &stroke_params, &mut raw_outline, &mut total_diag);
        }

        stats.offset_cubics = total_diag.pieces_emitted;
        stats.curvature_splits = total_diag.curvature_splits;
        stats.cusp_loops_trimmed = total_diag.cusp_loops_trimmed;
        stats.max_offset_hausdorff_err = total_diag.max_hausdorff_err;

        // Stage 4: Topology cleanup, optional untangling, and winding normalization.
        let topo_cfg = TopologySimplifyConfig {
            min_segment_length: self.config.min_segment_length,
            collinear_tolerance: self.config.simplify_tolerance,
            cocircular_tolerance: sanitize_tol(self.config.tolerance),
            flatten_tolerance: sanitize_tol(self.config.tolerance),
            merge_tangent_segments: true,
            untangle_self_intersections: self.config.untangle_self_intersections,
            refit_curves: false,
            winding_convention: self.config.winding_convention,
            ..TopologySimplifyConfig::default()
        };

        if self.config.untangle_self_intersections || self.config.normalize_winding {
            let cleaned = clean_and_simplify_path(&raw_outline, FillRule::NonZero, &topo_cfg);
            stats.zero_length_removed = cleaned.stats.zero_length_removed;
            stats.tangent_merges = cleaned.stats.colinear_merges + cleaned.stats.cocircular_merges;
            stats.self_intersections_resolved = cleaned.stats.self_intersections_found;
            stats.output_contours = cleaned.stats.contours_output;
            let fill_rule = if self.config.untangle_self_intersections {
                self.config.output_fill_rule
            } else {
                FillRule::NonZero
            };
            StrokeProOutput {
                outline: cleaned.path,
                fill_rule,
                contours: cleaned.polygons,
                stats,
            }
        } else {
            stats.output_contours = extract_subpaths(&raw_outline).len();
            StrokeProOutput {
                outline: raw_outline,
                fill_rule: FillRule::NonZero,
                contours: MultiPolygon2D::new(),
                stats,
            }
        }
    }

    fn finalize_brush_output(
        &self,
        res: CalligraphicOutlineResult,
        mut stats: StrokeProStats,
    ) -> StrokeProOutput {
        stats.offset_cubics = res.bezier_segments;
        stats.output_contours = res.contours.ring_count();
        StrokeProOutput {
            outline: res.outline,
            fill_rule: if self.config.untangle_self_intersections {
                self.config.output_fill_rule
            } else {
                FillRule::NonZero
            },
            contours: res.contours,
            stats,
        }
    }

    /// Compute an analytical parallel offset path at signed distance `distance` (`+` left, `-` right).
    pub fn offset_path_analytical(
        &self,
        path: &VectorPath,
        distance: f64,
    ) -> (VectorPath, OffsetDiagnostics) {
        let cfg = CubicOffsetConfig {
            tolerance: sanitize_tol(self.config.tolerance),
            trim_cusp_loops: self.config.trim_offset_loops,
            ..CubicOffsetConfig::default()
        };
        let mut out_subs = Vec::new();
        let mut total_diag = OffsetDiagnostics::default();

        for sp in &extract_subpaths(path) {
            let (segs, diag) = offset_subpath_pro(sp, distance, &cfg);
            total_diag.merge(&diag);
            if let Some(&first) = segs.first() {
                out_subs.push(PathSubpath {
                    origin: first.start(),
                    segments: segs,
                    closed: sp.closed,
                });
            }
        }
        (subpaths_to_vector_path(&out_subs), total_diag)
    }

    /// Convenience helper: stroke `path` with an explicit variable-width pressure sample slice.
    pub fn stroke_variable_width(
        &self,
        path: &VectorPath,
        samples: &[VariableWidthSample],
    ) -> StrokeProOutput {
        let mut cfg = self.config.clone();
        cfg.calligraphic_nib = None;
        cfg.variable_width_profile = samples.to_vec();
        Self::new(cfg).stroke_path(path)
    }

    /// Convenience helper: stroke `path` with an explicit [`CalligraphicNib`].
    pub fn stroke_calligraphic(&self, path: &VectorPath, nib: &CalligraphicNib) -> StrokeProOutput {
        let mut cfg = self.config.clone();
        cfg.calligraphic_nib = Some(*nib);
        cfg.variable_width_profile.clear();
        Self::new(cfg).stroke_path(path)
    }

    /// Convenience helper: stroke `path` with a [`CalligraphicNib`] modulated by stylus pressure.
    pub fn stroke_calligraphic_with_pressure(
        &self,
        path: &VectorPath,
        nib: &CalligraphicNib,
        samples: &[VariableWidthSample],
    ) -> StrokeProOutput {
        let mut cfg = self.config.clone();
        cfg.calligraphic_nib = Some(*nib);
        cfg.variable_width_profile = samples.to_vec();
        Self::new(cfg).stroke_path(path)
    }

    /// Convenience helper: dash `path` using this engine's configured dash parameters.
    pub fn dash_path(&self, path: &VectorPath) -> DashResult {
        let cfg = ArcDashConfig {
            dash_array: self.config.dash_array.clone(),
            dash_offset: self.config.dash_offset,
            mode: self.config.dash_mode,
            ..ArcDashConfig::default()
        };
        dash_path_pro(path, &cfg)
    }

    /// Convenience helper: apply a repeating vector pattern along `path`.
    pub fn pattern_along_path(
        &self,
        path: &VectorPath,
        pattern: &PatternAlongPathConfig,
    ) -> PatternResult {
        generate_pattern_along_path(path, pattern)
    }

    /// Convenience helper: clean, simplify, untangle, and normalize `path` under `input_rule`.
    pub fn clean_and_untangle(
        &self,
        path: &VectorPath,
        input_rule: FillRule,
    ) -> TopologyCleanResult {
        let cfg = TopologySimplifyConfig {
            min_segment_length: self.config.min_segment_length,
            collinear_tolerance: self.config.simplify_tolerance,
            cocircular_tolerance: sanitize_tol(self.config.tolerance),
            flatten_tolerance: sanitize_tol(self.config.tolerance),
            untangle_self_intersections: true,
            winding_convention: self.config.winding_convention,
            ..TopologySimplifyConfig::default()
        };
        clean_and_simplify_path(path, input_rule, &cfg)
    }

    /// Convenience helper: convert a `NonZero` path into a simple non-overlapping `EvenOdd` path.
    pub fn convert_nonzero_to_evenodd(&self, path: &VectorPath) -> TopologyCleanResult {
        convert_nonzero_to_evenodd(path, self.config.tolerance)
    }
}

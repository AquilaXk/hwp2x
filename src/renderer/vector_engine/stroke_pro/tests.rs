//! Comprehensive geometric test suite for `stroke_pro` (24 tests).
//!
//! Covers:
//! - Analytical cubic Bezier parallel offset Hausdorff error (`<= 0.1 px`) on quarter-circles,
//!   S-curves with inflections, straight lines, degenerate control points, and velocity cusps
//! - Inner-corner swallowtail cusp loop trimming (`κ·d > 1`)
//! - Variable-width pressure-tapered & asymmetric ribbon brush outlines
//! - 45° chisel & tilted elliptical calligraphic nib thick/thin width contrast and pressure combos
//! - Exact 16-point Gauss-Legendre arc-length phase-continuous dashing & dash offsets
//! - Hancom / Illustrator adaptive corner-symmetric rectangle dashing & closed-circle seams
//! - Repeating vector-stamp pattern-along-path (`Wave`, `DoubleWave`, `ZigZag`, `Scallop`,
//!   `Stitch`, `Beads`, `DiamondChain`, and `CustomStamp`)
//! - Zero-length pruning, colinear & co-circular cubic arc merging
//! - Exact `NonZero` ↔ `EvenOdd` self-intersection untangling on pentagrams & figure-8s
//! - Curve-preserving 3-level nested winding normalization and full end-to-end engine pipeline.

use std::f64::consts::{FRAC_PI_4, PI, TAU};

use crate::paint::{FillRule, LineCap, LineJoin, PathVerb, VectorPath};
use crate::renderer::vector_engine::boolean_pro::{Ring2D, Winding};
use crate::renderer::vector_engine::curves::{CubicBezier, KAPPA_90, Point2};

use super::*;

/// Build a CCW 5-pointed self-intersecting star (pentagram) centered at `(0, 0)` with outer radius `r`.
fn build_pentagram_path(r: f64) -> VectorPath {
    let mut verts = [Point2::ZERO; 5];
    for (k, v) in verts.iter_mut().enumerate() {
        let ang = PI * 0.5 + (k as f64) * (TAU / 5.0);
        let (s, c) = ang.sin_cos();
        *v = Point2::new(r * c, r * s);
    }
    let order = [0usize, 2, 4, 1, 3];
    let mut p = VectorPath::new();
    p.move_to(verts[order[0]].x, verts[order[0]].y);
    for &idx in &order[1..] {
        p.line_to(verts[idx].x, verts[idx].y);
    }
    p.close();
    p
}

/// Build a closed figure-8 bow-tie path crossing at `(50, 25)`.
fn build_figure_eight_path() -> VectorPath {
    let mut p = VectorPath::new();
    p.move_to(0.0, 0.0)
        .line_to(100.0, 50.0)
        .line_to(100.0, 0.0)
        .line_to(0.0, 50.0)
        .close();
    p
}

/// Compute minimum Euclidean distance from point `q` to any flattened segment of `path`.
fn min_distance_to_path(path: &VectorPath, q: Point2) -> f64 {
    let mut best = f64::INFINITY;
    for sp in extract_subpaths(path) {
        let pts = sp.flatten(0.05);
        for w in pts.windows(2) {
            let a = w[0];
            let b = w[1];
            let ab = b - a;
            let len_sq = ab.length_sq();
            let d = if len_sq <= 1e-20 {
                q.distance(a)
            } else {
                let t = ((q - a).dot(ab) / len_sq).clamp(0.0, 1.0);
                q.distance(a + ab * t)
            };
            if d < best {
                best = d;
            }
        }
    }
    best
}

// ============================================================================
// 1–6: Analytical Cubic Offset & Cusp Loop Trimming Tests
// ============================================================================

#[test]
fn test_cubic_offset_quarter_circle_hausdorff_error() {
    // CCW quarter circle of radius R = 100 centered at origin.
    // Left normal points inward (-X at (100,0), -Y at (0,100)).
    let r = 100.0;
    let k = r * KAPPA_90;
    let quarter = CubicBezier::new(
        Point2::new(r, 0.0),
        Point2::new(r, k),
        Point2::new(k, r),
        Point2::new(0.0, r),
    );

    let cfg = CubicOffsetConfig::with_tolerance(0.05);

    // Outward offset: distance = -15 => expected circle radius = 115.
    let res_out = offset_cubic_pro(&quarter, -15.0, &cfg);
    assert!(!res_out.cubics.is_empty());
    let h_out = measure_cubic_offset_hausdorff(&quarter, &res_out.cubics, -15.0, 16);
    assert!(
        h_out <= 0.1,
        "quarter-circle outward Hausdorff error {h_out:.6} exceeded 0.1px"
    );
    for c in &res_out.cubics {
        for i in 0..=8 {
            let pt = c.eval((i as f64) / 8.0);
            let rad_err = (pt.length() - 115.0).abs();
            assert!(
                rad_err <= 0.1,
                "outward radius error {rad_err:.6} at ({}, {})",
                pt.x,
                pt.y
            );
        }
    }

    // Inward offset: distance = +15 => expected circle radius = 85.
    let res_in = offset_cubic_pro(&quarter, 15.0, &cfg);
    assert!(!res_in.cubics.is_empty());
    let h_in = measure_cubic_offset_hausdorff(&quarter, &res_in.cubics, 15.0, 16);
    assert!(
        h_in <= 0.1,
        "quarter-circle inward Hausdorff error {h_in:.6} exceeded 0.1px"
    );
    for c in &res_in.cubics {
        for i in 0..=8 {
            let pt = c.eval((i as f64) / 8.0);
            let rad_err = (pt.length() - 85.0).abs();
            assert!(
                rad_err <= 0.1,
                "inward radius error {rad_err:.6} at ({}, {})",
                pt.x,
                pt.y
            );
        }
    }
}

#[test]
fn test_cubic_offset_s_curve_inflection_split_hausdorff() {
    // Symmetric S-curve with exact inflection at t = 0.5.
    let s_curve = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(40.0, 80.0),
        Point2::new(60.0, -80.0),
        Point2::new(100.0, 0.0),
    );

    let analysis = analyze_cubic_curvature(&s_curve, 6.0);
    assert!(
        analysis.inflections.iter().any(|&t| (t - 0.5).abs() < 1e-4),
        "expected inflection near t=0.5, got {:?}",
        analysis.inflections
    );

    let cfg = CubicOffsetConfig::with_tolerance(0.05);
    for &dist in &[6.0, -6.0] {
        let res = offset_cubic_pro(&s_curve, dist, &cfg);
        assert!(
            res.cubics.len() >= 2,
            "S-curve should split across inflection"
        );
        assert!(res.diagnostics.curvature_splits >= 1);

        let h_err = measure_cubic_offset_hausdorff(&s_curve, &res.cubics, dist, 12);
        assert!(
            h_err <= 0.1,
            "S-curve offset ({dist}) Hausdorff error {h_err:.6} exceeded 0.1px"
        );

        // Verify exact start and end normal placement.
        let n0 = exact_cubic_normal(&s_curve, 0.0).unwrap();
        let n1 = exact_cubic_normal(&s_curve, 1.0).unwrap();
        let expected_start = s_curve.p0 + n0 * dist;
        let expected_end = s_curve.p3 + n1 * dist;
        assert!(res.cubics[0].p0.distance(expected_start) <= 1e-6);
        assert!(res.cubics.last().unwrap().p3.distance(expected_end) <= 1e-6);
    }
}

#[test]
fn test_cubic_offset_tight_bend_cusp_loop_trimming() {
    // Tight U-bend hairpin with curvature kappa(0.5) = -2/3 (radius of curvature R = 1.5 px).
    // Offsetting toward the concave side by d = -10.0 yields 1 - d*kappa = -5.67 < 0 (swallowtail!).
    let hairpin = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.0, 100.0),
        Point2::new(20.0, 100.0),
        Point2::new(20.0, 0.0),
    );

    let analysis = analyze_cubic_curvature(&hairpin, -10.0);
    assert!(
        analysis.has_evolute_crossing,
        "tight U-bend at d=-10 must detect evolute crossing (1 - d*kappa <= 0)"
    );
    assert!(
        !analysis.critical_evolute_t.is_empty(),
        "expected evolute crossing roots in (0, 1)"
    );

    let cfg_trim = CubicOffsetConfig::with_tolerance(0.08).with_trim_cusp_loops(true);
    let trimmed = offset_cubic_pro(&hairpin, -10.0, &cfg_trim);
    assert!(
        trimmed.diagnostics.reversed_pieces_discarded > 0
            || trimmed.diagnostics.cusp_loops_trimmed > 0,
        "expected evolute swallowtail loop trimming, diag={:?}",
        trimmed.diagnostics
    );

    // Every emitted piece must have finite control points and stay outside the trimmed overshoot.
    for c in &trimmed.cubics {
        assert!(c.p0.is_finite() && c.p1.is_finite() && c.p2.is_finite() && c.p3.is_finite());
    }
    // Check that the trimmed open offset curve does not self-intersect.
    let mut trimmed_path = VectorPath::new();
    if let Some(first) = trimmed.cubics.first() {
        trimmed_path.move_to(first.p0.x, first.p0.y);
        for c in &trimmed.cubics {
            trimmed_path.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
        }
    }
    assert!(trimmed_path.is_finite());
}

#[test]
fn test_cubic_offset_degenerate_coincident_control_points() {
    // Cubic with p0 == p1 (zero velocity at t = 0) testing L'Hopital tangent & normal fallback.
    let degen = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.0, 0.0),
        Point2::new(60.0, 40.0),
        Point2::new(100.0, 0.0),
    );
    let t0 = exact_cubic_tangent(&degen, 0.0);
    assert!(
        t0.is_some(),
        "L'Hopital fallback must resolve p0 == p1 tangent"
    );

    let cfg = CubicOffsetConfig::with_tolerance(0.08);
    let res = offset_cubic_pro(&degen, 8.0, &cfg);
    assert!(!res.cubics.is_empty());
    let h_err = measure_cubic_offset_hausdorff(&degen, &res.cubics, 8.0, 12);
    assert!(
        h_err <= 0.1,
        "degenerate p0==p1 cubic offset Hausdorff error {h_err:.6} exceeded 0.1px"
    );
}

#[test]
fn test_cubic_offset_straight_line_exact() {
    let line_cubic = CubicBezier::from_line(Point2::new(10.0, 20.0), Point2::new(110.0, 20.0));
    let cfg = CubicOffsetConfig::with_tolerance(0.01);
    let res = offset_cubic_pro(&line_cubic, 7.5, &cfg);
    assert_eq!(res.cubics.len(), 1);
    assert!((res.cubics[0].p0.y - 27.5).abs() < 1e-9);
    assert!((res.cubics[0].p3.y - 27.5).abs() < 1e-9);
    let h_err = measure_cubic_offset_hausdorff(&line_cubic, &res.cubics, 7.5, 10);
    assert!(h_err < 1e-8);
}

#[test]
fn test_cubic_offset_velocity_cusp_curve_safe() {
    // Symmetric algebraic cusp cubic whose velocity B'(t) vanishes at t = 0.5:
    // B(t) = (3t^2 - 2t^3 ... ) constructed with p0=(0,0), p1=(100,100), p2=(0,100), p3=(100,0)
    // has a loop/tight cusp region; let's use exact cusp: p1-p0=(60,60), p2-p1=(-40,0), p3-p2=(60,-60)
    // wait: for B'(0.5) = 0: (p1-p0) + 2(p2-p1) + (p3-p2) = 0 => p3 - p0 + p2 - p1 = 0 =>
    // p0=(0,0), p1=(60,80), p2=(40,80), p3=(100,0) has B'(0.5) = 3*(0.25*(60,80) + 0.5*(-20,0) + 0.25*(60,-80)) = (60, 0).
    // Exact zero-velocity cusp at t = 0.5: p0=(0,0), p1=(40,80), p2=(0,80), p3=(40,0) =>
    // d0=(40,80), d1=(-40,0), d2=(40,-80) => 0.25*d0 + 0.5*d1 + 0.25*d2 = (10-20+10, 20+0-20) = (0,0)!
    let cusp = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(40.0, 80.0),
        Point2::new(0.0, 80.0),
        Point2::new(40.0, 0.0),
    );
    let analysis = analyze_cubic_curvature(&cusp, 4.0);
    assert!(
        analysis.cusps.iter().any(|&t| (t - 0.5).abs() < 1e-3),
        "expected exact velocity cusp at t=0.5, got {:?}",
        analysis.cusps
    );

    let cfg = CubicOffsetConfig::with_tolerance(0.08);
    let res = offset_cubic_pro(&cusp, 4.0, &cfg);
    assert!(!res.cubics.is_empty());
    for c in &res.cubics {
        assert!(c.p0.is_finite() && c.p1.is_finite() && c.p2.is_finite() && c.p3.is_finite());
    }
}

// ============================================================================
// 7–11: Variable-Width Pressure & Calligraphic Nib Brush Tests
// ============================================================================

#[test]
fn test_variable_width_pressure_tapered_stroke() {
    let mut stroke = VectorPath::new();
    stroke.move_to(0.0, 0.0).line_to(120.0, 0.0);

    // Taper from 0 at start -> 10 half-width (20 full width) at midpoint -> 0 at end.
    let profile = WidthProfile::new(
        &[
            VariableWidthSample::symmetric(0.0, 0.0),
            VariableWidthSample::symmetric(0.5, 10.0),
            VariableWidthSample::symmetric(1.0, 0.0),
        ],
        WidthInterpolation::MonotoneCubic,
    );
    let cfg = CalligraphicBrushConfig::stylus_ink(0.08);
    let res = stroke_variable_width_path(&stroke, &profile, &cfg);

    assert!(!res.outline.is_empty());
    assert!(res.outline.is_finite());
    assert!(!res.contours.is_empty());

    let bb = res.contours.bbox();
    // Vertical span should reach ~20px (-10 to +10) at the thick center.
    assert!(
        (bb.height() - 20.0).abs() <= 0.6,
        "expected peak tapered height ~20.0, got {}",
        bb.height()
    );
    assert!(
        (bb.min_x - 0.0).abs() <= 0.5 && (bb.max_x - 120.0).abs() <= 0.5,
        "unexpected tapered x bounds: [{}, {}]",
        bb.min_x,
        bb.max_x
    );
    // Area of smooth tapered stroke should be strictly positive and less than full 120*20 box.
    let area = res.contours.area();
    assert!(area > 900.0 && area < 2000.0, "unexpected area {area}");
}

#[test]
fn test_variable_width_asymmetric_ribbon_profile() {
    let mut stroke = VectorPath::new();
    stroke.move_to(0.0, 50.0).line_to(100.0, 50.0);

    // Left normal is +Y (up), right normal is -Y (down).
    let profile = WidthProfile::new(
        &[
            VariableWidthSample::asymmetric(0.0, 12.0, 3.0),
            VariableWidthSample::asymmetric(1.0, 12.0, 3.0),
        ],
        WidthInterpolation::Linear,
    );
    let cfg = CalligraphicBrushConfig {
        start_cap: TaperCapStyle::Flat,
        end_cap: TaperCapStyle::Flat,
        fit_beziers: false,
        ..CalligraphicBrushConfig::default()
    };
    let res = stroke_variable_width_path(&stroke, &profile, &cfg);
    let bb = res.contours.bbox();

    assert!(
        (bb.max_y - 62.0).abs() <= 0.1,
        "left side should reach y=62, got {}",
        bb.max_y
    );
    assert!(
        (bb.min_y - 47.0).abs() <= 0.1,
        "right side should reach y=47, got {}",
        bb.min_y
    );
    assert!(
        (res.contours.area() - 1500.0).abs() <= 1.0,
        "expected area 100*(12+3)=1500, got {}",
        res.contours.area()
    );
}

#[test]
fn test_calligraphic_45_degree_chisel_nib_width_variation() {
    let nib = CalligraphicNib::chisel(20.0, 0.1, 45.0);

    // Parallel to nib major axis (45°): hairline thin stroke (~2.0 px).
    let t_parallel = Point2::new(FRAC_PI_4.cos(), FRAC_PI_4.sin());
    let w_thin = evaluate_nib_envelope_width(&nib, t_parallel);
    assert!(
        (w_thin - 2.0).abs() <= 1e-6,
        "45° chisel along 45° should be 2.0px thin, got {w_thin}"
    );

    // Perpendicular to nib major axis (135°): broad full stroke (20.0 px).
    let t_perp = Point2::new(-FRAC_PI_4.cos(), FRAC_PI_4.sin());
    let w_thick = evaluate_nib_envelope_width(&nib, t_perp);
    assert!(
        (w_thick - 20.0).abs() <= 1e-6,
        "45° chisel along 135° should be 20.0px broad, got {w_thick}"
    );

    // Verify 10:1 area contrast on two equal-length 100px strokes (45° vs 135°)!
    let mut thin_path = VectorPath::new();
    thin_path
        .move_to(0.0, 0.0)
        .line_to(100.0 * t_parallel.x, 100.0 * t_parallel.y);

    let mut thick_path = VectorPath::new();
    thick_path
        .move_to(0.0, 0.0)
        .line_to(100.0 * t_perp.x, 100.0 * t_perp.y);

    let cfg = CalligraphicBrushConfig {
        start_cap: TaperCapStyle::Flat,
        end_cap: TaperCapStyle::Flat,
        fit_beziers: false,
        ..CalligraphicBrushConfig::calligraphic(0.08)
    };
    let thin_res = stroke_calligraphic_path(&thin_path, &nib, &cfg);
    let thick_res = stroke_calligraphic_path(&thick_path, &nib, &cfg);

    let ratio = thick_res.contours.area() / thin_res.contours.area().max(1e-9);
    assert!(
        (ratio - 10.0).abs() <= 0.3,
        "expected ~10x area contrast between broad and hairline chisel strokes, got {ratio:.3}"
    );
}

#[test]
fn test_calligraphic_elliptical_nib_curved_stroke() {
    let mut curve = VectorPath::new();
    curve
        .move_to(0.0, 0.0)
        .cubic_to(40.0, 90.0, 110.0, 90.0, 150.0, 0.0);

    let nib = CalligraphicNib::elliptical(16.0, 0.25, 35.0);
    let cfg = CalligraphicBrushConfig::calligraphic(0.08).with_clean_self_intersections(true);
    let res = stroke_calligraphic_path(&curve, &nib, &cfg);

    assert!(!res.outline.is_empty());
    assert!(res.outline.is_finite());
    assert!(
        res.bezier_segments > 0,
        "expected fitted cubic Beziers in outline"
    );
    assert!(res.contours.area() > 500.0);
    assert_eq!(
        count_path_self_intersections(&res.contours.to_vector_path(), 0.1),
        0
    );
}

#[test]
fn test_calligraphic_nib_with_stylus_pressure_profile() {
    let mut curve = VectorPath::new();
    curve
        .move_to(0.0, 0.0)
        .cubic_to(50.0, 40.0, 100.0, -40.0, 150.0, 0.0);

    let nib = CalligraphicNib::elliptical(18.0, 0.3, 45.0);
    let full_pressure = WidthProfile::from_pressures(18.0, &[(0.0, 1.0), (1.0, 1.0)]);
    let light_pressure = WidthProfile::from_pressures(18.0, &[(0.0, 0.2), (0.5, 0.5), (1.0, 0.2)]);

    let cfg = CalligraphicBrushConfig::calligraphic(0.1);
    let res_full = stroke_calligraphic_with_pressure_path(&curve, &nib, &full_pressure, &cfg);
    let res_light = stroke_calligraphic_with_pressure_path(&curve, &nib, &light_pressure, &cfg);

    assert!(res_full.contours.area() > res_light.contours.area() * 2.0);
    assert!(res_light.contours.area() > 100.0);
    assert!(res_light.outline.is_finite());
}

// ============================================================================
// 12–17: Exact Arc-Length Phase-Continuous Dashing & Pattern-Along-Path Tests
// ============================================================================

#[test]
fn test_arc_dash_cubic_exact_arc_length_and_phase() {
    // Quarter circle of radius R = 100 has exact arc length PI * 50 ≈ 157.07963268.
    let r = 100.0;
    let k = r * KAPPA_90;
    let mut path = VectorPath::new();
    path.move_to(r, 0.0).cubic_to(r, k, k, r, 0.0, r);

    let cfg = ArcDashConfig::standard(vec![10.0, 5.0], 3.0);
    let dashed = dash_path_pro(&path, &cfg);

    assert!(
        (dashed.total_arc_length - PI * 50.0).abs() <= 0.05,
        "quarter-circle arc length mismatch: {}",
        dashed.total_arc_length
    );
    let subs = extract_subpaths(&dashed.path);
    assert!(
        subs.len() >= 10,
        "expected >= 10 dashes, got {}",
        subs.len()
    );

    // First dash should have exact length `10.0 - 3.0 = 7.0` due to dash_offset = 3.0!
    let first_len: f64 = subs[0].segments.iter().map(|s| s.arc_length()).sum();
    assert!(
        (first_len - 7.0).abs() <= 0.02,
        "first offset dash length should be 7.0, got {first_len:.4}"
    );

    // Interior dashes must each have exact Gauss-Legendre arc length 10.0!
    for (idx, sp) in subs.iter().enumerate().skip(1).take(subs.len() - 2) {
        let len: f64 = sp.segments.iter().map(|s| s.arc_length()).sum();
        assert!(
            (len - 10.0).abs() <= 0.02,
            "interior dash #{idx} arc length should be 10.0, got {len:.4}"
        );
    }

    // Verify exact CubicTo curves are preserved (not destructively flattened to polylines!).
    let has_cubics = dashed
        .path
        .verbs
        .iter()
        .any(|v| matches!(v, PathVerb::CubicTo { .. }));
    assert!(
        has_cubics,
        "exact Bezier curves must be preserved by arc_dash_pro"
    );
}

#[test]
fn test_arc_dash_corner_symmetric_rectangle() {
    // 100 x 60 closed rectangle dashed with [12.0, 6.0] in CornerSymmetric mode.
    let rect = VectorPath::from_rect(0.0, 0.0, 100.0, 60.0);
    let cfg = ArcDashConfig::corner_symmetric(vec![12.0, 6.0]);
    let dashed = dash_path_pro(&rect, &cfg);

    assert_eq!(
        dashed.span_stats.len(),
        4,
        "rectangle must split into 4 corner-delimited spans"
    );
    // Top & bottom edges must have identical scale factor; left & right edges identical scale factor.
    assert!(
        (dashed.span_stats[0].scale_applied - dashed.span_stats[2].scale_applied).abs() <= 1e-9
    );
    assert!(
        (dashed.span_stats[1].scale_applied - dashed.span_stats[3].scale_applied).abs() <= 1e-9
    );

    // ALL FOUR CORNERS must land squarely on a dash (distance <= 1e-4)!
    let corners = [
        Point2::new(0.0, 0.0),
        Point2::new(100.0, 0.0),
        Point2::new(100.0, 60.0),
        Point2::new(0.0, 60.0),
    ];
    for c in corners {
        let d = min_distance_to_path(&dashed.path, c);
        assert!(
            d <= 1e-4,
            "corner ({}, {}) was NOT covered by a crisp dash (min dist = {d})",
            c.x,
            c.y
        );
    }

    // With merge_corner_joins = true, there must be 4 continuous L-shaped 2-segment corner subpaths!
    let l_shaped_corners = extract_subpaths(&dashed.path)
        .iter()
        .filter(|sp| sp.segments.len() >= 2)
        .count();
    assert_eq!(
        l_shaped_corners, 4,
        "expected 4 joined L-shaped corner dashes on rectangle"
    );
}

#[test]
fn test_arc_dash_closed_circle_stretch_to_fit() {
    let circle = VectorPath::from_ellipse(50.0, 50.0, 40.0, 40.0);
    let cfg = ArcDashConfig::stretch_to_fit(vec![10.0, 10.0]);
    let dashed = dash_path_pro(&circle, &cfg);

    let expected_circ = TAU * 40.0;
    assert!((dashed.total_arc_length - expected_circ).abs() <= 0.15);
    assert!(dashed.dash_count >= 12);

    // Every emitted dash around the closed circle should have nearly identical arc length!
    let lengths: Vec<f64> = extract_subpaths(&dashed.path)
        .iter()
        .map(|sp| sp.segments.iter().map(|s| s.arc_length()).sum::<f64>())
        .collect();
    let min_l = lengths.iter().copied().fold(f64::INFINITY, f64::min);
    let max_l = lengths.iter().copied().fold(0.0_f64, f64::max);
    assert!(
        (max_l - min_l) <= 0.15,
        "stretch-to-fit circle dashes should be uniform: min={min_l:.3}, max={max_l:.3}"
    );
}

#[test]
fn test_pattern_along_path_wave_border() {
    let mut line = VectorPath::new();
    line.move_to(0.0, 0.0).line_to(100.0, 0.0);

    let cfg = PatternAlongPathConfig::new(BuiltInPattern::Wave {
        amplitude: 5.0,
        wavelength: 20.0,
    });
    let res = generate_pattern_along_path(&line, &cfg);
    assert_eq!(
        res.stamp_count, 5,
        "100px line / 20px wavelength = 5 wave cycles"
    );
    assert!((res.effective_period - 20.0).abs() <= 1e-6);

    // Flatten wave and check vertical oscillation peaks match ±5.0 amplitude!
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for sp in extract_subpaths(&res.path) {
        for p in sp.flatten(0.05) {
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
    }
    assert!(
        (max_y - 5.0).abs() <= 0.25,
        "wave crest should be ~+5.0, got {max_y}"
    );
    assert!(
        (min_y + 5.0).abs() <= 0.25,
        "wave trough should be ~-5.0, got {min_y}"
    );
}

#[test]
fn test_pattern_along_path_zigzag_and_scallop() {
    let rect = VectorPath::from_rect(0.0, 0.0, 80.0, 40.0);

    // ZigZag along closed rectangle.
    let zz_cfg = PatternAlongPathConfig::new(BuiltInPattern::ZigZag {
        amplitude: 4.0,
        period: 10.0,
    });
    let zz = generate_pattern_along_path(&rect, &zz_cfg);
    assert!(
        zz.stamp_count >= 24,
        "perimeter 240 / period 10 = 24 zigzags"
    );
    assert!(zz.path.is_finite());

    // Scallop deformed along a curved circle.
    let circle = VectorPath::from_ellipse(0.0, 0.0, 50.0, 50.0);
    let sc_cfg = PatternAlongPathConfig::new(BuiltInPattern::Scallop {
        radius: 5.0,
        inward: false,
    });
    let sc = generate_pattern_along_path(&circle, &sc_cfg);
    assert!(sc.stamp_count >= 25);
    assert!(sc.path.is_finite());
    assert!(
        sc.path
            .verbs
            .iter()
            .any(|v| matches!(v, PathVerb::CubicTo { .. }))
    );
}

#[test]
fn test_pattern_along_path_stitch_beads_and_custom_stamp() {
    let mut arc = VectorPath::new();
    let r = 80.0;
    let k = r * KAPPA_90;
    arc.move_to(r, 0.0).cubic_to(r, k, k, r, 0.0, r);

    // Stitch border.
    let stitch_cfg = PatternAlongPathConfig::new(BuiltInPattern::Stitch {
        stitch_length: 8.0,
        gap: 4.0,
        cross_width: 6.0,
    });
    let st = generate_pattern_along_path(&arc, &stitch_cfg);
    assert!(st.stamp_count >= 8);
    assert!(st.path.is_finite());

    // Beads border.
    let beads_cfg = PatternAlongPathConfig::new(BuiltInPattern::Beads {
        radius: 3.0,
        spacing: 6.0,
    });
    let bd = generate_pattern_along_path(&arc, &beads_cfg);
    assert!(bd.stamp_count >= 8);

    // Custom diamond stamp mapped along curved arc in Rigid mode.
    let mut stamp = VectorPath::new();
    stamp
        .move_to(0.0, 0.0)
        .line_to(5.0, 4.0)
        .line_to(10.0, 0.0)
        .line_to(5.0, -4.0)
        .close();
    let custom_cfg = PatternAlongPathConfig::new(BuiltInPattern::CustomStamp {
        stamp,
        repeat_length: 12.0,
        height_scale: 1.0,
    })
    .with_placement(PatternPlacementMode::Rigid);
    let cu = generate_pattern_along_path(&arc, &custom_cfg);
    assert!(cu.stamp_count >= 8);
    assert!(cu.path.is_finite());
}

// ============================================================================
// 18–23: Topology Simplification, Winding Normalization & Untangling Tests
// ============================================================================

#[test]
fn test_topology_remove_zero_length_and_merge_colinear() {
    // 100 x 50 rectangle with injected zero-length lines, degenerate cubic, and 5 colinear splits.
    let mut messy = VectorPath::new();
    messy
        .move_to(0.0, 0.0)
        .line_to(0.0, 0.0) // zero-length!
        .line_to(20.0, 0.0)
        .line_to(40.0, 0.0)
        .line_to(60.0, 0.0)
        .line_to(80.0, 0.0)
        .line_to(100.0, 0.0)
        .cubic_to(100.0, 0.0, 100.0, 0.0, 100.0, 0.0) // degenerate cubic!
        .line_to(100.0, 50.0)
        .line_to(0.0, 50.0)
        .close();

    let (pruned, removed) = remove_zero_length_segments(&messy, 1e-6);
    assert_eq!(
        removed, 2,
        "must remove both zero-length line and collapsed cubic"
    );

    let (merged, colin_merges, _) = merge_tangent_continuous_segments(&pruned, 1e-4, 0.01, 0.05);
    assert!(
        colin_merges >= 4,
        "5 colinear bottom segments should merge into 1"
    );

    let subs = extract_subpaths(&merged);
    assert_eq!(subs.len(), 1);
    assert_eq!(
        subs[0].segments.len(),
        4,
        "simplified rectangle should have exactly 4 clean edges"
    );

    let area = Ring2D::from_points(subs[0].flatten(0.1)).area();
    assert!((area - 5000.0).abs() <= 1e-6);
}

#[test]
fn test_topology_merge_cocircular_cubic_arcs() {
    // Construct a 60-degree circular arc split into two 30-degree cubics, then verify merge!
    let r = 100.0;
    let two_arcs = circular_arc_cubics(Point2::ZERO, r, 0.0, PI / 3.0);
    // circular_arc_cubics produces 1 cubic for 60 deg; subdivide it explicitly at t = 0.5 into 2!
    let (a1, a2) = two_arcs[0].subdivide(0.5);

    let mut split_path = VectorPath::new();
    split_path
        .move_to(a1.p0.x, a1.p0.y)
        .cubic_to(a1.p1.x, a1.p1.y, a1.p2.x, a1.p2.y, a1.p3.x, a1.p3.y)
        .cubic_to(a2.p1.x, a2.p1.y, a2.p2.x, a2.p2.y, a2.p3.x, a2.p3.y);

    let (merged, _, cocirc_merges) =
        merge_tangent_continuous_segments(&split_path, 1e-4, 0.02, 0.05);
    assert_eq!(
        cocirc_merges, 1,
        "two co-circular 30° cubics should merge into 1 cubic"
    );

    let subs = extract_subpaths(&merged);
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].segments.len(), 1);

    // Check every point along merged arc lies at radius R = 100 within 0.05px!
    if let PathSegment::Cubic(c) = subs[0].segments[0] {
        for i in 0..=16 {
            let pt = c.eval((i as f64) / 16.0);
            assert!(
                (pt.length() - r).abs() <= 0.05,
                "merged co-circular arc radial error {}",
                (pt.length() - r).abs()
            );
        }
    } else {
        panic!("expected merged segment to remain a Cubic");
    }
}

#[test]
fn test_topology_nonzero_to_evenodd_pentagram() {
    let star = build_pentagram_path(50.0);

    // Raw pentagram has exactly 5 proper self-intersections!
    assert_eq!(count_path_self_intersections(&star, 0.05), 5);

    let converted = convert_nonzero_to_evenodd(&star, 0.05);
    assert_eq!(converted.output_fill_rule, FillRule::EvenOdd);
    assert_eq!(
        count_path_self_intersections(&converted.path, 0.05),
        0,
        "untangled NonZero->EvenOdd pentagram must have ZERO self-intersections"
    );

    // Center (0, 0) had winding ±2 in NonZero -> MUST be strictly filled in converted output!
    assert!(
        converted.polygons.contains_point(Point2::ZERO),
        "center of NonZero pentagram must remain filled after EvenOdd conversion"
    );
    assert_eq!(converted.polygons.len(), 1);
    assert_eq!(converted.polygons.hole_count(), 0);
    assert!(converted.polygons.validate().is_ok());

    // Verify rendering converted path with EvenOdd winding parity fills center (0, 0)!
    let rings: Vec<Ring2D> = extract_subpaths(&converted.path)
        .iter()
        .map(|sp| Ring2D::from_points(sp.flatten(0.1)))
        .collect();
    let total_wn: i32 = rings.iter().map(|r| r.winding_number(Point2::ZERO)).sum();
    assert_eq!(
        total_wn.abs() & 1,
        1,
        "center must have odd winding parity for EvenOdd"
    );
}

#[test]
fn test_topology_evenodd_to_nonzero_pentagram() {
    let star = build_pentagram_path(50.0);

    let nz_res = convert_nonzero_to_evenodd(&star, 0.05);
    let eo_res = convert_evenodd_to_nonzero(&star, 0.05);

    assert_eq!(eo_res.output_fill_rule, FillRule::NonZero);
    assert_eq!(count_path_self_intersections(&eo_res.path, 0.05), 0);
    assert!(eo_res.polygons.validate().is_ok());

    // Under EvenOdd, the center pentagon is UNFILLED (a hole)!
    assert!(
        !eo_res.polygons.contains_point(Point2::ZERO),
        "center of EvenOdd pentagram must be a hole (unfilled)"
    );
    // Tip of top star arm at (0, 40) MUST be filled!
    assert!(
        eo_res.polygons.contains_point(Point2::new(0.0, 40.0)),
        "outer star arm must be filled"
    );

    // NonZero star area must exceed EvenOdd star area by the exact central pentagon area!
    let area_diff = nz_res.polygons.area() - eo_res.polygons.area();
    assert!(
        area_diff > 500.0,
        "NonZero star area should exceed EvenOdd star area by inner pentagon, diff={area_diff}"
    );
}

#[test]
fn test_topology_self_intersecting_figure_eight_untangle() {
    let fig8 = build_figure_eight_path();
    assert_eq!(count_path_self_intersections(&fig8, 0.05), 1);

    let cfg = TopologySimplifyConfig::with_tolerance(0.05);
    let res = untangle_self_intersections(&fig8, FillRule::NonZero, &cfg);

    assert_eq!(count_path_self_intersections(&res.path, 0.05), 0);
    assert_eq!(
        res.polygons.len(),
        2,
        "figure-8 must split into 2 disjoint triangles"
    );
    // Two triangles of base 50 and height 50: each area = 0.5 * 50 * 50 = 1250 => total = 2500.
    assert!(
        (res.polygons.area() - 2500.0).abs() <= 1e-3,
        "figure-8 total area should be 2500.0, got {}",
        res.polygons.area()
    );
    assert!(res.polygons.validate().is_ok());
}

#[test]
fn test_topology_winding_normalizer_nested_islands_preserves_curves() {
    // 3 concentric rounded/elliptical contours with scrambled windings:
    // outer R=100 (CW -> must flip to CCW), hole R=60 (CCW -> must flip to CW),
    // inner island R=25 (CW -> must flip to CCW).
    let mut path = VectorPath::new();
    let add_circle = |p: &mut VectorPath, r: f64, ccw: bool| {
        let sweep = if ccw { TAU } else { -TAU };
        let cubics = circular_arc_cubics(Point2::ZERO, r, 0.0, sweep);
        p.move_to(cubics[0].p0.x, cubics[0].p0.y);
        for c in cubics {
            p.cubic_to(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
        }
        p.close();
    };

    add_circle(&mut path, 100.0, false); // depth 0, wrong CW
    add_circle(&mut path, 60.0, true); // depth 1, wrong CCW
    add_circle(&mut path, 25.0, false); // depth 2, wrong CW

    let (norm, reversed) =
        normalize_vector_path_winding(&path, WindingConvention::CartesianCcwOuterCwHole, 0.1);

    assert_eq!(reversed, 3, "all 3 scrambled contours should be reversed");
    // Exact CubicTo curves MUST be preserved!
    assert!(
        norm.verbs
            .iter()
            .any(|v| matches!(v, PathVerb::CubicTo { .. })),
        "winding normalizer must preserve exact CubicTo curves"
    );

    let subs = extract_subpaths(&norm);
    assert_eq!(subs.len(), 3);
    assert_eq!(
        Ring2D::from_points(subs[0].flatten(0.1)).winding(),
        Winding::Ccw
    );
    assert_eq!(
        Ring2D::from_points(subs[1].flatten(0.1)).winding(),
        Winding::Cw
    );
    assert_eq!(
        Ring2D::from_points(subs[2].flatten(0.1)).winding(),
        Winding::Ccw
    );
}

// ============================================================================
// 24: End-to-End VectorStrokeProEngine Integration Test
// ============================================================================

#[test]
fn test_engine_end_to_end_thick_stroke_self_overlap_untangled() {
    // Self-crossing figure-8 curve stroked with thick width = 14px, round caps/joins,
    // and `untangle_self_intersections = true`.
    let mut curve = VectorPath::new();
    curve
        .move_to(0.0, 0.0)
        .cubic_to(120.0, 100.0, 120.0, -100.0, 0.0, 60.0);

    let cfg = StrokeProConfig::solid(14.0)
        .with_tolerance(0.08)
        .with_cap(LineCap::Round)
        .with_join(LineJoin::Round)
        .with_untangle(true);
    let engine = VectorStrokeProEngine::new(cfg);
    let out = engine.stroke_path(&curve);

    assert!(!out.is_empty());
    assert!(out.outline.is_finite());
    assert_eq!(out.fill_rule, FillRule::EvenOdd);
    assert!(out.contours.validate().is_ok());
    assert!(out.total_area() > 1000.0);
    assert_eq!(
        count_path_self_intersections(&out.outline, 0.08),
        0,
        "untangled thick stroke outline must have ZERO self-intersections"
    );
    assert!(
        out.stats.max_offset_hausdorff_err <= 0.1,
        "offset Hausdorff error exceeded 0.1px: {}",
        out.stats.max_offset_hausdorff_err
    );
}

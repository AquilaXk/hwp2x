use super::*;
use crate::paint::{
    BorderLineStyle, FillRule, GradientStop, LineCap, LineJoin, PaintColor, StrokeStyle, VectorPath,
};
use crate::units::RectPx;
use std::f64::consts::{FRAC_PI_2, PI};

fn rect_poly(x: f64, y: f64, w: f64, h: f64) -> Vec<Point2> {
    vec![
        Point2::new(x, y),
        Point2::new(x + w, y),
        Point2::new(x + w, y + h),
        Point2::new(x, y + h),
    ]
}

fn assert_near(actual: f64, expected: f64, eps: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= eps,
        "{label}: expected {expected:.6}, got {actual:.6} (diff {:.6}, eps {eps})",
        (actual - expected).abs()
    );
}

// ============================================================================
// 1. curves.rs geometric invariant tests
// ============================================================================

#[test]
fn curves_de_casteljau_subdivision_is_exact() {
    let q = QuadBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(40.0, 100.0),
        Point2::new(100.0, 10.0),
    );
    let split = 0.37;
    let (ql, qr) = q.subdivide(split);
    for i in 0..=10 {
        let u = (i as f64) / 10.0;
        assert!(ql.eval(u).distance(q.eval(u * split)) < 1e-12);
        assert!(qr.eval(u).distance(q.eval(split + u * (1.0 - split))) < 1e-12);
    }

    let c = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(25.0, 120.0),
        Point2::new(75.0, -40.0),
        Point2::new(100.0, 50.0),
    );
    let (cl, cr) = c.subdivide(split);
    for i in 0..=10 {
        let u = (i as f64) / 10.0;
        assert!(cl.eval(u).distance(c.eval(u * split)) < 1e-11);
        assert!(cr.eval(u).distance(c.eval(split + u * (1.0 - split))) < 1e-11);
    }
}

#[test]
fn curves_extrema_and_inflection_roots_are_exact() {
    // Symmetric S-curve with inflection at exact t = 0.5.
    let s_curve = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.0, 100.0),
        Point2::new(100.0, -100.0),
        Point2::new(100.0, 0.0),
    );
    let inflections = s_curve.inflection_points_t();
    assert_eq!(inflections.len(), 1);
    assert_near(inflections[0], 0.5, 1e-12, "S-curve inflection t");
    assert_near(
        s_curve.curvature(0.5),
        0.0,
        1e-12,
        "curvature at inflection",
    );
    assert!(s_curve.curvature(0.25) * s_curve.curvature(0.75) < 0.0);

    // Extrema must satisfy B_x'(t) == 0 or B_y'(t) == 0 and yield exact tight bbox.
    let extrema = s_curve.extrema_t();
    assert!(!extrema.is_empty());
    for &t in &extrema {
        let d = s_curve.derivative(t);
        assert!(d.x.abs() < 1e-9 || d.y.abs() < 1e-9);
    }
    let (bb_min, bb_max) = s_curve.bounding_box();
    for i in 0..=200 {
        let p = s_curve.eval((i as f64) / 200.0);
        assert!(p.x >= bb_min.x - 1e-9 && p.x <= bb_max.x + 1e-9);
        assert!(p.y >= bb_min.y - 1e-9 && p.y <= bb_max.y + 1e-9);
    }
}

#[test]
fn curves_arc_length_gauss_legendre_accuracy() {
    // 1. Exact parabola y = x^2 for x in [0, 1]:
    //    QuadBezier (0,0), (0.5, 0), (1, 1) parameterizes x(t) = t, y(t) = t^2!
    //    Analytical arc length = 0.5 * (sqrt(5) + 0.5 * ln(2 + sqrt(5))).
    let parabola = QuadBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.5, 0.0),
        Point2::new(1.0, 1.0),
    );
    let exact_parabola = 0.5 * (5.0_f64.sqrt() + 0.5 * (2.0 + 5.0_f64.sqrt()).ln());
    assert_near(
        parabola.arc_length(),
        exact_parabola,
        1e-11,
        "parabola arc length",
    );

    // 2. Unit circle quarter-arc cubic Bezier (radius = 1).
    let quarter = CubicBezier::new(
        Point2::new(1.0, 0.0),
        Point2::new(1.0, KAPPA_90),
        Point2::new(KAPPA_90, 1.0),
        Point2::new(0.0, 1.0),
    );
    let q_len = quarter.arc_length();
    // Exact cubic approximation to unit quarter circle differs from PI/2 by ~0.00016.
    assert_near(q_len, FRAC_PI_2, 3e-4, "unit quarter circle arc length");
    assert_near(4.0 * q_len, 2.0 * PI, 1.2e-3, "unit full circle perimeter");

    // Verify quadrature matches fine 4096-step chord sum to < 1e-7.
    let steps = 4096;
    let mut chord_sum = 0.0;
    let mut prev = quarter.eval(0.0);
    for i in 1..=steps {
        let p = quarter.eval((i as f64) / (steps as f64));
        chord_sum += prev.distance(p);
        prev = p;
    }
    assert_near(q_len, chord_sum, 1e-6, "GL16 vs dense polyline");

    // 3. Arc-length inversion round-trip.
    for frac in [0.1, 0.25, 0.5, 0.75, 0.9] {
        let target = q_len * frac;
        let t = quarter.t_at_arc_length(target);
        assert_near(quarter.arc_length_to(t), target, 1e-9, "t_at_arc_length");
    }
}

#[test]
fn curves_flattening_and_tiller_hanson_offset_accuracy() {
    let radius = 100.0;
    let k = radius * KAPPA_90;
    let arc = CubicBezier::new(
        Point2::new(radius, 0.0),
        Point2::new(radius, k),
        Point2::new(k, radius),
        Point2::new(0.0, radius),
    );

    // Adaptive & Wang flattening stay within tolerance of true circle radius.
    let tol = 0.2;
    let flat_adapt = arc.flatten_adaptive(tol);
    let flat_wang = arc.flatten_wang(tol);
    assert!(flat_adapt.len() >= 4);
    assert!(flat_wang.len() >= 4);
    for pts in [&flat_adapt, &flat_wang] {
        for win in pts.windows(2) {
            let mid = win[0].lerp(win[1], 0.5);
            assert!(
                (mid.length() - radius).abs() <= tol + 0.1,
                "flattened chord midpoint deviated from circle"
            );
        }
    }

    // Tiller-Hanson offset of quarter circle by -20 (outward, since tangent is CCW so left normal points inward!).
    // Check: at (100, 0), tangent is (0, +1), left normal is (-1, 0) (inward!).
    let inward = arc.offset_tiller_hanson(20.0, 0.05);
    let outward = arc.offset_tiller_hanson(-20.0, 0.05);
    assert!(!inward.is_empty());
    assert!(!outward.is_empty());

    for seg in &inward {
        for i in 0..=8 {
            let p = seg.eval((i as f64) / 8.0);
            assert_near(p.length(), 80.0, 0.15, "Tiller-Hanson inward radius");
        }
    }
    for seg in &outward {
        for i in 0..=8 {
            let p = seg.eval((i as f64) / 8.0);
            assert_near(p.length(), 120.0, 0.15, "Tiller-Hanson outward radius");
        }
    }
}

#[test]
fn curves_catmull_rom_and_hobby_splines() {
    // 1. Centripetal Catmull-Rom interpolates all knots with C1 continuity.
    let knots = vec![
        Point2::new(0.0, 0.0),
        Point2::new(30.0, 60.0),
        Point2::new(80.0, 20.0),
        Point2::new(120.0, 90.0),
        Point2::new(160.0, 10.0),
    ];
    let cr = fit_catmull_rom(&knots, 0.5, false);
    assert_eq!(cr.len(), knots.len() - 1);
    for (i, seg) in cr.iter().enumerate() {
        assert!(seg.p0.distance(knots[i]) < 1e-12);
        assert!(seg.p3.distance(knots[i + 1]) < 1e-12);
    }
    for win in cr.windows(2) {
        let t_out = win[0].tangent(1.0).unwrap();
        let t_in = win[1].tangent(0.0).unwrap();
        assert_near(
            t_out.dot(t_in),
            1.0,
            1e-9,
            "Catmull-Rom C1 tangent continuity",
        );
    }

    // 2. Closed Hobby spline on 4 cardinal points of the unit circle recovers KAPPA_90!
    let circle_pts = vec![
        Point2::new(1.0, 0.0),
        Point2::new(0.0, 1.0),
        Point2::new(-1.0, 0.0),
        Point2::new(0.0, -1.0),
    ];
    let hobby = fit_hobby_spline(&circle_pts, 1.0, true);
    assert_eq!(hobby.len(), 4);
    let handle_len = hobby[0].p1.distance(hobby[0].p0);
    assert_near(
        handle_len,
        KAPPA_90,
        1e-9,
        "Hobby exact KAPPA_90 circle handle",
    );
    let perimeter: f64 = hobby.iter().map(CubicBezier::arc_length).sum();
    assert_near(perimeter, 2.0 * PI, 1.5e-3, "Hobby circle perimeter");

    // 3. Open Hobby spline interpolates all knots with C1 continuity.
    let hobby_open = fit_hobby_spline(&knots, 1.0, false);
    assert_eq!(hobby_open.len(), knots.len() - 1);
    for win in hobby_open.windows(2) {
        let t_out = win[0].tangent(1.0).unwrap();
        let t_in = win[1].tangent(0.0).unwrap();
        assert_near(
            t_out.dot(t_in),
            1.0,
            1e-9,
            "Hobby open C1 tangent continuity",
        );
    }
}

// ============================================================================
// 2. stroker.rs geometric invariant tests
// ============================================================================

#[test]
fn stroker_rect_area_formulas_miter_bevel_round() {
    let w_rect = 100.0;
    let h_rect = 60.0;
    let sw = 10.0;
    let rect_path = VectorPath::from_rect(0.0, 0.0, w_rect, h_rect);

    // Miter: outer (W+w)(H+w) - inner (W-w)(H-w) = 2*w*(W+H) = 3200.
    let mut miter_style = StrokeStyle::solid(sw);
    miter_style.join = LineJoin::Miter;
    let miter_fill = stroke_to_fill_path(&rect_path, &miter_style);
    let miter_mesh = tessellate_path(&miter_fill, FillRule::NonZero, 0.05);
    assert!(miter_mesh.validate());
    assert_near(
        miter_mesh.total_area(),
        2.0 * sw * (w_rect + h_rect),
        1e-2,
        "stroked rect miter area",
    );

    // Bevel: 2*w*(W+H) - 0.5*w^2 = 3150.
    let mut bevel_style = StrokeStyle::solid(sw);
    bevel_style.join = LineJoin::Bevel;
    let bevel_fill = stroke_to_fill_path(&rect_path, &bevel_style);
    let bevel_mesh = tessellate_path(&bevel_fill, FillRule::NonZero, 0.05);
    assert_near(
        bevel_mesh.total_area(),
        2.0 * sw * (w_rect + h_rect) - 0.5 * sw * sw,
        1e-2,
        "stroked rect bevel area",
    );

    // Round: 2*w*(W+H) - w^2 + (PI/4)*w^2 = 3178.5398.
    let mut round_style = StrokeStyle::solid(sw);
    round_style.join = LineJoin::Round;
    let round_fill = stroke_to_fill_path(&rect_path, &round_style);
    let round_mesh = tessellate_path(&round_fill, FillRule::NonZero, 0.02);
    assert_near(
        round_mesh.total_area(),
        2.0 * sw * (w_rect + h_rect) - sw * sw + (PI * 0.25) * sw * sw,
        0.5,
        "stroked rect round area",
    );
}

#[test]
fn stroker_open_line_caps_and_miter_limit() {
    let len = 80.0;
    let sw = 12.0;
    let mut line = VectorPath::new();
    line.move_to(0.0, 0.0).line_to(len, 0.0);

    for (cap, expected_area) in [
        (LineCap::Butt, len * sw),
        (LineCap::Square, (len + sw) * sw),
        (LineCap::Round, len * sw + PI * (sw * 0.5) * (sw * 0.5)),
    ] {
        let mut style = StrokeStyle::solid(sw);
        style.cap = cap;
        let fill = stroke_to_fill_path(&line, &style);
        let mesh = tessellate_path(&fill, FillRule::NonZero, 0.02);
        assert_near(
            mesh.total_area(),
            expected_area,
            0.5,
            &format!("open line cap {cap:?} area"),
        );
    }

    // Miter-limit fallback on a sharp 20-degree acute corner.
    let mut acute = VectorPath::new();
    acute
        .move_to(0.0, 0.0)
        .line_to(100.0, 0.0)
        .line_to(10.0, 15.0);

    let mut tight_limit = StrokeStyle::solid(10.0);
    tight_limit.join = LineJoin::Miter;
    tight_limit.miter_limit = 2.0; // triggers bevel fallback
    let tight_bb = stroke_to_fill_path(&acute, &tight_limit)
        .bounding_box()
        .unwrap();

    let mut loose_limit = StrokeStyle::solid(10.0);
    loose_limit.join = LineJoin::Miter;
    loose_limit.miter_limit = 20.0; // allows full miter spike
    let loose_bb = stroke_to_fill_path(&acute, &loose_limit)
        .bounding_box()
        .unwrap();

    assert!(
        loose_bb.width > tight_bb.width + 15.0,
        "loose miter limit should extend further than beveled tight miter limit"
    );
}

#[test]
fn stroker_dash_splitting_and_compound_borders() {
    let mut seg = VectorPath::new();
    seg.move_to(0.0, 0.0).line_to(100.0, 0.0);

    // 10 on, 10 off over length 100 -> total dashed area with width 4 = 50 * 4 = 200.
    let dashed_style = StrokeStyle::dashed(4.0, vec![10.0, 10.0]);
    let dashed_fill = stroke_to_fill_path(&seg, &dashed_style);
    let dashed_mesh = tessellate_path(&dashed_fill, FillRule::NonZero, 0.05);
    assert_near(dashed_mesh.total_area(), 200.0, 1e-2, "dashed line area");

    // Odd-length dash array [10] duplicates to [10, 10]; negative dash_offset wraps cleanly.
    let mut neg_offset = StrokeStyle::dashed(4.0, vec![10.0]);
    neg_offset.dash_offset = -5.0;
    let neg_mesh = tessellate_path(
        &stroke_to_fill_path(&seg, &neg_offset),
        FillRule::NonZero,
        0.05,
    );
    assert_near(
        neg_mesh.total_area(),
        200.0,
        1e-2,
        "negative dash offset area",
    );

    // Compound border expansion across all 18 Hancom BorderLineStyle variants.
    let base = StrokeStyle::solid(6.0);
    for &bstyle in &BorderLineStyle::ALL {
        let colored =
            expand_compound_border_colored(&seg, bstyle, 6.0, PaintColor::rgb(40, 80, 160), &base);
        if bstyle == BorderLineStyle::None {
            assert!(colored.is_empty());
        } else {
            assert!(
                !colored.is_empty(),
                "style {bstyle:?} should produce geometry"
            );
            for (p, _) in &colored {
                assert!(!p.is_empty(), "style {bstyle:?} produced empty path");
                assert!(p.is_finite());
            }
        }
    }

    // DoubleSlim on length 100, width 6 -> two bands of width 2 each => total area = 100 * 4 = 400.
    let double_fill = expand_compound_border_path(&seg, BorderLineStyle::DoubleSlim, 6.0, &base);
    let double_mesh = tessellate_path(&double_fill, FillRule::NonZero, 0.05);
    assert_near(
        double_mesh.total_area(),
        400.0,
        0.5,
        "DoubleSlim border area",
    );

    // SlimThickSlim (triple) on length 100, width 10 -> bands 2 + 3.6 + 2 = 7.6 => area = 760.
    let triple_fill =
        expand_compound_border_path(&seg, BorderLineStyle::SlimThickSlim, 10.0, &base);
    let triple_mesh = tessellate_path(&triple_fill, FillRule::NonZero, 0.05);
    assert_near(
        triple_mesh.total_area(),
        760.0,
        0.5,
        "SlimThickSlim triple area",
    );
}

// ============================================================================
// 3. tessellator.rs geometric invariant tests
// ============================================================================

#[test]
fn tessellator_ear_clip_concave_and_multi_holed_exact_area() {
    // Concave U-shape polygon: outer 100x100 minus top-middle cutout 40x60 = 10000 - 2400 = 7600.
    let u_shape = vec![
        Point2::new(0.0, 0.0),
        Point2::new(100.0, 0.0),
        Point2::new(100.0, 100.0),
        Point2::new(70.0, 100.0),
        Point2::new(70.0, 40.0),
        Point2::new(30.0, 40.0),
        Point2::new(30.0, 100.0),
        Point2::new(0.0, 100.0),
    ];
    let u_area = polygon_area(&u_shape);
    assert_near(u_area, 7600.0, 1e-9, "U-shape analytic area");

    let u_mesh = tessellate_polygon_ear_clip(&u_shape, &[]);
    assert!(u_mesh.validate());
    assert_eq!(u_mesh.triangle_count(), u_shape.len() - 2);
    assert_near(u_mesh.total_area(), u_area, 1e-3, "ear-clip U-shape area");

    // Outer 100x100 with TWO interior holes (20x20 = 400 and 15x30 = 450) -> net area = 9150.
    let outer = rect_poly(0.0, 0.0, 100.0, 100.0);
    let hole1 = rect_poly(10.0, 10.0, 20.0, 20.0);
    let hole2 = rect_poly(60.0, 50.0, 15.0, 30.0);
    let holed_mesh = tessellate_polygon_ear_clip(&outer, &[hole1.clone(), hole2.clone()]);
    assert!(holed_mesh.validate());
    assert_near(
        holed_mesh.total_area(),
        10000.0 - 400.0 - 450.0,
        1e-2,
        "ear-clip two-hole area",
    );

    // Concave polygon with hole behind a reflex notch (exercises Eberly reflex bridge selection!).
    let notch_outer = vec![
        Point2::new(0.0, 0.0),
        Point2::new(100.0, 0.0),
        Point2::new(100.0, 100.0),
        Point2::new(75.0, 50.0),          // deep reflex vertex pointing left!
        Point2::new(100.0, 100.0 - 1e-3), // wait: keep strictly non-crossing
    ];
    let _ = notch_outer;
    let indented = vec![
        Point2::new(0.0, 0.0),
        Point2::new(100.0, 0.0),
        Point2::new(100.0, 20.0),
        Point2::new(65.0, 50.0), // reflex notch protruding toward the hole
        Point2::new(100.0, 80.0),
        Point2::new(100.0, 100.0),
        Point2::new(0.0, 100.0),
    ];
    let inner_hole = rect_poly(20.0, 40.0, 20.0, 20.0);
    let expected = polygon_area(&indented) - polygon_area(&inner_hole);
    let notch_mesh = tessellate_polygon_ear_clip(&indented, &[inner_hole]);
    assert!(notch_mesh.validate());
    assert_near(
        notch_mesh.total_area(),
        expected,
        1e-2,
        "ear-clip reflex-notched holed area",
    );
}

#[test]
fn tessellator_y_monotone_and_sweep_fill_rules() {
    // 1. O(n) y-monotone concave polygon.
    let mono = vec![
        Point2::new(0.0, 0.0),
        Point2::new(60.0, 10.0),
        Point2::new(40.0, 50.0),
        Point2::new(70.0, 90.0),
        Point2::new(30.0, 100.0),
        Point2::new(10.0, 60.0),
        Point2::new(25.0, 30.0),
    ];
    let mono_mesh = triangulate_y_monotone(&mono);
    assert!(mono_mesh.validate());
    assert_near(
        mono_mesh.total_area(),
        polygon_area(&mono),
        1e-2,
        "y-monotone triangulation area",
    );

    // 2. Sweep-line NonZero vs EvenOdd on two overlapping 10x10 squares (overlap = 5x5 = 25).
    let sq_a = rect_poly(0.0, 0.0, 10.0, 10.0);
    let sq_b = rect_poly(5.0, 5.0, 10.0, 10.0);
    let contours = vec![sq_a, sq_b];

    let nz_mesh = tessellate_contours_sweep(&contours, FillRule::NonZero);
    let eo_mesh = tessellate_contours_sweep(&contours, FillRule::EvenOdd);
    assert!(nz_mesh.validate());
    assert!(eo_mesh.validate());
    // Union = 100 + 100 - 25 = 175; XOR = 100 + 100 - 2*25 = 150.
    assert_near(
        nz_mesh.total_area(),
        175.0,
        1e-3,
        "sweep NonZero overlapping squares",
    );
    assert_near(
        eo_mesh.total_area(),
        150.0,
        1e-3,
        "sweep EvenOdd overlapping squares",
    );

    // 3. Self-intersecting 5-pointed star (pentagram): NonZero fills center pentagon, EvenOdd leaves it hollow.
    let r = 50.0;
    let star: Vec<Point2> = (0..5)
        .map(|k| {
            let angle = FRAC_PI_2 + (k as f64) * 2.0 * (2.0 * PI / 5.0);
            Point2::new(r * angle.cos(), r * angle.sin())
        })
        .collect();
    let star_nz = tessellate_contours_sweep(std::slice::from_ref(&star), FillRule::NonZero);
    let star_eo = tessellate_contours_sweep(&[star], FillRule::EvenOdd);
    assert!(star_nz.validate());
    assert!(star_eo.validate());
    // Exact geometry of regular pentagram of circumradius R:
    // Inner pentagon radius r_in = R * cos(72 deg) / cos(36 deg) = R * (3 - sqrt(5)) / 2 * ...
    // Specifically: r_in = R * sin(18 deg) / sin(54 deg).
    let r_in = r * (18.0_f64.to_radians().sin() / 54.0_f64.to_radians().sin());
    let inner_pentagon_area = 2.5 * r_in * r_in * (72.0_f64.to_radians().sin());
    assert_near(
        star_nz.total_area() - star_eo.total_area(),
        inner_pentagon_area,
        0.1,
        "pentagram NonZero - EvenOdd == inner pentagon area",
    );

    // 4. Curved VectorPath ellipse area via tessellate_path.
    let ellipse = VectorPath::from_ellipse(50.0, 50.0, 40.0, 25.0);
    let ell_mesh = tessellate_path(&ellipse, FillRule::NonZero, 0.01);
    assert!(ell_mesh.validate());
    assert_near(
        ell_mesh.total_area(),
        PI * 40.0 * 25.0,
        1.5,
        "tessellate_path ellipse area",
    );
}

// ============================================================================
// 4. gradient_mesh.rs geometric & color exactness tests
// ============================================================================

#[test]
fn gradient_mesh_coons_patch_corner_and_boundary_exactness() {
    let c00 = PaintColor::rgb(255, 0, 0);
    let c10 = PaintColor::rgb(0, 255, 0);
    let c01 = PaintColor::rgb(0, 0, 255);
    let c11 = PaintColor::rgb(255, 255, 0);

    // Curved Coons patch over roughly [0, 64] x [0, 64] with bowed top/bottom boundaries.
    let top = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(20.0, -8.0),
        Point2::new(44.0, 8.0),
        Point2::new(64.0, 0.0),
    );
    let bottom = CubicBezier::new(
        Point2::new(0.0, 64.0),
        Point2::new(20.0, 72.0),
        Point2::new(44.0, 56.0),
        Point2::new(64.0, 64.0),
    );
    let left = CubicBezier::new(
        Point2::new(0.0, 0.0),
        Point2::new(-6.0, 20.0),
        Point2::new(6.0, 44.0),
        Point2::new(0.0, 64.0),
    );
    let right = CubicBezier::new(
        Point2::new(64.0, 0.0),
        Point2::new(58.0, 20.0),
        Point2::new(70.0, 44.0),
        Point2::new(64.0, 64.0),
    );

    let patch = CoonsPatch::new(top, bottom, left, right, [c00, c10, c01, c11]);

    // Exact corner positions & colors.
    assert!(patch.eval_point(0.0, 0.0).distance(Point2::new(0.0, 0.0)) < 1e-12);
    assert!(patch.eval_point(1.0, 0.0).distance(Point2::new(64.0, 0.0)) < 1e-12);
    assert!(patch.eval_point(0.0, 1.0).distance(Point2::new(0.0, 64.0)) < 1e-12);
    assert!(patch.eval_point(1.0, 1.0).distance(Point2::new(64.0, 64.0)) < 1e-12);

    assert_eq!(patch.eval_color(0.0, 0.0), c00);
    assert_eq!(patch.eval_color(1.0, 0.0), c10);
    assert_eq!(patch.eval_color(0.0, 1.0), c01);
    assert_eq!(patch.eval_color(1.0, 1.0), c11);

    // Exact boundary curve reproduction.
    for i in 0..=10 {
        let t = (i as f64) / 10.0;
        assert!(patch.eval_point(t, 0.0).distance(top.eval(t)) < 1e-12);
        assert!(patch.eval_point(t, 1.0).distance(bottom.eval(t)) < 1e-12);
        assert!(patch.eval_point(0.0, t).distance(left.eval(t)) < 1e-12);
        assert!(patch.eval_point(1.0, t).distance(right.eval(t)) < 1e-12);
    }

    // Promotion to PDF Type 7 TensorPatch matches CoonsPatch everywhere in the interior.
    let tensor = TensorPatch::from_coons(&patch);
    for iu in 0..=4 {
        for iv in 0..=4 {
            let u = (iu as f64) / 4.0;
            let v = (iv as f64) / 4.0;
            assert!(
                tensor.eval_point(u, v).distance(patch.eval_point(u, v)) < 1e-10,
                "TensorPatch::from_coons must match CoonsPatch identically"
            );
        }
    }

    // Flat rectangular Coons patch rasterization: zero cracks, exact corner & center colors.
    let rect_patch = CoonsPatch::new(
        CubicBezier::from_line(Point2::new(0.0, 0.0), Point2::new(32.0, 0.0)),
        CubicBezier::from_line(Point2::new(0.0, 32.0), Point2::new(32.0, 32.0)),
        CubicBezier::from_line(Point2::new(0.0, 0.0), Point2::new(0.0, 32.0)),
        CubicBezier::from_line(Point2::new(32.0, 0.0), Point2::new(32.0, 32.0)),
        [c00, c10, c01, c11],
    );
    let mut buf = RgbaBuffer::new(32, 32);
    rect_patch.rasterize(&mut buf, 8);
    // Every pixel must be opaque (no cracks along shared Gouraud mesh edges!).
    for y in 0..32 {
        for x in 0..32 {
            assert_eq!(buf.get_pixel(x, y).unwrap().a, 255, "crack at ({x}, {y})");
        }
    }
    let tl = buf.get_pixel(0, 0).unwrap();
    assert!(tl.r > 240 && tl.g < 15 && tl.b < 15);
    let tr = buf.get_pixel(31, 0).unwrap();
    assert!(tr.r < 15 && tr.g > 240 && tr.b < 15);
    let bl = buf.get_pixel(0, 31).unwrap();
    assert!(bl.r < 15 && bl.g < 15 && bl.b > 240);
    let br = buf.get_pixel(31, 31).unwrap();
    assert!(br.r > 240 && br.g > 240 && br.b < 15);
}

#[test]
fn gradient_mesh_gouraud_bilinear_conical_square_rasterizers() {
    // 1. Gouraud triangle exact vertex & centroid interpolation + seamless quad split.
    let v0 = GouraudVertex::new(0.0, 0.0, PaintColor::rgb(255, 0, 0));
    let v1 = GouraudVertex::new(30.0, 0.0, PaintColor::rgb(0, 255, 0));
    let v2 = GouraudVertex::new(0.0, 30.0, PaintColor::rgb(0, 0, 255));
    let tri = GouraudTriangle::new(v0, v1, v2);
    assert_eq!(tri.sample(0.0, 0.0), Some(v0.color));
    assert_eq!(tri.sample(30.0, 0.0), Some(v1.color));
    assert_eq!(tri.sample(0.0, 30.0), Some(v2.color));
    assert_eq!(tri.sample(10.0, 10.0), Some(PaintColor::rgb(85, 85, 85)));
    assert_eq!(tri.sample(25.0, 25.0), None);

    let v3 = GouraudVertex::new(30.0, 30.0, PaintColor::rgb(255, 255, 255));
    let mut gbuf = RgbaBuffer::new(30, 30);
    rasterize_gouraud_mesh(&mut gbuf, &[tri, GouraudTriangle::new(v1, v3, v2)]);
    for y in 0..30 {
        for x in 0..30 {
            assert_eq!(gbuf.get_pixel(x, y).unwrap().a, 255);
        }
    }

    // 2. 4-corner bilinear rasterizer.
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 20.0,
        height: 20.0,
    };
    let mut bbuf = RgbaBuffer::new(20, 20);
    rasterize_bilinear_rect(
        &mut bbuf,
        rect,
        [
            PaintColor::rgb(0, 0, 0),
            PaintColor::rgb(200, 0, 0),
            PaintColor::rgb(0, 200, 0),
            PaintColor::rgb(200, 200, 0),
        ],
    );
    let mid = bbuf.get_pixel(10, 10).unwrap();
    assert!((i32::from(mid.r) - 105).abs() <= 6);
    assert!((i32::from(mid.g) - 105).abs() <= 6);

    // 3. Conical gradient rasterizer.
    let stops = vec![
        GradientStop::new(0.0, PaintColor::rgb(0, 0, 0)),
        GradientStop::new(1.0, PaintColor::rgb(255, 255, 255)),
    ];
    let c_east = sample_conical_gradient(20.0, 10.0, 10.0, 10.0, 0.0, &stops);
    let c_south = sample_conical_gradient(10.0, 20.0, 10.0, 10.0, 0.0, &stops);
    let c_west = sample_conical_gradient(0.0, 10.0, 10.0, 10.0, 0.0, &stops);
    let c_north = sample_conical_gradient(10.0, 0.0, 10.0, 10.0, 0.0, &stops);
    assert_eq!(c_east.r, 0);
    assert!((i32::from(c_south.r) - 64).abs() <= 1);
    assert!((i32::from(c_west.r) - 128).abs() <= 1);
    assert!((i32::from(c_north.r) - 191).abs() <= 1);

    let mut cbuf = RgbaBuffer::new(20, 20);
    rasterize_conical_gradient(&mut cbuf, rect, 10.0, 10.0, 0.0, &stops);
    assert_eq!(cbuf.get_pixel(19, 10).unwrap().a, 255);

    // 4. Square (Chebyshev) gradient rasterizer.
    assert_eq!(sample_square_gradient(10.0, 10.0, rect, None, &stops).r, 0);
    assert_eq!(
        sample_square_gradient(20.0, 10.0, rect, None, &stops).r,
        255
    );
    assert_eq!(sample_square_gradient(10.0, 0.0, rect, None, &stops).r, 255);
    assert!((i32::from(sample_square_gradient(15.0, 12.0, rect, None, &stops).r) - 128).abs() <= 1);
    let mut sbuf = RgbaBuffer::new(20, 20);
    rasterize_square_gradient(&mut sbuf, rect, None, &stops);
    assert!(sbuf.get_pixel(10, 10).unwrap().r < 20);
    assert!(sbuf.get_pixel(0, 0).unwrap().r > 235);
}

// ============================================================================
// 5. clipper.rs geometric & boolean area identity tests
// ============================================================================

#[test]
fn clipper_rect_and_sutherland_hodgman() {
    // Diamond centered at (50, 50) with half-diagonal 50 (area = 5000).
    let diamond = vec![
        Point2::new(50.0, 0.0),
        Point2::new(100.0, 50.0),
        Point2::new(50.0, 100.0),
        Point2::new(0.0, 50.0),
    ];
    // Clip to right half [50, 100] x [0, 100] -> exact half area = 2500.
    let right_half = clip_rect(
        &diamond,
        RectPx {
            x: 50.0,
            y: 0.0,
            width: 50.0,
            height: 100.0,
        },
    );
    assert_near(
        polygon_area(&right_half),
        2500.0,
        1e-6,
        "clip_rect half diamond",
    );

    // Clip to central square [25, 75] x [25, 75] -> diamond covers entire square (area = 2500)?
    // Wait: at (25, 25), |x-50|+|y-50| = 25+25 = 50 <= 50! So all 4 corners of [25,75]^2 lie on diamond boundary!
    let center_sq = rect_poly(25.0, 25.0, 50.0, 50.0);
    let clipped_sh = clip_polygon_sutherland_hodgman(&diamond, &center_sq);
    assert_near(
        polygon_area(&clipped_sh),
        2500.0,
        1e-6,
        "Sutherland-Hodgman inscribed square",
    );

    // Disjoint clip returns empty.
    let disjoint = clip_rect(
        &diamond,
        RectPx {
            x: 200.0,
            y: 200.0,
            width: 50.0,
            height: 50.0,
        },
    );
    assert!(disjoint.is_empty());
}

#[test]
fn clipper_boolean_ops_area_identities() {
    // Pair 1: Overlapping rectangles A = [0,10]x[0,10] (area 100), B = [6,16]x[4,14] (area 100).
    // Overlap = [6,10]x[4,10] = 4 * 6 = 24.
    let a = rect_poly(0.0, 0.0, 10.0, 10.0);
    let b = rect_poly(6.0, 4.0, 10.0, 10.0);
    assert_boolean_identities(&a, &b, 100.0, 100.0, 24.0, "overlapping rects");

    // Pair 2: Concave L-shape and overlapping square.
    let l_shape = vec![
        Point2::new(0.0, 0.0),
        Point2::new(10.0, 0.0),
        Point2::new(10.0, 4.0),
        Point2::new(4.0, 4.0),
        Point2::new(4.0, 10.0),
        Point2::new(0.0, 10.0),
    ]; // area = 100 - 36 = 64
    let sq = rect_poly(2.0, 2.0, 6.0, 6.0); // area = 36
    // Overlap of L-shape with [2,8]x[2,8]:
    //   bottom strip [2,8]x[2,4] = 6*2 = 12
    //   left strip   [2,4]x[4,8] = 2*4 = 8
    //   total overlap = 20.
    assert_boolean_identities(&l_shape, &sq, 64.0, 36.0, 20.0, "L-shape vs square");

    // Pair 3: Strictly nested square (Difference creates a CW hole inside CCW outer!).
    let outer = rect_poly(0.0, 0.0, 20.0, 20.0); // area 400
    let inner = rect_poly(5.0, 5.0, 10.0, 10.0); // area 100
    assert_boolean_identities(&outer, &inner, 400.0, 100.0, 100.0, "nested squares");
    let diff_hole = boolean_polygon_op_single(&outer, &inner, BooleanOp::Difference);
    assert_eq!(
        diff_hole.len(),
        2,
        "Difference of nested square must emit outer + hole"
    );
    assert_near(
        contours_signed_area(&diff_hole),
        300.0,
        1e-6,
        "nested Difference signed area",
    );

    // Pair 4: Adjacent squares sharing a collinear edge [10,10]x[0,10].
    let left_sq = rect_poly(0.0, 0.0, 10.0, 10.0);
    let right_sq = rect_poly(10.0, 0.0, 10.0, 10.0);
    let merged = boolean_polygon_op_single(&left_sq, &right_sq, BooleanOp::Union);
    assert_eq!(
        merged.len(),
        1,
        "adjacent squares should merge into one rectangle"
    );
    assert_near(
        contours_signed_area(&merged),
        200.0,
        1e-6,
        "adjacent Union area",
    );
    let empty_inter = boolean_polygon_op_single(&left_sq, &right_sq, BooleanOp::Intersection);
    assert!(empty_inter.is_empty());

    // Pair 5: Pinch-point squares touching at a single corner (10, 10).
    let bl = rect_poly(0.0, 0.0, 10.0, 10.0);
    let tr = rect_poly(10.0, 10.0, 10.0, 10.0);
    let pinch_union = boolean_polygon_op_single(&bl, &tr, BooleanOp::Union);
    assert_eq!(
        pinch_union.len(),
        2,
        "corner-touching squares yield 2 clean rings"
    );
    assert_near(
        contours_signed_area(&pinch_union),
        200.0,
        1e-6,
        "pinch Union area",
    );
}

fn assert_boolean_identities(
    a: &[Point2],
    b: &[Point2],
    area_a: f64,
    area_b: f64,
    expected_inter: f64,
    label: &str,
) {
    let union = boolean_polygon_op_single(a, b, BooleanOp::Union);
    let inter = boolean_polygon_op_single(a, b, BooleanOp::Intersection);
    let diff = boolean_polygon_op_single(a, b, BooleanOp::Difference);
    let xor = boolean_polygon_op_single(a, b, BooleanOp::Xor);

    let au = contours_signed_area(&union);
    let ai = contours_signed_area(&inter);
    let ad = contours_signed_area(&diff);
    let ax = contours_signed_area(&xor);

    assert_near(ai, expected_inter, 1e-5, &format!("{label} intersection"));
    assert_near(
        au + ai,
        area_a + area_b,
        1e-5,
        &format!("{label}: Area(A|B) + Area(A&B) == Area(A) + Area(B)"),
    );
    assert_near(
        ad + ai,
        area_a,
        1e-5,
        &format!("{label}: Area(A\\B) + Area(A&B) == Area(A)"),
    );
    assert_near(
        ax,
        au - ai,
        1e-5,
        &format!("{label}: Area(A^B) == Area(A|B) - Area(A&B)"),
    );
}

#[test]
fn clipper_winding_normalizer_and_point_in_path() {
    // Nested 3-level contours all initially CCW: outer -> hole -> island.
    let outer = rect_poly(0.0, 0.0, 100.0, 100.0);
    let hole = rect_poly(20.0, 20.0, 60.0, 60.0);
    let island = rect_poly(40.0, 40.0, 20.0, 20.0);
    let norm = normalize_contours_winding(&[outer, hole, island], WindingOrder::Ccw);
    assert_eq!(norm.len(), 3);
    assert_eq!(polygon_winding(&norm[0]), WindingOrder::Ccw);
    assert_eq!(polygon_winding(&norm[1]), WindingOrder::Cw);
    assert_eq!(polygon_winding(&norm[2]), WindingOrder::Ccw);
    // Net signed area = 10000 - 3600 + 400 = 6800.
    assert_near(
        contours_signed_area(&norm),
        6800.0,
        1e-6,
        "nested normalized area",
    );

    // Point-in-path on a curved ellipse and a donut (circle with inner circle hole).
    let circle = VectorPath::from_ellipse(50.0, 50.0, 30.0, 30.0);
    assert!(point_in_path(
        Point2::new(50.0, 50.0),
        &circle,
        FillRule::NonZero,
        0.1
    ));
    assert!(point_in_path(
        Point2::new(75.0, 50.0),
        &circle,
        FillRule::NonZero,
        0.1
    ));
    assert!(!point_in_path(
        Point2::new(85.0, 50.0),
        &circle,
        FillRule::NonZero,
        0.1
    ));

    // Donut with BOTH ellipses same winding: EvenOdd excludes the center, NonZero includes it.
    let mut donut = VectorPath::from_ellipse(50.0, 50.0, 30.0, 30.0);
    donut
        .verbs
        .extend(VectorPath::from_ellipse(50.0, 50.0, 12.0, 12.0).verbs);
    assert!(!point_in_path(
        Point2::new(50.0, 50.0),
        &donut,
        FillRule::EvenOdd,
        0.1
    ));
    assert!(point_in_path(
        Point2::new(50.0, 50.0),
        &donut,
        FillRule::NonZero,
        0.1
    ));
    assert!(point_in_path(
        Point2::new(70.0, 50.0),
        &donut,
        FillRule::EvenOdd,
        0.1
    ));
}

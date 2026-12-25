//! Comprehensive 18-test geometric verification suite for `boolean_pro`.
//!
//! Covers:
//! 1. Exact area conservation (`Area(A ∪ B) + Area(A ∩ B) == Area(A) + Area(B)`)
//! 2. `Xor` symmetry, identity cancellation, and involution (`(A ⊕ B) ⊕ B == A`)
//! 3. Hole subtraction, CW/CCW winding invariants, and island-inside-hole nesting
//! 4. Collinear shared edges, seamless touching union, and identical-operand idempotency
//! 5. `FillRule::NonZero` vs `FillRule::EvenOdd` on concentric rings & self-intersecting pentagram
//! 6. Concave L-shapes and balanced batch `union_many` / `intersection_many`
//! 7. Shewchuk-style adaptive exact `orient2d` and `incircle_adaptive` predicates
//! 8. Outward polygon offsetting (`Miter` + `miter_limit`, `Round`, `Bevel`) exact area bounds
//! 9. Inward polygon deflation, over-deflation loop trimming, and barbell pinch-off splitting
//! 10. Polygon offsetting with holes: hole winding preservation, expansion, shrinkage, and collapse
//! 11. Cubic Bezier analytical extrema, inflections, Loop-Blinn classification, and tight AABB
//! 12. Adaptive 5-point Gauss-Legendre arc length accuracy on `KAPPA_90` circle & exact parabola
//! 13. Inverse arc-length `t(s)` solver accuracy and uniform arc-length Bezier dashing
//! 14. Sederberg-Nishita Bezier-clipping curve-curve & exact curve-line intersections
//! 15. Exact global closest-point projection on quadratic and cubic Beziers
//! 16. Centripetal Catmull-Rom & Cardinal splines (`G^1` continuity and tension extremes)
//! 17. Hobby's smooth aesthetic curve solver & `O(N)` tridiagonal / cyclic Thomas solvers
//! 18. Schneider's least-squares cubic Bezier ink-stroke fitting RMS error & vector simplification.

use std::f64::consts::{PI, TAU};

use crate::renderer::vector_engine::curves::KAPPA_90;

use super::bezier_math::{
    CubicClassification, CubicCurve, PathArcParam, QuadCurve, closest_point_cubic,
    closest_point_quad, dash_cubic_curve, intersect_cubic_cubic, intersect_cubic_line,
};
use super::poly_offset::{EndCapStyle, JoinStyle, offset_polygon, offset_polyline};
use super::spline_fit::{
    CatmullRomParam, HobbyOptions, SchneiderConfig, beziers_to_vector_path,
    cardinal_spline_to_beziers, catmull_rom_to_beziers, fit_hobby_curve, fit_schneider_beziers,
    simplify_rdp, simplify_visvalingam, solve_cyclic_tridiagonal_thomas, solve_tridiagonal_thomas,
};
use super::sweepline_bool::{
    SweepBooleanOptions, boolean_rings_sweepline, incircle_adaptive, orient2d, orient2d_exact,
    orient2d_sign,
};
use super::{
    BooleanEnginePro, BooleanOp, FillRule, MultiPolygon2D, Point2, Poly2D, Ring2D, Winding,
};

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: expected {expected:.10}, got {actual:.10} (diff={diff:.3e} > tol={tol:.3e})"
    );
}

#[test]
fn test_01_area_conservation_overlapping_rectangles() {
    let engine = BooleanEnginePro::new();
    let a = MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 10.0, 10.0));
    let b = MultiPolygon2D::from_poly(Poly2D::from_rect(4.0, 3.0, 10.0, 10.0));

    let union = engine.union(&a, &b);
    let inter = engine.intersection(&a, &b);
    let diff_ab = engine.difference(&a, &b);
    let diff_ba = engine.difference(&b, &a);

    assert!(union.validate().is_ok());
    assert!(inter.validate().is_ok());
    assert!(diff_ab.validate().is_ok());
    assert!(diff_ba.validate().is_ok());

    // Exact overlap is [4, 10] x [3, 10] = 6 * 7 = 42.
    assert_approx(inter.area(), 42.0, 1e-7, "rect intersection area");
    assert_approx(union.area(), 158.0, 1e-7, "rect union area");
    assert_approx(diff_ab.area(), 58.0, 1e-7, "rect A\\B area");
    assert_approx(diff_ba.area(), 58.0, 1e-7, "rect B\\A area");
    assert_approx(
        union.area() + inter.area(),
        a.area() + b.area(),
        1e-7,
        "rect area conservation",
    );

    // Non-axis-aligned diamond overlapping square: diagonals 12 x 12 => area 72.
    let diamond = MultiPolygon2D::from_poly(Poly2D::from_tuples(&[
        (5.0, -1.0),
        (11.0, 5.0),
        (5.0, 11.0),
        (-1.0, 5.0),
    ]));
    assert_approx(diamond.area(), 72.0, 1e-7, "diamond area");

    let u2 = engine.union(&a, &diamond);
    let i2 = engine.intersection(&a, &diamond);
    let d2 = engine.difference(&a, &diamond);

    assert!(u2.validate().is_ok());
    assert!(i2.validate().is_ok());
    assert_approx(
        u2.area() + i2.area(),
        a.area() + diamond.area(),
        1e-6,
        "diamond+square area conservation",
    );
    assert_approx(
        d2.area() + i2.area(),
        a.area(),
        1e-6,
        "diamond+square difference conservation",
    );
}

#[test]
fn test_02_xor_symmetry_and_involution() {
    let engine = BooleanEnginePro::new();
    let a = MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 10.0, 10.0));
    let b = MultiPolygon2D::from_poly(Poly2D::from_rect(4.0, 3.0, 10.0, 10.0));

    let xor_ab = engine.xor(&a, &b);
    let xor_ba = engine.xor(&b, &a);
    let union = engine.union(&a, &b);
    let inter = engine.intersection(&a, &b);

    assert!(xor_ab.validate().is_ok());
    assert!(xor_ba.validate().is_ok());

    assert_approx(xor_ab.area(), 116.0, 1e-7, "A xor B area");
    assert_approx(xor_ab.area(), xor_ba.area(), 1e-7, "xor symmetry");
    assert_approx(
        xor_ab.area(),
        union.area() - inter.area(),
        1e-7,
        "xor == union - intersection",
    );

    // Self-XOR must cancel completely.
    let xor_self = engine.xor(&a, &a);
    assert!(xor_self.is_empty(), "A xor A must be empty");

    // Involution: (A xor B) xor B == A.
    let recovered_a = engine.xor(&xor_ab, &b);
    assert!(recovered_a.validate().is_ok());
    assert_approx(recovered_a.area(), a.area(), 1e-6, "(A xor B) xor B == A");
    assert_approx(
        engine.symmetric_difference_area(&recovered_a, &a),
        0.0,
        1e-6,
        "L1 distance to recovered A",
    );
}

#[test]
fn test_03_hole_subtraction_and_nested_island() {
    let engine = BooleanEnginePro::new();
    let outer = MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 20.0, 20.0));
    let cutout = MultiPolygon2D::from_poly(Poly2D::from_rect(5.0, 5.0, 10.0, 10.0));

    let frame = engine.difference(&outer, &cutout);
    assert!(frame.validate().is_ok());
    assert_eq!(frame.len(), 1, "frame must be a single polygon with 1 hole");
    assert_eq!(frame.polygons[0].holes.len(), 1, "frame must have 1 hole");
    assert_eq!(frame.polygons[0].outer.winding(), Winding::Ccw);
    assert_eq!(frame.polygons[0].holes[0].winding(), Winding::Cw);
    assert_approx(frame.area(), 300.0, 1e-7, "frame net area");
    assert!(frame.contains_point(Point2::new(2.0, 2.0)));
    assert!(!frame.contains_point(Point2::new(10.0, 10.0)));

    // Union an island strictly inside the hole: creates a 2-polygon nested hierarchy.
    let island = MultiPolygon2D::from_poly(Poly2D::from_rect(8.0, 8.0, 4.0, 4.0));
    let with_island = engine.union(&frame, &island);
    assert!(with_island.validate().is_ok());
    assert_eq!(with_island.len(), 2, "frame + inner island = 2 polygons");
    assert_approx(with_island.area(), 316.0, 1e-7, "frame + island area");
    assert!(with_island.contains_point(Point2::new(10.0, 10.0)));
    assert!(!with_island.contains_point(Point2::new(6.0, 6.0)));
}

#[test]
fn test_04_collinear_shared_edges_and_identity_ops() {
    let engine = BooleanEnginePro::new();
    let left = MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 10.0, 10.0));
    let right = MultiPolygon2D::from_poly(Poly2D::from_rect(10.0, 0.0, 10.0, 10.0));

    // Touching along x = 10: Union fuses seamlessly into one 20x10 rectangle without internal seam.
    let fused = engine.union(&left, &right);
    assert!(fused.validate().is_ok());
    assert_eq!(fused.len(), 1);
    assert_eq!(fused.hole_count(), 0);
    assert_eq!(fused.polygons[0].outer.len(), 4);
    assert_approx(fused.area(), 200.0, 1e-7, "fused touching squares");

    // Touching intersection is empty (zero-area shared edge is pruned).
    let inter = engine.intersection(&left, &right);
    assert!(inter.is_empty(), "shared-edge intersection must be empty");

    // Difference leaves `left` intact.
    let diff = engine.difference(&left, &right);
    assert_approx(diff.area(), 100.0, 1e-7, "touching difference area");

    // Identical operand idempotency & cancellation.
    assert_approx(engine.union(&left, &left).area(), 100.0, 1e-7, "A U A");
    assert_approx(
        engine.intersection(&left, &left).area(),
        100.0,
        1e-7,
        "A n A",
    );
    assert!(
        engine.difference(&left, &left).is_empty(),
        "A \\ A == empty"
    );
}

#[test]
fn test_05_fill_rules_nonzero_vs_evenodd() {
    // Case A: Two concentric CCW rings (winding = +2 inside inner square).
    let r_outer = Ring2D::from_tuples(&[(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]);
    let r_inner = Ring2D::from_tuples(&[(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)]);

    let res_nz = boolean_rings_sweepline(
        &[r_outer.clone(), r_inner.clone()],
        &[],
        BooleanOp::Union,
        SweepBooleanOptions {
            fill_rule: FillRule::NonZero,
            ..SweepBooleanOptions::default()
        },
    );
    let res_eo = boolean_rings_sweepline(
        &[r_outer, r_inner],
        &[],
        BooleanOp::Union,
        SweepBooleanOptions {
            fill_rule: FillRule::EvenOdd,
            ..SweepBooleanOptions::default()
        },
    );

    assert_approx(res_nz.area(), 100.0, 1e-7, "concentric NonZero area");
    assert_approx(res_eo.area(), 64.0, 1e-7, "concentric EvenOdd area");
    assert_eq!(res_eo.hole_count(), 1, "EvenOdd creates inner hole");

    // Case B: Self-intersecting 5-pointed pentagram star (winding +2 in central pentagon).
    let radius = 10.0;
    let mut star_pts = Vec::with_capacity(5);
    for k in 0..5 {
        let idx = (k * 2) % 5;
        let angle = TAU * (idx as f64) / 5.0;
        let (s, c) = angle.sin_cos();
        star_pts.push(Point2::new(radius * c, radius * s));
    }
    let pentagram = Ring2D::from_points(star_pts);

    let star_nz = boolean_rings_sweepline(
        std::slice::from_ref(&pentagram),
        &[],
        BooleanOp::Union,
        SweepBooleanOptions {
            fill_rule: FillRule::NonZero,
            ..SweepBooleanOptions::default()
        },
    );
    let star_eo = boolean_rings_sweepline(
        &[pentagram],
        &[],
        BooleanOp::Union,
        SweepBooleanOptions {
            fill_rule: FillRule::EvenOdd,
            ..SweepBooleanOptions::default()
        },
    );

    // Exact area of the central regular pentagon carved out by EvenOdd:
    let r_inner_pent = radius * (2.0 * PI / 5.0).cos() / (PI / 5.0).cos();
    let expected_pent_area = 2.5 * r_inner_pent * r_inner_pent * (2.0 * PI / 5.0).sin();
    assert_approx(
        star_nz.area() - star_eo.area(),
        expected_pent_area,
        1e-5,
        "pentagram NonZero - EvenOdd == inner pentagon area",
    );
}

#[test]
fn test_06_concave_l_shapes_and_batch_union_intersection() {
    let engine = BooleanEnginePro::new();

    // Concave L-shape A: [0,10]x[0,10] minus [4,10]x[4,10] => area 64.
    let l_a = MultiPolygon2D::from_poly(Poly2D::from_tuples(&[
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 4.0),
        (4.0, 4.0),
        (4.0, 10.0),
        (0.0, 10.0),
    ]));
    // Concave inverted L-shape B: [3,13]x[3,13] minus [3,9]x[3,9] => area 64.
    let l_b = MultiPolygon2D::from_poly(Poly2D::from_tuples(&[
        (9.0, 3.0),
        (13.0, 3.0),
        (13.0, 13.0),
        (3.0, 13.0),
        (3.0, 9.0),
        (9.0, 9.0),
    ]));

    assert_approx(l_a.area(), 64.0, 1e-7, "L_A area");
    assert_approx(l_b.area(), 64.0, 1e-7, "L_B area");

    let u = engine.union(&l_a, &l_b);
    let i = engine.intersection(&l_a, &l_b);
    assert!(u.validate().is_ok());
    assert!(i.validate().is_ok());
    // Overlap consists of two disjoint 1x1 squares: [9,10]x[3,4] and [3,4]x[9,10] => area 2.0!
    assert_approx(i.area(), 2.0, 1e-6, "interlocking L-shapes intersection");
    assert_approx(u.area(), 126.0, 1e-6, "interlocking L-shapes union");
    assert_eq!(
        u.hole_count(),
        1,
        "interlocking L-shapes enclose central hole"
    );

    // Batch union_many of 4 overlapping 4x4 squares: 4*16 - 3*4 = 52.
    let chain: Vec<MultiPolygon2D> = (0..4)
        .map(|k| MultiPolygon2D::from_poly(Poly2D::from_rect((k as f64) * 3.0, 0.0, 4.0, 4.0)))
        .collect();
    let batch_u = engine.union_many(&chain);
    assert_approx(batch_u.area(), 52.0, 1e-6, "union_many chain area");

    // Batch intersection_many of 3 overlapping squares: [4, 8] x [4, 8] = 16.
    let triple = vec![
        MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 10.0, 10.0)),
        MultiPolygon2D::from_poly(Poly2D::from_rect(2.0, 2.0, 10.0, 10.0)),
        MultiPolygon2D::from_poly(Poly2D::from_rect(4.0, 4.0, 4.0, 4.0)),
    ];
    let batch_i = engine.intersection_many(&triple);
    assert_approx(batch_i.area(), 16.0, 1e-6, "intersection_many area");
}

#[test]
fn test_07_shewchuk_exact_orient2d_and_incircle_predicates() {
    // Exact dyadic collinear triple must return exact 0.0.
    let p0 = Point2::new(0.25, 0.5);
    let p1 = Point2::new(0.5, 1.0);
    let p2 = Point2::new(1.0, 2.0);
    assert_eq!(orient2d_sign(p0, p1, p2), 0);
    assert_approx(orient2d_exact(p0, p1, p2), 0.0, 0.0, "exact collinear");

    // Tiny perturbation (1e-15) on a diagonal line where naive floating-point loses bits:
    let a = Point2::new(0.0, 0.0);
    let b = Point2::new(1.0, 1.0);
    let c_right = Point2::new(1.0 + 1e-15, 1.0);
    let c_left = Point2::new(1.0, 1.0 + 1e-15);

    assert_eq!(orient2d_sign(a, b, c_right), -1, "1e-15 right turn");
    assert_eq!(orient2d_sign(a, b, c_left), 1, "1e-15 left turn");
    assert!(orient2d(a, b, c_right) < 0.0);
    assert!(orient2d(a, b, c_left) > 0.0);

    // Exact antisymmetry under swapping two arguments.
    let q0 = Point2::new(123_456.125, -789_012.25);
    let q1 = Point2::new(123_457.125, -789_011.25);
    let q2 = Point2::new(123_458.125, -789_010.25 + 1e-10);
    assert_eq!(orient2d_sign(q0, q1, q2), -orient2d_sign(q0, q2, q1));

    // Adaptive incircle on unit circle CCW triangle (1,0), (0,1), (-1,0).
    let t0 = Point2::new(1.0, 0.0);
    let t1 = Point2::new(0.0, 1.0);
    let t2 = Point2::new(-1.0, 0.0);
    assert!(incircle_adaptive(t0, t1, t2, Point2::new(0.0, 0.0)) > 0.0);
    assert_approx(
        incircle_adaptive(t0, t1, t2, Point2::new(0.0, -1.0)),
        0.0,
        1e-15,
        "cocircular point",
    );
    assert!(incircle_adaptive(t0, t1, t2, Point2::new(0.0, -1.5)) < 0.0);
}

#[test]
fn test_08_polygon_offset_outward_miter_round_bevel_area_bounds() {
    let square = Poly2D::from_rect(0.0, 0.0, 10.0, 10.0);
    let delta = 2.0;

    let miter = offset_polygon(&square, delta, JoinStyle::miter(4.0));
    let round = offset_polygon(&square, delta, JoinStyle::round(0.002));
    let bevel = offset_polygon(&square, delta, JoinStyle::bevel());

    assert!(miter.validate().is_ok());
    assert!(round.validate().is_ok());
    assert!(bevel.validate().is_ok());

    // Exact analytical outward offset areas for 10x10 square + delta=2:
    // - Miter: (10 + 4)^2 = 196.0
    // - Round: 100 + 4*(10*2) + pi*(2^2) = 180 + 4*pi ≈ 192.56637
    // - Bevel: 100 + 4*(10*2) + 4*(0.5*2*2) = 188.0
    assert_approx(miter.area(), 196.0, 1e-5, "miter outward offset area");
    assert_approx(
        round.area(),
        180.0 + 4.0 * PI,
        0.02,
        "round outward offset area",
    );
    assert_approx(bevel.area(), 188.0, 1e-5, "bevel outward offset area");

    assert!(
        bevel.area() < round.area() && round.area() < miter.area(),
        "must satisfy Area(Bevel) < Area(Round) < Area(Miter)"
    );

    // Acute triangle: tight miter_limit clips spike compared to generous miter_limit.
    let needle = Poly2D::from_tuples(&[(0.0, 0.0), (20.0, 0.0), (0.0, 2.0)]);
    let clipped = offset_polygon(&needle, 1.0, JoinStyle::miter(2.0));
    let unclipped = offset_polygon(&needle, 1.0, JoinStyle::miter(50.0));
    assert!(clipped.area() < unclipped.area() - 1.0);
}

#[test]
fn test_09_polygon_offset_inward_deflation_and_over_deflation() {
    let square = Poly2D::from_rect(0.0, 0.0, 10.0, 10.0);

    // Valid deflation: 10x10 deflated by -2 => 6x6 = 36.
    let shrunk = offset_polygon(&square, -2.0, JoinStyle::miter(4.0));
    assert!(shrunk.validate().is_ok());
    assert_eq!(shrunk.len(), 1);
    assert_approx(shrunk.area(), 36.0, 1e-5, "square inward deflation area");

    // Over-deflation past medial axis: negative-area inverted loop must vanish!
    let collapsed = offset_polygon(&square, -6.0, JoinStyle::miter(4.0));
    assert!(
        collapsed.is_empty(),
        "over-deflated square must collapse to empty"
    );

    // Barbell: two 10x10 heads joined by a 2-unit-high neck at y in [4, 6].
    // Deflating by -1.5 erases the neck and splits into two clean 7x7 islands (total area 98).
    let barbell = Poly2D::from_tuples(&[
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 4.0),
        (14.0, 4.0),
        (14.0, 0.0),
        (24.0, 0.0),
        (24.0, 10.0),
        (14.0, 10.0),
        (14.0, 6.0),
        (10.0, 6.0),
        (10.0, 10.0),
        (0.0, 10.0),
    ]);
    let split = offset_polygon(&barbell, -1.5, JoinStyle::miter(4.0));
    assert!(split.validate().is_ok());
    assert_eq!(split.len(), 2, "deflated barbell must split into 2 islands");
    assert_approx(split.area(), 98.0, 1e-4, "deflated barbell area");

    // Open polyline buffering sanity check: straight segment of length 10 with radius 2, Butt caps => 10*4 = 40.
    let stroke = offset_polyline(
        &[Point2::new(0.0, 0.0), Point2::new(10.0, 0.0)],
        2.0,
        JoinStyle::bevel(),
        EndCapStyle::Butt,
    );
    assert_approx(stroke.area(), 40.0, 1e-5, "butt-capped segment stroke area");
}

#[test]
fn test_10_polygon_offset_hole_winding_preservation_and_collapse() {
    let outer = Ring2D::from_tuples(&[(0.0, 0.0), (20.0, 0.0), (20.0, 20.0), (0.0, 20.0)]);
    let hole = Ring2D::from_tuples(&[(6.0, 6.0), (6.0, 14.0), (14.0, 14.0), (14.0, 6.0)]);
    let washer = Poly2D::new(outer, vec![hole]);
    assert_approx(washer.area(), 336.0, 1e-7, "initial washer area");

    // Deflate by -2: outer shrinks to [2,18] (256), hole expands to [4,16] (144) => net 112.
    let deflated = offset_polygon(&washer, -2.0, JoinStyle::miter(4.0));
    assert!(deflated.validate().is_ok());
    assert_eq!(deflated.len(), 1);
    assert_eq!(deflated.polygons[0].holes.len(), 1);
    assert_eq!(deflated.polygons[0].outer.winding(), Winding::Ccw);
    assert_eq!(deflated.polygons[0].holes[0].winding(), Winding::Cw);
    assert_approx(deflated.area(), 112.0, 1e-5, "deflated washer area");

    // Inflate by +2: outer grows to [-2,22] (576), hole shrinks to [8,12] (16) => net 560.
    let inflated = offset_polygon(&washer, 2.0, JoinStyle::miter(4.0));
    assert!(inflated.validate().is_ok());
    assert_eq!(inflated.len(), 1);
    assert_eq!(inflated.polygons[0].holes.len(), 1);
    assert_eq!(inflated.polygons[0].outer.winding(), Winding::Ccw);
    assert_eq!(inflated.polygons[0].holes[0].winding(), Winding::Cw);
    assert_approx(inflated.area(), 560.0, 1e-5, "inflated washer area");

    // Inflate by +5: 8x8 hole completely closes up -> solid 30x30 = 900 with 0 holes!
    let closed = offset_polygon(&washer, 5.0, JoinStyle::miter(4.0));
    assert!(closed.validate().is_ok());
    assert_eq!(closed.len(), 1);
    assert_eq!(closed.polygons[0].holes.len(), 0);
    assert_approx(closed.area(), 900.0, 1e-5, "hole-collapsed inflated area");
}

#[test]
fn test_11_bezier_extrema_inflections_and_tight_aabb() {
    // Symmetric S-curve with exact inflection at t = 0.5 and extrema at t = 0.5 ± 1/(2*sqrt(3)).
    let s_curve = CubicCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(1.0, 3.0),
        Point2::new(2.0, -3.0),
        Point2::new(3.0, 0.0),
    );

    assert_eq!(s_curve.classify(), CubicClassification::Serpentine);

    let infl = s_curve.inflections();
    assert_eq!(infl.len(), 1, "symmetric S-curve has 1 real inflection");
    assert_approx(infl[0], 0.5, 1e-11, "inflection parameter");

    let ext = s_curve.extrema();
    assert_eq!(ext.len(), 2, "symmetric S-curve has 2 y-extrema");
    let offset = 1.0 / (2.0 * 3.0_f64.sqrt());
    assert_approx(ext[0], 0.5 - offset, 1e-11, "first y-extremum");
    assert_approx(ext[1], 0.5 + offset, 1e-11, "second y-extremum");

    let expected_y_peak = 3.0_f64.sqrt() * 0.5;
    let tight = s_curve.tight_bbox();
    let ctrl = s_curve.control_bbox();

    assert_approx(tight.min_x, 0.0, 1e-11, "tight min_x");
    assert_approx(tight.max_x, 3.0, 1e-11, "tight max_x");
    assert_approx(tight.min_y, -expected_y_peak, 1e-11, "tight min_y");
    assert_approx(tight.max_y, expected_y_peak, 1e-11, "tight max_y");
    assert!(
        tight.area() < ctrl.area() * 0.4,
        "tight AABB must be much tighter than control hull AABB"
    );

    // Verify de Casteljau subdivision reproduces the exact original curve.
    let (left, right) = s_curve.split(0.35);
    assert_approx(
        left.eval(1.0).distance(s_curve.eval(0.35)),
        0.0,
        1e-12,
        "split join left",
    );
    assert_approx(
        right.eval(0.0).distance(s_curve.eval(0.35)),
        0.0,
        1e-12,
        "split join right",
    );
    assert_approx(
        left.eval(0.5).distance(s_curve.eval(0.175)),
        0.0,
        1e-12,
        "left subcurve point",
    );
}

#[test]
fn test_12_gauss_legendre_5_arc_length_circle_and_parabola_accuracy() {
    // 1. Exact analytical parabola y = x^2 for x in [0, 1]:
    //    QuadBezier (0,0) - (0.5,0) - (1,1) has exact x(t) = t, y(t) = t^2!
    //    Exact arc length = 0.5 * sqrt(5) + 0.25 * asinh(2).
    let quad_parabola = QuadCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.5, 0.0),
        Point2::new(1.0, 1.0),
    );
    let cubic_parabola = quad_parabola.elevate_to_cubic();
    let exact_parabola_len = 0.5 * 5.0_f64.sqrt() + 0.25 * 2.0_f64.asinh();

    assert_approx(
        quad_parabola.arc_length(1e-12),
        exact_parabola_len,
        1e-11,
        "GL5 quad parabola arc length",
    );
    assert_approx(
        cubic_parabola.arc_length(1e-12),
        exact_parabola_len,
        1e-11,
        "GL5 cubic parabola arc length",
    );

    // 2. 4-segment KAPPA_90 cubic Bezier circle of radius R = 10.0:
    let r = 10.0;
    let k = r * KAPPA_90;
    let q_arc = CubicCurve::new(
        Point2::new(r, 0.0),
        Point2::new(r, k),
        Point2::new(k, r),
        Point2::new(0.0, r),
    );
    let circle_len = 4.0 * q_arc.arc_length(1e-12);
    let exact_circ = TAU * r;
    let rel_err = (circle_len - exact_circ).abs() / exact_circ;
    assert!(
        rel_err < 3e-4,
        "KAPPA_90 circle GL5 circumference relative error too large: {rel_err:.6e}"
    );
}

#[test]
fn test_13_inverse_arc_length_t_of_s_and_uniform_dashing() {
    // Strongly non-uniform speed cubic (very slow near t=0, fast in the middle).
    let c = CubicCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.0, 0.2),
        Point2::new(12.0, 0.2),
        Point2::new(12.0, 10.0),
    );
    let total = c.arc_length(1e-12);

    for step in 1..10 {
        let target_s = total * (step as f64) / 10.0;
        let t = c.t_at_arc_length(target_s, 1e-10);
        let actual_s = c.arc_length_range(0.0, t, 1e-12);
        assert_approx(actual_s, target_s, 1e-8, "inverse arc-length t(s)");
    }

    // Uniform arc-length dashing with [2.0, 1.0] pattern.
    let dashes = dash_cubic_curve(&c, &[2.0, 1.0], 0.0, 1e-9);
    assert!(dashes.len() >= 5, "expected multiple uniform dashes");
    for dash in &dashes[..dashes.len() - 1] {
        assert_approx(dash.arc_length(1e-10), 2.0, 1e-6, "uniform dash arc length");
    }

    // Multi-segment PathArcParam text-on-path check.
    let path = beziers_to_vector_path(&[c], false);
    let param = PathArcParam::from_vector_path(&path, 1e-9);
    assert_approx(param.total_length(), total, 1e-8, "PathArcParam length");
    let mid_sample = param.sample_at_arc_length(total * 0.5, 1e-9).unwrap();
    assert_approx(mid_sample.tangent.length(), 1.0, 1e-12, "unit tangent");
}

#[test]
fn test_14_bezier_clipping_curve_curve_and_line_intersections() {
    // 1. Symmetric transverse X-crossing at exact (2.0, 2.0), t_a = 0.5, t_b = 0.5.
    let a = CubicCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(0.0, 4.0),
        Point2::new(4.0, 0.0),
        Point2::new(4.0, 4.0),
    );
    let b = CubicCurve::new(
        Point2::new(0.0, 4.0),
        Point2::new(4.0, 4.0),
        Point2::new(0.0, 0.0),
        Point2::new(4.0, 0.0),
    );
    let hits = intersect_cubic_cubic(&a, &b, 1e-9);
    assert_eq!(hits.len(), 1, "expected exactly 1 transverse intersection");
    assert_approx(hits[0].t_a, 0.5, 1e-7, "t_a");
    assert_approx(hits[0].t_b, 0.5, 1e-7, "t_b");
    assert_approx(hits[0].point.x, 2.0, 1e-7, "hit x");
    assert_approx(hits[0].point.y, 2.0, 1e-7, "hit y");

    // 2. Two-intersection lens between opposing arches.
    let arch_up = CubicCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(1.0, 4.0),
        Point2::new(3.0, 4.0),
        Point2::new(4.0, 0.0),
    );
    let arch_dn = CubicCurve::new(
        Point2::new(0.0, 2.0),
        Point2::new(1.0, -2.0),
        Point2::new(3.0, -2.0),
        Point2::new(4.0, 2.0),
    );
    let lens_hits = intersect_cubic_cubic(&arch_up, &arch_dn, 1e-9);
    assert_eq!(lens_hits.len(), 2, "opposing arches must intersect twice");
    for h in &lens_hits {
        let pa = arch_up.eval(h.t_a);
        let pb = arch_dn.eval(h.t_b);
        assert_approx(pa.distance(pb), 0.0, 1e-7, "lens intersection residual");
        assert_approx(h.point.y, 1.0, 1e-6, "symmetric lens y == 1.0");
    }

    // 3. Exact curve-line intersection: S-curve crosses y = 0 at 3 points (0, 1.5, 3).
    let wave = CubicCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(1.0, 6.0),
        Point2::new(2.0, -6.0),
        Point2::new(3.0, 0.0),
    );
    let line_hits =
        intersect_cubic_line(&wave, Point2::new(-1.0, 0.0), Point2::new(4.0, 0.0), 1e-9);
    assert_eq!(line_hits.len(), 3, "S-curve must cross y=0 three times");
    assert_approx(line_hits[0].point.x, 0.0, 1e-7, "wave root 0");
    assert_approx(line_hits[1].point.x, 1.5, 1e-7, "wave root 1");
    assert_approx(line_hits[2].point.x, 3.0, 1e-7, "wave root 2");
}

#[test]
fn test_15_bezier_closest_point_projection() {
    let cubic = CubicCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(2.0, 8.0),
        Point2::new(8.0, -4.0),
        Point2::new(10.0, 2.0),
    );

    // Offset a point along the normal at t = 0.37 by a small distance so t = 0.37 is the unique
    // global closest projection.
    let t_true = 0.37;
    let foot = cubic.eval(t_true);
    let nrm = cubic.normal(t_true);
    let query = foot + nrm * 0.4;

    let res = closest_point_cubic(&cubic, query);
    assert_approx(res.t, t_true, 1e-7, "cubic closest t");
    assert_approx(res.distance, 0.4, 1e-7, "cubic closest distance");

    // Verify exact orthogonality (B(t) - query) · B'(t) == 0.
    let ortho = (res.point - query).dot(cubic.deriv1(res.t));
    assert_approx(ortho, 0.0, 1e-7, "cubic projection orthogonality");

    // Verify global optimality against dense 2,000-point brute force for an arbitrary query.
    let far_query = Point2::new(5.2, 4.7);
    let res_far = closest_point_cubic(&cubic, far_query);
    let mut brute_min = f64::INFINITY;
    for i in 0..=2000 {
        let d = cubic.eval((i as f64) / 2000.0).distance(far_query);
        if d < brute_min {
            brute_min = d;
        }
    }
    assert!(
        res_far.distance <= brute_min + 1e-9,
        "closest_point_cubic must beat or match dense brute force"
    );

    // Exact analytical QuadCurve closest point.
    let quad = QuadCurve::new(
        Point2::new(0.0, 0.0),
        Point2::new(5.0, 10.0),
        Point2::new(10.0, 0.0),
    );
    let q_res = closest_point_quad(&quad, Point2::new(5.0, 8.0));
    assert_approx(q_res.t, 0.5, 1e-9, "quad apex closest t");
    assert_approx(q_res.distance, 3.0, 1e-9, "quad apex closest distance");
}

#[test]
fn test_16_catmull_rom_and_cardinal_splines() {
    // Non-uniformly spaced waypoints (short span followed by long span).
    let pts = vec![
        Point2::new(0.0, 0.0),
        Point2::new(1.0, 0.5),
        Point2::new(1.2, 0.6),
        Point2::new(8.0, 4.0),
        Point2::new(12.0, -1.0),
    ];

    let cr = catmull_rom_to_beziers(&pts, CatmullRomParam::Centripetal, false);
    assert_eq!(cr.len(), pts.len() - 1);

    // Exact waypoint interpolation and G^1 tangent continuity across all interior knots.
    for (i, seg) in cr.iter().enumerate() {
        assert_approx(seg.p0.distance(pts[i]), 0.0, 1e-12, "CR start knot");
        assert_approx(seg.p3.distance(pts[i + 1]), 0.0, 1e-12, "CR end knot");
    }
    for pair in cr.windows(2) {
        let t_end = pair[0].tangent(1.0);
        let t_start = pair[1].tangent(0.0);
        assert!(
            t_end.dot(t_start) > 0.999_999,
            "Catmull-Rom must be G^1 continuous at interior knots"
        );
    }

    // Cardinal spline with tension = 1.0 must degenerate to straight segments.
    let stiff = cardinal_spline_to_beziers(&pts, 1.0, false);
    assert_eq!(stiff.len(), pts.len() - 1);
    for seg in &stiff {
        assert_approx(seg.flatness(), 0.0, 1e-12, "tension=1.0 straightness");
    }
}

#[test]
fn test_17_hobby_smooth_curve_and_thomas_tridiagonal_solvers() {
    // 1. Verify O(N) Thomas tridiagonal solver & cyclic Sherman-Morrison residual < 1e-11.
    let n = 10usize;
    let lower = vec![1.0; n];
    let diag = vec![4.0; n];
    let upper = vec![1.0; n];
    let rhs: Vec<f64> = (0..n).map(|i| ((i + 1) as f64).sin()).collect();

    let x_open = solve_tridiagonal_thomas(&lower, &diag, &upper, &rhs).unwrap();
    for i in 0..n {
        let mut ax = diag[i] * x_open[i];
        if i > 0 {
            ax += lower[i] * x_open[i - 1];
        }
        if i + 1 < n {
            ax += upper[i] * x_open[i + 1];
        }
        assert_approx(ax, rhs[i], 1e-11, "Thomas tridiagonal residual");
    }

    let x_cyc = solve_cyclic_tridiagonal_thomas(&lower, &diag, &upper, &rhs).unwrap();
    for i in 0..n {
        let prev = (i + n - 1) % n;
        let next = (i + 1) % n;
        let ax = lower[i] * x_cyc[prev] + diag[i] * x_cyc[i] + upper[i] * x_cyc[next];
        assert_approx(ax, rhs[i], 1e-11, "Cyclic Sherman-Morrison residual");
    }

    // 2. Closed Hobby curve through a regular square of circumradius R = 10.0 reproduces a
    //    smooth KAPPA_90 circle!
    let r = 10.0;
    let square_knots = vec![
        Point2::new(r, 0.0),
        Point2::new(0.0, r),
        Point2::new(-r, 0.0),
        Point2::new(0.0, -r),
    ];
    let closed_hobby = fit_hobby_curve(
        &square_knots,
        HobbyOptions {
            closed: true,
            ..HobbyOptions::default()
        },
    );
    assert_eq!(closed_hobby.len(), 4);
    for (i, seg) in closed_hobby.iter().enumerate() {
        let next = (i + 1) % 4;
        assert_approx(seg.p0.distance(square_knots[i]), 0.0, 1e-12, "Hobby knot");
        let mid_radius = seg.eval(0.5).length();
        assert_approx(
            mid_radius,
            r,
            0.01,
            "closed Hobby square approximates circle",
        );
        let t_end = seg.tangent(1.0);
        let t_next = closed_hobby[next].tangent(0.0);
        assert!(t_end.dot(t_next) > 0.999_999, "closed Hobby G^1 continuity");
    }

    // 3. Open Hobby spline on a 5-point wave.
    let wave_knots = vec![
        Point2::new(0.0, 0.0),
        Point2::new(3.0, 4.0),
        Point2::new(6.0, 0.0),
        Point2::new(9.0, -4.0),
        Point2::new(12.0, 0.0),
    ];
    let open_hobby = fit_hobby_curve(&wave_knots, HobbyOptions::default());
    assert_eq!(open_hobby.len(), 4);
    for pair in open_hobby.windows(2) {
        assert!(pair[0].tangent(1.0).dot(pair[1].tangent(0.0)) > 0.999_999);
    }
}

#[test]
fn test_18_schneider_ink_stroke_fitting_rms_error_and_simplification() {
    // Synthetic hand-drawn HWP ink stroke: 90 samples along a smooth sine wave.
    let mut wave_ink = Vec::with_capacity(90);
    for i in 0..90 {
        let x = (i as f64) * 0.4;
        let y = 12.0 * (x * 0.25).sin();
        wave_ink.push(Point2::new(x, y));
    }

    let report = fit_schneider_beziers(
        &wave_ink,
        SchneiderConfig {
            max_error: 0.2,
            corner_angle_rad: Some(PI * 0.45),
            ..SchneiderConfig::default()
        },
    );

    assert!(
        !report.curves.is_empty() && report.curves.len() <= 16,
        "expected compact Bezier representation, got {} curves",
        report.curves.len()
    );
    assert!(
        report.max_error <= 0.25,
        "Schneider max_error exceeded bound: {:.4}",
        report.max_error
    );
    assert!(
        report.rms_error <= 0.12,
        "Schneider rms_error too high: {:.4}",
        report.rms_error
    );
    assert!(
        report.compression_ratio >= 5.0,
        "expected >=5x compression on 90-point ink stroke, got {:.2}",
        report.compression_ratio
    );

    // Sharp-cornered L-stroke: corner detector must preserve the 90-degree corner accurately.
    let mut l_ink = Vec::new();
    for i in 0..30 {
        l_ink.push(Point2::new(i as f64, 0.0));
    }
    for i in 1..30 {
        l_ink.push(Point2::new(29.0, i as f64));
    }
    let l_report = fit_schneider_beziers(&l_ink, SchneiderConfig::default());
    assert!(
        l_report.rms_error < 1e-4,
        "sharp L-stroke fit must be exact"
    );
    let path = beziers_to_vector_path(&l_report.curves, false);
    assert!(path.is_finite() && !path.is_empty());

    // Vector simplification: RDP and Visvalingam-Whyatt both compress the 90-point wave cleanly.
    let rdp = simplify_rdp(&wave_ink, 0.5, false);
    let vw = simplify_visvalingam(&wave_ink, 0.5, false);
    assert!(rdp.len() < wave_ink.len() / 2);
    assert!(vw.len() < wave_ink.len() / 2);
    assert_approx(
        rdp[0].distance(wave_ink[0]),
        0.0,
        1e-12,
        "RDP preserves start",
    );
    assert_approx(
        rdp.last().unwrap().distance(*wave_ink.last().unwrap()),
        0.0,
        1e-12,
        "RDP preserves end",
    );
}

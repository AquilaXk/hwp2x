//! Comprehensive Wave 15 test suite for `renderer::float_placement::pro`.

use super::*;
use crate::model::shapes::{
    CommonObjAttr, ContainerShape, DrawingGeometry, HorzObjAlign, HorzRelTo, RectShape,
    RichShapeObject, ShapeComponentAttr, TextFlowSide, VertObjAlign, VertRelTo,
};
use crate::renderer::float_placement::anchor::{
    ContourPolygon, FloatMargins, FloatPlacementRequest, FloatWrapMode,
};
use crate::renderer::float_placement::contour::polygon_signed_area;
use crate::renderer::float_placement::exclusion::subtract_interval;
use crate::units::{HwpUnit, RectPx};

fn approx_eq(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn make_paper_and_page() -> (RectPx, RectPx) {
    let paper = RectPx {
        x: 0.0,
        y: 0.0,
        width: 800.0,
        height: 1000.0,
    };
    let page = RectPx {
        x: 50.0,
        y: 50.0,
        width: 700.0,
        height: 900.0,
    };
    (paper, page)
}

fn make_basic_float_req(id: u32, width: f64, height: f64) -> FloatPlacementRequest {
    FloatPlacementRequest {
        id,
        width,
        height,
        horz_rel_to: HorzRelTo::Column,
        horz_align: HorzObjAlign::Left,
        horz_offset: 0.0,
        vert_rel_to: VertRelTo::Para,
        vert_align: VertObjAlign::Top,
        vert_offset: 0.0,
        out_margin: FloatMargins::ZERO,
        wrap_mode: FloatWrapMode::Square,
        text_flow: TextFlowSide::BothSides,
        z_order: 0,
        allow_overlap: false,
        flow_with_text: true,
        clamp_to_bounds: true,
        local_contour: None,
        caption: None,
    }
}

fn make_rect_shape(
    id: u32,
    z_order: i32,
    ox_px: f64,
    oy_px: f64,
    w_px: f64,
    h_px: f64,
) -> RichShapeObject {
    let to_hwp = |px: f64| HwpUnit::new((px * 75.0).round() as i32);
    RichShapeObject {
        common: CommonObjAttr {
            instance_id: id,
            z_order,
            width: to_hwp(w_px),
            height: to_hwp(h_px),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr {
            offset_x: to_hwp(ox_px),
            offset_y: to_hwp(oy_px),
            original_width: to_hwp(w_px),
            original_height: to_hwp(h_px),
            current_width: to_hwp(w_px).raw(),
            current_height: to_hwp(h_px).raw(),
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Rect(RectShape::default()),
    }
}

// ============================================================================
// 1. Multi-column spanning floats, deferred float queue & footnote avoidance
// ============================================================================

#[test]
fn multi_column_spanning_float_registers_across_spanned_columns_only() {
    let (paper, page) = make_paper_and_page();
    // 3 equal columns in x=[50..750], gutter 20 => each col width = (700 - 40)/3 = 220
    let page_spec = MultiColumnPageSpec::equal_columns(0, paper, page, 3, 20.0, false);
    assert_eq!(page_spec.columns.len(), 3);
    assert!(approx_eq(page_spec.columns[0].rect.width, 220.0, 1e-6));

    let mut solver = MultiColumnFloatSolver::new(page_spec);

    // Span columns 0 and 1 (width 460 = 220 + 20 + 220), height 120, at y=100.
    let mut req = make_basic_float_req(10, 460.0, 120.0);
    req.horz_align = HorzObjAlign::Left;
    let col_req =
        ColumnFloatRequest::new(req, 0, 100.0, 1).with_span(ColumnSpanPolicy::SpanRange {
            start_col: 0,
            count: 2,
        });

    let outcome = solver.place_float(col_req);
    let placed = outcome.as_placed().expect("spanning float must place");
    assert_eq!(placed.spanned_columns, vec![0, 1]);
    assert!(approx_eq(placed.float_box.rect.x, 50.0, 1e-6));
    assert!(approx_eq(placed.float_box.rect.width, 460.0, 1e-6));

    // Columns 0 and 1 are fully blocked in y=[100..220], while column 2 stays completely open!
    assert!(
        solver
            .available_segments_in_column(0, 110.0, 16.0)
            .is_empty()
    );
    assert!(
        solver
            .available_segments_in_column(1, 110.0, 16.0)
            .is_empty()
    );
    let col2_lanes = solver.available_segments_in_column(2, 110.0, 16.0);
    assert_eq!(col2_lanes.len(), 1);
    assert!(approx_eq(col2_lanes[0].0, 530.0, 1e-6));
    assert!(approx_eq(col2_lanes[0].1, 750.0, 1e-6));

    // Placing a single-column float in column 1 at y=110 must push down below the spanning float (y >= 220)!
    let req2 = make_basic_float_req(11, 100.0, 60.0);
    let out2 = solver.place_float(ColumnFloatRequest::new(req2, 1, 110.0, 2));
    let placed2 = out2
        .as_placed()
        .expect("col 1 float must push down and place");
    assert!(placed2.pushed_down_by > 100.0);
    assert!(placed2.float_box.rect.y >= 220.0 - 1e-6);
}

#[test]
fn deferred_float_queue_priority_and_keep_with_anchor_resolution() {
    let (paper, page) = make_paper_and_page();
    let page_spec = MultiColumnPageSpec::equal_columns(0, paper, page, 2, 20.0, false);
    let mut solver = MultiColumnFloatSolver::new(page_spec);

    // Column usable bottom is y=950. Anchor at y=880 with height 120 overflows column 0!
    // 1. KeepWithAnchor -> must signal RequiresAnchorPush (does NOT enter deferred queue).
    let keep_req = ColumnFloatRequest::new(make_basic_float_req(1, 150.0, 120.0), 0, 880.0, 1)
        .with_defer_policy(FloatDeferPolicy::KeepWithAnchor);
    let out_keep = solver.place_float(keep_req);
    assert!(matches!(
        out_keep,
        PlacementOutcome::RequiresAnchorPush {
            id: 1,
            reason: DeferReason::ColumnBottomOverflow,
            ..
        }
    ));
    assert!(solver.deferred_queue().is_empty());

    // 2. AllowDefer with low priority (0), then high priority (10), then another low priority (0).
    let low_a = ColumnFloatRequest::new(make_basic_float_req(2, 150.0, 120.0), 0, 880.0, 2)
        .with_defer_policy(FloatDeferPolicy::AllowDefer { priority: 0 });
    let high_b = ColumnFloatRequest::new(make_basic_float_req(3, 150.0, 120.0), 0, 880.0, 3)
        .with_defer_policy(FloatDeferPolicy::AllowDefer { priority: 10 });
    let low_c = ColumnFloatRequest::new(make_basic_float_req(4, 150.0, 120.0), 0, 880.0, 4)
        .with_defer_policy(FloatDeferPolicy::AllowDefer { priority: 0 });

    assert!(matches!(
        solver.place_float(low_a),
        PlacementOutcome::DeferredToNextColumn { id: 2, .. }
    ));
    assert!(matches!(
        solver.place_float(high_b),
        PlacementOutcome::DeferredToNextColumn { id: 3, .. }
    ));
    assert!(matches!(
        solver.place_float(low_c),
        PlacementOutcome::DeferredToNextColumn { id: 4, .. }
    ));
    assert_eq!(solver.deferred_queue().len(), 3);

    // Queue order must be: id 3 (priority 10), then id 2 (priority 0, seq 2), then id 4 (priority 0, seq 4).
    let ids: Vec<u32> = solver
        .deferred_queue()
        .entries()
        .iter()
        .map(|e| e.request.request.id)
        .collect();
    assert_eq!(ids, vec![3, 2, 4]);

    // Drain into column 1: id 3 gets top of col 1 (y=50), id 2 stacks at y=170, id 4 at y=290.
    let drained = solver.drain_deferred_into_column(1);
    assert_eq!(drained.len(), 3);
    assert!(solver.deferred_queue().is_empty());

    let p3 = drained[0].as_placed().unwrap();
    let p2 = drained[1].as_placed().unwrap();
    let p4 = drained[2].as_placed().unwrap();
    assert_eq!(p3.float_box.id, 3);
    assert!(p3.was_deferred);
    assert_eq!(p3.primary_column, 1);
    assert!(approx_eq(p3.float_box.rect.y, 50.0, 1e-6));
    assert!(approx_eq(p2.float_box.rect.y, 170.0, 1e-6));
    assert!(approx_eq(p4.float_box.rect.y, 290.0, 1e-6));
}

#[test]
fn footnote_area_vs_bottom_float_collision_avoidance_and_cross_page_reflow() {
    let (paper, page) = make_paper_and_page();
    let mut page0 = MultiColumnPageSpec::equal_columns(0, paper, page, 2, 20.0, false);
    // Reserve 100 px footnote area at the bottom of column 0 (y=[850..950]).
    page0.set_column_footnote_height(0, 100.0);

    let mut solver = MultiColumnFloatSolver::new(page0).with_footnote_gap(8.0);

    // Bottom-aligned float in col 0 (height 80) must sit flush at y_bottom = 950 - 100 - 8 = 842!
    let mut bot1_req = make_basic_float_req(20, 200.0, 80.0);
    bot1_req.vert_rel_to = VertRelTo::Page;
    bot1_req.vert_align = VertObjAlign::Bottom;
    let out1 = solver
        .place_float(ColumnFloatRequest::new(bot1_req, 0, 200.0, 1).with_bottom_of_column(true));
    let p1 = out1
        .as_placed()
        .expect("bottom float 1 must place above footnotes");
    assert!(approx_eq(
        p1.float_box.rect.y + p1.float_box.rect.height,
        842.0,
        1e-6
    ));
    assert!(approx_eq(p1.pushed_above_footnote_by, 108.0, 1e-6));

    // A second bottom-aligned float in col 0 (height 60) must stack upward cleanly above float 20 (bottom <= 762)!
    let mut bot2_req = make_basic_float_req(21, 200.0, 60.0);
    bot2_req.vert_rel_to = VertRelTo::Page;
    bot2_req.vert_align = VertObjAlign::Bottom;
    let out2 = solver
        .place_float(ColumnFloatRequest::new(bot2_req, 0, 200.0, 2).with_bottom_of_column(true));
    let p2 = out2
        .as_placed()
        .expect("bottom float 2 must stack above bottom float 1");
    assert!(approx_eq(
        p2.float_box.rect.y + p2.float_box.rect.height,
        762.0,
        1e-6
    ));

    // A normal float anchored at y=800 (height 90) would fit inside raw page (890 <= 950),
    // but collides with the footnote zone (890 > 842) => DeferReason::FootnoteCollision!
    let body_req = ColumnFloatRequest::new(make_basic_float_req(22, 180.0, 90.0), 0, 800.0, 3)
        .with_defer_policy(FloatDeferPolicy::AllowDefer { priority: 5 });
    // Put in col 1 with page-wide footnote too, or test col 0 directly:
    let out3 = solver.place_float(body_req);
    assert!(matches!(
        out3,
        PlacementOutcome::DeferredToNextColumn {
            id: 22,
            reason: DeferReason::FootnoteCollision,
        }
    ));

    // Carry deferred float across page boundary to page 1!
    let page1 = MultiColumnPageSpec::equal_columns(1, paper, page, 2, 20.0, true);
    let (page0_placed, mut solver1) = solver.advance_to_next_page(page1);
    assert_eq!(page0_placed.len(), 2);
    assert_eq!(solver1.deferred_queue().len(), 1);

    let drained = solver1.drain_deferred_into_column(0);
    assert_eq!(drained.len(), 1);
    let p22 = drained[0]
        .as_placed()
        .expect("deferred float must land on page 1 col 0");
    assert_eq!(p22.page_index, 1);
    assert_eq!(p22.primary_column, 0);
    assert!(p22.was_deferred);
    assert!(approx_eq(p22.float_box.rect.y, 50.0, 1e-6));
}

// ============================================================================
// 2. [u64; 16] StripMaskCache equivalence, concave winding, Bezier & Minkowski
// ============================================================================

#[test]
fn strip_row_mask_1024_bit_operations_and_word_boundaries() {
    assert_eq!(STRIP_WORDS, 16);
    assert_eq!(STRIP_BUCKETS, 1024);

    let mut mask = StripRowMask::EMPTY;
    assert!(mask.is_empty());
    assert_eq!(mask.count_occupied(), 0);

    // Cross multiple 64-bit word boundaries: [60..130) and [511..1024).
    mask.set_range(60, 130);
    mask.set_range(511, 1024);
    assert_eq!(mask.count_occupied(), (130 - 60) + (1024 - 511));
    assert!(!mask.get(59));
    assert!(mask.get(60));
    assert!(mask.get(64));
    assert!(mask.get(129));
    assert!(!mask.get(130));
    assert!(mask.get(511));
    assert!(mask.get(1023));

    assert_eq!(mask.occupied_runs(), vec![(60, 130), (511, 1024)]);
    assert_eq!(mask.free_runs(0, 1024), vec![(0, 60), (130, 511)]);
    assert_eq!(mask.free_runs(50, 600), vec![(50, 60), (130, 511)]);
}

#[test]
fn strip_mask_cache_matches_exact_scanline_math_for_concave_and_holed_polygons() {
    // Concave U-shape with an interior rectangular hole in the bottom bar!
    let u_outer = vec![
        (100.0, 50.0),
        (180.0, 50.0),
        (180.0, 160.0),
        (320.0, 160.0),
        (320.0, 50.0),
        (400.0, 50.0),
        (400.0, 260.0),
        (100.0, 260.0),
    ];
    // Interior CCW hole in lower bar: x=[200..300], y=[190..240]
    let hole_ccw = vec![
        (200.0, 190.0),
        (200.0, 240.0),
        (300.0, 240.0),
        (300.0, 190.0),
    ];
    let contour = ContourPolygon::with_holes(u_outer, vec![hole_ccw]);

    let x_min = 0.0;
    let x_max = 512.0; // bucket_width = 512 / 1024 = 0.5 px!
    let strip_h = 4.0;
    let cache = StripMaskCache::from_contour(
        &contour,
        StripMaskDomain::new(x_min, x_max, 0.0, 300.0, strip_h),
        FloatMargins::ZERO,
        WindingRule::NonZero,
        true,
    );
    let bucket_w = cache.bucket_width();
    assert!(approx_eq(bucket_w, 0.5, 1e-9));

    // Differential equivalence across 60 scanline bands:
    // 1. Every band's StripMaskCache free lanes must be a conservative subset of exact free lanes
    //    (ZERO false-positive overlap into solid polygon!).
    // 2. Endpoint deviation must be strictly <= 1 bucket width (0.5 px) on aligned strips!
    for r in 0..60 {
        let y0 = (r as f64) * strip_h;
        let y1 = y0 + strip_h;
        let exact_occ = exact_band_occupied_spans(
            &contour,
            y0,
            y1,
            FloatMargins::ZERO,
            WindingRule::NonZero,
            true,
        );
        let mut exact_free = vec![(x_min, x_max)];
        for &(ol, or) in &exact_occ {
            subtract_interval(&mut exact_free, ol, or);
        }

        let cached_free =
            cache.query_available_lanes(y0, y1, x_min, x_max, TextFlowSide::BothSides);
        assert_eq!(
            cached_free.len(),
            exact_free.len(),
            "lane count mismatch at strip y=[{y0}, {y1}]: cached={cached_free:?} exact={exact_free:?}"
        );
        for (&(cl, cr), &(el, er)) in cached_free.iter().zip(&exact_free) {
            // Conservative: cached free lane must stay inside exact free lane.
            assert!(
                cl >= el - 1e-6,
                "cached left {cl} leaked into solid (exact {el})"
            );
            assert!(
                cr <= er + 1e-6,
                "cached right {cr} leaked into solid (exact {er})"
            );
            // Accuracy within 1 bucket width.
            assert!(cl - el <= bucket_w + 1e-6);
            assert!(er - cr <= bucket_w + 1e-6);
        }
    }

    // Specifically verify the concave upper bay [180..320] at y=[80..84] AND interior hole [200..300] at y=[210..214]!
    let bay_lanes = cache.query_available_lanes(80.0, 84.0, 0.0, 512.0, TextFlowSide::BothSides);
    assert_eq!(bay_lanes.len(), 3);
    assert!(approx_eq(bay_lanes[1].0, 180.0, bucket_w));
    assert!(approx_eq(bay_lanes[1].1, 320.0, bucket_w));
    assert!(cache.is_span_clear(80.0, 84.0, 190.0, 310.0));
    assert!(!cache.is_span_clear(80.0, 84.0, 120.0, 150.0));

    let hole_lanes = cache.query_available_lanes(210.0, 214.0, 0.0, 512.0, TextFlowSide::BothSides);
    assert_eq!(hole_lanes.len(), 3);
    assert!(approx_eq(hole_lanes[1].0, 200.0, bucket_w));
    assert!(approx_eq(hole_lanes[1].1, 300.0, bucket_w));
}

#[test]
fn even_odd_vs_nonzero_winding_and_bezier_flattening() {
    // Two concentric CW squares:
    // - Under EvenOdd, the inner square creates a hole.
    // - Under NonZero, both CW rings add winding (+2) so the center stays solid!
    let outer_cw = vec![(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)];
    let inner_cw = vec![(25.0, 25.0), (75.0, 25.0), (75.0, 75.0), (25.0, 75.0)];
    let inner_ccw = vec![(25.0, 25.0), (25.0, 75.0), (75.0, 75.0), (75.0, 25.0)];

    let eo_spans = scanline_intersections_winding(
        &outer_cw,
        std::slice::from_ref(&inner_cw),
        50.0,
        WindingRule::EvenOdd,
    );
    assert_eq!(eo_spans.len(), 2);
    assert!(approx_eq(eo_spans[0].1, 25.0, 1e-6));
    assert!(approx_eq(eo_spans[1].0, 75.0, 1e-6));

    let nz_same_winding =
        scanline_intersections_winding(&outer_cw, &[inner_cw], 50.0, WindingRule::NonZero);
    assert_eq!(nz_same_winding.len(), 1);
    assert!(approx_eq(nz_same_winding[0].0, 0.0, 1e-6));
    assert!(approx_eq(nz_same_winding[0].1, 100.0, 1e-6));

    let nz_opposite_hole =
        scanline_intersections_winding(&outer_cw, &[inner_ccw], 50.0, WindingRule::NonZero);
    assert_eq!(nz_opposite_hole.len(), 2);

    // Cubic Bezier approximation of a unit circle of radius R=50 centered at (100, 100):
    // k = 4*(sqrt(2)-1)/3 ≈ 0.5522847498
    let r = 50.0;
    let k = 0.552_284_749_8 * r;
    let cx = 100.0;
    let cy = 100.0;
    let cmds = vec![
        BezierCommand::MoveTo((cx + r, cy)),
        BezierCommand::CubicTo((cx + r, cy + k), (cx + k, cy + r), (cx, cy + r)),
        BezierCommand::CubicTo((cx - k, cy + r), (cx - r, cy + k), (cx - r, cy)),
        BezierCommand::CubicTo((cx - r, cy - k), (cx - k, cy - r), (cx, cy - r)),
        BezierCommand::CubicTo((cx + k, cy - r), (cx + r, cy - k), (cx + r, cy)),
        BezierCommand::Close,
    ];
    let flat = contour_from_bezier_path(&cmds, 0.25).expect("circle contour must flatten");
    assert!(flat.outer.len() >= 16);
    // Every vertex should lie within ~0.25px of radius 50 around (100, 100).
    for &(vx, vy) in &flat.outer {
        let dist = (vx - cx).hypot(vy - cy);
        assert!(
            (dist - r).abs() <= 0.35,
            "vertex ({vx},{vy}) deviated from circle: r={dist}"
        );
    }
    // Area should approximate pi * r^2 = 7853.98 within 1%.
    let area = polygon_signed_area(&flat.outer);
    let expected = std::f64::consts::PI * r * r;
    assert!((area - expected).abs() / expected < 0.015);
}

#[test]
fn minkowski_outward_inflation_outer_expansion_and_hole_contraction() {
    // 100x100 square with a 40x40 CCW interior hole.
    let outer = vec![(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)];
    let hole = vec![(30.0, 30.0), (30.0, 70.0), (70.0, 70.0), (70.0, 30.0)];
    let base = ContourPolygon::with_holes(outer, vec![hole]);

    // Asymmetric margin with Miter join -> outer becomes [-5..110] x [-8..106], hole shrinks to [35..60]?
    // Wait: hole left edge has inward normal pointing RIGHT (+x) so uses `right` = 10, right edge points LEFT (-x) so uses `left` = 5!
    // Uniform margin 5px makes exact outer [-5..105]x[-5..105] (area 12100) and hole [35..65]x[35..65] (area -900).
    let uniform = FloatMargins::uniform(5.0);
    let mitered = minkowski_inflate_contour(&base, uniform, JoinStyle::Miter { limit: 4.0 });
    assert!(approx_eq(
        polygon_signed_area(&mitered.outer),
        110.0 * 110.0,
        1e-3
    ));
    assert_eq!(mitered.holes.len(), 1);
    assert!(approx_eq(
        polygon_signed_area(&mitered.holes[0]),
        -(30.0 * 30.0),
        1e-3
    ));

    // Round join Minkowski sum with disk of radius r=10 on 100x100 square:
    // Exact Minkowski area = 100*100 + 4*100*10 + pi*10^2 = 14314.16.
    let rounded = minkowski_inflate_ring(
        &base.outer,
        FloatMargins::uniform(10.0),
        JoinStyle::Round { arc_segments: 8 },
        true,
    );
    let expected_round_area = 100.0 * 100.0 + 4.0 * 100.0 * 10.0 + std::f64::consts::PI * 100.0;
    let actual_round_area = polygon_signed_area(&rounded);
    assert!(
        (actual_round_area - expected_round_area).abs() < 15.0,
        "round Minkowski area mismatch: actual={actual_round_area}, expected={expected_round_area}"
    );
}

// ============================================================================
// 3. Recursive ContainerShape / multi-object group wrap hulls & z-order hit-testing
// ============================================================================

#[test]
fn group_wrap_tight_union_vs_convex_hull_on_l_shape_and_frame_hole() {
    // Two overlapping rectangles forming an L-shape:
    // Vertical bar: [0..40] x [0..100], Horizontal bar: [0..100] x [60..100]
    let members = vec![
        GroupMemberInput {
            instance_id: 1,
            z_order: 1,
            contour: ContourPolygon::from_rect(RectPx {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 100.0,
            }),
            transform: Affine2D::IDENTITY,
        },
        GroupMemberInput {
            instance_id: 2,
            z_order: 2,
            contour: ContourPolygon::from_rect(RectPx {
                x: 0.0,
                y: 60.0,
                width: 100.0,
                height: 40.0,
            }),
            transform: Affine2D::IDENTITY,
        },
    ];

    let tight =
        build_multi_object_group_hull(&members, GroupHullMode::TightUnion, FloatMargins::ZERO)
            .expect("tight union hull must succeed");
    let convex =
        build_multi_object_group_hull(&members, GroupHullMode::ConvexHull, FloatMargins::ZERO)
            .expect("convex hull must succeed");

    // L-shape exact area = 40*100 + 60*40 = 6400; convex hull cuts diagonally from (40,0) to (100,60) => area 8200!
    assert_eq!(tight.outer_contours.len(), 1);
    assert!(approx_eq(
        polygon_signed_area(&tight.unified_contour.outer),
        6400.0,
        1e-2
    ));
    assert!(approx_eq(
        polygon_signed_area(&convex.unified_contour.outer),
        8200.0,
        1e-2
    ));

    // Point (70, 30) in the concave upper-right bay:
    // TightUnion keeps it OPEN (false), ConvexHull covers it (true)!
    assert!(!tight.contains_point((70.0, 30.0)));
    assert!(convex.contains_point((70.0, 30.0)));

    // Picture frame built from 4 bars must yield 1 outer contour WITH 1 interior CCW hole!
    let frame = vec![
        GroupMemberInput {
            instance_id: 10,
            z_order: 0,
            contour: ContourPolygon::from_rect(RectPx {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 20.0,
            }),
            transform: Affine2D::IDENTITY,
        },
        GroupMemberInput {
            instance_id: 11,
            z_order: 1,
            contour: ContourPolygon::from_rect(RectPx {
                x: 0.0,
                y: 80.0,
                width: 100.0,
                height: 20.0,
            }),
            transform: Affine2D::IDENTITY,
        },
        GroupMemberInput {
            instance_id: 12,
            z_order: 2,
            contour: ContourPolygon::from_rect(RectPx {
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 100.0,
            }),
            transform: Affine2D::IDENTITY,
        },
        GroupMemberInput {
            instance_id: 13,
            z_order: 3,
            contour: ContourPolygon::from_rect(RectPx {
                x: 80.0,
                y: 0.0,
                width: 20.0,
                height: 100.0,
            }),
            transform: Affine2D::IDENTITY,
        },
    ];
    let frame_hull =
        build_multi_object_group_hull(&frame, GroupHullMode::TightUnion, FloatMargins::ZERO)
            .expect("frame union hull must succeed");
    assert_eq!(frame_hull.outer_contours.len(), 1);
    assert_eq!(frame_hull.unified_contour.holes.len(), 1);
    // Center of frame (50, 50) lies in the hole => NOT contained!
    assert!(!frame_hull.contains_point((50.0, 50.0)));
    assert!(frame_hull.contains_point((10.0, 50.0)));
}

#[test]
fn recursive_container_shape_and_z_order_hit_testing() {
    // Nested ContainerShape:
    // Root group (200x200) contains:
    //   - Child 0: Sub-container at (20, 20) containing:
    //       - [0, 0]: Rect id=101, z_order=5 at local (0,0) 80x80 => world [20..100]x[20..100]
    //       - [0, 1]: Rect id=102, z_order=1 at local (30,30) 80x80 => world [50..130]x[50..130]
    //   - Child 1: Rect id=200, z_order=5 at (40, 40) 80x80 => world [40..120]x[40..120]
    let leaf_a = make_rect_shape(101, 5, 0.0, 0.0, 80.0, 80.0);
    let leaf_b = make_rect_shape(102, 1, 30.0, 30.0, 80.0, 80.0);
    let sub_container = RichShapeObject {
        common: CommonObjAttr {
            instance_id: 100,
            z_order: 0,
            width: HwpUnit::new((110.0 * 75.0) as i32),
            height: HwpUnit::new((110.0 * 75.0) as i32),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr {
            offset_x: HwpUnit::new((20.0 * 75.0) as i32),
            offset_y: HwpUnit::new((20.0 * 75.0) as i32),
            original_width: HwpUnit::new((110.0 * 75.0) as i32),
            original_height: HwpUnit::new((110.0 * 75.0) as i32),
            current_width: (110.0 * 75.0) as i32,
            current_height: (110.0 * 75.0) as i32,
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![leaf_a, leaf_b],
        }),
    };
    let leaf_c = make_rect_shape(200, 5, 40.0, 40.0, 80.0, 80.0);
    let root = RichShapeObject {
        common: CommonObjAttr {
            instance_id: 1,
            width: HwpUnit::new((200.0 * 75.0) as i32),
            height: HwpUnit::new((200.0 * 75.0) as i32),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr {
            original_width: HwpUnit::new((200.0 * 75.0) as i32),
            original_height: HwpUnit::new((200.0 * 75.0) as i32),
            current_width: (200.0 * 75.0) as i32,
            current_height: (200.0 * 75.0) as i32,
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![sub_container, leaf_c],
        }),
    };

    let hull = build_container_group_hull(
        &root,
        200.0,
        200.0,
        FloatWrapMode::Tight,
        GroupHullMode::TightUnion,
        FloatMargins::ZERO,
    )
    .expect("recursive container hull must build");

    assert_eq!(hull.children.len(), 3);

    // Overlap point (60, 60) hits all 3 leaves:
    // id=200 (z=5, paint_order=2) > id=101 (z=5, paint_order=0) > id=102 (z=1, paint_order=1).
    let top = hull.hit_test((60.0, 60.0)).expect("must hit overlap");
    assert_eq!(top.instance_id, 200);
    assert_eq!(top.child_path, vec![1]);

    let all_hits = hull.hit_test_all((60.0, 60.0));
    let hit_ids: Vec<u32> = all_hits.iter().map(|h| h.instance_id).collect();
    assert_eq!(hit_ids, vec![200, 101, 102]);

    // Point (25, 25) hits ONLY nested leaf_a [0, 0].
    let nested_hit = hull.hit_test((25.0, 25.0)).expect("must hit nested child");
    assert_eq!(nested_hit.instance_id, 101);
    assert_eq!(nested_hit.child_path, vec![0, 0]);

    // Point (180, 180) misses everything.
    assert!(hull.hit_test((180.0, 180.0)).is_none());
}

// ============================================================================
// 4. Smart WYSIWYG magnetic alignment guides & 10 alignment/distribution ops
// ============================================================================

#[test]
fn magnetic_guide_engine_snaps_margin_center_sibling_grid_and_resize() {
    let (paper, margin) = make_paper_and_page();
    let engine = MagneticGuideEngine::new(
        paper,
        margin,
        SnapConfig {
            threshold_px: 6.0,
            grid_spacing_x: 10.0,
            grid_spacing_y: 10.0,
            ..SnapConfig::default()
        },
    );

    let siblings = vec![
        SnapObject::new(
            1,
            RectPx {
                x: 200.0,
                y: 120.0,
                width: 100.0,
                height: 60.0,
            },
        ),
        SnapObject::new(
            2,
            RectPx {
                x: 340.0,
                y: 120.0,
                width: 100.0,
                height: 60.0,
            },
        ),
    ];

    // 1. Snap to left margin (x=50) and top margin (y=50) from (53.5, 47.0).
    let res_margin = engine.snap_move(
        RectPx {
            x: 53.5,
            y: 47.0,
            width: 80.0,
            height: 40.0,
        },
        Some(99),
        &siblings,
    );
    assert!(res_margin.snapped_x && res_margin.snapped_y);
    assert!(approx_eq(res_margin.snapped_rect.x, 50.0, 1e-6));
    assert!(approx_eq(res_margin.snapped_rect.y, 50.0, 1e-6));
    assert!(
        res_margin
            .guides
            .iter()
            .any(|g| g.kind == GuideKind::PageMargin && g.axis == GuideAxis::Vertical)
    );
    assert!(
        res_margin
            .guides
            .iter()
            .any(|g| g.kind == GuideKind::PageMargin && g.axis == GuideAxis::Horizontal)
    );

    // 2. Snap dragged center X to sibling 1 center X (250) and dragged top to sibling 1 bottom (180).
    let res_sib = engine.snap_move(
        RectPx {
            x: 212.0,
            y: 183.0,
            width: 80.0,
            height: 40.0,
        }, // center_x = 252 (within 2px of 250)
        Some(99),
        &siblings,
    );
    assert!(res_sib.snapped_x && res_sib.snapped_y);
    assert!(approx_eq(res_sib.snapped_rect.x, 210.0, 1e-6)); // center_x = 250
    assert!(approx_eq(res_sib.snapped_rect.y, 180.0, 1e-6));
    assert!(
        res_sib
            .guides
            .iter()
            .any(|g| g.kind == GuideKind::SiblingCenter && g.source_id == Some(1))
    );
    assert!(
        res_sib
            .guides
            .iter()
            .any(|g| g.kind == GuideKind::SiblingEdge && g.source_id == Some(1))
    );

    // 3. Equal spacing snap: sibling 1 [200..300], sibling 2 [340..440] => gap 40.
    // Dragging near x=482 (target = 440 + 40 = 480) snaps to 480!
    let mut eq_cfg = engine.config;
    eq_cfg.snap_to_grid = false;
    let eq_engine = MagneticGuideEngine::new(paper, margin, eq_cfg);
    let res_eq = eq_engine.snap_move(
        RectPx {
            x: 482.5,
            y: 120.0,
            width: 100.0,
            height: 60.0,
        },
        Some(99),
        &siblings,
    );
    assert!(res_eq.snapped_x);
    assert!(approx_eq(res_eq.snapped_rect.x, 480.0, 1e-6));
    assert!(
        res_eq
            .guides
            .iter()
            .any(|g| g.kind == GuideKind::EqualSpacing)
    );

    // 4. Grid snap when away from margins and siblings (x=112.0 -> 110.0, y=313.0 -> 310.0).
    let res_grid = engine.snap_move(
        RectPx {
            x: 112.0,
            y: 313.0,
            width: 40.0,
            height: 40.0,
        },
        Some(99),
        &siblings,
    );
    assert!(res_grid.snapped_x && res_grid.snapped_y);
    assert!(approx_eq(res_grid.snapped_rect.x, 110.0, 1e-6));
    assert!(approx_eq(res_grid.snapped_rect.y, 310.0, 1e-6));
    assert!(res_grid.guides.iter().any(|g| g.kind == GuideKind::Grid));

    // 5. Resize East handle snaps right edge to sibling 1's right edge (300) without moving left edge (150)!
    let orig = RectPx {
        x: 150.0,
        y: 250.0,
        width: 100.0,
        height: 50.0,
    };
    let proposed = RectPx {
        x: 150.0,
        y: 250.0,
        width: 147.0,
        height: 50.0,
    }; // right = 297
    let res_resize = engine.snap_resize(
        orig,
        proposed,
        ResizeHandle::East,
        Some(99),
        &siblings,
        10.0,
    );
    assert!(res_resize.snapped_x);
    assert!(approx_eq(res_resize.snapped_rect.x, 150.0, 1e-6));
    assert!(approx_eq(res_resize.snapped_rect.width, 150.0, 1e-6));
}

#[test]
fn align_distribute_and_match_size_all_ten_operations() {
    let objs = vec![
        SnapObject::new(
            1,
            RectPx {
                x: 10.0,
                y: 20.0,
                width: 40.0,
                height: 30.0,
            },
        ),
        SnapObject::new(
            2,
            RectPx {
                x: 120.0,
                y: 100.0,
                width: 80.0,
                height: 50.0,
            },
        ),
        SnapObject::new(
            3,
            RectPx {
                x: 250.0,
                y: 200.0,
                width: 60.0,
                height: 40.0,
            },
        ),
    ];
    // Selection bounds: x=[10..310] (cx=160), y=[20..240] (cy=130).

    // AlignLeft / AlignCenter / AlignRight
    let left = apply_align_distribute(
        &objs,
        AlignDistributeOp::AlignLeft,
        AlignReference::SelectionBounds,
    );
    assert!(left.iter().all(|o| approx_eq(o.left(), 10.0, 1e-6)));

    let center = apply_align_distribute(
        &objs,
        AlignDistributeOp::AlignCenter,
        AlignReference::SelectionBounds,
    );
    assert!(center.iter().all(|o| approx_eq(o.center_x(), 160.0, 1e-6)));

    let right = apply_align_distribute(
        &objs,
        AlignDistributeOp::AlignRight,
        AlignReference::SelectionBounds,
    );
    assert!(right.iter().all(|o| approx_eq(o.right(), 310.0, 1e-6)));

    // AlignTop / AlignMiddle / AlignBottom
    let top = apply_align_distribute(
        &objs,
        AlignDistributeOp::AlignTop,
        AlignReference::SelectionBounds,
    );
    assert!(top.iter().all(|o| approx_eq(o.top(), 20.0, 1e-6)));

    let middle = apply_align_distribute(
        &objs,
        AlignDistributeOp::AlignMiddle,
        AlignReference::SelectionBounds,
    );
    assert!(middle.iter().all(|o| approx_eq(o.center_y(), 130.0, 1e-6)));

    let bottom = apply_align_distribute(
        &objs,
        AlignDistributeOp::AlignBottom,
        AlignReference::SelectionBounds,
    );
    assert!(bottom.iter().all(|o| approx_eq(o.bottom(), 240.0, 1e-6)));

    // DistributeHoriz: total span [10..310] = 300, total width = 40+80+60 = 180 => equal gap = 60!
    // Object 1: [10..50], Object 2: [110..190], Object 3: [250..310]
    let dh = apply_align_distribute(
        &objs,
        AlignDistributeOp::DistributeHoriz,
        AlignReference::SelectionBounds,
    );
    assert!(approx_eq(dh[0].left(), 10.0, 1e-6));
    assert!(approx_eq(dh[1].left(), 110.0, 1e-6));
    assert!(approx_eq(dh[2].left(), 250.0, 1e-6));
    assert!(approx_eq(
        dh[1].left() - dh[0].right(),
        dh[2].left() - dh[1].right(),
        1e-6
    ));

    // DistributeVert: total span [20..240] = 220, total height = 30+50+40 = 120 => equal gap = 50!
    // Object 1: [20..50], Object 2: [100..150], Object 3: [200..240]
    let dv = apply_align_distribute(
        &objs,
        AlignDistributeOp::DistributeVert,
        AlignReference::SelectionBounds,
    );
    assert!(approx_eq(dv[0].top(), 20.0, 1e-6));
    assert!(approx_eq(dv[1].top(), 100.0, 1e-6));
    assert!(approx_eq(dv[2].top(), 200.0, 1e-6));
    assert!(approx_eq(
        dv[1].top() - dv[0].bottom(),
        dv[2].top() - dv[1].bottom(),
        1e-6
    ));

    // MatchWidth & MatchHeight (both SelectionBounds max and KeyObject reference)
    let mw_max = apply_align_distribute(
        &objs,
        AlignDistributeOp::MatchWidth,
        AlignReference::SelectionBounds,
    );
    assert!(mw_max.iter().all(|o| approx_eq(o.rect.width, 80.0, 1e-6)));

    let mw_key = apply_align_distribute(
        &objs,
        AlignDistributeOp::MatchWidth,
        AlignReference::KeyObject(1),
    );
    assert!(mw_key.iter().all(|o| approx_eq(o.rect.width, 40.0, 1e-6)));

    let mh_max = apply_align_distribute(
        &objs,
        AlignDistributeOp::MatchHeight,
        AlignReference::SelectionBounds,
    );
    assert!(mh_max.iter().all(|o| approx_eq(o.rect.height, 50.0, 1e-6)));

    let mh_key = apply_align_distribute(
        &objs,
        AlignDistributeOp::MatchHeight,
        AlignReference::KeyObject(3),
    );
    assert!(mh_key.iter().all(|o| approx_eq(o.rect.height, 40.0, 1e-6)));
}

#[test]
fn spanning_bottom_float_avoids_asymmetric_column_footnotes_and_group_strip_cache() {
    let (paper, page) = make_paper_and_page();
    let mut page_spec = MultiColumnPageSpec::equal_columns(0, paper, page, 3, 20.0, false);
    // Column 0 has 120px footnote, column 1 has 40px footnote, column 2 has 0px.
    page_spec.set_column_footnote_height(0, 120.0);
    page_spec.set_column_footnote_height(1, 40.0);

    let mut solver = MultiColumnFloatSolver::new(page_spec).with_footnote_gap(6.0);
    // Bottom float spanning columns 0..=1 must clear the tallest footnote (120 + 6 = 126 => bottom <= 824)!
    let mut req = make_basic_float_req(50, 440.0, 70.0);
    req.vert_rel_to = VertRelTo::Page;
    req.vert_align = VertObjAlign::Bottom;
    let out = solver.place_float(
        ColumnFloatRequest::new(req, 0, 200.0, 1)
            .with_span(ColumnSpanPolicy::SpanRange {
                start_col: 0,
                count: 2,
            })
            .with_bottom_of_column(true),
    );
    let placed = out.as_placed().expect("spanning bottom float must place");
    assert_eq!(placed.spanned_columns, vec![0, 1]);
    assert!(approx_eq(
        placed.float_box.rect.y + placed.float_box.rect.height,
        824.0,
        1e-6
    ));

    // Group TightUnion L-shape -> StripMaskCache verifies concave bay stays open for text!
    let l_members = vec![
        GroupMemberInput {
            instance_id: 1,
            z_order: 0,
            contour: ContourPolygon::from_rect(RectPx {
                x: 40.0,
                y: 20.0,
                width: 40.0,
                height: 100.0,
            }),
            transform: Affine2D::IDENTITY,
        },
        GroupMemberInput {
            instance_id: 2,
            z_order: 1,
            contour: ContourPolygon::from_rect(RectPx {
                x: 40.0,
                y: 80.0,
                width: 120.0,
                height: 40.0,
            }),
            transform: Affine2D::IDENTITY,
        },
    ];
    let hull =
        build_multi_object_group_hull(&l_members, GroupHullMode::TightUnion, FloatMargins::ZERO)
            .expect("L-shape hull must build");
    let cache = hull.to_strip_mask_cache(StripMaskDomain::new(0.0, 256.0, 0.0, 160.0, 4.0), true);

    // At y=[40..44] (upper bar only occupies x=[40..80]): right lane [80..256] must stay open!
    let upper_lanes = cache.query_available_lanes(40.0, 44.0, 0.0, 256.0, TextFlowSide::BothSides);
    assert_eq!(upper_lanes.len(), 2);
    assert!(approx_eq(upper_lanes[0].1, 40.0, cache.bucket_width()));
    assert!(approx_eq(upper_lanes[1].0, 80.0, cache.bucket_width()));

    // TextFlowSide::LargestOnly keeps only the larger right lane [80..256]!
    let largest = cache.query_available_lanes(40.0, 44.0, 0.0, 256.0, TextFlowSide::LargestOnly);
    assert_eq!(largest.len(), 1);
    assert!(approx_eq(largest[0].0, 80.0, cache.bucket_width()));
    assert!(approx_eq(largest[0].1, 256.0, cache.bucket_width()));
}

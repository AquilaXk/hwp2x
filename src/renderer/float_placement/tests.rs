//! Comprehensive unit tests for `float_placement` (anchor, exclusion, caption).

use super::*;
use crate::model::shapes::CommonObjAttr;
use crate::paint::{PaintPlane, ReplayPlane};
use crate::units::{HwpUnit, Margins, RectPx};

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

fn sample_ctx(is_even_page: bool) -> AnchorContext {
    AnchorContext {
        paper_rect: rect(0.0, 0.0, 600.0, 800.0),
        page_rect: rect(50.0, 60.0, 500.0, 680.0),
        column_rect: rect(50.0, 60.0, 240.0, 680.0),
        para_rect: rect(70.0, 140.0, 200.0, 120.0),
        char_rect: rect(125.0, 160.0, 0.0, 18.0),
        is_even_page,
    }
}

#[test]
fn anchor_horz_and_vert_rel_to_origins() {
    let ctx = sample_ctx(false);

    // Paper origin with offset (unclamped)
    let r_paper = resolve_float_rect(
        &FloatPlacementRequest {
            id: 1,
            width: 80.0,
            height: 40.0,
            horz_rel_to: HorzRelTo::Paper,
            horz_align: HorzObjAlign::Left,
            horz_offset: 10.0,
            vert_rel_to: VertRelTo::Paper,
            vert_align: VertObjAlign::Top,
            vert_offset: 12.0,
            clamp_to_bounds: false,
            flow_with_text: false,
            ..Default::default()
        },
        &ctx,
        &[],
    );
    assert!(approx_eq(r_paper.float_box.rect.x, 10.0));
    assert!(approx_eq(r_paper.float_box.rect.y, 12.0));

    // Page Center / Bottom
    let r_page = resolve_float_rect(
        &FloatPlacementRequest {
            id: 2,
            width: 100.0,
            height: 60.0,
            horz_rel_to: HorzRelTo::Page,
            horz_align: HorzObjAlign::Center,
            vert_rel_to: VertRelTo::Page,
            vert_align: VertObjAlign::Bottom,
            ..Default::default()
        },
        &ctx,
        &[],
    );
    // Page center x = 50 + (500 - 100)/2 = 250; bottom y = 60 + 680 - 60 = 680
    assert!(approx_eq(r_page.float_box.rect.x, 250.0));
    assert!(approx_eq(r_page.float_box.rect.y, 680.0));

    // Column Right / Para Top
    let r_col = resolve_float_rect(
        &FloatPlacementRequest {
            id: 3,
            width: 60.0,
            height: 30.0,
            horz_rel_to: HorzRelTo::Column,
            horz_align: HorzObjAlign::Right,
            vert_rel_to: VertRelTo::Para,
            vert_align: VertObjAlign::Top,
            vert_offset: 5.0,
            ..Default::default()
        },
        &ctx,
        &[],
    );
    // Column right: 50 + 240 - 60 = 230; Para top + 5 = 145
    assert!(approx_eq(r_col.float_box.rect.x, 230.0));
    assert!(approx_eq(r_col.float_box.rect.y, 145.0));

    // Char / Line origin
    let r_char = resolve_float_rect(
        &FloatPlacementRequest {
            id: 4,
            width: 50.0,
            height: 20.0,
            horz_rel_to: HorzRelTo::Char,
            horz_align: HorzObjAlign::Left,
            horz_offset: 4.0,
            vert_rel_to: VertRelTo::Line,
            vert_align: VertObjAlign::Top,
            vert_offset: 2.0,
            ..Default::default()
        },
        &ctx,
        &[],
    );
    assert!(approx_eq(r_char.float_box.rect.x, 129.0));
    assert!(approx_eq(r_char.float_box.rect.y, 162.0));
}

#[test]
fn inside_outside_even_odd_page_mirroring() {
    let odd_ctx = sample_ctx(false);
    let even_ctx = sample_ctx(true);

    let inside_req = FloatPlacementRequest {
        id: 10,
        width: 100.0,
        height: 50.0,
        horz_rel_to: HorzRelTo::Page,
        horz_align: HorzObjAlign::Inside,
        vert_rel_to: VertRelTo::Page,
        vert_align: VertObjAlign::Top,
        ..Default::default()
    };
    let outside_req = FloatPlacementRequest {
        horz_align: HorzObjAlign::Outside,
        ..inside_req.clone()
    };

    // Odd page: Inside = Left (50), Outside = Right (50 + 500 - 100 = 450)
    let odd_in = resolve_float_rect(&inside_req, &odd_ctx, &[]);
    let odd_out = resolve_float_rect(&outside_req, &odd_ctx, &[]);
    assert!(approx_eq(odd_in.float_box.rect.x, 50.0));
    assert!(approx_eq(odd_out.float_box.rect.x, 450.0));

    // Even page: Inside = Right (450), Outside = Left (50)
    let even_in = resolve_float_rect(&inside_req, &even_ctx, &[]);
    let even_out = resolve_float_rect(&outside_req, &even_ctx, &[]);
    assert!(approx_eq(even_in.float_box.rect.x, 450.0));
    assert!(approx_eq(even_out.float_box.rect.x, 50.0));
}

#[test]
fn allow_overlap_false_pushes_down_through_chain() {
    let ctx = sample_ctx(false);
    let f1 = FloatBox {
        id: 1,
        rect: rect(100.0, 100.0, 120.0, 60.0),
        outer_margin: FloatMargins::new(5.0, 5.0, 4.0, 6.0),
        wrap_mode: FloatWrapMode::Square,
        text_flow: TextFlowSide::BothSides,
        z_order: 0,
        allow_overlap: false,
        flow_with_text: true,
        contour: None,
        caption: None,
    };
    // f1 exclusion bottom = 100 + 60 + 6 = 166.
    // Place f2 directly below f1 touching at y = 170..220 (excl top=166, bottom=224).
    let f2 = FloatBox {
        id: 2,
        rect: rect(110.0, 170.0, 120.0, 50.0),
        outer_margin: FloatMargins::new(5.0, 5.0, 4.0, 4.0),
        wrap_mode: FloatWrapMode::Square,
        text_flow: TextFlowSide::BothSides,
        z_order: 1,
        allow_overlap: false,
        flow_with_text: true,
        contour: None,
        caption: None,
    };
    // Background BehindText float overlapping shouldn't block placement.
    let f_bg = FloatBox {
        id: 3,
        rect: rect(90.0, 90.0, 200.0, 300.0),
        outer_margin: FloatMargins::ZERO,
        wrap_mode: FloatWrapMode::BehindText,
        text_flow: TextFlowSide::BothSides,
        z_order: -5,
        allow_overlap: false,
        flow_with_text: false,
        contour: None,
        caption: None,
    };

    // Candidate starts at y = 110 with out_margin.top = 5 -> hits f1, gets pushed to excl top 166
    // (rect.y = 171) -> hits f2 (excl 166..224) -> gets pushed to excl top 224 (rect.y = 229)!
    let req = FloatPlacementRequest {
        id: 4,
        width: 100.0,
        height: 40.0,
        horz_rel_to: HorzRelTo::Page,
        horz_align: HorzObjAlign::Left,
        horz_offset: 60.0, // x = 110
        vert_rel_to: VertRelTo::Page,
        vert_align: VertObjAlign::Top,
        vert_offset: 50.0, // y = 110
        out_margin: FloatMargins::new(2.0, 2.0, 5.0, 5.0),
        wrap_mode: FloatWrapMode::Square,
        allow_overlap: false,
        flow_with_text: true,
        ..Default::default()
    };

    let resolved = resolve_float_rect(&req, &ctx, &[f1.clone(), f2.clone(), f_bg]);
    assert!(approx_eq(resolved.float_box.rect.y, 229.0));
    assert!(resolved.pushed_down_by > 100.0);
    assert!(!rects_overlap(
        resolved.float_box.exclusion_rect(),
        f1.exclusion_rect()
    ));
    assert!(!rects_overlap(
        resolved.float_box.exclusion_rect(),
        f2.exclusion_rect()
    ));

    // With allow_overlap == true, stays at y = 110 without push-down.
    let req_allow = FloatPlacementRequest {
        allow_overlap: true,
        ..req
    };
    let resolved_allow = resolve_float_rect(&req_allow, &ctx, &[f1, f2]);
    assert!(approx_eq(resolved_allow.float_box.rect.y, 110.0));
    assert!(approx_eq(resolved_allow.pushed_down_by, 0.0));
}

#[test]
fn multi_float_interval_subtraction() {
    let mut field = FloatExclusionField::new();
    // Float A: x=100..180, y=50..150 (with margin 10 left/right -> excludes 90..190)
    field.push(FloatBox {
        id: 1,
        rect: rect(100.0, 50.0, 80.0, 100.0),
        outer_margin: FloatMargins::new(10.0, 10.0, 0.0, 0.0),
        wrap_mode: FloatWrapMode::Square,
        text_flow: TextFlowSide::BothSides,
        z_order: 0,
        allow_overlap: true,
        flow_with_text: true,
        contour: None,
        caption: None,
    });
    // Float B: x=260..340, y=80..180 (margin 0 -> excludes 260..340)
    field.push(FloatBox::new(
        2,
        rect(260.0, 80.0, 80.0, 100.0),
        FloatWrapMode::Square,
    ));
    // Float C: BehindText covering entire band — MUST NOT exclude!
    field.push(FloatBox::new(
        3,
        rect(0.0, 0.0, 500.0, 500.0),
        FloatWrapMode::BehindText,
    ));
    // Float D: InFrontOfText covering entire band — MUST NOT exclude!
    field.push(FloatBox::new(
        4,
        rect(0.0, 0.0, 500.0, 500.0),
        FloatWrapMode::InFrontOfText,
    ));

    // At y=90..106 across [0, 400], both A (90..190) and B (260..340) intersect -> 3 lanes!
    let segs = field.available_segments(90.0, 16.0, 0.0, 400.0);
    assert_eq!(segs.len(), 3);
    assert!(approx_eq(segs[0].0, 0.0) && approx_eq(segs[0].1, 90.0));
    assert!(approx_eq(segs[1].0, 190.0) && approx_eq(segs[1].1, 260.0));
    assert!(approx_eq(segs[2].0, 340.0) && approx_eq(segs[2].1, 400.0));

    // At y=160..176, only B intersects -> 2 lanes.
    let segs_lower = field.available_segments(160.0, 16.0, 0.0, 400.0);
    assert_eq!(segs_lower.len(), 2);
    assert!(approx_eq(segs_lower[0].0, 0.0) && approx_eq(segs_lower[0].1, 260.0));
    assert!(approx_eq(segs_lower[1].0, 340.0) && approx_eq(segs_lower[1].1, 400.0));
}

#[test]
fn top_and_bottom_and_next_clear_y() {
    let mut field = FloatExclusionField::new();
    // Stacked TopAndBottom floats: [50..120] and [115..180]
    field.push(FloatBox {
        id: 1,
        rect: rect(80.0, 55.0, 100.0, 60.0),
        outer_margin: FloatMargins::new(0.0, 0.0, 5.0, 5.0), // 50..120
        wrap_mode: FloatWrapMode::TopAndBottom,
        ..FloatBox::new(
            1,
            rect(80.0, 55.0, 100.0, 60.0),
            FloatWrapMode::TopAndBottom,
        )
    });
    field.push(FloatBox::new(
        2,
        rect(120.0, 115.0, 100.0, 65.0),
        FloatWrapMode::TopAndBottom,
    ));

    // Inside first TopAndBottom band -> zero available segments.
    assert!(field.available_segments(60.0, 16.0, 0.0, 400.0).is_empty());

    // next_clear_y jumps past both stacked zones to 180.0!
    let clear = field.next_clear_y(60.0, 16.0, 0.0, 400.0, 20.0);
    assert_eq!(clear, Some(180.0));
    let segs = field.available_segments(180.0, 16.0, 0.0, 400.0);
    assert_eq!(segs, vec![(0.0, 400.0)]);
}

#[test]
fn text_flow_side_left_right_largest_only() {
    // Band [0, 400], float at x=120..200 (left gap = 120, right gap = 200).
    let make_field = |side: TextFlowSide, x: f64| {
        let mut f = FloatBox::new(1, rect(x, 50.0, 80.0, 80.0), FloatWrapMode::Square);
        f.text_flow = side;
        FloatExclusionField::from_floats(vec![f])
    };

    // LeftOnly: keeps only [0, 120]
    let left_segs =
        make_field(TextFlowSide::LeftOnly, 120.0).available_segments(60.0, 16.0, 0.0, 400.0);
    assert_eq!(left_segs, vec![(0.0, 120.0)]);

    // RightOnly: keeps only [200, 400]
    let right_segs =
        make_field(TextFlowSide::RightOnly, 120.0).available_segments(60.0, 16.0, 0.0, 400.0);
    assert_eq!(right_segs, vec![(200.0, 400.0)]);

    // LargestOnly with x=120..200 -> right gap (200) > left gap (120) -> keeps [200, 400]
    let largest_r =
        make_field(TextFlowSide::LargestOnly, 120.0).available_segments(60.0, 16.0, 0.0, 400.0);
    assert_eq!(largest_r, vec![(200.0, 400.0)]);

    // LargestOnly with x=240..320 -> left gap (240) > right gap (80) -> keeps [0, 240]
    let largest_l =
        make_field(TextFlowSide::LargestOnly, 240.0).available_segments(60.0, 16.0, 0.0, 400.0);
    assert_eq!(largest_l, vec![(0.0, 240.0)]);
}

#[test]
fn tight_diamond_and_through_hollow_contour_scanlines() {
    // Diamond inscribed in rect(100, 0, 200, 200): vertices (200,0), (300,100), (200,200), (100,100)
    let box_rect = rect(100.0, 0.0, 200.0, 200.0);
    let mut diamond_float = FloatBox::new(1, box_rect, FloatWrapMode::Tight);
    diamond_float.contour = Some(ContourPolygon::diamond(box_rect));
    let field_tight = FloatExclusionField::from_floats(vec![diamond_float]);

    // Near tip y=10..20: diamond half-width at y=20 is 20px -> x in [180, 220]!
    let tip_segs = field_tight.available_segments(10.0, 10.0, 0.0, 400.0);
    assert_eq!(tip_segs.len(), 2);
    assert!(approx_eq(tip_segs[0].1, 180.0));
    assert!(approx_eq(tip_segs[1].0, 220.0));

    // At waist y=95..105: diamond spans full [100, 300].
    let mid_segs = field_tight.available_segments(95.0, 10.0, 0.0, 400.0);
    assert_eq!(mid_segs.len(), 2);
    assert!(approx_eq(mid_segs[0].1, 100.0));
    assert!(approx_eq(mid_segs[1].0, 300.0));

    // Through wrap with hollow frame (outer 100..300 x 0..200, inner hole 140..260 x 40..160):
    // Between y=60..80, Through MUST expose 3 text lanes: [0,100], [140,260] (interior!), [300,400].
    let outer = vec![(100.0, 0.0), (300.0, 0.0), (300.0, 200.0), (100.0, 200.0)];
    let hole = vec![(140.0, 40.0), (260.0, 40.0), (260.0, 160.0), (140.0, 160.0)];
    let mut hollow = FloatBox::new(2, box_rect, FloatWrapMode::Through);
    hollow.contour = Some(ContourPolygon::with_holes(outer, vec![hole]));
    let field_through = FloatExclusionField::from_floats(vec![hollow]);

    let through_segs = field_through.available_segments(60.0, 20.0, 0.0, 400.0);
    assert_eq!(through_segs.len(), 3);
    assert!(approx_eq(through_segs[0].0, 0.0) && approx_eq(through_segs[0].1, 100.0));
    assert!(approx_eq(through_segs[1].0, 140.0) && approx_eq(through_segs[1].1, 260.0));
    assert!(approx_eq(through_segs[2].0, 300.0) && approx_eq(through_segs[2].1, 400.0));
}

#[test]
fn atomic_caption_layout_all_sides_and_pushdown_lockstep() {
    let host = rect(100.0, 100.0, 200.0, 120.0);
    let margins = FloatMargins::new(8.0, 8.0, 4.0, 4.0);

    // Bottom full_size=true: width = 200 + 16 = 216, x = 92, y = 220 + 6 = 226
    let bottom = compute_caption_layout(
        host,
        margins,
        &CaptionSpec {
            side: CaptionSide::Bottom,
            full_size: true,
            width: 0.0,
            gap: 6.0,
            content_height: 20.0,
        },
    );
    assert!(approx_eq(bottom.caption_rect.x, 92.0));
    assert!(approx_eq(bottom.caption_rect.y, 226.0));
    assert!(approx_eq(bottom.caption_rect.width, 216.0));
    assert!(approx_eq(bottom.combined_rect.height, 146.0));

    // Top full_size=false: y = 100 - 5 - 18 = 77
    let top = compute_caption_layout(
        host,
        margins,
        &CaptionSpec {
            side: CaptionSide::Top,
            full_size: false,
            width: 0.0,
            gap: 5.0,
            content_height: 18.0,
        },
    );
    assert!(approx_eq(top.caption_rect.y, 77.0));
    assert!(approx_eq(top.combined_rect.y, 77.0));
    assert!(approx_eq(top.combined_rect.height, 143.0));

    // Left / Right with explicit width = 60, gap = 10
    let left = compute_caption_layout(
        host,
        margins,
        &CaptionSpec {
            side: CaptionSide::Left,
            full_size: false,
            width: 60.0,
            gap: 10.0,
            content_height: 40.0,
        },
    );
    assert!(approx_eq(left.caption_rect.x, 30.0));
    assert!(approx_eq(left.combined_rect.x, 30.0));
    assert!(approx_eq(left.combined_rect.width, 270.0));

    let right = compute_caption_layout(
        host,
        margins,
        &CaptionSpec {
            side: CaptionSide::Right,
            full_size: false,
            width: 60.0,
            gap: 10.0,
            content_height: 40.0,
        },
    );
    assert!(approx_eq(right.caption_rect.x, 310.0));
    assert!(approx_eq(right.combined_rect.width, 270.0));

    // Atomic keep-together check: host alone fits before 230, but host+bottom caption ends at 246!
    assert!(!bottom.fits_vertically(60.0, 230.0));
    assert!(bottom.fits_vertically(60.0, 250.0));

    // When allow_overlap == false pushes a float with caption down, BOTH host and caption move identically.
    let ctx = sample_ctx(false);
    let blocker = FloatBox::new(1, rect(90.0, 100.0, 220.0, 80.0), FloatWrapMode::Square);
    let req = FloatPlacementRequest {
        id: 2,
        width: 180.0,
        height: 60.0,
        horz_rel_to: HorzRelTo::Page,
        horz_align: HorzObjAlign::Left,
        horz_offset: 50.0,
        vert_rel_to: VertRelTo::Page,
        vert_align: VertObjAlign::Top,
        vert_offset: 60.0, // starts at y=120, colliding with blocker (100..180)
        wrap_mode: FloatWrapMode::Square,
        allow_overlap: false,
        caption: Some(CaptionSpec {
            side: CaptionSide::Bottom,
            full_size: false,
            width: 0.0,
            gap: 4.0,
            content_height: 20.0,
        }),
        ..Default::default()
    };
    let res = resolve_float_rect(&req, &ctx, &[blocker]);
    assert!(approx_eq(res.float_box.rect.y, 180.0));
    let cap = res.float_box.caption.expect("caption should stay attached");
    assert!(approx_eq(cap.host_rect.y, 180.0));
    assert!(approx_eq(cap.caption_rect.y, 180.0 + 60.0 + 4.0));
    assert!(approx_eq(cap.combined_rect.height, 84.0));
}

#[test]
fn z_order_sorting_and_common_obj_attr_interop() {
    let ctx = sample_ctx(false);
    let attr = CommonObjAttr {
        horz_rel_to: HorzRelTo::Page,
        horz_align: HorzObjAlign::Center,
        vert_rel_to: VertRelTo::Page,
        vert_align: VertObjAlign::Top,
        width: HwpUnit::from_pt(150.0),
        height: HwpUnit::from_pt(75.0),
        out_margin: Margins {
            left: HwpUnit::from_pt(6.0),
            right: HwpUnit::from_pt(6.0),
            top: HwpUnit::from_pt(3.0),
            bottom: HwpUnit::from_pt(3.0),
        },
        text_wrap: crate::model::table::TextWrapMode::InFrontOfText,
        z_order: 5,
        ..CommonObjAttr::default()
    };
    let req = FloatPlacementRequest::from_common_attr(42, &attr, &ctx);
    assert!(approx_eq(req.width, 200.0)); // 150pt at 96dpi = 200px
    assert!(approx_eq(req.height, 100.0));
    assert_eq!(req.wrap_mode.replay_plane(), ReplayPlane::InFrontOfText);
    assert_eq!(req.wrap_mode.paint_plane(), PaintPlane::FloatOverlay);

    let mut engine = FloatPlacementEngine::new();
    let mut b1 = FloatBox::new(1, rect(10.0, 10.0, 20.0, 20.0), FloatWrapMode::Square);
    b1.z_order = 10;
    let mut b2 = FloatBox::new(2, rect(10.0, 10.0, 20.0, 20.0), FloatWrapMode::Square);
    b2.z_order = -3;
    let mut b3 = FloatBox::new(3, rect(10.0, 10.0, 20.0, 20.0), FloatWrapMode::Square);
    b3.z_order = 10;
    engine.field_mut().push(b1);
    engine.field_mut().push(b2);
    engine.field_mut().push(b3);

    let sorted = engine.field().z_sorted_for_replay_plane(ReplayPlane::Body);
    let ids: Vec<u32> = sorted.iter().map(|f| f.id).collect();
    assert_eq!(ids, vec![2, 1, 3]);
}

fn encode_test_png(width: u32, height: u32, color_type: png::ColorType, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color_type);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(data).expect("png data");
    }
    out
}

#[test]
fn vector_shape_contour_extraction_all_geometries() {
    use crate::model::shapes::{
        ArcShape, ArcType, ContainerShape, CurveSegmentType, CurveShape, DrawingGeometry,
        EllipseShape, PolygonShape, RectShape, RichShapeObject, ShapeComponentAttr,
    };

    // 1. Rounded Rectangle (20 vertices: 4 corners × 5 arc points).
    let rounded = RichShapeObject {
        geometry: DrawingGeometry::Rect(RectShape {
            corner_radius_ratio: 25,
            corners: [(0, 0); 4],
        }),
        ..RichShapeObject::default()
    };
    let c_round = extract_shape_contour(&rounded, 100.0, 60.0, FloatWrapMode::Tight).unwrap();
    assert_eq!(c_round.outer.len(), 20);
    assert!(polygon_signed_area(&c_round.outer) > 0.0);

    // 2. Rotated Rectangle (45° rotates corners outside axis-aligned box).
    let mut rot_rect = RichShapeObject::default();
    rot_rect.common.rotation_deg = 45.0;
    let c_rot = extract_shape_contour(&rot_rect, 100.0, 100.0, FloatWrapMode::Tight).unwrap();
    assert_eq!(c_rot.outer.len(), 4);
    let max_x = c_rot
        .outer
        .iter()
        .map(|p| p.0)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        max_x > 110.0,
        "45° rotated 100×100 rect should extend past x=110"
    );

    // 3. Ellipse (32 samples) and Pie Arc (includes center vertex).
    let ell = RichShapeObject {
        geometry: DrawingGeometry::Ellipse(EllipseShape::default()),
        ..RichShapeObject::default()
    };
    let c_ell = extract_shape_contour(&ell, 120.0, 80.0, FloatWrapMode::Tight).unwrap();
    assert_eq!(c_ell.outer.len(), 32);

    let pie = RichShapeObject {
        geometry: DrawingGeometry::Arc(ArcShape {
            arc_type: ArcType::Pie,
            center: (0, 0),
            axis1: (100, 0),
            axis2: (0, 100),
            start: (100, 0),
            end: (0, 100),
        }),
        ..RichShapeObject::default()
    };
    let c_pie = extract_shape_contour(&pie, 100.0, 100.0, FloatWrapMode::Tight).unwrap();
    assert!(
        c_pie
            .outer
            .iter()
            .any(|&(x, y)| approx_eq(x, 50.0) && approx_eq(y, 50.0))
    );

    // 4. Polygon + Cubic Bezier Curve (adaptive de Casteljau subdivision expands vertex count).
    let poly = RichShapeObject {
        geometry: DrawingGeometry::Polygon(PolygonShape {
            points: vec![(3750, 0), (7500, 7500), (0, 7500)],
        }),
        component: ShapeComponentAttr {
            original_width: HwpUnit::new(7500),
            original_height: HwpUnit::new(7500),
            ..ShapeComponentAttr::default()
        },
        ..RichShapeObject::default()
    };
    let c_poly = extract_shape_contour(&poly, 100.0, 100.0, FloatWrapMode::Tight).unwrap();
    assert_eq!(c_poly.outer.len(), 3);

    let curve = RichShapeObject {
        geometry: DrawingGeometry::Curve(CurveShape {
            points: vec![(0, 7500), (0, 0), (7500, 0), (7500, 7500)],
            segment_types: vec![CurveSegmentType::Curve],
            closed: true,
        }),
        component: ShapeComponentAttr {
            original_width: HwpUnit::new(7500),
            original_height: HwpUnit::new(7500),
            ..ShapeComponentAttr::default()
        },
        ..RichShapeObject::default()
    };
    let c_curve = extract_shape_contour(&curve, 100.0, 100.0, FloatWrapMode::Tight).unwrap();
    assert!(
        c_curve.outer.len() > 6,
        "cubic bezier should subdivide smoothly, got {} vertices",
        c_curve.outer.len()
    );

    // 5. Container group merges child shapes into Andrew's Monotone Chain hull.
    let child_a = RichShapeObject {
        component: ShapeComponentAttr {
            offset_x: HwpUnit::new(0),
            offset_y: HwpUnit::new(0),
            current_width: 3000,
            current_height: 3000,
            ..ShapeComponentAttr::default()
        },
        ..RichShapeObject::default()
    };
    let child_b = RichShapeObject {
        component: ShapeComponentAttr {
            offset_x: HwpUnit::new(4500),
            offset_y: HwpUnit::new(4500),
            current_width: 3000,
            current_height: 3000,
            ..ShapeComponentAttr::default()
        },
        ..RichShapeObject::default()
    };
    let group = RichShapeObject {
        component: ShapeComponentAttr {
            original_width: HwpUnit::new(7500),
            original_height: HwpUnit::new(7500),
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![child_a, child_b],
        }),
        ..RichShapeObject::default()
    };
    let c_group = extract_shape_contour(&group, 100.0, 100.0, FloatWrapMode::Tight).unwrap();
    assert!(c_group.outer.len() >= 4);
    assert!(polygon_signed_area(&c_group.outer) > 5000.0);
}

#[test]
fn marching_squares_rdp_transparent_png_tight_through_and_inflation() {
    // 1. Opaque RGB PNG -> OpaqueFastPath in O(1).
    let rgb = vec![200u8; 32 * 32 * 3];
    let opaque_png = encode_test_png(32, 32, png::ColorType::Rgb, &rgb);
    let res_opaque = extract_png_contour(
        &opaque_png,
        100.0,
        100.0,
        FloatWrapMode::Tight,
        FloatMargins::ZERO,
    )
    .unwrap();
    assert_eq!(res_opaque, ImageContourResult::OpaqueFastPath);

    // 2. Fully transparent RGBA PNG -> FullyTransparent (never panics!).
    let empty_rgba = vec![0u8; 32 * 32 * 4];
    let empty_png = encode_test_png(32, 32, png::ColorType::Rgba, &empty_rgba);
    let res_empty = extract_png_contour(
        &empty_png,
        100.0,
        100.0,
        FloatWrapMode::Tight,
        FloatMargins::ZERO,
    )
    .unwrap();
    assert_eq!(res_empty, ImageContourResult::FullyTransparent);

    // 3. Transparent RGBA PNG containing an opaque diamond silhouette (64×64 -> 100×100 px):
    //    Top/bottom tips are narrow; middle is wide!
    let mut diamond_rgba = vec![0u8; 64 * 64 * 4];
    for y in 0..64 {
        for x in 0..64 {
            let dx = (x as f64 + 0.5 - 32.0).abs();
            let dy = (y as f64 + 0.5 - 32.0).abs();
            if dx + dy <= 28.0 {
                let idx = (y * 64 + x) * 4;
                diamond_rgba[idx..idx + 4].copy_from_slice(&[30, 80, 200, 255]);
            }
        }
    }
    let diamond_png = encode_test_png(64, 64, png::ColorType::Rgba, &diamond_rgba);
    let base_poly = extract_png_contour(
        &diamond_png,
        100.0,
        100.0,
        FloatWrapMode::Tight,
        FloatMargins::ZERO,
    )
    .unwrap()
    .into_polygon()
    .expect("diamond polygon");
    assert!(base_poly.outer.len() >= 4 && base_poly.outer.len() <= MAX_CONTOUR_VERTICES);

    // Verify outward margin inflation strictly increases polygon area & bounding extent.
    let inflated = inflate_contour_polygon(&base_poly, FloatMargins::uniform(6.0));
    assert!(polygon_signed_area(&inflated.outer) > polygon_signed_area(&base_poly.outer) + 500.0);

    // Feed extracted Tight contour into FloatExclusionField: top band near apex has wide text lanes,
    // middle band near equator has narrow text lanes!
    let mut field = FloatExclusionField::new();
    let mut fbox = FloatBox::new(50, rect(100.0, 50.0, 100.0, 100.0), FloatWrapMode::Tight);
    fbox.contour = Some(base_poly.translated(100.0, 50.0));
    field.push(fbox);
    let apex_lanes = field.available_segments(56.0, 6.0, 0.0, 300.0);
    let mid_lanes = field.available_segments(96.0, 8.0, 0.0, 300.0);
    let apex_free: f64 = apex_lanes.iter().map(|(l, r)| r - l).sum();
    let mid_free: f64 = mid_lanes.iter().map(|(l, r)| r - l).sum();
    assert!(
        apex_free > mid_free + 30.0,
        "diamond Tight wrap should give much more text width near apex ({apex_free}) than equator ({mid_free})"
    );

    // 4. Transparent RGBA PNG hollow frame (opaque outer ring 6..58, transparent interior hole 18..46):
    //    Display 200×200 px -> hole width ~87.5 px >= MIN_THROUGH_LANE_PX (16px)!
    let mut donut_rgba = vec![0u8; 64 * 64 * 4];
    for y in 6..58 {
        for x in 6..58 {
            let in_hole = (18..46).contains(&x) && (18..46).contains(&y);
            if !in_hole {
                let idx = (y * 64 + x) * 4;
                donut_rgba[idx..idx + 4].copy_from_slice(&[20, 160, 90, 255]);
            }
        }
    }
    let donut_png = encode_test_png(64, 64, png::ColorType::Rgba, &donut_rgba);
    let through_poly = extract_png_contour(
        &donut_png,
        200.0,
        200.0,
        FloatWrapMode::Through,
        FloatMargins::ZERO,
    )
    .unwrap()
    .into_polygon()
    .expect("donut Through polygon");
    assert_eq!(
        through_poly.holes.len(),
        1,
        "interior hole should be retained for Through"
    );

    let mut through_field = FloatExclusionField::new();
    let mut tf = FloatBox::new(51, rect(100.0, 50.0, 200.0, 200.0), FloatWrapMode::Through);
    tf.contour = Some(through_poly.translated(100.0, 50.0));
    through_field.push(tf);
    // Middle scanline y=145..155 passes right through the transparent interior hole -> 3 lanes (left, center hole, right)!
    let lanes = through_field.available_segments(145.0, 10.0, 0.0, 400.0);
    assert_eq!(
        lanes.len(),
        3,
        "expected left + interior hole + right lanes, got {lanes:?}"
    );
    assert!(lanes[1].1 - lanes[1].0 > 50.0);
}

#[test]
fn container_scoped_float_anchoring_and_caption_auto_numbering() {
    use crate::model::docinfo::NumberFormat;

    let ctx = sample_ctx(false);
    let header_rect = rect(50.0, 20.0, 500.0, 35.0);
    let cell_rect = rect(100.0, 200.0, 180.0, 60.0);
    let textbox_rect = rect(120.0, 300.0, 140.0, 80.0);

    let mut mgr = ScopedFloatManager::new();

    // 1. Header seal / watermark anchored to Paper coordinates:
    //    MUST position at physical sheet (420, 500) without clipping AND NEVER exclude body text!
    let seal_req = FloatPlacementRequest {
        id: 100,
        width: 80.0,
        height: 80.0,
        horz_rel_to: HorzRelTo::Paper,
        horz_align: HorzObjAlign::Left,
        horz_offset: 420.0,
        vert_rel_to: VertRelTo::Paper,
        vert_align: VertObjAlign::Top,
        vert_offset: 500.0,
        wrap_mode: FloatWrapMode::Square,
        ..Default::default()
    };
    let seal_res = mgr.place_scoped(&seal_req, &ScopedAnchorContext::header(ctx, header_rect), 0);
    assert!(!seal_res.affects_body_exclusion);
    assert_eq!(seal_res.clip_rect, None);
    assert!(approx_eq(seal_res.resolved.float_box.rect.x, 420.0));
    assert!(approx_eq(seal_res.resolved.float_box.rect.y, 500.0));
    assert!(mgr.body_field().is_empty());
    assert_eq!(mgr.header_field().len(), 1);

    // 2. MasterPage caps PaintPlane to MasterBackground (or FloatOverlay when master_front=true).
    let mp_back = resolve_scoped_float(
        &seal_req,
        &ScopedAnchorContext::master_page(ctx, ctx.paper_rect, false),
        &[],
    );
    let mp_front = resolve_scoped_float(
        &seal_req,
        &ScopedAnchorContext::master_page(ctx, ctx.paper_rect, true),
        &[],
    );
    assert_eq!(mp_back.paint_plane, PaintPlane::MasterBackground);
    assert_eq!(mp_front.paint_plane, PaintPlane::FloatOverlay);
    assert!(!mp_back.affects_body_exclusion);

    // 3. TableCell float with flow_with_text=true stays scoped to cell 7 and expands cell auto-height!
    let cell_req = FloatPlacementRequest {
        id: 101,
        width: 50.0,
        height: 95.0,
        horz_rel_to: HorzRelTo::Column,
        horz_align: HorzObjAlign::Left,
        vert_rel_to: VertRelTo::Para,
        vert_align: VertObjAlign::Top,
        flow_with_text: true,
        wrap_mode: FloatWrapMode::Square,
        ..Default::default()
    };
    let cell_res = mgr.place_scoped(
        &cell_req,
        &ScopedAnchorContext::table_cell(ctx, cell_rect),
        7,
    );
    assert!(!cell_res.affects_body_exclusion);
    assert_eq!(cell_res.clip_rect, Some(cell_rect));
    assert!(cell_res.cell_min_height_expansion >= 95.0 - 1e-4);
    assert!(mgr.table_cell_field(7).unwrap().len() == 1);
    assert!(mgr.table_cell_field(8).is_none()); // isolated from adjacent cell!
    assert!(mgr.body_field().is_empty());

    // 4. TextBox strictly clamps even oversized offsets inside textbox_rect.
    let tb_req = FloatPlacementRequest {
        id: 102,
        width: 40.0,
        height: 30.0,
        horz_rel_to: HorzRelTo::Paper,
        horz_align: HorzObjAlign::Left,
        horz_offset: 900.0,
        vert_rel_to: VertRelTo::Paper,
        vert_align: VertObjAlign::Top,
        vert_offset: 900.0,
        ..Default::default()
    };
    let tb_res = mgr.place_scoped(
        &tb_req,
        &ScopedAnchorContext::text_box(ctx, textbox_rect),
        1,
    );
    assert_eq!(tb_res.clip_rect, Some(textbox_rect));
    assert!(approx_eq(
        tb_res.resolved.float_box.rect.x,
        textbox_rect.x + textbox_rect.width - 40.0
    ));
    assert!(approx_eq(
        tb_res.resolved.float_box.rect.y,
        textbox_rect.y + textbox_rect.height - 30.0
    ));

    // 5. Hancom `overlap_both_allow_overlap`: incoming allow_overlap=true still pushes down
    //    when existing float has allow_overlap=false!
    let existing_no_overlap = FloatBox {
        id: 1,
        rect: rect(100.0, 100.0, 80.0, 40.0),
        allow_overlap: false,
        wrap_mode: FloatWrapMode::Square,
        ..FloatBox::new(1, rect(100.0, 100.0, 80.0, 40.0), FloatWrapMode::Square)
    };
    let incoming_allow = FloatPlacementRequest {
        id: 2,
        width: 80.0,
        height: 40.0,
        horz_rel_to: HorzRelTo::Paper,
        horz_align: HorzObjAlign::Left,
        horz_offset: 100.0,
        vert_rel_to: VertRelTo::Paper,
        vert_align: VertObjAlign::Top,
        vert_offset: 110.0,
        allow_overlap: true,
        wrap_mode: FloatWrapMode::Square,
        ..Default::default()
    };
    let compat_res = resolve_scoped_float(
        &incoming_allow,
        &ScopedAnchorContext::body_page(ctx),
        &[existing_no_overlap],
    );
    assert!(approx_eq(compat_res.resolved.float_box.rect.y, 140.0));

    // 6. Caption auto-numbering: 표 1, 그림 1, 수식 1 + NumberFormat + section restart & prefix!
    let mut tracker = CaptionNumberingTracker::new();
    assert_eq!(
        tracker.next_for(ObjNumberingType::Table).unwrap().label,
        "표 1"
    );
    assert_eq!(
        tracker.next_for(ObjNumberingType::Table).unwrap().label,
        "표 2"
    );
    assert_eq!(
        tracker.next_for(ObjNumberingType::Picture).unwrap().label,
        "그림 1"
    );
    assert_eq!(
        tracker.next_for(ObjNumberingType::Equation).unwrap().label,
        "수식 1"
    );
    assert_eq!(tracker.next_for(ObjNumberingType::None), None);

    // Customize Table rule with section restart + section prefix ("표 2-I", "표 2-II") and Hangul for Picture.
    tracker.set_rule(
        ObjNumberingType::Table,
        CaptionNumberingRule {
            prefix: "표 ".to_string(),
            suffix: String::new(),
            format: NumberFormat::UpperRoman,
            start_number: 1,
            restart_per_section: true,
            section_prefix_separator: Some("-".to_string()),
            user_char: None,
        },
    );
    tracker.set_rule(
        ObjNumberingType::Picture,
        CaptionNumberingRule {
            prefix: "그림 ".to_string(),
            suffix: String::new(),
            format: NumberFormat::HangulSyllable,
            start_number: 1,
            restart_per_section: false,
            section_prefix_separator: None,
            user_char: None,
        },
    );
    tracker.on_section_start(2, false);
    assert_eq!(
        tracker.next_for(ObjNumberingType::Table).unwrap().label,
        "표 2-I"
    );
    assert_eq!(
        tracker.next_for(ObjNumberingType::Table).unwrap().label,
        "표 2-II"
    );
    // Picture did NOT restart (was at 1, advances to 2 -> "나")!
    assert_eq!(
        tracker.next_for(ObjNumberingType::Picture).unwrap().label,
        "그림 나"
    );
}

#[test]
fn band_bitmask_fast_path_exact_equivalence_across_page_heights() {
    let mut field = FloatExclusionField::new();
    // Populate 20 diverse floats spanning negative Y, normal A4 bands, and deep > 1500px bands (bit 63 catch-all).
    for i in 0..20u32 {
        let y = match i {
            0 => -20.0,
            19 => 1520.0,
            _ => f64::from(i) * 65.0 + 10.0,
        };
        let wrap = match i % 6 {
            0 => FloatWrapMode::Square,
            1 => FloatWrapMode::Tight,
            2 => FloatWrapMode::Through,
            3 => FloatWrapMode::TopAndBottom,
            4 => FloatWrapMode::BehindText,
            _ => FloatWrapMode::InFrontOfText,
        };
        let mut fb = FloatBox::new(
            i + 1,
            rect(80.0 + f64::from(i % 4) * 55.0, y, 70.0, 32.0),
            wrap,
        );
        fb.outer_margin = FloatMargins::new(4.0, 4.0, 2.0, 3.0);
        if matches!(wrap, FloatWrapMode::Tight | FloatWrapMode::Through) {
            fb.contour = Some(ContourPolygon::diamond(fb.rect));
        }
        field.push(fb);
    }

    // Verify BehindText/InFrontOfText floats have zero band mask!
    assert_eq!(field.float_band_mask(4), Some(0));
    assert_eq!(field.float_band_mask(5), Some(0));
    assert_ne!(field.band_mask(), 0);

    // Query 200 vertical positions (including empty bands, boundary transitions, zero-height lines,
    // negative Y, and saturating bit-63 > 1500px) and assert exact bit-for-bit equivalence!
    for step in 0..200 {
        let y = -30.0 + f64::from(step) * 8.2;
        let lh = if step % 17 == 0 { 0.0 } else { 14.5 };
        let fast = field.available_segments(y, lh, 0.0, 500.0);
        let slow = field.available_segments_unindexed(y, lh, 0.0, 500.0);
        assert_eq!(
            fast.len(),
            slow.len(),
            "segment count mismatch at y={y}, lh={lh}: fast={fast:?} vs slow={slow:?}"
        );
        for (a, b) in fast.iter().zip(slow.iter()) {
            assert!(
                approx_eq(a.0, b.0) && approx_eq(a.1, b.1),
                "segment coordinate mismatch at y={y}: {a:?} vs {b:?}"
            );
        }
    }

    // Confirm an empty vertical gap between floats triggers the O(1) zero-AND fast path cleanly.
    let mut sparse = FloatExclusionField::new();
    sparse.push(FloatBox::new(
        1,
        rect(100.0, 20.0, 80.0, 20.0),
        FloatWrapMode::Square,
    ));
    sparse.push(FloatBox::new(
        2,
        rect(100.0, 600.0, 80.0, 20.0),
        FloatWrapMode::Square,
    ));
    assert_eq!(sparse.band_mask() & vertical_band_mask(250.0, 266.0), 0);
    assert_eq!(
        sparse.available_segments(250.0, 16.0, 0.0, 400.0),
        vec![(0.0, 400.0)]
    );
    assert_eq!(
        sparse.next_clear_y(250.0, 16.0, 0.0, 400.0, 50.0),
        Some(250.0)
    );
}

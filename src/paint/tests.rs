use super::*;
use crate::model::BorderLineKind;
use crate::units::ColorRef;
use std::f64::consts::{FRAC_PI_2, PI};

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

// ============================================================================
// 1. Hierarchical Layer Tree, Transform2D, Flattening & Lifting
// ============================================================================

#[test]
fn transform2d_compose_invert_and_rect_bounds() {
    let t = Transform2D::translate(10.0, 20.0);
    let s = Transform2D::scale(2.0, 3.0);
    let r = Transform2D::rotate_deg(90.0);

    // Apply scale then translate: (1, 1) -> (2, 3) -> (12, 23).
    let ts = t.compose(&s);
    let (px, py) = ts.transform_point(1.0, 1.0);
    assert!(approx_eq(px, 12.0, 1e-9));
    assert!(approx_eq(py, 23.0, 1e-9));

    // Invert ts and verify round-trip back to (1, 1).
    let inv = ts.invert().expect("non-singular transform must invert");
    let (rx, ry) = inv.transform_point(px, py);
    assert!(approx_eq(rx, 1.0, 1e-9));
    assert!(approx_eq(ry, 1.0, 1e-9));
    assert!(ts.compose(&inv).is_identity());

    // Singular matrix must return None on invert.
    let singular = Transform2D::scale(0.0, 5.0);
    assert!(singular.invert().is_none());

    // Rotate a 10x4 rect by 90 deg around origin: [0..10]x[0..4] -> [-4..0]x[0..10].
    let rect = rect_px(0.0, 0.0, 10.0, 4.0);
    let rotated = r.transform_rect(rect);
    assert!(approx_eq(rotated.x, -4.0, 1e-9));
    assert!(approx_eq(rotated.y, 0.0, 1e-9));
    assert!(approx_eq(rotated.width, 4.0, 1e-9));
    assert!(approx_eq(rotated.height, 10.0, 1e-9));

    // Verify 6-element array round-trip and SVG matrix serialization.
    let arr = ts.as_array();
    assert_eq!(Transform2D::from_array(arr), ts);
    assert_eq!(ts.to_svg_matrix(), "matrix(2 0 0 3 10 20)");
}

#[test]
fn scene_tree_plane_order_z_order_flatten_and_lift_roundtrip() {
    let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);

    // Insert into planes out of order; flatten must strictly emit MasterBackground -> FlowContent -> FloatOverlay -> PageForeground.
    tree.push_command(
        PaintPlane::PageForeground,
        PaintCommand::DebugBox {
            rect: rect_px(1.0, 1.0, 10.0, 10.0),
            label: "fg-debug".into(),
            is_table: false,
        },
    );
    tree.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 794.0, 1123.0),
            brush: PaintBrush::Solid(PaintColor::WHITE),
        },
    );

    // Nested transform + clip + isolation group in FlowContent, plus z_order sorting.
    let z_high = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata::with_role(SemanticRole::Table).with_z_order(10)),
        children: vec![LayerNode::leaf(vec![PaintCommand::FillRect {
            rect: rect_px(50.0, 50.0, 20.0, 20.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
        }])],
    };
    let z_low = LayerNode::Group {
        transform: Some(Transform2D::translate(5.0, 10.0)),
        clip: Some(ClipShape::RoundedRect {
            rect: rect_px(0.0, 0.0, 100.0, 100.0),
            rx: 8.0,
            ry: 8.0,
        }),
        opacity: 0.5,
        blend_mode: BlendMode::Multiply,
        isolation: true,
        metadata: Some(GroupMetadata::with_role(SemanticRole::Shape).with_z_order(-5)),
        children: vec![LayerNode::leaf(vec![PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 30.0, 30.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
        }])],
    };
    tree.push_node(PaintPlane::FlowContent, z_high);
    tree.push_node(PaintPlane::FlowContent, z_low);

    let flat = tree.flatten_to_commands();

    // First command must be MasterBackground white rect.
    assert!(matches!(
        flat.first(),
        Some(PaintCommand::FillRect {
            brush: PaintBrush::Solid(c),
            ..
        }) if *c == PaintColor::WHITE
    ));
    // z_low (-5) must precede z_high (10): Save -> ConcatTransform -> PushClip -> PushOpacity -> blue rect -> PopOpacity -> PopClip -> Restore -> red rect -> fg DebugBox.
    assert_eq!(flat.len(), 11);
    assert_eq!(flat[1], PaintCommand::Save);
    assert!(matches!(flat[2], PaintCommand::ConcatTransform(_)));
    assert!(matches!(
        flat[3],
        PaintCommand::PushClip {
            shape: ClipShape::RoundedRect { .. }
        }
    ));
    assert!(matches!(
        flat[4],
        PaintCommand::PushOpacity {
            blend_mode: BlendMode::Multiply,
            isolated: true,
            ..
        }
    ));
    assert!(matches!(
        flat[5],
        PaintCommand::FillRect {
            brush: PaintBrush::Solid(c),
            ..
        } if c == PaintColor::rgb(0, 0, 255)
    ));
    assert_eq!(flat[6], PaintCommand::PopOpacity);
    assert_eq!(flat[7], PaintCommand::PopClip);
    assert_eq!(flat[8], PaintCommand::Restore);
    assert!(matches!(
        flat[9],
        PaintCommand::FillRect {
            brush: PaintBrush::Solid(c),
            ..
        } if c == PaintColor::rgb(255, 0, 0)
    ));
    assert!(matches!(flat[10], PaintCommand::DebugBox { .. }));

    // Lifting flat commands back to SceneLayerTree and re-flattening must preserve identical command stream!
    let lifted = SceneLayerTree::from_flat_commands(794.0, 1123.0, &flat);
    let reflattened = lifted.flatten_to_commands();
    assert_eq!(flat, reflattened);

    // Switching profile to Print must suppress editor_only DebugBox.
    let mut print_tree = tree.clone();
    print_tree.profile = RenderProfile::Print;
    let print_flat = print_tree.flatten_to_commands();
    assert!(
        !print_flat
            .iter()
            .any(|c| matches!(c, PaintCommand::DebugBox { .. }))
    );

    // Legacy v1 PageLayerTree interop round-trip.
    let v1 = tree.to_v1();
    assert_eq!(v1.schema_version, PAINT_IR_SCHEMA_VERSION);
    assert_eq!(v1.debug_ops.len(), 1);
    assert!(validate_page_tree(&v1).is_valid());
    let roundtrip_v2 = v1.to_scene_tree();
    assert!(validate_scene_tree(&roundtrip_v2, None).is_valid());
}

#[test]
fn page_layer_tree_from_flat_commands_helper() {
    let cmds = vec![
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(10.0, 10.0, 100.0, 50.0)),
        },
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 80.0, 40.0),
            brush: PaintBrush::Solid(PaintColor::rgb(12, 34, 56)),
        },
        PaintCommand::PopClip,
    ];
    let v1 = PageLayerTree::from_flat_commands(595.0, 842.0, &cmds);
    assert!(validate_page_tree(&v1).is_valid());
    let flattened = v1.flatten_to_commands();
    assert_eq!(flattened.len(), 3);
    assert!(matches!(flattened[0], PaintCommand::PushClip { .. }));
    assert!(matches!(flattened[2], PaintCommand::PopClip));
}

// ============================================================================
// 2. VectorPath Builders, Extrema BBox, SVG Serialization & Bezier Flattening
// ============================================================================

#[test]
fn vector_path_analytical_builders_and_svg_d() {
    let rect = VectorPath::from_rect(10.0, 20.0, 100.0, 50.0);
    assert_eq!(rect.to_svg_path_d(), "M10 20 L110 20 L110 70 L10 70 Z");
    let rb = rect.bounding_box().expect("rect bbox");
    assert!(approx_eq(rb.x, 10.0, 1e-6));
    assert!(approx_eq(rb.y, 20.0, 1e-6));
    assert!(approx_eq(rb.width, 100.0, 1e-6));
    assert!(approx_eq(rb.height, 50.0, 1e-6));

    // Rounded rect clamps excessive radii to half-dimension and keeps exact outer bounds.
    let rr = VectorPath::from_rounded_rect(0.0, 0.0, 40.0, 20.0, 99.0, 99.0);
    assert!(rr.to_svg_path_d().contains('C'));
    let rrb = rr.bounding_box().expect("rounded rect bbox");
    assert!(approx_eq(rrb.x, 0.0, 1e-6));
    assert!(approx_eq(rrb.y, 0.0, 1e-6));
    assert!(approx_eq(rrb.width, 40.0, 1e-6));
    assert!(approx_eq(rrb.height, 20.0, 1e-6));

    // Ellipse centered at (50, 60) with rx=30, ry=15.
    let ell = VectorPath::from_ellipse(50.0, 60.0, 30.0, 15.0);
    let eb = ell.bounding_box().expect("ellipse bbox");
    assert!(approx_eq(eb.x, 20.0, 1e-4));
    assert!(approx_eq(eb.y, 45.0, 1e-4));
    assert!(approx_eq(eb.width, 60.0, 1e-4));
    assert!(approx_eq(eb.height, 30.0, 1e-4));

    // Quarter pie arc from 0 to pi/2.
    let pie = VectorPath::from_arc(100.0, 100.0, 50.0, 50.0, 0.0, FRAC_PI_2, ArcMode::Pie);
    assert!(pie.to_svg_path_d().starts_with("M100 100 L150 100 C"));
    assert!(pie.to_svg_path_d().ends_with('Z'));
    let pb = pie.bounding_box().expect("pie bbox");
    assert!(approx_eq(pb.x, 100.0, 1e-3));
    assert!(approx_eq(pb.y, 100.0, 1e-3));
    assert!(approx_eq(pb.width, 50.0, 1e-3));
    assert!(approx_eq(pb.height, 50.0, 1e-3));

    // Polygon builder.
    let tri = VectorPath::from_polygon(&[(0.0, 0.0), (10.0, 0.0), (5.0, 10.0)], true);
    assert_eq!(tri.to_svg_path_d(), "M0 0 L10 0 L5 10 Z");

    // Wave line builder (used for Hancom Wave / DoubleWave borders).
    let wave = VectorPath::from_wave_line(0.0, 50.0, 100.0, 50.0, 3.0, 10.0);
    assert!(wave.verbs.len() > 5);
    let wb = wave.bounding_box().expect("wave bbox");
    assert!(approx_eq(wb.x, 0.0, 1e-3));
    assert!(approx_eq(wb.width, 100.0, 1e-3));
    assert!(approx_eq(wb.y, 47.0, 1e-2));
    assert!(approx_eq(wb.height, 6.0, 1e-2));
}

#[test]
fn vector_path_bezier_extrema_and_adaptive_flattening() {
    // Quadratic curve whose control point pulls y up to -100 while endpoints are at y=0.
    // Analytical extremum is at t=0.5 -> y = -50 (NOT control point -100!).
    let mut quad = VectorPath::new();
    quad.move_to(0.0, 0.0).quad_to(50.0, -100.0, 100.0, 0.0);
    let qb = quad.bounding_box().expect("quad bbox");
    assert!(approx_eq(qb.y, -50.0, 1e-6));
    assert!(approx_eq(qb.height, 50.0, 1e-6));

    // Adaptive flattening must yield more points at tighter tolerance and stay within tolerance.
    let coarse = quad.flatten(2.0);
    let fine = quad.flatten(0.05);
    assert_eq!(coarse.len(), 1);
    assert_eq!(fine.len(), 1);
    assert!(fine[0].len() > coarse[0].len());
    assert_eq!(fine[0].first(), Some(&(0.0, 0.0)));
    assert_eq!(fine[0].last(), Some(&(100.0, 0.0)));

    // Check every flattened point of a circle lies within tolerance of radius R.
    let circle = VectorPath::from_ellipse(0.0, 0.0, 50.0, 50.0);
    let contours = circle.flatten(0.05);
    assert_eq!(contours.len(), 1);
    assert!(contours[0].len() >= 32);
    for &(x, y) in &contours[0] {
        let dist = x.hypot(y);
        assert!(
            (dist - 50.0).abs() < 0.15,
            "flattened point ({x}, {y}) drifted to r={dist}"
        );
    }

    // SVG serializer must sanitize -0.0 and NaN safely.
    let mut weird = VectorPath::new();
    weird.move_to(-0.0, f64::NAN).line_to(1.23456, 2.0);
    assert_eq!(weird.to_svg_path_d(), "M0 0 L1.235 2");
}

// ============================================================================
// 3. All 18 Hancom Border Line Styles -> StrokePlan Resolver
// ============================================================================

#[test]
fn all_18_hancom_border_styles_resolve_stroke_plans() {
    assert_eq!(BorderLineStyle::ALL.len(), 18);
    let base = PaintColor::rgb(100, 120, 140);

    for style in BorderLineStyle::ALL {
        let plan = style.resolve_stroke_plan(0.0, 10.0, 200.0, 10.0, 3.0, base);
        assert_eq!(plan.border_style, style);

        match style {
            BorderLineStyle::None => assert!(plan.is_empty()),
            BorderLineStyle::Solid => {
                assert_eq!(plan.strokes.len(), 1);
                assert!(plan.strokes[0].style.dash_array.is_empty());
            }
            BorderLineStyle::Dash
            | BorderLineStyle::Dot
            | BorderLineStyle::DashDot
            | BorderLineStyle::DashDotDot
            | BorderLineStyle::LongDash => {
                assert_eq!(plan.strokes.len(), 1);
                assert!(!plan.strokes[0].style.dash_array.is_empty());
            }
            BorderLineStyle::CircleDot => {
                assert_eq!(plan.strokes.len(), 1);
                assert_eq!(plan.strokes[0].style.cap, LineCap::Round);
                assert!(!plan.strokes[0].style.dash_array.is_empty());
            }
            BorderLineStyle::DoubleSlim
            | BorderLineStyle::SlimThick
            | BorderLineStyle::ThickSlim => {
                assert_eq!(plan.strokes.len(), 2);
                if style == BorderLineStyle::SlimThick {
                    assert!(plan.strokes[0].style.width < plan.strokes[1].style.width);
                } else if style == BorderLineStyle::ThickSlim {
                    assert!(plan.strokes[0].style.width > plan.strokes[1].style.width);
                }
            }
            BorderLineStyle::SlimThickSlim => {
                assert_eq!(plan.strokes.len(), 3);
                assert!(plan.strokes[1].style.width > plan.strokes[0].style.width);
                assert!(plan.strokes[1].style.width > plan.strokes[2].style.width);
            }
            BorderLineStyle::Wave => {
                assert_eq!(plan.strokes.len(), 1);
                assert!(matches!(plan.strokes[0].geometry, StrokeGeometry::Path(_)));
            }
            BorderLineStyle::DoubleWave => {
                assert_eq!(plan.strokes.len(), 2);
                assert!(matches!(plan.strokes[0].geometry, StrokeGeometry::Path(_)));
                assert!(matches!(plan.strokes[1].geometry, StrokeGeometry::Path(_)));
            }
            BorderLineStyle::Thick3D | BorderLineStyle::Thick3DReverse => {
                assert_eq!(plan.strokes.len(), 3);
                // Top and bottom bands must differ (highlight vs shadow) and reverse when flipped.
                assert_ne!(plan.strokes[0].color, plan.strokes[2].color);
            }
            BorderLineStyle::Slim3D | BorderLineStyle::Slim3DReverse => {
                assert_eq!(plan.strokes.len(), 2);
                assert_ne!(plan.strokes[0].color, plan.strokes[1].color);
            }
        }
    }

    // Verify Thick3D vs Thick3DReverse invert highlight/shadow order.
    let fwd = BorderLineStyle::Thick3D.resolve_stroke_plan(0.0, 0.0, 100.0, 0.0, 3.0, base);
    let rev = BorderLineStyle::Thick3DReverse.resolve_stroke_plan(0.0, 0.0, 100.0, 0.0, 3.0, base);
    assert_eq!(fwd.strokes[0].color, rev.strokes[2].color);
    assert_eq!(fwd.strokes[2].color, rev.strokes[0].color);

    // Check v1 BorderLineKind round-trip.
    assert_eq!(
        BorderLineStyle::from(BorderLineKind::DashDotDot).to_border_line_kind(),
        BorderLineKind::DashDotDot
    );
}

// ============================================================================
// 4. ResourceArena Content-Addressed Deduplication & SHA-256
// ============================================================================

#[test]
fn sha256_fips_vectors_and_resource_arena_dedup() {
    // NIST FIPS 180-4 canonical SHA-256 test vectors.
    assert_eq!(
        sha256_hex(&sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(&sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_ne!(fnv1a_64(b"logo-a"), fnv1a_64(b"logo-b"));

    let mut arena = ResourceArena::new();
    let logo = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
    let id1 = arena.insert_image("image/png", logo.clone(), Some(64), Some(64));
    let id2 = arena.insert_image("image/png", logo.clone(), Some(64), Some(64));
    let id3 = arena.insert_image("image/jpeg", logo, Some(64), Some(64));
    assert_eq!(id1, id2);
    assert_ne!(id1, id3);
    assert_eq!(id1.svg_id(), "img-0");
    assert_eq!(id1.pdf_name(), "Im0");

    // Font dedup.
    let f1 = arena.insert_font("Noto Sans KR", false, false, vec![0, 1, 0, 0]);
    let f2 = arena.insert_font("Noto Sans KR", false, false, vec![0, 1, 0, 0]);
    let f3 = arena.insert_font("Noto Sans KR", true, false, vec![0, 1, 0, 0]);
    assert_eq!(f1, f2);
    assert_ne!(f1, f3);

    // Gradient dedup.
    let grad = PaintBrush::LinearGradient {
        x0: 0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 0.0,
        stops: vec![
            GradientStop::new(0.0, PaintColor::BLACK),
            GradientStop::new(1.0, PaintColor::WHITE),
        ],
        spread: SpreadMode::Pad,
    };
    let g1 = arena.insert_gradient(grad.clone());
    let g2 = arena.insert_gradient(grad);
    assert_eq!(g1, g2);

    // Clip dedup.
    let clip = ClipShape::RoundedRect {
        rect: rect_px(0.0, 0.0, 50.0, 50.0),
        rx: 4.0,
        ry: 4.0,
    };
    let c1 = arena.insert_clip(clip.clone());
    let c2 = arena.insert_clip(clip);
    assert_eq!(c1, c2);

    let stats = arena.stats();
    assert_eq!(stats.image_count, 2);
    assert_eq!(stats.font_count, 2);
    assert_eq!(stats.gradient_count, 1);
    assert_eq!(stats.clip_count, 1);
    assert_eq!(stats.dedup_hits, 4);

    // JSON round-trip + rebuild_indices preserves deduplication.
    let json = serde_json::to_string(&arena).expect("serialize arena");
    let mut restored: ResourceArena = serde_json::from_str(&json).expect("deserialize arena");
    restored.rebuild_indices();
    let f_again = restored.insert_font("Noto Sans KR", false, false, vec![0, 1, 0, 0]);
    assert_eq!(f_again, f1);
}

// ============================================================================
// 5. TextSourceTable Hit-Testing, Carets & Multi-Line Selection Rects
// ============================================================================

#[test]
fn text_source_table_hit_test_and_multiline_selection() {
    let mut table = TextSourceTable::new();
    // Paragraph 0 wrapped across 2 lines on page 0:
    // Line 0: "Hello " (chars 0..6) at x=50..110, y=100..116
    // Line 1: "World!" (chars 6..12) at x=50..110, y=120..136
    // Paragraph 1 on page 1:
    // Line 0: "한글테스트" (chars 0..5) at x=50..150, y=80..98
    let id0 = table.insert_run(
        LogicalPos::new(0, 0, 0),
        0,
        50.0,
        100.0,
        60.0,
        16.0,
        113.0,
        "Hello ",
    );
    let id1 = table.insert_run(
        LogicalPos::new(0, 0, 6),
        0,
        50.0,
        120.0,
        60.0,
        16.0,
        133.0,
        "World!",
    );
    let id2 = table.insert_run(
        LogicalPos::new(0, 1, 0),
        1,
        50.0,
        80.0,
        100.0,
        18.0,
        94.0,
        "한글테스트",
    );
    assert_eq!(id0, TextSourceId(0));
    assert_eq!(id1, TextSourceId(1));
    assert_eq!(id2, TextSourceId(2));

    // Exact hit in middle of "Hello " -> x=80 is char index 3 ('l'|'l').
    let hit = table.hit_test(0, 80.0, 108.0).expect("exact hit");
    assert!(hit.exact_hit);
    assert_eq!(hit.source_id, id0);
    assert_eq!(hit.logical_pos, LogicalPos::new(0, 0, 3));
    assert!(approx_eq(hit.caret_x, 80.0, 1e-6));

    // Margin click to the right of Line 1 snaps to end of "World!".
    let near = table.hit_test(0, 200.0, 128.0).expect("nearest hit");
    assert!(!near.exact_hit);
    assert_eq!(near.source_id, id1);
    assert_eq!(near.logical_pos, LogicalPos::new(0, 0, 12));
    assert!(approx_eq(near.caret_x, 110.0, 1e-6));

    // Caret lookup in Korean run on page 1 (20px per Hangul syllable).
    let (caret_page, caret_rect) = table
        .caret_rect_for_logical(LogicalPos::new(0, 1, 2))
        .expect("caret lookup");
    assert_eq!(caret_page, 1);
    assert!(approx_eq(caret_rect.x, 90.0, 1e-6));

    // Multi-line + multi-page selection from (0, 0, 2) "llo " through (0, 1, 3) "한글테".
    let rects = table.selection_rects(LogicalPos::new(0, 0, 2), LogicalPos::new(0, 1, 3));
    assert_eq!(rects.len(), 3);
    // Line 0 slice: chars 2..6 -> x=70, width=40
    assert_eq!(rects[0].page_idx, 0);
    assert!(approx_eq(rects[0].x, 70.0, 1e-6));
    assert!(approx_eq(rects[0].width, 40.0, 1e-6));
    // Line 1 full run: chars 6..12 -> x=50, width=60
    assert_eq!(rects[1].page_idx, 0);
    assert!(approx_eq(rects[1].x, 50.0, 1e-6));
    assert!(approx_eq(rects[1].width, 60.0, 1e-6));
    // Page 1 partial run: chars 0..3 -> x=50, width=60
    assert_eq!(rects[2].page_idx, 1);
    assert!(approx_eq(rects[2].x, 50.0, 1e-6));
    assert!(approx_eq(rects[2].width, 60.0, 1e-6));

    // Reversed selection endpoints produce identical rectangles and extracted text!
    let rev_rects = table.selection_rects(LogicalPos::new(0, 1, 3), LogicalPos::new(0, 0, 2));
    assert_eq!(rects, rev_rects);
    assert_eq!(
        table.extract_text(LogicalPos::new(0, 0, 2), LogicalPos::new(0, 1, 3)),
        "llo World!\n한글테"
    );
}

// ============================================================================
// 6. BackendCapabilities & Automatic Lowering Pass
// ============================================================================

#[test]
fn backend_capabilities_invariants_and_lowering_pass() {
    for kind in [
        BackendKind::Svg,
        BackendKind::PngTinySkia,
        BackendKind::PdfVector,
        BackendKind::Canvas2D,
        BackendKind::Html5,
    ] {
        let caps = BackendCapabilities::for_backend(kind);
        assert!(caps.is_self_consistent());
        assert!(validate_capabilities(&caps).is_valid());
    }

    // Contradictory capabilities must fail validation.
    let mut bad_caps = BackendCapabilities::png_tiny_skia();
    bad_caps.vector_text = true;
    assert!(!bad_caps.is_self_consistent());
    assert!(!validate_capabilities(&bad_caps).is_valid());

    // Build commands containing conical gradient, square gradient, unsafe link, wave border,
    // unsupported blend mode, and editor-only control mark.
    let mut caps = BackendCapabilities::svg();
    caps.supported_blend_modes = vec![BlendMode::Normal, BlendMode::Multiply];

    let cmds = vec![
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 100.0, 100.0),
            brush: PaintBrush::ConicalGradient {
                cx: 50.0,
                cy: 50.0,
                start_angle: 0.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                    GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                ],
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 80.0, 80.0),
            brush: PaintBrush::SquareGradient {
                rect: rect_px(10.0, 10.0, 80.0, 80.0),
                stops: vec![
                    GradientStop::new(0.0, PaintColor::WHITE),
                    GradientStop::new(1.0, PaintColor::BLACK),
                ],
            },
        },
        PaintCommand::PushOpacity {
            opacity: 0.8,
            blend_mode: BlendMode::ColorBurn,
            isolated: false,
        },
        PaintCommand::StrokeLine {
            x1: 0.0,
            y1: 50.0,
            x2: 100.0,
            y2: 50.0,
            stroke: StrokeStyle::solid(2.0),
            color: PaintColor::BLACK,
            border_style: BorderLineStyle::DoubleWave,
        },
        PaintCommand::PopOpacity,
        PaintCommand::TextControlMark {
            rect: rect_px(5.0, 5.0, 8.0, 12.0),
            kind: ControlMarkKind::ParaEnd,
            color: PaintColor::rgb(0, 128, 255),
        },
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect_px(0.0, 0.0, 50.0, 15.0),
            "javascript:alert(1)",
        )),
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect_px(0.0, 20.0, 50.0, 15.0),
            "https://example.org",
        )),
    ];

    let opts = LoweringOptions {
        conical_wedges: 16,
        square_bands: 8,
        expand_compound_borders: true,
        strip_unsafe_links: true,
    };
    let (lowered, report) = lower_commands_for_backend(&cmds, &caps, RenderProfile::Print, &opts);

    assert_eq!(report.lowered_conical_gradients, 1);
    assert_eq!(report.lowered_square_gradients, 1);
    assert_eq!(report.lowered_blend_modes, 1);
    assert_eq!(report.expanded_borders, 1);
    assert_eq!(report.stripped_editor_only, 1);
    assert_eq!(report.stripped_links, 1);

    // No conical/square gradients, no ColorBurn, no TextControlMark, and no javascript: URI remain.
    assert!(!lowered.iter().any(|c| matches!(
        c,
        PaintCommand::FillRect {
            brush: PaintBrush::ConicalGradient { .. } | PaintBrush::SquareGradient { .. },
            ..
        }
    )));
    assert!(!lowered.iter().any(|c| matches!(
        c,
        PaintCommand::PushOpacity {
            blend_mode: BlendMode::ColorBurn,
            ..
        }
    )));
    assert!(
        !lowered
            .iter()
            .any(|c| matches!(c, PaintCommand::TextControlMark { .. }))
    );
    assert_eq!(
        lowered
            .iter()
            .filter(|c| matches!(c, PaintCommand::Annotation(_)))
            .count(),
        1
    );
    // DoubleWave expanded into 2 StrokePath commands.
    assert_eq!(
        lowered
            .iter()
            .filter(|c| matches!(c, PaintCommand::StrokePath { .. }))
            .count(),
        2
    );
}

// ============================================================================
// 7. PaintValidator Structural Invariant Checks
// ============================================================================

#[test]
fn validator_catches_unbalanced_stacks_nonfinite_coords_and_missing_resources() {
    // 1. Legacy v1 PageLayerTree with unbalanced clip + NaN rect.
    let bad_v1 = PageLayerTree {
        schema_version: PAINT_IR_SCHEMA_VERSION,
        revision: 1,
        page_index: 0,
        width_px: 595.0,
        height_px: 842.0,
        layers: vec![PaintLayer {
            plane: ReplayPlane::Body,
            ops: vec![
                PaintOp::ClipRectPush {
                    x: 0.0,
                    y: 0.0,
                    width: 100.0,
                    height: 100.0,
                },
                PaintOp::FillRect {
                    x: f64::NAN,
                    y: 0.0,
                    width: -5.0,
                    height: 10.0,
                    color: ColorRef::BLACK,
                },
            ],
        }],
        debug_ops: Vec::new(),
        text_ir_v2: Vec::new(),
    };
    let rep_v1 = validate_page_tree(&bad_v1);
    assert!(!rep_v1.is_valid());
    assert!(
        rep_v1
            .issues
            .iter()
            .any(|i| i.code == ValidationCode::UnbalancedClipStack)
    );
    assert!(
        rep_v1
            .issues
            .iter()
            .any(|i| i.code == ValidationCode::NonFiniteCoordinate)
    );

    // 2. PaintDocument with missing image resource, invalid bookmark page, unsafe URI, and bad opacity.
    let mut doc = PaintDocument::new(42, RenderProfile::Screen);
    let mut page = PaintPage::new(0, 595.0, 842.0);
    page.tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Leaf {
            commands: vec![
                PaintCommand::DrawImage {
                    rect: rect_px(10.0, 10.0, 50.0, 50.0),
                    resource_id: ImageResourceId(99),
                    source_crop: None,
                    opacity: 1.5,
                    effect: ImageEffectSpec::default(),
                },
                PaintCommand::Save,
            ],
        },
    );
    page.links.push(LinkAnnotation::uri(
        rect_px(0.0, 0.0, 20.0, 10.0),
        "javascript:void(0)",
    ));
    doc.add_page(page);
    doc.bookmarks
        .push(BookmarkNode::new("Out of range", 5, 0.0));

    let rep = validate_paint_document(&doc);
    assert!(!rep.is_valid());
    let codes: Vec<ValidationCode> = rep.issues.iter().map(|i| i.code).collect();
    assert!(codes.contains(&ValidationCode::MissingImageResource));
    assert!(codes.contains(&ValidationCode::InvalidOpacityRange));
    assert!(codes.contains(&ValidationCode::UnbalancedSaveStack));
    assert!(codes.contains(&ValidationCode::UnsafeLinkUri));
    assert!(codes.contains(&ValidationCode::InvalidBookmarkPage));

    // 3. Valid PaintDocument passes cleanly with zero errors.
    let mut good = PaintDocument::new(1, RenderProfile::Screen);
    let img_id = good
        .resources
        .insert_image("image/png", vec![1, 2, 3], Some(10), Some(10));
    let mut p0 = PaintPage::new(0, 595.0, 842.0);
    p0.tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::DrawImage {
            rect: rect_px(10.0, 10.0, 50.0, 50.0),
            resource_id: img_id,
            source_crop: None,
            opacity: 1.0,
            effect: ImageEffectSpec::default(),
        },
    );
    p0.links.push(LinkAnnotation::internal(
        rect_px(10.0, 70.0, 80.0, 14.0),
        0,
        10.0,
        200.0,
    ));
    good.add_page(p0);
    good.bookmarks.push(
        BookmarkNode::new("Chapter 1", 0, 20.0).with_children(vec![BookmarkNode::new(
            "Section 1.1",
            0,
            120.0,
        )]),
    );
    assert_eq!(good.bookmarks[0].total_count(), 2);
    assert_eq!(good.bookmarks[0].max_depth(), 2);
    assert!(good.validate().is_valid());
    assert!(approx_eq(commands::rad_to_deg(PI), 180.0, 1e-9));
}

#[test]
fn paint_document_full_serde_roundtrip_and_text_decorations() {
    let mut doc = PaintDocument::new(7, RenderProfile::Screen);
    let img_id =
        doc.resources
            .insert_image("image/png", vec![0x89, b'P', b'N', b'G'], Some(4), Some(4));
    let font_id = doc
        .resources
        .insert_font("Batang", false, false, vec![0, 1, 0, 0]);

    let dec = TextDecorations {
        underline: Some(UnderlineSpec {
            style: UnderlineStyle::Wave,
            color: Some(PaintColor::rgb(200, 0, 0)),
            position: UnderlinePosition::Bottom,
        }),
        strikeout: Some(StrikeoutSpec {
            style: StrikeoutStyle::Double,
            color: Some(PaintColor::rgb(0, 0, 200)),
        }),
        overline: Some(OverlineSpec {
            style: UnderlineStyle::Single,
            color: None,
        }),
        sym_marks: vec![SymMarkPosition {
            x: 15.0,
            y: 8.0,
            kind: SymMarkKind::DotAbove,
            size_px: 2.5,
            color: Some(PaintColor::BLACK),
        }],
        outline: TextOutlineStyle::ThickSolid,
        outline_color: Some(PaintColor::rgb(40, 40, 40)),
        shadow: Some(TextShadow {
            kind: TextShadowKind::Continuous,
            offset_x_px: 1.5,
            offset_y_px: 1.5,
            color: PaintColor::rgba(0, 0, 0, 128),
        }),
        emboss: EmbossMode::Emboss,
        rotated: Some(RotatedText {
            angle_deg: -15.0,
            pivot_x: 10.0,
            pivot_y: 20.0,
        }),
        ruby: Some(RubyRun {
            main_text: "漢字".into(),
            sub_text: "한자".into(),
            position: RubyPosition::Top,
            align: RubyAlign::Center,
            sub_font_size_px: 6.0,
            sub_x: 10.0,
            sub_y: 6.0,
            sub_width_px: 14.0,
        }),
        shade_color: Some(PaintColor::rgb(255, 255, 180)),
    };
    assert!(!dec.is_empty());
    assert!(dec.is_finite());

    let mut page = PaintPage::new(0, 794.0, 1123.0);
    page.tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::semantic_group(
            SemanticRole::Paragraph,
            vec![LayerNode::leaf(vec![
                PaintCommand::FillRect {
                    rect: rect_px(0.0, 0.0, 100.0, 50.0),
                    brush: PaintBrush::ImagePattern {
                        resource_id: img_id,
                        mode: ImageFillMode::TileAll,
                        opacity: 0.9,
                        transform: Transform2D::identity(),
                    },
                },
                PaintCommand::DrawText {
                    x: 10.0,
                    y: 20.0,
                    text: "漢字".into(),
                    font_family: "Batang".into(),
                    font_resource_id: Some(font_id),
                    font_size_px: 12.0,
                    bold: false,
                    italic: false,
                    color: PaintColor::BLACK,
                    width_px: 24.0,
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(dec),
                    source_id: None,
                    editor_only: false,
                },
                PaintCommand::Annotation(LinkAnnotation::uri(
                    rect_px(10.0, 8.0, 24.0, 14.0),
                    "https://example.com/doc",
                )),
            ])],
        ),
    );
    doc.add_page(page);
    assert!(doc.validate().is_valid());

    let json = serde_json::to_string(&doc).expect("serialize PaintDocument");
    let mut restored: PaintDocument =
        serde_json::from_str(&json).expect("deserialize PaintDocument");
    restored.resources.rebuild_indices();
    restored.text_sources.rebuild_indices();
    assert_eq!(restored.page_count(), 1);
    assert!(restored.validate().is_valid());
}

#[test]
fn text_source_table_rtl_and_custom_char_offsets() {
    let mut table = TextSourceTable::new();
    // Non-uniform advances for "Wi" (W = 14px, i = 4px => [0, 14, 18])
    table.push_box(VisualGlyphBox {
        id: TextSourceId(0),
        page_idx: 0,
        x: 10.0,
        y: 20.0,
        width: 18.0,
        height: 12.0,
        baseline_y: 30.0,
        text: "Wi".into(),
        logical_start: LogicalPos::new(0, 0, 0),
        char_len: 2,
        char_offsets_x: Some(vec![0.0, 14.0, 18.0]),
        is_rtl: false,
        ends_line: false,
        ends_paragraph: false,
    });
    // RTL run of 2 chars over x=100..120 (logical char 0 is on the right side x=110..120)
    table.push_box(VisualGlyphBox {
        id: TextSourceId(0),
        page_idx: 0,
        x: 100.0,
        y: 20.0,
        width: 20.0,
        height: 12.0,
        baseline_y: 30.0,
        text: "אב".into(),
        logical_start: LogicalPos::new(0, 0, 2),
        char_len: 2,
        char_offsets_x: None,
        is_rtl: true,
        ends_line: true,
        ends_paragraph: true,
    });

    // Click at x=22 on "Wi" -> local=12, closer to 14 (char 1) than 0 or 18.
    let hit_ltr = table.hit_test(0, 22.0, 25.0).expect("hit LTR");
    assert_eq!(hit_ltr.logical_pos, LogicalPos::new(0, 0, 1));
    assert!(approx_eq(hit_ltr.caret_x, 24.0, 1e-6));

    // Selection of only "W" (0..1) must be exact 14px wide.
    let sel_w = table.selection_rects(LogicalPos::new(0, 0, 0), LogicalPos::new(0, 0, 1));
    assert_eq!(sel_w.len(), 1);
    assert!(approx_eq(sel_w[0].x, 10.0, 1e-6));
    assert!(approx_eq(sel_w[0].width, 14.0, 1e-6));

    // Click near right edge of RTL run (x=119) -> logical offset 2 (start of RTL run).
    let hit_rtl = table.hit_test(0, 119.0, 25.0).expect("hit RTL");
    assert_eq!(hit_rtl.logical_pos, LogicalPos::new(0, 0, 2));
}

#[test]
fn lowering_decomposes_hatches_and_clip_paths_when_unsupported() {
    let mut caps = BackendCapabilities::canvas_2d();
    caps.hatch_patterns = false;
    caps.clip_paths = false;

    let mut doc = PaintDocument::new(1, RenderProfile::Screen);
    let mut page = PaintPage::new(0, 200.0, 200.0);
    page.tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::RoundedRect {
                rect: rect_px(10.0, 10.0, 80.0, 60.0),
                rx: 6.0,
                ry: 6.0,
            },
            child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: rect_px(10.0, 10.0, 80.0, 60.0),
                brush: PaintBrush::HatchPattern {
                    kind: HatchStyle::CrossDiagonal,
                    fg: PaintColor::BLACK,
                    bg: Some(PaintColor::WHITE),
                    spacing_pt: 6.0,
                    line_width_pt: 0.75,
                },
            }])),
        },
    );
    doc.add_page(page);

    let (lowered_doc, rep) = doc.lower_for_backend(&caps, &LoweringOptions::default());
    assert_eq!(rep.lowered_clip_paths, 1);
    assert_eq!(rep.lowered_hatches, 1);
    let flat = lowered_doc.pages[0].tree.flatten_to_commands();
    // ClipShape::RoundedRect lowered to ClipShape::Rect, and hatch lowered to StrokeLines.
    assert!(flat.iter().any(|c| matches!(
        c,
        PaintCommand::PushClip {
            shape: ClipShape::Rect(_)
        }
    )));
    assert!(
        flat.iter()
            .any(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );
    assert!(lowered_doc.validate().is_valid());
}

#[test]
fn validator_catches_plane_order_duplicates_and_excessive_nesting() {
    let mut bad_tree = SceneLayerTree::new(0, 400.0, 400.0);
    // Corrupt planes: duplicate and out of order.
    bad_tree.planes = vec![
        PlaneLayer::new(PaintPlane::FlowContent),
        PlaneLayer::new(PaintPlane::MasterBackground),
        PlaneLayer::new(PaintPlane::FlowContent),
    ];
    let rep = validate_scene_tree(&bad_tree, None);
    assert!(!rep.is_valid());
    let codes: Vec<ValidationCode> = rep.issues.iter().map(|i| i.code).collect();
    assert!(codes.contains(&ValidationCode::OutOfOrderPlanes));
    assert!(codes.contains(&ValidationCode::DuplicatePlane));

    // Deeply nested node tree exceeding MAX_LAYER_NESTING_DEPTH.
    let mut deep = LayerNode::leaf(Vec::new());
    for _ in 0..=MAX_LAYER_NESTING_DEPTH + 2 {
        deep = LayerNode::group(vec![deep]);
    }
    let mut deep_tree = SceneLayerTree::new(0, 400.0, 400.0);
    deep_tree.push_node(PaintPlane::FlowContent, deep);
    let deep_rep = validate_scene_tree(&deep_tree, None);
    assert!(!deep_rep.is_valid());
    assert!(
        deep_rep
            .issues
            .iter()
            .any(|i| i.code == ValidationCode::ExcessiveNestingDepth)
    );
}

// ============================================================================
// 6. Multi-Pass Paint IR Optimizer (src/paint/optimize.rs)
// ============================================================================

fn make_text_cmd(x: f64, y: f64, text: &str, font_size_px: f64, width_px: f64) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.to_string(),
        font_family: "NanumGothic".to_string(),
        font_resource_id: None,
        font_size_px,
        bold: false,
        italic: false,
        color: PaintColor::BLACK,
        width_px,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

#[test]
fn optimizer_pass1_elides_identity_states_empty_groups_and_folds_transforms() {
    let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);

    // Empty group & empty leaf must be dropped.
    tree.push_node(PaintPlane::FlowContent, LayerNode::group(vec![]));
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(vec![]));

    // Nested identity transform + opacity 1.0 + two composable transforms -> single folded transform.
    let nested = LayerNode::Transform {
        matrix: Transform2D::identity(),
        child: Box::new(LayerNode::Opacity {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            child: Box::new(LayerNode::Transform {
                matrix: Transform2D::translate(10.0, 5.0),
                child: Box::new(LayerNode::Transform {
                    matrix: Transform2D::translate(20.0, 15.0),
                    child: Box::new(LayerNode::leaf(vec![
                        PaintCommand::Save,
                        PaintCommand::ConcatTransform(Transform2D::identity()),
                        PaintCommand::Restore,
                        PaintCommand::PushOpacity {
                            opacity: 1.0,
                            blend_mode: BlendMode::Normal,
                            isolated: false,
                        },
                        PaintCommand::FillRect {
                            rect: rect_px(0.0, 0.0, 40.0, 20.0),
                            brush: PaintBrush::Solid(PaintColor::rgb(20, 40, 60)),
                        },
                        PaintCommand::PopOpacity,
                    ])),
                }),
            }),
        }),
    };
    tree.push_node(PaintPlane::FlowContent, nested);

    // Inverse transforms cancel completely -> identity elided!
    let canceling = LayerNode::Transform {
        matrix: Transform2D::translate(50.0, 0.0),
        child: Box::new(LayerNode::Transform {
            matrix: Transform2D::translate(-50.0, 0.0),
            child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: rect_px(10.0, 10.0, 15.0, 15.0),
                brush: PaintBrush::Solid(PaintColor::rgb(0, 128, 0)),
            }])),
        }),
    };
    tree.push_node(PaintPlane::FlowContent, canceling);

    // Semantic group must be preserved when preserve_semantic_groups = true.
    let semantic = LayerNode::semantic_group(
        SemanticRole::Paragraph,
        vec![LayerNode::leaf(vec![PaintCommand::FillRect {
            rect: rect_px(100.0, 100.0, 30.0, 10.0),
            brush: PaintBrush::Solid(PaintColor::rgb(10, 10, 10)),
        }])],
    );
    tree.push_node(PaintPlane::FlowContent, semantic);

    let mut opts = OptimizeOptions::fast();
    opts.clip_culling = false;
    let stats = optimize_scene_tree(&mut tree, &opts);

    assert!(stats.nodes_after < stats.nodes_before);
    assert!(stats.elided_states >= 6);
    assert!(stats.transforms_folded >= 2);
    assert!(stats.groups_elided >= 1);

    let flow_nodes = &tree.plane(PaintPlane::FlowContent).unwrap().nodes;
    assert_eq!(flow_nodes.len(), 3);

    // First node must be a single Transform(translate(30, 20)) wrapping a clean 1-command Leaf.
    match &flow_nodes[0] {
        LayerNode::Transform { matrix, child } => {
            assert!(approx_eq(matrix.e, 30.0, 1e-9));
            assert!(approx_eq(matrix.f, 20.0, 1e-9));
            match child.as_ref() {
                LayerNode::Leaf { commands } => assert_eq!(commands.len(), 1),
                other => panic!("expected Leaf inside folded Transform, got {other:?}"),
            }
        }
        other => panic!("expected folded Transform, got {other:?}"),
    }

    // Second node had canceling transforms so it must unwrap straight to Leaf.
    assert!(matches!(flow_nodes[1], LayerNode::Leaf { .. }));

    // Third node preserves semantic GroupMetadata.
    assert!(matches!(
        &flow_nodes[2],
        LayerNode::Group {
            metadata: Some(m),
            ..
        } if m.role == Some(SemanticRole::Paragraph)
    ));
    assert!(validate_scene_tree(&tree, None).is_valid());
}

#[test]
fn optimizer_pass2_culls_disjoint_and_degenerate_while_preserving_text_overhang() {
    let mut tree = SceneLayerTree::new(0, 400.0, 400.0);

    // 1. Strictly off-page rect -> culled.
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(500.0, 500.0, 40.0, 40.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
        },
    );
    // 2. Degenerate zero-area rect -> culled.
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(20.0, 20.0, 0.0, 50.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 255, 0)),
        },
    );
    // 3. Subtree clipped to [10..60]x[10..60] containing one inside and one outside rect.
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::Rect(rect_px(10.0, 10.0, 50.0, 50.0)),
            child: Box::new(LayerNode::leaf(vec![
                PaintCommand::FillRect {
                    rect: rect_px(20.0, 20.0, 10.0, 10.0),
                    brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
                },
                PaintCommand::FillRect {
                    rect: rect_px(100.0, 100.0, 30.0, 30.0),
                    brush: PaintBrush::Solid(PaintColor::rgb(128, 128, 0)),
                },
            ])),
        },
    );
    // 4. Redundant clip strictly larger than page bounds -> elided.
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::Rect(rect_px(-50.0, -50.0, 600.0, 600.0)),
            child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: rect_px(10.0, 10.0, 20.0, 20.0),
                brush: PaintBrush::Solid(PaintColor::rgb(80, 80, 80)),
            }])),
        },
    );
    // 5. Text run whose baseline is slightly below the bottom of a tight clip rect (overhang
    //    safety: within 2*font_size_px margin) MUST NOT be falsely culled!
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::Rect(rect_px(0.0, 0.0, 200.0, 100.0)),
            child: Box::new(LayerNode::leaf(vec![make_text_cmd(
                10.0,
                115.0,
                "Overhang 안전",
                16.0,
                80.0,
            )])),
        },
    );
    // 6. Text with shadow opts out of culling completely.
    let mut shadowed_text = make_text_cmd(450.0, 450.0, "Shadow", 14.0, 50.0);
    if let PaintCommand::DrawText {
        ref mut decorations,
        ..
    } = shadowed_text
    {
        decorations.shadow = Some(TextShadow {
            kind: TextShadowKind::Drop,
            offset_x_px: -80.0,
            offset_y_px: -80.0,
            color: PaintColor::BLACK,
        });
    }
    tree.push_command(PaintPlane::FlowContent, shadowed_text);

    let stats = optimize_scene_tree_with_level(&mut tree, OptimizeLevel::Fast);
    assert_eq!(stats.culled_by_clip, 3);
    assert!(stats.elided_states >= 1);

    let flat = tree.flatten_to_commands();
    // Both text commands must survive!
    let text_count = flat
        .iter()
        .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
        .count();
    assert_eq!(text_count, 2);
    // Only 2 surviving FillRects (the one inside the clip and the one inside the elided clip).
    let rect_count = flat
        .iter()
        .filter(|c| matches!(c, PaintCommand::FillRect { .. }))
        .count();
    assert_eq!(rect_count, 2);
}

#[test]
fn optimizer_pass3_batches_identical_fills_and_solid_strokes_safely() {
    let mut tree = SceneLayerTree::new(0, 600.0, 600.0);
    let blue = PaintColor::rgb(30, 90, 200);
    let semi_red = PaintColor::rgba(200, 30, 30, 128);

    // 4 consecutive identical opaque FillRects -> must batch into 1 FillPath (3 merges).
    for i in 0..4 {
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: rect_px(10.0 + (i as f64) * 30.0, 10.0, 20.0, 20.0),
                brush: PaintBrush::Solid(blue),
            },
        );
    }

    // 5 consecutive identical solid horizontal table rules -> must batch into 1 StrokePath (4 merges).
    for i in 0..5 {
        let y = 100.0 + (i as f64) * 20.0;
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::StrokeLine {
                x1: 10.0,
                y1: y,
                x2: 300.0,
                y2: y,
                stroke: StrokeStyle::solid(1.0),
                color: PaintColor::BLACK,
                border_style: BorderLineStyle::Solid,
            },
        );
    }

    // 2 consecutive dashed lines -> MUST NOT batch (preserves dash phase alignment).
    for i in 0..2 {
        let y = 250.0 + (i as f64) * 15.0;
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::StrokeLine {
                x1: 10.0,
                y1: y,
                x2: 200.0,
                y2: y,
                stroke: StrokeStyle::dashed(1.0, vec![4.0, 2.0]),
                color: PaintColor::BLACK,
                border_style: BorderLineStyle::Solid,
            },
        );
    }

    // 2 overlapping semi-transparent FillRects -> MUST NOT batch (alpha double-blending differs).
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(10.0, 300.0, 60.0, 60.0),
            brush: PaintBrush::Solid(semi_red),
        },
    );
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(30.0, 320.0, 60.0, 60.0),
            brush: PaintBrush::Solid(semi_red),
        },
    );

    let mut opts = OptimizeOptions::aggressive();
    opts.occlusion_culling = false;
    let stats = optimize_scene_tree(&mut tree, &opts);
    assert_eq!(stats.batched_merges, 3 + 4);

    let flat = tree.flatten_to_commands();
    // 1 batched FillPath + 1 batched StrokePath + 2 dashed StrokeLines + 2 overlapping semi-transparent FillRects = 6.
    assert_eq!(flat.len(), 6);
    assert!(matches!(flat[0], PaintCommand::FillPath { .. }));
    assert!(matches!(flat[1], PaintCommand::StrokePath { .. }));
    assert!(matches!(flat[2], PaintCommand::StrokeLine { .. }));
    assert!(matches!(flat[3], PaintCommand::StrokeLine { .. }));
    assert!(matches!(flat[4], PaintCommand::FillRect { .. }));
    assert!(matches!(flat[5], PaintCommand::FillRect { .. }));
}

#[test]
fn optimizer_pass4_occlusion_culling_and_pixel_exact_equivalence() {
    let mut tree = SceneLayerTree::new(0, 128.0, 128.0);

    // Earlier geometry completely buried under an opaque cover rect [10..110]x[10..110].
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(20.0, 20.0, 30.0, 30.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
        },
    );
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(40.0, 40.0, 40.0, 40.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 255, 0)),
        },
    );
    // Partially protruding rect [0..40]x[20..50] MUST NOT be occluded.
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(0.0, 20.0, 40.0, 30.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
        },
    );
    // Searchable text under opaque cover MUST be preserved when preserve_searchable_text == true.
    tree.push_command(
        PaintPlane::FlowContent,
        make_text_cmd(30.0, 60.0, "HiddenSearch", 12.0, 50.0),
    );
    // Hyperlink annotation MUST NEVER be occluded.
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect_px(25.0, 25.0, 30.0, 20.0),
            "https://example.com",
        )),
    );
    // Opaque cover box [10..110]x[10..110].
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 100.0, 100.0),
            brush: PaintBrush::Solid(PaintColor::rgb(240, 240, 240)),
        },
    );
    // Semi-transparent top rect [15..50]x[15..50] MUST NOT occlude the cover box underneath!
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(15.0, 15.0, 35.0, 35.0),
            brush: PaintBrush::Solid(PaintColor::rgba(10, 20, 200, 128)),
        },
    );

    let unoptimized = tree.clone();
    let mut optimized = tree;
    let stats = optimize_scene_tree(&mut optimized, &OptimizeOptions::aggressive());

    assert_eq!(stats.culled_by_occlusion, 2);

    let flat_opt = optimized.flatten_to_commands();
    assert!(
        flat_opt
            .iter()
            .any(|c| matches!(c, PaintCommand::DrawText { .. }))
    );
    assert!(
        flat_opt
            .iter()
            .any(|c| matches!(c, PaintCommand::Annotation(_)))
    );

    // Verify exact pixel-for-pixel equivalence between unoptimized and aggressively optimized trees
    // over all solid/alpha rect/path primitives.
    let before_fb = rasterize_rects_for_test(&unoptimized, 128, 128);
    let after_fb = rasterize_rects_for_test(&optimized, 128, 128);
    assert_eq!(
        before_fb, after_fb,
        "optimizer MUST preserve 0-pixel-mismatch output"
    );
}

/// Minimal deterministic software rasterizer for solid/alpha `FillRect` & rect-based `FillPath`
/// commands used to verify zero-pixel-delta equivalence of Paint IR optimization passes.
fn rasterize_rects_for_test(tree: &SceneLayerTree, w: usize, h: usize) -> Vec<u8> {
    let mut fb = vec![255u8; w * h * 4];
    let cmds = tree.flatten_to_commands();
    let mut ctm = Transform2D::identity();
    let mut ctm_stack = Vec::new();
    let mut paint_rect = |cur_ctm: &Transform2D, r: crate::units::RectPx, c: PaintColor| {
        let wr = cur_ctm.transform_rect(r);
        let x0 = (wr.x.floor() as isize).clamp(0, w as isize) as usize;
        let y0 = (wr.y.floor() as isize).clamp(0, h as isize) as usize;
        let x1 = ((wr.x + wr.width).ceil() as isize).clamp(0, w as isize) as usize;
        let y1 = ((wr.y + wr.height).ceil() as isize).clamp(0, h as isize) as usize;
        let a = f32::from(c.a) / 255.0;
        let inv = 1.0 - a;
        for py in y0..y1 {
            for px in x0..x1 {
                let off = (py * w + px) * 4;
                fb[off] = (f32::from(c.r) * a + f32::from(fb[off]) * inv).round() as u8;
                fb[off + 1] = (f32::from(c.g) * a + f32::from(fb[off + 1]) * inv).round() as u8;
                fb[off + 2] = (f32::from(c.b) * a + f32::from(fb[off + 2]) * inv).round() as u8;
                fb[off + 3] = 255;
            }
        }
    };
    for cmd in &cmds {
        match cmd {
            PaintCommand::Save => ctm_stack.push(ctm),
            PaintCommand::Restore => {
                if let Some(p) = ctm_stack.pop() {
                    ctm = p;
                }
            }
            PaintCommand::ConcatTransform(m) => ctm = ctm.compose(m),
            PaintCommand::FillRect {
                rect,
                brush: PaintBrush::Solid(c),
            } => paint_rect(&ctm, *rect, *c),
            PaintCommand::FillPath {
                path,
                brush: PaintBrush::Solid(c),
                ..
            } => {
                // Each closed 5-verb rect subpath in FillPath: MoveTo, LineTo, LineTo, LineTo, Close.
                for chunk in path.verbs.chunks(5) {
                    if let [
                        PathVerb::MoveTo { x: x0, y: y0 },
                        PathVerb::LineTo { x: x1, .. },
                        PathVerb::LineTo { y: y1, .. },
                        PathVerb::LineTo { .. },
                        PathVerb::Close,
                    ] = *chunk
                    {
                        paint_rect(&ctm, rect_px(x0, y0, x1 - x0, y1 - y0), *c);
                    }
                }
            }
            _ => {}
        }
    }
    fb
}

// ============================================================================
// 7. 256x256 TileGrid Bitmask Dirty-Rect Diff Engine (src/paint/tiles.rs)
// ============================================================================

#[test]
fn tile_mask_inline_vs_spill_popcnt_tzcnt_and_coalescing() {
    // Standard A4 at 96 DPI: 4x5 = 20 tiles -> inline zero-alloc storage.
    let mut small = TileMask::new(4, 5);
    assert!(small.is_inline());
    assert_eq!(small.tile_count(), 20);
    assert!(small.is_empty());

    // Mark a 2x2 block at (1..=2, 1..=2) and a lone tile at (0, 4).
    small.mark_tile(1, 1);
    small.mark_tile(2, 1);
    small.mark_tile(1, 2);
    small.mark_tile(2, 2);
    small.mark_tile(0, 4);

    assert_eq!(small.count_dirty(), 5);
    let coords: Vec<(u32, u32)> = small.iter_dirty_coords().collect();
    assert_eq!(coords, vec![(1, 1), (2, 1), (1, 2), (2, 2), (0, 4)]);

    // Coalescing must merge the 2x2 block into a single 512x512 rect plus the (0,4) tile rect!
    let rects = small.coalesce_dirty_rects_device(794.0, 1123.0);
    assert_eq!(rects.len(), 2);
    assert_eq!(rects[0], rect_px(256.0, 256.0, 512.0, 512.0));
    assert_eq!(rects[1], rect_px(0.0, 1024.0, 256.0, 99.0));

    // Boundary inline capacity: 16x16 = 256 tiles stays inline.
    let mut exact256 = TileMask::new(16, 16);
    assert!(exact256.is_inline());
    exact256.set(0);
    exact256.set(63);
    exact256.set(64);
    exact256.set(127);
    exact256.set(128);
    exact256.set(255);
    assert_eq!(exact256.count_dirty(), 6);
    let indices: Vec<usize> = exact256.iter_dirty_indices().collect();
    assert_eq!(indices, vec![0, 63, 64, 127, 128, 255]);

    // Huge poster: 20x20 = 400 tiles spills transparently to Vec<u64>.
    let mut poster = TileMask::new(20, 20);
    assert!(!poster.is_inline());
    poster.set(317);
    poster.set(399);
    assert_eq!(poster.count_dirty(), 2);
    assert_eq!(
        poster.iter_dirty_indices().collect::<Vec<_>>(),
        vec![317, 399]
    );
    poster.mark_all();
    assert_eq!(poster.count_dirty(), 400);
}

#[test]
fn tile_grid_single_paragraph_edit_dirties_only_intersecting_tiles_and_replays_cleanly() {
    let build_doc_tree = |para2_text: &str, neg_zero: bool| {
        let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);
        // Full-page white background.
        tree.push_command(
            PaintPlane::MasterBackground,
            PaintCommand::FillRect {
                rect: rect_px(if neg_zero { -0.0 } else { 0.0 }, 0.0, 794.0, 1123.0),
                brush: PaintBrush::Solid(PaintColor::WHITE),
            },
        );
        // Paragraph 1 near top-left (tile (0, 0)): y=40.
        tree.push_command(
            PaintPlane::FlowContent,
            make_text_cmd(30.0, 40.0, "Header paragraph 1", 12.0, 120.0),
        );
        // Paragraph 2 in middle-right (inside tile (2, 2): x=550..650, y=580):
        // With 2*1.5*12 = 36px overhang margin -> x in [514..686], y in [532..622], strictly in tile (2, 2)!
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Transform {
                matrix: Transform2D::translate(550.0, 580.0),
                child: Box::new(LayerNode::leaf(vec![make_text_cmd(
                    0.0, 0.0, para2_text, 12.0, 100.0,
                )])),
            },
        );
        // Paragraph 3 near bottom-left (tile (0, 4)): y=1070.
        tree.push_command(
            PaintPlane::FlowContent,
            make_text_cmd(30.0, 1070.0, "Footer paragraph 3", 12.0, 120.0),
        );
        tree
    };

    let tree_v1 = build_doc_tree("Original middle paragraph", false);
    let tree_v1_neg_zero = build_doc_tree("Original middle paragraph", true);
    let tree_v2 = build_doc_tree("Edited middle paragraph!!", false);

    let grid_v1 = TileGrid::from_scene_tree(&tree_v1, 96.0);
    let grid_v1_neg = TileGrid::from_scene_tree(&tree_v1_neg_zero, 96.0);
    let grid_v2 = TileGrid::from_scene_tree(&tree_v2, 96.0);

    assert_eq!((grid_v1.cols, grid_v1.rows), (4, 5));

    // -0.0 vs +0.0 must produce 0 dirty tiles!
    let noop_diff = diff_grids(&grid_v1, &grid_v1_neg);
    assert!(noop_diff.is_empty());

    // Single-paragraph edit must dirty ONLY tile (2, 2) (index 2*4 + 2 = 10)!
    let diff = diff_grids(&grid_v1, &grid_v2);
    assert!(!diff.full_invalidation);
    assert_eq!(diff.tile_coords, vec![(2, 2)]);
    assert_eq!(diff.tile_indices, vec![10]);
    assert_eq!(
        diff.dirty_rects_device,
        vec![rect_px(512.0, 512.0, 256.0, 256.0)]
    );

    // All 19 untouched tiles must be strictly hash-equal.
    for idx in 0..20 {
        if idx != 10 {
            assert_eq!(grid_v1.tile_hashes[idx], grid_v2.tile_hashes[idx]);
        }
    }

    // Replay ONLY dirty tiles: must emit background rect + edited para 2 (wrapped in balanced
    // Save/ConcatTransform/Restore), and MUST NOT emit para 1 or para 3!
    let replayed = replay_dirty_tiles(&tree_v2, &diff.mask, 96.0);
    let texts: Vec<&str> = replayed
        .iter()
        .filter_map(|c| match c {
            PaintCommand::DrawText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(texts, vec!["Edited middle paragraph!!"]);

    // Replayed stream must be 100% stack-balanced and valid!
    let lifted = SceneLayerTree::from_flat_commands(794.0, 1123.0, &replayed);
    assert!(validate_scene_tree(&lifted, None).is_valid());

    // Viewport partitioning:
    // - (0..200, 0..200) covers only tile (0, 0), apron is (0..=1, 0..=1) -> tile (2, 2) is deferred.
    // - (0..300, 0..300) covers (0..=1, 0..=1), apron reaches (2, 2) -> tile (2, 2) is prefetch.
    // - (500..700, 500..700) overlaps tile (2, 2) directly -> tile (2, 2) is immediate.
    let sched_away = grid_v2.partition_viewport(&diff.mask, rect_px(0.0, 0.0, 200.0, 200.0));
    assert!(sched_away.immediate.is_empty());
    assert!(sched_away.prefetch.is_empty());
    assert_eq!(sched_away.deferred.count_dirty(), 1);

    let sched_apron = grid_v2.partition_viewport(&diff.mask, rect_px(0.0, 0.0, 300.0, 300.0));
    assert!(sched_apron.immediate.is_empty());
    assert_eq!(sched_apron.prefetch.count_dirty(), 1);
    assert!(sched_apron.deferred.is_empty());

    let sched_vis = grid_v2.partition_viewport(&diff.mask, rect_px(500.0, 500.0, 200.0, 200.0));
    assert_eq!(sched_vis.immediate.count_dirty(), 1);
    assert!(sched_vis.prefetch.is_empty());
    assert!(sched_vis.deferred.is_empty());

    // DPI/zoom change must trigger full invalidation.
    let grid_hi_dpi = TileGrid::from_scene_tree(&tree_v2, 192.0);
    let zoom_diff = diff_grids(&grid_v2, &grid_hi_dpi);
    assert!(zoom_diff.full_invalidation);
    assert_eq!(zoom_diff.count(), grid_hi_dpi.tile_count());
}

// ============================================================================
// 8. Skyline 2D Bin-Packing GlyphAtlas (src/paint/glyph_atlas.rs)
// ============================================================================

#[test]
fn glyph_atlas_key_bit_packing_roundtrip_and_no_field_bleed() {
    let key = GlyphAtlasKey::new(0xBEEF, 0xCAFE, 16_383, 3, 2, 0x3A55);
    assert_eq!(key.font_id(), 0xBEEF);
    assert_eq!(key.gid(), 0xCAFE);
    assert_eq!(key.size_q4(), 16_383);
    assert_eq!(key.subpx_x(), 3);
    assert_eq!(key.subpx_y(), 2);
    assert_eq!(key.flags(), 0x3A55);
    assert!((key.subpx_offset_x() - 0.75).abs() < 1e-6);
    assert!((key.subpx_offset_y() - 0.50).abs() < 1e-6);

    // Mask overflow bits must never bleed into adjacent fields.
    let masked = GlyphAtlasKey::new(1, 2, u16::MAX, 0xFF, 0xFF, u16::MAX);
    assert_eq!(masked.font_id(), 1);
    assert_eq!(masked.gid(), 2);
    assert_eq!(masked.size_q4(), 16_383);
    assert_eq!(masked.subpx_x(), 3);
    assert_eq!(masked.subpx_y(), 3);
    assert_eq!(masked.flags(), 16_383);

    // Subpixel phase binning for negative and positive coordinates.
    assert_eq!(GlyphAtlasKey::subpixel_bin(10.0), 0);
    assert_eq!(GlyphAtlasKey::subpixel_bin(10.3), 1);
    assert_eq!(GlyphAtlasKey::subpixel_bin(10.6), 2);
    assert_eq!(GlyphAtlasKey::subpixel_bin(10.9), 3);
    assert_eq!(GlyphAtlasKey::subpixel_bin(-0.2), 3);
}

#[test]
fn glyph_atlas_skyline_packing_no_overlaps_eviction_and_rgba_blitting() {
    let mut atlas = GlyphAtlas::new(256, 256);
    let mut placed: Vec<(GlyphAtlasKey, AtlasEntry, u8)> = Vec::new();

    // Pack 120 glyphs of diverse widths & heights into 256x256.
    for i in 0..120u16 {
        let w = 6 + (i % 13);
        let h = 8 + ((i * 7) % 15);
        let key = GlyphAtlasKey::new(1, i, 64, (i % 4) as u8, 0, 0);
        let fill_val = ((i % 200) + 50) as u8;
        let bmp = vec![fill_val; (w as usize) * (h as usize)];
        let entry = atlas
            .insert(key, w, h, 1, -10, &bmp)
            .expect("120 small glyphs must fit in 256x256");
        placed.push((key, entry, fill_val));
    }

    // Verify zero overlapping glyph rects (including 1px gutter padding!) and in-bounds placement.
    let pad = atlas.padding();
    for i in 0..placed.len() {
        let (_, a, val) = placed[i];
        assert!(a.x >= pad && a.y >= pad);
        assert!(a.x + a.w + pad <= atlas.page_width());
        assert!(a.y + a.h + pad <= atlas.page_height());
        assert_eq!(atlas.glyph_alpha(&a, 0, 0), val);
        assert_eq!(atlas.glyph_alpha(&a, a.w - 1, a.h - 1), val);

        let ax0 = a.x - pad;
        let ay0 = a.y - pad;
        let ax1 = a.x + a.w + pad;
        let ay1 = a.y + a.h + pad;
        for &(_, b, _) in &placed[(i + 1)..] {
            let bx0 = b.x - pad;
            let by0 = b.y - pad;
            let bx1 = b.x + b.w + pad;
            let by1 = b.y + b.h + pad;
            let overlaps = ax0 < bx1 && ax1 > bx0 && ay0 < by1 && ay1 > by0;
            assert!(!overlaps, "atlas rects overlapped: {a:?} vs {b:?}");
        }
    }

    // Verify skyline invariants: contiguous span covering [0..256) with merged equal-y segments.
    let sky = atlas.page_skyline(0).unwrap();
    let mut cursor_x = 0u16;
    for pair in sky.windows(2) {
        assert_ne!(
            pair[0].y, pair[1].y,
            "adjacent skyline segments with equal y must merge"
        );
    }
    for seg in sky {
        assert_eq!(seg.x, cursor_x);
        cursor_x += seg.width;
    }
    assert_eq!(cursor_x, 256);

    // O(1) cache-hit query & hit-rate telemetry.
    let first_key = placed[0].0;
    let hit = atlas.get(first_key).expect("cached glyph must hit");
    assert_eq!(hit.x, placed[0].1.x);
    assert!(atlas.get(GlyphAtlasKey::new(99, 99, 64, 0, 0, 0)).is_none());
    assert_eq!(atlas.stats().hits, 1);
    assert_eq!(atlas.stats().misses, 1);

    // Oversized glyph returns None cleanly; 0x0 space glyph caches cleanly.
    assert!(
        atlas
            .insert(GlyphAtlasKey::new(2, 1, 999, 0, 0, 0), 300, 300, 0, 0, &[])
            .is_none()
    );
    let space = atlas
        .insert(GlyphAtlasKey::new(2, 0, 64, 0, 0, 0), 0, 0, 0, 0, &[])
        .expect("0x0 space glyph caches cleanly");
    assert_eq!((space.w, space.h), (0, 0));

    // Single-page generation-stamped LRU eviction + compaction test on a tight 48x48 atlas.
    let mut tiny = GlyphAtlas::new(48, 48);
    let mut gen1_keys = Vec::new();
    for gid in 0..9u16 {
        let k = GlyphAtlasKey::new(1, gid, 48, 0, 0, 0);
        let bmp = vec![(gid as u8 + 1) * 20; 12 * 12];
        tiny.insert(k, 12, 12, 0, 0, &bmp).expect("fits in 48x48");
        gen1_keys.push(k);
    }
    // Advance generation and touch glyphs 0 and 1 so they become hot.
    tiny.next_generation();
    assert!(tiny.get(gen1_keys[0]).is_some());
    assert!(tiny.get(gen1_keys[1]).is_some());

    // Inserting a 10th 12x12 glyph overflows 48x48 (9 slots of 14x14 fit in 48x48), triggering
    // LRU eviction of gen-1 stale glyphs and compaction preserving hot glyphs 0 & 1!
    let k_new = GlyphAtlasKey::new(1, 99, 48, 0, 0, 0);
    let entry_new = tiny
        .insert(k_new, 12, 12, 0, 0, &[255u8; 12 * 12])
        .expect("compaction must make room for new glyph");
    assert_eq!(tiny.glyph_alpha(&entry_new, 5, 5), 255);
    assert!(tiny.stats().evictions >= 7);
    assert!(tiny.stats().compactions >= 1);
    let hot0 = tiny
        .peek(gen1_keys[0])
        .expect("hot glyph 0 must survive LRU compaction");
    let hot1 = tiny
        .peek(gen1_keys[1])
        .expect("hot glyph 1 must survive LRU compaction");
    assert_eq!(tiny.glyph_alpha(&hot0, 3, 3), 20);
    assert_eq!(tiny.glyph_alpha(&hot1, 3, 3), 40);
    assert!(
        !tiny.contains(gen1_keys[8]),
        "stale gen-1 glyph must be evicted"
    );

    // Multi-page LRU page eviction test: 2 pages of 32x32, 4 glyphs of 12x12 per page.
    let mut multi = GlyphAtlas::with_max_pages(32, 32, 2);
    for gid in 0..8u16 {
        let k = GlyphAtlasKey::new(3, gid, 32, 0, 0, 0);
        assert!(multi.insert(k, 12, 12, 0, 0, &[200u8; 144]).is_some());
    }
    assert_eq!(multi.page_count(), 2);
    multi.next_generation();
    // Touch a glyph on page 1 so page 0 becomes the LRU victim.
    let _ = multi.get(GlyphAtlasKey::new(3, 4, 32, 0, 0, 0));
    let evicted_slot = multi
        .insert(
            GlyphAtlasKey::new(3, 100, 32, 0, 0, 0),
            12,
            12,
            0,
            0,
            &[180u8; 144],
        )
        .expect("LRU page 0 must be reclaimed");
    assert_eq!(evicted_slot.page_index, 0);
    assert!(multi.contains(GlyphAtlasKey::new(3, 4, 32, 0, 0, 0)));
    assert!(!multi.contains(GlyphAtlasKey::new(3, 0, 32, 0, 0, 0)));

    // RGBA premultiplied & straight-alpha blitting with bearing & clip bounds.
    let mut dst_premul = vec![0u8; 16 * 16 * 4];
    let mut blit_atlas = GlyphAtlas::new(32, 32);
    let g_entry = blit_atlas
        .insert(
            GlyphAtlasKey::new(1, 1, 32, 0, 0, 0),
            4,
            4,
            2,
            3,
            &[255u8; 16],
        )
        .unwrap();
    blit_atlas.blit_rgba_premul(
        &g_entry,
        PaintColor::rgba(200, 100, 50, 255),
        4,
        4,
        &mut dst_premul,
        16,
        16,
        Some((6, 7, 8, 9)), // clip to top-left 2x2 corner of glyph placed at (6, 7)
    );
    // Inside clip (6, 7): tinted pixel.
    let inside = (7 * 16 + 6) * 4;
    assert_eq!(&dst_premul[inside..inside + 4], &[200, 100, 50, 255]);
    // Outside clip (8, 7): untouched transparent pixel.
    let outside = (7 * 16 + 8) * 4;
    assert_eq!(&dst_premul[outside..outside + 4], &[0, 0, 0, 0]);
}

// ============================================================================
// 9. Deterministic 4-Plane Z-Order Compiler (src/paint/z_order.rs)
// ============================================================================

#[test]
fn z_order_compiler_sorts_4_planes_topologically_and_wraps_isolation_groups() {
    let mut compiler = ZOrderCompiler::new();

    // Insert entries deliberately out of plane order and z_order.
    compiler.push_command(
        PaintPlane::PageForeground,
        0,
        PaintCommand::DebugBox {
            rect: rect_px(0.0, 0.0, 10.0, 10.0),
            label: "fg".into(),
            is_table: false,
        },
    );
    let flow_z10 = compiler.push_command(
        PaintPlane::FlowContent,
        10,
        make_text_cmd(10.0, 10.0, "flow-z10", 12.0, 50.0),
    );
    let flow_z0_first = compiler.push_command(
        PaintPlane::FlowContent,
        0,
        make_text_cmd(10.0, 20.0, "flow-z0-a", 12.0, 50.0),
    );
    let flow_z0_second = compiler.push_command(
        PaintPlane::FlowContent,
        0,
        make_text_cmd(10.0, 30.0, "flow-z0-b", 12.0, 50.0),
    );
    compiler.push_command(
        PaintPlane::MasterBackground,
        5,
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 794.0, 1123.0),
            brush: PaintBrush::Solid(PaintColor::WHITE),
        },
    );
    // Multi-child translucent group on FloatOverlay -> MUST auto-wrap in IsolationGroup!
    compiler.push(
        PaintPlane::FloatOverlay,
        0,
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 0.5,
            blend_mode: BlendMode::Multiply,
            isolation: false,
            metadata: None,
            children: vec![
                LayerNode::leaf(vec![PaintCommand::FillRect {
                    rect: rect_px(10.0, 10.0, 50.0, 50.0),
                    brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
                }]),
                LayerNode::leaf(vec![PaintCommand::FillRect {
                    rect: rect_px(30.0, 30.0, 50.0, 50.0),
                    brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
                }]),
            ],
        },
    );

    // Explicit intra-plane dependency: require flow_z10 BEFORE flow_z0_second!
    assert!(compiler.add_dependency(flow_z10, flow_z0_second));
    // Cross-plane dependency must be rejected.
    assert!(!compiler.add_dependency(flow_z0_first, ZOrderNodeId(0)));

    let (tree, stats) = compiler.compile_into_tree(0, 794.0, 1123.0);
    assert_eq!(stats.dependency_edges_resolved, 1);
    assert_eq!(stats.cycles_broken, 0);
    assert_eq!(stats.isolation_groups_wrapped, 1);

    // Verify FloatOverlay node was upgraded to IsolationGroup!
    let float_nodes = &tree.plane(PaintPlane::FloatOverlay).unwrap().nodes;
    assert!(matches!(
        float_nodes[0],
        LayerNode::IsolationGroup {
            blend_mode: BlendMode::Multiply,
            ..
        }
    ));

    // Flatten and verify strict plane ordering + topological FlowContent order:
    // MasterBackground FillRect -> FlowContent ("flow-z0-a", "flow-z10", "flow-z0-b")
    // -> FloatOverlay PushOpacity(isolated: true) -> PageForeground DebugBox!
    let flat = tree.flatten_to_commands();
    let flow_texts: Vec<&str> = flat
        .iter()
        .filter_map(|c| match c {
            PaintCommand::DrawText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(flow_texts, vec!["flow-z0-a", "flow-z10", "flow-z0-b"]);
    assert!(matches!(flat[0], PaintCommand::FillRect { .. }));
    assert!(flat.iter().any(|c| matches!(
        c,
        PaintCommand::PushOpacity {
            blend_mode: BlendMode::Multiply,
            isolated: true,
            ..
        }
    )));
    assert!(matches!(flat.last(), Some(PaintCommand::DebugBox { .. })));
    assert!(validate_scene_tree(&tree, None).is_valid());
}

#[test]
fn compile_scene_z_order_canonicalizes_planes_and_enforces_isolation_rules() {
    let mut tree = SceneLayerTree::new(0, 500.0, 500.0);
    // Corrupt plane ordering with duplicate FlowContent planes.
    tree.planes = vec![
        PlaneLayer {
            plane: PaintPlane::FlowContent,
            nodes: vec![
                // Single-child opacity group -> should NOT wrap unnecessarily.
                LayerNode::Opacity {
                    opacity: 0.6,
                    blend_mode: BlendMode::Normal,
                    child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                        rect: rect_px(0.0, 0.0, 10.0, 10.0),
                        brush: PaintBrush::Solid(PaintColor::BLACK),
                    }])),
                },
                // Multi-command leaf under BlendMode::Screen -> MUST wrap in IsolationGroup!
                LayerNode::Opacity {
                    opacity: 1.0,
                    blend_mode: BlendMode::Screen,
                    child: Box::new(LayerNode::leaf(vec![
                        PaintCommand::FillRect {
                            rect: rect_px(10.0, 10.0, 20.0, 20.0),
                            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
                        },
                        PaintCommand::FillRect {
                            rect: rect_px(20.0, 20.0, 20.0, 20.0),
                            brush: PaintBrush::Solid(PaintColor::rgb(0, 255, 0)),
                        },
                    ])),
                },
            ],
        },
        PlaneLayer::new(PaintPlane::MasterBackground),
        PlaneLayer {
            plane: PaintPlane::FlowContent,
            nodes: vec![LayerNode::Group {
                transform: Some(Transform2D::translate(5.0, 5.0)),
                clip: None,
                opacity: 0.8,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata::default().with_z_order(-10)),
                children: vec![
                    LayerNode::leaf(vec![PaintCommand::FillRect {
                        rect: rect_px(0.0, 0.0, 5.0, 5.0),
                        brush: PaintBrush::Solid(PaintColor::BLACK),
                    }]),
                    LayerNode::leaf(vec![PaintCommand::FillRect {
                        rect: rect_px(5.0, 5.0, 5.0, 5.0),
                        brush: PaintBrush::Solid(PaintColor::WHITE),
                    }]),
                ],
            }],
        },
    ];

    let stats = compile_scene_z_order(&mut tree);
    assert_eq!(stats.planes_canonicalized, 1);
    assert_eq!(stats.isolation_groups_wrapped, 2);
    assert!(stats.nodes_reordered >= 1);
    assert!(validate_scene_tree(&tree, None).is_valid());

    // Canonical plane order restored.
    let plane_ids: Vec<PaintPlane> = tree.planes.iter().map(|p| p.plane).collect();
    assert_eq!(plane_ids, PaintPlane::ALL.to_vec());

    let flow = &tree.plane(PaintPlane::FlowContent).unwrap().nodes;
    // z_order = -10 group must now be first AND have isolation = true!
    assert!(matches!(
        flow[0],
        LayerNode::Group {
            isolation: true,
            ..
        }
    ));
    // Single-child Opacity stays non-isolated Opacity.
    assert!(matches!(flow[1], LayerNode::Opacity { .. }));
    // Multi-command Screen Opacity upgraded to IsolationGroup.
    assert!(matches!(
        flow[2],
        LayerNode::IsolationGroup {
            blend_mode: BlendMode::Screen,
            ..
        }
    ));

    // Cycle-breaking determinism in ZOrderCompiler.
    let mut cyclic = ZOrderCompiler::new();
    let a = cyclic.push_command(
        PaintPlane::FlowContent,
        0,
        make_text_cmd(0.0, 0.0, "A", 10.0, 10.0),
    );
    let b = cyclic.push_command(
        PaintPlane::FlowContent,
        0,
        make_text_cmd(0.0, 0.0, "B", 10.0, 10.0),
    );
    assert!(cyclic.add_dependency(a, b));
    assert!(cyclic.add_dependency(b, a));
    let (entries, cyc_stats) = cyclic.compile_entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(cyc_stats.cycles_broken, 1);
}

//! Comprehensive unit tests for `emf::codecs` (DXF importer, PDF vector bridge,
//! metafile/scene optimizer, and bit-packed shared outline cache).

use super::*;
use crate::emf::gdi::PolyFillMode;
use crate::emf::render::{MetafileElement, MetafileScene, SceneFill};
use crate::error::Hwp2xError;
use crate::paint::{
    ClipShape, FillRule, LayerNode, LineCap, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    PathCmd, PathVerb, SceneLayerTree, StrokeStyle, VectorPath, validate_scene_tree,
};
use crate::units::{ColorRef, RectPx};
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn point_to_polyline_dist(p: (f64, f64), poly: &[(f64, f64)]) -> f64 {
    let mut best = f64::INFINITY;
    for seg in poly.windows(2) {
        let a = seg[0];
        let b = seg[1];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len_sq = dx * dx + dy * dy;
        let d = if len_sq <= 1e-18 {
            (p.0 - a.0).hypot(p.1 - a.1)
        } else {
            let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
            let px = a.0 + t * dx;
            let py = a.1 + t * dy;
            (p.0 - px).hypot(p.1 - py)
        };
        best = best.min(d);
    }
    best
}

#[test]
fn dxf_aci_256_color_table_and_layer_visibility() {
    assert_eq!(aci_to_color(1), PaintColor::rgb(255, 0, 0));
    assert_eq!(aci_to_color(2), PaintColor::rgb(255, 255, 0));
    assert_eq!(aci_to_color(3), PaintColor::rgb(0, 255, 0));
    assert_eq!(aci_to_color(4), PaintColor::rgb(0, 255, 255));
    assert_eq!(aci_to_color(5), PaintColor::rgb(0, 0, 255));
    assert_eq!(aci_to_color(6), PaintColor::rgb(255, 0, 255));
    assert_eq!(aci_to_color(7), PaintColor::WHITE);
    assert_eq!(aci_to_color(8), PaintColor::rgb(128, 128, 128));
    assert_eq!(aci_to_color(9), PaintColor::rgb(192, 192, 192));
    assert_eq!(aci_to_color(10), PaintColor::rgb(255, 0, 0));
    assert_eq!(aci_to_color(90), PaintColor::rgb(0, 255, 0));
    assert_eq!(aci_to_color(170), PaintColor::rgb(0, 0, 255));

    // Grayscale ramp 250..=255 is strictly monotonic.
    for idx in 250..255 {
        assert!(aci_to_color(idx).r < aci_to_color(idx + 1).r);
    }

    let dxf = "\
0
SECTION
2
HEADER
9
$EXTMIN
10
0.0
20
0.0
9
$EXTMAX
10
200.0
20
100.0
0
ENDSEC
0
SECTION
2
TABLES
0
TABLE
2
LAYER
0
LAYER
2
WALLS
62
1
6
DASHED
0
LAYER
2
HIDDEN_LAYER
62
-5
6
CONTINUOUS
0
ENDTAB
0
ENDSEC
0
SECTION
2
ENTITIES
0
LINE
8
WALLS
10
10.0
20
20.0
11
190.0
21
80.0
0
LINE
8
HIDDEN_LAYER
10
0.0
20
0.0
11
50.0
21
50.0
0
ENDSEC
0
EOF
";

    let res = parse_dxf_with_options(dxf, &DxfImportOptions::default()).expect("parse dxf");
    assert!(validate_scene_tree(&res.tree, None).is_valid());
    assert!(approx_eq(res.tree.width_px, 200.0, 1e-6));
    assert!(approx_eq(res.tree.height_px, 100.0, 1e-6));
    assert_eq!(res.entity_count, 1);

    let cmds = res.tree.flatten_to_commands();
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            assert_eq!(*color, PaintColor::rgb(255, 0, 0));
            assert!(
                !stroke.dash_array.is_empty(),
                "DASHED layer linetype should populate dashes"
            );
            assert_eq!(path.verbs.len(), 2);
            // Y-flip on height 100: (10, 20) -> (10, 80), (190, 80) -> (190, 20).
            assert_eq!(path.verbs[0], PathVerb::MoveTo { x: 10.0, y: 80.0 });
            assert_eq!(path.verbs[1], PathVerb::LineTo { x: 190.0, y: 20.0 });
        }
        other => panic!("expected StrokePath, got {other:?}"),
    }
}

#[test]
fn dxf_lwpolyline_bulge_arc_conversion() {
    // Direct check: CCW semicircle from (0, 0) to (100, 0) with bulge = 1.0 dips to y = -50.
    let mut arc_path = VectorPath::new();
    arc_path.move_to(0.0, 0.0);
    append_dxf_bulge_segment(&mut arc_path, (0.0, 0.0), (100.0, 0.0), 1.0);
    assert!(
        arc_path
            .verbs
            .iter()
            .any(|v| matches!(v, PathVerb::CubicTo { .. }))
    );
    let bb = arc_path.bounding_box().expect("arc bbox");
    assert!(approx_eq(bb.x, 0.0, 1e-3));
    assert!(approx_eq(bb.width, 100.0, 1e-3));
    assert!(approx_eq(bb.y, -50.0, 0.25));
    assert!(approx_eq(bb.height, 50.0, 0.25));

    // Full closed stadium LWPOLYLINE in DXF with two semicircular bulges.
    let dxf = "\
0
SECTION
2
ENTITIES
0
LWPOLYLINE
8
0
70
1
10
0.0
20
0.0
42
0.0
10
100.0
20
0.0
42
1.0
10
100.0
20
40.0
42
0.0
10
0.0
20
40.0
42
1.0
0
ENDSEC
0
EOF
";
    let tree = parse_dxf_to_scene(dxf).expect("parse lwpolyline");
    assert!(validate_scene_tree(&tree, None).is_valid());
    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        PaintCommand::StrokePath { path, .. } => {
            let cubic_count = path
                .verbs
                .iter()
                .filter(|v| matches!(v, PathVerb::CubicTo { .. }))
                .count();
            assert!(
                cubic_count >= 4,
                "two 180-deg bulges should emit >= 4 cubic segments"
            );
            assert!(matches!(path.verbs.last(), Some(PathVerb::Close)));
        }
        other => panic!("expected StrokePath, got {other:?}"),
    }
}

#[test]
fn dxf_legacy_polyline_vertex_seqend() {
    let dxf = "\
0
SECTION
2
ENTITIES
0
POLYLINE
8
0
70
1
0
VERTEX
10
0.0
20
0.0
0
VERTEX
10
60.0
20
0.0
0
VERTEX
10
30.0
20
50.0
0
SEQEND
0
ENDSEC
0
EOF
";
    let tree = parse_dxf_to_scene(dxf).expect("parse legacy polyline");
    assert!(validate_scene_tree(&tree, None).is_valid());
    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 1);
    if let PaintCommand::StrokePath { path, .. } = &cmds[0] {
        assert!(matches!(path.verbs.last(), Some(PathVerb::Close)));
        assert_eq!(path.verbs.len(), 5);
    } else {
        panic!("expected StrokePath");
    }
}

#[test]
fn dxf_circle_arc_and_rotated_ellipse() {
    let dxf = "\
0
SECTION
2
ENTITIES
0
CIRCLE
8
0
62
5
10
50.0
20
50.0
40
20.0
0
ARC
8
0
62
3
10
120.0
20
50.0
40
15.0
50
300.0
51
60.0
0
ELLIPSE
8
0
420
16744448
10
200.0
20
50.0
11
20.0
21
10.0
40
0.5
41
0.0
42
6.283185307179586
0
ENDSEC
0
EOF
";
    let tree = parse_dxf_to_scene(dxf).expect("parse curves");
    assert!(validate_scene_tree(&tree, None).is_valid());
    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 3);
    for cmd in &cmds {
        match cmd {
            PaintCommand::StrokePath { path, .. } => {
                assert!(
                    path.verbs
                        .iter()
                        .any(|v| matches!(v, PathVerb::CubicTo { .. })),
                    "circle/arc/ellipse must emit analytical cubic Bezier segments"
                );
            }
            other => panic!("expected StrokePath, got {other:?}"),
        }
    }
    // Check truecolor 420 = 16744448 = 0xFF8000 (orange) on the ellipse.
    if let PaintCommand::StrokePath { color, .. } = &cmds[2] {
        assert_eq!(*color, PaintColor::rgb(255, 128, 0));
    }
}

#[test]
fn dxf_spline_de_boor_exact_and_nurbs() {
    // 1. Quadratic clamped B-spline exact analytical check.
    let knots = [0.0, 0.0, 0.0, 1.0, 1.0, 1.0];
    let ctrl = [(0.0, 0.0), (1.0, 2.0), (2.0, 0.0)];
    let p0 = evaluate_bspline_de_boor(2, &knots, &ctrl, None, 0.0).expect("u=0");
    let pm = evaluate_bspline_de_boor(2, &knots, &ctrl, None, 0.5).expect("u=0.5");
    let p1 = evaluate_bspline_de_boor(2, &knots, &ctrl, None, 1.0).expect("u=1");
    assert!(approx_eq(p0.0, 0.0, 1e-9) && approx_eq(p0.1, 0.0, 1e-9));
    assert!(approx_eq(pm.0, 1.0, 1e-9) && approx_eq(pm.1, 1.0, 1e-9));
    assert!(approx_eq(p1.0, 2.0, 1e-9) && approx_eq(p1.1, 0.0, 1e-9));

    // 2. Rational NURBS exact unit quarter circle.
    let nurbs_ctrl = [(1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
    let nurbs_w = [1.0, FRAC_1_SQRT_2, 1.0];
    let qm = evaluate_bspline_de_boor(2, &knots, &nurbs_ctrl, Some(&nurbs_w), 0.5).expect("nurbs");
    assert!(approx_eq(qm.0.hypot(qm.1), 1.0, 1e-9));

    // 3. DXF SPLINE entity parsing & evaluation.
    let dxf = "\
0
SECTION
2
ENTITIES
0
SPLINE
8
0
70
8
71
3
40
0.0
40
0.0
40
0.0
40
0.0
40
1.0
40
1.0
40
1.0
40
1.0
10
0.0
20
0.0
10
30.0
20
80.0
10
70.0
20
80.0
10
100.0
20
0.0
0
ENDSEC
0
EOF
";
    let tree = parse_dxf_to_scene(dxf).expect("parse spline");
    assert!(validate_scene_tree(&tree, None).is_valid());
    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 1);
    if let PaintCommand::StrokePath { path, .. } = &cmds[0] {
        assert!(
            path.verbs.len() >= 8,
            "spline should sample smooth vertices"
        );
    } else {
        panic!("expected StrokePath");
    }
}

#[test]
fn dxf_blocks_insert_affine_and_cycle_guard() {
    let dxf = "\
0
SECTION
2
HEADER
9
$EXTMIN
10
0.0
20
0.0
9
$EXTMAX
10
100.0
20
100.0
0
ENDSEC
0
SECTION
2
BLOCKS
0
BLOCK
2
BOLT
10
0.0
20
0.0
0
LINE
8
0
62
0
10
0.0
20
0.0
11
10.0
21
0.0
0
ENDBLK
0
BLOCK
2
CYCLE
10
0.0
20
0.0
0
INSERT
2
CYCLE
10
5.0
20
5.0
0
ENDBLK
0
ENDSEC
0
SECTION
2
ENTITIES
0
INSERT
8
0
62
3
2
BOLT
10
50.0
20
20.0
41
2.0
42
2.0
50
90.0
0
INSERT
8
0
2
CYCLE
10
0.0
20
0.0
0
ENDSEC
0
EOF
";

    let res = parse_dxf_with_options(dxf, &DxfImportOptions::default()).expect("parse blocks");
    assert!(validate_scene_tree(&res.tree, None).is_valid());
    assert_eq!(res.block_count, 2);

    let cmds = res.tree.flatten_to_commands();
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        PaintCommand::StrokePath { path, color, .. } => {
            // ByBlock color inherits Green (ACI 3) from INSERT.
            assert_eq!(*color, PaintColor::rgb(0, 255, 0));
            // (0,0)->(10,0) scaled x2 -> (20,0), rotated +90 deg -> (0,20), translated +(50,20)
            // => CAD (50,20)->(50,40) => Y-flip (100 - y): (50,80)->(50,60).
            match (path.verbs[0], path.verbs[1]) {
                (PathVerb::MoveTo { x: x0, y: y0 }, PathVerb::LineTo { x: x1, y: y1 }) => {
                    assert!(approx_eq(x0, 50.0, 1e-6) && approx_eq(y0, 80.0, 1e-6));
                    assert!(approx_eq(x1, 50.0, 1e-6) && approx_eq(y1, 60.0, 1e-6));
                }
                other => panic!("unexpected verbs {other:?}"),
            }
        }
        other => panic!("expected StrokePath, got {other:?}"),
    }
}

#[test]
fn dxf_solid_hatch_text_and_mtext() {
    let dxf = "\
0
SECTION
2
ENTITIES
0
SOLID
8
0
62
2
10
0.0
20
0.0
11
20.0
21
0.0
12
0.0
22
10.0
13
20.0
23
10.0
0
HATCH
8
0
62
1
2
ANSI31
70
0
91
1
92
2
72
0
73
1
93
4
10
30.0
20
0.0
10
60.0
20
0.0
10
60.0
20
30.0
10
30.0
20
30.0
0
TEXT
8
0
10
10.0
20
40.0
40
12.0
1
100%%d
0
MTEXT
8
0
10
10.0
20
70.0
40
14.0
1
{\\fArial|b0;Top\\PBottom}
0
ENDSEC
0
EOF
";
    let tree = parse_dxf_to_scene(dxf).expect("parse solid/hatch/text");
    assert!(validate_scene_tree(&tree, None).is_valid());
    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 4);

    assert!(matches!(
        &cmds[0],
        PaintCommand::FillPath {
            brush: PaintBrush::Solid(c),
            ..
        } if *c == PaintColor::rgb(255, 255, 0)
    ));
    assert!(matches!(
        &cmds[1],
        PaintCommand::FillPath {
            brush: PaintBrush::HatchPattern { .. },
            ..
        }
    ));
    assert!(matches!(
        &cmds[2],
        PaintCommand::DrawText { text, .. } if text == "100°"
    ));
    assert!(matches!(
        &cmds[3],
        PaintCommand::DrawText { text, .. } if text == "Top Bottom"
    ));
}

#[test]
fn dxf_rejects_binary_dxf_and_empty_input() {
    let bin_err = parse_dxf_bytes_to_scene(b"AutoCAD Binary DXF\r\n\x1a\0payload").unwrap_err();
    assert!(matches!(bin_err, Hwp2xError::Unsupported(_)));

    let empty_err = parse_dxf_to_scene("   \n\n").unwrap_err();
    assert!(matches!(empty_err, Hwp2xError::InvalidFormat(_)));
}

#[test]
fn pdf_vector_ops_to_scene_y_flip_and_shapes() {
    let ops = vec![
        PdfVectorOp::SetFillRgb(1.0, 0.0, 0.0),
        PdfVectorOp::Rect {
            x: 10.0,
            y: 20.0,
            width: 40.0,
            height: 50.0,
        },
        PdfVectorOp::FillNonZero,
        PdfVectorOp::SetStrokeCmyk(1.0, 0.0, 0.0, 0.0),
        PdfVectorOp::SetLineWidth(2.0),
        PdfVectorOp::MoveTo(10.0, 100.0),
        PdfVectorOp::CurveToV(50.0, 160.0, 90.0, 100.0),
        PdfVectorOp::CurveToY(120.0, 140.0, 150.0, 100.0),
        PdfVectorOp::Stroke,
    ];

    let tree = pdf_ops_to_scene(&ops, 200.0, 300.0).expect("bridge pdf ops");
    assert!(validate_scene_tree(&tree, None).is_valid());
    assert!(approx_eq(tree.width_px, 200.0, 1e-6));
    assert!(approx_eq(tree.height_px, 300.0, 1e-6));

    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 2);

    // Rect at PDF y in [20, 70] flips on height 300 to screen y in [230, 280].
    match &cmds[0] {
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            assert_eq!(*fill_rule, FillRule::NonZero);
            assert_eq!(*brush, PaintBrush::Solid(PaintColor::rgb(255, 0, 0)));
            let bb = path.bounding_box().expect("rect bbox");
            assert!(approx_eq(bb.x, 10.0, 1e-6));
            assert!(approx_eq(bb.y, 230.0, 1e-6));
            assert!(approx_eq(bb.width, 40.0, 1e-6));
            assert!(approx_eq(bb.height, 50.0, 1e-6));
        }
        other => panic!("expected FillPath, got {other:?}"),
    }

    // CMYK (1,0,0,0) = Cyan (0, 255, 255) with 2 cubic curves.
    match &cmds[1] {
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            assert_eq!(*color, PaintColor::rgb(0, 255, 255));
            assert!(approx_eq(stroke.width, 2.0, 1e-6));
            let cubics = path
                .verbs
                .iter()
                .filter(|v| matches!(v, PathVerb::CubicTo { .. }))
                .count();
            assert_eq!(cubics, 2);
        }
        other => panic!("expected StrokePath, got {other:?}"),
    }
}

#[test]
fn pdf_vector_ctm_clip_stack_and_text_bridge() {
    let ops = vec![
        PdfVectorOp::Save,
        PdfVectorOp::ConcatMatrix([2.0, 0.0, 0.0, 2.0, 10.0, 20.0]),
        PdfVectorOp::Rect {
            x: 0.0,
            y: 0.0,
            width: 80.0,
            height: 60.0,
        },
        PdfVectorOp::ClipEvenOdd,
        PdfVectorOp::EndPath,
        PdfVectorOp::BeginText,
        PdfVectorOp::SetFont {
            name: "ABCDEF+Helvetica-Bold".to_string(),
            size: 12.0,
        },
        PdfVectorOp::MoveText(5.0, 10.0),
        PdfVectorOp::ShowText("Hello PDF".to_string()),
        PdfVectorOp::EndText,
        PdfVectorOp::Restore,
        // Intentionally leave an unclosed Save + Clip at EOF to verify auto-balancing!
        PdfVectorOp::Save,
        PdfVectorOp::Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        },
        PdfVectorOp::ClipNonZero,
        PdfVectorOp::EndPath,
    ];

    let tree = pdf_ops_to_scene(&ops, 300.0, 200.0).expect("bridge ctm/clip/text");
    assert!(validate_scene_tree(&tree, None).is_valid());

    let cmds = tree.flatten_to_commands();
    let pushes = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::PushClip { .. }))
        .count();
    let pops = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::PopClip))
        .count();
    assert_eq!(pushes, 2);
    assert_eq!(pops, 2);

    let text_cmd = cmds
        .iter()
        .find(|c| matches!(c, PaintCommand::DrawText { .. }))
        .expect("DrawText command");
    match text_cmd {
        PaintCommand::DrawText {
            x,
            y,
            text,
            font_family,
            font_size_px,
            bold,
            ..
        } => {
            assert_eq!(text, "Hello PDF");
            assert_eq!(font_family, "Helvetica-Bold");
            assert!(*bold);
            assert!(approx_eq(*font_size_px, 24.0, 1e-6));
            // (5, 10) -> CTM (2*5+10, 2*10+20) = (20, 40) -> Y-flip on height 200: (20, 160).
            assert!(approx_eq(*x, 20.0, 1e-6));
            assert!(approx_eq(*y, 160.0, 1e-6));
        }
        _ => unreachable!(),
    }
}

#[test]
fn pdf_raw_content_stream_lex_and_bridge() {
    let stream =
        b"q 0.2 0.4 0.8 rg 10 20 80 40 re f Q BT /F1 14 Tf 1 0 0 1 30 150 Tm (Vector Bridge) Tj ET";
    let tree = pdf_stream_to_scene(stream, 400.0, 200.0).expect("pdf stream bridge");
    assert!(validate_scene_tree(&tree, None).is_valid());

    let cmds = tree.flatten_to_commands();
    assert_eq!(cmds.len(), 2);
    assert!(matches!(&cmds[0], PaintCommand::FillPath { .. }));
    match &cmds[1] {
        PaintCommand::DrawText { x, y, text, .. } => {
            assert_eq!(text, "Vector Bridge");
            assert!(approx_eq(*x, 30.0, 1e-6));
            assert!(approx_eq(*y, 50.0, 1e-6));
        }
        other => panic!("expected DrawText, got {other:?}"),
    }
}

#[test]
fn meta_opt_douglas_peucker_collinear_and_dedup_invariants() {
    // 1. Consecutive duplicate vertex removal.
    let dup = vec![
        (0.0, 0.0),
        (0.0, 0.00001),
        (10.0, 0.0),
        (10.0, 0.0),
        (10.0, 10.0),
    ];
    let deduped = dedup_consecutive_vertices(&dup, 1e-3);
    assert_eq!(deduped.len(), 3);

    // 2. Collinear merging collapses straight intermediate points but preserves 180-deg foldbacks.
    let straight: Vec<(f64, f64)> = (0..=10).map(|i| (i as f64 * 10.0, 0.0)).collect();
    let merged = merge_collinear_segments(&straight, 1e-3, false);
    assert_eq!(merged, vec![(0.0, 0.0), (100.0, 0.0)]);

    let foldback = vec![(0.0, 0.0), (50.0, 0.0), (10.0, 0.0)];
    let kept_fold = merge_collinear_segments(&foldback, 1e-3, false);
    assert_eq!(
        kept_fold.len(),
        3,
        "180-deg foldback spike must not collapse"
    );

    // 3. Douglas-Peucker error bound invariant on dense sine wave.
    let wave: Vec<(f64, f64)> = (0..=120)
        .map(|i| {
            let x = i as f64;
            let y = 5.0 * (x / 120.0 * TAU).sin();
            (x, y)
        })
        .collect();
    let eps = 0.25;
    let simplified = douglas_peucker(&wave, eps);
    assert!(simplified.len() < wave.len() / 2);
    assert_eq!(simplified.first(), wave.first());
    assert_eq!(simplified.last(), wave.last());
    for &orig_pt in &wave {
        let err = point_to_polyline_dist(orig_pt, &simplified);
        assert!(
            err <= eps + 1e-9,
            "DP error {err} exceeded epsilon {eps} at {orig_pt:?}"
        );
    }

    // 4. Closed polygon DP keeps exact 4 corners of a subdivided square.
    let mut sq = Vec::new();
    for i in 0..10 {
        sq.push((i as f64 * 10.0, 0.0));
    }
    for i in 0..10 {
        sq.push((100.0, i as f64 * 10.0));
    }
    for i in 0..10 {
        sq.push((100.0 - i as f64 * 10.0, 100.0));
    }
    for i in 0..10 {
        sq.push((0.0, 100.0 - i as f64 * 10.0));
    }
    let simp_sq = douglas_peucker_closed(&sq, 0.1);
    assert_eq!(simp_sq.len(), 4);
}

#[test]
fn meta_opt_subpixel_culling_and_shared_path_dedup() {
    let mut tree = SceneLayerTree::new(0, 400.0, 400.0);
    let mut cmds = Vec::new();

    // 5 translated copies of an identical bloated CAD bolt path (with collinear vertices).
    for i in 0..5 {
        let ox = i as f64 * 50.0 + 10.0;
        let mut p = VectorPath::new();
        p.move_to(ox, 10.0)
            .line_to(ox + 5.0, 10.0)
            .line_to(ox + 10.0, 10.0)
            .line_to(ox + 10.0, 20.0)
            .line_to(ox, 20.0)
            .close();
        cmds.push(PaintCommand::StrokePath {
            path: p,
            stroke: StrokeStyle::solid(1.0),
            color: PaintColor::BLACK,
        });
    }

    // Add one exact consecutive duplicate of the last StrokePath.
    cmds.push(cmds.last().unwrap().clone());

    // Add 3 sub-pixel / invisible degenerate primitives.
    cmds.push(PaintCommand::FillRect {
        rect: RectPx {
            x: 5.0,
            y: 5.0,
            width: 0.02,
            height: 0.02,
        },
        brush: PaintBrush::Solid(PaintColor::BLACK),
    });
    cmds.push(PaintCommand::StrokeLine {
        x1: 10.0,
        y1: 10.0,
        x2: 10.01,
        y2: 10.01,
        stroke: StrokeStyle {
            width: 1.0,
            cap: LineCap::Butt,
            ..StrokeStyle::solid(1.0)
        },
        color: PaintColor::BLACK,
        border_style: crate::paint::BorderLineStyle::Solid,
    });
    cmds.push(PaintCommand::FillPath {
        path: VectorPath::from_rect(0.0, 0.0, 50.0, 50.0),
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::Solid(PaintColor::TRANSPARENT),
    });

    // Preserve a balanced clip wrapper to make sure clips are never culled erroneously.
    cmds.push(PaintCommand::PushClip {
        shape: ClipShape::Rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
        }),
    });
    cmds.push(PaintCommand::PopClip);

    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let mut cache = OutlineCache::new();
    let report = optimize_scene_vector_geometry(&mut tree, &MetaOptConfig::default(), &mut cache);
    assert!(validate_scene_tree(&tree, None).is_valid());
    assert_eq!(report.subpixel_primitives_culled, 3);
    assert_eq!(report.duplicate_commands_removed, 1);
    assert!(report.collinear_vertices_merged >= 5);
    assert_eq!(
        cache.len(),
        1,
        "all 5 translated bolts deduplicate to 1 canonical outline"
    );
    assert!(report.shared_paths_deduplicated >= 4);

    // Also verify MetafileScene optimization.
    let mut mf = MetafileScene {
        dest_x: 0.0,
        dest_y: 0.0,
        dest_w: 100.0,
        dest_h: 100.0,
        elements: vec![
            MetafileElement::Ellipse {
                cx: 1.0,
                cy: 1.0,
                rx: 0.01,
                ry: 0.01,
                fill: Some(SceneFill::Solid {
                    color: ColorRef::BLACK,
                    alpha: 1.0,
                }),
                stroke: None,
                clip: None,
            },
            MetafileElement::Path {
                cmds: vec![
                    PathCmd::MoveTo { x: 0.0, y: 0.0 },
                    PathCmd::LineTo { x: 25.0, y: 0.0 },
                    PathCmd::LineTo { x: 50.0, y: 0.0 },
                    PathCmd::LineTo { x: 50.0, y: 50.0 },
                    PathCmd::Close,
                ],
                fill: Some(SceneFill::Solid {
                    color: ColorRef::BLACK,
                    alpha: 1.0,
                }),
                fill_rule: PolyFillMode::Alternate,
                stroke: None,
                clip: None,
            },
        ],
        paint_ops: Vec::new(),
    };
    let mf_rep = optimize_metafile_scene(&mut mf, &MetaOptConfig::default(), &mut cache);
    assert_eq!(mf_rep.subpixel_primitives_culled, 1);
    assert_eq!(mf.elements.len(), 1);
    assert!(mf_rep.collinear_vertices_merged >= 1);
}

#[test]
fn outline_cache_bit_packed_handles_and_multipage_dedup() {
    // Verify bit-packed handle encoding/decoding.
    let flags = OutlineFlags::HAS_CURVES | OutlineFlags::IS_CLOSED | OutlineFlags::SYMBOL_OR_GLYPH;
    let packed = OutlineHandle::pack(42, 128, 0xDEAD_BEEF_CAFE_0ABC, flags);
    assert_eq!(packed.index(), 42);
    assert_eq!(packed.verb_count_hint(), 128);
    assert!(packed.has_curves());
    assert!(packed.is_closed());
    assert!(!packed.is_normalized());
    assert!(packed.is_symbol_or_glyph());

    // Simulate 50 identical diamond chart markers placed at different positions across pages.
    let mut cache = OutlineCache::new();
    let mut first_handle = None;
    let mut last_origin = (0.0, 0.0);

    for i in 0..50 {
        let cx = (i % 10) as f64 * 25.0 + 15.0;
        let cy = (i / 10) as f64 * 30.0 + 20.0;
        let mut marker = VectorPath::new();
        marker
            .move_to(cx, cy - 4.0)
            .line_to(cx + 4.0, cy)
            .line_to(cx, cy + 4.0)
            .line_to(cx - 4.0, cy)
            .close();
        let (handle, origin) = cache.intern_glyph_or_marker(&marker);
        assert!(handle.is_closed());
        assert!(handle.is_normalized());
        assert!(handle.is_symbol_or_glyph());
        assert!(!handle.has_curves());
        if let Some(prev) = first_handle {
            assert_eq!(
                handle, prev,
                "translated identical markers must share one handle"
            );
        } else {
            first_handle = Some(handle);
        }
        last_origin = origin;
    }

    let handle = first_handle.expect("handle");
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.ref_count(handle), 50);
    let stats = cache.stats();
    assert_eq!(stats.unique_outlines, 1);
    assert_eq!(stats.total_interns, 50);
    assert_eq!(stats.cache_hits, 49);
    assert_eq!(stats.cache_misses, 1);
    assert!(stats.hit_ratio() > 0.95);
    assert_eq!(stats.deduplicated_verbs_saved, 49 * 5);

    // Materialize back at last marker's origin and verify coordinates.
    let restored = cache
        .materialize_at(handle, last_origin.0, last_origin.1)
        .expect("materialize");
    let bb = restored.bounding_box().expect("restored bbox");
    assert!(approx_eq(bb.x, last_origin.0, 1e-6));
    assert!(approx_eq(bb.y, last_origin.1, 1e-6));
    assert!(approx_eq(bb.width, 8.0, 1e-6));
    assert!(approx_eq(bb.height, 8.0, 1e-6));

    // Freeze into lock-free immutable arena and validate lookup + tampered handle rejection.
    let frozen = cache.freeze();
    assert_eq!(frozen.len(), 1);
    assert_eq!(frozen.get(handle).map(<[PathVerb]>::len), Some(5));
    let tampered = OutlineHandle(handle.raw() ^ (1u64 << 50));
    assert!(frozen.get(tampered).is_none());
}

#[test]
fn outline_cache_quantization_and_hash_stability() {
    let mut p_pos = VectorPath::new();
    p_pos.move_to(0.0, 0.0).line_to(10.0, 20.0).close();

    let mut p_neg_zero = VectorPath::new();
    p_neg_zero.move_to(-0.0, -0.0).line_to(10.0, 20.0).close();

    let mut p_open = VectorPath::new();
    p_open.move_to(0.0, 0.0).line_to(10.0, 20.0);

    assert_eq!(
        hash_vector_path_fnv1a(&p_pos),
        hash_vector_path_fnv1a(&p_neg_zero),
        "-0.0 must canonicalize identically to +0.0"
    );
    assert_ne!(
        hash_vector_path_fnv1a(&p_pos),
        hash_vector_path_fnv1a(&p_open),
        "closed vs open path must hash distinctly"
    );

    let cmds = p_pos.to_path_cmds();
    let h1 = hash_path_cmds_fnv1a(&cmds);
    let h2 = hash_path_cmds_fnv1a(&cmds);
    assert_eq!(h1, h2);
}

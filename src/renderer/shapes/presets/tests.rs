//! Comprehensive tests for 115 preset shapes, avLst parametric adjustments,
//! 2D/3D visual effects & Phong lighting, and 2D computational geometry / boolean ops.

use crate::paint::{FillRule, LineCap, LineJoin, PaintBrush, PaintColor, StrokeStyle, VectorPath};
use crate::renderer::shapes::presets::*;
use crate::units::RectPx;
use std::f64::consts::FRAC_PI_2;

fn sample_bounds() -> RectPx {
    RectPx {
        x: 20.0,
        y: 30.0,
        width: 160.0,
        height: 100.0,
    }
}

fn net_signed_area(rings: &[Vec<(f64, f64)>]) -> f64 {
    rings.iter().map(|r| polygon_signed_area(r)).sum()
}

// ── 1. All 115 Preset Shape Geometries ───────────────────────────────────────

#[test]
fn all_115_preset_shapes_valid_finite_bounds_text_rect_and_sites() {
    let all = PresetShapeKind::all();
    assert!(
        all.len() >= 115,
        "expected at least 115 preset shapes, got {}",
        all.len()
    );

    let b = sample_bounds();
    let default_adj = AdjustmentValues::new();

    for &kind in all {
        let geom = build_preset_geometry(kind, b, &default_adj);

        assert!(
            !geom.path.is_empty(),
            "{kind:?} produced an empty primary VectorPath"
        );
        assert!(
            geom.path.is_finite(),
            "{kind:?} produced non-finite coordinates in primary path"
        );

        let bb = geom
            .path
            .bounding_box()
            .unwrap_or_else(|| panic!("{kind:?} has no bounding box"));
        assert!(
            bb.width > 0.0 && bb.height > 0.0 && bb.x.is_finite() && bb.y.is_finite(),
            "{kind:?} bounding box must be positive and finite, got {bb:?}"
        );

        assert!(
            geom.text_rect.width > 0.0
                && geom.text_rect.height > 0.0
                && geom.text_rect.x.is_finite()
                && geom.text_rect.y.is_finite(),
            "{kind:?} text_rect must be positive and finite, got {:?}",
            geom.text_rect
        );
        assert!(
            geom.text_rect.x >= b.x - 1e-6
                && geom.text_rect.y >= b.y - 1e-6
                && geom.text_rect.x + geom.text_rect.width <= b.x + b.width + 1e-6
                && geom.text_rect.y + geom.text_rect.height <= b.y + b.height + 1e-6,
            "{kind:?} text_rect {:?} must lie inside shape bounds {b:?}",
            geom.text_rect
        );

        assert!(
            !geom.connection_sites.is_empty(),
            "{kind:?} must expose connection sites"
        );
        for site in &geom.connection_sites {
            assert!(
                site.x.is_finite() && site.y.is_finite() && site.angle_deg.is_finite(),
                "{kind:?} has non-finite connection site {site:?}"
            );
        }

        for detail in &geom.detail_paths {
            assert!(detail.is_finite(), "{kind:?} has non-finite detail path");
        }

        // Verify OOXML name round-trip
        let name = kind.ooxml_name();
        assert_eq!(
            PresetShapeKind::from_ooxml_name(name),
            Some(kind),
            "OOXML name round-trip failed for {kind:?} ({name})"
        );

        // Verify Paint IR v2 rendering produces non-empty commands
        let (_, cmds) = render_preset_shape(
            kind,
            b,
            &default_adj,
            Some(PaintBrush::Solid(PaintColor::rgb(80, 140, 220))),
            Some((StrokeStyle::solid(1.5), PaintColor::BLACK)),
        );
        assert!(
            !cmds.is_empty(),
            "{kind:?} render_preset_shape emitted no commands"
        );
    }
}

// ── 2. Custom avLst Parametric Adjustments ───────────────────────────────────

#[test]
fn custom_avlst_adjustments_modify_geometry_deterministically() {
    let b = RectPx {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };

    // RoundRect: sharp vs fully pill-rounded
    let rr_small = build_preset_geometry(
        PresetShapeKind::RoundRect,
        b,
        &AdjustmentValues::new().with_ooxml_ratio("adj", 5_000),
    );
    let rr_large = build_preset_geometry(
        PresetShapeKind::RoundRect,
        b,
        &AdjustmentValues::new().with_ooxml_ratio("adj", 45_000),
    );
    assert_ne!(rr_small.path, rr_large.path);
    assert!(rr_small.text_rect.width > rr_large.text_rect.width);

    // Triangle apex override
    let tri_left = build_preset_geometry(
        PresetShapeKind::Triangle,
        b,
        &AdjustmentValues::new().with("adj", 0.15),
    );
    let tri_right = build_preset_geometry(
        PresetShapeKind::Triangle,
        b,
        &AdjustmentValues::new().with("adj", 0.85),
    );
    assert_ne!(tri_left.path, tri_right.path);
    assert!((tri_left.connection_sites[0].x - 15.0).abs() < 1e-6);
    assert!((tri_right.connection_sites[0].x - 85.0).abs() < 1e-6);

    // Star5 spiky vs plump
    let star_spiky = build_preset_geometry(
        PresetShapeKind::Star5,
        b,
        &AdjustmentValues::new().with("adj", 0.2),
    );
    let star_plump = build_preset_geometry(
        PresetShapeKind::Star5,
        b,
        &AdjustmentValues::new().with("adj", 0.7),
    );
    let spiky_area = polygon_area(&star_spiky.path.flatten(0.2)[0]);
    let plump_area = polygon_area(&star_plump.path.flatten(0.2)[0]);
    assert!(
        plump_area > spiky_area * 1.5,
        "plump star ({plump_area}) should have larger area than spiky star ({spiky_area})"
    );

    // Pie custom angles via OOXML 60,000th degree units
    let pie_90 = build_preset_geometry(
        PresetShapeKind::Pie,
        b,
        &AdjustmentValues::new()
            .with_ooxml_angle("adj1", 0)
            .with_ooxml_angle("adj2", 90 * 60_000),
    );
    let pie_270 = build_preset_geometry(
        PresetShapeKind::Pie,
        b,
        &AdjustmentValues::new()
            .with_ooxml_angle("adj1", 0)
            .with_ooxml_angle("adj2", 270 * 60_000),
    );
    let area_90 = polygon_area(&pie_90.path.flatten(0.2)[0]);
    let area_270 = polygon_area(&pie_270.path.flatten(0.2)[0]);
    assert!(
        (area_270 / area_90 - 3.0).abs() < 0.05,
        "270-deg pie ({area_270}) should be ~3x 90-deg pie ({area_90})"
    );

    // WedgeRectCallout pointing toward all 4 sides
    for &(ax, ay) in &[(-0.9, 0.0), (0.9, 0.0), (0.0, -0.9), (0.0, 0.9)] {
        let c = build_preset_geometry(
            PresetShapeKind::WedgeRectCallout,
            b,
            &AdjustmentValues::new().with("adj1", ax).with("adj2", ay),
        );
        assert!(c.path.is_finite());
        let tip = c.connection_sites.last().unwrap();
        assert!((tip.x - (50.0 + 100.0 * ax)).abs() < 1e-6);
        assert!((tip.y - (50.0 + 100.0 * ay)).abs() < 1e-6);
    }

    // Donut hole exclusion with both EvenOdd and NonZero fill rules
    let donut = build_preset_geometry(
        PresetShapeKind::Donut,
        b,
        &AdjustmentValues::new().with("adj", 0.2),
    );
    assert!(!point_in_path(
        (50.0, 50.0),
        &donut.path,
        FillRule::EvenOdd,
        0.25
    ));
    assert!(!point_in_path(
        (50.0, 50.0),
        &donut.path,
        FillRule::NonZero,
        0.25
    ));
    assert!(point_in_path(
        (10.0, 50.0),
        &donut.path,
        FillRule::EvenOdd,
        0.25
    ));
    assert!(point_in_path(
        (10.0, 50.0),
        &donut.path,
        FillRule::NonZero,
        0.25
    ));
}

// ── 3. 2D/3D Visual Effects Engine (effects_3d) ──────────────────────────────

#[test]
fn gaussian_kernel_and_blurs_behave_accurately() {
    let k = gaussian_kernel_1d(2.0);
    assert_eq!(k.len() % 2, 1);
    let sum: f64 = k.iter().sum();
    assert!((sum - 1.0).abs() < 1e-9, "Gaussian kernel sum = {sum}");
    for i in 0..(k.len() / 2) {
        assert!((k[i] - k[k.len() - 1 - i]).abs() < 1e-12);
    }

    let rect = VectorPath::from_rect(12.0, 12.0, 24.0, 24.0);
    let surf = rasterize_path_rgba(
        &rect,
        48,
        48,
        0.0,
        0.0,
        PaintColor::rgb(60, 120, 200),
        FillRule::NonZero,
    );
    assert!(surf.count_non_transparent() >= 500);
    assert_eq!(surf.get_pixel(24, 24)[3], 255);
    assert_eq!(surf.get_pixel(2, 2)[3], 0);

    let gblur = gaussian_blur_rgba(&surf, 2.0);
    let bblur = box_blur_rgba(&surf, 2, 3);
    // Blur spreads non-zero alpha outside original 12..36 box
    assert!(gblur.get_pixel(10, 24)[3] > 0);
    assert!(bblur.get_pixel(10, 24)[3] > 0);
    assert!(gblur.count_non_transparent() > surf.count_non_transparent());
    assert!(bblur.count_non_transparent() > surf.count_non_transparent());
}

#[test]
fn outer_inner_perspective_shadows_soft_edges_glow_and_reflection() {
    let rect = VectorPath::from_rect(16.0, 16.0, 32.0, 24.0);
    let base = rasterize_path_rgba(
        &rect,
        64,
        64,
        0.0,
        0.0,
        PaintColor::rgb(50, 130, 210),
        FillRule::NonZero,
    );

    // Outer drop shadow (Gaussian)
    let out_sh = render_outer_shadow(
        &base,
        &OuterShadowSpec {
            offset_x: 6.0,
            offset_y: 6.0,
            blur_radius: 4.0,
            spread: 0.0,
            color: PaintColor::rgba(0, 0, 0, 160),
            use_box_blur: false,
        },
    );
    assert!(
        out_sh.get_pixel(50, 42)[3] > 0,
        "outer shadow must cast pixels to bottom-right"
    );
    assert_eq!(
        out_sh.get_pixel(28, 26),
        base.get_pixel(28, 26),
        "original shape center should remain intact above outer shadow"
    );

    // Outer drop shadow (box blur mode)
    let out_sh_box = render_outer_shadow(
        &base,
        &OuterShadowSpec {
            use_box_blur: true,
            ..Default::default()
        },
    );
    assert!(out_sh_box.count_non_transparent() > base.count_non_transparent());

    // Inner shadow: strictly contained inside shape silhouette, darkens interior edge
    let in_sh = render_inner_shadow(
        &base,
        &InnerShadowSpec {
            offset_x: 4.0,
            offset_y: 4.0,
            blur_radius: 4.0,
            color: PaintColor::rgba(0, 0, 0, 180),
        },
    );
    assert_eq!(
        in_sh.count_non_transparent(),
        base.count_non_transparent(),
        "inner shadow must not leak pixels outside silhouette"
    );
    let edge_in = in_sh.get_pixel(17, 17);
    let center_in = in_sh.get_pixel(34, 30);
    assert!(
        edge_in[2] < center_in[2],
        "top-left interior edge ({edge_in:?}) should be darker than deep interior ({center_in:?})"
    );

    // Perspective shadow projects below baseline
    let persp = render_perspective_shadow(&base, &PerspectiveShadowSpec::default());
    assert!(persp.count_non_transparent() > base.count_non_transparent());
    let mut below_alpha = 0u64;
    for y in 42..60 {
        for x in 16..60 {
            below_alpha += u64::from(persp.get_pixel(x, y)[3]);
        }
    }
    assert!(
        below_alpha > 0,
        "perspective shadow should appear below baseline"
    );

    // Soft edges dissolve borders inward while center remains opaque
    let soft = apply_soft_edges(&base, &SoftEdgeSpec { radius: 5.0 });
    assert!(soft.alpha_sum() < base.alpha_sum());
    assert!(
        soft.get_pixel(16, 28)[3] < soft.get_pixel(32, 28)[3],
        "border alpha should be lower than interior core alpha"
    );
    assert_eq!(soft.get_pixel(32, 28)[3], 255);

    // Outer glow expands halo symmetrically around shape
    let glow = render_outer_glow(
        &base,
        &OuterGlowSpec {
            radius: 6.0,
            color: PaintColor::rgba(255, 210, 40, 220),
            intensity: 1.5,
        },
    );
    assert!(glow.count_non_transparent() > base.count_non_transparent());
    // Halo pixel just outside left and right edges should carry golden glow color
    let left_halo = glow.get_pixel(12, 28);
    assert!(left_halo[3] > 0 && left_halo[0] > left_halo[2]);

    // Mirror reflection flips below baseline with monotonically fading alpha
    let refl = render_reflection(
        &base,
        &ReflectionSpec {
            distance_px: 2.0,
            fade_ratio: 0.75,
            start_alpha: 0.7,
            end_alpha: 0.0,
            skew_x: 0.0,
            blur_radius: 0.0,
        },
    );
    assert!(refl.height >= base.height);
    let top_refl_a = refl.get_pixel(32, 42)[3];
    let mid_refl_a = refl.get_pixel(32, 50)[3];
    let bot_refl_a = refl.get_pixel(32, 57)[3];
    assert!(
        top_refl_a > mid_refl_a && mid_refl_a > bot_refl_a,
        "reflection alpha should fade vertically: top={top_refl_a}, mid={mid_refl_a}, bot={bot_refl_a}"
    );
}

#[test]
fn phong_3d_bevel_and_extrusion_facets_shade_directionally() {
    let rig = LightRig::three_point();
    let base = PaintColor::rgb(80, 140, 220);

    // Normal facing top-left key light vs facing bottom-right away from key light
    let lit = phong_shade_color(base, [-0.55, -0.60, 0.75], Material3D::plastic(), &rig);
    let shaded = phong_shade_color(base, [0.7, 0.7, 0.1], Material3D::plastic(), &rig);
    let lum = |c: PaintColor| u32::from(c.r) + u32::from(c.g) + u32::from(c.b);
    assert!(
        lum(lit) > lum(shaded) + 60,
        "light-facing facet ({lit:?}) must be notably brighter than shadow-facing facet ({shaded:?})"
    );

    // Build 3D extruded & beveled vector mesh
    let rect = VectorPath::from_rect(20.0, 20.0, 80.0, 60.0);
    let spec = Extrusion3DSpec::default();
    let mesh = build_3d_extruded_facets(&rect, &spec, &rig, base, 0.5);
    // 4 side walls + 4 bevel trapezoids + 1 front face = 9 facets
    assert_eq!(mesh.facets.len(), 9);
    assert_eq!(mesh.commands.len(), 9);
    // Depth-sorted back-to-front
    for w in mesh.facets.windows(2) {
        assert!(w[0].depth_z <= w[1].depth_z + 1e-9);
    }

    // Pixel-level heightfield 3D bevel RGBA rendering
    let surf = rasterize_path_rgba(&rect, 120, 100, 0.0, 0.0, base, FillRule::NonZero);
    let beveled = render_bevel_3d_rgba(&surf, &spec, &rig);
    let tl_bevel = beveled.get_pixel(22, 22);
    let br_bevel = beveled.get_pixel(97, 77);
    let lum_px = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    assert!(
        lum_px(tl_bevel) > lum_px(br_bevel),
        "top-left bevel ({tl_bevel:?}) should be brighter than bottom-right bevel ({br_bevel:?})"
    );

    // Full composed ShapeEffectStack
    let stack = ShapeEffectStack {
        soft_edges: None,
        bevel_3d: Some((spec, rig)),
        inner_shadow: Some(InnerShadowSpec::default()),
        outer_glow: Some(OuterGlowSpec::default()),
        outer_shadow: Some(OuterShadowSpec::default()),
        perspective_shadow: None,
        reflection: Some(ReflectionSpec::default()),
    };
    let composed = apply_shape_effects_rgba(&surf, &stack);
    assert!(composed.count_non_transparent() > surf.count_non_transparent());
}

// ── 4. 2D Computational Geometry & Boolean Operations ────────────────────────

#[test]
fn boolean_polygon_area_identities_across_topologies() {
    let sq_a = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
    let sq_b = vec![(5.0, 5.0), (15.0, 5.0), (15.0, 15.0), (5.0, 15.0)];

    // 1. Partial overlap
    let union = boolean_op_polygons(&sq_a, &sq_b, BooleanOp::Union);
    let inter = boolean_op_polygons(&sq_a, &sq_b, BooleanOp::Intersection);
    let diff_ab = boolean_op_polygons(&sq_a, &sq_b, BooleanOp::Difference);
    let diff_ba = boolean_op_polygons(&sq_b, &sq_a, BooleanOp::Difference);
    let xor = boolean_op_polygons(&sq_a, &sq_b, BooleanOp::Xor);

    let a_area = polygon_area(&sq_a);
    let b_area = polygon_area(&sq_b);
    let u_area = net_signed_area(&union);
    let i_area = net_signed_area(&inter);
    let d_ab_area = net_signed_area(&diff_ab);
    let d_ba_area = net_signed_area(&diff_ba);
    let x_area = net_signed_area(&xor);

    assert!((u_area - 175.0).abs() < 1e-4, "Union area = {u_area}");
    assert!((i_area - 25.0).abs() < 1e-4, "Intersection area = {i_area}");
    assert!(
        (d_ab_area - 75.0).abs() < 1e-4,
        "Diff(A\\B) area = {d_ab_area}"
    );
    assert!(
        (d_ba_area - 75.0).abs() < 1e-4,
        "Diff(B\\A) area = {d_ba_area}"
    );
    assert!((x_area - 150.0).abs() < 1e-4, "Xor area = {x_area}");
    // Fundamental set-area identities
    assert!((u_area - (a_area + b_area - i_area)).abs() < 1e-4);
    assert!((x_area - (u_area - i_area)).abs() < 1e-4);
    assert!((x_area - (d_ab_area + d_ba_area)).abs() < 1e-4);

    // 2. Sutherland-Hodgman convex clip agrees with Intersection
    let sh = clip_polygon_sutherland_hodgman(&sq_a, &sq_b);
    assert!((polygon_area(&sh) - 25.0).abs() < 1e-4);

    // 3. Disjoint polygons
    let sq_far = vec![(50.0, 50.0), (60.0, 50.0), (60.0, 60.0), (50.0, 60.0)];
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &sq_far, BooleanOp::Union)) - 200.0).abs()
            < 1e-4
    );
    assert!(boolean_op_polygons(&sq_a, &sq_far, BooleanOp::Intersection).is_empty());
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &sq_far, BooleanOp::Difference)) - 100.0)
            .abs()
            < 1e-4
    );
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &sq_far, BooleanOp::Xor)) - 200.0).abs()
            < 1e-4
    );

    // 4. Strictly contained hole (inner square inside outer square)
    let inner = vec![(3.0, 3.0), (7.0, 3.0), (7.0, 7.0), (3.0, 7.0)]; // area = 16
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &inner, BooleanOp::Union)) - 100.0).abs()
            < 1e-4
    );
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &inner, BooleanOp::Intersection)) - 16.0)
            .abs()
            < 1e-4
    );
    let hole_diff = boolean_op_polygons(&sq_a, &inner, BooleanOp::Difference);
    assert_eq!(
        hole_diff.len(),
        2,
        "Difference with contained inner polygon yields outer + hole"
    );
    assert!((net_signed_area(&hole_diff) - 84.0).abs() < 1e-4);
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &inner, BooleanOp::Xor)) - 84.0).abs() < 1e-4
    );

    // 5. Identical polygons
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &sq_a, BooleanOp::Union)) - 100.0).abs()
            < 1e-4
    );
    assert!(
        (net_signed_area(&boolean_op_polygons(&sq_a, &sq_a, BooleanOp::Intersection)) - 100.0)
            .abs()
            < 1e-4
    );
    assert!(boolean_op_polygons(&sq_a, &sq_a, BooleanOp::Difference).is_empty());
    assert!(boolean_op_polygons(&sq_a, &sq_a, BooleanOp::Xor).is_empty());

    // 6. Edge-sharing adjacent polygons merge cleanly
    let sq_adj = vec![(10.0, 0.0), (20.0, 0.0), (20.0, 10.0), (10.0, 10.0)];
    let adj_union = boolean_op_polygons(&sq_a, &sq_adj, BooleanOp::Union);
    assert_eq!(adj_union.len(), 1);
    assert!((net_signed_area(&adj_union) - 200.0).abs() < 1e-4);
    assert!(boolean_op_polygons(&sq_a, &sq_adj, BooleanOp::Intersection).is_empty());

    // 7. Concave L-shape vs overlapping square
    let l_shape = vec![
        (0.0, 0.0),
        (10.0, 0.0),
        (10.0, 4.0),
        (4.0, 4.0),
        (4.0, 10.0),
        (0.0, 10.0),
    ]; // area = 100 - 36 = 64
    assert!(!is_convex_polygon(&l_shape));
    assert!(is_convex_polygon(&sq_a));
    let clip_box = vec![(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)]; // area = 36
    let lu = net_signed_area(&clip_polygon_weiler_atherton(
        &l_shape,
        &clip_box,
        BooleanOp::Union,
    ));
    let li = net_signed_area(&clip_polygon_weiler_atherton(
        &l_shape,
        &clip_box,
        BooleanOp::Intersection,
    ));
    let ld = net_signed_area(&clip_polygon_weiler_atherton(
        &l_shape,
        &clip_box,
        BooleanOp::Difference,
    ));
    let lx = net_signed_area(&clip_polygon_weiler_atherton(
        &l_shape,
        &clip_box,
        BooleanOp::Xor,
    ));
    // Overlap of L-shape with [2..8]^2 is [2..8]x[2..4] (12) + [2..4]x[4..8] (8) = 20
    assert!((li - 20.0).abs() < 1e-4, "concave intersection = {li}");
    assert!((lu - 80.0).abs() < 1e-4, "concave union = {lu}");
    assert!((ld - 44.0).abs() < 1e-4, "concave difference = {ld}");
    assert!((lx - 60.0).abs() < 1e-4, "concave xor = {lx}");

    // 8. VectorPath boolean wrapper on two overlapping ellipses
    let e1 = VectorPath::from_ellipse(50.0, 50.0, 30.0, 30.0);
    let e2 = VectorPath::from_ellipse(70.0, 50.0, 30.0, 30.0);
    let eu = boolean_op_paths(&e1, &e2, BooleanOp::Union, 0.5);
    assert!(!eu.is_empty() && eu.is_finite());
    assert!(point_in_path((60.0, 50.0), &eu, FillRule::NonZero, 0.5));
}

#[test]
fn bezier_arc_length_dashed_expansion_and_stroke_offsetting() {
    // Quarter circle of radius 100 approximated by canonical cubic Bezier (kappa = 0.55228475)
    let r = 100.0;
    let k = r * 0.552_284_749_830_793_6;
    let qcircle = CubicBezier::new((r, 0.0), (r, k), (k, r), (0.0, r));
    let len = qcircle.total_arc_length();
    let expected = FRAC_PI_2 * r;
    assert!(
        (len - expected).abs() < 0.05,
        "quarter-circle cubic length {len} vs analytical {expected}"
    );

    // Arc-length inversion round-trip
    let half_t = qcircle.t_at_arc_length(len * 0.5);
    assert!((half_t - 0.5).abs() < 1e-4);
    let mid_pt = qcircle.point_at_arc_length(len * 0.5);
    assert!((mid_pt.0 - mid_pt.1).abs() < 1e-2);

    // Split continuity
    let (left, right) = qcircle.split_at(0.37);
    assert!((left.total_arc_length() + right.total_arc_length() - len).abs() < 1e-6);

    // Dashed-stroke expansion on a 100px line with [10, 10] dashes -> 5 dashes totaling 50px
    let mut line = VectorPath::new();
    line.move_to(0.0, 0.0).line_to(100.0, 0.0);
    let dashed = expand_dashed_path(&line, &[10.0, 10.0], 0.0);
    let dashed_len = path_arc_length(&dashed);
    assert!(
        (dashed_len - 50.0).abs() < 1e-4,
        "expected 50px total dash length, got {dashed_len}"
    );

    // Odd dash array [10] doubles to [10, 10]
    let dashed_odd = expand_dashed_path(&line, &[10.0], 5.0);
    assert!((path_arc_length(&dashed_odd) - 50.0).abs() < 1e-4);

    // Sample path at distance
    let (pt, tan) = sample_path_at_distance(&line, 35.0).unwrap();
    assert!((pt.0 - 35.0).abs() < 1e-6 && pt.1.abs() < 1e-6);
    assert!((tan.0 - 1.0).abs() < 1e-6 && tan.1.abs() < 1e-6);

    // Polygon offsetting: 10x10 square offset outward by +2 -> 14x14 (area 196)
    let sq = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
    let grown = offset_polygon(&sq, 2.0, LineJoin::Miter, 4.0);
    let shrunk = offset_polygon(&sq, -2.0, LineJoin::Miter, 4.0);
    assert!((polygon_area(&grown) - 196.0).abs() < 1e-4);
    assert!((polygon_area(&shrunk) - 36.0).abs() < 1e-4);

    // Stroke-to-outline expansion on open line with Round caps and width 6
    let stroke = StrokeStyle {
        width: 6.0,
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    };
    let outlined = expand_stroke_to_path(&line, &stroke, 0.25);
    assert!(!outlined.is_empty() && outlined.is_finite());
    // Area of 100x6 stadium with two r=3 semicircles = 600 + pi*9 ≈ 628.27
    let outline_area = polygon_area(&outlined.flatten(0.25)[0]);
    assert!(
        (outline_area - 628.0).abs() < 5.0,
        "expected stadium stroke area ~628, got {outline_area}"
    );
}

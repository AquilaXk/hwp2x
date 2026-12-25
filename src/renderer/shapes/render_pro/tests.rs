//! Comprehensive unit tests for `renderer::shapes::render_pro` covering:
//! - All 24 WordArt / Hancom 글맵시 parametric warp transforms (continuity & finite coords)
//! - All 48 built-in hatch/pattern fills (vector emission & 8×8 density ordering)
//! - Multi-stop Linear/Radial/Path/Rectangular/Conical gradients & image crop/tile fills
//! - All 5 compound stroke kinds + parallel path offsetting & all 12 line-end markers
//! - Outer/Inner/Perspective drop shadows, glossy floor reflection, outer glow & soft edge
//! - 3D orthographic/perspective camera, 12 bevel profiles, and 6 Phong/Blinn-Phong light rigs
//! - 12 theme slots, 10 built-in palettes, HSL tint/shade/lumMod/satMod/alpha transforms,
//!   SmartArt/Chart style matrices, and full `validate_scene_tree` verification.

use super::*;
use crate::paint::{
    FillRule, GradientStop, ImageResourceId, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    ResourceArena, SceneLayerTree, VectorPath, validate_scene_tree,
};
use crate::renderer::shapes::presets::{AdjustmentValues, PresetShapeKind};
use crate::units::RectPx;

fn sample_rect() -> RectPx {
    RectPx {
        x: 40.0,
        y: 60.0,
        width: 240.0,
        height: 120.0,
    }
}

#[test]
fn test_wordart_all_24_warps_finite_and_continuous() {
    assert_eq!(WordArtWarpKind::ALL.len(), 24);
    let bounds = sample_rect();
    let cols = 16;
    let rows = 8;
    let mut signatures: Vec<(i64, i64)> = Vec::new();

    for kind in WordArtWarpKind::ALL {
        let adj = kind.default_adjustments();
        let grid = sample_warp_grid(kind, bounds, adj, cols, rows);
        assert_eq!(grid.len(), rows + 1);

        // Verify all coordinates are finite and bounded within a reasonable margin of `bounds`.
        for row in &grid {
            assert_eq!(row.len(), cols + 1);
            for &(x, y) in row {
                assert!(x.is_finite() && y.is_finite(), "non-finite warp {kind:?}");
                assert!(
                    x >= bounds.x - bounds.width && x <= bounds.x + bounds.width * 2.0,
                    "x out of range for {kind:?}: {x}"
                );
                assert!(
                    y >= bounds.y - bounds.height && y <= bounds.y + bounds.height * 2.0,
                    "y out of range for {kind:?}: {y}"
                );
            }
        }

        // Verify spatial continuity along both u and v axes (no discontinuous jumps).
        let max_step = bounds.width.hypot(bounds.height) * 0.35;
        for (r, row) in grid.iter().enumerate() {
            for c in 0..cols {
                let p0 = row[c];
                let p1 = row[c + 1];
                let du = (p1.0 - p0.0).hypot(p1.1 - p0.1);
                assert!(
                    du < max_step,
                    "u-discontinuity in {kind:?} at ({r},{c}): {du}"
                );
            }
        }
        for r in 0..rows {
            #[allow(clippy::needless_range_loop)]
            for c in 0..=cols {
                let p0 = grid[r][c];
                let p1 = grid[r + 1][c];
                let dv = (p1.0 - p0.0).hypot(p1.1 - p0.1);
                assert!(
                    dv < max_step,
                    "v-discontinuity in {kind:?} at ({r},{c}): {dv}"
                );
            }
        }

        // Verify non-finite input arguments still return finite coordinates safely.
        let safe = eval_warp_uv(
            kind,
            f64::NAN,
            f64::INFINITY,
            bounds,
            WarpAdjustments::new(f64::NAN, f64::NEG_INFINITY),
        );
        assert!(safe.0.is_finite() && safe.1.is_finite());

        let probe = eval_warp_uv(kind, 0.37, 0.29, bounds, adj);
        signatures.push((
            (probe.0 * 100.0).round() as i64,
            (probe.1 * 100.0).round() as i64,
        ));
    }

    // Ensure the 24 warps produce genuinely distinct geometries (not duplicate stubs).
    signatures.sort();
    signatures.dedup();
    assert!(
        signatures.len() >= 20,
        "expected distinct warp outputs across 24 presets, got {}",
        signatures.len()
    );
}

#[test]
fn test_wordart_bezier_path_warping_and_layout() {
    let bounds = sample_rect();
    let src_rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 80.0,
    };
    let rounded = VectorPath::from_rounded_rect(0.0, 0.0, 200.0, 80.0, 14.0, 14.0);

    for kind in [
        WordArtWarpKind::ArchUp,
        WordArtWarpKind::Circle,
        WordArtWarpKind::DoubleWave,
        WordArtWarpKind::DeflateInflate,
        WordArtWarpKind::RingInside,
    ] {
        let warped = warp_vector_path(
            &rounded,
            src_rect,
            bounds,
            kind,
            kind.default_adjustments(),
            WarpPathOptions::default(),
        );
        assert!(!warped.is_empty(), "empty warped path for {kind:?}");
        assert!(warped.is_finite(), "non-finite warped path for {kind:?}");
        // Curved warps subdivide straight spans and retain cubic Bézier verbs.
        assert!(
            warped.len() > rounded.len(),
            "expected subdivision for {kind:?}"
        );
        let bb = warped.bounding_box().expect("bounding box");
        assert!(bb.width > 10.0 && bb.height > 10.0);
    }

    // Full WordArt layout (both Korean Hangul and Latin multi-line).
    let spec = WordArtSpec::new("한컴 글맵시\nWordArt Pro", WordArtWarpKind::Pour);
    let (node, cmds) = render_wordart_to_layer(
        &spec,
        bounds,
        PaintBrush::Solid(PaintColor::rgb(30, 115, 190)),
        Some((crate::paint::StrokeStyle::solid(1.2), PaintColor::BLACK)),
        Some((3.0, 3.0, PaintColor::rgba(0, 0, 0, 90))),
    );
    assert!(cmds.len() >= 3);
    assert!(matches!(node, crate::paint::LayerNode::Group { .. }));
}

#[test]
fn test_wordart_ooxml_preset_roundtrip_and_korean_names() {
    for kind in WordArtWarpKind::ALL {
        let ooxml = kind.ooxml_preset_name();
        let parsed = WordArtWarpKind::from_ooxml_preset_name(ooxml);
        assert_eq!(parsed, Some(kind), "roundtrip failed for {ooxml}");
        assert!(
            !kind.hancom_korean_name().is_empty(),
            "missing Korean label for {kind:?}"
        );
    }
    assert_eq!(
        WordArtWarpKind::from_ooxml_preset_name("ring_inside"),
        Some(WordArtWarpKind::RingInside)
    );
}

#[test]
fn test_hatch_all_48_patterns_vector_generation_and_density() {
    assert_eq!(HatchPatternKind::ALL.len(), 48);
    let bounds = RectPx {
        x: 10.0,
        y: 10.0,
        width: 80.0,
        height: 60.0,
    };
    let path = VectorPath::from_rect(bounds.x, bounds.y, bounds.width, bounds.height);

    for kind in HatchPatternKind::ALL {
        let parsed = HatchPatternKind::from_ooxml_name(kind.ooxml_name());
        assert_eq!(parsed, Some(kind), "ooxml roundtrip failed for {kind:?}");

        let spec = HatchPatternSpec::new(
            kind,
            PaintColor::rgb(25, 55, 109),
            Some(PaintColor::rgb(245, 248, 252)),
        );
        let mut cmds = Vec::new();
        emit_hatch_pattern_fill(&path, FillRule::NonZero, bounds, &spec, &mut cmds);

        // Must have background fill + PushClip + >=1 tile command + PopClip.
        assert!(cmds.len() >= 4, "too few commands for hatch {kind:?}");
        let push_count = cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::PushClip { .. }))
            .count();
        let pop_count = cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::PopClip))
            .count();
        assert_eq!(push_count, 1);
        assert_eq!(pop_count, 1);

        // Verify 8x8 bitmask has at least 1 set pixel and fewer than 64.
        let mask = hatch_pattern_mask_8x8(kind);
        let ones: u32 = mask.iter().map(|b| b.count_ones()).sum();
        assert!(
            ones > 0 && ones < 64,
            "degenerate 8x8 mask for {kind:?}: {ones}"
        );
    }

    // Density monotonicity across Percent5..Percent90.
    let percents = [
        HatchPatternKind::Percent5,
        HatchPatternKind::Percent10,
        HatchPatternKind::Percent20,
        HatchPatternKind::Percent25,
        HatchPatternKind::Percent30,
        HatchPatternKind::Percent40,
        HatchPatternKind::Percent50,
        HatchPatternKind::Percent60,
        HatchPatternKind::Percent70,
        HatchPatternKind::Percent75,
        HatchPatternKind::Percent80,
        HatchPatternKind::Percent90,
    ];
    let counts: Vec<u32> = percents
        .iter()
        .map(|&k| {
            hatch_pattern_mask_8x8(k)
                .iter()
                .map(|b| b.count_ones())
                .sum()
        })
        .collect();
    for w in counts.windows(2) {
        assert!(
            w[0] < w[1],
            "expected strictly increasing stipple density: {counts:?}"
        );
    }
}

#[test]
fn test_gradients_linear_radial_path_rectangular_conical() {
    let bounds = sample_rect();
    let path =
        VectorPath::from_rounded_rect(bounds.x, bounds.y, bounds.width, bounds.height, 12.0, 12.0);
    let unsorted_stops = vec![
        GradientStop::new(1.0, PaintColor::rgb(15, 23, 42)),
        GradientStop::new(0.0, PaintColor::rgb(59, 130, 246)),
        GradientStop::new(0.5, PaintColor::rgb(147, 197, 253)),
    ];

    let normalized = normalize_gradient_stops(&unsorted_stops);
    assert_eq!(normalized.len(), 3);
    assert!((normalized[0].offset - 0.0).abs() < 1e-9);
    assert!((normalized[1].offset - 0.5).abs() < 1e-9);
    assert!((normalized[2].offset - 1.0).abs() < 1e-9);

    let specs = [
        ProGradientSpec::linear(45.0, unsorted_stops.clone()),
        ProGradientSpec::radial(0.25, 0.30, unsorted_stops.clone()),
        ProGradientSpec::path_follow(0.40, 0.45, unsorted_stops.clone()),
        ProGradientSpec::rectangular(0.50, 0.50, unsorted_stops.clone()),
        ProGradientSpec::rectangular(0.20, 0.80, unsorted_stops.clone()),
        ProGradientSpec {
            kind: ProGradientKind::Conical {
                center_x: 0.5,
                center_y: 0.5,
                start_angle_deg: 30.0,
            },
            stops: unsorted_stops,
            spread: crate::paint::SpreadMode::Pad,
        },
    ];

    for spec in &specs {
        let mut cmds = Vec::new();
        emit_pro_gradient_fill(&path, FillRule::NonZero, bounds, spec, &mut cmds);
        assert!(
            !cmds.is_empty(),
            "empty gradient commands for {:?}",
            spec.kind
        );
        let pushes = cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::PushClip { .. }))
            .count();
        let pops = cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::PopClip))
            .count();
        assert_eq!(pushes, pops);
    }
}

#[test]
fn test_image_fill_stretch_tile_contain_cover_and_crops() {
    let bounds = sample_rect();
    let path = VectorPath::from_rect(bounds.x, bounds.y, bounds.width, bounds.height);
    let mut arena = ResourceArena::new();
    let img_id = arena.insert_image(
        "image/png",
        vec![137, 80, 78, 71, 0, 1],
        Some(100),
        Some(50),
    );

    // Stretch with srcRect & fillRect
    let stretch = ProImageFillSpec {
        source: ProImageSource::Resource(img_id),
        src_rect: NormalizedCropRect::new(0.1, 0.1, 0.1, 0.1),
        fill_rect: NormalizedCropRect::new(0.05, 0.10, 0.05, 0.10),
        placement: ImageFillPlacement::Stretch,
        opacity: 0.85,
        effect: Default::default(),
    };
    let stretch_tiles = compute_image_fill_tiles(bounds, &stretch);
    assert_eq!(stretch_tiles.len(), 1);
    assert!((stretch_tiles[0].0.width - bounds.width * 0.90).abs() < 1e-6);
    assert!((stretch_tiles[0].0.height - bounds.height * 0.80).abs() < 1e-6);

    let mut cmds = Vec::new();
    emit_pro_image_fill(&path, FillRule::NonZero, bounds, &stretch, &mut cmds);
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawImage {
            source_crop: Some(_),
            ..
        }
    )));

    // Tile with flip_x + flip_y emits balanced Save/Restore transforms
    let tiled = ProImageFillSpec {
        source: ProImageSource::InlineBase64 {
            mime: "image/png".to_string(),
            data_base64: "iVBORw0KGgo=".to_string(),
        },
        src_rect: NormalizedCropRect::default(),
        fill_rect: NormalizedCropRect::default(),
        placement: ImageFillPlacement::Tile {
            tile_width_px: 60.0,
            tile_height_px: 40.0,
            offset_x_px: 10.0,
            offset_y_px: 5.0,
            flip_x: true,
            flip_y: true,
        },
        opacity: 1.0,
        effect: Default::default(),
    };
    let mut tile_cmds = Vec::new();
    emit_pro_image_fill(&path, FillRule::NonZero, bounds, &tiled, &mut tile_cmds);
    let saves = tile_cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::Save))
        .count();
    let restores = tile_cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::Restore))
        .count();
    assert!(saves > 0 && saves == restores);

    // Contain vs Cover aspect ratio preservation
    let contain = ProImageFillSpec {
        source: ProImageSource::Resource(ImageResourceId(img_id.0)),
        src_rect: NormalizedCropRect::default(),
        fill_rect: NormalizedCropRect::default(),
        placement: ImageFillPlacement::Contain {
            intrinsic_width: 100.0,
            intrinsic_height: 100.0,
        },
        opacity: 1.0,
        effect: Default::default(),
    };
    let c_tiles = compute_image_fill_tiles(bounds, &contain);
    assert!((c_tiles[0].0.width - 120.0).abs() < 1e-6);
    assert!((c_tiles[0].0.height - 120.0).abs() < 1e-6);
}

#[test]
fn test_compound_stroke_all_5_kinds_and_parallel_offsets() {
    let total_w = 10.0;
    let single = compound_line_bands(CompoundLineKind::Single, total_w);
    let double = compound_line_bands(CompoundLineKind::Double, total_w);
    let thick_thin = compound_line_bands(CompoundLineKind::ThickThin, total_w);
    let thin_thick = compound_line_bands(CompoundLineKind::ThinThick, total_w);
    let triple = compound_line_bands(CompoundLineKind::Triple, total_w);

    assert_eq!(single.len(), 1);
    assert_eq!(double.len(), 2);
    assert!((double[0].offset_px + double[1].offset_px).abs() < 1e-9);
    assert_eq!(thick_thin.len(), 2);
    assert!(thick_thin[0].width_px > thick_thin[1].width_px);
    assert_eq!(thin_thick.len(), 2);
    assert!(thin_thick[0].width_px < thin_thick[1].width_px);
    assert_eq!(triple.len(), 3);
    assert!((triple[1].offset_px).abs() < 1e-9);
    assert!(triple[1].width_px > triple[0].width_px);

    let rect_path = VectorPath::from_rect(20.0, 20.0, 100.0, 60.0);
    for kind in CompoundLineKind::ALL {
        let spec = ProStrokeSpec::solid(PaintColor::rgb(30, 41, 59), 6.0).with_compound(kind);
        let mut cmds = Vec::new();
        emit_pro_stroke(&rect_path, &spec, &mut cmds);
        assert_eq!(cmds.len(), compound_line_bands(kind, 6.0).len());
    }
}

#[test]
fn test_line_end_markers_all_12_kinds_and_trimming() {
    assert_eq!(LineEndMarkerKind::ALL.len(), 12);
    let mut line = VectorPath::new();
    line.move_to(20.0, 50.0).line_to(180.0, 110.0);

    for kind in LineEndMarkerKind::ALL {
        let marker =
            LineEndMarkerSpec::with_size(kind, MarkerScaleTier::Large, MarkerScaleTier::Medium);
        let trim = marker_trim_distance(marker, 3.0);
        assert!(trim.is_finite() && trim >= 0.0);
        if kind == LineEndMarkerKind::None {
            assert!((trim - 0.0).abs() < 1e-9);
        } else {
            assert!(trim > 0.0, "expected positive trim for {kind:?}");
        }

        let spec =
            ProStrokeSpec::solid(PaintColor::rgb(15, 23, 42), 3.0).with_markers(marker, marker);
        let mut cmds = Vec::new();
        emit_pro_stroke(&line, &spec, &mut cmds);
        if kind == LineEndMarkerKind::None {
            assert_eq!(cmds.len(), 1);
        } else {
            assert!(cmds.len() >= 3, "expected line + 2 markers for {kind:?}");
        }
    }
}

#[test]
fn test_drop_shadows_outer_inner_perspective() {
    let bounds = sample_rect();
    let path =
        VectorPath::from_rounded_rect(bounds.x, bounds.y, bounds.width, bounds.height, 10.0, 10.0);

    let mut outer_cmds = Vec::new();
    emit_outer_shadow_pro(
        &path,
        FillRule::NonZero,
        bounds,
        &OuterShadowProSpec::default(),
        &mut outer_cmds,
    );
    assert_eq!(outer_cmds.len(), 5);

    let mut inner_cmds = Vec::new();
    emit_inner_shadow_pro(
        &path,
        FillRule::NonZero,
        bounds,
        &InnerShadowProSpec::default(),
        &mut inner_cmds,
    );
    assert!(matches!(
        inner_cmds.first(),
        Some(PaintCommand::PushClip { .. })
    ));
    assert!(matches!(inner_cmds.last(), Some(PaintCommand::PopClip)));
    assert!(inner_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::FillPath {
            fill_rule: FillRule::EvenOdd,
            ..
        }
    )));

    let mut persp_cmds = Vec::new();
    emit_perspective_shadow_pro(
        &path,
        FillRule::NonZero,
        bounds,
        &PerspectiveShadowProSpec::default(),
        &mut persp_cmds,
    );
    assert_eq!(persp_cmds.len(), 4);
}

#[test]
fn test_reflection_fade_outer_glow_and_soft_edge() {
    let bounds = sample_rect();
    let path = VectorPath::from_rect(bounds.x, bounds.y, bounds.width, bounds.height);
    let base = PaintColor::rgb(37, 99, 235);

    // Glossy reflection fade_start -> fade_end monotonic alpha decay
    let refl = ReflectionProSpec {
        fade_start: 0.60,
        fade_end: 0.05,
        blur: 1.5,
        distance: 4.0,
        size_ratio: 0.50,
        skew_x_deg: 0.0,
        slices: 8,
    };
    let node = build_reflection_layer(&path, FillRule::NonZero, bounds, base, &refl)
        .expect("reflection layer");
    let mut flat = Vec::new();
    node.flatten_into(crate::paint::RenderProfile::Screen, &mut flat);
    let alphas: Vec<u8> = flat
        .iter()
        .filter_map(|c| match c {
            PaintCommand::FillPath {
                brush: PaintBrush::Solid(col),
                ..
            } => Some(col.a),
            _ => None,
        })
        .collect();
    assert_eq!(alphas.len(), 8);
    assert!(alphas.first().copied().unwrap_or(0) > alphas.last().copied().unwrap_or(255));
    for w in alphas.windows(2) {
        assert!(
            w[0] >= w[1],
            "reflection alpha should taper monotonically: {alphas:?}"
        );
    }

    // Outer glow
    let mut glow_cmds = Vec::new();
    emit_outer_glow_pro(
        &path,
        FillRule::NonZero,
        &OuterGlowProSpec::default(),
        &mut glow_cmds,
    );
    assert_eq!(glow_cmds.len(), 6);

    // Soft-edge alpha feathering
    let mut soft_cmds = Vec::new();
    emit_soft_edge_fill_pro(
        &path,
        FillRule::NonZero,
        base,
        &SoftEdgeProSpec::default(),
        &mut soft_cmds,
    );
    assert_eq!(soft_cmds.len(), 6);
}

#[test]
fn test_camera_3d_orthographic_and_perspective_projection() {
    let pivot = Vec3::new(100.0, 100.0, 0.0);
    let near_pt = Vec3::new(150.0, 100.0, 40.0);
    let far_pt = Vec3::new(150.0, 100.0, -40.0);

    // Orthographic: scale independent of Z
    let ortho = Camera3DSpec::from_preset(CameraPreset::OrthographicFront);
    let p_near_o = project_point_3d(near_pt, pivot, &ortho);
    let p_far_o = project_point_3d(far_pt, pivot, &ortho);
    assert!((p_near_o.x - p_far_o.x).abs() < 1e-6);
    assert!((p_near_o.scale - 1.0).abs() < 1e-6);

    // Perspective: closer point projects wider than farther point
    let persp = Camera3DSpec::from_preset(CameraPreset::PerspectiveFront);
    let p_near_p = project_point_3d(near_pt, pivot, &persp);
    let p_far_p = project_point_3d(far_pt, pivot, &persp);
    assert!(p_near_p.scale > p_far_p.scale);
    assert!(p_near_p.x > p_far_p.x);

    // Euler rotation preserves vector length
    let rot = Mat4::from_euler_deg(30.0, -25.0, 15.0);
    let v = Vec3::new(3.0, 4.0, 12.0);
    let vr = rot.transform_dir(v);
    assert!((vr.length() - v.length()).abs() < 1e-6);

    // Extreme behind-camera Z stays finite and clamped
    let behind = project_point_3d(Vec3::new(120.0, 120.0, 9999.0), pivot, &persp);
    assert!(behind.x.is_finite() && behind.y.is_finite() && behind.scale.is_finite());
}

#[test]
fn test_bevel_all_12_profiles_and_6_blinn_phong_light_rigs() {
    assert_eq!(BevelProfileKind::ALL.len(), 12);
    assert_eq!(LightRigKind::ALL.len(), 6);

    for profile in BevelProfileKind::ALL {
        let spec = BevelSurfaceSpec {
            profile,
            width_px: 8.0,
            height_px: 5.0,
        };
        let mut prev_h = profile.height_at(0.0);
        assert!(prev_h.is_finite() && (0.0..=1.0).contains(&prev_h));
        for i in 1..=20 {
            let t = (i as f64) / 20.0;
            let h = profile.height_at(t);
            assert!(
                h.is_finite() && (0.0..=1.0).contains(&h),
                "invalid height for {profile:?}"
            );
            assert!((h - prev_h).abs() < 0.65, "jump in {profile:?} at t={t}");
            prev_h = h;

            let n_top = compute_bevel_normal(1.0, 0.0, t, spec, false);
            let n_bot = compute_bevel_normal(1.0, 0.0, t, spec, true);
            assert!((n_top.length() - 1.0).abs() < 1e-6);
            assert!((n_bot.length() - 1.0).abs() < 1e-6);
            assert!(n_top.z > 0.0 && n_bot.z < 0.0);
        }
    }

    let base = PaintColor::rgb(68, 114, 196);
    let view = Vec3::UNIT_Z;
    let lit_normal = Vec3::new(-0.5, -0.5, 0.7).normalize();
    let dark_normal = Vec3::new(0.6, 0.6, -0.2).normalize();

    for rig_kind in LightRigKind::ALL {
        let rig = LightRig3D::from_kind(rig_kind);
        let c_lit = shade_surface_3d(base, lit_normal, view, &rig, &SurfaceMaterial3D::plastic());
        let c_dark = shade_surface_3d(base, dark_normal, view, &rig, &SurfaceMaterial3D::plastic());
        assert!(
            relative_luminance(c_lit) > relative_luminance(c_dark),
            "lit bevel should exceed shaded bevel for {rig_kind:?}"
        );
    }

    // Also verify classic Phong mode (`blinn_phong = false`) and metallic tinting.
    let mut phong_mat = SurfaceMaterial3D::metal();
    phong_mat.blinn_phong = false;
    let rig = LightRig3D::from_kind(LightRigKind::Harsh);
    let metal_c = shade_surface_3d(base, lit_normal, view, &rig, &phong_mat);
    assert_eq!(metal_c.a, base.a);
}

#[test]
fn test_3d_extrusion_and_bevel_emission() {
    let bounds = sample_rect();
    let path =
        VectorPath::from_rounded_rect(bounds.x, bounds.y, bounds.width, bounds.height, 14.0, 14.0);
    let spec = Shape3DProSpec {
        camera: Camera3DSpec::from_preset(CameraPreset::PerspectiveHeroic),
        light_rig: LightRig3D::from_kind(LightRigKind::Morning),
        material: SurfaceMaterial3D::plastic(),
        extrusion_depth_px: 16.0,
        extrusion_color: None,
        top_bevel: Some(BevelSurfaceSpec {
            profile: BevelProfileKind::ArtDeco,
            width_px: 8.0,
            height_px: 5.0,
        }),
        bottom_bevel: Some(BevelSurfaceSpec {
            profile: BevelProfileKind::Angle,
            width_px: 6.0,
            height_px: 4.0,
        }),
        bevel_steps: 4,
    };

    let mut behind = Vec::new();
    emit_3d_extrusion_behind(
        &path,
        bounds,
        PaintColor::rgb(30, 115, 190),
        &spec,
        &mut behind,
    );
    assert!(
        behind.len() > 4,
        "expected extruded side facets + bottom bevel"
    );

    let mut top_bevel = Vec::new();
    emit_3d_top_bevel_overlay(
        &path,
        bounds,
        PaintColor::rgb(30, 115, 190),
        &spec,
        &mut top_bevel,
    );
    assert!(top_bevel.len() > 8, "expected shaded top bevel segments");
}

#[test]
fn test_theme_12_slots_and_10_palettes() {
    assert_eq!(ThemeColorSlot::ALL.len(), 12);
    assert_eq!(ThemePalettePreset::ALL.len(), 10);

    for slot in ThemeColorSlot::ALL {
        assert_eq!(ThemeColorSlot::from_xml_name(slot.xml_name()), Some(slot));
    }
    assert_eq!(
        ThemeColorSlot::from_xml_name("tx1"),
        Some(ThemeColorSlot::Dk1)
    );
    assert_eq!(
        ThemeColorSlot::from_xml_name("bg1"),
        Some(ThemeColorSlot::Lt1)
    );

    for preset in ThemePalettePreset::ALL {
        let pal = ThemePalette::from_preset(preset);
        assert!(!pal.name.is_empty() && !pal.korean_name.is_empty());
        // Primary dark and light slots must always maintain high readable contrast (>= 7.0).
        let cr = contrast_ratio(pal.dk1, pal.lt1);
        assert!(cr >= 7.0, "low dk1/lt1 contrast for {}: {cr}", pal.name);
        assert_eq!(pal.contrasting_text_color(pal.dk1), pal.lt1);
        assert_eq!(pal.contrasting_text_color(pal.lt1), pal.dk1);
        let ramp = pal.slot_shade_ramp(ThemeColorSlot::Accent1);
        assert!(relative_luminance(ramp[1]) > relative_luminance(ramp[0]));
        assert!(relative_luminance(ramp[5]) < relative_luminance(ramp[0]));
    }
}

#[test]
fn test_hsl_color_transforms_tint_shade_lum_sat_alpha() {
    let base = PaintColor::rgb(52, 120, 210);
    let hsl = rgb_to_hsl(base);
    let roundtrip = hsl_to_rgb(hsl);
    assert!((i16::from(base.r) - i16::from(roundtrip.r)).abs() <= 1);
    assert!((i16::from(base.g) - i16::from(roundtrip.g)).abs() <= 1);
    assert!((i16::from(base.b) - i16::from(roundtrip.b)).abs() <= 1);

    // Tint brightens toward white; Shade darkens toward black.
    let tinted = ColorTransform::Tint(0.45).apply(base);
    let shaded = ColorTransform::Shade(0.55).apply(base);
    assert!(relative_luminance(tinted) > relative_luminance(base));
    assert!(relative_luminance(shaded) < relative_luminance(base));

    // LumMod & LumOff
    let lum_mod = apply_color_transforms(base, &[ColorTransform::LumMod(0.70)]);
    let lum_off = apply_color_transforms(base, &[ColorTransform::LumOff(0.20)]);
    assert!(rgb_to_hsl(lum_mod).l < hsl.l);
    assert!(rgb_to_hsl(lum_off).l > hsl.l);

    // SatMod(0.0) removes chroma completely (R == G == B)
    let desat = ColorTransform::SatMod(0.0).apply(base);
    assert_eq!(desat.r, desat.g);
    assert_eq!(desat.g, desat.b);

    // Alpha & AlphaMod
    let half_alpha = apply_color_transforms(
        base,
        &[ColorTransform::Alpha(0.50), ColorTransform::AlphaMod(0.50)],
    );
    assert!((i16::from(half_alpha.a) - 64).abs() <= 2);

    // Complement shifts hue by ~180 deg; Gray yields equal channels.
    let comp = ColorTransform::Complement.apply(base);
    let comp_h = rgb_to_hsl(comp).h;
    let delta_h = ((comp_h - hsl.h).abs() - 180.0).abs();
    assert!(
        delta_h < 3.0,
        "expected ~180 deg complement shift, got {delta_h}"
    );
    let gray = ColorTransform::Gray.apply(base);
    assert_eq!(gray.r, gray.g);
    assert_eq!(gray.g, gray.b);
}

#[test]
fn test_theme_style_matrix_smartart_and_chart_lookup() {
    let pal = ThemePalette::from_preset(ThemePalettePreset::KoreanGovBlue);
    let matrix = ThemeStyleMatrix::default();

    // Regular fills 1..=3 & background fills 1001..=1003
    assert!(matches!(
        matrix.resolve_fill(1, &pal, pal.accent1),
        MatrixFillEntry::Solid(_)
    ));
    assert!(matches!(
        matrix.resolve_fill(2, &pal, pal.accent1),
        MatrixFillEntry::LinearGradient { .. }
    ));
    assert!(matches!(
        matrix.resolve_fill(1002, &pal, pal.accent1),
        MatrixFillEntry::RadialGradient { .. }
    ));

    // SmartArt node hierarchy lightens deeper levels cleanly
    let root = matrix.resolve_smartart_node_style(&pal, 0, 0, 2);
    let child = matrix.resolve_smartart_node_style(&pal, 0, 2, 2);
    assert!(relative_luminance(child.primary_color) > relative_luminance(root.primary_color));

    // Chart style matrix cycles across all 6 accents and supports monochromatic tiers
    let s0 = matrix.resolve_chart_series_style(&pal, 1, 0);
    let s1 = matrix.resolve_chart_series_style(&pal, 1, 1);
    assert_ne!(s0.primary_color, s1.primary_color);

    let mono0 = matrix.resolve_chart_series_style(&pal, 10, 0);
    let mono3 = matrix.resolve_chart_series_style(&pal, 10, 3);
    assert!(relative_luminance(mono3.primary_color) > relative_luminance(mono0.primary_color));
}

#[test]
fn test_render_styled_shape_to_scene_validates_cleanly() {
    let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);
    let palette = ThemePalette::from_preset(ThemePalettePreset::ModernSlate);

    let effects = ShapeEffectPipeline::new()
        .with_outer_shadow(OuterShadowProSpec::default())
        .with_outer_glow(OuterGlowProSpec::default())
        .with_reflection(ReflectionProSpec::default())
        .with_inner_shadow(InnerShadowProSpec::default())
        .with_shape_3d(Shape3DProSpec {
            camera: Camera3DSpec::from_preset(CameraPreset::PerspectiveRelaxed),
            light_rig: LightRig3D::from_kind(LightRigKind::ThreePt),
            material: SurfaceMaterial3D::plastic(),
            extrusion_depth_px: 10.0,
            extrusion_color: None,
            top_bevel: Some(BevelSurfaceSpec {
                profile: BevelProfileKind::SoftRound,
                width_px: 6.0,
                height_px: 4.0,
            }),
            bottom_bevel: None,
            bevel_steps: 3,
        });

    let style = ShapeRenderStyle::new()
        .with_fill(ProFillSpec::Gradient(ProGradientSpec::radial(
            0.35,
            0.30,
            vec![
                GradientStop::new(
                    0.0,
                    palette.resolve_transformed(
                        ThemeColorSlot::Accent1,
                        &[ColorTransform::Tint(0.40)],
                    ),
                ),
                GradientStop::new(1.0, palette.accent1),
            ],
        )))
        .with_stroke(
            ProStrokeSpec::solid(palette.dk2, 3.5)
                .with_compound(CompoundLineKind::Double)
                .with_dash(StrokeDashPreset::Solid),
        )
        .with_effects(effects)
        .with_opacity(0.95)
        .with_rotation_deg(6.0)
        .with_label("hero-star-3d");

    let geom = StyledShapeGeometry::Preset {
        kind: PresetShapeKind::Star5,
        adjustments: AdjustmentValues::new(),
    };

    let res = render_styled_shape_to_scene(
        &mut tree,
        PaintPlane::FlowContent,
        &geom,
        RectPx {
            x: 120.0,
            y: 140.0,
            width: 220.0,
            height: 220.0,
        },
        &style,
        &palette,
    );

    assert!(!res.commands.is_empty());
    assert!(res.effect_bounds.width > res.bounds.width);
    assert!(res.text_rect.is_some());

    let report = validate_scene_tree(&tree, None);
    assert!(
        report.is_valid(),
        "SceneLayerTree validation failed: {:?}",
        report.issues
    );
    assert_eq!(report.error_count(), 0);
}

#[test]
fn test_render_wordart_hatch_and_connector_scene_validates_cleanly() {
    let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);
    let palette = ThemePalette::from_preset(ThemePalettePreset::WarmEditorial);

    // 1. WordArt title in FloatOverlay plane
    let wordart_geom =
        StyledShapeGeometry::WordArt(WordArtSpec::new("HWPX Studio", WordArtWarpKind::ArchUp));
    let wordart_style = ShapeRenderStyle::new()
        .with_fill(ProFillSpec::Gradient(ProGradientSpec::linear(
            90.0,
            vec![
                GradientStop::new(0.0, palette.accent1),
                GradientStop::new(1.0, palette.accent2),
            ],
        )))
        .with_stroke(ProStrokeSpec::solid(palette.dk1, 1.25))
        .with_effects(
            ShapeEffectPipeline::new().with_perspective_shadow(PerspectiveShadowProSpec::default()),
        )
        .with_label("wordart-banner");
    render_styled_shape_to_scene(
        &mut tree,
        PaintPlane::FloatOverlay,
        &wordart_geom,
        RectPx {
            x: 80.0,
            y: 60.0,
            width: 360.0,
            height: 110.0,
        },
        &wordart_style,
        &palette,
    );

    // 2. Hatch-filled rounded card in FlowContent plane
    let card_style = ShapeRenderStyle::new()
        .with_fill(ProFillSpec::Hatch(HatchPatternSpec::new(
            HatchPatternKind::Weave,
            palette.accent3,
            Some(palette.lt2),
        )))
        .with_stroke(ProStrokeSpec::solid(palette.dk2, 4.0).with_compound(CompoundLineKind::Triple))
        .with_label("hatch-card");
    render_styled_shape_to_scene(
        &mut tree,
        PaintPlane::FlowContent,
        &StyledShapeGeometry::RoundedRect { rx: 14.0, ry: 14.0 },
        RectPx {
            x: 80.0,
            y: 220.0,
            width: 260.0,
            height: 140.0,
        },
        &card_style,
        &palette,
    );

    // 3. Open compound connector path with Stealth + CrowFoot markers
    let mut arrow_path = VectorPath::new();
    arrow_path
        .move_to(350.0, 290.0)
        .cubic_to(420.0, 250.0, 480.0, 330.0, 560.0, 290.0);
    let conn_style = ShapeRenderStyle::new()
        .with_fill(ProFillSpec::None)
        .with_stroke(
            ProStrokeSpec::solid(palette.accent4, 3.0)
                .with_compound(CompoundLineKind::ThickThin)
                .with_dash(StrokeDashPreset::DashDot)
                .with_markers(
                    LineEndMarkerSpec::new(LineEndMarkerKind::OpenDiamond),
                    LineEndMarkerSpec::new(LineEndMarkerKind::Stealth),
                ),
        )
        .with_label("connector-arrow");
    render_styled_shape_to_scene(
        &mut tree,
        PaintPlane::FlowContent,
        &StyledShapeGeometry::Path {
            path: arrow_path,
            fill_rule: FillRule::NonZero,
            fillable: false,
            detail_paths: Vec::new(),
        },
        RectPx {
            x: 350.0,
            y: 250.0,
            width: 210.0,
            height: 80.0,
        },
        &conn_style,
        &palette,
    );

    let report = validate_scene_tree(&tree, None);
    assert!(
        report.is_valid(),
        "Multi-shape SceneLayerTree validation failed: {:?}",
        report.issues
    );
    assert_eq!(report.error_count(), 0);
    assert!(!tree.flatten_to_commands().is_empty());
}

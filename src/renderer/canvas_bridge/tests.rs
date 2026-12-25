//! Comprehensive unit tests for `renderer::canvas_bridge` covering batch merging,
//! Wang's formula Bezier flattening, AA feather skirt vertex/index counts, Y-monotone &
//! ear-clipping triangulation with holes, scissor intersection stacks, stencil clip passes,
//! instanced glyph packing, delta atlas dirty-rect uploads, and bit-exact `H2GPU1` wire round-trip.

use super::*;
use crate::paint::commands::{
    BorderLineStyle, FillRule, GradientStop, ImageEffectSpec, LineCap, LineJoin, PaintBrush,
    PaintColor, PaintCommand, SpreadMode, StrokeStyle, TextDecorations, UnderlinePosition,
    UnderlineSpec, UnderlineStyle, VectorPath,
};
use crate::paint::engine::display_list::DisplayList;
use crate::paint::engine::subpixel::SubpixelOrder;
use crate::paint::glyph_atlas::{GlyphAtlas, GlyphAtlasKey};
use crate::paint::resources::ImageResourceId;
use crate::paint::tree::{
    BlendMode, ClipShape, LayerNode, PaintPlane, SceneLayerTree, Transform2D,
};
use crate::renderer::canvas_bridge::batch_compiler::{ClipPopOutcome, ClipPushOutcome};
use crate::renderer::canvas_bridge::binary_wire::{
    H2GPU1_HEADER_SIZE, H2GPU1_MAGIC, SectionKind, WireError, WireFrameView, crc32_ieee,
    decode_frame, encode_frame,
};
use crate::renderer::canvas_bridge::path_tess_gpu::signed_polygon_area;
use crate::units::RectPx;
use std::f32::consts::TAU as TAU_F32;

fn rect_px(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

/// 1. 100 solid rectangles in a `SceneLayerTree` merge into 1 single `SolidTriangles` GPU draw call.
#[test]
fn test_batch_merging_100_rects_single_draw_call() {
    let mut tree = SceneLayerTree::new(0, 800.0, 600.0);
    let mut cmds = Vec::with_capacity(100);
    for i in 0..100 {
        let col = i % 10;
        let row = i / 10;
        cmds.push(PaintCommand::FillRect {
            rect: rect_px(
                f64::from(col) * 70.0 + 10.0,
                f64::from(row) * 50.0 + 10.0,
                60.0,
                40.0,
            ),
            brush: PaintBrush::Solid(PaintColor::rgba(
                ((i * 17) & 0xFF) as u8,
                ((i * 31) & 0xFF) as u8,
                200,
                255,
            )),
        });
    }
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(800.0, 600.0));
    let frame = compiler.compile_scene_tree(&tree);

    assert_eq!(
        frame.batches.len(),
        1,
        "100 solid rects must merge into 1 batch"
    );
    let b = frame.batches[0];
    assert_eq!(b.pipeline, GpuPipelineKind::SolidTriangles);
    assert_eq!(b.primitive_count, 100);
    assert_eq!(b.vertex_count, 400);
    assert_eq!(b.index_count, 600);
    assert_eq!(frame.vertex_count(), 400);
    assert_eq!(frame.index_count(), 600);
    assert_eq!(frame.stats.batch_merge_ratio_milli, 100_000);
    assert!(frame.validate_integrity().is_ok());
}

/// 2. Batches split cleanly when pipeline, blend mode, texture ID, or scissor rect changes.
#[test]
fn test_batch_splits_on_pipeline_blend_texture_and_scissor_changes() {
    let mut tree = SceneLayerTree::new(0, 800.0, 600.0);
    let cmds = vec![
        // Batch 0: Solid Normal
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 100.0, 100.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
        },
        // Overlapping Multiply rect -> must split batch due to blend mode
        PaintCommand::PushOpacity {
            opacity: 0.75,
            blend_mode: BlendMode::Multiply,
            isolated: false,
        },
        PaintCommand::FillRect {
            rect: rect_px(50.0, 50.0, 100.0, 100.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 255, 0)),
        },
        PaintCommand::PopOpacity,
        // Overlapping TexturedQuad with texture_id = 7
        PaintCommand::DrawImage {
            rect: rect_px(60.0, 60.0, 80.0, 80.0),
            resource_id: ImageResourceId(7),
            source_crop: None,
            opacity: 1.0,
            effect: ImageEffectSpec::default(),
        },
        // Overlapping TexturedQuad with texture_id = 8 -> splits on texture_id
        PaintCommand::DrawImage {
            rect: rect_px(70.0, 70.0, 80.0, 80.0),
            resource_id: ImageResourceId(8),
            source_crop: None,
            opacity: 1.0,
            effect: ImageEffectSpec::default(),
        },
        // Clipped solid rect -> splits on scissor_index
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(80.0, 80.0, 40.0, 40.0)),
        },
        PaintCommand::FillRect {
            rect: rect_px(75.0, 75.0, 60.0, 60.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
        },
        PaintCommand::PopClip,
    ];
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler =
        GpuFrameCompiler::new(GpuBridgeConfig::webgpu(800.0, 600.0).with_safe_reordering(false));
    let frame = compiler.compile_scene_tree(&tree);

    assert_eq!(frame.batches.len(), 5);
    assert_eq!(frame.batches[0].pipeline, GpuPipelineKind::SolidTriangles);
    assert_eq!(frame.batches[0].blend_mode, GpuBlendState::Normal);
    assert_eq!(frame.batches[1].blend_mode, GpuBlendState::Multiply);
    assert_eq!(frame.batches[2].pipeline, GpuPipelineKind::TexturedQuads);
    assert_eq!(frame.batches[2].texture_id, 7);
    assert_eq!(frame.batches[3].pipeline, GpuPipelineKind::TexturedQuads);
    assert_eq!(frame.batches[3].texture_id, 8);
    assert_ne!(
        frame.batches[4].scissor_index,
        frame.batches[0].scissor_index
    );
    assert!(frame.validate_integrity().is_ok());
}

/// 3. Wang's formula segment estimation and quadratic/cubic Bezier flattening accuracy.
#[test]
fn test_wang_quad_and_cubic_bezier_flattening_accuracy() {
    // Straight quadratic line requires exactly 1 segment.
    let n_line = wang_quad_segments(
        Vec2::new(0.0, 0.0),
        Vec2::new(50.0, 0.0),
        Vec2::new(100.0, 0.0),
        0.25,
        256,
    );
    assert_eq!(n_line, 1);

    // High-curvature quadratic scales inversely with sqrt(tolerance).
    let p0 = Vec2::new(0.0, 0.0);
    let p1 = Vec2::new(50.0, 120.0);
    let p2 = Vec2::new(100.0, 0.0);
    let n_coarse = wang_quad_segments(p0, p1, p2, 1.0, 256);
    let n_fine = wang_quad_segments(p0, p1, p2, 0.1, 256);
    assert!(
        n_fine > n_coarse,
        "tighter tolerance must increase Wang segments"
    );

    let mut q_pts = vec![p0];
    let emitted = flatten_quad_wang(p0, p1, p2, 0.25, 256, &mut q_pts);
    assert_eq!(q_pts.len(), (emitted as usize) + 1);
    assert_eq!(*q_pts.last().unwrap(), p2);
    // Midpoint at t = 0.5 for symmetric quad lies at (50.0, 60.0).
    let max_y = q_pts.iter().map(|p| p.y).fold(0.0f32, f32::max);
    assert!(
        (max_y - 60.0).abs() <= 0.5,
        "quadratic apex {max_y} should be near 60.0"
    );

    // Cubic S-curve Wang flattening.
    let c0 = Vec2::new(0.0, 0.0);
    let c1 = Vec2::new(20.0, 160.0);
    let c2 = Vec2::new(80.0, -160.0);
    let c3 = Vec2::new(100.0, 0.0);
    let cn_coarse = wang_cubic_segments(c0, c1, c2, c3, 1.0, 256);
    let cn_fine = wang_cubic_segments(c0, c1, c2, c3, 0.1, 256);
    assert!(cn_fine > cn_coarse);

    let mut c_pts = vec![c0];
    let c_emitted = flatten_cubic_wang(c0, c1, c2, c3, 0.2, 256, &mut c_pts);
    assert_eq!(c_pts.len(), (c_emitted as usize) + 1);
    assert_eq!(*c_pts.last().unwrap(), c3);
    assert!(c_pts.iter().all(|p| p.is_finite()));
}

/// 4. AA feather skirt on a filled N-gon emits exact N outer feather vertices and 6*N feather indices.
#[test]
fn test_aa_feather_skirt_fill_vertex_and_index_counts() {
    // Convex pentagon (5 vertices).
    let mut ring = Vec::with_capacity(5);
    for i in 0..5 {
        let ang = (i as f32) * (TAU_F32 / 5.0);
        ring.push(Vec2::new(
            100.0 + 40.0 * ang.cos(),
            100.0 + 40.0 * ang.sin(),
        ));
    }

    let cfg_no_aa = TessConfig::without_aa();
    let mesh_no_aa = tessellate_polygon_fill(&ring, &cfg_no_aa);
    assert_eq!(mesh_no_aa.core_vertex_count, 5);
    assert_eq!(mesh_no_aa.feather_vertex_count, 0);
    assert_eq!(mesh_no_aa.core_index_count, 9); // 3 triangles
    assert_eq!(mesh_no_aa.feather_index_count, 0);

    let cfg_aa = TessConfig {
        enable_aa_feather: true,
        aa_feather_px: 1.0,
        ..TessConfig::default()
    };
    let mesh_aa = tessellate_polygon_fill(&ring, &cfg_aa);
    assert_eq!(mesh_aa.core_vertex_count, 5);
    assert_eq!(
        mesh_aa.feather_vertex_count, 5,
        "5-gon AA skirt must add 5 outer vertices"
    );
    assert_eq!(mesh_aa.core_index_count, 9);
    assert_eq!(
        mesh_aa.feather_index_count, 30,
        "5 edges * 2 tris * 3 indices = 30"
    );
    assert_eq!(mesh_aa.vertices.len(), 10);
    assert_eq!(mesh_aa.indices.len(), 39);

    // Inner ring vertices have alpha_scale == 1.0 & VFLAG_AA_INNER; outer skirt has 0.0 & VFLAG_AA_OUTER.
    for v in &mesh_aa.vertices[0..5] {
        assert!((v.alpha_scale - 1.0).abs() < 1e-6);
        assert_ne!(v.flags & VFLAG_AA_INNER, 0);
    }
    for v in &mesh_aa.vertices[5..10] {
        assert!(v.alpha_scale.abs() < 1e-6);
        assert_ne!(v.flags & VFLAG_AA_OUTER, 0);
    }
}

/// 5. Stroke expansion supports Miter (with miter-limit fallback), Bevel, Round joins, and Butt/Square/Round caps + AA skirt.
#[test]
fn test_aa_feather_skirt_stroke_miter_bevel_round_and_caps() {
    let mut zigzag = VectorPath::new();
    zigzag
        .move_to(20.0, 80.0)
        .line_to(100.0, 20.0)
        .line_to(180.0, 80.0);

    let cfg = TessConfig::default();

    for join in [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round] {
        for cap in [LineCap::Butt, LineCap::Square, LineCap::Round] {
            let style = StrokeStyle {
                width: 8.0,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap,
                join,
                miter_limit: 4.0,
            };
            let mesh = tessellate_path_stroke(&zigzag, &style, &Transform2D::identity(), &cfg);
            assert!(
                !mesh.is_empty(),
                "stroke {join:?}/{cap:?} should produce geometry"
            );
            assert!(
                mesh.feather_vertex_count > 0 && mesh.feather_index_count > 0,
                "stroke {join:?}/{cap:?} must include AA feather skirt"
            );
            assert_eq!(
                mesh.feather_index_count,
                mesh.feather_vertex_count * 6,
                "closed stroke perimeter feather skirt must emit 6 indices per outer vertex"
            );
            for &idx in &mesh.indices {
                assert!((idx as usize) < mesh.vertices.len());
            }
            for v in &mesh.vertices {
                assert!(v.pos.is_finite());
            }
        }
    }

    // Round join must emit strictly more vertices than Bevel join on the same acute corner.
    let bevel_mesh = tessellate_path_stroke(
        &zigzag,
        &StrokeStyle {
            width: 10.0,
            join: LineJoin::Bevel,
            ..StrokeStyle::solid(10.0)
        },
        &Transform2D::identity(),
        &cfg,
    );
    let round_mesh = tessellate_path_stroke(
        &zigzag,
        &StrokeStyle {
            width: 10.0,
            join: LineJoin::Round,
            ..StrokeStyle::solid(10.0)
        },
        &Transform2D::identity(),
        &cfg,
    );
    assert!(round_mesh.core_vertex_count > bevel_mesh.core_vertex_count);
}

/// 6. Concave ear-clipping (L-shape & star) and Y-monotone (128-gon circle) conserve exact polygon area.
#[test]
fn test_polygon_triangulation_concave_ear_clip_and_monotone() {
    let cfg = TessConfig::without_aa();

    // Non-monotone concave U-shape: outer 100x100 minus inner 40x60 notch = 10000 - 2400 = 7600.
    let u_shape = vec![
        Vec2::new(0.0, 0.0),
        Vec2::new(30.0, 0.0),
        Vec2::new(30.0, 60.0),
        Vec2::new(70.0, 60.0),
        Vec2::new(70.0, 0.0),
        Vec2::new(100.0, 0.0),
        Vec2::new(100.0, 100.0),
        Vec2::new(0.0, 100.0),
    ];
    let u_mesh = tessellate_polygon_fill(&u_shape, &cfg);
    assert_eq!(u_mesh.triangle_count(), u_shape.len() - 2);
    let u_area = u_mesh.core_triangle_area();
    assert!(
        (u_area - 7600.0).abs() < 1e-2,
        "U-shape triangulated area {u_area} must equal 7600.0"
    );

    // 128-vertex circle exercises the O(n) Y-monotone triangulator path.
    let mut circle = Vec::with_capacity(128);
    let radius = 50.0f32;
    for i in 0..128 {
        let ang = (i as f32) * (TAU_F32 / 128.0);
        circle.push(Vec2::new(
            100.0 + radius * ang.cos(),
            100.0 + radius * ang.sin(),
        ));
    }
    let expected_circle_area = signed_polygon_area(&circle).abs();
    let c_mesh = tessellate_polygon_fill(&circle, &cfg);
    assert_eq!(c_mesh.triangle_count(), 126);
    let c_area = c_mesh.core_triangle_area();
    assert!(
        (c_area - expected_circle_area).abs() < 1e-1,
        "128-gon Y-monotone area {c_area} must match analytical {expected_circle_area}"
    );
}

/// 7. Polygon with inner cutout hole (donut) bridges cleanly and conserves `outer - hole` area.
#[test]
fn test_polygon_triangulation_with_hole_bridge_area_conservation() {
    // 100x100 outer square minus 40x40 inner square hole = 10000 - 1600 = 8400.
    let mut donut = VectorPath::new();
    donut
        .move_to(0.0, 0.0)
        .line_to(100.0, 0.0)
        .line_to(100.0, 100.0)
        .line_to(0.0, 100.0)
        .close()
        .move_to(30.0, 30.0)
        .line_to(30.0, 70.0)
        .line_to(70.0, 70.0)
        .line_to(70.0, 30.0)
        .close();

    let cfg = TessConfig::without_aa();
    for rule in [FillRule::EvenOdd, FillRule::NonZero] {
        let mesh = tessellate_path_fill(&donut, rule, &Transform2D::identity(), &cfg);
        let area = mesh.core_triangle_area();
        assert!(
            (area - 8400.0).abs() < 1e-1,
            "donut area under {rule:?} was {area}, expected 8400.0"
        );
    }
}

/// 8. Scissor intersection stack handles nested axis-aligned clips, clamping, pop restore, and disjoint empty clips.
#[test]
fn test_scissor_intersection_stack_nested_clamped_and_disjoint() {
    let mut stack = ScissorClipStack::new(800, 600);
    assert_eq!(stack.current_scissor(), ClipScissor::new(0, 0, 800, 600));
    assert_eq!(stack.stencil_depth(), 0);

    // Push 1: [50..450, 40..340]
    let out1 = stack.push_clip(
        &ClipShape::Rect(rect_px(50.0, 40.0, 400.0, 300.0)),
        &Transform2D::identity(),
        true,
    );
    assert!(matches!(out1, ClipPushOutcome::ScissorOnly(_)));
    assert_eq!(stack.current_scissor(), ClipScissor::new(50, 40, 400, 300));

    // Push 2: [200..900, 100..250] -> intersects to [200..450, 100..250] = (200, 100, 250, 150)
    let out2 = stack.push_clip(
        &ClipShape::Rect(rect_px(200.0, 100.0, 700.0, 150.0)),
        &Transform2D::identity(),
        true,
    );
    assert!(matches!(out2, ClipPushOutcome::ScissorOnly(_)));
    assert_eq!(
        stack.current_scissor(),
        ClipScissor::new(200, 100, 250, 150)
    );

    // Push 3: Disjoint [0..100, 0..50] -> empty scissor!
    let out3 = stack.push_clip(
        &ClipShape::Rect(rect_px(0.0, 0.0, 100.0, 50.0)),
        &Transform2D::identity(),
        true,
    );
    assert!(matches!(out3, ClipPushOutcome::ScissorOnly(s) if s.is_empty()));
    assert!(stack.is_empty_clip());

    // Pop back through all levels verifying exact restoration.
    assert!(matches!(
        stack.pop_clip(),
        Some(ClipPopOutcome::ScissorRestored(s)) if s == ClipScissor::new(200, 100, 250, 150)
    ));
    assert!(matches!(
        stack.pop_clip(),
        Some(ClipPopOutcome::ScissorRestored(s)) if s == ClipScissor::new(50, 40, 400, 300)
    ));
    assert!(matches!(
        stack.pop_clip(),
        Some(ClipPopOutcome::ScissorRestored(s)) if s == ClipScissor::new(0, 0, 800, 600)
    ));
    assert_eq!(stack.depth(), 0);
}

/// 9. Rotated rect clips and rounded-rect / path clips emit `StencilClipFill` write, `TestEqual` draw, and `ClearStencil` pop batches.
#[test]
fn test_rotated_and_path_clips_emit_stencil_clip_fill_passes() {
    let mut tree = SceneLayerTree::new(0, 600.0, 600.0);
    let cmds = vec![
        PaintCommand::Save,
        PaintCommand::ConcatTransform(Transform2D::rotate_around(0.5, 200.0, 200.0)),
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(100.0, 100.0, 200.0, 200.0)),
        },
        PaintCommand::FillRect {
            rect: rect_px(80.0, 80.0, 240.0, 240.0),
            brush: PaintBrush::Solid(PaintColor::rgb(20, 160, 240)),
        },
        PaintCommand::PopClip,
        PaintCommand::Restore,
        // Rounded rect clip also triggers stencil pass.
        PaintCommand::PushClip {
            shape: ClipShape::RoundedRect {
                rect: rect_px(320.0, 100.0, 160.0, 120.0),
                rx: 20.0,
                ry: 20.0,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(320.0, 100.0, 160.0, 120.0),
            brush: PaintBrush::Solid(PaintColor::rgb(240, 80, 40)),
        },
        PaintCommand::PopClip,
    ];
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(600.0, 600.0));
    let frame = compiler.compile_scene_tree(&tree);

    // 2 stencil pushes (2 write + 2 clear = 4 StencilClipFill passes) + 2 shaded SolidTriangles draws.
    assert_eq!(frame.stats.stencil_pass_count, 4);
    assert_eq!(frame.batches.len(), 6);
    assert_eq!(frame.batches[0].pipeline, GpuPipelineKind::StencilClipFill);
    assert_eq!(frame.batches[0].stencil_mode, StencilOpMode::WriteNonZero);
    assert_eq!(frame.batches[0].stencil_ref, 1);
    assert_eq!(frame.batches[1].pipeline, GpuPipelineKind::SolidTriangles);
    assert_eq!(frame.batches[1].stencil_mode, StencilOpMode::TestEqual);
    assert_eq!(frame.batches[1].stencil_ref, 1);
    assert_eq!(frame.batches[2].pipeline, GpuPipelineKind::StencilClipFill);
    assert_eq!(frame.batches[2].stencil_mode, StencilOpMode::ClearStencil);
    assert_eq!(frame.batches[2].stencil_ref, 0);
    assert!(frame.validate_integrity().is_ok());
}

/// 10. Instanced glyph packing produces exact 10-float layout, quarter-pixel snapping, and normalized atlas UVs.
#[test]
fn test_instanced_glyph_packing_and_subpixel_snapping() {
    let mut atlas = GlyphAtlas::new(512, 512);
    let mut tracker = DeltaAtlasTracker::new();
    let mut uploads = AtlasUploadQueue::new(512, 512, atlas.generation());
    let mut batcher = GlyphBatcher::new();

    let key = GlyphAtlasKey::new(3, 0xAC00, 64, 2, 0, GlyphAtlasKey::FLAG_SYNTH_BOLD);
    let bitmap = vec![200u8; 16 * 18];
    let entry = atlas.insert(key, 16, 18, 2, -14, &bitmap).unwrap();

    let req = PlacedGlyphRequest::new(
        key,
        100.48, // snaps to 100.50 (subpixel bin 2)
        200.3,  // + (-14) = 186.3 -> snaps to 186.0
        PaintColor::rgba(10, 20, 30, 255),
        1.0,
        GlyphSubpixelMode::LcdRgb,
    );

    assert!(batcher.queue_entry(&atlas, &mut tracker, &mut uploads, key, entry, &req));

    let mut frame = CompiledGpuFrame::new(0, 1, 800.0, 600.0, 1.0, 512, 512);
    frame.scissors.push(ClipScissor::full(800, 600));
    let batches =
        batcher.flush_into_frame(&mut frame, 0, GpuBlendState::Normal, StencilOpMode::None, 0);

    assert_eq!(batches, 1);
    assert_eq!(frame.glyph_instances.len(), GLYPH_INSTANCE_STRIDE_FLOATS);
    assert_eq!(frame.batches[0].pipeline, GpuPipelineKind::SdfGlyphQuads);
    assert_eq!(frame.batches[0].instance_count, 1);

    let unpacked = GlyphInstance::unpack_from(&frame.glyph_instances, 0).unwrap();
    assert!(
        (unpacked.x - 102.5).abs() < 1e-5,
        "100.48 + bearing_x 2 -> 102.50"
    );
    assert!(
        (unpacked.y - 186.0).abs() < 1e-5,
        "200.3 + bearing_y -14 -> 186.0"
    );
    assert!((unpacked.w - 16.0).abs() < 1e-5);
    assert!((unpacked.h - 18.0).abs() < 1e-5);
    assert!((unpacked.u0 - f32::from(entry.x) / 512.0).abs() < 1e-6);
    assert!((unpacked.v0 - f32::from(entry.y) / 512.0).abs() < 1e-6);
    assert!((unpacked.u1 - f32::from(entry.x + 16) / 512.0).abs() < 1e-6);
    assert!((unpacked.v1 - f32::from(entry.y + 18) / 512.0).abs() < 1e-6);
    assert_eq!(unpacked.rgba, pack_rgba_u32(10, 20, 30, 255));
    let (mode, sx, sy, flags) = unpacked.decoded_subpixel_mode();
    assert_eq!(mode, GlyphSubpixelMode::LcdRgb);
    assert_eq!(sx, 2);
    assert_eq!(sy, 0);
    assert_eq!(flags, GlyphAtlasKey::FLAG_SYNTH_BOLD);
}

/// 11. Delta atlas tracker emits dirty rects on frame 1, ZERO uploads on frame 2, and coalesces adjacent rects.
#[test]
fn test_delta_atlas_dirty_rect_upload_zero_stall_and_coalescing() {
    let mut atlas = GlyphAtlas::new(512, 512);
    let mut compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(800.0, 600.0));

    let make_text_tree = |rev: u64, text: &str| {
        let mut t = SceneLayerTree::new(0, 800.0, 600.0);
        t.revision = rev;
        t.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawText {
                x: 40.0,
                y: 80.0,
                text: text.to_string(),
                font_family: "NanumGothic".to_string(),
                font_resource_id: None,
                font_size_px: 16.0,
                bold: false,
                italic: false,
                color: PaintColor::BLACK,
                width_px: 0.0,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            },
        );
        t
    };

    // Frame 1: fresh glyphs -> must emit dirty rect uploads.
    let f1 = compiler.compile_scene_tree_with_atlas(&make_text_tree(1, "한글GPU"), &mut atlas);
    assert!(f1.glyph_instance_count() == 5);
    assert!(
        !f1.atlas_uploads.is_empty(),
        "frame 1 must emit atlas dirty-rect uploads"
    );
    assert!(f1.atlas_uploads.total_upload_bytes() > 0);
    assert!(f1.validate_integrity().is_ok());

    // Frame 2: identical text at identical subpixel positions -> ZERO dirty rects (zero GPU stall)!
    atlas.next_generation();
    let f2 = compiler.compile_scene_tree_with_atlas(&make_text_tree(2, "한글GPU"), &mut atlas);
    assert_eq!(f2.glyph_instance_count(), 5);
    assert!(
        f2.atlas_uploads.is_empty(),
        "frame 2 with cached glyphs must emit 0 dirty rects"
    );
    assert_eq!(f2.atlas_uploads.total_upload_bytes(), 0);

    // Frame 3: add one new glyph '!' -> only delta uploaded.
    atlas.next_generation();
    let f3 = compiler.compile_scene_tree_with_atlas(&make_text_tree(3, "한글GPU!"), &mut atlas);
    assert_eq!(f3.glyph_instance_count(), 6);
    assert!(
        !f3.atlas_uploads.is_empty(),
        "frame 3 with newly added glyph must emit delta upload"
    );
    assert!(f3.atlas_uploads.total_upload_bytes() < f1.atlas_uploads.total_upload_bytes());
}

/// 12. Bit-exact `H2GPU1` binary wire encode/decode round-trip across all 6 GPU pipelines & atlas uploads.
#[test]
fn test_h2gpu1_binary_wire_bit_exact_roundtrip_multi_pipeline() {
    let mut tree = SceneLayerTree::new(3, 800.0, 600.0);
    tree.revision = 42;
    let cmds = vec![
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 800.0, 600.0),
            brush: PaintBrush::Solid(PaintColor::WHITE),
        },
        PaintCommand::FillRect {
            rect: rect_px(20.0, 20.0, 200.0, 80.0),
            brush: PaintBrush::LinearGradient {
                x0: 20.0,
                y0: 20.0,
                x1: 220.0,
                y1: 100.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb(255, 64, 0)),
                    GradientStop::new(1.0, PaintColor::rgb(0, 128, 255)),
                ],
                spread: SpreadMode::Pad,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(260.0, 20.0, 140.0, 140.0),
            brush: PaintBrush::RadialGradient {
                cx: 330.0,
                cy: 90.0,
                r: 70.0,
                fx: 310.0,
                fy: 75.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb(255, 255, 255)),
                    GradientStop::new(1.0, PaintColor::rgba(10, 30, 90, 220)),
                ],
                spread: SpreadMode::Reflect,
            },
        },
        PaintCommand::DrawImage {
            rect: rect_px(440.0, 20.0, 120.0, 90.0),
            resource_id: ImageResourceId(99),
            source_crop: Some(rect_px(0.1, 0.1, 0.8, 0.8)),
            opacity: 0.9,
            effect: ImageEffectSpec::default(),
        },
        PaintCommand::PushClip {
            shape: ClipShape::RoundedRect {
                rect: rect_px(40.0, 180.0, 300.0, 100.0),
                rx: 12.0,
                ry: 12.0,
            },
        },
        PaintCommand::DrawText {
            x: 60.0,
            y: 240.0,
            text: "H2GPU1 Wire".to_string(),
            font_family: "Pretendard".to_string(),
            font_resource_id: None,
            font_size_px: 18.0,
            bold: true,
            italic: false,
            color: PaintColor::rgba(15, 25, 45, 255),
            width_px: 180.0,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations {
                underline: Some(UnderlineSpec {
                    style: UnderlineStyle::Wave,
                    color: Some(PaintColor::rgb(220, 30, 30)),
                    position: UnderlinePosition::Bottom,
                }),
                ..TextDecorations::default()
            }),
            source_id: None,
            editor_only: false,
        },
        PaintCommand::PopClip,
    ];
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler = GpuFrameCompiler::new(
        GpuBridgeConfig::webgpu(800.0, 600.0).with_subpixel_order(SubpixelOrder::Rgb),
    );
    let original = compiler.compile_scene_tree(&tree);
    assert!(original.validate_integrity().is_ok());

    let wire = encode_frame(&original);
    assert!(wire.len() >= H2GPU1_HEADER_SIZE);
    assert_eq!(&wire[0..6], &H2GPU1_MAGIC);
    assert!(
        wire.len().is_multiple_of(4),
        "wire buffer must be 4-byte aligned"
    );

    // Verify zero-copy section view alignment.
    let view = WireFrameView::parse(&wire).expect("valid H2GPU1 wire");
    assert_eq!(view.header().page_index, 3);
    assert_eq!(view.header().revision, 42);
    for s in view.sections() {
        assert!(
            s.byte_offset.is_multiple_of(4),
            "section {:?} must be 4-byte aligned",
            s.kind
        );
    }
    assert_eq!(view.vertex_bytes().len(), original.vertices.len() * 4);
    assert_eq!(
        view.glyph_instance_bytes().len(),
        original.glyph_instances.len() * 4
    );

    let decoded = decode_frame(&wire).expect("decode H2GPU1");
    assert!(decoded.validate_integrity().is_ok());
    assert!(
        original.bit_exact_eq(&decoded),
        "decoded frame must match original bit-for-bit"
    );
}

/// 13. Varint delta index compression achieves >2× savings on quad meshes, and wire decoder catches corruption.
#[test]
fn test_h2gpu1_varint_index_compression_and_corruption_detection() {
    // Check IEEE CRC-32 standard test vector.
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

    let mut tree = SceneLayerTree::new(0, 1000.0, 1000.0);
    let mut cmds = Vec::with_capacity(200);
    for i in 0..200 {
        cmds.push(PaintCommand::FillRect {
            rect: rect_px(
                f64::from(i % 20) * 40.0,
                f64::from(i / 20) * 40.0,
                30.0,
                30.0,
            ),
            brush: PaintBrush::Solid(PaintColor::rgb(40, 80, 120)),
        });
    }
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(1000.0, 1000.0));
    let frame = compiler.compile_scene_tree(&tree);
    let wire = encode_frame(&frame);
    let view = WireFrameView::parse(&wire).unwrap();

    // 200 quads = 1200 u32 indices (4800 raw bytes) -> ~1200 bytes delta-varint (~4.0x ratio).
    let idx_sec = view.section(SectionKind::IndicesVarintDelta).unwrap();
    assert_eq!(idx_sec.element_count, 1200);
    assert!(
        view.index_compression_ratio() > 3.0,
        "expected >3.0x index compression, got {:.2}x",
        view.index_compression_ratio()
    );

    // Corrupt a payload byte -> must fail CRC-32 checksum.
    let mut corrupted = wire.clone();
    let mid = corrupted.len() / 2;
    corrupted[mid] ^= 0x01;
    assert!(matches!(
        decode_frame(&corrupted),
        Err(WireError::ChecksumMismatch { .. })
    ));

    // Corrupt magic bytes -> must fail InvalidMagic.
    let mut bad_magic = wire.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_frame(&bad_magic),
        Err(WireError::InvalidMagic(_))
    ));

    // Truncated buffer -> must fail Truncated.
    assert!(matches!(
        decode_frame(&wire[..16]),
        Err(WireError::Truncated { .. })
    ));
}

/// 14. Linear, radial, conical, and square gradients compile cleanly and deduplicate identical uniforms.
#[test]
fn test_gradient_linear_radial_conical_square_uniform_dedup() {
    let stops = vec![
        GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
        GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
    ];
    let shared_linear = PaintBrush::LinearGradient {
        x0: 0.0,
        y0: 0.0,
        x1: 200.0,
        y1: 0.0,
        stops: stops.clone(),
        spread: SpreadMode::Pad,
    };

    let mut tree = SceneLayerTree::new(0, 800.0, 600.0);
    let cmds = vec![
        // Two rects sharing the exact same linear gradient -> 1 uniform, merged into 1 batch!
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 80.0, 40.0),
            brush: shared_linear.clone(),
        },
        PaintCommand::FillRect {
            rect: rect_px(100.0, 10.0, 80.0, 40.0),
            brush: shared_linear,
        },
        PaintCommand::FillRect {
            rect: rect_px(220.0, 10.0, 100.0, 100.0),
            brush: PaintBrush::RadialGradient {
                cx: 270.0,
                cy: 60.0,
                r: 50.0,
                fx: 270.0,
                fy: 60.0,
                stops: stops.clone(),
                spread: SpreadMode::Repeat,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(350.0, 10.0, 100.0, 100.0),
            brush: PaintBrush::ConicalGradient {
                cx: 400.0,
                cy: 60.0,
                start_angle: 0.0,
                stops: stops.clone(),
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(480.0, 10.0, 100.0, 100.0),
            brush: PaintBrush::SquareGradient {
                rect: rect_px(480.0, 10.0, 100.0, 100.0),
                stops,
            },
        },
    ];
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(800.0, 600.0));
    let frame = compiler.compile_scene_tree(&tree);

    assert_eq!(
        frame.gradient_uniforms.len(),
        2,
        "identical linear gradients must deduplicate"
    );
    assert_eq!(frame.gradient_stops.len(), 4);
    assert_eq!(
        frame.batches[0].pipeline,
        GpuPipelineKind::LinearGradientQuads
    );
    assert_eq!(frame.batches[0].primitive_count, 2);
    assert_eq!(
        frame.batches[1].pipeline,
        GpuPipelineKind::RadialGradientQuads
    );
    assert_eq!(frame.batches[2].pipeline, GpuPipelineKind::SolidTriangles);
    assert!(frame.validate_integrity().is_ok());
}

/// 15. Hancom 18-style border strokes (Dash, DoubleSlim, SlimThickSlim, Wave, DoubleWave, Thick3D) compile cleanly.
#[test]
fn test_hancom_border_styles_stroke_plan_compilation() {
    let styles = [
        BorderLineStyle::Solid,
        BorderLineStyle::Dash,
        BorderLineStyle::Dot,
        BorderLineStyle::DoubleSlim,
        BorderLineStyle::SlimThickSlim,
        BorderLineStyle::Wave,
        BorderLineStyle::DoubleWave,
        BorderLineStyle::Thick3D,
    ];

    let mut tree = SceneLayerTree::new(0, 600.0, 400.0);
    let mut cmds = Vec::new();
    for (idx, &style) in styles.iter().enumerate() {
        let y = 30.0 + (idx as f64) * 40.0;
        cmds.push(PaintCommand::StrokeLine {
            x1: 20.0,
            y1: y,
            x2: 500.0,
            y2: y,
            stroke: StrokeStyle::solid(3.0),
            color: PaintColor::rgb(30, 50, 80),
            border_style: style,
        });
    }
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(600.0, 400.0));
    let frame = compiler.compile_scene_tree(&tree);

    // All border passes share SolidTriangles + Normal blend + viewport scissor -> merged into 1 draw call!
    assert_eq!(frame.batches.len(), 1);
    assert_eq!(frame.batches[0].pipeline, GpuPipelineKind::SolidTriangles);
    assert!(frame.vertex_count() > 100);
    assert!(frame.index_count() > 200);
    assert!(frame.validate_integrity().is_ok());
}

/// 16. Interop with `paint::engine::DisplayList` compiles visible viewport items and frustum-culls offscreen geometry.
#[test]
fn test_display_list_interop_and_viewport_frustum_culling() {
    let mut tree = SceneLayerTree::new(2, 800.0, 600.0);
    tree.revision = 9;
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![
            // Inside viewport
            PaintCommand::FillRect {
                rect: rect_px(50.0, 50.0, 100.0, 100.0),
                brush: PaintBrush::Solid(PaintColor::rgb(10, 200, 10)),
            },
            // Completely outside viewport [0..800, 0..600]
            PaintCommand::FillRect {
                rect: rect_px(1500.0, 1500.0, 100.0, 100.0),
                brush: PaintBrush::Solid(PaintColor::rgb(200, 10, 10)),
            },
        ]),
    );

    let dl = DisplayList::compile(&tree);
    let mut atlas = GlyphAtlas::new(256, 256);
    let mut compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(800.0, 600.0));
    let frame = compiler.compile_display_list(&dl, None, &mut atlas);

    assert_eq!(frame.page_index, 2);
    assert_eq!(frame.revision, 9);
    assert_eq!(frame.batches.len(), 1);
    assert_eq!(frame.batches[0].primitive_count, 1);
    assert_eq!(frame.stats.culled_command_count, 1);
    assert!(frame.validate_integrity().is_ok());
}

/// 17. High-alpha RGBA `u32` values producing IEEE-754 NaN bit patterns survive vertex packing & `H2GPU1` wire round-trip bit-exact.
#[test]
fn test_vertex_rgba_bit_packing_preserves_ieee_nan_alpha_patterns() {
    let edge_colors: [u32; 6] = [
        pack_rgba_u32(255, 255, 255, 255), // 0xFFFF_FFFF (quiet NaN bit pattern)
        pack_rgba_u32(1, 0, 128, 255),     // 0xFF80_0001 (signaling NaN bit pattern!)
        pack_rgba_u32(0, 0, 128, 127),     // 0x7F80_0000 (+Inf bit pattern)
        pack_rgba_u32(0, 0, 128, 255),     // 0xFF80_0000 (-Inf bit pattern)
        pack_rgba_u32(0, 0, 0, 0),         // 0x0000_0000 (+0.0)
        pack_rgba_u32(0, 0, 0, 128),       // 0x8000_0000 (-0.0)
    ];

    for &rgba in &edge_colors {
        let bits = rgba_u32_to_f32_bits(rgba);
        assert_eq!(f32_bits_to_rgba_u32(bits), rgba);
    }

    let mut frame = CompiledGpuFrame::new(0, 7, 100.0, 100.0, 1.0, 256, 256);
    for (i, &rgba) in edge_colors.iter().enumerate() {
        frame.vertices.extend_from_slice(&[
            i as f32,
            0.0,
            0.0,
            0.0,
            rgba_u32_to_f32_bits(rgba),
            pack_vertex_flags(VFLAG_AA_OUTER | VFLAG_PREMULTIPLIED),
        ]);
    }
    frame.indices.extend_from_slice(&[0, 1, 2, 3, 4, 5]);
    frame.recompute_stats(0);

    let wire = encode_frame(&frame);
    let decoded = decode_frame(&wire).unwrap();
    assert!(frame.bit_exact_eq(&decoded));
    for (i, &expected_rgba) in edge_colors.iter().enumerate() {
        let got = f32_bits_to_rgba_u32(decoded.vertices[i * VERTEX_STRIDE_FLOATS + 4]);
        assert_eq!(got, expected_rgba, "edge color {i} bit pattern drifted");
    }
}

/// 18. `FrameMemoryStats` reports exact GPU byte footprints and `validate_integrity` catches out-of-bounds corruption.
#[test]
fn test_frame_memory_stats_and_integrity_validation() {
    let mut tree = SceneLayerTree::new(0, 400.0, 300.0);
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 50.0, 50.0),
            brush: PaintBrush::Solid(PaintColor::rgb(120, 130, 140)),
        },
    );

    let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(400.0, 300.0));
    let mut frame = compiler.compile_scene_tree(&tree);

    assert_eq!(frame.stats.vertex_count, 4);
    assert_eq!(frame.stats.index_count, 6);
    assert_eq!(frame.stats.vertex_bytes, 4 * VERTEX_STRIDE_BYTES);
    assert_eq!(frame.stats.index_bytes, 6 * 4);
    assert_eq!(
        frame.stats.total_gpu_bytes,
        frame.stats.vertex_bytes + frame.stats.index_bytes
    );
    assert!(frame.validate_integrity().is_ok());

    // Introduce an out-of-bounds index -> validate_integrity must catch it.
    frame.indices[0] = 999;
    assert!(matches!(
        frame.validate_integrity(),
        Err(GpuFrameValidationError::IndexVertexOutOfBounds {
            index_pos: 0,
            vertex_index: 999,
            total_vertices: 4
        })
    ));

    // Introduce misaligned vertex buffer -> validate_integrity must catch it.
    frame.indices[0] = 0;
    frame.vertices.push(0.0);
    assert!(matches!(
        frame.validate_integrity(),
        Err(GpuFrameValidationError::MisalignedVertexBuffer(_))
    ));
}

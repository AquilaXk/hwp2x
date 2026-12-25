use crate::paint::HatchStyle;
use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, OverlineSpec, PaintBrush,
    PaintColor, PaintCommand, PathVerb, RotatedText, RubyAlign, RubyPosition, RubyRun, SpreadMode,
    StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition, TextDecorations,
    TextOutlineStyle, TextShadow, TextShadowKind, UnderlinePosition, UnderlineSpec, UnderlineStyle,
    VectorPath,
};
use crate::paint::engine::{
    DL_FLAG_HAS_BOUNDS, DL_FLAG_STATE_OP, DisplayList, DlHeader, DlOpcode, LCD_FIR_WEIGHTS_5TAP,
    NodePath, PageSize, PreviewConfig, PreviewLayout, PreviewMode, ScenePatchOp, SpreadSlotSide,
    SubpixelRasterConfig, SubpixelSurface, ZoomMode, apply_scene_patch, blend_subpixel_rgb,
    diff_scene_trees, filter_subpixel_row, hash_scene_tree, linear_to_srgb,
    rasterize_path_subpixel, srgb_to_linear,
};
use crate::paint::rect_px;
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::text_source::TextSourceId;
use crate::paint::tree::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintPlane, SceneLayerTree, SemanticRole,
    Transform2D,
};

fn solid_rect_cmd(x: f64, y: f64, w: f64, h: f64, color: PaintColor) -> PaintCommand {
    PaintCommand::FillRect {
        rect: rect_px(x, y, w, h),
        brush: PaintBrush::Solid(color),
    }
}

fn rich_text_cmd(x: f64, y: f64, text: &str) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.to_string(),
        font_family: "함초롬바탕".to_string(),
        font_resource_id: Some(FontResourceId(7)),
        font_size_px: 13.5,
        bold: true,
        italic: false,
        color: PaintColor::rgba(20, 30, 40, 255),
        width_px: 142.25,
        ratio_percent: 100,
        spacing_percent: -5,
        decorations: Box::new(TextDecorations {
            underline: Some(UnderlineSpec {
                style: UnderlineStyle::Wave,
                color: Some(PaintColor::rgb(200, 10, 20)),
                position: UnderlinePosition::Bottom,
            }),
            strikeout: Some(StrikeoutSpec {
                style: StrikeoutStyle::Double,
                color: None,
            }),
            overline: Some(OverlineSpec {
                style: UnderlineStyle::Single,
                color: Some(PaintColor::rgb(0, 128, 255)),
            }),
            sym_marks: vec![SymMarkPosition {
                x: x + 6.0,
                y: y - 14.0,
                kind: SymMarkKind::DotAbove,
                size_px: 3.0,
                color: Some(PaintColor::BLACK),
            }],
            outline: TextOutlineStyle::Solid,
            outline_color: Some(PaintColor::rgb(80, 80, 80)),
            shadow: Some(TextShadow {
                kind: TextShadowKind::Drop,
                offset_x_px: 1.5,
                offset_y_px: 2.0,
                color: PaintColor::rgba(0, 0, 0, 96),
            }),
            emboss: EmbossMode::Emboss,
            rotated: Some(RotatedText {
                angle_deg: 15.0,
                pivot_x: x,
                pivot_y: y,
            }),
            ruby: Some(RubyRun {
                main_text: "大韓".to_string(),
                sub_text: "대한".to_string(),
                position: RubyPosition::Top,
                align: RubyAlign::Distribute,
                sub_font_size_px: 6.5,
                sub_x: x,
                sub_y: y - 12.0,
                sub_width_px: 28.0,
            }),
            shade_color: Some(PaintColor::rgba(255, 255, 180, 200)),
        }),
        source_id: Some(TextSourceId(42)),
        editor_only: false,
    }
}

// ============================================================================
// 1. DisplayList Compiler, Frustum Culling & Lossless Decompiler Tests
// ============================================================================

#[test]
fn display_list_header_is_compact_24_bytes() {
    assert_eq!(std::mem::size_of::<DlHeader>(), 24);
    assert_eq!(std::mem::align_of::<DlHeader>(), 4);
}

#[test]
fn display_list_lossless_roundtrip_all_21_paint_commands() {
    let mut tree = SceneLayerTree::new(2, 800.0, 1100.0);
    tree.revision = 9;

    let sample_path = VectorPath::from_verbs(vec![
        PathVerb::MoveTo { x: 10.125, y: 20.5 },
        PathVerb::LineTo { x: 80.75, y: 20.5 },
        PathVerb::QuadTo {
            x1: 95.0,
            y1: 40.0,
            x: 80.75,
            y: 75.25,
        },
        PathVerb::CubicTo {
            x1: 60.0,
            y1: 90.0,
            x2: 30.0,
            y2: 90.0,
            x: 10.125,
            y: 75.25,
        },
        PathVerb::Close,
    ]);

    let stops = vec![
        GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
        GradientStop::new(0.5, PaintColor::rgba(0, 255, 0, 180)),
        GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
    ];

    let all_brushes = vec![
        PaintBrush::Solid(PaintColor::rgba(12, 34, 56, 200)),
        PaintBrush::LinearGradient {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 50.0,
            stops: stops.clone(),
            spread: SpreadMode::Reflect,
        },
        PaintBrush::RadialGradient {
            cx: 50.0,
            cy: 50.0,
            r: 40.0,
            fx: 45.0,
            fy: 45.0,
            stops: stops.clone(),
            spread: SpreadMode::Repeat,
        },
        PaintBrush::ConicalGradient {
            cx: 50.0,
            cy: 50.0,
            start_angle: 0.75,
            stops: stops.clone(),
        },
        PaintBrush::SquareGradient {
            rect: rect_px(10.0, 10.0, 80.0, 80.0),
            stops,
        },
        PaintBrush::HatchPattern {
            kind: HatchStyle::CrossDiagonal,
            fg: PaintColor::BLACK,
            bg: Some(PaintColor::WHITE),
            spacing_pt: 6.0,
            line_width_pt: 0.75,
        },
        PaintBrush::ImagePattern {
            resource_id: ImageResourceId(3),
            mode: ImageFillMode::Zoom,
            opacity: 0.85,
            transform: Transform2D::translate(5.0, 7.0),
        },
    ];

    let stroke = StrokeStyle {
        width: 2.25,
        dash_array: vec![4.0, 2.0, 1.0, 2.0],
        dash_offset: 0.5,
        cap: LineCap::Round,
        join: LineJoin::Bevel,
        miter_limit: 6.5,
    };

    let mut cmds = Vec::new();
    for (i, brush) in all_brushes.into_iter().enumerate() {
        cmds.push(PaintCommand::FillRect {
            rect: rect_px(10.0 + i as f64 * 20.0, 10.0, 18.0, 18.0),
            brush,
        });
    }
    cmds.push(PaintCommand::StrokeRect {
        rect: rect_px(30.0, 40.0, 120.5, 60.25),
        stroke: stroke.clone(),
        color: PaintColor::rgb(10, 20, 30),
    });
    cmds.push(PaintCommand::StrokeLine {
        x1: 12.345_678_9,
        y1: 23.456_789_1,
        x2: 200.0,
        y2: 120.0,
        stroke: stroke.clone(),
        color: PaintColor::rgb(120, 40, 200),
        border_style: BorderLineStyle::DoubleWave,
    });
    cmds.push(PaintCommand::DrawEllipse {
        cx: 150.0,
        cy: 160.0,
        rx: 40.0,
        ry: 25.0,
        fill: Some(PaintBrush::Solid(PaintColor::rgb(255, 220, 100))),
        stroke: Some((stroke.clone(), PaintColor::BLACK)),
    });
    cmds.push(PaintCommand::FillPath {
        path: sample_path.clone(),
        fill_rule: FillRule::EvenOdd,
        brush: PaintBrush::Solid(PaintColor::rgb(40, 180, 90)),
    });
    cmds.push(PaintCommand::StrokePath {
        path: sample_path.clone(),
        stroke: stroke.clone(),
        color: PaintColor::rgb(180, 40, 90),
    });
    cmds.push(PaintCommand::DrawImage {
        rect: rect_px(300.0, 100.0, 200.0, 150.0),
        resource_id: ImageResourceId(99),
        source_crop: Some(rect_px(10.0, 10.0, 80.0, 60.0)),
        opacity: 0.9,
        effect: ImageEffectSpec {
            kind: ImageEffectKind::GrayScale,
            brightness: -12,
            contrast: 25,
            alpha: 240,
            watermark: true,
        },
    });
    cmds.push(PaintCommand::DrawInlineImage {
        rect: rect_px(300.0, 280.0, 100.0, 80.0),
        mime: "image/png".to_string(),
        data_base64: "iVBORw0KGgo=".to_string(),
        opacity: 0.75,
    });
    cmds.push(rich_text_cmd(50.0, 400.0, "한글 DisplayList 테스트 123"));
    cmds.push(PaintCommand::DrawGlyphOutline {
        x: 60.0,
        y: 450.0,
        path: sample_path.clone(),
        fill: Some(PaintColor::BLACK),
        stroke: Some((stroke, PaintColor::rgb(100, 100, 100))),
    });
    cmds.push(PaintCommand::TabLeader {
        x1: 100.0,
        x2: 450.0,
        baseline_y: 480.0,
        style: BorderLineStyle::Dot,
        color: PaintColor::BLACK,
        font_size_px: 12.0,
    });
    cmds.push(PaintCommand::TextControlMark {
        rect: rect_px(460.0, 468.0, 8.0, 12.0),
        kind: ControlMarkKind::ParaEnd,
        color: PaintColor::rgb(64, 128, 255),
    });
    cmds.push(PaintCommand::Annotation(LinkAnnotation {
        rect: rect_px(50.0, 500.0, 120.0, 20.0),
        target: crate::paint::commands::LinkTarget::Uri("https://example.org/hwp".to_string()),
        title: Some("링크 제목".to_string()),
    }));
    cmds.push(PaintCommand::Annotation(LinkAnnotation::internal(
        rect_px(50.0, 530.0, 120.0, 20.0),
        4,
        12.5,
        88.25,
    )));
    cmds.push(PaintCommand::DebugBox {
        rect: rect_px(10.0, 600.0, 300.0, 100.0),
        label: "table[0]".to_string(),
        is_table: true,
    });

    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(15.0, 25.0)),
            clip: Some(ClipShape::RoundedRect {
                rect: rect_px(0.0, 0.0, 700.0, 900.0),
                rx: 8.0,
                ry: 8.0,
            }),
            opacity: 0.92,
            blend_mode: BlendMode::Multiply,
            isolation: true,
            metadata: Some(GroupMetadata::with_role(SemanticRole::Paragraph)),
            children: vec![LayerNode::Clip {
                shape: ClipShape::VectorPath {
                    path: sample_path,
                    fill_rule: FillRule::NonZero,
                },
                child: Box::new(LayerNode::leaf(cmds)),
            }],
        },
    );

    let original = tree.flatten_to_commands();
    let dl = DisplayList::compile(&tree);
    let decompiled = dl.decompile_to_commands();

    assert_eq!(decompiled.len(), original.len());
    assert_eq!(decompiled, original);

    let stats = dl.stats();
    assert_eq!(stats.header_count, original.len());
    assert!(stats.f32_slab_len > 0);
    assert!(stats.u32_slab_len > 0);
    assert!(stats.text_slab_bytes > 0);
    assert!(
        std::str::from_utf8(&dl.text_slab)
            .expect("valid UTF-8 text slab")
            .contains("한글 DisplayList 테스트 123")
    );
}

#[test]
fn display_list_viewport_culling_preserves_balanced_scopes_and_culls_offscreen() {
    let mut tree = SceneLayerTree::new(0, 1000.0, 1000.0);

    // Quadrant 1 (top-left): inside viewport [0, 0, 250, 250]
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(20.0, 30.0)),
            clip: Some(ClipShape::Rect(rect_px(0.0, 0.0, 200.0, 200.0))),
            opacity: 0.8,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: None,
            children: vec![LayerNode::leaf(vec![solid_rect_cmd(
                10.0,
                10.0,
                50.0,
                50.0,
                PaintColor::rgb(255, 0, 0),
            )])],
        },
    );

    // Quadrant 4 (bottom-right, translated to 700, 700): completely outside viewport
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(700.0, 700.0)),
            clip: Some(ClipShape::Rect(rect_px(0.0, 0.0, 200.0, 200.0))),
            opacity: 0.5,
            blend_mode: BlendMode::Screen,
            isolation: true,
            metadata: None,
            children: vec![LayerNode::leaf(vec![solid_rect_cmd(
                0.0,
                0.0,
                80.0,
                80.0,
                PaintColor::rgb(0, 0, 255),
            )])],
        },
    );

    let dl = DisplayList::compile(&tree);

    // Verify world-space bounds in header for the translated bottom-right rect.
    let draw_headers: Vec<&DlHeader> = dl
        .headers
        .iter()
        .filter(|h| (h.flags & DL_FLAG_STATE_OP) == 0)
        .collect();
    assert_eq!(draw_headers.len(), 2);
    assert_ne!(draw_headers[1].flags & DL_FLAG_HAS_BOUNDS, 0);
    assert_eq!(draw_headers[1].bounds, [700.0, 700.0, 780.0, 780.0]);
    assert_eq!(draw_headers[1].opcode_enum(), Some(DlOpcode::FillRect));
    assert_eq!(
        dl.header_f32_slice(draw_headers[1]),
        &[0.0, 0.0, 80.0, 80.0]
    );

    // Replay top-left viewport: ONLY quadrant 1 + balanced state wrappers should appear.
    let top_left = dl.replay_viewport(rect_px(0.0, 0.0, 250.0, 250.0));
    assert_eq!(top_left.len(), 8);
    assert_eq!(top_left[0], PaintCommand::Save);
    assert_eq!(
        top_left[1],
        PaintCommand::ConcatTransform(Transform2D::translate(20.0, 30.0))
    );
    assert!(matches!(top_left[2], PaintCommand::PushClip { .. }));
    assert!(matches!(top_left[3], PaintCommand::PushOpacity { .. }));
    assert_eq!(
        top_left[4],
        solid_rect_cmd(10.0, 10.0, 50.0, 50.0, PaintColor::rgb(255, 0, 0))
    );
    assert_eq!(top_left[5], PaintCommand::PopOpacity);
    assert_eq!(top_left[6], PaintCommand::PopClip);
    assert_eq!(top_left[7], PaintCommand::Restore);

    // Replay empty middle region: ZERO commands (no dangling Save/Restore!).
    let middle = dl.replay_viewport(rect_px(350.0, 350.0, 100.0, 100.0));
    assert!(middle.is_empty());

    // Replay bottom-right viewport: ONLY quadrant 4.
    let bottom_right = dl.replay_viewport(rect_px(690.0, 690.0, 120.0, 120.0));
    assert!(bottom_right.contains(&solid_rect_cmd(
        0.0,
        0.0,
        80.0,
        80.0,
        PaintColor::rgb(0, 0, 255)
    )));
    assert!(!bottom_right.contains(&solid_rect_cmd(
        10.0,
        10.0,
        50.0,
        50.0,
        PaintColor::rgb(255, 0, 0)
    )));
}

// ============================================================================
// 2. Structural Retained Scene-Tree Diff Engine & TileMask Propagation Tests
// ============================================================================

#[test]
fn scene_diff_identical_trees_emit_zero_ops_and_skip_subtrees() {
    let mut tree = SceneLayerTree::new(0, 800.0, 1000.0);
    tree.push_command(
        PaintPlane::FlowContent,
        solid_rect_cmd(10.0, 10.0, 100.0, 80.0, PaintColor::rgb(20, 40, 60)),
    );
    tree.push_command(
        PaintPlane::FlowContent,
        solid_rect_cmd(400.0, 400.0, 100.0, 80.0, PaintColor::rgb(60, 40, 20)),
    );

    let diff = diff_scene_trees(&tree, &tree, 96.0);
    assert!(diff.is_empty());
    assert_eq!(diff.ops.len(), 0);
    assert_eq!(diff.affected_tiles.count_dirty(), 0);
    assert_eq!(diff.skipped_subtrees, 2);
    assert_eq!(diff.old_root_hash, diff.new_root_hash);
    assert_eq!(diff.old_root_hash, hash_scene_tree(&tree));
}

#[test]
fn scene_diff_single_leaf_edit_is_minimal_and_isolates_tile_mask() {
    // 1024×1024 page at 96 DPI -> 4×4 grid of 256×256 tiles.
    let mut old = SceneLayerTree::new(0, 1024.0, 1024.0);
    // Node 0 in tile (0, 0)
    old.push_command(
        PaintPlane::FlowContent,
        solid_rect_cmd(20.0, 20.0, 80.0, 60.0, PaintColor::rgb(10, 10, 10)),
    );
    // Node 1 in tile (2, 2) -> [512..768, 512..768]
    old.push_command(
        PaintPlane::FlowContent,
        solid_rect_cmd(550.0, 560.0, 100.0, 80.0, PaintColor::rgb(200, 0, 0)),
    );
    // Node 2 in tile (3, 3)
    old.push_command(
        PaintPlane::FlowContent,
        solid_rect_cmd(800.0, 800.0, 100.0, 100.0, PaintColor::rgb(0, 200, 0)),
    );

    let mut new = old.clone();
    new.plane_mut(PaintPlane::FlowContent).nodes[1] = LayerNode::leaf(vec![solid_rect_cmd(
        550.0,
        560.0,
        100.0,
        80.0,
        PaintColor::rgb(0, 0, 200),
    )]);

    let diff = diff_scene_trees(&old, &new, 96.0);
    assert_eq!(diff.ops.len(), 1);
    assert!(matches!(
        &diff.ops[0],
        ScenePatchOp::UpdateLeafPayload { path, .. }
        if *path == NodePath::new(PaintPlane::FlowContent, vec![1])
    ));
    assert_eq!(diff.skipped_subtrees, 2);
    // ONLY tile (2, 2) should be dirty!
    assert_eq!(diff.affected_tiles.count_dirty(), 1);
    assert!(diff.affected_tiles.is_dirty(2, 2));
    assert!(!diff.affected_tiles.is_dirty(0, 0));
    assert!(!diff.affected_tiles.is_dirty(3, 3));

    // Applying the patch to `old` must yield `new` identically.
    let mut patched = old.clone();
    apply_scene_patch(&mut patched, &diff.ops).expect("patch applies cleanly");
    assert_eq!(patched, new);
}

#[test]
fn scene_diff_transform_update_marks_both_old_and_new_tiles() {
    let mut old = SceneLayerTree::new(0, 1024.0, 1024.0);
    old.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(0.0, 0.0)),
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: None,
            children: vec![LayerNode::leaf(vec![solid_rect_cmd(
                20.0,
                20.0,
                50.0,
                50.0,
                PaintColor::rgb(50, 100, 150),
            )])],
        },
    );

    let mut new = old.clone();
    if let LayerNode::Group { transform, .. } = &mut new.plane_mut(PaintPlane::FlowContent).nodes[0]
    {
        *transform = Some(Transform2D::translate(520.0, 260.0));
    }

    let diff = diff_scene_trees(&old, &new, 96.0);
    assert_eq!(diff.ops.len(), 1);
    assert!(matches!(diff.ops[0], ScenePatchOp::UpdateTransform { .. }));
    // Child leaf hash was unchanged -> skipped!
    assert_eq!(diff.skipped_subtrees, 1);
    // Old rect was at (20..70, 20..70) -> tile (0, 0); new rect is at (540..590, 280..330) -> tile (2, 1).
    assert_eq!(diff.affected_tiles.count_dirty(), 2);
    assert!(diff.affected_tiles.is_dirty(0, 0));
    assert!(diff.affected_tiles.is_dirty(2, 1));
    assert!(!diff.affected_tiles.is_dirty(1, 0));

    let mut patched = old.clone();
    apply_scene_patch(&mut patched, &diff.ops).expect("apply transform patch");
    assert_eq!(patched, new);
}

#[test]
fn scene_diff_reorder_children_emits_single_reorder_op() {
    let mut old = SceneLayerTree::new(0, 800.0, 800.0);
    let a = LayerNode::leaf(vec![solid_rect_cmd(
        10.0,
        10.0,
        40.0,
        40.0,
        PaintColor::rgb(255, 0, 0),
    )]);
    let b = LayerNode::leaf(vec![solid_rect_cmd(
        100.0,
        10.0,
        40.0,
        40.0,
        PaintColor::rgb(0, 255, 0),
    )]);
    let c = LayerNode::leaf(vec![solid_rect_cmd(
        300.0,
        10.0,
        40.0,
        40.0,
        PaintColor::rgb(0, 0, 255),
    )]);
    old.plane_mut(PaintPlane::FlowContent).nodes = vec![a.clone(), b.clone(), c.clone()];

    let mut new = SceneLayerTree::new(0, 800.0, 800.0);
    new.plane_mut(PaintPlane::FlowContent).nodes = vec![c, a, b];

    let diff = diff_scene_trees(&old, &new, 96.0);
    assert_eq!(diff.ops.len(), 1);
    assert_eq!(
        diff.ops[0],
        ScenePatchOp::ReorderChildren {
            parent_path: NodePath::plane_root(PaintPlane::FlowContent),
            permutation: vec![2, 0, 1],
        }
    );
    assert_eq!(diff.skipped_subtrees, 3);

    let mut patched = old.clone();
    apply_scene_patch(&mut patched, &diff.ops).expect("apply reorder");
    assert_eq!(patched, new);
}

#[test]
fn scene_diff_complex_mixed_mutations_roundtrip_via_apply_patch() {
    let mut old = SceneLayerTree::new(0, 800.0, 800.0);
    let grp = LayerNode::Group {
        transform: Some(Transform2D::identity()),
        clip: Some(ClipShape::Rect(rect_px(0.0, 0.0, 400.0, 400.0))),
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            id: Some("para-1".to_string()),
            ..GroupMetadata::default()
        }),
        children: vec![
            LayerNode::leaf(vec![solid_rect_cmd(
                10.0,
                10.0,
                30.0,
                30.0,
                PaintColor::BLACK,
            )]),
            LayerNode::leaf(vec![solid_rect_cmd(
                60.0,
                10.0,
                30.0,
                30.0,
                PaintColor::rgb(10, 20, 30),
            )]),
            LayerNode::leaf(vec![solid_rect_cmd(
                110.0,
                10.0,
                30.0,
                30.0,
                PaintColor::rgb(40, 50, 60),
            )]),
        ],
    };
    old.push_node(PaintPlane::FlowContent, grp);
    old.push_node(
        PaintPlane::FloatOverlay,
        LayerNode::Opacity {
            opacity: 0.7,
            blend_mode: BlendMode::Multiply,
            child: Box::new(LayerNode::leaf(vec![solid_rect_cmd(
                500.0,
                500.0,
                80.0,
                80.0,
                PaintColor::rgb(255, 128, 0),
            )])),
        },
    );

    let mut new = old.clone();
    // Mutate group: update clip, update opacity, remove middle child, insert a new child at index 0.
    if let LayerNode::Group {
        clip,
        opacity,
        children,
        ..
    } = &mut new.plane_mut(PaintPlane::FlowContent).nodes[0]
    {
        *clip = Some(ClipShape::Rect(rect_px(0.0, 0.0, 500.0, 500.0)));
        *opacity = 0.65;
        let first = children[0].clone();
        let third = children[2].clone();
        *children = vec![
            LayerNode::leaf(vec![solid_rect_cmd(
                5.0,
                5.0,
                15.0,
                15.0,
                PaintColor::rgb(99, 0, 99),
            )]),
            third,
            first,
        ];
    }
    // Mutate FloatOverlay opacity & add a new Background rect.
    if let LayerNode::Opacity { opacity, .. } =
        &mut new.plane_mut(PaintPlane::FloatOverlay).nodes[0]
    {
        *opacity = 0.4;
    }
    new.push_command(
        PaintPlane::MasterBackground,
        solid_rect_cmd(0.0, 0.0, 800.0, 800.0, PaintColor::WHITE),
    );

    let diff = diff_scene_trees(&old, &new, 96.0);
    assert!(
        diff.ops
            .iter()
            .any(|op| matches!(op, ScenePatchOp::UpdateClip { .. }))
    );
    assert!(
        diff.ops
            .iter()
            .any(|op| matches!(op, ScenePatchOp::UpdateOpacity { .. }))
    );
    assert!(
        diff.ops
            .iter()
            .any(|op| matches!(op, ScenePatchOp::RemoveNode { .. }))
    );
    assert!(
        diff.ops
            .iter()
            .any(|op| matches!(op, ScenePatchOp::ReorderChildren { .. }))
    );
    assert!(
        diff.ops
            .iter()
            .any(|op| matches!(op, ScenePatchOp::InsertNode { .. }))
    );

    let mut patched = old.clone();
    apply_scene_patch(&mut patched, &diff.ops).expect("mixed patch applies cleanly");
    assert_eq!(patched, new);

    // Geometry change triggers full invalidation.
    let mut resized = new.clone();
    resized.width_px = 1200.0;
    let resize_diff = diff_scene_trees(&new, &resized, 96.0);
    assert!(resize_diff.full_invalidation);
    assert_eq!(
        resize_diff.affected_tiles.count_dirty(),
        resize_diff.affected_tiles.tile_count()
    );
}

// ============================================================================
// 3. Analytical Coverage, 5-Tap FIR LCD Filter & Gamma sRGB Blending Tests
// ============================================================================

#[test]
fn subpixel_5tap_fir_filter_conserves_energy_exactly() {
    let sum: f32 = LCD_FIR_WEIGHTS_5TAP.iter().copied().sum();
    assert_eq!(sum, 1.0);

    // Impulse response in the middle of a 15-subpixel row.
    let mut raw = vec![0.0f32; 15];
    raw[7] = 1.0;
    let mut out = vec![0.0f32; 15];
    filter_subpixel_row(&raw, &LCD_FIR_WEIGHTS_5TAP, &mut out);

    assert_eq!(&out[5..10], &LCD_FIR_WEIGHTS_5TAP);
    let filtered_sum: f32 = out.iter().copied().sum();
    assert!((filtered_sum - 1.0).abs() < 1e-7);

    // Constant interior plateau remains 1.0 everywhere inside margins.
    let full = vec![1.0f32; 18];
    let mut full_out = vec![0.0f32; 18];
    filter_subpixel_row(&full, &LCD_FIR_WEIGHTS_5TAP, &mut full_out);
    for &v in &full_out[2..16] {
        assert!((v - 1.0).abs() < 1e-7);
    }

    // Full 2D rasterized glyph stem surrounded by padding conserves total energy.
    let stem = VectorPath::from_rect(4.0, 2.0, 1.0, 8.0);
    let mask = rasterize_path_subpixel(
        &stem,
        FillRule::NonZero,
        12,
        12,
        &SubpixelRasterConfig::rgb(),
    );
    assert!((mask.total_raw_energy() - 24.0).abs() < 1e-4);
    assert!((mask.total_filtered_energy() - mask.total_raw_energy()).abs() < 1e-4);
}

#[test]
fn subpixel_3x_horizontal_shift_and_rgb_bgr_grayscale_orders() {
    // Thin 1/3-pixel vertical stem shifted by 0, 1/3, and 2/3 pixels horizontally.
    let cfg_rgb = SubpixelRasterConfig::rgb();
    let cfg_bgr = SubpixelRasterConfig::bgr();
    let cfg_gray = SubpixelRasterConfig::grayscale();

    let p_r = VectorPath::from_rect(3.0, 1.0, 1.0 / 3.0, 4.0);
    let p_g = VectorPath::from_rect(3.0 + 1.0 / 3.0, 1.0, 1.0 / 3.0, 4.0);
    let p_b = VectorPath::from_rect(3.0 + 2.0 / 3.0, 1.0, 1.0 / 3.0, 4.0);

    let m_r = rasterize_path_subpixel(&p_r, FillRule::NonZero, 8, 6, &cfg_rgb);
    let m_g = rasterize_path_subpixel(&p_g, FillRule::NonZero, 8, 6, &cfg_rgb);
    let m_b = rasterize_path_subpixel(&p_b, FillRule::NonZero, 8, 6, &cfg_rgb);

    // At pixel (3, 2), peak channel tracks R -> G -> B as stem shifts by 1/3 px!
    let cov_r = m_r.pixel_coverage(3, 2);
    let cov_g = m_g.pixel_coverage(3, 2);
    let cov_b = m_b.pixel_coverage(3, 2);
    assert!(cov_r[0] > cov_r[1] && cov_r[1] > cov_r[2]);
    assert!(cov_g[1] > cov_g[0] && cov_g[1] > cov_g[2]);
    assert!(cov_b[2] > cov_b[1] && cov_b[1] > cov_b[0]);

    // BGR swaps R and B channels relative to RGB.
    let m_r_bgr = rasterize_path_subpixel(&p_r, FillRule::NonZero, 8, 6, &cfg_bgr);
    let cov_r_bgr = m_r_bgr.pixel_coverage(3, 2);
    assert!((cov_r_bgr[0] - cov_r[2]).abs() < 1e-6);
    assert!((cov_r_bgr[1] - cov_r[1]).abs() < 1e-6);
    assert!((cov_r_bgr[2] - cov_r[0]).abs() < 1e-6);

    // Grayscale produces uniform RGB channels equal to 1/3 coverage.
    let m_gray = rasterize_path_subpixel(&p_g, FillRule::NonZero, 8, 6, &cfg_gray);
    let cov_gray = m_gray.pixel_coverage(3, 2);
    assert!((cov_gray[0] - 1.0 / 3.0).abs() < 1e-5);
    assert_eq!(cov_gray[0], cov_gray[1]);
    assert_eq!(cov_gray[1], cov_gray[2]);
}

#[test]
fn subpixel_analytical_diagonal_triangle_and_even_odd_hole() {
    // Right triangle with base 6 px, height 6 px -> geometric area = 18 px = 54 subpixels.
    let tri = VectorPath::from_verbs(vec![
        PathVerb::MoveTo { x: 2.0, y: 2.0 },
        PathVerb::LineTo { x: 8.0, y: 2.0 },
        PathVerb::LineTo { x: 8.0, y: 8.0 },
        PathVerb::Close,
    ]);
    let mask = rasterize_path_subpixel(
        &tri,
        FillRule::NonZero,
        12,
        12,
        &SubpixelRasterConfig::rgb(),
    );
    assert!((mask.total_raw_energy() - 54.0).abs() < 1e-3);
    assert!((mask.total_filtered_energy() - 54.0).abs() < 1e-3);

    // Concentric squares (outer 6×6, inner 2×2 same winding): EvenOdd punches a hollow hole!
    let mut hollow = VectorPath::from_rect(2.0, 2.0, 6.0, 6.0);
    hollow
        .verbs
        .extend(VectorPath::from_rect(4.0, 4.0, 2.0, 2.0).verbs);
    let mask_eo = rasterize_path_subpixel(
        &hollow,
        FillRule::EvenOdd,
        10,
        10,
        &SubpixelRasterConfig::grayscale(),
    );
    let mask_nz = rasterize_path_subpixel(
        &hollow,
        FillRule::NonZero,
        10,
        10,
        &SubpixelRasterConfig::grayscale(),
    );
    // Center pixel (4, 4) is empty under EvenOdd and solid under NonZero.
    assert!(mask_eo.pixel_coverage(4, 4)[0] < 1e-5);
    assert!((mask_nz.pixel_coverage(4, 4)[0] - 1.0).abs() < 1e-5);
}

#[test]
fn subpixel_gamma_corrected_srgb_blending_prevents_stem_darkening() {
    // Verify IEC 61966-2-1 sRGB EOTF/OETF invertibility.
    for i in 0..=255u8 {
        let s = f32::from(i) / 255.0;
        let roundtrip = linear_to_srgb(srgb_to_linear(s));
        assert!((roundtrip - s).abs() < 1e-5);
    }

    let cfg = SubpixelRasterConfig::rgb();
    // 50% coverage black text on white background: linear 0.5 -> sRGB ~0.73536 (~188),
    // brighter than naive sRGB-space 128 so small Korean strokes don't bloat!
    let dark_on_light = blend_subpixel_rgb(
        [255, 255, 255, 255],
        PaintColor::BLACK,
        [0.5, 0.5, 0.5],
        &cfg,
    );
    assert!((i32::from(dark_on_light[0]) - 188).abs() <= 1);
    assert_eq!(dark_on_light[0], dark_on_light[1]);
    assert_eq!(dark_on_light[1], dark_on_light[2]);
    assert_eq!(dark_on_light[3], 255);

    // 50% coverage white text on black background: also linear 0.5 -> sRGB ~188 (symmetric!).
    let light_on_dark =
        blend_subpixel_rgb([0, 0, 0, 255], PaintColor::WHITE, [0.5, 0.5, 0.5], &cfg);
    assert_eq!(light_on_dark[0], dark_on_light[0]);

    // End-to-end surface composite with power-law gamma 1.8.
    let cfg_18 = SubpixelRasterConfig::rgb().with_power_gamma(1.8);
    let mut surface = SubpixelSurface::new(10, 6, PaintColor::WHITE);
    let glyph = VectorPath::from_rect(3.0, 1.0, 3.0, 4.0);
    surface.rasterize_and_blend_path(&glyph, FillRule::NonZero, PaintColor::BLACK, &cfg_18);
    // Left edge pixel x=3 gets 5-tap FIR subpixel coverages [11/16, 15/16, 16/16] -> gamma 1.8 [134, 55, 0].
    let left_edge = surface.pixel(3, 2);
    assert!(left_edge[0] > left_edge[1] && left_edge[1] > left_edge[2] && left_edge[2] == 0);
    // Interior pixel x=4 is >= 2 subpixels from both edges -> solid black.
    assert_eq!(surface.pixel(4, 2), [0, 0, 0, 255]);
    assert_eq!(surface.pixel(0, 0), [255, 255, 255, 255]);
}

// ============================================================================
// 4. Multi-Page Print-Preview & Facing-Page Viewport Engine Tests
// ============================================================================

#[test]
fn preview_layout_zoom_modes_fit_width_fit_page_actual_custom() {
    let pages = vec![PageSize::new(600.0, 800.0); 4];
    let base = PreviewConfig {
        mode: PreviewMode::ContinuousScroll,
        viewport_width_px: 1248.0,
        viewport_height_px: 848.0,
        padding_px: 24.0,
        page_gap_px: 20.0,
        spread_gutter_px: 16.0,
        ..PreviewConfig::default()
    };

    // FitWidth: avail_w = 1200 -> zoom = 1200 / 600 = 2.0
    let fit_w = PreviewLayout::compute(
        &pages,
        &PreviewConfig {
            zoom_mode: ZoomMode::FitWidth,
            ..base
        },
    );
    assert!((fit_w.zoom - 2.0).abs() < 1e-9);

    // FitPage: avail_w = 1200 (2.0), avail_h = 800 (1.0) -> zoom = 1.0
    let fit_p = PreviewLayout::compute(
        &pages,
        &PreviewConfig {
            zoom_mode: ZoomMode::FitPage,
            ..base
        },
    );
    assert!((fit_p.zoom - 1.0).abs() < 1e-9);

    // ActualSize -> 1.0
    let actual = PreviewLayout::compute(
        &pages,
        &PreviewConfig {
            zoom_mode: ZoomMode::ActualSize,
            ..base
        },
    );
    assert!((actual.zoom - 1.0).abs() < 1e-9);

    // Custom(1.75) -> 1.75
    let custom = PreviewLayout::compute(
        &pages,
        &PreviewConfig {
            zoom_mode: ZoomMode::Custom(1.75),
            ..base
        },
    );
    assert!((custom.zoom - 1.75).abs() < 1e-9);
}

#[test]
fn preview_layout_two_page_spread_cover_page_offset_and_rtl() {
    let pages = vec![PageSize::new(500.0, 700.0); 6];
    let cfg = PreviewConfig {
        mode: PreviewMode::TwoPageSpread,
        zoom_mode: ZoomMode::ActualSize,
        viewport_width_px: 1200.0,
        viewport_height_px: 800.0,
        cover_page_offset: true,
        spread_gutter_px: 20.0,
        page_gap_px: 30.0,
        padding_px: 20.0,
        rtl_binding: false,
        ..PreviewConfig::default()
    };
    let layout = PreviewLayout::compute(&pages, &cfg);

    // 6 pages with cover offset -> 4 rows: [_, 0], [1, 2], [3, 4], [5, _]
    assert_eq!(layout.rows.len(), 4);
    assert_eq!(layout.rows[0].slots.len(), 1);
    assert_eq!(layout.rows[0].slots[0].page_index, 0);
    assert_eq!(layout.rows[0].slots[0].side, SpreadSlotSide::Right);

    assert_eq!(layout.rows[1].slots.len(), 2);
    assert_eq!(layout.rows[1].slots[0].page_index, 1);
    assert_eq!(layout.rows[1].slots[0].side, SpreadSlotSide::Left);
    assert_eq!(layout.rows[1].slots[1].page_index, 2);
    assert_eq!(layout.rows[1].slots[1].side, SpreadSlotSide::Right);

    assert_eq!(layout.rows[3].slots.len(), 1);
    assert_eq!(layout.rows[3].slots[0].page_index, 5);
    assert_eq!(layout.rows[3].slots[0].side, SpreadSlotSide::Left);

    // Cover page 0 aligns vertically with right-hand recto page 2!
    let p0 = layout.placed_page(0).unwrap();
    let p1 = layout.placed_page(1).unwrap();
    let p2 = layout.placed_page(2).unwrap();
    assert!((p0.rect.x - p2.rect.x).abs() < 1e-9);
    assert!((p2.rect.x - (p1.rect.x + p1.rect.width + 20.0)).abs() < 1e-9);

    // Without cover offset: 3 rows -> [0, 1], [2, 3], [4, 5]
    let no_cover = PreviewLayout::compute(
        &pages,
        &PreviewConfig {
            cover_page_offset: false,
            ..cfg
        },
    );
    assert_eq!(no_cover.rows.len(), 3);
    assert_eq!(no_cover.rows[0].slots[0].page_index, 0);
    assert_eq!(no_cover.rows[0].slots[1].page_index, 1);

    // RTL binding with cover offset: cover page 0 sits on Left, spread 1 has [2, 1].
    let rtl = PreviewLayout::compute(
        &pages,
        &PreviewConfig {
            rtl_binding: true,
            ..cfg
        },
    );
    assert_eq!(rtl.rows[0].slots[0].page_index, 0);
    assert_eq!(rtl.rows[0].slots[0].side, SpreadSlotSide::Left);
    assert_eq!(rtl.rows[1].slots[0].page_index, 2);
    assert_eq!(rtl.rows[1].slots[1].page_index, 1);
}

#[test]
fn preview_layout_booklet_saddle_stitch_imposition_covers_every_page_once() {
    let pages = vec![PageSize::new(400.0, 600.0); 8];
    let cfg = PreviewConfig {
        mode: PreviewMode::BookletPreview,
        zoom_mode: ZoomMode::FitPage,
        viewport_width_px: 1000.0,
        viewport_height_px: 700.0,
        ..PreviewConfig::default()
    };
    let layout = PreviewLayout::compute(&pages, &cfg);

    // 8 pages -> 2 sheets -> 4 sides: [7, 0], [1, 6], [5, 2], [3, 4]
    assert_eq!(layout.rows.len(), 4);
    let pairs: Vec<(usize, usize)> = layout
        .rows
        .iter()
        .map(|r| (r.slots[0].page_index, r.slots[1].page_index))
        .collect();
    assert_eq!(pairs, vec![(7, 0), (1, 6), (5, 2), (3, 4)]);
    assert_eq!(layout.rows[0].sheet_info.unwrap().sheet_index, 0);
    assert!(!layout.rows[0].sheet_info.unwrap().is_back_side);
    assert!(layout.rows[1].sheet_info.unwrap().is_back_side);

    // Every page 0..8 is reachable in O(1).
    for p in 0..8 {
        assert!(layout.placed_page(p).is_some());
    }
}

#[test]
fn preview_layout_continuous_and_two_page_hit_test_and_scroll_roundtrips() {
    // 500-page mixed portrait & landscape document to stress O(log P) binary search!
    let pages: Vec<PageSize> = (0..500)
        .map(|i| {
            if i % 7 == 0 {
                PageSize::new(900.0, 620.0)
            } else {
                PageSize::new(600.0, 840.0)
            }
        })
        .collect();

    for mode in [PreviewMode::ContinuousScroll, PreviewMode::TwoPageSpread] {
        let cfg = PreviewConfig {
            mode,
            zoom_mode: ZoomMode::Custom(1.25),
            viewport_width_px: 1280.0,
            viewport_height_px: 800.0,
            cover_page_offset: true,
            spread_gutter_px: 18.0,
            page_gap_px: 24.0,
            padding_px: 20.0,
            ..PreviewConfig::default()
        };
        let layout = PreviewLayout::compute(&pages, &cfg);

        for &page_idx in &[0usize, 1, 2, 7, 42, 199, 350, 498, 499] {
            let sz = pages[page_idx];
            let px = sz.width_px * 0.37;
            let py = sz.height_px * 0.63;

            let (cx, cy) = layout
                .page_to_canvas(page_idx, px, py)
                .expect("page placed");
            let hit = layout.canvas_to_page(cx, cy).expect("canvas hit");
            assert_eq!(hit.page_index, page_idx);
            assert!((hit.page_x - px).abs() < 1e-6);
            assert!((hit.page_y - py).abs() < 1e-6);

            // Viewport round-trip at scrolled offset.
            let scroll_y = layout.scroll_offset_for_page(page_idx, 0.0).unwrap();
            let scroll_x = (cx - 400.0).clamp(0.0, layout.max_scroll_x());
            let (vx, vy) = layout
                .page_to_viewport(page_idx, px, py, scroll_x, scroll_y)
                .expect("viewport coords");
            let vhit = layout
                .viewport_to_page(vx, vy, scroll_x, scroll_y)
                .expect("viewport hit");
            assert_eq!(vhit.page_index, page_idx);
            assert!((vhit.page_x - px).abs() < 1e-6);
            assert!((vhit.page_y - py).abs() < 1e-6);

            // Scroll offset -> page resolution round-trip.
            let exact_y = layout.canvas_y_for_page(page_idx, py).unwrap();
            let pos = layout.page_at_scroll_offset(exact_y).unwrap();
            assert_eq!(pos.row_index, hit.row_index);
            if mode == PreviewMode::ContinuousScroll {
                assert_eq!(pos.page_index, page_idx);
                assert!((pos.page_y - py).abs() < 1e-6);
            }
        }

        // Visible pages culling returns only pages near scroll_y.
        let scroll_mid = layout.scroll_offset_for_page(250, 0.0).unwrap();
        let vis = layout.visible_pages(0.0, scroll_mid);
        assert!(!vis.is_empty());
        assert!(vis.len() <= 6);
        assert!(vis.iter().any(|v| v.page_index == 250));
    }

    // SinglePage mode shows only active_page and supports hit-test round-trip.
    let single_cfg = PreviewConfig {
        mode: PreviewMode::SinglePage,
        zoom_mode: ZoomMode::FitPage,
        active_page: 12,
        viewport_width_px: 1000.0,
        viewport_height_px: 900.0,
        ..PreviewConfig::default()
    };
    let single = PreviewLayout::compute(&pages, &single_cfg);
    assert_eq!(single.rows.len(), 1);
    assert!(single.placed_page(12).is_some());
    assert!(single.placed_page(0).is_none());
    let (cx, cy) = single.page_to_canvas(12, 100.0, 200.0).unwrap();
    let hit = single.canvas_to_page(cx, cy).unwrap();
    assert_eq!(hit.page_index, 12);
    assert!((hit.page_x - 100.0).abs() < 1e-6);
    assert!((hit.page_y - 200.0).abs() < 1e-6);

    // Zoom anchor keeps the exact document point stationary under the cursor.
    let z1 = PreviewLayout::compute(
        &pages[..20],
        &PreviewConfig {
            mode: PreviewMode::ContinuousScroll,
            zoom_mode: ZoomMode::Custom(1.0),
            viewport_width_px: 1000.0,
            viewport_height_px: 700.0,
            ..PreviewConfig::default()
        },
    );
    let z2 = PreviewLayout::compute(
        &pages[..20],
        &PreviewConfig {
            mode: PreviewMode::ContinuousScroll,
            zoom_mode: ZoomMode::Custom(2.5),
            viewport_width_px: 1000.0,
            viewport_height_px: 700.0,
            ..PreviewConfig::default()
        },
    );
    let old_sy = z1.scroll_offset_for_page(5, 100.0).unwrap();
    let anchor_vx = 500.0;
    let anchor_vy = 250.0;
    let before_hit = z1
        .viewport_to_page(anchor_vx, anchor_vy, 0.0, old_sy)
        .unwrap();
    let (new_sx, new_sy) = z1.scroll_for_zoom_anchor(&z2, 0.0, old_sy, anchor_vx, anchor_vy);
    let after_hit = z2
        .viewport_to_page(anchor_vx, anchor_vy, new_sx, new_sy)
        .unwrap();
    assert_eq!(before_hit.page_index, after_hit.page_index);
    assert!((before_hit.page_x - after_hit.page_x).abs() < 1e-5);
    assert!((before_hit.page_y - after_hit.page_y).abs() < 1e-5);
}

#[test]
fn display_list_respects_print_profile_editor_only_suppression() {
    let mut tree = SceneLayerTree::new(0, 600.0, 800.0);
    tree.profile = RenderProfile::Print;
    tree.push_command(
        PaintPlane::FlowContent,
        solid_rect_cmd(10.0, 10.0, 50.0, 50.0, PaintColor::BLACK),
    );
    tree.push_command(
        PaintPlane::PageForeground,
        PaintCommand::TextControlMark {
            rect: rect_px(20.0, 20.0, 8.0, 12.0),
            kind: ControlMarkKind::Tab,
            color: PaintColor::rgb(0, 0, 255),
        },
    );

    let dl = DisplayList::compile(&tree);
    assert_eq!(dl.len(), 1);
    assert_eq!(dl.decompile_to_commands(), tree.flatten_to_commands());
}

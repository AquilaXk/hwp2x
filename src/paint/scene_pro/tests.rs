//! Comprehensive clean-room test suite for `paint::scene_pro`.
//!
//! Covers:
//! - O(changed) Merkle subtree-skip diffing & patch application soundness
//! - SAH 2D BVH point/marquee hit-test 100% parity vs brute-force under rotated/scaled transforms
//! - Ancestor hit-stack inverse-transformed local coordinates, clipping, and path winding rules
//! - Nearest-element k-NN search & interactive editor magnetic guide snapping
//! - Damage coalescing exact Y-X horizontal band decomposition, `<= 8` cap, area optimality,
//!   viewport clipping, opaque occluder subtraction, and scroll damage
//! - Bit-exact `H2PS` encode/decode round-trip across all 21 Paint IR v2 commands, interning
//!   deduplication, IEEE CRC-32 tamper detection, and multi-frame step-by-step trace replay
//! - Coarse coverage-grid overdraw & complexity profiler accuracy

use super::*;
use crate::paint::HatchStyle;
use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, OverlineSpec, PaintBrush,
    PaintColor, PaintCommand, RotatedText, RubyAlign, RubyPosition, RubyRun, SpreadMode,
    StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition, TextDecorations,
    TextOutlineStyle, TextShadow, TextShadowKind, UnderlinePosition, UnderlineSpec, UnderlineStyle,
    VectorPath,
};
use crate::paint::rect_px;
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::scene_pro::damage_coalescer::is_rect_covered_by;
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

fn text_cmd(x: f64, y: f64, text: &str, font_size_px: f64, width_px: f64) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.to_string(),
        font_family: "Noto Sans KR".to_string(),
        font_resource_id: Some(FontResourceId(1)),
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

fn build_large_hierarchical_tree(groups: usize, leaves_per_group: usize) -> SceneLayerTree {
    let mut tree = SceneLayerTree::new(0, 1000.0, 1000.0);
    for g in 0..groups {
        let mut children = Vec::with_capacity(leaves_per_group);
        for l in 0..leaves_per_group {
            let x = ((g % 4) as f64) * 240.0 + ((l % 4) as f64) * 55.0 + 10.0;
            let y = ((g / 4) as f64) * 240.0 + ((l / 4) as f64) * 55.0 + 10.0;
            let c = PaintColor::rgb(
                ((g * 17) % 250) as u8,
                ((l * 13) % 250) as u8,
                (((g + l) * 23) % 250) as u8,
            );
            children.push(LayerNode::leaf(vec![solid_rect_cmd(x, y, 45.0, 45.0, c)]));
        }
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Paragraph),
                    id: Some(format!("grp-{g}")),
                    label: Some(format!("Group {g}")),
                    z_order: 0,
                    editor_only: false,
                }),
                children,
            },
        );
    }
    tree
}

// ============================================================================
// 1. Retained Scene Graph & O(changed) Merkle Diff Tests
// ============================================================================

#[test]
fn test_retained_graph_roundtrip_and_invariants() {
    let mut tree = SceneLayerTree::new(2, 793.7, 1122.5);
    tree.revision = 7;
    tree.push_node(
        PaintPlane::MasterBackground,
        LayerNode::leaf(vec![solid_rect_cmd(
            0.0,
            0.0,
            793.7,
            1122.5,
            PaintColor::WHITE,
        )]),
    );
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(50.0, 80.0)),
            clip: Some(ClipShape::Rect(rect_px(0.0, 0.0, 400.0, 300.0))),
            opacity: 0.9,
            blend_mode: BlendMode::Multiply,
            isolation: true,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Table),
                id: Some("tbl-1".to_string()),
                label: Some("Budget Table".to_string()),
                z_order: 3,
                editor_only: false,
            }),
            children: vec![
                LayerNode::leaf(vec![solid_rect_cmd(
                    10.0,
                    20.0,
                    120.0,
                    60.0,
                    PaintColor::rgb(20, 80, 200),
                )]),
                LayerNode::Opacity {
                    opacity: 0.5,
                    blend_mode: BlendMode::Normal,
                    child: Box::new(LayerNode::leaf(vec![text_cmd(
                        15.0,
                        50.0,
                        "Hello 한글",
                        14.0,
                        90.0,
                    )])),
                },
            ],
        },
    );

    let graph = RetainedSceneGraph::from_scene_tree(&tree);
    assert!(graph.validate_invariants().is_ok());
    assert!(graph.by_semantic_id("tbl-1").is_some());
    assert_eq!(graph.leaf_count(), 3);
    assert_eq!(graph.command_count(), 3);

    let materialized = graph.to_scene_tree();
    assert_eq!(tree, materialized);
}

#[test]
fn test_merkle_diff_o_changed_subtree_skip() {
    let tree_v1 = build_large_hierarchical_tree(16, 16);
    let mut tree_v2 = tree_v1.clone();
    tree_v2.revision = 2;

    // Mutate only a single leaf inside group #9, leaf #11.
    let flow = tree_v2.plane_mut(PaintPlane::FlowContent);
    if let LayerNode::Group { children, .. } = &mut flow.nodes[9] {
        children[11] = LayerNode::leaf(vec![solid_rect_cmd(
            400.0,
            600.0,
            60.0,
            50.0,
            PaintColor::rgb(255, 0, 0),
        )]);
    }

    let g1 = RetainedSceneGraph::from_scene_tree(&tree_v1);
    let g2 = RetainedSceneGraph::from_scene_tree(&tree_v2);
    let (patch, stats) = diff_retained_graphs(&g1, &g2, &MerkleDiffConfig::default());

    assert!(!stats.fast_path_identical_root);
    // 15 untouched groups + 15 untouched sibling leaves + 3 untouched planes must be skipped in O(1)!
    assert!(
        stats.skipped_subtrees >= 30,
        "expected >= 30 skipped subtrees, got {}",
        stats.skipped_subtrees
    );
    assert!(
        stats.skipped_nodes >= 250,
        "expected >= 250 skipped nodes, got {}",
        stats.skipped_nodes
    );
    // Visited nodes must be tiny O(depth) compared to 277 total nodes.
    assert!(
        stats.total_visited() <= 16,
        "expected O(changed) <= 16 visited nodes, got {}",
        stats.total_visited()
    );
    assert_eq!(patch.old_dirty_rects.len(), 1);
    assert_eq!(patch.new_dirty_rects.len(), 1);
    assert!((patch.new_dirty_rects[0].x - 400.0).abs() < 1e-6);
    assert!((patch.new_dirty_rects[0].y - 600.0).abs() < 1e-6);

    // Applying the emitted patch to g1 must reproduce g2's exact root Merkle hash!
    let mut patched = g1.clone();
    apply_diff_patch(&mut patched, &patch).expect("patch apply succeeds");
    assert!(patched.validate_invariants().is_ok());
    assert_eq!(patched.root_hash, g2.root_hash);
}

#[test]
fn test_merkle_diff_identical_tree_o1_fast_path() {
    let tree = build_large_hierarchical_tree(8, 8);
    let g1 = RetainedSceneGraph::from_scene_tree(&tree);
    let g2 = RetainedSceneGraph::from_scene_tree(&tree);

    let (patch, stats) = diff_retained_graphs(&g1, &g2, &MerkleDiffConfig::default());
    assert!(stats.fast_path_identical_root);
    assert_eq!(stats.total_visited(), 0);
    assert!(patch.is_empty());
    assert_eq!(stats.skipped_nodes, g1.node_count());
}

#[test]
fn test_merkle_diff_old_and_new_dirty_rects_on_transform_move() {
    let mut t1 = SceneLayerTree::new(0, 800.0, 600.0);
    t1.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(50.0, 60.0)),
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                id: Some("movable".to_string()),
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::leaf(vec![solid_rect_cmd(
                0.0,
                0.0,
                100.0,
                40.0,
                PaintColor::rgb(10, 120, 220),
            )])],
        },
    );

    let mut t2 = t1.clone();
    t2.revision = 1;
    if let LayerNode::Group { transform, .. } = &mut t2.plane_mut(PaintPlane::FlowContent).nodes[0]
    {
        *transform = Some(Transform2D::translate(300.0, 250.0));
    }

    let g1 = RetainedSceneGraph::from_scene_tree(&t1);
    let g2 = RetainedSceneGraph::from_scene_tree(&t2);
    let (patch, stats) = diff_retained_graphs(&g1, &g2, &MerkleDiffConfig::default());

    assert!(!patch.is_empty());
    // Untouched child leaf is still hash-skipped, yet old and new world rects are both emitted!
    assert!(stats.skipped_subtrees >= 1);
    assert!(
        patch
            .old_dirty_rects
            .iter()
            .any(|r| (r.x - 50.0).abs() < 1e-6 && (r.y - 60.0).abs() < 1e-6)
    );
    assert!(
        patch
            .new_dirty_rects
            .iter()
            .any(|r| (r.x - 300.0).abs() < 1e-6 && (r.y - 250.0).abs() < 1e-6)
    );

    let mut patched = g1.clone();
    apply_diff_patch(&mut patched, &patch).expect("patch apply");
    assert_eq!(patched.root_hash, g2.root_hash);
}

#[test]
fn test_merkle_diff_semantic_id_reorder_insert_remove_and_patch_apply() {
    let make_grp = |id: &str, x: f64, color: PaintColor| LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            id: Some(id.to_string()),
            ..GroupMetadata::default()
        }),
        children: vec![LayerNode::leaf(vec![solid_rect_cmd(
            x, 10.0, 50.0, 50.0, color,
        )])],
    };

    let mut t1 = SceneLayerTree::new(0, 600.0, 400.0);
    t1.push_node(
        PaintPlane::FlowContent,
        make_grp("a", 10.0, PaintColor::rgb(10, 0, 0)),
    );
    t1.push_node(
        PaintPlane::FlowContent,
        make_grp("b", 80.0, PaintColor::rgb(0, 10, 0)),
    );
    t1.push_node(
        PaintPlane::FlowContent,
        make_grp("c", 150.0, PaintColor::rgb(0, 0, 10)),
    );

    // Remove "b", swap "c" before "a", insert "d" at start and "e" at end.
    let mut t2 = SceneLayerTree::new(0, 600.0, 400.0);
    t2.revision = 5;
    t2.push_node(
        PaintPlane::FlowContent,
        make_grp("d", 220.0, PaintColor::rgb(99, 99, 0)),
    );
    t2.push_node(
        PaintPlane::FlowContent,
        make_grp("c", 150.0, PaintColor::rgb(0, 0, 10)),
    );
    t2.push_node(
        PaintPlane::FlowContent,
        make_grp("a", 10.0, PaintColor::rgb(10, 0, 0)),
    );
    t2.push_node(
        PaintPlane::FlowContent,
        make_grp("e", 300.0, PaintColor::rgb(0, 99, 99)),
    );

    let g1 = RetainedSceneGraph::from_scene_tree(&t1);
    let g2 = RetainedSceneGraph::from_scene_tree(&t2);
    let (patch, stats) = diff_retained_graphs(&g1, &g2, &MerkleDiffConfig::default());

    assert!(stats.matched_by_semantic_id >= 2);
    assert_eq!(patch.removed_keys.len(), 1);
    assert_eq!(patch.inserted_keys.len(), 2);

    let mut patched = g1.clone();
    apply_diff_patch(&mut patched, &patch).expect("patch applies cleanly");
    assert!(patched.validate_invariants().is_ok());
    assert_eq!(patched.root_hash, g2.root_hash);
    assert_eq!(patched.to_scene_tree(), t2);
}

#[test]
fn test_retained_session_incremental_ancestor_rehash() {
    let tree = build_large_hierarchical_tree(4, 4);
    let mut session = RetainedSceneSession::from_scene_tree(&tree);
    let grp_key = session
        .graph()
        .by_semantic_id("grp-2")
        .expect("grp-2 exists");
    let leaf_key = session.graph().get(grp_key).expect("group").children[1];

    session
        .mutate(SceneMutation::UpdateLeafCommands {
            key: leaf_key,
            commands: vec![solid_rect_cmd(
                500.0,
                500.0,
                80.0,
                30.0,
                PaintColor::rgb(0, 200, 100),
            )],
        })
        .expect("mutate leaf");

    let patch = session.commit_frame();
    assert_eq!(patch.mutations.len(), 1);
    assert_eq!(patch.old_dirty_rects.len(), 1);
    assert_eq!(patch.new_dirty_rects.len(), 1);
    assert!(patch.visited_nodes <= 5);

    // Full rebuild from materialized SceneLayerTree must yield bit-exact same root_hash!
    let rebuilt = RetainedSceneGraph::from_scene_tree(&session.graph().to_scene_tree());
    assert_eq!(session.graph().root_hash, rebuilt.root_hash);
}

// ============================================================================
// 2. SAH 2D BVH Spatial Hit-Test, Marquee & Editor Snapping Tests
// ============================================================================

#[test]
fn test_sah_bvh_point_hittest_parity_vs_brute_force_grid() {
    let mut tree = SceneLayerTree::new(0, 1000.0, 1000.0);
    // Deterministic 120-element scene spanning all 4 planes with overlaps and rotations.
    for i in 0..120usize {
        let plane = PaintPlane::ALL[i % 4];
        let x = ((i * 73) % 880) as f64 + 10.0;
        let y = ((i * 137) % 880) as f64 + 10.0;
        let w = 40.0 + ((i * 29) % 80) as f64;
        let h = 30.0 + ((i * 19) % 70) as f64;
        let cmd = if i % 5 == 0 {
            PaintCommand::DrawEllipse {
                cx: x + w * 0.5,
                cy: y + h * 0.5,
                rx: w * 0.5,
                ry: h * 0.5,
                fill: Some(PaintBrush::Solid(PaintColor::rgb(80, 120, 200))),
                stroke: None,
            }
        } else {
            solid_rect_cmd(x, y, w, h, PaintColor::rgb(50, 90, 140))
        };

        let node = if i % 7 == 0 {
            let angle = ((i % 9) as f64 - 4.0) * 12.0;
            LayerNode::Transform {
                matrix: Transform2D::rotate_around(angle.to_radians(), x + w * 0.5, y + h * 0.5),
                child: Box::new(LayerNode::leaf(vec![cmd])),
            }
        } else {
            LayerNode::leaf(vec![cmd])
        };
        tree.push_node(plane, node);
    }

    let graph = RetainedSceneGraph::from_scene_tree(&tree);
    let bvh = graph.build_bvh(BvhBuildConfig::default());
    assert_eq!(bvh.len(), 120);
    assert!(bvh.stats().leaf_count > 1);
    assert!(bvh.stats().max_depth <= 16);

    let opts = HitTestOptions::default();
    let mut total_hits = 0usize;
    // Test 20 x 20 = 400 grid points across the page: assert 100% parity with brute-force!
    for gy in 0..20 {
        for gx in 0..20 {
            let px = (gx as f64) * 50.0 + 17.5;
            let py = (gy as f64) * 50.0 + 23.25;
            let bvh_res = bvh.hit_test_point(px, py, &opts);
            let bf_res = bvh.hit_test_brute_force(px, py, &opts);
            assert_eq!(
                bvh_res.hits.len(),
                bf_res.hits.len(),
                "hit count mismatch at ({px}, {py})"
            );
            for (h1, h2) in bvh_res.hits.iter().zip(bf_res.hits.iter()) {
                assert_eq!(h1.node_key, h2.node_key);
                assert_eq!(h1.command_index, h2.command_index);
                assert_eq!(h1.plane, h2.plane);
                assert!((h1.local_point.0 - h2.local_point.0).abs() < 1e-9);
                assert!((h1.local_point.1 - h2.local_point.1).abs() < 1e-9);
            }
            // Verify strict front-to-back ordering.
            for pair in bvh_res.hits.windows(2) {
                assert!(
                    (
                        pair[0].plane as u8,
                        pair[0].paint_order,
                        pair[0].command_index
                    ) >= (
                        pair[1].plane as u8,
                        pair[1].paint_order,
                        pair[1].command_index
                    )
                );
            }
            total_hits += bvh_res.hits.len();
        }
    }
    assert!(
        total_hits > 100,
        "expected substantial hits across 400 grid points"
    );
}

#[test]
fn test_sah_bvh_rotated_and_scaled_transforms_ancestor_local_coords() {
    let mut tree = SceneLayerTree::new(0, 800.0, 800.0);
    // Outer group: translate(200, 200)
    // Inner group: rotate(45 deg) * scale(2.0, 1.0)
    // Leaf rect in local space: [0, 0, 50, 20]
    let outer_m = Transform2D::translate(200.0, 200.0);
    let inner_m = Transform2D::rotate_deg(45.0).compose(&Transform2D::scale(2.0, 1.0));
    let total_m = outer_m.compose(&inner_m);

    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(outer_m),
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Shape),
                id: Some("outer".to_string()),
                ..GroupMetadata::default()
            }),
            children: vec![LayerNode::Group {
                transform: Some(inner_m),
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Shape),
                    id: Some("inner".to_string()),
                    ..GroupMetadata::default()
                }),
                children: vec![LayerNode::leaf(vec![solid_rect_cmd(
                    0.0,
                    0.0,
                    50.0,
                    20.0,
                    PaintColor::rgb(255, 100, 0),
                )])],
            }],
        },
    );

    let graph = RetainedSceneGraph::from_scene_tree(&tree);
    let bvh = graph.build_bvh(BvhBuildConfig::default());
    let opts = HitTestOptions::default();

    // Pick a known local point (25.0, 10.0) -> transform to world space -> hit-test!
    let (wx, wy) = total_m.transform_point(25.0, 10.0);
    let hit = bvh
        .hit_test_topmost(wx, wy, &opts)
        .expect("transformed center must hit");

    assert!((hit.local_point.0 - 25.0).abs() < 1e-6);
    assert!((hit.local_point.1 - 10.0).abs() < 1e-6);

    // Ancestor stack must contain [leaf, inner, outer] with exact local coords at every level!
    assert_eq!(hit.ancestor_stack.len(), 3);
    assert_eq!(hit.ancestor_stack[1].semantic_id.as_deref(), Some("inner"));
    assert_eq!(hit.ancestor_stack[2].semantic_id.as_deref(), Some("outer"));

    let inner_lp = hit.ancestor_stack[1]
        .local_point
        .expect("inner local point");
    assert!((inner_lp.0 - 25.0).abs() < 1e-6);
    assert!((inner_lp.1 - 10.0).abs() < 1e-6);

    let expected_outer_lp = inner_m.transform_point(25.0, 10.0);
    let outer_lp = hit.ancestor_stack[2]
        .local_point
        .expect("outer local point");
    assert!((outer_lp.0 - expected_outer_lp.0).abs() < 1e-6);
    assert!((outer_lp.1 - expected_outer_lp.1).abs() < 1e-6);

    // Point in the corner of the world AABB that lies OUTSIDE the rotated rectangle MUST miss!
    let aabb = hit.world_aabb;
    assert!(
        bvh.hit_test_point(aabb.min_x + 1.0, aabb.max_y - 1.0, &opts)
            .is_empty(),
        "AABB corner outside rotated rect must NOT hit"
    );
}

#[test]
fn test_sah_bvh_clip_and_path_winding_hittest() {
    let mut tree = SceneLayerTree::new(0, 600.0, 600.0);

    // Clipped rect: rect is [0..200, 0..200], clip is [50..150, 50..150].
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::Rect(rect_px(50.0, 50.0, 100.0, 100.0)),
            child: Box::new(LayerNode::leaf(vec![solid_rect_cmd(
                0.0,
                0.0,
                200.0,
                200.0,
                PaintColor::rgb(20, 150, 20),
            )])),
        },
    );

    // Concentric two-square donut path (outer [300..500], inner [350..450] same winding):
    // Under EvenOdd, center (400, 400) is a hole (miss); under NonZero, center is filled (hit)!
    let mut donut = VectorPath::new();
    donut
        .move_to(300.0, 300.0)
        .line_to(500.0, 300.0)
        .line_to(500.0, 500.0)
        .line_to(300.0, 500.0)
        .close();
    donut
        .move_to(350.0, 350.0)
        .line_to(450.0, 350.0)
        .line_to(450.0, 450.0)
        .line_to(350.0, 450.0)
        .close();

    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![PaintCommand::FillPath {
            path: donut.clone(),
            fill_rule: FillRule::EvenOdd,
            brush: PaintBrush::Solid(PaintColor::rgb(100, 0, 200)),
        }]),
    );
    tree.push_node(
        PaintPlane::FloatOverlay,
        LayerNode::leaf(vec![PaintCommand::FillPath {
            path: donut,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(PaintColor::rgb(200, 100, 0)),
        }]),
    );

    let bvh = SpatialBvh::build_from_scene_tree(&tree, BvhBuildConfig::default());
    let opts = HitTestOptions::default();

    // Clip test: (100, 100) inside clip hits; (20, 20) outside clip misses!
    assert_eq!(bvh.hit_test_point(100.0, 100.0, &opts).len(), 1);
    assert!(bvh.hit_test_point(20.0, 20.0, &opts).is_empty());

    // Donut ring (325, 400): hits BOTH EvenOdd and NonZero.
    assert_eq!(bvh.hit_test_point(325.0, 400.0, &opts).len(), 2);

    // Donut hole center (400, 400): hits ONLY NonZero (FloatOverlay), misses EvenOdd!
    let center_hits = bvh.hit_test_point(400.0, 400.0, &opts);
    assert_eq!(center_hits.len(), 1);
    assert_eq!(center_hits.hits[0].plane, PaintPlane::FloatOverlay);
}

#[test]
fn test_sah_bvh_marquee_touch_vs_contain_parity() {
    let mut tree = SceneLayerTree::new(0, 800.0, 600.0);
    // Box A: fully inside marquee [100..300, 100..300]
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![solid_rect_cmd(
            120.0,
            120.0,
            60.0,
            60.0,
            PaintColor::BLACK,
        )]),
    );
    // Box B: partially overlapping marquee right edge [280..360, 150..220]
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![solid_rect_cmd(
            280.0,
            150.0,
            80.0,
            70.0,
            PaintColor::BLACK,
        )]),
    );
    // Box C: rotated 45 deg at (200, 250) size 40x40 (contained inside marquee)
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Transform {
            matrix: Transform2D::rotate_around(45.0_f64.to_radians(), 200.0, 250.0),
            child: Box::new(LayerNode::leaf(vec![solid_rect_cmd(
                180.0,
                230.0,
                40.0,
                40.0,
                PaintColor::BLACK,
            )])),
        },
    );
    // Box D: completely outside marquee [500..600, 400..500]
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![solid_rect_cmd(
            500.0,
            400.0,
            100.0,
            100.0,
            PaintColor::BLACK,
        )]),
    );

    let bvh = SpatialBvh::build_from_scene_tree(&tree, BvhBuildConfig::default());
    let marquee = rect_px(100.0, 100.0, 200.0, 200.0);
    let opts = HitTestOptions::default();

    let touch_bvh = bvh.query_marquee(marquee, MarqueeMode::Touch, &opts);
    let touch_bf = bvh.query_marquee_brute_force(marquee, MarqueeMode::Touch, &opts);
    assert_eq!(touch_bvh, touch_bf);
    assert_eq!(touch_bvh.len(), 3); // A, B, C

    let contain_bvh = bvh.query_marquee(marquee, MarqueeMode::Contain, &opts);
    let contain_bf = bvh.query_marquee_brute_force(marquee, MarqueeMode::Contain, &opts);
    assert_eq!(contain_bvh, contain_bf);
    assert_eq!(contain_bvh.len(), 2); // A, C (B extends outside!)
}

#[test]
fn test_sah_bvh_nearest_element_and_editor_snapping() {
    let mut tree = SceneLayerTree::new(0, 800.0, 600.0);
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![solid_rect_cmd(
            100.0,
            100.0,
            100.0,
            80.0,
            PaintColor::BLACK,
        )]),
    );
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![solid_rect_cmd(
            400.0,
            100.0,
            100.0,
            80.0,
            PaintColor::BLACK,
        )]),
    );
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![text_cmd(100.0, 300.0, "BaselineSnap", 20.0, 120.0)]),
    );

    let bvh = SpatialBvh::build_from_scene_tree(&tree, BvhBuildConfig::default());

    // Nearest 2 elements to (215, 140) -> first rect is 15px away, text is next, second rect is 185px away.
    let nearest = bvh.find_nearest_elements(215.0, 140.0, 2, 500.0);
    assert_eq!(nearest.len(), 2);
    assert!((nearest[0].distance_px - 15.0).abs() < 1e-6);
    assert!(nearest[0].distance_px < nearest[1].distance_px);

    // Snap pointer near right edge of rect 1 (x=200) and center Y (y=140):
    let snap = bvh.snap_point_to_guides(203.0, 142.0, 6.0, &SnapQueryOptions::default());
    assert!(snap.snapped_x);
    assert!(snap.snapped_y);
    assert!((snap.snapped.0 - 200.0).abs() < 1e-6);
    assert!((snap.snapped.1 - 140.0).abs() < 1e-6);
    assert!(!snap.guide_lines.is_empty());

    // Snap pointer near corner (100, 100):
    let corner_snap = bvh.snap_point_to_guides(102.0, 98.5, 5.0, &SnapQueryOptions::default());
    assert!(corner_snap.snapped_x && corner_snap.snapped_y);
    assert!((corner_snap.snapped.0 - 100.0).abs() < 1e-6);
    assert!((corner_snap.snapped.1 - 100.0).abs() < 1e-6);
    assert_eq!(corner_snap.targets[0].kind, SnapGuideKind::Corner);

    // Snap pointer near text baseline y=300:
    let base_snap = bvh.snap_point_to_guides(
        150.0,
        301.5,
        4.0,
        &SnapQueryOptions {
            snap_edges: false,
            snap_centers: false,
            snap_corners: false,
            snap_baselines: true,
            exclude_node: None,
        },
    );
    assert!(base_snap.snapped_y);
    assert!((base_snap.snapped.1 - 300.0).abs() < 1e-6);
    assert_eq!(base_snap.targets[0].kind, SnapGuideKind::Baseline);
}

// ============================================================================
// 3. Damage Coalescer & Band Decomposition Tests
// ============================================================================

#[test]
fn test_damage_coalescer_exact_band_decomposition_zero_waste() {
    // Plus-sign shaped overlap of two 100x20 and 20x100 rectangles -> exact union area = 2000 + 2000 - 400 = 3600.
    let rects = [
        rect_px(0.0, 40.0, 100.0, 20.0),
        rect_px(40.0, 0.0, 20.0, 100.0),
    ];
    let res = coalesce_damage_rects(
        &rects,
        DamageCoalescerConfig {
            max_rects: 8,
            strategy: CoalesceStrategy::BandDecomposition,
            ..DamageCoalescerConfig::default()
        },
    );

    assert!(res.are_rects_disjoint());
    assert_eq!(res.rects.len(), 3);
    assert!((res.telemetry.exact_union_area - 3600.0).abs() < 1e-6);
    assert!((res.telemetry.coalesced_area - 3600.0).abs() < 1e-6);
    assert!(res.telemetry.wasted_area < 1e-6);
    for &r in &rects {
        assert!(is_rect_covered_by(r, &res.rects));
    }
}

#[test]
fn test_damage_coalescer_max_rects_cap_and_area_optimality() {
    // 64 scattered + clustered dirty rects in 4 well-separated clusters on a 2000x2000 page.
    let mut rects = Vec::new();
    let cluster_origins = [
        (50.0, 50.0),
        (1600.0, 50.0),
        (50.0, 1600.0),
        (1600.0, 1600.0),
    ];
    for (cx, cy) in cluster_origins {
        for i in 0..16usize {
            let ox = ((i % 4) as f64) * 28.0;
            let oy = ((i / 4) as f64) * 24.0;
            rects.push(rect_px(cx + ox, cy + oy, 22.0, 18.0));
        }
    }

    let cfg = DamageCoalescerConfig {
        max_rects: 8,
        viewport: Some(rect_px(0.0, 0.0, 2000.0, 2000.0)),
        strategy: CoalesceStrategy::Hybrid,
        ..DamageCoalescerConfig::default()
    };
    let res = coalesce_damage_rects(&rects, cfg);

    assert!(
        res.rects.len() <= 8,
        "exceeded max_rects=8: {}",
        res.rects.len()
    );
    assert!(
        res.are_rects_disjoint(),
        "output rects must be non-overlapping"
    );
    for &r in &rects {
        assert!(
            is_rect_covered_by(r, &res.rects),
            "input rect {r:?} was not fully covered"
        );
    }
    // Single enclosing bbox would be ~1650 x 1650 = 2.72M px^2; optimal 4-8 rects must be < 100k px^2!
    let single_bbox_area = rect_area(res.bounding_rect.expect("has bbox"));
    assert!(
        res.telemetry.coalesced_area < single_bbox_area * 0.08,
        "coalesced area {} should be vastly smaller than single bbox {}",
        res.telemetry.coalesced_area,
        single_bbox_area
    );
    assert!(res.telemetry.coalesced_area >= res.telemetry.exact_union_area - 1e-6);
}

#[test]
fn test_damage_coalescer_viewport_clip_and_opaque_occlusion() {
    let viewport = rect_px(0.0, 0.0, 400.0, 400.0);
    let mut acc = DamageAccumulator::new(DamageCoalescerConfig {
        max_rects: 8,
        viewport: Some(viewport),
        full_viewport_area_ratio: 1.5, // disable auto-collapse for exact assertion
        ..DamageCoalescerConfig::default()
    });

    // Partially outside viewport: clipped to [0..200, 0..200] (area = 40,000).
    acc.add_rect(rect_px(-50.0, -50.0, 250.0, 250.0));
    // Completely outside viewport: ignored.
    acc.add_rect(rect_px(500.0, 500.0, 100.0, 100.0));
    // Opaque occluder punching a 100x100 hole inside [50..150, 50..150] (area = 10,000).
    acc.add_occluder(rect_px(50.0, 50.0, 100.0, 100.0));

    let res = acc.coalesce();
    assert!(res.are_rects_disjoint());
    assert_eq!(res.rects.len(), 4);
    assert!((res.telemetry.clipped_union_area - 40_000.0).abs() < 1e-6);
    assert!((res.telemetry.occluded_area - 10_000.0).abs() < 1e-6);
    assert!((res.telemetry.exact_union_area - 30_000.0).abs() < 1e-6);
    assert!(res.telemetry.wasted_area < 1e-6);

    // Full occlusion yields 0 output rects!
    acc.add_occluder(rect_px(0.0, 0.0, 200.0, 200.0));
    let fully_occluded = acc.coalesce();
    assert!(fully_occluded.is_empty());
    assert!((fully_occluded.telemetry.occluded_area - 40_000.0).abs() < 1e-6);
}

#[test]
fn test_damage_coalescer_scroll_damage_and_pixel_snap() {
    let mut acc = DamageAccumulator::new(DamageCoalescerConfig {
        max_rects: 8,
        viewport: Some(rect_px(0.0, 0.0, 500.0, 400.0)),
        pixel_snap: true,
        ..DamageCoalescerConfig::default()
    });

    // Fractional dirty rect [10.3..25.2, 20.8..30.1] snaps outward to [10..26, 20..31].
    acc.add_rect(rect_px(10.3, 20.8, 14.9, 9.3));
    let snap_res = acc.coalesce();
    assert_eq!(snap_res.rects.len(), 1);
    assert_eq!(snap_res.rects[0], rect_px(10.0, 20.0, 16.0, 11.0));

    // Scroll by (dx = -20, dy = 30) inside [0..500, 0..400] -> exposes right 20px strip + top 30px strip.
    acc.clear();
    acc.add_scroll_damage(rect_px(0.0, 0.0, 500.0, 400.0), -20.0, 30.0, false);
    let scroll_res = acc.coalesce();
    assert!(scroll_res.are_rects_disjoint());
    // Exact exposed union = 500*30 + 20*400 - 20*30 = 15000 + 8000 - 600 = 22400.
    assert!((scroll_res.telemetry.exact_union_area - 22_400.0).abs() < 1e-6);
    assert!(scroll_res.telemetry.wasted_area < 1e-6);
}

#[test]
fn test_region2d_boolean_algebra() {
    let a = Region2D::from_rects(&[rect_px(0.0, 0.0, 100.0, 100.0)]);
    let b = Region2D::from_rects(&[rect_px(50.0, 50.0, 100.0, 100.0)]);

    let u = a.union(&b);
    let i = a.intersect(&b);
    let d = a.subtract(&b);

    assert!((u.exact_area() - 17_500.0).abs() < 1e-6);
    assert!((i.exact_area() - 2_500.0).abs() < 1e-6);
    assert!((d.exact_area() - 7_500.0).abs() < 1e-6);
    assert!(d.contains_point(25.0, 25.0));
    assert!(!d.contains_point(75.0, 75.0));
}

// ============================================================================
// 4. Binary H2PS Snapshot Codec, CRC-32 & Multi-Frame Trace Replay Tests
// ============================================================================

#[test]
fn test_h2ps_crc32_ieee_standard_vector() {
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32_ieee(b""), 0x0000_0000);
}

#[test]
fn test_h2ps_bit_exact_scene_tree_roundtrip() {
    let mut tree = SceneLayerTree::new(1, 595.28, 841.89);
    tree.revision = 42;
    tree.profile = RenderProfile::Screen;
    tree.links.push(LinkAnnotation::uri(
        rect_px(10.0, 10.0, 100.0, 20.0),
        "https://example.org/spec",
    ));
    tree.links.push(LinkAnnotation::internal(
        rect_px(10.0, 40.0, 80.0, 18.0),
        3,
        25.0,
        120.5,
    ));

    let mut path = VectorPath::new();
    path.move_to(0.0, 0.0)
        .line_to(40.0, 0.0)
        .quad_to(60.0, 20.0, 40.0, 40.0)
        .cubic_to(30.0, 50.0, 10.0, 50.0, 0.0, 40.0)
        .close();

    let rich_decorations = TextDecorations {
        underline: Some(UnderlineSpec {
            style: UnderlineStyle::DoubleWave,
            color: Some(PaintColor::rgb(220, 20, 60)),
            position: UnderlinePosition::Bottom,
        }),
        strikeout: Some(StrikeoutSpec {
            style: StrikeoutStyle::Dashed,
            color: Some(PaintColor::rgb(120, 120, 120)),
        }),
        overline: Some(OverlineSpec {
            style: UnderlineStyle::Single,
            color: None,
        }),
        sym_marks: vec![SymMarkPosition {
            x: 18.0,
            y: 90.0,
            kind: SymMarkKind::DotAbove,
            size_px: 3.5,
            color: Some(PaintColor::BLACK),
        }],
        outline: TextOutlineStyle::DashDot,
        outline_color: Some(PaintColor::rgb(0, 60, 120)),
        shadow: Some(TextShadow {
            kind: TextShadowKind::Drop,
            offset_x_px: 2.0,
            offset_y_px: 2.5,
            color: PaintColor::rgba(0, 0, 0, 128),
        }),
        emboss: EmbossMode::Emboss,
        rotated: Some(RotatedText {
            angle_deg: -15.0,
            pivot_x: 100.0,
            pivot_y: 100.0,
        }),
        ruby: Some(RubyRun {
            main_text: "漢字".to_string(),
            sub_text: "한자".to_string(),
            position: RubyPosition::Top,
            align: RubyAlign::Distribute,
            sub_font_size_px: 7.0,
            sub_x: 100.0,
            sub_y: 88.0,
            sub_width_px: 24.0,
        }),
        shade_color: Some(PaintColor::rgba(255, 255, 0, 96)),
    };

    let all_commands = vec![
        PaintCommand::Save,
        PaintCommand::ConcatTransform(Transform2D::rotate_deg(12.5)),
        PaintCommand::PushClip {
            shape: ClipShape::RoundedRect {
                rect: rect_px(0.0, 0.0, 500.0, 700.0),
                rx: 8.0,
                ry: 8.0,
            },
        },
        PaintCommand::PushOpacity {
            opacity: 0.85,
            blend_mode: BlendMode::Overlay,
            isolated: true,
        },
        PaintCommand::FillRect {
            rect: rect_px(5.0, 5.0, 100.0, 50.0),
            brush: PaintBrush::LinearGradient {
                x0: 0.0,
                y0: 0.0,
                x1: 100.0,
                y1: 50.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                    GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                ],
                spread: SpreadMode::Reflect,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(120.0, 5.0, 60.0, 60.0),
            brush: PaintBrush::RadialGradient {
                cx: 150.0,
                cy: 35.0,
                r: 30.0,
                fx: 145.0,
                fy: 30.0,
                stops: vec![GradientStop::new(0.0, PaintColor::WHITE)],
                spread: SpreadMode::Repeat,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(200.0, 5.0, 60.0, 60.0),
            brush: PaintBrush::ConicalGradient {
                cx: 230.0,
                cy: 35.0,
                start_angle: 0.5,
                stops: vec![GradientStop::new(0.0, PaintColor::BLACK)],
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(270.0, 5.0, 60.0, 60.0),
            brush: PaintBrush::SquareGradient {
                rect: rect_px(270.0, 5.0, 60.0, 60.0),
                stops: vec![GradientStop::new(1.0, PaintColor::rgb(0, 128, 0))],
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(340.0, 5.0, 60.0, 60.0),
            brush: PaintBrush::HatchPattern {
                kind: HatchStyle::CrossDiagonal,
                fg: PaintColor::BLACK,
                bg: Some(PaintColor::WHITE),
                spacing_pt: 6.0,
                line_width_pt: 0.75,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(410.0, 5.0, 60.0, 60.0),
            brush: PaintBrush::ImagePattern {
                resource_id: ImageResourceId(7),
                mode: ImageFillMode::TileAll,
                opacity: 0.75,
                transform: Transform2D::scale(0.5, 0.5),
            },
        },
        PaintCommand::StrokeRect {
            rect: rect_px(10.0, 80.0, 90.0, 40.0),
            stroke: StrokeStyle {
                width: 2.0,
                dash_array: vec![4.0, 2.0],
                dash_offset: 1.0,
                cap: LineCap::Round,
                join: LineJoin::Bevel,
                miter_limit: 5.0,
            },
            color: PaintColor::rgb(30, 40, 50),
        },
        PaintCommand::StrokeLine {
            x1: 10.0,
            y1: 130.0,
            x2: 200.0,
            y2: 145.0,
            stroke: StrokeStyle::solid(1.5),
            color: PaintColor::BLACK,
            border_style: BorderLineStyle::DoubleWave,
        },
        PaintCommand::DrawEllipse {
            cx: 260.0,
            cy: 140.0,
            rx: 35.0,
            ry: 20.0,
            fill: Some(PaintBrush::Solid(PaintColor::rgba(0, 180, 255, 200))),
            stroke: Some((StrokeStyle::solid(1.0), PaintColor::BLACK)),
        },
        PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::EvenOdd,
            brush: PaintBrush::Solid(PaintColor::rgb(255, 200, 0)),
        },
        PaintCommand::StrokePath {
            path: path.clone(),
            stroke: StrokeStyle::solid(1.25),
            color: PaintColor::rgb(90, 20, 20),
        },
        PaintCommand::DrawImage {
            rect: rect_px(10.0, 180.0, 120.0, 90.0),
            resource_id: ImageResourceId(3),
            source_crop: Some(rect_px(0.0, 0.0, 64.0, 48.0)),
            opacity: 0.9,
            effect: ImageEffectSpec {
                kind: ImageEffectKind::GrayScale,
                brightness: 10,
                contrast: -5,
                alpha: 240,
                watermark: true,
            },
        },
        PaintCommand::DrawInlineImage {
            rect: rect_px(150.0, 180.0, 40.0, 40.0),
            mime: "image/png".to_string(),
            data_base64: "iVBORw0KGgo=".to_string(),
            opacity: 1.0,
        },
        PaintCommand::DrawText {
            x: 20.0,
            y: 310.0,
            text: "Clean-room Paint IR v2 한글 테스트".to_string(),
            font_family: "Batang".to_string(),
            font_resource_id: Some(FontResourceId(2)),
            font_size_px: 16.0,
            bold: true,
            italic: true,
            color: PaintColor::rgb(15, 25, 35),
            width_px: 220.0,
            ratio_percent: 105,
            spacing_percent: -3,
            decorations: Box::new(rich_decorations),
            source_id: Some(TextSourceId(99)),
            editor_only: false,
        },
        PaintCommand::DrawGlyphOutline {
            x: 260.0,
            y: 310.0,
            path: path.clone(),
            fill: Some(PaintColor::BLACK),
            stroke: Some((StrokeStyle::solid(0.5), PaintColor::rgb(255, 0, 0))),
        },
        PaintCommand::TabLeader {
            x1: 20.0,
            x2: 180.0,
            baseline_y: 340.0,
            style: BorderLineStyle::Dot,
            color: PaintColor::BLACK,
            font_size_px: 12.0,
        },
        PaintCommand::TextControlMark {
            rect: rect_px(185.0, 330.0, 8.0, 12.0),
            kind: ControlMarkKind::ParaEnd,
            color: PaintColor::rgb(100, 100, 255),
        },
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect_px(20.0, 360.0, 120.0, 18.0),
            "https://hwp2x.dev",
        )),
        PaintCommand::DebugBox {
            rect: rect_px(5.0, 5.0, 480.0, 400.0),
            label: "table#0".to_string(),
            is_table: true,
        },
        PaintCommand::PopOpacity,
        PaintCommand::PopClip,
        PaintCommand::Restore,
    ];

    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::translate(12.0, 18.0)),
            clip: Some(ClipShape::VectorPath {
                path,
                fill_rule: FillRule::NonZero,
            }),
            opacity: 0.95,
            blend_mode: BlendMode::HardLight,
            isolation: true,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Chart),
                id: Some("chart-main".to_string()),
                label: Some("Quarterly Chart".to_string()),
                z_order: 2,
                editor_only: false,
            }),
            children: vec![LayerNode::IsolationGroup {
                opacity: 0.8,
                blend_mode: BlendMode::Screen,
                metadata: Some(GroupMetadata::with_role(SemanticRole::Equation)),
                children: vec![LayerNode::leaf(all_commands)],
            }],
        },
    );

    let encoded = encode_h2ps_tree(&tree);
    assert_eq!(&encoded[0..4], &H2PS_MAGIC);

    let decoded = decode_h2ps_tree(&encoded).expect("H2PS decode succeeds");
    assert_eq!(tree, decoded);

    // Deterministic re-encoding must be byte-for-byte identical!
    let reencoded = encode_h2ps_tree(&decoded);
    assert_eq!(encoded, reencoded);
}

#[test]
fn test_h2ps_retained_graph_roundtrip_and_interning() {
    let mut tree = SceneLayerTree::new(0, 800.0, 1000.0);
    let shared_color = PaintColor::rgb(33, 66, 99);
    let shared_xform = Transform2D::translate(20.0, 10.0);

    // Emit 40 repeated text runs and rectangles sharing color, font, and transform.
    for i in 0..40 {
        let y = (i as f64) * 20.0 + 30.0;
        tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Transform {
                matrix: shared_xform,
                child: Box::new(LayerNode::leaf(vec![
                    solid_rect_cmd(10.0, y, 200.0, 16.0, shared_color),
                    text_cmd(14.0, y + 12.0, "Repeated Font & Color", 12.0, 150.0),
                ])),
            },
        );
    }

    let graph = RetainedSceneGraph::from_scene_tree(&tree);
    let encoded = encode_h2ps_graph(&graph);
    let decoded_res = decode_h2ps_snapshot(&encoded).expect("decode snapshot");

    // Interning must deduplicate 40 repeats down to 1 transform, 1 font, 2 colors!
    assert_eq!(decoded_res.intern_stats.unique_transforms, 1);
    assert_eq!(decoded_res.intern_stats.unique_fonts, 1);
    assert_eq!(decoded_res.intern_stats.unique_colors, 2);
    assert_eq!(decoded_res.intern_stats.unique_strings, 2);

    let decoded_graph = decoded_res.retained_graph.expect("graph present");
    assert_eq!(decoded_graph.root_hash, graph.root_hash);
    assert_eq!(decoded_graph.node_count(), graph.node_count());
    assert_eq!(decoded_graph.next_key, graph.next_key);
    assert!(decoded_graph.validate_invariants().is_ok());
}

#[test]
fn test_h2ps_crc32_tamper_detection_and_truncation() {
    let tree = build_large_hierarchical_tree(2, 4);
    let encoded = encode_h2ps_tree(&tree);
    assert!(decode_h2ps_tree(&encoded).is_ok());

    // Flip 1 bit in header, middle of body, and trailing CRC.
    for &pos in &[5usize, encoded.len() / 2, encoded.len() - 1] {
        let mut tampered = encoded.clone();
        tampered[pos] ^= 0x01;
        let err = decode_h2ps_tree(&tampered).expect_err("tampered payload must fail");
        assert!(
            matches!(err, SceneProError::CrcMismatch { .. }),
            "expected CrcMismatch at byte {pos}, got {err:?}"
        );
    }

    // Wrong magic.
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_h2ps_tree(&bad_magic),
        Err(SceneProError::MalformedSnapshot(_))
    ));

    // Truncated payload.
    assert!(decode_h2ps_tree(&encoded[..encoded.len() / 2]).is_err());
    assert!(decode_h2ps_tree(&encoded[..8]).is_err());

    // Appended trailing byte -> CRC fails.
    let mut extended = encoded.clone();
    extended.push(0x00);
    assert!(decode_h2ps_tree(&extended).is_err());
}

#[test]
fn test_h2ps_multi_frame_replay_trace_seek_and_step() {
    let mut tree = SceneLayerTree::new(0, 600.0, 400.0);
    tree.push_node(
        PaintPlane::MasterBackground,
        LayerNode::leaf(vec![solid_rect_cmd(
            0.0,
            0.0,
            600.0,
            400.0,
            PaintColor::WHITE,
        )]),
    );
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![solid_rect_cmd(
            20.0,
            20.0,
            50.0,
            50.0,
            PaintColor::rgb(255, 0, 0),
        )]),
    );

    let mut session = RetainedSceneSession::from_scene_tree(&tree);
    let moving_key = session
        .graph()
        .get(session.graph().plane_root(PaintPlane::FlowContent))
        .expect("flow plane")
        .children[0];

    let mut recorder = SnapshotTraceRecorder::new(4, Some(ProfilerConfig::default()));
    let mut expected_hashes = Vec::new();

    // Frame 0 (keyframe).
    recorder.record_graph(session.graph(), Some("frame-0".to_string()));
    expected_hashes.push(session.graph().root_hash);

    // Frames 1..6: animate moving_key across the page (frame 4 becomes second keyframe!).
    for step in 1..6usize {
        let nx = 20.0 + (step as f64) * 60.0;
        session
            .mutate(SceneMutation::UpdateLeafCommands {
                key: moving_key,
                commands: vec![solid_rect_cmd(
                    nx,
                    20.0 + (step as f64) * 15.0,
                    50.0,
                    50.0,
                    PaintColor::rgb(255, (step * 40) as u8, 0),
                )],
            })
            .expect("mutate animation");
        recorder.record_graph(session.graph(), Some(format!("frame-{step}")));
        expected_hashes.push(session.graph().root_hash);
    }

    assert_eq!(recorder.frame_count(), 6);
    assert_eq!(recorder.frames()[0].kind, H2psFrameKind::Keyframe);
    assert_eq!(recorder.frames()[1].kind, H2psFrameKind::Delta);
    assert_eq!(recorder.frames()[4].kind, H2psFrameKind::Keyframe);

    // Encode whole trace to binary H2PS and decode into replayer.
    let trace_bytes = recorder.encode_trace();
    let mut replayer = SnapshotTraceReplayer::decode_trace(&trace_bytes).expect("decode trace");
    assert_eq!(replayer.frame_count(), 6);
    assert_eq!(replayer.current_graph().root_hash, expected_hashes[0]);

    // Step forward through every frame.
    for (idx, &expected) in expected_hashes.iter().enumerate().skip(1) {
        let root_hash = replayer
            .step_forward()
            .expect("step forward")
            .expect("has next frame")
            .root_hash;
        assert_eq!(replayer.current_frame_index(), idx);
        assert_eq!(root_hash, expected);
        assert!(!replayer.current_damage().is_empty());
        assert!(replayer.current_profile().is_some());
    }
    assert!(replayer.step_forward().expect("at end").is_none());

    // Random-access backward seek & step backward.
    let g2 = replayer.seek(2).expect("seek to frame 2");
    assert_eq!(g2.root_hash, expected_hashes[2]);
    let g1 = replayer
        .step_backward()
        .expect("step backward")
        .expect("frame 1");
    assert_eq!(g1.root_hash, expected_hashes[1]);
    let g5 = replayer.seek(5).expect("seek to frame 5");
    assert_eq!(g5.root_hash, expected_hashes[5]);
}

// ============================================================================
// 5. Overdraw Grid & Scene Complexity Profiler Tests
// ============================================================================

#[test]
fn test_complexity_profiler_overdraw_grid_accuracy_and_print_profile() {
    let mut tree = SceneLayerTree::new(0, 400.0, 400.0);

    // Layer 1: Full-page background (covers 100% of 400x400 -> +1 on all 64x64 cells).
    tree.push_node(
        PaintPlane::MasterBackground,
        LayerNode::leaf(vec![solid_rect_cmd(
            0.0,
            0.0,
            400.0,
            400.0,
            PaintColor::WHITE,
        )]),
    );

    // Layers 2, 3, 4: Three stacked overlapping rects covering exact top-left quadrant [0..200, 0..200] (25% of page).
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::Rect(rect_px(0.0, 0.0, 200.0, 200.0)),
            child: Box::new(LayerNode::Clip {
                shape: ClipShape::Rect(rect_px(0.0, 0.0, 200.0, 200.0)),
                child: Box::new(LayerNode::leaf(vec![
                    solid_rect_cmd(0.0, 0.0, 200.0, 200.0, PaintColor::rgba(255, 0, 0, 128)),
                    solid_rect_cmd(0.0, 0.0, 200.0, 200.0, PaintColor::rgba(0, 255, 0, 128)),
                    solid_rect_cmd(0.0, 0.0, 200.0, 200.0, PaintColor::rgba(0, 0, 255, 128)),
                ])),
            }),
        },
    );

    // Text run with 16 glyphs (area = 400*400 = 160,000 px^2 -> density = 16 * 10,000 / 160,000 = 1.0 glyph / 10k px^2).
    // Place it inside a tiny rect or in the bottom-right quadrant; wait, check exact draw count & glyph density!
    tree.push_node(
        PaintPlane::PageForeground,
        LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata::default().editor_only()),
            children: vec![LayerNode::leaf(vec![PaintCommand::DebugBox {
                rect: rect_px(200.0, 200.0, 200.0, 200.0),
                label: "editor-grid".to_string(),
                is_table: false,
            }])],
        },
    );

    // Print profile excludes the editor_only DebugBox!
    let print_prof = profile_scene_tree(
        &tree,
        &ProfilerConfig {
            grid_cols: 64,
            grid_rows: 64,
            profile: RenderProfile::Print,
            count_zero_opacity: false,
        },
    );

    assert_eq!(print_prof.draw_call_count, 4);
    assert_eq!(print_prof.max_clip_depth, 2);
    // Exact overdraw math: 75% of cells have 1 layer, 25% of cells have 4 layers -> avg = 0.75*1 + 0.25*4 = 1.75!
    assert_eq!(print_prof.peak_overdraw, 4);
    assert!(
        (print_prof.overdraw_factor - 1.75).abs() < 1e-6,
        "expected exact 1.75 overdraw factor, got {}",
        print_prof.overdraw_factor
    );
    assert!((print_prof.overdraw_factor_page - 1.75).abs() < 1e-6);
    assert!((print_prof.covered_cell_ratio - 1.0).abs() < 1e-6);

    let hotspots = print_prof.heatmap.hotspot_cells(4);
    assert_eq!(hotspots.len(), 4);
    assert_eq!(hotspots[0].layer_count, 4);
    assert!(!print_prof.heatmap.render_ascii().is_empty());

    // Screen profile INCLUDES the editor_only DebugBox (adds +1 on bottom-right 25% -> avg = 2.00)!
    let screen_prof = profile_scene_tree(
        &tree,
        &ProfilerConfig {
            grid_cols: 64,
            grid_rows: 64,
            profile: RenderProfile::Screen,
            count_zero_opacity: false,
        },
    );
    assert_eq!(screen_prof.draw_call_count, 5);
    assert!((screen_prof.overdraw_factor - 2.0).abs() < 1e-6);

    // Verify glyph density calculation separately on a clean text tree.
    let mut text_tree = SceneLayerTree::new(0, 400.0, 400.0);
    text_tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::leaf(vec![text_cmd(
            20.0,
            40.0,
            "0123456789ABCDEF", // 16 glyphs on 160,000 px^2 => 1.0 per 10k px^2
            14.0,
            140.0,
        )]),
    );
    let text_prof = profile_scene_tree(&text_tree, &ProfilerConfig::default());
    assert_eq!(text_prof.total_glyph_count, 16);
    assert_eq!(text_prof.text_run_count, 1);
    assert!((text_prof.glyph_density_per_10k_px2 - 1.0).abs() < 1e-6);
}

// ============================================================================
// 6. Full Integrated Wave 20 Pipeline Test
// ============================================================================

#[test]
fn test_end_to_end_edit_diff_coalesce_hittest_snapshot_pipeline() {
    let mut initial = SceneLayerTree::new(0, 800.0, 600.0);
    initial.push_node(
        PaintPlane::MasterBackground,
        LayerNode::leaf(vec![solid_rect_cmd(
            0.0,
            0.0,
            800.0,
            600.0,
            PaintColor::WHITE,
        )]),
    );
    for i in 0..8 {
        initial.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform: Some(Transform2D::translate(40.0, 40.0 + (i as f64) * 65.0)),
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Paragraph),
                    id: Some(format!("para-{i}")),
                    ..GroupMetadata::default()
                }),
                children: vec![LayerNode::leaf(vec![
                    solid_rect_cmd(0.0, 0.0, 300.0, 50.0, PaintColor::rgb(235, 240, 250)),
                    text_cmd(10.0, 30.0, "Interactive paragraph", 14.0, 180.0),
                ])],
            },
        );
    }

    let mut session = RetainedSceneSession::from_scene_tree(&initial);
    let mut recorder = SnapshotTraceRecorder::new(8, Some(ProfilerConfig::default()));
    recorder.record_graph(session.graph(), Some("initial".to_string()));

    // Edit paragraph 3: move it right by 100px and change its fill color.
    let p3_key = session.graph().by_semantic_id("para-3").expect("para-3");
    let p3_leaf = session.graph().get(p3_key).expect("group").children[0];
    session
        .mutate(SceneMutation::UpdateTransform {
            key: p3_key,
            transform: Some(Transform2D::translate(140.0, 40.0 + 3.0 * 65.0)),
        })
        .expect("move para-3");
    session
        .mutate(SceneMutation::UpdateLeafCommands {
            key: p3_leaf,
            commands: vec![
                solid_rect_cmd(0.0, 0.0, 300.0, 50.0, PaintColor::rgb(255, 230, 180)),
                text_cmd(10.0, 30.0, "Edited paragraph!", 14.0, 160.0),
            ],
        })
        .expect("edit para-3 leaf");

    let patch = session.commit_frame();
    recorder.record_graph(session.graph(), Some("edited".to_string()));

    // Coalesce emitted dirty rects within page viewport.
    let mut dmg = DamageAccumulator::new(DamageCoalescerConfig {
        max_rects: 8,
        viewport: Some(rect_px(0.0, 0.0, 800.0, 600.0)),
        pixel_snap: true,
        ..DamageCoalescerConfig::default()
    });
    dmg.add_patch(&patch);
    let coalesced = dmg.coalesce();
    assert!(!coalesced.is_empty());
    assert!(coalesced.len() <= 8);
    assert!(coalesced.are_rects_disjoint());

    // Build SAH BVH on updated scene and hit-test the moved paragraph's new location!
    let bvh = session.graph().build_bvh(BvhBuildConfig::default());
    let hit = bvh
        .hit_test_topmost(200.0, 40.0 + 3.0 * 65.0 + 25.0, &HitTestOptions::default())
        .expect("hits moved para-3");
    assert_eq!(hit.semantic_id.as_deref(), Some("para-3"));
    assert!((hit.local_point.0 - 60.0).abs() < 1e-6);

    // Serialize & replay trace, verifying frame 1 matches session's final graph hash.
    let bytes = recorder.encode_trace();
    let mut replayer = SnapshotTraceReplayer::decode_trace(&bytes).expect("decode trace");
    let frame1 = replayer.seek(1).expect("seek frame 1");
    assert_eq!(frame1.root_hash, session.graph().root_hash);
    assert!(session.graph().stats().total_commands > 0);
}

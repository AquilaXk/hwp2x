//! Comprehensive unit test suite for `renderer::layout_v2::compositor` (18 tests).
//!
//! Covers:
//! 1. Canonical 12-plane z-ordering
//! 2. `u16` bitmask visibility filtering
//! 3. Wrap placement routing (`BehindText`, `Square`, `Tight`, `InFrontOfText`) & anchor tie-breaking
//! 4. Group container z-order/plane/transform/opacity inheritance & nested shape flattening
//! 5. Topological z-order constraints & deterministic cycle breaking
//! 6. Single opaque occluder culling vs translucent preservation
//! 7. Multi-occluder 2D union sweepline culling
//! 8. Collision-free vertical stacking of overlapping margin memos (`메모`) + cubic Bezier leaders
//! 9. Dynamic footnote separator rules & multi-page footnote continuation splitting
//! 10. Line-number gutter & adjacent revision-bar (`변경 추적 세로선`) merging
//! 11. Page border `Paper` vs `BodyMargin` geometry (with header/footer inclusion)
//! 12. Double / triple / wave / dash page borders & corner miter/round/bevel joins
//! 13. Background image stretched / zoom / tiled / aligned modes
//! 14. Diagonal & tiled text + image watermarks with opacity & rotation
//! 15. Security copy-prevention dot-pattern stamps (`VoidTextMask`, `MicroDotGrid`, matrix)
//! 16. Hierarchical clip-stack exact axis-aligned rect intersection collapse
//! 17. Off-page culling, empty clip pruning, & automatic clip-stack balance repair
//! 18. Full 12-plane composed page structural validation via `validate_scene_tree`

use super::*;
use crate::paint::{
    BlendMode, BorderLineStyle, ClipShape, HatchStyle, ImageFillMode, ImageResourceId,
    LinkAnnotation, PaintBrush, PaintColor, PaintCommand, PathVerb, RenderProfile, TextDecorations,
    Transform2D, validate_scene_tree,
};

fn solid_fill_cmd(x: f64, y: f64, w: f64, h: f64, color: PaintColor) -> PaintCommand {
    PaintCommand::FillRect {
        rect: rect_px(x, y, w, h),
        brush: PaintBrush::Solid(color),
    }
}

fn text_cmd(x: f64, y: f64, text: &str, size: f64, color: PaintColor) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.to_string(),
        font_family: "Malgun Gothic".to_string(),
        font_resource_id: None,
        font_size_px: size,
        bold: false,
        italic: false,
        color,
        width_px: (text.chars().count() as f64) * size * 0.75,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn test_twelve_plane_canonical_z_ordering() {
    // Submit batches for all 12 CompositionPlanes in reverse order; each plane emits a uniquely
    // tagged PaintColor::rgb(plane_index, 100, 200) so we can verify exact back-to-front order.
    let mut spec = PageCompositionSpec::a4(0);
    spec.paper_color = PaintColor::TRANSPARENT;

    for &plane in CompositionPlane::ALL.iter().rev() {
        let marker_color = PaintColor::rgb(plane.index() as u8, 100, 200);
        spec.add_plane_batch(PlaneCommandBatch::new(
            format!("plane-{}", plane.label()),
            plane,
            vec![solid_fill_cmd(100.0, 100.0, 40.0, 40.0, marker_color)],
        ));
    }

    let compositor = PageCompositor::new();
    let composed = compositor.compose(&spec);

    assert_eq!(composed.stats.total_planes_evaluated, 12);
    assert_eq!(composed.stats.visible_planes, 12);
    assert_eq!(composed.stats.hidden_planes, 0);

    let flat = composed.scene.flatten_to_commands();
    let observed_plane_indices: Vec<usize> = flat
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::FillRect {
                brush: PaintBrush::Solid(c),
                ..
            } if c.g == 100 && c.b == 200 => Some(usize::from(c.r)),
            _ => None,
        })
        .collect();

    let expected: Vec<usize> = (0..CompositionPlane::COUNT).collect();
    assert_eq!(observed_plane_indices, expected);
    assert!(composed.validate(None).is_valid());
}

#[test]
fn test_visibility_bitmask_filtering() {
    let mut spec = PageCompositionSpec::a4(0);
    spec.paper_color = PaintColor::WHITE;

    for plane in CompositionPlane::ALL {
        let marker = PaintColor::rgb(plane.index() as u8, 55, 77);
        spec.add_plane_batch(PlaneCommandBatch::new(
            plane.label(),
            plane,
            vec![solid_fill_cmd(120.0, 120.0, 30.0, 30.0, marker)],
        ));
    }

    // Hide WatermarkBehind (3), MarginAnnotations (9), and CropBleedMarks (11).
    let mask = PlaneVisibilityMask::all()
        .without(CompositionPlane::WatermarkBehind)
        .without(CompositionPlane::MarginAnnotations)
        .without(CompositionPlane::CropBleedMarks);
    assert_eq!(mask.count_visible(), 9);
    assert!(!mask.is_visible(CompositionPlane::WatermarkBehind));
    assert!(!mask.is_visible(CompositionPlane::MarginAnnotations));
    assert!(!mask.is_visible(CompositionPlane::CropBleedMarks));

    spec.visibility_mask = mask;
    let composed = PageCompositor::new().compose(&spec);

    assert_eq!(composed.stats.visible_planes, 9);
    assert_eq!(composed.stats.hidden_planes, 3);

    let hidden_summary = composed
        .plane_summary(CompositionPlane::MarginAnnotations)
        .expect("MarginAnnotations summary present");
    assert!(!hidden_summary.visible);
    assert_eq!(hidden_summary.emitted_commands, 0);

    let flat = composed.scene.flatten_to_commands();
    let emitted_planes: Vec<usize> = flat
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::FillRect {
                brush: PaintBrush::Solid(c),
                ..
            } if c.g == 55 && c.b == 77 => Some(usize::from(c.r)),
            _ => None,
        })
        .collect();

    assert_eq!(emitted_planes, vec![0, 1, 2, 4, 5, 6, 7, 8, 10]);
    assert!(composed.validate(None).is_valid());
}

#[test]
fn test_z_plane_wrap_modes_and_anchor_tie_breaking() {
    let solver = ZPlaneSolver::new(ZPlaneSolverConfig {
        enable_occlusion_culling: false,
        ..ZPlaneSolverConfig::default()
    });

    let items = [
        FloatingObjectInput::new(
            10,
            FloatWrapPlacement::InFrontOfText,
            5,
            rect_px(10.0, 10.0, 50.0, 50.0),
            vec![solid_fill_cmd(
                10.0,
                10.0,
                50.0,
                50.0,
                PaintColor::rgb(200, 0, 0),
            )],
        )
        .with_anchor(AnchorOrder::new(2, 0, 0, 0)),
        FloatingObjectInput::new(
            20,
            FloatWrapPlacement::BehindText,
            100,
            rect_px(10.0, 10.0, 50.0, 50.0),
            vec![solid_fill_cmd(
                10.0,
                10.0,
                50.0,
                50.0,
                PaintColor::rgb(0, 200, 0),
            )],
        )
        .with_anchor(AnchorOrder::new(5, 0, 0, 0)),
        // Two Square/Tight objects with identical z=0, broken strictly by AnchorOrder.
        FloatingObjectInput::new(
            30,
            FloatWrapPlacement::Tight,
            0,
            rect_px(80.0, 10.0, 40.0, 40.0),
            vec![solid_fill_cmd(
                80.0,
                10.0,
                40.0,
                40.0,
                PaintColor::rgb(0, 0, 200),
            )],
        )
        .with_anchor(AnchorOrder::new(3, 1, 10, 0)),
        FloatingObjectInput::new(
            40,
            FloatWrapPlacement::Square,
            0,
            rect_px(130.0, 10.0, 40.0, 40.0),
            vec![solid_fill_cmd(
                130.0,
                10.0,
                40.0,
                40.0,
                PaintColor::rgb(0, 128, 200),
            )],
        )
        .with_anchor(AnchorOrder::new(1, 2, 0, 0)),
    ];

    let solution = solver.solve(&items, &[]);
    let order: Vec<(u64, CompositionPlane)> =
        solution.items.iter().map(|it| (it.id, it.plane)).collect();

    assert_eq!(
        order,
        vec![
            (20, CompositionPlane::BodyBehindFloats),
            (40, CompositionPlane::BodyTextAndTables),
            (30, CompositionPlane::BodyTextAndTables),
            (10, CompositionPlane::BodyFrontFloats),
        ]
    );
}

#[test]
fn test_z_plane_group_inheritance_and_nested_flattening() {
    let solver = ZPlaneSolver::new(ZPlaneSolverConfig {
        enable_occlusion_culling: false,
        ..ZPlaneSolverConfig::default()
    });

    // Group container at z=10, translated by (50, 25), opacity 0.8, BehindText plane.
    let child_back = FloatingObjectInput::new(
        101,
        FloatWrapPlacement::InFrontOfText, // should inherit BehindText from group
        -2,
        rect_px(0.0, 0.0, 40.0, 30.0),
        vec![solid_fill_cmd(
            0.0,
            0.0,
            40.0,
            30.0,
            PaintColor::rgb(10, 20, 30),
        )],
    )
    .with_opacity(0.5);

    let child_front = FloatingObjectInput::new(
        102,
        FloatWrapPlacement::InFrontOfText,
        3,
        rect_px(10.0, 5.0, 20.0, 20.0),
        vec![solid_fill_cmd(
            10.0,
            5.0,
            20.0,
            20.0,
            PaintColor::rgb(40, 50, 60),
        )],
    )
    .with_transform(Transform2D::translate(5.0, 10.0));

    let group = FloatingObjectInput::group(
        100,
        FloatWrapPlacement::BehindText,
        10,
        rect_px(0.0, 0.0, 100.0, 100.0),
        vec![child_front, child_back],
    )
    .with_transform(Transform2D::translate(50.0, 25.0))
    .with_opacity(0.8);

    // Independent sibling in BehindText at z=11 should paint strictly after both group children.
    let sibling_after = FloatingObjectInput::new(
        200,
        FloatWrapPlacement::BehindText,
        11,
        rect_px(200.0, 200.0, 30.0, 30.0),
        vec![solid_fill_cmd(200.0, 200.0, 30.0, 30.0, PaintColor::BLACK)],
    );

    let solution = solver.solve(&[sibling_after, group], &[]);
    assert_eq!(solution.stats.max_group_depth, 1);
    assert_eq!(solution.stats.flattened_leaf_nodes, 3);

    let ids: Vec<u64> = solution.items.iter().map(|i| i.id).collect();
    assert_eq!(ids, vec![101, 102, 200]);

    let item_101 = &solution.items[0];
    assert_eq!(item_101.plane, CompositionPlane::BodyBehindFloats);
    assert_eq!(item_101.root_group_id, Some(100));
    assert!(approx_eq(item_101.world_bounds.x, 50.0, 1e-6));
    assert!(approx_eq(item_101.world_bounds.y, 25.0, 1e-6));
    assert!(approx_eq(f64::from(item_101.effective_opacity), 0.4, 1e-5));

    let item_102 = &solution.items[1];
    assert!(approx_eq(item_102.world_bounds.x, 65.0, 1e-6));
    assert!(approx_eq(item_102.world_bounds.y, 40.0, 1e-6));
}

#[test]
fn test_z_plane_topological_constraints_and_cycle_breaking() {
    let solver = ZPlaneSolver::new(ZPlaneSolverConfig {
        enable_occlusion_culling: false,
        ..ZPlaneSolverConfig::default()
    });

    // Numeric z wants 1 -> 2 -> 3, but constraints force 3 -> 1 and 2 <-> 3 cycle.
    let a = FloatingObjectInput::new(
        1,
        FloatWrapPlacement::InFrontOfText,
        1,
        rect_px(10.0, 10.0, 20.0, 20.0),
        vec![solid_fill_cmd(10.0, 10.0, 20.0, 20.0, PaintColor::BLACK)],
    );
    let b = FloatingObjectInput::new(
        2,
        FloatWrapPlacement::InFrontOfText,
        2,
        rect_px(40.0, 10.0, 20.0, 20.0),
        vec![solid_fill_cmd(40.0, 10.0, 20.0, 20.0, PaintColor::BLACK)],
    );
    let c = FloatingObjectInput::new(
        3,
        FloatWrapPlacement::InFrontOfText,
        3,
        rect_px(70.0, 10.0, 20.0, 20.0),
        vec![solid_fill_cmd(70.0, 10.0, 20.0, 20.0, PaintColor::BLACK)],
    );

    // Acyclic topological override: force 3 before 1.
    let acyclic = solver.solve(
        &[a.clone(), b.clone(), c.clone()],
        &[ZOrderConstraint::new(
            3,
            1,
            ConstraintReason::CaptionFollowsTarget,
        )],
    );
    assert_eq!(acyclic.stats.cycles_broken, 0);
    let acyclic_ids: Vec<u64> = acyclic.items.iter().map(|i| i.id).collect();
    let pos_3 = acyclic_ids.iter().position(|&id| id == 3).unwrap();
    let pos_1 = acyclic_ids.iter().position(|&id| id == 1).unwrap();
    assert!(pos_3 < pos_1);

    // Cyclic constraints: 1 -> 2 -> 3 -> 1 must break deterministically with all 3 nodes emitted.
    let cyclic = solver.solve(
        &[a, b, c],
        &[
            ZOrderConstraint::new(1, 2, ConstraintReason::ExplicitDependency),
            ZOrderConstraint::new(2, 3, ConstraintReason::ExplicitDependency),
            ZOrderConstraint::new(3, 1, ConstraintReason::ExplicitDependency),
        ],
    );
    assert_eq!(cyclic.items.len(), 3);
    assert!(cyclic.stats.cycles_broken >= 1);
    assert!(!cyclic.broken_cycle_edges.is_empty());
}

#[test]
fn test_opaque_single_occluder_culling() {
    let solver = ZPlaneSolver::new(ZPlaneSolverConfig::default());

    let lower = FloatingObjectInput::new(
        1,
        FloatWrapPlacement::InFrontOfText,
        1,
        rect_px(100.0, 100.0, 80.0, 60.0),
        vec![solid_fill_cmd(
            100.0,
            100.0,
            80.0,
            60.0,
            PaintColor::rgb(255, 0, 0),
        )],
    );
    let opaque_cover = FloatingObjectInput::new(
        2,
        FloatWrapPlacement::InFrontOfText,
        2,
        rect_px(90.0, 90.0, 120.0, 100.0),
        vec![solid_fill_cmd(
            90.0,
            90.0,
            120.0,
            100.0,
            PaintColor::rgb(0, 0, 255),
        )],
    );
    // Separate lower item covered only by a translucent overlay must NOT be culled.
    let lower_visible = FloatingObjectInput::new(
        3,
        FloatWrapPlacement::InFrontOfText,
        1,
        rect_px(300.0, 100.0, 80.0, 60.0),
        vec![solid_fill_cmd(
            300.0,
            100.0,
            80.0,
            60.0,
            PaintColor::rgb(0, 255, 0),
        )],
    );
    let translucent_cover = FloatingObjectInput::new(
        4,
        FloatWrapPlacement::InFrontOfText,
        2,
        rect_px(290.0, 90.0, 120.0, 100.0),
        vec![solid_fill_cmd(
            290.0,
            90.0,
            120.0,
            100.0,
            PaintColor::rgba(0, 0, 0, 128),
        )],
    );

    let solution = solver.solve(
        &[lower, opaque_cover, lower_visible, translucent_cover],
        &[],
    );

    assert_eq!(solution.stats.occluded_items_culled, 1);
    assert_eq!(solution.culled_ids, vec![1]);

    let item_1 = solution.items.iter().find(|i| i.id == 1).unwrap();
    assert!(item_1.occluded);
    assert_eq!(item_1.occluded_by, Some(2));

    let item_3 = solution.items.iter().find(|i| i.id == 3).unwrap();
    assert!(!item_3.occluded);
    assert_eq!(solution.stats.overlap_pairs_detected, 2);
}

#[test]
fn test_opaque_multi_occluder_union_sweepline_culling() {
    let solver = ZPlaneSolver::new(ZPlaneSolverConfig::default());

    // Target box [100..200, 100..200] behind two side-by-side opaque halves [100..150] & [150..200].
    let target = FloatingObjectInput::new(
        10,
        FloatWrapPlacement::InFrontOfText,
        1,
        rect_px(100.0, 100.0, 100.0, 100.0),
        vec![solid_fill_cmd(
            100.0,
            100.0,
            100.0,
            100.0,
            PaintColor::rgb(255, 0, 0),
        )],
    );
    let left_half = FloatingObjectInput::new(
        11,
        FloatWrapPlacement::InFrontOfText,
        2,
        rect_px(100.0, 100.0, 50.0, 100.0),
        vec![solid_fill_cmd(
            100.0,
            100.0,
            50.0,
            100.0,
            PaintColor::rgb(0, 100, 200),
        )],
    );
    let right_half = FloatingObjectInput::new(
        12,
        FloatWrapPlacement::InFrontOfText,
        3,
        rect_px(150.0, 100.0, 50.0, 100.0),
        vec![solid_fill_cmd(
            150.0,
            100.0,
            50.0,
            100.0,
            PaintColor::rgb(0, 120, 220),
        )],
    );

    let full_union = solver.solve(&[target.clone(), left_half.clone(), right_half], &[]);
    assert_eq!(full_union.stats.occluded_items_culled, 1);
    assert_eq!(full_union.culled_ids, vec![10]);

    // Now leave a 2px uncovered sliver at [150..152]: target MUST NOT be culled!
    let gapped_right = FloatingObjectInput::new(
        13,
        FloatWrapPlacement::InFrontOfText,
        3,
        rect_px(152.0, 100.0, 48.0, 100.0),
        vec![solid_fill_cmd(
            152.0,
            100.0,
            48.0,
            100.0,
            PaintColor::rgb(0, 120, 220),
        )],
    );
    let partial_union = solver.solve(&[target, left_half, gapped_right], &[]);
    assert_eq!(partial_union.stats.occluded_items_culled, 0);
    assert!(partial_union.culled_ids.is_empty());
}

#[test]
fn test_overlapping_margin_memo_non_collision_stacking() {
    let margins = PageMarginsPx::default_a4();
    let content = margins.content_rect(793.7, 1122.5);

    // 6 margin memos clustered tightly near identical anchor Y coordinates (including near bottom).
    let items = vec![
        MarginMemoItem::new(
            1,
            "Kim",
            vec!["First comment".into(), "Line 2".into()],
            620.0,
            200.0,
        ),
        MarginMemoItem::new(2, "Lee", vec!["Overlapping anchor".into()], 610.0, 202.0),
        MarginMemoItem::new(3, "Park", vec!["Third tightly packed".into()], 615.0, 204.0),
        MarginMemoItem::new(4, "Choi", vec!["Fourth comment".into()], 605.0, 205.0),
        MarginMemoItem::new(5, "Jung", vec!["Near bottom A".into()], 625.0, 960.0),
        MarginMemoItem::new(6, "Han", vec!["Near bottom B".into()], 630.0, 965.0),
    ];

    let memo_spec = MarginMemoSpec {
        min_gap_px: 6.0,
        items,
        ..MarginMemoSpec::default()
    };

    let placed = solve_memo_stacking(0, 793.7, content, &memo_spec);
    assert_eq!(placed.len(), 6);

    // Verify zero vertical collisions and exact min_gap_px separation across all consecutive boxes.
    for pair in placed.windows(2) {
        let top_bottom = rect_bottom(pair[0].box_rect);
        let next_top = pair[1].box_rect.y;
        assert!(
            next_top >= top_bottom + memo_spec.min_gap_px - 1e-4,
            "memo {} (bottom={top_bottom}) collided with memo {} (top={next_top})",
            pair[0].id,
            pair[1].id
        );
    }

    // Verify all boxes stay inside vertical content bounds and carry valid cubic Bezier leaders.
    for pb in &placed {
        assert!(pb.box_rect.y >= content.y - 1e-4);
        assert!(rect_bottom(pb.box_rect) <= rect_bottom(content) + 1e-4);
        assert!(
            pb.leader_path
                .verbs
                .iter()
                .any(|v| matches!(v, PathVerb::CubicTo { .. })),
            "memo {} leader path must contain a cubic Bezier curve",
            pb.id
        );
        assert!(pb.leader_path.is_finite());
    }
}

#[test]
fn test_footnote_separator_and_multipage_continuation_split() {
    // Build a long 6-line footnote whose total height exceeds page 0's 70px footnote budget.
    let long_lines: Vec<FootnoteLine> = (1..=6)
        .map(|i| FootnoteLine::simple(format!("Footnote line {i}: detailed citation text."), 10.0))
        .collect();
    let long_note = FootnoteEntry::new(1, "1)", long_lines);

    let mut page0 = PageCompositionSpec::a4(0);
    page0.marginalia.footnotes = FootnoteAreaSpec {
        max_area_height_px: 70.0,
        min_orphan_lines: 2,
        min_widow_lines: 2,
        separator: FootnoteSeparatorSpec {
            width: FootnoteSeparatorWidth::ShortLeft,
            style: BorderLineStyle::Solid,
            stroke_width_px: 0.75,
            ..FootnoteSeparatorSpec::default()
        },
        continuation_separator: Some(FootnoteSeparatorSpec {
            width: FootnoteSeparatorWidth::FullWidth,
            style: BorderLineStyle::DoubleSlim,
            stroke_width_px: 1.5,
            ..FootnoteSeparatorSpec::continuation_default()
        }),
        footnotes: vec![long_note],
        ..FootnoteAreaSpec::default()
    };

    let mut page1 = PageCompositionSpec::a4(1);
    page1.marginalia.footnotes.max_area_height_px = 200.0;
    page1.marginalia.footnotes.continuation_separator =
        page0.marginalia.footnotes.continuation_separator;

    let compositor = PageCompositor::new();
    let pages = compositor.compose_document(&[page0, page1]);
    assert_eq!(pages.len(), 2);

    // Page 0 placed head lines and emitted an overflow continuation packet.
    assert_eq!(pages[0].marginalia_layout.placed_footnote_count, 1);
    assert!(!pages[0].marginalia_layout.used_continuation_separator);
    let overflow = pages[0]
        .footnote_overflow
        .as_ref()
        .expect("page 0 must emit FootnoteContinuationPacket");
    assert!(overflow.remaining_line_count() >= 2);
    assert!(
        pages[0]
            .diagnostics
            .iter()
            .any(|d| d.kind == CompositorDiagnosticKind::FootnoteOverflowDeferred)
    );

    // Page 1 automatically consumed carryover with full-width DoubleSlim continuation separator.
    assert!(pages[1].marginalia_layout.used_continuation_separator);
    assert_eq!(pages[1].marginalia_layout.placed_footnote_count, 1);
    assert!(pages[1].footnote_overflow.is_none());

    // DoubleSlim continuation separator emits at least 2 parallel StrokeLine passes.
    let stroke_lines_p1 = pages[1]
        .marginalia_layout
        .footnote_endnote_commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::StrokeLine { .. }))
        .count();
    assert!(stroke_lines_p1 >= 2);
    assert!(pages[0].validate(None).is_valid());
    assert!(pages[1].validate(None).is_valid());
}

#[test]
fn test_line_number_gutter_and_merged_revision_bars() {
    let margins = PageMarginsPx::default_a4();
    let spec = MarginaliaSpec {
        line_numbers: LineNumberGutterSpec {
            enabled: true,
            side: LineNumberSide::Left,
            restart_mode: LineNumberRestartMode::EachPage,
            start_number: 1,
            step: 2,
            entries: (0..6)
                .map(|i| LineNumberEntry {
                    line_index: i,
                    baseline_y: 160.0 + f64::from(i) * 18.0,
                    column_x: None,
                })
                .collect(),
            ..LineNumberGutterSpec::default()
        },
        // Three contiguous Insertion spans (gap <= 4px) should merge into 1 bar;
        // one separate Deletion span below remains distinct.
        revision_bars: RevisionBarSpec {
            enabled: true,
            default_side: RevisionBarSide::Left,
            merge_gap_px: 4.0,
            spans: vec![
                RevisionBarSpan {
                    y_top: 150.0,
                    y_bottom: 168.0,
                    kind: RevisionKind::Insertion,
                    color: None,
                    author: Some("Alice".into()),
                    side_override: None,
                },
                RevisionBarSpan {
                    y_top: 170.0,
                    y_bottom: 188.0,
                    kind: RevisionKind::Insertion,
                    color: None,
                    author: Some("Alice".into()),
                    side_override: None,
                },
                RevisionBarSpan {
                    y_top: 190.0,
                    y_bottom: 208.0,
                    kind: RevisionKind::Insertion,
                    color: None,
                    author: Some("Alice".into()),
                    side_override: None,
                },
                RevisionBarSpan {
                    y_top: 260.0,
                    y_bottom: 290.0,
                    kind: RevisionKind::Deletion,
                    color: None,
                    author: Some("Bob".into()),
                    side_override: None,
                },
            ],
            ..RevisionBarSpec::default()
        },
        ..MarginaliaSpec::default()
    };

    let result = compose_marginalia(0, 793.7, 1122.5, &margins, &spec);

    // Lines 1..=6 with step=2 emits labels 2, 4, 6 -> 3 labels.
    assert_eq!(result.emitted_line_number_count, 3);
    // 3 contiguous insertion spans merged into 1 bar + 1 deletion bar = 2 total bars.
    assert_eq!(result.merged_revision_bars.len(), 2);

    let ins_bar = result
        .merged_revision_bars
        .iter()
        .find(|b| b.kind == RevisionKind::Insertion)
        .expect("merged insertion bar");
    assert_eq!(ins_bar.merged_count, 3);
    assert!(approx_eq(ins_bar.y_top, 150.0, 1e-6));
    assert!(approx_eq(ins_bar.y_bottom, 208.0, 1e-6));
}

#[test]
fn test_page_border_paper_vs_body_margin_geometry() {
    let margins = PageMarginsPx {
        top: 60.0,
        right: 80.0,
        bottom: 60.0,
        left: 80.0,
        header: 40.0,
        footer: 30.0,
        gutter: 0.0,
    };

    // 1. Paper-anchored border with 20px uniform inset.
    let paper_spec = PageDecorSpec {
        anchor: PageDecorAnchor::Paper,
        fill_scope: PageFillScope::InsideBorder,
        offsets: PageBorderOffsets::uniform(20.0),
        borders: PageBorderSet::uniform(BorderLineStyle::Solid, 1.5, PaintColor::BLACK),
        ..PageDecorSpec::default()
    };
    let paper_rect = resolve_border_rect(&paper_spec, 800.0, 1000.0, &margins);
    assert!(approx_eq(paper_rect.x, 20.0, 1e-6));
    assert!(approx_eq(paper_rect.y, 20.0, 1e-6));
    assert!(approx_eq(paper_rect.width, 760.0, 1e-6));
    assert!(approx_eq(paper_rect.height, 960.0, 1e-6));

    // 2. BodyMargin-anchored border without header/footer: content_rect is (80, 100, 640, 810),
    // expanded outward by 10px -> (70, 90, 660, 830).
    let body_spec = PageDecorSpec {
        anchor: PageDecorAnchor::BodyMargin,
        fill_scope: PageFillScope::BodyMargin,
        offsets: PageBorderOffsets::uniform(10.0),
        include_header: false,
        include_footer: false,
        borders: PageBorderSet::uniform(BorderLineStyle::Solid, 1.5, PaintColor::BLACK),
        ..PageDecorSpec::default()
    };
    let body_rect = resolve_border_rect(&body_spec, 800.0, 1000.0, &margins);
    assert!(approx_eq(body_rect.x, 70.0, 1e-6));
    assert!(approx_eq(body_rect.y, 90.0, 1e-6));
    assert!(approx_eq(body_rect.width, 660.0, 1e-6));
    assert!(approx_eq(body_rect.height, 830.0, 1e-6));

    // 3. BodyMargin-anchored WITH header (40px) and footer (30px) included:
    // y moves up by 40 -> 50, height grows by 70 -> 900.
    let body_hf_spec = PageDecorSpec {
        include_header: true,
        include_footer: true,
        ..body_spec
    };
    let body_hf_rect = resolve_border_rect(&body_hf_spec, 800.0, 1000.0, &margins);
    assert!(approx_eq(body_hf_rect.y, 50.0, 1e-6));
    assert!(approx_eq(body_hf_rect.height, 900.0, 1e-6));

    let fill_rect = resolve_fill_rect(&paper_spec, 800.0, 1000.0, &margins, paper_rect);
    assert_eq!(fill_rect, paper_rect);
}

#[test]
fn test_page_border_double_triple_wave_dash_and_corners() {
    let border_rect = rect_px(30.0, 30.0, 700.0, 900.0);

    // DoubleSlim emits 2 concentric closed StrokePath frames.
    let mut double_cmds = Vec::new();
    let mut double_set =
        PageBorderSet::uniform(BorderLineStyle::DoubleSlim, 3.0, PaintColor::BLACK);
    double_set.corner_join = CornerJoinMode::Miter;
    emit_page_borders(border_rect, &double_set, &mut double_cmds);
    assert_eq!(double_cmds.len(), 2);

    // SlimThickSlim emits 3 concentric closed StrokePath frames with Bevel corners.
    let mut triple_cmds = Vec::new();
    let mut triple_set = PageBorderSet::uniform(
        BorderLineStyle::SlimThickSlim,
        4.0,
        PaintColor::rgb(20, 40, 80),
    );
    triple_set.corner_join = CornerJoinMode::Bevel;
    emit_page_borders(border_rect, &triple_set, &mut triple_cmds);
    assert_eq!(triple_cmds.len(), 3);

    // Wave emits 4 sinusoidal cubic-Bezier StrokePath edges.
    let mut wave_cmds = Vec::new();
    let wave_set = PageBorderSet::uniform(BorderLineStyle::Wave, 2.0, PaintColor::rgb(0, 90, 160));
    emit_page_borders(border_rect, &wave_set, &mut wave_cmds);
    assert_eq!(wave_cmds.len(), 4);
    assert!(wave_cmds.iter().all(|c| matches!(c, PaintCommand::StrokePath { path, .. } if path.verbs.iter().any(|v| matches!(v, PathVerb::CubicTo { .. })))));

    // Dash emits 1 closed StrokePath with non-empty dash_array and Round corner join.
    let mut dash_cmds = Vec::new();
    let mut dash_set = PageBorderSet::uniform(BorderLineStyle::Dash, 1.5, PaintColor::BLACK);
    dash_set.corner_join = CornerJoinMode::Round;
    dash_set.shadow = Some(BorderShadowSpec::default());
    emit_page_borders(border_rect, &dash_set, &mut dash_cmds);
    // 2 shadow FillRects + 1 dashed StrokePath.
    assert_eq!(dash_cmds.len(), 3);
    assert!(dash_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::StrokePath { stroke, .. } if !stroke.dash_array.is_empty()
    )));
}

#[test]
fn test_page_background_image_tiled_and_stretched_modes() {
    let fill_rect = rect_px(40.0, 50.0, 400.0, 300.0);

    // 1. Total (stretch): 1 tile matching exact fill_rect.
    let total_img =
        BackgroundImageSpec::from_resource(ImageResourceId(1), 100.0, 50.0, ImageFillMode::Total);
    let total_tiles = compute_background_image_tiles(fill_rect, &total_img);
    assert_eq!(total_tiles, vec![fill_rect]);

    // 2. Zoom (aspect-preserving fit): 100x50 inside 400x300 -> 400x200 centered vertically.
    let zoom_img =
        BackgroundImageSpec::from_resource(ImageResourceId(1), 100.0, 50.0, ImageFillMode::Zoom);
    let zoom_tiles = compute_background_image_tiles(fill_rect, &zoom_img);
    assert_eq!(zoom_tiles.len(), 1);
    assert!(approx_eq(zoom_tiles[0].width, 400.0, 1e-6));
    assert!(approx_eq(zoom_tiles[0].height, 200.0, 1e-6));
    assert!(approx_eq(zoom_tiles[0].y, 100.0, 1e-6));

    // 3. TileAll: 100x100 inside 400x300 -> 4 cols x 3 rows = 12 tiles.
    let tile_img = BackgroundImageSpec::from_resource(
        ImageResourceId(2),
        100.0,
        100.0,
        ImageFillMode::TileAll,
    );
    let tiles = compute_background_image_tiles(fill_rect, &tile_img);
    assert_eq!(tiles.len(), 12);

    // 4. TileHorzTop: 4 tiles along top edge.
    let h_img = BackgroundImageSpec::from_resource(
        ImageResourceId(2),
        100.0,
        80.0,
        ImageFillMode::TileHorzTop,
    );
    let h_tiles = compute_background_image_tiles(fill_rect, &h_img);
    assert_eq!(h_tiles.len(), 4);
    assert!(h_tiles.iter().all(|t| approx_eq(t.y, 50.0, 1e-6)));

    // 5. RightBottom: 1 tile flush with bottom-right corner.
    let rb_img = BackgroundImageSpec::from_resource(
        ImageResourceId(3),
        120.0,
        80.0,
        ImageFillMode::RightBottom,
    );
    let rb_tiles = compute_background_image_tiles(fill_rect, &rb_img);
    assert_eq!(rb_tiles.len(), 1);
    assert!(approx_eq(
        rect_right(rb_tiles[0]),
        rect_right(fill_rect),
        1e-6
    ));
    assert!(approx_eq(
        rect_bottom(rb_tiles[0]),
        rect_bottom(fill_rect),
        1e-6
    ));
}

#[test]
fn test_watermarks_diagonal_tiled_text_and_image_with_opacity() {
    let margins = PageMarginsPx::default_a4();
    let decor = PageDecorSpec {
        watermarks: vec![
            WatermarkSpec {
                layer: WatermarkLayer::Behind,
                content: WatermarkContent::Text {
                    text: "CONFIDENTIAL".to_string(),
                    font_family: "Malgun Gothic".to_string(),
                    font_size_px: 56.0,
                    bold: true,
                    italic: false,
                    color: PaintColor::rgb(180, 30, 30),
                },
                layout: WatermarkLayout::Diagonal {
                    explicit_angle_deg: Some(-45.0),
                },
                opacity: 0.22,
                angle_deg: 0.0,
                blend_mode: BlendMode::Multiply,
                apply_to: PageDecorApplyTo::AllPages,
            },
            WatermarkSpec {
                layer: WatermarkLayer::Front,
                content: WatermarkContent::Combined {
                    text: "INTERNAL".to_string(),
                    font_family: "Malgun Gothic".to_string(),
                    font_size_px: 18.0,
                    bold: true,
                    color: PaintColor::rgb(80, 80, 80),
                    resource_id: ImageResourceId(9),
                    image_width_px: 64.0,
                    image_height_px: 32.0,
                    gap_px: 6.0,
                },
                layout: WatermarkLayout::Tiled {
                    cols: 2,
                    rows: 3,
                    spacing_x_px: 320.0,
                    spacing_y_px: 300.0,
                    stagger_odd_rows: true,
                },
                opacity: 0.15,
                angle_deg: -30.0,
                blend_mode: BlendMode::Normal,
                apply_to: PageDecorApplyTo::AllPages,
            },
        ],
        ..PageDecorSpec::default()
    };

    let result = compose_page_decor(0, 793.7, 1122.5, &margins, &decor);

    // Behind stream has balanced PushOpacity/Save/ConcatTransform/DrawText/Restore/PopOpacity.
    assert!(verify_command_stream_balance(&result.watermark_behind_commands).is_balanced());
    assert!(
        result
            .watermark_behind_commands
            .iter()
            .any(|c| matches!(c, PaintCommand::ConcatTransform(_)))
    );
    assert!(
        result
            .watermark_behind_commands
            .iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "CONFIDENTIAL"))
    );

    // Front tiled combined watermark emits 2*3 = 6 images and 6 text stamps.
    assert!(verify_command_stream_balance(&result.watermark_front_commands).is_balanced());
    let front_images = result
        .watermark_front_commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::DrawImage { .. }))
        .count();
    let front_texts = result
        .watermark_front_commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
        .count();
    assert_eq!(front_images, 6);
    assert_eq!(front_texts, 6);
}

#[test]
fn test_security_copy_prevention_dot_pattern_stamps() {
    let void_stamp = SecurityDotPatternSpec {
        layer: WatermarkLayer::Behind,
        kind: DotPatternKind::VoidTextMask {
            hidden_text: "COPY".to_string(),
            pitch_px: 20.0,
            background_radius_px: 0.8,
            foreground_radius_px: 2.0,
            repeat_x: 2,
            repeat_y: 2,
        },
        color: PaintColor::rgb(120, 120, 140),
        opacity: 0.25,
        max_dots: 500,
        apply_to: PageDecorApplyTo::AllPages,
    };

    let mut out1 = Vec::new();
    let mut out2 = Vec::new();
    let count1 = emit_security_dot_pattern(400.0, 300.0, &void_stamp, &mut out1);
    let count2 = emit_security_dot_pattern(400.0, 300.0, &void_stamp, &mut out2);
    assert!(count1 > 0 && count1 <= 500);
    assert_eq!(count1, count2);
    assert_eq!(out1, out2);
    assert!(verify_command_stream_balance(&out1).is_balanced());

    // Confirm VoidTextMask actually distinguishes foreground vs background dot radii.
    let has_fg = out1
        .iter()
        .any(|c| matches!(c, PaintCommand::DrawEllipse { rx, .. } if approx_eq(*rx, 2.0, 1e-6)));
    let has_bg = out1
        .iter()
        .any(|c| matches!(c, PaintCommand::DrawEllipse { rx, .. } if approx_eq(*rx, 0.8, 1e-6)));
    assert!(has_fg && has_bg);

    // Test deterministic MicroDotGrid + CornerVerificationMatrix.
    let micro = SecurityDotPatternSpec {
        layer: WatermarkLayer::Behind,
        kind: DotPatternKind::MicroDotGrid {
            pitch_px: 30.0,
            radius_px: 0.7,
            jitter_px: 3.0,
            seed: 42,
        },
        color: PaintColor::rgb(90, 90, 90),
        opacity: 0.2,
        max_dots: 256,
        apply_to: PageDecorApplyTo::AllPages,
    };
    let mut micro_cmds = Vec::new();
    let micro_count = emit_security_dot_pattern(300.0, 300.0, &micro, &mut micro_cmds);
    assert_eq!(micro_count, 100);

    let matrix = SecurityDotPatternSpec {
        layer: WatermarkLayer::Front,
        kind: DotPatternKind::CornerVerificationMatrix {
            cells: 9,
            cell_size_px: 4.0,
            margin_inset_px: 16.0,
            payload_hash: 0xDEAD_BEEF_CAFE_BABE,
        },
        color: PaintColor::BLACK,
        opacity: 0.85,
        max_dots: 256,
        apply_to: PageDecorApplyTo::AllPages,
    };
    let mut mat_cmds = Vec::new();
    let mat_count = emit_security_dot_pattern(793.7, 1122.5, &matrix, &mut mat_cmds);
    assert!(mat_count >= 27); // 3 finder 3x3 blocks alone = 27 dots.
    assert!(verify_command_stream_balance(&mat_cmds).is_balanced());
}

#[test]
fn test_clip_pipeline_nested_rect_intersection_collapse() {
    let mut compiler = ClipStackCompiler::new(ClipPipelineConfig::for_page(800.0, 1000.0));

    // Nested scopes: Viewport -> PageMargin -> Column -> TableCell -> Redundant wider clip.
    let scopes = [
        ClipScope::rect(ClipScopeKind::Viewport, rect_px(0.0, 0.0, 800.0, 1000.0)),
        ClipScope::rect(ClipScopeKind::PageMargin, rect_px(60.0, 80.0, 680.0, 840.0)),
        ClipScope::rect(ClipScopeKind::Column(0), rect_px(60.0, 80.0, 320.0, 840.0)),
        ClipScope::rect(
            ClipScopeKind::TableCell { row: 2, col: 1 },
            rect_px(100.0, 150.0, 180.0, 60.0),
        ),
        // Redundant outer rect strictly containing the TableCell must be elided.
        ClipScope::rect(
            ClipScopeKind::Custom("redundant".into()),
            rect_px(50.0, 50.0, 500.0, 500.0),
        ),
    ];

    let inner_cmds = [solid_fill_cmd(110.0, 160.0, 50.0, 20.0, PaintColor::BLACK)];
    let compiled = compiler.compile_stream(&scopes, &inner_cmds);
    let stats = compiler.stats();

    let balance = verify_command_stream_balance(&compiled);
    assert!(balance.is_balanced());
    // All 5 scopes collapsed into a single PushClip / PopClip pair!
    assert_eq!(balance.total_push_clips, 1);
    assert_eq!(balance.total_pop_clips, 1);
    assert_eq!(stats.clips_requested, 5);
    assert_eq!(stats.clips_emitted, 1);
    assert_eq!(stats.clips_collapsed, 3);
    assert_eq!(stats.redundant_clips_elided, 1);

    // Exact intersected clip rectangle equals TableCell rect (100, 150, 180, 60).
    match &compiled[0] {
        PaintCommand::PushClip {
            shape: ClipShape::Rect(r),
        } => {
            assert!(approx_eq(r.x, 100.0, 1e-6));
            assert!(approx_eq(r.y, 150.0, 1e-6));
            assert!(approx_eq(r.width, 180.0, 1e-6));
            assert!(approx_eq(r.height, 60.0, 1e-6));
        }
        other => panic!("expected collapsed ClipShape::Rect, got {other:?}"),
    }
}

#[test]
fn test_clip_pipeline_offpage_and_empty_clip_culling_and_balance() {
    let mut compiler = ClipStackCompiler::new(ClipPipelineConfig::for_page(500.0, 500.0));

    // Stream containing:
    // - one stray leading PopClip (should be dropped and counted as repaired)
    // - one visible FillRect inside page
    // - one completely off-page FillRect at x=700 (should be culled)
    // - one disjoint nested PushClip subtree (should be empty-culled)
    // - one unclosed Save + PushClip at the end (should be auto-closed)
    let raw = [
        PaintCommand::PopClip,
        solid_fill_cmd(50.0, 50.0, 40.0, 40.0, PaintColor::rgb(10, 20, 30)),
        solid_fill_cmd(700.0, 50.0, 40.0, 40.0, PaintColor::rgb(255, 0, 0)),
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(10.0, 10.0, 50.0, 50.0)),
        },
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(200.0, 200.0, 50.0, 50.0)),
        },
        solid_fill_cmd(210.0, 210.0, 10.0, 10.0, PaintColor::rgb(0, 255, 0)),
        PaintCommand::PopClip,
        PaintCommand::PopClip,
        PaintCommand::Save,
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(100.0, 100.0, 100.0, 100.0)),
        },
        solid_fill_cmd(120.0, 120.0, 30.0, 30.0, PaintColor::rgb(0, 0, 255)),
        // Intentionally missing PopClip & Restore!
    ];

    let compiled = compiler.compile_stream(&[], &raw);
    let stats = compiler.stats();
    let balance = verify_command_stream_balance(&compiled);

    assert!(balance.is_balanced());
    assert_eq!(stats.offpage_culled_commands, 1);
    assert_eq!(stats.empty_clip_culled_commands, 1);
    assert!(stats.unbalanced_clips_repaired >= 3);

    // Exactly 2 FillRect commands survive (the visible one at 50,50 and the one at 120,120).
    let surviving_fills = compiled
        .iter()
        .filter(|c| matches!(c, PaintCommand::FillRect { .. }))
        .count();
    assert_eq!(surviving_fills, 2);
}

#[test]
fn test_full_composed_page_passes_validate_scene_tree() {
    let mut spec = PageCompositionSpec::a4(0)
        .with_profile(RenderProfile::Screen)
        .with_crop_bleed(CropBleedSpec {
            enabled: true,
            bleed_px: 12.0,
            mark_length_px: 8.0,
            mark_gap_px: 2.0,
            stroke_width_px: 0.5,
            color: PaintColor::BLACK,
            registration_marks: true,
            slug_text: Some("PAGE 1 / A4".to_string()),
        });

    // Page border + hatch fill + behind & front watermarks + security copy-prevention dot stamp.
    spec.page_decor = Some(PageDecorSpec {
        anchor: PageDecorAnchor::Paper,
        fill_scope: PageFillScope::InsideBorder,
        offsets: PageBorderOffsets::uniform(24.0),
        borders: PageBorderSet {
            top: PageBorderEdge::new(
                BorderLineStyle::DoubleSlim,
                2.5,
                PaintColor::rgb(30, 50, 90),
            ),
            right: PageBorderEdge::new(
                BorderLineStyle::DoubleSlim,
                2.5,
                PaintColor::rgb(30, 50, 90),
            ),
            bottom: PageBorderEdge::new(
                BorderLineStyle::DoubleSlim,
                2.5,
                PaintColor::rgb(30, 50, 90),
            ),
            left: PageBorderEdge::new(
                BorderLineStyle::DoubleSlim,
                2.5,
                PaintColor::rgb(30, 50, 90),
            ),
            corner_join: CornerJoinMode::Miter,
            shadow: Some(BorderShadowSpec::default()),
        },
        background_fill: PageBackgroundFill::Hatch {
            style: HatchStyle::Slash,
            fg: PaintColor::rgba(220, 225, 235, 100),
            bg: Some(PaintColor::rgb(252, 252, 255)),
            spacing_pt: 8.0,
            line_width_pt: 0.5,
        },
        watermarks: vec![
            WatermarkSpec {
                layer: WatermarkLayer::Behind,
                content: WatermarkContent::Text {
                    text: "DRAFT".to_string(),
                    font_family: "Malgun Gothic".to_string(),
                    font_size_px: 64.0,
                    bold: true,
                    italic: false,
                    color: PaintColor::rgb(200, 200, 200),
                },
                layout: WatermarkLayout::Diagonal {
                    explicit_angle_deg: None,
                },
                opacity: 0.25,
                angle_deg: 0.0,
                blend_mode: BlendMode::Normal,
                apply_to: PageDecorApplyTo::AllPages,
            },
            WatermarkSpec {
                layer: WatermarkLayer::Front,
                content: WatermarkContent::Text {
                    text: "OFFICIAL".to_string(),
                    font_family: "Malgun Gothic".to_string(),
                    font_size_px: 20.0,
                    bold: true,
                    italic: false,
                    color: PaintColor::rgb(180, 40, 40),
                },
                layout: WatermarkLayout::Centered,
                opacity: 0.12,
                angle_deg: -20.0,
                blend_mode: BlendMode::Normal,
                apply_to: PageDecorApplyTo::AllPages,
            },
        ],
        security_stamps: vec![SecurityDotPatternSpec {
            layer: WatermarkLayer::Behind,
            kind: DotPatternKind::CornerVerificationMatrix {
                cells: 7,
                cell_size_px: 3.0,
                margin_inset_px: 30.0,
                payload_hash: 0x1234_5678_9ABC_DEF0,
            },
            color: PaintColor::rgb(80, 80, 80),
            opacity: 0.35,
            max_dots: 128,
            apply_to: PageDecorApplyTo::AllPages,
        }],
        ..PageDecorSpec::default()
    });

    // Marginalia: footnotes, overlapping margin memos, line numbers, and revision bars.
    spec.marginalia.footnotes.footnotes.push(FootnoteEntry::new(
        1,
        "1)",
        vec![FootnoteLine::simple("Clean-room compositor footnote.", 9.5)],
    ));
    spec.marginalia.memos.items.push(MarginMemoItem::new(
        1,
        "Reviewer",
        vec!["Check spacing.".to_string()],
        620.0,
        240.0,
    ));
    spec.marginalia.memos.items.push(MarginMemoItem::new(
        2,
        "Editor",
        vec!["Approved!".to_string()],
        615.0,
        244.0,
    ));
    spec.marginalia.line_numbers.enabled = true;
    spec.marginalia.line_numbers.entries.push(LineNumberEntry {
        line_index: 0,
        baseline_y: 180.0,
        column_x: None,
    });
    spec.marginalia.revision_bars.spans.push(RevisionBarSpan {
        y_top: 165.0,
        y_bottom: 195.0,
        kind: RevisionKind::Insertion,
        color: None,
        author: Some("Reviewer".into()),
        side_override: None,
    });

    // Master behind, body text with nested clips, header/footer front, floats with occlusion.
    spec.add_plane_batch(PlaneCommandBatch::new(
        "master-bg",
        CompositionPlane::MasterBehind,
        vec![solid_fill_cmd(
            100.0,
            120.0,
            500.0,
            30.0,
            PaintColor::rgb(240, 245, 255),
        )],
    ));
    spec.add_plane_batch(
        PlaneCommandBatch::new(
            "body-para-1",
            CompositionPlane::BodyTextAndTables,
            vec![text_cmd(
                120.0,
                180.0,
                "Hello Hancom Layout v2",
                14.0,
                PaintColor::BLACK,
            )],
        )
        .with_clip_scopes(vec![
            ClipScope::rect(ClipScopeKind::Viewport, rect_px(0.0, 0.0, 793.7, 1122.5)),
            ClipScope::rect(
                ClipScopeKind::PageMargin,
                spec.margins.content_rect(793.7, 1122.5),
            ),
        ]),
    );
    spec.add_plane_batch(PlaneCommandBatch::new(
        "header-1",
        CompositionPlane::HeaderFooterFront,
        vec![text_cmd(
            120.0,
            100.0,
            "Document Header",
            10.0,
            PaintColor::rgb(90, 90, 90),
        )],
    ));

    // Add behind float + two overlapping front floats (one occluded).
    spec.add_floating_object(FloatingObjectInput::new(
        1,
        FloatWrapPlacement::BehindText,
        0,
        rect_px(150.0, 220.0, 120.0, 80.0),
        vec![solid_fill_cmd(
            150.0,
            220.0,
            120.0,
            80.0,
            PaintColor::rgb(235, 245, 235),
        )],
    ));
    spec.add_floating_object(FloatingObjectInput::new(
        2,
        FloatWrapPlacement::InFrontOfText,
        1,
        rect_px(200.0, 320.0, 80.0, 60.0),
        vec![solid_fill_cmd(
            200.0,
            320.0,
            80.0,
            60.0,
            PaintColor::rgb(255, 100, 100),
        )],
    ));
    spec.add_floating_object(FloatingObjectInput::new(
        3,
        FloatWrapPlacement::InFrontOfText,
        2,
        rect_px(190.0, 310.0, 100.0, 80.0),
        vec![solid_fill_cmd(
            190.0,
            310.0,
            100.0,
            80.0,
            PaintColor::rgb(50, 100, 200),
        )],
    ));

    // Safe hyperlink annotation.
    spec.add_link(LinkAnnotation::uri(
        rect_px(120.0, 165.0, 180.0, 18.0),
        "https://example.org/spec",
    ));

    let composed = PageCompositor::new().compose(&spec);

    // Every plane was evaluated and emitted cleanly.
    assert_eq!(composed.stats.total_planes_evaluated, 12);
    assert_eq!(composed.stats.visible_planes, 12);
    assert_eq!(composed.stats.occluder_culled_items, 1);
    assert!(composed.stats.emitted_commands > 20);
    assert!(composed.is_clean());

    // Structural Paint IR v2 validation passes with zero errors!
    let report = validate_scene_tree(&composed.scene, None);
    assert!(
        report.is_valid(),
        "validate_scene_tree reported errors: {:?}",
        report.issues
    );
    assert_eq!(report.error_count(), 0);

    // Flattened command stream has 100% balanced graphics/clip/opacity stacks.
    let flat = composed.scene.flatten_to_commands();
    let balance = verify_command_stream_balance(&flat);
    assert!(balance.is_balanced());
}

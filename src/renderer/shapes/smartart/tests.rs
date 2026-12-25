//! Comprehensive geometric invariant test suite for SmartArt diagrams & A* connector routing.

use super::*;
use crate::paint::{PaintCommand, PathVerb, validate_scene_tree};
use crate::units::RectPx;
use std::f64::consts::TAU;

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

fn assert_strictly_orthogonal(points: &[(f64, f64)]) {
    assert!(
        points.len() >= 2,
        "orthogonal polyline must contain at least 2 points"
    );
    for (idx, seg) in points.windows(2).enumerate() {
        let dx = (seg[1].0 - seg[0].0).abs();
        let dy = (seg[1].1 - seg[0].1).abs();
        assert!(
            dx <= 1e-5 || dy <= 1e-5,
            "segment {} ({:?} -> {:?}) is not orthogonal (dx={}, dy={})",
            idx,
            seg[0],
            seg[1],
            dx,
            dy
        );
    }
}

fn assert_no_pairwise_overlap(rects: &[(String, RectPx)]) {
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            assert!(
                !rects_overlap_strict(rects[i].1, rects[j].1, 1e-3),
                "unexpected overlap between '{}' ({:?}) and '{}' ({:?})",
                rects[i].0,
                rects[i].1,
                rects[j].0,
                rects[j].1
            );
        }
    }
}

/// Build a 30-node deeply unbalanced organizational tree with varying depths (1..=5),
/// asymmetric wide & narrow subtrees, variable node widths, and assistant nodes.
fn build_30_node_unbalanced_org_tree() -> OrgNode {
    // Branch A (deep + wide: 12 nodes including 1 assistant)
    let branch_a = OrgNode::new("vp_eng", "VP Engineering")
        .with_subtitle("Platform & Core")
        .add_child(OrgNode::assistant("asst_eng", "Tech Chief of Staff"))
        .add_child(
            OrgNode::new("dir_core", "Director Core")
                .with_size(148.0, 56.0)
                .add_child(
                    OrgNode::new("mgr_layout", "Layout Mgr")
                        .add_child(
                            OrgNode::new("lead_tree", "Tree Lead")
                                .add_child(OrgNode::new("ic_1", "IC Alpha"))
                                .add_child(OrgNode::new("ic_2", "IC Beta"))
                                .add_child(OrgNode::new("ic_3", "IC Gamma")),
                        )
                        .add_child(OrgNode::new("lead_text", "Text Lead")),
                )
                .add_child(
                    OrgNode::new("mgr_paint", "Paint Mgr")
                        .add_child(OrgNode::new("ic_4", "IC Delta"))
                        .add_child(OrgNode::new("ic_5", "IC Epsilon")),
                ),
        )
        .add_child(OrgNode::new("dir_qa", "Director QA"));

    // Branch B (shallow narrow leaf: 1 node)
    let branch_b = OrgNode::new("vp_legal", "General Counsel").with_size(140.0, 52.0);

    // Branch C (medium-wide fanout + deep right tail: 10 nodes)
    let branch_c = OrgNode::new("vp_product", "VP Product")
        .add_child(OrgNode::new("pm_1", "PM Docs"))
        .add_child(OrgNode::new("pm_2", "PM Tables"))
        .add_child(OrgNode::new("pm_3", "PM Charts"))
        .add_child(
            OrgNode::new("pm_4", "PM Diagrams")
                .add_child(OrgNode::new("ux_1", "UX Lead"))
                .add_child(
                    OrgNode::new("ux_2", "Design Systems")
                        .add_child(OrgNode::new("ux_3", "Icon Designer"))
                        .add_child(OrgNode::new("ux_4", "Motion Designer"))
                        .add_child(OrgNode::new("ux_5", "Accessibility")),
                ),
        );

    // Branch D (asymmetric 2-level with assistant: 4 nodes)
    let branch_d = OrgNode::new("cfo", "CFO")
        .add_child(OrgNode::assistant("asst_cfo", "Finance Analyst"))
        .add_child(OrgNode::new("ctrl", "Controller"))
        .add_child(OrgNode::new("treas", "Treasurer"));

    // Root + CEO assistant = 2 nodes -> Total: 2 + 13 + 1 + 10 + 4 = 30 nodes!
    OrgNode::new("ceo", "Chief Executive Officer")
        .with_subtitle("Executive Board")
        .with_size(164.0, 58.0)
        .add_child(OrgNode::assistant("asst_ceo", "Executive Assistant"))
        .add_child(branch_a)
        .add_child(branch_b)
        .add_child(branch_c)
        .add_child(branch_d)
}

#[test]
fn test_org_chart_reingold_tilford_30_node_unbalanced_zero_overlap() {
    let root = build_30_node_unbalanced_org_tree();
    let config = OrgChartConfig::default();
    let theme = SmartArtTheme::default();

    let (layout, scene) = render_org_chart_to_scene(&root, &config, &theme);

    assert_eq!(layout.nodes.len(), 30, "expected all 30 nodes to be placed");
    assert_eq!(
        layout.connectors.len(),
        29,
        "tree of 30 nodes must have exactly 29 connectors"
    );

    // Strict zero pairwise overlap across all 30 * 29 / 2 = 435 pairs.
    let pairs: Vec<(String, RectPx)> = layout
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.rect))
        .collect();
    assert_no_pairwise_overlap(&pairs);

    // Every node stays strictly within the computed chart bounds.
    for n in &layout.nodes {
        assert!(n.rect.x >= -1e-6 && n.rect.y >= -1e-6);
        assert!(n.rect.x + n.rect.width <= layout.bounds.width + 1e-6);
        assert!(n.rect.y + n.rect.height <= layout.bounds.height + 1e-6);
    }

    // Every connector must be strictly orthogonal.
    for conn in &layout.connectors {
        assert_strictly_orthogonal(&conn.points);
    }

    // Parent root must be horizontally centered over its standard children span.
    let ceo = layout.nodes.iter().find(|n| n.id == "ceo").unwrap();
    let vp_eng = layout.nodes.iter().find(|n| n.id == "vp_eng").unwrap();
    let cfo = layout.nodes.iter().find(|n| n.id == "cfo").unwrap();
    let ceo_cx = ceo.rect.x + ceo.rect.width * 0.5;
    let first_cx = vp_eng.rect.x + vp_eng.rect.width * 0.5;
    let last_cx = cfo.rect.x + cfo.rect.width * 0.5;
    assert!(
        (ceo_cx - 0.5 * (first_cx + last_cx)).abs() < 1e-4,
        "root center {} should equal midpoint of first/last children {}",
        ceo_cx,
        0.5 * (first_cx + last_cx)
    );

    let report = validate_scene_tree(&scene, None);
    assert!(
        report.is_valid(),
        "org chart scene must be valid: {:?}",
        report.issues
    );
}

#[test]
fn test_org_chart_left_right_orientation_and_assistants() {
    let root = OrgNode::new("root", "Division Head")
        .add_child(OrgNode::assistant("a1", "Advisor 1"))
        .add_child(OrgNode::assistant("a2", "Advisor 2"))
        .add_child(
            OrgNode::new("t1", "Team Alpha")
                .add_child(OrgNode::new("m1", "Engineer 1"))
                .add_child(OrgNode::new("m2", "Engineer 2")),
        )
        .add_child(
            OrgNode::new("t2", "Team Beta")
                .add_child(OrgNode::assistant("a3", "Team Coordinator"))
                .add_child(OrgNode::new("m3", "Engineer 3")),
        );

    let config = OrgChartConfig {
        orientation: OrgOrientation::LeftRight,
        ..OrgChartConfig::default()
    };
    let theme = SmartArtTheme::corporate();
    let (layout, scene) = render_org_chart_to_scene(&root, &config, &theme);

    assert_eq!(layout.nodes.len(), 9);
    let pairs: Vec<(String, RectPx)> = layout
        .nodes
        .iter()
        .map(|n| (n.id.clone(), n.rect))
        .collect();
    assert_no_pairwise_overlap(&pairs);

    // Depth must progress strictly left-to-right in LeftRight orientation.
    let root_n = layout.nodes.iter().find(|n| n.id == "root").unwrap();
    let t1_n = layout.nodes.iter().find(|n| n.id == "t1").unwrap();
    let m1_n = layout.nodes.iter().find(|n| n.id == "m1").unwrap();
    assert!(root_n.rect.x + root_n.rect.width < t1_n.rect.x);
    assert!(t1_n.rect.x + t1_n.rect.width < m1_n.rect.x);

    // Assistants of root must sit strictly between root's right edge and depth-1's left edge.
    let a1_n = layout.nodes.iter().find(|n| n.id == "a1").unwrap();
    assert!(a1_n.rect.x > root_n.rect.x + root_n.rect.width);
    assert!(a1_n.rect.x + a1_n.rect.width < t1_n.rect.x);

    for conn in &layout.connectors {
        assert_strictly_orthogonal(&conn.points);
    }
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_org_chart_sibling_and_subtree_contour_separation() {
    // Two identical 3-level subtrees whose inner leaves at depth 2 must be separated by `subtree_gap`,
    // while sibling leaves under the same parent must be separated by `sibling_gap`.
    let root = OrgNode::new("r", "Root")
        .add_child(
            OrgNode::new("l", "Left")
                .add_child(OrgNode::new("l1", "L1"))
                .add_child(OrgNode::new("l2", "L2")),
        )
        .add_child(
            OrgNode::new("ri", "Right")
                .add_child(OrgNode::new("r1", "R1"))
                .add_child(OrgNode::new("r2", "R2")),
        );

    let config = OrgChartConfig {
        node_width: 100.0,
        node_height: 40.0,
        sibling_gap: 20.0,
        subtree_gap: 50.0,
        ..OrgChartConfig::default()
    };
    let layout = layout_org_chart(&root, &config);

    let l1 = layout.nodes.iter().find(|n| n.id == "l1").unwrap().rect;
    let l2 = layout.nodes.iter().find(|n| n.id == "l2").unwrap().rect;
    let r1 = layout.nodes.iter().find(|n| n.id == "r1").unwrap().rect;
    let r2 = layout.nodes.iter().find(|n| n.id == "r2").unwrap().rect;

    let sib_gap_left = l2.x - (l1.x + l1.width);
    let sib_gap_right = r2.x - (r1.x + r1.width);
    let sub_gap = r1.x - (l2.x + l2.width);

    assert!(
        (sib_gap_left - 20.0).abs() < 1e-4,
        "sib_gap_left={sib_gap_left}"
    );
    assert!(
        (sib_gap_right - 20.0).abs() < 1e-4,
        "sib_gap_right={sib_gap_right}"
    );
    assert!((sub_gap - 50.0).abs() < 1e-4, "sub_gap={sub_gap}");
}

#[test]
fn test_org_chart_fitted_in_bounds_valid_scene() {
    let root = build_30_node_unbalanced_org_tree();
    let scene = render_org_chart_in_bounds(
        &root,
        &OrgChartConfig::default(),
        rect(20.0, 20.0, 640.0, 360.0),
        &SmartArtTheme::default(),
    );
    let report = validate_scene_tree(&scene, None);
    assert!(report.is_valid(), "{:?}", report.issues);
    assert!(!scene.flatten_to_commands().is_empty());
}

#[test]
fn test_astar_router_single_obstacle_zero_intersection() {
    let obstacles = vec![rect(120.0, 60.0, 100.0, 100.0)];
    let source = PortSpec::free((40.0, 110.0));
    let target = PortSpec::free((300.0, 110.0));
    let config = RouterConfig::default();

    let routed = route_orthogonal_astar(source, target, &obstacles, &[], &config);

    assert!(
        routed.obstacle_free,
        "route must avoid the blocking obstacle"
    );
    assert!(!polyline_intersects_any_obstacle(
        &routed.points,
        &obstacles
    ));
    assert_strictly_orthogonal(&routed.points);
    assert_eq!(routed.points.first().copied(), Some(source.point));
    assert_eq!(routed.points.last().copied(), Some(target.point));
    // Optimal orthogonal detour with unconstrained free ports takes 2 bends (U-detour around box).
    assert_eq!(routed.bend_count, 2, "points: {:?}", routed.points);
    assert!(routed.total_length > 260.0);

    // With horizontal exit/entry stubs forced on the ports, optimal detour takes 4 bends.
    let directed = route_orthogonal_astar(
        PortSpec::directed((40.0, 110.0), PortSide::Right),
        PortSpec::directed((300.0, 110.0), PortSide::Left),
        &obstacles,
        &[],
        &config,
    );
    assert!(directed.obstacle_free);
    assert!(!polyline_intersects_any_obstacle(
        &directed.points,
        &obstacles
    ));
    assert_strictly_orthogonal(&directed.points);
    assert_eq!(directed.bend_count, 4, "points: {:?}", directed.points);
}

#[test]
fn test_astar_router_complex_maze_zero_obstacle_intersection() {
    // Multi-wall S-curve obstacle field forcing A* through winding corridors.
    let obstacles = vec![
        rect(100.0, 20.0, 40.0, 220.0), // Tall barrier 1 (gap at bottom y > 240)
        rect(200.0, 100.0, 40.0, 240.0), // Tall barrier 2 (gap at top y < 100)
        rect(300.0, 20.0, 40.0, 210.0), // Tall barrier 3 (gap at bottom y > 230)
        rect(400.0, 120.0, 40.0, 200.0), // Tall barrier 4 (gap at top y < 120)
        rect(155.0, 270.0, 30.0, 40.0), // Small island
        rect(255.0, 40.0, 30.0, 35.0),  // Small island
        rect(355.0, 260.0, 30.0, 35.0), // Small island
        rect(10.0, 110.0, 50.0, 50.0),  // Source shape box (index 7)
        rect(480.0, 180.0, 50.0, 50.0), // Target shape box (index 8)
    ];

    let source = PortSpec::on_rect_side(obstacles[7], PortSide::Right, Some(7));
    let target = PortSpec::on_rect_side(obstacles[8], PortSide::Left, Some(8));
    let config = RouterConfig::default();

    let routed = route_orthogonal_astar(source, target, &obstacles, &[], &config);

    assert!(routed.obstacle_free, "maze route must be obstacle-free");
    assert!(!polyline_intersects_any_obstacle(
        &routed.points,
        &obstacles
    ));
    assert_strictly_orthogonal(&routed.points);
    assert_eq!(routed.points.first().copied(), Some(source.point));
    assert_eq!(routed.points.last().copied(), Some(target.point));

    let scene = emit_routed_connectors_scene(
        &obstacles,
        &[routed],
        rect(0.0, 0.0, 580.0, 380.0),
        &SmartArtTheme::default(),
    );
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_astar_router_tight_channel_and_directed_ports() {
    // Two obstacles separated by a 10 px vertical corridor while margin_px = 14 px.
    // The sparse Hanan midpoint channel must thread cleanly through the 10 px gap!
    let obstacles = vec![
        rect(100.0, 20.0, 80.0, 120.0),  // ends at y = 140
        rect(100.0, 150.0, 80.0, 120.0), // starts at y = 150 (gap = 10 px at y = 145)
        rect(20.0, 120.0, 50.0, 50.0),   // source box (index 2)
        rect(210.0, 120.0, 50.0, 50.0),  // target box (index 3)
    ];
    let config = RouterConfig {
        margin_px: 14.0,
        port_stub_px: 10.0,
        ..RouterConfig::default()
    };
    let source = PortSpec::on_rect_side(obstacles[2], PortSide::Right, Some(2));
    let target = PortSpec::on_rect_side(obstacles[3], PortSide::Left, Some(3));

    let routed = route_orthogonal_astar(source, target, &obstacles, &[], &config);

    assert!(
        routed.obstacle_free,
        "tight channel route must be obstacle-free"
    );
    assert!(!polyline_intersects_any_obstacle(
        &routed.points,
        &obstacles
    ));
    assert_strictly_orthogonal(&routed.points);
    // Routing through the tight center channel is much shorter than looping around y=6 or y=284.
    assert!(
        routed.total_length < 220.0,
        "expected tight-channel route < 220 px, got {}",
        routed.total_length
    );
}

#[test]
fn test_astar_router_batch_crossing_avoidance() {
    let obstacles = vec![
        rect(20.0, 40.0, 60.0, 40.0),
        rect(20.0, 140.0, 60.0, 40.0),
        rect(240.0, 40.0, 60.0, 40.0),
        rect(240.0, 140.0, 60.0, 40.0),
        rect(130.0, 80.0, 60.0, 60.0), // central obstacle
    ];
    let requests = vec![
        (
            PortSpec::on_rect_side(obstacles[0], PortSide::Right, Some(0)),
            PortSpec::on_rect_side(obstacles[2], PortSide::Left, Some(2)),
        ),
        (
            PortSpec::on_rect_side(obstacles[1], PortSide::Right, Some(1)),
            PortSpec::on_rect_side(obstacles[3], PortSide::Left, Some(3)),
        ),
    ];
    let config = RouterConfig::default();
    let results = route_connectors_batch(&requests, &obstacles, &config);

    assert_eq!(results.len(), 2);
    for r in &results {
        assert!(r.obstacle_free);
        assert_strictly_orthogonal(&r.points);
        assert!(!polyline_intersects_any_obstacle(&r.points, &obstacles));
    }
    assert_eq!(
        results[1].crossing_count, 0,
        "parallel top/bottom connectors should have zero crossings"
    );
}

#[test]
fn test_chevron_flow_geometry_and_monotonic_order() {
    let steps = vec![
        ProcessStep::new("Discover").with_subtitle("Phase 1"),
        ProcessStep::new("Design").with_subtitle("Phase 2"),
        ProcessStep::new("Build").with_subtitle("Phase 3"),
        ProcessStep::new("Verify").with_subtitle("Phase 4"),
        ProcessStep::new("Launch").with_subtitle("Phase 5"),
    ];
    let bounds = rect(10.0, 10.0, 600.0, 120.0);
    let config = ProcessConfig::default();
    let (layout, scene) =
        render_chevron_flow_to_scene(&steps, bounds, &config, &SmartArtTheme::default());

    assert_eq!(layout.items.len(), 5);
    assert_eq!(
        layout.items[0].polygon.len(),
        5,
        "first flat-left chevron has 5 vertices"
    );
    for item in &layout.items[1..] {
        assert_eq!(item.polygon.len(), 6, "subsequent chevrons have 6 vertices");
    }
    for pair in layout.items.windows(2) {
        assert!(
            pair[0].bounds.x + pair[0].bounds.width < pair[1].bounds.x,
            "chevrons must advance strictly left-to-right with positive gap"
        );
    }
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_stepped_process_staircase_invariants() {
    let steps = vec![
        ProcessStep::new("Step 1"),
        ProcessStep::new("Step 2"),
        ProcessStep::new("Step 3"),
        ProcessStep::new("Step 4"),
    ];
    let bounds = rect(0.0, 0.0, 620.0, 260.0);
    let config = ProcessConfig {
        ascending_steps: true,
        ..ProcessConfig::default()
    };
    let (layout, scene) =
        render_stepped_process_to_scene(&steps, bounds, &config, &SmartArtTheme::default());

    assert_eq!(layout.items.len(), 4);
    assert_eq!(layout.connectors.len(), 3);

    let pairs: Vec<(String, RectPx)> = layout
        .items
        .iter()
        .map(|it| (it.title.clone(), it.bounds))
        .collect();
    assert_no_pairwise_overlap(&pairs);

    for pair in layout.items.windows(2) {
        assert!(pair[1].bounds.x > pair[0].bounds.x);
        // Ascending staircase: later step has smaller Y (higher on screen).
        assert!(pair[1].bounds.y < pair[0].bounds.y);
    }
    for conn in &layout.connectors {
        assert_strictly_orthogonal(conn);
    }
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_timeline_milestones_alternating_stems_and_zero_overlap() {
    let milestones = vec![
        TimelineMilestone::new("Q1 2025", "Kickoff"),
        TimelineMilestone::new("Q2 2025", "Alpha"),
        TimelineMilestone::new("Q3 2025", "Beta"),
        TimelineMilestone::new("Q4 2025", "RC1"),
        TimelineMilestone::new("Q1 2026", "GA Release"),
        TimelineMilestone::new("Q2 2026", "Scale"),
    ];
    let bounds = rect(0.0, 0.0, 760.0, 280.0);
    let config = TimelineConfig::default();
    let (layout, scene) =
        render_timeline_to_scene(&milestones, bounds, &config, &SmartArtTheme::default());

    assert_eq!(layout.milestones.len(), 6);
    let spine_y = layout.spine_start.1;
    assert!((spine_y - layout.spine_end.1).abs() < 1e-6);

    for (i, m) in layout.milestones.iter().enumerate() {
        assert!((m.marker_center.1 - spine_y).abs() < 1e-6);
        assert_eq!(m.above_spine, i % 2 == 0);
        if m.above_spine {
            assert!(m.card_rect.y + m.card_rect.height < spine_y);
        } else {
            assert!(m.card_rect.y > spine_y);
        }
    }

    let cards: Vec<(String, RectPx)> = layout
        .milestones
        .iter()
        .map(|m| (m.title.clone(), m.card_rect))
        .collect();
    assert_no_pairwise_overlap(&cards);
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_circular_cycle_symmetry_and_curved_arrows() {
    let nodes = vec![
        CycleNode::new("Plan"),
        CycleNode::new("Do"),
        CycleNode::new("Check"),
        CycleNode::new("Act"),
        CycleNode::new("Learn"),
    ];
    let bounds = rect(0.0, 0.0, 420.0, 420.0);
    let config = CycleConfig {
        center_label: Some("Continuous Loop".to_string()),
        ..CycleConfig::default()
    };
    let (layout, scene) =
        render_circular_cycle_to_scene(&nodes, bounds, &config, &SmartArtTheme::colorful());

    assert_eq!(layout.nodes.len(), 5);
    assert_eq!(layout.arcs.len(), 5);

    // Every node sits at exact distance `orbit_radius` from center and has zero pairwise circle overlap.
    for (i, n) in layout.nodes.iter().enumerate() {
        let d = (n.center.0 - layout.center.0).hypot(n.center.1 - layout.center.1);
        assert!((d - layout.orbit_radius).abs() < 1e-5);
        for other in &layout.nodes[(i + 1)..] {
            let sep = (n.center.0 - other.center.0).hypot(n.center.1 - other.center.1);
            assert!(sep > n.radius + other.radius + 1.0);
        }
    }

    // Equal angular spacing TAU / 5.
    let expected_step = TAU / 5.0;
    for pair in layout.nodes.windows(2) {
        assert!(((pair[1].angle_rad - pair[0].angle_rad) - expected_step).abs() < 1e-6);
    }

    // Verify smooth cubic Bezier curves were emitted for the curved cycle arrows.
    let cmds = scene.flatten_to_commands();
    let has_cubic_arc = cmds.iter().any(|cmd| {
        matches!(
            cmd,
            PaintCommand::StrokePath { path, .. }
                if path.verbs.iter().any(|v| matches!(v, PathVerb::CubicTo { .. }))
        )
    });
    assert!(
        has_cubic_arc,
        "circular cycle must emit curved Bezier arc arrows"
    );
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_radial_hub_and_spoke_clearance_and_trimming() {
    let hub = CycleNode::new("Core Engine");
    let spokes = vec![
        CycleNode::new("Parser"),
        CycleNode::new("Layout"),
        CycleNode::new("Paint IR"),
        CycleNode::new("PDF"),
        CycleNode::new("SVG"),
        CycleNode::new("WASM"),
    ];
    let bounds = rect(0.0, 0.0, 440.0, 440.0);
    let (layout, scene) = render_radial_hub_spoke_to_scene(
        &hub,
        &spokes,
        bounds,
        &RadialHubSpokeConfig::default(),
        &SmartArtTheme::default(),
    );

    assert_eq!(layout.spokes.len(), 6);
    for (i, sp) in layout.spokes.iter().enumerate() {
        // Hub-to-satellite clearance.
        let dist_hub =
            (sp.node.center.0 - layout.hub.center.0).hypot(sp.node.center.1 - layout.hub.center.1);
        assert!(
            dist_hub > layout.hub.radius + sp.node.radius + 2.0,
            "satellite {} overlaps hub",
            i
        );
        // Spoke start sits on hub perimeter; spoke end sits on satellite perimeter.
        let d_start =
            (sp.spoke_start.0 - layout.hub.center.0).hypot(sp.spoke_start.1 - layout.hub.center.1);
        let d_end = (sp.spoke_end.0 - sp.node.center.0).hypot(sp.spoke_end.1 - sp.node.center.1);
        assert!((d_start - layout.hub.radius).abs() < 1e-5);
        assert!((d_end - sp.node.radius).abs() < 1e-5);

        // Satellite-to-satellite clearance.
        for other in &layout.spokes[(i + 1)..] {
            let sep = (sp.node.center.0 - other.node.center.0)
                .hypot(sp.node.center.1 - other.node.center.1);
            assert!(sep > sp.node.radius + other.node.radius + 1.0);
        }
    }
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_gear_ring_cycle_sector_coverage_and_hub() {
    let nodes = vec![
        CycleNode::new("Ingest"),
        CycleNode::new("Normalize"),
        CycleNode::new("Render"),
        CycleNode::new("Export"),
    ];
    let bounds = rect(0.0, 0.0, 380.0, 380.0);
    let config = GearRingConfig {
        sector_gap_rad: 0.06,
        with_gear_teeth: true,
        center_label: Some("Pipeline".to_string()),
        ..GearRingConfig::default()
    };
    let (layout, scene) =
        render_gear_ring_cycle_to_scene(&nodes, bounds, &config, &SmartArtTheme::default());

    assert_eq!(layout.sectors.len(), 4);
    assert!(layout.outer_radius > layout.inner_radius);

    let total_sweep: f64 = layout
        .sectors
        .iter()
        .map(|s| s.end_angle_rad - s.start_angle_rad)
        .sum();
    let expected_sweep = TAU - 4.0 * config.sector_gap_rad;
    assert!((total_sweep - expected_sweep).abs() < 1e-6);

    for pair in layout.sectors.windows(2) {
        assert!(pair[1].start_angle_rad > pair[0].end_angle_rad);
    }
    for s in &layout.sectors {
        assert!(!s.path.is_empty());
        assert!(s.path.is_finite());
    }
    assert!(validate_scene_tree(&scene, None).is_valid());
}

#[test]
fn test_matrix_2x2_3x3_and_titled_layout() {
    let theme = SmartArtTheme::default();
    let bounds = rect(0.0, 0.0, 480.0, 360.0);

    // 2x2 matrix
    let cells4: Vec<MatrixCell> = (1..=4).map(|i| MatrixCell::new(format!("Q{i}"))).collect();
    let (l2, s2) = render_matrix_to_scene(&cells4, bounds, &MatrixConfig::default(), &theme);
    assert_eq!(l2.cells.len(), 4);
    assert_no_pairwise_overlap(
        &l2.cells
            .iter()
            .map(|c| (c.title.clone(), c.rect))
            .collect::<Vec<_>>(),
    );
    assert!(validate_scene_tree(&s2, None).is_valid());

    // 3x3 matrix
    let cells9: Vec<MatrixCell> = (1..=9).map(|i| MatrixCell::new(format!("M{i}"))).collect();
    let cfg3 = MatrixConfig {
        kind: MatrixKind::Grid3x3,
        ..MatrixConfig::default()
    };
    let (l3, s3) = render_matrix_to_scene(&cells9, bounds, &cfg3, &theme);
    assert_eq!(l3.cells.len(), 9);
    assert_no_pairwise_overlap(
        &l3.cells
            .iter()
            .map(|c| (c.title.clone(), c.rect))
            .collect::<Vec<_>>(),
    );
    assert!(validate_scene_tree(&s3, None).is_valid());

    // Titled matrix with row and column headers
    let cfg_titled = MatrixConfig {
        kind: MatrixKind::TitledMatrix {
            title: Some("Priority Matrix".to_string()),
            column_headers: vec!["Low Effort".to_string(), "High Effort".to_string()],
            row_headers: vec!["High Impact".to_string(), "Low Impact".to_string()],
            cols: 2,
            rows: 2,
        },
        ..MatrixConfig::default()
    };
    let (lt, st) = render_matrix_to_scene(&cells4, bounds, &cfg_titled, &theme);
    assert!(lt.title_banner.is_some());
    assert_eq!(lt.column_headers.len(), 2);
    assert_eq!(lt.row_headers.len(), 2);
    assert_eq!(lt.cells.len(), 4);
    // Title, headers, and cells must all be mutually non-overlapping.
    let mut all_rects: Vec<(String, RectPx)> = Vec::new();
    if let Some(tb) = &lt.title_banner {
        all_rects.push(("title".to_string(), tb.rect));
    }
    for (i, h) in lt.column_headers.iter().enumerate() {
        all_rects.push((format!("col_{i}"), h.rect));
    }
    for (i, h) in lt.row_headers.iter().enumerate() {
        all_rects.push((format!("row_{i}"), h.rect));
    }
    for c in &lt.cells {
        all_rects.push((c.title.clone(), c.rect));
    }
    assert_no_pairwise_overlap(&all_rects);
    assert!(validate_scene_tree(&st, None).is_valid());
}

#[test]
fn test_pyramid_segmented_and_inverted_exact_area_proportions() {
    let bands = vec![
        PyramidBand::new("Apex").with_weight(1.0),
        PyramidBand::new("Upper").with_weight(2.0),
        PyramidBand::new("Mid").with_weight(3.0),
        PyramidBand::new("Base").with_weight(4.0),
    ];
    let total_w = 10.0;
    let bounds = rect(0.0, 0.0, 440.0, 340.0);
    let theme = SmartArtTheme::default();

    // 1. Segmented upright pyramid with ProportionalArea and zero gap -> exact area ratio proof.
    let cfg_up = PyramidConfig {
        variant: PyramidVariant::Segmented,
        sizing_mode: PyramidSizingMode::ProportionalArea,
        padding_px: 20.0,
        band_gap_px: 0.0,
    };
    let (up_layout, up_scene) = render_pyramid_to_scene(&bands, bounds, &cfg_up, &theme);
    assert_eq!(up_layout.bands.len(), 4);
    let area_sum: f64 = up_layout.bands.iter().map(|b| b.area).sum();
    assert!(
        (area_sum - up_layout.full_triangle_area).abs() < 1e-6,
        "sum of trapezoid areas {} must equal full triangle area {}",
        area_sum,
        up_layout.full_triangle_area
    );
    for (b, spec) in up_layout.bands.iter().zip(bands.iter()) {
        let expected_area = up_layout.full_triangle_area * (spec.weight / total_w);
        assert!(
            (b.area - expected_area).abs() < 1e-6,
            "upright band '{}' area {} != expected {}",
            b.title,
            b.area,
            expected_area
        );
        assert!(b.bottom_width > b.top_width);
    }
    assert!(validate_scene_tree(&up_scene, None).is_valid());

    // 2. Inverted pyramid with ProportionalArea -> widths decrease top-to-bottom, exact area ratios hold.
    let cfg_inv = PyramidConfig {
        variant: PyramidVariant::Inverted,
        sizing_mode: PyramidSizingMode::ProportionalArea,
        padding_px: 20.0,
        band_gap_px: 0.0,
    };
    let (inv_layout, inv_scene) = render_pyramid_to_scene(&bands, bounds, &cfg_inv, &theme);
    for (b, spec) in inv_layout.bands.iter().zip(bands.iter()) {
        let expected_area = inv_layout.full_triangle_area * (spec.weight / total_w);
        assert!(
            (b.area - expected_area).abs() < 1e-6,
            "inverted band '{}' area {} != expected {}",
            b.title,
            b.area,
            expected_area
        );
        assert!(b.top_width > b.bottom_width);
    }
    assert!(validate_scene_tree(&inv_scene, None).is_valid());
}

#[test]
fn test_venn_2_3_4_set_overlap_geometry_and_intersection_labels() {
    let bounds = rect(0.0, 0.0, 460.0, 420.0);
    let theme = SmartArtTheme::colorful();
    let cfg = VennConfig::default();

    // 2-Set Venn
    let sets2 = vec![VennSet::new("Engineering"), VennSet::new("Design")];
    let labels2 = vec![VennRegionLabel::new(0b11, "Product Craft")];
    let (v2, s2) = render_venn_to_scene(&sets2, &labels2, bounds, &cfg, &theme);
    assert_eq!(v2.circles.len(), 2);
    let dist2 = (v2.circles[0].cx - v2.circles[1].cx).hypot(v2.circles[0].cy - v2.circles[1].cy);
    assert!(dist2 > 0.0 && dist2 < v2.circles[0].radius + v2.circles[1].radius);
    for ex in &v2.exclusive_labels {
        assert_eq!(venn_membership_mask(ex.center, &v2.circles), ex.mask);
    }
    assert_eq!(
        venn_membership_mask(v2.intersection_labels[0].center, &v2.circles),
        0b11
    );
    assert!(validate_scene_tree(&s2, None).is_valid());

    // 3-Set Venn
    let sets3 = vec![
        VennSet::new("Fast"),
        VennSet::new("Reliable"),
        VennSet::new("Portable"),
    ];
    let labels3 = vec![
        VennRegionLabel::new(0b011, "A&B"),
        VennRegionLabel::new(0b110, "B&C"),
        VennRegionLabel::new(0b101, "A&C"),
        VennRegionLabel::new(0b111, "Sweet Spot"),
    ];
    let (v3, s3) = render_venn_to_scene(&sets3, &labels3, bounds, &cfg, &theme);
    assert_eq!(v3.circles.len(), 3);
    for ex in &v3.exclusive_labels {
        assert_eq!(
            venn_membership_mask(ex.center, &v3.circles),
            ex.mask,
            "exclusive label '{}' placed in wrong region",
            ex.text
        );
    }
    for inter in &v3.intersection_labels {
        assert_eq!(
            venn_membership_mask(inter.center, &v3.circles),
            inter.mask,
            "intersection label '{}' placed in wrong mask",
            inter.text
        );
    }
    // Verify translucent alpha fill is emitted on Venn circles.
    let cmds3 = s3.flatten_to_commands();
    let translucent_fills = cmds3
        .iter()
        .filter(|c| {
            matches!(
                c,
                PaintCommand::DrawEllipse {
                    fill: Some(crate::paint::PaintBrush::Solid(col)),
                    ..
                } if col.a < 255
            )
        })
        .count();
    assert_eq!(translucent_fills, 3);
    assert!(validate_scene_tree(&s3, None).is_valid());

    // 4-Set Venn
    let sets4 = vec![
        VennSet::new("North"),
        VennSet::new("East"),
        VennSet::new("South"),
        VennSet::new("West"),
    ];
    let labels4 = vec![
        VennRegionLabel::new(0b0011, "NE"),
        VennRegionLabel::new(0b0110, "ES"),
        VennRegionLabel::new(0b1100, "SW"),
        VennRegionLabel::new(0b1001, "WN"),
        VennRegionLabel::new(0b1111, "Core"),
    ];
    let (v4, s4) = render_venn_to_scene(&sets4, &labels4, bounds, &cfg, &theme);
    assert_eq!(v4.circles.len(), 4);
    assert_eq!(
        venn_membership_mask(v4.center, &v4.circles),
        0b1111,
        "4-set Venn center must belong to all 4 circles"
    );
    for ex in &v4.exclusive_labels {
        assert_eq!(venn_membership_mask(ex.center, &v4.circles), ex.mask);
    }
    for inter in &v4.intersection_labels {
        assert_eq!(venn_membership_mask(inter.center, &v4.circles), inter.mask);
    }
    assert!(validate_scene_tree(&s4, None).is_valid());
}

#[test]
fn test_unified_render_smartart_dispatcher_all_variants() {
    let bounds = rect(0.0, 0.0, 500.0, 360.0);
    let theme = SmartArtTheme::default();

    let diagrams = vec![
        SmartArtDiagram::OrgChart {
            root: OrgNode::new("r", "Root").add_child(OrgNode::new("c", "Child")),
            config: OrgChartConfig::default(),
        },
        SmartArtDiagram::ChevronFlow {
            steps: vec![ProcessStep::new("A"), ProcessStep::new("B")],
            config: ProcessConfig::default(),
        },
        SmartArtDiagram::SteppedProcess {
            steps: vec![ProcessStep::new("A"), ProcessStep::new("B")],
            config: ProcessConfig::default(),
        },
        SmartArtDiagram::Timeline {
            milestones: vec![
                TimelineMilestone::new("2025", "Start"),
                TimelineMilestone::new("2026", "End"),
            ],
            config: TimelineConfig::default(),
        },
        SmartArtDiagram::CircularCycle {
            nodes: vec![
                CycleNode::new("1"),
                CycleNode::new("2"),
                CycleNode::new("3"),
            ],
            config: CycleConfig::default(),
        },
        SmartArtDiagram::RadialHubSpoke {
            hub: CycleNode::new("Hub"),
            spokes: vec![CycleNode::new("S1"), CycleNode::new("S2")],
            config: RadialHubSpokeConfig::default(),
        },
        SmartArtDiagram::GearRingCycle {
            nodes: vec![
                CycleNode::new("G1"),
                CycleNode::new("G2"),
                CycleNode::new("G3"),
            ],
            config: GearRingConfig::default(),
        },
        SmartArtDiagram::Matrix {
            cells: vec![
                MatrixCell::new("1"),
                MatrixCell::new("2"),
                MatrixCell::new("3"),
                MatrixCell::new("4"),
            ],
            config: MatrixConfig::default(),
        },
        SmartArtDiagram::Pyramid {
            bands: vec![PyramidBand::new("Top"), PyramidBand::new("Bottom")],
            config: PyramidConfig::default(),
        },
        SmartArtDiagram::Venn {
            sets: vec![VennSet::new("X"), VennSet::new("Y")],
            region_labels: vec![VennRegionLabel::new(0b11, "XY")],
            config: VennConfig::default(),
        },
    ];

    for diagram in &diagrams {
        let scene = render_smartart(diagram, bounds, &theme);
        let report = validate_scene_tree(&scene, None);
        assert!(
            report.is_valid(),
            "invalid scene for {:?}: {:?}",
            diagram,
            report.issues
        );
        assert!(!scene.flatten_to_commands().is_empty());
    }
}

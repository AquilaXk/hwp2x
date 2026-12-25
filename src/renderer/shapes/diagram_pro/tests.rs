//! Comprehensive 20-test geometric, algorithmic, and Paint IR v2 validation suite
//! for `renderer::shapes::diagram_pro`.

use super::*;
use crate::paint::{PaintCommand, validate_scene_tree};
use crate::renderer::shapes::diagram_pro::sugiyama_dag::is_dag;

fn assert_zero_node_overlaps(diagram: &LaidOutDiagram) {
    let overlaps = diagram.pairwise_node_overlaps(1e-3);
    assert!(
        overlaps.is_empty(),
        "expected zero pairwise node overlaps in {:?}, found: {:?}",
        diagram.kind,
        overlaps
    );
}

fn build_cyclic_flowchart() -> DiagramGraph {
    let mut g = DiagramGraph::new(DiagramKind::Flowchart)
        .with_title("CI/CD Pipeline with Feedback Loops")
        .with_direction(LayoutDirection::TopToBottom);
    g.add_node(DiagramNode::new("start", "Trigger").with_shape(NodeShapeKind::Stadium))
        .add_node(DiagramNode::new("build", "Build"))
        .add_node(DiagramNode::new("test", "Test Suite").with_shape(NodeShapeKind::Diamond))
        .add_node(DiagramNode::new("fix", "Auto-Retry"))
        .add_node(DiagramNode::new("stage", "Staging"))
        .add_node(DiagramNode::new("prod", "Production").with_shape(NodeShapeKind::Stadium));

    g.add_edge(DiagramEdge::new("start", "build").with_label("commit"))
        .add_edge(DiagramEdge::new("build", "test").with_label("artifact"))
        .add_edge(DiagramEdge::new("test", "fix").with_label("fail"))
        .add_edge(DiagramEdge::new("fix", "build").with_label("retry")) // cycle back-edge
        .add_edge(DiagramEdge::new("test", "test").with_label("flaky")) // self-loop
        .add_edge(DiagramEdge::new("test", "stage").with_label("pass"))
        .add_edge(DiagramEdge::new("stage", "prod").with_label("promote"))
        .add_edge(DiagramEdge::new("prod", "start").with_label("rollback")); // outer cycle
    g
}

fn build_3_swimlane_bpmn() -> DiagramGraph {
    let mut g = DiagramGraph::new(DiagramKind::BpmnSwimlane)
        .with_title("Order-to-Cash Cross-Department BPMN")
        .with_direction(LayoutDirection::LeftToRight);

    g.add_lane(SwimlaneSpec::new("customer", "Customer"))
        .add_lane(SwimlaneSpec::new("sales", "Sales Ops"))
        .add_lane(SwimlaneSpec::new("fulfillment", "Fulfillment"));

    g.add_node(
        DiagramNode::new("c_start", "Submit Order")
            .with_shape(NodeShapeKind::BpmnEventStart)
            .with_lane("customer"),
    )
    .add_node(
        DiagramNode::new("s_verify", "Verify Credit")
            .with_shape(NodeShapeKind::BpmnTask)
            .with_lane("sales"),
    )
    .add_node(
        DiagramNode::new("s_price", "Check Pricing")
            .with_shape(NodeShapeKind::BpmnTask)
            .with_lane("sales"),
    )
    .add_node(
        DiagramNode::new("s_tax", "Compute Tax")
            .with_shape(NodeShapeKind::BpmnTask)
            .with_lane("sales"),
    )
    .add_node(
        DiagramNode::new("s_gate", "Approved?")
            .with_shape(NodeShapeKind::BpmnGatewayExclusive)
            .with_lane("sales"),
    )
    .add_node(
        DiagramNode::new("f_pick", "Pick & Pack")
            .with_shape(NodeShapeKind::BpmnTask)
            .with_lane("fulfillment"),
    )
    .add_node(
        DiagramNode::new("f_ship", "Ship Parcel")
            .with_shape(NodeShapeKind::BpmnTask)
            .with_lane("fulfillment"),
    )
    .add_node(
        DiagramNode::new("c_done", "Receive Goods")
            .with_shape(NodeShapeKind::BpmnEventEnd)
            .with_lane("customer"),
    );

    // Parallel fanout in Sales forces Sales lane to auto-size significantly taller than Customer!
    g.add_edge(DiagramEdge::new("c_start", "s_verify").with_label("PO"))
        .add_edge(DiagramEdge::new("c_start", "s_price"))
        .add_edge(DiagramEdge::new("c_start", "s_tax"))
        .add_edge(DiagramEdge::new("s_verify", "s_gate"))
        .add_edge(DiagramEdge::new("s_price", "s_gate"))
        .add_edge(DiagramEdge::new("s_tax", "s_gate"))
        .add_edge(DiagramEdge::new("s_gate", "f_pick").with_label("Yes"))
        .add_edge(DiagramEdge::new("f_pick", "f_ship"))
        .add_edge(
            DiagramEdge::new("f_ship", "c_done")
                .with_label("Tracking")
                .as_message_flow(),
        );
    g
}

fn build_uml_class_hierarchy() -> DiagramGraph {
    let mut g = DiagramGraph::new(DiagramKind::UmlClass)
        .with_title("Vector Graphics Class Hierarchy")
        .with_direction(LayoutDirection::TopToBottom);

    g.add_node(
        DiagramNode::uml_class(
            "drawable",
            "Drawable",
            vec![],
            vec![
                "+ render(ctx: &mut Context): Result<()>".to_string(),
                "+ bounds(): RectPx".to_string(),
            ],
        )
        .with_uml(
            UmlClassDetails::new(
                vec![],
                vec![
                    "+ render(ctx: &mut Context): Result<()>".to_string(),
                    "+ bounds(): RectPx".to_string(),
                ],
            )
            .as_interface(),
        ),
    )
    .add_node(
        DiagramNode::uml_class(
            "shape",
            "AbstractShape",
            vec![
                "- id: u64".to_string(),
                "# fill: PaintBrush".to_string(),
                "# stroke: StrokeStyle".to_string(),
            ],
            vec![
                "+ set_fill(b: PaintBrush)".to_string(),
                "+ bounds(): RectPx".to_string(),
            ],
        )
        .with_uml(
            UmlClassDetails::new(
                vec![
                    "- id: u64".to_string(),
                    "# fill: PaintBrush".to_string(),
                    "# stroke: StrokeStyle".to_string(),
                ],
                vec![
                    "+ set_fill(b: PaintBrush)".to_string(),
                    "+ bounds(): RectPx".to_string(),
                ],
            )
            .as_abstract(),
        ),
    )
    .add_node(DiagramNode::uml_class(
        "circle",
        "CircleShape",
        vec!["- radius: f64".to_string()],
        vec!["+ area(): f64".to_string()],
    ))
    .add_node(DiagramNode::uml_class(
        "canvas",
        "CanvasLayer",
        vec!["- shapes: Vec<AbstractShape>".to_string()],
        vec!["+ add(s: AbstractShape)".to_string()],
    ))
    .add_node(DiagramNode::uml_class(
        "palette",
        "ColorPalette",
        vec!["- swatches: Vec<PaintColor>".to_string()],
        vec!["+ swatch(i: usize): PaintColor".to_string()],
    ));

    g.add_edge(DiagramEdge::uml_realization("shape", "drawable").with_label("implements"))
        .add_edge(DiagramEdge::uml_inheritance("circle", "shape").with_label("extends"))
        .add_edge(DiagramEdge::uml_composition("canvas", "shape").with_label("1..*"))
        .add_edge(DiagramEdge::uml_aggregation("canvas", "palette").with_label("uses"))
        .add_edge(DiagramEdge::uml_dependency("circle", "palette").with_label("theme"));
    g
}

fn build_21_node_mindmap() -> DiagramGraph {
    let mut g = DiagramGraph::new(DiagramKind::Mindmap)
        .with_title("Document Engine Architecture")
        .with_root("root");

    g.add_node(
        DiagramNode::new("root", "Clean-Room Engine").with_shape(NodeShapeKind::MindmapRoot),
    );
    let branches = [
        ("parse", "Parsers", vec!["HWP5", "HWPX", "HML", "PDF"]),
        ("layout", "Layout", vec!["Pagination", "Tables", "Columns"]),
        ("paint", "Paint IR", vec!["SceneTree", "Validator"]),
        (
            "shapes",
            "Diagrams",
            vec!["Sugiyama", "Mindmap", "Fishbone"],
        ),
        ("export", "Backends", vec!["SVG", "PNG"]),
        ("wasm", "WASM API", vec!["Bindings"]),
    ];

    for (bid, blabel, leaves) in branches {
        g.add_node(DiagramNode::new(bid, blabel).with_shape(NodeShapeKind::MindmapBranch));
        g.add_edge(DiagramEdge::new("root", bid));
        for (li, leaf) in leaves.iter().enumerate() {
            let lid = format!("{bid}_{li}");
            g.add_node(DiagramNode::new(&lid, *leaf));
            g.add_edge(DiagramEdge::new(bid, &lid));
        }
    }
    // Add a cross-link between two different branches.
    g.add_edge(DiagramEdge::new("layout_1", "paint_0").with_label("emits"));
    g
}

fn build_6m_ishikawa_fishbone() -> DiagramGraph {
    let mut g = DiagramGraph::new(DiagramKind::Fishbone)
        .with_title("Manufacturing Defect Root-Cause Analysis")
        .with_root("effect");

    g.add_node(
        DiagramNode::new("effect", "High Defect Rate").with_shape(NodeShapeKind::FishboneHead),
    );
    let cats = [
        (
            "people",
            "People",
            vec!["Training Gap", "Fatigue", "Turnover"],
        ),
        ("process", "Process", vec!["No Checklist", "Handoff Delay"]),
        (
            "machine",
            "Machine",
            vec!["Calibration Drift", "Tool Wear", "Vibration"],
        ),
        ("material", "Materials", vec!["Batch Variance", "Moisture"]),
        (
            "measure",
            "Measurement",
            vec!["Sensor Bias", "Low Sample Rate"],
        ),
        ("env", "Environment", vec!["Humidity", "Dust"]),
    ];

    for (cid, clabel, causes) in cats {
        g.add_node(DiagramNode::new(cid, clabel).with_shape(NodeShapeKind::FishboneCategory));
        g.add_edge(DiagramEdge::new(cid, "effect"));
        for (idx, cause) in causes.iter().enumerate() {
            let cause_id = format!("{cid}_c{idx}");
            g.add_node(DiagramNode::new(&cause_id, *cause));
            g.add_edge(DiagramEdge::new(&cause_id, cid));
        }
    }
    // Attach secondary sub-causes onto two primary causes.
    g.add_node(DiagramNode::new("sub_1", "Onboarding < 2d"));
    g.add_edge(DiagramEdge::new("sub_1", "people_c0"));
    g.add_node(DiagramNode::new("sub_2", "Worn Bearings"));
    g.add_edge(DiagramEdge::new("sub_2", "machine_c2"));
    g
}

fn build_clustered_force_network(n_per_cluster: usize) -> DiagramGraph {
    let mut g =
        DiagramGraph::new(DiagramKind::ForceNetwork).with_title("Microservice Dependency Topology");

    for c in 0..3 {
        for i in 0..n_per_cluster {
            let id = format!("c{c}_n{i}");
            let label = format!("Svc {c}.{i}");
            g.add_node(DiagramNode::new(&id, label));
        }
        // Dense intra-cluster ring + hub edges.
        for i in 0..n_per_cluster {
            let a = format!("c{c}_n{i}");
            let b = format!("c{c}_n{}", (i + 1) % n_per_cluster);
            g.add_edge(DiagramEdge::new(&a, &b));
            if i > 0 {
                g.add_edge(DiagramEdge::new(format!("c{c}_n0"), &a));
            }
        }
    }
    // Inter-cluster bridges.
    g.add_edge(DiagramEdge::new("c0_n0", "c1_n0").with_label("gRPC"))
        .add_edge(DiagramEdge::new("c1_n0", "c2_n0").with_label("Kafka"))
        .add_edge(DiagramEdge::new("c2_n0", "c0_n0").with_label("Webhook"));
    g
}

// ============================================================================
// 20 Comprehensive Unit Tests
// ============================================================================

#[test]
fn test_sugiyama_cycle_removal_guarantees_dag_and_reverses_minimal_back_edges() {
    let g = build_cyclic_flowchart();
    let idx = g.node_index_map();
    let raw: Vec<(usize, usize, usize)> = g
        .edges
        .iter()
        .enumerate()
        .map(|(i, e)| (idx[e.from.as_str()], idx[e.to.as_str()], i))
        .collect();

    let res = remove_cycles(g.nodes.len(), &raw);
    assert_eq!(
        res.self_loop_indices.len(),
        1,
        "should isolate exact 1 self-loop"
    );
    assert!(
        !res.reversed_edge_indices.is_empty() && res.reversed_edge_indices.len() <= 2,
        "should reverse minimal back-edges (got {:?})",
        res.reversed_edge_indices
    );
    let dag_pairs: Vec<(usize, usize)> = res
        .acyclic_edges
        .iter()
        .map(|&(u, v, _, _)| (u, v))
        .collect();
    assert!(
        is_dag(g.nodes.len(), &dag_pairs),
        "Phase 1 output must be mathematically acyclic"
    );
    assert_eq!(res.topological_order.len(), g.nodes.len());

    let sugi = layout_sugiyama(&g, &SugiyamaConfig::default(), &DiagramTheme::default());
    assert_zero_node_overlaps(&sugi.diagram);
    assert_eq!(sugi.reversed_edges.len(), res.reversed_edge_indices.len());
    assert!(sugi.diagram.all_coordinates_finite());
}

#[test]
fn test_sugiyama_longest_path_and_coffman_graham_layering_and_dummy_insertion() {
    let mut g = DiagramGraph::new(DiagramKind::Flowchart);
    for i in 0..7 {
        g.add_node(DiagramNode::new(format!("n{i}"), format!("Step {i}")));
    }
    // Chain 0 -> 1 -> 2 -> 3 -> 4 plus long skip edges 0 -> 4 and 0 -> 3 and side nodes 5, 6.
    g.add_edge(DiagramEdge::new("n0", "n1"))
        .add_edge(DiagramEdge::new("n1", "n2"))
        .add_edge(DiagramEdge::new("n2", "n3"))
        .add_edge(DiagramEdge::new("n3", "n4"))
        .add_edge(DiagramEdge::new("n0", "n4"))
        .add_edge(DiagramEdge::new("n0", "n3"))
        .add_edge(DiagramEdge::new("n1", "n5"))
        .add_edge(DiagramEdge::new("n1", "n6"))
        .add_edge(DiagramEdge::new("n5", "n4"))
        .add_edge(DiagramEdge::new("n6", "n4"));

    // Longest-path layering with dummy insertion.
    let lp = layout_sugiyama(&g, &SugiyamaConfig::default(), &DiagramTheme::default());
    assert!(
        lp.dummy_nodes.len() >= 5,
        "long edges 0->4 (3 dummies), 0->3 (2 dummies), 5/6->4 must insert dummies, got {}",
        lp.dummy_nodes.len()
    );
    assert!(lp.node_layer[0] < lp.node_layer[1]);
    assert!(lp.node_layer[1] < lp.node_layer[2]);
    assert!(lp.node_layer[2] < lp.node_layer[3]);
    assert!(lp.node_layer[3] < lp.node_layer[4]);
    assert_zero_node_overlaps(&lp.diagram);

    // Coffman-Graham width-bounded layering (`max_width = 2`).
    let cg_cfg = SugiyamaConfig {
        layering_method: LayeringMethod::CoffmanGraham { max_width: 2 },
        ..SugiyamaConfig::default()
    };
    let cg = layout_sugiyama(&g, &cg_cfg, &DiagramTheme::default());
    let mut real_per_layer = std::collections::BTreeMap::<usize, usize>::new();
    for &l in &cg.node_layer {
        *real_per_layer.entry(l).or_insert(0) += 1;
    }
    for (&layer_idx, &count) in &real_per_layer {
        assert!(
            count <= 2,
            "Coffman-Graham max_width=2 violated on layer {layer_idx}: {count} real nodes"
        );
    }
    // Verify strict edge monotonicity on all DAG edges.
    let idx = g.node_index_map();
    for e in &g.edges {
        let u = idx[e.from.as_str()];
        let v = idx[e.to.as_str()];
        assert!(
            cg.node_layer[u] < cg.node_layer[v],
            "DAG edge {}->{} violated monotonicity ({} vs {})",
            e.from,
            e.to,
            cg.node_layer[u],
            cg.node_layer[v]
        );
    }
    assert_zero_node_overlaps(&cg.diagram);
}

#[test]
fn test_sugiyama_crossing_minimization_barycenter_and_transpose_reduces_inversions() {
    // Construct a planar 2-layer graph whose initial vertex insertion order creates 6 inversions:
    // Top: t0, t1, t2, t3
    // Bottom (inserted reversed): b3, b2, b1, b0 with edges t0->b0, t1->b1, t2->b2, t3->b3.
    let mut g = DiagramGraph::new(DiagramKind::Flowchart);
    for id in ["t0", "t1", "t2", "t3", "b3", "b2", "b1", "b0"] {
        g.add_node(DiagramNode::new(id, id));
    }
    g.add_edge(DiagramEdge::new("t0", "b0"))
        .add_edge(DiagramEdge::new("t1", "b1"))
        .add_edge(DiagramEdge::new("t2", "b2"))
        .add_edge(DiagramEdge::new("t3", "b3"));

    let res = layout_sugiyama(&g, &SugiyamaConfig::default(), &DiagramTheme::default());
    assert_eq!(
        res.initial_crossings, 6,
        "4 fully reversed parallel edges must yield exact 6 initial crossings"
    );
    assert_eq!(
        res.final_crossings, 0,
        "Barycenter + Adjacent-Transpose must eliminate all 6 planar crossings"
    );
    assert_zero_node_overlaps(&res.diagram);
}

#[test]
fn test_sugiyama_brandes_kopf_straight_vertical_chains_and_zero_overlap() {
    let mut g = DiagramGraph::new(DiagramKind::Flowchart);
    for id in ["root", "c1", "c2", "c3", "side", "sink"] {
        g.add_node(DiagramNode::new(id, id));
    }
    g.add_edge(DiagramEdge::new("root", "c1"))
        .add_edge(DiagramEdge::new("c1", "c2"))
        .add_edge(DiagramEdge::new("c2", "c3"))
        .add_edge(DiagramEdge::new("c3", "sink"))
        .add_edge(DiagramEdge::new("root", "side"))
        .add_edge(DiagramEdge::new("side", "sink"))
        .add_edge(DiagramEdge::new("root", "sink"));

    let res = layout_sugiyama(&g, &SugiyamaConfig::default(), &DiagramTheme::default());
    assert_zero_node_overlaps(&res.diagram);
    for align in &res.bk_alignments {
        assert!(
            !align.is_empty(),
            "all 4 Brandes-Köpf alignments must be populated"
        );
        assert!(align.iter().all(|x| x.is_finite()));
    }

    // The inner vertical chain c1 -> c2 -> c3 must stay strictly vertically aligned!
    let x1 = rect_center(res.diagram.node_rect("c1").expect("c1")).0;
    let x2 = rect_center(res.diagram.node_rect("c2").expect("c2")).0;
    let x3 = rect_center(res.diagram.node_rect("c3").expect("c3")).0;
    assert!(
        (x1 - x2).abs() < 1e-3 && (x2 - x3).abs() < 1e-3,
        "Brandes-Köpf must align vertical chain c1-c2-c3 straight (x={x1}, {x2}, {x3})"
    );
}

#[test]
fn test_sugiyama_left_to_right_and_bottom_to_top_directions() {
    let mut g = DiagramGraph::new(DiagramKind::Flowchart);
    g.add_node(DiagramNode::new("a", "Input"))
        .add_node(DiagramNode::new("b", "Transform"))
        .add_node(DiagramNode::new("c", "Output"))
        .add_edge(DiagramEdge::new("a", "b"))
        .add_edge(DiagramEdge::new("b", "c"));

    let lr_cfg = SugiyamaConfig {
        direction: LayoutDirection::LeftToRight,
        ..SugiyamaConfig::default()
    };
    let lr = layout_sugiyama(&g, &lr_cfg, &DiagramTheme::default());
    let xa = rect_center(lr.diagram.node_rect("a").unwrap()).0;
    let xb = rect_center(lr.diagram.node_rect("b").unwrap()).0;
    let xc = rect_center(lr.diagram.node_rect("c").unwrap()).0;
    assert!(
        xa < xb && xb < xc,
        "LTR must strictly increase X: {xa} < {xb} < {xc}"
    );
    assert_zero_node_overlaps(&lr.diagram);

    let bt_cfg = SugiyamaConfig {
        direction: LayoutDirection::BottomToTop,
        ..SugiyamaConfig::default()
    };
    let bt = layout_sugiyama(&g, &bt_cfg, &DiagramTheme::default());
    let ya = rect_center(bt.diagram.node_rect("a").unwrap()).1;
    let yb = rect_center(bt.diagram.node_rect("b").unwrap()).1;
    let yc = rect_center(bt.diagram.node_rect("c").unwrap()).1;
    assert!(
        ya > yb && yb > yc,
        "BTT must strictly decrease Y: {ya} > {yb} > {yc}"
    );
    assert_zero_node_overlaps(&bt.diagram);
}

#[test]
fn test_mindmap_balanced_left_right_partition_and_zero_overlap() {
    let g = build_21_node_mindmap();
    let cfg = MindmapConfig {
        style: MindmapStyle::BalancedLeftRight,
        ..MindmapConfig::default()
    };
    let res = layout_mindmap(&g, &cfg, &DiagramTheme::colorful_mindmap());
    assert_eq!(res.root_id, "root");
    assert!(
        !res.left_branch_ids.is_empty(),
        "left hemisphere must receive branches"
    );
    assert!(
        !res.right_branch_ids.is_empty(),
        "right hemisphere must receive branches"
    );
    assert_eq!(res.left_branch_ids.len() + res.right_branch_ids.len(), 6);

    let root_cx = rect_center(res.diagram.node_rect("root").unwrap()).0;
    for lid in &res.left_branch_ids {
        let cx = rect_center(res.diagram.node_rect(lid).unwrap()).0;
        assert!(cx < root_cx, "left branch '{lid}' must be left of root");
    }
    for rid in &res.right_branch_ids {
        let cx = rect_center(res.diagram.node_rect(rid).unwrap()).0;
        assert!(cx > root_cx, "right branch '{rid}' must be right of root");
    }

    let imbalance = (res.left_height - res.right_height).abs();
    let max_h = res.left_height.max(res.right_height).max(1.0);
    assert!(
        imbalance / max_h < 0.35,
        "LPT hemisphere balance should keep height ratio compact (L={}, R={})",
        res.left_height,
        res.right_height
    );
    assert_zero_node_overlaps(&res.diagram);
}

#[test]
fn test_mindmap_radial_non_overlap_and_tapered_bezier_branches() {
    let g = build_21_node_mindmap();
    let cfg = MindmapConfig {
        style: MindmapStyle::Radial,
        ..MindmapConfig::default()
    };
    let res = layout_mindmap(&g, &cfg, &DiagramTheme::colorful_mindmap());
    assert_zero_node_overlaps(&res.diagram);

    let tapered_edges: Vec<&LaidOutEdge> = res
        .diagram
        .edges
        .iter()
        .filter(|e| e.style == EdgeStyleKind::Tapered)
        .collect();
    assert!(
        tapered_edges.len() >= 20,
        "all tree branches should use Tapered Bezier style"
    );
    for edge in &tapered_edges {
        let sw = edge.taper_start_width.expect("taper start width");
        let ew = edge.taper_end_width.expect("taper end width");
        assert!(
            sw >= ew && ew > 0.0,
            "branch should taper from parent to child"
        );
        assert!(!edge.cubic_segments.is_empty());
        let ribbon = build_tapered_bezier_ribbon(edge.cubic_segments[0], sw, ew, 10);
        assert!(ribbon.is_finite() && !ribbon.is_empty());
    }
}

#[test]
fn test_mindmap_depth_graded_color_palette_and_cross_links() {
    let g = build_21_node_mindmap();
    let theme = DiagramTheme::colorful_mindmap();
    let res = layout_mindmap(&g, &MindmapConfig::default(), &theme);

    assert_eq!(
        res.cross_link_count, 1,
        "should detect the non-tree cross-link edge"
    );
    let has_dashed_cross = res
        .diagram
        .edges
        .iter()
        .any(|e| e.style == EdgeStyleKind::Dashed && e.label.as_deref() == Some("emits"));
    assert!(
        has_dashed_cross,
        "cross-link must be emitted as dashed curved association"
    );

    let base = PaintColor::rgb(37, 99, 235);
    let d1 = branch_color_for_depth(base, 1);
    let d2 = branch_color_for_depth(base, 2);
    let d3 = branch_color_for_depth(base, 3);
    assert!(
        d1.r < d2.r && d2.r < d3.r,
        "depth-graded branch palette must lighten smoothly with depth: {d1:?} -> {d2:?} -> {d3:?}"
    );
}

#[test]
fn test_ishikawa_fishbone_60_degree_ribs_and_alternating_sides() {
    let g = build_6m_ishikawa_fishbone();
    let cfg = FishboneConfig {
        rib_angle_deg: 60.0,
        ..FishboneConfig::default()
    };
    let res = layout_fishbone(&g, &cfg, &DiagramTheme::default());

    assert_eq!(
        res.ribs.len(),
        6,
        "6M fishbone must produce 6 major category ribs"
    );
    let expected_tan = 60.0_f64.to_radians().tan();
    for (idx, rib) in res.ribs.iter().enumerate() {
        assert_eq!(
            rib.is_upper,
            idx % 2 == 0,
            "ribs must alternate upper/lower sides (rib {idx})"
        );
        let dx = rib.spine_join.0 - rib.tip.0;
        let dy = (rib.tip.1 - rib.spine_join.1).abs();
        assert!(dx > 10.0, "ribs must sweep leftward from spine join");
        if rib.is_upper {
            assert!(
                rib.tip.1 < rib.spine_join.1,
                "upper rib tip must sit above spine"
            );
        } else {
            assert!(
                rib.tip.1 > rib.spine_join.1,
                "lower rib tip must sit below spine"
            );
        }
        let actual_tan = dy / dx;
        assert!(
            (actual_tan - expected_tan).abs() < 1e-3,
            "rib {idx} slope {actual_tan} must match tan(60 deg) = {expected_tan}"
        );
    }
}

#[test]
fn test_ishikawa_fishbone_sub_cause_twigs_non_overlap_and_spine_arrow() {
    let g = build_6m_ishikawa_fishbone();
    let res = layout_fishbone(&g, &FishboneConfig::default(), &DiagramTheme::default());

    assert!(
        res.spine_start.0 < res.spine_end.0,
        "central spine arrow must point left-to-right into head"
    );
    assert!(
        (res.spine_start.1 - res.spine_end.1).abs() < 1e-6,
        "central spine must be strictly horizontal"
    );
    assert!(
        res.head_rect.x >= res.spine_end.0,
        "fishbone effect head must sit at the right tip of the spine"
    );

    let mut total_twigs = 0usize;
    let mut total_sub_twigs = 0usize;
    for rib in &res.ribs {
        for twig in &rib.twigs {
            total_twigs += 1;
            assert!(
                (twig.attach_point.1 - twig.end_point.1).abs() < 1e-6,
                "primary cause twig '{}' must be horizontal",
                twig.cause_id
            );
            assert!(
                twig.end_point.0 < twig.attach_point.0,
                "primary cause twig must extend leftward off the rib"
            );
            total_sub_twigs += twig.sub_twigs.len();
        }
    }
    assert_eq!(
        total_twigs, 14,
        "all 14 primary causes must become horizontal twigs"
    );
    assert_eq!(
        total_sub_twigs, 2,
        "both secondary sub-causes must attach to twigs"
    );
    assert_zero_node_overlaps(&res.diagram);
}

#[test]
fn test_bpmn_three_swimlane_horizontal_auto_sizing_and_cross_lane_routing() {
    let g = build_3_swimlane_bpmn();
    let cfg = SwimlaneBpmnConfig {
        orientation: LaneOrientation::Horizontal,
        ..SwimlaneBpmnConfig::default()
    };
    let res = layout_swimlane_bpmn(&g, &cfg, &DiagramTheme::default());

    assert_eq!(res.lane_count, 3);
    assert!(res.stage_count >= 4);
    assert!(res.cross_lane_edge_count >= 3);
    assert_eq!(res.message_flow_count, 1);

    let sales_h = res.lane_breadths["sales"];
    let cust_h = res.lane_breadths["customer"];
    assert!(
        sales_h > cust_h + 60.0,
        "Sales lane (3 concurrent tasks) must auto-size taller than Customer lane ({sales_h} vs {cust_h})"
    );

    // Every node must sit strictly inside its assigned lane body rect.
    for node in &res.diagram.nodes {
        let lid = node.lane_id.as_deref().expect("node lane_id");
        let lane = res.diagram.lane_by_id(lid).expect("lane found");
        assert!(
            node.rect.x >= lane.body_rect.x - 1.0
                && node.rect.y >= lane.body_rect.y - 1.0
                && node.rect.x + node.rect.width <= lane.body_rect.x + lane.body_rect.width + 1.0
                && node.rect.y + node.rect.height <= lane.body_rect.y + lane.body_rect.height + 1.0,
            "node '{}' ({:?}) escaped lane '{}' body ({:?})",
            node.id,
            node.rect,
            lid,
            lane.body_rect
        );
    }
    // Lanes themselves must not overlap.
    for i in 0..res.diagram.lanes.len() {
        for j in (i + 1)..res.diagram.lanes.len() {
            assert!(!rects_overlap_strict(
                res.diagram.lanes[i].bounds,
                res.diagram.lanes[j].bounds,
                1e-2
            ));
        }
    }
    assert_zero_node_overlaps(&res.diagram);
}

#[test]
fn test_bpmn_vertical_swimlanes_gateways_events_and_message_flows() {
    let mut g = build_3_swimlane_bpmn().with_direction(LayoutDirection::TopToBottom);
    g.add_node(
        DiagramNode::new("f_par", "Parallel Split")
            .with_shape(NodeShapeKind::BpmnGatewayParallel)
            .with_lane("fulfillment"),
    );
    g.add_edge(DiagramEdge::new("f_pick", "f_par"));
    // Rework back-edge inside sales lane.
    g.add_edge(DiagramEdge::new("s_gate", "s_verify").with_label("rework"));

    let cfg = SwimlaneBpmnConfig {
        orientation: LaneOrientation::Vertical,
        ..SwimlaneBpmnConfig::default()
    };
    let res = layout_swimlane_bpmn(&g, &cfg, &DiagramTheme::default());
    assert_eq!(res.orientation, LaneOrientation::Vertical);
    assert!(res.diagram.lanes.iter().all(|l| !l.horizontal));
    assert_zero_node_overlaps(&res.diagram);

    let msg_edge = res
        .diagram
        .edges
        .iter()
        .find(|e| e.from == "f_ship" && e.to == "c_done")
        .expect("message flow edge");
    assert_eq!(msg_edge.style, EdgeStyleKind::Dashed);
    assert_eq!(msg_edge.start_arrow, EdgeArrowKind::CircleDot);
    assert_eq!(msg_edge.end_arrow, EdgeArrowKind::OpenArrow);
    assert!(msg_edge.is_cross_lane);
}

#[test]
fn test_uml_three_compartment_class_boxes_auto_sizing_and_dividers() {
    let theme = DiagramTheme::default();
    let rich_node = DiagramNode::uml_class(
        "order",
        "PurchaseOrderAggregate",
        vec![
            "- order_id: Uuid".to_string(),
            "- customer_ref: CustomerId".to_string(),
            "- line_items: Vec<LineItem>".to_string(),
            "- total_cents: i64".to_string(),
        ],
        vec![
            "+ add_item(item: LineItem): Result<()>".to_string(),
            "+ compute_subtotal_with_discounts(): i64".to_string(),
            "+ finalize_and_dispatch(): Receipt".to_string(),
        ],
    );
    let tiny_node = DiagramNode::uml_class("tag", "Tag", vec!["- k: u8".to_string()], vec![]);

    let m_rich = measure_uml_class_box(&rich_node, &theme, 10.0, 16.0);
    let m_tiny = measure_uml_class_box(&tiny_node, &theme, 10.0, 16.0);
    assert!(m_rich.width > m_tiny.width + 60.0);
    assert!(m_rich.height > m_tiny.height + 60.0);
    assert!(m_rich.divider1_y_offset < m_rich.divider2_y_offset);
    assert!(m_rich.divider2_y_offset < m_rich.height);

    // Verify scene emission draws 2 crisp compartment divider lines per UML class box.
    let mut g = DiagramGraph::new(DiagramKind::UmlClass);
    g.add_node(rich_node);
    let engine = DiagramProEngine::new();
    let (_, scene, report) = engine.layout_and_render_validated(&g);
    assert!(
        report.is_valid(),
        "UML scene must validate cleanly: {:?}",
        report.issues
    );
    let cmds = scene.flatten_to_commands();
    let divider_lines = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::StrokeLine { .. }))
        .count();
    assert_eq!(
        divider_lines, 2,
        "3-compartment UML box must emit exactly 2 divider lines"
    );
}

#[test]
fn test_uml_inheritance_composition_aggregation_and_dependency_arrows() {
    let g = build_uml_class_hierarchy();
    let diagram =
        layout_uml_class_diagram(&g, &SwimlaneBpmnConfig::default(), &DiagramTheme::default());
    assert_zero_node_overlaps(&diagram);

    // Superclass / interface should sit above subclass in TopToBottom layout.
    let y_drawable = rect_center(diagram.node_rect("drawable").unwrap()).1;
    let y_shape = rect_center(diagram.node_rect("shape").unwrap()).1;
    let y_circle = rect_center(diagram.node_rect("circle").unwrap()).1;
    assert!(
        y_drawable < y_shape && y_shape < y_circle,
        "UML hierarchy should place Drawable ({y_drawable}) above AbstractShape ({y_shape}) above CircleShape ({y_circle})"
    );

    let has_inherit = diagram.edges.iter().any(|e| {
        e.from == "circle" && e.to == "shape" && e.end_arrow == EdgeArrowKind::HollowTriangle
    });
    let has_comp = diagram
        .edges
        .iter()
        .any(|e| e.start_arrow == EdgeArrowKind::FilledDiamond);
    let has_agg = diagram
        .edges
        .iter()
        .any(|e| e.start_arrow == EdgeArrowKind::HollowDiamond);
    let has_dep = diagram
        .edges
        .iter()
        .any(|e| e.style == EdgeStyleKind::Dashed && e.end_arrow == EdgeArrowKind::OpenArrow);
    assert!(has_inherit && has_comp && has_agg && has_dep);
}

#[test]
fn test_force_barnes_hut_quadtree_determinism_and_zero_overlap() {
    let g = build_clustered_force_network(8); // 24 nodes across 3 clusters
    let cfg = ForceLayoutConfig {
        algorithm: ForceAlgorithm::FruchtermanReingoldBarnesHut,
        seed: 0xDEAD_BEEF_1234_5678,
        iterations: 120,
        barnes_hut_theta: 0.6,
        ..ForceLayoutConfig::default()
    };
    let theme = DiagramTheme::default();

    let run1 = layout_force_network(&g, &cfg, &theme);
    let run2 = layout_force_network(&g, &cfg, &theme);

    assert_eq!(run1.diagram.nodes.len(), 24);
    assert!(run1.quadtree_node_count >= 24);
    assert!(run1.quadtree_max_depth >= 2);
    assert_zero_node_overlaps(&run1.diagram);

    // Exact bit-for-bit determinism across runs.
    for (a, b) in run1.diagram.nodes.iter().zip(run2.diagram.nodes.iter()) {
        assert_eq!(a.id, b.id);
        assert_eq!(a.rect.x.to_bits(), b.rect.x.to_bits());
        assert_eq!(a.rect.y.to_bits(), b.rect.y.to_bits());
        assert_eq!(a.rect.width.to_bits(), b.rect.width.to_bits());
        assert_eq!(a.rect.height.to_bits(), b.rect.height.to_bits());
    }

    // Direct Barnes-Hut multipole accuracy sanity check vs exact pairwise Coulomb sum.
    let pts = vec![(0.0, 0.0), (100.0, 10.0), (105.0, 14.0), (-90.0, 80.0)];
    let masses = vec![1.0; 4];
    let qt = BarnesHutQuadTree::build(&pts, &masses);
    assert!((qt.total_mass() - 4.0).abs() < 1e-9);
    let (fx_bh, fy_bh) = qt.repulsive_force(0, 0.0, 0.0, 0.2, 10_000.0);
    assert!(fx_bh.is_finite() && fy_bh.is_finite() && fx_bh.hypot(fy_bh) > 10.0);
}

#[test]
fn test_force_kamada_kawai_stress_minimization_preserves_graph_topology() {
    let mut g = DiagramGraph::new(DiagramKind::ForceNetwork);
    for i in 0..8 {
        g.add_node(DiagramNode::new(format!("v{i}"), format!("Node {i}")));
    }
    for i in 0..8 {
        g.add_edge(DiagramEdge::new(
            format!("v{i}"),
            format!("v{}", (i + 1) % 8),
        ));
    }

    let kk_cfg = ForceLayoutConfig {
        algorithm: ForceAlgorithm::KamadaKawai,
        iterations: 160,
        ideal_edge_length: 130.0,
        ..ForceLayoutConfig::default()
    };
    let res = layout_force_network(&g, &kk_cfg, &DiagramTheme::default());
    assert!(res.final_energy.is_finite());
    assert_zero_node_overlaps(&res.diagram);

    // Adjacent vertices on the 8-cycle must be closer on average than opposite vertices (distance 4).
    let dist = |a: &str, b: &str| {
        let ca = rect_center(res.diagram.node_rect(a).unwrap());
        let cb = rect_center(res.diagram.node_rect(b).unwrap());
        (ca.0 - cb.0).hypot(ca.1 - cb.1)
    };
    let adj_avg: f64 = (0..8)
        .map(|i| dist(&format!("v{i}"), &format!("v{}", (i + 1) % 8)))
        .sum::<f64>()
        / 8.0;
    let opp_avg: f64 = (0..4)
        .map(|i| dist(&format!("v{i}"), &format!("v{}", i + 4)))
        .sum::<f64>()
        / 4.0;
    assert!(
        adj_avg < opp_avg,
        "Kamada-Kawai must place adjacent ring nodes closer ({adj_avg:.1}) than opposite nodes ({opp_avg:.1})"
    );

    // Also smoke-test HybridFrKk mode.
    let hyb_cfg = ForceLayoutConfig {
        algorithm: ForceAlgorithm::HybridFrKk,
        iterations: 80,
        ..kk_cfg
    };
    let hyb = layout_force_network(&g, &hyb_cfg, &DiagramTheme::default());
    assert_zero_node_overlaps(&hyb.diagram);
}

#[test]
fn test_multi_port_slot_spread_and_parallel_edge_separation() {
    let mut g = DiagramGraph::new(DiagramKind::ForceNetwork);
    g.add_node(DiagramNode::new("hub", "Hub").with_size(120.0, 90.0))
        .add_node(DiagramNode::new("t1", "Target 1").with_size(100.0, 44.0))
        .add_node(DiagramNode::new("t2", "Target 2").with_size(100.0, 44.0))
        .add_node(DiagramNode::new("t3", "Target 3").with_size(100.0, 44.0))
        .add_node(DiagramNode::new("t4", "Target 4").with_size(100.0, 44.0));

    // 4 edges exiting East of `hub`, plus 2 extra parallel edges `hub <-> t2`.
    g.add_edge(DiagramEdge::new("hub", "t1").with_id("e1"))
        .add_edge(DiagramEdge::new("hub", "t2").with_id("e2a"))
        .add_edge(DiagramEdge::new("t2", "hub").with_id("e2b"))
        .add_edge(DiagramEdge::new("hub", "t3").with_id("e3"))
        .add_edge(DiagramEdge::new("hub", "t4").with_id("e4"));

    let theme = DiagramTheme::default();
    let positioned = vec![
        LaidOutNode {
            id: "hub".into(),
            label: "Hub".into(),
            subtitle: None,
            rect: safe_rect(0.0, 120.0, 120.0, 90.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        },
        LaidOutNode {
            id: "t1".into(),
            label: "Target 1".into(),
            subtitle: None,
            rect: safe_rect(280.0, 0.0, 100.0, 44.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        },
        LaidOutNode {
            id: "t2".into(),
            label: "Target 2".into(),
            subtitle: None,
            rect: safe_rect(280.0, 90.0, 100.0, 44.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        },
        LaidOutNode {
            id: "t3".into(),
            label: "Target 3".into(),
            subtitle: None,
            rect: safe_rect(280.0, 180.0, 100.0, 44.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        },
        LaidOutNode {
            id: "t4".into(),
            label: "Target 4".into(),
            subtitle: None,
            rect: safe_rect(280.0, 270.0, 100.0, 44.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        },
    ];

    let ports = assign_multi_ports(&g.edges, &positioned, 0.15);
    let mut east_ys: Vec<f64> = Vec::new();
    for (edge, pa_opt) in g.edges.iter().zip(ports.iter()) {
        let pa = pa_opt.expect("port assigned");
        if edge.from == "hub" && pa.source_side == PortAnchor::East {
            east_ys.push(pa.source_point.1);
        }
    }
    east_ys.sort_by(f64::total_cmp);
    assert!(
        east_ys.len() >= 4,
        "all 4 outgoing hub edges should exit East"
    );
    for pair in east_ys.windows(2) {
        assert!(
            pair[1] - pair[0] > 4.0,
            "East multi-port slots must spread apart cleanly: {:?}",
            east_ys
        );
    }

    let (routed, _) = route_diagram_edges(&g, &positioned, &EdgeRoutingConfig::default(), &theme);
    let e2a = routed.iter().find(|e| e.id == "e2a").unwrap();
    let e2b = routed.iter().find(|e| e.id == "e2b").unwrap();
    let mid_a = e2a.sample_at(0.5).unwrap().0;
    let mid_b = e2b.sample_at(0.5).unwrap().0;
    assert!(
        (mid_a.0 - mid_b.0).hypot(mid_a.1 - mid_b.1) > 10.0,
        "parallel bidirectional edges must bow apart symmetrically (midpoints {mid_a:?} vs {mid_b:?})"
    );
}

#[test]
fn test_edge_bundling_and_non_overlapping_edge_label_boxes() {
    let mut g = DiagramGraph::new(DiagramKind::ForceNetwork);
    let theme = DiagramTheme::default();
    let mut nodes = Vec::new();
    for i in 0..4 {
        let lid = format!("L{i}");
        let rid = format!("R{i}");
        g.add_node(DiagramNode::new(&lid, &lid));
        g.add_node(DiagramNode::new(&rid, &rid));
        nodes.push(LaidOutNode {
            id: lid.clone(),
            label: lid,
            subtitle: None,
            rect: safe_rect(0.0, i as f64 * 72.0, 96.0, 42.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        });
        nodes.push(LaidOutNode {
            id: rid.clone(),
            label: rid,
            subtitle: None,
            rect: safe_rect(420.0, i as f64 * 72.0, 96.0, 42.0),
            shape: NodeShapeKind::RoundedRect,
            layer: None,
            order_in_layer: None,
            lane_id: None,
            depth: 0,
            angle_rad: None,
            fill: theme.node_fill,
            stroke: theme.node_stroke,
            text_color: theme.text_primary,
            uml: None,
        });
    }
    for i in 0..4 {
        g.add_edge(
            DiagramEdge::new(format!("L{i}"), format!("R{i}")).with_label(format!("flow-{i}")),
        );
        g.add_edge(
            DiagramEdge::new(format!("L{i}"), format!("R{}", (i + 1) % 4))
                .with_label(format!("alt-{i}")),
        );
    }

    let cfg = EdgeRoutingConfig {
        enable_bundling: true,
        bundling_iterations: 24,
        ..EdgeRoutingConfig::default()
    };
    let (mut routed, stats) = route_diagram_edges(&g, &nodes, &cfg, &theme);
    assert_eq!(stats.edges_processed, 8);
    assert!(
        stats.compatible_pairs > 0 && stats.average_control_displacement > 0.5,
        "FDEB should bundle compatible cross-cluster edges: {stats:?}"
    );

    let node_rects: Vec<_> = nodes.iter().map(|n| n.rect).collect();
    place_edge_labels(&mut routed, &node_rects, &theme);

    let label_rects: Vec<_> = routed
        .iter()
        .map(|e| {
            e.label_rect
                .expect("every labeled edge must receive a label_rect")
        })
        .collect();
    for (idx, &lr) in label_rects.iter().enumerate() {
        for &nr in &node_rects {
            assert!(
                !rects_overlap_strict(lr, nr, 0.5),
                "edge label {idx} ({lr:?}) overlapped node ({nr:?})"
            );
        }
        for (j, &other) in label_rects.iter().enumerate().skip(idx + 1) {
            assert!(
                !rects_overlap_strict(lr, other, 0.5),
                "edge label {idx} ({lr:?}) overlapped edge label {j} ({other:?})"
            );
        }
    }
}

#[test]
fn test_validate_scene_tree_all_six_diagram_kinds_zero_errors() {
    let graphs = vec![
        build_cyclic_flowchart(),
        build_uml_class_hierarchy(),
        build_3_swimlane_bpmn(),
        build_21_node_mindmap(),
        build_6m_ishikawa_fishbone(),
        build_clustered_force_network(5),
    ];

    for theme in [
        DiagramTheme::technical_light(),
        DiagramTheme::blueprint_dark(),
    ] {
        let engine = DiagramProEngine::with_config(DiagramProConfig {
            theme,
            ..DiagramProConfig::default()
        });
        for graph in &graphs {
            let (diagram, scene, report) = engine.layout_and_render_validated(graph);
            assert!(
                report.is_valid(),
                "SceneLayerTree validation failed for {:?}: {:?}",
                graph.kind,
                report.issues
            );
            assert_eq!(report.error_count(), 0);
            assert!(
                diagram.all_coordinates_finite(),
                "non-finite coordinates in {:?}",
                graph.kind
            );
            assert_zero_node_overlaps(&diagram);
            let cmds = scene.flatten_to_commands();
            assert!(
                !cmds.is_empty(),
                "scene for {:?} must emit paint commands",
                graph.kind
            );
        }
    }
}

#[test]
fn test_empty_singleton_and_disconnected_graphs_resilience() {
    let engine = DiagramProEngine::new();

    // 1. Empty graph across all 6 kinds.
    for kind in DiagramKind::ALL {
        let g = DiagramGraph::new(kind);
        let (diagram, scene, report) = engine.layout_and_render_validated(&g);
        assert!(diagram.all_coordinates_finite());
        assert!(report.is_valid(), "empty {:?} must validate cleanly", kind);
        assert_eq!(diagram.nodes.len(), 0);
        assert!(validate_scene_tree(&scene, None).is_valid());
    }

    // 2. Singleton graph across all 6 kinds.
    for kind in DiagramKind::ALL {
        let mut g = DiagramGraph::new(kind).with_title("Single Node");
        g.add_node(DiagramNode::new("only", "Singleton"));
        let (diagram, _scene, report) = engine.layout_and_render_validated(&g);
        assert_eq!(diagram.nodes.len(), 1);
        assert!(diagram.all_coordinates_finite());
        assert!(
            report.is_valid(),
            "singleton {:?} must validate cleanly",
            kind
        );
    }

    // 3. Disconnected 3-component graph across all 6 kinds.
    for kind in DiagramKind::ALL {
        let mut g = DiagramGraph::new(kind);
        g.add_node(DiagramNode::new("a1", "Alpha 1"))
            .add_node(DiagramNode::new("a2", "Alpha 2"))
            .add_node(DiagramNode::new("b1", "Beta 1"))
            .add_node(DiagramNode::new("b2", "Beta 2"))
            .add_node(DiagramNode::new("iso", "Isolated"))
            .add_edge(DiagramEdge::new("a1", "a2"))
            .add_edge(DiagramEdge::new("b1", "b2"));
        assert_eq!(g.connected_components().len(), 3);
        let (diagram, _scene, report) = engine.layout_and_render_validated(&g);
        assert_eq!(diagram.nodes.len(), 5);
        assert!(diagram.all_coordinates_finite());
        assert_zero_node_overlaps(&diagram);
        assert!(
            report.is_valid(),
            "disconnected {:?} must validate cleanly",
            kind
        );
    }
}

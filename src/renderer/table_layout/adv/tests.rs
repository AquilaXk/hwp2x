//! Comprehensive test suite (18 tests) for the Wave 18 Advanced Multi-Level Table Layout & Split Engine.

use super::*;
use crate::model::paragraph::{InlineControl, Paragraph, Run};
use crate::model::shapes::{Caption, CaptionSide, HorzObjAlign};
use crate::model::table::{RichTable, Table, TableCell, VerticalAlign};
use crate::renderer::table_layout::grid::CellPadding;
use crate::units::{HwpUnit, Margins, RectPx};

const EPS: f64 = 1e-4;

fn make_chain_nested_tree(depth_levels: usize, base_id: u64) -> NestedTableNode {
    // Creates a chain from depth 0 down to `depth_levels` (so depth_levels = 3 => 4 tables: depths 0,1,2,3).
    fn build(cur_depth: usize, max_depth: usize, id_seed: u64) -> NestedTableNode {
        let id = TableNodeId::new(id_seed + cur_depth as u64);
        let mut node = NestedTableNode::new(id, 2, 2);
        node.header_row_count = 1;
        node.cells.push(NestedCellSpec::simple_text(
            0,
            0,
            0,
            &format!("H{cur_depth}-A"),
            12.0,
        ));
        node.cells.push(NestedCellSpec::simple_text(
            1,
            0,
            1,
            &format!("H{cur_depth}-B"),
            12.0,
        ));
        node.cells.push(NestedCellSpec::simple_text(
            2,
            1,
            0,
            &format!("Leaf-{cur_depth}"),
            12.0,
        ));
        if cur_depth < max_depth {
            let child = build(cur_depth + 1, max_depth, id_seed);
            node.cells
                .push(NestedCellSpec::with_nested_table(3, 1, 1, child));
        } else {
            node.cells.push(NestedCellSpec::simple_text(
                3,
                1,
                1,
                &format!("Deepest-{cur_depth}"),
                12.0,
            ));
        }
        node
    }
    build(0, depth_levels, base_id)
}

#[test]
fn test_nested_4_level_intrinsic_and_bottom_up_height() {
    let root = make_chain_nested_tree(3, 100); // depths 0, 1, 2, 3 (4 levels total)
    let solver = NestedTableSolver::default();
    let mut cache = NestedConstraintCache::new();

    let intrinsic = solver
        .measure_intrinsic(&root, &mut cache)
        .expect("4-level intrinsic measurement must succeed");
    assert_eq!(intrinsic.max_depth_reached, 3);
    assert!(intrinsic.min_width > 0.0);
    assert!(intrinsic.max_width >= intrinsic.min_width);
    assert!(intrinsic.truncated_children.is_empty());
    assert!(intrinsic.cycles_broken.is_empty());

    let solved = solver
        .solve(&root, 520.0, &mut cache)
        .expect("4-level solve must succeed");
    assert_eq!(solved.max_depth_reached, 3);
    assert_eq!(solved.total_nested_table_count(), 3);
    assert!(solved.total_width <= 520.0 + EPS);

    // Verify bottom-up height propagation across all 4 levels:
    // every parent cell must be strictly taller than its hosted child table + cell vertical padding.
    let mut cur = &solved;
    for level in 0..3 {
        let host = cur
            .cell_at(1, 1)
            .expect("host cell (1,1) must exist at each level");
        assert_eq!(host.nested_placements.len(), 1);
        let child = &host.nested_placements[0].table;
        assert_eq!(child.depth, level + 1);
        assert!(
            host.rect.height + EPS >= child.total_height + host.padding.vert(),
            "level {level} parent cell height {} must enclose child height {} + pad {}",
            host.rect.height,
            child.total_height,
            host.padding.vert()
        );
        assert!(
            cur.row_heights[1] + EPS >= host.rect.height,
            "row height must propagate bottom-up"
        );
        cur = child;
    }

    let flattened = solved.flatten_nested_placements(10.0, 20.0);
    assert_eq!(flattened.len(), 3);
    assert_eq!(flattened[0].depth, 1);
    assert_eq!(flattened[1].depth, 2);
    assert_eq!(flattened[2].depth, 3);
}

#[test]
fn test_nested_depth_8_limit_and_depth_9_guard() {
    // Exactly depth 8 (MAX_ADV_NESTED_DEPTH = 8) must succeed with zero truncation.
    let tree_depth_8 = make_chain_nested_tree(MAX_ADV_NESTED_DEPTH, 200);
    let solver_trunc = NestedTableSolver::default();
    let mut cache = NestedConstraintCache::new();
    let solved8 = solver_trunc
        .solve(&tree_depth_8, 640.0, &mut cache)
        .expect("depth 8 must succeed");
    assert_eq!(solved8.max_depth_reached, MAX_ADV_NESTED_DEPTH);
    assert!(solved8.truncated_children.is_empty());

    // Depth 9 must be truncated under Truncate policy and fail under ReturnError policy.
    let tree_depth_9 = make_chain_nested_tree(MAX_ADV_NESTED_DEPTH + 1, 300);
    let solved9 = solver_trunc
        .solve(&tree_depth_9, 640.0, &mut cache)
        .expect("depth 9 should truncate cleanly under Truncate policy");
    assert_eq!(solved9.max_depth_reached, MAX_ADV_NESTED_DEPTH);
    assert_eq!(
        solved9.truncated_children,
        vec![TableNodeId::new(300 + (MAX_ADV_NESTED_DEPTH as u64) + 1)]
    );

    let strict_cfg = NestedSolverConfig {
        depth_policy: DepthGuardPolicy::ReturnError,
        ..NestedSolverConfig::default()
    };
    let solver_strict = NestedTableSolver::new(strict_cfg);
    let mut strict_cache = NestedConstraintCache::new();
    let err = solver_strict
        .solve(&tree_depth_9, 640.0, &mut strict_cache)
        .expect_err("depth 9 must return MaxDepthExceeded under ReturnError policy");
    assert!(matches!(
        err,
        NestedSolverError::MaxDepthExceeded {
            depth: 9,
            max_depth: 8,
            ..
        }
    ));
}

#[test]
fn test_nested_cycle_detection_truncate_and_error() {
    let root_id = TableNodeId::new(42);
    let child_id = TableNodeId::new(43);

    // Grandchild illegally reuses `root_id`, forming a cycle: 42 -> 43 -> 42.
    let cyclic_grandchild =
        NestedTableNode::uniform_text_grid(root_id, 1, 1, 12.0, |_, _| "CycleBack".to_string());
    let mut child = NestedTableNode::new(child_id, 1, 1);
    child.cells.push(NestedCellSpec::with_nested_table(
        0,
        0,
        0,
        cyclic_grandchild,
    ));

    let mut root = NestedTableNode::new(root_id, 1, 1);
    root.cells
        .push(NestedCellSpec::with_nested_table(0, 0, 0, child));

    let solver_trunc = NestedTableSolver::default();
    let mut cache = NestedConstraintCache::new();
    let solved = solver_trunc
        .solve(&root, 400.0, &mut cache)
        .expect("cycle should break cleanly under Truncate policy");
    assert!(solved.cycles_broken.contains(&root_id));

    let strict_solver = NestedTableSolver::new(NestedSolverConfig {
        depth_policy: DepthGuardPolicy::ReturnError,
        ..NestedSolverConfig::default()
    });
    let mut strict_cache = NestedConstraintCache::new();
    let err = strict_solver
        .solve(&root, 400.0, &mut strict_cache)
        .expect_err("cycle must fail under ReturnError policy");
    assert!(matches!(
        err,
        NestedSolverError::CycleDetected { node_id, .. } if node_id == root_id
    ));
}

#[test]
fn test_nested_fnv_constraint_cache_hits_and_invalidation() {
    let tree = make_chain_nested_tree(2, 500);
    let solver = NestedTableSolver::default();
    let mut cache = NestedConstraintCache::with_capacity(64);

    // First solve populates intrinsic + layout caches (all misses).
    let s1 = solver.solve(&tree, 480.0, &mut cache).expect("solve 1");
    let st1 = cache.stats();
    assert_eq!(st1.layout_hits, 0);
    assert!(st1.layout_misses >= 3);
    assert!(st1.intrinsic_misses >= 3);

    // Identical budget hits immediately at root.
    let s2 = solver.solve(&tree, 480.0, &mut cache).expect("solve 2");
    assert_eq!(s1, s2);
    let st2 = cache.stats();
    assert_eq!(st2.layout_hits, 1);

    // Sub-1/16px budget perturbation quantizes to the exact same FNV key -> cache hit!
    let s3 = solver.solve(&tree, 480.02, &mut cache).expect("solve 3");
    assert_eq!(s1, s3);
    assert_eq!(cache.stats().layout_hits, 2);

    // Distinct budget causes miss, then invalidating root forces recomputation of root.
    let _s4 = solver.solve(&tree, 320.0, &mut cache).expect("solve 4");
    assert!(cache.stats().layout_misses > st2.layout_misses);

    cache.invalidate_node(tree.id);
    let misses_before = cache.stats().layout_misses;
    let _s5 = solver.solve(&tree, 480.0, &mut cache).expect("solve 5");
    assert!(cache.stats().layout_misses > misses_before);
    assert!(cache.stats().hit_rate() > 0.0);
}

#[test]
fn test_nested_tight_budget_proportional_distribution_and_floor() {
    let mins = [40.0, 80.0, 40.0]; // sum = 160
    let maxs = [100.0, 200.0, 100.0]; // sum = 400

    // Midpoint budget (280): exact 50% proportional slack allocation => [70, 140, 70].
    let (w_mid, ov_mid) = distribute_column_widths(&mins, &maxs, 280.0, 0.0, 20.0, false, None);
    assert!((ov_mid).abs() < EPS);
    assert!((w_mid[0] - 70.0).abs() < EPS);
    assert!((w_mid[1] - 140.0).abs() < EPS);
    assert!((w_mid[2] - 70.0).abs() < EPS);

    // Tight budget below sum(min) (100 < 160), floor = 20 (sum_floor = 60, compressible = 40):
    // excesses above floor are [20, 60, 20] -> weights [0.2, 0.6, 0.2] => [28, 44, 28].
    let (w_tight, ov_tight) = distribute_column_widths(&mins, &maxs, 100.0, 0.0, 20.0, false, None);
    assert!((ov_tight).abs() < EPS);
    assert!((w_tight[0] - 28.0).abs() < EPS);
    assert!((w_tight[1] - 44.0).abs() < EPS);
    assert!((w_tight[2] - 28.0).abs() < EPS);

    // Extreme budget below hard floor sum (30 < 60): clamps to floor [20, 20, 20] and reports 30px overflow.
    let (w_floor, ov_floor) = distribute_column_widths(&mins, &maxs, 30.0, 0.0, 20.0, false, None);
    assert!((w_floor[0] - 20.0).abs() < EPS);
    assert!((w_floor[1] - 20.0).abs() < EPS);
    assert!((w_floor[2] - 20.0).abs() < EPS);
    assert!((ov_floor - 30.0).abs() < EPS);
}

#[test]
fn test_page_split_3_page_rowspan_slicing_and_redistribution() {
    // Row 0: header (24px). Rows 1..7: 6 body rows (nominal 40px each = 240px).
    // Cell 2 at (row=1, col=0) spans 6 rows and holds 18 lines × 20px = 360px (+ 8px pad = 368px).
    let mut rows = vec![SplitRowSpec {
        row_index: 0,
        height: 24.0,
        is_header: true,
        cant_split: true,
        keep_with_next: false,
        numeric_values: Vec::new(),
    }];
    for r in 1..7 {
        rows.push(SplitRowSpec {
            row_index: r,
            height: 40.0,
            is_header: false,
            cant_split: false,
            keep_with_next: false,
            numeric_values: Vec::new(),
        });
    }

    let mut cells = vec![
        SplitCellContent {
            cell_index: 0,
            origin_row: 0,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 200.0,
            padding: CellPadding::new(4.0, 4.0, 2.0, 2.0),
            is_header: true,
            cant_split: true,
            line_heights: vec![16.0],
            total_content_height: 16.0,
        },
        SplitCellContent {
            cell_index: 1,
            origin_row: 0,
            origin_col: 1,
            row_span: 1,
            col_span: 1,
            x: 200.0,
            width: 200.0,
            padding: CellPadding::new(4.0, 4.0, 2.0, 2.0),
            is_header: true,
            cant_split: true,
            line_heights: vec![16.0],
            total_content_height: 16.0,
        },
        SplitCellContent {
            cell_index: 2,
            origin_row: 1,
            origin_col: 0,
            row_span: 6,
            col_span: 1,
            x: 0.0,
            width: 200.0,
            padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
            is_header: false,
            cant_split: false,
            line_heights: vec![20.0; 18],
            total_content_height: 360.0,
        },
    ];
    for r in 1..7 {
        cells.push(SplitCellContent {
            cell_index: 2 + r,
            origin_row: r,
            origin_col: 1,
            row_span: 1,
            col_span: 1,
            x: 200.0,
            width: 200.0,
            padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
            is_header: false,
            cant_split: false,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        });
    }

    let input = SplitTableInput {
        row_count: 7,
        col_count: 2,
        total_width: 400.0,
        cell_spacing: 0.0,
        header_row_count: 1,
        rows,
        cells,
    };
    let regions = RegionSequenceSpec::single_column(110.0, 110.0, 400.0);
    let cfg = PageSplitConfig {
        break_mode: PageBreakMode::Cell,
        repeat_header: true,
        close_split_borders: false,
        ..PageSplitConfig::default()
    };

    let res = split_table_advanced(&input, &regions, &cfg);
    assert!(
        res.slices.len() >= 3,
        "tall 6-row span must split across at least 3 pages, got {}",
        res.slices.len()
    );
    assert!(
        !res.redistributions.is_empty(),
        "remaining content exceeding nominal row heights must trigger redistribution"
    );

    // Inspect every fragment of cell 2 across all pages: zero gaps, zero overlaps, exact borders.
    let span_frags: Vec<&SplitCellFragment> = res
        .slices
        .iter()
        .flat_map(|s| s.cells.iter())
        .filter(|c| c.cell_index == 2)
        .collect();
    assert!(span_frags.len() >= 3);

    // Head fragment on first page: open bottom, closed top.
    assert!(span_frags[0].is_continuation_head);
    assert!(!span_frags[0].is_continuation_tail);
    assert!(span_frags[0].border_flags.top);
    assert!(!span_frags[0].border_flags.bottom);

    // Middle fragment(s): open top AND open bottom.
    for mid in &span_frags[1..span_frags.len() - 1] {
        assert!(mid.is_continuation_head);
        assert!(mid.is_continuation_tail);
        assert!(!mid.border_flags.top);
        assert!(!mid.border_flags.bottom);
    }

    // Final fragment: open top, closed bottom.
    let last = span_frags[span_frags.len() - 1];
    assert!(!last.is_continuation_head);
    assert!(last.is_continuation_tail);
    assert!(!last.border_flags.top);
    assert!(last.border_flags.bottom);

    // Contiguous coverage of all 18 lines (`0..18`) with monotonic `content_y_offset`.
    let mut expected_line = 0usize;
    let mut prev_y = -1.0_f64;
    for frag in &span_frags {
        assert_eq!(frag.line_range.start, expected_line);
        expected_line = frag.line_range.end;
        assert!(frag.content_y_offset >= prev_y);
        prev_y = frag.content_y_offset;
    }
    assert_eq!(expected_line, 18);
}

#[test]
fn test_page_split_orphan_header_prevention() {
    let mut rows = vec![SplitRowSpec {
        row_index: 0,
        height: 30.0,
        is_header: true,
        cant_split: true,
        keep_with_next: false,
        numeric_values: Vec::new(),
    }];
    let mut cells = vec![SplitCellContent {
        cell_index: 0,
        origin_row: 0,
        origin_col: 0,
        row_span: 1,
        col_span: 1,
        x: 0.0,
        width: 300.0,
        padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
        is_header: true,
        cant_split: true,
        line_heights: vec![18.0],
        total_content_height: 18.0,
    }];
    for r in 1..5 {
        rows.push(SplitRowSpec {
            row_index: r,
            height: 40.0,
            is_header: false,
            cant_split: true,
            keep_with_next: false,
            numeric_values: Vec::new(),
        });
        cells.push(SplitCellContent {
            cell_index: r,
            origin_row: r,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
            is_header: false,
            cant_split: true,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        });
    }

    let input = SplitTableInput {
        row_count: 5,
        col_count: 1,
        total_width: 300.0,
        cell_spacing: 0.0,
        header_row_count: 1,
        rows,
        cells,
    };

    // First page has 50px left: fits header (30px) alone, NOT header + first body row (70px).
    let regions = RegionSequenceSpec::single_column(50.0, 300.0, 300.0);
    let cfg = PageSplitConfig {
        break_mode: PageBreakMode::Table,
        repeat_header: true,
        orphan_header_guard: true,
        ..PageSplitConfig::default()
    };

    let res = split_table_advanced(&input, &regions, &cfg);
    assert!(res.orphan_header_prevented);
    assert_eq!(res.slices.len(), 1);
    assert!(res.slices[0].pushed_to_next_region);
    assert_eq!(res.slices[0].page_index, 1);
    assert_eq!(res.slices[0].row_range, 1..5);
}

#[test]
fn test_page_split_cant_split_row_preservation() {
    let rows = vec![
        SplitRowSpec {
            row_index: 0,
            height: 50.0,
            is_header: false,
            cant_split: false,
            keep_with_next: false,
            numeric_values: Vec::new(),
        },
        SplitRowSpec {
            row_index: 1,
            height: 80.0,
            is_header: false,
            cant_split: true, // MUST NOT split across page boundary!
            keep_with_next: false,
            numeric_values: Vec::new(),
        },
        SplitRowSpec {
            row_index: 2,
            height: 50.0,
            is_header: false,
            cant_split: false,
            keep_with_next: false,
            numeric_values: Vec::new(),
        },
    ];
    let cells = vec![
        SplitCellContent {
            cell_index: 0,
            origin_row: 0,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: false,
            line_heights: vec![25.0, 25.0],
            total_content_height: 50.0,
        },
        SplitCellContent {
            cell_index: 1,
            origin_row: 1,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: true,
            line_heights: vec![20.0; 4],
            total_content_height: 80.0,
        },
        SplitCellContent {
            cell_index: 2,
            origin_row: 2,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: false,
            line_heights: vec![25.0, 25.0],
            total_content_height: 50.0,
        },
    ];
    let input = SplitTableInput {
        row_count: 3,
        col_count: 1,
        total_width: 300.0,
        cell_spacing: 0.0,
        header_row_count: 0,
        rows,
        cells,
    };

    // Page 0 has 90px: row 0 (50px) fits, leaving 40px. Row 1 (80px) is cant_split -> moves intact to Page 1!
    let regions = RegionSequenceSpec::single_column(90.0, 200.0, 300.0);
    let cfg = PageSplitConfig {
        break_mode: PageBreakMode::Cell,
        repeat_header: false,
        ..PageSplitConfig::default()
    };

    let res = split_table_advanced(&input, &regions, &cfg);
    assert_eq!(res.slices.len(), 2);
    assert_eq!(res.slices[0].row_range, 0..1);
    assert_eq!(res.slices[1].row_range, 1..3);
    let row1_frag = res.slices[1]
        .cells
        .iter()
        .find(|c| c.cell_index == 1)
        .expect("row 1 must appear intact on slice 1");
    assert_eq!(row1_frag.line_range, 0..4);
    assert!(!row1_frag.is_continuation_head);
    assert!(!row1_frag.is_continuation_tail);
}

#[test]
fn test_page_split_modes_none_table_cell() {
    let rows = vec![
        SplitRowSpec {
            row_index: 0,
            height: 100.0,
            is_header: false,
            cant_split: false,
            keep_with_next: false,
            numeric_values: Vec::new(),
        },
        SplitRowSpec {
            row_index: 1,
            height: 100.0,
            is_header: false,
            cant_split: false,
            keep_with_next: false,
            numeric_values: Vec::new(),
        },
    ];
    let cells = vec![
        SplitCellContent {
            cell_index: 0,
            origin_row: 0,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: false,
            line_heights: vec![20.0; 5],
            total_content_height: 100.0,
        },
        SplitCellContent {
            cell_index: 1,
            origin_row: 1,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: false,
            line_heights: vec![20.0; 5],
            total_content_height: 100.0,
        },
    ];
    let input = SplitTableInput {
        row_count: 2,
        col_count: 1,
        total_width: 300.0,
        cell_spacing: 0.0,
        header_row_count: 0,
        rows,
        cells,
    };
    let regions = RegionSequenceSpec::single_column(140.0, 250.0, 300.0);

    // 1. PageBreakMode::None => atomic push to page 1.
    let res_none = split_table_advanced(
        &input,
        &regions,
        &PageSplitConfig {
            break_mode: PageBreakMode::None,
            ..PageSplitConfig::default()
        },
    );
    assert_eq!(res_none.slices.len(), 1);
    assert!(res_none.slices[0].pushed_to_next_region);
    assert_eq!(res_none.slices[0].page_index, 1);

    // 2. PageBreakMode::Table => clean whole-row split between row 0 and row 1.
    let res_table = split_table_advanced(
        &input,
        &regions,
        &PageSplitConfig {
            break_mode: PageBreakMode::Table,
            ..PageSplitConfig::default()
        },
    );
    assert_eq!(res_table.slices.len(), 2);
    assert_eq!(res_table.slices[0].row_range, 0..1);
    assert_eq!(res_table.slices[1].row_range, 1..2);

    // 3. PageBreakMode::Cell => row 1 splits mid-cell (2 lines on page 0, 3 lines on page 1).
    let res_cell = split_table_advanced(
        &input,
        &regions,
        &PageSplitConfig {
            break_mode: PageBreakMode::Cell,
            ..PageSplitConfig::default()
        },
    );
    assert_eq!(res_cell.slices.len(), 2);
    assert_eq!(res_cell.slices[0].row_range, 0..2);
    assert_eq!(res_cell.slices[1].row_range, 1..2);
    let r1_p0 = res_cell.slices[0]
        .cells
        .iter()
        .find(|c| c.cell_index == 1)
        .expect("row 1 head");
    let r1_p1 = res_cell.slices[1]
        .cells
        .iter()
        .find(|c| c.cell_index == 1)
        .expect("row 1 tail");
    assert_eq!(r1_p0.line_range, 0..2);
    assert_eq!(r1_p1.line_range, 2..5);
    assert!(r1_p0.is_continuation_head);
    assert!(r1_p1.is_continuation_tail);
}

#[test]
fn test_page_split_continuation_footer_subtotal_and_carry_forward() {
    let mut rows = vec![SplitRowSpec {
        row_index: 0,
        height: 24.0,
        is_header: true,
        cant_split: true,
        keep_with_next: false,
        numeric_values: Vec::new(),
    }];
    let mut cells = vec![
        SplitCellContent {
            cell_index: 0,
            origin_row: 0,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 150.0,
            padding: CellPadding::ZERO,
            is_header: true,
            cant_split: true,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        },
        SplitCellContent {
            cell_index: 1,
            origin_row: 0,
            origin_col: 1,
            row_span: 1,
            col_span: 1,
            x: 150.0,
            width: 150.0,
            padding: CellPadding::ZERO,
            is_header: true,
            cant_split: true,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        },
    ];

    // 6 body rows with amounts 100..=600 in column 1 (total = 2100).
    for r in 1..=6 {
        let amt = (r as f64) * 100.0;
        rows.push(SplitRowSpec {
            row_index: r,
            height: 30.0,
            is_header: false,
            cant_split: true,
            keep_with_next: false,
            numeric_values: vec![(1, amt)],
        });
        cells.push(SplitCellContent {
            cell_index: r * 2,
            origin_row: r,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 150.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: true,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        });
        cells.push(SplitCellContent {
            cell_index: r * 2 + 1,
            origin_row: r,
            origin_col: 1,
            row_span: 1,
            col_span: 1,
            x: 150.0,
            width: 150.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: true,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        });
    }

    let input = SplitTableInput {
        row_count: 7,
        col_count: 2,
        total_width: 300.0,
        cell_spacing: 0.0,
        header_row_count: 1,
        rows,
        cells,
    };

    // Page height 150px: header 24 + subtotal 24 + continuation 20 = 68 => body budget 82 (fits 2 rows = 60px).
    let regions = RegionSequenceSpec::single_column(150.0, 150.0, 300.0);
    let cfg = PageSplitConfig {
        break_mode: PageBreakMode::Table,
        repeat_header: true,
        continuation: ContinuationRowConfig {
            enable_continuation_footer: true,
            continuation_label: "계속".to_string(),
            continuation_row_height: 20.0,
            enable_subtotal_row: true,
            subtotal_label: "소계".to_string(),
            subtotal_row_height: 24.0,
            emit_carry_forward_header: true,
            carry_forward_label: "이월".to_string(),
            carry_forward_row_height: 20.0,
            subtotal_columns: vec![1],
            cumulative_subtotals: true,
            decimal_places: 0,
        },
        ..PageSplitConfig::default()
    };

    let res = split_table_advanced(&input, &regions, &cfg);
    assert!(res.slices.len() >= 3);

    // Slice 0: rows 1..3 (100 + 200 = 300), has 소계 + 계속, no 이월.
    let s0 = &res.slices[0];
    assert!(s0.carry_forward_row.is_none());
    let sub0 = s0.subtotal_row.as_ref().expect("slice 0 subtotal row");
    assert_eq!(sub0.label, "소계");
    assert_eq!(sub0.column_values, vec![(1, 300.0)]);
    let cont0 = s0
        .continuation_notice_row
        .as_ref()
        .expect("slice 0 continuation row");
    assert_eq!(cont0.label, "계속");

    // Slice 1: carries forward 300 in 이월, adds next rows into cumulative 소계!
    let s1 = &res.slices[1];
    let cf1 = s1
        .carry_forward_row
        .as_ref()
        .expect("slice 1 carry-forward row");
    assert_eq!(cf1.label, "이월");
    assert_eq!(cf1.column_values, vec![(1, 300.0)]);
    let sub1 = s1.subtotal_row.as_ref().expect("slice 1 subtotal row");
    assert!(sub1.column_values[0].1 > 300.0);

    // Final slice has NO continuation notice and NO intermediate subtotal footer.
    let last = res.slices.last().expect("final slice");
    assert!(last.subtotal_row.is_none());
    assert!(last.continuation_notice_row.is_none());
    assert!(last.carry_forward_row.is_some());
}

#[test]
fn test_page_split_cross_column_newspaper_flow() {
    let mut rows = vec![SplitRowSpec {
        row_index: 0,
        height: 24.0,
        is_header: true,
        cant_split: true,
        keep_with_next: false,
        numeric_values: Vec::new(),
    }];
    let mut cells = vec![SplitCellContent {
        cell_index: 0,
        origin_row: 0,
        origin_col: 0,
        row_span: 1,
        col_span: 1,
        x: 0.0,
        width: 240.0,
        padding: CellPadding::ZERO,
        is_header: true,
        cant_split: true,
        line_heights: vec![20.0],
        total_content_height: 20.0,
    }];
    for r in 1..=7 {
        rows.push(SplitRowSpec {
            row_index: r,
            height: 30.0,
            is_header: false,
            cant_split: true,
            keep_with_next: false,
            numeric_values: Vec::new(),
        });
        cells.push(SplitCellContent {
            cell_index: r,
            origin_row: r,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 240.0,
            padding: CellPadding::ZERO,
            is_header: false,
            cant_split: true,
            line_heights: vec![20.0],
            total_content_height: 20.0,
        });
    }
    let input = SplitTableInput {
        row_count: 8,
        col_count: 1,
        total_width: 240.0,
        cell_spacing: 0.0,
        header_row_count: 1,
        rows,
        cells,
    };

    // 2 columns per page, each 120px tall => header 24 + 3 rows (90) = 114 fits per column!
    // 7 body rows => (page 0 col 0: 3 rows), (page 0 col 1: 3 rows), (page 1 col 0: 1 row).
    let regions = RegionSequenceSpec::multi_column(2, 240.0, 20.0, 120.0, 120.0);
    let cfg = PageSplitConfig {
        break_mode: PageBreakMode::Table,
        repeat_header: true,
        ..PageSplitConfig::default()
    };

    let res = split_table_advanced(&input, &regions, &cfg);
    assert_eq!(res.slices.len(), 3);
    assert_eq!(
        (res.slices[0].page_index, res.slices[0].column_index),
        (0, 0)
    );
    assert_eq!(
        (res.slices[1].page_index, res.slices[1].column_index),
        (0, 1)
    );
    assert_eq!(
        (res.slices[2].page_index, res.slices[2].column_index),
        (1, 0)
    );
    assert_eq!(res.slices[1].region_kind, SplitRegionKind::Column);
    assert_eq!(res.slices[1].repeated_header_rows, 1);
    assert_eq!(res.slices[2].repeated_header_rows, 1);
}

#[test]
fn test_float_table_text_wrap_left_right_both_exclusions() {
    let page = RectPx {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 600.0,
    };
    let layout = MultiColumnLayout::single_column(page);

    // Centered narrow table: width 120 + margin 10 each side => outer 140 wide at x = 130..270.
    let make_spec = |id: u64, wrap: FloatTableWrapSide| {
        let mut s = FloatingTableSpec::new(TableNodeId::new(id), 120.0, 80.0);
        s.outer_margin = TableMarginsPx::uniform(10.0);
        s.horz_align = HorzObjAlign::Center;
        s.anchor_y = 100.0;
        s.wrap_side = wrap;
        s
    };

    // 1. Both sides wrap => left lane [0, 130] and right lane [270, 400].
    let mut tracker_both = FloatTableTracker::new();
    let p_both =
        tracker_both.place_floating_table(&make_spec(1, FloatTableWrapSide::Both), &layout);
    assert!((p_both.outer_rect.x - 130.0).abs() < EPS);
    assert!((rect_right(p_both.outer_rect) - 270.0).abs() < EPS);
    let lanes_both = tracker_both.available_text_lanes(&layout, 0, 120.0, 16.0, 30.0);
    assert_eq!(lanes_both.len(), 2);
    assert_eq!(lanes_both[0].side, LaneSide::LeftOfTable);
    assert!((lanes_both[0].width() - 130.0).abs() < EPS);
    assert_eq!(lanes_both[1].side, LaneSide::RightOfTable);
    assert!((lanes_both[1].width() - 130.0).abs() < EPS);

    // 2. Left only => only [0, 130].
    let mut tracker_left = FloatTableTracker::new();
    tracker_left.place_floating_table(&make_spec(2, FloatTableWrapSide::Left), &layout);
    let lanes_left = tracker_left.available_text_lanes(&layout, 0, 120.0, 16.0, 30.0);
    assert_eq!(lanes_left.len(), 1);
    assert_eq!(lanes_left[0].side, LaneSide::LeftOfTable);

    // 3. Right only => only [270, 400].
    let mut tracker_right = FloatTableTracker::new();
    tracker_right.place_floating_table(&make_spec(3, FloatTableWrapSide::Right), &layout);
    let lanes_right = tracker_right.available_text_lanes(&layout, 0, 120.0, 16.0, 30.0);
    assert_eq!(lanes_right.len(), 1);
    assert_eq!(lanes_right[0].side, LaneSide::RightOfTable);

    // 4. TopAndBottom => 0 lanes in band, next_clear_y jumps to outer bottom (200.0).
    let mut tracker_tb = FloatTableTracker::new();
    tracker_tb.place_floating_table(&make_spec(4, FloatTableWrapSide::TopAndBottom), &layout);
    let lanes_tb = tracker_tb.available_text_lanes(&layout, 0, 120.0, 16.0, 30.0);
    assert!(lanes_tb.is_empty());
    let clear_y = tracker_tb.next_clear_y(&layout, 0, 120.0, 16.0, 30.0);
    assert!((clear_y - 200.0).abs() < EPS);
}

#[test]
fn test_float_table_span_all_columns_and_newspaper_split() {
    let page = RectPx {
        x: 0.0,
        y: 0.0,
        width: 640.0,
        height: 800.0,
    };
    let layout = MultiColumnLayout::uniform(page, 3, 20.0); // 3 cols of 200px each

    let mut spec = FloatingTableSpec::new(TableNodeId::new(10), 560.0, 100.0);
    spec.outer_margin = TableMarginsPx::uniform(10.0);
    spec.column_span = ColumnSpanPolicy::AutoSpanWhenWiderThanColumn;
    spec.anchor_y = 220.0;
    spec.horz_align = HorzObjAlign::Center;

    let mut tracker = FloatTableTracker::new();
    let placed = tracker.place_floating_table(&spec, &layout);
    assert!(placed.spans_all_columns);
    assert_eq!(placed.spanned_columns, 0..3);

    // Every newspaper column must be blocked across y=240..256.
    for col_idx in 0..3 {
        let lanes = tracker.available_text_lanes(&layout, col_idx, 240.0, 16.0, 30.0);
        assert!(
            lanes.is_empty(),
            "col {col_idx} must be blocked by spanning table"
        );
    }

    // Partition newspaper columns into upper (0..220) and lower (340..800).
    let split = FloatTableTracker::partition_newspaper_columns_around_span(&layout, &placed);
    assert_eq!(split.upper_columns.len(), 3);
    assert_eq!(split.lower_columns.len(), 3);
    assert!((split.upper_columns[0].height - 220.0).abs() < EPS);
    assert!((split.lower_columns[0].y - 340.0).abs() < EPS);
    assert!((split.lower_columns[0].height - 460.0).abs() < EPS);
}

#[test]
fn test_float_table_side_by_side_collision_avoidance_and_pushdown() {
    let page = RectPx {
        x: 0.0,
        y: 0.0,
        width: 480.0,
        height: 700.0,
    };
    let layout = MultiColumnLayout::single_column(page);
    let mut tracker = FloatTableTracker::new();

    // Table A: outer 170×90 at (0, 100).
    let mut spec_a = FloatingTableSpec::new(TableNodeId::new(1), 160.0, 80.0);
    spec_a.outer_margin = TableMarginsPx::uniform(5.0);
    spec_a.anchor_y = 100.0;
    let placed_a = tracker.place_floating_table(&spec_a, &layout);
    assert!((placed_a.outer_rect.x - 0.0).abs() < EPS);
    assert!((placed_a.outer_rect.y - 100.0).abs() < EPS);

    // Table B: same anchor (0, 100), prefer_side_by_side = true, gap = 10 -> sits at x = 180, y = 100!
    let mut spec_b = FloatingTableSpec::new(TableNodeId::new(2), 160.0, 80.0);
    spec_b.outer_margin = TableMarginsPx::uniform(5.0);
    spec_b.anchor_y = 100.0;
    spec_b.prefer_side_by_side = true;
    spec_b.side_by_side_gap = 10.0;
    let placed_b = tracker.place_floating_table(&spec_b, &layout);
    assert!((placed_b.outer_rect.x - 180.0).abs() < EPS);
    assert!((placed_b.outer_rect.y - 100.0).abs() < EPS);
    assert!(!rect_intersects(
        placed_a.outer_rect,
        placed_b.outer_rect,
        EPS
    ));
    assert!(
        placed_b
            .collision_adjustments
            .iter()
            .any(|a| matches!(a, CollisionAdjustment::ShiftedSideBySide { .. }))
    );

    // Table C: wider (outer 210), cannot fit right of B (180 + 170 + 10 + 210 = 570 > 480) -> pushes down!
    let mut spec_c = FloatingTableSpec::new(TableNodeId::new(3), 200.0, 80.0);
    spec_c.outer_margin = TableMarginsPx::uniform(5.0);
    spec_c.anchor_y = 100.0;
    spec_c.prefer_side_by_side = true;
    spec_c.side_by_side_gap = 10.0;
    let placed_c = tracker.place_floating_table(&spec_c, &layout);
    assert!(placed_c.outer_rect.y >= rect_bottom(placed_a.outer_rect) - EPS);
    assert!(!rect_intersects(
        placed_a.outer_rect,
        placed_c.outer_rect,
        EPS
    ));
    assert!(!rect_intersects(
        placed_b.outer_rect,
        placed_c.outer_rect,
        EPS
    ));
    assert!(
        placed_c
            .collision_adjustments
            .iter()
            .any(|a| matches!(a, CollisionAdjustment::PushedDown { .. }))
    );
}

#[test]
fn test_caption_all_four_sides_geometry_full_size_vs_auto_width() {
    let table_rect = RectPx {
        x: 50.0,
        y: 100.0,
        width: 300.0,
        height: 140.0,
    };
    let margin = TableMarginsPx::new(12.0, 12.0, 6.0, 6.0);
    let mut numberer = TableCaptionNumberer::default();

    // 1. Top + FullSize
    let top_in = TableCaptionInput {
        side: CaptionSide::Top,
        width_mode: CaptionWidthMode::FullSize,
        gap: 8.0,
        raw_text: "분기 실적".to_string(),
        explicit_height: Some(20.0),
        ..TableCaptionInput::default()
    };
    let top_out = solve_table_caption(
        TableNodeId::new(1),
        table_rect,
        margin,
        &top_in,
        &mut numberer,
    );
    assert!((top_out.resolved_caption_width - 324.0).abs() < EPS);
    assert!((rect_bottom(top_out.caption_rect) + 8.0 - top_out.table_rect.y).abs() < EPS);
    assert!((top_out.combined_rect.height - (140.0 + 20.0 + 8.0)).abs() < EPS);

    // 2. Bottom + AutoWidth (narrower than table width 300)
    let bot_in = TableCaptionInput {
        side: CaptionSide::Bottom,
        width_mode: CaptionWidthMode::AutoWidth,
        gap: 6.0,
        raw_text: "요약".to_string(),
        explicit_height: Some(18.0),
        ..TableCaptionInput::default()
    };
    let bot_out = solve_table_caption(
        TableNodeId::new(2),
        table_rect,
        margin,
        &bot_in,
        &mut numberer,
    );
    assert!(bot_out.resolved_caption_width < table_rect.width);
    assert!((rect_bottom(bot_out.table_rect) + 6.0 - bot_out.caption_rect.y).abs() < EPS);

    // 3. Left + Explicit width + Center vertical alignment
    let left_in = TableCaptionInput {
        side: CaptionSide::Left,
        width_mode: CaptionWidthMode::Explicit(90.0),
        gap: 10.0,
        raw_text: "좌측 캡션".to_string(),
        explicit_height: Some(40.0),
        side_vertical_align: VerticalAlign::Center,
        ..TableCaptionInput::default()
    };
    let left_out = solve_table_caption(
        TableNodeId::new(3),
        table_rect,
        margin,
        &left_in,
        &mut numberer,
    );
    assert!((rect_right(left_out.caption_rect) + 10.0 - left_out.table_rect.x).abs() < EPS);
    assert!((left_out.caption_rect.y - (100.0 + 50.0)).abs() < EPS);
    assert!((left_out.combined_rect.width - (90.0 + 10.0 + 300.0)).abs() < EPS);

    // 4. Right + Explicit width + Bottom vertical alignment
    let right_in = TableCaptionInput {
        side: CaptionSide::Right,
        width_mode: CaptionWidthMode::Explicit(80.0),
        gap: 10.0,
        raw_text: "우측 캡션".to_string(),
        explicit_height: Some(30.0),
        side_vertical_align: VerticalAlign::Bottom,
        ..TableCaptionInput::default()
    };
    let right_out = solve_table_caption(
        TableNodeId::new(4),
        table_rect,
        margin,
        &right_in,
        &mut numberer,
    );
    assert!((rect_right(right_out.table_rect) + 10.0 - right_out.caption_rect.x).abs() < EPS);
    assert!((rect_bottom(right_out.caption_rect) - rect_bottom(right_out.table_rect)).abs() < EPS);
}

#[test]
fn test_caption_auto_numbering_korean_and_chapter_prefixed_continuations() {
    // 1. Korean sequential numbering (`표 1`, `표 2`, `표 1 (계속)`).
    let mut ko = TableCaptionNumberer::new(CaptionNumberingStyle::korean_default());
    let n1 = ko.assign_number(TableNodeId::new(10), None);
    let n2 = ko.assign_number(TableNodeId::new(11), None);
    assert_eq!(n1.base_label, "표 1");
    assert_eq!(n1.continuation_label, "표 1 (계속)");
    assert_eq!(n2.base_label, "표 2");

    // Repeated lookup for same table returns deterministic assigned number without incrementing.
    let n1_again = ko.assign_number(TableNodeId::new(10), None);
    assert_eq!(n1_again, n1);

    let full_first = ko.compose_caption_text(Some(&n1), "매출 현황", false, None);
    let full_cont = ko.compose_caption_text(Some(&n1), "매출 현황", true, None);
    assert_eq!(full_first, "표 1 매출 현황");
    assert_eq!(full_cont, "표 1 (계속) 매출 현황");

    // 2. English chapter-prefixed numbering (`Table 1-1`, `Table 1-2`, `Table 2-1`).
    let mut en = TableCaptionNumberer::new(CaptionNumberingStyle::english_chapter());
    let c1_t1 = en.assign_number(TableNodeId::new(20), None);
    let c1_t2 = en.assign_number(TableNodeId::new(21), None);
    assert_eq!(c1_t1.base_label, "Table 1-1");
    assert_eq!(c1_t2.base_label, "Table 1-2");

    en.enter_chapter(2);
    let c2_t1 = en.assign_number(TableNodeId::new(22), None);
    assert_eq!(c2_t1.base_label, "Table 2-1");
    assert_eq!(c2_t1.continuation_label, "Table 2-1 (continued)");

    // 3. Slice caption generation across 3 slices.
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 200.0,
    };
    let cap_in = TableCaptionInput {
        side: CaptionSide::Top,
        raw_text: "매출 현황".to_string(),
        repeat_on_continuation: true,
        ..TableCaptionInput::default()
    };
    let layout = solve_table_caption(
        TableNodeId::new(10),
        rect,
        TableMarginsPx::ZERO,
        &cap_in,
        &mut ko,
    );
    let sc0 = build_slice_caption(&layout, rect, 0, 3).expect("slice 0 caption");
    let sc1 = build_slice_caption(&layout, rect, 1, 3).expect("slice 1 caption");
    let sc2 = build_slice_caption(&layout, rect, 2, 3).expect("slice 2 caption");
    assert!(!sc0.is_continuation);
    assert_eq!(sc0.label, "표 1 매출 현황");
    assert!(sc1.is_continuation);
    assert_eq!(sc1.label, "표 1 (계속) 매출 현황");
    assert!(sc2.is_continuation);
    assert_eq!(sc2.label, "표 1 (계속) 매출 현황");
}

#[test]
fn test_caption_keep_with_table_pagination_glue_top_and_bottom() {
    let mut numberer = TableCaptionNumberer::default();
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 180.0,
    };

    // 1. Top caption glue: remaining 50px cannot hold caption (20+6) + table head (60) => Defer.
    let top_layout = solve_table_caption(
        TableNodeId::new(1),
        rect,
        TableMarginsPx::ZERO,
        &TableCaptionInput {
            side: CaptionSide::Top,
            gap: 6.0,
            explicit_height: Some(20.0),
            keep_with_table: true,
            ..TableCaptionInput::default()
        },
        &mut numberer,
    );
    let act_top = evaluate_caption_pagination_glue(&top_layout, 50.0, 600.0, 60.0, 180.0);
    assert!(matches!(
        act_top,
        CaptionPaginationAction::DeferTableAndCaptionToNextPage { .. }
    ));

    // 2. Bottom caption glue: table (180px) fits in 190px, but table + bottom caption (206px) overflows!
    let bot_layout = solve_table_caption(
        TableNodeId::new(2),
        rect,
        TableMarginsPx::ZERO,
        &TableCaptionInput {
            side: CaptionSide::Bottom,
            gap: 6.0,
            explicit_height: Some(20.0),
            keep_with_table: true,
            ..TableCaptionInput::default()
        },
        &mut numberer,
    );
    let act_bot = evaluate_caption_pagination_glue(&bot_layout, 190.0, 600.0, 60.0, 180.0);
    assert!(matches!(
        act_bot,
        CaptionPaginationAction::PullLastRowWithBottomCaption { reserve_height }
            if (reserve_height - 26.0).abs() < EPS
    ));

    // 3. Verify AdvTableSolver pulls the last row onto page 2 with the bottom caption!
    let mut node = NestedTableNode::new(TableNodeId::new(99), 5, 1);
    node.header_row_count = 1;
    for r in 0..5 {
        let mut cell = NestedCellSpec::simple_text(r, r, 0, &format!("Row {r}"), 12.0);
        cell.declared_height = 36.0;
        cell.cant_split = true;
        node.cells.push(cell);
        node.set_row_cant_split(r, true);
    }
    // Total table height = 5 * 36 = 180px. Remaining height = 190px; bottom caption needs 26px.
    let ctx = AdvPageContext {
        page_rect: RectPx {
            x: 0.0,
            y: 0.0,
            width: 400.0,
            height: 600.0,
        },
        start_page: 0,
        start_column: 0,
        columns_per_page: 1,
        column_gutter_px: 0.0,
        first_region_available_height: 190.0,
        cursor_y: 410.0,
    };
    let input = AdvTableInput::new(node, ctx)
        .with_caption(TableCaptionInput {
            side: CaptionSide::Bottom,
            gap: 6.0,
            explicit_height: Some(20.0),
            keep_with_table: true,
            repeat_on_continuation: false,
            raw_text: "하단 캡션".to_string(),
            ..TableCaptionInput::default()
        })
        .with_split_config(PageSplitConfig {
            break_mode: PageBreakMode::Table,
            repeat_header: true,
            ..PageSplitConfig::default()
        });

    let mut solver = AdvTableSolver::default();
    let res = solver.solve(&input).expect("bottom caption glue solve");
    assert_eq!(
        res.slices.len(),
        2,
        "final row must pull onto page 2 with bottom caption"
    );
    assert_eq!(res.slices[1].row_range, 4..5);
    assert!(res.slices[0].caption_rect.is_none());
    assert!(res.slices[1].caption_rect.is_some());
}

#[test]
fn test_adv_table_solver_end_to_end_nested_split_caption_float_and_model() {
    // Part A: End-to-end orchestration with nested child table + multi-page split + Top continuation caption.
    let mut tree = NestedTableNode::new(TableNodeId::new(1000), 6, 2);
    tree.header_row_count = 1;
    tree.cells
        .push(NestedCellSpec::simple_text(0, 0, 0, "항목", 12.0));
    tree.cells
        .push(NestedCellSpec::simple_text(1, 0, 1, "금액", 12.0));
    tree.cells[0].declared_height = 28.0;
    tree.cells[1].declared_height = 28.0;

    let nested_child =
        NestedTableNode::uniform_text_grid(TableNodeId::new(1001), 2, 2, 10.0, |r, c| {
            format!("Sub-{r}-{c}")
        });

    for r in 1..6 {
        let mut left_cell = if r == 1 {
            NestedCellSpec::with_nested_table(r * 2, r, 0, nested_child.clone())
        } else {
            NestedCellSpec::simple_text(r * 2, r, 0, &format!("항목 {r}"), 12.0)
        };
        left_cell.declared_height = 48.0;
        left_cell.cant_split = true;

        let mut right_cell =
            NestedCellSpec::simple_text(r * 2 + 1, r, 1, &format!("{}", r * 1000), 12.0);
        right_cell.declared_height = 48.0;
        right_cell.cant_split = true;
        right_cell.numeric_value = Some((r as f64) * 1000.0);

        tree.cells.push(left_cell);
        tree.cells.push(right_cell);
        tree.set_row_cant_split(r, true);
    }

    let ctx = AdvPageContext {
        page_rect: RectPx {
            x: 0.0,
            y: 0.0,
            width: 480.0,
            height: 220.0,
        },
        start_page: 0,
        start_column: 0,
        columns_per_page: 1,
        column_gutter_px: 0.0,
        first_region_available_height: 220.0,
        cursor_y: 0.0,
    };

    let input = AdvTableInput::new(tree, ctx)
        .with_caption(TableCaptionInput {
            side: CaptionSide::Top,
            gap: 6.0,
            raw_text: "예산 명세".to_string(),
            explicit_height: Some(20.0),
            repeat_on_continuation: true,
            ..TableCaptionInput::default()
        })
        .with_split_config(PageSplitConfig {
            break_mode: PageBreakMode::Table,
            repeat_header: true,
            continuation: ContinuationRowConfig {
                enable_continuation_footer: true,
                enable_subtotal_row: true,
                subtotal_columns: vec![1],
                ..ContinuationRowConfig::default()
            },
            ..PageSplitConfig::default()
        });

    let mut solver = AdvTableSolver::default();
    let res = solver.solve(&input).expect("end-to-end solve");
    assert!(res.slices.len() >= 2);
    assert_eq!(res.stats.total_nested_tables, 1);
    assert_eq!(res.stats.max_nesting_depth, 1);
    assert_eq!(
        res.slices[0].caption_label.as_deref(),
        Some("표 1 예산 명세")
    );
    assert!(!res.slices[0].is_continuation_caption);
    assert_eq!(
        res.slices[1].caption_label.as_deref(),
        Some("표 1 (계속) 예산 명세")
    );
    assert!(res.slices[1].is_continuation_caption);
    assert!(
        !res.slices[0].nested_placements.is_empty(),
        "nested child table placement must be mapped onto slice 0"
    );

    // Part B: Direct conversion & solve from lossless model `RichTable` with embedded nested `Table` and `Caption`.
    let mut inner_tbl = Table::new_grid(77, 1, 2, HwpUnit::from_mm(40.0));
    inner_tbl.rows[0].cells[0] = TableCell::simple(0, 0, HwpUnit::from_mm(20.0), "Inner-A");
    inner_tbl.rows[0].cells[1] = TableCell::simple(1, 0, HwpUnit::from_mm(20.0), "Inner-B");

    let mut outer_tbl = Table::new_grid(88, 2, 2, HwpUnit::from_mm(120.0));
    outer_tbl.treat_as_char = false;
    outer_tbl.rows[1].cells[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(0, InlineControl::Table(Box::new(inner_tbl)))],
        ..Paragraph::default()
    });

    let mut rich = RichTable::from(&outer_tbl);
    rich.caption = Some(Caption {
        side: CaptionSide::Top,
        full_size: false,
        width: HwpUnit::ZERO,
        gap: HwpUnit::from_mm(2.0),
        last_width: HwpUnit::ZERO,
        paragraphs: vec![Paragraph::from_text("모델 변환 표")],
    });
    rich.outer_margin = Margins::uniform(HwpUnit::from_mm(2.0));

    let rich_res = solver
        .solve_from_rich_table(&rich, AdvPageContext::standard_single_column(700.0))
        .expect("solve_from_rich_table must succeed");
    assert_eq!(rich_res.stats.total_nested_tables, 1);
    assert!(rich_res.float_placement.is_some());
    assert_eq!(
        rich_res.slices[0].caption_label.as_deref(),
        Some("표 2 모델 변환 표")
    );
    assert!(!rich_res.slices[0].exclusion_zones.is_empty());
}

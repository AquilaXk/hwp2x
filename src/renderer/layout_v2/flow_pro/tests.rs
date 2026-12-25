//! Comprehensive unit test suite (18 tests) for `renderer::layout_v2::flow_pro`.
//!
//! Covers:
//! - Continuous 1-col → 3-col balanced → 2-col asymmetric single-page transitions
//! - Binary-search + discrete line-snap column balancing
//! - `NextPage`, `EvenPage`, `OddPage`, and `Column` breaks with blank filler insertion
//! - Multi-page continuous zone overflow & tail balancing
//! - Model `ColDef` proportional weight & mirror-direction bridging
//! - Balanced footnote height reservation inside continuous multi-column zones
//! - Global DP `keep_with_next` chains, widow/orphan (2 & 3 lines), `keep_lines_together` +
//!   oversized relaxation, heading-keep-with-table + repeated headers, footnote-citation
//!   co-location with exact height reservation, hard `page_break_before`, and windowed DP
//! - Hancom 2/3/4-line drop-cap rectangular & glyph-silhouette stepped wrapping, optical
//!   cap-height/baseline alignment, custom polygon inset, margin placement, and spillover
//! - Incremental dirty-paragraph relayout with O(1)-page early convergence (exact unchanged and
//!   +1 page shifted convergence) on 100-page documents
//! - End-to-end [`FlowProEngine`] pipeline & `Document::sample_demo()` model bridge.

use super::*;
use crate::model::{ColDef, ColumnDirection, Document, RichBorderEdge};
use crate::units::{ColorRef, HwpUnit, RectPx};

fn test_continuous_solver(content_w: f64, content_h: f64) -> ContinuousSectionSolver {
    ContinuousSectionSolver::with_config(ContinuousSectionSolverConfig {
        page_width_px: content_w + 100.0,
        page_height_px: content_h + 100.0,
        content_rect: RectPx {
            x: 50.0,
            y: 50.0,
            width: content_w,
            height: content_h,
        },
        footnote_separator_height_px: 14.0,
        ..ContinuousSectionSolverConfig::default()
    })
}

fn make_uniform_atoms(block_id_start: u64, count: usize, line_h: f64) -> Vec<ZoneFlowAtom> {
    (0..count)
        .map(|i| ZoneFlowAtom::line(block_id_start + i as u64, 0, 1, line_h))
        .collect()
}

fn build_100_page_incremental_blocks(
    pages: usize,
    blocks_per_page: usize,
    lines_per_block: usize,
    line_h: f64,
) -> Vec<IncrementalBlockInput> {
    let mut blocks = Vec::with_capacity(pages * blocks_per_page);
    let mut id = 1u64;
    for _p in 0..pages {
        for _b in 0..blocks_per_page {
            let block = IncrementalBlockInput::paragraph(
                id,
                0,
                vec![line_h; lines_per_block],
                0.0,
                0.0,
                id * 131 + 7,
            );
            blocks.push(block);
            id += 1;
        }
    }
    blocks
}

#[test]
fn test_continuous_1_to_3_to_2_asymmetric_single_page() {
    let solver = test_continuous_solver(600.0, 900.0);

    // Zone 0: 1-column full-width header (2 lines x 24px = 48px + 12px bottom spacing).
    let mut z0 = ColumnZoneSpec::single_column(0, SectionBreakKind::Continuous, 600.0);
    z0.bottom_spacing_px = 12.0;
    let sec0 = ContinuousSectionInput {
        zone: z0,
        atoms: make_uniform_atoms(1, 2, 24.0),
    };

    // Zone 1: 3-column equal balanced zone (9 lines x 20px => 3 lines = 60px per col).
    let mut z1 = ColumnZoneSpec::equal_columns(1, SectionBreakKind::Continuous, 3, 600.0, 15.0);
    z1.bottom_spacing_px = 12.0;
    z1.separator_rule_width_px = 1.0;
    let sec1 = ContinuousSectionInput {
        zone: z1,
        atoms: make_uniform_atoms(100, 9, 20.0),
    };

    // Zone 2: 2-column asymmetric zone [200px, 380px] with 20px gap (6 lines x 20px => 60px/col).
    let mut z2 = ColumnZoneSpec::asymmetric_columns(
        2,
        SectionBreakKind::Continuous,
        vec![200.0, 380.0],
        vec![20.0],
    );
    z2.separator_rule_width_px = 1.0;
    let sec2 = ContinuousSectionInput {
        zone: z2,
        atoms: make_uniform_atoms(200, 6, 20.0),
    };

    let result = solver.layout_sections(&[sec0, sec1, sec2]);

    assert_eq!(
        result.pages.len(),
        1,
        "all 3 zones must fit on a single page"
    );
    assert_eq!(result.same_page_transitions, 2);
    assert_eq!(result.total_balanced_zones, 2);

    let page = &result.pages[0];
    assert_eq!(page.zones.len(), 3);

    // Zone 0 checks.
    assert_eq!(page.zones[0].columns.len(), 1);
    assert!((page.zones[0].columns[0].width_px - 600.0).abs() < 1e-3);
    assert!((page.zones[0].zone_height_px - 48.0).abs() < 1e-3);

    // Zone 1 checks (3 balanced columns).
    let b3 = &page.zones[1];
    assert_eq!(b3.columns.len(), 3);
    assert_eq!(b3.separator_lines.len(), 2);
    assert!((b3.zone_height_px - 60.0).abs() < 0.1);
    assert!(b3.balance_trace.feasible);
    assert!(b3.balance_trace.imbalance_px < 0.1);
    for col in &b3.columns {
        assert!((col.width_px - 190.0).abs() < 1e-3);
        assert_eq!(col.atom_count, 3);
        assert!((col.used_height_px - 60.0).abs() < 0.1);
    }

    // Zone 2 checks (2 asymmetric columns).
    let b2 = &page.zones[2];
    assert_eq!(b2.columns.len(), 2);
    assert_eq!(b2.separator_lines.len(), 1);
    assert!((b2.columns[0].width_px - 200.0).abs() < 1e-3);
    assert!((b2.columns[1].width_px - 380.0).abs() < 1e-3);
    assert!((b2.zone_height_px - 60.0).abs() < 0.1);
    assert!(b2.balance_trace.imbalance_px < 0.1);

    // Strict non-overlapping monotonic Y stacking on the single page.
    assert!(page.zones[0].y_start_px + page.zones[0].zone_height_px < page.zones[1].y_start_px);
    assert!(page.zones[1].y_start_px + page.zones[1].zone_height_px < page.zones[2].y_start_px);
}

#[test]
fn test_continuous_binary_search_line_snap_balance_non_uniform_heights() {
    let solver = test_continuous_solver(600.0, 900.0);
    let zone = ColumnZoneSpec::equal_columns(0, SectionBreakKind::Continuous, 3, 600.0, 18.0);
    let heights = [20.0, 20.0, 20.0, 30.0, 30.0, 20.0, 20.0];
    let atoms: Vec<ZoneFlowAtom> = heights
        .iter()
        .enumerate()
        .map(|(i, &h)| ZoneFlowAtom::line(i as u64 + 1, 0, 1, h))
        .collect();

    let slice = solver.solve_zone_slice(&zone, &atoms, 0, 0, 1, 0, 50.0, 900.0, false, true);

    assert!(slice.balance_trace.feasible);
    assert!(slice.balance_trace.iterations >= 1);
    assert!((slice.zone_height_px - 60.0).abs() < 0.15);
    assert_eq!(slice.placements.len(), 7);
    assert!((slice.columns[0].used_height_px - 60.0).abs() < 0.1);
    assert!((slice.columns[1].used_height_px - 60.0).abs() < 0.1);
    assert!((slice.columns[2].used_height_px - 40.0).abs() < 0.1);
}

#[test]
fn test_section_break_next_even_odd_and_column() {
    let solver = test_continuous_solver(540.0, 800.0);
    let sections = vec![
        ContinuousSectionInput {
            zone: ColumnZoneSpec::single_column(0, SectionBreakKind::Continuous, 540.0),
            atoms: make_uniform_atoms(1, 2, 20.0),
        },
        // Lands on physical page 2 (even, no filler needed).
        ContinuousSectionInput {
            zone: ColumnZoneSpec::single_column(1, SectionBreakKind::EvenPage, 540.0),
            atoms: make_uniform_atoms(10, 2, 20.0),
        },
        // Next page would be 3 (odd) -> blank filler on page 3, lands on physical page 4.
        ContinuousSectionInput {
            zone: ColumnZoneSpec::single_column(2, SectionBreakKind::EvenPage, 540.0),
            atoms: make_uniform_atoms(20, 2, 20.0),
        },
        // Lands on physical page 5.
        ContinuousSectionInput {
            zone: ColumnZoneSpec::single_column(3, SectionBreakKind::NextPage, 540.0),
            atoms: make_uniform_atoms(30, 2, 20.0),
        },
        // Next page would be 6 (even) -> blank filler on page 6, lands on physical page 7.
        ContinuousSectionInput {
            zone: ColumnZoneSpec::single_column(4, SectionBreakKind::OddPage, 540.0),
            atoms: make_uniform_atoms(40, 2, 20.0),
        },
        // Column break stays on physical page 7 as a new zone band.
        ContinuousSectionInput {
            zone: ColumnZoneSpec::equal_columns(5, SectionBreakKind::Column, 2, 540.0, 20.0),
            atoms: make_uniform_atoms(50, 4, 20.0),
        },
    ];

    let res = solver.layout_sections(&sections);

    assert_eq!(res.blank_filler_pages, 2);
    assert_eq!(res.pages.len(), 7);
    assert!(!res.pages[0].is_blank_filler);
    assert!(!res.pages[1].is_blank_filler);
    assert!(
        res.pages[2].is_blank_filler,
        "physical page 3 must be blank filler"
    );
    assert_eq!(res.pages[3].zones[0].section_id, 2);
    assert_eq!(res.pages[4].zones[0].section_id, 3);
    assert!(
        res.pages[5].is_blank_filler,
        "physical page 6 must be blank filler"
    );
    assert_eq!(
        res.pages[6].zones.len(),
        2,
        "section 4 and column-break section 5 share page 7"
    );
    assert_eq!(res.pages[6].zones[0].section_id, 4);
    assert_eq!(res.pages[6].zones[1].section_id, 5);
}

#[test]
fn test_continuous_zone_overflow_fills_page1_and_balances_page2_tail() {
    let solver = test_continuous_solver(560.0, 200.0);
    let sec0 = ContinuousSectionInput {
        zone: ColumnZoneSpec::single_column(0, SectionBreakKind::Continuous, 560.0),
        atoms: make_uniform_atoms(1, 5, 20.0), // 100px on page 0 -> leaves 100px
    };
    let sec1 = ContinuousSectionInput {
        zone: ColumnZoneSpec::equal_columns(1, SectionBreakKind::Continuous, 2, 560.0, 20.0),
        atoms: make_uniform_atoms(100, 16, 20.0), // 10 fit on page 0 (5/col), 6 spill to page 1 (3/col)
    };

    let res = solver.layout_sections(&[sec0, sec1]);

    assert_eq!(res.pages.len(), 2);
    assert_eq!(res.pages[0].zones.len(), 2);
    let p0_z1 = &res.pages[0].zones[1];
    assert!(p0_z1.has_overflow_remainder);
    assert_eq!(p0_z1.placements.len(), 10);

    assert_eq!(res.pages[1].zones.len(), 1);
    let p1_z0 = &res.pages[1].zones[0];
    assert!(p1_z0.is_continuation);
    assert!(!p1_z0.has_overflow_remainder);
    assert_eq!(p1_z0.placements.len(), 6);
    assert!((p1_z0.zone_height_px - 60.0).abs() < 0.1);
    assert!(p1_z0.balance_trace.imbalance_px < 0.1);
}

#[test]
fn test_continuous_section_from_model_col_def_and_mirror_direction() {
    let col_def = ColDef {
        count: 2,
        direction: ColumnDirection::Mirror,
        same_width: false,
        proportional_weights: Some(vec![(10_000, 2_000), (20_768, 0)]),
        separator_line: RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK),
        ..ColDef::default()
    };

    let zone = ColumnZoneSpec::from_model_col_def(7, SectionBreakKind::Continuous, &col_def, 600.0);
    assert_eq!(zone.column_count, 2);
    assert!(zone.separator_rule_width_px > 0.5);
    assert!(zone.column_widths_px[0] < zone.column_widths_px[1]);

    let odd_spans = zone.resolve_column_x_spans(50.0, 600.0, 1);
    let even_spans = zone.resolve_column_x_spans(50.0, 600.0, 2);
    assert!(odd_spans[0].0 < odd_spans[1].0, "odd page fills LTR");
    assert!(
        even_spans[0].0 > even_spans[1].0,
        "even mirror page flips reading order RTL"
    );
    assert!((odd_spans[0].1 - even_spans[1].1).abs() < 1e-3);
}

#[test]
fn test_continuous_balanced_footnote_reservation() {
    let solver = test_continuous_solver(560.0, 200.0);
    let mut atoms = make_uniform_atoms(1, 10, 20.0);
    atoms[2].footnote_height_px = 46.0; // + 14.0 separator = 60.0 reserved, leaving 140.0 body.

    let sec = ContinuousSectionInput {
        zone: ColumnZoneSpec::equal_columns(0, SectionBreakKind::Continuous, 2, 560.0, 20.0),
        atoms,
    };
    let res = solver.layout_sections(&[sec]);

    assert_eq!(res.pages.len(), 1);
    let page = &res.pages[0];
    assert!((page.footnote_area_height_px - 60.0).abs() < 0.1);
    assert!((page.zones[0].zone_height_px - 100.0).abs() < 0.1);
    assert!((page.remaining_height_px - 40.0).abs() < 0.1);
}

#[test]
fn test_dp_keep_with_next_chain_moves_heading_subheading_body_together() {
    let solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 200.0,
        ..PaginationDpConfig::default()
    });

    let mut filler = PaginationBlock::paragraph(1, vec![20.0; 7]);
    filler.space_after_px = 0.0;

    let mut h1 = PaginationBlock::heading(2, 1, vec![22.0]);
    h1.space_before_px = 0.0;
    h1.space_after_px = 0.0;

    let mut h2 = PaginationBlock::heading(3, 2, vec![20.0]);
    h2.space_before_px = 0.0;
    h2.space_after_px = 0.0;

    let mut body = PaginationBlock::paragraph(4, vec![20.0; 4]);
    body.space_after_px = 0.0;
    body.orphan_lines = 2;
    body.widow_lines = 2;

    let sol = solver.solve(&[filler, h1, h2, body]);

    assert_eq!(sol.total_pages, 2);
    assert_eq!(sol.first_page_of_block(1), Some(0));
    assert_eq!(
        sol.first_page_of_block(2),
        Some(1),
        "H1 must move with H2 and Body"
    );
    assert_eq!(
        sol.first_page_of_block(3),
        Some(1),
        "H2 must stay glued to H1 and Body"
    );
    assert_eq!(
        sol.first_page_of_block(4),
        Some(1),
        "Body must start on same page as headings"
    );
    assert!(sol.keep_chains_preserved >= 2);
    assert_eq!(sol.widow_orphan_violations, 0);
}

#[test]
fn test_dp_widow_and_orphan_control_2_and_3_lines() {
    let solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 200.0,
        ..PaginationDpConfig::default()
    });

    // Part A: Orphan control (only 20px left on page 0 -> must not place 1 lone line of block 2).
    let mut b1 = PaginationBlock::paragraph(1, vec![20.0; 9]); // 180px
    b1.space_after_px = 0.0;
    let mut b2 = PaginationBlock::paragraph(2, vec![20.0; 4]);
    b2.space_after_px = 0.0;
    b2.orphan_lines = 2;
    b2.widow_lines = 2;
    let sol_orphan = solver.solve(&[b1, b2]);
    assert_eq!(sol_orphan.first_page_of_block(2), Some(1));
    assert_eq!(sol_orphan.widow_orphan_violations, 0);

    // Part B: Widow control (60px left on page 0 -> cannot place 3 of 4 lines leaving 1 widow).
    let mut c1 = PaginationBlock::paragraph(10, vec![20.0; 7]); // 140px
    c1.space_after_px = 0.0;
    let mut c2 = PaginationBlock::paragraph(11, vec![20.0; 4]);
    c2.space_after_px = 0.0;
    c2.orphan_lines = 2;
    c2.widow_lines = 2;
    let sol_widow = solver.solve(&[c1, c2]);
    assert_eq!(sol_widow.widow_orphan_violations, 0);
    let p1_atoms = &sol_widow.atoms[sol_widow.pages[1].atom_start..sol_widow.pages[1].atom_end];
    let c2_on_p1 = p1_atoms.iter().filter(|a| a.block_id == 11).count();
    assert!(
        c2_on_p1 >= 2,
        "at least 2 lines must land on page 1, got {c2_on_p1}"
    );

    // Part C: 3-line widow/orphan control on 6-line paragraph over 100px page (5 lines max -> must split 3+3).
    let solver3 = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 100.0,
        ..PaginationDpConfig::default()
    });
    let mut d1 = PaginationBlock::paragraph(20, vec![20.0; 6]);
    d1.space_after_px = 0.0;
    d1.orphan_lines = 3;
    d1.widow_lines = 3;
    let sol3 = solver3.solve(&[d1]);
    assert_eq!(sol3.total_pages, 2);
    assert_eq!(sol3.widow_orphan_violations, 0);
    assert_eq!(sol3.pages[0].atom_end - sol3.pages[0].atom_start, 3);
    assert_eq!(sol3.pages[1].atom_end - sol3.pages[1].atom_start, 3);
}

#[test]
fn test_dp_keep_lines_together_and_oversized_relaxation() {
    let solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 120.0,
        ..PaginationDpConfig::default()
    });

    let mut b1 = PaginationBlock::paragraph(1, vec![20.0; 3]); // 60px
    b1.space_after_px = 0.0;
    let mut b2 = PaginationBlock::paragraph(2, vec![20.0; 4]); // 80px atomic -> moves to page 1
    b2.space_after_px = 0.0;
    b2.keep_lines_together = true;
    let mut b3 = PaginationBlock::paragraph(3, vec![20.0; 10]); // 200px > 120px -> must relax & split
    b3.space_after_px = 0.0;
    b3.keep_lines_together = true;

    let sol = solver.solve(&[b1, b2, b3]);

    assert_eq!(sol.first_page_of_block(1), Some(0));
    assert_eq!(sol.first_page_of_block(2), Some(1));
    // Verify b2 stayed completely intact on page 1.
    let b2_pages: Vec<usize> = sol
        .pages
        .iter()
        .filter(|p| {
            sol.atoms[p.atom_start..p.atom_end]
                .iter()
                .any(|a| a.block_id == 2)
        })
        .map(|p| p.page_index)
        .collect();
    assert_eq!(b2_pages, vec![1]);
    // Verify oversized b3 relaxed cleanly without losing atoms.
    assert_eq!(sol.pages.last().map(|p| p.atom_end), Some(sol.atoms.len()));
    assert!(sol.total_pages >= 4);
}

#[test]
fn test_dp_heading_keep_with_table_and_repeated_header() {
    let solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 200.0,
        ..PaginationDpConfig::default()
    });

    let mut filler = PaginationBlock::paragraph(1, vec![20.0; 7]); // 140px -> leaves 60px
    filler.space_after_px = 0.0;

    let mut heading = PaginationBlock::heading(2, 2, vec![24.0]);
    heading.space_before_px = 0.0;
    heading.space_after_px = 0.0;
    heading.keep_heading_with_table = true;

    let mut table = PaginationBlock::table(3, 26.0, vec![25.0; 10], true);
    table.space_before_px = 0.0;
    table.space_after_px = 0.0;

    let sol = solver.solve(&[filler, heading, table]);

    assert_eq!(
        sol.first_page_of_block(2),
        Some(1),
        "heading must move with table"
    );
    assert_eq!(
        sol.first_page_of_block(3),
        Some(1),
        "table must begin on same page as heading"
    );
    assert!(
        sol.total_pages >= 3,
        "10-row table must spill onto continuation page"
    );
    assert!(
        (sol.pages[2].repeated_table_header_px - 26.0).abs() < 1e-3,
        "continuation page must reserve repeated table header height"
    );
}

#[test]
fn test_dp_footnote_citation_colocation_exact_height_reservation() {
    let solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 200.0,
        footnote_separator_height_px: 10.0,
        footnote_top_gap_px: 10.0,
        max_footnote_fraction: 0.70,
        ..PaginationDpConfig::default()
    });

    // 10 lines x 20px. Line 6 (cumulative 140px) cites a 60px footnote (+ 20px sep = 220px > 200px!).
    // DP must break BEFORE line 6 so line 6 + Footnote #1 stay co-located on page 1!
    let mut para = PaginationBlock::paragraph(1, vec![20.0; 10]);
    para.space_after_px = 0.0;
    para.orphan_lines = 0;
    para.widow_lines = 0;
    para = para
        .with_footnote(FootnoteRefSpec::new(1, 6, 60.0))
        .with_footnote(FootnoteRefSpec::new(2, 8, 30.0));

    let sol = solver.solve(&[para]);

    assert_eq!(sol.total_pages, 2);
    assert_eq!(sol.co_located_footnotes, 2);
    assert_eq!(sol.deferred_footnotes, 0);
    assert_eq!(sol.page_of_footnote(1), sol.page_of_footnote_citation(1));
    assert_eq!(sol.page_of_footnote(2), sol.page_of_footnote_citation(2));
    assert_eq!(sol.page_of_footnote(1), Some(1));
    assert_eq!(sol.page_of_footnote(2), Some(1));

    let p1 = &sol.pages[1];
    assert!((p1.footnote_height_px - 90.0).abs() < 1e-3);
    assert!((p1.separator_height_px - 20.0).abs() < 1e-3);
    assert!(p1.total_used_height_px <= 200.0 + 1e-3);
}

#[test]
fn test_dp_page_break_before_and_windowed_large_document() {
    // Part A: Explicit hard page_break_before.
    let solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 400.0,
        ..PaginationDpConfig::default()
    });
    let b1 = PaginationBlock::paragraph(1, vec![20.0; 2]);
    let mut b2 = PaginationBlock::paragraph(2, vec![20.0; 2]);
    b2.page_break_before = true;
    let sol_pb = solver.solve(&[b1, b2]);
    assert_eq!(sol_pb.total_pages, 2);
    assert_eq!(
        sol_pb.pages[0].break_reason,
        DpBreakReason::ExplicitPageBreak
    );
    assert_eq!(sol_pb.first_page_of_block(2), Some(1));

    // Part B: Windowed lookahead DP on a 120-atom document.
    let win_solver = PaginationDpSolver::with_config(PaginationDpConfig {
        page_height_px: 200.0,
        max_global_atoms: 64,
        lookahead_window_atoms: 48,
        ..PaginationDpConfig::default()
    });
    let blocks: Vec<PaginationBlock> = (0..30)
        .map(|i| {
            let mut p = PaginationBlock::paragraph(i + 1, vec![20.0; 4]);
            p.space_after_px = 0.0;
            p
        })
        .collect();
    let sol_win = win_solver.solve(&blocks);
    assert!(sol_win.used_windowed_solver);
    assert_eq!(sol_win.atoms.len(), 120);
    assert_eq!(sol_win.pages.first().map(|p| p.atom_start), Some(0));
    assert_eq!(sol_win.pages.last().map(|p| p.atom_end), Some(120));
    for pair in sol_win.pages.windows(2) {
        assert_eq!(
            pair[0].atom_end, pair[1].atom_start,
            "pages must partition atoms contiguously"
        );
    }
}

#[test]
fn test_dropcap_3line_rectangular_cap_height_alignment_and_clearance() {
    let engine = DropCapWrapEngine::new();
    let mut spec = DropCapSpec::rectangular("한", DropCapLineSpan::Lines3);
    spec.right_gap_px = 8.0;
    spec.bottom_gap_px = 0.0;
    spec.vertical_align = DropCapVerticalAlign::CapHeightToFirstAscender;

    let bands = LineBandSpec::uniform_series(40.0, 400.0, 0.0, 20.0, 0.80, 6);
    let sol = engine.solve_dropcap(&spec, &bands);

    assert_eq!(sol.placement.effective_span_lines, 3);
    assert!(!sol.placement.overflows_paragraph_lines);
    assert!(
        (sol.placement.cap_top_y_px - bands[0].ascender_top_y_px()).abs() < 1e-3,
        "cap-height top must align to line 0 ascender"
    );
    assert!(
        (sol.placement.baseline_y_px - bands[2].baseline_y_px()).abs() < 1e-3,
        "drop-cap baseline must align to 3rd line baseline"
    );
    assert_eq!(sol.affected_line_count, 3);
    assert!(
        !sol.has_stepped_contour,
        "rectangular drop-cap must have uniform stepped width"
    );

    for ex in &sol.line_exclusions[..3] {
        assert!(ex.is_narrowed);
        assert!((ex.available_start_x_px - (ex.contour_right_edge_px + 8.0)).abs() < 1e-3);
        assert!((ex.available_width_px - sol.line_exclusions[0].available_width_px).abs() < 1e-3);
    }
    for ex in &sol.line_exclusions[3..6] {
        assert!(!ex.is_narrowed);
        assert!((ex.available_width_px - 400.0).abs() < 1e-3);
    }
}

#[test]
fn test_dropcap_3line_glyph_silhouette_stepped_wrapping_and_inset() {
    let engine = DropCapWrapEngine::new();

    // Triangular 'A': narrower at top (line 0), widens progressively on lines 1 and 2.
    let spec_a = DropCapSpec::silhouette("A", DropCapLineSpan::Lines3, 6.0, 0.0);
    let sol_a = engine.solve_uniform_lines(&spec_a, 20.0, 420.0, 24.0, 0.80, 5);

    assert!(
        sol_a.has_stepped_contour,
        "'A' silhouette must produce stepped line widths"
    );
    assert_eq!(sol_a.affected_line_count, 3);
    let w0 = sol_a.line_exclusions[0].available_width_px;
    let w1 = sol_a.line_exclusions[1].available_width_px;
    let w2 = sol_a.line_exclusions[2].available_width_px;
    assert!(
        w0 > w1 + 2.0,
        "line 0 ({w0}) must have more room than line 1 ({w1}) for 'A'"
    );
    assert!(
        w1 > w2 + 2.0,
        "line 1 ({w1}) must have more room than line 2 ({w2}) for 'A'"
    );
    assert!((sol_a.line_exclusions[3].available_width_px - 420.0).abs() < 1e-3);

    // Positive polygon inset (4px) shrinks contour inward, freeing additional width on every line.
    let spec_a_inset = DropCapSpec::silhouette("A", DropCapLineSpan::Lines3, 6.0, 4.0);
    let sol_a_inset = engine.solve_uniform_lines(&spec_a_inset, 20.0, 420.0, 24.0, 0.80, 5);
    assert!(sol_a_inset.line_exclusions[1].available_width_px > w1 + 1.0);
    assert!(sol_a_inset.line_exclusions[2].available_width_px > w2 + 1.0);

    // Inverted triangular 'V': widest at top (line 0), narrows downward -> available width grows!
    let spec_v = DropCapSpec::silhouette("V", DropCapLineSpan::Lines3, 6.0, 0.0);
    let sol_v = engine.solve_uniform_lines(&spec_v, 20.0, 420.0, 24.0, 0.80, 5);
    assert!(sol_v.has_stepped_contour);
    assert!(
        sol_v.line_exclusions[0].available_width_px + 2.0
            < sol_v.line_exclusions[1].available_width_px
    );
    assert!(
        sol_v.line_exclusions[1].available_width_px + 2.0
            < sol_v.line_exclusions[2].available_width_px
    );
}

#[test]
fn test_dropcap_2line_4line_margin_and_short_para_spillover() {
    let engine = DropCapWrapEngine::new();

    // 2-line and 4-line rectangular spans.
    let mut s2 = DropCapSpec::rectangular("가", DropCapLineSpan::Lines2);
    s2.bottom_gap_px = 0.0;
    let sol2 = engine.solve_uniform_lines(&s2, 50.0, 400.0, 20.0, 0.80, 6);
    assert_eq!(sol2.affected_line_count, 2);

    let mut s4 = DropCapSpec::rectangular("가", DropCapLineSpan::Lines4);
    s4.bottom_gap_px = 0.0;
    let sol4 = engine.solve_uniform_lines(&s4, 50.0, 400.0, 20.0, 0.80, 6);
    assert_eq!(sol4.affected_line_count, 4);

    // InMargin mode hangs to the left of column edge and narrows zero body lines.
    let mut s_margin = DropCapSpec::rectangular("한", DropCapLineSpan::Lines3);
    s_margin.placement = DropCapPlacementMode::InMargin;
    let sol_margin = engine.solve_uniform_lines(&s_margin, 80.0, 400.0, 20.0, 0.80, 5);
    assert_eq!(sol_margin.affected_line_count, 0);
    assert!(
        sol_margin.placement.outer_box_rect.x + sol_margin.placement.outer_box_rect.width < 80.0
    );

    // Short 1-line paragraph carrying a 3-line drop-cap spills into the next paragraph.
    let mut s_spill = DropCapSpec::rectangular("한", DropCapLineSpan::Lines3);
    s_spill.bottom_gap_px = 0.0;
    let host_bands = LineBandSpec::uniform_series(50.0, 400.0, 0.0, 20.0, 0.80, 1);
    let sol_spill = engine.solve_dropcap(&s_spill, &host_bands);
    assert!(sol_spill.placement.overflows_paragraph_lines);
    assert!(sol_spill.spillover_height_px > 25.0);
    assert!(
        sol_spill
            .warnings
            .contains(&DropCapWarning::ParagraphShorterThanSpan)
    );

    let next_para_bands = LineBandSpec::uniform_series(50.0, 400.0, 20.0, 20.0, 0.80, 4);
    let spill_ex =
        engine.compute_spillover_exclusions(&sol_spill, &next_para_bands, 6.0, 0.0, 48.0, 8);
    assert!(
        spill_ex[0].is_narrowed,
        "line 0 of next paragraph must wrap around spillover drop-cap"
    );
    assert!(
        spill_ex[1].is_narrowed,
        "line 1 of next paragraph must wrap around spillover drop-cap"
    );
    assert!(
        !spill_ex[3].is_narrowed,
        "line 3 of next paragraph must return to full width"
    );
}

#[test]
fn test_incremental_relayout_early_convergence_100_page_doc() {
    let mut engine = IncrementalRelayoutEngine::new(IncrementalRelayoutConfig {
        page_height_px: 320.0, // exact 4 blocks x 80px per page
        content_width_px: 540.0,
        lookback_pages_for_keep: 1,
        enable_shift_detection: true,
        ..IncrementalRelayoutConfig::default()
    });

    let mut blocks = build_100_page_incremental_blocks(100, 4, 4, 20.0);
    let full_diff = engine.layout_full(&blocks);
    assert_eq!(full_diff.total_pages_after, 100);
    assert_eq!(engine.pages().len(), 100);

    // Edit block #41 (2nd block on page 10) without changing its total height (80px).
    blocks[41].recompute_hash(999_999);
    let inc_diff =
        engine.relayout_after_edits(&blocks, &[DocumentEditOp::ModifyBlock { block_idx: 41 }]);

    assert!(
        inc_diff.converged_early,
        "must converge immediately after page 10"
    );
    assert_eq!(inc_diff.total_pages_before, 100);
    assert_eq!(inc_diff.total_pages_after, 100);
    assert_eq!(inc_diff.repainted_pages, vec![10]);
    assert!(inc_diff.shifted_pages.is_empty());
    assert_eq!(inc_diff.unchanged_pages.len(), 99);
    assert!(
        inc_diff.pages_recomputed <= 3,
        "recomputed {} pages",
        inc_diff.pages_recomputed
    );
    assert!(inc_diff.early_stop_savings_ratio() >= 0.98);
    assert_eq!(
        inc_diff.cache_misses, 1,
        "only edited block #41 must be re-measured"
    );
    assert!(
        inc_diff.cache_hits >= 3,
        "neighboring blocks on page 10 must hit cache"
    );
}

#[test]
fn test_incremental_relayout_page_shift_convergence_100_page_doc() {
    let mut engine = IncrementalRelayoutEngine::new(IncrementalRelayoutConfig {
        page_height_px: 320.0,
        content_width_px: 540.0,
        lookback_pages_for_keep: 1,
        enable_shift_detection: true,
        ..IncrementalRelayoutConfig::default()
    });

    let mut blocks = build_100_page_incremental_blocks(100, 4, 4, 20.0);
    let _ = engine.layout_full(&blocks);

    // Insert 4 new 80px blocks (= +1 exact page) at block index 21 (page 5).
    for offset in 0..4usize {
        let new_id = 10_000 + offset as u64;
        let inserted =
            IncrementalBlockInput::paragraph(new_id, 0, vec![20.0; 4], 0.0, 0.0, new_id * 17);
        blocks.insert(21 + offset, inserted);
    }

    let diff = engine.relayout_after_edits(&blocks, &[DocumentEditOp::InsertBlock { at_idx: 21 }]);

    assert!(
        diff.converged_early,
        "must halt via shifted-boundary convergence"
    );
    assert_eq!(diff.total_pages_before, 100);
    assert_eq!(diff.total_pages_after, 101);
    assert!(
        diff.pages_recomputed <= 4,
        "must NOT repaint downstream 94 pages"
    );
    assert!(
        diff.shifted_pages.len() >= 90,
        "downstream tail pages must be shifted"
    );
    for &(old_p, new_p) in &diff.shifted_pages {
        assert_eq!(new_p, old_p + 1, "each shifted page must advance by +1");
    }
    assert_eq!(
        diff.unchanged_pages.len()
            + diff.repainted_pages.len()
            + diff.added_pages.len()
            + diff.shifted_pages.len(),
        diff.total_pages_after
    );
}

#[test]
fn test_flow_pro_engine_end_to_end_pipeline_and_model_bridge() {
    // Part A: Model Document bridge.
    let demo_doc = Document::sample_demo();
    let cfg = FlowProConfig::from_page_def(&demo_doc.sections[0].page_def);
    let bridged = blocks_from_model_document(&demo_doc, &cfg);
    assert!(!bridged.is_empty());

    let mut engine = FlowProEngine::new(cfg);
    let demo_res = engine.layout_document(&bridged);
    assert!(demo_res.telemetry.total_pages >= 1);
    assert!(demo_res.telemetry.total_regions >= 1);

    // Part B: Continuous 1 -> 3 -> 2 asymmetric page with stepped drop-cap and footnote.
    let cont_cfg =
        FlowProConfig::a4_default().with_page_and_margins(700.0, 1000.0, 50.0, 50.0, 50.0, 50.0);
    let mut cont_engine = FlowProEngine::new(cont_cfg);

    let mut header_block = FlowBlock::heading(1, 0, 1, vec![24.0; 2])
        .with_section_zone(ColumnZoneSpec::single_column(
            0,
            SectionBreakKind::Continuous,
            600.0,
        ))
        .with_text("Multi-Region Editorial Feature");
    header_block.space_before_px = 0.0;
    header_block.space_after_px = 10.0;

    let mut col3_zone =
        ColumnZoneSpec::equal_columns(1, SectionBreakKind::Continuous, 3, 600.0, 15.0);
    col3_zone.bottom_spacing_px = 10.0;
    let col3_block = FlowBlock::paragraph(2, 1, vec![20.0; 9])
        .with_section_zone(col3_zone)
        .with_drop_cap(DropCapSpec::silhouette(
            "A",
            DropCapLineSpan::Lines3,
            6.0,
            0.0,
        ))
        .with_footnote(FootnoteRefSpec::new(1, 2, 32.0))
        .with_text("A rich three-column balanced zone with stepped silhouette drop-cap");

    let col2_zone = ColumnZoneSpec::asymmetric_columns(
        2,
        SectionBreakKind::Continuous,
        vec![200.0, 380.0],
        vec![20.0],
    );
    let col2_block = FlowBlock::paragraph(3, 2, vec![20.0; 6])
        .with_section_zone(col2_zone)
        .with_text("Asymmetric two-column closing sidebar and summary");

    let cont_res = cont_engine.layout_document(&[header_block, col3_block, col2_block]);
    assert_eq!(cont_res.pages.len(), 1);
    assert_eq!(cont_res.pages[0].distinct_zone_count(), 3);
    assert_eq!(cont_res.telemetry.same_page_section_transitions, 2);
    assert_eq!(cont_res.telemetry.dropcaps_resolved, 1);
    assert_eq!(cont_res.telemetry.stepped_dropcaps, 1);
    assert!(cont_res.telemetry.co_located_footnotes >= 1);

    // Part C: Multi-page DP layout followed by O(1)-page incremental relayout via FlowProEngine.
    let dp_cfg =
        FlowProConfig::a4_default().with_page_and_margins(640.0, 420.0, 50.0, 50.0, 50.0, 50.0);
    let mut dp_engine = FlowProEngine::new(dp_cfg);
    let mut doc_blocks: Vec<FlowBlock> = (0..120)
        .map(|i| {
            let mut b = FlowBlock::paragraph(i + 1, 0, vec![20.0; 4]);
            b.space_after_px = 0.0;
            b.text_preview = format!("Paragraph {i}");
            b
        })
        .collect();
    let initial = dp_engine.layout_dp(&doc_blocks);
    assert_eq!(initial.pages.len(), 30);

    doc_blocks[25].content_revision += 1;
    doc_blocks[25].text_preview = "Edited paragraph 25".to_string();
    let inc = dp_engine.relayout_incremental(
        &doc_blocks,
        &[DocumentEditOp::ModifyBlock { block_idx: 25 }],
    );
    assert!(inc.diff.converged_early);
    assert_eq!(inc.pages.len(), 30);
    assert_eq!(inc.diff.repainted_pages.len(), 1);
    assert!(inc.diff.unchanged_pages.len() >= 28);
    assert!(dp_engine.cache_hit_rate() > 0.0);
}

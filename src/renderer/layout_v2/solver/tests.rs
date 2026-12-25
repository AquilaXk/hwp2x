//! Comprehensive tests for Wave 16 `layout_v2::solver` (Knuth-Plass, vertical justification &
//! multi-column balancing, section transitions, and incremental checkpoint + tile-mask pagination).

use super::balance::{
    ColumnBalanceConfig, ColumnBalanceItem, VerticalJustifyBlock, VerticalJustifyConfig,
    balance_columns, justify_facing_pages, justify_vertical_column,
};
use super::inc_paginate::{
    BlockVisualRect, DocumentEditSpan, PageDirtyReason, PageLayoutSnapshot, diff_page_snapshots,
    plan_incremental_repagination, repaginate_incremental,
};
use super::knuth_plass::{
    FitnessClass, KnuthPlassConfig, KpItem, KpPassUsed, LineSpan, LineWidthProfile,
    break_lines_greedy, items_from_hyphenated_words, items_from_word_widths, solve_knuth_plass,
};
use super::transitions::{
    HeaderFooterSlotContent, HeaderFooterSlotPolicy, PageNumberingPolicy, PageOrientation,
    ParityBasis, SectionBreakKind, SectionHeaderFooterSpec, SectionTransitionMachine,
    SectionTransitionSpec, TransitionBreakOutcome, resolve_header_footer_chain,
};
use crate::model::{FootnotePlacement, NumberFormat, PageBinding, PageHidingFlags};
use crate::paint::tiles::TileGrid;
use crate::paint::tree::{LayerNode, PaintPlane, SceneLayerTree};
use crate::paint::{PaintBrush, PaintColor, PaintCommand};
use crate::renderer::layout_v2::checkpoint::{PageCheckpoint, StructuralCursor};
use crate::units::{HwpUnit, Margins, RectPx};

// ============================================================================
// 1. Knuth-Plass Optimal Total-Fit Line Breaking Tests
// ============================================================================

#[test]
fn kp_strictly_beats_greedy_total_demerits() {
    // Classic trap for greedy breaking:
    // Line width = 100, space = (6, stretch=3, shrink=2).
    // Greedy packs words [30, 30, 30] on line 1 (total = 102 -> shrinks to 100, r = -0.5, tight),
    // leaving [42, 46] -> only [42] fits on line 2 (total = 42, zero stretch? wait: let's give
    // line 2 two words [22, 22] = 50 -> needs +50 stretch over 3 -> r = 16.67, HUGE badness!),
    // followed by [54, 38] on line 3.
    // Knuth-Plass moves one word from line 1 onto line 2 so all lines stay near Normal fitness!
    let words = [30.0, 28.0, 32.0, 24.0, 24.0, 48.0, 42.0];
    let items = items_from_word_widths(&words, 6.0, 3.0, 2.0);
    let widths = LineWidthProfile::Uniform(100.0);
    let cfg = KnuthPlassConfig {
        pretolerance: 0.0, // go directly to primary tolerance so both explore full space
        tolerance: 5.0,
        ..KnuthPlassConfig::default()
    };

    let kp = solve_knuth_plass(&items, &widths, &cfg);
    let greedy = break_lines_greedy(&items, &widths, &cfg);

    assert!(!kp.lines.is_empty());
    assert!(!greedy.lines.is_empty());
    assert!(
        kp.total_demerits < greedy.total_demerits,
        "Expected Knuth-Plass total_demerits ({}) < greedy total_demerits ({})",
        kp.total_demerits,
        greedy.total_demerits
    );
    // Verify Knuth-Plass avoided overfull lines completely.
    assert!(kp.lines.iter().all(|l| !l.is_overfull));
}

#[test]
fn kp_fitness_classes_and_delta_demerits() {
    assert_eq!(FitnessClass::from_ratio(-0.8), FitnessClass::Tight);
    assert_eq!(FitnessClass::from_ratio(-0.5), FitnessClass::Normal);
    assert_eq!(FitnessClass::from_ratio(0.0), FitnessClass::Normal);
    assert_eq!(FitnessClass::from_ratio(0.5), FitnessClass::Normal);
    assert_eq!(FitnessClass::from_ratio(0.75), FitnessClass::Loose);
    assert_eq!(FitnessClass::from_ratio(1.5), FitnessClass::VeryLoose);

    assert_eq!(FitnessClass::Tight.delta(FitnessClass::VeryLoose), 3);
    assert_eq!(FitnessClass::Tight.delta(FitnessClass::Loose), 2);
    assert_eq!(FitnessClass::Normal.delta(FitnessClass::Loose), 1);

    // Build a paragraph where a tight line followed by a very loose line would incur
    // `fitness_demerits = 50_000`, verifying KP chooses smoother adjacent fitness classes.
    let words = [34.0, 34.0, 26.0, 24.0, 24.0, 46.0, 30.0];
    let items = items_from_word_widths(&words, 6.0, 4.0, 3.0);
    let widths = LineWidthProfile::Uniform(100.0);
    let cfg = KnuthPlassConfig {
        pretolerance: 0.0,
        tolerance: 4.0,
        fitness_demerits: 50_000.0,
        ..KnuthPlassConfig::default()
    };

    let kp = solve_knuth_plass(&items, &widths, &cfg);
    for pair in kp.lines.windows(2) {
        assert!(
            pair[0].fitness.delta(pair[1].fitness) <= 1,
            "Adjacent lines should not jump by >1 fitness class: {:?} -> {:?}",
            pair[0].fitness,
            pair[1].fitness
        );
    }
}

#[test]
fn kp_consecutive_flagged_hyphen_demerits_avoided() {
    // Two long hyphenatable words where breaking BOTH with hyphens would trigger
    // `double_hyphen_demerits = 20_000`, whereas breaking on an inter-word space avoids it.
    let words: [&[f64]; 5] = [
        &[38.0],
        &[32.0, 32.0], // hyphenatable
        &[30.0],
        &[32.0, 32.0], // hyphenatable
        &[40.0],
    ];
    let items = items_from_hyphenated_words(&words, 6.0, 8.0, 2.0, 4.0, 50.0);
    let widths = LineWidthProfile::Uniform(90.0);
    let cfg = KnuthPlassConfig {
        pretolerance: 0.0,
        tolerance: 5.0,
        double_hyphen_demerits: 20_000.0,
        ..KnuthPlassConfig::default()
    };

    let kp = solve_knuth_plass(&items, &widths, &cfg);
    assert!(!kp.lines.is_empty());
    let has_consecutive_hyphens = kp.lines.windows(2).any(|w| w[0].flagged && w[1].flagged);
    assert!(
        !has_consecutive_hyphens,
        "KP should avoid consecutive flagged hyphens when double_hyphen_demerits is high: {:?}",
        kp.lines
    );
}

#[test]
fn kp_looseness_adjusts_line_count() {
    // 18 uniform elastic words that naturally fit in 4 lines (5+5+5+3); looseness +1 stretches to
    // 5 lines (4+4+4+4+2), and looseness -1 tightens to 3 lines (6+6+6, min width 6*20+5*3 = 135).
    let words = vec![20.0; 18];
    let items = items_from_word_widths(&words, 6.0, 6.0, 3.0);
    let widths = LineWidthProfile::Uniform(136.0);

    let base_cfg = KnuthPlassConfig {
        pretolerance: 0.0,
        tolerance: 6.0,
        looseness: 0,
        ..KnuthPlassConfig::default()
    };
    let opt = solve_knuth_plass(&items, &widths, &base_cfg);

    let looser_cfg = KnuthPlassConfig {
        looseness: 1,
        ..base_cfg.clone()
    };
    let looser = solve_knuth_plass(&items, &widths, &looser_cfg);

    let tighter_cfg = KnuthPlassConfig {
        looseness: -1,
        ..base_cfg
    };
    let tighter = solve_knuth_plass(&items, &widths, &tighter_cfg);

    assert_eq!(looser.lines.len(), opt.lines.len() + 1);
    assert_eq!(tighter.lines.len(), opt.lines.len() - 1);
}

#[test]
fn kp_variable_line_widths_float_wrap() {
    // Left-floated image narrows lines 0 and 1 to x=140, width=140; lines 2+ expand to x=0, width=280.
    let words = [30.0; 16];
    let items = items_from_word_widths(&words, 6.0, 5.0, 2.0);
    let widths = LineWidthProfile::FloatWrap(vec![
        LineSpan::new(140.0, 140.0),
        LineSpan::new(140.0, 140.0),
        LineSpan::new(0.0, 280.0),
    ]);
    let cfg = KnuthPlassConfig {
        pretolerance: 0.0,
        tolerance: 4.0,
        ..KnuthPlassConfig::default()
    };

    let kp = solve_knuth_plass(&items, &widths, &cfg);
    assert!(kp.lines.len() >= 3);
    assert!((kp.lines[0].span.left_x - 140.0).abs() < 1e-6);
    assert!((kp.lines[0].span.width - 140.0).abs() < 1e-6);
    assert!((kp.lines[1].span.left_x - 140.0).abs() < 1e-6);
    assert!((kp.lines[2].span.left_x - 0.0).abs() < 1e-6);
    assert!((kp.lines[2].span.width - 280.0).abs() < 1e-6);

    // Every line fits its corridor width without overflowing.
    for line in &kp.lines {
        assert!(!line.is_overfull);
        assert!(line.natural_width <= line.span.width + 10.0);
    }
    // Full-width line 2 should hold significantly more natural content than narrow line 0.
    assert!(kp.lines[2].natural_width > kp.lines[0].natural_width);
}

#[test]
fn kp_emergency_stretch_and_overfull_fallback_never_fail() {
    // Case A: Rigid tiny glue stretch forces emergency stretch pass.
    let rigid_words = [45.0, 45.0, 45.0, 45.0];
    let rigid_items = items_from_word_widths(&rigid_words, 5.0, 0.5, 0.5);
    let widths = LineWidthProfile::Uniform(120.0);
    let cfg = KnuthPlassConfig {
        pretolerance: 1.0,
        tolerance: 1.5,
        emergency_stretch: 60.0,
        ..KnuthPlassConfig::default()
    };
    let sol_a = solve_knuth_plass(&rigid_items, &widths, &cfg);
    assert_eq!(sol_a.pass_used, KpPassUsed::EmergencyStretch);
    assert!(!sol_a.lines.is_empty());
    assert!(sol_a.lines.iter().all(|l| !l.is_overfull));

    // Case B: Unbreakable box (300px) wider than line width (120px) triggers OverfullFallback
    // gracefully without panic and still breaks the rest of the paragraph cleanly!
    let mut items_b = vec![
        KpItem::box_item(40.0),
        KpItem::glue(6.0, 4.0, 2.0),
        KpItem::box_item(300.0), // unbreakable oversized token
        KpItem::glue(6.0, 4.0, 2.0),
        KpItem::box_item(50.0),
        KpItem::finishing_glue(),
        KpItem::forced_break(),
    ];
    let sol_b = solve_knuth_plass(&items_b, &widths, &cfg);
    assert_eq!(sol_b.pass_used, KpPassUsed::OverfullFallback);
    assert!(sol_b.lines.len() >= 2);
    assert!(sol_b.lines.iter().any(|l| l.is_overfull));
    assert_eq!(sol_b.lines.last().unwrap().break_item, items_b.len() - 1);

    // Empty stream returns empty cleanly.
    items_b.clear();
    let sol_empty = solve_knuth_plass(&items_b, &widths, &cfg);
    assert!(sol_empty.lines.is_empty());
}

#[test]
fn kp_active_node_pruning_scales_on_long_paragraph() {
    let words: Vec<f64> = (0..180).map(|i| 18.0 + ((i * 17) % 37) as f64).collect();
    let items = items_from_word_widths(&words, 6.0, 3.0, 2.0);
    let widths = LineWidthProfile::Uniform(320.0);
    let cfg = KnuthPlassConfig::default();

    let kp = solve_knuth_plass(&items, &widths, &cfg);
    let greedy = break_lines_greedy(&items, &widths, &cfg);

    assert!(
        kp.nodes_pruned > 0,
        "Active node pruning should engage on long paragraphs"
    );
    assert!(
        kp.total_demerits <= greedy.total_demerits,
        "KP ({}) must never be worse than greedy ({})",
        kp.total_demerits,
        greedy.total_demerits
    );
}

// ============================================================================
// 2. Vertical Justification & Multi-Column Balancing Tests
// ============================================================================

#[test]
fn vertical_justify_feathers_gaps_then_leading_within_tolerance() {
    // 4 blocks: heading + 3 body paragraphs.
    // Natural height:
    //   block 0 (heading, 1 line @ 24, sa=6): 24 + 6 = 30
    //   block 1 (body, 4 lines @ 18 = 72, sb=4, sa=8): 4 + 72 + 8 = 84
    //   block 2 (body, 4 lines @ 18 = 72, sb=4, sa=8): 4 + 72 + 8 = 84
    //   block 3 (body, 4 lines @ 18 = 72, sb=4, sa=0 at end): 4 + 72 = 76
    // Total natural = 30 + 84 + 84 + 76 = 274px.
    // Target = 310px -> slack = 36px.
    // Stretchable inter-para gaps: gap(1->2) and gap(2->3) (NOT gap(0->1) because block 0 is heading!).
    // With max_para_gap_stretch_px = 10 -> Pass 1 adds 20px (10 each to gaps 1->2 and 2->3).
    // Remaining 16px distributed by Pass 2 across 9 stretchable line intervals (3 per body block) = 1.777px/line.
    let blocks = vec![
        VerticalJustifyBlock {
            id: 0,
            line_heights: vec![24.0],
            space_before_px: 12.0, // collapses at column top!
            space_after_px: 6.0,
            is_heading: true,
            allow_leading_stretch: false,
            keep_with_next: true,
        },
        VerticalJustifyBlock {
            id: 1,
            line_heights: vec![18.0; 4],
            space_before_px: 4.0,
            space_after_px: 8.0,
            is_heading: false,
            allow_leading_stretch: true,
            keep_with_next: false,
        },
        VerticalJustifyBlock {
            id: 2,
            line_heights: vec![18.0; 4],
            space_before_px: 4.0,
            space_after_px: 8.0,
            is_heading: false,
            allow_leading_stretch: true,
            keep_with_next: false,
        },
        VerticalJustifyBlock {
            id: 3,
            line_heights: vec![18.0; 4],
            space_before_px: 4.0,
            space_after_px: 8.0,
            is_heading: false,
            allow_leading_stretch: true,
            keep_with_next: false,
        },
    ];

    let cfg = VerticalJustifyConfig {
        target_height_px: 310.0,
        tolerance_px: 0.25,
        min_fill_ratio: 0.65,
        max_para_gap_stretch_px: 10.0,
        max_leading_stretch_px: 4.0,
        ..VerticalJustifyConfig::default()
    };

    let res = justify_vertical_column(&blocks, &cfg);
    assert!(res.feathered);
    assert!(res.converged_within_tolerance);
    assert!((res.final_height_px - 310.0).abs() <= 0.25);
    assert!((res.para_gap_added_px - 20.0).abs() < 1e-3);
    assert!((res.leading_added_px - 16.0).abs() < 1e-3);
    // Heading gap to block 1 must remain strictly unstretched (`6.0` + `4.0`).
    assert!((res.blocks[0].adjusted_space_after_px - 6.0).abs() < 1e-6);
    assert!((res.blocks[1].adjusted_space_before_px - 4.0).abs() < 1e-6);
    // Heading leading must remain 0.0.
    assert!((res.blocks[0].extra_leading_per_line_px).abs() < 1e-6);
}

#[test]
fn vertical_justify_skips_sparse_page_below_min_fill_ratio() {
    let blocks = vec![VerticalJustifyBlock {
        id: 0,
        line_heights: vec![20.0; 5],
        space_before_px: 0.0,
        space_after_px: 0.0,
        is_heading: false,
        allow_leading_stretch: true,
        keep_with_next: false,
    }];
    let cfg = VerticalJustifyConfig {
        target_height_px: 400.0, // 100/400 = 0.25 < 0.65 min_fill_ratio
        min_fill_ratio: 0.65,
        ..VerticalJustifyConfig::default()
    };
    let res = justify_vertical_column(&blocks, &cfg);
    assert!(!res.feathered);
    assert!((res.final_height_px - 100.0).abs() < 1e-6);
}

#[test]
fn facing_page_justify_harmonizes_verso_and_recto_baselines() {
    // Verso has 3 paragraphs totaling 340px (max stretch = 340 + 2*12 + 9*2 = 382px).
    // Recto has 3 paragraphs totaling 355px (max stretch = 355 + 2*12 + 9*2 = 397px).
    // Target = 400px -> verso caps out at 382px while recto could reach 397px.
    // Facing-page justification harmonizes BOTH to 382px (or grid-snapped 378px with grid=18px)!
    let mk_blocks = |line_h: f64| {
        vec![
            VerticalJustifyBlock {
                id: 0,
                line_heights: vec![line_h; 4],
                space_before_px: 0.0,
                space_after_px: 10.0,
                is_heading: false,
                allow_leading_stretch: true,
                keep_with_next: false,
            },
            VerticalJustifyBlock {
                id: 1,
                line_heights: vec![line_h; 4],
                space_before_px: 0.0,
                space_after_px: 10.0,
                is_heading: false,
                allow_leading_stretch: true,
                keep_with_next: false,
            },
            VerticalJustifyBlock {
                id: 2,
                line_heights: vec![line_h; 4],
                space_before_px: 0.0,
                space_after_px: 0.0,
                is_heading: false,
                allow_leading_stretch: true,
                keep_with_next: false,
            },
        ]
    };
    let verso_blocks = mk_blocks(26.6667); // ~340px
    let recto_blocks = mk_blocks(27.9167); // ~355px

    let cfg = VerticalJustifyConfig {
        target_height_px: 400.0,
        tolerance_px: 0.5,
        min_fill_ratio: 0.65,
        max_para_gap_stretch_px: 12.0,
        max_leading_stretch_px: 2.0,
        baseline_grid_px: Some(18.0),
        facing_spread_tolerance_px: 1.0,
        ..VerticalJustifyConfig::default()
    };

    let res = justify_facing_pages(&verso_blocks, &recto_blocks, &cfg);
    assert!(res.aligned_within_tolerance);
    assert!(
        res.spread_bottom_delta_px <= 1.0,
        "Spread bottom delta should be <= 1px, got {}",
        res.spread_bottom_delta_px
    );
    // Harmonized target should snap cleanly to a multiple of 18px.
    assert!((res.harmonized_target_px % 18.0).abs() < 1e-4);
}

#[test]
fn column_balance_minimizes_imbalance_across_2_3_4_columns() {
    // 6 identical items of 40px + 8px space_before (collapses at top of each column!).
    let items: Vec<ColumnBalanceItem> = (0..6)
        .map(|i| ColumnBalanceItem {
            id: i,
            height_px: 40.0,
            space_before_px: 8.0,
            space_after_px: 0.0,
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        })
        .collect();

    // 2 columns: 3 items each -> 40 + 8 + 40 + 8 + 40 = 136px each -> 0 imbalance!
    let res2 = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 300.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert_eq!(res2.columns.len(), 2);
    assert_eq!(res2.columns[0].item_indices, vec![0, 1, 2]);
    assert_eq!(res2.columns[1].item_indices, vec![3, 4, 5]);
    assert!((res2.columns[0].total_height_px - 136.0).abs() < 1e-6);
    assert!((res2.height_imbalance_px).abs() < 1e-6);

    // 3 columns: 2 items each -> 40 + 8 + 40 = 88px each -> 0 imbalance!
    let res3 = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 3,
            max_column_height_px: 300.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert_eq!(res3.columns[0].item_indices, vec![0, 1]);
    assert_eq!(res3.columns[1].item_indices, vec![2, 3]);
    assert_eq!(res3.columns[2].item_indices, vec![4, 5]);
    assert!((res3.columns[0].total_height_px - 88.0).abs() < 1e-6);
    assert!((res3.height_imbalance_px).abs() < 1e-6);

    // 4 columns with 8 items of 25px -> 2 each -> 0 imbalance.
    let items8: Vec<ColumnBalanceItem> =
        (0..8).map(|i| ColumnBalanceItem::simple(i, 25.0)).collect();
    let res4 = balance_columns(
        &items8,
        &ColumnBalanceConfig {
            column_count: 4,
            max_column_height_px: 200.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert!((res4.height_imbalance_px).abs() < 1e-6);
    assert!(res4.columns.iter().all(|c| c.item_indices.len() == 2));
}

#[test]
fn column_balance_honors_keep_with_next_and_relaxes_oversized_chain() {
    // Items: [60, 40 (keep_with_next), 40, 60].
    // Without keep_with_next, 2-col optimum is [60+40=100, 40+60=100].
    // With keep_with_next on item 1, items 1 and 2 MUST stay in the same column!
    let items = vec![
        ColumnBalanceItem::simple(0, 60.0),
        ColumnBalanceItem {
            keep_with_next: true,
            ..ColumnBalanceItem::simple(1, 40.0)
        },
        ColumnBalanceItem::simple(2, 40.0),
        ColumnBalanceItem::simple(3, 60.0),
    ];
    let res = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 300.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert!(!res.keep_chain_relaxed);
    let col_of_1 = res
        .columns
        .iter()
        .position(|c| c.item_indices.contains(&1))
        .unwrap();
    let col_of_2 = res
        .columns
        .iter()
        .position(|c| c.item_indices.contains(&2))
        .unwrap();
    assert_eq!(
        col_of_1, col_of_2,
        "keep_with_next must keep items 1 and 2 in the same column"
    );

    // Oversized keep chain (> max_column_height_px = 100) must relax safely and make progress!
    let huge_chain: Vec<ColumnBalanceItem> = (0..4)
        .map(|i| ColumnBalanceItem {
            keep_with_next: i < 3,
            ..ColumnBalanceItem::simple(i, 45.0)
        })
        .collect();
    let relaxed = balance_columns(
        &huge_chain,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 100.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert!(relaxed.keep_chain_relaxed);
    assert!(relaxed.overflow_item_indices.is_empty());
    assert!(relaxed.max_column_height_used_px <= 100.0 + 1e-6);
}

#[test]
fn column_balance_footnotes_each_merged_and_rightmost() {
    // 4 body items of 30px each; item 0 carries a 40px footnote, separator = 10px (total fn = 50px).
    let items = vec![
        ColumnBalanceItem {
            footnote_height_px: 40.0,
            ..ColumnBalanceItem::simple(0, 30.0)
        },
        ColumnBalanceItem::simple(1, 30.0),
        ColumnBalanceItem::simple(2, 30.0),
        ColumnBalanceItem::simple(3, 30.0),
    ];

    // 1. EachColumn: col 0 carries the 50px footnote -> optimum puts [0] (30+50=80) in col 0
    //    and [1, 2, 3] (90) in col 1 (max=90) vs [0,1] (110) and [2,3] (60)!
    let res_each = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 200.0,
            footnote_placement: FootnotePlacement::EachColumn,
            footnote_separator_height_px: 10.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert_eq!(res_each.columns[0].item_indices, vec![0]);
    assert_eq!(res_each.columns[1].item_indices, vec![1, 2, 3]);
    assert!((res_each.columns[0].footnote_height_px - 50.0).abs() < 1e-6);
    assert!((res_each.columns[0].total_height_px - 80.0).abs() < 1e-6);
    assert!((res_each.columns[1].total_height_px - 90.0).abs() < 1e-6);

    // 2. MergedColumn: 50px merged footnote reduces effective_max_height_px from 200 -> 150,
    //    body balances cleanly [0, 1] (60) and [2, 3] (60)!
    let res_merged = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 200.0,
            footnote_placement: FootnotePlacement::MergedColumn,
            footnote_separator_height_px: 10.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert!((res_merged.merged_footnote_height_px - 50.0).abs() < 1e-6);
    assert!((res_merged.effective_max_height_px - 150.0).abs() < 1e-6);
    assert_eq!(res_merged.columns[0].item_indices, vec![0, 1]);
    assert_eq!(res_merged.columns[1].item_indices, vec![2, 3]);
    assert!((res_merged.height_imbalance_px).abs() < 1e-6);

    // 3. RightMostColumn: 50px footnote goes to col 1 -> optimum shifts body leftward:
    //    col 0 gets [0, 1, 2] (90px body) and col 1 gets [3] (30px body + 50px fn = 80px total)!
    let res_right = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 200.0,
            footnote_placement: FootnotePlacement::RightMostColumn,
            footnote_separator_height_px: 10.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert_eq!(res_right.columns[0].item_indices, vec![0, 1, 2]);
    assert_eq!(res_right.columns[1].item_indices, vec![3]);
    assert!((res_right.columns[1].footnote_height_px - 50.0).abs() < 1e-6);
    assert!((res_right.columns[0].total_height_px - 90.0).abs() < 1e-6);
    assert!((res_right.columns[1].total_height_px - 80.0).abs() < 1e-6);
}

#[test]
fn column_balance_overflow_spills_excess_items() {
    let items: Vec<ColumnBalanceItem> =
        (0..6).map(|i| ColumnBalanceItem::simple(i, 60.0)).collect();
    // 2 columns x 130px max => at most 2 items per column (120px), so 4 items fit and [4, 5] overflow.
    let res = balance_columns(
        &items,
        &ColumnBalanceConfig {
            column_count: 2,
            max_column_height_px: 130.0,
            ..ColumnBalanceConfig::default()
        },
    );
    assert_eq!(res.columns[0].item_indices, vec![0, 1]);
    assert_eq!(res.columns[1].item_indices, vec![2, 3]);
    assert_eq!(res.overflow_item_indices, vec![4, 5]);
}

// ============================================================================
// 3. Section Transition State Machine Tests
// ============================================================================

#[test]
fn transitions_odd_and_even_page_breaks_with_blank_filler_insertion() {
    let mut sm = SectionTransitionMachine::new(ParityBasis::PhysicalSheet);

    // Sec 0: starts on physical page 0 (sheet #1, odd), occupies 1 page total.
    let s0 = sm.begin_section(&SectionTransitionSpec::new(0, SectionBreakKind::NextPage));
    assert_eq!(s0.start_physical_page_index, 0);
    assert_eq!(s0.start_logical_page_number, 1);
    assert!(s0.blank_filler_page.is_none());

    // Sec 1: OddPage break after sheet #1 -> next would be sheet #2 (even), so blank filler
    // inserted at physical index 1 (sheet #2), Sec 1 starts at physical index 2 (sheet #3, odd)!
    let s1 = sm.begin_section(&SectionTransitionSpec::new(1, SectionBreakKind::OddPage));
    assert_eq!(
        s1.break_outcome,
        TransitionBreakOutcome::StartedNewPageWithBlankFiller
    );
    let blank1 = s1
        .blank_filler_page
        .expect("OddPage after odd sheet must insert blank filler");
    assert_eq!(blank1.physical_page_index, 1);
    assert_eq!(blank1.logical_page_number, 2);
    assert!(blank1.suppress_furniture);
    assert_eq!(s1.start_physical_page_index, 2);
    assert_eq!(s1.start_logical_page_number, 3);

    // Sec 1 spans 2 pages total (indices 2 and 3 -> ends on sheet #4, even).
    sm.advance_pages_in_section(1);

    // Sec 2: OddPage break after sheet #4 (even) -> next is sheet #5 (odd) -> NO blank filler!
    let s2 = sm.begin_section(&SectionTransitionSpec::new(2, SectionBreakKind::OddPage));
    assert_eq!(
        s2.break_outcome,
        TransitionBreakOutcome::StartedNewPage {
            promoted_from_continuous: false
        }
    );
    assert!(s2.blank_filler_page.is_none());
    assert_eq!(s2.start_physical_page_index, 4);
    assert_eq!(s2.start_logical_page_number, 5);

    // Sec 2 spans 2 pages (indices 4, 5 -> ends on sheet #6, even).
    sm.advance_pages_in_section(1);

    // Sec 3: EvenPage break after sheet #6 (even) -> next would be sheet #7 (odd) -> insert blank
    // filler at physical index 6 (sheet #7), Sec 3 starts at physical index 7 (sheet #8, even)!
    let s3 = sm.begin_section(&SectionTransitionSpec::new(3, SectionBreakKind::EvenPage));
    assert_eq!(
        s3.break_outcome,
        TransitionBreakOutcome::StartedNewPageWithBlankFiller
    );
    let blank3 = s3
        .blank_filler_page
        .expect("EvenPage after even sheet must insert blank filler");
    assert_eq!(blank3.physical_page_index, 6);
    assert_eq!(s3.start_physical_page_index, 7);
    assert_eq!(sm.total_blank_pages_inserted(), 2);
}

#[test]
fn transitions_continuous_inline_vs_portrait_landscape_promotion() {
    let mut sm = SectionTransitionMachine::default();

    // Sec 0: Portrait A4.
    let s0_spec = SectionTransitionSpec::new(0, SectionBreakKind::NextPage);
    let s0 = sm.begin_section(&s0_spec);
    assert_eq!(s0.new_orientation, PageOrientation::Portrait);
    assert!(s0.metrics.height_px > s0.metrics.width_px);

    // Sec 1: Continuous with identical Portrait A4 -> stays on page 0!
    let s1_spec = SectionTransitionSpec::new(1, SectionBreakKind::Continuous);
    let s1 = sm.begin_section(&s1_spec);
    assert_eq!(
        s1.break_outcome,
        TransitionBreakOutcome::StayedOnCurrentPage
    );
    assert_eq!(s1.start_physical_page_index, 0);
    assert!(!s1.orientation_changed);

    // Sec 2: Continuous requesting Landscape A4 -> MUST promote to new page 1 & swap dimensions!
    let mut s2_spec = SectionTransitionSpec::new(2, SectionBreakKind::Continuous);
    s2_spec.page_def.landscape = true;
    let s2 = sm.begin_section(&s2_spec);
    assert_eq!(
        s2.break_outcome,
        TransitionBreakOutcome::StartedNewPage {
            promoted_from_continuous: true
        }
    );
    assert_eq!(s2.start_physical_page_index, 1);
    assert!(s2.orientation_changed);
    assert_eq!(s2.previous_orientation, Some(PageOrientation::Portrait));
    assert_eq!(s2.new_orientation, PageOrientation::Landscape);
    assert!(s2.metrics.width_px > s2.metrics.height_px);
    assert!((s2.metrics.width_px - s0.metrics.height_px).abs() < 1e-6);
    assert!((s2.metrics.height_px - s0.metrics.width_px).abs() < 1e-6);

    // Sec 3: NextPage switching back to Portrait -> orientation_changed == true!
    let s3_spec = SectionTransitionSpec::new(3, SectionBreakKind::NextPage);
    let s3 = sm.begin_section(&s3_spec);
    assert!(s3.orientation_changed);
    assert_eq!(s3.previous_orientation, Some(PageOrientation::Landscape));
    assert_eq!(s3.new_orientation, PageOrientation::Portrait);
    assert_eq!(s3.start_physical_page_index, 2);
}

#[test]
fn transitions_duplex_mirror_margins_on_even_vs_odd_pages() {
    let mut sm = SectionTransitionMachine::default();
    let mut s0_spec = SectionTransitionSpec::new(0, SectionBreakKind::NextPage);
    s0_spec.binding = PageBinding::DuplexSided;
    s0_spec.page_def.margins = Margins {
        left: HwpUnit::from_mm(35.0),
        right: HwpUnit::from_mm(15.0),
        top: HwpUnit::from_mm(20.0),
        bottom: HwpUnit::from_mm(20.0),
    };
    s0_spec.page_def.gutter = HwpUnit::from_mm(10.0);

    // Page 0 (sheet #1, odd/recto): left = 35mm, gutter on left -> content_x = 45mm.
    let s0 = sm.begin_section(&s0_spec);
    assert!(s0.metrics.margin_left_px > s0.metrics.margin_right_px);
    assert!(
        (s0.metrics.content_rect.x - (s0.metrics.margin_left_px + s0.metrics.gutter_px)).abs()
            < 1e-6
    );

    // Page 1 (sheet #2, even/verso): mirrored! left = 15mm, right = 35mm, gutter on right -> content_x = 15mm.
    let mut s1_spec = s0_spec.clone();
    s1_spec.section_idx = 1;
    let s1 = sm.begin_section(&s1_spec);
    assert_eq!(s1.start_physical_page_index, 1);
    assert!(s1.metrics.margin_left_px < s1.metrics.margin_right_px);
    assert!((s1.metrics.content_rect.x - s1.metrics.margin_left_px).abs() < 1e-6);
}

#[test]
fn transitions_header_footer_link_to_previous_inheritance_chain() {
    let h_odd_0 = HeaderFooterSlotContent::new(1, "Chapter 1 Odd", 24.0, 0x1111);
    let h_even_0 = HeaderFooterSlotContent::new(2, "Book Title Even", 24.0, 0x2222);
    let h_first_0 = HeaderFooterSlotContent::new(3, "Title Page Header", 30.0, 0x3333);
    let f_0 = HeaderFooterSlotContent::new(4, "Default Footer", 18.0, 0x4444);
    let h_odd_2 = HeaderFooterSlotContent::new(5, "Chapter 2 Odd", 24.0, 0x5555);

    let mut s0 = SectionTransitionSpec::new(0, SectionBreakKind::NextPage);
    s0.header_footer = SectionHeaderFooterSpec::all_linked()
        .with_odd_even_headers(
            HeaderFooterSlotPolicy::Override(h_odd_0.clone()),
            HeaderFooterSlotPolicy::Override(h_even_0.clone()),
        )
        .with_first_page_header(HeaderFooterSlotPolicy::Override(h_first_0.clone()))
        .with_default_footer(f_0.clone());

    // Section 1 links ALL slots to Section 0.
    let mut s1 = SectionTransitionSpec::new(1, SectionBreakKind::NextPage);
    s1.header_footer = SectionHeaderFooterSpec {
        different_first_page: true,
        different_odd_even: true,
        ..SectionHeaderFooterSpec::all_linked()
    };

    // Section 2 overrides odd header and explicitly suppresses default footer, keeps even linked.
    let mut s2 = SectionTransitionSpec::new(2, SectionBreakKind::NextPage);
    s2.header_footer = SectionHeaderFooterSpec {
        different_first_page: false,
        different_odd_even: true,
        header_odd: HeaderFooterSlotPolicy::Override(h_odd_2.clone()),
        footer_odd: HeaderFooterSlotPolicy::Suppress,
        ..SectionHeaderFooterSpec::all_linked()
    };

    // Section 3 links everything to Section 2 (which transitively pulls even header from Sec 0!).
    let mut s3 = SectionTransitionSpec::new(3, SectionBreakKind::NextPage);
    s3.header_footer = SectionHeaderFooterSpec {
        different_first_page: false,
        different_odd_even: true,
        ..SectionHeaderFooterSpec::all_linked()
    };

    // Section 4 hides headers via PageHidingFlags even though linked.
    let mut s4 = SectionTransitionSpec::new(4, SectionBreakKind::NextPage);
    s4.header_footer = SectionHeaderFooterSpec {
        different_odd_even: true,
        ..SectionHeaderFooterSpec::all_linked()
    };
    s4.page_hiding = PageHidingFlags {
        hide_header: true,
        ..PageHidingFlags::default()
    };

    let chain = resolve_header_footer_chain(&[s0, s1, s2, s3, s4]);
    assert_eq!(chain.len(), 5);

    // Sec 1 inherited everything from Sec 0.
    assert!(chain[1].header_odd.inherited);
    assert_eq!(chain[1].header_odd.source_section_idx, Some(0));
    assert_eq!(chain[1].header_odd.content.as_ref(), Some(&h_odd_0));
    assert_eq!(
        chain[1]
            .active_header_for_page(0, 1)
            .unwrap()
            .content
            .as_ref(),
        Some(&h_first_0)
    );
    assert_eq!(
        chain[1]
            .active_header_for_page(1, 2)
            .unwrap()
            .content
            .as_ref(),
        Some(&h_even_0)
    );

    // Sec 3 inherits odd header from Sec 2, even header transitively from Sec 0, footer suppressed by Sec 2!
    assert!(chain[3].header_odd.inherited);
    assert_eq!(chain[3].header_odd.source_section_idx, Some(2));
    assert_eq!(chain[3].header_odd.content.as_ref(), Some(&h_odd_2));

    assert!(chain[3].header_even.inherited);
    assert_eq!(chain[3].header_even.source_section_idx, Some(0));
    assert_eq!(chain[3].header_even.content.as_ref(), Some(&h_even_0));

    assert!(chain[3].footer_odd.content.is_none());
    assert_eq!(chain[3].footer_odd.source_section_idx, Some(2));
    assert!(chain[3].active_footer_for_page(0, 5).is_none());

    // Sec 4 suppresses header via PageHidingFlags.
    assert!(chain[4].active_header_for_page(0, 7).is_none());
}

#[test]
fn transitions_page_number_reset_and_format_switches() {
    let mut sm = SectionTransitionMachine::default();

    // Sec 0: Front matter LowerRoman starting at 1 ("i", "ii").
    let mut s0 = SectionTransitionSpec::new(0, SectionBreakKind::NextPage);
    s0.numbering = PageNumberingPolicy::restart(1, NumberFormat::LowerRoman);
    let o0 = sm.begin_section(&s0);
    assert_eq!(o0.start_logical_page_number, 1);
    assert_eq!(o0.formatted_start_page_number, "i");
    sm.advance_pages_in_section(1); // page ii

    // Sec 1: Main body restarts at 1 with Arabic Digit ("1", "2", "3").
    let mut s1 = SectionTransitionSpec::new(1, SectionBreakKind::NextPage);
    s1.numbering = PageNumberingPolicy::restart(1, NumberFormat::Digit);
    let o1 = sm.begin_section(&s1);
    assert!(o1.numbering_reset);
    assert!(o1.number_format_changed);
    assert_eq!(o1.start_physical_page_index, 2);
    assert_eq!(o1.start_logical_page_number, 1);
    assert_eq!(o1.formatted_start_page_number, "1");
    sm.advance_pages_in_section(2); // pages 2, 3

    // Sec 2: Appendix restarts at 1 with UpperAlpha + prefix "App-" ("App-A").
    let mut s2 = SectionTransitionSpec::new(2, SectionBreakKind::NextPage);
    s2.numbering = PageNumberingPolicy {
        restart_at: Some(1),
        format: NumberFormat::UpperAlpha,
        prefix: "App-".to_string(),
        suffix: String::new(),
        user_char: None,
    };
    let o2 = sm.begin_section(&s2);
    assert!(o2.numbering_reset);
    assert!(o2.number_format_changed);
    assert_eq!(o2.start_physical_page_index, 5);
    assert_eq!(o2.formatted_start_page_number, "App-A");
}

// ============================================================================
// 4. Incremental Diff-Based Re-Pagination + TileMask Bridge Tests
// ============================================================================

fn make_checkpoint(page_idx: usize, section_idx: usize, para_idx: usize) -> PageCheckpoint {
    let mut cp = PageCheckpoint {
        page_index: page_idx,
        cursor: StructuralCursor::new(section_idx, para_idx, 0),
        ..PageCheckpoint::default()
    };
    cp.furniture.page_number = (page_idx + 1) as u32;
    cp.furniture.page_in_section = page_idx;
    cp.recompute_fingerprint();
    cp
}

fn make_synthetic_50_page_doc() -> Vec<PageLayoutSnapshot> {
    // 50 pages (794 x 1123 px A4 @ 96 DPI -> 4 cols x 5 rows = 20 tiles per page).
    // Each page holds 4 paragraphs (para_idx = p*4 .. p*4+4) stacked vertically.
    (0..50)
        .map(|p| {
            let entry = make_checkpoint(p, 0, p * 4);
            let exit = make_checkpoint(p + 1, 0, (p + 1) * 4);
            let block_rects = (0..4)
                .map(|k| BlockVisualRect {
                    section_idx: 0,
                    para_idx: p * 4 + k,
                    line_start: 0,
                    line_end: 1,
                    rect_css: RectPx {
                        x: 60.0,
                        y: 60.0 + (k as f64) * 260.0,
                        width: 180.0,
                        height: 40.0,
                    },
                    content_hash: 0xAA00_0000 + (p * 4 + k) as u64,
                })
                .collect();
            PageLayoutSnapshot {
                page_index: p,
                entry_checkpoint: entry,
                exit_checkpoint: exit,
                width_px: 794.0,
                height_px: 1123.0,
                scale: 1.0,
                has_total_page_field: p == 0,
                tile_grid: None,
                block_rects,
            }
        })
        .collect()
}

#[test]
fn inc_paginate_early_termination_on_50_page_document_minimal_tiles() {
    let old_pages = make_synthetic_50_page_doc();
    // Edit ONLY paragraph 40 (the very first block on page 10, sitting solely inside tile (0, 0)!).
    let edits = [DocumentEditSpan::single_paragraph(0, 40)];

    let mut callback_pages_called = Vec::new();
    let res = repaginate_incremental(&old_pages, &edits, |page_idx, _entry_cp| {
        callback_pages_called.push(page_idx);
        let mut pg = old_pages[page_idx].clone();
        if page_idx == 10 {
            // Mutate content hash of para 40 ONLY; exit checkpoint stays identical to page 11's entry!
            pg.block_rects[0].content_hash ^= 0xDEAD_BEEF;
        }
        Some(pg)
    });

    // O(1) incremental re-layout: ONLY page 10 laid out, prefix 0..10 and suffix 11..50 reused!
    assert_eq!(callback_pages_called, vec![10]);
    assert!(res.stats.early_terminated);
    assert_eq!(res.stats.start_page_idx, 10);
    assert_eq!(res.stats.pages_reused_prefix, 10);
    assert_eq!(res.stats.pages_relayout, 1);
    assert_eq!(res.stats.pages_reused_suffix, 39);
    assert_eq!(res.stats.converged_at_page_idx, Some(11));
    assert_eq!(res.changed_page_range, Some(10..11));
    assert_eq!(res.removed_page_range, None);
    assert_eq!(res.new_pages.len(), 50);

    // Minimal dirty tiles: ONLY tile (0, 0) on page 10 is dirty (out of 20 tiles on the page)!
    assert_eq!(res.page_tile_diffs.len(), 1);
    let diff = &res.page_tile_diffs[0];
    assert_eq!(diff.page_index, 10);
    assert!(!diff.full_invalidation);
    assert_eq!(diff.tile_coords, vec![(0, 0)]);
    assert_eq!(diff.dirty_tile_count(), 1);
    assert_eq!(diff.dirty_rects_css.len(), 1);
    assert!((diff.dirty_rects_css[0].width - 256.0).abs() < 1e-6);
}

#[test]
fn inc_paginate_spillover_across_two_pages_then_converges() {
    let old_pages = make_synthetic_50_page_doc();
    let edits = [DocumentEditSpan::single_paragraph(0, 20)]; // page 5

    let res = repaginate_incremental(&old_pages, &edits, |page_idx, _entry_cp| {
        let mut pg = old_pages[page_idx].clone();
        if page_idx == 5 {
            // Para 20 grows and pushes para 23 onto page 6 -> exit cursor changes!
            pg.block_rects[0].content_hash ^= 1;
            pg.block_rects.pop();
            pg.exit_checkpoint = make_checkpoint(6, 0, 23);
        } else if page_idx == 6 {
            // Page 6 absorbs para 23 while shrinking slightly so exit STILL converges at para 28!
            pg.entry_checkpoint = make_checkpoint(6, 0, 23);
            pg.block_rects[0].rect_css.y += 10.0;
            // Exit matches old_pages[7].entry_checkpoint (para 28)!
        }
        Some(pg)
    });

    assert!(res.stats.early_terminated);
    assert_eq!(res.stats.pages_reused_prefix, 5);
    assert_eq!(res.stats.pages_relayout, 2);
    assert_eq!(res.stats.pages_reused_suffix, 43);
    assert_eq!(res.stats.converged_at_page_idx, Some(7));
    assert_eq!(res.changed_page_range, Some(5..7));
    assert_eq!(res.page_tile_diffs.len(), 2);
}

#[test]
fn inc_paginate_delegates_to_real_tile_grid_from_scene_tree() {
    let build_tree = |rect0_color: PaintColor| {
        let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);
        let cmds = vec![
            // Inside tile (0, 0)
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 20.0,
                    y: 20.0,
                    width: 80.0,
                    height: 40.0,
                },
                brush: PaintBrush::Solid(rect0_color),
            },
            // Inside tile (2, 3) — unchanged!
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 560.0,
                    y: 800.0,
                    width: 100.0,
                    height: 50.0,
                },
                brush: PaintBrush::Solid(PaintColor::BLACK),
            },
        ];
        tree.push_node(PaintPlane::FlowContent, LayerNode::Leaf { commands: cmds });
        tree
    };

    let old_tree = build_tree(PaintColor::BLACK);
    let new_tree = build_tree(PaintColor::rgba(220, 40, 40, 255));

    let mut old_pages = make_synthetic_50_page_doc();
    old_pages[3].tile_grid = Some(TileGrid::from_scene_tree(&old_tree, 96.0));

    let edits = [DocumentEditSpan::single_paragraph(0, 12)];
    let res = repaginate_incremental(&old_pages, &edits, |page_idx, _| {
        let mut pg = old_pages[page_idx].clone();
        if page_idx == 3 {
            pg.tile_grid = Some(TileGrid::from_scene_tree(&new_tree, 96.0));
        }
        Some(pg)
    });

    assert!(res.stats.early_terminated);
    assert_eq!(res.changed_page_range, Some(3..4));
    assert_eq!(res.page_tile_diffs.len(), 1);
    let diff = &res.page_tile_diffs[0];
    assert_eq!(diff.tile_coords, vec![(0, 0)]);
    assert!(!diff.mask.is_dirty(2, 3));
}

#[test]
fn inc_paginate_keep_chain_step_back_and_total_page_field_invalidation() {
    let old_pages = make_synthetic_50_page_doc();

    // Plan with `affects_keep_chain == true` on page 10 must step back to page 9!
    let plan = plan_incremental_repagination(
        &old_pages,
        &[DocumentEditSpan::single_paragraph_with_keep(0, 40)],
    );
    assert_eq!(plan.dirty_start_page, 9);

    // Edit at last page appends 1 new page (50 -> 51): page 0 (`has_total_page_field == true`)
    // MUST automatically be invalidated with `TotalPageFieldUpdated`!
    let edits = [DocumentEditSpan::single_paragraph(0, 198)];
    let res = repaginate_incremental(&old_pages, &edits, |page_idx, _| {
        if page_idx == 49 {
            let mut pg = old_pages[49].clone();
            pg.block_rects[0].content_hash ^= 0x55;
            Some(pg)
        } else if page_idx == 50 {
            let mut extra = old_pages[49].clone();
            extra.page_index = 50;
            extra.entry_checkpoint = make_checkpoint(50, 0, 200);
            extra.exit_checkpoint = make_checkpoint(51, 0, 204);
            Some(extra)
        } else {
            None
        }
    });

    assert_eq!(res.new_pages.len(), 51);
    assert!(
        res.page_tile_diffs
            .iter()
            .any(|d| { d.page_index == 0 && d.reason == PageDirtyReason::TotalPageFieldUpdated })
    );
    assert!(
        res.page_tile_diffs
            .iter()
            .any(|d| { d.page_index == 50 && d.reason == PageDirtyReason::PageInserted })
    );
}

#[test]
fn inc_paginate_document_shrink_and_direct_snapshot_diff() {
    let old_pages = make_synthetic_50_page_doc();
    let mut new_pages = old_pages[..48].to_vec();
    new_pages[47].block_rects[3].content_hash ^= 0x99;

    let res = diff_page_snapshots(&old_pages, &new_pages);
    assert_eq!(res.changed_page_range, Some(47..48));
    assert_eq!(res.removed_page_range, Some(48..50));
    assert_eq!(res.stats.pages_reused_prefix, 47);
    assert_eq!(res.page_tile_diffs.len(), 1);
    assert_eq!(res.page_tile_diffs[0].page_index, 47);
    assert!(res.page_tile_diffs[0].dirty_tile_count() < 20);
}

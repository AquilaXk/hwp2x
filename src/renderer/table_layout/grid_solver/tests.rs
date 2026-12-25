//! Comprehensive unit tests for Wave 20 `renderer::table_layout::grid_solver`
//! covering constrained active-set column optimization, exact-sum HWPUNIT rounding,
//! all 6 tiers of border-collapse precedence, 4-way differing-width corner geometry,
//! diagonal clipping, 90°/270°/Vertical/Skewed rotated cells, and WCAG 2.1 / PDF-UA
//! Korean & English accessible table linearizations & exports.

use super::*;
use crate::model::fills::{CenterLineKind, DiagonalShape, DiagonalSpec, RichBorderEdge};
use crate::paint::commands::PaintCommand;
use crate::renderer::table_layout::grid::CellPadding;
use crate::units::{ColorRef, HwpUnit, RectPx};

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

// ─────────────────────────────────────────────────────────────────────────────
// 1–5. Constrained Column-Width Optimizer & Exact-Sum HWPUNIT Rounding
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_01_overlapping_multi_span_active_set_qp() {
    // 4 Auto columns in a 400px container with 3 overlapping span constraints:
    // - Span A: cols [0..2) min >= 220px
    // - Span B: cols [1..3) min >= 210px
    // - Span C: cols [0..3) min >= 310px
    let tracks = vec![ColTrackSpec::Auto; 4];
    let intrinsics = vec![
        ColumnIntrinsicBounds::new(40.0, 90.0),
        ColumnIntrinsicBounds::new(40.0, 90.0),
        ColumnIntrinsicBounds::new(40.0, 90.0),
        ColumnIntrinsicBounds::new(40.0, 90.0),
    ];
    let spans = vec![
        SpanWidthConstraint::new(10, 0, 2, 220.0, 230.0),
        SpanWidthConstraint::new(11, 1, 2, 210.0, 220.0),
        SpanWidthConstraint::new(12, 0, 3, 310.0, 320.0),
    ];
    let input = ColumnSolveInput {
        tracks,
        intrinsics,
        spans,
        config: ConstrainedColConfig {
            container_width_px: 400.0,
            fit_exact_container: true,
            ..ConstrainedColConfig::default()
        },
    };

    let res = solve_constrained_columns(&input);
    assert_eq!(res.col_widths_px.len(), 4);
    assert!(
        approx_eq(res.total_width_px, 400.0, 1e-3),
        "total width should match 400.0px, got {}",
        res.total_width_px
    );
    assert!(
        res.col_widths_px[0] + res.col_widths_px[1] >= 220.0 - 1e-3,
        "span [0..2) violated: {}",
        res.col_widths_px[0] + res.col_widths_px[1]
    );
    assert!(
        res.col_widths_px[1] + res.col_widths_px[2] >= 210.0 - 1e-3,
        "span [1..3) violated: {}",
        res.col_widths_px[1] + res.col_widths_px[2]
    );
    assert!(
        res.col_widths_px[0] + res.col_widths_px[1] + res.col_widths_px[2] >= 310.0 - 1e-3,
        "span [0..3) violated"
    );
    assert!(
        res.col_widths_px[3] >= 40.0 - 1e-3,
        "col 3 should respect min_content 40px, got {}",
        res.col_widths_px[3]
    );
    assert!(res.kkt.primal_feasibility_err < 1e-3);
    assert!(res.hwp_widths.exact_sum_preserved);
    assert!(res.span_reports.iter().all(|s| s.violated_by_px < 1e-3));
}

#[test]
fn test_02_mixed_tracks_css_hancom_slack_distribution() {
    // Mixed tracks covering all 7 ColTrackSpec variants in a 600px container.
    let tracks = vec![
        ColTrackSpec::Fixed(80.0),
        ColTrackSpec::Percent(20.0), // 120px
        ColTrackSpec::MinContent,    // 40px
        ColTrackSpec::MaxContent,    // 90px
        ColTrackSpec::MinMax(50.0, 70.0),
        ColTrackSpec::Fr(1.0),
        ColTrackSpec::Fr(2.0),
    ];
    let intrinsics = vec![
        ColumnIntrinsicBounds::new(30.0, 80.0),
        ColumnIntrinsicBounds::new(40.0, 100.0),
        ColumnIntrinsicBounds::new(40.0, 120.0),
        ColumnIntrinsicBounds::new(30.0, 90.0),
        ColumnIntrinsicBounds::new(30.0, 65.0),
        ColumnIntrinsicBounds::new(20.0, 60.0),
        ColumnIntrinsicBounds::new(20.0, 60.0),
    ];
    let input = ColumnSolveInput {
        tracks,
        intrinsics,
        spans: Vec::new(),
        config: ConstrainedColConfig {
            container_width_px: 600.0,
            slack_policy: SlackDistributionPolicy::HybridCssHancom,
            fit_exact_container: true,
            ..ConstrainedColConfig::default()
        },
    };

    let res = solve_constrained_columns(&input);
    assert!(approx_eq(res.total_width_px, 600.0, 1e-3));
    assert!(approx_eq(res.col_widths_px[0], 80.0, 2.0));
    assert!(approx_eq(res.col_widths_px[1], 120.0, 2.0));
    assert!(approx_eq(res.col_widths_px[2], 40.0, 1.0));
    assert!(
        res.col_widths_px[4] >= 50.0 - 1e-3 && res.col_widths_px[4] <= 70.0 + 1e-3,
        "MinMax(50, 70) violated: {}",
        res.col_widths_px[4]
    );
    // Fr(2.0) must receive approximately 2x the width of Fr(1.0).
    let ratio = res.col_widths_px[6] / res.col_widths_px[5];
    assert!(
        approx_eq(ratio, 2.0, 0.05),
        "expected Fr(2)/Fr(1) ~= 2.0, got {ratio} ({} vs {})",
        res.col_widths_px[6],
        res.col_widths_px[5]
    );
    assert!(res.hwp_widths.exact_sum_preserved);
}

#[test]
fn test_03_percent_overflow_and_zero_width_collapse_guards() {
    // Percentages sum to 140% + an Auto column -> Auto column must NOT collapse to 0!
    let tracks = vec![
        ColTrackSpec::Percent(80.0),
        ColTrackSpec::Percent(60.0),
        ColTrackSpec::Auto,
    ];
    let intrinsics = vec![
        ColumnIntrinsicBounds::new(10.0, 200.0),
        ColumnIntrinsicBounds::new(10.0, 200.0),
        ColumnIntrinsicBounds::new(0.0, 50.0),
    ];
    let input = ColumnSolveInput {
        tracks,
        intrinsics,
        spans: Vec::new(),
        config: ConstrainedColConfig {
            container_width_px: 300.0,
            min_col_width_px: 16.0,
            zero_width_guard: ZeroWidthGuardPolicy::ProportionalRescue,
            percent_overflow_policy: PercentOverflowPolicy::ClampLeftToRight,
            fit_exact_container: true,
            ..ConstrainedColConfig::default()
        },
    };

    let res = solve_constrained_columns(&input);
    assert!(approx_eq(res.total_width_px, 300.0, 1e-3));
    assert!(
        res.col_widths_px[2] >= 16.0 - 1e-3,
        "zero-width collapse guard failed for col 2: {}",
        res.col_widths_px[2]
    );
    assert!(res.rescued_columns.contains(&2));

    // PreserveExplicitZero allows explicit Fixed(0.0) to remain zero while rescuing Auto.
    let mut preserve_input =
        ColumnSolveInput::from_tracks(vec![ColTrackSpec::Fixed(0.0), ColTrackSpec::Auto], 200.0);
    preserve_input.config.zero_width_guard = ZeroWidthGuardPolicy::PreserveExplicitZero;
    preserve_input.config.min_col_width_px = 12.0;
    let res2 = solve_constrained_columns(&preserve_input);
    assert!(res2.col_widths_px[0] <= 1e-3);
    assert!(approx_eq(res2.col_widths_px[1], 200.0, 1e-2));
}

#[test]
fn test_04_exact_hwpunit_largest_remainder_sum_preservation() {
    // Test multiple prime column counts (3, 7, 11) against standard A4 width (59,528 HWPUNIT)
    // and awkward non-divisible widths (10,000 and 42,111 HWPUNIT).
    for &(ncols, total_hwp) in &[(3usize, 10_000i32), (7, 59_528), (11, 42_111)] {
        let total_px = HwpUnit::new(total_hwp).to_px();
        let equal_px = total_px / (ncols as f64);
        let widths = vec![equal_px; ncols];

        let rounded = round_widths_to_hwp_units(
            &widths,
            0.0,
            total_px,
            RoundingStrategy::LargestRemainder,
            &[],
            false,
        );
        assert!(rounded.exact_sum_preserved);
        let sum_hwp: i32 = rounded.col_widths_hwp.iter().map(|u| u.raw()).sum();
        assert_eq!(
            sum_hwp, total_hwp,
            "Largest-Remainder sum mismatch for {ncols} cols into {total_hwp} HWPUNIT"
        );
        assert_eq!(rounded.total_table_width_hwp.raw(), total_hwp);
        assert!(
            rounded.max_single_col_rounding_err_hwp < 1.0,
            "single-column rounding error must stay < 1 HWPUNIT, got {}",
            rounded.max_single_col_rounding_err_hwp
        );
    }
}

#[test]
fn test_05_exact_hwpunit_bresenham_and_span_min_repair() {
    // 7 equal columns in 59,528 HWPUNIT using Bresenham cumulative error diffusion:
    // cumulative X-offset drift must stay <= 0.51 HWPUNIT and total sum must be EXACT!
    let total_hwp = 59_528_i32;
    let total_px = HwpUnit::new(total_hwp).to_px();
    let widths = vec![total_px / 7.0; 7];
    let rounded = round_widths_to_hwp_units(
        &widths,
        0.0,
        total_px,
        RoundingStrategy::BresenhamErrorDiffusion,
        &[],
        false,
    );
    let sum_hwp: i32 = rounded.col_widths_hwp.iter().map(|u| u.raw()).sum();
    assert_eq!(sum_hwp, total_hwp);
    assert!(rounded.exact_sum_preserved);
    assert!(
        rounded.max_cumulative_drift_hwp <= 0.55,
        "Bresenham cumulative drift exceeded 0.55 HWPUNIT: {}",
        rounded.max_cumulative_drift_hwp
    );

    // Verify post-rounding span-minimum repair preserves exact total width!
    // Three columns of 100.4 / 100.4 / 100.2 HWPUNIT = 301 HWPUNIT total, with span [0..2) needing >= 201 HWPUNIT.
    let px_widths = vec![100.4 / 75.0, 100.4 / 75.0, 100.2 / 75.0];
    let spans = vec![SpanWidthConstraint::new(
        1,
        0,
        2,
        201.0 / 75.0,
        201.0 / 75.0,
    )];
    let repaired = round_widths_to_hwp_units(
        &px_widths,
        0.0,
        301.0 / 75.0,
        RoundingStrategy::LargestRemainder,
        &spans,
        true,
    );
    let sum_repaired: i32 = repaired.col_widths_hwp.iter().map(|u| u.raw()).sum();
    assert_eq!(sum_repaired, 301);
    assert!(repaired.col_widths_hwp[0].raw() + repaired.col_widths_hwp[1].raw() >= 201);
    assert!(repaired.exact_sum_preserved);
}

// ─────────────────────────────────────────────────────────────────────────────
// 6–13. Border-Collapse 6-Tier Conflict Matrix, 4-Way Corners & Diagonal Clipping
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_06_border_conflict_tier1_hidden_suppresses_all() {
    let candidates = vec![
        BorderCandidate::cell(
            CollapseBorderStyle::Double,
            HwpUnit::from_pt(4.0),
            ColorRef::rgb(200, 0, 0),
            0,
            0,
            EdgeSide::Right,
            0,
        ),
        BorderCandidate {
            style: CollapseBorderStyle::Hidden,
            width_hwp: HwpUnit::ZERO,
            color: ColorRef::BLACK,
            origin: BorderOriginLevel::Table,
            reading_order: ReadingOrderKey::new(0, 1, 0),
            side: EdgeSide::Left,
            cell_index: None,
        },
    ];

    let resolved =
        resolve_border_conflict(&candidates, ConflictPrecedenceMode::StrictSixTier, false);
    assert_eq!(resolved.style, CollapseBorderStyle::Hidden);
    assert_eq!(resolved.winning_tier, WinningTier::HiddenSuppression);
    assert!(resolved.is_hidden);
    assert!(!resolved.is_visible());
}

#[test]
fn test_07_border_conflict_tier2_visible_beats_none_and_zero_width() {
    let candidates = vec![
        BorderCandidate::cell(
            CollapseBorderStyle::None,
            HwpUnit::from_pt(3.0),
            ColorRef::BLACK,
            0,
            0,
            EdgeSide::Right,
            0,
        ),
        BorderCandidate::cell(
            CollapseBorderStyle::Solid,
            HwpUnit::ZERO,
            ColorRef::BLACK,
            0,
            0,
            EdgeSide::Right,
            0,
        ),
        BorderCandidate::cell(
            CollapseBorderStyle::Inset,
            HwpUnit::from_pt(0.5),
            ColorRef::rgb(10, 20, 30),
            0,
            1,
            EdgeSide::Left,
            1,
        ),
    ];

    let resolved =
        resolve_border_conflict(&candidates, ConflictPrecedenceMode::StrictSixTier, false);
    assert_eq!(resolved.style, CollapseBorderStyle::Inset);
    assert_eq!(resolved.winning_tier, WinningTier::VisibleOverNone);
    assert!(resolved.is_visible());
    assert_eq!(resolved.color, ColorRef::rgb(10, 20, 30));
}

#[test]
fn test_08_border_conflict_tier3_strict_style_priority_chain() {
    // Full strict style chain:
    // Double > Solid > Dashed > Dotted > Ridge > Outset > Groove > Inset
    let chain = [
        CollapseBorderStyle::Double,
        CollapseBorderStyle::Solid,
        CollapseBorderStyle::Dashed,
        CollapseBorderStyle::Dotted,
        CollapseBorderStyle::Ridge,
        CollapseBorderStyle::Outset,
        CollapseBorderStyle::Groove,
        CollapseBorderStyle::Inset,
    ];

    for pair in chain.windows(2) {
        let stronger = pair[0];
        let weaker = pair[1];
        // Even if weaker style is thicker, StrictSixTier lets StylePriority win!
        let cands = vec![
            BorderCandidate::cell(
                weaker,
                HwpUnit::from_pt(3.0),
                ColorRef::rgb(255, 0, 0),
                0,
                0,
                EdgeSide::Right,
                0,
            ),
            BorderCandidate::cell(
                stronger,
                HwpUnit::from_pt(1.0),
                ColorRef::rgb(0, 0, 255),
                0,
                1,
                EdgeSide::Left,
                1,
            ),
        ];
        let res = resolve_border_conflict(&cands, ConflictPrecedenceMode::StrictSixTier, false);
        assert_eq!(
            res.style, stronger,
            "expected {stronger:?} to beat {weaker:?} in StrictSixTier"
        );
        assert_eq!(res.winning_tier, WinningTier::StylePriority);

        // Under Css21WidthFirst, the thicker weaker style wins on Width!
        let res_css =
            resolve_border_conflict(&cands, ConflictPrecedenceMode::Css21WidthFirst, false);
        assert_eq!(res_css.style, weaker);
        assert_eq!(res_css.winning_tier, WinningTier::Width);
    }
}

#[test]
fn test_09_border_conflict_tier4_width_and_tier5_element_origin() {
    // Tier 4: Equal style (Solid), wider border wins.
    let width_cands = vec![
        BorderCandidate::cell(
            CollapseBorderStyle::Solid,
            HwpUnit::from_pt(1.0),
            ColorRef::BLACK,
            0,
            0,
            EdgeSide::Bottom,
            0,
        ),
        BorderCandidate::cell(
            CollapseBorderStyle::Solid,
            HwpUnit::from_pt(2.5),
            ColorRef::rgb(0, 128, 0),
            1,
            0,
            EdgeSide::Top,
            1,
        ),
    ];
    let res_w = resolve_border_conflict(&width_cands, ConflictPrecedenceMode::StrictSixTier, false);
    assert_eq!(res_w.width_hwp, HwpUnit::from_pt(2.5));
    assert_eq!(res_w.winning_tier, WinningTier::Width);

    // Tier 5: Full origin hierarchy Cell > Row > RowGroup > Column > ColumnGroup > Table.
    let origins = [
        BorderOriginLevel::Cell,
        BorderOriginLevel::Row,
        BorderOriginLevel::RowGroup,
        BorderOriginLevel::Column,
        BorderOriginLevel::ColumnGroup,
        BorderOriginLevel::Table,
    ];
    for pair in origins.windows(2) {
        let higher = pair[0];
        let lower = pair[1];
        let cands = vec![
            BorderCandidate {
                style: CollapseBorderStyle::Solid,
                width_hwp: HwpUnit::from_pt(1.0),
                color: ColorRef::rgb(100, 100, 100),
                origin: lower,
                reading_order: ReadingOrderKey::new(0, 0, 0),
                side: EdgeSide::Top,
                cell_index: None,
            },
            BorderCandidate {
                style: CollapseBorderStyle::Solid,
                width_hwp: HwpUnit::from_pt(1.0),
                color: ColorRef::rgb(10, 10, 200),
                origin: higher,
                reading_order: ReadingOrderKey::new(2, 2, 1),
                side: EdgeSide::Top,
                cell_index: Some(5),
            },
        ];
        let res = resolve_border_conflict(&cands, ConflictPrecedenceMode::StrictSixTier, false);
        assert_eq!(
            res.winning_origin, higher,
            "expected {higher:?} to beat {lower:?}"
        );
        assert_eq!(res.winning_tier, WinningTier::ElementOrigin);
    }
}

#[test]
fn test_10_border_conflict_tier6_reading_order_ltr_vs_rtl() {
    let left_cell = BorderCandidate::cell(
        CollapseBorderStyle::Solid,
        HwpUnit::from_pt(1.0),
        ColorRef::rgb(220, 0, 0),
        0,
        0,
        EdgeSide::Right,
        0,
    );
    let right_cell = BorderCandidate::cell(
        CollapseBorderStyle::Solid,
        HwpUnit::from_pt(1.0),
        ColorRef::rgb(0, 0, 220),
        0,
        1,
        EdgeSide::Left,
        1,
    );

    // LTR: col 0 precedes col 1 -> red left_cell wins.
    let res_ltr = resolve_border_conflict(
        &[right_cell, left_cell],
        ConflictPrecedenceMode::StrictSixTier,
        false,
    );
    assert_eq!(res_ltr.color, ColorRef::rgb(220, 0, 0));
    assert_eq!(res_ltr.winning_tier, WinningTier::ReadingOrder);

    // RTL: col 1 precedes col 0 -> blue right_cell wins!
    let res_rtl = resolve_border_conflict(
        &[left_cell, right_cell],
        ConflictPrecedenceMode::StrictSixTier,
        true,
    );
    assert_eq!(res_rtl.color, ColorRef::rgb(0, 0, 220));
    assert_eq!(res_rtl.winning_tier, WinningTier::ReadingOrder);
}

#[test]
fn test_11_border_collapse_matrix_merged_spans_suppress_internal_edges() {
    let solid = FourSideBorderSpec::uniform(
        CollapseBorderStyle::Solid,
        HwpUnit::from_pt(1.0),
        ColorRef::BLACK,
    );
    // 2x2 table where (0, 0) spans 2 columns (`col_span = 2`), so internal vertical edge v[0][1] is suppressed!
    let input = BorderCollapseInput {
        row_count: 2,
        col_count: 2,
        col_lines_x: vec![0.0, 100.0, 200.0],
        row_lines_y: vec![0.0, 30.0, 60.0],
        cells: vec![
            BorderCellSpec {
                cell_index: 0,
                row: 0,
                col: 0,
                row_span: 1,
                col_span: 2,
                borders: solid,
                diagonal: None,
            },
            BorderCellSpec {
                cell_index: 1,
                row: 1,
                col: 0,
                row_span: 1,
                col_span: 1,
                borders: solid,
                diagonal: None,
            },
            BorderCellSpec {
                cell_index: 2,
                row: 1,
                col: 1,
                row_span: 1,
                col_span: 1,
                borders: solid,
                diagonal: None,
            },
        ],
        row_borders: Vec::new(),
        row_group_borders: Vec::new(),
        col_borders: Vec::new(),
        col_group_borders: Vec::new(),
        table_borders: None,
        precedence_mode: ConflictPrecedenceMode::StrictSixTier,
        corner_join_style: CornerJoinStyle::Miter,
        miter_limit: 4.0,
        rtl: false,
    };

    let matrix = solve_border_collapse_matrix(&input);
    let internal_v = matrix.vertical_edge(0, 1).expect("v[0][1] exists");
    assert!(internal_v.is_internal_merged);
    assert!(!internal_v.is_visible());

    let lower_v = matrix.vertical_edge(1, 1).expect("v[1][1] exists");
    assert!(!lower_v.is_internal_merged);
    assert!(lower_v.is_visible());
    assert_eq!(matrix.stats.internal_merged_edges, 1);

    // Vertex (1, 1) has West + East + South => Tee junction!
    let tee = matrix.junction(1, 1).expect("junction (1, 1)");
    assert_eq!(tee.topology, JunctionTopology::Tee);
}

#[test]
fn test_12_four_way_corner_junction_miter_bevel_notch_differing_widths() {
    let make_edge = |pt: f64, color: ColorRef, style: CollapseBorderStyle| ResolvedBorderEdge {
        style,
        width_hwp: HwpUnit::from_pt(pt),
        width_px: HwpUnit::from_pt(pt).to_px(),
        color,
        winning_origin: BorderOriginLevel::Cell,
        winning_tier: WinningTier::StylePriority,
        candidate_count: 1,
        is_hidden: false,
        is_internal_merged: false,
    };

    // 4 differing widths (6px, 2px, 4px, 8px approx via pt) and 4 distinct colors!
    let north = make_edge(4.5, ColorRef::rgb(220, 20, 20), CollapseBorderStyle::Solid);
    let east = make_edge(1.5, ColorRef::rgb(20, 180, 20), CollapseBorderStyle::Solid);
    let south = make_edge(3.0, ColorRef::rgb(20, 20, 220), CollapseBorderStyle::Solid);
    let west = make_edge(6.0, ColorRef::rgb(220, 160, 0), CollapseBorderStyle::Double);

    // 1. Miter mode: 4 distinct non-degenerate polygons partitioning the 4-way cross hub.
    let miter = solve_4way_corner_junction(
        1,
        1,
        100.0,
        50.0,
        [Some(north), Some(east), Some(south), Some(west)],
        CornerJoinStyle::Miter,
        4.0,
    );
    assert_eq!(miter.topology, JunctionTopology::Cross4Way);
    assert_eq!(miter.polygons.len(), 4);
    for poly in &miter.polygons {
        assert!(poly.vertices.len() >= 3);
        assert!(
            poly.area > 0.0,
            "polygon {:?} must have positive area",
            poly.arm
        );
    }
    // Verify arm trims match half-widths of perpendicular opposing arms.
    assert!(approx_eq(miter.arm_trims[0], west.width_px * 0.5, 1e-6)); // North trimmed by max(E, W)/2
    assert!(approx_eq(miter.arm_trims[1], north.width_px * 0.5, 1e-6)); // East trimmed by max(N, S)/2

    // 2. Notch mode: West (Double, highest priority) + East pass straight through horizontally.
    let notch = solve_4way_corner_junction(
        1,
        1,
        100.0,
        50.0,
        [Some(north), Some(east), Some(south), Some(west)],
        CornerJoinStyle::Notch,
        4.0,
    );
    assert_eq!(notch.topology, JunctionTopology::Cross4Way);
    assert!(notch.polygons.iter().any(|p| p.arm == JunctionArm::West));
    assert!(notch.polygons.iter().any(|p| p.arm == JunctionArm::East));

    // 3. L-corner with extreme width ratio triggers automatic Bevel chamfer when exceeding miter_limit.
    let l_bevel = solve_4way_corner_junction(
        0,
        0,
        0.0,
        0.0,
        [None, Some(east), Some(west), None], // East = 2px, South = 8px -> ratio 4.0 > miter_limit 2.5
        CornerJoinStyle::Miter,
        2.5,
    );
    assert_eq!(l_bevel.topology, JunctionTopology::CornerL);
    assert_eq!(
        l_bevel.polygons.len(),
        3,
        "Bevel L-corner emits 2 arm quads + chamfer triangle"
    );
    let total_bevel_area: f64 = l_bevel.polygons.iter().map(|p| p.area).sum();
    let full_box_area = east.width_px * west.width_px;
    assert!(
        total_bevel_area < full_box_area,
        "chamfered bevel area ({total_bevel_area}) must be strictly smaller than unclipped miter box ({full_box_area})"
    );
}

#[test]
fn test_13_diagonal_border_clipping_asymmetric_collapsed_borders() {
    let outer = RectPx {
        x: 10.0,
        y: 20.0,
        width: 100.0,
        height: 60.0,
    };
    let spec = DiagonalClipSpec {
        cell_index: 0,
        slash: DiagonalSpec {
            shape: DiagonalShape::LeftTopToBothEdges,
            crooked: false,
            is_counter: false,
        },
        backslash: DiagonalSpec {
            shape: DiagonalShape::Slash,
            crooked: false,
            is_counter: false,
        },
        center_line: CenterLineKind::Cross,
        edge: RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::rgb(80, 80, 80)),
        extra_inset_px: 0.5,
        emit_clip_commands: true,
    };

    // Asymmetric collapsed border widths: top=6px, right=2px, bottom=4px, left=8px.
    let clipped = clip_cell_diagonals(outer, [6.0, 2.0, 4.0, 8.0], &spec);
    // Inner clip rect: x = 10 + 4.5 = 14.5, y = 20 + 3.5 = 23.5, w = 100 - 4.5 - 1.5 = 94.0, h = 60 - 3.5 - 2.5 = 54.0.
    assert!(approx_eq(clipped.inner_clip_rect.x, 14.5, 1e-6));
    assert!(approx_eq(clipped.inner_clip_rect.y, 23.5, 1e-6));
    assert!(approx_eq(clipped.inner_clip_rect.width, 94.0, 1e-6));
    assert!(approx_eq(clipped.inner_clip_rect.height, 54.0, 1e-6));

    // LeftTopToBothEdges (3) + Backslash (1) + Cross (2) = 6 clipped segments!
    assert_eq!(clipped.segments.len(), 6);
    let xmin = clipped.inner_clip_rect.x - 1e-6;
    let xmax = clipped.inner_clip_rect.x + clipped.inner_clip_rect.width + 1e-6;
    let ymin = clipped.inner_clip_rect.y - 1e-6;
    let ymax = clipped.inner_clip_rect.y + clipped.inner_clip_rect.height + 1e-6;
    for seg in &clipped.segments {
        assert!(
            seg.was_clipped,
            "expected diagonal to be clipped to inner border face"
        );
        assert!(seg.x1 >= xmin && seg.x1 <= xmax && seg.x2 >= xmin && seg.x2 <= xmax);
        assert!(seg.y1 >= ymin && seg.y1 <= ymax && seg.y2 >= ymin && seg.y2 <= ymax);
    }

    let mut cmds = Vec::new();
    emit_clipped_diagonal_commands(&clipped, spec.edge, true, 0.0, 0.0, &mut cmds);
    assert!(matches!(cmds.first(), Some(PaintCommand::PushClip { .. })));
    assert!(matches!(cmds.last(), Some(PaintCommand::PopClip)));
}

// ─────────────────────────────────────────────────────────────────────────────
// 14–17. Rotated (90°/270°), VerticalRlTb, and Skewed Table Cell Layout
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_14_rotate90cw_axis_transposition_wrapping_and_min_intrinsic_height() {
    let style = RotatedCellStyle {
        writing_mode: CellWritingMode::Rotate90Cw,
        horz_align: HorzAlign::Center,
        vert_align: VertAlign::Middle,
        font_size_px: 12.0,
        line_height_ratio: 1.25, // line_height = 15px
        padding: CellPadding::new(4.0, 6.0, 3.0, 5.0),
        ..RotatedCellStyle::default()
    };
    let input = RotatedCellInput::new(0, "Quarterly Financial Summary Report", style.clone());

    // Narrow 26px cell: inner_w = 16px => fits only 1 line (15px) => must stay single-line tall!
    let narrow_metrics = compute_min_intrinsic_height_for_width(&input, 26.0);
    // Wider 58px cell: inner_w = 48px => fits 3 lines (45px) => wraps and needs FAR less height!
    let wide_metrics = compute_min_intrinsic_height_for_width(&input, 58.0);
    assert_eq!(narrow_metrics.wrapped_line_count, 1);
    assert!(
        wide_metrics.wrapped_line_count >= 2,
        "wider 90° cell should wrap into multiple lines, got {}",
        wide_metrics.wrapped_line_count
    );
    assert!(
        wide_metrics.min_intrinsic_height_px < narrow_metrics.min_intrinsic_height_px,
        "multi-line wrapped 90° cell height ({}) should be shorter than single-line height ({})",
        wide_metrics.min_intrinsic_height_px,
        narrow_metrics.min_intrinsic_height_px
    );

    // Lay out inside a box matching wide_metrics height and verify transform + PaintCommands.
    let outer = RectPx {
        x: 10.0,
        y: 20.0,
        width: 58.0,
        height: wide_metrics.min_intrinsic_height_px + 2.0,
    };
    let layout = layout_rotated_cell(&input, outer);
    assert!(layout.metrics.fits_without_overflow);
    assert!(approx_eq(
        layout.axes.transform_to_physical.determinant(),
        1.0,
        1e-6
    ));
    assert!(approx_eq(
        layout.axes.logical_padding.inline_start,
        3.0,
        1e-6
    )); // top -> inline_start
    assert!(approx_eq(
        layout.axes.logical_padding.block_start,
        6.0,
        1e-6
    )); // right -> block_start

    // Verify inverse transform round-trip!
    let inv = layout
        .axes
        .inverse_transform
        .expect("invertible 90° transform");
    let phys = layout
        .axes
        .transform_to_physical
        .transform_point(12.5, 7.25);
    let back = inv.transform_point(phys.0, phys.1);
    assert!(approx_eq(back.0, 12.5, 1e-6) && approx_eq(back.1, 7.25, 1e-6));

    // Verify balanced PaintCommand stack & rotation metadata.
    let cmds = emit_rotated_cell_paint_commands(&layout, &style, 5.0, 10.0);
    let saves = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::Save))
        .count();
    let restores = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::Restore))
        .count();
    assert_eq!(saves, restores);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::ConcatTransform(_)))
    );
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawText { decorations, .. }
            if decorations.rotated.is_some_and(|r| approx_eq(r.angle_deg, 90.0, 1e-6))
    )));
}

#[test]
fn test_15_rotate270cw_all_nine_transposed_alignments() {
    let outer = RectPx {
        x: 0.0,
        y: 0.0,
        width: 80.0,
        height: 160.0,
    };
    let v_aligns = [VertAlign::Top, VertAlign::Middle, VertAlign::Bottom];
    let h_aligns = [HorzAlign::Left, HorzAlign::Center, HorzAlign::Right];

    let mut xs_by_vert = Vec::new();
    let mut ys_by_horz = Vec::new();

    for &va in &v_aligns {
        let mut row_ys = Vec::new();
        for &ha in &h_aligns {
            let style = RotatedCellStyle {
                writing_mode: CellWritingMode::Rotate270Cw,
                horz_align: ha,
                vert_align: va,
                font_size_px: 12.0,
                padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
                ..RotatedCellStyle::default()
            };
            let input = RotatedCellInput::new(0, "Header", style);
            let layout = layout_rotated_cell(&input, outer);
            assert!(approx_eq(layout.axes.angle_deg, 270.0, 1e-6));
            assert!(approx_eq(
                layout.axes.transform_to_physical.determinant(),
                1.0,
                1e-6
            ));
            let line = &layout.lines[0];
            row_ys.push(line.physical_baseline_origin.1);
            if ha == HorzAlign::Left {
                xs_by_vert.push(line.physical_baseline_origin.0);
            }
        }
        // In 270° CW, inline runs bottom-to-top (-Y): Left has largest physical Y, Right has smallest!
        assert!(
            row_ys[0] > row_ys[1] && row_ys[1] > row_ys[2],
            "270° CW inline alignment should move bottom->top: {row_ys:?}"
        );
        ys_by_horz.push(row_ys);
    }

    // In 270° CW, block runs left-to-right (+X): Top < Middle < Bottom in physical X!
    assert!(
        xs_by_vert[0] < xs_by_vert[1] && xs_by_vert[1] < xs_by_vert[2],
        "270° CW block alignment should move left->right: {xs_by_vert:?}"
    );
    assert_eq!(ys_by_horz.len(), 3);
}

#[test]
fn test_16_vertical_rltb_korean_cjk_tate_chu_yoko_and_sideways_latin() {
    let style = RotatedCellStyle {
        writing_mode: CellWritingMode::VerticalRlTb,
        horz_align: HorzAlign::Left,
        vert_align: VertAlign::Top,
        font_size_px: 12.0,
        line_height_ratio: 1.3,
        vertical_latin_mode: VerticalLatinMode::TateChuYoko { max_digits: 2 },
        padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
        ..RotatedCellStyle::default()
    };
    // Mix of Hangul ("제", "조"), 2-digit Tate-Chu-Yoko ("26"), and longer ASCII ("HWPX").
    let input = RotatedCellInput::new(0, "제26조 HWPX 규격안내", style.clone());
    // Tall enough for ~4 glyphs per column -> wraps into >= 2 vertical columns progressing right-to-left!
    let outer = RectPx {
        x: 0.0,
        y: 0.0,
        width: 80.0,
        height: 64.0,
    };
    let layout = layout_rotated_cell(&input, outer);
    assert!(
        layout.lines.len() >= 2,
        "expected >=2 vertical columns, got {}",
        layout.lines.len()
    );

    // First column is positioned to the RIGHT of the second column (RL-TB progression).
    assert!(
        layout.lines[0].physical_baseline_origin.0 > layout.lines[1].physical_baseline_origin.0,
        "VerticalRlTb columns must flow right-to-left"
    );

    let all_segs: Vec<&VerticalRunSegment> = layout
        .lines
        .iter()
        .flat_map(|l| l.vertical_segments.iter())
        .collect();
    assert!(
        all_segs
            .iter()
            .any(|s| s.kind == VerticalSegmentKind::UprightGlyph && s.text == "제")
    );
    assert!(
        all_segs
            .iter()
            .any(|s| s.kind == VerticalSegmentKind::TateChuYoko && s.text == "26")
    );
    assert!(
        all_segs
            .iter()
            .any(|s| s.kind == VerticalSegmentKind::SidewaysLatin && s.text == "HWPX")
    );

    let cmds = emit_rotated_cell_paint_commands(&layout, &style, 0.0, 0.0);
    let saves = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::Save))
        .count();
    let restores = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::Restore))
        .count();
    assert_eq!(saves, restores);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "26"))
    );
}

#[test]
fn test_17_skewed_oblique_header_cell_geometry_and_paint() {
    let style = RotatedCellStyle {
        writing_mode: CellWritingMode::Skewed {
            angle_deg: 45.0,
            shear_x_deg: 0.0,
        },
        horz_align: HorzAlign::Center,
        vert_align: VertAlign::Middle,
        font_size_px: 11.0,
        padding: CellPadding::new(3.0, 3.0, 3.0, 3.0),
        ..RotatedCellStyle::default()
    };
    let input = RotatedCellInput::new(3, "Q1 Revenue", style.clone());
    let metrics = compute_min_intrinsic_height_for_width(&input, 60.0);
    assert!(metrics.min_intrinsic_height_px > 40.0);

    let outer = RectPx {
        x: 20.0,
        y: 10.0,
        width: 60.0,
        height: metrics.min_intrinsic_height_px + 4.0,
    };
    let layout = layout_rotated_cell(&input, outer);
    let quad = layout
        .skewed_quad
        .expect("skewed cell should emit parallelogram quad");
    // Top edge shifted horizontally relative to bottom edge!
    assert!(quad[0].0 > outer.x + 1.0);
    assert!(approx_eq(quad[3].0, outer.x, 1e-6));

    let cmds = emit_rotated_cell_paint_commands(&layout, &style, 0.0, 0.0);
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawText { decorations, .. }
            if decorations.rotated.is_some_and(|r| approx_eq(r.angle_deg, 45.0, 1e-6))
    )));
}

// ─────────────────────────────────────────────────────────────────────────────
// 18–20. WCAG 2.1 / PDF-UA Accessible Linearizer, Exporters & Full Orchestrator
// ─────────────────────────────────────────────────────────────────────────────

#[test]
fn test_18_a11y_multilevel_korean_headers_exact_announcement() {
    // 2-level Korean financial table:
    // Row 0: [항목 (row_span=2)] | [2026년 (col_span=2, scope=colgroup)]
    // Row 1:                     | [1분기] | [2분기]
    // Row 2: [매출액]             | [1,250억원] | [1,410억원]
    // Row 3: [영업이익]           | [210억원]   | [260억원]
    let cells = vec![
        A11yCellInput::header(0, 0, 0, 2, 1, "항목", None),
        A11yCellInput::header(1, 0, 1, 1, 2, "2026년", Some(HeaderScope::ColGroup)),
        A11yCellInput::header(2, 1, 1, 1, 1, "1분기", Some(HeaderScope::Col)),
        A11yCellInput::header(3, 1, 2, 1, 1, "2분기", Some(HeaderScope::Col)),
        A11yCellInput::header(4, 2, 0, 1, 1, "매출액", Some(HeaderScope::Row)),
        A11yCellInput::data(5, 2, 1, "1,250억원"),
        A11yCellInput::data(6, 2, 2, "1,410억원"),
        A11yCellInput::header(7, 3, 0, 1, 1, "영업이익", Some(HeaderScope::Row)),
        A11yCellInput::data(8, 3, 1, "210억원"),
        A11yCellInput::data(9, 3, 2, "260억원"),
    ];
    let mut table = A11yTableInput::new("fin2026", 4, 3, cells);
    table.caption = Some("2026년 분기별 실적".to_string());
    table.declared_header_rows = 2;
    table.declared_header_cols = 1;

    let res = linearize_table_a11y(&table, &A11yLinearizerConfig::default());
    assert_eq!(res.scope_graph.header_row_band, 2);
    assert_eq!(res.scope_graph.header_col_band, 1);
    assert!(!res.assessment.is_layout_table);
    assert_eq!(res.assessment.purpose, TablePurpose::MatrixCrossTab);
    assert!(res.assessment.confidence >= 0.80);

    // Check exact Korean natural announcement for cell 5 ("1,250억원")!
    let ann5 = res
        .announcements
        .iter()
        .find(|a| a.cell_index == 5)
        .expect("announcement for cell 5");
    assert_eq!(ann5.korean_text, "2026년 1분기, 매출액: 1,250억원");
    assert_eq!(
        ann5.col_headers,
        vec!["2026년".to_string(), "1분기".to_string()]
    );
    assert_eq!(ann5.row_headers, vec!["매출액".to_string()]);

    // Check resolved `headers` ID chain on cell 5.
    let bind5 = res
        .scope_graph
        .binding_for_cell(5)
        .expect("binding for cell 5");
    assert_eq!(
        bind5.all_header_ids,
        vec![
            "fin2026-r0-c1".to_string(),
            "fin2026-r1-c1".to_string(),
            "fin2026-r2-c0".to_string()
        ]
    );
    let grp_node = res
        .scope_graph
        .header_by_id("fin2026-r0-c1")
        .expect("colgroup header");
    assert_eq!(grp_node.scope, HeaderScope::ColGroup);
}

#[test]
fn test_19_a11y_multilevel_english_and_layout_vs_data_classifier() {
    // 1. Multi-level English table with explicit cyclic `headers` reference safely broken!
    let mut h_year = A11yCellInput::header(0, 0, 1, 1, 2, "2026", Some(HeaderScope::ColGroup));
    h_year.explicit_id = Some("h_year".to_string());
    let mut h_q1 = A11yCellInput::header(1, 1, 1, 1, 1, "Q1", Some(HeaderScope::Col));
    h_q1.explicit_id = Some("h_q1".to_string());
    h_q1.explicit_headers = vec!["h_year".to_string()];
    // Introduce deliberate cycle h_year -> h_q1 to verify cycle breaking!
    h_year.explicit_headers = vec!["h_q1".to_string()];

    let mut r_rev = A11yCellInput::header(2, 2, 0, 1, 1, "Revenue", Some(HeaderScope::Row));
    r_rev.explicit_id = Some("r_rev".to_string());
    let mut d_val = A11yCellInput::data(3, 2, 1, "$1,250");
    d_val.explicit_headers = vec!["h_q1".to_string(), "r_rev".to_string()];

    let cells = vec![
        A11yCellInput::header(4, 0, 0, 2, 1, "Metric", None),
        h_year,
        h_q1,
        A11yCellInput::header(5, 1, 2, 1, 1, "Q2", Some(HeaderScope::Col)),
        r_rev,
        d_val,
        A11yCellInput::data(6, 2, 2, "$1,410"),
    ];
    let mut en_tbl = A11yTableInput::new("en2026", 3, 3, cells);
    en_tbl.caption = Some("2026 Quarterly Revenue".to_string());
    en_tbl.declared_header_rows = 2;
    en_tbl.declared_header_cols = 1;

    let en_cfg = A11yLinearizerConfig {
        language: A11yLanguage::English,
        ..A11yLinearizerConfig::default()
    };
    let en_res = linearize_table_a11y(&en_tbl, &en_cfg);
    assert!(
        en_res.scope_graph.cycles_broken >= 1,
        "cycle should be safely detected & broken"
    );
    let ann3 = en_res
        .announcements
        .iter()
        .find(|a| a.cell_index == 3)
        .expect("cell 3 announcement");
    assert_eq!(ann3.english_text, "2026 Q1, Revenue: $1,250");
    assert!(!en_res.assessment.is_layout_table);

    // 2. Borderless 1-row sparse layout table -> classified as LayoutOnly!
    let layout_cells = vec![
        A11yCellInput::data(0, 0, 0, ""),
        A11yCellInput::data(
            1,
            0,
            1,
            "This is a very long multi-sentence sidebar narrative block placed inside a borderless single-row table solely for visual two-column page positioning rather than structured tabular data.",
        ),
    ];
    let mut layout_tbl = A11yTableInput::new("wrap1", 1, 2, layout_cells);
    layout_tbl.border_coverage_ratio = 0.0;
    let layout_res = linearize_table_a11y(&layout_tbl, &en_cfg);
    assert!(layout_res.assessment.is_layout_table);
    assert_eq!(layout_res.assessment.purpose, TablePurpose::LayoutOnly);
    assert!(layout_res.assessment.confidence >= 0.75);
    let html_layout = export_table_html_aria(&layout_tbl, &layout_res);
    assert!(html_layout.contains("role=\"presentation\""));
}

#[test]
fn test_20_a11y_csv_markdown_html_aria_pdfua_and_full_pro_orchestrator() {
    // End-to-end TableGridSolverPro test integrating ALL 4 engines:
    // - Mixed column tracks (Fixed + Fr + Auto) with overlapping col_span
    // - 90°-rotated header cell driving minimum row height
    // - 6-tier collapsed borders + 4-way corner miters + clipped diagonal
    // - Multi-level Korean accessibility linearization + CSV / Markdown / HTML5-ARIA / PDF-UA
    let mut spec = TableConstraintSpec::new("pro_demo", 4, 3, 450.0);
    spec.caption = Some("2026년 부서별 실적 <요약>".to_string());
    spec.declared_header_rows = 2;
    spec.declared_header_cols = 1;
    spec.col_tracks = vec![
        ColTrackSpec::Fixed(90.0),
        ColTrackSpec::Fr(1.0),
        ColTrackSpec::Fr(1.0),
    ];

    let thick_double = FourSideBorderSpec::uniform(
        CollapseBorderStyle::Double,
        HwpUnit::from_pt(1.5),
        ColorRef::rgb(20, 40, 120),
    );
    let thin_solid = FourSideBorderSpec::uniform(
        CollapseBorderStyle::Solid,
        HwpUnit::from_pt(0.5),
        ColorRef::BLACK,
    );

    let mut c0 =
        TableCellConstraint::header(0, 0, 0, 2, 1, "구분", None).with_borders(thick_double);
    c0.diagonal = Some(DiagonalClipSpec {
        cell_index: 0,
        slash: DiagonalSpec {
            shape: DiagonalShape::Slash,
            crooked: false,
            is_counter: false,
        },
        backslash: DiagonalSpec::default(),
        center_line: CenterLineKind::None,
        edge: RichBorderEdge::solid(HwpUnit::from_pt(0.5), ColorRef::rgb(120, 120, 120)),
        extra_inset_px: 0.0,
        emit_clip_commands: true,
    });

    let c1 = TableCellConstraint::header(1, 0, 1, 1, 2, "2026년", Some(HeaderScope::ColGroup))
        .with_width_bounds(Some(220.0), Some(260.0), None)
        .with_borders(thick_double);

    let c2 = TableCellConstraint::header(2, 1, 1, 1, 1, "1분기", Some(HeaderScope::Col))
        .with_writing_mode(CellWritingMode::Rotate90Cw)
        .with_borders(thin_solid);
    let c3 = TableCellConstraint::header(3, 1, 2, 1, 1, "2분기", Some(HeaderScope::Col))
        .with_writing_mode(CellWritingMode::Rotate90Cw)
        .with_borders(thin_solid);

    let c4 = TableCellConstraint::header(4, 2, 0, 1, 1, "매출액", Some(HeaderScope::Row))
        .with_borders(thin_solid);
    let c5 = TableCellConstraint::simple(5, 2, 1, "1,250억원").with_borders(thin_solid);
    let c6 = TableCellConstraint::simple(6, 2, 2, "1,410억원").with_borders(thin_solid);

    let mut c7 = TableCellConstraint::simple(7, 3, 0, "합계").with_borders(thin_solid);
    c7.is_footer_summary = true;
    let mut c8 = TableCellConstraint::simple(8, 3, 1, "1,250억원").with_borders(thin_solid);
    c8.is_footer_summary = true;
    let mut c9 = TableCellConstraint::simple(9, 3, 2, "1,410억원").with_borders(thin_solid);
    c9.is_footer_summary = true;

    spec.cells = vec![c0, c1, c2, c3, c4, c5, c6, c7, c8, c9];

    let solver = TableGridSolverPro::default();
    let res = solver.solve(&spec).expect("full grid solve must succeed");

    // 1. Exact HWPUNIT total width preservation + span satisfaction.
    assert!(res.stats.exact_hwp_width_preserved);
    assert_eq!(res.total_width_hwp, HwpUnit::from_px(450.0));
    assert!(res.col_solution.col_widths_px[1] + res.col_solution.col_widths_px[2] >= 220.0 - 1e-3);

    // 2. Rotated cells counted and PaintCommands emitted cleanly.
    assert_eq!(res.stats.rotated_cell_count, 2);
    let paint_cmds = res.emit_paint_commands(20.0, 30.0);
    assert!(!paint_cmds.is_empty());
    assert!(
        paint_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::FillPath { .. }))
    );
    assert!(
        paint_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::ConcatTransform(_)))
    );

    // 3. Accessibility announcements, PDF/UA tree, CSV, Markdown, and XSS-safe HTML5-ARIA!
    let ann5 = res
        .a11y
        .announcements
        .iter()
        .find(|a| a.cell_index == 5)
        .expect("cell 5 announcement");
    assert_eq!(ann5.korean_text, "2026년 1분기, 매출액: 1,250억원");

    assert_eq!(res.a11y.pdf_ua_tree.kind, PdfUaTagKind::Table);
    assert!(
        res.a11y
            .pdf_ua_tree
            .children
            .iter()
            .any(|n| n.kind == PdfUaTagKind::THead)
    );
    assert!(
        res.a11y
            .pdf_ua_tree
            .children
            .iter()
            .any(|n| n.kind == PdfUaTagKind::TFoot)
    );

    let csv_repeat = res.export_csv(CsvSpanMode::RepeatValue);
    assert!(
        csv_repeat.contains("\"1,250억원\""),
        "comma value must be RFC 4180 quoted"
    );
    assert!(csv_repeat.starts_with("구분,2026년,2026년\n"));

    let md = res.export_markdown();
    assert!(md.contains("2026년 / 1분기"));
    assert!(
        md.contains("---:"),
        "numeric column should be right-aligned in GFM Markdown"
    );

    let html = res.export_html_aria();
    assert!(html.contains("role=\"table\""));
    assert!(
        html.contains("&lt;요약&gt;"),
        "HTML caption must be XSS-escaped"
    );
    assert!(html.contains("scope=\"colgroup\""));
    assert!(html.contains("headers=\"pro_demo-r0-c1 pro_demo-r1-c1 pro_demo-r2-c0\""));
    assert!(html.contains("aria-label=\"2026년 1분기, 매출액: 1,250억원\""));
}

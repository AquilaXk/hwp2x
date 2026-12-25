//! Comprehensive unit tests for `table_layout` (grid, sizing, splitting, borders, fills).

use super::*;
use crate::model::fills::{
    BorderLineStyle as ModelBorderStyle, CenterLineKind, DiagonalShape, DiagonalSpec, FillBrush,
    GradientFill, GradientKind, HatchStyle as ModelHatchStyle, ImageEffect, ImageFill,
    ImageFillMode as ModelImageFillMode, RichBorderEdge, RichBorderFill, SolidFill,
};
use crate::model::table::{CellBreakMode, CellRotation, Table, TableCell, TableRow, VerticalAlign};
use crate::paint::commands::{
    BorderLineStyle as PaintBorderStyle, ImageEffectKind, PaintBrush, PaintCommand,
};
use crate::paint::resources::ImageResourceId;
use crate::units::{ColorRef, HwpUnit, Margins, RectPx};

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

fn px_to_hwp(px: f64) -> HwpUnit {
    HwpUnit::new((px * 75.0).round() as i32)
}

#[allow(clippy::too_many_arguments)]
fn make_cell(
    row: u16,
    col: u16,
    row_span: u16,
    col_span: u16,
    w_px: f64,
    h_px: f64,
    is_header: bool,
    bf_id: u16,
) -> TableCell {
    TableCell {
        col,
        row,
        col_span,
        row_span,
        width: px_to_hwp(w_px),
        height: px_to_hwp(h_px),
        border_fill_id: bf_id,
        margin: Margins::default(),
        vertical_align: VerticalAlign::Top,
        is_header,
        formula: None,
        paragraphs: Vec::new(),
    }
}

#[test]
fn irregular_merged_grid_subcolumn_unification() {
    // Row 0: [60, 40], Row 1: [30, 70] -> unified 3 elementary sub-columns: [30, 30, 40]!
    let rows = vec![
        vec![
            IrregularCellInput::new(60.0, 20.0),
            IrregularCellInput::new(40.0, 20.0),
        ],
        vec![
            IrregularCellInput::new(30.0, 20.0),
            IrregularCellInput::new(70.0, 20.0),
        ],
    ];
    let grid = TableGrid::from_irregular_rows(&rows, 0).expect("depth 0 valid");
    assert!(grid.had_irregular_splits);
    assert_eq!(grid.row_count, 2);
    assert_eq!(grid.col_count, 3);
    assert_eq!(grid.unified_col_widths.len(), 3);
    assert!(approx_eq(grid.unified_col_widths[0], 30.0));
    assert!(approx_eq(grid.unified_col_widths[1], 30.0));
    assert!(approx_eq(grid.unified_col_widths[2], 40.0));

    // Row 0 cell 0 spans cols 0..2; row 0 cell 1 is col 2.
    let c00 = grid.cell_at(0, 0).unwrap();
    assert_eq!((c00.origin_col, c00.col_span), (0, 2));
    assert_eq!(grid.cell_at(0, 1).unwrap().cell_index, c00.cell_index);
    let c02 = grid.cell_at(0, 2).unwrap();
    assert_eq!((c02.origin_col, c02.col_span), (2, 1));

    // Row 1 cell 0 is col 0; row 1 cell 1 spans cols 1..3.
    let c10 = grid.cell_at(1, 0).unwrap();
    assert_eq!((c10.origin_col, c10.col_span), (0, 1));
    let c11 = grid.cell_at(1, 1).unwrap();
    assert_eq!((c11.origin_col, c11.col_span), (1, 2));
    assert_eq!(grid.cell_at(1, 2).unwrap().cell_index, c11.cell_index);
}

#[test]
fn overlapping_spans_and_nested_depth_limit() {
    // Malformed table where two cells claim overlapping slots (0,0) with col_span=2 and (0,1).
    let mut table = Table::new_grid(1, 2, 2, px_to_hwp(200.0));
    table.rows[0].cells[0] = make_cell(0, 0, 2, 2, 100.0, 20.0, false, 1);
    table.rows[0].cells[1] = make_cell(0, 1, 1, 1, 100.0, 20.0, false, 1);
    let grid = TableGrid::from_table(&table, 0).expect("depth 0");
    assert!(grid.overlap_conflicts_resolved >= 1);
    // Every cell occupies distinct slots without panic.
    assert!(grid.cell_at(0, 0).is_some());

    // Depth tracking up to MAX_NESTED_TABLE_DEPTH (8) succeeds; depth 9 fails cleanly.
    let g8 = TableGrid::from_table(&table, MAX_NESTED_TABLE_DEPTH).expect("depth 8 allowed");
    assert_eq!(g8.depth, 8);
    assert!(!g8.can_nest_deeper());
    assert!(g8.next_depth().is_err());
    assert!(TableGrid::from_table(&table, MAX_NESTED_TABLE_DEPTH + 1).is_err());
}

#[test]
fn column_width_solver_fixed_vs_auto_and_container_scaling() {
    // 3 columns with explicit widths [150, 150, 300] = 600px in a 300px container.
    let rows = vec![vec![
        IrregularCellInput::new(150.0, 20.0),
        IrregularCellInput::new(150.0, 20.0),
        IrregularCellInput::new(300.0, 20.0),
    ]];
    let grid = TableGrid::from_irregular_rows(&rows, 0).unwrap();

    // Fixed mode preserves explicit widths (600px total).
    let fixed = solve_column_widths(&grid, &[], 300.0, 0.0, ColumnSizingMode::Fixed);
    assert!(approx_eq(fixed[0], 150.0));
    assert!(approx_eq(fixed[1], 150.0));
    assert!(approx_eq(fixed[2], 300.0));

    // FitContainer scales proportionally to 300px -> [75, 75, 150].
    let fit = solve_column_widths(&grid, &[], 300.0, 0.0, ColumnSizingMode::FitContainer);
    assert!(approx_eq(fit[0], 75.0));
    assert!(approx_eq(fit[1], 75.0));
    assert!(approx_eq(fit[2], 150.0));

    // Auto sizing with intrinsic min/max when declared widths are zero.
    let mut t = Table::new_grid(2, 1, 2, HwpUnit::ZERO);
    t.rows[0].cells[0].width = HwpUnit::ZERO;
    t.rows[0].cells[1].width = HwpUnit::ZERO;
    let g_auto = TableGrid::from_table(&t, 0).unwrap();
    let constraints = vec![
        ColumnWidthConstraint {
            min_width: 40.0,
            max_width: 100.0,
            explicit_width: None,
        },
        ColumnWidthConstraint {
            min_width: 60.0,
            max_width: 300.0,
            explicit_width: None,
        },
    ];
    // Container = 250 lies halfway between sum_min (100) and sum_max (400): ratio = 150/300 = 0.5
    // Col 0 = 40 + 0.5*60 = 70; Col 1 = 60 + 0.5*240 = 180.
    let auto_w = solve_column_widths(&g_auto, &constraints, 250.0, 0.0, ColumnSizingMode::Auto);
    assert!(approx_eq(auto_w[0], 70.0));
    assert!(approx_eq(auto_w[1], 180.0));
}

#[test]
fn two_pass_row_span_height_distribution() {
    // 2 rows x 2 cols:
    // (0,0) row_span=2, height=100; (0,1) row_span=1, height=20; (1,1) row_span=1, height=40.
    // Pass 1 yields row_heights = [20, 40] (sum=60). Deficit = 40.
    // Proportional distribution (20:40 = 1:2) adds +13.3333 to row 0 and +26.6667 to row 1 -> [33.3333, 66.6667].
    let table = Table {
        id: 10,
        row_count: 2,
        col_count: 2,
        width: px_to_hwp(200.0),
        height: px_to_hwp(100.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: vec![
            TableRow {
                cells: vec![
                    make_cell(0, 0, 2, 1, 100.0, 100.0, false, 1),
                    make_cell(0, 1, 1, 1, 100.0, 20.0, false, 1),
                ],
            },
            TableRow {
                cells: vec![make_cell(1, 1, 1, 1, 100.0, 40.0, false, 1)],
            },
        ],
    };

    let grid = TableGrid::from_table(&table, 0).unwrap();
    let prop = solve_row_heights(&grid, &[], 0.0, RowHeightDistribution::Proportional);
    assert!(approx_eq(prop[0] + prop[1], 100.0));
    assert!(approx_eq(prop[0], 100.0 / 3.0));
    assert!(approx_eq(prop[1], 200.0 / 3.0));

    let last = solve_row_heights(&grid, &[], 0.0, RowHeightDistribution::LastSpannedRow);
    assert!(approx_eq(last[0], 20.0));
    assert!(approx_eq(last[1], 80.0));
}

#[test]
fn cell_rotation_90_270_transposition_and_vertical_align() {
    let cell_rect = RectPx {
        x: 10.0,
        y: 20.0,
        width: 120.0,
        height: 60.0,
    };
    let pad = CellPadding::new(10.0, 10.0, 5.0, 5.0);
    // Inner content rect: x=20, y=25, w=100, h=50.

    let tb0 = compute_cell_text_box(cell_rect, pad, CellRotation::Deg0);
    assert!(approx_eq(tb0.measure_width, 100.0));
    assert!(approx_eq(tb0.measure_height, 50.0));

    // 90° rotation transposes wrapping width to inner height (50) and stacking extent to inner width (100).
    let tb90 = compute_cell_text_box(cell_rect, pad, CellRotation::Deg90);
    assert!(approx_eq(tb90.measure_width, 50.0));
    assert!(approx_eq(tb90.measure_height, 100.0));
    // Verify transform maps local (0,0) -> top-right (120, 25) and local (50, 100) -> bottom-left (20, 75).
    let (x0, y0) = tb90.rotation_transform.transform_point(0.0, 0.0);
    let (x1, y1) = tb90.rotation_transform.transform_point(50.0, 100.0);
    assert!(approx_eq(x0, 120.0) && approx_eq(y0, 25.0));
    assert!(approx_eq(x1, 20.0) && approx_eq(y1, 75.0));

    // 270° rotation transposes similarly and maps local (0,0) -> bottom-left (20, 75) and local (50, 100) -> top-right (120, 25).
    let tb270 = compute_cell_text_box(cell_rect, pad, CellRotation::Deg270);
    assert!(approx_eq(tb270.measure_width, 50.0));
    assert!(approx_eq(tb270.measure_height, 100.0));
    let (ax0, ay0) = tb270.rotation_transform.transform_point(0.0, 0.0);
    let (ax1, ay1) = tb270.rotation_transform.transform_point(50.0, 100.0);
    assert!(approx_eq(ax0, 20.0) && approx_eq(ay0, 75.0));
    assert!(approx_eq(ax1, 120.0) && approx_eq(ay1, 25.0));

    // Vertical alignment offsets
    assert!(approx_eq(
        compute_vertical_offset(50.0, 20.0, VerticalAlign::Top),
        0.0
    ));
    assert!(approx_eq(
        compute_vertical_offset(50.0, 20.0, VerticalAlign::Center),
        15.0
    ));
    assert!(approx_eq(
        compute_vertical_offset(50.0, 20.0, VerticalAlign::Bottom),
        30.0
    ));
}

#[test]
fn multi_page_splitting_none_row_break_cell_break_and_header_guard() {
    // Build a 6-row x 2-col table: row 0 is header (30px), rows 1..6 are body rows (40px each).
    // Total height = 30 + 5*40 = 230px.
    let mut rows = Vec::new();
    rows.push(TableRow {
        cells: vec![
            make_cell(0, 0, 1, 1, 100.0, 30.0, true, 1),
            make_cell(0, 1, 1, 1, 100.0, 30.0, true, 1),
        ],
    });
    for r in 1..6u16 {
        rows.push(TableRow {
            cells: vec![
                make_cell(r, 0, 1, 1, 100.0, 40.0, false, 1),
                make_cell(r, 1, 1, 1, 100.0, 40.0, false, 1),
            ],
        });
    }
    let table = Table {
        id: 20,
        row_count: 6,
        col_count: 2,
        width: px_to_hwp(200.0),
        height: px_to_hwp(230.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Table,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows,
    };
    let pos = layout_table(
        &table,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();

    // 1. CellBreakMode::None moves table atomically to next page when first page has only 120px.
    let res_none = split_table_across_pages(
        &pos,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::None,
            repeat_header: true,
            first_page_available_height: 120.0,
            continuation_page_height: 250.0,
            ..Default::default()
        },
    );
    assert_eq!(res_none.slices.len(), 1);
    assert!(res_none.slices[0].pushed_to_next_page);
    assert_eq!(res_none.slices[0].row_range, 0..6);

    // 2. RowBreak with repeat_header=true, page budget = 115px (header=30px < 50% of 115px = 57.5px):
    // Slice 0: rows 0..3 (30 + 40 + 40 = 110px <= 115px)
    // Slice 1: repeated header (30px) + rows 3..5 (80px) = 110px
    // Slice 2: repeated header (30px) + row 5..6 (40px) = 70px
    let res_row = split_table_across_pages(
        &pos,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::RowBreak,
            repeat_header: true,
            first_page_available_height: 115.0,
            continuation_page_height: 115.0,
            ..Default::default()
        },
    );
    assert!(!res_row.header_repeat_suppressed);
    assert_eq!(res_row.slices.len(), 3);
    assert_eq!(res_row.slices[0].row_range, 0..3);
    assert_eq!(res_row.slices[0].repeated_header_rows, 0);
    assert_eq!(res_row.slices[1].row_range, 3..5);
    assert_eq!(res_row.slices[1].repeated_header_rows, 1);
    assert_eq!(res_row.slices[2].row_range, 5..6);
    assert_eq!(res_row.slices[2].repeated_header_rows, 1);

    // 3. Repeat-header overflow guard: continuation_page_height = 55px -> header (30px) >= 50% (27.5px)!
    // Guard MUST automatically suppress header repetition to prevent infinite pagination loops!
    let res_guard = split_table_across_pages(
        &pos,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::RowBreak,
            repeat_header: true,
            first_page_available_height: 55.0,
            continuation_page_height: 55.0,
            ..Default::default()
        },
    );
    assert!(res_guard.header_repeat_suppressed);
    assert!(res_guard.slices.iter().all(|s| s.repeated_header_rows == 0));
    assert!(res_guard.slices.len() <= 6);

    // 4. RowBreak straddling row_span slicing vs keeping intact.
    let span_table = Table {
        id: 21,
        row_count: 3,
        col_count: 2,
        width: px_to_hwp(200.0),
        height: px_to_hwp(150.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Table,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: vec![
            TableRow {
                cells: vec![
                    make_cell(0, 0, 1, 1, 100.0, 50.0, false, 1),
                    make_cell(0, 1, 1, 1, 100.0, 50.0, false, 1),
                ],
            },
            TableRow {
                cells: vec![
                    make_cell(1, 0, 2, 1, 100.0, 100.0, false, 1),
                    make_cell(1, 1, 1, 1, 100.0, 50.0, false, 1),
                ],
            },
            TableRow {
                cells: vec![make_cell(2, 1, 1, 1, 100.0, 50.0, false, 1)],
            },
        ],
    };
    let pos_span = layout_table(
        &span_table,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();

    // Budget 105px fits rows 0..2 (100px), which straddles row_span starting at row 1!
    // With keep-intact (default): pulls cut back to row 1 -> slice 0 = [0..1], slice 1 = [1..3].
    let res_intact = split_table_across_pages(
        &pos_span,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::RowBreak,
            repeat_header: false,
            first_page_available_height: 105.0,
            continuation_page_height: 105.0,
            row_break_split_straddling_spans: false,
            close_split_borders: false,
            ..Default::default()
        },
    );
    assert_eq!(res_intact.slices.len(), 2);
    assert_eq!(res_intact.slices[0].row_range, 0..1);
    assert_eq!(res_intact.slices[1].row_range, 1..3);

    // With slicing straddling spans enabled: slice 0 = [0..2] with open bottom border on spanned cell;
    // slice 1 = [2..3] with open top border on continuation tail!
    let res_slice_span = split_table_across_pages(
        &pos_span,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::RowBreak,
            repeat_header: false,
            first_page_available_height: 105.0,
            continuation_page_height: 105.0,
            row_break_split_straddling_spans: true,
            close_split_borders: false,
            ..Default::default()
        },
    );
    assert_eq!(res_slice_span.slices.len(), 2);
    let head = res_slice_span.slices[0]
        .cells
        .iter()
        .find(|c| c.origin_row == 1 && c.origin_col == 0)
        .unwrap();
    assert!(head.is_continuation_head);
    assert!(!head.border_flags.bottom);

    let tail = res_slice_span.slices[1]
        .cells
        .iter()
        .find(|c| c.origin_row == 1 && c.origin_col == 0)
        .unwrap();
    assert!(tail.is_continuation_tail);
    assert!(!tail.border_flags.top);

    // 5. CellBreak splitting a single tall 10-line cell (20px/line = 200px) across 85px pages!
    let tall_table = Table {
        id: 22,
        row_count: 1,
        col_count: 1,
        width: px_to_hwp(200.0),
        height: px_to_hwp(200.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: vec![TableRow {
            cells: vec![make_cell(0, 0, 1, 1, 200.0, 200.0, false, 1)],
        }],
    };
    let pos_tall = layout_table(
        &tall_table,
        0,
        &[],
        &[CellContentMetrics {
            content_height: 200.0,
        }],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();
    let lines = vec![CellLineSlice::new(vec![20.0; 10])];
    let res_cell = split_table_across_pages(
        &pos_tall,
        &lines,
        &SplitConfig {
            break_mode: CellBreakMode::CellBreak,
            repeat_header: false,
            first_page_available_height: 85.0,
            continuation_page_height: 85.0,
            close_split_borders: false,
            ..Default::default()
        },
    );
    // 85px fits 4 lines (80px), next 85px fits 4 lines (80px), last fits 2 lines (40px) -> 3 slices!
    assert_eq!(res_cell.slices.len(), 3);
    assert_eq!(res_cell.slices[0].cells[0].line_range, 0..4);
    assert!(res_cell.slices[0].cells[0].is_continuation_head);
    assert!(!res_cell.slices[0].cells[0].border_flags.bottom);
    assert_eq!(res_cell.slices[1].cells[0].line_range, 4..8);
    assert!(res_cell.slices[1].cells[0].is_continuation_tail);
    assert!(res_cell.slices[1].cells[0].is_continuation_head);
    assert_eq!(res_cell.slices[2].cells[0].line_range, 8..10);
    assert!(res_cell.slices[2].cells[0].is_continuation_tail);
    assert!(!res_cell.slices[2].cells[0].is_continuation_head);
    assert!(res_cell.slices[2].cells[0].border_flags.bottom);
}

#[test]
fn shared_edge_precedence_all_18_border_styles_and_diagonals() {
    let thin_double = RichBorderEdge {
        style: ModelBorderStyle::DoubleSlim,
        width: HwpUnit::from_mm(0.5),
        color: ColorRef::BLACK,
    };
    let thick_dash = RichBorderEdge {
        style: ModelBorderStyle::Dash,
        width: HwpUnit::from_mm(1.0),
        color: ColorRef::BLACK,
    };
    let same_solid = RichBorderEdge {
        style: ModelBorderStyle::Solid,
        width: HwpUnit::from_mm(0.5),
        color: ColorRef::BLACK,
    };
    let same_dash = RichBorderEdge {
        style: ModelBorderStyle::Dash,
        width: HwpUnit::from_mm(0.5),
        color: ColorRef::BLACK,
    };
    let none = RichBorderEdge::default();

    // Visible beats None
    assert_eq!(resolve_shared_edge(none, same_dash), same_dash);
    // Thicker strictly wins even if thinner is Double
    assert_eq!(resolve_shared_edge(thin_double, thick_dash), thick_dash);
    // Equal thickness: Double/Triple/3D > Solid > Dash/Dot > None
    assert_eq!(resolve_shared_edge(same_solid, thin_double), thin_double);
    assert_eq!(resolve_shared_edge(same_dash, same_solid), same_solid);

    // Emit Paint IR v2 primitives for ALL 18 Hancom border styles!
    let all_18 = [
        ModelBorderStyle::None,
        ModelBorderStyle::Solid,
        ModelBorderStyle::Dash,
        ModelBorderStyle::Dot,
        ModelBorderStyle::DashDot,
        ModelBorderStyle::DashDotDot,
        ModelBorderStyle::LongDash,
        ModelBorderStyle::CircleDot,
        ModelBorderStyle::DoubleSlim,
        ModelBorderStyle::SlimThick,
        ModelBorderStyle::ThickSlim,
        ModelBorderStyle::SlimThickSlim,
        ModelBorderStyle::Wave,
        ModelBorderStyle::DoubleWave,
        ModelBorderStyle::Thick3D,
        ModelBorderStyle::Thick3DReverse,
        ModelBorderStyle::Slim3D,
        ModelBorderStyle::Slim3DReverse,
    ];
    for style in all_18 {
        let edge = RichBorderEdge {
            style,
            width: HwpUnit::from_pt(1.5),
            color: ColorRef::rgb(30, 60, 120),
        };
        let mut cmds = Vec::new();
        emit_border_edge_commands(0.0, 0.0, 100.0, 0.0, edge, false, 0.75, &mut cmds);
        match style {
            ModelBorderStyle::None => assert!(cmds.is_empty()),
            ModelBorderStyle::Wave => {
                assert_eq!(cmds.len(), 1);
                assert!(matches!(cmds[0], PaintCommand::StrokePath { .. }));
            }
            ModelBorderStyle::DoubleWave => {
                assert_eq!(cmds.len(), 2);
                assert!(
                    cmds.iter()
                        .all(|c| matches!(c, PaintCommand::StrokePath { .. }))
                );
            }
            ModelBorderStyle::DoubleSlim
            | ModelBorderStyle::SlimThick
            | ModelBorderStyle::ThickSlim
            | ModelBorderStyle::Slim3D
            | ModelBorderStyle::Slim3DReverse => {
                assert_eq!(cmds.len(), 2, "expected 2 strokes for {style:?}");
            }
            ModelBorderStyle::SlimThickSlim
            | ModelBorderStyle::Thick3D
            | ModelBorderStyle::Thick3DReverse => {
                assert_eq!(cmds.len(), 3, "expected 3 strokes for {style:?}");
            }
            _ => {
                assert_eq!(cmds.len(), 1, "expected 1 stroke for {style:?}");
                if let PaintCommand::StrokeLine { border_style, .. } = &cmds[0] {
                    assert_eq!(*border_style, model_style_to_paint_style(style));
                } else {
                    panic!("expected StrokeLine for {style:?}");
                }
            }
        }
    }

    // Diagonals, fan diagonals, anti-diagonals, and center lines.
    let cell_r = RectPx {
        x: 10.0,
        y: 10.0,
        width: 80.0,
        height: 40.0,
    };
    let diag_edge = RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK);
    let mut diag_cmds = Vec::new();
    emit_cell_diagonals(
        cell_r,
        DiagonalSpec {
            shape: DiagonalShape::LeftTopToBothEdges,
            crooked: false,
            is_counter: false,
        },
        DiagonalSpec {
            shape: DiagonalShape::Slash,
            crooked: true,
            is_counter: false,
        },
        CenterLineKind::Cross,
        diag_edge,
        &mut diag_cmds,
    );
    // 3 fan slash segments + 2 crooked backslash segments + 2 center cross segments = 7 stroke lines!
    assert_eq!(diag_cmds.len(), 7);
    assert!(diag_cmds.iter().all(|c| matches!(
        c,
        PaintCommand::StrokeLine {
            border_style: PaintBorderStyle::Solid,
            ..
        }
    )));
}

#[test]
fn cell_fills_solid_alpha_gradients_hatches_and_all_15_image_modes() {
    let cell_r = RectPx {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };
    let no_img = |_: u16| -> Option<ResolvedImageFillAsset> { None };

    // 1. Solid + alpha byte (128 -> ~50% alpha)
    let mut cmds = Vec::new();
    emit_fill_brush(
        cell_r,
        &FillBrush::Solid(SolidFill {
            background_color: Some(ColorRef::rgb(255, 0, 0)),
            pattern_color: None,
            hatch_style: None,
            alpha: 128,
        }),
        &no_img,
        &mut cmds,
    );
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        PaintCommand::FillRect {
            brush: PaintBrush::Solid(c),
            ..
        } => {
            assert_eq!((c.r, c.g, c.b, c.a), (255, 0, 0, 128));
        }
        other => panic!("unexpected solid command: {other:?}"),
    }

    // 2. All 6 hatch styles
    let all_hatches = [
        ModelHatchStyle::Horizontal,
        ModelHatchStyle::Vertical,
        ModelHatchStyle::BackSlash,
        ModelHatchStyle::Slash,
        ModelHatchStyle::Cross,
        ModelHatchStyle::CrossDiagonal,
    ];
    for h in all_hatches {
        cmds.clear();
        emit_fill_brush(
            cell_r,
            &FillBrush::Solid(SolidFill {
                background_color: Some(ColorRef::WHITE),
                pattern_color: Some(ColorRef::BLACK),
                hatch_style: Some(h),
                alpha: 0,
            }),
            &no_img,
            &mut cmds,
        );
        assert_eq!(cmds.len(), 1);
        assert!(matches!(
            cmds[0],
            PaintCommand::FillRect {
                brush: PaintBrush::HatchPattern { .. },
                ..
            }
        ));
    }

    // 3. All 4 gradient geometries (Linear + step quantization, Radial, Conical, Square)
    for kind in [
        GradientKind::Linear,
        GradientKind::Radial,
        GradientKind::Conical,
        GradientKind::Square,
    ] {
        cmds.clear();
        emit_fill_brush(
            cell_r,
            &FillBrush::Gradient(GradientFill {
                kind,
                angle_deg: 45,
                center_x: 50,
                center_y: 50,
                step: if kind == GradientKind::Linear { 4 } else { 255 },
                blur: 0,
                step_center: 30,
                colors: vec![ColorRef::rgb(0, 0, 255), ColorRef::rgb(255, 255, 0)],
                positions: Vec::new(),
                alpha: 200,
            }),
            &no_img,
            &mut cmds,
        );
        assert_eq!(cmds.len(), 1);
        match (&cmds[0], kind) {
            (
                PaintCommand::FillRect {
                    brush: PaintBrush::LinearGradient { stops, .. },
                    ..
                },
                GradientKind::Linear,
            ) => assert_eq!(stops.len(), 8), // 4 discrete steps * 2 endpoints
            (
                PaintCommand::FillRect {
                    brush: PaintBrush::RadialGradient { r, .. },
                    ..
                },
                GradientKind::Radial,
            ) => assert!(*r > 100.0),
            (
                PaintCommand::FillRect {
                    brush: PaintBrush::ConicalGradient { .. },
                    ..
                },
                GradientKind::Conical,
            ) => {}
            (
                PaintCommand::FillRect {
                    brush: PaintBrush::SquareGradient { .. },
                    ..
                },
                GradientKind::Square,
            ) => {}
            other => panic!("mismatched gradient emission: {other:?}"),
        }
    }

    // 4. All 15+ ImageFillModes + Hancom Watermark preset tone detection
    let resolver = |id: u16| -> Option<ResolvedImageFillAsset> {
        Some(ResolvedImageFillAsset {
            resource_id: ImageResourceId(u32::from(id)),
            natural_size: Some((50.0, 40.0)),
        })
    };
    let all_modes = [
        ModelImageFillMode::TileAll,
        ModelImageFillMode::TileHorzTop,
        ModelImageFillMode::TileHorzBottom,
        ModelImageFillMode::TileVertLeft,
        ModelImageFillMode::TileVertRight,
        ModelImageFillMode::Total,
        ModelImageFillMode::Zoom,
        ModelImageFillMode::Center,
        ModelImageFillMode::CenterTop,
        ModelImageFillMode::CenterBottom,
        ModelImageFillMode::LeftCenter,
        ModelImageFillMode::LeftTop,
        ModelImageFillMode::LeftBottom,
        ModelImageFillMode::RightCenter,
        ModelImageFillMode::RightTop,
        ModelImageFillMode::RightBottom,
    ];
    for mode in all_modes {
        cmds.clear();
        let img = ImageFill {
            mode,
            brightness: 0,
            contrast: 0,
            effect: ImageEffect::RealPic,
            bin_data_id: 7,
            alpha: 0,
        };
        emit_fill_brush(cell_r, &FillBrush::Image(img), &resolver, &mut cmds);
        assert!(!cmds.is_empty(), "expected PaintCommand for mode {mode:?}");
    }

    // Verify BottomRight anchor placement exact coordinates: (200 - 50, 100 - 40) = (150, 60)
    let br =
        compute_image_fill_placement(cell_r, ModelImageFillMode::RightBottom, Some((50.0, 40.0)));
    assert!(approx_eq(br.x, 150.0) && approx_eq(br.y, 60.0));

    // Watermark tone preset emits DrawImage with effect.watermark == true
    cmds.clear();
    let wm = ImageFill::watermark(9, ModelImageFillMode::Center);
    emit_fill_brush(cell_r, &FillBrush::Image(wm), &resolver, &mut cmds);
    assert_eq!(cmds.len(), 1);
    match &cmds[0] {
        PaintCommand::DrawImage { effect, .. } => {
            assert!(effect.watermark);
            assert_eq!(effect.kind, ImageEffectKind::RealPic);
            assert_eq!(effect.brightness, 70);
            assert_eq!(effect.contrast, -50);
        }
        other => panic!("expected watermark DrawImage, got {other:?}"),
    }

    // Full table paint_positioned_table emits fills followed by resolved shared-edge borders.
    let tbl = Table::new_grid(99, 2, 2, px_to_hwp(200.0));
    let pos_tbl = layout_table(
        &tbl,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();
    let mut bf_cell = RichBorderFill {
        id: 1,
        left: RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK),
        right: RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK),
        top: RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK),
        bottom: RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK),
        fill: FillBrush::Solid(SolidFill {
            background_color: Some(ColorRef::rgb(240, 244, 250)),
            pattern_color: None,
            hatch_style: None,
            alpha: 0,
        }),
        ..RichBorderFill::default()
    };
    bf_cell.center_line = CenterLineKind::None;
    let painted = paint_positioned_table(&pos_tbl, 0.0, 0.0, |_| bf_cell.clone(), None, no_img);
    let fill_count = painted
        .iter()
        .filter(|c| matches!(c, PaintCommand::FillRect { .. }))
        .count();
    let stroke_count = painted
        .iter()
        .filter(|c| matches!(c, PaintCommand::StrokeLine { .. }))
        .count();
    assert_eq!(fill_count, 4);
    // 2x2 collapsed grid has 3 horizontal lines * 2 cols + 3 vertical lines * 2 rows = 12 shared edges!
    assert_eq!(stroke_count, 12);
}

#[test]
fn from_table_auto_irregular_split_cell_spacing_and_composite_fill() {
    // Table declares col_count = 2, but row 0 has [60, 40] and row 1 has [30, 70].
    let tbl = Table {
        id: 101,
        row_count: 2,
        col_count: 2,
        width: px_to_hwp(100.0),
        height: px_to_hwp(40.0),
        cell_spacing: px_to_hwp(4.0),
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: vec![
            TableRow {
                cells: vec![
                    make_cell(0, 0, 1, 1, 60.0, 20.0, false, 1),
                    make_cell(0, 1, 1, 1, 40.0, 20.0, false, 1),
                ],
            },
            TableRow {
                cells: vec![
                    make_cell(1, 0, 1, 1, 30.0, 20.0, false, 1),
                    make_cell(1, 1, 1, 1, 70.0, 20.0, false, 1),
                ],
            },
        ],
    };

    let pos = layout_table(
        &tbl,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();
    assert!(pos.grid.had_irregular_splits);
    assert_eq!(pos.grid.col_count, 3);
    // With cell_spacing = 4px: col_xs[0] = 4, col_xs[1] = 4 + 30 + 8 = 42, col_xs[2] = 42 + 30 + 8 = 80.
    assert!(approx_eq(pos.col_xs[0], 4.0));
    assert!(approx_eq(pos.col_xs[1], 42.0));
    assert!(approx_eq(pos.col_xs[2], 80.0));
    // Total width = 4 + 30 + 8 + 30 + 8 + 40 + 4 = 124px.
    assert!(approx_eq(pos.total_width, 124.0));

    // Composite multi-bit fill emits Solid -> Gradient -> Image in canonical order.
    let resolver = |id: u16| -> Option<ResolvedImageFillAsset> {
        Some(ResolvedImageFillAsset {
            resource_id: ImageResourceId(u32::from(id)),
            natural_size: Some((32.0, 32.0)),
        })
    };
    let composite = FillBrush::Composite {
        solid: Some(SolidFill {
            background_color: Some(ColorRef::WHITE),
            pattern_color: None,
            hatch_style: None,
            alpha: 0,
        }),
        gradient: Some(GradientFill {
            kind: GradientKind::Linear,
            colors: vec![ColorRef::rgb(255, 255, 255), ColorRef::rgb(200, 220, 255)],
            ..GradientFill::default()
        }),
        image: Some(ImageFill {
            mode: ModelImageFillMode::Total,
            bin_data_id: 3,
            ..ImageFill::default()
        }),
    };
    let mut cmds = Vec::new();
    emit_fill_brush(
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 50.0,
        },
        &composite,
        &resolver,
        &mut cmds,
    );
    assert_eq!(cmds.len(), 3);
    assert!(matches!(
        cmds[0],
        PaintCommand::FillRect {
            brush: PaintBrush::Solid(_),
            ..
        }
    ));
    assert!(matches!(
        cmds[1],
        PaintCommand::FillRect {
            brush: PaintBrush::LinearGradient { .. },
            ..
        }
    ));
    assert!(matches!(cmds[2], PaintCommand::DrawImage { .. }));
}

#[test]
fn bit_packed_occupancy_mask_large_120x80_table_equivalence() {
    // 120 rows × 80 cols crosses the 64-bit word boundary (2 u64 words per row).
    let mut rows = Vec::with_capacity(120);
    for r in 0..120u16 {
        let mut cells = Vec::new();
        // Place a few wide spanned cells and sparse single cells across columns 0..80.
        if r % 4 == 0 {
            cells.push(make_cell(r, 0, 2, 3, 90.0, 20.0, false, 1));
            cells.push(make_cell(r, 62, 1, 5, 150.0, 20.0, false, 1)); // straddles bit 63 -> word 1!
            cells.push(make_cell(r, 75, 2, 4, 120.0, 20.0, false, 1));
        } else {
            cells.push(make_cell(r, 10, 1, 2, 60.0, 20.0, false, 1));
            cells.push(make_cell(r, 70, 1, 3, 90.0, 20.0, false, 1));
        }
        rows.push(TableRow { cells });
    }
    let table = Table {
        id: 200,
        row_count: 120,
        col_count: 80,
        width: px_to_hwp(2400.0),
        height: px_to_hwp(2400.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows,
    };

    let grid = TableGrid::from_table(&table, 0).expect("120x80 grid");
    assert_eq!(grid.row_count, 120);
    assert_eq!(grid.col_count, 80);
    assert_eq!(grid.bit_occupancy().words_per_row(), 2);

    // Exhaustive equivalence check between BitOccupancyMask and dense Vec<Vec<Option<GridSlot>>>.
    let mut manual_occ = 0usize;
    for r in 0..grid.row_count {
        for c in 0..grid.col_count {
            let dense = grid.slot_at(r, c).is_some();
            assert_eq!(
                grid.is_slot_occupied(r, c),
                dense,
                "bitmask mismatch at ({r}, {c})"
            );
            if dense {
                manual_occ += 1;
            }
        }
    }
    assert_eq!(grid.bit_occupancy().occupied_count(), manual_occ);
    assert!(grid.is_region_free(0, 2, 4, 10));
    assert!(!grid.is_region_free(0, 1, 60, 68)); // overlaps col 62..67 across word boundary
    assert_eq!(grid.bit_occupancy().first_free_col(0), Some(3));
}

#[test]
fn autofit_min_max_two_pass_spanned_and_fixed_priority() {
    // 1. Measure intrinsic demands from atoms (words, inline objects, LineBreak, nested table).
    let d_atoms = measure_cell_intrinsic_from_atoms(
        &[
            InlineWidthAtom::Word {
                width_px: 30.0,
                breakable_char_max_px: None,
            },
            InlineWidthAtom::Space { width_px: 5.0 },
            InlineWidthAtom::Word {
                width_px: 50.0,
                breakable_char_max_px: None,
            },
            InlineWidthAtom::LineBreak,
            InlineWidthAtom::InlineObject { width_px: 60.0 },
        ],
        CellPadding::new(4.0, 6.0, 2.0, 2.0),
    );
    // min_content = max(30, 50, 60) + 10 = 70; max_content = max(30+5+50=85, 60) + 10 = 95.
    assert!(approx_eq(d_atoms.min_content_w, 70.0));
    assert!(approx_eq(d_atoms.max_content_w, 95.0));

    // BreakLatinWord = false vs true.
    let d_keep =
        measure_cell_intrinsic_from_text("hello world", 10.0, 16.0, false, true, CellPadding::ZERO);
    let d_break =
        measure_cell_intrinsic_from_text("hello world", 10.0, 16.0, true, true, CellPadding::ZERO);
    assert!(approx_eq(d_keep.min_content_w, 50.0)); // "hello" / "world" = 5 * 10
    assert!(approx_eq(d_break.min_content_w, 10.0)); // single char breakable
    assert!(approx_eq(d_keep.max_content_w, 105.0)); // 50 + 5 + 50

    // 2. Two-pass span propagation on a 2-row × 3-col table:
    //    Row 0: (0,0) col_span=2 demand (min=160, max=260); (0,2) col_span=1 demand (min=40, max=100)
    //    Row 1: (1,0) explicit=60; (1,1) auto demand (min=40, max=80); (1,2) auto demand (min=40, max=100)
    let table = Table {
        id: 201,
        row_count: 2,
        col_count: 3,
        width: HwpUnit::ZERO,
        height: HwpUnit::ZERO,
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: vec![
            TableRow {
                cells: vec![
                    make_cell(0, 0, 1, 2, 0.0, 20.0, false, 1),
                    make_cell(0, 2, 1, 1, 0.0, 20.0, false, 1),
                ],
            },
            TableRow {
                cells: vec![
                    make_cell(1, 0, 1, 1, 60.0, 20.0, false, 1),
                    make_cell(1, 1, 1, 1, 0.0, 20.0, false, 1),
                    make_cell(1, 2, 1, 1, 0.0, 20.0, false, 1),
                ],
            },
        ],
    };
    let grid = TableGrid::from_table(&table, 0).unwrap();
    // Cell order: 0=(0,0 span2), 1=(0,2), 2=(1,0 explicit 60), 3=(1,1), 4=(1,2)
    let demands = vec![
        CellIntrinsicDemand::new(160.0, 260.0),
        CellIntrinsicDemand::new(40.0, 100.0),
        CellIntrinsicDemand::new(60.0, 60.0).with_explicit(60.0),
        CellIntrinsicDemand::new(40.0, 80.0),
        CellIntrinsicDemand::new(40.0, 100.0),
    ];

    // Pass A: col_min = [60, 40, 40], col_max = [60, 80, 100], col_explicit = [Some(60), None, None].
    // Pass B (cell 0 spans cols 0..2): min deficit = 160 - 100 = 60 goes to non-explicit col 1 -> col_min = [60, 100, 40] (sum=200).
    //                                   max deficit = 260 - (60 + 100) = 100 goes to non-explicit col 1 -> col_max = [60, 200, 100] (sum=360).
    // Case 2: available_width = 280 lies halfway between total_min (200) and total_max (360) -> alpha = 0.5!
    // Solved: col 0 = 60, col 1 = 100 + 0.5*100 = 150, col 2 = 40 + 0.5*60 = 70 (sum = 280).
    let summary_mid = solve_autofit_columns(
        &grid,
        &demands,
        &[],
        &AutoFitConfig {
            available_width: 280.0,
            mode: ColumnSizingMode::Auto,
            ..Default::default()
        },
    );
    assert!(approx_eq(summary_mid.total_min, 200.0));
    assert!(approx_eq(summary_mid.total_max, 360.0));
    assert!(approx_eq(summary_mid.solved_widths[0], 60.0));
    assert!(approx_eq(summary_mid.solved_widths[1], 150.0));
    assert!(approx_eq(summary_mid.solved_widths[2], 70.0));
    assert!(!summary_mid.scaled_to_fit);

    // Case 1: available_width = 500 >= total_max (360) with explicit_table_width = 460 -> surplus 100 distributed to non-explicit cols (1 & 2, 200:100).
    let summary_wide = solve_autofit_columns(
        &grid,
        &demands,
        &[],
        &AutoFitConfig {
            available_width: 500.0,
            explicit_table_width: Some(460.0),
            mode: ColumnSizingMode::Auto,
            ..Default::default()
        },
    );
    assert!(approx_eq(summary_wide.total_width, 460.0));
    assert!(approx_eq(summary_wide.solved_widths[0], 60.0));

    // Case 3: available_width = 100 < total_min (200) under FitContainer scales proportionally by 0.5 -> [30, 50, 20].
    let summary_narrow = solve_autofit_columns(
        &grid,
        &demands,
        &[],
        &AutoFitConfig {
            available_width: 100.0,
            mode: ColumnSizingMode::FitContainer,
            ..Default::default()
        },
    );
    assert!(summary_narrow.scaled_to_fit);
    assert!(approx_eq(summary_narrow.solved_widths[0], 30.0));
    assert!(approx_eq(summary_narrow.solved_widths[1], 50.0));
    assert!(approx_eq(summary_narrow.solved_widths[2], 20.0));

    // Fixed mode preserves col 0 explicit 60px even when container is 100px!
    let summary_fixed = solve_autofit_columns(
        &grid,
        &demands,
        &[],
        &AutoFitConfig {
            available_width: 100.0,
            mode: ColumnSizingMode::Fixed,
            ..Default::default()
        },
    );
    assert!(approx_eq(summary_fixed.solved_widths[0], 60.0));
}

#[test]
fn four_page_straddling_row_span_and_recursive_nested_table_split() {
    // 1. 5-row × 2-col table where col 0 has a single cell spanning ALL 5 rows (row_span = 5, 250px tall)
    //    with 10 lines of 25px each, and col 1 has 5 rows of 50px each.
    //    Page budget = 65px -> slices into 5 pages (1 row = 50px per page), exercising pages 1, 2, 3, 4, 5!
    let mut rows = Vec::new();
    rows.push(TableRow {
        cells: vec![
            make_cell(0, 0, 5, 1, 100.0, 250.0, false, 1),
            make_cell(0, 1, 1, 1, 100.0, 50.0, false, 1),
        ],
    });
    for r in 1..5u16 {
        rows.push(TableRow {
            cells: vec![make_cell(r, 1, 1, 1, 100.0, 50.0, false, 1)],
        });
    }
    let span5 = Table {
        id: 210,
        row_count: 5,
        col_count: 2,
        width: px_to_hwp(200.0),
        height: px_to_hwp(250.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: false,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows,
    };
    let pos_span5 = layout_table(
        &span5,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();

    let cell_lines: Vec<CellLineSlice> = (0..pos_span5.grid.cells.len())
        .map(|i| {
            if i == 0 {
                CellLineSlice::new(vec![25.0; 10])
            } else {
                CellLineSlice::new(vec![25.0; 2])
            }
        })
        .collect();
    let atoms = CellContentAtom::from_line_slices(&cell_lines);

    let deep_res = split_table_deep(
        &pos_span5,
        &atoms,
        &DeepSplitConfig {
            base: SplitConfig {
                break_mode: CellBreakMode::RowBreak,
                repeat_header: false,
                first_page_available_height: 65.0,
                continuation_page_height: 65.0,
                row_break_split_straddling_spans: true,
                close_split_borders: false,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    assert_eq!(deep_res.slices.len(), 5);

    let mut seen_lines = Vec::new();
    let mut prev_offset = -1.0f64;
    for (i, slice) in deep_res.slices.iter().enumerate() {
        let frag = slice
            .base
            .cells
            .iter()
            .find(|c| c.cell_index == 0)
            .expect("straddling cell 0 present on every slice");
        assert!(
            frag.content_y_offset > prev_offset,
            "content_y_offset must strictly increase"
        );
        prev_offset = frag.content_y_offset;
        for l in frag.line_range.clone() {
            seen_lines.push(l);
        }
        if i == 0 {
            assert!(!frag.is_continuation_tail && frag.is_continuation_head);
            assert!(frag.border_flags.top && !frag.border_flags.bottom);
        } else if i + 1 < deep_res.slices.len() {
            // Middle continuation fragments (pages 2..N-1) have BOTH open top and open bottom!
            assert!(frag.is_continuation_tail && frag.is_continuation_head);
            assert!(!frag.border_flags.top && !frag.border_flags.bottom);
        } else {
            assert!(frag.is_continuation_tail && !frag.is_continuation_head);
            assert!(!frag.border_flags.top && frag.border_flags.bottom);
        }
    }
    // Zero duplicated or dropped lines across all 5 pages!
    assert_eq!(seen_lines, (0..10).collect::<Vec<_>>());

    // 2. Recursive nested table split inside a CellBreak outer cell with BOTH outer and inner repeat_header!
    //    Inner table: 1 header row (20px) + 5 body rows (30px each) = 170px total.
    let mut inner_rows = vec![TableRow {
        cells: vec![make_cell(0, 0, 1, 1, 160.0, 20.0, true, 1)],
    }];
    for r in 1..6u16 {
        inner_rows.push(TableRow {
            cells: vec![make_cell(r, 0, 1, 1, 160.0, 30.0, false, 1)],
        });
    }
    let inner_tbl = Table {
        id: 211,
        row_count: 6,
        col_count: 1,
        width: px_to_hwp(160.0),
        height: px_to_hwp(170.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: inner_rows,
    };
    let pos_inner = layout_table(
        &inner_tbl,
        1,
        &[],
        &[],
        160.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();

    // Outer table: 1 header row (20px) + 1 tall body row (200px) containing a 20px intro line + inner table (170px).
    let outer_tbl = Table {
        id: 212,
        row_count: 2,
        col_count: 1,
        width: px_to_hwp(200.0),
        height: px_to_hwp(220.0),
        cell_spacing: HwpUnit::ZERO,
        page_break: crate::model::table::TablePageBreak::Cell,
        repeat_header: true,
        treat_as_char: true,
        wrap_mode: crate::model::table::TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 1,
        rows: vec![
            TableRow {
                cells: vec![make_cell(0, 0, 1, 1, 200.0, 20.0, true, 1)],
            },
            TableRow {
                cells: vec![make_cell(1, 0, 1, 1, 200.0, 200.0, false, 1)],
            },
        ],
    };
    let pos_outer = layout_table(
        &outer_tbl,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();

    let outer_atoms = vec![
        vec![CellContentAtom::ParagraphLine {
            para_idx: 0,
            line_idx: 0,
            height_px: 16.0,
        }],
        vec![
            CellContentAtom::ParagraphLine {
                para_idx: 0,
                line_idx: 0,
                height_px: 20.0,
            },
            CellContentAtom::NestedTable {
                nested_table_idx: 0,
                positioned: Box::new(pos_inner.clone()),
                cell_atoms: vec![Vec::new(); pos_inner.grid.cells.len()],
                options: NestedTableSplitOptions {
                    break_mode: CellBreakMode::RowBreak,
                    repeat_header: true,
                    close_split_borders: false,
                    max_header_page_ratio: 0.5,
                    row_break_split_straddling_spans: true,
                },
            },
        ],
    ];

    // Page height = 110px -> outer header (20px) repeats cleanly (< 50% of 110px = 55px),
    // leaving 90px for body; inner header (20px) ALSO repeats cleanly (< 50% of 90px = 45px)!
    let nested_res = split_table_deep(
        &pos_outer,
        &outer_atoms,
        &DeepSplitConfig {
            base: SplitConfig {
                break_mode: CellBreakMode::CellBreak,
                repeat_header: true,
                first_page_available_height: 110.0,
                continuation_page_height: 110.0,
                ..Default::default()
            },
            do_not_break_nested_table: false,
            max_nesting_depth: MAX_NESTED_SPLIT_DEPTH,
        },
    );
    assert!(nested_res.slices.len() >= 3);
    assert!(!nested_res.header_repeat_suppressed);
    // Outer continuation slices repeat outer header row 0 AND carry continuation slices of inner table with inner repeated header!
    assert_eq!(nested_res.slices[1].base.repeated_header_rows, 1);
    assert!(
        nested_res.slices[1]
            .nested_fragments
            .iter()
            .any(|nf| nf.nested_table_idx == 0 && nf.slice.base.repeated_header_rows == 1)
    );

    // Anti-oscillation guard on inner header: shrink inner budget by setting max_nesting_depth = 0 -> emits diagnostic safely!
    let depth_capped = split_table_deep(
        &pos_outer,
        &outer_atoms,
        &DeepSplitConfig {
            base: SplitConfig {
                break_mode: CellBreakMode::CellBreak,
                repeat_header: true,
                first_page_available_height: 110.0,
                continuation_page_height: 110.0,
                ..Default::default()
            },
            do_not_break_nested_table: false,
            max_nesting_depth: 0,
        },
    );
    assert!(
        depth_capped
            .diagnostics
            .iter()
            .any(|d| matches!(d, CellSplitDiagnostic::MaxNestedDepthReached { .. }))
    );

    // LayoutCompatibility do_not_break_nested_table keeps nested table atomic (1 fragment total).
    let atomic_nested = split_table_deep(
        &pos_outer,
        &outer_atoms,
        &DeepSplitConfig {
            base: SplitConfig {
                break_mode: CellBreakMode::CellBreak,
                repeat_header: true,
                first_page_available_height: 110.0,
                continuation_page_height: 110.0,
                ..Default::default()
            },
            do_not_break_nested_table: true,
            max_nesting_depth: MAX_NESTED_SPLIT_DEPTH,
        },
    );
    let total_nested_frags: usize = atomic_nested
        .slices
        .iter()
        .map(|s| s.nested_fragments.len())
        .sum();
    assert_eq!(total_nested_frags, 1);
}

#[test]
fn topological_junction_l_t_cross_double_and_triple_border_miters() {
    // Build a 2×2 table with DoubleSlim 3pt (4px) borders on every cell.
    // Vertices:
    // - (0,0), (0,2), (2,0), (2,2): LCorner
    // - (0,1), (2,1), (1,0), (1,2): TJunction
    // - (1,1): CrossJunction ('+')
    let tbl = Table::new_grid(220, 2, 2, px_to_hwp(200.0));
    let pos = layout_table(
        &tbl,
        0,
        &[],
        &[],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .unwrap();

    let dbl_edge = RichBorderEdge {
        style: ModelBorderStyle::DoubleSlim,
        width: HwpUnit::from_pt(3.0), // 4.0 px total -> 2 strands of w = 4/3 px at +/- 4/3 px
        color: ColorRef::BLACK,
    };
    let bf_dbl = RichBorderFill {
        id: 1,
        left: dbl_edge,
        right: dbl_edge,
        top: dbl_edge,
        bottom: dbl_edge,
        ..RichBorderFill::default()
    };
    let cell_bfs = vec![bf_dbl.clone(); pos.grid.cells.len()];
    let graph = BorderJunctionGraph::build(&pos, &cell_bfs, None);

    assert_eq!(graph.vertex_kind(0, 0), JunctionKind::LCorner);
    assert_eq!(graph.vertex_kind(0, 1), JunctionKind::TJunction);
    assert_eq!(graph.vertex_kind(1, 0), JunctionKind::TJunction);
    assert_eq!(graph.vertex_kind(1, 1), JunctionKind::CrossJunction);

    // 1. L-Corner at (0,0): top edge (0,0) has 2 strands:
    //    - strand 0 (outer/top): MUST extend left by +W/2 = +2.0 px to cover outer face of left edge!
    //    - strand 1 (inner/bottom): MUST retract right by -w/2 = -2/3 px so it meets left edge's inner strand
    //      WITHOUT crossing the middle whitespace channel!
    let top0_trims = graph.horizontal_edge_trims(0, 0);
    assert_eq!(top0_trims.len(), 2);
    assert!(approx_eq(top0_trims[0].start_delta, 2.0));
    assert!(top0_trims[1].start_delta < 0.0);
    assert!(approx_eq(top0_trims[1].start_delta, -2.0 / 3.0));
    // Right end of top edge (0,0) meets T-junction (0,1) as part of continuous horizontal stem -> 0.0!
    assert!(approx_eq(top0_trims[0].end_delta, 0.0));
    assert!(approx_eq(top0_trims[1].end_delta, 0.0));

    // 2. T-Junction at (0,1): vertical abutting leg v_edge(0,1) starts at (0,1) and MUST retract
    //    downward flush against the horizontal stem's bottom face (-2.0 px)!
    let mid_v0_trims = graph.vertical_edge_trims(0, 1);
    assert_eq!(mid_v0_trims.len(), 2);
    assert!(approx_eq(mid_v0_trims[0].start_delta, -2.0));
    assert!(approx_eq(mid_v0_trims[1].start_delta, -2.0));

    // 3. Matching DoubleSlim '+' Cross-Junction at (1,1): bottom end of v_edge(0,1) retracts by -2/3 px
    //    so all 4 quadrant corners miter cleanly while the central '+' whitespace channel remains open!
    assert!(approx_eq(mid_v0_trims[0].end_delta, -2.0 / 3.0));
    assert!(approx_eq(mid_v0_trims[1].end_delta, -2.0 / 3.0));

    // 4. Priority Cross-Junction: thick solid horizontal (3pt) crossing thin solid vertical (1pt):
    //    horizontal runs continuously (0.0), vertical retracts flush (-2.0 px).
    let thick_solid = RichBorderEdge::solid(HwpUnit::from_pt(3.0), ColorRef::BLACK);
    let thin_solid = RichBorderEdge::solid(HwpUnit::from_pt(1.0), ColorRef::BLACK);
    let bf_prio = RichBorderFill {
        id: 2,
        top: thick_solid,
        bottom: thick_solid,
        left: thin_solid,
        right: thin_solid,
        ..RichBorderFill::default()
    };
    let prio_bfs = vec![bf_prio; pos.grid.cells.len()];
    let prio_graph = BorderJunctionGraph::build(&pos, &prio_bfs, None);
    let h_cross = prio_graph.horizontal_edge_trims(1, 0);
    let v_cross = prio_graph.vertical_edge_trims(0, 1);
    assert!(approx_eq(h_cross[0].end_delta, 0.0));
    assert!(approx_eq(v_cross[0].end_delta, -2.0));

    // 5. Triple-strand (SlimThickSlim) + 3D (Thick3D) L-corner emission succeeds with 3 strands per edge.
    let triple_edge = RichBorderEdge {
        style: ModelBorderStyle::SlimThickSlim,
        width: HwpUnit::from_pt(4.5),
        color: ColorRef::BLACK,
    };
    let bf_triple = RichBorderFill {
        id: 3,
        top: triple_edge,
        bottom: triple_edge,
        left: triple_edge,
        right: triple_edge,
        ..RichBorderFill::default()
    };
    let triple_cmds =
        emit_table_borders_with_junctions(&pos, 0.0, 0.0, |_| bf_triple.clone(), None);
    // 12 shared edges * 3 strands = 36 StrokeLine commands!
    assert_eq!(triple_cmds.len(), 36);
}

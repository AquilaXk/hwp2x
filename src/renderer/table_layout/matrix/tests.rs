//! Unit tests for the Wave 17 institutional financial table matrix engine
//! (`header_hierarchy`, `cross_page_merge`, `cell_reflow`, `border_painter`).

use super::*;
use crate::model::fills::{BorderLineStyle as ModelBorderStyle, RichBorderEdge, RichBorderFill};
use crate::model::table::{CellBreakMode, Table, TableCell, TableRow};
use crate::paint::commands::{BorderLineStyle as PaintBorderStyle, PaintCommand};
use crate::renderer::table_layout::grid::TableGrid;
use crate::renderer::table_layout::sizing::{
    ColumnSizingMode, PositionedTable, RowHeightDistribution, position_table,
};
use crate::renderer::table_layout::splitting::{
    CellLineSlice, SplitConfig, split_table_across_pages,
};
use crate::units::{ColorRef, HwpUnit, Margins};

#[allow(clippy::too_many_arguments)]
fn make_cell(
    col: u16,
    row: u16,
    col_span: u16,
    row_span: u16,
    width_px: f64,
    height_px: f64,
    is_header: bool,
    border_fill_id: u16,
) -> TableCell {
    TableCell {
        col,
        row,
        col_span,
        row_span,
        width: HwpUnit::from_px(width_px),
        height: HwpUnit::from_px(height_px),
        border_fill_id,
        margin: Margins::uniform(HwpUnit::ZERO),
        vertical_align: crate::model::table::VerticalAlign::Center,
        is_header,
        formula: None,
        paragraphs: Vec::new(),
    }
}

fn make_table(row_count: u16, col_count: u16, rows: Vec<TableRow>) -> Table {
    let mut table = Table::new_grid(1, row_count, col_count, HwpUnit::from_px(500.0));
    table.rows = rows;
    table.cell_spacing = HwpUnit::ZERO;
    table
}

fn build_nested_financial_header_table() -> (PositionedTable, Vec<String>) {
    // 3-row nested header + 2 body rows, 5 columns:
    // Row 0: [col 0, rowspan=3: "항목"] [col 1..5, colspan=4: "2025년 실적"]
    // Row 1:                            [col 1..3, colspan=2: "상반기"] [col 3..5, colspan=2: "하반기"]
    // Row 2:                            [col 1: "Q1"] [col 2: "Q2"] [col 3: "Q3"] [col 4: "Q4"]
    // Row 3: [col 0: "매출액"] [100] [200] [300] [400]
    // Row 4: [col 0: "영업이익"] [10] [20] [30] [40]
    let rows = vec![
        TableRow {
            cells: vec![
                make_cell(0, 0, 1, 3, 100.0, 60.0, true, 1),
                make_cell(1, 0, 4, 1, 400.0, 20.0, true, 1),
            ],
        },
        TableRow {
            cells: vec![
                make_cell(1, 1, 2, 1, 200.0, 20.0, true, 1),
                make_cell(3, 1, 2, 1, 200.0, 20.0, true, 1),
            ],
        },
        TableRow {
            cells: vec![
                make_cell(1, 2, 1, 1, 100.0, 20.0, true, 1),
                make_cell(2, 2, 1, 1, 100.0, 20.0, true, 1),
                make_cell(3, 2, 1, 1, 100.0, 20.0, true, 1),
                make_cell(4, 2, 1, 1, 100.0, 20.0, true, 1),
            ],
        },
        TableRow {
            cells: vec![
                make_cell(0, 3, 1, 1, 100.0, 24.0, true, 1),
                make_cell(1, 3, 1, 1, 100.0, 24.0, false, 1),
                make_cell(2, 3, 1, 1, 100.0, 24.0, false, 1),
                make_cell(3, 3, 1, 1, 100.0, 24.0, false, 1),
                make_cell(4, 3, 1, 1, 100.0, 24.0, false, 1),
            ],
        },
        TableRow {
            cells: vec![
                make_cell(0, 4, 1, 1, 100.0, 24.0, true, 1),
                make_cell(1, 4, 1, 1, 100.0, 24.0, false, 1),
                make_cell(2, 4, 1, 1, 100.0, 24.0, false, 1),
                make_cell(3, 4, 1, 1, 100.0, 24.0, false, 1),
                make_cell(4, 4, 1, 1, 100.0, 24.0, false, 1),
            ],
        },
    ];
    let labels = vec![
        "항목".to_string(),
        "2025년 실적".to_string(),
        "상반기".to_string(),
        "하반기".to_string(),
        "Q1".to_string(),
        "Q2".to_string(),
        "Q3".to_string(),
        "Q4".to_string(),
        "매출액".to_string(),
        "100".to_string(),
        "200".to_string(),
        "300".to_string(),
        "400".to_string(),
        "영업이익".to_string(),
        "10".to_string(),
        "20".to_string(),
        "30".to_string(),
        "40".to_string(),
    ];

    let table = make_table(5, 5, rows);
    let grid = TableGrid::from_table(&table, 0).expect("valid nested header grid");
    let positioned = position_table(
        grid,
        &[],
        &[],
        500.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );
    (positioned, labels)
}

fn solid_bf(id: u16, mm: f64, color: ColorRef) -> RichBorderFill {
    let edge = RichBorderEdge::solid(HwpUnit::from_mm(mm), color);
    RichBorderFill {
        id,
        left: edge,
        right: edge,
        top: edge,
        bottom: edge,
        ..RichBorderFill::default()
    }
}

// ---------------------------------------------------------------------------
// Header Hierarchy Tests (Tests 1-3)
// ---------------------------------------------------------------------------

#[test]
fn test_multi_row_nested_header_hierarchy_paths_and_tree() {
    let (positioned, labels) = build_nested_financial_header_table();
    let hierarchy = HeaderHierarchy::resolve(&positioned.grid, &labels);

    assert_eq!(hierarchy.header_row_count, 3);
    assert_eq!(hierarchy.max_depth(), 3);
    assert_eq!(hierarchy.column_paths.len(), 5);

    assert_eq!(hierarchy.column_path(0).unwrap().joined_path(" > "), "항목");
    assert_eq!(
        hierarchy.column_path(1).unwrap().joined_path(" > "),
        "2025년 실적 > 상반기 > Q1"
    );
    assert_eq!(
        hierarchy.column_path(2).unwrap().joined_path(" > "),
        "2025년 실적 > 상반기 > Q2"
    );
    assert_eq!(
        hierarchy.column_path(3).unwrap().joined_path(" > "),
        "2025년 실적 > 하반기 > Q3"
    );
    assert_eq!(
        hierarchy.column_path(4).unwrap().joined_path(" > "),
        "2025년 실적 > 하반기 > Q4"
    );

    // Check parent-child hierarchy relationships.
    let root_perf = hierarchy.node_for_cell(1).expect("2025년 실적 node");
    assert_eq!(root_perf.level, 0);
    assert_eq!(root_perf.scope, HeaderScope::ColGroup);
    assert_eq!(root_perf.children_cell_indices, vec![2, 3]);
    assert!(!root_perf.is_leaf);

    let q3 = hierarchy.node_for_cell(6).expect("Q3 leaf node");
    assert_eq!(q3.level, 2);
    assert_eq!(q3.parent_cell_index, Some(3));
    assert_eq!(q3.scope, HeaderScope::Col);
    assert!(q3.is_leaf);
}

#[test]
fn test_header_accessibility_html_colgroup_and_pdf_th_maps() {
    let (positioned, labels) = build_nested_financial_header_table();
    let hierarchy = HeaderHierarchy::resolve_with_options(&positioned.grid, &labels, "fin", true);

    assert_eq!(hierarchy.row_header_col_count, 1);

    let html_map = hierarchy.build_html_header_map();
    let root_tag = html_map
        .iter()
        .find(|h| h.cell_index == 1)
        .unwrap()
        .to_opening_tag();
    assert!(root_tag.contains("id=\"fin-r0-c1\""));
    assert!(root_tag.contains("scope=\"colgroup\""));
    assert!(root_tag.contains("colspan=\"4\""));

    let q1_tag = html_map
        .iter()
        .find(|h| h.cell_index == 4)
        .unwrap()
        .to_opening_tag();
    assert!(q1_tag.contains("scope=\"col\""));
    assert!(q1_tag.contains("headers=\"fin-r0-c1 fin-r1-c1\""));

    let row_hdr_tag = html_map
        .iter()
        .find(|h| h.cell_index == 8)
        .unwrap()
        .to_opening_tag();
    assert!(row_hdr_tag.contains("scope=\"row\""));

    // Verify PDF/UA `/TH` structure fragments.
    let pdf_map = hierarchy.build_pdf_th_map();
    let pdf_root = pdf_map
        .iter()
        .find(|p| p.cell_index == 1)
        .unwrap()
        .to_pdf_dict_fragment();
    assert!(pdf_root.contains("/S /TH /ID (fin-r0-c1)"));
    assert!(pdf_root.contains("/Scope /Column"));
    assert!(pdf_root.contains("/ColSpan 4"));

    let pdf_q4 = pdf_map
        .iter()
        .find(|p| p.cell_index == 7)
        .unwrap()
        .to_pdf_dict_fragment();
    assert!(pdf_q4.contains("/Headers [(fin-r0-c1) (fin-r1-c3)]"));

    // Verify body cell binding includes both column hierarchy and row stub header IDs.
    let binding = hierarchy
        .data_binding_for_cell(9)
        .expect("data cell (r3, c1)");
    assert_eq!(
        binding.html_headers_attr(),
        "fin-r0-c1 fin-r1-c1 fin-r2-c1 fin-r3-c0"
    );
}

#[test]
fn test_header_repeat_budget_full_trim_and_suppress() {
    let (positioned, labels) = build_nested_financial_header_table();
    let hierarchy = HeaderHierarchy::resolve(&positioned.grid, &labels);
    // Header rows 0..3 have height 20 + 20 + 20 = 60px.

    // 1. Generous page height (300px, ratio 0.45 => 135px budget): repeats full 3-row header.
    let full_plan =
        hierarchy.plan_repeated_headers(&positioned, 300.0, &HeaderRepeatBudget::default());
    assert!(!full_plan.suppressed);
    assert!(!full_plan.trimmed_to_leaf_rows);
    assert_eq!(full_plan.repeated_row_range, 0..3);
    assert!((full_plan.repeated_height_px - 60.0).abs() < 1e-3);

    // 2. Tight page height (100px, ratio 0.45 => 45px budget) with trimming allowed:
    //    trims to rows 1..3 (40px <= 45px).
    let trimmed_plan =
        hierarchy.plan_repeated_headers(&positioned, 100.0, &HeaderRepeatBudget::default());
    assert!(!trimmed_plan.suppressed);
    assert!(trimmed_plan.trimmed_to_leaf_rows);
    assert_eq!(trimmed_plan.repeated_row_range, 1..3);
    assert!((trimmed_plan.repeated_height_px - 40.0).abs() < 1e-3);

    // 3. Trimming disabled under tight budget: suppresses repetition cleanly.
    let no_trim_budget = HeaderRepeatBudget {
        allow_partial_header_trim: false,
        ..HeaderRepeatBudget::default()
    };
    let suppressed_plan = hierarchy.plan_repeated_headers(&positioned, 100.0, &no_trim_budget);
    assert!(suppressed_plan.suppressed);
    assert!(suppressed_plan.repeated_row_range.is_empty());
    assert!(suppressed_plan.repeated_cell_indices.is_empty());
}

// ---------------------------------------------------------------------------
// Cross-Page Merge, Continuation Marker & Footnote Bubbling Tests (Tests 4-6)
// ---------------------------------------------------------------------------

#[test]
fn test_continuation_marker_styles_korean_english_numbered_and_custom() {
    assert_eq!(
        ContinuationMarkerStyle::Korean.format_heading("제1항 예산", 2, 3),
        "제1항 예산 (계속)"
    );
    assert_eq!(
        ContinuationMarkerStyle::Korean.format_heading("", 2, 3),
        "(계속)"
    );
    assert_eq!(
        ContinuationMarkerStyle::English.format_heading("Revenue", 2, 3),
        "Revenue (continued)"
    );
    assert_eq!(
        ContinuationMarkerStyle::KoreanNumbered.format_heading("사업비", 2, 3),
        "사업비 (계속 2/3)"
    );
    let custom = ContinuationMarkerStyle::Custom("{label} [Page {part} of {parts}]".to_string());
    assert_eq!(
        custom.format_heading("Balance Sheet", 3, 4),
        "Balance Sheet [Page 3 of 4]"
    );
}

#[test]
fn test_cross_page_merge_balances_content_and_redistributes_split_row_heights() {
    // 1 header row (20px) + 6 body rows (each 30px).
    // Col 0 has a 6-row vertically merged cell spanning rows 1..7 (cell_index = 2).
    // Col 1 has 6 individual cells.
    let mut rows = vec![TableRow {
        cells: vec![
            make_cell(0, 0, 1, 1, 150.0, 20.0, true, 1),
            make_cell(1, 0, 1, 1, 250.0, 20.0, true, 1),
        ],
    }];
    for r in 1..7u16 {
        let mut cells = Vec::new();
        if r == 1 {
            cells.push(make_cell(0, 1, 1, 6, 150.0, 180.0, false, 1));
        }
        cells.push(make_cell(1, r, 1, 1, 250.0, 30.0, false, 1));
        rows.push(TableRow { cells });
    }

    let table = make_table(7, 2, rows);
    let grid = TableGrid::from_table(&table, 0).expect("merged table grid");
    let positioned = position_table(
        grid,
        &[],
        &[],
        400.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );

    // Split across 2 pages using RowBreak with straddling spans split cleanly.
    let cell_lines: Vec<CellLineSlice> = positioned
        .grid
        .cells
        .iter()
        .map(|c| {
            if c.row_span > 1 {
                CellLineSlice::new(vec![16.0; 12]) // 12 lines = 192px > 180px
            } else {
                CellLineSlice::new(vec![14.0])
            }
        })
        .collect();
    let split_cfg = SplitConfig {
        break_mode: CellBreakMode::RowBreak,
        repeat_header: true,
        first_page_available_height: 115.0, // header (20) + 3 rows (90) = 110px
        continuation_page_height: 150.0,
        row_break_split_straddling_spans: true,
        close_split_borders: false,
        max_header_page_ratio: 0.5,
    };
    let split_res = split_table_across_pages(&positioned, &cell_lines, &split_cfg);
    assert_eq!(split_res.slices.len(), 2);

    let merged_cell_idx = positioned
        .grid
        .cells
        .iter()
        .find(|c| c.row_span == 6)
        .unwrap()
        .cell_index;

    let contents = vec![MergedCellContentInput {
        cell_index: merged_cell_idx,
        label: "세부 내역".to_string(),
        line_heights: vec![16.0; 12],
        footnotes: Vec::new(),
    }];
    let merge_cfg = CrossPageMergeConfig {
        marker_style: ContinuationMarkerStyle::Korean,
        marker_placement: ContinuationMarkerPlacement::Both,
        marker_height_px: 14.0,
        ..CrossPageMergeConfig::default()
    };

    let balanced =
        balance_cross_page_merges(&positioned, &split_res.slices, &contents, 200.0, &merge_cfg);

    assert_eq!(balanced.total_continued_cells, 1);
    assert_eq!(balanced.pages.len(), 2);

    let frag_p1 = balanced.pages[0]
        .fragments
        .iter()
        .find(|f| f.cell_index == merged_cell_idx)
        .expect("merged cell fragment on page 1");
    let frag_p2 = balanced.pages[1]
        .fragments
        .iter()
        .find(|f| f.cell_index == merged_cell_idx)
        .expect("merged cell fragment on page 2");

    assert_eq!(frag_p1.part_index, 1);
    assert_eq!(frag_p1.total_parts, 2);
    assert_eq!(frag_p1.top_continuation_marker, None);
    assert_eq!(
        frag_p1.bottom_continuation_marker.as_deref(),
        Some("(계속)")
    );

    assert_eq!(frag_p2.part_index, 2);
    assert_eq!(frag_p2.total_parts, 2);
    assert_eq!(
        frag_p2.top_continuation_marker.as_deref(),
        Some("세부 내역 (계속)")
    );
    assert_eq!(frag_p2.bottom_continuation_marker, None);

    // Balanced line ranges partition all 12 lines contiguously with zero loss or duplication.
    assert_eq!(frag_p1.line_range.start, 0);
    assert_eq!(frag_p1.line_range.end, frag_p2.line_range.start);
    assert_eq!(frag_p2.line_range.end, 12);
    assert!(frag_p1.line_range.len() >= 4 && frag_p2.line_range.len() >= 4);

    // Marker + balanced lines exceed 90px original fragment height => split rows redistributed!
    assert!(
        !balanced.pages[0].row_height_adjustments.is_empty()
            || !balanced.pages[1].row_height_adjustments.is_empty()
    );
}

#[test]
fn test_cross_page_merge_bubbles_cell_footnotes_to_containing_page_bottom() {
    let mut rows = vec![TableRow {
        cells: vec![
            make_cell(0, 0, 1, 1, 200.0, 20.0, true, 1),
            make_cell(1, 0, 1, 1, 200.0, 20.0, true, 1),
        ],
    }];
    for r in 1..5u16 {
        let mut cells = Vec::new();
        if r == 1 {
            cells.push(make_cell(0, 1, 1, 4, 200.0, 160.0, false, 1));
        }
        cells.push(make_cell(1, r, 1, 1, 200.0, 40.0, false, 1));
        rows.push(TableRow { cells });
    }
    let table = make_table(5, 2, rows);
    let grid = TableGrid::from_table(&table, 0).unwrap();
    let positioned = position_table(
        grid,
        &[],
        &[],
        400.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );
    let split_cfg = SplitConfig {
        break_mode: CellBreakMode::RowBreak,
        repeat_header: true,
        first_page_available_height: 105.0, // header (20) + 2 rows (80)
        continuation_page_height: 150.0,
        row_break_split_straddling_spans: true,
        close_split_borders: false,
        max_header_page_ratio: 0.5,
    };
    let split_res = split_table_across_pages(&positioned, &[], &split_cfg);
    assert_eq!(split_res.slices.len(), 2);

    let merged_idx = positioned
        .grid
        .cells
        .iter()
        .find(|c| c.row_span == 4)
        .unwrap()
        .cell_index;

    let contents = vec![MergedCellContentInput {
        cell_index: merged_idx,
        label: "자산".to_string(),
        line_heights: vec![14.0; 6],
        footnotes: vec![
            CellFootnote {
                footnote_id: 1,
                marker: "주1)".to_string(),
                body_text: "연결재무제표 기준".to_string(),
                height_px: 18.0,
                source_cell_index: merged_idx,
                source_row: 1,
                anchor_line_index: 1, // falls in page 1
            },
            CellFootnote {
                footnote_id: 2,
                marker: "주2)".to_string(),
                body_text: "외화환산손익 포함".to_string(),
                height_px: 20.0,
                source_cell_index: merged_idx,
                source_row: 3,
                anchor_line_index: 5, // falls in page 2
            },
        ],
    }];

    let res = balance_cross_page_merges(
        &positioned,
        &split_res.slices,
        &contents,
        240.0,
        &CrossPageMergeConfig::default(),
    );

    assert_eq!(res.total_bubbled_footnotes, 2);
    assert!(res.deferred_footnotes.is_empty());
    assert_eq!(res.pages[0].bubbled_footnotes.len(), 1);
    assert_eq!(res.pages[0].bubbled_footnotes[0].footnote.footnote_id, 1);
    assert!((res.pages[0].footnote_area_height_px - 28.0).abs() < 1e-6); // 10 separator + 18

    assert_eq!(res.pages[1].bubbled_footnotes.len(), 1);
    assert_eq!(res.pages[1].bubbled_footnotes[0].footnote.footnote_id, 2);
    assert!((res.pages[1].footnote_area_height_px - 30.0).abs() < 1e-6); // 10 separator + 20
}

// ---------------------------------------------------------------------------
// Cell Reflow: Shrink-to-Fit, Vertical Distribution & Decimal Alignment (Tests 7-11)
// ---------------------------------------------------------------------------

#[test]
fn test_shrink_to_fit_binary_search_convergence_and_min_font_floor() {
    let cfg = ShrinkToFitConfig {
        min_font_pt: 6.0,
        tolerance_pt: 0.02,
        ..ShrinkToFitConfig::default()
    };

    // Linear width model: 10.0 * font_pt wide, 1.4 * font_pt tall.
    // Box = 80px wide x 30px tall => exact fit at 8.0 pt.
    let res = solve_shrink_to_fit(12.0, 80.0, 30.0, &cfg, |pt| (10.0 * pt, 1.4 * pt));
    assert!(res.fits_within_box);
    assert!(!res.clamped_to_min_font);
    assert!(res.solved_font_pt <= 8.0 + 1e-6);
    assert!(res.solved_font_pt >= 7.98);
    assert!(res.iterations > 0);

    // Already fits at initial size => zero binary search iterations.
    let fast = solve_shrink_to_fit(10.0, 200.0, 40.0, &cfg, |pt| (10.0 * pt, 1.4 * pt));
    assert_eq!(fast.iterations, 0);
    assert!((fast.solved_font_pt - 10.0).abs() < 1e-9);
    assert!((fast.scale_factor - 1.0).abs() < 1e-9);

    // Extreme overflow clamps cleanly at `min_font_pt` and applies optional horizontal squeeze.
    let squeeze_cfg = ShrinkToFitConfig {
        min_font_pt: 6.0,
        allow_horizontal_squeeze: true,
        min_ratio_percent: 70,
        ..cfg
    };
    let clamped = solve_shrink_to_fit(12.0, 45.0, 30.0, &squeeze_cfg, |pt| (10.0 * pt, 1.4 * pt));
    assert!(clamped.clamped_to_min_font);
    assert!((clamped.solved_font_pt - 6.0).abs() < 1e-9);
    assert_eq!(clamped.ratio_percent, 75); // 45 / 60 = 75%
    assert!(clamped.fits_within_box);
}

#[test]
fn test_shrink_to_fit_text_korean_financial_cell() {
    let text = "대한민국 기획재정부 2025년도 일반회계 세입세출 예산안 총괄표";
    let cfg = ShrinkToFitConfig {
        min_font_pt: 5.5,
        tolerance_pt: 0.05,
        ..ShrinkToFitConfig::default()
    };
    let res = solve_shrink_to_fit_text(text, 12.0, 1.35, 110.0, 38.0, &cfg);
    assert!(res.fits_within_box);
    assert!(res.solved_font_pt < 12.0);
    assert!(res.solved_font_pt >= 5.5);
    assert!(res.fitted_height_px <= 38.0 + 1e-4);
}

#[test]
fn test_vertical_distribution_top_center_bottom_and_justify() {
    let lines = [12.0, 14.0, 12.0]; // sum = 38.0 inside 100.0 => slack = 62.0

    let top = distribute_lines_vertically(100.0, &lines, CellVerticalDistribution::Top);
    assert!((top.placements[0].y_offset - 0.0).abs() < 1e-6);
    assert!((top.placements[2].y_offset - 26.0).abs() < 1e-6);
    assert!((top.inter_line_extra_gap - 0.0).abs() < 1e-6);

    let center = distribute_lines_vertically(100.0, &lines, CellVerticalDistribution::Center);
    assert!((center.placements[0].y_offset - 31.0).abs() < 1e-6);

    let bottom = distribute_lines_vertically(100.0, &lines, CellVerticalDistribution::Bottom);
    assert!((bottom.placements[0].y_offset - 62.0).abs() < 1e-6);
    assert!((bottom.placements[2].y_offset + bottom.placements[2].height - 100.0).abs() < 1e-6);

    let justify = distribute_lines_vertically(100.0, &lines, CellVerticalDistribution::Justify);
    assert!((justify.placements[0].y_offset - 0.0).abs() < 1e-6);
    assert!((justify.inter_line_extra_gap - 31.0).abs() < 1e-6);
    assert!((justify.placements[1].y_offset - 43.0).abs() < 1e-6);
    assert!((justify.placements[2].y_offset + justify.placements[2].height - 100.0).abs() < 1e-6);
    assert!((justify.overflow_px - 0.0).abs() < 1e-6);
}

#[test]
fn test_decimal_column_aligns_decimal_point_across_all_financial_cells() {
    let cells = vec![
        DecimalColumnCellInput {
            row: 0,
            cell_index: 0,
            text: "1,234.56".to_string(),
            font_size_px: 12.0,
        },
        DecimalColumnCellInput {
            row: 1,
            cell_index: 1,
            text: "-42.5".to_string(),
            font_size_px: 12.0,
        },
        DecimalColumnCellInput {
            row: 2,
            cell_index: 2,
            text: "(1,234.50)".to_string(),
            font_size_px: 12.0,
        },
        DecimalColumnCellInput {
            row: 3,
            cell_index: 3,
            text: "₩12,500".to_string(),
            font_size_px: 12.0,
        },
        DecimalColumnCellInput {
            row: 4,
            cell_index: 4,
            text: "12.375%".to_string(),
            font_size_px: 12.0,
        },
        DecimalColumnCellInput {
            row: 5,
            cell_index: 5,
            text: ".75".to_string(),
            font_size_px: 12.0,
        },
        DecimalColumnCellInput {
            row: 6,
            cell_index: 6,
            text: "—".to_string(),
            font_size_px: 12.0,
        },
    ];

    let sol = solve_decimal_column_default(&cells, 140.0, &DecimalAlignConfig::default());
    assert!(sol.min_required_column_width_px <= 140.0);

    // Every numeric cell shares the exact same decimal X coordinate.
    for p in &sol.placements[..6] {
        assert!(p.is_numeric, "row {} should be numeric", p.row);
        assert!(
            (p.decimal_x_px.unwrap() - sol.decimal_axis_x_px).abs() < 1e-9,
            "decimal axis mismatch on row {}",
            p.row
        );
        assert!(
            ((p.text_x_px + p.integer_width_px) - sol.decimal_axis_x_px).abs() < 1e-9,
            "integer end must land exactly on decimal axis for row {}",
            p.row
        );
        assert!(!p.overflows_column);
    }

    // Non-numeric dash cell falls back without a decimal anchor.
    assert!(!sol.placements[6].is_numeric);
    assert_eq!(sol.placements[6].decimal_x_px, None);
}

#[test]
fn test_decimal_parser_european_comma_and_rejects_dates_and_versions() {
    let euro = parse_decimal_cell("€1.234,50", ',');
    assert!(euro.is_numeric);
    assert_eq!(euro.integer_part, "€1.234");
    assert_eq!(euro.decimal_and_suffix, ",50");
    assert!(euro.has_explicit_decimal);

    let paren_int = parse_decimal_cell("(500)", '.');
    assert!(paren_int.is_numeric);
    assert_eq!(paren_int.integer_part, "(500");
    assert_eq!(paren_int.decimal_and_suffix, ")");
    assert!(!paren_int.has_explicit_decimal);

    assert!(!parse_decimal_cell("2025-12-31", '.').is_numeric);
    assert!(!parse_decimal_cell("1.2.3", '.').is_numeric);
    assert!(!parse_decimal_cell("합계", '.').is_numeric);
}

// ---------------------------------------------------------------------------
// Zero-Alloc SoA Collinear Border Batcher Tests (Tests 12-15)
// ---------------------------------------------------------------------------

fn build_uniform_grid_table(nrows: usize, ncols: usize) -> PositionedTable {
    let mut rows = Vec::with_capacity(nrows);
    for r in 0..nrows {
        let mut cells = Vec::with_capacity(ncols);
        for c in 0..ncols {
            cells.push(make_cell(c as u16, r as u16, 1, 1, 50.0, 18.0, r == 0, 1));
        }
        rows.push(TableRow { cells });
    }
    let table = make_table(nrows as u16, ncols as u16, rows);
    let grid = TableGrid::from_table(&table, 0).expect("valid uniform grid");
    position_table(
        grid,
        &[],
        &[],
        (ncols as f64) * 50.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
}

#[test]
fn test_soa_border_batcher_1000_row_table_reduces_draw_calls_by_over_20x() {
    let positioned = build_uniform_grid_table(1_000, 10);
    let bf = solid_bf(1, 0.2, ColorRef::BLACK);

    let (cmds, stats) = emit_batched_table_borders(
        &positioned,
        0.0,
        0.0,
        |_| bf.clone(),
        Some(&bf),
        &BorderBatchConfig::default(),
    );

    // Elementary edges: 1,001 * 10 horizontal + 1,000 * 11 vertical = 21,010.
    assert_eq!(stats.raw_elementary_edges, 21_010);
    // Coalesced runs: 1,001 horizontal lines + 11 vertical lines = 1,012.
    assert_eq!(stats.coalesced_horizontal_runs, 1_001);
    assert_eq!(stats.coalesced_vertical_runs, 11);
    assert_eq!(stats.coalesced_total_runs, 1_012);
    assert_eq!(stats.emitted_paint_commands, 1_012);
    assert_eq!(cmds.len(), 1_012);
    // Reduction ratio ~20.76x (exceeds 5-10x target comfortably!).
    assert!(stats.reduction_ratio() > 20.0);
}

#[test]
fn test_soa_border_batcher_zero_alloc_reuse_across_multiple_tables() {
    let table_a = build_uniform_grid_table(120, 8);
    let table_b = build_uniform_grid_table(100, 6);
    let edge = RichBorderEdge::solid(HwpUnit::from_mm(0.25), ColorRef::rgb(30, 40, 50));
    let edges = CellBorderEdges::uniform(edge);

    // Pre-size once, then reuse across repeated tables without growing capacity.
    let mut batcher = SoaBorderBatcher::with_capacity(256, 1_024);
    let mut out = Vec::with_capacity(256);
    let cfg = BorderBatchConfig::default();

    batcher.batch_table_from_edges_into(&table_a, 0.0, 0.0, |_| edges, Some(edges));
    batcher.emit_paint_commands_into(&cfg, &mut out);

    let cap_runs = batcher.run_capacity();
    let cap_cells = batcher.cell_scratch_capacity();
    let cap_cmds = out.capacity();

    for _ in 0..4 {
        out.clear();
        let stats =
            batcher.batch_table_from_edges_into(&table_b, 10.0, 20.0, |_| edges, Some(edges));
        let emit_stats = batcher.emit_paint_commands_into(&cfg, &mut out);
        assert_eq!(stats.coalesced_horizontal_runs, 101);
        assert_eq!(stats.coalesced_vertical_runs, 7);
        assert_eq!(emit_stats.emitted_paint_commands, 108);
        assert_eq!(batcher.run_capacity(), cap_runs);
        assert_eq!(batcher.cell_scratch_capacity(), cap_cells);
        assert_eq!(out.capacity(), cap_cmds);
    }
}

#[test]
fn test_soa_border_batcher_skips_merged_cell_interiors_and_handles_double_borders() {
    // 3x3 table with a 2x2 merged block at (0..2, 0..2), plus DoubleSlim outer/accent borders.
    let rows = vec![
        TableRow {
            cells: vec![
                make_cell(0, 0, 2, 2, 100.0, 40.0, true, 2),
                make_cell(2, 0, 1, 1, 50.0, 20.0, false, 1),
            ],
        },
        TableRow {
            cells: vec![make_cell(2, 1, 1, 1, 50.0, 20.0, false, 1)],
        },
        TableRow {
            cells: vec![
                make_cell(0, 2, 1, 1, 50.0, 20.0, false, 1),
                make_cell(1, 2, 1, 1, 50.0, 20.0, false, 1),
                make_cell(2, 2, 1, 1, 50.0, 20.0, false, 1),
            ],
        },
    ];
    let table = make_table(3, 3, rows);
    let grid = TableGrid::from_table(&table, 0).unwrap();
    let positioned = position_table(
        grid,
        &[],
        &[],
        150.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );

    let thin_bf = solid_bf(1, 0.2, ColorRef::BLACK);
    let double_edge = RichBorderEdge {
        style: ModelBorderStyle::DoubleSlim,
        width: HwpUnit::from_mm(0.5),
        color: ColorRef::rgb(0, 51, 102),
    };
    let double_bf = RichBorderFill {
        id: 2,
        left: double_edge,
        right: double_edge,
        top: double_edge,
        bottom: double_edge,
        ..RichBorderFill::default()
    };

    let (cmds, stats) = emit_batched_table_borders(
        &positioned,
        0.0,
        0.0,
        |id| {
            if id == 2 {
                double_bf.clone()
            } else {
                thin_bf.clone()
            }
        },
        None,
        &BorderBatchConfig::default(),
    );

    // Interior edges inside the 2x2 merged block (row=1 cols 0..2 and col=1 rows 0..2) must NOT appear!
    // Total elementary edges in unmerged 3x3 = 4*3 + 3*4 = 24; 2x2 merge removes 2 H + 2 V = 4 => 20.
    assert_eq!(stats.raw_elementary_edges, 20);
    // DoubleSlim emits 2 parallel StrokeLine commands per run, so emitted_paint_commands > coalesced_total_runs.
    assert!(stats.emitted_paint_commands > stats.coalesced_total_runs);
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::StrokeLine {
            border_style: PaintBorderStyle::DoubleSlim,
            ..
        }
    )));
}

#[test]
fn test_soa_border_batcher_arbitrary_segment_coalesce_in_place() {
    let mut batcher = SoaBorderBatcher::new();
    let solid = RichBorderEdge::solid(HwpUnit::from_mm(0.2), ColorRef::BLACK);
    let accent = RichBorderEdge::solid(HwpUnit::from_mm(0.5), ColorRef::rgb(200, 0, 0));

    // Push out-of-order contiguous horizontal segments along y = 10.0.
    batcher.push_segment(100.0, 10.0, 150.0, 10.0, solid, false);
    batcher.push_segment(0.0, 10.0, 50.0, 10.0, solid, false);
    batcher.push_segment(50.0, 10.0, 100.0, 10.0, solid, false);
    // Different style contiguous segment must stay distinct.
    batcher.push_segment(150.0, 10.0, 200.0, 10.0, accent, false);
    // Vertical contiguous segments along x = 50.0.
    batcher.push_segment(50.0, 40.0, 50.0, 80.0, solid, false);
    batcher.push_segment(50.0, 0.0, 50.0, 40.0, solid, false);

    let stats = batcher.coalesce_in_place(1e-4);
    assert_eq!(stats.raw_elementary_edges, 6);
    assert_eq!(stats.coalesced_horizontal_runs, 2); // [0..150] solid + [150..200] accent
    assert_eq!(stats.coalesced_vertical_runs, 1); // [0..80] solid
    assert_eq!(stats.coalesced_total_runs, 3);
}

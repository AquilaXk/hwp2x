use super::*;
use crate::model::{DocInfo, Paragraph, Table};
use crate::units::{ColorRef, HwpUnit};

fn build_table(headers: &[&str], rows: &[&[&str]]) -> Table {
    let cols = headers.len();
    let total_rows = 1 + rows.len();
    let mut table = Table::new_grid(1, total_rows as u16, cols as u16, HwpUnit::from_mm(160.0));
    for (c, h) in headers.iter().enumerate() {
        if let Some(cell) = table.cell_mut(0, c) {
            cell.paragraphs = vec![Paragraph::from_text(*h)];
            cell.is_header = true;
        }
    }
    for (r_idx, row) in rows.iter().enumerate() {
        for (c, val) in row.iter().enumerate() {
            if let Some(cell) = table.cell_mut(r_idx + 1, c) {
                cell.paragraphs = vec![Paragraph::from_text(*val)];
                cell.is_header = false;
            }
        }
    }
    table
}

// ===========================================================================
// 1. Pivot Table Aggregation Engine Tests
// ===========================================================================

#[test]
fn pivot_sum_avg_count_min_max_stddev_and_totals() {
    let src = build_table(
        &["지역", "분기", "매출"],
        &[
            &["서울", "Q1", "100"],
            &["서울", "Q1", "200"],
            &["서울", "Q2", "300"],
            &["부산", "Q1", "400"],
            &["부산", "Q2", "500"],
            &["부산", "Q2", "700"],
        ],
    );

    // SUM with row, col, and grand totals
    let spec_sum = PivotSpec {
        row_fields: vec!["지역".to_string()],
        col_fields: vec!["분기".to_string()],
        value_field: "매출".to_string(),
        agg: PivotAgg::Sum,
        show_row_totals: true,
        show_col_totals: true,
        show_grand_total: true,
    };
    let mut doc_info = DocInfo::default();
    let res = build_pivot_table_with_options(
        &src,
        &spec_sum,
        &PivotRenderOptions::default(),
        Some(&mut doc_info),
    )
    .expect("pivot sum should succeed");

    assert_eq!(res.row_keys, vec![vec!["부산"], vec!["서울"]]);
    assert_eq!(res.col_keys, vec![vec!["Q1"], vec!["Q2"]]);
    assert_eq!(
        res.cell_values[&(vec!["서울".into()], vec!["Q1".into()])],
        300.0
    );
    assert_eq!(
        res.cell_values[&(vec!["서울".into()], vec!["Q2".into()])],
        300.0
    );
    assert_eq!(
        res.cell_values[&(vec!["부산".into()], vec!["Q1".into()])],
        400.0
    );
    assert_eq!(
        res.cell_values[&(vec!["부산".into()], vec!["Q2".into()])],
        1200.0
    );
    assert_eq!(res.row_totals[&vec!["서울".into()]], 600.0);
    assert_eq!(res.row_totals[&vec!["부산".into()]], 1600.0);
    assert_eq!(res.col_totals[&vec!["Q1".into()]], 700.0);
    assert_eq!(res.col_totals[&vec!["Q2".into()]], 1500.0);
    assert_eq!(res.grand_total_value, Some(2200.0));

    // Rendered table layout: 1 header + 2 data rows + 1 grand total = 4 rows, 4 cols
    assert_eq!(res.table.row_count, 4);
    assert_eq!(res.table.col_count, 4);
    assert_eq!(res.table.cell(0, 0).unwrap().plain_text(), "지역");
    assert_eq!(res.table.cell(0, 1).unwrap().plain_text(), "Q1");
    assert_eq!(res.table.cell(0, 2).unwrap().plain_text(), "Q2");
    assert_eq!(res.table.cell(0, 3).unwrap().plain_text(), "합계");
    assert_eq!(res.table.cell(3, 0).unwrap().plain_text(), "총계");
    assert_eq!(res.table.cell(3, 3).unwrap().plain_text(), "2,200");

    // AVG
    let spec_avg = PivotSpec::new(
        vec!["지역".into()],
        vec!["분기".into()],
        "매출",
        PivotAgg::Avg,
    );
    let res_avg =
        build_pivot_table_with_options(&src, &spec_avg, &PivotRenderOptions::default(), None)
            .unwrap();
    assert!((res_avg.cell_values[&(vec!["서울".into()], vec!["Q1".into()])] - 150.0).abs() < 1e-9);
    assert!((res_avg.cell_values[&(vec!["부산".into()], vec!["Q2".into()])] - 600.0).abs() < 1e-9);
    // Grand avg across [100,200,300,400,500,700] = 2200 / 6
    assert!((res_avg.grand_total_value.unwrap() - (2200.0 / 6.0)).abs() < 1e-9);

    // COUNT
    let spec_cnt = PivotSpec::new(
        vec!["지역".into()],
        vec!["분기".into()],
        "매출",
        PivotAgg::Count,
    );
    let res_cnt =
        build_pivot_table_with_options(&src, &spec_cnt, &PivotRenderOptions::default(), None)
            .unwrap();
    assert_eq!(
        res_cnt.cell_values[&(vec!["서울".into()], vec!["Q1".into()])],
        2.0
    );
    assert_eq!(
        res_cnt.cell_values[&(vec!["부산".into()], vec!["Q1".into()])],
        1.0
    );
    assert_eq!(res_cnt.grand_total_value, Some(6.0));

    // MIN & MAX
    let spec_min = PivotSpec::new(vec!["지역".into()], vec![], "매출", PivotAgg::Min);
    let res_min =
        build_pivot_table_with_options(&src, &spec_min, &PivotRenderOptions::default(), None)
            .unwrap();
    assert_eq!(res_min.cell_values[&(vec!["서울".into()], vec![])], 100.0);
    assert_eq!(res_min.cell_values[&(vec!["부산".into()], vec![])], 400.0);

    let spec_max = PivotSpec::new(vec!["지역".into()], vec![], "매출", PivotAgg::Max);
    let res_max =
        build_pivot_table_with_options(&src, &spec_max, &PivotRenderOptions::default(), None)
            .unwrap();
    assert_eq!(res_max.cell_values[&(vec!["서울".into()], vec![])], 300.0);
    assert_eq!(res_max.cell_values[&(vec!["부산".into()], vec![])], 700.0);

    // STDDEV (sample stddev of [100, 200] = sqrt(5000) ≈ 70.710678, single value [300] = 0.0)
    let spec_sd = PivotSpec::new(
        vec!["지역".into()],
        vec!["분기".into()],
        "매출",
        PivotAgg::StdDev,
    );
    let res_sd =
        build_pivot_table_with_options(&src, &spec_sd, &PivotRenderOptions::default(), None)
            .unwrap();
    let expected_sd = 5000.0_f64.sqrt();
    assert!(
        (res_sd.cell_values[&(vec!["서울".into()], vec!["Q1".into()])] - expected_sd).abs() < 1e-9
    );
    assert!((res_sd.cell_values[&(vec!["서울".into()], vec!["Q2".into()])] - 0.0).abs() < 1e-9);
}

#[test]
fn pivot_multi_level_merged_headers_and_subtotals() {
    let dataset = TabularDataset::new(
        vec![
            "부서".into(),
            "팀".into(),
            "연도".into(),
            "분기".into(),
            "금액".into(),
        ],
        vec![
            vec![
                "개발".into(),
                "백엔드".into(),
                "2025".into(),
                "Q1".into(),
                "₩1,000".into(),
            ],
            vec![
                "개발".into(),
                "백엔드".into(),
                "2025".into(),
                "Q2".into(),
                "₩2,000".into(),
            ],
            vec![
                "개발".into(),
                "프론트".into(),
                "2025".into(),
                "Q1".into(),
                "₩1,500".into(),
            ],
            vec![
                "개발".into(),
                "프론트".into(),
                "2026".into(),
                "Q1".into(),
                "₩2,500".into(),
            ],
            vec![
                "영업".into(),
                "국내".into(),
                "2025".into(),
                "Q1".into(),
                "₩3,000".into(),
            ],
            vec![
                "영업".into(),
                "해외".into(),
                "2026".into(),
                "Q1".into(),
                "₩4,000".into(),
            ],
        ],
    );

    let spec = PivotSpec::new(
        vec!["부서".into(), "팀".into()],
        vec!["연도".into(), "분기".into()],
        "금액",
        PivotAgg::Sum,
    );
    let opts = PivotRenderOptions {
        number_format: NumberFormatSpec::Currency {
            symbol: "₩".into(),
            decimals: 0,
            prefix: true,
        },
        ..PivotRenderOptions::default()
    };

    let res = build_pivot_from_dataset(&dataset, &spec, &opts, None).unwrap();

    // 2 header rows: row 0 has merged "2025" spanning Q1 & Q2 (col_span=2) and "2026" (col_span=1)
    assert_eq!(res.header_row_count, 2);
    let row0 = &res.table.rows[0];
    let hdr_2025 = row0
        .cells
        .iter()
        .find(|c| c.plain_text() == "2025")
        .unwrap();
    assert_eq!(hdr_2025.col_span, 2);
    assert!(hdr_2025.is_header);

    // Row-field headers vertically span 2 header rows
    assert_eq!(res.table.cell(0, 0).unwrap().row_span, 2);
    assert_eq!(res.table.cell(0, 1).unwrap().row_span, 2);

    // Subtotals emitted for both "개발 소계" and "영업 소계"
    assert_eq!(res.subtotal_row_indices.len(), 2);
    let sub0_row = res.subtotal_row_indices[0];
    assert_eq!(
        res.table.cell(sub0_row, 0).unwrap().plain_text(),
        "개발 소계"
    );
    assert_eq!(res.table.cell(sub0_row, 0).unwrap().col_span, 2);
    // 개발 total = 1000 + 2000 + 1500 + 2500 = 7000
    assert_eq!(res.table.cell(sub0_row, 5).unwrap().plain_text(), "₩7,000");

    // Vertically merged outer row header "개발" spans its 2 team rows
    let first_data_row = res.header_row_count;
    assert_eq!(
        res.table.cell(first_data_row, 0).unwrap().plain_text(),
        "개발"
    );
    assert_eq!(res.table.cell(first_data_row, 0).unwrap().row_span, 2);

    // Grand total = 14,000
    let gt_row = res.grand_total_row_index.unwrap();
    assert_eq!(res.table.cell(gt_row, 5).unwrap().plain_text(), "₩14,000");
}

#[test]
fn pivot_rejects_unknown_field() {
    let src = build_table(&["A", "B"], &[&["x", "10"]]);
    let spec = PivotSpec::new(vec!["MISSING".into()], vec![], "B", PivotAgg::Sum);
    let err = build_pivot_table(&src, &spec).unwrap_err();
    assert!(err.to_string().contains("MISSING"));
}

// ===========================================================================
// 2. Korean Locale-Aware Multi-Key Sorter & Auto-Filter Tests
// ===========================================================================

#[test]
fn sort_korean_hangul_and_multi_key_numeric_currency_percent_stable() {
    let mut table = build_table(
        &["부서", "이름", "연봉", "달성률", "입사일"],
        &[
            &["영업팀", "하늘", "₩55,000", "85.5%", "2024년 5월 1일"],
            &["개발팀", "박민수", "60,000원", "120%", "2023-11-20"],
            &["개발팀", "가나다", "₩60,000", "95%", "2025.01.02"],
            &["개발팀", "김철수", "₩45,000", "110%", "2024/03/15"],
            &["기획팀", "나영희", "(10,000)", "50%", "2022년 12월 31일"],
            &["개발팀", "이영희", "60,000원", "120%", "2024-01-10"],
        ],
    );

    // Multi-key sort: Col 0 (KoreanLex Asc), Col 2 (Numeric Desc), Col 1 (KoreanLex Asc)
    let keys = vec![
        SortKey::asc(0, SortKind::KoreanLex),
        SortKey::desc(2, SortKind::Numeric),
        SortKey::asc(1, SortKind::KoreanLex),
    ];
    let report = sort_table(&mut table, &keys).expect("sort should succeed");
    assert_eq!(report.header_rows_preserved, 1);
    assert_eq!(report.sorted_row_count, 6);

    // Header row preserved untouched
    assert_eq!(table.cell(0, 0).unwrap().plain_text(), "부서");

    // Expected order:
    // 개발팀 (가 < 기 < 영):
    //   연봉 60,000원 tie broken by KoreanLex name: 가나다 < 박민수 < 이영희
    //   then 김철수 (45,000)
    // 기획팀: 나영희
    // 영업팀: 하늘
    let names: Vec<String> = (1..=6)
        .map(|r| table.cell(r, 1).unwrap().plain_text())
        .collect();
    assert_eq!(
        names,
        vec!["가나다", "박민수", "이영희", "김철수", "나영희", "하늘"]
    );

    // Row coordinates updated cleanly
    for (r, row) in table.rows.iter().enumerate() {
        for cell in &row.cells {
            assert_eq!(cell.row as usize, r);
        }
    }

    // Sort by Date Asc (mix of ISO, slash, dot, and Korean 년/월/일)
    let date_sorted = sorted_table(
        &table,
        &[SortKey::asc(4, SortKind::Date)],
        &SortOptions::default(),
    )
    .unwrap();
    let date_names: Vec<String> = (1..=6)
        .map(|r| date_sorted.cell(r, 1).unwrap().plain_text())
        .collect();
    assert_eq!(
        date_names,
        vec!["나영희", "박민수", "이영희", "김철수", "하늘", "가나다"]
    );

    // Sort by Percentage Desc (Auto mode)
    let pct_sorted = sorted_table(
        &table,
        &[SortKey::desc(3, SortKind::Auto)],
        &SortOptions::default(),
    )
    .unwrap();
    // Both 박민수 and 이영희 have 120%; stable sort preserves 박민수 before 이영희!
    assert_eq!(pct_sorted.cell(1, 1).unwrap().plain_text(), "박민수");
    assert_eq!(pct_sorted.cell(2, 1).unwrap().plain_text(), "이영희");
    assert_eq!(pct_sorted.cell(6, 1).unwrap().plain_text(), "나영희");
}

#[test]
fn sort_rejects_vertically_merged_body_cells() {
    let mut table = build_table(&["구분", "값"], &[&["A", "30"], &["A", "10"], &["B", "20"]]);
    // Simulate a vertical merge spanning rows 1..=2 in col 0
    table.cell_mut(1, 0).unwrap().row_span = 2;
    table.rows[2].cells.retain(|c| c.col != 0);

    let err = sort_table(&mut table, &[SortKey::asc(1, SortKind::Numeric)]).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("vertically merged body cell"),
        "expected clear vertical-merge error, got: {msg}"
    );
}

#[test]
fn auto_filter_all_predicates_and_subtable() {
    let table = build_table(
        &["부서", "직원", "점수", "비고"],
        &[
            &["개발팀", "김철수", "95", "우수"],
            &["개발팀", "이영희", "80", ""],
            &["영업팀", "박민수", "70", "보통"],
            &["기획팀", "김지훈", "95", "우수"],
            &["영업팀", "최유진", "60", ""],
        ],
    );

    // Equals
    assert_eq!(
        matching_row_indices(&table, &TableFilter::equals(0, "개발팀")).unwrap(),
        vec![1, 2]
    );
    // NotEquals
    assert_eq!(
        matching_row_indices(&table, &TableFilter::not_equals(0, "영업팀")).unwrap(),
        vec![1, 2, 4]
    );
    // Contains
    assert_eq!(
        matching_row_indices(&table, &TableFilter::contains(0, "영")).unwrap(),
        vec![3, 5]
    );
    // StartsWith
    assert_eq!(
        matching_row_indices(&table, &TableFilter::starts_with(1, "김")).unwrap(),
        vec![1, 4]
    );
    // GreaterThan
    assert_eq!(
        matching_row_indices(&table, &TableFilter::greater_than(2, 80.0)).unwrap(),
        vec![1, 4]
    );
    // Between (inclusive)
    assert_eq!(
        matching_row_indices(&table, &TableFilter::between(2, 70.0, 80.0)).unwrap(),
        vec![2, 3]
    );
    // InSet
    assert_eq!(
        matching_row_indices(&table, &TableFilter::in_set(0, ["기획팀", "영업팀"])).unwrap(),
        vec![3, 4, 5]
    );
    // TopN (top 2 values are both 95 -> rows 1 and 4; top 3 -> 95, 95, 80 -> rows 1, 2, 4)
    assert_eq!(
        matching_row_indices(&table, &TableFilter::top_n(2, 2)).unwrap(),
        vec![1, 4]
    );
    assert_eq!(
        matching_row_indices(&table, &TableFilter::top_n(2, 3)).unwrap(),
        vec![1, 2, 4]
    );
    // AboveAverage: mean = (95+80+70+95+60)/5 = 80.0 -> strictly above 80.0 => rows 1, 4
    assert_eq!(
        matching_row_indices(&table, &TableFilter::above_average(2)).unwrap(),
        vec![1, 4]
    );
    // NonBlank
    assert_eq!(
        matching_row_indices(&table, &TableFilter::non_blank(3)).unwrap(),
        vec![1, 3, 4]
    );

    // Filtered sub-table with composite AND filter
    let composite = TableFilter::and(vec![
        ColumnFilter::new(0, FilterPredicate::Equals("개발팀".into())),
        ColumnFilter::new(2, FilterPredicate::GreaterThan(85.0)),
    ]);
    let sub = filter_table(&table, &composite).unwrap();
    assert_eq!(sub.row_count, 2); // header + 1 matched row
    assert_eq!(sub.cell(0, 1).unwrap().plain_text(), "직원");
    assert_eq!(sub.cell(1, 1).unwrap().plain_text(), "김철수");
    assert_eq!(sub.cell(1, 1).unwrap().row, 1);
}

// ===========================================================================
// 3. Conditional Formatting Engine Tests
// ===========================================================================

#[test]
fn cond_format_3_color_scale_data_bars_icons_and_duplicates() {
    let mut table = build_table(
        &["코드", "점수", "증감", "등급"],
        &[
            &["A01", "0", "-50", "10"],
            &["A02", "50", "0", "50"],
            &["A01", "100", "100", "90"],
            &["A03", "25", "50", "50"],
        ],
    );
    let mut doc_info = DocInfo::default();

    let red = ColorRef::rgb(240, 80, 80);
    let yellow = ColorRef::rgb(255, 240, 120);
    let green = ColorRef::rgb(80, 200, 120);

    let rules = vec![
        // Duplicate values on col 0 ("A01" at rows 1 and 3)
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 0).unwrap(),
            ConditionalFormatKind::Highlight(HighlightRule {
                condition: HighlightCondition::DuplicateValues,
                style: CellStyleOverride::light_red_fill(),
            }),
        ),
        // 3-color gradient scale on col 1 (0 -> red, 50 -> yellow, 100 -> green, 25 -> midpoint red..yellow)
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 1).unwrap(),
            ConditionalFormatKind::ColorScale3(ColorScale3::new(red, yellow, green)),
        ),
        // Data bars on col 2 (range -50..100 -> axis at 1/3)
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 2).unwrap(),
            ConditionalFormatKind::DataBar(DataBarRule::new(ColorRef::rgb(70, 130, 220))),
        ),
        // Traffic light icons on col 3 (10 -> red, 50 -> yellow, 90 -> green)
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 3).unwrap(),
            ConditionalFormatKind::IconSet(IconSetRule {
                kind: IconSetKind::TrafficLights,
                reverse: false,
                thresholds: None,
                annotate_cell_text: true,
            }),
        ),
    ];

    let report = apply_conditional_formatting(&mut table, &mut doc_info, &rules)
        .expect("conditional formatting should apply");

    // Verify DuplicateValues highlighted rows 1 and 3, not 2 or 4
    let dup1 = report.get(1, 0).unwrap();
    assert_eq!(dup1.background_color, Some(ColorRef::rgb(255, 199, 206)));
    assert_eq!(dup1.bold, Some(true));
    assert!(report.get(2, 0).is_none());
    assert!(report.get(3, 0).is_some());
    assert!(report.get(4, 0).is_none());

    // Verify mutated cell border_fill_id resolves to the highlight background in DocInfo
    let bf_dup1 = doc_info.border_fill(table.cell(1, 0).unwrap().border_fill_id);
    assert_eq!(bf_dup1.background_color, Some(ColorRef::rgb(255, 199, 206)));
    let cs_dup1 =
        doc_info.char_shape(table.cell(1, 0).unwrap().paragraphs[0].runs[0].char_shape_id);
    assert!(cs_dup1.bold);
    assert_eq!(cs_dup1.text_color, ColorRef::rgb(156, 0, 6));

    // Verify 3-Color Scale exact colors & interpolation
    assert_eq!(report.get(1, 1).unwrap().background_color, Some(red));
    assert_eq!(report.get(2, 1).unwrap().background_color, Some(yellow));
    assert_eq!(report.get(3, 1).unwrap().background_color, Some(green));
    let expected_25 = interpolate_color_2(red, yellow, 0.5);
    assert_eq!(
        report.get(4, 1).unwrap().background_color,
        Some(expected_25)
    );
    let bf_25 = doc_info.border_fill(table.cell(4, 1).unwrap().border_fill_id);
    assert_eq!(bf_25.background_color, Some(expected_25));

    // Verify Data Bars proportional ratios & negative axis
    let db_neg = report.get(1, 2).unwrap().data_bar.as_ref().unwrap();
    assert!(db_neg.negative);
    assert!((db_neg.axis_position - (50.0 / 150.0)).abs() < 1e-9);
    assert!((db_neg.ratio - (50.0 / 150.0)).abs() < 1e-9);

    let db_max = report.get(3, 2).unwrap().data_bar.as_ref().unwrap();
    assert!(!db_max.negative);
    assert!((db_max.ratio - (100.0 / 150.0)).abs() < 1e-9);

    // Verify TrafficLights icons and optional text annotation
    assert_eq!(report.get(1, 3).unwrap().icon, Some(IconGlyph::TrafficRed));
    assert_eq!(
        report.get(2, 3).unwrap().icon,
        Some(IconGlyph::TrafficYellow)
    );
    assert_eq!(
        report.get(3, 3).unwrap().icon,
        Some(IconGlyph::TrafficGreen)
    );
    assert!(table.cell(3, 3).unwrap().plain_text().starts_with("🟢 "));
    assert!(report.border_fills_created > 0);
    assert!(report.char_shapes_created > 0);
}

#[test]
fn cond_format_2_color_scale_unique_topn_above_average_and_stop_if_true() {
    let table = build_table(
        &["키", "수치"],
        &[&["X", "10"], &["Y", "20"], &["X", "30"], &["Z", "40"]],
    );

    let rules = vec![
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 0).unwrap(),
            ConditionalFormatKind::Highlight(HighlightRule {
                condition: HighlightCondition::UniqueValues,
                style: CellStyleOverride::light_green_fill(),
            }),
        ),
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 1).unwrap(),
            ConditionalFormatKind::Highlight(HighlightRule {
                condition: HighlightCondition::TopN(1),
                style: CellStyleOverride::light_yellow_fill(),
            }),
        )
        .stop_if_true(true),
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 1).unwrap(),
            ConditionalFormatKind::ColorScale2(ColorScale2::new(
                ColorRef::rgb(255, 255, 255),
                ColorRef::rgb(0, 0, 255),
            )),
        ),
    ];

    let report = evaluate_conditional_formatting(&table, &rules).unwrap();

    // Unique values in col 0: Y (row 2) and Z (row 4)
    assert!(report.get(1, 0).is_none());
    assert!(report.get(2, 0).is_some());
    assert!(report.get(3, 0).is_none());
    assert!(report.get(4, 0).is_some());

    // Row 4 col 1 matched TopN(1) with stop_if_true=true, so ColorScale2 did NOT overwrite its yellow fill
    assert_eq!(
        report.get(4, 1).unwrap().background_color,
        Some(ColorRef::rgb(255, 235, 156))
    );
    assert_eq!(report.get(4, 1).unwrap().matched_rule_indices, vec![1]);

    // Row 1 col 1 got ColorScale2 min color (white)
    assert_eq!(
        report.get(1, 1).unwrap().background_color,
        Some(ColorRef::rgb(255, 255, 255))
    );
}

// ===========================================================================
// 4. RFC 4180 CSV / TSV / JSON-Table Bidirectional Codec Tests
// ===========================================================================

#[test]
fn csv_rfc4180_edge_cases_bom_quotes_newlines_korean_and_type_inference() {
    let csv_input = concat!(
        "\u{FEFF}이름,부서,연봉,성장률,입사일,재직,비고\r\n",
        "홍길동,\"플랫폼, 개발팀\",₩50000,12.5%,2024-03-01,true,\"He said \"\"안녕\"\"\n둘째줄\"\r\n",
        "김영희,기획팀,₩65000,8.0%,2025년 1월 15일,false,\"콤마,포함\"\r\n"
    );

    let parsed = parse_csv(csv_input, &CsvOptions::csv()).expect("valid RFC 4180 CSV");
    assert_eq!(
        parsed.headers,
        vec!["이름", "부서", "연봉", "성장률", "입사일", "재직", "비고"]
    );
    assert_eq!(parsed.rows.len(), 2);
    assert_eq!(parsed.rows[0][1], "플랫폼, 개발팀");
    assert_eq!(parsed.rows[0][6], "He said \"안녕\"\n둘째줄");
    assert_eq!(parsed.rows[1][6], "콤마,포함");

    // Verify automatic column type inference
    assert_eq!(
        parsed.column_types,
        vec![
            InferredColumnType::Text,
            InferredColumnType::Text,
            InferredColumnType::Currency,
            InferredColumnType::Percent,
            InferredColumnType::Date,
            InferredColumnType::Boolean,
            InferredColumnType::Text,
        ]
    );

    // Round-trip CSV -> HWP Table -> CSV -> re-parse
    let hwp_table =
        csv_to_hwp_table(csv_input, &CsvOptions::csv(), HwpUnit::from_mm(160.0)).unwrap();
    assert_eq!(hwp_table.row_count, 3);
    assert_eq!(hwp_table.col_count, 7);
    assert_eq!(
        hwp_table.cell(1, 6).unwrap().plain_text(),
        "He said \"안녕\"\n둘째줄"
    );

    let re_encoded = hwp_table_to_csv(&hwp_table, &CsvOptions::csv());
    let re_parsed = parse_csv(&re_encoded, &CsvOptions::csv()).unwrap();
    assert_eq!(re_parsed.headers, parsed.headers);
    assert_eq!(re_parsed.rows, parsed.rows);
}

#[test]
fn tsv_and_json_table_bidirectional_round_trip() {
    let tsv = "항목\t수량\t단가\t활성\n노트북\t3\t1200.5\ttrue\n모니터\t5\t350\tfalse\n";
    let table = tsv_to_hwp_table(tsv, HwpUnit::from_mm(150.0)).unwrap();
    assert_eq!(table.row_count, 3);
    assert_eq!(table.col_count, 4);

    // TSV round-trip
    let tsv_out = hwp_table_to_tsv(&table);
    let reparsed = parse_tsv(&tsv_out).unwrap();
    assert_eq!(reparsed.headers, vec!["항목", "수량", "단가", "활성"]);
    assert_eq!(
        reparsed.column_types,
        vec![
            InferredColumnType::Text,
            InferredColumnType::Integer,
            InferredColumnType::Float,
            InferredColumnType::Boolean,
        ]
    );

    // HWP Table -> Typed JSON records
    let records = hwp_table_to_json_records(&table, true).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["항목"], serde_json::json!("노트북"));
    assert_eq!(records[0]["수량"], serde_json::json!(3));
    assert_eq!(records[0]["단가"], serde_json::json!(1200.5));
    assert_eq!(records[0]["활성"], serde_json::json!(true));

    // JSON -> HWP Table (JSON object keys are unordered; serde_json sorts keys alphabetically)
    let json_str = hwp_table_to_json_string(&table, true).unwrap();
    let from_json = json_records_to_hwp_table(&json_str, HwpUnit::from_mm(150.0)).unwrap();
    assert_eq!(from_json.row_count, 3);
    assert_eq!(from_json.col_count, 4);
    let headers_rt: Vec<String> = (0..4)
        .map(|c| from_json.cell(0, c).unwrap().plain_text())
        .collect();
    let item_col = headers_rt.iter().position(|h| h == "항목").unwrap();
    let qty_col = headers_rt.iter().position(|h| h == "수량").unwrap();
    let price_col = headers_rt.iter().position(|h| h == "단가").unwrap();
    let active_col = headers_rt.iter().position(|h| h == "활성").unwrap();
    assert_eq!(from_json.cell(1, item_col).unwrap().plain_text(), "노트북");
    assert_eq!(from_json.cell(1, price_col).unwrap().plain_text(), "1200.5");
    assert_eq!(from_json.cell(1, active_col).unwrap().plain_text(), "true");
    assert_eq!(from_json.cell(2, qty_col).unwrap().plain_text(), "5");

    // Direct CSV <-> JSON helper round-trip with semicolon delimiter
    let semi_opts = CsvOptions::with_delimiter(';');
    let semi_csv = "이름;점수\n가을;98\n겨울;87\n";
    let json_from_semi = csv_to_json_string(semi_csv, &semi_opts, true).unwrap();
    let back_to_semi = json_to_csv_string(&json_from_semi, &semi_opts).unwrap();
    let reparsed_semi = parse_csv(&back_to_semi, &semi_opts).unwrap();
    assert_eq!(reparsed_semi.rows.len(), 2);
}

#[test]
fn csv_rejects_unterminated_quote_and_bad_trailing_chars() {
    let unterminated = "a,b\n1,\"unclosed";
    assert!(parse_csv(unterminated, &CsvOptions::csv()).is_err());

    let bad_after_quote = "a,b\n\"hello\"world,2";
    assert!(parse_csv(bad_after_quote, &CsvOptions::csv()).is_err());
}

#[test]
fn cond_format_arrows_stars_reverse_and_highlight_rules() {
    let table = build_table(
        &["지표", "비용", "평점"],
        &[
            &["지연시간", "10", "20"],
            &["처리량", "50", "50"],
            &["오류율", "90", "85"],
        ],
    );

    let rules = vec![
        // Reversed arrows on cost (lower cost = ArrowUp, higher cost = ArrowDown)
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 1).unwrap(),
            ConditionalFormatKind::IconSet(IconSetRule {
                kind: IconSetKind::Arrows,
                reverse: true,
                thresholds: Some((30.0, 70.0)),
                annotate_cell_text: false,
            }),
        ),
        // Stars on score
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 2).unwrap(),
            ConditionalFormatKind::IconSet(IconSetRule::new(IconSetKind::Stars)),
        ),
        // AboveAverage on score (mean = 51.66 -> row 3 with 85)
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 2).unwrap(),
            ConditionalFormatKind::Highlight(HighlightRule {
                condition: HighlightCondition::AboveAverage,
                style: CellStyleOverride::light_green_fill(),
            }),
        ),
        // ContainsText on label
        ConditionalFormatRule::new(
            CellRange::body_column(&table, 0).unwrap(),
            ConditionalFormatKind::Highlight(HighlightRule {
                condition: HighlightCondition::ContainsText("오류".into()),
                style: CellStyleOverride::light_red_fill(),
            }),
        ),
    ];

    let report = evaluate_conditional_formatting(&table, &rules).unwrap();
    assert_eq!(report.get(1, 1).unwrap().icon, Some(IconGlyph::ArrowUp));
    assert_eq!(report.get(2, 1).unwrap().icon, Some(IconGlyph::ArrowRight));
    assert_eq!(report.get(3, 1).unwrap().icon, Some(IconGlyph::ArrowDown));

    assert_eq!(report.get(1, 2).unwrap().icon, Some(IconGlyph::StarEmpty));
    assert_eq!(report.get(2, 2).unwrap().icon, Some(IconGlyph::StarHalf));
    assert_eq!(report.get(3, 2).unwrap().icon, Some(IconGlyph::StarFull));

    assert_eq!(
        report.get(3, 2).unwrap().background_color,
        Some(ColorRef::rgb(198, 239, 206))
    );
    assert!(report.get(1, 2).unwrap().background_color.is_none());
    assert!(report.get(3, 0).unwrap().background_color.is_some());
    assert!(report.get(1, 0).is_none());
}

#[test]
fn sort_explicit_header_rows_and_filter_or_combinator() {
    let mut table = build_table(
        &["그룹", "항목", "수치"],
        &[
            &["서브헤더", "설명", "단위"],
            &["B", "둘", "20"],
            &["A", "하나", "10"],
            &["C", "셋", ""],
        ],
    );

    // Keep first 2 rows as headers, sort body rows 2..=4
    let opts = SortOptions {
        header_rows: Some(2),
        case_sensitive: false,
        blanks_last: true,
    };
    let report =
        sort_table_with_options(&mut table, &[SortKey::asc(2, SortKind::Numeric)], &opts).unwrap();
    assert_eq!(report.header_rows_preserved, 2);
    assert_eq!(table.cell(1, 0).unwrap().plain_text(), "서브헤더");
    assert_eq!(table.cell(2, 1).unwrap().plain_text(), "하나");
    assert_eq!(table.cell(3, 1).unwrap().plain_text(), "둘");
    assert_eq!(table.cell(4, 1).unwrap().plain_text(), "셋"); // blank last

    // OR filter: Blank in col 2 OR Equals("A") in col 0, preserving 2 header rows
    let or_filter = TableFilter::or(vec![
        ColumnFilter::new(2, FilterPredicate::Blank),
        ColumnFilter::new(0, FilterPredicate::Equals("A".into())),
    ])
    .with_header_rows(2);
    assert_eq!(
        matching_row_indices(&table, &or_filter).unwrap(),
        vec![2, 4]
    );
}

//! Comprehensive verification suite for `ooxml_chart::render_pro` (20 tests).
//!
//! Covers Talbot–Lin–Hanrahan Extended Wilkinson nice ticks, logarithmic base-2/10 sub-ticks,
//! Korean/ISO date-time ticks, Korean/SI compact formatters, Linear & Degree 2–6 Polynomial
//! regression exactness (`R² == 1.0`), Exponential/Log/Power/MovingAvg fits, conditioning guard,
//! Student-`t` CI/PI bands, collision-free 2D label & dense 20-slice Pie callout placement,
//! Dual-Y zero-baseline alignment, Error Bars with T-caps & ribbons, Combo Chart composition,
//! OOXML `ChartModel` bridging, and structural `validate_scene_tree` checks.

use super::*;
use crate::ooxml_chart::parser::parse_chart_model;
use crate::paint::{PaintCommand, PaintPlane, validate_scene_tree};
use crate::units::RectPx;

// ============================================================================
// 1–5: Nice Ticks, Log Ticks, Date-Time Ticks & Compact Formatters
// ============================================================================

#[test]
fn wilkinson_nice_ticks_bounds_and_coverage() {
    let cases = [
        (3.2, 97.4, 6),
        (12.5, 48.9, 5),
        (0.0012, 0.0087, 5),
        (1_230_000.0, 9_850_000.0, 6),
        (-43.7, 128.2, 7),
        (102.0, 109.5, 5),
    ];

    for (dmin, dmax, target) in cases {
        let cfg = WilkinsonConfig {
            target_ticks: target,
            only_loose: true,
            axis_length_px: 320.0,
            font_size_px: 10.0,
            ..WilkinsonConfig::default()
        };
        let res = solve_wilkinson_ticks(dmin, dmax, &cfg);

        // Strict loose coverage guarantee: [min, max] encloses [dmin, dmax].
        assert!(
            res.min <= dmin + 1e-9,
            "min {} > dmin {} for range ({dmin}, {dmax})",
            res.min,
            dmin
        );
        assert!(
            res.max >= dmax - 1e-9,
            "max {} < dmax {} for range ({dmin}, {dmax})",
            res.max,
            dmax
        );
        assert!(res.ticks.len() >= 2, "must emit at least 2 ticks");
        assert!(res.step > 0.0 && res.step.is_finite());

        // Strict monotonicity and normalized bounds.
        for pair in res.ticks.windows(2) {
            assert!(
                pair[1].value > pair[0].value,
                "ticks must be strictly ascending"
            );
            assert!(
                (pair[1].value - pair[0].value - res.step).abs() <= res.step * 1e-5,
                "uniform step violation"
            );
            assert!(pair[1].norm >= pair[0].norm);
        }

        // Coverage should not waste excessive whitespace (span <= 2.2x data span).
        let data_span = dmax - dmin;
        let axis_span = res.max - res.min;
        assert!(
            axis_span <= data_span * 2.2,
            "excessive axis padding: axis_span={axis_span} vs data_span={data_span}"
        );
        assert!(res.score.legibility > 0.5);
    }
}

#[test]
fn wilkinson_nice_ticks_negative_zero_and_degenerate_ranges() {
    // Zero-span constant positive value with include_zero.
    let cfg_zero = WilkinsonConfig {
        include_zero: true,
        only_loose: true,
        minor_subdivisions: 4,
        ..WilkinsonConfig::default()
    };
    let const_pos = solve_wilkinson_ticks(50.0, 50.0, &cfg_zero);
    assert!(const_pos.min <= 0.0);
    assert!(const_pos.max >= 50.0);
    assert!(!const_pos.minor_ticks.is_empty());

    // Exact zero constant (0.0, 0.0) never panics or yields NaN.
    let zero_const = solve_wilkinson_ticks(0.0, 0.0, &cfg_zero);
    assert!(zero_const.ticks.len() >= 2);
    assert!(zero_const.ticks.iter().all(|t| t.value.is_finite()));

    // Reversed domain sets `reversed = true` and flips normalized coordinates.
    let rev = solve_wilkinson_ticks(100.0, 10.0, &WilkinsonConfig::default());
    assert!(rev.reversed);
    assert!(rev.value_to_norm(10.0) > rev.value_to_norm(100.0));

    // All-negative domain without zero stays tight in negative territory.
    let neg = solve_wilkinson_ticks(-92.0, -14.0, &WilkinsonConfig::default());
    assert!(neg.min <= -92.0);
    assert!(neg.max >= -14.0);
    assert!(neg.max <= 0.0);
}

#[test]
fn logarithmic_ticks_base10_and_base2_with_minor_subticks() {
    // Base 10 across 4 decades: 10^0 .. 10^4
    let cfg10 = LogTickConfig {
        base: LogBase::Base10,
        max_major_ticks: 8,
        include_minor_ticks: true,
        label_style: LogLabelStyle::SuperscriptPower,
        ..LogTickConfig::default()
    };
    let log10 = solve_log_ticks(1.5, 8500.0, &cfg10);
    assert_eq!(log10.min_exp, 0);
    assert_eq!(log10.max_exp, 4);
    assert_eq!(log10.major_ticks.len(), 5);
    assert_eq!(log10.major_ticks[0].label, "10⁰");
    assert_eq!(log10.major_ticks[4].label, "10⁴");
    // 4 decades * 8 sub-ticks per decade (2..=9) = 32 minor ticks
    assert_eq!(log10.minor_ticks.len(), 32);

    // Log-space mapping accuracy: geometric midpoint of 1..10000 is 100 -> norm 0.5.
    let mid_norm = log10.value_to_norm(100.0).unwrap();
    assert!((mid_norm - 0.5).abs() < 1e-9);
    assert!(log10.value_to_norm(0.0).is_none());
    assert!(log10.value_to_norm(-10.0).is_none());
    assert!((log10.norm_to_value(0.5) - 100.0).abs() < 1e-6);

    // Base 2 across 1..64 (2^0 .. 2^6)
    let cfg2 = LogTickConfig {
        base: LogBase::Base2,
        max_major_ticks: 10,
        include_minor_ticks: true,
        label_style: LogLabelStyle::AutoCompact,
        ..LogTickConfig::default()
    };
    let log2 = solve_log_ticks(1.0, 64.0, &cfg2);
    assert_eq!(log2.min_exp, 0);
    assert_eq!(log2.max_exp, 6);
    assert_eq!(log2.major_ticks.len(), 7);
    assert_eq!(log2.major_ticks[0].label, "1");
    assert_eq!(log2.major_ticks[6].label, "64");
    // 6 octaves * 3 minor ticks per octave (1.25, 1.5, 1.75) = 18 minor ticks
    assert_eq!(log2.minor_ticks.len(), 18);
}

#[test]
fn korean_and_iso_datetime_ticks_alignment_and_formatting() {
    // Civil date round-trip & Excel serial date verification (2023-01-01 == serial 44927)
    let d_ref = CalendarDate::new(2023, 1, 1);
    assert_eq!(CalendarDate::from_unix_days(d_ref.to_unix_days()), d_ref);
    assert_eq!(CalendarDate::from_excel_serial_1900(44927.0), d_ref);
    assert_eq!(d_ref.to_excel_serial_1900() as i64, 44927);

    // 1. Quarterly Korean format across 18 months: YYYY년 Q1..
    let q_res = solve_datetime_ticks(
        CalendarDate::new(2025, 1, 1),
        CalendarDate::new(2026, 6, 30),
        7,
        DateLabelFormat::KoreanQuarter,
    );
    assert_eq!(q_res.step, DateTickStep::Quarter);
    assert_eq!(q_res.ticks.first().unwrap().label, "2025년 Q1");
    assert!(q_res.ticks.iter().any(|t| t.label == "2025년 Q4"));
    assert!(q_res.ticks.iter().any(|t| t.label == "2026년 Q2"));

    // 2. Monthly ISO format: YYYY-MM
    let m_res = solve_datetime_ticks(
        CalendarDate::new(2026, 1, 1),
        CalendarDate::new(2026, 7, 1),
        7,
        DateLabelFormat::IsoYearMonth,
    );
    assert_eq!(m_res.step, DateTickStep::Months(1));
    assert_eq!(m_res.ticks[0].label, "2026-01");
    assert_eq!(m_res.ticks[2].label, "2026-03");
    assert_eq!(m_res.ticks[6].label, "2026-07");

    // 3. Short range MM/DD format
    let d_res = solve_datetime_ticks(
        CalendarDate::new(2026, 3, 1),
        CalendarDate::new(2026, 3, 15),
        6,
        DateLabelFormat::SlashMonthDay,
    );
    assert_eq!(d_res.ticks[0].label, "03/01");
    assert!(d_res.ticks.last().unwrap().label.starts_with("03/"));
}

#[test]
fn korean_and_si_compact_number_formatters() {
    // Korean compact units
    assert_eq!(format_korean_compact(120_000_000.0, 1), "1.2억");
    assert_eq!(format_korean_compact(35_000_000.0, 1), "3,500만");
    assert_eq!(format_korean_compact(2_400_000_000_000.0, 1), "2.4조");
    assert_eq!(format_korean_compact(-45_000_000.0, 1), "-4,500만");
    assert_eq!(format_korean_compact(8_500.0, 1), "8,500");
    assert_eq!(format_korean_compact(-0.0, 1), "0");

    // SI compact units
    assert_eq!(format_si_compact(1_500_000.0, 1), "1.5M");
    assert_eq!(format_si_compact(250_000.0, 1), "250K");
    assert_eq!(format_si_compact(3_250_000_000.0, 2), "3.25B");
    assert_eq!(format_si_compact(1_100_000_000_000.0, 1), "1.1T");

    // Percent, Won compact, Accounting
    assert_eq!(
        format_number_pro(
            0.123,
            &NumberFormatStyle::Percent {
                decimals: 1,
                input_is_fraction: true
            }
        ),
        "12.3%"
    );
    assert_eq!(
        format_number_pro(
            120_000_000.0,
            &NumberFormatStyle::KoreanWonCompact { decimals: 1 }
        ),
        "₩1.2억"
    );
    assert_eq!(
        format_number_pro(
            -1250.0,
            &NumberFormatStyle::Accounting {
                symbol: "$".to_string(),
                decimals: 0
            }
        ),
        "($1,250)"
    );
}

// ============================================================================
// 6–10: Statistical Trendline & Regression Solvers
// ============================================================================

#[test]
fn linear_regression_exact_and_forced_intercept() {
    // Exact noiseless line: y = 2.5x - 1.5
    let pts: Vec<(f64, f64)> = (0..=10).map(|i| (i as f64, 2.5 * i as f64 - 1.5)).collect();
    let res = fit_regression(&pts, &RegressionOptions::linear()).expect("linear fit");
    assert!((res.coefficients[0] - (-1.5)).abs() < 1e-10);
    assert!((res.coefficients[1] - 2.5).abs() < 1e-10);
    assert!((res.diagnostics.r_squared - 1.0).abs() < 1e-12);
    assert!(res.diagnostics.rmse < 1e-11);
    assert_eq!(res.equation_label, "y = 2.50x - 1.50");
    assert_eq!(res.r_squared_label, "R² = 1.000");

    // Forced intercept at 0: y = 3x
    let origin_pts: Vec<(f64, f64)> = (1..=6).map(|i| (i as f64, 3.0 * i as f64)).collect();
    let forced = fit_regression(
        &origin_pts,
        &RegressionOptions {
            kind: RegressionKind::Linear,
            forced_intercept: Some(0.0),
            ..RegressionOptions::default()
        },
    )
    .expect("forced intercept fit");
    assert!((forced.coefficients[0] - 0.0).abs() < 1e-12);
    assert!((forced.coefficients[1] - 3.0).abs() < 1e-10);
    assert!((forced.diagnostics.r_squared - 1.0).abs() < 1e-12);
}

#[test]
fn polynomial_degree_2_to_6_regression_exactness_and_r_squared_one() {
    // Exact Degree-3 Cubic: y = 0.5x³ - 2.0x² + 3.0x + 1.0
    let cubic_pts: Vec<(f64, f64)> = (-3..=6)
        .map(|i| {
            let x = i as f64;
            (x, 0.5 * x.powi(3) - 2.0 * x.powi(2) + 3.0 * x + 1.0)
        })
        .collect();
    let cubic = fit_regression(&cubic_pts, &RegressionOptions::polynomial(3)).expect("cubic fit");
    assert_eq!(cubic.coefficients.len(), 4);
    assert!((cubic.coefficients[0] - 1.0).abs() < 1e-9);
    assert!((cubic.coefficients[1] - 3.0).abs() < 1e-9);
    assert!((cubic.coefficients[2] - (-2.0)).abs() < 1e-9);
    assert!((cubic.coefficients[3] - 0.5).abs() < 1e-9);
    assert!((cubic.diagnostics.r_squared - 1.0).abs() < 1e-12);
    assert!(cubic.equation_label.contains("x³"));
    assert!(cubic.equation_label.contains("x²"));
    assert!(!cubic.is_ill_conditioned);

    // Exact Degree-2 Quadratic: y = 2.34x² - 1.10x + 0.50
    let quad_pts: Vec<(f64, f64)> = (0..=8)
        .map(|i| {
            let x = i as f64;
            (x, 2.34 * x * x - 1.10 * x + 0.50)
        })
        .collect();
    let quad = fit_regression(&quad_pts, &RegressionOptions::polynomial(2)).expect("quad fit");
    assert_eq!(quad.equation_label, "y = 2.34x² - 1.10x + 0.50");
    assert!((quad.diagnostics.r_squared - 1.0).abs() < 1e-12);

    // Exact Degree-6 Sextic polynomial
    let true_c = [1.2, -0.5, 0.3, -0.08, 0.02, -0.004, 0.0005];
    let deg6_pts: Vec<(f64, f64)> = (-6..=6)
        .map(|i| {
            let x = i as f64 * 0.5;
            let mut y = 0.0;
            for (k, &ck) in true_c.iter().enumerate() {
                y += ck * x.powi(k as i32);
            }
            (x, y)
        })
        .collect();
    let deg6 = fit_regression(&deg6_pts, &RegressionOptions::polynomial(6)).expect("deg6 fit");
    for (got, expected) in deg6.coefficients.iter().zip(true_c.iter()) {
        assert!(
            (got - expected).abs() < 1e-7,
            "coeff mismatch: got {got}, expected {expected}"
        );
    }
    assert!((deg6.diagnostics.r_squared - 1.0).abs() < 1e-11);
}

#[test]
fn polynomial_large_x_years_conditioning_and_ill_conditioned_guard() {
    // Large X coordinates (calendar years 2018..2026) would blow up naive Vandermonde,
    // but X-centering + Householder QR keeps condition number small and exact!
    let years_pts: Vec<(f64, f64)> = (2018..=2026)
        .map(|yr| {
            let t = (yr - 2018) as f64;
            (yr as f64, 100.0 + 12.0 * t + 1.5 * t * t)
        })
        .collect();
    let fit = fit_regression(&years_pts, &RegressionOptions::polynomial(2)).expect("years fit");
    assert!((fit.diagnostics.r_squared - 1.0).abs() < 1e-10);
    assert!(
        fit.diagnostics.condition_number < 100.0,
        "centered QR condition number should stay tiny, got {}",
        fit.diagnostics.condition_number
    );
    // Evaluate at 2022 (t = 4): 100 + 48 + 24 = 172.0
    assert!((fit.evaluate(2022.0).unwrap() - 172.0).abs() < 1e-6);

    // Nearly collinear points for high degree trigger condition-number guard without NaN/panic.
    let tight_pts = vec![
        (1.0, 2.0),
        (1.000_000_1, 2.000_001),
        (1.000_000_2, 2.000_002),
        (1.000_000_3, 2.000_003),
        (1.000_000_4, 2.000_004),
        (1.000_000_5, 2.000_005),
    ];
    let guarded = fit_regression(
        &tight_pts,
        &RegressionOptions {
            kind: RegressionKind::Polynomial { degree: 4 },
            max_condition_number: 100.0,
            ..RegressionOptions::default()
        },
    )
    .expect("guarded fit should succeed stably");
    assert!(guarded.coefficients.iter().all(|c| c.is_finite()));
    assert!(guarded.diagnostics.r_squared.is_finite());
}

#[test]
fn exponential_logarithmic_and_power_regression_fits() {
    // Exponential: y = 3.0 * exp(0.4 * x)
    let exp_pts: Vec<(f64, f64)> = (0..=6)
        .map(|i| (i as f64, 3.0 * (0.4 * i as f64).exp()))
        .collect();
    let exp = fit_regression(&exp_pts, &RegressionOptions::exponential()).expect("exp fit");
    assert!((exp.coefficients[0] - 3.0).abs() < 1e-8);
    assert!((exp.coefficients[1] - 0.4).abs() < 1e-8);
    assert!((exp.diagnostics.r_squared - 1.0).abs() < 1e-10);
    assert!(exp.equation_label.contains("e^("));

    // Logarithmic: y = 5.0 * ln(x) + 2.0
    let log_pts: Vec<(f64, f64)> = (1..=8)
        .map(|i| (i as f64, 5.0 * (i as f64).ln() + 2.0))
        .collect();
    let lg = fit_regression(&log_pts, &RegressionOptions::logarithmic()).expect("log fit");
    assert!((lg.coefficients[0] - 2.0).abs() < 1e-8);
    assert!((lg.coefficients[1] - 5.0).abs() < 1e-8);
    assert!((lg.diagnostics.r_squared - 1.0).abs() < 1e-10);
    assert!(lg.equation_label.contains("ln(x)"));

    // Power: y = 2.0 * x^1.75
    let pow_pts: Vec<(f64, f64)> = (1..=7)
        .map(|i| (i as f64, 2.0 * (i as f64).powf(1.75)))
        .collect();
    let pw = fit_regression(&pow_pts, &RegressionOptions::power()).expect("power fit");
    assert!((pw.coefficients[0] - 2.0).abs() < 1e-8);
    assert!((pw.coefficients[1] - 1.75).abs() < 1e-8);
    assert!((pw.diagnostics.r_squared - 1.0).abs() < 1e-10);
    assert!(pw.equation_label.contains("x^"));
}

#[test]
fn moving_average_forecast_and_equation_formatting() {
    // Simple 3-period moving average
    let ma_pts = vec![
        (1.0, 10.0),
        (2.0, 20.0),
        (3.0, 30.0),
        (4.0, 40.0),
        (5.0, 50.0),
    ];
    let sma = fit_regression(&ma_pts, &RegressionOptions::moving_average(3, false)).unwrap();
    assert_eq!(
        sma.curve_points,
        vec![(3.0, 20.0), (4.0, 30.0), (5.0, 40.0)]
    );

    // Linearly weighted 3-period moving average: (1*10 + 2*20 + 3*30) / 6 = 140/6 = 23.3333
    let wma = fit_regression(&ma_pts, &RegressionOptions::moving_average(3, true)).unwrap();
    assert!((wma.curve_points[0].1 - (140.0 / 6.0)).abs() < 1e-9);

    // Forward & backward forecast extension
    let lin_pts = vec![(2.0, 4.0), (4.0, 8.0), (6.0, 12.0), (8.0, 16.0)];
    let fc = fit_regression(
        &lin_pts,
        &RegressionOptions {
            kind: RegressionKind::Linear,
            backward_forecast: 2.0,
            forward_forecast: 4.0,
            ..RegressionOptions::default()
        },
    )
    .unwrap();
    assert!(!fc.backward_forecast_points.is_empty());
    assert!(!fc.forward_forecast_points.is_empty());
    assert!((fc.backward_forecast_points.first().unwrap().0 - 0.0).abs() < 1e-9);
    assert!((fc.backward_forecast_points.first().unwrap().1 - 0.0).abs() < 1e-9);
    assert!((fc.forward_forecast_points.last().unwrap().0 - 12.0).abs() < 1e-9);
    assert!((fc.forward_forecast_points.last().unwrap().1 - 24.0).abs() < 1e-9);
}

// ============================================================================
// 11–14: Collision-Free 2D Label Placement & Dense 20-Slice Pie Callouts
// ============================================================================

#[test]
fn cartesian_label_placement_eliminates_bar_and_label_overlaps() {
    let plot = RectPx {
        x: 60.0,
        y: 40.0,
        width: 500.0,
        height: 280.0,
    };
    let outer = RectPx {
        x: 10.0,
        y: 10.0,
        width: 620.0,
        height: 360.0,
    };

    // Place 6 closely spaced tall bars with nearly identical heights so naive top labels would collide!
    let mut candidates = Vec::new();
    let mut obstacles = Vec::new();
    for i in 0..6 {
        let bx = 100.0 + (i as f64) * 32.0;
        let top_y = 110.0 + (i as f64 % 2.0) * 3.0;
        let bar_rect = LabelBox::new(bx, top_y, 24.0, 320.0 - top_y);
        obstacles.push(ObstacleRect::for_point(bar_rect, 1.5, 0, i));
        let mut c = LabelCandidate::measured(
            i,
            0,
            i,
            format!("{},250", 12 + i),
            bx + 12.0,
            top_y,
            LabelAnchorKind::BarTop,
            PaintColor::BLACK,
            9.5,
            false,
        );
        c.host_rect = Some(bar_rect);
        candidates.push(c);
    }

    let cfg = LabelPlacementConfig::new(plot, outer);
    let sol = solve_cartesian_labels(&candidates, &obstacles, &cfg);
    assert_eq!(sol.visible_count, 6);
    assert_eq!(
        sol.overlap_pair_count, 0,
        "expected zero label-label overlaps, got {} (area={:.2})",
        sol.overlap_pair_count, sol.total_overlap_area
    );
    // All labels must remain inside outer canvas bounds.
    for lbl in &sol.labels {
        assert!(lbl.rect.x >= outer.x - 1e-6);
        assert!(lbl.rect.right() <= outer.x + outer.width + 1e-6);
        assert!(lbl.rect.y >= outer.y - 1e-6);
        assert!(lbl.rect.bottom() <= outer.y + outer.height + 1e-6);
    }
}

#[test]
fn scatter_dense_cluster_label_placement_with_leader_lines() {
    let plot = RectPx {
        x: 50.0,
        y: 30.0,
        width: 480.0,
        height: 300.0,
    };
    let outer = RectPx {
        x: 10.0,
        y: 10.0,
        width: 560.0,
        height: 350.0,
    };

    // 8 scatter points packed inside a tight 16×16px cluster!
    let mut candidates = Vec::new();
    let mut obstacles = Vec::new();
    for i in 0..8 {
        let ax = 260.0 + ((i % 4) as f64) * 5.0;
        let ay = 160.0 + ((i / 4) as f64) * 5.0;
        obstacles.push(ObstacleRect::for_point(
            LabelBox::from_center(ax, ay, 8.0, 8.0),
            1.2,
            0,
            i,
        ));
        candidates.push(LabelCandidate::measured(
            i,
            0,
            i,
            format!("P{i} (88.4)"),
            ax,
            ay,
            LabelAnchorKind::ScatterPoint,
            PaintColor::rgb(15, 23, 42),
            9.0,
            false,
        ));
    }

    let cfg = LabelPlacementConfig::new(plot, outer);
    let sol = solve_cartesian_labels(&candidates, &obstacles, &cfg);
    assert_eq!(sol.visible_count, 8);
    assert_eq!(
        sol.overlap_pair_count, 0,
        "clustered scatter labels must separate cleanly"
    );
    assert!(
        sol.leader_line_count >= 2,
        "displaced cluster labels should generate leader lines"
    );
}

#[test]
fn pie_20_slice_dense_callout_non_overlap_and_bent_leaders() {
    let bounds = RectPx {
        x: 10.0,
        y: 20.0,
        width: 620.0,
        height: 380.0,
    };
    let palette = ChartRenderProConfig::publication_default().palette;

    // 20 dense slices including several tiny 1%–2% slices clustered near the top pole!
    let values: Vec<f64> = vec![
        18.0, 14.0, 11.0, 9.0, 7.5, 6.0, 5.0, 4.5, 4.0, 3.5, 3.0, 2.5, 2.2, 2.0, 1.8, 1.5, 1.4,
        1.2, 1.0, 0.9,
    ];
    let labels: Vec<String> = (0..20).map(|i| format!("부문 {:02}", i + 1)).collect();

    let slices = pie_slices_from_values(&labels, &values, &palette, 0.0, &[]);
    assert_eq!(slices.len(), 20);

    let cfg = PieCalloutConfig::new(320.0, 210.0, 100.0, bounds);
    let sol = solve_pie_callouts(&slices, &cfg);

    assert_eq!(sol.callouts.len(), 20);
    assert!(
        sol.zero_overlaps,
        "20-slice pie must have zero callout overlaps"
    );
    assert_eq!(sol.overlap_pair_count, 0);
    assert!(sol.left_count > 0 && sol.right_count > 0);

    // Verify every single callout has a 3-point bent horizontal leader line and stays within bounds.
    for c in &sol.callouts {
        assert_eq!(
            c.leader_line.points.len(),
            3,
            "expected rim->elbow->landing bent leader"
        );
        assert!(
            (c.elbow_point.1 - c.landing_point.1).abs() < 1e-9,
            "final leader stub must be strictly horizontal"
        );
        assert!(c.rect.y >= bounds.y - 1.0);
        assert!(c.rect.bottom() <= bounds.y + bounds.height + 1.0);
    }

    // Explicit pairwise check across all 20 callout rectangles.
    for i in 0..sol.callouts.len() {
        for j in (i + 1)..sol.callouts.len() {
            let ov = sol.callouts[i].rect.overlap_area(sol.callouts[j].rect);
            assert!(ov <= 1e-4, "callout {i} and {j} overlapped by area {ov:.3}");
        }
    }
}

#[test]
fn donut_chart_callout_rebalancing_and_scene_validation() {
    let spec = PieProSpec {
        title: Some("2026 포트폴리오 비중".to_string()),
        subtitle: Some("자산군별 도넛 콜아웃 분석".to_string()),
        labels: vec![
            "국내주식".into(),
            "해외주식".into(),
            "국채".into(),
            "회사채".into(),
            "리츠".into(),
            "원자재".into(),
            "금".into(),
            "현금성".into(),
            "대체투자".into(),
            "벤처".into(),
        ],
        values: vec![34.0, 28.0, 14.0, 8.0, 4.0, 3.5, 3.0, 2.5, 1.8, 1.2],
        colors: Vec::new(),
        hole_ratio: 0.58,
        center_label: Some("₩12.4억".to_string()),
        start_angle_deg: 0.0,
        explosions_px: vec![0.0, 6.0],
        show_percent: true,
        show_legend: false,
    };

    let engine =
        ChartRenderPro::new(ChartRenderProConfig::korean_executive().with_size(640.0, 420.0));
    let out = engine.render_pie_pro(&spec);

    assert!(
        out.layout.validation_report.is_valid(),
        "donut scene tree must pass validation: {:?}",
        out.layout.validation_report.issues
    );
    let callouts = out.layout.pie_callouts.as_ref().expect("pie callouts");
    assert_eq!(callouts.callouts.len(), 10);
    assert!(callouts.zero_overlaps);
    assert_eq!(out.layout.label_overlap_count, 0);

    let cmds = out.scene.flatten_to_commands();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "₩12.4억")),
        "donut center KPI headline must be emitted"
    );
}

// ============================================================================
// 15–20: Dual-Y Sync, Error Bars, Combo Compositor, OOXML Bridge & Validation
// ============================================================================

#[test]
fn dual_y_axis_zero_baseline_synchronization() {
    // Primary spans [-300, 1200] (revenue / profit), Secondary spans [-0.08, 0.24] (margin %)
    let cfg = DualAxisSyncConfig {
        mode: DualAxisSyncMode::AlignZero,
        target_ticks: 6,
        force_include_zero: true,
        ..DualAxisSyncConfig::default()
    };
    let sync = synchronize_dual_axes((-300.0, 1200.0), (-0.08, 0.24), &cfg);

    assert!(sync.is_zero_aligned);
    assert!(sync.gridlines_aligned);
    assert_eq!(sync.primary.ticks.len(), sync.secondary.ticks.len());

    // Zero baseline normalized coordinates MUST match identically!
    let zp = sync.primary.zero_norm().expect("primary zero norm");
    let zs = sync.secondary.zero_norm().expect("secondary zero norm");
    assert!(
        (zp - zs).abs() < 1e-10,
        "primary zero ({zp}) and secondary zero ({zs}) must align pixel-for-pixel"
    );

    // Loose bounds preserved on both axes.
    assert!(sync.primary.min <= -300.0 && sync.primary.max >= 1200.0);
    assert!(sync.secondary.min <= -0.08 && sync.secondary.max >= 0.24);

    // Asymmetric case: Primary is strictly positive [0, 500], Secondary crosses zero [-0.15, 0.30].
    let asym = synchronize_dual_axes((50.0, 500.0), (-0.15, 0.30), &cfg);
    assert!(asym.is_zero_aligned);
    let zp2 = asym.primary.zero_norm().unwrap();
    let zs2 = asym.secondary.zero_norm().unwrap();
    assert!((zp2 - zs2).abs() < 1e-10);
    assert!(
        asym.primary.min < 0.0,
        "primary extends below zero to align with negative secondary"
    );
}

#[test]
fn error_bars_all_five_modes_cap_geometry_and_ribbon_bands() {
    let vals = vec![Some(10.0), Some(20.0), Some(30.0)];

    // 1. Fixed
    let fixed = compute_error_bars_pro(
        &ErrorBarProSpec {
            mode: ErrorBarComputationMode::Fixed(2.5),
            ..ErrorBarProSpec::default()
        },
        &vals,
    );
    assert!((fixed[0].unwrap().plus_delta - 2.5).abs() < 1e-9);
    assert!((fixed[0].unwrap().minus_delta - 2.5).abs() < 1e-9);

    // 2. Percentage (10%)
    let pct = compute_error_bars_pro(
        &ErrorBarProSpec {
            mode: ErrorBarComputationMode::Percentage(10.0),
            ..ErrorBarProSpec::default()
        },
        &vals,
    );
    assert!((pct[1].unwrap().plus_delta - 2.0).abs() < 1e-9);

    // 3. Sample StdDev (sample std of [10, 20, 30] == 10.0)
    let sd = compute_error_bars_pro(
        &ErrorBarProSpec {
            mode: ErrorBarComputationMode::StdDev(1.0),
            ..ErrorBarProSpec::default()
        },
        &vals,
    );
    assert!((sd[0].unwrap().plus_delta - 10.0).abs() < 1e-9);

    // 4. StdErr (10 / sqrt(3))
    let se = compute_error_bars_pro(
        &ErrorBarProSpec {
            mode: ErrorBarComputationMode::StdErr(1.0),
            ..ErrorBarProSpec::default()
        },
        &vals,
    );
    assert!((se[2].unwrap().plus_delta - (10.0 / 3.0_f64.sqrt())).abs() < 1e-9);

    // 5. Custom asymmetric Plus/Minus + T-cap geometry verification
    let custom_spec = ErrorBarProSpec {
        mode: ErrorBarComputationMode::Custom {
            plus: vec![1.0, 4.0, 2.0],
            minus: vec![0.5, 2.0, 1.5],
        },
        style: ErrorBarStyle {
            cap_width_px: 10.0,
            show_caps: true,
            ..ErrorBarStyle::default()
        },
        show_ribbon_band: true,
        ..ErrorBarProSpec::default()
    };
    let custom = compute_error_bars_pro(&custom_spec, &vals);
    assert!((custom[1].unwrap().plus_delta - 4.0).abs() < 1e-9);
    assert!((custom[1].unwrap().minus_delta - 2.0).abs() < 1e-9);

    let scale = solve_wilkinson_ticks(0.0, 40.0, &WilkinsonConfig::default());
    let plot = RectPx {
        x: 50.0,
        y: 20.0,
        width: 300.0,
        height: 200.0,
    };
    let xs = vec![100.0, 200.0, 300.0];
    let geoms = build_vertical_error_bar_geometries(&custom, &xs, plot, &scale, &custom_spec);
    assert_eq!(geoms.len(), 3);
    for (g, &cx) in geoms.iter().zip(xs.iter()) {
        // Stem is strictly vertical at cx.
        assert!((g.stem.0 - cx).abs() < 1e-9);
        assert!((g.stem.2 - cx).abs() < 1e-9);
        // Plus cap is strictly horizontal of exact width 10.0 px centered on cx.
        let pc = g.plus_cap.expect("plus T-cap");
        assert!((pc.1 - pc.3).abs() < 1e-9);
        assert!(((pc.2 - pc.0) - 10.0).abs() < 1e-9);
        // Minus cap is strictly horizontal of exact width 10.0 px centered on cx.
        let mc = g.minus_cap.expect("minus T-cap");
        assert!((mc.1 - mc.3).abs() < 1e-9);
        assert!(((mc.2 - mc.0) - 10.0).abs() < 1e-9);
    }

    // Confidence ribbon emits closed FillPath polygon.
    let mut ribbon_cmds = Vec::new();
    let up = vec![(100.0, 120.0), (200.0, 80.0), (300.0, 50.0)];
    let lo = vec![(100.0, 150.0), (200.0, 110.0), (300.0, 90.0)];
    emit_confidence_ribbon_commands(
        &up,
        &lo,
        PaintColor::rgb(37, 99, 235),
        40,
        None,
        &mut ribbon_cmds,
    );
    assert!(matches!(
        ribbon_cmds.first(),
        Some(PaintCommand::FillPath { .. })
    ));
}

#[test]
fn combo_chart_bar_secondary_line_area_reference_and_target_zone() {
    let mut bar_ser =
        ComboSeriesSpec::clustered_bar("매출액", vec![1.2e8, 1.8e8, 2.4e8, 2.1e8, 2.9e8]);
    bar_ser.show_data_labels = true;
    bar_ser.error_bars.push(ErrorBarProSpec {
        mode: ErrorBarComputationMode::Percentage(8.0),
        show_ribbon_band: false,
        ..ErrorBarProSpec::default()
    });

    let mut line_ser = ComboSeriesSpec::line(
        "영업이익률",
        vec![0.12, 0.16, 0.21, 0.18, 0.25],
        ComboAxisAssignment::Secondary,
    );
    line_ser.kind = ComboSeriesKind::SmoothLine;
    line_ser.show_data_labels = true;
    line_ser.trendlines.push(RegressionOptions {
        kind: RegressionKind::Linear,
        forward_forecast: 1.0,
        confidence_level: Some(0.95),
        show_equation: true,
        show_r_squared: true,
        ..RegressionOptions::default()
    });
    line_ser.error_bars.push(ErrorBarProSpec {
        mode: ErrorBarComputationMode::StdErr(1.0),
        show_ribbon_band: true,
        ribbon_alpha: 36,
        ..ErrorBarProSpec::default()
    });

    let area_ser = ComboSeriesSpec::area(
        "기준 추세",
        vec![1.0e8, 1.3e8, 1.6e8, 1.9e8, 2.2e8],
        ComboAxisAssignment::Primary,
    );

    let spec = ComboChartSpec {
        title: Some("분기별 매출 및 영업이익률 콤보 분석".to_string()),
        subtitle: Some("이중축 0점 동기화 · 추세선 · 목표 구간".to_string()),
        categories: vec![
            "2025 Q1".into(),
            "2025 Q2".into(),
            "2025 Q3".into(),
            "2025 Q4".into(),
            "2026 Q1".into(),
        ],
        primary_y_title: Some("매출액 (원)".to_string()),
        secondary_y_title: Some("영업이익률 (%)".to_string()),
        primary_y_format: NumberFormatStyle::KoreanCompact { decimals: 1 },
        secondary_y_format: NumberFormatStyle::Percent {
            decimals: 1,
            input_is_fraction: true,
        },
        series: vec![area_ser, bar_ser, line_ser],
        reference_lines: vec![ReferenceLineSpec::horizontal_secondary(
            0.20,
            "목표 이익률 20%",
            PaintColor::rgb(220, 38, 38),
        )],
        target_zones: vec![TargetZoneSpec::primary_band(
            2.0e8,
            2.8e8,
            "목표 매출 구간",
            PaintColor::rgb(22, 163, 74),
        )],
        show_legend: true,
        show_gridlines: true,
        show_minor_gridlines: true,
        ..ComboChartSpec::default()
    };

    let engine =
        ChartRenderPro::new(ChartRenderProConfig::korean_executive().with_size(720.0, 440.0));
    let out = engine.render_combo(&spec);

    // Must validate cleanly with ZERO errors.
    assert!(
        out.layout.validation_report.is_valid(),
        "combo scene validation failed: {:?}",
        out.layout.validation_report.issues
    );
    assert_eq!(out.layout.validation_report.error_count(), 0);
    assert!(out.layout.dual_sync.as_ref().unwrap().is_zero_aligned);
    assert_eq!(out.layout.fitted_trendlines.len(), 1);
    assert!(!out.layout.error_bar_geometries.is_empty());
    assert_eq!(
        out.layout.label_overlap_count, 0,
        "combo chart labels must be collision-free"
    );

    let cmds = out.scene.flatten_to_commands();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text.contains('억')))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text.ends_with('%')))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "목표 이익률 20%"))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "목표 매출 구간"))
    );
}

#[test]
fn chart_render_pro_ooxml_model_bridge_and_validate_scene_tree() {
    let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
      <c:chart>
        <c:title><c:tx><c:rich><a:p><a:r><a:t>OOXML Dual Combo</a:t></a:r></a:p></c:rich></c:tx></c:title>
        <c:plotArea>
          <c:barChart>
            <c:barDir val="col"/><c:grouping val="clustered"/>
            <c:dLbls><c:showVal val="1"/></c:dLbls>
            <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>Sales</c:v></c:tx>
              <c:cat><c:strLit><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt><c:pt idx="2"><c:v>Q3</c:v></c:pt><c:pt idx="3"><c:v>Q4</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>1000</c:v></c:pt><c:pt idx="1"><c:v>1450</c:v></c:pt><c:pt idx="2"><c:v>1820</c:v></c:pt><c:pt idx="3"><c:v>2250</c:v></c:pt></c:numLit></c:val>
              <c:trendline><c:trendlineType val="linear"/><c:dispEq val="1"/><c:dispRSqr val="1"/></c:trendline>
            </c:ser>
            <c:axId val="10"/><c:axId val="20"/>
          </c:barChart>
          <c:lineChart>
            <c:grouping val="standard"/>
            <c:ser><c:idx val="1"/><c:order val="1"/><c:tx><c:v>Growth %</c:v></c:tx>
              <c:val><c:numLit><c:pt idx="0"><c:v>0.10</c:v></c:pt><c:pt idx="1"><c:v>0.18</c:v></c:pt><c:pt idx="2"><c:v>0.22</c:v></c:pt><c:pt idx="3"><c:v>0.27</c:v></c:pt></c:numLit></c:val>
            </c:ser>
            <c:axId val="10"/><c:axId val="30"/>
          </c:lineChart>
          <c:catAx><c:axId val="10"/><c:axPos val="b"/><c:crossAx val="20"/></c:catAx>
          <c:valAx><c:axId val="20"/><c:axPos val="l"/><c:crossAx val="10"/><c:numFmt formatCode="$#,##0"/></c:valAx>
          <c:valAx><c:axId val="30"/><c:axPos val="r"/><c:crossAx val="10"/><c:numFmt formatCode="0.0%"/></c:valAx>
        </c:plotArea>
        <c:legend><c:legendPos val="t"/></c:legend>
      </c:chart>
    </c:chartSpace>"#;

    let model = parse_chart_model(xml).expect("parse OOXML combo");
    let engine = ChartRenderPro::new(ChartRenderProConfig::publication_default());
    let out = engine.render_chart_model(&model);

    // Independently validate SceneLayerTree via PaintValidator.
    let report = validate_scene_tree(&out.scene, None);
    assert!(
        report.is_valid(),
        "validate_scene_tree reported errors: {:?}",
        report.issues
    );
    assert_eq!(report.error_count(), 0);
    assert!(out.layout.dual_sync.as_ref().unwrap().is_zero_aligned);
    assert_eq!(out.layout.fitted_trendlines.len(), 1);
    assert!(out.layout.fitted_trendlines[0].diagnostics.r_squared > 0.99);
}

#[test]
fn confidence_interval_band_and_diagnostics_accuracy() {
    // Slightly noisy linear dataset so standard error > 0 and CI/PI bands have realistic width.
    let pts = vec![
        (1.0, 2.2),
        (2.0, 3.9),
        (3.0, 6.3),
        (4.0, 7.8),
        (5.0, 10.4),
        (6.0, 11.9),
        (7.0, 14.1),
        (8.0, 16.0),
    ];
    let res = fit_regression(
        &pts,
        &RegressionOptions {
            kind: RegressionKind::Linear,
            confidence_level: Some(0.95),
            sample_count: 24,
            ..RegressionOptions::default()
        },
    )
    .expect("linear with CI");

    assert!(res.diagnostics.r_squared > 0.99);
    assert!(res.diagnostics.adjusted_r_squared > 0.98);
    assert!(res.diagnostics.standard_error > 0.0);
    assert!(res.diagnostics.f_statistic.unwrap() > 100.0);
    assert_eq!(res.confidence_band.len(), 25);

    // At every x, lower_pi < lower_ci < y_hat < upper_ci < upper_pi, and CI is narrowest near x_mean.
    let mid_idx = res.confidence_band.len() / 2;
    let mid_w = res.confidence_band[mid_idx].upper_ci - res.confidence_band[mid_idx].lower_ci;
    let end_w = res.confidence_band[0].upper_ci - res.confidence_band[0].lower_ci;
    assert!(
        end_w > mid_w,
        "confidence band must flare outward away from x_mean: end={end_w}, mid={mid_w}"
    );
    for bp in &res.confidence_band {
        assert!(bp.lower_pi < bp.lower_ci);
        assert!(bp.lower_ci < bp.y_hat);
        assert!(bp.y_hat < bp.upper_ci);
        assert!(bp.upper_ci < bp.upper_pi);
    }
}

#[test]
fn wasm_safe_deterministic_scene_serialization_and_svg_preview() {
    let spec = ComboChartSpec {
        title: Some("Scientific Scatter & Cubic Fit".to_string()),
        primary_y_format: NumberFormatStyle::SiCompact { decimals: 1 },
        x_value_format: NumberFormatStyle::Fixed { decimals: 1 },
        series: vec![ComboSeriesSpec {
            trendlines: vec![RegressionOptions::polynomial(3)],
            ..ComboSeriesSpec::scatter(
                "Experiment A",
                vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0],
                vec![1200.0, 2800.0, 5900.0, 11200.0, 19500.0, 31400.0],
            )
        }],
        ..ComboChartSpec::default()
    };

    let engine = ChartRenderPro::new(ChartRenderProConfig::scientific_journal());
    let out_a = engine.render_combo(&spec);
    let out_b = engine.render_combo(&spec);

    // 100% deterministic output across repeated invocations (wasm32-safe).
    let json_a = serde_json::to_string(&out_a.scene).expect("serialize scene A");
    let json_b = serde_json::to_string(&out_b.scene).expect("serialize scene B");
    assert_eq!(json_a, json_b);

    // Canonical plane structure preserved and validated.
    assert!(out_a.scene.plane(PaintPlane::MasterBackground).is_some());
    assert!(out_a.scene.plane(PaintPlane::FlowContent).is_some());
    assert!(out_a.scene.plane(PaintPlane::FloatOverlay).is_some());
    assert!(validate_scene_tree(&out_a.scene, None).is_valid());

    // SVG preview renders cleanly.
    let svg = scene_to_svg_preview(&out_a.scene);
    assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
    assert!(svg.contains("Scientific Scatter &amp; Cubic Fit"));
}

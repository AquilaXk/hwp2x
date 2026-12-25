//! Comprehensive unit tests for `renderer::table_layout::visual_fx`.

use super::*;
use crate::document_core::tables_pro::cond_format::{
    CellFormatEval, ConditionalFormatReport, DataBarFill, IconGlyph,
};
use crate::paint::{
    PaintBrush, PaintColor, PaintCommand, PaintPlane, SceneLayerTree, validate_scene_tree,
};
use crate::units::{ColorRef, RectPx};
use std::collections::BTreeMap;

fn make_rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

fn assert_all_four_corners_inside(box_rect: RectPx, cw_poly: &[(f64, f64)]) {
    let corners = [
        (box_rect.x, box_rect.y),
        (box_rect.x + box_rect.width, box_rect.y),
        (box_rect.x + box_rect.width, box_rect.y + box_rect.height),
        (box_rect.x, box_rect.y + box_rect.height),
    ];
    for (cx, cy) in corners {
        assert!(
            point_in_cw_convex_polygon(cx, cy, cw_poly, 1e-4),
            "corner ({cx:.3}, {cy:.3}) of safe_box {:?} fell outside polygon {:?}",
            box_rect,
            cw_poly
        );
    }
}

#[test]
fn test_data_bar_positive_only_solid_and_gradient() {
    let cell = make_rect(10.0, 20.0, 120.0, 24.0);
    let mut spec = DataBarSpec::blue_gradient();
    spec.inset_x_px = 2.0;
    spec.inset_y_px = 2.0;
    spec.height_ratio = 0.8;

    let cells = [(0, 0, cell, 0.0), (1, 0, cell, 50.0), (2, 0, cell, 100.0)];
    let resolved = evaluate_data_bar_range(&spec, &cells, PaintColor::BLACK);
    assert_eq!(resolved.len(), 3);

    // Positive-only range: axis at 0.0 and hidden.
    assert!(!resolved[1].geometry.axis.visible);
    assert!(resolved[1].geometry.axis.normalized_position.abs() < 1e-6);
    assert!(!resolved[1].geometry.negative);
    assert!((resolved[1].geometry.ratio - 0.5).abs() < 1e-6);
    assert!((resolved[2].geometry.ratio - 1.0).abs() < 1e-6);

    // Gradient brush must emit LinearGradient with 2 valid stops.
    let cmds = emit_data_bar_commands(&resolved[2].geometry, &spec);
    let has_gradient = cmds.iter().any(|c| {
        matches!(
            c,
            PaintCommand::FillPath {
                brush: PaintBrush::LinearGradient { stops, .. },
                ..
            } | PaintCommand::FillRect {
                brush: PaintBrush::LinearGradient { stops, .. },
                ..
            } if stops.len() == 2
        )
    });
    assert!(has_gradient, "expected gradient fill for gradient data bar");

    // Solid mode must emit Solid brush.
    let solid_spec = DataBarSpec::emerald_solid();
    let solid_geom =
        compute_data_bar_geometry(cell, 75.0, 0.0, 100.0, &solid_spec, PaintColor::BLACK);
    let solid_cmds = emit_data_bar_commands(&solid_geom, &solid_spec);
    let has_solid = solid_cmds.iter().any(|c| {
        matches!(
            c,
            PaintCommand::FillPath {
                brush: PaintBrush::Solid(_),
                ..
            } | PaintCommand::FillRect {
                brush: PaintBrush::Solid(_),
                ..
            }
        )
    });
    assert!(has_solid, "expected solid brush for solid data bar");
}

#[test]
fn test_data_bar_mixed_positive_negative_axis_split() {
    let cell = make_rect(0.0, 0.0, 104.0, 20.0);
    let mut spec = DataBarSpec::blue_gradient();
    spec.inset_x_px = 2.0; // track_width = 100.0

    let cells = [(0, 0, cell, -40.0), (1, 0, cell, 0.0), (2, 0, cell, 60.0)];
    let resolved = evaluate_data_bar_range(&spec, &cells, PaintColor::BLACK);
    assert_eq!(resolved.len(), 3);

    // Zero axis at |-40| / (60 - (-40)) = 0.4 -> x = 2.0 + 40.0 = 42.0.
    let neg = &resolved[0].geometry;
    let pos = &resolved[2].geometry;
    assert!(neg.axis.visible);
    assert!((neg.axis.normalized_position - 0.4).abs() < 1e-6);
    assert!((neg.axis.x - 42.0).abs() < 1e-6);
    assert!(neg.negative);
    assert_eq!(neg.fill_color, spec.negative_color);
    // Negative bar must end cleanly at axis.x and extend leftward.
    assert!((neg.bar_rect.x + neg.bar_rect.width - neg.axis.x).abs() < 1e-4);
    assert!((neg.bar_rect.width - 40.0).abs() < 1e-4);

    // Positive bar starts at axis.x and extends rightward by 60px.
    assert!(!pos.negative);
    assert_eq!(pos.fill_color, spec.positive_color);
    assert!((pos.bar_rect.x - pos.axis.x).abs() < 1e-4);
    assert!((pos.bar_rect.width - 60.0).abs() < 1e-4);

    // Emitted commands must include the vertical zero-axis StrokeLine.
    let neg_cmds = emit_data_bar_commands(neg, &spec);
    let axis_line = neg_cmds.iter().find(|c| {
        matches!(
            c,
            PaintCommand::StrokeLine { x1, x2, .. }
                if (*x1 - 42.0).abs() < 1e-4 && (*x2 - 42.0).abs() < 1e-4
        )
    });
    assert!(
        axis_line.is_some(),
        "expected vertical zero-axis StrokeLine"
    );
}

#[test]
fn test_data_bar_all_negative_midpoint_rtl_and_show_value_toggle() {
    let cell = make_rect(10.0, 10.0, 104.0, 24.0);
    let mut spec = DataBarSpec::blue_gradient();
    spec.inset_x_px = 2.0;
    spec.show_value = false;

    // All-negative range: axis sits at right edge (1.0).
    let neg_only = compute_data_bar_geometry(cell, -50.0, -100.0, -10.0, &spec, PaintColor::BLACK);
    assert!(neg_only.axis.visible);
    assert!((neg_only.axis.normalized_position - 1.0).abs() < 1e-6);
    assert!(neg_only.negative);
    assert!(neg_only.suppress_value_text);
    assert!(!neg_only.show_value);

    // Midpoint axis mode centers zero at 0.5.
    let mut mid_spec = spec.clone();
    mid_spec.axis_mode = DataBarAxisMode::Midpoint;
    let mid_pos = compute_data_bar_geometry(cell, 25.0, -100.0, 50.0, &mid_spec, PaintColor::BLACK);
    assert!((mid_pos.axis.normalized_position - 0.5).abs() < 1e-6);
    // max(|-100|, |50|) = 100 -> 25/100 * 0.5 = 0.125 of track width.
    assert!((mid_pos.ratio - 0.125).abs() < 1e-6);

    // RightToLeft flips positive bar to extend leftward from axis at 1.0.
    let mut rtl_spec = DataBarSpec::blue_gradient();
    rtl_spec.direction = DataBarDirection::RightToLeft;
    let rtl_geom = compute_data_bar_geometry(cell, 50.0, 0.0, 100.0, &rtl_spec, PaintColor::BLACK);
    assert!((rtl_geom.axis.normalized_position - 1.0).abs() < 1e-6);
    assert!((rtl_geom.bar_rect.x + rtl_geom.bar_rect.width - rtl_geom.axis.x).abs() < 1e-4);
}

#[test]
fn test_color_scale_2_srgb_and_oklab_interpolation() {
    // Oklab roundtrip fidelity across saturated & neutral colors.
    let palette = [
        PaintColor::rgb(255, 0, 0),
        PaintColor::rgb(0, 180, 90),
        PaintColor::rgb(29, 78, 216),
        PaintColor::rgb(245, 245, 245),
        PaintColor::rgb(17, 24, 39),
    ];
    for c in palette {
        let rt = oklab_to_paint_color(paint_color_to_oklab(c));
        assert!(
            (i16::from(rt.r) - i16::from(c.r)).abs() <= 1
                && (i16::from(rt.g) - i16::from(c.g)).abs() <= 1
                && (i16::from(rt.b) - i16::from(c.b)).abs() <= 1,
            "Oklab roundtrip drifted: {:?} -> {:?}",
            c,
            rt
        );
    }

    // sRGB midpoint vs Oklab midpoint between red and green.
    let red = PaintColor::rgb(220, 38, 38);
    let green = PaintColor::rgb(22, 163, 74);
    let mid_srgb = interpolate_paint_color(red, green, 0.5, ColorInterpolationSpace::Srgb);
    let mid_oklab = interpolate_paint_color(red, green, 0.5, ColorInterpolationSpace::Oklab);
    let mid_oklch = interpolate_paint_color(red, green, 0.5, ColorInterpolationSpace::Oklch);
    assert_eq!(mid_srgb, PaintColor::rgb(121, 101, 56));
    // Oklab/Oklch preserve perceptual lightness better than muddy dark sRGB average.
    assert!(relative_luminance(mid_oklab) > relative_luminance(mid_srgb));
    assert!(relative_luminance(mid_oklch) > relative_luminance(mid_srgb));

    // Percentile bound resolution (R-7).
    let sorted = sorted_finite_values(&[10.0, 20.0, 30.0, 40.0, 100.0]);
    let p50 = compute_percentile_sorted(&sorted, 50.0).expect("median");
    let p25 = compute_percentile_sorted(&sorted, 25.0).expect("q1");
    assert!((p50 - 30.0).abs() < 1e-6);
    assert!((p25 - 20.0).abs() < 1e-6);

    let spec = ColorScaleSpec::Two(ColorScale2Spec::white_to_blue());
    let samples = [(0, 0, 10.0), (1, 0, 55.0), (2, 0, 100.0)];
    let eval = evaluate_color_scale_range(&spec, &samples, PaintColor::rgb(17, 24, 39));
    assert_eq!(eval.len(), 3);
    assert!((eval[0].normalized_t - 0.0).abs() < 1e-6);
    assert!((eval[2].normalized_t - 1.0).abs() < 1e-6);
    // Deep blue max cell should flip dark text to white for WCAG AA legibility.
    assert!(eval[2].text_resolution.flipped);
    assert_eq!(eval[2].text_resolution.text_color, PaintColor::WHITE);
    assert!(eval[2].text_resolution.contrast_ratio >= 4.5);
}

#[test]
fn test_color_scale_3_heatmap_and_wcag_contrast_flip() {
    let mut scale3 = ColorScale3Spec::viridis_like();
    scale3.mid_bound = ScaleBound::Percentile(50.0);
    scale3.space = ColorInterpolationSpace::Oklab;
    let spec = ColorScaleSpec::Three(scale3.clone());

    let samples = [
        (0, 0, 0.0),
        (1, 0, 25.0),
        (2, 0, 50.0),
        (3, 0, 75.0),
        (4, 0, 100.0),
    ];
    let res = evaluate_color_scale_range(&spec, &samples, PaintColor::rgb(17, 24, 39));
    assert_eq!(res.len(), 5);
    assert_eq!(res[0].fill_color, scale3.min_color);
    assert_eq!(res[2].fill_color, scale3.mid_color);
    assert_eq!(res[4].fill_color, scale3.max_color);

    // Deep purple min cell MUST flip dark text to crisp white (high contrast).
    assert!(res[0].text_resolution.flipped);
    assert_eq!(res[0].text_resolution.text_color, PaintColor::WHITE);
    assert!(res[0].text_resolution.contrast_ratio >= 7.0);
    assert_eq!(res[0].text_resolution.level, WcagContrastLevel::Aaa);

    // Bright yellow max cell keeps dark text (no flip needed, already AAA).
    assert!(!res[4].text_resolution.flipped);
    assert!(res[4].text_resolution.contrast_ratio >= 7.0);
}

#[test]
fn test_wcag_relative_luminance_and_contrast_policy() {
    assert!((relative_luminance(PaintColor::BLACK) - 0.0).abs() < 1e-9);
    assert!((relative_luminance(PaintColor::WHITE) - 1.0).abs() < 1e-9);
    assert!((wcag_contrast_ratio(PaintColor::BLACK, PaintColor::WHITE) - 21.0).abs() < 1e-6);
    assert!(
        (wcag_contrast_ratio(
            PaintColor::rgb(120, 120, 120),
            PaintColor::rgb(120, 120, 120)
        ) - 1.0)
            .abs()
            < 1e-6
    );

    let keep = choose_contrasting_text_color(
        PaintColor::BLACK,
        PaintColor::rgb(20, 20, 20),
        ContrastTextPolicy::KeepOriginal,
    );
    assert!(!keep.flipped);
    assert_eq!(keep.level, WcagContrastLevel::Fail);

    let custom = choose_contrasting_text_color(
        PaintColor::rgb(15, 23, 42),
        PaintColor::rgb(30, 41, 59),
        ContrastTextPolicy::PreferCustom {
            dark_text: PaintColor::BLACK,
            light_text: PaintColor::rgb(248, 250, 252),
            min_ratio: 4.5,
        },
    );
    assert!(custom.flipped);
    assert_eq!(custom.text_color, PaintColor::rgb(248, 250, 252));
    assert!(custom.contrast_ratio >= 10.0);
}

#[test]
fn test_icon_sets_all_10_families_vector_emission() {
    let mut tree = SceneLayerTree::new(0, 600.0, 400.0);
    let palette = IconPalette::office_classic();
    let mut total_glyphs = 0usize;

    for (f_idx, &family) in IconSetFamily::ALL.iter().enumerate() {
        let tiers = family.tier_count();
        assert!((3..=5).contains(&tiers));
        for tier in 0..tiers {
            let icon_box = make_rect(
                20.0 + (tier as f64) * 28.0,
                20.0 + (f_idx as f64) * 28.0,
                16.0,
                16.0,
            );
            let cmds = emit_icon_glyph_commands(family, tier, icon_box, &palette, 0.85);
            assert!(
                !cmds.is_empty(),
                "family {:?} tier {} emitted zero commands",
                family,
                tier
            );
            assert!(!family.tier_label(tier).is_empty());
            tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));
            total_glyphs += 1;
        }
    }

    // 6 families * 3 + 2 families * 4 + 2 families * 5 = 18 + 8 + 10 = 36 distinct vector glyphs!
    assert_eq!(total_glyphs, 36);
    let report = validate_scene_tree(&tree, None);
    assert!(
        report.is_valid() && report.warning_count() == 0,
        "all 10 icon families must produce valid SceneLayerTree: {:?}",
        report.issues
    );
}

#[test]
fn test_harvey_quarters_5_and_stars_half_geometry() {
    let box_rect = make_rect(10.0, 10.0, 16.0, 16.0);
    let palette = IconPalette::office_classic();

    // Harvey 0% = 1 ellipse (empty ring)
    let h0 = emit_icon_glyph_commands(IconSetFamily::HarveyQuarters5, 0, box_rect, &palette, 0.8);
    assert_eq!(h0.len(), 1);
    assert!(matches!(h0[0], PaintCommand::DrawEllipse { .. }));

    // Harvey 25%, 50%, 75% each emit a pie FillPath + crisp rim ellipses
    for q in 1..=3 {
        let hq =
            emit_icon_glyph_commands(IconSetFamily::HarveyQuarters5, q, box_rect, &palette, 0.8);
        assert!(
            hq.iter()
                .any(|c| matches!(c, PaintCommand::FillPath { .. })),
            "Harvey quarter {q} must emit ArcMode::Pie FillPath"
        );
    }

    // Harvey 100% = full filled ellipse
    let h4 = emit_icon_glyph_commands(IconSetFamily::HarveyQuarters5, 4, box_rect, &palette, 0.8);
    assert!(h4.len() >= 2);

    // Stars3 half-star emits backdrop star + left-half gold polygon + outline stroke
    let star_half = emit_icon_glyph_commands(IconSetFamily::Stars3, 1, box_rect, &palette, 0.8);
    let fill_paths = star_half
        .iter()
        .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
        .count();
    assert_eq!(
        fill_paths, 2,
        "half-star needs inactive base + gold left half"
    );

    // Verify arrow angles for Arrows5
    assert_eq!(arrow_angle_deg(IconSetFamily::Arrows5, 0), Some(90.0));
    assert_eq!(arrow_angle_deg(IconSetFamily::Arrows5, 2), Some(0.0));
    assert_eq!(arrow_angle_deg(IconSetFamily::Arrows5, 4), Some(-90.0));
}

#[test]
fn test_icon_set_thresholds_reverse_and_icon_only_mode() {
    let cell = make_rect(0.0, 0.0, 90.0, 22.0);
    let samples = [(0, 0, cell, 10.0), (1, 0, cell, 50.0), (2, 0, cell, 90.0)];

    // Explicit numeric thresholds + reverse + icon_only
    let spec = IconSetSpec::new(IconSetFamily::TrafficLightsRimmed)
        .with_thresholds(vec![
            IconThreshold::number_gte(40.0),
            IconThreshold::number_gt(80.0),
        ])
        .with_reverse(true)
        .with_icon_only(true);

    let resolved = evaluate_icon_set_range(&spec, &samples);
    assert_eq!(resolved.len(), 3);
    // Reversed: 10 (<40 -> raw 0 -> reversed 2), 50 (>=40 -> raw 1 -> reversed 1), 90 (>80 -> raw 2 -> reversed 0).
    assert_eq!(resolved[0].tier, 2);
    assert_eq!(resolved[1].tier, 1);
    assert_eq!(resolved[2].tier, 0);

    // icon_only centers the icon and suppresses text.
    assert!(resolved[0].suppress_value_text);
    assert!((resolved[0].reserved_text_inset_left).abs() < 1e-6);
    let expected_cx = cell.x + cell.width * 0.5;
    let icon_cx = resolved[0].icon_box.x + resolved[0].icon_box.width * 0.5;
    assert!((icon_cx - expected_cx).abs() < 1e-4);

    // Left-aligned with text visible reserves left inset cleanly.
    let left_spec = IconSetSpec::new(IconSetFamily::Ratings4).with_alignment(IconAlignment::Left);
    let left_res = evaluate_icon_set_range(&left_spec, &samples);
    assert!(!left_res[0].suppress_value_text);
    assert!(left_res[0].reserved_text_inset_left > left_res[0].icon_box.width);
}

#[test]
fn test_sparkline_line_markers_zero_axis_and_smooth_curve() {
    let cell = make_rect(10.0, 10.0, 120.0, 32.0);
    let mut style = SparklineStyle::line_default();
    style.smooth_curve = true;
    style.area_fill_color = Some(PaintColor::rgba(37, 99, 235, 45));
    style.normal_band = Some((0.0, 10.0));
    style.show_mean_line = true;
    style.markers.show_high = true;
    style.markers.show_low = true;
    style.markers.show_first = true;
    style.markers.show_last = true;
    style.markers.show_negative = true;

    let series = SparklineSeries::from_values(vec![-5.0, 4.0, 15.0, -2.0, 9.0], style.clone());
    let layout = layout_sparkline(0, 0, cell, &series, None);

    assert_eq!(layout.high_index, Some(2));
    assert_eq!(layout.low_index, Some(0));
    assert_eq!(layout.first_index, Some(0));
    assert_eq!(layout.last_index, Some(4));
    assert!(layout.bounds.zero_visible);
    assert!(layout.bounds.zero_y > layout.plot_rect.y);
    assert!(layout.bounds.zero_y < layout.plot_rect.y + layout.plot_rect.height);

    // High point must be strictly above low point (smaller screen Y).
    assert!(layout.points[2].y < layout.points[0].y);

    let cmds = emit_sparkline_commands(&layout, &style);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokePath { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::FillPath { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawEllipse { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );
}

#[test]
fn test_sparkline_column_and_win_loss_positive_negative() {
    let cell = make_rect(0.0, 0.0, 100.0, 30.0);

    // Column sparkline with positive & negative bars.
    let col_style = SparklineStyle::column_default();
    let col_series = SparklineSeries::from_values(vec![10.0, -5.0, 20.0, -10.0], col_style.clone());
    let col_layout = layout_sparkline(0, 0, cell, &col_series, None);
    assert_eq!(col_layout.bars.len(), 4);
    assert!(col_layout.bounds.zero_visible);
    // Positive bar ends at zero_y; negative bar starts at zero_y.
    assert!(!col_layout.bars[0].is_negative);
    assert!(
        (col_layout.bars[0].rect.y + col_layout.bars[0].rect.height - col_layout.bounds.zero_y)
            .abs()
            < 1e-4
    );
    assert!(col_layout.bars[1].is_negative);
    assert!((col_layout.bars[1].rect.y - col_layout.bounds.zero_y).abs() < 1e-4);

    // WinLoss sparkline skips exact 0.0 ties and gives uniform bar heights for wins/losses.
    let wl_style = SparklineStyle::win_loss_default();
    let wl_series = SparklineSeries::from_values(vec![100.0, 0.0, -0.5, 2.0], wl_style.clone());
    let wl_layout = layout_sparkline(0, 1, cell, &wl_series, None);
    assert_eq!(wl_layout.bars.len(), 3, "zero tie must produce no bar");
    assert!((wl_layout.bars[0].rect.height - wl_layout.bars[2].rect.height).abs() < 1e-4);
    assert!(wl_layout.bars[1].is_negative);
}

#[test]
fn test_sparkline_group_shared_scaling_and_empty_policies() {
    let rect_a = make_rect(0.0, 0.0, 100.0, 30.0);
    let rect_b = make_rect(0.0, 30.0, 100.0, 30.0);

    let mut gap_style = SparklineStyle::line_default();
    gap_style.empty_policy = EmptyCellPolicy::Gap;
    let mut connect_style = SparklineStyle::line_default();
    connect_style.empty_policy = EmptyCellPolicy::Connect;

    let group = SparklineGroup {
        group_id: "revenue-trend".to_string(),
        axis_mode: SparklineGroupAxisMode::SharedGroup,
        members: vec![
            SparklineGroupMember {
                row: 0,
                col: 3,
                cell_rect: rect_a,
                series: SparklineSeries::from_options(
                    vec![Some(10.0), None, Some(20.0), Some(15.0)],
                    gap_style,
                ),
            },
            SparklineGroupMember {
                row: 1,
                col: 3,
                cell_rect: rect_b,
                series: SparklineSeries::from_options(
                    vec![Some(50.0), None, Some(100.0), Some(80.0)],
                    connect_style,
                ),
            },
        ],
    };

    let shared = solve_sparkline_group_bounds(&group).expect("shared bounds");
    assert!((shared.0 - 10.0).abs() < 1e-6);
    assert!((shared.1 - 100.0).abs() < 1e-6);

    let layouts = layout_sparkline_group(&group);
    assert_eq!(layouts.len(), 2);
    // Both rows must share identical [10.0, 100.0] vertical bounds.
    assert!((layouts[0].bounds.y_min - 10.0).abs() < 1e-6);
    assert!((layouts[0].bounds.y_max - 100.0).abs() < 1e-6);
    assert!((layouts[1].bounds.y_min - 10.0).abs() < 1e-6);
    assert!((layouts[1].bounds.y_max - 100.0).abs() < 1e-6);

    // Row 0 uses Gap -> 2 disconnected segments ([10], [20, 15]).
    assert_eq!(layouts[0].line_segments.len(), 2);
    // Row 1 uses Connect -> 1 continuous bridged segment ([50, 100, 80]).
    assert_eq!(layouts[1].line_segments.len(), 1);
    assert_eq!(layouts[1].line_segments[0].len(), 3);
}

#[test]
fn test_diagonal_split_1_diagonal_2_label_non_overlapping_safe_boxes() {
    let cell = make_rect(20.0, 30.0, 140.0, 56.0);
    for mode in [
        DiagonalSplitMode::SingleBackslash,
        DiagonalSplitMode::SingleSlash,
    ] {
        let spec = DiagonalHeaderSpec::two_label(mode, "연도", "부서");
        let solved = solve_diagonal_header(cell, &spec);
        assert_eq!(solved.dividers.len(), 1);
        assert_eq!(solved.regions.len(), 2);

        let area_sum: f64 = solved.regions.iter().map(|r| r.area_px2).sum();
        assert!((area_sum - cell.width * cell.height).abs() < 1e-4);

        for reg in &solved.regions {
            assert!(reg.safe_box.width > 10.0 && reg.safe_box.height > 8.0);
            assert_all_four_corners_inside(reg.safe_box, &reg.polygon);
        }
        assert!(
            rect_intersection_area(solved.regions[0].safe_box, solved.regions[1].safe_box) <= 1e-9,
            "2-label diagonal safe boxes overlapped for {:?}",
            mode
        );
    }
}

#[test]
fn test_diagonal_split_2_diagonal_3_label_corner_fans_non_overlapping() {
    let cell = make_rect(10.0, 10.0, 180.0, 72.0);
    let fan_modes = [
        DiagonalSplitMode::CornerFanTopLeft,
        DiagonalSplitMode::CornerFanBottomRight,
        DiagonalSplitMode::CornerFanTopRight,
        DiagonalSplitMode::CornerFanBottomLeft,
    ];

    for mode in fan_modes {
        let spec = DiagonalHeaderSpec::three_label_fan(mode, "분기", "지역", "지표");
        let solved = solve_diagonal_header(cell, &spec);
        assert_eq!(solved.dividers.len(), 2);
        assert_eq!(solved.regions.len(), 3);

        let area_sum: f64 = solved.regions.iter().map(|r| r.area_px2).sum();
        assert!(
            (area_sum - cell.width * cell.height).abs() < 1e-3,
            "3-label fan area conservation failed for {:?}",
            mode
        );

        for reg in &solved.regions {
            assert!(reg.safe_box.width > 6.0 && reg.safe_box.height > 6.0);
            assert_all_four_corners_inside(reg.safe_box, &reg.polygon);
        }
        for i in 0..3 {
            for j in (i + 1)..3 {
                assert!(
                    rect_intersection_area(solved.regions[i].safe_box, solved.regions[j].safe_box)
                        <= 1e-9,
                    "3-label fan safe boxes {i} and {j} overlapped for {:?}",
                    mode
                );
            }
        }
    }
}

#[test]
fn test_diagonal_split_x_cross_4_label_non_overlapping_safe_boxes() {
    let cell = make_rect(50.0, 40.0, 160.0, 80.0);
    let spec = DiagonalHeaderSpec::four_label_cross("상단", "우측", "하단", "좌측");
    let solved = solve_diagonal_header(cell, &spec);
    assert_eq!(solved.dividers.len(), 2);
    assert_eq!(solved.regions.len(), 4);

    let area_sum: f64 = solved.regions.iter().map(|r| r.area_px2).sum();
    assert!((area_sum - cell.width * cell.height).abs() < 1e-3);

    for reg in &solved.regions {
        assert!(reg.safe_box.width > 8.0 && reg.safe_box.height > 6.0);
        assert_all_four_corners_inside(reg.safe_box, &reg.polygon);
    }
    for i in 0..4 {
        for j in (i + 1)..4 {
            assert!(
                rect_intersection_area(solved.regions[i].safe_box, solved.regions[j].safe_box)
                    <= 1e-9,
                "4-label CrossX safe boxes {i} and {j} overlapped"
            );
        }
    }

    let cmds = emit_diagonal_header_commands(&solved, &spec);
    let text_cmds = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
        .count();
    assert_eq!(text_cmds, 4);
}

#[test]
fn test_12_zone_banded_table_style_priority_cascade() {
    assert_eq!(TableBandZone::CONDITIONAL_TWELVE.len(), 12);
    assert_eq!(TableBandZone::ALL.len(), 13);

    let mut style = BandedTableStyle::office_blue_medium();
    style.options = TableBandOptions {
        header_row: true,
        total_row: true,
        first_col: true,
        last_col: true,
        row_stripes: true,
        col_stripes: true,
        header_row_count: 1,
        total_row_count: 1,
        row_band_size: 1,
        col_band_size: 1,
    };

    // 5x5 table: row 0 = header, row 4 = total, col 0 = firstCol, col 4 = lastCol.
    // Top-left corner (0, 0): WholeTable < FirstCol < HeaderRow < TopLeftCorner
    let nw = resolve_banded_cell_style(0, 0, 1, 1, 5, 5, &style, None);
    assert_eq!(nw.winning_zone, TableBandZone::TopLeftCorner);
    assert_eq!(
        nw.fill_color,
        style.conditional_zones[&TableBandZone::TopLeftCorner].fill_color
    );

    // Top-right corner (0, 4)
    let ne = resolve_banded_cell_style(0, 4, 1, 1, 5, 5, &style, None);
    assert_eq!(ne.winning_zone, TableBandZone::TopRightCorner);

    // Bottom-left corner (4, 0)
    let sw = resolve_banded_cell_style(4, 0, 1, 1, 5, 5, &style, None);
    assert_eq!(sw.winning_zone, TableBandZone::BottomLeftCorner);

    // Bottom-right corner (4, 4)
    let se = resolve_banded_cell_style(4, 4, 1, 1, 5, 5, &style, None);
    assert_eq!(se.winning_zone, TableBandZone::BottomRightCorner);

    // Body cell (1, 1): matches WholeTable, OddColBand, OddRowBand -> RowBand beats ColBand!
    let body_odd = resolve_banded_cell_style(1, 1, 1, 1, 5, 5, &style, None);
    assert_eq!(body_odd.winning_zone, TableBandZone::OddRowBand);
    assert!(body_odd.matched_zones.contains(&TableBandZone::OddColBand));
    assert_eq!(
        body_odd.fill_color,
        style.conditional_zones[&TableBandZone::OddRowBand].fill_color
    );

    // FirstCol body cell (1, 0): FirstCol beats RowBand.
    let first_col_body = resolve_banded_cell_style(1, 0, 1, 1, 5, 5, &style, None);
    assert_eq!(first_col_body.winning_zone, TableBandZone::FirstCol);

    // Direct cell override beats even TopLeftCorner!
    let custom_fill = PaintColor::rgb(255, 0, 128);
    let direct = ZoneStylePatch::default().with_fill(custom_fill);
    let overridden = resolve_banded_cell_style(0, 0, 1, 1, 5, 5, &style, Some(&direct));
    assert_eq!(overridden.fill_color, Some(custom_fill));
}

#[test]
fn test_banded_table_multi_row_bands_and_presets() {
    let mut style = BandedTableStyle::hancom_slate_official();
    style.options = TableBandOptions {
        header_row: true,
        total_row: true,
        first_col: false,
        last_col: false,
        row_stripes: true,
        col_stripes: false,
        header_row_count: 2,
        total_row_count: 1,
        row_band_size: 2,
        col_band_size: 1,
    };

    // Rows 0..=1 are headers; rows 2..=3 are OddRowBand (band 0); rows 4..=5 are EvenRowBand (band 1); row 6 is TotalRow.
    let grid = resolve_banded_table(7, 3, &style, &BTreeMap::new());
    assert_eq!(grid[0][1].winning_zone, TableBandZone::HeaderRow);
    assert_eq!(grid[1][1].winning_zone, TableBandZone::HeaderRow);
    assert_eq!(grid[2][1].winning_zone, TableBandZone::OddRowBand);
    assert_eq!(grid[3][1].winning_zone, TableBandZone::OddRowBand);
    assert_eq!(grid[4][1].winning_zone, TableBandZone::EvenRowBand);
    assert_eq!(grid[5][1].winning_zone, TableBandZone::EvenRowBand);
    assert_eq!(grid[6][1].winning_zone, TableBandZone::TotalRow);

    // All 6 institutional presets emit valid PaintCommands.
    let presets = [
        BandedTableStyle::office_blue_medium(),
        BandedTableStyle::hancom_slate_official(),
        BandedTableStyle::emerald_financial(),
        BandedTableStyle::executive_navy(),
        BandedTableStyle::amber_report(),
        BandedTableStyle::minimal_monochrome(),
    ];
    let cell = make_rect(0.0, 0.0, 80.0, 24.0);
    for preset in &presets {
        let resolved = resolve_banded_cell_style(0, 0, 1, 1, 4, 4, preset, None);
        let cmds = emit_banded_cell_commands(cell, &resolved, true);
        assert!(
            !cmds.is_empty(),
            "preset {} emitted no commands",
            preset.name
        );
    }
}

#[test]
fn test_cell_overflow_red_triangle_and_hancom_badge_markers() {
    let cell = make_rect(100.0, 50.0, 80.0, 24.0);
    let corners = [
        OverflowMarkerCorner::TopRight,
        OverflowMarkerCorner::BottomRight,
        OverflowMarkerCorner::TopLeft,
        OverflowMarkerCorner::BottomLeft,
        OverflowMarkerCorner::RightEdgeCenter,
    ];
    for corner in corners {
        let spec = OverflowMarkerSpec::red_triangle(corner);
        let verts = compute_overflow_triangle_vertices(cell, &spec).expect("triangle verts");
        for (vx, vy) in verts {
            assert!(vx >= cell.x && vx <= cell.x + cell.width);
            assert!(vy >= cell.y && vy <= cell.y + cell.height);
        }
        let cmds = emit_overflow_marker_commands(cell, &spec);
        assert_eq!(cmds.len(), 2, "filled triangle + crisp border stroke");
    }

    // Hancom `+` overflow badge emits 1 rect + 2 cross lines.
    let badge_spec = OverflowMarkerSpec::hancom_overflow_badge();
    let badge_cmds = emit_overflow_marker_commands(cell, &badge_spec);
    assert_eq!(badge_cmds.len(), 3);

    // Tiny cell still stays strictly inside cell bounds without panicking.
    let tiny = make_rect(0.0, 0.0, 5.0, 5.0);
    let tiny_cmds = emit_overflow_marker_commands(tiny, &OverflowMarkerSpec::default());
    assert!(!tiny_cmds.is_empty());
}

#[test]
fn test_end_to_end_visual_fx_renderer_and_validate_scene_tree() {
    let mut plan = TableVisualFxPlan::from_uniform_grid(6, 5, 40.0, 60.0, 110.0, 28.0)
        .with_banded_style(BandedTableStyle::office_blue_medium());

    // Row 0 Col 0: 3-label diagonal split header
    if let Some(c00) = plan.cell_mut(0, 0) {
        c00.diagonal_header = Some(DiagonalHeaderSpec::three_label_fan(
            DiagonalSplitMode::CornerFanTopLeft,
            "월별",
            "구분",
            "부서",
        ));
    }

    // Populate numeric values across body rows 1..=4 for Col 1 (ColorScale3), Col 2 (DataBar), Col 3 (IconSet)
    let scale_vals = [10.0, 40.0, 75.0, 100.0];
    let bar_vals = [-35.0, 15.0, 80.0, -10.0];
    let icon_vals = [5.0, 35.0, 65.0, 95.0];

    for idx in 0..4 {
        let r = idx + 1;
        if let Some(c) = plan.cell_mut(r, 1) {
            c.numeric_value = Some(scale_vals[idx]);
        }
        if let Some(c) = plan.cell_mut(r, 2) {
            c.numeric_value = Some(bar_vals[idx]);
        }
        if let Some(c) = plan.cell_mut(r, 3) {
            c.numeric_value = Some(icon_vals[idx]);
        }
    }

    // Add range rules
    plan.add_color_scale_rule(
        FxCellRange::column(1, 1, 4),
        ColorScaleSpec::Three(ColorScale3Spec::viridis_like()),
    );
    plan.add_data_bar_rule(FxCellRange::column(2, 1, 4), DataBarSpec::blue_gradient());
    plan.add_icon_set_rule(
        FxCellRange::column(3, 1, 4),
        IconSetSpec::new(IconSetFamily::HarveyQuarters5),
    );

    // Col 4: Shared-range SparklineGroup across rows 1..=4
    let mut members = Vec::new();
    for r in 1..=4 {
        if let Some(cell) = plan.cell(r, 4) {
            let k = r as f64;
            members.push(SparklineGroupMember {
                row: r,
                col: 4,
                cell_rect: cell.rect,
                series: SparklineSeries::from_values(
                    vec![-2.0 * k, 4.0 * k, 3.0 * k, 9.0 * k],
                    SparklineStyle::line_default(),
                ),
            });
        }
    }
    plan.add_sparkline_group(SparklineGroup {
        group_id: "col4-trends".to_string(),
        axis_mode: SparklineGroupAxisMode::SharedGroup,
        members,
    });

    // Overflow red-triangle markers on two cells (one print-visible, one editor-only)
    if let Some(c51) = plan.cell_mut(5, 1) {
        c51.overflow_marker = Some(OverflowMarkerSpec::red_triangle(
            OverflowMarkerCorner::TopRight,
        ));
    }
    if let Some(c54) = plan.cell_mut(5, 4) {
        let mut badge = OverflowMarkerSpec::hancom_overflow_badge();
        badge.editor_only = true;
        c54.overflow_marker = Some(badge);
    }

    let renderer = TableVisualFxRenderer::new(
        TableVisualFxConfig::for_page(0, 793.7, 1122.5).with_table_id("tbl-kpi"),
    );
    let output = renderer.render_plan(&plan);

    assert!(
        output.validation.is_valid(),
        "SceneLayerTree validation failed: {:?}",
        output.validation.issues
    );
    assert_eq!(output.stats.validation_errors, 0);
    assert_eq!(output.stats.validation_warnings, 0);
    assert_eq!(output.stats.banded_cells, 30);
    assert_eq!(output.stats.color_scale_cells, 4);
    assert_eq!(output.stats.data_bar_cells, 4);
    assert_eq!(output.stats.icon_cells, 4);
    assert_eq!(output.stats.sparkline_cells, 4);
    assert_eq!(output.stats.diagonal_header_cells, 1);
    assert_eq!(output.stats.overflow_marker_cells, 2);
    assert!(output.stats.contrast_flipped_cells >= 1);
    assert!(output.stats.total_commands > 50);

    // Double-check directly via paint::validate_scene_tree.
    let direct_val = validate_scene_tree(&output.scene_tree, None);
    assert!(direct_val.is_valid());
    assert_eq!(direct_val.warning_count(), 0);
}

#[test]
fn test_cond_format_bridge_and_degenerate_input_safety() {
    // 1. Bridge tables_pro::cond_format::ConditionalFormatReport into TableVisualFxPlan.
    let mut plan = TableVisualFxPlan::from_uniform_grid(3, 3, 0.0, 0.0, 90.0, 24.0);
    let mut report = ConditionalFormatReport::default();
    report.cells.insert(
        (1, 0),
        CellFormatEval {
            row: 1,
            col: 0,
            background_color: Some(ColorRef::rgb(25, 40, 95)),
            text_color: None,
            bold: Some(true),
            italic: None,
            data_bar: Some(DataBarFill {
                ratio: 0.65,
                axis_position: 0.25,
                negative: false,
                fill_color: ColorRef::rgb(59, 130, 246),
                border_color: Some(ColorRef::rgb(30, 64, 175)),
                gradient: true,
                show_value: false,
            }),
            icon: Some(IconGlyph::TrafficGreen),
            annotate_icon_text: false,
            matched_rule_indices: vec![0, 1],
        },
    );
    let applied = plan.apply_cond_format_report(&report);
    assert_eq!(applied, 1);

    // 2. Inject degenerate cell geometry and NaN/Inf numeric values.
    plan.add_cell(
        CellVisualFx::new(2, 2, make_rect(f64::NAN, 10.0, -5.0, 0.0))
            .with_numeric_value(f64::INFINITY)
            .with_overflow_marker(OverflowMarkerSpec::default()),
    );
    if let Some(zero_cell) = plan.cell_mut(0, 2) {
        zero_cell.rect = make_rect(50.0, 50.0, 0.0, 0.0);
        zero_cell.sparkline = Some(SparklineSeries::from_values(
            vec![f64::NAN, f64::INFINITY, 5.0],
            SparklineStyle::line_default(),
        ));
    }

    let renderer = TableVisualFxRenderer::default();
    let output = renderer.render_plan(&plan);
    assert!(
        output.validation.is_valid(),
        "degenerate inputs must never emit invalid Paint IR: {:?}",
        output.validation.issues
    );
    assert!(output.text_adjustments[&(1, 0)].suppress_value_text);
    assert!(output.text_adjustments[&(1, 0)].contrast_flipped);
}

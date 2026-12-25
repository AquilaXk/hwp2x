//! Comprehensive verification suite for Wave 16 Pro Charts:
//! 3D camera projection & Painter's sorting, Lambert shading, 3D Column/Bar/Pie/Surface meshes,
//! Box-and-Whisker, Histogram, Waterfall, Funnel, Squarified Treemap, Sunburst, and Sparklines.

use super::*;
use crate::ooxml_chart::parser::parse_chart_model;
use crate::ooxml_chart::theme::ChartTheme;
use crate::ooxml_chart::types::BarShape3D;
use crate::paint::{PaintBrush, PaintColor, PaintCommand};
use crate::units::RectPx;
use std::f64::consts::TAU;

fn rect(x: f64, y: f64, w: f64, h: f64) -> RectPx {
    RectPx {
        x,
        y,
        width: w,
        height: h,
    }
}

fn assert_all_commands_finite(cmds: &[PaintCommand]) {
    assert!(!cmds.is_empty(), "expected non-empty PaintCommand stream");
    for cmd in cmds {
        match cmd {
            PaintCommand::FillRect { rect, brush } => {
                assert!(
                    rect.x.is_finite()
                        && rect.y.is_finite()
                        && rect.width.is_finite()
                        && rect.height.is_finite()
                        && rect.width >= 0.0
                        && rect.height >= 0.0
                );
                assert!(brush.is_finite());
            }
            PaintCommand::StrokeRect { rect, stroke, .. } => {
                assert!(
                    rect.x.is_finite()
                        && rect.y.is_finite()
                        && rect.width.is_finite()
                        && rect.height.is_finite()
                );
                assert!(stroke.is_finite());
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                ..
            } => {
                assert!(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite());
                assert!(stroke.is_finite());
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                assert!(
                    cx.is_finite()
                        && cy.is_finite()
                        && rx.is_finite()
                        && ry.is_finite()
                        && *rx >= 0.0
                        && *ry >= 0.0
                );
                if let Some(b) = fill {
                    assert!(b.is_finite());
                }
                if let Some((st, _)) = stroke {
                    assert!(st.is_finite());
                }
            }
            PaintCommand::FillPath { path, brush, .. } => {
                assert!(path.is_finite());
                assert!(brush.is_finite());
            }
            PaintCommand::StrokePath { path, stroke, .. } => {
                assert!(path.is_finite());
                assert!(stroke.is_finite());
            }
            PaintCommand::DrawText {
                x,
                y,
                font_size_px,
                width_px,
                ..
            } => {
                assert!(
                    x.is_finite()
                        && y.is_finite()
                        && font_size_px.is_finite()
                        && *font_size_px >= 0.0
                        && width_px.is_finite()
                );
            }
            _ => {}
        }
    }
}

// ============================================================================
// 1. 3D Camera Projection, Painter's Algorithm & Lambert Shading
// ============================================================================

#[test]
fn camera_3d_perspective_foreshortening_vs_orthographic_and_right_angle() {
    let vp = rect(0.0, 0.0, 400.0, 300.0);

    // True perspective camera looking straight down -Z
    let persp = Camera3D::perspective(0.0, 0.0, 45.0);
    let near_l = persp.project_point(Vec3::new(-0.5, 0.0, 0.6), vp);
    let near_r = persp.project_point(Vec3::new(0.5, 0.0, 0.6), vp);
    let far_l = persp.project_point(Vec3::new(-0.5, 0.0, -0.6), vp);
    let far_r = persp.project_point(Vec3::new(0.5, 0.0, -0.6), vp);

    let near_span = (near_r.x - near_l.x).abs();
    let far_span = (far_r.x - far_l.x).abs();
    assert!(
        near_span > far_span * 1.15,
        "perspective must foreshorten distant segments: near={near_span}, far={far_span}"
    );
    assert!(
        far_l.depth > near_l.depth,
        "farther point must have strictly larger camera depth"
    );

    // Orthographic camera: no perspective foreshortening
    let ortho = Camera3D::orthographic(0.0, 0.0);
    let o_near = (ortho.project_point(Vec3::new(0.5, 0.0, 0.6), vp).x
        - ortho.project_point(Vec3::new(-0.5, 0.0, 0.6), vp).x)
        .abs();
    let o_far = (ortho.project_point(Vec3::new(0.5, 0.0, -0.6), vp).x
        - ortho.project_point(Vec3::new(-0.5, 0.0, -0.6), vp).x)
        .abs();
    assert!(
        (o_near - o_far).abs() < 1e-6,
        "orthographic span must be depth-invariant: near={o_near}, far={o_far}"
    );

    // Right-angle axes mode keeps X horizontal and Y vertical on screen
    let r_ang = Camera3D {
        rot_x_deg: 20.0,
        rot_y_deg: 30.0,
        perspective_deg: 0.0,
        depth_percent: 100.0,
        right_angle_axes: true,
    };
    let origin = r_ang.project_point(Vec3::new(0.0, 0.0, 0.0), vp);
    let px = r_ang.project_point(Vec3::new(1.0, 0.0, 0.0), vp);
    let py = r_ang.project_point(Vec3::new(0.0, 1.0, 0.0), vp);
    let pz = r_ang.project_point(Vec3::new(0.0, 0.0, -1.0), vp);
    assert!(
        (px.y - origin.y).abs() < 1e-6,
        "X axis must stay horizontal"
    );
    assert!((py.x - origin.x).abs() < 1e-6, "Y axis must stay vertical");
    assert!(
        (pz.x - origin.x).abs() > 1.0 && (pz.y - origin.y).abs() > 1.0,
        "Z axis must recede obliquely in right-angle-axes mode"
    );
}

#[test]
fn painters_algorithm_depth_order_and_lambert_shading() {
    let vp = rect(0.0, 0.0, 320.0, 240.0);
    let cam = Camera3D::perspective(0.0, 0.0, 35.0);
    let mut scene = Scene3D::new();
    scene.light_dir = Vec3::new(0.0, 0.0, 1.0); // Headlight along +Z

    // Face 0: NEAR quad at z = +0.8 facing +Z (aligned with light)
    scene.push_face(Face3D::new(
        vec![
            Vec3::new(-0.4, -0.4, 0.8),
            Vec3::new(0.4, -0.4, 0.8),
            Vec3::new(0.4, 0.4, 0.8),
            Vec3::new(-0.4, 0.4, 0.8),
        ],
        PaintColor::rgb(100, 150, 200),
    ));

    // Face 1: FAR quad at z = -0.8 facing +Z
    scene.push_face(Face3D::new(
        vec![
            Vec3::new(-0.4, -0.4, -0.8),
            Vec3::new(0.4, -0.4, -0.8),
            Vec3::new(0.4, 0.4, -0.8),
            Vec3::new(-0.4, 0.4, -0.8),
        ],
        PaintColor::rgb(200, 80, 80),
    ));

    // Face 2: MID quad at z = 0.0 tilted 60° away from light
    let ang = 60.0_f64.to_radians();
    let dx = 0.3 * ang.cos();
    let dz = 0.3 * ang.sin();
    scene.push_face(Face3D::new(
        vec![
            Vec3::new(-dx, -0.3, dz),
            Vec3::new(dx, -0.3, -dz),
            Vec3::new(dx, 0.3, -dz),
            Vec3::new(-dx, 0.3, dz),
        ],
        PaintColor::rgb(100, 150, 200),
    ));

    let sorted = scene.project_and_sort(&cam, vp);
    assert_eq!(sorted.len(), 3);
    // Painter's Algorithm draws FAR (1) -> MID (2) -> NEAR (0)
    assert_eq!(sorted[0].face_index, 1);
    assert_eq!(sorted[1].face_index, 2);
    assert_eq!(sorted[2].face_index, 0);
    assert!(sorted[0].avg_depth > sorted[1].avg_depth);
    assert!(sorted[1].avg_depth > sorted[2].avg_depth);

    // Direct-lit face (index 0) must be strictly brighter than 60°-tilted face (index 2)
    let direct_face = sorted.iter().find(|f| f.face_index == 0).unwrap();
    let tilted_face = sorted.iter().find(|f| f.face_index == 2).unwrap();
    assert!(
        direct_face.lambert_factor > tilted_face.lambert_factor + 0.2,
        "Lambert direct={} should exceed tilted={}",
        direct_face.lambert_factor,
        tilted_face.lambert_factor
    );
    assert!(direct_face.shaded_color.b > tilted_face.shaded_color.b);
}

#[test]
fn render_3d_column_bar_pie_and_surface_meshes() {
    let vp = rect(0.0, 0.0, 420.0, 280.0);
    let theme = ChartTheme::office_default();
    let cam = Camera3D::perspective(22.0, 28.0, 32.0);

    let series = vec![
        Series3D {
            name: "2025".into(),
            values: vec![12.0, 25.0, 18.0, 30.0],
            color: None,
        },
        Series3D {
            name: "2026".into(),
            values: vec![16.0, 22.0, 28.0, 35.0],
            color: None,
        },
    ];
    let cats = vec!["Q1".into(), "Q2".into(), "Q3".into(), "Q4".into()];

    // 3D Column (Box & Cylinder)
    let col_cmds = render_3d_column_chart(
        &series,
        &cats,
        &cam,
        vp,
        &BarChart3DConfig {
            title: Some("3D Revenue".into()),
            ..Default::default()
        },
        &theme,
    );
    assert_all_commands_finite(&col_cmds);
    assert!(
        col_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
            .count()
            >= 16
    );

    let cyl_cmds = render_3d_column_chart(
        &series,
        &cats,
        &cam,
        vp,
        &BarChart3DConfig {
            shape: BarShape3D::Cylinder,
            ..Default::default()
        },
        &theme,
    );
    assert_all_commands_finite(&cyl_cmds);

    // 3D Bar
    let bar_cmds = render_3d_bar_chart(
        &series,
        &cats,
        &cam,
        vp,
        &BarChart3DConfig::default(),
        &theme,
    );
    assert_all_commands_finite(&bar_cmds);

    // 3D Pie with explosion
    let slices = vec![
        PieSlice3D {
            label: "Alpha".into(),
            value: 45.0,
            color: None,
            explosion: 0.0,
        },
        PieSlice3D {
            label: "Beta".into(),
            value: 35.0,
            color: None,
            explosion: 0.18,
        },
        PieSlice3D {
            label: "Gamma".into(),
            value: 20.0,
            color: None,
            explosion: 0.0,
        },
    ];
    let pie_cmds = render_3d_pie_chart(
        &slices,
        &Camera3D::perspective(38.0, 20.0, 30.0),
        vp,
        0.28,
        48,
        &theme,
    );
    assert_all_commands_finite(&pie_cmds);
    assert!(
        pie_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::FillPath { .. }))
            .count()
            > 30
    );

    // 3D Surface (solid & wireframe)
    let grid = SurfaceGrid3D {
        x_labels: vec!["X1".into(), "X2".into(), "X3".into(), "X4".into()],
        z_labels: vec!["Z1".into(), "Z2".into(), "Z3".into()],
        heights: vec![
            vec![1.0, 3.0, 4.0, 2.0],
            vec![2.0, 7.0, 9.0, 4.0],
            vec![1.5, 4.0, 5.0, 2.5],
        ],
        title: Some("3D Surface".into()),
    };
    let surf_cmds = render_3d_surface_chart(&grid, &cam, vp, false);
    assert_all_commands_finite(&surf_cmds);
    let wire_cmds = render_3d_surface_chart(&grid, &cam, vp, true);
    assert_all_commands_finite(&wire_cmds);

    // Integration with parsed OOXML ChartModel
    let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
      <c:chart>
        <c:view3D><c:rotX val="20"/><c:rotY val="30"/><c:rAngAx val="0"/><c:perspective val="35"/></c:view3D>
        <c:plotArea>
          <c:bar3DChart><c:barDir val="col"/><c:grouping val="clustered"/>
            <c:ser><c:tx><c:v>S1</c:v></c:tx>
              <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt></c:numLit></c:val>
            </c:ser>
          </c:bar3DChart>
        </c:plotArea>
      </c:chart>
    </c:chartSpace>"#;
    let model = parse_chart_model(xml).unwrap();
    let model_cmds = render_chart_model_3d(&model, vp);
    assert_all_commands_finite(&model_cmds);
}

// ============================================================================
// 2. Box-and-Whisker Quartiles, IQR & Tukey 1.5×IQR Outliers
// ============================================================================

#[test]
fn box_plot_quartile_iqr_and_tukey_outliers() {
    // 11 sorted values: [-30, 10, 12, 13, 14, 15, 16, 17, 18, 20, 60]
    // Inclusive (R-7, n=11 -> n-1=10):
    //   Q1 = idx 2.5 => (12 + 13)/2 = 12.5
    //   Median = idx 5.0 => 15.0
    //   Q3 = idx 7.5 => (17 + 18)/2 = 17.5
    //   IQR = 5.0; lower_fence = 12.5 - 7.5 = 5.0; upper_fence = 17.5 + 7.5 = 25.0
    //   Outliers = [-30.0, 60.0]; whisker_low = 10.0; whisker_high = 20.0
    let data = vec![
        15.0, 10.0, 60.0, 12.0, -30.0, 18.0, 14.0, 16.0, 20.0, 13.0, 17.0,
    ];
    let st = compute_box_plot_stats(&data, QuartileMethod::Inclusive).unwrap();

    assert_eq!(st.count, 11);
    assert!((st.min - (-30.0)).abs() < 1e-12);
    assert!((st.max - 60.0).abs() < 1e-12);
    assert!((st.q1 - 12.5).abs() < 1e-12);
    assert!((st.median - 15.0).abs() < 1e-12);
    assert!((st.q3 - 17.5).abs() < 1e-12);
    assert!((st.iqr - 5.0).abs() < 1e-12);
    assert!((st.lower_fence - 5.0).abs() < 1e-12);
    assert!((st.upper_fence - 25.0).abs() < 1e-12);
    assert!((st.whisker_low - 10.0).abs() < 1e-12);
    assert!((st.whisker_high - 20.0).abs() < 1e-12);
    assert_eq!(st.outliers, vec![-30.0, 60.0]);
    let expected_mean = data.iter().sum::<f64>() / 11.0;
    assert!((st.mean - expected_mean).abs() < 1e-12);

    // Exclusive (R-6, n=11 -> pos = p*12 - 1): Q1=idx 2 -> 12.0, Q3=idx 8 -> 18.0, IQR=6.0
    let st_exc = compute_box_plot_stats(&data, QuartileMethod::Exclusive).unwrap();
    assert!((st_exc.q1 - 12.0).abs() < 1e-12);
    assert!((st_exc.q3 - 18.0).abs() < 1e-12);
    assert!((st_exc.iqr - 6.0).abs() < 1e-12);
    assert_eq!(st_exc.outliers, vec![-30.0, 60.0]);

    // Render and verify outlier ellipses emitted
    let theme = ChartTheme::office_default();
    let series = vec![
        BoxPlotSeries {
            name: "Group A".into(),
            values: data,
            color: None,
        },
        BoxPlotSeries {
            name: "Group B".into(),
            values: vec![5.0, 7.0, 8.0, 9.0, 11.0, 12.0, 14.0],
            color: None,
        },
    ];
    let (stats, cmds) = render_box_plot(
        &series,
        rect(0.0, 0.0, 380.0, 240.0),
        &BoxPlotConfig {
            title: Some("Distribution".into()),
            ..Default::default()
        },
        &theme,
    );
    assert_eq!(stats.len(), 2);
    assert_all_commands_finite(&cmds);
    let outlier_dots = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::DrawEllipse { .. }))
        .count();
    assert_eq!(outlier_dots, 2, "must render exactly 2 outlier dots");
}

// ============================================================================
// 3. Histogram Bin Solvers (Sturges / Scott / Freedman-Diaconis) & Invariants
// ============================================================================

#[test]
fn histogram_bin_rules_count_and_sum_invariants() {
    // 64 deterministic values across [0, 100] with realistic spread
    let mut vals = Vec::with_capacity(64);
    for i in 0..64 {
        let t = (i as f64) / 63.0;
        let v = 50.0 + 35.0 * (t - 0.5) + 12.0 * (i as f64 * 0.7).sin();
        vals.push(v);
    }

    // Sturges for n=64 => ceil(log2(64)) + 1 = 6 + 1 = 7 bins
    let sturges = solve_histogram(&vals, BinWidthRule::Sturges, 40);
    assert_eq!(sturges.bins.len(), 7);
    assert_eq!(sturges.total_count, 64);
    assert_eq!(
        sturges.bins.iter().map(|b| b.count).sum::<usize>(),
        64,
        "Sturges bin counts must sum to N"
    );

    // Check density integral == 1.0
    let density_area: f64 = sturges
        .bins
        .iter()
        .map(|b| b.density * sturges.bin_width)
        .sum();
    assert!(
        (density_area - 1.0).abs() < 1e-9,
        "histogram density integral must equal 1.0, got {density_area}"
    );

    // Scott, Freedman-Diaconis, Auto, FixedWidth, FixedCount all conserve total count == N
    for rule in [
        BinWidthRule::Auto,
        BinWidthRule::Scott,
        BinWidthRule::FreedmanDiaconis,
        BinWidthRule::FixedWidth(10.0),
        BinWidthRule::FixedCount(9),
    ] {
        let sol = solve_histogram(&vals, rule, 32);
        assert!(!sol.bins.is_empty());
        assert!(sol.bin_width > 0.0 && sol.bin_width.is_finite());
        let sum_counts: usize = sol.bins.iter().map(|b| b.count).sum();
        assert_eq!(
            sum_counts,
            vals.len(),
            "count sum invariant failed for {rule:?}"
        );
        assert_eq!(sol.density_curve.len(), 32);
        assert!(
            sol.density_curve
                .iter()
                .all(|&(x, d)| x.is_finite() && d >= 0.0)
        );
    }

    // Degenerate all-equal values must never divide by zero and still sum to N
    let flat = solve_histogram(&[42.0; 10], BinWidthRule::Auto, 16);
    assert_eq!(flat.bins.len(), 1);
    assert_eq!(flat.bins[0].count, 10);

    // Full render with density curve
    let theme = ChartTheme::office_default();
    let (_, cmds) = render_histogram(
        &vals,
        rect(0.0, 0.0, 400.0, 240.0),
        &HistogramConfig {
            title: Some("Score Histogram".into()),
            rule: BinWidthRule::FreedmanDiaconis,
            show_density_curve: true,
            ..Default::default()
        },
        &theme,
    );
    assert_all_commands_finite(&cmds);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokePath { .. })),
        "density curve must emit a StrokePath"
    );
}

// ============================================================================
// 4. Waterfall Running Totals & Funnel Conversion Rates
// ============================================================================

#[test]
fn waterfall_running_totals_and_connectors() {
    let items = vec![
        WaterfallItem {
            label: "Opening".into(),
            value: 500.0,
            is_subtotal: false,
            is_total: true,
        },
        WaterfallItem::delta("Sales", 320.0),
        WaterfallItem::delta("COGS", -180.0),
        WaterfallItem::subtotal("Gross Profit"),
        WaterfallItem::delta("OpEx", -750.0),
        WaterfallItem::delta("Tax Credit", 210.0),
        WaterfallItem::total("Net Income"),
    ];

    let cfg = WaterfallConfig {
        title: Some("P&L Bridge".into()),
        ..Default::default()
    };
    let (bars, cmds) = render_waterfall(&items, rect(0.0, 0.0, 460.0, 260.0), &cfg);
    assert_all_commands_finite(&cmds);
    assert_eq!(bars.len(), 7);

    // Verify exact running-total math:
    // Opening: 0 -> 500
    assert_eq!(bars[0].kind, WaterfallKind::Total);
    assert!((bars[0].start_value - 0.0).abs() < 1e-12);
    assert!((bars[0].end_value - 500.0).abs() < 1e-12);
    // Sales: 500 -> 820
    assert_eq!(bars[1].kind, WaterfallKind::Increase);
    assert!((bars[1].start_value - 500.0).abs() < 1e-12);
    assert!((bars[1].end_value - 820.0).abs() < 1e-12);
    // COGS: 820 -> 640
    assert_eq!(bars[2].kind, WaterfallKind::Decrease);
    assert!((bars[2].start_value - 820.0).abs() < 1e-12);
    assert!((bars[2].end_value - 640.0).abs() < 1e-12);
    // Gross Profit subtotal: 0 -> 640
    assert_eq!(bars[3].kind, WaterfallKind::Subtotal);
    assert!((bars[3].start_value - 0.0).abs() < 1e-12);
    assert!((bars[3].end_value - 640.0).abs() < 1e-12);
    // OpEx crosses zero: 640 -> -110
    assert_eq!(bars[4].kind, WaterfallKind::Decrease);
    assert!((bars[4].start_value - 640.0).abs() < 1e-12);
    assert!((bars[4].end_value - (-110.0)).abs() < 1e-12);
    // Tax Credit: -110 -> +100
    assert_eq!(bars[5].kind, WaterfallKind::Increase);
    assert!((bars[5].end_value - 100.0).abs() < 1e-12);
    // Final Total: 0 -> 100
    assert_eq!(bars[6].kind, WaterfallKind::Total);
    assert!((bars[6].start_value - 0.0).abs() < 1e-12);
    assert!((bars[6].end_value - 100.0).abs() < 1e-12);

    // Verify dashed horizontal connector lines count == items.len() - 1
    let connectors = cmds
        .iter()
        .filter(|c| {
            matches!(
                c,
                PaintCommand::StrokeLine { stroke, .. } if !stroke.dash_array.is_empty()
            )
        })
        .count();
    assert_eq!(connectors, items.len() - 1);
}

#[test]
fn funnel_conversion_rates_and_trapezoid_tapering() {
    let stages = vec![
        FunnelStage {
            label: "Visitors".into(),
            value: 1000.0,
            color: None,
        },
        FunnelStage {
            label: "Signups".into(),
            value: 400.0,
            color: None,
        },
        FunnelStage {
            label: "Trials".into(),
            value: 200.0,
            color: None,
        },
        FunnelStage {
            label: "Paid".into(),
            value: 50.0,
            color: None,
        },
    ];
    let theme = ChartTheme::office_default();
    let (layouts, cmds) = render_funnel(
        &stages,
        rect(0.0, 0.0, 360.0, 260.0),
        &FunnelConfig {
            title: Some("Conversion Funnel".into()),
            ..Default::default()
        },
        &theme,
    );
    assert_all_commands_finite(&cmds);
    assert_eq!(layouts.len(), 4);

    assert!((layouts[0].pct_of_initial - 100.0).abs() < 1e-9);
    assert!((layouts[1].pct_of_initial - 40.0).abs() < 1e-9);
    assert!((layouts[1].conversion_from_prev - 40.0).abs() < 1e-9);
    assert!((layouts[2].conversion_from_prev - 50.0).abs() < 1e-9);
    assert!((layouts[3].pct_of_initial - 5.0).abs() < 1e-9);
    assert!((layouts[3].conversion_from_prev - 25.0).abs() < 1e-9);

    // Tapering invariant: stage i bottom width == stage i+1 top width
    for pair in layouts.windows(2) {
        assert!(
            (pair[0].bottom_width() - pair[1].top_width()).abs() < 1e-9,
            "adjacent funnel trapezoid widths must match"
        );
    }
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { text, .. } if text.contains("40.0%")))
    );
}

// ============================================================================
// 5. Squarified Treemap (Exact Area Conservation & Low Aspect Ratios)
// ============================================================================

#[test]
fn squarified_treemap_exact_area_conservation_flat_and_nested() {
    // Classic Bruls-Huizing-van Wijk (2000) example: weights [6, 6, 4, 3, 2, 2, 1] on 6×4 rect
    let paper_bounds = rect(0.0, 0.0, 6.0, 4.0);
    let weights = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
    let slices = squarify_slice(&weights, paper_bounds);
    assert_eq!(slices.len(), weights.len());

    let area_sum: f64 = slices.iter().map(|(_, r)| r.width * r.height).sum();
    assert!(
        (area_sum - 24.0).abs() < 1e-9,
        "paper example total area must equal 24.0, got {area_sum}"
    );
    for &(orig_idx, r) in &slices {
        let area = r.width * r.height;
        assert!(
            (area - weights[orig_idx]).abs() < 1e-9,
            "tile {orig_idx} area={area} must match exact weight {}",
            weights[orig_idx]
        );
        let ratio = (r.width / r.height).max(r.height / r.width);
        // Exact analytical worst ratio of Bruls-Huizing-van Wijk (2000) Fig. 2 for [6,6,4,3,2,2,1]
        // on 6×4 is 25/9 ≈ 2.778 (compared to 16.0 for naive slice-and-dice).
        assert!(
            ratio <= (25.0 / 9.0) + 1e-6,
            "Bruls-Huizing-van Wijk aspect ratio exceeded exact 25/9 bound (got {ratio} for tile {orig_idx})"
        );
    }

    // Multi-level nested hierarchy with exact area conservation (padding=0, header_height=0)
    let tree = vec![
        HierarchyNode::branch(
            "Engineering",
            vec![
                HierarchyNode::branch(
                    "Core",
                    vec![
                        HierarchyNode::leaf("Layout", 45.0),
                        HierarchyNode::leaf("Paint", 35.0),
                        HierarchyNode::leaf("Charts", 20.0),
                    ],
                ),
                HierarchyNode::leaf("QA", 30.0),
            ],
        ),
        HierarchyNode::branch(
            "Product",
            vec![
                HierarchyNode::leaf("Design", 28.0),
                HierarchyNode::leaf("Research", 17.0),
            ],
        ),
        HierarchyNode::leaf("Operations", 25.0),
    ];

    let bounds = rect(10.0, 20.0, 500.0, 320.0);
    let expected_area = bounds.width * bounds.height;
    let theme = ChartTheme::office_default();
    let cfg = TreemapConfig::default();
    let (tiles, cmds) = render_treemap(&tree, bounds, &cfg, &theme);
    assert_all_commands_finite(&cmds);

    let leaves: Vec<&TreemapTile> = tiles.iter().filter(|t| t.is_leaf).collect();
    assert_eq!(leaves.len(), 7);

    // Exact area conservation: sum of all leaf rect areas == bounding box area!
    let leaf_area_sum: f64 = leaves.iter().map(|t| t.area()).sum();
    assert!(
        (leaf_area_sum - expected_area).abs() < 1e-6,
        "sum of leaf areas ({leaf_area_sum}) must equal bounding box area ({expected_area})"
    );

    // Verify zero pairwise overlap & strict containment inside bounds
    for (i, a) in leaves.iter().enumerate() {
        assert!(a.rect.x >= bounds.x - 1e-9);
        assert!(a.rect.y >= bounds.y - 1e-9);
        assert!(a.rect.x + a.rect.width <= bounds.x + bounds.width + 1e-9);
        assert!(a.rect.y + a.rect.height <= bounds.y + bounds.height + 1e-9);
        for b in &leaves[(i + 1)..] {
            let ox =
                (a.rect.x + a.rect.width).min(b.rect.x + b.rect.width) - a.rect.x.max(b.rect.x);
            let oy =
                (a.rect.y + a.rect.height).min(b.rect.y + b.rect.height) - a.rect.y.max(b.rect.y);
            assert!(
                ox <= 1e-6 || oy <= 1e-6,
                "treemap leaves '{}' and '{}' overlap by ({ox}, {oy})",
                a.label,
                b.label
            );
        }
    }

    // Also test padded nested header rendering
    let header_cfg = TreemapConfig {
        title: Some("Org Budget".into()),
        padding: 2.0,
        header_height: 14.0,
        ..Default::default()
    };
    let (_, hdr_cmds) = render_treemap(&tree, bounds, &header_cfg, &theme);
    assert_all_commands_finite(&hdr_cmds);
}

// ============================================================================
// 6. Sunburst Concentric Radial Ring Chart (Angle Sum == 2π)
// ============================================================================

#[test]
fn sunburst_angle_sum_equals_two_pi_and_concentric_rings() {
    let tree = vec![
        HierarchyNode::branch(
            "APAC",
            vec![
                HierarchyNode::leaf("KR", 40.0),
                HierarchyNode::leaf("JP", 35.0),
                HierarchyNode::leaf("SG", 25.0),
            ],
        ),
        HierarchyNode::branch(
            "EMEA",
            vec![
                HierarchyNode::leaf("DE", 50.0),
                HierarchyNode::leaf("UK", 30.0),
            ],
        ),
        HierarchyNode::branch(
            "AMER",
            vec![
                HierarchyNode::leaf("US", 70.0),
                HierarchyNode::leaf("CA", 20.0),
            ],
        ),
    ];

    let vp = rect(0.0, 0.0, 360.0, 360.0);
    let theme = ChartTheme::office_default();
    let cfg = SunburstConfig {
        title: Some("Global Sales".into()),
        ..Default::default()
    };
    let (arcs, cmds) = render_sunburst(&tree, vp, &cfg, &theme);
    assert_all_commands_finite(&cmds);

    let depth0: Vec<&SunburstArc> = arcs.iter().filter(|a| a.depth == 0).collect();
    let depth1: Vec<&SunburstArc> = arcs.iter().filter(|a| a.depth == 1).collect();
    assert_eq!(depth0.len(), 3);
    assert_eq!(depth1.len(), 7);

    // Exact 2π angle sum at root ring and complete child ring
    let sum_d0: f64 = depth0.iter().map(|a| a.sweep_angle()).sum();
    let sum_d1: f64 = depth1.iter().map(|a| a.sweep_angle()).sum();
    assert!(
        (sum_d0 - TAU).abs() < 1e-12,
        "depth-0 angle sum ({sum_d0}) must equal 2π ({TAU})"
    );
    assert!(
        (sum_d1 - TAU).abs() < 1e-12,
        "complete depth-1 angle sum ({sum_d1}) must equal 2π ({TAU})"
    );

    // Concentric radial ring separation: depth-0 outer radius <= depth-1 inner radius
    for a0 in &depth0 {
        assert!(a0.inner_radius > 0.0);
        assert!(a0.outer_radius > a0.inner_radius);
        for a1 in &depth1 {
            assert!(
                a0.outer_radius <= a1.inner_radius + 1e-6,
                "outer ring must lie strictly outside inner ring"
            );
        }
    }

    // Every branch's children partition that branch's exact angular span
    for (bi, parent) in depth0.iter().enumerate() {
        let child_sweep: f64 = depth1
            .iter()
            .filter(|c| c.branch_index == bi)
            .map(|c| c.sweep_angle())
            .sum();
        assert!(
            (child_sweep - parent.sweep_angle()).abs() < 1e-12,
            "branch {bi} children sweep ({child_sweep}) must equal parent sweep ({})",
            parent.sweep_angle()
        );
    }
}

// ============================================================================
// 7. Inline Sparklines (Line, Column, WinLoss) + Compact SVG Export
// ============================================================================

#[test]
fn sparkline_all_three_types_markers_axis_and_svg() {
    let cell = rect(0.0, 0.0, 88.0, 22.0);

    // 1. Line Sparkline with gap (`None`), negative dip, all key markers, and zero axis
    let mut line_spec = SparklineSpec {
        kind: SparklineKind::Line,
        values: vec![
            Some(5.0),
            Some(12.0),
            Some(-4.0),
            None,
            Some(8.0),
            Some(15.0),
            Some(10.0),
        ],
        markers: SparklineMarkers::all_key_points(),
        style: SparklineStyle {
            show_axis: true,
            ..Default::default()
        },
    };
    let stats = analyze_sparkline(&line_spec.values);
    assert_eq!(stats.first_idx, Some(0));
    assert_eq!(stats.last_idx, Some(6));
    assert_eq!(stats.high_idx, Some(5)); // 15.0
    assert_eq!(stats.low_idx, Some(2)); // -4.0

    let line_cmds = render_sparkline_commands(&line_spec, cell);
    assert_all_commands_finite(&line_cmds);
    // Split by None gap => 2 StrokePath segments
    assert_eq!(
        line_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::StrokePath { .. }))
            .count(),
        2
    );
    // Zero axis line emitted
    assert!(
        line_cmds
            .iter()
            .any(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );
    // Key point markers (first=0, low/neg=2, high=5, last=6 -> 4 distinct ellipses)
    assert_eq!(
        line_cmds
            .iter()
            .filter(|c| matches!(c, PaintCommand::DrawEllipse { .. }))
            .count(),
        4
    );
    let line_svg = render_sparkline_svg(&line_spec, cell.width, cell.height);
    assert!(line_svg.starts_with("<svg ") && line_svg.ends_with("</svg>"));
    assert!(line_svg.contains("<path ") && line_svg.contains("<circle "));

    // 2. Column Sparkline with positive & negative bars + high/low/negative highlight colors
    line_spec.kind = SparklineKind::Column;
    let col_cmds = render_sparkline_commands(&line_spec, cell);
    assert_all_commands_finite(&col_cmds);
    let col_rects: Vec<&PaintCommand> = col_cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::FillRect { .. }))
        .collect();
    assert_eq!(col_rects.len(), 6, "6 finite values => 6 column bars");
    assert!(
        col_rects.iter().any(|c| matches!(
            c,
            PaintCommand::FillRect {
                brush: PaintBrush::Solid(col),
                ..
            } if *col == line_spec.style.high_color
        )),
        "high bar must be colored with high_color"
    );
    let col_svg = render_sparkline_svg(&line_spec, cell.width, cell.height);
    assert!(col_svg.starts_with("<svg ") && col_svg.contains("<rect "));

    // 3. WinLoss Sparkline: uniform half-height bars above/below midline, zeros skipped
    let wl_spec = SparklineSpec {
        kind: SparklineKind::WinLoss,
        values: vec![Some(10.0), Some(-3.0), Some(0.0), Some(2.0), Some(-50.0)],
        markers: SparklineMarkers {
            show_negative: true,
            ..Default::default()
        },
        style: SparklineStyle {
            show_axis: true,
            ..Default::default()
        },
    };
    let wl_cmds = render_sparkline_commands(&wl_spec, cell);
    assert_all_commands_finite(&wl_cmds);
    let wl_bars: Vec<RectPx> = wl_cmds
        .iter()
        .filter_map(|c| match c {
            PaintCommand::FillRect { rect, .. } => Some(*rect),
            _ => None,
        })
        .collect();
    assert_eq!(wl_bars.len(), 4, "zero value must be omitted in WinLoss");
    // All WinLoss bars have identical height regardless of magnitude (10 vs 2 vs -50)
    let expected_h = wl_bars[0].height;
    for r in &wl_bars {
        assert!((r.height - expected_h).abs() < 1e-9);
    }
    // Positive bars sit strictly above negative bars
    assert!(wl_bars[0].y < wl_bars[1].y);
    let wl_svg = render_sparkline_svg(&wl_spec, cell.width, cell.height);
    assert!(wl_svg.starts_with("<svg ") && wl_svg.ends_with("</svg>"));
}

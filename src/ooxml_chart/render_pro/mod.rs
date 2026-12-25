//! Publication-grade Chart Visual Engine (`ooxml_chart::render_pro`).
//!
//! Combines four specialized pure-Rust, `wasm32`-safe analytical & geometric engines into a
//! unified orchestrator (`ChartRenderPro`) emitting structurally validated Paint IR v2
//! [`SceneLayerTree`] graphs:
//! - [`nice_ticks`]: Talbot–Lin–Hanrahan Extended Wilkinson nice-tick optimization,
//!   logarithmic base-2/10/custom ticks with minor sub-ticks, pure-Rust Korean/ISO date-time
//!   axis ticks, and Korean/SI compact number formatters (`1.2억`, `3,500만`, `1.5M`, `12.3%`).
//! - [`trendlines`]: Pure-Rust statistical regression solver (OLS Linear, Polynomial degrees 2–6
//!   via X-scaled Householder QR & pivoted Gaussian elimination with condition-number guard,
//!   Exponential, Logarithmic, Power, Moving Average, exact `R²`, forecasts, CI/PI ribbons,
//!   and publication equation labels).
//! - [`label_placement`]: Collision-free 2D data label & leader-line solver (greedy multi-ring +
//!   force-directed MTV relaxation) plus radial Pie/Donut two-column outside callout placer
//!   with bent horizontal leader lines.
//! - [`combo_errorbars`]: Dual-Y secondary axis zero-baseline synchronizer, Combo Chart
//!   compositor (Clustered/Stacked Bars + Secondary Lines + Areas + Scatter/Bubble + Reference
//!   Lines + Shaded Target Zones), and Error Bars (`Fixed`, `Percentage`, `StdDev`, `StdErr`,
//!   `CI95`, `Custom`) with T-caps and confidence ribbon bands.

pub mod combo_errorbars;
pub mod label_placement;
pub mod nice_ticks;
pub mod trendlines;

#[cfg(test)]
mod tests;

pub use combo_errorbars::{
    ComboAxisAssignment, ComboChartSpec, ComboCompositeOutput, ComboSeriesKind, ComboSeriesSpec,
    DualAxisSyncConfig, DualAxisSyncMode, DualAxisSyncResult, ErrorBarComputationMode,
    ErrorBarDirection, ErrorBarExtent, ErrorBarGeometry, ErrorBarProSpec, ErrorBarStyle,
    PieProSpec, ReferenceLabelAlign, ReferenceLineOrientation, ReferenceLineSpec, ResolvedErrorBar,
    TargetZoneSpec, build_horizontal_error_bar_geometries, build_smooth_bezier_path,
    build_vertical_error_bar_geometries, ceil_nice_step, composite_combo_series,
    compute_error_bars_pro, emit_confidence_ribbon_commands, emit_error_bars_commands,
    emit_marker_command, emit_reference_lines_commands, emit_target_zones_commands,
    synchronize_dual_axes,
};
pub use label_placement::{
    LabelAnchorKind, LabelBox, LabelCandidate, LabelPlacementConfig, LabelPlacementSolution,
    LeaderLineGeometry, ObstacleRect, PieCalloutConfig, PieCalloutSide, PieCalloutSlice,
    PieCalloutSolution, PiePlacedCallout, PlacedLabel, count_label_obstacle_overlaps,
    emit_pie_callouts_commands, emit_placed_labels_commands, measure_placed_label_overlaps,
    pie_slices_from_values, solve_cartesian_labels, solve_pie_callouts,
};
pub use nice_ticks::{
    AxisScaleMode, CalendarDate, CategoryLabelPlan, DEFAULT_WILKINSON_Q, DateLabelFormat,
    DateTickItem, DateTickResult, DateTickStep, FINANCIAL_WILKINSON_Q, LogBase, LogLabelStyle,
    LogTickConfig, LogTickResult, MinorTickItem, NiceTickResult, NumberFormatStyle, TickMarkItem,
    WilkinsonConfig, WilkinsonScoreBreakdown, WilkinsonWeights, build_nice_tick_result, clean_zero,
    describe_nice_ticks, format_calendar_date, format_comma_float, format_comma_u64,
    format_korean_compact, format_log_tick_label, format_number_pro, format_percent_pro,
    format_scientific_pro, format_si_compact, generate_linear_minor_ticks,
    plan_category_axis_labels, select_date_tick_step, solve_datetime_ticks, solve_log_ticks,
    solve_wilkinson_ticks, to_unicode_superscript, trim_decimal_zeros, wilkinson_coverage,
    wilkinson_coverage_max, wilkinson_density, wilkinson_density_max, wilkinson_legibility,
    wilkinson_simplicity, wilkinson_simplicity_max,
};
pub use trendlines::{
    ConfidenceBandPoint, DEFAULT_MAX_CONDITION_NUMBER, LinearSolveOutput, RegressionDiagnostics,
    RegressionKind, RegressionOptions, RegressionResult, eval_parametric, fit_regression,
    format_equation_label, format_r_squared_label, gaussian_solve_pivoted, householder_qr_solve,
    student_t_critical, unscale_polynomial_coefficients,
};

use crate::ooxml_chart::layout::estimate_text_width;
use crate::ooxml_chart::theme::ChartTheme;
use crate::ooxml_chart::types::{
    AxisPos, ChartFamily, ChartGrouping, ChartModel, LegendPos, MarkerSymbol,
};
use crate::paint::{
    ArcMode, BlendMode, BorderLineStyle, ClipShape, FillRule, GroupMetadata, LayerNode, LineCap,
    LineJoin, PaintBrush, PaintColor, PaintCommand, PaintPlane, PaintValidationReport,
    RenderProfile, RotatedText, SceneLayerTree, SemanticRole, StrokeStyle, TextDecorations,
    VectorPath, validate_scene_tree,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::fmt::Write as _;

// ============================================================================
// High-Level Configuration & Output Contracts
// ============================================================================

/// Publication styling and layout configuration for [`ChartRenderPro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartRenderProConfig {
    pub width_px: f64,
    pub height_px: f64,
    pub outer_padding_px: f64,
    pub font_family: String,
    pub title_font_size_px: f64,
    pub subtitle_font_size_px: f64,
    pub axis_title_font_size_px: f64,
    pub tick_font_size_px: f64,
    pub label_font_size_px: f64,
    pub legend_font_size_px: f64,
    pub background_color: PaintColor,
    pub plot_background_color: PaintColor,
    pub border_color: PaintColor,
    pub grid_color: PaintColor,
    pub minor_grid_color: PaintColor,
    pub axis_color: PaintColor,
    pub zero_axis_color: PaintColor,
    pub text_color: PaintColor,
    pub muted_text_color: PaintColor,
    pub palette: Vec<PaintColor>,
    pub target_y_ticks: usize,
    pub enable_collision_free_labels: bool,
    pub enable_pie_callouts: bool,
    pub enable_frame_border: bool,
    pub validate_scene: bool,
    pub profile: RenderProfile,
    pub page_index: usize,
    pub revision: u64,
}

impl Default for ChartRenderProConfig {
    fn default() -> Self {
        Self::publication_default()
    }
}

impl ChartRenderProConfig {
    /// Crisp light-theme publication palette inspired by modern business & scientific journals.
    pub fn publication_default() -> Self {
        Self {
            width_px: 640.0,
            height_px: 400.0,
            outer_padding_px: 14.0,
            font_family: "Malgun Gothic".to_string(),
            title_font_size_px: 14.0,
            subtitle_font_size_px: 10.5,
            axis_title_font_size_px: 10.0,
            tick_font_size_px: 9.5,
            label_font_size_px: 9.0,
            legend_font_size_px: 9.5,
            background_color: PaintColor::WHITE,
            plot_background_color: PaintColor::rgb(252, 253, 255),
            border_color: PaintColor::rgb(203, 213, 225),
            grid_color: PaintColor::rgb(226, 232, 240),
            minor_grid_color: PaintColor::rgb(241, 245, 249),
            axis_color: PaintColor::rgb(100, 116, 139),
            zero_axis_color: PaintColor::rgb(71, 85, 105),
            text_color: PaintColor::rgb(15, 23, 42),
            muted_text_color: PaintColor::rgb(71, 85, 105),
            palette: vec![
                PaintColor::rgb(37, 99, 235),  // Royal Blue
                PaintColor::rgb(234, 88, 12),  // Vivid Orange
                PaintColor::rgb(13, 148, 136), // Deep Teal
                PaintColor::rgb(217, 119, 6),  // Amber Gold
                PaintColor::rgb(124, 58, 237), // Violet
                PaintColor::rgb(22, 163, 74),  // Emerald
                PaintColor::rgb(225, 29, 72),  // Crimson
                PaintColor::rgb(71, 85, 105),  // Slate
            ],
            target_y_ticks: 6,
            enable_collision_free_labels: true,
            enable_pie_callouts: true,
            enable_frame_border: true,
            validate_scene: true,
            profile: RenderProfile::Screen,
            page_index: 0,
            revision: 1,
        }
    }

    /// Korean executive report theme (Pretendard / Malgun Gothic, muted slate grid, deep navy accent).
    pub fn korean_executive() -> Self {
        Self {
            font_family: "Malgun Gothic".to_string(),
            palette: vec![
                PaintColor::rgb(30, 58, 138),  // Navy
                PaintColor::rgb(14, 116, 144), // Cyan-Slate
                PaintColor::rgb(217, 119, 6),  // Warm Ochre
                PaintColor::rgb(15, 118, 110), // Jade
                PaintColor::rgb(185, 28, 28),  // Burgundy
                PaintColor::rgb(100, 116, 139),
            ],
            ..Self::publication_default()
        }
    }

    /// High-contrast print-ready scientific journal style (Nature/IEEE clean monochrome-friendly colors).
    pub fn scientific_journal() -> Self {
        Self {
            font_family: "Arial".to_string(),
            plot_background_color: PaintColor::WHITE,
            axis_color: PaintColor::rgb(15, 23, 42),
            zero_axis_color: PaintColor::BLACK,
            grid_color: PaintColor::rgb(230, 230, 230),
            profile: RenderProfile::Print,
            palette: vec![
                PaintColor::rgb(0, 114, 178),   // Okabe-Ito Blue
                PaintColor::rgb(213, 94, 0),    // Okabe-Ito Vermillion
                PaintColor::rgb(0, 158, 115),   // Okabe-Ito Bluish Green
                PaintColor::rgb(204, 121, 167), // Okabe-Ito Reddish Purple
                PaintColor::rgb(230, 159, 0),   // Okabe-Ito Orange
                PaintColor::rgb(86, 180, 233),  // Okabe-Ito Sky Blue
            ],
            ..Self::publication_default()
        }
    }

    /// Dark analytics dashboard theme.
    pub fn dark_dashboard() -> Self {
        Self {
            background_color: PaintColor::rgb(15, 23, 42),
            plot_background_color: PaintColor::rgb(30, 41, 59),
            border_color: PaintColor::rgb(51, 65, 85),
            grid_color: PaintColor::rgb(51, 65, 85),
            minor_grid_color: PaintColor::rgb(39, 51, 69),
            axis_color: PaintColor::rgb(148, 163, 184),
            zero_axis_color: PaintColor::rgb(203, 213, 225),
            text_color: PaintColor::rgb(248, 250, 252),
            muted_text_color: PaintColor::rgb(148, 163, 184),
            palette: vec![
                PaintColor::rgb(96, 165, 250),
                PaintColor::rgb(251, 146, 60),
                PaintColor::rgb(45, 212, 191),
                PaintColor::rgb(250, 204, 21),
                PaintColor::rgb(192, 132, 252),
                PaintColor::rgb(74, 222, 128),
            ],
            ..Self::publication_default()
        }
    }

    pub fn with_size(mut self, width_px: f64, height_px: f64) -> Self {
        self.width_px = width_px.max(120.0);
        self.height_px = height_px.max(90.0);
        self
    }
}

/// Complete geometric & analytical layout summary returned alongside the Paint IR v2 scene graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartLayoutResult {
    pub outer_rect: RectPx,
    pub title_rect: Option<RectPx>,
    pub subtitle_rect: Option<RectPx>,
    pub plot_rect: RectPx,
    pub legend_rect: Option<RectPx>,
    pub primary_ticks: Option<NiceTickResult>,
    pub secondary_ticks: Option<NiceTickResult>,
    pub x_ticks: Option<NiceTickResult>,
    pub primary_log_ticks: Option<LogTickResult>,
    pub dual_sync: Option<DualAxisSyncResult>,
    pub placed_labels: Vec<PlacedLabel>,
    pub pie_callouts: Option<PieCalloutSolution>,
    pub fitted_trendlines: Vec<RegressionResult>,
    pub error_bar_geometries: Vec<ErrorBarGeometry>,
    pub label_overlap_count: usize,
    pub validation_report: PaintValidationReport,
}

/// Final render bundle containing the validated Paint IR v2 [`SceneLayerTree`] and [`ChartLayoutResult`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartRenderProOutput {
    pub scene: SceneLayerTree,
    pub layout: ChartLayoutResult,
}

// ============================================================================
// ChartRenderPro Engine
// ============================================================================

/// Publication-grade Chart Visual Engine emitting structurally validated Paint IR v2 [`SceneLayerTree`]s.
#[derive(Debug, Clone)]
pub struct ChartRenderPro {
    pub config: ChartRenderProConfig,
}

impl Default for ChartRenderPro {
    fn default() -> Self {
        Self::new(ChartRenderProConfig::default())
    }
}

impl ChartRenderPro {
    pub fn new(config: ChartRenderProConfig) -> Self {
        Self { config }
    }

    /// Render a [`ComboChartSpec`] (Single-Axis, Dual-Axis Synchronized, Clustered/Stacked Bars,
    /// Lines, Smooth Curves, Areas, Scatter/Bubble, Trendlines + CI Bands, Error Bars + Ribbons,
    /// Reference Lines, Shaded Target Zones, Collision-Free Data Labels) into a validated
    /// Paint IR v2 [`SceneLayerTree`].
    pub fn render_combo(&self, spec: &ComboChartSpec) -> ChartRenderProOutput {
        let width = self.config.width_px.max(140.0);
        let height = self.config.height_px.max(110.0);
        let outer = RectPx {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        let pad = self.config.outer_padding_px.max(6.0);

        // 1. Reserve top title & subtitle bands.
        let mut top_cursor = pad;
        let title_rect = spec
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|_| {
                let h = self.config.title_font_size_px * 1.45;
                let r = RectPx {
                    x: pad,
                    y: top_cursor,
                    width: (width - 2.0 * pad).max(40.0),
                    height: h,
                };
                top_cursor += h + 2.0;
                r
            });

        let subtitle_rect = spec
            .subtitle
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|_| {
                let h = self.config.subtitle_font_size_px * 1.4;
                let r = RectPx {
                    x: pad,
                    y: top_cursor,
                    width: (width - 2.0 * pad).max(40.0),
                    height: h,
                };
                top_cursor += h + 4.0;
                r
            });

        // 2. Reserve legend region if enabled and non-empty.
        let legend_items: Vec<(String, PaintColor, bool)> = spec
            .series
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let col = s.color.unwrap_or_else(|| self.series_color(i));
                (s.name.clone(), col, s.kind.is_line() || s.kind.is_xy())
            })
            .collect();

        let mut bottom_reserve = pad + 26.0;
        let mut right_reserve = pad + 14.0;
        let mut left_reserve = pad + 44.0;
        let mut legend_rect: Option<RectPx> = None;

        if spec.show_legend && !legend_items.is_empty() {
            match spec.legend_pos {
                LegendPos::Top | LegendPos::TopRight => {
                    let lh = 20.0;
                    legend_rect = Some(RectPx {
                        x: pad,
                        y: top_cursor,
                        width: (width - 2.0 * pad).max(40.0),
                        height: lh,
                    });
                    top_cursor += lh + 6.0;
                }
                LegendPos::Bottom => {
                    let lh = 20.0;
                    legend_rect = Some(RectPx {
                        x: pad,
                        y: height - pad - lh,
                        width: (width - 2.0 * pad).max(40.0),
                        height: lh,
                    });
                    bottom_reserve += lh + 8.0;
                }
                LegendPos::Right => {
                    let max_lbl = legend_items
                        .iter()
                        .map(|(t, _, _)| estimate_text_width(t, self.config.legend_font_size_px))
                        .fold(40.0_f64, f64::max);
                    let lw = (max_lbl + 28.0).clamp(64.0, width * 0.28);
                    legend_rect = Some(RectPx {
                        x: width - pad - lw,
                        y: top_cursor,
                        width: lw,
                        height: (height - top_cursor - pad).max(40.0),
                    });
                    right_reserve += lw + 8.0;
                }
                LegendPos::Left => {
                    let max_lbl = legend_items
                        .iter()
                        .map(|(t, _, _)| estimate_text_width(t, self.config.legend_font_size_px))
                        .fold(40.0_f64, f64::max);
                    let lw = (max_lbl + 28.0).clamp(64.0, width * 0.28);
                    legend_rect = Some(RectPx {
                        x: pad,
                        y: top_cursor,
                        width: lw,
                        height: (height - top_cursor - pad).max(40.0),
                    });
                    left_reserve += lw + 8.0;
                }
            }
        }

        // 3. Preliminary axis solve to measure exact tick label widths for crisp margin reservation.
        let p_domain = spec.compute_axis_domain(ComboAxisAssignment::Primary);
        let has_secondary = spec.has_secondary_axis();
        let s_domain = if has_secondary {
            spec.compute_axis_domain(ComboAxisAssignment::Secondary)
        } else {
            (0.0, 1.0)
        };
        let approx_plot_h = (height - top_cursor - bottom_reserve).max(60.0);

        let (primary_ticks, secondary_ticks, primary_log_ticks, dual_sync) =
            if let AxisScaleMode::Logarithmic(base) = spec.primary_scale_mode {
                let log_cfg = LogTickConfig {
                    base,
                    max_major_ticks: self.config.target_y_ticks.clamp(3, 12),
                    include_minor_ticks: true,
                    label_style: LogLabelStyle::AutoCompact,
                    number_format: spec.primary_y_format.clone(),
                    reversed: false,
                };
                let log_res = solve_log_ticks(p_domain.0.max(1e-6), p_domain.1.max(10.0), &log_cfg);
                // Construct matching linear-space proxy scale in log10/log_base coordinates for layout helper consistency.
                let lin_proxy = build_nice_tick_result(
                    log_res.min_value,
                    log_res.max_value,
                    ((log_res.max_value - log_res.min_value) / 5.0).max(1.0),
                    1.0,
                    1,
                    WilkinsonScoreBreakdown::default(),
                    false,
                    &WilkinsonConfig::default(),
                );
                (lin_proxy, None, Some(log_res), None)
            } else if has_secondary {
                let mut sync_cfg = spec.dual_axis_sync.clone();
                sync_cfg.axis_height_px = approx_plot_h;
                sync_cfg.font_size_px = self.config.tick_font_size_px;
                sync_cfg.primary_format = spec.primary_y_format.clone();
                sync_cfg.secondary_format = spec.secondary_y_format.clone();
                if sync_cfg.target_ticks < 2 {
                    sync_cfg.target_ticks = self.config.target_y_ticks;
                }
                let sync = synchronize_dual_axes(p_domain, s_domain, &sync_cfg);
                let p = sync.primary.clone();
                let s = sync.secondary.clone();
                (p, Some(s), None, Some(sync))
            } else {
                let has_bars_or_area = spec
                    .series
                    .iter()
                    .any(|s| s.kind.is_bar() || s.kind.is_area());
                let w_cfg = WilkinsonConfig {
                    target_ticks: self.config.target_y_ticks.clamp(3, 14),
                    only_loose: true,
                    include_zero: has_bars_or_area,
                    axis_length_px: approx_plot_h,
                    font_size_px: self.config.tick_font_size_px,
                    is_horizontal_axis: false,
                    format: spec.primary_y_format.clone(),
                    minor_subdivisions: if spec.show_minor_gridlines { 4 } else { 0 },
                    ..WilkinsonConfig::default()
                };
                let p = solve_wilkinson_ticks(p_domain.0, p_domain.1, &w_cfg);
                (p, None, None, None)
            };

        // Measure left & right Y tick labels accurately.
        let max_left_tick_w = if let Some(ref log_r) = primary_log_ticks {
            log_r
                .major_ticks
                .iter()
                .map(|t| estimate_text_width(&t.label, self.config.tick_font_size_px))
                .fold(24.0_f64, f64::max)
        } else {
            primary_ticks
                .ticks
                .iter()
                .map(|t| estimate_text_width(&t.label, self.config.tick_font_size_px))
                .fold(24.0_f64, f64::max)
        };
        let left_title_extra = if spec.primary_y_title.is_some() {
            self.config.axis_title_font_size_px + 10.0
        } else {
            0.0
        };
        left_reserve = left_reserve.max(pad + max_left_tick_w + 14.0 + left_title_extra);

        if let Some(ref sec) = secondary_ticks {
            let max_right_tick_w = sec
                .ticks
                .iter()
                .map(|t| estimate_text_width(&t.label, self.config.tick_font_size_px))
                .fold(24.0_f64, f64::max);
            let right_title_extra = if spec.secondary_y_title.is_some() {
                self.config.axis_title_font_size_px + 10.0
            } else {
                0.0
            };
            right_reserve = right_reserve.max(pad + max_right_tick_w + 14.0 + right_title_extra);
        }

        // Plan category axis label height & rotation.
        let approx_plot_w = (width - left_reserve - right_reserve).max(60.0);
        let cat_plan = if spec.is_numeric_xy() {
            CategoryLabelPlan {
                rotation_deg: 0.0,
                skip_stride: 1,
                required_height_px: self.config.tick_font_size_px * 1.4 + 8.0,
                max_label_width_px: 30.0,
            }
        } else {
            plan_category_axis_labels(
                &spec.categories,
                approx_plot_w,
                self.config.tick_font_size_px,
            )
        };
        let x_title_extra = if spec.x_axis_title.is_some() {
            self.config.axis_title_font_size_px + 8.0
        } else {
            0.0
        };
        bottom_reserve = bottom_reserve.max(pad + cat_plan.required_height_px + x_title_extra);

        let plot_rect = RectPx {
            x: left_reserve,
            y: top_cursor + 4.0,
            width: (width - left_reserve - right_reserve).max(40.0),
            height: (height - (top_cursor + 4.0) - bottom_reserve).max(40.0),
        };

        // Solve numeric X scale for Scatter/Bubble charts.
        let x_ticks = if spec.is_numeric_xy() {
            let xd = spec.compute_x_domain();
            let x_cfg = WilkinsonConfig {
                target_ticks: 6,
                only_loose: true,
                include_zero: false,
                axis_length_px: plot_rect.width,
                font_size_px: self.config.tick_font_size_px,
                is_horizontal_axis: true,
                format: spec.x_value_format.clone(),
                ..WilkinsonConfig::default()
            };
            Some(solve_wilkinson_ticks(xd.0, xd.1, &x_cfg))
        } else {
            None
        };

        // 4. Build Background Plane: Chart frame, plot backdrop, shaded target zones.
        let mut bg_cmds = Vec::new();
        bg_cmds.push(PaintCommand::FillRect {
            rect: outer,
            brush: PaintBrush::Solid(self.config.background_color),
        });
        if self.config.enable_frame_border {
            bg_cmds.push(PaintCommand::StrokeRect {
                rect: RectPx {
                    x: 0.5,
                    y: 0.5,
                    width: (width - 1.0).max(0.0),
                    height: (height - 1.0).max(0.0),
                },
                stroke: StrokeStyle::solid(1.0),
                color: self.config.border_color,
            });
        }
        bg_cmds.push(PaintCommand::FillRect {
            rect: plot_rect,
            brush: PaintBrush::Solid(self.config.plot_background_color),
        });
        emit_target_zones_commands(
            &spec.target_zones,
            plot_rect,
            &primary_ticks,
            secondary_ticks.as_ref(),
            &self.config.font_family,
            &mut bg_cmds,
        );

        // 5. Build Axes & Gridlines Layer.
        let mut axis_cmds = Vec::new();
        self.emit_grid_and_axes(
            spec,
            plot_rect,
            &primary_ticks,
            secondary_ticks.as_ref(),
            primary_log_ticks.as_ref(),
            x_ticks.as_ref(),
            &cat_plan,
            &mut axis_cmds,
        );

        // 6. Composite Series Layers (Areas -> Bars -> Ribbons -> Lines/Markers -> Error Bars -> Trendlines).
        let composite = composite_combo_series(
            spec,
            plot_rect,
            &primary_ticks,
            secondary_ticks.as_ref(),
            x_ticks.as_ref(),
            &self.config.palette,
            self.config.label_font_size_px,
            self.config.text_color,
        );

        let mut ref_cmds = Vec::new();
        emit_reference_lines_commands(
            &spec.reference_lines,
            plot_rect,
            &primary_ticks,
            secondary_ticks.as_ref(),
            x_ticks.as_ref(),
            spec.category_count(),
            &self.config.font_family,
            &mut ref_cmds,
        );

        // 7. Solve Collision-Free 2D Data Labels & Leader Lines.
        let (placed_labels, label_overlap_count) = if self.config.enable_collision_free_labels
            && !composite.label_candidates.is_empty()
        {
            let lbl_cfg = LabelPlacementConfig::new(
                plot_rect,
                RectPx {
                    x: pad * 0.5,
                    y: top_cursor,
                    width: (width - pad).max(40.0),
                    height: (height - top_cursor - pad * 0.5).max(40.0),
                },
            );
            let sol =
                solve_cartesian_labels(&composite.label_candidates, &composite.obstacles, &lbl_cfg);
            (sol.labels, sol.overlap_pair_count)
        } else {
            (Vec::new(), 0)
        };

        let mut overlay_cmds = Vec::new();
        emit_placed_labels_commands(&placed_labels, &self.config.font_family, &mut overlay_cmds);

        // Title, subtitle, and legend in overlay plane.
        self.emit_titles_and_legend(
            spec.title.as_deref(),
            spec.subtitle.as_deref(),
            title_rect,
            subtitle_rect,
            legend_rect,
            &legend_items,
            &mut overlay_cmds,
        );

        // 8. Assemble hierarchical Paint IR v2 SceneLayerTree.
        let mut scene = SceneLayerTree::new(self.config.page_index, width, height);
        scene.revision = self.config.revision;
        scene.profile = self.config.profile;

        scene.push_node(
            PaintPlane::MasterBackground,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Chart),
                    id: Some("chart-backdrop".to_string()),
                    label: Some("Chart Backdrop & Target Zones".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(bg_cmds)],
            },
        );

        // Plot content clipped neatly to plot_rect where appropriate; axes outside clip so labels don't truncate.
        let mut plot_series_children = Vec::new();
        if !composite.area_commands.is_empty() {
            plot_series_children.push(named_group("series-areas", 10, composite.area_commands));
        }
        if !composite.ribbon_commands.is_empty() {
            plot_series_children.push(named_group(
                "confidence-ribbons",
                15,
                composite.ribbon_commands,
            ));
        }
        if !composite.bar_commands.is_empty() {
            plot_series_children.push(named_group("series-bars", 20, composite.bar_commands));
        }
        if !composite.line_and_marker_commands.is_empty() {
            plot_series_children.push(named_group(
                "series-lines-markers",
                30,
                composite.line_and_marker_commands,
            ));
        }
        if !composite.error_bar_commands.is_empty() {
            plot_series_children.push(named_group("error-bars", 35, composite.error_bar_commands));
        }
        if !composite.trendline_commands.is_empty() {
            plot_series_children.push(named_group("trendlines", 40, composite.trendline_commands));
        }
        if !ref_cmds.is_empty() {
            plot_series_children.push(named_group("reference-lines", 45, ref_cmds));
        }

        let clipped_plot_group = LayerNode::Group {
            transform: None,
            clip: Some(ClipShape::Rect(RectPx {
                x: (plot_rect.x - 1.0).max(0.0),
                y: (plot_rect.y - 1.0).max(0.0),
                width: plot_rect.width + 2.0,
                height: plot_rect.height + 2.0,
            })),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Chart),
                id: Some("chart-plot-series".to_string()),
                label: Some("Chart Plot Data Series".to_string()),
                z_order: 10,
                editor_only: false,
            }),
            children: plot_series_children,
        };

        scene.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Chart),
                    id: Some("chart-flow".to_string()),
                    label: spec
                        .title
                        .clone()
                        .or_else(|| Some("Combo Chart".to_string())),
                    z_order: 0,
                    editor_only: false,
                }),
                children: vec![
                    named_group("chart-axes-grid", 0, axis_cmds),
                    clipped_plot_group,
                ],
            },
        );

        scene.push_node(
            PaintPlane::FloatOverlay,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Chart),
                    id: Some("chart-annotations".to_string()),
                    label: Some("Chart Labels, Titles & Legend".to_string()),
                    z_order: 50,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(overlay_cmds)],
            },
        );

        let validation_report = if self.config.validate_scene {
            validate_scene_tree(&scene, None)
        } else {
            PaintValidationReport::new()
        };

        let layout = ChartLayoutResult {
            outer_rect: outer,
            title_rect,
            subtitle_rect,
            plot_rect,
            legend_rect,
            primary_ticks: Some(primary_ticks),
            secondary_ticks,
            x_ticks,
            primary_log_ticks,
            dual_sync,
            placed_labels,
            pie_callouts: None,
            fitted_trendlines: composite.fitted_trendlines,
            error_bar_geometries: composite.error_bar_geometries,
            label_overlap_count,
            validation_report,
        };

        ChartRenderProOutput { scene, layout }
    }

    /// Render a publication-grade Pie or Donut chart with two-column collision-free outside
    /// callout labels and 3-segment bent horizontal leader lines.
    pub fn render_pie_pro(&self, spec: &PieProSpec) -> ChartRenderProOutput {
        let width = self.config.width_px.max(180.0);
        let height = self.config.height_px.max(140.0);
        let outer = RectPx {
            x: 0.0,
            y: 0.0,
            width,
            height,
        };
        let pad = self.config.outer_padding_px.max(8.0);

        let mut top_cursor = pad;
        let title_rect = spec
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|_| {
                let h = self.config.title_font_size_px * 1.45;
                let r = RectPx {
                    x: pad,
                    y: top_cursor,
                    width: (width - 2.0 * pad).max(40.0),
                    height: h,
                };
                top_cursor += h + 2.0;
                r
            });

        let subtitle_rect = spec
            .subtitle
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|_| {
                let h = self.config.subtitle_font_size_px * 1.4;
                let r = RectPx {
                    x: pad,
                    y: top_cursor,
                    width: (width - 2.0 * pad).max(40.0),
                    height: h,
                };
                top_cursor += h + 4.0;
                r
            });

        let plot_rect = RectPx {
            x: pad,
            y: top_cursor + 4.0,
            width: (width - 2.0 * pad).max(80.0),
            height: (height - top_cursor - pad - 4.0).max(80.0),
        };

        let cx = plot_rect.x + plot_rect.width * 0.5;
        let cy = plot_rect.y + plot_rect.height * 0.5;

        // Reserve horizontal space for outside two-column callout labels.
        let horiz_factor = if self.config.enable_pie_callouts {
            0.26
        } else {
            0.42
        };
        let outer_radius = (plot_rect.width * horiz_factor)
            .min(plot_rect.height * 0.42)
            .max(18.0);
        let hole_ratio = spec.hole_ratio.clamp(0.0, 0.80);
        let inner_radius = if hole_ratio > 0.05 {
            outer_radius * hole_ratio
        } else {
            0.0
        };

        let palette: Vec<PaintColor> = if spec.colors.is_empty() {
            self.config.palette.clone()
        } else {
            spec.colors.clone()
        };

        let total: f64 = spec
            .values
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .sum();

        let mut bg_cmds = vec![PaintCommand::FillRect {
            rect: outer,
            brush: PaintBrush::Solid(self.config.background_color),
        }];
        if self.config.enable_frame_border {
            bg_cmds.push(PaintCommand::StrokeRect {
                rect: RectPx {
                    x: 0.5,
                    y: 0.5,
                    width: (width - 1.0).max(0.0),
                    height: (height - 1.0).max(0.0),
                },
                stroke: StrokeStyle::solid(1.0),
                color: self.config.border_color,
            });
        }

        let mut wedge_cmds = Vec::new();
        if total > 0.0 {
            let mut cursor_rad = -FRAC_PI_2 + spec.start_angle_deg.to_radians();
            for (i, &val) in spec.values.iter().enumerate() {
                if !val.is_finite() || val <= 0.0 {
                    continue;
                }
                let sweep = (val / total) * TAU;
                let mid = cursor_rad + sweep * 0.5;
                let expl = spec.explosions_px.get(i).copied().unwrap_or(0.0).max(0.0);
                let scx = cx + expl * mid.cos();
                let scy = cy + expl * mid.sin();
                let color = if palette.is_empty() {
                    PaintColor::rgb(37, 99, 235)
                } else {
                    palette[i % palette.len()]
                };

                let path = if inner_radius > 1.0 {
                    build_annular_sector_path(
                        scx,
                        scy,
                        inner_radius,
                        outer_radius,
                        cursor_rad,
                        sweep,
                    )
                } else {
                    VectorPath::from_arc(
                        scx,
                        scy,
                        outer_radius,
                        outer_radius,
                        cursor_rad,
                        sweep,
                        ArcMode::Pie,
                    )
                };

                wedge_cmds.push(PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
                wedge_cmds.push(PaintCommand::StrokePath {
                    path,
                    stroke: StrokeStyle::solid(1.0),
                    color: self.config.background_color,
                });

                cursor_rad += sweep;
            }
        }

        // Optional Donut center KPI label.
        if inner_radius > 16.0
            && let Some(center_txt) = spec.center_label.as_deref()
            && !center_txt.trim().is_empty()
        {
            let fs = (inner_radius * 0.34).clamp(9.0, 16.0);
            let tw = estimate_text_width(center_txt, fs);
            wedge_cmds.push(self.make_text_cmd(
                cx - tw * 0.5,
                cy + fs * 0.35,
                center_txt.to_string(),
                fs,
                true,
                self.config.text_color,
            ));
        }

        // Solve two-column outside callouts.
        let mut overlay_cmds = Vec::new();
        let pie_callouts = if self.config.enable_pie_callouts && total > 0.0 {
            let slices = pie_slices_from_values(
                &spec.labels,
                &spec.values,
                &palette,
                spec.start_angle_deg,
                &spec.explosions_px,
            );
            let mut callout_cfg = PieCalloutConfig::new(cx, cy, outer_radius, plot_rect);
            callout_cfg.inner_radius = inner_radius;
            callout_cfg.font_size_px = self.config.label_font_size_px;
            callout_cfg.show_percent = spec.show_percent;
            callout_cfg.text_color = self.config.text_color;
            let sol = solve_pie_callouts(&slices, &callout_cfg);
            emit_pie_callouts_commands(&sol, &self.config.font_family, &mut overlay_cmds);
            Some(sol)
        } else {
            None
        };

        self.emit_titles_and_legend(
            spec.title.as_deref(),
            spec.subtitle.as_deref(),
            title_rect,
            subtitle_rect,
            None,
            &[],
            &mut overlay_cmds,
        );

        let mut scene = SceneLayerTree::new(self.config.page_index, width, height);
        scene.revision = self.config.revision;
        scene.profile = self.config.profile;
        scene.push_node(
            PaintPlane::MasterBackground,
            named_group("pie-backdrop", 0, bg_cmds),
        );
        scene.push_node(
            PaintPlane::FlowContent,
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Chart),
                    id: Some("pie-slices".to_string()),
                    label: spec.title.clone().or_else(|| Some("Pie Chart".to_string())),
                    z_order: 10,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(wedge_cmds)],
            },
        );
        scene.push_node(
            PaintPlane::FloatOverlay,
            named_group("pie-callouts-and-titles", 20, overlay_cmds),
        );

        let validation_report = if self.config.validate_scene {
            validate_scene_tree(&scene, None)
        } else {
            PaintValidationReport::new()
        };

        let overlap_count = pie_callouts.as_ref().map_or(0, |s| s.overlap_pair_count);

        let layout = ChartLayoutResult {
            outer_rect: outer,
            title_rect,
            subtitle_rect,
            plot_rect,
            legend_rect: None,
            primary_ticks: None,
            secondary_ticks: None,
            x_ticks: None,
            primary_log_ticks: None,
            dual_sync: None,
            placed_labels: Vec::new(),
            pie_callouts,
            fitted_trendlines: Vec::new(),
            error_bar_geometries: Vec::new(),
            label_overlap_count: overlap_count,
            validation_report,
        };

        ChartRenderProOutput { scene, layout }
    }

    /// Bridge an OOXML [`ChartModel`] directly into the publication [`ChartRenderPro`] pipeline.
    pub fn render_chart_model(&self, model: &ChartModel) -> ChartRenderProOutput {
        let theme = ChartTheme::for_model(model);

        // Route Pie / Doughnut / Pie3D models directly to `render_pie_pro`.
        if let Some(first_plot) = model.plots.first()
            && first_plot.family.is_pie_like()
            && let Some(ser) = first_plot.series.first()
        {
            let values: Vec<f64> = ser
                .values
                .iter()
                .map(|v| v.unwrap_or(0.0).max(0.0))
                .collect();
            let labels = if !ser.categories.is_empty() {
                ser.categories.clone()
            } else {
                (0..values.len())
                    .map(|i| format!("항목 {}", i + 1))
                    .collect()
            };
            let colors: Vec<PaintColor> = (0..values.len())
                .map(|i| PaintColor::from(theme.series_color(i)))
                .collect();
            let hole_ratio = if first_plot.family == ChartFamily::Doughnut {
                f64::from(first_plot.hole_size.clamp(15, 85)) / 100.0
            } else {
                0.0
            };
            let pie_spec = PieProSpec {
                title: model.effective_title(),
                subtitle: None,
                labels,
                values,
                colors,
                hole_ratio,
                center_label: None,
                start_angle_deg: first_plot.first_slice_ang,
                explosions_px: Vec::new(),
                show_percent: true,
                show_legend: false,
            };
            return self.render_pie_pro(&pie_spec);
        }

        // Convert Cartesian / Combo OOXML ChartModel into ComboChartSpec.
        let mut combo = ComboChartSpec {
            title: model.effective_title(),
            show_legend: !model.legend_absent,
            legend_pos: model.legend.as_ref().map_or(LegendPos::Bottom, |l| l.pos),
            ..ComboChartSpec::default()
        };

        // Determine primary vs secondary value axis IDs from model.axes.
        let right_val_ax_id = model
            .axes
            .iter()
            .find(|ax| ax.pos == AxisPos::Right)
            .map(|ax| ax.id);
        let left_val_ax = model.axes.iter().find(|ax| ax.pos == AxisPos::Left);
        if let Some(ax) = left_val_ax {
            combo.primary_y_title = ax.title.as_ref().map(|t| t.text.clone());
            if let Some(base) = ax.log_base
                && base > 1.0
            {
                combo.primary_scale_mode =
                    AxisScaleMode::Logarithmic(if (base - 10.0).abs() < 1e-3 {
                        LogBase::Base10
                    } else if (base - 2.0).abs() < 1e-3 {
                        LogBase::Base2
                    } else {
                        LogBase::Custom(base)
                    });
            }
            if let Some(fmt) = &ax.num_fmt {
                combo.primary_y_format = infer_format_style_from_ooxml(fmt);
            }
        }
        if let Some(r_ax) = model.axes.iter().find(|ax| ax.pos == AxisPos::Right) {
            combo.secondary_y_title = r_ax.title.as_ref().map(|t| t.text.clone());
            if let Some(fmt) = &r_ax.num_fmt {
                combo.secondary_y_format = infer_format_style_from_ooxml(fmt);
            }
        }
        if let Some(b_ax) = model.axes.iter().find(|ax| ax.pos == AxisPos::Bottom) {
            combo.x_axis_title = b_ax.title.as_ref().map(|t| t.text.clone());
        }

        let mut global_series_idx = 0usize;
        for (p_idx, plot) in model.plots.iter().enumerate() {
            let is_secondary = right_val_ax_id.is_some_and(|rid| plot.ax_ids.contains(&rid))
                || (p_idx > 0 && right_val_ax_id.is_some());
            let axis = if is_secondary {
                ComboAxisAssignment::Secondary
            } else {
                ComboAxisAssignment::Primary
            };

            let kind = match (plot.family, plot.grouping) {
                (
                    ChartFamily::Column
                    | ChartFamily::Column3D
                    | ChartFamily::Bar
                    | ChartFamily::Bar3D,
                    ChartGrouping::Stacked | ChartGrouping::PercentStacked,
                ) => ComboSeriesKind::StackedBar,
                (
                    ChartFamily::Column
                    | ChartFamily::Column3D
                    | ChartFamily::Bar
                    | ChartFamily::Bar3D,
                    _,
                ) => ComboSeriesKind::ClusteredBar,
                (ChartFamily::Line | ChartFamily::Line3D, _) => {
                    if plot.smooth {
                        ComboSeriesKind::SmoothLine
                    } else {
                        ComboSeriesKind::Line
                    }
                }
                (
                    ChartFamily::Area | ChartFamily::Area3D,
                    ChartGrouping::Stacked | ChartGrouping::PercentStacked,
                ) => ComboSeriesKind::StackedArea,
                (ChartFamily::Area | ChartFamily::Area3D, _) => ComboSeriesKind::Area,
                (ChartFamily::Scatter, _) => ComboSeriesKind::Scatter,
                (ChartFamily::Bubble, _) => ComboSeriesKind::Bubble,
                _ => ComboSeriesKind::Line,
            };

            for ser in &plot.series {
                if combo.categories.is_empty() && !ser.categories.is_empty() {
                    combo.categories = ser.categories.clone();
                }
                let resolved_col = theme
                    .resolve_shape_fill_color(&ser.sp_pr)
                    .or_else(|| {
                        ser.sp_pr
                            .line
                            .as_ref()
                            .and_then(|l| theme.resolve_line_color(l))
                    })
                    .unwrap_or_else(|| theme.series_color(global_series_idx));
                let show_lbls = plot.d_lbls.any_enabled()
                    || ser.d_lbls.as_ref().is_some_and(|d| d.any_enabled());

                let trendlines: Vec<RegressionOptions> = ser
                    .trendlines
                    .iter()
                    .map(RegressionOptions::from_trendline_spec)
                    .collect();
                let error_bars: Vec<ErrorBarProSpec> = ser
                    .err_bars
                    .iter()
                    .map(ErrorBarProSpec::from_ooxml)
                    .collect();

                let marker = ser.marker.as_ref().map(|m| m.symbol).unwrap_or(
                    if kind.is_line() || kind.is_xy() {
                        MarkerSymbol::Circle
                    } else {
                        MarkerSymbol::None
                    },
                );

                combo.series.push(ComboSeriesSpec {
                    name: if ser.name.is_empty() {
                        format!("Series {}", global_series_idx + 1)
                    } else {
                        ser.name.clone()
                    },
                    kind,
                    axis,
                    values: ser.values.clone(),
                    x_values: ser.x_values.clone(),
                    bubble_sizes: ser.bubble_sizes.clone(),
                    color: Some(PaintColor::from(resolved_col)),
                    stroke_width: if kind.is_line() { 2.2 } else { 1.2 },
                    marker,
                    marker_radius_px: 3.8,
                    fill_alpha: if kind.is_area() { 80 } else { 238 },
                    show_data_labels: show_lbls,
                    trendlines,
                    error_bars,
                });
                global_series_idx += 1;
            }
        }

        self.render_combo(&combo)
    }

    // ========================================================================
    // Internal Drawing Helpers
    // ========================================================================

    fn series_color(&self, idx: usize) -> PaintColor {
        if self.config.palette.is_empty() {
            PaintColor::rgb(37, 99, 235)
        } else {
            self.config.palette[idx % self.config.palette.len()]
        }
    }

    fn make_text_cmd(
        &self,
        x: f64,
        y: f64,
        text: String,
        font_size_px: f64,
        bold: bool,
        color: PaintColor,
    ) -> PaintCommand {
        let fs = font_size_px.max(4.0);
        let width_px = estimate_text_width(&text, fs).max(1.0);
        PaintCommand::DrawText {
            x: if x.is_finite() { x } else { 0.0 },
            y: if y.is_finite() { y } else { 0.0 },
            text,
            font_family: self.config.font_family.clone(),
            font_resource_id: None,
            font_size_px: fs,
            bold,
            italic: false,
            color,
            width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_rotated_text_cmd(
        &self,
        x: f64,
        y: f64,
        text: String,
        font_size_px: f64,
        bold: bool,
        color: PaintColor,
        angle_deg: f64,
    ) -> PaintCommand {
        let fs = font_size_px.max(4.0);
        let width_px = estimate_text_width(&text, fs).max(1.0);
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        PaintCommand::DrawText {
            x: sx,
            y: sy,
            text,
            font_family: self.config.font_family.clone(),
            font_resource_id: None,
            font_size_px: fs,
            bold,
            italic: false,
            color,
            width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations {
                rotated: Some(RotatedText {
                    angle_deg,
                    pivot_x: sx,
                    pivot_y: sy,
                }),
                ..TextDecorations::default()
            }),
            source_id: None,
            editor_only: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_grid_and_axes(
        &self,
        spec: &ComboChartSpec,
        plot: RectPx,
        primary_ticks: &NiceTickResult,
        secondary_ticks: Option<&NiceTickResult>,
        primary_log_ticks: Option<&LogTickResult>,
        x_ticks: Option<&NiceTickResult>,
        cat_plan: &CategoryLabelPlan,
        out: &mut Vec<PaintCommand>,
    ) {
        let grid_stroke = StrokeStyle::solid(0.65);
        let minor_stroke = StrokeStyle::dashed(0.45, vec![2.0, 2.5]);
        let axis_stroke = StrokeStyle::solid(1.0);
        let zero_stroke = StrokeStyle::solid(1.25);

        // Primary Y minor & major horizontal gridlines + left tick labels.
        if let Some(log_r) = primary_log_ticks {
            if spec.show_minor_gridlines {
                for mt in &log_r.minor_ticks {
                    let y = plot.y + plot.height * (1.0 - mt.norm);
                    out.push(PaintCommand::StrokeLine {
                        x1: plot.x,
                        y1: y,
                        x2: plot.x + plot.width,
                        y2: y,
                        stroke: minor_stroke.clone(),
                        color: self.config.minor_grid_color,
                        border_style: BorderLineStyle::Dot,
                    });
                }
            }
            for tk in &log_r.major_ticks {
                let y = plot.y + plot.height * (1.0 - tk.norm);
                if spec.show_gridlines {
                    out.push(PaintCommand::StrokeLine {
                        x1: plot.x,
                        y1: y,
                        x2: plot.x + plot.width,
                        y2: y,
                        stroke: grid_stroke.clone(),
                        color: self.config.grid_color,
                        border_style: BorderLineStyle::Solid,
                    });
                }
                out.push(PaintCommand::StrokeLine {
                    x1: plot.x - 4.0,
                    y1: y,
                    x2: plot.x,
                    y2: y,
                    stroke: axis_stroke.clone(),
                    color: self.config.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
                let tw = estimate_text_width(&tk.label, self.config.tick_font_size_px);
                out.push(self.make_text_cmd(
                    (plot.x - tw - 7.0).max(2.0),
                    y + self.config.tick_font_size_px * 0.35,
                    tk.label.clone(),
                    self.config.tick_font_size_px,
                    false,
                    self.config.muted_text_color,
                ));
            }
        } else {
            if spec.show_minor_gridlines {
                for mt in &primary_ticks.minor_ticks {
                    let y = plot.y + plot.height * (1.0 - mt.norm);
                    out.push(PaintCommand::StrokeLine {
                        x1: plot.x,
                        y1: y,
                        x2: plot.x + plot.width,
                        y2: y,
                        stroke: minor_stroke.clone(),
                        color: self.config.minor_grid_color,
                        border_style: BorderLineStyle::Dot,
                    });
                }
            }
            for tk in &primary_ticks.ticks {
                let y = plot.y + plot.height * (1.0 - tk.norm);
                if spec.show_gridlines {
                    out.push(PaintCommand::StrokeLine {
                        x1: plot.x,
                        y1: y,
                        x2: plot.x + plot.width,
                        y2: y,
                        stroke: if tk.is_zero {
                            zero_stroke.clone()
                        } else {
                            grid_stroke.clone()
                        },
                        color: if tk.is_zero {
                            self.config.zero_axis_color
                        } else {
                            self.config.grid_color
                        },
                        border_style: BorderLineStyle::Solid,
                    });
                }
                out.push(PaintCommand::StrokeLine {
                    x1: plot.x - 4.0,
                    y1: y,
                    x2: plot.x,
                    y2: y,
                    stroke: axis_stroke.clone(),
                    color: self.config.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
                let tw = estimate_text_width(&tk.label, self.config.tick_font_size_px);
                out.push(self.make_text_cmd(
                    (plot.x - tw - 7.0).max(2.0),
                    y + self.config.tick_font_size_px * 0.35,
                    tk.label.clone(),
                    self.config.tick_font_size_px,
                    false,
                    self.config.muted_text_color,
                ));
            }
        }

        // Primary left spine & bottom spine.
        out.push(PaintCommand::StrokeLine {
            x1: plot.x,
            y1: plot.y,
            x2: plot.x,
            y2: plot.y + plot.height,
            stroke: axis_stroke.clone(),
            color: self.config.axis_color,
            border_style: BorderLineStyle::Solid,
        });
        out.push(PaintCommand::StrokeLine {
            x1: plot.x,
            y1: plot.y + plot.height,
            x2: plot.x + plot.width,
            y2: plot.y + plot.height,
            stroke: axis_stroke.clone(),
            color: self.config.axis_color,
            border_style: BorderLineStyle::Solid,
        });

        // Secondary right Y-axis spine & tick labels.
        if let Some(sec) = secondary_ticks {
            let rx = plot.x + plot.width;
            out.push(PaintCommand::StrokeLine {
                x1: rx,
                y1: plot.y,
                x2: rx,
                y2: plot.y + plot.height,
                stroke: axis_stroke.clone(),
                color: self.config.axis_color,
                border_style: BorderLineStyle::Solid,
            });
            for tk in &sec.ticks {
                let y = plot.y + plot.height * (1.0 - tk.norm);
                out.push(PaintCommand::StrokeLine {
                    x1: rx,
                    y1: y,
                    x2: rx + 4.0,
                    y2: y,
                    stroke: axis_stroke.clone(),
                    color: self.config.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
                out.push(self.make_text_cmd(
                    rx + 7.0,
                    y + self.config.tick_font_size_px * 0.35,
                    tk.label.clone(),
                    self.config.tick_font_size_px,
                    false,
                    self.config.muted_text_color,
                ));
            }
        }

        // X-axis ticks & labels (numeric XY or categorical).
        let x_base_y = plot.y + plot.height;
        if let Some(xs) = x_ticks {
            for tk in &xs.ticks {
                let x = plot.x + plot.width * tk.norm;
                if spec.show_gridlines {
                    out.push(PaintCommand::StrokeLine {
                        x1: x,
                        y1: plot.y,
                        x2: x,
                        y2: x_base_y,
                        stroke: grid_stroke.clone(),
                        color: self.config.grid_color,
                        border_style: BorderLineStyle::Solid,
                    });
                }
                out.push(PaintCommand::StrokeLine {
                    x1: x,
                    y1: x_base_y,
                    x2: x,
                    y2: x_base_y + 4.0,
                    stroke: axis_stroke.clone(),
                    color: self.config.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
                let tw = estimate_text_width(&tk.label, self.config.tick_font_size_px);
                out.push(self.make_text_cmd(
                    (x - tw * 0.5).max(2.0),
                    x_base_y + self.config.tick_font_size_px + 5.0,
                    tk.label.clone(),
                    self.config.tick_font_size_px,
                    false,
                    self.config.muted_text_color,
                ));
            }
        } else {
            let cat_n = spec.category_count();
            let slot_w = plot.width / (cat_n as f64);
            let stride = cat_plan.skip_stride.max(1);
            for i in (0..cat_n).step_by(stride) {
                let cx = plot.x + (i as f64 + 0.5) * slot_w;
                out.push(PaintCommand::StrokeLine {
                    x1: cx,
                    y1: x_base_y,
                    x2: cx,
                    y2: x_base_y + 3.5,
                    stroke: axis_stroke.clone(),
                    color: self.config.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
                let label = spec
                    .categories
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| format!("{}", i + 1));
                let tw = estimate_text_width(&label, self.config.tick_font_size_px);
                if cat_plan.rotation_deg.abs() > 1.0 {
                    out.push(self.make_rotated_text_cmd(
                        cx,
                        x_base_y + 12.0,
                        label,
                        self.config.tick_font_size_px,
                        false,
                        self.config.muted_text_color,
                        cat_plan.rotation_deg,
                    ));
                } else {
                    out.push(self.make_text_cmd(
                        (cx - tw * 0.5).max(2.0),
                        x_base_y + self.config.tick_font_size_px + 5.0,
                        label,
                        self.config.tick_font_size_px,
                        false,
                        self.config.muted_text_color,
                    ));
                }
            }
        }

        // Axis titles (left rotated -90°, right rotated +90°, bottom horizontal).
        if let Some(pt) = spec.primary_y_title.as_deref()
            && !pt.trim().is_empty()
        {
            out.push(self.make_rotated_text_cmd(
                self.config.outer_padding_px + self.config.axis_title_font_size_px * 0.6,
                plot.y + plot.height * 0.5,
                pt.to_string(),
                self.config.axis_title_font_size_px,
                true,
                self.config.text_color,
                -90.0,
            ));
        }
        if let Some(st) = spec.secondary_y_title.as_deref()
            && !st.trim().is_empty()
            && secondary_ticks.is_some()
        {
            out.push(
                self.make_rotated_text_cmd(
                    (self.config.width_px - self.config.outer_padding_px - 4.0)
                        .max(plot.x + plot.width + 16.0),
                    plot.y + plot.height * 0.5,
                    st.to_string(),
                    self.config.axis_title_font_size_px,
                    true,
                    self.config.text_color,
                    90.0,
                ),
            );
        }
        if let Some(xt) = spec.x_axis_title.as_deref()
            && !xt.trim().is_empty()
        {
            let tw = estimate_text_width(xt, self.config.axis_title_font_size_px);
            out.push(
                self.make_text_cmd(
                    (plot.x + (plot.width - tw) * 0.5).max(4.0),
                    (x_base_y
                        + cat_plan.required_height_px
                        + self.config.axis_title_font_size_px * 0.7)
                        .min(self.config.height_px - 4.0),
                    xt.to_string(),
                    self.config.axis_title_font_size_px,
                    true,
                    self.config.text_color,
                ),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_titles_and_legend(
        &self,
        title: Option<&str>,
        subtitle: Option<&str>,
        title_rect: Option<RectPx>,
        subtitle_rect: Option<RectPx>,
        legend_rect: Option<RectPx>,
        legend_items: &[(String, PaintColor, bool)],
        out: &mut Vec<PaintCommand>,
    ) {
        if let (Some(t), Some(r)) = (title, title_rect) {
            let tw = estimate_text_width(t, self.config.title_font_size_px);
            let tx = (r.x + (r.width - tw) * 0.5).max(r.x);
            out.push(self.make_text_cmd(
                tx,
                r.y + self.config.title_font_size_px,
                t.to_string(),
                self.config.title_font_size_px,
                true,
                self.config.text_color,
            ));
        }

        if let (Some(st), Some(r)) = (subtitle, subtitle_rect) {
            let tw = estimate_text_width(st, self.config.subtitle_font_size_px);
            let tx = (r.x + (r.width - tw) * 0.5).max(r.x);
            out.push(self.make_text_cmd(
                tx,
                r.y + self.config.subtitle_font_size_px,
                st.to_string(),
                self.config.subtitle_font_size_px,
                false,
                self.config.muted_text_color,
            ));
        }

        if let Some(lr) = legend_rect
            && !legend_items.is_empty()
        {
            let fs = self.config.legend_font_size_px;
            let vertical = lr.height > lr.width * 1.1;
            if vertical {
                let mut cur_y = lr.y + 12.0;
                for (name, color, is_line) in legend_items {
                    if cur_y > lr.y + lr.height - 4.0 {
                        break;
                    }
                    self.emit_legend_swatch(lr.x + 4.0, cur_y - 4.0, *color, *is_line, out);
                    out.push(self.make_text_cmd(
                        lr.x + 20.0,
                        cur_y,
                        name.clone(),
                        fs,
                        false,
                        self.config.text_color,
                    ));
                    cur_y += fs * 1.65;
                }
            } else {
                let total_w: f64 = legend_items
                    .iter()
                    .map(|(n, _, _)| estimate_text_width(n, fs) + 26.0)
                    .sum();
                let mut cur_x = (lr.x + (lr.width - total_w) * 0.5).max(lr.x + 4.0);
                let base_y = lr.y + fs + 2.0;
                for (name, color, is_line) in legend_items {
                    let item_w = estimate_text_width(name, fs) + 26.0;
                    if cur_x + item_w > lr.x + lr.width + 2.0 {
                        break;
                    }
                    self.emit_legend_swatch(cur_x, base_y - 4.0, *color, *is_line, out);
                    out.push(self.make_text_cmd(
                        cur_x + 15.0,
                        base_y,
                        name.clone(),
                        fs,
                        false,
                        self.config.text_color,
                    ));
                    cur_x += item_w;
                }
            }
        }
    }

    fn emit_legend_swatch(
        &self,
        x: f64,
        cy: f64,
        color: PaintColor,
        is_line: bool,
        out: &mut Vec<PaintCommand>,
    ) {
        if is_line {
            out.push(PaintCommand::StrokeLine {
                x1: x,
                y1: cy,
                x2: x + 11.0,
                y2: cy,
                stroke: StrokeStyle {
                    width: 2.0,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(2.0)
                },
                color,
                border_style: BorderLineStyle::Solid,
            });
            out.push(PaintCommand::DrawEllipse {
                cx: x + 5.5,
                cy,
                rx: 2.4,
                ry: 2.4,
                fill: Some(PaintBrush::Solid(color)),
                stroke: Some((StrokeStyle::solid(0.8), self.config.background_color)),
            });
        } else {
            out.push(PaintCommand::FillRect {
                rect: RectPx {
                    x,
                    y: cy - 4.0,
                    width: 10.0,
                    height: 8.0,
                },
                brush: PaintBrush::Solid(color),
            });
        }
    }
}

// ============================================================================
// Geometry & Serialization Helpers
// ============================================================================

/// Build a semantic `LayerNode::Group` with `SemanticRole::Chart` and explicit z-order.
fn named_group(id: &str, z_order: i32, commands: Vec<PaintCommand>) -> LayerNode {
    LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Chart),
            id: Some(id.to_string()),
            label: Some(id.to_string()),
            z_order,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(commands)],
    }
}

/// Construct an exact closed annular ring sector (Donut wedge) between `r_inner` and `r_outer`.
pub fn build_annular_sector_path(
    cx: f64,
    cy: f64,
    r_inner: f64,
    r_outer: f64,
    start_angle_rad: f64,
    sweep_angle_rad: f64,
) -> VectorPath {
    let sweep = sweep_angle_rad.clamp(-TAU + 1e-4, TAU - 1e-4);
    let outer_arc = VectorPath::from_arc(
        cx,
        cy,
        r_outer,
        r_outer,
        start_angle_rad,
        sweep,
        ArcMode::Open,
    );
    let inner_arc = VectorPath::from_arc(
        cx,
        cy,
        r_inner,
        r_inner,
        start_angle_rad + sweep,
        -sweep,
        ArcMode::Open,
    );

    let mut path = VectorPath::with_capacity(outer_arc.len() + inner_arc.len() + 2);
    path.verbs.extend(outer_arc.verbs);
    for (idx, verb) in inner_arc.verbs.into_iter().enumerate() {
        if idx == 0 {
            if let crate::paint::PathVerb::MoveTo { x, y } = verb {
                path.line_to(x, y);
            }
        } else {
            path.verbs.push(verb);
        }
    }
    path.close();
    path
}

/// Infer a [`NumberFormatStyle`] from an OOXML `numFmt` format code string.
fn infer_format_style_from_ooxml(fmt: &str) -> NumberFormatStyle {
    let f = fmt.trim();
    if f.contains('%') {
        let dec = f.split('.').nth(1).map_or(0, |s| {
            s.chars().take_while(|&c| c == '0' || c == '#').count()
        });
        NumberFormatStyle::Percent {
            decimals: dec,
            input_is_fraction: true,
        }
    } else if f.contains('₩') {
        NumberFormatStyle::Currency {
            symbol: "₩".to_string(),
            decimals: 0,
        }
    } else if f.contains('$') {
        NumberFormatStyle::Currency {
            symbol: "$".to_string(),
            decimals: 0,
        }
    } else if f.contains('#') && f.contains(',') {
        NumberFormatStyle::Comma { decimals: 0 }
    } else {
        NumberFormatStyle::General
    }
}

/// Lightweight deterministic SVG preview serializer for a Paint IR v2 [`SceneLayerTree`].
pub fn scene_to_svg_preview(scene: &SceneLayerTree) -> String {
    let cmds = scene.flatten_to_commands();
    let mut svg = String::with_capacity(cmds.len() * 72 + 128);
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{:.1}" height="{:.1}" viewBox="0 0 {:.1} {:.1}">"#,
        scene.width_px, scene.height_px, scene.width_px, scene.height_px
    );
    for cmd in &cmds {
        match cmd {
            PaintCommand::FillRect {
                rect,
                brush: PaintBrush::Solid(c),
            } => {
                let _ = write!(
                    svg,
                    r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" fill="{}"/>"#,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    c.to_css()
                );
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                let _ = write!(
                    svg,
                    r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" fill="none" stroke="{}" stroke-width="{:.2}"/>"#,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    color.to_css(),
                    stroke.width
                );
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                ..
            } => {
                let _ = write!(
                    svg,
                    r#"<line x1="{:.2}" y1="{:.2}" x2="{:.2}" y2="{:.2}" stroke="{}" stroke-width="{:.2}"/>"#,
                    x1,
                    y1,
                    x2,
                    y2,
                    color.to_css(),
                    stroke.width
                );
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let fill_css = fill
                    .as_ref()
                    .and_then(|b| match b {
                        PaintBrush::Solid(c) => Some(c.to_css()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "none".to_string());
                let (stroke_css, sw) = stroke
                    .as_ref()
                    .map_or(("none".to_string(), 0.0), |(st, c)| (c.to_css(), st.width));
                let _ = write!(
                    svg,
                    r#"<ellipse cx="{:.2}" cy="{:.2}" rx="{:.2}" ry="{:.2}" fill="{}" stroke="{}" stroke-width="{:.2}"/>"#,
                    cx, cy, rx, ry, fill_css, stroke_css, sw
                );
            }
            PaintCommand::FillPath {
                path,
                brush: PaintBrush::Solid(c),
                ..
            } => {
                let _ = write!(
                    svg,
                    r#"<path d="{}" fill="{}"/>"#,
                    path.to_svg_path_d(),
                    c.to_css()
                );
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                let _ = write!(
                    svg,
                    r#"<path d="{}" fill="none" stroke="{}" stroke-width="{:.2}"/>"#,
                    path.to_svg_path_d(),
                    color.to_css(),
                    stroke.width
                );
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_size_px,
                color,
                ..
            } => {
                let escaped = text
                    .replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;");
                let _ = write!(
                    svg,
                    r#"<text x="{:.2}" y="{:.2}" font-size="{:.1}" fill="{}">{}</text>"#,
                    x,
                    y,
                    font_size_px,
                    color.to_css(),
                    escaped
                );
            }
            _ => {}
        }
    }
    svg.push_str("</svg>");
    svg
}

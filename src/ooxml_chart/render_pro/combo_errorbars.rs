//! Dual-Y secondary axis synchronizer, Combo Chart compositor (Clustered/Stacked Bar +
//! Secondary Line + Area + Scatter/Bubble + Reference Threshold Lines + Shaded Target Zones),
//! and Error Bars (`Fixed`, `Percentage`, `StdDev`, `StdErr`, `Custom Plus/Minus`, `CI95`)
//! with crisp T-caps and semi-transparent confidence ribbon bands.

use crate::ooxml_chart::layout::estimate_text_width;
use crate::ooxml_chart::render_pro::label_placement::{
    LabelAnchorKind, LabelBox, LabelCandidate, ObstacleRect,
};
use crate::ooxml_chart::render_pro::nice_ticks::{
    AxisScaleMode, NiceTickResult, NumberFormatStyle, WilkinsonConfig, WilkinsonScoreBreakdown,
    build_nice_tick_result, format_number_pro, solve_wilkinson_ticks,
};
use crate::ooxml_chart::render_pro::trendlines::{
    RegressionOptions, RegressionResult, fit_regression, student_t_critical,
};
use crate::ooxml_chart::types::{
    ErrorBarDir, ErrorBarSpec, ErrorBarType, ErrorBarValType, LegendPos, MarkerSymbol,
};
use crate::paint::{
    BorderLineStyle, FillRule, HatchStyle, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeStyle, TextDecorations, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;

// ============================================================================
// Dual-Y Secondary Axis Synchronizer
// ============================================================================

/// Synchronization policy between primary (left) and secondary (right) Y axes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DualAxisSyncMode {
    /// Align `0.0` baselines on both axes pixel-for-pixel AND share major horizontal gridlines.
    #[default]
    AlignZero,
    /// Match major tick interval count so horizontal gridlines line up even without zero in range.
    MatchTickCount,
    /// Solve primary and secondary axes independently.
    Independent,
}

/// Configuration for synchronizing primary & secondary value axes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualAxisSyncConfig {
    pub mode: DualAxisSyncMode,
    pub target_ticks: usize,
    /// Guarantee `0.0` appears on both axes whenever `AlignZero` is active.
    pub force_include_zero: bool,
    pub primary_format: NumberFormatStyle,
    pub secondary_format: NumberFormatStyle,
    pub axis_height_px: f64,
    pub font_size_px: f64,
    pub minor_subdivisions: usize,
}

impl Default for DualAxisSyncConfig {
    fn default() -> Self {
        Self {
            mode: DualAxisSyncMode::AlignZero,
            target_ticks: 6,
            force_include_zero: true,
            primary_format: NumberFormatStyle::General,
            secondary_format: NumberFormatStyle::Percent {
                decimals: 1,
                input_is_fraction: true,
            },
            axis_height_px: 260.0,
            font_size_px: 9.5,
            minor_subdivisions: 0,
        }
    }
}

/// Synchronized primary & secondary Y-axis scale pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualAxisSyncResult {
    pub primary: NiceTickResult,
    pub secondary: NiceTickResult,
    /// Shared normalized zero position in `[0.0, 1.0]` when aligned.
    pub zero_norm: Option<f64>,
    /// True when both primary and secondary map `0.0` to the same normalized Y coordinate (`< 1e-9`).
    pub is_zero_aligned: bool,
    /// True when both axes have identical major tick counts and aligned gridline norms.
    pub gridlines_aligned: bool,
    /// Normalized Y positions `[0.0..=1.0]` of shared major gridlines.
    pub gridline_norms: Vec<f64>,
}

/// Snap a positive raw step upward to the smallest clean step in `{1, 2, 2.5, 4, 5, 10} × 10^k`.
pub fn ceil_nice_step(raw_step: f64) -> f64 {
    if !raw_step.is_finite() || raw_step <= 0.0 {
        return 1.0;
    }
    let exp = raw_step.log10().floor();
    let mag = 10.0_f64.powf(exp);
    let frac = raw_step / mag;
    let nice = if frac <= 1.0 + 1e-12 {
        1.0
    } else if frac <= 2.0 + 1e-12 {
        2.0
    } else if frac <= 2.5 + 1e-12 {
        2.5
    } else if frac <= 4.0 + 1e-12 {
        4.0
    } else if frac <= 5.0 + 1e-12 {
        5.0
    } else {
        10.0
    };
    nice * mag
}

/// Synchronize primary `(p_min, p_max)` and secondary `(s_min, s_max)` value axes.
///
/// In [`DualAxisSyncMode::AlignZero`], guarantees:
/// 1. Both scales completely cover their respective data domains (`min <= dmin && max >= dmax`).
/// 2. Primary and secondary zero baselines map to the exact same normalized Y coordinate
///    (`|primary.zero_norm() - secondary.zero_norm()| < 1e-9`).
/// 3. Both axes share the exact same number of major tick intervals so horizontal gridlines
///    never clash visually across the dual-axis chart.
pub fn synchronize_dual_axes(
    primary_range: (f64, f64),
    secondary_range: (f64, f64),
    config: &DualAxisSyncConfig,
) -> DualAxisSyncResult {
    let mut p_min = if primary_range.0.is_finite() {
        primary_range.0
    } else {
        0.0
    };
    let mut p_max = if primary_range.1.is_finite() {
        primary_range.1
    } else {
        1.0
    };
    if p_min > p_max {
        std::mem::swap(&mut p_min, &mut p_max);
    }

    let mut s_min = if secondary_range.0.is_finite() {
        secondary_range.0
    } else {
        0.0
    };
    let mut s_max = if secondary_range.1.is_finite() {
        secondary_range.1
    } else {
        1.0
    };
    if s_min > s_max {
        std::mem::swap(&mut s_min, &mut s_max);
    }

    let primary_cfg = WilkinsonConfig {
        target_ticks: config.target_ticks.clamp(3, 14),
        min_ticks: 3,
        max_ticks: 14,
        only_loose: true,
        include_zero: config.force_include_zero || config.mode == DualAxisSyncMode::AlignZero,
        axis_length_px: config.axis_height_px.max(40.0),
        font_size_px: config.font_size_px,
        is_horizontal_axis: false,
        format: config.primary_format.clone(),
        minor_subdivisions: config.minor_subdivisions,
        ..WilkinsonConfig::default()
    };

    let secondary_cfg = WilkinsonConfig {
        format: config.secondary_format.clone(),
        ..primary_cfg.clone()
    };

    if config.mode == DualAxisSyncMode::Independent {
        let primary = solve_wilkinson_ticks(p_min, p_max, &primary_cfg);
        let secondary = solve_wilkinson_ticks(s_min, s_max, &secondary_cfg);
        let z_p = primary.zero_norm();
        let z_s = secondary.zero_norm();
        let is_zero_aligned = match (z_p, z_s) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-6,
            _ => false,
        };
        let gridline_norms = primary.ticks.iter().map(|t| t.norm).collect();
        return DualAxisSyncResult {
            primary,
            secondary,
            zero_norm: if is_zero_aligned { z_p } else { None },
            is_zero_aligned,
            gridlines_aligned: false,
            gridline_norms,
        };
    }

    let mut primary = solve_wilkinson_ticks(p_min, p_max, &primary_cfg);

    let should_align_zero = config.mode == DualAxisSyncMode::AlignZero
        && (config.force_include_zero
            || (p_min <= 0.0 && p_max >= 0.0)
            || (s_min <= 0.0 && s_max >= 0.0));

    if should_align_zero {
        let p_step = primary.step.max(1e-12);
        // Compute exact integer slot counts below and above 0.0 for primary.
        let mut neg_slots = if primary.min < -1e-12 {
            ((-primary.min) / p_step).ceil().max(1.0) as usize
        } else {
            0
        };
        let mut pos_slots = if primary.max > 1e-12 {
            (primary.max / p_step).ceil().max(1.0) as usize
        } else {
            0
        };

        // Ensure secondary negative or positive tails have at least 1 slot on the shared zero grid!
        if s_min < -1e-12 && neg_slots == 0 {
            let ratio = if s_max > 1e-12 {
                ((-s_min) / s_max).clamp(0.2, 2.0)
            } else {
                1.0
            };
            neg_slots = ((pos_slots.max(1) as f64) * ratio).ceil().clamp(1.0, 4.0) as usize;
        }
        if s_max > 1e-12 && pos_slots == 0 {
            let ratio = if s_min < -1e-12 {
                (s_max / (-s_min)).clamp(0.2, 2.0)
            } else {
                1.0
            };
            pos_slots = ((neg_slots.max(1) as f64) * ratio).ceil().clamp(1.0, 4.0) as usize;
        }
        if neg_slots == 0 && pos_slots == 0 {
            pos_slots = 4;
        }

        // Rebuild primary with exact integer slots around 0.0.
        let new_p_min = -(neg_slots as f64) * p_step;
        let new_p_max = (pos_slots as f64) * p_step;
        primary = build_nice_tick_result(
            new_p_min,
            new_p_max,
            p_step,
            primary.chosen_q,
            primary.chosen_j,
            primary.score,
            false,
            &primary_cfg,
        );

        // Compute smallest nice secondary step covering [s_min, s_max] in (neg_slots, pos_slots).
        let req_pos = if pos_slots > 0 && s_max > 0.0 {
            s_max / (pos_slots as f64)
        } else {
            0.0
        };
        let req_neg = if neg_slots > 0 && s_min < 0.0 {
            (-s_min) / (neg_slots as f64)
        } else {
            0.0
        };
        let mut raw_s_step = req_pos.max(req_neg);
        if raw_s_step <= 1e-14 {
            let span = (s_max - s_min).abs().max(1.0);
            raw_s_step = span / ((neg_slots + pos_slots).max(1) as f64);
        }
        let s_step = ceil_nice_step(raw_s_step);
        let new_s_min = -(neg_slots as f64) * s_step;
        let new_s_max = (pos_slots as f64) * s_step;

        let secondary = build_nice_tick_result(
            new_s_min,
            new_s_max,
            s_step,
            1.0,
            1,
            WilkinsonScoreBreakdown {
                simplicity: 1.0,
                coverage: 0.9,
                density: 1.0,
                legibility: 1.0,
                total: 0.98,
            },
            false,
            &secondary_cfg,
        );

        let total_slots = (neg_slots + pos_slots).max(1) as f64;
        let zero_norm = Some((neg_slots as f64) / total_slots);
        let gridline_norms = primary.ticks.iter().map(|t| t.norm).collect();
        return DualAxisSyncResult {
            primary,
            secondary,
            zero_norm,
            is_zero_aligned: true,
            gridlines_aligned: true,
            gridline_norms,
        };
    }

    // MatchTickCount mode (no zero requirement): match primary's exact interval count `n_int`.
    let n_int = primary.ticks.len().saturating_sub(1).max(1);
    let raw_span = (s_max - s_min).abs().max(1e-9);
    let s_step = ceil_nice_step(raw_span / (n_int as f64));
    let mut s_lo = (s_min / s_step).floor() * s_step;
    let mut s_hi = s_lo + s_step * (n_int as f64);
    // If ceiling didn't cover s_max due to floor alignment, bump step one notch.
    let final_step = if s_hi < s_max - 1e-12 {
        let bumped = ceil_nice_step(s_step * 1.05);
        s_lo = (s_min / bumped).floor() * bumped;
        s_hi = s_lo + bumped * (n_int as f64);
        bumped
    } else {
        s_step
    };

    let secondary = build_nice_tick_result(
        s_lo,
        s_hi,
        final_step,
        1.0,
        1,
        WilkinsonScoreBreakdown::default(),
        false,
        &secondary_cfg,
    );
    let z_p = primary.zero_norm();
    let z_s = secondary.zero_norm();
    let is_zero_aligned = match (z_p, z_s) {
        (Some(a), Some(b)) => (a - b).abs() < 1e-6,
        _ => false,
    };
    let gridline_norms = primary.ticks.iter().map(|t| t.norm).collect();

    DualAxisSyncResult {
        primary,
        secondary,
        zero_norm: if is_zero_aligned { z_p } else { None },
        is_zero_aligned,
        gridlines_aligned: true,
        gridline_norms,
    }
}

// ============================================================================
// Error Bars & Confidence Ribbon Bands
// ============================================================================

/// Error bar magnitude calculation mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorBarComputationMode {
    /// Constant fixed offset `±value`.
    Fixed(f64),
    /// Percentage of each data point's absolute magnitude (`10.0` = `±10%`).
    Percentage(f64),
    /// Sample standard deviation multiplied by `multiplier` (default `1.0`).
    StdDev(f64),
    /// Standard error of the mean (`s / sqrt(n)`) multiplied by `multiplier` (default `1.0`).
    StdErr(f64),
    /// 95% Student-`t` confidence interval half-width (`t_{0.025, n-1} * s / sqrt(n)`).
    ConfidenceInterval95,
    /// Asymmetric per-point custom plus/minus offsets.
    Custom { plus: Vec<f64>, minus: Vec<f64> },
}

impl Default for ErrorBarComputationMode {
    fn default() -> Self {
        Self::StdErr(1.0)
    }
}

/// Error bar orientation axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorBarDirection {
    #[default]
    Vertical,
    Horizontal,
}

/// Which sides of the error bar are rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorBarExtent {
    #[default]
    Both,
    PlusOnly,
    MinusOnly,
}

/// Visual styling for error bar stems and T-caps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBarStyle {
    pub color: PaintColor,
    pub stroke_width: f64,
    pub cap_width_px: f64,
    pub show_caps: bool,
    pub dash_array: Vec<f64>,
}

impl Default for ErrorBarStyle {
    fn default() -> Self {
        Self {
            color: PaintColor::rgb(51, 65, 85),
            stroke_width: 1.25,
            cap_width_px: 8.0,
            show_caps: true,
            dash_array: Vec::new(),
        }
    }
}

/// Publication error bar & optional confidence ribbon band specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBarProSpec {
    pub mode: ErrorBarComputationMode,
    pub direction: ErrorBarDirection,
    pub extent: ErrorBarExtent,
    pub style: ErrorBarStyle,
    /// When `true`, renders a smooth translucent ribbon polygon spanning `[lower, upper]` behind the series.
    pub show_ribbon_band: bool,
    /// Opacity alpha (`0..=255`) for the ribbon band fill.
    pub ribbon_alpha: u8,
}

impl Default for ErrorBarProSpec {
    fn default() -> Self {
        Self {
            mode: ErrorBarComputationMode::StdErr(1.0),
            direction: ErrorBarDirection::Vertical,
            extent: ErrorBarExtent::Both,
            style: ErrorBarStyle::default(),
            show_ribbon_band: false,
            ribbon_alpha: 42,
        }
    }
}

impl ErrorBarProSpec {
    /// Convert an OOXML [`ErrorBarSpec`] into [`ErrorBarProSpec`].
    pub fn from_ooxml(spec: &ErrorBarSpec) -> Self {
        let mode = match spec.val_type {
            ErrorBarValType::FixedVal => ErrorBarComputationMode::Fixed(spec.val.abs()),
            ErrorBarValType::Percentage => ErrorBarComputationMode::Percentage(spec.val.abs()),
            ErrorBarValType::StdDev => ErrorBarComputationMode::StdDev(spec.val.abs()),
            ErrorBarValType::StdErr => ErrorBarComputationMode::StdErr(spec.val.abs()),
            ErrorBarValType::Custom => ErrorBarComputationMode::Custom {
                plus: spec.plus.clone(),
                minus: spec.minus.clone(),
            },
        };
        let direction = match spec.dir {
            ErrorBarDir::X => ErrorBarDirection::Horizontal,
            ErrorBarDir::Y => ErrorBarDirection::Vertical,
        };
        let extent = match spec.bar_type {
            ErrorBarType::Both => ErrorBarExtent::Both,
            ErrorBarType::Plus => ErrorBarExtent::PlusOnly,
            ErrorBarType::Minus => ErrorBarExtent::MinusOnly,
        };
        Self {
            mode,
            direction,
            extent,
            style: ErrorBarStyle {
                show_caps: !spec.no_end_cap,
                ..ErrorBarStyle::default()
            },
            show_ribbon_band: false,
            ribbon_alpha: 42,
        }
    }
}

/// Computed per-point error deltas in data units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedErrorBar {
    pub index: usize,
    pub value: f64,
    pub minus_delta: f64,
    pub plus_delta: f64,
    pub lower_value: f64,
    pub upper_value: f64,
}

/// Resolved pixel-space geometry of one error bar (stem + optional plus/minus T-caps).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBarGeometry {
    pub index: usize,
    pub stem: (f64, f64, f64, f64),
    pub plus_cap: Option<(f64, f64, f64, f64)>,
    pub minus_cap: Option<(f64, f64, f64, f64)>,
}

/// Compute per-point error deltas `(minus_delta, plus_delta)` for a series of optional values.
pub fn compute_error_bars_pro(
    spec: &ErrorBarProSpec,
    values: &[Option<f64>],
) -> Vec<Option<ResolvedErrorBar>> {
    let finite_vals: Vec<f64> = values
        .iter()
        .filter_map(|v| v.filter(|x| x.is_finite()))
        .collect();
    let n = finite_vals.len();
    let sample_std_dev = if n >= 2 {
        let mean = finite_vals.iter().sum::<f64>() / (n as f64);
        let var = finite_vals.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / ((n - 1) as f64);
        var.max(0.0).sqrt()
    } else {
        0.0
    };
    let std_err = if n >= 2 {
        sample_std_dev / (n as f64).sqrt()
    } else {
        0.0
    };
    let ci95 = if n >= 2 {
        student_t_critical(n - 1, 0.95) * std_err
    } else {
        0.0
    };

    values
        .iter()
        .enumerate()
        .map(|(i, opt_v)| {
            let v = (*opt_v).filter(|x| x.is_finite())?;
            let (raw_minus, raw_plus) = match &spec.mode {
                ErrorBarComputationMode::Fixed(d) => {
                    let a = d.abs();
                    (a, a)
                }
                ErrorBarComputationMode::Percentage(pct) => {
                    let a = (v.abs() * pct.abs()) / 100.0;
                    (a, a)
                }
                ErrorBarComputationMode::StdDev(mult) => {
                    let a = sample_std_dev * mult.abs();
                    (a, a)
                }
                ErrorBarComputationMode::StdErr(mult) => {
                    let a = std_err * mult.abs();
                    (a, a)
                }
                ErrorBarComputationMode::ConfidenceInterval95 => (ci95, ci95),
                ErrorBarComputationMode::Custom { plus, minus } => {
                    let p = plus
                        .get(i)
                        .copied()
                        .filter(|x| x.is_finite())
                        .unwrap_or(0.0)
                        .abs();
                    let m = minus
                        .get(i)
                        .copied()
                        .filter(|x| x.is_finite())
                        .unwrap_or(0.0)
                        .abs();
                    (m, p)
                }
            };

            let minus_delta = match spec.extent {
                ErrorBarExtent::Both | ErrorBarExtent::MinusOnly => raw_minus,
                ErrorBarExtent::PlusOnly => 0.0,
            };
            let plus_delta = match spec.extent {
                ErrorBarExtent::Both | ErrorBarExtent::PlusOnly => raw_plus,
                ErrorBarExtent::MinusOnly => 0.0,
            };

            Some(ResolvedErrorBar {
                index: i,
                value: v,
                minus_delta,
                plus_delta,
                lower_value: v - minus_delta,
                upper_value: v + plus_delta,
            })
        })
        .collect()
}

/// Convert vertical [`ResolvedErrorBar`] entries into exact pixel-space stem & T-cap geometry.
pub fn build_vertical_error_bar_geometries(
    resolved: &[Option<ResolvedErrorBar>],
    x_coords: &[f64],
    plot: RectPx,
    scale: &NiceTickResult,
    spec: &ErrorBarProSpec,
) -> Vec<ErrorBarGeometry> {
    let half_cap = (spec.style.cap_width_px * 0.5).max(1.5);
    let mut out = Vec::new();

    for (i, eb_opt) in resolved.iter().enumerate() {
        let Some(eb) = eb_opt else {
            continue;
        };
        let Some(&cx) = x_coords.get(i) else {
            continue;
        };
        if !cx.is_finite() {
            continue;
        }
        let y_mid = plot.y + plot.height * (1.0 - scale.value_to_norm_clamped(eb.value));
        let y_hi = plot.y + plot.height * (1.0 - scale.value_to_norm_clamped(eb.upper_value));
        let y_lo = plot.y + plot.height * (1.0 - scale.value_to_norm_clamped(eb.lower_value));

        let stem_top = match spec.extent {
            ErrorBarExtent::Both | ErrorBarExtent::PlusOnly => y_hi,
            ErrorBarExtent::MinusOnly => y_mid,
        };
        let stem_bot = match spec.extent {
            ErrorBarExtent::Both | ErrorBarExtent::MinusOnly => y_lo,
            ErrorBarExtent::PlusOnly => y_mid,
        };

        let plus_cap = if spec.style.show_caps
            && matches!(spec.extent, ErrorBarExtent::Both | ErrorBarExtent::PlusOnly)
            && eb.plus_delta > 0.0
        {
            Some((cx - half_cap, y_hi, cx + half_cap, y_hi))
        } else {
            None
        };

        let minus_cap = if spec.style.show_caps
            && matches!(
                spec.extent,
                ErrorBarExtent::Both | ErrorBarExtent::MinusOnly
            )
            && eb.minus_delta > 0.0
        {
            Some((cx - half_cap, y_lo, cx + half_cap, y_lo))
        } else {
            None
        };

        out.push(ErrorBarGeometry {
            index: eb.index,
            stem: (cx, stem_top, cx, stem_bot),
            plus_cap,
            minus_cap,
        });
    }
    out
}

/// Convert horizontal [`ResolvedErrorBar`] entries into pixel-space stem & vertical T-cap geometry.
pub fn build_horizontal_error_bar_geometries(
    resolved: &[Option<ResolvedErrorBar>],
    y_coords: &[f64],
    plot: RectPx,
    x_scale: &NiceTickResult,
    spec: &ErrorBarProSpec,
) -> Vec<ErrorBarGeometry> {
    let half_cap = (spec.style.cap_width_px * 0.5).max(1.5);
    let mut out = Vec::new();

    for (i, eb_opt) in resolved.iter().enumerate() {
        let Some(eb) = eb_opt else {
            continue;
        };
        let Some(&cy) = y_coords.get(i) else {
            continue;
        };
        if !cy.is_finite() {
            continue;
        }
        let x_mid = plot.x + plot.width * x_scale.value_to_norm_clamped(eb.value);
        let x_hi = plot.x + plot.width * x_scale.value_to_norm_clamped(eb.upper_value);
        let x_lo = plot.x + plot.width * x_scale.value_to_norm_clamped(eb.lower_value);

        let stem_left = match spec.extent {
            ErrorBarExtent::Both | ErrorBarExtent::MinusOnly => x_lo,
            ErrorBarExtent::PlusOnly => x_mid,
        };
        let stem_right = match spec.extent {
            ErrorBarExtent::Both | ErrorBarExtent::PlusOnly => x_hi,
            ErrorBarExtent::MinusOnly => x_mid,
        };

        let plus_cap = if spec.style.show_caps
            && matches!(spec.extent, ErrorBarExtent::Both | ErrorBarExtent::PlusOnly)
            && eb.plus_delta > 0.0
        {
            Some((x_hi, cy - half_cap, x_hi, cy + half_cap))
        } else {
            None
        };

        let minus_cap = if spec.style.show_caps
            && matches!(
                spec.extent,
                ErrorBarExtent::Both | ErrorBarExtent::MinusOnly
            )
            && eb.minus_delta > 0.0
        {
            Some((x_lo, cy - half_cap, x_lo, cy + half_cap))
        } else {
            None
        };

        out.push(ErrorBarGeometry {
            index: eb.index,
            stem: (stem_left, cy, stem_right, cy),
            plus_cap,
            minus_cap,
        });
    }
    out
}

/// Emit Paint IR v2 commands for error bar stems and T-caps.
pub fn emit_error_bars_commands(
    geoms: &[ErrorBarGeometry],
    style: &ErrorBarStyle,
    out: &mut Vec<PaintCommand>,
) {
    let stroke = StrokeStyle {
        width: style.stroke_width.max(0.5),
        dash_array: style.dash_array.clone(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    };
    let cap_stroke = StrokeStyle {
        width: style.stroke_width.max(0.5),
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Round,
        miter_limit: 4.0,
    };

    for g in geoms {
        let (x1, y1, x2, y2) = g.stem;
        if x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() {
            out.push(PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke: stroke.clone(),
                color: style.color,
                border_style: BorderLineStyle::Solid,
            });
        }
        if let Some((cx1, cy1, cx2, cy2)) = g.plus_cap {
            out.push(PaintCommand::StrokeLine {
                x1: cx1,
                y1: cy1,
                x2: cx2,
                y2: cy2,
                stroke: cap_stroke.clone(),
                color: style.color,
                border_style: BorderLineStyle::Solid,
            });
        }
        if let Some((cx1, cy1, cx2, cy2)) = g.minus_cap {
            out.push(PaintCommand::StrokeLine {
                x1: cx1,
                y1: cy1,
                x2: cx2,
                y2: cy2,
                stroke: cap_stroke.clone(),
                color: style.color,
                border_style: BorderLineStyle::Solid,
            });
        }
    }
}

/// Emit a closed translucent confidence ribbon polygon from upper & lower `(x, y)` polylines.
pub fn emit_confidence_ribbon_commands(
    upper_pts: &[(f64, f64)],
    lower_pts: &[(f64, f64)],
    fill_color: PaintColor,
    alpha: u8,
    border_stroke: Option<(f64, PaintColor)>,
    out: &mut Vec<PaintCommand>,
) {
    if upper_pts.len() < 2 || lower_pts.len() < 2 {
        return;
    }
    let mut path = VectorPath::with_capacity(upper_pts.len() + lower_pts.len() + 2);
    path.move_to(upper_pts[0].0, upper_pts[0].1);
    for &(x, y) in &upper_pts[1..] {
        path.line_to(x, y);
    }
    for &(x, y) in lower_pts.iter().rev() {
        path.line_to(x, y);
    }
    path.close();

    if path.is_finite() {
        out.push(PaintCommand::FillPath {
            path,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(fill_color.with_alpha(alpha)),
        });
    }

    if let Some((w, stroke_col)) = border_stroke {
        let st = StrokeStyle::dashed(w.max(0.5), vec![3.0, 2.5]);
        let mut up = VectorPath::with_capacity(upper_pts.len());
        up.move_to(upper_pts[0].0, upper_pts[0].1);
        for &(x, y) in &upper_pts[1..] {
            up.line_to(x, y);
        }
        let mut lo = VectorPath::with_capacity(lower_pts.len());
        lo.move_to(lower_pts[0].0, lower_pts[0].1);
        for &(x, y) in &lower_pts[1..] {
            lo.line_to(x, y);
        }
        if up.is_finite() {
            out.push(PaintCommand::StrokePath {
                path: up,
                stroke: st.clone(),
                color: stroke_col,
            });
        }
        if lo.is_finite() {
            out.push(PaintCommand::StrokePath {
                path: lo,
                stroke: st,
                color: stroke_col,
            });
        }
    }
}

// ============================================================================
// Reference Threshold Lines & Shaded Target Zones
// ============================================================================

/// Orientation & axis binding for a chart reference threshold line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReferenceLineOrientation {
    #[default]
    HorizontalPrimary,
    HorizontalSecondary,
    VerticalCategoryIndex,
    VerticalXValue,
}

/// Alignment of the annotation tag on a reference threshold line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReferenceLabelAlign {
    Start,
    Center,
    #[default]
    End,
}

/// Reference threshold line (e.g., Target KPI, SLA Budget Cap, Break-Even Zero).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceLineSpec {
    pub value: f64,
    pub orientation: ReferenceLineOrientation,
    pub label: Option<String>,
    pub color: PaintColor,
    pub stroke_width: f64,
    pub dash_array: Vec<f64>,
    pub label_align: ReferenceLabelAlign,
}

impl ReferenceLineSpec {
    pub fn horizontal_primary(value: f64, label: impl Into<String>, color: PaintColor) -> Self {
        Self {
            value,
            orientation: ReferenceLineOrientation::HorizontalPrimary,
            label: Some(label.into()),
            color,
            stroke_width: 1.4,
            dash_array: vec![5.0, 3.0],
            label_align: ReferenceLabelAlign::End,
        }
    }

    pub fn horizontal_secondary(value: f64, label: impl Into<String>, color: PaintColor) -> Self {
        Self {
            value,
            orientation: ReferenceLineOrientation::HorizontalSecondary,
            label: Some(label.into()),
            color,
            stroke_width: 1.4,
            dash_array: vec![4.0, 3.0],
            label_align: ReferenceLabelAlign::End,
        }
    }
}

/// Shaded target / tolerance zone spanning `[min_value, max_value]` across the plot area.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetZoneSpec {
    pub min_value: f64,
    pub max_value: f64,
    pub use_secondary_axis: bool,
    pub label: Option<String>,
    pub fill_color: PaintColor,
    pub fill_alpha: u8,
    pub border_color: Option<PaintColor>,
    pub hatch: Option<HatchStyle>,
}

impl TargetZoneSpec {
    pub fn primary_band(
        min_value: f64,
        max_value: f64,
        label: impl Into<String>,
        fill_color: PaintColor,
    ) -> Self {
        Self {
            min_value,
            max_value,
            use_secondary_axis: false,
            label: Some(label.into()),
            fill_color,
            fill_alpha: 36,
            border_color: Some(fill_color.with_alpha(120)),
            hatch: None,
        }
    }
}

/// Emit Paint IR v2 commands for shaded target zones behind chart data series.
pub fn emit_target_zones_commands(
    zones: &[TargetZoneSpec],
    plot: RectPx,
    primary_scale: &NiceTickResult,
    secondary_scale: Option<&NiceTickResult>,
    font_family: &str,
    out: &mut Vec<PaintCommand>,
) {
    for zone in zones {
        let scale = if zone.use_secondary_axis {
            secondary_scale.unwrap_or(primary_scale)
        } else {
            primary_scale
        };
        let lo = zone.min_value.min(zone.max_value);
        let hi = zone.min_value.max(zone.max_value);
        let t_lo = scale.value_to_norm_clamped(lo);
        let t_hi = scale.value_to_norm_clamped(hi);
        let y_top = plot.y + plot.height * (1.0 - t_hi);
        let y_bot = plot.y + plot.height * (1.0 - t_lo);
        let h = (y_bot - y_top).max(0.0);
        if h <= 0.1 {
            continue;
        }
        let rect = RectPx {
            x: plot.x,
            y: y_top,
            width: plot.width,
            height: h,
        };
        let brush = if let Some(hatch) = zone.hatch {
            PaintBrush::HatchPattern {
                kind: hatch,
                fg: zone.fill_color.with_alpha(zone.fill_alpha.max(40)),
                bg: Some(zone.fill_color.with_alpha(zone.fill_alpha / 2)),
                spacing_pt: 6.0,
                line_width_pt: 0.8,
            }
        } else {
            PaintBrush::Solid(zone.fill_color.with_alpha(zone.fill_alpha))
        };
        out.push(PaintCommand::FillRect { rect, brush });

        if let Some(bc) = zone.border_color {
            let st = StrokeStyle::dashed(0.8, vec![3.0, 2.0]);
            out.push(PaintCommand::StrokeLine {
                x1: plot.x,
                y1: y_top,
                x2: plot.x + plot.width,
                y2: y_top,
                stroke: st.clone(),
                color: bc,
                border_style: BorderLineStyle::Dash,
            });
            out.push(PaintCommand::StrokeLine {
                x1: plot.x,
                y1: y_bot,
                x2: plot.x + plot.width,
                y2: y_bot,
                stroke: st,
                color: bc,
                border_style: BorderLineStyle::Dash,
            });
        }

        if let Some(lbl) = &zone.label
            && !lbl.trim().is_empty()
            && h >= 11.0
        {
            let fs = 8.5;
            let tw = estimate_text_width(lbl, fs);
            out.push(PaintCommand::DrawText {
                x: (plot.x + plot.width - tw - 6.0).max(plot.x + 4.0),
                y: y_top + 10.5,
                text: lbl.clone(),
                font_family: font_family.to_string(),
                font_resource_id: None,
                font_size_px: fs,
                bold: false,
                italic: true,
                color: zone.fill_color.darken(0.35).with_alpha(230),
                width_px: tw,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            });
        }
    }
}

/// Emit Paint IR v2 commands for horizontal / vertical reference threshold lines and badges.
#[allow(clippy::too_many_arguments)]
pub fn emit_reference_lines_commands(
    lines: &[ReferenceLineSpec],
    plot: RectPx,
    primary_scale: &NiceTickResult,
    secondary_scale: Option<&NiceTickResult>,
    x_scale: Option<&NiceTickResult>,
    category_count: usize,
    font_family: &str,
    out: &mut Vec<PaintCommand>,
) {
    for line in lines {
        if !line.value.is_finite() {
            continue;
        }
        let stroke = StrokeStyle {
            width: line.stroke_width.max(0.6),
            dash_array: line.dash_array.clone(),
            dash_offset: 0.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        };

        match line.orientation {
            ReferenceLineOrientation::HorizontalPrimary
            | ReferenceLineOrientation::HorizontalSecondary => {
                let scale = if line.orientation == ReferenceLineOrientation::HorizontalSecondary {
                    secondary_scale.unwrap_or(primary_scale)
                } else {
                    primary_scale
                };
                let t = scale.value_to_norm_clamped(line.value);
                let y = plot.y + plot.height * (1.0 - t);
                out.push(PaintCommand::StrokeLine {
                    x1: plot.x,
                    y1: y,
                    x2: plot.x + plot.width,
                    y2: y,
                    stroke,
                    color: line.color,
                    border_style: if line.dash_array.is_empty() {
                        BorderLineStyle::Solid
                    } else {
                        BorderLineStyle::Dash
                    },
                });
                if let Some(lbl) = &line.label
                    && !lbl.trim().is_empty()
                {
                    let fs = 8.5;
                    let tw = estimate_text_width(lbl, fs);
                    let lx = match line.label_align {
                        ReferenceLabelAlign::Start => plot.x + 4.0,
                        ReferenceLabelAlign::Center => plot.x + (plot.width - tw) * 0.5,
                        ReferenceLabelAlign::End => {
                            (plot.x + plot.width - tw - 4.0).max(plot.x + 4.0)
                        }
                    };
                    let ly = (y - 3.5).max(plot.y + 9.0);
                    out.push(PaintCommand::DrawText {
                        x: lx,
                        y: ly,
                        text: lbl.clone(),
                        font_family: font_family.to_string(),
                        font_resource_id: None,
                        font_size_px: fs,
                        bold: true,
                        italic: false,
                        color: line.color,
                        width_px: tw,
                        ratio_percent: 100,
                        spacing_percent: 0,
                        decorations: Box::new(TextDecorations::default()),
                        source_id: None,
                        editor_only: false,
                    });
                }
            }
            ReferenceLineOrientation::VerticalCategoryIndex => {
                let n = category_count.max(1) as f64;
                let frac = ((line.value + 0.5) / n).clamp(0.0, 1.0);
                let x = plot.x + plot.width * frac;
                out.push(PaintCommand::StrokeLine {
                    x1: x,
                    y1: plot.y,
                    x2: x,
                    y2: plot.y + plot.height,
                    stroke,
                    color: line.color,
                    border_style: BorderLineStyle::Dash,
                });
                if let Some(lbl) = &line.label
                    && !lbl.trim().is_empty()
                {
                    let fs = 8.5;
                    let tw = estimate_text_width(lbl, fs);
                    let lx = (x + 4.0).min(plot.x + plot.width - tw - 2.0);
                    out.push(PaintCommand::DrawText {
                        x: lx.max(plot.x + 2.0),
                        y: plot.y + 11.0,
                        text: lbl.clone(),
                        font_family: font_family.to_string(),
                        font_resource_id: None,
                        font_size_px: fs,
                        bold: true,
                        italic: false,
                        color: line.color,
                        width_px: tw,
                        ratio_percent: 100,
                        spacing_percent: 0,
                        decorations: Box::new(TextDecorations::default()),
                        source_id: None,
                        editor_only: false,
                    });
                }
            }
            ReferenceLineOrientation::VerticalXValue => {
                let frac = x_scale.map_or(0.5, |xs| xs.value_to_norm_clamped(line.value));
                let x = plot.x + plot.width * frac;
                out.push(PaintCommand::StrokeLine {
                    x1: x,
                    y1: plot.y,
                    x2: x,
                    y2: plot.y + plot.height,
                    stroke,
                    color: line.color,
                    border_style: BorderLineStyle::Dash,
                });
                if let Some(lbl) = &line.label
                    && !lbl.trim().is_empty()
                {
                    let fs = 8.5;
                    let tw = estimate_text_width(lbl, fs);
                    out.push(PaintCommand::DrawText {
                        x: (x + 4.0)
                            .min(plot.x + plot.width - tw - 2.0)
                            .max(plot.x + 2.0),
                        y: plot.y + 11.0,
                        text: lbl.clone(),
                        font_family: font_family.to_string(),
                        font_resource_id: None,
                        font_size_px: fs,
                        bold: true,
                        italic: false,
                        color: line.color,
                        width_px: tw,
                        ratio_percent: 100,
                        spacing_percent: 0,
                        decorations: Box::new(TextDecorations::default()),
                        source_id: None,
                        editor_only: false,
                    });
                }
            }
        }
    }
}

// ============================================================================
// Combo Chart Specification & Multi-Layer Series Compositor
// ============================================================================

/// Visual geometry kind for a single series inside a [`ComboChartSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComboSeriesKind {
    #[default]
    ClusteredBar,
    StackedBar,
    Line,
    SmoothLine,
    Area,
    StackedArea,
    Scatter,
    Bubble,
}

impl ComboSeriesKind {
    pub const fn is_bar(self) -> bool {
        matches!(self, Self::ClusteredBar | Self::StackedBar)
    }

    pub const fn is_area(self) -> bool {
        matches!(self, Self::Area | Self::StackedArea)
    }

    pub const fn is_line(self) -> bool {
        matches!(self, Self::Line | Self::SmoothLine)
    }

    pub const fn is_xy(self) -> bool {
        matches!(self, Self::Scatter | Self::Bubble)
    }
}

/// Which vertical value axis a series binds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ComboAxisAssignment {
    #[default]
    Primary,
    Secondary,
}

/// One data series inside a publication [`ComboChartSpec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComboSeriesSpec {
    pub name: String,
    pub kind: ComboSeriesKind,
    pub axis: ComboAxisAssignment,
    pub values: Vec<Option<f64>>,
    /// Optional explicit X coordinates for Scatter / Bubble / numeric trendlines.
    pub x_values: Vec<Option<f64>>,
    /// Optional bubble magnitude values for [`ComboSeriesKind::Bubble`].
    pub bubble_sizes: Vec<Option<f64>>,
    pub color: Option<PaintColor>,
    pub stroke_width: f64,
    pub marker: MarkerSymbol,
    pub marker_radius_px: f64,
    /// Alpha (`0..=255`) for area fills and bubble fills.
    pub fill_alpha: u8,
    pub show_data_labels: bool,
    pub trendlines: Vec<RegressionOptions>,
    pub error_bars: Vec<ErrorBarProSpec>,
}

impl ComboSeriesSpec {
    pub fn clustered_bar(name: impl Into<String>, values: Vec<f64>) -> Self {
        Self {
            name: name.into(),
            kind: ComboSeriesKind::ClusteredBar,
            axis: ComboAxisAssignment::Primary,
            values: values.into_iter().map(Some).collect(),
            x_values: Vec::new(),
            bubble_sizes: Vec::new(),
            color: None,
            stroke_width: 1.0,
            marker: MarkerSymbol::None,
            marker_radius_px: 3.5,
            fill_alpha: 240,
            show_data_labels: false,
            trendlines: Vec::new(),
            error_bars: Vec::new(),
        }
    }

    pub fn line(name: impl Into<String>, values: Vec<f64>, axis: ComboAxisAssignment) -> Self {
        Self {
            name: name.into(),
            kind: ComboSeriesKind::Line,
            axis,
            values: values.into_iter().map(Some).collect(),
            x_values: Vec::new(),
            bubble_sizes: Vec::new(),
            color: None,
            stroke_width: 2.2,
            marker: MarkerSymbol::Circle,
            marker_radius_px: 3.8,
            fill_alpha: 255,
            show_data_labels: false,
            trendlines: Vec::new(),
            error_bars: Vec::new(),
        }
    }

    pub fn area(name: impl Into<String>, values: Vec<f64>, axis: ComboAxisAssignment) -> Self {
        Self {
            name: name.into(),
            kind: ComboSeriesKind::Area,
            axis,
            values: values.into_iter().map(Some).collect(),
            x_values: Vec::new(),
            bubble_sizes: Vec::new(),
            color: None,
            stroke_width: 1.6,
            marker: MarkerSymbol::None,
            marker_radius_px: 3.0,
            fill_alpha: 72,
            show_data_labels: false,
            trendlines: Vec::new(),
            error_bars: Vec::new(),
        }
    }

    pub fn scatter(name: impl Into<String>, x_values: Vec<f64>, y_values: Vec<f64>) -> Self {
        Self {
            name: name.into(),
            kind: ComboSeriesKind::Scatter,
            axis: ComboAxisAssignment::Primary,
            values: y_values.into_iter().map(Some).collect(),
            x_values: x_values.into_iter().map(Some).collect(),
            bubble_sizes: Vec::new(),
            color: None,
            stroke_width: 1.2,
            marker: MarkerSymbol::Circle,
            marker_radius_px: 4.5,
            fill_alpha: 215,
            show_data_labels: false,
            trendlines: Vec::new(),
            error_bars: Vec::new(),
        }
    }
}

/// Dedicated Pie / Donut specification rendered with two-column outside callout leader lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PieProSpec {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub labels: Vec<String>,
    pub values: Vec<f64>,
    pub colors: Vec<PaintColor>,
    /// Inner hole fraction (`0.0` = full Pie, `0.45..=0.72` = Donut).
    pub hole_ratio: f64,
    /// Center KPI headline text drawn inside the donut hole (optional).
    pub center_label: Option<String>,
    /// Start angle in degrees (`0.0` = 12 o'clock top, clockwise).
    pub start_angle_deg: f64,
    /// Optional per-slice radial explosion in CSS pixels.
    pub explosions_px: Vec<f64>,
    pub show_percent: bool,
    pub show_legend: bool,
}

impl Default for PieProSpec {
    fn default() -> Self {
        Self {
            title: None,
            subtitle: None,
            labels: Vec::new(),
            values: Vec::new(),
            colors: Vec::new(),
            hole_ratio: 0.0,
            center_label: None,
            start_angle_deg: 0.0,
            explosions_px: Vec::new(),
            show_percent: true,
            show_legend: false,
        }
    }
}

/// Complete publication-grade Combo Chart specification supporting dual axes, mixed series
/// geometries, statistical trendlines, error bars with confidence ribbons, reference lines,
/// and shaded target zones.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComboChartSpec {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub categories: Vec<String>,
    pub x_axis_title: Option<String>,
    pub primary_y_title: Option<String>,
    pub secondary_y_title: Option<String>,
    pub primary_y_format: NumberFormatStyle,
    pub secondary_y_format: NumberFormatStyle,
    pub x_value_format: NumberFormatStyle,
    pub primary_scale_mode: AxisScaleMode,
    pub secondary_scale_mode: AxisScaleMode,
    pub dual_axis_sync: DualAxisSyncConfig,
    pub series: Vec<ComboSeriesSpec>,
    pub reference_lines: Vec<ReferenceLineSpec>,
    pub target_zones: Vec<TargetZoneSpec>,
    pub show_legend: bool,
    pub legend_pos: LegendPos,
    pub show_gridlines: bool,
    pub show_minor_gridlines: bool,
    /// Bar cluster gap ratio (`0.1..=0.65`, default `0.28`).
    pub bar_cluster_gap_ratio: f64,
    /// Bar corner radius in CSS pixels (`0.0` = sharp rectangle, `2.0..=4.0` = subtle publication rounding).
    pub bar_corner_radius_px: f64,
}

impl Default for ComboChartSpec {
    fn default() -> Self {
        Self {
            title: None,
            subtitle: None,
            categories: Vec::new(),
            x_axis_title: None,
            primary_y_title: None,
            secondary_y_title: None,
            primary_y_format: NumberFormatStyle::General,
            secondary_y_format: NumberFormatStyle::General,
            x_value_format: NumberFormatStyle::General,
            primary_scale_mode: AxisScaleMode::Linear,
            secondary_scale_mode: AxisScaleMode::Linear,
            dual_axis_sync: DualAxisSyncConfig::default(),
            series: Vec::new(),
            reference_lines: Vec::new(),
            target_zones: Vec::new(),
            show_legend: true,
            legend_pos: LegendPos::Top,
            show_gridlines: true,
            show_minor_gridlines: false,
            bar_cluster_gap_ratio: 0.28,
            bar_corner_radius_px: 2.0,
        }
    }
}

impl ComboChartSpec {
    /// True if any series binds to the secondary Y axis.
    pub fn has_secondary_axis(&self) -> bool {
        self.series
            .iter()
            .any(|s| s.axis == ComboAxisAssignment::Secondary)
    }

    /// True if all series are numeric XY (`Scatter` / `Bubble`) with explicit `x_values`.
    pub fn is_numeric_xy(&self) -> bool {
        !self.series.is_empty() && self.series.iter().all(|s| s.kind.is_xy())
    }

    /// Infer total number of category slots across categories and series values.
    pub fn category_count(&self) -> usize {
        let max_ser = self
            .series
            .iter()
            .map(|s| s.values.len())
            .max()
            .unwrap_or(0);
        self.categories.len().max(max_ser).max(1)
    }

    /// Compute `(min, max)` data envelope for a given axis assignment, factoring in
    /// stacked sums, error bars, reference lines, and target zones.
    pub fn compute_axis_domain(&self, axis: ComboAxisAssignment) -> (f64, f64) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut push = |v: f64| {
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        };

        let cat_n = self.category_count();
        let mut stack_bar_pos = vec![0.0_f64; cat_n];
        let mut stack_bar_neg = vec![0.0_f64; cat_n];
        let mut stack_area_pos = vec![0.0_f64; cat_n];
        let mut stack_area_neg = vec![0.0_f64; cat_n];

        for ser in &self.series {
            if ser.axis != axis {
                continue;
            }
            match ser.kind {
                ComboSeriesKind::StackedBar => {
                    for (i, v) in ser.values.iter().enumerate() {
                        if let Some(val) = v.filter(|x| x.is_finite())
                            && i < cat_n
                        {
                            if val >= 0.0 {
                                stack_bar_pos[i] += val;
                                push(stack_bar_pos[i]);
                            } else {
                                stack_bar_neg[i] += val;
                                push(stack_bar_neg[i]);
                            }
                        }
                    }
                }
                ComboSeriesKind::StackedArea => {
                    for (i, v) in ser.values.iter().enumerate() {
                        if let Some(val) = v.filter(|x| x.is_finite())
                            && i < cat_n
                        {
                            if val >= 0.0 {
                                stack_area_pos[i] += val;
                                push(stack_area_pos[i]);
                            } else {
                                stack_area_neg[i] += val;
                                push(stack_area_neg[i]);
                            }
                        }
                    }
                }
                _ => {
                    for v in &ser.values {
                        if let Some(val) = v.filter(|x| x.is_finite()) {
                            push(val);
                        }
                    }
                }
            }

            // Include vertical error bar envelopes so caps are never clipped by the plot ceiling.
            for eb_spec in &ser.error_bars {
                if eb_spec.direction == ErrorBarDirection::Vertical {
                    let resolved = compute_error_bars_pro(eb_spec, &ser.values);
                    for eb in resolved.into_iter().flatten() {
                        push(eb.lower_value);
                        push(eb.upper_value);
                    }
                }
            }
        }

        // Include horizontal reference lines and target zones bound to this axis.
        for r in &self.reference_lines {
            let matches = (axis == ComboAxisAssignment::Primary
                && r.orientation == ReferenceLineOrientation::HorizontalPrimary)
                || (axis == ComboAxisAssignment::Secondary
                    && r.orientation == ReferenceLineOrientation::HorizontalSecondary);
            if matches {
                push(r.value);
            }
        }
        for z in &self.target_zones {
            let matches = (axis == ComboAxisAssignment::Secondary) == z.use_secondary_axis;
            if matches {
                push(z.min_value);
                push(z.max_value);
            }
        }

        if !lo.is_finite() || !hi.is_finite() {
            (0.0, 1.0)
        } else {
            (lo, hi)
        }
    }

    /// Compute numeric X domain for Scatter / Bubble charts.
    pub fn compute_x_domain(&self) -> (f64, f64) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for ser in &self.series {
            for (idx, opt_x) in ser.x_values.iter().enumerate() {
                let x = opt_x.unwrap_or((idx + 1) as f64);
                if x.is_finite() {
                    lo = lo.min(x);
                    hi = hi.max(x);
                }
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            (0.0, self.category_count() as f64)
        } else {
            (lo, hi)
        }
    }
}

/// Output produced by compositing all combo series layers, error bars, trendlines, and labels.
#[derive(Debug, Clone)]
pub struct ComboCompositeOutput {
    pub area_commands: Vec<PaintCommand>,
    pub bar_commands: Vec<PaintCommand>,
    pub ribbon_commands: Vec<PaintCommand>,
    pub line_and_marker_commands: Vec<PaintCommand>,
    pub error_bar_commands: Vec<PaintCommand>,
    pub trendline_commands: Vec<PaintCommand>,
    pub obstacles: Vec<ObstacleRect>,
    pub label_candidates: Vec<LabelCandidate>,
    pub fitted_trendlines: Vec<RegressionResult>,
    pub resolved_error_bars: Vec<Vec<Option<ResolvedErrorBar>>>,
    pub error_bar_geometries: Vec<ErrorBarGeometry>,
}

/// Build a smooth Catmull-Rom cubic Bezier [`VectorPath`] passing through all `pts`.
pub fn build_smooth_bezier_path(pts: &[(f64, f64)]) -> VectorPath {
    let mut path = VectorPath::with_capacity(pts.len() + 2);
    if pts.is_empty() {
        return path;
    }
    path.move_to(pts[0].0, pts[0].1);
    if pts.len() == 1 {
        return path;
    }
    if pts.len() == 2 {
        path.line_to(pts[1].0, pts[1].1);
        return path;
    }

    for i in 0..(pts.len() - 1) {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < pts.len() {
            pts[i + 2]
        } else {
            pts[pts.len() - 1]
        };

        // Centripetal-damped Catmull-Rom tangent handles (1/6 tension).
        let c1x = p1.0 + (p2.0 - p0.0) / 6.0;
        let c1y = p1.1 + (p2.1 - p0.1) / 6.0;
        let c2x = p2.0 - (p3.0 - p1.0) / 6.0;
        let c2y = p2.1 - (p3.1 - p1.1) / 6.0;
        path.cubic_to(c1x, c1y, c2x, c2y, p2.0, p2.1);
    }
    path
}

/// Emit a vector point marker glyph (`Circle`, `Square`, `Diamond`, `Triangle`, `Plus`, `X`, `Star`, `Dash`, `Dot`).
pub fn emit_marker_command(
    symbol: MarkerSymbol,
    cx: f64,
    cy: f64,
    radius: f64,
    fill: PaintColor,
    stroke_color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if !cx.is_finite() || !cy.is_finite() || radius <= 0.0 || symbol == MarkerSymbol::None {
        return;
    }
    let r = radius.clamp(1.5, 18.0);
    let border = StrokeStyle::solid(1.0);
    match symbol {
        MarkerSymbol::Auto | MarkerSymbol::Circle | MarkerSymbol::Picture => {
            out.push(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: Some(PaintBrush::Solid(fill)),
                stroke: Some((border, stroke_color)),
            });
        }
        MarkerSymbol::Dot => {
            out.push(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: (r * 0.55).max(1.2),
                ry: (r * 0.55).max(1.2),
                fill: Some(PaintBrush::Solid(fill)),
                stroke: None,
            });
        }
        MarkerSymbol::Square => {
            let rect = RectPx {
                x: cx - r,
                y: cy - r,
                width: r * 2.0,
                height: r * 2.0,
            };
            out.push(PaintCommand::FillRect {
                rect,
                brush: PaintBrush::Solid(fill),
            });
            out.push(PaintCommand::StrokeRect {
                rect,
                stroke: border,
                color: stroke_color,
            });
        }
        MarkerSymbol::Diamond => {
            let mut p = VectorPath::with_capacity(5);
            p.move_to(cx, cy - r * 1.15)
                .line_to(cx + r * 1.15, cy)
                .line_to(cx, cy + r * 1.15)
                .line_to(cx - r * 1.15, cy)
                .close();
            out.push(PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(fill),
            });
            out.push(PaintCommand::StrokePath {
                path: p,
                stroke: border,
                color: stroke_color,
            });
        }
        MarkerSymbol::Triangle => {
            let mut p = VectorPath::with_capacity(4);
            p.move_to(cx, cy - r * 1.15)
                .line_to(cx + r * 1.05, cy + r * 0.9)
                .line_to(cx - r * 1.05, cy + r * 0.9)
                .close();
            out.push(PaintCommand::FillPath {
                path: p.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(fill),
            });
            out.push(PaintCommand::StrokePath {
                path: p,
                stroke: border,
                color: stroke_color,
            });
        }
        MarkerSymbol::Plus => {
            let st = StrokeStyle::solid(1.6);
            out.push(PaintCommand::StrokeLine {
                x1: cx - r,
                y1: cy,
                x2: cx + r,
                y2: cy,
                stroke: st.clone(),
                color: fill,
                border_style: BorderLineStyle::Solid,
            });
            out.push(PaintCommand::StrokeLine {
                x1: cx,
                y1: cy - r,
                x2: cx,
                y2: cy + r,
                stroke: st,
                color: fill,
                border_style: BorderLineStyle::Solid,
            });
        }
        MarkerSymbol::X => {
            let st = StrokeStyle::solid(1.6);
            let d = r * 0.85;
            out.push(PaintCommand::StrokeLine {
                x1: cx - d,
                y1: cy - d,
                x2: cx + d,
                y2: cy + d,
                stroke: st.clone(),
                color: fill,
                border_style: BorderLineStyle::Solid,
            });
            out.push(PaintCommand::StrokeLine {
                x1: cx - d,
                y1: cy + d,
                x2: cx + d,
                y2: cy - d,
                stroke: st,
                color: fill,
                border_style: BorderLineStyle::Solid,
            });
        }
        MarkerSymbol::Dash => {
            out.push(PaintCommand::StrokeLine {
                x1: cx - r * 1.1,
                y1: cy,
                x2: cx + r * 1.1,
                y2: cy,
                stroke: StrokeStyle::solid(2.0),
                color: fill,
                border_style: BorderLineStyle::Solid,
            });
        }
        MarkerSymbol::Star => {
            let mut p = VectorPath::with_capacity(11);
            for k in 0..10 {
                let rad = if k % 2 == 0 { r * 1.2 } else { r * 0.5 };
                let ang = -std::f64::consts::FRAC_PI_2 + (k as f64) * TAU / 10.0;
                let px = cx + rad * ang.cos();
                let py = cy + rad * ang.sin();
                if k == 0 {
                    p.move_to(px, py);
                } else {
                    p.line_to(px, py);
                }
            }
            p.close();
            out.push(PaintCommand::FillPath {
                path: p,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(fill),
            });
        }
        MarkerSymbol::None => {}
    }
}

/// Composite every series in a [`ComboChartSpec`] (areas, clustered/stacked bars, lines,
/// smooth curves, scatter/bubbles, error bars + confidence ribbons, and regression trendlines)
/// while collecting obstacle boxes and collision-free label candidates.
#[allow(clippy::too_many_arguments)]
pub fn composite_combo_series(
    spec: &ComboChartSpec,
    plot: RectPx,
    primary_scale: &NiceTickResult,
    secondary_scale: Option<&NiceTickResult>,
    x_scale: Option<&NiceTickResult>,
    palette: &[PaintColor],
    label_font_size_px: f64,
    label_text_color: PaintColor,
) -> ComboCompositeOutput {
    let mut area_commands = Vec::new();
    let mut bar_commands = Vec::new();
    let mut ribbon_commands = Vec::new();
    let mut line_and_marker_commands = Vec::new();
    let mut error_bar_commands = Vec::new();
    let mut trendline_commands = Vec::new();
    let mut obstacles = Vec::new();
    let mut label_candidates = Vec::new();
    let mut fitted_trendlines = Vec::new();
    let mut resolved_error_bars = Vec::new();
    let mut error_bar_geometries = Vec::new();

    let cat_count = spec.category_count();
    let cat_width = plot.width / (cat_count as f64);
    let is_xy = spec.is_numeric_xy();

    let resolve_color = |s_idx: usize, ser: &ComboSeriesSpec| -> PaintColor {
        if let Some(c) = ser.color {
            c
        } else if !palette.is_empty() {
            palette[s_idx % palette.len()]
        } else {
            PaintColor::rgb(68, 114, 196)
        }
    };

    let scale_for = |axis: ComboAxisAssignment| -> &NiceTickResult {
        match axis {
            ComboAxisAssignment::Primary => primary_scale,
            ComboAxisAssignment::Secondary => secondary_scale.unwrap_or(primary_scale),
        }
    };

    let format_for = |axis: ComboAxisAssignment| -> &NumberFormatStyle {
        match axis {
            ComboAxisAssignment::Primary => &spec.primary_y_format,
            ComboAxisAssignment::Secondary => &spec.secondary_y_format,
        }
    };

    let y_of = |scale: &NiceTickResult, val: f64| -> f64 {
        plot.y + plot.height * (1.0 - scale.value_to_norm_clamped(val))
    };

    let mut next_label_id = 0usize;

    // Count clustered bar series for slot partitioning.
    let clustered_bar_indices: Vec<usize> = spec
        .series
        .iter()
        .enumerate()
        .filter(|(_, s)| s.kind == ComboSeriesKind::ClusteredBar)
        .map(|(i, _)| i)
        .collect();
    let num_clustered = clustered_bar_indices.len().max(1);
    let has_stacked_bar = spec
        .series
        .iter()
        .any(|s| s.kind == ComboSeriesKind::StackedBar);
    let total_bar_slots = clustered_bar_indices.len() + usize::from(has_stacked_bar);

    let cluster_gap = spec.bar_cluster_gap_ratio.clamp(0.08, 0.70);
    let group_width = cat_width * (1.0 - cluster_gap);
    let slot_width = if total_bar_slots > 0 {
        (group_width / (total_bar_slots as f64)).max(3.0)
    } else {
        (group_width / (num_clustered as f64)).max(3.0)
    };
    let inner_bar_pad = (slot_width * 0.08).min(2.0);

    // Running stacks for StackedBar and StackedArea (tracked per axis).
    let mut bar_stack_pos_p = vec![0.0_f64; cat_count];
    let mut bar_stack_neg_p = vec![0.0_f64; cat_count];
    let mut bar_stack_pos_s = vec![0.0_f64; cat_count];
    let mut bar_stack_neg_s = vec![0.0_f64; cat_count];
    let mut area_stack_pos_p = vec![0.0_f64; cat_count];
    let mut area_stack_pos_s = vec![0.0_f64; cat_count];

    // Precompute max bubble size for area-proportional bubble scaling.
    let max_bubble = spec
        .series
        .iter()
        .filter(|s| s.kind == ComboSeriesKind::Bubble)
        .flat_map(|s| s.bubble_sizes.iter())
        .filter_map(|v| v.filter(|x| x.is_finite() && *x > 0.0))
        .fold(1.0_f64, f64::max);

    for (s_idx, ser) in spec.series.iter().enumerate() {
        let color = resolve_color(s_idx, ser);
        let scale = scale_for(ser.axis);
        let num_fmt = format_for(ser.axis);
        let zero_y = y_of(scale, 0.0);

        // Compute per-point X pixel coordinates for this series.
        let mut point_xs: Vec<f64> = Vec::with_capacity(ser.values.len());
        let mut point_ys: Vec<f64> = Vec::with_capacity(ser.values.len());
        let mut regression_xy: Vec<(f64, f64)> = Vec::with_capacity(ser.values.len());

        match ser.kind {
            ComboSeriesKind::ClusteredBar => {
                let cluster_pos = clustered_bar_indices
                    .iter()
                    .position(|&idx| idx == s_idx)
                    .unwrap_or(0);
                let bar_w = (slot_width - inner_bar_pad * 2.0).max(2.0);
                let corner_r = spec.bar_corner_radius_px.clamp(0.0, bar_w * 0.4);

                for (i, opt_v) in ser.values.iter().enumerate().take(cat_count) {
                    let group_x = plot.x + (i as f64) * cat_width + (cat_width - group_width) * 0.5;
                    let bx = group_x + (cluster_pos as f64) * slot_width + inner_bar_pad;
                    let cx = bx + bar_w * 0.5;
                    point_xs.push(cx);

                    let Some(val) = opt_v.filter(|v| v.is_finite()) else {
                        point_ys.push(zero_y);
                        continue;
                    };
                    let val_y = y_of(scale, val);
                    point_ys.push(val_y);
                    regression_xy.push(((i + 1) as f64, val));

                    let top = val_y.min(zero_y);
                    let h = (val_y - zero_y).abs();
                    if h > 0.25 {
                        let rect = RectPx {
                            x: bx,
                            y: top,
                            width: bar_w,
                            height: h,
                        };
                        if corner_r > 0.5 && h > corner_r * 2.0 {
                            let path = VectorPath::from_rounded_rect(
                                rect.x,
                                rect.y,
                                rect.width,
                                rect.height,
                                corner_r,
                                corner_r,
                            );
                            bar_commands.push(PaintCommand::FillPath {
                                path,
                                fill_rule: FillRule::NonZero,
                                brush: PaintBrush::Solid(color.with_alpha(ser.fill_alpha)),
                            });
                        } else {
                            bar_commands.push(PaintCommand::FillRect {
                                rect,
                                brush: PaintBrush::Solid(color.with_alpha(ser.fill_alpha)),
                            });
                        }
                        let bar_box = LabelBox::from_rect_px(rect);
                        obstacles.push(ObstacleRect::for_point(bar_box, 1.4, s_idx, i));

                        if ser.show_data_labels {
                            let anchor_kind = if val >= 0.0 {
                                LabelAnchorKind::BarTop
                            } else {
                                LabelAnchorKind::BarBottom
                            };
                            let mut cand = LabelCandidate::measured(
                                next_label_id,
                                s_idx,
                                i,
                                format_number_pro(val, num_fmt),
                                cx,
                                val_y,
                                anchor_kind,
                                label_text_color,
                                label_font_size_px,
                                false,
                            );
                            cand.host_rect = Some(bar_box);
                            cand.priority = 1.2 + (val.abs() / (scale.max - scale.min).max(1.0));
                            label_candidates.push(cand);
                            next_label_id += 1;
                        }
                    }
                }
            }

            ComboSeriesKind::StackedBar => {
                let stack_slot = clustered_bar_indices.len();
                let bar_w = (slot_width - inner_bar_pad * 2.0).max(2.0);
                let (pos_acc, neg_acc) = match ser.axis {
                    ComboAxisAssignment::Primary => (&mut bar_stack_pos_p, &mut bar_stack_neg_p),
                    ComboAxisAssignment::Secondary => (&mut bar_stack_pos_s, &mut bar_stack_neg_s),
                };

                for (i, opt_v) in ser.values.iter().enumerate().take(cat_count) {
                    let group_x = plot.x + (i as f64) * cat_width + (cat_width - group_width) * 0.5;
                    let bx = group_x + (stack_slot as f64) * slot_width + inner_bar_pad;
                    let cx = bx + bar_w * 0.5;
                    point_xs.push(cx);

                    let Some(val) = opt_v.filter(|v| v.is_finite()) else {
                        point_ys.push(zero_y);
                        continue;
                    };
                    let (base_v, top_v) = if val >= 0.0 {
                        let b = pos_acc[i];
                        pos_acc[i] += val;
                        (b, pos_acc[i])
                    } else {
                        let b = neg_acc[i];
                        neg_acc[i] += val;
                        (b, neg_acc[i])
                    };
                    let y0 = y_of(scale, base_v);
                    let y1 = y_of(scale, top_v);
                    point_ys.push(y1);
                    regression_xy.push(((i + 1) as f64, top_v));

                    let top = y0.min(y1);
                    let h = (y1 - y0).abs();
                    if h > 0.25 {
                        let rect = RectPx {
                            x: bx,
                            y: top,
                            width: bar_w,
                            height: h,
                        };
                        bar_commands.push(PaintCommand::FillRect {
                            rect,
                            brush: PaintBrush::Solid(color.with_alpha(ser.fill_alpha)),
                        });
                        let bar_box = LabelBox::from_rect_px(rect);
                        obstacles.push(ObstacleRect::for_point(bar_box, 1.3, s_idx, i));

                        if ser.show_data_labels {
                            let mut cand = LabelCandidate::measured(
                                next_label_id,
                                s_idx,
                                i,
                                format_number_pro(val, num_fmt),
                                cx,
                                top + h * 0.5,
                                LabelAnchorKind::BarInside,
                                PaintColor::WHITE,
                                label_font_size_px,
                                false,
                            );
                            cand.host_rect = Some(bar_box);
                            label_candidates.push(cand);
                            next_label_id += 1;
                        }
                    }
                }
            }

            ComboSeriesKind::Area | ComboSeriesKind::StackedArea => {
                let is_stacked = ser.kind == ComboSeriesKind::StackedArea;
                let acc = match ser.axis {
                    ComboAxisAssignment::Primary => &mut area_stack_pos_p,
                    ComboAxisAssignment::Secondary => &mut area_stack_pos_s,
                };
                let mut upper_pts: Vec<(f64, f64)> = Vec::new();
                let mut lower_pts: Vec<(f64, f64)> = Vec::new();

                for (i, opt_v) in ser.values.iter().enumerate().take(cat_count) {
                    let cx = plot.x + (i as f64 + 0.5) * cat_width;
                    point_xs.push(cx);
                    let Some(val) = opt_v.filter(|v| v.is_finite()) else {
                        point_ys.push(zero_y);
                        continue;
                    };
                    let (base_v, top_v) = if is_stacked {
                        let b = acc[i];
                        acc[i] += val.max(0.0);
                        (b, acc[i])
                    } else {
                        (0.0, val)
                    };
                    let y_top = y_of(scale, top_v);
                    let y_bot = y_of(scale, base_v);
                    point_ys.push(y_top);
                    upper_pts.push((cx, y_top));
                    lower_pts.push((cx, y_bot));
                    regression_xy.push(((i + 1) as f64, top_v));

                    if ser.show_data_labels {
                        let cand = LabelCandidate::measured(
                            next_label_id,
                            s_idx,
                            i,
                            format_number_pro(val, num_fmt),
                            cx,
                            y_top,
                            LabelAnchorKind::LinePoint,
                            label_text_color,
                            label_font_size_px,
                            false,
                        );
                        label_candidates.push(cand);
                        next_label_id += 1;
                    }
                }

                if upper_pts.len() >= 2 {
                    let mut poly = VectorPath::with_capacity(upper_pts.len() + lower_pts.len() + 2);
                    poly.move_to(upper_pts[0].0, upper_pts[0].1);
                    for &(x, y) in &upper_pts[1..] {
                        poly.line_to(x, y);
                    }
                    for &(x, y) in lower_pts.iter().rev() {
                        poly.line_to(x, y);
                    }
                    poly.close();
                    area_commands.push(PaintCommand::FillPath {
                        path: poly,
                        fill_rule: FillRule::NonZero,
                        brush: PaintBrush::Solid(color.with_alpha(ser.fill_alpha.min(180))),
                    });

                    let mut line_path = VectorPath::with_capacity(upper_pts.len());
                    line_path.move_to(upper_pts[0].0, upper_pts[0].1);
                    for &(x, y) in &upper_pts[1..] {
                        line_path.line_to(x, y);
                    }
                    area_commands.push(PaintCommand::StrokePath {
                        path: line_path,
                        stroke: StrokeStyle {
                            width: ser.stroke_width.max(1.0),
                            cap: LineCap::Round,
                            join: LineJoin::Round,
                            ..StrokeStyle::solid(ser.stroke_width.max(1.0))
                        },
                        color,
                    });
                }
            }

            ComboSeriesKind::Line | ComboSeriesKind::SmoothLine => {
                let mut segments: Vec<Vec<(f64, f64)>> = Vec::new();
                let mut current: Vec<(f64, f64)> = Vec::new();

                for (i, opt_v) in ser.values.iter().enumerate().take(cat_count) {
                    let cx = plot.x + (i as f64 + 0.5) * cat_width;
                    point_xs.push(cx);
                    let Some(val) = opt_v.filter(|v| v.is_finite()) else {
                        point_ys.push(zero_y);
                        if !current.is_empty() {
                            segments.push(std::mem::take(&mut current));
                        }
                        continue;
                    };
                    let py = y_of(scale, val);
                    point_ys.push(py);
                    current.push((cx, py));
                    regression_xy.push(((i + 1) as f64, val));

                    if ser.marker != MarkerSymbol::None {
                        obstacles.push(ObstacleRect::for_point(
                            LabelBox::from_center(
                                cx,
                                py,
                                ser.marker_radius_px * 2.2,
                                ser.marker_radius_px * 2.2,
                            ),
                            0.8,
                            s_idx,
                            i,
                        ));
                    }

                    if ser.show_data_labels {
                        let cand = LabelCandidate::measured(
                            next_label_id,
                            s_idx,
                            i,
                            format_number_pro(val, num_fmt),
                            cx,
                            py,
                            LabelAnchorKind::LinePoint,
                            color.darken(0.25),
                            label_font_size_px,
                            true,
                        );
                        label_candidates.push(cand);
                        next_label_id += 1;
                    }
                }
                if !current.is_empty() {
                    segments.push(current);
                }

                let line_stroke = StrokeStyle {
                    width: ser.stroke_width.max(1.0),
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(ser.stroke_width.max(1.0))
                };

                for seg in &segments {
                    if seg.len() >= 2 {
                        let path = if ser.kind == ComboSeriesKind::SmoothLine {
                            build_smooth_bezier_path(seg)
                        } else {
                            let mut p = VectorPath::with_capacity(seg.len());
                            p.move_to(seg[0].0, seg[0].1);
                            for &(x, y) in &seg[1..] {
                                p.line_to(x, y);
                            }
                            p
                        };
                        line_and_marker_commands.push(PaintCommand::StrokePath {
                            path,
                            stroke: line_stroke.clone(),
                            color,
                        });
                    }
                    if ser.marker != MarkerSymbol::None {
                        for &(mx, my) in seg {
                            emit_marker_command(
                                ser.marker,
                                mx,
                                my,
                                ser.marker_radius_px,
                                color,
                                PaintColor::WHITE,
                                &mut line_and_marker_commands,
                            );
                        }
                    }
                }
            }

            ComboSeriesKind::Scatter | ComboSeriesKind::Bubble => {
                let is_bubble = ser.kind == ComboSeriesKind::Bubble;
                for (i, opt_v) in ser.values.iter().enumerate() {
                    let x_val = ser
                        .x_values
                        .get(i)
                        .and_then(|v| *v)
                        .unwrap_or((i + 1) as f64);
                    let cx = if let Some(xs) = x_scale {
                        plot.x + plot.width * xs.value_to_norm_clamped(x_val)
                    } else {
                        plot.x + (i as f64 + 0.5) * cat_width
                    };
                    point_xs.push(cx);

                    let Some(y_val) = opt_v.filter(|v| v.is_finite()) else {
                        point_ys.push(zero_y);
                        continue;
                    };
                    if !x_val.is_finite() {
                        point_ys.push(zero_y);
                        continue;
                    }
                    let py = y_of(scale, y_val);
                    point_ys.push(py);
                    regression_xy.push((x_val, y_val));

                    let radius = if is_bubble {
                        let sz = ser
                            .bubble_sizes
                            .get(i)
                            .and_then(|v| *v)
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(1.0);
                        let max_r = (plot.width.min(plot.height) * 0.11).clamp(8.0, 26.0);
                        ((sz / max_bubble).sqrt() * max_r).clamp(3.5, max_r)
                    } else {
                        ser.marker_radius_px.max(3.0)
                    };

                    if is_bubble {
                        line_and_marker_commands.push(PaintCommand::DrawEllipse {
                            cx,
                            cy: py,
                            rx: radius,
                            ry: radius,
                            fill: Some(PaintBrush::Solid(
                                color.with_alpha(ser.fill_alpha.min(185)),
                            )),
                            stroke: Some((StrokeStyle::solid(1.2), color.darken(0.2))),
                        });
                    } else {
                        let sym = if ser.marker == MarkerSymbol::None {
                            MarkerSymbol::Circle
                        } else {
                            ser.marker
                        };
                        emit_marker_command(
                            sym,
                            cx,
                            py,
                            radius,
                            color.with_alpha(ser.fill_alpha),
                            PaintColor::WHITE,
                            &mut line_and_marker_commands,
                        );
                    }

                    obstacles.push(ObstacleRect::for_point(
                        LabelBox::from_center(cx, py, radius * 2.1, radius * 2.1),
                        1.1,
                        s_idx,
                        i,
                    ));

                    if ser.show_data_labels {
                        let kind = if is_bubble {
                            LabelAnchorKind::BubblePoint {
                                radius_px_tenths: (radius * 10.0).round() as u32,
                            }
                        } else {
                            LabelAnchorKind::ScatterPoint
                        };
                        let cand = LabelCandidate::measured(
                            next_label_id,
                            s_idx,
                            i,
                            format_number_pro(y_val, num_fmt),
                            cx,
                            py,
                            kind,
                            label_text_color,
                            label_font_size_px,
                            false,
                        );
                        label_candidates.push(cand);
                        next_label_id += 1;
                    }
                }
            }
        }

        // Error bars & confidence ribbon bands for this series.
        for eb_spec in &ser.error_bars {
            let resolved = match eb_spec.direction {
                ErrorBarDirection::Vertical => compute_error_bars_pro(eb_spec, &ser.values),
                ErrorBarDirection::Horizontal => {
                    if !ser.x_values.is_empty() {
                        compute_error_bars_pro(eb_spec, &ser.x_values)
                    } else {
                        compute_error_bars_pro(eb_spec, &ser.values)
                    }
                }
            };

            if eb_spec.show_ribbon_band && eb_spec.direction == ErrorBarDirection::Vertical {
                let mut upper_pts = Vec::new();
                let mut lower_pts = Vec::new();
                for (i, eb_opt) in resolved.iter().enumerate() {
                    if let (Some(eb), Some(&cx)) = (eb_opt, point_xs.get(i)) {
                        upper_pts.push((cx, y_of(scale, eb.upper_value)));
                        lower_pts.push((cx, y_of(scale, eb.lower_value)));
                    }
                }
                emit_confidence_ribbon_commands(
                    &upper_pts,
                    &lower_pts,
                    color,
                    eb_spec.ribbon_alpha,
                    None,
                    &mut ribbon_commands,
                );
            }

            let geoms = match eb_spec.direction {
                ErrorBarDirection::Vertical => {
                    build_vertical_error_bar_geometries(&resolved, &point_xs, plot, scale, eb_spec)
                }
                ErrorBarDirection::Horizontal => {
                    if let Some(xs) = x_scale {
                        build_horizontal_error_bar_geometries(
                            &resolved, &point_ys, plot, xs, eb_spec,
                        )
                    } else {
                        Vec::new()
                    }
                }
            };
            emit_error_bars_commands(&geoms, &eb_spec.style, &mut error_bar_commands);
            error_bar_geometries.extend(geoms);
            resolved_error_bars.push(resolved);
        }

        // Statistical Regression Trendlines + CI bands for this series.
        for tr_opts in &ser.trendlines {
            let Some(reg) = fit_regression(&regression_xy, tr_opts) else {
                continue;
            };
            let tr_color = tr_opts.color.unwrap_or_else(|| color.darken(0.28));

            // Map data-space X -> pixel X (either numeric XY scale or 1-based category index).
            let map_x = |x_val: f64| -> f64 {
                if is_xy {
                    if let Some(xs) = x_scale {
                        plot.x + plot.width * xs.value_to_norm_clamped(x_val)
                    } else {
                        plot.x
                    }
                } else {
                    // 1-based category coordinate: category i sits at x = i + 1 -> plot.x + (i + 0.5) * cat_width
                    let px = plot.x + (x_val - 0.5) * cat_width;
                    px.clamp(plot.x, plot.x + plot.width)
                }
            };

            // Emit optional Student-t confidence ribbon band behind trendline.
            if reg.confidence_band.len() >= 2 {
                let upper: Vec<(f64, f64)> = reg
                    .confidence_band
                    .iter()
                    .map(|pt| (map_x(pt.x), y_of(scale, pt.upper_ci)))
                    .collect();
                let lower: Vec<(f64, f64)> = reg
                    .confidence_band
                    .iter()
                    .map(|pt| (map_x(pt.x), y_of(scale, pt.lower_ci)))
                    .collect();
                emit_confidence_ribbon_commands(
                    &upper,
                    &lower,
                    tr_color,
                    34,
                    Some((0.7, tr_color.with_alpha(120))),
                    &mut ribbon_commands,
                );
            }

            // Emit in-range trendline curve (dashed publication stroke).
            if reg.curve_points.len() >= 2 {
                let mut path = VectorPath::with_capacity(reg.curve_points.len());
                for (k, &(x, y)) in reg.curve_points.iter().enumerate() {
                    let px = map_x(x);
                    let py = y_of(scale, y);
                    if k == 0 {
                        path.move_to(px, py);
                    } else {
                        path.line_to(px, py);
                    }
                }
                trendline_commands.push(PaintCommand::StrokePath {
                    path,
                    stroke: StrokeStyle {
                        width: 1.8,
                        dash_array: vec![6.0, 3.0],
                        dash_offset: 0.0,
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        miter_limit: 4.0,
                    },
                    color: tr_color,
                });
            }

            // Emit forecast extensions with lighter dotted stroke.
            for fc in [&reg.backward_forecast_points, &reg.forward_forecast_points] {
                if fc.len() >= 2 {
                    let mut path = VectorPath::with_capacity(fc.len());
                    for (k, &(x, y)) in fc.iter().enumerate() {
                        let px = map_x(x);
                        let py = y_of(scale, y);
                        if k == 0 {
                            path.move_to(px, py);
                        } else {
                            path.line_to(px, py);
                        }
                    }
                    trendline_commands.push(PaintCommand::StrokePath {
                        path,
                        stroke: StrokeStyle {
                            width: 1.5,
                            dash_array: vec![2.5, 3.0],
                            dash_offset: 0.0,
                            cap: LineCap::Round,
                            join: LineJoin::Round,
                            miter_limit: 4.0,
                        },
                        color: tr_color.with_alpha(185),
                    });
                }
            }

            // Add formatted equation + R² label candidate into the collision-free label solver.
            if !reg.full_label.is_empty()
                && (tr_opts.show_equation || tr_opts.show_r_squared)
                && let Some(&(ex, ey)) = reg
                    .forward_forecast_points
                    .last()
                    .or_else(|| reg.curve_points.last())
            {
                let mut cand = LabelCandidate::measured(
                    next_label_id,
                    s_idx,
                    0,
                    reg.full_label.clone(),
                    map_x(ex),
                    y_of(scale, ey),
                    LabelAnchorKind::TrendlineEquation,
                    tr_color,
                    (label_font_size_px - 0.5).max(8.0),
                    true,
                );
                cand.priority = 2.0;
                label_candidates.push(cand);
                next_label_id += 1;
            }

            fitted_trendlines.push(reg);
        }
    }

    ComboCompositeOutput {
        area_commands,
        bar_commands,
        ribbon_commands,
        line_and_marker_commands,
        error_bar_commands,
        trendline_commands,
        obstacles,
        label_candidates,
        fitted_trendlines,
        resolved_error_bars,
        error_bar_geometries,
    }
}

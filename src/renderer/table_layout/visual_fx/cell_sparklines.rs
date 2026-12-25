//! Embedded In-Cell Micro-Sparklines engine (`visual_fx::cell_sparklines`).
//!
//! Renders high-density Edward Tufte / Office / Hancom micro-charts directly inside table cells:
//! - [`SparklineKind::Line`]: crisp polyline or Catmull-Rom smooth Bezier curve with optional
//!   translucent area fill beneath the series.
//! - [`SparklineKind::Column`]: vertical bars extending up/down from the zero baseline with
//!   automatic gap & minimum-width calculation.
//! - [`SparklineKind::WinLoss`]: uniform-height binary positive/negative outcome blocks above
//!   and below the center zero baseline.
//! - Point & bar highlights for **High**, **Low**, **First**, **Last**, **Negative**, and
//!   optional **All** markers (Circle, Square, Diamond, Triangle).
//! - **Shared-range group scaling** across multiple rows or columns (`SharedGroup`,
//!   `SymmetricAroundZero`, `Custom { min, max }`, `Individual`) so sibling sparklines share
//!   identical vertical scale.
//! - Missing (`None` / `NaN`) handling (`Gap`, `Zero`, `Connect`), right-to-left reversal,
//!   zero-baseline axis, optional normal-range reference band, and inset-safe clamping.

use crate::paint::{
    BorderLineStyle, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeStyle, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const SPARK_EPS: f64 = 1e-9;

/// Micro-sparkline chart family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SparklineKind {
    #[default]
    Line,
    Column,
    WinLoss,
}

/// Policy for rendering missing (`None`) or non-finite (`NaN`/`Inf`) samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EmptyCellPolicy {
    /// Break the line / leave an empty slot for columns and win-loss.
    #[default]
    Gap,
    /// Treat missing samples as `0.0`.
    Zero,
    /// Bridge across missing samples in `Line` mode (columns remain empty).
    Connect,
}

/// Vertical axis scaling strategy across a [`SparklineGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum SparklineGroupAxisMode {
    /// Each sparkline scales independently to its own `[min, max]`.
    #[default]
    Individual,
    /// All sparklines in the group share the global `[min, max]` across every member.
    SharedGroup,
    /// All sparklines in the group share `[-M, +M]` where `M = max(|min|, |max|)`.
    SymmetricAroundZero,
    /// Fixed explicit `[min, max]` shared by every sparkline in the group.
    Custom { min: f64, max: f64 },
}

/// Vector shape used for markers on [`SparklineKind::Line`] sparklines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkerShape {
    #[default]
    Circle,
    Square,
    Diamond,
    Triangle,
}

/// Safe inner padding (in px) separating the sparkline plot from cell borders.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklinePadding {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

impl Default for SparklinePadding {
    fn default() -> Self {
        Self::uniform(3.0)
    }
}

impl SparklinePadding {
    pub const fn uniform(px: f64) -> Self {
        Self {
            left: px,
            right: px,
            top: px,
            bottom: px,
        }
    }

    pub const fn new(left: f64, right: f64, top: f64, bottom: f64) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
        }
    }
}

/// Marker visibility toggles and accent colors for a sparkline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineMarkerConfig {
    pub show_high: bool,
    pub show_low: bool,
    pub show_first: bool,
    pub show_last: bool,
    pub show_negative: bool,
    pub show_all_points: bool,
    pub high_color: PaintColor,
    pub low_color: PaintColor,
    pub first_color: PaintColor,
    pub last_color: PaintColor,
    pub negative_color: PaintColor,
    pub default_marker_color: PaintColor,
    pub marker_radius_px: f64,
    #[serde(default)]
    pub shape: MarkerShape,
}

impl Default for SparklineMarkerConfig {
    fn default() -> Self {
        Self {
            show_high: true,
            show_low: true,
            show_first: false,
            show_last: true,
            show_negative: true,
            show_all_points: false,
            high_color: PaintColor::rgb(22, 163, 74),
            low_color: PaintColor::rgb(220, 38, 38),
            first_color: PaintColor::rgb(37, 99, 235),
            last_color: PaintColor::rgb(29, 78, 216),
            negative_color: PaintColor::rgb(220, 38, 38),
            default_marker_color: PaintColor::rgb(59, 130, 246),
            marker_radius_px: 2.2,
            shape: MarkerShape::Circle,
        }
    }
}

/// Complete visual configuration for an in-cell micro-sparkline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineStyle {
    pub kind: SparklineKind,
    pub series_color: PaintColor,
    pub line_width_px: f64,
    /// Optional smooth cubic Bezier curve interpolation for `Line` sparklines.
    #[serde(default)]
    pub smooth_curve: bool,
    /// Optional subtle area fill beneath `Line` sparklines (alpha applied automatically).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_fill_color: Option<PaintColor>,
    /// Show the horizontal `y = 0` baseline axis when zero lies in or near the range.
    pub show_zero_axis: bool,
    pub axis_color: PaintColor,
    pub axis_width_px: f64,
    pub axis_dashed: bool,
    /// Optional normal-range target band `(band_low, band_high)` shaded behind the data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normal_band: Option<(f64, f64)>,
    pub normal_band_color: PaintColor,
    /// Optional dashed horizontal mean reference line across the cell.
    #[serde(default)]
    pub show_mean_line: bool,
    pub mean_line_color: PaintColor,
    /// Gap ratio between bars in `Column` / `WinLoss` mode (`0.0..0.6`).
    pub bar_gap_ratio: f64,
    #[serde(default)]
    pub empty_policy: EmptyCellPolicy,
    #[serde(default)]
    pub right_to_left: bool,
    #[serde(default)]
    pub padding: SparklinePadding,
    #[serde(default)]
    pub markers: SparklineMarkerConfig,
}

impl Default for SparklineStyle {
    fn default() -> Self {
        Self::line_default()
    }
}

impl SparklineStyle {
    pub fn line_default() -> Self {
        Self {
            kind: SparklineKind::Line,
            series_color: PaintColor::rgb(37, 99, 235),
            line_width_px: 1.35,
            smooth_curve: false,
            area_fill_color: None,
            show_zero_axis: true,
            axis_color: PaintColor::rgb(107, 114, 128),
            axis_width_px: 0.75,
            axis_dashed: true,
            normal_band: None,
            normal_band_color: PaintColor::rgba(37, 99, 235, 32),
            show_mean_line: false,
            mean_line_color: PaintColor::rgba(100, 116, 139, 170),
            bar_gap_ratio: 0.22,
            empty_policy: EmptyCellPolicy::Gap,
            right_to_left: false,
            padding: SparklinePadding::default(),
            markers: SparklineMarkerConfig::default(),
        }
    }

    pub fn column_default() -> Self {
        Self {
            kind: SparklineKind::Column,
            series_color: PaintColor::rgb(37, 99, 235),
            ..Self::line_default()
        }
    }

    pub fn win_loss_default() -> Self {
        Self {
            kind: SparklineKind::WinLoss,
            series_color: PaintColor::rgb(22, 163, 74),
            show_zero_axis: true,
            axis_dashed: false,
            ..Self::line_default()
        }
    }
}

/// Data series attached to a single sparkline cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineSeries {
    /// Raw data points (`None` or non-finite values follow [`EmptyCellPolicy`]).
    pub values: Vec<Option<f64>>,
    #[serde(default)]
    pub style: SparklineStyle,
}

impl SparklineSeries {
    pub fn from_values(values: Vec<f64>, style: SparklineStyle) -> Self {
        Self {
            values: values
                .into_iter()
                .map(|v| v.is_finite().then_some(v))
                .collect(),
            style,
        }
    }

    pub fn from_options(values: Vec<Option<f64>>, style: SparklineStyle) -> Self {
        Self {
            values: values
                .into_iter()
                .map(|opt| opt.filter(|v| v.is_finite()))
                .collect(),
            style,
        }
    }

    /// Normalize samples according to `self.style.empty_policy`.
    pub fn effective_samples(&self) -> Vec<Option<f64>> {
        self.values
            .iter()
            .map(
                |&opt| match (opt.filter(|v| v.is_finite()), self.style.empty_policy) {
                    (Some(v), _) => Some(v),
                    (None, EmptyCellPolicy::Zero) => Some(0.0),
                    (None, EmptyCellPolicy::Gap | EmptyCellPolicy::Connect) => None,
                },
            )
            .collect()
    }
}

/// Member cell inside a [`SparklineGroup`] for shared-range scaling across rows/columns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineGroupMember {
    pub row: usize,
    pub col: usize,
    pub cell_rect: RectPx,
    pub series: SparklineSeries,
}

/// Collection of related sparklines sharing an axis scaling mode across rows or columns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineGroup {
    pub group_id: String,
    #[serde(default)]
    pub axis_mode: SparklineGroupAxisMode,
    pub members: Vec<SparklineGroupMember>,
}

/// Resolved vertical axis bounds and baseline Y coordinate for a sparkline plot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineAxisBounds {
    pub y_min: f64,
    pub y_max: f64,
    pub zero_y: f64,
    pub zero_visible: bool,
    pub mean_value: Option<f64>,
}

/// Role classification of a highlighted data point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SparklinePointRole {
    Normal,
    First,
    Last,
    High,
    Low,
    Negative,
}

/// Positioned point sample for a [`SparklineKind::Line`] sparkline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklinePointLayout {
    pub index: usize,
    pub value: f64,
    pub x: f64,
    pub y: f64,
    pub role: SparklinePointRole,
    pub highlight_color: Option<PaintColor>,
}

/// Positioned bar rectangle for [`SparklineKind::Column`] or [`SparklineKind::WinLoss`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SparklineBarLayout {
    pub index: usize,
    pub value: f64,
    pub rect: RectPx,
    pub fill_color: PaintColor,
    pub role: SparklinePointRole,
    pub is_negative: bool,
}

/// Complete resolved layout of a single in-cell micro-sparkline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSparkline {
    pub row: usize,
    pub col: usize,
    pub cell_rect: RectPx,
    pub plot_rect: RectPx,
    pub kind: SparklineKind,
    pub bounds: SparklineAxisBounds,
    /// Continuous line segments (split on `EmptyCellPolicy::Gap`).
    pub line_segments: Vec<Vec<SparklinePointLayout>>,
    /// All finite points (for marker emission and hit-testing).
    pub points: Vec<SparklinePointLayout>,
    /// Bars (populated for `Column` and `WinLoss` kinds).
    pub bars: Vec<SparklineBarLayout>,
    pub high_index: Option<usize>,
    pub low_index: Option<usize>,
    pub first_index: Option<usize>,
    pub last_index: Option<usize>,
}

/// Compute the inset-clamped inner plotting rectangle strictly inside `cell_rect`.
pub fn compute_sparkline_plot_rect(
    cell_rect: RectPx,
    padding: SparklinePadding,
    marker_margin: f64,
) -> RectPx {
    let x = if cell_rect.x.is_finite() {
        cell_rect.x
    } else {
        0.0
    };
    let y = if cell_rect.y.is_finite() {
        cell_rect.y
    } else {
        0.0
    };
    let w = if cell_rect.width.is_finite() {
        cell_rect.width.max(0.0)
    } else {
        0.0
    };
    let h = if cell_rect.height.is_finite() {
        cell_rect.height.max(0.0)
    } else {
        0.0
    };

    let mm = if marker_margin.is_finite() && marker_margin > 0.0 {
        marker_margin
    } else {
        0.0
    };
    let pad_l = (if padding.left.is_finite() {
        padding.left.max(0.0)
    } else {
        0.0
    }) + mm;
    let pad_r = (if padding.right.is_finite() {
        padding.right.max(0.0)
    } else {
        0.0
    }) + mm;
    let pad_t = (if padding.top.is_finite() {
        padding.top.max(0.0)
    } else {
        0.0
    }) + mm;
    let pad_b = (if padding.bottom.is_finite() {
        padding.bottom.max(0.0)
    } else {
        0.0
    }) + mm;

    let max_horiz = w * 0.45;
    let max_vert = h * 0.45;
    let cl = pad_l.min(max_horiz);
    let cr = pad_r.min(max_horiz);
    let ct = pad_t.min(max_vert);
    let cb = pad_b.min(max_vert);

    RectPx {
        x: x + cl,
        y: y + ct,
        width: (w - cl - cr).max(0.0),
        height: (h - ct - cb).max(0.0),
    }
}

/// Resolve vertical `(min, max)` bounds for a single series given an optional forced group range.
pub fn compute_series_bounds(
    samples: &[Option<f64>],
    kind: SparklineKind,
    forced_range: Option<(f64, f64)>,
    plot_rect: RectPx,
    show_zero_axis: bool,
) -> SparklineAxisBounds {
    let finite: Vec<f64> = samples.iter().copied().flatten().collect();
    let mean_value = if finite.is_empty() {
        None
    } else {
        Some(finite.iter().sum::<f64>() / (finite.len() as f64))
    };

    if kind == SparklineKind::WinLoss {
        let mid_y = plot_rect.y + plot_rect.height * 0.5;
        return SparklineAxisBounds {
            y_min: -1.0,
            y_max: 1.0,
            zero_y: mid_y,
            zero_visible: show_zero_axis && plot_rect.height > SPARK_EPS,
            mean_value,
        };
    }

    let (mut y_min, mut y_max) = if let Some((lo, hi)) = forced_range {
        if lo.is_finite() && hi.is_finite() {
            if lo <= hi { (lo, hi) } else { (hi, lo) }
        } else {
            (0.0, 1.0)
        }
    } else if finite.is_empty() {
        (0.0, 1.0)
    } else {
        let lo = finite.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (lo, hi)
    };

    // Column sparklines always anchor at 0.0 so bar heights are proportional to magnitude.
    if kind == SparklineKind::Column
        || (show_zero_axis && forced_range.is_none() && y_min < 0.0 && y_max > 0.0)
    {
        y_min = y_min.min(0.0);
        y_max = y_max.max(0.0);
    }

    // Prevent degenerate zero-span domain.
    if (y_max - y_min).abs() <= SPARK_EPS {
        if y_min > 0.0 {
            y_min = 0.0;
        } else if y_max < 0.0 {
            y_max = 0.0;
        } else {
            y_min = -1.0;
            y_max = 1.0;
        }
    }

    let span = (y_max - y_min).max(SPARK_EPS);
    let zero_frac = ((0.0 - y_min) / span).clamp(0.0, 1.0);
    let zero_y = plot_rect.y + plot_rect.height * (1.0 - zero_frac);
    let zero_in_range = y_min <= 0.0 && y_max >= 0.0;

    SparklineAxisBounds {
        y_min,
        y_max,
        zero_y,
        zero_visible: show_zero_axis && zero_in_range && plot_rect.height > SPARK_EPS,
        mean_value,
    }
}

/// Solve the shared `(min, max)` range across all members of a [`SparklineGroup`].
/// Returns `None` when [`SparklineGroupAxisMode::Individual`] is selected.
pub fn solve_sparkline_group_bounds(group: &SparklineGroup) -> Option<(f64, f64)> {
    match group.axis_mode {
        SparklineGroupAxisMode::Individual => None,
        SparklineGroupAxisMode::Custom { min, max } => {
            if min.is_finite() && max.is_finite() {
                if min <= max {
                    Some((min, max))
                } else {
                    Some((max, min))
                }
            } else {
                None
            }
        }
        SparklineGroupAxisMode::SharedGroup => {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for member in &group.members {
                for v in member.series.effective_samples().into_iter().flatten() {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
            if lo.is_finite() && hi.is_finite() {
                Some((lo, hi))
            } else {
                None
            }
        }
        SparklineGroupAxisMode::SymmetricAroundZero => {
            let mut abs_max = 0.0f64;
            let mut found = false;
            for member in &group.members {
                for v in member.series.effective_samples().into_iter().flatten() {
                    abs_max = abs_max.max(v.abs());
                    found = true;
                }
            }
            if found {
                let m = abs_max.max(1.0);
                Some((-m, m))
            } else {
                None
            }
        }
    }
}

/// Resolve a single in-cell sparkline layout with optional shared group bounds.
pub fn layout_sparkline(
    row: usize,
    col: usize,
    cell_rect: RectPx,
    series: &SparklineSeries,
    forced_range: Option<(f64, f64)>,
) -> ResolvedSparkline {
    let style = &series.style;
    let marker_pad = if style.kind == SparklineKind::Line {
        let any_marker = style.markers.show_high
            || style.markers.show_low
            || style.markers.show_first
            || style.markers.show_last
            || style.markers.show_negative
            || style.markers.show_all_points;
        if any_marker && style.markers.marker_radius_px.is_finite() {
            style.markers.marker_radius_px.clamp(0.0, 4.0)
        } else {
            0.0
        }
    } else {
        0.0
    };

    let plot_rect = compute_sparkline_plot_rect(cell_rect, style.padding, marker_pad);
    let samples = series.effective_samples();
    let bounds = compute_series_bounds(
        &samples,
        style.kind,
        forced_range,
        plot_rect,
        style.show_zero_axis,
    );

    // Identify extrema & endpoints across finite samples.
    let mut first_index: Option<usize> = None;
    let mut last_index: Option<usize> = None;
    let mut high_index: Option<usize> = None;
    let mut low_index: Option<usize> = None;
    let mut high_val = f64::NEG_INFINITY;
    let mut low_val = f64::INFINITY;

    for (idx, &opt) in samples.iter().enumerate() {
        let Some(v) = opt else { continue };
        if first_index.is_none() {
            first_index = Some(idx);
        }
        last_index = Some(idx);
        if v > high_val {
            high_val = v;
            high_index = Some(idx);
        }
        if v < low_val {
            low_val = v;
            low_index = Some(idx);
        }
    }

    let n = samples.len();
    let mut points = Vec::new();
    let mut line_segments: Vec<Vec<SparklinePointLayout>> = Vec::new();
    let mut bars = Vec::new();

    if n == 0 || plot_rect.width <= SPARK_EPS || plot_rect.height <= SPARK_EPS {
        return ResolvedSparkline {
            row,
            col,
            cell_rect,
            plot_rect,
            kind: style.kind,
            bounds,
            line_segments,
            points,
            bars,
            high_index,
            low_index,
            first_index,
            last_index,
        };
    }

    let classify_role = |idx: usize, val: f64| -> (SparklinePointRole, Option<PaintColor>) {
        let m = &style.markers;
        if m.show_high && high_index == Some(idx) {
            return (SparklinePointRole::High, Some(m.high_color));
        }
        if m.show_low && low_index == Some(idx) {
            return (SparklinePointRole::Low, Some(m.low_color));
        }
        if m.show_negative && val < 0.0 {
            return (SparklinePointRole::Negative, Some(m.negative_color));
        }
        if m.show_first && first_index == Some(idx) {
            return (SparklinePointRole::First, Some(m.first_color));
        }
        if m.show_last && last_index == Some(idx) {
            return (SparklinePointRole::Last, Some(m.last_color));
        }
        if m.show_all_points {
            return (SparklinePointRole::Normal, Some(m.default_marker_color));
        }
        (SparklinePointRole::Normal, None)
    };

    let map_x_fraction = |idx: usize| -> f64 {
        let raw = if n <= 1 {
            0.5
        } else {
            (idx as f64) / ((n - 1) as f64)
        };
        if style.right_to_left { 1.0 - raw } else { raw }
    };

    let y_span = (bounds.y_max - bounds.y_min).max(SPARK_EPS);
    let map_y = |v: f64| -> f64 {
        let frac = ((v - bounds.y_min) / y_span).clamp(0.0, 1.0);
        plot_rect.y + plot_rect.height * (1.0 - frac)
    };

    match style.kind {
        SparklineKind::Line => {
            let mut current_seg: Vec<SparklinePointLayout> = Vec::new();
            for (idx, &opt) in samples.iter().enumerate() {
                if let Some(val) = opt {
                    let px = plot_rect.x + plot_rect.width * map_x_fraction(idx);
                    let py = map_y(val);
                    let (role, highlight_color) = classify_role(idx, val);
                    let pt = SparklinePointLayout {
                        index: idx,
                        value: val,
                        x: px,
                        y: py,
                        role,
                        highlight_color,
                    };
                    points.push(pt);
                    current_seg.push(pt);
                } else if style.empty_policy == EmptyCellPolicy::Gap && !current_seg.is_empty() {
                    line_segments.push(std::mem::take(&mut current_seg));
                }
            }
            if !current_seg.is_empty() {
                line_segments.push(current_seg);
            }
        }
        SparklineKind::Column => {
            let gap_ratio = if style.bar_gap_ratio.is_finite() {
                style.bar_gap_ratio.clamp(0.0, 0.65)
            } else {
                0.22
            };
            let slot_w = plot_rect.width / (n as f64);
            let bar_w = (slot_w * (1.0 - gap_ratio)).max(0.75).min(slot_w);
            let pad_in_slot = (slot_w - bar_w) * 0.5;

            for (idx, &opt) in samples.iter().enumerate() {
                let Some(val) = opt else { continue };
                let visual_idx = if style.right_to_left {
                    n - 1 - idx
                } else {
                    idx
                };
                let bx = plot_rect.x + (visual_idx as f64) * slot_w + pad_in_slot;
                let vy = map_y(val);
                let top_y = vy.min(bounds.zero_y);
                let bot_y = vy.max(bounds.zero_y);
                let bh = (bot_y - top_y).max(if val.abs() > SPARK_EPS { 0.75 } else { 0.0 });
                let clamped_top = top_y.clamp(plot_rect.y, plot_rect.y + plot_rect.height);
                let clamped_h = bh.min((plot_rect.y + plot_rect.height - clamped_top).max(0.0));

                let (role, highlight) = classify_role(idx, val);
                let fill_color = highlight.unwrap_or(style.series_color);
                bars.push(SparklineBarLayout {
                    index: idx,
                    value: val,
                    rect: RectPx {
                        x: bx,
                        y: clamped_top,
                        width: bar_w,
                        height: clamped_h,
                    },
                    fill_color,
                    role,
                    is_negative: val < 0.0,
                });
            }
        }
        SparklineKind::WinLoss => {
            let gap_ratio = if style.bar_gap_ratio.is_finite() {
                style.bar_gap_ratio.clamp(0.0, 0.65)
            } else {
                0.22
            };
            let slot_w = plot_rect.width / (n as f64);
            let bar_w = (slot_w * (1.0 - gap_ratio)).max(0.75).min(slot_w);
            let pad_in_slot = (slot_w - bar_w) * 0.5;
            let half_h = (plot_rect.height * 0.46).max(0.5);

            for (idx, &opt) in samples.iter().enumerate() {
                let Some(val) = opt else { continue };
                if val.abs() <= SPARK_EPS {
                    // Exact zero = tie (no bar above or below axis).
                    continue;
                }
                let visual_idx = if style.right_to_left {
                    n - 1 - idx
                } else {
                    idx
                };
                let bx = plot_rect.x + (visual_idx as f64) * slot_w + pad_in_slot;
                let is_neg = val < 0.0;
                let by = if is_neg {
                    bounds.zero_y
                } else {
                    (bounds.zero_y - half_h).max(plot_rect.y)
                };
                let bh = if is_neg {
                    half_h.min((plot_rect.y + plot_rect.height - bounds.zero_y).max(0.0))
                } else {
                    (bounds.zero_y - by).max(0.0)
                };

                let (role, highlight) = classify_role(idx, val);
                let fill_color = if is_neg {
                    highlight.unwrap_or(style.markers.negative_color)
                } else {
                    highlight.unwrap_or(style.series_color)
                };
                bars.push(SparklineBarLayout {
                    index: idx,
                    value: val,
                    rect: RectPx {
                        x: bx,
                        y: by,
                        width: bar_w,
                        height: bh,
                    },
                    fill_color,
                    role,
                    is_negative: is_neg,
                });
            }
        }
    }

    ResolvedSparkline {
        row,
        col,
        cell_rect,
        plot_rect,
        kind: style.kind,
        bounds,
        line_segments,
        points,
        bars,
        high_index,
        low_index,
        first_index,
        last_index,
    }
}

/// Lay out every sparkline inside a [`SparklineGroup`], applying shared vertical scaling when
/// configured (`SharedGroup`, `SymmetricAroundZero`, or `Custom`).
pub fn layout_sparkline_group(group: &SparklineGroup) -> Vec<ResolvedSparkline> {
    let forced = solve_sparkline_group_bounds(group);
    group
        .members
        .iter()
        .map(|m| layout_sparkline(m.row, m.col, m.cell_rect, &m.series, forced))
        .collect()
}

/// Emit crisp Paint IR v2 commands for a [`ResolvedSparkline`].
pub fn emit_sparkline_commands(
    layout: &ResolvedSparkline,
    style: &SparklineStyle,
) -> Vec<PaintCommand> {
    let plot = layout.plot_rect;
    if !plot.x.is_finite()
        || !plot.y.is_finite()
        || !plot.width.is_finite()
        || !plot.height.is_finite()
        || plot.width <= SPARK_EPS
        || plot.height <= SPARK_EPS
    {
        return Vec::new();
    }

    let mut cmds = Vec::new();
    let y_span = (layout.bounds.y_max - layout.bounds.y_min).max(SPARK_EPS);
    let map_y = |v: f64| -> f64 {
        let frac = ((v - layout.bounds.y_min) / y_span).clamp(0.0, 1.0);
        plot.y + plot.height * (1.0 - frac)
    };

    // 1. Optional normal-range target band behind the data.
    if let Some((b_lo, b_hi)) = style.normal_band
        && b_lo.is_finite()
        && b_hi.is_finite()
    {
        let (lo, hi) = if b_lo <= b_hi {
            (b_lo, b_hi)
        } else {
            (b_hi, b_lo)
        };
        let y_top = map_y(hi);
        let y_bot = map_y(lo);
        let band_h = (y_bot - y_top).max(0.0);
        if band_h > SPARK_EPS {
            cmds.push(PaintCommand::FillRect {
                rect: RectPx {
                    x: plot.x,
                    y: y_top,
                    width: plot.width,
                    height: band_h,
                },
                brush: PaintBrush::solid(style.normal_band_color),
            });
        }
    }

    // 2. Optional mean reference line.
    if style.show_mean_line
        && let Some(mean_v) = layout.bounds.mean_value
        && mean_v.is_finite()
    {
        let my = map_y(mean_v);
        cmds.push(PaintCommand::StrokeLine {
            x1: plot.x,
            y1: my,
            x2: plot.x + plot.width,
            y2: my,
            stroke: StrokeStyle::dashed(0.65, vec![2.5, 2.0]),
            color: style.mean_line_color,
            border_style: BorderLineStyle::Dash,
        });
    }

    // 3. Zero-baseline axis (drawn behind bars/lines so data reads cleanly on top).
    if layout.bounds.zero_visible && layout.bounds.zero_y.is_finite() {
        let aw = if style.axis_width_px.is_finite() && style.axis_width_px > 0.0 {
            style.axis_width_px
        } else {
            0.75
        };
        let (stroke, border_style) = if style.axis_dashed {
            (
                StrokeStyle::dashed(aw, vec![2.0, 1.5]),
                BorderLineStyle::Dot,
            )
        } else {
            (StrokeStyle::solid(aw), BorderLineStyle::Solid)
        };
        cmds.push(PaintCommand::StrokeLine {
            x1: plot.x,
            y1: layout.bounds.zero_y,
            x2: plot.x + plot.width,
            y2: layout.bounds.zero_y,
            stroke,
            color: style.axis_color,
            border_style,
        });
    }

    // 4. Primary series geometry.
    match layout.kind {
        SparklineKind::Line => {
            let lw = if style.line_width_px.is_finite() && style.line_width_px > 0.0 {
                style.line_width_px
            } else {
                1.35
            };
            let line_stroke = StrokeStyle {
                width: lw,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };

            let baseline_y = if layout.bounds.zero_visible {
                layout.bounds.zero_y
            } else {
                plot.y + plot.height
            };

            for seg in &layout.line_segments {
                if seg.len() >= 2 {
                    let path = if style.smooth_curve && seg.len() >= 3 {
                        build_catmull_rom_path(seg)
                    } else {
                        let pts: Vec<(f64, f64)> = seg.iter().map(|p| (p.x, p.y)).collect();
                        VectorPath::from_polygon(&pts, false)
                    };

                    if let Some(area_color) = style.area_fill_color
                        && area_color.a > 0
                    {
                        let mut area_path = path.clone();
                        if let (Some(first), Some(last)) = (seg.first(), seg.last()) {
                            area_path
                                .line_to(last.x, baseline_y)
                                .line_to(first.x, baseline_y)
                                .close();
                            cmds.push(PaintCommand::FillPath {
                                path: area_path,
                                fill_rule: FillRule::NonZero,
                                brush: PaintBrush::solid(area_color),
                            });
                        }
                    }

                    cmds.push(PaintCommand::StrokePath {
                        path,
                        stroke: line_stroke.clone(),
                        color: style.series_color,
                    });
                } else if let Some(single) = seg.first() {
                    // Single-point line sparkline renders a crisp dot so it never vanishes.
                    let r = (lw * 1.15).max(1.25);
                    cmds.push(PaintCommand::DrawEllipse {
                        cx: single.x,
                        cy: single.y,
                        rx: r,
                        ry: r,
                        fill: Some(PaintBrush::solid(style.series_color)),
                        stroke: None,
                    });
                }
            }

            // 5. Point highlight markers on top of the line.
            let mr = if style.markers.marker_radius_px.is_finite()
                && style.markers.marker_radius_px > 0.0
            {
                style
                    .markers
                    .marker_radius_px
                    .min(plot.height * 0.35)
                    .max(0.8)
            } else {
                1.8
            };
            for pt in &layout.points {
                if let Some(color) = pt.highlight_color {
                    cmds.push(emit_marker_command(
                        pt.x,
                        pt.y,
                        mr,
                        style.markers.shape,
                        color,
                    ));
                }
            }
        }
        SparklineKind::Column | SparklineKind::WinLoss => {
            for bar in &layout.bars {
                if bar.rect.width > SPARK_EPS && bar.rect.height > SPARK_EPS {
                    cmds.push(PaintCommand::FillRect {
                        rect: bar.rect,
                        brush: PaintBrush::solid(bar.fill_color),
                    });
                }
            }
        }
    }

    cmds
}

/// Emit a single vector marker shape centered at `(cx, cy)`.
fn emit_marker_command(
    cx: f64,
    cy: f64,
    r: f64,
    shape: MarkerShape,
    color: PaintColor,
) -> PaintCommand {
    match shape {
        MarkerShape::Circle => PaintCommand::DrawEllipse {
            cx,
            cy,
            rx: r,
            ry: r,
            fill: Some(PaintBrush::solid(color)),
            stroke: Some((StrokeStyle::solid(0.5), PaintColor::WHITE)),
        },
        MarkerShape::Square => PaintCommand::FillRect {
            rect: RectPx {
                x: cx - r,
                y: cy - r,
                width: r * 2.0,
                height: r * 2.0,
            },
            brush: PaintBrush::solid(color),
        },
        MarkerShape::Diamond => {
            let d = r * 1.18;
            let pts = [(cx, cy - d), (cx + d, cy), (cx, cy + d), (cx - d, cy)];
            PaintCommand::FillPath {
                path: VectorPath::from_polygon(&pts, true),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(color),
            }
        }
        MarkerShape::Triangle => {
            let d = r * 1.2;
            let pts = [
                (cx, cy - d),
                (cx + d * 0.95, cy + d * 0.8),
                (cx - d * 0.95, cy + d * 0.8),
            ];
            PaintCommand::FillPath {
                path: VectorPath::from_polygon(&pts, true),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(color),
            }
        }
    }
}

/// Build a smooth Centripetal-approximated Catmull-Rom cubic Bezier [`VectorPath`] through `pts`.
fn build_catmull_rom_path(pts: &[SparklinePointLayout]) -> VectorPath {
    let mut path = VectorPath::with_capacity(pts.len());
    if pts.is_empty() {
        return path;
    }
    path.move_to(pts[0].x, pts[0].y);
    let n = pts.len();
    for i in 0..(n - 1) {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < n { pts[i + 2] } else { pts[n - 1] };

        let c1x = p1.x + (p2.x - p0.x) / 6.0;
        let c1y = p1.y + (p2.y - p0.y) / 6.0;
        let c2x = p2.x - (p3.x - p1.x) / 6.0;
        let c2y = p2.y - (p3.y - p1.y) / 6.0;

        path.cubic_to(c1x, c1y, c2x, c2y, p2.x, p2.y);
    }
    path
}

//! Business & statistical charts: Box-and-Whisker (Tukey 1.5×IQR), Histogram (Sturges / Scott /
//! Freedman-Diaconis + Gaussian KDE density curve), Waterfall (running totals + connectors),
//! and Funnel (conversion-rate stage trapezoids), emitting `paint::PaintCommand`s.

use crate::ooxml_chart::axis::{format_general, solve_axis_scale};
use crate::ooxml_chart::layout::estimate_text_width;
use crate::ooxml_chart::theme::ChartTheme;
use crate::paint::{
    BorderLineStyle, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeStyle, TextDecorations, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;

fn make_text_cmd(
    x: f64,
    y: f64,
    text: String,
    font_size_px: f64,
    bold: bool,
    color: PaintColor,
) -> PaintCommand {
    let width_px = estimate_text_width(&text, font_size_px);
    PaintCommand::DrawText {
        x,
        y,
        text,
        font_family: "Malgun Gothic".to_string(),
        font_resource_id: None,
        font_size_px,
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

fn draw_chart_frame(cmds: &mut Vec<PaintCommand>, viewport: RectPx, title: Option<&str>) -> RectPx {
    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });
    cmds.push(PaintCommand::StrokeRect {
        rect: viewport,
        stroke: StrokeStyle::solid(0.8),
        color: PaintColor::rgb(203, 213, 225),
    });

    let top_pad = if let Some(t) = title
        && !t.trim().is_empty()
    {
        let fs = 12.5;
        let tw = estimate_text_width(t, fs);
        let tx = (viewport.x + (viewport.width - tw) * 0.5).max(viewport.x + 8.0);
        cmds.push(make_text_cmd(
            tx,
            viewport.y + 18.0,
            t.to_string(),
            fs,
            true,
            PaintColor::rgb(15, 23, 42),
        ));
        28.0
    } else {
        12.0
    };

    let left_pad = 46.0_f64.min(viewport.width * 0.22);
    let right_pad = 16.0_f64.min(viewport.width * 0.08);
    let bottom_pad = 30.0_f64.min(viewport.height * 0.22);

    RectPx {
        x: viewport.x + left_pad,
        y: viewport.y + top_pad,
        width: (viewport.width - left_pad - right_pad).max(12.0),
        height: (viewport.height - top_pad - bottom_pad).max(12.0),
    }
}

fn draw_y_axis_and_grid(
    cmds: &mut Vec<PaintCommand>,
    plot: RectPx,
    scale: &crate::ooxml_chart::axis::AxisScale,
) {
    let grid_col = PaintColor::rgb(226, 232, 240);
    let axis_col = PaintColor::rgb(100, 116, 139);
    let label_col = PaintColor::rgb(51, 65, 85);

    for &tick in &scale.ticks {
        let Some(t) = scale.value_to_norm_clamped(tick) else {
            continue;
        };
        let y = plot.y + plot.height * (1.0 - t);
        cmds.push(PaintCommand::StrokeLine {
            x1: plot.x,
            y1: y,
            x2: plot.x + plot.width,
            y2: y,
            stroke: StrokeStyle::solid(0.6),
            color: grid_col,
            border_style: BorderLineStyle::Solid,
        });
        let label = format_general(tick);
        let tw = estimate_text_width(&label, 8.5);
        cmds.push(make_text_cmd(
            (plot.x - tw - 5.0).max(plot.x - 44.0),
            y + 3.0,
            label,
            8.5,
            false,
            label_col,
        ));
    }

    // Left Y axis & bottom X axis
    cmds.push(PaintCommand::StrokeLine {
        x1: plot.x,
        y1: plot.y,
        x2: plot.x,
        y2: plot.y + plot.height,
        stroke: StrokeStyle::solid(1.0),
        color: axis_col,
        border_style: BorderLineStyle::Solid,
    });
    cmds.push(PaintCommand::StrokeLine {
        x1: plot.x,
        y1: plot.y + plot.height,
        x2: plot.x + plot.width,
        y2: plot.y + plot.height,
        stroke: StrokeStyle::solid(1.0),
        color: axis_col,
        border_style: BorderLineStyle::Solid,
    });
}

// ============================================================================
// 1. Box-and-Whisker Chart (Tukey 1.5×IQR)
// ============================================================================

/// Quartile interpolation method matching Excel `QUARTILE.INC` (R-7) vs `QUARTILE.EXC` (R-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QuartileMethod {
    /// Linear interpolation on `p * (n - 1)` (Hyndman-Fan R-7 / Excel `QUARTILE.INC`).
    #[default]
    Inclusive,
    /// Linear interpolation on `p * (n + 1) - 1` (Hyndman-Fan R-6 / Excel `QUARTILE.EXC`).
    Exclusive,
}

/// Interpolated quantile `p in [0.0, 1.0]` on a **pre-sorted** non-empty slice of finite floats.
pub fn sorted_quantile(sorted: &[f64], p: f64, method: QuartileMethod) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n == 1 {
        return sorted[0];
    }
    let prob = p.clamp(0.0, 1.0);
    let pos = match method {
        QuartileMethod::Inclusive => prob * ((n - 1) as f64),
        QuartileMethod::Exclusive => (prob * ((n + 1) as f64) - 1.0).clamp(0.0, (n - 1) as f64),
    };
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - (lo as f64);
    sorted[lo] + frac * (sorted[hi] - sorted[lo])
}

/// Complete 5-number summary + mean + Tukey 1.5×IQR fences and outliers for one box plot series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoxPlotStats {
    pub count: usize,
    pub min: f64,
    pub whisker_low: f64,
    pub q1: f64,
    pub median: f64,
    pub q3: f64,
    pub whisker_high: f64,
    pub max: f64,
    pub mean: f64,
    pub iqr: f64,
    pub lower_fence: f64,
    pub upper_fence: f64,
    pub outliers: Vec<f64>,
}

/// Compute exact Box-and-Whisker statistics with Tukey 1.5×IQR outlier detection.
pub fn compute_box_plot_stats(values: &[f64], method: QuartileMethod) -> Option<BoxPlotStats> {
    let mut xs: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if xs.is_empty() {
        return None;
    }
    xs.sort_by(f64::total_cmp);

    let count = xs.len();
    let min = xs[0];
    let max = xs[count - 1];
    let mean = xs.iter().sum::<f64>() / (count as f64);
    let q1 = sorted_quantile(&xs, 0.25, method);
    let median = sorted_quantile(&xs, 0.50, method);
    let q3 = sorted_quantile(&xs, 0.75, method);
    let iqr = (q3 - q1).max(0.0);
    let lower_fence = q1 - 1.5 * iqr;
    let upper_fence = q3 + 1.5 * iqr;

    let mut outliers = Vec::new();
    let mut whisker_low = None;
    let mut whisker_high = None;

    for &v in &xs {
        if v < lower_fence || v > upper_fence {
            outliers.push(v);
        } else {
            if whisker_low.is_none() {
                whisker_low = Some(v);
            }
            whisker_high = Some(v);
        }
    }

    Some(BoxPlotStats {
        count,
        min,
        whisker_low: whisker_low.unwrap_or(q1),
        q1,
        median,
        q3,
        whisker_high: whisker_high.unwrap_or(q3),
        max,
        mean,
        iqr,
        lower_fence,
        upper_fence,
        outliers,
    })
}

/// Named numeric series for a Box-and-Whisker chart.
#[derive(Debug, Clone, PartialEq)]
pub struct BoxPlotSeries {
    pub name: String,
    pub values: Vec<f64>,
    pub color: Option<PaintColor>,
}

/// Visual configuration for [`render_box_plot`].
#[derive(Debug, Clone, PartialEq)]
pub struct BoxPlotConfig {
    pub title: Option<String>,
    pub quartile_method: QuartileMethod,
    pub show_mean_marker: bool,
    pub show_outliers: bool,
    pub show_labels: bool,
}

impl Default for BoxPlotConfig {
    fn default() -> Self {
        Self {
            title: None,
            quartile_method: QuartileMethod::Inclusive,
            show_mean_marker: true,
            show_outliers: true,
            show_labels: true,
        }
    }
}

/// Compute statistics and render a multi-series Box-and-Whisker chart into `PaintCommand`s.
pub fn render_box_plot(
    series: &[BoxPlotSeries],
    viewport: RectPx,
    config: &BoxPlotConfig,
    theme: &ChartTheme,
) -> (Vec<BoxPlotStats>, Vec<PaintCommand>) {
    let mut cmds = Vec::new();
    let plot = draw_chart_frame(&mut cmds, viewport, config.title.as_deref());

    let mut all_stats = Vec::new();
    let mut valid_entries: Vec<(usize, &BoxPlotSeries, BoxPlotStats)> = Vec::new();
    let mut data_min = f64::INFINITY;
    let mut data_max = f64::NEG_INFINITY;

    for (idx, ser) in series.iter().enumerate() {
        if let Some(st) = compute_box_plot_stats(&ser.values, config.quartile_method) {
            data_min = data_min.min(st.min);
            data_max = data_max.max(st.max);
            all_stats.push(st.clone());
            valid_entries.push((idx, ser, st));
        }
    }

    if valid_entries.is_empty() {
        return (all_stats, cmds);
    }

    let pad = ((data_max - data_min) * 0.08).max(1e-6);
    let scale = solve_axis_scale(data_min - pad, data_max + pad, None, false, false, false);
    draw_y_axis_and_grid(&mut cmds, plot, &scale);

    let map_y = |v: f64| -> f64 {
        let t = scale.value_to_norm_clamped(v).unwrap_or(0.0);
        plot.y + plot.height * (1.0 - t)
    };

    let slot_w = plot.width / (valid_entries.len() as f64);
    let box_w = (slot_w * 0.48).clamp(8.0, 56.0);
    let cap_half = box_w * 0.32;

    for (slot_idx, (orig_idx, ser, st)) in valid_entries.iter().enumerate() {
        let cx = plot.x + (slot_idx as f64 + 0.5) * slot_w;
        let base_col = ser
            .color
            .unwrap_or_else(|| PaintColor::from(theme.series_color(*orig_idx)));
        let stroke_col = base_col.darken(0.32);
        let fill_col = base_col.lighten(0.35);

        let y_q1 = map_y(st.q1);
        let y_q3 = map_y(st.q3);
        let y_med = map_y(st.median);
        let y_wlo = map_y(st.whisker_low);
        let y_whi = map_y(st.whisker_high);

        // Lower & upper whisker stems
        cmds.push(PaintCommand::StrokeLine {
            x1: cx,
            y1: y_q1,
            x2: cx,
            y2: y_wlo,
            stroke: StrokeStyle::solid(1.2),
            color: stroke_col,
            border_style: BorderLineStyle::Solid,
        });
        cmds.push(PaintCommand::StrokeLine {
            x1: cx,
            y1: y_q3,
            x2: cx,
            y2: y_whi,
            stroke: StrokeStyle::solid(1.2),
            color: stroke_col,
            border_style: BorderLineStyle::Solid,
        });

        // Whisker horizontal caps
        for wy in [y_wlo, y_whi] {
            cmds.push(PaintCommand::StrokeLine {
                x1: cx - cap_half,
                y1: wy,
                x2: cx + cap_half,
                y2: wy,
                stroke: StrokeStyle::solid(1.2),
                color: stroke_col,
                border_style: BorderLineStyle::Solid,
            });
        }

        // IQR box (Q3 at top -> Q1 at bottom in screen Y-down)
        let box_rect = RectPx {
            x: cx - box_w * 0.5,
            y: y_q3.min(y_q1),
            width: box_w,
            height: (y_q1 - y_q3).abs().max(1.0),
        };
        cmds.push(PaintCommand::FillRect {
            rect: box_rect,
            brush: PaintBrush::Solid(fill_col),
        });
        cmds.push(PaintCommand::StrokeRect {
            rect: box_rect,
            stroke: StrokeStyle::solid(1.4),
            color: stroke_col,
        });

        // Median horizontal divider
        cmds.push(PaintCommand::StrokeLine {
            x1: box_rect.x,
            y1: y_med,
            x2: box_rect.x + box_rect.width,
            y2: y_med,
            stroke: StrokeStyle::solid(2.0),
            color: stroke_col,
            border_style: BorderLineStyle::Solid,
        });

        // Mean marker ('×' cross)
        if config.show_mean_marker {
            let y_mean = map_y(st.mean);
            let r = 3.5;
            cmds.push(PaintCommand::StrokeLine {
                x1: cx - r,
                y1: y_mean - r,
                x2: cx + r,
                y2: y_mean + r,
                stroke: StrokeStyle::solid(1.4),
                color: PaintColor::rgb(15, 23, 42),
                border_style: BorderLineStyle::Solid,
            });
            cmds.push(PaintCommand::StrokeLine {
                x1: cx - r,
                y1: y_mean + r,
                x2: cx + r,
                y2: y_mean - r,
                stroke: StrokeStyle::solid(1.4),
                color: PaintColor::rgb(15, 23, 42),
                border_style: BorderLineStyle::Solid,
            });
        }

        // Tukey 1.5×IQR outlier dots
        if config.show_outliers {
            for &ov in &st.outliers {
                let oy = map_y(ov);
                cmds.push(PaintCommand::DrawEllipse {
                    cx,
                    cy: oy,
                    rx: 3.0,
                    ry: 3.0,
                    fill: Some(PaintBrush::Solid(base_col)),
                    stroke: Some((StrokeStyle::solid(0.9), PaintColor::WHITE)),
                });
            }
        }

        // Series label below X axis
        if config.show_labels && !ser.name.is_empty() {
            let tw = estimate_text_width(&ser.name, 8.5);
            cmds.push(make_text_cmd(
                cx - tw * 0.5,
                plot.y + plot.height + 14.0,
                ser.name.clone(),
                8.5,
                false,
                PaintColor::rgb(51, 65, 85),
            ));
        }
    }

    (all_stats, cmds)
}

// ============================================================================
// 2. Histogram (Sturges / Scott / Freedman-Diaconis + Density Curve)
// ============================================================================

/// Automatic or fixed histogram bin-width rule.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum BinWidthRule {
    /// Automatic selection: Freedman-Diaconis (if IQR > 0), else Scott (if σ > 0), else Sturges.
    #[default]
    Auto,
    /// Sturges' formula: `k = ceil(log2(n) + 1)`.
    Sturges,
    /// Scott's normal reference rule: `h = 3.49 * σ * n^(-1/3)`.
    Scott,
    /// Freedman-Diaconis rule: `h = 2 * IQR * n^(-1/3)`.
    FreedmanDiaconis,
    /// Explicit constant bin width `h > 0`.
    FixedWidth(f64),
    /// Explicit bin count `k >= 1`.
    FixedCount(usize),
}

/// One solved histogram bin covering `[start, end)` (inclusive of `end` on the final bin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistogramBin {
    pub start: f64,
    pub end: f64,
    pub count: usize,
    /// Probability density `count / (total_count * bin_width)` (integrates to `1.0`).
    pub density: f64,
}

/// Solved histogram bins, summary statistics, and smooth Gaussian KDE density curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistogramSolution {
    pub rule_used: BinWidthRule,
    pub bin_width: f64,
    pub bins: Vec<HistogramBin>,
    pub total_count: usize,
    pub mean: f64,
    pub std_dev: f64,
    /// Sampled `(x, density)` points along `[min, max]` where `density` is a probability density.
    pub density_curve: Vec<(f64, f64)>,
}

/// Solve histogram bin edges, exact bin counts, and smooth KDE density curve.
pub fn solve_histogram(
    values: &[f64],
    rule: BinWidthRule,
    density_samples: usize,
) -> HistogramSolution {
    let mut xs: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if xs.is_empty() {
        return HistogramSolution {
            rule_used: rule,
            bin_width: 0.0,
            bins: Vec::new(),
            total_count: 0,
            mean: 0.0,
            std_dev: 0.0,
            density_curve: Vec::new(),
        };
    }
    xs.sort_by(f64::total_cmp);

    let n = xs.len();
    let n_f = n as f64;
    let min_v = xs[0];
    let max_v = xs[n - 1];
    let range = (max_v - min_v).max(0.0);
    let mean = xs.iter().sum::<f64>() / n_f;
    let std_dev = if n > 1 {
        let var = xs.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / ((n - 1) as f64);
        var.sqrt()
    } else {
        0.0
    };
    let q1 = sorted_quantile(&xs, 0.25, QuartileMethod::Inclusive);
    let q3 = sorted_quantile(&xs, 0.75, QuartileMethod::Inclusive);
    let iqr = (q3 - q1).max(0.0);

    let effective_rule = match rule {
        BinWidthRule::Auto => {
            if iqr > 1e-12 {
                BinWidthRule::FreedmanDiaconis
            } else if std_dev > 1e-12 {
                BinWidthRule::Scott
            } else {
                BinWidthRule::Sturges
            }
        }
        other => other,
    };

    let (bin_count, bin_width, domain_start, domain_end) = if range <= 1e-12 {
        let w = match effective_rule {
            BinWidthRule::FixedWidth(fw) if fw.is_finite() && fw > 0.0 => fw,
            _ => 1.0,
        };
        (1usize, w, min_v - w * 0.5, min_v + w * 0.5)
    } else {
        match effective_rule {
            BinWidthRule::Sturges => {
                let k = ((n_f.log2().ceil() as usize) + 1).clamp(1, 200);
                (k, range / (k as f64), min_v, max_v)
            }
            BinWidthRule::Scott => {
                let h = if std_dev > 1e-12 {
                    3.49 * std_dev * n_f.powf(-1.0 / 3.0)
                } else {
                    range / (((n_f.log2().ceil() as usize) + 1).max(1) as f64)
                };
                let k = (range / h.max(1e-12)).ceil().clamp(1.0, 200.0) as usize;
                (k, range / (k as f64), min_v, max_v)
            }
            BinWidthRule::FreedmanDiaconis | BinWidthRule::Auto => {
                let h = if iqr > 1e-12 {
                    2.0 * iqr * n_f.powf(-1.0 / 3.0)
                } else if std_dev > 1e-12 {
                    3.49 * std_dev * n_f.powf(-1.0 / 3.0)
                } else {
                    range / (((n_f.log2().ceil() as usize) + 1).max(1) as f64)
                };
                let k = (range / h.max(1e-12)).ceil().clamp(1.0, 200.0) as usize;
                (k, range / (k as f64), min_v, max_v)
            }
            BinWidthRule::FixedWidth(fw) => {
                let w = if fw.is_finite() && fw > 1e-12 {
                    fw
                } else {
                    range
                };
                let k = (range / w).ceil().clamp(1.0, 200.0) as usize;
                (k, w, min_v, min_v + (k as f64) * w)
            }
            BinWidthRule::FixedCount(fc) => {
                let k = fc.clamp(1, 200);
                (k, range / (k as f64), min_v, max_v)
            }
        }
    };

    let mut counts = vec![0usize; bin_count];
    for &v in &xs {
        let idx = (((v - domain_start) / bin_width).floor() as isize)
            .clamp(0, (bin_count - 1) as isize) as usize;
        counts[idx] += 1;
    }

    let bins: Vec<HistogramBin> = counts
        .into_iter()
        .enumerate()
        .map(|(i, count)| {
            let start = domain_start + (i as f64) * bin_width;
            let end = if i + 1 == bin_count {
                domain_end
            } else {
                start + bin_width
            };
            let density = (count as f64) / (n_f * bin_width.max(1e-12));
            HistogramBin {
                start,
                end,
                count,
                density,
            }
        })
        .collect();

    // Smooth Gaussian KDE density curve using Silverman's rule-of-thumb bandwidth.
    let samples = density_samples.clamp(2, 256);
    let mut density_curve = Vec::with_capacity(samples);
    let bw = {
        let spread = if std_dev > 1e-12 && iqr > 1e-12 {
            std_dev.min(iqr / 1.34)
        } else if std_dev > 1e-12 {
            std_dev
        } else {
            bin_width * 0.5
        };
        (0.9 * spread * n_f.powf(-0.2)).max(bin_width * 0.25)
    };
    let norm_const = 1.0 / (n_f * bw * TAU.sqrt());
    let inv_2bw2 = 1.0 / (2.0 * bw * bw);

    for i in 0..samples {
        let t = (i as f64) / ((samples - 1) as f64);
        let x = domain_start + t * (domain_end - domain_start);
        let sum: f64 = xs
            .iter()
            .map(|&xi| {
                let d = x - xi;
                (-d * d * inv_2bw2).exp()
            })
            .sum();
        density_curve.push((x, sum * norm_const));
    }

    HistogramSolution {
        rule_used: effective_rule,
        bin_width,
        bins,
        total_count: n,
        mean,
        std_dev,
        density_curve,
    }
}

/// Visual configuration for [`render_histogram`].
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramConfig {
    pub title: Option<String>,
    pub rule: BinWidthRule,
    pub show_density_curve: bool,
    pub density_samples: usize,
    pub bar_color: Option<PaintColor>,
    pub curve_color: PaintColor,
}

impl Default for HistogramConfig {
    fn default() -> Self {
        Self {
            title: None,
            rule: BinWidthRule::Auto,
            show_density_curve: true,
            density_samples: 64,
            bar_color: None,
            curve_color: PaintColor::rgb(220, 38, 38),
        }
    }
}

/// Solve and render a Histogram + optional Gaussian KDE density curve into `PaintCommand`s.
pub fn render_histogram(
    values: &[f64],
    viewport: RectPx,
    config: &HistogramConfig,
    theme: &ChartTheme,
) -> (HistogramSolution, Vec<PaintCommand>) {
    let mut cmds = Vec::new();
    let plot = draw_chart_frame(&mut cmds, viewport, config.title.as_deref());
    let sol = solve_histogram(values, config.rule, config.density_samples);

    if sol.bins.is_empty() {
        return (sol, cmds);
    }

    let max_count = sol.bins.iter().map(|b| b.count).max().unwrap_or(1) as f64;
    let density_to_count = (sol.total_count as f64) * sol.bin_width;
    let max_curve_count = if config.show_density_curve {
        sol.density_curve
            .iter()
            .map(|&(_, d)| d * density_to_count)
            .fold(0.0_f64, f64::max)
    } else {
        0.0
    };
    let y_max = max_count.max(max_curve_count).max(1.0);
    let scale = solve_axis_scale(0.0, y_max, None, true, false, false);
    draw_y_axis_and_grid(&mut cmds, plot, &scale);

    let domain_start = sol.bins.first().map(|b| b.start).unwrap_or(0.0);
    let domain_end = sol.bins.last().map(|b| b.end).unwrap_or(1.0);
    let domain_span = (domain_end - domain_start).max(1e-12);

    let map_x = |x: f64| -> f64 { plot.x + ((x - domain_start) / domain_span) * plot.width };
    let map_y = |c: f64| -> f64 {
        let t = scale.value_to_norm_clamped(c).unwrap_or(0.0);
        plot.y + plot.height * (1.0 - t)
    };

    let fill_col = config
        .bar_color
        .unwrap_or_else(|| PaintColor::from(theme.series_color(0)));
    let border_col = fill_col.darken(0.28);
    let baseline_y = map_y(0.0);

    for (i, bin) in sol.bins.iter().enumerate() {
        let x0 = map_x(bin.start);
        let x1 = map_x(bin.end);
        let y_top = map_y(bin.count as f64);
        let rect = RectPx {
            x: x0,
            y: y_top.min(baseline_y),
            width: (x1 - x0).max(0.5),
            height: (baseline_y - y_top).abs().max(0.0),
        };
        if rect.height > 0.0 {
            cmds.push(PaintCommand::FillRect {
                rect,
                brush: PaintBrush::Solid(fill_col),
            });
            cmds.push(PaintCommand::StrokeRect {
                rect,
                stroke: StrokeStyle::solid(0.8),
                color: border_col,
            });
        }

        // X tick label (thin out if many bins)
        let label_stride = (sol.bins.len() / 8).max(1);
        if i % label_stride == 0 {
            let lbl = format_general(bin.start);
            let tw = estimate_text_width(&lbl, 8.0);
            cmds.push(make_text_cmd(
                x0 - tw * 0.5,
                plot.y + plot.height + 13.0,
                lbl,
                8.0,
                false,
                PaintColor::rgb(51, 65, 85),
            ));
        }
    }

    // Smooth density curve overlay
    if config.show_density_curve && sol.density_curve.len() >= 2 {
        let pts: Vec<(f64, f64)> = sol
            .density_curve
            .iter()
            .map(|&(x, d)| (map_x(x), map_y(d * density_to_count)))
            .collect();
        let path = VectorPath::from_polygon(&pts, false);
        cmds.push(PaintCommand::StrokePath {
            path,
            stroke: StrokeStyle {
                width: 2.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                ..StrokeStyle::solid(2.0)
            },
            color: config.curve_color,
        });
    }

    (sol, cmds)
}

// ============================================================================
// 3. Waterfall Chart (Running Totals + Positive/Negative/Subtotal/Total + Connectors)
// ============================================================================

/// Semantic category of a Waterfall bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaterfallKind {
    Increase,
    Decrease,
    Subtotal,
    Total,
}

/// Input entry for a Waterfall chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaterfallItem {
    pub label: String,
    /// Delta value for regular items, or optional opening value if index 0 is a Total.
    pub value: f64,
    pub is_subtotal: bool,
    pub is_total: bool,
}

impl WaterfallItem {
    pub fn delta(label: impl Into<String>, value: f64) -> Self {
        Self {
            label: label.into(),
            value,
            is_subtotal: false,
            is_total: false,
        }
    }

    pub fn subtotal(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: 0.0,
            is_subtotal: true,
            is_total: false,
        }
    }

    pub fn total(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: 0.0,
            is_subtotal: false,
            is_total: true,
        }
    }
}

/// Computed bar layout & exact running values for a Waterfall entry.
#[derive(Debug, Clone, PartialEq)]
pub struct WaterfallBarLayout {
    pub label: String,
    pub kind: WaterfallKind,
    pub delta: f64,
    pub start_value: f64,
    pub end_value: f64,
    pub rect: RectPx,
    pub color: PaintColor,
}

/// Visual configuration for [`render_waterfall`].
#[derive(Debug, Clone, PartialEq)]
pub struct WaterfallConfig {
    pub title: Option<String>,
    pub increase_color: PaintColor,
    pub decrease_color: PaintColor,
    pub subtotal_color: PaintColor,
    pub total_color: PaintColor,
    pub connector_color: PaintColor,
    pub show_connectors: bool,
    pub show_value_labels: bool,
}

impl Default for WaterfallConfig {
    fn default() -> Self {
        Self {
            title: None,
            increase_color: PaintColor::rgb(22, 163, 74), // Emerald green
            decrease_color: PaintColor::rgb(220, 38, 38), // Red
            subtotal_color: PaintColor::rgb(59, 130, 246), // Blue
            total_color: PaintColor::rgb(30, 41, 59),     // Slate navy
            connector_color: PaintColor::rgb(148, 163, 184),
            show_connectors: true,
            show_value_labels: true,
        }
    }
}

/// Compute running-total Waterfall bar intervals without rendering.
pub fn compute_waterfall_bars(
    items: &[WaterfallItem],
    plot: RectPx,
    config: &WaterfallConfig,
) -> (Vec<WaterfallBarLayout>, crate::ooxml_chart::axis::AxisScale) {
    let mut raw: Vec<(String, WaterfallKind, f64, f64, f64)> = Vec::with_capacity(items.len());
    let mut running = 0.0_f64;
    let mut min_v = 0.0_f64;
    let mut max_v = 0.0_f64;

    for (idx, item) in items.iter().enumerate() {
        let v = if item.value.is_finite() {
            item.value
        } else {
            0.0
        };
        let (kind, delta, start, end) = if item.is_total {
            if idx == 0 && v.abs() > 1e-12 {
                running = v;
            }
            (WaterfallKind::Total, running, 0.0, running)
        } else if item.is_subtotal {
            if idx == 0 && v.abs() > 1e-12 {
                running = v;
            }
            (WaterfallKind::Subtotal, running, 0.0, running)
        } else {
            let start = running;
            let end = running + v;
            running = end;
            let kind = if v >= 0.0 {
                WaterfallKind::Increase
            } else {
                WaterfallKind::Decrease
            };
            (kind, v, start, end)
        };

        min_v = min_v.min(start).min(end);
        max_v = max_v.max(start).max(end);
        raw.push((item.label.clone(), kind, delta, start, end));
    }

    let scale = solve_axis_scale(min_v, max_v, None, true, false, false);
    if raw.is_empty() {
        return (Vec::new(), scale);
    }

    let map_y = |val: f64| -> f64 {
        let t = scale.value_to_norm_clamped(val).unwrap_or(0.0);
        plot.y + plot.height * (1.0 - t)
    };

    let slot_w = plot.width / (raw.len() as f64);
    let bar_w = (slot_w * 0.56).clamp(6.0, 64.0);

    let bars = raw
        .into_iter()
        .enumerate()
        .map(|(i, (label, kind, delta, start_value, end_value))| {
            let cx = plot.x + (i as f64 + 0.5) * slot_w;
            let y0 = map_y(start_value);
            let y1 = map_y(end_value);
            let color = match kind {
                WaterfallKind::Increase => config.increase_color,
                WaterfallKind::Decrease => config.decrease_color,
                WaterfallKind::Subtotal => config.subtotal_color,
                WaterfallKind::Total => config.total_color,
            };
            WaterfallBarLayout {
                label,
                kind,
                delta,
                start_value,
                end_value,
                rect: RectPx {
                    x: cx - bar_w * 0.5,
                    y: y0.min(y1),
                    width: bar_w,
                    height: (y1 - y0).abs().max(1.0),
                },
                color,
            }
        })
        .collect();

    (bars, scale)
}

/// Compute layout and render a Waterfall chart with connector lines into `PaintCommand`s.
pub fn render_waterfall(
    items: &[WaterfallItem],
    viewport: RectPx,
    config: &WaterfallConfig,
) -> (Vec<WaterfallBarLayout>, Vec<PaintCommand>) {
    let mut cmds = Vec::new();
    let plot = draw_chart_frame(&mut cmds, viewport, config.title.as_deref());
    let (bars, scale) = compute_waterfall_bars(items, plot, config);
    if bars.is_empty() {
        return (bars, cmds);
    }

    draw_y_axis_and_grid(&mut cmds, plot, &scale);

    let map_y = |val: f64| -> f64 {
        let t = scale.value_to_norm_clamped(val).unwrap_or(0.0);
        plot.y + plot.height * (1.0 - t)
    };

    // Zero baseline if negative values exist
    if scale.min < 0.0 && scale.max > 0.0 {
        let y0 = map_y(0.0);
        cmds.push(PaintCommand::StrokeLine {
            x1: plot.x,
            y1: y0,
            x2: plot.x + plot.width,
            y2: y0,
            stroke: StrokeStyle::solid(1.0),
            color: PaintColor::rgb(71, 85, 105),
            border_style: BorderLineStyle::Solid,
        });
    }

    // Horizontal dashed connector lines between consecutive bars
    if config.show_connectors {
        for pair in bars.windows(2) {
            let left = &pair[0];
            let right = &pair[1];
            let cy = map_y(left.end_value);
            cmds.push(PaintCommand::StrokeLine {
                x1: left.rect.x + left.rect.width,
                y1: cy,
                x2: right.rect.x,
                y2: cy,
                stroke: StrokeStyle::dashed(0.9, vec![3.0, 2.0]),
                color: config.connector_color,
                border_style: BorderLineStyle::Dash,
            });
        }
    }

    // Bars + labels
    for bar in &bars {
        cmds.push(PaintCommand::FillRect {
            rect: bar.rect,
            brush: PaintBrush::Solid(bar.color),
        });
        cmds.push(PaintCommand::StrokeRect {
            rect: bar.rect,
            stroke: StrokeStyle::solid(0.8),
            color: bar.color.darken(0.25),
        });

        let cx = bar.rect.x + bar.rect.width * 0.5;
        if config.show_value_labels {
            let txt = match bar.kind {
                WaterfallKind::Increase => format!("+{}", format_general(bar.delta)),
                WaterfallKind::Decrease | WaterfallKind::Subtotal | WaterfallKind::Total => {
                    format_general(bar.delta)
                }
            };
            let tw = estimate_text_width(&txt, 8.0);
            let ly = if bar.end_value >= bar.start_value {
                (bar.rect.y - 4.0).max(plot.y + 8.0)
            } else {
                (bar.rect.y + bar.rect.height + 10.0).min(plot.y + plot.height - 2.0)
            };
            cmds.push(make_text_cmd(
                cx - tw * 0.5,
                ly,
                txt,
                8.0,
                matches!(bar.kind, WaterfallKind::Subtotal | WaterfallKind::Total),
                PaintColor::rgb(30, 41, 59),
            ));
        }

        if !bar.label.is_empty() {
            let tw = estimate_text_width(&bar.label, 8.5);
            cmds.push(make_text_cmd(
                cx - tw * 0.5,
                plot.y + plot.height + 14.0,
                bar.label.clone(),
                8.5,
                false,
                PaintColor::rgb(51, 65, 85),
            ));
        }
    }

    (bars, cmds)
}

// ============================================================================
// 4. Funnel Chart (Conversion-Rate Stage Trapezoids + Percentage Labels)
// ============================================================================

/// One stage in a conversion Funnel chart.
#[derive(Debug, Clone, PartialEq)]
pub struct FunnelStage {
    pub label: String,
    pub value: f64,
    pub color: Option<PaintColor>,
}

/// Solved trapezoid geometry & conversion rates for one Funnel stage.
#[derive(Debug, Clone, PartialEq)]
pub struct FunnelStageLayout {
    pub label: String,
    pub value: f64,
    /// Percentage relative to the initial (stage 0) value (`0..=100+`).
    pub pct_of_initial: f64,
    /// Step-over-step conversion rate relative to the previous stage (`100.0` for stage 0).
    pub conversion_from_prev: f64,
    pub top_left: (f64, f64),
    pub top_right: (f64, f64),
    pub bottom_right: (f64, f64),
    pub bottom_left: (f64, f64),
    pub color: PaintColor,
}

impl FunnelStageLayout {
    pub fn top_width(&self) -> f64 {
        (self.top_right.0 - self.top_left.0).max(0.0)
    }

    pub fn bottom_width(&self) -> f64 {
        (self.bottom_right.0 - self.bottom_left.0).max(0.0)
    }
}

/// Visual configuration for [`render_funnel`].
#[derive(Debug, Clone, PartialEq)]
pub struct FunnelConfig {
    pub title: Option<String>,
    pub stage_gap_px: f64,
    /// When `true`, each stage tapers smoothly to the width of the next stage.
    pub taper_to_next: bool,
    pub show_percentages: bool,
    pub show_values: bool,
}

impl Default for FunnelConfig {
    fn default() -> Self {
        Self {
            title: None,
            stage_gap_px: 3.0,
            taper_to_next: true,
            show_percentages: true,
            show_values: true,
        }
    }
}

/// Compute Funnel stage trapezoids and conversion percentages.
pub fn compute_funnel_layout(
    stages: &[FunnelStage],
    plot: RectPx,
    config: &FunnelConfig,
    theme: &ChartTheme,
) -> Vec<FunnelStageLayout> {
    if stages.is_empty() || plot.width <= 1.0 || plot.height <= 1.0 {
        return Vec::new();
    }

    let values: Vec<f64> = stages
        .iter()
        .map(|s| {
            if s.value.is_finite() {
                s.value.max(0.0)
            } else {
                0.0
            }
        })
        .collect();
    let max_val = values.iter().copied().fold(0.0_f64, f64::max).max(1e-12);
    let initial = values[0].max(1e-12);

    let n = stages.len();
    let gap = config.stage_gap_px.max(0.0);
    let total_gap = gap * ((n.saturating_sub(1)) as f64);
    let stage_h = ((plot.height - total_gap) / (n as f64)).max(2.0);
    let center_x = plot.x + plot.width * 0.5;
    let max_bar_w = plot.width * 0.88;

    let mut out = Vec::with_capacity(n);
    for (i, stage) in stages.iter().enumerate() {
        let v = values[i];
        let top_w = ((v / max_val) * max_bar_w).max(4.0);
        let bot_w = if config.taper_to_next && i + 1 < n {
            ((values[i + 1] / max_val) * max_bar_w).max(4.0)
        } else {
            top_w
        };

        let y0 = plot.y + (i as f64) * (stage_h + gap);
        let y1 = y0 + stage_h;
        let pct_of_initial = (v / initial) * 100.0;
        let conversion_from_prev = if i == 0 {
            100.0
        } else if values[i - 1] > 1e-12 {
            (v / values[i - 1]) * 100.0
        } else {
            0.0
        };
        let color = stage
            .color
            .unwrap_or_else(|| PaintColor::from(theme.series_color(i)));

        out.push(FunnelStageLayout {
            label: stage.label.clone(),
            value: v,
            pct_of_initial,
            conversion_from_prev,
            top_left: (center_x - top_w * 0.5, y0),
            top_right: (center_x + top_w * 0.5, y0),
            bottom_right: (center_x + bot_w * 0.5, y1),
            bottom_left: (center_x - bot_w * 0.5, y1),
            color,
        });
    }

    out
}

/// Compute layout and render a Funnel chart into `PaintCommand`s.
pub fn render_funnel(
    stages: &[FunnelStage],
    viewport: RectPx,
    config: &FunnelConfig,
    theme: &ChartTheme,
) -> (Vec<FunnelStageLayout>, Vec<PaintCommand>) {
    let mut cmds = Vec::new();
    let plot = draw_chart_frame(&mut cmds, viewport, config.title.as_deref());
    let layouts = compute_funnel_layout(stages, plot, config, theme);

    for st in &layouts {
        let poly = [st.top_left, st.top_right, st.bottom_right, st.bottom_left];
        let path = VectorPath::from_polygon(&poly, true);
        cmds.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(st.color),
        });
        cmds.push(PaintCommand::StrokePath {
            path,
            stroke: StrokeStyle::solid(0.9),
            color: st.color.darken(0.28),
        });

        let mid_x = 0.5 * (st.top_left.0 + st.top_right.0);
        let mid_y = 0.5 * (st.top_left.1 + st.bottom_left.1) + 3.0;

        let mut parts = Vec::new();
        if !st.label.is_empty() {
            parts.push(st.label.clone());
        }
        if config.show_values {
            parts.push(format_general(st.value));
        }
        if config.show_percentages {
            parts.push(format!("{:.1}%", st.pct_of_initial));
        }
        let text = parts.join(" · ");
        if !text.is_empty() {
            let tw = estimate_text_width(&text, 8.5);
            // Pick high-contrast text color based on perceived luminance of trapezoid fill
            let lum = 0.299 * (st.color.r as f64)
                + 0.587 * (st.color.g as f64)
                + 0.114 * (st.color.b as f64);
            let txt_col = if lum < 145.0 {
                PaintColor::WHITE
            } else {
                PaintColor::rgb(15, 23, 42)
            };
            cmds.push(make_text_cmd(
                mid_x - tw * 0.5,
                mid_y,
                text,
                8.5,
                true,
                txt_col,
            ));
        }
    }

    (layouts, cmds)
}

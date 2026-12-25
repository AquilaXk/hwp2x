//! Inline cell-sized Sparkline renderer (`Line`, `Column`, `WinLoss`) with high/low/first/last/
//! negative point markers and zero-axis line, emitting compact `paint::PaintCommand`s and
//! self-contained SVG strings for embedding inside HWP table cells.

use crate::paint::{
    BorderLineStyle, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, StrokeStyle,
    VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Sparkline visualization kind (matching OOXML `<x14:sparklineGroup type="..."/>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SparklineKind {
    #[default]
    Line,
    Column,
    WinLoss,
}

/// Point-highlight marker toggles for a Sparkline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SparklineMarkers {
    pub show_high: bool,
    pub show_low: bool,
    pub show_first: bool,
    pub show_last: bool,
    pub show_negative: bool,
    pub show_all_markers: bool,
}

impl SparklineMarkers {
    pub const fn all_key_points() -> Self {
        Self {
            show_high: true,
            show_low: true,
            show_first: true,
            show_last: true,
            show_negative: true,
            show_all_markers: false,
        }
    }
}

/// Color, stroke, and padding styling for an inline Sparkline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SparklineStyle {
    pub series_color: PaintColor,
    pub negative_color: PaintColor,
    pub high_color: PaintColor,
    pub low_color: PaintColor,
    pub first_color: PaintColor,
    pub last_color: PaintColor,
    pub axis_color: PaintColor,
    pub line_width: f64,
    pub marker_radius: f64,
    pub show_axis: bool,
    pub padding_x: f64,
    pub padding_y: f64,
    pub manual_min: Option<f64>,
    pub manual_max: Option<f64>,
    pub right_to_left: bool,
}

impl Default for SparklineStyle {
    fn default() -> Self {
        Self {
            series_color: PaintColor::rgb(37, 99, 235),   // Blue
            negative_color: PaintColor::rgb(220, 38, 38), // Red
            high_color: PaintColor::rgb(22, 163, 74),     // Green
            low_color: PaintColor::rgb(234, 88, 12),      // Orange
            first_color: PaintColor::rgb(124, 58, 237),   // Violet
            last_color: PaintColor::rgb(14, 116, 144),    // Teal
            axis_color: PaintColor::rgb(148, 163, 184),   // Slate gray
            line_width: 1.25,
            marker_radius: 2.2,
            show_axis: false,
            padding_x: 3.0,
            padding_y: 3.0,
            manual_min: None,
            manual_max: None,
            right_to_left: false,
        }
    }
}

/// Complete inline Sparkline specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SparklineSpec {
    pub kind: SparklineKind,
    pub values: Vec<Option<f64>>,
    pub markers: SparklineMarkers,
    pub style: SparklineStyle,
}

impl SparklineSpec {
    pub fn from_values(kind: SparklineKind, values: &[f64]) -> Self {
        Self {
            kind,
            values: values
                .iter()
                .map(|&v| if v.is_finite() { Some(v) } else { None })
                .collect(),
            markers: SparklineMarkers::default(),
            style: SparklineStyle::default(),
        }
    }
}

/// Analyzed key point indices & bounds for a Sparkline series.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SparklinePointStats {
    pub valid_count: usize,
    pub high_idx: Option<usize>,
    pub low_idx: Option<usize>,
    pub first_idx: Option<usize>,
    pub last_idx: Option<usize>,
    pub min_val: f64,
    pub max_val: f64,
}

/// Identify high, low, first, and last finite point indices and min/max range.
pub fn analyze_sparkline(values: &[Option<f64>]) -> SparklinePointStats {
    let mut valid_count = 0usize;
    let mut high_idx = None;
    let mut low_idx = None;
    let mut first_idx = None;
    let mut last_idx = None;
    let mut min_val = f64::INFINITY;
    let mut max_val = f64::NEG_INFINITY;

    for (i, opt) in values.iter().enumerate() {
        let Some(v) = opt.filter(|v| v.is_finite()) else {
            continue;
        };
        valid_count += 1;
        if first_idx.is_none() {
            first_idx = Some(i);
        }
        last_idx = Some(i);
        if v > max_val {
            max_val = v;
            high_idx = Some(i);
        }
        if v < min_val {
            min_val = v;
            low_idx = Some(i);
        }
    }

    if valid_count == 0 {
        min_val = 0.0;
        max_val = 0.0;
    }

    SparklinePointStats {
        valid_count,
        high_idx,
        low_idx,
        first_idx,
        last_idx,
        min_val,
        max_val,
    }
}

fn resolve_point_highlight(
    idx: usize,
    value: f64,
    stats: &SparklinePointStats,
    markers: &SparklineMarkers,
    style: &SparklineStyle,
) -> Option<PaintColor> {
    if markers.show_high && stats.high_idx == Some(idx) {
        Some(style.high_color)
    } else if markers.show_low && stats.low_idx == Some(idx) {
        Some(style.low_color)
    } else if markers.show_first && stats.first_idx == Some(idx) {
        Some(style.first_color)
    } else if markers.show_last && stats.last_idx == Some(idx) {
        Some(style.last_color)
    } else if markers.show_negative && value < 0.0 {
        Some(style.negative_color)
    } else if markers.show_all_markers {
        Some(style.series_color)
    } else {
        None
    }
}

/// Render an inline Sparkline inside `cell_rect` as compact [`PaintCommand`]s.
pub fn render_sparkline_commands(spec: &SparklineSpec, cell_rect: RectPx) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    if cell_rect.width <= 1.0 || cell_rect.height <= 1.0 || spec.values.is_empty() {
        return cmds;
    }

    let stats = analyze_sparkline(&spec.values);
    if stats.valid_count == 0 {
        return cmds;
    }

    let pad_x = spec.style.padding_x.max(0.0).min(cell_rect.width * 0.25);
    let pad_y = spec.style.padding_y.max(0.0).min(cell_rect.height * 0.25);
    let plot = RectPx {
        x: cell_rect.x + pad_x,
        y: cell_rect.y + pad_y,
        width: (cell_rect.width - 2.0 * pad_x).max(1.0),
        height: (cell_rect.height - 2.0 * pad_y).max(1.0),
    };

    let n = spec.values.len();
    let slot_index = |i: usize| -> usize {
        if spec.style.right_to_left {
            n - 1 - i
        } else {
            i
        }
    };

    match spec.kind {
        SparklineKind::Line => {
            let mut y_min = spec.style.manual_min.unwrap_or(stats.min_val);
            let mut y_max = spec.style.manual_max.unwrap_or(stats.max_val);
            if spec.style.show_axis {
                y_min = y_min.min(0.0);
                y_max = y_max.max(0.0);
            }
            let flat = (y_max - y_min).abs() <= 1e-12;
            let map_y = |v: f64| -> f64 {
                if flat {
                    plot.y + plot.height * 0.5
                } else {
                    let t = ((v - y_min) / (y_max - y_min)).clamp(0.0, 1.0);
                    plot.y + plot.height * (1.0 - t)
                }
            };
            let map_x = |i: usize| -> f64 {
                let s = slot_index(i);
                if n <= 1 {
                    plot.x + plot.width * 0.5
                } else {
                    plot.x + (s as f64) * plot.width / ((n - 1) as f64)
                }
            };

            // Zero axis line
            if spec.style.show_axis {
                let zy = map_y(0.0);
                cmds.push(PaintCommand::StrokeLine {
                    x1: plot.x,
                    y1: zy,
                    x2: plot.x + plot.width,
                    y2: zy,
                    stroke: StrokeStyle::solid(0.7),
                    color: spec.style.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
            }

            // Contiguous polyline runs separated by `None` gaps
            let mut run: Vec<(f64, f64)> = Vec::new();
            let flush_run = |run: &mut Vec<(f64, f64)>, cmds: &mut Vec<PaintCommand>| {
                if run.len() >= 2 {
                    let path = VectorPath::from_polygon(run, false);
                    cmds.push(PaintCommand::StrokePath {
                        path,
                        stroke: StrokeStyle {
                            width: spec.style.line_width.max(0.4),
                            cap: LineCap::Round,
                            join: LineJoin::Round,
                            ..StrokeStyle::solid(spec.style.line_width.max(0.4))
                        },
                        color: spec.style.series_color,
                    });
                } else if let Some(&(px, py)) = run.first() {
                    let r = spec.style.marker_radius.max(1.2);
                    cmds.push(PaintCommand::DrawEllipse {
                        cx: px,
                        cy: py,
                        rx: r,
                        ry: r,
                        fill: Some(PaintBrush::Solid(spec.style.series_color)),
                        stroke: None,
                    });
                }
                run.clear();
            };

            for (i, opt) in spec.values.iter().enumerate() {
                if let Some(v) = opt.filter(|v| v.is_finite()) {
                    run.push((map_x(i), map_y(v)));
                } else {
                    flush_run(&mut run, &mut cmds);
                }
            }
            flush_run(&mut run, &mut cmds);

            // Highlighted point markers
            let mr = spec
                .style
                .marker_radius
                .clamp(1.0, (plot.height * 0.35).max(1.2));
            for (i, opt) in spec.values.iter().enumerate() {
                let Some(v) = opt.filter(|v| v.is_finite()) else {
                    continue;
                };
                if let Some(mcol) =
                    resolve_point_highlight(i, v, &stats, &spec.markers, &spec.style)
                {
                    cmds.push(PaintCommand::DrawEllipse {
                        cx: map_x(i),
                        cy: map_y(v),
                        rx: mr,
                        ry: mr,
                        fill: Some(PaintBrush::Solid(mcol)),
                        stroke: Some((StrokeStyle::solid(0.5), PaintColor::WHITE)),
                    });
                }
            }
        }

        SparklineKind::Column => {
            let y_min = spec.style.manual_min.unwrap_or(stats.min_val.min(0.0));
            let y_max = spec.style.manual_max.unwrap_or(stats.max_val.max(0.0));
            let span = (y_max - y_min).max(1e-12);
            let map_y = |v: f64| -> f64 {
                let t = ((v - y_min) / span).clamp(0.0, 1.0);
                plot.y + plot.height * (1.0 - t)
            };
            let zero_y = map_y(0.0);

            if spec.style.show_axis || (y_min < 0.0 && y_max > 0.0) {
                cmds.push(PaintCommand::StrokeLine {
                    x1: plot.x,
                    y1: zero_y,
                    x2: plot.x + plot.width,
                    y2: zero_y,
                    stroke: StrokeStyle::solid(0.7),
                    color: spec.style.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
            }

            let slot_w = plot.width / (n as f64);
            let gap = (slot_w * 0.22).min(2.5);
            let bar_w = (slot_w - gap).max(1.0);

            for (i, opt) in spec.values.iter().enumerate() {
                let Some(v) = opt.filter(|v| v.is_finite()) else {
                    continue;
                };
                let s = slot_index(i);
                let bx = plot.x + (s as f64) * slot_w + gap * 0.5;
                let vy = map_y(v);
                let bar_top = vy.min(zero_y);
                let bar_h = (vy - zero_y)
                    .abs()
                    .max(if v.abs() > 1e-12 { 0.8 } else { 0.0 });
                if bar_h <= 0.0 {
                    continue;
                }
                let fill_col = resolve_point_highlight(i, v, &stats, &spec.markers, &spec.style)
                    .unwrap_or(spec.style.series_color);
                cmds.push(PaintCommand::FillRect {
                    rect: RectPx {
                        x: bx,
                        y: bar_top,
                        width: bar_w,
                        height: bar_h,
                    },
                    brush: PaintBrush::Solid(fill_col),
                });
            }
        }

        SparklineKind::WinLoss => {
            let mid_y = plot.y + plot.height * 0.5;
            let half_h = (plot.height * 0.44).max(1.0);

            if spec.style.show_axis {
                cmds.push(PaintCommand::StrokeLine {
                    x1: plot.x,
                    y1: mid_y,
                    x2: plot.x + plot.width,
                    y2: mid_y,
                    stroke: StrokeStyle::solid(0.7),
                    color: spec.style.axis_color,
                    border_style: BorderLineStyle::Solid,
                });
            }

            let slot_w = plot.width / (n as f64);
            let gap = (slot_w * 0.22).min(2.5);
            let bar_w = (slot_w - gap).max(1.0);

            for (i, opt) in spec.values.iter().enumerate() {
                let Some(v) = opt.filter(|v| v.is_finite()) else {
                    continue;
                };
                if v.abs() <= 1e-12 {
                    continue;
                }
                let s = slot_index(i);
                let bx = plot.x + (s as f64) * slot_w + gap * 0.5;
                let (by, default_col) = if v > 0.0 {
                    (mid_y - half_h, spec.style.series_color)
                } else {
                    (mid_y, spec.style.negative_color)
                };
                let fill_col = resolve_point_highlight(i, v, &stats, &spec.markers, &spec.style)
                    .unwrap_or(default_col);
                cmds.push(PaintCommand::FillRect {
                    rect: RectPx {
                        x: bx,
                        y: by,
                        width: bar_w,
                        height: half_h,
                    },
                    brush: PaintBrush::Solid(fill_col),
                });
            }
        }
    }

    cmds
}

/// Render an inline Sparkline directly into a compact self-contained SVG `<svg>...</svg>` string
/// suitable for embedding inside an HWP table cell.
pub fn render_sparkline_svg(spec: &SparklineSpec, width: f64, height: f64) -> String {
    let w = width.max(4.0);
    let h = height.max(4.0);
    let cmds = render_sparkline_commands(
        spec,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        },
    );
    paint_commands_to_compact_svg(&cmds, w, h)
}

/// Serialize a slice of [`PaintCommand`]s into a compact, deterministic standalone SVG string.
pub fn paint_commands_to_compact_svg(commands: &[PaintCommand], width: f64, height: f64) -> String {
    let w = width.max(1.0);
    let h = height.max(1.0);
    let mut svg = String::with_capacity(commands.len() * 64 + 96);
    let _ = write!(
        svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.2}" height="{h:.2}" viewBox="0 0 {w:.2} {h:.2}">"#
    );

    for cmd in commands {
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
                let dash_attr = if stroke.dash_array.is_empty() {
                    String::new()
                } else {
                    let joined: Vec<String> = stroke
                        .dash_array
                        .iter()
                        .map(|d| format!("{d:.1}"))
                        .collect();
                    format!(r#" stroke-dasharray="{}""#, joined.join(","))
                };
                let _ = write!(
                    svg,
                    r#"<line x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}" stroke="{}" stroke-width="{:.2}"{dash_attr}/>"#,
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
                let fill_str = match fill {
                    Some(PaintBrush::Solid(c)) => c.to_css(),
                    _ => "none".to_string(),
                };
                let stroke_attr = match stroke {
                    Some((st, sc)) => {
                        format!(
                            r#" stroke="{}" stroke-width="{:.2}""#,
                            sc.to_css(),
                            st.width
                        )
                    }
                    None => String::new(),
                };
                if (rx - ry).abs() <= 1e-6 {
                    let _ = write!(
                        svg,
                        r#"<circle cx="{cx:.2}" cy="{cy:.2}" r="{rx:.2}" fill="{fill_str}"{stroke_attr}/>"#
                    );
                } else {
                    let _ = write!(
                        svg,
                        r#"<ellipse cx="{cx:.2}" cy="{cy:.2}" rx="{rx:.2}" ry="{ry:.2}" fill="{fill_str}"{stroke_attr}/>"#
                    );
                }
            }
            PaintCommand::FillPath {
                path,
                brush: PaintBrush::Solid(c),
                ..
            } => {
                let d = path.to_svg_path_d();
                if !d.is_empty() {
                    let _ = write!(svg, r#"<path d="{d}" fill="{}"/>"#, c.to_css());
                }
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                let d = path.to_svg_path_d();
                if !d.is_empty() {
                    let _ = write!(
                        svg,
                        r#"<path d="{d}" fill="none" stroke="{}" stroke-width="{:.2}" stroke-linecap="round" stroke-linejoin="round"/>"#,
                        color.to_css(),
                        stroke.width
                    );
                }
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_size_px,
                bold,
                color,
                ..
            } => {
                let weight = if *bold { "bold" } else { "normal" };
                let escaped = escape_xml_text(text);
                let _ = write!(
                    svg,
                    r#"<text x="{x:.2}" y="{y:.2}" font-size="{font_size_px:.1}" font-weight="{weight}" fill="{}">{escaped}</text>"#,
                    color.to_css()
                );
            }
            _ => {}
        }
    }

    svg.push_str("</svg>");
    svg
}

fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

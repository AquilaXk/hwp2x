//! Vector `PaintOp` & standalone SVG renderer for all 18 OOXML DrawingML chart families,
//! combo dual-axis charts, 3D projections, trendlines, error bars, data labels, data tables,
//! and multi-position legends.

use crate::model::BorderLineKind;
use crate::ooxml_chart::axis::{
    AxisScale, format_excel_number_with_epoch, format_general, solve_axis_scale,
};
use crate::ooxml_chart::layout::{
    ChartLayout, LayoutRect, LegendSwatchKind, PlacedLabel, compute_chart_layout,
    estimate_text_width, resolve_label_collisions,
};
use crate::ooxml_chart::theme::{ChartTheme, blend_over, shade_color, tint_color};
use crate::ooxml_chart::trendline::{compute_error_bars, fit_trendline};
use crate::ooxml_chart::types::*;
use crate::paint::{HatchStyle, PaintOp, PathCmd};
use crate::units::ColorRef;

/// Render a [`ChartModel`] into vector [`PaintOp`]s inside `(x, y, width, height)`.
pub fn render_chart_model(
    model: &ChartModel,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Vec<PaintOp> {
    let mut ops = Vec::new();
    let w = width.max(40.0);
    let h = height.max(40.0);
    let theme = ChartTheme::for_model(model);
    let layout = compute_chart_layout(model, &theme, x, y, w, h);

    // 1. Outer chart background & border
    paint_shape_rect(
        &mut ops,
        layout.outer,
        &model.chart_sp_pr,
        &theme,
        Some(ColorRef::WHITE),
        Some((ColorRef::rgb(203, 213, 225), 0.8, BorderLineKind::Solid)),
    );

    // 2. Plot area background (for cartesian charts)
    let primary_family = model.primary_family();
    if !primary_family.is_pie_like()
        && primary_family != ChartFamily::Radar
        && (model.plot_sp_pr.fill.is_some() || model.plot_sp_pr.line.is_some())
    {
        paint_shape_rect(
            &mut ops,
            layout.plot_rect,
            &model.plot_sp_pr,
            &theme,
            None,
            None,
        );
    }

    // 3. Main chart title
    if let (Some(title_rect), Some(title_text)) = (layout.title_rect, model.effective_title()) {
        let title_spec = model.title.as_ref();
        let font_sz = title_spec
            .and_then(|t| t.font_size_pt)
            .unwrap_or(13.0)
            .clamp(8.0, 24.0);
        let bold = title_spec.map(|t| t.bold).unwrap_or(true);
        let color = title_spec
            .and_then(|t| t.color.as_ref())
            .map(|c| theme.resolve_color(c))
            .unwrap_or(ColorRef::rgb(15, 23, 42));
        let tw = estimate_text_width(&title_text, font_sz);
        let tx = (title_rect.x + (title_rect.w - tw) * 0.5).max(title_rect.x);
        ops.push(text_op(
            tx,
            title_rect.y + font_sz + 1.0,
            title_text,
            font_sz,
            bold,
            color,
            title_rect.w,
        ));
    }

    // 4. Dispatch main plot body
    if !model.plots.is_empty() {
        let mut pending_labels: Vec<PlacedLabel> = Vec::new();
        if model.plots.len() == 1 {
            let plot = &model.plots[0];
            match plot.family {
                ChartFamily::Pie | ChartFamily::Pie3D | ChartFamily::Doughnut => {
                    render_pie_family(model, plot, &layout, &theme, &mut ops, &mut pending_labels);
                }
                ChartFamily::OfPie => {
                    render_of_pie(model, plot, &layout, &theme, &mut ops, &mut pending_labels);
                }
                ChartFamily::Radar => {
                    render_radar(model, plot, &layout, &theme, &mut ops, &mut pending_labels);
                }
                ChartFamily::Surface | ChartFamily::Surface3D => {
                    render_surface(model, plot, &layout, &theme, &mut ops);
                }
                ChartFamily::Scatter | ChartFamily::Bubble => {
                    render_xy_plot(model, plot, &layout, &theme, &mut ops, &mut pending_labels);
                }
                ChartFamily::Bar | ChartFamily::Bar3D => {
                    render_horizontal_bar_family(
                        model,
                        plot,
                        &layout,
                        &theme,
                        &mut ops,
                        &mut pending_labels,
                    );
                }
                _ => {
                    render_vertical_cartesian_plots(
                        model,
                        &layout,
                        &theme,
                        &mut ops,
                        &mut pending_labels,
                    );
                }
            }
        } else {
            // Combo chart with multiple plots (supports primary + secondary dual axes)
            render_vertical_cartesian_plots(model, &layout, &theme, &mut ops, &mut pending_labels);
        }

        // Resolve label collisions & emit data labels + optional leader lines
        resolve_label_collisions(&mut pending_labels, layout.outer);
        for lbl in pending_labels {
            if lbl.leader_line {
                let target_x = if lbl.x > lbl.anchor_x {
                    lbl.x - 2.0
                } else {
                    lbl.x + lbl.w + 2.0
                };
                let target_y = lbl.y - lbl.h * 0.35;
                ops.push(PaintOp::StrokeLine {
                    x1: lbl.anchor_x,
                    y1: lbl.anchor_y,
                    x2: target_x,
                    y2: target_y,
                    width: 0.7,
                    color: ColorRef::rgb(100, 116, 139),
                    style: BorderLineKind::Solid,
                });
            }
            ops.push(text_op(
                lbl.x,
                lbl.y,
                lbl.text,
                lbl.font_size,
                lbl.bold,
                lbl.color,
                lbl.w + 8.0,
            ));
        }
    }

    // 5. Attached Data Table (`<c:dTable>`)
    if let (Some(dt_spec), Some(dt_rect)) = (&model.data_table, layout.data_table_rect) {
        render_data_table(model, dt_spec, dt_rect, &theme, &mut ops);
    }

    // 6. Legend (only when present in XML / not `legend_absent`)
    if let Some(leg) = &layout.legend {
        render_legend(model, leg, &theme, &mut ops);
    }

    ops
}

/// Alias matching the public API name requested for direct paint command rendering.
pub fn render_chart_to_paint_commands(
    model: &ChartModel,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Vec<PaintOp> {
    render_chart_model(model, x, y, width, height)
}

/// Render a [`ChartModel`] into a standalone SVG `<svg>` string.
pub fn render_chart_to_svg(model: &ChartModel, width: f64, height: f64) -> String {
    let ops = render_chart_model(model, 0.0, 0.0, width, height);
    paint_ops_to_svg(&ops, width, height)
}

/// Convert a slice of chart [`PaintOp`]s into a self-contained SVG string.
pub fn paint_ops_to_svg(ops: &[PaintOp], width: f64, height: f64) -> String {
    let mut defs = String::new();
    let mut body = String::new();
    let mut grad_id = 0usize;
    let mut clip_id = 0usize;
    let mut clip_depth = 0usize;

    for op in ops {
        match op {
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                body.push_str(&format!(
                    r#"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="{}"/>"#,
                    color.to_css_hex()
                ));
            }
            PaintOp::FillGradient {
                x,
                y,
                width,
                height,
                angle_deg,
                stops,
            } => {
                let id = format!("cg{grad_id}");
                grad_id += 1;
                let rad = angle_deg.to_radians();
                let x2 = (0.5 + 0.5 * rad.cos()) * 100.0;
                let y2 = (0.5 + 0.5 * rad.sin()) * 100.0;
                let x1 = 100.0 - x2;
                let y1 = 100.0 - y2;
                defs.push_str(&format!(
                    r#"<linearGradient id="{id}" x1="{x1:.1}%" y1="{y1:.1}%" x2="{x2:.1}%" y2="{y2:.1}%">"#
                ));
                for (pos, c) in stops {
                    defs.push_str(&format!(
                        r#"<stop offset="{:.1}%" stop-color="{}"/>"#,
                        pos * 100.0,
                        c.to_css_hex()
                    ));
                }
                defs.push_str("</linearGradient>");
                body.push_str(&format!(
                    r#"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="url(#{id})"/>"#
                ));
            }
            PaintOp::FillHatch {
                x,
                y,
                width,
                height,
                fg,
                bg,
                ..
            } => {
                let fill = bg.unwrap_or_else(|| blend_over(*fg, ColorRef::WHITE, 0.25));
                body.push_str(&format!(
                    r#"<rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" fill="{}"/>"#,
                    fill.to_css_hex()
                ));
            }
            PaintOp::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                style,
            } => {
                let dash = svg_dasharray(*style);
                body.push_str(&format!(
                    r#"<line x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}" stroke="{}" stroke-width="{width:.2}"{dash}/>"#,
                    color.to_css_hex()
                ));
            }
            PaintOp::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                stroke_width,
            } => {
                let f = fill
                    .map(ColorRef::to_css_hex)
                    .unwrap_or_else(|| "none".to_string());
                let s = stroke
                    .map(ColorRef::to_css_hex)
                    .unwrap_or_else(|| "none".to_string());
                body.push_str(&format!(
                    r#"<ellipse cx="{cx:.2}" cy="{cy:.2}" rx="{rx:.2}" ry="{ry:.2}" fill="{f}" stroke="{s}" stroke-width="{stroke_width:.2}"/>"#
                ));
            }
            PaintOp::FillPath { cmds, color } => {
                let d = path_cmds_to_svg_d(cmds);
                body.push_str(&format!(
                    r#"<path d="{d}" fill="{}" stroke="none"/>"#,
                    color.to_css_hex()
                ));
            }
            PaintOp::StrokePath { cmds, width, color } => {
                let d = path_cmds_to_svg_d(cmds);
                body.push_str(&format!(
                    r#"<path d="{d}" fill="none" stroke="{}" stroke-width="{width:.2}"/>"#,
                    color.to_css_hex()
                ));
            }
            PaintOp::TextRun {
                x,
                y,
                text,
                font_family,
                font_size_px,
                bold,
                color,
                ..
            } => {
                let weight = if *bold { " font-weight=\"700\"" } else { "" };
                body.push_str(&format!(
                    r#"<text x="{x:.2}" y="{y:.2}" font-family="{}" font-size="{font_size_px:.1}"{weight} fill="{}">{}</text>"#,
                    escape_svg(font_family),
                    color.to_css_hex(),
                    escape_svg(text)
                ));
            }
            PaintOp::RotatedTextRun {
                x,
                y,
                text,
                font_family,
                font_size_px,
                bold,
                color,
                angle_deg,
                ..
            } => {
                let weight = if *bold { " font-weight=\"700\"" } else { "" };
                body.push_str(&format!(
                    r#"<text x="{x:.2}" y="{y:.2}" transform="rotate({angle_deg:.1} {x:.2} {y:.2})" font-family="{}" font-size="{font_size_px:.1}"{weight} fill="{}">{}</text>"#,
                    escape_svg(font_family),
                    color.to_css_hex(),
                    escape_svg(text)
                ));
            }
            PaintOp::ClipRectPush {
                x,
                y,
                width,
                height,
            } => {
                let id = format!("cc{clip_id}");
                clip_id += 1;
                clip_depth += 1;
                defs.push_str(&format!(
                    r#"<clipPath id="{id}"><rect x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}"/></clipPath>"#
                ));
                body.push_str(&format!(r#"<g clip-path="url(#{id})">"#));
            }
            PaintOp::ClipPop if clip_depth > 0 => {
                clip_depth -= 1;
                body.push_str("</g>");
            }
            _ => {}
        }
    }
    while clip_depth > 0 {
        clip_depth -= 1;
        body.push_str("</g>");
    }

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width:.1}" height="{height:.1}" viewBox="0 0 {width:.1} {height:.1}"><defs>{defs}</defs>{body}</svg>"#
    )
}

fn path_cmds_to_svg_d(cmds: &[PathCmd]) -> String {
    let mut d = String::new();
    for cmd in cmds {
        match cmd {
            PathCmd::MoveTo { x, y } => d.push_str(&format!("M{x:.2} {y:.2} ")),
            PathCmd::LineTo { x, y } => d.push_str(&format!("L{x:.2} {y:.2} ")),
            PathCmd::QuadTo { x1, y1, x, y } => {
                d.push_str(&format!("Q{x1:.2} {y1:.2} {x:.2} {y:.2} "));
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                d.push_str(&format!("C{x1:.2} {y1:.2} {x2:.2} {y2:.2} {x:.2} {y:.2} "));
            }
            PathCmd::Close => d.push_str("Z "),
        }
    }
    d
}

fn svg_dasharray(style: BorderLineKind) -> &'static str {
    match style {
        BorderLineKind::Dash | BorderLineKind::LongDash => " stroke-dasharray=\"5,3\"",
        BorderLineKind::Dot | BorderLineKind::CircleDot => " stroke-dasharray=\"2,2\"",
        BorderLineKind::DashDot => " stroke-dasharray=\"6,2,2,2\"",
        BorderLineKind::DashDotDot => " stroke-dasharray=\"6,2,2,2,2,2\"",
        _ => "",
    }
}

fn escape_svg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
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

// ============================================================================
// Vertical Cartesian & Combo Renderer (Column, Column3D, Line, Line3D, Area, Area3D, Stock)
// ============================================================================

fn render_vertical_cartesian_plots(
    model: &ChartModel,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) {
    let pr = layout.plot_rect;
    let cat_count = total_category_count(model);
    let primary_val_ax = layout.primary_val_axis.and_then(|i| model.axes.get(i));
    let secondary_val_ax = layout.secondary_val_axis.and_then(|i| model.axes.get(i));
    let primary_cat_ax = layout.primary_cat_axis.and_then(|i| model.axes.get(i));

    // Compute value domain per axis group (0 = primary, 1 = secondary)
    let scale_primary = solve_group_value_scale(model, layout, 0, primary_val_ax, cat_count);
    let scale_secondary =
        if secondary_val_ax.is_some() || layout.bindings.iter().any(|b| b.axis_group == 1) {
            Some(solve_group_value_scale(
                model,
                layout,
                1,
                secondary_val_ax,
                cat_count,
            ))
        } else {
            None
        };

    // 3D room (back wall, floor, side wall) when primary plot is 3D
    let is_3d = model.plots.iter().any(|p| p.family.is_3d());
    let (dx3d, dy3d) = if is_3d {
        compute_3d_shear(model.view_3d.unwrap_or_default(), pr)
    } else {
        (0.0, 0.0)
    };
    if is_3d {
        paint_3d_room(ops, pr, dx3d, dy3d);
    }

    // Draw horizontal gridlines & primary Y axis (left)
    let primary_is_pct = model.plots.iter().enumerate().any(|(i, p)| {
        layout.bindings.get(i).is_none_or(|b| b.axis_group == 0)
            && p.grouping == ChartGrouping::PercentStacked
    });
    paint_vertical_value_axis(
        ops,
        pr,
        &scale_primary,
        primary_val_ax,
        AxisPos::Left,
        primary_is_pct,
        model.date_1904,
        theme,
        (dx3d, dy3d),
    );

    // Draw secondary Y axis (right) if present
    if let Some(sec_scale) = &scale_secondary {
        let sec_is_pct = model.plots.iter().enumerate().any(|(i, p)| {
            layout.bindings.get(i).is_some_and(|b| b.axis_group == 1)
                && p.grouping == ChartGrouping::PercentStacked
        });
        paint_vertical_value_axis(
            ops,
            pr,
            sec_scale,
            secondary_val_ax,
            AxisPos::Right,
            sec_is_pct,
            model.date_1904,
            theme,
            (0.0, 0.0),
        );
    }

    // Zero crossing baseline
    let zero_norm = scale_primary.value_to_norm_clamped(0.0).unwrap_or(0.0);
    let zero_y = pr.bottom() - pr.h * zero_norm;
    if !primary_cat_ax.is_some_and(|a| a.delete) {
        let axis_color = primary_cat_ax
            .and_then(|a| a.sp_pr.line.as_ref())
            .and_then(|l| theme.resolve_line_color(l))
            .unwrap_or(ColorRef::rgb(100, 116, 139));
        ops.push(PaintOp::StrokeLine {
            x1: pr.x,
            y1: zero_y,
            x2: pr.right(),
            y2: zero_y,
            width: if scale_primary.min < 0.0 { 1.1 } else { 0.9 },
            color: axis_color,
            style: BorderLineKind::Solid,
        });
    }

    // Category axis labels, ticks, multi-level headers, and category axis title
    let cat_reversed = primary_cat_ax.is_some_and(|a| a.orientation_reversed);
    let group_w = pr.w / (cat_count as f64);
    if model.data_table.is_none() {
        paint_bottom_category_axis(
            ops,
            model,
            pr,
            cat_count,
            group_w,
            primary_cat_ax,
            cat_reversed,
            theme,
        );
    }

    // Render each plot in document order against its bound axis scale
    let mut global_ser_offset = 0usize;
    for (pi, plot) in model.plots.iter().enumerate() {
        let group = layout.bindings.get(pi).map(|b| b.axis_group).unwrap_or(0);
        let scale = if group == 1 {
            scale_secondary.as_ref().unwrap_or(&scale_primary)
        } else {
            &scale_primary
        };
        let plot_zero_y = pr.bottom() - pr.h * scale.value_to_norm_clamped(0.0).unwrap_or(0.0);
        let val_to_y = |v: f64| -> Option<f64> {
            let t = scale.value_to_norm(v)?;
            Some(pr.bottom() - pr.h * t)
        };
        let cat_to_x = |ci: usize| -> f64 {
            let eff = if cat_reversed {
                cat_count.saturating_sub(1).saturating_sub(ci)
            } else {
                ci
            };
            pr.x + (eff as f64 + 0.5) * group_w
        };

        match plot.family {
            ChartFamily::Column | ChartFamily::Column3D => {
                render_column_plot(
                    model,
                    plot,
                    global_ser_offset,
                    pr,
                    group_w,
                    cat_count,
                    cat_reversed,
                    scale,
                    &val_to_y,
                    plot_zero_y,
                    (dx3d, dy3d),
                    theme,
                    ops,
                    labels,
                );
            }
            ChartFamily::Area | ChartFamily::Area3D => {
                render_area_plot(
                    model,
                    plot,
                    global_ser_offset,
                    pr,
                    cat_count,
                    &cat_to_x,
                    &val_to_y,
                    plot_zero_y,
                    (dx3d, dy3d),
                    theme,
                    ops,
                    labels,
                );
            }
            ChartFamily::Line | ChartFamily::Line3D => {
                render_line_plot(
                    model,
                    plot,
                    global_ser_offset,
                    pr,
                    cat_count,
                    &cat_to_x,
                    &val_to_y,
                    (dx3d, dy3d),
                    theme,
                    ops,
                    labels,
                );
            }
            ChartFamily::Stock => {
                render_stock_plot(
                    model,
                    plot,
                    global_ser_offset,
                    pr,
                    group_w,
                    cat_count,
                    &cat_to_x,
                    &val_to_y,
                    theme,
                    ops,
                );
            }
            _ => {}
        }

        // Render trendlines & error bars for every series in this plot
        for (si, ser) in plot.series.iter().enumerate() {
            let ser_color = resolve_series_color(ser, global_ser_offset + si, theme);
            let pts: Vec<(f64, f64)> = ser
                .values
                .iter()
                .enumerate()
                .filter_map(|(i, ov)| ov.map(|v| ((i + 1) as f64, v)))
                .collect();

            for tl in &ser.trendlines {
                if let Some(fitted) = fit_trendline(tl, &pts) {
                    let tl_color = tl
                        .sp_pr
                        .line
                        .as_ref()
                        .and_then(|l| theme.resolve_line_color(l))
                        .unwrap_or_else(|| shade_color(ser_color, 0.7));
                    let tl_width = tl.sp_pr.line.as_ref().map(|l| l.width_px).unwrap_or(1.4);
                    let tl_dash = tl
                        .sp_pr
                        .line
                        .as_ref()
                        .map(|l| l.dash)
                        .unwrap_or(BorderLineKind::Dash);
                    let map_x = |x_idx: f64| -> f64 {
                        let eff = if cat_reversed {
                            (cat_count as f64) - (x_idx - 0.5)
                        } else {
                            x_idx - 0.5
                        };
                        pr.x + eff * group_w
                    };
                    paint_trendline_curve(
                        ops, &fitted, tl, pr, &map_x, &val_to_y, tl_color, tl_width, tl_dash,
                    );
                }
            }

            for eb in &ser.err_bars {
                let deltas = compute_error_bars(eb, &ser.values);
                let eb_color = eb
                    .sp_pr
                    .line
                    .as_ref()
                    .and_then(|l| theme.resolve_line_color(l))
                    .unwrap_or(ColorRef::rgb(51, 65, 85));
                for (vi, opt_delta) in deltas.iter().enumerate() {
                    if let (Some((minus, plus)), Some(v)) =
                        (opt_delta, ser.values.get(vi).copied().flatten())
                    {
                        let px = cat_to_x(vi);
                        if let Some(py) = val_to_y(v) {
                            let y_hi = val_to_y(v + plus).unwrap_or(py);
                            let y_lo = val_to_y(v - minus).unwrap_or(py);
                            paint_vertical_error_bar(ops, px, py, y_hi, y_lo, eb, eb_color);
                        }
                    }
                }
            }
        }

        global_ser_offset += plot.series.len();
    }
}

#[allow(clippy::too_many_arguments)]
fn render_column_plot<F>(
    model: &ChartModel,
    plot: &PlotSpec,
    ser_offset: usize,
    pr: LayoutRect,
    group_w: f64,
    cat_count: usize,
    cat_reversed: bool,
    scale: &AxisScale,
    val_to_y: &F,
    zero_y: f64,
    shear_3d: (f64, f64),
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) where
    F: Fn(f64) -> Option<f64>,
{
    let ser_count = plot.series.len().max(1);
    let is_3d = plot.family == ChartFamily::Column3D;
    let is_pct = plot.grouping == ChartGrouping::PercentStacked;
    let gap_frac = (plot.gap_width / 100.0).clamp(0.0, 5.0);
    let overlap_frac = (plot.overlap / 100.0).clamp(-1.0, 1.0);

    match plot.grouping {
        ChartGrouping::Clustered => {
            let denom = (ser_count as f64) - ((ser_count.saturating_sub(1)) as f64) * overlap_frac
                + gap_frac;
            let bar_w = (group_w / denom.max(1.0)).max(2.0);
            let step_x = bar_w * (1.0 - overlap_frac);
            let cluster_w = bar_w + (ser_count.saturating_sub(1) as f64) * step_x;
            let start_offset = (group_w - cluster_w) * 0.5;

            for vi in 0..cat_count {
                let eff_ci = if cat_reversed {
                    cat_count.saturating_sub(1).saturating_sub(vi)
                } else {
                    vi
                };
                for (si, ser) in plot.series.iter().enumerate() {
                    let Some(raw_val) = ser.values.get(vi).copied().flatten() else {
                        continue;
                    };
                    let Some(y_val) = val_to_y(raw_val) else {
                        continue;
                    };
                    let top_y = y_val.min(zero_y);
                    let bh = (y_val - zero_y).abs().max(0.8);
                    let bx = pr.x + (eff_ci as f64) * group_w + start_offset + (si as f64) * step_x;
                    let color = resolve_point_color(plot, ser, ser_offset + si, vi, theme);
                    let style = point_shape_style(ser, vi);

                    if is_3d {
                        paint_3d_column(
                            ops,
                            bx,
                            top_y,
                            bar_w,
                            bh,
                            shear_3d.0 * 0.45,
                            shear_3d.1 * 0.45,
                            color,
                            plot.bar_shape,
                        );
                    } else {
                        paint_shape_rect(
                            ops,
                            LayoutRect::new(bx, top_y, bar_w, bh),
                            style,
                            theme,
                            Some(color),
                            None,
                        );
                    }

                    push_cartesian_data_label(
                        model,
                        plot,
                        ser,
                        vi,
                        raw_val,
                        None,
                        bx + bar_w * 0.5,
                        if raw_val >= 0.0 {
                            top_y - 3.0
                        } else {
                            top_y + bh + 9.0
                        },
                        top_y + bh * 0.5 + 3.0,
                        scale,
                        theme,
                        labels,
                    );
                }
            }
        }
        ChartGrouping::Stacked | ChartGrouping::PercentStacked => {
            let bar_w = (group_w / (1.0 + gap_frac * 0.5)).clamp(4.0, group_w * 0.85);
            let mut pos_acc = vec![0.0f64; cat_count];
            let mut neg_acc = vec![0.0f64; cat_count];
            let totals = if is_pct {
                plot_category_abs_totals(plot, cat_count)
            } else {
                Vec::new()
            };

            for (si, ser) in plot.series.iter().enumerate() {
                for vi in 0..cat_count {
                    let Some(raw_val) = ser.values.get(vi).copied().flatten() else {
                        continue;
                    };
                    let scaled = if is_pct {
                        (raw_val / totals[vi].max(1e-9)) * 100.0
                    } else {
                        raw_val
                    };
                    let (base, top) = if scaled >= 0.0 {
                        let b = pos_acc[vi];
                        pos_acc[vi] += scaled;
                        (b, pos_acc[vi])
                    } else {
                        let b = neg_acc[vi];
                        neg_acc[vi] += scaled;
                        (b, neg_acc[vi])
                    };
                    let (Some(y0), Some(y1)) = (val_to_y(base), val_to_y(top)) else {
                        continue;
                    };
                    let ry = y0.min(y1);
                    let rh = (y0 - y1).abs();
                    if rh < 0.25 {
                        continue;
                    }
                    let eff_ci = if cat_reversed {
                        cat_count.saturating_sub(1).saturating_sub(vi)
                    } else {
                        vi
                    };
                    let bx = pr.x + (eff_ci as f64) * group_w + (group_w - bar_w) * 0.5;
                    let color = resolve_point_color(plot, ser, ser_offset + si, vi, theme);
                    let style = point_shape_style(ser, vi);

                    if is_3d {
                        paint_3d_column(
                            ops,
                            bx,
                            ry,
                            bar_w,
                            rh,
                            shear_3d.0 * 0.45,
                            shear_3d.1 * 0.45,
                            color,
                            plot.bar_shape,
                        );
                    } else {
                        paint_shape_rect(
                            ops,
                            LayoutRect::new(bx, ry, bar_w, rh),
                            style,
                            theme,
                            Some(color),
                            None,
                        );
                    }

                    if rh >= 8.0 {
                        let pct = if is_pct { Some(scaled) } else { None };
                        push_cartesian_data_label(
                            model,
                            plot,
                            ser,
                            vi,
                            raw_val,
                            pct,
                            bx + bar_w * 0.5,
                            ry + rh * 0.5 + 3.0,
                            ry + rh * 0.5 + 3.0,
                            scale,
                            theme,
                            labels,
                        );
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_line_plot<F, G>(
    model: &ChartModel,
    plot: &PlotSpec,
    ser_offset: usize,
    pr: LayoutRect,
    cat_count: usize,
    cat_to_x: &G,
    val_to_y: &F,
    shear_3d: (f64, f64),
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) where
    F: Fn(f64) -> Option<f64>,
    G: Fn(usize) -> f64,
{
    let is_stacked = matches!(
        plot.grouping,
        ChartGrouping::Stacked | ChartGrouping::PercentStacked
    );
    let is_pct = plot.grouping == ChartGrouping::PercentStacked;
    let is_3d = plot.family == ChartFamily::Line3D;
    let totals = if is_pct {
        plot_category_abs_totals(plot, cat_count)
    } else {
        Vec::new()
    };
    let mut acc = vec![0.0f64; cat_count];

    // Precompute screen points for optional hiLowLines across series
    let mut per_cat_ys: Vec<Vec<f64>> = vec![Vec::new(); cat_count];

    for (si, ser) in plot.series.iter().enumerate() {
        let color = resolve_series_color(ser, ser_offset + si, theme);
        let line_suppressed = ser.sp_pr.line.as_ref().is_some_and(|l| l.no_fill);
        let line_width = ser.sp_pr.line.as_ref().map(|l| l.width_px).unwrap_or(2.0);
        let line_dash = ser
            .sp_pr
            .line
            .as_ref()
            .map(|l| l.dash)
            .unwrap_or(BorderLineKind::Solid);
        let smooth = ser.smooth.unwrap_or(plot.smooth);

        let mut segments: Vec<Vec<(usize, f64, f64, f64)>> = Vec::new();
        let mut cur_seg: Vec<(usize, f64, f64, f64)> = Vec::new();

        for vi in 0..cat_count {
            let opt_raw = ser.values.get(vi).copied().flatten();
            let raw_val = match (opt_raw, model.disp_blanks_as) {
                (Some(v), _) => v,
                (None, DispBlanksAs::Zero) => 0.0,
                (None, DispBlanksAs::Span) => continue,
                (None, DispBlanksAs::Gap) => {
                    if !cur_seg.is_empty() {
                        segments.push(std::mem::take(&mut cur_seg));
                    }
                    continue;
                }
            };
            let plot_val = if is_pct {
                let s = (raw_val / totals[vi].max(1e-9)) * 100.0;
                acc[vi] += s;
                acc[vi]
            } else if is_stacked {
                acc[vi] += raw_val;
                acc[vi]
            } else {
                raw_val
            };
            let Some(py) = val_to_y(plot_val) else {
                if !cur_seg.is_empty() {
                    segments.push(std::mem::take(&mut cur_seg));
                }
                continue;
            };
            let px = cat_to_x(vi);
            per_cat_ys[vi].push(py);
            cur_seg.push((vi, px, py, raw_val));
        }
        if !cur_seg.is_empty() {
            segments.push(cur_seg);
        }

        // Drop lines
        if let Some(dl_style) = &plot.drop_lines {
            let dl_col = dl_style
                .line
                .as_ref()
                .and_then(|l| theme.resolve_line_color(l))
                .unwrap_or(ColorRef::rgb(148, 163, 184));
            for seg in &segments {
                for &(_, px, py, _) in seg {
                    ops.push(PaintOp::StrokeLine {
                        x1: px,
                        y1: py,
                        x2: px,
                        y2: pr.bottom(),
                        width: 0.7,
                        color: dl_col,
                        style: BorderLineKind::Solid,
                    });
                }
            }
        }

        // Stroke segments (straight, Catmull-Rom smooth Bezier, or 3D ribbon)
        if !line_suppressed {
            for seg in &segments {
                if seg.len() < 2 {
                    continue;
                }
                let xy: Vec<(f64, f64)> = seg.iter().map(|&(_, x, y, _)| (x, y)).collect();
                if is_3d {
                    let dz_x = shear_3d.0 * 0.35;
                    let dz_y = shear_3d.1 * 0.35;
                    for w in xy.windows(2) {
                        let cmds = vec![
                            PathCmd::MoveTo {
                                x: w[0].0,
                                y: w[0].1,
                            },
                            PathCmd::LineTo {
                                x: w[1].0,
                                y: w[1].1,
                            },
                            PathCmd::LineTo {
                                x: w[1].0 + dz_x,
                                y: w[1].1 - dz_y,
                            },
                            PathCmd::LineTo {
                                x: w[0].0 + dz_x,
                                y: w[0].1 - dz_y,
                            },
                            PathCmd::Close,
                        ];
                        ops.push(PaintOp::FillPath {
                            cmds,
                            color: tint_color(color, 0.75),
                        });
                    }
                }
                if smooth && xy.len() >= 3 {
                    let cmds = catmull_rom_to_bezier_path(&xy);
                    ops.push(PaintOp::StrokePath {
                        cmds,
                        width: line_width,
                        color,
                    });
                } else {
                    for w in xy.windows(2) {
                        ops.push(PaintOp::StrokeLine {
                            x1: w[0].0,
                            y1: w[0].1,
                            x2: w[1].0,
                            y2: w[1].1,
                            width: line_width,
                            color,
                            style: line_dash,
                        });
                    }
                }
            }
        }

        // Markers & Data labels
        let default_sym = if plot.show_markers {
            auto_marker_symbol(ser_offset + si)
        } else {
            MarkerSymbol::None
        };
        let marker_sym = ser
            .marker
            .as_ref()
            .map(|m| match m.symbol {
                MarkerSymbol::Auto => auto_marker_symbol(ser_offset + si),
                other => other,
            })
            .unwrap_or(default_sym);
        let marker_radius = ser
            .marker
            .as_ref()
            .map(|m| (m.size * 0.55).clamp(2.0, 10.0))
            .unwrap_or(3.0);
        let marker_fill = ser
            .marker
            .as_ref()
            .and_then(|m| theme.resolve_shape_fill_color(&m.sp_pr))
            .unwrap_or(color);

        let dummy_scale = AxisScale {
            min: 0.0,
            max: 1.0,
            major_step: 1.0,
            minor_step: None,
            ticks: Vec::new(),
            minor_ticks: Vec::new(),
            log_base: None,
            reversed: false,
            disp_unit_divisor: 1.0,
            disp_unit_caption: None,
        };
        for seg in &segments {
            for &(vi, px, py, raw_val) in seg {
                if marker_sym != MarkerSymbol::None {
                    paint_marker(ops, px, py, marker_radius, marker_sym, marker_fill);
                }
                push_cartesian_data_label(
                    model,
                    plot,
                    ser,
                    vi,
                    raw_val,
                    None,
                    px,
                    py - 6.0,
                    py - 6.0,
                    &dummy_scale,
                    theme,
                    labels,
                );
            }
        }
    }

    // Hi-Low vertical connectors across series at each category
    if let Some(hl_style) = &plot.hi_low_lines {
        let hl_col = hl_style
            .line
            .as_ref()
            .and_then(|l| theme.resolve_line_color(l))
            .unwrap_or(ColorRef::rgb(71, 85, 105));
        for (vi, ys) in per_cat_ys.iter().enumerate() {
            if ys.len() >= 2 {
                let y_min = ys.iter().copied().fold(f64::INFINITY, f64::min);
                let y_max = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let px = cat_to_x(vi);
                ops.push(PaintOp::StrokeLine {
                    x1: px,
                    y1: y_min,
                    x2: px,
                    y2: y_max,
                    width: 1.0,
                    color: hl_col,
                    style: BorderLineKind::Solid,
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_area_plot<F, G>(
    model: &ChartModel,
    plot: &PlotSpec,
    ser_offset: usize,
    pr: LayoutRect,
    cat_count: usize,
    cat_to_x: &G,
    val_to_y: &F,
    zero_y: f64,
    shear_3d: (f64, f64),
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) where
    F: Fn(f64) -> Option<f64>,
    G: Fn(usize) -> f64,
{
    let is_stacked = matches!(
        plot.grouping,
        ChartGrouping::Stacked | ChartGrouping::PercentStacked
    );
    let is_pct = plot.grouping == ChartGrouping::PercentStacked;
    let is_3d = plot.family == ChartFamily::Area3D;
    let totals = if is_pct {
        plot_category_abs_totals(plot, cat_count)
    } else {
        Vec::new()
    };
    let mut prev_top = vec![0.0f64; cat_count];

    let dummy_scale = AxisScale {
        min: 0.0,
        max: 1.0,
        major_step: 1.0,
        minor_step: None,
        ticks: Vec::new(),
        minor_ticks: Vec::new(),
        log_base: None,
        reversed: false,
        disp_unit_divisor: 1.0,
        disp_unit_caption: None,
    };

    for (si, ser) in plot.series.iter().enumerate() {
        let base_color = resolve_series_color(ser, ser_offset + si, theme);
        let fill_color = blend_over(base_color, ColorRef::WHITE, 0.68);
        let n = ser.values.len().min(cat_count);
        if n == 0 {
            continue;
        }

        let mut top_pts = Vec::with_capacity(n);
        let mut bot_pts = Vec::with_capacity(n);
        for vi in 0..n {
            let raw_val = ser.values[vi].unwrap_or(0.0);
            let scaled = if is_pct {
                (raw_val / totals[vi].max(1e-9)) * 100.0
            } else {
                raw_val
            };
            let px = cat_to_x(vi);
            let (b_y, t_y) = if is_stacked {
                let b = prev_top[vi];
                let t = b + scaled;
                prev_top[vi] = t;
                (val_to_y(b).unwrap_or(zero_y), val_to_y(t).unwrap_or(zero_y))
            } else {
                (zero_y, val_to_y(scaled).unwrap_or(zero_y))
            };
            top_pts.push((vi, px, t_y, raw_val));
            bot_pts.push((px, b_y));
        }

        let mut fill_cmds = Vec::with_capacity(n * 2 + 2);
        let mut stroke_cmds = Vec::with_capacity(n);
        for (i, &(_, px, py, _)) in top_pts.iter().enumerate() {
            if i == 0 {
                fill_cmds.push(PathCmd::MoveTo { x: px, y: py });
                stroke_cmds.push(PathCmd::MoveTo { x: px, y: py });
            } else {
                fill_cmds.push(PathCmd::LineTo { x: px, y: py });
                stroke_cmds.push(PathCmd::LineTo { x: px, y: py });
            }
        }
        for &(px, py) in bot_pts.iter().rev() {
            fill_cmds.push(PathCmd::LineTo { x: px, y: py });
        }
        fill_cmds.push(PathCmd::Close);

        // 3D top ribbon extrusion
        if is_3d && top_pts.len() >= 2 {
            let dz_x = shear_3d.0 * 0.4;
            let dz_y = shear_3d.1 * 0.4;
            for w in top_pts.windows(2) {
                let cmds = vec![
                    PathCmd::MoveTo {
                        x: w[0].1,
                        y: w[0].2,
                    },
                    PathCmd::LineTo {
                        x: w[1].1,
                        y: w[1].2,
                    },
                    PathCmd::LineTo {
                        x: w[1].1 + dz_x,
                        y: w[1].2 - dz_y,
                    },
                    PathCmd::LineTo {
                        x: w[0].1 + dz_x,
                        y: w[0].2 - dz_y,
                    },
                    PathCmd::Close,
                ];
                ops.push(PaintOp::FillPath {
                    cmds,
                    color: tint_color(base_color, 0.65),
                });
            }
        }

        ops.push(PaintOp::FillPath {
            cmds: fill_cmds,
            color: fill_color,
        });
        ops.push(PaintOp::StrokePath {
            cmds: stroke_cmds,
            width: 1.8,
            color: base_color,
        });

        if plot.drop_lines.is_some() {
            for &(_, px, py, _) in &top_pts {
                ops.push(PaintOp::StrokeLine {
                    x1: px,
                    y1: py,
                    x2: px,
                    y2: pr.bottom(),
                    width: 0.6,
                    color: ColorRef::rgb(148, 163, 184),
                    style: BorderLineKind::Solid,
                });
            }
        }

        for &(vi, px, py, raw_val) in &top_pts {
            push_cartesian_data_label(
                model,
                plot,
                ser,
                vi,
                raw_val,
                None,
                px,
                py - 5.0,
                py - 5.0,
                &dummy_scale,
                theme,
                labels,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_stock_plot<F, G>(
    _model: &ChartModel,
    plot: &PlotSpec,
    _ser_offset: usize,
    pr: LayoutRect,
    group_w: f64,
    cat_count: usize,
    cat_to_x: &G,
    val_to_y: &F,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
) where
    F: Fn(f64) -> Option<f64>,
    G: Fn(usize) -> f64,
{
    let n_ser = plot.series.len();
    if n_ser < 3 {
        return;
    }

    // Series layout conventions:
    // 3 series: High(0), Low(1), Close(2) [HLC]
    // 4 series: Open(0), High(1), Low(2), Close(3) [OHLC]
    // 5 series: Volume(0), Open(1), High(2), Low(3), Close(4) [VOHLC]
    let (vol_ser, open_ser, high_ser, low_ser, close_ser) = match n_ser {
        3 => (
            None,
            None,
            &plot.series[0],
            &plot.series[1],
            &plot.series[2],
        ),
        4 => (
            None,
            Some(&plot.series[0]),
            &plot.series[1],
            &plot.series[2],
            &plot.series[3],
        ),
        _ => (
            Some(&plot.series[0]),
            Some(&plot.series[1]),
            &plot.series[2],
            &plot.series[3],
            &plot.series[4],
        ),
    };

    // Optional Volume bars in lower 25% of plot area for VOHLC
    if let Some(vol) = vol_ser {
        let max_vol = vol
            .values
            .iter()
            .flatten()
            .copied()
            .fold(0.0f64, f64::max)
            .max(1e-6);
        let vw = (group_w * 0.45).max(3.0);
        for vi in 0..cat_count {
            if let Some(vv) = vol.values.get(vi).copied().flatten() {
                let vh = (vv.abs() / max_vol) * (pr.h * 0.25);
                let px = cat_to_x(vi) - vw * 0.5;
                ops.push(PaintOp::FillRect {
                    x: px,
                    y: pr.bottom() - vh,
                    width: vw,
                    height: vh,
                    color: blend_over(theme.series_color(0), ColorRef::WHITE, 0.45),
                });
            }
        }
    }

    let hl_color = plot
        .hi_low_lines
        .as_ref()
        .and_then(|s| s.line.as_ref())
        .and_then(|l| theme.resolve_line_color(l))
        .unwrap_or(ColorRef::rgb(30, 41, 59));

    let up_gap = plot
        .up_down_bars
        .as_ref()
        .map(|u| u.gap_width)
        .unwrap_or(150.0);
    let candle_w = (group_w / (1.0 + up_gap / 100.0)).clamp(4.0, group_w * 0.6);

    let up_fill = plot
        .up_down_bars
        .as_ref()
        .and_then(|u| theme.resolve_shape_fill_color(&u.up_bars))
        .unwrap_or(ColorRef::WHITE);
    let down_fill = plot
        .up_down_bars
        .as_ref()
        .and_then(|u| theme.resolve_shape_fill_color(&u.down_bars))
        .unwrap_or(ColorRef::rgb(30, 41, 59));

    for vi in 0..cat_count {
        let px = cat_to_x(vi);
        let high = high_ser.values.get(vi).copied().flatten();
        let low = low_ser.values.get(vi).copied().flatten();
        let close = close_ser.values.get(vi).copied().flatten();
        let open = open_ser.and_then(|s| s.values.get(vi).copied().flatten());

        // High-Low vertical wick
        if let (Some(hv), Some(lv)) = (high, low)
            && let (Some(yh), Some(yl)) = (val_to_y(hv), val_to_y(lv))
        {
            ops.push(PaintOp::StrokeLine {
                x1: px,
                y1: yh,
                x2: px,
                y2: yl,
                width: 1.2,
                color: hl_color,
                style: BorderLineKind::Solid,
            });
        }

        // OHLC candlestick body (upBars / downBars)
        if let (Some(ov), Some(cv)) = (open, close)
            && let (Some(yo), Some(yc)) = (val_to_y(ov), val_to_y(cv))
        {
            let top = yo.min(yc);
            let ch = (yo - yc).abs().max(1.5);
            let fill = if cv >= ov { up_fill } else { down_fill };
            let rx = px - candle_w * 0.5;
            ops.push(PaintOp::FillRect {
                x: rx,
                y: top,
                width: candle_w,
                height: ch,
                color: fill,
            });
            ops.push(PaintOp::StrokePath {
                cmds: rect_path(rx, top, candle_w, ch),
                width: 1.0,
                color: hl_color,
            });
        } else if let Some(cv) = close
            && let Some(yc) = val_to_y(cv)
        {
            // HLC close tick / marker
            ops.push(PaintOp::StrokeLine {
                x1: px,
                y1: yc,
                x2: px + (candle_w * 0.5).max(4.0),
                y2: yc,
                width: 1.8,
                color: theme.series_color(2),
                style: BorderLineKind::Solid,
            });
        }
    }
}

// ============================================================================
// Horizontal Bar & Bar3D Renderer
// ============================================================================

fn render_horizontal_bar_family(
    model: &ChartModel,
    plot: &PlotSpec,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) {
    let pr = layout.plot_rect;
    let cat_count = total_category_count(model);
    let primary_val_ax = layout.primary_val_axis.and_then(|i| model.axes.get(i));
    let primary_cat_ax = layout.primary_cat_axis.and_then(|i| model.axes.get(i));
    let is_3d = plot.family == ChartFamily::Bar3D;
    let is_pct = plot.grouping == ChartGrouping::PercentStacked;

    let scale = solve_group_value_scale(model, layout, 0, primary_val_ax, cat_count);
    let (dx3d, dy3d) = if is_3d {
        compute_3d_shear(model.view_3d.unwrap_or_default(), pr)
    } else {
        (0.0, 0.0)
    };
    if is_3d {
        paint_3d_room(ops, pr, dx3d, dy3d);
    }

    let val_to_x = |v: f64| -> Option<f64> {
        let t = scale.value_to_norm(v)?;
        Some(pr.x + pr.w * t)
    };
    let zero_x = pr.x + pr.w * scale.value_to_norm_clamped(0.0).unwrap_or(0.0);

    // Vertical gridlines & bottom value axis ticks
    let num_fmt = primary_val_ax
        .and_then(|a| a.num_fmt.as_deref())
        .unwrap_or(if is_pct { "0%" } else { "General" });
    let val_deleted = primary_val_ax.is_some_and(|a| a.delete);
    let draw_grid =
        primary_val_ax.is_none_or(|a| a.major_gridlines.is_some()) || primary_val_ax.is_none();
    let grid_col = primary_val_ax
        .and_then(|a| a.major_gridlines.as_ref())
        .and_then(|g| g.line.as_ref())
        .and_then(|l| theme.resolve_line_color(l))
        .unwrap_or(ColorRef::rgb(226, 232, 240));

    for &tv in &scale.ticks {
        let Some(gx) = val_to_x(tv) else { continue };
        if draw_grid {
            ops.push(PaintOp::StrokeLine {
                x1: gx,
                y1: pr.y,
                x2: gx,
                y2: pr.bottom(),
                width: 0.6,
                color: grid_col,
                style: BorderLineKind::Solid,
            });
        }
        if !val_deleted && primary_val_ax.is_none_or(|a| a.tick_lbl_pos != TickLabelPos::None) {
            let disp = scale.display_value(tv);
            let lbl = if is_pct && num_fmt.eq_ignore_ascii_case("general") {
                format!("{disp:.0}%")
            } else {
                format_excel_number_with_epoch(
                    if is_pct && num_fmt.contains('%') {
                        disp / 100.0
                    } else {
                        disp
                    },
                    num_fmt,
                    model.date_1904,
                )
            };
            let lw = estimate_text_width(&lbl, 8.5);
            ops.push(text_op(
                gx - lw * 0.5,
                pr.bottom() + 13.0,
                lbl,
                8.5,
                false,
                ColorRef::rgb(100, 116, 139),
                lw + 8.0,
            ));
        }
    }

    // Zero baseline
    ops.push(PaintOp::StrokeLine {
        x1: zero_x,
        y1: pr.y,
        x2: zero_x,
        y2: pr.bottom(),
        width: if scale.min < 0.0 { 1.1 } else { 0.9 },
        color: ColorRef::rgb(100, 116, 139),
        style: BorderLineKind::Solid,
    });

    // Category labels along left axis (bottom-to-top by OOXML default unless reversed)
    let group_h = pr.h / (cat_count as f64);
    let cat_reversed = primary_cat_ax.is_some_and(|a| a.orientation_reversed);
    let cats = model.primary_categories();
    if !primary_cat_ax.is_some_and(|a| a.delete || a.tick_lbl_pos == TickLabelPos::None) {
        for ci in 0..cat_count {
            let eff = if cat_reversed {
                ci
            } else {
                cat_count.saturating_sub(1).saturating_sub(ci)
            };
            let cat = cats.get(ci).map(String::as_str).unwrap_or("");
            if !cat.is_empty() {
                let lw = estimate_text_width(cat, 8.5).min(pr.x - layout.outer.x - 10.0);
                ops.push(text_op(
                    (pr.x - lw - 6.0).max(layout.outer.x + 4.0),
                    pr.y + (eff as f64 + 0.5) * group_h + 3.0,
                    cat.to_string(),
                    8.5,
                    false,
                    ColorRef::rgb(51, 65, 85),
                    lw + 8.0,
                ));
            }
        }
    }

    // Value axis title at bottom
    if let Some(vt) = primary_val_ax.and_then(|a| a.title.as_ref())
        && !vt.text.trim().is_empty()
    {
        let tw = estimate_text_width(&vt.text, 8.5);
        ops.push(text_op(
            pr.center_x() - tw * 0.5,
            pr.bottom() + 26.0,
            vt.text.clone(),
            8.5,
            true,
            ColorRef::rgb(71, 85, 105),
            tw + 12.0,
        ));
    }

    let ser_count = plot.series.len().max(1);
    let gap_frac = (plot.gap_width / 100.0).clamp(0.0, 5.0);
    let overlap_frac = (plot.overlap / 100.0).clamp(-1.0, 1.0);

    match plot.grouping {
        ChartGrouping::Clustered => {
            let denom = (ser_count as f64) - ((ser_count.saturating_sub(1)) as f64) * overlap_frac
                + gap_frac;
            let bar_h = (group_h / denom.max(1.0)).max(2.0);
            let step_y = bar_h * (1.0 - overlap_frac);
            let cluster_h = bar_h + (ser_count.saturating_sub(1) as f64) * step_y;
            let start_off = (group_h - cluster_h) * 0.5;

            for vi in 0..cat_count {
                let eff = if cat_reversed {
                    vi
                } else {
                    cat_count.saturating_sub(1).saturating_sub(vi)
                };
                for (si, ser) in plot.series.iter().enumerate() {
                    let Some(raw_val) = ser.values.get(vi).copied().flatten() else {
                        continue;
                    };
                    let Some(vx) = val_to_x(raw_val) else {
                        continue;
                    };
                    let rx = vx.min(zero_x);
                    let rw = (vx - zero_x).abs().max(0.8);
                    let by = pr.y + (eff as f64) * group_h + start_off + (si as f64) * step_y;
                    let color = resolve_point_color(plot, ser, si, vi, theme);
                    let style = point_shape_style(ser, vi);

                    if is_3d {
                        paint_3d_column(
                            ops,
                            rx,
                            by,
                            rw,
                            bar_h,
                            dx3d * 0.4,
                            dy3d * 0.4,
                            color,
                            plot.bar_shape,
                        );
                    } else {
                        paint_shape_rect(
                            ops,
                            LayoutRect::new(rx, by, rw, bar_h),
                            style,
                            theme,
                            Some(color),
                            None,
                        );
                    }

                    push_cartesian_data_label(
                        model,
                        plot,
                        ser,
                        vi,
                        raw_val,
                        None,
                        if raw_val >= 0.0 {
                            rx + rw + 12.0
                        } else {
                            rx - 14.0
                        },
                        by + bar_h * 0.5 + 3.0,
                        by + bar_h * 0.5 + 3.0,
                        &scale,
                        theme,
                        labels,
                    );
                }
            }
        }
        ChartGrouping::Stacked | ChartGrouping::PercentStacked => {
            let bar_h = (group_h / (1.0 + gap_frac * 0.5)).clamp(4.0, group_h * 0.85);
            let mut pos_acc = vec![0.0f64; cat_count];
            let mut neg_acc = vec![0.0f64; cat_count];
            let totals = if is_pct {
                plot_category_abs_totals(plot, cat_count)
            } else {
                Vec::new()
            };

            for (si, ser) in plot.series.iter().enumerate() {
                for vi in 0..cat_count {
                    let Some(raw_val) = ser.values.get(vi).copied().flatten() else {
                        continue;
                    };
                    let scaled = if is_pct {
                        (raw_val / totals[vi].max(1e-9)) * 100.0
                    } else {
                        raw_val
                    };
                    let (base, top) = if scaled >= 0.0 {
                        let b = pos_acc[vi];
                        pos_acc[vi] += scaled;
                        (b, pos_acc[vi])
                    } else {
                        let b = neg_acc[vi];
                        neg_acc[vi] += scaled;
                        (b, neg_acc[vi])
                    };
                    let (Some(x0), Some(x1)) = (val_to_x(base), val_to_x(top)) else {
                        continue;
                    };
                    let rx = x0.min(x1);
                    let rw = (x1 - x0).abs();
                    if rw < 0.25 {
                        continue;
                    }
                    let eff = if cat_reversed {
                        vi
                    } else {
                        cat_count.saturating_sub(1).saturating_sub(vi)
                    };
                    let by = pr.y + (eff as f64) * group_h + (group_h - bar_h) * 0.5;
                    let color = resolve_point_color(plot, ser, si, vi, theme);
                    let style = point_shape_style(ser, vi);

                    if is_3d {
                        paint_3d_column(
                            ops,
                            rx,
                            by,
                            rw,
                            bar_h,
                            dx3d * 0.4,
                            dy3d * 0.4,
                            color,
                            plot.bar_shape,
                        );
                    } else {
                        paint_shape_rect(
                            ops,
                            LayoutRect::new(rx, by, rw, bar_h),
                            style,
                            theme,
                            Some(color),
                            None,
                        );
                    }

                    if rw >= 14.0 {
                        let pct = if is_pct { Some(scaled) } else { None };
                        push_cartesian_data_label(
                            model,
                            plot,
                            ser,
                            vi,
                            raw_val,
                            pct,
                            rx + rw * 0.5,
                            by + bar_h * 0.5 + 3.0,
                            by + bar_h * 0.5 + 3.0,
                            &scale,
                            theme,
                            labels,
                        );
                    }
                }
            }
        }
    }
}

// ============================================================================
// Pie, Pie3D, Doughnut & Of-Pie (Pie-of-Pie & Bar-of-Pie)
// ============================================================================

fn render_pie_family(
    model: &ChartModel,
    plot: &PlotSpec,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) {
    let pr = layout.plot_rect;
    let cx = pr.center_x();
    let cy = pr.center_y();
    let r_max = (pr.w.min(pr.h) * 0.42).max(16.0);
    let is_3d = plot.family == ChartFamily::Pie3D;
    let is_doughnut = plot.family == ChartFamily::Doughnut;

    let tilt = if is_3d {
        let rot_x = model
            .view_3d
            .map(|v| v.rot_x)
            .unwrap_or(30.0)
            .clamp(10.0, 80.0);
        (rot_x.to_radians().sin()).clamp(0.38, 0.85)
    } else {
        1.0
    };
    let extrude_h = if is_3d {
        (r_max * 0.22).clamp(6.0, 26.0)
    } else {
        0.0
    };

    let ring_count = if is_doughnut {
        plot.series.len().max(1)
    } else {
        1
    };
    let inner_ratio = if is_doughnut {
        f64::from(plot.hole_size.clamp(10, 90)) / 100.0
    } else {
        0.0
    };
    let ring_band = if is_doughnut {
        (r_max * (1.0 - inner_ratio)) / (ring_count as f64)
    } else {
        r_max
    };

    for (ring_i, ser) in plot.series.iter().take(ring_count).enumerate() {
        let r_in = if is_doughnut {
            r_max * inner_ratio + (ring_i as f64) * ring_band
        } else {
            0.0
        };
        let r_out = if is_doughnut {
            r_in + ring_band * 0.96
        } else {
            r_max
        };

        let vals: Vec<f64> = ser
            .values
            .iter()
            .map(|ov| ov.unwrap_or(0.0).abs())
            .collect();
        let sum: f64 = vals.iter().sum::<f64>();
        if sum <= 1e-12 {
            continue;
        }

        let start_rad = (plot.first_slice_ang - 90.0).to_radians();
        let mut slices = Vec::with_capacity(vals.len());
        let mut ang = start_rad;
        for (idx, &v) in vals.iter().enumerate() {
            let sweep = (v / sum) * std::f64::consts::TAU;
            let raw_val = ser.values.get(idx).copied().flatten().unwrap_or(0.0);
            let expl_pct = ser
                .data_points
                .iter()
                .find(|d| d.idx == idx)
                .and_then(|d| d.explosion)
                .or(ser.explosion)
                .unwrap_or(0.0);
            let expl_r = r_out * (expl_pct / 100.0).clamp(0.0, 0.45);
            let mid = ang + sweep * 0.5;
            let ox = cx + expl_r * mid.cos();
            let oy = cy + expl_r * mid.sin() * tilt;
            let color = resolve_point_color(plot, ser, ring_i, idx, theme);
            slices.push((idx, raw_val, v / sum * 100.0, ang, sweep, ox, oy, color));
            ang += sweep;
        }

        // 3D Pie: paint front lower-hemisphere extruded side walls STRICTLY BEFORE top faces
        if is_3d && extrude_h > 0.5 {
            for &(_, _, _, a0, sweep, ox, oy, color) in &slices {
                if sweep <= 1e-6 {
                    continue;
                }
                paint_pie_3d_wall(
                    ops,
                    ox,
                    oy,
                    r_out,
                    r_out * tilt,
                    extrude_h,
                    a0,
                    sweep,
                    shade_color(color, 0.72),
                );
            }
        }

        // Top pie/doughnut slice faces
        for &(idx, raw_val, pct, a0, sweep, ox, oy, color) in &slices {
            if sweep <= 1e-6 {
                continue;
            }
            let cmds = build_wedge_path(ox, oy, r_in, r_out, tilt, a0, sweep);
            ops.push(PaintOp::FillPath {
                cmds: cmds.clone(),
                color,
            });
            // Draw explicit slice border or crisp separator when exploded / doughnut
            let border = ser
                .data_points
                .iter()
                .find(|d| d.idx == idx)
                .and_then(|d| d.sp_pr.line.as_ref())
                .or(ser.sp_pr.line.as_ref());
            if let Some(ln) = border
                && let Some(lc) = theme.resolve_line_color(ln)
            {
                ops.push(PaintOp::StrokePath {
                    cmds,
                    width: ln.width_px,
                    color: lc,
                });
            } else if is_doughnut || slices.len() > 1 {
                ops.push(PaintOp::StrokePath {
                    cmds,
                    width: 0.7,
                    color: ColorRef::WHITE,
                });
            }

            // Data labels & optional leader lines
            let eff_cfg = effective_label_config(plot, ser, idx);
            if eff_cfg.any_enabled() {
                let text =
                    format_data_label_text(model, ser, idx, raw_val, Some(pct), None, &eff_cfg);
                if !text.is_empty() {
                    let mid = a0 + sweep * 0.5;
                    let outside = matches!(eff_cfg.pos, Some(DataLabelPos::OutsideEnd))
                        || eff_cfg.show_leader_lines;
                    let label_r = if outside {
                        r_out + 14.0
                    } else if r_in > 1.0 {
                        (r_out + r_in) * 0.5
                    } else {
                        r_out * 0.64
                    };
                    let lx_c = ox + label_r * mid.cos();
                    let ly_c = oy + label_r * mid.sin() * tilt;
                    let fsz = eff_cfg.font_size_pt.unwrap_or(8.0);
                    let lw = estimate_text_width(&text, fsz);
                    let lbl_col = eff_cfg
                        .text_color
                        .as_ref()
                        .map(|c| theme.resolve_color(c))
                        .unwrap_or(if outside {
                            ColorRef::rgb(30, 41, 59)
                        } else {
                            ColorRef::WHITE
                        });
                    labels.push(PlacedLabel {
                        x: lx_c - lw * 0.5,
                        y: ly_c + 3.0,
                        w: lw,
                        h: fsz + 2.0,
                        text,
                        color: lbl_col,
                        font_size: fsz,
                        bold: !outside || eff_cfg.bold,
                        anchor_x: ox + r_out * mid.cos(),
                        anchor_y: oy + r_out * mid.sin() * tilt,
                        leader_line: outside && eff_cfg.show_leader_lines,
                    });
                }
            }
        }
    }

    if is_doughnut {
        let r_hole = r_max * inner_ratio;
        ops.push(PaintOp::DrawEllipse {
            cx,
            cy,
            rx: r_hole,
            ry: r_hole,
            fill: Some(ColorRef::WHITE),
            stroke: Some(ColorRef::rgb(226, 232, 240)),
            stroke_width: 0.6,
        });
    }
}

fn render_of_pie(
    model: &ChartModel,
    plot: &PlotSpec,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) {
    let Some(ser) = plot.series.first() else {
        return;
    };
    let n = ser.values.len();
    if n < 3 {
        render_pie_family(model, plot, layout, theme, ops, labels);
        return;
    }

    let vals: Vec<f64> = ser.values.iter().map(|o| o.unwrap_or(0.0).abs()).collect();
    let total: f64 = vals.iter().sum::<f64>();
    if total <= 1e-12 {
        return;
    }

    // Determine which point indices belong to the secondary plot
    let mut secondary_indices: Vec<usize> = match plot.split_type {
        SplitType::Cust if !plot.cust_split.is_empty() => {
            plot.cust_split.iter().copied().filter(|&i| i < n).collect()
        }
        SplitType::Val => {
            let thresh = plot.split_pos.unwrap_or(0.0);
            vals.iter()
                .enumerate()
                .filter(|&(_, &v)| v < thresh)
                .map(|(i, _)| i)
                .collect()
        }
        SplitType::Percent => {
            let thresh = plot.split_pos.unwrap_or(10.0);
            vals.iter()
                .enumerate()
                .filter(|&(_, &v)| (v / total) * 100.0 < thresh)
                .map(|(i, _)| i)
                .collect()
        }
        SplitType::Cust | SplitType::Pos | SplitType::Auto => {
            let count = plot
                .split_pos
                .map(|v| v.round() as usize)
                .unwrap_or_else(|| (n / 3).max(2))
                .clamp(1, n - 1);
            ((n - count)..n).collect()
        }
    };
    if secondary_indices.is_empty() || secondary_indices.len() >= n {
        secondary_indices = ((n - 2)..n).collect();
    }

    let primary_indices: Vec<usize> = (0..n).filter(|i| !secondary_indices.contains(i)).collect();
    let other_sum: f64 = secondary_indices.iter().map(|&i| vals[i]).sum();

    let pr = layout.plot_rect;
    let r1 = (pr.h * 0.42).min(pr.w * 0.25).max(16.0);
    let r2 = (r1 * (plot.second_pie_size / 100.0).clamp(0.35, 1.0)).max(12.0);
    let cx1 = pr.x + pr.w * 0.30;
    let cy1 = pr.center_y();
    let cx2 = pr.x + pr.w * 0.76;
    let cy2 = pr.center_y();

    // Center the aggregate "Other" slice on the right-hand side (angle 0)
    let other_sweep = (other_sum / total) * std::f64::consts::TAU;
    let other_start = -other_sweep * 0.5;
    let other_end = other_sweep * 0.5;

    // Paint aggregate "Other" slice
    let other_color = ColorRef::rgb(148, 163, 184);
    let other_cmds = build_wedge_path(cx1, cy1, 0.0, r1, 1.0, other_start, other_sweep);
    ops.push(PaintOp::FillPath {
        cmds: other_cmds.clone(),
        color: other_color,
    });
    ops.push(PaintOp::StrokePath {
        cmds: other_cmds,
        width: 0.8,
        color: ColorRef::WHITE,
    });

    // Paint remaining primary slices clockwise from `other_end`
    let mut ang = other_end;
    for &idx in &primary_indices {
        let sweep = (vals[idx] / total) * std::f64::consts::TAU;
        if sweep <= 1e-6 {
            continue;
        }
        let color = resolve_point_color(plot, ser, 0, idx, theme);
        let cmds = build_wedge_path(cx1, cy1, 0.0, r1, 1.0, ang, sweep);
        ops.push(PaintOp::FillPath {
            cmds: cmds.clone(),
            color,
        });
        ops.push(PaintOp::StrokePath {
            cmds,
            width: 0.8,
            color: ColorRef::WHITE,
        });
        ang += sweep;
    }

    // Secondary plot: either Pie-of-Pie or Bar-of-Pie
    let (top_tx, top_ty, bot_tx, bot_ty) = match plot.of_pie_type {
        OfPieType::Pie => {
            let mut s_ang = -std::f64::consts::FRAC_PI_2;
            let denom = other_sum.max(1e-9);
            for &idx in &secondary_indices {
                let sweep = (vals[idx] / denom) * std::f64::consts::TAU;
                if sweep <= 1e-6 {
                    continue;
                }
                let color = resolve_point_color(plot, ser, 0, idx, theme);
                let cmds = build_wedge_path(cx2, cy2, 0.0, r2, 1.0, s_ang, sweep);
                ops.push(PaintOp::FillPath {
                    cmds: cmds.clone(),
                    color,
                });
                ops.push(PaintOp::StrokePath {
                    cmds,
                    width: 0.8,
                    color: ColorRef::WHITE,
                });
                s_ang += sweep;
            }
            (cx2, cy2 - r2, cx2, cy2 + r2)
        }
        OfPieType::Bar => {
            let bar_w = (r2 * 0.9).max(16.0);
            let bar_h = r2 * 2.0;
            let bx = cx2 - bar_w * 0.5;
            let mut cur_y = cy2 - r2;
            let denom = other_sum.max(1e-9);
            for &idx in &secondary_indices {
                let sh = (vals[idx] / denom) * bar_h;
                let color = resolve_point_color(plot, ser, 0, idx, theme);
                ops.push(PaintOp::FillRect {
                    x: bx,
                    y: cur_y,
                    width: bar_w,
                    height: sh,
                    color,
                });
                ops.push(PaintOp::StrokePath {
                    cmds: rect_path(bx, cur_y, bar_w, sh),
                    width: 0.7,
                    color: ColorRef::WHITE,
                });
                cur_y += sh;
            }
            (bx, cy2 - r2, bx, cy2 + r2)
        }
    };

    // Connecting `serLines` between primary aggregate slice and secondary plot
    if plot.has_ser_lines
        || plot.of_pie_type == OfPieType::Pie
        || plot.of_pie_type == OfPieType::Bar
    {
        let line_col = plot
            .ser_lines_style
            .line
            .as_ref()
            .and_then(|l| theme.resolve_line_color(l))
            .unwrap_or(ColorRef::rgb(100, 116, 139));
        let p_top_x = cx1 + r1 * other_start.cos();
        let p_top_y = cy1 + r1 * other_start.sin();
        let p_bot_x = cx1 + r1 * other_end.cos();
        let p_bot_y = cy1 + r1 * other_end.sin();
        ops.push(PaintOp::StrokeLine {
            x1: p_top_x,
            y1: p_top_y,
            x2: top_tx,
            y2: top_ty,
            width: 0.9,
            color: line_col,
            style: BorderLineKind::Solid,
        });
        ops.push(PaintOp::StrokeLine {
            x1: p_bot_x,
            y1: p_bot_y,
            x2: bot_tx,
            y2: bot_ty,
            width: 0.9,
            color: line_col,
            style: BorderLineKind::Solid,
        });
    }
}

// ============================================================================
// Scatter & Bubble Charts
// ============================================================================

fn render_xy_plot(
    model: &ChartModel,
    plot: &PlotSpec,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) {
    let pr = layout.plot_rect;
    let x_ax = layout.primary_cat_axis.and_then(|i| model.axes.get(i));
    let y_ax = layout.primary_val_axis.and_then(|i| model.axes.get(i));
    let is_bubble = plot.family == ChartFamily::Bubble;

    let (mut x_min, mut x_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y_min, mut y_max) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut max_bubble = 0.0f64;

    for ser in &plot.series {
        for (i, ov) in ser.values.iter().enumerate() {
            let Some(yv) = *ov else { continue };
            let xv = ser
                .x_values
                .get(i)
                .copied()
                .flatten()
                .unwrap_or((i + 1) as f64);
            x_min = x_min.min(xv);
            x_max = x_max.max(xv);
            y_min = y_min.min(yv);
            y_max = y_max.max(yv);
            if let Some(bs) = ser.bubble_sizes.get(i).copied().flatten() {
                max_bubble = max_bubble.max(bs.abs());
            }
        }
    }
    if !x_min.is_finite() {
        x_min = 0.0;
        x_max = 1.0;
    }
    if !y_min.is_finite() {
        y_min = 0.0;
        y_max = 1.0;
    }

    let x_scale = solve_axis_scale(x_min, x_max, x_ax, false, false, false);
    let y_scale = solve_axis_scale(y_min, y_max, y_ax, false, false, false);

    let map_x = |v: f64| -> Option<f64> { Some(pr.x + pr.w * x_scale.value_to_norm(v)?) };
    let map_y = |v: f64| -> Option<f64> { Some(pr.bottom() - pr.h * y_scale.value_to_norm(v)?) };

    // Y axis & horizontal gridlines
    paint_vertical_value_axis(
        ops,
        pr,
        &y_scale,
        y_ax,
        AxisPos::Left,
        false,
        model.date_1904,
        theme,
        (0.0, 0.0),
    );

    // X axis & vertical gridlines
    let x_fmt = x_ax.and_then(|a| a.num_fmt.as_deref()).unwrap_or("General");
    let x_deleted = x_ax.is_some_and(|a| a.delete);
    for &xv in &x_scale.ticks {
        let Some(gx) = map_x(xv) else { continue };
        ops.push(PaintOp::StrokeLine {
            x1: gx,
            y1: pr.y,
            x2: gx,
            y2: pr.bottom(),
            width: 0.6,
            color: ColorRef::rgb(226, 232, 240),
            style: BorderLineKind::Solid,
        });
        if !x_deleted && x_ax.is_none_or(|a| a.tick_lbl_pos != TickLabelPos::None) {
            let lbl =
                format_excel_number_with_epoch(x_scale.display_value(xv), x_fmt, model.date_1904);
            let lw = estimate_text_width(&lbl, 8.5);
            ops.push(text_op(
                gx - lw * 0.5,
                pr.bottom() + 13.0,
                lbl,
                8.5,
                false,
                ColorRef::rgb(100, 116, 139),
                lw + 8.0,
            ));
        }
    }

    // X axis title
    if let Some(xt) = x_ax.and_then(|a| a.title.as_ref())
        && !xt.text.trim().is_empty()
    {
        let tw = estimate_text_width(&xt.text, 8.5);
        ops.push(text_op(
            pr.center_x() - tw * 0.5,
            pr.bottom() + 26.0,
            xt.text.clone(),
            8.5,
            true,
            ColorRef::rgb(71, 85, 105),
            tw + 12.0,
        ));
    }

    // Zero baselines
    if let Some(zy) = map_y(0.0)
        && zy >= pr.y - 0.5
        && zy <= pr.bottom() + 0.5
    {
        ops.push(PaintOp::StrokeLine {
            x1: pr.x,
            y1: zy,
            x2: pr.right(),
            y2: zy,
            width: 1.0,
            color: ColorRef::rgb(100, 116, 139),
            style: BorderLineKind::Solid,
        });
    }
    if let Some(zx) = map_x(0.0)
        && zx >= pr.x - 0.5
        && zx <= pr.right() + 0.5
    {
        ops.push(PaintOp::StrokeLine {
            x1: zx,
            y1: pr.y,
            x2: zx,
            y2: pr.bottom(),
            width: 1.0,
            color: ColorRef::rgb(100, 116, 139),
            style: BorderLineKind::Solid,
        });
    }

    let max_r = (pr.w.min(pr.h) * 0.14 * (plot.bubble_scale / 100.0)).clamp(6.0, 36.0);

    for (si, ser) in plot.series.iter().enumerate() {
        let color = resolve_series_color(ser, si, theme);
        type XySegPt = (usize, f64, f64, f64, f64, Option<f64>);
        let mut segments: Vec<Vec<XySegPt>> = Vec::new();
        let mut cur = Vec::new();

        for (i, ov) in ser.values.iter().enumerate() {
            let opt_x = if ser.x_values.is_empty() {
                Some((i + 1) as f64)
            } else {
                ser.x_values.get(i).copied().flatten()
            };
            let (Some(xv), Some(yv)) = (opt_x, *ov) else {
                if !cur.is_empty() {
                    segments.push(std::mem::take(&mut cur));
                }
                continue;
            };
            let (Some(px), Some(py)) = (map_x(xv), map_y(yv)) else {
                if !cur.is_empty() {
                    segments.push(std::mem::take(&mut cur));
                }
                continue;
            };
            let bsz = ser.bubble_sizes.get(i).copied().flatten();
            cur.push((i, px, py, xv, yv, bsz));
        }
        if !cur.is_empty() {
            segments.push(cur);
        }

        // Scatter connecting lines (straight or smooth)
        if !is_bubble && plot.scatter_style.draws_line() {
            let smooth = ser.smooth.unwrap_or(plot.scatter_style.is_smooth());
            let lw = ser.sp_pr.line.as_ref().map(|l| l.width_px).unwrap_or(1.6);
            let dash = ser
                .sp_pr
                .line
                .as_ref()
                .map(|l| l.dash)
                .unwrap_or(BorderLineKind::Solid);
            for seg in &segments {
                if seg.len() < 2 {
                    continue;
                }
                let xy: Vec<(f64, f64)> =
                    seg.iter().map(|&(_, px, py, _, _, _)| (px, py)).collect();
                if smooth && xy.len() >= 3 {
                    ops.push(PaintOp::StrokePath {
                        cmds: catmull_rom_to_bezier_path(&xy),
                        width: lw,
                        color,
                    });
                } else {
                    for w in xy.windows(2) {
                        ops.push(PaintOp::StrokeLine {
                            x1: w[0].0,
                            y1: w[0].1,
                            x2: w[1].0,
                            y2: w[1].1,
                            width: lw,
                            color,
                            style: dash,
                        });
                    }
                }
            }
        }

        // Points / Bubbles + Data Labels
        let sym = ser
            .marker
            .as_ref()
            .map(|m| match m.symbol {
                MarkerSymbol::Auto => MarkerSymbol::Circle,
                other => other,
            })
            .unwrap_or(if plot.scatter_style.draws_marker() {
                MarkerSymbol::Circle
            } else {
                MarkerSymbol::None
            });

        for seg in &segments {
            for &(idx, px, py, xv, yv, bsz) in seg {
                if is_bubble {
                    let b = bsz.unwrap_or(1.0);
                    if b < 0.0 && !plot.show_neg_bubbles {
                        continue;
                    }
                    let ratio = if max_bubble > 1e-9 {
                        match plot.size_represents {
                            BubbleSizeRepresents::Area => (b.abs() / max_bubble).sqrt(),
                            BubbleSizeRepresents::Width => b.abs() / max_bubble,
                        }
                    } else {
                        0.5
                    };
                    let r = (ratio * max_r).max(3.5);
                    let fill = if b < 0.0 {
                        Some(ColorRef::WHITE)
                    } else {
                        Some(blend_over(color, ColorRef::WHITE, 0.72))
                    };
                    ops.push(PaintOp::DrawEllipse {
                        cx: px,
                        cy: py,
                        rx: r,
                        ry: r,
                        fill,
                        stroke: Some(color),
                        stroke_width: if b < 0.0 { 1.4 } else { 1.0 },
                    });
                } else if sym != MarkerSymbol::None {
                    paint_marker(ops, px, py, 3.4, sym, color);
                }

                let cfg = effective_label_config(plot, ser, idx);
                if cfg.any_enabled() {
                    let lbl = if is_bubble && cfg.show_bubble_size && !cfg.show_val {
                        format_general(bsz.unwrap_or(0.0))
                    } else if !is_bubble && cfg.show_val && !cfg.show_cat_name && !cfg.show_ser_name
                    {
                        format!("({}, {})", format_general(xv), format_general(yv))
                    } else {
                        format_data_label_text(model, ser, idx, yv, None, bsz, &cfg)
                    };
                    let fsz = cfg.font_size_pt.unwrap_or(7.5);
                    let lw = estimate_text_width(&lbl, fsz);
                    labels.push(PlacedLabel {
                        x: px + 5.0,
                        y: py - 4.0,
                        w: lw,
                        h: fsz + 2.0,
                        text: lbl,
                        color: ColorRef::rgb(30, 41, 59),
                        font_size: fsz,
                        bold: cfg.bold,
                        anchor_x: px,
                        anchor_y: py,
                        leader_line: false,
                    });
                }
            }
        }

        // Trendlines & Error bars on XY series
        let raw_pts: Vec<(f64, f64)> = segments
            .iter()
            .flatten()
            .map(|&(_, _, _, xv, yv, _)| (xv, yv))
            .collect();
        for tl in &ser.trendlines {
            if let Some(fitted) = fit_trendline(tl, &raw_pts) {
                let tl_col = tl
                    .sp_pr
                    .line
                    .as_ref()
                    .and_then(|l| theme.resolve_line_color(l))
                    .unwrap_or_else(|| shade_color(color, 0.7));
                paint_trendline_curve(
                    ops,
                    &fitted,
                    tl,
                    pr,
                    &|x_v| map_x(x_v).unwrap_or(pr.x),
                    &map_y,
                    tl_col,
                    1.4,
                    BorderLineKind::Dash,
                );
            }
        }
        for eb in &ser.err_bars {
            let eb_col = eb
                .sp_pr
                .line
                .as_ref()
                .and_then(|l| theme.resolve_line_color(l))
                .unwrap_or(ColorRef::rgb(51, 65, 85));
            if eb.dir == ErrorBarDir::Y {
                let deltas = compute_error_bars(eb, &ser.values);
                for seg in &segments {
                    for &(idx, px, py, _, yv, _) in seg {
                        if let Some((m, p)) = deltas.get(idx).copied().flatten() {
                            let y_hi = map_y(yv + p).unwrap_or(py);
                            let y_lo = map_y(yv - m).unwrap_or(py);
                            paint_vertical_error_bar(ops, px, py, y_hi, y_lo, eb, eb_col);
                        }
                    }
                }
            } else {
                let xs: Vec<Option<f64>> = ser.x_values.clone();
                let deltas = compute_error_bars(eb, &xs);
                for seg in &segments {
                    for &(idx, px, py, xv, _, _) in seg {
                        if let Some((m, p)) = deltas.get(idx).copied().flatten() {
                            let x_hi = map_x(xv + p).unwrap_or(px);
                            let x_lo = map_x(xv - m).unwrap_or(px);
                            paint_horizontal_error_bar(ops, px, py, x_lo, x_hi, eb, eb_col);
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// Radar Chart (`standard` / `marker` / `filled`)
// ============================================================================

fn render_radar(
    model: &ChartModel,
    plot: &PlotSpec,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
    labels: &mut Vec<PlacedLabel>,
) {
    let pr = layout.plot_rect;
    let cx = pr.center_x();
    let cy = pr.center_y();
    let radius = (pr.w.min(pr.h) * 0.38).max(18.0);
    let cat_count = total_category_count(model).max(3);
    let cats = model.primary_categories();

    let mut d_max = 0.0f64;
    for ser in &plot.series {
        for v in ser.values.iter().flatten() {
            d_max = d_max.max(v.abs());
        }
    }
    let val_ax = layout.primary_val_axis.and_then(|i| model.axes.get(i));
    let scale = solve_axis_scale(0.0, d_max.max(1.0), val_ax, true, false, false);
    let rings = scale.ticks.len().saturating_sub(1).max(4);

    // Concentric polygonal web gridlines
    for r_idx in 1..=rings {
        let frac = r_idx as f64 / rings as f64;
        let r = radius * frac;
        let mut cmds = Vec::with_capacity(cat_count + 2);
        for ci in 0..cat_count {
            let ang = -std::f64::consts::FRAC_PI_2
                + (ci as f64 / cat_count as f64) * std::f64::consts::TAU;
            let px = cx + r * ang.cos();
            let py = cy + r * ang.sin();
            if ci == 0 {
                cmds.push(PathCmd::MoveTo { x: px, y: py });
            } else {
                cmds.push(PathCmd::LineTo { x: px, y: py });
            }
        }
        cmds.push(PathCmd::Close);
        ops.push(PaintOp::StrokePath {
            cmds,
            width: 0.6,
            color: ColorRef::rgb(203, 213, 225),
        });
    }

    // Spokes & outer category labels
    for ci in 0..cat_count {
        let ang =
            -std::f64::consts::FRAC_PI_2 + (ci as f64 / cat_count as f64) * std::f64::consts::TAU;
        let ex = cx + radius * ang.cos();
        let ey = cy + radius * ang.sin();
        ops.push(PaintOp::StrokeLine {
            x1: cx,
            y1: cy,
            x2: ex,
            y2: ey,
            width: 0.7,
            color: ColorRef::rgb(148, 163, 184),
            style: BorderLineKind::Solid,
        });
        let lbl = cats
            .get(ci)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("{}", ci + 1));
        let lw = estimate_text_width(&lbl, 8.0);
        let lx = (cx + (radius + 12.0) * ang.cos() - lw * 0.5)
            .clamp(layout.outer.x + 2.0, layout.outer.right() - lw - 2.0);
        let ly = (cy + (radius + 12.0) * ang.sin() + 3.0)
            .clamp(layout.outer.y + 10.0, layout.outer.bottom() - 2.0);
        ops.push(text_op(
            lx,
            ly,
            lbl,
            8.0,
            false,
            ColorRef::rgb(51, 65, 85),
            lw + 6.0,
        ));
    }

    // Series radar polygons
    for (si, ser) in plot.series.iter().enumerate() {
        let color = resolve_series_color(ser, si, theme);
        let mut pts = Vec::with_capacity(cat_count);
        for ci in 0..cat_count {
            let v = ser.values.get(ci).copied().flatten().unwrap_or(0.0);
            let frac = scale.value_to_norm_clamped(v).unwrap_or(0.0);
            let ang = -std::f64::consts::FRAC_PI_2
                + (ci as f64 / cat_count as f64) * std::f64::consts::TAU;
            pts.push((
                ci,
                v,
                cx + radius * frac * ang.cos(),
                cy + radius * frac * ang.sin(),
            ));
        }

        let mut cmds = Vec::with_capacity(cat_count + 2);
        for (i, &(_, _, px, py)) in pts.iter().enumerate() {
            if i == 0 {
                cmds.push(PathCmd::MoveTo { x: px, y: py });
            } else {
                cmds.push(PathCmd::LineTo { x: px, y: py });
            }
        }
        cmds.push(PathCmd::Close);

        if plot.radar_style == RadarStyle::Filled {
            ops.push(PaintOp::FillPath {
                cmds: cmds.clone(),
                color: blend_over(color, ColorRef::WHITE, 0.55),
            });
        }
        ops.push(PaintOp::StrokePath {
            cmds,
            width: 1.8,
            color,
        });

        for &(ci, v, px, py) in &pts {
            if plot.radar_style == RadarStyle::Marker {
                paint_marker(ops, px, py, 3.0, auto_marker_symbol(si), color);
            }
            let cfg = effective_label_config(plot, ser, ci);
            if cfg.any_enabled() {
                let txt = format_data_label_text(model, ser, ci, v, None, None, &cfg);
                let lw = estimate_text_width(&txt, 7.5);
                labels.push(PlacedLabel {
                    x: px - lw * 0.5,
                    y: py - 5.0,
                    w: lw,
                    h: 9.5,
                    text: txt,
                    color: ColorRef::rgb(30, 41, 59),
                    font_size: 7.5,
                    bold: false,
                    anchor_x: px,
                    anchor_y: py,
                    leader_line: false,
                });
            }
        }
    }
}

// ============================================================================
// Surface & Surface3D Charts (Contour Heatmap + Isometric Projected Mesh)
// ============================================================================

fn render_surface(
    model: &ChartModel,
    plot: &PlotSpec,
    layout: &ChartLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
) {
    let pr = layout.plot_rect;
    let rows = plot.series.len();
    let cols = total_category_count(model);
    if rows == 0 || cols == 0 {
        return;
    }

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for ser in &plot.series {
        for v in ser.values.iter().flatten() {
            min_v = min_v.min(*v);
            max_v = max_v.max(*v);
        }
    }
    if !min_v.is_finite() {
        min_v = 0.0;
        max_v = 1.0;
    }
    let span = (max_v - min_v).max(1e-6);

    let band_color = |val: f64| -> ColorRef {
        let t = ((val - min_v) / span).clamp(0.0, 1.0);
        let band = ((t * 5.0).floor() as usize).min(4);
        theme.series_color(band)
    };

    if plot.family == ChartFamily::Surface {
        // 2D top-down contour heatmap grid
        let cell_w = pr.w / (cols as f64);
        let cell_h = pr.h / (rows as f64);
        for (ri, ser) in plot.series.iter().enumerate() {
            for ci in 0..cols {
                let v = ser.values.get(ci).copied().flatten().unwrap_or(min_v);
                let rx = pr.x + (ci as f64) * cell_w;
                let ry = pr.y + (ri as f64) * cell_h;
                if !plot.wireframe {
                    ops.push(PaintOp::FillRect {
                        x: rx,
                        y: ry,
                        width: cell_w,
                        height: cell_h,
                        color: band_color(v),
                    });
                }
                ops.push(PaintOp::StrokePath {
                    cmds: rect_path(rx, ry, cell_w, cell_h),
                    width: 0.6,
                    color: ColorRef::rgb(71, 85, 105),
                });
            }
        }
    } else {
        // 3D isometric projected surface mesh (painter-sorted back-to-front)
        let project = |r: usize, c: usize, v: f64| -> (f64, f64) {
            let u = c as f64 / (cols.saturating_sub(1).max(1) as f64);
            let w = r as f64 / (rows.saturating_sub(1).max(1) as f64);
            let z = ((v - min_v) / span).clamp(0.0, 1.0);
            let sx = pr.x + pr.w * (0.12 + 0.58 * u + 0.25 * w);
            let sy = pr.y + pr.h * (0.78 - 0.42 * z - 0.24 * w + 0.14 * u);
            (sx, sy)
        };

        let val_at = |r: usize, c: usize| -> f64 {
            plot.series[r]
                .values
                .get(c)
                .copied()
                .flatten()
                .unwrap_or(min_v)
        };

        if rows == 1 || cols == 1 {
            for r in 0..rows {
                for c in 0..cols {
                    let v = val_at(r, c);
                    let (px, py) = project(r, c, v);
                    paint_marker(ops, px, py, 3.0, MarkerSymbol::Circle, band_color(v));
                }
            }
            return;
        }

        for r in (0..(rows - 1)).rev() {
            for c in 0..(cols - 1) {
                let v00 = val_at(r, c);
                let v10 = val_at(r, c + 1);
                let v11 = val_at(r + 1, c + 1);
                let v01 = val_at(r + 1, c);
                let p00 = project(r, c, v00);
                let p10 = project(r, c + 1, v10);
                let p11 = project(r + 1, c + 1, v11);
                let p01 = project(r + 1, c, v01);
                let cmds = vec![
                    PathCmd::MoveTo { x: p00.0, y: p00.1 },
                    PathCmd::LineTo { x: p10.0, y: p10.1 },
                    PathCmd::LineTo { x: p11.0, y: p11.1 },
                    PathCmd::LineTo { x: p01.0, y: p01.1 },
                    PathCmd::Close,
                ];
                let avg = (v00 + v10 + v11 + v01) * 0.25;
                if !plot.wireframe {
                    ops.push(PaintOp::FillPath {
                        cmds: cmds.clone(),
                        color: band_color(avg),
                    });
                }
                ops.push(PaintOp::StrokePath {
                    cmds,
                    width: 0.7,
                    color: ColorRef::rgb(51, 65, 85),
                });
            }
        }
    }
}

// ============================================================================
// Axes, Gridlines, Data Table, Legend & Geometry Helpers
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn paint_vertical_value_axis(
    ops: &mut Vec<PaintOp>,
    pr: LayoutRect,
    scale: &AxisScale,
    axis: Option<&AxisSpec>,
    side: AxisPos,
    is_pct: bool,
    date_1904: bool,
    theme: &ChartTheme,
    shear_3d: (f64, f64),
) {
    let deleted = axis.is_some_and(|a| a.delete);
    let draw_major_grid = side == AxisPos::Left
        && (axis.is_none() || axis.is_some_and(|a| a.major_gridlines.is_some()));
    let draw_minor_grid =
        side == AxisPos::Left && axis.is_some_and(|a| a.minor_gridlines.is_some());

    let major_col = axis
        .and_then(|a| a.major_gridlines.as_ref())
        .and_then(|g| g.line.as_ref())
        .and_then(|l| theme.resolve_line_color(l))
        .unwrap_or(ColorRef::rgb(226, 232, 240));
    let minor_col = axis
        .and_then(|a| a.minor_gridlines.as_ref())
        .and_then(|g| g.line.as_ref())
        .and_then(|l| theme.resolve_line_color(l))
        .unwrap_or(ColorRef::rgb(241, 245, 249));
    let axis_col = axis
        .and_then(|a| a.sp_pr.line.as_ref())
        .and_then(|l| theme.resolve_line_color(l))
        .unwrap_or(ColorRef::rgb(100, 116, 139));

    let ax_x = if side == AxisPos::Right {
        pr.right()
    } else {
        pr.x
    };

    // Minor gridlines
    if draw_minor_grid {
        for &mv in &scale.minor_ticks {
            let Some(t) = scale.value_to_norm_clamped(mv) else {
                continue;
            };
            let gy = pr.bottom() - pr.h * t;
            ops.push(PaintOp::StrokeLine {
                x1: pr.x,
                y1: gy,
                x2: pr.right(),
                y2: gy,
                width: 0.45,
                color: minor_col,
                style: BorderLineKind::Dot,
            });
        }
    }

    let num_fmt = axis
        .and_then(|a| a.num_fmt.as_deref())
        .unwrap_or(if is_pct { "0%" } else { "General" });
    let tick_mark = axis.map(|a| a.major_tick_mark).unwrap_or(TickMark::Out);
    let show_lbls = !deleted && axis.is_none_or(|a| a.tick_lbl_pos != TickLabelPos::None);

    // Major gridlines, ticks, and labels
    for &tv in &scale.ticks {
        let Some(t) = scale.value_to_norm_clamped(tv) else {
            continue;
        };
        let gy = pr.bottom() - pr.h * t;

        if draw_major_grid {
            if shear_3d.0.abs() > 0.1 || shear_3d.1.abs() > 0.1 {
                // 3D room back wall + left wall gridline
                ops.push(PaintOp::StrokeLine {
                    x1: pr.x,
                    y1: gy,
                    x2: pr.x + shear_3d.0,
                    y2: gy - shear_3d.1,
                    width: 0.6,
                    color: major_col,
                    style: BorderLineKind::Solid,
                });
                ops.push(PaintOp::StrokeLine {
                    x1: pr.x + shear_3d.0,
                    y1: gy - shear_3d.1,
                    x2: pr.right() + shear_3d.0,
                    y2: gy - shear_3d.1,
                    width: 0.6,
                    color: major_col,
                    style: BorderLineKind::Solid,
                });
            } else {
                ops.push(PaintOp::StrokeLine {
                    x1: pr.x,
                    y1: gy,
                    x2: pr.right(),
                    y2: gy,
                    width: 0.6,
                    color: major_col,
                    style: BorderLineKind::Solid,
                });
            }
        }

        if !deleted && tick_mark != TickMark::None {
            let dir = if side == AxisPos::Right { 1.0 } else { -1.0 };
            let (tx1, tx2) = match tick_mark {
                TickMark::Out => (ax_x, ax_x + dir * 4.0),
                TickMark::In => (ax_x, ax_x - dir * 4.0),
                TickMark::Cross => (ax_x - 3.0, ax_x + 3.0),
                TickMark::None => (ax_x, ax_x),
            };
            ops.push(PaintOp::StrokeLine {
                x1: tx1,
                y1: gy,
                x2: tx2,
                y2: gy,
                width: 0.7,
                color: axis_col,
                style: BorderLineKind::Solid,
            });
        }

        if show_lbls {
            let disp = scale.display_value(tv);
            let lbl = if is_pct && num_fmt.eq_ignore_ascii_case("general") {
                format!("{disp:.0}%")
            } else {
                format_excel_number_with_epoch(
                    if is_pct && num_fmt.contains('%') {
                        disp / 100.0
                    } else {
                        disp
                    },
                    num_fmt,
                    date_1904,
                )
            };
            let lw = estimate_text_width(&lbl, 8.5);
            let lx = if side == AxisPos::Right {
                pr.right() + 6.0
            } else {
                (pr.x - lw - 6.0).max(2.0)
            };
            ops.push(text_op(
                lx,
                gy + 3.0,
                lbl,
                8.5,
                false,
                ColorRef::rgb(100, 116, 139),
                lw + 8.0,
            ));
        }
    }

    // Axis spine line
    if !deleted {
        ops.push(PaintOp::StrokeLine {
            x1: ax_x,
            y1: pr.y,
            x2: ax_x,
            y2: pr.bottom(),
            width: 0.8,
            color: axis_col,
            style: BorderLineKind::Solid,
        });
    }

    // Display Units caption (`dispUnits`)
    if let Some(cap) = &scale.disp_unit_caption {
        let cw = estimate_text_width(cap, 7.5);
        let cx = if side == AxisPos::Right {
            pr.right() - cw
        } else {
            (pr.x - cw * 0.5).max(4.0)
        };
        ops.push(text_op(
            cx,
            pr.y - 4.0,
            cap.clone(),
            7.5,
            true,
            ColorRef::rgb(71, 85, 105),
            cw + 8.0,
        ));
    }

    // Vertical axis title (rotated -90 deg or vertical `eaVert`)
    if let Some(t) = axis.and_then(|a| a.title.as_ref())
        && !t.text.trim().is_empty()
    {
        let tw = estimate_text_width(&t.text, 8.5);
        if t.vert_ea {
            let mut cy = pr.center_y() - (t.text.chars().count() as f64) * 5.0;
            let tx = if side == AxisPos::Right {
                pr.right() + 38.0
            } else {
                (pr.x - 42.0).max(4.0)
            };
            for ch in t.text.chars() {
                ops.push(text_op(
                    tx,
                    cy,
                    ch.to_string(),
                    8.5,
                    true,
                    ColorRef::rgb(71, 85, 105),
                    12.0,
                ));
                cy += 10.0;
            }
        } else {
            let tx = if side == AxisPos::Right {
                pr.right() + 44.0
            } else {
                (pr.x - 40.0).max(12.0)
            };
            let angle = if side == AxisPos::Right { 90.0 } else { -90.0 };
            ops.push(PaintOp::RotatedTextRun {
                x: tx,
                y: pr.center_y() + tw * 0.5,
                text: t.text.clone(),
                font_family: "'Noto Sans KR', sans-serif".to_string(),
                font_size_px: 8.5,
                bold: true,
                italic: false,
                underline: false,
                strikeout: false,
                color: ColorRef::rgb(71, 85, 105),
                width_px: tw + 12.0,
                angle_deg: angle,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_bottom_category_axis(
    ops: &mut Vec<PaintOp>,
    model: &ChartModel,
    pr: LayoutRect,
    cat_count: usize,
    group_w: f64,
    cat_ax: Option<&AxisSpec>,
    reversed: bool,
    theme: &ChartTheme,
) {
    let deleted = cat_ax.is_some_and(|a| a.delete);
    let show_lbls = !deleted && cat_ax.is_none_or(|a| a.tick_lbl_pos != TickLabelPos::None);
    let cats = model.primary_categories();
    let skip = cat_ax.and_then(|a| a.tick_lbl_skip).unwrap_or_else(|| {
        let max_lbl_w = cats
            .iter()
            .map(|c| estimate_text_width(c, 8.5))
            .fold(16.0f64, f64::max);
        if group_w < max_lbl_w * 0.7 && cat_count > 6 {
            ((max_lbl_w / group_w.max(4.0)).ceil() as usize).max(1)
        } else {
            1
        }
    });

    let vert_ea = cat_ax.is_some_and(|a| a.vert_ea);
    let rot_deg = cat_ax.map(|a| a.text_rot_deg).unwrap_or(0.0);

    if show_lbls {
        for ci in (0..cat_count).step_by(skip.max(1)) {
            let eff = if reversed {
                cat_count.saturating_sub(1).saturating_sub(ci)
            } else {
                ci
            };
            let cx = pr.x + (eff as f64 + 0.5) * group_w;
            if let Some(cat) = cats.get(ci)
                && !cat.is_empty()
            {
                let lw = estimate_text_width(cat, 8.5);
                if vert_ea {
                    let mut cy = pr.bottom() + 10.0;
                    for ch in cat.chars() {
                        ops.push(text_op(
                            cx - 4.0,
                            cy,
                            ch.to_string(),
                            8.0,
                            false,
                            ColorRef::rgb(51, 65, 85),
                            10.0,
                        ));
                        cy += 9.0;
                    }
                } else if rot_deg.abs() > 1.0 {
                    ops.push(PaintOp::RotatedTextRun {
                        x: cx,
                        y: pr.bottom() + 12.0,
                        text: cat.clone(),
                        font_family: "'Noto Sans KR', sans-serif".to_string(),
                        font_size_px: 8.5,
                        bold: false,
                        italic: false,
                        underline: false,
                        strikeout: false,
                        color: ColorRef::rgb(51, 65, 85),
                        width_px: lw + 8.0,
                        angle_deg: rot_deg,
                    });
                } else {
                    ops.push(text_op(
                        cx - lw * 0.5,
                        pr.bottom() + 13.0,
                        cat.clone(),
                        8.5,
                        false,
                        ColorRef::rgb(51, 65, 85),
                        lw + 8.0,
                    ));
                }
            }
        }

        // Multi-level category group headers (`multi_level_categories[1..]`)
        if let Some(ser) = model.plots.first().and_then(|p| p.series.first())
            && ser.multi_level_categories.len() > 1
        {
            for (lvl_idx, lvl) in ser.multi_level_categories.iter().enumerate().skip(1) {
                let row_y = pr.bottom() + 13.0 + (lvl_idx as f64) * 13.0;
                let mut i = 0;
                while i < lvl.len() {
                    let txt = &lvl[i];
                    let mut j = i + 1;
                    while j < lvl.len() && (lvl[j].is_empty() || lvl[j] == *txt) {
                        j += 1;
                    }
                    if !txt.is_empty() {
                        let gx0 = pr.x + (i as f64) * group_w;
                        let gx1 = pr.x + (j as f64) * group_w;
                        let lw = estimate_text_width(txt, 8.0);
                        ops.push(text_op(
                            (gx0 + gx1) * 0.5 - lw * 0.5,
                            row_y,
                            txt.clone(),
                            8.0,
                            true,
                            ColorRef::rgb(71, 85, 105),
                            (gx1 - gx0).max(lw),
                        ));
                    }
                    i = j;
                }
            }
        }
    }

    // Category axis title
    if let Some(t) = cat_ax.and_then(|a| a.title.as_ref())
        && !t.text.trim().is_empty()
    {
        let tw = estimate_text_width(&t.text, 8.5);
        let color = t
            .color
            .as_ref()
            .map(|c| theme.resolve_color(c))
            .unwrap_or(ColorRef::rgb(71, 85, 105));
        ops.push(text_op(
            pr.center_x() - tw * 0.5,
            pr.bottom() + 26.0,
            t.text.clone(),
            8.5,
            true,
            color,
            tw + 12.0,
        ));
    }
}

fn render_data_table(
    model: &ChartModel,
    dt: &DataTableSpec,
    rect: LayoutRect,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
) {
    let cats = model.primary_categories();
    let cat_count = total_category_count(model);
    let all_series: Vec<&SeriesSpec> = model.plots.iter().flat_map(|p| p.series.iter()).collect();
    if all_series.is_empty() {
        return;
    }

    let row_count = all_series.len() + 1;
    let row_h = rect.h / (row_count as f64);
    let col_w = rect.w / (cat_count as f64);
    let label_x = (rect.x - 46.0).max(4.0);
    let border_col = ColorRef::rgb(203, 213, 225);

    if dt.show_outline {
        ops.push(PaintOp::StrokePath {
            cmds: rect_path(label_x, rect.y, rect.right() - label_x, rect.h),
            width: 0.7,
            color: border_col,
        });
    }

    // Header row (category names)
    for ci in 0..cat_count {
        let cx = rect.x + (ci as f64) * col_w;
        if let Some(cat) = cats.get(ci) {
            let lw = estimate_text_width(cat, 7.5);
            ops.push(text_op(
                cx + (col_w - lw) * 0.5,
                rect.y + row_h * 0.72,
                cat.clone(),
                7.5,
                true,
                ColorRef::rgb(51, 65, 85),
                col_w,
            ));
        }
        if dt.show_vert_border {
            ops.push(PaintOp::StrokeLine {
                x1: cx,
                y1: rect.y,
                x2: cx,
                y2: rect.bottom(),
                width: 0.5,
                color: border_col,
                style: BorderLineKind::Solid,
            });
        }
    }

    // Series rows
    for (si, ser) in all_series.iter().enumerate() {
        let ry = rect.y + ((si + 1) as f64) * row_h;
        if dt.show_horz_border {
            ops.push(PaintOp::StrokeLine {
                x1: label_x,
                y1: ry,
                x2: rect.right(),
                y2: ry,
                width: 0.5,
                color: border_col,
                style: BorderLineKind::Solid,
            });
        }

        let color = resolve_series_color(ser, si, theme);
        let mut sx = label_x + 3.0;
        if dt.show_keys {
            ops.push(PaintOp::FillRect {
                x: sx,
                y: ry + row_h * 0.25,
                width: 6.0,
                height: 6.0,
                color,
            });
            sx += 8.0;
        }
        ops.push(text_op(
            sx,
            ry + row_h * 0.72,
            ser.name.clone(),
            7.0,
            false,
            ColorRef::rgb(51, 65, 85),
            (rect.x - sx - 2.0).max(12.0),
        ));

        let fmt = ser.val_num_fmt.as_deref().unwrap_or("General");
        for ci in 0..cat_count {
            if let Some(v) = ser.values.get(ci).copied().flatten() {
                let txt = format_excel_number_with_epoch(v, fmt, model.date_1904);
                let lw = estimate_text_width(&txt, 7.0);
                let cx = rect.x + (ci as f64) * col_w;
                ops.push(text_op(
                    cx + (col_w - lw) * 0.5,
                    ry + row_h * 0.72,
                    txt,
                    7.0,
                    false,
                    ColorRef::rgb(30, 41, 59),
                    col_w,
                ));
            }
        }
    }
}

fn render_legend(
    model: &ChartModel,
    leg: &crate::ooxml_chart::layout::LegendLayout,
    theme: &ChartTheme,
    ops: &mut Vec<PaintOp>,
) {
    if let Some(spec) = &model.legend
        && (spec.sp_pr.fill.is_some() || spec.sp_pr.line.is_some())
    {
        paint_shape_rect(ops, leg.rect, &spec.sp_pr, theme, None, None);
    }

    for (row_idx, row) in leg.rows.iter().enumerate() {
        let row_y = leg.rect.y + 10.0 + (row_idx as f64) * leg.row_height;
        let total_row_w: f64 = row.iter().map(|it| it.width_px).sum();
        let mut lx = if leg.vertical {
            leg.rect.x + 2.0
        } else {
            (leg.rect.x + (leg.rect.w - total_row_w) * 0.5).max(leg.rect.x)
        };

        for item in row {
            match item.swatch {
                LegendSwatchKind::Box => {
                    ops.push(PaintOp::FillRect {
                        x: lx,
                        y: row_y - 6.5,
                        width: 8.0,
                        height: 8.0,
                        color: item.color,
                    });
                }
                LegendSwatchKind::Line { has_marker } => {
                    ops.push(PaintOp::StrokeLine {
                        x1: lx,
                        y1: row_y - 2.5,
                        x2: lx + 10.0,
                        y2: row_y - 2.5,
                        width: 1.8,
                        color: item.color,
                        style: BorderLineKind::Solid,
                    });
                    if has_marker {
                        ops.push(PaintOp::DrawEllipse {
                            cx: lx + 5.0,
                            cy: row_y - 2.5,
                            rx: 2.2,
                            ry: 2.2,
                            fill: Some(item.color),
                            stroke: None,
                            stroke_width: 0.0,
                        });
                    }
                }
            }
            ops.push(text_op(
                lx + 12.0,
                row_y + 0.5,
                item.label.clone(),
                8.5,
                item.bold,
                item.text_color,
                (item.width_px - 14.0).max(16.0),
            ));
            lx += item.width_px;
        }
    }
}

// ============================================================================
// 3D Geometry, Splines, Markers, Error Bars, Trendlines & Shape Styling Helpers
// ============================================================================

fn compute_3d_shear(view: View3D, pr: LayoutRect) -> (f64, f64) {
    let rx = view.rot_x.clamp(0.0, 60.0).to_radians();
    let ry = view.rot_y.clamp(0.0, 60.0).to_radians();
    let depth = (pr.w.min(pr.h) * 0.14 * (view.depth_percent / 100.0)).clamp(6.0, 26.0);
    let dx = (depth * ry.sin().max(0.25)).clamp(4.0, 22.0);
    let dy = (depth * rx.sin().max(0.20)).clamp(4.0, 18.0);
    (dx, dy)
}

fn paint_3d_room(ops: &mut Vec<PaintOp>, pr: LayoutRect, dx: f64, dy: f64) {
    // Back wall
    let back = vec![
        PathCmd::MoveTo {
            x: pr.x + dx,
            y: pr.y - dy,
        },
        PathCmd::LineTo {
            x: pr.right() + dx,
            y: pr.y - dy,
        },
        PathCmd::LineTo {
            x: pr.right() + dx,
            y: pr.bottom() - dy,
        },
        PathCmd::LineTo {
            x: pr.x + dx,
            y: pr.bottom() - dy,
        },
        PathCmd::Close,
    ];
    ops.push(PaintOp::FillPath {
        cmds: back,
        color: ColorRef::rgb(248, 250, 252),
    });

    // Left side wall
    let side = vec![
        PathCmd::MoveTo { x: pr.x, y: pr.y },
        PathCmd::LineTo {
            x: pr.x + dx,
            y: pr.y - dy,
        },
        PathCmd::LineTo {
            x: pr.x + dx,
            y: pr.bottom() - dy,
        },
        PathCmd::LineTo {
            x: pr.x,
            y: pr.bottom(),
        },
        PathCmd::Close,
    ];
    ops.push(PaintOp::FillPath {
        cmds: side,
        color: ColorRef::rgb(241, 245, 249),
    });

    // Floor
    let floor = vec![
        PathCmd::MoveTo {
            x: pr.x,
            y: pr.bottom(),
        },
        PathCmd::LineTo {
            x: pr.x + dx,
            y: pr.bottom() - dy,
        },
        PathCmd::LineTo {
            x: pr.right() + dx,
            y: pr.bottom() - dy,
        },
        PathCmd::LineTo {
            x: pr.right(),
            y: pr.bottom(),
        },
        PathCmd::Close,
    ];
    ops.push(PaintOp::FillPath {
        cmds: floor,
        color: ColorRef::rgb(226, 232, 240),
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_3d_column(
    ops: &mut Vec<PaintOp>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    dx: f64,
    dy: f64,
    front_color: ColorRef,
    shape: BarShape3D,
) {
    let top_color = tint_color(front_color, 0.78);
    let side_color = shade_color(front_color, 0.74);

    match shape {
        BarShape3D::Cone
        | BarShape3D::ConeToMax
        | BarShape3D::Pyramid
        | BarShape3D::PyramidToMax => {
            let apex_x = x + w * 0.5 + dx * 0.35;
            let apex_y = y - dy * 0.35;
            let front = vec![
                PathCmd::MoveTo { x, y: y + h },
                PathCmd::LineTo {
                    x: apex_x,
                    y: apex_y,
                },
                PathCmd::LineTo { x: x + w, y: y + h },
                PathCmd::Close,
            ];
            let side = vec![
                PathCmd::MoveTo { x: x + w, y: y + h },
                PathCmd::LineTo {
                    x: apex_x,
                    y: apex_y,
                },
                PathCmd::LineTo {
                    x: x + w + dx,
                    y: y + h - dy,
                },
                PathCmd::Close,
            ];
            ops.push(PaintOp::FillPath {
                cmds: side,
                color: side_color,
            });
            ops.push(PaintOp::FillPath {
                cmds: front,
                color: front_color,
            });
        }
        BarShape3D::Cylinder => {
            ops.push(PaintOp::FillGradient {
                x,
                y,
                width: w,
                height: h,
                angle_deg: 0.0,
                stops: vec![
                    (0.0, shade_color(front_color, 0.78)),
                    (0.35, tint_color(front_color, 0.80)),
                    (1.0, shade_color(front_color, 0.68)),
                ],
            });
            ops.push(PaintOp::DrawEllipse {
                cx: x + w * 0.5,
                cy: y,
                rx: w * 0.5,
                ry: (dy * 0.45).max(1.5),
                fill: Some(top_color),
                stroke: Some(side_color),
                stroke_width: 0.5,
            });
        }
        BarShape3D::Box => {
            // Top face
            let top = vec![
                PathCmd::MoveTo { x, y },
                PathCmd::LineTo {
                    x: x + dx,
                    y: y - dy,
                },
                PathCmd::LineTo {
                    x: x + w + dx,
                    y: y - dy,
                },
                PathCmd::LineTo { x: x + w, y },
                PathCmd::Close,
            ];
            // Right extruded side face
            let side = vec![
                PathCmd::MoveTo { x: x + w, y },
                PathCmd::LineTo {
                    x: x + w + dx,
                    y: y - dy,
                },
                PathCmd::LineTo {
                    x: x + w + dx,
                    y: y + h - dy,
                },
                PathCmd::LineTo { x: x + w, y: y + h },
                PathCmd::Close,
            ];
            ops.push(PaintOp::FillPath {
                cmds: top,
                color: top_color,
            });
            ops.push(PaintOp::FillPath {
                cmds: side,
                color: side_color,
            });
            ops.push(PaintOp::FillRect {
                x,
                y,
                width: w,
                height: h,
                color: front_color,
            });
        }
    }
}

fn build_wedge_path(
    cx: f64,
    cy: f64,
    r_in: f64,
    r_out: f64,
    tilt: f64,
    start_ang: f64,
    sweep: f64,
) -> Vec<PathCmd> {
    let steps = ((sweep / 0.12).ceil() as usize).max(6);
    if r_in > 0.5 {
        let mut c = Vec::with_capacity(steps * 2 + 4);
        c.push(PathCmd::MoveTo {
            x: cx + r_out * start_ang.cos(),
            y: cy + r_out * start_ang.sin() * tilt,
        });
        for st in 1..=steps {
            let a = start_ang + sweep * (st as f64 / steps as f64);
            c.push(PathCmd::LineTo {
                x: cx + r_out * a.cos(),
                y: cy + r_out * a.sin() * tilt,
            });
        }
        for st in (0..=steps).rev() {
            let a = start_ang + sweep * (st as f64 / steps as f64);
            c.push(PathCmd::LineTo {
                x: cx + r_in * a.cos(),
                y: cy + r_in * a.sin() * tilt,
            });
        }
        c.push(PathCmd::Close);
        c
    } else {
        let mut c = Vec::with_capacity(steps + 3);
        c.push(PathCmd::MoveTo { x: cx, y: cy });
        for st in 0..=steps {
            let a = start_ang + sweep * (st as f64 / steps as f64);
            c.push(PathCmd::LineTo {
                x: cx + r_out * a.cos(),
                y: cy + r_out * a.sin() * tilt,
            });
        }
        c.push(PathCmd::Close);
        c
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_pie_3d_wall(
    ops: &mut Vec<PaintOp>,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    extrude_h: f64,
    start_ang: f64,
    sweep: f64,
    wall_color: ColorRef,
) {
    // Emit extruded cylindrical wall for the front-facing lower hemisphere (sin(a) >= 0, i.e., 0..PI)
    let steps = ((sweep / 0.10).ceil() as usize).max(8);
    let mut sub_start: Option<usize> = None;
    let mut emit_sub = |s0: usize, s1: usize| {
        if s1 <= s0 {
            return;
        }
        let mut cmds = Vec::with_capacity((s1 - s0 + 1) * 2 + 2);
        for st in s0..=s1 {
            let a = start_ang + sweep * (st as f64 / steps as f64);
            let px = cx + rx * a.cos();
            let py = cy + ry * a.sin();
            if st == s0 {
                cmds.push(PathCmd::MoveTo { x: px, y: py });
            } else {
                cmds.push(PathCmd::LineTo { x: px, y: py });
            }
        }
        for st in (s0..=s1).rev() {
            let a = start_ang + sweep * (st as f64 / steps as f64);
            let px = cx + rx * a.cos();
            let py = cy + ry * a.sin() + extrude_h;
            cmds.push(PathCmd::LineTo { x: px, y: py });
        }
        cmds.push(PathCmd::Close);
        ops.push(PaintOp::FillPath {
            cmds,
            color: wall_color,
        });
    };

    for st in 0..=steps {
        let a = start_ang + sweep * (st as f64 / steps as f64);
        let front = a.sin() >= -0.02;
        match (front, sub_start) {
            (true, None) => sub_start = Some(st),
            (false, Some(s0)) => {
                emit_sub(s0, st.saturating_sub(1));
                sub_start = None;
            }
            _ => {}
        }
    }
    if let Some(s0) = sub_start {
        emit_sub(s0, steps);
    }
}

/// Convert a polyline of `(x, y)` points into a smooth Catmull-Rom cubic Bezier [`PathCmd`] list.
pub fn catmull_rom_to_bezier_path(pts: &[(f64, f64)]) -> Vec<PathCmd> {
    if pts.is_empty() {
        return Vec::new();
    }
    let mut cmds = Vec::with_capacity(pts.len());
    cmds.push(PathCmd::MoveTo {
        x: pts[0].0,
        y: pts[0].1,
    });
    if pts.len() == 2 {
        cmds.push(PathCmd::LineTo {
            x: pts[1].0,
            y: pts[1].1,
        });
        return cmds;
    }

    let n = pts.len();
    for i in 0..(n - 1) {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 2 < n { pts[i + 2] } else { pts[n - 1] };

        let c1x = p1.0 + (p2.0 - p0.0) / 6.0;
        let c1y = p1.1 + (p2.1 - p0.1) / 6.0;
        let c2x = p2.0 - (p3.0 - p1.0) / 6.0;
        let c2y = p2.1 - (p3.1 - p1.1) / 6.0;

        cmds.push(PathCmd::CurveTo {
            x1: c1x,
            y1: c1y,
            x2: c2x,
            y2: c2y,
            x: p2.0,
            y: p2.1,
        });
    }
    cmds
}

fn auto_marker_symbol(idx: usize) -> MarkerSymbol {
    const CYCLE: [MarkerSymbol; 6] = [
        MarkerSymbol::Circle,
        MarkerSymbol::Square,
        MarkerSymbol::Diamond,
        MarkerSymbol::Triangle,
        MarkerSymbol::X,
        MarkerSymbol::Star,
    ];
    CYCLE[idx % CYCLE.len()]
}

fn paint_marker(
    ops: &mut Vec<PaintOp>,
    cx: f64,
    cy: f64,
    r: f64,
    symbol: MarkerSymbol,
    color: ColorRef,
) {
    match symbol {
        MarkerSymbol::None => {}
        MarkerSymbol::Circle | MarkerSymbol::Auto | MarkerSymbol::Picture => {
            ops.push(PaintOp::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: Some(color),
                stroke: Some(ColorRef::WHITE),
                stroke_width: 0.7,
            });
        }
        MarkerSymbol::Square => {
            ops.push(PaintOp::FillRect {
                x: cx - r,
                y: cy - r,
                width: r * 2.0,
                height: r * 2.0,
                color,
            });
            ops.push(PaintOp::StrokePath {
                cmds: rect_path(cx - r, cy - r, r * 2.0, r * 2.0),
                width: 0.6,
                color: ColorRef::WHITE,
            });
        }
        MarkerSymbol::Diamond => {
            let cmds = vec![
                PathCmd::MoveTo {
                    x: cx,
                    y: cy - r * 1.2,
                },
                PathCmd::LineTo {
                    x: cx + r * 1.2,
                    y: cy,
                },
                PathCmd::LineTo {
                    x: cx,
                    y: cy + r * 1.2,
                },
                PathCmd::LineTo {
                    x: cx - r * 1.2,
                    y: cy,
                },
                PathCmd::Close,
            ];
            ops.push(PaintOp::FillPath {
                cmds: cmds.clone(),
                color,
            });
            ops.push(PaintOp::StrokePath {
                cmds,
                width: 0.6,
                color: ColorRef::WHITE,
            });
        }
        MarkerSymbol::Triangle => {
            let cmds = vec![
                PathCmd::MoveTo {
                    x: cx,
                    y: cy - r * 1.2,
                },
                PathCmd::LineTo {
                    x: cx + r * 1.1,
                    y: cy + r,
                },
                PathCmd::LineTo {
                    x: cx - r * 1.1,
                    y: cy + r,
                },
                PathCmd::Close,
            ];
            ops.push(PaintOp::FillPath {
                cmds: cmds.clone(),
                color,
            });
            ops.push(PaintOp::StrokePath {
                cmds,
                width: 0.6,
                color: ColorRef::WHITE,
            });
        }
        MarkerSymbol::X => {
            ops.push(PaintOp::StrokeLine {
                x1: cx - r,
                y1: cy - r,
                x2: cx + r,
                y2: cy + r,
                width: 1.5,
                color,
                style: BorderLineKind::Solid,
            });
            ops.push(PaintOp::StrokeLine {
                x1: cx - r,
                y1: cy + r,
                x2: cx + r,
                y2: cy - r,
                width: 1.5,
                color,
                style: BorderLineKind::Solid,
            });
        }
        MarkerSymbol::Plus => {
            ops.push(PaintOp::StrokeLine {
                x1: cx - r,
                y1: cy,
                x2: cx + r,
                y2: cy,
                width: 1.5,
                color,
                style: BorderLineKind::Solid,
            });
            ops.push(PaintOp::StrokeLine {
                x1: cx,
                y1: cy - r,
                x2: cx,
                y2: cy + r,
                width: 1.5,
                color,
                style: BorderLineKind::Solid,
            });
        }
        MarkerSymbol::Star => {
            paint_marker(ops, cx, cy, r, MarkerSymbol::Plus, color);
            paint_marker(ops, cx, cy, r * 0.85, MarkerSymbol::X, color);
        }
        MarkerSymbol::Dash => {
            ops.push(PaintOp::StrokeLine {
                x1: cx - r * 1.2,
                y1: cy,
                x2: cx + r * 1.2,
                y2: cy,
                width: 1.8,
                color,
                style: BorderLineKind::Solid,
            });
        }
        MarkerSymbol::Dot => {
            ops.push(PaintOp::StrokeLine {
                x1: cx,
                y1: cy,
                x2: cx + r * 1.2,
                y2: cy,
                width: 1.8,
                color,
                style: BorderLineKind::Solid,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_trendline_curve<FX, FY>(
    ops: &mut Vec<PaintOp>,
    fitted: &crate::ooxml_chart::trendline::FittedTrendline,
    spec: &TrendlineSpec,
    pr: LayoutRect,
    map_x: &FX,
    map_y: &FY,
    color: ColorRef,
    width: f64,
    dash: BorderLineKind,
) where
    FX: Fn(f64) -> f64,
    FY: Fn(f64) -> Option<f64>,
{
    let mut screen_pts = Vec::new();
    for &(xv, yv) in &fitted.eval_points {
        if let Some(py) = map_y(yv) {
            let px = map_x(xv).clamp(pr.x, pr.right());
            let clamped_y = py.clamp(pr.y, pr.bottom());
            screen_pts.push((px, clamped_y));
        }
    }
    for w in screen_pts.windows(2) {
        ops.push(PaintOp::StrokeLine {
            x1: w[0].0,
            y1: w[0].1,
            x2: w[1].0,
            y2: w[1].1,
            width,
            color,
            style: dash,
        });
    }

    let ann = fitted.annotation_lines(spec.disp_eq, spec.disp_r_sqr);
    if !ann.is_empty()
        && let Some(&(lx, ly)) = screen_pts.last()
    {
        let max_w = ann
            .iter()
            .map(|l| estimate_text_width(l, 7.5))
            .fold(30.0f64, f64::max);
        let box_x = (lx - max_w - 4.0).clamp(pr.x + 2.0, pr.right() - max_w - 4.0);
        let box_y = (ly - (ann.len() as f64) * 10.0 - 4.0).clamp(pr.y + 4.0, pr.bottom() - 18.0);
        for (i, line) in ann.into_iter().enumerate() {
            ops.push(text_op(
                box_x,
                box_y + ((i + 1) as f64) * 10.0,
                line,
                7.5,
                false,
                color,
                max_w + 8.0,
            ));
        }
    }
}

fn paint_vertical_error_bar(
    ops: &mut Vec<PaintOp>,
    x: f64,
    y_mid: f64,
    y_hi: f64,
    y_lo: f64,
    spec: &ErrorBarSpec,
    color: ColorRef,
) {
    let cap = 3.0;
    let y1 = match spec.bar_type {
        ErrorBarType::Minus => y_mid,
        ErrorBarType::Plus | ErrorBarType::Both => y_hi,
    };
    let y2 = match spec.bar_type {
        ErrorBarType::Plus => y_mid,
        ErrorBarType::Minus | ErrorBarType::Both => y_lo,
    };
    ops.push(PaintOp::StrokeLine {
        x1: x,
        y1,
        x2: x,
        y2,
        width: 0.9,
        color,
        style: BorderLineKind::Solid,
    });
    if !spec.no_end_cap {
        if matches!(spec.bar_type, ErrorBarType::Plus | ErrorBarType::Both) {
            ops.push(PaintOp::StrokeLine {
                x1: x - cap,
                y1: y_hi,
                x2: x + cap,
                y2: y_hi,
                width: 0.9,
                color,
                style: BorderLineKind::Solid,
            });
        }
        if matches!(spec.bar_type, ErrorBarType::Minus | ErrorBarType::Both) {
            ops.push(PaintOp::StrokeLine {
                x1: x - cap,
                y1: y_lo,
                x2: x + cap,
                y2: y_lo,
                width: 0.9,
                color,
                style: BorderLineKind::Solid,
            });
        }
    }
}

fn paint_horizontal_error_bar(
    ops: &mut Vec<PaintOp>,
    x_mid: f64,
    y: f64,
    x_lo: f64,
    x_hi: f64,
    spec: &ErrorBarSpec,
    color: ColorRef,
) {
    let cap = 3.0;
    let x1 = match spec.bar_type {
        ErrorBarType::Plus => x_mid,
        ErrorBarType::Minus | ErrorBarType::Both => x_lo,
    };
    let x2 = match spec.bar_type {
        ErrorBarType::Minus => x_mid,
        ErrorBarType::Plus | ErrorBarType::Both => x_hi,
    };
    ops.push(PaintOp::StrokeLine {
        x1,
        y1: y,
        x2,
        y2: y,
        width: 0.9,
        color,
        style: BorderLineKind::Solid,
    });
    if !spec.no_end_cap {
        if matches!(spec.bar_type, ErrorBarType::Plus | ErrorBarType::Both) {
            ops.push(PaintOp::StrokeLine {
                x1: x_hi,
                y1: y - cap,
                x2: x_hi,
                y2: y + cap,
                width: 0.9,
                color,
                style: BorderLineKind::Solid,
            });
        }
        if matches!(spec.bar_type, ErrorBarType::Minus | ErrorBarType::Both) {
            ops.push(PaintOp::StrokeLine {
                x1: x_lo,
                y1: y - cap,
                x2: x_lo,
                y2: y + cap,
                width: 0.9,
                color,
                style: BorderLineKind::Solid,
            });
        }
    }
}

fn paint_shape_rect(
    ops: &mut Vec<PaintOp>,
    r: LayoutRect,
    style: &ShapeStyle,
    theme: &ChartTheme,
    default_fill: Option<ColorRef>,
    default_stroke: Option<(ColorRef, f64, BorderLineKind)>,
) {
    match &style.fill {
        Some(FillStyle::NoFill) => {}
        Some(FillStyle::Solid(cs)) => {
            ops.push(PaintOp::FillRect {
                x: r.x,
                y: r.y,
                width: r.w,
                height: r.h,
                color: theme.resolve_color(cs),
            });
        }
        Some(FillStyle::Gradient { angle_deg, stops }) if !stops.is_empty() => {
            let resolved: Vec<(f64, ColorRef)> = stops
                .iter()
                .map(|(p, c)| (*p, theme.resolve_color(c)))
                .collect();
            ops.push(PaintOp::FillGradient {
                x: r.x,
                y: r.y,
                width: r.w,
                height: r.h,
                angle_deg: *angle_deg,
                stops: resolved,
            });
        }
        Some(FillStyle::Pattern { preset, fg, bg }) => {
            let fg_c = fg
                .as_ref()
                .map(|c| theme.resolve_color(c))
                .or(default_fill)
                .unwrap_or(ColorRef::rgb(100, 116, 139));
            let bg_c = bg.as_ref().map(|c| theme.resolve_color(c));
            let h_style = match preset.as_str() {
                "horz" | "ltHorz" | "dkHorz" => HatchStyle::Horizontal,
                "vert" | "ltVert" | "dkVert" => HatchStyle::Vertical,
                "dnDiag" | "ltDnDiag" | "dkDnDiag" => HatchStyle::BackSlash,
                "upDiag" | "ltUpDiag" | "dkUpDiag" => HatchStyle::Slash,
                "diagCross" => HatchStyle::CrossDiagonal,
                _ => HatchStyle::Cross,
            };
            ops.push(PaintOp::FillHatch {
                x: r.x,
                y: r.y,
                width: r.w,
                height: r.h,
                style: h_style,
                fg: fg_c,
                bg: bg_c,
            });
        }
        _ => {
            if let Some(c) = default_fill {
                ops.push(PaintOp::FillRect {
                    x: r.x,
                    y: r.y,
                    width: r.w,
                    height: r.h,
                    color: c,
                });
            }
        }
    }

    if let Some(ln) = &style.line {
        if let Some(c) = theme.resolve_line_color(ln) {
            ops.push(PaintOp::StrokePath {
                cmds: rect_path(r.x, r.y, r.w, r.h),
                width: ln.width_px,
                color: c,
            });
        }
    } else if let Some((c, w, _)) = default_stroke {
        ops.push(PaintOp::StrokePath {
            cmds: rect_path(r.x, r.y, r.w, r.h),
            width: w,
            color: c,
        });
    }
}

fn rect_path(x: f64, y: f64, w: f64, h: f64) -> Vec<PathCmd> {
    vec![
        PathCmd::MoveTo { x, y },
        PathCmd::LineTo { x: x + w, y },
        PathCmd::LineTo { x: x + w, y: y + h },
        PathCmd::LineTo { x, y: y + h },
        PathCmd::Close,
    ]
}

fn total_category_count(model: &ChartModel) -> usize {
    let cat_len = model.primary_categories().len();
    let max_val_len = model
        .plots
        .iter()
        .flat_map(|p| p.series.iter())
        .map(|s| s.values.len())
        .max()
        .unwrap_or(1);
    cat_len.max(max_val_len).max(1)
}

fn plot_category_abs_totals(plot: &PlotSpec, cat_count: usize) -> Vec<f64> {
    let mut totals = vec![0.0f64; cat_count];
    for ser in &plot.series {
        for (vi, ov) in ser.values.iter().enumerate().take(cat_count) {
            if let Some(v) = *ov {
                totals[vi] += v.abs();
            }
        }
    }
    totals
}

fn solve_group_value_scale(
    model: &ChartModel,
    layout: &ChartLayout,
    axis_group: u8,
    axis: Option<&AxisSpec>,
    cat_count: usize,
) -> AxisScale {
    let mut d_min = f64::INFINITY;
    let mut d_max = f64::NEG_INFINITY;
    let mut include_zero = false;
    let mut is_pct = false;
    let mut is_3d_clustered = false;

    for (pi, plot) in model.plots.iter().enumerate() {
        let g = layout.bindings.get(pi).map(|b| b.axis_group).unwrap_or(0);
        if g != axis_group {
            continue;
        }
        if matches!(
            plot.family,
            ChartFamily::Column
                | ChartFamily::Column3D
                | ChartFamily::Bar
                | ChartFamily::Bar3D
                | ChartFamily::Area
                | ChartFamily::Area3D
        ) {
            include_zero = true;
        }
        if plot.family.is_3d() && plot.grouping == ChartGrouping::Clustered {
            is_3d_clustered = true;
        }
        if plot.grouping == ChartGrouping::PercentStacked {
            is_pct = true;
            let has_neg = plot
                .series
                .iter()
                .flat_map(|s| s.values.iter().flatten())
                .any(|&v| v < 0.0);
            d_min = d_min.min(if has_neg { -100.0 } else { 0.0 });
            d_max = d_max.max(100.0);
        } else if plot.grouping == ChartGrouping::Stacked {
            let mut pos = vec![0.0f64; cat_count];
            let mut neg = vec![0.0f64; cat_count];
            for ser in &plot.series {
                for (vi, ov) in ser.values.iter().enumerate().take(cat_count) {
                    if let Some(v) = *ov {
                        if v >= 0.0 {
                            pos[vi] += v;
                        } else {
                            neg[vi] += v;
                        }
                    }
                }
            }
            for &v in &pos {
                d_max = d_max.max(v);
                d_min = d_min.min(v);
            }
            for &v in &neg {
                d_min = d_min.min(v);
                d_max = d_max.max(v);
            }
        } else {
            for ser in &plot.series {
                for &v in ser.values.iter().flatten() {
                    d_min = d_min.min(v);
                    d_max = d_max.max(v);
                }
            }
        }
    }

    if !d_min.is_finite() {
        d_min = 0.0;
        d_max = 1.0;
    }

    solve_axis_scale(d_min, d_max, axis, include_zero, is_pct, is_3d_clustered)
}

fn resolve_series_color(ser: &SeriesSpec, ser_idx: usize, theme: &ChartTheme) -> ColorRef {
    theme
        .resolve_shape_fill_color(&ser.sp_pr)
        .or_else(|| {
            ser.sp_pr
                .line
                .as_ref()
                .and_then(|l| theme.resolve_line_color(l))
        })
        .unwrap_or_else(|| theme.series_color(ser_idx))
}

fn resolve_point_color(
    plot: &PlotSpec,
    ser: &SeriesSpec,
    ser_idx: usize,
    pt_idx: usize,
    theme: &ChartTheme,
) -> ColorRef {
    if let Some(dpt) = ser.data_points.iter().find(|d| d.idx == pt_idx)
        && let Some(c) = theme.resolve_shape_fill_color(&dpt.sp_pr)
    {
        return c;
    }
    if plot.vary_colors {
        return theme.series_color(pt_idx);
    }
    resolve_series_color(ser, ser_idx, theme)
}

fn point_shape_style(ser: &SeriesSpec, pt_idx: usize) -> &ShapeStyle {
    if let Some(dpt) = ser.data_points.iter().find(|d| d.idx == pt_idx)
        && (dpt.sp_pr.fill.is_some() || dpt.sp_pr.line.is_some())
    {
        return &dpt.sp_pr;
    }
    &ser.sp_pr
}

fn effective_label_config(plot: &PlotSpec, ser: &SeriesSpec, pt_idx: usize) -> DataLabelConfig {
    let mut cfg = plot.d_lbls.clone();
    if let Some(s_cfg) = &ser.d_lbls {
        cfg = cfg.merged_with(s_cfg);
    }
    if let Some(ov) = ser.d_lbl_overrides.iter().find(|d| d.idx == pt_idx) {
        cfg = cfg.merged_with(&ov.config);
    }
    cfg
}

fn format_data_label_text(
    model: &ChartModel,
    ser: &SeriesSpec,
    pt_idx: usize,
    val: f64,
    pct: Option<f64>,
    bubble_sz: Option<f64>,
    cfg: &DataLabelConfig,
) -> String {
    if let Some(ov) = ser.d_lbl_overrides.iter().find(|d| d.idx == pt_idx)
        && let Some(custom) = &ov.custom_text
    {
        return custom.clone();
    }

    let sep = cfg.separator.as_deref().unwrap_or(", ");
    let mut parts = Vec::new();
    if cfg.show_ser_name && !ser.name.is_empty() {
        parts.push(ser.name.clone());
    }
    if cfg.show_cat_name
        && let Some(cat) = ser
            .categories
            .get(pt_idx)
            .or_else(|| model.primary_categories().get(pt_idx))
        && !cat.is_empty()
    {
        parts.push(cat.clone());
    }
    if cfg.show_val {
        let fmt = if !cfg.source_linked {
            cfg.num_fmt.as_deref()
        } else {
            cfg.num_fmt.as_deref().or(ser.val_num_fmt.as_deref())
        };
        let txt = match fmt {
            Some(code) => format_excel_number_with_epoch(val, code, model.date_1904),
            None => format_general(val),
        };
        parts.push(txt);
    }
    if cfg.show_percent
        && let Some(p) = pct
    {
        parts.push(format!("{p:.0}%"));
    }
    if cfg.show_bubble_size
        && let Some(b) = bubble_sz
    {
        parts.push(format_general(b));
    }
    parts.join(sep)
}

#[allow(clippy::too_many_arguments)]
fn push_cartesian_data_label(
    model: &ChartModel,
    plot: &PlotSpec,
    ser: &SeriesSpec,
    pt_idx: usize,
    raw_val: f64,
    pct: Option<f64>,
    cx: f64,
    out_y: f64,
    in_y: f64,
    scale: &AxisScale,
    theme: &ChartTheme,
    labels: &mut Vec<PlacedLabel>,
) {
    let cfg = effective_label_config(plot, ser, pt_idx);
    if !cfg.any_enabled() {
        return;
    }
    let disp_val = scale.display_value(raw_val);
    let txt = if let Some(p) = pct
        && cfg.show_val
        && !cfg.show_percent
    {
        format!("{p:.0}%")
    } else {
        format_data_label_text(model, ser, pt_idx, disp_val, pct, None, &cfg)
    };
    if txt.is_empty() {
        return;
    }
    let fsz = cfg.font_size_pt.unwrap_or(7.5);
    let lw = estimate_text_width(&txt, fsz);
    let ly = match cfg.pos {
        Some(DataLabelPos::Center | DataLabelPos::InsideEnd | DataLabelPos::InsideBase) => in_y,
        _ => out_y,
    };
    let color = cfg
        .text_color
        .as_ref()
        .map(|c| theme.resolve_color(c))
        .unwrap_or(ColorRef::rgb(30, 41, 59));
    labels.push(PlacedLabel {
        x: cx - lw * 0.5,
        y: ly,
        w: lw,
        h: fsz + 2.0,
        text: txt,
        color,
        font_size: fsz,
        bold: cfg.bold,
        anchor_x: cx,
        anchor_y: ly,
        leader_line: false,
    });
}

fn text_op(
    x: f64,
    y: f64,
    text: String,
    font_size_px: f64,
    bold: bool,
    color: ColorRef,
    width_px: f64,
) -> PaintOp {
    PaintOp::TextRun {
        x,
        y,
        text,
        font_family: "'Noto Sans KR', sans-serif".to_string(),
        font_size_px,
        bold,
        italic: false,
        underline: false,
        strikeout: false,
        color,
        width_px,
    }
}

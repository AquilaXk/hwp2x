//! Chart region layout solver: title, multi-position legend (`r`/`l`/`t`/`b`/`tr` + overlay),
//! primary/secondary axis group binding, data-table reservation, and label collision avoidance.

use crate::ooxml_chart::theme::ChartTheme;
use crate::ooxml_chart::types::*;
use crate::units::ColorRef;

/// Axis-aligned layout rectangle in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayoutRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl LayoutRect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    pub fn right(self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(self) -> f64 {
        self.y + self.h
    }

    pub fn center_x(self) -> f64 {
        self.x + self.w * 0.5
    }

    pub fn center_y(self) -> f64 {
        self.y + self.h * 0.5
    }
}

/// Visual swatch style for a legend entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegendSwatchKind {
    Box,
    Line { has_marker: bool },
}

/// A single visible legend item with resolved color and text styling.
#[derive(Debug, Clone, PartialEq)]
pub struct LegendItem {
    pub label: String,
    pub color: ColorRef,
    pub swatch: LegendSwatchKind,
    pub text_color: ColorRef,
    pub bold: bool,
    pub width_px: f64,
}

/// Positioned legend rows ready for painting.
#[derive(Debug, Clone, Default)]
pub struct LegendLayout {
    pub rect: LayoutRect,
    pub rows: Vec<Vec<LegendItem>>,
    pub vertical: bool,
    pub row_height: f64,
}

/// Resolved axis binding for a single [`PlotSpec`] (supporting primary + secondary dual axes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlotAxisBinding {
    pub plot_idx: usize,
    pub cat_axis_idx: Option<usize>,
    pub val_axis_idx: Option<usize>,
    /// `0` = primary left/bottom axis group, `1` = secondary right/top axis group.
    pub axis_group: u8,
}

/// Computed layout geometry for all regions of a [`ChartModel`].
#[derive(Debug, Clone)]
pub struct ChartLayout {
    pub outer: LayoutRect,
    pub title_rect: Option<LayoutRect>,
    pub legend: Option<LegendLayout>,
    pub data_table_rect: Option<LayoutRect>,
    pub plot_rect: LayoutRect,
    pub bindings: Vec<PlotAxisBinding>,
    pub primary_val_axis: Option<usize>,
    pub secondary_val_axis: Option<usize>,
    pub primary_cat_axis: Option<usize>,
    pub secondary_cat_axis: Option<usize>,
}

/// Estimate rendered text width in px (accounting for wide CJK glyphs vs narrow ASCII).
pub fn estimate_text_width(text: &str, font_size: f64) -> f64 {
    let mut units = 0.0f64;
    for ch in text.chars() {
        if ch.is_ascii() {
            units += 0.56;
        } else {
            units += 1.0;
        }
    }
    (units * font_size).max(8.0)
}

/// Match each [`PlotSpec`]'s `<c:axId>` list against declared [`ChartModel::axes`] to assign
/// primary (`0`) and secondary (`1`) axis groups.
pub fn resolve_axis_bindings(model: &ChartModel) -> Vec<PlotAxisBinding> {
    let mut bindings = Vec::with_capacity(model.plots.len());
    let mut primary_val_id: Option<u64> = None;

    for (pi, plot) in model.plots.iter().enumerate() {
        if plot.family.is_pie_like() {
            bindings.push(PlotAxisBinding {
                plot_idx: pi,
                cat_axis_idx: None,
                val_axis_idx: None,
                axis_group: 0,
            });
            continue;
        }

        let mut matched: Vec<usize> = Vec::new();
        for &ax_id in &plot.ax_ids {
            if let Some(pos) = model.axes.iter().position(|a| a.id == ax_id) {
                matched.push(pos);
            }
        }

        let (cat_idx, val_idx) = if matched.is_empty() {
            // Fallback when XML omits explicit axId bindings
            let c = model
                .axes
                .iter()
                .position(|a| matches!(a.kind, AxisKind::Cat | AxisKind::Date));
            let v = model
                .axes
                .iter()
                .enumerate()
                .find(|&(i, a)| a.kind == AxisKind::Val && Some(i) != c)
                .map(|(i, _)| i);
            (c, v)
        } else if matches!(plot.family, ChartFamily::Scatter | ChartFamily::Bubble) {
            // Both axes are Val: pick horizontal (Bottom/Top) as X/cat and vertical (Left/Right) as Y/val.
            let x_ax = matched
                .iter()
                .copied()
                .find(|&i| matches!(model.axes[i].pos, AxisPos::Bottom | AxisPos::Top))
                .or_else(|| matched.first().copied());
            let y_ax = matched
                .iter()
                .copied()
                .find(|&i| Some(i) != x_ax)
                .or_else(|| matched.get(1).copied());
            (x_ax, y_ax)
        } else {
            let c_ax = matched
                .iter()
                .copied()
                .find(|&i| {
                    matches!(
                        model.axes[i].kind,
                        AxisKind::Cat | AxisKind::Date | AxisKind::Ser
                    )
                })
                .or_else(|| matched.first().copied());
            let v_ax = matched
                .iter()
                .copied()
                .find(|&i| model.axes[i].kind == AxisKind::Val && Some(i) != c_ax)
                .or_else(|| matched.iter().copied().find(|&i| Some(i) != c_ax));
            (c_ax, v_ax)
        };

        let val_id = val_idx.map(|i| model.axes[i].id);
        let group = match (primary_val_id, val_id) {
            (None, Some(id)) => {
                primary_val_id = Some(id);
                0
            }
            (Some(pid), Some(id)) if id != pid => 1,
            _ => {
                // Also detect explicit right/top axis pos as secondary if primary already exists
                if let Some(vi) = val_idx
                    && matches!(model.axes[vi].pos, AxisPos::Right | AxisPos::Top)
                    && pi > 0
                {
                    1
                } else {
                    0
                }
            }
        };

        bindings.push(PlotAxisBinding {
            plot_idx: pi,
            cat_axis_idx: cat_idx,
            val_axis_idx: val_idx,
            axis_group: group,
        });
    }

    bindings
}

/// Collect visible legend items across all plots (or categories for pie-like charts).
pub fn collect_legend_items(model: &ChartModel, theme: &ChartTheme) -> Vec<LegendItem> {
    let entries_overrides = model
        .legend
        .as_ref()
        .map(|l| l.entries.as_slice())
        .unwrap_or(&[]);

    let is_deleted =
        |idx: usize| -> bool { entries_overrides.iter().any(|e| e.idx == idx && e.delete) };
    let entry_style = |idx: usize| -> (ColorRef, bool) {
        if let Some(ov) = entries_overrides.iter().find(|e| e.idx == idx) {
            let col = ov
                .text_color
                .as_ref()
                .map(|c| theme.resolve_color(c))
                .unwrap_or(ColorRef::rgb(51, 65, 85));
            (col, ov.bold)
        } else {
            (ColorRef::rgb(51, 65, 85), false)
        }
    };

    let primary_family = model.primary_family();
    if model.plots.len() == 1 && primary_family.is_pie_like() {
        let cats = model.primary_categories();
        let ser = model.plots[0].series.first();
        let count = cats.len().max(ser.map(|s| s.values.len()).unwrap_or(0));
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            if is_deleted(i) {
                continue;
            }
            let label = cats
                .get(i)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("{}", i + 1));
            let color = ser
                .and_then(|s| s.data_points.iter().find(|d| d.idx == i))
                .and_then(|d| theme.resolve_shape_fill_color(&d.sp_pr))
                .unwrap_or_else(|| theme.series_color(i));
            let (text_color, bold) = entry_style(i);
            let width_px = estimate_text_width(&label, 8.5) + 22.0;
            out.push(LegendItem {
                label,
                color,
                swatch: LegendSwatchKind::Box,
                text_color,
                bold,
                width_px,
            });
        }
        return out;
    }

    let mut out = Vec::new();
    let mut global_idx = 0usize;
    for plot in &model.plots {
        let swatch = match plot.family {
            ChartFamily::Line | ChartFamily::Line3D => LegendSwatchKind::Line {
                has_marker: plot.show_markers,
            },
            ChartFamily::Scatter => LegendSwatchKind::Line {
                has_marker: plot.scatter_style.draws_marker(),
            },
            _ => LegendSwatchKind::Box,
        };
        for ser in &plot.series {
            let idx = global_idx;
            global_idx += 1;
            if is_deleted(idx) {
                continue;
            }
            let color = theme
                .resolve_shape_fill_color(&ser.sp_pr)
                .or_else(|| {
                    ser.sp_pr
                        .line
                        .as_ref()
                        .and_then(|l| theme.resolve_line_color(l))
                })
                .unwrap_or_else(|| theme.series_color(idx));
            let (text_color, bold) = entry_style(idx);
            let width_px = estimate_text_width(&ser.name, 8.5) + 22.0;
            out.push(LegendItem {
                label: ser.name.clone(),
                color,
                swatch,
                text_color,
                bold,
                width_px,
            });
        }
    }
    out
}

/// Compute the full [`ChartLayout`] for `model` inside `(x, y, width, height)`.
pub fn compute_chart_layout(
    model: &ChartModel,
    theme: &ChartTheme,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> ChartLayout {
    let outer = LayoutRect::new(x, y, width.max(40.0), height.max(40.0));
    let bindings = resolve_axis_bindings(model);

    let primary_cat_axis = bindings
        .iter()
        .find(|b| b.axis_group == 0)
        .and_then(|b| b.cat_axis_idx);
    let primary_val_axis = bindings
        .iter()
        .find(|b| b.axis_group == 0)
        .and_then(|b| b.val_axis_idx);
    let secondary_val_axis = bindings
        .iter()
        .find(|b| b.axis_group == 1)
        .and_then(|b| b.val_axis_idx);
    let secondary_cat_axis = bindings
        .iter()
        .find(|b| b.axis_group == 1)
        .and_then(|b| b.cat_axis_idx)
        .filter(|&i| Some(i) != primary_cat_axis);

    let mut top = outer.y + 10.0;
    let mut bottom = outer.bottom() - 8.0;
    let mut left = outer.x + 10.0;
    let mut right = outer.right() - 10.0;

    // 1. Title reservation
    let title_text = model.effective_title();
    let title_overlay = model.title.as_ref().is_some_and(|t| t.overlay);
    let title_rect = if let Some(ref txt) = title_text {
        let title_h = 20.0;
        let r = LayoutRect::new(
            outer.x + 12.0,
            outer.y + 6.0,
            (outer.w - 24.0).max(20.0),
            title_h,
        );
        if !title_overlay {
            top = outer.y + 28.0;
        }
        let _ = txt;
        Some(r)
    } else {
        None
    };

    // 2. Legend reservation (suppressed completely when `legend_absent` or `model.legend.is_none()`)
    let legend_layout = if !model.legend_absent
        && let Some(leg_spec) = &model.legend
    {
        let items = collect_legend_items(model, theme);
        if items.is_empty() {
            None
        } else {
            let row_h = 14.0;
            match leg_spec.pos {
                LegendPos::Top => {
                    let avail_w = (right - left).max(60.0);
                    let rows = wrap_legend_rows(&items, avail_w);
                    let leg_h = (rows.len() as f64) * row_h + 4.0;
                    let rect = LayoutRect::new(left, top, avail_w, leg_h);
                    if !leg_spec.overlay {
                        top += leg_h + 4.0;
                    }
                    Some(LegendLayout {
                        rect,
                        rows,
                        vertical: false,
                        row_height: row_h,
                    })
                }
                LegendPos::Bottom => {
                    let avail_w = (right - left).max(60.0);
                    let rows = wrap_legend_rows(&items, avail_w);
                    let leg_h = (rows.len() as f64) * row_h + 4.0;
                    let rect = LayoutRect::new(left, bottom - leg_h, avail_w, leg_h);
                    if !leg_spec.overlay {
                        bottom -= leg_h + 4.0;
                    }
                    Some(LegendLayout {
                        rect,
                        rows,
                        vertical: false,
                        row_height: row_h,
                    })
                }
                LegendPos::Right | LegendPos::TopRight => {
                    let max_item_w = items
                        .iter()
                        .map(|it| it.width_px)
                        .fold(48.0f64, f64::max)
                        .min(outer.w * 0.34);
                    let leg_h = ((items.len() as f64) * row_h + 6.0).min((bottom - top).max(20.0));
                    let ly = if leg_spec.pos == LegendPos::TopRight {
                        top
                    } else {
                        top + ((bottom - top) - leg_h).max(0.0) * 0.5
                    };
                    let rect = LayoutRect::new(right - max_item_w, ly, max_item_w, leg_h);
                    if !leg_spec.overlay {
                        right -= max_item_w + 6.0;
                    }
                    let rows = items.into_iter().map(|it| vec![it]).collect();
                    Some(LegendLayout {
                        rect,
                        rows,
                        vertical: true,
                        row_height: row_h,
                    })
                }
                LegendPos::Left => {
                    let max_item_w = items
                        .iter()
                        .map(|it| it.width_px)
                        .fold(48.0f64, f64::max)
                        .min(outer.w * 0.34);
                    let leg_h = ((items.len() as f64) * row_h + 6.0).min((bottom - top).max(20.0));
                    let ly = top + ((bottom - top) - leg_h).max(0.0) * 0.5;
                    let rect = LayoutRect::new(left, ly, max_item_w, leg_h);
                    if !leg_spec.overlay {
                        left += max_item_w + 6.0;
                    }
                    let rows = items.into_iter().map(|it| vec![it]).collect();
                    Some(LegendLayout {
                        rect,
                        rows,
                        vertical: true,
                        row_height: row_h,
                    })
                }
            }
        }
    } else {
        None
    };

    // 3. Axis & Data Table margins for non-pie / non-radar charts
    let primary_family = model.primary_family();
    let is_radial = primary_family.is_pie_like() || primary_family == ChartFamily::Radar;
    let mut data_table_rect = None;

    if !is_radial {
        let is_horiz_bar = primary_family.is_horizontal_bar();
        let val_title_present = primary_val_axis
            .and_then(|i| model.axes.get(i))
            .and_then(|a| a.title.as_ref())
            .is_some_and(|t| !t.text.trim().is_empty());
        let sec_val_title_present = secondary_val_axis
            .and_then(|i| model.axes.get(i))
            .and_then(|a| a.title.as_ref())
            .is_some_and(|t| !t.text.trim().is_empty());
        let cat_title_present = primary_cat_axis
            .and_then(|i| model.axes.get(i))
            .and_then(|a| a.title.as_ref())
            .is_some_and(|t| !t.text.trim().is_empty());

        let has_multi_lvl = model
            .plots
            .first()
            .and_then(|p| p.series.first())
            .is_some_and(|s| s.multi_level_categories.len() > 1);

        // Left axis space
        let left_axis_w = if is_horiz_bar {
            let max_cat_w = model
                .primary_categories()
                .iter()
                .map(|c| estimate_text_width(c, 8.5))
                .fold(32.0f64, f64::max)
                .min(outer.w * 0.25);
            max_cat_w + if cat_title_present { 22.0 } else { 10.0 }
        } else {
            let left_deleted = primary_val_axis
                .and_then(|i| model.axes.get(i))
                .is_some_and(|a| a.delete || a.tick_lbl_pos == TickLabelPos::None);
            let base = if left_deleted { 8.0 } else { 38.0 };
            base + if val_title_present { 16.0 } else { 0.0 }
        };
        left += left_axis_w;

        // Right secondary value axis space
        if let Some(sv_idx) = secondary_val_axis
            && let Some(sv) = model.axes.get(sv_idx)
            && !sv.delete
            && sv.tick_lbl_pos != TickLabelPos::None
        {
            right -= 38.0 + if sec_val_title_present { 16.0 } else { 0.0 };
        } else if primary_family.is_3d() {
            right -= 16.0;
        }

        // Top display units / secondary cat axis / 3D headroom
        let has_disp_unit = primary_val_axis
            .and_then(|i| model.axes.get(i))
            .is_some_and(|a| a.disp_unit_builtin.is_some() || a.disp_unit_custom.is_some());
        if has_disp_unit {
            top += 14.0;
        }
        if secondary_cat_axis.is_some() {
            top += 18.0;
        }
        if primary_family.is_3d() {
            top += 12.0;
        }

        // Data table reservation below category axis
        if model.data_table.is_some() && !is_horiz_bar {
            let ser_count: usize = model.plots.iter().map(|p| p.series.len()).sum();
            let row_h = 14.0;
            let table_h = ((ser_count + 1) as f64 * row_h).min((bottom - top) * 0.42);
            let table_left = left;
            let table_w = (right - left).max(40.0);
            data_table_rect = Some(LayoutRect::new(
                table_left,
                bottom - table_h,
                table_w,
                table_h,
            ));
            bottom -= table_h + 4.0;
        } else {
            let mut bot_axis_h = 18.0;
            if has_multi_lvl {
                bot_axis_h += 14.0;
            }
            if cat_title_present && !is_horiz_bar {
                bot_axis_h += 14.0;
            }
            if val_title_present && is_horiz_bar {
                bot_axis_h += 14.0;
            }
            bottom -= bot_axis_h;
        }
    }

    let plot_w = (right - left).max(36.0);
    let plot_h = (bottom - top).max(30.0);
    let plot_rect = LayoutRect::new(left, top, plot_w, plot_h);

    ChartLayout {
        outer,
        title_rect,
        legend: legend_layout,
        data_table_rect,
        plot_rect,
        bindings,
        primary_val_axis,
        secondary_val_axis,
        primary_cat_axis,
        secondary_cat_axis,
    }
}

fn wrap_legend_rows(items: &[LegendItem], max_width: f64) -> Vec<Vec<LegendItem>> {
    let mut rows: Vec<Vec<LegendItem>> = Vec::new();
    let mut cur_row: Vec<LegendItem> = Vec::new();
    let mut cur_w = 0.0f64;

    for item in items {
        let w = item.width_px.min(max_width);
        if !cur_row.is_empty() && cur_w + w > max_width {
            rows.push(cur_row);
            cur_row = Vec::new();
            cur_w = 0.0;
        }
        let mut cloned = item.clone();
        cloned.width_px = w;
        cur_row.push(cloned);
        cur_w += w;
    }
    if !cur_row.is_empty() {
        rows.push(cur_row);
    }
    rows
}

/// Positioned label box for collision avoidance.
#[derive(Debug, Clone)]
pub struct PlacedLabel {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub text: String,
    pub color: ColorRef,
    pub font_size: f64,
    pub bold: bool,
    pub anchor_x: f64,
    pub anchor_y: f64,
    pub leader_line: bool,
}

/// Nudge overlapping data labels vertically within `bounds` to avoid text collisions.
pub fn resolve_label_collisions(labels: &mut [PlacedLabel], bounds: LayoutRect) {
    if labels.len() < 2 {
        return;
    }
    let min_gap = 2.0;
    for _pass in 0..4 {
        let mut moved = false;
        for i in 0..labels.len() {
            for j in (i + 1)..labels.len() {
                let a = &labels[i];
                let b = &labels[j];
                let overlap_x = a.x < b.x + b.w + min_gap && a.x + a.w + min_gap > b.x;
                let overlap_y = a.y - a.h < b.y && a.y > b.y - b.h;
                if overlap_x && overlap_y {
                    let dy = (a.h.max(b.h) + min_gap) * 0.55;
                    if a.y <= b.y {
                        labels[i].y = (labels[i].y - dy * 0.5).max(bounds.y + labels[i].h);
                        labels[j].y = (labels[j].y + dy * 0.5).min(bounds.bottom() - 2.0);
                    } else {
                        labels[i].y = (labels[i].y + dy * 0.5).min(bounds.bottom() - 2.0);
                        labels[j].y = (labels[j].y - dy * 0.5).max(bounds.y + labels[j].h);
                    }
                    moved = true;
                }
            }
        }
        if !moved {
            break;
        }
    }
}

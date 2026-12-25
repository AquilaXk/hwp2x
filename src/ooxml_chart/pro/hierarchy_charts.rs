//! Hierarchical charts: exact Bruls-Huizing-van Wijk Squarified Treemap and concentric radial
//! Sunburst ring chart, emitting `paint::PaintCommand`s.

use crate::ooxml_chart::axis::format_general;
use crate::ooxml_chart::layout::estimate_text_width;
use crate::ooxml_chart::theme::ChartTheme;
use crate::paint::{
    FillRule, PaintBrush, PaintColor, PaintCommand, StrokeStyle, TextDecorations, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, TAU};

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

/// Recursive hierarchical data node shared by Treemap and Sunburst charts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HierarchyNode {
    pub label: String,
    /// Numeric weight for leaf nodes (branches automatically sum their children when non-empty).
    pub value: f64,
    pub color: Option<PaintColor>,
    pub children: Vec<HierarchyNode>,
}

impl HierarchyNode {
    pub fn leaf(label: impl Into<String>, value: f64) -> Self {
        Self {
            label: label.into(),
            value: if value.is_finite() {
                value.max(0.0)
            } else {
                0.0
            },
            color: None,
            children: Vec::new(),
        }
    }

    pub fn branch(label: impl Into<String>, children: Vec<HierarchyNode>) -> Self {
        Self {
            label: label.into(),
            value: 0.0,
            color: None,
            children,
        }
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }

    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    /// Effective positive weight: sum of children for branch nodes, or own value for leaves.
    pub fn effective_value(&self) -> f64 {
        if self.children.is_empty() {
            if self.value.is_finite() {
                self.value.max(0.0)
            } else {
                0.0
            }
        } else {
            self.children.iter().map(Self::effective_value).sum()
        }
    }

    /// Maximum depth of this subtree (`1` for a single leaf).
    pub fn max_depth(&self) -> usize {
        if self.children.is_empty() {
            1
        } else {
            1 + self.children.iter().map(Self::max_depth).max().unwrap_or(0)
        }
    }
}

// ============================================================================
// 1. Squarified Treemap (Exact Bruls-Huizing-van Wijk 2000 Algorithm)
// ============================================================================

/// Configuration for Squarified Treemap layout & rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct TreemapConfig {
    pub title: Option<String>,
    /// Optional inner padding around nested branch sub-regions (`0.0` preserves exact area tiling).
    pub padding: f64,
    /// Optional header banner height for nested branch nodes (`0.0` preserves exact area tiling).
    pub header_height: f64,
    pub show_labels: bool,
    pub show_values: bool,
    pub border_width: f64,
    pub border_color: PaintColor,
}

impl Default for TreemapConfig {
    fn default() -> Self {
        Self {
            title: None,
            padding: 0.0,
            header_height: 0.0,
            show_labels: true,
            show_values: true,
            border_width: 1.0,
            border_color: PaintColor::WHITE,
        }
    }
}

/// One laid-out tile (branch or leaf) produced by [`squarify_treemap`].
#[derive(Debug, Clone, PartialEq)]
pub struct TreemapTile {
    pub label: String,
    pub value: f64,
    pub depth: usize,
    pub branch_index: usize,
    pub is_leaf: bool,
    pub rect: RectPx,
    pub color: PaintColor,
}

impl TreemapTile {
    pub fn area(&self) -> f64 {
        self.rect.width * self.rect.height
    }

    /// Aspect ratio `>= 1.0` (`max(w/h, h/w)`), or `f64::INFINITY` if degenerate.
    pub fn aspect_ratio(&self) -> f64 {
        let w = self.rect.width;
        let h = self.rect.height;
        if w <= 1e-12 || h <= 1e-12 {
            f64::INFINITY
        } else {
            (w / h).max(h / w)
        }
    }
}

/// Bruls-Huizing-van Wijk worst-aspect-ratio metric for a candidate row of areas along side `s`:
///
/// `worst(R, s) = max(s^2 * r_max / S^2, S^2 / (s^2 * r_min))`
pub fn squarify_worst_ratio(row_areas: &[f64], side_len: f64) -> f64 {
    if row_areas.is_empty() || side_len <= 1e-12 {
        return f64::INFINITY;
    }
    let mut sum = 0.0;
    let mut r_min = f64::INFINITY;
    let mut r_max = 0.0_f64;
    for &a in row_areas {
        if a <= 0.0 {
            return f64::INFINITY;
        }
        sum += a;
        r_min = r_min.min(a);
        r_max = r_max.max(a);
    }
    if sum <= 1e-18 || r_min <= 1e-18 {
        return f64::INFINITY;
    }
    let s2 = side_len * side_len;
    let sum2 = sum * sum;
    ((s2 * r_max) / sum2).max(sum2 / (s2 * r_min))
}

/// Partition `bounds` into exact area-conserving rectangles using the Bruls-Huizing-van Wijk
/// Squarified Treemap algorithm.
///
/// Returns `(original_index, RectPx)` pairs for all items with positive finite weight.
/// The sum of returned rectangle areas equals `bounds.width * bounds.height` up to floating-point
/// epsilon.
pub fn squarify_slice(weights: &[f64], bounds: RectPx) -> Vec<(usize, RectPx)> {
    let total_area = bounds.width * bounds.height;
    if bounds.width <= 1e-12 || bounds.height <= 1e-12 || total_area <= 1e-18 {
        return Vec::new();
    }

    let mut items: Vec<(usize, f64)> = weights
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| {
            if w.is_finite() && w > 0.0 {
                Some((i, w))
            } else {
                None
            }
        })
        .collect();

    if items.is_empty() {
        return Vec::new();
    }

    // Bruls-Huizing-van Wijk requires descending sort by weight.
    items.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let total_weight: f64 = items.iter().map(|&(_, w)| w).sum();
    if total_weight <= 1e-18 {
        return Vec::new();
    }

    // Scale weights to exact target areas summing to `bounds.width * bounds.height`.
    let scaled: Vec<(usize, f64)> = items
        .into_iter()
        .map(|(idx, w)| (idx, (w / total_weight) * total_area))
        .collect();

    let mut result = Vec::with_capacity(scaled.len());
    let mut rem_x = bounds.x;
    let mut rem_y = bounds.y;
    let mut rem_w = bounds.width;
    let mut rem_h = bounds.height;

    let mut cursor = 0usize;
    let n = scaled.len();

    while cursor < n {
        let short_side = rem_w.min(rem_h);
        let mut row_indices: Vec<(usize, f64)> = vec![scaled[cursor]];
        let mut row_areas: Vec<f64> = vec![scaled[cursor].1];
        cursor += 1;

        while cursor < n {
            let candidate = scaled[cursor];
            let cur_worst = squarify_worst_ratio(&row_areas, short_side);
            row_areas.push(candidate.1);
            let next_worst = squarify_worst_ratio(&row_areas, short_side);
            if next_worst <= cur_worst + 1e-12 {
                row_indices.push(candidate);
                cursor += 1;
            } else {
                row_areas.pop();
                break;
            }
        }

        let row_sum: f64 = row_areas.iter().sum();
        let is_last_strip = cursor >= n;

        if rem_w >= rem_h {
            // Vertical strip on the left edge along height `rem_h`
            let strip_w = if is_last_strip {
                rem_w
            } else if rem_h > 1e-12 {
                (row_sum / rem_h).min(rem_w)
            } else {
                0.0
            };

            let mut cur_y = rem_y;
            let row_len = row_indices.len();
            for (k, &(orig_idx, area)) in row_indices.iter().enumerate() {
                let h = if k + 1 == row_len {
                    (rem_y + rem_h - cur_y).max(0.0)
                } else if row_sum > 1e-18 {
                    (area / row_sum) * rem_h
                } else {
                    0.0
                };
                result.push((
                    orig_idx,
                    RectPx {
                        x: rem_x,
                        y: cur_y,
                        width: strip_w.max(0.0),
                        height: h.max(0.0),
                    },
                ));
                cur_y += h;
            }

            rem_x += strip_w;
            rem_w = (rem_w - strip_w).max(0.0);
        } else {
            // Horizontal strip along the top edge along width `rem_w`
            let strip_h = if is_last_strip {
                rem_h
            } else if rem_w > 1e-12 {
                (row_sum / rem_w).min(rem_h)
            } else {
                0.0
            };

            let mut cur_x = rem_x;
            let row_len = row_indices.len();
            for (k, &(orig_idx, area)) in row_indices.iter().enumerate() {
                let w = if k + 1 == row_len {
                    (rem_x + rem_w - cur_x).max(0.0)
                } else if row_sum > 1e-18 {
                    (area / row_sum) * rem_w
                } else {
                    0.0
                };
                result.push((
                    orig_idx,
                    RectPx {
                        x: cur_x,
                        y: rem_y,
                        width: w.max(0.0),
                        height: strip_h.max(0.0),
                    },
                ));
                cur_x += w;
            }

            rem_y += strip_h;
            rem_h = (rem_h - strip_h).max(0.0);
        }
    }

    result
}

/// Recursively compute a Squarified Treemap over hierarchical `nodes` inside `bounds`.
pub fn squarify_treemap(
    nodes: &[HierarchyNode],
    bounds: RectPx,
    config: &TreemapConfig,
    theme: &ChartTheme,
) -> Vec<TreemapTile> {
    let mut tiles = Vec::new();
    squarify_recursive(nodes, bounds, 0, None, config, theme, &mut tiles);
    tiles
}

fn squarify_recursive(
    nodes: &[HierarchyNode],
    bounds: RectPx,
    depth: usize,
    inherited_branch: Option<(usize, PaintColor)>,
    config: &TreemapConfig,
    theme: &ChartTheme,
    out: &mut Vec<TreemapTile>,
) {
    if nodes.is_empty() || bounds.width <= 1e-9 || bounds.height <= 1e-9 {
        return;
    }

    let weights: Vec<f64> = nodes.iter().map(HierarchyNode::effective_value).collect();
    let rects = squarify_slice(&weights, bounds);

    for (orig_idx, rect) in rects {
        let node = &nodes[orig_idx];
        let val = weights[orig_idx];
        let (branch_idx, branch_color) = match inherited_branch {
            Some((bi, bc)) => (bi, bc),
            None => {
                let c = node
                    .color
                    .unwrap_or_else(|| PaintColor::from(theme.series_color(orig_idx)));
                (orig_idx, c)
            }
        };

        let tile_color = if let Some(explicit) = node.color {
            explicit
        } else if depth == 0 {
            branch_color
        } else {
            // Subtle deterministic shade variation for nested children within their branch hue
            let step = ((orig_idx % 5) as f32) * 0.08;
            let depth_lift = ((depth.saturating_sub(1)) as f32 * 0.10).min(0.35);
            branch_color.lighten((depth_lift + step).clamp(0.0, 0.55))
        };

        let is_leaf = node.children.is_empty();
        out.push(TreemapTile {
            label: node.label.clone(),
            value: val,
            depth,
            branch_index: branch_idx,
            is_leaf,
            rect,
            color: tile_color,
        });

        if !is_leaf {
            let pad = config.padding.max(0.0);
            let hdr = if rect.height > config.header_height + pad * 2.0 + 4.0 {
                config.header_height.max(0.0)
            } else {
                0.0
            };
            let child_bounds = RectPx {
                x: rect.x + pad,
                y: rect.y + pad + hdr,
                width: (rect.width - pad * 2.0).max(0.0),
                height: (rect.height - pad * 2.0 - hdr).max(0.0),
            };
            if child_bounds.width > 1e-9 && child_bounds.height > 1e-9 {
                squarify_recursive(
                    &node.children,
                    child_bounds,
                    depth + 1,
                    Some((branch_idx, branch_color)),
                    config,
                    theme,
                    out,
                );
            }
        }
    }
}

/// Compute layout and render a Squarified Treemap into `PaintCommand`s.
pub fn render_treemap(
    nodes: &[HierarchyNode],
    viewport: RectPx,
    config: &TreemapConfig,
    theme: &ChartTheme,
) -> (Vec<TreemapTile>, Vec<PaintCommand>) {
    let mut cmds = Vec::new();
    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });

    let title_h = if let Some(title) = &config.title
        && !title.trim().is_empty()
    {
        let fs = 12.5;
        let tw = estimate_text_width(title, fs);
        let tx = (viewport.x + (viewport.width - tw) * 0.5).max(viewport.x + 6.0);
        cmds.push(make_text_cmd(
            tx,
            viewport.y + 17.0,
            title.clone(),
            fs,
            true,
            PaintColor::rgb(15, 23, 42),
        ));
        24.0
    } else {
        0.0
    };

    let map_bounds = RectPx {
        x: viewport.x,
        y: viewport.y + title_h,
        width: viewport.width.max(0.0),
        height: (viewport.height - title_h).max(0.0),
    };

    let tiles = squarify_treemap(nodes, map_bounds, config, theme);

    for tile in &tiles {
        let fill_color = if tile.is_leaf {
            tile.color
        } else {
            tile.color.darken(0.12)
        };
        cmds.push(PaintCommand::FillRect {
            rect: tile.rect,
            brush: PaintBrush::Solid(fill_color),
        });
        if config.border_width > 0.0 {
            cmds.push(PaintCommand::StrokeRect {
                rect: tile.rect,
                stroke: StrokeStyle::solid(config.border_width),
                color: config.border_color,
            });
        }

        if config.show_labels && !tile.label.is_empty() {
            let lum = 0.299 * (fill_color.r as f64)
                + 0.587 * (fill_color.g as f64)
                + 0.114 * (fill_color.b as f64);
            let txt_col = if lum < 145.0 {
                PaintColor::WHITE
            } else {
                PaintColor::rgb(15, 23, 42)
            };

            if !tile.is_leaf && config.header_height >= 10.0 && tile.rect.width >= 26.0 {
                cmds.push(make_text_cmd(
                    tile.rect.x + 4.0,
                    tile.rect.y + 11.0,
                    tile.label.clone(),
                    8.5,
                    true,
                    txt_col,
                ));
            } else if tile.is_leaf && tile.rect.width >= 24.0 && tile.rect.height >= 14.0 {
                let fs = (tile.rect.height * 0.22).clamp(7.5, 11.0);
                cmds.push(make_text_cmd(
                    tile.rect.x + 4.0,
                    tile.rect.y + fs + 3.0,
                    tile.label.clone(),
                    fs,
                    true,
                    txt_col,
                ));
                if config.show_values && tile.rect.height >= fs * 2.4 + 6.0 {
                    cmds.push(make_text_cmd(
                        tile.rect.x + 4.0,
                        tile.rect.y + fs * 2.1 + 4.0,
                        format_general(tile.value),
                        (fs - 1.0).max(7.0),
                        false,
                        txt_col,
                    ));
                }
            }
        }
    }

    (tiles, cmds)
}

// ============================================================================
// 2. Sunburst Concentric Radial Ring Chart
// ============================================================================

/// Configuration for Sunburst concentric radial ring layout & rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct SunburstConfig {
    pub title: Option<String>,
    /// Starting angle in radians (`-FRAC_PI_2` = 12 o'clock).
    pub start_angle_rad: f64,
    /// Center hole radius as a fraction of the outer chart radius (`0.0..0.75`).
    pub inner_hole_ratio: f64,
    /// Optional radial gap in px between concentric rings.
    pub ring_gap_px: f64,
    pub show_labels: bool,
    pub border_width: f64,
    pub border_color: PaintColor,
}

impl Default for SunburstConfig {
    fn default() -> Self {
        Self {
            title: None,
            start_angle_rad: -FRAC_PI_2,
            inner_hole_ratio: 0.22,
            ring_gap_px: 0.5,
            show_labels: true,
            border_width: 1.0,
            border_color: PaintColor::WHITE,
        }
    }
}

/// One concentric annular sector produced by [`layout_sunburst`].
#[derive(Debug, Clone, PartialEq)]
pub struct SunburstArc {
    pub label: String,
    pub value: f64,
    pub depth: usize,
    pub branch_index: usize,
    pub is_leaf: bool,
    pub start_angle: f64,
    pub end_angle: f64,
    pub inner_radius: f64,
    pub outer_radius: f64,
    pub color: PaintColor,
}

impl SunburstArc {
    pub fn sweep_angle(&self) -> f64 {
        (self.end_angle - self.start_angle).max(0.0)
    }

    pub fn mid_angle(&self) -> f64 {
        0.5 * (self.start_angle + self.end_angle)
    }

    pub fn mid_radius(&self) -> f64 {
        0.5 * (self.inner_radius + self.outer_radius)
    }
}

/// Compute concentric radial ring geometry for a Sunburst chart.
///
/// The sum of sweep angles across depth-0 sectors equals `2π` (`TAU`) whenever total weight > 0,
/// and each branch's children partition their parent's exact angular span `[start_angle, end_angle]`.
pub fn layout_sunburst(
    nodes: &[HierarchyNode],
    viewport: RectPx,
    config: &SunburstConfig,
    theme: &ChartTheme,
) -> Vec<SunburstArc> {
    if nodes.is_empty() || viewport.width <= 1.0 || viewport.height <= 1.0 {
        return Vec::new();
    }

    let max_depth = nodes
        .iter()
        .map(HierarchyNode::max_depth)
        .max()
        .unwrap_or(0);
    if max_depth == 0 {
        return Vec::new();
    }

    let outer_r = (viewport.width.min(viewport.height) * 0.46).max(4.0);
    let inner_hole = outer_r * config.inner_hole_ratio.clamp(0.0, 0.75);
    let ring_step = (outer_r - inner_hole) / (max_depth as f64);
    let ring_gap = config.ring_gap_px.max(0.0).min(ring_step * 0.25);

    let mut arcs = Vec::new();
    sunburst_recursive(
        nodes,
        0,
        None,
        config.start_angle_rad,
        config.start_angle_rad + TAU,
        inner_hole,
        ring_step,
        ring_gap,
        theme,
        &mut arcs,
    );
    arcs
}

#[allow(clippy::too_many_arguments)]
fn sunburst_recursive(
    nodes: &[HierarchyNode],
    depth: usize,
    inherited_branch: Option<(usize, PaintColor)>,
    span_start: f64,
    span_end: f64,
    inner_hole: f64,
    ring_step: f64,
    ring_gap: f64,
    theme: &ChartTheme,
    out: &mut Vec<SunburstArc>,
) {
    let positive: Vec<(usize, &HierarchyNode, f64)> = nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let v = n.effective_value();
            if v > 0.0 { Some((i, n, v)) } else { None }
        })
        .collect();

    if positive.is_empty() {
        return;
    }

    let total: f64 = positive.iter().map(|&(_, _, v)| v).sum();
    if total <= 1e-18 {
        return;
    }

    let span = (span_end - span_start).max(0.0);
    let r_in =
        inner_hole + (depth as f64) * ring_step + if depth > 0 { ring_gap * 0.5 } else { 0.0 };
    let r_out = inner_hole + ((depth + 1) as f64) * ring_step - ring_gap * 0.5;

    let count = positive.len();
    let mut cur_a = span_start;

    for (pos_idx, &(orig_idx, node, val)) in positive.iter().enumerate() {
        let next_a = if pos_idx + 1 == count {
            span_end
        } else {
            cur_a + span * (val / total)
        };

        let (branch_idx, branch_color) = match inherited_branch {
            Some((bi, bc)) => (bi, bc),
            None => {
                let c = node
                    .color
                    .unwrap_or_else(|| PaintColor::from(theme.series_color(orig_idx)));
                (orig_idx, c)
            }
        };

        let arc_color = if let Some(explicit) = node.color {
            explicit
        } else if depth == 0 {
            branch_color
        } else {
            let lift = ((depth as f32) * 0.14 + ((orig_idx % 4) as f32) * 0.05).min(0.62);
            branch_color.lighten(lift)
        };

        let is_leaf = node.children.is_empty();
        out.push(SunburstArc {
            label: node.label.clone(),
            value: val,
            depth,
            branch_index: branch_idx,
            is_leaf,
            start_angle: cur_a,
            end_angle: next_a,
            inner_radius: r_in.max(0.0),
            outer_radius: r_out.max(r_in + 0.5),
            color: arc_color,
        });

        if !is_leaf {
            sunburst_recursive(
                &node.children,
                depth + 1,
                Some((branch_idx, branch_color)),
                cur_a,
                next_a,
                inner_hole,
                ring_step,
                ring_gap,
                theme,
                out,
            );
        }

        cur_a = next_a;
    }
}

/// Build an analytical cubic-Bezier annular sector `VectorPath` between `(r_in, r_out)` and
/// `[start_angle, end_angle]`.
pub fn annular_sector_path(
    cx: f64,
    cy: f64,
    r_in: f64,
    r_out: f64,
    start_angle: f64,
    end_angle: f64,
) -> VectorPath {
    let mut p = VectorPath::new();
    let sweep = (end_angle - start_angle).clamp(0.0, TAU);
    if sweep <= 1e-9 || r_out <= 1e-9 {
        return p;
    }

    let segments = ((sweep / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let delta = sweep / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    // Start at outer arc start
    let (ss, sc) = start_angle.sin_cos();
    p.move_to(cx + r_out * sc, cy + r_out * ss);

    // Outer arc forward (start_angle -> end_angle)
    for i in 0..segments {
        let a0 = start_angle + delta * (i as f64);
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let p0x = cx + r_out * c0;
        let p0y = cy + r_out * s0;
        let p3x = cx + r_out * c1;
        let p3y = cy + r_out * s1;

        let c1x = p0x - alpha * r_out * s0;
        let c1y = p0y + alpha * r_out * c0;
        let c2x = p3x + alpha * r_out * s1;
        let c2y = p3y - alpha * r_out * c1;

        p.cubic_to(c1x, c1y, c2x, c2y, p3x, p3y);
    }

    // Inner arc reverse (end_angle -> start_angle) or center point when r_in == 0
    if r_in <= 1e-6 {
        p.line_to(cx, cy);
    } else {
        let (es, ec) = end_angle.sin_cos();
        p.line_to(cx + r_in * ec, cy + r_in * es);
        let neg_delta = -delta;
        let neg_alpha = (4.0 / 3.0) * (neg_delta * 0.25).tan();
        for i in 0..segments {
            let a0 = end_angle + neg_delta * (i as f64);
            let a1 = a0 + neg_delta;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();

            let p0x = cx + r_in * c0;
            let p0y = cy + r_in * s0;
            let p3x = cx + r_in * c1;
            let p3y = cy + r_in * s1;

            let c1x = p0x - neg_alpha * r_in * s0;
            let c1y = p0y + neg_alpha * r_in * c0;
            let c2x = p3x + neg_alpha * r_in * s1;
            let c2y = p3y - neg_alpha * r_in * c1;

            p.cubic_to(c1x, c1y, c2x, c2y, p3x, p3y);
        }
    }

    p.close();
    p
}

/// Compute layout and render a Sunburst concentric radial ring chart into `PaintCommand`s.
pub fn render_sunburst(
    nodes: &[HierarchyNode],
    viewport: RectPx,
    config: &SunburstConfig,
    theme: &ChartTheme,
) -> (Vec<SunburstArc>, Vec<PaintCommand>) {
    let mut cmds = Vec::new();
    cmds.push(PaintCommand::FillRect {
        rect: viewport,
        brush: PaintBrush::Solid(PaintColor::WHITE),
    });

    let title_h = if let Some(title) = &config.title
        && !title.trim().is_empty()
    {
        let fs = 12.5;
        let tw = estimate_text_width(title, fs);
        let tx = (viewport.x + (viewport.width - tw) * 0.5).max(viewport.x + 6.0);
        cmds.push(make_text_cmd(
            tx,
            viewport.y + 17.0,
            title.clone(),
            fs,
            true,
            PaintColor::rgb(15, 23, 42),
        ));
        24.0
    } else {
        0.0
    };

    let plot = RectPx {
        x: viewport.x,
        y: viewport.y + title_h,
        width: viewport.width.max(0.0),
        height: (viewport.height - title_h).max(0.0),
    };

    let arcs = layout_sunburst(nodes, plot, config, theme);
    let cx = plot.x + plot.width * 0.5;
    let cy = plot.y + plot.height * 0.5;

    for arc in &arcs {
        let path = annular_sector_path(
            cx,
            cy,
            arc.inner_radius,
            arc.outer_radius,
            arc.start_angle,
            arc.end_angle,
        );
        cmds.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(arc.color),
        });
        if config.border_width > 0.0 {
            cmds.push(PaintCommand::StrokePath {
                path,
                stroke: StrokeStyle::solid(config.border_width),
                color: config.border_color,
            });
        }

        // Draw arc label if the annular sector has enough angular & radial room
        let arc_len = arc.sweep_angle() * arc.mid_radius();
        let ring_thick = arc.outer_radius - arc.inner_radius;
        if config.show_labels && !arc.label.is_empty() && arc_len >= 22.0 && ring_thick >= 12.0 {
            let mid_a = arc.mid_angle();
            let mid_r = arc.mid_radius();
            let lx = cx + mid_r * mid_a.cos();
            let ly = cy + mid_r * mid_a.sin() + 3.0;
            let fs = (ring_thick * 0.34).clamp(7.0, 10.0);
            let tw = estimate_text_width(&arc.label, fs);
            let lum = 0.299 * (arc.color.r as f64)
                + 0.587 * (arc.color.g as f64)
                + 0.114 * (arc.color.b as f64);
            let txt_col = if lum < 145.0 {
                PaintColor::WHITE
            } else {
                PaintColor::rgb(15, 23, 42)
            };
            cmds.push(make_text_cmd(
                lx - tw * 0.5,
                ly,
                arc.label.clone(),
                fs,
                arc.depth == 0,
                txt_col,
            ));
        }
    }

    (arcs, cmds)
}

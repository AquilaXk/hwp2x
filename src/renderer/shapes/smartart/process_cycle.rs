//! SmartArt Process diagrams (Chevron Flow, Stepped Process, Timeline with milestones)
//! and Cycle / Radial diagrams (Circular Cycle with curved arrows, Radial Hub-and-Spoke,
//! Gear / Ring Cycle).

use crate::paint::{
    ArcMode, BlendMode, FillRule, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand,
    SceneLayerTree, SemanticRole, StrokeStyle, VectorPath,
};
use crate::renderer::shapes::smartart::{
    SmartArtTheme, connector_stroke_style, emit_arrowhead, emit_centered_label,
    emit_label_at_point, emit_rounded_box, safe_rect, wrap_into_scene,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

// ─────────────────────────────────────────────────────────────────────────────
// Process Diagrams: Chevron Flow & Stepped Process
// ─────────────────────────────────────────────────────────────────────────────

/// Single step in a Chevron Flow or Stepped Process diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessStep {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

impl ProcessStep {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            color: None,
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Configuration for Chevron Flow and Stepped Process layouts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessConfig {
    pub gap_px: f64,
    pub padding_px: f64,
    /// Horizontal tip depth as a fraction of each chevron's width (clamped to `[0.08, 0.35]`).
    pub chevron_tip_ratio: f64,
    /// When true, the first chevron has a flat vertical left edge (home-plate style).
    pub flat_first_left: bool,
    /// When true, Stepped Process rises left-to-right; when false, descends left-to-right.
    pub ascending_steps: bool,
    pub corner_radius: f64,
}

impl Default for ProcessConfig {
    fn default() -> Self {
        Self {
            gap_px: 10.0,
            padding_px: 16.0,
            chevron_tip_ratio: 0.18,
            flat_first_left: true,
            ascending_steps: true,
            corner_radius: 8.0,
        }
    }
}

/// Resolved placement for a single process step (polygon vertices + bounding & label rects).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessItemPlacement {
    pub index: usize,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub color: Option<PaintColor>,
    pub bounds: RectPx,
    pub label_rect: RectPx,
    pub polygon: Vec<(f64, f64)>,
}

/// Layout output for Chevron Flow and Stepped Process diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessLayout {
    pub items: Vec<ProcessItemPlacement>,
    pub connectors: Vec<Vec<(f64, f64)>>,
    pub bounds: RectPx,
}

/// Compute exact interlocking non-overlapping Chevron Flow geometry inside `bounds`.
pub fn layout_chevron_flow(
    steps: &[ProcessStep],
    bounds: RectPx,
    config: &ProcessConfig,
) -> ProcessLayout {
    let pad = config.padding_px.max(0.0);
    let inner_x = bounds.x + pad;
    let inner_y = bounds.y + pad;
    let inner_w = (bounds.width - pad * 2.0).max(1.0);
    let inner_h = (bounds.height - pad * 2.0).max(1.0);

    if steps.is_empty() {
        return ProcessLayout {
            items: Vec::new(),
            connectors: Vec::new(),
            bounds,
        };
    }

    let n = steps.len();
    let max_gap = if n > 1 {
        (inner_w / (n as f64)) * 0.3
    } else {
        0.0
    };
    let gap = config.gap_px.max(0.0).min(max_gap);
    let slot_w = ((inner_w - gap * (n.saturating_sub(1) as f64)) / (n as f64)).max(1.0);
    let tip = (slot_w * config.chevron_tip_ratio.clamp(0.08, 0.35))
        .min(inner_h * 0.45)
        .min(slot_w * 0.38);

    let y0 = inner_y;
    let y1 = inner_y + inner_h;
    let ym = inner_y + inner_h * 0.5;

    let mut items = Vec::with_capacity(n);
    for (i, step) in steps.iter().enumerate() {
        let x0 = inner_x + (i as f64) * (slot_w + gap);
        let x1 = x0 + slot_w;
        let flat_left = i == 0 && config.flat_first_left;
        let polygon = if flat_left {
            vec![(x0, y0), (x1 - tip, y0), (x1, ym), (x1 - tip, y1), (x0, y1)]
        } else {
            vec![
                (x0, y0),
                (x1 - tip, y0),
                (x1, ym),
                (x1 - tip, y1),
                (x0, y1),
                (x0 + tip, ym),
            ]
        };
        let left_inset = if flat_left { 6.0 } else { tip + 4.0 };
        let right_inset = tip + 4.0;
        let label_rect = safe_rect(
            x0 + left_inset,
            y0 + 4.0,
            (slot_w - left_inset - right_inset).max(8.0),
            (inner_h - 8.0).max(8.0),
        );
        items.push(ProcessItemPlacement {
            index: i,
            title: step.title.clone(),
            subtitle: step.subtitle.clone(),
            color: step.color,
            bounds: safe_rect(x0, y0, slot_w, inner_h),
            label_rect,
            polygon,
        });
    }

    ProcessLayout {
        items,
        connectors: Vec::new(),
        bounds,
    }
}

/// Lay out and render a Chevron Flow diagram into a Paint IR v2 [`SceneLayerTree`].
pub fn render_chevron_flow_to_scene(
    steps: &[ProcessStep],
    bounds: RectPx,
    config: &ProcessConfig,
    theme: &SmartArtTheme,
) -> (ProcessLayout, SceneLayerTree) {
    let layout = layout_chevron_flow(steps, bounds, config);
    let mut cmds = Vec::with_capacity(layout.items.len() * 4);
    let border_stroke = StrokeStyle::solid(theme.border_width);

    for item in &layout.items {
        let fill_color = item
            .color
            .unwrap_or_else(|| theme.color_for_index(item.index));
        let path = VectorPath::from_polygon(&item.polygon, true);
        cmds.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(fill_color),
        });
        if theme.border_width > 0.0 {
            cmds.push(PaintCommand::StrokePath {
                path,
                stroke: border_stroke.clone(),
                color: theme.border_color,
            });
        }
        let text_color = theme.contrasting_text_color(fill_color);
        emit_centered_label(
            item.label_rect,
            &item.title,
            item.subtitle.as_deref(),
            theme,
            text_color,
            true,
            &mut cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-chevron-flow",
        vec![LayerNode::leaf(cmds)],
    );
    (layout, scene)
}

/// Compute non-overlapping staircase Stepped Process layout inside `bounds`.
pub fn layout_stepped_process(
    steps: &[ProcessStep],
    bounds: RectPx,
    config: &ProcessConfig,
) -> ProcessLayout {
    let pad = config.padding_px.max(0.0);
    let inner_x = bounds.x + pad;
    let inner_y = bounds.y + pad;
    let inner_w = (bounds.width - pad * 2.0).max(1.0);
    let inner_h = (bounds.height - pad * 2.0).max(1.0);

    if steps.is_empty() {
        return ProcessLayout {
            items: Vec::new(),
            connectors: Vec::new(),
            bounds,
        };
    }

    let n = steps.len();
    let max_gap = if n > 1 {
        (inner_w / (n as f64)) * 0.45
    } else {
        0.0
    };
    let gap = config.gap_px.max(12.0).min(max_gap);
    let card_w = ((inner_w - gap * (n.saturating_sub(1) as f64)) / (n as f64)).max(16.0);

    // Reserve staircase vertical progression across `n` steps while keeping comfortable card height.
    let card_h = if n == 1 {
        inner_h
    } else {
        (inner_h * 0.46).clamp(28.0, (inner_h * 0.72).max(28.0))
    };
    let rise_total = (inner_h - card_h).max(0.0);
    let rise_step = if n > 1 {
        rise_total / ((n - 1) as f64)
    } else {
        0.0
    };

    let mut items = Vec::with_capacity(n);
    for (i, step) in steps.iter().enumerate() {
        let x = inner_x + (i as f64) * (card_w + gap);
        let y = if config.ascending_steps {
            inner_y + rise_total - (i as f64) * rise_step
        } else {
            inner_y + (i as f64) * rise_step
        };
        let rect = safe_rect(x, y, card_w, card_h);
        let label_rect = safe_rect(
            x + 6.0,
            y + 6.0,
            (card_w - 12.0).max(8.0),
            (card_h - 12.0).max(8.0),
        );
        let polygon = vec![
            (x, y),
            (x + card_w, y),
            (x + card_w, y + card_h),
            (x, y + card_h),
        ];
        items.push(ProcessItemPlacement {
            index: i,
            title: step.title.clone(),
            subtitle: step.subtitle.clone(),
            color: step.color,
            bounds: rect,
            label_rect,
            polygon,
        });
    }

    let mut connectors = Vec::with_capacity(n.saturating_sub(1));
    for pair in items.windows(2) {
        let a = pair[0].bounds;
        let b = pair[1].bounds;
        let x1 = a.x + a.width;
        let y1 = a.y + a.height * 0.5;
        let x2 = b.x;
        let y2 = b.y + b.height * 0.5;
        let xm = 0.5 * (x1 + x2);
        connectors.push(vec![(x1, y1), (xm, y1), (xm, y2), (x2, y2)]);
    }

    ProcessLayout {
        items,
        connectors,
        bounds,
    }
}

/// Lay out and render a Stepped Process staircase diagram into a [`SceneLayerTree`].
pub fn render_stepped_process_to_scene(
    steps: &[ProcessStep],
    bounds: RectPx,
    config: &ProcessConfig,
    theme: &SmartArtTheme,
) -> (ProcessLayout, SceneLayerTree) {
    let layout = layout_stepped_process(steps, bounds, config);
    let mut conn_cmds = Vec::with_capacity(layout.connectors.len() * 2);
    let stroke = connector_stroke_style(theme.connector_width);

    for pts in &layout.connectors {
        if pts.len() >= 2 {
            let path = VectorPath::from_polygon(pts, false);
            conn_cmds.push(PaintCommand::StrokePath {
                path,
                stroke: stroke.clone(),
                color: theme.connector_color,
            });
            let tip = pts[pts.len() - 1];
            let prev = pts[pts.len() - 2];
            emit_arrowhead(
                tip,
                (tip.0 - prev.0, tip.1 - prev.1),
                7.0,
                3.5,
                theme.connector_color,
                &mut conn_cmds,
            );
        }
    }

    let mut card_cmds = Vec::with_capacity(layout.items.len() * 6);
    let border = StrokeStyle::solid(theme.border_width);
    for item in &layout.items {
        let fill = item
            .color
            .unwrap_or_else(|| theme.color_for_index(item.index));
        emit_rounded_box(
            item.bounds,
            config.corner_radius,
            PaintBrush::solid(fill),
            Some((border.clone(), theme.border_color)),
            &mut card_cmds,
        );

        // Step number badge circle in top-left corner of each card.
        let badge_r = (item.bounds.height * 0.19).clamp(7.0, 12.0);
        let bx = item.bounds.x + badge_r + 5.0;
        let by = item.bounds.y + badge_r + 5.0;
        let badge_bg = fill.darken(0.24);
        card_cmds.push(PaintCommand::DrawEllipse {
            cx: bx,
            cy: by,
            rx: badge_r,
            ry: badge_r,
            fill: Some(PaintBrush::solid(badge_bg)),
            stroke: Some((StrokeStyle::solid(1.0), PaintColor::WHITE)),
        });
        let badge_num = format!("{}", item.index + 1);
        emit_label_at_point(
            bx,
            by,
            badge_r * 1.8,
            &badge_num,
            theme,
            PaintColor::WHITE,
            true,
            &mut card_cmds,
        );

        let text_color = theme.contrasting_text_color(fill);
        emit_centered_label(
            item.label_rect,
            &item.title,
            item.subtitle.as_deref(),
            theme,
            text_color,
            true,
            &mut card_cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-stepped-process",
        vec![LayerNode::leaf(conn_cmds), LayerNode::leaf(card_cmds)],
    );
    (layout, scene)
}

// ─────────────────────────────────────────────────────────────────────────────
// Timeline with Milestones
// ─────────────────────────────────────────────────────────────────────────────

/// Single milestone event on a Timeline SmartArt diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineMilestone {
    pub date_label: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional normalized position along the timeline in `[0.0, 1.0]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

impl TimelineMilestone {
    pub fn new(date_label: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            date_label: date_label.into(),
            title: title.into(),
            description: None,
            position: None,
            color: None,
        }
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_position(mut self, position: f64) -> Self {
        self.position = Some(position.clamp(0.0, 1.0));
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Configuration for Timeline with Milestones layout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineConfig {
    pub padding_px: f64,
    pub spine_thickness: f64,
    pub marker_radius: f64,
    pub stem_length: f64,
    pub preferred_card_width: f64,
    pub preferred_card_height: f64,
    pub corner_radius: f64,
}

impl Default for TimelineConfig {
    fn default() -> Self {
        Self {
            padding_px: 20.0,
            spine_thickness: 3.5,
            marker_radius: 7.0,
            stem_length: 22.0,
            preferred_card_width: 120.0,
            preferred_card_height: 54.0,
            corner_radius: 7.0,
        }
    }
}

/// Resolved placement of one milestone along a Timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineMilestonePlacement {
    pub index: usize,
    pub date_label: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub color: Option<PaintColor>,
    pub marker_center: (f64, f64),
    pub stem_end: (f64, f64),
    pub above_spine: bool,
    pub card_rect: RectPx,
}

/// Complete layout output of a Timeline diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineLayout {
    pub spine_start: (f64, f64),
    pub spine_end: (f64, f64),
    pub milestones: Vec<TimelineMilestonePlacement>,
    pub bounds: RectPx,
}

/// Compute alternating-stem Timeline geometry with guaranteed non-overlapping milestone cards.
pub fn layout_timeline(
    milestones: &[TimelineMilestone],
    bounds: RectPx,
    config: &TimelineConfig,
) -> TimelineLayout {
    let pad = config.padding_px.max(4.0);
    let spine_y = bounds.y + bounds.height * 0.5;
    let spine_start = (bounds.x + pad, spine_y);
    let spine_end = (bounds.x + (bounds.width - pad).max(pad + 1.0), spine_y);

    if milestones.is_empty() {
        return TimelineLayout {
            spine_start,
            spine_end,
            milestones: Vec::new(),
            bounds,
        };
    }

    let n = milestones.len();
    let half_h = (bounds.height * 0.5 - pad).max(16.0);
    let marker_r = config.marker_radius.clamp(3.0, (half_h * 0.2).max(3.0));
    let stem_len = config
        .stem_length
        .clamp(8.0, ((half_h - marker_r) * 0.45).max(8.0));
    let avail_card_h = (half_h - marker_r - stem_len - 4.0).max(16.0);
    let card_h = config.preferred_card_height.min(avail_card_h).max(16.0);

    // Reserve half a card width on left & right so edge milestone cards stay inside `bounds`.
    let max_track_span = (spine_end.0 - spine_start.0).max(1.0);
    let mut normalized_ts: Vec<f64> = Vec::with_capacity(n);
    for (i, m) in milestones.iter().enumerate() {
        let default_t = if n == 1 {
            0.5
        } else {
            (i as f64) / ((n - 1) as f64)
        };
        normalized_ts.push(m.position.unwrap_or(default_t).clamp(0.0, 1.0));
    }

    // Determine largest card width that fits both bounds and same-side neighbor spacing.
    let mut min_same_side_dt = 1.0_f64;
    for side in [0usize, 1usize] {
        let mut side_ts: Vec<f64> = normalized_ts
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 2 == side)
            .map(|(_, &t)| t)
            .collect();
        side_ts.sort_by(f64::total_cmp);
        for w in side_ts.windows(2) {
            let dt = (w[1] - w[0]).abs();
            if dt > 1e-6 {
                min_same_side_dt = min_same_side_dt.min(dt);
            }
        }
    }

    let preliminary_cw = config
        .preferred_card_width
        .min(max_track_span * 0.45)
        .max(24.0);
    let track_inset = (preliminary_cw * 0.5 + 8.0).min(max_track_span * 0.28);
    let track_start = spine_start.0 + track_inset;
    let track_end = (spine_end.0 - track_inset - 12.0).max(track_start);
    let track_len = (track_end - track_start).max(0.0);

    let same_side_px = min_same_side_dt * track_len;
    let card_w = if n <= 2 {
        preliminary_cw.min(max_track_span * 0.42).max(20.0)
    } else {
        preliminary_cw.min((same_side_px - 8.0).max(18.0))
    };

    let mut placed = Vec::with_capacity(n);
    for (i, m) in milestones.iter().enumerate() {
        let mx = track_start + normalized_ts[i] * track_len;
        let above = i % 2 == 0;
        let (stem_end_y, card_y) = if above {
            let sy = spine_y - marker_r - stem_len;
            (sy, sy - card_h)
        } else {
            let sy = spine_y + marker_r + stem_len;
            (sy, sy)
        };
        let card_x = (mx - card_w * 0.5)
            .max(bounds.x + 2.0)
            .min(bounds.x + bounds.width - card_w - 2.0);
        placed.push(TimelineMilestonePlacement {
            index: i,
            date_label: m.date_label.clone(),
            title: m.title.clone(),
            description: m.description.clone(),
            color: m.color,
            marker_center: (mx, spine_y),
            stem_end: (mx, stem_end_y),
            above_spine: above,
            card_rect: safe_rect(card_x, card_y, card_w, card_h),
        });
    }

    TimelineLayout {
        spine_start,
        spine_end,
        milestones: placed,
        bounds,
    }
}

/// Lay out and render a Timeline with Milestones into a [`SceneLayerTree`].
pub fn render_timeline_to_scene(
    milestones: &[TimelineMilestone],
    bounds: RectPx,
    config: &TimelineConfig,
    theme: &SmartArtTheme,
) -> (TimelineLayout, SceneLayerTree) {
    let layout = layout_timeline(milestones, bounds, config);
    let mut cmds = Vec::with_capacity(layout.milestones.len() * 8 + 4);

    // Main horizontal spine + end arrowhead.
    let spine_stroke = connector_stroke_style(config.spine_thickness.max(1.5));
    cmds.push(PaintCommand::StrokeLine {
        x1: layout.spine_start.0,
        y1: layout.spine_start.1,
        x2: layout.spine_end.0 - 8.0,
        y2: layout.spine_end.1,
        stroke: spine_stroke,
        color: theme.connector_color,
        border_style: crate::paint::BorderLineStyle::Solid,
    });
    emit_arrowhead(
        layout.spine_end,
        (1.0, 0.0),
        10.0,
        5.5,
        theme.connector_color,
        &mut cmds,
    );

    let stem_stroke = connector_stroke_style(theme.connector_width);
    let card_border = StrokeStyle::solid(1.25);

    for m in &layout.milestones {
        let accent = m.color.unwrap_or_else(|| theme.color_for_index(m.index));
        let (mx, my) = m.marker_center;
        let (sx, sy) = m.stem_end;

        // Vertical stem connecting spine marker to card edge.
        cmds.push(PaintCommand::StrokeLine {
            x1: mx,
            y1: my,
            x2: sx,
            y2: sy,
            stroke: stem_stroke.clone(),
            color: accent,
            border_style: crate::paint::BorderLineStyle::Solid,
        });

        // Circular milestone marker seated on spine.
        cmds.push(PaintCommand::DrawEllipse {
            cx: mx,
            cy: my,
            rx: config.marker_radius,
            ry: config.marker_radius,
            fill: Some(PaintBrush::solid(accent)),
            stroke: Some((StrokeStyle::solid(2.0), PaintColor::WHITE)),
        });

        // Milestone card with colored header strip + date & title.
        let card_bg = accent.lighten(0.86);
        emit_rounded_box(
            m.card_rect,
            config.corner_radius,
            PaintBrush::solid(card_bg),
            Some((card_border.clone(), accent)),
            &mut cmds,
        );
        let strip_h = (m.card_rect.height * 0.28).clamp(11.0, 18.0);
        let strip_rect = safe_rect(m.card_rect.x, m.card_rect.y, m.card_rect.width, strip_h);
        emit_rounded_box(
            strip_rect,
            config.corner_radius.min(strip_h * 0.5),
            PaintBrush::solid(accent),
            None,
            &mut cmds,
        );
        emit_centered_label(
            strip_rect,
            &m.date_label,
            None,
            theme,
            theme.contrasting_text_color(accent),
            true,
            &mut cmds,
        );

        let body_rect = safe_rect(
            m.card_rect.x + 4.0,
            m.card_rect.y + strip_h + 2.0,
            (m.card_rect.width - 8.0).max(8.0),
            (m.card_rect.height - strip_h - 4.0).max(8.0),
        );
        emit_centered_label(
            body_rect,
            &m.title,
            m.description.as_deref(),
            theme,
            theme.dark_text_color,
            true,
            &mut cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-timeline",
        vec![LayerNode::leaf(cmds)],
    );
    (layout, scene)
}

// ─────────────────────────────────────────────────────────────────────────────
// Cycle & Radial Diagrams: Circular Cycle, Radial Hub-and-Spoke, Gear/Ring Cycle
// ─────────────────────────────────────────────────────────────────────────────

/// Node entry used in Circular Cycle, Radial Hub-and-Spoke, and Gear/Ring Cycle diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleNode {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
}

impl CycleNode {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            color: None,
        }
    }

    pub fn with_subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = Some(color);
        self
    }
}

/// Configuration for Circular Cycle with curved arrows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleConfig {
    pub padding_px: f64,
    pub start_angle_rad: f64,
    pub center_label: Option<String>,
    pub arrow_head_length: f64,
}

impl Default for CycleConfig {
    fn default() -> Self {
        Self {
            padding_px: 18.0,
            start_angle_rad: -FRAC_PI_2,
            center_label: None,
            arrow_head_length: 9.0,
        }
    }
}

/// Placement of a single circular node in a Circular Cycle diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleNodePlacement {
    pub index: usize,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub color: Option<PaintColor>,
    pub angle_rad: f64,
    pub center: (f64, f64),
    pub radius: f64,
    pub bounds: RectPx,
}

/// Curved circular arc arrow connecting node `from_index` to `to_index`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleArcConnector {
    pub from_index: usize,
    pub to_index: usize,
    pub start_angle_rad: f64,
    pub sweep_angle_rad: f64,
    pub tip: (f64, f64),
    pub tip_tangent: (f64, f64),
}

/// Layout output of a Circular Cycle diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleLayout {
    pub center: (f64, f64),
    pub orbit_radius: f64,
    pub nodes: Vec<CycleNodePlacement>,
    pub arcs: Vec<CycleArcConnector>,
    pub bounds: RectPx,
}

/// Compute symmetric Circular Cycle placement with curved connecting arcs.
pub fn layout_circular_cycle(
    nodes: &[CycleNode],
    bounds: RectPx,
    config: &CycleConfig,
) -> CycleLayout {
    let pad = config.padding_px.max(4.0);
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let half_dim = (bounds.width.min(bounds.height) * 0.5 - pad).max(10.0);

    if nodes.is_empty() {
        return CycleLayout {
            center: (cx, cy),
            orbit_radius: 0.0,
            nodes: Vec::new(),
            arcs: Vec::new(),
            bounds,
        };
    }

    let n = nodes.len();
    if n == 1 {
        let r = (half_dim * 0.55).max(12.0);
        let item = CycleNodePlacement {
            index: 0,
            title: nodes[0].title.clone(),
            subtitle: nodes[0].subtitle.clone(),
            color: nodes[0].color,
            angle_rad: config.start_angle_rad,
            center: (cx, cy),
            radius: r,
            bounds: safe_rect(cx - r, cy - r, r * 2.0, r * 2.0),
        };
        return CycleLayout {
            center: (cx, cy),
            orbit_radius: 0.0,
            nodes: vec![item],
            arcs: Vec::new(),
            bounds,
        };
    }

    let step_angle = TAU / (n as f64);
    let sin_half = (PI / (n as f64)).sin().max(1e-3);
    // Size `node_r` and `orbit_r` jointly so `orbit_r + node_r <= half_dim` AND
    // adjacent nodes occupy at most 64% of the chord between them, leaving generous arc arrows.
    let node_to_orbit_ratio = (0.64 * sin_half).min(0.42);
    let orbit_r = (half_dim / (1.0 + node_to_orbit_ratio)).max(12.0);
    let node_r = (orbit_r * node_to_orbit_ratio).max(10.0);

    let mut placed_nodes = Vec::with_capacity(n);
    for (i, node) in nodes.iter().enumerate() {
        let angle = config.start_angle_rad + (i as f64) * step_angle;
        let nx = cx + orbit_r * angle.cos();
        let ny = cy + orbit_r * angle.sin();
        placed_nodes.push(CycleNodePlacement {
            index: i,
            title: node.title.clone(),
            subtitle: node.subtitle.clone(),
            color: node.color,
            angle_rad: angle,
            center: (nx, ny),
            radius: node_r,
            bounds: safe_rect(nx - node_r, ny - node_r, node_r * 2.0, node_r * 2.0),
        });
    }

    let pad_angle = ((node_r / orbit_r).clamp(0.0, 0.95).asin() + 0.06).min(step_angle * 0.44);
    let mut arcs = Vec::with_capacity(n);
    for (i, placed) in placed_nodes.iter().enumerate() {
        let next = (i + 1) % n;
        let a_start = placed.angle_rad + pad_angle;
        let sweep = (step_angle - 2.0 * pad_angle).max(0.04);
        let a_end = a_start + sweep;
        let tip = (cx + orbit_r * a_end.cos(), cy + orbit_r * a_end.sin());
        let tip_tangent = (-a_end.sin(), a_end.cos());
        arcs.push(CycleArcConnector {
            from_index: i,
            to_index: next,
            start_angle_rad: a_start,
            sweep_angle_rad: sweep,
            tip,
            tip_tangent,
        });
    }

    CycleLayout {
        center: (cx, cy),
        orbit_radius: orbit_r,
        nodes: placed_nodes,
        arcs,
        bounds,
    }
}

/// Lay out and render a Circular Cycle diagram with curved arrows into a [`SceneLayerTree`].
pub fn render_circular_cycle_to_scene(
    nodes: &[CycleNode],
    bounds: RectPx,
    config: &CycleConfig,
    theme: &SmartArtTheme,
) -> (CycleLayout, SceneLayerTree) {
    let layout = layout_circular_cycle(nodes, bounds, config);
    let mut arc_cmds = Vec::with_capacity(layout.arcs.len() * 2);
    let arc_stroke = connector_stroke_style((theme.connector_width * 1.35).max(2.0));

    for arc in &layout.arcs {
        let arrow_trim_angle = if layout.orbit_radius > 1e-6 {
            (config.arrow_head_length * 0.65 / layout.orbit_radius).min(arc.sweep_angle_rad * 0.45)
        } else {
            0.0
        };
        let path = VectorPath::from_arc(
            layout.center.0,
            layout.center.1,
            layout.orbit_radius,
            layout.orbit_radius,
            arc.start_angle_rad,
            (arc.sweep_angle_rad - arrow_trim_angle).max(0.01),
            ArcMode::Open,
        );
        arc_cmds.push(PaintCommand::StrokePath {
            path,
            stroke: arc_stroke.clone(),
            color: theme.connector_color,
        });
        emit_arrowhead(
            arc.tip,
            arc.tip_tangent,
            config.arrow_head_length,
            config.arrow_head_length * 0.52,
            theme.connector_color,
            &mut arc_cmds,
        );
    }

    let mut node_cmds = Vec::with_capacity(layout.nodes.len() * 3 + 2);
    let border = StrokeStyle::solid(theme.border_width);
    for node in &layout.nodes {
        let fill = node
            .color
            .unwrap_or_else(|| theme.color_for_index(node.index));
        node_cmds.push(PaintCommand::DrawEllipse {
            cx: node.center.0,
            cy: node.center.1,
            rx: node.radius,
            ry: node.radius,
            fill: Some(PaintBrush::solid(fill)),
            stroke: Some((border.clone(), theme.border_color)),
        });
        let inner = safe_rect(
            node.center.0 - node.radius * 0.78,
            node.center.1 - node.radius * 0.65,
            node.radius * 1.56,
            node.radius * 1.30,
        );
        emit_centered_label(
            inner,
            &node.title,
            node.subtitle.as_deref(),
            theme,
            theme.contrasting_text_color(fill),
            true,
            &mut node_cmds,
        );
    }

    if let Some(center_text) = config.center_label.as_deref() {
        emit_label_at_point(
            layout.center.0,
            layout.center.1,
            (layout.orbit_radius * 1.1).max(32.0),
            center_text,
            theme,
            theme.dark_text_color,
            true,
            &mut node_cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-circular-cycle",
        vec![LayerNode::leaf(arc_cmds), LayerNode::leaf(node_cmds)],
    );
    (layout, scene)
}

/// Configuration for Radial Hub-and-Spoke diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadialHubSpokeConfig {
    pub padding_px: f64,
    pub start_angle_rad: f64,
    pub hub_radius_ratio: f64,
    pub arrow_on_spokes: bool,
}

impl Default for RadialHubSpokeConfig {
    fn default() -> Self {
        Self {
            padding_px: 18.0,
            start_angle_rad: -FRAC_PI_2,
            hub_radius_ratio: 0.28,
            arrow_on_spokes: true,
        }
    }
}

/// Placement of a single spoke satellite and its trimmed radial connector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadialSpokePlacement {
    pub node: CycleNodePlacement,
    pub spoke_start: (f64, f64),
    pub spoke_end: (f64, f64),
}

/// Complete layout output of a Radial Hub-and-Spoke diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadialLayout {
    pub hub: CycleNodePlacement,
    pub orbit_radius: f64,
    pub spokes: Vec<RadialSpokePlacement>,
    pub bounds: RectPx,
}

/// Compute non-overlapping Radial Hub-and-Spoke placement inside `bounds`.
pub fn layout_radial_hub_spoke(
    hub: &CycleNode,
    spokes: &[CycleNode],
    bounds: RectPx,
    config: &RadialHubSpokeConfig,
) -> RadialLayout {
    let pad = config.padding_px.max(4.0);
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let half_dim = (bounds.width.min(bounds.height) * 0.5 - pad).max(16.0);

    let hub_r = (half_dim * config.hub_radius_ratio.clamp(0.16, 0.36)).max(12.0);
    let hub_place = CycleNodePlacement {
        index: 0,
        title: hub.title.clone(),
        subtitle: hub.subtitle.clone(),
        color: hub.color,
        angle_rad: 0.0,
        center: (cx, cy),
        radius: hub_r,
        bounds: safe_rect(cx - hub_r, cy - hub_r, hub_r * 2.0, hub_r * 2.0),
    };

    if spokes.is_empty() {
        return RadialLayout {
            hub: hub_place,
            orbit_radius: 0.0,
            spokes: Vec::new(),
            bounds,
        };
    }

    let n = spokes.len();
    let step_angle = TAU / (n as f64);
    let sin_half = if n == 1 {
        1.0
    } else {
        (PI / (n as f64)).sin().max(1e-3)
    };

    // Keep clean radial clearance between hub and satellites AND between adjacent satellites.
    let min_spoke_gap = (half_dim * 0.14).max(10.0);
    let max_sat_by_radial = ((half_dim - hub_r - min_spoke_gap) * 0.5).max(8.0);
    let orbit_r_cand = (half_dim - max_sat_by_radial).max(hub_r + min_spoke_gap + 8.0);
    let max_sat_by_chord = (orbit_r_cand * sin_half * 0.80).max(8.0);
    let sat_r = max_sat_by_radial.min(max_sat_by_chord);
    let orbit_r = (half_dim - sat_r).max(hub_r + sat_r + 6.0);

    let mut placed_spokes = Vec::with_capacity(n);
    for (i, spoke) in spokes.iter().enumerate() {
        let angle = config.start_angle_rad + (i as f64) * step_angle;
        let (sa, ca) = angle.sin_cos();
        let sx = cx + orbit_r * ca;
        let sy = cy + orbit_r * sa;
        let node = CycleNodePlacement {
            index: i,
            title: spoke.title.clone(),
            subtitle: spoke.subtitle.clone(),
            color: spoke.color,
            angle_rad: angle,
            center: (sx, sy),
            radius: sat_r,
            bounds: safe_rect(sx - sat_r, sy - sat_r, sat_r * 2.0, sat_r * 2.0),
        };
        let spoke_start = (cx + hub_r * ca, cy + hub_r * sa);
        let spoke_end = (cx + (orbit_r - sat_r) * ca, cy + (orbit_r - sat_r) * sa);
        placed_spokes.push(RadialSpokePlacement {
            node,
            spoke_start,
            spoke_end,
        });
    }

    RadialLayout {
        hub: hub_place,
        orbit_radius: orbit_r,
        spokes: placed_spokes,
        bounds,
    }
}

/// Lay out and render a Radial Hub-and-Spoke diagram into a [`SceneLayerTree`].
pub fn render_radial_hub_spoke_to_scene(
    hub: &CycleNode,
    spokes: &[CycleNode],
    bounds: RectPx,
    config: &RadialHubSpokeConfig,
    theme: &SmartArtTheme,
) -> (RadialLayout, SceneLayerTree) {
    let layout = layout_radial_hub_spoke(hub, spokes, bounds, config);
    let mut spoke_cmds = Vec::with_capacity(layout.spokes.len() * 2);
    let stroke = connector_stroke_style(theme.connector_width);

    for sp in &layout.spokes {
        let dx = sp.spoke_end.0 - sp.spoke_start.0;
        let dy = sp.spoke_end.1 - sp.spoke_start.1;
        let len = dx.hypot(dy);
        let trim = if config.arrow_on_spokes && len > 12.0 {
            6.5
        } else {
            0.0
        };
        let (x2, y2) = if len > 1e-6 {
            (
                sp.spoke_end.0 - (dx / len) * trim,
                sp.spoke_end.1 - (dy / len) * trim,
            )
        } else {
            sp.spoke_end
        };
        spoke_cmds.push(PaintCommand::StrokeLine {
            x1: sp.spoke_start.0,
            y1: sp.spoke_start.1,
            x2,
            y2,
            stroke: stroke.clone(),
            color: theme.connector_color,
            border_style: crate::paint::BorderLineStyle::Solid,
        });
        if config.arrow_on_spokes && len > 8.0 {
            emit_arrowhead(
                sp.spoke_end,
                (dx, dy),
                8.0,
                4.0,
                theme.connector_color,
                &mut spoke_cmds,
            );
        }
    }

    let mut node_cmds = Vec::with_capacity((layout.spokes.len() + 1) * 3);
    let border = StrokeStyle::solid(theme.border_width);

    // Hub circle
    let hub_fill = layout.hub.color.unwrap_or_else(|| theme.color_for_index(0));
    node_cmds.push(PaintCommand::DrawEllipse {
        cx: layout.hub.center.0,
        cy: layout.hub.center.1,
        rx: layout.hub.radius,
        ry: layout.hub.radius,
        fill: Some(PaintBrush::solid(hub_fill)),
        stroke: Some((StrokeStyle::solid(2.0), theme.border_color)),
    });
    emit_centered_label(
        safe_rect(
            layout.hub.center.0 - layout.hub.radius * 0.78,
            layout.hub.center.1 - layout.hub.radius * 0.65,
            layout.hub.radius * 1.56,
            layout.hub.radius * 1.30,
        ),
        &layout.hub.title,
        layout.hub.subtitle.as_deref(),
        theme,
        theme.contrasting_text_color(hub_fill),
        true,
        &mut node_cmds,
    );

    // Satellite nodes
    for sp in &layout.spokes {
        let fill = sp
            .node
            .color
            .unwrap_or_else(|| theme.color_for_index(sp.node.index + 1));
        node_cmds.push(PaintCommand::DrawEllipse {
            cx: sp.node.center.0,
            cy: sp.node.center.1,
            rx: sp.node.radius,
            ry: sp.node.radius,
            fill: Some(PaintBrush::solid(fill)),
            stroke: Some((border.clone(), theme.border_color)),
        });
        emit_centered_label(
            safe_rect(
                sp.node.center.0 - sp.node.radius * 0.78,
                sp.node.center.1 - sp.node.radius * 0.65,
                sp.node.radius * 1.56,
                sp.node.radius * 1.30,
            ),
            &sp.node.title,
            sp.node.subtitle.as_deref(),
            theme,
            theme.contrasting_text_color(fill),
            true,
            &mut node_cmds,
        );
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(
        page_w,
        page_h,
        "smartart-radial-hub-spoke",
        vec![LayerNode::leaf(spoke_cmds), LayerNode::leaf(node_cmds)],
    );
    (layout, scene)
}

/// Configuration for Gear / Segmented Ring Cycle diagrams.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GearRingConfig {
    pub padding_px: f64,
    pub start_angle_rad: f64,
    /// Inner radius as a fraction of outer radius (clamped to `[0.30, 0.78]`).
    pub inner_radius_ratio: f64,
    /// Angular gap between adjacent ring sectors in radians.
    pub sector_gap_rad: f64,
    /// When true, adds crisp gear teeth around the outer perimeter of each sector.
    pub with_gear_teeth: bool,
    pub center_label: Option<String>,
}

impl Default for GearRingConfig {
    fn default() -> Self {
        Self {
            padding_px: 18.0,
            start_angle_rad: -FRAC_PI_2,
            inner_radius_ratio: 0.50,
            sector_gap_rad: 0.055,
            with_gear_teeth: true,
            center_label: None,
        }
    }
}

/// Resolved annular sector placement in a Gear / Ring Cycle diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GearSectorPlacement {
    pub index: usize,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub color: Option<PaintColor>,
    pub start_angle_rad: f64,
    pub end_angle_rad: f64,
    pub label_center: (f64, f64),
    pub path: VectorPath,
}

/// Complete layout output of a Gear / Ring Cycle diagram.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GearRingLayout {
    pub center: (f64, f64),
    pub inner_radius: f64,
    pub outer_radius: f64,
    pub sectors: Vec<GearSectorPlacement>,
    pub bounds: RectPx,
}

/// Append an analytical cubic-Bezier circular arc from `a_start` to `a_end` into `path`
/// (assuming the current pen point is already at `a_start`).
fn append_bezier_arc(
    path: &mut VectorPath,
    cx: f64,
    cy: f64,
    radius: f64,
    a_start: f64,
    a_end: f64,
) {
    let sweep = a_end - a_start;
    if sweep.abs() <= 1e-10 || radius <= 0.0 {
        return;
    }
    let segments = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 8);
    let delta = sweep / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    for i in 0..segments {
        let a0 = a_start + delta * (i as f64);
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let p0x = cx + radius * c0;
        let p0y = cy + radius * s0;
        let p3x = cx + radius * c1;
        let p3y = cy + radius * s1;

        let c1x = p0x - alpha * radius * s0;
        let c1y = p0y + alpha * radius * c0;
        let c2x = p3x + alpha * radius * s1;
        let c2y = p3y - alpha * radius * c1;
        path.cubic_to(c1x, c1y, c2x, c2y, p3x, p3y);
    }
}

/// Build an analytical annular sector (with optional outer gear cogs) between `a0` and `a1`.
fn build_annular_sector_path(
    cx: f64,
    cy: f64,
    inner_r: f64,
    outer_r: f64,
    a0: f64,
    a1: f64,
    tooth_height: f64,
) -> VectorPath {
    let mut path = VectorPath::new();
    let sweep = a1 - a0;
    if sweep <= 1e-6 || outer_r <= inner_r {
        return path;
    }

    let ox0 = cx + outer_r * a0.cos();
    let oy0 = cy + outer_r * a0.sin();
    path.move_to(ox0, oy0);

    if tooth_height > 0.5 && sweep > 0.25 {
        // Place 2 crisp trapezoidal gear teeth symmetrically along the outer arc of this sector.
        let teeth = 2usize;
        let tooth_r = outer_r + tooth_height;
        let slot = sweep / (teeth as f64);
        let mut cursor = a0;
        for t in 0..teeth {
            let base_start = a0 + (t as f64) * slot;
            let t_rise0 = base_start + slot * 0.28;
            let t_top0 = base_start + slot * 0.34;
            let t_top1 = base_start + slot * 0.66;
            let t_fall1 = base_start + slot * 0.72;
            append_bezier_arc(&mut path, cx, cy, outer_r, cursor, t_rise0);
            path.line_to(cx + tooth_r * t_top0.cos(), cy + tooth_r * t_top0.sin());
            append_bezier_arc(&mut path, cx, cy, tooth_r, t_top0, t_top1);
            path.line_to(cx + outer_r * t_fall1.cos(), cy + outer_r * t_fall1.sin());
            cursor = t_fall1;
        }
        append_bezier_arc(&mut path, cx, cy, outer_r, cursor, a1);
    } else {
        append_bezier_arc(&mut path, cx, cy, outer_r, a0, a1);
    }

    // Step radially inward to `inner_r` at `a1`, then sweep back CCW to `a0`.
    let ix1 = cx + inner_r * a1.cos();
    let iy1 = cy + inner_r * a1.sin();
    path.line_to(ix1, iy1);
    append_bezier_arc(&mut path, cx, cy, inner_r, a1, a0);
    path.close();
    path
}

/// Compute Gear / Ring Cycle annular sector geometry inside `bounds`.
pub fn layout_gear_ring_cycle(
    nodes: &[CycleNode],
    bounds: RectPx,
    config: &GearRingConfig,
) -> GearRingLayout {
    let pad = config.padding_px.max(4.0);
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let half_dim = (bounds.width.min(bounds.height) * 0.5 - pad).max(16.0);
    let tooth_h = if config.with_gear_teeth {
        (half_dim * 0.085).clamp(4.0, 12.0)
    } else {
        0.0
    };
    let outer_r = (half_dim - tooth_h).max(12.0);
    let inner_r = (outer_r * config.inner_radius_ratio.clamp(0.30, 0.78)).max(6.0);
    let mid_r = 0.5 * (inner_r + outer_r);

    if nodes.is_empty() {
        return GearRingLayout {
            center: (cx, cy),
            inner_radius: inner_r,
            outer_radius: outer_r,
            sectors: Vec::new(),
            bounds,
        };
    }

    let n = nodes.len();
    let step = TAU / (n as f64);
    let gap = if n == 1 {
        0.0
    } else {
        config.sector_gap_rad.clamp(0.0, step * 0.30)
    };

    let mut sectors = Vec::with_capacity(n);
    for (i, node) in nodes.iter().enumerate() {
        let a0 = config.start_angle_rad + (i as f64) * step + gap * 0.5;
        let a1 = config.start_angle_rad + ((i + 1) as f64) * step - gap * 0.5;
        let a_mid = 0.5 * (a0 + a1);
        let path = build_annular_sector_path(cx, cy, inner_r, outer_r, a0, a1, tooth_h);
        sectors.push(GearSectorPlacement {
            index: i,
            title: node.title.clone(),
            subtitle: node.subtitle.clone(),
            color: node.color,
            start_angle_rad: a0,
            end_angle_rad: a1,
            label_center: (cx + mid_r * a_mid.cos(), cy + mid_r * a_mid.sin()),
            path,
        });
    }

    GearRingLayout {
        center: (cx, cy),
        inner_radius: inner_r,
        outer_radius: outer_r,
        sectors,
        bounds,
    }
}

/// Lay out and render a Gear / Ring Cycle diagram into a [`SceneLayerTree`].
pub fn render_gear_ring_cycle_to_scene(
    nodes: &[CycleNode],
    bounds: RectPx,
    config: &GearRingConfig,
    theme: &SmartArtTheme,
) -> (GearRingLayout, SceneLayerTree) {
    let layout = layout_gear_ring_cycle(nodes, bounds, config);
    let mut cmds = Vec::with_capacity(layout.sectors.len() * 3 + 4);
    let border = StrokeStyle::solid(theme.border_width);
    let ring_thickness = (layout.outer_radius - layout.inner_radius).max(12.0);

    for sector in &layout.sectors {
        let fill = sector
            .color
            .unwrap_or_else(|| theme.color_for_index(sector.index));
        cmds.push(PaintCommand::FillPath {
            path: sector.path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::solid(fill),
        });
        if theme.border_width > 0.0 {
            cmds.push(PaintCommand::StrokePath {
                path: sector.path.clone(),
                stroke: border.clone(),
                color: theme.border_color,
            });
        }
        emit_label_at_point(
            sector.label_center.0,
            sector.label_center.1,
            ring_thickness * 1.45,
            &sector.title,
            theme,
            theme.contrasting_text_color(fill),
            true,
            &mut cmds,
        );
    }

    // Center hub badge inside the ring hole.
    let hub_r = (layout.inner_radius * 0.78).max(8.0);
    cmds.push(PaintCommand::DrawEllipse {
        cx: layout.center.0,
        cy: layout.center.1,
        rx: hub_r,
        ry: hub_r,
        fill: Some(PaintBrush::solid(PaintColor::rgb(248, 250, 252))),
        stroke: Some((StrokeStyle::solid(1.5), theme.connector_color)),
    });
    if let Some(label) = config.center_label.as_deref() {
        emit_label_at_point(
            layout.center.0,
            layout.center.1,
            hub_r * 1.65,
            label,
            theme,
            theme.dark_text_color,
            true,
            &mut cmds,
        );
    }

    let group = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Shape),
            label: Some("gear-ring-sectors".to_string()),
            ..GroupMetadata::default()
        }),
        children: vec![LayerNode::leaf(cmds)],
    };

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    let scene = wrap_into_scene(page_w, page_h, "smartart-gear-ring-cycle", vec![group]);
    (layout, scene)
}

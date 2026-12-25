//! Tab Stop Solver & Complete 18-Style Leader Line Emitter (Spec §1.5).
//!
//! Resolves `RichTabDef` / `RichTabStop` across `Left`, `Right`, `Center`, and `Decimal`
//! alignments (including `auto_tab_left` hanging indent and `auto_tab_right` right margin)
//! and generates exact `PaintCommand` leader geometry for all 18 Hancom `BorderLineStyle`s.

use crate::model::{
    BorderLineStyle as ModelBorderStyle, RichTabDef, RichTabStop, TabAlign, TabDef,
};
use crate::paint::{
    BorderLineStyle as PaintBorderStyle, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeGeometry, StrokeStyle,
};
use crate::renderer::typeset::script::{hwp_to_px, pt_to_px};
use crate::units::HwpUnit;

/// Default Hancom tab interval (`40 pt` = `4000 HWPUNIT` ≈ `53.333 px`).
pub const DEFAULT_TAB_INTERVAL_HWP: HwpUnit = HwpUnit::new(4000);

/// Input segment following a tab character on a line.
#[derive(Debug, Clone, PartialEq)]
pub struct TabSegmentInput {
    /// Total measured width of the segment following the tab (px).
    pub width_px: f64,
    /// Measured width of the prefix strictly BEFORE the first decimal separator `.` (px),
    /// or `None` if no decimal separator exists in the segment.
    pub width_before_decimal_px: Option<f64>,
}

/// Resolved placement of a single tab jump and its optional leader span.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedTabPlacement {
    /// Cursor X before the tab jump (px, relative to line left margin).
    pub gap_start_x: f64,
    /// X coordinate where the post-tab text segment begins (px).
    pub segment_start_x: f64,
    /// Target tab stop X coordinate (px).
    pub stop_x: f64,
    /// X coordinate after the post-tab text segment finishes (px).
    pub next_cursor_x: f64,
    pub align: TabAlign,
    pub leader: ModelBorderStyle,
}

/// Convert `model::BorderLineStyle` (18 variants) to `paint::BorderLineStyle` (18 variants).
pub const fn model_to_paint_border_style(style: ModelBorderStyle) -> PaintBorderStyle {
    match style {
        ModelBorderStyle::None => PaintBorderStyle::None,
        ModelBorderStyle::Solid => PaintBorderStyle::Solid,
        ModelBorderStyle::Dash => PaintBorderStyle::Dash,
        ModelBorderStyle::Dot => PaintBorderStyle::Dot,
        ModelBorderStyle::DashDot => PaintBorderStyle::DashDot,
        ModelBorderStyle::DashDotDot => PaintBorderStyle::DashDotDot,
        ModelBorderStyle::LongDash => PaintBorderStyle::LongDash,
        ModelBorderStyle::CircleDot => PaintBorderStyle::CircleDot,
        ModelBorderStyle::DoubleSlim => PaintBorderStyle::DoubleSlim,
        ModelBorderStyle::SlimThick => PaintBorderStyle::SlimThick,
        ModelBorderStyle::ThickSlim => PaintBorderStyle::ThickSlim,
        ModelBorderStyle::SlimThickSlim => PaintBorderStyle::SlimThickSlim,
        ModelBorderStyle::Wave => PaintBorderStyle::Wave,
        ModelBorderStyle::DoubleWave => PaintBorderStyle::DoubleWave,
        ModelBorderStyle::Thick3D => PaintBorderStyle::Thick3D,
        ModelBorderStyle::Thick3DReverse => PaintBorderStyle::Thick3DReverse,
        ModelBorderStyle::Slim3D => PaintBorderStyle::Slim3D,
        ModelBorderStyle::Slim3DReverse => PaintBorderStyle::Slim3DReverse,
    }
}

/// Find the next effective `RichTabStop` strictly greater than `current_x_px`,
/// honoring `auto_tab_left` (hanging indent stop), `auto_tab_right` (right margin stop),
/// explicit `RichTabStop` entries, and the fallback default tab interval.
pub fn resolve_next_tab_stop(
    tab_def: &RichTabDef,
    current_x_px: f64,
    line_width_px: f64,
    hanging_indent_px: f64,
    default_interval_px: f64,
) -> (f64, TabAlign, ModelBorderStyle) {
    let eps = 0.05;
    let mut best: Option<(f64, TabAlign, ModelBorderStyle)> = None;

    let mut consider = |pos_px: f64, align: TabAlign, leader: ModelBorderStyle| {
        if pos_px > current_x_px + eps && best.is_none_or(|b| pos_px < b.0) {
            best = Some((pos_px, align, leader));
        }
    };

    if tab_def.auto_tab_left && hanging_indent_px > eps {
        consider(hanging_indent_px, TabAlign::Left, ModelBorderStyle::None);
    }
    if tab_def.auto_tab_right && line_width_px > eps {
        consider(line_width_px, TabAlign::Right, ModelBorderStyle::None);
    }
    for &stop in &tab_def.stops {
        consider(hwp_to_px(stop.position), stop.align, stop.leader);
    }

    if let Some(found) = best {
        return found;
    }

    let step = if default_interval_px.is_finite() && default_interval_px > 1.0 {
        default_interval_px
    } else {
        hwp_to_px(DEFAULT_TAB_INTERVAL_HWP)
    };
    let next_idx = (current_x_px / step).floor() + 1.0;
    let next_x = (next_idx * step).max(current_x_px + step * 0.1);
    (next_x, TabAlign::Left, ModelBorderStyle::None)
}

/// Solve tab jump geometry for a single tab stop and the following segment's measurements.
pub fn solve_tab_stop(
    tab_def: &RichTabDef,
    current_x_px: f64,
    line_width_px: f64,
    hanging_indent_px: f64,
    default_interval_px: f64,
    segment: &TabSegmentInput,
) -> ResolvedTabPlacement {
    let (stop_x, align, leader) = resolve_next_tab_stop(
        tab_def,
        current_x_px,
        line_width_px,
        hanging_indent_px,
        default_interval_px,
    );

    let seg_w = segment.width_px.max(0.0);
    let raw_start = match align {
        TabAlign::Left => stop_x,
        TabAlign::Right => stop_x - seg_w,
        TabAlign::Center => stop_x - seg_w * 0.5,
        TabAlign::Decimal => match segment.width_before_decimal_px {
            Some(pre_w) => stop_x - pre_w.max(0.0),
            None => stop_x - seg_w, // Spec §1.5: if no decimal separator, treat as Right
        },
    };
    let segment_start_x = raw_start.max(current_x_px);
    let next_cursor_x = segment_start_x + seg_w;

    ResolvedTabPlacement {
        gap_start_x: current_x_px,
        segment_start_x,
        stop_x,
        next_cursor_x,
        align,
        leader,
    }
}

/// Convenience wrapper accepting a legacy `TabDef`.
pub fn solve_legacy_tab_stop(
    tab_def: &TabDef,
    current_x_px: f64,
    line_width_px: f64,
    hanging_indent_px: f64,
    default_interval_px: f64,
    segment: &TabSegmentInput,
) -> ResolvedTabPlacement {
    let rich = RichTabDef::from(tab_def);
    solve_tab_stop(
        &rich,
        current_x_px,
        line_width_px,
        hanging_indent_px,
        default_interval_px,
        segment,
    )
}

/// Emit high-level `PaintCommand::TabLeader` for a resolved tab gap (returns `None` if leader is
/// `None` or the gap is too narrow to paint).
pub fn emit_tab_leader_command(
    x1: f64,
    x2: f64,
    baseline_y: f64,
    leader: ModelBorderStyle,
    color: PaintColor,
    font_size_px: f64,
) -> Option<PaintCommand> {
    if leader == ModelBorderStyle::None || x2 <= x1 + 0.5 || !x1.is_finite() || !x2.is_finite() {
        return None;
    }
    Some(PaintCommand::TabLeader {
        x1,
        x2,
        baseline_y,
        style: model_to_paint_border_style(leader),
        color,
        font_size_px,
    })
}

/// Expand ANY of the 18 Hancom `BorderLineStyle` tab leaders into exact concrete `PaintCommand`
/// primitives (`DrawEllipse` for global-grid `Dot` / `CircleDot` TOC alignment, `StrokeLine` /
/// `StrokePath` for all solid, dashed, double, triple, wave, and 3D styles).
pub fn expand_tab_leader_to_primitives(
    x1: f64,
    x2: f64,
    baseline_y: f64,
    leader: ModelBorderStyle,
    color: PaintColor,
    font_size_px: f64,
) -> Vec<PaintCommand> {
    if leader == ModelBorderStyle::None
        || x2 <= x1 + 0.5
        || !x1.is_finite()
        || !x2.is_finite()
        || !baseline_y.is_finite()
    {
        return Vec::new();
    }

    let paint_style = model_to_paint_border_style(leader);
    let fs = font_size_px.max(4.0);
    // Leader line sits slightly above baseline for dot/circle leaders, near baseline for rules.
    let rule_y = baseline_y - fs * 0.08;
    let dot_y = baseline_y - fs * 0.14;
    let pad = (fs * 0.12).min((x2 - x1) * 0.2);
    let start_x = x1 + pad;
    let end_x = x2 - pad;
    if end_x <= start_x {
        return Vec::new();
    }

    match paint_style {
        PaintBorderStyle::None => Vec::new(),
        PaintBorderStyle::Dot => {
            // Spec §1.5: proportional circular dots aligned to a global grid so vertically
            // adjacent TOC rows line up identically.
            let pitch = (fs * 0.36).max(2.5);
            let radius = (fs * 0.055).clamp(0.45, 1.8);
            emit_grid_aligned_dots(start_x, end_x, dot_y, pitch, radius, color)
        }
        PaintBorderStyle::CircleDot => {
            // Spec §1.5: fixed-pitch circular dot sequence (1.2 pt diameter / 3.0 pt pitch)
            let pitch = pt_to_px(3.0);
            let radius = pt_to_px(0.6);
            emit_grid_aligned_dots(start_x, end_x, dot_y, pitch, radius, color)
        }
        PaintBorderStyle::Dash | PaintBorderStyle::LongDash => {
            let width = (fs * 0.055).clamp(0.6, 2.0);
            let dash = if paint_style == PaintBorderStyle::LongDash {
                vec![fs * 0.55, fs * 0.22]
            } else {
                vec![fs * 0.30, fs * 0.20]
            };
            vec![PaintCommand::StrokeLine {
                x1: start_x,
                y1: rule_y,
                x2: end_x,
                y2: rule_y,
                stroke: StrokeStyle {
                    width,
                    dash_array: dash,
                    dash_offset: 0.0,
                    cap: LineCap::Butt,
                    join: LineJoin::Miter,
                    miter_limit: 4.0,
                },
                color,
                border_style: paint_style,
            }]
        }
        other => {
            // Use Paint IR's canonical 18-style stroke planner for Solid, DashDot, DashDotDot,
            // DoubleSlim, SlimThick, ThickSlim, SlimThickSlim, Wave, DoubleWave, and 3D styles.
            let stroke_w = match other {
                PaintBorderStyle::DoubleSlim
                | PaintBorderStyle::SlimThick
                | PaintBorderStyle::ThickSlim
                | PaintBorderStyle::SlimThickSlim
                | PaintBorderStyle::Thick3D
                | PaintBorderStyle::Thick3DReverse
                | PaintBorderStyle::Slim3D
                | PaintBorderStyle::Slim3DReverse => (fs * 0.14).clamp(1.2, 3.5),
                _ => (fs * 0.06).clamp(0.65, 2.0),
            };
            let plan = other.resolve_stroke_plan(start_x, rule_y, end_x, rule_y, stroke_w, color);
            plan.strokes
                .into_iter()
                .map(|ps| match ps.geometry {
                    StrokeGeometry::Line { x1, y1, x2, y2 } => PaintCommand::StrokeLine {
                        x1,
                        y1,
                        x2,
                        y2,
                        stroke: ps.style,
                        color: ps.color,
                        border_style: other,
                    },
                    StrokeGeometry::Path(path) => PaintCommand::StrokePath {
                        path,
                        stroke: ps.style,
                        color: ps.color,
                    },
                })
                .collect()
        }
    }
}

fn emit_grid_aligned_dots(
    start_x: f64,
    end_x: f64,
    cy: f64,
    pitch: f64,
    radius: f64,
    color: PaintColor,
) -> Vec<PaintCommand> {
    if pitch <= 0.1 || end_x <= start_x {
        return Vec::new();
    }
    let first_idx = ((start_x + radius) / pitch).ceil() as i64;
    let last_idx = ((end_x - radius) / pitch).floor() as i64;
    if last_idx < first_idx {
        return Vec::new();
    }
    let count = ((last_idx - first_idx + 1) as usize).min(2048);
    let mut cmds = Vec::with_capacity(count);
    for step in 0..count {
        let cx = (first_idx + step as i64) as f64 * pitch;
        cmds.push(PaintCommand::DrawEllipse {
            cx,
            cy,
            rx: radius,
            ry: radius,
            fill: Some(PaintBrush::Solid(color)),
            stroke: None,
        });
    }
    cmds
}

/// Build a `RichTabDef` from explicit `RichTabStop`s for convenient test & caller construction.
pub fn rich_tab_def(
    id: u16,
    auto_tab_left: bool,
    auto_tab_right: bool,
    stops: Vec<RichTabStop>,
) -> RichTabDef {
    RichTabDef {
        id,
        auto_tab_left,
        auto_tab_right,
        stops,
        raw_data: None,
    }
}

//! Collision-free 2D data label placement & radial Pie/Donut two-column callout solver.
//!
//! Provides two publication-grade geometric solvers:
//! 1. **Cartesian 2D Label & Leader-Line Solver** ([`solve_cartesian_labels`]):
//!    Two-stage algorithm combining priority-ordered greedy multi-ring 8-direction candidate
//!    placement with iterative force-directed relaxation + minimum-translation-vector (MTV)
//!    separation to eliminate both label-label and label-obstacle (bar/bubble/marker) overlap,
//!    synthesizing clean leader lines whenever a label is displaced from its anchor.
//! 2. **Radial Pie / Donut Two-Column Callout Placer** ([`solve_pie_callouts`]):
//!    Assigns slices to Left and Right columns (with near-pole load rebalancing), separates
//!    each column with a bidirectional exact vertical collision solver guaranteeing zero
//!    overlap even on dense 20+ slice pies, and constructs monotonic 3-segment bent
//!    horizontal leader lines from slice rims to column-aligned labels.

use crate::ooxml_chart::layout::estimate_text_width;
use crate::paint::{
    BorderLineStyle, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, StrokeStyle,
    TextDecorations, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

// ============================================================================
// Core 2D Geometry Primitives
// ============================================================================

/// Axis-aligned 2D bounding box in CSS pixels for label collision solving.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LabelBox {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x: if x.is_finite() { x } else { 0.0 },
            y: if y.is_finite() { y } else { 0.0 },
            width: if width.is_finite() {
                width.max(0.0)
            } else {
                0.0
            },
            height: if height.is_finite() {
                height.max(0.0)
            } else {
                0.0
            },
        }
    }

    pub fn from_center(cx: f64, cy: f64, width: f64, height: f64) -> Self {
        let w = width.max(0.0);
        let h = height.max(0.0);
        Self::new(cx - w * 0.5, cy - h * 0.5, w, h)
    }

    pub fn from_rect_px(r: RectPx) -> Self {
        Self::new(r.x, r.y, r.width, r.height)
    }

    pub fn to_rect_px(self) -> RectPx {
        RectPx {
            x: self.x,
            y: self.y,
            width: self.width.max(0.0),
            height: self.height.max(0.0),
        }
    }

    #[inline]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    #[inline]
    pub fn center_x(self) -> f64 {
        self.x + self.width * 0.5
    }

    #[inline]
    pub fn center_y(self) -> f64 {
        self.y + self.height * 0.5
    }

    #[inline]
    pub fn area(self) -> f64 {
        self.width * self.height
    }

    /// Return a new box expanded symmetrically on all sides by `pad`.
    #[inline]
    pub fn expanded(self, pad: f64) -> Self {
        Self::new(
            self.x - pad,
            self.y - pad,
            (self.width + 2.0 * pad).max(0.0),
            (self.height + 2.0 * pad).max(0.0),
        )
    }

    /// Exact intersection area with `other` (`0.0` if disjoint or merely touching edges).
    #[inline]
    pub fn overlap_area(self, other: Self) -> f64 {
        let ox = (self.right().min(other.right()) - self.x.max(other.x)).max(0.0);
        let oy = (self.bottom().min(other.bottom()) - self.y.max(other.y)).max(0.0);
        ox * oy
    }

    /// True if boxes overlap strictly beyond `eps` in both axes.
    #[inline]
    pub fn intersects(self, other: Self, eps: f64) -> bool {
        let ox = self.right().min(other.right()) - self.x.max(other.x);
        let oy = self.bottom().min(other.bottom()) - self.y.max(other.y);
        ox > eps && oy > eps
    }

    /// Compute the minimum translation vector `(dx, dy)` needed to push `self` out of `other`
    /// with an extra clearance margin `margin`. Returns `None` if already separated.
    pub fn minimum_translation_vector(self, other: Self, margin: f64) -> Option<(f64, f64)> {
        let a = self.expanded(margin * 0.5);
        let b = other.expanded(margin * 0.5);
        let ox = a.right().min(b.right()) - a.x.max(b.x);
        let oy = a.bottom().min(b.bottom()) - a.y.max(b.y);
        if ox <= 1e-6 || oy <= 1e-6 {
            return None;
        }
        let dcx = self.center_x() - other.center_x();
        let dcy = self.center_y() - other.center_y();
        if ox < oy {
            let dir = if dcx >= 0.0 { 1.0 } else { -1.0 };
            Some((dir * ox, 0.0))
        } else {
            let dir = if dcy >= 0.0 { 1.0 } else { -1.0 };
            Some((0.0, dir * oy))
        }
    }

    /// Clamp box position so it remains completely inside `bounds` (when `bounds` is large enough).
    pub fn clamped_to(self, bounds: RectPx) -> Self {
        let min_x = bounds.x;
        let max_x = (bounds.x + bounds.width - self.width).max(min_x);
        let min_y = bounds.y;
        let max_y = (bounds.y + bounds.height - self.height).max(min_y);
        Self {
            x: self.x.clamp(min_x, max_x),
            y: self.y.clamp(min_y, max_y),
            width: self.width,
            height: self.height,
        }
    }

    /// Amount of box area extending outside `bounds` (used as a boundary penalty).
    pub fn outside_area(self, bounds: RectPx) -> f64 {
        let inside = self.overlap_area(Self::from_rect_px(bounds));
        (self.area() - inside).max(0.0)
    }

    /// Nearest point on the perimeter of `self` to `(px, py)` for clean leader-line attachment.
    pub fn nearest_border_point(self, px: f64, py: f64) -> (f64, f64) {
        let cx = px.clamp(self.x, self.right());
        let cy = py.clamp(self.y, self.bottom());
        // If point lies strictly inside the box, project onto closest edge midpoint.
        if (cx - px).abs() < 1e-9 && (cy - py).abs() < 1e-9 {
            let dl = (px - self.x).abs();
            let dr = (self.right() - px).abs();
            let dt = (py - self.y).abs();
            let db = (self.bottom() - py).abs();
            let m = dl.min(dr).min(dt).min(db);
            if (m - dt).abs() < 1e-9 {
                return (self.center_x(), self.y);
            } else if (m - db).abs() < 1e-9 {
                return (self.center_x(), self.bottom());
            } else if (m - dl).abs() < 1e-9 {
                return (self.x, self.center_y());
            } else {
                return (self.right(), self.center_y());
            }
        }
        (cx, cy)
    }

    /// Euclidean distance from `(px, py)` to the nearest point of `self`.
    pub fn distance_to_point(self, px: f64, py: f64) -> f64 {
        let cx = px.clamp(self.x, self.right());
        let cy = py.clamp(self.y, self.bottom());
        (px - cx).hypot(py - cy)
    }
}

// ============================================================================
// Cartesian 2D Data Label & Leader-Line Solver
// ============================================================================

/// Semantic anchor kind guiding preferred placement directions for each chart family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LabelAnchorKind {
    /// Positive vertical column bar top (prefers North, fallback Inside/NE/NW).
    #[default]
    BarTop,
    /// Negative vertical column bar bottom (prefers South, fallback Inside/SE/SW).
    BarBottom,
    /// Stacked bar interior centered label (prefers Center, fallback outside).
    BarInside,
    /// Horizontal bar tip (prefers East for positive, West for negative).
    HorizontalBarEnd { positive: bool },
    /// Line chart vertex (prefers North or South depending on local curvature).
    LinePoint,
    /// Scatter plot marker (full 8-direction radial search).
    ScatterPoint,
    /// Bubble chart marker with radius `radius_px` clearance.
    BubblePoint { radius_px_tenths: u32 },
    /// Trendline equation / `R²` annotation box.
    TrendlineEquation,
    /// Reference line or target zone badge.
    ReferenceTag,
}

/// Input data label candidate before collision resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelCandidate {
    pub id: usize,
    pub series_index: usize,
    pub point_index: usize,
    pub text: String,
    pub anchor_x: f64,
    pub anchor_y: f64,
    pub width: f64,
    pub height: f64,
    /// Higher priority labels are placed first and move less during relaxation.
    pub priority: f64,
    pub anchor_kind: LabelAnchorKind,
    pub color: PaintColor,
    pub font_size_px: f64,
    pub bold: bool,
    pub allow_leader_line: bool,
    /// Optional interior bar rectangle for `BarInside` / fallback placement.
    pub host_rect: Option<LabelBox>,
}

impl LabelCandidate {
    /// Construct a candidate with automatically estimated width & height from its text & font size.
    #[allow(clippy::too_many_arguments)]
    pub fn measured(
        id: usize,
        series_index: usize,
        point_index: usize,
        text: impl Into<String>,
        anchor_x: f64,
        anchor_y: f64,
        anchor_kind: LabelAnchorKind,
        color: PaintColor,
        font_size_px: f64,
        bold: bool,
    ) -> Self {
        let text = text.into();
        let pad_x = 4.0;
        let pad_y = 2.0;
        let width = estimate_text_width(&text, font_size_px) + pad_x;
        let height = font_size_px * 1.25 + pad_y;
        Self {
            id,
            series_index,
            point_index,
            text,
            anchor_x,
            anchor_y,
            width,
            height,
            priority: 1.0,
            anchor_kind,
            color,
            font_size_px,
            bold,
            allow_leader_line: true,
            host_rect: None,
        }
    }
}

/// Solid visual obstacle (bars, bubbles, markers, legend box) that labels should avoid overlapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObstacleRect {
    pub rect: LabelBox,
    /// Penalty weight per unit overlap area (default `1.0`; use `> 2.0` for hard obstacles).
    pub weight: f64,
    /// Optional owning `(series_index, point_index)` so an `Inside` label ignores its own bar.
    pub owner: Option<(usize, usize)>,
}

impl ObstacleRect {
    pub fn new(rect: LabelBox, weight: f64) -> Self {
        Self {
            rect,
            weight: weight.max(0.0),
            owner: None,
        }
    }

    pub fn for_point(rect: LabelBox, weight: f64, series_index: usize, point_index: usize) -> Self {
        Self {
            rect,
            weight: weight.max(0.0),
            owner: Some((series_index, point_index)),
        }
    }
}

/// Polyline leader connecting a displaced label back to its data anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaderLineGeometry {
    /// Ordered polyline vertices `(x, y)` starting at the data anchor and ending at the label edge.
    pub points: Vec<(f64, f64)>,
    pub color: PaintColor,
    pub stroke_width: f64,
}

/// Final resolved label position and optional leader line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedLabel {
    pub id: usize,
    pub series_index: usize,
    pub point_index: usize,
    pub text: String,
    pub rect: LabelBox,
    pub anchor_x: f64,
    pub anchor_y: f64,
    pub color: PaintColor,
    pub font_size_px: f64,
    pub bold: bool,
    pub leader_line: Option<LeaderLineGeometry>,
    pub displaced_distance: f64,
    pub hidden: bool,
    pub residual_overlap: f64,
}

/// Configuration for the Cartesian 2D collision-free label solver.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelPlacementConfig {
    /// Primary plot area rectangle (preferred label domain).
    pub plot_bounds: RectPx,
    /// Outer chart canvas bounds (hard clamp domain so labels never clip off-page).
    pub outer_bounds: RectPx,
    /// Minimum separation margin in CSS pixels between any two placed labels.
    pub min_clearance_px: f64,
    /// Default offset gap in CSS pixels from the data anchor point.
    pub anchor_offset_px: f64,
    /// Emit a leader line when label edge distance from anchor exceeds this threshold.
    pub leader_threshold_px: f64,
    /// Maximum force-relaxation / MTV separation iterations.
    pub max_relaxation_iters: usize,
    /// Hide lower-priority labels if they still overlap after relaxation in ultra-crowded regions.
    pub hide_unresolvable: bool,
    /// Maximum allowed displacement from anchor before considering a label unresolvable.
    pub max_displacement_px: f64,
    /// Color for generated leader lines.
    pub leader_color: PaintColor,
    /// Stroke width for generated leader lines.
    pub leader_stroke_width: f64,
}

impl LabelPlacementConfig {
    pub fn new(plot_bounds: RectPx, outer_bounds: RectPx) -> Self {
        Self {
            plot_bounds,
            outer_bounds,
            min_clearance_px: 2.5,
            anchor_offset_px: 5.0,
            leader_threshold_px: 12.0,
            max_relaxation_iters: 48,
            hide_unresolvable: false,
            max_displacement_px: 96.0,
            leader_color: PaintColor::rgba(100, 116, 139, 200),
            leader_stroke_width: 0.85,
        }
    }
}

/// Result bundle returned by [`solve_cartesian_labels`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelPlacementSolution {
    pub labels: Vec<PlacedLabel>,
    pub visible_count: usize,
    pub hidden_count: usize,
    pub overlap_pair_count: usize,
    pub total_overlap_area: f64,
    pub leader_line_count: usize,
}

/// Preferred 2D placement offsets `(dx_dir, dy_dir, preference_penalty)` tailored per anchor kind.
fn candidate_directions(kind: LabelAnchorKind) -> &'static [(f64, f64, f64)] {
    match kind {
        LabelAnchorKind::BarTop => &[
            (0.0, -1.0, 0.0),
            (0.65, -0.85, 0.35),
            (-0.65, -0.85, 0.35),
            (1.0, -0.35, 0.75),
            (-1.0, -0.35, 0.75),
            (0.0, 1.0, 1.4),
            (1.0, 0.4, 1.6),
            (-1.0, 0.4, 1.6),
        ],
        LabelAnchorKind::BarBottom => &[
            (0.0, 1.0, 0.0),
            (0.65, 0.85, 0.35),
            (-0.65, 0.85, 0.35),
            (1.0, 0.35, 0.75),
            (-1.0, 0.35, 0.75),
            (0.0, -1.0, 1.4),
            (1.0, -0.4, 1.6),
            (-1.0, -0.4, 1.6),
        ],
        LabelAnchorKind::BarInside => &[
            (0.0, 0.0, 0.0),
            (0.0, -1.0, 0.5),
            (0.0, 1.0, 0.6),
            (1.0, 0.0, 0.8),
            (-1.0, 0.0, 0.8),
            (0.7, -0.7, 1.0),
            (-0.7, -0.7, 1.0),
            (0.7, 0.7, 1.1),
        ],
        LabelAnchorKind::HorizontalBarEnd { positive: true } => &[
            (1.0, 0.0, 0.0),
            (0.85, -0.65, 0.35),
            (0.85, 0.65, 0.35),
            (0.0, -1.0, 0.75),
            (0.0, 1.0, 0.75),
            (-1.0, 0.0, 1.3),
            (-0.7, -0.7, 1.5),
            (-0.7, 0.7, 1.5),
        ],
        LabelAnchorKind::HorizontalBarEnd { positive: false } => &[
            (-1.0, 0.0, 0.0),
            (-0.85, -0.65, 0.35),
            (-0.85, 0.65, 0.35),
            (0.0, -1.0, 0.75),
            (0.0, 1.0, 0.75),
            (1.0, 0.0, 1.3),
            (0.7, -0.7, 1.5),
            (0.7, 0.7, 1.5),
        ],
        LabelAnchorKind::LinePoint | LabelAnchorKind::TrendlineEquation => &[
            (0.0, -1.0, 0.0),
            (0.0, 1.0, 0.15),
            (0.75, -0.75, 0.25),
            (-0.75, -0.75, 0.25),
            (0.75, 0.75, 0.35),
            (-0.75, 0.75, 0.35),
            (1.0, 0.0, 0.45),
            (-1.0, 0.0, 0.45),
        ],
        LabelAnchorKind::ScatterPoint
        | LabelAnchorKind::BubblePoint { .. }
        | LabelAnchorKind::ReferenceTag => &[
            (0.707, -0.707, 0.0),
            (0.0, -1.0, 0.05),
            (1.0, 0.0, 0.10),
            (0.707, 0.707, 0.15),
            (0.0, 1.0, 0.20),
            (-0.707, -0.707, 0.20),
            (-1.0, 0.0, 0.25),
            (-0.707, 0.707, 0.30),
        ],
    }
}

/// Build a candidate [`LabelBox`] offset along unit-like direction `(dx, dy)` at radial ring `ring_px`.
fn box_at_direction(cand: &LabelCandidate, dx: f64, dy: f64, ring_px: f64) -> LabelBox {
    if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
        return LabelBox::from_center(cand.anchor_x, cand.anchor_y, cand.width, cand.height);
    }
    let extra_r = match cand.anchor_kind {
        LabelAnchorKind::BubblePoint { radius_px_tenths } => f64::from(radius_px_tenths) * 0.1,
        _ => 0.0,
    };
    let dist = ring_px + extra_r;
    // Offset by half-extents projected onto direction so the label clears the anchor cleanly.
    let cx = cand.anchor_x + dx * (cand.width * 0.5 + dist);
    let cy = cand.anchor_y + dy * (cand.height * 0.5 + dist);
    LabelBox::from_center(cx, cy, cand.width, cand.height)
}

/// Evaluate total placement cost for candidate box `b` against placed boxes, obstacles, and bounds.
#[allow(clippy::too_many_arguments)]
fn evaluate_candidate_cost(
    b: LabelBox,
    cand: &LabelCandidate,
    placed: &[LabelBox],
    obstacles: &[ObstacleRect],
    config: &LabelPlacementConfig,
    dir_penalty: f64,
    ring_penalty: f64,
) -> f64 {
    let clearance = config.min_clearance_px;
    let expanded = b.expanded(clearance * 0.5);

    // 1. Heavy penalty for overlapping any already-placed label.
    let mut label_overlap_cost = 0.0;
    for &other in placed {
        let ov = expanded.overlap_area(other.expanded(clearance * 0.5));
        if ov > 0.0 {
            label_overlap_cost += ov * 60.0 + 400.0;
        }
    }

    // 2. Penalty for overlapping bars/bubbles/markers (skip own bar when BarInside).
    let mut obstacle_cost = 0.0;
    let ignore_own = matches!(cand.anchor_kind, LabelAnchorKind::BarInside);
    for obs in obstacles {
        if ignore_own && obs.owner == Some((cand.series_index, cand.point_index)) {
            continue;
        }
        let ov = b.overlap_area(obs.rect);
        if ov > 0.0 {
            obstacle_cost += ov * 18.0 * obs.weight + 65.0 * obs.weight;
        }
    }

    // 3. Soft penalty for leaving plot bounds, heavy penalty for leaving outer canvas bounds.
    let plot_out = b.outside_area(config.plot_bounds);
    let outer_out = b.outside_area(config.outer_bounds);
    let bounds_cost = plot_out * 1.8 + outer_out * 85.0;

    // 4. Anchor proximity & preferred direction cost.
    let dist = b.distance_to_point(cand.anchor_x, cand.anchor_y);
    let dist_cost = dist * 0.65 + dir_penalty * 8.0 + ring_penalty * 14.0;

    label_overlap_cost + obstacle_cost + bounds_cost + dist_cost
}

/// Solve collision-free 2D data label positions for Bar, Line, Area, Scatter, and Bubble charts.
///
/// Uses a two-stage hybrid algorithm:
/// 1. Priority-ordered greedy search across 8 directions × 4 radial rings (+ optional host bar interior).
/// 2. Iterative force-directed relaxation with exact MTV pairwise label separation, obstacle push-out,
///    soft anchor spring, and hard canvas boundary clamping.
pub fn solve_cartesian_labels(
    candidates: &[LabelCandidate],
    obstacles: &[ObstacleRect],
    config: &LabelPlacementConfig,
) -> LabelPlacementSolution {
    if candidates.is_empty() {
        return LabelPlacementSolution {
            labels: Vec::new(),
            visible_count: 0,
            hidden_count: 0,
            overlap_pair_count: 0,
            total_overlap_area: 0.0,
            leader_line_count: 0,
        };
    }

    // Sort indices by descending priority (deterministic tie-break by id).
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_by(|&a, &b| {
        candidates[b]
            .priority
            .total_cmp(&candidates[a].priority)
            .then_with(|| candidates[a].id.cmp(&candidates[b].id))
    });

    let n = candidates.len();
    let mut boxes: Vec<LabelBox> = vec![LabelBox::new(0.0, 0.0, 0.0, 0.0); n];
    let mut ideal_centers: Vec<(f64, f64)> = vec![(0.0, 0.0); n];
    let mut placed_boxes: Vec<LabelBox> = Vec::with_capacity(n);

    // Stage 1: Priority-ordered greedy multi-ring 8-direction search.
    let base_off = config.anchor_offset_px.max(2.0);
    let rings: [(f64, f64); 4] = [
        (base_off, 0.0),
        (base_off + 12.0, 0.6),
        (base_off + 26.0, 1.4),
        (base_off + 44.0, 2.5),
    ];

    for &idx in &order {
        let cand = &candidates[idx];
        let dirs = candidate_directions(cand.anchor_kind);
        let mut best_box =
            box_at_direction(cand, dirs[0].0, dirs[0].1, base_off).clamped_to(config.outer_bounds);
        let mut best_cost = f64::INFINITY;

        // Also test host bar interior center when available and sufficiently large.
        if let Some(host) = cand.host_rect
            && host.width >= cand.width + 2.0
            && host.height >= cand.height + 2.0
        {
            let inside =
                LabelBox::from_center(host.center_x(), host.center_y(), cand.width, cand.height);
            let cost =
                evaluate_candidate_cost(inside, cand, &placed_boxes, obstacles, config, 0.25, 0.0);
            if cost < best_cost {
                best_cost = cost;
                best_box = inside;
            }
        }

        for &(ring_px, ring_pen) in &rings {
            for &(dx, dy, dir_pen) in dirs {
                let trial = box_at_direction(cand, dx, dy, ring_px).clamped_to(config.outer_bounds);
                let cost = evaluate_candidate_cost(
                    trial,
                    cand,
                    &placed_boxes,
                    obstacles,
                    config,
                    dir_pen,
                    ring_pen,
                );
                if cost < best_cost {
                    best_cost = cost;
                    best_box = trial;
                }
            }
            // Early exit if we already found a zero-collision placement on an inner ring.
            if best_cost < 35.0 {
                break;
            }
        }

        boxes[idx] = best_box;
        ideal_centers[idx] = (best_box.center_x(), best_box.center_y());
        placed_boxes.push(best_box);
    }

    // Stage 2: Iterative force-directed relaxation + exact MTV overlap separation.
    let clearance = config.min_clearance_px.max(0.5);
    let max_iters = config.max_relaxation_iters.min(200);
    for iter in 0..max_iters {
        let mut forces = vec![(0.0_f64, 0.0_f64); n];
        let mut any_overlap = false;

        // 2a. Pairwise label-label MTV repulsion.
        for i in 0..n {
            for j in (i + 1)..n {
                if let Some((mx, mut my)) = boxes[i].minimum_translation_vector(boxes[j], clearance)
                {
                    any_overlap = true;
                    // Deterministic symmetry breaking when centers coincide.
                    if mx.abs() < 1e-6 && my.abs() < 1e-6 {
                        my = -(boxes[i].height + clearance);
                    }
                    let pi = candidates[i].priority.max(0.1);
                    let pj = candidates[j].priority.max(0.1);
                    let wi = pj / (pi + pj);
                    let wj = pi / (pi + pj);
                    forces[i].0 += mx * wi * 0.65;
                    forces[i].1 += my * wi * 0.65;
                    forces[j].0 -= mx * wj * 0.65;
                    forces[j].1 -= my * wj * 0.65;
                }
            }
        }

        // 2b. Obstacle repulsion (keep labels off bars/bubbles).
        let obs_damping = if iter < max_iters / 2 { 0.45 } else { 0.25 };
        for i in 0..n {
            if matches!(candidates[i].anchor_kind, LabelAnchorKind::BarInside) {
                continue;
            }
            for obs in obstacles {
                if let Some((mx, my)) =
                    boxes[i].minimum_translation_vector(obs.rect, clearance * 0.5)
                {
                    forces[i].0 += mx * obs_damping * obs.weight.min(2.0);
                    forces[i].1 += my * obs_damping * obs.weight.min(2.0);
                }
            }
        }

        // 2c. Gentle spring attraction back to ideal anchor neighborhood during early iterations.
        if iter < max_iters / 3 {
            for i in 0..n {
                let dx = ideal_centers[i].0 - boxes[i].center_x();
                let dy = ideal_centers[i].1 - boxes[i].center_y();
                forces[i].0 += dx * 0.04;
                forces[i].1 += dy * 0.04;
            }
        }

        // Apply clamped displacements & keep inside outer canvas bounds.
        let mut max_move = 0.0_f64;
        for i in 0..n {
            let (fx, fy) = forces[i];
            let step_len = fx.hypot(fy);
            if step_len <= 1e-6 {
                continue;
            }
            let cap = 28.0;
            let scale = if step_len > cap { cap / step_len } else { 1.0 };
            let next = LabelBox {
                x: boxes[i].x + fx * scale,
                y: boxes[i].y + fy * scale,
                width: boxes[i].width,
                height: boxes[i].height,
            }
            .clamped_to(config.outer_bounds);
            let moved = (next.x - boxes[i].x).hypot(next.y - boxes[i].y);
            max_move = max_move.max(moved);
            boxes[i] = next;
        }

        if !any_overlap && max_move < 0.15 {
            break;
        }
    }

    // Stage 3: Final exact vertical/horizontal sweep for any stubborn residual label pairs.
    for _ in 0..8 {
        let mut resolved = true;
        for i in 0..n {
            for j in (i + 1)..n {
                if let Some((mx, my)) =
                    boxes[i].minimum_translation_vector(boxes[j], clearance * 0.5)
                {
                    resolved = false;
                    // Move the lower-priority label fully out if possible, otherwise split.
                    if candidates[i].priority >= candidates[j].priority {
                        let moved_j = LabelBox {
                            x: boxes[j].x - mx,
                            y: boxes[j].y - my,
                            ..boxes[j]
                        }
                        .clamped_to(config.outer_bounds);
                        boxes[j] = moved_j;
                    } else {
                        let moved_i = LabelBox {
                            x: boxes[i].x + mx,
                            y: boxes[i].y + my,
                            ..boxes[i]
                        }
                        .clamped_to(config.outer_bounds);
                        boxes[i] = moved_i;
                    }
                }
            }
        }
        if resolved {
            break;
        }
    }

    // Stage 4: Optional hiding of unresolvable overlapping low-priority labels.
    let mut hidden = vec![false; n];
    if config.hide_unresolvable {
        let mut kept: Vec<usize> = Vec::with_capacity(n);
        for &idx in &order {
            let b = boxes[idx];
            let dist = b.distance_to_point(candidates[idx].anchor_x, candidates[idx].anchor_y);
            let collides = kept.iter().any(|&k| b.intersects(boxes[k], 0.25));
            if collides || dist > config.max_displacement_px {
                hidden[idx] = true;
            } else {
                kept.push(idx);
            }
        }
    }

    // Assemble PlacedLabel entries and leader-line geometries.
    let mut labels = Vec::with_capacity(n);
    let mut leader_line_count = 0usize;
    let mut visible_count = 0usize;
    let mut hidden_count = 0usize;

    for i in 0..n {
        let cand = &candidates[i];
        let b = boxes[i];
        let is_hidden = hidden[i];
        if is_hidden {
            hidden_count += 1;
        } else {
            visible_count += 1;
        }

        let dist = b.distance_to_point(cand.anchor_x, cand.anchor_y);
        let leader_line =
            if !is_hidden && cand.allow_leader_line && dist > config.leader_threshold_px {
                let (tx, ty) = b.nearest_border_point(cand.anchor_x, cand.anchor_y);
                // Pull endpoint 1.5px back from text border for visual clarity.
                let vx = tx - cand.anchor_x;
                let vy = ty - cand.anchor_y;
                let len = vx.hypot(vy).max(1e-6);
                let shrink = 1.5_f64.min(len * 0.25);
                let ex = tx - (vx / len) * shrink;
                let ey = ty - (vy / len) * shrink;
                leader_line_count += 1;
                Some(LeaderLineGeometry {
                    points: vec![(cand.anchor_x, cand.anchor_y), (ex, ey)],
                    color: config.leader_color,
                    stroke_width: config.leader_stroke_width,
                })
            } else {
                None
            };

        // Compute residual overlap area against other visible labels.
        let mut residual_overlap = 0.0;
        if !is_hidden {
            for (j, &other) in boxes.iter().enumerate() {
                if i != j && !hidden[j] {
                    residual_overlap += b.overlap_area(other);
                }
            }
        }

        labels.push(PlacedLabel {
            id: cand.id,
            series_index: cand.series_index,
            point_index: cand.point_index,
            text: cand.text.clone(),
            rect: b,
            anchor_x: cand.anchor_x,
            anchor_y: cand.anchor_y,
            color: cand.color,
            font_size_px: cand.font_size_px,
            bold: cand.bold,
            leader_line,
            displaced_distance: dist,
            hidden: is_hidden,
            residual_overlap,
        });
    }

    let (overlap_pair_count, total_overlap_area) = measure_placed_label_overlaps(&labels);

    LabelPlacementSolution {
        labels,
        visible_count,
        hidden_count,
        overlap_pair_count,
        total_overlap_area,
        leader_line_count,
    }
}

/// Count overlapping visible label pairs and sum pairwise intersection areas.
pub fn measure_placed_label_overlaps(labels: &[PlacedLabel]) -> (usize, f64) {
    let mut pairs = 0usize;
    let mut total = 0.0;
    for i in 0..labels.len() {
        if labels[i].hidden {
            continue;
        }
        for j in (i + 1)..labels.len() {
            if labels[j].hidden {
                continue;
            }
            let ov = labels[i].rect.overlap_area(labels[j].rect);
            if ov > 1e-4 {
                pairs += 1;
                total += ov;
            }
        }
    }
    (pairs, total)
}

/// Count how many visible labels overlap any obstacle (excluding `BarInside` own bars).
pub fn count_label_obstacle_overlaps(labels: &[PlacedLabel], obstacles: &[ObstacleRect]) -> usize {
    let mut count = 0usize;
    for lbl in labels {
        if lbl.hidden {
            continue;
        }
        for obs in obstacles {
            if lbl.rect.overlap_area(obs.rect) > 1e-2 {
                count += 1;
                break;
            }
        }
    }
    count
}

// ============================================================================
// Radial Pie / Donut Two-Column Outside Callout Placer
// ============================================================================

/// Which outside column a pie/donut callout label is routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PieCalloutSide {
    Left,
    Right,
}

/// Input slice descriptor for radial two-column callout placement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PieCalloutSlice {
    pub index: usize,
    pub label: String,
    pub value: f64,
    pub fraction: f64,
    /// Mid-angle of the slice in radians (`0` = +X right, `-π/2` = 12 o'clock top, increasing clockwise).
    pub mid_angle_rad: f64,
    pub color: PaintColor,
    /// Optional radial explosion offset in CSS pixels for this slice.
    pub explosion_px: f64,
}

/// Configuration for the Pie / Donut two-column outside callout placer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PieCalloutConfig {
    pub cx: f64,
    pub cy: f64,
    pub outer_radius: f64,
    pub inner_radius: f64,
    pub bounds: RectPx,
    /// Distance from pie rim to the radial elbow turn point.
    pub elbow_radial_ext_px: f64,
    /// Length of horizontal stub segment connecting elbow to aligned column edge.
    pub horizontal_stub_px: f64,
    /// Extra horizontal gap between column edge and label text.
    pub text_gap_px: f64,
    /// Base label font size in CSS pixels.
    pub font_size_px: f64,
    /// Minimum vertical gap between adjacent callout labels in the same column.
    pub min_vertical_gap_px: f64,
    /// Maximum label text width before truncation with ellipsis.
    pub max_label_width_px: f64,
    /// Leader stroke width in CSS pixels.
    pub leader_stroke_width: f64,
    /// Whether to rebalance slices near 12 o'clock / 6 o'clock between columns if one side is crowded.
    pub enable_pole_rebalancing: bool,
    /// Show slice percentage alongside label text (`"Category (12.5%)"`).
    pub show_percent: bool,
    /// Text color override (uses dark slate by default).
    pub text_color: PaintColor,
}

impl PieCalloutConfig {
    pub fn new(cx: f64, cy: f64, outer_radius: f64, bounds: RectPx) -> Self {
        Self {
            cx,
            cy,
            outer_radius: outer_radius.max(12.0),
            inner_radius: 0.0,
            bounds,
            elbow_radial_ext_px: 14.0,
            horizontal_stub_px: 14.0,
            text_gap_px: 4.0,
            font_size_px: 9.5,
            min_vertical_gap_px: 2.0,
            max_label_width_px: 115.0,
            leader_stroke_width: 0.95,
            enable_pole_rebalancing: true,
            show_percent: true,
            text_color: PaintColor::rgb(30, 41, 59),
        }
    }
}

/// One placed outside callout label with its exact 3-segment bent leader polyline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiePlacedCallout {
    pub slice_index: usize,
    pub side: PieCalloutSide,
    pub display_text: String,
    pub rect: LabelBox,
    pub font_size_px: f64,
    pub color: PaintColor,
    pub text_color: PaintColor,
    /// Anchor on the slice outer rim `(x0, y0)`.
    pub rim_point: (f64, f64),
    /// Radial bend elbow `(x1, y1)`.
    pub elbow_point: (f64, f64),
    /// Horizontal landing point beside the label text `(x2, y2)`.
    pub landing_point: (f64, f64),
    pub leader_line: LeaderLineGeometry,
}

/// Complete output of [`solve_pie_callouts`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PieCalloutSolution {
    pub callouts: Vec<PiePlacedCallout>,
    pub left_count: usize,
    pub right_count: usize,
    pub effective_font_size_px: f64,
    pub overlap_pair_count: usize,
    pub zero_overlaps: bool,
}

/// Internal entry used during column assignment and exact vertical collision separation.
#[derive(Debug, Clone)]
struct ColumnEntry {
    slice_idx: usize,
    side: PieCalloutSide,
    mid_angle: f64,
    display_text: String,
    rim_x: f64,
    rim_y: f64,
    ideal_y: f64,
    resolved_y: f64,
    width: f64,
    height: f64,
    color: PaintColor,
}

/// Truncate a string with `'…'` so its estimated pixel width does not exceed `max_width_px`.
fn truncate_to_width(text: &str, font_size_px: f64, max_width_px: f64) -> String {
    if max_width_px <= 12.0 || estimate_text_width(text, font_size_px) <= max_width_px {
        return text.to_string();
    }
    let ellipsis_w = estimate_text_width("…", font_size_px);
    let target = (max_width_px - ellipsis_w).max(6.0);
    let mut out = String::new();
    for ch in text.chars() {
        let mut next = out.clone();
        next.push(ch);
        if estimate_text_width(&next, font_size_px) > target {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// Normalize an angle in radians to `[-π, π)`.
fn normalize_angle_signed(mut a: f64) -> f64 {
    a %= TAU;
    if a >= PI {
        a -= TAU;
    } else if a < -PI {
        a += TAU;
    }
    a
}

/// Exact 1D vertical collision separation within `[y_min, y_max]`.
///
/// Sorts entries by `ideal_y`, runs a top-down push, bottom-up push, and — if the total
/// stack height exceeds `[y_min, y_max]` — proportionally compresses box heights & gaps
/// so EVERY adjacent pair satisfies `y[i+1] - y[i] >= (h[i] + h[i+1])/2 + gap` with
/// strictly zero overlap and zero out-of-bounds overflow!
fn separate_column_vertically(
    entries: &mut [ColumnEntry],
    y_min: f64,
    y_max: f64,
    min_gap: f64,
) -> f64 {
    if entries.is_empty() {
        return 1.0;
    }
    entries.sort_by(|a, b| {
        a.ideal_y
            .total_cmp(&b.ideal_y)
            .then_with(|| a.slice_idx.cmp(&b.slice_idx))
    });

    let n = entries.len();
    let avail_h = (y_max - y_min).max(10.0);
    let total_needed: f64 =
        entries.iter().map(|e| e.height).sum::<f64>() + (n.saturating_sub(1) as f64) * min_gap;

    // If dense column (e.g. 12+ slices on one side) exceeds vertical budget, scale down cleanly
    // so every single callout still fits inside [y_min, y_max] with strictly zero overlap!
    let scale = if total_needed > avail_h && total_needed > 1e-6 {
        (avail_h / total_needed).clamp(0.35, 1.0)
    } else {
        1.0
    };

    let eff_gap = if scale < 1.0 {
        (min_gap * scale).max(0.5)
    } else {
        min_gap
    };
    if scale < 1.0 {
        for e in entries.iter_mut() {
            e.height = (e.height * scale).max(4.0);
        }
    }

    // Recompute if floor clamp made stack slightly taller than avail_h.
    let actual_total: f64 =
        entries.iter().map(|e| e.height).sum::<f64>() + (n.saturating_sub(1) as f64) * eff_gap;
    if actual_total >= avail_h - 1e-6 {
        // Pack evenly top-to-bottom across [y_min, y_max] with exact non-overlapping pitch.
        let pitch = avail_h / (n as f64);
        let packed_h = (pitch - 0.6).max(2.0);
        for (i, e) in entries.iter_mut().enumerate() {
            e.height = e.height.min(packed_h);
            e.resolved_y = y_min + pitch * (i as f64 + 0.5);
        }
        return scale;
    }

    // Initialize resolved_y clamped inside [y_min + h/2, y_max - h/2].
    for e in entries.iter_mut() {
        let half = e.height * 0.5;
        e.resolved_y = e.ideal_y.clamp(y_min + half, y_max - half);
    }

    // Pass 1: Top-to-bottom sweep enforcing minimum separation.
    for i in 1..n {
        let prev_bottom = entries[i - 1].resolved_y + entries[i - 1].height * 0.5;
        let min_y = prev_bottom + eff_gap + entries[i].height * 0.5;
        if entries[i].resolved_y < min_y {
            entries[i].resolved_y = min_y;
        }
    }

    // Pass 2: Clamp bottom-most entry into `y_max` and sweep bottom-to-top.
    let last_half = entries[n - 1].height * 0.5;
    if entries[n - 1].resolved_y + last_half > y_max {
        entries[n - 1].resolved_y = y_max - last_half;
        for i in (0..(n - 1)).rev() {
            let next_top = entries[i + 1].resolved_y - entries[i + 1].height * 0.5;
            let max_y = next_top - eff_gap - entries[i].height * 0.5;
            if entries[i].resolved_y > max_y {
                entries[i].resolved_y = max_y;
            }
        }
    }

    // Pass 3: If top entry was pushed above `y_min`, clamp top and do final top-down sweep.
    let first_half = entries[0].height * 0.5;
    if entries[0].resolved_y - first_half < y_min {
        entries[0].resolved_y = y_min + first_half;
        for i in 1..n {
            let prev_bottom = entries[i - 1].resolved_y + entries[i - 1].height * 0.5;
            let min_y = prev_bottom + eff_gap + entries[i].height * 0.5;
            if entries[i].resolved_y < min_y {
                entries[i].resolved_y = min_y;
            }
        }
    }

    scale
}

/// Place Pie / Donut slice labels into Left & Right outside columns with exact vertical
/// collision separation and crisp 3-segment bent horizontal leader lines.
pub fn solve_pie_callouts(
    slices: &[PieCalloutSlice],
    config: &PieCalloutConfig,
) -> PieCalloutSolution {
    if slices.is_empty() {
        return PieCalloutSolution {
            callouts: Vec::new(),
            left_count: 0,
            right_count: 0,
            effective_font_size_px: config.font_size_px,
            overlap_pair_count: 0,
            zero_overlaps: true,
        };
    }

    // Compute available horizontal room for left & right label columns.
    let r_out = config.outer_radius.max(12.0);
    let r_elbow = r_out + config.elbow_radial_ext_px;
    let right_col_x = (config.cx + r_elbow + config.horizontal_stub_px)
        .min(config.bounds.x + config.bounds.width - 28.0);
    let left_col_x = (config.cx - r_elbow - config.horizontal_stub_px).max(config.bounds.x + 28.0);

    let max_right_w =
        ((config.bounds.x + config.bounds.width) - right_col_x - config.text_gap_px - 2.0)
            .clamp(24.0, config.max_label_width_px);
    let max_left_w = (left_col_x - config.bounds.x - config.text_gap_px - 2.0)
        .clamp(24.0, config.max_label_width_px);

    // Step 1: Partition slices into Left vs Right column by cos(mid_angle).
    let mut left_entries: Vec<ColumnEntry> = Vec::new();
    let mut right_entries: Vec<ColumnEntry> = Vec::new();
    let base_h = config.font_size_px * 1.28 + 2.0;

    for slice in slices {
        let angle = normalize_angle_signed(slice.mid_angle_rad);
        let (sin_a, cos_a) = angle.sin_cos();
        let side = if cos_a >= 0.0 {
            PieCalloutSide::Right
        } else {
            PieCalloutSide::Left
        };
        let raw_text = if config.show_percent {
            format!("{} ({:.1}%)", slice.label, slice.fraction * 100.0)
        } else {
            slice.label.clone()
        };
        let max_w = match side {
            PieCalloutSide::Right => max_right_w,
            PieCalloutSide::Left => max_left_w,
        };
        let display_text = truncate_to_width(&raw_text, config.font_size_px, max_w);
        let width = estimate_text_width(&display_text, config.font_size_px) + 4.0;
        let rim_r = r_out + slice.explosion_px.max(0.0);
        let rim_x = config.cx + rim_r * cos_a;
        let rim_y = config.cy + rim_r * sin_a;
        let ideal_y = config.cy + (r_elbow + slice.explosion_px.max(0.0)) * sin_a;

        let entry = ColumnEntry {
            slice_idx: slice.index,
            side,
            mid_angle: angle,
            display_text,
            rim_x,
            rim_y,
            ideal_y,
            resolved_y: ideal_y,
            width,
            height: base_h,
            color: slice.color,
        };
        match side {
            PieCalloutSide::Right => right_entries.push(entry),
            PieCalloutSide::Left => left_entries.push(entry),
        }
    }

    // Step 2: Optional near-pole rebalancing when one column has significantly more slices
    // than the other (e.g., many small slices clustered near 12 o'clock).
    if config.enable_pole_rebalancing && slices.len() >= 6 {
        let mut iter_guard = 0;
        while left_entries.len().abs_diff(right_entries.len()) > 2 && iter_guard < slices.len() {
            iter_guard += 1;
            let move_from_right = right_entries.len() > left_entries.len();
            let src = if move_from_right {
                &mut right_entries
            } else {
                &mut left_entries
            };
            // Pick the entry closest to the vertical axis (smallest |cos(angle)| <= 0.42).
            let candidate_pos = src
                .iter()
                .enumerate()
                .filter(|(_, e)| e.mid_angle.cos().abs() <= 0.42)
                .min_by(|(_, a), (_, b)| {
                    a.mid_angle.cos().abs().total_cmp(&b.mid_angle.cos().abs())
                })
                .map(|(idx, _)| idx);

            let Some(pos) = candidate_pos else {
                break;
            };
            let mut moved = src.remove(pos);
            moved.side = if move_from_right {
                PieCalloutSide::Left
            } else {
                PieCalloutSide::Right
            };
            let max_w = match moved.side {
                PieCalloutSide::Right => max_right_w,
                PieCalloutSide::Left => max_left_w,
            };
            moved.display_text = truncate_to_width(&moved.display_text, config.font_size_px, max_w);
            moved.width = estimate_text_width(&moved.display_text, config.font_size_px) + 4.0;
            if move_from_right {
                left_entries.push(moved);
            } else {
                right_entries.push(moved);
            }
        }
    }

    // Step 3: Exact vertical collision separation independently on each column.
    let y_min = config.bounds.y + 4.0;
    let y_max = (config.bounds.y + config.bounds.height - 4.0).max(y_min + 20.0);
    let scale_l =
        separate_column_vertically(&mut left_entries, y_min, y_max, config.min_vertical_gap_px);
    let scale_r =
        separate_column_vertically(&mut right_entries, y_min, y_max, config.min_vertical_gap_px);
    let min_scale = scale_l.min(scale_r);
    let eff_font_size = (config.font_size_px * min_scale).clamp(6.0, config.font_size_px);

    // Step 4: Construct exact 3-segment bent leader lines (rim -> elbow -> horizontal landing).
    let left_count = left_entries.len();
    let right_count = right_entries.len();
    let mut callouts = Vec::with_capacity(left_count + right_count);

    for entry in left_entries.into_iter().chain(right_entries) {
        let y_final = entry.resolved_y;
        let (elbow_x, landing_x, box_x) = match entry.side {
            PieCalloutSide::Right => {
                // Compute radial elbow X consistent with circle clearance and column landing.
                let dy = (y_final - config.cy).abs();
                let chord_x = if dy < r_elbow {
                    (r_elbow * r_elbow - dy * dy).sqrt()
                } else {
                    r_out * 0.35
                };
                let ex = (config.cx + chord_x.max(r_out * 0.45)).min(right_col_x - 4.0);
                let lx = right_col_x;
                let bx = (lx + config.text_gap_px)
                    .min(config.bounds.x + config.bounds.width - entry.width)
                    .max(lx + 1.0);
                (ex, lx, bx)
            }
            PieCalloutSide::Left => {
                let dy = (y_final - config.cy).abs();
                let chord_x = if dy < r_elbow {
                    (r_elbow * r_elbow - dy * dy).sqrt()
                } else {
                    r_out * 0.35
                };
                let ex = (config.cx - chord_x.max(r_out * 0.45)).max(left_col_x + 4.0);
                let lx = left_col_x;
                let bx = (lx - config.text_gap_px - entry.width).max(config.bounds.x + 1.0);
                (ex, lx, bx)
            }
        };

        let rect = LabelBox::new(
            box_x,
            y_final - entry.height * 0.5,
            entry.width,
            entry.height,
        );
        let rim_point = (entry.rim_x, entry.rim_y);
        let elbow_point = (elbow_x, y_final);
        let landing_point = (landing_x, y_final);

        let leader_line = LeaderLineGeometry {
            points: vec![rim_point, elbow_point, landing_point],
            color: entry.color.darken(0.15).with_alpha(210),
            stroke_width: config.leader_stroke_width,
        };

        callouts.push(PiePlacedCallout {
            slice_index: entry.slice_idx,
            side: entry.side,
            display_text: entry.display_text,
            rect,
            font_size_px: eff_font_size,
            color: entry.color,
            text_color: config.text_color,
            rim_point,
            elbow_point,
            landing_point,
            leader_line,
        });
    }

    // Restore original slice index ordering for deterministic iteration.
    callouts.sort_by_key(|c| c.slice_index);

    // Verify pairwise non-overlap across all callouts.
    let mut overlap_pair_count = 0usize;
    for i in 0..callouts.len() {
        for j in (i + 1)..callouts.len() {
            if callouts[i].rect.overlap_area(callouts[j].rect) > 1e-4 {
                overlap_pair_count += 1;
            }
        }
    }

    PieCalloutSolution {
        callouts,
        left_count,
        right_count,
        effective_font_size_px: eff_font_size,
        overlap_pair_count,
        zero_overlaps: overlap_pair_count == 0,
    }
}

// ============================================================================
// Paint IR v2 Emitters for Placed Labels & Pie Callouts
// ============================================================================

/// Emit Paint IR v2 commands for Cartesian [`PlacedLabel`]s (leader lines + crisp text runs).
pub fn emit_placed_labels_commands(
    labels: &[PlacedLabel],
    font_family: &str,
    out: &mut Vec<PaintCommand>,
) {
    for lbl in labels {
        if lbl.hidden || lbl.text.is_empty() {
            continue;
        }
        if let Some(leader) = &lbl.leader_line
            && leader.points.len() >= 2
        {
            emit_leader_polyline(leader, out);
        }
        let baseline_y = lbl.rect.y + lbl.rect.height * 0.78;
        let width_px = estimate_text_width(&lbl.text, lbl.font_size_px).max(1.0);
        out.push(PaintCommand::DrawText {
            x: lbl.rect.x + 2.0,
            y: baseline_y,
            text: lbl.text.clone(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: lbl.font_size_px.max(4.0),
            bold: lbl.bold,
            italic: false,
            color: lbl.color,
            width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }
}

/// Emit Paint IR v2 commands for Pie / Donut outside callouts (rim dots, bent leader lines, labels).
pub fn emit_pie_callouts_commands(
    solution: &PieCalloutSolution,
    font_family: &str,
    out: &mut Vec<PaintCommand>,
) {
    for callout in &solution.callouts {
        // Small circular anchor dot on slice rim.
        out.push(PaintCommand::DrawEllipse {
            cx: callout.rim_point.0,
            cy: callout.rim_point.1,
            rx: 1.8,
            ry: 1.8,
            fill: Some(PaintBrush::Solid(callout.color)),
            stroke: None,
        });

        emit_leader_polyline(&callout.leader_line, out);

        let baseline_y = callout.rect.y + callout.rect.height * 0.78;
        let width_px = estimate_text_width(&callout.display_text, callout.font_size_px).max(1.0);
        let text_x = match callout.side {
            PieCalloutSide::Right => callout.rect.x + 1.0,
            PieCalloutSide::Left => (callout.rect.right() - width_px - 1.0).max(callout.rect.x),
        };
        out.push(PaintCommand::DrawText {
            x: text_x,
            y: baseline_y,
            text: callout.display_text.clone(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: callout.font_size_px.max(4.0),
            bold: false,
            italic: false,
            color: callout.text_color,
            width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
    }
}

/// Emit a finite polyline path for a [`LeaderLineGeometry`].
fn emit_leader_polyline(leader: &LeaderLineGeometry, out: &mut Vec<PaintCommand>) {
    if leader.points.len() < 2 {
        return;
    }
    if leader.points.len() == 2 {
        let (x1, y1) = leader.points[0];
        let (x2, y2) = leader.points[1];
        if x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() {
            out.push(PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke: StrokeStyle {
                    width: leader.stroke_width.max(0.25),
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(leader.stroke_width.max(0.25))
                },
                color: leader.color,
                border_style: BorderLineStyle::Solid,
            });
        }
        return;
    }

    let mut path = VectorPath::with_capacity(leader.points.len());
    let mut started = false;
    for &(x, y) in &leader.points {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        if !started {
            path.move_to(x, y);
            started = true;
        } else {
            path.line_to(x, y);
        }
    }
    if path.len() >= 2 {
        out.push(PaintCommand::StrokePath {
            path,
            stroke: StrokeStyle {
                width: leader.stroke_width.max(0.25),
                cap: LineCap::Round,
                join: LineJoin::Round,
                ..StrokeStyle::solid(leader.stroke_width.max(0.25))
            },
            color: leader.color,
        });
    }
}

/// Helper computing slice mid-angles from positive slice values starting at `start_angle_deg`
/// (OOXML `0°` = 12 o'clock top, increasing clockwise).
pub fn pie_slices_from_values(
    labels: &[String],
    values: &[f64],
    palette: &[PaintColor],
    start_angle_deg: f64,
    explosions_px: &[f64],
) -> Vec<PieCalloutSlice> {
    let total: f64 = values
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v > 0.0)
        .sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let mut cursor = -FRAC_PI_2 + start_angle_deg.to_radians();
    let mut out = Vec::with_capacity(values.len());
    for (i, &val) in values.iter().enumerate() {
        let clean = if val.is_finite() && val > 0.0 {
            val
        } else {
            0.0
        };
        if clean <= 0.0 {
            continue;
        }
        let frac = clean / total;
        let sweep = frac * TAU;
        let mid = cursor + sweep * 0.5;
        cursor += sweep;
        let label = labels
            .get(i)
            .cloned()
            .unwrap_or_else(|| format!("Slice {}", i + 1));
        let color = if palette.is_empty() {
            PaintColor::rgb(68, 114, 196)
        } else {
            palette[i % palette.len()]
        };
        let explosion_px = explosions_px.get(i).copied().unwrap_or(0.0).max(0.0);
        out.push(PieCalloutSlice {
            index: i,
            label,
            value: clean,
            fraction: frac,
            mid_angle_rad: mid,
            color,
            explosion_px,
        });
    }
    out
}

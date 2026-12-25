//! A* Obstacle-Avoiding Orthogonal Connector Router over a Sparse Hanan Grid.
//!
//! Builds a compact sparse Hanan grid from obstacle bounding boxes, configurable clearance margins,
//! global escape corridors, and narrow-gap midpoint channels, then runs direction-aware A* search
//! with explicit penalties for 90° bends, crossings/overlaps with existing connectors, and soft
//! margin intrusions to route clean obstacle-free Manhattan polylines from source port to target port.

use crate::paint::{LayerNode, PaintColor, PaintCommand, SceneLayerTree, StrokeStyle, VectorPath};
use crate::renderer::shapes::smartart::{
    SmartArtTheme, connector_stroke_style, emit_arrowhead, wrap_into_scene,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Preferred exit or entry side for a shape connection port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PortSide {
    #[default]
    Auto,
    Top,
    Right,
    Bottom,
    Left,
}

impl PortSide {
    /// Outward unit direction `(dx, dy)` in screen coordinates (Y-down), or `None` for `Auto`.
    pub const fn outward_dir(self) -> Option<(f64, f64)> {
        match self {
            Self::Auto => None,
            Self::Top => Some((0.0, -1.0)),
            Self::Right => Some((1.0, 0.0)),
            Self::Bottom => Some((0.0, 1.0)),
            Self::Left => Some((-1.0, 0.0)),
        }
    }

    const fn dir_code(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Right => 1,
            Self::Left => 2,
            Self::Bottom => 3,
            Self::Top => 4,
        }
    }

    const fn opposite_dir_code(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Right => 2,
            Self::Left => 1,
            Self::Bottom => 4,
            Self::Top => 3,
        }
    }
}

/// Connection endpoint specification (coordinate, preferred port side, optional owning obstacle).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortSpec {
    pub point: (f64, f64),
    pub side: PortSide,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_obstacle: Option<usize>,
}

impl PortSpec {
    pub const fn free(point: (f64, f64)) -> Self {
        Self {
            point,
            side: PortSide::Auto,
            owner_obstacle: None,
        }
    }

    pub const fn directed(point: (f64, f64), side: PortSide) -> Self {
        Self {
            point,
            side,
            owner_obstacle: None,
        }
    }

    pub const fn on_obstacle(point: (f64, f64), side: PortSide, obstacle_index: usize) -> Self {
        Self {
            point,
            side,
            owner_obstacle: Some(obstacle_index),
        }
    }

    /// Convenience constructor placing a port at the center of the requested side of `rect`.
    pub fn on_rect_side(rect: RectPx, side: PortSide, obstacle_index: Option<usize>) -> Self {
        let point = match side {
            PortSide::Top => (rect.x + rect.width * 0.5, rect.y),
            PortSide::Right => (rect.x + rect.width, rect.y + rect.height * 0.5),
            PortSide::Bottom => (rect.x + rect.width * 0.5, rect.y + rect.height),
            PortSide::Left => (rect.x, rect.y + rect.height * 0.5),
            PortSide::Auto => (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
        };
        Self {
            point,
            side,
            owner_obstacle: obstacle_index,
        }
    }
}

/// Configuration for the A* obstacle-avoiding orthogonal connector router.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouterConfig {
    /// Preferred clearance margin around every obstacle bounding box in px.
    pub margin_px: f64,
    /// Cost penalty incurred per 90° orthogonal turn.
    pub bend_penalty: f64,
    /// Cost penalty incurred when crossing an existing routed connector segment.
    pub crossing_penalty: f64,
    /// Cost penalty incurred when collinearly overlapping an existing routed connector segment.
    pub overlap_penalty: f64,
    /// Minimum orthogonal stub leaving/entering a directed shape port.
    pub port_stub_px: f64,
    /// Maximum A* state expansions (deterministic DoS guard).
    pub max_expansions: usize,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            margin_px: 12.0,
            bend_penalty: 40.0,
            crossing_penalty: 120.0,
            overlap_penalty: 220.0,
            port_stub_px: 12.0,
            max_expansions: 60_000,
        }
    }
}

/// Sparse axis-aligned Hanan grid generated from obstacle margins, port anchors, and gap channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HananGrid {
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
}

impl HananGrid {
    pub fn width(&self) -> usize {
        self.xs.len()
    }

    pub fn height(&self) -> usize {
        self.ys.len()
    }
}

/// Routed orthogonal connector polyline and geometric quality metrics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutedConnector {
    pub points: Vec<(f64, f64)>,
    pub total_length: f64,
    pub bend_count: usize,
    pub crossing_count: usize,
    pub obstacle_free: bool,
}

#[derive(Debug, Clone, Copy)]
enum OrthoSeg {
    Horiz { y: f64, x0: f64, x1: f64 },
    Vert { x: f64, y0: f64, y1: f64 },
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct AStarEntry {
    f_bits: u64,
    g_bits: u64,
    state: usize,
}

impl Ord for AStarEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reversed for Rust's max-heap BinaryHeap -> deterministic min-heap on (f, g, state).
        other
            .f_bits
            .cmp(&self.f_bits)
            .then_with(|| other.g_bits.cmp(&self.g_bits))
            .then_with(|| other.state.cmp(&self.state))
    }
}

impl PartialOrd for AStarEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Test whether segment `a -> b` intersects the interior of `rect` inset by `eps`
/// (pass `eps = 0.0` for strict open interior, or small negative `eps` to also forbid boundary grazing).
pub fn segment_intersects_rect_interior(
    a: (f64, f64),
    b: (f64, f64),
    rect: RectPx,
    eps: f64,
) -> bool {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return false;
    }
    let rx0 = rect.x + eps;
    let rx1 = rect.x + rect.width - eps;
    let ry0 = rect.y + eps;
    let ry1 = rect.y + rect.height - eps;
    if rx1 <= rx0 || ry1 <= ry0 {
        return false;
    }

    let dx = b.0 - a.0;
    let dy = b.1 - a.1;

    // Fast exact axis-aligned paths.
    if dy.abs() <= 1e-9 {
        let y = 0.5 * (a.1 + b.1);
        let min_x = a.0.min(b.0);
        let max_x = a.0.max(b.0);
        return y > ry0 && y < ry1 && max_x > rx0 && min_x < rx1;
    }
    if dx.abs() <= 1e-9 {
        let x = 0.5 * (a.0 + b.0);
        let min_y = a.1.min(b.1);
        let max_y = a.1.max(b.1);
        return x > rx0 && x < rx1 && max_y > ry0 && min_y < ry1;
    }

    // General Liang-Barsky slab clip against open rectangle `(rx0, rx1) x (ry0, ry1)`.
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;
    let checks = [
        (-dx, a.0 - rx0),
        (dx, rx1 - a.0),
        (-dy, a.1 - ry0),
        (dy, ry1 - a.1),
    ];
    for (p, q) in checks {
        if p.abs() <= 1e-12 {
            if q <= 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r >= t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r <= t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 < t1
}

/// Return `true` if any segment of `points` enters the strict interior of any rectangle in `obstacles`.
pub fn polyline_intersects_any_obstacle(points: &[(f64, f64)], obstacles: &[RectPx]) -> bool {
    for seg in points.windows(2) {
        for &obs in obstacles {
            if segment_intersects_rect_interior(seg[0], seg[1], obs, 1e-5) {
                return true;
            }
        }
    }
    false
}

/// Infer an outward [`PortSide`] if `pt` lies on the perimeter of obstacle `rect`.
fn infer_side_on_rect(pt: (f64, f64), rect: RectPx, tol: f64) -> Option<PortSide> {
    let in_x = pt.0 >= rect.x - tol && pt.0 <= rect.x + rect.width + tol;
    let in_y = pt.1 >= rect.y - tol && pt.1 <= rect.y + rect.height + tol;
    if !in_x || !in_y {
        return None;
    }
    let dl = (pt.0 - rect.x).abs();
    let dr = (pt.0 - (rect.x + rect.width)).abs();
    let dt = (pt.1 - rect.y).abs();
    let db = (pt.1 - (rect.y + rect.height)).abs();
    let min_d = dl.min(dr).min(dt).min(db);
    if min_d > tol {
        return None;
    }
    if (min_d - dl).abs() <= 1e-9 {
        Some(PortSide::Left)
    } else if (min_d - dr).abs() <= 1e-9 {
        Some(PortSide::Right)
    } else if (min_d - dt).abs() <= 1e-9 {
        Some(PortSide::Top)
    } else {
        Some(PortSide::Bottom)
    }
}

/// Resolve effective `(anchor_point, effective_side, effective_owner)` for a port,
/// computing a safe outward stub point that never lands inside a neighboring obstacle.
fn resolve_port_anchor(
    port: PortSpec,
    obstacles: &[RectPx],
    stub_px: f64,
) -> ((f64, f64), PortSide, Option<usize>) {
    let mut side = port.side;
    let mut owner = port.owner_obstacle;

    if side == PortSide::Auto {
        if let Some(oi) = owner {
            if let Some(&rect) = obstacles.get(oi)
                && let Some(inferred) = infer_side_on_rect(port.point, rect, 1.0)
            {
                side = inferred;
            }
        } else {
            for (i, &rect) in obstacles.iter().enumerate() {
                if let Some(inferred) = infer_side_on_rect(port.point, rect, 1.0) {
                    side = inferred;
                    owner = Some(i);
                    break;
                }
            }
        }
    }

    let Some((dx, dy)) = side.outward_dir() else {
        return (port.point, PortSide::Auto, owner);
    };

    // Clamp stub length if another obstacle sits directly ahead along the outward ray.
    let mut max_clear = stub_px.max(2.0);
    for (i, &obs) in obstacles.iter().enumerate() {
        if owner == Some(i) {
            continue;
        }
        let dist = match side {
            PortSide::Right => {
                if port.point.1 > obs.y - 1e-4
                    && port.point.1 < obs.y + obs.height + 1e-4
                    && obs.x >= port.point.0 - 1e-4
                {
                    Some(obs.x - port.point.0)
                } else {
                    None
                }
            }
            PortSide::Left => {
                if port.point.1 > obs.y - 1e-4
                    && port.point.1 < obs.y + obs.height + 1e-4
                    && obs.x + obs.width <= port.point.0 + 1e-4
                {
                    Some(port.point.0 - (obs.x + obs.width))
                } else {
                    None
                }
            }
            PortSide::Bottom => {
                if port.point.0 > obs.x - 1e-4
                    && port.point.0 < obs.x + obs.width + 1e-4
                    && obs.y >= port.point.1 - 1e-4
                {
                    Some(obs.y - port.point.1)
                } else {
                    None
                }
            }
            PortSide::Top => {
                if port.point.0 > obs.x - 1e-4
                    && port.point.0 < obs.x + obs.width + 1e-4
                    && obs.y + obs.height <= port.point.1 + 1e-4
                {
                    Some(port.point.1 - (obs.y + obs.height))
                } else {
                    None
                }
            }
            PortSide::Auto => None,
        };
        if let Some(d) = dist
            && d > 1e-3
            && d < max_clear
        {
            max_clear = (d * 0.5).max(0.5);
        }
    }

    let anchor = (port.point.0 + dx * max_clear, port.point.1 + dy * max_clear);
    (anchor, side, owner)
}

/// Build a sparse Hanan grid from obstacle bounding boxes, clearance margins, port anchors,
/// midpoint channels between closely spaced obstacles, and outer escape rails.
pub fn build_hanan_grid(
    source_anchor: (f64, f64),
    target_anchor: (f64, f64),
    obstacles: &[RectPx],
    margin_px: f64,
    existing_routes: &[Vec<(f64, f64)>],
) -> HananGrid {
    let margin = margin_px.max(2.0);
    let mut xs = Vec::with_capacity(obstacles.len() * 4 + 12);
    let mut ys = Vec::with_capacity(obstacles.len() * 4 + 12);

    xs.push(source_anchor.0);
    xs.push(target_anchor.0);
    ys.push(source_anchor.1);
    ys.push(target_anchor.1);

    let mut min_x = source_anchor.0.min(target_anchor.0);
    let mut max_x = source_anchor.0.max(target_anchor.0);
    let mut min_y = source_anchor.1.min(target_anchor.1);
    let mut max_y = source_anchor.1.max(target_anchor.1);

    let mut x_rights = Vec::with_capacity(obstacles.len());
    let mut x_lefts = Vec::with_capacity(obstacles.len());
    let mut y_bottoms = Vec::with_capacity(obstacles.len());
    let mut y_tops = Vec::with_capacity(obstacles.len());

    for &r in obstacles {
        if !r.x.is_finite() || !r.y.is_finite() || r.width <= 0.0 || r.height <= 0.0 {
            continue;
        }
        let lx = r.x - margin;
        let rx = r.x + r.width + margin;
        let ty = r.y - margin;
        let by = r.y + r.height + margin;
        xs.push(lx);
        xs.push(rx);
        ys.push(ty);
        ys.push(by);

        x_lefts.push(r.x);
        x_rights.push(r.x + r.width);
        y_tops.push(r.y);
        y_bottoms.push(r.y + r.height);

        min_x = min_x.min(lx);
        max_x = max_x.max(rx);
        min_y = min_y.min(ty);
        max_y = max_y.max(by);
    }

    // Add outer escape rails so A* can always detour cleanly around any obstacle cluster.
    xs.push(min_x - margin);
    xs.push(max_x + margin);
    ys.push(min_y - margin);
    ys.push(max_y + margin);

    // Add midpoint channels between closely-spaced obstacles so gaps narrower than `2 * margin`
    // remain navigable without touching either raw obstacle box.
    x_lefts.sort_by(f64::total_cmp);
    x_rights.sort_by(f64::total_cmp);
    for &r_edge in &x_rights {
        if let Some(&l_edge) = x_lefts.iter().find(|&&l| l > r_edge + 1e-3) {
            let gap = l_edge - r_edge;
            if gap <= margin * 2.5 {
                xs.push(0.5 * (r_edge + l_edge));
            }
        }
    }

    y_tops.sort_by(f64::total_cmp);
    y_bottoms.sort_by(f64::total_cmp);
    for &b_edge in &y_bottoms {
        if let Some(&t_edge) = y_tops.iter().find(|&&t| t > b_edge + 1e-3) {
            let gap = t_edge - b_edge;
            if gap <= margin * 2.5 {
                ys.push(0.5 * (b_edge + t_edge));
            }
        }
    }

    // Add parallel offset rails beside existing connector tracks so batch-routed connectors
    // can sidestep overlaps without colliding.
    let track_step = (margin * 0.65).max(5.0);
    for route in existing_routes {
        for seg in route.windows(2) {
            let (a, b) = (seg[0], seg[1]);
            if (a.1 - b.1).abs() <= 1e-6 {
                ys.push(a.1 - track_step);
                ys.push(a.1 + track_step);
            } else if (a.0 - b.0).abs() <= 1e-6 {
                xs.push(a.0 - track_step);
                xs.push(a.0 + track_step);
            }
        }
    }

    dedup_sorted(&mut xs, 1e-7);
    dedup_sorted(&mut ys, 1e-7);

    for ax in [source_anchor.0, target_anchor.0] {
        let i = nearest_grid_index(&xs, ax);
        if i < xs.len() && (xs[i] - ax).abs() <= 1e-6 {
            xs[i] = ax;
        }
    }
    for ay in [source_anchor.1, target_anchor.1] {
        let i = nearest_grid_index(&ys, ay);
        if i < ys.len() && (ys[i] - ay).abs() <= 1e-6 {
            ys[i] = ay;
        }
    }

    HananGrid { xs, ys }
}

fn dedup_sorted(vals: &mut Vec<f64>, tol: f64) {
    vals.retain(|v| v.is_finite());
    vals.sort_by(f64::total_cmp);
    let mut write = 0usize;
    for read in 0..vals.len() {
        if write == 0 || (vals[read] - vals[write - 1]).abs() > tol {
            vals[write] = vals[read];
            write += 1;
        }
    }
    vals.truncate(write);
}

fn nearest_grid_index(coords: &[f64], target: f64) -> usize {
    match coords.binary_search_by(|v| v.total_cmp(&target)) {
        Ok(i) => i,
        Err(i) => {
            if i == 0 {
                0
            } else if i >= coords.len() {
                coords.len().saturating_sub(1)
            } else if (coords[i] - target).abs() < (target - coords[i - 1]).abs() {
                i
            } else {
                i - 1
            }
        }
    }
}

fn extract_ortho_segments(routes: &[Vec<(f64, f64)>]) -> Vec<OrthoSeg> {
    let mut out = Vec::new();
    for route in routes {
        for seg in route.windows(2) {
            let (a, b) = (seg[0], seg[1]);
            if (a.1 - b.1).abs() <= 1e-6 && (a.0 - b.0).abs() > 1e-6 {
                out.push(OrthoSeg::Horiz {
                    y: 0.5 * (a.1 + b.1),
                    x0: a.0.min(b.0),
                    x1: a.0.max(b.0),
                });
            } else if (a.0 - b.0).abs() <= 1e-6 && (a.1 - b.1).abs() > 1e-6 {
                out.push(OrthoSeg::Vert {
                    x: 0.5 * (a.0 + b.0),
                    y0: a.1.min(b.1),
                    y1: a.1.max(b.1),
                });
            }
        }
    }
    out
}

fn count_crossings_and_overlaps(
    a: (f64, f64),
    b: (f64, f64),
    existing: &[OrthoSeg],
) -> (usize, usize) {
    let mut crossings = 0usize;
    let mut overlaps = 0usize;
    let is_horiz = (a.1 - b.1).abs() <= 1e-6;
    if is_horiz {
        let y = 0.5 * (a.1 + b.1);
        let x0 = a.0.min(b.0);
        let x1 = a.0.max(b.0);
        for seg in existing {
            match *seg {
                OrthoSeg::Vert { x, y0, y1 } => {
                    if x > x0 + 1e-4 && x < x1 - 1e-4 && y > y0 + 1e-4 && y < y1 - 1e-4 {
                        crossings += 1;
                    }
                }
                OrthoSeg::Horiz {
                    y: ey,
                    x0: ex0,
                    x1: ex1,
                } => {
                    if (ey - y).abs() <= 1e-3 && x1.min(ex1) > x0.max(ex0) + 1e-4 {
                        overlaps += 1;
                    }
                }
            }
        }
    } else {
        let x = 0.5 * (a.0 + b.0);
        let y0 = a.1.min(b.1);
        let y1 = a.1.max(b.1);
        for seg in existing {
            match *seg {
                OrthoSeg::Horiz { y, x0, x1 } => {
                    if y > y0 + 1e-4 && y < y1 - 1e-4 && x > x0 + 1e-4 && x < x1 - 1e-4 {
                        crossings += 1;
                    }
                }
                OrthoSeg::Vert {
                    x: ex,
                    y0: ey0,
                    y1: ey1,
                } => {
                    if (ex - x).abs() <= 1e-3 && y1.min(ey1) > y0.max(ey0) + 1e-4 {
                        overlaps += 1;
                    }
                }
            }
        }
    }
    (crossings, overlaps)
}

fn edge_blocked_by_obstacles(a: (f64, f64), b: (f64, f64), obstacles: &[RectPx]) -> bool {
    for &obs in obstacles {
        // Negative `eps` slightly expands the obstacle so grid edges stay strictly outside
        // every obstacle box without boundary grazing.
        if segment_intersects_rect_interior(a, b, obs, -1e-4) {
            return true;
        }
    }
    false
}

fn edge_intrudes_soft_margin(
    a: (f64, f64),
    b: (f64, f64),
    obstacles: &[RectPx],
    soft_margin: f64,
) -> bool {
    if soft_margin <= 1e-3 {
        return false;
    }
    for &obs in obstacles {
        if segment_intersects_rect_interior(a, b, obs, -soft_margin) {
            return true;
        }
    }
    false
}

/// Remove redundant collinear vertices and zero-length segments from an orthogonal polyline.
fn simplify_orthogonal_polyline(raw: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut dedup: Vec<(f64, f64)> = Vec::with_capacity(raw.len());
    for &pt in raw {
        if dedup
            .last()
            .is_none_or(|&prev| (prev.0 - pt.0).abs() > 1e-6 || (prev.1 - pt.1).abs() > 1e-6)
        {
            dedup.push(pt);
        }
    }
    if dedup.len() <= 2 {
        return dedup;
    }
    let mut out = Vec::with_capacity(dedup.len());
    out.push(dedup[0]);
    for i in 1..(dedup.len() - 1) {
        let Some(&prev) = out.last() else {
            break;
        };
        let cur = dedup[i];
        let next = dedup[i + 1];
        let same_x = (prev.0 - cur.0).abs() <= 1e-6 && (cur.0 - next.0).abs() <= 1e-6;
        let same_y = (prev.1 - cur.1).abs() <= 1e-6 && (cur.1 - next.1).abs() <= 1e-6;
        if !same_x && !same_y {
            out.push(cur);
        }
    }
    out.push(dedup[dedup.len() - 1]);
    out
}

fn compute_route_metrics(
    points: &[(f64, f64)],
    obstacles: &[RectPx],
    existing: &[OrthoSeg],
) -> (f64, usize, usize, bool) {
    let mut total_length = 0.0;
    let mut crossings = 0usize;
    for seg in points.windows(2) {
        total_length += (seg[1].0 - seg[0].0).abs() + (seg[1].1 - seg[0].1).abs();
        let (c, _) = count_crossings_and_overlaps(seg[0], seg[1], existing);
        crossings += c;
    }
    let bend_count = points.len().saturating_sub(2);
    let obstacle_free = !polyline_intersects_any_obstacle(points, obstacles);
    (total_length, bend_count, crossings, obstacle_free)
}

/// Route an optimal obstacle-avoiding orthogonal Manhattan connector from `source` to `target`
/// using direction-aware A* over a sparse Hanan grid.
pub fn route_orthogonal_astar(
    source: PortSpec,
    target: PortSpec,
    obstacles: &[RectPx],
    existing_routes: &[Vec<(f64, f64)>],
    config: &RouterConfig,
) -> RoutedConnector {
    let dx0 = (target.point.0 - source.point.0).abs();
    let dy0 = (target.point.1 - source.point.1).abs();
    if dx0 <= 1e-6 && dy0 <= 1e-6 {
        return RoutedConnector {
            points: vec![source.point],
            total_length: 0.0,
            bend_count: 0,
            crossing_count: 0,
            obstacle_free: true,
        };
    }

    let existing_segs = extract_ortho_segments(existing_routes);
    let stub_px = config.port_stub_px.max(2.0);
    let (s_anchor, s_side, _s_owner) = resolve_port_anchor(source, obstacles, stub_px);
    let (t_anchor, t_side, _t_owner) = resolve_port_anchor(target, obstacles, stub_px);

    let grid = build_hanan_grid(
        s_anchor,
        t_anchor,
        obstacles,
        config.margin_px,
        existing_routes,
    );
    let nx = grid.width();
    let ny = grid.height();
    if nx == 0 || ny == 0 {
        let fallback = simplify_orthogonal_polyline(&[
            source.point,
            (target.point.0, source.point.1),
            target.point,
        ]);
        let (total_length, bend_count, crossing_count, obstacle_free) =
            compute_route_metrics(&fallback, obstacles, &existing_segs);
        return RoutedConnector {
            points: fallback,
            total_length,
            bend_count,
            crossing_count,
            obstacle_free,
        };
    }

    let sx = nearest_grid_index(&grid.xs, s_anchor.0);
    let sy = nearest_grid_index(&grid.ys, s_anchor.1);
    let tx = nearest_grid_index(&grid.xs, t_anchor.0);
    let ty = nearest_grid_index(&grid.ys, t_anchor.1);

    let total_states = nx * ny * 5;
    let encode = |ix: usize, iy: usize, dir: u8| -> usize { (iy * nx + ix) * 5 + (dir as usize) };

    let mut g_score = vec![f64::INFINITY; total_states];
    let mut parent = vec![usize::MAX; total_states];
    let mut closed = vec![false; total_states];
    let mut open: BinaryHeap<AStarEntry> = BinaryHeap::new();

    let init_dir = s_side.dir_code();
    let target_entry_dir = t_side.opposite_dir_code();
    let start_state = encode(sx, sy, init_dir);
    let tx_coord = grid.xs[tx];
    let ty_coord = grid.ys[ty];

    let h0 = (grid.xs[sx] - tx_coord).abs() + (grid.ys[sy] - ty_coord).abs();
    g_score[start_state] = 0.0;
    open.push(AStarEntry {
        f_bits: h0.to_bits(),
        g_bits: 0.0_f64.to_bits(),
        state: start_state,
    });

    let soft_margin = (config.margin_px * 0.65).max(0.0);
    let soft_penalty = config.margin_px.max(4.0) * 2.5;
    let mut goal_state: Option<usize> = None;
    let mut expansions = 0usize;

    while let Some(top) = open.pop() {
        let cur_state = top.state;
        if closed[cur_state] {
            continue;
        }
        closed[cur_state] = true;

        let dir = (cur_state % 5) as u8;
        let cell = cur_state / 5;
        let ix = cell % nx;
        let iy = cell / nx;

        if ix == tx && iy == ty {
            goal_state = Some(cur_state);
            break;
        }

        expansions += 1;
        if expansions >= config.max_expansions {
            break;
        }

        let cur_g = g_score[cur_state];
        let cur_pt = (grid.xs[ix], grid.ys[iy]);

        // 4-connected orthogonal grid neighbors: (nix, niy, ndir, opposite_dir)
        let mut neighbors = [(0usize, 0usize, 0u8, 0u8); 4];
        let mut ncount = 0usize;
        if ix + 1 < nx {
            neighbors[ncount] = (ix + 1, iy, 1, 2);
            ncount += 1;
        }
        if ix > 0 {
            neighbors[ncount] = (ix - 1, iy, 2, 1);
            ncount += 1;
        }
        if iy + 1 < ny {
            neighbors[ncount] = (ix, iy + 1, 3, 4);
            ncount += 1;
        }
        if iy > 0 {
            neighbors[ncount] = (ix, iy - 1, 4, 3);
            ncount += 1;
        }

        for &(nix, niy, ndir, opp_dir) in &neighbors[..ncount] {
            // Forbid immediate 180° U-turn reversals on the grid.
            if dir != 0 && dir == opp_dir {
                continue;
            }
            let next_pt = (grid.xs[nix], grid.ys[niy]);
            if edge_blocked_by_obstacles(cur_pt, next_pt, obstacles) {
                continue;
            }

            let seg_len = (next_pt.0 - cur_pt.0).abs() + (next_pt.1 - cur_pt.1).abs();
            let mut step_cost = seg_len;
            if dir != 0 && dir != ndir {
                step_cost += config.bend_penalty;
            }

            if !existing_segs.is_empty() {
                let (crosses, overlaps) =
                    count_crossings_and_overlaps(cur_pt, next_pt, &existing_segs);
                if crosses > 0 {
                    step_cost += (crosses as f64) * config.crossing_penalty;
                }
                if overlaps > 0 {
                    step_cost += (overlaps as f64) * config.overlap_penalty;
                }
            }

            if edge_intrudes_soft_margin(cur_pt, next_pt, obstacles, soft_margin) {
                step_cost += soft_penalty;
            }

            // Account for turn alignment when arriving at the target port anchor.
            if nix == tx && niy == ty && target_entry_dir != 0 && ndir != target_entry_dir {
                let opp_entry = match target_entry_dir {
                    1 => 2,
                    2 => 1,
                    3 => 4,
                    4 => 3,
                    _ => 0,
                };
                if ndir == opp_entry {
                    step_cost += config.bend_penalty * 2.0;
                } else {
                    step_cost += config.bend_penalty;
                }
            }

            let next_state = encode(nix, niy, ndir);
            if closed[next_state] {
                continue;
            }
            let cand_g = cur_g + step_cost;
            if cand_g < g_score[next_state] {
                g_score[next_state] = cand_g;
                parent[next_state] = cur_state;
                let h = (next_pt.0 - tx_coord).abs() + (next_pt.1 - ty_coord).abs();
                let f = cand_g + h;
                open.push(AStarEntry {
                    f_bits: f.to_bits(),
                    g_bits: cand_g.to_bits(),
                    state: next_state,
                });
            }
        }
    }

    let raw_points = if let Some(mut cur) = goal_state {
        let mut rev = Vec::new();
        while cur != usize::MAX {
            let cell = cur / 5;
            let ix = cell % nx;
            let iy = cell / nx;
            rev.push((grid.xs[ix], grid.ys[iy]));
            if cur == start_state {
                break;
            }
            cur = parent[cur];
        }
        rev.reverse();

        let mut full = Vec::with_capacity(rev.len() + 2);
        full.push(source.point);
        full.extend(rev);
        full.push(target.point);
        full
    } else {
        // Fallback orthogonal elbow when no unobstructed grid path exists (e.g., enclosed port).
        let mid = (t_anchor.0, s_anchor.1);
        vec![source.point, s_anchor, mid, t_anchor, target.point]
    };

    let points = simplify_orthogonal_polyline(&raw_points);
    let (total_length, bend_count, crossing_count, obstacle_free) =
        compute_route_metrics(&points, obstacles, &existing_segs);

    RoutedConnector {
        points,
        total_length,
        bend_count,
        crossing_count,
        obstacle_free,
    }
}

/// Sequentially route a batch of connectors, feeding each routed path into subsequent
/// A* searches so later connectors automatically minimize crossings and avoid shared tracks.
pub fn route_connectors_batch(
    requests: &[(PortSpec, PortSpec)],
    obstacles: &[RectPx],
    config: &RouterConfig,
) -> Vec<RoutedConnector> {
    let mut results = Vec::with_capacity(requests.len());
    let mut routed_polylines: Vec<Vec<(f64, f64)>> = Vec::with_capacity(requests.len());
    for &(src, dst) in requests {
        let routed = route_orthogonal_astar(src, dst, obstacles, &routed_polylines, config);
        routed_polylines.push(routed.points.clone());
        results.push(routed);
    }
    results
}

/// Emit Paint IR v2 vector commands for a single [`RoutedConnector`] with optional end arrowhead.
pub fn emit_routed_connector_commands(
    connector: &RoutedConnector,
    stroke_width: f64,
    color: PaintColor,
    with_end_arrow: bool,
) -> Vec<PaintCommand> {
    if connector.points.len() < 2 {
        return Vec::new();
    }
    let mut cmds = Vec::with_capacity(2);
    let mut pts = connector.points.clone();
    let tip = pts[pts.len() - 1];
    let prev = pts[pts.len() - 2];
    let dx = tip.0 - prev.0;
    let dy = tip.1 - prev.1;
    let seg_len = dx.hypot(dy);
    let arrow_len = (stroke_width * 4.2).clamp(6.5, 13.0);

    if with_end_arrow && seg_len > arrow_len * 0.9 {
        let trim = arrow_len * 0.72;
        let last = pts.len() - 1;
        pts[last] = (tip.0 - (dx / seg_len) * trim, tip.1 - (dy / seg_len) * trim);
    }

    let path = VectorPath::from_polygon(&pts, false);
    cmds.push(PaintCommand::StrokePath {
        path,
        stroke: connector_stroke_style(stroke_width),
        color,
    });

    if with_end_arrow && seg_len > 1e-6 {
        emit_arrowhead(tip, (dx, dy), arrow_len, arrow_len * 0.5, color, &mut cmds);
    }
    cmds
}

/// Emit obstacles + routed orthogonal connectors into a standalone Paint IR v2 [`SceneLayerTree`].
pub fn emit_routed_connectors_scene(
    obstacles: &[RectPx],
    connectors: &[RoutedConnector],
    bounds: RectPx,
    theme: &SmartArtTheme,
) -> SceneLayerTree {
    let mut obs_cmds = Vec::with_capacity(obstacles.len() * 2);
    let obs_border = StrokeStyle::solid(1.25);
    for (i, &r) in obstacles.iter().enumerate() {
        let fill = theme.color_for_index(i).lighten(0.75);
        let stroke = theme.color_for_index(i);
        let path = VectorPath::from_rounded_rect(r.x, r.y, r.width, r.height, 4.0, 4.0);
        obs_cmds.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: crate::paint::FillRule::NonZero,
            brush: crate::paint::PaintBrush::solid(fill),
        });
        obs_cmds.push(PaintCommand::StrokePath {
            path,
            stroke: obs_border.clone(),
            color: stroke,
        });
    }

    let mut conn_cmds = Vec::with_capacity(connectors.len() * 2);
    for conn in connectors {
        conn_cmds.extend(emit_routed_connector_commands(
            conn,
            theme.connector_width,
            theme.connector_color,
            true,
        ));
    }

    let page_w = (bounds.x + bounds.width).max(1.0);
    let page_h = (bounds.y + bounds.height).max(1.0);
    wrap_into_scene(
        page_w,
        page_h,
        "smartart-astar-connectors",
        vec![LayerNode::leaf(obs_cmds), LayerNode::leaf(conn_cmds)],
    )
}

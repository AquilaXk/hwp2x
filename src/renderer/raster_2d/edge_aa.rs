//! Pure-Rust analytical 256-level signed-area fractional coverage edge rasterizer
//! with Active Edge Table (AET), quadratic/cubic Bezier flattening, and stroke expansion.

use crate::paint::{FillRule, LineCap, LineJoin, PathVerb, StrokeStyle, Transform2D, VectorPath};
use crate::renderer::raster_2d::spans::{ScissorRect, SpanBuffer, SpanBufferBuilder};
use std::f64::consts::PI;

/// Default Bezier flattening chord tolerance in pixels (0.1 px ensures < 0.05% area error).
pub const DEFAULT_FLATNESS_TOLERANCE: f64 = 0.1;

/// Maximum recursive de Casteljau subdivision depth for Bezier curves.
const MAX_SUBDIV_DEPTH: usize = 16;

/// A single flattened polyline contour extracted from a [`VectorPath`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenedContour {
    pub points: Vec<(f64, f64)>,
    pub closed: bool,
}

/// Flatten a [`VectorPath`] (with optional affine transform) into polyline contours
/// with maximum chord error `<= tolerance`.
pub fn flatten_vector_path(
    path: &VectorPath,
    transform: Option<&Transform2D>,
    tolerance: f64,
) -> Vec<FlattenedContour> {
    let tol = if tolerance.is_finite() && tolerance > 1e-6 {
        tolerance
    } else {
        DEFAULT_FLATNESS_TOLERANCE
    };
    let tol_sq = tol * tol;

    let xform = |x: f64, y: f64| -> (f64, f64) {
        if let Some(m) = transform {
            m.transform_point(x, y)
        } else {
            (x, y)
        }
    };

    let mut contours: Vec<FlattenedContour> = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    let mut cur = (0.0, 0.0);
    let mut start = (0.0, 0.0);

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                if !current.is_empty() {
                    contours.push(FlattenedContour {
                        points: std::mem::take(&mut current),
                        closed: false,
                    });
                }
                cur = xform(x, y);
                start = cur;
                current.push(cur);
            }
            PathVerb::LineTo { x, y } => {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                if current.is_empty() {
                    current.push(cur);
                }
                cur = xform(x, y);
                current.push(cur);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                if !x1.is_finite() || !y1.is_finite() || !x.is_finite() || !y.is_finite() {
                    continue;
                }
                if current.is_empty() {
                    current.push(cur);
                }
                let p1 = xform(x1, y1);
                let p2 = xform(x, y);
                flatten_quad_adaptive(cur, p1, p2, tol_sq, 0, &mut current);
                cur = p2;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                if !x1.is_finite()
                    || !y1.is_finite()
                    || !x2.is_finite()
                    || !y2.is_finite()
                    || !x.is_finite()
                    || !y.is_finite()
                {
                    continue;
                }
                if current.is_empty() {
                    current.push(cur);
                }
                let p1 = xform(x1, y1);
                let p2 = xform(x2, y2);
                let p3 = xform(x, y);
                flatten_cubic_adaptive(cur, p1, p2, p3, tol_sq, 0, &mut current);
                cur = p3;
            }
            PathVerb::Close => {
                if !current.is_empty() {
                    contours.push(FlattenedContour {
                        points: std::mem::take(&mut current),
                        closed: true,
                    });
                }
                cur = start;
            }
        }
    }

    if !current.is_empty() {
        contours.push(FlattenedContour {
            points: current,
            closed: false,
        });
    }

    contours
}

fn flatten_quad_adaptive(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    tol_sq: f64,
    depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    // Exact maximum deviation of quadratic Bezier from chord occurs at t = 0.5:
    // dist = 0.5 * |0.5*(p0 + p2) - p1|.
    let dx = 0.5 * (p0.0 + p2.0) - p1.0;
    let dy = 0.5 * (p0.1 + p2.1) - p1.1;
    if depth >= MAX_SUBDIV_DEPTH || 0.25 * (dx * dx + dy * dy) <= tol_sq {
        out.push(p2);
        return;
    }
    let q0 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let q1 = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
    let mid = (0.5 * (q0.0 + q1.0), 0.5 * (q0.1 + q1.1));
    flatten_quad_adaptive(p0, q0, mid, tol_sq, depth + 1, out);
    flatten_quad_adaptive(mid, q1, p2, tol_sq, depth + 1, out);
}

fn flatten_cubic_adaptive(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    tol_sq: f64,
    depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    // Tight Hain/Wang cubic flatness bound: max deviation <= (3/4) * max(d(p1, line), d(p2, line)),
    // using perpendicular + endpoint projection distance so cusps/loops are never prematurely flattened.
    let ux = 3.0 * p1.0 - 2.0 * p0.0 - p3.0;
    let uy = 3.0 * p1.1 - 2.0 * p0.1 - p3.1;
    let vx = 3.0 * p2.0 - 2.0 * p3.0 - p0.0;
    let vy = 3.0 * p2.1 - 2.0 * p3.1 - p0.1;
    let err_sq = (ux * ux).max(vx * vx) + (uy * uy).max(vy * vy);
    if depth >= MAX_SUBDIV_DEPTH || err_sq <= 16.0 * tol_sq {
        out.push(p3);
        return;
    }
    let p01 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let p12 = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
    let p23 = (0.5 * (p2.0 + p3.0), 0.5 * (p2.1 + p3.1));
    let p012 = (0.5 * (p01.0 + p12.0), 0.5 * (p01.1 + p12.1));
    let p123 = (0.5 * (p12.0 + p23.0), 0.5 * (p12.1 + p23.1));
    let mid = (0.5 * (p012.0 + p123.0), 0.5 * (p012.1 + p123.1));
    flatten_cubic_adaptive(p0, p01, p012, mid, tol_sq, depth + 1, out);
    flatten_cubic_adaptive(mid, p123, p23, p3, tol_sq, depth + 1, out);
}

/// Monotonic non-horizontal edge entry stored in the Active Edge Table (AET).
#[derive(Debug, Clone, Copy)]
struct ActiveEdge {
    y0: f64,
    y1: f64,
    x0: f64,
    dx_dy: f64,
    /// Winding direction: `+1.0` for downward edges (`y_start < y_end`), `-1.0` for upward edges.
    dir: f64,
    first_y: u32,
}

/// Reusable analytical 256-level signed-area fractional coverage edge rasterizer.
///
/// Uses an Active Edge Table (AET) scanline sweep and exact signed trapezoid-area prefix-sum
/// integration to produce RLE-compressed [`SpanBuffer`] coverage masks with zero GPU dependencies.
#[derive(Debug, Clone)]
pub struct EdgeRasterizer {
    flatness_tolerance: f64,
    edges: Vec<ActiveEdge>,
    active: Vec<ActiveEdge>,
    delta: Vec<f64>,
}

impl Default for EdgeRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl EdgeRasterizer {
    pub fn new() -> Self {
        Self {
            flatness_tolerance: DEFAULT_FLATNESS_TOLERANCE,
            edges: Vec::new(),
            active: Vec::new(),
            delta: Vec::new(),
        }
    }

    pub fn with_tolerance(mut self, tolerance: f64) -> Self {
        if tolerance.is_finite() && tolerance > 1e-6 {
            self.flatness_tolerance = tolerance;
        }
        self
    }

    /// Rasterize a [`VectorPath`] into an RLE [`SpanBuffer`] over `[0, width) × [0, height)`.
    pub fn rasterize_path(
        &mut self,
        path: &VectorPath,
        width: u32,
        height: u32,
        fill_rule: FillRule,
        transform: Option<&Transform2D>,
        scissor: Option<ScissorRect>,
    ) -> SpanBuffer {
        if width == 0 || height == 0 || path.is_empty() {
            return SpanBuffer::empty(width, height);
        }
        let clip_rect = scissor
            .unwrap_or_else(|| ScissorRect::full(width, height))
            .intersect(&ScissorRect::full(width, height));
        if clip_rect.is_empty() {
            return SpanBuffer::empty(width, height);
        }

        let contours = flatten_vector_path(path, transform, self.flatness_tolerance);
        self.rasterize_contours(&contours, width, height, fill_rule, Some(clip_rect))
    }

    /// Rasterize pre-flattened contours (each contour is implicitly closed for fill coverage).
    pub fn rasterize_contours(
        &mut self,
        contours: &[FlattenedContour],
        width: u32,
        height: u32,
        fill_rule: FillRule,
        scissor: Option<ScissorRect>,
    ) -> SpanBuffer {
        if width == 0 || height == 0 || contours.is_empty() {
            return SpanBuffer::empty(width, height);
        }
        let clip_rect = scissor
            .unwrap_or_else(|| ScissorRect::full(width, height))
            .intersect(&ScissorRect::full(width, height));
        if clip_rect.is_empty() {
            return SpanBuffer::empty(width, height);
        }

        let y_min_f = f64::from(clip_rect.y);
        let y_max_f = f64::from(clip_rect.bottom());

        self.edges.clear();
        for contour in contours {
            let pts = &contour.points;
            if pts.len() < 2 {
                continue;
            }
            for win in pts.windows(2) {
                self.push_edge(win[0], win[1], y_min_f, y_max_f);
            }
            // Implicitly close every contour when filling (SVG/Canvas2D/Skia standard).
            if let (Some(&last), Some(&first)) = (pts.last(), pts.first()) {
                self.push_edge(last, first, y_min_f, y_max_f);
            }
        }

        if self.edges.is_empty() {
            return SpanBuffer::empty(width, height);
        }

        // Sort edges by their first active scanline for O(1) amortized AET insertion.
        self.edges.sort_by_key(|e| e.first_y);

        let w = width as usize;
        if self.delta.len() < w + 1 {
            self.delta.resize(w + 1, 0.0);
        }

        self.active.clear();
        let mut builder = SpanBufferBuilder::new(width, height);
        let mut edge_cursor = 0usize;
        let total_edges = self.edges.len();
        let y_end = clip_rect.bottom();
        let mut y = self.edges[0].first_y.max(clip_rect.y);

        while y < y_end {
            // Insert newly starting edges into the Active Edge Table.
            while edge_cursor < total_edges && self.edges[edge_cursor].first_y <= y {
                self.active.push(self.edges[edge_cursor]);
                edge_cursor += 1;
            }

            if self.active.is_empty() {
                if edge_cursor >= total_edges {
                    break;
                }
                y = self.edges[edge_cursor].first_y;
                continue;
            }

            let y_top_f = f64::from(y);
            let y_bot_f = f64::from(y + 1);
            let w_f = f64::from(width);

            let mut touched_min = usize::MAX;
            let mut touched_max = 0usize;

            for edge in &self.active {
                let ya = edge.y0.max(y_top_f);
                let yb = edge.y1.min(y_bot_f);
                let dy = yb - ya;
                if dy <= 1e-12 {
                    continue;
                }
                let signed_dy = edge.dir * dy;
                let xa = edge.x0 + (ya - edge.y0) * edge.dx_dy;
                let xb = edge.x0 + (yb - edge.y0) * edge.dx_dy;

                let (x_lo, x_hi) = if xa <= xb { (xa, xb) } else { (xb, xa) };
                let dx = x_hi - x_lo;

                if dx <= 1e-12 {
                    // Vertical or near-vertical edge inside this scanline.
                    if x_lo <= 0.0 {
                        self.delta[0] += signed_dy;
                        touched_min = 0;
                    } else if x_lo < w_f {
                        let px = x_lo.floor() as usize;
                        let r = (px as f64 + 1.0) - x_lo;
                        self.delta[px] += signed_dy * r;
                        self.delta[px + 1] += signed_dy * (1.0 - r);
                        touched_min = touched_min.min(px);
                        touched_max = touched_max.max(px + 1);
                    }
                } else {
                    // Portion strictly left of x = 0 contributes full sub-height at delta[0].
                    if x_lo < 0.0 {
                        let left_end = x_hi.min(0.0);
                        let frac = (left_end - x_lo) / dx;
                        self.delta[0] += signed_dy * frac;
                        touched_min = 0;
                    }
                    // Portion intersecting [0, width) split exactly along integer x grid lines.
                    let start_x = x_lo.max(0.0);
                    let end_x = x_hi.min(w_f);
                    if end_x > start_x {
                        let mut px = start_x.floor() as usize;
                        let last_px = ((end_x - 1e-12).floor() as usize).min(w - 1);
                        while px <= last_px {
                            let seg_x0 = start_x.max(px as f64);
                            let seg_x1 = end_x.min((px + 1) as f64);
                            let seg_dx = seg_x1 - seg_x0;
                            if seg_dx > 0.0 {
                                let sub_dy = signed_dy * (seg_dx / dx);
                                let mid_x = 0.5 * (seg_x0 + seg_x1);
                                let r = (px as f64 + 1.0) - mid_x;
                                self.delta[px] += sub_dy * r;
                                self.delta[px + 1] += sub_dy * (1.0 - r);
                                touched_min = touched_min.min(px);
                                touched_max = touched_max.max(px + 1);
                            }
                            px += 1;
                        }
                    }
                }
            }

            if touched_min != usize::MAX {
                builder.begin_row(y);
                let sweep_end = touched_max.min(w - 1);
                let mut acc = 0.0_f64;

                for (x, cell) in self
                    .delta
                    .iter_mut()
                    .enumerate()
                    .take(sweep_end + 1)
                    .skip(touched_min)
                {
                    acc += *cell;
                    *cell = 0.0;
                    let cov = winding_to_coverage(acc, fill_rule);
                    if cov > 0 {
                        builder.push_pixel(x as u32, cov);
                    }
                }
                if touched_max >= w {
                    self.delta[w] = 0.0;
                }
                // If non-zero winding continues past the last modified delta (e.g. edge clipped at x >= width),
                // emit the entire remaining scanline as a single RLE span.
                let next_x = sweep_end + 1;
                if next_x < w {
                    let tail_cov = winding_to_coverage(acc, fill_rule);
                    if tail_cov > 0 {
                        builder.push_span(next_x as u32, (w - next_x) as u32, tail_cov);
                    }
                }
                builder.end_row();
            }

            // Retire edges that end at or before `y + 1`.
            self.active.retain(|e| e.y1 > y_bot_f);
            y += 1;
        }

        builder.finish()
    }

    #[inline]
    fn push_edge(&mut self, a: (f64, f64), b: (f64, f64), y_min: f64, y_max: f64) {
        if !a.0.is_finite() || !a.1.is_finite() || !b.0.is_finite() || !b.1.is_finite() {
            return;
        }
        let dy_raw = b.1 - a.1;
        if dy_raw.abs() <= 1e-12 {
            return;
        }
        let (x0, y0, x1, y1, dir) = if a.1 < b.1 {
            (a.0, a.1, b.0, b.1, 1.0)
        } else {
            (b.0, b.1, a.0, a.1, -1.0)
        };
        if y1 <= y_min || y0 >= y_max {
            return;
        }
        let dx_dy = (x1 - x0) / (y1 - y0);
        let clamped_y0 = y0.max(y_min);
        let clamped_x0 = x0 + (clamped_y0 - y0) * dx_dy;
        let clamped_y1 = y1.min(y_max);
        if clamped_y1 <= clamped_y0 + 1e-12 {
            return;
        }
        let first_y = clamped_y0.floor().max(0.0) as u32;
        self.edges.push(ActiveEdge {
            y0: clamped_y0,
            y1: clamped_y1,
            x0: clamped_x0,
            dx_dy,
            dir,
            first_y,
        });
    }
}

/// Convert continuous signed winding area into 256-level 8-bit coverage for `fill_rule`.
#[inline(always)]
pub fn winding_to_coverage(winding: f64, fill_rule: FillRule) -> u8 {
    let w = winding.abs();
    let cov = match fill_rule {
        FillRule::NonZero => w.min(1.0),
        FillRule::EvenOdd => {
            let m = w.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
    };
    if cov <= 0.0 {
        0
    } else if cov >= 1.0 {
        255
    } else {
        (cov * 255.0 + 0.5) as u8
    }
}

/// Expand a stroked [`VectorPath`] with dashes, caps (`Butt`/`Round`/`Square`), and joins
/// (`Miter`/`Round`/`Bevel`) into a fillable closed [`VectorPath`] ready for analytical AA.
pub fn expand_stroke_to_path(
    path: &VectorPath,
    stroke: &StrokeStyle,
    tolerance: f64,
) -> VectorPath {
    let mut out = VectorPath::new();
    if path.is_empty() || !stroke.width.is_finite() || stroke.width <= 0.0 {
        return out;
    }

    let hw = stroke.width * 0.5;
    let contours = flatten_vector_path(path, None, tolerance);
    let stroked_contours = apply_dash_pattern(&contours, &stroke.dash_array, stroke.dash_offset);

    for contour in stroked_contours {
        expand_contour_stroke(&contour, hw, stroke, &mut out);
    }

    out
}

fn apply_dash_pattern(
    contours: &[FlattenedContour],
    dash_array: &[f64],
    dash_offset: f64,
) -> Vec<FlattenedContour> {
    if dash_array.is_empty() {
        return contours.to_vec();
    }
    let mut pattern: Vec<f64> = dash_array
        .iter()
        .copied()
        .map(|v| if v.is_finite() && v >= 0.0 { v } else { 0.0 })
        .collect();
    if !pattern.len().is_multiple_of(2) {
        let copy = pattern.clone();
        pattern.extend(copy);
    }
    let total_period: f64 = pattern.iter().sum();
    if total_period <= 1e-9 {
        return contours.to_vec();
    }

    let mut result = Vec::new();
    for contour in contours {
        if contour.points.len() < 2 {
            continue;
        }
        let mut pts = contour.points.clone();
        if contour.closed
            && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
            && ((first.0 - last.0).abs() > 1e-9 || (first.1 - last.1).abs() > 1e-9)
        {
            pts.push(first);
        }

        // Advance initial dash state by `dash_offset mod total_period`.
        let mut offset = if dash_offset.is_finite() {
            dash_offset.rem_euclid(total_period)
        } else {
            0.0
        };
        let mut pat_idx = 0usize;
        while offset >= pattern[pat_idx] && pattern[pat_idx] > 0.0 {
            offset -= pattern[pat_idx];
            pat_idx = (pat_idx + 1) % pattern.len();
        }
        let mut remaining = (pattern[pat_idx] - offset).max(0.0);
        let mut drawing = pat_idx.is_multiple_of(2);

        let mut active_dash: Vec<(f64, f64)> = Vec::new();
        if drawing {
            active_dash.push(pts[0]);
        }

        for win in pts.windows(2) {
            let mut p0 = win[0];
            let p1 = win[1];
            let mut seg_dx = p1.0 - p0.0;
            let mut seg_dy = p1.1 - p0.1;
            let mut seg_len = seg_dx.hypot(seg_dy);
            if seg_len <= 1e-12 {
                continue;
            }

            while seg_len > 1e-12 {
                if remaining <= 1e-12 {
                    if drawing && !active_dash.is_empty() {
                        result.push(FlattenedContour {
                            points: std::mem::take(&mut active_dash),
                            closed: false,
                        });
                    }
                    pat_idx = (pat_idx + 1) % pattern.len();
                    remaining = pattern[pat_idx];
                    drawing = pat_idx.is_multiple_of(2);
                    if drawing {
                        active_dash.push(p0);
                    }
                    // Guard against zero-length dash pairs.
                    if remaining <= 1e-12 && !drawing {
                        continue;
                    }
                }

                if seg_len <= remaining {
                    if drawing {
                        active_dash.push(p1);
                    }
                    remaining -= seg_len;
                    seg_len = 0.0;
                } else {
                    let t = remaining / seg_len;
                    let split = (p0.0 + seg_dx * t, p0.1 + seg_dy * t);
                    if drawing {
                        active_dash.push(split);
                        result.push(FlattenedContour {
                            points: std::mem::take(&mut active_dash),
                            closed: false,
                        });
                    }
                    p0 = split;
                    seg_dx = p1.0 - p0.0;
                    seg_dy = p1.1 - p0.1;
                    seg_len = seg_dx.hypot(seg_dy);

                    pat_idx = (pat_idx + 1) % pattern.len();
                    remaining = pattern[pat_idx];
                    drawing = pat_idx.is_multiple_of(2);
                    if drawing {
                        active_dash.push(p0);
                    }
                }
            }
        }

        if drawing && !active_dash.is_empty() {
            result.push(FlattenedContour {
                points: active_dash,
                closed: false,
            });
        }
    }

    result
}

fn expand_contour_stroke(
    contour: &FlattenedContour,
    hw: f64,
    stroke: &StrokeStyle,
    out: &mut VectorPath,
) {
    // Deduplicate adjacent coincident vertices.
    let mut pts: Vec<(f64, f64)> = Vec::with_capacity(contour.points.len());
    for &p in &contour.points {
        if let Some(&last) = pts.last()
            && (p.0 - last.0).hypot(p.1 - last.1) <= 1e-9
        {
            continue;
        }
        pts.push(p);
    }
    if contour.closed
        && pts.len() >= 2
        && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
        && (first.0 - last.0).hypot(first.1 - last.1) <= 1e-9
    {
        pts.pop();
    }

    if pts.is_empty() {
        return;
    }

    // Single-point degenerate stroke (e.g. CircleDot zero-length dash).
    if pts.len() == 1 {
        let (cx, cy) = pts[0];
        match stroke.cap {
            LineCap::Round => {
                let circle = VectorPath::from_ellipse(cx, cy, hw, hw);
                out.verbs.extend(circle.verbs);
            }
            LineCap::Square => {
                let sq = VectorPath::from_rect(cx - hw, cy - hw, hw * 2.0, hw * 2.0);
                out.verbs.extend(sq.verbs);
            }
            LineCap::Butt => {}
        }
        return;
    }

    let n = pts.len();
    let seg_count = if contour.closed { n } else { n - 1 };
    let mut tangents: Vec<(f64, f64)> = Vec::with_capacity(seg_count);
    let mut normals: Vec<(f64, f64)> = Vec::with_capacity(seg_count);

    for i in 0..seg_count {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = dx.hypot(dy).max(1e-12);
        let t = (dx / len, dy / len);
        tangents.push(t);
        normals.push((-t.1, t.0));
    }

    if contour.closed {
        // Positive-normal outer/inner loop (forward).
        let mut loop_pos: Vec<(f64, f64)> = Vec::with_capacity(n * 2);
        for (i, &pt) in pts.iter().enumerate().take(n) {
            let prev_seg = (i + n - 1) % n;
            let next_seg = i;
            emit_join(
                pt,
                tangents[prev_seg],
                tangents[next_seg],
                normals[prev_seg],
                normals[next_seg],
                1.0,
                hw,
                stroke.join,
                stroke.miter_limit,
                &mut loop_pos,
            );
        }
        push_closed_poly(&loop_pos, out);

        // Negative-normal opposite loop (reversed winding so interior hole cancels out under NonZero).
        let mut loop_neg: Vec<(f64, f64)> = Vec::with_capacity(n * 2);
        for i in (0..n).rev() {
            let prev_seg = (i + n - 1) % n;
            let next_seg = i;
            let mut corner_pts = Vec::with_capacity(8);
            emit_join(
                pts[i],
                tangents[prev_seg],
                tangents[next_seg],
                normals[prev_seg],
                normals[next_seg],
                -1.0,
                hw,
                stroke.join,
                stroke.miter_limit,
                &mut corner_pts,
            );
            corner_pts.reverse();
            loop_neg.extend(corner_pts);
        }
        push_closed_poly(&loop_neg, out);
    } else {
        let mut poly: Vec<(f64, f64)> = Vec::with_capacity(n * 4);
        // Forward along +normal side.
        poly.push((pts[0].0 + normals[0].0 * hw, pts[0].1 + normals[0].1 * hw));
        for i in 1..(n - 1) {
            emit_join(
                pts[i],
                tangents[i - 1],
                tangents[i],
                normals[i - 1],
                normals[i],
                1.0,
                hw,
                stroke.join,
                stroke.miter_limit,
                &mut poly,
            );
        }
        let last_seg = n - 2;
        poly.push((
            pts[n - 1].0 + normals[last_seg].0 * hw,
            pts[n - 1].1 + normals[last_seg].1 * hw,
        ));

        // End cap at pts[n - 1].
        emit_cap(
            pts[n - 1],
            tangents[last_seg],
            normals[last_seg],
            hw,
            stroke.cap,
            &mut poly,
        );

        // Backward along -normal side.
        for i in (1..(n - 1)).rev() {
            let mut corner_pts = Vec::with_capacity(8);
            emit_join(
                pts[i],
                tangents[i - 1],
                tangents[i],
                normals[i - 1],
                normals[i],
                -1.0,
                hw,
                stroke.join,
                stroke.miter_limit,
                &mut corner_pts,
            );
            corner_pts.reverse();
            poly.extend(corner_pts);
        }
        poly.push((pts[0].0 - normals[0].0 * hw, pts[0].1 - normals[0].1 * hw));

        // Start cap at pts[0] (pointing backward along -tangents[0], normal -normals[0]).
        emit_cap(
            pts[0],
            (-tangents[0].0, -tangents[0].1),
            (-normals[0].0, -normals[0].1),
            hw,
            stroke.cap,
            &mut poly,
        );

        push_closed_poly(&poly, out);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_join(
    p: (f64, f64),
    t0: (f64, f64),
    t1: (f64, f64),
    n0: (f64, f64),
    n1: (f64, f64),
    sign: f64,
    hw: f64,
    join: LineJoin,
    miter_limit: f64,
    out: &mut Vec<(f64, f64)>,
) {
    let m0 = (n0.0 * sign, n0.1 * sign);
    let m1 = (n1.0 * sign, n1.1 * sign);
    let p0 = (p.0 + m0.0 * hw, p.1 + m0.1 * hw);
    let p1 = (p.0 + m1.0 * hw, p.1 + m1.1 * hw);

    let cross = t0.0 * t1.1 - t0.1 * t1.0;
    let is_outer = sign * cross < -1e-9;

    if !is_outer {
        // Inner bend: connect via center vertex `p` to avoid miter spikes on sharp folds.
        out.push(p0);
        out.push(p);
        out.push(p1);
        return;
    }

    match join {
        LineJoin::Bevel => {
            out.push(p0);
            out.push(p1);
        }
        LineJoin::Miter => {
            let dot = (m0.0 * m1.0 + m0.1 * m1.1).clamp(-1.0, 1.0);
            let denom = 1.0 + dot;
            if denom > 1e-9 {
                let ratio_sq = 2.0 / denom;
                let lim = miter_limit.max(1.0);
                if ratio_sq <= lim * lim {
                    let scale = hw / denom;
                    out.push((p.0 + (m0.0 + m1.0) * scale, p.1 + (m0.1 + m1.1) * scale));
                    return;
                }
            }
            // Exceeded miter limit -> bevel fallback.
            out.push(p0);
            out.push(p1);
        }
        LineJoin::Round => {
            out.push(p0);
            let a0 = m0.1.atan2(m0.0);
            let a1 = m1.1.atan2(m1.0);
            let mut delta = a1 - a0;
            // Outer join sweeps in the same rotational direction as `sign * cross < 0`.
            if sign > 0.0 {
                while delta > 0.0 {
                    delta -= 2.0 * PI;
                }
            } else {
                while delta < 0.0 {
                    delta += 2.0 * PI;
                }
            }
            let steps = ((delta.abs() / (PI / 12.0)).ceil() as usize).clamp(1, 24);
            for s in 1..steps {
                let ang = a0 + delta * (s as f64 / steps as f64);
                let (sin_a, cos_a) = ang.sin_cos();
                out.push((p.0 + cos_a * hw, p.1 + sin_a * hw));
            }
            out.push(p1);
        }
    }
}

fn emit_cap(
    p: (f64, f64),
    tangent: (f64, f64),
    normal: (f64, f64),
    hw: f64,
    cap: LineCap,
    out: &mut Vec<(f64, f64)>,
) {
    match cap {
        LineCap::Butt => {
            out.push((p.0 - normal.0 * hw, p.1 - normal.1 * hw));
        }
        LineCap::Square => {
            let ext_x = p.0 + tangent.0 * hw;
            let ext_y = p.1 + tangent.1 * hw;
            out.push((ext_x + normal.0 * hw, ext_y + normal.1 * hw));
            out.push((ext_x - normal.0 * hw, ext_y - normal.1 * hw));
            out.push((p.0 - normal.0 * hw, p.1 - normal.1 * hw));
        }
        LineCap::Round => {
            let steps = ((hw * 1.5).ceil() as usize).clamp(8, 32);
            // Sweep semicircle from `+normal` through `+tangent` to `-normal`.
            for s in 1..=steps {
                let theta = PI * (s as f64 / steps as f64);
                let (sin_t, cos_t) = theta.sin_cos();
                let dx = normal.0 * cos_t + tangent.0 * sin_t;
                let dy = normal.1 * cos_t + tangent.1 * sin_t;
                out.push((p.0 + dx * hw, p.1 + dy * hw));
            }
        }
    }
}

fn push_closed_poly(pts: &[(f64, f64)], out: &mut VectorPath) {
    if pts.len() < 3 {
        return;
    }
    out.move_to(pts[0].0, pts[0].1);
    for &(x, y) in &pts[1..] {
        out.line_to(x, y);
    }
    out.close();
}

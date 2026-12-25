//! Tight & Through Contour Polygon Extractor (Campaign 2, §2.2.7).
//!
//! Extracts deterministic wrap-contour polygons for `FloatWrapMode::Tight` and
//! `FloatWrapMode::Through` from:
//! - Vector [`RichShapeObject`]s (`Rect` + rounded corners + rotated quads, `Ellipse`,
//!   `Arc` (`Pie`/`Chord`/`Normal`), `Polygon`, `Curve` via adaptive de Casteljau Bezier
//!   subdivision, `Container` groups via Andrew's Monotone Chain hull, `TextArt`).
//! - Transparent RGBA / PNG raster images via max-pool downsampling (`<= 128 × 128`),
//!   binary alpha thresholding (`alpha > 16`), 1-cell-padded **Marching Squares** contour
//!   tracing, **Ramer-Douglas-Peucker** simplification (`<= 64` vertices), and outward
//!   `out_margin` polygon inflation.

use crate::model::shapes::{
    ArcShape, ArcType, ContainerShape, CurveSegmentType, CurveShape, DrawingGeometry, EllipseShape,
    PolygonShape, RectShape, RichShapeObject,
};
use crate::renderer::float_placement::anchor::{
    ContourPolygon, FloatMargins, FloatWrapMode, GEOM_EPS, hwp_unit_to_px,
};
use crate::units::{HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f64::consts::PI;

/// Alpha threshold separating transparent background from opaque foreground (`alpha > 16`).
pub const ALPHA_THRESHOLD: u8 = 16;

/// Maximum analysis grid dimension per axis for raster contour extraction (`128 × 128`).
pub const MAX_ANALYSIS_DIM: usize = 128;

/// Minimum interior transparent hole width (in display px) retained for `Through` text wrapping.
pub const MIN_THROUGH_LANE_PX: f64 = 16.0;

/// Default Ramer-Douglas-Peucker simplification tolerance in display pixels.
pub const DEFAULT_RDP_EPSILON_PX: f64 = 1.5;

/// Maximum retained vertices per simplified contour ring.
pub const MAX_CONTOUR_VERTICES: usize = 64;

/// Maximum de Casteljau subdivision recursion depth per Bezier curve segment.
const MAX_BEZIER_SUBDIV_DEPTH: usize = 16;

/// Bezier flatness tolerance in pixels for curve flattening.
const BEZIER_FLATNESS_EPS_PX: f64 = 0.5;

/// Number of angular samples for `Ellipse` and `Arc` contour approximation.
const ELLIPSE_SAMPLES: usize = 32;

/// Number of circular arc segments per rounded rectangle corner (`4 × 5 = 20` vertices).
const ROUNDED_CORNER_SEGMENTS: usize = 4;

/// Error returned when decoding a PNG byte buffer for contour extraction fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContourExtractError {
    pub message: String,
}

impl std::fmt::Display for ContourExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "contour extraction failed: {}", self.message)
    }
}

impl std::error::Error for ContourExtractError {}

/// Result of raster image contour extraction (`extract_rgba_contour` / `extract_png_contour`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ImageContourResult {
    /// Image has no transparent pixels (`all alpha == 255`): fast-path directly to `Square` bounds.
    OpaqueFastPath,
    /// Image is completely transparent (`all alpha <= ALPHA_THRESHOLD`): empty/no polygon exclusion.
    FullyTransparent,
    /// Extracted outer silhouette polygon (plus optional interior hole rings for `Through`).
    Polygon(ContourPolygon),
}

impl ImageContourResult {
    /// Unwrap the extracted [`ContourPolygon`], returning `None` for fast-path or transparent images.
    pub fn into_polygon(self) -> Option<ContourPolygon> {
        match self {
            Self::Polygon(p) => Some(p),
            Self::OpaqueFastPath | Self::FullyTransparent => None,
        }
    }
}

/// Compute signed area of a closed polygon ring (`2 * area = sum(x_i * y_{i+1} - x_{i+1} * y_i)`).
///
/// In screen coordinates (X right, Y down), clockwise rings have `area > 0` and
/// counter-clockwise rings have `area < 0`.
pub fn polygon_signed_area(ring: &[(f64, f64)]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (x0, y0) = ring[i];
        let (x1, y1) = ring[(i + 1) % n];
        sum += x0 * y1 - x1 * y0;
    }
    0.5 * sum
}

/// Extract an object-local [`ContourPolygon`] from a vector [`RichShapeObject`].
///
/// Returned coordinates are in object-local pixels (`[0..width_px, 0..height_px]`, ready to be
/// placed into [`crate::renderer::float_placement::FloatPlacementRequest::local_contour`]).
pub fn extract_shape_contour(
    shape: &RichShapeObject,
    width_px: f64,
    height_px: f64,
    wrap_mode: FloatWrapMode,
) -> Option<ContourPolygon> {
    let w = width_px.max(0.0);
    let h = height_px.max(0.0);
    if w <= GEOM_EPS || h <= GEOM_EPS {
        return None;
    }

    let mut contour = match &shape.geometry {
        DrawingGeometry::Rect(rect) => extract_rect_contour(rect, w, h),
        DrawingGeometry::Ellipse(ell) => extract_ellipse_contour(ell, w, h),
        DrawingGeometry::Arc(arc) => extract_arc_contour(arc, w, h),
        DrawingGeometry::Polygon(poly) => extract_polygon_contour(poly, shape, w, h),
        DrawingGeometry::Curve(curve) => extract_curve_contour(curve, shape, w, h),
        DrawingGeometry::Container(group) => {
            extract_container_contour(group, shape, w, h, wrap_mode)
        }
        DrawingGeometry::TextArt(ta) => {
            if ta.outline_points.len() >= 3 {
                let pts = scale_hwp_points(&ta.outline_points, shape, w, h);
                ContourPolygon::new(pts)
            } else {
                ContourPolygon::from_rect(RectPx {
                    x: 0.0,
                    y: 0.0,
                    width: w,
                    height: h,
                })
            }
        }
        DrawingGeometry::Line(line) => {
            let p0 = (
                hwp_unit_to_px(HwpUnit::new(line.start.0)),
                hwp_unit_to_px(HwpUnit::new(line.start.1)),
            );
            let p1 = (
                hwp_unit_to_px(HwpUnit::new(line.end.0)),
                hwp_unit_to_px(HwpUnit::new(line.end.1)),
            );
            let half_w = (hwp_unit_to_px(shape.component.border_line.width) * 0.5).max(1.0);
            thickened_segment_polygon(p0, p1, half_w)
        }
        _ => ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        }),
    };

    if !contour.is_valid() {
        return None;
    }

    // Apply shape flip and rotation transforms around the local center (w/2, h/2).
    let flip_h = shape.common.flip_h ^ shape.component.is_effectively_flipped_h();
    let flip_v = shape.common.flip_v ^ shape.component.is_effectively_flipped_v();
    let rot_deg = if shape.common.rotation_deg.abs() > GEOM_EPS {
        shape.common.rotation_deg
    } else {
        f64::from(shape.component.rotation_angle)
    };

    if flip_h || flip_v || rot_deg.abs() > GEOM_EPS {
        apply_local_transform(&mut contour, w, h, flip_h, flip_v, rot_deg);
    }

    // Ensure clockwise screen-space outer winding for consistent downstream inflation.
    if polygon_signed_area(&contour.outer) < 0.0 {
        contour.outer.reverse();
    }
    if wrap_mode == FloatWrapMode::Tight {
        contour.holes.clear();
    }
    Some(contour)
}

/// Extract a vector shape contour and inflate it outward by `out_margin`.
pub fn extract_shape_contour_with_margin(
    shape: &RichShapeObject,
    width_px: f64,
    height_px: f64,
    wrap_mode: FloatWrapMode,
    out_margin: FloatMargins,
) -> Option<ContourPolygon> {
    let base = extract_shape_contour(shape, width_px, height_px, wrap_mode)?;
    Some(inflate_contour_polygon(&base, out_margin))
}

fn extract_rect_contour(rect: &RectShape, w: f64, h: f64) -> ContourPolygon {
    // If explicit non-zero rotated/sheared quad corners are provided, preserve them directly.
    let has_corners = rect.corners.iter().any(|&(x, y)| x != 0 || y != 0);
    if rect.corner_radius_ratio == 0 && has_corners {
        let raw: Vec<(f64, f64)> = rect
            .corners
            .iter()
            .map(|&(x, y)| {
                (
                    hwp_unit_to_px(HwpUnit::new(x)),
                    hwp_unit_to_px(HwpUnit::new(y)),
                )
            })
            .collect();
        let (min_x, min_y, max_x, max_y) = points_bounds(&raw);
        let bw = max_x - min_x;
        let bh = max_y - min_y;
        if bw > GEOM_EPS && bh > GEOM_EPS {
            let sx = w / bw;
            let sy = h / bh;
            let mapped = raw
                .into_iter()
                .map(|(x, y)| ((x - min_x) * sx, (y - min_y) * sy))
                .collect();
            return ContourPolygon::new(mapped);
        }
    }

    if rect.corner_radius_ratio == 0 {
        return ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        });
    }

    // Rounded rectangle: 4-segment circular corner arcs (5 points per corner = 20 vertices total).
    let ratio = f64::from(rect.corner_radius_ratio.min(50)) / 100.0;
    let r = (w.min(h) * ratio).min(w * 0.5).min(h * 0.5);
    if r <= GEOM_EPS {
        return ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        });
    }

    // Clockwise corner arcs in Y-down screen coordinates:
    // Top-Right: center (w - r, r), angle -PI/2 -> 0
    // Bottom-Right: center (w - r, h - r), angle 0 -> PI/2
    // Bottom-Left: center (r, h - r), angle PI/2 -> PI
    // Top-Left: center (r, r), angle PI -> 3*PI/2
    let corners = [
        (w - r, r, -0.5 * PI, 0.0),
        (w - r, h - r, 0.0, 0.5 * PI),
        (r, h - r, 0.5 * PI, PI),
        (r, r, PI, 1.5 * PI),
    ];
    let mut ring = Vec::with_capacity(4 * (ROUNDED_CORNER_SEGMENTS + 1));
    for (cx, cy, a0, a1) in corners {
        for s in 0..=ROUNDED_CORNER_SEGMENTS {
            let t = (s as f64) / (ROUNDED_CORNER_SEGMENTS as f64);
            let ang = a0 + (a1 - a0) * t;
            ring.push((cx + r * ang.cos(), cy + r * ang.sin()));
        }
    }
    ContourPolygon::new(ring)
}

fn extract_ellipse_contour(ell: &EllipseShape, w: f64, h: f64) -> ContourPolygon {
    let cx = w * 0.5;
    let cy = h * 0.5;
    let rx = w * 0.5;
    let ry = h * 0.5;

    if ell.has_arc && (ell.start1 != ell.end1) {
        let a0 = angle_from_ellipse_point(ell.center, ell.start1);
        let a1 = angle_from_ellipse_point(ell.center, ell.end1);
        return sample_arc_polygon(cx, cy, rx, ry, a0, a1, ell.arc_type);
    }

    let mut ring = Vec::with_capacity(ELLIPSE_SAMPLES);
    for i in 0..ELLIPSE_SAMPLES {
        let ang = (2.0 * PI * (i as f64)) / (ELLIPSE_SAMPLES as f64);
        ring.push((cx + rx * ang.cos(), cy + ry * ang.sin()));
    }
    ContourPolygon::new(ring)
}

fn extract_arc_contour(arc: &ArcShape, w: f64, h: f64) -> ContourPolygon {
    let cx = w * 0.5;
    let cy = h * 0.5;
    let rx = w * 0.5;
    let ry = h * 0.5;
    let a0 = angle_from_ellipse_point(arc.center, arc.start);
    let a1 = angle_from_ellipse_point(arc.center, arc.end);
    sample_arc_polygon(cx, cy, rx, ry, a0, a1, arc.arc_type)
}

fn angle_from_ellipse_point(center: (i32, i32), pt: (i32, i32)) -> f64 {
    let dx = f64::from(pt.0 - center.0);
    let dy = f64::from(pt.1 - center.1);
    dy.atan2(dx)
}

fn sample_arc_polygon(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_rad: f64,
    end_rad: f64,
    arc_type: ArcType,
) -> ContourPolygon {
    let mut sweep = end_rad - start_rad;
    while sweep <= 0.0 {
        sweep += 2.0 * PI;
    }
    let steps = ((sweep / (2.0 * PI)) * (ELLIPSE_SAMPLES as f64))
        .ceil()
        .clamp(4.0, ELLIPSE_SAMPLES as f64) as usize;
    let mut ring = Vec::with_capacity(steps + 2);
    if arc_type == ArcType::Pie {
        ring.push((cx, cy));
    }
    for i in 0..=steps {
        let t = (i as f64) / (steps as f64);
        let ang = start_rad + sweep * t;
        ring.push((cx + rx * ang.cos(), cy + ry * ang.sin()));
    }
    ContourPolygon::new(ring)
}

fn extract_polygon_contour(
    poly: &PolygonShape,
    shape: &RichShapeObject,
    w: f64,
    h: f64,
) -> ContourPolygon {
    if poly.points.len() < 3 {
        return ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        });
    }
    let pts = scale_hwp_points(&poly.points, shape, w, h);
    ContourPolygon::new(pts)
}

fn extract_curve_contour(
    curve: &CurveShape,
    shape: &RichShapeObject,
    w: f64,
    h: f64,
) -> ContourPolygon {
    if curve.points.len() < 2 {
        return ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        });
    }
    let scaled = scale_hwp_points(&curve.points, shape, w, h);
    let mut ring = Vec::with_capacity(scaled.len() * 4);
    ring.push(scaled[0]);

    let mut i = 0usize;
    let mut seg_idx = 0usize;
    while i + 1 < scaled.len() {
        let seg_type = curve
            .segment_types
            .get(seg_idx)
            .copied()
            .unwrap_or(CurveSegmentType::Line);
        if seg_type == CurveSegmentType::Curve && i + 3 < scaled.len() {
            flatten_cubic_bezier(
                scaled[i],
                scaled[i + 1],
                scaled[i + 2],
                scaled[i + 3],
                BEZIER_FLATNESS_EPS_PX,
                MAX_BEZIER_SUBDIV_DEPTH,
                &mut ring,
            );
            i += 3;
        } else {
            ring.push(scaled[i + 1]);
            i += 1;
        }
        seg_idx += 1;
    }

    // Deduplicate consecutive coincident points.
    ring.dedup_by(|a, b| (a.0 - b.0).abs() <= GEOM_EPS && (a.1 - b.1).abs() <= GEOM_EPS);
    if ring.len() >= 2
        && let (Some(first), Some(last)) = (ring.first(), ring.last())
        && (first.0 - last.0).abs() <= GEOM_EPS
        && (first.1 - last.1).abs() <= GEOM_EPS
    {
        ring.pop();
    }

    if ring.len() < 3 {
        return ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        });
    }
    ContourPolygon::new(ring)
}

/// Adaptive de Casteljau cubic Bezier curve flattening (excludes `p0`, appends through `p3`).
fn flatten_cubic_bezier(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    flatness_eps: f64,
    remaining_depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    let d1 = point_to_segment_distance(p1, p0, p3);
    let d2 = point_to_segment_distance(p2, p0, p3);
    if remaining_depth == 0 || d1.max(d2) <= flatness_eps {
        out.push(p3);
        return;
    }
    let m01 = midpoint(p0, p1);
    let m12 = midpoint(p1, p2);
    let m23 = midpoint(p2, p3);
    let m012 = midpoint(m01, m12);
    let m123 = midpoint(m12, m23);
    let mid = midpoint(m012, m123);

    flatten_cubic_bezier(p0, m01, m012, mid, flatness_eps, remaining_depth - 1, out);
    flatten_cubic_bezier(mid, m123, m23, p3, flatness_eps, remaining_depth - 1, out);
}

#[inline]
fn midpoint(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5)
}

fn extract_container_contour(
    group: &ContainerShape,
    parent: &RichShapeObject,
    w: f64,
    h: f64,
    wrap_mode: FloatWrapMode,
) -> ContourPolygon {
    let orig_w = hwp_unit_to_px(parent.component.original_width);
    let orig_h = hwp_unit_to_px(parent.component.original_height);
    let sx = if orig_w > GEOM_EPS { w / orig_w } else { 1.0 };
    let sy = if orig_h > GEOM_EPS { h / orig_h } else { 1.0 };

    let mut all_points = Vec::new();
    for child in &group.children {
        let (cw_u, ch_u) = child.component.effective_size();
        let cw = if cw_u.raw() > 0 {
            hwp_unit_to_px(cw_u) * sx
        } else {
            hwp_unit_to_px(child.common.width) * sx
        };
        let ch = if ch_u.raw() > 0 {
            hwp_unit_to_px(ch_u) * sy
        } else {
            hwp_unit_to_px(child.common.height) * sy
        };
        let ox = hwp_unit_to_px(child.component.offset_x) * sx;
        let oy = hwp_unit_to_px(child.component.offset_y) * sy;
        if let Some(child_contour) = extract_shape_contour(child, cw, ch, wrap_mode) {
            for (px, py) in child_contour.outer {
                all_points.push((px + ox, py + oy));
            }
        }
    }

    if all_points.len() < 3 {
        return ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        });
    }

    let hull = convex_hull_monotone_chain(&all_points);
    if hull.len() >= 3 {
        ContourPolygon::new(hull)
    } else {
        ContourPolygon::from_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        })
    }
}

fn scale_hwp_points(
    points: &[(i32, i32)],
    shape: &RichShapeObject,
    target_w: f64,
    target_h: f64,
) -> Vec<(f64, f64)> {
    let raw: Vec<(f64, f64)> = points
        .iter()
        .map(|&(x, y)| {
            (
                hwp_unit_to_px(HwpUnit::new(x)),
                hwp_unit_to_px(HwpUnit::new(y)),
            )
        })
        .collect();

    let orig_w = hwp_unit_to_px(shape.component.original_width);
    let orig_h = hwp_unit_to_px(shape.component.original_height);
    if orig_w > GEOM_EPS && orig_h > GEOM_EPS {
        let sx = target_w / orig_w;
        let sy = target_h / orig_h;
        return raw.into_iter().map(|(x, y)| (x * sx, y * sy)).collect();
    }

    // Fallback: normalize points to fit [0..target_w, 0..target_h] if raw coords exceed target.
    let (min_x, min_y, max_x, max_y) = points_bounds(&raw);
    let bw = max_x - min_x;
    let bh = max_y - min_y;
    if bw > GEOM_EPS && bh > GEOM_EPS {
        let sx = target_w / bw;
        let sy = target_h / bh;
        raw.into_iter()
            .map(|(x, y)| ((x - min_x) * sx, (y - min_y) * sy))
            .collect()
    } else {
        raw
    }
}

fn thickened_segment_polygon(p0: (f64, f64), p1: (f64, f64), half_w: f64) -> ContourPolygon {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let len = dx.hypot(dy);
    if len <= GEOM_EPS {
        return ContourPolygon::from_rect(RectPx {
            x: p0.0 - half_w,
            y: p0.1 - half_w,
            width: 2.0 * half_w,
            height: 2.0 * half_w,
        });
    }
    let nx = (-dy / len) * half_w;
    let ny = (dx / len) * half_w;
    ContourPolygon::new(vec![
        (p0.0 + nx, p0.1 + ny),
        (p1.0 + nx, p1.1 + ny),
        (p1.0 - nx, p1.1 - ny),
        (p0.0 - nx, p0.1 - ny),
    ])
}

fn apply_local_transform(
    contour: &mut ContourPolygon,
    w: f64,
    h: f64,
    flip_h: bool,
    flip_v: bool,
    rot_deg: f64,
) {
    let cx = w * 0.5;
    let cy = h * 0.5;
    let rad = rot_deg.to_radians();
    let (sin_r, cos_r) = rad.sin_cos();

    let xform = |p: &mut (f64, f64)| {
        let mut x = p.0 - cx;
        let mut y = p.1 - cy;
        if flip_h {
            x = -x;
        }
        if flip_v {
            y = -y;
        }
        if rot_deg.abs() > GEOM_EPS {
            let rx = x * cos_r - y * sin_r;
            let ry = x * sin_r + y * cos_r;
            x = rx;
            y = ry;
        }
        p.0 = x + cx;
        p.1 = y + cy;
    };

    for p in &mut contour.outer {
        xform(p);
    }
    for hole in &mut contour.holes {
        for p in hole {
            xform(p);
        }
    }
}

fn points_bounds(pts: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    (min_x, min_y, max_x, max_y)
}

/// Andrew's Monotone Chain 2D convex hull (returns vertices in clockwise screen-space order).
pub fn convex_hull_monotone_chain(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut pts: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    if pts.len() < 3 {
        return pts;
    }
    pts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    pts.dedup_by(|a, b| (a.0 - b.0).abs() <= GEOM_EPS && (a.1 - b.1).abs() <= GEOM_EPS);
    if pts.len() < 3 {
        return pts;
    }

    let cross = |o: (f64, f64), a: (f64, f64), b: (f64, f64)| -> f64 {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };

    let mut lower: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }

    let mut upper: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }

    lower.pop();
    upper.pop();
    lower.extend(upper);
    // In screen coords (Y down), cross > 0 turns clockwise, so `lower` is already clockwise (area > 0).
    if polygon_signed_area(&lower) < 0.0 {
        lower.reverse();
    }
    lower
}

/// Perpendicular distance from `pt` to finite line segment `a..b`.
#[inline]
fn point_to_segment_distance(pt: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-12 {
        return (pt.0 - a.0).hypot(pt.1 - a.1);
    }
    let t = (((pt.0 - a.0) * dx + (pt.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = a.0 + t * dx;
    let proj_y = a.1 + t * dy;
    (pt.0 - proj_x).hypot(pt.1 - proj_y)
}

/// Ramer-Douglas-Peucker simplification for an open polyline.
pub fn rdp_simplify(points: &[(f64, f64)], epsilon: f64) -> Vec<(f64, f64)> {
    if points.len() <= 2 || epsilon <= 0.0 {
        return points.to_vec();
    }
    let eps = epsilon.max(0.0);
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;

    let mut stack = vec![(0usize, points.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = points[start];
        let b = points[end];
        let mut max_dist = -1.0f64;
        let mut max_idx = start;
        for (i, &p) in points.iter().enumerate().take(end).skip(start + 1) {
            let d = point_to_segment_distance(p, a, b);
            if d > max_dist {
                max_dist = d;
                max_idx = i;
            }
        }
        if max_dist > eps {
            keep[max_idx] = true;
            stack.push((start, max_idx));
            stack.push((max_idx, end));
        }
    }

    points
        .iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

/// Ramer-Douglas-Peucker simplification for a closed polygon ring, iteratively relaxing
/// `epsilon` if needed to enforce `max_vertices` (`>= 3`).
pub fn rdp_simplify_closed(
    ring: &[(f64, f64)],
    epsilon: f64,
    max_vertices: usize,
) -> Vec<(f64, f64)> {
    let n = ring.len();
    let max_v = max_vertices.max(3);
    if n <= 3 {
        return ring.to_vec();
    }

    // Split ring at the two farthest vertices so closed-loop simplification has no seam bias.
    let mut best_a = 0usize;
    let mut best_b = n / 2;
    let mut best_d2 = -1.0f64;
    let anchor = ring[0];
    for (i, &p) in ring.iter().enumerate().skip(1) {
        let d2 = (p.0 - anchor.0).powi(2) + (p.1 - anchor.1).powi(2);
        if d2 > best_d2 {
            best_d2 = d2;
            best_a = i;
        }
    }
    best_d2 = -1.0;
    let pa = ring[best_a];
    for (i, &p) in ring.iter().enumerate() {
        let d2 = (p.0 - pa.0).powi(2) + (p.1 - pa.1).powi(2);
        if d2 > best_d2 {
            best_d2 = d2;
            best_b = i;
        }
    }
    if best_a == best_b {
        return ring.to_vec();
    }

    let (i0, i1) = if best_a < best_b {
        (best_a, best_b)
    } else {
        (best_b, best_a)
    };

    let mut half1 = Vec::with_capacity(i1 - i0 + 1);
    half1.extend_from_slice(&ring[i0..=i1]);

    let mut half2 = Vec::with_capacity(n - (i1 - i0) + 1);
    half2.extend_from_slice(&ring[i1..]);
    half2.extend_from_slice(&ring[..=i0]);

    let mut cur_eps = epsilon.max(0.0);
    for _ in 0..12 {
        let mut s1 = rdp_simplify(&half1, cur_eps);
        let mut s2 = rdp_simplify(&half2, cur_eps);
        s1.pop();
        s2.pop();
        s1.extend(s2);
        if s1.len() <= max_v {
            if s1.len() >= 3 {
                return s1;
            }
            // Over-simplified below 3 vertices: fall back to convex hull or original ring.
            let hull = convex_hull_monotone_chain(ring);
            return if hull.len() >= 3 { hull } else { ring.to_vec() };
        }
        cur_eps = (cur_eps * 1.6).max(0.5);
    }

    // Deterministic stride subsampling fallback if epsilon relaxation did not hit max_v.
    let step = (ring.len() as f64) / (max_v as f64);
    (0..max_v)
        .map(|k| ring[((k as f64) * step).floor() as usize % ring.len()])
        .collect()
}

/// Extract closed contour rings from a binary occupancy grid (`grid_w × grid_h`, row-major
/// `bool` values) using 1-cell-padded **Marching Squares**.
///
/// Returned rings are in unpadded grid coordinates `[0.0..grid_w] × [0.0..grid_h]`:
/// - Outer boundary rings have `polygon_signed_area(ring) > 0.0` (clockwise in Y-down).
/// - Interior hole rings have `polygon_signed_area(ring) < 0.0` (counter-clockwise in Y-down).
pub fn marching_squares_contours(
    mask: &[bool],
    grid_w: usize,
    grid_h: usize,
) -> Vec<Vec<(f64, f64)>> {
    if grid_w == 0 || grid_h == 0 || mask.len() < grid_w * grid_h {
        return Vec::new();
    }

    let pw = grid_w + 2;
    let ph = grid_h + 2;
    let occ = |x: usize, y: usize| -> u8 {
        if x == 0 || y == 0 || x > grid_w || y > grid_h {
            0
        } else {
            u8::from(mask[(y - 1) * grid_w + (x - 1)])
        }
    };

    // Directed edges in doubled integer coordinates so endpoint equality is exact.
    let mut adj: BTreeMap<(i32, i32), Vec<(i32, i32)>> = BTreeMap::new();
    let mut add_edge = |a: (i32, i32), b: (i32, i32)| {
        adj.entry(a).or_default().push(b);
    };

    for cy in 0..(ph - 1) {
        for cx in 0..(pw - 1) {
            let tl = occ(cx, cy);
            let tr = occ(cx + 1, cy);
            let br = occ(cx + 1, cy + 1);
            let bl = occ(cx, cy + 1);
            let code = (tl << 3) | (tr << 2) | (br << 1) | bl;
            if code == 0 || code == 15 {
                continue;
            }

            let ix = (cx as i32) * 2;
            let iy = (cy as i32) * 2;
            let top = (ix + 1, iy);
            let right = (ix + 2, iy + 1);
            let bottom = (ix + 1, iy + 2);
            let left = (ix, iy + 1);

            // Directed edges keeping occupied pixels strictly on the RIGHT (Y-down screen coords).
            match code {
                1 => add_edge(left, bottom),
                2 => add_edge(bottom, right),
                3 => add_edge(left, right),
                4 => add_edge(right, top),
                5 => {
                    add_edge(left, bottom);
                    add_edge(right, top);
                }
                6 => add_edge(bottom, top),
                7 => add_edge(left, top),
                8 => add_edge(top, left),
                9 => add_edge(top, bottom),
                10 => {
                    add_edge(top, left);
                    add_edge(bottom, right);
                }
                11 => add_edge(top, right),
                12 => add_edge(right, left),
                13 => add_edge(right, bottom),
                14 => add_edge(bottom, left),
                _ => {}
            }
        }
    }

    // Stitch directed edges deterministically into closed loops.
    let mut loops = Vec::new();
    loop {
        let start_node = adj
            .iter()
            .find(|(_, nexts)| !nexts.is_empty())
            .map(|(&k, _)| k);
        let Some(start) = start_node else {
            break;
        };

        let mut raw_ring = Vec::new();
        let mut cur = start;
        let max_steps = (pw * ph * 4).max(64);
        for _ in 0..max_steps {
            raw_ring.push(cur);
            let next = adj.get_mut(&cur).and_then(Vec::pop);
            match next {
                Some(nxt) if nxt == start => break,
                Some(nxt) => cur = nxt,
                None => break,
            }
        }

        if raw_ring.len() >= 3 {
            // Convert doubled padded coords to continuous [0..grid_w, 0..grid_h].
            let pts: Vec<(f64, f64)> = raw_ring
                .into_iter()
                .map(|(ix, iy)| {
                    (
                        (f64::from(ix) * 0.5 - 0.5).clamp(0.0, grid_w as f64),
                        (f64::from(iy) * 0.5 - 0.5).clamp(0.0, grid_h as f64),
                    )
                })
                .collect();
            loops.push(pts);
        }
    }

    loops
}

/// Inflate a [`ContourPolygon`] outward by `margin` (shrinking interior holes inward).
///
/// Uses per-edge directional outward normal offsetting with miter-length clamping so acute
/// vertices never explode into spikes.
pub fn inflate_contour_polygon(contour: &ContourPolygon, margin: FloatMargins) -> ContourPolygon {
    let m_l = margin.left.max(0.0);
    let m_r = margin.right.max(0.0);
    let m_t = margin.top.max(0.0);
    let m_b = margin.bottom.max(0.0);
    if m_l <= GEOM_EPS && m_r <= GEOM_EPS && m_t <= GEOM_EPS && m_b <= GEOM_EPS {
        return contour.clone();
    }

    let mut outer = contour.outer.clone();
    if outer.len() < 3 {
        return contour.clone();
    }
    if polygon_signed_area(&outer) < 0.0 {
        outer.reverse();
    }
    let inflated_outer = offset_ring_signed(&outer, m_l, m_r, m_t, m_b);

    let mut inflated_holes = Vec::with_capacity(contour.holes.len());
    for hole in &contour.holes {
        if hole.len() < 3 {
            continue;
        }
        let mut h_ring = hole.clone();
        // Ensure CCW (negative signed area) so the same outward-normal offset shrinks the hole inward.
        if polygon_signed_area(&h_ring) > 0.0 {
            h_ring.reverse();
        }
        let shrunken = offset_ring_signed(&h_ring, m_l, m_r, m_t, m_b);
        if shrunken.len() >= 3 && polygon_signed_area(&shrunken) < -1.0 {
            inflated_holes.push(shrunken);
        }
    }

    ContourPolygon::with_holes(inflated_outer, inflated_holes)
}

/// Offset a directed ring along each edge's left-hand normal `(dy/len, -dx/len)` (outward for CW
/// outer rings in Y-down screen coords, inward for CCW hole rings).
fn offset_ring_signed(
    ring: &[(f64, f64)],
    m_l: f64,
    m_r: f64,
    m_t: f64,
    m_b: f64,
) -> Vec<(f64, f64)> {
    // Drop degenerate zero-length consecutive edges first.
    let mut clean: Vec<(f64, f64)> = Vec::with_capacity(ring.len());
    for &p in ring {
        if let Some(&prev) = clean.last()
            && (p.0 - prev.0).abs() <= GEOM_EPS
            && (p.1 - prev.1).abs() <= GEOM_EPS
        {
            continue;
        }
        clean.push(p);
    }
    if clean.len() >= 2
        && let (Some(first), Some(last)) = (clean.first(), clean.last())
        && (first.0 - last.0).abs() <= GEOM_EPS
        && (first.1 - last.1).abs() <= GEOM_EPS
    {
        clean.pop();
    }
    let n = clean.len();
    if n < 3 {
        return clean;
    }

    let max_m = m_l.max(m_r).max(m_t).max(m_b);
    let miter_limit = 2.5 * max_m;

    #[derive(Clone, Copy)]
    struct OffsetEdgeLine {
        start: (f64, f64),
        dir: (f64, f64),
        offset: (f64, f64),
    }

    // Build offset edge lines.
    let mut edge_lines: Vec<OffsetEdgeLine> = Vec::with_capacity(n);
    for i in 0..n {
        let a = clean[i];
        let b = clean[(i + 1) % n];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = dx.hypot(dy).max(GEOM_EPS);
        let ux = dx / len;
        let uy = dy / len;
        let nx = uy;
        let ny = -ux;
        let ox = nx * if nx >= 0.0 { m_r } else { m_l };
        let oy = ny * if ny >= 0.0 { m_b } else { m_t };
        edge_lines.push(OffsetEdgeLine {
            start: (a.0 + ox, a.1 + oy),
            dir: (ux, uy),
            offset: (ox, oy),
        });
    }

    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = (i + n - 1) % n;
        let OffsetEdgeLine {
            start: p1,
            dir: d1,
            offset: o1,
        } = edge_lines[prev];
        let OffsetEdgeLine {
            start: p2,
            dir: d2,
            offset: o2,
        } = edge_lines[i];
        let orig_v = clean[i];

        let det = d1.0 * d2.1 - d1.1 * d2.0;
        if det.abs() > 1e-6 {
            let rhs_x = p2.0 - p1.0;
            let rhs_y = p2.1 - p1.1;
            let t = (rhs_x * d2.1 - rhs_y * d2.0) / det;
            let ix = p1.0 + t * d1.0;
            let iy = p1.1 + t * d1.1;
            let dist = (ix - orig_v.0).hypot(iy - orig_v.1);
            if dist <= miter_limit + GEOM_EPS {
                out.push((ix, iy));
            } else {
                // Miter clamp: emit beveled corner along averaged offset direction.
                let avg_x = o1.0 + o2.0;
                let avg_y = o1.1 + o2.1;
                let alen = avg_x.hypot(avg_y);
                if alen > GEOM_EPS {
                    let scale = miter_limit.min(alen);
                    out.push((
                        orig_v.0 + (avg_x / alen) * scale,
                        orig_v.1 + (avg_y / alen) * scale,
                    ));
                } else {
                    out.push((orig_v.0 + o2.0, orig_v.1 + o2.1));
                }
            }
        } else {
            // Nearly collinear edges: average the two offset shifts.
            out.push((
                orig_v.0 + 0.5 * (o1.0 + o2.0),
                orig_v.1 + 0.5 * (o1.1 + o2.1),
            ));
        }
    }

    out
}

/// Extract a tight or through wrap contour polygon from raw RGBA8 pixel data (`4 * img_w * img_h`
/// bytes) using max-pool downsampling (`<= 128 × 128`), alpha thresholding (`alpha > 16`),
/// Marching Squares, Ramer-Douglas-Peucker simplification (`<= 64` vertices), and optional
/// outward `out_margin` polygon inflation.
pub fn extract_rgba_contour(
    rgba: &[u8],
    img_w: u32,
    img_h: u32,
    display_w_px: f64,
    display_h_px: f64,
    wrap_mode: FloatWrapMode,
    out_margin: FloatMargins,
) -> ImageContourResult {
    let w = img_w as usize;
    let h = img_h as usize;
    if w == 0
        || h == 0
        || display_w_px <= GEOM_EPS
        || display_h_px <= GEOM_EPS
        || rgba.len() < w.saturating_mul(h).saturating_mul(4)
    {
        return ImageContourResult::FullyTransparent;
    }

    // Pass 1: Fast alpha scan for OpaqueFastPath (all alpha == 255) and FullyTransparent (all <= 16).
    let mut all_opaque = true;
    let mut any_visible = false;
    for px in rgba.as_chunks::<4>().0.iter().take(w * h) {
        let a = px[3];
        if a < 255 {
            all_opaque = false;
        }
        if a > ALPHA_THRESHOLD {
            any_visible = true;
        }
        if !all_opaque && any_visible {
            break;
        }
    }
    if all_opaque {
        return ImageContourResult::OpaqueFastPath;
    }
    if !any_visible {
        return ImageContourResult::FullyTransparent;
    }

    // Pass 2: Max-pool downsample alpha channel into analysis grid capped at 128 × 128.
    let grid_w = w.min(MAX_ANALYSIS_DIM);
    let grid_h = h.min(MAX_ANALYSIS_DIM);
    let mut mask = vec![false; grid_w * grid_h];

    for gy in 0..grid_h {
        let y0 = (gy * h) / grid_h;
        let y1 = (((gy + 1) * h) / grid_h).max(y0 + 1).min(h);
        for gx in 0..grid_w {
            let x0 = (gx * w) / grid_w;
            let x1 = (((gx + 1) * w) / grid_w).max(x0 + 1).min(w);
            let mut max_a = 0u8;
            'cell: for sy in y0..y1 {
                let row_off = sy * w * 4;
                for sx in x0..x1 {
                    let a = rgba[row_off + sx * 4 + 3];
                    if a > max_a {
                        max_a = a;
                        if max_a > ALPHA_THRESHOLD {
                            break 'cell;
                        }
                    }
                }
            }
            mask[gy * grid_w + gx] = max_a > ALPHA_THRESHOLD;
        }
    }

    // Pass 3: Marching Squares contour tracing on padded binary mask.
    let loops = marching_squares_contours(&mask, grid_w, grid_h);
    if loops.is_empty() {
        return ImageContourResult::FullyTransparent;
    }

    let scale_x = display_w_px / (grid_w as f64);
    let scale_y = display_h_px / (grid_h as f64);

    let mut outer_rings: Vec<(f64, Vec<(f64, f64)>)> = Vec::new();
    let mut hole_rings: Vec<Vec<(f64, f64)>> = Vec::new();

    for loop_pts in loops {
        let scaled: Vec<(f64, f64)> = loop_pts
            .into_iter()
            .map(|(x, y)| (x * scale_x, y * scale_y))
            .collect();
        let area = polygon_signed_area(&scaled);
        if area > GEOM_EPS {
            outer_rings.push((area, scaled));
        } else if area < -GEOM_EPS && wrap_mode == FloatWrapMode::Through {
            let (min_x, _min_y, max_x, _max_y) = points_bounds(&scaled);
            if (max_x - min_x) >= MIN_THROUGH_LANE_PX - GEOM_EPS {
                hole_rings.push(scaled);
            }
        }
    }

    if outer_rings.is_empty() {
        return ImageContourResult::FullyTransparent;
    }

    // Select outer silhouette: if single component, simplify it; if multiple disjoint islands,
    // combine via convex hull for Tight or choose largest outer ring.
    let raw_outer = if outer_rings.len() == 1 {
        let Some((_, only)) = outer_rings.pop() else {
            return ImageContourResult::FullyTransparent;
        };
        only
    } else if wrap_mode == FloatWrapMode::Tight {
        let all_pts: Vec<(f64, f64)> = outer_rings.into_iter().flat_map(|(_, r)| r).collect();
        convex_hull_monotone_chain(&all_pts)
    } else {
        let Some((_, largest)) = outer_rings.into_iter().max_by(|a, b| a.0.total_cmp(&b.0)) else {
            return ImageContourResult::FullyTransparent;
        };
        largest
    };

    // Pass 4: Ramer-Douglas-Peucker simplification (capped at MAX_CONTOUR_VERTICES = 64).
    let simplified_outer =
        rdp_simplify_closed(&raw_outer, DEFAULT_RDP_EPSILON_PX, MAX_CONTOUR_VERTICES);
    if simplified_outer.len() < 3 {
        return ImageContourResult::FullyTransparent;
    }

    let simplified_holes: Vec<Vec<(f64, f64)>> = if wrap_mode == FloatWrapMode::Through {
        hole_rings
            .into_iter()
            .filter_map(|h| {
                let s = rdp_simplify_closed(&h, DEFAULT_RDP_EPSILON_PX, MAX_CONTOUR_VERTICES);
                if s.len() >= 3 && polygon_signed_area(&s) < -GEOM_EPS {
                    Some(s)
                } else {
                    None
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    let base = ContourPolygon::with_holes(simplified_outer, simplified_holes);
    let final_contour = inflate_contour_polygon(&base, out_margin);
    ImageContourResult::Polygon(final_contour)
}

/// Decode a PNG image from raw bytes and extract its tight/through wrap contour polygon.
///
/// Handles all PNG color types (`Rgba`, `Rgb`, `Grayscale`, `GrayscaleAlpha`, `Indexed` with
/// `tRNS` transparency) via the pure-Rust `png` crate. Opaque RGB/Grayscale PNGs fast-path
/// directly to [`ImageContourResult::OpaqueFastPath`].
pub fn extract_png_contour(
    png_bytes: &[u8],
    display_w_px: f64,
    display_h_px: f64,
    wrap_mode: FloatWrapMode,
    out_margin: FloatMargins,
) -> Result<ImageContourResult, ContourExtractError> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|e| ContourExtractError {
        message: format!("png header decode failed: {e}"),
    })?;

    let info = reader.info();
    let color_type = info.color_type;
    // Fast-path: RGB or Grayscale without alpha/tRNS is guaranteed 100% opaque!
    if matches!(color_type, png::ColorType::Rgb | png::ColorType::Grayscale) && info.trns.is_none()
    {
        return Ok(ImageContourResult::OpaqueFastPath);
    }

    let mut buf = vec![0u8; reader.output_buffer_size()];
    let out_info = reader
        .next_frame(&mut buf)
        .map_err(|e| ContourExtractError {
            message: format!("png frame decode failed: {e}"),
        })?;
    let bytes = &buf[..out_info.buffer_size()];
    let w = out_info.width;
    let h = out_info.height;

    let rgba: Vec<u8> = match out_info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => return Ok(ImageContourResult::OpaqueFastPath),
        png::ColorType::Grayscale => return Ok(ImageContourResult::OpaqueFastPath),
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w as usize) * (h as usize) * 4);
            for ga in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        png::ColorType::Indexed => {
            // EXPAND converts indexed PNGs to Rgb or Rgba; fallback defensively.
            return Ok(ImageContourResult::OpaqueFastPath);
        }
    };

    Ok(extract_rgba_contour(
        &rgba,
        w,
        h,
        display_w_px,
        display_h_px,
        wrap_mode,
        out_margin,
    ))
}

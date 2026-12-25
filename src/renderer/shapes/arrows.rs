//! Complete Hancom arrowhead & tail-cap marker geometry engine.
//!
//! Supports all 10 Hancom [`ArrowStyle`] variants (`Normal`, `Arrow`, `Spear`, `ConcaveArrow`
//! [concave spear], `EmptyDiamond`, `EmptyCircle`, `EmptyBox`, `FilledDiamond`, `FilledCircle`,
//! `FilledBox`) × all 9 [`ArrowSize`] presets (`SmallSmall`..`LargeLarge`), plus exact line-end
//! trimming along the endpoint tangent so thick strokes never protrude past sharp arrowhead tips
//! or cut across hollow marker interiors.

use crate::model::shapes::{ArrowSize, ArrowSpec, ArrowStyle};
use crate::paint::{
    FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, StrokeStyle, VectorPath,
};

/// Resolved pixel dimensions `(half_width_px, length_px)` for an arrowhead marker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrowDimensions {
    pub half_width: f64,
    pub length: f64,
    pub stroke_width: f64,
}

/// Compute exact `(half_width, length)` in CSS pixels for `(size, stroke_width)`.
pub fn arrow_dimensions(size: ArrowSize, stroke_width: f64) -> ArrowDimensions {
    let sw = stroke_width.clamp(0.5, 40.0);
    let (w_scale, l_scale) = size.scale_factors();
    let base_len = (sw * 4.5).max(6.5);
    let base_half_w = (sw * 2.25).max(3.25);
    ArrowDimensions {
        half_width: base_half_w * w_scale,
        length: base_len * l_scale,
        stroke_width: sw,
    }
}

/// Compute the inward trim distance along a line/curve endpoint tangent so that thick strokes
/// never protrude past the arrowhead apex or cut through hollow empty markers.
pub fn compute_arrow_trim_px(spec: ArrowSpec, stroke_width: f64) -> f64 {
    if spec.style == ArrowStyle::Normal {
        return 0.0;
    }
    let dims = arrow_dimensions(spec.size, stroke_width);
    match spec.style {
        ArrowStyle::Normal => 0.0,
        ArrowStyle::Arrow => dims.length * 0.78,
        ArrowStyle::ConcaveArrow => dims.length * 0.62,
        ArrowStyle::Spear => (dims.stroke_width * 0.55).min(dims.length * 0.35),
        ArrowStyle::EmptyDiamond | ArrowStyle::EmptyCircle | ArrowStyle::EmptyBox => dims.length,
        ArrowStyle::FilledDiamond | ArrowStyle::FilledCircle | ArrowStyle::FilledBox => {
            dims.length * 0.5
        }
    }
}

/// Trim the start and/or end of a straight line segment `(p0 -> p1)` inward by `(start_trim, end_trim)`.
/// Clamps trimming so a very short line never inverts direction.
pub fn trim_line_segment(
    p0: (f64, f64),
    p1: (f64, f64),
    start_trim: f64,
    end_trim: f64,
) -> ((f64, f64), (f64, f64)) {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let len = dx.hypot(dy);
    if len <= 1e-6 || !len.is_finite() {
        return (p0, p1);
    }
    let ux = dx / len;
    let uy = dy / len;
    let max_each = len * 0.45;
    let s_trim = start_trim.clamp(0.0, max_each);
    let e_trim = end_trim.clamp(0.0, max_each);
    (
        (p0.0 + ux * s_trim, p0.1 + uy * s_trim),
        (p1.0 - ux * e_trim, p1.1 - uy * e_trim),
    )
}

/// Trim the first and last endpoints of an open polyline in-place while preserving direction.
pub fn trim_polyline_endpoints(points: &mut [(f64, f64)], start_trim: f64, end_trim: f64) {
    let n = points.len();
    if n < 2 {
        return;
    }
    if n == 2 {
        let (a, b) = trim_line_segment(points[0], points[1], start_trim, end_trim);
        points[0] = a;
        points[1] = b;
        return;
    }
    if start_trim > 0.0 {
        let (a, _) = trim_line_segment(points[0], points[1], start_trim, 0.0);
        points[0] = a;
    }
    if end_trim > 0.0 {
        let (_, b) = trim_line_segment(points[n - 2], points[n - 1], 0.0, end_trim);
        points[n - 1] = b;
    }
}

/// Compute normalized outward unit vector `(ux, uy)` pointing from `from` toward `tip`.
pub fn outward_unit_dir(from: (f64, f64), tip: (f64, f64)) -> Option<(f64, f64)> {
    let dx = tip.0 - from.0;
    let dy = tip.1 - from.1;
    let len = dx.hypot(dy);
    if !len.is_finite() || len <= 1e-6 {
        return None;
    }
    Some((dx / len, dy / len))
}

/// Emit Paint IR v2 vector commands for a single arrowhead / tail-cap marker at `tip`
/// pointing along outward unit vector `dir_outward` (from body toward `tip`).
pub fn build_arrow_commands(
    tip: (f64, f64),
    dir_outward: (f64, f64),
    spec: ArrowSpec,
    stroke_width: f64,
    color: PaintColor,
) -> Vec<PaintCommand> {
    if spec.style == ArrowStyle::Normal {
        return Vec::new();
    }
    let len = dir_outward.0.hypot(dir_outward.1);
    if !len.is_finite() || len <= 1e-9 || !tip.0.is_finite() || !tip.1.is_finite() {
        return Vec::new();
    }
    let ux = dir_outward.0 / len;
    let uy = dir_outward.1 / len;
    // Perpendicular unit normal
    let nx = -uy;
    let ny = ux;

    let dims = arrow_dimensions(spec.size, stroke_width);
    let l = dims.length;
    let hw = dims.half_width;
    let marker_sw = dims.stroke_width.clamp(0.8, 4.0);

    // Local-to-world point helper: `along` measured backward from `tip` (`0` = tip, `l` = base)
    let pt = |along_back: f64, side: f64| -> (f64, f64) {
        (
            tip.0 - ux * along_back + nx * side,
            tip.1 - uy * along_back + ny * side,
        )
    };

    let stroke_style = StrokeStyle {
        width: marker_sw,
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Miter,
        miter_limit: 4.0,
    };

    let mut out = Vec::new();
    match spec.style {
        ArrowStyle::Normal => {}
        ArrowStyle::Arrow => {
            let b_left = pt(l, -hw);
            let b_right = pt(l, hw);
            let path = VectorPath::from_polygon(&[tip, b_left, b_right], true);
            out.push(PaintCommand::FillPath {
                path,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(color),
            });
        }
        ArrowStyle::Spear => {
            // Open V-barb spearhead (classic two-wing chevron)
            let b_left = pt(l, -hw);
            let b_right = pt(l, hw);
            let mut path = VectorPath::with_capacity(3);
            path.move_to(b_left.0, b_left.1)
                .line_to(tip.0, tip.1)
                .line_to(b_right.0, b_right.1);
            out.push(PaintCommand::StrokePath {
                path,
                stroke: stroke_style,
                color,
            });
        }
        ArrowStyle::ConcaveArrow => {
            // Notched/concave dart (spear with indented tail notch)
            let b_left = pt(l, -hw);
            let notch = pt(l * 0.65, 0.0);
            let b_right = pt(l, hw);
            let path = VectorPath::from_polygon(&[tip, b_left, notch, b_right], true);
            out.push(PaintCommand::FillPath {
                path,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(color),
            });
        }
        ArrowStyle::EmptyDiamond | ArrowStyle::FilledDiamond => {
            let p_front = pt(0.0, 0.0);
            let p_left = pt(l * 0.5, -hw);
            let p_back = pt(l, 0.0);
            let p_right = pt(l * 0.5, hw);
            let path = VectorPath::from_polygon(&[p_front, p_left, p_back, p_right], true);
            if spec.style == ArrowStyle::FilledDiamond {
                out.push(PaintCommand::FillPath {
                    path,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
            } else {
                out.push(PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::WHITE),
                });
                out.push(PaintCommand::StrokePath {
                    path,
                    stroke: stroke_style,
                    color,
                });
            }
        }
        ArrowStyle::EmptyCircle | ArrowStyle::FilledCircle => {
            let rx = (l * 0.5).max(1.5);
            let ry = hw.max(1.5);
            let (cx, cy) = pt(rx, 0.0);
            // Build oriented ellipse aligned to `(ux, uy)` using cubic Beziers
            let k = 0.552_284_749_830_793_6;
            let e = |dx_a: f64, dy_n: f64| -> (f64, f64) {
                (cx + ux * dx_a + nx * dy_n, cy + uy * dx_a + ny * dy_n)
            };
            let p0 = e(rx, 0.0);
            let c1 = e(rx, ry * k);
            let c2 = e(rx * k, ry);
            let p1 = e(0.0, ry);
            let c3 = e(-rx * k, ry);
            let c4 = e(-rx, ry * k);
            let p2 = e(-rx, 0.0);
            let c5 = e(-rx, -ry * k);
            let c6 = e(-rx * k, -ry);
            let p3 = e(0.0, -ry);
            let c7 = e(rx * k, -ry);
            let c8 = e(rx, -ry * k);

            let mut path = VectorPath::with_capacity(6);
            path.move_to(p0.0, p0.1)
                .cubic_to(c1.0, c1.1, c2.0, c2.1, p1.0, p1.1)
                .cubic_to(c3.0, c3.1, c4.0, c4.1, p2.0, p2.1)
                .cubic_to(c5.0, c5.1, c6.0, c6.1, p3.0, p3.1)
                .cubic_to(c7.0, c7.1, c8.0, c8.1, p0.0, p0.1)
                .close();

            if spec.style == ArrowStyle::FilledCircle {
                out.push(PaintCommand::FillPath {
                    path,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
            } else {
                out.push(PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::WHITE),
                });
                out.push(PaintCommand::StrokePath {
                    path,
                    stroke: stroke_style,
                    color,
                });
            }
        }
        ArrowStyle::EmptyBox | ArrowStyle::FilledBox => {
            let p_fl = pt(0.0, -hw);
            let p_fr = pt(0.0, hw);
            let p_br = pt(l, hw);
            let p_bl = pt(l, -hw);
            let path = VectorPath::from_polygon(&[p_fl, p_fr, p_br, p_bl], true);
            if spec.style == ArrowStyle::FilledBox {
                out.push(PaintCommand::FillPath {
                    path,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
            } else {
                out.push(PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::WHITE),
                });
                out.push(PaintCommand::StrokePath {
                    path,
                    stroke: stroke_style,
                    color,
                });
            }
        }
    }
    out
}
